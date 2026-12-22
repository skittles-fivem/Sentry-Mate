#![allow(clippy::unwrap_used)]

use super::*;
use crate::repair::{ImportReplay, Replayed, Unavailable};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

const T: u64 = 1_800_000_000_000;
const OLD: &str = "2026.38.4";
const NEW: &str = "2026.44.5";
const API: Input = Input::TeslaApi;
const MATE: Input = Input::TeslamateLocal;
const FI: Input = Input::TeslafiApi;

fn at(min: u64) -> u64 {
    T + min * MINUTE_MS
}

/// A reading: the car runs `runs`, and the status, version and % of the update.
fn said(runs: &str, status: Option<&str>, version: &str, pct: Option<f64>) -> OffCan {
    OffCan {
        version: Some(runs.into()),
        update_status: status.map(str::to_string),
        update_version: Some(version.into()).filter(|v: &String| !v.is_empty()),
        update_download_pct: pct,
        ..OffCan::default()
    }
}

/// The inputs' readings one after the other, each input's newest kept as the server does.
#[derive(Default)]
struct Car {
    rec: Rec,
    last: std::collections::BTreeMap<Input, Heard>,
    service_ms: Option<u64>,
}

struct Beside {
    newest: Vec<Heard>,
    service_ms: Option<u64>,
}

impl Around for Beside {
    fn newest(&self) -> Vec<Heard> {
        self.newest.clone()
    }

    fn service_since(&self, from_ms: u64) -> bool {
        self.service_ms.is_some_and(|t| t >= from_ms)
    }
}

impl Car {
    /// Whether the reading changed the record (was written).
    fn hear(&mut self, input: Input, min: u64, v: &OffCan) -> bool {
        let now = Heard::of(input, at(min), v);
        let around = Beside { newest: self.last.values().cloned().collect(), service_ms: self.service_ms };
        // (as a restart between two readings: only what is stored goes on)
        self.rec = serde_json::from_slice(&serde_json::to_vec(&self.rec).unwrap()).unwrap();
        let changed = hear(&mut self.rec, self.last.get(&input), &now, &around);
        self.last.insert(input, now);
        changed
    }

    fn waits(&mut self, input: Input, min: u64, status: &str, pct: f64) -> bool {
        self.hear(input, min, &said(OLD, Some(status), NEW, Some(pct)))
    }

    fn none(&mut self, input: Input, min: u64) -> bool {
        self.hear(input, min, &said(OLD, Some(""), "", None))
    }

    fn one(&self) -> &Offer {
        assert_eq!(self.rec.offers.len(), 1, "{:?}", self.rec);
        &self.rec.offers[0]
    }

    fn outcome(&self) -> Option<Outcome> {
        self.one().end.as_ref().map(|e| e.outcome)
    }
}

/// Offered at 0, downloading from 10, downloaded at 30.
fn downloaded(input: Input) -> Car {
    let mut c = Car::default();
    c.none(input, 0);
    c.waits(input, 1, "available", 0.0);
    c.waits(input, 2, "available", 0.0);
    c.waits(input, 10, "downloading", 5.0);
    c.waits(input, 20, "downloading", 60.0);
    c.waits(input, 30, "available", 100.0);
    c
}

#[test]
fn each_step_is_kept_with_its_times_and_the_highest_percent() {
    let mut c = downloaded(API);
    c.waits(API, 40, "scheduled", 100.0);
    c.waits(API, 50, "installing", 1.0);
    let o = c.one();
    assert!(o.sure && !o.from_start);
    assert_eq!((o.version.as_deref(), o.installed.as_deref(), o.first_ms), (Some(NEW), Some(OLD), at(1)));
    let steps: Vec<(Kind, u64, u64)> = o.steps.iter().map(|s| (s.kind, s.first_ms, s.last_ms)).collect();
    assert_eq!(
        steps,
        [
            (Kind::Offered, at(1), at(2)),
            (Kind::Downloading, at(10), at(20)),
            (Kind::Downloaded, at(30), at(30)),
            (Kind::Scheduled, at(40), at(40)),
            (Kind::Installing, at(50), at(50)),
        ]
    );
    assert_eq!(o.step(Kind::Downloading).unwrap().pct, Some(60.0));
    assert_eq!((o.pct(), o.now), (Some(100.0), Kind::Installing));
}

