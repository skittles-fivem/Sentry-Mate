#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The lists over the cars (`/fleet/attention`, `/cars`, `/fleet/summary`) on a made-up fleet of eight cars, each
//! with something of its own for the lists to say: a sold car, a typed model, a low tyre against the door placard, a
//! failed log a day older than the logs still waiting for their check, a car that never uploaded, a typed tyre
//! pressure, a pressure the car sends, and a drive that stopped sending with a low battery. Their answers are the
//! ones kept in `lists_same.json` (made before the lists read fewer records: the same answers, field for field), and
//! an attention list reads fewer records than it did then (`attention_reads`). Made-up VINs, names and keys only.
//!
//! Each runs with the lists' digest off (the store read every time) and on ([`Options::list_digest`]), and the digest's
//! own cases follow: a start not done yet, a failed write, a shadow's writes, an account that sees one car.
//!
//! `LISTS_SAME_WRITE=1` writes the answers to the file instead of comparing.

use engine::query::{self, Paging};
use engine::records::{CarMeta, DayRec, LogEntry, Outcome};
use engine::{Engine, Options};
use model::{Car, CarId, Now, Sample, State, VinInfo};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// 2026-01-01T00:00:00Z (record day 20454): long before the test runs, so every car is silent by its data.
const T0_MS: u64 = 1_767_225_600_000;
const DAY_MS: u64 = 86_400_000;
const D0: u32 = 20_454;

fn made_up_car(name: &str, model: char, year: u16, serial: &str, key: Option<&str>) -> Car {
    Car {
        id: 0,
        name: name.into(),
        vehicle_keys: key.map(|k| vec![k.to_string()]).unwrap_or_default(),
        preferred_key: None,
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
        created_ms: T0_MS,
        inputs: Default::default(),
    }
}

fn now_of(car: CarId, at_ms: u64, driving: bool, soc: f64, tpms: [Option<f64>; 4]) -> Now {
    let sample = Sample {
        t_ms: at_ms,
        soc: Some(soc),
        range_km: Some(soc * 4.5),
        charging: Some(false),
        tpms_bar: tpms,
        speed_kmh: Some(if driving { 50.0 } else { 0.0 }),
        ..Sample::default()
    };
    Now { car, at_ms, state: Some(State::Online), driving, sample, ..Now::default() }
}

fn entry(key: &str, status: &str, reason: Option<&str>) -> LogEntry {
    LogEntry {
        key: key.into(),
        outcome: Outcome::Hole { from_ms: 0, to_ms: 1, reason: "failed_check".into() },
        profile: "tesla-3y".into(),
        rules: 1,
        usable: status != "failed",
        status: status.into(),
        reason: reason.map(str::to_string),
        done_ms: T0_MS,
        internal_gps: None,
    }
}

/// A log's name of `key` at `hour` of day `d` (from T0).
fn log_name(key: &str, d: u32, hour: u32, n: u32) -> String {
    format!("{key}_202601{:02}T{hour:02}0000Z_{n}.log.xz", d + 1)
}

/// The car's day records (`logs` of each day: hour and status), and its meta record naming them.
fn days_of(e: &Engine, car: CarId, key: &str, logs: &[(u32, u32, &str)]) {
    let mut days: BTreeMap<u32, DayRec> = BTreeMap::new();
    for (i, &(d, hour, status)) in logs.iter().enumerate() {
        let reason = (status == "failed").then_some("made-up bad signature");
        days.entry(D0 + d).or_default().logs.insert(log_name(key, d, hour, i as u32 + 1), entry(key, status, reason));
    }
    for (d, rec) in &days {
        e.db().kv().put("engine", &format!("car/{car}/day/{d}"), &serde_json::to_vec(rec).unwrap()).unwrap();
    }
    let newest = logs.iter().map(|&(d, h, _)| T0_MS + u64::from(d) * DAY_MS + u64::from(h) * 3_600_000).max();
    let meta = CarMeta {
        days: days.keys().copied().collect::<BTreeSet<u32>>(),
        first_ms: Some(T0_MS),
        newest_ms: newest,
        last_arrived_ms: newest.map(|t| t + 60_000),
        state_since_ms: newest,
        ..CarMeta::default()
    };
    engine::records::put_car_meta(e.db(), car, &meta).unwrap();
}

