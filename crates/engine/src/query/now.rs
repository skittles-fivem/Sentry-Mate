//! `/cars/{car}/now`: the car's newest values. Every value read from the car is `{ value, at_ms }` or null; the
//! snapshot's own facts (`state`, `since_ms`, `at_ms`, ...) are plain.

use super::{Address, CarRef, PlaceBrief, QResult, QueryError, car_of, charge_eta, kpa, place_ref, r};
use crate::pipeline::{OTA, OTA_ON};
use crate::{Engine, now_ms, records};
use model::{CarId, ChargeKind, Drive, Gear, Now, Sample, Source, State};
use serde::Serialize;

/// No upload for longer than this: stale.
pub const STALE_MS: u64 = 3_600_000;

/// The car's own word of service mode, the charge limit, climate and keep climate this much older than the Tesla API's
/// gives way to it.
pub const CAN_GIVES_WAY_MS: u64 = 10 * 60_000;

/// A value read from the car: `{ value, at_ms, sources: [{ kind, label }] }`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct V<T> {
    pub value: T,
    pub at_ms: u64,
    /// The input that sent it.
    pub origin: model::Origin,
}

impl<T: Serialize> Serialize for V<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("V", 3)?;
        st.serialize_field("value", &self.value)?;
        st.serialize_field("at_ms", &self.at_ms)?;
        st.serialize_field("sources", &[super::SourceRef::from(self.origin)])?;
        st.end()
    }
}

/// When a value was recorded and which input sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct At(pub u64, pub model::Origin);

/// A value of the car's newest values.
fn v<T>(x: Option<T>, at: At) -> Option<V<T>> {
    x.map(|value| V { value, at_ms: at.0, origin: at.1 })
}

/// When an API input's values beside its samples were read, and that input: the source each value taken from them
/// names (local TeslaMate's are never the Tesla API's).
pub(crate) fn api_at(meta: &tesla::ApiMeta, input: model::Input) -> At {
    At(meta.at_ms, model::Origin::from(input))
}

/// A live input with when its newest value was recorded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InputNow {
    #[serde(flatten)]
    pub input: super::SourceRef,
    /// When the input's newest value was recorded: the input's own time of it (TeslaFi's time of its poll, not when
    /// this server read it).
    pub last_ms: Option<u64>,
    /// When this server received that data (for SMO its newest log's arrival, which the Now's own `received_ms` is
    /// not once an API input read something later): beside `last_ms` it tells an input that has nothing new from one
    /// whose times are read in the wrong zone, by this server's clock.
    pub received_ms: Option<u64>,
}

pub(super) fn vf(x: Option<f64>, d: i32, at: At) -> Option<V<f64>> {
    v(r(x, d), at)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bus {
    /// `vehicle` or `chassis`.
    pub bus: &'static str,
    pub awake: bool,
    pub at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Location {
    pub lat: Option<V<f64>>,
    pub lon: Option<V<f64>>,
    pub accuracy_m: Option<V<f64>>,
    pub elevation_m: Option<V<f64>>,
    pub heading_deg: Option<V<f64>>,
    pub place: Option<PlaceBrief>,
    /// `{ short, locality, region, country_code }`; null until the spot's address is known.
    pub address: Option<Address>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ChargeNow {
    /// `disconnected`, `charging`, `complete`, `stopped` ... (null when no input says more than that the car does not
    /// charge: `plugged` then tells what is known).
    pub status: Option<V<&'static str>>,
    pub plugged: Option<V<bool>>,
    pub kind: Option<V<&'static str>>,
    pub power_kw: Option<V<f64>>,
    pub volts_v: Option<V<f64>>,
    pub amps_a: Option<V<f64>>,
    pub phases: Option<V<f64>>,
    pub pilot_a: Option<V<f64>>,
    pub limit_source: Option<V<&'static str>>,
    pub added_kwh: Option<V<f64>>,
    pub limit_pct: Option<V<f64>>,
    /// The % the charge goes to: the charge limit, or 100 while a battery health test charges.
    pub target_pct: Option<f64>,
    pub to_full_kwh: Option<V<f64>>,
    /// Where `to_full_kwh` comes from: `can` (the pack's own figure) or `limit` (the % still to go of the usable pack).
    pub to_full_kwh_basis: Option<&'static str>,
    pub to_full_min: Option<V<f64>>,
    /// Where `to_full_min` comes from: `car` (its own estimate), `learned` (this car's own charge curve) or `power`
    /// (the power now held to the end).
    pub to_full_basis: Option<&'static str>,
    pub finish_ms: Option<u64>,
    pub charge_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DriveNow {
    pub drive_id: String,
    pub start_ms: u64,
    pub distance_km: Option<f64>,
    pub energy_kwh: Option<f64>,
    /// The history has no row of it yet: `drive_id` is the id its row gets (from where it starts), and no page or
    /// track is there to read until it has.
    pub provisional: bool,
}

/// The voltage of every brick of the pack and its coolest and warmest temperature sensor ([`NowView::bricks`]).
/// CAN only (0x401, 0x332); the pack gives no temperature per brick.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BricksView {
    /// When the car last sent anything of its bricks (also when every value below is out of date).
    pub at_ms: u64,
    /// The highest brick number the car ever sent a reading for: the pack's size as far as it is known.
    pub count: u16,
    /// Each brick's voltage, V, brick 1 first (`count` of them): null for a brick the car has not sent, says it has
    /// no reading of (SNA), or whose reading is more than [`model::CAN_READING_STALE_MS`] older than the car's newest
    /// CAN data.
    pub v: Vec<Option<f64>>,
    /// The pack's coolest and warmest temperature sensor, °C (null: not sent, no reading or out of date).
    pub coolest_c: Option<BrickTempView>,
    pub warmest_c: Option<BrickTempView>,
}

/// A temperature sensor of the pack: `{ value, at_ms, sensor }`, the sensor's number as the car sends it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BrickTempView {
    pub value: f64,
    pub at_ms: u64,
    pub sensor: Option<u8>,
}

/// The car's bricks as the API gives them. A value is the car's current one while it is no more than
/// [`model::CAN_READING_STALE_MS`] older than the car's newest CAN data (`smo_last`), as the CAN-only readings are
/// (the pipeline clears one as newer CAN data comes; this covers a Now kept from before); a raw 0 is no reading.
/// `None` for a car that never sent a brick's voltage.
fn bricks_view(b: Option<&model::PackBricks>, smo_last: Option<u64>) -> Option<BricksView> {
    let b = b.filter(|b| b.count > 0)?;
    let current = |t: u64| smo_last.is_none_or(|l| t.saturating_add(model::CAN_READING_STALE_MS) >= l);
    let v = (0..usize::from(b.count))
        .map(|i| match b.v.get(i).copied().flatten() {
            Some((raw, t)) if raw > 0 && current(t) => Some(f64::from(raw) / 10_000.0),
            _ => None,
        })
        .collect();
    let temp = |t: Option<model::BrickTemp>| {
        let t = t?;
        let value = r(t.c.filter(|_| current(t.at_ms)), 1)?;
        Some(BrickTempView { value, at_ms: t.at_ms, sensor: t.sensor })
    };
    Some(BricksView {
        at_ms: b.newest_ms().unwrap_or(0),
        count: b.count,
        v,
        coolest_c: temp(b.temp_min),
        warmest_c: temp(b.temp_max),
    })
}

/// The cells of a 16 V lithium low-voltage battery ([`NowView::lv_cells`]). All or nothing: the object is there only for
/// a car and a moment at which its messages agree that it has one ([`timeline::lv_cells`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LvCellsView {
    /// When the cells were sent.
    pub at_ms: u64,
    /// The car's live stream gave them and they still hold; else an uploaded log's, or the stream's last word.
    pub live: bool,
    /// Cell 1 first, V, all from one frame.
    pub v: [f64; 4],
    /// Highest minus lowest, V: the median of the last cell frames, as it jumps with the load.
    pub imbalance_v: f64,
    pub temp_c: Option<f64>,
    /// The voltage the car aims at.
    pub target_v: Option<f64>,
}

/// The only set whose cars send them.
const LV_CELLS_SET: dbc::Profile = dbc::Profile::Tesla3Y;

/// Whether cells sent at `at_ms` are no longer the car's current ones: the rule of the CAN-only readings.
fn lv_old(at_ms: u64, newest_can_ms: Option<u64>) -> bool {
    newest_can_ms.is_some_and(|l| at_ms.saturating_add(model::CAN_READING_STALE_MS) < l)
}

/// The newest word on the car's low-voltage cells among its thermal readings, and its time: none in it, the car has no
/// such battery, or its messages did not agree.
fn lv_word(t: &model::Thermal, live: bool) -> Option<(Option<LvCellsView>, u64)> {
    let [a, b, c, d, imbalance, temp, target] = timeline::lv_cells::LV_NAMES;
    let at_ms = t.word(a)?.1;
    // (they are written together: one of another time is no part of this word)
    let of = |name: &str| t.get(name).filter(|(_, at)| *at == at_ms).map(|(v, _)| v);
    let view = || {
        Some(LvCellsView {
            at_ms,
            live,
            v: [of(a)?, of(b)?, of(c)?, of(d)?],
            imbalance_v: of(imbalance)?,
            temp_c: of(temp),
            target_v: of(target),
        })
    };
    Some((view(), at_ms))
}

/// SMO's newest value in a stored Now (the car's newest CAN data), from the times its values were recorded (`times`)
/// and the API inputs that sent some of them (`from`).
pub(crate) fn newest_can_ms(
    n: Option<&model::Now>,
    times: &std::collections::BTreeMap<String, u64>,
    from: &std::collections::BTreeMap<String, model::Input>,
) -> Option<u64> {
    times
        .iter()
        .filter(|(f, _)| !from.contains_key(f.as_str()))
        .map(|(_, t)| *t)
        .max()
        .or_else(|| n.filter(|_| times.is_empty()).map(|n| n.at_ms))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Software {
    pub version: Option<String>,
    pub version_source: Option<&'static str>,
    pub version_since_ms: Option<u64>,
    pub changed_since_ms: Option<u64>,
}

/// The whole Now of a car.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct NowView {
    pub car: CarRef,
    pub time_zone: String,
    /// `driving`, `charging`, `parked`, `asleep` or `unknown`.
    pub state: &'static str,
    pub since_ms: Option<u64>,
    /// Since when the car stands where it is ([`StateNow::here_since_ms`]): when its newest drive ended.
    pub here_since_ms: Option<u64>,
    /// The newest sample.
    pub at_ms: Option<u64>,
    /// With no sample at all: what the newest imported drive and charge say ([`super::last_known`]). None of it is in
    /// the values below.
    pub last_known: Option<super::last_known::LastKnown>,
    /// When the log it came in was worked on.
    pub received_ms: Option<u64>,
    /// When the car's newest log arrived ([`smo_received_of`]): `received_ms` is an API input's newest reading too.
    pub smo_received_ms: Option<u64>,
    pub delay_s: Option<f64>,
    pub stale: bool,
    /// The live inputs these values came from, with each one's newest value.
    pub inputs: Vec<InputNow>,
    /// Which word of the integrations [`NowView::inputs`] was made with (the engine's count of their changes told,
    /// [`crate::Engine::set_inputs_set_up`]): a Now made before a change and sent after it is made and sent again.
    #[serde(skip)]
    pub(crate) set_up_epoch: u64,
    pub buses: Vec<Bus>,
    pub driving: bool,
    pub gear: Option<V<&'static str>>,
    pub speed_kph: Option<V<f64>>,
    pub power_kw: Option<V<f64>>,
    pub soc_pct: Option<V<f64>>,
    pub soc_bms_pct: Option<V<f64>>,
    pub usable_soc_pct: Option<V<f64>>,
    pub range_km: Option<V<f64>>,
    pub ideal_range_km: Option<V<f64>>,
    pub est_range_km: Option<V<f64>>,
    pub est_basis: Option<&'static str>,
    /// The car's own range estimate (`est_battery_range`) as an API input reads it: the Tesla API's while its
    /// reading is current, else local TeslaMate's; `sources` names the one.
    pub car_est_range_km: Option<V<f64>>,
    pub energy_remaining_kwh: Option<V<f64>>,
    pub odometer_km: Option<V<f64>>,
    pub outside_c: Option<V<f64>>,
    pub cabin_c: Option<V<f64>>,
    pub battery_c: Option<V<f64>>,
    /// The coolant at the battery's inlet (CAN only: no API input sends it), °C, last known with its time.
    pub battery_inlet_c: Option<V<f64>>,
    /// The values below are CAN's alone (no API input sends them), each last known with its own time.
    /// The coolant at the powertrain's inlet, °C.
    pub powertrain_inlet_c: Option<V<f64>>,
    /// Each drive unit's power, kW (positive driving).
    pub rear_motor_kw: Option<V<f64>>,
    pub front_motor_kw: Option<V<f64>>,
    /// Each drive unit's stator end winding temperature, °C.
    pub rear_motor_c: Option<V<f64>>,
    pub front_motor_c: Option<V<f64>>,
    /// Each drive unit's rotor magnet temperature estimate and its inverter's IGBT junction temperature, °C.
    pub rear_magnet_c: Option<V<f64>>,
    pub front_magnet_c: Option<V<f64>>,
    pub rear_inverter_c: Option<V<f64>>,
    pub front_inverter_c: Option<V<f64>>,
    /// The charge port's three pin temperatures, °C (sent while charging or with the port door open).
    pub charge_pin1_c: Option<V<f64>>,
    pub charge_pin2_c: Option<V<f64>>,
    pub charge_pin3_c: Option<V<f64>>,
    /// The 12 V system: the DC-DC converter's output current (A) and bus voltage (V), the 12 V battery's current (A, positive charging it).
    pub lv_dcdc_a: Option<V<f64>>,
    pub lv_dcdc_v: Option<V<f64>>,
    pub lv_battery_a: Option<V<f64>>,
    /// The cruise / Autopilot set speed and the speed limit the car knows, km/h.
    pub set_speed_kph: Option<V<f64>>,
    pub speed_limit_kph: Option<V<f64>>,
    /// The voltage of every brick of the pack with its coolest and warmest temperature sensor (CAN only), the
    /// newest value of each; null for a car that never sent them.
    pub bricks: Option<BricksView>,
    /// The climate set point of each side, °C (CAN only, 0x2F3): 15 is the car's "LO", 28 its "HI".
    pub setpoint_left_c: Option<V<f64>>,
    pub setpoint_right_c: Option<V<f64>>,
    pub lv_v: Option<V<f64>>,
    /// The cells of a 16 V lithium 12 V battery; null for a car without one and while its messages do not agree.
    pub lv_cells: Option<LvCellsView>,
    /// The high-voltage pack's voltage (V) and current (A), from the BMS on the CAN bus. The current is positive
    /// into the pack (charging, regenerating) and negative out of it (driving, the car running), the other way
    /// round from the samples' `battery_current_a`.
    pub pack_v: Option<V<f64>>,
    pub pack_a: Option<V<f64>>,
    pub location: Option<Location>,
    /// Front left, front right, rear left, rear right when `tyres_slots_mapped` (every input now); else the order an
    /// older server kept them in.
    pub tyres_kpa: [Option<V<f64>>; 4],
    pub tyres_slots_mapped: bool,
    /// The four tyres' temperatures, °C, in the order of `tyres_kpa` (so `tyres_slots_mapped` says which wheel each
    /// is). CAN only (0x219), so only while the pressures shown are SMO's own; each is null when the car sent no
    /// reading, or its reading is more than 5 minutes older than the car's newest CAN data.
    pub tyres_c: [Option<V<f64>>; 4],
    /// The four tyre sensors' own batteries, V: always front left, front right, rear left, rear right. CAN only
    /// (0x219), sent while the sensors are awake (mostly while driving), so each is its wheel's last reading with its
    /// own time, however old; null when the car never sent one.
    pub tyres_battery_v: [Option<V<f64>>; 4],
    /// The recommended (cold) pressure, front axle, and the rear's: typed, else the car's (CAN), else the door
    /// placard's for the car's wheel size (`tyre_recommended_source`).
    pub tyre_recommended_kpa: Option<Recommended>,
    pub tyre_recommended_rear_kpa: Option<Recommended>,
    /// `owner`, `can` or `placard`.
    pub tyre_recommended_source: Option<&'static str>,
    /// The wheel size the placard's pressures are for (placard only).
    pub tyre_recommended_wheel_in: Option<u8>,
    /// Where that wheel size comes from (placard only): `owner`, `can`, `vin`, `tesla_api` or `teslamate`.
    pub tyre_recommended_wheel_from: Option<&'static str>,
    /// That wheel size is a guess (not typed, not the car's own wheel setting): the owner may set it (placard only).
    pub tyre_recommended_wheel_guess: Option<bool>,
    /// A tyre more than 10 % under its recommended pressure (each against the lower axle's while the slots are not
    /// mapped).
    pub tyre_low: Option<V<bool>>,
    pub flags: serde_json::Value,
    pub charge: ChargeNow,
    pub drive: Option<DriveNow>,
    pub awake_reasons: Vec<&'static str>,
    pub software: Software,
    /// The values no CAN message carries, from the API inputs ([`off_can_now`]).
    pub off_can: OffCanView,
    /// The car's live stream as the Overview shows it ([`shown_view`]): null unless the car's Now is shown over it
    /// (opted in) and it has sent a frame in the last 10 minutes, or it is not opted in and its stream still sends
    /// (`hidden`, none of its values over the Now: [`hidden_over`]).
    pub live: Option<LiveState>,
    /// What the charge figures were worked out from, so the live stream's values can be put over this Now by the same
    /// rules ([`with_live`]). Not part of the answer.
    #[serde(skip)]
    pub live_basis: LiveBasis,
}

/// The car's live stream on the Overview ([`shown_view`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveState {
    /// `live` while its values are over the Now (a frame arrived in the last [`crate::Options::live_now_fresh_ms`]),
    /// `stopped` once none has (the Now's own values shown, each with its own source and age); `hidden` while the
    /// car's stream sends but its Overview switch is off ([`hidden_over`]: none of its values over the Now).
    pub state: &'static str,
    /// The newest frame's own time, and when it arrived here (ms).
    pub last_frame_ms: u64,
    pub arrived_ms: u64,
    /// How long ago it arrived (s).
    pub age_s: u64,
    /// The Overview gets the live values at most this often while frames change them (ms), and the same in whole
    /// seconds, at least 1 (older pages read it).
    pub every_ms: u64,
    pub every_s: u64,
}

/// What [`now_view`] worked the charge figures out from (all but the values the live stream brings anew).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LiveBasis {
    /// The Now's own sample.
    s: Sample,
    limit: Option<V<f64>>,
    newest_limit: Option<V<f64>>,
    soc_at: u64,
    time_at: Option<At>,
    to_go_at: Option<At>,
    api_added: Option<V<f64>>,
    api_min: Option<V<f64>>,
    /// The charge row of the charge under way, when the history has one.
    current: Option<model::Charge>,
    /// The Now's flags as values ([`NowView::flags`] is made of them: [`flags_json`]).
    flags: FlagVals,
    /// The Tesla API's newest reading while it is current: what keeps the car awake where the car does not say
    /// ([`wake_reasons`]).
    api: Option<tesla::ApiMeta>,
    /// Since when an input says that an update installs, while one does.
    installs_since: Option<u64>,
    /// The car's consumption of the last 30 days, Wh/km: Sentry Mate's range estimate from the live energy left.
    wh_km: Option<f64>,
    /// The odometer where the drive under way started: the drive's distance from the live odometer.
    drive_odometer_km: Option<f64>,
    /// When the car last said anything of its low-voltage cells ([`NowView::lv_cells`]), also that it has none.
    lv_at_ms: Option<u64>,
}

impl LiveBasis {
    /// The charge under way.
    pub fn charge(&self) -> Option<model::ChargeId> {
        self.current.as_ref().map(|c| c.id)
    }
}

/// [`NowView::flags`] as values, before they are written as JSON ([`flags_json`]): the live stream's go over them.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct FlagVals {
    sentry: Option<V<bool>>,
    service_mode: Option<V<bool>>,
    /// As its input gave it: shown by [`flags_json`]'s rule.
    service_mode_plus: Option<V<bool>>,
    user_present: Option<V<bool>>,
    keep_climate: Option<V<String>>,
    climate: Option<V<&'static str>>,
    battery_preconditioning: Option<V<bool>>,
    keep_warm: Option<V<bool>>,
    battery_health_test: serde_json::Value,
    accessory_power: Option<V<bool>>,
    power_state: Option<V<String>>,
    parking_brake: Option<V<bool>>,
    tow_mode: Option<V<bool>>,
    trailer: Option<V<String>>,
    lights: Option<V<bool>>,
    turn_left: Option<V<bool>>,
    turn_right: Option<V<bool>>,
    /// Front left, front right, rear left, rear right.
    doors: [Option<V<bool>>; 4],
    trunk: Option<V<bool>>,
    frunk: Option<V<bool>>,
    charge_port_open: Option<V<bool>>,
    display_on: Option<V<bool>>,
}

/// The Now's `flags` object.
fn flags_json(f: &FlagVals) -> serde_json::Value {
    let [fl, fr, rl, rr] = &f.doors;
    serde_json::json!({
        "sentry": f.sentry,
        "sentry_event_guess": sentry_event_guess(f.sentry, f.display_on, f.user_present, f.keep_climate.as_ref()),
        "service_mode": f.service_mode,
        "service_mode_plus": plus_beside(f.service_mode_plus, f.service_mode),
        "user_present": f.user_present,
        "keep_climate": f.keep_climate,
        "climate": f.climate,
        "battery_preconditioning": f.battery_preconditioning,
        "keep_warm": f.keep_warm,
        "battery_health_test": f.battery_health_test,
        "accessory_power": f.accessory_power,
        // (the car powered or not, whatever the keep accessory power setting above: CAN only)
        "power_state": f.power_state,
        "parking_brake": f.parking_brake,
        // the car's Tow mode, and a trailer's wiring plugged in or not (CAN only)
        "tow_mode": f.tow_mode,
        "trailer": f.trailer,
        // the outside lights, and the turn signals (both: the hazard lights), CAN only
        "lights": f.lights,
        "turn_left": f.turn_left,
        "turn_right": f.turn_right,
        "reduced_range": null,
        "doors": { "fl": fl, "fr": fr, "rl": rl, "rr": rr },
        "trunk": f.trunk, "frunk": f.frunk,
        "charge_port_open": f.charge_port_open,
        "display_on": f.display_on,
    })
}

/// Service Mode Plus as it is shown beside service mode: the two may be of different inputs or times, so never on
/// beside a service mode that is off.
fn plus_beside(plus: Option<V<bool>>, service: Option<V<bool>>) -> Option<V<bool>> {
    plus.filter(|p| !p.value || service.is_none_or(|s| s.value))
}

/// The climate word of the flags: `precondition`, `on` or `off`.
fn climate_word(on: bool, pre: Option<bool>) -> &'static str {
    match (on, pre) {
        (true, Some(true)) => "precondition",
        (true, _) => "on",
        (false, _) => "off",
    }
}

/// A value from an API input: `{ value, at_ms, sources: [{ kind, label }], stale }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SV<T> {
    pub value: T,
    pub at_ms: u64,
    pub sources: [super::SourceRef; 1],
    /// Older than its age limit ([`model::off_can::max_age_ms`]).
    pub stale: bool,
}

fn sv<T>(x: &Option<model::Sourced<T>>) -> Option<SV<T>>
where
    T: Clone,
{
    x.as_ref().map(|s| SV {
        value: s.value.clone(),
        at_ms: s.at_ms,
        sources: [model::Origin::from(s.input).into()],
        stale: s.stale,
    })
}

fn svf(x: &Option<model::Sourced<f64>>, d: i32) -> Option<SV<f64>> {
    sv(x).and_then(|s| Some(SV { value: r(Some(s.value), d)?, ..s }))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WindowsView {
    pub driver_front: Option<SV<bool>>,
    pub passenger_front: Option<SV<bool>>,
    pub driver_rear: Option<SV<bool>>,
    pub passenger_rear: Option<SV<bool>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RouteView {
    pub destination: Option<SV<String>>,
    pub km: Option<SV<f64>>,
    pub minutes: Option<SV<f64>>,
    pub traffic_min: Option<SV<f64>>,
}

/// [`NowView::off_can`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OffCanView {
    pub version: Option<SV<String>>,
    pub update_available: Option<SV<bool>>,
    pub update_version: Option<SV<String>>,
    pub update_download_pct: Option<SV<f64>>,
    /// An update installs, by any input ([`model::off_can::installing`]).
    pub update_installing: Option<SV<bool>>,
    /// An update that waited and went without installing in the last 7 days ([`super::offers`]).
    pub update_gone: Option<super::offers::UpdateGone>,
    pub locked: Option<SV<bool>>,
    pub windows_open: Option<SV<bool>>,
    pub windows: WindowsView,
    pub sunroof_state: Option<SV<String>>,
    pub sunroof_pct: Option<SV<f64>>,
    pub scheduled_charge_start_ms: Option<SV<u64>>,
    pub scheduled_departure_ms: Option<SV<u64>>,
    pub route: RouteView,
}

impl From<&model::OffCanNow> for OffCanView {
    fn from(o: &model::OffCanNow) -> OffCanView {
        let [fd, fp, rd, rp] = &o.windows;
        OffCanView {
            version: sv(&o.version),
            update_available: sv(&o.update_available),
            update_version: sv(&o.update_version),
            update_download_pct: svf(&o.update_download_pct, 0),
            update_installing: sv(&o.update_installing),
            update_gone: None,
            locked: sv(&o.locked),
            windows_open: sv(&o.windows_open),
            windows: WindowsView {
                driver_front: sv(fd),
                passenger_front: sv(fp),
                driver_rear: sv(rd),
                passenger_rear: sv(rp),
            },
            sunroof_state: sv(&o.sunroof_state),
            sunroof_pct: svf(&o.sunroof_pct, 0),
            scheduled_charge_start_ms: sv(&o.scheduled_charge_start_ms),
            scheduled_departure_ms: sv(&o.scheduled_departure_ms),
            route: RouteView {
                destination: sv(&o.route_destination),
                km: svf(&o.route_km, 1),
                minutes: svf(&o.route_min, 0),
                traffic_min: svf(&o.route_traffic_min, 0),
            },
        }
    }
}

/// A recommended tyre pressure: `{ value, at_ms, sources }`, as a value read from the car when the car sent it;
/// typed or the door placard's: `at_ms` null and `sources` empty.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommended {
    pub value: f64,
    pub at_ms: Option<u64>,
    pub sources: Vec<super::SourceRef>,
}

/// A Now's tyres judged against the car's recommended pressures (kPa).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TyresJudged {
    pub kpa: [Option<f64>; 4],
    /// The pressures are in wheel order (front left, front right, rear left, rear right).
    pub mapped: bool,
    pub recommended: super::fleet::TyreRecommended,
    /// The pressure each tyre is judged against: its axle's when mapped, else the lower of the two.
    pub against: [Option<f64>; 4],
    pub lows: [Option<bool>; 4],
    pub low: Option<bool>,
}

impl TyresJudged {
    /// The low tyre furthest under its pressure.
    pub fn lowest_low(&self) -> Option<usize> {
        let share = |i: usize| self.kpa[i].zip(self.against[i]).map_or(f64::INFINITY, |(p, r)| p / r);
        (0..4).filter(|&i| self.lows[i] == Some(true)).min_by(|&a, &b| share(a).total_cmp(&share(b)))
    }
}

/// The tyres of a Now's sample judged against the car's recommended pressures (typed, else the car's, else the door
/// placard's); `None` when none is known. The pressures are taken as in wheel order only when the input said so
/// (`extra.tires_mapped`): a Now kept before it was noted is not mapped. The placard's are for the car's build read as
/// `read` says ([`BuildRead::Kept`] for the lists over the cars: nothing decoded or written; these only judge, so a
/// sample with no tyre pressure is `None` at once there, no build read). A car's Now shows the recommended pressures
/// whether or not a tyre is read ([`tyres_shown`]).
///
/// [`BuildRead::Kept`]: super::vehicle::BuildRead::Kept
pub(crate) fn tyres_judged(
    e: &Engine,
    car: CarId,
    s: &Sample,
    read: super::vehicle::BuildRead,
) -> QResult<Option<TyresJudged>> {
    tyres_judged_by(s, read, |can| super::fleet::tyre_recommended(e, car, can, read))
}

/// [`tyres_judged`] with the car's recommended pressures from `recommended` (given what the car sends, kPa: front
/// and rear), asked only when a tyre is judged (a list's: of the records it read of the car already).
pub(crate) fn tyres_judged_by(
    s: &Sample,
    read: super::vehicle::BuildRead,
    recommended: impl FnOnce([Option<f64>; 2]) -> QResult<Option<super::fleet::TyreRecommended>>,
) -> QResult<Option<TyresJudged>> {
    if read == super::vehicle::BuildRead::Kept && s.tpms_bar.iter().all(Option::is_none) {
        return Ok(None);
    }
    tyres_shown_by(s, recommended)
}

/// [`tyres_judged`] as a car's Now shows it: the recommended pressures whether or not a tyre is read, the placard's
/// for the car's build read as `read` says (the Now sent and `/now`: [`BuildRead::Kept`], nothing decoded or written;
/// the build is brought up to date after a lane run that changed a day, [`crate::Engine::build_fresh_soon`]).
///
/// [`BuildRead::Kept`]: super::vehicle::BuildRead::Kept
fn tyres_shown(e: &Engine, car: CarId, s: &Sample, read: super::vehicle::BuildRead) -> QResult<Option<TyresJudged>> {
    tyres_shown_by(s, |can| super::fleet::tyre_recommended(e, car, can, read))
}

/// [`tyres_shown`] with the car's recommended pressures from `recommended` ([`tyres_judged_by`]'s): no early exit.
fn tyres_shown_by(
    s: &Sample,
    recommended: impl FnOnce([Option<f64>; 2]) -> QResult<Option<super::fleet::TyreRecommended>>,
) -> QResult<Option<TyresJudged>> {
    let can = [s.extra.tire_recommended_front_bar, s.extra.tire_recommended_rear_bar].map(kpa);
    let Some(rec) = recommended(can)? else { return Ok(None) };
    let kpa = s.tpms_bar.map(kpa);
    let mapped = s.extra.tires_mapped == Some(true);
    let recommended = [Some(rec.front_kpa), Some(rec.rear_kpa)];
    Ok(Some(TyresJudged {
        kpa,
        mapped,
        recommended: rec,
        against: model::tyre_against(recommended, mapped),
        lows: model::tyre_lows(&kpa, recommended, mapped),
        low: model::tyre_low(&kpa, recommended, mapped),
    }))
}

/// The newest sample shows the car charging: the car says so (or an API input does), or power goes into the pack.
/// While it AC charges the vehicle and chassis buses may be asleep, so this wins over the car being asleep, for as
/// long as the timeline takes that word to hold ([`quiet_charging_word`]).
fn charging_shown(n: &Now) -> bool {
    n.sample.charging == Some(true) || n.sample.charge_power_kw.is_some_and(|p| p > 0.0)
}

/// The word of a car whose buses went quiet after its newest sample `n` showed it charging: charging while that
/// sign holds ([`timeline::charge_carry_ms`]), then asleep, as the timeline has it once rebuilt.
fn quiet_charging_word(n: &Now, now_ms: u64) -> &'static str {
    if now_ms.saturating_sub(n.at_ms) < timeline::charge_carry_ms(&n.sample) { "charging" } else { "asleep" }
}

