//! Rows with no saved place and no address of their own (TeslaFi's import and the live rows keep none) are named when
//! read: a charge matched to a Supercharger invoice by its site ("Tesla Supercharger, <site>", as TeslaMate's names
//! read), else by the offline town list; a drive's ends by the town list. A stored address or a saved place always
//! wins, nothing is written, and a charge matched to an invoice later is named by it at once. Made-up data only: a
//! made-up country (XA), made-up towns and sites.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::invoices::Session;
use engine::{Engine, Options, query};
use model::{Charge, ChargeKind, Drive, Position, Source};
use serde_json::{Value, json};
use std::sync::Arc;

/// 2026-03-02 09:00 UTC: in the past, so every row has ended.
const T0: u64 = 1_772_442_000_000;
const MIN: u64 = 60_000;
const H: u64 = 3_600_000;
/// A made-up town on the open sea, and a spot in it.
const TOWN: (f64, f64) = (10.0, -30.0);
const NEAR: (f64, f64) = (10.01, -30.01);
/// Far from every town of the list (no name).
const FAR: (f64, f64) = (-40.0, 100.0);
/// Some 90 km from the town (a name reaches 50): no name, and near enough to drive there.
const BEYOND: (f64, f64) = (10.81, -30.01);

struct Kit {
    _dir: tempfile::TempDir,
    engine: Engine,
    db: db::Db,
    car: u32,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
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
            created_ms: 0,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    Kit { _dir: dir, engine, db, car }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// A made-up town list: one town, in a made-up region of a made-up country.
fn towns() -> Arc<places::geocode::OfflineGeocoder> {
    let row = format!(
        "1\tTestville\tTestville\tTestvillex\t{}\t{}\tP\tPPL\tXA\t\t01\t\t\t\t1200\t\t300\tEtc/UTC\t2024-01-01\n",
        TOWN.0, TOWN.1
    );
    let admin = "XA.01\tMade-up Region\tMade-up Region\t1\n";
    Arc::new(places::geocode::OfflineGeocoder::from_readers(row.as_bytes(), Some(admin.as_bytes())).unwrap().0)
}

fn pos(t_ms: u64, (lat, lon): (f64, f64)) -> Position {
    Position { t_ms, lat, lon, ..Position::default() }
}

fn charge(car: u32, n: i64, start: u64, at: (f64, f64), source: Source) -> Charge {
    Charge {
        id: engine::importer::imported_id_of(source, car, n),
        car,
        start_ms: start,
        end_ms: start + 30 * MIN,
        position: Some(pos(start, at)),
        place: None,
        address: None,
        kind: Some(ChargeKind::Dc),
        charger_phases_max: None,
        charger_voltage_max_v: None,
        energy_added_kwh: Some(30.0),
        energy_used_kwh: None,
        start_soc: Some(20.0),
        end_soc: Some(70.0),
        start_range_km: None,
        end_range_km: None,
        power_max_kw: Some(150.0),
        outside_temp_avg_c: None,
        battery_temp_avg_c: None,
        cost: None,
        energy_spans: None,
        source,
        inputs: Default::default(),
        rules_version: 0,
    }
}

fn drive(car: u32, n: i64, start: u64, from: (f64, f64), to: (f64, f64), source: Source) -> Drive {
    Drive {
        id: engine::importer::imported_id_of(source, car, n),
        car,
        start_ms: start,
        end_ms: start + 20 * MIN,
        start: Some(pos(start, from)),
        end: Some(pos(start + 20 * MIN, to)),
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(1000.0),
        end_odometer_km: Some(1005.0),
        distance_km: Some(5.0),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: Some(1.0),
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source,
        inputs: Default::default(),
        rules_version: 0,
    }
}

fn session(key: &str, car: u32, start: u64, site: Option<&str>) -> Session {
    Session {
        key: key.into(),
        source: "tesla".into(),
        account: "ta1".into(),
        vehicle: Some("tv1".into()),
        car: Some(car),
        invoice_id: Some(format!("made-up-{key}")),
        invoice_name: None,
        site: site.map(str::to_string),
        lat: None,
        lon: None,
        country_code: Some("XA".into()),
        start_ms: start + 2 * MIN,
        end_ms: start + 31 * MIN,
        total: Some(12.5),
        currency: Some("USD".into()),
        kwh_billed: Some(31.0),
        minutes_billed: None,
        fees: Vec::new(),
        first_seen_ms: 0,
        updated_ms: 0,
        pdf: false,
        pdf_bytes: 0,
        pdf_read: 0,
        taxed: None,
    }
}

fn j<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap()
}

