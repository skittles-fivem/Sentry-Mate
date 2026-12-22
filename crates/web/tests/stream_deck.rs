#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Stream Deck link through the real router (web::testkit, over TLS): made by an admin with the password again,
//! the token answered once and kept as its SHA-256 only, scoped to its cars (another car, by id or by name, answers
//! as no car at all), JSON and plain text, units, stale values, no position anywhere, the rate limits, the audit
//! entries, the plugin's download, TLS only, and the real plugin (Node, when installed) pinning the server's own
//! certificate. Made-up cars with made-up VIN prefixes.

use engine::Engine;
use model::{Car, CarId, Now, Sample, State, VinInfo};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const BASE: &str = "/api/v1/integrations/stream-deck";
const READ: &str = "/api/v1/deck/now";

struct Deck {
    s: TestServer,
    engine: Engine,
    ids: std::collections::HashSet<CarId>,
    _dir: tempfile::TempDir,
}

fn made_up_car(name: &str, model: char, serial: &str) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: Vec::new(),
        preferred_key: None,
        vin: Some(VinInfo {
            vin_prefix: format!("5YJ{model}{serial}F"),
            model: Some(model),
            year: Some(2024),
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

fn now_of(car: CarId, at_ms: u64, state: State, soc: f64, charging: bool) -> Now {
    let sample = Sample {
        t_ms: at_ms,
        soc: Some(soc),
        range_km: Some(soc * 4.5),
        ideal_range_km: Some(soc * 4.9),
        charging: Some(charging),
        charge_power_kw: charging.then_some(11.0),
        tpms_bar: [Some(2.9), Some(2.9), Some(2.9), Some(2.9)],
        odometer_km: Some(12_345.0),
        outside_temp_c: Some(4.0),
        battery_temp_c: Some(21.0),
        // the coolant at the battery's inlet (CAN only)
        battery_voltage_v: Some(398.0),
        // positive out of the pack
        battery_current_a: Some(12.0),
        // the values Sentry Six Manager's plugin shows too (CAN only)
        extra: model::SampleExtra {
            battery_inlet_c: Some(19.4),
            powertrain_inlet_c: Some(31.5),
            rear_motor_kw: Some(42.5),
            front_motor_kw: Some(-7.5),
            rear_motor_c: Some(61.0),
            front_motor_c: Some(48.0),
            lv_dcdc_a: Some(21.5),
            lv_dcdc_v: Some(14.0),
            lv_battery_a: Some(-3.0),
            // 60 mph, under the limit: each stat must read its own signal
            set_speed_kph: Some(96.560_64),
            // 65 mph
            speed_limit_kph: Some(104.607_36),
            ..Default::default()
        },
        lv_voltage_v: Some(12.4),
        // a made-up spot: the link must never answer it
        lat: Some(52.123_456),
        lon: Some(4.654_321),
        ..Sample::default()
    };
    Now {
        range_estimated_km: None,
        healthy: None,
        car,
        at_ms,
        state: Some(state),
        driving: false,
        sample,
        place: None,
        ..Now::default()
    }
}

/// c1 Blue (fresh, driving), c2 Red (charging, a minute old), c3 Grey (asleep for two days).
async fn deck() -> Deck {
    deck_with('S').await
}

/// [`deck`] with Grey of this model (`Y`: a car of the Model 3/Y set, whose live values the stream carries).
async fn deck_with(grey: char) -> Deck {
    deck_built(grey, false).await
}

/// [`deck_with`]; `bare`: also a fourth car, Void (c4), that has sent nothing yet (no Now: its state is unknown).
async fn deck_built(grey: char, bare: bool) -> Deck {
    deck_opts(grey, bare, engine::Options::default()).await
}

/// [`deck_built`] with the engine's options.
async fn deck_opts(grey: char, bare: bool, opts: engine::Options) -> Deck {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let now = (accounts::system_clock())();
    let a = db.create_car(made_up_car("Blue", 'Y', "GCEK0R")).unwrap();
    let b = db.create_car(made_up_car("Red", '3', "E1EA7N")).unwrap();
    let c = db.create_car(made_up_car("Grey", grey, "A1E26P")).unwrap();
    let void = bare.then(|| db.create_car(made_up_car("Void", 'Y', "B0ID0B")).unwrap().id);
    // (driving: the set speed, the limit and the drive units' power show only then)
    db.set_now(Now { driving: true, ..now_of(a.id, now - 5_000, State::Online, 64.0, false) }).unwrap();
    db.set_now(now_of(b.id, now - 60_000, State::Online, 41.0, true)).unwrap();
    db.set_now(now_of(c.id, now - 2 * 86_400_000, State::Asleep, 7.0, false)).unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let engine = Engine::new(db, store, opts);
    let ids: std::collections::HashSet<CarId> = [a.id, b.id, c.id].into_iter().chain(void).collect();
    let (e2, i2) = (engine.clone(), ids.clone());
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(web::FixedCars(i2))).service(Arc::new(e2)).requests_per_minute(1_000_000)
    })
    .await;
    Deck { s, engine, ids, _dir: dir }
}

impl Deck {
    /// A request with the link's token in the header, no session.
    async fn read(&self, path: &str, token: &str) -> web::testkit::Res {
        let auth = format!("Bearer {token}");
        self.s.client().request("GET", path, None, &[("Authorization", &auth)]).await
    }
}

async fn make(admin: &mut Client, cars: &[&str]) -> Value {
    let r = admin.post(BASE, json!({ "cars": cars, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.header("cache-control"), Some("no-store"));
    r.json()
}

fn audit_actions(v: &Value) -> Vec<(String, String)> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap_or("").to_string(), e["summary"].as_str().unwrap_or("").to_string()))
        .collect()
}