/// The car's build readings as kept, its gateway sending wheel code 0 (18 in) on days `0..n`.
fn wheel_kept(e: &Engine, car: CarId, n: u32) {
    for d in 0..n {
        let rec = json!({ "stamp": "made-up", "can": { "wheel_type": 0 } });
        e.db().kv().put("vehicle", &format!("car/{car}/day/{}", D0 + d), &serde_json::to_vec(&rec).unwrap()).unwrap();
    }
}

fn patch(e: &Engine, car: CarId, body: Value) {
    let version = query::fleet::car(e, car).unwrap().version;
    let mut body = body.as_object().unwrap().clone();
    body.insert("version".into(), json!(version));
    let query::fleet::Patched::Done(_) = query::fleet::patch_car(e, car, &body).unwrap() else { panic!("stale") };
}

/// The eight cars (`copies` times over: each copy's names, VINs and keys its own), all visible; the lists' digest on or
/// off.
fn fleet(copies: u32, digest: bool) -> (Engine, Vec<CarId>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::new(data.join("can"), v);
    let e = Engine::new(db.clone(), store, Options { list_digest: digest, ..Options::default() });
    let ids = (0..copies).flat_map(|n| eight(&e, n)).collect();
    (e, ids, dir)
}

/// The eight cars of copy `n` (the first copy's names, VINs and keys as they were when `lists_same.json` was made).
fn eight(e: &Engine, n: u32) -> Vec<CarId> {
    let db = e.db();
    let key = |i: usize| if n == 0 { format!("0dd1000000a{}", i + 1) } else { format!("0dd1{n:04x}00a{}", i + 1) };
    let keys: Vec<String> = (0..8).map(key).collect();
    let keys: Vec<&str> = keys.iter().enumerate().map(|(i, k)| if i == 4 { "" } else { k.as_str() }).collect();
    let spec: [(&str, char, u16, &str); 8] = [
        ("Sold one", 'Y', 2024, "GCEK0A"),
        ("Typed", 'Y', 2023, "GCEK0B"),
        ("Placard", '3', 2022, "E1EA7C"),
        ("Failed", '3', 2021, "E1EA7D"),
        ("Never", 'S', 2023, "A1E26E"),
        ("Typed tyres", 'Y', 2024, "GCEK0F"),
        ("Car pressure", '3', 2023, "E1EA7G"),
        ("Low", 'Y', 2025, "GCEK0H"),
    ];
    let mut ids = Vec::new();
    for (i, (name, model, year, serial)) in spec.into_iter().enumerate() {
        let key = Some(keys[i]).filter(|k| !k.is_empty());
        let (name, serial) = if n == 0 {
            (name.to_string(), serial.to_string())
        } else {
            (format!("{name} {n}"), format!("{}{n:02}", &serial[..4]))
        };
        ids.push(db.create_car(made_up_car(&name, model, year, &serial, key)).unwrap().id);
    }
    let k = |i: usize| keys[i];
    // owners' records first (a car's page brings its build up to date; the kept readings come after)
    patch(e, ids[0], json!({ "sold": true, "sold_date": "2026-03-14" }));
    patch(e, ids[1], json!({ "config": { "model": "Model 3", "model_year": 2022 } }));
    patch(e, ids[5], json!({ "config": { "tyre_pressure_front_kpa": 340, "tyre_pressure_rear_kpa": 330 } }));
    let low = [Some(2.9), Some(2.9), Some(2.0), Some(2.9)];
    // 0: sold, with a low tyre and a failed log (the lists say nothing of it, the summary counts it sold)
    days_of(e, ids[0], k(0), &[(0, 10, "failed"), (1, 10, "verified")]);
    db.set_now(now_of(ids[0], T0_MS + DAY_MS, false, 5.0, low)).unwrap();
    // 1: a typed model (a Model 3 of 2022) on 18-inch wheels (read as kept): the rear left under the door placard's
    // 290 kPa; its newest judged log verified, a newer one waiting
    days_of(e, ids[1], k(1), &[(1, 9, "failed"), (2, 9, "verified"), (2, 11, "waiting")]);
    wheel_kept(e, ids[1], 3);
    db.set_now(now_of(ids[1], T0_MS + 2 * DAY_MS, false, 60.0, low)).unwrap();
    // 2: its wheels kept, but no typed model (the VIN's alone give no placard here), and a low tyre
    days_of(e, ids[2], k(2), &[(0, 12, "verified"), (1, 12, "verified"), (2, 12, "verified")]);
    wheel_kept(e, ids[2], 3);
    db.set_now(now_of(ids[2], T0_MS + 2 * DAY_MS, false, 70.0, low)).unwrap();
    // 3: a failed log, then two days of logs still waiting for their check (the failed one is the newest judged)
    days_of(e, ids[3], k(3), &[(0, 8, "verified"), (0, 9, "failed"), (1, 8, "waiting"), (2, 8, "waiting")]);
    db.set_now(now_of(ids[3], T0_MS + 2 * DAY_MS, false, 50.0, [None; 4])).unwrap();
    // 4: never uploaded: no key, no meta record, no Now
    // 5: typed tyre pressures: all four under them
    days_of(e, ids[5], k(5), &[(3, 7, "verified")]);
    db.set_now(now_of(ids[5], T0_MS + 3 * DAY_MS, false, 80.0, low)).unwrap();
    // 6: the car sends its recommended pressures (2.9 bar both axles): the rear left is under them
    days_of(e, ids[6], k(6), &[(3, 6, "unsigned")]);
    let mut n = now_of(ids[6], T0_MS + 3 * DAY_MS, false, 40.0, low);
    n.sample.extra.tire_recommended_front_bar = Some(2.9);
    n.sample.extra.tire_recommended_rear_bar = Some(2.9);
    n.sample.extra.tires_mapped = Some(true);
    db.set_now(n).unwrap();
    // 7: stopped mid-drive with a low battery
    days_of(e, ids[7], k(7), &[(3, 5, "verified")]);
    db.set_now(now_of(ids[7], T0_MS + 3 * DAY_MS, true, 6.0, [Some(2.9); 4])).unwrap();
    ids
}

