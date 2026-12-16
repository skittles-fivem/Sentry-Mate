//! The four reads of the Wall Connector's local API, and their answers parsed tolerantly.
//!
//! [`Read`] is the whole list of what this crate can ask: four `GET`s under `/api/1/`. There is no way to build any
//! other request (no `POST`, nothing that changes the connector).
//!
//! Field names differ a little between firmware versions (`currentA_a` or `current_a_a`, `grid_hz` or
//! `grid_freq_hz`, a flag as `true` or `1`, a number as `"231.5"`): every field is looked up by its name with case
//! and underscores left out, through a short list of known other names. A field that is missing is `None`, never an
//! error; a temperature that cannot be one (a sensor's filler, [`temps::real`]) is `None` too; a field this crate does
//! not know is kept, as sent, in `raw`. Only an answer that is not a JSON object is
//! refused ([`ParseError`]).

use crate::temps;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// What this crate may ask a Wall Connector: these four, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Read {
    Vitals,
    Lifetime,
    Version,
    WifiStatus,
}

impl Read {
    pub const ALL: [Read; 4] = [Read::Vitals, Read::Lifetime, Read::Version, Read::WifiStatus];

    /// The path of the read (always under `/api/1/`).
    pub fn path(self) -> &'static str {
        match self {
            Read::Vitals => "/api/1/vitals",
            Read::Lifetime => "/api/1/lifetime",
            Read::Version => "/api/1/version",
            Read::WifiStatus => "/api/1/wifi_status",
        }
    }

    /// Its word (`vitals`, `lifetime`, `version`, `wifi_status`).
    pub fn word(self) -> &'static str {
        match self {
            Read::Vitals => "vitals",
            Read::Lifetime => "lifetime",
            Read::Version => "version",
            Read::WifiStatus => "wifi_status",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("the answer is not JSON")]
    NotJson,
    #[error("the answer is not a JSON object")]
    NotObject,
}

/// A field name with its case and underscores left out: `currentA_a` and `current_a_a` are both `currentaa`.
fn norm(k: &str) -> String {
    k.chars().filter(|c| *c != '_' && *c != '-').flat_map(char::to_lowercase).collect()
}

/// An answer's fields by their [`norm`]ed name, taken one by one; what is left is the raw rest.
struct Fields {
    map: Map<String, Value>,
}

impl Fields {
    fn parse(body: &[u8]) -> Result<Fields, ParseError> {
        match serde_json::from_slice::<Value>(body) {
            Ok(Value::Object(map)) => Ok(Fields { map }),
            Ok(_) => Err(ParseError::NotObject),
            Err(_) => Err(ParseError::NotJson),
        }
    }

    /// The first of `names` the answer has (compared [`norm`]ed), taken out.
    fn take(&mut self, names: &[&str]) -> Option<Value> {
        let wanted: Vec<String> = names.iter().map(|n| norm(n)).collect();
        let key = self.map.keys().find(|k| wanted.contains(&norm(k))).cloned()?;
        self.map.remove(&key)
    }

    fn f64(&mut self, names: &[&str]) -> Option<f64> {
        self.take(names).as_ref().and_then(as_f64)
    }

    fn u64(&mut self, names: &[&str]) -> Option<u64> {
        self.f64(names).filter(|v| *v >= 0.0 && v.is_finite()).map(|v| v.round() as u64)
    }

    fn i64(&mut self, names: &[&str]) -> Option<i64> {
        self.f64(names).filter(|v| v.is_finite()).map(|v| v.round() as i64)
    }

    fn bool(&mut self, names: &[&str]) -> Option<bool> {
        self.take(names).as_ref().and_then(as_bool)
    }

