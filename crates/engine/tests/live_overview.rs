#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Overview's live feed through the engine: a car opted in has its Now sent with its live CAN stream's values over
//! it, by one path (whatever sends the Now), about every 5 s while frames come, once more when they stop, never
//! stored. Made-up values; no network.

use engine::{Engine, Event, Options};
use ingest::Store;
use model::{CarId, Input, Origin};
use std::sync::Arc;
use tokio::sync::broadcast;

struct Kit {
    _dir: tempfile::TempDir,
    engine: Engine,
}

fn kit_with(opts: Options) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let engine = Engine::new(db, store, opts);
    engine.start().unwrap();
    Kit { _dir: dir, engine }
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
        if let Event::Now { car: c, now, shown_only } = ev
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
        let nows = nows_of(&mut rx, car);
        assert!(!nows.is_empty(), "the reading's Now");
        for n in &nows {
            assert_eq!(*n, (false, Some("live"), Some((21.5, Origin::SmoLive))), "{nows:?}");
        }
    });
}

#[test]
fn a_now_of_the_live_values_alone_is_no_stored_now_for_mqtt() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k, "XP7YGCEK0RC");
        let now = Box::new(engine::query::now::now_view(&k.engine, car).unwrap());
        // (MQTT publishes the car's stored Now again for what `stored_now_of` names, and nothing else)
        assert_eq!(Event::Now { car, now: now.clone(), shown_only: false }.stored_now_of(), Some(car));
        assert_eq!(Event::Now { car, now, shown_only: true }.stored_now_of(), None);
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
        if let Event::Now { car: c, now, shown_only: true } = ev {
            assert_eq!(c, car, "a car not opted in gets no Now of live values");
            out.push((began.elapsed().as_millis(), now.live.map_or("none", |l| l.state)));
        }
    }
}

#[test]
fn an_opted_in_cars_now_goes_at_once_then_every_few_seconds_then_once_when_its_stream_stops() {
    rt().block_on(async {
        let (every, fresh) = (2_000u64, 3_000u64);
        let k =
            kit_with(Options { workers: 2, live_now_every_ms: every, live_now_fresh_ms: fresh, ..Options::default() });
        let car = api_car(&k, "XP7YGCEK0RD");
        let other = api_car(&k, "XP7YGCEK0RE");
        k.engine.idle().await;
        k.engine.set_live_now_cars([car]);
        assert!(k.engine.live_can_open(car).is_some() && k.engine.live_can_open(other).is_some());
        let mut rx = k.engine.subscribe();
        let began = std::time::Instant::now();
        let mut got = Vec::new();
        // 10 frames a second for 7 s, of both cars (only one opted in)
        for i in 0..70u64 {
            let t = now_ms();
            assert!(k.engine.live_can_frames(car, &[inlet(t, 20.0 + (i % 10) as f64 / 8.0)]));
            assert!(k.engine.live_can_frames(other, &[inlet(t, 20.0)]));
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            pushes_of(&mut rx, car, began, &mut got);
        }
        assert!(got.iter().all(|(_, s)| *s == "live"), "{got:?}");
        assert!(got[0].0 <= 1_000, "the first at once: {got:?}");
        // at most one a slot: none closer than half the time between them, and about every 2 s
        assert!(got.windows(2).all(|w| w[1].0 - w[0].0 >= u128::from(every / 2)), "{got:?}");
        assert!((3..=5).contains(&got.len()), "{got:?}");
        // the stream stops: once, as stopped, within the fresh window and a tick
        let last_frame = began.elapsed().as_millis();
        let before = got.len();
        while began.elapsed().as_millis() < last_frame + u128::from(fresh) + 2_500 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            pushes_of(&mut rx, car, began, &mut got);
        }
        let stopped: Vec<_> = got[before..].iter().filter(|(_, s)| *s == "stopped").collect();
        assert_eq!(stopped.len(), 1, "{got:?}");
        assert!(stopped[0].0 - last_frame <= u128::from(fresh) + 1_100, "{got:?}");
        // (a Now of the last frames may still go as live before it; nothing after it)
        assert_eq!(got.last().map(|(_, s)| *s), Some("stopped"), "{got:?}");
        // and comes again: at once
        let back = began.elapsed().as_millis();
        let before = got.len();
        assert!(k.engine.live_can_frames(car, &[inlet(now_ms(), 22.0)]));
        while got.len() == before && began.elapsed().as_millis() < back + 2_000 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            pushes_of(&mut rx, car, began, &mut got);
        }
        assert_eq!(got.get(before).map(|(_, s)| *s), Some("live"), "{got:?}");
        assert!(got[before].0 - back <= 1_000, "{got:?}");
        let st = k.engine.live_now_stats();
        assert_eq!((st.cars, st.stopped, st.failed), (1, 1, 0), "{st:?}");
        assert!(st.tick_last_ms.is_some());
    });
}