/// The three lists' answers over `visible`, and the records the attention list read.
fn answers(e: &Engine, visible: &[CarId]) -> (Value, u64) {
    let before = e.db().kv().reads();
    let attention = query::fleet::attention(e, visible, &Paging::default()).unwrap();
    let read = e.db().kv().reads() - before;
    let cars = query::fleet::cars(e, visible, &Default::default(), &Paging::default()).unwrap();
    let by_name = query::fleet::CarsQuery { sort: Some("name".into()), ..Default::default() };
    let cars_by_name = query::fleet::cars(e, visible, &by_name, &Paging::default()).unwrap();
    let summary = query::fleet::summary(e, visible).unwrap();
    let mut v = json!({ "attention": attention, "cars": cars, "cars_by_name": cars_by_name, "summary": summary });
    // (when the list was asked is not the fleet's)
    strip_now(&mut v);
    (v, read)
}

/// The answers' fields that follow the clock of the run, left out (`stale` of a long-past Now is always true).
fn strip_now(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("as_of_ms");
            m.values_mut().for_each(strip_now);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_now),
        _ => {}
    }
}

#[test]
fn the_lists_answer_as_before_and_read_fewer_records() {
    lists_answer_as_before(false);
}

#[test]
fn the_lists_answer_as_before_and_read_fewer_records_with_the_digest() {
    lists_answer_as_before(true);
}