/// Whether a Now shows the car driving ([`model::Now::drives`]): a Now stored before that rule, in P or charging with
/// no gear out of P, that its speed alone made driving, is not driving.
fn drives_now(n: &Now) -> bool {
    n.drives()
}

/// The state word of a Now: driving, charging, parked, asleep or unknown.
pub fn state_word(n: Option<&Now>) -> &'static str {
    state_word_at(n, now_ms())
}

/// [`state_word`] at `now_ms`. The car is asleep only when its buses have been quiet for [`timeline::MIN_ASLEEP_MS`]
/// (since the newest sample) with no sign of charging: a quiet minute is no sleep, and a charging car is charging
/// whatever its buses do, until that sign runs out.
pub(crate) fn state_word_at(n: Option<&Now>, now_ms: u64) -> &'static str {
    let Some(n) = n else { return "unknown" };
    if drives_now(n) {
        return "driving";
    }
    // no state span says so (the newest span is a sliver of unknown), but the newest sample shows the car standing
    // still: it is parked (online), or charging when it says so (a car that charges stands still, also where an API
    // input alone tells, with no gear)
    let still = n.sample.gear == Some(Gear::P) || n.sample.speed_kmh == Some(0.0) || n.sample.charging == Some(true);
    match n.state {
        Some(State::Asleep) if charging_shown(n) => quiet_charging_word(n, now_ms),
        Some(State::Asleep) if now_ms.saturating_sub(n.at_ms) < timeline::MIN_ASLEEP_MS => "parked",
        Some(State::Asleep) => "asleep",
        Some(State::Unknown) | None if !still => "unknown",
        _ if n.sample.charging == Some(true) => "charging",
        _ => "parked",
    }
}

/// The state word of a Now, with the car's newest state spans (newest first): as [`state_word`], but an unknown
/// state after a log that closed quiet (an asleep span with no frames after the newest sample) is asleep, and a car
/// that showed charging as its buses went quiet (the newest span asleep, or online with no bus awake after the newest
/// sample) is charging only while that sign holds.
pub(crate) fn state_word_with(n: Option<&Now>, spans: &[model::StateSpan]) -> &'static str {
    state_word_with_at(n, spans, now_ms())
}

fn state_word_with_at(n: Option<&Now>, spans: &[model::StateSpan], now_ms: u64) -> &'static str {
    let word = state_word_at(n, now_ms);
    let Some(n) = n.filter(|n| !drives_now(n)) else { return word };
    // the newest span that is not unknown, when it goes on past the newest sample
    let newest = spans.iter().find(|s| s.state != State::Unknown).filter(|s| s.end_ms >= n.at_ms);
    // the buses went quiet after the newest sample: asleep, or the online stretch of a quiet gap (no bus awake, from
    // SMO's logs alone)
    let quiet = n.state == Some(State::Asleep)
        || newest.is_some_and(|s| {
            s.state == State::Asleep
                || (s.state == State::Online
                    && s.buses.is_empty()
                    && s.inputs.without_smo() == model::Inputs::NONE
                    && s.start_ms >= n.at_ms)
        });
    if quiet && charging_shown(n) {
        return quiet_charging_word(n, now_ms);
    }
    let slept = matches!(n.state, Some(State::Unknown) | None) && newest.is_some_and(|s| s.state == State::Asleep);
    // (asleep as in [`state_word_at`]: not before the buses were quiet long enough)
    if slept && now_ms.saturating_sub(n.at_ms) >= timeline::MIN_ASLEEP_MS { "asleep" } else { word }
}

/// When the car's state word next changes with no new data (after `now_ms`): the quiet buses become a sleep
/// ([`timeline::MIN_ASLEEP_MS`] after the newest sample), or the last sign of charging runs out
/// ([`timeline::charge_carry_ms`]). `None`: it does not. A sleeping car sends nothing, so the engine sends the car's
/// Now once more then.
pub(crate) fn state_changes_at(n: Option<&Now>, spans: &[model::StateSpan], now_ms: u64) -> Option<u64> {
    let first = n?;
    let word = state_word_with_at(n, spans, now_ms);
    let mut at = [
        first.at_ms.saturating_add(timeline::MIN_ASLEEP_MS),
        first.at_ms.saturating_add(timeline::charge_carry_ms(&first.sample)),
    ];
    at.sort_unstable();
    at.into_iter().filter(|&t| t > now_ms).find(|&t| state_word_with_at(n, spans, t) != word)
}

/// The marks of age turn at most this long (ms) after their time, each car's at a second of the minute of its own: a
/// car whose data comes every second does not time a send anew for each, and cars whose data stopped together are not
/// all sent in one moment.
const MARK_STEP_MS: u64 = 60_000;

/// When one of the marks of age of the car's Now next turns with no new data (after `now_ms`): its data becomes
/// `stale` ([`STALE_MS`] after the newest arrived), or a value no CAN message carries passes its age limit
/// ([`model::off_can::max_age_ms`]), or a schedule time passes (it is none then), or its newest log's data
/// (`newest_ms`) is a day old and the car no longer `healthy` for MQTT, within [`MARK_STEP_MS`] after that. `None`:
/// none does.
fn marks_change_at(
    received_ms: Option<u64>,
    newest_ms: Option<u64>,
    o: &model::OffCanNow,
    car: CarId,
    now_ms: u64,
) -> Option<u64> {
    use model::off_can::{Kind, max_age_ms};
    fn end<T>(x: &Option<model::Sourced<T>>, kind: Kind) -> Option<u64> {
        x.as_ref().map(|s| s.at_ms.saturating_add(max_age_ms(kind)))
    }
    let own = u64::from(car) % 60 * 1000;
    let installs = o.update_installing.as_ref().is_some_and(|i| i.value);
    [
        received_ms.map(|t| t.saturating_add(STALE_MS)),
        newest_ms.map(|t| t.saturating_add(24 * STALE_MS)),
        end(&o.version, Kind::Version),
        end(&o.update_available, Kind::Update),
        end(&o.update_version, Kind::Update),
        end(&o.update_download_pct, Kind::Update),
        end(&o.update_installing, if installs { Kind::Installing } else { Kind::Update }),
        end(&o.locked, Kind::Body),
        end(&o.windows_open, Kind::Body),
        end(&o.sunroof_state, Kind::Body),
        end(&o.sunroof_pct, Kind::Body),
        end(&o.scheduled_charge_start_ms, Kind::Schedule),
        end(&o.scheduled_departure_ms, Kind::Schedule),
        o.scheduled_charge_start_ms.as_ref().map(|s| s.value),
        o.scheduled_departure_ms.as_ref().map(|s| s.value),
        end(&o.route_destination, Kind::Route),
        end(&o.route_km, Kind::Route),
        end(&o.route_min, Kind::Route),
        end(&o.route_traffic_min, Kind::Route),
    ]
    .into_iter()
    .chain(o.windows.iter().map(|w| end(w, Kind::Body)))
    .flatten()
    .map(|end| {
        // (old only once past its end)
        let t = end.saturating_add(1);
        t.saturating_add((own + MARK_STEP_MS - t % MARK_STEP_MS) % MARK_STEP_MS)
    })
    .filter(|&t| t > now_ms)
    .min()
}

/// When the car's Now next says something else with no new data: its state word
/// ([`state_changes_at`]) or one of its marks of age ([`marks_change_at`]). A page left open, and one whose stream
/// opens again, are sent the Now made then: a car that went silent mid-drive is not shown driving for good.
pub(crate) fn state_changes(e: &Engine, car: CarId) -> Option<u64> {
    let now = now_ms();
    [word_changes(e, car, now), marks_change(e, car, now).ok().flatten()].into_iter().flatten().min()
}

/// [`state_changes_at`] of the car, from its stored Now and newest spans.
fn word_changes(e: &Engine, car: CarId, now_ms: u64) -> Option<u64> {
    let n = e.db().entry(car).ok()??.summary.now;
    let spans = newest_spans(e, car).ok()?;
    state_changes_at(n.as_ref(), &spans, now_ms)
}

/// [`marks_change_at`] of the car, from what [`now_view`] works its marks out from.
fn marks_change(e: &Engine, car: CarId, now_ms: u64) -> QResult<Option<u64>> {
    let c = car_of(e, car)?;
    let meta = records::meta(e.db(), car)?;
    Ok(marks_change_at(received_of(e, &c, &meta), meta.newest_ms, &off_can_now(e, car, now_ms)?, car, now_ms))
}

/// How many of the car's newest state spans a Now is made with.
const NEWEST_SPANS: usize = 8;

/// The car's newest [`NEWEST_SPANS`] state spans, as the Now reads them ([`Engine::live_read`]: on its way to the live
/// stream or a page, not waiting long for long work that holds the car's store).
fn newest_spans(e: &Engine, car: CarId) -> QResult<Vec<model::StateSpan>> {
    e.live_read(car, "newest spans", crate::live::ReadFor::default(), || {
        super::timeline::newest_spans(e, car, NEWEST_SPANS)
    })
}

/// Since when the car is awake by its spans (newest first): the start of the newest awake one, or of an older one it
/// goes on from without a break, whatever buses each had awake (a span ends whenever a bus wakes or goes quiet, which
/// is no news of a parked car). A stretch nothing is known of between two awake ones (a log lost or still to come, an
/// API's reading some seconds after SMO's newest log) is no break when it is too short for a sleep
/// ([`timeline::MIN_ASLEEP_MS`]) and `stood` says the car did not move from its start to its end. Also whether every
/// span given was gone through: the car may be awake since before the last.
fn awake_since(
    spans: &[model::StateSpan],
    mut stood: impl FnMut(u64, u64) -> QResult<bool>,
) -> QResult<Option<(u64, bool)>> {
    let Some(i) = spans.iter().position(|s| s.state == State::Online) else { return Ok(None) };
    let mut start = spans[i].start_ms;
    let short = |from: u64, to: u64| to.saturating_sub(from) < timeline::MIN_ASLEEP_MS;
    for s in &spans[i + 1..] {
        match s.state {
            State::Unknown if short(s.start_ms, start) => {}
            State::Online if s.end_ms >= start || (short(s.end_ms, start) && stood(s.end_ms, start)?) => {
                start = start.min(s.start_ms);
            }
            _ => return Ok(Some((start, false))),
        }
    }
    Ok(Some((start, true)))
}

/// How far before and after a stretch nothing is known of the car's odometer, place and gear are looked for (ms): an
/// API reads a parked car about once a minute.
const STOOD_LOOK_MS: u64 = 90_000;
/// Two inputs' odometers of a car that stands are this close (km): one is read to a tenth of a mile. Its places too.
const STOOD_KM: f64 = 0.2;

/// What is known of the car at one side of a stretch nothing is known of ([`stood_still`]).
#[derive(Default)]
struct Beside {
    km: Option<f64>,
    place: Option<(f64, f64)>,
    gear: Option<Gear>,
}

impl Beside {
    /// Takes what is not known yet from `samples`, the one nearest to the stretch first.
    fn fill<'a>(&mut self, samples: impl Iterator<Item = &'a Sample>) {
        for s in samples.filter(|s| !s.is_kept_copy()) {
            self.km = self.km.or(possible_odometer(s.odometer_km));
            self.place = self.place.or_else(|| crate::live_gps::fix_of(s).map(|(_, lat, lon)| (lat, lon)));
            self.gear = self.gear.or(s.gear);
        }
    }
}

/// Whether the car stood still from `from` to `to`, a stretch nothing is known of: not when it was out of P as the
/// stretch began (it parked somewhere in it), else by its odometer on both sides. A parked car may send none: then by
/// its place on both sides, or by the odometer its newest drive ended with. `false`: it moved, or none of that is
/// known. Worked out once for each stretch ([`crate::live::Live::stood`]), but for one a few minutes old at most that
/// nothing speaks for yet: another input may still give it.
fn stood_still(e: &Engine, car: CarId, from: u64, to: u64) -> QResult<bool> {
    if let Some(stood) = e.inner.live.stood(car, (from, to)) {
        return Ok(stood);
    }
    let to_second = to - to % 1000;
    let (mut before, mut after) = (Beside::default(), Beside::default());
    // (a day that does not read, damaged or its store held, says nothing: the Now is shown all the same, and nothing is
    // kept of it)
    let mut whole = true;
    for input in e.source_order(car).iter() {
        let earlier = e.input_points(car, input, from.saturating_sub(STOOD_LOOK_MS), from.saturating_add(1));
        let later = e.input_points(car, input, to_second, to.saturating_add(STOOD_LOOK_MS));
        whole &= earlier.is_ok() && later.is_ok();
        before.fill(earlier.unwrap_or_default().iter().rev());
        after.fill(later.unwrap_or_default().iter());
    }
    let near = |a: f64, b: f64| (b - a).abs() <= STOOD_KM;
    let there = |a: (f64, f64), b: (f64, f64)| places::distance_m(a.0, a.1, b.0, b.1) <= STOOD_KM * 1_000.0;
    let known = if before.gear.is_some_and(|g| g != Gear::P) {
        Some(false)
    } else if let Some((a, b)) = before.km.zip(after.km) {
        Some(near(a, b))
    } else if before.place.zip(after.place).is_some_and(|(a, b)| there(a, b)) {
        Some(true)
    } else if let Some(km) = after.km {
        let newest = db::Query { source: Some(Source::Live), ..db::Query::default().limit(1) };
        let drive = e.db().list::<Drive>(car, &newest)?.items.into_iter().next().filter(|d| d.end_ms <= from);
        drive.and_then(|d| possible_odometer(d.end_odometer_km)).filter(|end| near(*end, km)).map(|_| true)
    } else {
        None
    };
    let stood = known.unwrap_or(false);
    if whole && (known.is_some() || now_ms().saturating_sub(to) > 2 * timeline::MIN_ASLEEP_MS) {
        e.inner.live.note_stood(car, (from, to), stood);
    }
    Ok(stood)
}

/// Since when a car its state calls parked is so, from its newest `spans`: awake that long without a break
/// ([`awake_since`]), but no longer than since `floor`, when its newest drive or charge ended (a drive or a charge is
/// no break between spans). More spans are read only while the ones given may not reach back to either.
fn parked_since(e: &Engine, car: CarId, spans: &[model::StateSpan], floor: Option<u64>) -> QResult<Option<u64>> {
    const MOST: usize = 512;
    // (a short stretch nothing is known of: whether the car stood through it takes a read of its samples)
    let mut gap = false;
    let looked = awake_since(spans, |_, _| {
        gap = true;
        Ok(false)
    })?;
    let Some((start, all)) = looked else { return Ok(None) };
    let gap = gap && floor.is_none_or(|f| start > f);
    let reaches = |start: u64, all: bool, had: usize, asked: usize| {
        !all || had < asked || floor.is_some_and(|f| start <= f) || asked >= MOST
    };
    let start = if !gap && reaches(start, all, spans.len(), NEWEST_SPANS) {
        start
    } else {
        // (a read that gives nothing, long work holding the store: what the newest spans say)
        e.live_read_or_blank(car, "parked spans", crate::live::ReadFor::default(), || {
            let mut asked = 8 * NEWEST_SPANS;
            loop {
                let more = super::timeline::newest_spans(e, car, asked)?;
                let since = awake_since(&more, |from, to| {
                    // (what is from before its newest drive or charge ended is no matter)
                    Ok(floor.is_none_or(|f| to > f) && stood_still(e, car, from, to)?)
                })?;
                let Some((start, all)) = since else { return Ok::<_, QueryError>(None) };
                if reaches(start, all, more.len(), asked) {
                    return Ok(Some(start));
                }
                asked *= 2;
            }
        })?
        .flatten()
        .map_or(start, |s| s.min(start))
    };
    Ok(Some(floor.map_or(start, |f| start.max(f))))
}

pub fn gear_word(g: Gear) -> &'static str {
    match g {
        Gear::P => "P",
        Gear::R => "R",
        Gear::N => "N",
        Gear::D => "D",
    }
}

pub(crate) fn kind_word(k: ChargeKind) -> &'static str {
    match k {
        ChargeKind::Ac => "ac",
        ChargeKind::Dc => "dc",
    }
}

/// Whether the car is plugged in, from its newest second only (`t`: when each value was recorded, `at`: the newest
/// second): a charger kind or charging then says yes, driving says no; an older value says nothing.
pub(crate) fn plugged_now(s: &Sample, driving: bool, t: &dyn Fn(&str) -> u64, at: u64) -> Option<bool> {
    if driving {
        return Some(false);
    }
    let fresh = |f: &str| t(f) >= at;
    if s.charge_kind.is_some() && fresh("charge_kind") || s.charging == Some(true) && fresh("charging") {
        return Some(true);
    }
    None
}

/// How much newer another input's word of the charge must be to go over the car's own on CAN (ms): an API's times lag.
const NEWER_MS: u64 = 60_000;

/// Whether the car's word `status` of the charge is out of date: a newer reading (the SMO's logs late, an API input's
/// since) says the car charges and the word does not, or the other way round.
fn charge_outdated(status: &V<&'static str>, charging: Option<V<bool>>) -> bool {
    charging.is_some_and(|c| c.value != (status.value == "charging") && c.at_ms > status.at_ms.saturating_add(NEWER_MS))
}

/// The cable's state `held`, or the one a newer word implies: a car that charges is plugged in, whatever a log from
/// before it was plugged in said; else the API input's own word of the cable.
fn plugged_agrees(held: V<bool>, charging: Option<V<bool>>, api: Option<V<&'static str>>) -> V<bool> {
    let newer = |at: u64| at > held.at_ms.saturating_add(NEWER_MS);
    if let Some(c) = charging.filter(|c| c.value && newer(c.at_ms)) {
        return V { value: true, ..c };
    }
    match api.filter(|w| newer(w.at_ms)) {
        Some(w) => V { value: w.value != "disconnected", at_ms: w.at_ms, origin: w.origin },
        None => held,
    }
}

/// The charge status word of the car (`disconnected`, `no_power`, ...), or `None` for a word the API does not name.
fn charge_status_word(w: &str) -> Option<&'static str> {
    ["disconnected", "no_power", "about_to_charge", "charging", "complete", "stopped"].into_iter().find(|k| *k == w)
}

/// The Tesla API's own word of the charge (`Complete`, `Stopped`, ...) as the charge status word, or `None` for one
/// with no word here.
fn api_charge_word(w: &str) -> Option<&'static str> {
    Some(match w {
        "Disconnected" => "disconnected",
        "NoPower" => "no_power",
        "Starting" | "Charging" => "charging",
        "Complete" => "complete",
        "Stopped" => "stopped",
        _ => return None,
    })
}

/// Which limit sets the AC current: `pilot`, `cable` or `car`.
fn limit_source_word(w: &str) -> Option<&'static str> {
    ["pilot", "cable", "car"].into_iter().find(|k| *k == w)
}

/// The car's consumption over the last 30 days of drives before `at`, Wh/km (`None` under 10 km of drives with
/// energy, or an implausible figure); an imported drive without an energy of its own counts with the one its page
/// works out ([`super::drives::energy_of`]). As the Now reads the car's store ([`Engine::live_read`]): while long
/// work holds it, the figure last read stands in for any moment, however long the hold (30 days' consumption barely
/// moves in an hour, and the range estimate MQTT publishes from it must not go blank meanwhile).
fn recent_wh_km(e: &Engine, car: CarId, at: u64) -> QResult<Option<f64>> {
    e.live_read(car, "recent consumption", crate::live::ReadFor::default(), || recent_wh_km_read(e, car, at))
}

fn recent_wh_km_read(e: &Engine, car: CarId, at: u64) -> QResult<Option<f64>> {
    let from = at.saturating_sub(30 * 86_400_000);
    let mut kwh = 0.0;
    let mut km = 0.0;
    let mut rated = super::drives::RatedWhenNeeded::default();
    for d in super::drives::rows(e, car, &super::Period::new(Some(from), Some(at.saturating_add(1))), None)? {
        let energy = rated.energy_of(&d, || Ok(rated_now(e, car, at)))?;
        if let (Some(k), Some(x)) = (energy, d.distance_km)
            && k > 0.0
            && x > 0.0
        {
            kwh += k;
            km += x;
        }
    }
    Ok((km >= 10.0).then_some(kwh * 1000.0 / km).filter(|w| *w > 50.0))
}

/// The rated consumption the car's page reads its drives with ([`super::battery::rated_of_drives`]), for a Now: kept
/// for [`RATED_KEPT_MS`] while no charge or setting of the car changes, as it may rest on days of samples and every Now
/// asks; never decoding a log for it. One that cannot be read now is none: the Now goes on without it.
fn rated_now(e: &Engine, car: CarId, at: u64) -> super::drives::DriveRated {
    let kept = e.memo(car, "rated-of-now", crate::memo::On::Charges, at / RATED_KEPT_MS, || {
        let (rated, _) =
            super::pack_logs::light(|| car_of(e, car).and_then(|c| super::battery::rated_of_drives(e, &c)));
        Ok::<_, QueryError>(rated?.0)
    });
    kept.map(|rated| *rated).unwrap_or_default()
}

/// How long a Now goes on with the rated consumption it read ([`rated_now`]): it is a median over two weeks of days.
const RATED_KEPT_MS: u64 = 3_600_000;

/// Sentry Mate's own range estimate, km: the energy left in `s` at the consumption of the last 30 days of drives
/// before `at` (`est_range_km` of the Now, `range_estimated` on MQTT).
pub fn estimated_range_km(e: &Engine, car: CarId, s: &Sample, at: u64) -> QResult<Option<f64>> {
    let Some(kwh) = s.energy_remaining_kwh else { return Ok(None) };
    Ok(recent_wh_km(e, car, at)?.map(|w| range_left_km(kwh, s.extra.buffer_kwh, w)))
}

/// How far `kwh` of energy left takes the car at `wh_km`, km: the pack's figure of the energy left holds its buffer,
/// which is not there to drive on (0 % is where only the buffer is left), so a known one is taken off; never below 0.
/// A buffer no pack has (raw noise) counts as not known.
fn range_left_km(kwh: f64, buffer_kwh: Option<f64>, wh_km: f64) -> f64 {
    let buffer = buffer_kwh.filter(|b| (0.0..25.0).contains(b)).unwrap_or(0.0);
    (kwh - buffer).max(0.0) * 1000.0 / wh_km
}

/// The charge port as it goes with the cable: a cable that is in holds the port open, so a "closed" that is not
/// clearly newer than the word of the cable gives way to it. (The port's own message can say closed all the while the
/// car charges.)
fn port_with_cable(port: Option<V<bool>>, plugged: Option<V<bool>>) -> Option<V<bool>> {
    match (port, plugged) {
        (Some(o), Some(p)) if p.value && !o.value && o.at_ms <= p.at_ms.saturating_add(NEWER_MS) => Some(p),
        _ => port,
    }
}

/// When the car's gear out of P, or else its speed, was recorded, and by which input: of a Now that drives.
fn drives_at(s: &Sample, t: &dyn Fn(&str) -> At) -> At {
    match s.gear {
        Some(Gear::D | Gear::R | Gear::N) => t("gear"),
        _ => t("speed_kmh"),
    }
}

/// What the Now says where a newer word of another input goes over the car's own on CAN ([`agreed`]).
struct Agreed {
    plugged: Option<V<bool>>,
    /// The charge status word.
    status: Option<V<&'static str>>,
    /// The car charges: its input says so, or its status word does and is not out of date.
    charging_now: bool,
    charge_port_open: Option<V<bool>>,
    service_mode: Option<V<bool>>,
    /// As its input gave it: shown by [`plus_beside`]'s rule.
    service_mode_plus: Option<V<bool>>,
}

/// The cable, the charge status, the charge port and service mode of the Now `s` of `at`, for the Now page and MQTT
/// alike: the car's last word on CAN, unless another input's is clearly newer (the bridge offline or unplugged since).
/// `t`: when each value was recorded and by which input; `m`: the Tesla API's newest reading while it is current
/// ([`api_current`]). The CAN words the API's go over by their age are taken out of `s` ([`old_can_by_age`]), so what
/// else is read from `s` after agrees.
fn agreed(s: &mut Sample, driving: bool, at: u64, t: &dyn Fn(&str) -> At, m: Option<&tesla::ApiMeta>) -> Agreed {
    old_can_by_age(&mut s.extra, &|f: &str| t(f).0, m);
    let s = &*s;
    let x = &s.extra;
    let api = m.map_or(At(0, model::Origin::TeslaApi), |m| api_at(m, model::Input::TeslaApi));
    let by_api = |get: fn(&tesla::ApiMeta) -> Option<bool>| v(m.and_then(get), api);
    let service_mode = v(x.service_mode, t("extra.service_mode")).or_else(|| by_api(|m| m.service_mode));
    let service_mode_plus =
        v(x.service_mode_plus, t("extra.service_mode_plus")).or_else(|| by_api(|m| m.service_mode_plus));
    // (an older log's word of the cable and the charge gives way to a newer word that the car charges or not)
    let charging = s.charging == Some(true);
    let charging_word = v(s.charging, t("charging"));
    let can_status = v(x.charge_status.as_deref().and_then(charge_status_word), t("extra.charge_status"))
        .filter(|w| !charge_outdated(w, charging_word));
    let charging_now = charging || can_status.is_some_and(|w| w.value == "charging");
    // the Tesla API's own word of the charge while its reading is current, unless the Now's charging says otherwise
    let api_word = m.and_then(|m| m.charging_state.as_deref()).and_then(api_charge_word);
    let api_word = api_word.filter(|w| match *w {
        "charging" => s.charging != Some(false),
        "disconnected" => !charging_now,
        _ => true,
    });
    let api_charge = v(api_word, api);
    // (a car that drives is unplugged: the cable a log from before the drive said is in is out since)
    let drives = drives_at(s, t);
    let held = v(x.plugged_in, t("extra.plugged_in")).map(|p| {
        if driving && p.value && drives.0 > p.at_ms.saturating_add(NEWER_MS) {
            V { value: false, at_ms: drives.0, origin: drives.1 }
        } else {
            p
        }
    });
    let plugged = held
        .or_else(|| v(plugged_now(s, driving, &|f: &str| t(f).0, at), At(at, t("charging").1)))
        .or_else(|| api_charge.map(|w| V { value: w.value != "disconnected", at_ms: w.at_ms, origin: w.origin }))
        .map(|p| plugged_agrees(p, charging_word, api_charge));
    let unplugged = plugged.is_some_and(|p| !p.value);
    // (not charging alone is no word: a car plugged in and waiting for its start, or done, does not charge either)
    let status = can_status
        .filter(|w| plugged.is_none() || (w.value == "disconnected") == unplugged)
        .or_else(|| v(charging.then_some("charging"), t("charging")))
        .or_else(|| api_charge.filter(|w| (w.value == "disconnected") == unplugged))
        .or_else(|| v((s.charging == Some(false) && unplugged).then_some("disconnected"), t("charging")));
    let charge_port_open = port_with_cable(v(x.charge_port_open, t("extra.charge_port_open")), plugged);
    Agreed { plugged, status, charging_now, charge_port_open, service_mode, service_mode_plus }
}

/// Whether an API input's values beside its samples are current: read no more than [`STALE_MS`] before the car's Now
/// of `at`.
fn api_current(m: &tesla::ApiMeta, at: u64) -> bool {
    m.at_ms > 0 && m.at_ms.saturating_add(STALE_MS) >= at
}

/// Puts into a stored Now what the Now page shows where its values alone would mislead: a car in P stands still
/// ([`crate::pipeline::stands_in_park`]), the cable, the charge status, the charge port and service mode by the newest
/// word of any input ([`agreed`]), and the charge limit, climate, keep climate, Sentry and someone in the car of the
/// Tesla API's current reading where the car sent none or its word gave way. `times` and `from`: when each of its
/// values was recorded and which input sent it, of the same read as the Now ([`Engine::now_read`]).
fn put_agreed(
    e: &Engine,
    car: CarId,
    n: &mut Now,
    mut times: std::collections::BTreeMap<String, u64>,
    mut from: std::collections::BTreeMap<String, model::Input>,
) -> QResult<()> {
    crate::pipeline::stands_in_park(&mut n.sample, &mut times, &mut from);
    let api = records::api_meta(e.db(), car, model::Input::TeslaApi)?.meta;
    let at = n.at_ms;
    let t = |f: &str| {
        let origin = from.get(f).map_or(model::Origin::Smo, |i| model::Origin::from(*i));
        At(value_time(&times, f, at), origin)
    };
    let driving = drives_now(n);
    let m = Some(&api).filter(|m| api_current(m, at));
    let a = agreed(&mut n.sample, driving, at, &t, m);
    let x = &mut n.sample.extra;
    // (one of the inputs' words of it: `off_can` has what they say together)
    x.update_installing = None;
    if let Some(m) = m {
        x.charge_limit_pct = x.charge_limit_pct.or(m.charge_limit_soc);
        if x.keep_climate.is_none() {
            x.keep_climate.clone_from(&m.climate_keeper_mode);
        }
        // (one input gives the pair)
        if x.climate_on.is_none() && m.climate_on.is_some() {
            (x.climate_on, x.preconditioning_cabin) = (m.climate_on, m.preconditioning);
        }
        x.sentry_mode = x.sentry_mode.or(m.sentry_mode);
        x.user_present = x.user_present.or(m.user_present);
    }
    x.plugged_in = a.plugged.map(|p| p.value);
    x.charge_status = a.status.map(|w| w.value.to_string());
    x.charge_port_open = a.charge_port_open.map(|o| o.value);
    x.service_mode = a.service_mode.map(|s| s.value);
    x.service_mode_plus = plus_beside(a.service_mode_plus, a.service_mode).map(|p| p.value);
    Ok(())
}

/// Whether the last sign of charging of a car whose buses went quiet ran out, its state word (`state`) asleep: its
/// newest values still say it charges, and it charges no more. The Now, the list of cars and MQTT ask this alike.
fn charge_ran_out(n: Option<&Now>, state: &str) -> bool {
    state == "asleep" && n.is_some_and(charging_shown)
}

/// Puts the state the Now page shows (`word`, [`state_now`]'s) into a Now to be published: MQTT's `state`, `charging`
/// and the charge's figures are read from the values it changes here, so the two never say different things. A car
/// whose last sign of charging ran out charges no more: what its charge ran on goes with it.
fn put_word(n: &mut Now, word: &str) {
    let charged = n.sample.charging == Some(true) || (word == "asleep" && charging_shown(n));
    match word {
        "driving" => return,
        "charging" => {
            n.sample.charging = Some(true);
            return;
        }
        "asleep" => n.state = Some(State::Asleep),
        "parked" => n.state = Some(State::Online),
        _ => n.state = Some(State::Unknown),
    }
    if !charged {
        return;
    }
    let s = &mut n.sample;
    s.charging = Some(false);
    (s.charge_power_kw, s.charge_kind) = (None, None);
    (s.charger_voltage_v, s.charger_current_a) = (None, None);
    let x = &mut s.extra;
    (x.time_to_full_min, x.energy_to_charge_kwh) = (None, None);
    (x.charger_phases, x.charge_current_limit_a) = (None, None);
    if x.charge_status.as_deref() == Some("charging") {
        x.charge_status = None;
    }
}

/// The car's stored Now with Sentry Mate's own figures filled in (the range estimate and the Data health verdict),
/// as MQTT publishes it, its state and charge as the Now page's word has them ([`put_word`]), its cable, charge
/// status, charge port, service mode, charge limit and climate as the Now page shows them ([`put_agreed`]). `None`
/// before the car sent anything.
pub fn published_now(e: &Engine, car: CarId) -> QResult<Option<Now>> {
    Ok(published_now_read(e, car)?.0)
}

