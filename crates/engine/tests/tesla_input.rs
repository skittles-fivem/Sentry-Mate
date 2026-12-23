#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Tesla API as a second live input, end to end through the engine: a car with the API alone, a car with SMO
//! alone, both at once (one drive, both sources), SMO going offline in the middle of a drive (the API fills it), and
//! imported history beside live data. Made-up VIN prefixes, values and positions (the open sea); no network.

use dbc::{Mux, Profile, Signal};
use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use ingest::{Judge, Store};
use model::{Gear, Input, Inputs, Sample, Source};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use timeline::{ApiSpan, ApiState};

const KEY: &str = "c0ffeec0ffee";
/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

/// The made-up car: parked, then driving north-east at 36 km/h from `a` to `b` (s from T0), then parked.
#[derive(Clone, Copy)]
struct Trip {
    a: u64,
    b: u64,
}

impl Trip {
    fn moving(&self, s: u64) -> bool {
        (self.a..self.b).contains(&s)
    }
    /// km driven by second `s`.
    fn km(&self, s: u64) -> f64 {
        (s.clamp(self.a, self.b) - self.a) as f64 * 0.01
    }
    fn lon(&self, s: u64) -> f64 {
        LON + self.km(s) / 110.0
    }
}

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

/// SMO's log of minute `i` of the trip.
fn smo_minute(i: u64, trip: Trip) -> (String, Vec<u8>, Vec<u8>) {
    smo_minute_shifted(i, trip, 0.0)
}

/// [`smo_minute`] with its longitude off by `shift` degrees (a decode mistake).
fn smo_minute_shifted(i: u64, trip: Trip, shift: f64) -> (String, Vec<u8>, Vec<u8>) {
    smo_minute_based(T0, i, trip, shift)
}

/// [`smo_minute`] of a trip whose seconds count from `t0` (ms) instead of T0, named by its time.
fn smo_minute_from(t0: u64, i: u64, trip: Trip) -> (String, Vec<u8>, Vec<u8>) {
    smo_minute_based(t0, i, trip, 0.0)
}

fn smo_minute_based(t0: u64, i: u64, trip: Trip, shift: f64) -> (String, Vec<u8>, Vec<u8>) {
    let start = t0 + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let s = (t - t0) / 1000;
        let moving = trip.moving(s);
        log += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", if moving { 25.0 } else { 0.5 })]);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0)]);
        if k % 10 == 0 {
            log += &frame(t + 4, &[("UI_odometer", 12_345.0 + trip.km(s))]);
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 5, &[("UI_Range", 200.0)]);
            log += &frame(
                t + 6,
                &[("GPSLatitude04F", LAT), ("GPSLongitude04F", trip.lon(s) + shift), ("GPSAccuracy04F", 5.0)],
            );
        }
    }
    let name = if t0 == T0 {
        format!("{KEY}_20260101T00{i:02}00Z_{}.log.xz", i + 1)
    } else {
        let at = chrono::DateTime::from_timestamp_millis(start as i64).unwrap();
        format!("{KEY}_{}Z_{}.log.xz", at.format("%Y%m%dT%H%M%S"), i + 1)
    };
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

/// The Tesla API's readings of the trip from `x` to `y` (s from T0), every `every` s: no gear while parked, as the
/// API sends it.
fn api_readings(x: u64, y: u64, every: u64, trip: Trip) -> Vec<Sample> {
    (x..y)
        .step_by(every as usize)
        .map(|s| {
            let moving = trip.moving(s);
            Sample {
                t_ms: T0 + s * 1000,
                lat: Some(LAT),
                lon: Some(trip.lon(s)),
                speed_kmh: moving.then_some(36.0),
                gear: moving.then_some(Gear::D),
                odometer_km: Some(12_345.0 + trip.km(s)),
                soc: Some(70.0),
                range_km: Some(200.0),
                battery_power_kw: Some(if moving { 10.0 } else { 0.2 }),
                inside_temp_c: Some(21.5),
                outside_temp_c: Some(12.0),
                ..Sample::default()
            }
        })
        .collect()
}

fn online(x: u64, y: u64) -> ApiSpan {
    ApiSpan {
        start_ms: T0 + x * 1000,
        end_ms: T0 + y * 1000,
        state: ApiState::Online,
        data: false,
        inputs: Inputs::NONE,
    }
}

struct Kit {
    _dir: tempfile::TempDir,
    store: Store,
    judge: Judge,
    engine: Engine,
    db: db::Db,
    vault: Arc<vault::Vault>,
}

fn kit() -> Kit {
    kit_settling(200)
}

/// A kit whose rebuilds wait `settle_ms` for more saves before they start.
fn kit_settling(settle_ms: u64) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let store = Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: settle_ms, ..Options::default() };
    let engine = Engine::new(db.clone(), store.clone(), opts);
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

async fn send_smo(k: &Kit, i: u64, trip: Trip) {
    send_smo_from(k, T0, i, trip).await;
}

/// [`send_smo`] of a trip whose seconds count from `t0` (ms, [`smo_minute_from`]).
async fn send_smo_from(k: &Kit, t0: u64, i: u64, trip: Trip) {
    let (name, log, side) = smo_minute_from(t0, i, trip);
    upload(k, &name, &log).await;
    upload(k, &format!("{name}.json"), &side).await;
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn drives(k: &Kit, car: u32) -> Vec<query::drives::DriveView> {
    query::drives::drives(&k.engine, car, &Default::default(), &Paging::default()).unwrap().body.items
}

fn kinds(s: &query::Sources) -> Vec<&str> {
    s.sources.iter().map(|x| x.kind).collect()
}

fn api_car(k: &Kit) -> u32 {
    let new = tesla::NewCar {
        vin_prefix: Some("XP7YGCEK0RB".into()),
        model: Some('Y'),
        year: Some(2024),
        display_name: Some("Blue".into()),
    };
    k.engine.api_new_car(&new).unwrap()
}

#[test]
fn a_car_with_the_tesla_api_alone() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let trip = Trip { a: 600, b: 1800 };
        k.engine.api_points(car, api_readings(0, 2400, 30, trip), vec![online(0, 2400)]);
        k.engine.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta {
                at_ms: T0 + 2_390_000,
                car_version: Some("2026.32.5".into()),
                trim_badging: Some("74d".into()),
                charge_limit_soc: Some(80.0),
                ..Default::default()
            },
        );
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "{ds:#?}");
        let d = &ds[0];
        assert_eq!(kinds(&d.from), vec!["tesla_api"]);
        assert_eq!(d.from.source, "tesla_api");
        assert_eq!(d.from.source_label, "Data from the Tesla API");
        assert_eq!(d.energy_basis, "estimated");
        assert!((d.distance_km.unwrap() - 12.0).abs() < 0.4, "{d:?}");
        let track = query::drives::track(&k.engine, car, d.id.parse().unwrap()).unwrap();
        assert!(track.stretches.iter().map(Vec::len).sum::<usize>() >= 30, "the API's points");

        let only = query::drives::DrivesQuery { source: Some("smo".into()), ..Default::default() };
        assert!(query::drives::drives(&k.engine, car, &only, &Paging::default()).unwrap().body.items.is_empty());
        let api = query::drives::DrivesQuery { source: Some("tesla_api".into()), ..Default::default() };
        assert_eq!(query::drives::drives(&k.engine, car, &api, &Paging::default()).unwrap().body.items.len(), 1);

        let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(100)).unwrap().body;
        assert!(states.items.iter().any(|s| s.state == "online"));

        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let soc = serde_json::to_value(now.soc_pct.unwrap()).unwrap();
        assert_eq!(soc["sources"][0]["kind"], "tesla_api");
        assert_eq!(now.charge.limit_pct.map(|v| v.value), Some(80.0));
        assert_eq!(now.inputs.iter().map(|i| i.input.kind).collect::<Vec<_>>(), vec!["tesla_api"]);
        assert_eq!(now.software.version.as_deref(), Some("2026.32.5"));
        assert_eq!(now.software.version_source, Some("tesla_api"));

        let fleet = tokio::task::block_in_place(|| {
            query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default())
        })
        .unwrap();
        assert_eq!(fleet.items[0].source_label, "Data from the Tesla API");
        assert_eq!(fleet.items[0].name, "Blue");
        let detail = query::fleet::car(&k.engine, car).unwrap();
        assert_eq!(detail.config["trim"].source, Some("tesla_api"));
        assert_eq!(detail.config["trim"].value, "74d");
        assert_eq!(detail.vehicle.trim.source, Some(model::vehicle::FactSource::TeslaApi));
        assert_eq!(detail.vehicle.drive.value.as_deref(), Some("AWD"), "74d: dual motor");

        // a new version is an update the API saw
        k.engine.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta { at_ms: T0 + 90_000_000, car_version: Some("2026.38.1".into()), ..Default::default() },
        );
        k.engine.idle().await;
        let ups = query::software::updates(&k.engine, car, &Period::all(), &Paging::default()).unwrap().body.items;
        let newest = ups.iter().find(|u| u.version.as_deref() == Some("2026.38.1")).expect("the new version");
        assert_eq!((newest.detected_by, newest.version_source), ("tesla_api", Some("tesla_api")));
        assert_eq!(newest.start_ms, T0 + 2_391_000, "after the old version was last named");
        assert_eq!(kinds(&newest.from), vec!["tesla_api"]);

        // a whole rebuild brings the same history back from the stored API data
        let before: Vec<(u64, Option<u64>)> = drives(&k, car).iter().map(|d| (d.start_ms, d.end_ms)).collect();
        k.engine.rebuild(engine::Scope::car(car)).unwrap();
        k.engine.idle().await;
        let after: Vec<(u64, Option<u64>)> = drives(&k, car).iter().map(|d| (d.start_ms, d.end_ms)).collect();
        assert_eq!(after, before);
        let ups = query::software::updates(&k.engine, car, &Period::all(), &Paging::default()).unwrap().body.items;
        assert_eq!(ups.len(), 2, "the API's updates stay");
    });
}

#[test]
fn a_car_with_smo_alone_names_smo_only() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 10, b: 50 };
        for i in 0..3 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1);
        assert_eq!(kinds(&ds[0].from), vec!["smo"]);
        assert_eq!(ds[0].from.source, "can");
        assert_eq!(ds[0].energy_basis, "measured");
        let fleet = tokio::task::block_in_place(|| {
            query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default())
        })
        .unwrap();
        assert_eq!(fleet.items[0].source_label, "Data from SMO");
        assert_eq!(k.db.car(car).unwrap().unwrap().inputs, model::Inputs::SMO);
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(now.inputs.iter().map(|i| i.input.kind).collect::<Vec<_>>(), vec!["smo"]);
        assert!(!k.engine.smo_live(car) || now.received_ms.is_some());
    });
}

#[test]
fn one_drive_seen_by_both_is_one_row_with_both_sources_and_keeps_its_id() {
    rt().block_on(async {
        let k = kit();
        // SMO's first log names the car's key; the admin matched the Tesla vehicle to that car
        let trip = Trip { a: 70, b: 250 };
        send_smo(&k, 0, trip).await;
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();

        // the API sees the drive first (SMO's logs of it come later)
        k.engine.api_points(car, api_readings(0, 420, 10, trip), vec![online(0, 420)]);
        k.engine.idle().await;
        let first = drives(&k, car);
        assert_eq!(first.len(), 1, "{first:#?}");
        assert_eq!(kinds(&first[0].from), vec!["tesla_api"]);

        for i in 1..7 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "one drive, not one per input: {ds:#?}");
        let d = &ds[0];
        assert_eq!(kinds(&d.from), vec!["smo", "tesla_api"]);
        assert_eq!(d.from.source_label, "Data from SMO and the Tesla API");
        assert_eq!(d.from.source, "can");
        assert_eq!(d.id, first[0].id, "the drive keeps the id it had from the API");
        assert_eq!(d.energy_basis, "measured", "SMO's power, every second");
        assert!((d.distance_km.unwrap() - 1.8).abs() < 0.1, "{d:?}");
        assert_eq!(d.cabin_avg_c, Some(21.5), "the cabin temperature only the API sent");
        let smo = query::drives::DrivesQuery { source: Some("smo".into()), ..Default::default() };
        let api = query::drives::DrivesQuery { source: Some("tesla_api".into()), ..Default::default() };
        assert_eq!(query::drives::drives(&k.engine, car, &smo, &Paging::default()).unwrap().body.items.len(), 1);
        assert_eq!(query::drives::drives(&k.engine, car, &api, &Paging::default()).unwrap().body.items.len(), 1);
        let fleet = tokio::task::block_in_place(|| {
            query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default())
        })
        .unwrap();
        assert_eq!(fleet.items[0].source_label, "Data from SMO and the Tesla API");
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let mut ins: Vec<&str> = now.inputs.iter().map(|i| i.input.kind).collect();
        ins.sort_unstable();
        assert_eq!(ins, vec!["smo", "tesla_api"]);
        // SMO's own arrival (its newest log, by this server's clock), never later than the Now's (its logs' or the
        // API's, the later)
        let smo = now.inputs.iter().find(|i| i.input.kind == "smo").unwrap();
        let smo_rcv = smo.received_ms.expect("SMO's newest log's arrival");
        assert!(now.received_ms.is_some_and(|r| r >= smo_rcv), "{smo_rcv} vs {:?}", now.received_ms);
        let cabin = serde_json::to_value(now.cabin_c.unwrap()).unwrap();
        assert_eq!(cabin["sources"][0]["kind"], "tesla_api");
    });
}

#[test]
fn series_of_a_drive_seen_by_both_is_fused_not_summed() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        // the API's position lags and its speed differs: every second, beside SMO's
        let mut api = api_readings(0, 300, 1, trip);
        for s in &mut api {
            s.lat = s.lat.map(|x| x + 0.01);
            s.speed_kmh = s.speed_kmh.map(|_| 50.0);
        }
        k.engine.api_points(car, api, vec![online(0, 300)]);
        k.engine.idle().await;
        let q = query::series::SeriesQuery {
            fields: vec!["lat".into(), "speed_kph".into()],
            from_ms: Some(T0 + 100_000),
            to_ms: Some(T0 + 110_000),
            max_points: Some(10),
            ..Default::default()
        };
        let c = query::series::series(&k.engine, car, &q, T0 + 400_000).unwrap().body;
        assert_eq!(c.bucket_ms, 1000);
        for v in &c.values["lat"] {
            assert!((v.unwrap() - LAT).abs() < 1e-6, "SMO's position inside SMO's coverage: {:?}", c.values["lat"]);
        }
        for v in &c.values["speed_kph"] {
            assert!((v.unwrap() - 36.0).abs() < 0.5, "SMO's speed, not a mean with the API's: {:?}", c.values);
        }
    });
}

#[test]
fn smo_offline_in_the_middle_of_a_drive_the_api_fills_the_gap() {
    rt().block_on(async {
        let k = kit();
        // a 20-minute drive; SMO records its first five minutes, then the bridge loses power
        let trip = Trip { a: 60, b: 1260 };
        for i in 0..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let smo_alone = drives(&k, car);
        assert_eq!(smo_alone.len(), 1);
        assert_eq!(smo_alone[0].end.label.as_deref(), Some("Data stopped here"));

        k.engine.api_points(car, api_readings(0, 1800, 30, trip), vec![online(0, 1800)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "one drive across the gap: {ds:#?}");
        let d = &ds[0];
        assert_eq!(kinds(&d.from), vec!["smo", "tesla_api"]);
        assert_eq!(d.start_ms, smo_alone[0].start_ms, "where SMO saw it start");
        assert!(d.end_ms.unwrap() >= T0 + 1_230_000, "{:?}", d.end_ms);
        assert!((d.distance_km.unwrap() - 12.0).abs() < 0.4, "{d:?}");
        assert_eq!(d.id, smo_alone[0].id);
        // the states say which input saw each stretch
        let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(100)).unwrap().body;
        let after: Vec<_> =
            states.items.iter().filter(|s| s.start_ms >= T0 + 290_000 && s.start_ms < T0 + 1_800_000).collect();
        assert!(!after.is_empty(), "{:#?}", states.items);
        assert!(after.iter().all(|s| s.state == "online" && kinds(&s.from) == vec!["tesla_api"]), "{after:#?}");
    });
}