fn lists_answer_as_before(digest: bool) {
    let (e, ids, _dir) = fleet(1, digest);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/lists_same.json");
    let (first, read_cold) = answers(&e, &ids);
    // asked again (nothing changed): the same, and as many records read or fewer
    let (again, read) = answers(&e, &ids);
    assert_eq!(first, again);
    assert!(read <= read_cold, "{read} > {read_cold}");
    if digest {
        // (every car's records known after the first: nothing read)
        assert_eq!(read, 0, "the attention list read {read} records again ({read_cold} the first time)");
    }
    let got = json!({ "answers": first, "attention_reads": read });
    let kept: Option<Value> = std::fs::read_to_string(&path).ok().map(|t| serde_json::from_str(&t).unwrap());
    if std::env::var_os("LISTS_SAME_WRITE").is_some() {
        // (the count of reads is the one of before, once there is one: what fewer reads are counted against)
        let mut out = got.clone();
        if let Some(n) = kept.as_ref().map(|k| k["attention_reads"].clone()).filter(Value::is_u64) {
            out["attention_reads"] = n;
        }
        std::fs::write(&path, serde_json::to_string_pretty(&out).unwrap() + "\n").unwrap();
        return;
    }
    let want = kept.expect("tests/lists_same.json");
    assert_eq!(
        got["answers"],
        want["answers"],
        "the lists' answers changed:\n{}",
        serde_json::to_string_pretty(&got["answers"]).unwrap()
    );
    println!(
        "attention list (digest {}): {read} records read, {read_cold} the first time (before: {})",
        if digest { "on" } else { "off" },
        want["attention_reads"]
    );
    assert!(
        read < want["attention_reads"].as_u64().unwrap(),
        "the attention list reads {read} records, as many as before ({}) or more",
        want["attention_reads"]
    );
    // the codes the fixture is for, so the file cannot quietly lose them
    let codes = |car: CarId| -> Vec<String> {
        let a = got["answers"]["attention"]["items"].as_array().unwrap();
        a.iter().filter(|i| i["car"] == json!(format!("c{car}"))).map(|i| i["code"].as_str().unwrap().into()).collect()
    };
    assert!(codes(ids[0]).is_empty(), "a sold car raises nothing");
    let silent = |car: CarId| {
        let h = query::system::health(&e, car, &query::Period::all()).unwrap().body;
        h.reasons.contains(&"upload_silence")
    };
    assert!(silent(ids[3]) && !silent(ids[0]), "nor is it silent for Data health and MQTT: no upload is expected");
    assert!(codes(ids[1]).contains(&"tyre_low".to_string()), "{:?}", codes(ids[1]));
    assert!(!codes(ids[1]).contains(&"trust_failed".to_string()), "{:?}", codes(ids[1]));
    assert!(codes(ids[3]).contains(&"trust_failed".to_string()), "{:?}", codes(ids[3]));
    assert!(codes(ids[5]).contains(&"tyre_low".to_string()), "{:?}", codes(ids[5]));
    assert!(codes(ids[6]).contains(&"tyre_low".to_string()), "{:?}", codes(ids[6]));
    assert!(codes(ids[7]).contains(&"low_battery".to_string()), "{:?}", codes(ids[7]));
    assert_eq!(got["answers"]["summary"]["sold"], json!(1));

    // one car only: nothing of the others
    let (one, _) = answers(&e, &ids[2..3]);
    let text = one.to_string();
    for (i, other) in ids.iter().enumerate().filter(|(i, _)| *i != 2) {
        assert!(!text.contains(&format!("\"c{other}\"")), "car {i} in {text}");
    }
}

/// The car's attention codes as the attention list says them.
fn codes_of(e: &Engine, car: CarId) -> Vec<&'static str> {
    let a = query::fleet::attention(e, &[car], &Paging::default()).unwrap();
    let mut v: Vec<&'static str> = a.items.iter().map(|a| a.code).collect();
    v.sort_unstable();
    v
}