/// [`published_now`], and whether the software version could not be read (the newest update's read gave nothing,
/// or failed): the version is then left out, not guessed ([`HeldReads::version_unread`]).
fn published_now_read(e: &Engine, car: CarId) -> QResult<(Option<Now>, bool)> {
    let crate::live::NowRead { now, at, from } = e.now_read(car)?;
    let Some(mut n) = now else { return Ok((None, false)) };
    n.sample.odometer_km = possible_odometer(n.sample.odometer_km);
    // (the coolant's raw 0 a Now stored by an older server may hold, as [`now_view`] leaves it out)
    let x = &mut n.sample.extra;
    for c in [&mut x.battery_inlet_c, &mut x.powertrain_inlet_c] {
        *c = c.filter(|c| *c >= timeline::COOLANT_MIN_C);
    }
    let (off_can, _) = off_can_with(e, car, now_ms(), Some(&n), &at, &from)?;
    put_agreed(e, car, &mut n, at, from)?;
    // (a figure that can't be worked out now is left out, not the whole Now)
    n.range_estimated_km = estimated_range_km(e, car, &n.sample, n.at_ms).ok().flatten();
    n.healthy = super::system::healthy(e, car).ok();
    match state_now(e, car, Some(&n)) {
        Ok(s) => {
            n.since_ms = s.since_ms;
            put_word(&mut n, s.state);
        }
        Err(_) => {
            let word = state_word(Some(&n));
            put_word(&mut n, word);
        }
    }
    if let Ok(Some(c)) = e.db().car(car) {
        n.trim = super::fleet::trim_of(e, &c).ok().flatten();
    }
    // the software version as the Now page shows it. A read of the update rows that gives nothing (long work holds
    // the store, nothing kept) or fails leaves it out and says so: the API input's reading alone could be older than
    // an update that started since, and MQTT publishes the version it last had instead (`HeldReads::version_unread`)
    let (software, version_unread) = match newest_update(e, car, off_can.version.as_ref()) {
        Ok(Some(update)) => (software_now(&off_can, update.as_ref()), false),
        Ok(None) => (None, true),
        Err(err) => {
            tracing::warn!("car {car}: the newest software update could not be read: {err}");
            (None, true)
        }
    };
    n.software = software;
    n.off_can = Box::new(off_can);
    // the tyre warning as the Now gives it: against the typed, the car's or the placard's pressures
    if let Some(t) = tyres_judged(e, car, &n.sample, super::vehicle::BuildRead::Fresh).ok().flatten()
        && t.low.is_some()
    {
        n.sample.extra.tire_low = t.low;
    }
    Ok((Some(n), version_unread))
}

/// The car's newest update ([`newest_update`]): its version as the Software page names it, from every source.
#[derive(Debug, Clone)]
pub(crate) struct NewestUpdate {
    /// Its `version` the one it is named (empty: none).
    pub update: model::Update,
    /// Where the version came from (the Software page's `version_source` words).
    pub source: Option<&'static str>,
    /// Found from the modules' fingerprints: the car itself says the software changed then.
    pub fingerprint: bool,
    /// The live input's version (`off_can.version`) is not the update's (it names another, or none while the
    /// fingerprints found it) and the input said it before the update started already: what it said before, not
    /// what the car runs now.
    pub live_held: bool,
    /// While it has no name: the version the Software page's summary shows instead
    /// ([`super::software::before_unnamed`]: the last named one, or the car settings' typed one), its source and
    /// since when.
    pub fallback: Option<(String, Option<&'static str>, Option<u64>)>,
}

/// The car's newest update as the Software page lists it ([`super::software::shown_updates`]: an input's or an
/// import's update of the same install as a fingerprint update is that one), named as the Software page names it
/// ([`super::software::version_of`]: a fingerprint update from an import or a live input by itself), `None` outside
/// when the read gave nothing (long work holds the store, nothing kept: [`Engine::live_read_or_blank`]). A naming
/// read that gives nothing keeps the newest stored row and the version it has.
fn newest_update(
    e: &Engine,
    car: CarId,
    live: Option<&model::Sourced<String>>,
) -> QResult<Option<Option<NewestUpdate>>> {
    let r = e.live_read_or_blank(car, "newest update", crate::live::ReadFor::default(), || {
        Ok::<_, db::Error>(e.db().list::<db::UpdateRow>(car, &db::Query::default().limit(1))?.items.into_iter().next())
    })?;
    let Some(row) = r else { return Ok(None) };
    let Some(row) = row else { return Ok(Some(None)) };
    let named = e.live_read_or_blank(car, "newest update's version", crate::live::ReadFor::default(), || {
        // (one read of what naming needs, the rows and the firmware history, for the list, the newest update's name
        // and the one shown while it has none: not one per update)
        let naming = super::software::Naming::new(e, car)?;
        let all = naming.shown(None)?;
        let Some(row) = all.last().cloned() else { return Ok(None) };
        let (v, s) = naming.version(&row)?;
        let fingerprint = crate::firmware::is_fingerprint(row.id);
        let check = match (&v, live) {
            (Some(v), Some(l)) => !super::software::agree(v, &l.value),
            (None, Some(_)) => fingerprint,
            _ => false,
        };
        let held = match live {
            Some(l) if check => crate::records::input_versions(e.db(), car)?
                .iter()
                .rev()
                .find(|s| s.input == l.input && s.version == l.value)
                .is_none_or(|s| s.first_ms < row.update.start_ms),
            _ => false,
        };
        let fallback = match &v {
            None if fingerprint => {
                let (fv, fs, since, _) = super::software::before_unnamed(&naming, &all)?;
                fv.map(|fv| (fv, fs, since))
            }
            _ => None,
        };
        Ok::<_, QueryError>(Some((row, v, s, held, fallback)))
    });
    let (row, source, live_held, fallback) = match named {
        Ok(Some(Some((mut row, v, s, held, fallback)))) => {
            row.update.version = v.unwrap_or_default();
            (row, s, held, fallback)
        }
        _ => {
            let mut row = row;
            let s = update_origin(&row.update).map(origin_word);
            // (the version alone: TeslaMate's text carries the build hash after it)
            row.update.version = super::software::version_part(&row.update.version).to_string();
            (row, s, false, None)
        }
    };
    let fingerprint = crate::firmware::is_fingerprint(row.id);
    Ok(Some(Some(NewestUpdate { update: row.update, source, fingerprint, live_held, fallback })))
}

/// The version an API input reads, when it is the one the car runs: it read it after the newest update came
/// ([`super::software::changed_ms`]) and was not still saying the version from before it, or the newest update names
/// none and the car itself did not say it changed then (an update without fingerprints). A version an admin typed for
/// the newest update is the one shown, as on the Software page: no input's goes over it.
fn api_version<'a>(off_can: &'a model::OffCanNow, newest: Option<&NewestUpdate>) -> Option<&'a model::Sourced<String>> {
    off_can.version.as_ref().filter(|v| {
        newest.is_none_or(|n| {
            let unnamed = n.update.version.is_empty();
            let typed = !unnamed && n.source == Some("owner");
            let after = v.at_ms >= super::software::changed_ms(&n.update);
            (unnamed && !n.fingerprint) || (!typed && after && !n.live_held)
        })
    })
}

/// Where an update row's version came from: the import's site, or the API input that gave the row.
fn update_origin(u: &model::Update) -> Option<model::Origin> {
    if let Some(site) = u.source.site() {
        return Some(model::Origin::Import(site));
    }
    [model::Input::TeslaApi, model::Input::TeslafiApi, model::Input::TeslamateLocal]
        .into_iter()
        .find(|i| u.inputs.contains(*i))
        .map(model::Origin::from)
}

/// The Software page's word for an origin: the import's site, else the input's kind.
fn origin_word(o: model::Origin) -> &'static str {
    match o {
        model::Origin::Import(site) => site.word(),
        o => o.kind(),
    }
}

/// The origin a Software page's `version_source` word names (none: an admin's, or a build match).
fn origin_of_word(w: &str) -> Option<model::Origin> {
    model::ImportSite::ALL
        .into_iter()
        .map(model::Origin::Import)
        .chain(model::Input::ALL.into_iter().map(model::Origin::from))
        .find(|o| origin_word(*o) == w)
}

fn software_of_api(v: &model::Sourced<String>) -> model::SoftwareNow {
    model::SoftwareNow {
        version: v.value.clone(),
        origin: Some(model::Origin::from(v.input)),
        at_ms: v.at_ms,
        stale: v.stale,
    }
}

/// The software version the car runs, as the Now page's `software` gives it: the API input's ([`api_version`]), else
/// the newest update's as named ([`newest_update`]).
pub(crate) fn software_now(off_can: &model::OffCanNow, newest: Option<&NewestUpdate>) -> Option<model::SoftwareNow> {
    if let Some(v) = api_version(off_can, newest) {
        return Some(software_of_api(v));
    }
    let n = newest?;
    if !n.update.version.is_empty() {
        return Some(model::SoftwareNow {
            version: n.update.version.clone(),
            origin: n.source.and_then(origin_of_word),
            at_ms: n.update.end_ms.unwrap_or(n.update.start_ms),
            stale: false,
        });
    }
    // not named yet: what the Software page's summary shows instead
    n.fallback.as_ref().map(|(v, s, since)| model::SoftwareNow {
        version: v.clone(),
        origin: s.and_then(origin_of_word),
        at_ms: since.unwrap_or(n.update.end_ms.unwrap_or(n.update.start_ms)),
        stale: false,
    })
}

/// [`published_now`] as MQTT publishes it, one car after the other: its reads of the car's store wait no longer than
/// a Now's on the live stream do ([`crate::live::live_reads`]), so a car whose store long work holds (a build of its
/// stored API data) never holds back the other cars' publishing. Also whether a read gave what it gave before, or
/// nothing (the store was held): the car is then published again a moment later; and which of its figures the store's
/// reads could not give ([`HeldReads`]).
pub fn published_now_live(e: &Engine, car: CarId) -> QResult<(Option<Now>, HeldReads)> {
    let (r, kept, blanks) = crate::live::live_reads_blanks(|| published_now_read(e, car));
    let (n, version_unread) = r?;
    let blank = |what: &'static str| blanks.contains(&what);
    let reads = HeldReads {
        kept,
        range_unread: blank("recent consumption"),
        since_unread: n.as_ref().is_some_and(|n| n.since_ms.is_none())
            && ["newest spans", "newest drive", "newest charge"].into_iter().any(blank),
        version_unread,
    };
    Ok((n, reads))
}

/// How the reads of a car's store went for a Now published while long work may hold it ([`published_now_live`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeldReads {
    /// A read gave what it gave before, or nothing: the car is to be published again a moment later.
    pub kept: bool,
    /// The read the range estimate needs gave nothing: the estimate is not known now, which is not "none" (a car
    /// with too few drives, no energy figure).
    pub range_unread: bool,
    /// No since when the car is in its state, because a read it needs gave nothing.
    pub since_unread: bool,
    /// The newest software update's read gave nothing (or failed): the software version is not known now, which is
    /// not "none" (a car no input or update row names a version of).
    pub version_unread: bool,
}

/// [`off_can_with`] of the car's stored Now.
pub fn off_can_now(e: &Engine, car: CarId, now_ms: u64) -> QResult<model::OffCanNow> {
    let crate::live::NowRead { now, at, from } = e.now_read_at_once(car)?;
    Ok(off_can_with(e, car, now_ms, now.as_ref(), &at, &from)?.0)
}

/// The car's values no CAN message carries at `now_ms`: the Tesla API's newest reading's, TeslaFi's newest poll's and
/// the local TeslaMate's, fused ([`model::off_can::fuse`]: in the car's `source_order`, by default the Tesla API's
/// first, each value stale after its age limit). Whether an update installs by those and the car's own word on CAN,
/// the newer of its stored Now `n`'s and its live stream's ([`model::off_can::installing`]: the one place it is judged,
/// for the pages, the list of cars and MQTT); while one does, it is the update that waits. `times` and `from`: when
/// each value of `n` was recorded and by which input. Also since when the input that tells of the install says so.
fn off_can_with(
    e: &Engine,
    car: CarId,
    now_ms: u64,
    n: Option<&Now>,
    times: &std::collections::BTreeMap<String, u64>,
    from: &std::collections::BTreeMap<String, model::Input>,
) -> QResult<(model::OffCanNow, Option<u64>)> {
    use model::Input::{Smo, TeslaApi, TeslafiApi, TeslamateLocal};
    use model::off_can::{Did, Reading, Word, fuse, installing};
    let db = e.db();
    let api = records::api_meta(db, car, TeslaApi)?;
    let fi = records::off_can_of(db, car, TeslafiApi)?;
    let tm = records::off_can_of(db, car, TeslamateLocal)?;
    let all = [
        (Reading { input: TeslaApi, at_ms: api.meta.at_ms, values: &api.meta.off_can }, &api.installing),
        (Reading { input: TeslafiApi, at_ms: fi.at_ms, values: &fi.values }, &fi.installing),
        (Reading { input: TeslamateLocal, at_ms: tm.at_ms, values: &tm.values }, &tm.installing),
    ];
    let all: Vec<_> = all.into_iter().filter(|(r, _)| r.at_ms > 0).collect();
    let readings: Vec<Reading<'_>> = all.iter().map(|(r, _)| *r).filter(|r| !r.values.is_empty()).collect();
    let mut out = fuse(now_ms, &readings, &e.source_order(car));
    let mut words: Vec<Word> = all.iter().filter_map(|(r, kept)| Word::read(r, kept.as_ref())).collect();
    // (the car's own, (when, on): a Now an older version stored may hold local TeslaMate's there)
    let logged = n
        .filter(|_| from.get(OTA).is_none_or(|i| *i == Smo))
        .and_then(|n| Some((value_time(times, OTA, n.at_ms), n.sample.extra.update_installing?)));
    let live = e.live_ota(car);
    let own = logged.max(live.map(|l| (l.at_ms, l.on)));
    if let Some((at_ms, on)) = own {
        words.push(Word { input: Smo, on, since_ms: at_ms, at_ms, version: None });
    }
    // (what the car did is read only while an input says that one installs)
    let on = words.iter().any(|w| w.on);
    let versions = if on { records::input_versions(db, car)? } else { Vec::new() };
    let mut did = Did::default();
    if on {
        // (also a drive the live stream alone saw so far)
        did.drove_ms = n.and_then(|n| drove_ms(e, car, n, times)).max(e.live_drove_ms(car));
        if own.is_some_and(|(_, on)| !on) {
            // (on in the logs and off on the stream since: the logs' own time)
            let logged_on = logged.filter(|(_, on)| *on).map(|(t, _)| t);
            did.can_on_ms = times.get(OTA_ON).copied().max(logged_on).max(live.and_then(|l| l.on_ms));
        }
        did.ran.extend(versions.iter().map(|v| (v.version.as_str(), v.first_ms)));
        did.ran.extend(readings.iter().filter_map(|r| Some((r.values.version.as_deref()?, r.at_ms))));
    }
    let Some((said, word)) = installing(now_ms, &words, &did) else {
        out.update_installing = None;
        return Ok((out, None));
    };
    let since = said.value.then_some(word.since_ms);
    if said.value {
        e.live_note_install(car, word.since_ms);
        if !out.update_available.as_ref().is_some_and(|a| a.value && !a.stale) {
            out.update_available = Some(said.clone());
        }
        if let Some(value) = word.version.clone() {
            out.update_version =
                Some(model::Sourced { value, at_ms: said.at_ms, input: said.input, stale: said.stale });
        }
    }
    out.update_installing = Some(said);
    Ok((out, since))
}

/// When the car whose stored Now is `n` last drove, as far as its history and its newest values tell: while it drives,
/// a little after its last word of that (an API's answer read meanwhile lags).
fn drove_ms(e: &Engine, car: CarId, n: &Now, times: &std::collections::BTreeMap<String, u64>) -> Option<u64> {
    if drives_now(n) {
        let t = |f: &str| At(value_time(times, f, n.at_ms), model::Origin::Smo);
        return Some(drives_at(&n.sample, &t).0.saturating_add(NEWER_MS));
    }
    let newest = db::Query { source: Some(Source::Live), ..db::Query::default().limit(1) };
    let ended = e.live_read_or_blank(car, "newest drive's end", crate::live::ReadFor::default(), || {
        Ok::<_, db::Error>(e.db().list::<Drive>(car, &newest)?.items.first().map(|d| d.end_ms))
    });
    // (a drive whose logs still wait for the car's work: when the newest values last showed it)
    let seen = e.inner.live.doing_last(car, n.at_ms).filter(|a| a.doing == crate::live::Doing::Driving);
    ended.ok().flatten().flatten().max(seen.map(|a| a.last_ms))
}

/// The car's state now and since when it is in it ([`now_view`]'s `state` and `since_ms`, MQTT's `since`).
pub(crate) struct StateNow {
    pub state: &'static str,
    /// The car's newest state spans, newest first.
    pub spans: Vec<model::StateSpan>,
    /// The live drive under way (while driving).
    pub drive: Option<Drive>,
    /// The live charge under way (while charging).
    pub charge: Option<model::Charge>,
    /// The drive or charge under way as the car's newest values show it, while the history has no row of it yet
    /// (its logs wait for the car's work): what the Now shows meanwhile.
    pub provisional: Option<crate::live::Activity>,
    /// The drive's or charge's start; of a parked car since when it is awake where it stands, never from before its
    /// newest drive or charge ended ([`parked_since`]); else the start of the newest span of the state the car is in.
    pub since_ms: Option<u64>,
    /// Since when the car stands where it is, asleep or awake, charging or not: when its newest drive ended. None while
    /// it drives, in a state not known, and while no drive of it is known.
    pub here_since_ms: Option<u64>,
}

/// [`StateNow`] of the car whose stored Now is `n`.
pub(crate) fn state_now(e: &Engine, car: CarId, n: Option<&Now>) -> QResult<StateNow> {
    let db = e.db();
    let at = n.map_or(0, |n| n.at_ms);
    let any = crate::live::ReadFor::default();
    // (a read that gave nothing, long work holding the store and nothing kept of it yet, as after a restart: `blank`)
    let mut blank = false;
    // the car's newest state spans, joined across the rows they are stored in (the newest row is often a stub at
    // the end of the newest log)
    let spans = or_blank(
        e.live_read_or_blank(car, "newest spans", any, || super::timeline::newest_spans(e, car, NEWEST_SPANS))?,
        &mut blank,
    );
    let state = state_word_with(n, &spans);
    // the drive or charge the newest values show going on: a history row that ends within the gap that joins one
    // (the timeline's: [`row_under_way`]) before it began is the same one, its start the row's (after a restart the
    // newest values may show it from a later second than the row's end, while the car's work is behind)
    let activity = e.inner.live.activity(car, at);
    let newest = db::Query { source: Some(Source::Live), ..db::Query::default().limit(1) };
    let drive = if n.is_some_and(drives_now) {
        let d = e.live_read_or_blank(car, "newest drive", any, || {
            Ok::<_, db::Error>(db.list::<Drive>(car, &newest)?.items.into_iter().next().map(super::possible::row))
        })?;
        or_blank(d, &mut blank)
            .filter(|d| row_under_way(e, d.end_ms, d.inputs, at, activity.as_ref(), crate::live::Doing::Driving))
    } else {
        None
    };
    let charge = if n.is_some_and(|n| n.sample.charging == Some(true)) {
        let ch = e.live_read_or_blank(car, "newest charge", any, || {
            let ch = db.list::<model::Charge>(car, &newest)?.items.into_iter().next();
            Ok::<_, db::Error>(ch.map(super::possible::row))
        })?;
        or_blank(ch, &mut blank)
            .filter(|ch| row_under_way(e, ch.end_ms, ch.inputs, at, activity.as_ref(), crate::live::Doing::Charging))
    } else {
        None
    };
    // the history has no row of the drive or charge going on yet: the one the newest values show
    let provisional = activity.filter(|a| match (state, a.doing) {
        ("driving", crate::live::Doing::Driving) => drive.is_none(),
        ("charging", crate::live::Doing::Charging) => charge.is_none(),
        _ => false,
    });
    let want = match state {
        "asleep" => Some(State::Asleep),
        "unknown" => Some(State::Unknown),
        _ => None,
    };
    // when the car's newest drive and its newest charge ended, by its history
    let stops = if matches!(state, "driving" | "unknown") {
        Some((None, None))
    } else {
        e.live_read_or_blank(car, "newest stops", any, || {
            let drove = db.list::<Drive>(car, &newest)?.items.first().map(|d| d.end_ms);
            let charged = db.list::<model::Charge>(car, &newest)?.items.first().map(|c| c.end_ms);
            Ok::<_, db::Error>((drove, charged))
        })?
    };
    let (drove_ms, charged_ms) = stops.unwrap_or_default();
    // (not read, the store held: the car is parked no longer than since when its small records last said so)
    let parked_floor = || {
        if stops.is_some() {
            return drove_ms.max(charged_ms);
        }
        let m = records::meta(db, car).ok()?;
        m.state_since_ms.filter(|_| m.state_since_word.as_deref() == Some("parked"))
    };
    let last = e.inner.live.doing_last(car, at);
    let here_since_ms = if matches!(state, "driving" | "unknown") {
        None
    } else {
        // (a drive whose logs still wait for the car's work: when the newest values last showed it)
        let seen = last.as_ref().filter(|a| a.doing == crate::live::Doing::Driving).map(|a| a.last_ms);
        match (drove_ms, seen) {
            (Some(d), Some(s)) if s <= d.saturating_add(crate::live::JOIN_GAP_MS) => Some(d),
            (d, s) => d.max(s),
        }
    };
    let since_ms = match state {
        "driving" => drive.as_ref().map(|d| d.start_ms),
        "charging" => charge.as_ref().map(|ch| ch.start_ms),
        "parked" => parked_since(e, car, &spans, parked_floor())?,
        _ => None,
    }
    .or_else(|| provisional.as_ref().map(|a| a.start_ms))
    .or_else(|| want.and_then(|w| spans.iter().find(|s| s.state == w)).map(|s| s.start_ms))
    .or_else(|| spans.first().map(|s| s.start_ms))
    // (the store held and nothing kept of its reads yet, as after a restart: since when the car's history last said
    // it is in its state, kept in its small records for the readers that open no store, never a blank; only when it
    // was said of the state the car is in now: a car that parked since, say, was not parked since its drive began)
    .or_else(|| {
        if !blank {
            return None;
        }
        let m = records::meta(db, car).ok()?;
        m.state_since_ms.filter(|_| m.state_since_word.as_deref() == Some(state))
    });
    // a state that is neither driving nor charging began no earlier than the drive or charge the newest values showed
    // last ended: spans kept from before it or from a read made while it went on (their start a change mid-drive), or
    // the small records after a restart, say the car parked since before its end (parked, drove, parked again while
    // the store was held). Since its end then, a lower bound. A since when up to the gap that joins a drive or charge
    // (2 minutes) before the last second the fast path saw of it stands: the history's own end of it, a few seconds
    // before that second
    let since_ms = match (state, since_ms) {
        ("driving" | "charging", s) | (_, s @ None) => s,
        (_, Some(s)) => match last {
            Some(a) if s < a.last_ms.saturating_sub(crate::live::JOIN_GAP_MS) => Some(a.last_ms),
            _ => Some(s),
        },
    };
    Ok(StateNow { state, spans, drive, charge, provisional, since_ms, here_since_ms })
}

/// What a read ([`Engine::live_read_or_blank`]) gave, or nothing where it gave nothing (`blank` then set).
fn or_blank<T: Default>(r: Option<T>, blank: &mut bool) -> T {
    *blank |= r.is_none();
    r.unwrap_or_default()
}

/// Whether the history's newest live drive (`doing`: driving) or charge row, ending at `end_ms` and made from
/// `inputs`, is the one going on at `at` (the time of the car's Now, which says it is driving or charging): `at` is
/// within the gap that joins one after its end, or the newest values (`activity`, the fast path's) show it going on
/// from within that gap. The gap is the one the engine's timeline splits at ([`timeline::Params`]): for a drive
/// `park_ms` (the longer `api_park_ms` for a row from the APIs alone, read far apart), for a charge `charge_gap_ms`;
/// anything that starts later is a drive or charge of its own in the history too. [`state_now`] and the drives and
/// charges lists ask this alike, so the row the Now is on is the one a list shows in progress.
pub(crate) fn row_under_way(
    e: &Engine,
    end_ms: u64,
    inputs: model::Inputs,
    at: u64,
    activity: Option<&crate::live::Activity>,
    doing: crate::live::Doing,
) -> bool {
    let p = &e.inner.opts.params;
    // (as the timeline splits them: a drive ends once the car has been parked park_ms from its end, so one that
    // moves again by then goes on; a charge goes on after a stop shorter than charge_gap_ms)
    let joins = |t: u64| match doing {
        crate::live::Doing::Driving => {
            let api_only = !inputs.is_empty() && !inputs.contains(model::Input::Smo);
            let park = if api_only { p.park_ms.max(p.api_park_ms) } else { p.park_ms };
            t <= end_ms.saturating_add(park)
        }
        crate::live::Doing::Charging => t < end_ms.saturating_add(p.charge_gap_ms),
    };
    joins(at) || activity.is_some_and(|a| a.doing == doing && joins(a.start_ms))
}

/// A drive or charge under way that the history has no row of yet ([`provisional_of`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Provisional {
    pub activity: crate::live::Activity,
    /// The time of the car's Now (its newest values).
    pub at_ms: u64,
    /// The odometer of the car's Now (the distance so far, from the activity's start).
    pub odometer_km: Option<f64>,
}

/// The drive (`doing`: driving) or charge under way that the history has no row of yet, as the car's Now shows it
/// ([`StateNow::provisional`]): what the first page of the drives or charges list shows meanwhile. `None` also once
/// the history's newest live row of that kind reaches into it (the car's work caught up part way: that row is the
/// list's, never both), and while the car's Now is stale (its data stopped over [`STALE_MS`] ago: the history gets
/// to its logs long before that, and a list never shows a drive "under way" whose data stopped).
pub(crate) fn provisional_of(e: &Engine, car: CarId, doing: crate::live::Doing) -> QResult<Option<Provisional>> {
    let db = e.db();
    let n = db.entry(car)?.and_then(super::possible::now_of);
    let at = n.as_ref().map_or(0, |n| n.at_ms);
    // (the quick look first: most cars have no drive or charge under way the history lacks)
    if e.inner.live.activity(car, at).is_none_or(|a| a.doing != doing) {
        return Ok(None);
    }
    if now_ms().saturating_sub(at) > STALE_MS {
        return Ok(None);
    }
    let Some(activity) = state_now(e, car, n.as_ref())?.provisional.filter(|a| a.doing == doing) else {
        return Ok(None);
    };
    let q = db::Query { source: Some(Source::Live), ..db::Query::default().limit(1) };
    let newest_end = match doing {
        crate::live::Doing::Driving => db.list::<Drive>(car, &q)?.items.into_iter().next().map(|d| d.end_ms),
        crate::live::Doing::Charging => db.list::<model::Charge>(car, &q)?.items.into_iter().next().map(|c| c.end_ms),
    };
    if newest_end.is_some_and(|end| end >= activity.start_ms) {
        return Ok(None);
    }
    let odometer_km = possible_odometer(n.and_then(|n| n.sample.odometer_km));
    Ok(Some(Provisional { activity, at_ms: at, odometer_km }))
}

/// No car reads past 2,000,000 km: a Now kept before the CAN odometer's "not available" (4,294,967 km) was read as
/// such shows no odometer rather than that.
fn possible_odometer(km: Option<f64>) -> Option<f64> {
    km.filter(|k| (0.0..=2.0e6).contains(k))
}

/// No car has a range below 0 km, or past the most there is: a Now an older server put a record of something else in
/// shows none rather than that.
pub(super) fn possible_range(km: Option<f64>) -> Option<f64> {
    timeline::guard::possible("range_km", km)
}

/// The input a live charge row was made from: SMO's CAN unless it has none of its own (a car that an API input
/// alone reads).
fn charge_origin(c: &model::Charge) -> model::Origin {
    if c.inputs.is_empty() || c.inputs.contains(model::Input::Smo) {
        return model::Origin::Smo;
    }
    model::Input::apis().find(|i| c.inputs.contains(*i)).map_or(model::Origin::Smo, model::Origin::from)
}

/// What [`charge_figures`] reads of a charge under way.
struct ChargeCtx<'a> {
    s: &'a Sample,
    /// The wall clock, and the time of the newest sample.
    now: u64,
    at: u64,
    /// The live charge row of the charge under way.
    current: Option<&'a model::Charge>,
    limit: Option<V<f64>>,
    /// The newer of the car's charge limit on CAN and the Tesla API's `charge_limit_soc` (by when each was sent),
    /// and when the car's own battery % was: what [`past_limit`] judges by.
    newest_limit: Option<V<f64>>,
    soc_at: u64,
    /// When the car's own time to full and energy to go were sent.
    time_at: At,
    to_go_at: At,
    api_added: Option<V<f64>>,
    api_min: Option<V<f64>>,
}

/// A figure with when and from where.
type Figure = Option<(f64, At)>;

/// How old the car's own time to full may be by the wall clock before it is not used (ms).
const CAR_ETA_FRESH_MS: u64 = 600_000;
/// How far (battery %) past its charge limit a car that goes on charging must be to count as charging to full.
const PAST_LIMIT_PCT: f64 = 1.0;

/// Whether a car that charges is clearly past its charge limit (so charging to full): the car's own battery % alone
/// ([`Sample::car_soc`], never Sentry Mate's estimate) more than [`PAST_LIMIT_PCT`] over `limit` (the newer of the
/// CAN and Tesla API limits), and only with a limit no older than the % by more than
/// [`crate::pipeline::SOC_FALLBACK_AFTER_MS`]: an old limit says nothing of the limit the car charges to now.
fn past_limit(s: &Sample, soc_at: u64, limit: Option<&V<f64>>) -> bool {
    s.car_soc().zip(limit).is_some_and(|(soc, l)| {
        l.at_ms.saturating_add(crate::pipeline::SOC_FALLBACK_AFTER_MS) >= soc_at && soc > l.value + PAST_LIMIT_PCT
    })
}

/// The time to full from the wall clock now, and when the charge is done, of a figure of `minutes` made at `made`:
/// the time counts down from the figure's own time, so a Now that stopped (a quiet AC charge, logs that come late)
/// does not move the end later. A figure whose end has passed while the charge is not done says nothing any more
/// (it is dropped: not a "0 min" or "done now" the car has not reached). A charge that is done (0 min) has no end.
fn time_left(minutes: f64, made: u64, now: u64) -> Option<(f64, Option<u64>)> {
    if minutes <= 0.0 {
        return Some((0.0, None));
    }
    let finish = made + (minutes * 60_000.0) as u64;
    let left = finish.checked_sub(now).filter(|l| *l > 0)?;
    Some(((left as f64 / 60_000.0).round().max(1.0), Some(finish)))
}

/// What a car's stored history says of a charge under way, beside its newest values: whether a battery health test
/// charges it to full, and what its stored charges teach ([`charge_eta::learned`]). Read once for a Now; the live
/// figures ([`with_live`]) are worked out with it again and again.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChargeHistory {
    health_test_charges: bool,
    learned: Option<std::sync::Arc<charge_eta::Learned>>,
}

