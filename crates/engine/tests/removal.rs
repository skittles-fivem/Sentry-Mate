//! A car removed at a start: everything recorded for it goes, whatever step a try before stopped at, and nothing of
//! any other car changes, also of one whose id starts with this one's. All made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use db::{DAY_MS, Db};
use engine::full::{FullRecord, Reason};
use engine::rehome::{self, HoldAs};
use engine::removal::{self, Fail, Note, Others, Stage, Step};
use ingest::Tokens;
use model::{Gear, Sample, Source};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use vault::Vault;
use vault::disk::{self, Op};

/// 2026-01-05T00:00:00Z.
const DAY0: u64 = 1_767_571_200_000;
/// How many cars there are: car 1 goes, and car 10 is among those that stay.
const CARS: u32 = 10;
/// A CAN key with logs that no car has, and no record of its waiting.
const NOBODYS: &str = "nobody99";
/// One that waits for an admin already, by an older server's rules.
const WAITING: &str = "nobody98";

fn key(car: u32) -> String {
    format!("kkkk{car:02}")
}

fn name(car: u32) -> String {
    format!("Made up {car:02}")
}

/// Files, by their path below the data folder.
type Files = BTreeMap<String, Vec<u8>>;
/// Records, by their namespace and key.
type Records = BTreeMap<(String, String), String>;

struct Server {
    _dir: tempfile::TempDir,
    data: PathBuf,
    v: Arc<Vault>,
    rt: tokio::runtime::Runtime,
    /// Each car's upload token (its id), tied to its key.
    tokens: BTreeMap<u32, String>,
    /// A token made for car 1 that never sent anything.
    unused: String,
}