#[test]
fn imported_history_keeps_its_source_beside_live_data() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let trip = Trip { a: 600, b: 1800 };
        k.engine.api_points(car, api_readings(0, 2400, 30, trip), vec![online(0, 2400)]);
        k.engine.idle().await;
        // a TeslaMate backup with a drive over the same time, and one long before
        let mut sink = engine::importer::DbSink::new(&k.engine);
        let tm = |id: i64, start: u64, km: f64| import::DriveRow {
            tm_id: id,
            drive: model::Drive {
                id: 0,
                car,
                start_ms: start,
                end_ms: start + 1_200_000,
                start: None,
                end: None,
                start_place: None,
                end_place: None,
                start_address: None,
                end_address: None,
                start_odometer_km: None,
                end_odometer_km: None,
                distance_km: Some(km),
                speed_max_kmh: None,
                power_max_kw: None,
                power_min_kw: None,
                energy_used_kwh: None,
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
            },
            tm: Default::default(),
        };
        let rows = vec![tm(1, T0 + 605_000, 11.9), tm(2, T0 - 30 * 86_400_000, 7.0)];
        import::Sink::batch(&mut sink, car, import::Batch::Drives(rows)).unwrap();
        k.engine.idle().await;

        // by default the live drive shows over the span both have; the older imported one shows as imported
        let all = drives(&k, car);
        assert_eq!(all.len(), 2, "{all:#?}");
        assert_eq!(kinds(&all[0].from), vec!["tesla_api"]);
        assert_eq!(kinds(&all[1].from), vec!["import"]);
        assert_eq!(all[1].from.source_label, "Imported from TeslaMate");
        assert_eq!(all[1].from.source, "teslamate");
        let imported = query::drives::DrivesQuery { source: Some("import:teslamate".into()), ..Default::default() };
        let tm_rows = query::drives::drives(&k.engine, car, &imported, &Paging::default()).unwrap().body.items;
        assert_eq!(tm_rows.len(), 2, "both imported drives keep their source");
        assert!(tm_rows.iter().all(|d| d.from.source == "teslamate"));
        let fleet = tokio::task::block_in_place(|| {
            query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default())
        })
        .unwrap();
        assert_eq!(fleet.items[0].source_label, "Data from the Tesla API; imported from TeslaMate");
        // more API data later does not touch the imported rows
        k.engine.api_points(car, api_readings(2400, 3000, 30, trip), vec![online(2400, 3000)]);
        k.engine.idle().await;
        let tm_rows = query::drives::drives(&k.engine, car, &imported, &Paging::default()).unwrap().body.items;
        assert_eq!(tm_rows.len(), 2);
    });
}

#[test]
fn suggestions_and_smo_live() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        assert_eq!(k.engine.suggest_car("XP7YGCEK0RB").unwrap(), Some(car));
        assert_eq!(k.engine.suggest_car("XP7YGCEK0RC").unwrap(), None);
        assert_eq!(k.engine.suggest_car("").unwrap(), None);
        assert!(!k.engine.smo_live(car), "no SMO log ever came");
        // two cars on one prefix: no suggestion
        api_car(&k);
        assert_eq!(k.engine.suggest_car("XP7YGCEK0RB").unwrap(), None);
    });
}

#[test]
fn a_whole_vin_names_its_car_only_when_exactly_one_car_has_it() {
    rt().block_on(async {
        const VIN: &str = "XP7YGCEK0RB000001";
        let k = kit();
        let car = api_car(&k);
        // a car of the same VIN prefix whose whole VIN is not known: never taken for it
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), None);
        // an import brought the car's whole VIN
        let tag = engine::rehome::vin_tag(&k.db, &import::FullVin::new(VIN));
        engine::rehome::add_vin_tag(&k.db, car, &tag).unwrap();
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), Some(car));
        assert_eq!(k.engine.car_for_full_vin(" xp7ygcek0rb000001 ").unwrap(), Some(car));
        // another serial of the same prefix, the prefix alone, nothing
        assert_eq!(k.engine.car_for_full_vin("XP7YGCEK0RB000002").unwrap(), None);
        assert_eq!(k.engine.car_for_full_vin("XP7YGCEK0RB").unwrap(), None);
        assert_eq!(k.engine.car_for_full_vin("").unwrap(), None);
        // two cars that both have the VIN: neither
        let twin = api_car(&k);
        engine::rehome::add_vin_tag(&k.db, twin, &tag).unwrap();
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), None);
    });
}

#[test]
fn a_whole_vin_a_matched_vehicle_reports_is_kept_on_its_car() {
    rt().block_on(async {
        const VIN: &str = "XP7YGCEK0RB000001";
        let k = kit();
        let car = api_car(&k);
        // a car made from logs or matched by hand: its whole VIN is not known yet
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), None);
        // a Tesla API or TeslaFi vehicle matched to it reports its whole VIN (through the sinks)
        let sink = engine::TeslaSink::new(k.engine.clone());
        tesla::Sink::whole_vin(&sink, car, &tesla::FullVin::new(VIN));
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), Some(car));
        // the same keyed hash imports use, kept apart from theirs (imports do not go by it)
        let tag = engine::rehome::vin_tag(&k.db, &import::FullVin::new(VIN));
        assert_eq!(engine::rehome::reported_vin_tags(&k.db).unwrap().get(&tag), Some(&car));
        assert!(!engine::rehome::vin_tags(&k.db, car).unwrap().contains(&tag));
        // kept once
        assert!(!k.engine.note_whole_vin(car, VIN).unwrap());
        // never for anything but a whole VIN, a car that is gone, or a car whose VIN prefix is another
        assert!(!k.engine.note_whole_vin(car, "XP7YGCEK0RB").unwrap());
        assert!(!k.engine.note_whole_vin(999_999, VIN).unwrap());
        let other = teslafi_car(&k);
        assert!(!k.engine.note_whole_vin(other, VIN).unwrap());
        assert_eq!(engine::rehome::reported_vin_tags(&k.db).unwrap().get(&tag), Some(&car));
        // through TeslaFi's sink as well
        const VIN2: &str = "5YJ3E1EA0PF000001";
        let fi = engine::TeslafiSink::new(k.engine.clone());
        teslafi::Sink::whole_vin(&fi, other, &tesla::FullVin::new(VIN2));
        assert_eq!(k.engine.car_for_full_vin(VIN2).unwrap(), Some(other));
    });
}

#[test]
fn a_reported_whole_vin_follows_its_vehicle_and_goes_when_it_is_moved_off() {
    rt().block_on(async {
        const VIN: &str = "XP7YGCEK0RB000001";
        let k = kit();
        let wrong = api_car(&k);
        let right = api_car(&k);
        let sink = engine::TeslaSink::new(k.engine.clone());
        // an admin matched the vehicle to the wrong car of the same VIN prefix: its poller noted the VIN there
        tesla::Sink::whole_vin(&sink, wrong, &tesla::FullVin::new(VIN));
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), Some(wrong));
        // the admin moved it off: the wrong car no longer counts as that VIN's
        tesla::Sink::unmatched(&sink, wrong);
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), None);
        // matched to the right car, its poller notes the VIN there
        tesla::Sink::whole_vin(&sink, right, &tesla::FullVin::new(VIN));
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), Some(right));
        // one car per VIN: a later report for another car moves it, never leaves it on both
        tesla::Sink::whole_vin(&sink, wrong, &tesla::FullVin::new(VIN));
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), Some(wrong));
        // moved off through TeslaFi's sink as well
        let fi = engine::TeslafiSink::new(k.engine.clone());
        teslafi::Sink::unmatched(&fi, wrong);
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), None);
        assert_eq!(k.engine.forget_reported_vins(wrong).unwrap(), 0);
        // the whole VINs imports brought stay
        let tag = engine::rehome::vin_tag(&k.db, &import::FullVin::new(VIN));
        engine::rehome::add_vin_tag(&k.db, right, &tag).unwrap();
        tesla::Sink::unmatched(&sink, right);
        assert_eq!(k.engine.car_for_full_vin(VIN).unwrap(), Some(right));
    });
}

fn teslafi_car(k: &Kit) -> u32 {
    let new = tesla::NewCar {
        vin_prefix: Some("5YJ3E1EA0PF".into()),
        model: Some('3'),
        year: Some(2023),
        display_name: Some("Made-up car".into()),
    };
    k.engine.api_new_car_for(&new, Input::TeslafiApi).unwrap()
}

#[test]
fn a_car_with_teslafi_alone_names_teslafi() {
    rt().block_on(async {
        let k = kit();
        let car = teslafi_car(&k);
        assert_eq!(k.db.car(car).unwrap().unwrap().inputs, Inputs::TESLAFI_API);
        let trip = Trip { a: 600, b: 1800 };
        // TeslaFi polls the car about once a minute
        k.engine.feed_points(Input::TeslafiApi, car, api_readings(0, 2400, 60, trip), vec![online(0, 2400)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "{ds:#?}");
        let d = &ds[0];
        assert_eq!(kinds(&d.from), vec!["teslafi_api"]);
        assert_eq!(d.from.source, "teslafi_api");
        assert_eq!(d.from.source_label, "Data from TeslaFi");
        assert_eq!(d.energy_basis, "estimated");
        assert!((d.distance_km.unwrap() - 12.0).abs() < 0.6, "{d:?}");
        let fi = query::drives::DrivesQuery { source: Some("teslafi_api".into()), ..Default::default() };
        let api = query::drives::DrivesQuery { source: Some("tesla_api".into()), ..Default::default() };
        assert_eq!(query::drives::drives(&k.engine, car, &fi, &Paging::default()).unwrap().body.items.len(), 1);
        assert!(query::drives::drives(&k.engine, car, &api, &Paging::default()).unwrap().body.items.is_empty());

        let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(100)).unwrap().body;
        assert!(states.items.iter().any(|s| s.state == "online"));
        assert!(states.items.iter().all(|s| kinds(&s.from) == vec!["teslafi_api"]), "{:#?}", states.items);

        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let soc = serde_json::to_value(now.soc_pct.unwrap()).unwrap();
        assert_eq!(soc["sources"][0]["kind"], "teslafi_api");
        assert_eq!(soc["sources"][0]["label"], "Data from TeslaFi");
        assert_eq!(now.inputs.iter().map(|i| i.input.kind).collect::<Vec<_>>(), vec!["teslafi_api"]);
        let fleet = tokio::task::block_in_place(|| {
            query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default())
        })
        .unwrap();
        assert_eq!(fleet.items[0].source_label, "Data from TeslaFi");
        assert!(!k.engine.tesla_api_live(car));

        // a whole rebuild brings the same history back from TeslaFi's stored data
        let before: Vec<(u64, Option<u64>)> = drives(&k, car).iter().map(|d| (d.start_ms, d.end_ms)).collect();
        k.engine.rebuild(engine::Scope::car(car)).unwrap();
        k.engine.idle().await;
        let after: Vec<(u64, Option<u64>)> = drives(&k, car).iter().map(|d| (d.start_ms, d.end_ms)).collect();
        assert_eq!(after, before);
    });
}

/// A version only an update row names (here one imported from TeslaFi; no API input reads one) is the version MQTT
/// publishes, as the Now page shows it, with that import as its source.
#[test]
fn mqtt_publishes_the_version_an_update_row_alone_names() {
    rt().block_on(async {
        let k = kit();
        let car = teslafi_car(&k);
        k.engine.feed_points(
            Input::TeslafiApi,
            car,
            api_readings(0, 600, 60, Trip { a: 10_000, b: 10_001 }),
            vec![online(0, 600)],
        );
        k.engine.idle().await;
        let row = db::UpdateRow {
            id: 7,
            update: model::Update {
                car,
                start_ms: T0 - 86_400_000,
                end_ms: Some(T0 - 86_000_000),
                version: "2026.2.3".into(),
                source: model::Source::Teslafi,
                inputs: Inputs::NONE,
            },
        };
        k.db.upsert::<db::UpdateRow>(car, &[row]).unwrap();

        let view = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(view.software.version.as_deref(), Some("2026.2.3"));
        assert_eq!(view.software.version_source, Some("teslafi"));

        let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
        assert!(n.off_can.version.is_none(), "no API input reads the version");
        let s = n.software.as_ref().expect("the update row's version");
        assert_eq!(
            (s.version.as_str(), s.origin, s.at_ms, s.stale),
            ("2026.2.3", Some(model::Origin::Import(model::ImportSite::Teslafi)), T0 - 86_000_000, false)
        );
        assert_eq!(mqtt_topics(&n).get("version").map(String::as_str), Some("2026.2.3"));
        assert_eq!(
            mqtt::render::field_source(mqtt::render::Field::Version, &n),
            Some((model::Origin::Import(model::ImportSite::Teslafi), T0 - 86_000_000, false))
        );
    });
}

/// TeslaFi's input line says when TeslaFi's data is from (its own time of the poll) and, beside it, when this server
/// received it: data stamped hours before it arrived (TeslaFi with nothing new, or its times read in the wrong zone)
/// is told from data that is current, which the page and the notices build on.
#[test]
fn teslafis_input_has_its_own_time_of_the_data_and_when_it_came() {
    rt().block_on(async {
        let k = kit();
        let car = teslafi_car(&k);
        let trip = Trip { a: 600, b: 1800 };
        let polls = api_readings(0, 2400, 60, trip);
        let newest = polls.last().map(|s| s.t_ms).unwrap();
        k.engine.feed_points(Input::TeslafiApi, car, polls, vec![online(0, 2400)]);
        k.engine.idle().await;
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let fi = now.inputs.iter().find(|i| i.input.kind == "teslafi_api").expect("TeslaFi is a live input");
        assert_eq!(fi.last_ms, Some(newest), "TeslaFi's own time of its newest poll, not the time it was read");
        let came = fi.received_ms.expect("when it came");
        assert!(came > newest + 3_600_000, "the made-up polls are hours older than the moment they were read");
        let json = serde_json::to_value(fi).unwrap();
        assert_eq!(json["received_ms"], serde_json::json!(came));
    });
}

#[test]
fn smo_wins_then_the_tesla_api_then_teslafi_in_one_drive() {
    rt().block_on(async {
        let k = kit();
        // a 20-minute drive: SMO records its first five minutes, the Tesla API is polled until minute 12, TeslaFi all
        // along (its speed made different, so a value from it shows)
        let trip = Trip { a: 60, b: 1260 };
        for i in 0..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        k.engine.api_points(car, api_readings(0, 720, 30, trip), vec![online(0, 720)]);
        let mut fi = api_readings(0, 1800, 60, trip);
        for s in &mut fi {
            s.speed_kmh = s.speed_kmh.map(|_| 40.0);
            s.inside_temp_c = Some(19.0);
        }
        k.engine.feed_points(Input::TeslafiApi, car, fi, vec![online(0, 1800)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "one drive, not one per input: {ds:#?}");
        let d = &ds[0];
        assert_eq!(kinds(&d.from), vec!["smo", "tesla_api", "teslafi_api"]);
        assert_eq!(d.from.source_label, "Data from SMO, the Tesla API and TeslaFi");
        assert_eq!(d.from.source, "can");
        assert!(d.end_ms.unwrap() >= T0 + 1_200_000, "TeslaFi fills the end (its last poll in D): {:?}", d.end_ms);
        assert!((d.distance_km.unwrap() - 12.0).abs() < 0.6, "{d:?}");

        // the seconds: SMO's inside its coverage, the Tesla API's inside its own, TeslaFi's after
        let q = |a: u64, b: u64| query::series::SeriesQuery {
            fields: vec!["speed_kph".into()],
            from_ms: Some(T0 + a * 1000),
            to_ms: Some(T0 + b * 1000),
            max_points: Some(2000),
            ..Default::default()
        };
        let speeds = |a: u64, b: u64| -> Vec<f64> {
            let c = query::series::series(&k.engine, car, &q(a, b), T0 + 2_000_000).unwrap().body;
            c.values["speed_kph"].iter().flatten().copied().collect()
        };
        assert!(speeds(100, 200).iter().all(|v| (v - 36.0).abs() < 0.5), "SMO's: {:?}", speeds(100, 200));
        let api = speeds(400, 700);
        assert!(
            !api.is_empty() && api.iter().all(|v| (v - 36.0).abs() < 0.5),
            "the Tesla API's, not TeslaFi's: {api:?}"
        );
        let late = speeds(800, 1200);
        assert!(!late.is_empty() && late.iter().all(|v| (v - 40.0).abs() < 0.5), "TeslaFi's: {late:?}");

        // the states say which input saw each stretch: the Tesla API where it saw the car, TeslaFi after
        let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(100)).unwrap().body;
        let at = |t: u64| {
            states.items.iter().find(|s| s.start_ms <= T0 + t * 1000 && s.end_ms.is_none_or(|e| e > T0 + t * 1000))
        };
        assert_eq!(at(500).map(|s| kinds(&s.from)), Some(vec!["tesla_api"]), "{:#?}", states.items);
        assert_eq!(at(1500).map(|s| kinds(&s.from)), Some(vec!["teslafi_api"]), "{:#?}", states.items);

        let fleet = tokio::task::block_in_place(|| {
            query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default())
        })
        .unwrap();
        assert_eq!(fleet.items[0].source_label, "Data from SMO, the Tesla API and TeslaFi");
        // Now: each value from the newest second that has it, the inputs named
        let now = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        let mut ins: Vec<&str> = now.inputs.iter().map(|i| i.input.kind).collect();
        ins.sort_unstable();
        assert_eq!(ins, vec!["smo", "tesla_api", "teslafi_api"]);
        let cabin = serde_json::to_value(now.cabin_c.unwrap()).unwrap();
        assert_eq!(cabin["sources"][0]["kind"], "teslafi_api", "the newest cabin temperature came from TeslaFi");
        assert!(k.engine.tesla_api_live(car), "the Tesla API's data just came");
    });
}

