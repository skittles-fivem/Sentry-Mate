#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A Tesla update the car's logs show only as new module fingerprints (no version text on CAN) is named by itself
//! from the other sources, with no typing: TeslaFi's or the local TeslaMate's live version right after it, or the
//! TeslaMate update history (a backup, or the local TeslaMate's database read by catch-up) of the same install. The
//! Software page, its summary, the Overview and MQTT then show that version and where it came from; an admin's name
//! still wins and the sources that disagree are listed beside it; one install is one row; a version never crosses
//! cars. Made-up cars, versions and times; no network.

use engine::query::{self, Paging, Period};
use engine::{Engine, Options};
use model::Input;
use std::sync::Arc;

const MIN: u64 = 60_000;
/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600_000;
/// 2026-01-08T00:00:00Z: the made-up install's day.
const DAY: u64 = T0 + 7 * 86_400_000;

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
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, v, db::Options::default()).unwrap();
    let opts = Options { workers: 2, api_rebuild_ms: 0, rebuild_settle_ms: 200, ..Options::default() };
    let engine = Engine::new(db.clone(), store, opts);
    engine.start().unwrap();
    Kit { _dir: dir, engine, db }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// A made-up car TeslaFi reads, with a few minutes of its samples (so it has a Now).
async fn car(k: &Kit, n: u8) -> u32 {
    let new = tesla::NewCar {
        vin_prefix: Some(format!("5YJ3E1EA{n}PF")),
        model: Some('3'),
        year: Some(2023),
        display_name: Some(format!("Made-up {n}")),
    };
    let car = k.engine.api_new_car_for(&new, Input::TeslafiApi).unwrap();
    let pts: Vec<model::Sample> = (0..10)
        .map(|i| model::Sample {
            t_ms: T0 + i * MIN,
            lat: Some(10.0),
            lon: Some(-30.0),
            soc: Some(60.0),
            odometer_km: Some(1000.0),
            gear: Some(model::Gear::P),
            ..model::Sample::default()
        })
        .collect();
    let span = timeline::ApiSpan {
        start_ms: T0,
        end_ms: T0 + 10 * MIN,
        state: timeline::ApiState::Online,
        data: false,
        inputs: model::Inputs::NONE,
    };
    k.engine.feed_points(Input::TeslafiApi, car, pts, vec![span]);
    k.engine.idle().await;
    car
}

/// The install the logs show: the old fingerprints last seen at 00:21, the new ones first at 00:38 (a log a minute
/// long at 00:20, 00:38 and 01:30 UTC).
fn install(e: &Engine, car: u32) {
    for (i, (h, m, crc)) in [(0u64, 20u64, 0x0a11u64), (0, 38, 0x0b22), (1, 30, 0x0b22)].into_iter().enumerate() {
        let t = DAY + (h * 60 + m) * MIN;
        let name = format!("mk1_20260108T{h:02}{m:02}00Z_{i}.log.xz");
        let vals = [("VCFRONT_infoAppCrc", crc, t, t + MIN), ("DIR_applicationCrc", 0x99, t, t + MIN)];
        tokio::task::block_in_place(|| e.fw_note_values_for_tests(car, &name, &vals)).unwrap();
    }
}

fn at(h: u64, m: u64) -> u64 {
    DAY + (h * 60 + m) * MIN
}

fn version(e: &Engine, input: Input, car: u32, at_ms: u64, v: &str) {
    e.off_can(input, car, at_ms, model::OffCan { version: Some(v.into()), ..Default::default() });
}

fn updates(e: &Engine, car: u32) -> query::software::Updates {
    tokio::task::block_in_place(|| query::software::updates(e, car, &Period::all(), &Paging::first(100))).unwrap().body
}

fn now_software(e: &Engine, car: u32) -> (Option<String>, Option<&'static str>, Option<u64>) {
    let v =
        tokio::task::block_in_place(|| query::now::now_view(e, car, engine::query::vehicle::BuildRead::Kept)).unwrap();
    (v.software.version, v.software.version_source, v.software.changed_since_ms)
}

fn stored(k: &Kit, car: u32) -> Vec<db::UpdateRow> {
    k.db.list::<db::UpdateRow>(car, &db::Query::default().limit(100)).unwrap().items
}

/// TeslaMate's `updates.version` as TeslaMate writes it: the version, then the build's hash (made up).
fn tm_version(v: &str) -> String {
    format!("{v} 0123456789ab")
}

/// A TeslaMate update row as the import keeps it (a backup, or catch-up): `v` with the build hash after it.
fn teslamate_row(car: u32, n: u64, from: u64, to: u64, v: &str) -> db::UpdateRow {
    db::UpdateRow {
        id: 1 << 63 | n,
        update: model::Update {
            car,
            start_ms: from,
            end_ms: Some(to),
            version: tm_version(v),
            source: model::Source::Teslamate,
            inputs: model::Inputs::NONE,
        },
    }
}

fn type_in_settings(e: &Engine, car: u32, v: &str) {
    let version = query::fleet::car_settings(e, car).unwrap().body.version;
    let body = serde_json::json!({ "version": version, "software_version_typed": v });
    let done = tokio::task::block_in_place(|| query::fleet::patch_settings(e, car, body.as_object().unwrap())).unwrap();
    assert!(matches!(done, query::fleet::Patched::Done(_)));
}

#[test]
fn teslafis_live_version_names_the_install_the_fingerprints_found() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 1).await;
        install(&k.engine, car);
        // TeslaFi polled the car before the install, and once it woke after it
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.1");
        k.engine.idle().await;
        assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);

        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "one install, one row: {:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source),
            ("fingerprint", Some("2026.44.1"), Some("teslafi_api"))
        );
        assert_eq!(r.named_by, Some("auto"));
        assert!(r.version_others.is_empty());
        // TeslaFi's version change is a row of its own too, left out of the list as the same install
        let rows = stored(&k, car);
        assert_eq!(rows.len(), 2, "{rows:#?}");
        assert!(rows.iter().any(|u| u.update.inputs.contains(Input::TeslafiApi) && u.update.version == "2026.44.1"));
        let s = &u.summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.1"), Some("teslafi_api")));
        assert_eq!(s.build_changed_since, None);
        assert_eq!(s.last_update.as_ref().and_then(|l| l.version.as_deref()), Some("2026.44.1"));
        // the Overview and MQTT
        let (v, src, changed) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src, changed), (Some("2026.44.1"), Some("teslafi_api"), None));
        let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
        let sw = n.software.unwrap();
        assert_eq!((sw.version.as_str(), sw.origin), ("2026.44.1", Some(model::Origin::TeslafiApi)));
        // the fleet's versions say the same
        let fleet =
            tokio::task::block_in_place(|| query::software::versions(&k.engine, &[car], None, &Paging::default()))
                .unwrap();
        assert_eq!(fleet.items[0].version.as_deref(), Some("2026.44.1"));
    });
}

