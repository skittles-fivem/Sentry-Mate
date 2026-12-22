#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Overview's live feed through the engine: a car opted in has its Now sent with its live CAN stream's values over
//! it, by one path (whatever sends the Now), as frames change its values (at most four a second), once more when they
//! stop, never stored. Made-up values; no network.

use engine::{Engine, Event, Options};
use ingest::Store;
use model::{CarId, Input, Origin};
use std::sync::Arc;
use tokio::sync::broadcast;

struct Kit {
    _dir: tempfile::TempDir,
    engine: Engine,
    store: Store,
    judge: ingest::Judge,
    db: db::Db,
}

fn kit_with(opts: Options) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), opts);
    let judge = ingest::Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { _dir: dir, engine, store, judge, db }
}

fn kit() -> Kit {
    kit_with(Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 200, ..Options::default() })
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn api_car(k: &Kit, vin: &str) -> CarId {
    let new = tesla::NewCar {
        vin_prefix: Some(vin.into()),
        model: Some('Y'),
        year: Some(2024),
        display_name: Some("Blue".into()),
    };
    k.engine.api_new_car(&new).unwrap()
}

/// 0x321 with the battery inlet at `c` °C (0..10 bits, 0.125 °C, -40), sent at `t_ms`.
fn inlet(t_ms: u64, c: f64) -> logfmt::Frame {
    let raw = ((c + 40.0) / 0.125) as u16;
    let mut data = [0u8; 64];
    data[..8].copy_from_slice(&[raw as u8, (raw >> 8) as u8 & 0x03, 0, 0, 0, 0, 0, 0]);
    logfmt::Frame { time_us: t_ms * 1000, bus: 0, id: 0x321, extended: false, len: 8, data }
}

/// The Nows of `car` received so far: (shown only, its live state, the battery inlet's value and origin).
type Seen = (bool, Option<&'static str>, Option<(f64, Origin)>);

fn nows_of(rx: &mut broadcast::Receiver<Event>, car: CarId) -> Vec<Seen> {
    let mut v = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let Event::Now { car: c, now, shown_only, .. } = ev
            && c == car
        {
            v.push((shown_only, now.live.as_ref().map(|l| l.state), now.battery_inlet_c.map(|x| (x.value, x.origin))));
        }
    }
    v
}

#[test]
fn an_api_reading_during_live_does_not_take_the_live_values_off_the_overview() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RB");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        assert!(k.engine.live_can_frames(car, &[inlet(now_ms(), 21.5)]));
        let mut rx = k.engine.subscribe();
        k.engine.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta { at_ms: now_ms(), charge_limit_soc: Some(80.0), ..Default::default() },
        );
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        // (the feed's own Nows of the live values alone, `shown_only`, may come among them: its first at once after
        // the frame, then one a slot; they too carry the live values)
        let nows = nows_of(&mut rx, car);
        assert!(nows.iter().any(|n| !n.0), "the reading's Now: {nows:?}");
        for n in &nows {
            assert_eq!((n.1, n.2), (Some("live"), Some((21.5, Origin::SmoLive))), "{nows:?}");
        }
    });
}

#[test]
fn a_now_of_the_live_values_alone_is_no_stored_now_for_mqtt() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RC");
        let now = std::sync::Arc::new(
            engine::query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept).unwrap(),
        );
        // (MQTT publishes the car's stored Now again for what `stored_now_of` names, and nothing else)
        assert_eq!(
            Event::Now { car, now: now.clone(), shown_only: false, again: false, seq: 0 }.stored_now_of(),
            Some(car)
        );
        assert_eq!(Event::Now { car, now: now.clone(), shown_only: true, again: false, seq: 0 }.stored_now_of(), None);
        // (nor the last Now sent again while the car's store is held: nothing stored changed)
        assert_eq!(Event::Now { car, now, shown_only: false, again: true, seq: 0 }.stored_now_of(), None);
        assert_eq!(Event::Fleet { car, change: "renamed", name: None }.stored_now_of(), None);
    });
}

