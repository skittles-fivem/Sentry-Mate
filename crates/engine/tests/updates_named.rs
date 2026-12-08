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

fn teslamate_row(car: u32, n: u64, from: u64, to: u64, v: &str) -> db::UpdateRow {
    db::UpdateRow {
        id: 1 << 63 | n,
        update: model::Update {
            car,
            start_ms: from,
            end_ms: Some(to),
            version: v.into(),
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
