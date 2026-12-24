//! The time each value of the car's Now is shown at ([`super::now::now_view`]): its own, and never the Now's for a
//! value that has none.

#![allow(clippy::unwrap_used)]

use super::now::{CAN_GIVES_WAY_MS, STALE_MS, now_view, published_now};
use crate::Engine;
use model::{Car, CarId, Input, Now, Sample};
use std::sync::Arc;

struct Kit {
    _dir: tempfile::TempDir,
    e: Engine,
    car: CarId,
    _rt: tokio::runtime::Runtime,
}

fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let car = db
        .create_car(Car {
            id: 0,
            name: "Times".into(),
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
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
    Kit { _dir: dir, e, car, _rt: rt }
}

/// A frame of the car at `t_ms`: the outside temperature, and the battery's inlet when `inlet` is given.
fn frame(t_ms: u64, outside: f64, inlet: Option<f64>) -> Sample {
    let mut s = Sample { t_ms, outside_temp_c: Some(outside), ..Sample::default() };
    s.extra.battery_inlet_c = inlet;
    s
}

/// The Now as stored, changed by `f` (its time kept, so the change is written over it).
fn edit_now(k: &Kit, f: impl FnOnce(&mut Now)) {
    let mut n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    f(&mut n);
    k.e.db().set_now(n).unwrap();
}

#[test]
fn a_value_with_no_time_of_its_own_never_looks_as_new_as_the_now() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 3_000;
    // a live frame: the outside temperature is noted at the frame's time
    k.e.note_now_live(k.car, &[frame(t, 12.0, None)], Input::Smo).unwrap();
    // a cabin and an inlet reading in the stored Now with no time noted for them (a Now taken in without its times)
    edit_now(&k, |n| {
        n.sample.inside_temp_c = Some(21.0);
        n.sample.extra.battery_inlet_c = Some(33.0);
    });
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let outside = v.outside_c.unwrap();
    assert_eq!((outside.value, outside.at_ms), (12.0, t), "a value with a time keeps it");
    let cabin = v.cabin_c.unwrap();
    assert_eq!(cabin.value, 21.0, "the value is kept, not dropped");
    assert!(cabin.at_ms < t, "{} is not older than the Now's {t}", cabin.at_ms);
    assert_eq!(cabin.at_ms, t - STALE_MS, "an hour older than the Now: stale for every age shown");
    // a CAN-only reading that old against the car's newest CAN data is not the car's current one: none
    assert!(v.battery_inlet_c.is_none(), "{:?}", v.battery_inlet_c);
}

#[test]
fn a_live_frame_gives_a_value_its_own_sample_time_and_replaces_an_orphan() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10_000;
    k.e.note_now_live(k.car, &[frame(t, 12.0, None)], Input::Smo).unwrap();
    edit_now(&k, |n| n.sample.extra.battery_inlet_c = Some(33.0));
    // the next frame, two seconds on, carries the inlet: the value and its time are the frame's
    k.e.note_now_live(k.car, &[frame(t + 2_000, 12.5, Some(34.5))], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let inlet = v.battery_inlet_c.unwrap();
    assert_eq!((inlet.value, inlet.at_ms), (34.5, t + 2_000));
    let outside = v.outside_c.unwrap();
    assert_eq!((outside.value, outside.at_ms), (12.5, t + 2_000));
}

#[test]
fn a_now_with_no_times_at_all_is_one_reading_as_old_as_the_now() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 4_000;
    let mut now = Now { car: k.car, at_ms: t, state: Some(model::State::Online), ..Now::default() };
    now.sample = frame(t, 9.0, Some(30.0));
    k.e.db().set_now(now).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!(v.outside_c.unwrap().at_ms, t);
    assert_eq!(v.battery_inlet_c.unwrap().at_ms, t);
}

#[test]
fn a_stored_coolant_reading_of_an_empty_frame_is_none() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 4_000;
    let mut now = Now { car: k.car, at_ms: t, state: Some(model::State::Online), ..Now::default() };
    now.sample = frame(t, 9.0, Some(-40.0));
    now.sample.extra.powertrain_inlet_c = Some(-12.5);
    k.e.db().set_now(now).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.battery_inlet_c.is_none(), "{:?}", v.battery_inlet_c);
    assert_eq!(v.powertrain_inlet_c.unwrap().value, -12.5);
    let mqtt = published_now(&k.e, k.car).unwrap().unwrap().sample.extra;
    assert_eq!((mqtt.battery_inlet_c, mqtt.powertrain_inlet_c), (None, Some(-12.5)), "MQTT's the same");
}

/// The Now's service mode and Service Mode Plus: value, time and input of each. MQTT's values are the same.
type Mode = Option<(bool, u64, String)>;
fn service_modes(k: &Kit) -> (Mode, Mode) {
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let of = |f: &str| {
        let x = &v.flags[f];
        let kind = x["sources"][0]["kind"].as_str().map(str::to_owned);
        x["value"].as_bool().zip(x["at_ms"].as_u64()).zip(kind).map(|((v, at), kind)| (v, at, kind))
    };
    let modes = (of("service_mode"), of("service_mode_plus"));
    let x = published_now(&k.e, k.car).unwrap().unwrap().sample.extra;
    let shown = (modes.0.as_ref().map(|m| m.0), modes.1.as_ref().map(|m| m.0));
    assert_eq!((x.service_mode, x.service_mode_plus), shown, "MQTT's beside the Now page's");
    modes
}

/// A car awake for two hours that the Tesla API reads each minute, nothing beside its samples changing: what only the
/// API gives stays on the Now, as new as its last reading.
#[test]
fn values_beside_the_samples_that_stay_the_same_stay_current() {
    const MIN: u64 = 60_000;
    let k = kit();
    let last = crate::now_ms() / 1_000 * 1_000 - 30_000;
    let t = last - 120 * MIN;
    // the car's last log, before the visit
    let mut s = frame(t - MIN, 12.0, None);
    s.extra.service_mode = Some(false);
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    for i in 0..=120 {
        let at = t + i * MIN;
        k.e.note_now_live(k.car, &[frame(at, 12.0, None)], Input::TeslaApi).unwrap();
        let mut meta = tesla::ApiMeta { at_ms: at, ..tesla::ApiMeta::default() };
        (meta.sentry_mode, meta.service_mode) = (Some(true), Some(true));
        meta.off_can.locked = Some(true);
        assert!(k.e.put_api_meta_values(Input::TeslaApi, k.car, meta).unwrap());
    }
    assert_eq!(service_modes(&k), (Some((true, last, "tesla_api".to_owned())), None));
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!((v.flags["sentry"]["value"].as_bool(), v.flags["sentry"]["at_ms"].as_u64()), (Some(true), Some(last)));
    assert_eq!(v.off_can.locked.map(|l| (l.value, l.stale)), Some((true, false)));
}

/// A car whose logs stopped and never said service mode shows the Tesla API's word of it while that is current, with
/// its own time; what the API did not send is null. The car's own word, once there, is shown with its own time until
/// the API's is more than ten minutes newer (the bridge unplugged): then both are the API's.
#[test]
fn service_mode_plus_comes_from_the_tesla_api_where_the_car_sent_none() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 2 * STALE_MS;
    k.e.note_now_live(k.car, &[frame(t, 12.0, None)], Input::Smo).unwrap();
    assert_eq!(service_modes(&k), (None, None));
    let told = |at: u64, service: Option<bool>, plus: Option<bool>| {
        let mut rec = crate::records::ApiMetaRec::default();
        rec.meta.at_ms = at;
        (rec.meta.service_mode, rec.meta.service_mode_plus) = (service, plus);
        crate::records::put_api_meta(k.e.db(), k.car, Input::TeslaApi, &rec).unwrap();
    };
    // an hour and a half after the last log
    let api = t + STALE_MS * 3 / 2;
    let by = |v: bool, at: u64, kind: &str| Some((v, at, kind.to_owned()));
    told(api, Some(true), Some(true));
    assert_eq!(service_modes(&k), (by(true, api, "tesla_api"), by(true, api, "tesla_api")));
    told(api, Some(false), Some(false));
    assert_eq!(service_modes(&k), (by(false, api, "tesla_api"), by(false, api, "tesla_api")));
    told(api, Some(true), None);
    assert_eq!(service_modes(&k), (by(true, api, "tesla_api"), None), "absent is no reading, never off");
    // the API's reading more than an hour older than the car's newest data: not current
    told(t - STALE_MS - 1_000, Some(true), Some(true));
    assert_eq!(service_modes(&k), (None, None));
    // the car's own word, with its own time, also beside an API's a little newer
    told(t + CAN_GIVES_WAY_MS / 2, Some(true), Some(true));
    let mut s = frame(t + 2_000, 12.0, None);
    (s.extra.service_mode, s.extra.service_mode_plus) = (Some(true), Some(false));
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    let cans = (by(true, t + 2_000, "smo"), by(false, t + 2_000, "smo"));
    assert_eq!(service_modes(&k), cans);
    told(t + 2_000 + CAN_GIVES_WAY_MS, Some(false), Some(false));
    assert_eq!(service_modes(&k), cans, "ten minutes newer, not more");
    // the car's last word was on and its logs stopped: the API's newer off ends it
    told(api, Some(false), Some(false));
    assert_eq!(service_modes(&k), (by(false, api, "tesla_api"), by(false, api, "tesla_api")));
    // an API that gives no service mode leaves the car's word, whatever it says of plus
    told(api, None, Some(true));
    assert_eq!(service_modes(&k), cans);
    // the car's last word was off: the API's newer on shows
    let mut s = frame(t + 4_000, 12.0, None);
    (s.extra.service_mode, s.extra.service_mode_plus) = (Some(false), Some(false));
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    assert_eq!(service_modes(&k), (by(false, t + 4_000, "smo"), by(false, t + 4_000, "smo")));
    told(api, Some(true), Some(true));
    assert_eq!(service_modes(&k), (by(true, api, "tesla_api"), by(true, api, "tesla_api")));
    // and one input gives the pair: the API's on with no word of plus shows none of the car's
    told(api, Some(true), None);
    assert_eq!(service_modes(&k), (by(true, api, "tesla_api"), None));
}

/// The Now's charge limit, climate and keep climate: value and input of each. MQTT's values are the same, and what
/// keeps the car awake, on the card and in the lists alike, says a keep climate that is on.
type Words = (Option<(f64, String)>, Option<(String, String)>, Option<(String, String)>);
fn limit_and_climate(k: &Kit) -> Words {
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let of = |f: &str| {
        let x = &v.flags[f];
        let kind = x["sources"][0]["kind"].as_str().map(str::to_owned);
        x["value"].as_str().map(str::to_owned).zip(kind)
    };
    let limit = v.charge.limit_pct.map(|l| (l.value, l.origin.kind().to_owned()));
    let (climate, keep) = (of("climate"), of("keep_climate"));
    let x = published_now(&k.e, k.car).unwrap().unwrap().sample.extra;
    assert_eq!(x.charge_limit_pct, limit.as_ref().map(|l| l.0));
    let pre = climate.as_ref().map(|c| c.0 == "precondition");
    assert_eq!((x.climate_on, x.preconditioning_cabin), (climate.as_ref().map(|c| c.0 != "off"), pre));
    assert_eq!(x.keep_climate, keep.as_ref().map(|c| c.0.clone()));
    let dog = keep.as_ref().is_some_and(|c| c.0 == "dog");
    assert_eq!(v.awake_reasons.contains(&"keep_climate_dog"), dog, "{:?}", v.awake_reasons);
    assert_eq!(super::now::parked_reasons_now(&k.e, k.car).unwrap(), v.awake_reasons);
    (limit, climate, keep)
}