fn file(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn put(db: &Db, ns: &str, key: &str, v: &Value) {
    db.kv().put(ns, key, &serde_json::to_vec(v).unwrap()).unwrap();
}

fn get(db: &Db, ns: &str, key: &str) -> Option<Value> {
    db.kv().get(ns, key).unwrap().map(|b| serde_json::from_slice(&b).unwrap())
}

fn samples(car: u32) -> Vec<Sample> {
    (0..20)
        .map(|i| Sample {
            t_ms: DAY0 + i * 1000,
            speed_kmh: Some(f64::from(car)),
            gear: Some(Gear::D),
            soc: Some(70.0),
            ..Sample::default()
        })
        .collect()
}

/// The folders a car has beside the db.
fn folders(car: u32) -> [String; 4] {
    let k = key(car);
    [format!("can/{k}"), format!("app-logs/{k}"), format!("link/{k}"), format!("pi-logs/c{car}")]
}

/// A server with [`CARS`] cars and every kind of record of each.
fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let db = Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let tokens = rt.block_on(Tokens::open(data.join("tokens.json"), v.clone())).unwrap();
    let (mut ids, mut made_for) = (BTreeMap::new(), serde_json::Map::new());
    for i in 1..=CARS {
        let car = db
            .create_car(model::Car {
                id: 0,
                name: name(i),
                vehicle_keys: vec![key(i)],
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: DAY0 + u64::from(i),
                inputs: model::Inputs::SMO,
            })
            .unwrap()
            .id;
        assert_eq!(car, i, "made for the ids 1 and 10");
        db.write_points(car, Source::Live, DAY0, DAY0 + DAY_MS, &samples(car)).unwrap();
        for f in folders(car) {
            file(data.join(f).join("one"), &format!("of car {car:02}"));
        }
        file(data.join("can/.waiting").join(key(car)), "");
        file(data.join(format!(".carlink/seq-c{car}")), "7");
        file(data.join(format!(".gps-fit/request-c{car}")), "x");
        file(data.join(format!(".gps-fit/answer-c{car}")), "x");
        for (ns, k) in [
            ("engine", format!("car/{car}")),
            ("engine", format!("car/{car}/meta")),
            ("fleet", format!("car/{car}/owner")),
            ("update-version", format!("{car}/updates")),
            ("car-links", format!("c{car}")),
            ("car-commands", format!("c{car}/1")),
            ("a-later-one", format!("car/{car}/x")),
            ("engine", format!("trim/{}/2026-01", key(car))),
        ] {
            put(&db, ns, &k, &json!({ "of": name(car) }));
        }
        put(&db, "invoices", &format!("pdf/tesla-{car}"), &json!(name(car)));
        let id = rt.block_on(tokens.create(&name(i))).unwrap().1.id;
        rt.block_on(tokens.bind(&id, &key(i))).unwrap();
        made_for.insert(id.clone(), json!(car));
        ids.insert(car, id);
    }
    let unused = rt.block_on(tokens.create(&name(1))).unwrap().1.id;
    made_for.insert(unused.clone(), json!(1));
    put(&db, "engine", "tokens/cars", &Value::Object(made_for));
    put(&db, "engine", "keys/names", &json!({ key(1): "Glovebox 01", key(10): "Glovebox 10" }));
    file(data.join("can").join(NOBODYS).join("one"), "nobody's");
    file(data.join("can").join(WAITING).join("one"), "nobody's");
    put(
        &db,
        "engine",
        "keys/waiting",
        &json!({ WAITING: { "first_seen_ms": 5, "last_upload_ms": 6, "logs_waiting": 7 } }),
    );
    put(&db, "engine", "source/vin_tags", &json!({ "tag-01": 1, "tag-10": 10 }));
    put(&db, "engine", "source/new_cars", &json!({ "ask-01": DAY0 + 1, "ask-10": DAY0 + 10 }));
    let session = |car: Option<u32>, key: &str| {
        json!({ "key": key, "source": "tesla", "account": "ta1", "car": car, "start_ms": 1, "end_ms": 2,
                "first_seen_ms": 3, "updated_ms": 4 })
    };
    put(
        &db,
        "invoices",
        "sessions",
        &json!({ "tesla-1": session(Some(1), "tesla-1"), "tesla-10": session(Some(10), "tesla-10"),
                 "tesla-0": session(None, "tesla-0") }),
    );
    let trip = |id: &str, car: u32| json!({ "id": id, "car": car, "from_ms": 1, "to_ms": 2, "name": format!("Trip {car:02}"), "created_ms": 3 });
    put(&db, "trips", "account/a1", &json!({ "next": 2, "items": [trip("t1", 1), trip("t2", 10)] }));
    // the lots: from car 1, given to car 1, given to car 10, and off car 10 by its odometer and given to car 1
    for (from, to) in [(Some(1), None), (None, Some(1)), (None, Some(10)), (Some(10), Some(1))] {
        let how = HoldAs { from_car: from, why: "no_vin".into(), ..HoldAs::default() };
        let id = rehome::open_lot(&db, Source::Teslamate, &how, false).unwrap();
        if let Some(car) = to {
            let mut lot = get(&db, "engine", &format!("held/{id}/meta")).unwrap();
            (lot["to_car"], lot["status"]) = (json!(car), json!("assigned"));
            put(&db, "engine", &format!("held/{id}/meta"), &lot);
        }
    }
    let run = |id: u64, cars: &[u32]| {
        let asks = cars.iter().map(|c| (*c, Vec::new())).collect();
        FullRecord::begin(id, asks, false, Reason::Owner, None, None, "v1".into(), DAY0)
    };
    // (paused by a stop of the server: car 1's turn)
    put(&db, "engine", "full-rebuild", &serde_json::to_value(run(7, &[1, 10])).unwrap());
    let last = [run(3, &[1]), run(4, &[10, 1])].map(|mut r| {
        r.end_at(engine::full::FullStatus::Done, DAY0 + 9);
        r
    });
    put(&db, "engine", "full-last", &serde_json::to_value(last).unwrap());
    let went = |cars: &[u32]| {
        json!({ "kind": "car", "cars": cars, "all": false, "causes": [], "state": "done", "started_ms": 1,
                "finished_ms": 2, "logs": 3 })
    };
    put(&db, "engine", "rebuild-history", &json!([went(&[1]), went(&[1, 10]), went(&[10]), went(&[])]));
    db.set_setting("made-up", json!("kept")).unwrap();
    drop(db);
    Server { _dir: dir, data, v, rt, tokens: ids, unused }
}