#[test]
fn teslamates_update_history_names_the_install_and_the_typed_version_is_not_used() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 2).await;
        type_in_settings(&k.engine, car, "2026.38.4");
        install(&k.engine, car);
        // TeslaMate's updates table (a backup, or the local TeslaMate's database by catch-up): the install's own times
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.1")]).unwrap();
        // and an earlier install of another version, a week before: another update
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 4, T0, T0 + 9 * MIN, "2026.40.2")]).unwrap();
        k.engine.idle().await;

        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 2, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source),
            ("fingerprint", Some("2026.44.1"), Some("teslamate"))
        );
        assert_eq!((u.items[1].detected_by, u.items[1].version.as_deref()), ("teslamate", Some("2026.40.2")));
        let s = &u.summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.1"), Some("teslamate")));
        assert_eq!(s.build_changed_since, None);
        let (v, src, _) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src), (Some("2026.44.1"), Some("teslamate")));
        let n = query::now::published_now(&k.engine, car).unwrap().unwrap();
        let sw = n.software.unwrap();
        assert_eq!(
            (sw.version.as_str(), sw.origin),
            ("2026.44.1", Some(model::Origin::Import(model::ImportSite::Teslamate)))
        );
        // the import alone still shows its own rows
        let hist = tokio::task::block_in_place(|| query::firmware::history(&k.engine, car, None, &Paging::first(100)))
            .unwrap();
        let h = serde_json::to_string(&hist).unwrap();
        assert!(
            h.contains(&format!("version:{}", 1u64 << 63 | 5)),
            "the import's version row stays in firmware history"
        );

        // an admin's name wins, and the source that disagrees is listed beside it
        let id: u64 = r.id.parse().unwrap();
        let one = tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, id, Some("2026.44.2")))
            .unwrap();
        assert_eq!((one.update.version.as_deref(), one.update.version_source), (Some("2026.44.2"), Some("owner")));
        let j = serde_json::to_value(&one).unwrap();
        assert_eq!(j["version_others"], serde_json::json!([{ "version": "2026.44.1", "source": "teslamate" }]));
        let s = updates(&k.engine, car).summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.2"), Some("owner")));
    });
}

/// The Software page's full pack: from the pack readings kept per day of the car's logs, of the version that ran.
#[test]
fn a_versions_full_pack_is_what_the_pack_said_while_it_ran() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 8).await;
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 4, T0, T0 + 9 * MIN, "2026.40.2")]).unwrap();
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.1")]).unwrap();
        k.engine.idle().await;
        let packs = |u: &query::software::Updates| u.items.iter().map(|r| r.full_pack_kwh).collect::<Vec<_>>();
        assert_eq!(packs(&updates(&k.engine, car)), [None, None], "no log of either: not known");

        // three days of the older version, and the day of the install with its last reading before the install
        let mut meta = engine::records::car_meta(&k.db, car).unwrap();
        for (t, kwh) in [(T0 + 86_400_000, 74.0), (T0 + 2 * 86_400_000, 70.0), (at(0, 10), 73.0)] {
            let day = t / 86_400_000;
            meta.days.insert(u32::try_from(day).unwrap());
            let reading = query::battery::PackReading { t_ms: t, full_pack_kwh: Some(kwh), ..Default::default() };
            let kept = serde_json::to_vec(&serde_json::json!({ "stamp": "made-up", "reading": reading })).unwrap();
            k.db.kv().put(query::battery::PACK_NS, &format!("car/{car}/day/{day}"), &kept).unwrap();
        }
        engine::records::put_car_meta(&k.db, car, &meta).unwrap();
        assert_eq!(packs(&updates(&k.engine, car)), [None, Some(73.0)], "the middle, and none of the newer version");
    });
}

#[test]
fn a_version_begun_after_the_install_wins_over_one_still_held_from_before() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 3).await;
        install(&k.engine, car);
        // TeslaFi (first in the default order) polled once more after the install still saying the old version;
        // the local TeslaMate's version changed after it
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 40), "2026.40.2");
        version(&k.engine, Input::TeslamateLocal, car, at(0, 0), "2026.40.2");
        version(&k.engine, Input::TeslamateLocal, car, at(0, 45), "2026.44.1");
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!(
            (u.items[0].version.as_deref(), u.items[0].version_source),
            (Some("2026.44.1"), Some("teslamate_local"))
        );
        let s = &u.summary;
        assert_eq!(
            (s.current_version.as_deref(), s.current_version_source),
            (Some("2026.44.1"), Some("teslamate_local"))
        );
        let (v, src, _) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src), (Some("2026.44.1"), Some("teslamate_local")));
    });
}

#[test]
fn a_version_change_with_no_install_in_the_logs_is_one_update_of_the_input() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 4).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 0), "2026.40.2");
        k.engine.idle().await;
        // the first version an input says is no update
        assert!(updates(&k.engine, car).items.is_empty());
        version(&k.engine, Input::TeslafiApi, car, at(1, 0), "2026.44.1");
        k.engine.idle().await;
        // the same reading again, and a later one of the same version: nothing new
        version(&k.engine, Input::TeslafiApi, car, at(1, 0), "2026.44.1");
        version(&k.engine, Input::TeslafiApi, car, at(2, 0), "2026.44.1");
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source),
            ("teslafi_api", Some("2026.44.1"), Some("teslafi_api"))
        );
        assert_eq!((r.start_ms, r.end_ms), (at(0, 0) + 1000, Some(at(1, 0))));
        assert_eq!(stored(&k, car).len(), 1);
    });
}