impl ChargeHistory {
    fn read(e: &Engine, car: CarId, current: Option<&model::Charge>, now: u64) -> QResult<ChargeHistory> {
        // (as the Now reads the car's store: [`Engine::live_read`])
        e.live_read(
            car,
            "charge history",
            crate::live::ReadFor { same: current.map(|c| c.id), at_ms: Some(now) },
            || {
                let health_test_charges = super::health_test::ongoing(e, car, now)?
                    .is_some_and(|(t, _)| t.phase == model::HealthPhase::Charge);
                let learned = charge_eta::learned(e, car, current.map(|c| c.id), now).ok();
                Ok(ChargeHistory { health_test_charges, learned })
            },
        )
    }
}

/// [`ChargeHistory`] for the charge of `n` (a Now of `car`), for [`with_live`].
pub fn charge_history(e: &Engine, car: CarId, n: &NowView, now: u64) -> QResult<ChargeHistory> {
    ChargeHistory::read(e, car, n.live_basis.current.as_ref(), now)
}

/// [`charge_history`] for a page or a stream that must answer at once whatever long work holds the car's store (as
/// [`now_view_live`]); also whether its read gave what it gave before, or nothing (not to be kept as the car's).
pub fn charge_history_live(e: &Engine, car: CarId, n: &NowView, now: u64) -> QResult<(ChargeHistory, bool)> {
    let (r, kept) = crate::live::live_reads(|| charge_history(e, car, n, now));
    Ok((r?, kept))
}

/// The figures of a charge under way: the energy added, the energy still to add, the time to full, and what they rest
/// on ([`charge_eta`]).
fn charge_figures(
    e: &Engine,
    car: CarId,
    x: &ChargeCtx,
) -> QResult<(Figure, Figure, Figure, Option<u64>, charge_eta::Eta)> {
    Ok(figures_with(x, &ChargeHistory::read(e, car, x.current, x.now)?))
}

/// [`charge_figures`] with the history read already.
fn figures_with(x: &ChargeCtx, h: &ChargeHistory) -> (Figure, Figure, Figure, Option<u64>, charge_eta::Eta) {
    let s = x.s;
    // (a figure worked out here is of the newest sample it was worked out from)
    let mine = At(x.at, model::Origin::Smo);
    // a car that goes on charging clearly past its limit is charging to full (Service mode's battery test does,
    // also before the test is found)
    let test = h.health_test_charges || past_limit(s, x.soc_at, x.newest_limit.as_ref());
    // the battery % to work the figures out with: the car's, else Sentry Mate's estimate (never shown as the %)
    let soc = s.car_soc().or(s.extra.soc_estimate);
    let learned = h.learned.as_deref();
    // the pack's own usable energy (full pack less the buffer), else what this car's charges say it is
    let own = s.extra.full_pack_kwh.zip(s.extra.buffer_kwh).map(|(f, b)| f - b).filter(|u| (10.0..250.0).contains(u));
    let usable = own.or_else(|| learned.as_ref().and_then(|l| l.usable_kwh));
    // the car's own time to full: CAN's (while fresh), else the Tesla API's; a 0 only when nothing else says
    let fresh = |at: At| at.0 + CAR_ETA_FRESH_MS >= x.now;
    let can_min = s.extra.time_to_full_min.filter(|_| fresh(x.time_at)).map(|m| (m, x.time_at));
    let api_min = x.api_min.as_ref().map(|v| (v.value, At(v.at_ms, v.origin))).filter(|(_, at)| fresh(*at));
    let car_min = [can_min, api_min].into_iter().flatten().find(|(m, _)| *m > 0.0);
    let eta = charge_eta::Charging {
        soc,
        limit_pct: x.limit.as_ref().map(|l| l.value),
        to_full: test,
        power_kw: s.charge_power_kw,
        kind: s.charge_kind,
        usable_kwh: usable,
        can_to_go_kwh: s.extra.energy_to_charge_kwh,
        car_min: car_min.map(|(m, _)| m),
        curve: learned.as_ref().and_then(|l| l.curve(s.charge_kind)),
    }
    .eta();
    // the energy added since the charge started: the charge row's (the pack's counter, else the charge power added
    // up), so the card says what the timeline's row says; else the Tesla API's count of the session (its own
    // measure, from when the car began, which can differ from the pack's), else the % moved since the start over the
    // pack's usable energy
    let row = x.current.and_then(|c| c.energy_added_kwh.map(|k| (k, At(c.end_ms, charge_origin(c)))));
    let api = x.api_added.as_ref().map(|v| (v.value, At(v.at_ms, v.origin)));
    let added = row
        .or(api)
        .or_else(|| {
            let (start, soc) = (x.current?.start_soc?, soc?);
            Some((((soc - start).max(0.0) / 100.0 * usable?), mine))
        })
        .map(|(k, at)| (((k * 100.0).round() / 100.0), at));
    let to_full_kwh = eta.to_add_kwh.map(|k| match eta.to_add_basis {
        Some(charge_eta::ToAddBasis::Can) => (k, x.to_go_at),
        _ => (k, mine),
    });
    // the time to full counts down from the figure's own time: the car's estimate from when the car sent it, the
    // learned and the power ones from the sample they were worked out from
    let figure = eta.minutes.map(|m| match (eta.basis, car_min) {
        (Some(charge_eta::Basis::Car), Some((_, at))) => (m, at),
        _ => (m, mine),
    });
    let left = figure.and_then(|(m, at)| time_left(m, at.0, x.now).map(|(left, finish)| ((left, at), finish)));
    let (to_full_min, finish_ms) = left.map_or((None, None), |(m, f)| (Some(m), f));
    (added, to_full_kwh, to_full_min, finish_ms, eta)
}

/// Two values this far apart in time were read together (a Sentry event guess).
const TOGETHER_MS: u64 = 10 * 60_000;

/// A guess that Sentry mode saw something: the centre display came on while Sentry was on and nobody was in the car
/// (Sentry wakes the screen when it alerts; it stays dark while it only watches). Null unless Sentry is on: then
/// `false` ("none seen") unless the display was on at about the time Sentry was last read. A keep-climate mode (on,
/// dog, camp) at about that time keeps the screen lit by itself, so it says nothing of an event: `false`. At the newer
/// of Sentry's and the display's times.
fn sentry_event_guess(
    sentry: Option<V<bool>>,
    display: Option<V<bool>>,
    present: Option<V<bool>>,
    keep_climate: Option<&V<String>>,
) -> Option<V<bool>> {
    let s = sentry.filter(|s| s.value)?;
    let near = |at_ms: u64| at_ms.abs_diff(s.at_ms) <= TOGETHER_MS;
    let lit = display.filter(|d| d.value && near(d.at_ms));
    let nobody = present.is_none_or(|p| !p.value || !near(p.at_ms));
    let kept_lit = keep_climate.is_some_and(|k| k.value != "off" && near(k.at_ms));
    let at_ms = lit.map_or(s.at_ms, |d| d.at_ms.max(s.at_ms));
    Some(V { value: lit.is_some() && nobody && !kept_lit, at_ms, origin: s.origin })
}

/// When the car's newest data arrived: its newest log or an API's newest reading. A log counts from its arrival, not
/// from when the car's work got to it: the upload server's contacts say when each key's newest log arrived (kept
/// across a restart), and the live fast path sees a log as it comes; the records note it only once the log is worked
/// on, which a long rebuild of the car can hold back. Read from memory only (no question to the judge: this is worked
/// out for every Now sent).
pub(crate) fn received_of(e: &Engine, c: &model::Car, meta: &records::CarMeta) -> Option<u64> {
    let now = now_ms();
    // (each input on its own: one noted while the server's clock was ahead hides no other)
    let apis = model::Input::apis().filter_map(|i| e.inner.live.arrived_of(c.id, i));
    let apis = apis.filter(|&t| !ingest::contacts::ahead(t, now)).max();
    smo_received_of(e, c, meta).max(meta.received_ms()).max(apis)
}

/// When the car's newest SMO log arrived, by this server's clock: the records' newest log, the fast path's or the
/// upload server's contacts. The Now's own `received_ms` is also an API input's newest reading; this is the logs'
/// alone, so the Overview can tell whether the logs still come and how far behind they are without the car's clock.
pub(crate) fn smo_received_of(e: &Engine, c: &model::Car, meta: &records::CarMeta) -> Option<u64> {
    let now = now_ms();
    let uploaded = e.contacts().and_then(|x| c.vehicle_keys.iter().filter_map(|k| x.newest_log(k)).max());
    let live = e.inner.live.arrived_of(c.id, model::Input::Smo).filter(|&t| !ingest::contacts::ahead(t, now));
    meta.arrived_ms(now).max(live).max(uploaded)
}

/// What the list of cars shows of a car's Now ([`listed_now`]).
pub(crate) struct ListedNow {
    pub state: &'static str,
    pub since_ms: Option<u64>,
    pub at_ms: Option<u64>,
    pub received_ms: Option<u64>,
    pub smo_received_ms: Option<u64>,
    pub stale: bool,
    pub soc_pct: Option<f64>,
    pub usable_soc_pct: Option<f64>,
    pub range_km: Option<f64>,
    pub ideal_range_km: Option<f64>,
    pub plugged: Option<bool>,
    pub charge_power_kw: Option<f64>,
    pub updating: Option<Updating>,
}

/// An update the car installs, in the list of cars.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Updating {
    pub version: Option<String>,
    /// When an input last said so.
    pub at_ms: u64,
}

/// What [`listed_now`] read of a car's store, and what it read it for: read again once the car's Now or its meta
/// record changed, so a list of cars nothing came from since reads nothing.
#[derive(Clone)]
struct ListedRead {
    /// The engine it was read of (held, so no other engine is ever at its address, [`LISTED`]'s key).
    engine: std::sync::Weak<crate::Inner>,
    now: std::sync::Arc<Now>,
    meta: std::sync::Arc<records::CarMeta>,
    read_ms: u64,
    /// The Now's values the list shows and what the live stream goes over ([`listed_view`]).
    view: std::sync::Arc<NowView>,
    /// The newest state spans, where the state word needs them ([`word_needs_spans`]).
    spans: std::sync::Arc<Vec<model::StateSpan>>,
    /// Since when, of the state it was asked for.
    since: Option<(&'static str, Option<u64>)>,
}

/// [`ListedRead`]s by engine and car.
type ListedReads = std::collections::HashMap<(usize, CarId), std::sync::Arc<ListedRead>>;
static LISTED: std::sync::LazyLock<std::sync::Mutex<ListedReads>> = std::sync::LazyLock::new(Default::default);

/// Has the next list of cars read the car again, though its Now did not change (what an input says of an update did).
pub(crate) fn listed_forget(e: &Engine, car: CarId) {
    crate::lock(&LISTED).remove(&(std::sync::Arc::as_ptr(&e.inner) as usize, car));
}

/// Cars kept in [`LISTED`] at most (all are forgotten at once past it).
const LISTED_KEPT: usize = 8192;

/// How long a [`ListedRead`] stands at most, ms: what else it was made of (when each value was recorded, the Tesla
/// API's reading) is written just before the car's Now or meta record, whose change has it read again; this is for a
/// write between the two reads.
const LISTED_MS: u64 = 10 * 60_000;

/// Whether the state word of a Now can be another with the car's newest spans than without ([`state_word_with`]).
fn word_needs_spans(n: &Now) -> bool {
    !drives_now(n)
        && n.state != Some(State::Asleep)
        && (charging_shown(n) || matches!(n.state, Some(State::Unknown) | None))
}

/// The values of a stored Now the list of cars shows, and what the live stream goes over, as [`now_view`] has them:
/// the rest of the view is left out. Of one read of the Now with its values' times, which waits for no write (the list
/// is of many cars): also whether that Now is `n`, the one the list has.
fn listed_view(e: &Engine, car: CarId, n: &Now) -> QResult<(NowView, bool)> {
    let crate::live::NowRead { now, at: mut times, mut from } = e.now_read_at_once(car)?;
    let same = now.as_ref() == Some(n);
    let n = now.as_ref().unwrap_or(n);
    let mut s = n.sample.clone();
    s.odometer_km = possible_odometer(s.odometer_km);
    crate::pipeline::stands_in_park(&mut s, &mut times, &mut from);
    let (off_can, installs_since) = off_can_with(e, car, now_ms(), Some(n), &times, &from)?;
    let origin = |f: &str| from.get(f).map_or(model::Origin::Smo, |i| model::Origin::from(*i));
    let t = |f: &str| At(value_time(&times, f, n.at_ms), origin(f));
    let api = records::api_meta(e.db(), car, model::Input::TeslaApi)?.meta;
    let m = Some(&api).filter(|m| api_current(m, n.at_ms));
    let Agreed { plugged, status, charging_now, .. } = agreed(&mut s, drives_now(n), n.at_ms, &t, m);
    let line = on_line(charging_now, plugged.as_ref().map(|p| p.value));
    let soc = vf(s.car_soc(), 1, t("soc"));
    // (SMO's newest data: what the stream's word of a drive or charge that ended is held against)
    let smo_last = newest_can_ms(Some(n), &times, &from);
    let inputs = smo_last.map(|t| InputNow { input: model::Origin::Smo.into(), last_ms: Some(t), received_ms: None });
    let view = NowView {
        car: CarRef(car),
        at_ms: Some(n.at_ms),
        inputs: inputs.into_iter().collect(),
        soc_pct: soc,
        usable_soc_pct: usable_beside(vf(usable_of(&s), 2, t("extra.usable_soc")), soc),
        range_km: vf(possible_range(s.range_km), 1, t("range_km")),
        ideal_range_km: vf(possible_range(s.ideal_range_km), 1, t("ideal_range_km")),
        charge: ChargeNow {
            status,
            plugged,
            power_kw: vf(s.charge_power_kw.filter(|_| line), 1, t("charge_power_kw")),
            ..ChargeNow::default()
        },
        off_can: OffCanView::from(&off_can),
        live_basis: LiveBasis { s, installs_since, ..LiveBasis::default() },
        ..NowView::default()
    };
    Ok((view, same))
}

/// The car's stored Now `n` for the list: its values, its state word, and since when, once asked for (`since`), all
/// as [`now_view`] has them. A read the store gives nothing or an error for (long work holds it) leaves its part out
/// and is made again by the next list.
fn listed_read(
    e: &Engine,
    car: CarId,
    n: &Now,
    meta: &std::sync::Arc<records::CarMeta>,
    since: bool,
    now: u64,
) -> (std::sync::Arc<NowView>, &'static str, Option<u64>) {
    let at = (std::sync::Arc::as_ptr(&e.inner) as usize, car);
    let kept = crate::lock(&LISTED).get(&at).cloned();
    let kept = kept.filter(|k| {
        now.saturating_sub(k.read_ms) <= LISTED_MS
            && *k.now == *n
            && (std::sync::Arc::ptr_eq(&k.meta, meta) || *k.meta == **meta)
    });
    if let Some(k) = &kept {
        let state = state_word_with(Some(n), &k.spans);
        match k.since {
            _ if !since => return (k.view.clone(), state, None),
            Some((of, t)) if of == state => return (k.view.clone(), state, t),
            _ => {}
        }
    }
    let ((read, whole), held, blanks) = crate::live::live_reads_blanks(|| {
        let mut whole = true;
        let (view, spans) = match &kept {
            Some(k) => (k.view.clone(), k.spans.clone()),
            None => {
                // (of another Now than the list's, one written meanwhile or held by a rebuild's day: shown, not kept)
                let (view, same) = listed_view(e, car, n).unwrap_or_default();
                let spans = if word_needs_spans(n) { newest_spans(e, car) } else { Ok(Vec::new()) };
                whole = same && spans.is_ok();
                (std::sync::Arc::new(view), std::sync::Arc::new(spans.unwrap_or_default()))
            }
        };
        let state = state_word_with(Some(n), &spans);
        let since = since.then(|| {
            // since when as the car's history last said it, when that was of the state the car is in now (of a parked
            // car worked out: it may have been said from the start of the span its last drive was in)
            let said = meta.state_since_word.as_deref();
            if said == Some(state) && state != "parked" {
                return (state, meta.state_since_ms);
            }
            let t = state_now(e, car, Some(n)).inspect_err(|_| whole = false).ok();
            // (a record from before the word was kept says it of no state: only where the spans say nothing)
            let kept = || meta.state_since_ms.filter(|_| said.is_none_or(|w| w == state));
            (state, t.filter(|s| s.state == state).and_then(|s| s.since_ms).or_else(kept))
        });
        let engine = std::sync::Arc::downgrade(&e.inner);
        let (now_kept, read_ms) = match &kept {
            Some(k) => (k.now.clone(), k.read_ms),
            None => (std::sync::Arc::new(n.clone()), now),
        };
        (ListedRead { engine, now: now_kept, meta: meta.clone(), read_ms, view, spans, since }, whole)
    });
    let out = (read.view.clone(), state_word_with(Some(n), &read.spans), read.since.and_then(|(_, t)| t));
    if whole && !held && blanks.is_empty() {
        let mut all = crate::lock(&LISTED);
        if all.len() >= LISTED_KEPT && !all.contains_key(&at) {
            all.clear();
        }
        // (what was read of an engine that is gone)
        if !all.contains_key(&at) {
            all.retain(|_, k| k.engine.strong_count() > 0);
        }
        all.insert(at, std::sync::Arc::new(read));
    }
    out
}

/// The car's Now as the list of cars shows it, by the Overview's rules ([`shown_view`]): the same state, values and
/// age, with the car's live stream over them while the car is opted in and not `sold`. `since`: also since when it is
/// in its state (`since_ms`, none when not asked). `n`: the car's stored Now, `meta`: its meta record as the list
/// reads it. Nothing is read of the store while neither changed ([`ListedRead`]).
pub(crate) fn listed_now(
    e: &Engine,
    c: &model::Car,
    n: Option<&Now>,
    meta: &std::sync::Arc<records::CarMeta>,
    sold: bool,
    since: bool,
    now: u64,
) -> ListedNow {
    let received_ms = received_of(e, c, meta);
    let old = |t: Option<u64>| t.is_none_or(|t| now.saturating_sub(t) > STALE_MS);
    let (view, state, since_ms) = match n {
        Some(n) => listed_read(e, c.id, n, meta, since, now),
        None => (std::sync::Arc::new(NowView::default()), "unknown", meta.state_since_ms.filter(|_| since)),
    };
    let stale = old(received_ms.or(view.at_ms));
    let live = if sold || !e.live_now_on(c.id) { None } else { e.live_can_last(c.id) };
    let shown = live.map(|live| {
        let mut v = NowView { state, since_ms, stale, ..NowView::clone(&view) };
        if live.age_ms <= e.inner.opts.live_now_fresh_ms {
            with_live_as(&mut v, &live, None, now, LiveMode::Overview);
        } else {
            last_live_over(&mut v, &live, now);
        }
        v
    });
    let v = shown.as_ref().unwrap_or(&view);
    let (state, since_ms, stale) = shown.as_ref().map_or((state, since_ms, stale), |v| (v.state, v.since_ms, v.stale));
    let of = |x: Option<V<f64>>| x.map(|x| x.value);
    // (its age is judged at each list: what was read of the car stands longer)
    let limit = model::off_can::max_age_ms(model::off_can::Kind::Installing);
    let installs = v.off_can.update_installing.as_ref().filter(|i| i.value && now.saturating_sub(i.at_ms) <= limit);
    let version = || v.off_can.update_version.as_ref().map(|x| x.value.clone());
    let updating = installs.filter(|_| !sold).map(|i| Updating { version: version(), at_ms: i.at_ms });
    ListedNow {
        state,
        since_ms: since_ms.filter(|_| since),
        at_ms: v.at_ms,
        received_ms,
        smo_received_ms: smo_received_of(e, c, meta),
        stale,
        soc_pct: of(v.soc_pct),
        usable_soc_pct: of(v.usable_soc_pct),
        range_km: of(v.range_km),
        ideal_range_km: of(v.ideal_range_km),
        plugged: v.charge.plugged.map(|p| p.value),
        charge_power_kw: of(v.charge.power_kw).filter(|_| !charge_ran_out(n, state)),
        updating,
    }
}

/// When a value of the Now was recorded: its own time in `times` (field name -> ms). A value with no time of its own
/// next to values that have one was kept from some older reading whose time was lost (a Now adopted without its
/// times): it must never look fresh, so it is put one [`STALE_MS`] before the Now (old for every age shown or
/// dimmed, and past the charge figures' freshness), never at the Now's own time. It is kept, not dropped: an old
/// reading still tells more than a blank, and the age says how far to trust it. A Now with no times at all (one
/// reading, or one nobody tracked per value) is as old as the Now itself, as everywhere else in this view.
fn value_time(times: &std::collections::BTreeMap<String, u64>, field: &str, at: u64) -> u64 {
    match times.get(field) {
        Some(t) => *t,
        None if times.is_empty() => at,
        None => at.saturating_sub(STALE_MS),
    }
}

/// Leaves service mode, the charge limit, climate and keep climate each to the Tesla API's word (`m`, while its
/// reading is current) once that is more than [`CAN_GIVES_WAY_MS`] newer than the car's own (`at`: when a value was
/// recorded): with the bridge offline or unplugged (as at a service visit) the last CAN word would hide what was
/// changed since, or outlast it. One the API does not give stays the car's. Service mode and Service Mode Plus go
/// together, and climate and the cabin's preconditioning, so an old half stands beside no newer word. (Sentry's and
/// someone in the car stay the car's however old: `docs/ui-api.md`.)
fn old_can_by_age(x: &mut model::SampleExtra, at: &dyn Fn(&str) -> u64, m: Option<&tesla::ApiMeta>) {
    let Some(m) = m else { return };
    let older = |f: &str| m.at_ms > at(f).saturating_add(CAN_GIVES_WAY_MS);
    if m.service_mode.is_some() && older("extra.service_mode") {
        (x.service_mode, x.service_mode_plus) = (None, None);
    }
    if m.charge_limit_soc.is_some() && older("extra.charge_limit_pct") {
        x.charge_limit_pct = None;
    }
    if m.climate_keeper_mode.is_some() && older("extra.keep_climate") {
        x.keep_climate = None;
    }
    if m.climate_on.is_some() && older("extra.climate_on") {
        (x.climate_on, x.preconditioning_cabin) = (None, None);
    }
}

/// What keeps the car awake as far as its values tell, in the order the page lists them: the car's own word (CAN)
/// first, the Tesla API's (`m`, while its reading is current) where the car sent none, as the Now's flags read them.
/// Keep accessory power, the battery's preconditioning (the Tesla API's `is_preconditioning` is the cabin's), its
/// keep-warm and doors are the car's alone; a software update that downloads the Tesla API's alone, one that installs
/// (`installs`) as the Now's `off_can.update_installing` has it. The cabin's preconditioning is one input's word with
/// its climate. Service Mode Plus stands in for service mode, never beside it.
pub(crate) fn wake_reasons(
    x: &model::SampleExtra,
    m: Option<&tesla::ApiMeta>,
    charging: bool,
    installs: bool,
) -> Vec<&'static str> {
    let on =
        |can: Option<bool>, api: fn(&tesla::ApiMeta) -> Option<bool>| can.or_else(|| m.and_then(api)) == Some(true);
    let mut out = Vec::new();
    if on(x.sentry_mode, |m| m.sentry_mode) {
        out.push("sentry");
    }
    if charging {
        out.push("charging");
    }
    match x.keep_climate.as_deref().or_else(|| m.and_then(|m| m.climate_keeper_mode.as_deref())) {
        Some("on") => out.push("keep_climate_on"),
        Some("dog") => out.push("keep_climate_dog"),
        Some("camp") => out.push("keep_climate_camp"),
        _ => {}
    }
    if on(x.user_present, |m| m.user_present) {
        out.push("user_present");
    }
    if x.accessory_power == Some(true) {
        out.push("accessory_power");
    }
    let (climate, cabin) = match x.climate_on {
        Some(_) => (x.climate_on, x.preconditioning_cabin),
        None => m.map_or((None, None), |m| (m.climate_on, m.preconditioning)),
    };
    if climate == Some(true) && cabin == Some(true) {
        out.push("preconditioning_cabin");
    }
    if x.preconditioning_battery == Some(true) {
        out.push("preconditioning_battery");
    }
    if x.keep_warm == Some(true) {
        out.push("keep_warm");
    }
    if [x.door_fl, x.door_fr, x.door_rl, x.door_rr, x.trunk_open, x.frunk_open].contains(&Some(true)) {
        out.push("door_open");
    }
    let service = x.service_mode.or_else(|| m.and_then(|m| m.service_mode));
    if service != Some(false) && on(x.service_mode_plus, |m| m.service_mode_plus) {
        out.push("service_mode_plus");
    } else if service == Some(true) {
        out.push("service_mode");
    }
    if installs || m.and_then(|m| m.software_update_status.as_deref()) == Some("downloading") {
        out.push("software_update");
    }
    out
}

/// Whether the Now shows the charge's power, volts and amps: only while the car charges or is plugged in (a car not
/// known to be plugged in has no line, whatever its charger still sends, as the couple of volts of offset it sends
/// while kept awake).
fn on_line(charging_now: bool, plugged: Option<bool>) -> bool {
    charging_now || plugged == Some(true)
}

/// Whether the Now gives reasons for keeping the car awake in state `word` ([`state_word`]): only while it is parked
/// or charging (a driving car is awake for the drive, an asleep one is not awake).
pub(crate) fn wakes_in(word: &str) -> bool {
    matches!(word, "parked" | "charging")
}

/// The car's newest values as [`wake_reasons`] reads them: the Now's time, its values, the Tesla API's newest reading
/// while it is current, and whether an update installs. None before the car's first Now, and while the car is not
/// parked or charging ([`wakes_in`], as the Now's card). (The stored samples keep none of these values, so only the
/// awake span going on at the Now's time can be given them.)
#[allow(clippy::type_complexity)]
pub(crate) fn wake_values_now(
    e: &Engine,
    car: CarId,
) -> QResult<Option<(u64, model::SampleExtra, Option<tesla::ApiMeta>, bool)>> {
    let db = e.db();
    let Some(mut n) = db.entry(car)?.and_then(super::possible::now_of) else {
        return Ok(None);
    };
    if !wakes_in(state_now(e, car, Some(&n))?.state) {
        return Ok(None);
    }
    let api = records::api_meta(db, car, model::Input::TeslaApi)?.meta;
    let m = Some(api).filter(|m| api_current(m, n.at_ms));
    let times = records::now_at(db, car)?;
    old_can_by_age(&mut n.sample.extra, &|f: &str| value_time(&times, f, n.at_ms), m.as_ref());
    let installs = off_can_now(e, car, now_ms())?.update_installing.is_some_and(|i| i.value);
    Ok(Some((n.at_ms, n.sample.extra, m, installs)))
}

/// The reasons a parked spell still going is kept awake by ([`wake_reasons`], no charge: a spell holds none), while the
/// car's newest values are a few minutes old at most (a car that sends nothing is asleep, and its last values are no
/// reason now).
pub(crate) fn parked_reasons_now(e: &Engine, car: CarId) -> QResult<Vec<&'static str>> {
    const FRESH_MS: u64 = 10 * 60_000;
    Ok(match wake_values_now(e, car)? {
        Some((at, x, m, installs)) if now_ms().saturating_sub(at) <= FRESH_MS => {
            wake_reasons(&x, m.as_ref(), false, installs)
        }
        _ => Vec::new(),
    })
}