/// What the other crates do, noted in their order.
#[derive(Default)]
struct Asked(Mutex<Vec<&'static str>>);

impl Server {
    fn db(&self) -> Db {
        Db::open(&self.data, self.v.clone(), db::Options::default()).unwrap()
    }

    fn ask(&self) {
        let note =
            Note { car: 1, name: name(1), keys: vec![key(1)], asked_ms: DAY0, by: "Admin".into(), ..Note::default() };
        removal::write(&self.data, &self.v, &note).unwrap();
    }

    fn note(&self) -> Option<Note> {
        removal::pending(&self.data, &self.v).unwrap().into_iter().find(|n| n.car == 1)
    }

    fn start(&self, after: &(dyn Fn(Step) -> Result<(), Fail> + Sync)) -> (Option<Fail>, Vec<&'static str>) {
        let asked = Asked::default();
        let say = |what: &'static str| {
            asked.0.lock().unwrap().push(what);
            Ok(())
        };
        let others = Others {
            exports: &|_| say("exports"),
            settings: &|_, n| {
                assert_eq!(n.car, 1);
                say("settings")
            },
            files: &|_, _, n| {
                assert_eq!(n.keys, [key(1)]);
                say("files")
            },
            after,
        };
        let ended = removal::run(&self.data, &self.v, self.rt.handle(), &others).unwrap();
        assert_eq!(ended.len(), 1);
        assert_eq!((ended[0].car, ended[0].name.as_str()), (1, name(1).as_str()));
        let said = asked.0.lock().unwrap().clone();
        (ended[0].error.clone(), said)
    }

    fn whole_start(&self) {
        let (error, said) = self.start(&|_| Ok(()));
        assert_eq!(error, None);
        assert_eq!(said, ["exports", "files", "settings", "files"]);
    }

    fn tokens_left(&self) -> Vec<String> {
        let tokens = self.rt.block_on(Tokens::open(self.data.join("tokens.json"), self.v.clone())).unwrap();
        self.rt.block_on(tokens.list()).into_iter().map(|t| t.id).collect()
    }
}

/// Every file under `dir` with what is in it, by its path below `data`.
fn files(data: &Path, dir: &Path, out: &mut Files) {
    for e in std::fs::read_dir(dir).into_iter().flatten() {
        let p = e.unwrap().path();
        if p.is_dir() {
            files(data, &p, out);
        } else {
            let name = p.strip_prefix(data).unwrap().to_str().unwrap().replace('\\', "/");
            out.insert(name, std::fs::read(&p).unwrap());
        }
    }
}

/// The files that are another car's own, or nobody's.
fn of_others(data: &Path) -> Files {
    let mut all = BTreeMap::new();
    files(data, data, &mut all);
    let its = |p: &str| {
        let named = |k: &str| p.split('/').any(|x| x == k);
        [NOBODYS, WAITING].iter().any(|k| named(k))
            || (2..=CARS).any(|c| {
                named(&key(c))
                    || named(&format!("c{c}"))
                    || named(&format!("seq-c{c}"))
                    || named(&format!("request-c{c}"))
                    || named(&format!("answer-c{c}"))
                    || p.starts_with(&format!("db/cars/{c}/"))
            })
    };
    all.retain(|p, _| its(p));
    all
}

/// Every record of the store.
fn store(db: &Db) -> Records {
    let mut out = BTreeMap::new();
    for u in db.kv().usage().unwrap() {
        for k in db.kv().keys(&u.namespace).unwrap() {
            let b = db.kv().get(&u.namespace, &k).unwrap().unwrap();
            out.insert((u.namespace.clone(), k), String::from_utf8(b).unwrap());
        }
    }
    out
}

