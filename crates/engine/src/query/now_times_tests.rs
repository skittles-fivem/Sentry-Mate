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