/// Every object key of a JSON value, anywhere in it.
fn keys(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_is_made_shown_once_kept_as_a_hash_and_turned_off() {
    let d = deck().await;
    let mut admin = d.s.admin().await;

    // off until made
    let v = admin.get(BASE).await.json();
    assert_eq!(v["enabled"], false);
    assert_eq!(v["stats"].as_array().unwrap().len(), web::resources::stream_deck::stats::STATS.len());
    assert_eq!(d.read(READ, "smd_anything").await.code().as_deref(), Some("bad_token"));

    // the password again; at least one car, named one by one
    let r = admin.post(BASE, json!({ "cars": ["c1"] })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.post(BASE, json!({ "cars": ["c1"], "confirm_password": "not the password" })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("wrong_password")));
    for cars in [json!([]), json!("all"), json!(["c99"])] {
        let r = admin.post(BASE, json!({ "cars": cars, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{cars}");
    }

    let made = make(&mut admin, &["c1", "c2"]).await;
    let token = made["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("smd_") && token.len() == 47, "{token}");
    assert_eq!(made["link_path"], json!(format!("{READ}?token={token}")), "no pin without a known certificate");
    assert_eq!(made["cars"], json!([{ "id": "c1", "name": "Blue" }, { "id": "c2", "name": "Red" }]));

    // never read back; on disk only its SHA-256, sealed
    let v = admin.get(BASE).await;
    assert!(!v.text().contains(&token));
    assert_eq!(v.json()["enabled"], true);
    let file = d.s.dir.path().join("data/web/stream-deck.sealed");
    let raw = std::fs::read(&file).unwrap();
    assert!(!raw.windows(token.len()).any(|w| w == token.as_bytes()), "the token is not in the file");
    let plain = d.s.app.vault.read_file(&file, "web/stream-deck").unwrap().unwrap();
    let kept: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(kept["token_sha256"], json!(hex::encode(Sha256::digest(token.as_bytes()))));
    assert!(!String::from_utf8_lossy(&plain).contains(&token));

    // a new link stops the old one at once
    let newer = make(&mut admin, &["c1"]).await;
    let token2 = newer["token"].as_str().unwrap().to_string();
    assert_eq!(d.read(READ, &token).await.code().as_deref(), Some("bad_token"));
    assert_eq!(d.read(READ, &token2).await.status, 200);

    // off: the token no longer works; off again is no link
    let r = admin.delete(BASE, Value::Null).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["enabled"], false);
    assert_eq!(d.read(READ, &token2).await.code().as_deref(), Some("bad_token"));
    assert!(!file.exists());
    let r = admin.delete(BASE, Value::Null).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_link")));

    // each in the audit log, none with the token
    let log = admin.get("/api/v1/audit?limit=50").await;
    assert!(!log.text().contains(&token) && !log.text().contains(&token2));
    let acts = audit_actions(&log.json());
    assert_eq!(acts.iter().filter(|(a, _)| a == "stream-deck-link-made").count(), 2, "{acts:?}");
    assert!(acts.iter().any(|(a, s)| a == "stream-deck-link-made" && s == "Made a Stream Deck link for Blue, Red."));
    assert!(acts.iter().any(|(a, s)| a == "stream-deck-link-made" && s.contains("the older link stops working")));
    assert!(acts.iter().any(|(a, _)| a == "stream-deck-link-off"));
    assert!(!acts.iter().any(|(a, _)| a == "change"), "every change wrote its own entry");
    let _ = &d.engine;
}

/// A stranger gets the same answers from every deck route before a link is made, while there is one and once it is
/// off, with no token and with a wrong one, up to the wait after too many tries: not even that a link exists is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stranger_cannot_tell_whether_there_is_a_link() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let paths = [
        READ,
        "/api/v1/deck/now/battery",
        "/api/v1/deck/live",
        "/api/v1/deck/wall-connector",
        "/api/v1/deck/wall-connector/wc1",
        "/api/v1/deck/wall-connector/wc1/power",
    ];
    let mut seen = Vec::new();
    for when in ["none", "on", "off"] {
        match when {
            "on" => drop(make(&mut admin, &["c1"]).await),
            "off" => assert_eq!(admin.delete(BASE, Value::Null).await.status, 200),
            _ => {}
        }
        // (a new window of tries)
        d.s.advance(web::resources::stream_deck::WRONG_WINDOW_MS + 1);
        let mut got = Vec::new();
        for path in paths {
            for r in [d.s.client().get(path).await, d.read(path, "smd_wrong").await] {
                assert_eq!((r.status, r.code().as_deref()), (401, Some("bad_token")), "{when} {path}");
                got.push((r.status, r.text()));
            }
        }
        while got.len() <= web::resources::stream_deck::WRONG_FREE as usize {
            let r = d.read(READ, "smd_wrong").await;
            got.push((r.status, r.code().unwrap_or_default()));
        }
        assert_eq!(got.last().map(|(s, _)| *s), Some(429), "{when}");
        seen.push(got);
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0], seen[2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_values_as_json_and_text_in_the_units_asked_for() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1", "c2"]).await["token"].as_str().unwrap().to_string();

    let r = d.read(READ, &token).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let a = r.json();
    // the link's car with the newest values
    assert_eq!(a["car"], json!({ "id": "c1", "name": "Blue" }));
    assert_eq!(a["stale"], false);
    assert!(a["age_s"].as_u64().unwrap() < 60);
    let ids: Vec<&str> = web::resources::stream_deck::stats::STATS.iter().map(|s| s.0).collect();
    let got: Vec<&str> = a["stats"].as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = ids.clone();
    want.sort_unstable();
    let mut have = got.clone();
    have.sort_unstable();
    assert_eq!(have, want);
    for s in a["stats"].as_object().unwrap().values() {
        let k: Vec<&str> = s.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(k, ["at_ms", "label", "text", "unit", "value"], "{s}");
        // when the car said it: none without a value, never after the answer's newest value
        if s["value"].is_null() {
            assert_eq!(s["at_ms"], Value::Null, "{s}");
        } else if let Some(t) = s["at_ms"].as_u64() {
            assert!(t <= a["at_ms"].as_u64().unwrap(), "{s}");
        }
    }
    assert_eq!(a["stats"]["battery"]["at_ms"], a["at_ms"]);
    assert_eq!(a["stats"]["batteryTemp"]["at_ms"], a["at_ms"]);
    assert_eq!(a["stats"]["software"]["at_ms"], Value::Null, "a version is no reading");
    assert_eq!(a["stats"]["battery"]["text"], "64%");
    assert_eq!(a["stats"]["batteryTemp"]["text"], "21.0 °C");
    assert_eq!(a["stats"]["batteryInletTemp"]["text"], "19.4 °C");
    assert_eq!(a["stats"]["batteryInletTemp"]["label"], "Battery inlet");
    let text = |id: &str| a["stats"][id]["text"].as_str().unwrap().to_string();
    assert_eq!(
        [
            "setSpeed",
            "speedLimit",
            "batteryVoltage",
            "batteryCurrent",
            "rearMotorPower",
            "frontMotorPower",
            "powertrainInletTemp",
            "rearMotorTemp",
            "frontMotorTemp",
            "lv12Current",
            "lv12Power",
            "lv12State"
        ]
        .map(text),
        [
            "97 km/h",
            "105 km/h",
            "398.0 V",
            "12.0 A",
            "42.5 kW",
            "-7.5 kW",
            "32 °C",
            "61 °C",
            "48 °C",
            "21.5 A",
            "301 W",
            "Discharging"
        ]
    );
    // Blue drives: not charging, so its charge power, what is still to add and its time to full are 0, not no value
    assert_eq!(a["stats"]["state"]["text"], "Driving", "{a}");
    assert_not_charging_zeros(&a["stats"]);
    // the made-up car's sensor slots are not known to be its wheels: no tyre is named by a slot's pressure
    let d1 = d.read("/api/v1/cars/c1/now", &token).await;
    assert_eq!(d1.status, 401, "(the token reads only its own routes)");
    let now = admin.get("/api/v1/cars/c1/now").await.json();
    assert_eq!(now["tyres_slots_mapped"], false, "{now}");
    assert!(now["tyres_kpa"][0]["value"].is_number(), "the Now has the slot's pressure: {now}");
    for t in ["tyreFL", "tyreFR", "tyreRL", "tyreRR"] {
        assert_eq!((&a["stats"][t]["value"], &a["stats"][t]["text"]), (&Value::Null, &json!("—")), "{t}");
    }
    assert_eq!(a["stats"]["lv12"]["text"], "12.4 V");
    assert_eq!(a["stats"]["odometer"]["text"], "12345 km");

    // no position, anywhere: no field of it, and not the made-up spot's digits
    let mut k = Vec::new();
    keys(&a, &mut k);
    for bad in ["lat", "lon", "location", "place", "address", "elevation_m", "heading_deg", "accuracy_m"] {
        assert!(!k.iter().any(|x| x == bad), "{bad}: {a}");
    }
    assert!(!r.text().contains("52.12") && !r.text().contains("4.65"), "{}", r.text());

    // the token in the query works too; units
    let mi = d.s.client().get(&format!("{READ}?token={token}&units=mi")).await.json();
    assert_eq!(mi["units"], json!({ "distance": "mi", "temperature": "f", "pressure": "psi", "range": "car" }));
    assert_eq!(mi["stats"]["odometer"]["text"], "7671 mi");
    assert_eq!(mi["stats"]["batteryTemp"]["text"], "69.8 °F");
    assert_eq!(mi["stats"]["batteryInletTemp"]["text"], "66.9 °F"); // 19.4 °C
    assert_eq!(mi["stats"]["speedLimit"]["text"], "65 mph");
    assert_eq!(mi["stats"]["setSpeed"]["text"], "60 mph");
    assert_eq!(mi["stats"]["rearMotorTemp"]["text"], "142 °F");
    assert_eq!(mi["stats"]["tyreFL"]["unit"], "psi");
    let mixed = d.read(&format!("{READ}?units=km&temperature=f&range=ideal"), &token).await.json();
    assert_eq!(mixed["units"], json!({ "distance": "km", "temperature": "f", "pressure": "bar", "range": "ideal" }));
    assert_eq!(mixed["stats"]["range"]["text"], "314 km", "the ideal range: 64 % of 490 km");
    // the range the car shows (the default): `range=car`, and `rated`, what it was called, say the same
    let shown = d.read(&format!("{READ}?units=km&range=car"), &token).await.json();
    assert_eq!(shown["units"]["range"], "car");
    assert_eq!(shown["stats"]["range"]["text"], "288 km", "the car's own range: 64 % of 450 km");
    let old = d.read(&format!("{READ}?units=km&range=rated"), &token).await.json();
    assert_eq!((&old["units"]["range"], &old["stats"]["range"]["text"]), (&json!("car"), &json!("288 km")));
    let r = d.read(&format!("{READ}?range=far"), &token).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));
    let r = d.read(&format!("{READ}?units=furlongs"), &token).await;
    assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")));

    // one stat as plain text
    let r = d.read(&format!("{READ}/battery"), &token).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(r.text(), "64%");
    assert_eq!(d.read(&format!("{READ}/odometer.txt?units=mi"), &token).await.text(), "7671 mi");
    assert_eq!(d.read(&format!("{READ}/speed"), &token).await.text(), "—");
    let r = d.read(&format!("{READ}/latitude"), &token).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_stat")));
    // the charging car: its charge power, by its name
    let red = d.read(&format!("{READ}?car=red"), &token).await.json();
    assert_eq!(red["car"]["id"], "c2");
    // (charging: the Now's own power, not 0)
    assert_eq!(red["stats"]["state"]["text"], "Charging", "{red}");
    assert_eq!(red["stats"]["chargePower"]["value"].as_f64(), Some(11.0), "{red}");
    assert_eq!(red["stats"]["chargePower"]["text"], "11.0 kW", "{red}");

    // parked: the last drive's set speed, limit and drive units' power stay in the Now (no frame clears them) but
    // are not shown; the motors' temperatures are
    let c1 = *d.ids.iter().min().unwrap();
    d.engine.db().set_now(now_of(c1, d.s.app.now(), State::Online, 64.0, false)).unwrap();
    d.s.advance(3_500);
    let parked = d.read(READ, &token).await.json();
    for id in ["setSpeed", "speedLimit", "rearMotorPower", "frontMotorPower"] {
        assert_eq!((&parked["stats"][id]["value"], &parked["stats"][id]["text"]), (&Value::Null, &json!("—")), "{id}");
    }
    assert_eq!(parked["stats"]["rearMotorTemp"]["text"], "61 °C");
    // parked: 0 as well, with the Now's own time
    assert_eq!(parked["stats"]["state"]["text"], "Parked", "{parked}");
    assert_not_charging_zeros(&parked["stats"]);

    // the 12 V battery at 0.15 A (under 0.2 A: the Now keeps its current finer than a tenth, which would read 0.2) is
    // kept charged while the DC-DC converter gives current, and rests once it gives none
    for (dcdc_a, word) in [(21.5, "Kept charged"), (0.0, "Resting")] {
        let mut held = now_of(c1, d.s.app.now(), State::Online, 64.0, false);
        held.sample.extra.lv_battery_a = Some(0.15);
        held.sample.extra.lv_dcdc_a = Some(dcdc_a);
        d.engine.db().set_now(held).unwrap();
        d.s.advance(3_500);
        assert_eq!(d.read(&format!("{READ}/lv12State"), &token).await.text(), word);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_car_is_no_car_at_all() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    // c3 exists (Grey), c99 does not; by id or by name, each answers the same as no car
    let none = d.read(&format!("{READ}?car=c99"), &token).await;
    assert_eq!((none.status, none.code().as_deref()), (404, Some("no_such_car")));
    for car in ["c3", "Grey", "grey", "c2", "Red", "Nope"] {
        for path in [format!("{READ}?car={car}"), format!("{READ}/battery?car={car}")] {
            let r = d.read(&path, &token).await;
            assert_eq!((r.status, r.body.clone()), (none.status, none.body.clone()), "{path}");
        }
    }
    assert_eq!(d.read(&format!("{READ}?car=BLUE"), &token).await.json()["car"]["id"], "c1");
    // without car=: only the link's car, though another has newer values
    d.engine.db().set_now(now_of(*d.ids.iter().max().unwrap(), d.s.app.now(), State::Online, 99.0, false)).unwrap();
    d.s.advance(4_000);
    let a = d.read(READ, &token).await;
    assert_eq!(a.json()["car"]["id"], "c1");
    for word in ["Grey", "c3", "Red", "c2"] {
        assert!(!a.text().contains(word), "{word}: {}", a.text());
    }
    // the settings page names only the link's cars too
    let v = admin.get(BASE).await.json();
    assert_eq!(v["cars"], json!([{ "id": "c1", "name": "Blue" }]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_values_are_stale_and_answers_are_kept_three_seconds() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c3"]).await["token"].as_str().unwrap().to_string();
    let a = d.read(READ, &token).await.json();
    assert_eq!(a["car"]["id"], "c3");
    assert_eq!(a["stale"], true);
    assert!(a["age_s"].as_u64().unwrap() >= 2 * 86_400 - 5, "{a}");
    assert_eq!(a["stats"]["state"]["text"], "Asleep");

    // a new value within 3 s: the kept answer; after: the new one
    let c3 = *d.ids.iter().max().unwrap();
    d.engine.db().set_now(now_of(c3, d.s.app.now(), State::Online, 55.0, false)).unwrap();
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "7%");
    d.s.advance(3_500);
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "55%");
    assert_eq!(d.read(READ, &token).await.json()["stale"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_battery_stat_is_the_cars_own_figure_never_sentry_mates_estimate() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c3"]).await["token"].as_str().unwrap().to_string();
    let c3 = *d.ids.iter().max().unwrap();
    // the car's screen says 99
    let mut now = now_of(c3, d.s.app.now(), State::Online, 99.0, false);
    now.sample.soc_basis = Some(model::SocBasis::Screen);
    d.engine.db().set_now(now).unwrap();
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "99%");
    // only Sentry Mate's estimate from the pack's energy (93): no battery % at all, as the Overview
    d.s.advance(3_500);
    let mut now = now_of(c3, d.s.app.now(), State::Online, 93.0, false);
    now.sample.soc_basis = Some(model::SocBasis::BmsEnergy);
    d.engine.db().set_now(now).unwrap();
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "—");
}

/// A car whose store long work holds (a build of its stored history) is answered at once all the same, its values as
/// they are, and what was read while the store was held is never kept as the car's answer: once a newer value comes,
/// the next request has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_whose_store_long_work_holds_is_answered_at_once_and_that_answer_is_not_kept() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c3"]).await["token"].as_str().unwrap().to_string();
    let c3 = *d.ids.iter().max().unwrap();
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "7%");
    d.s.advance(3_500);
    // the car's store held by other work (for 15 s at most, or until the test lets it go)
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (held, is_held) = std::sync::mpsc::channel::<()>();
    let db = d.engine.db().clone();
    let holder = std::thread::spawn(move || {
        db.with_car_store_held_for_tests(c3, move || {
            held.send(()).unwrap();
            let _ = wait.recv_timeout(std::time::Duration::from_secs(15));
        });
    });
    is_held.recv().unwrap();
    let began = std::time::Instant::now();
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), d.read(READ, &token)).await;
    let took = began.elapsed();
    let a = r.expect("the deck's answer waited for the car's held store").json();
    assert!(took < std::time::Duration::from_secs(3), "the answer took {took:?}");
    assert_eq!((a["car"]["id"].as_str(), a["stats"]["battery"]["text"].as_str()), (Some("c3"), Some("7%")), "{a}");
    // a newer value, the store still held, then let go: the answer made meanwhile was not kept
    d.engine.db().set_now(now_of(c3, d.s.app.now(), State::Online, 55.0, false)).unwrap();
    drop(go);
    holder.join().unwrap();
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "55%");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_tokens_and_too_many_requests_are_slowed_down() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let n = web::resources::stream_deck::WRONG_FREE;
    for _ in 0..n {
        assert_eq!(d.read(READ, "smd_wrong").await.code().as_deref(), Some("bad_token"));
    }
    let r = d.read(READ, "smd_wrong").await;
    assert_eq!((r.status, r.code().as_deref()), (429, Some("throttled")));
    assert!(r.header("retry-after").is_some());
    let r = d.s.client().get(READ).await;
    assert_eq!(r.status, 429, "no token counts as a wrong one");
    // the right token is never refused for wrong ones
    assert_eq!(d.read(READ, &token).await.status, 200);
    // after the window: wrong ones are answered as wrong again
    d.s.advance(web::resources::stream_deck::WRONG_WINDOW_MS + 1);
    assert_eq!(d.read(READ, "smd_wrong").await.code().as_deref(), Some("bad_token"));

    // the right token: so many a minute
    d.s.advance(61_000);
    for _ in 0..web::resources::stream_deck::PER_MINUTE {
        assert_eq!(d.read(&format!("{READ}/battery"), &token).await.status, 200);
    }
    let r = d.read(&format!("{READ}/battery"), &token).await;
    assert_eq!((r.status, r.code().as_deref()), (429, Some("throttled")));
    d.s.advance(61_000);
    assert_eq!(d.read(READ, &token).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_token_opens_these_routes_only_and_a_session_opens_none_of_them() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    for path in ["/api/v1/cars", "/api/v1/cars/c1/now", BASE, "/api/v1/me"] {
        let r = d.read(path, &token).await;
        assert_eq!((r.status, r.code().as_deref()), (401, Some("not_signed_in")), "{path}");
    }
    // an admin's session gives these routes nothing: the token is needed
    let r = admin.get(READ).await;
    assert_eq!((r.status, r.code().as_deref()), (401, Some("bad_token")));
    let r = admin.get(&format!("{READ}?car=Blue")).await;
    assert_eq!(r.code().as_deref(), Some("bad_token"), "no session car check either");
    // read only: no other method
    let r = d.s.client().request("POST", READ, Some(b"{}"), &[("Authorization", &format!("Bearer {token}"))]).await;
    assert_eq!(r.status, 405);
    // a watch account may not make one, nor see it, nor download the plugin
    let mut watch = d.s.watch(&mut admin, &[1]).await;
    for (m, path) in [("GET", BASE), ("GET", "/api/v1/integrations/stream-deck/plugin"), ("DELETE", BASE)] {
        let r = watch.request(m, path, None, &[]).await;
        assert_eq!(r.status, 403, "{m} {path}");
    }
    let r = watch.post(BASE, json!({ "cars": ["c1"], "confirm_password": web::testkit::WATCH_PASSWORD })).await;
    assert_eq!(r.status, 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_http_is_never_answered() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let mut tcp = tokio::net::TcpStream::connect(d.s.addr).await.unwrap();
    tcp.write_all(
        format!("GET {READ}?token={token} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), tcp.read_to_end(&mut got)).await;
    let text = String::from_utf8_lossy(&got);
    assert!(!text.contains("\"stats\"") && !text.contains("HTTP/1.1 200"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_plugin_downloads_the_same_bytes_every_time() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let r = admin.get("/api/v1/integrations/stream-deck/plugin").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/octet-stream"));
    assert_eq!(r.header("content-disposition"), Some("attachment; filename=\"Sentry Mate Stats.streamDeckPlugin\""));
    assert_eq!(r.body, web::resources::stream_deck::plugin::zip());
    let v = admin.get(BASE).await.json();
    assert_eq!(v["plugin"]["sha256"], json!(hex::encode(Sha256::digest(&r.body))));
    assert_eq!(v["plugin"]["file"], "Sentry Mate Stats.streamDeckPlugin");
    assert_eq!(admin.get("/api/v1/integrations/stream-deck/plugin").await.body, r.body);
    let acts = audit_actions(&admin.get("/api/v1/audit?limit=20").await.json());
    assert!(acts.iter().any(|(a, _)| a == "stream-deck-plugin-downloaded"), "{acts:?}");
}

/// The server's certificate, for the link's pin (the program hands it over as `Sources`).
async fn with_certificate(d: &mut Deck) {
    let cert = d.s.dir.path().join("data/tls/cert.pem");
    assert!(cert.exists());
    let (e2, i2) = (d.engine.clone(), d.ids.clone());
    d.s.restart(move |b| {
        b.cars(Arc::new(web::FixedCars(i2)))
            .service(Arc::new(e2))
            .service(Arc::new(web::resources::notices::Sources { certificate: Some(cert), ..Default::default() }))
            .requests_per_minute(1_000_000)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_pins_the_server_certificate_and_the_plugin_checks_it() {
    let mut d = deck().await;
    with_certificate(&mut d).await;
    let mut admin = d.s.admin().await;
    let made = make(&mut admin, &["c1"]).await;
    let pin = made["pin"].as_str().unwrap().to_string();
    let (_, sha) = web::resources::certificate::running(&d.s.app).unwrap();
    assert_eq!(pin, format!("cert:{}", sha.replace(':', "").to_lowercase()));
    let token = made["token"].as_str().unwrap().to_string();
    assert_eq!(made["link_path"], json!(format!("{READ}?token={token}&pin={pin}")));
    // the link survives a restart (it is a file of its own)
    with_certificate(&mut d).await;
    assert_eq!(d.read(READ, &token).await.status, 200);

    // the real plugin, on this computer's Node (skipped without it)
    if std::process::Command::new("node").arg("--version").output().is_err() {
        eprintln!("node is not installed: the plugin's part is skipped");
        return;
    }
    let plugin = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ui/streamdeck/com.sentrymate.stats.sdPlugin/bin/plugin.js");
    let run = |pin: String| {
        let script = format!(
            "require({plugin:?}).fetchNow({{ server: 'https://127.0.0.1:{port}', token: {token:?}, pin: {pin:?}, units: 'km' }})\
             .then((r) => process.stdout.write(JSON.stringify(r)));",
            plugin = plugin.to_string_lossy(),
            port = d.s.addr.port(),
        );
        async move {
            let out =
                tokio::task::spawn_blocking(move || std::process::Command::new("node").arg("-e").arg(script).output())
                    .await
                    .unwrap()
                    .unwrap();
            serde_json::from_slice::<Value>(&out.stdout)
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)))
        }
    };
    let ok = run(pin.clone()).await;
    assert_eq!(ok["data"]["car"]["id"], "c1", "{ok}");
    assert_eq!(ok["data"]["stats"]["battery"]["text"], "64%");
    let wrong = run(format!("cert:{}", "ab".repeat(32))).await;
    assert_eq!(wrong, json!({ "error": "cert changed" }));
    // without a pin the server's own certificate is not one this computer trusts
    let unpinned = run(String::new()).await;
    assert_eq!(unpinned, json!({ "error": "cert?" }));
}

/// A request that waits for newer values: answered as soon as the car's next live values come (not the kept answer),
/// at once when the values are newer already, and with the same values once the wait is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_request_answers_as_soon_as_newer_values_come() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let a = d.read(READ, &token).await.json();
    let at = a["at_ms"].as_u64().unwrap();
    // newer already: at once
    let t = std::time::Instant::now();
    let b = d.read(&format!("{READ}?after_ms={}&wait=5", at - 1), &token).await.json();
    assert_eq!(b["at_ms"].as_u64(), Some(at));
    assert!(t.elapsed() < std::time::Duration::from_secs(1));
    // nothing new: the same values after the wait
    let t = std::time::Instant::now();
    let b = d.read(&format!("{READ}?after_ms={at}&wait=1"), &token).await.json();
    assert_eq!(b["at_ms"].as_u64(), Some(at));
    assert!(t.elapsed() >= std::time::Duration::from_millis(900), "{:?}", t.elapsed());
    // the car's next values come while it waits: answered with them at once
    let c1 = *d.ids.iter().min().unwrap();
    let e = d.engine.clone();
    // (the API's values are kept on whole seconds: the next whole second after the Now)
    let next = at / 1_000 * 1_000 + 1_000;
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let s = Sample { t_ms: next, soc: Some(63.0), ..Sample::default() };
        e.feed_points(model::Input::TeslaApi, c1, vec![s], Vec::new());
    });
    let t = std::time::Instant::now();
    let b = d.read(&format!("{READ}?after_ms={at}&wait=5"), &token).await.json();
    assert_eq!(b["at_ms"].as_u64(), Some(next), "{b}");
    // (newer values are answered WATCH_GAP_MS after the request came at the soonest)
    assert!(
        t.elapsed() < std::time::Duration::from_millis(web::resources::stream_deck::WATCH_GAP_MS + 1_000),
        "{:?}",
        t.elapsed()
    );
    // a wait past the most is cut to it, and a bad one is no wait
    assert_eq!(d.read(&format!("{READ}?after_ms=x&wait=5"), &token).await.status, 200);
}

/// A Now of the car that brings nothing newer (an older value merged, the Now sent again) does not end a waiting
/// request: it waits on for newer values, or to the end of its wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_request_waits_on_through_a_now_with_nothing_newer() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let at = d.read(READ, &token).await.json()["at_ms"].as_u64().unwrap();
    let c1 = *d.ids.iter().min().unwrap();
    let listening = d.engine.listeners();
    let older = async {
        // once the request listens: a value older than the car's Now (its Now is sent again, no newer)
        while d.engine.listeners() <= listening {
            tokio::task::yield_now().await;
        }
        let s = Sample { t_ms: at - 10_000, soc: Some(60.0), ..Sample::default() };
        d.engine.feed_points(model::Input::TeslaApi, c1, vec![s], Vec::new());
    };
    let t = std::time::Instant::now();
    let path = format!("{READ}?after_ms={at}&wait=1");
    let (r, ()) = tokio::join!(d.read(&path, &token), older);
    assert_eq!(r.json()["at_ms"].as_u64(), Some(at));
    assert!(t.elapsed() >= std::time::Duration::from_millis(900), "answered after {:?}", t.elapsed());
}

/// A waiting request counts once, against the waiting requests' own budget: the minute's plain requests all used, the
/// deck's next values still reach it, no sooner than WATCH_GAP_MS after it came.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_request_counts_once_against_its_own_budget() {
    use web::resources::stream_deck::{PER_MINUTE, WATCH_GAP_MS};
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    // a new minute: all of its plain requests
    d.s.advance(61_000);
    let at = d.read(READ, &token).await.json()["at_ms"].as_u64().unwrap();
    for _ in 0..PER_MINUTE - 1 {
        assert_eq!(d.read(&format!("{READ}/battery"), &token).await.status, 200);
    }
    assert_eq!(d.read(READ, &token).await.status, 429);
    let c1 = *d.ids.iter().min().unwrap();
    let listening = d.engine.listeners();
    let newer = async {
        while d.engine.listeners() <= listening {
            tokio::task::yield_now().await;
        }
        let s = Sample { t_ms: at + 1_000, soc: Some(63.0), ..Sample::default() };
        d.engine.feed_points(model::Input::TeslaApi, c1, vec![s], Vec::new());
    };
    let t = std::time::Instant::now();
    let path = format!("{READ}?after_ms={at}&wait=5");
    let (r, ()) = tokio::join!(d.read(&path, &token), newer);
    assert_eq!(r.status, 200, "{:?}", r.code());
    assert!(r.json()["at_ms"].as_u64() > Some(at), "{}", r.json());
    assert!(t.elapsed() >= std::time::Duration::from_millis(WATCH_GAP_MS - 100), "answered after {:?}", t.elapsed());
    // newer values already: answered with them after the gap, not at the end of the wait
    let t = std::time::Instant::now();
    let r = d.read(&format!("{READ}?after_ms={at}&wait=5"), &token).await;
    assert_eq!(r.status, 200, "{:?}", r.code());
    assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
    // the plain budget is still used up
    assert_eq!(d.read(READ, &token).await.status, 429);
}

