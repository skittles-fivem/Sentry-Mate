#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! End to end: synthetic logs (frames made with the DBC's own signal layouts, a made-up VIN and made-up positions in
//! the open sea) stored the way an upload stores them, judged by ingest's judge, told to the engine, decoded in the
//! background, and read back as drives and charges through the query API.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging, Period};
use engine::{Engine, Options, Scope};
use ingest::{Judge, Store};
use model::Source;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::Arc;

const KEY: &str = "feedc0ffee42";
/// 2026-01-01T00:00:00Z.
const T0_MS: u64 = 1_767_225_600_000;
/// A made-up VIN (maker `XP7`, no real car's): Model Y of 2024.
const VIN: &[u8; 17] = b"XP7YGCEK0RB000042";
/// Made-up positions in the open sea.
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

fn signal(series: &str) -> &'static Signal {
    Profile::Tesla3Y
        .dbc()
        .messages
        .values()
        .flat_map(|m| m.signals.iter())
        .find(|s| s.series == series || s.name == series)
        .unwrap()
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

/// One frame of the message carrying these series, as a candump line.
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
    let iface = match msg.bus.as_str() {
        "VehicleBus" => "can0",
        "ChassisBus" => "can1",
        other => panic!("{other}"),
    };
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("({}.{:06}) {iface} {:03X}#{hex}\n", t_ms / 1000, (t_ms % 1000) * 1000, msg.id)
}

#[derive(Clone, Copy)]
enum Minute {
    /// Driving in D for 50 s at 36 km/h, then P.
    Drive,
    /// Driving in D at 36 km/h all the minute (a drive that goes on).
    Driving,
    Parked,
    /// Charging at 10 kW.
    Charging,
    /// Parked, closed as quiet: the car sleeps after it.
    Quiet,
}

/// Minute `i` (from T0) of the car: its log and sidecar.
fn minute(i: u64, what: Minute) -> (String, Vec<u8>, Vec<u8>) {
    minute_of(KEY, i, what, LON, (i == 0).then_some(VIN))
}

/// Minute `i` of a car as `key` records it, at longitude `lon0`, with the VIN frames of `vin`.
fn minute_of(key: &str, i: u64, what: Minute, lon0: f64, vin: Option<&[u8; 17]>) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0_MS + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    if let Some(vin) = vin {
        let mut pages = [[0u8; 8]; 3];
        pages[0][0] = 0x10;
        pages[0][5..8].copy_from_slice(&vin[0..3]);
        pages[1][0] = 0x11;
        pages[1][1..8].copy_from_slice(&vin[3..10]);
        pages[2][0] = 0x12;
        pages[2][1..8].copy_from_slice(&vin[10..17]);
        for (k, p) in pages.iter().enumerate() {
            let hex: String = p.iter().map(|b| format!("{b:02X}")).collect();
            writeln!(log, "({}.{:06}) can0 405#{hex}", start / 1000, 5000 + k * 1000).unwrap();
        }
    }
    // the gateway's configuration pages, in every log: AWD, left-hand drive, a Model Y, base package, pack code 4,
    // 19" wheels
    log += &frame(start + 8, &[("GTW_drivetrainType", 1.0), ("GTW_rightHandDrive", 0.0)]);
    log += &frame(
        start + 9,
        &[("GTW_chassisType", 3.0), ("GTW_performancePackage", 0.0), ("GTW_packEnergy", 4.0), ("GTW_wheelType", 1.0)],
    );
    let odo0 = 12_345.0;
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let secs = (t - T0_MS) as f64 / 1000.0;
        let moving = matches!(what, Minute::Drive) && k < 500 || matches!(what, Minute::Driving);
        let driven_s = match what {
            Minute::Driving => (t - start) as f64 / 1000.0,
            _ if i == 0 => secs.min(50.0),
            _ => 50.0,
        };
        let odo = odo0 + 36.0 * driven_s / 3600.0;
        let gear = if moving { 4.0 } else { 1.0 };
        log += &frame(t, &[("DI_gear", gear)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        let amps = match what {
            Minute::Drive | Minute::Driving if moving => 25.0,
            Minute::Charging => -25.0,
            _ => 0.5,
        };
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
        let charging = matches!(what, Minute::Charging);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", if charging { 3.0 } else { 0.0 })]);
        if k % 10 == 0 {
            log += &frame(t + 4, &[("UI_odometer", odo)]);
            let soc = if charging { 70.0 + secs / 600.0 } else { 70.0 };
            log += &frame(t + 5, &[("SOCUI292", soc.round())]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            // a degree of longitude is about 110 km here; 36 km/h is 0.01 km a second
            let lon = lon0 + driven_s * 0.01 / 110.0;
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let name = format!("{key}_20260101T00{i:02}00Z_{}.log.xz", i + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let closed = if matches!(what, Minute::Quiet) { "quiet" } else { "rotate" };
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": closed,
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

const DAY: [Minute; 6] =
    [Minute::Drive, Minute::Parked, Minute::Charging, Minute::Charging, Minute::Parked, Minute::Quiet];

struct Kit {
    _dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
    vault: Arc<vault::Vault>,
}

fn kit() -> Kit {
    kit_with(Options { workers: 2, ..Options::default() })
}

fn kit_with(options: Options) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), options);
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { _dir: dir, store, judge, engine, db, vault: v }
}

async fn upload(k: &Kit, name: &str, bytes: &[u8]) {
    let sha = hex::encode(Sha256::digest(bytes));
    let r = k.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete);
    k.judge.arrived(name).await.unwrap();
}

async fn send(k: &Kit, i: u64) {
    let (name, log, side) = minute(i, DAY[i as usize]);
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

/// The engine's work runs on blocking threads that use the runtime: a multi-threaded runtime.
fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn drives(k: &Kit, car: u32) -> Vec<query::drives::DriveView> {
    query::drives::drives(&k.engine, car, &Default::default(), &Paging::default()).unwrap().body.items
}

fn charges(k: &Kit, car: u32) -> Vec<query::charges::ChargeView> {
    query::charges::charges(&k.engine, &[car], &Default::default(), &Paging::default()).unwrap().items
}

fn the_car(k: &Kit) -> u32 {
    k.db.car_for_key(KEY).unwrap().expect("a car for the key")
}

type Rows = Vec<(u64, Option<u64>, Option<f64>)>;

/// What a car's history reads as, for comparing two builds of it: drives, charges, states.
fn shape(k: &Kit, car: u32) -> (Rows, Rows, Vec<(&'static str, u64)>) {
    let d = drives(k, car).into_iter().map(|d| (d.start_ms, d.end_ms, d.distance_km)).collect();
    let c = charges(k, car).into_iter().map(|c| (c.start_ms, c.end_ms, c.energy_added_kwh)).collect();
    let s = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(500))
        .unwrap()
        .body
        .items
        .into_iter()
        .map(|s| (s.state, s.start_ms))
        .collect();
    (d, c, s)
}

#[test]
fn logs_become_a_drive_and_a_charge_and_late_logs_rebuild_the_same_history() {
    let rt = rt();
    rt.block_on(async {
        // in order
        let a = kit();
        for i in 0..DAY.len() as u64 {
            send(&a, i).await;
        }
        a.engine.idle().await;
        let car = the_car(&a);
        assert_eq!(a.engine.stats().failures, 0, "{:?}", a.engine.stats().last_error);
        let c = a.db.car(car).unwrap().unwrap();
        assert_eq!(c.name, "Model Y XP7YGC", "named after the VIN the log carries");
        assert_eq!(c.vin.as_ref().map(|v| v.vin_prefix.as_str()), Some("XP7YGCEK0RB"));

        let ds = drives(&a, car);
        assert_eq!(ds.len(), 1, "{ds:#?}");
        let d = &ds[0];
        assert!((d.distance_km.unwrap() - 0.5).abs() < 0.06, "{d:?}");
        assert!(d.energy_kwh.unwrap() > 0.1, "{d:?}");
        assert_eq!(d.from.source, "can");
        assert!(d.start.lat.is_some());
        let detail = query::drives::drive(&a.engine, car, d.id.parse().unwrap(), None).unwrap();
        assert!(detail.speed_bands.iter().any(|b| b.from_kph == 30.0 && b.seconds > 40), "{:?}", detail.speed_bands);
        let track = query::drives::track(&a.engine, car, d.id.parse().unwrap()).unwrap();
        assert!(track.stretches.iter().map(Vec::len).sum::<usize>() >= 40);
        let gj = query::drives::geojson(&track, Some(1.0), &["speed"]);
        assert_eq!(gj["type"], "FeatureCollection");

        let cs = charges(&a, car);
        assert_eq!(cs.len(), 1, "{cs:#?}");
        let ch = &cs[0];
        let kwh = ch.energy_added_kwh.unwrap();
        assert!((kwh - 0.333).abs() < 0.05, "10 kW for two minutes: {ch:?}");
        let curve =
            query::charges::curve(&a.engine, car, ch.id.parse().unwrap(), &["power_kw", "soc_pct"], None).unwrap();
        assert!(curve.body.t_ms.len() >= 100, "{}", curve.body.t_ms.len());
        assert!(curve.body.values["power_kw"].numbers().iter().flatten().all(|p| (*p - 10.0).abs() < 0.5));

        // the car sleeps after the quiet log
        let states = query::timeline::states(&a.engine, car, &Period::all(), &Paging::first(500)).unwrap().body;
        assert!(states.items.iter().any(|s| s.state == "online"));
        // (on a blocking thread, as the server asks it: its arriving look waits on the judge's async reads)
        let tl = tokio::task::block_in_place(|| {
            query::timeline::timeline(&a.engine, car, &Default::default(), &Paging::first(500))
        })
        .unwrap()
        .body
        .items;
        let kinds: Vec<&str> = tl.iter().map(|r| r.kind).collect();
        assert!(kinds.contains(&"drive") && kinds.contains(&"charge") && kinds.contains(&"parked"), "{kinds:?}");
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&a.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(now.soc_pct.map(|v| v.value), Some(70.0));
        let fleet = query::fleet::cars(&a.engine, &[car], &Default::default(), &Paging::default()).unwrap();
        assert_eq!(fleet.items.len(), 1);
        assert_eq!(fleet.items[0].model.as_deref(), Some("Model Y"));
        // the build: the car's own configuration over its VIN (a Berlin car: the year is the year built)
        let detail = tokio::task::block_in_place(|| query::fleet::car(&a.engine, car)).unwrap();
        let v = &detail.vehicle;
        use model::vehicle::FactSource;
        assert_eq!((v.model.value.as_deref(), v.model.source), (Some("Model Y"), Some(FactSource::Can)));
        assert_eq!((v.drive.value.as_deref(), v.drive.source), (Some("AWD"), Some(FactSource::Can)));
        assert_eq!((v.performance.value, v.performance.source), (Some(false), Some(FactSource::Can)));
        assert_eq!(v.pack_code.value.as_deref(), Some("4 (Long Range pack)"));
        assert_eq!((v.wheel.value.as_deref(), v.wheel_in.value), (Some("Stiletto 19"), Some(19)));
        assert_eq!((v.model_year.value, v.year_kind), (Some(2024), Some("build_year")));
        assert_eq!(v.plant.value.as_deref(), Some("Berlin-Brandenburg (Giga Berlin)"));
        // (a base AWD's CAN configuration doesn't tell the Long Range from the 4680 AWD: no trim is chosen)
        assert_eq!(v.trim.value, None);
        assert!(v.disagreements.is_empty(), "{:?}", v.disagreements);
        assert_eq!(detail.config["drivetrain"].value, "AWD");
        assert_eq!(detail.config["drivetrain"].source, Some("can"));
        assert_eq!(detail.config["right_hand_drive"].value, false);
        assert_eq!(detail.config["plant"].value, "B");
        let logs =
            tokio::task::block_in_place(|| query::system::logs(&a.engine, car, &Period::all(), &Paging::first(100)))
                .unwrap()
                .body
                .items;
        let health =
            tokio::task::block_in_place(|| query::system::health(&a.engine, car, &Period::all())).unwrap().body;
        assert_eq!(health.logs_waiting, 0);
        assert!(!health.rebuild_pending);
        assert_eq!(logs.len(), DAY.len());
        assert!(logs.iter().all(|l| l.decoded == "decoded" && l.result == "unsigned"), "{logs:#?}");
        let series = query::series::series(
            &a.engine,
            car,
            &query::series::SeriesQuery {
                fields: vec!["speed_kph".into(), "soc_pct".into()],
                from_ms: Some(T0_MS),
                to_ms: Some(T0_MS + 360_000),
                max_points: Some(60),
                ..Default::default()
            },
            T0_MS + 400_000,
        )
        .unwrap();
        assert_eq!(series.body.bucket_ms, 10_000);
        assert!(series.body.values["speed_kph"][1].is_some_and(|v| (v - 36.0).abs() < 1.0));
        assert_eq!(series.body.state[1], Some("driving"));
        // (one row per day from the first data to now, newest first: the drive and the charge are on one of them)
        let day1 = Period::new(Some(T0_MS), Some(T0_MS + 86_400_000));
        let stats = query::reports::statistics(&a.engine, &[car], "day", &day1, &Paging::default()).unwrap();
        let day = stats.items.iter().find(|d| d.drives > 0).unwrap();
        assert_eq!((day.drives, day.charges), (1, 1));

        // the same logs, the charge's first minute last: the same history once it is in
        let b = kit();
        for i in [0, 1, 3, 4, 5, 2] {
            send(&b, i).await;
            b.engine.idle().await;
        }
        let car_b = the_car(&b);
        let before_late = shape(&a, car);
        assert_eq!(shape(&b, car_b).0, before_late.0, "drives");
        assert_eq!(shape(&b, car_b).1, before_late.1, "charges");
        assert_eq!(shape(&b, car_b).2, before_late.2, "states");
    });
}

#[test]
fn a_restart_carries_on_and_decodes_nothing_twice_and_a_rebuild_keeps_imported_rows() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..4 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let first = shape(&k, car);
        assert_eq!(k.engine.stats().logs_decoded, 4);

        // a log arrives while the engine is down (its judge tells no one): the next start finds it, and only it
        let silent = Judge::new(k.store.clone());
        let (name, log, side) = minute(4, DAY[4]);
        let sha = hex::encode(Sha256::digest(&log));
        k.store.receive(&name, log.clone().into(), 0, log.len() as u64, &sha).await.unwrap();
        silent.arrived(&name).await.unwrap();
        let sha = hex::encode(Sha256::digest(&side));
        k.store.receive(&format!("{name}.json"), side.clone().into(), 0, side.len() as u64, &sha).await.unwrap();
        silent.arrived(&format!("{name}.json")).await.unwrap();

        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        again.idle().await;
        assert_eq!(again.stats().logs_decoded, 1, "only the log it had not seen");
        assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
        let logs =
            tokio::task::block_in_place(|| query::system::logs(&again, car, &Period::all(), &Paging::first(100)));
        assert_eq!(logs.unwrap().body.items.len(), 5);

        // imported history beside it, long before
        let mut sink = engine::importer::DbSink::new(&again);
        let tm = model::Drive {
            id: 0,
            car,
            start_ms: T0_MS - 30 * 86_400_000,
            end_ms: T0_MS - 30 * 86_400_000 + 600_000,
            start: None,
            end: None,
            start_place: None,
            end_place: None,
            start_address: None,
            end_address: None,
            start_odometer_km: Some(12_000.0),
            end_odometer_km: Some(12_010.0),
            distance_km: Some(10.0),
            speed_max_kmh: None,
            power_max_kw: None,
            power_min_kw: None,
            energy_used_kwh: Some(1.6),
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            outside_temp_avg_c: None,
            inside_temp_avg_c: None,
            ascent_m: None,
            descent_m: None,
            source: Source::Teslamate,
            inputs: model::Inputs::NONE,
            rules_version: 0,
        };
        let row = import::DriveRow { tm_id: 7, drive: tm, tm: Default::default() };
        import::Sink::batch(&mut sink, car, import::Batch::Drives(vec![row])).unwrap();

        // a whole rebuild of the car from its logs
        let job = again.rebuild(Scope::car(car)).unwrap();
        again.idle().await;
        let done = again.job(job.id).unwrap();
        assert_eq!(done.status, engine::JobStatus::Done, "{done:?}");
        assert_eq!(done.done, 5);
        let all = query::drives::drives(&again, car, &Default::default(), &Paging::default()).unwrap().body.items;
        assert_eq!(all.len(), 2, "the CAN drive and the imported one");
        assert!(all.iter().any(|d| d.from.source == "teslamate" && d.distance_km == Some(10.0)));
        let can_only = query::drives::DrivesQuery { source: Some("can".into()), ..Default::default() };
        let can = query::drives::drives(&again, car, &can_only, &Paging::default()).unwrap().body.items;
        assert_eq!(
            can.iter().map(|d| (d.start_ms, d.end_ms)).collect::<Vec<_>>(),
            first.0.iter().map(|d| (d.0, d.1)).collect::<Vec<_>>()
        );
        let totals = query::reports::totals(&again, car, None).unwrap().body;
        assert_eq!((totals.drives, totals.charges), (2, 1));
    });
}

const KEY2: &str = "beadfacade77";
const KEY3: &str = "0ddba11cafe9";

/// Stores a log and its sidecar, judged by `judge` (one with no listener: the engine is not told).
async fn upload_with(store: &Store, judge: &Judge, name: &str, log: &[u8], side: &[u8]) {
    for (n, b) in [(name.to_string(), log), (format!("{name}.json"), side)] {
        let sha = hex::encode(Sha256::digest(b));
        let r = store.receive(&n, b.to_vec().into(), 0, b.len() as u64, &sha).await.unwrap();
        assert!(r.complete);
        judge.arrived(&n).await.unwrap();
    }
}

