//! Charging sessions, as the Wall Connector sees them, built from its vitals one reading at a time.
//!
//! A session starts at the first reading with the contactor closed or a vehicle connected, and ends at the first
//! reading with neither (its end is that reading's time). A reading that fails changes nothing: a session open across
//! a gap stays open until a good reading says it ended.
//!
//! Each session keeps: its start and end, the energy from the wall (the connector's own `session_energy_wh`, the
//! largest seen; else the power summed over the readings, said by `energy_source`), the peak and average current
//! and the average voltage while the contactor was closed, the most phases that carried current, the highest
//! handle and PCBA temperatures, and a curve of at most [`MAX_POINTS`] points.

use crate::api::Vitals;
use serde::{Deserialize, Serialize};

/// Points kept per session at most (thinned evenly once there are more).
pub const MAX_POINTS: usize = 400;

/// A gap between two readings longer than this is not summed into the energy (ms).
const MAX_STEP_MS: u64 = 5 * 60_000;

/// Where a session's energy comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnergySource {
    /// The connector's own `session_energy_wh`.
    #[default]
    Connector,
    /// Worked out here: the power of each reading over the time to the next.
    Summed,
}

/// One point of a session's curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Point {
    pub t_ms: u64,
    pub current_a: Option<f64>,
    pub voltage_v: Option<f64>,
    pub power_kw: Option<f64>,
    pub energy_wh: Option<f64>,
    pub handle_temp_c: Option<f64>,
}

/// A session of one connector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Session {
    /// Its start time, ms (unique per connector).
    pub id: u64,
    pub connector: String,
    pub start_ms: u64,
    /// `None` while it goes on.
    pub end_ms: Option<u64>,
    /// The latest reading in it.
    pub last_ms: u64,
    pub energy_wh: Option<f64>,
    #[serde(default)]
    pub energy_source: EnergySource,
    pub current_peak_a: Option<f64>,
    pub current_avg_a: Option<f64>,
    pub voltage_avg_v: Option<f64>,
    pub phases: Option<u8>,
    pub handle_temp_max_c: Option<f64>,
    pub pcba_temp_max_c: Option<f64>,
    /// Whether the contactor closed at all (a car plugged in and never charged leaves it false).
    #[serde(default)]
    pub charged: bool,
    /// The highest power drawn, kW.
    #[serde(default)]
    pub power_peak_kw: Option<f64>,
    /// The car an admin said it charged (`assigned`); otherwise the car is worked out from the cars' charges when
    /// it is read, and this stays `None`.
    #[serde(default)]
    pub car: Option<model::CarId>,
    #[serde(default)]
    pub assigned: bool,
    #[serde(default)]
    pub points: Vec<Point>,
    // sums for the averages (kept so an open session reloaded after a restart goes on with them)
    #[serde(default)]
    sum: Sums,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
struct Sums {
    current: f64,
    current_n: u64,
    voltage: f64,
    voltage_n: u64,
    summed_wh: f64,
    last_power_kw: Option<f64>,
}

impl Session {
    /// A new session at `t_ms`.
    pub fn start(connector: &str, t_ms: u64) -> Session {
        Session { id: t_ms, connector: connector.to_string(), start_ms: t_ms, last_ms: t_ms, ..Session::default() }
    }

    pub fn is_open(&self) -> bool {
        self.end_ms.is_none()
    }

    /// The energy in kWh.
    pub fn energy_kwh(&self) -> Option<f64> {
        self.energy_wh.map(|wh| wh / 1000.0)
    }

    /// How long it overlaps `from..to` (ms); an open session counts up to its latest reading.
    pub fn overlap_ms(&self, from: u64, to: u64) -> u64 {
        let end = self.end_ms.unwrap_or(self.last_ms);
        end.min(to).saturating_sub(self.start_ms.max(from))
    }