/// A Now that lands between a deck's last answer and its next waiting request (inside the CACHE_MS a plain answer is
/// kept) is answered at once: the waiting request never answers from the kept answer, so it is not one update late.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_value_that_came_before_the_waiting_request_is_not_missed() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    // the deck's last answer, kept for CACHE_MS (the server's clock does not move here)
    let a = d.read(READ, &token).await.json();
    let at = a["at_ms"].as_u64().unwrap();
    let c1 = *d.ids.iter().min().unwrap();
    let next = at / 1_000 * 1_000 + 1_000;
    d.engine.feed_points(
        model::Input::TeslaApi,
        c1,
        vec![Sample { t_ms: next, soc: Some(63.0), ..Sample::default() }],
        Vec::new(),
    );
    // the engine has it before the deck asks again
    let t = std::time::Instant::now();
    while engine::query::now::now_view(&d.engine, c1, engine::query::vehicle::BuildRead::Kept).unwrap().at_ms
        != Some(next)
    {
        assert!(t.elapsed() < std::time::Duration::from_secs(10), "the engine never took the value");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // a plain request inside CACHE_MS still has the kept answer
    assert_eq!(d.read(&format!("{READ}/battery"), &token).await.text(), "64%");
    let t = std::time::Instant::now();
    let b = d.read(&format!("{READ}?after_ms={at}&wait=5"), &token).await.json();
    assert_eq!(b["at_ms"].as_u64(), Some(next), "{b}");
    assert!(t.elapsed() < std::time::Duration::from_secs(2), "answered after {:?}: an update late", t.elapsed());
    for s in b["stats"].as_object().unwrap().values() {
        assert!(s["at_ms"].as_u64().is_none_or(|t| t <= next), "{s}");
    }
}