#[test]
fn a_version_never_crosses_cars_and_the_typed_one_is_the_last_resort() {
    rt().block_on(async {
        let k = kit();
        let (a, b) = (car(&k, 5).await, car(&k, 6).await);
        install(&k.engine, a);
        install(&k.engine, b);
        // only car A's inputs and imports say a version
        version(&k.engine, Input::TeslafiApi, a, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, a, at(0, 41), "2026.44.1");
        k.db.upsert::<db::UpdateRow>(a, &[teslamate_row(a, 5, at(0, 29), at(0, 38), "2026.44.1")]).unwrap();
        k.engine.idle().await;
        assert_eq!(updates(&k.engine, a).items[0].version.as_deref(), Some("2026.44.1"));
        let u = updates(&k.engine, b);
        assert_eq!(u.items.len(), 1);
        assert_eq!((u.items[0].version.as_deref(), u.items[0].version_source), (None, None));
        assert_eq!((u.summary.current_version.as_deref(), u.summary.current_version_source), (None, None));
        let (v, _, changed) = now_software(&k.engine, b);
        assert_eq!(v, None);
        assert_eq!(changed, Some(at(0, 38)), "the Overview says the software changed, not named yet");
        // nothing ever named car B's version: the one an admin typed in its settings is shown
        type_in_settings(&k.engine, b, "2026.38.4");
        let s = updates(&k.engine, b).summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.38.4"), Some("owner")));
        // and the fleet's versions, each car its own
        let fleet =
            tokio::task::block_in_place(|| query::software::versions(&k.engine, &[a, b], None, &Paging::default()))
                .unwrap();
        let vs: Vec<Option<&str>> = fleet.items.iter().map(|r| r.version.as_deref()).collect();
        assert_eq!(vs, [Some("2026.44.1"), Some("2026.38.4")]);
    });
}

/// The owner's case: TeslaFi alone, which polled while the car installed and once after it still saying the old
/// version, and nothing names the install. The old version is not taken for the one the car runs now (the list, the
/// summary, the Overview); the version typed in the car settings, newer than any named before, is shown instead.
#[test]
fn an_input_still_saying_the_old_version_is_not_current_after_an_unnamed_install() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 7).await;
        install(&k.engine, car);
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 30), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 45), "2026.40.2");
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!((u.items[0].version.as_deref(), u.items[0].version_source), (None, None));
        assert_eq!((u.summary.current_version.as_deref(), u.summary.current_version_source), (None, None));
        let (v, _, changed) = now_software(&k.engine, car);
        assert_eq!((v, changed), (None, Some(at(0, 38))), "not named yet, never the old version as live");
        // the owner typed the version in the car settings before this: shown on the summary and the Overview alike
        type_in_settings(&k.engine, car, "2026.44.1");
        let s = updates(&k.engine, car).summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.1"), Some("owner")));
        let (v, src, _) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src), (Some("2026.44.1"), Some("owner")));
    });
}

/// A typed version older than the last named one is out of date: the last named one is shown (the builds changed
/// since); a newer typed one is the version of the install no source named.
#[test]
fn the_typed_version_is_used_after_an_unnamed_install_only_when_newer_than_the_last_named() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 8).await;
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 4, T0, T0 + 9 * MIN, "2026.40.2")]).unwrap();
        install(&k.engine, car);
        k.engine.idle().await;
        type_in_settings(&k.engine, car, "2026.38.4");
        let s = updates(&k.engine, car).summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.40.2"), Some("teslamate")));
        assert_eq!(s.build_changed_since, Some(at(0, 38)));
        let (v, src, changed) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src, changed), (Some("2026.40.2"), Some("teslamate"), Some(at(0, 38))));
        type_in_settings(&k.engine, car, "2026.44.1");
        let s = updates(&k.engine, car).summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.1"), Some("owner")));
        assert_eq!(s.current_version_since_ms, Some(at(0, 38)));
        let (v, src, _) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src), (Some("2026.44.1"), Some("owner")));
    });
}

/// TeslaFi says the new version before the bridge uploads the logs with the new fingerprints (the usual order on the
/// car): still one install, one named row.
#[test]
fn the_version_read_before_the_logs_arrive_still_names_the_one_install() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 9).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.1");
        k.engine.idle().await;
        assert_eq!(updates(&k.engine, car).items.len(), 1);
        install(&k.engine, car);
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!(
            (u.items[0].detected_by, u.items[0].version.as_deref(), u.items[0].version_source),
            ("fingerprint", Some("2026.44.1"), Some("teslafi_api"))
        );
        let ev = tokio::task::block_in_place(|| {
            let settings = mqtt::Settings::default();
            query::software::events(
                &k.engine,
                car,
                &["software_changed"],
                &Period::all(),
                &Paging::first(50),
                &settings,
            )
        })
        .unwrap()
        .body;
        assert_eq!(ev.items.len(), 1, "one software_changed for the one install");
    });
}

/// TeslaFi and local TeslaMate both saw one version change the car's logs did not: one row.
#[test]
fn two_inputs_that_saw_one_version_change_are_one_update() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 10).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 0), "2026.40.2");
        version(&k.engine, Input::TeslamateLocal, car, at(0, 10), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(1, 0), "2026.44.1");
        version(&k.engine, Input::TeslamateLocal, car, at(1, 20), "2026.44.1");
        k.engine.idle().await;
        assert_eq!(stored(&k, car).len(), 2, "each input's change is kept");
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!(u.items[0].version.as_deref(), Some("2026.44.1"));
        assert_eq!(u.summary.count, 1);
    });
}

/// A hotfix the same day the logs did not see as its own install: the install is named by the version right after
/// it, and the hotfix stays a row of its own (a hotfix is another version).
#[test]
fn a_hotfix_the_same_day_is_its_own_row() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 11).await;
        install(&k.engine, car);
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.1");
        version(&k.engine, Input::TeslafiApi, car, at(9, 0), "2026.44.1");
        version(&k.engine, Input::TeslafiApi, car, at(10, 0), "2026.44.1.1");
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 2, "{:#?}", u.items);
        let got: Vec<(&str, Option<&str>)> = u.items.iter().map(|r| (r.detected_by, r.version.as_deref())).collect();
        assert_eq!(got, [("teslafi_api", Some("2026.44.1.1")), ("fingerprint", Some("2026.44.1"))]);
        assert_eq!(u.summary.current_version.as_deref(), Some("2026.44.1.1"));
    });
}

async fn full_done(e: &Engine) {
    for _ in 0..12_000 {
        let r = e.full_rebuild_status().unwrap().unwrap();
        if !r.running() {
            e.idle().await;
            assert_eq!(r.status, engine::full::FullStatus::Done, "{r:#?}");
            return;
        }
        e.full_rebuild_tick();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the full rebuild did not end");
}

/// TeslaFi's and local TeslaMate's version changes are not made again from the logs: a full rebuild keeps them.
#[test]
fn a_full_rebuild_keeps_the_inputs_version_changes() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 12).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 0), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(1, 0), "2026.44.1");
        version(&k.engine, Input::TeslamateLocal, car, at(0, 10), "2026.40.2");
        version(&k.engine, Input::TeslamateLocal, car, at(1, 30), "2026.44.1");
        k.engine.idle().await;
        let before = stored(&k, car);
        assert_eq!(before.len(), 2, "{before:#?}");
        k.engine.full_rebuild(Some(car), engine::full::Reason::Owner, None).unwrap();
        full_done(&k.engine).await;
        let mut after = stored(&k, car);
        let mut before = before;
        before.sort_by_key(|u| u.id);
        after.sort_by_key(|u| u.id);
        assert_eq!(after, before);
        assert_eq!(updates(&k.engine, car).items.len(), 1);
    });
}