/// A charge's `(place name, address)` in the charges list, its page and the DC curve's label.
fn charge_names(k: &Kit, id: u64) -> (Value, Value, Value) {
    let page =
        j(&query::charges::car_charges(&k.engine, k.car, &Default::default(), &query::Paging::default()).unwrap());
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(id.to_string()))
        .unwrap_or_else(|| panic!("{id} listed: {page}"))
        .clone();
    let detail = j(&query::charges::charge(&k.engine, k.car, id).unwrap());
    assert_eq!(detail["address"], row["address"], "the page names it as the list does");
    let curve = j(&query::charges::dc_curve(&k.engine, k.car, &query::Period::all(), None, None).unwrap());
    let label = curve["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["charge"] == json!(id.to_string()))
        .map_or(Value::Null, |s| s["label"].clone());
    (row["place"]["name"].clone(), row["address"]["short"].clone(), label)
}

#[test]
fn an_imported_supercharger_charge_is_named_by_its_invoice_else_its_town() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    let tf = Source::Teslafi;
    let invoiced = charge(k.car, 1, T0, NEAR, tf);
    let later = charge(k.car, 2, T0 + 3 * H, NEAR, tf);
    let far = charge(k.car, 3, T0 + 6 * H, FAR, tf);
    k.db.upsert(k.car, &[invoiced.clone(), later.clone(), far.clone()]).unwrap();
    let before = (k.db.get::<Charge>(k.car, invoiced.id).unwrap(), k.db.get::<Charge>(k.car, later.id).unwrap());

    // no invoice and no town list: nothing names them (the page shows their position)
    assert_eq!(charge_names(&k, invoiced.id), (Value::Null, Value::Null, json!("Fast charger")));

    // the invoice's site names its charge at once, as TeslaMate's names read
    k.engine.invoice_upsert(&[session("tesla-1", k.car, T0, Some("Testville, XA - Made-up Road"))]).unwrap();
    let name = json!("Tesla Supercharger, Testville, XA - Made-up Road");
    assert_eq!(charge_names(&k, invoiced.id), (Value::Null, name.clone(), name.clone()));
    assert_eq!(charge_names(&k, later.id).1, Value::Null, "an unmatched charge with no town list has no name");

    // the town list names the rest; the invoice's site still wins for its charge; one far from any town has none
    k.engine.set_offline_towns(Some(towns()));
    assert_eq!(charge_names(&k, invoiced.id).1, name);
    let town = json!("Testville, Made-up Region, XA");
    assert_eq!(charge_names(&k, later.id), (Value::Null, town.clone(), town));
    assert_eq!(charge_names(&k, far.id).1, Value::Null);

    // matched later: named by the invoice from then on (the curve kept from before is not sent again)
    k.engine.invoice_upsert(&[session("tesla-2", k.car, later.start_ms, Some("Otherton Supercharger"))]).unwrap();
    assert_eq!(
        charge_names(&k, later.id),
        (Value::Null, json!("Otherton Supercharger"), json!("Otherton Supercharger"))
    );

    // a session naming no site leaves the town
    k.engine.invoice_upsert(&[session("tesla-3", k.car, far.start_ms, None)]).unwrap();
    assert_eq!(charge_names(&k, far.id).1, Value::Null);

    // nothing was written into the rows
    assert_eq!((k.db.get::<Charge>(k.car, invoiced.id).unwrap(), k.db.get::<Charge>(k.car, later.id).unwrap()), before);
}

#[test]
fn a_stored_address_or_a_saved_place_is_never_named_over() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.set_offline_towns(Some(towns()));
    let tm =
        Charge { address: Some("1 Made-up Street, Testville".into()), ..charge(k.car, 1, T0, NEAR, Source::Teslamate) };
    let at_place = charge(k.car, 2, T0 + 3 * H, FAR, Source::Teslamate);
    k.db.upsert(k.car, &[tm.clone(), at_place.clone()]).unwrap();
    let place = query::places::Draft {
        name: "Made-up Garage".into(),
        kind: "charger".into(),
        lat: FAR.0,
        lon: FAR.1,
        radius_m: 150.0,
        time_zone: Some("UTC".into()),
        prices: Vec::new(),
        price_at: None,
    };
    query::places::create(&k.engine, &query::places::Asker::admin(vec![k.car]), place).unwrap();
    // both matched to sessions that name a site: neither is named by it
    k.engine
        .invoice_upsert(&[
            session("tesla-1", k.car, tm.start_ms, Some("Testville, XA - Made-up Road")),
            session("tesla-2", k.car, at_place.start_ms, Some("Farton, XA")),
        ])
        .unwrap();
    let street = json!("1 Made-up Street, Testville");
    assert_eq!(charge_names(&k, tm.id), (Value::Null, street.clone(), street));
    let garage = json!("Made-up Garage");
    assert_eq!(charge_names(&k, at_place.id), (garage.clone(), Value::Null, garage));
}