#[test]
fn a_used_car_takes_its_values_when_new_from_its_build() {
    rt().block_on(async {
        let k = kit();
        // a made-up US Model 3 RWD of 2023, logged from 12,345 km on (not new), no values typed
        let new = tesla::NewCar {
            vin_prefix: Some("5YJ3E1EA2PF".into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Used".into()),
        };
        let car = k.engine.api_new_car(&new).unwrap();
        k.engine.api_points(car, api_readings(0, 2400, 30, Trip { a: 600, b: 1800 }), vec![online(0, 2400)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let s = tokio::task::block_in_place(|| query::fleet::car_settings(&k.engine, car)).unwrap().body;
        assert_eq!((s.capacity_new_kwh, s.full_range_new_km), (None, None), "nothing typed");
        assert_eq!(s.defaults_source, Some("vehicle_info"));
        assert_eq!(s.full_range_new_km_default, Some(438.0), "the EPA rating");
        let usable = s.capacity_new_kwh_default.expect("the pack table's usable kWh when new");
        let w = s.efficiency_wh_per_km_default.expect("usable over the rated range");
        assert!((w - usable * 1000.0 / 438.0).abs() < 0.1, "{w} {usable}");

        let b = query::battery::battery(&k.engine, car).unwrap().body;
        assert_eq!(b.capacity["new_source"], "vehicle_info");
        assert_eq!(b.capacity["new_kwh"].as_f64(), Some(usable));
        assert!(b.notes.contains(&"new_value_from_vehicle_info"), "{:?}", b.notes);
        assert_eq!(
            (b.range["full_new_km"].as_f64(), b.range["new_source"].as_str()),
            (Some(438.0), Some("vehicle_info"))
        );
        // 200 km at 70 %: the range lost against the rating shows
        assert_eq!(b.range["full_now_km"].as_f64().map(f64::round), Some(286.0));
        assert_eq!(b.range["lost_km"].as_f64().map(f64::round), Some(152.0));

        // the owner's value still wins
        let body = serde_json::json!({ "version": s.version, "capacity_new_kwh": 60.0 });
        query::fleet::patch_settings(&k.engine, car, body.as_object().unwrap()).unwrap();
        let b = query::battery::battery(&k.engine, car).unwrap().body;
        assert_eq!((b.capacity["new_kwh"].as_f64(), b.capacity["new_source"].as_str()), (Some(60.0), Some("owner")));
    });
}

fn wall_ms() -> u64 {
    u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// A made-up `vehicle_data` answer read `at_ms`: locked, the windows closed, an update waiting.
fn tesla_fixture(at_ms: u64) -> serde_json::Value {
    serde_json::json!({
        "vehicle_state": {"timestamp": at_ms, "car_version": "2026.32.5 0123abcd", "locked": true,
                          "fd_window": 0, "fp_window": 0, "rd_window": 0, "rp_window": 0,
                          "software_update": {"status": "available", "version": "2026.38.1", "download_perc": 0}},
        "vehicle_config": {"trim_badging": "74d"}
    })
}

/// A made-up TeslaFi poll (the account's zone UTC) at `at_ms`: unlocked, the rear passenger window open.
fn teslafi_fixture(at_ms: u64) -> std::collections::BTreeMap<String, String> {
    let date = chrono::DateTime::from_timestamp_millis(i64::try_from(at_ms).unwrap())
        .unwrap()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    [
        ("data_id", "77"),
        ("Date", date.as_str()),
        ("carState", "Idling"),
        ("car_version", "2026.32.5 0123abcd"),
        ("locked", "0"),
        ("fd_window", "0"),
        ("fp_window", "0"),
        ("rd_window", "0"),
        ("rp_window", "1"),
        ("newVersion", "2026.38.1"),
        ("newVersionStatus", "Downloading"),
        ("download_perc", "35"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn mqtt_topics(now: &model::Now) -> std::collections::BTreeMap<String, String> {
    // location publishing on: the route's destination is published only with it
    let layout =
        mqtt::render::Layout::new(&mqtt::Settings { publish_location: true, ..mqtt::Settings::default() }).unwrap();
    let pre = layout.topics.field(now.car, "");
    mqtt::render::now_messages(&layout, now, None)
        .into_iter()
        .filter_map(|m| Some((m.topic.strip_prefix(&pre)?.to_string(), m.payload)))
        .collect()
}

#[test]
fn values_not_on_the_can_bus_come_from_the_tesla_api_and_teslafi_with_their_sources() {
    use tesla::Sink as _;
    use teslafi::Sink as _;
    rt().block_on(async {
        let k = kit();
        let (tesla, fi) = (engine::TeslaSink::new(k.engine.clone()), engine::TeslafiSink::new(k.engine.clone()));
        let wall = wall_ms();
        let fi_poll = |at: u64| import::teslafi::feed::read(&teslafi_fixture(at), chrono_tz::Tz::UTC, None).unwrap();

        // both inputs fresh: the Tesla API's values win, TeslaFi's fill nothing it already gave
        let car = api_car(&k);
        k.engine.api_points(car, api_readings(0, 600, 30, Trip { a: 10_000, b: 10_001 }), vec![online(0, 600)]);
        tesla.meta(car, &tesla::convert::reading(&tesla_fixture(wall - 60_000), wall).meta).unwrap();
        let p = fi_poll(wall - 30_000);
        assert_eq!(p.off_can.locked, Some(false));
        fi.off_can(car, p.t_ms, &p.off_can).unwrap();
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
        let o = &n.off_can;
        let l = o.locked.as_ref().unwrap();
        assert_eq!((l.value, l.input, l.stale), (true, Input::TeslaApi, false));
        assert_eq!(o.windows_open.as_ref().map(|w| (w.value, w.input)), Some((false, Input::TeslaApi)));
        assert_eq!(o.version.as_ref().map(|v| v.value.as_str()), Some("2026.32.5"));
        assert_eq!(
            n.software.as_ref().map(|s| (s.version.as_str(), s.origin)),
            Some(("2026.32.5", Some(model::Origin::TeslaApi)))
        );
        assert_eq!(o.update_available.as_ref().map(|v| (v.value, v.input)), Some((true, Input::TeslaApi)));
        assert_eq!(o.update_version.as_ref().map(|v| v.value.as_str()), Some("2026.38.1"));
        assert_eq!(o.update_installing.as_ref().map(|v| v.value), Some(false));
        assert!(n.since_ms.is_some(), "since when the car is in its state");
        let detail = query::fleet::car(&k.engine, car).unwrap();
        assert_eq!(n.trim.as_deref(), detail.config["trim"].value.as_str());
        assert_eq!(n.trim.as_deref(), Some("74d"));

        let view = serde_json::to_value(
            tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap(),
        )
        .unwrap();
        let oc = &view["off_can"];
        assert_eq!(oc["locked"]["value"], true);
        assert_eq!(oc["locked"]["stale"], false);
        assert_eq!(oc["locked"]["at_ms"], wall - 60_000);
        assert_eq!(oc["locked"]["sources"][0]["kind"], "tesla_api");
        assert_eq!(oc["locked"]["sources"][0]["label"], "Data from the Tesla API");
        assert_eq!(oc["windows"]["passenger_rear"]["value"], false);
        assert_eq!(oc["windows_open"]["value"], false);
        assert_eq!(oc["update_available"]["value"], true);
        assert_eq!(oc["version"]["value"], "2026.32.5");
        assert_eq!(oc["route"]["destination"], serde_json::Value::Null);
        assert_eq!(oc["sunroof_state"], serde_json::Value::Null);

        let t = mqtt_topics(&n);
        assert_eq!(t.get("locked").map(String::as_str), Some("true"));
        assert_eq!(t.get("windows_open").map(String::as_str), Some("false"));
        assert_eq!(t.get("window_passenger_rear").map(String::as_str), Some("false"));
        assert_eq!(t.get("version").map(String::as_str), Some("2026.32.5"));
        assert_eq!(t.get("update_available").map(String::as_str), Some("true"));
        assert_eq!(t.get("update_version").map(String::as_str), Some("2026.38.1"));
        assert_eq!(t.get("trim").map(String::as_str), Some("74d"));
        assert!(t.contains_key("since"));
        assert!(!t.contains_key("route_destination"), "not known: not published");

        // the Tesla API stopped reading the car two hours ago, TeslaFi polled it a minute ago: TeslaFi's lock state
        // and windows win; the version stays current far longer
        let car = api_car(&k);
        k.engine.api_points(car, api_readings(0, 600, 30, Trip { a: 10_000, b: 10_001 }), vec![online(0, 600)]);
        tesla.meta(car, &tesla::convert::reading(&tesla_fixture(wall - 7_200_000), wall).meta).unwrap();
        let p = fi_poll(wall - 60_000);
        fi.off_can(car, p.t_ms, &p.off_can).unwrap();
        // an older TeslaFi poll after it: not kept
        let old = fi_poll(wall - 3_000_000);
        fi.off_can(car, old.t_ms, &model::OffCan { locked: Some(true), ..model::OffCan::default() }).unwrap();
        k.engine.idle().await;
        let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
        let o = &n.off_can;
        assert_eq!(o.locked.as_ref().map(|l| (l.value, l.input, l.stale)), Some((false, Input::TeslafiApi, false)));
        assert_eq!(o.windows_open.as_ref().map(|w| (w.value, w.input)), Some((true, Input::TeslafiApi)));
        // (an update stays current 6 hours: the Tesla API's still wins there)
        assert_eq!(
            o.update_download_pct.as_ref().map(|w| (w.value, w.input, w.stale)),
            Some((0.0, Input::TeslaApi, false))
        );
        assert_eq!(o.version.as_ref().map(|v| (v.input, v.stale)), Some((Input::TeslaApi, false)));
        let view = serde_json::to_value(
            tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(view["off_can"]["locked"]["sources"][0]["kind"], "teslafi_api");
        assert_eq!(view["off_can"]["locked"]["sources"][0]["label"], "Data from TeslaFi");
        assert_eq!(view["off_can"]["windows"]["passenger_rear"]["value"], true);
        let t = mqtt_topics(&n);
        assert_eq!(t.get("locked").map(String::as_str), Some("false"));
        assert_eq!(t.get("window_passenger_rear").map(String::as_str), Some("true"));

        // only an old reading: its values kept, marked stale (sent empty on MQTT)
        let car = api_car(&k);
        k.engine.api_points(car, api_readings(0, 600, 30, Trip { a: 10_000, b: 10_001 }), vec![online(0, 600)]);
        tesla.meta(car, &tesla::convert::reading(&tesla_fixture(wall - 7_200_000), wall).meta).unwrap();
        k.engine.idle().await;
        let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
        assert_eq!(n.off_can.locked.as_ref().map(|l| (l.value, l.stale)), Some((true, true)));
        let view = serde_json::to_value(
            tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(view["off_can"]["locked"]["stale"], true);
        assert_eq!(view["off_can"]["windows_open"]["stale"], true);
        let t = mqtt_topics(&n);
        assert_eq!(t.get("locked").map(String::as_str), Some(""), "stale: published empty");

        // a car TeslaFi alone reads: its software version is TeslaFi's while no update row names one
        let car = teslafi_car(&k);
        k.engine.feed_points(
            Input::TeslafiApi,
            car,
            api_readings(0, 600, 60, Trip { a: 10_000, b: 10_001 }),
            vec![online(0, 600)],
        );
        let p = fi_poll(wall - 60_000);
        fi.off_can(car, p.t_ms, &p.off_can).unwrap();
        k.engine.idle().await;
        let view = tokio::task::block_in_place(|| {
            query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
        })
        .unwrap();
        assert_eq!(view.software.version.as_deref(), Some("2026.32.5"));
        assert_eq!(view.software.version_source, Some("teslafi_api"));
        let v = serde_json::to_value(&view).unwrap();
        assert_eq!(v["off_can"]["update_available"]["value"], true);
        assert_eq!(v["off_can"]["update_installing"]["value"], false);
        assert_eq!(v["off_can"]["update_download_pct"]["value"], 35.0);
        assert_eq!(v["off_can"]["locked"]["sources"][0]["kind"], "teslafi_api");

        // the owner's own TeslaMate: its MQTT values fill what TeslaFi did not give, tagged as local TeslaMate's
        {
            use tmlocal::Sink as _;
            let tm = engine::TeslamateLocalSink::new(k.engine.clone());
            let mut meta = tesla::ApiMeta { at_ms: wall - 30_000, ..tesla::ApiMeta::default() };
            meta.off_can.locked = Some(true);
            meta.off_can.windows_open = Some(true);
            meta.off_can.route_destination = Some("Made-up Lake".into());
            tm.meta(car, &meta);
            k.engine.idle().await;
            let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
            let o = &n.off_can;
            assert_eq!(
                o.locked.as_ref().map(|l| (l.value, l.input)),
                Some((false, Input::TeslafiApi)),
                "TeslaFi first"
            );
            assert_eq!(o.route_destination.as_ref().map(|r| r.input), Some(Input::TeslamateLocal));
            let v = serde_json::to_value(
                tokio::task::block_in_place(|| {
                    query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
                })
                .unwrap(),
            )
            .unwrap();
            assert_eq!(v["off_can"]["route"]["destination"]["sources"][0]["kind"], "teslamate_local");
            assert_eq!(mqtt_topics(&n).get("route_destination").map(String::as_str), Some("Made-up Lake"));
        }
    });
}

/// Made-up samples of a parked car charging, one a minute over `[0, to_s)` after `start_ms`.
fn charging_samples(start_ms: u64, to_s: u64) -> Vec<Sample> {
    (0..to_s)
        .step_by(60)
        .map(|s| Sample {
            t_ms: start_ms + s * 1000,
            gear: Some(Gear::P),
            speed_kmh: Some(0.0),
            soc: Some(50.0 + s as f64 / 600.0),
            charging: Some(true),
            charge_power_kw: Some(11.0),
            lat: Some(45.0),
            lon: Some(-93.0),
            ..Sample::default()
        })
        .collect()
}

/// A charge no input gives a position for has the car's once the next data says it never moved, with no restart, and
/// keeps it when the charge is worked out again.
#[test]
fn a_charge_without_a_position_gets_the_cars_once_the_next_one_is_logged() {
    const H: u64 = 3_600_000;
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let feed = |start_ms: u64, to_s: u64, placed: bool| {
            let points = charging_samples(start_ms, to_s).into_iter().map(|s| match placed {
                true => Sample { odometer_km: Some(12_345.0), ..s },
                false => Sample { lat: None, lon: None, ..s },
            });
            k.engine.feed_points(Input::TeslaApi, car, points.collect(), Vec::new());
        };
        let charges = || {
            let l = query::charges::car_charges(&k.engine, car, &Default::default(), &Paging::default()).unwrap();
            let mut l: Vec<_> =
                l.items.into_iter().map(|c| (c.start_ms, c.position.is_some(), c.odometer_km)).collect();
            l.sort_by_key(|c| c.0);
            l.into_iter().map(|c| (c.1, c.2)).collect::<Vec<_>>()
        };
        feed(T0, 1800, true);
        feed(T0 + 6 * H, 1800, false);
        k.engine.idle().await;
        assert_eq!(charges(), [(true, Some(12_345.0)), (false, None)]);
        feed(T0 + 12 * H, 1800, true);
        k.engine.idle().await;
        assert_eq!(charges(), [(true, Some(12_345.0)); 3]);
        // (more of the charge itself, come late)
        feed(T0 + 6 * H + 1_800_000, 600, false);
        k.engine.idle().await;
        assert_eq!(charges(), [(true, Some(12_345.0)); 3]);
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    });
}

#[test]
fn local_teslamates_energy_added_and_range_are_its_own_and_the_tesla_api_wins() {
    rt().block_on(async {
        use tmlocal::Sink as _;
        let k = kit();
        let tm = engine::TeslamateLocalSink::new(k.engine.clone());
        let new =
            tesla::NewCar { vin_prefix: None, model: Some('3'), year: None, display_name: Some("Made-up".into()) };
        let car = tm.new_car(&new).unwrap();
        let start = wall_ms() - 600_000;
        tm.points(car, &charging_samples(start, 600), &[]).unwrap();
        k.engine.idle().await;
        // local TeslaMate's MQTT values: the energy added, its estimated range, and a version (kept off CAN only)
        let meta = tesla::ApiMeta {
            at_ms: start + 590_000,
            charge_energy_added_kwh: Some(12.345),
            est_range_km: Some(301.26),
            car_version: Some("2026.32.5".into()),
            ..tesla::ApiMeta::default()
        };
        tm.meta(car, &meta);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let v = serde_json::to_value(
            tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["state"], "charging", "{v}");
        // the energy added is the charge row's, made from local TeslaMate's points (as the timeline's row says), not
        // its MQTT count of the session (12.35, from when the car began)
        assert_eq!(v["charge"]["added_kwh"]["value"], 1.65);
        assert_eq!(v["charge"]["added_kwh"]["sources"][0]["kind"], "teslamate_local");
        assert_eq!(v["charge"]["added_kwh"]["sources"][0]["label"], "Data from local TeslaMate");
        assert_eq!(v["car_est_range_km"]["value"], 301.3);
        assert_eq!(v["car_est_range_km"]["sources"][0]["kind"], "teslamate_local");
        // nothing of it is the Tesla API's: no update row from its version, no Tesla API input
        let ups = query::software::updates(&k.engine, car, &Period::all(), &Paging::default()).unwrap().body.items;
        assert!(ups.is_empty(), "{ups:?}");
        assert!(!v.to_string().contains("tesla_api"), "{v}");

        // the Tesla API's current reading wins, value by value; what it does not give stays local TeslaMate's
        k.engine.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta { at_ms: start + 595_000, est_range_km: Some(280.0), ..tesla::ApiMeta::default() },
        );
        k.engine.idle().await;
        let v = serde_json::to_value(
            tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["car_est_range_km"]["value"], 280.0);
        assert_eq!(v["car_est_range_km"]["sources"][0]["kind"], "tesla_api");
        assert_eq!(v["charge"]["added_kwh"]["sources"][0]["kind"], "teslamate_local");

        // an old reading of local TeslaMate's is not the car's now
        let car2 = tm.new_car(&new).unwrap();
        tm.points(car2, &charging_samples(start, 600), &[]).unwrap();
        tm.meta(car2, &tesla::ApiMeta { at_ms: start - 2 * 3_600_000, est_range_km: Some(250.0), ..meta });
        k.engine.idle().await;
        let v = serde_json::to_value(
            tokio::task::block_in_place(|| {
                query::now::now_view(&k.engine, car2, engine::query::vehicle::BuildRead::Kept)
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["car_est_range_km"], serde_json::Value::Null);
        // (the energy the charge's own samples add up to, 11 kW for ten minutes; the old reading's 12 kWh is not it)
        let added = v["charge"]["added_kwh"]["value"].as_f64().unwrap();
        assert!((1.0..3.0).contains(&added), "{v}");
        assert_eq!(v["charge"]["added_kwh"]["sources"][0]["kind"], "teslamate_local");
    });
}

/// A stretch of fixes far east at the same latitude (a longitude 16.78 degrees off, one bit of the field): no map,
/// distance, drive end or stop shows it, and the fixes left out are counted.
#[test]
fn fixes_far_away_at_the_same_latitude_are_never_drawn_or_counted() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let trip = Trip { a: 600, b: 1800 };
        let mut v = api_readings(0, 2400, 10, trip);
        // the drive's last two minutes: the longitude is off (a straight line east and a hook there)
        for x in v.iter_mut().filter(|x| (1680..1800).contains(&((x.t_ms - T0) / 1000))) {
            x.lon = x.lon.map(|l| l + 16.777216);
        }
        k.engine.api_points(car, v, vec![online(0, 2400)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert!(k.engine.stats().gps_fixes_dropped >= 12, "{:?}", k.engine.stats());

        let far = |lon: f64| (lon - LON).abs() > 1.0;
        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "{ds:#?}");
        let d = &ds[0];
        assert!((d.distance_km.unwrap() - 12.0).abs() < 0.4, "{d:?}");
        let id: u64 = d.id.parse().unwrap();
        let track = query::drives::track(&k.engine, car, id).unwrap();
        let pts: Vec<_> = track.stretches.iter().flatten().collect();
        assert!(pts.len() >= 100, "{}", pts.len());
        assert!(!pts.iter().any(|p| far(p.lon)), "the drive's map");
        let all = query::travel::tracks(&k.engine, &[car], &Period::all(), None).unwrap();
        assert!(all.drives.iter().flat_map(|t| &t.lon).all(|&l| !far(l)), "the travel map");
        let q = query::travel::VisitsQuery { period: Period::all(), ..Default::default() };
        let visits = query::travel::visits(&k.engine, &[car], &q, &Paging::default()).unwrap();
        assert!(!visits.items.is_empty());
        assert!(visits.items.iter().all(|v| !far(v.lon) && (v.lat - LAT).abs() < 0.01), "the stops");
    });
}

/// One stale fix of the Tesla API as the car parks (8 km off, a few seconds after the drive) takes no later drive's
/// place: also with all of the car's data built as one window, as a rebuild does. A drive an older server stored so gets
/// its place after the update, and nothing else of it changes; not while its history waits for a full rebuild.
#[test]
fn a_stale_fix_leaves_the_drives_after_it_their_places() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let first = Trip { a: 600, b: 1800 };
        let mut v = api_readings(0, 2400, 30, first);
        let last = v.last().unwrap().clone();
        v.push(Sample { t_ms: last.t_ms + 10_000, lat: Some(LAT + 0.072), ..last });
        k.engine.api_points(car, v, vec![online(0, 2400)]);
        // the next morning, from where the car parked: a short drive, fewer fixes than the one before
        let on = 10 * 3600;
        let mut second = api_readings(0, 900, 30, Trip { a: 120, b: 720 });
        for s in &mut second {
            s.t_ms += on * 1000;
            s.lon = s.lon.map(|l| l + 12.0 / 110.0);
            s.odometer_km = s.odometer_km.map(|o| o + 12.0);
        }
        k.engine.api_points(car, second, vec![online(on, on + 900)]);
        k.engine.idle().await;
        k.engine.rebuild(engine::Scope::car(car)).unwrap();
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let ends = |k: &Kit| {
            let of = |d: &query::drives::DriveView| (d.start_ms, d.start.lat, d.start.lon, d.end.lat, d.end.lon);
            drives(k, car).iter().map(of).collect::<Vec<_>>()
        };
        let built = ends(&k);
        assert_eq!(built.len(), 2, "{built:?}");
        for d in &built {
            assert_eq!((d.1, d.3), (Some(LAT), Some(LAT)), "both ends of each, never the stale fix: {built:?}");
        }

        // as an older server stored the later drive, the car looked through for bad records alone
        let q = db::Query::between(T0 + on * 1000, u64::MAX);
        let mut rows = k.db.list::<model::Drive>(car, &q).unwrap().items;
        assert_eq!(rows.len(), 1);
        // (its energy as only the stored row has it: the samples would make another)
        (rows[0].start, rows[0].end, rows[0].energy_used_kwh) = (None, None, Some(4.321));
        k.db.upsert::<model::Drive>(car, &rows).unwrap();
        k.db.kv().delete("engine", &format!("car/{car}/stream_checked")).unwrap();
        assert!(ends(&k).iter().any(|d| d.1.is_none()), "stored without a place");
        let stored = |k: &Kit| k.db.list::<model::Drive>(car, &q).unwrap().items;
        k.engine.set_car_version(car, "of an older server").unwrap();
        let k = restarted(k);
        k.engine.idle().await;
        assert_eq!(stored(&k), rows, "left alone while a full rebuild of the car is owed");
        k.engine.set_car_version(car, &engine::full::derived_version()).unwrap();
        let k = restarted(k);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert_eq!(ends(&k), built, "its place is back by itself");
        let got = stored(&k);
        assert_eq!(got.len(), 1);
        let (start, end) = (got[0].start.clone(), got[0].end.clone());
        assert_eq!(got, [model::Drive { start, end, ..rows[0].clone() }], "and nothing else of it changed");
    });
}

/// SMO's longitude shifted west by one bit of the field (made-up positions) while the Tesla API reports where the car
/// is: SMO's fixes are not used, the drive's track and ends are the API's, and Data health names it.
#[test]
fn smo_gps_out_of_step_with_the_api_gives_way_and_is_named() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..5 {
            let (name, log, side) = smo_minute_shifted(i, trip, -16.777216);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        k.engine.api_points(car, api_readings(0, 300, 10, trip), vec![online(0, 300)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let g = k.engine.gps_disagreement(car).expect("named");
        assert_eq!((g.disagree, g.not_used), (Inputs::BOTH, Inputs::SMO));
        let e = k.engine.clone();
        let h = tokio::task::spawn_blocking(move || query::system::health(&e, car, &Period::all()))
            .await
            .unwrap()
            .unwrap()
            .body;
        assert!(h.reasons.contains(&"gps_inputs_disagree"), "{:?}", h.reasons);
        let json = serde_json::to_value(&h).unwrap();
        assert_eq!(json["gps_disagreement"]["not_used"], serde_json::json!(["smo"]));

        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "{ds:#?}");
        let near = |lon: f64| (lon - LON).abs() < 0.5;
        let d = &ds[0];
        let track = query::drives::track(&k.engine, car, d.id.parse().unwrap()).unwrap();
        let pts: Vec<_> = track.stretches.iter().flatten().collect();
        assert!(!pts.is_empty() && pts.iter().all(|p| near(p.lon)), "the API's fixes only");
        let q = query::travel::VisitsQuery { period: Period::all(), ..Default::default() };
        let visits = query::travel::visits(&k.engine, &[car], &q, &Paging::default()).unwrap();
        assert!(!visits.items.is_empty() && visits.items.iter().all(|v| near(v.lon)), "the stops");

        // the live position by the same word: the API's, with its own time and input, never SMO's
        let live = |k: &Kit| {
            let v = serde_json::to_value(
                tokio::task::block_in_place(|| {
                    query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
                })
                .unwrap(),
            )
            .unwrap();
            let lon = &v["location"]["lon"];
            (lon["value"].as_f64().unwrap(), lon["sources"][0]["kind"].as_str().unwrap().to_string(), v)
        };
        let (lon, kind, v) = live(&k);
        assert!(near(lon) && kind == "tesla_api", "{}", v["location"]);
        assert_eq!(v["location"]["lat"]["sources"][0]["kind"], "tesla_api");
        let e = k.engine.clone();
        let p =
            tokio::task::spawn_blocking(move || query::now::published_now(&e, car)).await.unwrap().unwrap().unwrap();
        assert!(p.sample.lon.is_some_and(near), "MQTT's location: {:?}", p.sample.lon);
        // a newer SMO log still out of step: its fixes still left out of the live position
        let (name, log, side) = smo_minute_shifted(5, trip, -16.777216);
        upload(&k, &name, &log).await;
        upload(&k, &format!("{name}.json"), &side).await;
        k.engine.idle().await;
        let (lon, kind, v) = live(&k);
        assert!(near(lon) && kind == "tesla_api", "{}", v["location"]);

        // the GPS layout put right: SMO's fixes agree with the API's again (most of the stretch compared) and are the
        // live position once more
        for i in 6..20 {
            let (name, log, side) = smo_minute_shifted(i, trip, 0.0);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        k.engine.api_points(car, api_readings(360, 1200, 10, trip), vec![online(360, 1200)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let (lon, kind, v) = live(&k);
        assert!(near(lon) && kind == "smo", "{}", v["location"]);
    });
}

/// SMO's log of minute `i` of a parked car charging from `a` to `b` (s from T0): the pack takes 10 kW and the charge
/// line gives 230 V at 48 A (11.04 kW) then, as SMO reads them every second; nothing on the bus says it is charging
/// (no charge status frame), so that comes from the other input. Without `pack`, no pack frames either.
fn smo_charging_minute(i: u64, a: u64, b: u64, pack: bool) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0 + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let on = (a..b).contains(&((t - T0) / 1000));
        log += &frame(t, &[("DI_gear", 1.0)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", 0.0)]);
        if pack {
            log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", if on { -25.0 } else { 0.5 })]);
        }
        log += &frame(
            t + 3,
            &[
                ("ChargeLineVoltage264", if on { 230.0 } else { 0.0 }),
                ("ChargeLineCurrent264", if on { 48.0 } else { 0.0 }),
            ],
        );
        if k % 10 == 0 {
            log += &frame(t + 5, &[("SOCUI292", 60.0)]);
            log += &frame(t + 5, &[("UI_Range", 300.0)]);
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", LON), ("GPSAccuracy04F", 5.0)]);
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

/// A 12-minute AC charge (from 50 s to 790 s after T0): SMO's logs (with its pack frames or not) and TeslaFi's polls
/// once a minute (the charging state, its charger's power and per-phase volts and amps; the power on the first
/// `with_power` polls only). Its row.
fn short_charge(pack: bool, with_power: usize) -> query::charges::ChargeView {
    rt().block_on(async {
        let k = kit();
        let (a, b) = (50, 790);
        for i in 0..15 {
            let (name, log, side) = smo_charging_minute(i, a, b, pack);
            upload(&k, &name, &log).await;
            upload(&k, &format!("{name}.json"), &side).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let polls: Vec<Sample> = (a + 10..b)
            .step_by(60)
            .enumerate()
            .map(|(i, s)| Sample {
                t_ms: T0 + s * 1000,
                lat: Some(LAT),
                lon: Some(LON),
                gear: Some(Gear::P),
                soc: Some(60.0),
                charging: Some(true),
                charge_kind: Some(model::ChargeKind::Ac),
                charge_power_kw: (i < with_power).then_some(11.0),
                charger_voltage_v: Some(230.0),
                charger_current_a: Some(16.0),
                ..Sample::default()
            })
            .collect();
        k.engine.feed_points(Input::TeslafiApi, car, polls, vec![online(0, 900)]);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let mut items =
            query::charges::car_charges(&k.engine, car, &Default::default(), &Paging::default()).unwrap().items;
        assert_eq!(items.len(), 1, "{items:#?}");
        let c = items.remove(0);
        assert_eq!(c.kind, Some("ac"));
        assert!(kinds(&c.from).contains(&"teslafi_api"), "{:?}", c.from);
        // the grid energy is SMO's charge line over the whole charge (about 12.5 minutes at 11.04 kW)
        let grid = c.energy_grid_kwh.unwrap();
        assert!((2.1..2.4).contains(&grid), "grid {grid}");
        c
    })
}

#[test]
fn a_short_charge_seen_by_smo_and_teslafi_compares_its_energies_over_one_span() {
    // SMO's pack power gives the energy added over the whole charge too, not only the seconds next to one of
    // TeslaFi's polls (those alone gave a third of it: 0.83 kWh against 2.27 kWh from the grid, "37 %")
    let c = short_charge(true, usize::MAX);
    let (added, grid) = (c.energy_added_kwh.unwrap(), c.energy_grid_kwh.unwrap());
    assert!((1.9..2.25).contains(&added), "added {added} (grid {grid})");
    let eff = c.efficiency_pct.unwrap();
    assert!((85.0..100.0).contains(&eff), "efficiency {eff}: added {added}, grid {grid}");
    assert!((c.losses_kwh.unwrap() - (grid - added)).abs() < 0.002, "{c:?}");
    assert_eq!(c.efficiency_note, None);
}

#[test]
fn an_apis_power_beside_smo_seconds_without_it_counts_from_poll_to_poll() {
    // no pack frames from SMO; TeslaFi says 11 kW at each poll, a minute apart: the whole charge's energy, not only
    // the seconds next to a poll (a third of it)
    let c = short_charge(false, usize::MAX);
    let (added, grid) = (c.energy_added_kwh.unwrap(), c.energy_grid_kwh.unwrap());
    assert!((2.1..2.4).contains(&added), "added {added} (grid {grid})");
    assert_eq!(c.efficiency_note, None);
}

#[test]
fn a_charge_whose_energies_cover_different_spans_shows_no_efficiency_and_says_why() {
    // no pack frames from SMO, and TeslaFi's polls say the power for the first minutes only (each reading counts
    // until the next, the last for as long as an API's reading stands): the energy into the pack is known for part
    // of the charge, the grid's all along
    let c = short_charge(false, 4);
    let added = c.energy_added_kwh.unwrap();
    assert!(added < 1.2, "only part of the charge: {added}");
    assert_eq!((c.efficiency_pct, c.losses_kwh), (None, None), "{c:?}");
    let note = c.efficiency_note.as_deref().unwrap();
    assert!(note.starts_with("Not measured over the same time: the energy added covers "), "{note}");
    assert!(note.contains("the grid energy 12 min"), "{note}");
    let v = serde_json::to_value(&c).unwrap();
    assert!(v["efficiency_pct"].is_null() && v["efficiency_note"].is_string(), "{v}");
}

/// The Screenmate's own GPS (0x04F on its internal bus, can3) sends a longitude 2^24 steps low (made-up positions):
/// once the car has its own layout of that frame, a rebuild decodes the stored logs again and the drive is where
/// the car was.
#[test]
fn a_cars_own_layout_of_the_screenmates_gps_frame_is_used_after_a_rebuild() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..5 {
            let (name, log, _) = smo_minute_shifted(i, trip, -16.777216);
            // the GPS frames on the Screenmate's internal bus instead of the chassis bus
            let text = String::from_utf8(lzma_decompress(&log)).unwrap().replace(" can1 04F#", " can3 04F#");
            let mut xz = Vec::new();
            lzma_rs::xz_compress(&mut text.as_bytes(), &mut xz).unwrap();
            let start = T0 + i * 60_000;
            let side = serde_json::json!({
                "format": "canbridge-candump-xz/1", "start_wall_ms": start, "end_wall_ms": start + 60_000,
                "closed_because": "rotate",
                "bus": { "can0": "vehicle", "can1": "chassis", "can3": "screenmate-internal" },
            });
            upload(&k, &name, &xz).await;
            upload(&k, &format!("{name}.json"), &serde_json::to_vec(&side).unwrap()).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let lons = |k: &Kit| -> Vec<f64> {
            let d = &drives(k, car)[0];
            let t = query::drives::track(&k.engine, car, d.id.parse().unwrap()).unwrap();
            t.stretches.iter().flatten().map(|p| p.lon).collect()
        };
        assert!(lons(&k).iter().all(|l| (l - LON).abs() > 10.0), "read with the DBC's layout: far west");

        let layout: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        let job = k.engine.set_gps_layout(car, Some(layout)).unwrap();
        assert!(job.is_some(), "a change rebuilds the car");
        k.engine.idle().await;
        while k.engine.job(job.as_ref().unwrap().id).is_some_and(|j| j.status == engine::JobStatus::Running) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        k.engine.idle().await;
        assert_eq!(k.engine.gps_layout(car).unwrap(), Some(layout));
        let after = lons(&k);
        assert!(!after.is_empty() && after.iter().all(|l| (l - LON).abs() < 0.5), "{after:?}");
        assert!(k.engine.set_gps_layout(car, Some(layout)).unwrap().is_none(), "the same layout again: nothing to do");
    });
}

/// Minute `i` of the trip with its GPS frames on the Screenmate's internal bus (can3), its longitude 2^24 steps low.
async fn send_internal_gps(k: &Kit, i: u64, trip: Trip) {
    let (name, log, _) = smo_minute_shifted(i, trip, -16.777216);
    let text = String::from_utf8(lzma_decompress(&log)).unwrap().replace(" can1 04F#", " can3 04F#");
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut text.as_bytes(), &mut xz).unwrap();
    let start = T0 + i * 60_000;
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1", "start_wall_ms": start, "end_wall_ms": start + 60_000,
        "closed_because": "rotate",
        "bus": { "can0": "vehicle", "can1": "chassis", "can3": "screenmate-internal" },
    });
    upload(k, &name, &xz).await;
    upload(k, &format!("{name}.json"), &serde_json::to_vec(&side).unwrap()).await;
}

/// Saves the car's source order (as its settings page does).
fn set_order(k: &Kit, car: u32, order: &[&str]) {
    let now = serde_json::to_value(tokio::task::block_in_place(|| query::fleet::car_settings(&k.engine, car)).unwrap())
        .unwrap();
    let mut body = serde_json::Map::new();
    body.insert("version".into(), now["version"].clone());
    body.insert("source_order".into(), serde_json::json!(order));
    query::fleet::patch_settings(&k.engine, car, &body).unwrap();
}

/// Waits for a rebuild job to end.
async fn job_done(k: &Kit, id: u64) -> engine::Job {
    for _ in 0..3000 {
        k.engine.idle().await;
        let j = k.engine.job(id).unwrap();
        if j.status != engine::JobStatus::Running {
            return j;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the job did not end");
}

/// Everything a car's history reads as, for comparing two builds of it: its drives and charges whole (positions,
/// distances, energies, sources, ids), its states, and the SMO samples stored.
fn history(k: &Kit, car: u32) -> serde_json::Value {
    let ds = query::drives::drives(&k.engine, car, &Default::default(), &Paging::default()).unwrap().body.items;
    let tracks: Vec<serde_json::Value> = ds
        .iter()
        .map(|d| serde_json::to_value(query::drives::track(&k.engine, car, d.id.parse().unwrap()).unwrap()).unwrap())
        .collect();
    let cs = query::charges::charges(&k.engine, &[car], &Default::default(), &Paging::default()).unwrap().items;
    let states = query::timeline::states(&k.engine, car, &Period::all(), &Paging::first(500)).unwrap().body.items;
    let smo = k.db.read_points::<Sample>(car, model::Stream::Smo, 0, u64::MAX).unwrap();
    serde_json::json!({
        "drives": serde_json::to_value(&ds).unwrap(),
        "tracks": tracks,
        "charges": serde_json::to_value(&cs).unwrap(),
        "states": serde_json::to_value(&states).unwrap(),
        "smo": serde_json::to_value(&smo).unwrap(),
    })
}

/// A GPS layout change reads the positions again of only the logs whose positions came from the Screenmate's own
/// GPS frames: the other logs are not decoded again, and the history comes out exactly as a whole rebuild of the
/// car makes it.
#[test]
fn a_gps_layout_change_rebuilds_positions_only() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        // two minutes with the car's own GPS frames (chassis bus), three with the Screenmate's (internal bus)
        for i in 0..2 {
            send_smo(&k, i, trip).await;
        }
        for i in 2..5 {
            send_internal_gps(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let decoded = k.engine.stats().logs_decoded;
        assert_eq!(decoded, 5);

        let layout: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        let job = k.engine.set_gps_layout(car, Some(layout)).unwrap().unwrap();
        assert_eq!((job.kind.as_str(), job.causes[0].code.as_str()), ("positions", "gps_layout"), "{job:?}");
        let done = job_done(&k, job.id).await;
        assert_eq!(done.status, engine::JobStatus::Done, "{done:?}");
        assert_eq!((done.done, done.total), (3, 3), "only the three logs with the Screenmate's GPS: {done:?}");
        assert_eq!(k.engine.stats().logs_decoded - decoded, 3, "the other two were not decoded again");
        assert!(!k.engine.rebuild_pending(car));
        let narrow = history(&k, car);
        let lons: Vec<f64> = narrow["smo"].as_array().unwrap().iter().filter_map(|p| p["lon"].as_f64()).collect();
        assert!(!lons.is_empty() && lons.iter().all(|l| (l - LON).abs() < 0.5), "{lons:?}");

        // the same as a whole rebuild of the car makes it
        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        assert_eq!(job_done(&k, whole.id).await.done, 5);
        assert_eq!(history(&k, car), narrow, "the narrow rebuild gives the whole rebuild's history");

        // a second change: the logs are known now, none is read just to tell
        let decoded = k.engine.stats().logs_decoded;
        let job = k.engine.set_gps_layout(car, None).unwrap().unwrap();
        assert_eq!(job_done(&k, job.id).await.done, 3);
        assert_eq!(k.engine.stats().logs_decoded - decoded, 3);
        let runs = k.engine.rebuild_history().unwrap();
        assert_eq!(runs.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["positions", "car", "positions"]);
        assert_eq!(runs[0].causes[0].code, "gps_layout");
    });
}

/// Logs that pile up in the car's lane while it works go newest first, a hold of the car each when their work takes
/// a while, each hold's window built before the next log: the drive they make together still gets the id the logs
/// worked on in the order they came give it (the one of its start, as a whole rebuild makes it), not the one of the
/// piece of it the newest log's window built first.
#[test]
fn logs_worked_newest_first_give_a_drive_the_id_of_the_order_they_came_in() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        // each log's work holds the car past the lane's budget (250 ms): one log per hold
        k.engine.lane_log_pause_for_tests(300);
        for i in 0..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        k.engine.lane_log_pause_for_tests(0);
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        assert_eq!(k.engine.stats().logs_decoded, 5);
        let ds = drives(&k, car);
        assert_eq!(ds.len(), 1, "one drive: {ds:?}");
        let start_s = (T0 + trip.a * 1000) / 1000;
        assert_eq!(ds[0].id, ((u64::from(car) << 32) | start_s).to_string(), "the id of the drive's start");
        let live = history(&k, car);

        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        assert_eq!(job_done(&k, whole.id).await.done, 5);
        assert_eq!(history(&k, car), live, "a whole rebuild gives the same history, ids included");
    });
}

/// Logs of a drive's start that come after the rest of it (late, not merely worked on later) still leave the drive
/// the id it had, whatever the holds the lane works on them in.
#[test]
fn logs_that_come_late_leave_a_drive_the_id_it_had() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 2..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let before = drives(&k, car);
        assert_eq!(before.len(), 1, "{before:?}");
        k.engine.lane_log_pause_for_tests(300);
        for i in 0..2 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        k.engine.lane_log_pause_for_tests(0);
        let after = drives(&k, car);
        assert_eq!(after.len(), 1, "{after:?}");
        assert_eq!(after[0].id, before[0].id, "the drive keeps its id");
        assert!(after[0].distance_km > before[0].distance_km, "the late logs are in it: {after:?}");
        assert_ne!(after[0].id, start_id(car, trip), "the id of its first piece, not of its start");
        assert_eq!(k.engine.unsettled_for_tests(car).unwrap(), vec![], "no row waits for a log");

        // a whole rebuild of the car gives the drive made again the id it had, so what points at it stays with it
        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        assert_eq!(job_done(&k, whole.id).await.done, 5);
        let rebuilt = drives(&k, car);
        assert_eq!(rebuilt.len(), 1, "{rebuilt:?}");
        assert_eq!(rebuilt[0].id, before[0].id, "a whole rebuild keeps the drive's id");
    });
}