    /// One reading in the session.
    pub fn add(&mut self, t_ms: u64, v: &Vitals) {
        // the energy summed from the power of the reading before, over the time since it
        let step = t_ms.saturating_sub(self.last_ms);
        if let Some(p) = self.sum.last_power_kw
            && step > 0
            && step <= MAX_STEP_MS
        {
            self.sum.summed_wh += p * 1000.0 * step as f64 / 3_600_000.0;
        }
        self.last_ms = self.last_ms.max(t_ms);
        let closed = v.contactor_closed == Some(true);
        let current = v.current();
        let voltage = v.voltage();
        let power = if closed { v.power_kw() } else { Some(0.0) };
        self.sum.last_power_kw = power;
        if closed {
            self.charged = true;
            if let Some(a) = current {
                self.current_peak_a = Some(self.current_peak_a.map_or(a, |p| p.max(a)));
                self.sum.current += a;
                self.sum.current_n += 1;
                self.current_avg_a = Some(self.sum.current / self.sum.current_n as f64);
            }
            if let Some(volts) = voltage {
                self.sum.voltage += volts;
                self.sum.voltage_n += 1;
                self.voltage_avg_v = Some(self.sum.voltage / self.sum.voltage_n as f64);
            }
            if let Some(p) = power {
                self.power_peak_kw = Some(self.power_peak_kw.map_or(p, |x| x.max(p)));
            }
            if let Some(n) = v.phases().filter(|n| *n > 0) {
                self.phases = Some(self.phases.map_or(n, |p| p.max(n)));
            }
        }
        let max = |old: Option<f64>, new: Option<f64>| match (old, new) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.handle_temp_max_c = max(self.handle_temp_max_c, v.handle_temp_c);
        self.pcba_temp_max_c = max(self.pcba_temp_max_c, v.pcba_temp_c);
        match v.session_energy_wh.filter(|wh| *wh >= 0.0) {
            Some(wh) => {
                self.energy_wh = Some(
                    self.energy_wh.filter(|_| self.energy_source == EnergySource::Connector).map_or(wh, |e| e.max(wh)),
                );
                self.energy_source = EnergySource::Connector;
            }
            None if (self.energy_source == EnergySource::Summed || self.energy_wh.is_none())
                && (self.sum.summed_wh > 0.0 || closed) =>
            {
                self.energy_wh = Some(self.sum.summed_wh);
                self.energy_source = EnergySource::Summed;
            }
            None => {}
        }
        self.points.push(Point {
            t_ms,
            current_a: if closed { current } else { Some(0.0) },
            voltage_v: voltage,
            power_kw: power,
            energy_wh: self.energy_wh,
            handle_temp_c: v.handle_temp_c,
        });
        if self.points.len() > MAX_POINTS {
            // every other point dropped, the first and the newest kept
            let last = self.points.pop();
            let mut i = 0;
            self.points.retain(|_| {
                i += 1;
                i % 2 == 1
            });
            self.points.extend(last);
        }
    }

    /// Ends it at `t_ms`.
    pub fn end(&mut self, t_ms: u64) {
        self.last_ms = self.last_ms.max(t_ms);
        self.end_ms = Some(t_ms.max(self.start_ms));
    }

    /// The session without its curve (for lists).
    pub fn summary(&self) -> Session {
        Session { points: Vec::new(), ..self.clone() }
    }
}

/// What a reading did to the sessions.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Nothing started or ended.
    Same,
    Started,
    /// This session ended (closed, with its end time).
    Ended(Box<Session>),
}

/// The open session of one connector, if any, fed reading by reading.
#[derive(Debug, Clone, Default)]
pub struct Builder {
    connector: String,
    open: Option<Session>,
}

impl Builder {
    pub fn new(connector: &str, open: Option<Session>) -> Builder {
        Builder { connector: connector.to_string(), open: open.filter(Session::is_open) }
    }

    pub fn open(&self) -> Option<&Session> {
        self.open.as_ref()
    }

