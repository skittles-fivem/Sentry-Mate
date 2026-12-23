//! Imported history beside live history and beside another import, where a row is in both: a drive or charge that
//! was going on when live logging began, and a software update both imports have. Rows seeded straight into the
//! database; made-up values, the open sea.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use model::{CarId, ChargeKind, Position, Source, State, StateSpan};
use serde_json::{Value, json};
use std::sync::Arc;

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
const MIN: u64 = 60_000;
const H: u64 = 3_600_000;
const DAY: u64 = 86_400_000;

struct Kit {
    engine: Engine,
    db: db::Db,
    car: CarId,
    _dir: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(model::Car {
            id: 0,
            name: "Made-up".into(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: T0 - 200 * DAY,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let engine = {
        let _in = rt.enter();
        let store = ingest::Store::new(data.join("can"), v);
        let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
        engine.start().unwrap();
        engine
    };
    Kit { engine, db, car, _dir: dir, _rt: rt }
}

fn j<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap()
}

/// An imported row's id (`n`: its number in the import), or a live row's from its start.
fn id_of(k: &Kit, source: Source, n: i64, start: u64) -> u64 {
    match source {
        Source::Live => timeline::drive_id(k.car, start),
        _ => engine::importer::imported_id_of(source, k.car, n),
    }
}

fn at(t_ms: u64, lat: f64) -> Position {
    Position { t_ms, lat, lon: -140.0, ..Position::default() }
}

fn drive(k: &Kit, source: Source, n: i64, start: u64, end: u64, odo: f64, km: f64) -> model::Drive {
    model::Drive {
        id: id_of(k, source, n, start),
        car: k.car,
        start_ms: start,
        end_ms: end,
        start: Some(at(start, -30.0)),
        end: Some(at(end, -30.1)),
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(odo),
        end_odometer_km: Some(odo + km),
        distance_km: Some(km),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(km * 0.15),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source,
        inputs: model::Inputs::NONE,
        rules_version: timeline::RULES_VERSION,
    }
}

fn charge(k: &Kit, source: Source, n: i64, start: u64, end: u64, kwh: f64) -> model::Charge {
    model::Charge {
        id: id_of(k, source, n, start),
        car: k.car,
        start_ms: start,
        end_ms: end,
        position: Some(at(start, -30.0)),
        place: None,
        address: None,
        kind: Some(ChargeKind::Ac),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(kwh),
        energy_used_kwh: None,
        energy_spans: None,
        start_soc: Some(40.0),
        end_soc: Some(80.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: None,
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        source,
        inputs: model::Inputs::NONE,
        rules_version: timeline::RULES_VERSION,
    }
}

fn state(k: &Kit, source: Source, n: i64, a: u64, b: u64) -> db::StateRow {
    db::StateRow {
        id: id_of(k, source, n, a),
        span: StateSpan {
            car: k.car,
            state: State::Online,
            start_ms: a,
            end_ms: b,
            buses: Vec::new(),
            source,
            inputs: model::Inputs::NONE,
        },
    }
}

fn update(k: &Kit, source: Source, n: i64, a: u64, b: u64, version: &str) -> db::UpdateRow {
    db::UpdateRow {
        id: id_of(k, source, n, a),
        update: model::Update {
            car: k.car,
            start_ms: a,
            end_ms: Some(b),
            version: version.into(),
            source,
            inputs: model::Inputs::NONE,
        },
    }
}

/// The day's statistics row: `(drives, distance logged, charges, energy added)`.
fn day(k: &Kit, d0: u64) -> (Value, Value, Value, Value) {
    let p = Period::new(Some(d0), Some(d0 + DAY));
    let s = j(&query::reports::car_statistics(&k.engine, k.car, "day", &p, &Paging::default()).unwrap());
    let it = &s["items"][0];
    (it["drives"].clone(), it["distance_logged_km"].clone(), it["charges"].clone(), it["energy_added_kwh"].clone())
}

fn overlaps(k: &Kit) -> Vec<Value> {
    j(&query::system::overlaps(&k.engine, k.car, &Paging::default()).unwrap())["items"].as_array().unwrap().clone()
}

/// Five imported days, a drive each, then the day live logging begins (`d0`).
fn imported_days(k: &Kit) -> (Vec<model::Drive>, u64) {
    let tm = Source::Teslamate;
    let rows = (0..5u64)
        .map(|d| {
            let t = T0 - (5 - d) * DAY + 8 * H;
            drive(k, tm, d as i64 + 1, t, t + H, 1000.0 + d as f64 * 60.0, 60.0)
        })
        .collect();
    (rows, T0 + DAY)
}

#[test]
fn a_drive_going_on_when_live_logging_began_counts_once() {
    let k = kit();
    let tm = Source::Teslamate;
    let (mut rows, d0) = imported_days(&k);
    // the import has the whole drive, 08:00 to 09:00 (60 km); live logging began at 08:30 and has its second half
    rows.push(drive(&k, tm, 100, d0 + 8 * H, d0 + 9 * H, 2000.0, 60.0));
    rows.push(drive(&k, Source::Live, 0, d0 + 8 * H + 30 * MIN, d0 + 9 * H, 2030.0, 30.0));
    k.db.upsert(k.car, &rows).unwrap();
    k.db.upsert(
        k.car,
        &[state(&k, tm, 1, T0 - 5 * DAY, d0 + 10 * H), state(&k, Source::Live, 0, d0 + 8 * H + 30 * MIN, d0 + 12 * H)],
    )
    .unwrap();
    // one drive that hour, the live one (live wins until the owner says otherwise)
    assert_eq!(day(&k, d0), (json!(1), json!(30.0), json!(0), json!(0.0)));
    let t = j(&query::reports::totals(&k.engine, k.car, None).unwrap());
    assert_eq!((t["drives"].clone(), t["distance_km"].clone()), (json!(6), json!(330.0)));
    // and the owner can settle it: the time the imported drive covers is an overlap of its own
    let o = overlaps(&k);
    assert_eq!(o.len(), 1, "{o:?}");
    assert_eq!(
        (o[0]["kind"].clone(), o[0]["start_ms"].clone(), o[0]["end_ms"].clone()),
        (json!("live"), json!(d0 + 8 * H), json!(d0 + 9 * H))
    );
    assert_eq!((o[0]["live"]["drives"].clone(), o[0]["imported"]["drives"].clone()), (json!(1), json!(1)));
    assert_eq!(o[0]["shown_source"], "live");
    // flipped, the import's whole drive is the one shown
    let id = o[0]["id"].as_str().unwrap();
    query::system::set_overlap(&k.engine, k.car, id, "import:teslamate", None).unwrap();
    assert_eq!(day(&k, d0), (json!(1), json!(60.0), json!(0), json!(0.0)));
    let t = j(&query::reports::totals(&k.engine, k.car, None).unwrap());
    assert_eq!((t["drives"].clone(), t["distance_km"].clone()), (json!(6), json!(360.0)));
}

#[test]
fn a_charge_going_on_when_live_logging_began_counts_once() {
    let k = kit();
    let tm = Source::Teslamate;
    let (rows, d0) = imported_days(&k);
    k.db.upsert(k.car, &rows).unwrap();
    // charging overnight from 01:00 to 07:00 (40 kWh); the live input was set up at 05:00
    k.db.upsert(
        k.car,
        &[
            charge(&k, tm, 100, d0 + H, d0 + 7 * H, 40.0),
            charge(&k, Source::Live, 0, d0 + 5 * H, d0 + 7 * H + 2 * MIN, 13.0),
        ],
    )
    .unwrap();
    k.db.upsert(
        k.car,
        &[state(&k, tm, 1, T0 - 5 * DAY, d0 + 8 * H), state(&k, Source::Live, 0, d0 + 5 * H, d0 + 12 * H)],
    )
    .unwrap();
    assert_eq!(day(&k, d0), (json!(0), json!(0.0), json!(1), json!(13.0)));
    let o = overlaps(&k);
    assert_eq!(o.len(), 1, "{o:?}");
    assert_eq!((o[0]["live"]["charges"].clone(), o[0]["imported"]["charges"].clone()), (json!(1), json!(1)));
    query::system::set_overlap(&k.engine, k.car, o[0]["id"].as_str().unwrap(), "import:teslamate", None).unwrap();
    assert_eq!(day(&k, d0), (json!(0), json!(0.0), json!(1), json!(40.0)));
}

/// The drives a charge names around it are the ones the timeline lists there, whichever input an overlap shows.
#[test]
fn the_drives_around_a_charge_are_the_timelines() {
    let k = kit();
    let tm = Source::Teslamate;
    let (mut rows, d0) = imported_days(&k);
    // both inputs saw the drive before the charge and the one after it, a few minutes apart
    rows.push(drive(&k, tm, 100, d0 + 8 * H, d0 + 9 * H, 2000.0, 60.0));
    rows.push(drive(&k, Source::Live, 0, d0 + 8 * H + 30 * MIN, d0 + 9 * H, 2030.0, 30.0));
    rows.push(drive(&k, tm, 101, d0 + 12 * H, d0 + 13 * H, 2060.0, 50.0));
    rows.push(drive(&k, Source::Live, 0, d0 + 12 * H + 2 * MIN, d0 + 13 * H, 2061.0, 49.0));
    k.db.upsert(k.car, &rows).unwrap();
    let ch = charge(&k, Source::Live, 0, d0 + 10 * H, d0 + 11 * H, 13.0);
    let first = charge(&k, tm, 102, T0 - 6 * DAY, T0 - 6 * DAY + H, 20.0);
    k.db.upsert(k.car, &[ch.clone(), first.clone()]).unwrap();
    k.db.upsert(
        k.car,
        &[state(&k, tm, 1, T0 - 7 * DAY, d0 + 14 * H), state(&k, Source::Live, 0, d0 + 8 * H + 30 * MIN, d0 + 14 * H)],
    )
    .unwrap();
    let listed = |from: Option<u64>, to: Option<u64>| -> Vec<Value> {
        let q = query::timeline::TimelineQuery {
            period: Period::new(from, to),
            kinds: Some("drive".into()),
            ..Default::default()
        };
        let t = j(&query::timeline::timeline(&k.engine, k.car, &q, &Paging::default()).unwrap());
        t["items"].as_array().unwrap().iter().map(|i| i["ref"]["drive"].clone()).collect()
    };
    let around = |c: &model::Charge| {
        let d = j(&query::charges::charge(&k.engine, k.car, c.id).unwrap());
        (d["drive_before"].clone(), d["drive_after"].clone())
    };
    // (the timeline is newest first)
    let same = || {
        let want = (listed(None, Some(ch.start_ms))[0].clone(), listed(Some(ch.end_ms), None).last().unwrap().clone());
        assert_eq!(around(&ch), want);
        want
    };
    let live = same();
    assert_eq!(live.0, json!(timeline::drive_id(k.car, d0 + 8 * H + 30 * MIN).to_string()));
    assert_eq!(live.1, json!(timeline::drive_id(k.car, d0 + 12 * H + 2 * MIN).to_string()));
    // nothing before the first charge of the history, and days until the drive after it
    assert_eq!(around(&first), (json!(null), listed(Some(first.end_ms), None).last().unwrap().clone()));
    // the owner has the import shown where both have the time: its drives are the ones named
    for o in overlaps(&k) {
        query::system::set_overlap(&k.engine, k.car, o["id"].as_str().unwrap(), "import:teslamate", None).unwrap();
    }
    assert_ne!(listed(None, Some(ch.start_ms))[0], live.0);
    if query::charges::charge(&k.engine, k.car, ch.id).is_ok() {
        same();
    }
}

#[test]
fn an_imported_drive_that_ran_into_live_logging_with_no_live_drive_stays() {
    let k = kit();
    let tm = Source::Teslamate;
    let (mut rows, d0) = imported_days(&k);
    // live logging began two minutes before the drive ended and made no drive of what was left; a live drive later
    rows.push(drive(&k, tm, 100, d0 + 8 * H, d0 + 9 * H, 2000.0, 60.0));
    rows.push(drive(&k, Source::Live, 0, d0 + 10 * H, d0 + 11 * H, 2060.0, 40.0));
    k.db.upsert(k.car, &rows).unwrap();
    k.db.upsert(
        k.car,
        &[
            state(&k, tm, 1, T0 - 5 * DAY, d0 + 9 * H + 30 * MIN),
            state(&k, Source::Live, 0, d0 + 8 * H + 58 * MIN, d0 + 12 * H),
        ],
    )
    .unwrap();
    assert_eq!(day(&k, d0), (json!(2), json!(100.0), json!(0), json!(0.0)));
    assert!(overlaps(&k).is_empty());
}

#[test]
fn an_update_both_imports_have_is_one_update() {
    let k = kit();
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let (mut ups, mut rows, mut states) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..3u64 {
        let t = T0 - 150 * DAY + i * 30 * DAY;
        let ver = format!("2025.{}.1", 20 + i * 4);
        ups.push(update(&k, tm, i as i64 + 1, t, t + 25 * MIN, &ver));
        // TeslaFi sees the new version at its next poll, a few minutes on
        ups.push(update(&k, tf, i as i64 + 1, t + 3 * MIN, t + 27 * MIN, &ver));
    }
    for d in 0..120u64 {
        let t = T0 - 160 * DAY + d * DAY + 8 * H;
        rows.push(drive(&k, tm, d as i64 + 1, t, t + H, 1000.0 + d as f64 * 60.0, 60.0));
        rows.push(drive(&k, tf, d as i64 + 1, t + MIN, t + H, 1000.0 + d as f64 * 60.0, 60.0));
        states.push(state(&k, tm, d as i64 + 1, t - 8 * H, t + 16 * H));
        states.push(state(&k, tf, d as i64 + 1, t - 8 * H, t + 16 * H));
    }
    k.db.upsert(k.car, &ups).unwrap();
    k.db.upsert(k.car, &rows).unwrap();
    k.db.upsert(k.car, &states).unwrap();
    let totals = |source: Option<&str>| j(&query::reports::totals(&k.engine, k.car, source).unwrap());
    assert_eq!((totals(None)["drives"].clone(), totals(None)["updates"].clone()), (json!(120), json!(3)));
    assert_eq!(totals(Some("import"))["updates"], 3);
    // one site alone shows its own, whatever was chosen
    assert_eq!(totals(Some("import:teslamate"))["updates"], 3);
    assert_eq!(totals(Some("import:teslafi"))["updates"], 3);
    assert_eq!(totals(Some("smo"))["updates"], 0);
    let u = j(&query::software::updates(&k.engine, k.car, &Period::all(), &Paging::default()).unwrap());
    assert_eq!(u["summary"]["count"], 3, "{}", u["summary"]);
    // a month between installs, less the install itself
    assert_eq!(u["summary"]["median_gap_ms"], json!(30 * DAY - 25 * MIN));
    let items = u["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|i| i["detected_by"] == "teslamate"), "the site its span shows: {items:?}");
    assert_eq!(items[0]["since_previous_ms"], json!(30 * DAY - 25 * MIN));
    assert_eq!(u["summary"]["last_update"]["id"], items[0]["id"]);

    // where one import has a hole (no span both cover), the two rows of one version a few minutes apart are one
    let k = kit();
    let t = T0 - 50 * DAY;
    k.db.upsert(
        k.car,
        &[update(&k, tm, 1, t, t + 25 * MIN, "2025.20.1"), update(&k, tf, 1, t + 3 * MIN, t + 27 * MIN, "2025.20.1")],
    )
    .unwrap();
    // (and so is the same version said again weeks later, with no other between)
    k.db.upsert(k.car, &[update(&k, tf, 2, t + 40 * DAY, t + 40 * DAY + 20 * MIN, "2025.20.1")]).unwrap();
    let u = listed(&k);
    assert_eq!(u["summary"]["count"], 1, "{}", u["items"]);
    assert_eq!(u["items"][0]["start_ms"], json!(t), "TeslaMate's own times");
    assert_eq!(total(&k, None), 1);
    // with another version between, it was installed again
    k.db.upsert(k.car, &[update(&k, tm, 2, t + 20 * DAY, t + 20 * DAY + 25 * MIN, "2025.24.1")]).unwrap();
    assert_eq!(versions(&listed(&k)), ["2025.20.1", "2025.24.1", "2025.20.1"]);
    assert_eq!(total(&k, None), 3);
}

fn listed(k: &Kit) -> Value {
    j(&query::software::updates(&k.engine, k.car, &Period::all(), &Paging::default()).unwrap())
}

/// The versions of a list's rows, newest first (a row without one: "").
fn versions(u: &Value) -> Vec<String> {
    let items = u["items"].as_array().unwrap();
    items.iter().map(|i| i["version"].as_str().unwrap_or_default().to_string()).collect()
}

/// `/totals`' updates of one `source`.
fn total(k: &Kit, source: Option<&str>) -> Value {
    j(&query::reports::totals(&k.engine, k.car, source).unwrap())["updates"].clone()
}

fn timeline_updates(k: &Kit) -> Vec<Value> {
    let q =
        query::timeline::TimelineQuery { period: Period::all(), kinds: Some("update".into()), place: None, q: None };
    let v = j(&query::timeline::timeline(&k.engine, k.car, &q, &Paging::first(50)).unwrap());
    v["items"].as_array().unwrap().clone()
}

/// TeslaMate wrote one install eight times over days: one update, its first row, wherever updates are counted; the
/// import alone still shows its rows.
#[test]
fn a_version_an_import_says_again_is_one_update() {
    let k = kit();
    let tm = Source::Teslamate;
    let t = T0 - 60 * DAY;
    let mut rows = vec![update(&k, tm, 1, t - 30 * DAY, t - 30 * DAY + 20 * MIN, "2025.30.1 0123456789ab")];
    for i in 0..8u64 {
        let a = t + i * 23 * H;
        let took = if i == 0 { 31 * MIN } else { 2 * MIN };
        rows.push(update(&k, tm, i as i64 + 2, a, a + took, "2025.34.2 ba9876543210"));
    }
    rows.push(update(&k, tm, 20, t + 40 * DAY, t + 40 * DAY + 25 * MIN, "2025.38.6"));
    k.db.upsert(k.car, &rows).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.38.6", "2025.34.2", "2025.30.1"], "{}", u["items"]);
    assert_eq!((u["items"][1]["start_ms"].clone(), u["items"][1]["duration_ms"].clone()), (json!(t), json!(31 * MIN)));
    assert_eq!(u["items"][1]["until_ms"], json!(t + 40 * DAY));
    assert_eq!(u["summary"]["count"], 3);
    assert_eq!((total(&k, None), total(&k, Some("import"))), (json!(3), json!(3)));
    assert_eq!(total(&k, Some("import:teslamate")), 10, "one source alone: its own rows");
    assert_eq!(timeline_updates(&k).len(), 3);
    // the module firmware history has the version once too
    let h = j(&query::firmware::history(&k.engine, k.car, None, &Paging::first(100)).unwrap());
    assert_eq!(versions(&h), ["2025.38.6", "2025.34.2", "2025.30.1"], "{h}");
    // nothing stored went
    assert_eq!(k.db.list::<db::UpdateRow>(k.car, &db::Query::default()).unwrap().items.len(), 10);

    // an owner's version typed on one of them brings it back, with that version
    query::software::set_version(&k.engine, k.car, rows[4].id, Some("2025.34.2.1")).unwrap();
    let u = listed(&k);
    let typed = rows[4].id.to_string();
    let row = u["items"].as_array().unwrap().iter().find(|r| r["id"] == json!(typed)).expect("the typed row");
    assert_eq!((row["version"].clone(), row["version_source"].clone()), (json!("2025.34.2.1"), json!("owner")));
    // the same version typed: still a row of its own
    query::software::set_version(&k.engine, k.car, rows[4].id, Some("2025.34.2")).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.38.6", "2025.34.2", "2025.34.2", "2025.30.1"], "{}", u["items"]);
    assert_eq!(u["items"][1]["id"], json!(typed));
}

/// What ends a run of one version: another version, or an update nobody named. No row is left out across either.
#[test]
fn a_version_said_again_after_another_or_an_unnamed_update_stays() {
    let tm = Source::Teslamate;
    let t = T0 - 60 * DAY;
    for between in ["2025.34.9", "", "unknown"] {
        let k = kit();
        let rows = [
            update(&k, tm, 1, t, t + 20 * MIN, "2025.34.2"),
            update(&k, tm, 2, t + 3 * DAY, t + 3 * DAY + 20 * MIN, between),
            update(&k, tm, 3, t + 6 * DAY, t + 6 * DAY + 20 * MIN, "2025.34.2"),
        ];
        k.db.upsert(k.car, &rows).unwrap();
        let u = listed(&k);
        assert_eq!(versions(&u), ["2025.34.2", between, "2025.34.2"], "{}", u["items"]);
    }
}

/// TeslaFi saw nothing for seven weeks: its row says the version changed between two polls. TeslaMate's own install
/// of that version lies inside, with another version installed before it: one row, TeslaMate's, in its place.
#[test]
fn a_teslafi_window_around_teslamates_install_is_that_install() {
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let t = T0 - 100 * DAY;
    let rows = |k: &Kit| {
        vec![
            update(k, tf, 1, t, t + 50 * DAY, "2025.32.7"),
            update(k, tm, 1, t + 18 * DAY, t + 18 * DAY + 20 * MIN, "2025.28.3"),
            update(k, tm, 2, t + 43 * DAY, t + 43 * DAY + 27 * MIN, "2025.32.7 0123456789ab"),
        ]
    };
    let k = kit();
    k.db.upsert(k.car, &rows(&k)).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.32.7", "2025.28.3"], "{}", u["items"]);
    let it = &u["items"][0];
    assert_eq!((it["detected_by"].clone(), it["start_ms"].clone()), (json!("teslamate"), json!(t + 43 * DAY)));
    assert_eq!((it["duration_ms"].clone(), it["between_ms"].clone()), (json!(27 * MIN), Value::Null));
    assert_eq!(u["items"][1]["until_ms"], json!(t + 43 * DAY));
    assert_eq!(total(&k, Some("import:teslafi")), 1, "TeslaFi alone still has its row");

    // an owner's version typed on TeslaFi's row: that row stays, TeslaMate's untyped one goes
    let k = kit();
    let all = rows(&k);
    k.db.upsert(k.car, &all).unwrap();
    query::software::set_version(&k.engine, k.car, all[0].id, Some("2025.32.7.1")).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.32.7.1", "2025.28.3"], "{}", u["items"]);
    assert_eq!(u["items"][0]["version_source"], "owner");
}

/// A TeslaFi row alone: dated by its end, the first poll with the new version, with no length; the order, the gaps,
/// the period, the pages, the newest update, the timeline and the firmware history all go by that time.
#[test]
fn a_teslafi_row_is_dated_by_the_first_poll_with_the_new_version() {
    let k = kit();
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let t = T0 - 100 * DAY;
    let seen = t + 50 * DAY;
    k.db.upsert(
        k.car,
        &[
            update(&k, tf, 1, t, seen, "2025.32.7"),
            update(&k, tm, 1, t + 18 * DAY, t + 18 * DAY + 20 * MIN, "2025.28.3"),
        ],
    )
    .unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.32.7", "2025.28.3"], "{}", u["items"]);
    let it = &u["items"][0];
    assert_eq!((it["start_ms"].clone(), it["end_ms"].clone()), (json!(t), json!(seen)), "stored as it was");
    assert_eq!((it["changed_ms"].clone(), it["between_ms"].clone()), (json!(seen), json!([t, seen])));
    assert_eq!((it["duration_ms"].clone(), it["readings_gap"].clone()), (Value::Null, json!(false)));
    let gap = 32 * DAY - 20 * MIN;
    assert_eq!((it["since_previous_ms"].clone(), u["items"][1]["until_ms"].clone()), (json!(gap), json!(seen)));
    let sm = &u["summary"];
    assert_eq!((sm["median_gap_ms"].clone(), sm["current_version"].clone()), (json!(gap), json!("2025.32.7")));
    let last = &sm["last_update"];
    assert_eq!((last["id"].clone(), last["changed_ms"].clone()), (it["id"].clone(), json!(seen)));

    // the period it was seen in has it, the one its window began in has not
    let count = |a: u64, b: u64| {
        let p = Period::new(Some(a), Some(b));
        j(&query::software::updates(&k.engine, k.car, &p, &Paging::default()).unwrap())["summary"]["count"].clone()
    };
    assert_eq!((count(t - DAY, t + DAY), count(seen - DAY, seen + DAY)), (json!(0), json!(1)));

    // a page at a time: each row once, in the same order
    let first = query::software::updates(&k.engine, k.car, &Period::all(), &Paging::first(1)).unwrap().body;
    let next = Paging { after: first.next.clone(), ..Paging::first(1) };
    let second = query::software::updates(&k.engine, k.car, &Period::all(), &next).unwrap().body;
    let ids: Vec<Value> = [&first, &second].iter().flat_map(|p| p.items.iter()).map(|i| json!(i.id)).collect();
    assert_eq!(ids, [it["id"].clone(), u["items"][1]["id"].clone()]);
    assert_eq!(second.next, None);

    // the timeline: a moment, no weeks of installing; nor on the strip
    let rows = timeline_updates(&k);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0]["start_ms"].clone(), rows[0]["duration_ms"].clone()), (json!(seen), json!(0)));
    assert_eq!(rows[0]["flags"], json!({ "between_ms": [t, seen] }));
    assert_eq!((rows[1]["duration_ms"].clone(), rows[1]["flags"].clone()), (json!(20 * MIN), Value::Null));
    let p = Period::new(Some(t), Some(seen + DAY));
    let act = query::timeline::activity(&k.engine, k.car, &p).unwrap().body.items;
    let updating: Vec<u64> = act.iter().filter(|s| s.kind == "updating").map(|s| s.start_ms).collect();
    assert_eq!(updating, [t + 18 * DAY], "{act:?}");

    // the firmware history: the older version ran until the new one was first seen
    let h = j(&query::firmware::history(&k.engine, k.car, None, &Paging::first(100)).unwrap());
    assert_eq!(versions(&h), ["2025.32.7", "2025.28.3"], "{h}");
    assert_eq!((h["items"][0]["first_seen_ms"].clone(), h["items"][1]["until_ms"].clone()), (json!(seen), json!(seen)));
}

/// TeslaFi saw the version two weeks before TeslaMate's row of it, nothing between: one update, the first seen.
#[test]
fn the_import_that_saw_a_version_first_keeps_it() {
    let k = kit();
    let t = T0 - 50 * DAY;
    k.db.upsert(
        k.car,
        &[
            update(&k, Source::Teslafi, 1, t - H, t, "2025.40.4"),
            update(&k, Source::Teslamate, 1, t + 14 * DAY, t + 14 * DAY + 20 * MIN, "2025.40.4"),
        ],
    )
    .unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.40.4"], "{}", u["items"]);
    let it = &u["items"][0];
    assert_eq!((it["detected_by"].clone(), it["changed_ms"].clone()), (json!("teslafi"), json!(t)));
}

#[test]
fn time_an_import_knows_is_no_gap_in_either_list_of_data_health() {
    let k = kit();
    let tm = Source::Teslamate;
    let (rows, d0) = imported_days(&k);
    k.db.upsert(k.car, &rows).unwrap();
    // nothing was logged from 08:00 to 10:00 (a blink of a state at 09:30 apart); the import knows it up to 09:00
    let half = d0 + 9 * H + 30 * MIN;
    let mut lost = state(&k, Source::Live, 0, d0 + 8 * H, half);
    lost.span.state = State::Unknown;
    let mut lost_too = state(&k, Source::Live, 0, half + 400, d0 + 10 * H);
    lost_too.span.state = State::Unknown;
    k.db.upsert(
        k.car,
        &[
            state(&k, tm, 1, T0 - 5 * DAY, d0 + 9 * H),
            state(&k, Source::Live, 0, d0 + 6 * H, d0 + 8 * H),
            lost,
            state(&k, Source::Live, 0, half, half + 400),
            lost_too,
            state(&k, Source::Live, 0, d0 + 10 * H, d0 + DAY),
        ],
    )
    .unwrap();
    let p = Period::new(Some(d0), Some(d0 + DAY));
    let spans = |v: &Value| -> Vec<(Value, Value)> {
        v.as_array().unwrap().iter().map(|g| (g["start_ms"].clone(), g["end_ms"].clone())).collect()
    };
    let want = vec![(json!(d0 + 9 * H), json!(d0 + 10 * H))];
    let gaps = j(&query::reports::gaps(&k.engine, k.car, &p, &Paging::default()).unwrap());
    assert_eq!(spans(&gaps["items"]), want);
    let health = j(&query::system::health(&k.engine, k.car, &p).unwrap());
    assert_eq!(spans(&health["unknown_spans"]), want);
}

#[test]
fn the_last_charge_is_the_one_shown_not_an_imports_copy_of_it() {
    let k = kit();
    let tm = Source::Teslamate;
    let (mut rows, d0) = imported_days(&k);
    rows.push(drive(&k, Source::Live, 0, d0 + 8 * H, d0 + 9 * H, 2000.0, 60.0));
    k.db.upsert(k.car, &rows).unwrap();
    // both inputs saw one charge; the import's copy starts two minutes later, so it is the newest row stored
    let live = charge(&k, Source::Live, 0, d0 + 10 * H, d0 + 12 * H, 20.0);
    let copy = charge(&k, tm, 100, d0 + 10 * H + 2 * MIN, d0 + 12 * H, 19.0);
    k.db.upsert(k.car, &[live.clone(), copy]).unwrap();
    k.db.upsert(
        k.car,
        &[state(&k, tm, 1, T0 - 5 * DAY, d0 + 13 * H), state(&k, Source::Live, 0, d0 + 7 * H, d0 + 13 * H)],
    )
    .unwrap();
    let last = query::signals::last_key(&k.engine, k.car).unwrap();
    assert_eq!(last.charge, Some((live.id, live.end_ms)));
}

/// Both imports cover the time and TeslaFi's side is the one shown (it has more drives): TeslaMate's install inside
/// TeslaFi's window is not listed, so TeslaFi's row stays; and a version only TeslaMate has between still says the
/// later TeslaFi row is another install.
#[test]
fn a_row_is_never_left_out_for_one_that_is_not_shown() {
    let k = kit();
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let t = T0 - 60 * DAY;
    let (mut rows, mut states) = (Vec::new(), Vec::new());
    for d in 0..40u64 {
        let (n, a) = (d as i64 + 1, t + d * DAY + 8 * H);
        let odo = 1000.0 + d as f64 * 60.0;
        rows.push(drive(&k, tm, n, a, a + H, odo, 30.0));
        rows.push(drive(&k, tf, n, a + MIN, a + H, odo, 30.0));
        rows.push(drive(&k, tf, n + 100, a + 6 * H, a + 7 * H, odo + 30.0, 30.0));
        states.push(state(&k, tm, n, a - 8 * H, a + 16 * H));
        states.push(state(&k, tf, n, a - 8 * H, a + 16 * H));
    }
    k.db.upsert(k.car, &rows).unwrap();
    k.db.upsert(k.car, &states).unwrap();
    let ups = [
        update(&k, tf, 1, t + 2 * DAY, t + 11 * DAY, "2025.40.4"),
        update(&k, tm, 1, t + 6 * DAY, t + 6 * DAY + 20 * MIN, "2025.40.4"),
    ];
    k.db.upsert(k.car, &ups).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.40.4"], "{}", u["items"]);
    assert_eq!(u["items"][0]["detected_by"], "teslafi", "{}", u["items"]);
    let ups = [
        update(&k, tm, 2, t + 15 * DAY, t + 15 * DAY + 20 * MIN, "2025.41.1"),
        update(&k, tf, 2, t + 19 * DAY, t + 20 * DAY, "2025.40.4"),
    ];
    k.db.upsert(k.car, &ups).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.40.4", "2025.40.4"], "{}", u["items"]);
}

/// TeslaFi's window begins and ends where TeslaMate's side is shown, and TeslaMate's install lies in between where
/// TeslaFi's side is shown: TeslaMate's row is not listed there, so TeslaFi's is. The install never goes from the list.
#[test]
fn an_install_is_listed_when_the_side_shown_changes_inside_the_window() {
    let k = kit();
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let t = T0 - 90 * DAY;
    let (mut rows, mut states) = (Vec::new(), Vec::new());
    // three stretches of five days both imports have, twenty days apart; the side with more drives is shown in each
    for (block, more) in [(0u64, tm), (1, tf), (2, tm)] {
        for d in 0..5u64 {
            let day = block * 20 + d;
            let (n, a) = (day as i64 + 1, t + day * DAY + 8 * H);
            let odo = 1000.0 + day as f64 * 60.0;
            rows.push(drive(&k, tm, n, a, a + H, odo, 30.0));
            rows.push(drive(&k, tf, n, a + MIN, a + H, odo, 30.0));
            rows.push(drive(&k, more, n + 100, a + 6 * H, a + 7 * H, odo + 30.0, 30.0));
            states.push(state(&k, tm, n, a - 8 * H, a + 16 * H));
            states.push(state(&k, tf, n, a - 8 * H, a + 16 * H));
        }
    }
    k.db.upsert(k.car, &rows).unwrap();
    k.db.upsert(k.car, &states).unwrap();
    let installed = t + 22 * DAY;
    k.db.upsert(k.car, &[update(&k, tm, 1, installed, installed + 20 * MIN, "2025.40.4")]).unwrap();
    k.db.upsert(k.car, &[update(&k, tf, 1, t + 4 * DAY + 12 * H, t + 41 * DAY, "2025.40.4")]).unwrap();
    let u = listed(&k);
    assert_eq!(versions(&u), ["2025.40.4"], "{}", u["items"]);
    assert_eq!(u["items"][0]["detected_by"], "teslafi", "{}", u["items"]);
}

/// Eight days both imports have, TeslaMate's side shown (it has the evenings too): each day a drive of 60 km from
/// 08:00 and one of 40 km from 18:00, and a charge at night. With `hole`, TeslaMate lacks what the car did at noon of
/// the fourth day: its evening drive begins 30 km and 30 % further on than its morning one ended.
fn two_imports(k: &Kit, hole: bool) {
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let (mut drives, mut charges, mut states) = (Vec::new(), Vec::new(), Vec::new());
    for d in 0..8u64 {
        let (t, odo, n) = (noon(d) - 12 * H, 1000.0 + 100.0 * d as f64, d as i64 + 1);
        let holed = hole && d == 3;
        drives.push(with_soc(drive(k, tm, n, t + 8 * H, t + 9 * H, odo, 60.0), 80.0, 60.0));
        drives.push(with_soc(drive(k, tf, n, t + 8 * H + MIN, t + 9 * H, odo, 60.0), 80.0, 60.0));
        let (km, soc) = if holed { (90.0, (90.0, 80.0)) } else { (60.0, (60.0, 45.0)) };
        drives.push(with_soc(drive(k, tm, n + 100, t + 18 * H, t + 19 * H, odo + km, 100.0 - km), soc.0, soc.1));
        if !holed {
            for (source, late) in [(tm, 0), (tf, MIN)] {
                let mut ch = charge(k, source, n, t + 20 * H + late, t + 22 * H, 25.0);
                (ch.start_soc, ch.end_soc) = (Some(45.0), Some(80.0));
                charges.push(ch);
            }
        }
        states.push(state(k, tm, n, t, t + DAY));
        states.push(state(k, tf, n, t, t + DAY));
    }
    k.db.upsert(k.car, &drives).unwrap();
    k.db.upsert(k.car, &charges).unwrap();
    k.db.upsert(k.car, &states).unwrap();
}

/// Noon of the made-up day `d`.
fn noon(d: u64) -> u64 {
    T0 - 40 * DAY + d * DAY + 12 * H
}

fn with_soc(d: model::Drive, from: f64, to: f64) -> model::Drive {
    model::Drive { start_soc: Some(from), end_soc: Some(to), ..d }
}

/// What TeslaFi alone has of the hole: a drive of 30 km at noon, then a charge.
fn lone_rows(k: &Kit) -> (model::Drive, model::Charge) {
    let tf = Source::Teslafi;
    let d = with_soc(drive(k, tf, 50, noon(3), noon(3) + H, 1360.0, 30.0), 60.0, 50.0);
    let mut ch = charge(k, tf, 50, noon(3) + 2 * H, noon(3) + 4 * H, 28.0);
    (ch.start_soc, ch.end_soc) = (Some(50.0), Some(90.0));
    (d, ch)
}

/// The ids of the drives and of the charges the lists show, estimates too.
fn ids(k: &Kit) -> (Vec<String>, Vec<String>) {
    let page = Paging::first(100);
    let drives = query::drives::drives(&k.engine, k.car, &Default::default(), &page).unwrap().body.items;
    let charges = query::charges::car_charges(&k.engine, k.car, &Default::default(), &page).unwrap().items;
    (drives.into_iter().map(|d| d.id).collect(), charges.into_iter().map(|c| c.id).collect())
}

/// How many drives and charges the lists, `/totals`, the statistics of every day and `/overlaps` say: all the same.
fn counted(k: &Kit) -> (usize, usize) {
    let (drives, charges) = ids(k);
    let n = (drives.len(), charges.len());
    let t = j(&query::reports::totals(&k.engine, k.car, None).unwrap());
    assert_eq!((t["drives"].clone(), t["charges"].clone()), (json!(n.0), json!(n.1)), "{t}");
    assert_eq!(t["charges_not_logged"], 0, "{t}");
    let days: Vec<_> = (0..8).map(|d| day(k, noon(d) - 12 * H)).collect();
    let sum = |v: Vec<&Value>| v.into_iter().filter_map(Value::as_u64).sum::<u64>() as usize;
    assert_eq!((sum(days.iter().map(|d| &d.0).collect()), sum(days.iter().map(|d| &d.2).collect())), n, "{days:?}");
    let o = overlaps(k);
    let imports: Vec<&Value> = o.iter().filter(|o| o["kind"] == "imports").collect();
    assert_eq!(imports.len(), 1, "{o:?}");
    assert_eq!(imports[0]["shown_source"], "import:teslamate");
    if o.len() == 1 {
        let said = &imports[0]["imported"];
        let live = &imports[0]["live"];
        let both = |w: &str| said[w].as_u64().unwrap() + live[w].as_u64().unwrap();
        assert_eq!((both("drives") as usize, both("charges") as usize), n, "{o:?}");
    }
    n
}

/// A drive and a charge that only the import not shown has fill the hole of the one shown: in every list and total,
/// once, with no estimate beside them. They come and go with the import that has them.
#[test]
fn what_only_the_hidden_import_logged_is_shown_where_the_other_has_a_hole() {
    let k = kit();
    two_imports(&k, true);
    assert_eq!(counted(&k), (16, 7));
    let (d, ch) = lone_rows(&k);
    k.db.upsert(k.car, std::slice::from_ref(&d)).unwrap();
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    assert_eq!(counted(&k), (17, 8));
    let (drives, charges) = ids(&k);
    assert!(drives.contains(&d.id.to_string()) && charges.contains(&ch.id.to_string()));
    assert_eq!(day(&k, noon(3) - 12 * H), (json!(3), json!(100.0), json!(1), json!(28.0)));
    let t = j(&query::reports::totals(&k.engine, k.car, Some("import")).unwrap());
    assert_eq!((t["drives"].clone(), t["charges"].clone()), (json!(17), json!(8)), "of the imports alone too: {t}");
    let tl = query::timeline::TimelineQuery {
        period: Period::new(Some(noon(3)), Some(noon(3) + 5 * H)),
        kinds: Some("drive,charge".into()),
        ..Default::default()
    };
    let tl = j(&query::timeline::timeline(&k.engine, k.car, &tl, &Paging::default()).unwrap());
    assert_eq!(tl["items"].as_array().map(Vec::len), Some(2), "{tl}");

    // TeslaFi saw a version change some time around it: still a row of the side not shown
    let ups = [
        update(&k, Source::Teslamate, 1, noon(1), noon(1) + 20 * MIN, "2025.36.1"),
        update(&k, Source::Teslafi, 1, noon(2), noon(4), "2025.40.4"),
    ];
    k.db.upsert(k.car, &ups).unwrap();
    assert_eq!(versions(&listed(&k)), ["2025.36.1"]);

    k.db.delete::<model::Drive>(k.car, &[d.id]).unwrap();
    k.db.delete::<model::Charge>(k.car, &[ch.id]).unwrap();
    assert_eq!(counted(&k), (16, 7), "gone with the import's rows");
}

/// TeslaFi's rows stored hours off: copies of what is shown, standing where nothing else is, with a hole and without.
#[test]
fn a_copy_at_a_wrong_time_stays_hidden() {
    for hole in [false, true] {
        let k = kit();
        two_imports(&k, hole);
        let before = counted(&k);
        let tf = Source::Teslafi;
        let morning = with_soc(drive(&k, tf, 60, noon(3), noon(3) + H, 1300.0, 60.0), 80.0, 60.0);
        let evening = with_soc(drive(&k, tf, 61, noon(5) + 2 * H, noon(5) + 3 * H, 1560.0, 40.0), 60.0, 45.0);
        k.db.upsert(k.car, &[morning, evening]).unwrap();
        let mut night = charge(&k, tf, 62, noon(3) + 2 * H, noon(3) + 4 * H, 25.0);
        (night.start_soc, night.end_soc) = (Some(45.0), Some(80.0));
        k.db.upsert(k.car, &[night]).unwrap();
        assert_eq!(counted(&k), before, "hole: {hole}");
    }
}

/// TeslaFi has one drive in two parts, at its time and hours off: neither part is a drive of its own.
#[test]
fn the_parts_of_a_drive_split_by_one_import_stay_hidden() {
    let k = kit();
    two_imports(&k, true);
    let at = noon(2) - 4 * H;
    let part = |n: i64, t: u64, km: f64| drive(&k, Source::Teslafi, n, t, t + 25 * MIN, 1200.0 + km, 30.0);
    k.db.delete::<model::Drive>(k.car, &[id_of(&k, Source::Teslafi, 3, 0)]).unwrap();
    k.db.upsert(k.car, &[part(70, at, 0.0), part(71, at + 30 * MIN, 30.0)]).unwrap();
    k.db.upsert(k.car, &[part(72, noon(2), 0.0), part(73, noon(2) + H, 30.0)]).unwrap();
    assert_eq!(counted(&k), (16, 7));
}

/// The owner chose TeslaMate there, the side shown at first too: TeslaMate's rows and no other.
#[test]
fn a_side_the_owner_chose_is_shown_alone() {
    let k = kit();
    two_imports(&k, true);
    let (d, ch) = lone_rows(&k);
    k.db.upsert(k.car, &[d]).unwrap();
    k.db.upsert(k.car, &[ch]).unwrap();
    assert_eq!(counted(&k), (17, 8));
    let id = overlaps(&k)[0]["id"].as_str().unwrap().to_string();
    query::system::set_overlap(&k.engine, k.car, &id, "import:teslamate", None).unwrap();
    assert_eq!(counted(&k), (16, 7));
}

/// The car's own log of the drive comes later: it is that drive, and the import's row of it is hidden again. The
/// charge after it still is the import's alone.
#[test]
fn a_live_row_of_it_written_later_takes_its_place() {
    let k = kit();
    two_imports(&k, true);
    let (d, ch) = lone_rows(&k);
    k.db.upsert(k.car, std::slice::from_ref(&d)).unwrap();
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    assert_eq!(counted(&k), (17, 8));
    let live = drive(&k, Source::Live, 0, noon(3) + MIN, noon(3) + H - MIN, 1360.0, 30.0);
    let live = with_soc(live, 60.0, 50.0);
    k.db.upsert(k.car, std::slice::from_ref(&live)).unwrap();
    assert_eq!(counted(&k), (17, 8));
    let (drives, charges) = ids(&k);
    assert!(drives.contains(&live.id.to_string()) && !drives.contains(&d.id.to_string()), "{drives:?}");
    assert!(charges.contains(&ch.id.to_string()));
}

/// TeslaMate's odometer moved 1 km between two drives, and the battery rose: an estimated charge. TeslaFi's drive of
/// that km does not take the estimate away.
#[test]
fn a_drive_of_a_km_leaves_an_estimated_charge_beside_it() {
    let k = kit();
    two_imports(&k, false);
    let (tm, tf) = (Source::Teslamate, Source::Teslafi);
    let night = [id_of(&k, tm, 3, 0), id_of(&k, tf, 3, 0)];
    k.db.delete::<model::Charge>(k.car, &night).unwrap();
    let evening = drive(&k, tm, 103, noon(2) + 6 * H, noon(2) + 7 * H, 1260.0, 39.0);
    k.db.upsert(k.car, &[with_soc(evening, 60.0, 45.0)]).unwrap();
    let estimated = || j(&query::reports::totals(&k.engine, k.car, None).unwrap())["charges_not_logged"].clone();
    let before = ids(&k);
    assert_eq!((before.0.len(), estimated()), (16, json!(1)));
    let moved = drive(&k, tf, 50, noon(2) + 8 * H, noon(2) + 8 * H + 5 * MIN, 1299.0, 1.0);
    k.db.upsert(k.car, &[moved]).unwrap();
    assert_eq!((ids(&k), estimated()), (before, json!(1)));
}

/// The last charge both imports' time has is TeslaFi's alone: with nothing after it, it is not shown and not priced.
/// A live drive days later shows it, and it gets its place's price with no restart.
#[test]
fn a_charge_shown_by_a_later_row_gets_its_price() {
    use query::places::{Asker, Draft, Price};
    let k = kit();
    two_imports(&k, false);
    let home = Draft {
        name: "Made-up spot".into(),
        kind: "home".into(),
        lat: -30.0,
        lon: -140.0,
        radius_m: 100.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    let price = Price {
        currency: "EUR".into(),
        per_kwh: Some(0.3),
        per_minute: None,
        rates: Vec::new(),
        session_fee: None,
        tiers: None,
    };
    query::places::create(&k.engine, &Asker::admin(vec![k.car]), home.with_price(Some(price))).unwrap();
    let mut ch = charge(&k, Source::Teslafi, 50, noon(7) + 10 * H + 30 * MIN, noon(7) + 11 * H + 30 * MIN, 10.0);
    (ch.start_soc, ch.end_soc) = (Some(80.0), Some(95.0));
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    k.engine.place_costs_soon();
    k._rt.block_on(k.engine.idle());
    assert_eq!(counted(&k), (16, 8));
    let cost = || query::charges::charge(&k.engine, k.car, ch.id).ok().and_then(|c| c.charge.cost).map(|c| c.amount);
    assert_eq!(cost(), None);
    let live = drive(&k, Source::Live, 0, noon(9), noon(9) + H, 1800.0, 30.0);
    k.db.upsert(k.car, &[with_soc(live, 95.0, 85.0)]).unwrap();
    assert!(ids(&k).1.contains(&ch.id.to_string()));
    k._rt.block_on(k.engine.idle());
    assert_eq!(cost(), Some(3.0), "10 kWh at 0.30");
}

/// The owner had the import shown over live history that has grown since: the live rows past the end it had then are
/// hidden too, and do not hide the drive only TeslaFi's import has beside them.
#[test]
fn a_live_row_hidden_by_a_choice_does_not_hide_the_imports() {
    let k = kit();
    two_imports(&k, true);
    let (d, ch) = lone_rows(&k);
    k.db.upsert(k.car, std::slice::from_ref(&d)).unwrap();
    k.db.upsert(k.car, std::slice::from_ref(&ch)).unwrap();
    let from = noon(0) - 12 * H;
    k.db.upsert(k.car, &[state(&k, Source::Live, 0, from, noon(2))]).unwrap();
    query::system::set_overlap(&k.engine, k.car, &format!("overlap:{from}"), "import", None).unwrap();
    assert_eq!(counted(&k), (17, 8));
    k.db.upsert(k.car, &[state(&k, Source::Live, 0, noon(2), noon(7))]).unwrap();
    let live = drive(&k, Source::Live, 0, noon(3) + MIN, noon(3) + H - MIN, 1360.0, 30.0);
    k.db.upsert(k.car, &[with_soc(live, 60.0, 50.0)]).unwrap();
    assert_eq!(counted(&k), (17, 8));
    assert!(ids(&k).0.contains(&d.id.to_string()), "the import's, once");
}