async fn send_of(k: &Kit, key: &str, i: u64, lon: f64) {
    let (name, log, side) = minute_of(key, i, DAY[i as usize], lon, (i == 0).then_some(VIN));
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

fn logs_of(e: &Engine, car: u32) -> Vec<query::system::LogRow> {
    tokio::task::block_in_place(|| query::system::logs(e, car, &Period::all(), &Paging::first(100))).unwrap().body.items
}

#[test]
fn a_log_that_fails_its_check_while_no_one_is_told_is_taken_out_on_the_next_start() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..5 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        assert_eq!((drives(&k, car).len(), charges(&k, car).len()), (1, 1));

        // the car is paired while the engine is down (a signed log, judged by a judge that tells no one), and its
        // unsigned logs are judged again: they fail now
        let silent = Judge::new(k.store.clone());
        let (name, log, side) = minute(5, DAY[5]);
        let mut side: serde_json::Value = serde_json::from_slice(&side).unwrap();
        side["integrity"] = synth::Signer::from_seed(b"engine test").sign(KEY, &name, &log);
        upload_with(&k.store, &silent, &name, &log, &serde_json::to_vec(&side).unwrap()).await;
        silent.rejudge_all(KEY).await.unwrap();
        let book = silent.book(KEY).await;
        assert_eq!(book.logs.values().filter(|r| r.usable()).count(), 1, "only the signed log is used now");

        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        again.idle().await;
        assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
        let none = query::drives::drives(&again, car, &Default::default(), &Paging::default()).unwrap().body.items;
        assert!(none.is_empty(), "a failed log's drive is gone: {none:?}");
        let cs = query::charges::charges(&again, &[car], &Default::default(), &Paging::default()).unwrap().items;
        assert!(cs.is_empty(), "a failed log's charge is gone: {cs:?}");
        let s = query::series::series(
            &again,
            car,
            &query::series::SeriesQuery {
                fields: vec!["speed_kph".into()],
                from_ms: Some(T0_MS),
                to_ms: Some(T0_MS + 300_000),
                ..Default::default()
            },
            T0_MS + 400_000,
        )
        .unwrap();
        assert!(s.body.values["speed_kph"].iter().all(Option::is_none), "and its samples");
        let logs = logs_of(&again, car);
        assert_eq!(logs.iter().filter(|l| l.decoded == "decoded").count(), 1, "{logs:#?}");
        assert_eq!(logs.iter().filter(|l| l.decoded == "left_out").count(), 5);
        let meta_counts =
            tokio::task::block_in_place(|| query::system::health(&again, car, &Period::all())).unwrap().body;
        assert_eq!(meta_counts.logs_waiting, 0);
    });
}

#[test]
fn a_cancelled_rebuild_still_brings_the_whole_history_back() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let before = shape(&k, car);
        for _ in 0..3 {
            let job = k.engine.rebuild(Scope::car(car)).unwrap();
            k.engine.cancel(job.id);
            k.engine.idle().await;
            assert_eq!(shape(&k, car), before);
            assert!(!k.engine.rebuild_pending(car));
            assert_eq!(logs_of(&k.engine, car).iter().filter(|l| l.decoded == "decoded").count(), DAY.len());
        }
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    });
}

#[test]
fn a_typed_cost_stays_when_a_late_log_moves_the_charge_start() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in [0, 1, 3, 4, 5] {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let cs = charges(&k, car);
        assert_eq!(cs.len(), 1);
        let id: u64 = cs[0].id.parse().unwrap();
        engine::costs::set_manual(&k.engine, car, id, engine::costs::Mode::Total, 4.2, "EUR", false).unwrap();

        send(&k, 2).await;
        k.engine.idle().await;
        let after = charges(&k, car);
        assert_eq!(after.len(), 1);
        assert!(after[0].start_ms < cs[0].start_ms, "the charge starts a minute earlier now");
        assert_eq!(after[0].id, cs[0].id, "the charge keeps its id, so what points at it stays");
        let cost = after[0].cost.as_ref().expect("the typed cost");
        assert_eq!((cost.amount, cost.currency.as_str(), cost.source.as_str()), (4.2, "EUR", "manual"));
    });
}

#[test]
fn a_key_moved_to_another_car_takes_its_history_with_it() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let a = the_car(&k);
        let b =
            k.db.create_car(model::Car {
                id: 0,
                name: "Other".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        k.engine.assign_key(KEY, b).unwrap();
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert_eq!(k.db.car_for_key(KEY).unwrap(), Some(b));
        assert!(drives(&k, a).is_empty() && charges(&k, a).is_empty(), "nothing of it stays on the car it left");
        assert!(logs_of(&k.engine, a).is_empty());
        assert_eq!((drives(&k, b).len(), charges(&k, b).len()), (1, 1));
    });
}

#[test]
fn a_new_key_goes_to_the_only_car_and_waits_when_there_are_several() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send(&k, 0).await;
        k.engine.idle().await;
        let a = the_car(&k);
        send_of(&k, KEY2, 1, LON).await;
        k.engine.idle().await;
        assert_eq!(k.db.car_for_key(KEY2).unwrap(), Some(a), "a new Screenmate on the only car");

        let other = model::Car {
            id: 0,
            name: "Other".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 0,
            inputs: Default::default(),
        };
        k.db.create_car(other).unwrap();
        for i in 0..2 {
            send_of(&k, KEY3, i, LON).await;
        }
        k.engine.idle().await;
        assert_eq!(k.db.car_for_key(KEY3).unwrap(), None);
        assert_eq!(k.engine.waiting_keys().unwrap()[KEY3].logs_waiting, 2);
        // told again by a restart: still two
        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        again.idle().await;
        assert_eq!(again.waiting_keys().unwrap()[KEY3].logs_waiting, 2);
        let made_one = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        assert_eq!(made_one.options().new_keys, engine::NewKeys::OnlyCarElseWait);
    });
}

#[test]
fn two_keys_at_once_give_one_source_per_second_the_preferred_one() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send(&k, 0).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let mut c = k.db.car(car).unwrap().unwrap();
        c.vehicle_keys.push(KEY2.into());
        c.preferred_key = Some(KEY2.into());
        k.db.update_car(c).unwrap();
        // the second recorder sees the car a degree further east (made up, to tell the two apart)
        let east = LON + 1.0;
        send_of(&k, KEY2, 0, east).await;
        for i in 1..DAY.len() as u64 {
            if i % 2 == 0 {
                send_of(&k, KEY2, i, east).await;
                send(&k, i).await;
            } else {
                send(&k, i).await;
                send_of(&k, KEY2, i, east).await;
            }
            k.engine.idle().await;
        }
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let s = query::series::series(
            &k.engine,
            car,
            &query::series::SeriesQuery {
                fields: vec!["lon".into()],
                from_ms: Some(T0_MS),
                to_ms: Some(T0_MS + 360_000),
                max_points: Some(400),
                ..Default::default()
            },
            T0_MS + 400_000,
        )
        .unwrap();
        assert_eq!(s.body.bucket_ms, 1000);
        let lons: Vec<f64> = s.body.values["lon"].iter().flatten().copied().collect();
        assert!(lons.len() > 30, "{}", lons.len());
        assert!(lons.iter().all(|l| (l - east).abs() < 0.1), "only the preferred key's positions: {lons:?}");
        assert_eq!(drives(&k, car).len(), 1);
        assert_eq!(charges(&k, car).len(), 1);
    });
}

#[test]
fn a_log_naming_another_cars_vin_is_left_out() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let (name, log, side) = minute_of(KEY, 7, Minute::Drive, LON, Some(b"XP73GCEK0RB000077"));
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        let c = k.db.car(car).unwrap().unwrap();
        assert_eq!(c.vin.as_ref().map(|v| v.vin_prefix.as_str()), Some("XP7YGCEK0RB"), "the car's VIN stays");
        let logs = logs_of(&k.engine, car);
        let row = logs.iter().find(|l| l.name == name).unwrap();
        assert_eq!(row.decoded, "left_out");
        assert_eq!(drives(&k, car).len(), 1, "its drive is not the car's");
    });
}

#[test]
fn start_outside_a_runtime_can_be_tried_again() {
    let k = rt().block_on(async { kit() });
    let e = Engine::new(k.db.clone(), k.store.clone(), Options::default());
    assert!(e.start().is_err());
    let rt = rt();
    rt.block_on(async {
        e.start().unwrap();
        e.idle().await;
        assert_eq!(e.stats().failures, 0);
    });
}

/// A second made-up car (a Model 3; no real car's VIN).
const VIN2: &[u8; 17] = b"XP73GCEK0RB000077";

#[test]
fn a_new_key_whose_logs_name_another_vin_gets_a_car_of_its_own() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let a = the_car(&k);
        for i in 0..3u64 {
            let (name, log, side) = minute_of(KEY2, i, DAY[i as usize], LON + 2.0, Some(VIN2));
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let b = k.db.car_for_key(KEY2).unwrap().expect("a car for the second key");
        assert_ne!(a, b, "another car's logger is not the only car");
        let cb = k.db.car(b).unwrap().unwrap();
        assert_eq!(cb.vin.as_ref().map(|v| v.vin_prefix.as_str()), Some("XP73GCEK0RB"));
        assert!(logs_of(&k.engine, b).iter().all(|l| l.decoded == "decoded"), "none of its logs is left out");
        assert_eq!(drives(&k, b).len(), 1);
        assert_eq!(drives(&k, a).len(), 1);
    });
}

#[test]
fn a_new_key_whose_token_names_another_car_gets_a_car_of_its_own() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let tokens = Arc::new(ingest::Tokens::open(data.join("tokens.json"), Arc::new(v)).await.unwrap());
        let (_, t1) = tokens.create("My car").await.unwrap();
        tokens.tie(&t1, KEY).await.unwrap();
        let (_, t2) = tokens.create("Other car").await.unwrap();
        tokens.tie(&t2, KEY2).await.unwrap();
        let (_, t3) = tokens.create("my car").await.unwrap();
        tokens.tie(&t3, KEY3).await.unwrap();
        k.engine.set_tokens(tokens);
        send(&k, 0).await;
        k.engine.idle().await;
        let a = the_car(&k);
        // no VIN in their logs: only the tokens tell the cars apart
        for (key, i) in [(KEY2, 1u64), (KEY3, 2)] {
            let (name, log, side) = minute_of(key, i, DAY[i as usize], LON, None);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
            k.engine.idle().await;
        }
        let b = k.db.car_for_key(KEY2).unwrap().expect("a car for the other token's key");
        assert_ne!(a, b, "a token made for another car");
        assert_eq!(k.db.car_for_key(KEY3).unwrap(), Some(a), "a token made for the same car's name");

        // an admin names the other car's logger before moving it: the name goes with the key
        let unnamed = tokio::task::block_in_place(|| query::keys::key_row(&k.engine, KEY2)).unwrap();
        assert_eq!(unnamed.device, None);
        assert!(unnamed.device_label.starts_with("CAN Bridge key "), "{}", unnamed.device_label);
        let name = |n: Option<&str>| query::keys::KeyChange { name: Some(n.map(String::from)), ..Default::default() };
        for bad in ["   ", &"x".repeat(61), "two\nlines"] {
            let e = tokio::task::block_in_place(|| query::keys::set_key(&k.engine, &[a, b], KEY2, &name(Some(bad))));
            assert!(matches!(&e, Err(query::QueryError::Invalid { fields }) if fields.contains_key("name")), "{e:?}");
        }
        let row = tokio::task::block_in_place(|| {
            query::keys::set_key(&k.engine, &[a, b], KEY2, &name(Some("  Pi logger in the boot ")))
        })
        .unwrap();
        assert_eq!(
            (row.device.as_deref(), row.device_label.as_str()),
            (Some("Pi logger in the boot"), "Pi logger in the boot")
        );
        tokio::task::block_in_place(|| query::keys::set_key(&k.engine, &[a, b], KEY3, &name(Some("Screenmate"))))
            .unwrap();

        // an admin moves the key back: it stays where it is put, and a key taken from its car waits
        let change = query::keys::KeyChange { car: Some(Some(a)), preferred: None, name: None };
        let row = tokio::task::block_in_place(|| query::keys::set_key(&k.engine, &[a, b], KEY2, &change)).unwrap();
        assert_eq!(row.car.map(|c| c.0), Some(a));
        k.engine.idle().await;
        let change = query::keys::KeyChange { car: Some(None), preferred: None, name: None };
        tokio::task::block_in_place(|| query::keys::set_key(&k.engine, &[a, b], KEY3, &change)).unwrap();
        k.engine.reconcile(None);
        k.engine.idle().await;
        assert_eq!(k.db.car_for_key(KEY3).unwrap(), None, "a key an admin took from its car waits");
        let waiting = tokio::task::block_in_place(|| {
            query::keys::can_keys(&k.engine, &[a, b], Some(false), None, &Paging::default())
        })
        .unwrap();
        assert_eq!(waiting.items.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), vec![KEY3]);
        assert_eq!(waiting.items[0].device.as_deref(), Some("Screenmate"), "a waiting key keeps its name");

        // the names hold through a rebuild of every car and a restart, in every answer that lists keys
        let job = k.engine.rebuild(Scope::all()).unwrap();
        k.engine.idle().await;
        assert_eq!(k.engine.job(job.id).unwrap().status, engine::JobStatus::Done);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        again.idle().await;
        let keys = tokio::task::block_in_place(|| {
            query::keys::can_keys(&again, &[a, b], Some(true), Some(a), &Paging::default())
        })
        .unwrap();
        let moved = keys.items.iter().find(|r| r.key == KEY2).expect("the moved key");
        assert_eq!(moved.device.as_deref(), Some("Pi logger in the boot"));
        let health = tokio::task::block_in_place(|| query::system::health(&again, a, &Period::all())).unwrap().body;
        let h = health.keys.iter().find(|r| r.key == KEY2).expect("the moved key's health");
        assert_eq!(
            (h.device.as_deref(), h.device_label.as_str()),
            (Some("Pi logger in the boot"), "Pi logger in the boot")
        );
        let other = health.keys.iter().find(|r| r.key == KEY).expect("the car's own key");
        assert_eq!(other.device, None);
        assert!(other.device_label.starts_with("CAN Bridge key "));
        // and a name can be cleared
        let row = tokio::task::block_in_place(|| query::keys::set_key(&again, &[a, b], KEY2, &name(None))).unwrap();
        assert_eq!(row.device, None);
        assert!(row.device_label.starts_with("CAN Bridge key "));
        let missing = query::keys::KeyChange { car: Some(Some(a)), preferred: None, name: None };
        let e = tokio::task::block_in_place(|| query::keys::set_key(&k.engine, &[a, b], "000000000000", &missing));
        assert!(matches!(e, Err(query::QueryError::NotFound("no_such_key"))), "{e:?}");
    });
}

#[test]
fn failed_logs_are_unknown_for_their_own_minutes_whatever_their_sidecar_claims() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        let mut signer = synth::Signer::from_seed(b"engine test failed");
        let last = 20u64;
        let failed = 3..=15u64;
        for i in 0..=last {
            let what = match i {
                0 => Minute::Drive,
                i if i == last => Minute::Quiet,
                _ => Minute::Parked,
            };
            let (name, mut log, side) = minute_of(KEY, i, what, LON, (i == 0).then_some(VIN));
            let mut side: serde_json::Value = serde_json::from_slice(&side).unwrap();
            side["integrity"] = signer.sign(KEY, &name, &log);
            if failed.contains(&i) {
                // not the file that was signed
                log.push(0);
            }
            if i == 3 {
                // an unsigned span claiming three days either side
                side["start_wall_ms"] = serde_json::json!(T0_MS - 3 * 86_400_000);
                side["end_wall_ms"] = serde_json::json!(T0_MS + 3 * 86_400_000);
            }
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &serde_json::to_vec(&side).unwrap()).await;
        }
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let car = the_car(&k);
        let logs = logs_of(&k.engine, car);
        assert_eq!(logs.iter().filter(|l| l.result == "failed").count(), 13, "{logs:#?}");
        let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(500)).unwrap().body.items;
        let newest = T0_MS + (last + 1) * 60_000;
        for s in &states {
            assert!(s.start_ms >= T0_MS - 60_000, "nothing before the first log: {s:?}");
            assert!(s.end_ms.is_none_or(|e| e <= newest + 60_000), "nothing past the newest data: {s:?}");
            if s.state == "unknown" && s.end_ms.is_none_or(|e| e - s.start_ms > 60_000) {
                assert!(s.start_ms >= T0_MS + 2 * 60_000, "{s:?}");
                assert!(s.end_ms.is_some_and(|e| e <= T0_MS + 19 * 60_000), "{s:?}");
            }
        }
        let gaps =
            tokio::task::block_in_place(|| query::timeline::gaps(&k.engine, car, &Period::all(), &Paging::default()))
                .unwrap()
                .body
                .items;
        assert_eq!(gaps.len(), 1, "{gaps:#?}");
        assert_eq!((gaps[0].cause, gaps[0].gap_reason), ("unknown", "failed_check"));
        let h = tokio::task::block_in_place(|| query::system::health(&k.engine, car, &Period::all())).unwrap().body;
        // earlier failed logs are unknown time, not a problem now: the newest judged log verified
        assert!(!h.reasons.contains(&"trust_failed"), "{:?}", h.reasons);
        assert!(h.unknown_ms >= 10 * 60_000, "{}", h.unknown_ms);
        assert!(h.unknown_spans.iter().any(|u| u.reason == "failed_check"), "{:?}", h.unknown_spans);
        let t = h.last_log_trust.expect("the newest judged log");
        assert_eq!((t.result.as_str(), t.log_start_ms), ("verified", Some(T0_MS + last * 60_000)));
    });
}