/// The case the review found: TeslaMate's text carries the build hash (`2026.44.1 0123456789ab`). Catch-up read
/// TeslaMate's updates table first and no live input said a version within a day: the fingerprint update is still
/// named from it by itself, the version alone, and TeslaMate's row is folded into it (one install, one row).
#[test]
fn teslamates_version_with_its_build_hash_names_the_install() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 13).await;
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25")]).unwrap();
        k.engine.idle().await;
        install(&k.engine, car);
        k.engine.idle().await;
        assert!(stored(&k, car).iter().any(|u| u.update.version == "2026.44.25 0123456789ab"), "stored as imported");
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source, r.named_by),
            ("fingerprint", Some("2026.44.25"), Some("teslamate"), Some("auto"))
        );
        assert!(r.version_others.is_empty(), "{:?}", r.version_others);
        let s = &u.summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.25"), Some("teslamate")));
        let (v, src, changed) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src, changed), (Some("2026.44.25"), Some("teslamate"), None));
    });
}

/// TeslaFi said a hotfix (`2026.44.25.1`) and TeslaMate's history the version with its build hash
/// (`2026.44.25 0123456789ab`): both are candidates of the one install, TeslaMate's shown (its own install times),
/// TeslaFi's listed beside it as the version alone.
#[test]
fn teslamate_with_its_hash_and_teslafi_that_disagree_are_both_candidates() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 14).await;
        install(&k.engine, car);
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.25.1");
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25")]).unwrap();
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source),
            ("fingerprint", Some("2026.44.25"), Some("teslamate"))
        );
        let j = serde_json::to_value(r).unwrap();
        assert_eq!(j["version_others"], serde_json::json!([{ "version": "2026.44.25.1", "source": "teslafi_api" }]));
    });
}

/// No fingerprint update: TeslaMate's update row (the version with its build hash) and TeslaFi's live version change
/// to the same version are one install, one row, the import's, its version shown alone.
#[test]
fn teslamates_row_with_its_hash_and_teslafis_change_to_that_version_are_one_row() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 15).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.25");
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25")]).unwrap();
        k.engine.idle().await;
        assert_eq!(stored(&k, car).len(), 2);
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source),
            ("teslamate", Some("2026.44.25"), Some("teslamate"))
        );
        assert_eq!(u.summary.current_version.as_deref(), Some("2026.44.25"));
    });
}

/// An owner's override is never dropped when the row it was typed on is folded into another: typed on TeslaMate's
/// row, or on TeslaFi's version change, of the install the fingerprints found, the fingerprint update's row shows it
/// (`owner`, the sources that disagree beside); typed on TeslaFi's change that is the same install as TeslaMate's
/// row (no fingerprints), that row is the one kept.
#[test]
fn an_owners_version_typed_on_a_row_folded_away_still_wins() {
    rt().block_on(async {
        let k = kit();
        let set = |car: u32, id: u64, v: &str| {
            tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, id, Some(v))).unwrap()
        };
        // typed on TeslaMate's row before the logs with the install came
        let car = car(&k, 16).await;
        let tm = teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25");
        k.db.upsert::<db::UpdateRow>(car, std::slice::from_ref(&tm)).unwrap();
        k.engine.idle().await;
        set(car, tm.id, "2026.44.25.1");
        install(&k.engine, car);
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source, r.named_by),
            ("fingerprint", Some("2026.44.25.1"), Some("owner"), Some("owner"))
        );
        let j = serde_json::to_value(r).unwrap();
        assert_eq!(j["version_others"], serde_json::json!([{ "version": "2026.44.25", "source": "teslamate" }]));
        let s = &u.summary;
        assert_eq!((s.current_version.as_deref(), s.current_version_source), (Some("2026.44.25.1"), Some("owner")));
        let (v, src, _) = now_software(&k.engine, car);
        assert_eq!((v.as_deref(), src), (Some("2026.44.25.1"), Some("owner")));

        // typed on TeslaFi's version change of the install
        let car = self::car(&k, 17).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.1");
        k.engine.idle().await;
        let fi = stored(&k, car).into_iter().find(|u| u.update.inputs.contains(Input::TeslafiApi)).unwrap();
        set(car, fi.id, "2026.44.2");
        install(&k.engine, car);
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!(
            (u.items[0].detected_by, u.items[0].version.as_deref(), u.items[0].version_source),
            ("fingerprint", Some("2026.44.2"), Some("owner"))
        );
        assert_eq!(u.summary.current_version.as_deref(), Some("2026.44.2"));

        // no fingerprints: typed on TeslaFi's change, the twin of TeslaMate's row of the same install
        let car = self::car(&k, 18).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.25");
        k.engine.idle().await;
        let fi = stored(&k, car).into_iter().find(|u| u.update.inputs.contains(Input::TeslafiApi)).unwrap();
        set(car, fi.id, "2026.44.25.1");
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25")]).unwrap();
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!(
            (u.items[0].detected_by, u.items[0].version.as_deref(), u.items[0].version_source),
            ("teslafi_api", Some("2026.44.25.1"), Some("owner"))
        );
    });
}

/// The Timeline shows the updates as the updates list does: TeslaMate's row with its build hash and the install the
/// fingerprints found are one row, the fingerprint update's, named by itself with the version alone; an owner's
/// version typed on an import's row is shown there too.
#[test]
fn the_timeline_shows_the_updates_named_as_the_list_names_them() {
    rt().block_on(async {
        let k = kit();
        let timeline = |car: u32| {
            let q = query::timeline::TimelineQuery {
                period: Period::all(),
                kinds: Some("update".into()),
                place: None,
                q: None,
            };
            tokio::task::block_in_place(|| query::timeline::timeline(&k.engine, car, &q, &Paging::first(50)))
                .unwrap()
                .body
                .items
        };
        let car = car(&k, 21).await;
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25")]).unwrap();
        install(&k.engine, car);
        k.engine.idle().await;
        let rows = timeline(car);
        assert_eq!(rows.len(), 1, "one install, one row: {rows:#?}");
        let r = &rows[0];
        assert_eq!(
            (r.detected_by, r.version.as_deref(), r.version_source),
            (Some("fingerprint"), Some("2026.44.25"), Some("teslamate"))
        );
        let listed = updates(&k.engine, car);
        assert_eq!(r.reference, Some(serde_json::json!({ "update": listed.items[0].id })));

        // an import's row alone: its version without the hash, and an owner's version typed on it wins
        let car = self::car(&k, 22).await;
        let tm = teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25");
        k.db.upsert::<db::UpdateRow>(car, std::slice::from_ref(&tm)).unwrap();
        k.engine.idle().await;
        let rows = timeline(car);
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!((rows[0].version.as_deref(), rows[0].version_source), (Some("2026.44.25"), Some("teslamate")));
        tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, tm.id, Some("2026.44.25.1")))
            .unwrap();
        let rows = timeline(car);
        assert_eq!((rows[0].version.as_deref(), rows[0].version_source), (Some("2026.44.25.1"), Some("owner")));
    });
}