/// The bridge went offline and the owner changed the charge limit and turned climate off since: the car's last words
/// on CAN give way to the Tesla API's once those are more than ten minutes newer, each only to a word the API gives.
/// Sentry's stays the car's.
#[test]
fn an_old_can_charge_limit_and_climate_give_way_to_the_tesla_apis_newer_ones() {
    let api = crate::now_ms() / 1_000 * 1_000 - 30_000;
    // the car's last log at `t`, and the Tesla API's sample since (parked)
    let car = |t: u64| {
        let k = kit();
        k.e.note_now_live(k.car, &[log(t)], Input::Smo).unwrap();
        k.e.note_now_live(k.car, &[frame(api, 12.0, None)], Input::TeslaApi).unwrap();
        k
    };
    fn log(t: u64) -> Sample {
        let mut s = Sample { gear: Some(model::Gear::P), ..frame(t, 12.0, None) };
        let x = &mut s.extra;
        (x.charge_limit_pct, x.sentry_mode, x.keep_climate) = (Some(90.0), Some(true), Some("dog".into()));
        (x.climate_on, x.preconditioning_cabin) = (Some(true), Some(false));
        s
    }
    let told = |k: &Kit, limit: Option<f64>, climate: Option<bool>, keep: Option<&str>| {
        let mut rec = crate::records::ApiMetaRec::default();
        (rec.meta.at_ms, rec.meta.sentry_mode, rec.meta.charge_limit_soc) = (api, Some(false), limit);
        (rec.meta.climate_on, rec.meta.preconditioning) = (climate, climate);
        rec.meta.climate_keeper_mode = keep.map(str::to_owned);
        crate::records::put_api_meta(k.e.db(), k.car, Input::TeslaApi, &rec).unwrap();
    };
    let words = |limit: f64, climate: &str, keep: &str, kind: &str| -> Words {
        let by = |w: &str| Some((w.to_owned(), kind.to_owned()));
        (Some((limit, kind.to_owned())), by(climate), by(keep))
    };
    let cans = words(90.0, "on", "dog", "smo");

    let k = car(api - CAN_GIVES_WAY_MS);
    told(&k, Some(80.0), Some(false), Some("off"));
    assert_eq!(limit_and_climate(&k), cans, "ten minutes newer, not more");

    let k = car(api - CAN_GIVES_WAY_MS - 1_000);
    told(&k, Some(80.0), Some(false), Some("off"));
    assert_eq!(limit_and_climate(&k), words(80.0, "off", "off", "tesla_api"));
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!(v.flags["sentry"]["value"].as_bool(), Some(true), "Sentry's word is the car's however old");
    assert_eq!(published_now(&k.e, k.car).unwrap().unwrap().sample.extra.sentry_mode, Some(true));
    // what the API does not give stays the car's
    told(&k, None, None, None);
    assert_eq!(limit_and_climate(&k), cans);
    told(&k, Some(80.0), None, None);
    let mut mixed = cans.clone();
    mixed.0 = Some((80.0, "tesla_api".to_owned()));
    assert_eq!(limit_and_climate(&k), mixed);
    // the bridge is back: the car's own words again
    told(&k, Some(80.0), Some(false), Some("off"));
    k.e.note_now_live(k.car, &[log(api + 5_000)], Input::Smo).unwrap();
    assert_eq!(limit_and_climate(&k), cans);
}

/// The car never said Sentry or someone in the car: MQTT publishes the Tesla API's words, as the page shows them; the
/// car's own words stay first, however old. An update the last log saw being installed stands whatever the API says of
/// it, on the page and on MQTT alike.
#[test]
fn mqtt_has_the_tesla_apis_sentry_and_presence_and_the_cars_word_of_an_installation() {
    let api = crate::now_ms() / 1_000 * 1_000 - 30_000;
    let told = |k: &Kit| {
        let mut rec = crate::records::ApiMetaRec::default();
        (rec.meta.at_ms, rec.meta.sentry_mode, rec.meta.user_present) = (api, Some(true), Some(false));
        rec.meta.off_can.update_status = Some(String::new());
        crate::records::put_api_meta(k.e.db(), k.car, Input::TeslaApi, &rec).unwrap();
        k.e.note_now_live(k.car, &[frame(api, 12.0, None)], Input::TeslaApi).unwrap();
    };
    // (sentry, someone in the car, an update being installed) as the page and as MQTT say them
    let both = |k: &Kit| {
        let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
        let flag = |f: &str| v.flags[f]["value"].as_bool();
        let page = (flag("sentry"), flag("user_present"), v.off_can.update_installing.map(|u| u.value));
        let n = published_now(&k.e, k.car).unwrap().unwrap();
        let x = &n.sample.extra;
        let installing = n.off_can.update_installing.as_ref().map(|u| u.value);
        assert_eq!((x.sentry_mode, x.user_present, installing), page);
        assert_eq!(x.update_installing, None, "one place says it");
        page
    };
    let log = |t: u64| {
        let mut s = frame(t, 12.0, None);
        s.extra.update_installing = Some(true);
        s
    };
    let k = kit();
    k.e.note_now_live(k.car, &[log(api - CAN_GIVES_WAY_MS - 1_000)], Input::Smo).unwrap();
    told(&k);
    assert_eq!(both(&k), (Some(true), Some(false), Some(true)));
    let k = kit();
    k.e.note_now_live(k.car, &[log(api - 2 * STALE_MS)], Input::Smo).unwrap();
    told(&k);
    assert_eq!(both(&k), (Some(true), Some(false), Some(false)), "two hours with nothing new");
    let k = kit();
    let mut s = log(api - 5 * CAN_GIVES_WAY_MS);
    (s.extra.sentry_mode, s.extra.user_present) = (Some(false), Some(true));
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    told(&k);
    assert_eq!(both(&k), (Some(false), Some(true), Some(true)), "the car's own words first");
}

/// What `input` reads at `at_ms` of an update: the version the car runs, the status word and the version that waits.
fn reads(k: &Kit, input: Input, at_ms: u64, runs: &str, status: Option<&str>, waits: Option<&str>) {
    let off_can = model::OffCan {
        version: Some(runs.into()),
        update_status: status.map(str::to_owned),
        update_version: waits.map(str::to_owned),
        ..model::OffCan::default()
    };
    if input == Input::TeslaApi {
        let software_update_status = off_can.update_status.clone();
        let meta = tesla::ApiMeta { at_ms, off_can, software_update_status, ..tesla::ApiMeta::default() };
        k.e.put_api_meta_values(input, k.car, meta).unwrap();
        // (the background's part of it: the version noted)
        crate::records::note_input_version(k.e.db(), k.car, input, runs, at_ms).unwrap();
    } else {
        k.e.put_off_can(input, k.car, at_ms, off_can).unwrap();
    }
}

/// The update the car installs, its version and when that was last said: the Now page's, after a look that the list of
/// cars, MQTT and the reasons the car is awake say the same.
fn installs(k: &Kit) -> Option<(Option<String>, u64)> {
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let told = v.off_can.update_installing.filter(|i| i.value);
    let out = told.map(|i| (v.off_can.update_version.map(|x| x.value), i.at_ms));
    assert_eq!(listed(k).updating.map(|u| (u.version, u.at_ms)), out, "the list of cars");
    let mqtt = published_now(&k.e, k.car).unwrap().unwrap().off_can.update_installing;
    assert_eq!(mqtt.is_some_and(|i| i.value), out.is_some(), "MQTT");
    if v.state == "parked" {
        assert_eq!(v.awake_reasons.contains(&"software_update"), out.is_some(), "{:?}", v.awake_reasons);
    }
    out
}

const RUNS: &str = "2026.32.5";
const NEXT: &str = "2026.38.1";

/// A car parked an hour ago (its drive in the history), read by the Tesla API since. Also a time ten minutes ago.
fn parked_an_hour() -> (Kit, u64) {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * MIN;
    k.e.db().upsert(k.car, &[drive(&k, t - 80 * MIN, t - 50 * MIN)]).unwrap();
    k.e.db().upsert(k.car, &[span(&k, model::State::Online, t - 80 * MIN, t, &["can0"])]).unwrap();
    k.e.db().set_now(standing(&k, model::State::Online, t)).unwrap();
    reads(&k, Input::TeslaApi, t - 5 * MIN, RUNS, Some("available"), Some(NEXT));
    assert_eq!(installs(&k), None);
    (k, t)
}

/// The car's OTA bit on CAN at `t_ms`, as a log gives it.
fn ota(k: &Kit, t_ms: u64, on: bool) {
    let mut s = Sample { gear: Some(model::Gear::P), speed_kmh: Some(0.0), ..frame(t_ms, 12.0, None) };
    s.extra.update_installing = Some(on);
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
}

#[test]
fn an_install_any_input_says_stands_beside_the_others_words() {
    for input in [Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal] {
        let (k, t) = parked_an_hour();
        reads(&k, input, t + MIN, RUNS, Some("installing"), Some(NEXT));
        let on = Some((Some(NEXT.to_owned()), t + MIN));
        assert_eq!(installs(&k), on, "{input:?}");
        // the car's bit off, newer, is no evidence against it; a reading with no word of an update neither
        ota(&k, t + 2 * MIN, false);
        assert_eq!(installs(&k), on, "{input:?}");
        reads(&k, input, t + 3 * MIN, RUNS, None, None);
        assert_eq!(installs(&k), on, "{input:?}");
        // the input's own newer word ends it, for good
        reads(&k, input, t + 4 * MIN, RUNS, Some(""), None);
        assert_eq!(installs(&k), None, "{input:?}");
        reads(&k, input, t + 5 * MIN, RUNS, None, None);
        assert_eq!(installs(&k), None, "{input:?}");
    }
    // the car's bit alone, and off again
    let (k, t) = parked_an_hour();
    ota(&k, t + MIN, true);
    assert_eq!(installs(&k), Some((Some(NEXT.to_owned()), t + MIN)));
    ota(&k, t + 2 * MIN, false);
    assert_eq!(installs(&k), None);
}

#[test]
fn an_old_answer_does_not_bring_an_install_back_after_a_drive_or_the_new_version() {
    // TeslaFi goes on answering with the install; the car drove since
    let (k, t) = parked_an_hour();
    reads(&k, Input::TeslafiApi, t + MIN, RUNS, Some("installing"), Some(NEXT));
    assert!(installs(&k).is_some());
    k.e.db().upsert(k.car, &[drive(&k, t + 2 * MIN, t + 4 * MIN)]).unwrap();
    k.e.db().set_now(standing(&k, model::State::Online, t + 5 * MIN)).unwrap();
    assert_eq!(installs(&k), None);
    reads(&k, Input::TeslafiApi, t + 6 * MIN, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None, "said since before the drive");

    // the Tesla API reads the new version: over, whatever TeslaFi repeats, also after a word of none between
    let (k, t) = parked_an_hour();
    reads(&k, Input::TeslafiApi, t + MIN, RUNS, Some("installing"), Some(NEXT));
    reads(&k, Input::TeslaApi, t + 2 * MIN, NEXT, Some(""), None);
    assert_eq!(installs(&k), None);
    reads(&k, Input::TeslafiApi, t + 3 * MIN, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None);
    reads(&k, Input::TeslafiApi, t + 4 * MIN, NEXT, Some(""), None);
    reads(&k, Input::TeslafiApi, t + 5 * MIN, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None);
}

/// The car's bit on CAN may still be on in the logs after the new version was read: the install stays over.
#[test]
fn the_cars_bit_still_on_after_the_new_version_does_not_bring_an_install_back() {
    let (k, t) = parked_an_hour();
    reads(&k, Input::TeslaApi, t + MIN, RUNS, Some("installing"), Some(NEXT));
    ota(&k, t + MIN, true);
    assert!(installs(&k).is_some());
    reads(&k, Input::TeslaApi, t + 2 * MIN, NEXT, Some(""), None);
    assert_eq!(installs(&k), None);
    ota(&k, t + 3 * MIN, true);
    assert_eq!(installs(&k), None);
}

/// The car's own word going off ends an install the Tesla API goes on telling of, for good; a later one shows. By the
/// logs alone, so all of it is stored: a restarted server says the same.
#[test]
fn the_cars_own_word_going_off_ends_an_install_the_api_still_tells_of() {
    let (k, t) = parked_an_hour();
    let api = |at_ms: u64, status: &str| reads(&k, Input::TeslaApi, at_ms, RUNS, Some(status), Some(NEXT));
    api(t, "installing");
    ota(&k, t + 1_000, false);
    assert!(installs(&k).is_some(), "the car has not begun yet");
    ota(&k, t + MIN, true);
    assert!(installs(&k).is_some());
    ota(&k, t + 3 * MIN, false);
    assert_eq!(installs(&k), None);
    assert_eq!(crate::records::now_at(k.e.db(), k.car).unwrap().get(crate::pipeline::OTA_ON), Some(&(t + MIN)));
    api(t + 4 * MIN, "installing");
    ota(&k, t + 5 * MIN, false);
    assert_eq!(installs(&k), None, "said again");
    // another input that lags says "available" until then, and only now that it installs: the same install
    reads(&k, Input::TeslafiApi, t + 2 * MIN, RUNS, Some("available"), Some(NEXT));
    reads(&k, Input::TeslafiApi, t + 6 * MIN, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None, "first said after the end");
    reads(&k, Input::TeslafiApi, t + 7 * MIN, RUNS, Some("available"), Some(NEXT));
    // the car's own word tells of the next one at once
    ota(&k, t + 8 * MIN, true);
    assert!(installs(&k).is_some());
    ota(&k, t + 9 * MIN, false);
    assert_eq!(installs(&k), None);
    // and an input alone once that long has passed
    api(t + 26 * MIN, "available");
    api(t + 27 * MIN, "installing");
    ota(&k, t + 28 * MIN, false);
    assert_eq!(installs(&k), Some((Some(NEXT.to_owned()), t + 27 * MIN)));
}