#[test]
fn a_failed_newest_log_sent_again_clears_its_problem_once_it_verifies() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        let mut signer = synth::Signer::from_seed(b"engine test resend");
        let last = 4u64;
        let mut newest = None;
        for i in 0..=last {
            let what = if i == 0 { Minute::Drive } else { Minute::Parked };
            let (name, mut log, side) = minute_of(KEY, i, what, LON, (i == 0).then_some(VIN));
            let mut side: serde_json::Value = serde_json::from_slice(&side).unwrap();
            side["integrity"] = signer.sign(KEY, &name, &log);
            if i == last {
                newest = Some((name.clone(), log.clone()));
                // the newest arrived changed
                log.push(0);
            }
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &serde_json::to_vec(&side).unwrap()).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let health =
            || tokio::task::block_in_place(|| query::system::health(&k.engine, car, &Period::all())).unwrap().body;
        let h = health();
        assert!(h.reasons.contains(&"trust_failed"), "{:?}", h.reasons);
        assert!(h.unknown_spans.iter().any(|u| u.reason == "failed_check"), "{:?}", h.unknown_spans);

        // "Resend all": the judge lets the failed log be replaced, and the copy sent again verifies
        let (name, log) = newest.unwrap();
        assert!(k.judge.replaceable(&name, Default::default()).await);
        let sha = hex::encode(Sha256::digest(&log));
        let r = k.store.receive_replacing(&name, log.clone().into(), 0, log.len() as u64, &sha, true).await.unwrap();
        assert!(r.complete && r.replaced, "{r:?}");
        let rec = k.judge.arrived(&name).await.unwrap().unwrap();
        assert_eq!(rec.status, ingest::judge::Status::Verified);
        k.engine.idle().await;
        let h = health();
        assert!(!h.reasons.contains(&"trust_failed"), "{:?}", h.reasons);
        assert!(!h.unknown_spans.iter().any(|u| u.reason == "failed_check"), "{:?}", h.unknown_spans);
        let t = h.last_log_trust.expect("the newest judged log");
        assert_eq!((t.result.as_str(), t.log_start_ms), ("verified", Some(T0_MS + last * 60_000)));
        // a verified log is not replaced
        assert!(!k.judge.replaceable(&name, Default::default()).await);
    });
}

#[test]
fn live_values_after_a_charge_are_not_the_charge_s_while_driving() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        let plan = [Minute::Drive, Minute::Parked, Minute::Charging, Minute::Charging];
        for (i, what) in plan.iter().enumerate() {
            let (name, log, side) = minute_of(KEY, i as u64, *what, LON, (i == 0).then_some(VIN));
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let n = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(n.charge.plugged.map(|p| p.value), Some(true));
        let (name, log, side) = minute_of(KEY, 4, Minute::Drive, LON, None);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        let n = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_ne!(n.charge.plugged.map(|p| p.value), Some(true), "{:?}", n.charge);
        assert!(n.charge.kind.is_none() && n.charge.power_kw.is_none(), "{:?}", n.charge);
        let at = n.at_ms.unwrap();
        assert!(n.speed_kph.is_some_and(|v| v.at_ms <= at));
        // a value of the newest log carries its own time, never a later one
        for v in [n.soc_pct, n.range_km, n.odometer_km].into_iter().flatten() {
            assert!(v.at_ms <= at && v.at_ms + 60_000 > at, "{v:?} at {at}");
        }
        let list = query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default()).unwrap().items;
        assert_ne!(list[0].now.plugged, Some(true));
        assert_eq!(list[0].now.charge_power_kw, None);
    });
}

/// The car's history as an older decoder would have made it: every position 20° west of where the logs put it.
fn shift_west(db: &db::Db, car: u32) {
    let mut s = db.read_points::<model::Sample>(car, model::Stream::Smo, 0, u64::MAX).unwrap();
    for p in &mut s {
        p.lon = p.lon.map(|l| l - 20.0);
    }
    db.write_points(car, model::Stream::Smo, 0, u64::MAX, &s).unwrap();
    let mut ds = db.list::<model::Drive>(car, &db::Query::default()).unwrap().items;
    for d in &mut ds {
        for p in [&mut d.start, &mut d.end].into_iter().flatten() {
            p.lon -= 20.0;
        }
    }
    db.upsert(car, &ds).unwrap();
}

/// The SMO samples' longitudes and the drives' start longitudes.
fn longitudes(e: &Engine, db: &db::Db, car: u32) -> (Vec<f64>, Vec<f64>) {
    let s = db.read_points::<model::Sample>(car, model::Stream::Smo, 0, u64::MAX).unwrap();
    let d = query::drives::drives(e, car, &Default::default(), &Paging::default()).unwrap().body.items;
    (s.iter().filter_map(|p| p.lon).collect(), d.iter().filter_map(|d| d.start.lon).collect())
}

async fn full_done(e: &Engine) -> engine::full::FullRecord {
    for _ in 0..2000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            return r;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the full rebuild did not end");
}

#[test]
fn a_full_rebuild_makes_every_position_again_and_keeps_what_the_owner_entered() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let shape_before = shape(&k, car);
        // the charge keeps the id it was first given when a late log moves its start back (as logs that come out
        // of order leave it): its id is not the one its start would give, and a history made from scratch would
        // name it otherwise
        let first: u64 = charges(&k, car)[0].id.parse().unwrap();
        let mut row = k.db.get::<model::Charge>(car, first).unwrap().unwrap();
        let ch = first + 60;
        row.id = ch;
        k.db.delete::<model::Charge>(car, &[first]).unwrap();
        k.db.upsert(car, &[row]).unwrap();
        engine::costs::set_manual(&k.engine, car, ch, engine::costs::Mode::Total, 4.2, "EUR", false).unwrap();
        let mut c = k.db.car(car).unwrap().unwrap();
        c.name = "Made-up name".into();
        k.db.update_car(c).unwrap();
        // the history an older decoder made, and a working value kept from it
        shift_west(&k.db, car);
        k.engine.set_car_version(car, "decode-0.rules-0.dbc-00000000").unwrap();
        assert_eq!(k.engine.version_stale(), vec![car]);
        k.db.kv().put("day-parts", &format!("car/{car}/series/1"), b"stale").unwrap();
        let (s, d) = longitudes(&k.engine, &k.db, car);
        assert!(s.iter().chain(&d).all(|l| *l < -49.0), "{s:?} {d:?}");

        let started = k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, Some("admin".into())).unwrap();
        assert!(started.running());
        // a second ask while it runs joins it: one run (this car only is all there is)
        let joined = k.engine.full_rebuild(None, engine::full::Reason::Owner, None).unwrap();
        assert_eq!((joined.id, joined.cars.clone(), joined.all), (started.id, vec![car], true));
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!((r.logs_done, r.logs_total), (DAY.len() as u64, DAY.len() as u64), "{r:#?}");
        assert!(r.bytes_done > 0 && r.bytes_done == r.bytes_total, "{r:#?}");
        assert_eq!(r.days_done, r.days_total);
        assert!(r.errors.is_empty(), "{:?}", r.errors);

        let (s, d) = longitudes(&k.engine, &k.db, car);
        assert!(!s.is_empty() && !d.is_empty());
        assert!(s.iter().chain(&d).all(|l| (*l + 30.0).abs() < 0.01), "made again from the logs: {s:?} {d:?}");
        assert_eq!(shape(&k, car), shape_before);
        let made = &charges(&k, car)[0];
        assert_eq!(made.id, ch.to_string(), "the charge made again keeps the id it had");
        let cost = made.cost.clone().expect("the typed cost");
        assert_eq!((cost.amount, cost.source.as_str()), (4.2, "manual"));
        assert_eq!(k.db.car(car).unwrap().unwrap().name, "Made-up name");
        assert!(k.engine.version_stale().is_empty());
        assert_eq!(engine::full::car_version(&k.db, car).unwrap(), Some(engine::full::derived_version()));
        assert!(k.db.kv().get("day-parts", &format!("car/{car}/series/1")).unwrap().is_none(), "no stale part");
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0, "the shadow is gone");
        assert_eq!(logs_of(&k.engine, car).iter().filter(|l| l.decoded == "decoded").count(), DAY.len());
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    });
}

#[test]
fn a_full_rebuild_that_fails_or_is_cancelled_leaves_the_history_as_it_was() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        shift_west(&k.db, car);
        let wrong = longitudes(&k.engine, &k.db, car);
        for phase in [engine::full::Phase::Decoding, engine::full::Phase::Days, engine::full::Phase::Switching] {
            k.engine.full_rebuild_fail_at(Some(phase));
            k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
            let r = full_done(&k.engine).await;
            assert_eq!(r.status, engine::full::FullStatus::Failed, "{r:#?}");
            assert!(r.error.as_deref().is_some_and(|e| e.contains("for a test")), "{r:#?}");
            assert_eq!(longitudes(&k.engine, &k.db, car), wrong, "failed at {phase:?}: the old history stays");
            assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        }
        k.engine.full_rebuild_fail_at(None);
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        assert!(k.engine.cancel_full_rebuild().unwrap());
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Cancelled, "{r:#?}");
        assert_eq!(longitudes(&k.engine, &k.db, car), wrong);
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
    });
}

#[test]
fn a_full_rebuild_cut_off_by_a_restart_carries_on() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        shift_west(&k.db, car);
        for phase in [engine::full::Phase::Days, engine::full::Phase::Switching] {
            k.engine.full_rebuild_crash_at(Some(phase));
            k.engine.full_rebuild(Some(car), engine::full::Reason::Version, None).unwrap();
            k.engine.idle().await;
            let r = k.engine.full_rebuild_status().unwrap().unwrap();
            assert!(r.running() && r.phase == phase, "{r:#?}");
            assert!(longitudes(&k.engine, &k.db, car).0.iter().all(|l| *l < -49.0), "not switched yet");

            // the server starts again: it carries on from there
            let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
            again.start().unwrap();
            let r = full_done(&again).await;
            assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
            assert_eq!(r.logs_done, r.logs_total, "{r:#?}");
            assert!(longitudes(&again, &k.db, car).0.iter().all(|l| (*l + 30.0).abs() < 0.01));
            shift_west(&k.db, car);
        }
    });
}

/// What a car's history reads as through any engine over the kit's store: its drives and charges.
fn rows_of(e: &Engine, car: u32) -> (Rows, Rows) {
    let d = query::drives::drives(e, car, &Default::default(), &Paging::default()).unwrap().body.items;
    let c = query::charges::charges(e, &[car], &Default::default(), &Paging::default()).unwrap().items;
    (
        d.into_iter().map(|d| (d.start_ms, d.end_ms, d.distance_km)).collect(),
        c.into_iter().map(|c| (c.start_ms, c.end_ms, c.energy_added_kwh)).collect(),
    )
}

/// The full rebuild's worker has ended its run (it is a thread of its own, so it outlives the engine's runtime).
fn full_worker_gone(e: &Engine) {
    let (tx, rx) = std::sync::mpsc::channel();
    e.full_rebuild_exit_hook(Some(Arc::new(move || {
        let _ = tx.send(());
    })));
    rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the full rebuild's worker ended its run");
    std::thread::sleep(std::time::Duration::from_millis(200));
}

/// A normal stop of the server (SIGTERM, `docker stop`) tells the engine first, then shuts its runtime down. A full
/// rebuild asked for after that (by a request under way, which holds its writer: the stop waits for it) starts no
/// worker (it writes the data folder by itself, so none starts once the engine is stopping: the stop's wait for such
/// threads, `Engine::stop_writers`, could no longer wait for it), and so never reads the stored logs with no runtime
/// to answer: the run is left as it stands, the history in use is untouched, and the next start carries the run on.
/// (A runtime gone with the engine never told: the next test.)
#[test]
fn a_full_rebuild_whose_server_is_stopped_leaves_the_history_and_carries_on_at_the_next_start() {
    let first = rt();
    let (k, car, before) = first.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let before = rows_of(&k.engine, car);
        (k, car, before)
    });
    assert!(!before.0.is_empty() && !before.1.is_empty(), "{before:?}");
    // the stop, as `serve` does it: the engine is told, then its runtime goes; a request under way holds its writer
    let request = k.engine.hold_writer().expect("a writer before the stop");
    k.engine.stopping();
    first.shutdown_timeout(std::time::Duration::from_secs(5));
    let (tx, rx) = std::sync::mpsc::channel();
    k.engine.full_rebuild_exit_hook(Some(Arc::new(move || {
        let _ = tx.send(());
    })));
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(2)).is_err(),
        "no full rebuild's worker starts once the engine is stopping"
    );
    k.engine.full_rebuild_exit_hook(None);
    assert_eq!(k.engine.writers_running(), 1, "the ask left a writer running");
    drop(request);
    let cut = k.engine.full_rebuild_status().unwrap().unwrap();
    assert!(cut.running(), "left for the next start: {cut:#?}");
    assert_eq!(rows_of(&k.engine, car), before, "the history in use is as it was");

    let second = rt();
    second.block_on(async {
        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        let r = full_done(&again).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!((r.id, r.started_ms), (cut.id, cut.started_ms), "the same run, carried on");
        assert_eq!((r.logs_done, r.logs_total), (DAY.len() as u64, DAY.len() as u64), "{r:#?}");
        assert_eq!(rows_of(&again, car), before);
    });
}

/// Once the stop's wait for the writers ended, a full rebuild asked for or cancelled by work that holds no writer (a
/// detached task that was not waited for) is refused and writes nothing: the run's record is as the stop left it (a
/// run asked for while the stop waited for a request is the one the next start carries on), and no writer is left
/// running.
#[test]
fn a_full_rebuild_asked_for_or_cancelled_with_no_writer_after_the_stop_ended_writes_nothing() {
    rt().block_on(async {
        let k = kit();
        let car = car_of_minutes(&k, 4).await;
        // nothing asked yet: an ask after the stop ended writes no record
        stop_writers(&k.engine).await;
        let asked = k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None);
        assert!(asked.is_err(), "a full rebuild was asked for once the engine had stopped: {asked:?}");
        assert!(k.engine.full_rebuild_status().unwrap().is_none(), "a run's record was written after the stop ended");
        assert_eq!(k.engine.writers_running(), 0, "a writer was left running");
    });
    rt().block_on(async {
        let k = kit();
        let car = car_of_minutes(&k, 4).await;
        // a run asked for by a request under way while the engine stops: left for the next start
        let request = k.engine.hold_writer().expect("a writer before the stop");
        k.engine.stopping();
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        drop(request);
        stop_writers(&k.engine).await;
        let left = k.engine.full_rebuild_status().unwrap().expect("the run left for the next start");
        assert!(left.running(), "{left:#?}");
        // then, with no writer: neither an ask nor a cancel writes the record
        let asked = k.engine.full_rebuild(None, engine::full::Reason::Owner, Some("made-up admin".into()));
        assert!(asked.is_err(), "a full rebuild was asked for once the engine had stopped: {asked:?}");
        let cancelled = k.engine.cancel_full_rebuild();
        assert!(cancelled.is_err(), "a full rebuild was cancelled once the engine had stopped: {cancelled:?}");
        assert_eq!(k.engine.full_rebuild_status().unwrap().as_ref(), Some(&left), "the record was written");
        assert_eq!(k.engine.writers_running(), 0, "a writer was left running");
    });
}

/// The same when nobody told the engine of the stop (its runtime dropped under it): a new history that lacks logs
/// the one in use was made from is never switched in.
#[test]
fn a_full_rebuild_never_switches_to_a_history_that_lacks_logs_the_one_in_use_has() {
    let first = rt();
    let (k, car, before) = first.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let before = rows_of(&k.engine, car);
        (k, car, before)
    });
    first.shutdown_timeout(std::time::Duration::from_secs(5));
    k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    full_worker_gone(&k.engine);
    let r = k.engine.full_rebuild_status().unwrap().unwrap();
    assert_ne!(r.status, engine::full::FullStatus::Done, "{r:#?}");
    assert_eq!(rows_of(&k.engine, car), before, "the history in use is as it was");
}

/// A server stopped in the middle of a full rebuild carries the same run on where it was when it starts again: the
/// same run (its id and start), its logs not decoded again, one run in the history.
#[test]
fn a_restart_mid_full_rebuild_resumes_rather_than_starting_over() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        k.engine.full_rebuild_crash_at(Some(engine::full::Phase::Days));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        k.engine.idle().await;
        let cut = k.engine.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == engine::full::Phase::Days, "{cut:#?}");
        assert_eq!(cut.logs_done, DAY.len() as u64);

        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        let r = full_done(&again).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!((r.id, r.started_ms), (cut.id, cut.started_ms), "the same run, carried on");
        assert_eq!((r.logs_done, r.logs_total), (DAY.len() as u64, DAY.len() as u64), "no log decoded twice: {r:#?}");
        let runs = again.rebuild_history().unwrap();
        assert_eq!(runs.len(), 1, "{runs:#?}");
        assert_eq!((runs[0].kind.as_str(), runs[0].state.as_str()), ("full", "done"));
    });
}

/// The full rebuild a new version calls for runs once: planned at the first look, never again on a plain restart
/// once it ended (nor after it failed: that one is offered, not retried).
#[test]
fn a_restart_after_a_version_rebuild_ended_does_nothing() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        assert!(k.engine.full_rebuild_auto_plan(0).unwrap().is_none(), "nothing out of date: nothing planned");
        k.engine.set_car_version(car, "decode-3.rules-1.dbc-00000000").unwrap();
        let planned = k.engine.full_rebuild_auto_plan(0).unwrap().expect("planned").0;
        assert_eq!(planned.reason, engine::full::Reason::Version);
        assert!(planned.causes.iter().any(|c| c.text.contains("positions are worked out differently")));
        assert!(planned.causes.iter().all(|c| c.code == "server_update"), "{:?}", planned.causes);
        assert!(k.engine.full_rebuild_auto_plan(0).unwrap().is_none(), "one at a time, once");
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!(engine::full::car_version(&k.db, car).unwrap(), Some(engine::full::derived_version()));

        // restarts: nothing out of date, nothing planned, nothing run
        for _ in 0..2 {
            let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
            again.start().unwrap();
            again.idle().await;
            assert!(again.version_stale().is_empty());
            assert!(again.full_rebuild_auto_plan(0).unwrap().is_none());
            assert_eq!(again.full_rebuild_status().unwrap().unwrap().id, r.id, "no new run");
            assert_eq!(again.rebuild_history().unwrap().len(), 1);
        }

        // one that failed for this version is not run again by a restart either (the notice offers it)
        k.engine.set_car_version(car, "decode-2.rules-3.dbc-00000000").unwrap();
        k.db.kv().delete("engine", "full-auto").unwrap();
        k.engine.full_rebuild_fail_at(Some(engine::full::Phase::Days));
        k.engine.full_rebuild_auto_plan(0).unwrap().expect("planned");
        assert_eq!(full_done(&k.engine).await.status, engine::full::FullStatus::Failed);
        k.engine.full_rebuild_fail_at(None);
        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        again.idle().await;
        assert_eq!(again.version_stale(), vec![car], "still out of date");
        assert!(again.full_rebuild_auto_plan(0).unwrap().is_none(), "not retried by itself");
    });
}