    /// A good reading at `t_ms`.
    pub fn feed(&mut self, t_ms: u64, v: &Vitals) -> Step {
        match (&mut self.open, v.in_session()) {
            (Some(s), true) => {
                s.add(t_ms, v);
                Step::Same
            }
            (Some(_), false) => {
                let mut s = self.open.take().unwrap_or_default();
                s.end(t_ms);
                Step::Ended(Box::new(s))
            }
            (None, true) => {
                let mut s = Session::start(&self.connector, t_ms);
                s.add(t_ms, v);
                self.open = Some(s);
                Step::Started
            }
            (None, false) => Step::Same,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(json: &str) -> Vitals {
        Vitals::parse(json.as_bytes()).unwrap()
    }

    fn charging(a: f64, wh: Option<f64>) -> Vitals {
        let mut x = v(r#"{"contactor_closed": true, "vehicle_connected": true, "grid_v": 240.0,
                         "currentA_a": 0, "currentB_a": 0, "currentC_a": 0, "handle_temp_c": 30.0, "pcba_temp_c": 40.0}"#);
        x.vehicle_current_a = Some(a);
        x.current_a_a = Some(a);
        x.current_b_a = Some(a);
        x.session_energy_wh = wh;
        x
    }

    #[test]
    fn a_session_from_plug_in_to_unplug() {
        let mut b = Builder::new("wc1", None);
        let idle = v(r#"{"contactor_closed": false, "vehicle_connected": false}"#);
        let plugged = v(r#"{"contactor_closed": false, "vehicle_connected": true, "grid_v": 241.0}"#);
        assert_eq!(b.feed(0, &idle), Step::Same);
        assert_eq!(b.feed(5_000, &plugged), Step::Started);
        assert_eq!(b.feed(10_000, &charging(32.0, Some(100.0))), Step::Same);
        assert_eq!(b.feed(15_000, &charging(40.0, Some(250.0))), Step::Same);
        assert_eq!(b.feed(20_000, &plugged), Step::Same);
        let Step::Ended(s) = b.feed(25_000, &idle) else { panic!("not ended") };
        assert_eq!((s.start_ms, s.end_ms), (5_000, Some(25_000)));
        assert_eq!(s.energy_wh, Some(250.0));
        assert_eq!(s.energy_source, EnergySource::Connector);
        assert_eq!(s.current_peak_a, Some(40.0));
        assert_eq!(s.current_avg_a, Some(36.0));
        assert_eq!(s.voltage_avg_v, Some(240.0));
        assert_eq!(s.phases, Some(2));
        assert_eq!(s.handle_temp_max_c, Some(30.0));
        assert!(s.charged);
        assert!(b.open().is_none());
    }

    #[test]
    fn without_the_connectors_energy_it_is_summed() {
        let mut b = Builder::new("wc1", None);
        b.feed(0, &charging(40.0, None));
        b.feed(3_600_000 / 2, &charging(40.0, None));
        // the first half hour at 9.6 kW, then a reading at 2 min more
        b.feed(3_600_000 / 2 + 120_000, &charging(40.0, None));
        let s = b.open().unwrap();
        assert_eq!(s.energy_source, EnergySource::Summed);
        // the gap of 30 min is over MAX_STEP_MS and not summed; the 2 min are
        let wh = s.energy_wh.unwrap();
        assert!((wh - 9600.0 * 2.0 / 60.0).abs() < 1e-6, "{wh}");
    }

    #[test]
    fn a_long_session_keeps_at_most_max_points() {
        let mut b = Builder::new("wc1", None);
        for i in 0..2000u64 {
            b.feed(i * 5000, &charging(16.0, Some(i as f64)));
        }
        let s = b.open().unwrap();
        assert!(s.points.len() <= MAX_POINTS);
        assert_eq!(s.points.first().map(|p| p.t_ms), Some(0));
        assert_eq!(s.points.last().map(|p| p.t_ms), Some(1999 * 5000));
    }

    #[test]
    fn overlap_with_a_window() {
        let mut s = Session::start("wc1", 1000);
        s.end(5000);
        assert_eq!(s.overlap_ms(0, 2000), 1000);
        assert_eq!(s.overlap_ms(6000, 9000), 0);
        assert_eq!(s.overlap_ms(2000, 3000), 1000);
    }
}