/// The car's Nows of the live values alone received so far: when, and the live state each says.
fn pushes_of(
    rx: &mut broadcast::Receiver<Event>,
    car: CarId,
    began: std::time::Instant,
    out: &mut Vec<(u128, &'static str)>,
) {
    while let Ok(ev) = rx.try_recv() {
        if let Event::Now { car: c, now, shown_only: true, .. } = ev {
            assert_eq!(c, car, "a car not opted in gets no Now of live values");
            out.push((began.elapsed().as_millis(), now.live.as_ref().map_or("none", |l| l.state)));
        }
    }
}

/// The car's Nows of the live values alone, each stamped as it arrives (when, and the live state it says) by a task of
/// its own: polled between the frames instead, a Now would be stamped up to a poll late, so two a tick apart could
/// look closer than they went. A Now of another car is kept as "other car" (but one with none of its stream's values,
/// its stream `hidden` or no `live` part: a car not opted in whose stream sends, or stopped), one missed as "lagged".
fn stamped_pushes(
    mut rx: broadcast::Receiver<Event>,
    car: CarId,
    began: std::time::Instant,
) -> Arc<std::sync::Mutex<Vec<(u128, &'static str)>>> {
    let out = Arc::new(std::sync::Mutex::new(Vec::new()));
    let o = out.clone();
    tokio::spawn(async move {
        loop {
            let seen = match rx.recv().await {
                Ok(Event::Now { car: c, now, shown_only: true, .. }) if c == car => {
                    now.live.as_ref().map_or("none", |l| l.state)
                }
                Ok(Event::Now { now, shown_only: true, .. })
                    if now.live.as_ref().is_none_or(|l| l.state == "hidden")
                        && now.inputs.iter().all(|i| i.input.kind != "smo_live") =>
                {
                    continue;
                }
                Ok(Event::Now { shown_only: true, .. }) => "other car",
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => "lagged",
                Err(broadcast::error::RecvError::Closed) => return,
            };
            o.lock().unwrap().push((began.elapsed().as_millis(), seen));
        }
    });
    out
}

/// Nows as they came: (ms since the start, shown only, the Now).
type Stamped = Arc<std::sync::Mutex<Vec<(u128, bool, Arc<engine::query::now::NowView>)>>>;

/// The car's Nows (shown only or stored), each stamped as it arrives by a task of its own (see [`stamped_pushes`]).
fn stamped_nows(mut rx: broadcast::Receiver<Event>, car: CarId, began: std::time::Instant) -> Stamped {
    let out = Arc::new(std::sync::Mutex::new(Vec::new()));
    let o = out.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(Event::Now { car: c, now, shown_only, .. }) if c == car => {
                    o.lock().unwrap().push((began.elapsed().as_millis(), shown_only, now));
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => panic!("Nows missed"),
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    out
}

/// As the Stream Deck's live stream: the car's Now goes at once on the first frame, then as frames change its values
/// at most every `live_now_every_ms` (250 ms by default: the frames between coalesced, each Now carrying the newest),
/// once more as stopped when no frame came for the fresh window (the stored values again), and at once as live when
/// frames come again.
#[test]
fn an_opted_in_cars_now_follows_its_frames_four_a_second_then_goes_once_when_its_stream_stops() {
    rt().block_on(async {
        let fresh = 3_000u64;
        let k = kit_with(Options { workers: 2, live_now_fresh_ms: fresh, ..Options::default() });
        let every = k.engine.options().live_now_every_ms;
        assert_eq!(every, 250);
        let car = api_car(&k, "XP7YGCEK0RD");
        let other = api_car(&k, "XP7YGCEK0RE");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some() && k.engine.live_can_open(other).is_some());
        let began = std::time::Instant::now();
        let seen = stamped_pushes(k.engine.subscribe(), car, began);
        let values = stamped_nows(k.engine.subscribe(), car, began);
        // a batch of frames every 20 ms for 3 s, of both cars (only one opted in), the inlet's value moving each time
        let mut last_c = 0.0;
        for i in 0..150u64 {
            let t = now_ms();
            last_c = 20.0 + (i % 40) as f64 / 8.0;
            assert!(k.engine.live_can_frames(car, &[inlet(t, last_c)]));
            assert!(k.engine.live_can_frames(other, &[inlet(t, 20.0)]));
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let last_frame = began.elapsed().as_millis();
        // (the last frames' Now: at most a gap after them)
        tokio::time::sleep(std::time::Duration::from_millis(every + 250)).await;
        let got = seen.lock().unwrap().clone();
        assert!(got.iter().all(|(_, s)| *s == "live"), "a car not opted in gets no Now of live values: {got:?}");
        assert!(got[0].0 <= 2_500, "the first at once (a loaded runner builds it cold): {got:?}");
        // at most one a gap: none closer than it (less a little for the way from the thread to this task)
        assert!(got.windows(2).all(|w| w[1].0 - w[0].0 + 60 >= u128::from(every)), "{got:?}");
        // four a second for as long as the frames came, far fewer than the frames (150): coalesced. (3 s unloaded; a
        // loaded runner's sleeps take longer, and more Nows go in that time; its ticks may come late, so fewer)
        let every = u128::from(every);
        let (least, most) = (1 + last_frame / (3 * every), 2 + last_frame / every);
        assert!((least..=most).contains(&(got.len() as u128)), "{least}..={most} in {last_frame} ms: {got:?}");
        // the newest frame's value is the last live Now's, the stream's
        let shown: Vec<_> = values.lock().unwrap().iter().filter(|n| n.1).map(|n| n.2.clone()).collect();
        let newest = shown.last().unwrap().battery_inlet_c.unwrap();
        // (to the tenth, as the stored Now gives it)
        assert_eq!((newest.value, newest.origin), ((last_c * 10.0_f64).round() / 10.0, Origin::SmoLive));
        assert_eq!(shown.last().unwrap().inputs[0].input.kind, "smo_live");
        // the stream stops: once, as stopped, at the end of the fresh window (not a whole tick after it)
        let before = got.len();
        while began.elapsed().as_millis() < last_frame + u128::from(fresh) + 2_500 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let got = seen.lock().unwrap().clone();
        let stopped: Vec<_> = got[before..].iter().filter(|(_, s)| *s == "stopped").collect();
        assert_eq!(stopped.len(), 1, "{got:?}");
        assert!(stopped[0].0 - last_frame <= u128::from(fresh) + 1_100, "{got:?}");
        assert_eq!(got.last().map(|(_, s)| *s), Some("stopped"), "{got:?}");
        // and with it the stored Now's values again: none of the stream's, nothing frozen at the last frame
        let n = values.lock().unwrap().last().unwrap().2.clone();
        assert_eq!(n.live.as_ref().map(|l| l.state), Some("stopped"));
        assert_eq!(n.battery_inlet_c, None, "the stored Now has no inlet: {:?}", n.battery_inlet_c);
        assert!(n.inputs.iter().all(|i| i.input.kind != "smo_live"), "{:?}", n.inputs);
        // and comes again: at once, live
        let back = began.elapsed().as_millis();
        let before = got.len();
        assert!(k.engine.live_can_frames(car, &[inlet(now_ms(), 22.0)]));
        while seen.lock().unwrap().len() == before && began.elapsed().as_millis() < back + 2_000 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.get(before).map(|(_, s)| *s), Some("live"), "{got:?}");
        assert!(got[before].0 - back <= 2_500, "{got:?}");
        let n = values.lock().unwrap().last().unwrap().2.clone();
        assert_eq!(n.battery_inlet_c.map(|x| (x.value, x.origin)), Some((22.0, Origin::SmoLive)));
        // nothing ever went for the car not opted in, and no Now was missed
        assert!(got.iter().all(|(_, s)| *s != "other car" && *s != "lagged"), "{got:?}");
        let st = k.engine.live_now_stats();
        assert_eq!((st.cars, st.stopped, st.failed), (1, 1, 0), "{st:?}");
        assert!(st.tick_last_ms.is_some());
        // the stream turned off while live: a Now with no live part at once (not a tick later), then nothing
        let off = began.elapsed().as_millis();
        let before = got.len();
        k.engine.live_can_close(car);
        while began.elapsed().as_millis() < off + 1_500 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let got = seen.lock().unwrap().clone();
        assert_eq!(got[before..].iter().map(|(_, s)| *s).collect::<Vec<_>>(), ["none"], "{got:?}");
        assert!(got[before].0 - off <= 600, "{got:?}");
    });
}

/// Newest wins, as on the Stream Deck: a value an API input sent after the stream's newest frame (by the frames' own
/// time) is the Overview's at the stream's next Now, while the frames still come; a frame newer than it takes it back.
#[test]
fn a_newer_api_value_wins_over_the_streams_at_its_next_now_and_a_newer_frame_takes_it_back() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RG");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        let began = std::time::Instant::now();
        let values = stamped_nows(k.engine.subscribe(), car, began);
        // the bridge's clock 20 s behind: its frames' values are of 20 s ago, arriving now
        let lag = 20_000;
        let send = |t: u64| {
            let frames = [live_frame(t, &[("UI_chargeTerminationPct", 80.0)]), inlet(t, 21.0)];
            assert!(k.engine.live_can_frames(car, &frames));
        };
        let limit_of = |n: &engine::query::now::NowView| n.charge.limit_pct.map(|l| (l.value, l.origin));
        // (the newest Now of the live values alone sent after `from` ms)
        let next_push = |from: u128| values.lock().unwrap().iter().rfind(|n| n.1 && n.0 > from).map(|n| n.2.clone());
        let mut pushed = None;
        while pushed.is_none() {
            send(now_ms() - lag);
            assert!(began.elapsed().as_millis() < 5_000, "no Now of the live values");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            pushed = next_push(0).filter(|n| limit_of(n) == Some((80.0, Origin::SmoLive)));
        }
        // the Tesla API says 90 %, 10 s ago: newer than the frames
        k.engine.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta { at_ms: now_ms() - 10_000, charge_limit_soc: Some(90.0), ..Default::default() },
        );
        k.engine.idle().await;
        let after = began.elapsed().as_millis();
        // the frames go on (as old): the stream's next Nows show the API's 90, not the stream's 80, from the first
        // (the stored Now under the live values read again at once, not when its second is up; the values the same after
        // it, the Nows go once every 2 s: engine::live_tick::LIVE_REFRESH_MS)
        while began.elapsed().as_millis() < after + 4_500 {
            send(now_ms() - lag);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let pushes: Vec<_> =
            values.lock().unwrap().iter().filter(|n| n.1 && n.0 > after + 50).map(|n| n.2.clone()).collect();
        assert!(pushes.len() >= 2, "Nows of the live values after the API's reading: {}", pushes.len());
        for n in &pushes {
            assert_eq!(limit_of(n), Some((90.0, Origin::TeslaApi)), "{:?}", n.charge.limit_pct);
            assert_eq!(n.live.as_ref().map(|l| l.state), Some("live"));
            assert_eq!(n.battery_inlet_c.map(|x| x.origin), Some(Origin::SmoLive), "the stream's other values stay");
        }
        // a frame newer than the API's reading: the stream's again
        let now_frames = began.elapsed().as_millis();
        let mut got = None;
        while began.elapsed().as_millis() < now_frames + 3_000 {
            send(now_ms());
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            got = next_push(now_frames + 100).filter(|n| limit_of(n) == Some((80.0, Origin::SmoLive)));
            if got.is_some() {
                break;
            }
        }
        assert!(got.is_some(), "the newer frame's 80 % never came: {:?}", next_push(now_frames).map(|n| limit_of(&n)));
    });
}