/// The id the drive of `trip` gets when it is first made whole: the one of its start.
fn start_id(car: u32, trip: Trip) -> String {
    let start_s = (T0 + trip.a * 1000) / 1000;
    ((u64::from(car) << 32) | start_s).to_string()
}

/// Sends minute 0, then, while the car's lane works on it (each log's work holding the car past the lane's budget:
/// one log per hold), the minutes `then` in that order: they wait together, and the lane works on them newest first,
/// a hold each, whatever their order of coming. `hook` is told of each of the lane's holds, as one set with
/// [`Engine::lane_hold_hook_for_tests`] is; minute 0's hold ends only once the minutes are all in the lane, however
/// slow the machine. The car.
async fn send_while_the_lane_works(k: &Kit, trip: Trip, then: &[u64], hook: Option<engine::CarHook>) -> u32 {
    send_while_the_lane_works_from(k, T0, trip, then, hook).await
}

/// [`send_while_the_lane_works`] of a trip whose seconds count from `t0` (ms, [`smo_minute_from`]).
async fn send_while_the_lane_works_from(
    k: &Kit,
    t0: u64,
    trip: Trip,
    then: &[u64],
    hook: Option<engine::CarHook>,
) -> u32 {
    let then: Vec<Log> = then.iter().map(|&i| smo_minute_from(t0, i, trip)).collect();
    logs_while_the_lane_works(k, &smo_minute_from(t0, 0, trip), &then, hook).await
}