#[test]
fn readings_that_say_the_same_write_nothing() {
    let mut c = downloaded(API);
    for min in 31..600 {
        assert!(!c.waits(API, min, "available", 100.0), "{min}");
    }
    // a % that creeps is written every 10 only
    let mut c = Car::default();
    c.waits(API, 1, "downloading", 1.0);
    c.waits(API, 2, "downloading", 1.0);
    let written = (0..100u64).filter(|p| c.waits(API, 3 + *p, "downloading", *p as f64)).count();
    assert!(written <= 10, "{written}");
    // nothing offered: nothing written
    let mut c = Car::default();
    assert!((0..50).all(|min| !c.none(API, min)));
}

#[test]
fn one_that_waited_is_gone_after_two_readings_and_when_is_a_window() {
    let mut c = downloaded(API);
    for min in 31..=100 {
        c.waits(API, min, "available", 100.0);
    }
    assert!(c.none(API, 125));
    assert_eq!(c.outcome(), None, "one reading is not enough");
    assert!(!c.none(API, 127), "too soon after it");
    assert!(c.none(API, 131));
    let end = c.one().end.clone().unwrap();
    assert_eq!((end.outcome, end.from_ms, end.to_ms), (Outcome::Gone, at(100), at(125)));
    assert_eq!((end.known_ms, end.inputs, end.service), (at(131), Inputs::from(API), false));
    // and no more is written
    assert!((132..200).all(|min| !c.none(API, min)));
}

#[test]
fn a_single_odd_answer_and_a_flicker_end_nothing() {
    let mut c = downloaded(API);
    c.none(API, 35);
    c.waits(API, 36, "available", 100.0);
    c.none(API, 45);
    c.none(API, 48);
    c.waits(API, 49, "available", 100.0);
    c.none(API, 60);
    assert_eq!(c.outcome(), None);
    // an offer only one reading told of is dropped when the next says none waits
    let mut c = Car::default();
    c.none(API, 0);
    c.waits(API, 1, "available", 0.0);
    assert!(!c.one().sure);
    c.none(API, 2);
    assert!(c.rec.offers.is_empty());
}

#[test]
fn an_input_that_says_nothing_or_is_older_ends_nothing() {
    let mut c = downloaded(FI);
    // TeslaFi's empty status: no word
    for min in 31..2000 {
        c.hear(FI, min, &said(OLD, None, "", None));
    }
    assert_eq!(c.outcome(), None);
    // an input that never told of it says none waits all along
    for min in 2000..2100 {
        assert!(!c.none(MATE, min));
    }
    assert_eq!(c.outcome(), None);
}

#[test]
fn an_input_that_still_says_it_waits_holds_it_and_a_second_that_says_none_ends_it_at_once() {
    let mut c = downloaded(API);
    c.waits(MATE, 31, "available", 100.0);
    c.waits(MATE, 61, "available", 100.0);
    c.none(API, 40);
    c.none(API, 60);
    assert_eq!(c.outcome(), None, "the other still says it waits");
    c.waits(MATE, 70, "available", 100.0);
    assert!(c.none(MATE, 72));
    let end = c.one().end.clone().unwrap();
    assert_eq!((end.outcome, end.from_ms, end.to_ms), (Outcome::Gone, at(70), at(72)));
    assert!(end.inputs.contains(API) && end.inputs.contains(MATE));
}

#[test]
fn installed_when_the_car_runs_the_version_that_waited() {
    let mut c = downloaded(API);
    c.waits(API, 40, "installing", 10.0);
    c.hear(API, 80, &said(NEW, Some(""), "", None));
    let end = c.one().end.clone().unwrap();
    assert_eq!((end.outcome, end.from_ms, end.to_ms), (Outcome::Installed, at(40), at(80)));
    // another input that lags opens nothing new
    c.waits(MATE, 81, "available", 100.0);
    c.waits(MATE, 95, "available", 100.0);
    assert_eq!(c.outcome(), Some(Outcome::Installed));
    // none waiting first and the new version a little later: installed all the same
    let mut c = downloaded(API);
    c.none(API, 40);
    c.none(API, 50);
    assert_eq!(c.outcome(), Some(Outcome::Gone));
    c.hear(API, 70, &said(NEW, Some(""), "", None));
    assert_eq!(c.outcome(), Some(Outcome::Installed));
    // much later: it had gone, and was installed later
    let mut c = downloaded(API);
    c.none(API, 40);
    c.none(API, 50);
    c.hear(API, 5000, &said(NEW, Some(""), "", None));
    assert_eq!((c.outcome(), c.one().ran_ms), (Some(Outcome::Gone), Some(at(5000))));
}