/// A car that leaves the cars opted in while it streams (its switch or stream off, or sold) has its Now sent at once
/// without its live values, so a page open on it does not keep them.
#[test]
fn a_car_taken_off_the_overviews_live_stream_has_its_now_sent_at_once_without_live_values() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RF");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        let mut rx = k.engine.subscribe();
        let began = std::time::Instant::now();
        let mut got = Vec::new();
        while !got.iter().any(|(_, s)| *s == "live") {
            assert!(k.engine.live_can_frames(car, &[inlet(now_ms(), 21.0)]));
            assert!(began.elapsed().as_millis() < 3_000, "no live Now: {got:?}");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            pushes_of(&mut rx, car, began, &mut got);
        }
        // frames still coming: taken off, a Now with no live part within a tick or so, then nothing more
        let off = began.elapsed().as_millis();
        k.engine.set_live_now_cars([]);
        let before = got.len();
        while began.elapsed().as_millis() < off + 3_000 {
            assert!(k.engine.live_can_frames(car, &[inlet(now_ms(), 21.0)]));
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            pushes_of(&mut rx, car, began, &mut got);
        }
        // (its stream still sends: `hidden`, none of its values)
        let after: Vec<_> = got[before..].to_vec();
        assert_eq!(after.iter().map(|(_, s)| *s).collect::<Vec<_>>(), vec!["hidden"], "{got:?}");
        assert!(after[0].0 - off <= 1_500, "{got:?}");
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!(n.live.map(|l| l.state), Some("hidden"));
        assert!(n.battery_inlet_c.is_none_or(|v| v.origin != Origin::SmoLive), "{:?}", n.battery_inlet_c);
    });
}

/// A car whose stream sends while its Overview switch is off: `/now`'s `live` says `hidden` (when the newest frame
/// came, nothing more) and none of the stream's values are laid over the Now, nor is the stream listed among its
/// inputs; once no frame came for the live window it says nothing at all, and a sold car's never says it.
#[test]
fn a_stream_not_shown_on_the_overview_is_hidden_and_leaks_no_value() {
    rt().block_on(async {
        let fresh = 1_500;
        let k = kit_with(Options { workers: 2, live_now_fresh_ms: fresh, ..Options::default() });
        let car = api_car(&k, "XP7YGCEK0RH");
        k.engine.idle().await;
        assert!(k.engine.live_can_open(car).is_some());
        // nothing yet: no live part
        assert!(engine::query::now::shown_view(&k.engine, car).unwrap().live.is_none());
        let t = now_ms();
        assert!(k.engine.live_can_frames(car, &[inlet(t, 37.5)]));
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        let live = n.live.clone().expect("a live part");
        assert_eq!((live.state, live.last_frame_ms), ("hidden", t));
        assert!(
            n.battery_inlet_c.is_none_or(|v| v.origin != Origin::SmoLive && v.value != 37.5),
            "{:?}",
            n.battery_inlet_c
        );
        assert!(!n.inputs.iter().any(|i| i.input.kind == Origin::SmoLive.kind()), "{:?}", n.inputs);
        let text = serde_json::to_string(&n).unwrap();
        assert!(!text.contains("smo_live") && !text.contains("37.5"), "{text}");
        // the same car opted in: the value is shown, as the stream's
        k.engine.set_live_now_cars([car]);
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!(n.live.map(|l| l.state), Some("live"));
        assert_eq!(n.battery_inlet_c.map(|v| (v.value, v.origin)), Some((37.5, Origin::SmoLive)));
        k.engine.set_live_now_cars([]);
        // past the window: nothing (the stream is not known to send any more)
        tokio::time::sleep(std::time::Duration::from_millis(fresh + 300)).await;
        assert!(engine::query::now::shown_view(&k.engine, car).unwrap().live.is_none());
        // a sold car's: never
        assert!(k.engine.live_can_frames(car, &[inlet(now_ms(), 37.5)]));
        assert_eq!(engine::query::now::shown_view(&k.engine, car).unwrap().live.map(|l| l.state), Some("hidden"));
        let version = engine::query::fleet::car(&k.engine, car).unwrap().version;
        let sold = serde_json::json!({ "version": version, "sold": true }).as_object().unwrap().clone();
        engine::query::fleet::patch_car(&k.engine, car, &sold).unwrap();
        assert!(engine::query::fleet::is_sold(&k.engine, car));
        assert!(engine::query::now::shown_view(&k.engine, car).unwrap().live.is_none());
    });
}