/// Sends `first`, then, while the car's lane works on it (each log's work holding the car past the lane's budget: one
/// log per hold), the logs `then` in that order: they wait together, and the lane works on the fresh ones newest
/// first, a hold each, whatever their order of coming. `hook` is told of each of the lane's holds, as one set with
/// [`Engine::lane_hold_hook_for_tests`] is; `first`'s hold ends only once the logs are all in the lane, however slow
/// the machine. The car.
async fn logs_while_the_lane_works(k: &Kit, first: &Log, then: &[Log], hook: Option<engine::CarHook>) -> u32 {
    // (the lane's first hold, `first`'s, waits at its end, the car held, until the logs are in the lane; every hold is
    // then told to `hook`)
    let (sent, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(Some(wait));
    k.engine.lane_hold_hook_for_tests(Some(Arc::new(move |car: u32| {
        let held = wait.lock().unwrap().take();
        if let Some(rx) = held {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(60));
        }
        if let Some(h) = &hook {
            h(car);
        }
    })));
    k.engine.lane_log_pause_for_tests(1500);
    let base = k.engine.stats().logs_decoded;
    send_log(k, first).await;
    // (the lane's hold of `first` under way: decoded, the car held)
    decoded_at_least(k, base + 1).await;
    k.engine.lane_order_keep_for_tests(true);
    for log in then {
        send_log(k, log).await;
    }
    for log in then {
        handed_to_the_lane(k, &log.0).await;
    }
    k.engine.lane_order_keep_for_tests(false);
    assert_eq!(k.engine.stats().logs_decoded, base + 1, "the logs came while the lane worked on the first");
    // (the first hold ends)
    drop(sent);
    k.db.car_for_key(KEY).unwrap().unwrap()
}

/// A hook that counts the lane's holds and calls `at_second` after the second (the hold of the newest of the minutes
/// that waited together, [`send_while_the_lane_works`]).
fn on_second_hold(at_second: impl Fn() + Send + Sync + 'static) -> engine::CarHook {
    on_hold(2, at_second)
}

/// A hook that counts its calls (the lane's holds, or the logs it works on) and calls `at` at call number `n`.
fn on_hold(n: u32, at: impl Fn() + Send + Sync + 'static) -> engine::CarHook {
    let holds = Arc::new(std::sync::atomic::AtomicU32::new(0));
    Arc::new(move |_| {
        if holds.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == n {
            at();
        }
    })
}

/// The drive of minutes 1 and 2 (minute 0 has none), its history as a whole rebuild of the car makes it, ids
/// included, and no row noted unsettled.
async fn the_drive_as_a_whole_rebuild_makes_it(k: &Kit, car: u32, trip: Trip) {
    the_drive_from_as_a_whole_rebuild_makes_it(k, car, T0, trip, 3).await;
}

/// [`the_drive_as_a_whole_rebuild_makes_it`] of a trip whose seconds count from `t0` (ms, [`smo_minute_from`]), the
/// car's history made of `logs` logs.
async fn the_drive_from_as_a_whole_rebuild_makes_it(k: &Kit, car: u32, t0: u64, trip: Trip, logs: u64) {
    let ds = drives(k, car);
    assert_eq!(ds.len(), 1, "one drive: {ds:?}");
    let start = ((u64::from(car) << 32) | ((t0 + trip.a * 1000) / 1000)).to_string();
    assert_eq!(ds[0].id, start, "the id of the drive's start, as one hold of all its minutes gives it");
    assert_eq!(k.engine.unsettled_for_tests(car).unwrap(), vec![], "no row waits for a log");
    let live = history(k, car);
    let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
    assert_eq!(job_done(k, whole.id).await.done, logs);
    assert_eq!(history(k, car), live, "a whole rebuild gives the same history, ids included");
}

/// The clock less `back_ms`, to the second (ms).
fn clock_less(back_ms: u64) -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    (now - back_ms) / 1000 * 1000
}

/// Holds the car's lock until the sender returned is dropped and the thread joined; returns once the lock is held.
fn hold_car(e: &Engine, car: u32) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (held, is_held) = std::sync::mpsc::channel::<()>();
    let e = e.clone();
    let thread = std::thread::spawn(move || {
        e.hold_car_lock_while_for_tests(car, move || {
            held.send(()).unwrap();
            let _ = wait.recv();
        });
    });
    tokio::task::block_in_place(|| is_held.recv()).expect("the car's lock was never held");
    (go, thread)
}

