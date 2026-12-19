//! The charge status word and the cable of a car with no charge status on CAN ([`super::now_view`]): not charging
//! alone is never "disconnected".

#![allow(clippy::unwrap_used)]

use super::{ChargeNow, now_view};
use crate::Engine;
use model::{CarId, Gear, Input, Sample};
use serde_json::json;

/// The Now's charge status word and whether the car is plugged in.
type Charge = (Option<&'static str>, Option<bool>);

fn charge(e: &Engine, car: CarId) -> Charge {
    let ChargeNow { status, plugged, .. } = now_view(e, car, crate::query::vehicle::BuildRead::Kept).unwrap().charge;
    (status.map(|v| v.value), plugged.map(|v| v.value))
}

/// A parked car at `t_ms` that does not charge, and whether its cable is in when the input says it.
fn idle(t_ms: u64, plugged: Option<bool>) -> Sample {
    let mut s = Sample { t_ms, gear: Some(Gear::P), charging: Some(false), ..Sample::default() };
    s.extra.plugged_in = plugged;
    s
}

/// A whole second two minutes ago.
fn lately() -> u64 {
    crate::now_ms() / 1_000 * 1_000 - 120_000
}

/// The Tesla API's answer at `t_ms` with the charging state `word`, as its poller gives it to the engine.
fn api(e: &Engine, car: CarId, t_ms: u64, word: &str) {
    let answer = json!({"charge_state": {"timestamp": t_ms, "charging_state": word}});
    let r = tesla::convert::reading(&answer, t_ms);
    e.note_now_live(car, &[r.sample], Input::TeslaApi).unwrap();
    let rec = crate::records::ApiMetaRec { meta: r.meta, ..Default::default() };
    crate::records::put_api_meta(e.db(), car, Input::TeslaApi, &rec).unwrap();
}

#[test]
fn a_car_teslamate_says_is_plugged_in_and_not_charging_is_not_unplugged() {
    let (_d, e, car) = crate::live_can::tests::kit();
    let t = lately();
    e.note_now_live(car, &[idle(t, Some(true))], Input::TeslamateLocal).unwrap();
    assert_eq!(charge(&e, car), (None, Some(true)));
    e.note_now_live(car, &[idle(t + 1_000, Some(false))], Input::TeslamateLocal).unwrap();
    assert_eq!(charge(&e, car), (Some("disconnected"), Some(false)));
}

#[test]
fn a_car_that_only_says_it_does_not_charge_has_no_word_of_its_cable() {
    let (_d, e, car) = crate::live_can::tests::kit();
    let t = lately();
    e.note_now_live(car, &[idle(t, None)], Input::TeslafiApi).unwrap();
    assert_eq!(charge(&e, car), (None, None));
    // driving, it is unplugged
    let drives = Sample { gear: Some(Gear::D), ..idle(t + 1_000, None) };
    e.note_now_live(car, &[drives], Input::TeslafiApi).unwrap();
    assert_eq!(charge(&e, car), (Some("disconnected"), Some(false)));
}

#[test]
fn the_tesla_apis_own_word_of_the_charge_is_the_status() {
    let (_d, e, car) = crate::live_can::tests::kit();
    let t = lately();
    let words = [
        ("Stopped", "stopped", true),
        ("Charging", "charging", true),
        ("Complete", "complete", true),
        ("NoPower", "no_power", true),
        ("Disconnected", "disconnected", false),
    ];
    for (i, (word, status, plugged)) in words.into_iter().enumerate() {
        api(&e, car, t + i as u64 * 1_000, word);
        assert_eq!(charge(&e, car), (Some(status), Some(plugged)), "{word}");
    }
    // a word with none here tells nothing
    api(&e, car, t + 10_000, "Calibrating");
    assert_eq!(charge(&e, car), (None, None));
}

#[test]
fn the_tesla_apis_word_gives_way_to_what_another_input_says_since() {
    let (_d, e, car) = crate::live_can::tests::kit();
    let t = lately();
    // its "Charging" once the car no longer charges
    api(&e, car, t, "Charging");
    e.note_now_live(car, &[idle(t + 1_000, None)], Input::TeslafiApi).unwrap();
    assert_eq!(charge(&e, car), (None, None));
    // its "Complete" once the cable is out
    api(&e, car, t + 2_000, "Complete");
    assert_eq!(charge(&e, car), (Some("complete"), Some(true)));
    e.note_now_live(car, &[idle(t + 3_000, Some(false))], Input::TeslamateLocal).unwrap();
    assert_eq!(charge(&e, car), (Some("disconnected"), Some(false)));
}
