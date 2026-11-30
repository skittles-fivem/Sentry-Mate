//! The four reads of the Wall Connector's local API, and their answers parsed tolerantly.
//!
//! [`Read`] is the whole list of what this crate can ask: four `GET`s under `/api/1/`. There is no way to build any
//! other request (no `POST`, nothing that changes the connector).
//!
//! Field names differ a little between firmware versions (`currentA_a` or `current_a_a`, `grid_hz` or
//! `grid_freq_hz`, a flag as `true` or `1`, a number as `"231.5"`): every field is looked up by its name with case
//! and underscores left out, through a short list of known other names. A field that is missing is `None`, never an
//! error; a field this crate does not know is kept, as sent, in `raw`. Only an answer that is not a JSON object is
//! refused ([`ParseError`]).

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
            pcba_temp_c: f.f64(&["pcba_temp_c", "pcb_temp_c"]),
            handle_temp_c: f.f64(&["handle_temp_c"]),
            mcu_temp_c: f.f64(&["mcu_temp_c"]),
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

    /// The grid voltage: `grid_v`, else the mean of the phase voltages that are known (above 50 V).
    pub fn voltage(&self) -> Option<f64> {
        if let Some(v) = self.grid_v.filter(|v| *v > 0.0) {
            return Some(v);
        }
        let v: Vec<f64> = [self.voltage_a_v, self.voltage_b_v, self.voltage_c_v]
            .into_iter()
            .flatten()
            .filter(|v| *v > 50.0)
            .collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    }

    /// The phases carrying current now (more than [`PHASE_MIN_A`]); `None` when no phase current is sent.
    pub fn phases(&self) -> Option<u8> {
        let known: Vec<f64> = self.phase_currents().into_iter().flatten().collect();
        (!known.is_empty()).then(|| known.iter().filter(|a| **a > PHASE_MIN_A).count() as u8)
    }

    /// The power drawn now, kW: each phase's current at its voltage where both are sent, else the current at the
    /// grid voltage. Split-phase (North America: the same current on A and B at 240 V between them) counts once.
    pub fn power_kw(&self) -> Option<f64> {
        let pairs: Vec<(f64, f64)> = [
            (self.current_a_a, self.voltage_a_v),
            (self.current_b_a, self.voltage_b_v),
            (self.current_c_a, self.voltage_c_v),
        ]
        .into_iter()
        .filter_map(|(a, v)| Some((a?, v?)))
        .filter(|(a, v)| *a > PHASE_MIN_A && *v > 50.0)
        .collect();
        let grid = self.grid_v.filter(|v| *v > 0.0);
        // three phases each against neutral (about 230 V each, the grid near the same): their sum
        if pairs.len() == 3 {
            return Some(pairs.iter().map(|(a, v)| a * v).sum::<f64>() / 1000.0);
        }
        let a = self.current()?;
        let v = grid.or_else(|| self.voltage())?;
        Some(a * v / 1000.0)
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
            avg_startup_temp: f.f64(&["avg_startup_temp", "avg_startup_temp_c"]),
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

    #[test]
    fn split_phase_power_counts_once_three_phase_sums() {
        let na = Vitals::parse(
            br#"{"grid_v": 240.0, "vehicle_current_a": 40.0, "currentA_a": 40.0, "currentB_a": 40.0,
                 "currentC_a": 0.0, "voltageA_v": 120.0, "voltageB_v": 120.0, "voltageC_v": 0.0}"#,
        )
        .unwrap();
        assert!((na.power_kw().unwrap() - 9.6).abs() < 1e-9);
        assert_eq!(na.phases(), Some(2));
        let eu = Vitals::parse(
            br#"{"grid_v": 230.0, "vehicle_current_a": 16.0, "currentA_a": 16.0, "currentB_a": 16.0,
                 "currentC_a": 16.0, "voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 230.0}"#,
        )
        .unwrap();
        assert!((eu.power_kw().unwrap() - 11.04).abs() < 1e-9);
        assert_eq!(eu.phases(), Some(3));
    }

    #[test]
    fn alerts_as_words_or_numbers() {
        let v = Vitals::parse(br#"{"current_alerts": ["thermal", 7, null]}"#).unwrap();
        assert_eq!(v.current_alerts, vec!["thermal".to_string(), "7".to_string()]);
    }
}