/// Waits until the engine decoded `n` logs and the car's lane is done.
async fn lane_done(k: &Kit, car: u32, n: u64) {
    for _ in 0..6000 {
        if k.engine.stats().logs_decoded >= n && !k.engine.lane_busy_for_tests(car) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the lane did not decode {n} logs: {}", k.engine.stats().logs_decoded);
}

/// A drive's minutes 1 to 8 wait in the car's lane, none of them worked on, when the server stops; 1 to 4 began over
/// five minutes before the next start, 5 to 8 within them. The start hands the lane 5 to 8 before its look at the car
/// (held here): the lane builds a piece of the drive from them while 1 to 4, which the look works on later, wait. The
/// piece waits for them as for the lane's live logs, and the drive gets the id of its start, as with no stop (and as a
/// whole rebuild gives it): never the one of where the five minutes before the start fell.
#[test]
fn a_drive_whose_new_logs_a_start_hands_its_lane_before_the_look_gets_the_id_of_its_start() {
    rt().block_on(async {
        let k = kit();
        // (the car, from a log long before)
        send_smo(&k, 0, Trip { a: 70, b: 250 }).await;
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        // (minute 4 began five minutes before now, 5 four: a start within a minute hands the lane 5 to 8 alone)
        let t0 = clock_less(9 * 60_000);
        let trip = Trip { a: 70, b: 510 };
        // (the car held: its lane takes none of the minutes, and the stop then takes them out of it)
        let (go, thread) = hold_car(&k.engine, car);
        for i in 1..=8 {
            send_smo_from(&k, t0, i, trip).await;
        }
        k.engine.stop_writers_quietly(std::time::Duration::ZERO);
        drop(go);
        tokio::task::block_in_place(|| thread.join().unwrap());
        assert!(k.engine.stop_writers(std::time::Duration::from_secs(60)), "the lane ended");
        assert_eq!(k.engine.stats().logs_decoded, 1, "the stop left minutes 1 to 8 in the lane");

        let k = restarted_with(k, true);
        lane_done(&k, car, 4).await;
        assert_eq!(k.engine.stats().logs_decoded, 4, "the start handed the lane minutes 5 to 8 alone");
        k.engine.look_pass_hold_for_tests(false);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().logs_decoded, 8);
        the_drive_from_as_a_whole_rebuild_makes_it(&k, car, t0, trip, 9).await;
    });
}

/// The lane worked on minutes 4 and 3 of a drive, newest first, when the server stopped: their piece waits for minutes
/// 1 and 2, kept with the car's records. Minute 1 began over five minutes before the next start, 2 within them: the start
/// hands the lane minute 2 before its look at the car (held here), and the piece gives way to it. The new piece still
/// waits for minute 1, which the look works on later, and the drive gets the id of its start, as with no stop.
#[test]
fn a_piece_that_gives_way_to_a_log_a_start_hands_its_lane_before_the_look_still_waits_for_the_older_one() {
    rt().block_on(async {
        let k = kit();
        // (minute 1 began five minutes before now, 2 four: a start within a minute hands the lane 2 alone)
        let t0 = clock_less(6 * 60_000);
        let trip = Trip { a: 70, b: 250 };
        let e = k.engine.clone();
        let hook = on_hold(3, move || e.stopping());
        let car = send_while_the_lane_works_from(&k, t0, trip, &[1, 2, 3, 4], Some(hook)).await;
        stopping_seen(&k).await;
        assert!(k.engine.stop_writers(std::time::Duration::from_secs(60)), "the lane ended");
        k.engine.lane_hold_hook_for_tests(None);
        assert_eq!(k.engine.stats().logs_decoded, 3, "minutes 1 and 2 were not begun");
        let (one, _, _) = smo_minute_from(t0, 1, trip);
        let (two, _, _) = smo_minute_from(t0, 2, trip);
        let noted = k.engine.unsettled_for_tests(car).unwrap();
        assert_eq!(noted.len(), 1, "the piece of minutes 3 and 4 waits: {noted:?}");
        assert_eq!(noted[0].1, vec![one.clone(), two], "{noted:?}");

        let k = restarted_with(k, true);
        lane_done(&k, car, 1).await;
        assert_eq!(k.engine.stats().logs_decoded, 1, "the start handed the lane minute 2 alone");
        let noted = k.engine.unsettled_for_tests(car).unwrap();
        assert_eq!(noted.len(), 1, "the new piece waits for minute 1: {noted:?}");
        assert_eq!(noted[0].1, vec![one], "{noted:?}");
        k.engine.look_pass_hold_for_tests(false);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().logs_decoded, 2);
        the_drive_from_as_a_whole_rebuild_makes_it(&k, car, t0, trip, 5).await;
    });
}

/// Minute 2 of a drive comes, then minute 1, while the lane is busy: worked on newest first, a hold each, minute 2's
/// window builds a piece of the drive before minute 1 is worked on. That piece waited for minute 1 (it came before
/// the piece was made and began before it): the drive gets the id one hold of both gives it, its start's, whatever
/// their order of coming.
#[test]
fn logs_that_come_out_of_order_while_the_lane_works_give_a_drive_the_id_of_its_start() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        let car = send_while_the_lane_works(&k, trip, &[2, 1], None).await;
        k.engine.idle().await;
        k.engine.lane_log_pause_for_tests(0);
        assert_eq!(k.engine.stats().logs_decoded, 3);
        the_drive_as_a_whole_rebuild_makes_it(&k, car, trip).await;
    });
}

/// The engine stops after minute 2's hold built a piece of the drive, before minute 1 (which waited for the lane) is
/// begun: the piece's wait for minute 1 is kept with the car's records, and the next start's look, which works on
/// minute 1, gives the drive the id it would have had with no stop.
#[test]
fn logs_that_come_while_the_lane_works_give_a_drive_the_id_of_its_start_across_a_restart() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        let e = k.engine.clone();
        let car = send_while_the_lane_works(&k, trip, &[1, 2], Some(on_second_hold(move || e.stopping()))).await;
        stopping_seen(&k).await;
        assert!(k.engine.stop_writers(std::time::Duration::from_secs(60)), "the lane ended");
        k.engine.lane_hold_hook_for_tests(None);
        assert_eq!(k.engine.stats().logs_decoded, 2, "minute 1 was not begun");
        let (one, _, _) = smo_minute(1, trip);
        let noted = k.engine.unsettled_for_tests(car).unwrap();
        assert_eq!(noted.len(), 1, "minute 2's piece waits for minute 1: {noted:?}");
        assert_eq!(noted[0].1, vec![one], "{noted:?}");
        assert_eq!(drives(&k, car).len(), 1);

        let k = restarted(k);
        k.engine.idle().await;
        the_drive_as_a_whole_rebuild_makes_it(&k, car, trip).await;
    });
}

/// Minute 1's hold fails to rebuild its windows after minute 2's hold built a piece of the drive: the windows stay
/// noted, and the lane's rebuild of them a little later still keeps no id of the piece.
#[test]
fn logs_that_come_while_the_lane_works_give_a_drive_the_id_of_its_start_after_a_failed_rebuild() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        let e = k.engine.clone();
        let hook = on_second_hold(move || e.lane_rebuild_fail_once_for_tests());
        let car = send_while_the_lane_works(&k, trip, &[1, 2], Some(hook)).await;
        k.engine.idle().await;
        k.engine.lane_hold_hook_for_tests(None);
        k.engine.lane_log_pause_for_tests(0);
        assert_eq!(k.engine.stats().logs_decoded, 3);
        the_drive_as_a_whole_rebuild_makes_it(&k, car, trip).await;
    });
}

/// Waits until the engine has decoded `n` logs.
async fn decoded_at_least(k: &Kit, n: u64) {
    for _ in 0..6000 {
        if k.engine.stats().logs_decoded >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("{n} logs were not decoded");
}

/// Waits until the engine is stopping ([`Engine::stopping`], called by a test's hook on the lane's thread).
async fn stopping_seen(k: &Kit) {
    for _ in 0..6000 {
        if k.engine.is_stopping() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the engine was not told to stop");
}

/// The engine stops while the lane works on minute 2 (before that hold's windows are rebuilt: the stop leaves them
/// noted), minute 1 not begun: the next start's look rebuilds those windows before it works on minute 1, and the piece
/// of the drive they make waits for minute 1 as one the lane makes does.
#[test]
fn logs_that_come_while_the_lane_works_give_a_drive_the_id_of_its_start_across_a_stop_during_a_log() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        // (the engine stopping once the lane worked on minute 2, its second log (minute 0 its first, then 2 and 1
        // newest first), before that hold's windows are rebuilt)
        let e = k.engine.clone();
        k.engine.lane_log_hook_for_tests(Some(on_hold(2, move || e.stopping())));
        let car = send_while_the_lane_works(&k, trip, &[1, 2], None).await;
        stopping_seen(&k).await;
        assert!(k.engine.stop_writers(std::time::Duration::from_secs(60)), "the lane ended");
        k.engine.lane_log_hook_for_tests(None);
        assert_eq!(k.engine.stats().logs_decoded, 2, "minute 1 was not begun");
        assert_eq!(k.engine.unsettled_for_tests(car).unwrap(), vec![], "minute 2's windows were not rebuilt");

        let k = restarted(k);
        k.engine.idle().await;
        the_drive_as_a_whole_rebuild_makes_it(&k, car, trip).await;
    });
}

/// SMO's log of the minute `m` minutes after T0 of a parked car that says it charges, `to_full_min` minutes to full,
/// closed quiet (the car asleep after it while it charges).
fn smo_says_charging(m: u64, to_full_min: f64) -> (String, Vec<u8>, Vec<u8>) {
    smo_says_charging_closed(m, to_full_min, "quiet")
}

