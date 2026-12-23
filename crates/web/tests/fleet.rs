#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Fleet and cars through the real router (web::testkit), over an engine on a made-up fleet: three cars with
//! made-up VINs and newest values, of which a watch account sees one.

use engine::Engine;
use model::{Car, CarId, Now, Sample, State, VinInfo};
use serde_json::{Value, json};
use std::sync::Arc;
use web::testkit::{Client, TestServer};

struct Fleet {
    s: TestServer,
    engine: Engine,
    _dir: tempfile::TempDir,
}

fn made_up_car(name: &str, model: char, year: u16, serial: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        // a made-up VIN prefix (the first 11 characters, plant F; no serial)
        vin: Some(VinInfo {
            vin_prefix: format!("5YJ{model}{serial}F"),
            model: Some(model),
            year: Some(year),
            plant: Some('F'),
            via: 0x405,
        }),
        profile_setting: None,
        time_zone: "Europe/Amsterdam".into(),
        time_zone_typed: Some(true),
        efficiency_wh_km: None,
        created_ms: 1_790_000_000_000,
        inputs: Default::default(),
    }
}

fn now_of(car: CarId, at_ms: u64, state: State, driving: bool, soc: f64, charging: bool) -> Now {
    let sample = Sample {
        t_ms: at_ms,
        soc: Some(soc),
        range_km: Some(soc * 4.5),
        ideal_range_km: Some(soc * 4.9),
        charging: Some(charging),
        charge_power_kw: charging.then_some(11.0),
        tpms_bar: [Some(2.9), Some(2.9), Some(if soc < 10.0 { 2.0 } else { 2.9 }), Some(2.9)],
        ..Sample::default()
    };
    Now {
        range_estimated_km: None,
        healthy: None,
        car,
        at_ms,
        state: Some(state),
        driving,
        sample,
        place: None,
        ..Now::default()
    }
}

/// Cars c1 (driving, fresh), c2 (charging, fresh) and c3 (asleep for two days, a low tyre and a low battery).
async fn fleet() -> Fleet {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let now = (accounts::system_clock())();
    let a = db.create_car(made_up_car("Blue", 'Y', 2024, "GCEK0R")).unwrap();
    let b = db.create_car(made_up_car("Red", '3', 2022, "E1EA7N")).unwrap();
    let c = db.create_car(made_up_car("Grey", 'S', 2023, "A1E26P")).unwrap();
    db.set_now(now_of(a.id, now - 5_000, State::Online, true, 64.0, false)).unwrap();
    db.set_now(now_of(b.id, now - 60_000, State::Online, false, 41.0, true)).unwrap();
    db.set_now(now_of(c.id, now - 2 * 86_400_000, State::Asleep, false, 7.0, false)).unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db, store, engine::Options::default());
    let ids: std::collections::HashSet<CarId> = [a.id, b.id, c.id].into_iter().collect();
    let e2 = engine.clone();
    let s = TestServer::start_with(move |b| b.cars(Arc::new(web::FixedCars(ids))).service(Arc::new(e2))).await;
    Fleet { s, engine, _dir: dir }
}