/// The log with the car's "on" comes after the one with its "off".
#[test]
fn a_late_log_with_the_cars_on_ends_an_install_too() {
    let (k, t) = parked_an_hour();
    reads(&k, Input::TeslaApi, t, RUNS, Some("installing"), Some(NEXT));
    ota(&k, t + 3 * MIN, false);
    assert!(installs(&k).is_some());
    ota(&k, t + 2 * MIN, true);
    assert_eq!(installs(&k), None);
}

/// The live stream has the car's own word before its logs: on and off at once for the page, the list of cars, MQTT and
/// the reasons the car is awake.
#[test]
fn the_live_streams_word_of_an_install_counts_at_once() {
    let (k, t) = parked_an_hour();
    ota(&k, t, false);
    k.e.live_can_open(k.car).unwrap();
    let live = |on: bool| streams(&k, 0x343, "VCRIGHT_OTAState", f64::from(u8::from(on)));
    live(false);
    assert_eq!(installs(&k), None);
    let before = crate::now_ms();
    live(true);
    assert!(installs(&k).is_some_and(|(_, at)| at >= before), "the car alone");
    // (an older log leaves the stream's newer word)
    ota(&k, t + MIN, false);
    assert!(installs(&k).is_some());
    live(false);
    assert_eq!(installs(&k), None);

    // beside an API that says so since before, and goes on
    reads(&k, Input::TeslafiApi, t + 2 * MIN, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None, "began before the car's off");
    k.e.live_can_close(k.car);
    assert_eq!(installs(&k), None, "the stream gone");
    let now = crate::now_ms();
    reads(&k, Input::TeslaApi, now, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None, "first said right after the end: the same install");
}

/// A frame of the car's live stream, sent now: the message `id` with `signal` at `value`.
fn streams(k: &Kit, id: u32, signal: &str, value: f64) {
    let msg = &dbc::Profile::Tesla3Y.dbc().messages[&id];
    let (bytes, _) = dbc::encode_message(msg, &[(signal, value)]).unwrap();
    let mut data = [0u8; 64];
    data[..bytes.len()].copy_from_slice(&bytes);
    let time_us = crate::now_ms() * 1000;
    let f = logfmt::Frame { time_us, bus: 0, id, extended: false, len: bytes.len() as u8, data };
    assert!(k.e.live_can_frames(k.car, &[f]));
    std::thread::sleep(std::time::Duration::from_millis(5));
}

/// A drive the live stream alone saw (its logs still to come) ends an install for the page, the list of cars and MQTT
/// alike, also once the car stands again and the stream is gone.
#[test]
fn a_drive_only_the_live_stream_saw_ends_an_install_for_good() {
    let (k, t) = parked_an_hour();
    let gear = |g: f64| streams(&k, 0x118, "DI_gear", g);
    reads(&k, Input::TeslafiApi, t + MIN, RUNS, Some("installing"), Some(NEXT));
    k.e.live_can_open(k.car).unwrap();
    // (1: P, 4: D)
    gear(1.0);
    assert!(installs(&k).is_some(), "parked");
    gear(4.0);
    assert_eq!(installs(&k), None);
    gear(1.0);
    assert_eq!(installs(&k), None, "parked again");
    k.e.live_can_close(k.car);
    assert_eq!(installs(&k), None, "the stream gone");
    reads(&k, Input::TeslafiApi, t + 2 * MIN, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None, "an old answer again");
    // one said since the drive shows
    let now = crate::now_ms();
    reads(&k, Input::TeslaApi, now, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), Some((Some(NEXT.to_owned()), now)));
}

/// Two hours with nothing new ends it, by the clock alone: the car's Now is sent again then, and shows none.
#[test]
fn an_install_nothing_tells_of_any_more_ends_after_two_hours() {
    let (k, _) = parked_an_hour();
    let said = crate::now_ms() - 2 * STALE_MS + 10 * MIN;
    let k2 = kit();
    k2.e.db().set_now(standing(&k2, model::State::Asleep, said)).unwrap();
    reads(&k2, Input::TeslaApi, said, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k2), Some((Some(NEXT.to_owned()), said)), "nearly two hours of silence");
    let end = said + model::off_can::INSTALLING_MAX_AGE_MS;
    let next = super::now::state_changes(&k2.e, k2.car).unwrap();
    assert!(next <= end + 2 * MIN, "{next} is long after {end}");
    // said more than two hours ago
    let old = crate::now_ms() - 2 * STALE_MS - MIN;
    reads(&k, Input::TeslafiApi, old, RUNS, Some("installing"), Some(NEXT));
    assert_eq!(installs(&k), None);
}

/// Nor does a sold car show one in the list.
#[test]
fn a_car_that_drives_installs_nothing() {
    let (k, t) = parked_an_hour();
    reads(&k, Input::TeslafiApi, t + MIN, RUNS, Some("installing"), Some(NEXT));
    assert!(installs(&k).is_some());
    let x = k.e.db().entry(k.car).unwrap().unwrap();
    let meta = Arc::new(crate::records::meta(k.e.db(), k.car).unwrap());
    let shows = |sold: bool| {
        let n = x.summary.now.as_ref();
        super::now::listed_now(&k.e, &x.car, n, &meta, sold, false, crate::now_ms()).updating.is_some()
    };
    assert_eq!((shows(false), shows(true)), (true, false));
    let s = Sample { gear: Some(model::Gear::D), speed_kmh: Some(40.0), ..frame(t + 2 * MIN, 12.0, None) };
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    assert_eq!(installs(&k), None);
}

/// The Tesla API's preconditioning is the cabin's: it is the climate's word and never the battery's.
#[test]
fn the_tesla_apis_preconditioning_is_the_cabins() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 30_000;
    let s = Sample { gear: Some(model::Gear::P), ..frame(t, 12.0, None) };
    k.e.note_now_live(k.car, &[s], Input::TeslaApi).unwrap();
    let mut rec = crate::records::ApiMetaRec::default();
    (rec.meta.at_ms, rec.meta.climate_on, rec.meta.preconditioning) = (t, Some(true), Some(true));
    crate::records::put_api_meta(k.e.db(), k.car, Input::TeslaApi, &rec).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.flags["battery_preconditioning"].is_null(), "{}", v.flags);
    assert_eq!(v.flags["climate"]["value"].as_str(), Some("precondition"));
    assert_eq!(v.awake_reasons, ["preconditioning_cabin"]);
    let x = published_now(&k.e, k.car).unwrap().unwrap().sample.extra;
    assert_eq!((x.climate_on, x.preconditioning_cabin, x.preconditioning_battery), (Some(true), Some(true), None));
}

/// The battery % and the usable % as the Overview, the list of cars and the Battery page give them: the same on all.
fn both(k: &Kit) -> (Option<f64>, Option<f64>) {
    let n = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let now = (n.soc_pct.map(|v| v.value), n.usable_soc_pct.map(|v| v.value));
    let (q, p) = (crate::query::fleet::CarsQuery::default(), crate::query::Paging::default());
    let list = serde_json::to_value(crate::query::fleet::cars(&k.e, &[k.car], &q, &p).unwrap()).unwrap();
    let row = &list["items"][0]["now"];
    assert_eq!((row["soc_pct"].as_f64(), row["usable_soc_pct"].as_f64()), now, "the list of cars");
    let page = serde_json::to_value(crate::query::battery::battery(&k.e, k.car).unwrap()).unwrap();
    assert_eq!((page["soc_pct"].as_f64(), page["usable_soc_pct"].as_f64()), now, "the Battery page");
    now
}

/// A battery % and a usable % at `t_ms`.
fn level(t_ms: u64, soc: f64, usable: Option<f64>) -> Sample {
    let mut s = Sample { t_ms, soc: Some(soc), ..Sample::default() };
    s.extra.usable_soc = usable;
    s
}

#[test]
fn a_now_stored_before_the_update_shows_the_tesla_apis_usable_percent_on_every_page() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 2 * 3_600_000;
    // as an older version left a car that went to sleep cold: the usable % only beside the samples
    k.e.note_now_live(k.car, &[level(t, 80.0, None)], Input::TeslaApi).unwrap();
    let mut rec = crate::records::ApiMetaRec::default();
    rec.meta.at_ms = t + 400;
    rec.meta.usable_battery_level = Some(78.0);
    crate::records::put_api_meta(k.e.db(), k.car, Input::TeslaApi, &rec).unwrap();
    assert_eq!(both(&k), (Some(80.0), None), "the pages agree before too");
    assert!(k.e.now_usable_put_right(k.car).unwrap());
    assert_eq!(both(&k), (Some(80.0), Some(78.0)));
    // once: nothing to do at the next start
    assert!(!k.e.now_usable_put_right(k.car).unwrap());
    // SMO's battery % took over since: the API's usable % is not beside it, nor put back
    k.e.note_now_live(k.car, &[level(t + 60_000, 81.0, None)], Input::Smo).unwrap();
    assert_eq!(both(&k), (Some(81.0), None));
    assert!(!k.e.now_usable_put_right(k.car).unwrap());
}

#[test]
fn another_readings_usable_percent_is_not_put_in_and_one_an_older_version_mixed_in_is_taken_out() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 2 * 3_600_000;
    k.e.note_now_live(k.car, &[level(t, 80.0, None)], Input::TeslaApi).unwrap();
    let mut rec = crate::records::ApiMetaRec::default();
    rec.meta.at_ms = t - 60_000;
    rec.meta.usable_battery_level = Some(70.0);
    crate::records::put_api_meta(k.e.db(), k.car, Input::TeslaApi, &rec).unwrap();
    assert!(!k.e.now_usable_put_right(k.car).unwrap());
    assert_eq!(both(&k), (Some(80.0), None));
    // a usable % with no time of its own beside the car's own battery %
    k.e.note_now_live(k.car, &[level(t + 60_000, 81.0, None)], Input::Smo).unwrap();
    edit_now(&k, |n| n.sample.extra.usable_soc = Some(40.0));
    assert!(k.e.now_usable_put_right(k.car).unwrap());
    assert_eq!(both(&k), (Some(81.0), None));
}

#[test]
fn a_low_battery_is_said_by_the_percent_the_pages_show() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 30 * 60_000;
    let low = || {
        let p = crate::query::Paging::default();
        let a = crate::query::fleet::attention(&k.e, &[k.car], &p).unwrap();
        a.items.into_iter().find(|a| a.code == "low_battery").map(|a| a.detail)
    };
    // (stored, usable): the warning goes by the usable one, and names both
    k.e.note_now_live(k.car, &[level(t, 10.4, Some(8.6))], Input::Smo).unwrap();
    assert_eq!(low(), Some(serde_json::json!({ "soc_pct": 10.4, "usable_soc_pct": 8.6 })));
    k.e.note_now_live(k.car, &[level(t + 60_000, 12.0, Some(10.5))], Input::Smo).unwrap();
    assert_eq!(low(), None);
    // none known: the stored one
    k.e.note_now_live(k.car, &[level(t + 20 * 60_000, 9.6, None)], Input::Smo).unwrap();
    assert_eq!(low(), Some(serde_json::json!({ "soc_pct": 9.6 })));
}

/// A frame of the car at `t_ms` saying whether it charges, with the charge's power and time to full when it does.
fn charge_frame(t_ms: u64, charging: bool) -> Sample {
    let mut s = Sample { t_ms, charging: Some(charging), ..Sample::default() };
    if charging {
        s.charge_power_kw = Some(7.0);
        s.extra.time_to_full_min = Some(90.0);
    }
    s
}