/// [`smo_says_charging`] closed as `closed` says ("rotate": the next minute's log goes on from it).
fn smo_says_charging_closed(m: u64, to_full_min: f64, closed: &str) -> (String, Vec<u8>, Vec<u8>) {
    let start = T0 + m * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        log += &frame(t, &[("DI_gear", 1.0)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", 0.0)]);
        log += &frame(
            t + 2,
            &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", -25.0), ("ChargeHoursRemaining132", to_full_min)],
        );
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 3.0)]);
        if k % 10 == 0 {
            log += &frame(t + 5, &[("SOCUI292", 60.0)]);
            log += &frame(t + 5, &[("UI_Range", 300.0)]);
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", LON), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let name = format!("{KEY}_20260101T{:02}{:02}00Z_{}.log.xz", m / 60, m % 60, m + 1);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": closed,
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

/// Two logs of a charge two and a half hours apart (the car asleep between them, the first one's time to full
/// reaching past the second) wait for the lane together: worked on newest first, a hold each, the later one's window
/// builds a charge of its own, which the earlier one then stretches back two and a half hours. That charge waited for
/// the earlier log (the nearest before it that waited): it gets the id one hold of both gives it, its start's.
#[test]
fn a_charge_an_older_waiting_log_moves_back_hours_gets_the_id_of_its_start() {
    rt().block_on(async {
        let k = kit();
        // the charge's logs come while the lane works on minute 0 (each log's work holds the car past the lane's
        // budget: one log per hold)
        let charge = [smo_says_charging(60, 300.0), smo_says_charging(210, 150.0)];
        let car = logs_while_the_lane_works(&k, &smo_minute(0, Trip { a: 0, b: 0 }), &charge, None).await;
        k.engine.idle().await;
        k.engine.lane_hold_hook_for_tests(None);
        k.engine.lane_log_pause_for_tests(0);
        assert_eq!(k.engine.stats().logs_decoded, 3);
        let cs = query::charges::car_charges(&k.engine, car, &Default::default(), &Paging::default()).unwrap().items;
        assert_eq!(cs.len(), 1, "one charge across the quiet: {cs:#?}");
        assert_eq!(k.engine.unsettled_for_tests(car).unwrap(), vec![], "no row waits for a log");
        let live = history(&k, car);
        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        assert_eq!(job_done(&k, whole.id).await.done, 3);
        assert_eq!(history(&k, car), live, "a whole rebuild gives the same history, ids included");
    });
}

/// A log of SMO: its name, the log, its side file.
type Log = (String, Vec<u8>, Vec<u8>);

async fn send_log(k: &Kit, (name, log, side): &Log) {
    upload(k, name, log).await;
    upload(k, &format!("{name}.json"), side).await;
}

/// Waits until the log `name` was handed to its car's lane ([`Engine::lane_order_keep_for_tests`] on).
async fn handed_to_the_lane(k: &Kit, name: &str) {
    for _ in 0..6000 {
        if k.engine.lane_order_for_tests().iter().any(|n| n == name) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("{name} was not handed to the lane");
}

/// SMO's log of a few seconds of the car parked, not charging, the day before T0.
fn smo_parked_the_day_before() -> Log {
    let start = T0 - 86_400_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..50u64 {
        let t = start + 10 + k * 100;
        log += &frame(t, &[("DI_gear", 1.0)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", 0.0)]);
        log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 0.5)]);
        log += &frame(t + 3, &[("BMS_uiChargeStatus", 0.0)]);
        if k % 10 == 0 {
            log += &frame(t + 5, &[("SOCUI292", 70.0)]);
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", LON), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let name = format!("{KEY}_20251231T000000Z_900.log.xz");
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 5_000,
        "closed_because": "rotate",
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

/// Sends minute 0, then, while the lane works on it, `piece`: the lane's next run, a hold of its own, makes a drive
/// or charge of it. With `older`, a log of the day before comes while `piece` is worked on and waits (older than
/// `piece`, not fresh): the row is made while it waits. Once `piece`'s hold rebuilt its windows, before the lane takes
/// its next run, `late` (the row's start, come once the row was made) comes, and the lane works on it (in one hold
/// with the day before's); how that hold ends is `ends`'s. The kit (started again for [`HoldEnds::Stopped`]) and the
/// car.
async fn a_late_log_after_a_piece(kit: Kit, piece: &Log, late: &Log, older: bool, ends: HoldEnds) -> (Kit, u32) {
    let older = older.then(smo_parked_the_day_before);
    let (kit, car, _) = a_late_log_after_a_piece_with(kit, &[], piece, late, older.as_ref(), ends).await;
    (kit, car)
}

/// [`a_late_log_after_a_piece`], the logs `before` worked on first, and `older` the log that waits while `piece` is
/// worked on. Also how many pieces of noted windows ([`Engine::noted_spans_for_tests`]: windows left to the lane's
/// slices) were built once `late` came (none counted after a stop).
async fn a_late_log_after_a_piece_with(
    kit: Kit,
    before: &[Log],
    piece: &Log,
    late: &Log,
    older: Option<&Log>,
    ends: HoldEnds,
) -> (Kit, u32, u64) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let k = &kit;
    for log in before {
        send_log(k, log).await;
    }
    k.engine.idle().await;
    let base = k.engine.stats().logs_decoded;
    k.engine.lane_order_keep_for_tests(true);
    let (at_second, go) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (at, gone) = (at_second.clone(), go.clone());
    // (the car held after `piece`'s hold until `late` is in the lane: the next run takes it)
    k.engine.lane_hold_hook_for_tests(Some(on_second_hold(move || {
        at.store(true, Ordering::SeqCst);
        for _ in 0..6000 {
            if gone.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    })));
    k.engine.lane_log_pause_for_tests(1500);
    send_smo(k, 0, Trip { a: 0, b: 0 }).await;
    decoded_at_least(k, base + 1).await;
    send_log(k, piece).await;
    decoded_at_least(k, base + 2).await;
    if let Some(older) = older {
        send_log(k, older).await;
        handed_to_the_lane(k, &older.0).await;
        assert_eq!(k.engine.stats().logs_decoded, base + 2, "the older log came while the lane worked on the piece");
    }
    for _ in 0..6000 {
        if at_second.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(at_second.load(Ordering::SeqCst), "the piece's hold ended");
    k.engine.lane_log_pause_for_tests(0);
    // (the next run's logs, `older`'s and `late`'s, worked on in one hold however slow the machine: the hold is not cut
    // at the lane's budget)
    k.engine.lane_hold_budget_for_tests(60_000);
    send_log(k, late).await;
    handed_to_the_lane(k, &late.0).await;
    if ends == HoldEnds::Failed {
        k.engine.lane_rebuild_fail_once_for_tests();
    }
    // (stopped: the engine stops once the hold's last log is worked on, before its windows are rebuilt)
    if ends == HoldEnds::Stopped {
        let e = k.engine.clone();
        let last = if older.is_some() { 2 } else { 1 };
        k.engine.lane_log_hook_for_tests(Some(on_hold(last, move || e.stopping())));
    }
    let pieces = k.engine.noted_spans_for_tests();
    go.store(true, Ordering::SeqCst);
    let decoded = base + if older.is_some() { 4 } else { 3 };
    let car = k.db.car_for_key(KEY).unwrap().unwrap();
    let (kit, pieces) = if ends == HoldEnds::Stopped {
        decoded_at_least(k, decoded).await;
        stopping_seen(k).await;
        assert!(k.engine.stop_writers(std::time::Duration::from_secs(60)));
        k.engine.lane_hold_hook_for_tests(None);
        k.engine.lane_log_hook_for_tests(None);
        k.engine.lane_hold_budget_for_tests(0);
        let kit = restarted(kit);
        kit.engine.idle().await;
        assert!(kit.engine.noted_spans_for_tests() > 0, "the stop left the hold's windows to the next start's look");
        (kit, 0)
    } else {
        k.engine.idle().await;
        k.engine.lane_hold_hook_for_tests(None);
        k.engine.lane_hold_budget_for_tests(0);
        assert_eq!(k.engine.stats().logs_decoded, decoded);
        let pieces = k.engine.noted_spans_for_tests() - pieces;
        (kit, pieces)
    };
    assert_eq!(kit.engine.unsettled_for_tests(car).unwrap(), vec![], "no row waits for a log");
    (kit, car, pieces)
}

/// How the hold that works on the late log ends ([`a_late_log_after_a_piece`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HoldEnds {
    /// Its windows rebuilt.
    Rebuilt,
    /// Its rebuild failing (the lane's retry rebuilds its windows).
    Failed,
    /// The engine stopping after its logs, before its windows are rebuilt (the next start's look rebuilds them).
    Stopped,
}

/// The drive of minutes 3 and 2 when minute 3 makes it and minute 2 comes late ([`a_late_log_after_a_piece`]): the
/// car and the drive's id.
async fn a_drive_and_a_late_log(older: bool) -> (u32, String) {
    let trip = Trip { a: 70, b: 250 };
    let (k, car) =
        a_late_log_after_a_piece(kit(), &smo_minute(3, trip), &smo_minute(2, trip), older, HoldEnds::Rebuilt).await;
    let ds = drives(&k, car);
    assert_eq!(ds.len(), 1, "one drive: {ds:?}");
    assert!(ds[0].start_ms < T0 + 180_000, "minute 2 is in it: {ds:?}");
    (car, ds[0].id.clone())
}

/// A drive made from minute 3 while a log of the day before waits, then minute 2 (its start) late: worked on in one
/// hold with the day before's log, which cannot move the drive, it leaves the drive the id it had (its first piece's),
/// as with no older log waiting.
#[test]
fn a_late_log_worked_beside_an_older_waiting_one_leaves_a_drive_the_id_it_had() {
    rt().block_on(async {
        let (car, beside) = a_drive_and_a_late_log(true).await;
        let (_, alone) = a_drive_and_a_late_log(false).await;
        assert_eq!(beside, alone, "the id the drive has with no older log waiting");
        let piece = Trip { a: 181, b: 250 };
        assert_eq!(beside, start_id(car, piece), "minute 3's piece's id, made first");
    });
}

/// The charge of 01:04 and 01:05 when the log of 01:05 makes it and the one of 01:04 comes late
/// ([`a_late_log_after_a_piece`], its hold ending as `ends`): the car and the charge's id.
async fn a_charge_and_a_late_log(older: bool, ends: HoldEnds) -> (u32, String) {
    let (piece, late) = (smo_says_charging(65, 300.0), smo_says_charging_closed(64, 300.0, "rotate"));
    let (k, car) = a_late_log_after_a_piece(kit(), &piece, &late, older, ends).await;
    let cs = query::charges::car_charges(&k.engine, car, &Default::default(), &Paging::default()).unwrap().items;
    assert_eq!(cs.len(), 1, "one charge: {cs:#?}");
    assert!(cs[0].start_ms < T0 + 65 * 60_000, "the log of 01:04 is in it: {cs:#?}");
    (car, cs[0].id.to_string())
}

/// A charge made from the log of 01:05 while a log of the day before waits, then the one of 01:04 (its start) late:
/// worked on in one hold with the day before's log, which does not move the charge (though a charge may be carried
/// back hours, [`a_charge_an_older_waiting_log_moves_back_hours_gets_the_id_of_its_start`]), it leaves the charge the
/// id it had, as with no older log waiting.
#[test]
fn a_late_log_worked_beside_an_older_waiting_one_leaves_a_charge_the_id_it_had() {
    rt().block_on(async {
        let (car, beside) = a_charge_and_a_late_log(true, HoldEnds::Rebuilt).await;
        let (_, alone) = a_charge_and_a_late_log(false, HoldEnds::Rebuilt).await;
        assert_eq!(beside, alone, "the id the charge has with no older log waiting");
        let piece = (u64::from(car) << 32) | ((T0 + 65 * 60_000) / 1000 + 1);
        assert_eq!(beside, piece.to_string(), "the 01:05 piece's id, made first");
    });
}

/// [`a_late_log_worked_beside_an_older_waiting_one_leaves_a_charge_the_id_it_had`], the hold of the two logs failing
/// to rebuild its windows: the lane's retry rebuilds them as one window, as the hold would have (the day before's
/// window ends at the charge's start, yet holds the late log's data of it: built alone, it would cut the charge there
/// and the late log's window would join the pieces under the new piece's id).
#[test]
fn a_late_log_worked_beside_an_older_waiting_one_leaves_a_charge_the_id_it_had_after_a_failed_rebuild() {
    rt().block_on(async {
        let (car, id) = a_charge_and_a_late_log(true, HoldEnds::Failed).await;
        let piece = (u64::from(car) << 32) | ((T0 + 65 * 60_000) / 1000 + 1);
        assert_eq!(id, piece.to_string(), "the 01:05 piece's id, made first");
    });
}

/// [`a_late_log_worked_beside_an_older_waiting_one_leaves_a_charge_the_id_it_had`], the engine stopping after the hold's
/// logs, before its windows are rebuilt: the next start's look rebuilds them as one window, as the hold would have.
#[test]
fn a_late_log_worked_beside_an_older_waiting_one_leaves_a_charge_the_id_it_had_across_a_stop() {
    rt().block_on(async {
        let (car, id) = a_charge_and_a_late_log(true, HoldEnds::Stopped).await;
        let piece = (u64::from(car) << 32) | ((T0 + 65 * 60_000) / 1000 + 1);
        assert_eq!(id, piece.to_string(), "the 01:05 piece's id, made first");
    });
}

/// SMO's log of the minute from `start` (ms), the car parked, charging (`to_full_min` minutes to full) or not, closed
/// as `closed` says; named by its time.
fn smo_minute_at(start: u64, to_full_min: Option<f64>, closed: &str) -> Log {
    let mut log = String::from("# canbridge v1 app=test\n");
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        log += &frame(t, &[("DI_gear", 1.0)]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", 0.0)]);
        match to_full_min {
            Some(m) => {
                log += &frame(
                    t + 2,
                    &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", -25.0), ("ChargeHoursRemaining132", m)],
                );
            }
            None => log += &frame(t + 2, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 0.5)]),
        }
        log += &frame(t + 3, &[("BMS_uiChargeStatus", if to_full_min.is_some() { 3.0 } else { 0.0 })]);
        if k % 10 == 0 {
            log += &frame(t + 5, &[("SOCUI292", 60.0)]);
            log += &frame(t + 5, &[("UI_Range", 300.0)]);
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", LON), ("GPSAccuracy04F", 5.0)]);
        }
    }
    let at = chrono::DateTime::from_timestamp_millis(start as i64).unwrap();
    let name = format!("{KEY}_{}Z_{}.log.xz", at.format("%Y%m%dT%H%M%S"), (start - T0) / 60_000 + 1_000);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut log.as_bytes(), &mut xz).unwrap();
    let side = serde_json::json!({
        "format": "canbridge-candump-xz/1",
        "start_wall_ms": start,
        "end_wall_ms": start + 60_000,
        "closed_because": closed,
    });
    (name, xz, serde_json::to_vec(&side).unwrap())
}

/// The time `h`:`m` of the day `d` after T0's (ms).
fn at_hm(d: u64, h: u64, m: u64) -> u64 {
    T0 + d * 86_400_000 + (h * 60 + m) * 60_000
}

/// A charge at a night's end (made up): the car parked at 09:00 and 18:29 the first day (its log of 18:30 waiting
/// while the charge is made), again at 19:04, then a night with no log until the charge's log of 01:30, which makes a
/// piece of it while the log of 18:30 waits; the log of 01:29, the charge's start, comes late and is worked on in one
/// hold with the one of 18:30 ([`a_late_log_after_a_piece_with`]). The window of 18:30 runs from 09:01 to the
/// charge's stored start, and holds the late log; with `later`, a log at 16:00 the next day, so the late log's window
/// runs on to it, and the two windows together hold more than a slice and its guard (31 h): the hold leaves them to
/// the lane's slices. The car, the charge's id, and how many noted pieces were built once the late log came.
async fn a_charge_at_a_nights_end_and_a_late_log(later: bool) -> (u32, String, u64) {
    let mut before = vec![
        smo_minute_at(at_hm(0, 9, 0), None, "rotate"),
        smo_minute_at(at_hm(0, 18, 29), None, "rotate"),
        smo_minute_at(at_hm(0, 19, 4), None, "rotate"),
    ];
    if later {
        before.push(smo_minute_at(at_hm(1, 16, 0), None, "rotate"));
    }
    let older = smo_minute_at(at_hm(0, 18, 30), None, "rotate");
    let piece = smo_minute_at(at_hm(1, 1, 30), Some(300.0), "rotate");
    let late = smo_minute_at(at_hm(1, 1, 29), Some(300.0), "rotate");
    let (k, car, pieces) =
        a_late_log_after_a_piece_with(kit(), &before, &piece, &late, Some(&older), HoldEnds::Rebuilt).await;
    let cs = query::charges::car_charges(&k.engine, car, &Default::default(), &Paging::default()).unwrap().items;
    assert_eq!(cs.len(), 1, "one charge: {cs:#?}");
    assert!(cs[0].start_ms < at_hm(1, 1, 30), "the log of 01:29 is in it: {cs:#?}");
    (car, cs[0].id.to_string(), pieces)
}

/// [`a_charge_at_a_nights_end_and_a_late_log`]: with data on to 16:00 the next day, the window of the log of 18:30 and
/// the late log's together are longer than a slice, built by the lane's slices as one, never the window of 18:30 alone
/// (which ends at the charge's stored start and would cut the charge there, the late log's window then joining the
/// pieces under the new piece's id): the charge keeps the id it had, as with less data around (the two windows short
/// together, built under the hold).
#[test]
fn a_late_log_whose_window_and_an_older_one_s_are_long_together_leaves_a_charge_the_id_it_had() {
    rt().block_on(async {
        let (car, long, pieces) = a_charge_at_a_nights_end_and_a_late_log(true).await;
        assert!(pieces > 0, "the hold left the long window to the lane's slices");
        let (_, short, _) = a_charge_at_a_nights_end_and_a_late_log(false).await;
        assert_eq!(long, short, "the id the charge has with less data around");
        let piece = (u64::from(car) << 32) | (at_hm(1, 1, 30) / 1000 + 1);
        assert_eq!(long, piece.to_string(), "the 01:30 piece's id, made first");
    });
}

/// The server started again on the kit's folders (nothing kept in memory from before).
fn restarted(k: Kit) -> Kit {
    restarted_with(k, false)
}

/// [`restarted`], the look at every car held after the start's hand-off of the cars' new logs when `look_held`
/// ([`Engine::look_pass_hold_for_tests`]).
fn restarted_with(k: Kit, look_held: bool) -> Kit {
    let Kit { _dir, store, judge, engine, db, vault } = k;
    drop((engine, db));
    let db = db::Db::open(&_dir.path().join("data"), vault.clone(), db::Options::default()).unwrap();
    let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 200, ..Options::default() };
    let engine = Engine::new(db.clone(), store.clone(), opts);
    engine.look_pass_hold_for_tests(look_held);
    engine.start().unwrap();
    Kit { _dir, store, judge, engine, db, vault }
}

/// A GPS layout change that holds a day's Now writes it under the car's Now lock, as every other change of the Now:
/// the live fast path, which takes that lock alone, cannot merge onto the older stored Now between the held Now being
/// taken out and stored and have its newer write win over the day's.
#[test]
fn a_gps_layout_change_writes_the_days_now_under_the_now_lock() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..2 {
            send_smo(&k, i, trip).await;
        }
        for i in 2..5 {
            send_internal_gps(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let writes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let unlocked = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (w, u) = (writes.clone(), unlocked.clone());
        k.engine.now_write_hook_set(Some(Arc::new(move |e: &Engine, c: u32| {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if !e.now_lock_held_for_tests(c) {
                u.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        })));
        let layout: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        let job = k.engine.set_gps_layout(car, Some(layout)).unwrap().unwrap();
        let done = job_done(&k, job.id).await;
        assert_eq!(done.status, engine::JobStatus::Done, "{done:?}");
        assert!(writes.load(std::sync::atomic::Ordering::SeqCst) > 0, "the day's held Now was not written");
        assert_eq!(unlocked.load(std::sync::atomic::Ordering::SeqCst), 0, "written without the Now lock");
        // (a page or a send reading the Now holds it for a moment)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while k.engine.now_lock_held_for_tests(car) {
            assert!(std::time::Instant::now() < until, "the Now lock is let go after the write");
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    });
}

/// Saves in a row (a GPS layout set three times, the car's source order twice) are one rebuild of the car, and the
/// same setting saved again while that one runs is one more after it, never one per save.
#[test]
fn repeated_settings_saves_give_one_coalesced_rebuild() {
    rt().block_on(async {
        // a settle wide enough that a slow machine never starts the job between two saves
        let k = kit_settling(5_000);
        let trip = Trip { a: 70, b: 250 };
        for i in 0..3 {
            send_internal_gps(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let before = k.engine.jobs().len();
        let a: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        let b: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.0)".parse().unwrap();
        let mut ids = Vec::new();
        for l in [a, b, a] {
            ids.push(k.engine.set_gps_layout(car, Some(l)).unwrap().unwrap().id);
        }
        for order in [
            ["tesla_api", "smo", "teslafi_api", "teslamate_local"],
            ["smo", "tesla_api", "teslafi_api", "teslamate_local"],
        ] {
            set_order(&k, car, &order);
        }
        assert!(ids.iter().all(|i| *i == ids[0]), "one job takes every save: {ids:?}");
        let jobs = k.engine.jobs();
        assert_eq!(jobs.len(), before + 1, "{jobs:#?}");
        assert!(jobs[0].waiting, "it waits for the saves to settle: {:?}", jobs[0]);
        assert_eq!(jobs[0].kind, "positions+inputs");
        let codes: Vec<&str> = jobs[0].causes.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, ["gps_layout", "source_order"]);
        let done = job_done(&k, ids[0]).await;
        assert_eq!(done.status, engine::JobStatus::Done, "{done:?}");
        assert_eq!(done.done, 3);
        let runs = k.engine.rebuild_history().unwrap();
        assert_eq!(runs.len(), 1, "one rebuild in the history: {runs:#?}");

        // while one runs, saves wait and are one job after it
        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        let mut later = Vec::new();
        for l in [b, a, b] {
            later.push(k.engine.set_gps_layout(car, Some(l)).unwrap().unwrap().id);
        }
        assert!(later.iter().all(|i| *i == later[0]), "{later:?}");
        job_done(&k, whole.id).await;
        job_done(&k, later[0]).await;
        assert!(k.engine.jobs().len() <= before + 3, "{:#?}", k.engine.jobs());
        assert_eq!(k.engine.gps_layout(car).unwrap(), Some(b));
    });
}

/// A source order change joins the car's inputs again without decoding a log: the history comes out exactly as a
/// whole rebuild of the car makes it.
#[test]
fn a_source_order_change_joins_the_inputs_again_as_a_whole_rebuild_would() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 60, b: 1260 };
        for i in 0..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        k.engine.api_points(car, api_readings(0, 720, 30, trip), vec![online(0, 720)]);
        let mut fi = api_readings(0, 1800, 60, trip);
        for s in &mut fi {
            s.speed_kmh = s.speed_kmh.map(|_| 40.0);
        }
        k.engine.feed_points(Input::TeslafiApi, car, fi, vec![online(0, 1800)]);
        k.engine.idle().await;
        let decoded = k.engine.stats().logs_decoded;
        let ids_before: Vec<String> = drives(&k, car).into_iter().map(|d| d.id).collect();
        set_order(&k, car, &["teslafi_api", "tesla_api", "smo", "teslamate_local"]);
        let job = k.engine.jobs()[0].clone();
        assert_eq!((job.kind.as_str(), job.causes[0].code.as_str()), ("inputs", "source_order"));
        let done = job_done(&k, job.id).await;
        assert_eq!(done.status, engine::JobStatus::Done, "{done:?}");
        assert_eq!(k.engine.stats().logs_decoded, decoded, "no log decoded again");
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        let narrow = history(&k, car);
        assert_eq!(
            drives(&k, car).into_iter().map(|d| d.id).collect::<Vec<_>>(),
            ids_before,
            "the drives keep their ids"
        );

        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        job_done(&k, whole.id).await;
        assert_eq!(k.engine.stats().logs_decoded, decoded + 5);
        // the same history, the ids too: both keep the one a drive had (so what points at it stays with it)
        assert_eq!(history(&k, car), narrow, "the whole rebuild's history");
    });
}

fn lzma_decompress(xz: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    lzma_rs::xz_decompress(&mut &xz[..], &mut out).unwrap();
    out
}

/// A hook for a job's clear step that holds the first job to reach it until the test lets it go.
struct Gate {
    reached: Arc<std::sync::atomic::AtomicBool>,
    release: Arc<std::sync::atomic::AtomicBool>,
}