/// The records several cars share: looked at one by one in [`check`].
fn shared(ns: &str, key: &str) -> bool {
    let is = |list: &[&str]| list.contains(&key);
    match ns {
        "engine" => {
            key.starts_with("held/")
                || is(&["tokens/cars", "keys/names", "keys/waiting", "source/vin_tags", "source/new_cars"])
                || is(&["full-rebuild", "full-last", "rebuild-history"])
        }
        "invoices" => key == "sessions",
        "trips" => true,
        _ => false,
    }
}

/// Car 1 is gone from everywhere, and what the others had is as it was.
fn check(s: &Server, files_before: &Files, store_before: &Records) {
    // nothing is named for it, but its note and what waits to be deleted
    let mut all = BTreeMap::new();
    files(&s.data, &s.data, &mut all);
    for p in all.keys().filter(|p| !p.starts_with(".removed/") && !p.starts_with("removals/")) {
        let its = p.contains(&key(1))
            || p.split('/').any(|x| ["c1", "seq-c1", "request-c1", "answer-c1"].contains(&x))
            || p.starts_with("db/cars/1/")
            || p.starts_with("db/trash/");
        assert!(!its, "{p}");
    }
    assert!(!s.data.join("db/cars/1").exists());
    assert_eq!(&of_others(&s.data), files_before, "another car's files");

    let db = s.db();
    assert!(db.car(1).unwrap().is_none());
    assert_eq!(db.car_for_key(&key(1)).unwrap(), None);
    for car in 2..=CARS {
        let c = db.car(car).unwrap().unwrap();
        assert_eq!((c.name, c.vehicle_keys), (name(car), vec![key(car)]));
        let points = db.read_points::<Sample>(car, Source::Live, 0, u64::MAX).unwrap();
        let of = |v: &[Sample]| v.iter().map(|x| (x.t_ms, x.speed_kmh)).collect::<Vec<_>>();
        assert_eq!(of(&points), of(&samples(car)), "car {car}'s points");
    }
    let now = store(&db);
    for ((ns, k), text) in &now {
        for what in [&key(1), &name(1), &s.tokens[&1], &s.unused] {
            assert!(!text.contains(what.as_str()) && !k.contains(what.as_str()), "{ns} {k}: {text}");
        }
    }
    let own = |m: &Records| -> Records {
        let its = |ns: &str, k: &str| {
            k == "car/1"
                || k.starts_with("car/1/")
                || k == "c1"
                || k.starts_with("c1/")
                || (ns == "update-version" && k.starts_with("1/"))
                || k.starts_with(&format!("trim/{}/", key(1)))
                || k == "pdf/tesla-1"
        };
        m.iter().filter(|((ns, k), _)| !shared(ns, k) && !its(ns, k)).map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    assert_eq!(own(&now), own(store_before), "another car's records");
    assert_eq!(own(&now).len(), now.keys().filter(|(ns, k)| !shared(ns, k)).count(), "none of car 1's is left");

    // what the cars share
    let e = |k: &str| get(&db, "engine", k).unwrap();
    let left: Vec<u64> = e("tokens/cars").as_object().unwrap().values().map(|c| c.as_u64().unwrap()).collect();
    assert_eq!(left.len(), 9);
    assert!(!left.contains(&1));
    assert_eq!(e("keys/names"), json!({ key(10): "Glovebox 10" }));
    assert_eq!(e("source/vin_tags"), json!({ "tag-10": 10 }));
    assert_eq!(e("source/new_cars"), json!({ "ask-10": DAY0 + 10 }));
    let waiting = e("keys/waiting");
    assert_eq!(waiting.as_object().unwrap().len(), 2, "{waiting}");
    assert_eq!(waiting[WAITING], json!({ "first_seen_ms": 5, "last_upload_ms": 6, "logs_waiting": 7, "held": true }));
    assert_eq!(waiting[NOBODYS]["held"], json!(true), "no start gives it to a car");
    let lots = rehome::held_all(&db).unwrap();
    let cars_of: Vec<_> = lots.iter().map(|h| (h.from_car, h.to_car)).collect();
    assert_eq!(cars_of, [(None, None), (None, Some(10)), (Some(10), None)], "what came off car 10 stays off it");
    assert_eq!(lots.iter().map(|h| h.off_removed).collect::<Vec<_>>(), [true, false, false]);
    assert_eq!((lots[2].status.as_str(), lots[2].parts), ("assigned", 0), "and waits for no car");
    let sessions = get(&db, "invoices", "sessions").unwrap();
    assert_eq!(sessions.as_object().unwrap().keys().collect::<Vec<_>>(), ["tesla-0", "tesla-10"]);
    let trips = get(&db, "trips", "account/a1").unwrap();
    assert_eq!((trips["items"].as_array().unwrap().len(), &trips["items"][0]["id"]), (1, &json!("t2")));
    let run: FullRecord = serde_json::from_value(e("full-rebuild")).unwrap();
    assert!(run.running(), "car 10's turn is still to come");
    assert_eq!((run.id, run.index, run.car()), (7, 0, Some(10)));
    assert_eq!((run.cars.len(), run.parts.len(), run.parts[0].car), (1, 1, 10));
    let last: Vec<FullRecord> = serde_json::from_value(e("full-last")).unwrap();
    assert_eq!(last.iter().map(|r| (r.id, r.cars.clone())).collect::<Vec<_>>(), [(4, vec![10])]);
    let cars: Vec<Value> = e("rebuild-history").as_array().unwrap().iter().map(|r| r["cars"].clone()).collect();
    assert_eq!(cars, [json!([10]), json!([10]), json!([])]);
    assert_eq!(db.setting("made-up").unwrap(), Some(json!("kept")));

    let mut left = s.tokens_left();
    left.sort();
    let mut kept: Vec<String> = s.tokens.iter().filter(|(c, _)| **c != 1).map(|(_, id)| id.clone()).collect();
    kept.sort();
    assert_eq!(left, kept, "the others' upload tokens");
    let n = s.note().unwrap();
    assert_eq!((n.stage, n.error), (Stage::Finishing, None));
}

fn before(s: &Server) -> (Files, Records) {
    let store = store(&s.db());
    (of_others(&s.data), store)
}

#[test]
fn a_car_goes_from_everywhere_and_the_others_keep_all_they_had() {
    let s = server();
    let (files, store) = before(&s);
    assert!(files.len() > 60, "{}", files.len());
    s.ask();
    s.whole_start();
    check(&s, &files, &store);
    assert_eq!(std::fs::read_dir(s.data.join(".removed/c1")).unwrap().count(), 4, "deleted once the server runs");
    // the next start has nothing to do for it
    let nothing = Others {
        exports: &|_| unreachable!(),
        settings: &|_, _| unreachable!(),
        files: &|_, _, _| unreachable!(),
        after: &|_| unreachable!(),
    };
    assert!(removal::run(&s.data, &s.v, s.rt.handle(), &nothing).unwrap().is_empty());
    // the id is no other car's afterwards
    let db = s.db();
    let two = db.car(2).unwrap().unwrap();
    let c = db.create_car(model::Car { id: 0, vehicle_keys: Vec::new(), ..two }).unwrap();
    assert_eq!(c.id, CARS + 1);
}

#[test]
fn a_removal_cut_off_after_any_step_ends_at_the_next_start() {
    for step in Step::ALL {
        let s = server();
        let (files, store) = before(&s);
        s.ask();
        let (error, _) = s.start(&|at| if at == step { Err(Fail::new("stopped for a test")) } else { Ok(()) });
        assert_eq!(error, Some(Fail::new("stopped for a test")), "{step:?}");
        let n = s.note().unwrap();
        assert_eq!((n.stage, n.error.as_deref()), (Stage::Asked, Some("stopped for a test")), "{step:?}");
        assert_eq!(of_others(&s.data), files, "{step:?}");
        s.whole_start();
        check(&s, &files, &store);
    }
}

/// A panic is a failure like another: the server starts, and the next start ends it.
#[test]
fn a_panic_does_not_keep_the_server_from_starting() {
    let s = server();
    let (files, store) = before(&s);
    s.ask();
    let (error, _) = s.start(&|at| if at == Step::Inputs { panic!("for a test") } else { Ok(()) });
    assert!(error.unwrap().text.contains("for a test"));
    s.whole_start();
    check(&s, &files, &store);
}

#[test]
fn on_a_full_disk_what_was_moved_away_goes_and_the_steps_are_tried_once_more() {
    let s = server();
    let (files, store) = before(&s);
    s.ask();
    let full = AtomicBool::new(true);
    let away = s.data.join(".removed/c1");
    let (error, _) = s.start(&|at| {
        if at == Step::Records && full.swap(false, Ordering::SeqCst) {
            assert_eq!(std::fs::read_dir(&away).unwrap().count(), 4);
            return Err(Fail { text: "no room".into(), full: true });
        }
        Ok(())
    });
    assert_eq!(error, None);
    assert!(!away.exists(), "deleted for the room it took");
    check(&s, &files, &store);

    // full all along: two tries, the server's start goes on, and the note says why
    let s = server();
    let (files, _) = before(&s);
    s.ask();
    let tries = AtomicUsize::new(0);
    let (error, _) = s.start(&|at| match at {
        Step::Noted => {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(Fail { text: "no room".into(), full: true })
        }
        _ => Ok(()),
    });
    assert!(error.unwrap().full);
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    assert_eq!(s.note().unwrap().error.as_deref(), Some("no room"));
    assert!(s.db().car(1).unwrap().is_some());
    assert_eq!(s.tokens_left().len(), 11, "nothing was deleted yet");
    assert_eq!(of_others(&s.data), files);
}

/// The disk refuses a folder's move, once: what the disk says is taken for what it is.
#[test]
fn a_move_refused_for_want_of_room_is_tried_again() {
    let s = server();
    let (files, store) = before(&s);
    s.ask();
    let w = disk::watch(&s.data);
    let (once, app_logs) = (AtomicBool::new(true), s.data.join("app-logs").join(key(1)));
    w.stop_at(move |op| match op {
        Op::Rename(from, _) if *from == app_logs && once.swap(false, Ordering::SeqCst) => {
            Some(std::io::ErrorKind::StorageFull.into())
        }
        _ => None,
    });
    let (error, _) = s.start(&|_| Ok(()));
    w.end();
    assert_eq!(error, None);
    check(&s, &files, &store);
}

/// A key that is another car's by the time of the start is that car's: its logs, its token and its name stay.
#[test]
fn a_key_that_moved_to_another_car_is_left_alone() {
    let give = |s: &Server| {
        let db = s.db();
        let mut one = db.car(1).unwrap().unwrap();
        one.vehicle_keys.clear();
        db.update_car(one).unwrap();
        let mut two = db.car(2).unwrap().unwrap();
        two.vehicle_keys.push(key(1));
        db.update_car(two).unwrap();
    };
    let start = |s: &Server| {
        let others = Others {
            exports: &|_| Ok(()),
            settings: &|_, _| Ok(()),
            files: &|_, _, n| {
                assert!(n.keys.is_empty(), "{:?}", n.keys);
                Ok(())
            },
            after: &|_| Ok(()),
        };
        let ended = removal::run(&s.data, &s.v, s.rt.handle(), &others).unwrap();
        assert_eq!(ended[0].error, None);
        assert!(s.db().car(1).unwrap().is_none());
        assert_eq!(s.db().car(2).unwrap().unwrap().vehicle_keys, [key(2), key(1)]);
        assert!(!s.data.join("pi-logs/c1").exists());
    };

    // moved between the ask and the start
    let s = server();
    s.ask();
    give(&s);
    start(&s);
    for f in &folders(1)[..3] {
        assert_eq!(std::fs::read_to_string(s.data.join(f).join("one")).unwrap(), "of car 01", "{f}");
    }
    assert!(s.data.join("can/.waiting").join(key(1)).exists());
    let left = s.tokens_left();
    assert!(left.contains(&s.tokens[&1]), "its bridge goes on sending for car 2");
    assert!(!left.contains(&s.unused), "made for car 1, and tied to no key");
    assert_eq!(get(&s.db(), "engine", "keys/names").unwrap()[key(1)], json!("Glovebox 01"));
    assert!(get(&s.db(), "engine", &format!("trim/{}/2026-01", key(1))).is_some());

    // moved after a try that failed had taken its folders away: the new ones are car 2's
    let s = server();
    s.ask();
    let (error, _) = s.start(&|at| if at == Step::Files { Err(Fail::new("stopped")) } else { Ok(()) });
    assert!(error.is_some());
    assert!(!s.data.join("can").join(key(1)).exists());
    give(&s);
    file(s.data.join("can").join(key(1)).join("two"), "car 2's own");
    let tokens = s.rt.block_on(Tokens::open(s.data.join("tokens.json"), s.v.clone())).unwrap();
    let new = s.rt.block_on(tokens.create(&name(2))).unwrap().1.id;
    s.rt.block_on(tokens.bind(&new, &key(1))).unwrap();
    drop(tokens);
    start(&s);
    assert_eq!(std::fs::read_to_string(s.data.join("can").join(key(1)).join("two")).unwrap(), "car 2's own");
    assert!(s.tokens_left().contains(&new));
}

/// A key that came back here after its folders were moved, with no car: nobody knows whose it is now. It stays, and
/// waits for an admin.
#[test]
fn a_key_seen_again_after_it_was_moved_away_is_not_touched_again() {
    let s = server();
    s.ask();
    let (error, _) = s.start(&|at| if at == Step::Car { Err(Fail::new("stopped")) } else { Ok(()) });
    assert!(error.is_some());
    assert!(s.db().car(1).unwrap().is_none());
    file(s.data.join("can").join(key(1)).join("two"), "sent since");
    let tokens = s.rt.block_on(Tokens::open(s.data.join("tokens.json"), s.v.clone())).unwrap();
    let new = s.rt.block_on(tokens.create("Another")).unwrap().1.id;
    s.rt.block_on(tokens.bind(&new, &key(1))).unwrap();
    drop(tokens);
    s.whole_start();
    assert_eq!(std::fs::read_to_string(s.data.join("can").join(key(1)).join("two")).unwrap(), "sent since");
    assert!(s.tokens_left().contains(&new));
    assert_eq!(get(&s.db(), "engine", "keys/waiting").unwrap()[key(1)]["held"], json!(true));
}

/// After a try that failed, the car's bridge goes on in another car, with a token made for that car: the key is still
/// the removed car's in the fleet, but what came since is not the car's to lose. It stays, and waits for an admin.
#[test]
fn what_another_cars_token_sent_since_a_failed_try_stays() {
    let s = server();
    s.ask();
    let (error, _) = s.start(&|at| if at == Step::Files { Err(Fail::new("stopped")) } else { Ok(()) });
    assert!(error.is_some());
    let tokens = s.rt.block_on(Tokens::open(s.data.join("tokens.json"), s.v.clone())).unwrap();
    let new = s.rt.block_on(tokens.create(&name(2))).unwrap().1.id;
    s.rt.block_on(tokens.bind(&new, &key(1))).unwrap();
    drop(tokens);
    {
        let db = s.db();
        assert_eq!(db.car_for_key(&key(1)).unwrap(), Some(1));
        let mut m = get(&db, "engine", "tokens/cars").unwrap();
        m[&new] = json!(2);
        put(&db, "engine", "tokens/cars", &m);
    }
    for dir in ["can", "app-logs", "link"] {
        file(s.data.join(dir).join(key(1)).join("two"), "sent for car 2");
    }
    s.whole_start();
    for dir in ["can", "app-logs", "link"] {
        let kept = std::fs::read_to_string(s.data.join(dir).join(key(1)).join("two"));
        assert_eq!(kept.unwrap(), "sent for car 2", "{dir}");
    }
    assert!(s.tokens_left().contains(&new));
    let db = s.db();
    assert!(db.car(1).unwrap().is_none());
    assert_eq!(db.car_for_key(&key(1)).unwrap(), None);
    assert_eq!(get(&db, "engine", "tokens/cars").unwrap()[&new], json!(2));
    assert_eq!(get(&db, "engine", "keys/waiting").unwrap()[key(1)]["held"], json!(true));
}

/// A token made on another car's page stays also at the first try, though it sends for the car's key; the key's logs
/// were the car's and go, and the key waits for an admin rather than join the token's car by itself.
#[test]
fn a_token_made_for_another_car_stays_and_its_key_waits() {
    let s = server();
    {
        let db = s.db();
        let mut m = get(&db, "engine", "tokens/cars").unwrap();
        m[&s.tokens[&1]] = json!(2);
        put(&db, "engine", "tokens/cars", &m);
    }
    s.ask();
    s.whole_start();
    assert!(!s.data.join("can").join(key(1)).exists());
    let left = s.tokens_left();
    assert!(left.contains(&s.tokens[&1]) && !left.contains(&s.unused));
    assert_eq!(get(&s.db(), "engine", "keys/waiting").unwrap()[key(1)]["held"], json!(true));
}

/// A record that can't be read stops nothing: the ones after it are done, and the note says what is left.
#[test]
fn a_damaged_record_keeps_no_other_from_being_done() {
    let s = server();
    s.db().kv().put("trips", "account/a0", b"no record").unwrap();
    s.ask();
    s.whole_start();
    let db = s.db();
    let trips = get(&db, "trips", "account/a1").unwrap();
    assert_eq!(trips["items"].as_array().unwrap().len(), 1);
    assert_eq!(db.kv().get("trips", "account/a0").unwrap().unwrap(), b"no record");
    assert!(db.car(1).unwrap().is_none());
    assert!(s.note().unwrap().error.is_some());
}

/// The disk refuses everything from its step `n` on, as for a server stopped there: the next start ends the removal,
/// and no other car lost anything.
#[test]
fn a_removal_stopped_at_any_step_of_the_disk_ends_at_the_next_start() {
    for n in (0..).step_by(13) {
        let s = server();
        let (files, store) = before(&s);
        s.ask();
        let w = disk::watch(&s.data);
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        w.stop_at(move |_| {
            (count.fetch_add(1, Ordering::SeqCst) >= n).then(|| std::io::ErrorKind::PermissionDenied.into())
        });
        let (error, _) = s.start(&|_| Ok(()));
        w.end();
        assert_eq!(of_others(&s.data), files, "step {n}");
        // (its last write may have been done but for the folder's sync: it is asked for again then)
        if error.is_some() {
            if s.note().unwrap().stage == Stage::Finishing {
                s.ask();
            }
            s.whole_start();
        }
        check(&s, &files, &store);
        if seen.load(Ordering::SeqCst) <= n {
            assert_eq!(error, None);
            assert!(n > 0, "no step of the disk was seen");
            break;
        }
    }
}

/// The only car removed: its full rebuild's record goes with it, and the next run's number goes on from it.
#[test]
fn the_records_of_a_rebuild_of_the_car_alone_go() {
    let s = server();
    let run = |id: u64, cars: &[u32]| {
        let asks = cars.iter().map(|c| (*c, Vec::new())).collect();
        let mut r = FullRecord::begin(id, asks, false, Reason::Owner, None, None, "v1".into(), DAY0);
        r.end_at(engine::full::FullStatus::Done, DAY0 + 9);
        serde_json::to_value(r).unwrap()
    };
    {
        let db = s.db();
        put(&db, "engine", "full-rebuild", &run(9, &[1]));
        put(&db, "engine", "full-last", &json!([run(5, &[10]), run(9, &[1])]));
    }
    s.ask();
    s.whole_start();
    let db = s.db();
    let r: FullRecord = serde_json::from_value(get(&db, "engine", "full-rebuild").unwrap()).unwrap();
    assert_eq!((r.id, r.cars.clone(), r.running(), r.audited()), (9, vec![10], false, true));
    let last: Vec<FullRecord> = serde_json::from_value(get(&db, "engine", "full-last").unwrap()).unwrap();
    assert_eq!(last.iter().map(|r| (r.id, r.cars.clone())).collect::<Vec<_>>(), [(9, vec![10])]);
}