/// The car's Now, its tyre placard for the car's build read as `read` says: [`BuildRead::Kept`] for the Now sent
/// on the live stream and `/now` (nothing decoded or written, so a send never decodes a log nor waits on a write;
/// the stream and `/now` read it alike, so they always agree), [`BuildRead::Fresh`] to bring the build up to date.
///
/// [`BuildRead::Kept`]: super::vehicle::BuildRead::Kept
/// [`BuildRead::Fresh`]: super::vehicle::BuildRead::Fresh
pub fn now_view(e: &Engine, car: CarId, read: super::vehicle::BuildRead) -> QResult<NowView> {
    let c = car_of(e, car)?;
    let db = e.db();
    // (each value at the time it was recorded: a value kept from an older log keeps its own time)
    let crate::live::NowRead { now: n, at: mut times, mut from } = e.now_read(car)?;
    let meta = records::meta(db, car)?;
    // when the newest data arrived: SMO's newest log, or the Tesla API's newest reading
    let received_ms = received_of(e, &c, &meta);
    let now = now_ms();
    let mut s: Sample = n.as_ref().map(|n| n.sample.clone()).unwrap_or_default();
    s.odometer_km = possible_odometer(s.odometer_km);
    let at = n.as_ref().map_or(0, |n| n.at_ms);
    // (a Now stored before that rule, of a car asleep since)
    crate::pipeline::stands_in_park(&mut s, &mut times, &mut from);
    let origin = |f: &str| from.get(f).map_or(model::Origin::Smo, |i| model::Origin::from(*i));
    let t = |f: &str| At(value_time(&times, f, at), origin(f));
    let tm = |f: &str| t(f).0;
    // SMO's newest value in the Now: the car's newest CAN data
    let smo_last = newest_can_ms(n.as_ref(), &times, &from);
    // (a car set to the legacy set keeps none its logs gave under another)
    let lv = s.extra.thermal.as_deref().filter(|_| dbc::Profile::from_name(c.profile().dbc_name()) == LV_CELLS_SET);
    let (lv_cells, lv_at_ms) = match lv.and_then(|t| lv_word(t, false)) {
        Some((w, at)) => (w.filter(|_| !lv_old(at, smo_last)), Some(at)),
        None => (None, None),
    };
    // a CAN-only reading ([`model::CAN_READINGS`]) is the car's current one while it is no more than
    // [`model::CAN_READING_STALE_MS`] older than the car's newest CAN data, as Sentry Six Manager shows them: past
    // that the car stopped sending it (the pipeline clears it as newer CAN data comes; this covers a Now kept from
    // before), and its old figure is not given, rather than dimmed with its age
    let can = |x: Option<f64>, d: i32, f: &str| {
        let at = t(f);
        vf(x.filter(|_| smo_last.is_none_or(|l| at.0.saturating_add(model::CAN_READING_STALE_MS) >= l)), d, at)
    };
    // a charge port pin colder than any reads ([`timeline::CHARGE_PIN_MIN_C`]): the car's raw 0, which a Now stored
    // before the pins' raw 0 was no reading may still hold, is dropped when it is read
    let pin = |c: Option<f64>| c.filter(|c| *c >= timeline::CHARGE_PIN_MIN_C);
    // the coolant's inlets the same way ([`timeline::COOLANT_MIN_C`])
    let coolant = |c: Option<f64>| c.filter(|c| *c >= timeline::COOLANT_MIN_C);
    // each API input's newest values beside its samples, while they are the car's newest, in the order inputs win
    let mut beside: Vec<(At, tesla::ApiMeta)> = Vec::new();
    for input in model::Input::apis() {
        let meta = records::api_meta(db, car, input)?.meta;
        if api_current(&meta, at) {
            beside.push((api_at(&meta, input), meta));
        }
    }
    // the Tesla API's alone give the charge limit, the flags and the rest
    let api = records::api_meta(db, car, model::Input::TeslaApi)?;
    let api_at = api_at(&api.meta, model::Input::TeslaApi);
    let m = Some(&api.meta).filter(|m| api_current(m, at));
    let driving = n.as_ref().is_some_and(drives_now);
    // (before the flags, the reasons and the live stream's basis are made of them, so all three agree)
    let agreed = agreed(&mut s, driving, at, &t, m);
    // a value more than one input gives: the first input's with one (the Tesla API's, then local TeslaMate's)
    let first = |get: &dyn Fn(&tesla::ApiMeta) -> Option<f64>, d: i32| {
        beside.iter().find_map(|(at, meta)| vf(get(meta), d, *at))
    };
    let StateNow { state, spans, drive, charge: current_charge, provisional, since_ms, here_since_ms } =
        state_now(e, car, n.as_ref())?;
    let places = e.places();
    let location = match (s.lat, s.lon) {
        (Some(lat), Some(lon)) => Some(Location {
            lat: vf(Some(lat), 6, t("lat")),
            lon: vf(Some(lon), 6, t("lon")),
            accuracy_m: vf(s.gps_accuracy_m, 1, t("gps_accuracy_m")),
            elevation_m: vf(s.elevation_m, 0, t("elevation_m")),
            heading_deg: vf(s.extra.heading_deg, 0, t("extra.heading_deg"))
                .or_else(|| m.and_then(|m| vf(m.heading_deg, 0, api_at))),
            place: places.place_at(lat, lon).map(|p| PlaceBrief { id: place_ref(p.id), name: p.name.clone() }),
            address: None,
        }),
        _ => None,
    };
    let drive_odometer_km = match &drive {
        Some(d) => d.start_odometer_km,
        None => {
            provisional.as_ref().filter(|a| a.doing == crate::live::Doing::Driving).and_then(|a| a.start_odometer_km)
        }
    };
    // how far it came by the odometer, where a car can have come so far since
    let driven = |start_ms: u64, start_km: Option<f64>| {
        let ms = at.saturating_sub(start_ms);
        s.odometer_km.zip(start_km).and_then(|(now, start)| super::possible::driven(start, now, ms))
    };
    let drive = drive
        .map(|d| DriveNow {
            drive_id: d.id.to_string(),
            start_ms: d.start_ms,
            distance_km: r(driven(d.start_ms, d.start_odometer_km).or(d.distance_km), 3),
            energy_kwh: r(d.energy_used_kwh, 3),
            provisional: false,
        })
        // (a drive the history has no row of yet: its id is the one the row gets, from where it starts)
        .or_else(|| {
            provisional.as_ref().filter(|a| a.doing == crate::live::Doing::Driving).map(|a| DriveNow {
                drive_id: timeline::drive_id(car, a.start_ms).to_string(),
                start_ms: a.start_ms,
                distance_km: r(driven(a.start_ms, a.start_odometer_km), 3),
                energy_kwh: None,
                provisional: true,
            })
        });
    let charging = s.charging == Some(true);
    let charge_id = current_charge.as_ref().map(|ch| ch.id.to_string());
    // the buses: those of the newest awake span while the car is awake, else none
    let awake_now = matches!(state, "driving" | "charging" | "parked");
    let online = spans.iter().find(|s| s.state == State::Online);
    let buses = match (spans.first(), online) {
        (None, _) => Vec::new(),
        (Some(newest), online) => {
            let on = |bus: &str| awake_now && online.is_some_and(|s| s.buses.iter().any(|b| b == bus));
            let at = Some(if awake_now { online.map_or(newest.end_ms, |s| s.end_ms) } else { newest.end_ms });
            vec![
                Bus { bus: "vehicle", awake: on("can0"), at_ms: at },
                Bus { bus: "chassis", awake: on("can1"), at_ms: at },
            ]
        }
    };
    let Agreed { plugged, status, charging_now, .. } = agreed;
    let can_limit = vf(s.extra.charge_limit_pct, 0, t("extra.charge_limit_pct"));
    let limit_pct = can_limit.or_else(|| m.and_then(|m| vf(m.charge_limit_soc, 0, api_at)));
    // (the Tesla API's limit however old: past_limit judges its age against the %)
    let newest_limit =
        [can_limit, vf(api.meta.charge_limit_soc, 0, api_at)].into_iter().flatten().max_by_key(|l| l.at_ms);
    // (while the car does not charge, the charge's figures are all null: a time to full the car still sends after
    // the charge ended, or before it starts, is no time to full; nor while the card says it does not, as once the
    // last sign of charging of a car whose buses went quiet has run out and its word turned asleep)
    let (added, to_full_kwh, to_full_min, finish_ms, eta) = if charging_now && state == "charging" {
        charge_figures(
            e,
            car,
            &ChargeCtx {
                s: &s,
                now,
                at,
                current: current_charge.as_ref(),
                limit: limit_pct,
                newest_limit,
                soc_at: tm("soc"),
                time_at: t("extra.time_to_full_min"),
                to_go_at: t("extra.energy_to_charge_kwh"),
                api_added: first(&|m| m.charge_energy_added_kwh, 2),
                api_min: m.and_then(|m| vf(m.minutes_to_full_charge, 0, api_at)),
            },
        )?
    } else {
        (None, None, None, None, charge_eta::Eta::default())
    };
    let line = on_line(charging_now, plugged.as_ref().map(|p| p.value));
    let mut charge = ChargeNow {
        status,
        plugged,
        kind: v(s.charge_kind.map(kind_word), t("charge_kind")),
        power_kw: vf(s.charge_power_kw.filter(|_| line), 1, t("charge_power_kw")),
        volts_v: vf(s.charger_voltage_v.filter(|_| line), 0, t("charger_voltage_v")),
        // (an API input gives 0 A in a DC charge: it reads the AC side's alone)
        amps_a: vf(
            s.charger_current_a.filter(|a| line && !(charging && *a == 0.0 && s.charge_kind == Some(ChargeKind::Dc))),
            1,
            t("charger_current_a"),
        ),
        phases: vf(s.extra.charger_phases, 0, t("extra.charger_phases")),
        pilot_a: vf(s.extra.charge_current_limit_a, 1, t("extra.charge_current_limit_a")),
        limit_source: v(
            s.extra.charge_limit_source.as_deref().and_then(limit_source_word),
            t("extra.charge_limit_source"),
        ),
        added_kwh: added.map(|(k, at)| V { value: k, at_ms: at.0, origin: at.1 }),
        limit_pct,
        target_pct: eta.target_pct,
        to_full_kwh: to_full_kwh.map(|(k, at)| V { value: k, at_ms: at.0, origin: at.1 }),
        to_full_kwh_basis: eta.to_add_basis.map(charge_eta::ToAddBasis::word),
        to_full_min: to_full_min.map(|(m, at)| V { value: m, at_ms: at.0, origin: at.1 }),
        to_full_basis: eta.basis.map(charge_eta::Basis::word),
        finish_ms,
        charge_id,
    };
    // (what the charge ran on goes with it, as on MQTT: [`put_word`])
    if charge_ran_out(n.as_ref(), state) {
        charge.status = charge.status.filter(|w| w.value != "charging");
        (charge.kind, charge.limit_source) = (None, None);
        (charge.power_kw, charge.volts_v, charge.amps_a) = (None, None, None);
        (charge.phases, charge.pilot_a) = (None, None);
    }
    // (only while the car is awake and not driving: the same values the flags show, never their spell's age, so the
    // card and the flags never disagree)
    let (off_can, installs_since) = off_can_with(e, car, now, n.as_ref(), &times, &from)?;
    let installs = installs_since.is_some();
    let reasons = if wakes_in(state) { wake_reasons(&s.extra, m, charging, installs) } else { Vec::new() };
    // (the consumption also when the Now has no energy left: the live stream's may come)
    let wh_km = recent_wh_km(e, car, at)?;
    let est_range = s.energy_remaining_kwh.zip(wh_km).map(|(kwh, w)| range_left_km(kwh, s.extra.buffer_kwh, w));
    let tyres = tyres_shown(e, car, &s, read)?;
    let recommended = |kpa: f64, field: &str| {
        let src = tyres.as_ref().map(|t| t.recommended.source);
        match src {
            Some(super::fleet::TyreSource::Can) => {
                let at = t(field);
                Recommended { value: kpa, at_ms: Some(at.0), sources: vec![at.1.into()] }
            }
            _ => Recommended { value: kpa, at_ms: None, sources: Vec::new() },
        }
    };
    // the software the car runs: the newest update's version
    let update = newest_update(e, car, off_can.version.as_ref())?.flatten();
    let api_version = api_version(&off_can, update.as_ref());
    // (the count of changes told read before the integrations' word: a change told meanwhile makes this Now one to
    // make again once it is sent)
    let (set_up_epoch, set_up) = e.api_inputs_set_up_at(car);
    let flag_vals = {
        // the car's own word (CAN) first, the Tesla API's while its reading is current (service mode's and the charge
        // port's: [`agreed`])
        let x = &s.extra;
        let can = |value: Option<bool>, f: &str| v(value, t(&format!("extra.{f}")));
        FlagVals {
            sentry: can(x.sentry_mode, "sentry_mode").or_else(|| m.and_then(|m| v(m.sentry_mode, api_at))),
            service_mode: agreed.service_mode,
            service_mode_plus: agreed.service_mode_plus,
            user_present: can(x.user_present, "user_present").or_else(|| m.and_then(|m| v(m.user_present, api_at))),
            keep_climate: v(x.keep_climate.clone(), t("extra.keep_climate"))
                .or_else(|| m.and_then(|m| v(m.climate_keeper_mode.clone(), api_at))),
            climate: v(x.climate_on.map(|on| climate_word(on, x.preconditioning_cabin)), t("extra.climate_on"))
                .or_else(|| m.and_then(|m| v(m.climate_on.map(|on| climate_word(on, m.preconditioning)), api_at))),
            // (the car's alone: the Tesla API's `is_preconditioning` is the cabin's, in `climate`)
            battery_preconditioning: can(x.preconditioning_battery, "preconditioning_battery"),
            keep_warm: can(x.keep_warm, "keep_warm"),
            battery_health_test: super::health_test::now_flag(e, car)?,
            accessory_power: can(x.accessory_power, "accessory_power"),
            power_state: v(x.power_state.clone(), t("extra.power_state")),
            parking_brake: can(x.parking_brake, "parking_brake"),
            tow_mode: can(x.tow_mode, "tow_mode"),
            trailer: v(x.trailer.clone(), t("extra.trailer")),
            lights: can(x.lights_on, "lights_on"),
            turn_left: can(x.turn_left, "turn_left"),
            turn_right: can(x.turn_right, "turn_right"),
            doors: [
                can(x.door_fl, "door_fl"),
                can(x.door_fr, "door_fr"),
                can(x.door_rl, "door_rl"),
                can(x.door_rr, "door_rr"),
            ],
            trunk: can(x.trunk_open, "trunk_open"),
            frunk: can(x.frunk_open, "frunk_open"),
            charge_port_open: agreed.charge_port_open,
            display_on: can(x.display_on, "display_on"),
        }
    };
    let last_known = if n.is_none() {
        let any = crate::live::ReadFor::default();
        e.live_read_or_blank(car, "last known", any, || super::last_known::last_known(e, car))?.flatten()
    } else {
        None
    };
    Ok(NowView {
        car: CarRef(car),
        time_zone: c.time_zone.clone(),
        state,
        since_ms,
        here_since_ms,
        at_ms: n.as_ref().map(|n| n.at_ms),
        last_known,
        received_ms,
        smo_received_ms: smo_received_of(e, &c, &meta),
        delay_s: received_ms.zip(n.as_ref().map(|n| n.at_ms)).map(|(rcv, a)| rcv.saturating_sub(a) as f64 / 1000.0),
        stale: received_ms.is_none_or(|rcv| now.saturating_sub(rcv) > STALE_MS),
        inputs: {
            // each live input with its newest value: SMO's from its values in the Now, the API's from its newest
            // reading. An API input only while it is set up for the car now (an account or a local TeslaMate removed
            // or paused, or its vehicle unmatched, is no live input any more, however new its last data; one set up
            // whose car sleeps stays, with its old time); not known (no word from the integrations): each with data
            let mut v = Vec::new();
            if let Some(t) = smo_last.filter(|_| n.is_some()) {
                let received_ms = smo_received_of(e, &c, &meta);
                v.push(InputNow { input: model::Origin::Smo.into(), last_ms: Some(t), received_ms });
            }
            for i in model::Input::apis().filter(|i| set_up.is_none_or(|s| s.contains(*i))) {
                let (last, received) = meta.api_times(i);
                // (not one noted while the server's clock was ahead)
                let heard = [received, e.inner.live.arrived_of(car, i)].into_iter().flatten();
                let received = heard.filter(|&t| !ingest::contacts::ahead(t, now)).max();
                // (data the fast path saw first counts from the Now's values of that input)
                let last =
                    last.max(times.iter().filter(|(f, _)| from.get(f.as_str()) == Some(&i)).map(|(_, t)| *t).max());
                if let Some(t) = last {
                    v.push(InputNow { input: model::Origin::from(i).into(), last_ms: Some(t), received_ms: received });
                }
            }
            // in the order the car's inputs win in
            let order = e.source_order(car);
            v.sort_by_key(|x| model::Input::from_word(x.input.kind).map_or(usize::MAX, |i| order.rank(i)));
            v
        },
        set_up_epoch,
        buses,
        driving,
        gear: v(s.gear.map(gear_word), t("gear")),
        speed_kph: vf(s.speed_kmh, 1, t("speed_kmh")),
        power_kw: vf(s.battery_power_kw, 1, t("battery_power_kw")),
        // the car's own figure alone, at its own time (the screen's, else an API's `battery_level`); none: "—"
        soc_pct: vf(s.car_soc(), 1, t("soc")),
        soc_bms_pct: vf(s.soc_bms, 1, t("soc_bms")),
        // what can be used now (the car's own, else worked out from the pack's energies, else an API input's): the
        // Now's alone, as the list of cars and the Battery page read it, so all three agree. To two decimals: the
        // pages show a whole %, and 78.46 sent as 78.5 would be rounded twice, to 79
        usable_soc_pct: usable_beside(vf(usable_of(&s), 2, t("extra.usable_soc")), vf(s.car_soc(), 1, t("soc"))),
        range_km: vf(possible_range(s.range_km), 1, t("range_km")),
        ideal_range_km: vf(possible_range(s.ideal_range_km), 1, t("ideal_range_km")),
        est_range_km: vf(est_range, 1, t("energy_remaining_kwh")),
        est_basis: est_range.map(|_| "wh_per_km_30d"),
        car_est_range_km: first(&|m| m.est_range_km, 1),
        energy_remaining_kwh: vf(s.energy_remaining_kwh, 2, t("energy_remaining_kwh")),
        odometer_km: vf(s.odometer_km, 3, t("odometer_km")),
        outside_c: vf(s.outside_temp_c, 1, t("outside_temp_c")),
        cabin_c: vf(s.inside_temp_c, 1, t("inside_temp_c")),
        battery_c: vf(s.battery_temp_c, 1, t("battery_temp_c")),
        battery_inlet_c: can(coolant(s.extra.battery_inlet_c), 1, "extra.battery_inlet_c"),
        powertrain_inlet_c: can(coolant(s.extra.powertrain_inlet_c), 1, "extra.powertrain_inlet_c"),
        rear_motor_kw: can(s.extra.rear_motor_kw, 1, "extra.rear_motor_kw"),
        front_motor_kw: can(s.extra.front_motor_kw, 1, "extra.front_motor_kw"),
        rear_motor_c: can(s.extra.rear_motor_c, 1, "extra.rear_motor_c"),
        front_motor_c: can(s.extra.front_motor_c, 1, "extra.front_motor_c"),
        rear_magnet_c: can(s.extra.rear_magnet_c, 1, "extra.rear_magnet_c"),
        front_magnet_c: can(s.extra.front_magnet_c, 1, "extra.front_magnet_c"),
        rear_inverter_c: can(s.extra.rear_inverter_c, 1, "extra.rear_inverter_c"),
        front_inverter_c: can(s.extra.front_inverter_c, 1, "extra.front_inverter_c"),
        // (a pin of -55 °C in a Now stored before is the car's raw 0, no reading: dropped here, never shown; the
        // history keeps no pins, so the stored Now is the only place one was kept and no rebuild is needed)
        charge_pin1_c: can(pin(s.extra.charge_pin1_c), 1, "extra.charge_pin1_c"),
        charge_pin2_c: can(pin(s.extra.charge_pin2_c), 1, "extra.charge_pin2_c"),
        charge_pin3_c: can(pin(s.extra.charge_pin3_c), 1, "extra.charge_pin3_c"),
        lv_dcdc_a: can(s.extra.lv_dcdc_a, 1, "extra.lv_dcdc_a"),
        // (to the hundredth as lv_v, and the 12 V battery's current to its 5 mA step: its state turns on 0.2 A, so a
        // tenth would read 0.15 A as 0.2)
        lv_dcdc_v: can(s.extra.lv_dcdc_v, 2, "extra.lv_dcdc_v"),
        lv_battery_a: can(s.extra.lv_battery_a, 3, "extra.lv_battery_a"),
        set_speed_kph: can(s.extra.set_speed_kph, 1, "extra.set_speed_kph"),
        speed_limit_kph: can(s.extra.speed_limit_kph, 1, "extra.speed_limit_kph"),
        bricks: bricks_view(s.extra.bricks.as_deref(), smo_last),
        setpoint_left_c: can(s.extra.setpoint_left_c, 1, "extra.setpoint_left_c"),
        setpoint_right_c: can(s.extra.setpoint_right_c, 1, "extra.setpoint_right_c"),
        lv_v: vf(s.lv_voltage_v, 2, t("lv_voltage_v")),
        lv_cells,
        pack_v: vf(super::series::pack_volts(&s), 1, t("battery_voltage_v")),
        // (`+ 0.0`: no -0 A)
        pack_a: vf(s.battery_current_a.map(|a| -a + 0.0), 1, t("battery_current_a")),
        location,
        tyres_kpa: [0, 1, 2, 3].map(|i| v(kpa(s.tpms_bar[i]), t("tpms_bar"))),
        tyres_slots_mapped: s.extra.tires_mapped == Some(true),
        // (their order is the pressures' only while those are SMO's: an API input's name the wheels)
        tyres_c: [0, 1, 2, 3]
            .map(|i| can(s.extra.tire_temp_c[i], 0, "extra.tire_temp_c").filter(|_| !from.contains_key("tpms_bar"))),
        tyres_battery_v: [0, 1, 2, 3].map(|i| vf(s.extra.tire_battery_v[i], 2, t(model::tire_battery_field(i)))),
        tyre_recommended_kpa: tyres
            .as_ref()
            .map(|x| recommended(x.recommended.front_kpa, "extra.tire_recommended_front_bar")),
        tyre_recommended_rear_kpa: tyres
            .as_ref()
            .map(|x| recommended(x.recommended.rear_kpa, "extra.tire_recommended_rear_bar")),
        tyre_recommended_source: tyres.as_ref().map(|x| x.recommended.source.word()),
        tyre_recommended_wheel_in: tyres.as_ref().and_then(|x| x.recommended.wheel_in),
        tyre_recommended_wheel_from: tyres.as_ref().and_then(|x| x.recommended.wheel_from),
        tyre_recommended_wheel_guess: tyres.as_ref().and_then(|x| x.recommended.wheel_guess),
        tyre_low: v(tyres.as_ref().and_then(|x| x.low), t("tpms_bar")),
        flags: flags_json(&flag_vals),
        charge,
        drive,
        awake_reasons: reasons,
        software: match api_version {
            Some(v) => Software {
                version: Some(v.value.clone()),
                version_source: Some(model::Origin::from(v.input).kind()),
                version_since_ms: update
                    .as_ref()
                    .map(|n| &n.update)
                    .filter(|u| u.version.is_empty() || super::software::agree(&u.version, &v.value))
                    .map(|u| u.end_ms.unwrap_or(u.start_ms)),
                changed_since_ms: None,
            },
            None => {
                let named = update.as_ref().filter(|n| !n.update.version.is_empty());
                // not named yet: the last named version, or the car settings' typed one, as `/updates` says
                let fallback = update.as_ref().filter(|_| named.is_none()).and_then(|n| n.fallback.as_ref());
                Software {
                    version: named.map(|n| n.update.version.clone()).or_else(|| fallback.map(|f| f.0.clone())),
                    version_source: named.and_then(|n| n.source).or_else(|| fallback.and_then(|f| f.1)),
                    version_since_ms: match fallback {
                        Some(f) => f.2,
                        None => update.as_ref().map(|n| n.update.end_ms.unwrap_or(n.update.start_ms)),
                    },
                    // the car's modules changed and no source named the version yet
                    changed_since_ms: update
                        .as_ref()
                        .filter(|n| n.fingerprint && named.is_none())
                        .map(|n| n.update.end_ms.unwrap_or(n.update.start_ms)),
                }
            }
        },
        off_can: OffCanView { update_gone: super::offers::recent_gone(e, car, now), ..OffCanView::from(&off_can) },
        live: None,
        live_basis: LiveBasis {
            s: s.clone(),
            limit: limit_pct,
            newest_limit,
            soc_at: tm("soc"),
            time_at: Some(t("extra.time_to_full_min")),
            to_go_at: Some(t("extra.energy_to_charge_kwh")),
            api_added: first(&|m| m.charge_energy_added_kwh, 2),
            api_min: m.and_then(|m| vf(m.minutes_to_full_charge, 0, api_at)),
            current: current_charge,
            flags: flag_vals,
            api: m.cloned(),
            installs_since,
            wh_km,
            drive_odometer_km,
            lv_at_ms,
        },
    })
}

/// The usable % of a sample, a car's Now's or the live stream's: one of 0 while the battery % is well above it, as in a
/// charge that has just begun, is no reading, not a usable battery of 0 %. (A stored Now has one only where it goes
/// with its battery %, [`crate::rank::usable_beside`].)
pub(crate) fn usable_of(s: &Sample) -> Option<f64> {
    s.extra.usable_soc.filter(|u| *u >= 1.0 || s.car_soc().is_none_or(|p| p < 5.0))
}

/// The usable % where it goes with the battery % shown beside it ([`crate::rank::usable_beside`]), else none.
fn usable_beside(usable: Option<V<f64>>, soc: Option<V<f64>>) -> Option<V<f64>> {
    let of = |v: V<f64>| (v.value, v.at_ms, v.origin);
    usable.filter(|u| soc.is_none_or(|s| crate::rank::usable_beside(of(*u), of(s))))
}

/// One value the live stream carries: how a live sample gives it, where it goes in a Now, and to how many decimals (as
/// [`now_view`] rounds it).
type LiveGet = fn(&Sample) -> Option<f64>;
type LiveSlot = fn(&mut NowView) -> &mut Option<V<f64>>;

/// The live sample's charge line figures only while something can be on it, as [`now_view`]'s ([`on_line`]): while
/// the car charges or is plugged in.
fn live_on_line(s: &Sample) -> bool {
    s.charging == Some(true) || live_status(s) == Some("charging") || s.extra.plugged_in == Some(true)
}

/// The numbers the live stream carries, each as [`now_view`] reads it from a sample. Their place in this list is their
/// bit in [`live_seen`] (then [`LIVE_WORDS`]', [`LIVE_FLAGS`]', [`LIVE_TEXTS`]' and the tyres').
const LIVE_VALUES: &[(LiveGet, LiveSlot, i32)] = &[
    (|s| s.speed_kmh, |n| &mut n.speed_kph, 1),
    (|s| s.battery_power_kw, |n| &mut n.power_kw, 1),
    (|s| s.car_soc(), |n| &mut n.soc_pct, 1),
    (|s| possible_range(s.range_km), |n| &mut n.range_km, 1),
    (|s| possible_range(s.ideal_range_km), |n| &mut n.ideal_range_km, 1),
    (|s| s.energy_remaining_kwh, |n| &mut n.energy_remaining_kwh, 2),
    (|s| s.battery_temp_c, |n| &mut n.battery_c, 1),
    (|s| s.outside_temp_c, |n| &mut n.outside_c, 1),
    (|s| s.inside_temp_c, |n| &mut n.cabin_c, 1),
    (|s| s.extra.battery_inlet_c.filter(|c| *c >= timeline::COOLANT_MIN_C), |n| &mut n.battery_inlet_c, 1),
    (|s| s.extra.powertrain_inlet_c.filter(|c| *c >= timeline::COOLANT_MIN_C), |n| &mut n.powertrain_inlet_c, 1),
    (|s| s.extra.rear_motor_kw, |n| &mut n.rear_motor_kw, 1),
    (|s| s.extra.front_motor_kw, |n| &mut n.front_motor_kw, 1),
    (|s| s.extra.rear_motor_c, |n| &mut n.rear_motor_c, 1),
    (|s| s.extra.front_motor_c, |n| &mut n.front_motor_c, 1),
    (|s| s.extra.lv_dcdc_a, |n| &mut n.lv_dcdc_a, 1),
    (|s| s.extra.lv_dcdc_v, |n| &mut n.lv_dcdc_v, 2),
    (|s| s.extra.lv_battery_a, |n| &mut n.lv_battery_a, 3),
    (|s| s.extra.set_speed_kph, |n| &mut n.set_speed_kph, 1),
    (|s| s.extra.speed_limit_kph, |n| &mut n.speed_limit_kph, 1),
    (|s| s.lv_voltage_v, |n| &mut n.lv_v, 2),
    (super::series::pack_volts, |n| &mut n.pack_v, 1),
    // (the Now's pack current is positive into the pack, the samples' out of it; `+ 0.0`: no -0 A)
    (|s| s.battery_current_a.map(|a| -a + 0.0), |n| &mut n.pack_a, 1),
    (|s| s.charge_power_kw, |n| &mut n.charge.power_kw, 1),
    (|s| s.extra.charge_limit_pct, |n| &mut n.charge.limit_pct, 0),
    (|s| s.soc_bms, |n| &mut n.soc_bms_pct, 1),
    (usable_of, |n| &mut n.usable_soc_pct, 2),
    (|s| possible_odometer(s.odometer_km), |n| &mut n.odometer_km, 3),
    (|s| s.extra.rear_magnet_c, |n| &mut n.rear_magnet_c, 1),
    (|s| s.extra.front_magnet_c, |n| &mut n.front_magnet_c, 1),
    (|s| s.extra.rear_inverter_c, |n| &mut n.rear_inverter_c, 1),
    (|s| s.extra.front_inverter_c, |n| &mut n.front_inverter_c, 1),
    (|s| s.extra.charge_pin1_c.filter(|c| *c >= timeline::CHARGE_PIN_MIN_C), |n| &mut n.charge_pin1_c, 1),
    (|s| s.extra.charge_pin2_c.filter(|c| *c >= timeline::CHARGE_PIN_MIN_C), |n| &mut n.charge_pin2_c, 1),
    (|s| s.extra.charge_pin3_c.filter(|c| *c >= timeline::CHARGE_PIN_MIN_C), |n| &mut n.charge_pin3_c, 1),
    (|s| s.extra.setpoint_left_c, |n| &mut n.setpoint_left_c, 1),
    (|s| s.extra.setpoint_right_c, |n| &mut n.setpoint_right_c, 1),
    (|s| s.charger_voltage_v.filter(|_| live_on_line(s)), |n| &mut n.charge.volts_v, 0),
    (|s| s.charger_current_a.filter(|_| live_on_line(s)), |n| &mut n.charge.amps_a, 1),
    (|s| s.extra.charger_phases, |n| &mut n.charge.phases, 0),
    (|s| s.extra.charge_current_limit_a, |n| &mut n.charge.pilot_a, 1),
];

/// The odometer's place in [`LIVE_VALUES`]. The car sends it only while awake and on the move (UI_odometer, 0x3B6), and
/// it does not change while parked: when the stream stops giving it, the deck keeps the Now's own odometer rather than
/// showing none.
const ODOMETER_AT: usize = 27;

/// The words the live stream carries (the gear, the charge status, ...), as [`LIVE_VALUES`].
type WordGet = fn(&Sample) -> Option<&'static str>;
type WordSlot = fn(&mut NowView) -> &mut Option<V<&'static str>>;
const LIVE_WORDS: &[(WordGet, WordSlot)] = &[
    (|s| s.gear.map(gear_word), |n| &mut n.gear),
    (live_status, |n| &mut n.charge.status),
    (|s| s.charge_kind.map(kind_word), |n| &mut n.charge.kind),
    (|s| s.extra.charge_limit_source.as_deref().and_then(limit_source_word), |n| &mut n.charge.limit_source),
    (
        |s| s.extra.climate_on.map(|on| climate_word(on, s.extra.preconditioning_cabin)),
        |n| &mut n.live_basis.flags.climate,
    ),
];

/// The yes-or-no values the live stream carries: the sample's own field (read, and set in what keeps the car awake:
/// [`wake_reasons`]) and where it goes in a Now (the flags, the charge cable).
type FlagField = fn(&mut model::SampleExtra) -> &mut Option<bool>;
type FlagSlot = fn(&mut NowView) -> &mut Option<V<bool>>;
const LIVE_FLAGS: &[(FlagField, FlagSlot)] = &[
    (|x| &mut x.plugged_in, |n| &mut n.charge.plugged),
    (|x| &mut x.sentry_mode, |n| &mut n.live_basis.flags.sentry),
    (|x| &mut x.service_mode, |n| &mut n.live_basis.flags.service_mode),
    (|x| &mut x.service_mode_plus, |n| &mut n.live_basis.flags.service_mode_plus),
    (|x| &mut x.user_present, |n| &mut n.live_basis.flags.user_present),
    (|x| &mut x.preconditioning_battery, |n| &mut n.live_basis.flags.battery_preconditioning),
    (|x| &mut x.keep_warm, |n| &mut n.live_basis.flags.keep_warm),
    (|x| &mut x.accessory_power, |n| &mut n.live_basis.flags.accessory_power),
    (|x| &mut x.parking_brake, |n| &mut n.live_basis.flags.parking_brake),
    (|x| &mut x.tow_mode, |n| &mut n.live_basis.flags.tow_mode),
    (|x| &mut x.lights_on, |n| &mut n.live_basis.flags.lights),
    (|x| &mut x.turn_left, |n| &mut n.live_basis.flags.turn_left),
    (|x| &mut x.turn_right, |n| &mut n.live_basis.flags.turn_right),
    (|x| &mut x.door_fl, |n| &mut n.live_basis.flags.doors[0]),
    (|x| &mut x.door_fr, |n| &mut n.live_basis.flags.doors[1]),
    (|x| &mut x.door_rl, |n| &mut n.live_basis.flags.doors[2]),
    (|x| &mut x.door_rr, |n| &mut n.live_basis.flags.doors[3]),
    (|x| &mut x.trunk_open, |n| &mut n.live_basis.flags.trunk),
    (|x| &mut x.frunk_open, |n| &mut n.live_basis.flags.frunk),
    (|x| &mut x.charge_port_open, |n| &mut n.live_basis.flags.charge_port_open),
    (|x| &mut x.display_on, |n| &mut n.live_basis.flags.display_on),
];

/// The texts the live stream carries (keep climate, the power state, the trailer), as [`LIVE_FLAGS`].
type TextField = fn(&mut model::SampleExtra) -> &mut Option<String>;
type TextSlot = fn(&mut NowView) -> &mut Option<V<String>>;
const LIVE_TEXTS: &[(TextField, TextSlot)] = &[
    (|x| &mut x.keep_climate, |n| &mut n.live_basis.flags.keep_climate),
    (|x| &mut x.power_state, |n| &mut n.live_basis.flags.power_state),
    (|x| &mut x.trailer, |n| &mut n.live_basis.flags.trailer),
];

const WORDS_BIT: usize = LIVE_VALUES.len();
const FLAGS_BIT: usize = WORDS_BIT + LIVE_WORDS.len();
const TEXTS_BIT: usize = FLAGS_BIT + LIVE_FLAGS.len();
/// The four tyres' pressures, then their temperatures.
const TYRES_BIT: usize = TEXTS_BIT + LIVE_TEXTS.len();
const _: () = assert!(TYRES_BIT + 8 <= 127);