#[test]
fn a_charge_the_live_path_sees_during_a_days_hold_keeps_its_times_through_the_days_older_logs() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
    k.e.note_now_live(k.car, &[charge_frame(t, false)], Input::Smo).unwrap();
    // a GPS layout's rebuild holds the car's day (as `jobs::DayHolds`)
    k.e.hold_car(Some(k.car));
    let hold = crate::records::Hold::of(k.e.db(), Some(k.car));
    k.e.now_hold(true);
    // a log of the day, not charging, held
    k.e.note_now_from(k.car, &[charge_frame(t + 1_000, false)], Input::Smo).unwrap();
    // the car starts charging (an API's stream, so the next log is merged, not passed over as older than SMO's
    // Now): the live path writes it straight to the store
    k.e.note_now_live(k.car, &[charge_frame(t + 5_000, true)], Input::TeslaApi).unwrap();
    // the day's next log, older than the live frame and still not charging, loses to it
    k.e.note_now_from(k.car, &[charge_frame(t + 2_000, false)], Input::Smo).unwrap();
    let check = |when: &str| {
        let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
        assert_eq!(n.sample.charge_power_kw, Some(7.0), "{when}: the live charge is the stored Now's");
        let at = crate::records::now_at(k.e.db(), k.car).unwrap();
        assert_eq!(at.get("charge_power_kw"), Some(&(t + 5_000)), "{when}: the power keeps its time");
        assert_eq!(at.get("extra.time_to_full_min"), Some(&(t + 5_000)), "{when}: the time to full keeps its time");
        let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
        assert_eq!(v.charge.power_kw.unwrap().at_ms, t + 5_000, "{when}: shown at the live frame's time");
    };
    check("held");
    // the live path's times are on disk already: a run killed now leaves them with the stored Now
    let raw = |key: &str| -> Option<std::collections::BTreeMap<String, u64>> {
        let b = k.e.db().kv().get(crate::records::NS, &format!("car/{}/{key}", k.car)).unwrap()?;
        Some(serde_json::from_slice(&b).unwrap())
    };
    assert_eq!(raw("now_at").unwrap().get("charge_power_kw"), Some(&(t + 5_000)), "written through");
    k.e.now_write_held().unwrap();
    hold.write().unwrap();
    drop(hold);
    k.e.now_hold(false);
    k.e.hold_car(None);
    check("written");
}

/// A CAN frame of the car at `t_ms` with the battery's temperature (0x332) only.
fn pack_frame(t_ms: u64) -> Sample {
    Sample { t_ms, battery_temp_c: Some(21.5), ..Sample::default() }
}

/// A CAN sample at `t_ms` whose battery inlet signal (0x321) was last sent at `sent_ms`: with `inlet`, a reading;
/// `None`, an SNA (raw 1023).
fn inlet_frame(t_ms: u64, sent_ms: u64, inlet: Option<f64>) -> Sample {
    let mut s = pack_frame(t_ms);
    s.extra.battery_inlet_c = inlet;
    s.extra.signal_ms.insert("battery_inlet_c".into(), sent_ms);
    s
}

#[test]
fn an_sna_of_the_battery_inlet_clears_the_nows_reading() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 20_000;
    // 22.0 °C received half a second into the second, held in the next samples
    k.e.note_now_live(
        k.car,
        &[inlet_frame(t, t + 500, Some(22.0)), inlet_frame(t + 3_000, t + 500, Some(22.0))],
        Input::Smo,
    )
    .unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let inlet = v.battery_inlet_c.unwrap();
    assert_eq!((inlet.value, inlet.at_ms), (22.0, t + 500), "at the time the signal was received, not the sample's");
    // the car then sends 0x321 saying SNA: no reading, from then on
    k.e.note_now_live(k.car, &[inlet_frame(t + 4_000, t + 4_200, None)], Input::Smo).unwrap();
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    assert_eq!(n.sample.extra.battery_inlet_c, None, "the SNA clears the stored Now's");
    assert!(n.sample.extra.signal_ms.is_empty(), "the Now keeps no signal times of its own");
    assert!(now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().battery_inlet_c.is_none());
    // a frame that does not carry the inlet at all leaves it as it is; a later reading comes back
    k.e.note_now_live(k.car, &[pack_frame(t + 5_000)], Input::Smo).unwrap();
    assert!(now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().battery_inlet_c.is_none());
    k.e.note_now_live(k.car, &[inlet_frame(t + 6_000, t + 6_100, Some(10.875))], Input::Smo).unwrap();
    let inlet = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().battery_inlet_c.unwrap();
    // (the Now shows every temperature to a tenth: 10.875 °C is 10.9)
    assert_eq!((inlet.value, inlet.at_ms), (10.9, t + 6_100));
}

#[test]
fn a_battery_inlet_reading_six_minutes_older_than_the_cars_newest_can_data_is_not_its_current_one() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 60_000;
    k.e.note_now_live(k.car, &[inlet_frame(t, t, Some(22.0))], Input::Smo).unwrap();
    // 0x321 stops; 0x332 goes on every second for six minutes
    let pack: Vec<Sample> = (1..=360).map(|s| pack_frame(t + s * 1_000)).collect();
    k.e.note_now_live(k.car, &pack[..240], Input::Smo).unwrap();
    let inlet = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().battery_inlet_c.unwrap();
    assert_eq!((inlet.value, inlet.at_ms), (22.0, t), "four minutes on: still the car's, with its own time");
    k.e.note_now_live(k.car, &pack[240..], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.battery_inlet_c.is_none(), "six minutes on: {:?}", v.battery_inlet_c);
    assert_eq!(v.battery_c.unwrap().at_ms, t + 360_000);
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    assert_eq!(n.sample.extra.battery_inlet_c, None, "the stored Now (MQTT, the deck) has none either");
}

/// The coolest and the warmest sensor (°C and number) and when they were sent.
type Temps = ((f64, u8), (f64, u8), u64);

/// A CAN sample at `t_ms` carrying the pack's bricks: `(brick number, raw voltage in 0.1 mV, when sent)`, and the
/// sensors.
fn bricks_frame(t_ms: u64, sent: &[(usize, u16, u64)], temps: Option<Temps>) -> Sample {
    let mut b = model::PackBricks::default();
    for &(n, v, at) in sent {
        b.set(n, v, at);
    }
    if let Some(((lo, lo_n), (hi, hi_n), at_ms)) = temps {
        b.temp_min = Some(model::BrickTemp { c: Some(lo), sensor: Some(lo_n), at_ms });
        b.temp_max = Some(model::BrickTemp { c: Some(hi), sensor: Some(hi_n), at_ms });
    }
    let mut s = pack_frame(t_ms);
    s.extra.bricks = Some(Box::new(b));
    s
}

#[test]
fn bricks_of_a_log_reach_the_now_with_their_time() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 20_000;
    let sent = [(1, 39_120, t + 500), (2, 39_118, t + 500), (3, 0, t + 500), (4, 39_100, t + 600)];
    k.e.note_now_live(k.car, &[bricks_frame(t + 3_000, &sent, Some(((24.0, 3), (26.5, 11), t + 700)))], Input::Smo)
        .unwrap();
    let b = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks.expect("the car sent bricks");
    assert_eq!((b.at_ms, b.count), (t + 700, 4));
    assert_eq!(b.v, vec![Some(3.912), Some(3.9118), None, Some(3.91)], "brick 3 said it has no reading");
    let (cool, warm) = (b.coolest_c.as_ref().unwrap(), b.warmest_c.as_ref().unwrap());
    assert_eq!((cool.value, cool.sensor, cool.at_ms), (24.0, Some(3), t + 700));
    assert_eq!((warm.value, warm.sensor, warm.at_ms), (26.5, Some(11), t + 700));
    // a later sample without bricks leaves them as they are
    k.e.note_now_live(k.car, &[pack_frame(t + 5_000)], Input::Smo).unwrap();
    assert_eq!(now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks, Some(b));
    // and the view says it the way the API does
    let json = serde_json::to_value(now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap()).unwrap();
    assert_eq!(json["bricks"]["v"][0], serde_json::json!(3.912));
    assert!(json["bricks"]["v"][2].is_null());
    assert_eq!(json["bricks"]["coolest_c"]["sensor"], serde_json::json!(3));
}

#[test]
fn an_older_log_never_moves_a_brick_back() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 30_000;
    k.e.note_now_live(
        k.car,
        &[bricks_frame(t, &[(1, 39_120, t + 2_000), (2, 39_100, t + 5_000)], Some(((24.0, 3), (26.5, 11), t + 5_000)))],
        Input::Smo,
    )
    .unwrap();
    // a log whose sample is newer carries a brick 1 reading sent before the kept one, a newer brick 2, a new brick 3,
    // and temperatures sent before the kept ones
    let sent = [(1, 39_000, t + 1_000), (2, 39_200, t + 7_000), (3, 39_050, t + 7_000)];
    k.e.note_now_live(k.car, &[bricks_frame(t + 10_000, &sent, Some(((20.0, 1), (30.0, 2), t + 4_000)))], Input::Smo)
        .unwrap();
    let b = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks.unwrap();
    assert_eq!(b.v, vec![Some(3.912), Some(3.92), Some(3.905)], "brick 1 stays; 2 and 3 are the newer");
    assert_eq!(b.at_ms, t + 7_000);
    assert_eq!(b.coolest_c.map(|c| (c.value, c.sensor)), Some((24.0, Some(3))), "the newer temperature stays");
}

#[test]
fn a_brick_more_than_five_minutes_older_than_the_newest_can_data_is_null_in_the_view() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 60_000;
    let sent = [(1, 39_120, t), (2, 39_100, t)];
    k.e.note_now_live(k.car, &[bricks_frame(t, &sent, Some(((24.0, 3), (26.5, 11), t)))], Input::Smo).unwrap();
    // 0x401 stops; 0x332 goes on every second for six minutes
    let pack: Vec<Sample> = (1..=360).map(|s| pack_frame(t + s * 1_000)).collect();
    k.e.note_now_live(k.car, &pack[..240], Input::Smo).unwrap();
    let b = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks.unwrap();
    assert_eq!(b.v, vec![Some(3.912), Some(3.91)], "four minutes on: still the car's");
    assert_eq!(b.coolest_c.map(|c| c.value), Some(24.0));
    k.e.note_now_live(k.car, &pack[240..], Input::Smo).unwrap();
    let b =
        now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks.expect("the pack is still known");
    assert_eq!(b.v, vec![None, None], "six minutes on: none, not dimmed");
    assert_eq!((b.count, b.at_ms), (2, t), "the age of the last word stays");
    assert!(b.coolest_c.is_none() && b.warmest_c.is_none());
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    let stored = n.sample.extra.bricks.unwrap();
    assert_eq!(stored.v, vec![Some((0, t)), Some((0, t))], "the stored Now has none either, and keeps their time");
    // a reading that comes back is the car's again
    k.e.note_now_live(k.car, &[bricks_frame(t + 362_000, &[(2, 39_105, t + 361_500)], None)], Input::Smo).unwrap();
    let b = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks.unwrap();
    assert_eq!(b.v, vec![None, Some(3.9105)]);
}

#[test]
fn a_car_that_never_sent_bricks_has_null_bricks() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 4_000;
    k.e.note_now_live(k.car, &[pack_frame(t)], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.bricks.is_none());
    assert!(serde_json::to_value(&v).unwrap()["bricks"].is_null());
    // a car with no Now at all
    let k = kit();
    assert!(now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().bricks.is_none());
}

/// The CAN-only readings of the Overview's Temperatures card that are one value each (the magnets, the inverters, the
/// charge port's pins, the climate set points), by name.
const VEHICLE_READINGS: [&str; 9] = [
    "rear_magnet_c",
    "front_magnet_c",
    "rear_inverter_c",
    "front_inverter_c",
    "charge_pin1_c",
    "charge_pin2_c",
    "charge_pin3_c",
    "setpoint_left_c",
    "setpoint_right_c",
];

/// A CAN sample at `t_ms` whose Temperatures card readings were last sent at `sent_ms`: with `on`, readings; without,
/// an SNA (each signal said it has no reading).
fn vehicle_frame(t_ms: u64, sent_ms: u64, on: bool) -> Sample {
    let mut s = pack_frame(t_ms);
    let x = &mut s.extra;
    let v = |c: f64| on.then_some(c);
    x.rear_magnet_c = v(88.0);
    x.front_magnet_c = v(51.0);
    x.rear_inverter_c = v(61.0);
    x.front_inverter_c = v(44.0);
    x.charge_pin1_c = v(24.5);
    x.charge_pin2_c = v(23.5);
    x.charge_pin3_c = v(25.5);
    x.setpoint_left_c = v(21.5);
    x.setpoint_right_c = v(28.0);
    for name in VEHICLE_READINGS {
        x.signal_ms.insert(name.into(), sent_ms);
    }
    s
}