/// The module firmware history keeps TeslaMate's version row (and the stretch it says) when the updates list leaves
/// it out for TeslaFi's change of the same install that an owner typed a version on: with the install the fingerprints
/// found, and without; the row shows the owner's version.
#[test]
fn the_firmware_history_keeps_an_imports_row_the_list_leaves_out_for_a_typed_change() {
    rt().block_on(async {
        let k = kit();
        for (n, fingerprints) in [(23u8, true), (24, false)] {
            let car = car(&k, n).await;
            version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
            version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.25");
            k.engine.idle().await;
            let fi = stored(&k, car).into_iter().find(|u| u.update.inputs.contains(Input::TeslafiApi)).unwrap();
            tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, fi.id, Some("2026.44.25.1")))
                .unwrap();
            let tm = teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25");
            k.db.upsert::<db::UpdateRow>(car, std::slice::from_ref(&tm)).unwrap();
            if fingerprints {
                install(&k.engine, car);
            }
            k.engine.idle().await;
            let u = updates(&k.engine, car);
            assert_eq!(u.items.len(), 1, "{:#?}", u.items);
            assert_eq!(
                (u.items[0].detected_by, u.items[0].version.as_deref(), u.items[0].version_source),
                (if fingerprints { "fingerprint" } else { "teslafi_api" }, Some("2026.44.25.1"), Some("owner"))
            );
            let row = history_row(&k, car, &format!("version:{}", tm.id))
                .unwrap_or_else(|| panic!("TeslaMate's version row stays in the firmware history (car {n})"));
            assert_eq!(row["version"], "2026.44.25.1", "{row:#}");
            assert_eq!(row["version_source"], "owner", "{row:#}");
            assert_eq!(row["first_seen_ms"], at(0, 29), "{row:#}");
        }
    });
}

/// The row `id` of the car's module firmware history, as the page reads it.
fn history_row(k: &Kit, car: u32, id: &str) -> Option<serde_json::Value> {
    let h = tokio::task::block_in_place(|| query::firmware::history(&k.engine, car, None, &Paging::first(100)))
        .unwrap()
        .body;
    let j = serde_json::to_value(&h).unwrap();
    j["items"].as_array().unwrap().iter().find(|r| r["id"] == id).cloned()
}

/// The other order: TeslaMate's update row of the install starts first, and TeslaFi's change to the same version,
/// that an owner typed a version on, comes after it (TeslaFi still said the old version once TeslaMate's row began).
/// The updates list shows one row, the owner's; the module firmware history keeps TeslaMate's row (and the stretch it
/// says) with the owner's version on it. With the install the fingerprints found, and without.
#[test]
fn the_firmware_history_keeps_an_imports_row_begun_before_the_typed_change() {
    rt().block_on(async {
        let k = kit();
        for (n, fingerprints) in [(25u8, true), (26, false)] {
            let car = car(&k, n).await;
            let tm = teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25");
            k.db.upsert::<db::UpdateRow>(car, std::slice::from_ref(&tm)).unwrap();
            version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
            version(&k.engine, Input::TeslafiApi, car, at(0, 33), "2026.40.2");
            version(&k.engine, Input::TeslafiApi, car, at(0, 41), "2026.44.25");
            k.engine.idle().await;
            let fi = stored(&k, car).into_iter().find(|u| u.update.inputs.contains(Input::TeslafiApi)).unwrap();
            assert!(fi.update.start_ms > tm.update.start_ms, "TeslaFi's change begins after TeslaMate's row: {fi:#?}");
            tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, fi.id, Some("2026.44.25.1")))
                .unwrap();
            if fingerprints {
                install(&k.engine, car);
            }
            k.engine.idle().await;
            let u = updates(&k.engine, car);
            assert_eq!(u.items.len(), 1, "one owner row (car {n}): {:#?}", u.items);
            assert_eq!(
                (u.items[0].detected_by, u.items[0].version.as_deref(), u.items[0].version_source),
                (if fingerprints { "fingerprint" } else { "teslafi_api" }, Some("2026.44.25.1"), Some("owner"))
            );
            assert_eq!(u.summary.current_version.as_deref(), Some("2026.44.25.1"));
            let row = history_row(&k, car, &format!("version:{}", tm.id))
                .unwrap_or_else(|| panic!("TeslaMate's version row stays in the firmware history (car {n})"));
            assert_eq!(row["version"], "2026.44.25.1", "{row:#}");
            assert_eq!(row["version_source"], "owner", "{row:#}");
            assert_eq!(row["first_seen_ms"], at(0, 29), "{row:#}");
        }
    });
}

/// TeslaMate wrote the install the fingerprints found again on the days after it, and a live input said the version
/// days after TeslaMate's row of it: one install, one row, whatever an owner types on it.
#[test]
fn a_version_said_again_days_later_is_the_same_install() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 30).await;
        install(&k.engine, car);
        let rows: Vec<db::UpdateRow> = [(0u64, 29u64), (30, 0), (55, 0)]
            .into_iter()
            .enumerate()
            .map(|(i, (h, m))| teslamate_row(car, 5 + i as u64, at(h, m), at(h, m + 9), "2026.44.1"))
            .collect();
        k.db.upsert::<db::UpdateRow>(car, &rows).unwrap();
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!((u.items[0].detected_by, u.items[0].version.as_deref()), ("fingerprint", Some("2026.44.1")));
        assert_eq!(u.summary.current_version_since_ms, Some(at(0, 38)));
        let id: u64 = u.items[0].id.parse().unwrap();
        tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, id, Some("2026.44.2"))).unwrap();
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!((u.items[0].version.as_deref(), u.items[0].version_source), (Some("2026.44.2"), Some("owner")));

        // no fingerprints: TeslaFi first polled the car again three days after TeslaMate's install
        let car = self::car(&k, 31).await;
        version(&k.engine, Input::TeslafiApi, car, at(0, 5), "2026.40.2");
        version(&k.engine, Input::TeslafiApi, car, at(72, 0), "2026.44.1");
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        let r = &u.items[0];
        assert_eq!((r.changed_ms, r.duration_ms), (at(72, 0), None), "dated by the first reading of the new one");
        assert_eq!(r.between_ms, Some([at(0, 5) + 1000, at(72, 0)]));
        k.db.upsert::<db::UpdateRow>(car, &[teslamate_row(car, 9, at(0, 29), at(0, 38), "2026.44.1")]).unwrap();
        k.engine.idle().await;
        let u = updates(&k.engine, car);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        assert_eq!((u.items[0].detected_by, u.items[0].changed_ms), ("teslamate", at(0, 29)));
        assert_eq!(stored(&k, car).len(), 2, "both are still stored");
    });
}