/// One live window for the Overview and the Stream Deck (the engine's one option), and the Overview's page keeps the
/// same number (`LIVE_FRESH_MS` in `pages/live-now.js`; the dev server's mock too), so the two screens never disagree on
/// whether a car is live.
#[test]
fn the_overview_and_the_deck_share_one_live_window_and_the_page_keeps_it() {
    assert_eq!(Options::default().live_now_fresh_ms, engine::LIVE_FRESH_MS);
    assert_eq!(engine::LIVE_FRESH_MS, 15_000);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let js = std::fs::read_to_string(root.join("ui/packs/instrument/web/pages/live-now.js")).unwrap();
    let want = format!("export const LIVE_FRESH_MS = {};", group(engine::LIVE_FRESH_MS));
    assert!(js.contains(&want), "live-now.js should say {want}");
    let py = std::fs::read_to_string(root.join("ui/devserver/mockapi/resources/live_links.py")).unwrap();
    let want = format!("FRESH_MS = {}", group(engine::LIVE_FRESH_MS));
    assert!(py.contains(&want), "the dev server's live_links.py should say {want}");
}

/// A number with `_` between each three digits, as the JS and Python sources write it: 15_000.
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('_');
        }
        out.push(c);
    }
    out
}

/// While the stored Now has not caught up (no log yet), the Overview's "since" is when the stream's values began to
/// say what the car does, not the newest frame: the same at each Now.
#[test]
fn the_overviews_since_stays_when_the_stream_changed_what_the_car_does() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RG");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        let t0 = now_ms() - 6_000;
        let since = |t: u64| {
            let frames = [live_frame(t, &[("DI_gear", 4.0)]), live_frame(t, &[("DI_vehicleSpeed", 30.0)])];
            assert!(k.engine.live_can_frames(car, &frames));
            let n = engine::query::now::shown_view(&k.engine, car).unwrap();
            assert_eq!((n.state, n.live.map(|l| l.state)), ("driving", Some("live")));
            n.since_ms
        };
        assert_eq!(since(t0), Some(t0));
        assert_eq!(since(t0 + 5_000), Some(t0), "not the newest frame's time");
    });
}

/// The stream comes again after a gap longer than the Overview's fresh window: what the car does, and since when, start
/// at its first frames after it (the car may have driven or charged in the gap), not at what the stream said before; a
/// gear held from before is no word on now. A shorter dropout (a tunnel) changes neither.
#[test]
fn the_overviews_since_starts_again_when_the_stream_comes_again_after_a_gap() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RH");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        let drive = |t: u64| [live_frame(t, &[("DI_gear", 4.0)]), live_frame(t, &[("DI_vehicleSpeed", 30.0)])];
        let since = || k.engine.live_can_now(car).unwrap().doing_since_ms;
        let t0 = now_ms() - 60_000;
        assert!(k.engine.live_can_frames(car, &drive(t0)));
        assert!(k.engine.live_can_frames(car, &drive(t0 + 1_000)));
        assert_eq!(since(), Some(t0));
        // 5 s with no frame (a tunnel: the Overview still showed the stream, fresh for 10 s), then a frame with no gear
        // and no speed, then driving: still driving, since before the dropout
        assert!(k.engine.live_can_frames(car, &[inlet(t0 + 6_000, 21.0)]));
        assert_eq!(engine::query::now::shown_view(&k.engine, car).unwrap().state, "driving", "a 5 s dropout");
        assert_eq!(since(), Some(t0), "a 5 s dropout");
        assert!(k.engine.live_can_frames(car, &drive(t0 + 7_000)));
        assert_eq!(since(), Some(t0), "a 5 s dropout");
        // 20 s with no frame, then driving again: since the first frame after the gap
        let t1 = t0 + 27_000;
        assert!(k.engine.live_can_frames(car, &drive(t1)));
        assert_eq!(since(), Some(t1), "not before the gap");
        // another gap, then frames that give no gear and no speed: not driving by the gear held from before
        let t2 = t1 + 20_000;
        assert!(k.engine.live_can_frames(car, &[inlet(t2, 21.0)]));
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!(n.live.map(|l| l.state), Some("live"));
        assert_ne!(n.state, "driving", "by a gear from before the gap");
    });
}

/// The stored Now says parked all along (the logs are late) and only the stream saw a drive, or a charge: once it ends
/// the car is parked since then, not since before it. A car the stream found parked, at its start or after a gap the
/// car may have driven in, keeps the stored since.
#[test]
fn the_overviews_parked_since_is_the_end_of_a_drive_only_the_stream_saw() {
    rt().block_on(async {
        let k = kit();
        let cars = ["XP7YGCEK0RL", "XP7YGCEK0RM", "XP7YGCEK0RN"].map(|vin| api_car(&k, vin));
        k.engine.idle().await;
        k.engine.set_live_now_cars(cars);
        let t0 = now_ms() - 60_000;
        for car in cars {
            let at_ms = t0 - 10 * 3_600_000;
            let sample = model::Sample { t_ms: at_ms, gear: Some(model::Gear::P), ..Default::default() };
            let now = model::Now { car, at_ms, state: Some(model::State::Online), sample, ..Default::default() };
            k.db.set_now(now).unwrap();
            assert!(k.engine.live_can_open(car).is_some());
        }
        let stored = |car: CarId| {
            let n = engine::query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept).unwrap();
            assert_eq!(n.state, "parked");
            n.since_ms
        };
        // (gear 4 D, 1 P; charge status 3 charging, 4 complete)
        let shown = |car: CarId, t: u64, gear: f64, status: f64| {
            let frames = [live_frame(t, &[("DI_gear", gear)]), live_frame(t, &[("BMS_uiChargeStatus", status)])];
            assert!(k.engine.live_can_frames(car, &frames));
            let n = engine::query::now::shown_view(&k.engine, car).unwrap();
            assert_eq!(n.live.map(|l| l.state), Some("live"));
            (n.state, n.since_ms)
        };
        let [drove, stood, charged] = cars;
        assert_eq!(shown(drove, t0, 4.0, 4.0), ("driving", Some(t0)));
        assert_eq!(shown(drove, t0 + 5_000, 4.0, 4.0), ("driving", Some(t0)));
        assert_eq!(shown(drove, t0 + 10_000, 1.0, 4.0), ("parked", Some(t0 + 10_000)));
        assert_eq!(shown(drove, t0 + 15_000, 1.0, 4.0), ("parked", Some(t0 + 10_000)), "not the newest frame's time");
        // driving again, then a gap longer than the fresh window, then in P: when it stopped is not known
        assert_eq!(shown(drove, t0 + 20_000, 4.0, 4.0), ("driving", Some(t0 + 20_000)));
        assert_eq!(shown(drove, t0 + 40_000, 1.0, 4.0), ("parked", stored(drove)), "after a gap");
        assert_eq!(shown(stood, t0, 1.0, 4.0), ("parked", stored(stood)));
        assert_eq!(shown(stood, t0 + 5_000, 1.0, 4.0), ("parked", stored(stood)), "parked as the stream began");
        assert_eq!(shown(charged, t0, 1.0, 3.0), ("charging", Some(t0)));
        assert_eq!(shown(charged, t0 + 5_000, 1.0, 4.0), ("parked", Some(t0 + 5_000)), "a charge that ended");
    });
}