/// An update that changes two versions at once (the decoder and the rules) is one full rebuild naming both
/// changes; one that comes while a run is under way is taken into that run when the server starts again.
#[test]
fn two_version_changes_in_one_update_give_one_rebuild() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        k.engine.set_car_version(car, "decode-1.rules-1.dbc-00000000").unwrap();
        let planned = k.engine.full_rebuild_auto_plan(0).unwrap().expect("planned").0;
        let links: Vec<&str> = planned.causes.iter().filter_map(|c| c.link.as_deref()).collect();
        assert_eq!(
            links,
            [
                "docs/rebuilds.md#decode-2",
                "docs/rebuilds.md#decode-3",
                "docs/rebuilds.md#decode-4",
                "docs/rebuilds.md#rules-2",
                "docs/rebuilds.md#rules-3",
                "docs/rebuilds.md#rules-4",
                "docs/rebuilds.md#rules-5",
                "docs/rebuilds.md#rules-6",
                "docs/rebuilds.md#rules-7",
                "docs/rebuilds.md#rules-8",
                "docs/rebuilds.md#rules-9",
                "docs/rebuilds.md#rules-10",
                "docs/rebuilds.md#rules-11",
                "docs/rebuilds.md#rules-12",
                "docs/rebuilds.md#rules-13",
                "docs/rebuilds.md#rules-14"
            ],
            "{:#?}",
            planned.causes
        );
        assert!(k.engine.full_rebuild_auto_plan(0).unwrap().is_none());
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Done);
        assert_eq!(k.engine.rebuild_history().unwrap().len(), 1, "one run for both changes");

        // a run of an older server cut off by the update to this one: the same run takes this version on
        k.engine.set_car_version(car, "decode-2.rules-3.dbc-00000000").unwrap();
        k.engine.full_rebuild_crash_at(Some(engine::full::Phase::Days));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        k.engine.idle().await;
        let mut rec: serde_json::Value =
            serde_json::from_slice(&k.db.kv().get("engine", "full-rebuild").unwrap().unwrap()).unwrap();
        rec["version"] = serde_json::json!("decode-2.rules-3.dbc-00000000");
        k.db.kv().put("engine", "full-rebuild", &serde_json::to_vec(&rec).unwrap()).unwrap();
        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        let r2 = full_done(&again).await;
        assert_eq!(r2.status, engine::full::FullStatus::Done, "{r2:#?}");
        assert_eq!(r2.id, r.id + 1, "the run cut off, carried on: no second run");
        assert_eq!(r2.version, engine::full::derived_version());
        assert!(r2.causes.iter().any(|c| c.link.as_deref() == Some("docs/rebuilds.md#decode-3")), "{:?}", r2.causes);
        assert!(again.version_stale().is_empty());
        assert!(again.full_rebuild_auto_plan(0).unwrap().is_none(), "planned for this version: the run was it");
        assert_eq!(again.rebuild_history().unwrap().len(), 2);
    });
}

/// A new version's full rebuild waits a grace before it starts by itself: an admin can pause it, put it off until
/// tonight, or start it now; an admin's own ask meanwhile joins it.
#[test]
fn a_planned_full_rebuild_can_be_started_now_put_off_or_paused() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        k.engine.set_car_version(car, "decode-3.rules-2.dbc-00000000").unwrap();
        let planned = k.engine.full_rebuild_auto_plan(60_000).unwrap().expect("planned").0;
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        assert!(planned.held(now()), "{planned:#?}");
        assert_eq!(planned.hold_now(now()).unwrap().kind, engine::full::HoldKind::Grace);
        k.engine.full_rebuild_tick();
        k.engine.idle().await;
        let r = k.engine.full_rebuild_status().unwrap().unwrap();
        assert!(r.held(now()) && r.phase == engine::full::Phase::Queued && r.logs_done == 0, "it waits: {r:#?}");
        // (paused or put off at once, not still counting down its grace)
        let r = k.engine.full_rebuild_when(engine::full::When::Pause).unwrap().unwrap();
        assert_eq!(r.hold_now(now()).map(|h| h.kind), Some(engine::full::HoldKind::Paused), "{r:#?}");
        let at = engine::full::tonight_ms(now(), "UTC");
        assert!(at > now() && at - now() <= 86_400_000);
        let r = k.engine.full_rebuild_when(engine::full::When::Tonight(at)).unwrap().unwrap();
        let tonight = engine::full::Hold { kind: engine::full::HoldKind::Tonight, until_ms: Some(at) };
        assert_eq!(r.hold_now(now()), Some(tonight), "{r:#?}");
        // an admin's ask joins it, and it goes on now
        let joined = k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, Some("admin".into())).unwrap();
        assert_eq!(joined.id, planned.id, "one run");
        assert_eq!(joined.cars, vec![car]);
        assert!(
            joined.causes.iter().any(|c| c.code == "owner") && joined.causes.iter().any(|c| c.code == "server_update")
        );
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert!(engine::full::car_version(&k.db, car).unwrap() == Some(engine::full::derived_version()));
        assert!(k.engine.full_rebuild_when(engine::full::When::Now).unwrap().is_none(), "none under way");
        let runs = k.engine.rebuild_history().unwrap();
        assert_eq!(runs.len(), 1);
        let codes: Vec<&str> = runs[0].causes.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes.last(), Some(&"owner"), "{:?}", runs[0].causes);
        // the plan's reason comes first: the first change after the car's "decode-3.rules-2" (the decoder's before
        // the rules', each oldest first), whichever bumps this server has had since
        let first = engine::versions::BUMPS
            .iter()
            .find(|b| match b.part {
                engine::versions::Part::Decode => b.version > 3,
                engine::versions::Part::Rules => b.version > 2,
                engine::versions::Part::Trust => false,
            })
            .expect("a bump since decode-3.rules-2");
        assert_eq!(runs[0].causes[0].link, Some(format!("{}#{}", engine::versions::CHANGES_DOC, first.anchor())));
    });
}

/// A server killed while a full rebuild decodes carries on with the logs left, and its progress counts every log of
/// the car: the ones done before the restart too, in the bar and in the end's count. A full rebuild that holds a
/// day's records until the day's end (`full_hold_records`, the default) has written none of a day it was killed in
/// the middle of: it does that day's logs again, and counts the logs the same.
#[test]
fn a_full_rebuild_cut_off_while_decoding_still_counts_every_log() {
    for hold in [false, true] {
        cut_off_while_decoding(hold);
    }
}

fn cut_off_while_decoding(hold: bool) {
    let rt = rt();
    rt.block_on(async {
        // (each write waited for: a copy whose writes are held is made again after a kill, `late_…` in full_rebuild_stops)
        let opts = || Options { full_hold_records: hold, full_sync: engine::FullSync::Each, ..Options::default() };
        let k = kit_with(Options { workers: 2, ..opts() });
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let before = shape(&k, car);
        let all = DAY.len() as u64;
        k.engine.full_rebuild_crash_after_logs(Some(4));
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        k.engine.idle().await;
        let cut = k.engine.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == engine::full::Phase::Decoding, "{cut:#?}");

        let again = Engine::new(k.db.clone(), k.store.clone(), opts());
        // (stopped once more, a log on: what a status says in between)
        again.full_rebuild_crash_after_logs(Some(1));
        again.start().unwrap();
        again.idle().await;
        let mid = again.full_rebuild_status().unwrap().unwrap();
        assert!(mid.running() && mid.phase == engine::full::Phase::Decoding, "{mid:#?}");
        assert_eq!(mid.logs_total, all, "the car's logs, not only the ones left: {mid:#?}");
        // (held: the 4 logs of the day it was killed in were not written, so they are done again)
        let done_before = if hold { 0 } else { 4 };
        assert_eq!(mid.base_logs, done_before, "the rate is of the logs decoded since the restart: {mid:#?}");

        let third = Engine::new(k.db.clone(), k.store.clone(), opts());
        third.start().unwrap();
        let r = full_done(&third).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!((r.logs_done, r.logs_total), (all, all), "{r:#?}");
        assert!(r.bytes_done > 0 && r.bytes_done == r.bytes_total, "{r:#?}");
        let runs = third.rebuild_history().unwrap();
        assert_eq!((runs.len(), runs[0].logs), (1, all), "{runs:#?}");
        assert_eq!(shape(&k, car), before);
    });
}

/// Cuts a stored log's file short: the store can't read it any more.
fn damage_log(k: &Kit, i: u64) -> String {
    let (name, _, _) = minute(i, DAY[i as usize]);
    let file = k._dir.path().join("data/can").join(KEY).join(&name);
    let len = std::fs::metadata(&file).unwrap().len();
    std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(len / 2).unwrap();
    name
}

/// A stored log the history in use was made from that can't be read again: a full rebuild fails and keeps the old
/// history (which still has what the log held), saying which log; it never switches to a poorer one and says done.
#[test]
fn a_full_rebuild_keeps_the_old_history_when_a_stored_log_cant_be_read() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let before = shape(&k, car);
        assert_eq!(before.0.len(), 1, "{before:?}");
        // the drive's log
        let name = damage_log(&k, 0);
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&k.engine).await;
        assert_eq!(r.status, engine::full::FullStatus::Failed, "{r:#?}");
        let why = r.error.clone().unwrap_or_default();
        assert!(why.contains("1 stored log") && why.contains(&name) && why.contains("could not be read"), "{why}");
        assert!(!why.contains("server_error"), "{why}");
        assert_eq!(r.logs_failed, 1, "{r:#?}");
        assert!(r.errors.iter().any(|e| e.log.as_deref() == Some(name.as_str())), "{:#?}", r.errors);
        assert_eq!(shape(&k, car), before, "the old history, with the drive, is kept");
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
    });
}

/// The plain rebuild clears first, so it can't keep what an unreadable log held: it ends failed and says how many
/// logs it could not read, never `done`.
#[test]
fn a_rebuild_that_cant_read_a_stored_log_ends_failed_and_says_so() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let name = damage_log(&k, 2);
        let job = k.engine.rebuild(Scope::car(car)).unwrap();
        k.engine.idle().await;
        let job = k.engine.job(job.id).unwrap();
        assert_eq!(job.status, engine::JobStatus::Failed, "{job:#?}");
        assert_eq!((job.done, job.total, job.failed), (DAY.len() as u64, DAY.len() as u64, 1), "{job:#?}");
        let why = job.error.clone().unwrap_or_default();
        assert!(why.contains("1 of 6 stored logs") && why.contains(&name), "{why}");
        // the rest was made again
        assert_eq!(drives(&k, car).len(), 1);
    });
}

/// An ask that comes in the instant the last run's worker is going (its run ended, its flag not cleared yet) still
/// gets a worker.
#[test]
fn a_full_rebuild_asked_for_as_the_last_ones_worker_ends_runs() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e2 = k.engine.clone();
        k.engine.full_rebuild_exit_hook(Some(Arc::new(move || {
            e2.full_rebuild(Some(car), engine::full::Reason::Owner, Some("second".into())).unwrap();
        })));
        let first = k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, Some("first".into())).unwrap();
        let mut r = full_done(&k.engine).await;
        for _ in 0..100 {
            if r.id != first.id {
                break;
            }
            // (the first one's end was seen before the second began)
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            r = full_done(&k.engine).await;
        }
        assert_eq!(r.id, first.id + 1, "{r:#?}");
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!(r.by.as_deref(), Some("second"));
        assert_eq!(k.db.shadow_bytes(engine::full::SHADOW), 0);
        assert_eq!(k.engine.rebuild_history().unwrap().len(), 2);
    });
}

/// A rebuild that is told as ended has its entry in the rebuilds' history already: whoever sees the end and reads
/// the history at once (the status answer does) finds it there. A full rebuild and a plain one, a few times each.
#[test]
fn a_rebuild_seen_as_ended_is_in_the_rebuilds_history() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let spin = |e: Engine, ended: Box<dyn Fn(&Engine) -> bool + Send>| {
            std::thread::spawn(move || {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
                while !ended(&e) {
                    assert!(std::time::Instant::now() < until, "the rebuild did not end");
                    std::hint::spin_loop();
                }
                e.rebuild_history().unwrap()
            })
        };
        for round in 1..=6usize {
            let r = k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, Some("owner".into())).unwrap();
            let seen =
                spin(k.engine.clone(), Box::new(|e: &Engine| !e.full_rebuild_status().unwrap().unwrap().running()));
            let h = tokio::task::spawn_blocking(move || seen.join().unwrap()).await.unwrap();
            assert_eq!(h.len(), (2 * round - 1).min(engine::history::KEPT), "full rebuild {}: {h:#?}", r.id);
            assert_eq!((h[0].kind.as_str(), h[0].state.as_str(), h[0].started_ms), ("full", "done", r.started_ms));
            k.engine.idle().await;

            let job = k.engine.rebuild(Scope::car(car)).unwrap();
            let id = job.id;
            let seen = spin(
                k.engine.clone(),
                Box::new(move |e: &Engine| e.job(id).unwrap().status != engine::JobStatus::Running),
            );
            let h = tokio::task::spawn_blocking(move || seen.join().unwrap()).await.unwrap();
            assert_eq!(h.len(), (2 * round).min(engine::history::KEPT), "rebuild {id}: {h:#?}");
            assert_eq!((h[0].kind.as_str(), h[0].state.as_str()), ("car", "done"), "{h:#?}");
            k.engine.idle().await;
        }
    });
}

/// Cuts a file of the car's folder in the db short (`rel` under `db/cars/<car>/`).
fn damage_db_file(k: &Kit, car: u32, rel: &str) {
    let file = k._dir.path().join("data/db/cars").join(car.to_string()).join(rel);
    let len = std::fs::metadata(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display())).len();
    std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(len / 2).unwrap();
}

/// The server started again on the kit's folders (nothing kept in memory from before).
fn restarted(k: Kit) -> Kit {
    let Kit { _dir, store, judge, engine, db, vault } = k;
    drop((engine, db));
    let db = db::Db::open(&_dir.path().join("data"), vault.clone(), db::Options::default()).unwrap();
    let engine = Engine::new(db.clone(), store.clone(), Options { workers: 2, ..Options::default() });
    engine.start().unwrap();
    Kit { _dir, store, judge, engine, db, vault }
}

/// A damaged day file of the samples decoded from the logs is no reason to lose the history: everything in it is
/// made again from the stored logs, so a rebuild puts a new file in its place (the damaged one set aside) and the
/// drives and charges come back as they were, after a rebuild of everything and of a part of the day alike.
#[test]
fn a_rebuild_mends_a_damaged_day_of_decoded_samples() {
    let rt = rt();
    rt.block_on(async {
        for part in [None, Some((T0_MS + 120_000, T0_MS + 180_000))] {
            let k = kit();
            for i in 0..DAY.len() as u64 {
                send(&k, i).await;
            }
            k.engine.idle().await;
            let car = the_car(&k);
            let before = shape(&k, car);
            let samples = k.db.read_points::<model::Sample>(car, model::Stream::Smo, 0, u64::MAX).unwrap();
            assert!(samples.len() > 300, "{}", samples.len());
            // (the day as it is kept once the server was idle: one sealed file; a journal cut short only loses
            // its tail)
            k.db.settle(car, u64::MAX).unwrap();
            let file = "seg/samples.can/2026-01-01.snap";
            damage_db_file(&k, car, file);
            let k = restarted(k);
            k.engine.idle().await;
            assert!(k.db.read_points::<model::Sample>(car, model::Stream::Smo, 0, u64::MAX).is_err(), "{file}");
            let scope = Scope { car: Some(car), from_ms: part.map(|p| p.0), to_ms: part.map(|p| p.1) };
            let job = k.engine.rebuild(scope).unwrap();
            k.engine.idle().await;
            let job = k.engine.job(job.id).unwrap();
            assert_eq!(job.status, engine::JobStatus::Done, "{file} {part:?}: {job:#?}");
            assert_eq!(shape(&k, car), before, "{file} {part:?}");
            let again = k.db.read_points::<model::Sample>(car, model::Stream::Smo, 0, u64::MAX).unwrap();
            assert_eq!(again.len(), samples.len(), "{file} {part:?}: every sample made again");
            let health =
                tokio::task::block_in_place(|| query::system::health(&k.engine, car, &Period::all())).unwrap().body;
            assert!(!health.rebuild_pending, "{file} {part:?}");
        }
    });
}

/// Each reason a stored log was left out is said as it is: a log that can't be decoded is `unreadable`, one that
/// names another car's VIN is `other_vin`; neither is a log that failed its check.
#[test]
fn unknown_time_says_why_its_log_was_left_out() {
    let rt = rt();
    rt.block_on(async {
        let reasons_of = |k: &Kit, car| {
            let h = tokio::task::block_in_place(|| query::system::health(&k.engine, car, &Period::all())).unwrap().body;
            h.unknown_spans.iter().map(|u| u.reason).collect::<Vec<_>>()
        };
        // a log whose bytes are no candump log: it is stored, and can't be decoded
        let k = kit();
        for i in [0, 1, 2, 4, 5] {
            send(&k, i).await;
        }
        let (name, _, side) = minute(3, Minute::Charging);
        upload(&k, &name, b"not a log").await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let r = reasons_of(&k, car);
        assert!(r.contains(&"unreadable") && !r.contains(&"failed_check"), "{r:?}");
        // a log that names another car's VIN, in the middle of the car's own
        let k = kit();
        for i in [0, 1, 2, 4, 5] {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let (name, log, side) = minute_of(KEY, 3, Minute::Charging, LON, Some(VIN2));
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        let r = reasons_of(&k, car);
        assert!(r.contains(&"other_vin") && !r.contains(&"failed_check"), "{r:?}");
    });
}

/// A cancel that comes in the instant a run is paused (the worker still there, about to go) used to leave a run that
/// is "running", paused and asked to stop, for ever: nothing was left to see the cancel. A restart, or the watch,
/// now ends it cancelled; a paused run's progress never ticks a time left.
#[test]
fn a_cancel_that_met_a_pause_is_finished_not_kept_paused() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        // the worker is cut off while decoding, and in the instant before it goes the run is paused and cancelled
        e.full_rebuild_crash_after_logs(Some(3));
        let e2 = e.clone();
        e.full_rebuild_exit_hook(Some(Arc::new(move || {
            e2.full_rebuild_when(engine::full::When::Pause).unwrap();
            assert!(e2.cancel_full_rebuild().unwrap());
        })));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        e.idle().await;
        let r = e.full_rebuild_status().unwrap().unwrap();
        assert!(r.running() && r.cancel && r.held(r.phase_started_ms + 60_000), "the meeting: {r:#?}");
        // a paused run has no speed and no time left, whatever the clock says
        let rates = r.rates(r.phase_started_ms + 60_000);
        assert!(rates.eta_ms.is_none() && rates.logs_per_s.is_none() && rates.bytes_per_s.is_none(), "{rates:?}");
        // the watch finds it and ends it
        e.full_rebuild_exit_hook(None);
        e.full_rebuild_tick();
        let r = full_done(&e).await;
        assert_eq!(r.status, engine::full::FullStatus::Cancelled, "{r:#?}");
        assert_eq!(e.rebuild_history().unwrap()[0].state, "cancelled");
        assert!(!e.full_rebuild_status().unwrap().unwrap().running());
    });
}