/// What the view shows of those readings, in the order of [`VEHICLE_READINGS`].
fn vehicle_shown(v: &super::now::NowView) -> [Option<(f64, u64)>; 9] {
    [
        &v.rear_magnet_c,
        &v.front_magnet_c,
        &v.rear_inverter_c,
        &v.front_inverter_c,
        &v.charge_pin1_c,
        &v.charge_pin2_c,
        &v.charge_pin3_c,
        &v.setpoint_left_c,
        &v.setpoint_right_c,
    ]
    .map(|x| x.as_ref().map(|x| (x.value, x.at_ms)))
}

#[test]
fn new_can_readings_clear_on_sna_and_after_five_minutes() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 60_000;
    // each reading received half a second into the second, held in the next sample
    k.e.note_now_live(k.car, &[vehicle_frame(t, t + 500, true), vehicle_frame(t + 3_000, t + 500, true)], Input::Smo)
        .unwrap();
    let at = t + 500;
    let want = [88.0, 51.0, 61.0, 44.0, 24.5, 23.5, 25.5, 21.5, 28.0].map(|x| Some((x, at)));
    assert_eq!(
        vehicle_shown(&now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap()),
        want,
        "at the time each was received"
    );
    // the car then sends every one saying SNA: no reading, from then on
    k.e.note_now_live(k.car, &[vehicle_frame(t + 4_000, t + 4_200, false)], Input::Smo).unwrap();
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    assert_eq!(n.sample.extra.rear_magnet_c, None, "the SNA clears the stored Now's");
    assert_eq!(vehicle_shown(&now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap()), [None; 9]);
    // a reading that comes back is the car's again, and stops being it six minutes after the car's newest CAN data
    k.e.note_now_live(k.car, &[vehicle_frame(t + 6_000, t + 6_100, true)], Input::Smo).unwrap();
    let back = [88.0, 51.0, 61.0, 44.0, 24.5, 23.5, 25.5, 21.5, 28.0].map(|x| Some((x, t + 6_100)));
    assert_eq!(vehicle_shown(&now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap()), back);
    let pack: Vec<Sample> = (1..=360).map(|s| pack_frame(t + 6_000 + s * 1_000)).collect();
    k.e.note_now_live(k.car, &pack[..240], Input::Smo).unwrap();
    assert_eq!(
        vehicle_shown(&now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap()),
        back,
        "four minutes on: still the car's"
    );
    k.e.note_now_live(k.car, &pack[240..], Input::Smo).unwrap();
    assert_eq!(
        vehicle_shown(&now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap()),
        [None; 9],
        "six minutes on: none"
    );
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    assert_eq!(n.sample.extra.charge_pin1_c, None, "the stored Now has none either");
}

#[test]
fn a_charge_pin_stored_at_minus_55_is_no_reading_in_the_now() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10_000;
    // a Now stored before the pins' raw 0 was no reading: the car's raw 0 on every pin, kept as -55 °C (-67 °F),
    // beside a real pin
    let mut s = vehicle_frame(t, t + 500, true);
    s.extra.charge_pin1_c = Some(-55.0);
    s.extra.charge_pin2_c = Some(-55.0);
    s.extra.charge_pin3_c = Some(-54.196_078);
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.charge_pin1_c.is_none() && v.charge_pin2_c.is_none(), "{:?} {:?}", v.charge_pin1_c, v.charge_pin2_c);
    // raw 1 is a reading (shown to a tenth)
    assert_eq!(v.charge_pin3_c.map(|p| (p.value, p.at_ms)), Some((-54.2, t + 500)));
    // the other readings of the frame are untouched
    assert_eq!(v.rear_magnet_c.map(|p| p.value), Some(88.0));
}

/// A CAN sample at `t_ms` with the four tyres' pressures and temperatures in wheel order.
fn tyre_frame(t_ms: u64, temps: [Option<f64>; 4]) -> Sample {
    let mut s = pack_frame(t_ms);
    s.tpms_bar = [Some(2.9), Some(2.9), Some(2.85), Some(2.85)];
    s.extra.tires_mapped = Some(true);
    s.extra.tire_temp_c = temps;
    s
}

#[test]
fn tyre_temps_drop_five_minutes_behind_newer_can() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 60_000;
    k.e.note_now_live(k.car, &[tyre_frame(t, [Some(38.0), Some(41.0), Some(44.0), Some(46.0)])], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!(v.tyres_c.map(|x| x.map(|x| (x.value, x.at_ms))), [38.0, 41.0, 44.0, 46.0].map(|x| Some((x, t))));
    assert!(v.tyres_slots_mapped, "their order is the pressures'");
    // 0x219 goes quiet while 0x332 goes on every second for six minutes: the temperatures are dropped, the pressures
    // (which an API input can send too) are not
    let pack: Vec<Sample> = (1..=360).map(|s| pack_frame(t + s * 1_000)).collect();
    k.e.note_now_live(k.car, &pack[..240], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.tyres_c.iter().all(Option::is_some), "four minutes on: still the car's");
    k.e.note_now_live(k.car, &pack[240..], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.tyres_c.iter().all(Option::is_none), "six minutes on: {:?}", v.tyres_c);
    assert!(v.tyres_kpa.iter().all(Option::is_some), "the pressures stay");
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    assert_eq!(n.sample.extra.tire_temp_c, [None; 4], "the stored Now has none either");
    // one tyre with no reading (SNA) is null on its own
    k.e.note_now_live(k.car, &[tyre_frame(t + 362_000, [Some(39.0), None, Some(45.0), Some(47.0)])], Input::Smo)
        .unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!(v.tyres_c.map(|x| x.map(|x| x.value)), [Some(39.0), None, Some(45.0), Some(47.0)]);
    // pressures the Tesla API sent (it names the wheels, the car's slots may not) take their temperatures' place:
    // none is shown beside them
    let mut api = pack_frame(t + 364_000);
    api.tpms_bar = [Some(2.8), Some(2.8), Some(2.8), Some(2.8)];
    api.extra.tires_mapped = Some(true);
    k.e.note_now_live(k.car, &[api], Input::TeslaApi).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.tyres_c.iter().all(Option::is_none), "beside an API's pressures: {:?}", v.tyres_c);
}

/// The tyre sensors' batteries are sent only while the sensors are awake: each wheel keeps its last reading, at its own
/// time, through newer CAN data, pressures with no battery beside them and an API input's pressures.
#[test]
fn tyre_sensor_batteries_stay_at_their_last_reading_with_its_time() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 60_000;
    let shown = |k: &Kit| {
        now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept)
            .unwrap()
            .tyres_battery_v
            .map(|x| x.map(|x| (x.value, x.at_ms)))
    };
    let with = |t: u64, v: [Option<f64>; 4]| {
        let mut s = tyre_frame(t, [None; 4]);
        s.extra.tire_battery_v = v;
        s
    };
    k.e.note_now_live(k.car, &[tyre_frame(t, [None; 4])], Input::Smo).unwrap();
    assert_eq!(shown(&k), [None; 4], "never sent");
    k.e.note_now_live(k.car, &[with(t + 1_000, [Some(2.98), Some(3.01), Some(2.94), Some(2.9)])], Input::Smo).unwrap();
    k.e.note_now_live(k.car, &[with(t + 2_000, [Some(2.97), None, None, None])], Input::Smo).unwrap();
    let want = [Some((2.97, t + 2_000)), Some((3.01, t + 1_000)), Some((2.94, t + 1_000)), Some((2.9, t + 1_000))];
    assert_eq!(shown(&k), want, "each wheel's own");
    // the sensors fall asleep: pressures and the pack go on for more than five minutes
    let later: Vec<Sample> = (3..=420).map(|s| with(t + s * 1_000, [None; 4])).collect();
    k.e.note_now_live(k.car, &later, Input::Smo).unwrap();
    assert_eq!(shown(&k), want, "the last readings, at their times");
    let mut api = pack_frame(t + 430_000);
    api.tpms_bar = [Some(2.8); 4];
    api.extra.tires_mapped = Some(true);
    k.e.note_now_live(k.car, &[api], Input::TeslaApi).unwrap();
    assert_eq!(shown(&k), want, "beside an API's pressures too: both are by wheel");
    // an older log moves none back
    k.e.note_now_live(k.car, &[with(t + 500, [Some(2.5); 4])], Input::Smo).unwrap();
    assert_eq!(shown(&k), want);
}

/// The four tyre sensors' batteries the page shows, each with its time.
fn batteries(k: &Kit) -> [Option<(f64, u64)>; 4] {
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    v.tyres_battery_v.map(|x| x.map(|x| (x.value, x.at_ms)))
}

/// A drive's second at `t_ms` with all four sensors' batteries.
fn battery_frame(t_ms: u64, v: [f64; 4]) -> Sample {
    let mut s = tyre_frame(t_ms, [None; 4]);
    s.extra.tire_battery_v = v.map(Some);
    s
}

/// A car with SMO alone, parked since its last drive: the drive's log read after the parked one (a full rebuild that
/// starts from the Now as it was) still gives the Now the batteries, and nothing else of it changes.
#[test]
fn an_older_log_still_gives_the_tyre_sensor_batteries() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 3_600_000;
    let parked = t + 5 * 3_600_000;
    k.e.note_now_from_log(k.car, &[tyre_frame(parked, [None; 4])]).unwrap();
    let before = k.e.now_kept(k.car).unwrap().unwrap();
    let mut old = battery_frame(t, [2.98, 3.01, 2.94, 2.9]);
    old.battery_temp_c = Some(35.0);
    old.odometer_km = Some(1_000.0);
    k.e.note_now_from_log(k.car, &[old]).unwrap();
    assert_eq!(batteries(&k), [2.98, 3.01, 2.94, 2.9].map(|v| Some((v, t))));
    let mut after = k.e.now_kept(k.car).unwrap().unwrap();
    assert_eq!(after.at_ms, parked);
    after.sample.extra.tire_battery_v = [None; 4];
    assert_eq!(after, before, "nothing else moved");
    // an older drive's do not take their place, a later one's do, whatever order the logs come in
    k.e.note_now_from_log(k.car, &[battery_frame(t - 60_000, [2.5; 4])]).unwrap();
    assert_eq!(batteries(&k)[0], Some((2.98, t)));
    k.e.note_now_live(k.car, &[battery_frame(t + 60_000, [2.96; 4])], Input::Smo).unwrap();
    assert_eq!(batteries(&k), [Some((2.96, t + 60_000)); 4]);
}

/// A full rebuild's Now at the switch: the Now in use is newer (an API sent meanwhile), so it stays, and takes only the
/// tyre sensors' batteries the rebuild read; one no newer is replaced by the rebuild's.
#[test]
fn the_switch_keeps_a_newer_now_and_puts_the_rebuilt_tyre_batteries_in_it() {
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * 3_600_000;
    let rebuilt = kit();
    rebuilt.e.note_now_from_log(rebuilt.car, &[battery_frame(t, [2.98, 3.01, 2.94, 2.9])]).unwrap();
    let k = kit();
    assert_eq!(k.car, rebuilt.car);
    k.e.note_now_from_log(k.car, &[tyre_frame(t, [None; 4])]).unwrap();
    let mut api = pack_frame(t + 3_600_000);
    api.soc = Some(61.0);
    k.e.note_now_live(k.car, &[api], Input::TeslaApi).unwrap();
    // (the sensors woke on one wheel after the rebuild read its last log: newer, it stays)
    let mut woke = tyre_frame(t + 60_000, [None; 4]);
    woke.extra.tire_battery_v[3] = Some(2.97);
    k.e.note_now_live(k.car, &[woke], Input::Smo).unwrap();
    k.e.adopt_rebuilt_now(k.car, &rebuilt.e.inner.db).unwrap();
    let now = k.e.now_kept(k.car).unwrap().unwrap();
    assert_eq!((now.at_ms, now.sample.soc), (t + 3_600_000, Some(61.0)), "the newer Now stays");
    let want = [Some((2.98, t)), Some((3.01, t)), Some((2.94, t)), Some((2.97, t + 60_000))];
    assert_eq!(batteries(&k), want);
    // a Now no newer than the rebuild's is replaced whole
    let old = kit();
    old.e.note_now_from_log(old.car, &[pack_frame(t - 60_000)]).unwrap();
    old.e.adopt_rebuilt_now(old.car, &rebuilt.e.inner.db).unwrap();
    assert_eq!(old.e.now_kept(old.car).unwrap(), rebuilt.e.now_kept(rebuilt.car).unwrap());
    assert_eq!(batteries(&old), batteries(&rebuilt));
}