/// All cars shows what the Overview shows: the live stream's charge power, battery % and state over an older reading
/// of the Tesla API's, and what it shows once the stream stopped. A sold car is shown as stored.
#[test]
fn the_list_of_cars_shows_the_live_values_the_overview_shows() {
    rt().block_on(async {
        let fresh = 1_500u64;
        let k = kit_with(Options { workers: 2, live_now_fresh_ms: fresh, ..Options::default() });
        let car = api_car(&k, "XP7YGCEK0RS");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        // the last stored reading: charging at 2 kW (at the charger), 61 %
        let at_ms = now_ms() - 20_000;
        let sample = model::Sample {
            t_ms: at_ms,
            gear: Some(model::Gear::P),
            charging: Some(true),
            charge_kind: Some(model::ChargeKind::Ac),
            charge_power_kw: Some(2.0),
            soc: Some(61.0),
            ..Default::default()
        };
        let now = model::Now { car, at_ms, state: Some(model::State::Online), sample, ..Default::default() };
        k.db.set_now(now).unwrap();
        let both = || {
            let n = engine::query::now::shown_view(&k.engine, car).unwrap();
            let l = query_cars(&k.engine, car);
            assert_eq!(l.now.state, n.state);
            assert_eq!(l.now.since_ms, n.since_ms);
            assert_eq!(l.now.at_ms, n.at_ms);
            assert_eq!(l.now.soc_pct, n.soc_pct.map(|v| v.value));
            assert_eq!(l.now.plugged, n.charge.plugged.map(|v| v.value));
            assert_eq!(l.now.charge_power_kw, n.charge.power_kw.map(|v| v.value));
            (l.now.state, l.now.charge_power_kw)
        };
        assert_eq!(both(), ("charging", Some(2.0)));
        // the stream's frames: 400 V at -2.75 A, 1.1 kW into the pack, and the cable in
        let t = now_ms();
        let frames = [
            live_frame(t, &[("DI_gear", 1.0)]),
            live_frame(t, &[("BMS_uiChargeStatus", 3.0)]),
            live_frame(t, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", -2.75)]),
            live_frame(t, &[("CP_chargeCableState", 2.0)]),
        ];
        assert!(k.engine.live_can_frames(car, &frames));
        assert_eq!(both(), ("charging", Some(1.1)));
        let s = engine::query::fleet::summary(&k.engine, &[car]).unwrap();
        assert_eq!((s.by_state.charging, s.stale), (1, 0));
        // the stream stops: still the same on both
        tokio::time::sleep(std::time::Duration::from_millis(fresh + 300)).await;
        assert_eq!(both().0, "charging");
        // sold: no stream over it
        let version = engine::query::fleet::car(&k.engine, car).unwrap().version;
        let body = serde_json::json!({ "version": version, "sold": true });
        engine::query::fleet::patch_car(&k.engine, car, body.as_object().unwrap()).unwrap();
        assert_eq!(query_cars(&k.engine, car).now.charge_power_kw, Some(2.0));
    });
}

/// The car's item in the list of cars.
fn query_cars(e: &Engine, car: CarId) -> engine::query::fleet::CarItem {
    let list = engine::query::fleet::cars(e, &[car], &Default::default(), &engine::query::Paging::default()).unwrap();
    list.items.into_iter().next().unwrap()
}

/// The live feed reads what the car does by the one rule (`live::drives`): CAN frames in P at 1.6 km/h with an
/// 11.6 kW charge show the car charging on the Overview, with that power and the energy still to add, since the frames
/// began to say so; P at 1.6 km/h with no charge going on is parked, never driving.
#[test]
fn the_overviews_live_frames_in_park_with_a_km_h_or_two_are_charging_or_parked() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RJ");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        let t0 = now_ms() - 6_000;
        let frames = |t: u64, status: f64, amps: f64| {
            [
                live_frame(t, &[("DI_gear", 1.0)]),
                live_frame(t, &[("DI_vehicleSpeed", 1.6)]),
                live_frame(t, &[("BMS_uiChargeStatus", status)]),
                live_frame(t, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]),
                live_frame(t, &[("BMS_energyToChargeComplete", 20.0)]),
            ]
        };
        // charging (BMS_CHARGING), 400 V at -29 A into the pack
        assert!(k.engine.live_can_frames(car, &frames(t0, 3.0, -29.0)));
        assert!(k.engine.live_can_frames(car, &frames(t0 + 1_000, 3.0, -29.0)));
        let v = k.engine.live_can_now(car).unwrap();
        assert_eq!((v.sample.gear, v.sample.charging), (Some(model::Gear::P), Some(true)), "{:?}", v.sample);
        assert!(v.sample.speed_kmh.is_some_and(|s| s > 1.0), "{:?}", v.sample.speed_kmh);
        assert_eq!(v.doing_since_ms, Some(t0));
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!((n.state, n.driving, n.live.map(|l| l.state)), ("charging", false, Some("live")));
        assert_eq!(n.since_ms, Some(t0));
        let power = n.charge.power_kw.map(|p| (p.value, p.origin)).unwrap();
        assert!((power.0 - 11.6).abs() < 0.05 && power.1 == Origin::SmoLive, "{power:?}");
        assert!(n.charge.to_full_kwh.is_some(), "{:?}", n.charge);
        // the charge stops (BMS_CHARGE_COMPLETE); still P at 1.6 km/h: parked
        let t1 = t0 + 2_000;
        assert!(k.engine.live_can_frames(car, &frames(t1, 4.0, 0.5)));
        let v = k.engine.live_can_now(car).unwrap();
        assert_eq!(v.sample.charging, Some(false), "{:?}", v.sample);
        assert_eq!(v.doing_since_ms, Some(t1));
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!((n.state, n.driving), ("parked", false));
        assert!(n.charge.to_full_kwh.is_none(), "{:?}", n.charge);
    });
}