#[test]
fn another_version_takes_its_place_once_it_is_sure() {
    let mut c = downloaded(API);
    let next = said(OLD, Some("available"), "2026.44.6", Some(0.0));
    c.hear(API, 40, &next);
    assert_eq!(c.rec.offers.len(), 1);
    c.hear(API, 50, &next);
    assert_eq!(c.rec.offers.len(), 2);
    let end = c.rec.offers[0].end.clone().unwrap();
    assert_eq!((end.outcome, end.by.as_deref()), (Outcome::Replaced, Some("2026.44.6")));
    assert_eq!((end.from_ms, end.to_ms), (at(30), at(40)));
    let o = &c.rec.offers[1];
    assert!(o.sure && o.end.is_none());
    assert_eq!((o.version.as_deref(), o.first_ms), (Some("2026.44.6"), at(40)));
}

#[test]
fn offered_again_after_it_went_is_a_new_offer() {
    let mut c = downloaded(API);
    c.none(API, 40);
    c.none(API, 50);
    c.waits(API, 400, "available", 0.0);
    c.waits(API, 401, "available", 0.0);
    assert_eq!(c.rec.offers.len(), 2);
    assert!(c.rec.offers[1].sure && c.rec.offers[1].end.is_none());
}

/// Waiting in the morning at 100 %, the car out of reach for hours, then none waiting on the same version.
#[test]
fn a_day_out_of_reach_is_one_window() {
    let mut c = downloaded(API);
    c.waits(API, 100, "available", 100.0);
    assert!(c.none(API, 700));
    assert_eq!(c.outcome(), None);
    assert!(c.none(API, 712));
    let o = c.one();
    let end = o.end.clone().unwrap();
    assert_eq!((end.outcome, end.from_ms, end.to_ms), (Outcome::Gone, at(100), at(700)));
    assert_eq!((o.pct(), o.installed.as_deref()), (Some(100.0), Some(OLD)));
}

#[test]
fn teslamates_none_available_while_it_names_a_newer_version_ends_nothing() {
    let mut c = Car::default();
    c.none(MATE, 0);
    c.waits(MATE, 1, "available", 0.0);
    c.waits(MATE, 2, "available", 0.0);
    // it downloads: none is `available`
    for min in (10..90).step_by(5) {
        c.hear(MATE, min, &said(OLD, Some(""), NEW, None));
    }
    assert_eq!(c.outcome(), None);
    c.waits(MATE, 95, "available", 100.0);
    assert_eq!(c.outcome(), None);
    c.none(MATE, 100);
    c.none(MATE, 110);
    assert_eq!(c.outcome(), Some(Outcome::Gone));
}

#[test]
fn an_input_that_lags_does_not_offer_it_again() {
    let mut c = downloaded(API);
    c.waits(FI, 31, "available", 100.0);
    c.waits(FI, 33, "available", 100.0);
    c.none(API, 40);
    c.none(API, 45);
    assert_eq!(c.outcome(), Some(Outcome::Gone));
    c.hear(FI, 50, &said(OLD, None, "", None));
    c.waits(FI, 60, "available", 100.0);
    c.waits(FI, 70, "available", 100.0);
    assert_eq!(c.outcome(), Some(Outcome::Gone));
    // the input that said it went says it waits again: offered again
    c.waits(API, 80, "available", 100.0);
    c.waits(API, 85, "available", 100.0);
    assert_eq!(c.rec.offers.len(), 2);
}