/// The same meeting, then the server restarts: the run is finished as cancelled, not carried on paused.
#[test]
fn a_restart_finishes_a_run_that_was_asked_to_stop_while_paused() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        e.full_rebuild_crash_after_logs(Some(3));
        let e2 = e.clone();
        e.full_rebuild_exit_hook(Some(Arc::new(move || {
            e2.full_rebuild_when(engine::full::When::Pause).unwrap();
            assert!(e2.cancel_full_rebuild().unwrap());
        })));
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        e.idle().await;
        let again = Engine::new(k.db.clone(), k.store.clone(), Options::default());
        again.start().unwrap();
        let r = full_done(&again).await;
        assert_eq!(r.status, engine::full::FullStatus::Cancelled, "{r:#?}");
    });
}

/// The engine's clock in the test below: each reading moves it on by `STEP_MS` (0: it stands still).
static CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000);
static STEP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn stepping_clock() -> u64 {
    use std::sync::atomic::Ordering::SeqCst;
    CLOCK_MS.fetch_add(STEP_MS.load(SeqCst), SeqCst)
}

/// The `now` events waiting on `rx`, newest last.
fn nows(rx: &mut tokio::sync::broadcast::Receiver<engine::Event>) -> Vec<query::now::NowView> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if let engine::Event::Now { now, .. } = e {
            out.push((*now).clone());
        }
    }
    out
}

/// A rebuild in place sends the car's newest values to the live stream at most once a second (by the engine's
/// clock), and always once more when it ends, so the last state arrives; logs told outside a rebuild send theirs
/// as they are worked on.
#[test]
fn a_rebuild_sends_the_newest_values_once_a_second_and_the_last_at_its_end() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = rt();
    rt.block_on(async {
        STEP_MS.store(0, SeqCst);
        let k = kit_with(Options { workers: 2, window_batch: 1, clock: stepping_clock, ..Options::default() });
        let mut rx = k.engine.subscribe();
        let before = k.engine.stats().windows_rebuilt;
        for i in 0..40 {
            let (name, log, side) = minute(i, Minute::Parked);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let windows = k.engine.stats().windows_rebuilt - before;
        assert!(windows >= 30, "{windows} windows");
        // (the clock stood still: logs told outside a rebuild are not held back)
        let live = nows(&mut rx);
        // (each live log's newest values go out twice: as soon as it arrives, from the live fast path, and once its
        // window is rebuilt. The car's lane sends a log's Now at once only where its merge moved the Now on: a log the
        // fast path did not read (the first, its car not known yet), or one the lane merged a moment before the fast
        // path did, which sends it too; at most one more a log, and one each time the car's build changed as it was
        // brought up to date after a lane run, every event one of these)
        let s = k.engine.live_stats();
        let built = k.engine.build_fresh_sent_for_tests();
        assert!(s.sent <= 40 && s.sent_by_log <= 40 && built <= 40, "{s:?}, {built} for the build");
        assert!(
            live.len() as u64 >= windows && live.len() as u64 <= windows + s.sent + s.sent_by_log + built,
            "a newest-values event for every window of the live logs and every log: {} for {windows}, {s:?}",
            live.len()
        );

        // the clock standing still: the first window's, then the one the rebuild's end sends
        let before = k.engine.stats().windows_rebuilt;
        k.engine.rebuild(Scope::car(car)).unwrap();
        k.engine.idle().await;
        let windows = k.engine.stats().windows_rebuilt - before;
        assert!(windows >= 30, "{windows} windows rebuilt");
        let sent = nows(&mut rx);
        assert_eq!(sent.len(), 2, "{windows} windows, {} events", sent.len());
        let last = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(sent.last(), Some(&last), "the last state is the one sent");

        // a clock that moves 400 ms a reading: one in three windows, and the end
        STEP_MS.store(400, SeqCst);
        let before = k.engine.stats().windows_rebuilt;
        k.engine.rebuild(Scope::car(car)).unwrap();
        k.engine.idle().await;
        let windows = k.engine.stats().windows_rebuilt - before;
        let sent = nows(&mut rx);
        assert!(
            sent.len() as u64 >= windows / 3 && (sent.len() as u64) <= windows / 3 + 2,
            "{windows} windows, {} events",
            sent.len()
        );
        assert_eq!(sent.last(), Some(&last));

        // after the rebuild a log told is sent at once again
        STEP_MS.store(0, SeqCst);
        let (name, log, side) = minute(40, Minute::Parked);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        assert!(!nows(&mut rx).is_empty(), "a live log sends its newest values");
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    });
}

// ---- a damaged drives table is mended ----

/// How many made-up imported drives the table has (enough that its snapshot spans several 64 KiB chunks).
const IMPORTED: u64 = 1200;

/// A TeslaMate drive whose values do not compress away.
fn imported_row(car: u32, n: u64, seed: &mut u64) -> model::Drive {
    fn next(seed: &mut u64) -> u64 {
        *seed ^= *seed >> 12;
        *seed ^= *seed << 25;
        *seed ^= *seed >> 27;
        seed.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    let mut f = |scale: f64| (next(seed) >> 11) as f64 / (1u64 << 53) as f64 * scale;
    let start_ms = T0_MS - (IMPORTED - n) * 3 * 3_600_000;
    model::Drive {
        id: engine::importer::imported_id(car, n as i64 + 1),
        car,
        start_ms,
        end_ms: start_ms + 1_200_000,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: Some(format!("Made-up Street {:x}", f(1e15) as u64)),
        end_address: Some(format!("Made-up Lane {:x}", f(1e15) as u64)),
        start_odometer_km: Some(f(100_000.0)),
        end_odometer_km: Some(f(100_000.0)),
        distance_km: Some(f(100.0)),
        speed_max_kmh: Some(f(160.0)),
        power_max_kw: Some(f(200.0)),
        power_min_kw: Some(-f(80.0)),
        energy_used_kwh: Some(f(30.0)),
        start_soc: Some(f(100.0)),
        end_soc: Some(f(100.0)),
        start_range_km: Some(f(400.0)),
        end_range_km: Some(f(400.0)),
        outside_temp_avg_c: Some(f(30.0)),
        inside_temp_avg_c: Some(f(30.0)),
        ascent_m: Some(f(500.0)),
        descent_m: Some(f(500.0)),
        source: Source::Teslamate,
        inputs: model::Inputs::NONE,
        rules_version: 0,
    }
}

/// The imports' kept uploads, as a test has them: what they give, and what they can't.
struct Kept {
    drives: Vec<model::Drive>,
    gone: Vec<engine::repair::Gone>,
}

impl engine::repair::ImportReplay for Kept {
    fn drives(&self, _: &Engine, _: u32) -> Result<engine::repair::Replayed, engine::repair::Unavailable> {
        Ok(engine::repair::Replayed { drives: self.drives.clone(), gone: self.gone.clone(), held_out: Vec::new() })
    }
}

/// Imports whose jobs can't be read: why.
struct CantRead(String);

impl engine::repair::ImportReplay for CantRead {
    fn drives(&self, _: &Engine, _: u32) -> Result<engine::repair::Replayed, engine::repair::Unavailable> {
        Err(engine::repair::Unavailable::Unreadable { why: self.0.clone() })
    }
}

struct Fx {
    dir: tempfile::TempDir,
    store: Store,
    vault: Arc<vault::Vault>,
    car: u32,
    /// The id the drive from the logs was given in the table (its start does not give it), and the id its start
    /// gives.
    carried: u64,
    plain: u64,
    imported: Vec<model::Drive>,
}

impl Fx {
    fn file(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join("data/db/cars").join(self.car.to_string()).join(name)
    }
}

fn set_purpose(e: &Engine, car: u32, id: u64, purpose: &str, note: &str) {
    engine::query::logbook::set_purpose(e, car, id, purpose, Some("a relation"), Some(note), 1).unwrap();
}

/// A car with its history made from logs (one drive and one charge), the table of its drives holding that drive
/// under a carried id and the imported ones, folded into a snapshot of several chunks, then `journal` more imported
/// rows added one by one (they stay in the journal). Purposes on the carried id and on two imported rows.
async fn fixture(journal: u64) -> Fx {
    let k = kit();
    for i in 0..DAY.len() as u64 {
        send(&k, i).await;
    }
    k.engine.idle().await;
    let car = the_car(&k);
    let live: model::Drive = k.db.list::<model::Drive>(car, &db::Query::default()).unwrap().items.remove(0);
    assert_eq!(live.source, Source::Live);
    let carried = (u64::from(car) << 32) | ((live.start_ms + 20_000) / 1000);
    let plain = (u64::from(car) << 32) | (live.start_ms / 1000);
    assert_eq!(live.id, plain);
    k.db.delete::<model::Drive>(car, &[plain]).unwrap();
    k.db.upsert(car, &[model::Drive { id: carried, ..live.clone() }]).unwrap();
    let mut seed = 0x1234_5678_9ABC_DEF1u64;
    let imported: Vec<model::Drive> = (0..IMPORTED).map(|n| imported_row(car, n, &mut seed)).collect();
    k.db.upsert(car, &imported).unwrap();
    set_purpose(&k.engine, car, carried, "business", "on the carried id");
    set_purpose(&k.engine, car, imported[10].id, "commute", "an imported row near the start");
    set_purpose(&k.engine, car, imported[1100].id, "private", "an imported row near the end");
    k.db.settle(car, u64::MAX).unwrap();
    let mut more = Vec::new();
    for n in 0..journal {
        let mut d = imported_row(car, n, &mut seed);
        d.id = engine::importer::imported_id(car, 5000 + n as i64);
        d.start_ms = T0_MS - 10 * 86_400_000 + n * 3_600_000;
        d.end_ms = d.start_ms + 600_000;
        k.db.upsert(car, std::slice::from_ref(&d)).unwrap();
        more.push(d);
    }
    let Kit { _dir: dir, store, vault, engine, db, .. } = k;
    drop((engine, db));
    let fx = Fx { dir, store, vault, car, carried, plain, imported: [imported, more].concat() };
    let size = std::fs::metadata(fx.file("drives.snap")).unwrap().len() as usize - vault::stream::HEADER;
    let chunks = size.div_ceil(vault::stream::CHUNK + vault::stream::TAG);
    assert!(chunks >= 4, "{chunks} chunks: the snapshot should span several");
    fx
}

/// The server started again on the folder, with these kept uploads.
fn restart(fx: &Fx, kept: Option<Kept>) -> Engine {
    let db = db::Db::open(&fx.dir.path().join("data"), fx.vault.clone(), db::Options::default()).unwrap();
    let e = Engine::new(db, fx.store.clone(), Options { workers: 2, ..Options::default() });
    if let Some(k) = kept {
        e.set_import_replay(Arc::new(k));
    }
    e.start().unwrap();
    e
}

fn cut_in_half(p: &std::path::Path) {
    let b = std::fs::read(p).unwrap();
    std::fs::write(p, &b[..b.len() / 2]).unwrap();
}

fn flip_in_chunk(p: &std::path::Path, chunk: usize) {
    let mut b = std::fs::read(p).unwrap();
    b[vault::stream::HEADER + chunk * (vault::stream::CHUNK + vault::stream::TAG) + 100] ^= 0x40;
    std::fs::write(p, b).unwrap();
}

/// The owner's purposes kept for a car (`aside`: those kept aside), by drive id, with their notes.
fn purposes(db: &db::Db, car: u32, aside: bool) -> std::collections::BTreeMap<u64, String> {
    let prefix = format!("car/{car}/{}/", if aside { "purposes-unmatched" } else { "purposes" });
    let mut out = std::collections::BTreeMap::new();
    for key in db.kv().keys("drives").unwrap().into_iter().filter(|k| k.starts_with(&prefix)) {
        let v: serde_json::Value = serde_json::from_slice(&db.kv().get("drives", &key).unwrap().unwrap()).unwrap();
        for (id, p) in v.as_object().unwrap() {
            out.insert(id.parse().unwrap(), p["note"].as_str().unwrap().to_string());
        }
    }
    out
}

fn drive_rows(e: &Engine, car: u32) -> Vec<model::Drive> {
    let mut all = Vec::new();
    let mut q = db::Query::default().oldest_first().limit(db::MAX_PAGE);
    loop {
        let page = e.db().list::<model::Drive>(car, &q).unwrap();
        all.extend(page.items);
        match page.next {
            Some(c) => q.after = Some(c),
            None => return all,
        }
    }
}

/// The files put aside, by name.
fn aside_files(fx: &Fx) -> Vec<String> {
    let mut v = Vec::new();
    for d in std::fs::read_dir(fx.file("aside")).unwrap().flatten() {
        for f in std::fs::read_dir(d.path()).unwrap().flatten() {
            v.push(f.file_name().to_string_lossy().into_owned());
        }
    }
    v.sort();
    v
}

/// What a table mended from a snapshot lost in its second part looks like once the history is made again.
fn assert_mended_from_a_cut_snapshot(fx: &Fx, e: &Engine) {
    let car = fx.car;
    let rows = drive_rows(e, car);
    let (live, imported): (Vec<_>, Vec<_>) = rows.iter().partition(|d| d.source == Source::Live);
    assert_eq!(imported.len(), fx.imported.len(), "every imported row is back");
    assert!(fx.imported.iter().all(|d| rows.contains(d)), "each as it was imported");
    assert_eq!(live.iter().map(|d| d.id).collect::<Vec<_>>(), vec![fx.plain], "the drive from the logs, made again");
    assert!(e.db().damaged().is_empty(), "{:?}", e.db().damaged());
    // the owner's purposes: the carried id's goes to the drive made again, the imported ones stay where they were
    let p = purposes(e.db(), car, false);
    assert_eq!(p.get(&fx.plain).map(String::as_str), Some("on the carried id"), "{p:?}");
    assert_eq!(p.get(&fx.imported[10].id).map(String::as_str), Some("an imported row near the start"));
    assert_eq!(p.get(&fx.imported[1100].id).map(String::as_str), Some("an imported row near the end"));
    assert!(!p.contains_key(&fx.carried) && p.len() == 3, "{p:?}");
    assert!(purposes(e.db(), car, true).is_empty());
    // what was done and what was not
    let r = e.repair_report(car).unwrap().expect("a report");
    assert!(r.finished_ms.is_some(), "{r:#?}");
    assert!(r.salvaged > 100 && r.salvaged < IMPORTED, "{r:#?}");
    assert_eq!(r.salvaged + r.reimported, IMPORTED, "{r:#?}");
    assert_eq!((r.relinked, r.unmatched), (1, 0), "{r:#?}");
    assert_eq!(r.rebuilt, Some(1), "{r:#?}");
    assert!(r.lost.is_empty(), "everything came back: {:#?}", r.lost);
    assert!(r.aside.as_deref().is_some_and(|a| a.contains("/aside/")), "{r:#?}");
    assert_eq!(aside_files(fx), ["NOTE.txt", "drives.snap"], "the damaged file is kept, never deleted");
    assert!(r.damage.iter().any(|d| d.contains("snapshot")), "{:?}", r.damage);
}

#[test]
fn a_full_rebuild_mends_a_drives_snapshot_cut_in_half() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let e = restart(&fx, Some(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        e.idle().await;
        assert!(e.db().count::<model::Drive>(fx.car).is_err(), "the table does not read");
        e.full_rebuild(Some(fx.car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_mended_from_a_cut_snapshot(&fx, &e);
    });
}

#[test]
fn a_full_rebuild_mends_a_drives_snapshot_with_one_bad_chunk() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        flip_in_chunk(&fx.file("drives.snap"), 1);
        let e = restart(&fx, Some(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        e.idle().await;
        assert!(e.db().count::<model::Drive>(fx.car).is_err());
        e.full_rebuild(Some(fx.car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_mended_from_a_cut_snapshot(&fx, &e);
    });
}

#[test]
fn a_plain_rebuild_mends_a_damaged_drives_table() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let e = restart(&fx, Some(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        e.idle().await;
        let job = e.rebuild(Scope::car(fx.car)).unwrap();
        e.idle().await;
        let done = e.job(job.id).unwrap();
        assert_eq!(done.status, engine::JobStatus::Done, "{done:?}");
        assert_mended_from_a_cut_snapshot(&fx, &e);
    });
}

#[test]
fn imported_rows_without_a_kept_upload_are_reported_lost_with_their_span() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        // the import's upload was discarded: it is said what it covered
        let last = fx.imported.len() - 1;
        let (from, to) = (fx.imported[0].start_ms, fx.imported[last].end_ms);
        let gone = engine::repair::Gone {
            source: Source::Teslamate,
            name: "made-up-backup.sql".into(),
            from_ms: Some(from),
            to_ms: Some(to),
            why: "it was discarded".into(),
        };
        let e = restart(&fx, Some(Kept { drives: Vec::new(), gone: vec![gone] }));
        e.idle().await;
        let job = e.rebuild(Scope::car(fx.car)).unwrap();
        e.idle().await;
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Done);
        let r = e.repair_report(fx.car).unwrap().unwrap();
        assert_eq!(r.reimported, 0, "{r:#?}");
        let found = drive_rows(&e, fx.car).iter().filter(|d| d.source == Source::Teslamate).count() as u64;
        assert_eq!(found, r.salvaged, "only what read is there");
        let l = r.lost.iter().find(|l| l.what == "imported drives").expect("said lost");
        assert_eq!((l.source.as_str(), l.expected, l.found), ("teslamate", Some(IMPORTED), Some(found)), "{l:#?}");
        assert_eq!((l.from_ms, l.to_ms), (Some(from), Some(to)), "its span");
        assert!(l.why.contains("made-up-backup.sql") && l.why.contains("it was discarded"), "{}", l.why);
        // with no way to read the uploads at all, the loss is said all the same, from where the snapshot was cut
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let e = restart(&fx, None);
        e.idle().await;
        let job = e.rebuild(Scope::car(fx.car)).unwrap();
        e.idle().await;
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Done);
        let r = e.repair_report(fx.car).unwrap().unwrap();
        let l = r.lost.iter().find(|l| l.what == "imported drives").expect("said lost");
        assert!(l.from_ms.is_some_and(|f| f > fx.imported[0].start_ms && f < fx.imported[last].start_ms), "{l:#?}");
        assert_eq!(l.to_ms, None);
        assert!(l.why.contains("no kept upload"), "{}", l.why);
        assert_eq!(aside_files(&fx), ["NOTE.txt", "drives.snap"]);
    });
}

