//! TeslaFi imports an older server read as UTC (a new car, or one with no zone of its own, on a server whose default
//! zone was still UTC), dated again where the car was by the server itself, once, with no one importing again: a
//! summer row 5 h on, a winter row 6 h on, each row of the day the clocks go back and of the day they go forward with
//! its own offset; the rows get the ids a run in the right zone gives them, the owner's purpose and typed cost go with
//! them (the cost into the month its charge now starts in), a made-up Supercharger invoice finds its charge, and the
//! same file imported again adds nothing (each file was started saying UTC, as the import page always sent the zone
//! its check read: no sign of a choice). Left alone: a car whose owner set UTC, a car at a made-up place in the sea
//! where no zone is known. A second pass changes nothing, and a failure at any write followed by another pass ends as
//! a pass that never failed. In a zone at UTC in winter and an hour on in summer (London), the winter stays, each
//! summer month moves back an hour, a month's first hour landing in the month before it, nothing lost or moved
//! twice. Made-up data only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use engine::import_rezone::UtcPass;
use engine::invoices::{Fee, Session};
use engine::query::imports::{Matches, TeslafiSettings, teslafi_run};
use engine::{Engine, Options, query};
use model::{CarId, Charge, Drive, Sample, Source};
use std::sync::Arc;

const VIN: &str = "5YJ3E1EA1PF000077";
const CHICAGO: (f64, f64) = (40.1, -89.2);

struct Kit {
    _dir: tempfile::TempDir,
    engine: Engine,
    db: db::Db,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    // the server's default zone left at UTC, as a server whose owner never set one
    let engine = Engine::new(db.clone(), store, Options { workers: 1, ..Options::default() });
    Kit { _dir: dir, engine, db }
}

fn as_utc(s: &str) -> u64 {
    let d = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
    u64::try_from(d.and_utc().timestamp_millis()).unwrap()
}

/// One poll: wall time (TeslaFi's, no zone), gear, charging state, charger kW, fast charger, battery %, odometer
/// (miles), speed (mph).
struct Poll<'a> {
    t: &'a str,
    gear: &'a str,
    charging: &'a str,
    kw: u32,
    fast: bool,
    soc: u32,
    odo: f64,
    speed: Option<u32>,
    at: (f64, f64),
}

fn parked(t: &str, soc: u32, at: (f64, f64)) -> Poll<'_> {
    Poll { t, gear: "P", charging: "Disconnected", kw: 0, fast: false, soc, odo: 20000.0, speed: None, at }
}