/// Beside the values' bits in [`crate::live_can::LiveCanNow`]'s `seen`: the stream itself carried the change to what
/// the car does now (it came well after the stream's first frames), so its `doing_since_ms` is when the car stopped,
/// say, and not only since when the stream has said so.
pub(crate) const SEEN_DOING_CHANGED: u128 = 1 << 127;

/// The charge status word a live sample gives: the BMS's own word, else charging, or unplugged when it does not charge
/// and says the cable is out or (the cable not said) that the car drives. Not charging alone is no word, as in
/// [`now_view`].
fn live_status(s: &Sample) -> Option<&'static str> {
    let word = s.extra.charge_status.as_deref().and_then(charge_status_word);
    word.or_else(|| match (s.charging, s.extra.plugged_in) {
        (Some(true), _) => Some("charging"),
        (Some(false), Some(false)) => Some("disconnected"),
        (Some(false), None) if crate::live::drives(s.gear, s.speed_kmh, s.charging) => Some("disconnected"),
        _ => None,
    })
}

/// A live sample's tyre pressures (kPa) and temperatures (°C), in its order ([`model::SampleExtra::tires_mapped`]).
fn live_tyres(s: &Sample) -> ([Option<f64>; 4], [Option<f64>; 4]) {
    (s.tpms_bar.map(kpa), s.extra.tire_temp_c.map(|c| r(c, 0)))
}

/// Which of the live values (their bits: [`LIVE_VALUES`], [`LIVE_WORDS`], [`LIVE_FLAGS`], [`LIVE_TEXTS`], then the
/// tyres) a live sample has: the live view keeps what its stream has carried, so a value the stream stops giving (not
/// available, or its frames stopped) is shown as none on the Stream Deck rather than as an older one ([`with_live`]).
pub fn live_seen(s: &Sample) -> u128 {
    let mut bits = 0u128;
    let mut set = |i: usize, has: bool| {
        if has {
            bits |= 1 << i;
        }
    };
    for (i, (get, _, _)) in LIVE_VALUES.iter().enumerate() {
        set(i, get(s).is_some_and(f64::is_finite));
    }
    for (i, (get, _)) in LIVE_WORDS.iter().enumerate() {
        set(WORDS_BIT + i, get(s).is_some());
    }
    let mut x = s.extra.clone();
    for (i, (field, _)) in LIVE_FLAGS.iter().enumerate() {
        set(FLAGS_BIT + i, field(&mut x).is_some());
    }
    for (i, (field, _)) in LIVE_TEXTS.iter().enumerate() {
        set(TEXTS_BIT + i, field(&mut x).is_some());
    }
    let (kpa, temp) = live_tyres(s);
    for (i, (k, c)) in kpa.iter().zip(&temp).enumerate() {
        set(TYRES_BIT + i, k.is_some());
        set(TYRES_BIT + 4 + i, c.is_some());
    }
    bits
}

/// A live value over the Now's (`held`) at the newest frame's time `t`, unless the Now's is newer: the stream's value
/// (`x`), or none when it gives none and `gone` (the Stream Deck's, of a value the stream stopped giving). Whether the
/// stream's stands.
fn put_live<T>(held: &mut Option<V<T>>, x: Option<T>, t: u64, origin: model::Origin, gone: bool) -> bool {
    if held.as_ref().is_some_and(|h| h.at_ms > t) {
        return false;
    }
    match x {
        Some(value) => {
            *held = Some(V { value, at_ms: t, origin });
            true
        }
        None if gone => {
            *held = None;
            true
        }
        None => false,
    }
}

/// Takes a Now's value away that the newest frame (at `t`) says is no more, unless it is newer than that frame or the
/// stream's own at it.
fn drop_older<T>(held: &mut Option<V<T>>, t: u64, smo: model::Origin) {
    if held.as_ref().is_some_and(|h| h.at_ms < t || (h.at_ms == t && h.origin != smo)) {
        *held = None;
    }
}

/// The live tyres over the Now's ([`with_live_as`]), each pressure and temperature as the other live values, while the
/// stream's slots are in the Now's order: both in wheel order, or both in 0x219's own slot order (the Now's pressures
/// SMO's, not an API input's, which name the wheels). Stream slots put in wheel order over a Now's not in it stand in
/// for all four. Then whether a tyre is low, judged again against the Now's recommended pressures.
fn live_tyres_over(n: &mut NowView, live: &Sample, seen: u128, smo: model::Origin, blank: bool) {
    let t = live.t_ms;
    let (kpa, temp) = live_tyres(live);
    let stored = n.tyres_kpa.iter().flatten().collect::<Vec<_>>();
    let ours = stored.iter().all(|v| matches!(v.origin, model::Origin::Smo | model::Origin::SmoLive));
    let all = match live.extra.tires_mapped {
        _ if kpa.iter().all(Option::is_none) => return,
        Some(true) if n.tyres_slots_mapped || stored.is_empty() => false,
        Some(true) => true,
        Some(false) if !n.tyres_slots_mapped && ours => false,
        _ => return,
    };
    let gone = |bit: usize| all || blank && seen & (1 << bit) != 0;
    let mut took = false;
    let slots = n.tyres_kpa.iter_mut().zip(n.tyres_c.iter_mut()).zip(kpa.into_iter().zip(temp));
    for (i, ((held_kpa, held_c), (k, c))) in slots.enumerate() {
        if all {
            (*held_kpa, *held_c) = (None, None);
        }
        took |= put_live(held_kpa, k, t, smo, gone(TYRES_BIT + i));
        put_live(held_c, c, t, smo, gone(TYRES_BIT + 4 + i));
    }
    if all || (took && live.extra.tires_mapped == Some(true)) {
        n.tyres_slots_mapped = true;
    }
    // (by wheel whatever the pressures' order; one the stream gives no more is the last reading, never gone)
    for (held, v) in n.tyres_battery_v.iter_mut().zip(live.extra.tire_battery_v) {
        put_live(held, r(v, 2), t, smo, false);
    }
    if let (true, Some(front), Some(rear)) =
        (took, n.tyre_recommended_kpa.as_ref(), n.tyre_recommended_rear_kpa.as_ref())
    {
        let pressures = n.tyres_kpa.map(|v| v.map(|v| v.value));
        let low = model::tyre_low(&pressures, [Some(front.value), Some(rear.value)], n.tyres_slots_mapped);
        n.tyre_low = low.map(|value| V { value, at_ms: t, origin: smo });
    }
}

/// Sentry Mate's range estimate from the energy left the stream gives, where that is the energy shown: less the pack's
/// buffer, the stream's word of it or the last log's ([`range_left_km`]).
fn live_range_over(n: &mut NowView, live: &Sample, smo: model::Origin) {
    let t = live.t_ms;
    let energy = n.energy_remaining_kwh.filter(|e| e.at_ms == t && e.origin == smo);
    if let (Some(e), Some(w)) = (energy, n.live_basis.wh_km) {
        let buffer = live.extra.buffer_kwh.or(n.live_basis.s.extra.buffer_kwh);
        let km = range_left_km(e.value, buffer, w);
        n.est_range_km = r(Some(km), 1).map(|value| V { value, at_ms: t, origin: smo });
    }
}

/// A car's live values (its live feed, memory only: [`crate::Engine::live_can_now`]) put over its Now by
/// the Now's own rules, as of the stream's newest frame (`live.t_ms`):
///
/// - Each value the stream carries stands in for the Now's, unless the Now's is newer (another input's). A value the
///   stream has carried (`seen`, [`live_seen`]) and no longer gives is none: not available, or its frames stopped.
/// - The gear and the charge status word, the same way.
/// - What the car does, by the stream's last gear and charging word (held when the newest values have none, as the
///   Now keeps its last value): driving in D, R or N, or with no gear moving while not charging ([`live_doing`]);
///   else charging while the car says it charges; else parked when it was driving and is in P, was charging and says
///   it no longer charges, or was asleep (its frames come).
/// - While it charges, the charge's figures (energy added, still to add, time to full, done at) are worked out again
///   from the live values with `history` ([`charge_history`]) as the Now works them out; while it does not, they
///   are none, as on the Now. Without `history` the Now's figures stay. The car's own minutes to full count down from
///   when they last changed (the car gives whole minutes), and an API input's figures of a session are used only
///   when the Now itself was charging (else they are the last session's).
pub fn with_live(n: &mut NowView, view: &crate::live_can::LiveCanNow, history: Option<&ChargeHistory>, now: u64) {
    with_live_as(n, view, history, now, LiveMode::Deck);
}

/// What a live view's values say the car does: 1 driving ([`crate::live::drives`]: in D, R or N; with no gear, moving
/// while not charging), 2 charging, 0 neither (`gear`, `charging`: the last the stream gave, when the newest values
/// have none). A car in P, or charging with no gear out of P, is not driving by a speed of a km/h or two; nor is one
/// whose stream carries the pack's volts and no gear by any speed: the drive unit, which sends the gear all the time
/// it is on, is asleep (a car just unplugged, whose GPS wanders).
pub(crate) fn live_doing(live: &Sample, gear: Option<Gear>, charging: Option<bool>) -> u8 {
    let gear = live.gear.or(gear);
    let charging = live.charging.or(charging);
    let speed = live.speed_kmh.filter(|_| gear.is_some() || live.battery_voltage_v.is_none());
    if crate::live::drives(gear, speed, charging) {
        1
    } else if charging == Some(true) {
        2
    } else {
        0
    }
}

/// The time the car's whole minutes to full (`m`) count from, when it gives the same figure since `since` and gave it
/// again in its newest frame at `t`: since they changed while that is under a minute and a half (each figure stands
/// about a minute, so the end stays put), and from then on a whole minute later with each minute the figure stands on.
/// The end so moves on by the minute, where it used to stay for ten minutes and then jump by all of them. A figure
/// whose end so counted is past by `now` (the last minute, said for longer) counts from the newest frame, to a
/// quarter of a minute.
fn minutes_told_at(m: f64, since: u64, t: u64, now: u64) -> u64 {
    const MIN: u64 = 60_000;
    let age = t.saturating_sub(since);
    let at = if age < MIN + MIN / 2 { since } else { since + (age - MIN / 2) / MIN * MIN };
    if at.saturating_add((m.max(0.0) * MIN as f64) as u64) > now { at } else { since + age / (MIN / 4) * (MIN / 4) }
}

/// How the live values go over a Now ([`with_live_as`]). Both rank the stream's values against the Now's the same
/// way, newest wins: a value the stream carries stands in unless the Now's is newer (by the frames' own time), whatever
/// input sent it and whatever the car's order of inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveMode {
    /// The Stream Deck's ([`with_live`]): a value the stream stopped giving is none; the values are SMO's.
    Deck,
    /// The Overview's ([`shown_view`]): a value the stream stopped giving falls back to the Now's own (with its own
    /// source and age), and the values are the live stream's ([`model::Origin::SmoLive`]). The Now's `stale` goes by
    /// the stream's arrival too; `received_ms` and `delay_s` stay the stored data's.
    Overview,
}

/// Since when the drive or charge the Now shows goes on, where the car's live stream saw it begin (`doing`: what the
/// stream says the car does, [`live_doing`]) before the Now's own word of it: an API's first reading of a drive comes
/// up to a minute into it, and SMO's log of its start later still. The drive's start and km then are the stream's too.
/// `stopped`: the stream's newest frame, of one that stopped: the drive must have gone on in it as the Now's began,
/// or it is another.
fn begun_in_stream(n: &mut NowView, view: &crate::live_can::LiveCanNow, doing: u8, stopped: Option<u64>) {
    if !matches!((doing, n.state), (1, "driving") | (2, "charging")) {
        return;
    }
    let later = |s: u64| n.since_ms.is_some_and(|own| s < own && stopped.is_none_or(|t| own <= t));
    let Some(since) = view.doing_since_ms.filter(|s| later(*s)) else { return };
    n.since_ms = Some(since);
    let Some(d) = n.drive.as_mut().filter(|_| doing == 1) else { return };
    d.start_ms = since;
    if let Some(start) = view.doing_odometer_km {
        let start = n.live_basis.drive_odometer_km.map_or(start, |known| known.min(start));
        n.live_basis.drive_odometer_km = Some(start);
        d.distance_km = r(n.odometer_km.map(|o| (o.value - start).max(0.0)), 3);
    }
}

/// [`with_live`], in either [`LiveMode`].
pub fn with_live_as(
    n: &mut NowView,
    view: &crate::live_can::LiveCanNow,
    history: Option<&ChargeHistory>,
    now: u64,
    mode: LiveMode,
) {
    let live = &view.sample;
    let seen = view.seen;
    let t = live.t_ms;
    // a value the stream stopped giving: none on the deck, the Now's own on the Overview
    let (smo, blank) = match mode {
        LiveMode::Deck => (model::Origin::Smo, true),
        LiveMode::Overview => (model::Origin::SmoLive, false),
    };
    let gone = |bit: usize| blank && seen & (1 << bit) != 0;
    for (i, (get, slot, digits)) in LIVE_VALUES.iter().enumerate() {
        put_live(slot(n), r(get(live).filter(|x| x.is_finite()), *digits), t, smo, gone(i) && i != ODOMETER_AT);
    }
    // (an API's, or an older one, does not stand beside the stream's battery %)
    n.usable_soc_pct = usable_beside(n.usable_soc_pct, n.soc_pct);
    for (i, (get, slot)) in LIVE_WORDS.iter().enumerate() {
        put_live(slot(n), get(live), t, smo, gone(WORDS_BIT + i));
    }
    // (what keeps the car awake is worked out again from the values shown: the Now's, with the stream's where they
    // stand)
    let mut wake = n.live_basis.s.extra.clone();
    let mut lx = live.extra.clone();
    for (i, (field, slot)) in LIVE_FLAGS.iter().enumerate() {
        if put_live(slot(n), *field(&mut lx), t, smo, gone(FLAGS_BIT + i)) {
            *field(&mut wake) = *field(&mut lx);
        }
    }
    for (i, (field, slot)) in LIVE_TEXTS.iter().enumerate() {
        if put_live(slot(n), field(&mut lx).clone(), t, smo, gone(TEXTS_BIT + i)) {
            *field(&mut wake) = field(&mut lx).clone();
        }
    }
    if n.live_basis.flags.climate.is_some_and(|c| c.at_ms == t && c.origin == smo) {
        wake.climate_on = live.extra.climate_on;
        wake.preconditioning_cabin = live.extra.preconditioning_cabin;
    }
    n.live_basis.flags.charge_port_open = port_with_cable(n.live_basis.flags.charge_port_open, n.charge.plugged);
    // unplugged by the stream: no line and no charge power (the stream gives none while not charging), whatever the
    // Now's older figures said (the Now shows none unplugged)
    if live.extra.plugged_in == Some(false) && !live_on_line(live) {
        for held in [&mut n.charge.volts_v, &mut n.charge.amps_a, &mut n.charge.power_kw] {
            if held.is_some_and(|v| v.at_ms <= t) {
                *held = None;
            }
        }
    }
    live_tyres_over(n, live, seen, smo, blank);
    live_range_over(n, live, smo);
    // what the car does
    let gear = live.gear.or(view.gear_held);
    let charging = live.charging.or(view.charging_held);
    let doing = live_doing(live, view.gear_held, view.charging_held);
    // the stream says the car does not charge: the last log's charge is over, its power and what it ran on with it
    // (cleared as the stored Now's are). The volts and amps stay while the cable is in: the car still runs from it
    if charging == Some(false) {
        drop_older(&mut n.charge.power_kw, t, smo);
        drop_older(&mut n.charge.kind, t, smo);
        drop_older(&mut n.charge.phases, t, smo);
        drop_older(&mut n.charge.pilot_a, t, smo);
        drop_older(&mut n.charge.limit_source, t, smo);
        // (and the last log's word of it: the stream may have none of its own)
        if n.charge.status.is_some_and(|w| w.value == "charging") {
            drop_older(&mut n.charge.status, t, smo);
        }
    }
    // the cable is in: an older "unplugged" is no more
    if live.extra.plugged_in == Some(true) && n.charge.status.is_some_and(|w| w.value == "disconnected") {
        drop_older(&mut n.charge.status, t, smo);
    }
    let was = n.state;
    let mut ended = None;
    let state = if doing == 1 {
        "driving"
    } else if doing == 2 {
        "charging"
    } else if (was == "driving" && gear == Some(Gear::P))
        || (was == "charging" && charging == Some(false))
        || matches!(was, "asleep" | "unknown")
    {
        "parked"
    } else {
        was
    };
    if state != was {
        n.state = state;
        // (on the Overview, from when the stream's values changed to it: the stored Now catches up only with a log)
        n.since_ms = if blank { Some(t) } else { Some(view.doing_since_ms.filter(|s| *s <= t).unwrap_or(t)) };
    } else if !blank && state == "parked" && doing == 0 && seen & SEEN_DOING_CHANGED != 0 {
        // a drive or charge the stream alone saw so far (its logs still to come) ended: parked since then, not since
        // before it. Not once the logs reach that moment: the history's own word then
        let smo_kind = model::Origin::Smo.kind();
        let logs = n.inputs.iter().find(|i| i.input.kind == smo_kind).and_then(|i| i.last_ms);
        let known = n.since_ms.max(logs);
        if let Some(s) = view.doing_since_ms.filter(|s| *s <= t && known.is_none_or(|k| *s > k)) {
            n.since_ms = Some(s);
            ended = Some(s);
        }
    }
    // since when the car stands where it is: not since before a drive the stream saw and the logs do not have yet.
    // Whether a drive or a charge ended, the odometer says; where it does not, the car may have moved
    let went = live.odometer_km.zip(n.live_basis.s.odometer_km).map(|(a, b)| a - b > 0.05);
    n.here_since_ms = match (state, was) {
        ("driving", _) => None,
        ("parked", "driving") => n.since_ms,
        (_, "driving") => None,
        _ if went == Some(true) => ended,
        _ if ended.is_some() && went.is_none() => None,
        _ => n.here_since_ms,
    };
    n.driving = state == "driving";
    // (a car that drives installs nothing; once it stands again the Now read since says so: [`off_can_with`])
    if n.driving {
        n.live_basis.installs_since = None;
        if let Some(i) = &mut n.off_can.update_installing {
            i.value = false;
        }
    }
    if !blank {
        begun_in_stream(n, view, doing, None);
    }
    // the drive's distance from the live odometer
    if let (Some(d), Some(odo), Some(start)) =
        (n.drive.as_mut(), n.odometer_km.filter(|o| o.at_ms == t && o.origin == smo), n.live_basis.drive_odometer_km)
    {
        // (none a car can have come: the stored one stays)
        let km = super::possible::driven(start, odo.value, t.saturating_sub(d.start_ms));
        d.distance_km = r(km, 3).or(d.distance_km);
    }
    let installs = n.live_basis.installs_since.is_some();
    n.awake_reasons = if wakes_in(state) {
        wake_reasons(&wake, n.live_basis.api.as_ref(), state == "charging", installs)
    } else {
        Vec::new()
    };
    n.flags = flags_json(&n.live_basis.flags);
    // the charge's figures
    let ch = &mut n.charge;
    if state != "charging" {
        ch.added_kwh = None;
        ch.to_full_kwh = None;
        ch.to_full_kwh_basis = None;
        ch.to_full_min = None;
        ch.to_full_basis = None;
        ch.finish_ms = None;
        ch.target_pct = None;
    } else if let Some(h) = history {
        let b = &n.live_basis;
        // the Now's sample with the live values the figures read
        let mut s = b.s.clone();
        if live.car_soc().is_some() {
            s.soc = live.soc;
            s.soc_basis = live.soc_basis;
        }
        let x = &live.extra;
        s.extra.full_pack_kwh = x.full_pack_kwh.or(s.extra.full_pack_kwh);
        s.extra.buffer_kwh = x.buffer_kwh.or(s.extra.buffer_kwh);
        s.extra.time_to_full_min = x.time_to_full_min.or(s.extra.time_to_full_min);
        s.extra.energy_to_charge_kwh = x.energy_to_charge_kwh.or(s.extra.energy_to_charge_kwh);
        s.charge_power_kw = live.charge_power_kw.or(s.charge_power_kw);
        s.charge_kind = live.charge_kind.or(s.charge_kind);
        let live_at = |has: bool, kept: Option<At>| if has { At(t, smo) } else { kept.unwrap_or(At(0, smo)) };
        // (the car's whole minutes from when they changed; a figure the car goes on giving is moved on by whole
        // minutes, so the end never jumps)
        let minutes_at = match (x.time_to_full_min, view.time_to_full_since_ms) {
            (Some(m), Some(since)) if since <= t => At(minutes_told_at(m, since, t, now), smo),
            (m, _) => live_at(m.is_some(), b.time_at),
        };
        // (an API input's count of a session belongs to this charge only when the Now itself charged)
        let now_charged = was == "charging";
        let limit = n.charge.limit_pct.or(b.limit);
        let newest_limit = [n.charge.limit_pct, b.newest_limit].into_iter().flatten().max_by_key(|l| l.at_ms);
        let ctx = ChargeCtx {
            s: &s,
            now,
            at: t,
            current: b.current.as_ref(),
            limit,
            newest_limit,
            soc_at: if live.car_soc().is_some() { t } else { b.soc_at },
            time_at: minutes_at,
            to_go_at: live_at(x.energy_to_charge_kwh.is_some(), b.to_go_at),
            api_added: b.api_added.filter(|_| now_charged),
            api_min: b.api_min.filter(|_| now_charged),
        };
        let (added, to_full_kwh, to_full_min, finish_ms, eta) = figures_with(&ctx, h);
        let ch = &mut n.charge;
        let vat = |(k, at): (f64, At)| V { value: k, at_ms: at.0, origin: at.1 };
        ch.added_kwh = added.map(vat).or(ch.added_kwh);
        ch.to_full_kwh = to_full_kwh.map(vat);
        ch.to_full_kwh_basis = eta.to_add_basis.map(charge_eta::ToAddBasis::word);
        ch.to_full_min = to_full_min.map(vat);
        ch.to_full_basis = eta.basis.map(charge_eta::Basis::word);
        ch.finish_ms = finish_ms;
        ch.target_pct = eta.target_pct;
    }
    if blank {
        // SMO's newest value is the stream's (what the values shown only while driving are measured against)
        let smo_kind = model::Origin::Smo.kind();
        match n.inputs.iter_mut().find(|i| i.input.kind == smo_kind) {
            Some(i) => i.last_ms = Some(i.last_ms.unwrap_or(0).max(t)),
            None => n.inputs.push(InputNow { input: model::Origin::Smo.into(), last_ms: Some(t), received_ms: None }),
        }
    } else {
        // the stream is an input of its own, first (its values are the newest), and the Now is not stale while it
        // comes
        n.inputs.retain(|i| i.input.kind != smo.kind());
        n.inputs.insert(0, InputNow { input: smo.into(), last_ms: Some(t), received_ms: Some(view.arrived_ms) });
        n.stale = n.stale && now.saturating_sub(view.arrived_ms) > STALE_MS;
    }
    n.at_ms = Some(n.at_ms.unwrap_or(0).max(t));
}

/// The car's Now as the Overview shows it (`/now`, the live stream's `now`): [`now_view`], with the car's live
/// stream over it ([`LiveMode::Overview`]) while the car is opted in ([`Engine::set_live_now_cars`]) and a frame
/// arrived in the last [`crate::Options::live_now_fresh_ms`]; `live` says how the stream stands. Never stored. The
/// car's build as kept ([`super::vehicle::BuildRead::Kept`]): the live send, the tick, a Now sent by other work and
/// `/now` all read it so, nothing decoded or written in them, and they never disagree.
pub fn shown_view(e: &Engine, car: CarId) -> QResult<NowView> {
    let mut n = now_view(e, car, super::vehicle::BuildRead::Kept)?;
    if !e.live_now_on(car) {
        hidden_over(e, car, &mut n);
        return Ok(n);
    }
    let now = now_ms();
    let Some(view) = e.live_can_now(car) else {
        kept_live_over(e, car, &mut n, now);
        return Ok(n);
    };
    let o = &e.inner.opts;
    // (the charge's history only while the car charges: its figures are worked out again from the live values)
    let fresh = view.age_ms <= o.live_now_fresh_ms;
    let charging = view.sample.charging.or(view.charging_held) == Some(true) || n.state == "charging";
    let history = if fresh && charging { Some(charge_history(e, car, &n, now)?) } else { None };
    shown_over(&mut n, &view, history.as_ref(), now, o.live_now_fresh_ms, o.live_now_every_ms);
    Ok(n)
}

/// [`shown_view`] for a page or a stream that must answer at once whatever long work holds the car (`/now`, the live
/// CAN tick): its reads of the car's store wait no longer than [`crate::live::LIVE_STORE_WAIT`] and then give what
/// they gave last ([`Engine::live_read`]: what the history says may be a moment behind; the values never are).
pub fn shown_view_live(e: &Engine, car: CarId) -> QResult<NowView> {
    crate::live::live_reads(|| shown_view(e, car)).0
}

/// [`now_view`] for a page or a stream that must answer at once whatever long work holds the car's store (the Stream
/// Deck): its reads wait as [`shown_view_live`]'s do. Also whether a read gave what it gave before, or nothing: the
/// view is then a moment behind in what the history says (never in its values), not to be kept as the car's answer.
/// The car's build as kept, as [`shown_view`]'s.
pub fn now_view_live(e: &Engine, car: CarId) -> QResult<(NowView, bool)> {
    let (r, kept) = crate::live::live_reads(|| now_view(e, car, super::vehicle::BuildRead::Kept));
    Ok((r?, kept))
}

/// [`shown_view_live`] with the reads' waits of the Overview's live tick, which sends every car's Now in turn on one
/// thread: a car whose store long work holds keeps the others waiting a moment at most ([`crate::live::Maker::Tick`]).
/// (The tick itself reads the stored Now so, at most every [`crate::live_tick::BASE_MS`]: `Engine::live_tick_view`.)
#[cfg(test)]
pub(crate) fn shown_view_tick(e: &Engine, car: CarId) -> QResult<NowView> {
    crate::live::live_reads_as(crate::live::Maker::Tick, || shown_view(e, car)).0
}

/// [`shown_view`] of a car whose Overview does not show its live stream (its **Show on the Overview** switch off):
/// while the stream still sends (a frame arrived in the last [`crate::Options::live_now_fresh_ms`]) and the car is not
/// sold, `live` says `hidden`, with when its newest frame came, so the page can say the stream runs but is not shown
/// there. None of the stream's values go over the Now: they are the switch's to show (but its word on an update that
/// installs, which [`off_can_with`] has for every car, as MQTT and the list of cars do).
pub(crate) fn hidden_over(e: &Engine, car: CarId, n: &mut NowView) {
    let o = &e.inner.opts;
    let Some(view) = e.live_can_now(car).filter(|v| v.age_ms <= o.live_now_fresh_ms) else { return };
    if super::fleet::is_sold(e, car) {
        return;
    }
    n.live = Some(LiveState {
        state: "hidden",
        last_frame_ms: view.sample.t_ms,
        arrived_ms: view.arrived_ms,
        age_s: view.age_ms / 1000,
        every_ms: o.live_now_every_ms,
        every_s: o.live_now_every_ms.div_ceil(1000).max(1),
    });
}

/// The live stream's low-voltage cells over the Now's: the newer word wins, also one that says there are none. With the
/// stream stopped its last word stays while no log has a newer one, as on the Thermal page, and is no longer `live`.
fn lv_cells_over(n: &mut NowView, view: &crate::live_can::LiveCanNow, fresh: bool) {
    if let Some((w, at)) = lv_word(&view.lv, fresh).filter(|(_, at)| n.live_basis.lv_at_ms.is_none_or(|l| *at >= l)) {
        n.lv_cells = w;
        n.live_basis.lv_at_ms = Some(at);
    }
    if n.lv_cells.as_ref().is_some_and(|c| lv_old(c.at_ms, Some(view.sample.t_ms))) {
        n.lv_cells = None;
    }
}

/// The values of [`LIVE_VALUES`] that say what the car does this moment (speed, powers, currents, the charge line):
/// their last word goes only over a Now whose car still does the same.
const MOMENT_AT: [usize; 12] = [0, 1, 11, 12, 18, 19, 22, 23, 37, 38, 39, 40];
/// The climate's place in [`LIVE_WORDS`]; the words before it (the gear, the charge's) are of the moment too.
const CLIMATE_AT: usize = 4;

/// The last word of a stream that stopped, over the Now: a value the Now shows that is older than the stream's newest
/// frame gives way to the stream's, with that frame's time. Without it the page went back to the newest uploaded log
/// the moment the stream stopped, which can be far older than what the stream had already said. It only makes values
/// the Now has newer: it adds none, and what the car does, since when, and the charge's figures stay the Now's.
pub(crate) fn last_live_over(n: &mut NowView, view: &crate::live_can::LiveCanNow, now: u64) {
    fn older<T>(held: &Option<V<T>>, t: u64) -> bool {
        held.as_ref().is_some_and(|h| h.at_ms < t)
    }
    let live = &view.sample;
    let (t, smo) = (live.t_ms, model::Origin::SmoLive);
    // (it drove on past what the logs have: since when it stands there they do not say yet)
    if live.odometer_km.zip(n.live_basis.s.odometer_km).is_some_and(|(a, b)| a - b > 0.05) {
        n.here_since_ms = None;
    }
    let doing = live_doing(live, view.gear_held, view.charging_held);
    let same = match doing {
        1 => n.state == "driving",
        2 => n.state == "charging",
        _ => !matches!(n.state, "driving" | "charging"),
    };
    let mut took = false;
    for (i, (get, slot, digits)) in LIVE_VALUES.iter().enumerate() {
        if older(slot(n), t) && (same || !MOMENT_AT.contains(&i)) {
            took |= put_live(slot(n), r(get(live).filter(|x| x.is_finite()), *digits), t, smo, false);
        }
    }
    n.usable_soc_pct = usable_beside(n.usable_soc_pct, n.soc_pct);
    for (i, (get, slot)) in LIVE_WORDS.iter().enumerate() {
        if older(slot(n), t) && (same || i == CLIMATE_AT) {
            took |= put_live(slot(n), get(live), t, smo, false);
        }
    }
    // (what keeps the car awake follows the flags shown, as in [`with_live_as`])
    let mut wake = n.live_basis.s.extra.clone();
    let mut lx = live.extra.clone();
    let mut flags = false;
    for (field, slot) in LIVE_FLAGS {
        if older(slot(n), t) && put_live(slot(n), *field(&mut lx), t, smo, false) {
            *field(&mut wake) = *field(&mut lx);
            flags = true;
        }
    }
    for (field, slot) in LIVE_TEXTS {
        if older(slot(n), t) && put_live(slot(n), field(&mut lx).clone(), t, smo, false) {
            *field(&mut wake) = field(&mut lx).clone();
            flags = true;
        }
    }
    if n.live_basis.flags.climate.is_some_and(|c| c.at_ms == t && c.origin == smo) {
        wake.climate_on = live.extra.climate_on;
        wake.preconditioning_cabin = live.extra.preconditioning_cabin;
        flags = true;
    }
    if flags {
        n.live_basis.flags.charge_port_open = port_with_cable(n.live_basis.flags.charge_port_open, n.charge.plugged);
        n.flags = flags_json(&n.live_basis.flags);
        if wakes_in(n.state) {
            let installs = n.live_basis.installs_since.is_some();
            n.awake_reasons = wake_reasons(&wake, n.live_basis.api.as_ref(), n.state == "charging", installs);
        }
    }
    let tyres = n.tyres_kpa.iter().flatten().map(|v| v.at_ms).max();
    if tyres.is_some_and(|at| at < t) {
        live_tyres_over(n, live, view.seen, smo, false);
        took |= n.tyres_kpa.iter().flatten().any(|v| v.at_ms == t && v.origin == smo);
    }
    live_range_over(n, live, smo);
    if took || flags {
        n.inputs.retain(|i| i.input.kind != smo.kind());
        n.inputs.insert(0, InputNow { input: smo.into(), last_ms: Some(t), received_ms: Some(view.arrived_ms) });
        n.stale = n.stale && now.saturating_sub(view.arrived_ms) > STALE_MS;
        n.at_ms = Some(n.at_ms.unwrap_or(0).max(t));
    }
    begun_in_stream(n, view, doing, Some(t));
}

