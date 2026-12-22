//! The charge status word and the cable of a car with no charge status on CAN ([`super::now_view`]): not charging
//! alone is never "disconnected".

#![allow(clippy::unwrap_used)]

use super::{ChargeNow, now_view, published_now};
use crate::Engine;
use model::{CarId, Gear, Input, Sample};
use serde_json::json;

/// The Now's charge status word and whether the car is plugged in.
type Charge = (Option<&'static str>, Option<bool>);

/// As the Now page shows them; MQTT's are the same, the charge port's too.
fn charge(e: &Engine, car: CarId) -> Charge {
    let v = now_view(e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
    let port = v.flags["charge_port_open"]["value"].as_bool();
    let ChargeNow { status, plugged, .. } = v.charge;
    let shown = (status.map(|v| v.value), plugged.map(|v| v.value));
    let x = published_now(e, car).unwrap().unwrap().sample.extra;
    assert_eq!((x.charge_status.as_deref(), x.plugged_in, x.charge_port_open), (shown.0, shown.1, port));
    shown
}

/// Whether MQTT says the charge port is open.
fn port_open(e: &Engine, car: CarId) -> Option<bool> {
    published_now(e, car).unwrap().unwrap().sample.extra.charge_port_open
}

/// The car's last log at `t_ms`: its cable, charge status word and charge port.
fn can(e: &Engine, car: CarId, t_ms: u64, plugged: bool, status: &str) {
    let mut s = Sample { charging: Some(status == "charging"), ..idle(t_ms, Some(plugged)) };
    s.extra.charge_status = Some(status.into());
    s.extra.charge_port_open = Some(plugged);
    e.note_now_live(car, &[s], Input::Smo).unwrap();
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

/// The bridge went offline and the cable was put in or pulled since: the Now page and MQTT both follow the Tesla API's
/// word once it is over a minute newer than the car's last log.
#[test]
fn a_newer_word_of_the_tesla_api_goes_over_the_last_logs_cable_status_and_port() {
    let (_d, e, car) = crate::live_can::tests::kit();
    let t = lately();
    can(&e, car, t, false, "disconnected");
    assert_eq!((charge(&e, car), port_open(&e, car)), ((Some("disconnected"), Some(false)), Some(false)));
    // under a minute newer: the API's times lag, the car's own word stays
    api(&e, car, t + 30_000, "Charging");
    assert_eq!((charge(&e, car), port_open(&e, car)), ((Some("disconnected"), Some(false)), Some(false)));
    api(&e, car, t + 90_000, "Charging");
    assert_eq!((charge(&e, car), port_open(&e, car)), ((Some("charging"), Some(true)), Some(true)));

    // the other way round: charging by the last log, unplugged since
    let (_d, e, car) = crate::live_can::tests::kit();
    can(&e, car, t, true, "charging");
    assert_eq!(charge(&e, car), (Some("charging"), Some(true)));
    api(&e, car, t + 90_000, "Disconnected");
    assert_eq!(charge(&e, car), (Some("disconnected"), Some(false)));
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

/// The last log said the charge was complete with the cable in, the bridge went offline, and only TeslaFi reads the car
/// since: a car that drives is unplugged, and stays so once it parks.
#[test]
fn a_car_that_drives_since_its_last_log_is_unplugged() {
    let (_d, e, car) = crate::live_can::tests::kit();
    let t = lately();
    can(&e, car, t, true, "complete");
    assert_eq!(charge(&e, car), (Some("complete"), Some(true)));
    let drives = |at: u64| Sample { gear: Some(Gear::D), ..idle(at, None) };
    // under a minute newer: another input's times lag, the car's own word stays
    e.note_now_live(car, &[drives(t + 30_000)], Input::TeslafiApi).unwrap();
    assert_eq!(charge(&e, car), (Some("complete"), Some(true)));
    e.note_now_live(car, &[drives(t + 90_000)], Input::TeslafiApi).unwrap();
    assert_eq!(charge(&e, car), (Some("disconnected"), Some(false)));
    // parked: TeslaFi's own word of the cable
    e.note_now_live(car, &[idle(t + 100_000, Some(false))], Input::TeslafiApi).unwrap();
    assert_eq!(charge(&e, car), (Some("disconnected"), Some(false)));
}