fn file(polls: &[Poll<'_>]) -> String {
    let mut s = String::from(
        "data_id,Date,state,shift_state,charging_state,latitude,longitude,speed,power,odometer,battery_level,\
         battery_range,charger_power,fast_charger_present,vin\n",
    );
    for (i, p) in polls.iter().enumerate() {
        let speed = p.speed.map_or("None".to_string(), |v| v.to_string());
        let power = if p.speed.is_some() { 15 } else { 0 };
        let fast = if p.fast { "True" } else { "False" };
        s.push_str(&format!(
            "{},{}:00,online,{},{},{:.6},{:.6},{speed},{power},{:.2},{},200.0,{},{fast},{VIN}\n",
            i + 1,
            p.t,
            p.gear,
            p.charging,
            p.at.0,
            p.at.1,
            p.odo,
            p.soc,
            p.kw
        ));
    }
    s
}

/// A poll of a charge: wall time, gear, charging state, charger kW, fast charger, battery %.
type ChargePoll = (String, &'static str, &'static str, u32, bool, u32);

/// A DC charge: parked, charging seven minutes from `hh:49`, done, parked (wall times of `day`, hour `h`).
fn charge_polls(day: &str, h: u32) -> Vec<ChargePoll> {
    let mut v = vec![(format!("{day} {h:02}:40"), "P", "Disconnected", 0, false, 40)];
    for (i, m) in (49..=55).enumerate() {
        v.push((format!("{day} {h:02}:{m}"), "P", "Charging", 60, true, 41 + i as u32));
    }
    v.push((format!("{day} {h:02}:56"), "P", "Complete", 0, false, 48));
    v.push((format!("{day} {:02}:10", h + 1), "P", "Disconnected", 0, false, 48));
    v
}

/// September: a drive 19:00-19:20 and a DC charge from 20:49 on the last day (Central daylight time: 00:00 and 01:49
/// UTC on October 1).
fn september(at: (f64, f64)) -> String {
    let mut times: Vec<String> = vec!["2025-09-30 18:50".into()];
    for m in (0..=20).step_by(2) {
        times.push(format!("2025-09-30 19:{m:02}"));
    }
    times.push("2025-09-30 19:22".into());
    let charge = charge_polls("2025-09-30", 20);
    let mut polls: Vec<Poll<'_>> = Vec::new();
    for (i, t) in times.iter().enumerate() {
        let driving = (1..=11).contains(&i);
        let k = i as f64;
        polls.push(Poll {
            t,
            gear: if driving { "D" } else { "P" },
            charging: "Disconnected",
            kw: 0,
            fast: false,
            soc: 60 - i as u32,
            odo: 20000.0 + k * 0.5,
            speed: driving.then_some(30),
            at: (at.0 + k * 0.004, at.1 + k * 0.004),
        });
    }
    for (t, gear, charging, kw, fast, soc) in &charge {
        polls.push(Poll {
            t,
            gear,
            charging,
            kw: *kw,
            fast: *fast,
            soc: *soc,
            odo: 20005.5,
            speed: None,
            at: (at.0 + 0.044, at.1 + 0.044),
        });
    }
    file(&polls)
}

/// The day the clocks go back (2025-11-02, 2 AM CDT is 1 AM CST): parked polls at 00:30, 01:10, 01:40 (the first
/// 1 o'clock hour, daylight time), 02:10 and 03:00 (standard time).
fn november(at: (f64, f64)) -> String {
    let t = ["2025-11-02 00:30", "2025-11-02 01:10", "2025-11-02 01:40", "2025-11-02 02:10", "2025-11-02 03:00"];
    file(&t.iter().map(|t| parked(t, 70, at)).collect::<Vec<_>>())
}

/// The day the clocks go forward (2025-03-09, 2 AM CST is 3 AM CDT): parked polls at 01:30 and 03:10.
fn march(at: (f64, f64)) -> String {
    let t = ["2025-03-09 01:30", "2025-03-09 03:10"];
    file(&t.iter().map(|t| parked(t, 75, at)).collect::<Vec<_>>())
}

/// December: a DC charge from 10:49 (Central standard time: 16:49 UTC).
fn december(at: (f64, f64)) -> String {
    let charge = charge_polls("2025-12-12", 10);
    let polls: Vec<Poll<'_>> = charge
        .iter()
        .map(|(t, gear, charging, kw, fast, soc)| Poll {
            t,
            gear,
            charging,
            kw: *kw,
            fast: *fast,
            soc: *soc,
            odo: 20100.0,
            speed: None,
            at,
        })
        .collect();
    file(&polls)
}

fn utc() -> TeslafiSettings {
    TeslafiSettings { time_zone: Some("UTC".into()), ..Default::default() }
}

/// The car an older server made for a TeslaFi file and filled from four of them, each read as UTC, its stretches
/// kept as that server kept them.
fn older_server(k: &Kit, at: (f64, f64)) -> CarId {
    let mut m = Matches::default();
    m.to.insert(1, None);
    let first = teslafi_run(&k.engine, march(at).as_bytes(), &m, &utc()).unwrap();
    let car = first.made[0];
    for f in [september(at), november(at), december(at)] {
        let mut m = Matches::default();
        m.to.insert(1, Some(car));
        let done = teslafi_run(&k.engine, f.as_bytes(), &m, &utc()).unwrap();
        assert_eq!(done.report.time_zone.as_deref(), Some("UTC"));
    }
    k.engine.teslafi_as_older_server_for_tests(car).unwrap();
    car
}

fn rows<T: db::Item>(k: &Kit, car: CarId) -> Vec<T> {
    let mut q = db::Query::between(0, u64::MAX).oldest_first().limit(db::MAX_PAGE);
    q.source = Some(Source::Teslafi);
    k.db.list::<T>(car, &q).unwrap().items
}

fn charges(k: &Kit, car: CarId) -> Vec<(u64, u64, u64)> {
    rows::<Charge>(k, car).iter().map(|c| (c.id, c.start_ms, c.end_ms)).collect()
}

fn drives(k: &Kit, car: CarId) -> Vec<(u64, u64, u64)> {
    rows::<Drive>(k, car).iter().map(|d| (d.id, d.start_ms, d.end_ms)).collect()
}

fn states(k: &Kit, car: CarId) -> Vec<(u64, u64, u64)> {
    rows::<db::StateRow>(k, car).iter().map(|s| (s.id, s.span.start_ms, s.span.end_ms)).collect()
}

fn samples(k: &Kit, car: CarId) -> Vec<u64> {
    k.db.read_points::<Sample>(car, Source::Teslafi, 0, u64::MAX / 2).unwrap().iter().map(|p| p.t_ms).collect()
}

/// A stretch: first and last poll, zone, where the zone came from.
type Stretch = (u64, u64, Option<String>, Option<String>);

fn pieces(k: &Kit, car: CarId) -> Vec<Stretch> {
    let s = engine::importer::import_state(&k.db, car).unwrap().unwrap();
    s.teslafi.unwrap().pieces.into_iter().map(|p| (p.first_ms, p.last_ms, p.zone, p.zone_from)).collect()
}

type Snapshot = (Vec<(u64, u64, u64)>, Vec<(u64, u64, u64)>, Vec<(u64, u64, u64)>, Vec<u64>, Vec<Stretch>);

fn snapshot(k: &Kit, car: CarId) -> Snapshot {
    (charges(k, car), drives(k, car), states(k, car), samples(k, car), pieces(k, car))
}

fn repair(k: &Kit) -> UtcPass {
    k.engine.teslafi_utc_repair().unwrap()
}

fn session(car: CarId, start: u64, end: u64) -> Session {
    Session {
        key: "tesla-77".into(),
        source: "tesla".into(),
        account: "ta1".into(),
        vehicle: Some("tv1".into()),
        car: Some(car),
        invoice_id: Some("made-up-77".into()),
        invoice_name: Some("MADE-UP.pdf".into()),
        site: Some("Made-up Supercharger".into()),
        lat: None,
        lon: None,
        country_code: Some("US".into()),
        start_ms: start,
        end_ms: end,
        total: Some(4.2),
        currency: Some("USD".into()),
        kwh_billed: Some(7.0),
        minutes_billed: None,
        fees: vec![Fee {
            kind: "charging".into(),
            amount: 4.2,
            rate: Some(0.6),
            usage: Some(7.0),
            unit: Some("kwh".into()),
        }],
        first_seen_ms: 1,
        updated_ms: 1,
        pdf: false,
        pdf_bytes: 0,
        pdf_read: 0,
        taxed: None,
    }
}

fn matched(k: &Kit) -> Option<u64> {
    let listed = k.engine.invoices(None, 0, u64::MAX).unwrap();
    listed.iter().find(|l| l.session.key == "tesla-77").and_then(|l| l.charge)
}

#[test]
fn an_import_read_as_utc_is_dated_again_where_the_car_was_once_by_itself() {
    let k = kit();
    let car = older_server(&k, CHICAGO);
    // as the older server stored it: wall times as UTC
    let before = snapshot(&k, car);
    let sep = before.0.iter().find(|c| c.1 == as_utc("2025-09-30 20:49")).copied().expect("the September charge");
    assert!(before.0.iter().any(|c| c.1 == as_utc("2025-12-12 10:49")));
    let drive = before.1.iter().find(|d| d.1 == as_utc("2025-09-30 19:00")).copied().expect("the September drive");
    assert!(before.4.iter().all(|p| p.2.as_deref() == Some("UTC") && p.3.is_none()), "{:?}", before.4);
    // what the owner entered on them, and the invoice of the charge (right times) that finds nothing yet
    query::logbook::set_purpose(&k.engine, car, drive.0, "business", Some("Made-up Client"), Some("made-up note"), 1)
        .unwrap();
    engine::costs::set_manual(&k.engine, car, sep.0, engine::costs::Mode::Total, 9.99, "USD", false).unwrap();
    k.engine.invoice_upsert(&[session(car, as_utc("2025-10-01 01:50"), as_utc("2025-10-01 01:58"))]).unwrap();
    assert_eq!(matched(&k), None, "a charge stored 5 h early is no invoice's");

    let pass = repair(&k);
    assert_eq!(pass.repaired.len(), 1, "{pass:?}");
    let done = &pass.repaired[0];
    assert_eq!(
        (done.to.as_str(), done.zone_from.as_str(), done.how.as_str()),
        ("America/Chicago", "position", "shifted")
    );
    assert_eq!((done.pieces, done.charges, done.drives), (4, 2, 1), "{done:?}");
    assert!(!done.followed_up);

    let after = snapshot(&k, car);
    // summer +5 h, winter +6 h; ids are the new starts (as a run in Chicago gives them)
    let sep2 =
        after.0.iter().find(|c| c.1 == as_utc("2025-10-01 01:49")).copied().expect("the September charge, moved");
    assert!(after.0.iter().any(|c| c.1 == as_utc("2025-12-12 16:49")), "{:?}", after.0);
    assert_eq!(after.0.len(), before.0.len());
    assert_eq!(sep2.0 & 0xFF_FFFF_FFFF, as_utc("2025-10-01 01:49") / 1000);
    let drive2 = after.1.iter().find(|d| d.1 == as_utc("2025-10-01 00:00")).copied().expect("the drive, moved");
    assert_eq!(drive2.2, as_utc("2025-10-01 00:20"));
    // the day the clocks go back and the day they go forward: each poll with its own offset
    let day = |a: &str, b: &str| -> Vec<u64> {
        after.3.iter().copied().filter(|t| (as_utc(a)..as_utc(b)).contains(t)).collect()
    };
    assert_eq!(
        day("2025-11-02 00:00", "2025-11-03 00:00"),
        ["05:30", "06:10", "06:40", "08:10", "09:00"].map(|t| as_utc(&format!("2025-11-02 {t}"))).to_vec()
    );
    assert_eq!(
        day("2025-03-09 00:00", "2025-03-10 00:00"),
        ["07:30", "08:10"].map(|t| as_utc(&format!("2025-03-09 {t}"))).to_vec()
    );
    assert_eq!(after.3.len(), before.3.len(), "every position kept");
    assert!(
        after.4.iter().all(|p| p.2.as_deref() == Some("America/Chicago") && p.3.as_deref() == Some("repair")),
        "{:?}",
        after.4
    );
    // the owner's entries went with the rows (the cost now in October's record: the charge starts on October 1)
    let d = query::drives::drive(&k.engine, car, drive2.0, None).unwrap();
    let purpose = serde_json::to_string(&d.drive.purpose).unwrap();
    assert!(purpose.contains("business") && purpose.contains("made-up note"), "{purpose}");
    let c = query::charges::charge(&k.engine, car, sep2.0).unwrap();
    let cost = c.charge.cost.clone().unwrap();
    assert_eq!((cost.amount, cost.source.as_str()), (9.99, "manual"));
    // the invoice finds its charge now
    assert_eq!(matched(&k), Some(sep2.0));

    // a second pass changes nothing
    let again = repair(&k);
    assert!(again.repaired.is_empty() && again.left.is_empty() && again.failed.is_empty(), "{again:?}");
    assert_eq!(snapshot(&k, car), after);
    assert_eq!(k.engine.teslafi_utc_repaired().unwrap().len(), 1);
    k.engine.teslafi_utc_followed_up(car).unwrap();
    assert!(k.engine.teslafi_utc_repaired().unwrap()[0].followed_up);

    // the same file imported again (in Chicago now: the car's position) adds nothing, its stretch known
    let mut m = Matches::default();
    m.to.insert(1, Some(car));
    let again = teslafi_run(&k.engine, december(CHICAGO).as_bytes(), &m, &TeslafiSettings::default()).unwrap();
    assert_eq!(again.report.time_zone.as_deref(), Some("America/Chicago"));
    assert_eq!((again.report.charges, again.report.read_again), (0, 0), "{:?}", again.report);
    assert_eq!(snapshot(&k, car).0, after.0);
}

#[test]
fn a_utc_the_owner_chose_and_a_car_with_no_zone_known_are_left_alone() {
    // a car whose owner set its zone to UTC
    let k = kit();
    let car = older_server(&k, CHICAGO);
    let mut c = k.db.car(car).unwrap().unwrap();
    c.time_zone = "Etc/UTC".into();
    c.time_zone_typed = Some(true);
    k.db.update_car(c).unwrap();
    let before = snapshot(&k, car);
    let pass = repair(&k);
    assert!(pass.repaired.is_empty() && pass.left.len() == 1, "{pass:?}");
    assert_eq!(snapshot(&k, car), before);

    // rows at a made-up place in the open sea: no zone known but UTC's
    let k = kit();
    let car = older_server(&k, (0.5, 0.5));
    let before = snapshot(&k, car);
    let pass = repair(&k);
    assert!(pass.repaired.is_empty() && pass.left.len() == 1, "{pass:?}");
    assert_eq!(snapshot(&k, car), before);
}

#[test]
fn a_failure_at_any_write_then_another_pass_ends_as_a_clean_pass() {
    let clean = {
        let k = kit();
        let car = older_server(&k, CHICAGO);
        assert_eq!(repair(&k).repaired.len(), 1);
        snapshot(&k, car)
    };
    let mut failed_at = 0;
    for n in 0..40 {
        let k = kit();
        let car = older_server(&k, CHICAGO);
        k.engine.teslafi_utc_fail_after(Some(n));
        let first = repair(&k);
        k.engine.teslafi_utc_fail_after(None);
        if first.failed.is_empty() {
            // past its last write: done in one pass
            assert_eq!(first.repaired.len(), 1);
            assert_eq!(snapshot(&k, car), clean, "no failure at write {n}");
            break;
        }
        failed_at += 1;
        assert!(k.engine.teslafi_utc_pending(car), "the job stays stored after a failure at write {n}");
        let second = repair(&k);
        assert_eq!(second.repaired.len(), 1, "carried on after a failure at write {n}: {second:?}");
        assert_eq!(snapshot(&k, car), clean, "a failure at write {n}, then another pass");
        assert!(!k.engine.teslafi_utc_pending(car));
        assert!(repair(&k).repaired.is_empty());
    }
    assert!(failed_at >= 8, "a failure was tried at each write ({failed_at})");
}

#[test]
fn only_the_stretches_read_as_utc_move_beside_one_read_where_the_car_was() {
    let k = kit();
    // September read as UTC by the older server; December read in Chicago (the car had a position by then)
    let mut m = Matches::default();
    m.to.insert(1, None);
    let car = teslafi_run(&k.engine, september(CHICAGO).as_bytes(), &m, &utc()).unwrap().made[0];
    let mut m = Matches::default();
    m.to.insert(1, Some(car));
    let chicago = TeslafiSettings { time_zone: Some("America/Chicago".into()), ..Default::default() };
    teslafi_run(&k.engine, december(CHICAGO).as_bytes(), &m, &chicago).unwrap();
    k.engine.teslafi_as_older_server_for_tests(car).unwrap();
    let before = snapshot(&k, car);
    assert!(before.0.iter().any(|c| c.1 == as_utc("2025-12-12 16:49")), "December read right already");

    let pass = repair(&k);
    assert_eq!(pass.repaired.len(), 1, "{pass:?}");
    assert_eq!(pass.repaired[0].pieces, 1);
    assert!(pass.repaired[0].gaps.is_empty(), "December comes after: nothing of it was cut off");
    let after = snapshot(&k, car);
    let starts: Vec<u64> = after.0.iter().map(|c| c.1).collect();
    assert_eq!(starts, vec![as_utc("2025-10-01 01:49"), as_utc("2025-12-12 16:49")], "December kept where it was");
    assert_eq!(after.4.len(), 2);
    assert_eq!((after.4[0].2.as_deref(), after.4[0].3.as_deref()), (Some("America/Chicago"), Some("repair")));
    assert_eq!(after.4[1], before.4[1], "the stretch read right is left as it was");
}

#[test]
fn a_zone_at_utc_in_winter_moves_each_summer_month_back_nothing_twice() {
    // a made-up place in southern England: UTC in winter, an hour on in summer
    const ENGLAND: (f64, f64) = (51.6, -1.2);
    let k = kit();
    let polls = |t: &[&'static str]| file(&t.iter().map(|t| parked(t, 70, ENGLAND)).collect::<Vec<_>>());
    let mut m = Matches::default();
    m.to.insert(1, None);
    // January first: the first stretch does not move at all
    let car = teslafi_run(&k.engine, polls(&["2025-01-15 10:00", "2025-01-15 10:30"]).as_bytes(), &m, &utc())
        .unwrap()
        .made[0];
    for t in [["2025-06-30 23:10", "2025-06-30 23:40"], ["2025-07-01 00:10", "2025-07-01 00:40"]] {
        let mut m = Matches::default();
        m.to.insert(1, Some(car));
        teslafi_run(&k.engine, polls(&t).as_bytes(), &m, &utc()).unwrap();
    }
    k.engine.teslafi_as_older_server_for_tests(car).unwrap();
    let before = snapshot(&k, car);
    assert_eq!(before.4.len(), 3, "{:?}", before.4);

    let pass = repair(&k);
    assert_eq!(pass.repaired.len(), 1, "{pass:?}");
    assert_eq!(pass.repaired[0].to, "Europe/London");
    let after = snapshot(&k, car);
    // January kept; June 30 and July 1 an hour back each, July's first hour now on June 30, nothing lost
    assert_eq!(
        after.3,
        [
            "2025-01-15 10:00",
            "2025-01-15 10:30",
            "2025-06-30 22:10",
            "2025-06-30 22:40",
            "2025-06-30 23:10",
            "2025-06-30 23:40"
        ]
        .map(as_utc)
        .to_vec()
    );
    assert_eq!(after.2.len(), before.2.len(), "every state kept: {:?}", after.2);
    assert!(after.4.iter().all(|p| p.2.as_deref() == Some("Europe/London") && p.3.as_deref() == Some("repair")));
    assert!(repair(&k).repaired.is_empty());
    assert_eq!(snapshot(&k, car), after);
}

#[test]
fn what_the_owner_enters_while_the_repair_runs_goes_with_its_row_and_nothing_writes_beside_it() {
    let k = kit();
    let car = older_server(&k, CHICAGO);
    let before = snapshot(&k, car);
    let drive = before.1.iter().find(|d| d.1 == as_utc("2025-09-30 19:00")).copied().expect("the September drive");
    let dec = before.0.iter().find(|c| c.1 == as_utc("2025-12-12 10:49")).copied().expect("the December charge");
    // every stretch kept, nothing taken off yet: the pass cut off there (a restart, an error)
    k.engine.teslafi_utc_fail_after(Some(3));
    assert_eq!(repair(&k).failed.len(), 1);
    k.engine.teslafi_utc_fail_after(None);
    assert!(k.engine.teslafi_utc_pending(car));
    assert_eq!(snapshot(&k, car), before, "nothing moved yet");
    // entered meanwhile (the web refuses it; written here as a write that came just before its refusal would be)
    query::logbook::set_purpose(&k.engine, car, drive.0, "commute", None, Some("made-up late note"), 2).unwrap();
    engine::costs::set_manual(&k.engine, car, dec.0, engine::costs::Mode::Total, 7.5, "USD", false).unwrap();
    // nothing else writes the car's TeslaFi rows or its import state while its repair is stored
    let busy = engine::import_rezone::TESLAFI_UTC_BUSY;
    assert!(k.engine.teslafi_utc_busy(car));
    assert_eq!(engine::rehome::assign(&k.engine, "h1", car).unwrap_err().to_string(), busy, "a held lot");
    assert_eq!(k.engine.repair_drives_table(car).unwrap_err().to_string(), busy, "a repair of its drives table");
    assert!(k.engine.rezone_pending(car), "a full rebuild waits for it");
    let dump = k._dir.path().join("made-up-catch-up.sql");
    assert_eq!(
        k.engine.teslamate_local_catch_up(&dump, &[(1, car)]).unwrap_err().to_string(),
        busy,
        "a local TeslaMate catch-up (its cursor kept: the next takes the same rows)"
    );

    let pass = repair(&k);
    assert_eq!(pass.repaired.len(), 1, "{pass:?}");
    assert!(!k.engine.teslafi_utc_busy(car));
    let after = snapshot(&k, car);
    let drive2 = after.1.iter().find(|d| d.1 == as_utc("2025-10-01 00:00")).copied().expect("the drive, moved");
    let d = query::drives::drive(&k.engine, car, drive2.0, None).unwrap();
    let purpose = serde_json::to_string(&d.drive.purpose).unwrap();
    assert!(purpose.contains("commute") && purpose.contains("made-up late note"), "{purpose}");
    let dec2 = after.0.iter().find(|c| c.1 == as_utc("2025-12-12 16:49")).copied().expect("the charge, moved");
    let cost = query::charges::charge(&k.engine, car, dec2.0).unwrap().charge.cost.unwrap();
    assert_eq!((cost.amount, cost.source.as_str()), (7.5, "manual"));
    assert!(query::drives::drive(&k.engine, car, drive.0, None).is_err(), "no drive keeps the old id");
}

#[test]
fn a_trip_away_at_the_start_of_a_month_never_decides_its_zone() {
    const DENVER: (f64, f64) = (39.74, -104.99);
    let k = kit();
    // June 1 parked in Denver (a made-up trip), June 2 to 5 home in Chicago
    let t = ["2025-06-01 00:10", "2025-06-01 09:00", "2025-06-02 09:00", "2025-06-03 09:00", "2025-06-04 09:00"];
    let polls: Vec<Poll<'_>> =
        t.iter().enumerate().map(|(i, t)| parked(t, 70, if i < 2 { DENVER } else { CHICAGO })).collect();
    let mut m = Matches::default();
    m.to.insert(1, None);
    let car = teslafi_run(&k.engine, file(&polls).as_bytes(), &m, &utc()).unwrap().made[0];
    k.engine.teslafi_as_older_server_for_tests(car).unwrap();
    let pass = repair(&k);
    assert_eq!(pass.repaired.len(), 1, "{pass:?}");
    assert_eq!(pass.repaired[0].to, "America/Chicago", "the zone most of its days were in");
    assert_eq!(samples(&k, car)[0], as_utc("2025-06-01 05:10"));
}

#[test]
fn a_month_cut_off_where_a_stretch_read_as_utc_began_is_said() {
    let k = kit();
    // October read as UTC first (stored from 00:04 UTC, really 05:04), then September read right in Chicago: the
    // older server cut September off at October's start as it was stored
    let mut m = Matches::default();
    m.to.insert(1, None);
    let october = file(&[parked("2025-10-01 00:04", 50, CHICAGO), parked("2025-10-01 06:00", 50, CHICAGO)]);
    let car = teslafi_run(&k.engine, october.as_bytes(), &m, &utc()).unwrap().made[0];
    let mut m = Matches::default();
    m.to.insert(1, Some(car));
    let chicago = TeslafiSettings { time_zone: Some("America/Chicago".into()), ..Default::default() };
    teslafi_run(&k.engine, september(CHICAGO).as_bytes(), &m, &chicago).unwrap();
    k.engine.teslafi_as_older_server_for_tests(car).unwrap();
    let pass = repair(&k);
    assert_eq!(pass.repaired.len(), 1, "{pass:?}");
    let gaps = &pass.repaired[0].gaps;
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert!(gaps[0].0 <= as_utc("2025-10-01 00:04") && gaps[0].1 == as_utc("2025-10-01 05:04"), "{gaps:?}");
    assert_eq!(k.engine.teslafi_utc_repaired().unwrap()[0].gaps, *gaps, "kept with what the repair did");
}

#[test]
fn a_drive_read_again_from_its_kept_file_as_it_was_started_gets_the_id_it_has_now() {
    let k = kit();
    let car = older_server(&k, CHICAGO);
    assert_eq!(repair(&k).repaired.len(), 1);
    let stored = drives(&k, car);
    let plan = engine::importer::ReplayPlan { car, mine: vec![1], joins: Default::default() };
    let files = query::imports::TeslafiFiles::<&[u8], Vec<std::io::Result<(String, &[u8])>>>::One(
        september(CHICAGO).leak().as_bytes(),
    );
    let replayed = query::imports::replay_teslafi_drives(&k.engine, files, &utc(), plan).unwrap();
    assert_eq!(replayed.len(), 1);
    let d = &replayed[0];
    assert!(stored.contains(&(d.id, d.start_ms, d.end_ms)), "{d:?} in {stored:?}");
    assert_eq!(d.start_ms, as_utc("2025-10-01 00:00"));
}