    fn string(&mut self, names: &[&str]) -> Option<String> {
        match self.take(names)? {
            Value::String(s) => Some(clean(&s)).filter(|s| !s.is_empty()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    /// What no field took.
    fn rest(self) -> Map<String, Value> {
        self.map
    }
}

/// A number, or a string holding one.
fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// `true`/`false`, `1`/`0`, or the same as a string.
fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|x| x != 0.0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Printable, at most 128 characters.
fn clean(s: &str) -> String {
    s.trim().chars().filter(|c| !c.is_control()).take(128).collect()
}

/// `/api/1/vitals`: what the connector measures now.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Vitals {
    pub contactor_closed: Option<bool>,
    pub vehicle_connected: Option<bool>,
    pub session_s: Option<u64>,
    pub grid_v: Option<f64>,
    pub grid_hz: Option<f64>,
    pub vehicle_current_a: Option<f64>,
    pub current_a_a: Option<f64>,
    pub current_b_a: Option<f64>,
    pub current_c_a: Option<f64>,
    pub current_n_a: Option<f64>,
    pub voltage_a_v: Option<f64>,
    pub voltage_b_v: Option<f64>,
    pub voltage_c_v: Option<f64>,
    pub relay_coil_v: Option<f64>,
    pub pcba_temp_c: Option<f64>,
    pub handle_temp_c: Option<f64>,
    pub mcu_temp_c: Option<f64>,
    pub uptime_s: Option<u64>,
    pub input_thermopile_uv: Option<f64>,
    pub prox_v: Option<f64>,
    pub pilot_high_v: Option<f64>,
    pub pilot_low_v: Option<f64>,
    pub session_energy_wh: Option<f64>,
    pub config_status: Option<i64>,
    pub evse_state: Option<i64>,
    #[serde(default)]
    pub current_alerts: Vec<String>,
    /// The fields this crate does not know, as sent.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub raw: Map<String, Value>,
}

/// A current this small or less is no current on that phase (amps).
pub const PHASE_MIN_A: f64 = 1.0;

impl Vitals {
    pub fn parse(body: &[u8]) -> Result<Vitals, ParseError> {
        let mut f = Fields::parse(body)?;
        let current_alerts = match f.take(&["current_alerts", "alerts"]) {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(clean(s)),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .take(32)
                .collect(),
            _ => Vec::new(),
        };
        Ok(Vitals {
            contactor_closed: f.bool(&["contactor_closed", "contactor"]),
            vehicle_connected: f.bool(&["vehicle_connected", "car_connected"]),
            session_s: f.u64(&["session_s", "session_time_s"]),
            grid_v: f.f64(&["grid_v", "grid_voltage_v"]),
            grid_hz: f.f64(&["grid_hz", "grid_freq_hz", "grid_frequency_hz"]),
            vehicle_current_a: f.f64(&["vehicle_current_a", "car_current_a"]),
            current_a_a: f.f64(&["currentA_a", "current_a_a", "currentA"]),
            current_b_a: f.f64(&["currentB_a", "current_b_a", "currentB"]),
            current_c_a: f.f64(&["currentC_a", "current_c_a", "currentC"]),
            current_n_a: f.f64(&["currentN_a", "current_n_a", "currentN"]),
            voltage_a_v: f.f64(&["voltageA_v", "voltage_a_v", "voltageA"]),
            voltage_b_v: f.f64(&["voltageB_v", "voltage_b_v", "voltageB"]),
            voltage_c_v: f.f64(&["voltageC_v", "voltage_c_v", "voltageC"]),
            relay_coil_v: f.f64(&["relay_coil_v"]),
            pcba_temp_c: temps::real(f.f64(&["pcba_temp_c", "pcb_temp_c"])),
            handle_temp_c: temps::real(f.f64(&["handle_temp_c"])),
            mcu_temp_c: temps::real(f.f64(&["mcu_temp_c"])),
            uptime_s: f.u64(&["uptime_s"]),
            input_thermopile_uv: f.f64(&["input_thermopile_uv"]),
            prox_v: f.f64(&["prox_v"]),
            pilot_high_v: f.f64(&["pilot_high_v"]),
            pilot_low_v: f.f64(&["pilot_low_v"]),
            session_energy_wh: f.f64(&["session_energy_wh", "session_energy"]),
            config_status: f.i64(&["config_status"]),
            evse_state: f.i64(&["evse_state"]),
            current_alerts,
            raw: f.rest(),
        })
    }

    /// Whether a car is plugged in or the contactor is closed: a session is on.
    pub fn in_session(&self) -> bool {
        self.contactor_closed == Some(true) || self.vehicle_connected == Some(true)
    }

    /// The phase currents (A, B, C) that are known.
    fn phase_currents(&self) -> [Option<f64>; 3] {
        [self.current_a_a, self.current_b_a, self.current_c_a]
    }

    /// The current the car draws: `vehicle_current_a`, else the largest phase current.
    pub fn current(&self) -> Option<f64> {
        self.vehicle_current_a.or_else(|| self.phase_currents().into_iter().flatten().reduce(f64::max))
    }

    /// The grid voltage: `grid_v`, else the mean of the phase voltages that are known and plausible for a supply
    /// (above [`SUPPLY_MIN_V`], else, with none that high, above 50 V).
    pub fn voltage(&self) -> Option<f64> {
        if let Some(v) = self.grid_v.filter(|v| *v > 0.0) {
            return Some(v);
        }
        let all: Vec<f64> = [self.voltage_a_v, self.voltage_b_v, self.voltage_c_v].into_iter().flatten().collect();
        let mean = |min: f64| {
            let v: Vec<f64> = all.iter().copied().filter(|v| *v > min).collect();
            (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
        };
        mean(SUPPLY_MIN_V).or_else(|| mean(50.0))
    }

    /// The phase channels that carry the car's charge, each as (current A, voltage V), when the connector is on a
    /// three-phase supply, told from what it says and not from what each channel's current sense reads: it is not a
    /// North American unit (those are single phase, 240 V split-phase, whatever the channels read: [`Market`]) and
    /// all three phase voltages are sent, each above [`SUPPLY_MIN_V`] and within [`SUPPLY_SPREAD`] of the highest.
    /// The channels with a current above [`PHASE_MIN_A`] are the phases in use (a car on two of the three, such as
    /// a VW e-Golf at 2 x 16 A, is two). Empty when the supply is not three phase.
    fn live_channels(&self, market: Market) -> Vec<(f64, f64)> {
        if market == Market::NorthAmerica {
            return Vec::new();
        }
        let (Some(a), Some(b), Some(c)) = (self.voltage_a_v, self.voltage_b_v, self.voltage_c_v) else {
            return Vec::new();
        };
        let volts = [a, b, c];
        let (lo, hi) = volts.iter().fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        if lo <= SUPPLY_MIN_V || hi - lo > hi * SUPPLY_SPREAD {
            return Vec::new();
        }
        self.phase_currents()
            .into_iter()
            .zip(volts)
            .filter_map(|(a, v)| a.filter(|a| *a > PHASE_MIN_A).map(|a| (a, v)))
            .collect()
    }

    /// Whether the connector is on a three-phase supply ([`Vitals::live_channels`]) and the car draws on all three
    /// phases (each phase current above [`PHASE_MIN_A`]).
    pub fn three_phase(&self, market: Market) -> bool {
        self.live_channels(market).len() == 3
    }

    /// The phases the car charges on: on a three-phase supply ([`Vitals::live_channels`]) the phases that carry
    /// current when there are two or three of them, else 1 while it draws current (more than [`PHASE_MIN_A`]) and 0
    /// while it does not; `None` when no current is sent. A North American connector (240 V split-phase) is always
    /// one phase.
    pub fn phases(&self, market: Market) -> Option<u8> {
        let live = self.live_channels(market).len();
        if live >= 2 {
            return u8::try_from(live).ok();
        }
        self.current().map(|a| u8::from(a > PHASE_MIN_A))
    }

    /// The power drawn now, kW. On a three-phase supply ([`Vitals::live_channels`]) with two or three phases in use,
    /// each one's current at its own voltage, added up. Otherwise the car's current (`vehicle_current_a`, else the
    /// largest phase current) at the grid voltage (else the mean of the plausible phase voltages): the channels of a
    /// single-phase connector are never added (a North American unit reads the same current on its two legs and a
    /// third channel that is not a phase, and their sum is not what the car draws).
    pub fn power_kw(&self, market: Market) -> Option<f64> {
        let live = self.live_channels(market);
        if live.len() >= 2 {
            return Some(live.iter().map(|(a, v)| a * v).sum::<f64>() / 1000.0);
        }
        let a = self.current()?;
        let v = self.voltage()?;
        Some(a * v / 1000.0)
    }
}

/// A phase voltage this low or lower is no supply phase (V): a split-phase unit's stray 120 V channel, or none.
pub const SUPPLY_MIN_V: f64 = 180.0;

/// The three phase voltages of a three-phase supply are within this share of the highest.
pub const SUPPLY_SPREAD: f64 = 0.15;

/// The first part of the part numbers (before the first dash) of the Wall Connectors sold in North America, which
/// are on a 240 V split-phase supply, so single phase: the Gen 3 Wall Connector's `1457768-xx-x` (an owner's
/// `1457768-02-H` reads `currentA_a` 22.3, `currentB_a` 26.2, `currentC_a` 26.1 and `voltageC_v` 120.5 while the car
/// draws 48.5 A on one phase). No other North American part number is documented in this repository.
pub const NORTH_AMERICAN_PARTS: &[&str] = &["1457768"];

/// What a connector's part number (`/api/1/version`) says about the supply it is sold for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Market {
    /// The part number is not known (not read yet): the supply is told from the voltages alone.
    #[default]
    Unknown,
    /// A North American part number ([`NORTH_AMERICAN_PARTS`]): single phase, always.
    NorthAmerica,
    /// Any other part number: single or three phase, told from the voltages.
    Other,
}

impl Market {
    /// The market of `part_number` (letters in any case; a blank one is not known).
    pub fn of_part(part_number: Option<&str>) -> Market {
        let Some(p) = part_number.map(str::trim).filter(|p| !p.is_empty()) else { return Market::Unknown };
        let first = p.split('-').next().unwrap_or(p).trim();
        if NORTH_AMERICAN_PARTS.iter().any(|n| first.eq_ignore_ascii_case(n)) {
            Market::NorthAmerica
        } else {
            Market::Other
        }
    }
}

/// `/api/1/lifetime`: the connector's totals since it was made.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Lifetime {
    pub contactor_cycles: Option<u64>,
    pub contactor_cycles_loaded: Option<u64>,
    pub alert_count: Option<u64>,
    pub thermal_foldbacks: Option<u64>,
    pub avg_startup_temp: Option<f64>,
    pub charge_starts: Option<u64>,
    pub energy_wh: Option<f64>,
    pub connector_cycles: Option<u64>,
    pub uptime_s: Option<u64>,
    pub charging_time_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub raw: Map<String, Value>,
}

impl Lifetime {
    pub fn parse(body: &[u8]) -> Result<Lifetime, ParseError> {
        let mut f = Fields::parse(body)?;
        Ok(Lifetime {
            contactor_cycles: f.u64(&["contactor_cycles"]),
            contactor_cycles_loaded: f.u64(&["contactor_cycles_loaded"]),
            alert_count: f.u64(&["alert_count", "alerts"]),
            thermal_foldbacks: f.u64(&["thermal_foldbacks", "thermal_foldback_count"]),
            avg_startup_temp: temps::real(f.f64(&["avg_startup_temp", "avg_startup_temp_c"])),
            charge_starts: f.u64(&["charge_starts"]),
            energy_wh: f.f64(&["energy_wh", "energy"]),
            connector_cycles: f.u64(&["connector_cycles"]),
            uptime_s: f.u64(&["uptime_s"]),
            charging_time_s: f.u64(&["charging_time_s", "charge_time_s"]),
            raw: f.rest(),
        })
    }
}

/// `/api/1/version`: what the connector is. The serial number is its identity: shown to admins only and never in a
/// plain export ([`crate::store::Connector::for_export`]).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Version {
    pub firmware_version: Option<String>,
    pub part_number: Option<String>,
    pub serial_number: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub raw: Map<String, Value>,
}