/// An admin of some cars (Blue, c1) sees of the server's one link only their own cars, and while it reads another car
/// (Red), not when it was made, and can neither make a new link nor turn it off; a link of their cars alone is theirs.
#[tokio::test]
async fn an_admin_of_some_cars_sees_and_changes_only_a_link_of_their_cars() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let mut some = d.s.admin_of(&mut admin, &[1]).await;
    let pw = "a long enough password here";
    make(&mut admin, &["c1", "c2"]).await;
    let r = some.get(BASE).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json();
    assert_eq!(v["enabled"], true);
    assert_eq!(v["cars"], json!([{ "id": "c1", "name": "Blue" }]));
    assert_eq!((&v["made_ms"], &v["changeable"]), (&Value::Null, &json!(false)), "{v}");
    // (quoted: the plugin's hash in the same answer may hold the letters c2)
    assert!(!r.text().contains("\"c2\"") && !r.text().contains("\"Red\""), "{}", r.text());
    // not theirs to replace or turn off
    let r = some.post(BASE, json!({ "cars": ["c1"], "confirm_password": pw })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    let r = some.delete(BASE, json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    let all = admin.get(BASE).await.json();
    assert_eq!(all["cars"].as_array().unwrap().len(), 2, "{all}");
    assert_eq!(all["changeable"], true);
    // a link of their car alone: theirs
    make(&mut admin, &["c1"]).await;
    let v = some.get(BASE).await.json();
    assert_eq!(v["changeable"], true);
    assert!(v["made_ms"].is_u64(), "{v}");
    let r = some.delete(BASE, json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = some.post(BASE, json!({ "cars": ["c1"], "confirm_password": pw })).await;
    assert_eq!(r.status, 201, "{}", r.text());
}

/// The codes of the notices the account gets.
async fn notice_codes(c: &mut Client) -> Vec<String> {
    let r = c.get("/api/v1/notices").await;
    assert_eq!(r.status, 200, "{}", r.text());
    r.json()["items"].as_array().unwrap().iter().map(|n| n["code"].as_str().unwrap().to_string()).collect()
}

/// A link goes on working when the admin who made it gets other cars or is removed (a deck is never cut off by
/// itself), and the admins who may turn it off are told: in the answer of that change, on its page and in a notice,
/// until a new link is made.
#[tokio::test]
async fn a_link_whose_maker_is_gone_works_on_and_is_told() {
    const GONE: &str = "stream_deck_maker_gone";
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let mut some = d.s.admin_of(&mut admin, &[1]).await;
    let r = some.post(BASE, json!({ "cars": ["c1"], "confirm_password": "a long enough password here" })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let token = r.json()["token"].as_str().unwrap().to_string();
    let v = admin.get(BASE).await.json();
    assert_eq!((&v["made_by"], &v["maker_gone"]), (&json!("fleet"), &json!(false)), "{v}");
    assert!(!notice_codes(&mut admin).await.contains(&GONE.to_string()));

    // another car than the link's
    let all = admin.get("/api/v1/accounts").await.json();
    let fleet = all["items"].as_array().unwrap().iter().find(|a| a["name"] == "fleet").unwrap().clone();
    let at = format!("/api/v1/accounts/{}", fleet["id"].as_str().unwrap());
    let change = json!({ "version": fleet["version"], "cars": ["c2"], "confirm_password": ADMIN_PASSWORD });
    let r = admin.patch(&at, change).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["still_on"][0]["kind"], "stream_deck", "{}", r.text());
    assert_eq!(admin.get(BASE).await.json()["maker_gone"], true);
    assert!(notice_codes(&mut admin).await.contains(&GONE.to_string()));
    assert!(!notice_codes(&mut some).await.contains(&GONE.to_string()), "not theirs to turn off any more");
    assert_eq!(d.read(READ, &token).await.status, 200, "it goes on working");

    // removed
    let r = admin.delete(&at, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["still_on"][0]["kind"], "stream_deck", "{}", r.text());
    let v = admin.get(BASE).await.json();
    assert_eq!((&v["made_by"], &v["maker_gone"]), (&json!("fleet"), &json!(true)), "{v}");
    assert_eq!(d.read(READ, &token).await.status, 200, "it goes on working");

    // a new link of an admin who is there: told no more
    make(&mut admin, &["c1"]).await;
    assert_eq!(admin.get(BASE).await.json()["maker_gone"], false);
    assert!(!notice_codes(&mut admin).await.contains(&GONE.to_string()));
}

/// 0x321 with the battery inlet at `c` °C (bits 0..10, 0.125 °C, -40).
fn inlet_frame(time_us: u64, c: f64) -> logfmt::Frame {
    let raw = ((c + 40.0) / 0.125) as u16;
    let mut data = [0u8; 64];
    data[0] = raw as u8;
    data[1] = (raw >> 8) as u8 & 0x03;
    logfmt::Frame { time_us, bus: 0, id: 0x321, extended: false, len: 8, data }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_feeds_frames_stand_in_for_the_now_and_the_live_stream_sends_each_change() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    // without a live feed: the Now's value
    let a = d.read(READ, &token).await.json();
    assert_eq!((a["live"].clone(), a["stats"]["batteryInletTemp"]["text"].clone()), (json!(false), json!("19.4 °C")));

    let feed = live_feed_of(&d, &mut admin, "c1").await;
    let now_us = || (accounts::system_clock())() * 1000;
    assert!(feed.frames(&[inlet_frame(now_us(), 24.0)]));
    let a = d.read(READ, &token).await.json();
    assert_eq!(a["live"], true);
    assert_eq!(a["stats"]["batteryInletTemp"]["text"], "24.0 °C");
    assert_eq!(a["stats"]["batteryVoltage"]["text"], "398.0 V", "not in the stream: the Now's");

    // a wrong token never opens a live stream
    let r = d.read("/api/v1/deck/live", "smd_wrong").await;
    assert_eq!(r.code().as_deref(), Some("bad_token"));

    // the live stream: the answer at once, then each change of a stat as the frames come
    let auth = format!("Bearer {token}");
    let client = d.s.client();
    let mut st = client.open_stream("/api/v1/deck/live?car=c1", &[("Authorization", &auth)]).await;
    let first = web::testkit::read_until(&mut st, "24 \u{b0}C", 5_000).await;
    assert!(first.contains("text/event-stream") && first.contains("event: now"), "{first}");
    assert!(feed.frames(&[inlet_frame(now_us(), 30.0)]));
    let next = web::testkit::read_until(&mut st, "30 \u{b0}C", 5_000).await;
    assert!(next.contains("event: now") && next.contains("\"live\":true"), "{next}");
    // a frame that changes no stat's text sends nothing
    assert!(feed.frames(&[inlet_frame(now_us(), 30.01)]));
    let quiet = web::testkit::read_until(&mut st, "event: now", 600).await;
    assert!(!quiet.contains("event: now"), "{quiet}");
    // the deck link turned off: the stream says so and ends
    admin.delete(BASE, Value::Null).await;
    assert!(feed.frames(&[inlet_frame(now_us(), 33.0)]));
    let gone = web::testkit::read_until(&mut st, "event: gone", 5_000).await;
    assert!(gone.contains("no_link"), "{gone}");
}

/// As many live streams as [`web::resources::stream_deck::LIVE_STREAMS`] are open at once, and one more is asked to
/// wait. The other routes answer as before, a wrong token is still told only that it is wrong, and the place of a
/// stream that is closed is free again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_so_many_live_streams_are_open_at_once() {
    const LIVE: &str = "/api/v1/deck/live?car=c1";
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let auth = format!("Bearer {token}");
    let client = d.s.client();
    let mut open = Vec::new();
    for n in 1..=web::resources::stream_deck::LIVE_STREAMS {
        let mut st = client.open_stream(LIVE, &[("Authorization", &auth)]).await;
        let first = web::testkit::read_until(&mut st, "event: now", 10_000).await;
        assert!(first.starts_with("HTTP/1.1 200") && first.contains("event: now"), "stream {n}: {first}");
        open.push(st);
    }
    // (read as a stream too: were it opened, its answer would not end)
    let mut more = client.open_stream(LIVE, &[("Authorization", &auth)]).await;
    let r = web::testkit::read_until(&mut more, "throttled", 10_000).await;
    assert!(r.starts_with("HTTP/1.1 429") && r.contains("throttled"), "{r}");
    assert!(r.to_ascii_lowercase().contains("\r\nretry-after: 5\r\n"), "{r}");
    drop(more);
    let r = d.read(LIVE, "smd_wrong").await;
    assert_eq!((r.status, r.code().as_deref()), (401, Some("bad_token")), "{}", r.text());
    assert_eq!(d.read(READ, &token).await.status, 200);

    // one closed: the next opens as soon as the server saw it
    drop(open.pop());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut st = client.open_stream(LIVE, &[("Authorization", &auth)]).await;
        let first = web::testkit::read_until(&mut st, "\r\n\r\n", 10_000).await;
        if first.starts_with("HTTP/1.1 200") {
            break;
        }
        assert!(first.starts_with("HTTP/1.1 429"), "{first}");
        assert!(std::time::Instant::now() < until, "the place is not free again: {first}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(d.read(READ, &token).await.status, 200);
}

/// A car whose frames each change a key's text, far faster than the live stream's gap, gets a frame at most every
/// LIVE_GAP_MS (50 ms: twenty a second), and not fewer than the gap allows by much: the stream keeps up, and the work
/// of one stream stays bounded however fast the frames come.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_stream_sends_at_most_one_frame_every_gap_however_fast_the_cars_frames_come() {
    use web::resources::stream_deck::LIVE_GAP_MS;
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c2"]).await["token"].as_str().unwrap().to_string();
    let feed = live_feed_of(&d, &mut admin, "c2").await;
    assert!(feed.frames(&[inlet_frame(now_us(), 20.0)]));
    let auth = format!("Bearer {token}");
    let client = d.s.client();
    let mut st = client.open_stream("/api/v1/deck/live?car=c2", &[("Authorization", &auth)]).await;
    let first = web::testkit::read_until(&mut st, "20.0 \u{b0}C", 5_000).await;
    assert!(first.contains("event: now"), "{first}");
    // a frame every 5 ms, each a whole degree more than the one before: every one changes a text
    let began = std::time::Instant::now();
    for i in 1..=60 {
        assert!(feed.frames(&[inlet_frame(now_us(), 20.0 + f64::from(i))]));
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // (what came while the frames did, and a moment after)
    let got = web::testkit::read_until(&mut st, "never in the stream", 400).await;
    let took = began.elapsed().as_millis() as u64;
    let frames = got.matches("event: now").count() as u64;
    assert!(frames <= took / LIVE_GAP_MS + 2, "{frames} frames in {took} ms: {got}");
    assert!(frames >= 2, "{frames} frames in {took} ms: the stream kept up with none of them: {got}");
    // and it ends on the car's last value
    assert!(got.contains("80.0 \u{b0}C") || got.contains("80 \u{b0}C"), "{got}");
}

/// A frame of `id` (vehicle bus) carrying these signals, encoded from the car's DBC.
fn can_frame(id: u32, values: &[(&str, f64)], time_us: u64) -> logfmt::Frame {
    let msg = &dbc::Profile::Tesla3Y.dbc().messages[&id];
    let (bytes, _) = dbc::encode_message(msg, values).unwrap();
    let mut data = [0u8; 64];
    data[..bytes.len()].copy_from_slice(&bytes);
    logfmt::Frame { time_us, bus: 0, id, extended: false, len: bytes.len() as u8, data }
}

/// A car's live feed as the upload port's stream hands it frames (the engine's live view, opened as a stream opens it;
/// the upload token belongs to the port, not to what the Stream Deck reads).
struct Feed {
    engine: Engine,
    car: CarId,
}

impl Feed {
    fn frames(&self, frames: &[logfmt::Frame]) -> bool {
        self.engine.live_can_frames(self.car, frames)
    }
}

/// The live feed of the car named `c1`, `c2`... (the cars in the order they were made), its live stream switched on
/// by the admin (the deck shows a car's feed only while it is on).
async fn live_feed_of(d: &Deck, admin: &mut Client, car: &str) -> Feed {
    let r = admin
        .patch(
            &format!("/api/v1/integrations/live-links/{car}"),
            json!({ "stream": true, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut ids: Vec<CarId> = d.ids.iter().copied().collect();
    ids.sort();
    let n: usize = car.strip_prefix('c').unwrap().parse().unwrap();
    let car = ids[n - 1];
    assert!(d.engine.live_can_open(car).is_some(), "the car is open for a live stream");
    Feed { engine: d.engine.clone(), car }
}

fn now_us() -> u64 {
    (accounts::system_clock())() * 1000
}

/// A car that is known not to charge shows 0 (kW, kWh, minutes) for its charge power, what is still to add and its
/// time to full, each said as of the Now's newest sample (the state's own time), and no time it is done at.
fn assert_not_charging_zeros(st: &Value) {
    let at = st["state"]["at_ms"].as_u64().expect("the state's time");
    for (k, unit, text) in
        [("chargePower", "kW", "0.0 kW"), ("toAdd", "kWh", "0.0 kWh"), ("timeToFull", "min", "0 min")]
    {
        assert_eq!(st[k]["value"].as_f64(), Some(0.0), "{k}: {st}");
        assert_eq!((&st[k]["unit"], &st[k]["text"]), (&json!(unit), &json!(text)), "{k}: {st}");
        assert_eq!(st[k]["at_ms"].as_u64(), Some(at), "{k}: the Now's time: {st}");
    }
    assert_eq!((&st["doneAt"]["value"], &st["doneAt"]["text"]), (&Value::Null, &json!("—")), "{st}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_asleep_shows_no_charge_as_0_and_a_car_with_no_state_yet_shows_none() {
    let d = deck_built('S', true).await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c3", "c4"]).await["token"].as_str().unwrap().to_string();
    let read = |car: &'static str| {
        let (d, token) = (&d, token.clone());
        async move { d.read(&format!("{READ}?car={car}"), &token).await.json() }
    };
    // Grey is asleep (its Now is two days old): known, and not charging
    let grey = read("c3").await;
    assert_eq!(grey["stats"]["state"]["text"], "Asleep", "{grey}");
    assert_not_charging_zeros(&grey["stats"]);
    // Void has sent nothing: its state is unknown, so there is no value to say 0 of
    let void = read("c4").await;
    assert_eq!(
        (&void["stats"]["state"]["value"], &void["stats"]["state"]["text"]),
        (&Value::Null, &json!("—")),
        "{void}"
    );
    for k in ["chargePower", "toAdd", "timeToFull", "doneAt"] {
        let s = &void["stats"][k];
        assert_eq!((&s["value"], &s["text"], &s["at_ms"]), (&Value::Null, &json!("—"), &Value::Null), "{k}: {void}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_charge_follows_the_live_stream_its_word_its_figures_and_its_end() {
    let d = deck_with('Y').await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c2", "c3"]).await["token"].as_str().unwrap().to_string();
    let read = |car: &'static str| {
        let (d, token) = (&d, token.clone());
        async move { d.read(&format!("{READ}?car={car}"), &token).await.json() }
    };
    let red = live_feed_of(&d, &mut admin, "c2").await;
    // Red charges (its Now, a minute old): the stream says so, with the car's own figures
    let t = now_us();
    let charging = [
        can_frame(0x212, &[("BMS_uiChargeStatus", 3.0)], t),
        can_frame(
            0x132,
            &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 25.0), ("ChargeHoursRemaining132", 90.0)],
            t,
        ),
        can_frame(0x352, &[("BMS_energyToChargeComplete", 20.0)], t),
        can_frame(0x333, &[("UI_chargeTerminationPct", 80.0)], t),
    ];
    assert!(red.frames(&charging));
    let a = read("c2").await;
    assert_eq!(a["live"], true, "{a}");
    let st = &a["stats"];
    assert_eq!(st["state"]["text"], "Charging");
    assert_eq!(st["chargeStatus"]["text"], "Charging", "the word is the stream's");
    assert_eq!(st["timeToFull"]["text"], "1 h 30 min", "the car's own minutes, from the stream: {st}");
    assert_eq!(st["toAdd"]["text"], "20.0 kWh", "the pack's own figure, from the stream: {st}");
    assert_eq!(st["chargeLimit"]["text"], "80%");
    assert!(st["doneAt"]["value"].as_u64().is_some(), "{st}");
    assert_eq!(st["chargePower"]["value"].as_f64().map(f64::abs), Some(10.0), "{st}");
    // the car's whole minutes count down from when they changed, not from each newer frame: done at holds still
    let done = st["doneAt"]["value"].as_u64().unwrap();
    let later = now_us() + 1_500_000;
    let again = [can_frame(
        0x132,
        &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", 25.0), ("ChargeHoursRemaining132", 90.0)],
        later,
    )];
    assert!(red.frames(&again));
    assert_eq!(read("c2").await["stats"]["doneAt"]["value"].as_u64(), Some(done), "the same minutes, the same end");

    // the charge is done: the word, the state and every charge figure follow at once
    assert!(red.frames(&[can_frame(0x212, &[("BMS_uiChargeStatus", 4.0)], now_us())]));
    let st = read("c2").await["stats"].clone();
    assert_eq!(st["chargeStatus"]["text"], "Complete", "{st}");
    assert_eq!(st["state"]["text"], "Parked", "no longer charging: {st}");
    // (not charging any more: nothing flows, nothing is left to add or wait for: 0, not no value; no time to be done)
    assert_not_charging_zeros(&st);
    for k in ["doneAt", "energyAdded"] {
        assert_eq!(st[k]["value"], Value::Null, "{k}: {st}");
    }

    // a value the stream carried and now says is not available is none, not the Now's older one
    assert!(red.frames(&[inlet_frame(now_us(), 24.0)]));
    assert_eq!(read("c2").await["stats"]["batteryInletTemp"]["text"], "24.0 °C");
    // (1023 raw: SNA)
    assert!(red.frames(&[inlet_frame(now_us(), 1023.0 * 0.125 - 40.0)]));
    assert_eq!(read("c2").await["stats"]["batteryInletTemp"]["text"], "—", "not available: none");

    // a car asleep in its Now whose frames come is awake: charging, then parked
    let grey = live_feed_of(&d, &mut admin, "c3").await;
    assert_eq!(read("c3").await["stats"]["state"]["text"], "Asleep");
    assert!(grey.frames(&[can_frame(0x212, &[("BMS_uiChargeStatus", 3.0)], now_us())]));
    assert_eq!(read("c3").await["stats"]["state"]["text"], "Charging");
    assert!(grey.frames(&[can_frame(0x212, &[("BMS_uiChargeStatus", 0.0)], now_us())]));
    let st = read("c3").await["stats"].clone();
    assert_eq!(
        (st["state"]["text"].clone(), st["chargeStatus"]["text"].clone()),
        (json!("Parked"), json!("Disconnected"))
    );
}

/// A live view whose newest frame arrived `age_ms` ago.
fn live_view(age_ms: u64) -> Option<engine::live_can::LiveCanNow> {
    Some(engine::live_can::LiveCanNow {
        sample: Sample::default(),
        arrived_ms: 1_790_000_000_000,
        age_ms,
        frames: 1,
        seen: 0,
        gear_held: None,
        charging_held: None,
        time_to_full_since_ms: None,
        doing_since_ms: None,
        doing_odometer_km: None,
        lv: Default::default(),
    })
}

/// The car's feed goes quiet for seconds while it still streams (the bridge opening its stream again, mobile data
/// stalling, values sent only when they change): 10 s without a frame is still live, 16 s is not; a feed whose stream
/// is turned off is not live however new its frame.
#[test]
fn the_decks_live_window_holds_a_10_s_gap_and_not_16_s() {
    use web::resources::stream_deck::live_of;
    let fresh = engine::Options::default().live_now_fresh_ms;
    assert_eq!(fresh, 15_000);
    assert!(live_of(live_view(10_000), fresh, || true).is_some(), "a 10 s gap between frames");
    assert!(live_of(live_view(16_000), fresh, || true).is_none(), "16 s without a frame");
    assert!(live_of(live_view(0), fresh, || false).is_none(), "its stream turned off");
    assert!(live_of(None, fresh, || true).is_none());
    // (the switch is asked only for a view still fresh)
    assert!(live_of(live_view(16_000), fresh, || panic!("asked")).is_none());
}

/// The same through the deck's answer with the server's own window: a frame, 10 s without another, still live; 16 s,
/// the Now's values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_decks_answer_is_live_10_s_after_a_frame_and_not_16_s_after() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c2"]).await["token"].as_str().unwrap().to_string();
    let red = live_feed_of(&d, &mut admin, "c2").await;
    let read = || async { d.read(&format!("{READ}?car=c2"), &token).await.json() };
    let sent = std::time::Instant::now();
    assert!(red.frames(&[inlet_frame(now_us(), 30.0)]));
    assert_eq!(read().await["live"], true);
    tokio::time::sleep(std::time::Duration::from_millis(10_000).saturating_sub(sent.elapsed())).await;
    let a = read().await;
    let at = sent.elapsed().as_millis();
    assert!(at < 15_000, "read {at} ms after the frame: too late to tell");
    assert_eq!((a["live"].clone(), a["stats"]["batteryInletTemp"]["text"].clone()), (json!(true), json!("30.0 °C")));
    tokio::time::sleep(std::time::Duration::from_millis(16_000).saturating_sub(sent.elapsed())).await;
    let a = read().await;
    assert_eq!((a["live"].clone(), a["stats"]["batteryInletTemp"]["text"].clone()), (json!(false), json!("19.4 °C")));
}

/// The deck's live window in the tests below (ms): short, so they wait seconds, not the server's 15 s.
const FRESH_MS: u64 = 2_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_the_cars_stream_stops_the_live_stream_goes_back_to_the_now_by_itself() {
    use web::resources::stream_deck::LIVE_RECHECK_MS;
    let d = deck_opts('S', false, engine::Options { live_now_fresh_ms: FRESH_MS, ..engine::Options::default() }).await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c2"]).await["token"].as_str().unwrap().to_string();
    let red = live_feed_of(&d, &mut admin, "c2").await;
    assert!(red.frames(&[inlet_frame(now_us(), 30.0)]));
    let auth = format!("Bearer {token}");
    let client = d.s.client();
    let mut st = client.open_stream("/api/v1/deck/live?car=c2", &[("Authorization", &auth)]).await;
    let first = web::testkit::read_until(&mut st, "30.0 \u{b0}C", 5_000).await;
    assert!(first.contains("\"live\":true"), "{first}");
    // a pause shorter than the window, over a recheck: still live all through it
    tokio::time::sleep(std::time::Duration::from_millis(FRESH_MS * 3 / 5)).await;
    let sent = std::time::Instant::now();
    assert!(red.frames(&[inlet_frame(now_us(), 31.0)]));
    let quiet = web::testkit::read_until(&mut st, "31.0 \u{b0}C", 5_000).await;
    assert!(quiet.contains("31.0 \u{b0}C") && !quiet.contains("\"live\":false"), "{quiet}");
    // no more frames: once the window is over, within a recheck, an answer that is not live, with the Now's value
    let began = std::time::Instant::now();
    let back = web::testkit::read_until(&mut st, "\"live\":false", 10_000).await;
    assert!(back.contains("\"live\":false"), "{back}");
    assert!(back.contains("19.4 \u{b0}C"), "the Now's battery inlet again: {back}");
    // (not before the window is over, counted from the frame's arrival; at most a recheck or two after it, counted from
    // when the deck had it, so neither bound hangs on how long the deck took to send it)
    let (after_frame, took) = (sent.elapsed().as_millis() as u64, began.elapsed().as_millis() as u64);
    assert!(after_frame + 20 >= FRESH_MS, "{after_frame} ms after the frame");
    assert!(took <= FRESH_MS + 2 * LIVE_RECHECK_MS, "{took} ms");
}

/// A stream that ends for the bridge to open the next (its time ran out, the connection dropped) keeps the deck live:
/// the view's freshness decides; so does one whose upload token or car reads as revoked or gone (a token file or the db
/// not read for a moment reads so too). Its live stream turned off, it is not live at once, the deck's live stream
/// woken for it, long before the window is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_feed_turned_off_is_not_live_at_once_and_one_the_bridge_opens_again_stays_live() {
    use web::resources::stream_deck::LIVE_RECHECK_MS;
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c2"]).await["token"].as_str().unwrap().to_string();
    let red = live_feed_of(&d, &mut admin, "c2").await;
    assert!(red.frames(&[inlet_frame(now_us(), 30.0)]));
    let auth = format!("Bearer {token}");
    let client = d.s.client();
    let mut st = client.open_stream("/api/v1/deck/live?car=c2", &[("Authorization", &auth)]).await;
    let first = web::testkit::read_until(&mut st, "30.0 \u{b0}C", 5_000).await;
    assert!(first.contains("\"live\":true"), "{first}");
    let read = || async { d.read(&format!("{READ}?car=c2"), &token).await.json() };

    // the bridge's stream ends to open the next, or its token or car could not be read: the view kept, still live
    let sink = web::resources::live_link::sink(&d.s.app);
    for why in ["again", "idle", "done", "cut", "replaced", "bad_token", "no_car"] {
        sink.ended("c2:upload", why);
        assert!(d.engine.live_can_now(red.car).is_some(), "{why}: the view kept");
    }
    assert_eq!(read().await["live"], true);
    let kept = web::testkit::read_until(&mut st, "\"live\":false", 1_500).await;
    assert!(!kept.contains("\"live\":false"), "{kept}");

    // the car's live stream turned off: not live at once, the view's listeners told by the switch itself
    let mut rx = d.engine.live_can_subscribe();
    let r = admin.patch("/api/v1/integrations/live-links/c2", json!({ "stream": false })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|c| c == red.car), "the view's listeners told");
    let began = std::time::Instant::now();
    let off = web::testkit::read_until(&mut st, "\"live\":false", 5_000).await;
    assert!(off.contains("\"live\":false") && off.contains("19.4 \u{b0}C"), "{off}");
    let took = began.elapsed().as_millis() as u64;
    assert!(took < 2 * LIVE_RECHECK_MS, "{took} ms");
    assert!(d.engine.live_can_now(red.car).is_none(), "the view let go");
    assert!(!red.frames(&[inlet_frame(now_us(), 33.0)]), "its frames not read until a stream opens it again");

    // on again, streaming, and then its stream ended as turned off (as the port ends it at the frames after the switch
    // went off): the sink lets the view go, the deck told
    let red = live_feed_of(&d, &mut admin, "c2").await;
    assert!(red.frames(&[inlet_frame(now_us(), 34.0)]));
    let back = web::testkit::read_until(&mut st, "34.0 \u{b0}C", 5_000).await;
    assert!(back.contains("\"live\":true"), "{back}");
    let mut rx = d.engine.live_can_subscribe();
    sink.ended("c2:upload", "live_off");
    assert_eq!(rx.try_recv().ok(), Some(red.car), "the view's listeners told");
    assert!(d.engine.live_can_now(red.car).is_none());
    let gone = web::testkit::read_until(&mut st, "\"live\":false", 5_000).await;
    assert!(gone.contains("\"live\":false"), "{gone}");
    assert_eq!(read().await["live"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drive_follows_the_live_stream_into_driving_and_back_to_parked() {
    let d = deck_with('Y').await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c3"]).await["token"].as_str().unwrap().to_string();
    let read = || async { d.read(&format!("{READ}?car=c3"), &token).await.json()["stats"].clone() };
    let grey = live_feed_of(&d, &mut admin, "c3").await;
    assert_eq!(read().await["state"]["text"], "Asleep");
    // (DI_gear 4: D)
    let t = now_us();
    let driving = [
        can_frame(0x118, &[("DI_gear", 4.0)], t),
        can_frame(0x257, &[("DI_vehicleSpeed", 50.0)], t),
        can_frame(0x266, &[("RearPower266", 42.5)], t),
    ];
    assert!(grey.frames(&driving));
    let st = read().await;
    assert_eq!((st["state"]["text"].clone(), st["gear"]["text"].clone()), (json!("Driving"), json!("D")), "{st}");
    assert_eq!(st["rearMotorPower"]["value"], json!(42.5), "shown while driving: {st}");
    // (1: P) parked again: the values shown only while driving go
    let t = now_us();
    let parked = [can_frame(0x118, &[("DI_gear", 1.0)], t), can_frame(0x257, &[("DI_vehicleSpeed", 0.0)], t)];
    assert!(grey.frames(&parked));
    let st = read().await;
    assert_eq!((st["state"]["text"].clone(), st["gear"]["text"].clone()), (json!("Parked"), json!("P")), "{st}");
    assert_eq!(st["rearMotorPower"]["value"], Value::Null, "{st}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parked_stays_parked_when_the_gear_goes_not_available_though_the_now_still_says_driving() {
    let d = deck_with('Y').await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let read = || async { d.read(&format!("{READ}?car=c1"), &token).await.json()["stats"].clone() };
    let blue = live_feed_of(&d, &mut admin, "c1").await;
    // Blue's Now (its last log) says driving; the stream says P
    assert_eq!(read().await["state"]["text"], "Driving");
    let t = now_us();
    let parked = [can_frame(0x118, &[("DI_gear", 1.0)], t), can_frame(0x257, &[("DI_vehicleSpeed", 0.0)], t)];
    assert!(blue.frames(&parked));
    assert_eq!(read().await["state"]["text"], "Parked");
    // the inverter sleeps: its gear says not available (7) while other frames come. Still parked (the last gear
    // holds for what the car does), the gear key none
    let t = now_us();
    let asleep_inverter = [can_frame(0x118, &[("DI_gear", 7.0)], t), can_frame(0x257, &[("DI_vehicleSpeed", 0.0)], t)];
    assert!(blue.frames(&asleep_inverter));
    let st = read().await;
    assert_eq!((st["state"]["text"].clone(), st["gear"]["text"].clone()), (json!("Parked"), json!("—")), "{st}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frames_that_come_again_after_a_pause_blank_nothing_not_sent_again_yet() {
    let d = deck_with('Y').await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c2"]).await["token"].as_str().unwrap().to_string();
    let read = || async { d.read(&format!("{READ}?car=c2"), &token).await.json()["stats"].clone() };
    let red = live_feed_of(&d, &mut admin, "c2").await;
    // the inlet 6 s ago, then a pause, then another message: the inlet has run out, but it is not "no longer given"
    assert!(red.frames(&[inlet_frame(now_us() - 6_000_000, 24.0)]));
    assert!(red.frames(&[can_frame(0x212, &[("BMS_uiChargeStatus", 3.0)], now_us())]));
    let st = read().await;
    assert_eq!(st["batteryInletTemp"]["text"], "19.4 °C", "the Now's, not none: {st}");
    // and once it is sent and then not available, none
    assert!(red.frames(&[inlet_frame(now_us(), 24.0)]));
    assert!(red.frames(&[inlet_frame(now_us(), 1023.0 * 0.125 - 40.0)]));
    assert_eq!(read().await["batteryInletTemp"]["text"], "—");
}

/// The deck's Now only reads, as the live Now does: while the history stops (a restart, an import switched to, a
/// move, after which it never runs again here) it still answers, holding no writer, never `503 stopping`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_decks_now_answers_while_the_history_stops() {
    let d = deck().await;
    let mut admin = d.s.admin().await;
    let token = make(&mut admin, &["c1"]).await["token"].as_str().unwrap().to_string();
    let at = d.read(READ, &token).await.json()["at_ms"].as_u64().unwrap();
    d.engine.stopping();
    for path in [READ.to_string(), format!("{READ}/battery"), format!("{READ}?after_ms={}&wait=1", at - 1)] {
        let r = d.read(&path, &token).await;
        assert_eq!(r.status, 200, "{path}: {}", r.text());
    }
    assert_eq!(d.read(READ, &token).await.json()["at_ms"].as_u64(), Some(at));
    assert_eq!(d.engine.writers_running(), 0, "the deck's Now held a writer");
}