/// A drive's `(start, end)` labels in the drives list, checked against its page.
fn drive_labels(k: &Kit, id: u64) -> (Value, Value) {
    let page = j(&query::drives::drives(&k.engine, k.car, &Default::default(), &query::Paging::default()).unwrap());
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(id.to_string()))
        .unwrap_or_else(|| panic!("{id} listed: {page}"))
        .clone();
    let detail = j(&query::drives::drive(&k.engine, k.car, id, None).unwrap());
    assert_eq!((&detail["start"], &detail["end"]), (&row["start"], &row["end"]), "the page names it as the list does");
    assert_eq!(row["start"]["label"], row["start"]["address"]["short"]);
    (row["start"]["label"].clone(), row["end"]["label"].clone())
}

#[test]
fn an_imported_drives_ends_are_named_by_their_town() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    // (95 km in an hour and a quarter)
    let end = T0 + 75 * MIN;
    let tf = Drive {
        end_ms: end,
        end: Some(pos(end, BEYOND)),
        end_odometer_km: Some(1095.0),
        distance_km: Some(95.0),
        energy_used_kwh: Some(17.0),
        ..drive(k.car, 1, T0, NEAR, BEYOND, Source::Teslafi)
    };
    let kept = Drive {
        start_address: Some("1 Made-up Street, Testville".into()),
        end_address: None,
        ..drive(k.car, 2, T0 + 3 * H, NEAR, NEAR, Source::Teslafi)
    };
    // (another ocean 20 minutes later: one of its ends is wrong, and nothing says which)
    let odd = drive(k.car, 3, T0 + 6 * H, NEAR, FAR, Source::Teslafi);
    k.db.upsert(k.car, &[tf.clone(), kept.clone(), odd.clone()]).unwrap();
    let stored = k.db.get::<Drive>(k.car, tf.id).unwrap();

    // no town list: no names
    assert_eq!(drive_labels(&k, tf.id), (Value::Null, Value::Null));
    k.engine.set_offline_towns(Some(towns()));
    let town = json!("Testville, Made-up Region, XA");
    assert_eq!(drive_labels(&k, tf.id), (town.clone(), Value::Null), "an end far from every town has none");
    assert_eq!(drive_labels(&k, kept.id), (json!("1 Made-up Street, Testville"), town), "a stored address stays");
    assert_eq!(drive_labels(&k, odd.id), (Value::Null, Value::Null), "ends no car can have both name no place");
    assert_eq!(k.db.get::<Drive>(k.car, tf.id).unwrap(), stored, "nothing written");
}

/// The label of the charging-places row at a spot (no saved place there).
fn spot_label(k: &Kit) -> Value {
    let page =
        j(&query::charges::charging_places(&k.engine, &[k.car], &Default::default(), None, &query::Paging::default())
            .unwrap());
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "one spot: {page}");
    items[0]["label"].clone()
}

#[test]
fn a_charging_spot_is_labelled_by_its_surest_name_not_its_oldest_charge() {
    let rt = rt();
    let _in = rt.enter();
    let k = kit();
    k.engine.set_offline_towns(Some(towns()));
    let tf = Source::Teslafi;
    // the oldest charge there has no invoice (before the invoice history): named by its town
    let oldest = charge(k.car, 1, T0, NEAR, tf);
    k.db.upsert(k.car, std::slice::from_ref(&oldest)).unwrap();
    assert_eq!(spot_label(&k), json!("Testville, Made-up Region, XA"));

    // a later one matched to an invoice names the spot as the list names it
    let matched = charge(k.car, 2, T0 + 3 * H, NEAR, tf);
    k.db.upsert(k.car, std::slice::from_ref(&matched)).unwrap();
    k.engine
        .invoice_upsert(&[session("tesla-1", k.car, matched.start_ms, Some("Testville, XA - Made-up Road"))])
        .unwrap();
    let site = json!("Tesla Supercharger, Testville, XA - Made-up Road");
    assert_eq!(spot_label(&k), site);

    // and a newer one with only its town does not take it back
    let newest = charge(k.car, 3, T0 + 6 * H, NEAR, tf);
    k.db.upsert(k.car, &[newest]).unwrap();
    assert_eq!(spot_label(&k), site);
}