/// `d` days after the made-up install's day, at `h`:`m`.
fn on(d: u64, h: u64, m: u64) -> u64 {
    at(d * 24 + h, m)
}

/// An install nobody's logs saw for twenty days: the old fingerprints last seen on the first day, the new ones first
/// on the twentieth after it. With `daily`, a log of every day in between holds another module's fingerprint (so the
/// readings have no gap, only the one that changed has).
fn wide_install(k: &Kit, car: u32, daily: bool) {
    for d in 0..=20u64 {
        if !daily && (1..20).contains(&d) {
            continue;
        }
        let t = on(d, 7, 0);
        let mut vals = vec![("DIR_applicationCrc", 0x99, t, t + MIN)];
        match d {
            0 => vals.push(("VCFRONT_infoAppCrc", 0x0a11, t, t + MIN)),
            20 => vals.push(("VCFRONT_infoAppCrc", 0x0b22, t, t + MIN)),
            _ => {}
        }
        let name = format!("mk1_202601{:02}T070000Z_{d}.log.xz", 8 + d);
        tokio::task::block_in_place(|| k.engine.fw_note_values_for_tests(car, &name, &vals)).unwrap();
    }
}

/// The new fingerprints of an install came weeks after the old ones and TeslaMate's update history, stored all along,
/// has it inside that time: the one row is dated by TeslaMate, with how long it took, and so are the summary, the
/// Timeline, the strip of states and the firmware history. A later row of the same version is that install again, an
/// earlier one of another version stays its own update, and what an owner types changes no date. Nothing stored is
/// changed for it.
#[test]
fn an_install_found_weeks_late_is_dated_by_teslamates_row_of_it() {
    rt().block_on(async {
        let k = kit();
        for (n, daily) in [(32u8, false), (33, true)] {
            let car = car(&k, n).await;
            wide_install(&k, car, daily);
            let rows = [
                teslamate_row(car, 4, on(5, 2, 0), on(5, 2, 20), "2026.57.4"),
                teslamate_row(car, 5, on(8, 3, 0), on(8, 3, 25), "2026.61.3"),
                teslamate_row(car, 6, on(14, 3, 0), on(14, 3, 9), "2026.61.3"),
            ];
            k.db.upsert::<db::UpdateRow>(car, &rows).unwrap();
            k.engine.idle().await;
            let before = stored(&k, car);

            let u = updates(&k.engine, car);
            assert_eq!(u.items.len(), 2, "daily {daily}: {:#?}", u.items);
            let r = &u.items[0];
            assert_eq!((r.detected_by, r.version.as_deref()), ("fingerprint", Some("2026.61.3")));
            assert_eq!((r.start_ms, r.end_ms, r.changed_ms), (on(8, 3, 0), Some(on(8, 3, 25)), on(8, 3, 0)));
            assert_eq!((r.dated_by, r.duration_ms), (Some("teslamate"), Some(25 * MIN)));
            assert_eq!((r.between_ms, r.readings_gap), (Some([on(0, 7, 1), on(20, 7, 0)]), !daily));
            assert_eq!((u.items[1].version.as_deref(), u.items[1].until_ms), (Some("2026.57.4"), Some(on(8, 3, 0))));
            assert_eq!(u.summary.current_version_since_ms, Some(on(8, 3, 25)));
            assert_eq!(u.summary.last_update.as_ref().map(|l| l.start_ms), Some(on(8, 3, 0)));

            let q = query::timeline::TimelineQuery {
                period: Period::all(),
                kinds: Some("update".into()),
                place: None,
                q: None,
            };
            let t = tokio::task::block_in_place(|| query::timeline::timeline(&k.engine, car, &q, &Paging::first(50)))
                .unwrap()
                .body
                .items;
            assert_eq!(t.iter().map(|r| r.start_ms).collect::<Vec<_>>(), [on(8, 3, 0), on(5, 2, 0)]);
            assert_eq!(t[0].flags, Some(serde_json::json!({ "dated_by": "teslamate" })));
            let day = Period::new(Some(on(8, 0, 0)), Some(on(9, 0, 0)));
            let strip =
                tokio::task::block_in_place(|| query::timeline::activity(&k.engine, car, &day)).unwrap().body.items;
            let updating: Vec<(u64, u64)> =
                strip.iter().filter(|s| s.kind == "updating").map(|s| (s.start_ms, s.end_ms)).collect();
            assert_eq!(updating, [(on(8, 3, 0), on(8, 3, 25))]);
            let row = history_row(&k, car, &format!("version:{}", 1u64 << 63 | 5)).unwrap();
            assert_eq!((row["first_seen_ms"].clone(), row["current"].clone()), (on(8, 3, 0).into(), true.into()));
            let row = history_row(&k, car, &format!("version:{}", 1u64 << 63 | 4)).unwrap();
            assert_eq!(row["until_ms"], on(8, 3, 0), "{row:#}");
            assert_eq!(stored(&k, car), before, "worked out when read");

            // typed, then cleared: the same date
            let id: u64 = r.id.parse().unwrap();
            for typed in [Some("2026.61.8"), None] {
                tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, id, typed)).unwrap();
                let u = updates(&k.engine, car);
                assert_eq!(u.items.len(), 2, "{:#?}", u.items);
                assert_eq!((u.items[0].version.as_deref(), u.items[0].start_ms), (typed, on(8, 3, 0)));
                assert_eq!(u.items[0].dated_by, Some("teslamate"));
            }
        }
    });
}