#[test]
fn a_bad_journal_record_loses_only_its_change_and_says_so() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(5).await;
        // the journal: its header, then one record per change; the second change's record is damaged
        let log = fx.file("drives.log");
        let mut b = std::fs::read(&log).unwrap();
        let after = |b: &[u8], p: usize| p + 4 + u32::from_be_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) as usize;
        let second = after(&b, vault::records::HEADER);
        let third = after(&b, second);
        b[third + 4 + 40] ^= 0x40;
        std::fs::write(&log, &b).unwrap();
        let e = restart(&fx, None);
        e.idle().await;
        assert!(e.db().count::<model::Drive>(fx.car).is_err());
        // a purpose that was kept aside before the damage
        let old = r#"{"7777":{"purpose":"private","relation":null,"note":"older","at_ms":1}}"#;
        e.db().kv().put("drives", &format!("car/{}/purposes-unmatched/2020-01", fx.car), old.as_bytes()).unwrap();
        let job = e.rebuild(Scope::car(fx.car)).unwrap();
        e.idle().await;
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Done);
        let rows = drive_rows(&e, fx.car);
        // every imported row but the one of the lost change
        let missing: Vec<_> = fx.imported.iter().filter(|d| !rows.iter().any(|r| r.id == d.id)).collect();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, engine::importer::imported_id(fx.car, 5001));
        assert_eq!(rows.iter().filter(|d| d.source == Source::Teslamate).count(), fx.imported.len() - 1);
        let r = e.repair_report(fx.car).unwrap().unwrap();
        // (the snapshot's rows, its drive from the logs, and the four changes that read)
        assert_eq!((r.salvaged, r.reimported), (IMPORTED + 1 + 4, 0), "{r:#?}");
        assert!(r.damage.iter().any(|d| d.contains("journal") && d.contains("1 changes")), "{:?}", r.damage);
        let l = r.lost.iter().find(|l| l.what == "imported drives").expect("said lost");
        assert_eq!((l.expected, l.found, l.from_ms, l.to_ms), (Some(IMPORTED + 5), Some(IMPORTED + 4), None, None));
        assert!(l.why.contains("no kept upload"), "{}", l.why);
        assert_eq!(aside_files(&fx), ["NOTE.txt", "drives.log", "drives.snap"], "both files kept");
        // the whole history was rebuilt, and the drive made again kept the id it was read with, its purpose on it
        assert!(rows.iter().any(|d| d.id == fx.carried) && rows.iter().all(|d| d.id != fx.plain));
        let p = purposes(e.db(), fx.car, false);
        assert_eq!((p.len(), p.get(&fx.carried).map(String::as_str)), (3, Some("on the carried id")), "{p:?}");
        assert_eq!(r.relinked, 0, "{r:#?}");
        // the rows made from the logs are counted as made again (the rebuild cleared the one that read)
        assert_eq!(r.rebuilt, Some(1), "{r:#?}");
        // the purpose kept aside before is not this repair's loss
        assert_eq!(r.unmatched, 1, "{r:#?}");
        assert!(!r.lost.iter().any(|l| l.what.starts_with("purposes")), "{:#?}", r.lost);
    });
}

#[test]
fn a_purpose_whose_drive_is_gone_is_kept_aside_and_reported() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        let car = fx.car;
        // a drive no log gives, and its purpose
        let ghost = {
            let e = restart(&fx, None);
            let mut d = fx.imported[3].clone();
            d.source = Source::Live;
            d.id = (u64::from(car) << 32) | (d.start_ms / 1000);
            e.db().upsert(car, std::slice::from_ref(&d)).unwrap();
            set_purpose(&e, car, d.id, "private", "on a drive no log gives");
            e.db().settle(car, u64::MAX).unwrap();
            d.id
        };
        cut_in_half(&fx.file("drives.snap"));
        // the uploads give back the first 300 imported rows only: the imported row with a purpose near the end is gone
        let e = restart(&fx, Some(Kept { drives: fx.imported[..300].to_vec(), gone: Vec::new() }));
        e.idle().await;
        e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&e).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        let lost_row = fx.imported[1100].id;
        let rows = drive_rows(&e, car);
        assert!(rows.iter().all(|d| d.id != ghost && d.id != lost_row));
        let (own, aside) = (purposes(e.db(), car, false), purposes(e.db(), car, true));
        assert_eq!(own.get(&fx.plain).map(String::as_str), Some("on the carried id"), "{own:?}");
        assert_eq!(own.get(&fx.imported[10].id).map(String::as_str), Some("an imported row near the start"));
        assert_eq!(aside.get(&lost_row).map(String::as_str), Some("an imported row near the end"), "{aside:?}");
        assert_eq!(aside.get(&ghost).map(String::as_str), Some("on a drive no log gives"), "{aside:?}");
        assert!(!own.contains_key(&lost_row) && !own.contains_key(&ghost));
        let rep = e.repair_report(car).unwrap().unwrap();
        assert_eq!((rep.relinked, rep.unmatched), (1, 2), "{rep:#?}");
        let said = rep.lost.iter().find(|l| l.what.starts_with("purposes")).expect("said");
        assert_eq!((said.expected, said.found), (Some(2), Some(0)), "{said:#?}");
        let live = rep.lost.iter().find(|l| l.what == "drives made from logs").expect("said");
        assert_eq!((live.expected, live.found), (Some(2), Some(1)), "{live:#?}");
    });
}

/// Uploads that notice whether the damaged table is still where it was when they are read.
struct Watching {
    table: std::path::PathBuf,
    saw_it_in_place: Arc<std::sync::atomic::AtomicBool>,
    drives: Vec<model::Drive>,
}

impl engine::repair::ImportReplay for Watching {
    fn drives(&self, _: &Engine, _: u32) -> Result<engine::repair::Replayed, engine::repair::Unavailable> {
        self.saw_it_in_place.store(self.table.exists(), std::sync::atomic::Ordering::SeqCst);
        Ok(engine::repair::Replayed { drives: self.drives.clone(), ..Default::default() })
    }
}

#[test]
fn a_repair_reads_the_uploads_before_it_sets_anything_aside() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let saw = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let e = restart(&fx, None);
        e.set_import_replay(Arc::new(Watching {
            table: fx.file("drives.snap"),
            saw_it_in_place: saw.clone(),
            drives: fx.imported.clone(),
        }));
        e.idle().await;
        let job = e.rebuild(Scope::car(fx.car)).unwrap();
        e.idle().await;
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Done);
        assert!(saw.load(std::sync::atomic::Ordering::SeqCst), "the files were moved before the uploads were read");
        assert_mended_from_a_cut_snapshot(&fx, &e);
    });
}

#[test]
fn rows_an_earlier_check_moved_to_another_car_are_not_put_back_and_are_said() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let e = restart(&fx, Some(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        e.idle().await;
        // ten of the imported rows are on another car (moved there by a check no import job noted)
        let other = engine::rehome::new_car(&e, "Another car").unwrap();
        let moved: Vec<model::Drive> = fx.imported[1100..1110]
            .iter()
            .map(|d| model::Drive {
                id: engine::importer::imported_id(other, (d.id & 0xFF_FFFF_FFFF) as i64),
                car: other,
                ..d.clone()
            })
            .collect();
        e.db().upsert(other, &moved).unwrap();
        let job = e.rebuild(Scope::car(fx.car)).unwrap();
        e.idle().await;
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Done);
        let rows = drive_rows(&e, fx.car);
        let here = rows.iter().filter(|d| d.source == Source::Teslamate).count();
        assert_eq!(here, fx.imported.len() - 10, "the ten stay where they are");
        let r = e.repair_report(fx.car).unwrap().unwrap();
        let l = r.lost.iter().find(|l| l.what == "imported drives").expect("said");
        assert_eq!((l.expected, l.found), (Some(IMPORTED), Some(IMPORTED - 10)), "{l:#?}");
        assert!(l.why.contains(&format!("10 rows are on car {other}")), "{}", l.why);
        assert_eq!(drive_rows(&e, other).len(), 10);
    });
}

/// The server killed once the table was written again and before the rebuild that follows began: the rebuild is asked
/// for by whoever looks after the report next, and by the next start of itself, so the drives made from the logs come
/// back.
#[test]
fn a_repair_cut_off_before_its_rebuild_gets_it() {
    let rt = rt();
    rt.block_on(async {
        for killed in [false, true] {
            let fx = fixture(0).await;
            cut_in_half(&fx.file("drives.snap"));
            let kept = || Some(Kept { drives: fx.imported.clone(), gone: Vec::new() });
            let mut e = restart(&fx, kept());
            e.idle().await;
            let r = e.repair_drives_table_without_rebuild(fx.car).unwrap().expect("repaired");
            assert!(r.running(), "no rebuild has run");
            assert!(drive_rows(&e, fx.car).iter().all(|d| d.source != Source::Live));
            if killed {
                drop(e);
                e = restart(&fx, kept());
            } else {
                e.settle_repair(fx.car).unwrap();
            }
            e.idle().await;
            assert_mended_from_a_cut_snapshot(&fx, &e);
            let r = e.repair_report(fx.car).unwrap().unwrap();
            assert!(!r.notes.iter().any(|n| n.contains("did not end")), "{:?}", r.notes);
        }
    });
}

/// A repair whose rebuild was cancelled is ended and says so, and no start asks for it again. One that a server before
/// ended so because the server had stopped is taken up again, once.
#[test]
fn a_repair_whose_rebuild_was_cancelled_is_ended_and_says_so() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let kept = || Some(Kept { drives: fx.imported.clone(), gone: Vec::new() });
        let e = restart(&fx, kept());
        e.idle().await;
        e.repair_drives_table_without_rebuild(fx.car).unwrap().expect("repaired");
        // the job is held before it starts until it is cancelled
        let hold = Arc::new(std::sync::Barrier::new(2));
        e.job_start_hook_set(Some(hold.clone()));
        e.settle_repair(fx.car).unwrap();
        let job = e.jobs().into_iter().next().expect("the rebuild is asked for");
        assert!(e.cancel(job.id));
        std::thread::spawn(move || hold.wait());
        e.idle().await;
        assert_eq!(e.job(job.id).unwrap().status, engine::JobStatus::Cancelled);
        e.settle_repair(fx.car).unwrap();
        let ended = e.repair_report(fx.car).unwrap().unwrap();
        assert!(ended.finished_ms.is_some(), "{ended:#?}");
        assert!(ended.notes.iter().any(|n| n.contains("did not end")), "{:?}", ended.notes);
        let lost = ended.lost.iter().find(|l| l.what == "drives made from logs").expect("said lost");
        assert!(lost.why.contains("did not end"), "{lost:#?}");
        assert!(!e.rebuild_pending(fx.car), "a cancelled rebuild is still noted as asked for");
        drop(e);
        let e = restart(&fx, kept());
        e.idle().await;
        assert_eq!(e.repair_report(fx.car).unwrap().unwrap(), ended, "asked for again though it was cancelled");

        // as a server before kept it
        let key = format!("car/{}/repair/drives", fx.car);
        let raw = e.db().kv().get("engine", &key).unwrap().unwrap();
        let mut old: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert!(old.as_object_mut().unwrap().remove("given_up").is_some());
        e.db().kv().put("engine", &key, &serde_json::to_vec(&old).unwrap()).unwrap();
        drop(e);
        let e = restart(&fx, kept());
        e.idle().await;
        let live: Vec<u64> = drive_rows(&e, fx.car).iter().filter(|d| d.source == Source::Live).map(|d| d.id).collect();
        assert_eq!(live, vec![fx.plain], "the drive from the logs is not back");
        let r = e.repair_report(fx.car).unwrap().unwrap();
        assert!(r.finished_ms.is_some() && r.lost.is_empty() && r.unmatched == 0, "{r:#?}");
        assert!(!r.notes.iter().any(|n| n.contains("did not end")), "{:?}", r.notes);
        let p = purposes(e.db(), fx.car, false);
        assert_eq!(p.get(&fx.plain).map(String::as_str), Some("on the carried id"), "{p:?}");
    });
}