#[test]
fn one_odd_word_of_an_update_the_car_then_passes_is_no_offer() {
    let mut c = Car::default();
    c.none(API, 0);
    c.hear(API, 1, &said(OLD, Some("available"), "2026.50.1", None));
    c.hear(API, 2, &said(NEW, None, "", None));
    assert!(c.rec.offers.is_empty());
    // nor does a record begin with one the car is long past
    let fi = Heard::of(FI, at(0), &said("2026.14.1", Some("available"), "2026.20.1", None));
    let api = Heard::of(API, at(9), &said(OLD, Some(""), "", None));
    assert!(begun(vec![fi, api]).offers.is_empty());
}

#[test]
fn service_mode_in_the_window_is_a_fact_beside_it() {
    let mut c = downloaded(API);
    c.service_ms = Some(at(20));
    c.none(API, 40);
    c.none(API, 50);
    assert!(!c.one().end.clone().unwrap().service, "before the window");
    let mut c = downloaded(API);
    c.service_ms = Some(at(35));
    c.none(API, 40);
    c.none(API, 50);
    assert!(c.one().end.clone().unwrap().service);
}

#[test]
fn a_record_begins_with_what_the_newest_readings_still_say() {
    let fi = Heard::of(FI, at(0), &said(OLD, Some("downloaded"), NEW, Some(100.0)));
    let api = Heard::of(API, at(5), &said(OLD, Some(""), "", None));
    let rec = begun(vec![api, fi]);
    assert_eq!(rec.offers.len(), 1);
    assert!(rec.offers[0].sure && rec.offers[0].from_start && rec.offers[0].end.is_none());
}

#[test]
fn imported_offers_join_month_by_month_and_move_as_they_are() {
    let row = |first: u64, last: u64, status: &str, pct: f64| import::UpdateOffered {
        version: Some(NEW.into()),
        installed: Some(OLD.into()),
        first_ms: at(first),
        last_ms: at(last),
        steps: vec![import::OfferedStep {
            status: status.into(),
            first_ms: at(first),
            last_ms: at(last),
            pct: Some(pct),
        }],
    };
    let mut all = Vec::new();
    for o in from_rows(vec![row(100, 200, "available", 100.0)]) {
        join(&mut all, &o);
    }
    for o in from_rows(vec![row(0, 90, "downloading", 80.0)]) {
        join(&mut all, &o);
        // read again: the same
        join(&mut all, &o);
    }
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].first_ms, all[0].last_ms, all[0].now), (at(0), at(200), Kind::Downloaded));
    assert_eq!(all[0].steps.iter().map(|s| s.kind).collect::<Vec<_>>(), [Kind::Downloading, Kind::Downloaded]);
    dated(&mut all, &|t| t + 1000);
    assert_eq!(all[0].first_ms, at(0) + 1000);
}

fn engine() -> (tempfile::TempDir, Engine, CarId) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = std::sync::Arc::new(v);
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
            created_ms: 0,
            inputs: Default::default(),
        })
        .unwrap()
        .id;
    let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
    (dir, e, car)
}

/// Through the engine, both ways a reading is kept: the Tesla API's values, and an input's values beside its samples.
#[test]
fn the_engine_keeps_offers_and_the_pages_show_them() {
    let (_dir, e, car) = engine();
    let now = crate::now_ms() / MINUTE_MS * MINUTE_MS;
    let meta = |min_ago: u64, v: OffCan| tesla::ApiMeta {
        at_ms: now - min_ago * MINUTE_MS,
        off_can: v,
        ..tesla::ApiMeta::default()
    };
    let whole = || said(OLD, Some("available"), NEW, Some(100.0));
    assert!(e.put_api_meta_values(API, car, meta(300, said(OLD, Some(""), "", None))).unwrap());
    for min_ago in [200, 190, 180] {
        assert!(e.put_api_meta_values(API, car, meta(min_ago, whole())).unwrap());
    }
    let list = crate::query::offers::offers(&e, car).unwrap().body.items;
    assert_eq!(list.len(), 1);
    assert_eq!((list[0].state, list[0].last_waiting_ms), ("waiting", now - 180 * MINUTE_MS));
    assert!(crate::query::offers::recent_gone(&e, car, now).is_none());
    for min_ago in [100, 90] {
        assert!(e.put_api_meta_values(API, car, meta(min_ago, said(OLD, Some(""), "", None))).unwrap());
    }
    let list = crate::query::offers::offers(&e, car).unwrap().body.items;
    assert_eq!((list.len(), list[0].state, list[0].download_pct), (1, "gone", Some(100.0)));
    assert_eq!(list[0].ended_from_ms.zip(list[0].ended_to_ms), Some((now - 180 * MINUTE_MS, now - 100 * MINUTE_MS)));
    let gone = crate::query::offers::recent_gone(&e, car, now).unwrap();
    assert_eq!(gone.version.as_deref(), Some(NEW));
    assert!(crate::query::offers::recent_gone(&e, car, now + 8 * 24 * HOUR_MS).is_none());
    let kinds: Vec<&str> =
        crate::query::offers::events(&e, car, 0, u64::MAX).unwrap().iter().map(|x| x.2.event_type()).collect();
    assert_eq!(kinds, ["update_offered", "update_gone"]);

    // the other way, and a car whose record begins while one waits
    let (_dir, e, car) = engine();
    let t = |min_ago: u64| now - min_ago * MINUTE_MS;
    assert!(e.put_off_can(MATE, car, t(50), whole()).unwrap());
    assert!(e.put_off_can(MATE, car, t(40), whole()).unwrap());
    let list = crate::query::offers::offers(&e, car).unwrap().body.items;
    assert_eq!((list.len(), list[0].state, list[0].first_known), (1, "waiting", false));
    let took = e.put_off_can(MATE, car, t(10), said(NEW, Some(""), "", None)).unwrap();
    assert!(took);
    assert_eq!(crate::query::offers::offers(&e, car).unwrap().body.items[0].state, "installed");
}