/// The stream carries every CAN value the Overview shows, not the battery % alone: decoded from the frames as a log's
/// are, a door, Sentry, Tow mode, the charge cable, the odometer and the tyres (0x219's pages, put in wheel order by
/// their locations) are the stream's on the Overview while it comes, and the stored Now's again when it stops. Never
/// a position.
#[test]
fn the_overview_shows_the_streams_doors_modes_cable_odometer_and_tyres() {
    rt().block_on(async {
        let fresh = 1_500u64;
        let k = kit_with(Options { workers: 2, live_now_fresh_ms: fresh, ..Options::default() });
        let car = api_car(&k, "XP7YGCEK0RK");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        let ids = k.engine.live_can_open(car).unwrap();
        for id in [0x102, 0x219, 0x284, 0x25D, 0x293, 0x3F3] {
            assert!(ids.iter().any(|(i, _)| *i == id), "{id:x}: {ids:x?}");
        }
        let t = now_ms();
        let mut frames = vec![
            live_frame(t, &[("VCLEFT_frontLatchStatus", 1.0)]),
            live_frame(t, &[("UIsentryMode284", 1.0), ("UIserviceMode284", 1.0), ("UIserviceModePlus284", 1.0)]),
            live_frame(t, &[("UI_trailerMode", 1.0)]),
            live_frame(t, &[("CP_chargeCableState", 2.0)]),
            live_frame(t, &[("UI_odometer", 12_345.6)]),
        ];
        // (the four pressures on page 5, each slot's wheel on pages 0 to 3)
        frames.push(live_frame(
            t,
            &[
                ("VCSEC_TPMSPressure0", 2.9),
                ("VCSEC_TPMSPressure1", 2.875),
                ("VCSEC_TPMSPressure2", 2.8),
                ("VCSEC_TPMSPressure3", 2.825),
            ],
        ));
        for slot in 0..4 {
            let l = format!("VCSEC_TPMSLocation{slot}");
            frames.push(live_frame(t, &[(l.as_str(), slot as f64)]));
        }
        assert!(k.engine.live_can_frames(car, &frames));
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!(n.live.as_ref().map(|l| l.state), Some("live"));
        let flag = |v: &serde_json::Value| (v["value"].as_bool(), v["sources"][0]["kind"].as_str().map(str::to_owned));
        let live = Some("smo_live".to_owned());
        assert_eq!(flag(&n.flags["doors"]["fl"]), (Some(true), live.clone()));
        assert_eq!(flag(&n.flags["sentry"]), (Some(true), live.clone()));
        assert_eq!(flag(&n.flags["service_mode"]), (Some(true), live.clone()));
        assert_eq!(flag(&n.flags["service_mode_plus"]), (Some(true), live.clone()));
        assert_eq!(flag(&n.flags["tow_mode"]), (Some(true), live));
        assert_eq!(n.charge.plugged.map(|p| (p.value, p.origin)), Some((true, Origin::SmoLive)));
        assert_eq!(n.odometer_km.map(|o| (o.value, o.origin)), Some((12_345.6, Origin::SmoLive)));
        assert_eq!(n.tyres_kpa.map(|v| v.map(|v| v.value)), [Some(290.0), Some(287.5), Some(280.0), Some(282.5)]);
        assert!(n.tyres_slots_mapped);
        assert!(n.awake_reasons.contains(&"sentry") && n.awake_reasons.contains(&"door_open"), "{:?}", n.awake_reasons);
        assert!(n.location.is_none(), "never a position");
        // the stream stops: the stored Now's own values (this car has none of these)
        tokio::time::sleep(std::time::Duration::from_millis(fresh + 300)).await;
        let n = engine::query::now::shown_view(&k.engine, car).unwrap();
        assert_eq!(n.live.as_ref().map(|l| l.state), Some("stopped"));
        assert!(n.flags["doors"]["fl"].is_null() && n.flags["sentry"].is_null(), "{}", n.flags);
        assert_eq!((n.charge.plugged, n.odometer_km, n.tyres_kpa), (None, None, [None; 4]));
    });
}

// ---- the live values are never stored: the same data with frames on and off, and a full rebuild, store the same ----

use dbc::{Mux, Profile, Signal};
use sha2::{Digest, Sha256};

const KEY: &str = "c0ffeec0ffef";
/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;

fn signal(series: &str) -> &'static Signal {
    Profile::Tesla3Y.dbc().messages.values().flat_map(|m| m.signals.iter()).find(|s| s.series == series).unwrap()
}

fn put(bytes: &mut [u8], sig: &Signal, value: f64) {
    let mut raw = ((value - sig.offset) / sig.factor).round() as i64;
    if raw < 0 {
        raw += 1i64 << sig.length;
    }
    let mut set = |bit: u32, on: bool| {
        if on {
            bytes[(bit >> 3) as usize] |= 1 << (bit & 7);
        }
    };
    if sig.little {
        for i in 0..sig.length {
            set(sig.start + i, (raw >> i) & 1 == 1);
        }
    } else {
        let mut bit = sig.start;
        for i in (0..sig.length).rev() {
            set(bit, (raw >> i) & 1 == 1);
            bit = if bit & 7 == 0 { bit + 15 } else { bit - 1 };
        }
    }
}

/// One message with these signals: its id, bus (0 vehicle, 1 chassis) and bytes.
fn message(values: &[(&str, f64)]) -> (u32, u8, Vec<u8>) {
    let first = signal(values[0].0);
    let msg = &Profile::Tesla3Y.dbc().messages[&first.message_id];
    let mut bytes = vec![0u8; msg.size as usize];
    for &(series, v) in values {
        let sig = signal(series);
        if let (Mux::Value(m), Some(i)) = (sig.mux, msg.mux) {
            put(&mut bytes, &msg.signals[i], m as f64);
        }
        put(&mut bytes, sig, v);
    }
    (msg.id, u8::from(msg.bus != "VehicleBus"), bytes)
}

fn log_line(t_ms: u64, values: &[(&str, f64)]) -> String {
    let (id, bus, bytes) = message(values);
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) can{bus} {id:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000)
}

fn live_frame(t_ms: u64, values: &[(&str, f64)]) -> logfmt::Frame {
    let (id, bus, bytes) = message(values);
    let mut data = [0u8; 64];
    data[..bytes.len()].copy_from_slice(&bytes);
    logfmt::Frame { time_us: t_ms * 1000, bus, id, extended: false, len: bytes.len() as u8, data }
}