#[test]
fn tyre_temps_leave_with_the_pressures_they_came_with() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
    let temps = [Some(38.0), Some(41.0), Some(44.0), Some(46.0)];
    let shown = |k: &Kit| {
        now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap().tyres_c.map(|x| x.map(|x| x.value))
    };
    // all four with no reading (SNA) while the pressures go on: none is kept as current
    k.e.note_now_live(k.car, &[tyre_frame(t, temps)], Input::Smo).unwrap();
    assert_eq!(shown(&k), temps);
    k.e.note_now_live(k.car, &[tyre_frame(t + 2_000, [None; 4])], Input::Smo).unwrap();
    assert_eq!(shown(&k), [None; 4], "all four SNA");
    let n = k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap();
    assert_eq!(n.sample.extra.tire_temp_c, [None; 4], "the stored Now has none either");
    // temperatures in the car's slot order (sensors not mapped), then 0x31F's pressures in wheel order with none of
    // their own: the slots' temperatures are not put on the wheels
    let mut slots = tyre_frame(t + 4_000, temps);
    slots.extra.tires_mapped = Some(false);
    k.e.note_now_live(k.car, &[slots], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(!v.tyres_slots_mapped);
    assert_eq!(shown(&k), temps, "in the slots' order");
    k.e.note_now_live(k.car, &[tyre_frame(t + 6_000, [None; 4])], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.tyres_slots_mapped, "wheel order");
    assert_eq!(shown(&k), [None; 4], "none in the wrong order");
    // a frame without pressures (only CAN data of another message) leaves the temperatures of the last ones alone
    k.e.note_now_live(k.car, &[tyre_frame(t + 8_000, temps)], Input::Smo).unwrap();
    k.e.note_now_live(k.car, &[pack_frame(t + 10_000)], Input::Smo).unwrap();
    assert_eq!(shown(&k), temps, "a frame with no pressures changes nothing");
}

#[test]
fn setpoints_are_no_longer_hard_coded_none() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10_000;
    // a car that never sent its set points: none (and in the JSON, null)
    k.e.note_now_live(k.car, &[pack_frame(t)], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert!(v.setpoint_left_c.is_none() && v.setpoint_right_c.is_none());
    assert!(serde_json::to_value(&v).unwrap()["setpoint_left_c"].is_null());
    // LO (15) and HI (28) are the ends of the numbers the view gives; the page words them
    let mut s = pack_frame(t + 2_000);
    s.extra.setpoint_left_c = Some(15.0);
    s.extra.setpoint_right_c = Some(28.0);
    s.extra.signal_ms.insert("setpoint_left_c".into(), t + 1_500);
    s.extra.signal_ms.insert("setpoint_right_c".into(), t + 1_600);
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let (l, r) = (v.setpoint_left_c.unwrap(), v.setpoint_right_c.unwrap());
    assert_eq!((l.value, l.at_ms, r.value, r.at_ms), (15.0, t + 1_500, 28.0, t + 1_600));
    let json = serde_json::to_value(&v).unwrap();
    assert_eq!(json["setpoint_left_c"]["value"], serde_json::json!(15.0));
    assert_eq!(json["tyres_c"], serde_json::json!([null, null, null, null]), "no tyre temperature sent");
    assert_eq!(json["tyres_battery_v"], serde_json::json!([null, null, null, null]), "no tyre sensor battery sent");
}

/// The Live inputs list an API input only while it is set up for the car now ([`Engine::set_inputs_set_up`]): one
/// removed or paused (the reader leaves it out) drops out at once, however recent its last data, and one set up whose
/// car slept for a day stays, with its old time. With no word from the integrations, each input with data is listed.
#[test]
fn the_live_inputs_list_an_api_input_only_while_it_is_set_up_for_the_car() {
    use model::Inputs;
    use std::collections::HashMap;
    use std::sync::Mutex;
    let k = kit();
    let day_ago = crate::now_ms() - 86_400_000;
    // each API input sent the car's data once: the Tesla API a day ago, TeslaFi and local TeslaMate a minute ago
    let recent = crate::now_ms() - 60_000;
    let m = crate::records::CarMeta {
        api_last_ms: Some(day_ago),
        api_received_ms: Some(day_ago + 1_000),
        teslafi_last_ms: Some(recent),
        teslafi_received_ms: Some(recent + 1_000),
        tmlocal_last_ms: Some(recent),
        tmlocal_received_ms: Some(recent + 1_000),
        ..Default::default()
    };
    crate::records::put_car_meta(k.e.db(), k.car, &m).unwrap();
    let listed = |e: &Engine| -> Vec<(&'static str, Option<u64>)> {
        now_view(e, k.car, crate::query::vehicle::BuildRead::Kept)
            .unwrap()
            .inputs
            .iter()
            .map(|i| (i.input.kind, i.last_ms))
            .collect()
    };
    // no reader given (a tool, a test): every input with data
    assert_eq!(
        listed(&k.e),
        [("tesla_api", Some(day_ago)), ("teslafi_api", Some(recent)), ("teslamate_local", Some(recent))]
    );
    // all three set up: all three, the Tesla API's day-old time kept (a sleeping car's input is not dropped)
    let all = Inputs::TESLA_API.union(Inputs::TESLAFI_API).union(Inputs::TESLAMATE_LOCAL);
    let set = Arc::new(Mutex::new(HashMap::from([(k.car, all)])));
    let s2 = set.clone();
    k.e.set_inputs_set_up(Arc::new(move || Some(Arc::new(s2.lock().unwrap().clone()))));
    assert_eq!(
        listed(&k.e),
        [("tesla_api", Some(day_ago)), ("teslafi_api", Some(recent)), ("teslamate_local", Some(recent))]
    );
    // local TeslaMate removed and TeslaFi paused (the reader leaves both out): only the Tesla API, at once
    set.lock().unwrap().insert(k.car, Inputs::TESLA_API);
    k.e.inputs_set_up_changed();
    assert_eq!(listed(&k.e), [("tesla_api", Some(day_ago))]);
    // the Tesla API's account removed too (the car is in no integration): none, the history's times untouched
    set.lock().unwrap().clear();
    k.e.inputs_set_up_changed();
    assert!(listed(&k.e).is_empty(), "{:?}", listed(&k.e));
    assert_eq!(crate::records::car_meta(k.e.db(), k.car).unwrap().tmlocal_last_ms, Some(recent));
    // TeslaFi resumed: back, with its time
    set.lock().unwrap().insert(k.car, Inputs::TESLAFI_API);
    k.e.inputs_set_up_changed();
    assert_eq!(listed(&k.e), [("teslafi_api", Some(recent))]);
    // the reader can't say (the integrations are gone, as in a stop): every input with data, as before
    k.e.set_inputs_set_up(Arc::new(|| None));
    assert_eq!(listed(&k.e).len(), 3);
}

/// A change of the integrations' settings sends again the Now of a car whose Live inputs list an input no longer set
/// up, so an open Overview drops it at once.
#[test]
fn a_removed_input_sends_the_cars_now_again_without_it() {
    use model::Inputs;
    use std::collections::HashMap;
    use std::sync::Mutex;
    let k = kit();
    let recent = crate::now_ms() - 60_000;
    let m = crate::records::CarMeta { tmlocal_last_ms: Some(recent), ..Default::default() };
    crate::records::put_car_meta(k.e.db(), k.car, &m).unwrap();
    let set = Arc::new(Mutex::new(HashMap::from([(k.car, Inputs::TESLAMATE_LOCAL)])));
    let s2 = set.clone();
    k.e.set_inputs_set_up(Arc::new(move || Some(Arc::new(s2.lock().unwrap().clone()))));
    let mut rx = k.e.subscribe();
    k.e.send_now_kept(k.car);
    let kinds = |n: &super::now::NowView| n.inputs.iter().map(|i| i.input.kind).collect::<Vec<_>>();
    let first = loop {
        match rx.try_recv() {
            Ok(crate::Event::Now { now, .. }) => break now,
            Ok(_) => {}
            Err(e) => panic!("no Now sent: {e:?}"),
        }
    };
    assert_eq!(kinds(&first), ["teslamate_local"]);
    // removed: its Now goes out again, without it
    set.lock().unwrap().clear();
    k.e.inputs_set_up_changed();
    let again = loop {
        match rx.try_recv() {
            Ok(crate::Event::Now { now, .. }) => break now,
            Ok(_) => {}
            Err(e) => panic!("no Now sent again: {e:?}"),
        }
    };
    assert!(kinds(&again).is_empty(), "{:?}", kinds(&again));
    assert!(k.e.latest_nows().0.iter().all(|(_, _, n)| kinds(n).is_empty()));
}