/// The imports' kept uploads, as the web side gives them: how often they were read for updates.
#[derive(Default)]
struct Uploads(AtomicUsize);

impl Uploads {
    fn reads(&self) -> usize {
        self.0.load(SeqCst)
    }
}

impl ImportReplay for Uploads {
    fn drives(&self, _: &Engine, _: CarId) -> std::result::Result<Replayed, Unavailable> {
        // (only the updates of the TeslaFi files are wanted: any other read shows as too many)
        self.0.fetch_add(100, SeqCst);
        Ok(Replayed::default())
    }

    fn updates(&self, _: &Engine, _: CarId) -> std::result::Result<(), Unavailable> {
        self.0.fetch_add(1, SeqCst);
        Ok(())
    }
}

async fn rests(e: &Engine) {
    let limit = std::time::Duration::from_secs(60);
    assert!(tokio::time::timeout(limit, e.idle()).await.is_ok(), "the engine never came to rest");
}

/// A server whose web side is still to come (or never comes) comes to rest: the look through the kept uploads waits
/// for nothing, is made once as the web side comes, and never again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_look_through_kept_uploads_never_keeps_the_engine_from_its_rest() {
    let looked = |e: &Engine, car: CarId| records::get::<bool>(&e.inner.db, NS, &looked_key(car)).unwrap();
    // a car with no TeslaFi file: no one is asked, nothing written
    let (_dir, e, car) = engine();
    e.expect_import_replay();
    e.start().unwrap();
    rests(&e).await;
    let uploads = Arc::new(Uploads::default());
    e.set_import_replay(uploads.clone());
    rests(&e).await;
    assert_eq!((uploads.reads(), looked(&e, car)), (0, None));

    // a car with one an older server imported
    let (_dir, e, car) = engine();
    let piece = serde_json::json!({ "first_ms": T, "last_ms": at(60), "rows": 60 });
    let teslafi = import::teslafi::State {
        pieces: vec![serde_json::from_value(piece).unwrap()],
        ..import::teslafi::State::default()
    };
    let state = import::ImportState { teslafi: Some(teslafi), ..import::ImportState::default() };
    crate::importer::put_import_state(&e.inner.db, car, model::Source::Teslafi, &state).unwrap();
    e.expect_import_replay();
    e.start().unwrap();
    rests(&e).await;
    assert_eq!(looked(&e, car), None, "not looked at yet: the web side is still to come");
    let uploads = Arc::new(Uploads::default());
    e.set_import_replay(uploads.clone());
    rests(&e).await;
    assert_eq!((uploads.reads(), looked(&e, car)), (1, Some(true)));
    // once per car
    e.send(crate::Work::UpdatesLook);
    e.set_import_replay(uploads.clone());
    rests(&e).await;
    assert_eq!(uploads.reads(), 1);
}