/// SMO's log of minute `i`: driving at 36 km/h in minutes 2 to 4, parked around them.
fn smo_minute(i: u64) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0 + i * 60_000;
    let moving = (2..5).contains(&i);
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        log += &log_line(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &log_line(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        log +=
            &log_line(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", if moving { 25.0 } else { 0.5 })]);
        if k % 10 == 0 {
            log += &log_line(t + 4, &[("UI_odometer", 12_345.0 + i as f64)]);
            log += &log_line(t + 5, &[("SOCUI292", 70.0 - i as f64 / 10.0)]);
        }
    }
    let name = format!("{KEY}_20260101T00{i:02}00Z_{}.log.xz", i + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": "rotate",
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

async fn send_smo(k: &Kit, i: u64) {
    let (name, log, side) = smo_minute(i);
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

/// The Tesla API's readings of minutes `i` to `i + 1`, every 10 s.
fn api_readings(i: u64) -> Vec<model::Sample> {
    (0..6)
        .map(|n| {
            let t = T0 + i * 60_000 + n * 10_000 + 5_000;
            let moving = (2..5).contains(&i);
            model::Sample {
                t_ms: t,
                speed_kmh: moving.then_some(36.0),
                gear: moving.then_some(model::Gear::D),
                soc: Some(70.0),
                range_km: Some(200.0),
                inside_temp_c: Some(21.5),
                outside_temp_c: Some(12.0),
                ..model::Sample::default()
            }
        })
        .collect()
}

/// Everything stored of the car: its Now, the Now's notes, its rows, and every record of the store, namespace by
/// namespace and key by key, as bytes.
fn stored(k: &Kit, car: CarId) -> (String, Vec<(String, String, Vec<u8>)>) {
    let all = db::Query { limit: db::MAX_PAGE, ..db::Query::default() };
    let now = k.db.entry(car).unwrap().and_then(|x| x.summary.now);
    let notes = k.engine.now_notes_for_tests(car);
    let rows = serde_json::json!({
        "now": now,
        "now_at": notes.0,
        "now_from": notes.1,
        "drives": k.db.list::<model::Drive>(car, &all).unwrap().items,
        "charges": k.db.list::<model::Charge>(car, &all).unwrap().items,
        "states": k.db.list::<db::StateRow>(car, &all).unwrap().items,
        "updates": k.db.list::<db::UpdateRow>(car, &all).unwrap().items,
    });
    let kv = k.db.kv();
    let mut records = Vec::new();
    for ns in kv.usage().unwrap() {
        for key in kv.keys(&ns.namespace).unwrap() {
            if let Some(v) = kv.get(&ns.namespace, &key).unwrap() {
                records.push((ns.namespace.clone(), key, v));
            }
        }
    }
    records.sort();
    (serde_json::to_string_pretty(&rows).unwrap(), records)
}

async fn full_done(e: &Engine) {
    for _ in 0..12_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
            return;
        }
        e.full_rebuild_tick();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end");
}

/// The same logs and API data, with the car's live stream on its Overview (`frames`) or not: what is stored after
/// it, and after a full rebuild; and how many Nows with the live values over them were sent.
async fn run(
    frames: bool,
) -> ((String, Vec<(String, String, Vec<u8>)>), (String, Vec<(String, String, Vec<u8>)>), u64) {
    let k = kit_with(Options {
        workers: 2,
        api_rebuild_ms: 0,
        rebuild_settle_ms: 200,
        live_now_every_ms: 1_000,
        ..Options::default()
    });
    send_smo(&k, 0).await;
    k.engine.idle().await;
    let car = k.db.car_for_key(KEY).unwrap().unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut rx = k.engine.subscribe();
    let streaming = frames.then(|| {
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some());
        let (e, stop) = (k.engine.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut i = 0u64;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                let t = now_ms();
                let f = [
                    live_frame(t, &[("DI_vehicleSpeed", 50.0 + (i % 7) as f64)]),
                    live_frame(t, &[("DI_gear", 4.0)]),
                    live_frame(t, &[("BattVoltage132", 390.0), ("SmoothBattCurrent132", 40.0)]),
                    live_frame(t, &[("SOCUI292", 55.0)]),
                    inlet(t, 23.0),
                ];
                e.live_can_frames(car, &f);
                i += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
    });
    for i in 1..7 {
        send_smo(&k, i).await;
        k.engine.api_points(car, api_readings(i), Vec::new());
        k.engine.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta { at_ms: T0 + i * 60_000 + 30_000, charge_limit_soc: Some(80.0), ..Default::default() },
        );
        k.engine.idle().await;
        if frames {
            // (the Overview's Nows go meanwhile)
            tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        }
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    let before = stored(&k, car);
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    full_done(&k.engine).await;
    let after = stored(&k, car);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(h) = streaming {
        h.join().unwrap();
    }
    let mut live = 0;
    while let Ok(ev) = rx.try_recv() {
        if let Event::Now { car: c, now, .. } = ev
            && c == car
            && now.speed_kph.is_some_and(|v| v.origin == Origin::SmoLive)
        {
            live += 1;
        }
    }
    (before, after, live)
}

/// A record as data: a JSON record with the server's own clock taken out (when it worked on or received something,
/// how long that took, a key made of those: the data's own times are all from the first minutes of 2026, the run's
/// are now), else its bytes.
fn data_of(bytes: &[u8]) -> serde_json::Value {
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                // (a "stamp" is a key of what a kept reading was worked out from, the server's times of it among it)
                m.retain(|k, _| !k.contains("took") && k != "stamp");
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            serde_json::Value::Number(n) if n.as_u64().is_some_and(|t| t > T0 + 30 * 86_400_000) => {
                *v = serde_json::Value::String("the server's clock".into());
            }
            _ => {}
        }
    }
    match serde_json::from_slice::<serde_json::Value>(bytes) {
        Ok(mut v) => {
            strip(&mut v);
            v
        }
        Err(_) => serde_json::Value::String(hex::encode(bytes)),
    }
}

#[test]
fn the_live_values_are_never_stored_with_frames_on_or_off_and_through_a_full_rebuild() {
    rt().block_on(async {
        let (on_before, on_after, live) = run(true).await;
        let (off_before, off_after, none) = run(false).await;
        assert!(live >= 5, "the Overview got the live values: {live}");
        assert_eq!(none, 0);
        for (what, on, off) in
            [("after the data", &on_before, &off_before), ("after a full rebuild", &on_after, &off_after)]
        {
            assert_eq!(on.0, off.0, "the Now, its notes and the rows {what}");
            let keys =
                |x: &Vec<(String, String, Vec<u8>)>| x.iter().map(|(n, k, _)| format!("{n}/{k}")).collect::<Vec<_>>();
            assert_eq!(keys(&on.1), keys(&off.1), "the records {what}");
            let differ: Vec<String> =
                on.1.iter()
                    .zip(off.1.iter())
                    .filter(|((_, _, a), (_, _, b))| data_of(a) != data_of(b))
                    .map(|((n, k, a), (_, _, b))| {
                        format!("{n}/{k}: {} vs {}", String::from_utf8_lossy(a), String::from_utf8_lossy(b))
                    })
                    .collect();
            assert!(differ.is_empty(), "records {what}:\n{}", differ.join("\n"));
            assert!(!on.0.contains("smo_live"));
            assert!(on.1.iter().all(|(_, _, v)| !v.windows(8).any(|w| w == b"smo_live")));
        }
        assert!(on_before.0.contains("\"now\""));
    });
}

// ---- what the Overview's Now costs on a car with a long history ----

/// The Tesla API's readings of one day ending `days_ago` days before `end`, every 30 s: parked, three drives of
/// 40 min, and a charge in the evening (still under way on the last day).
fn api_day(end: u64, days_ago: u64, odo: &mut f64, soc: &mut f64) -> Vec<model::Sample> {
    let start = end - (days_ago + 1) * 86_400_000;
    let mut v = Vec::new();
    for n in 0..2_880u64 {
        let t = start + n * 30_000;
        let minute = n / 2;
        let driving = [(7 * 60, 7 * 60 + 40), (12 * 60, 12 * 60 + 40), (17 * 60, 17 * 60 + 40)]
            .iter()
            .any(|(a, b)| (*a..*b).contains(&minute));
        let charging = (19 * 60..23 * 60).contains(&minute) || (days_ago == 0 && minute >= 19 * 60);
        if driving {
            *odo += 0.5;
            *soc = (*soc - 0.1).max(10.0);
        }
        if charging {
            *soc = (*soc + 0.12).min(90.0);
        }
        v.push(model::Sample {
            t_ms: t,
            lat: Some(10.0 + (*odo % 7.0) / 100.0),
            lon: Some(-30.0),
            speed_kmh: driving.then_some(60.0),
            gear: Some(if driving { model::Gear::D } else { model::Gear::P }),
            odometer_km: Some(*odo),
            soc: Some(*soc),
            range_km: Some(*soc * 4.5),
            battery_power_kw: Some(if driving {
                15.0
            } else if charging {
                -11.0
            } else {
                0.2
            }),
            charging: Some(charging),
            charge_kind: charging.then_some(model::ChargeKind::Ac),
            charge_power_kw: charging.then_some(11.0),
            inside_temp_c: Some(21.0),
            outside_temp_c: Some(12.0),
            ..model::Sample::default()
        });
    }
    v
}

fn timed(n: usize, mut f: impl FnMut()) -> (f64, f64, f64) {
    let mut us: Vec<f64> = (0..n)
        .map(|_| {
            let t = std::time::Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    us.sort_by(f64::total_cmp);
    (us.iter().sum::<f64>() / n as f64, us[n / 2], us[n - 1])
}

/// Not a check: prints what a Now as stored and as the Overview shows it cost per call on a car with 120 days of
/// history (run it on its own, `--ignored --nocapture`; building the history takes about a quarter of an hour in a
/// debug build), and what that is at most for 256 cars streaming at once, four Nows a second each, on one thread.
#[test]
#[ignore]
fn measure_the_overviews_now_on_a_long_history() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 0, ..Options::default() });
        let car = api_car(&k, "XP7YGCEK0RF");
        let end = now_ms() - 60_000;
        let (mut odo, mut soc) = (10_000.0, 80.0);
        let began = std::time::Instant::now();
        for d in (0..120).rev() {
            let s = api_day(end, d, &mut odo, &mut soc);
            let (a, b) = (s[0].t_ms, s[s.len() - 1].t_ms + 30_000);
            let span = timeline::ApiSpan {
                start_ms: a,
                end_ms: b,
                state: timeline::ApiState::Online,
                data: true,
                inputs: model::Inputs::NONE,
            };
            k.engine.api_points(car, s, vec![span]);
            if d % 10 == 0 {
                k.engine.idle().await;
            }
        }
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let drives = k.db.count::<model::Drive>(car).unwrap();
        let charges = k.db.count::<model::Charge>(car).unwrap();
        let states = k.db.count::<db::StateRow>(car).unwrap();
        eprintln!("history: {drives} drives, {charges} charges, {states} state spans, built in {:?}", began.elapsed());
        let e = k.engine.clone();
        let n = 200;
        tokio::task::block_in_place(|| {
            let stored = engine::query::now::now_view(&e, car, engine::query::vehicle::BuildRead::Kept).unwrap();
            eprintln!("stored Now: state {}, at {:?}", stored.state, stored.at_ms);
            let (mean, p50, max) = timed(n, || {
                engine::query::now::now_view(&e, car, engine::query::vehicle::BuildRead::Kept).unwrap();
            });
            eprintln!("now_view: mean {mean:.0} µs, p50 {p50:.0} µs, max {max:.0} µs");
            // opted in, its stream fresh and charging: the Overview's Now with the charge's history worked out again
            e.set_live_now_cars([car]);
            assert!(e.live_can_open(car).is_some());
            let feed = |e: &Engine| {
                let t = now_ms();
                e.live_can_frames(
                    car,
                    &[
                        live_frame(t, &[("SOCUI292", 60.0)]),
                        live_frame(t, &[("BattVoltage132", 390.0), ("SmoothBattCurrent132", -28.0)]),
                        inlet(t, 23.0),
                    ],
                );
            };
            feed(&e);
            let shown = engine::query::now::shown_view(&e, car).unwrap();
            eprintln!("shown Now: state {}, live {:?}", shown.state, shown.live.as_ref().map(|l| l.state));
            let (mean, p50, max) = timed(n, || {
                feed(&e);
                engine::query::now::shown_view(&e, car).unwrap();
            });
            eprintln!("shown_view (live, charging): mean {mean:.0} µs, p50 {p50:.0} µs, max {max:.0} µs");
            let (smean, _, _) = timed(n, || {
                serde_json::to_value(&shown).unwrap();
            });
            eprintln!("its JSON (the site's forwarder, per Now): mean {smean:.0} µs");
            // (the tick reads the stored Now under the live values once a second, the overlay four times: this counts
            // each of the four Nows a second as a whole one, the most it can take)
            let per_s = 4.0 * 256.0 * mean / 1e6;
            eprintln!(
                "256 cars streaming, four Nows a second each: at most {per_s:.2} s of work a second ({:.0} % of a thread)",
                per_s * 100.0
            );
        });
    });
}
