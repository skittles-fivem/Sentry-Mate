#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Old CAN logs trimmed in the background (`engine::trim`): off until it is turned on, and then the car's history made
//! again from the trimmed logs is the same as from the whole ones; whatever is in doubt is left whole; nothing is
//! trimmed while anything else goes on; a stop or a restart part way leaves every log whole or trimmed. Made-up logs
//! (frames made with the DBC's own signal layouts, a made-up VIN, positions in the open sea, a made-up signing key).

use dbc::{Mux, Profile, Signal};
use engine::query::can_import::{self, Pass};
use engine::query::{self, Paging, Period};
use engine::trim::MIN_DAYS;
use engine::{Engine, Options};
use import::zip::ManagerZip;
use ingest::{Judge, Store};
use model::{CarProfile, Sample, Stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

const KEY: &str = "feedc0ffee42";
/// 2026-01-01T00:00:00Z.
const T0_MS: u64 = 1_767_225_600_000;
/// A made-up VIN (maker `XP7`, no real car's).
const VIN: &[u8; 17] = b"XP7YGCEK0RB000042";
/// Made-up positions in the open sea.
const LAT: f64 = 10.0;
const LON: f64 = -30.0;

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

#[derive(Clone, Copy)]
enum Minute {
    Drive,
    Parked,
    Charging,
    Quiet,
}

const DAY: [Minute; 6] =
    [Minute::Drive, Minute::Parked, Minute::Charging, Minute::Charging, Minute::Parked, Minute::Quiet];

/// A message no DBC set names and nothing reads.
const UNKNOWN: u32 = 0x7F1;

/// One minute's log as candump text: what the car does, and after every tenth of a second five unknown frames whose
/// bytes don't pack.
fn text(i: u64, what: Minute, unknown: bool) -> String {
    let start = T0_MS + i * 60_000;
    let mut log = String::from("# canbridge v1 app=test\n");
    if i == 0 {
        let mut pages = [[0u8; 8]; 3];
        pages[0][0] = 0x10;
        pages[0][5..8].copy_from_slice(&VIN[0..3]);
        pages[1][0] = 0x11;
        pages[1][1..8].copy_from_slice(&VIN[3..10]);
        pages[2][0] = 0x12;
        pages[2][1..8].copy_from_slice(&VIN[10..17]);
        for (k, p) in pages.iter().enumerate() {
            let hex: String = p.iter().map(|b| format!("{b:02X}")).collect();
            writeln!(log, "({}.{:06}) can0 405#{hex}", start / 1000, 5000 + k * 1000).unwrap();
        }
    }
    for k in 0..600u64 {
        let t = start + 10 + k * 100;
        let secs = (t - T0_MS) as f64 / 1000.0;
        let moving = matches!(what, Minute::Drive) && k < 500;
        let driven_s = if i == 0 { secs.min(50.0) } else { 50.0 };
        let odo = 12_345.0 + 36.0 * driven_s / 3600.0;
        log += &frame(t, &[("DI_gear", if moving { 4.0 } else { 1.0 })]);
        log += &frame(t + 1, &[("DI_vehicleSpeed", if moving { 36.0 } else { 0.0 })]);
        let amps = match what {
            Minute::Drive if moving => 25.0,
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
            let lon = LON + driven_s * 0.01 / 110.0;
            log += &frame(t + 6, &[("GPSLatitude04F", LAT), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 5.0)]);
        }
        for n in (0..5).filter(|_| unknown) {
            let bytes = Sha256::digest(format!("noise {i} {k} {n}"));
            let (at, hex) = (t + 10 + n * 5, hex::encode_upper(&bytes[..8]));
            writeln!(log, "({}.{:06}) can0 {UNKNOWN:03X}#{hex}", at / 1000, (at % 1000) * 1000).unwrap();
        }
    }
    log
}

struct Log {
    name: String,
    xz: Vec<u8>,
    side: Value,
}

impl Log {
    fn side_name(&self) -> String {
        format!("{}.json", self.name)
    }
}

const N: u64 = DAY.len() as u64;

