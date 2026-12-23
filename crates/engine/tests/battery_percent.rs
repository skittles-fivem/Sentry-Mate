#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The battery % shown is the car's own figure (made-up values, no network): the screen's on CAN, else an API
//! input's `battery_level` once the screen has been silent a while, never Sentry Mate's estimate; the Now, the
//! Battery page's Now and the chart's battery line say the same.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, series::SeriesQuery};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::{CarId, Input, Sample};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const KEY: &str = "c0ffeec0ffee";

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

fn frame(t_ms: u64, values: &[(&str, f64)]) -> String {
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
    let iface = if msg.bus == "VehicleBus" { "can0" } else { "can1" };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) {iface} {:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000, msg.id)
}

/// SMO's log of minute `i` from `t0` of a parked car after a battery health test's charge: with `screen` the screen
/// shows 99 (`UI_uSOE` 99, `SOCUI292` 100); always the pack's energy over the pack it measured again gives 93 %
/// (72.75 kWh left of 78 with a buffer of 3).
fn minute(t0: u64, i: u64, screen: bool) -> (String, Vec<u8>, Vec<u8>) {
    let start = t0 + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..60u64 {
        let t = start + 10 + k * 1000;
        log += &frame(t, &[("BMS_uiChargeStatus", 4.0)]);
        log += &frame(t + 1, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 0.0)]);
        if screen {
            log += &frame(t + 2, &[("SOCUI292", 100.0)]);
            log += &frame(t + 3, &[("UI_uSOE", 99.0)]);
        }
        log += &frame(t + 4, &[("BMS_nominalFullPackEnergy", 78.0), ("BMS_nominalEnergyRemaining", 72.75)]);
        log += &frame(t + 5, &[("BMS_energyBuffer", 3.0)]);
    }
    packed(log, start, i)
}