/// A Now made with the integrations' word from before a change and sent after that change's resend (it was being made
/// as the change was told) is made and sent again: the newest Now kept never lists an input removed.
#[test]
fn a_now_made_before_a_removal_and_sent_after_it_is_sent_again() {
    use model::Inputs;
    use std::collections::HashMap;
    use std::sync::Mutex;
    let k = kit();
    let recent = crate::now_ms() - 60_000;
    let m = crate::records::CarMeta { tmlocal_last_ms: Some(recent), ..Default::default() };
    crate::records::put_car_meta(k.e.db(), k.car, &m).unwrap();
    let set = Arc::new(Mutex::new(HashMap::from([(k.car, Inputs::TESLAMATE_LOCAL)])));
    let s2 = set.clone();
    k.e.set_inputs_set_up(Arc::new(move || Some(Arc::new(s2.lock().unwrap().clone()))));
    let kinds = |n: &super::now::NowView| n.inputs.iter().map(|i| i.input.kind).collect::<Vec<_>>();
    let kept = |e: &Engine| e.latest_nows().0.into_iter().find(|(c, _, _)| *c == k.car).map(|(_, _, n)| kinds(&n));
    // the car's Now sent, and another being made, while local TeslaMate is still set up
    k.e.send_now_kept(k.car);
    let early = super::now::shown_view(&k.e, k.car).unwrap();
    assert_eq!(kinds(&early), ["teslamate_local"]);
    // removed, the change told: the car's Now sent again without it
    set.lock().unwrap().clear();
    k.e.inputs_set_up_changed();
    assert_eq!(kept(&k.e), Some(Vec::new()));
    // the Now made before goes out after it: it is kept a moment, then made and sent again
    k.e.emit(crate::Event::Now { car: k.car, now: Arc::new(early), shown_only: false, again: false, seq: 0 });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while kept(&k.e) != Some(Vec::new()) {
        assert!(std::time::Instant::now() < end, "the Now made before was not sent again: {:?}", kept(&k.e));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A change the integrations make on their own (a poller matching a vehicle to a car, or one merged away: no request
/// tells the engine) is found by the engine's watch of the reader, and the car's Now is sent again.
#[test]
fn a_change_the_integrations_make_on_their_own_sends_the_cars_now_again() {
    use model::Inputs;
    use std::collections::HashMap;
    use std::sync::Mutex;
    let k = kit();
    let day_ago = crate::now_ms() - 86_400_000;
    let m = crate::records::CarMeta { api_last_ms: Some(day_ago), ..Default::default() };
    crate::records::put_car_meta(k.e.db(), k.car, &m).unwrap();
    // the Tesla API not set up yet
    let set = Arc::new(Mutex::new(HashMap::new()));
    let s2 = set.clone();
    k.e.set_inputs_set_up(Arc::new(move || Some(Arc::new(s2.lock().unwrap().clone()))));
    k.e.send_now_kept(k.car);
    let kinds = |n: &super::now::NowView| n.inputs.iter().map(|i| (i.input.kind, i.last_ms)).collect::<Vec<_>>();
    let kept = |e: &Engine| e.latest_nows().0.into_iter().find(|(c, _, _)| *c == k.car).map(|(_, _, n)| kinds(&n));
    assert_eq!(kept(&k.e), Some(Vec::new()));
    // a poller matches its vehicle to the car (the sleeping car sends nothing new): listed, with its day-old time
    set.lock().unwrap().insert(k.car, Inputs::TESLA_API);
    let wait = |want: Vec<(&'static str, Option<u64>)>| {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(crate::set_up::WATCH_MS * 4);
        while kept(&k.e) != Some(want.clone()) {
            assert!(std::time::Instant::now() < end, "not sent again: {:?}", kept(&k.e));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    wait(vec![("tesla_api", Some(day_ago))]);
    // merged away (unmatched by the poller): gone again
    set.lock().unwrap().clear();
    wait(Vec::new());
}

/// The car's Now as stored.
fn stored(k: &Kit) -> Now {
    k.e.db().entry(k.car).unwrap().and_then(|x| x.summary.now).unwrap()
}

/// The local TeslaMate sends a value only when it changes, and each sample made of its values has them all: a range it
/// sent before SMO read a newer one does not take that one's place when its odometer changes. A range it sends later
/// does.
#[test]
fn a_value_the_local_teslamate_sent_before_smos_does_not_take_its_place() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 600_000;
    let mut tm = tmlocal::map::Car::default();
    tm.apply("rated_battery_range_km", "300", t);
    let s = tm.take(t + 500, 1_000).unwrap();
    k.e.note_now_live(k.car, &[s], Input::TeslamateLocal).unwrap();
    assert_eq!(stored(&k).sample.range_km, Some(300.0));
    let smo = Sample { t_ms: t + 120_000, range_km: Some(280.0), ..Sample::default() };
    k.e.note_now_live(k.car, &[smo], Input::Smo).unwrap();
    tm.apply("odometer", "1234.5", t + 300_000);
    let s = tm.take(t + 300_500, 1_000).unwrap();
    assert_eq!(s.range_km, Some(300.0), "the sample still has it, for the history's sums");
    k.e.note_now_live(k.car, &[s], Input::TeslamateLocal).unwrap();
    let n = stored(&k);
    assert_eq!((n.sample.range_km, n.sample.odometer_km), (Some(280.0), Some(1234.5)));
    tm.apply("rated_battery_range_km", "279", t + 400_000);
    let s = tm.take(t + 400_500, 1_000).unwrap();
    k.e.note_now_live(k.car, &[s], Input::TeslamateLocal).unwrap();
    assert_eq!(stored(&k).sample.range_km, Some(279.0));
    // nor does its own, sent again beside another value, get a new time: SMO's from in between is the newer one
    tm.apply("odometer", "1234.6", t + 500_000);
    let s = tm.take(t + 500_500, 1_000).unwrap();
    k.e.note_now_live(k.car, &[s], Input::TeslamateLocal).unwrap();
    let smo = Sample { t_ms: t + 450_000, range_km: Some(278.0), ..Sample::default() };
    k.e.note_now_live(k.car, &[smo], Input::Smo).unwrap();
    let n = stored(&k);
    assert_eq!((n.at_ms, n.sample.range_km, n.sample.odometer_km), (t + 500_000, Some(278.0), Some(1234.6)));
}

/// A battery % the broker kept that is another one than the last known (the car charged while the server was off) is a
/// reading: it takes the place of the car's old figure, and the Now is as new as it.
#[test]
fn a_brokers_kept_battery_percent_that_changed_is_a_reading() {
    let k = kit();
    let now = crate::now_ms();
    let t = now / 1_000 * 1_000 - 8 * 3_600_000;
    let smo = Sample { t_ms: t, soc: Some(80.0), odometer_km: Some(1000.0), ..Sample::default() };
    k.e.note_now_live(k.car, &[smo], Input::Smo).unwrap();
    let mut c = tmlocal::map::Car::default();
    c.know_stored(Some(80.0), None);
    c.apply_as("battery_level", "95", true, now - 1_000);
    c.apply_as("odometer", "990", true, now - 1_000);
    let s = c.take(now, 1_000).unwrap();
    k.e.note_now_live(k.car, &[s], Input::TeslamateLocal).unwrap();
    let n = stored(&k);
    assert_eq!((n.sample.soc, n.sample.odometer_km), (Some(95.0), Some(1000.0)));
    assert_eq!(n.at_ms, now / 1_000 * 1_000);
}

/// The broker's kept copies, sent at every start and at every connection made again, are no reading of a sleeping car:
/// its Now stays as old as it was and asleep. They fill in what is not known, and a value of TeslaMate's own that it
/// changed while nobody listened is taken.
#[test]
fn a_brokers_kept_copies_do_not_make_a_sleeping_car_look_just_read() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 8 * 3_600_000;
    let smo = Sample { t_ms: t, odometer_km: Some(1000.0), ..Sample::default() };
    k.e.note_now_live(k.car, &[smo], Input::Smo).unwrap();
    let tm = Sample { t_ms: t, charging: Some(false), inside_temp_c: Some(20.0), ..Sample::default() };
    k.e.note_now_live(k.car, &[tm], Input::TeslamateLocal).unwrap();
    edit_now(&k, |n| n.state = Some(model::State::Asleep));

    let mut c = tmlocal::map::Car::default();
    let now = crate::now_ms();
    for (topic, value) in [("odometer", "990"), ("inside_temp", "15"), ("outside_temp", "7"), ("state", "asleep")] {
        c.apply_as(topic, value, true, now - 1_000);
    }
    let s = c.take(now, 1_000).unwrap();
    k.e.note_now_live(k.car, &[s], Input::TeslamateLocal).unwrap();
    let n = stored(&k);
    assert_eq!((n.at_ms, n.state), (t, Some(model::State::Asleep)));
    assert_eq!(n.sample.odometer_km, Some(1000.0), "SMO's stays");
    assert_eq!((n.sample.inside_temp_c, n.sample.outside_temp_c), (Some(15.0), Some(7.0)));
    let at = crate::records::now_at(k.e.db(), k.car).unwrap();
    assert_eq!((at.get("inside_temp_c"), at.get("outside_temp_c")), (Some(&t), Some(&t)), "no newer than the Now");
}

/// An old log that comes late, of a car asleep since (its Now has an API's value, so the log is still merged): the car
/// stays asleep. One an older server left online so is asleep again after the update.
#[test]
fn an_old_log_come_late_leaves_a_sleeping_car_asleep() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 3_600_000;
    let api = Sample { t_ms: t, charging: Some(false), outside_temp_c: Some(5.0), ..Sample::default() };
    k.e.note_now_live(k.car, &[api], Input::TeslaApi).unwrap();
    edit_now(&k, |n| n.state = Some(model::State::Asleep));
    k.e.note_now_live(k.car, &[frame(t - 7_200_000, 9.0, None)], Input::Smo).unwrap();
    let n = stored(&k);
    assert_eq!((n.at_ms, n.state, n.sample.outside_temp_c), (t, Some(model::State::Asleep), Some(5.0)));
    // a newer one wakes it
    k.e.note_now_live(k.car, &[frame(t + 60_000, 9.0, None)], Input::Smo).unwrap();
    assert_eq!(stored(&k).state, Some(model::State::Online));

    // as an older server stored it: online, though the car's newest span is a sleep that goes on past the Now
    let span = model::StateSpan {
        car: k.car,
        state: model::State::Asleep,
        start_ms: t + 30_000,
        end_ms: t + 600_000,
        buses: Vec::new(),
        source: model::Source::Live,
        inputs: Default::default(),
    };
    k.e.db().upsert(k.car, &[db::StateRow { id: span.start_ms, span }]).unwrap();
    k.e.mend_now(k.car).unwrap();
    assert_eq!(stored(&k).state, Some(model::State::Asleep));
}

/// Data dated ahead of the server's clock (a logger whose clock runs ahead, an API's times read in another time zone)
/// never dates the car's Now ahead: true values that come after it are newer.
#[test]
fn data_dated_ahead_of_the_clock_does_not_hold_the_now_up() {
    let k = kit();
    let ahead = crate::now_ms() / 1_000 * 1_000 + 3 * 3_600_000;
    // an API's reading is of about now, whatever its time says
    k.e.note_now_live(k.car, &[frame(ahead, 11.0, None)], Input::TeslafiApi).unwrap();
    let n = stored(&k);
    assert!(n.at_ms <= crate::now_ms() && n.at_ms + 60_000 > crate::now_ms(), "{}", n.at_ms);
    assert_eq!(n.sample.outside_temp_c, Some(11.0));
    // a log's of a clock a few minutes ahead too; one dated hours ahead says nothing of now
    k.e.note_now_live(k.car, &[frame(crate::now_ms() / 1_000 * 1_000 + 300_000, 12.0, None)], Input::Smo).unwrap();
    assert_eq!(stored(&k).sample.outside_temp_c, Some(12.0));
    k.e.note_now_live(k.car, &[frame(ahead, 13.0, None)], Input::Smo).unwrap();
    let n = stored(&k);
    assert!(n.at_ms <= crate::now_ms());
    assert_eq!(n.sample.outside_temp_c, Some(12.0));
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    k.e.note_now_live(k.car, &[frame(crate::now_ms() / 1_000 * 1_000, 14.0, None)], Input::Smo).unwrap();
    assert_eq!(stored(&k).sample.outside_temp_c, Some(14.0));
}

const MIN: u64 = 60_000;

/// A stored state span of the car, its `buses` awake.
fn span(k: &Kit, state: model::State, start_ms: u64, end_ms: u64, buses: &[&str]) -> db::StateRow {
    let span = model::StateSpan {
        car: k.car,
        state,
        start_ms,
        end_ms,
        buses: buses.iter().map(ToString::to_string).collect(),
        source: model::Source::Live,
        inputs: model::Inputs::SMO,
    };
    db::StateRow { id: start_ms, span }
}

/// A stored drive of the car.
fn drive(k: &Kit, start_ms: u64, end_ms: u64) -> model::Drive {
    model::Drive {
        id: timeline::drive_id(k.car, start_ms),
        car: k.car,
        start_ms,
        end_ms,
        start: None,
        end: None,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km: Some(900.0),
        end_odometer_km: Some(910.0),
        distance_km: Some(10.0),
        speed_max_kmh: None,
        power_max_kw: None,
        power_min_kw: None,
        energy_used_kwh: None,
        start_soc: None,
        end_soc: None,
        start_range_km: None,
        end_range_km: None,
        outside_temp_avg_c: None,
        inside_temp_avg_c: None,
        ascent_m: None,
        descent_m: None,
        source: model::Source::Live,
        inputs: model::Inputs::SMO,
        rules_version: 0,
    }
}

/// The car's stored Now at `at_ms`: standing in P, its state `state`.
fn standing(k: &Kit, state: model::State, at_ms: u64) -> Now {
    let sample =
        Sample { t_ms: at_ms, gear: Some(model::Gear::P), speed_kmh: Some(0.0), soc: Some(60.0), ..Sample::default() };
    Now { car: k.car, at_ms, state: Some(state), sample, ..Now::default() }
}

/// The car's row in the list of cars.
fn listed(k: &Kit) -> crate::query::fleet::CarNow {
    let (q, p) = (crate::query::fleet::CarsQuery::default(), crate::query::Paging::default());
    crate::query::fleet::cars(&k.e, &[k.car], &q, &p).unwrap().items.remove(0).now
}

/// The car's state, since when, and since when it stands where it is: the Overview's, after a look that the list of
/// cars and MQTT say the same.
fn since(k: &Kit) -> (&'static str, Option<u64>, Option<u64>) {
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let l = listed(k);
    assert_eq!((l.state, l.since_ms), (v.state, v.since_ms), "the list of cars");
    assert_eq!(published_now(&k.e, k.car).unwrap().unwrap().since_ms, v.since_ms, "MQTT");
    (v.state, v.since_ms, v.here_since_ms)
}

/// A car awake without a break since before its last drive is parked since that drive ended, also with nothing of the
/// drive in memory (after a restart); a bus that wakes or goes quiet while it stands there changes nothing, however
/// many times. Once it slept and woke it is awake since then, and still stands where it did.
#[test]
fn a_parked_car_is_parked_since_its_drive_ended_and_awake_since_it_woke() {
    use model::State::{Asleep, Online};
    let k = kit();
    let t0 = crate::now_ms() / 1_000 * 1_000 - 20 * 60 * MIN;
    let ended = t0 + 60 * MIN;
    k.e.db().upsert(k.car, &[drive(&k, t0 + 30 * MIN, ended)]).unwrap();
    k.e.db().upsert(k.car, &[span(&k, Online, t0, ended + 10 * MIN, &["can0", "can1"])]).unwrap();
    k.e.db().set_now(standing(&k, Online, ended + 10 * MIN)).unwrap();
    assert_eq!(since(&k), ("parked", Some(ended), Some(ended)));
    // the chassis bus goes quiet and wakes, 12 times
    let quiet = |i: u64| if i.is_multiple_of(2) { &["can0"][..] } else { &["can0", "can1"][..] };
    let start = |i: u64| ended + (10 + 10 * i) * MIN;
    let rows: Vec<db::StateRow> = (0..12).map(|i| span(&k, Online, start(i), start(i + 1), quiet(i))).collect();
    k.e.db().upsert(k.car, &rows).unwrap();
    k.e.db().set_now(standing(&k, Online, start(12))).unwrap();
    assert_eq!(since(&k), ("parked", Some(ended), Some(ended)));
    // asleep for an hour
    let slept = start(12);
    k.e.db().upsert(k.car, &[span(&k, Asleep, slept, slept + 60 * MIN, &[])]).unwrap();
    k.e.db().set_now(standing(&k, Asleep, slept + 1)).unwrap();
    assert_eq!(since(&k), ("asleep", Some(slept), Some(ended)));
    // and awake again
    let woke = slept + 60 * MIN;
    k.e.db().upsert(k.car, &[span(&k, Online, woke, woke + 5 * MIN, &["can0"])]).unwrap();
    k.e.db().set_now(standing(&k, Online, woke + 5 * MIN)).unwrap();
    assert_eq!(since(&k), ("parked", Some(woke), Some(ended)));
}

/// Whether a car, parked since its drive ended (its odometer then 910 km), still is after a stretch of `gap` ms nothing
/// is known of: `before` SMO's second just before it, `after` the first one after it.
fn stands_after(gap: u64, before: Sample, after: (Input, Sample)) -> bool {
    use model::State::{Online, Unknown};
    let k = kit();
    let db = k.e.db();
    let ended = crate::now_ms() / 1_000 * 1_000 - 60 * MIN;
    let (quiet, again) = (ended + 10 * MIN, ended + 10 * MIN + gap);
    db.upsert(k.car, &[drive(&k, ended - 30 * MIN, ended)]).unwrap();
    let rows = [
        span(&k, Online, ended - 40 * MIN, quiet, &["can0", "can1"]),
        span(&k, Unknown, quiet, again, &[]),
        span(&k, Online, again, again + 1_000, &[]),
    ];
    db.upsert(k.car, &rows).unwrap();
    for (input, t_ms, s) in [(Input::Smo, quiet - 1_000, before), (after.0, again, after.1)] {
        db.write_points(k.car, input, t_ms, t_ms + 1_000, &[Sample { t_ms, ..s }]).unwrap();
    }
    db.set_now(standing(&k, Online, again)).unwrap();
    let (state, since_ms, here_ms) = since(&k);
    assert_eq!((state, here_ms), ("parked", Some(ended)));
    assert!(since_ms == Some(ended) || since_ms == Some(again), "{since_ms:?}");
    since_ms == Some(ended)
}

/// A parked car with a short stretch nothing is known of (a log lost or still to come, or an API's reading some seconds
/// after its newest log) is parked since its drive ended all the same, its odometer the same on both sides. One that
/// moved meanwhile, or a stretch long enough for a sleep, starts it again.
#[test]
fn a_parked_cars_since_does_not_start_again_after_a_short_gap() {
    let sleep = timeline::MIN_ASLEEP_MS;
    let at = |km: f64| Sample { odometer_km: Some(km), ..Sample::default() };
    for (gap, km, stood) in
        [(MIN, 910.0, true), (5_000, 910.1, true), (sleep, 910.0, false), (MIN, 911.0, false), (5_000, 910.5, false)]
    {
        assert_eq!(stands_after(gap, at(910.0), (Input::TeslaApi, at(km))), stood, "{gap} ms, then {km} km");
    }
}

/// A parked car sends no odometer: its place on both sides says that it stood, or the odometer its drive ended with.
/// With nothing to tell by, or a car still in D as the stretch began, it is parked since the first second after it.
#[test]
fn a_parked_car_that_sends_no_odometer_stands_by_its_place_or_its_last_drive() {
    let p = |lat: Option<f64>, km: Option<f64>| Sample {
        gear: Some(model::Gear::P),
        lat,
        lon: lat.map(|_| -30.5),
        odometer_km: km,
        ..Sample::default()
    };
    let (here, bare) = (p(Some(10.5), None), p(None, None));
    assert!(stands_after(MIN, here.clone(), (Input::Smo, here.clone())), "the same place");
    assert!(!stands_after(MIN, here, (Input::Smo, p(Some(10.51), None))), "a kilometre on");
    assert!(stands_after(5_000, bare.clone(), (Input::TeslaApi, p(None, Some(910.1)))), "as its drive ended");
    assert!(!stands_after(5_000, bare.clone(), (Input::TeslaApi, p(None, Some(911.0)))), "a kilometre more");
    assert!(!stands_after(MIN, bare.clone(), (Input::Smo, bare)), "nothing to tell by");
    let creeping = Sample { gear: Some(model::Gear::D), ..p(None, Some(910.0)) };
    assert!(!stands_after(MIN, creeping, (Input::Smo, p(None, Some(910.05)))), "it parked somewhere in it");
}

/// The car's small record says since when it was parked, and the car fell asleep since with nothing to write the
/// record again: the list of cars never gives the parked time for the sleep. Likewise a record an older version left,
/// of a car it called parked since before its last drive.
#[test]
fn the_list_of_cars_never_gives_the_since_when_of_another_state() {
    use model::State::{Asleep, Online};
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 6 * MIN;
    let meta = |since: u64| {
        let word = Some("parked".to_string());
        let m = crate::records::CarMeta { state_since_ms: Some(since), state_since_word: word, ..Default::default() };
        crate::records::put_meta(k.e.db(), k.car, &m).unwrap();
    };
    k.e.db().upsert(k.car, &[span(&k, Online, t - 90 * MIN, t, &["can0"]), span(&k, Asleep, t, t + MIN, &[])]).unwrap();
    k.e.db().set_now(standing(&k, Asleep, t)).unwrap();
    meta(t - 90 * MIN);
    assert_eq!(since(&k), ("asleep", Some(t), None));
    // awake again, after a drive the record is from before
    let k2 = kit();
    let row = span(&k2, Online, t - 90 * MIN, t, &["can0"]);
    k2.e.db().upsert(k2.car, &[row]).unwrap();
    k2.e.db().upsert(k2.car, &[drive(&k2, t - 60 * MIN, t - 30 * MIN)]).unwrap();
    k2.e.db().set_now(standing(&k2, Online, t)).unwrap();
    let (since_ms, word) = (Some(t - 90 * MIN), Some("parked".to_string()));
    let m = crate::records::CarMeta { state_since_ms: since_ms, state_since_word: word, ..Default::default() };
    crate::records::put_meta(k2.e.db(), k2.car, &m).unwrap();
    assert_eq!(since(&k2).1, Some(t - 30 * MIN));
}

/// A car whose raw state is not known, its newest span a sleep: asleep in the list of cars, its tiles and its state
/// filter, as on the Overview.
#[test]
fn the_list_of_cars_says_the_overviews_state_word() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 30 * MIN;
    k.e.db().upsert(k.car, &[span(&k, model::State::Asleep, t, t + 20 * MIN, &[])]).unwrap();
    let mut n = standing(&k, model::State::Unknown, t);
    (n.sample.gear, n.sample.speed_kmh) = (None, None);
    k.e.db().set_now(n).unwrap();
    assert_eq!(since(&k).0, "asleep");
    let s = crate::query::fleet::summary(&k.e, &[k.car]).unwrap();
    assert_eq!((s.by_state.asleep, s.by_state.unknown), (1, 0));
    let q = crate::query::fleet::CarsQuery { state: Some("asleep".into()), ..Default::default() };
    assert_eq!(crate::query::fleet::cars(&k.e, &[k.car], &q, &crate::query::Paging::default()).unwrap().items.len(), 1);
}

/// The cable's state in the list of cars is the Overview's, also of a car plugged in that does not charge.
#[test]
fn the_list_of_cars_says_the_overviews_word_of_the_cable() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 30_000;
    let mut s = Sample { gear: Some(model::Gear::P), ..frame(t, 12.0, None) };
    s.extra.plugged_in = Some(true);
    k.e.note_now_live(k.car, &[s], Input::Smo).unwrap();
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!(v.charge.plugged.map(|p| p.value), Some(true));
    assert_eq!(listed(&k).plugged, Some(true));
}