/// A day's record written as the store has it (any writer: the list keeps nothing it would not read again).
fn day_put(e: &Engine, car: CarId, d: u32, logs: &[(u32, &str)]) {
    let mut rec = DayRec::default();
    for (i, &(hour, status)) in logs.iter().enumerate() {
        let reason = (status == "failed").then_some("made-up bad signature");
        rec.logs.insert(log_name("0dd1000000a4", d, hour, 100 + i as u32), entry("0dd1000000a4", status, reason));
    }
    e.db().kv().put("engine", &format!("car/{car}/day/{}", D0 + d), &serde_json::to_vec(&rec).unwrap()).unwrap();
}

/// What a car's newest judged log was is kept between lists, and follows every change of the days it was read of:
/// the newest day's, an older day's, a day taken back to what it was, and a newer day.
#[test]
fn the_newest_judged_log_follows_every_change_of_its_days() {
    newest_judged_follows(false);
}

#[test]
fn the_newest_judged_log_follows_every_change_of_its_days_with_the_digest() {
    newest_judged_follows(true);
}

fn newest_judged_follows(digest: bool) {
    let (e, ids, _dir) = fleet(1, digest);
    let car = ids[3];
    let failed = |e: &Engine| codes_of(e, car).contains(&"trust_failed");
    assert!(failed(&e) && failed(&e), "the failed log a day before the waiting ones");
    // the newest day gets a verified log: that one is the newest judged
    day_put(&e, car, 2, &[(8, "waiting"), (9, "verified")]);
    assert!(!failed(&e));
    // the newest day with waiting logs only again: the failed log again
    day_put(&e, car, 2, &[(8, "waiting")]);
    assert!(failed(&e));
    assert!(failed(&e));
    // the older day's failed log worked on again, now verified
    day_put(&e, car, 0, &[(8, "verified"), (9, "verified")]);
    assert!(!failed(&e));
    // a newer day, with a failed log
    day_put(&e, car, 3, &[(7, "failed")]);
    let mut meta = engine::records::car_meta(e.db(), car).unwrap();
    meta.days.insert(D0 + 3);
    engine::records::put_car_meta(e.db(), car, &meta).unwrap();
    assert!(failed(&e));
    let a = query::fleet::attention(&e, &[car], &Paging::default()).unwrap();
    let f = a.items.iter().find(|a| a.code == "trust_failed").unwrap();
    assert_eq!(f.since_ms, Some(T0_MS + 3 * DAY_MS + 7 * 3_600_000));
    // the newer day gone from the meta record again: the days before it, all verified
    meta.days.remove(&(D0 + 3));
    engine::records::put_car_meta(e.db(), car, &meta).unwrap();
    assert!(!failed(&e));
}

/// Over many cars the attention list's loop is shared out to threads: its items are the ones each car gives alone
/// (the list sorts them, so the order the parts are put back in is tested on its own: `parts_put_back_in_order`).
#[test]
fn many_cars_shared_out_give_each_cars_items() {
    many_cars_shared_out(false);
}

#[test]
fn many_cars_shared_out_give_each_cars_items_with_the_digest() {
    many_cars_shared_out(true);
}

fn many_cars_shared_out(digest: bool) {
    let (e, ids, _dir) = fleet(5, digest);
    assert!(ids.len() >= 40);
    let all = query::fleet::attention(&e, &ids, &WHOLE).unwrap().items;
    let mut each: Vec<query::fleet::Attention> =
        ids.iter().flat_map(|&c| query::fleet::attention(&e, &[c], &WHOLE).unwrap().items).collect();
    // (the list's own order: the newest first, then by car and code)
    each.sort_by(|a, b| {
        let key = |x: &query::fleet::Attention| (x.since_ms.unwrap_or(0), format!("{}:{}", x.car.0, x.code));
        key(b).partial_cmp(&key(a)).unwrap()
    });
    assert_eq!(all.len(), each.len());
    assert_eq!(serde_json::to_value(&all).unwrap(), serde_json::to_value(&each).unwrap());
    // and again (the kept newest judged logs): the same
    assert_eq!(query::fleet::attention(&e, &ids, &WHOLE).unwrap().items, all);
}

/// A page holding every item.
const WHOLE: Paging = Paging { limit: Some(500), after: None };