/// A minute's log as SMO uploads it: its name, the packed log and its side file.
fn packed(log: String, start: u64, i: u64) -> (String, Vec<u8>, Vec<u8>) {
    let stamp = chrono::DateTime::from_timestamp_millis(start as i64).unwrap().format("%Y%m%dT%H%M%SZ");
    let name = format!("{KEY}_{stamp}_{}.log.xz", i + 1);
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

struct Kit {
    _dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 200, ..Options::default() };
    let engine = Engine::new(db.clone(), store.clone(), opts);
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { _dir: dir, store, judge, engine, db }
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

async fn put_up(k: &Kit, (name, log, side): (String, Vec<u8>, Vec<u8>)) {
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn wall_ms() -> u64 {
    u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap()
}

/// SMO's minutes `from..to` of the log that starts at `t0`.
async fn logs(k: &Kit, t0: u64, minutes: std::ops::Range<u64>, screen: bool) {
    for i in minutes {
        let (name, log, side) = minute(t0, i, screen);
        upload(k, &name, &log).await;
        upload(k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
}

/// An API input's level at each time.
fn levels(k: &Kit, car: CarId, input: Input, at: &[(u64, f64)]) {
    let samples = at.iter().map(|&(t_ms, v)| Sample { t_ms, soc: Some(v), ..Sample::default() }).collect();
    k.engine.feed_points(input, car, samples, Vec::new());
}

/// The battery % of the Now, of the Battery page's Now, and the values of the chart's battery line in `[a, b)`.
fn shown(k: &Kit, car: CarId, a: u64, b: u64) -> (serde_json::Value, serde_json::Value, Vec<Option<f64>>) {
    tokio::task::block_in_place(|| {
        let now = json(&query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept).unwrap());
        let bat = json(&query::battery::battery(&k.engine, car).unwrap());
        let q = SeriesQuery {
            fields: vec!["soc_pct".into()],
            from_ms: Some(a),
            to_ms: Some(b),
            max_points: Some(2_000),
            ..SeriesQuery::default()
        };
        let s = json(&query::series::series(&k.engine, car, &q, wall_ms()).unwrap());
        let line = s["data"]["values"]["soc_pct"]
            .as_array()
            .or_else(|| s["values"]["soc_pct"].as_array())
            .unwrap_or_else(|| panic!("{s}"))
            .iter()
            .map(serde_json::Value::as_f64)
            .collect();
        (now, bat, line)
    })
}

fn bat_now(bat: &serde_json::Value) -> (serde_json::Value, serde_json::Value) {
    let b = if bat.get("data").is_some() { &bat["data"] } else { bat };
    (b["soc_pct"].clone(), b["usable_soc_pct"].clone())
}

#[test]
fn the_screens_99_stays_through_the_estimate_and_newer_api_levels_and_every_view_says_the_same() {
    rt().block_on(async {
        let k = kit();
        let t0 = wall_ms() - 20 * 60_000;
        logs(&k, t0, 0..6, true).await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        // the API inputs' levels, each newer than the screen's newest second (and some in between), over the
        // six minutes and up to nine minutes after: a stale 80 sent again with new times and a lagging 95
        let end = t0 + 6 * 60_000;
        let api: Vec<(u64, f64)> =
            (0..15).map(|j| (t0 + 30_000 + j * 60_000, if j % 2 == 0 { 80.0 } else { 95.0 })).collect();
        levels(&k, car, Input::TeslamateLocal, &api.iter().copied().filter(|x| x.1 == 80.0).collect::<Vec<_>>());
        levels(&k, car, Input::TeslaApi, &api.iter().copied().filter(|x| x.1 == 95.0).collect::<Vec<_>>());
        k.engine.idle().await;
        assert!(api.iter().any(|x| x.0 > end), "levels newer than the screen's");
        let (now, bat, line) = shown(&k, car, t0, end + 9 * 60_000);
        assert_eq!(now["soc_pct"]["value"], 99.0, "{}", now["soc_pct"]);
        // the Battery page's Now says what the Now says, and no "usable" line under a usable % the same as it
        let (soc, usable) = bat_now(&bat);
        assert_eq!(soc, now["soc_pct"]["value"]);
        assert_eq!(usable, 99.0);
        let vals: Vec<f64> = line.iter().flatten().copied().collect();
        assert!(!vals.is_empty());
        assert!(vals.iter().all(|v| (*v - 99.0).abs() < 1e-9), "{line:?}");
    });
}

#[test]
fn an_api_level_shows_once_the_screen_has_been_silent_ten_minutes_and_the_screen_again_once_back() {
    rt().block_on(async {
        let k = kit();
        let t0 = wall_ms() - 60 * 60_000;
        logs(&k, t0, 0..2, true).await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let last = t0 + 2 * 60_000;
        // the Tesla API's level 12 and 13 minutes after the screen's last second
        levels(&k, car, Input::TeslaApi, &[(last + 12 * 60_000, 97.0), (last + 13 * 60_000, 97.0)]);
        k.engine.idle().await;
        let (now, bat, line) = shown(&k, car, t0, last + 14 * 60_000);
        assert_eq!(now["soc_pct"]["value"], 97.0, "{}", now["soc_pct"]);
        assert_eq!(now["soc_pct"]["sources"][0]["kind"], "tesla_api", "{}", now["soc_pct"]);
        assert_eq!(bat_now(&bat).0, 97.0);
        let vals: Vec<f64> = line.iter().flatten().copied().collect();
        assert_eq!(vals.first(), Some(&99.0));
        assert_eq!(vals.last(), Some(&97.0), "{line:?}");
        // the screen back
        logs(&k, t0, 20..21, true).await;
        let (now, bat, _) = shown(&k, car, t0, last + 30 * 60_000);
        assert_eq!(now["soc_pct"]["value"], 99.0, "{}", now["soc_pct"]);
        assert_eq!(bat_now(&bat).0, 99.0);
    });
}

/// A raw value that says "no reading" (named by the DBC, or read so by Sentry Mate) is not shown as one in the list
/// of signals nor charted; any other value is shown as sent.
#[test]
fn a_signal_the_car_has_no_reading_of_is_not_available() {
    rt().block_on(async {
        let k = kit();
        let t0 = wall_ms() - 20 * 60_000;
        let mut log = String::from("# canbridge v1 app=test\n");
        for s in 0..60u64 {
            let t = t0 + 10 + s * 1000;
            log += &frame(t, &[("BattVoltage132", 390.0), ("SmoothBattCurrent132", 0.0)]);
            log += &frame(t + 1, &[("VCSEC_TPMSTemperature0", 215.0)]);
            log += &frame(t + 2, &[("VCSEC_TPMSTemperature1", 18.0)]);
            log += &frame(t + 3, &[("CP_pinTemperature1", -55.0), ("CP_pinTemperature2", 255.0 * 0.803_922 - 55.0)]);
            log += &frame(t + 4, &[("v12vBattTemp261", -327.68)]);
            log += &frame(t + 5, &[("VCFRONT_IBSUnfilteredTemperature", -327.68)]);
            log += &frame(t + 6, &[("CP_boardTemperature", -50.0)]);
            log += &frame(t + 7, &[("VCFRONT_lccInletTempEstimate", -64.0)]);
            log += &frame(t + 8, &[("VCFRONT_HCML_highBeamTemp", 194.0)]);
            log += &frame(t + 9, &[("VCFRONT_HCMR_lowBeamSpotTemp", -43.0)]);
            log += &frame(t + 10, &[("FrontOilPumpFluidTemp396", -40.0), ("FrontOilPumpOilTempEst396", -5.0)]);
        }
        put_up(&k, packed(log, t0, 0)).await;
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        tokio::task::block_in_place(|| {
            let page = query::Paging::first(5000);
            let rows = query::signals::latest(&k.engine, car, None, &page).unwrap().body.items;
            let row = |series: &str| {
                let x = rows.iter().find(|x| x.series == series).unwrap_or_else(|| panic!("{series}"));
                (x.available, x.value)
            };
            assert_eq!(row("VCSEC_TPMSTemperature0"), (false, None));
            assert_eq!(row("VCSEC_TPMSTemperature1"), (true, Some(18.0)));
            assert_eq!((row("CP_pinTemperature1"), row("CP_pinTemperature2")), ((false, None), (false, None)));
            // temperatures none can be
            for series in [
                "v12vBattTemp261",
                "VCFRONT_IBSUnfilteredTemperature",
                "CP_boardTemperature",
                "VCFRONT_lccInletTempEstimate",
            ] {
                assert_eq!(row(series), (false, None), "{series}");
            }
            // what may be a real one: as sent
            for (series, v) in [
                ("VCFRONT_chillerInletTempEstimate", 0.0),
                ("VCFRONT_HCML_highBeamTemp", 194.0),
                ("VCFRONT_HCMR_lowBeamSpotTemp", -43.0),
                ("FrontOilPumpFluidTemp396", -40.0),
                ("FrontOilPumpOilTempEst396", -5.0),
            ] {
                assert_eq!(row(series), (true, Some(v)), "{series}");
            }
            let q = query::signals::SignalsQuery {
                series: ["CP_pinTemperature1", "VCSEC_TPMSTemperature1", "CP_boardTemperature"]
                    .map(String::from)
                    .to_vec(),
                from_ms: Some(t0),
                to_ms: Some(t0 + 60_000),
                max_points: Some(100),
            };
            let got = query::signals::signals(&k.engine, car, &q, wall_ms()).unwrap().body;
            assert!(got.values["CP_pinTemperature1"].iter().all(Option::is_none), "{got:?}");
            assert!(got.values["CP_boardTemperature"].iter().all(Option::is_none), "{got:?}");
            assert!(got.values["VCSEC_TPMSTemperature1"].iter().flatten().all(|v| *v == 18.0), "{got:?}");
            assert!(got.values["VCSEC_TPMSTemperature1"].iter().any(Option::is_some), "{got:?}");
        });
    });
}

#[test]
fn with_no_screen_figure_and_no_api_the_battery_percent_is_none_and_the_line_empty() {
    rt().block_on(async {
        let k = kit();
        let t0 = wall_ms() - 20 * 60_000;
        logs(&k, t0, 0..3, false).await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let (now, bat, line) = shown(&k, car, t0, t0 + 3 * 60_000);
        // (the pack's energy gives 93 %: Sentry Mate's estimate, never shown as the battery %)
        assert!(now["soc_pct"].is_null(), "{}", now["soc_pct"]);
        assert!(bat_now(&bat).0.is_null());
        assert!(line.iter().all(Option::is_none), "{line:?}");
        // the stored seconds keep the estimate for the figures worked out with it
        let pts =
            tokio::task::block_in_place(|| k.db.read_points::<Sample>(car, Input::Smo, t0, t0 + 3 * 60_000)).unwrap();
        let est = pts.iter().find_map(|p| p.soc.zip(p.soc_basis)).expect("an estimate");
        assert_eq!(((est.0 * 10.0).round() / 10.0, est.1), (93.0, model::SocBasis::BmsEnergy));
    });
}

#[test]
fn the_battery_level_chart_is_the_screens_99_not_a_mean_with_the_api_levels_in_the_same_bucket() {
    rt().block_on(async {
        let k = kit();
        // six minutes of the screen's 99 at 1 Hz, five minutes into an hour
        let hour = 3_600_000;
        let t0 = (wall_ms() - 2 * hour) / hour * hour + 5 * 60_000;
        logs(&k, t0, 0..6, true).await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        // in the same hour: the Tesla API's 95 and a stale 80 sent again with new times, during the screen's minutes
        // and up to nine minutes after its last second
        let api: Vec<(u64, f64)> =
            (0..15).map(|j| (t0 + 30_000 + j * 60_000, if j % 2 == 0 { 80.0 } else { 95.0 })).collect();
        levels(&k, car, Input::TeslamateLocal, &api.iter().copied().filter(|x| x.1 == 80.0).collect::<Vec<_>>());
        levels(&k, car, Input::TeslaApi, &api.iter().copied().filter(|x| x.1 == 95.0).collect::<Vec<_>>());
        k.engine.idle().await;
        let q = query::battery::LevelQuery {
            period: query::Period::new(Some(t0 - 5 * 60_000), Some(t0 + 55 * 60_000)),
            bucket: Some("hour".into()),
            moving: Some(false),
            window: None,
        };
        let level = tokio::task::block_in_place(|| query::battery::battery_level(&k.engine, car, &q, wall_ms()));
        let level = json(&level.unwrap());
        let b = if level.get("data").is_some() { &level["data"] } else { &level };
        let vals: Vec<f64> = b["buckets"].as_array().unwrap().iter().filter_map(|x| x["soc_pct"].as_f64()).collect();
        assert!(!vals.is_empty(), "{level}");
        assert!(vals.iter().all(|v| *v == 99.0), "{vals:?}");
    });
}

/// SMO's minute `i` of a parked car with a cold pack: 75 kWh full and 60 stored (80 %), `usable` kWh usable now on
/// 0x352's other page (`None`: the page is not sent); `UI_uSOE` reads 102, no reading.
fn cold_minute(t0: u64, i: u64, usable: Option<f64>) -> (String, Vec<u8>, Vec<u8>) {
    let start = t0 + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..60u64 {
        let t = start + 10 + k * 1000;
        log += &frame(t, &[("BMS_uiChargeStatus", 0.0)]);
        log += &frame(t + 1, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 0.0)]);
        log += &frame(t + 2, &[("SOCUI292", 80.0)]);
        log += &frame(t + 3, &[("UI_uSOE", 102.0)]);
        log += &frame(t + 4, &[("BMS_nominalFullPackEnergy", 75.0), ("BMS_nominalEnergyRemaining", 60.0)]);
        if let Some(u) = usable {
            log += &frame(t + 500, &[("BMS_energyBuffer", 3.0), ("BMS_expectedEnergyRemaining", u)]);
        }
    }
    packed(log, start, i)
}

/// The stored and the usable % of a Now (`{ value, .. }` pairs) or of a plain answer.
fn both(v: &serde_json::Value) -> (Option<f64>, Option<f64>) {
    let get = |k: &str| v[k]["value"].as_f64().or(v[k].as_f64());
    (get("soc_pct"), get("usable_soc_pct"))
}

/// The Battery page's.
fn both_bat(bat: &serde_json::Value) -> (Option<f64>, Option<f64>) {
    let (soc, usable) = bat_now(bat);
    (soc.as_f64(), usable.as_f64())
}

#[test]
fn a_cold_packs_usable_percent_is_on_the_now_the_battery_page_and_the_list_and_the_history_keeps_the_stored_one() {
    rt().block_on(async {
        let k = kit();
        let t0 = wall_ms() - 30 * 60_000;
        for i in 0..4 {
            put_up(&k, cold_minute(t0, i, Some(58.86))).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let listed = || {
            let l = tokio::task::block_in_place(|| {
                query::fleet::cars(&k.engine, &[car], &query::fleet::CarsQuery::default(), &query::Paging::default())
            });
            json(&l.unwrap())["items"][0]["now"].clone()
        };
        let (now, bat, line) = shown(&k, car, t0, t0 + 4 * 60_000);
        // 58.86 of 75 kWh: 78.48 %, to two decimals (so a page's whole % is 78, never 79 from a rounded 78.5)
        assert_eq!(both(&now), (Some(80.0), Some(78.48)), "{now}");
        assert_eq!(both_bat(&bat), (Some(80.0), Some(78.48)));
        assert_eq!(both(&listed()), (Some(80.0), Some(78.48)));
        // the stored energy, and the battery's line, are what they were
        assert_eq!(now["energy_remaining_kwh"]["value"], 60.0);
        assert!(line.iter().flatten().all(|v| *v == 80.0) && line.iter().flatten().count() > 0, "{line:?}");
        let pts =
            tokio::task::block_in_place(|| k.db.read_points::<Sample>(car, Input::Smo, t0, t0 + 4 * 60_000)).unwrap();
        assert!(!pts.is_empty() && pts.iter().all(|p| p.extra.usable_soc.is_none()), "never in the stored points");
        // the page stops: its last % is the car's for ten minutes, then the stored one stands alone
        put_up(&k, cold_minute(t0, 6, None)).await;
        k.engine.idle().await;
        let (now, ..) = shown(&k, car, t0, t0 + 7 * 60_000);
        assert_eq!(both(&now), (Some(80.0), Some(78.48)), "{now}");
        put_up(&k, cold_minute(t0, 20, None)).await;
        k.engine.idle().await;
        let (now, bat, _) = shown(&k, car, t0, t0 + 21 * 60_000);
        assert_eq!(both(&now), (Some(80.0), None), "{now}");
        assert_eq!(both_bat(&bat), (Some(80.0), None));
        assert_eq!(both(&listed()), (Some(80.0), None));
        // and it is back with the page
        put_up(&k, cold_minute(t0, 21, Some(60.0))).await;
        k.engine.idle().await;
        let (now, ..) = shown(&k, car, t0, t0 + 22 * 60_000);
        assert_eq!(both(&now), (Some(80.0), Some(80.0)), "a warm pack: the same: {now}");
    });
}

#[test]
fn an_apis_usable_percent_never_stands_over_the_cars_while_it_comes() {
    rt().block_on(async {
        let k = kit();
        let t0 = wall_ms() - 30 * 60_000;
        for i in 0..2 {
            put_up(&k, cold_minute(t0, i, Some(58.5))).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
        let api = |t_ms: u64, soc: f64, usable: f64| {
            let extra = model::SampleExtra { usable_soc: Some(usable), ..Default::default() };
            k.engine.feed_points(
                Input::TeslaApi,
                car,
                vec![Sample { t_ms, soc: Some(soc), extra, ..Sample::default() }],
                Vec::new(),
            );
        };
        let last = t0 + 2 * 60_000;
        api(last + 5 * 60_000, 81.0, 76.0);
        k.engine.idle().await;
        let (now, ..) = shown(&k, car, t0, last);
        assert_eq!(both(&now), (Some(80.0), Some(78.0)), "{now}");
        // the car silent for more than ten minutes: both are the API's, together
        api(last + 12 * 60_000, 75.0, 74.0);
        k.engine.idle().await;
        let (now, ..) = shown(&k, car, t0, last);
        assert_eq!(both(&now), (Some(75.0), Some(74.0)), "{now}");
        assert_eq!(now["usable_soc_pct"]["sources"][0]["kind"], "tesla_api");
    });
}