/// MQTT's state and charge are the page's word: a car whose last sign of charging ran out in its sleep is asleep and
/// charges no more, and one whose buses went quiet a minute ago is not asleep yet.
#[test]
fn mqtt_says_the_state_and_the_charge_the_page_says() {
    use model::State::{Asleep, Online};
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000;
    let mut n = standing(&k, Asleep, t - 5 * 60 * MIN);
    n.sample.charging = Some(true);
    n.sample.charge_power_kw = Some(7.0);
    n.sample.charge_kind = Some(model::ChargeKind::Ac);
    n.sample.extra.charge_status = Some("charging".into());
    k.e.db().set_now(n).unwrap();
    assert_eq!(since(&k).0, "asleep");
    let p = published_now(&k.e, k.car).unwrap().unwrap();
    assert_eq!((p.state, p.sample.charging), (Some(Asleep), Some(false)));
    assert_eq!((p.sample.charge_power_kw, p.sample.charge_kind), (None, None));
    assert_eq!(p.sample.extra.charge_status, None);
    // the page and the list of cars give the charge that ended no word and no power either
    let v = now_view(&k.e, k.car, crate::query::vehicle::BuildRead::Kept).unwrap();
    assert_eq!((v.charge.status.map(|s| s.value), v.charge.power_kw.map(|p| p.value)), (None, None));
    assert_eq!(listed(&k).charge_power_kw, None);
    // quiet for a minute: awake still
    k.e.db().set_now(standing(&k, Asleep, t - MIN)).unwrap();
    assert_eq!(since(&k).0, "parked");
    assert_eq!(published_now(&k.e, k.car).unwrap().unwrap().state, Some(Online));
}

/// The list of cars keeps what it read of a car no longer than until the next reading comes.
#[test]
fn the_list_of_cars_follows_each_new_reading() {
    let k = kit();
    let t = crate::now_ms() / 1_000 * 1_000 - 10 * MIN;
    k.e.note_now_live(k.car, &[level(t, 80.0, None)], Input::Smo).unwrap();
    assert_eq!(listed(&k).soc_pct, Some(80.0));
    assert_eq!(listed(&k).soc_pct, Some(80.0));
    k.e.note_now_live(k.car, &[level(t + MIN, 79.0, None)], Input::Smo).unwrap();
    assert_eq!(listed(&k).soc_pct, Some(79.0));
}

/// A charge that stopped sending an hour ago is not called stopped while the car's last word of it still holds, nor
/// once the car sleeps.
#[test]
fn a_charge_is_not_called_stopped_while_the_page_says_charging_nor_once_the_car_sleeps() {
    let k = kit();
    let now = crate::now_ms() / 1_000 * 1_000;
    let stopped = |state: model::State, ago: u64, to_full_min: f64| {
        let mut n = standing(&k, state, now - ago);
        n.sample.charging = Some(true);
        n.sample.extra.time_to_full_min = Some(to_full_min);
        k.e.db().set_now(n).unwrap();
        let x = k.e.db().entry(k.car).unwrap().unwrap();
        let noted = crate::query::fleet::attention_of(&k.e, &x, &crate::records::CarMeta::default(), now).unwrap();
        noted.iter().any(|a| a.code == "stopped_mid_charge")
    };
    assert!(stopped(model::State::Online, 3 * 60 * MIN, 300.0), "no data for three hours");
    assert!(!stopped(model::State::Online, 90 * MIN, 300.0), "its last word of the charge still holds");
    assert!(stopped(model::State::Online, 85 * MIN, 1.0), "it said a minute to go, long ago");
    assert!(!stopped(model::State::Asleep, 80 * MIN, 1.0), "asleep");
}

/// A fact of the car's build typed by an admin is told to every open page, as a new name is: All cars and the page
/// frame name the car's model, year and trim.
#[test]
fn a_typed_fact_of_the_car_is_told_to_the_open_pages() {
    let k = kit();
    let mut heard = k.e.subscribe();
    let mut patch = |body: serde_json::Value| {
        let version = crate::query::fleet::car(&k.e, k.car).unwrap().version;
        let mut body = body.as_object().unwrap().clone();
        body.insert("version".into(), version.into());
        crate::query::fleet::patch_car(&k.e, k.car, &body).unwrap();
        let mut told = Vec::new();
        while let Ok(ev) = heard.try_recv() {
            if let crate::Event::Fleet { change, .. } = ev {
                told.push(change);
            }
        }
        told
    };
    assert_eq!(patch(serde_json::json!({ "config": { "trim": "Long Range" } })), ["config"]);
    assert_eq!(patch(serde_json::json!({ "config": { "trim": null } })), ["config"]);
    assert_eq!(patch(serde_json::json!({ "name": "Made-up" })), ["renamed"]);
}