/// The server starting: the engine's work runs (a rebuild a restart cut off carries on and may meet a damaged drives
/// table) before the web side that reads the imports' kept uploads is there. A repair asked for then waits for it and
/// keeps the imported drives; one the engine's stop ends first writes nothing and says the server stopped.
#[test]
fn a_repair_asked_for_before_the_web_side_is_there_keeps_the_imported_drives() {
    let rt = rt();
    rt.block_on(async {
        let starting = |fx: &Fx| {
            let db = db::Db::open(&fx.dir.path().join("data"), fx.vault.clone(), db::Options::default()).unwrap();
            let e = Engine::new(db, fx.store.clone(), Options { workers: 2, ..Options::default() });
            e.expect_import_replay();
            e.start().unwrap();
            e
        };
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let e = starting(&fx);
        let (e2, car) = (e.clone(), fx.car);
        let repair = std::thread::spawn(move || e2.repair_drives_table_without_rebuild(car));
        std::thread::sleep(std::time::Duration::from_millis(300));
        // the web side is there
        e.set_import_replay(Arc::new(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        let r = repair.join().unwrap().unwrap().expect("repaired");
        assert_eq!(r.salvaged + r.reimported, IMPORTED, "{r:#?}");
        assert!(r.reimported > 0 && !r.lost.iter().any(|l| l.what == "imported drives"), "{r:#?}");
        let found = drive_rows(&e, car).iter().filter(|d| d.source == Source::Teslamate).count() as u64;
        assert_eq!(found, IMPORTED, "imported drives dropped");

        // the engine stopping before the web side is there: nothing written, said as a stop
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let cut = std::fs::read(fx.file("drives.snap")).unwrap();
        let e = starting(&fx);
        let (e2, car) = (e.clone(), fx.car);
        let repair = std::thread::spawn(move || e2.repair_drives_table_without_rebuild(car));
        std::thread::sleep(std::time::Duration::from_millis(300));
        e.stopping();
        let r = repair.join().unwrap();
        assert!(r.as_ref().is_err_and(|x| x.to_string().contains("stopping")), "{r:?}");
        assert_eq!(std::fs::read(fx.file("drives.snap")).unwrap(), cut, "the table is not as it was");
        let report = e.repair_report(car).unwrap().expect("a report");
        assert!(report.failed.as_deref().is_some_and(|f| f.contains("ask again")) && report.lost.is_empty());
    });
}

/// An engine over the fixture's data at the server's start: a web side that reads the imports' kept uploads is to
/// come, and is not there yet.
fn starting_before_the_web_side(fx: &Fx, exit: Option<engine::full::ExitHook>) -> Engine {
    let db = db::Db::open(&fx.dir.path().join("data"), fx.vault.clone(), db::Options::default()).unwrap();
    let e = Engine::new(db, fx.store.clone(), Options { workers: 2, ..Options::default() });
    e.expect_import_replay();
    if let Some(h) = exit {
        e.full_rebuild_exit_hook(Some(h));
    }
    e.start().unwrap();
    e
}

/// A full rebuild a restart cut off carries on at the server's start and meets a damaged drives table: its repair
/// waits for the web side, and the server stops before that is there. The run is left as a stop leaves it (running,
/// carried on at the next start), never ended as failed; the next start mends the table and finishes the run.
#[test]
fn a_full_rebuild_whose_drives_repair_waits_at_the_start_is_left_for_the_next_start_by_a_stop() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        let car = fx.car;
        // a full rebuild cut off before its car was copied
        let e = restart(&fx, Some(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        e.idle().await;
        let (tx, rx) = std::sync::mpsc::channel();
        e.full_rebuild_exit_hook(Some(Arc::new(move || {
            let _ = tx.send(());
        })));
        e.full_rebuild_crash_at(Some(engine::full::Phase::Copying));
        let asked = e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the full rebuild's worker ended its run");
        let cut = e.full_rebuild_status().unwrap().unwrap();
        assert!(cut.running() && cut.phase == engine::full::Phase::Copying, "{cut:#?}");
        e.stopping();
        drop(e);
        cut_in_half(&fx.file("drives.snap"));

        // the server starts again, the web side not there yet: the run's seed meets the damage and its repair waits
        let (tx, rx) = std::sync::mpsc::channel();
        let e = starting_before_the_web_side(
            &fx,
            Some(Arc::new(move || {
                let _ = tx.send(());
            })),
        );
        let mut looked = 0;
        while !e.repair_report(car).unwrap().is_some_and(|r| r.running()) {
            looked += 1;
            assert!(looked < 3000, "no repair began: {:#?}", e.full_rebuild_status().unwrap());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(e.full_rebuild_status().unwrap().unwrap().running(), "the run ended while its repair waited");
        // the server stops before the web side is there
        e.stopping();
        rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the full rebuild's worker ended its run");
        // (the hook is called before the worker notes how its run ended)
        std::thread::sleep(std::time::Duration::from_millis(500));
        let left = e.full_rebuild_status().unwrap().unwrap();
        assert!(
            left.running() && left.id == asked.id,
            "the run was ended rather than left for the next start: {left:#?}"
        );
        let report = e.repair_report(car).unwrap().expect("a report");
        assert!(report.failed.as_deref().is_some_and(|f| f.contains("ask again")), "{report:#?}");
        drop(e);

        // the next start, the web side there: the same run carries on and ends done, the imported drives kept
        let e = restart(&fx, Some(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        let done = full_done(&e).await;
        assert_eq!(done.status, engine::full::FullStatus::Done, "{done:#?}");
        assert_eq!(done.id, asked.id, "not the same run carried on");
        let found = drive_rows(&e, car).iter().filter(|d| d.source == Source::Teslamate).count() as u64;
        assert_eq!(found, IMPORTED, "imported drives dropped");
    });
}

/// The web side may be long in coming at the server's start: a repair waits for it however long that is (no wait
/// that gives up and leaves the car's rebuild undone until the next start, as one of a minute did), and keeps the
/// imported drives once it is there.
#[test]
fn a_repair_waits_for_a_web_side_slow_to_come_and_keeps_the_imported_drives() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let e = starting_before_the_web_side(&fx, None);
        let (e2, car) = (e.clone(), fx.car);
        let repair = std::thread::spawn(move || e2.repair_drives_table_without_rebuild(car));
        // longer than the minute a repair gave up after
        std::thread::sleep(std::time::Duration::from_secs(65));
        assert!(!repair.is_finished(), "the repair gave up waiting for the web side: {:?}", e.repair_report(car));
        e.set_import_replay(Arc::new(Kept { drives: fx.imported.clone(), gone: Vec::new() }));
        let r = repair.join().unwrap().unwrap().expect("repaired");
        assert_eq!(r.salvaged + r.reimported, IMPORTED, "{r:#?}");
        assert!(r.reimported > 0 && !r.lost.iter().any(|l| l.what == "imported drives"), "{r:#?}");
        let found = drive_rows(&e, car).iter().filter(|d| d.source == Source::Teslamate).count() as u64;
        assert_eq!(found, IMPORTED, "imported drives dropped");
    });
}

/// A damaged drives table and imports whose jobs can't be read (one job's file damaged), the server running: a repair
/// asked for, and a rebuild that meets the damage, each fail and say which imports can't be read (in the report, the
/// job's status and the engine's last error), never that the server stopped, and the table stays as it was.
#[test]
fn a_repair_whose_imports_cant_be_read_fails_and_says_why_rather_than_stopped() {
    let rt = rt();
    rt.block_on(async {
        let fx = fixture(0).await;
        cut_in_half(&fx.file("drives.snap"));
        let cut = std::fs::read(fx.file("drives.snap")).unwrap();
        let why = "the job of the import made-up-import-7 can't be read";
        let e = restart(&fx, None);
        e.set_import_replay(Arc::new(CantRead(why.into())));
        e.idle().await;
        let car = fx.car;
        let r = tokio::task::block_in_place(|| e.repair_drives_table(car));
        let err = r.expect_err("the repair wrote the table").to_string();
        assert!(err.contains("made-up-import-7") && !err.contains("stopping"), "{err}");
        assert_eq!(std::fs::read(fx.file("drives.snap")).unwrap(), cut, "the table is not as it was");
        let report = e.repair_report(car).unwrap().expect("a report");
        let failed = report.failed.clone().unwrap_or_default();
        assert!(failed.contains("made-up-import-7") && !failed.contains("stopped"), "{report:#?}");
        assert!(report.finished_ms.is_some() && report.lost.is_empty(), "{report:#?}");

        // a rebuild of the car meets the damage: it fails, and says why
        let before = e.stats().failures;
        let job = e.rebuild(Scope::car(car)).unwrap();
        e.idle().await;
        let done = e.job(job.id).unwrap();
        assert_eq!(done.status, engine::JobStatus::Failed, "{done:?}");
        assert!(done.error.as_deref().is_some_and(|x| x.contains("made-up-import-7")), "{done:?}");
        let stats = e.stats();
        assert!(stats.failures > before, "not counted as a failure: {:?}", stats.last_error);
        assert!(stats.last_error.as_deref().is_some_and(|x| x.contains("made-up-import-7")), "{:?}", stats.last_error);
        assert_eq!(std::fs::read(fx.file("drives.snap")).unwrap(), cut, "the table is not as it was");
    });
}

/// The live fast path: a log uploaded while long work holds the car's lock reaches the car's Now and the live stream
/// within a second or two, not when the work lets go; the history's later pass over it moves nothing back.
#[test]
fn a_new_log_reaches_the_now_at_once_while_long_work_holds_the_car() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send(&k, 0).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let before = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap()
        .at_ms
        .unwrap();
        let mut events = k.engine.subscribe();
        // long work of the car: its lock held for 8 s
        let e = k.engine.clone();
        let hold = std::thread::spawn(move || e.hold_car_lock_for_tests(car, std::time::Duration::from_secs(8)));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let began = std::time::Instant::now();
        send(&k, 1).await;
        let at = loop {
            let left = std::time::Duration::from_secs(5).saturating_sub(began.elapsed());
            match tokio::time::timeout(left, events.recv()).await {
                Ok(Ok(engine::Event::Now { car: c, now, .. })) if c == car && now.at_ms > Some(before) => {
                    break now.at_ms.unwrap();
                }
                Ok(_) => {}
                Err(_) => panic!("no newer Now on the live stream within 5 s"),
            }
        };
        let took = began.elapsed();
        eprintln!("upload to the live Now on the stream: {took:?}");
        assert!(took < std::time::Duration::from_secs(2), "the live Now took {took:?}");
        assert!(!hold.is_finished(), "the car's lock is still held");
        assert!(at >= T0_MS + 60_000, "the new log's time: {at}");
        // the Now read (as /now and the Stream Deck read it) shows it too, with when it arrived
        let n = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(n.at_ms, Some(at));
        assert!(n.received_ms.is_some_and(|r| r + 5_000 > engine_now()), "{:?}", n.received_ms);
        // (the fast path notes how long the log took just after it sends the Now: on a slow machine the test can
        // read the stats between the two, so it waits a moment for them)
        let waited = std::time::Instant::now();
        let s = loop {
            let s = k.engine.live_stats();
            if s.last_log_ms.is_some() || waited.elapsed() > std::time::Duration::from_secs(5) {
                break s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert!(s.logs_read >= 1 && s.last_log_ms.is_some_and(|ms| ms < 2_000), "{s:?}");
        tokio::task::block_in_place(|| hold.join().unwrap());
        k.engine.idle().await;
        // the history's pass: the same Now, and the log decoded once
        let after = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(after.at_ms, Some(at));
        assert_eq!(k.engine.stats().logs_decoded, 2);
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    });
}

/// The live fast path times each step of a log on its way to the live stream: one log read by it is counted once in
/// every step, the steps follow each other (together they make its whole time), and its time to the stream is
/// counted at the emit. Each piece of its work counts its thread's CPU time, never more than its wall time.
#[test]
fn a_live_log_is_timed_at_each_step_to_the_emit() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send(&k, 0).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let before = k.engine.live_stats();
        let mut events = k.engine.subscribe();
        // (the car's lane kept out while the fast path reads the log: it decodes it itself)
        let e = k.engine.clone();
        let hold = std::thread::spawn(move || e.hold_car_lock_for_tests(car, std::time::Duration::from_secs(4)));
        // (the hold under way before the log is sent: looked at, not a time waited)
        let held_by = std::time::Instant::now();
        while !k.engine.car_lock_held_for_tests(car) {
            assert!(held_by.elapsed() < std::time::Duration::from_secs(10), "the test's hold never took the car");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        send(&k, 1).await;
        let began = std::time::Instant::now();
        loop {
            let left = std::time::Duration::from_secs(10).saturating_sub(began.elapsed());
            match tokio::time::timeout(left, events.recv()).await {
                Ok(Ok(engine::Event::Now { car: c, now, .. })) if c == car && now.at_ms >= Some(T0_MS + 60_000) => {
                    break;
                }
                Ok(_) => {}
                Err(_) => panic!("no Now with the new log on the live stream within 10 s"),
            }
        }
        // (noted just after the emit, and the send's turn timed as it ends: a moment later on a slow machine)
        let waited = std::time::Instant::now();
        let s = loop {
            let s = k.engine.live_stats();
            let noted =
                s.log_stages.total.n > before.log_stages.total.n && s.turn_wall_us.send.n > before.turn_wall_us.send.n;
            if noted || waited.elapsed() > std::time::Duration::from_secs(5) {
                break s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        let st = &s.log_stages;
        let b = &before.log_stages;
        let steps = [
            (&st.told, &b.told),
            (&st.drained, &b.drained),
            (&st.merge_started, &b.merge_started),
            (&st.decode_started, &b.decode_started),
            (&st.decoded, &b.decoded),
            (&st.merged, &b.merged),
            (&st.send_started, &b.send_started),
            (&st.view, &b.view),
            (&st.emitted, &b.emitted),
            (&st.total, &b.total),
        ];
        for (i, (now, was)) in steps.iter().enumerate() {
            assert_eq!(now.n - was.n, 1, "step {i}: {st:?}");
            assert_eq!(now.hist.iter().sum::<u64>(), now.n, "step {i}: {st:?}");
        }
        // (in order: the steps together are the whole, short of a µs's rounding each)
        let parts: u64 = steps[..9].iter().map(|(now, was)| now.total_us - was.total_us).sum();
        let total = st.total.total_us - b.total.total_us;
        assert!(parts <= total && total - parts <= 10, "steps {parts} µs, whole {total} µs: {st:?}");
        assert_eq!(s.last_log_ms, Some(total / 1_000), "{s:?}");
        assert!(s.max_log_ms >= total / 1_000, "{s:?}");
        // (thread CPU per piece: a merge and a send counted, CPU within the wall time)
        for (cpu, wall) in [(s.turn_cpu_us.merge, s.turn_wall_us.merge), (s.turn_cpu_us.send, s.turn_wall_us.send)] {
            assert!(wall.n >= 1 && cpu.n == wall.n, "{s:?}");
            assert!(cpu.total_us <= wall.total_us + 1_000 * wall.n, "{s:?}");
        }
        tokio::task::block_in_place(|| hold.join().unwrap());
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    });
}

/// An API input's newest values reach the Now while long work holds the car's lock.
#[test]
fn an_api_reading_reaches_the_now_at_once_while_long_work_holds_the_car() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        send(&k, 0).await;
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let hold = std::thread::spawn(move || e.hold_car_lock_for_tests(car, std::time::Duration::from_secs(6)));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let t = T0_MS + 10 * 60_000;
        let s = model::Sample { t_ms: t, outside_temp_c: Some(-3.5), ..model::Sample::default() };
        let began = std::time::Instant::now();
        k.engine.feed_points(model::Input::TeslaApi, car, vec![s], Vec::new());
        let n = loop {
            let n = tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap();
            if n.at_ms == Some(t) {
                break n;
            }
            assert!(began.elapsed() < std::time::Duration::from_secs(2), "the API's value took too long");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert!(!hold.is_finished());
        assert_eq!(n.outside_c.map(|v| v.value), Some(-3.5));
        tokio::task::block_in_place(|| hold.join().unwrap());
        k.engine.idle().await;
    });
}

fn engine_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// A drive that starts while long work holds the car's lock shows on the car's Now as it goes (from when it began),
/// before the history has a row of it; the history's row takes its place once the car's work gets to its log.
#[test]
fn a_drive_under_way_shows_on_the_now_before_the_history_has_it() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        for (i, what) in [Minute::Parked, Minute::Parked].into_iter().enumerate() {
            let (name, log, side) = minute_of(KEY, i as u64, what, LON, (i == 0).then_some(VIN));
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = the_car(&k);
        let e = k.engine.clone();
        let hold = std::thread::spawn(move || e.hold_car_lock_for_tests(car, std::time::Duration::from_secs(6)));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let (name, log, side) = minute_of(KEY, 5, Minute::Driving, LON, None);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        let start = T0_MS + 5 * 60_000;
        let began = std::time::Instant::now();
        let n = loop {
            let n = tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap();
            if n.drive.is_some() {
                break n;
            }
            assert!(began.elapsed() < std::time::Duration::from_secs(3), "no drive on the Now: {:?}", n.state);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert!(!hold.is_finished(), "the car's lock is still held");
        assert!(drives(&k, car).is_empty(), "the history has no drive yet");
        let d = n.drive.unwrap();
        assert!((start..start + 2_000).contains(&d.start_ms), "{d:?}");
        assert_eq!(n.since_ms, Some(d.start_ms));
        assert!(d.distance_km.is_some_and(|km| km > 0.0), "{d:?}");
        tokio::task::block_in_place(|| hold.join().unwrap());
        k.engine.idle().await;
        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "{ds:#?}");
        let n = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        // the history's row in its place
        assert_eq!(n.drive.as_ref().map(|x| x.drive_id.as_str()), Some(ds[0].id.as_str()), "{:?}", n.drive);
    });
}

/// The history's write of the car's state into its Now (a window's last span) is made under the car's Now lock, as
/// every other change of the Now: the live fast path, which takes that lock alone, cannot merge new values in between
/// its read and its write and have them written over.
#[test]
fn the_window_s_state_is_written_into_the_now_under_the_now_lock() {
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        let writes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let unlocked = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (w, u) = (writes.clone(), unlocked.clone());
        k.engine.now_write_hook_set(Some(Arc::new(move |e: &Engine, car: u32| {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if !e.now_lock_held_for_tests(car) {
                u.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        })));
        // a drive, then parked, then a charge: the windows' last spans are not the Now's `online`
        for i in 0..DAY.len() as u64 {
            send(&k, i).await;
        }
        k.engine.idle().await;
        assert!(writes.load(std::sync::atomic::Ordering::SeqCst) > 0, "no window wrote the car's state");
        assert_eq!(unlocked.load(std::sync::atomic::Ordering::SeqCst), 0, "written without the Now lock");
    });
}

/// What a car's history reads as through `e`, for comparing it with a full rebuild's: drives, charges, states, and
/// each log's outcome and samples.
type Picture = ((Rows, Rows), Vec<(&'static str, u64)>, Vec<(String, &'static str, Option<u32>)>);

fn picture(e: &Engine, car: u32) -> Picture {
    let states = query::timeline::states(e, car, &Period::all(), &Paging::first(500))
        .unwrap()
        .body
        .items
        .into_iter()
        .map(|s| (s.state, s.start_ms))
        .collect();
    let logs = logs_of(e, car).into_iter().map(|l| (l.name, l.decoded, l.samples)).collect();
    (rows_of(e, car), states, logs)
}