/// [`last_live_over`] of a stream that stopped longer ago than its live view is shown for ([`crate::live_can::IDLE_MS`]),
/// while nothing newer came: the Now has no `live` part then, only the values with their age.
pub(crate) fn kept_live_over(e: &Engine, car: CarId, n: &mut NowView, now: u64) {
    if let Some(view) = e.live_can_last(car).filter(|_| !super::fleet::is_sold(e, car)) {
        last_live_over(n, &view, now);
        lv_cells_over(n, &view, false);
    }
}

/// [`shown_view`]'s overlay of a car's live view on its Now (`fresh_ms`, `every_ms`: the engine's options).
pub(crate) fn shown_over(
    n: &mut NowView,
    view: &crate::live_can::LiveCanNow,
    history: Option<&ChargeHistory>,
    now: u64,
    fresh_ms: u64,
    every_ms: u64,
) {
    let fresh = view.age_ms <= fresh_ms;
    if fresh {
        with_live_as(n, view, history, now, LiveMode::Overview);
    } else {
        last_live_over(n, view, now);
    }
    lv_cells_over(n, view, fresh);
    n.live = Some(LiveState {
        state: if fresh { "live" } else { "stopped" },
        last_frame_ms: view.sample.t_ms,
        arrived_ms: view.arrived_ms,
        age_s: view.age_ms / 1000,
        every_ms,
        every_s: every_ms.div_ceil(1000).max(1),
    });
}