impl Version {
    pub fn parse(body: &[u8]) -> Result<Version, ParseError> {
        let mut f = Fields::parse(body)?;
        Ok(Version {
            firmware_version: f.string(&["firmware_version", "firmware", "fw_version"]),
            part_number: f.string(&["part_number", "part"]),
            serial_number: f.string(&["serial_number", "serial"]),
            raw: f.rest(),
        })
    }
}

/// `/api/1/wifi_status`: the connector's Wi-Fi.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Wifi {
    pub wifi_ssid: Option<String>,
    /// Signal strength, percent (0 to 100).
    pub wifi_signal_strength: Option<f64>,
    pub wifi_rssi: Option<f64>,
    pub wifi_snr: Option<f64>,
    pub wifi_connected: Option<bool>,
    pub internet: Option<bool>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub raw: Map<String, Value>,
}

impl Wifi {
    pub fn parse(body: &[u8]) -> Result<Wifi, ParseError> {
        let mut f = Fields::parse(body)?;
        Ok(Wifi {
            wifi_ssid: f.string(&["wifi_ssid", "ssid"]),
            wifi_signal_strength: f.f64(&["wifi_signal_strength", "signal_strength"]),
            wifi_rssi: f.f64(&["wifi_rssi", "rssi"]),
            wifi_snr: f.f64(&["wifi_snr", "snr"]),
            wifi_connected: f.bool(&["wifi_connected", "connected"]),
            internet: f.bool(&["internet"]),
            raw: f.rest(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_paths_are_four_gets_under_api_1() {
        for r in Read::ALL {
            assert!(r.path().starts_with("/api/1/"), "{r:?}");
        }
        assert_eq!(Read::WifiStatus.path(), "/api/1/wifi_status");
    }

    #[test]
    fn names_differ_by_firmware_and_both_are_read() {
        let a = Vitals::parse(br#"{"currentA_a": 31.9, "voltageA_v": 121.0, "contactor_closed": true}"#).unwrap();
        let b = Vitals::parse(br#"{"current_a_a": "31.9", "voltage_a_v": 121, "contactor_closed": 1}"#).unwrap();
        assert_eq!(a.current_a_a, Some(31.9));
        assert_eq!(b.current_a_a, Some(31.9));
        assert_eq!(a.contactor_closed, b.contactor_closed);
        assert_eq!(b.voltage_a_v, Some(121.0));
    }

    #[test]
    fn a_sensors_filler_is_no_temperature() {
        let v = Vitals::parse(br#"{"handle_temp_c": 255, "pcba_temp_c": "255.0", "mcu_temp_c": 27.7}"#).unwrap();
        assert_eq!((v.handle_temp_c, v.pcba_temp_c, v.mcu_temp_c), (None, None, Some(27.7)));
        assert!(v.raw.is_empty());
    }

    #[test]
    fn missing_fields_are_none_and_unknown_ones_kept() {
        let v = Vitals::parse(br#"{"evse_state": 1, "new_thing": {"x": 2}}"#).unwrap();
        assert_eq!(v.evse_state, Some(1));
        assert_eq!(v.grid_v, None);
        assert!(v.current_alerts.is_empty());
        assert_eq!(v.raw.get("new_thing"), Some(&serde_json::json!({"x": 2})));
        assert!(!v.in_session());
    }

    #[test]
    fn only_a_json_object_is_refused_otherwise() {
        assert_eq!(Vitals::parse(b"<html>").unwrap_err(), ParseError::NotJson);
        assert_eq!(Version::parse(b"[1,2]").unwrap_err(), ParseError::NotObject);
        assert_eq!(Wifi::parse(b"{}").unwrap(), Wifi::default());
    }

    /// A North American Gen 3 Wall Connector's real vitals while a car charged at 48 A on a single-phase 240 V
    /// supply (`tests/fixtures/README.md`).
    const NA_48A: &[u8] = include_bytes!("../tests/fixtures/gen3_north_america_48a_vitals.json");
    const NA_PART: &str = "1457768-02-H";

    fn eu_three_phase(amps: f64) -> Vitals {
        Vitals::parse(
            format!(
                r#"{{"contactor_closed": true, "vehicle_connected": true, "grid_v": 230.0, "vehicle_current_a": {amps},
                    "currentA_a": {amps}, "currentB_a": {amps}, "currentC_a": {amps}, "currentN_a": 0.5,
                    "voltageA_v": 229.0, "voltageB_v": 231.5, "voltageC_v": 230.4}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    fn eu_single_phase(amps: f64) -> Vitals {
        Vitals::parse(
            format!(
                r#"{{"contactor_closed": true, "vehicle_connected": true, "grid_v": 230.0, "vehicle_current_a": {amps},
                    "currentA_a": {amps}, "currentB_a": 0.0, "currentC_a": 0.0, "currentN_a": {amps},
                    "voltageA_v": 230.2, "voltageB_v": 229.5, "voltageC_v": 230.9}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn the_market_is_told_from_the_part_number() {
        for north_american in [NA_PART, "1457768-00-D", " 1457768 ", "1457768-xx-x"] {
            assert_eq!(Market::of_part(Some(north_american)), Market::NorthAmerica, "{north_american}");
        }
        for other in ["1529455-02-D", "TEST-PART-01", "14577680-02-H", "1-1457768"] {
            assert_eq!(Market::of_part(Some(other)), Market::Other, "{other}");
        }
        for unknown in [None, Some(""), Some("   ")] {
            assert_eq!(Market::of_part(unknown), Market::Unknown, "{unknown:?}");
        }
    }

    #[test]
    fn a_north_american_connector_is_one_phase_at_the_cars_current_and_the_grid_voltage() {
        // the owner's: three channels read 22.3, 26.2 and 26.1 A and a third voltage of 120.5 V, but the car draws 48.5 A
        let v = Vitals::parse(NA_48A).unwrap();
        let market = Market::of_part(Some(NA_PART));
        assert_eq!(market, Market::NorthAmerica);
        assert!(!v.three_phase(market));
        assert_eq!(v.phases(market), Some(1));
        assert_eq!(v.current(), Some(48.5));
        assert_eq!(v.voltage(), Some(238.7));
        let kw = v.power_kw(market).unwrap();
        assert!((kw - 48.5 * 238.7 / 1000.0).abs() < 1e-9, "{kw}");
        assert!((kw - 11.6).abs() < 0.05, "about what the car showed (12.0 kW), not the 15.0 kW of the channels' sum");
        // the voltages alone say the same where the part number is not known (or is another one)
        for market in [Market::Unknown, Market::Other] {
            assert_eq!(v.phases(market), Some(1), "{market:?}");
            assert_eq!(v.power_kw(market), Some(kw), "{market:?}");
        }
    }

    #[test]
    fn a_north_american_part_number_is_one_phase_whatever_the_channels_read() {
        // three channels all carrying current at 240 V each would be three phases anywhere else
        let v = eu_three_phase(16.0);
        assert_eq!(v.phases(Market::Other), Some(3));
        assert_eq!(v.phases(Market::NorthAmerica), Some(1));
        let kw = v.power_kw(Market::NorthAmerica).unwrap();
        assert!((kw - 16.0 * 230.0 / 1000.0).abs() < 1e-9, "{kw}");
    }

    #[test]
    fn a_three_phase_connector_adds_its_phases() {
        let v = eu_three_phase(16.0);
        let kw = (16.0 * 229.0 + 16.0 * 231.5 + 16.0 * 230.4) / 1000.0;
        for market in [Market::Other, Market::Unknown, Market::of_part(Some("1529455-02-D"))] {
            assert!(v.three_phase(market), "{market:?}");
            assert_eq!(v.phases(market), Some(3), "{market:?}");
            assert!((v.power_kw(market).unwrap() - kw).abs() < 1e-9, "{market:?}");
        }
        assert!((kw - 11.04).abs() < 0.05);
        // a phase each at a different current: each at its own voltage
        let uneven = Vitals::parse(
            br#"{"grid_v": 230.0, "vehicle_current_a": 16.0, "currentA_a": 16.0, "currentB_a": 15.0,
                 "currentC_a": 14.0, "voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 230.0}"#,
        )
        .unwrap();
        assert!((uneven.power_kw(Market::Other).unwrap() - 45.0 * 230.0 / 1000.0).abs() < 1e-9);
    }

    #[test]
    fn a_car_on_two_phases_of_a_three_phase_supply_reads_two_phases_and_adds_the_two() {
        // a guest's VW e-Golf or e-up at 2 x 16 A on a full three-phase supply: the third channel carries nothing
        let v = Vitals::parse(
            br#"{"contactor_closed": true, "vehicle_connected": true, "grid_v": 230.0, "vehicle_current_a": 16.0,
                 "currentA_a": 16.0, "currentB_a": 16.0, "currentC_a": 0.0, "currentN_a": 0.3,
                 "voltageA_v": 229.0, "voltageB_v": 231.5, "voltageC_v": 230.4}"#,
        )
        .unwrap();
        let kw = (16.0 * 229.0 + 16.0 * 231.5) / 1000.0;
        for market in [Market::Other, Market::Unknown, Market::of_part(Some("1529455-02-D"))] {
            assert!(!v.three_phase(market), "{market:?}: not all three carry current");
            assert_eq!(v.phases(market), Some(2), "{market:?}");
            let got = v.power_kw(market).unwrap();
            assert!((got - kw).abs() < 1e-9, "{market:?}: {got}");
        }
        assert!((kw - 7.4).abs() < 0.05, "about what the car draws, not the 3.68 kW of one phase");
        // a North American unit is one phase whatever its channels read
        assert_eq!(v.phases(Market::NorthAmerica), Some(1));
        assert!((v.power_kw(Market::NorthAmerica).unwrap() - 16.0 * 230.0 / 1000.0).abs() < 1e-9);
        // two channels with current but the third voltage not a supply phase: one phase, the car's power (the owner's
        // North American vitals read this way before the part number is read)
        let mut split = v.clone();
        split.voltage_c_v = Some(120.5);
        assert_eq!(split.phases(Market::Unknown), Some(1));
        assert!((split.power_kw(Market::Unknown).unwrap() - 16.0 * 230.0 / 1000.0).abs() < 1e-9);
    }

    #[test]
    fn a_single_phase_connector_that_is_not_north_american_counts_only_the_car() {
        // only phase A carries current (the others read their voltage, none of the current)
        let v = eu_single_phase(16.0);
        for market in [Market::Other, Market::Unknown] {
            assert!(!v.three_phase(market), "{market:?}");
            assert_eq!(v.phases(market), Some(1), "{market:?}");
            assert!((v.power_kw(market).unwrap() - 16.0 * 230.0 / 1000.0).abs() < 1e-9, "{market:?}");
        }
        // supplies that are not three phase: a voltage missing, one low, one apart by more than 15 %
        for (what, json) in [
            ("no voltage on C", r#"{"voltageA_v": 230.0, "voltageB_v": 230.0}"#),
            ("a low voltage", r#"{"voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 120.5}"#),
            ("a far voltage", r#"{"voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 190.0}"#),
            ("no voltages", r#"{}"#),
        ] {
            let mut v = eu_three_phase(16.0);
            let extra = Vitals::parse(json.as_bytes()).unwrap();
            (v.voltage_a_v, v.voltage_b_v, v.voltage_c_v) = (extra.voltage_a_v, extra.voltage_b_v, extra.voltage_c_v);
            assert_eq!(v.phases(Market::Other), Some(1), "{what}");
            let kw = v.power_kw(Market::Other).unwrap();
            assert!((kw - 16.0 * 230.0 / 1000.0).abs() < 1e-9, "{what}: {kw}");
        }
        // a car on one phase of a three-phase supply: the other channels read under 1 A
        let mut one = eu_three_phase(16.0);
        (one.current_b_a, one.current_c_a) = (Some(0.4), Some(0.0));
        assert_eq!(one.phases(Market::Other), Some(1), "a channel with no current is no phase");
        assert!((one.power_kw(Market::Other).unwrap() - 16.0 * 230.0 / 1000.0).abs() < 1e-9);
        // just under 15 % apart is still one supply
        let mut close = eu_three_phase(16.0);
        close.voltage_c_v = Some(200.0);
        assert_eq!(close.phases(Market::Other), Some(3));
    }

    #[test]
    fn without_a_current_there_are_no_phases_and_no_power() {
        let idle =
            Vitals::parse(br#"{"contactor_closed": false, "vehicle_connected": true, "grid_v": 240.1}"#).unwrap();
        assert_eq!((idle.phases(Market::Other), idle.power_kw(Market::Other)), (None, None));
        // the car is plugged in and draws nothing
        let still = Vitals::parse(br#"{"vehicle_current_a": 0.0, "grid_v": 240.1, "currentA_a": 0.0}"#).unwrap();
        assert_eq!(still.phases(Market::NorthAmerica), Some(0));
        assert_eq!(still.power_kw(Market::NorthAmerica), Some(0.0));
        // no vehicle current: the largest phase current at the grid's voltage, and the mean of the phase voltages above
        // 180 V where there is no grid voltage (a 120 V channel is no part of the supply)
        let bare = Vitals::parse(
            br#"{"currentA_a": 30.0, "currentB_a": 31.0, "voltageA_v": 244.0, "voltageB_v": 245.0, "voltageC_v": 120.5}"#,
        )
        .unwrap();
        assert_eq!(bare.current(), Some(31.0));
        assert_eq!(bare.voltage(), Some(244.5));
        assert!((bare.power_kw(Market::NorthAmerica).unwrap() - 31.0 * 244.5 / 1000.0).abs() < 1e-9);
    }

    #[test]
    fn alerts_as_words_or_numbers() {
        let v = Vitals::parse(br#"{"current_alerts": ["thermal", 7, null]}"#).unwrap();
        assert_eq!(v.current_alerts, vec!["thermal".to_string(), "7".to_string()]);
    }
}