/// The answers kept in `lists_same.json` (made reading the store).
fn kept_answers() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/lists_same.json");
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    kept["answers"].clone()
}

/// The lists' answers as the store gives them now: an engine with the digest off, over the same data folder.
fn from_disk(e: &Engine, visible: &[CarId]) -> Value {
    let off = Engine::new(e.db().clone(), e.store().clone(), Options { list_digest: false, ..Options::default() });
    answers(&off, visible).0
}

fn stats(e: &Engine) -> engine::DigestStats {
    e.list_digest_stats().expect("the lists' digest is on")
}

fn agree(e: &Engine, ids: &[CarId]) {
    for &c in ids {
        if let Err(why) = e.list_digest_agrees_for_tests(c) {
            panic!("{why}");
        }
    }
}

/// An account that sees one car: the lists answer of that car alone, and neither their loop over the cars nor the
/// lists' digest ever looks up another.
fn stay_within_visible(digest: bool) {
    let (e, ids, _dir) = fleet(1, digest);
    let looped = Arc::new(std::sync::Mutex::new(BTreeSet::new()));
    let looked = Arc::new(std::sync::Mutex::new(BTreeSet::new()));
    let l = looped.clone();
    e.fleet_car_hook_for_tests(Some(Arc::new(move |c| {
        l.lock().unwrap().insert(c);
    })));
    let l = looked.clone();
    e.list_digest_lookup_hook_for_tests(Some(Arc::new(move |c| {
        l.lock().unwrap().insert(c);
    })));
    let one = &ids[1..2];
    for _ in 0..2 {
        let (v, _) = answers(&e, one);
        let text = v.to_string();
        for other in ids.iter().filter(|&&c| c != ids[1]) {
            assert!(!text.contains(&format!("\"c{other}\"")), "car {other} in {text}");
        }
        assert!(text.contains(&format!("\"c{}\"", ids[1])));
    }
    assert_eq!(*looped.lock().unwrap(), BTreeSet::from([ids[1]]));
    let looked = looked.lock().unwrap().clone();
    if digest {
        assert_eq!(looked, BTreeSet::from([ids[1]]));
    } else {
        assert!(looked.is_empty(), "{looked:?}");
    }
}

#[test]
fn lists_stay_within_visible() {
    stay_within_visible(false);
}

#[test]
fn lists_stay_within_visible_with_the_digest() {
    stay_within_visible(true);
}

/// Once every car was read in at start, the lists read nothing from the store, and answer as the store does.
#[test]
fn lists_read_nothing_from_disk_once_seeded() {
    let (e, ids, _dir) = fleet(1, true);
    e.list_digest_seed_for_tests();
    assert!(e.list_digest_wait_seeded_for_tests());
    assert_eq!(stats(&e).seeded, ids.len() as u64);
    let fallbacks = stats(&e).fallbacks;
    let before = e.db().kv().reads();
    let (got, attention_reads) = answers(&e, &ids);
    let read = e.db().kv().reads() - before;
    println!("once read in: {read} records read by the three lists, {attention_reads} by the attention list");
    assert_eq!(read, 0, "records read");
    assert_eq!(stats(&e).fallbacks, fallbacks, "values read from the store");
    assert_eq!(got, kept_answers());
    assert_eq!(got, from_disk(&e, &ids));
    agree(&e, &ids);
}

/// A write that fails (here before its rename) leaves the digest's value unknown: the lists read the store again and
/// show what it holds, the value before.
#[test]
fn failed_write_is_unknown() {
    let (e, ids, _dir) = fleet(1, true);
    let (first, _) = answers(&e, &ids);
    let car = ids[1];
    assert!(e.list_digest_known_for_tests(car).contains(&"owner".to_string()));
    let unsure = stats(&e).unsure;
    let version = query::fleet::car(&e, car).unwrap().version;
    let mut body = serde_json::Map::new();
    body.insert("config".into(), json!({ "model": "Model Y" }));
    body.insert("version".into(), json!(version));
    e.db().crash_at(Some(db::Crash::BeforeRename));
    assert!(query::fleet::patch_car(&e, car, &body).is_err());
    e.db().crash_at(None);
    assert!(stats(&e).unsure > unsure);
    assert!(!e.list_digest_known_for_tests(car).contains(&"owner".to_string()));
    let fallbacks = stats(&e).fallbacks;
    let (after, _) = answers(&e, &ids);
    assert!(stats(&e).fallbacks > fallbacks, "read from the store again");
    assert_eq!(after, first, "the value before");
    assert_eq!(after, from_disk(&e, &ids));
    agree(&e, &ids);
}