impl Gate {
    fn on(e: &Engine) -> Gate {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let (reached, release) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (r, g) = (reached.clone(), release.clone());
        e.job_clear_hook_set(Some(Arc::new(move || {
            // (the first job only)
            if r.swap(true, SeqCst) {
                return;
            }
            while !g.load(SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        })));
        Gate { reached, release }
    }

    async fn reached(&self) {
        for _ in 0..2000 {
            if self.reached.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("no job reached its clear step");
    }

    fn open(&self) {
        self.release.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn smo_lons(k: &Kit, car: u32) -> Vec<f64> {
    let h = history(k, car);
    h["smo"].as_array().unwrap().iter().filter_map(|p| p["lon"].as_f64()).collect()
}

/// A GPS layout saved while a whole rebuild of the car runs (after its logs were decoded, before it ends) is not
/// lost: the rebuild must not take the note of that change away, so the narrow job queued behind it does its work.
#[test]
fn a_gps_layout_saved_during_a_whole_rebuild_is_still_applied_after_it() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..3 {
            send_internal_gps(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let gate = Gate::on(&k.engine);
        let whole = k.engine.rebuild(engine::Scope::car(car)).unwrap();
        gate.reached().await;
        let layout: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        let job = k.engine.set_gps_layout(car, Some(layout)).unwrap().unwrap();
        assert_ne!(job.id, whole.id);
        gate.open();
        assert_eq!(job_done(&k, whole.id).await.status, engine::JobStatus::Done);
        let p = job_done(&k, job.id).await;
        assert_eq!(p.status, engine::JobStatus::Done, "{p:?}");
        assert_eq!((p.done, p.total), (3, 3), "the layout change did its work: {p:?}");
        let lons = smo_lons(&k, car);
        assert!(!lons.is_empty() && lons.iter().all(|l| (l - LON).abs() < 0.5), "{lons:?}");
        assert!(!k.engine.rebuild_pending(car));
    });
}

/// The same for a narrow job: a second change saved while the first one runs (its logs done, its note not yet
/// taken away) is not lost.
#[test]
fn a_second_gps_layout_saved_during_a_narrow_rebuild_is_still_applied_after_it() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..3 {
            send_internal_gps(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        let a: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)".parse().unwrap();
        let b: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.0)".parse().unwrap();
        let gate = Gate::on(&k.engine);
        let first = k.engine.set_gps_layout(car, Some(a)).unwrap().unwrap();
        gate.reached().await;
        let second = k.engine.set_gps_layout(car, Some(b)).unwrap().unwrap();
        assert_ne!(first.id, second.id);
        gate.open();
        assert_eq!(job_done(&k, first.id).await.status, engine::JobStatus::Done);
        let p = job_done(&k, second.id).await;
        assert_eq!((p.done, p.total), (3, 3), "the second change did its work: {p:?}");
        let lons = smo_lons(&k, car);
        assert!(!lons.is_empty() && lons.iter().all(|l| (l - (LON - 0.777216)).abs() < 0.05), "{lons:?}");
        assert!(!k.engine.rebuild_pending(car));
    });
}

/// A rebuild of one car and a rebuild of every car, both waiting and both free to start at the same instant, run
/// one after the other, never together on the car.
#[test]
fn a_car_job_and_an_every_car_job_never_run_at_once() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 70, b: 250 };
        for i in 0..5 {
            send_smo(&k, i, trip).await;
        }
        k.engine.idle().await;
        let car = k.db.car_for_key(KEY).unwrap().unwrap();
        k.engine.job_start_hook_set(Some(Arc::new(std::sync::Barrier::new(2))));
        let one = k
            .engine
            .rebuild_because(
                engine::Scope::car(car),
                engine::jobs::What::WHOLE,
                engine::versions::Cause::owner(None),
                false,
            )
            .unwrap();
        let all = k.engine.rebuild(engine::Scope::all()).unwrap();
        assert_ne!(one.id, all.id);
        let (a, b) = (job_done(&k, one.id).await, job_done(&k, all.id).await);
        assert_eq!((a.status, b.status), (engine::JobStatus::Done, engine::JobStatus::Done), "{a:?} {b:?}");
        assert_eq!(k.engine.rebuilds_overlap_max(), 1, "two jobs ran on the car at once: {a:?} {b:?}");
        assert_eq!((a.done, b.done), (5, 5));
    });
}

/// What every reader of the car's stored Now says it is doing: the Now page's state, the fleet's, and MQTT's state
/// and driving topics.
fn doing_everywhere(k: &Kit, car: u32) -> (String, String, String, String) {
    let view =
        tokio::task::block_in_place(|| query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept))
            .unwrap();
    let fleet =
        tokio::task::block_in_place(|| query::fleet::cars(&k.engine, &[car], &Default::default(), &Paging::default()))
            .unwrap();
    let stored = k.db.entry(car).unwrap().unwrap().summary.now.expect("a stored Now");
    let topics = mqtt_topics(&stored);
    (view.state.to_string(), fleet.items[0].now.state.to_string(), topics["state"].clone(), topics["driving"].clone())
}

fn driving_everywhere() -> (String, String, String, String) {
    ("driving".into(), "driving".into(), "driving".into(), "true".into())
}

/// An input with no gear says the car is charging, then (three minutes on, with nothing said of the charge) that it
/// moves at 30 km/h: the old charge does not hold a moving car still, and every reader says driving, none charging
/// with no power. The same for an old P.
#[test]
fn a_car_moving_long_after_an_input_said_charging_or_park_is_driving_everywhere() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let t0 = wall_ms() / 1000 * 1000 - 5 * 60_000;
        let feed = |t_ms, s: Sample| {
            k.engine.feed_points(Input::TeslaApi, car, vec![Sample { t_ms, ..s }], Vec::new());
        };
        feed(t0, Sample { charging: Some(true), charge_power_kw: Some(7.0), soc: Some(60.0), ..Sample::default() });
        k.engine.idle().await;
        feed(t0 + 180_000, Sample { speed_kmh: Some(30.0), ..Sample::default() });
        k.engine.idle().await;
        assert_eq!(doing_everywhere(&k, car), driving_everywhere());
        let stored = k.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(stored.driving && stored.sample.charging.is_none(), "{:?}", stored.sample);

        // an old P: the same
        let k = kit();
        let car = api_car(&k);
        let feed = |t_ms, s: Sample| {
            k.engine.feed_points(Input::TeslaApi, car, vec![Sample { t_ms, ..s }], Vec::new());
        };
        feed(t0, Sample { gear: Some(Gear::P), speed_kmh: Some(0.0), ..Sample::default() });
        k.engine.idle().await;
        feed(t0 + 180_000, Sample { speed_kmh: Some(30.0), ..Sample::default() });
        k.engine.idle().await;
        assert_eq!(doing_everywhere(&k, car), driving_everywhere());
        let stored = k.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(stored.driving && stored.sample.gear.is_none(), "{:?}", stored.sample);
    });
}

/// An input says charging, then a minute on (the charge not two minutes old) that the car is in D at 40 km/h: the car
/// is driving, and no reader (MQTT's charging topic among them) still says it charges.
#[test]
fn a_car_put_in_drive_after_a_charge_is_driving_and_charging_no_more() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let t0 = wall_ms() / 1000 * 1000 - 5 * 60_000;
        let feed = |t_ms, s: Sample| {
            k.engine.feed_points(Input::TeslaApi, car, vec![Sample { t_ms, ..s }], Vec::new());
        };
        feed(t0, Sample { charging: Some(true), charge_power_kw: Some(7.0), soc: Some(60.0), ..Sample::default() });
        k.engine.idle().await;
        feed(t0 + 60_000, Sample { gear: Some(Gear::D), speed_kmh: Some(40.0), ..Sample::default() });
        k.engine.idle().await;
        assert_eq!(doing_everywhere(&k, car), driving_everywhere());
        let stored = k.db.entry(car).unwrap().unwrap().summary.now.unwrap();
        assert!(stored.driving && stored.sample.charging != Some(true), "{:?}", stored.sample);
        let topics = mqtt_topics(&stored);
        assert_ne!(topics.get("charging").map(String::as_str), Some("true"), "{topics:?}");
    });
}

/// An input's P (or charge) more than two minutes older than another input's speed of 1 mph (TeslaFi's whole mph, a
/// speed carried with a new time) still holds the car still: parked (or charging), not driving, on every reader.
#[test]
fn an_old_park_or_charge_holds_against_a_newer_speed_of_one_mph() {
    rt().block_on(async {
        let t0 = wall_ms() / 1000 * 1000 - 5 * 60_000;
        for (said, word, mqtt_state) in [
            (Sample { gear: Some(Gear::P), speed_kmh: Some(0.0), ..Sample::default() }, "parked", None),
            (
                Sample { charging: Some(true), charge_power_kw: Some(7.0), ..Sample::default() },
                "charging",
                Some("charging"),
            ),
        ] {
            let k = kit();
            let car = api_car(&k);
            k.engine.feed_points(Input::TeslaApi, car, vec![Sample { t_ms: t0, ..said.clone() }], Vec::new());
            k.engine.idle().await;
            let one_mph = Sample { t_ms: t0 + 180_000, speed_kmh: Some(1.609_344), ..Sample::default() };
            k.engine.feed_points(Input::TeslafiApi, car, vec![one_mph], Vec::new());
            k.engine.idle().await;
            let (view, fleet, state, driving) = doing_everywhere(&k, car);
            let why = format!("gear {:?}, charging {:?}", said.gear, said.charging);
            assert_eq!((view.as_str(), fleet.as_str(), driving.as_str()), (word, word, "false"), "{why}");
            // (MQTT's state of a car standing still is its online or asleep word, unless it charges)
            assert_ne!(state, "driving", "{why}");
            if let Some(m) = mqtt_state {
                assert_eq!(state, m, "{why}");
                // the charge under way is on the Now and the charges list, and another 1 mph a minute on neither
                // drops it nor moves its start
                let under_way = || {
                    let view = tokio::task::block_in_place(|| {
                        query::now::now_view(&k.engine, car, engine::query::vehicle::BuildRead::Kept)
                    })
                    .unwrap();
                    let list = tokio::task::block_in_place(|| {
                        query::charges::car_charges(&k.engine, car, &Default::default(), &Paging::default())
                    })
                    .unwrap()
                    .items;
                    let first = list.first().unwrap_or_else(|| panic!("no charge in the list: {why}"));
                    assert!(first.flags.in_progress, "{why}: {first:?}");
                    assert_eq!(view.since_ms, Some(first.start_ms), "{why}: {first:?}");
                    first.start_ms
                };
                let start = under_way();
                let again = Sample { t_ms: t0 + 240_000, speed_kmh: Some(1.609_344), ..Sample::default() };
                k.engine.feed_points(Input::TeslafiApi, car, vec![again], Vec::new());
                k.engine.idle().await;
                assert_eq!(doing_everywhere(&k, car).0, "charging", "{why}");
                assert_eq!(under_way(), start, "{why}");
            }
        }
    });
}

/// The trip from `x` to `y` as Tesla's stream (a record a second) and `vehicle_data` (every 5 s, which alone says
/// more than a record) give it.
fn streamed(x: u64, y: u64, trip: Trip) -> Vec<Sample> {
    let of = |(s, r): (u64, Sample)| {
        if s % 5 == 2 {
            Sample { charging: Some(false), ..r }
        } else {
            // (whole kW, as Tesla sends them: a part of one in a record, with no place known, may be a coordinate)
            let kw = r.battery_power_kw.map(f64::round);
            Sample { inside_temp_c: None, outside_temp_c: None, battery_power_kw: kw, ..r }
        }
    };
    (x..y).zip(api_readings(x, y, 1, trip)).map(of).collect()
}

/// Records of Tesla's stream that come as values of other things (each possible by itself): the car's Now never has
/// one, nor the drive they were in, they are counted, and the stored samples stay as they came. The same of those an
/// older server stored, after the update.
#[test]
fn records_laid_out_otherwise_are_left_out_as_they_come_and_after_an_update() {
    rt().block_on(async {
        let k = kit();
        let trip = Trip { a: 600, b: 1800 };
        // around the drive's end, and the last seconds of all
        let moved = |s: u64| s % 5 != 2 && ((1795..1815).contains(&s) || s >= 2393);
        let at = |x: &Sample| (x.t_ms - T0) / 1000;
        let good = streamed(0, 2400, trip);
        let without: Vec<Sample> = good.iter().filter(|x| !moved(at(x))).cloned().collect();
        let hurt: Vec<Sample> = good
            .into_iter()
            .map(|x| {
                if moved(at(&x)) {
                    Sample { soc: Some(7.0), lat: Some(71.0), lon: Some(LAT), range_km: Some(20.0), ..x }
                } else {
                    x
                }
            })
            .collect();
        let (a, b) = (api_car(&k), api_car(&k));
        k.engine.api_points(a, without, vec![online(0, 2400)]);
        k.engine.api_points(b, hurt, vec![online(0, 2400)]);
        k.engine.idle().await;
        let rows = |k: &Kit, car: u32| {
            let of = |d: &query::drives::DriveView| {
                let ends = (d.start_soc_pct, d.end_soc_pct, d.start_range_km, d.end_range_km);
                (d.start_ms, d.end_ms, d.distance_km, d.speed_max_kph, ends)
            };
            drives(k, car).iter().map(of).collect::<Vec<_>>()
        };
        let now = |k: &Kit, car: u32| {
            let s = k.db.entry(car).unwrap().unwrap().summary.now.expect("a stored Now").sample;
            (s.soc, s.lat, s.range_km)
        };
        let raw = |k: &Kit| k.db.read_points::<Sample>(b, model::Stream::TeslaApi, 0, u64::MAX).unwrap();
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert_eq!(rows(&k, b), rows(&k, a), "as if the bad records had never come");
        assert_eq!(now(&k, b), (Some(70.0), Some(LAT), Some(200.0)));
        // (each of them once, those long before the newest too)
        let left_out: Vec<_> = k.engine.left_out(b).iter().map(|l| (l.input, l.readings)).collect();
        assert_eq!(left_out, [(Input::TeslaApi, (0..2400).filter(|&s| moved(s)).count() as u64)]);
        assert!(k.engine.left_out(a).is_empty(), "none of a real drive: {:?}", k.engine.left_out(a));
        let stored = raw(&k);
        assert_eq!(stored.len(), 2400);

        // the update of an older server: the cars not looked at yet
        for (car, key) in [(a, "stream_checked"), (b, "stream_checked"), (b, "stream_out")] {
            k.db.kv().delete("engine", &format!("car/{car}/{key}")).unwrap();
        }
        let k = restarted(k);
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
        assert_eq!(rows(&k, b), rows(&k, a), "as if the bad records had never come");
        assert_eq!(now(&k, b), (Some(70.0), Some(LAT), Some(200.0)));
        assert_eq!(raw(&k), stored, "the stored samples stay as they came");
        assert!(k.db.kv().get("engine", &format!("car/{a}/stream_out")).unwrap().is_none(), "none of a real drive");
        assert!(k.db.kv().get("engine", &format!("car/{b}/stream_out")).unwrap().is_some());

        // a whole rebuild of the car leaves them out too
        k.engine.rebuild(engine::Scope::car(b)).unwrap();
        k.engine.idle().await;
        assert_eq!(rows(&k, b), rows(&k, a));
    });
}

/// Values no car can have are taken out of any API input's sample before it is the car's Now or its history.
#[test]
fn a_sample_with_values_no_car_has_gives_only_its_others() {
    rt().block_on(async {
        let k = kit();
        let car = api_car(&k);
        let t = wall_ms() / 1000 * 1000 - 60_000;
        let first = Sample { t_ms: t, ..api_readings(0, 1, 1, Trip { a: 10, b: 20 }).remove(0) };
        k.engine.api_points(car, vec![first.clone()], Vec::new());
        let odd = Sample {
            t_ms: t + 5_000,
            soc: Some(104.0),
            range_km: Some(-20.0),
            lat: Some(91.0),
            odometer_km: Some(12_345.5),
            ..first
        };
        k.engine.api_points(car, vec![odd], Vec::new());
        k.engine.idle().await;
        let s = k.db.entry(car).unwrap().unwrap().summary.now.expect("a stored Now").sample;
        assert_eq!((s.soc, s.range_km, s.lat, s.odometer_km), (Some(70.0), Some(200.0), Some(LAT), Some(12_345.5)));
        let stored = k.db.read_points::<Sample>(car, model::Stream::TeslaApi, t + 5_000, t + 6_000).unwrap();
        assert_eq!((stored[0].soc, stored[0].range_km, stored[0].lat, stored[0].lon), (None, None, None, None));
    });
}