/// The day's logs, signed in order; `change` may do something to a log's text and sidecar before it is signed.
fn day(change: impl Fn(u64, &mut String, &mut Value)) -> Vec<Log> {
    let mut signer = synth::Signer::from_seed(b"can trim test");
    (0..N)
        .map(|i| {
            let what = DAY[i as usize];
            let mut t = text(i, what, true);
            let start = T0_MS + i * 60_000;
            let mut side = json!({
                "format": "canbridge-candump-xz/1",
                "start_wall_ms": start,
                "end_wall_ms": start + 60_000,
                "closed_because": if matches!(what, Minute::Quiet) { "quiet" } else { "rotate" },
                "bus": { "can0": "vehicle", "can1": "chassis" },
            });
            change(i, &mut t, &mut side);
            let name = format!("{KEY}_20260101T00{i:02}00Z_{}.log.xz", i + 1);
            let xz = logfmt::pack(t.as_bytes(), 6).unwrap();
            side["integrity"] = signer.sign(KEY, &name, &xz);
            Log { name, xz, side }
        })
        .collect()
}

fn same_day() -> Vec<Log> {
    day(|_, _, _| {})
}

struct Kit {
    dir: tempfile::TempDir,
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
    let engine = Engine::new(db.clone(), store.clone(), Options { workers: 2, ..Options::default() });
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    later(&engine, 40);
    Kit { dir, store, judge, engine, db }
}

/// A server that decoded these logs.
async fn kit_with(logs: &[Log]) -> (Kit, u32) {
    let k = kit();
    for l in logs {
        k.put(&l.name, &l.xz).await;
        k.put(&l.side_name(), &serde_json::to_vec(&l.side).unwrap()).await;
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    let car = k.db.car_for_key(KEY).unwrap().expect("a car for the key");
    (k, car)
}

impl Kit {
    async fn put(&self, name: &str, bytes: &[u8]) {
        let sha = hex::encode(Sha256::digest(bytes));
        let r = self.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
        assert!(r.complete);
        self.judge.arrived(name).await.unwrap();
    }

    fn on(&self) {
        turn_on(&self.engine);
    }

    /// The names of the logs that are trimmed now.
    fn trimmed(&self, logs: &[Log]) -> Vec<String> {
        logs.iter().map(|l| l.name.clone()).filter(|n| self.store.trimmed(n).unwrap().is_some()).collect()
    }

    /// Every file of the car's logs and its bytes.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(d: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    let bytes = std::fs::read(&p).unwrap_or_default();
                    out.insert(p, bytes);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.dir.path().join("data/can").join(KEY), &mut out);
        out
    }

    fn kept(&self) -> Vec<String> {
        self.db.kv().keys("engine").unwrap().into_iter().filter(|n| n.starts_with("trim/")).collect()
    }

    /// The car's history: every sample, its drives and charges (not the rows' own ids) and its list of logs.
    fn history(&self, car: u32) -> History {
        tokio::task::block_in_place(|| {
            let e = &self.engine;
            let logs = query::system::logs(e, car, &Period::all(), &Paging::first(100)).unwrap().body.items;
            let mut drives = query::drives::drives(e, car, &Default::default(), &Paging::default()).unwrap().body.items;
            drives.iter_mut().for_each(|d| d.id.clear());
            let mut charges =
                query::charges::charges(e, &[car], &Default::default(), &Paging::default()).unwrap().items;
            charges.iter_mut().for_each(|c| c.id.clear());
            History {
                samples: self.db.read_points::<Sample>(car, Stream::Smo, T0_MS, T0_MS + 3_600_000).unwrap(),
                drives,
                charges,
                logs: logs
                    .into_iter()
                    .map(|l| format!("{} {:?} {:?} {:?} {:?}", l.name, l.result, l.decoded, l.size_bytes, l.samples))
                    .collect(),
            }
        })
    }
}

#[derive(Debug, PartialEq)]
struct History {
    samples: Vec<Sample>,
    drives: Vec<query::drives::DriveView>,
    charges: Vec<query::charges::ChargeView>,
    logs: Vec<String>,
}

const DAY_MS: u64 = 86_400_000;

/// It is so many days from now, for the logs' ages (the logs come here now, whatever their names say).
fn later(e: &Engine, days: u64) {
    e.set_trim_clock_for_tests(Some(engine::now_ms() + days * DAY_MS));
}

fn turn_on(e: &Engine) {
    later(e, 40);
    e.set_trim_blocker(Arc::new(|| None));
    e.set_can_trim(true, MIN_DAYS);
}