/// No TeslaMate row of an install found weeks late: a live input's first reading of the new version dates it, with
/// no length; where no other source knows it, it stays where the new fingerprints were first seen. An install the
/// logs saw within the hour keeps their time, whatever TeslaMate says.
#[test]
fn an_install_found_weeks_late_is_dated_by_a_first_reading_or_not_at_all() {
    rt().block_on(async {
        let k = kit();
        let a = car(&k, 34).await;
        version(&k.engine, Input::TeslafiApi, a, on(0, 0, 5), "2026.57.4");
        version(&k.engine, Input::TeslafiApi, a, on(8, 3, 0), "2026.61.3");
        wide_install(&k, a, false);
        k.engine.idle().await;
        let u = updates(&k.engine, a);
        assert_eq!(u.items.len(), 1, "{:#?}", u.items);
        let r = &u.items[0];
        assert_eq!((r.detected_by, r.dated_by), ("fingerprint", Some("teslafi_api")));
        assert_eq!((r.start_ms, r.end_ms, r.duration_ms), (on(8, 3, 0), Some(on(8, 3, 0)), None));
        let day = Period::new(Some(on(8, 0, 0)), Some(on(9, 0, 0)));
        let strip = tokio::task::block_in_place(|| query::timeline::activity(&k.engine, a, &day)).unwrap().body.items;
        assert!(strip.iter().all(|s| s.kind != "updating"), "{strip:#?}");

        let b = car(&k, 35).await;
        wide_install(&k, b, false);
        k.engine.idle().await;
        let r = updates(&k.engine, b).items.remove(0);
        assert_eq!((r.start_ms, r.end_ms, r.dated_by), (on(20, 7, 0), Some(on(20, 7, 0)), None));
        assert_eq!((r.duration_ms, r.readings_gap), (None, true));

        let c = car(&k, 36).await;
        install(&k.engine, c);
        k.db.upsert::<db::UpdateRow>(c, &[teslamate_row(c, 5, at(0, 29), at(0, 38), "2026.61.3")]).unwrap();
        k.engine.idle().await;
        let r = updates(&k.engine, c).items.remove(0);
        assert_eq!((r.start_ms, r.end_ms, r.dated_by), (at(0, 21), Some(at(0, 38)), None));
    });
}

/// Versions typed before the car's record of them all was kept: one record per update (`<car>/<update id>`) and none
/// of the car's together. The first read gathers them into that record (leaving out what is not an update's: a first
/// segment's name, another car's), and the updates are named as before; a later change keeps the gathered ones.
#[test]
fn versions_typed_one_record_per_update_are_gathered_on_the_first_read() {
    rt().block_on(async {
        const NS: &str = "update-version";
        let k = kit();
        let (car, other) = (car(&k, 27).await, car(&k, 28).await);
        let old = teslamate_row(car, 4, T0, T0 + 9 * MIN, "2026.40.2");
        let new = teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25");
        k.db.upsert::<db::UpdateRow>(car, &[old.clone(), new.clone()]).unwrap();
        k.engine.idle().await;
        // as an older version kept them
        let kv = k.db.kv();
        let typed =
            |v: &str, at_ms: u64| serde_json::to_vec(&serde_json::json!({ "version": v, "at_ms": at_ms })).unwrap();
        kv.put(NS, &format!("{car}/{}", old.id), &typed("2026.40.3", T0)).unwrap();
        kv.put(NS, &format!("{car}/{}", new.id), &typed("2026.44.25.1", T0 + MIN)).unwrap();
        kv.put(NS, &format!("{car}/first:vcfront"), &typed("2026.36.1", T0)).unwrap();
        kv.put(NS, &format!("{other}/{}", new.id), &typed("2026.50.9", T0)).unwrap();
        for c in [car, other] {
            kv.delete(NS, &format!("{c}/updates")).unwrap();
        }
        assert!(kv.get(NS, &format!("{car}/updates")).unwrap().is_none());

        let names = |u: &query::software::Updates| -> Vec<(Option<String>, Option<&'static str>)> {
            u.items.iter().map(|r| (r.version.clone(), r.version_source)).collect()
        };
        let want =
            vec![(Some("2026.44.25.1".to_string()), Some("owner")), (Some("2026.40.3".to_string()), Some("owner"))];
        let first = updates(&k.engine, car);
        assert_eq!(names(&first), want, "{:#?}", first.items);
        // gathered into the car's record: the updates' own, nothing else
        let all: std::collections::BTreeMap<u64, serde_json::Value> =
            serde_json::from_slice(&kv.get(NS, &format!("{car}/updates")).unwrap().expect("the car's record")).unwrap();
        assert_eq!(all.keys().copied().collect::<Vec<u64>>(), [old.id, new.id]);
        assert_eq!(all[&old.id]["version"], "2026.40.3");
        assert_eq!(all[&new.id]["version"], "2026.44.25.1");
        // read from that record from now on: the same names
        let again = updates(&k.engine, car);
        assert_eq!(names(&again), want);
        // a change after keeps the gathered ones
        tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, new.id, Some("2026.44.25.2")))
            .unwrap();
        let after = updates(&k.engine, car);
        assert_eq!(
            names(&after),
            [(Some("2026.44.25.2".to_string()), Some("owner")), (Some("2026.40.3".to_string()), Some("owner"))]
        );
    });
}