/// A full rebuild's shadow writes to its own store: the digest is not told of them. The switch then removes the car's
/// records and copies the shadow's over, straight in the store: the lists follow.
#[test]
fn shadow_writes_ignored() {
    let (e, ids, _dir) = fleet(1, true);
    let (first, _) = answers(&e, &ids);
    let car = ids[3];
    let (sdb, _) = e.db().shadow(".digest-shadow", car).unwrap();
    let before = stats(&e);
    let meta = CarMeta { days: [D0 + 1].into(), first_ms: Some(T0_MS), ..CarMeta::default() };
    engine::records::put_car_meta(&sdb, car, &meta).unwrap();
    sdb.kv().put("fleet", &format!("car/{car}/owner"), br#"{"sold":true}"#).unwrap();
    let day: DayRec =
        serde_json::from_slice(&e.db().kv().get("engine", &format!("car/{car}/day/{}", D0 + 1)).unwrap().unwrap())
            .unwrap();
    let mut day = day;
    day.logs.values_mut().for_each(|en| en.status = "verified".into());
    sdb.kv().put("engine", &format!("car/{car}/day/{}", D0 + 1), &serde_json::to_vec(&day).unwrap()).unwrap();
    let after = stats(&e);
    assert_eq!((after.notes, after.unsure), (before.notes, before.unsure), "told of the shadow's writes");
    let (again, read) = answers(&e, &ids);
    assert_eq!(again, first);
    assert_eq!(read, 0);
    // the switch
    for key in e.db().kv().keys("engine").unwrap() {
        if key == format!("car/{car}") || key.starts_with(&format!("car/{car}/day/")) {
            e.db().kv().delete("engine", &key).unwrap();
        }
    }
    for key in sdb.kv().keys("engine").unwrap() {
        if key == format!("car/{car}") || key.starts_with(&format!("car/{car}/day/")) {
            let v = sdb.kv().get("engine", &key).unwrap().unwrap();
            e.db().kv().put("engine", &key, &v).unwrap();
        }
    }
    let (switched, _) = answers(&e, &ids);
    assert_ne!(switched, first, "the shadow's records listed");
    assert_eq!(switched, from_disk(&e, &ids));
    agree(&e, &ids);
}

/// After a restart the lists read the store until the cars are read in (here held back): they answer as before, from
/// the store; once read in, they read nothing.
#[test]
fn restart_falls_back_until_seeded() {
    let (e, ids, _dir) = fleet(1, true);
    answers(&e, &ids);
    let (db, store) = (e.db().clone(), e.store().clone());
    drop(e);
    let e = Engine::new(db, store, Options { list_digest: true, ..Options::default() });
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    e.list_digest_seed_hook_for_tests(Some(Arc::new(move |_| {
        // (until the test lets it go: then every car at once)
        let _ = wait.lock().unwrap().recv();
    })));
    e.list_digest_seed_for_tests();
    let (got, _) = answers(&e, &ids);
    let s = stats(&e);
    assert!(s.fallbacks > 0 && s.seeded == 0 && !s.seed_done, "{s:?}");
    assert_eq!(got, kept_answers());
    drop(go);
    assert!(e.list_digest_wait_seeded_for_tests());
    let before = e.db().kv().reads();
    let (again, _) = answers(&e, &ids);
    assert_eq!(e.db().kv().reads() - before, 0);
    assert_eq!(again, got);
    agree(&e, &ids);
}