/// The Overview's live tick, between two Nows of the live values: each value of the stream's that `n` shows as
/// `before` (the last such Now sent of the car) did keeps `before`'s time, so a page is sent only the values that
/// changed (each live Now stamps every value the stream carries with its newest frame's time; a `{ value, at_ms }`
/// pair goes whole when either moved). The times are made current again at the tick's next refresh
/// ([`crate::live_tick::LIVE_REFRESH_MS`]). Only the live stream's values ([`model::Origin::SmoLive`]) and the word
/// that an update installs, and only a time no newer than `n`'s.
pub(crate) fn hold_live_times(n: &mut NowView, before: &NowView) {
    fn hold<T: PartialEq>(v: &mut Option<V<T>>, b: &Option<V<T>>) {
        let live = model::Origin::SmoLive;
        if let (Some(v), Some(b)) = (v.as_mut(), b.as_ref())
            && v.origin == live
            && b.origin == live
            && v.value == b.value
            && b.at_ms <= v.at_ms
        {
            v.at_ms = b.at_ms;
        }
    }
    let mut b = before.clone();
    for (_, slot, _) in LIVE_VALUES {
        let was = slot(&mut b).take();
        hold(slot(n), &was);
    }
    for (_, slot) in LIVE_WORDS {
        let was = slot(&mut b).take();
        hold(slot(n), &was);
    }
    for (_, slot) in LIVE_FLAGS {
        let was = slot(&mut b).take();
        hold(slot(n), &was);
    }
    for (_, slot) in LIVE_TEXTS {
        let was = slot(&mut b).take();
        hold(slot(n), &was);
    }
    for (v, b) in n.tyres_kpa.iter_mut().zip(&before.tyres_kpa).chain(n.tyres_c.iter_mut().zip(&before.tyres_c)) {
        hold(v, b);
    }
    for (v, b) in n.tyres_battery_v.iter_mut().zip(&before.tyres_battery_v) {
        hold(v, b);
    }
    hold(&mut n.tyre_low, &before.tyre_low);
    hold(&mut n.est_range_km, &before.est_range_km);
    hold(&mut n.charge.added_kwh, &before.charge.added_kwh);
    hold(&mut n.charge.to_full_kwh, &before.charge.to_full_kwh);
    hold(&mut n.charge.to_full_min, &before.charge.to_full_min);
    if let (Some(v), Some(b)) = (n.lv_cells.as_mut(), before.lv_cells.as_ref())
        && (LvCellsView { at_ms: v.at_ms, ..b.clone() }) == *v
        && b.at_ms <= v.at_ms
    {
        v.at_ms = b.at_ms;
    }
    // (the car's word on an update that installs moves with each frame)
    if let (Some(v), Some(b)) = (n.off_can.update_installing.as_mut(), before.off_can.update_installing.as_ref())
        && b.at_ms <= v.at_ms
        && (SV { at_ms: v.at_ms, ..b.clone() }) == *v
    {
        v.at_ms = b.at_ms;
    }
    // (the flags are written from their values again, with the times held)
    n.flags = flags_json(&n.live_basis.flags);
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::StateSpan;

    #[test]
    fn a_parked_car_with_sentry_and_keep_warm_on_is_kept_awake_by_both() {
        let x = model::SampleExtra {
            sentry_mode: Some(true),
            keep_warm: Some(true),
            accessory_power: Some(false),
            ..Default::default()
        };
        assert_eq!(wake_reasons(&x, None, false, false), vec!["sentry", "keep_warm"]);
        // the car's own word wins over the Tesla API's; the API's counts where the car sent none
        let api = tesla::ApiMeta {
            sentry_mode: Some(false),
            user_present: Some(true),
            software_update_status: Some("downloading".into()),
            ..Default::default()
        };
        assert_eq!(
            wake_reasons(&x, Some(&api), true, false),
            vec!["sentry", "charging", "user_present", "keep_warm", "software_update"]
        );
        let only_api = model::SampleExtra { service_mode: Some(true), ..Default::default() };
        assert_eq!(
            wake_reasons(&only_api, Some(&api), false, false),
            vec!["user_present", "service_mode", "software_update"]
        );
        // an update installs as the Now says it, not by the API's word of it alone (an old answer)
        let api = tesla::ApiMeta { software_update_status: Some("installing".into()), ..Default::default() };
        let none = model::SampleExtra::default();
        assert!(wake_reasons(&none, Some(&api), false, false).is_empty());
        assert_eq!(wake_reasons(&none, None, false, true), ["software_update"]);
    }

    /// Service mode is one reason, Service Mode Plus in its place when it is on: the car's own word first, the Tesla
    /// API's where the car sent none.
    #[test]
    fn service_mode_is_one_reason_named_plus_when_plus_is_on() {
        let reasons = |can: (Option<bool>, Option<bool>), api: (Option<bool>, Option<bool>)| {
            let x = model::SampleExtra { service_mode: can.0, service_mode_plus: can.1, ..Default::default() };
            let m = tesla::ApiMeta { service_mode: api.0, service_mode_plus: api.1, ..Default::default() };
            wake_reasons(&x, Some(&m), false, false)
        };
        let (on, off, none) = (Some(true), Some(false), None);
        assert_eq!(reasons((on, off), (none, none)), ["service_mode"]);
        assert_eq!(reasons((on, on), (none, none)), ["service_mode_plus"]);
        // the car sent neither: the API's; and none it did not send
        assert_eq!(reasons((none, none), (on, on)), ["service_mode_plus"]);
        assert_eq!(reasons((none, none), (on, none)), ["service_mode"]);
        assert!(reasons((none, none), (off, off)).is_empty());
        assert!(reasons((none, none), (none, none)).is_empty());
        // the car's own word wins, for each
        assert_eq!(reasons((on, off), (on, on)), ["service_mode"]);
        assert!(reasons((off, off), (on, on)).is_empty());
        // a frame too short for plus: the API's word of it, only in service mode
        assert_eq!(reasons((on, none), (on, on)), ["service_mode_plus"]);
        assert!(reasons((off, none), (on, on)).is_empty());
    }

    /// The Tesla API says only that the cabin is preconditioned, with its climate; the car says both, and its own word
    /// of the climate goes first.
    #[test]
    fn preconditioning_is_the_cabins_by_the_tesla_api_and_the_batterys_by_the_car_alone() {
        let on = Some(true);
        let api = tesla::ApiMeta { climate_on: on, preconditioning: on, ..Default::default() };
        let none = model::SampleExtra::default();
        assert_eq!(wake_reasons(&none, Some(&api), false, false), ["preconditioning_cabin"]);
        let off = model::SampleExtra { climate_on: Some(false), ..Default::default() };
        assert!(wake_reasons(&off, Some(&api), false, false).is_empty());
        let battery = model::SampleExtra { preconditioning_battery: on, ..Default::default() };
        assert_eq!(wake_reasons(&battery, None, false, false), ["preconditioning_battery"]);
        let still = tesla::ApiMeta { climate_on: Some(false), preconditioning: on, ..Default::default() };
        assert!(wake_reasons(&none, Some(&still), false, false).is_empty());
    }

    /// The flag never shows Service Mode Plus on beside a service mode that is off.
    #[test]
    fn plus_is_not_shown_beside_a_service_mode_that_is_off() {
        let at = |value: bool| Some(V { value, at_ms: 1_790_000_000_000, origin: model::Origin::Smo });
        let shown = |service: Option<V<bool>>, plus: Option<V<bool>>| {
            let f = FlagVals { service_mode: service, service_mode_plus: plus, ..Default::default() };
            flags_json(&f)["service_mode_plus"]["value"].as_bool()
        };
        assert_eq!(shown(at(true), at(true)), Some(true));
        assert_eq!(shown(None, at(true)), Some(true));
        assert_eq!(shown(at(false), at(true)), None);
        assert_eq!(shown(at(false), at(false)), Some(false));
        assert_eq!(shown(at(true), None), None);
    }

    /// A log from before the car was plugged in, and the Tesla API's word since: a car that charges is plugged in.
    #[test]
    fn an_older_unplugged_gives_way_to_a_newer_charge() {
        const T: u64 = 1_790_000_000_000;
        let can = |value: bool, at_ms: u64| V { value, at_ms, origin: model::Origin::Smo };
        let api = |value: bool, at_ms: u64| V { value, at_ms, origin: model::Origin::TeslaApi };
        let word = |value: &'static str, at_ms: u64| V { value, at_ms, origin: model::Origin::TeslaApi };
        let late = T + 29 * NEWER_MS;
        assert_eq!(plugged_agrees(can(false, T), Some(api(true, late)), None), api(true, late));
        assert!(charge_outdated(&word("disconnected", T), Some(api(true, late))));
        // plugged in and done, and unplugged, by the API's own word
        assert_eq!(
            plugged_agrees(can(false, T), Some(api(false, late)), Some(word("complete", late))),
            api(true, late)
        );
        assert_eq!(
            plugged_agrees(can(true, T), Some(api(false, late)), Some(word("disconnected", late))),
            api(false, late)
        );
        // the car's own word stays while no other is clearly newer, and when the newer one agrees
        let soon = T + NEWER_MS;
        assert_eq!(plugged_agrees(can(false, T), Some(api(true, soon)), Some(word("charging", soon))), can(false, T));
        assert!(!charge_outdated(&word("disconnected", T), Some(api(true, soon))));
        assert!(!charge_outdated(&word("complete", T), Some(api(false, late))));
        assert_eq!(plugged_agrees(can(true, T), None, None), can(true, T));
    }

    #[test]
    fn the_charge_line_figures_show_only_while_charging_or_plugged_in() {
        assert!(on_line(true, None));
        assert!(on_line(true, Some(false)), "the car's word that it charges wins over a stale cable state");
        assert!(on_line(false, Some(true)), "plugged in with the charge complete: the car runs from the line");
        assert!(!on_line(false, Some(false)), "unplugged: the charger's offset is no line");
        assert!(!on_line(false, None));
    }

    #[test]
    fn a_parked_car_with_nothing_on_has_no_wake_reason() {
        let x = model::SampleExtra {
            sentry_mode: Some(false),
            keep_warm: Some(false),
            accessory_power: Some(false),
            keep_climate: Some("off".into()),
            door_fl: Some(false),
            ..Default::default()
        };
        assert!(wake_reasons(&x, None, false, false).is_empty());
        let idle = tesla::ApiMeta { software_update_status: Some("available".into()), ..Default::default() };
        assert!(wake_reasons(&model::SampleExtra::default(), Some(&idle), false, false).is_empty());
    }

    #[test]
    fn a_sentry_event_is_guessed_only_while_sentry_is_on() {
        const MIN: u64 = 60_000;
        let at = 1_767_225_600_000;
        let b = |value: bool, at_ms: u64| Some(V { value, at_ms, origin: model::Origin::Smo });
        let guess = |s, d, p| sentry_event_guess(s, d, p, None).map(|g| (g.value, g.at_ms));
        // Sentry off or not known: no guess at all (the page hides it)
        assert_eq!(guess(b(false, at), b(true, at), None), None);
        assert_eq!(guess(None, b(true, at), None), None);
        // on, the display dark or never read: none seen, at Sentry's time
        assert_eq!(guess(b(true, at), b(false, at), None), Some((false, at)));
        assert_eq!(guess(b(true, at), None, None), Some((false, at)));
        // on, the display lit at about the same time and nobody in the car: likely
        assert_eq!(guess(b(true, at), b(true, at + 2 * MIN), b(false, at)), Some((true, at + 2 * MIN)));
        // the display lit hours before (a value kept from an older log): not this Sentry spell
        assert_eq!(guess(b(true, at), b(true, at - 3 * 60 * MIN), None), Some((false, at)));
        // someone in the car lit it
        assert_eq!(guess(b(true, at), b(true, at), b(true, at)), Some((false, at)));
        // a keep-climate mode keeps the screen lit by itself: dog (or camp, or on) at Sentry's time says nothing of an
        // event; off, or one kept from hours before, does not stop the guess
        let keep = |mode: &str, at_ms: u64| V { value: mode.to_string(), at_ms, origin: model::Origin::Smo };
        let with = |k: V<String>| sentry_event_guess(b(true, at), b(true, at), b(false, at), Some(&k)).map(|g| g.value);
        assert_eq!(with(keep("dog", at)), Some(false));
        assert_eq!(with(keep("camp", at - MIN)), Some(false));
        assert_eq!(with(keep("on", at)), Some(false));
        assert_eq!(with(keep("off", at)), Some(true));
        assert_eq!(with(keep("dog", at - 3 * 60 * MIN)), Some(true));
    }

    #[test]
    fn past_the_limit_takes_the_cars_own_percent_and_a_limit_no_older_than_it() {
        const MIN: u64 = 60_000;
        let at = 1_767_225_600_000;
        let limit = |value: f64, at_ms: u64| V { value, at_ms, origin: model::Origin::Smo };
        let soc = |pct: f64, basis: model::SocBasis| Sample {
            t_ms: at,
            soc: Some(pct),
            soc_basis: Some(basis),
            ..Sample::default()
        };
        let screen = soc(92.0, model::SocBasis::Screen);
        assert!(past_limit(&screen, at, Some(&limit(90.0, at))));
        // within 1 % of it: not past
        assert!(!past_limit(&soc(90.5, model::SocBasis::Screen), at, Some(&limit(90.0, at))));
        // Sentry Mate's estimate of the % never says the car is past its limit
        for basis in [model::SocBasis::BmsEnergy, model::SocBasis::RatedRange] {
            assert!(!past_limit(&soc(99.0, basis), at, Some(&limit(90.0, at))));
        }
        // no limit, no % of the car's: not past
        assert!(!past_limit(&screen, at, None));
        assert!(!past_limit(&Sample::default(), at, Some(&limit(90.0, at))));
        // a limit more than 10 minutes older than the % says nothing of the limit now; one up to that old does
        assert!(!past_limit(&screen, at, Some(&limit(90.0, at - 11 * MIN))));
        assert!(past_limit(&screen, at, Some(&limit(90.0, at - 10 * MIN))));
        // a limit newer than the % counts
        assert!(past_limit(&screen, at, Some(&limit(90.0, at + 30 * MIN))));
    }

    fn now(state: State, gear: Option<Gear>, speed: Option<f64>) -> Now {
        let sample = Sample { gear, speed_kmh: speed, ..Sample::default() };
        Now {
            car: 1,
            at_ms: 10_000,
            state: Some(state),
            driving: false,
            sample,
            place: None,
            range_estimated_km: None,
            healthy: None,
            since_ms: None,
            trim: None,
            off_can: Box::default(),
            software: None,
        }
    }

    #[test]
    fn the_time_to_full_counts_down_from_the_figures_own_time_and_a_passed_end_is_dropped() {
        const MIN: u64 = 60_000;
        let made = 1_000 * MIN;
        // read when it was made: the figure itself
        assert_eq!(time_left(90.0, made, made), Some((90.0, Some(made + 90 * MIN))));
        // a Now that stopped 30 minutes ago: the end stays where it was and the time left goes down
        assert_eq!(time_left(90.0, made, made + 30 * MIN), Some((60.0, Some(made + 90 * MIN))));
        // its end passed while the charge is not done: no figure, not "0 min" or "done now"
        assert_eq!(time_left(90.0, made, made + 90 * MIN), None);
        assert_eq!(time_left(90.0, made, made + 200 * MIN), None);
        // under a minute left is a minute
        assert_eq!(time_left(90.0, made, made + 89 * MIN + 50_000), Some((1.0, Some(made + 90 * MIN))));
        // done: 0 min and no end
        assert_eq!(time_left(0.0, made, made + 200 * MIN), Some((0.0, None)));
    }

    fn span(state: State, start_ms: u64, end_ms: u64) -> StateSpan {
        StateSpan {
            car: 1,
            state,
            start_ms,
            end_ms,
            buses: Vec::new(),
            source: Source::Live,
            inputs: Default::default(),
        }
    }

    /// A Now stored before the pipeline cleared a P that a moving speed overruled (flagged driving, in P) is parked,
    /// not driving; one in D is driving.
    #[test]
    fn a_now_stored_as_driving_in_park_is_parked() {
        let mut n = now(State::Online, Some(Gear::P), Some(30.0));
        n.driving = true;
        assert_eq!(state_word(Some(&n)), "parked");
        assert_eq!(state_word_with(Some(&n), &[]), "parked");
        n.sample.gear = Some(Gear::D);
        assert_eq!(state_word(Some(&n)), "driving");
    }

    #[test]
    fn an_unknown_sliver_with_the_car_standing_still_is_parked_or_asleep() {
        // gear P (or speed 0) in the newest sample: parked, not unknown
        assert_eq!(state_word(Some(&now(State::Unknown, Some(Gear::P), None))), "parked");
        assert_eq!(state_word(Some(&now(State::Unknown, None, Some(0.0)))), "parked");
        // nothing says the car stands still: still unknown
        assert_eq!(state_word(Some(&now(State::Unknown, Some(Gear::D), Some(30.0)))), "unknown");
        assert_eq!(state_word(None), "unknown");
        // the newest log closed quiet (asleep after the newest sample), then an unknown sliver: asleep
        let n = now(State::Unknown, Some(Gear::P), None);
        let spans =
            [span(State::Unknown, 20_000, 21_000), span(State::Asleep, 10_500, 20_000), span(State::Online, 0, 10_500)];
        assert_eq!(state_word_with(Some(&n), &spans), "asleep");
        // the newest non-unknown span is online: parked
        assert_eq!(state_word_with(Some(&n), &spans[2..]), "parked");
    }

    /// The version an admin typed for the newest update stands on the Overview and MQTT, as on the Software page,
    /// beside an input that read another since.
    #[test]
    fn a_typed_version_is_shown_over_an_inputs() {
        let read = model::Sourced {
            value: "2026.44.1".to_string(),
            at_ms: 9_000,
            input: model::Input::TeslaApi,
            stale: false,
        };
        let o = model::OffCanNow { version: Some(read), ..model::OffCanNow::default() };
        let newest = |source: Option<&'static str>| NewestUpdate {
            update: model::Update {
                car: 1,
                version: "2026.44.2".into(),
                start_ms: 5_000,
                end_ms: Some(5_000),
                source: Source::Live,
                inputs: Default::default(),
            },
            source,
            fingerprint: true,
            live_held: false,
            fallback: None,
        };
        let shown = |n: &NewestUpdate| software_now(&o, Some(n)).unwrap().version;
        assert_eq!(shown(&newest(Some("owner"))), "2026.44.2");
        assert_eq!(shown(&newest(Some("teslafi"))), "2026.44.1");
    }

    const MIN: u64 = timeline::MIN_ASLEEP_MS;

    #[test]
    fn a_charging_car_is_charging_even_with_quiet_buses() {
        // the newest span is asleep (the buses are quiet), but the car shows charging: charging wins, whichever
        // input says so
        let n = now(State::Asleep, Some(Gear::P), None);
        let late = n.at_ms + 10 * MIN;
        assert_eq!(state_word_at(Some(&n), late), "asleep");
        for set in [(|s: &mut Sample| s.charging = Some(true)) as fn(&mut Sample), |s| s.charge_power_kw = Some(11.0)] {
            let mut c = now(State::Asleep, Some(Gear::P), None);
            set(&mut c.sample);
            assert_eq!(state_word_at(Some(&c), late), "charging");
            assert_eq!(state_word_at(Some(&c), c.at_ms + 1000), "charging");
        }
        // the same with the state not yet worked out after the quiet log (unknown, then asleep after the sample)
        let mut c = now(State::Unknown, Some(Gear::P), None);
        c.sample.charging = Some(true);
        let spans = [span(State::Unknown, 20_000, 21_000), span(State::Asleep, 10_500, 20_000)];
        assert_eq!(state_word_with_at(Some(&c), &spans, late), "charging");
    }

    #[test]
    fn a_quiet_shorter_than_the_minimum_is_not_asleep_yet() {
        let n = now(State::Asleep, Some(Gear::P), None);
        assert_eq!(state_word_at(Some(&n), n.at_ms + 55_000), "parked");
        assert_eq!(state_word_at(Some(&n), n.at_ms + MIN - 1), "parked");
        assert_eq!(state_word_at(Some(&n), n.at_ms + MIN), "asleep");
        let n = now(State::Unknown, Some(Gear::P), None);
        let spans = [span(State::Unknown, 20_000, 21_000), span(State::Asleep, 10_500, 20_000)];
        assert_eq!(state_word_with_at(Some(&n), &spans, n.at_ms + 55_000), "parked");
        assert_eq!(state_word_with_at(Some(&n), &spans, n.at_ms + MIN), "asleep");
    }

    #[test]
    fn a_charge_sign_before_the_buses_went_quiet_runs_out() {
        // no time to full: the sign holds for the longest carry, then the car is asleep
        let mut n = now(State::Asleep, Some(Gear::P), None);
        n.sample.charging = Some(true);
        let cap = timeline::MAX_CHARGE_CARRY_MS;
        assert_eq!(state_word_at(Some(&n), n.at_ms + cap - 1), "charging");
        assert_eq!(state_word_at(Some(&n), n.at_ms + cap), "asleep");
        // 20 minutes to full: those and the slack
        n.sample.extra.time_to_full_min = Some(20.0);
        let carry = timeline::charge_carry_ms(&n.sample);
        assert_eq!(carry, 35 * 60_000);
        assert_eq!(state_word_at(Some(&n), n.at_ms + carry - 1), "charging");
        assert_eq!(state_word_at(Some(&n), n.at_ms + carry), "asleep");
        // the timeline's online stretch of the quiet gap (no bus awake, SMO's logs alone) after the newest sample
        // says the same, though the stored state is online
        n.state = Some(State::Online);
        let mut quiet = span(State::Online, 10_900, 11_000);
        quiet.inputs = model::Inputs::SMO;
        let mut awake = span(State::Online, 0, 10_900);
        awake.buses = vec!["can0".into()];
        let spans = [quiet, awake.clone()];
        assert_eq!(state_word_with_at(Some(&n), &spans, n.at_ms + carry - 1), "charging");
        assert_eq!(state_word_with_at(Some(&n), &spans, n.at_ms + carry), "asleep");
        // a car still awake (the newest span has its buses) charges on whatever the time
        assert_eq!(state_word_with_at(Some(&n), &[awake], n.at_ms + 10 * carry), "charging");
    }

    #[test]
    fn the_state_word_changes_when_the_quiet_becomes_a_sleep_or_the_charge_sign_runs_out() {
        let n = now(State::Asleep, Some(Gear::P), None);
        assert_eq!(state_changes_at(Some(&n), &[], n.at_ms + 1000), Some(n.at_ms + MIN));
        assert_eq!(state_changes_at(Some(&n), &[], n.at_ms + MIN), None, "asleep: nothing changes");
        let mut c = n.clone();
        c.sample.charging = Some(true);
        let carry = timeline::charge_carry_ms(&c.sample);
        assert_eq!(state_changes_at(Some(&c), &[], c.at_ms + 1000), Some(c.at_ms + carry));
        assert_eq!(state_changes_at(Some(&c), &[], c.at_ms + carry), None);
        // a car awake does not change on its own
        let mut d = now(State::Online, Some(Gear::P), None);
        assert_eq!(state_changes_at(Some(&d), &[], d.at_ms + 1000), None);
        d.driving = true;
        assert_eq!(state_changes_at(Some(&d), &[], d.at_ms + 1000), None);
        assert_eq!(state_changes_at(None, &[], 0), None);
    }

    /// The marks of age turn within a minute after their time, the earliest first, then none is left.
    #[test]
    fn the_marks_of_age_turn_once_their_time_is_past() {
        let t = 1_800_000_000_000;
        let none = model::OffCanNow::default();
        let due = marks_change_at(Some(t), None, &none, 7, t).unwrap();
        assert!(due > t + STALE_MS && due <= t + STALE_MS + MARK_STEP_MS, "{due}");
        let next = marks_change_at(Some(t + 1), None, &none, 7, t);
        assert_eq!(next, Some(due), "one time for data that comes every second");
        assert_eq!(marks_change_at(Some(t), None, &none, 8, t), Some(due + 1000), "each car at a second of its own");
        assert_eq!(marks_change_at(Some(t), None, &none, 7, due), None, "stale: nothing more turns");
        assert_eq!(marks_change_at(None, None, &none, 7, t), None);
        // a day after its newest log's data the car is not healthy any more: MQTT is told then
        let silent = marks_change_at(Some(t), Some(t), &none, 7, due).unwrap();
        assert!(silent > t + 24 * STALE_MS && silent <= t + 24 * STALE_MS + MARK_STEP_MS, "{silent}");
        // a route read with it is old after 10 minutes, the lock state after an hour
        let read = |value: bool| model::Sourced { value, at_ms: t, input: model::Input::TeslafiApi, stale: false };
        let route = model::Sourced { value: 12.0, at_ms: t, input: model::Input::TeslafiApi, stale: false };
        let o = model::OffCanNow { locked: Some(read(false)), route_km: Some(route), ..model::OffCanNow::default() };
        let first = marks_change_at(None, None, &o, 7, t).unwrap();
        assert!(first > t + 600_000 && first <= t + 600_000 + MARK_STEP_MS, "{first}");
        assert_eq!(marks_change_at(None, None, &o, 7, first), Some(due), "then the lock state");
        assert_eq!(marks_change_at(None, None, &o, 7, due), None);
        // a departure an hour and a half away passes long before its reading is old
        let leaves = model::Sourced { value: t + 5_400_000, at_ms: t, input: model::Input::TeslafiApi, stale: false };
        let o = model::OffCanNow { scheduled_departure_ms: Some(leaves), ..model::OffCanNow::default() };
        let passed = marks_change_at(None, None, &o, 7, t).unwrap();
        assert!(passed > t + 5_400_000 && passed <= t + 5_400_000 + MARK_STEP_MS, "{passed}");
    }

    /// A car that drives and goes silent is sent once more when its data turns stale, though its state word stays: the
    /// Now made from then on is stale, and nothing more is timed.
    #[test]
    fn a_car_gone_silent_mid_drive_is_sent_again_when_its_data_turns_stale() {
        let (_dir, e, car) = crate::live_can::tests::kit();
        let t = now_ms();
        let mut n = now(State::Online, Some(Gear::D), Some(100.0));
        (n.car, n.at_ms, n.sample.t_ms, n.driving) = (car, t - 30 * 60_000, t - 30 * 60_000, true);
        e.db().set_now(n).unwrap();
        let view = |received: u64| {
            let meta = records::CarMeta { last_arrived_ms: Some(received), ..Default::default() };
            records::put_meta(e.db(), car, &meta).unwrap();
            let v = now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
            assert_eq!(v.state, "driving");
            (v.stale, state_changes(&e, car))
        };
        let received = t - 30 * 60_000;
        let (stale, due) = view(received);
        assert!(!stale);
        assert!(due.is_some_and(|d| d > received + STALE_MS && d <= received + STALE_MS + MARK_STEP_MS), "{due:?}");
        assert_eq!(view(t - STALE_MS - 2 * MARK_STEP_MS), (true, None));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod live_values_tests {
    use super::*;
    use crate::live_can::LiveCanNow;
    use model::Origin;

    const T: u64 = 1_800_000_000_000;

    fn stored() -> (tempfile::TempDir, NowView) {
        let (dir, e, car) = crate::live_can::tests::kit();
        (dir, now_view(&e, car, super::super::vehicle::BuildRead::Kept).unwrap())
    }

    fn live(sample: Sample) -> LiveCanNow {
        LiveCanNow {
            seen: live_seen(&sample),
            sample,
            arrived_ms: T + 500,
            age_ms: 1_000,
            frames: 10,
            gear_held: None,
            charging_held: None,
            time_to_full_since_ms: None,
            doing_since_ms: None,
            doing_odometer_km: None,
            lv: Default::default(),
        }
    }

    /// The live stream shows the car driving: it installs none. A parked car's stream leaves the word as it stands.
    #[test]
    fn a_car_the_stream_shows_driving_installs_nothing() {
        let (_d, mut base) = stored();
        let said = T - 600_000;
        (base.state, base.since_ms) = ("parked", Some(said));
        base.live_basis.installs_since = Some(said);
        let sources = [model::Origin::TeslaApi.into()];
        base.off_can.update_installing = Some(SV { value: true, at_ms: said, sources, stale: false });
        let shown = |gear: Gear| {
            let v = live(Sample { t_ms: T, gear: Some(gear), ..Sample::default() });
            let mut n = base.clone();
            with_live_as(&mut n, &v, None, T + 1_000, LiveMode::Overview);
            let installs = n.off_can.update_installing.is_some_and(|i| i.value);
            assert_eq!(n.awake_reasons.contains(&"software_update"), installs, "{:?}", n.awake_reasons);
            installs
        };
        assert!(shown(Gear::P));
        assert!(!shown(Gear::D));
    }

    /// Since when the car stands where it is follows a drive the stream alone saw, by the odometer: none while it
    /// drives, when it stopped where the stream saw that, and not known where it did not.
    #[test]
    fn a_drive_only_the_stream_saw_ends_the_old_here_since() {
        let (_d, mut base) = stored();
        let before = T - 3_600_000;
        (base.state, base.since_ms, base.here_since_ms) = ("parked", Some(before), Some(before));
        base.live_basis.s.odometer_km = Some(1_000.0);
        let view = |gear: Gear, km: f64, changed: Option<u64>| {
            let mut v = live(Sample { t_ms: T, gear: Some(gear), odometer_km: Some(km), ..Sample::default() });
            v.doing_since_ms = changed;
            v.seen |= if changed.is_some() { SEEN_DOING_CHANGED } else { 0 };
            v
        };
        let here = |v: &LiveCanNow| {
            let mut n = base.clone();
            with_live_as(&mut n, v, None, T, LiveMode::Overview);
            n.here_since_ms
        };
        assert_eq!(here(&view(Gear::P, 1_000.0, None)), Some(before), "it stood still");
        assert_eq!(here(&view(Gear::D, 1_005.0, Some(T - 60_000))), None, "driving");
        assert_eq!(here(&view(Gear::P, 1_005.0, Some(T - 10_000))), Some(T - 10_000), "stopped then");
        assert_eq!(here(&view(Gear::P, 1_000.0, Some(T - 10_000))), Some(before), "a charge ended: it never moved");
        assert_eq!(here(&view(Gear::P, 1_005.0, None)), None, "when it stopped nobody saw");
        // the stream stopped since
        let mut n = base.clone();
        last_live_over(&mut n, &view(Gear::P, 1_005.0, None), T);
        assert_eq!(n.here_since_ms, None);
    }

    /// Parked with a door open, Sentry and Tow mode on, a trailer, the cable in, the odometer and four tyres in wheel
    /// order.
    fn parked() -> Sample {
        let mut s = Sample {
            t_ms: T,
            gear: Some(Gear::P),
            odometer_km: Some(12_345.6),
            tpms_bar: [Some(2.9), Some(2.875), Some(2.8), Some(2.825)],
            soc_bms: Some(61.2),
            ..Sample::default()
        };
        let x = &mut s.extra;
        x.door_fl = Some(true);
        x.door_fr = Some(false);
        x.sentry_mode = Some(true);
        x.tow_mode = Some(true);
        x.trailer = Some("connected".into());
        x.keep_climate = Some("dog".into());
        x.climate_on = Some(true);
        x.plugged_in = Some(true);
        x.tires_mapped = Some(true);
        x.tire_temp_c = [Some(21.0), Some(22.0), Some(23.0), Some(24.0)];
        x.tire_battery_v = [Some(2.98), Some(3.01), None, Some(2.94)];
        x.setpoint_left_c = Some(21.5);
        s
    }

    fn kind(v: &serde_json::Value) -> Option<&str> {
        v["sources"][0]["kind"].as_str()
    }

    #[test]
    fn the_overview_shows_the_streams_doors_modes_cable_odometer_and_tyres_and_falls_back_when_it_stops() {
        let (_d, base) = stored();
        let mut n = base.clone();
        shown_over(&mut n, &live(parked()), None, T + 1_000, 10_000, 250);
        let f = &n.flags;
        assert_eq!((f["doors"]["fl"]["value"].as_bool(), kind(&f["doors"]["fl"])), (Some(true), Some("smo_live")));
        assert_eq!(f["doors"]["fr"]["value"].as_bool(), Some(false));
        assert!(f["doors"]["rl"].is_null(), "not carried: the Now's (none)");
        assert_eq!((f["sentry"]["value"].as_bool(), f["sentry"]["at_ms"].as_u64()), (Some(true), Some(T)));
        assert_eq!(f["tow_mode"]["value"].as_bool(), Some(true));
        assert_eq!(f["trailer"]["value"].as_str(), Some("connected"));
        assert_eq!(f["keep_climate"]["value"].as_str(), Some("dog"));
        assert_eq!(f["climate"]["value"].as_str(), Some("on"));
        assert_eq!(f["sentry_event_guess"]["value"].as_bool(), Some(false), "worked out from the stream's values too");
        assert_eq!(n.charge.plugged.map(|p| (p.value, p.origin)), Some((true, Origin::SmoLive)));
        assert_eq!(n.odometer_km.map(|o| (o.value, o.origin)), Some((12_345.6, Origin::SmoLive)));
        assert_eq!(n.soc_bms_pct.map(|o| o.value), Some(61.2));
        assert_eq!(n.setpoint_left_c.map(|o| o.value), Some(21.5));
        assert_eq!(n.tyres_kpa.map(|v| v.map(|v| v.value)), [Some(290.0), Some(287.5), Some(280.0), Some(282.5)]);
        assert_eq!(n.tyres_c.map(|v| v.map(|v| v.value)), [Some(21.0), Some(22.0), Some(23.0), Some(24.0)]);
        assert_eq!(n.tyres_battery_v.map(|v| v.map(|v| v.value)), [Some(2.98), Some(3.01), None, Some(2.94)]);
        assert!(n.tyres_slots_mapped);
        assert_eq!(n.state, "parked");
        for r in ["sentry", "keep_climate_dog", "door_open"] {
            assert!(n.awake_reasons.contains(&r), "{r}: {:?}", n.awake_reasons);
        }
        assert!(n.location.is_none(), "never a position");
        // the stream stopped: the stored Now's own values, every one
        let mut gone = base.clone();
        let mut view = live(parked());
        view.age_ms = 10_001;
        shown_over(&mut gone, &view, None, T + 10_501, 10_000, 250);
        assert_eq!(gone.flags, base.flags);
        assert_eq!((gone.charge.plugged, gone.odometer_km, gone.tyres_kpa), (None, None, [None; 4]));
        assert_eq!(gone.awake_reasons, base.awake_reasons);
    }

    /// The stream stopped, and the newest log is older than its last frame: the stream's last word stays, with its own
    /// time, where the Now has an older value. A newer value stays, nothing is added, and the values of the moment stay
    /// the Now's when the car does something else by now.
    #[test]
    fn a_stopped_streams_last_word_stays_over_an_older_logs_and_never_over_a_newer_value() {
        let (_d, mut base) = stored();
        let old = |value: f64| Some(V { value, at_ms: T - 780_000, origin: Origin::Smo });
        base.pack_v = old(361.8);
        base.pack_a = old(-1.8);
        base.battery_c = old(20.0);
        base.outside_c = Some(V { value: 15.0, at_ms: T + 60_000, origin: Origin::TeslaApi });
        base.live_basis.flags.sentry = Some(V { value: false, at_ms: T - 780_000, origin: Origin::Smo });
        base.state = "charging";
        let mut s = Sample {
            t_ms: T,
            gear: Some(Gear::P),
            charging: Some(true),
            battery_voltage_v: Some(390.5),
            battery_current_a: Some(-160.0),
            battery_temp_c: Some(31.0),
            outside_temp_c: Some(12.0),
            inside_temp_c: Some(21.0),
            ..Sample::default()
        };
        s.extra.sentry_mode = Some(true);
        let mut view = live(s);
        view.age_ms = 65_000;
        let got = |v: Option<V<f64>>| v.map(|v| (v.value, v.at_ms, v.origin));
        let mut n = base.clone();
        shown_over(&mut n, &view, None, T + 65_500, 10_000, 250);
        assert_eq!(n.live.as_ref().map(|l| l.state), Some("stopped"));
        assert_eq!(got(n.pack_v), Some((390.5, T, Origin::SmoLive)));
        assert_eq!(got(n.pack_a), Some((160.0, T, Origin::SmoLive)));
        assert_eq!(got(n.battery_c), Some((31.0, T, Origin::SmoLive)));
        assert_eq!(got(n.outside_c), Some((15.0, T + 60_000, Origin::TeslaApi)), "a newer value stays");
        assert!(n.cabin_c.is_none(), "none is added");
        assert_eq!((n.flags["sentry"]["value"].as_bool(), n.flags["sentry"]["at_ms"].as_u64()), (Some(true), Some(T)));
        assert_eq!((n.inputs[0].input.kind, n.inputs[0].last_ms), ("smo_live", Some(T)));
        assert_eq!((n.state, n.since_ms), (base.state, base.since_ms), "what the car does is the Now's");
        // the car does something else by now: the current is of the charge the stream saw, the voltage is not
        let mut n = base.clone();
        n.state = "parked";
        shown_over(&mut n, &view, None, T + 65_500, 10_000, 250);
        assert_eq!(got(n.pack_a), got(base.pack_a));
        assert_eq!(got(n.battery_c), Some((31.0, T, Origin::SmoLive)));
        // a log newer than the last frame: the log's values, and the stream is no input
        let mut n = base.clone();
        for v in [&mut n.pack_v, &mut n.pack_a, &mut n.battery_c].into_iter().flatten() {
            v.at_ms = T + 1_000;
        }
        n.live_basis.flags.sentry = None;
        let (before, inputs) = (n.pack_v, n.inputs.clone());
        shown_over(&mut n, &view, None, T + 65_500, 10_000, 250);
        assert_eq!((got(n.pack_v), &n.inputs), (got(before), &inputs));
    }

    /// The cable is in and the port's own message says closed all the while, in the same frame: the port is open.
    /// With the cable out, closed stays closed; and a closed clearly newer than the cable's word stands.
    #[test]
    fn a_cable_that_is_in_holds_the_charge_port_open() {
        let (_d, base) = stored();
        let port = |plugged: bool, fresh: bool| {
            let mut s = parked();
            (s.extra.plugged_in, s.extra.charge_port_open) = (Some(plugged), Some(false));
            let mut n = base.clone();
            let old = |value: bool| Some(V { value, at_ms: T - 780_000, origin: Origin::Smo });
            (n.charge.plugged, n.live_basis.flags.charge_port_open) = (old(false), old(false));
            let mut view = live(s);
            view.age_ms = if fresh { 1_000 } else { 65_000 };
            shown_over(&mut n, &view, None, T + 1_000, 10_000, 250);
            n.flags["charge_port_open"]["value"].as_bool()
        };
        for fresh in [true, false] {
            assert_eq!(port(true, fresh), Some(true), "the stream sends: {fresh}");
            assert_eq!(port(false, fresh), Some(false), "the stream sends: {fresh}");
        }
        let at = |value: bool, at_ms: u64| Some(V { value, at_ms, origin: Origin::Smo });
        let open = |port, cable| port_with_cable(port, cable).map(|p| p.value);
        assert_eq!(open(at(false, T + NEWER_MS), at(true, T)), Some(true));
        assert_eq!(open(at(false, T + NEWER_MS + 1), at(true, T)), Some(false));
        assert_eq!(open(None, at(true, T)), None, "no word of the port is no word");
    }

    /// The range estimate leaves the pack's buffer out: at 0 % there is no way left to go.
    #[test]
    fn the_range_estimate_takes_the_buffer_off_the_energy_left() {
        assert_eq!(range_left_km(50.0, Some(3.5), 160.0), 290.625);
        assert_eq!(range_left_km(50.0, None, 160.0), 312.5, "a buffer not known is not taken off");
        assert_eq!(range_left_km(50.0, Some(204.7), 160.0), 312.5, "nor one no pack has");
        assert_eq!(range_left_km(3.5, Some(3.5), 160.0), 0.0);
        assert_eq!(range_left_km(3.2, Some(3.5), 160.0), 0.0);
        // over the Now by the live stream, with the last log's buffer where the stream has none
        let (_d, mut base) = stored();
        base.live_basis.wh_km = Some(160.0);
        base.live_basis.s.extra.buffer_kwh = Some(3.5);
        base.energy_remaining_kwh = Some(V { value: 51.0, at_ms: T - 60_000, origin: Origin::Smo });
        for age_ms in [1_000, 65_000] {
            let mut view = live(Sample { t_ms: T, energy_remaining_kwh: Some(50.0), ..Sample::default() });
            view.age_ms = age_ms;
            let mut n = base.clone();
            shown_over(&mut n, &view, None, T + 1_000, 10_000, 250);
            assert_eq!(n.est_range_km.map(|v| v.value), Some(290.6), "a frame {age_ms} ms old");
        }
    }

    /// The car says the same minutes to full for long: the end it gives moves on by a minute at a time, never by the
    /// ten minutes it stood at once, and stands still between two frames of one minute.
    #[test]
    fn the_end_of_a_charge_never_jumps_while_the_cars_minutes_stand() {
        const MIN: u64 = 60_000;
        let (_d, mut base) = stored();
        base.state = "charging";
        let ends = |minutes: f64, age: u64| {
            let mut s = Sample {
                t_ms: T,
                gear: Some(Gear::P),
                charging: Some(true),
                charge_power_kw: Some(1.1),
                soc: Some(50.0),
                soc_basis: Some(model::SocBasis::Screen),
                ..Sample::default()
            };
            s.extra.time_to_full_min = Some(minutes);
            let mut view = live(s);
            view.time_to_full_since_ms = Some(T - age);
            let mut n = base.clone();
            let h = ChargeHistory { health_test_charges: false, learned: None };
            with_live_as(&mut n, &view, Some(&h), T, LiveMode::Overview);
            n.charge.finish_ms.map(|f| f as i64 - T as i64)
        };
        let end = |age: u64| ends(700.0, age).unwrap();
        for age in [20_000, 89_000, 90_001, 3 * MIN, 10 * MIN - 1_000, 10 * MIN + 1_000, 25 * MIN] {
            let (from, to) = (end(age), 700 * MIN as i64);
            assert!((to - from).abs() <= 90_000, "after {age} ms the end is {} ms early", to - from);
        }
        assert!((end(10 * MIN - 1_000) - end(10 * MIN + 1_000)).abs() <= MIN as i64);
        // (the frame's time moves with its age: the end itself is the same)
        let told = |m: f64, age: u64| minutes_told_at(m, T, T + age, T + age + 1_000);
        assert_eq!(told(700.0, 5 * MIN), told(700.0, 5 * MIN + 250));
        assert_eq!(told(700.0, 89_999), T, "a figure in its first minute counts from its own time");
        // the last minute, said for longer: never past its end
        assert!(ends(1.0, 80_000).is_some_and(|f| f > 0));
        for age in [59_500, 61_000, 89_000, 91_000, 5 * MIN] {
            assert!(told(1.0, age) + MIN > T + age + 1_000, "after {age} ms the end is past");
        }
    }

    /// Just unplugged and in P, the drive unit asleep: the stream gives no gear, and the GPS of the parked car reads
    /// 2 mph (now and then more). It is parked, not driving; a car whose gear is out of P drives.
    #[test]
    fn a_stream_without_a_gear_does_not_drive_a_parked_car_by_its_gps() {
        let (_d, mut base) = stored();
        (base.state, base.driving) = ("charging", false);
        base.gear = Some(V { value: "P", at_ms: T - 60_000, origin: Origin::Smo });
        for kmh in [3.2, 9.0] {
            let s = Sample {
                t_ms: T,
                speed_kmh: Some(kmh),
                charging: Some(false),
                battery_voltage_v: Some(396.9),
                ..Sample::default()
            };
            let mut n = base.clone();
            shown_over(&mut n, &live(s.clone()), None, T + 200, 10_000, 250);
            assert_eq!((n.state, n.driving), ("parked", false), "{kmh} km/h");
            let mut n = base.clone();
            shown_over(&mut n, &live(Sample { gear: Some(Gear::D), ..s }), None, T + 200, 10_000, 250);
            assert_eq!((n.state, n.driving), ("driving", true));
        }
    }

    /// The places [`MOMENT_AT`] and [`CLIMATE_AT`] name are the values they say.
    #[test]
    fn the_values_of_the_moment_are_the_ones_named() {
        let mut s = Sample {
            speed_kmh: Some(1.0),
            battery_power_kw: Some(1.0),
            battery_current_a: Some(1.0),
            ..Sample::default()
        };
        s.charge_power_kw = Some(1.0);
        s.charger_voltage_v = Some(1.0);
        s.charger_current_a = Some(1.0);
        s.extra.plugged_in = Some(true);
        s.extra.rear_motor_kw = Some(1.0);
        s.extra.front_motor_kw = Some(1.0);
        s.extra.set_speed_kph = Some(1.0);
        s.extra.speed_limit_kph = Some(1.0);
        s.extra.charger_phases = Some(1.0);
        s.extra.charge_current_limit_a = Some(1.0);
        let has: Vec<usize> = (0..LIVE_VALUES.len()).filter(|i| LIVE_VALUES[*i].0(&s).is_some()).collect();
        assert_eq!(has, MOMENT_AT);
        s.extra.climate_on = Some(true);
        assert!(LIVE_WORDS[CLIMATE_AT].0(&s).is_some() && LIVE_WORDS.len() == CLIMATE_AT + 1);
    }

    /// Newest wins for these values too: an API input's Sentry newer than the newest frame stays; an older one gives
    /// way, and what keeps the car awake follows the value shown.
    #[test]
    fn a_newer_api_flag_stays_over_the_streams_and_an_older_one_gives_way() {
        let (_d, base) = stored();
        for (at, want, reason) in [(T + 1, false, false), (T - 1, true, true)] {
            let mut n = base.clone();
            n.live_basis.flags.sentry = Some(V { value: false, at_ms: at, origin: Origin::TeslaApi });
            with_live_as(&mut n, &live(parked()), None, T + 1_000, LiveMode::Overview);
            assert_eq!(n.flags["sentry"]["value"].as_bool(), Some(want), "API at {at}");
            assert_eq!(n.awake_reasons.contains(&"sentry"), reason, "API at {at}: {:?}", n.awake_reasons);
        }
    }

    /// Service Mode Plus from the stream: over the Now's older word, and gone with a stream that says service mode is
    /// off.
    #[test]
    fn the_streams_service_mode_plus_goes_over_the_nows() {
        let (_d, base) = stored();
        let shown = |service: bool, plus: bool| {
            let mut n = base.clone();
            n.live_basis.flags.service_mode = Some(V { value: true, at_ms: T - 1, origin: Origin::TeslaApi });
            let mut s = parked();
            s.extra.service_mode = Some(service);
            s.extra.service_mode_plus = Some(plus);
            with_live_as(&mut n, &live(s), None, T + 1_000, LiveMode::Overview);
            let f = &n.flags["service_mode_plus"];
            let why: Vec<_> = n.awake_reasons.iter().copied().filter(|r| r.starts_with("service_mode")).collect();
            (f["value"].as_bool(), kind(f).map(str::to_owned), why)
        };
        let live = || Some("smo_live".to_owned());
        assert_eq!(shown(true, true), (Some(true), live(), vec!["service_mode_plus"]));
        assert_eq!(shown(true, false), (Some(false), live(), vec!["service_mode"]));
        assert_eq!(shown(false, false), (Some(false), live(), vec![]));
    }

    /// The stream's tyres in 0x219's own slot order (their wheels not known yet) never go over a Now's in wheel
    /// order: which slot is which wheel is not known. In wheel order they stand in for a Now's in slot order, all four.
    #[test]
    fn the_streams_tyres_go_over_the_nows_only_in_the_same_order() {
        let (_d, base) = stored();
        let mut mapped = base.clone();
        mapped.tyres_kpa =
            [0, 1, 2, 3].map(|i| Some(V { value: 250.0 + i as f64, at_ms: T - 60_000, origin: Origin::Smo }));
        mapped.tyres_slots_mapped = true;
        let mut slots = parked();
        slots.extra.tires_mapped = Some(false);
        let mut n = mapped.clone();
        with_live_as(&mut n, &live(slots), None, T + 1_000, LiveMode::Overview);
        assert_eq!(n.tyres_kpa, mapped.tyres_kpa);
        assert!(n.tyres_slots_mapped);
        // a Now in slot order, the stream's in wheel order with three tyres: all four the stream's
        let mut unmapped = mapped.clone();
        unmapped.tyres_slots_mapped = false;
        let mut wheels = parked();
        wheels.tpms_bar[3] = None;
        let mut n = unmapped.clone();
        with_live_as(&mut n, &live(wheels), None, T + 1_000, LiveMode::Overview);
        assert_eq!(n.tyres_kpa.map(|v| v.map(|v| v.value)), [Some(290.0), Some(287.5), Some(280.0), None]);
        assert!(n.tyres_slots_mapped);
    }

    /// On the Stream Deck a door the stream stopped giving is none; on the Overview the Now's own.
    #[test]
    fn a_flag_the_stream_stopped_giving_is_none_on_the_deck_and_the_nows_on_the_overview() {
        let (_d, base) = stored();
        let mut b = base.clone();
        b.live_basis.flags.doors[0] = Some(V { value: false, at_ms: T - 90_000, origin: Origin::Smo });
        b.flags = flags_json(&b.live_basis.flags);
        let mut view = live(Sample { t_ms: T, speed_kmh: Some(0.0), ..Sample::default() });
        view.seen |= live_seen(&parked());
        let mut over = b.clone();
        with_live_as(&mut over, &view, None, T + 1_000, LiveMode::Overview);
        assert_eq!(over.flags["doors"]["fl"], b.flags["doors"]["fl"]);
        let mut deck = b.clone();
        with_live_as(&mut deck, &view, None, T + 1_000, LiveMode::Deck);
        assert!(deck.flags["doors"]["fl"].is_null());
    }

    /// The car stops sending its odometer once parked (it does not change then): the deck keeps the Now's own odometer
    /// where any other number the stream stopped giving is none.
    #[test]
    fn the_deck_keeps_the_nows_odometer_when_the_stream_stops_giving_it() {
        let only = Sample { t_ms: T, odometer_km: Some(12_345.6), ..Sample::default() };
        assert_eq!(live_seen(&only), 1 << ODOMETER_AT, "ODOMETER_AT is the odometer's place in LIVE_VALUES");
        let (_d, base) = stored();
        let mut b = base.clone();
        b.odometer_km = Some(V { value: 12_345.6, at_ms: T - 90_000, origin: Origin::Smo });
        b.battery_c = Some(V { value: 20.0, at_ms: T - 90_000, origin: Origin::Smo });
        let mut view = live(Sample { t_ms: T, speed_kmh: Some(0.0), ..Sample::default() });
        view.seen |= live_seen(&parked()) | live_seen(&Sample { battery_temp_c: Some(20.0), ..Sample::default() });
        let mut deck = b.clone();
        with_live_as(&mut deck, &view, None, T + 1_000, LiveMode::Deck);
        assert_eq!(deck.odometer_km.map(|o| o.value), Some(12_345.6));
        assert_eq!(deck.battery_c, None, "any other number the stream stopped giving is none on the deck");
    }

    /// Between two refreshes a flag that did not change keeps the time last sent, as the numbers do.
    #[test]
    fn a_live_flag_that_did_not_change_keeps_the_time_last_sent() {
        let (_d, base) = stored();
        let mut before = base.clone();
        shown_over(&mut before, &live(parked()), None, T + 1_000, 10_000, 250);
        let mut later = parked();
        later.t_ms = T + 250;
        later.extra.door_fl = Some(false);
        let mut n = base.clone();
        shown_over(&mut n, &live(later), None, T + 1_250, 10_000, 250);
        hold_live_times(&mut n, &before);
        assert_eq!(n.flags["sentry"], before.flags["sentry"], "unchanged: the same pair");
        assert_eq!(n.flags["doors"]["fl"]["at_ms"].as_u64(), Some(T + 250), "changed: its new time");
        assert_eq!(n.odometer_km, before.odometer_km);
        assert_eq!(n.tyres_kpa, before.tyres_kpa);
    }

    /// The stream says the cable is out: the line's volts, amps and charge power are none, not the Now's older ones (the
    /// Now shows none unplugged, the Stream Deck none either); plugged in, the stream's.
    #[test]
    fn unplugged_by_the_stream_the_line_has_no_volts() {
        let (_d, base) = stored();
        let mut b = base.clone();
        b.charge.volts_v = Some(V { value: 230.0, at_ms: T - 60_000, origin: Origin::Smo });
        b.charge.amps_a = Some(V { value: 16.0, at_ms: T - 60_000, origin: Origin::Smo });
        b.charge.power_kw = Some(V { value: 7.2, at_ms: T - 60_000, origin: Origin::Smo });
        let mut out = Sample { t_ms: T, charging: Some(false), ..Sample::default() };
        out.extra.plugged_in = Some(false);
        let mut n = b.clone();
        with_live_as(&mut n, &live(out), None, T + 1_000, LiveMode::Overview);
        assert_eq!((n.charge.volts_v, n.charge.amps_a, n.charge.power_kw), (None, None, None));
        let mut on =
            Sample { t_ms: T, charger_voltage_v: Some(231.4), charger_current_a: Some(15.96), ..Sample::default() };
        on.extra.plugged_in = Some(true);
        let mut n = b.clone();
        with_live_as(&mut n, &live(on), None, T + 1_000, LiveMode::Overview);
        assert_eq!(n.charge.volts_v.map(|v| (v.value, v.origin)), Some((231.0, Origin::SmoLive)));
        assert_eq!(n.charge.amps_a.map(|v| v.value), Some(16.0));
    }

    /// The charge reached its limit with the cable still in: the last log's charging power, and what it ran on, do not
    /// stand beside "complete"; the line's volts do, and a value newer than the stream's, and the stream's own.
    #[test]
    fn a_charge_done_with_the_cable_in_has_no_power_left_of_the_last_log() {
        let (_d, base) = stored();
        let mut b = base.clone();
        let smo = Origin::Smo;
        b.state = "charging";
        b.charge.volts_v = Some(V { value: 230.0, at_ms: T - 60_000, origin: smo });
        b.charge.power_kw = Some(V { value: 7.2, at_ms: T - 60_000, origin: smo });
        b.charge.kind = Some(V { value: "ac", at_ms: T - 60_000, origin: smo });
        b.charge.phases = Some(V { value: 3.0, at_ms: T - 60_000, origin: smo });
        b.charge.limit_source = Some(V { value: "car", at_ms: T - 60_000, origin: smo });
        let mut done = Sample { t_ms: T, gear: Some(Gear::P), charging: Some(false), ..Sample::default() };
        done.extra.plugged_in = Some(true);
        done.extra.charge_status = Some("complete".into());
        done.extra.charge_current_limit_a = Some(32.0);
        for mode in [LiveMode::Overview, LiveMode::Deck] {
            let mut n = b.clone();
            with_live_as(&mut n, &live(done.clone()), None, T + 1_000, mode);
            assert_eq!((n.state, n.charge.status.map(|s| s.value)), ("parked", Some("complete")), "{mode:?}");
            assert_eq!((n.charge.power_kw, n.charge.kind, n.charge.phases), (None, None, None), "{mode:?}");
            assert_eq!(n.charge.limit_source, None, "{mode:?}");
            assert_eq!(n.charge.pilot_a.map(|v| v.value), Some(32.0), "{mode:?}: the stream's own");
            assert_eq!(n.charge.volts_v.map(|v| v.value), Some(230.0), "{mode:?}");
        }
        b.charge.power_kw = Some(V { value: 7.2, at_ms: T + 1, origin: Origin::TeslaApi });
        with_live_as(&mut b, &live(done), None, T + 1_000, LiveMode::Overview);
        assert_eq!(b.charge.power_kw.map(|v| v.value), Some(7.2), "newer than the stream");
    }

    /// A stream that says only that the car does not charge: never "disconnected" while the cable is in or not known to
    /// be out, and no older word the stream says is no more ("charging", "disconnected") is left either.
    #[test]
    fn a_stream_not_charging_is_unplugged_only_when_it_says_the_cable_is_out() {
        let (_d, base) = stored();
        let sample = |plugged: Option<bool>| {
            let mut s = Sample { t_ms: T, gear: Some(Gear::P), charging: Some(false), ..Sample::default() };
            s.extra.plugged_in = plugged;
            s
        };
        for mode in [LiveMode::Overview, LiveMode::Deck] {
            let status = |was: &'static str, s: Sample| {
                let mut n = base.clone();
                n.charge.status = Some(V { value: was, at_ms: T - 60_000, origin: Origin::Smo });
                with_live_as(&mut n, &live(s), None, T + 1_000, mode);
                n.charge.status.map(|w| w.value)
            };
            assert_eq!(status("charging", sample(Some(true))), None, "{mode:?}");
            assert_eq!(status("charging", sample(None)), None, "{mode:?}");
            assert_eq!(status("disconnected", sample(Some(true))), None, "{mode:?}");
            assert_eq!(status("complete", sample(Some(true))), Some("complete"), "{mode:?}");
            assert_eq!(status("complete", sample(Some(false))), Some("disconnected"), "{mode:?}");
            let drives = Sample { gear: Some(Gear::D), ..sample(None) };
            assert_eq!(status("complete", drives), Some("disconnected"), "{mode:?}");
        }
    }

    /// A drive only the stream saw ended: parked since then, until the logs reach that moment (the history's own word
    /// then); parked as the stream began is no news.
    #[test]
    fn parked_since_the_end_of_a_drive_only_the_stream_saw() {
        let (_d, base) = stored();
        let mut b = base.clone();
        b.state = "parked";
        b.since_ms = Some(T - 10 * 3_600_000);
        let input = |last: u64| InputNow { input: Origin::Smo.into(), last_ms: Some(last), received_ms: None };
        b.inputs = vec![input(T - 9 * 3_600_000)];
        let mut view = live(Sample { t_ms: T, gear: Some(Gear::P), ..Sample::default() });
        view.doing_since_ms = Some(T - 5_000);
        let since = |b: &NowView, view: &LiveCanNow| {
            let mut n = b.clone();
            with_live_as(&mut n, view, None, T + 1_000, LiveMode::Overview);
            assert_eq!(n.state, "parked");
            n.since_ms
        };
        assert_eq!(since(&b, &view), b.since_ms, "the stream began with the car parked");
        view.seen |= SEEN_DOING_CHANGED;
        assert_eq!(since(&b, &view), Some(T - 5_000));
        b.inputs = vec![input(T - 4_000)];
        assert_eq!(since(&b, &view), b.since_ms, "the logs know of the stop");
    }

    /// The stream saw the drive begin at a minute to `T`; the Now has it from an API's first reading half a minute
    /// later: since when, its start and its km are the stream's, also once the stream stopped. A drive that began in
    /// the Now after the stream stopped is another one, and one the Now has from before the stream's first frames
    /// stays as it is.
    #[test]
    fn a_drive_goes_on_since_the_stream_saw_it_begin() {
        let (_d, mut base) = stored();
        let began = T - 60_000;
        let km = |value: f64| Some(V { value, at_ms: T - 1_000, origin: Origin::TeslaApi });
        (base.state, base.driving, base.odometer_km) = ("driving", true, km(1_000.9));
        let shown = |own: u64, age_ms: u64| {
            let mut n = base.clone();
            n.since_ms = Some(own);
            n.live_basis.drive_odometer_km = Some(1_000.5);
            n.drive = Some(DriveNow {
                drive_id: "1".into(),
                start_ms: own,
                distance_km: Some(0.4),
                energy_kwh: None,
                provisional: false,
            });
            let sample = Sample { t_ms: T, gear: Some(Gear::D), odometer_km: Some(1_001.0), ..Sample::default() };
            let mut view = live(sample);
            (view.age_ms, view.doing_since_ms, view.doing_odometer_km) = (age_ms, Some(began), Some(1_000.0));
            shown_over(&mut n, &view, None, T + age_ms, 10_000, 250);
            let d = n.drive.unwrap();
            assert_eq!(n.since_ms, Some(d.start_ms));
            (d.start_ms, d.distance_km)
        };
        for age_ms in [1_000, 65_000] {
            assert_eq!(shown(T - 30_000, age_ms), (began, Some(1.0)), "the newest frame {age_ms} ms old");
            assert_eq!(shown(T - 90_000, age_ms).0, T - 90_000, "a drive from before the stream");
        }
        assert_eq!(shown(T + 30_000, 65_000).0, T + 30_000, "another drive");
    }
}

#[cfg(test)]
#[path = "now_charge_tests.rs"]
mod charge_tests;