/// A stop while the car's lane works through a backlog of logs waits for the lane as for the engine's other threads
/// that write the data folder: the lane ends before its next log, giving the rest back, and nothing is written once
/// the stop said those threads ended (a restart, an import switch or a move may go on then). The next engine on the
/// same folder works the backlog off, and the history it makes is the one a full rebuild makes of the same logs.
#[test]
fn a_stop_during_a_lanes_backlog_waits_for_the_lane_and_the_next_start_finishes_it_as_a_full_rebuild_would() {
    const BACKLOG: u64 = 30;
    let what = |i: u64| match i {
        0 | 12 => Minute::Drive,
        5 | 6 => Minute::Charging,
        _ => Minute::Parked,
    };
    let rt = rt();
    rt.block_on(async {
        let k = kit();
        let (name, log, side) = minute(0, what(0));
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        let car = the_car(&k);
        // a logger's backlog, stored and judged, then told to the engine all at once (as an upload of its history
        // is), each log taking the lane a while
        let silent = Judge::new(k.store.clone());
        let mut told = Vec::new();
        for i in 1..=BACKLOG {
            let (name, log, side) = minute(i, what(i));
            upload_with(&k.store, &silent, &name, &log, &side).await;
            let record = silent.record(KEY, &name).await.expect("the log's record");
            told.push(ingest::Judged { key: KEY.into(), name, record });
        }
        k.engine.lane_log_pause_for_tests(150);
        let tell = k.engine.listener();
        for j in &told {
            tell(j);
        }
        let decoded = |e: &Engine| logs_of(e, car).iter().filter(|l| l.decoded != "not_yet").count();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while decoded(&k.engine) < 5 {
            assert!(std::time::Instant::now() < until, "the lane never got going");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(k.engine.writers_running() >= 1, "the lane under way is not counted as writing the data folder");
        let e = k.engine.clone();
        let t = std::time::Instant::now();
        let ended =
            tokio::task::spawn_blocking(move || e.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
        assert!(ended, "the stop gave up on the lane");
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "the lane did not end at its next log: {:?}",
            t.elapsed()
        );
        assert_eq!(k.engine.writers_running(), 0);
        assert!(!k.engine.lane_busy_for_tests(car), "the lane still has logs after the stop");
        let stopped = picture(&k.engine, car);
        let done = stopped.2.iter().filter(|l| l.1 != "not_yet").count();
        assert!(done < BACKLOG as usize, "the backlog was done before the stop: the test proves nothing");
        // (the backlog left would take the lane over a second more)
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(picture(&k.engine, car), stopped, "written after the stop said the engine's writers ended");

        // the next engine on the same folder works the backlog off
        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
        assert_eq!(decoded(&again), BACKLOG as usize + 1, "{:#?}", logs_of(&again, car));
        let worked_off = picture(&again, car);
        assert!(!worked_off.0.0.is_empty() && !worked_off.0.1.is_empty(), "{:?}", worked_off.0);
        // and it is what a full rebuild makes of the same logs
        again.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        let r = full_done(&again).await;
        assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
        assert_eq!(picture(&again, car), worked_off);
    });
}

/// The car's logs of `logs` minutes (and the first), uploaded and worked on: the car.
async fn car_of_minutes(k: &Kit, logs: u64) -> u32 {
    let what = |i: u64| match i {
        0 | 12 => Minute::Drive,
        5 | 6 => Minute::Charging,
        _ => Minute::Parked,
    };
    for i in 0..=logs {
        let (name, log, side) = minute(i, what(i));
        upload(k, &name, &log).await;
        upload(k, &format!("{name}.json"), &side).await;
    }
    k.engine.idle().await;
    the_car(k)
}

/// Stops `e`'s threads that write the data folder (at most 20 s): how long the stop took.
async fn stop_writers(e: &Engine) -> std::time::Duration {
    let e = e.clone();
    let t = std::time::Instant::now();
    let ended = tokio::task::spawn_blocking(move || e.stop_writers(std::time::Duration::from_secs(20))).await.unwrap();
    assert!(ended, "the stop gave up on the engine's writers");
    t.elapsed()
}

/// The next engine on the same folder as `k`, started and idle: its history of the car has no rebuild left, no
/// failure, and is what a full rebuild makes of the same logs.
async fn next_start_finishes(k: &Kit, car: u32) {
    let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
    again.start().unwrap();
    again.idle().await;
    assert_eq!(again.stats().failures, 0, "{:?}", again.stats().last_error);
    assert!(!again.rebuild_pending(car), "the next start left the rebuild undone");
    let finished = picture(&again, car);
    assert!(finished.2.iter().all(|l| l.1 != "not_yet"), "{:#?}", finished.2);
    again.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    let r = full_done(&again).await;
    assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
    assert_eq!(picture(&again, car), finished, "the rebuild finished at the next start is not a full rebuild's");
}

/// A stop while a rebuild job makes a car's history again waits for the job as for the engine's other threads that
/// write the data folder: the job ends before its next log, its mark left as it stands, and nothing is written once
/// the stop said those threads ended (a restart, an import switch or a move may go on then). The next engine on the
/// same folder finishes the rebuild, and the history is the one a full rebuild makes of the same logs.
#[test]
fn a_stop_during_a_cars_rebuild_job_waits_for_the_job_and_the_next_start_finishes_it_as_a_full_rebuild_would() {
    const LOGS: u64 = 20;
    rt().block_on(async {
        let k = kit();
        let car = car_of_minutes(&k, LOGS).await;
        let before = picture(&k.engine, car);
        k.engine.rebuild_log_pause_for_tests(150);
        let job = k.engine.rebuild(Scope::car(car)).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while k.engine.job(job.id).unwrap().done < 3 {
            assert!(std::time::Instant::now() < until, "the job never got going");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(k.engine.writers_running() >= 1, "the rebuild job under way is not counted as writing the data folder");
        let took = stop_writers(&k.engine).await;
        assert!(took < std::time::Duration::from_secs(5), "the job did not end at its next log: {took:?}");
        assert_eq!(k.engine.writers_running(), 0);
        let j = k.engine.job(job.id).unwrap();
        assert_eq!(j.status, engine::jobs::JobStatus::Cancelled, "{j:?}");
        assert!(j.done < LOGS + 1, "the job was done before the stop: the test proves nothing ({j:?})");
        assert!(k.engine.rebuild_pending(car), "the job's mark is not left for the next start");
        let stopped = picture(&k.engine, car);
        assert_ne!(stopped, before, "the job had made nothing again before the stop: the test proves nothing");
        // (the logs left would take the job over a second more)
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(picture(&k.engine, car), stopped, "written after the stop said the engine's writers ended");
        assert_eq!(k.engine.job(job.id).unwrap().done, j.done);
        next_start_finishes(&k, car).await;
    });
}

/// A stop while a rebuild job waits out its settle time (a settings change asks for one, and saves in a row are one
/// rebuild) waits for the job too: it never starts, leaves its mark for the next start, and nothing more is written
/// once the stop said the engine's writers ended. The next engine on the same folder does the rebuild, as a full
/// rebuild would.
#[test]
fn a_stop_while_a_rebuild_job_waits_to_start_leaves_it_marked_and_the_next_start_does_it_as_a_full_rebuild_would() {
    const LOGS: u64 = 8;
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, rebuild_settle_ms: 600_000, ..Options::default() });
        let car = car_of_minutes(&k, LOGS).await;
        let before = picture(&k.engine, car);
        let cause = engine::versions::Cause::owner(None);
        let job = k.engine.rebuild_because(Scope::car(car), engine::jobs::What::WHOLE, cause, true).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(k.engine.job(job.id).unwrap().waiting, "the job did not wait out its settle time");
        assert!(k.engine.writers_running() >= 1, "the job waiting to start is not counted as writing the data folder");
        let took = stop_writers(&k.engine).await;
        assert!(took < std::time::Duration::from_secs(5), "the waiting job did not end at once: {took:?}");
        assert_eq!(k.engine.writers_running(), 0);
        let j = k.engine.job(job.id).unwrap();
        assert_eq!(j.status, engine::jobs::JobStatus::Cancelled, "{j:?}");
        assert!(k.engine.rebuild_pending(car), "the job that never started is not left marked for the next start");
        let stopped = picture(&k.engine, car);
        assert_eq!(stopped, before, "the job that never started changed the car's history");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(picture(&k.engine, car), stopped, "written after the stop said the engine's writers ended");
        assert!(
            k.engine
                .rebuild_because(
                    Scope::car(car),
                    engine::jobs::What::WHOLE,
                    engine::versions::Cause::owner(None),
                    false
                )
                .is_err(),
            "a rebuild was started once the engine was stopping"
        );
        next_start_finishes(&k, car).await;
    });
}

/// A preferred key set by a request under way as the engine starts stopping (it took its writer before: the stop waits
/// for it): the car row is stored and no rebuild job starts, but the whole rebuild it asks for is left marked, so the
/// next engine on the same folder does it, as a full rebuild would. Never lost for good.
#[test]
fn a_preferred_key_set_while_the_engine_stops_leaves_its_rebuild_marked_for_the_next_start() {
    rt().block_on(async {
        let k = kit();
        let car = car_of_minutes(&k, 4).await;
        assert!(!k.engine.rebuild_pending(car));
        let request = k.engine.hold_writer().expect("a writer before the stop");
        k.engine.stopping();
        let r = k.engine.set_preferred(KEY, true);
        assert!(r.is_err(), "a rebuild job was started once the engine was stopping: {r:?}");
        assert_eq!(k.db.car(car).unwrap().unwrap().preferred_key.as_deref(), Some(KEY), "the key was not stored");
        assert!(k.engine.rebuild_pending(car), "the rebuild the preferred key asks for is lost");
        assert_eq!(k.engine.writers_running(), 1, "the mark left a writer running");
        drop(request);
        stop_writers(&k.engine).await;
        next_start_finishes(&k, car).await;
    });
}

/// A rebuild cut off half way, its time cleared and part of it made again, and another asked for as the engine stops:
/// an admin's plain ask leaves its mark as it stands, so the next start goes on where it was; one for a change (a
/// preferred key) has the next start make the whole of it again.
#[test]
fn a_rebuild_asked_for_as_the_engine_stops_starts_one_cut_off_over_only_for_a_change() {
    rt().block_on(async {
        let k = kit();
        let car = car_of_minutes(&k, 4).await;
        let key = format!("car/{car}/rebuild");
        let mark = serde_json::json!({ "from_ms": 0, "to_ms": u64::MAX, "started_ms": 1, "cleared": true });
        k.db.kv().put("engine", &key, &serde_json::to_vec(&mark).unwrap()).unwrap();
        let kept = || -> serde_json::Value {
            serde_json::from_slice(&k.db.kv().get("engine", &key).unwrap().expect("a mark")).unwrap()
        };
        let request = k.engine.hold_writer().expect("a writer before the stop");
        k.engine.stopping();
        assert!(k.engine.rebuild(Scope::car(car)).is_err());
        assert_eq!(kept(), mark, "an admin's ask has the next start clear what was made again");
        let whole = engine::jobs::What::WHOLE;
        let cause = engine::versions::Cause::preferred_key();
        assert!(k.engine.rebuild_because(Scope::car(car), whole, cause, false).is_err());
        assert_eq!(kept()["cleared"], false, "the change is not in what was made before it");
        drop(request);
        stop_writers(&k.engine).await;
        next_start_finishes(&k, car).await;
    });
}

/// Once the stop's wait for the writers ended, a whole rebuild asked for by work that holds no writer (a detached task
/// that was not waited for) writes nothing to the data folder: no mark is put, and none is left running.
#[test]
fn a_whole_rebuild_asked_for_with_no_writer_after_the_stop_ended_puts_no_mark() {
    rt().block_on(async {
        let k = kit();
        let car = car_of_minutes(&k, 4).await;
        assert!(!k.engine.rebuild_pending(car));
        stop_writers(&k.engine).await;
        let r = k.engine.rebuild_because(
            engine::Scope::car(car),
            engine::jobs::What::WHOLE,
            engine::versions::Cause::preferred_key(),
            false,
        );
        assert!(r.is_err(), "a rebuild job was started once the engine had stopped: {r:?}");
        assert!(!k.engine.rebuild_pending(car), "a mark was written after the stop ended");
        assert_eq!(k.engine.writers_running(), 0, "a writer was left running");
    });
}

/// A server killed (no orderly stop, so nothing marked by it) while the whole rebuild a preferred key asked for still
/// waits out its settle time: the next start does it, once. Cancelled, it is not asked for again.
#[test]
fn a_whole_rebuild_asked_for_outlives_a_kill_before_it_begins() {
    rt().block_on(async {
        let k = kit_with(Options { workers: 2, rebuild_settle_ms: 120_000, ..Options::default() });
        let car = car_of_minutes(&k, 4).await;
        k.engine.set_preferred(KEY, true).unwrap();
        let job = k.engine.jobs().into_iter().next().expect("a rebuild job");
        assert!(job.waiting, "{job:?}");
        let runs = |e: &Engine| e.rebuild_history().unwrap().into_iter().filter(|r| r.state == "done").count();
        let next = || async {
            let e = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
            e.start().unwrap();
            e.idle().await;
            (runs(&e), e.rebuild_pending(car), e.stats().failures)
        };
        let (first, second) = (next().await, next().await);
        // (the first engine, not killed here, would wait for its job at the end)
        assert!(k.engine.cancel(job.id));
        k.engine.idle().await;
        assert_eq!(first, (1, false, 0), "the rebuild asked for before the kill");
        assert_eq!(second, (1, false, 0), "done once");

        let cause = engine::versions::Cause::owner(None);
        let job = k.engine.rebuild_because(Scope::car(car), engine::jobs::What::WHOLE, cause, true).unwrap();
        assert!(k.engine.rebuild_pending(car));
        assert!(k.engine.cancel(job.id));
        k.engine.idle().await;
        assert!(!k.engine.rebuild_pending(car), "still asked for though it was cancelled");
        assert_eq!(next().await, (1, false, 0));
    });
}

/// A whole rebuild asked for before a kill is left to a full rebuild that comes first: the one the new version calls
/// for, not planned yet as the start looks at the car, then one held in its grace. Its switch settles it, the history
/// in use never made again in place; a run cancelled leaves it to a job then; one asked for again after the copy was
/// made stays owed past the switch.
#[test]
fn a_whole_rebuild_asked_for_before_a_kill_is_left_to_the_full_rebuild_that_comes_first() {
    use engine::full::{FullStatus, Phase, When};
    rt().block_on(async {
        for what in ["switched", "cancelled", "asked for again"] {
            let slow = || Options { workers: 2, rebuild_settle_ms: 600_000, ..Options::default() };
            let k = kit_with(slow());
            let car = car_of_minutes(&k, 4).await;
            k.engine.set_preferred(KEY, true).unwrap();
            let killed = k.engine.jobs().into_iter().next().expect("a rebuild job");
            k.engine.set_car_version(car, "decode-2.rules-3.dbc-00000000").unwrap();

            let e = Engine::new(k.db.clone(), k.store.clone(), slow());
            e.start().unwrap();
            e.idle().await;
            assert!(e.jobs().is_empty(), "{what}: before the plan: {:#?}", e.jobs());
            e.full_rebuild_auto_plan(600_000).unwrap().expect("planned");
            e.reconcile(Some(car));
            e.idle().await;
            assert!(e.jobs().is_empty(), "{what}: in its grace: {:#?}", e.jobs());
            assert!(e.rebuild_pending(car), "{what}: the note is gone with nothing done");

            if what == "cancelled" {
                assert!(e.cancel_full_rebuild().unwrap());
                e.idle().await;
                let jobs = e.jobs();
                assert!(jobs.len() == 1 && jobs[0].kind == "car", "{jobs:#?}");
                assert!(!e.rebuild_pending(car), "not done once the run was cancelled");
            } else {
                let again = what == "asked for again";
                if again {
                    e.full_rebuild_hold_at(Some(Phase::Decoding));
                }
                e.full_rebuild_when(When::Now).unwrap();
                let mut asked = None;
                if again {
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
                    while e.full_rebuild_status().unwrap().unwrap().phase != Phase::Decoding {
                        assert!(std::time::Instant::now() < until, "never at its decoding");
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                    let cause = engine::versions::Cause::preferred_key();
                    let job = e.rebuild_because(Scope::car(car), engine::jobs::What::WHOLE, cause, true).unwrap();
                    asked = Some(job.id);
                    e.full_rebuild_hold_at(None);
                }
                let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while e.full_rebuild_status().unwrap().unwrap().running() {
                    assert!(std::time::Instant::now() < until, "the full rebuild did not end");
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                assert_eq!(e.full_rebuild_status().unwrap().unwrap().status, FullStatus::Done);
                if let Some(id) = asked {
                    let note = k.db.kv().get("engine", &format!("car/{car}/rebuild_asked")).unwrap();
                    assert!(note.is_some(), "what was asked for after the copy went with the switch");
                    assert!(e.cancel(id));
                }
                e.idle().await;
                assert_eq!(e.jobs().len(), usize::from(again), "made again in place: {:#?}", e.jobs());
                assert!(!e.rebuild_pending(car), "{what}");
            }
            assert_eq!(e.stats().failures, 0, "{what}: {:?}", e.stats().last_error);
            // (the first engine, not killed here, would wait for its job at the end)
            k.engine.cancel(killed.id);
            k.engine.idle().await;
        }
    });
}

/// A preferred key an older server stored, which noted nothing of the rebuild it asks for: the next start makes the
/// car's history again, once, where its stored seconds are another key's, and leaves one that follows the key alone,
/// though no such rebuild is among those kept.
#[test]
fn a_preferred_key_an_older_server_stored_is_followed_once_where_the_history_does_not() {
    rt().block_on(async {
        for lost in [true, false] {
            let k = kit();
            send(&k, 0).await;
            k.engine.idle().await;
            let car = the_car(&k);
            let prefer = |key: &str| {
                let mut c = k.db.car(car).unwrap().unwrap();
                c.vehicle_keys = vec![KEY.into(), KEY2.into()];
                c.preferred_key = Some(key.into());
                k.db.update_car(c).unwrap();
            };
            prefer(if lost { KEY } else { KEY2 });
            // the second recorder sees the car a degree further east (made up, to tell the two apart)
            let east = LON + 1.0;
            send_of(&k, KEY2, 0, east).await;
            for i in 1..3 {
                send(&k, i).await;
                send_of(&k, KEY2, i, east).await;
            }
            k.engine.idle().await;
            let lons = || -> Vec<f64> {
                let p = k.db.read_points::<model::Sample>(car, model::Stream::Smo, T0_MS, T0_MS + 180_000).unwrap();
                p.iter().filter_map(|s| s.lon).collect()
            };
            let of_key2 = |v: &[f64]| v.len() > 30 && v.iter().all(|l| (l - east).abs() < 0.1);
            assert_eq!(of_key2(&lons()), !lost, "{:?}", lons());
            // (as the older server left it)
            prefer(KEY2);
            k.db.kv().delete("engine", &format!("car/{car}/preferred_asked")).unwrap();
            for _ in 0..2 {
                let e = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
                e.start().unwrap();
                e.idle().await;
                assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
                let runs = e.rebuild_history().unwrap().into_iter().filter(|r| r.state == "done").count();
                assert_eq!(runs, usize::from(lost), "lost: {lost}");
                assert!(!e.rebuild_pending(car));
                assert!(of_key2(&lons()), "{:?}", lons());
            }
        }
    });
}

/// A car removed at a start does not come back at the next one, and none of its data goes to the only car left: its
/// logs are gone, its key waits no more, and a key no car had goes on waiting for an admin.
#[test]
fn a_removed_car_does_not_come_back_and_the_only_car_left_gets_none_of_it() {
    let rt = rt();
    let (dir, v) = rt.block_on(async {
        let k = kit();
        send(&k, 0).await;
        k.engine.idle().await;
        let c = k.db.car(the_car(&k)).unwrap().unwrap();
        let other = model::Car { id: 0, name: "Other".into(), vehicle_keys: Vec::new(), vin: None, created_ms: 1, ..c };
        k.db.create_car(other).unwrap();
        for i in 0..2 {
            send_of(&k, KEY3, i, LON).await;
        }
        k.engine.idle().await;
        assert_eq!(k.db.car_for_key(KEY3).unwrap(), None);
        assert!(k.engine.stop_writers(std::time::Duration::from_secs(30)));
        let Kit { _dir, vault, .. } = k;
        (_dir, vault)
    });
    let data = dir.path().join("data");
    let note = engine::removal::Note { car: 1, name: "Model Y".into(), ..Default::default() };
    engine::removal::write(&data, &v, &note).unwrap();
    let others = engine::removal::Others {
        exports: &|_| Ok(()),
        settings: &|_, _| Ok(()),
        files: &|_, _, _| Ok(()),
        after: &|_| Ok(()),
    };
    let ended = engine::removal::run(&data, &v, rt.handle(), &others).unwrap();
    assert_eq!((ended.len(), ended[0].error.clone()), (1, None));
    rt.block_on(async {
        for _ in 0..2 {
            let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
            let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
            let e = Engine::new(db.clone(), store, Options { workers: 2, ..Options::default() });
            e.start().unwrap();
            e.idle().await;
            let cars = db.fleet(&db::FleetQuery { search: None, limit: 10, after: None }).unwrap().cars;
            let cars: Vec<_> = cars.into_iter().map(|c| (c.car.id, c.car.name, c.car.vehicle_keys)).collect();
            assert_eq!(cars, [(2, "Other".to_string(), Vec::<String>::new())]);
            let drives = query::drives::drives(&e, 2, &Default::default(), &Paging::default()).unwrap().body.items;
            assert!(drives.is_empty());
            assert!(query::timeline::states(&e, 2, &Period::all(), &Paging::first(5)).unwrap().body.items.is_empty());
            let waiting = e.waiting_keys().unwrap();
            assert_eq!(waiting.keys().collect::<Vec<_>>(), [KEY3], "its own key is gone, the other waits");
            assert!(waiting[KEY3].held);
            assert!(e.stop_writers(std::time::Duration::from_secs(30)));
        }
    });
    assert!(!data.join("can").join(KEY).exists());
}