/// One pass. Whether it got to its end.
fn pass(e: &Engine) -> bool {
    tokio::task::block_in_place(|| e.trim_now())
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

async fn rebuilt(e: &Engine, car: u32) {
    e.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
    // (while it runs nothing is trimmed)
    let why = e.trim_blocked();
    if e.full_rebuild_status().unwrap().unwrap().running() {
        assert_eq!(why, Some("rebuild"));
    }
    for _ in 0..6000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
            e.idle().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end");
}

/// The logs in the car's folder, or in their day's pack: trimmed, and the car's history made again from them, it is the
/// same history; the store and the checks say of every log what they said before.
#[test]
fn a_history_made_again_from_trimmed_logs_is_the_same() {
    for packed in [false, true] {
        rt().block_on(async {
            let logs = same_day();
            let (k, car) = kit_with(&logs).await;
            if packed {
                let r = tokio::task::block_in_place(|| k.store.pack_finished(T0_MS + 30 * 86_400_000, &|| false));
                assert_eq!((r.days, r.failed), (1, 0), "{r:?}");
            }
            let before = k.history(car);
            assert_eq!((before.drives.len(), before.charges.len()), (1, 1));
            assert!(before.samples.len() > 300);
            k.on();
            assert!(pass(&k.engine));
            assert_eq!(k.trimmed(&logs).len() as u64, N);

            let s = k.engine.can_trim();
            let was: u64 = logs.iter().map(|l| l.xz.len() as u64).sum();
            assert_eq!((s.trimmed_logs, s.before_bytes, s.whole_logs), (N, was, 0), "{s:?}");
            assert_eq!(s.saved_bytes, was - s.after_bytes);
            assert!(s.after_bytes * 2 < was, "{s:?}");
            assert_eq!((s.left_logs, s.left_bytes, s.state, s.why), (Some(0), Some(0), "waiting", None));
            assert!(s.finished_ms.is_some() && s.progress_ms.is_some() && s.last_error.is_none());

            assert_eq!(k.history(car), before);
            rebuilt(&k.engine, car).await;
            assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
            assert_eq!(k.history(car), before);
            for l in &logs {
                assert_eq!(k.store.hash(&l.name).await.unwrap().0, hex::encode(Sha256::digest(&l.xz)));
                let r = k.engine.judge().record(KEY, &l.name).await.unwrap();
                assert_eq!(r.status, ingest::judge::Status::Verified);
            }
            // a pass again finds nothing to do, and changes nothing
            let files = k.files();
            assert!(pass(&k.engine));
            assert_eq!(k.engine.can_trim().trimmed_logs, N);
            assert_eq!(k.files(), files);
        });
    }
}

#[test]
fn a_server_nobody_set_up_writes_nothing() {
    rt().block_on(async {
        let logs = same_day();
        let (k, _) = kit_with(&logs).await;
        let before = k.files();
        // not told yet; told that it is off; and the status asked for
        for told in [false, true] {
            if told {
                k.engine.set_can_trim(false, MIN_DAYS);
            }
            assert!(!pass(&k.engine));
            let s = k.engine.can_trim();
            assert_eq!((s.enabled, s.days, s.state, s.why), (false, 30, "off", None));
            assert_eq!((s.trimmed_logs, s.left_logs, s.whole_logs), (0, None, 0));
        }
        assert_eq!(k.engine.trim_blocked(), Some("off"));
        assert!(k.kept().is_empty() && k.trimmed(&logs).is_empty());
        assert_eq!(k.files(), before);
        // days under 30 are 30
        k.engine.set_can_trim(false, 3);
        assert_eq!(k.engine.can_trim().days, 30);
    });
}

#[test]
fn a_log_younger_than_the_days_set_is_whole() {
    rt().block_on(async {
        let logs = same_day();
        let (k, _) = kit_with(&logs).await;
        k.engine.set_trim_blocker(Arc::new(|| None));
        k.engine.set_can_trim(true, 36_500);
        assert!(pass(&k.engine));
        assert!(k.trimmed(&logs).is_empty() && k.kept().is_empty());
        assert_eq!(k.engine.can_trim().left_logs, Some(0));
    });
}

/// The server's clock was ahead when the pass began and is put right while the pass waits for it, or right before a
/// swap: no log younger than the days set is trimmed, nor marked as one that can't be.
#[test]
fn a_clock_put_right_meanwhile_trims_no_younger_log() {
    // (asked: once by the plan, once before each log, once at its swap)
    for right_at in [1, 2] {
        rt().block_on(async {
            let logs = same_day();
            let (k, _) = kit_with(&logs).await;
            let now = engine::now_ms();
            // the logs are 60 days short of the days set when the clock is right, and long over them when it is not
            let days = (now - T0_MS) / DAY_MS + 100;
            let (right, wrong) = (now + 40 * DAY_MS, now + (days + 10) * DAY_MS);
            k.engine.set_trim_clock_for_tests(Some(wrong));
            let (asked, e) = (Arc::new(AtomicU64::new(0)), k.engine.clone());
            k.engine.set_trim_blocker(Arc::new(move || {
                let n = asked.fetch_add(1, Ordering::SeqCst);
                if n == right_at {
                    e.set_trim_clock_for_tests(Some(right));
                }
                (right_at == 1 && n == 0).then_some("clock")
            }));
            k.engine.set_can_trim(true, days);
            assert!(pass(&k.engine));
            assert!(k.trimmed(&logs).is_empty());
            let s = k.engine.can_trim();
            if right_at == 1 {
                assert!(k.kept().is_empty() && s.left_logs == Some(0), "{s:?}");
            }
            assert!(s.whole.keys().all(|why| why == "too_new"), "{s:?}");
            for l in &logs {
                assert_eq!(k.store.read_here(&l.name).unwrap().unwrap().as_slice(), l.xz.as_slice());
            }
            // once they are that old they are trimmed
            k.engine.set_trim_clock_for_tests(Some(wrong));
            assert!(pass(&k.engine));
            assert_eq!(k.trimmed(&logs).len() as u64, N);
        });
    }
}

/// A device whose clock was months behind names a new log as an old one: it waits until it has been here that long.
#[test]
fn a_new_log_with_an_old_name_waits_until_it_is_old() {
    rt().block_on(async {
        let logs = same_day();
        let (k, _) = kit_with(&logs).await;
        k.on();
        for days in [0, 29] {
            later(&k.engine, days);
            assert!(pass(&k.engine));
            assert!(k.trimmed(&logs).is_empty(), "{days} days after they came");
            assert_eq!(k.engine.can_trim().whole, BTreeMap::from([("too_new".to_string(), N)]));
        }
        later(&k.engine, 31);
        assert!(pass(&k.engine));
        assert_eq!(k.trimmed(&logs).len() as u64, N);
        assert_eq!(k.engine.can_trim().whole_logs, 0);
    });
}

/// A new file that could not be made is no word on the log: it stays whole and is tried again.
#[test]
fn a_swap_that_failed_is_tried_again() {
    for packed in [false, true] {
        rt().block_on(async {
            let logs = same_day();
            let (k, _) = kit_with(&logs).await;
            if packed {
                tokio::task::block_in_place(|| k.store.pack_finished(T0_MS + 30 * DAY_MS, &|| false));
            }
            k.on();
            k.store.trim_stop_at(Some(ingest::store::TrimStop::Checked));
            assert!(pass(&k.engine));
            k.store.trim_stop_at(None);
            assert!(k.trimmed(&logs).is_empty());
            let s = k.engine.can_trim();
            assert_eq!(s.whole, BTreeMap::from([("not_written".to_string(), N)]));
            assert!(s.last_error.is_some());
            assert!(pass(&k.engine));
            assert_eq!(k.trimmed(&logs).len() as u64, N);
            assert_eq!(k.engine.can_trim().whole_logs, 0);
        });
    }
}

/// A log that is damaged stays whole for good; one whose file could not be read this once is tried again.
#[test]
fn a_failed_read_is_no_damaged_log() {
    use std::os::unix::fs::PermissionsExt;
    rt().block_on(async {
        let logs = same_day();
        let (k, _) = kit_with(&logs).await;
        let file = |i: usize| k.dir.path().join("data/can").join(KEY).join(&logs[i].name);
        let mut b = std::fs::read(file(0)).unwrap();
        let mid = b.len() / 2;
        b[mid] ^= 1;
        std::fs::write(file(0), b).unwrap();
        let mode = |m| std::fs::set_permissions(file(1), std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o000);
        // (root reads it all the same)
        let refused = std::fs::read(file(1)).is_err();
        k.on();
        assert!(pass(&k.engine));
        let mut whole = BTreeMap::from([("unreadable".to_string(), 1)]);
        if refused {
            whole.insert("not_read".into(), 1);
        }
        assert_eq!(k.engine.can_trim().whole, whole);
        mode(0o600);
        assert!(pass(&k.engine));
        assert_eq!(k.trimmed(&logs[1..]).len() as u64, N - 1);
        assert_eq!(k.engine.can_trim().whole, BTreeMap::from([("unreadable".to_string(), 1)]));
    });
}

#[test]
fn what_is_in_doubt_is_left_whole_and_counted_by_its_reason() {
    rt().block_on(async {
        let mut logs = day(|i, t, side| match i {
            // frames on a bus its sidecar does not name
            1 => side["bus"] = json!({ "can1": "chassis" }),
            // nothing unknown in it
            2 => *t = text(2, DAY[2], false),
            _ => {}
        });
        // no signature
        logs[3].side.as_object_mut().unwrap().remove("integrity");
        let (k, _) = kit_with(&logs).await;
        // its sidecar is gone
        std::fs::remove_file(k.dir.path().join("data/can").join(KEY).join(logs[4].side_name())).unwrap();
        k.on();
        assert!(pass(&k.engine));
        assert_eq!(k.trimmed(&logs), [logs[0].name.clone(), logs[5].name.clone()]);
        let s = k.engine.can_trim();
        let whole = [("bus_unknown", 1), ("no_sidecar", 1), ("not_verified", 1), ("not_worth", 1)];
        assert_eq!(s.whole, BTreeMap::from(whole.map(|(w, n)| (w.to_string(), n))), "{s:?}");
        assert_eq!(s.whole_logs, 4);
        for l in &logs[1..5] {
            assert_eq!(k.store.read_here(&l.name).unwrap().unwrap().as_slice(), l.xz.as_slice());
        }
        // the sidecar is back: that log may be trimmed now
        k.put(&logs[4].side_name(), &serde_json::to_vec(&logs[4].side).unwrap()).await;
        k.engine.idle().await;
        assert!(pass(&k.engine));
        assert_eq!(k.trimmed(&logs).len(), 3, "{:?}", k.engine.can_trim());
    });
}

/// A set chosen by hand that is not the one the car's VIN says, or a car no set is made for (a Cybertruck), also when
/// the set used for it was chosen by hand: which messages are known is not certain.
#[test]
fn a_car_whose_messages_are_not_certain_keeps_its_logs() {
    rt().block_on(async {
        let logs = same_day();
        let (k, car) = kit_with(&logs).await;
        let sure = k.db.car(car).unwrap().unwrap();
        let truck = model::VinInfo::from_vin("7G2CEHEE8PF000004", 0x405);
        assert_eq!(truck.as_ref().and_then(|v| v.model), Some('C'));
        for unsure in [
            model::Car { vin: truck.clone(), ..sure.clone() },
            model::Car { vin: truck, profile_setting: Some(CarProfile::Tesla3Y), ..sure.clone() },
            model::Car { profile_setting: Some(CarProfile::TeslaSxLegacy), ..sure.clone() },
            model::Car { vin: None, ..sure.clone() },
        ] {
            k.db.update_car(unsure).unwrap();
            k.on();
            assert!(pass(&k.engine));
            assert!(k.trimmed(&logs).is_empty());
            assert_eq!(k.engine.can_trim().whole.get("profile_unknown"), Some(&N));
        }
        k.db.update_car(sure).unwrap();
        assert!(pass(&k.engine));
        assert_eq!(k.trimmed(&logs).len() as u64, N);
        assert_eq!(k.engine.can_trim().whole_logs, 0);
    });
}

/// While the web side says something goes on, a pass waits, holding nothing; then it goes on by itself.
#[test]
fn a_pass_waits_while_anything_else_goes_on() {
    rt().block_on(async {
        let logs = same_day();
        let (k, _) = kit_with(&logs).await;
        k.engine.set_can_trim(true, MIN_DAYS);
        assert_eq!(k.engine.trim_blocked(), Some("starting"), "nobody said yet what else goes on");
        let busy = Arc::new(AtomicBool::new(true));
        let b = busy.clone();
        k.engine.set_trim_blocker(Arc::new(move || b.load(Ordering::SeqCst).then_some("import")));
        let e = k.engine.clone();
        let t = tokio::task::spawn_blocking(move || e.trim_now());
        for _ in 0..2000 {
            if k.engine.can_trim().why.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let s = k.engine.can_trim();
        assert_eq!((s.state, s.why), ("waiting", Some("import")));
        assert!(!pass(&k.engine), "one pass at a time");
        assert!(k.trimmed(&logs).is_empty());
        // (the write gate is free: an upload or a move is not held up)
        let gate = gate::Gate::open(&k.dir.path().join("data")).unwrap();
        assert!(gate.enter(Duration::from_secs(5)).is_ok());
        busy.store(false, Ordering::SeqCst);
        assert!(t.await.unwrap());
        assert_eq!(k.trimmed(&logs).len() as u64, N);
    });
}

/// Turned off in the middle it stops before the next log; a server started again carries on once it is on.
#[test]
fn turned_off_in_the_middle_it_stops_and_a_restart_carries_on() {
    rt().block_on(async {
        let logs = same_day();
        let (k, car) = kit_with(&logs).await;
        let before = k.history(car);
        // asked before each log and twice at its swap
        let (asked, e) = (Arc::new(AtomicU64::new(0)), k.engine.clone());
        k.engine.set_trim_blocker(Arc::new(move || {
            if asked.fetch_add(1, Ordering::SeqCst) == 9 {
                e.set_can_trim(false, MIN_DAYS);
            }
            None
        }));
        k.engine.set_can_trim(true, MIN_DAYS);
        assert!(!pass(&k.engine), "it did not get to its end");
        let some = k.trimmed(&logs).len() as u64;
        assert!((1..N).contains(&some), "{some}");
        assert_eq!(k.engine.can_trim().state, "off");
        assert!(!pass(&k.engine));
        assert_eq!(k.trimmed(&logs).len() as u64, some);

        let again = Engine::new(k.db.clone(), k.store.clone(), Options { workers: 2, ..Options::default() });
        again.start().unwrap();
        again.idle().await;
        assert_eq!(again.stats().logs_decoded, 0, "a trimmed log is not a changed one");
        assert_eq!(again.can_trim().trimmed_logs, some, "what was done is known after a restart");
        turn_on(&again);
        assert!(pass(&again));
        assert_eq!(k.trimmed(&logs).len() as u64, N);
        assert_eq!(again.can_trim().trimmed_logs, N);
        assert_eq!(k.history(car), before);
    });
}

/// The original of a trimmed log, in a CAN export someone imports, is here already.
#[test]
fn the_original_in_an_import_is_here_already() {
    rt().block_on(async {
        let logs = same_day();
        let (k, _) = kit_with(&logs).await;
        k.on();
        assert!(pass(&k.engine));
        let mut z = ManagerZip::new(Vec::new());
        for l in &logs {
            z.entry(&format!("{KEY}/{}", l.name), &l.xz).unwrap();
            z.entry(&format!("{KEY}/{}", l.side_name()), &serde_json::to_vec(&l.side).unwrap()).unwrap();
        }
        z.entry("manifest.json", json!({ "vehicleKey": KEY, "logs": [] }).to_string().as_bytes()).unwrap();
        let (zip, e, spool) = (z.finish().unwrap(), k.engine.clone(), k.dir.path().join("spool"));
        let r = tokio::task::spawn_blocking(move || {
            can_import::run(&e, std::io::Cursor::new(zip), &Pass { store: true, spool, ..Pass::default() })
        })
        .await
        .unwrap()
        .unwrap();
        k.engine.idle().await;
        assert_eq!((r["logs"]["already_here"].as_u64(), r["logs"]["imported"].as_u64()), (Some(N), Some(0)), "{r:#}");
        assert_eq!(k.trimmed(&logs).len() as u64, N);
    });
}

/// Whatever reads a log's frames is named here: a trimmed log only has the messages `timeline::identified` lists, so
/// code that reads others must add them there first. (That decoding goes by the list is `identified.rs`'s own test.)
#[test]
fn whatever_reads_frames_is_known() {
    const READERS: [&str; 9] = [
        // the Screenmate's own GPS frames (in the list as internal), and what decoding makes
        "engine/src/gps_fit.rs",
        "engine/src/pipeline.rs",
        // shown or handed out as they are
        "engine/src/query/decoding.rs",
        "sentry-mate/src/decode.rs",
        "sentry-mate/src/main.rs",
        "soak/src/feed.rs",
        "web/src/resources/logs.rs",
        // decoding, and the trimming itself
        "timeline/src/read.rs",
        "timeline/src/trim.rs",
    ];
    fn rust(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                rust(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for c in std::fs::read_dir(crates).unwrap().flatten() {
        // (the format's own crate, and the made-up cars')
        if c.path().join("src").is_dir() && c.file_name() != "logfmt" && c.file_name() != "synth" {
            rust(&c.path().join("src"), &mut files);
        }
    }
    let mut found = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        if text.contains("logfmt::read_") || text.contains("logfmt::to_candump") {
            found.push(f.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
    found.sort();
    let mut known = READERS.map(str::to_string);
    known.sort();
    assert_eq!(
        found, known,
        "another file reads CAN logs' frames: if it reads a message by its bytes, add it to RAW in \
         crates/timeline/src/identified.rs (old logs are trimmed to that list), then add the file here"
    );
}