/// A car's record of its typed versions that an older version gathered from a listing that missed some: the first
/// read adds those back from the updates' own records, once, and a version forgotten later stays forgotten. While
/// an update's own record can't be read, the names the car's record has are still shown.
#[test]
fn typed_versions_missing_from_the_cars_record_come_back_by_themselves() {
    rt().block_on(async {
        const NS: &str = "update-version";
        let k = kit();
        let car = car(&k, 29).await;
        let old = teslamate_row(car, 4, T0, T0 + 9 * MIN, "2026.40.2");
        let new = teslamate_row(car, 5, at(0, 29), at(0, 38), "2026.44.25");
        k.db.upsert::<db::UpdateRow>(car, &[old.clone(), new.clone()]).unwrap();
        k.engine.idle().await;
        let kv = k.db.kv();
        let (all_key, mark) = (format!("{car}/updates"), format!("{car}/updates-checked"));
        let typed = |v: &str| serde_json::json!({ "version": v, "at_ms": T0 });
        let put = |key: &str, v: &serde_json::Value| kv.put(NS, key, &serde_json::to_vec(v).unwrap()).unwrap();
        let kept = || -> Vec<u64> {
            let all: std::collections::BTreeMap<u64, serde_json::Value> =
                serde_json::from_slice(&kv.get(NS, &all_key).unwrap().expect("the car's record")).unwrap();
            all.into_keys().collect()
        };
        let names = || -> Vec<(Option<String>, Option<&'static str>)> {
            updates(&k.engine, car).items.iter().map(|r| (r.version.clone(), r.version_source)).collect()
        };
        let owner = |v: &str| (Some(v.to_string()), Some("owner"));

        // as an older version left them: both typed, the car's record with the newer one only, and no mark; the
        // older one's own record can't be read yet
        put(&format!("{car}/{}", new.id), &typed("2026.44.25.1"));
        kv.put(NS, &format!("{car}/{}", old.id), b"{").unwrap();
        put(&all_key, &serde_json::json!({ new.id.to_string(): typed("2026.44.25.1") }));
        kv.delete(NS, &mark).unwrap();
        let first = names();
        assert_eq!(first[0], owner("2026.44.25.1"));
        assert_ne!(first[1].1, Some("owner"));
        assert!(kv.get(NS, &mark).unwrap().is_none(), "not whole yet");

        // it reads: both are shown, and the car's record has both
        put(&format!("{car}/{}", old.id), &typed("2026.40.3"));
        assert_eq!(names(), [owner("2026.44.25.1"), owner("2026.40.3")]);
        assert_eq!(kept(), [old.id, new.id]);
        assert!(kv.get(NS, &mark).unwrap().is_some());
        // a mark that doesn't read hides nothing, and is made again
        kv.put(NS, &mark, b"{").unwrap();
        assert_eq!(names(), [owner("2026.44.25.1"), owner("2026.40.3")]);
        assert_eq!(kv.get(NS, &mark).unwrap().unwrap(), b"true");

        // forgotten: gone from the record, and it does not come back
        tokio::task::block_in_place(|| query::software::set_version(&k.engine, car, old.id, None)).unwrap();
        let after = names();
        assert_eq!(after[0], owner("2026.44.25.1"));
        assert_ne!(after[1].1, Some("owner"));
        assert_eq!(kept(), [new.id]);
    });
}

/// A car the CAN logs found `LOGS / 2` or so installs of, one log every two hours, each fingerprint new.
fn many_installs(k: &Kit, car: u32) {
    const LOGS: u64 = 200;
    for i in 0..=LOGS {
        let t = DAY + i * 120 * MIN;
        let (d, h) = (8 + (i * 2) / 24, (i * 2) % 24);
        let name = format!("mk1_202601{d:02}T{h:02}0000Z_{i}.log.xz");
        let vals = [("VCFRONT_infoAppCrc", 0x1000 + i, t, t + MIN), ("DIR_applicationCrc", 0x99, t, t + MIN)];
        tokio::task::block_in_place(|| k.engine.fw_note_values_for_tests(car, &name, &vals)).unwrap();
    }
}

/// The records the Now and the updates list of `car` read (the kv store's own count), and the list.
fn reads_of(k: &Kit, car: u32, what: &str) -> (u64, u64, query::software::Updates) {
    let kv = k.db.kv();
    let before = kv.reads();
    let started = std::time::Instant::now();
    now_software(&k.engine, car);
    let now_took = started.elapsed();
    let now_reads = kv.reads() - before;
    let before = kv.reads();
    let started = std::time::Instant::now();
    let u = updates(&k.engine, car);
    let list_took = started.elapsed();
    let list_reads = kv.reads() - before;
    eprintln!("{what}: the Now read {now_reads} records in {now_took:?}, the list {list_reads} in {list_took:?}");
    (now_reads, list_reads, u)
}

/// Naming many fingerprint updates reads the store a fixed number of times, not once or more per update: a car the
/// CAN logs alone found 100 installs of (none named, so the summary and the Now walk every one back to find the
/// last named version), and a car whose TeslaMate update history has a row of every install (each folded into its
/// install, and the versions typed on them looked up once, not once per folded row). Before, each Now publish read
/// the update rows and decoded the firmware history twice or more per update (O(N^2)), and a typed version once per
/// import row. Records read here are counted (the kv store's own count); the time is printed as a note
/// (`--nocapture`).
#[test]
fn naming_a_hundred_fingerprint_updates_reads_the_store_a_fixed_number_of_times() {
    rt().block_on(async {
        let k = kit();
        let car = car(&k, 19).await;
        many_installs(&k, car);
        k.engine.idle().await;
        let fp = stored(&k, car).iter().filter(|u| engine::firmware::is_fingerprint(u.id)).count();
        assert!(fp >= 90, "{fp} fingerprint updates");
        let (v, _, changed) = now_software(&k.engine, car);
        assert_eq!(v, None);
        assert!(changed.is_some());
        let (now_reads, list_reads, u) = reads_of(&k, car, &format!("{fp} fingerprint updates"));
        assert_eq!(u.items.len(), fp);
        assert!(u.items.iter().all(|r| r.version.is_none()));
        // a fixed number (the car, its settings, the rows' scan, the firmware history, the names, the inputs'
        // versions, the typed versions, ...), whatever the number of updates: well under one per update
        assert!(now_reads < 60, "the Now read {now_reads} records for {fp} updates");
        assert!(list_reads < 60, "the list read {list_reads} records for {fp} updates");

        // TeslaMate's update history has every install (its own times, a version each with the build hash)
        let car = self::car(&k, 20).await;
        many_installs(&k, car);
        k.engine.idle().await;
        let mut fps: Vec<db::UpdateRow> =
            stored(&k, car).into_iter().filter(|u| engine::firmware::is_fingerprint(u.id)).collect();
        fps.sort_by_key(|u| u.update.start_ms);
        assert!(fps.len() >= 90, "{} fingerprint updates", fps.len());
        let rows: Vec<db::UpdateRow> = fps
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let end = u.update.end_ms.unwrap_or(u.update.start_ms);
                teslamate_row(car, 100 + i as u64, u.update.start_ms, end, &format!("2026.44.{}", i + 1))
            })
            .collect();
        k.db.upsert::<db::UpdateRow>(car, &rows).unwrap();
        k.engine.idle().await;
        let (now_reads, list_reads, u) = reads_of(&k, car, &format!("{} installs TeslaMate has", fps.len()));
        assert_eq!(u.items.len(), fps.len(), "each import row folded into its install");
        assert!(u.items.iter().all(|r| r.detected_by == "fingerprint" && r.version_source == Some("teslamate")));
        assert_eq!(u.items[0].version.as_deref(), Some(format!("2026.44.{}", fps.len()).as_str()));
        assert!(now_reads < 60, "the Now read {now_reads} records for {} imported installs", fps.len());
        assert!(list_reads < 60, "the list read {list_reads} records for {} imported installs", fps.len());
    });
}