fn ids(v: &Value) -> Vec<String> {
    v["items"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect()
}

async fn all_pages(c: &mut Client, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = match &after {
            Some(a) => format!("{path}{sep}limit=1&after={a}"),
            None => format!("{path}{sep}limit=1"),
        };
        let r = c.get(&url).await;
        assert_eq!(r.status, 200, "{url}: {}", r.text());
        out.extend(ids(&r.json()));
        match r.json()["next"].as_str() {
            Some(n) => after = Some(n.to_string()),
            None => return out,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cars_list_pages_sorts_filters_and_hides_what_an_account_may_not_see() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;

    let r = admin.get("/api/v1/cars").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let list = r.json();
    assert_eq!(ids(&list), ["c1", "c2", "c3"], "newest activity first: {list}");
    assert_eq!(list["total"], json!(3));
    let one = &list["items"][0];
    for k in [
        "id",
        "name",
        "model",
        "year",
        "vin_prefix",
        "trim",
        "profile",
        "time_zone",
        "last_activity_ms",
        "now",
        "attention",
    ] {
        assert!(one.get(k).is_some(), "{k} missing: {one}");
    }
    for k in [
        "state",
        "since_ms",
        "at_ms",
        "received_ms",
        "smo_received_ms",
        "stale",
        "soc_pct",
        "usable_soc_pct",
        "range_km",
        "ideal_range_km",
        "place",
        "plugged",
        "charge_power_kw",
        "updating",
    ] {
        assert!(one["now"].get(k).is_some(), "now.{k} missing: {one}");
    }
    assert_eq!((one["model"].clone(), one["now"]["state"].clone()), (json!("Model Y"), json!("driving")));
    assert_eq!(list["items"][1]["now"]["state"], json!("charging"));
    assert_eq!(list["items"][2]["now"]["stale"], json!(true));
    assert!(list["items"][2]["attention"].as_array().unwrap().contains(&json!("low_battery")), "{list}");

    // paging by one keeps every car once, in the same order
    assert_eq!(all_pages(&mut admin, "/api/v1/cars").await, ["c1", "c2", "c3"]);
    assert_eq!(all_pages(&mut admin, "/api/v1/cars?sort=name").await, ["c1", "c3", "c2"]);
    assert_eq!(ids(&admin.get("/api/v1/cars?sort=soc").await.json()), ["c1", "c2", "c3"]);
    assert_eq!(ids(&admin.get("/api/v1/cars?sort=soc&dir=asc").await.json()), ["c3", "c2", "c1"]);
    // search (name, model, VIN prefix) and state; no total then
    let r = admin.get("/api/v1/cars?search=model%203").await.json();
    assert_eq!((ids(&r), r.get("total")), (vec!["c2".to_string()], None));
    assert_eq!(ids(&admin.get("/api/v1/cars?search=5yjs").await.json()), ["c3"]);
    assert_eq!(ids(&admin.get("/api/v1/cars?state=asleep").await.json()), ["c3"]);
    // bad values name the field; a cursor of another sort is refused
    assert!(admin.get("/api/v1/cars?state=flying").await.json()["error"]["fields"]["state"].is_string());
    assert_eq!(admin.get("/api/v1/cars?sort=colour").await.status, 400);
    let next = admin.get("/api/v1/cars?limit=1").await.json()["next"].as_str().unwrap().to_string();
    let r = admin.get(&format!("/api/v1/cars?sort=name&limit=1&after={next}")).await;
    assert_eq!((r.status, r.json()["error"]["fields"]["after"].is_string()), (400, true), "{}", r.text());
    // custom: the person's pins, then their order, then the rest by activity
    let r = admin.patch("/api/v1/me/preferences", json!({ "pinned_cars": ["c3"], "car_order": ["c2"] })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(all_pages(&mut admin, "/api/v1/cars?sort=custom").await, ["c3", "c2", "c1"]);
    // a cursor of the custom order is of that order: changed pins start the list again
    let next = admin.get("/api/v1/cars?sort=custom&limit=1").await.json()["next"].as_str().unwrap().to_string();
    assert_eq!(admin.get(&format!("/api/v1/cars?sort=custom&limit=1&after={next}")).await.status, 200);
    let r = admin.patch("/api/v1/me/preferences", json!({ "pinned_cars": ["c1"] })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.get(&format!("/api/v1/cars?sort=custom&limit=1&after={next}")).await;
    assert_eq!((r.status, r.json()["error"]["fields"]["after"].is_string()), (400, true), "{}", r.text());
    assert_eq!(all_pages(&mut admin, "/api/v1/cars?sort=custom").await, ["c1", "c2", "c3"]);
    // CSV: every row, not one page
    let r = admin.get("/api/v1/cars?format=csv&limit=1").await;
    assert_eq!(r.status, 200);
    let text = r.text();
    assert!(text.lines().count() == 4 && text.contains("now.soc_pct"), "{text}");

    // a watch account sees its one car only; the others are unknown to it
    let mut watch = f.s.watch(&mut admin, &[2]).await;
    let r = watch.get("/api/v1/cars").await.json();
    assert_eq!((ids(&r), r["total"].clone()), (vec!["c2".to_string()], json!(1)));
    assert_eq!(watch.get("/api/v1/cars/c1").await.json()["error"]["code"], json!("no_such_car"));
    assert_eq!(watch.get("/api/v1/cars/c9").await.json()["error"]["code"], json!("no_such_car"));
    // main_car and last_car: one car the account sees, or null; another's car is refused
    let r = admin.patch("/api/v1/me/preferences", json!({ "main_car": "c1", "last_car": "c3" })).await;
    assert_eq!((r.status, r.json()["main_car"].clone(), r.json()["last_car"].clone()), (200, json!("c1"), json!("c3")));
    let r = admin.patch("/api/v1/me/preferences", json!({ "main_car": null })).await;
    assert_eq!((r.json()["main_car"].clone(), r.json()["last_car"].clone()), (json!(null), json!("c3")));
    assert_eq!(admin.patch("/api/v1/me/preferences", json!({ "last_car": 3 })).await.status, 400);
    assert_eq!(admin.patch("/api/v1/me/preferences", json!({ "last_car": "c9" })).await.status, 422);
    let r = watch.patch("/api/v1/me/preferences", json!({ "last_car": "c1" })).await;
    assert_eq!((r.status, r.json()["error"]["fields"]["last_car"].is_string()), (422, true));
    let r = watch.patch("/api/v1/me/preferences", json!({ "last_car": "c2" })).await;
    assert_eq!((r.status, r.json()["last_car"].clone(), r.json()["main_car"].clone()), (200, json!("c2"), json!(null)));
    let s = watch.get("/api/v1/fleet/summary").await.json();
    assert_eq!(
        s,
        json!({ "cars": 1, "by_state": { "driving": 0, "charging": 1, "parked": 0, "asleep": 0, "unknown": 0 }, "stale": 0, "sold": 0 })
    );
    // (no log of c2 ever arrived: it is silent, as its health says; nothing of the other cars shows)
    let a = watch.get("/api/v1/fleet/attention").await.json();
    let own = watch.get("/api/v1/cars").await.json()["items"][0]["name"].clone();
    assert!(!a["items"].as_array().unwrap().is_empty(), "{a}");
    assert!(a["items"].as_array().unwrap().iter().all(|i| i["car"] == json!("c2") && i["name"] == own), "{a}");
    drop(f.engine);
}

/// A made-up drive brought in by an import.
fn imported_drive(car: CarId, start_ms: u64) -> model::Drive {
    let source = model::Source::Teslamate;
    model::Drive {
        id: engine::importer::imported_id_of(source, car, 1),
        car,
        start_ms,
        end_ms: start_ms + 20 * 60_000,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(1_000.0),
        end_odometer_km: Some(1_010.0),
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
        source,
        inputs: model::Inputs::NONE,
        rules_version: 0,
    }
}

/// A car that only has imported history (no CAN Bridge key, no upload token, never an upload) is not one whose
/// uploads stopped: nobody expects a log from it, so neither the fleet nor its health calls it silent. A car with
/// nothing at all still is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_that_only_has_imported_history_is_not_called_silent() {
    let f = fleet().await;
    f.engine.start().unwrap();
    let mut admin = f.s.admin().await;
    let silent = |a: &Value, car: &str| {
        a["items"].as_array().unwrap().iter().any(|i| i["car"] == json!(car) && i["code"] == json!("upload_silence"))
    };
    let a = admin.get("/api/v1/fleet/attention").await.json();
    assert!(silent(&a, "c1") && silent(&a, "c2"), "{a}");
    let h = admin.get("/api/v1/cars/c1/health").await.json();
    assert!(h["reasons"].as_array().unwrap().contains(&json!("upload_silence")), "{h}");

    f.engine.db().upsert(1, &[imported_drive(1, 1_780_000_000_000)]).unwrap();
    let a = admin.get("/api/v1/fleet/attention").await.json();
    assert!(!silent(&a, "c1"), "an import-only car: {a}");
    assert!(silent(&a, "c2"), "a car with nothing: {a}");
    let h = admin.get("/api/v1/cars/c1/health").await.json();
    assert!(!h["reasons"].as_array().unwrap().contains(&json!("upload_silence")), "{h}");
    let h = admin.get("/api/v1/cars/c2/health").await.json();
    assert!(h["reasons"].as_array().unwrap().contains(&json!("upload_silence")), "{h}");
    drop(f.engine);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fleet_summary_and_attention_count_every_car() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let s = admin.get("/api/v1/fleet/summary").await.json();
    assert_eq!(
        s,
        json!({ "cars": 3, "by_state": { "driving": 1, "charging": 1, "parked": 0, "asleep": 1, "unknown": 0 }, "stale": 1, "sold": 0 })
    );
    let a = admin.get("/api/v1/fleet/attention").await;
    assert_eq!(a.status, 200, "{}", a.text());
    let items = a.json()["items"].as_array().cloned().unwrap();
    // each with the name the list of cars gives its car
    let cars = admin.get("/api/v1/cars").await.json();
    for i in &items {
        let car = cars["items"].as_array().unwrap().iter().find(|c| c["id"] == i["car"]).unwrap();
        assert!(i["name"].is_string() && i["name"] == car["name"], "{i}");
    }
    let of = |car: &str| -> Vec<&str> {
        items.iter().filter(|i| i["car"] == json!(car)).map(|i| i["code"].as_str().unwrap()).collect()
    };
    // no log of these made-up cars ever arrived: each is silent (the rule of its health), c3's battery is low; a
    // tyre is not said against a pressure the server picked (the car's recommended one isn't read)
    assert_eq!((of("c1"), of("c2")), (vec!["upload_silence"], vec!["upload_silence"]), "{items:?}");
    assert_eq!(of("c3"), ["upload_silence", "low_battery"], "{items:?}");
    let silent = items.iter().find(|i| i["code"] == json!("upload_silence")).unwrap();
    assert_eq!(
        (silent["since_ms"].clone(), silent["detail"].clone()),
        (json!(null), json!({ "last_upload_ms": null }))
    );
    // when the battery went low is not known: not "since just now"
    let low = items.iter().find(|i| i["code"] == json!("low_battery")).unwrap();
    assert_eq!((low["since_ms"].clone(), low["detail"].clone()), (json!(null), json!({ "soc_pct": 7.0 })));
    // pages of one hold each item once
    let mut seen = 0;
    let mut after = String::new();
    loop {
        let r = admin.get(&format!("/api/v1/fleet/attention?limit=1{after}")).await.json();
        seen += r["items"].as_array().unwrap().len();
        match r["next"].as_str() {
            Some(n) => after = format!("&after={n}"),
            None => break,
        }
    }
    assert_eq!(seen, items.len());
    assert_eq!(admin.get("/api/v1/fleet/attention?limit=0").await.status, 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_is_changed_with_its_version_by_an_admin_only() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let r = admin.get("/api/v1/cars/c1").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let car = r.json();
    assert_eq!(car["version"], json!(1));
    // the CAN Bridge keys are an admin's to read, at /can-keys: not in the car
    assert!(car.get("keys").is_none() && car.get("preferred_key").is_none(), "{car}");
    assert_eq!(
        car["config"]["model"],
        json!({
            "value": "Model Y",
            "source": "vin",
            "sources": [{ "kind": "smo", "label": "Data from SMO" }],
        })
    );
    assert_eq!(car["config"]["paint"], json!({ "value": null, "source": null, "sources": [] }));
    for k in [
        "trim",
        "drivetrain",
        "performance_package",
        "pack_kwh_code",
        "wheel",
        "paint",
        "roof",
        "spoiler",
        "right_hand_drive",
        "map_region",
        "supercharging_access",
        "paint_color",
    ] {
        assert!(car["config"].get(k).is_some(), "config.{k}: {car}");
    }

    let r = admin
        .patch("/api/v1/cars/c1", json!({ "version": 1, "name": "  Blue Y  ", "time_zone": "America/Chicago", "config": { "paint": "Deep blue", "right_hand_drive": false } }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let c = r.json();
    assert_eq!(
        (c["name"].clone(), c["time_zone"].clone(), c["version"].clone()),
        (json!("Blue Y"), json!("America/Chicago"), json!(2))
    );
    assert_eq!(c["config"]["paint"], json!({ "value": "Deep blue", "source": "owner", "sources": [] }));
    assert_eq!(c["config"]["right_hand_drive"], json!({ "value": false, "source": "owner", "sources": [] }));
    assert_eq!(admin.get("/api/v1/cars").await.json()["items"][0]["name"], json!("Blue Y"));
    // a stale version changes nothing and says the current one
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 1, "name": "Other" })).await;
    assert_eq!(
        (r.status, r.code(), r.json()["error"]["version"].clone()),
        (409, Some("stale_version".into()), json!(2))
    );
    // forgetting a typed value
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 2, "config": { "paint": null } })).await;
    assert_eq!(r.json()["config"]["paint"], json!({ "value": null, "source": null, "sources": [] }), "{}", r.text());
    // wrong types are 400, broken rules 422, each named
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 3, "name": 5, "colour": "x" })).await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.json()["error"]["fields"]["name"].is_string() && r.json()["error"]["fields"]["colour"].is_string());
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 3, "time_zone": "Mars/Base", "name": "" })).await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    assert!(r.json()["error"]["fields"]["time_zone"].is_string() && r.json()["error"]["fields"]["name"].is_string());
    let r = admin.patch("/api/v1/cars/c1", json!({ "version": 3, "config": { "right_hand_drive": "yes" } })).await;
    assert!(r.json()["error"]["fields"]["config.right_hand_drive"].is_string(), "{}", r.text());
    assert_eq!(admin.patch("/api/v1/cars/c1", json!({ "name": "No version" })).await.status, 400);
    // no CSRF header: refused; an unknown car: 404
    let r = admin
        .request(
            "PATCH",
            "/api/v1/cars/c1",
            Some(br#"{"version":3,"name":"x"}"#),
            &[("X-Sentry-Mate", "0"), ("Content-Type", "application/json")],
        )
        .await;
    assert_eq!(r.code(), Some("csrf".into()));
    assert_eq!(admin.patch("/api/v1/cars/c9", json!({ "version": 1 })).await.code(), Some("no_such_car".into()));
    // recorded in the audit log, with the car
    let audit = admin.get("/api/v1/audit").await.json();
    assert!(
        audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == json!("car-changed") && a["car"] == json!("c1")),
        "{audit}"
    );

    // a watch account may read its car but not change it, and a hidden car is unknown to it
    let mut watch = f.s.watch(&mut admin, &[1]).await;
    let mine = watch.get("/api/v1/cars/c1").await.json();
    assert_eq!(mine["version"], json!(3));
    assert!(mine.get("keys").is_none() && mine.get("preferred_key").is_none(), "{mine}");
    assert_eq!(watch.patch("/api/v1/cars/c1", json!({ "version": 3, "name": "Mine" })).await.status, 403);
    // (a change is refused for the role before any car is looked at: a hidden car and an unknown one alike)
    let hidden = watch.patch("/api/v1/cars/c2", json!({ "version": 1, "name": "Mine" })).await;
    let unknown = watch.patch("/api/v1/cars/c9", json!({ "version": 1, "name": "Mine" })).await;
    assert_eq!((hidden.status, hidden.json()), (unknown.status, unknown.json()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cars_settings_keep_their_rules_and_the_consumption_factor_reaches_the_car() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let r = admin.get("/api/v1/cars/c2/settings").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.json(),
        json!({ "car": "c2", "time_zone": "Europe/Amsterdam", "version": 1,
                // what the build says (as its card does): a US VIN only hints at the usual pack
                "battery_chemistry": {
                    "setting": "auto", "detected": "lfp",
                    "evidence": "the usual pack for this build; a US VIN does not tell the chemistry: RWD (LFP) \
                                 (owners' BMS readings; brick count from 0x332)",
                },
                "free_supercharging": [], "capacity_new_kwh": null, "full_range_new_km": null,
                "warranty_threshold_pct": 70.0, "efficiency_wh_per_km_override": null, "software_version_typed": null,
                "import_gap_fill": null, "import_gap_fill_on": true, "pack_replaced_date": null, "pack_new_kwh": null,
                "default_price_per_kwh": null,
                // what the car's build (a US Model 3 RWD) gives when nothing is typed
                "capacity_new_kwh_default": 57.5, "full_range_new_km_default": 438.0,
                "efficiency_wh_per_km_default": 131.3, "defaults_source": "vehicle_info",
                // the car's data sources: the default order, nothing set up yet, no import
                "import_gap_fill_default": true,
                "source_order": ["smo", "tesla_api", "teslafi_api", "teslamate_local"],
                "source_order_default": ["smo", "tesla_api", "teslafi_api", "teslamate_local"],
                "inputs": [
                    { "kind": "smo", "label": "SMO", "on": false, "last_ms": null },
                    { "kind": "tesla_api", "label": "Tesla API", "on": false, "last_ms": null },
                    { "kind": "teslafi_api", "label": "TeslaFi", "on": false, "last_ms": null },
                    { "kind": "teslamate_local", "label": "local TeslaMate", "on": false, "last_ms": null },
                ],
                "imports": [] })
    );
    let r = admin
        .patch(
            "/api/v1/cars/c2/settings",
            json!({ "version": 1, "battery_chemistry": { "setting": "lfp" }, "capacity_new_kwh": 60.5,
                    "efficiency_wh_per_km_override": 140, "software_version_typed": " 2026.38.4 ",
                    "free_supercharging": [{ "from_date": "2026-03-01", "to_date": null }, { "from_date": "2025-01-01", "to_date": "2025-06-30" }] }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let s = r.json();
    assert_eq!(s["version"], json!(2));
    assert_eq!(s["battery_chemistry"]["setting"], json!("lfp"));
    assert_eq!((s["capacity_new_kwh"].clone(), s["software_version_typed"].clone()), (json!(60.5), json!("2026.38.4")));
    assert_eq!(s["free_supercharging"][0], json!({ "from_date": "2025-01-01", "to_date": "2025-06-30" }));
    assert_eq!(f.engine.db().car(2).unwrap().unwrap().efficiency_wh_km, Some(140.0), "the car's range figures use it");
    let r =
        admin.patch("/api/v1/cars/c2/settings", json!({ "version": 2, "efficiency_wh_per_km_override": null })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(f.engine.db().car(2).unwrap().unwrap().efficiency_wh_km, None, "back to what it was");
    // stale, rules, types
    let r = admin.patch("/api/v1/cars/c2/settings", json!({ "version": 1, "capacity_new_kwh": 70 })).await;
    assert_eq!((r.status, r.json()["error"]["version"].clone()), (409, json!(3)));
    let r = admin
        .patch(
            "/api/v1/cars/c2/settings",
            json!({ "version": 3, "capacity_new_kwh": 5, "warranty_threshold_pct": 99, "battery_chemistry": { "setting": "lead" },
                    "software_version_typed": "v12", "free_supercharging": [{ "from_date": "2025-02-01", "to_date": "2025-01-01" }] }),
        )
        .await;
    assert_eq!((r.status, r.code()), (422, Some("invalid".into())), "{}", r.text());
    let fields = r.json()["error"]["fields"].clone();
    for k in [
        "capacity_new_kwh",
        "warranty_threshold_pct",
        "battery_chemistry.setting",
        "software_version_typed",
        "free_supercharging.0.to_date",
    ] {
        assert!(fields[k].is_string(), "{k}: {fields}");
    }
    let r = admin
        .patch("/api/v1/cars/c2/settings", json!({ "version": 3, "free_supercharging": [{ "from_date": "2025-01-01", "to_date": null }, { "from_date": "2026-01-01" }] }))
        .await;
    assert!(r.json()["error"]["fields"]["free_supercharging"].is_string(), "overlap: {}", r.text());
    let r = admin
        .patch(
            "/api/v1/cars/c2/settings",
            json!({ "version": 3, "warranty_threshold_pct": null, "capacity_new_kwh": "60" }),
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.text());
    // an unknown part of the chemistry is refused, named, like any unknown field
    let r = admin
        .patch(
            "/api/v1/cars/c2/settings",
            json!({ "version": 3, "battery_chemistry": { "setting": "auto", "extra": 1 } }),
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.json()["error"]["fields"]["battery_chemistry.extra"].is_string(), "{}", r.text());
    assert_eq!(admin.get("/api/v1/cars/c2/settings").await.json()["version"], json!(3), "nothing changed");

    let mut watch = f.s.watch(&mut admin, &[2]).await;
    assert_eq!(watch.get("/api/v1/cars/c2/settings").await.json()["battery_chemistry"]["setting"], json!("lfp"));
    assert_eq!(
        watch.patch("/api/v1/cars/c2/settings", json!({ "version": 3, "capacity_new_kwh": 70 })).await.status,
        403
    );
    assert_eq!(watch.get("/api/v1/cars/c1/settings").await.code(), Some("no_such_car".into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notices_say_what_the_files_say() {
    let dir = tempfile::tempdir().unwrap();
    let rec = dir.path().join("RECOVERY-KEY.txt");
    std::fs::write(&rec, "made up").unwrap();
    let sources = web::resources::notices::Sources { recovery_file: Some(rec.clone()), ..Default::default() };
    let s = TestServer::start_with(move |b| b.service(Arc::new(sources))).await;
    let mut admin = s.admin().await;
    assert_eq!(s.client().get("/api/v1/notices").await.status, 401);
    let r = admin.get("/api/v1/notices").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let n = &r.json()["items"][0];
    assert_eq!(
        (n["code"].clone(), n["level"].clone(), n["fix_link"].clone()),
        (json!("recovery_key_unsaved"), json!("warning"), json!("/settings/server"))
    );
    assert!(n["message"].is_string() && n["since_ms"].is_u64(), "{n}");
    std::fs::remove_file(&rec).unwrap();
    assert_eq!(admin.get("/api/v1/notices").await.json(), json!({ "items": [], "next": null }));
    // the test server's own certificate (made by the server: valid for a very long time) is read, and says nothing
    let pem = std::fs::read_to_string(s.dir.path().join("data/tls/cert.pem")).unwrap();
    let after = web::resources::notices::not_after_ms(&pem).unwrap();
    assert!(after > s.app.now() + 3650 * 86_400_000, "{after}");
    let soon = web::resources::notices::notices(
        &web::resources::notices::Sources {
            certificate: Some(s.dir.path().join("data/tls/cert.pem")),
            ..Default::default()
        },
        after - 3 * 86_400_000,
    );
    assert_eq!(
        (soon[0].code, soon[0].detail.clone()),
        ("certificate_expiring", Some(json!({ "expires_ms": after, "days": 3 })))
    );
}

/// Damaged files kept of the accounts and the audit log are told to an admin who sees every car, while they are there;
/// the audit log still answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn damaged_files_of_the_accounts_and_the_audit_log_are_told() {
    let s = TestServer::start_with(|b| b.cars(Arc::new(web::FixedCars([1, 2].into_iter().collect())))).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let mut watch = s.watch(&mut admin, &[1]).await;
    let data = s.dir.path().join("data");
    std::fs::write(data.join("accounts/sessions.journal.damaged-1700000000000"), "made up").unwrap();
    std::fs::write(data.join("audit/2020-01.0001.log"), "made up, and long enough for a header").unwrap();
    let r = admin.get("/api/v1/notices").await.json();
    let of = |code: &str| r["items"].as_array().unwrap().iter().find(|n| n["code"] == code).cloned().unwrap();
    let (kept, audit) = (of("accounts_damaged"), of("audit_damaged"));
    assert_eq!((kept["level"].clone(), kept["since_ms"].clone()), (json!("warning"), json!(1_700_000_000_000u64)));
    assert_eq!(kept["detail"]["files"][0]["file"], "accounts/sessions.journal.damaged-1700000000000");
    assert_eq!(audit["level"], "error");
    assert_eq!(audit["detail"]["files"][0]["file"], "audit/2020-01.0001.log");
    for c in [&mut some, &mut watch] {
        let text = c.get("/api/v1/notices").await.text();
        assert!(!text.contains("accounts_damaged") && !text.contains("audit_damaged"), "{text}");
    }
    let log = admin.get("/api/v1/audit?limit=500").await;
    assert_eq!(log.status, 200, "{}", log.text());
    assert!(!log.json()["items"].as_array().unwrap().is_empty());
    std::fs::remove_file(data.join("accounts/sessions.journal.damaged-1700000000000")).unwrap();
    std::fs::remove_file(data.join("audit/2020-01.0001.log")).unwrap();
    assert!(!admin.get("/api/v1/notices").await.text().contains("_damaged"));
}

/// An account whose list of cars is missing is told to an admin who sees every car, until its cars are set again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_whose_list_of_cars_is_missing_is_told_until_it_is_set() {
    let s = TestServer::start_with(|b| b.cars(Arc::new(web::FixedCars([1, 2].into_iter().collect())))).await;
    let mut admin = s.admin().await;
    let mut some = s.admin_of(&mut admin, &[1]).await;
    s.watch(&mut admin, &[1]).await;
    assert!(!admin.get("/api/v1/notices").await.text().contains("account_cars_missing"));
    let all = admin.get("/api/v1/accounts").await.json();
    let watch = all["items"].as_array().unwrap().iter().find(|a| a["name"] == web::testkit::WATCH).cloned().unwrap();
    let id = watch["id"].as_str().unwrap();
    let file = s.dir.path().join(format!("data/accounts/cars-{}.sealed", id.strip_prefix('a').unwrap()));
    std::fs::remove_file(&file).unwrap();
    let r = admin.get("/api/v1/notices").await.json();
    let n = r["items"].as_array().unwrap().iter().find(|n| n["code"] == "account_cars_missing").cloned().unwrap();
    assert_eq!((n["level"].clone(), n["fix_link"].clone()), (json!("warning"), json!("/settings/server")));
    assert_eq!(n["detail"], json!({ "accounts": [{ "account": id, "name": web::testkit::WATCH }] }));
    assert!(!some.get("/api/v1/notices").await.text().contains("account_cars_missing"));
    let password = web::testkit::ADMIN_PASSWORD;
    let change = json!({ "version": watch["version"], "cars": ["c2"], "confirm_password": password });
    let r = admin.patch(&format!("/api/v1/accounts/{id}"), change).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(file.exists());
    assert!(!admin.get("/api/v1/notices").await.text().contains("account_cars_missing"));
}

async fn sign_in(s: &TestServer, name: &str, password: &str) -> Client {
    let mut c = s.client();
    let r = c.post("/api/v1/session", json!({ "name": name, "password": password })).await;
    assert_eq!(r.status, 200, "{name}: {}", r.text());
    c
}

/// The names of the accounts `c` is told of.
async fn account_names(c: &mut Client) -> Vec<String> {
    let all = c.get("/api/v1/accounts").await.json();
    all["items"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_string()).collect()
}

/// An account whose list of cars is missing is known to an admin who sees every car alone, and changed by them alone,
/// until its cars are set again: not known is not the same as given no car. An admin of some cars whose own list is
/// missing still finds their own account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_whose_list_of_cars_is_missing_is_managed_by_an_admin_of_every_car_alone() {
    let cars = || Arc::new(web::FixedCars([1, 2].into_iter().collect()));
    let (password, other) = (web::testkit::ADMIN_PASSWORD, "a long enough password here");
    let mut s = TestServer::start_with(|b| b.cars(cars())).await;
    let mut admin = s.admin().await;
    s.watch(&mut admin, &[1]).await;
    s.admin_of(&mut admin, &[2]).await;
    s.admin_named(&mut admin, "first", &[1]).await;
    let none = json!({ "name": "none", "password": other, "role": "watch", "cars": [],
                       "confirm_password": password });
    let r = admin.post("/api/v1/accounts", none).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let all = admin.get("/api/v1/accounts").await.json();
    let id_of = |name: &str| {
        let a = all["items"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap();
        a["id"].as_str().unwrap().to_string()
    };
    let (watch, fleet) = (id_of(web::testkit::WATCH), id_of("fleet"));
    let data = s.dir.path().join("data/accounts");
    let list_of = |id: &str| data.join(format!("cars-{}.sealed", id.strip_prefix('a').unwrap()));
    std::fs::remove_file(list_of(&watch)).unwrap();
    // (what the running server knows of it still counts: started again, it does not know)
    s.restart(|b| b.cars(cars())).await;
    let mut admin = s.sign_in_admin().await;
    let mut some = sign_in(&s, "fleet", other).await;
    let at = format!("/api/v1/accounts/{watch}");

    // an admin of some cars is not told of it, and changes nothing of it
    assert_eq!(account_names(&mut some).await, ["fleet", "none"]);
    let about = |log: &Value| {
        let target = json!(format!("account:{watch}"));
        log["items"].as_array().unwrap().iter().filter(|e| e["target"] == target).count()
    };
    assert!(about(&admin.get("/api/v1/audit?limit=500").await.json()) > 0);
    assert_eq!(about(&some.get("/api/v1/audit?limit=500").await.json()), 0);
    let version = admin.get(&at).await.json()["version"].clone();
    let sure = json!({ "confirm_password": other });
    let change = json!({ "version": version, "password": "a password set anew", "role": "admin", "cars": ["c2"],
                         "confirm_password": other });
    let answers = [
        some.get(&at).await,
        some.patch(&at, change).await,
        some.delete(&at, sure.clone()).await,
        some.delete(&format!("{at}/two-step"), sure).await,
    ];
    for (i, r) in answers.iter().enumerate() {
        assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_account")), "{i}: {}", r.text());
    }
    assert!(admin.get("/api/v1/notices").await.text().contains("account_cars_missing"));
    let mut family = sign_in(&s, web::testkit::WATCH, web::testkit::WATCH_PASSWORD).await;
    assert_eq!(family.get("/api/v1/me").await.json()["cars"], json!([]));

    // its cars set again: an admin of those cars manages it, one of others does not
    let change = json!({ "version": version, "cars": ["c1"], "confirm_password": password });
    let r = admin.patch(&at, change).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(!admin.get("/api/v1/notices").await.text().contains("account_cars_missing"));
    let mut first = sign_in(&s, "first", other).await;
    let version = first.get(&at).await.json()["version"].clone();
    let change = json!({ "version": version, "password": "a password set anew", "confirm_password": other });
    let r = first.patch(&at, change).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(some.get(&at).await.status, 404);

    // one's own list missing: one's own account is still there
    std::fs::remove_file(list_of(&fleet)).unwrap();
    s.restart(|b| b.cars(cars())).await;
    let mut some = sign_in(&s, "fleet", other).await;
    assert_eq!(account_names(&mut some).await, ["fleet", "none"]);
    let r = some.get(&format!("/api/v1/accounts/{fleet}")).await;
    assert_eq!((r.status, &r.json()["cars"]), (200, &json!([])), "{}", r.text());
}

/// Where the vault's keys lie is told to an admin who sees every car alone: not to a watch account, nor to an admin of
/// some cars.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_admin_who_sees_every_car_is_told_where_the_vaults_keys_lie() {
    let dir = tempfile::tempdir().unwrap();
    let rec = dir.path().join("RECOVERY-KEY.txt");
    std::fs::write(&rec, "made up").unwrap();
    let key = dir.path().join("sentry-mate.key");
    std::fs::write(&key, "made up").unwrap();
    // (the key file inside the data folder)
    let sources = web::resources::notices::Sources {
        recovery_file: Some(rec),
        key_file: Some(key),
        data_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(web::FixedCars([1, 2].into_iter().collect()))).service(Arc::new(sources))
    })
    .await;
    let mut admin = s.admin().await;
    let all = admin.get("/api/v1/notices").await.text();
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let mut watch = s.watch(&mut admin, &[1]).await;
    for code in ["recovery_key_unsaved", "key_file_with_data"] {
        assert!(all.contains(code), "{code}: {all}");
    }
    for c in [&mut some, &mut watch] {
        let r = c.get("/api/v1/notices").await;
        assert_eq!(r.status, 200, "{}", r.text());
        for said in ["recovery_key", "key_file", "RECOVERY-KEY"] {
            assert!(!r.text().contains(said), "{said}: {}", r.text());
        }
    }
}

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

async fn put(store: &ingest::Store, judge: &ingest::Judge, name: &str, bytes: &[u8]) {
    use sha2::Digest;
    let sha = hex::encode(sha2::Sha256::digest(bytes));
    let r = store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
    assert!(r.complete, "{name}");
    judge.arrived(name).await.unwrap();
}

/// A made-up car's day of logs (synth: a made-up VIN, a public signing seed), uploaded and judged as an upload is,
/// whose newest log is not the file that was signed: it fails its check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "slow: full tests (cargo test -- --include-ignored)"]
async fn the_fleet_follows_the_logs_rules_of_health_and_the_time_logs_arrived() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store.clone(), engine::Options { workers: 2, ..engine::Options::default() });
    let judge = ingest::Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    let sc = synth::Scenario::new(5).days(1).rates(synth::Rates::Light);
    let logs: Vec<_> = sc.logs().collect();
    let sent_from = (accounts::system_clock())();
    for (i, log) in logs.iter().enumerate() {
        let mut bytes = log.bytes.clone();
        if i + 1 == logs.len() {
            bytes.push(0);
        }
        put(&store, &judge, &log.name, &bytes).await;
        put(&store, &judge, &log.sidecar_name(), &log.sidecar_bytes()).await;
    }
    engine.idle().await;
    let sent_to = (accounts::system_clock())();
    assert_eq!(engine.stats().failures, 0, "{:?}", engine.stats().last_error);
    let id = engine::query::all_cars(&engine).unwrap()[0];
    let car = format!("c{id}");
    let (e2, d2) = (engine.clone(), db.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2))).await;
    let mut admin = s.admin().await;

    // the list's times: when the newest state began (as the car's Now says) and when its newest log arrived (not when
    // it was decoded, nor when its data was recorded)
    let list = admin.get("/api/v1/cars").await.json();
    let item = &list["items"][0];
    let now = admin.get(&format!("/api/v1/cars/{car}/now")).await.json();
    assert!(item["now"]["since_ms"].is_u64(), "{item}");
    assert_eq!(item["now"]["since_ms"], now["since_ms"], "{item} {now}");
    let received = item["now"]["received_ms"].as_u64().unwrap();
    // (the logs' own arrival, for the settings page: here the car's only input)
    assert_eq!(item["now"]["smo_received_ms"].as_u64(), Some(received), "{item}");
    assert_eq!(now["smo_received_ms"].as_u64(), Some(received), "{now}");
    assert!((sent_from..=sent_to).contains(&received), "{received} not in {sent_from}..{sent_to}");
    // the made-up day is long past: silent by its data, with the real last upload said; its newest log failed
    let codes: Vec<&str> = item["attention"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    assert!(codes.contains(&"upload_silence") && codes.contains(&"trust_failed"), "{item}");
    let a = admin.get("/api/v1/fleet/attention").await.json();
    let items = a["items"].as_array().unwrap();
    let silent = items.iter().find(|i| i["code"] == json!("upload_silence")).unwrap();
    assert_eq!(silent["detail"]["last_upload_ms"].as_u64(), Some(received), "{a}");
    assert!(silent["since_ms"].as_u64().unwrap() < sent_from, "since its newest data: {a}");
    // the car's health says the same, of the same log
    let h = admin.get(&format!("/api/v1/cars/{car}/health")).await.json();
    let reasons = h["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("upload_silence")) && reasons.contains(&json!("trust_failed")), "{h}");
    assert_eq!(h["last_log_trust"]["result"], json!("failed"), "{h}");
    let failed = items.iter().find(|i| i["code"] == json!("trust_failed")).unwrap();
    assert_eq!(failed["detail"]["log_start_ms"], h["last_log_trust"]["log_start_ms"], "{a}");
    assert!(failed["detail"]["log_start_ms"].is_u64() && failed["since_ms"] == failed["detail"]["log_start_ms"]);
    assert!(failed["detail"].get("reason").is_some(), "{a}");
    // the car itself carries the same times
    let one = admin.get(&format!("/api/v1/cars/{car}")).await.json();
    assert_eq!(
        (one["now"]["received_ms"].as_u64(), one["now"]["since_ms"].clone()),
        (Some(received), now["since_ms"].clone())
    );
}

/// The preferred key changed (`PATCH /can-keys`) while an admin renames the car: neither change is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_change_and_a_rename_at_once_both_stay() {
    let f = fleet().await;
    let mut c = f.engine.db().car(1).unwrap().unwrap();
    c.vehicle_keys = vec!["made-up-key-a".into(), "made-up-key-b".into()];
    f.engine.db().update_car(c).unwrap();
    let mut admin = f.s.admin().await;
    let e = f.engine.clone();
    let flipper = std::thread::spawn(move || {
        for i in 0..400 {
            let key = if i % 2 == 0 { "made-up-key-a" } else { "made-up-key-b" };
            e.set_preferred(key, true).unwrap();
        }
    });
    let mut version = 1;
    for i in 0..30 {
        let r = admin.patch("/api/v1/cars/c1", json!({ "version": version, "name": format!("Blue {i}") })).await;
        assert_eq!(r.status, 200, "{}", r.text());
        version = r.json()["version"].as_u64().unwrap();
    }
    flipper.join().unwrap();
    let c = f.engine.db().car(1).unwrap().unwrap();
    assert_eq!(c.name, "Blue 29", "the rename stays");
    assert_eq!(c.preferred_key.as_deref(), Some("made-up-key-b"), "the key change stays");
    assert_eq!(c.vehicle_keys.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_typed_model_and_year_reach_the_list_and_the_car() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    assert_eq!(admin.get("/api/v1/cars/c1").await.json()["year"], json!(2024));
    let r = admin
        .patch("/api/v1/cars/c1", json!({ "version": 1, "config": { "model_year": 2025, "model": "Model Y L" } }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let c = admin.get("/api/v1/cars/c1").await.json();
    assert_eq!((c["year"].clone(), c["model"].clone()), (json!(2025), json!("Model Y L")), "{c}");
    assert_eq!(c["config"]["year"]["value"], json!(2025));
    assert_eq!(c["vehicle"]["model_year"]["value"], json!(2025));
    let list = admin.get("/api/v1/cars").await.json();
    let one = list["items"].as_array().unwrap().iter().find(|i| i["id"] == json!("c1")).unwrap().clone();
    assert_eq!((one["year"].clone(), one["model"].clone()), (json!(2025), json!("Model Y L")), "{one}");
    // the search finds it by the typed model
    let found = admin.get("/api/v1/cars?search=y%20l").await.json();
    assert_eq!(ids(&found), vec!["c1".to_string()], "{found}");
    // forgotten: the VIN's again
    let r =
        admin.patch("/api/v1/cars/c1", json!({ "version": 2, "config": { "model_year": null, "model": null } })).await;
    assert_eq!((r.json()["year"].clone(), r.json()["model"].clone()), (json!(2024), json!("Model Y")), "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sold_car_keeps_its_history_but_raises_nothing_and_leaves_the_fleet_totals() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let r = admin.patch("/api/v1/cars/c3", json!({ "version": 1, "sold": true, "sold_date": "2026-03-14" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["sold"].clone(), r.json()["sold_date"].clone()), (json!(true), json!("2026-03-14")));
    let s = admin.get("/api/v1/fleet/summary").await.json();
    assert_eq!((s["cars"].clone(), s["sold"].clone()), (json!(2), json!(1)), "{s}");
    let a = admin.get("/api/v1/fleet/attention").await.json();
    assert!(a["items"].as_array().unwrap().iter().all(|i| i["car"] != json!("c3")), "{a}");
    // still listed, marked sold
    let list = admin.get("/api/v1/cars").await.json();
    let one = list["items"].as_array().unwrap().iter().find(|i| i["id"] == json!("c3")).unwrap().clone();
    assert_eq!((one["sold"].clone(), one["attention"].clone()), (json!(true), json!([])), "{one}");
    assert_eq!(admin.patch("/api/v1/cars/c3", json!({ "version": 2, "sold_date": "14 March" })).await.status, 422);
    // undone: the date goes with it
    let r = admin.patch("/api/v1/cars/c3", json!({ "version": 2, "sold": false })).await;
    assert_eq!((r.json()["sold"].clone(), r.json()["sold_date"].clone()), (json!(false), json!(null)), "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_recommended_tyre_pressure_is_typed_else_the_cars_else_the_placards_and_a_low_tyre_is_said() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    let kpa = |v: &Value| v["value"].as_f64();
    // c3 (a Model S, no wheel size known, nothing sent): no recommended pressure, so no tyre is judged
    let n = admin.get("/api/v1/cars/c3/now").await.json();
    assert_eq!(
        (n["tyre_recommended_kpa"].clone(), n["tyre_recommended_source"].clone(), n["tyre_low"].clone()),
        (json!(null), json!(null), json!(null)),
        "{n}"
    );
    assert_eq!(n["tyres_slots_mapped"], json!(false), "a Now that does not say is not mapped");

    // typed (kPa): beats everything; the sensors' wheels are not known, so each tyre is judged against the lower
    let body = json!({ "version": 1, "config": { "tyre_pressure_front_kpa": 290, "tyre_pressure_rear_kpa": 300 } });
    let r = admin.patch("/api/v1/cars/c3", body).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let typed = r.json()["config"]["tyre_pressure_front_kpa"].clone();
    assert_eq!((kpa(&typed), typed["source"].clone()), (Some(290.0), json!("owner")), "{typed}");
    let n = admin.get("/api/v1/cars/c3/now").await.json();
    let rec = (kpa(&n["tyre_recommended_kpa"]), kpa(&n["tyre_recommended_rear_kpa"]));
    assert_eq!(rec, (Some(290.0), Some(300.0)), "{n}");
    assert_eq!(n["tyre_recommended_source"], json!("owner"));
    assert_eq!(
        (n["tyre_recommended_kpa"]["at_ms"].clone(), n["tyre_recommended_kpa"]["sources"].clone()),
        (json!(null), json!([]))
    );
    assert_eq!(n["tyre_low"]["value"], json!(true), "200 kPa is under 90 % of 290: {n}");
    let a = admin.get("/api/v1/fleet/attention").await.json();
    let items = a["items"].as_array().cloned().unwrap();
    let low = items.iter().find(|i| i["code"] == json!("tyre_low")).cloned().unwrap();
    assert_eq!(low["car"], json!("c3"));
    let d = &low["detail"];
    assert_eq!(
        (d["tyre"].clone(), d["source"].clone()),
        (json!(null), json!("owner")),
        "not mapped: which tyre is not known"
    );
    assert_eq!((d["pressure_kpa"].as_f64(), d["recommended_kpa"].as_f64()), (Some(200.0), Some(290.0)), "{low}");
    // out of range, refused
    let r = admin.patch("/api/v1/cars/c3", json!({ "version": 2, "config": { "tyre_pressure_rear_kpa": 50 } })).await;
    assert_eq!(r.status, 422, "{}", r.text());

    // c1: the car sends 2.9 front, 3.1 rear (CAN) and its sensors' wheels are known: the rear right at 2.7 bar is
    // more than 10 % under the rear's
    let mut c1 = now_of(1, (accounts::system_clock())() - 5_000, State::Online, true, 64.0, false);
    c1.sample.tpms_bar = [Some(2.9), Some(2.9), Some(3.1), Some(2.7)];
    c1.sample.extra.tire_recommended_front_bar = Some(2.9);
    c1.sample.extra.tire_recommended_rear_bar = Some(3.1);
    c1.sample.extra.tires_mapped = Some(true);
    f.engine.db().set_now(c1.clone()).unwrap();
    let n = admin.get("/api/v1/cars/c1/now").await.json();
    let rec = (kpa(&n["tyre_recommended_kpa"]), kpa(&n["tyre_recommended_rear_kpa"]));
    assert_eq!(rec, (Some(290.0), Some(310.0)), "{n}");
    assert_eq!((n["tyre_recommended_source"].clone(), n["tyres_slots_mapped"].clone()), (json!("can"), json!(true)));
    assert!(n["tyre_recommended_kpa"]["at_ms"].is_u64(), "a value read from the car: {n}");
    assert_eq!(n["tyre_low"]["value"], json!(true));
    let a = admin.get("/api/v1/fleet/attention").await.json();
    let items = a["items"].as_array().cloned().unwrap();
    let low = items.iter().find(|i| i["code"] == json!("tyre_low") && i["car"] == json!("c1")).cloned();
    assert_eq!(low.map(|l| l["detail"]["tyre"].clone()), Some(json!("rr")));
    // the same tyres not mapped: judged against the lower (2.9 bar), none is low (no false alarm)
    c1.sample.extra.tires_mapped = Some(false);
    f.engine.db().set_now(c1).unwrap();
    let n = admin.get("/api/v1/cars/c1/now").await.json();
    assert_eq!((n["tyre_low"]["value"].clone(), n["tyres_slots_mapped"].clone()), (json!(false), json!(false)), "{n}");

    // c2 (a Model 3 of 2022): nothing typed or sent; its wheel size typed: the door placard's for 18 in
    let version = admin.get("/api/v1/cars/c2").await.json()["version"].clone();
    let r = admin.patch("/api/v1/cars/c2", json!({ "version": version, "config": { "wheel_in": 18 } })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let n = admin.get("/api/v1/cars/c2/now").await.json();
    let rec = (kpa(&n["tyre_recommended_kpa"]), kpa(&n["tyre_recommended_rear_kpa"]));
    assert_eq!(rec, (Some(290.0), Some(290.0)), "{n}");
    assert_eq!(
        (n["tyre_recommended_source"].clone(), n["tyre_recommended_wheel_in"].clone()),
        (json!("placard"), json!(18))
    );
    // the size typed: no guess
    assert_eq!(
        (n["tyre_recommended_wheel_from"].clone(), n["tyre_recommended_wheel_guess"].clone()),
        (json!("owner"), json!(false))
    );
    assert_eq!(n["tyre_low"]["value"], json!(false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn picking_a_wheel_sets_its_size_and_the_placard_follows() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    // c2 (a Model 3 of 2022): its model and year's wheels to pick from, nothing picked
    let car = admin.get("/api/v1/cars/c2").await.json();
    let v = &car["vehicle"];
    let names: Vec<Value> = v["wheel_choices"].as_array().unwrap().iter().map(|c| c["name"].clone()).collect();
    assert_eq!(names, vec![json!("Aero 18"), json!("Sport 19"), json!("Zero-G 20")], "{v}");
    assert_eq!(v["wheel_choices"][1]["wheel_in"], json!(19));
    assert_eq!(v["wheel_in_from_wheel"], json!(false));

    // the picker saves the wheel and its size in one change, audited as one
    let body = json!({ "version": car["version"], "config": { "wheel": "Sport 19", "wheel_in": 19 } });
    let r = admin.patch("/api/v1/cars/c2", body).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json()["vehicle"].clone();
    assert_eq!((v["wheel"]["value"].clone(), v["wheel"]["source"].clone()), (json!("Sport 19"), json!("owner")));
    assert_eq!((v["wheel_in"]["value"].clone(), v["wheel_in_from_wheel"].clone()), (json!(19), json!(true)), "{v}");
    let n = admin.get("/api/v1/cars/c2/now").await.json();
    assert_eq!(
        (n["tyre_recommended_source"].clone(), n["tyre_recommended_wheel_in"].clone()),
        (json!("placard"), json!(19)),
        "{n}"
    );
    assert_eq!(n["tyre_recommended_wheel_guess"], json!(false));
    let audit = admin.get("/api/v1/audit").await.json();
    let changes = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["action"] == json!("car-changed") && a["car"] == json!("c2"))
        .count();
    assert_eq!(changes, 1, "{audit}");

    // another wheel ("Other"): its own name and size
    let version = r.json()["version"].clone();
    let body = json!({ "version": version, "config": { "wheel": "Aftermarket 18", "wheel_in": 18 } });
    let r = admin.patch("/api/v1/cars/c2", body).await;
    let v = r.json()["vehicle"].clone();
    assert_eq!((v["wheel_in"]["value"].clone(), v["wheel_in_from_wheel"].clone()), (json!(18), json!(false)), "{v}");
    let n = admin.get("/api/v1/cars/c2/now").await.json();
    assert_eq!(n["tyre_recommended_wheel_in"], json!(18), "{n}");
}

/// The lists over the cars give an account the cars it sees and nothing of the others (no id, no item, no count),
/// whatever each car's figures; an admin of some cars gets its cars' tyre figures (the car's own values: no figure of
/// the server's engine is in a list).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lists_over_the_cars_keep_to_the_cars_an_account_sees() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    // typed pressures: c1's tyres (2.9 bar) are low against 340 kPa, c3's rear left (2.0 bar) against 290
    for (car, kpa) in [("c1", 340), ("c3", 290)] {
        let body = json!({ "version": 1, "config": { "tyre_pressure_front_kpa": kpa, "tyre_pressure_rear_kpa": kpa } });
        let r = admin.patch(&format!("/api/v1/cars/{car}"), body).await;
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let a = admin.get("/api/v1/fleet/attention").await.json();
    let mut low: Vec<&str> = a["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["code"] == json!("tyre_low"))
        .map(|i| i["car"].as_str().unwrap())
        .collect();
    low.sort_unstable();
    assert_eq!(low, ["c1", "c3"], "{a}");

    let mut watch = f.s.watch(&mut admin, &[3]).await;
    let mut limited = f.s.admin_of(&mut admin, &[1]).await;
    for (c, mine, kpa) in [(&mut watch, "c3", (200.0, 290.0)), (&mut limited, "c1", (290.0, 340.0))] {
        let cars = c.get("/api/v1/cars").await;
        assert_eq!(cars.status, 200, "{}", cars.text());
        assert_eq!(ids(&cars.json()), [mine]);
        assert_eq!(cars.json()["total"], json!(1));
        let a = c.get("/api/v1/fleet/attention").await;
        assert_eq!(a.status, 200, "{}", a.text());
        let items = a.json()["items"].as_array().cloned().unwrap();
        assert!(items.iter().all(|i| i["car"] == json!(mine)), "{items:?}");
        let low = items.iter().find(|i| i["code"] == json!("tyre_low")).cloned().unwrap();
        let d = &low["detail"];
        assert_eq!((d["pressure_kpa"].as_f64(), d["recommended_kpa"].as_f64()), (Some(kpa.0), Some(kpa.1)), "{low}");
        assert_eq!(d["source"], json!("owner"));
        let s = c.get("/api/v1/fleet/summary").await;
        assert_eq!(s.status, 200, "{}", s.text());
        assert_eq!((s.json()["cars"].clone(), s.json()["sold"].clone()), (json!(1), json!(0)), "{}", s.text());
        // nothing of the other cars anywhere in the answers
        for r in [&cars, &a, &s] {
            for other in ["c1", "c2", "c3"].into_iter().filter(|o| *o != mine) {
                assert!(!r.text().contains(&format!("\"{other}\"")), "{other} in {}", r.text());
            }
            for name in ["Blue", "Red", "Grey"] {
                let own = (mine == "c1" && name == "Blue") || (mine == "c3" && name == "Grey");
                assert!(own || !r.text().contains(name), "{name} in {}", r.text());
            }
        }
    }
}

/// A list of the cars whose request goes away (the page asked again as the person typed, or was closed) stops at its
/// next car: its cancel flag is set as the request's future is dropped, with no log-decoding turn involved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_of_the_cars_whose_request_goes_away_stops() {
    let f = fleet().await;
    let mut admin = f.s.admin().await;
    // the list's first car waits (20 s at most) for the request to go, then says whether it went
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (seen_tx, seen) = std::sync::mpsc::channel::<bool>();
    let first = std::sync::atomic::AtomicBool::new(true);
    let hooks = std::sync::Mutex::new((entered_tx, seen_tx));
    f.engine.fleet_car_hook_for_tests(Some(Arc::new(move |_: CarId| {
        if !first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let tell = hooks.lock().unwrap().clone();
        tell.0.send(()).unwrap();
        let t = std::time::Instant::now();
        while !engine::query::decoding::cancelled() && t.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = tell.1.send(engine::query::decoding::cancelled());
    })));
    let mut client = admin.clone();
    let req = tokio::spawn(async move { client.get("/api/v1/cars").await });
    let wait = std::time::Duration::from_secs(30);
    let began = tokio::task::spawn_blocking(move || entered.recv_timeout(wait)).await.unwrap();
    assert_eq!(began, Ok(()), "the list never reached its first car");
    // the client goes away mid-list: its connection closes, the server drops the request
    req.abort();
    let _ = req.await;
    let got = tokio::task::spawn_blocking(move || seen.recv_timeout(wait)).await.unwrap();
    assert_eq!(got, Ok(true), "the list never saw its request go");
    // and a list still wanted answers
    f.engine.fleet_car_hook_for_tests(None);
    let r = admin.get("/api/v1/cars").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(ids(&r.json()), ["c1", "c2", "c3"]);
}
