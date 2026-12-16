//! Charging sessions, as the Wall Connector sees them, built from its vitals one reading at a time.
//!
//! A session starts at the first reading with the contactor closed or a vehicle connected, and ends at the first
//! reading with neither (its end is that reading's time). A reading that fails changes nothing: a session open across
//! a gap stays open until a good reading says it ended.
//!
//! A session open across a gap (no good reading for longer than [`GAP_MS`]: a server restart, the connector away, a
//! pause) is checked before it goes on: when the connector's `session_s` says its session began in the gap (after
//! this one's last reading), or its `uptime_s` went down, it is another plug-in, so the old one ends at its last
//! reading and a new one starts. A session that ended in a gap ends at its last reading, not at the reading after.
//!
//! Each session keeps: its start and end, the energy from the wall (the connector's own `session_energy_wh`, with
//! the counter's resets inside a session added up: a charger reboot or a power blip starts it at 0 again; else the
//! power summed over the readings, said by `energy_source`), the peak and average current
//! and the average voltage while the contactor was closed, the most phases that carried current, the highest
//! handle and PCBA temperatures, and a curve of at most [`MAX_POINTS`] points.

use crate::api::{Market, PHASE_MIN_A, Vitals};
use crate::temps;
use serde::{Deserialize, Serialize};

/// Points kept per session at most (thinned evenly once there are more).
pub const MAX_POINTS: usize = 400;

/// A saved power above the current at the voltage by more than this factor is not that session's ([`Session::for_market`]).
pub const POWER_SLACK: f64 = 1.05;

/// A gap between two readings longer than this is not summed into the energy (ms).
const MAX_STEP_MS: u64 = 5 * 60_000;

/// No good reading for longer than this (a few readings missed), and an open session is checked before it goes on.
pub const GAP_MS: u64 = 3 * 60_000;

/// A `session_s` on a session's first reading up to this much longer than the time since it began is the same
/// plug-in (the first reading comes up to a slow poll after the plug-in), s.
const FIRST_SLACK_S: u64 = 90;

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

/// What an admin said a session charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// That car.
    Car(model::CarId),
    /// None of the cars here: a guest's (no car is looked for again).
    NoneOfOurs,
    /// Nothing: the car is worked out.
    NotSaid,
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
    /// The car an admin said it charged (`assigned`), or the car it was found to charge, kept once it ended
    /// (`assigned` false); `None`: worked out from the cars' charges (and their live values) when it is read.
    #[serde(default)]
    pub car: Option<model::CarId>,
    #[serde(default)]
    pub assigned: bool,
    /// The car found for the session while it goes on (never an admin's word, never the car kept once it ended):
    /// written by the server's upkeep ([`crate::Store::note_auto`]) so that a restart does not lose it, and used as
    /// the car again only when the cars' charges and live values tell none (better evidence changes it).
    #[serde(default)]
    pub auto_car: Option<model::CarId>,
    /// Whether `auto_car` was found with a charge of that car's own, not from the cars' live values alone (another car's
    /// Now may have been late then): only a car found with a charge settles a tie between cars whose charges are alike.
    /// Written with `auto_car`, and false without it.
    #[serde(default)]
    pub auto_charged: bool,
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
    /// The connector's energy counted before its counter last went back to 0 in this session, Wh.
    #[serde(default)]
    base_wh: f64,
    /// The counter's latest value.
    #[serde(default)]
    last_raw_wh: Option<f64>,
    /// A counter left from the session before (its first reading's, ignored): what it is counted from.
    #[serde(default)]
    carry_wh: Option<f64>,
    /// The connector's latest `uptime_s`.
    #[serde(default)]
    last_uptime_s: Option<u64>,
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

    /// One reading in the session, the supply told from the voltages alone ([`Market::Unknown`]).
    pub fn add(&mut self, t_ms: u64, v: &Vitals) {
        self.add_in(t_ms, v, Market::Unknown);
    }

    /// One reading in the session, from a connector of `market` (its part number: a North American one is single
    /// phase, whatever its channels read).
    pub fn add_in(&mut self, t_ms: u64, v: &Vitals, market: Market) {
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
        let power = if closed { v.power_kw(market) } else { Some(0.0) };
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
            if let Some(n) = v.phases(market).filter(|n| *n > 0) {
                self.phases = Some(self.phases.map_or(n, |p| p.max(n)));
            }
        }
        let handle = temps::real(v.handle_temp_c);
        let max = |old: Option<f64>, new: Option<f64>| match (old, new) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.handle_temp_max_c = max(self.handle_temp_max_c, handle);
        self.pcba_temp_max_c = max(self.pcba_temp_max_c, temps::real(v.pcba_temp_c));
        let rebooted = matches!((self.sum.last_uptime_s, v.uptime_s), (Some(a), Some(b)) if b < a);
        if v.uptime_s.is_some() {
            self.sum.last_uptime_s = v.uptime_s;
        }
        match v.session_energy_wh.filter(|wh| *wh >= 0.0) {
            Some(raw) => {
                match self.sum.last_raw_wh {
                    None if self.energy_wh.is_none() => {
                        // the first count: one left from the session before is not this one's
                        let since_s = t_ms.saturating_sub(self.start_ms) / 1000;
                        let carried = v.session_s.is_none_or(|s| s > since_s + FIRST_SLACK_S);
                        if raw > 0.0 && carried {
                            self.sum.carry_wh = Some(raw);
                        }
                    }
                    // the counter went back to 0 (a reboot, a power blip): what it had counted stays counted
                    // (a count left from the session before was never this one's)
                    Some(last) if (raw < last || rebooted) && self.sum.carry_wh.take().is_none() => {
                        self.sum.base_wh += last;
                    }
                    _ => {}
                }
                self.sum.last_raw_wh = Some(raw);
                let counted = (raw - self.sum.carry_wh.unwrap_or(0.0)).max(0.0);
                let wh = self.sum.base_wh + counted;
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
            handle_temp_c: handle,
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

    /// Takes out the temperatures that are no reading ([`temps::real`]) and that a version before kept (a filler of
    /// 255 °C as the hottest of a session): off the curve, and a highest handle temperature that is one comes from the
    /// curve's own points where they have any, else it is not known. The curve has no PCBA temperature, so a highest
    /// one that is no reading is not known. Whether anything changed.
    pub fn mend_temps(&mut self) -> bool {
        let bad = |c: Option<f64>| c.is_some() && temps::real(c).is_none();
        let mut changed = false;
        for p in self.points.iter_mut().filter(|p| bad(p.handle_temp_c)) {
            p.handle_temp_c = None;
            changed = true;
        }
        if bad(self.handle_temp_max_c) {
            self.handle_temp_max_c = self.points.iter().filter_map(|p| p.handle_temp_c).reduce(f64::max);
            changed = true;
        }
        if bad(self.pcba_temp_max_c) {
            self.pcba_temp_max_c = None;
            changed = true;
        }
        changed
    }

    /// Ends it at `t_ms`.
    pub fn end(&mut self, t_ms: u64) {
        self.last_ms = self.last_ms.max(t_ms);
        self.end_ms = Some(t_ms.max(self.start_ms));
    }

    /// Whether a reading at `t_ms` after a gap is another plug-in than this session (see the module's notes).
    fn broken_by(&self, t_ms: u64, v: &Vitals) -> bool {
        let gap = t_ms.saturating_sub(self.last_ms);
        if gap <= GAP_MS {
            return false;
        }
        // the connector's session began in the gap (after this one's last reading, give or take a slow poll)
        let shorter = v.session_s.is_some_and(|s| s.saturating_mul(1000).saturating_add(60_000) < gap);
        let rebooted = matches!((self.sum.last_uptime_s, v.uptime_s), (Some(a), Some(b)) if b < a);
        shorter || rebooted
    }

    /// The session as it is read for a connector of `market`. What was stored is not changed; only what is read is
    /// put right, and only for a North American connector ([`Market::NorthAmerica`]), whose sessions were saved
    /// by a version that took its three current channels for three phases and added them up (a 48 A charge read
    /// as 3 phases and 15 kW, where the car drew 11.6 kW on one):
    /// - `phases` is 1 at most;
    /// - the highest power (and each curve point's) is the current at the voltage when the saved one is more than
    ///   [`POWER_SLACK`] above it (a saved power that agrees is kept as it is);
    /// - the energy is kept as it is when it is the connector's own count ([`EnergySource::Connector`]). A summed
    ///   one ([`EnergySource::Summed`]: the connector sent no count) was added up from the power that was saved, so it
    ///   is put right with it: each step of the curve (the energy added from one point to the next) is scaled by the
    ///   same factor as the power the step was summed from (the corrected over the saved), and `energy_wh` follows
    ///   the curve's last point. A session with no curve (an old one) has `energy_wh` scaled by the factor of its
    ///   highest power, which is an estimate. An open session's totals can be ahead of its saved curve (the poller saves
    ///   it every few minutes): what was added past the curve's last point is kept as it is (times that point's factor),
    ///   not scaled again by the ratio of the curve before it.
    ///
    /// Reading it again changes nothing more (a corrected power agrees with its current).
    pub fn for_market(mut self, market: Market) -> Session {
        if market != Market::NorthAmerica {
            return self;
        }
        self.phases = self.phases.map(|p| p.min(1));
        let put_right = |saved: Option<f64>, amps: Option<f64>, volts: Option<f64>| match (saved, amps, volts) {
            (Some(p), Some(a), Some(v)) if a > PHASE_MIN_A && p > a * v / 1000.0 * POWER_SLACK => Some(a * v / 1000.0),
            (saved, _, _) => saved,
        };
        // how much of the saved power is left once it is put right
        let factor = |saved: Option<f64>, right: Option<f64>| match (saved, right) {
            (Some(s), Some(r)) if s > 0.0 && r < s => r / s,
            _ => 1.0,
        };
        let peak = put_right(self.power_peak_kw, self.current_peak_a, self.voltage_avg_v);
        let peak_factor = factor(self.power_peak_kw, peak);
        self.power_peak_kw = peak;
        let summed = self.energy_source == EnergySource::Summed;
        // (the energy at the point before and the factor of its power: what it added up to the next point)
        let mut before: Option<(f64, f64)> = None;
        let mut summed_wh = 0.0;
        // the saved and the corrected energy at the last point with one, and the factor of its power
        let mut last: Option<(f64, f64, f64)> = None;
        for p in &mut self.points {
            let right = put_right(p.power_kw, p.current_a, p.voltage_v);
            let f = factor(p.power_kw, right);
            p.power_kw = right;
            if summed && let Some(wh) = p.energy_wh {
                summed_wh = match before {
                    Some((was, f_was)) => summed_wh + (wh - was).max(0.0) * f_was,
                    None => wh * f,
                };
                before = Some((wh, f));
                last = Some((wh, summed_wh, f));
                p.energy_wh = Some(summed_wh);
            }
        }
        if summed {
            self.energy_wh = match (self.energy_wh, last) {
                // the totals are ahead of the curve (the poller saves an open session every few minutes, its totals
                // are newer): what was added past the curve's last point is kept, not scaled by the ratio of the
                // curve before it. The poller sums it at the power it reads now, so only the step from the last
                // point's own power (the first one) can carry that point's factor.
                (Some(wh), Some((was, now, f_last))) if wh > was => Some(now + (wh - was) * f_last),
                (Some(wh), Some((was, now, _))) if was > 0.0 => Some(if wh == was { now } else { wh * now / was }),
                (Some(wh), None) => Some(wh * peak_factor),
                (wh, _) => wh,
            };
        }
        self
    }

    /// [`Session::summary`] of the session as [`Session::for_market`] reads it (its curve is needed to put a summed
    /// energy right, so it is read with the curve and the curve is left out after).
    pub fn summary_for_market(&self, market: Market) -> Session {
        if market == Market::NorthAmerica { self.clone().for_market(market).summary() } else { self.summary() }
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
    /// This session ended in a gap (at its last reading) and another began with this reading.
    Replaced(Box<Session>),
}

/// The open session of one connector, if any, fed reading by reading.
#[derive(Debug, Clone, Default)]
pub struct Builder {
    connector: String,
    open: Option<Session>,
    /// What the connector's part number says about its supply, as last read.
    market: Market,
}

impl Builder {
    /// The builder of `connector`, going on with `open` (its open session, reloaded after a restart). The car an
    /// admin said and the car found are left out of the builder's copy: the poller writes only what it reads, so it
    /// never puts back an old word over a later one (the store keeps them, [`crate::Store::put_session`]).
    pub fn new(connector: &str, open: Option<Session>) -> Builder {
        let open = open.filter(Session::is_open).map(|mut s| {
            s.car = None;
            s.assigned = false;
            s.auto_car = None;
            s.auto_charged = false;
            s
        });
        Builder { connector: connector.to_string(), open, market: Market::Unknown }
    }

    /// The supply the connector is sold for (its part number, read once the connector has said it): the readings
    /// after it are counted with it.
    pub fn set_market(&mut self, market: Market) {
        self.market = market;
    }

    pub fn open(&self) -> Option<&Session> {
        self.open.as_ref()
    }

    /// Ends the open session at its last reading (a pause: what comes after is not known to be the same plug-in).
    pub fn close(&mut self) -> Option<Session> {
        let mut s = self.open.take()?;
        let last = s.last_ms;
        s.end(last);
        Some(s)
    }

    /// A good reading at `t_ms`.
    pub fn feed(&mut self, t_ms: u64, v: &Vitals) -> Step {
        match (&mut self.open, v.in_session()) {
            (Some(s), true) if s.broken_by(t_ms, v) => {
                let mut old = self.open.take().unwrap_or_default();
                let last = old.last_ms;
                old.end(last);
                // the new one began when the connector says (in the gap, after the old one's last reading)
                let began = v.session_s.map_or(t_ms, |x| t_ms.saturating_sub(x.saturating_mul(1000)));
                let mut s = Session::start(&self.connector, began.clamp(last + 1, t_ms));
                s.add_in(t_ms, v, self.market);
                self.open = Some(s);
                Step::Replaced(Box::new(old))
            }
            (Some(s), true) => {
                s.add_in(t_ms, v, self.market);
                Step::Same
            }
            (Some(_), false) => {
                let mut s = self.open.take().unwrap_or_default();
                // ended in a gap: at its last reading, not at this one
                let at = if t_ms.saturating_sub(s.last_ms) > GAP_MS { s.last_ms } else { t_ms };
                s.end(at);
                Step::Ended(Box::new(s))
            }
            (None, true) => {
                let mut s = Session::start(&self.connector, t_ms);
                s.add_in(t_ms, v, self.market);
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
        x.session_s = Some(0);
        x
    }

    fn counting(wh: f64, session_s: Option<u64>, uptime_s: u64) -> Vitals {
        let mut x = charging(32.0, Some(wh));
        x.session_s = session_s;
        x.uptime_s = Some(uptime_s);
        x
    }

    #[test]
    fn the_counter_going_back_to_0_inside_a_session_keeps_what_it_counted() {
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(0.0, Some(0), 1000));
        b.feed(5_000, &counting(1000.0, Some(5), 1005));
        b.feed(10_000, &counting(2000.0, Some(10), 1010));
        // a power blip: the counter starts again
        b.feed(15_000, &counting(100.0, Some(2), 1015));
        b.feed(20_000, &counting(600.0, Some(7), 1020));
        assert_eq!(b.open().unwrap().energy_wh, Some(2600.0));
        // a reboot (uptime down) with the counter at a higher value than before it
        b.feed(25_000, &counting(700.0, Some(12), 3));
        assert_eq!(b.open().unwrap().energy_wh, Some(3300.0));
    }

    #[test]
    fn a_count_left_from_the_session_before_is_not_this_ones() {
        // the first reading says 5 kWh with a session of an hour: the session before's
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(5000.0, Some(3600), 1000));
        assert_eq!(b.open().unwrap().energy_wh, Some(0.0));
        // the connector starts this one's count again
        b.feed(5_000, &counting(0.0, Some(0), 1005));
        b.feed(10_000, &counting(300.0, Some(5), 1010));
        assert_eq!(b.open().unwrap().energy_wh, Some(300.0));
        // without session_s it is not known to be this one's either
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(800.0, None, 1000));
        b.feed(5_000, &counting(900.0, None, 1005));
        assert_eq!(b.open().unwrap().energy_wh, Some(100.0));
        // a count that fits the time since plug-in is kept
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(400.0, Some(60), 1000));
        assert_eq!(b.open().unwrap().energy_wh, Some(400.0));
    }

    #[test]
    fn a_gap_with_a_shorter_connector_session_is_another_plug_in() {
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(0.0, Some(0), 1000));
        b.feed(10_000, &counting(2000.0, Some(10), 1010));
        // nine hours later the connector's session is ten minutes old: car A left, car B came
        let t = 9 * 3_600_000;
        let Step::Replaced(old) = b.feed(t, &counting(500.0, Some(600), 1010 + t / 1000)) else {
            panic!("not replaced")
        };
        assert_eq!((old.start_ms, old.end_ms, old.energy_wh), (0, Some(10_000), Some(2000.0)));
        let new = b.open().unwrap();
        assert_eq!(new.start_ms, t - 600_000, "when the connector says it began");
        assert_eq!(new.energy_wh, Some(500.0), "ten minutes in, so the count is this one's");
        // a reboot over a gap is another plug-in as well
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(0.0, Some(0), 1000));
        assert!(matches!(b.feed(GAP_MS + 1, &counting(0.0, None, 5)), Step::Replaced(_)));
        // the same plug-in over a gap goes on
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(0.0, Some(0), 1000));
        assert_eq!(b.feed(GAP_MS + 5_000, &counting(100.0, Some(185), 1185)), Step::Same);
    }

    #[test]
    fn a_session_ended_in_a_gap_ends_at_its_last_reading() {
        let mut b = Builder::new("wc1", None);
        let idle = v(r#"{"contactor_closed": false, "vehicle_connected": false}"#);
        b.feed(0, &counting(0.0, Some(0), 1000));
        b.feed(10_000, &counting(100.0, Some(10), 1010));
        let Step::Ended(s) = b.feed(3_600_000, &idle) else { panic!("not ended") };
        assert_eq!(s.end_ms, Some(10_000));
        // a pause closes it there too
        let mut b = Builder::new("wc1", None);
        b.feed(0, &counting(0.0, Some(0), 1000));
        b.feed(5_000, &counting(10.0, Some(5), 1005));
        assert_eq!(b.close().and_then(|s| s.end_ms), Some(5_000));
        assert!(b.open().is_none());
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
        assert_eq!(s.phases, Some(1), "split phase (A and B reading the same) is one phase");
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

    const NA_48A: &[u8] = include_bytes!("../tests/fixtures/gen3_north_america_48a_vitals.json");

    /// The session the owner's connector saved before phases were told from the supply: 3 phases and the three
    /// channels' power.
    fn saved_before(market_fixture: &Vitals) -> Session {
        let mut s = Session::start("wc1", 1_000);
        s.charged = true;
        s.energy_wh = Some(21_300.0);
        s.current_peak_a = market_fixture.vehicle_current_a;
        s.current_avg_a = market_fixture.vehicle_current_a;
        s.voltage_avg_v = market_fixture.grid_v;
        s.phases = Some(3);
        s.power_peak_kw = Some(15.0);
        for (i, kw) in [0.0, 15.0, 14.9].into_iter().enumerate() {
            s.points.push(Point {
                t_ms: 1_000 + i as u64 * 5_000,
                current_a: Some(if kw > 0.0 { 48.5 } else { 0.0 }),
                voltage_v: market_fixture.grid_v,
                power_kw: Some(kw),
                energy_wh: Some(i as f64 * 100.0),
                handle_temp_c: None,
            });
        }
        s
    }

    #[test]
    fn a_north_american_session_is_one_phase_at_the_cars_power() {
        let on = v(std::str::from_utf8(NA_48A).unwrap());
        // the part number is read after the first readings: both ways it is one phase and 11.6 kW
        for market in [Market::NorthAmerica, Market::Unknown] {
            let mut b = Builder::new("wc1", None);
            b.set_market(market);
            b.feed(0, &on);
            b.feed(5_000, &on);
            let s = b.open().unwrap();
            assert_eq!(s.phases, Some(1), "{market:?}");
            assert_eq!(s.current_peak_a, Some(48.5));
            assert_eq!(s.voltage_avg_v, Some(238.7));
            assert!((s.power_peak_kw.unwrap() - 48.5 * 238.7 / 1000.0).abs() < 1e-9, "{market:?}");
            assert!(s.points.iter().all(|p| (p.power_kw.unwrap() - 11.57695).abs() < 1e-4));
            // and the energy summed over the time with no count from the connector is the car's too
            let mut no_count = on.clone();
            no_count.session_energy_wh = None;
            let mut b = Builder::new("wc1", None);
            b.set_market(market);
            b.feed(0, &no_count);
            b.feed(60_000, &no_count);
            let x = b.open().unwrap();
            assert_eq!(x.energy_source, EnergySource::Summed, "{market:?}");
            let wh = x.energy_wh.unwrap();
            assert!((wh - 48.5 * 238.7 / 60.0).abs() < 1e-6, "{wh}");
        }
    }

    #[test]
    fn the_real_vitals_carry_the_connectors_count_of_a_session_that_began_before_the_first_reading() {
        // the connector's session is 2685 s old at the first reading and counts 8757 Wh: not this session's, which
        // starts at 0 and counts what the connector adds after
        let on = v(std::str::from_utf8(NA_48A).unwrap());
        assert_eq!((on.session_s, on.session_energy_wh), (Some(2685), Some(8757.0)));
        let mut b = Builder::new("wc1", None);
        b.set_market(Market::NorthAmerica);
        b.feed(0, &on);
        assert_eq!(b.open().unwrap().energy_source, EnergySource::Connector);
        assert_eq!(b.open().unwrap().energy_wh, Some(0.0));
        let mut later = on.clone();
        (later.session_s, later.session_energy_wh) = (Some(2690), Some(8757.0 + 64.0));
        b.feed(5_000, &later);
        assert_eq!(b.open().unwrap().energy_wh, Some(64.0));
    }

    /// A session of the owner's connector saved by the version that added its channels up, with no count from the
    /// connector: every step summed from 15.0 kW (a quarter of an hour in 5 min steps, the last one at rest).
    fn summed_before(market_fixture: &Vitals) -> Session {
        let mut s = Session::start("wc1", 1_000);
        s.charged = true;
        s.energy_source = EnergySource::Summed;
        s.current_peak_a = market_fixture.vehicle_current_a;
        s.voltage_avg_v = market_fixture.grid_v;
        s.phases = Some(3);
        s.power_peak_kw = Some(15.0);
        let step = 300_000u64;
        // 15.0 kW over 5 min is 1250 Wh
        for (i, (kw, amps, wh)) in
            [(15.0, 48.5, 0.0), (15.0, 48.5, 1250.0), (15.0, 48.5, 2500.0), (0.0, 0.0, 3750.0)].into_iter().enumerate()
        {
            s.points.push(Point {
                t_ms: 1_000 + i as u64 * step,
                current_a: Some(amps),
                voltage_v: market_fixture.grid_v,
                power_kw: Some(kw),
                energy_wh: Some(wh),
                handle_temp_c: None,
            });
        }
        s.energy_wh = Some(3750.0);
        s
    }

    #[test]
    fn a_summed_energy_is_put_right_with_the_power_for_a_north_american_connector_only() {
        let on = v(std::str::from_utf8(NA_48A).unwrap());
        let stored = summed_before(&on);
        let right = 48.5 * 238.7 / 1000.0; // 11.57695 kW
        let read = stored.clone().for_market(Market::NorthAmerica);
        // each 5 min step at the car's power: 11.57695 kW over 5 min
        let step_wh = right * 1000.0 / 12.0;
        let whs: Vec<f64> = read.points.iter().map(|p| p.energy_wh.unwrap()).collect();
        for (i, wh) in whs.iter().enumerate() {
            assert!((wh - step_wh * i as f64).abs() < 1e-6, "{i}: {whs:?}");
        }
        assert_eq!(read.energy_source, EnergySource::Summed);
        assert!((read.energy_wh.unwrap() - step_wh * 3.0).abs() < 1e-6, "{:?}", read.energy_wh);
        assert!(read.energy_wh.unwrap() < stored.energy_wh.unwrap() * 0.8);
        // the session's energy is its curve's last (the efficiency and the cost are worked out from it)
        assert_eq!(read.energy_wh, read.points.last().unwrap().energy_wh);
        // reading it again changes nothing more
        let again = read.clone().for_market(Market::NorthAmerica);
        assert!((again.energy_wh.unwrap() - read.energy_wh.unwrap()).abs() < 1e-9, "{:?}", again.energy_wh);
        assert_eq!((again.phases, again.power_peak_kw), (read.phases, read.power_peak_kw));
        // a connector that is not one, or not known to be: as it was saved
        for market in [Market::Other, Market::Unknown] {
            assert_eq!(stored.clone().for_market(market), stored);
        }
        // the list reads it the same without carrying the curve
        let listed = stored.summary_for_market(Market::NorthAmerica);
        assert!(listed.points.is_empty());
        assert_eq!(listed.energy_wh, read.energy_wh);
        assert_eq!(stored.summary_for_market(Market::Unknown), stored.summary());
        // an open session whose totals are ahead of its saved curve (the poller counted 772 Wh at the car's power
        // since it last saved): the energy past the curve's last point is kept, not scaled by the curve's ratio
        let mut ahead = stored.clone();
        ahead.energy_wh = Some(3750.0 + 772.0);
        let read_ahead = ahead.clone().for_market(Market::NorthAmerica);
        assert!((read_ahead.energy_wh.unwrap() - (step_wh * 3.0 + 772.0)).abs() < 1e-6, "{:?}", read_ahead.energy_wh);
        // (the curve itself is read as before, and reading it again changes nothing more)
        assert_eq!(read_ahead.points, read.points);
        let again = read_ahead.clone().for_market(Market::NorthAmerica);
        assert!((again.energy_wh.unwrap() - read_ahead.energy_wh.unwrap()).abs() < 1e-9, "{:?}", again.energy_wh);
        // the list reads it the same without the curve
        assert_eq!(ahead.summary_for_market(Market::NorthAmerica).energy_wh, read_ahead.energy_wh);
        // another part number: as it was
        assert_eq!(ahead.clone().for_market(Market::Unknown), ahead);
        // a curve that ends while it still draws 15.0 kW: the first step past it was summed from that power, so it
        // carries that point's factor
        let mut running = stored.clone();
        running.points.truncate(3);
        running.energy_wh = Some(2500.0 + 100.0);
        let read_running = running.for_market(Market::NorthAmerica);
        let expected = step_wh * 2.0 + 100.0 * right / 15.0;
        assert!((read_running.energy_wh.unwrap() - expected).abs() < 1e-6, "{:?} {expected}", read_running.energy_wh);
        // a session whose curve was dropped (an old one) is scaled by its highest power's factor, an estimate
        let mut old = stored.clone();
        old.points.clear();
        let est = old.for_market(Market::NorthAmerica);
        assert!((est.energy_wh.unwrap() - 3750.0 * right / 15.0).abs() < 1e-6, "{:?}", est.energy_wh);
        // the connector's own count is never touched
        let mut counted = stored.clone();
        counted.energy_source = EnergySource::Connector;
        let read = counted.clone().for_market(Market::NorthAmerica);
        assert_eq!(read.energy_wh, counted.energy_wh);
        assert!(read.points.iter().zip(&counted.points).all(|(a, b)| a.energy_wh == b.energy_wh));
        // a summed energy with a power that agrees (40 A at 240 V) is kept
        let mut agrees = Session::start("wc1", 5);
        agrees.energy_source = EnergySource::Summed;
        (agrees.energy_wh, agrees.power_peak_kw) = (Some(800.0), Some(9.6));
        (agrees.current_peak_a, agrees.voltage_avg_v) = (Some(40.0), Some(240.0));
        assert_eq!(agrees.clone().for_market(Market::NorthAmerica), agrees);
    }

    #[test]
    fn a_three_phase_session_keeps_its_three_phases() {
        let eu =
            v(r#"{"contactor_closed": true, "vehicle_connected": true, "grid_v": 230.0, "vehicle_current_a": 16.0,
                       "currentA_a": 16.0, "currentB_a": 16.0, "currentC_a": 16.0,
                       "voltageA_v": 230.0, "voltageB_v": 230.0, "voltageC_v": 230.0}"#);
        for market in [Market::Other, Market::Unknown] {
            let mut b = Builder::new("wc1", None);
            b.set_market(market);
            b.feed(0, &eu);
            b.feed(5_000, &eu);
            let s = b.open().unwrap();
            assert_eq!(s.phases, Some(3), "{market:?}");
            assert!((s.power_peak_kw.unwrap() - 11.04).abs() < 1e-9, "{market:?}");
        }
        // a north american part number says it is one phase, whatever the channels read
        let mut b = Builder::new("wc1", None);
        b.set_market(Market::NorthAmerica);
        b.feed(0, &eu);
        assert_eq!(b.open().unwrap().phases, Some(1));
    }

    #[test]
    fn a_session_saved_before_is_read_as_one_phase_for_a_north_american_connector_only() {
        let on = v(std::str::from_utf8(NA_48A).unwrap());
        let stored = saved_before(&on);
        let read = stored.clone().for_market(Market::NorthAmerica);
        assert_eq!(read.phases, Some(1));
        assert!((read.power_peak_kw.unwrap() - 11.57695).abs() < 1e-9, "{:?}", read.power_peak_kw);
        let powers: Vec<f64> = read.points.iter().map(|p| p.power_kw.unwrap()).collect();
        assert_eq!(powers[0], 0.0, "no current: no power");
        assert!(powers[1..].iter().all(|p| (p - 11.57695).abs() < 1e-9), "{powers:?}");
        // never the connector's own energy count, the times, the currents or the car
        assert_eq!(
            (read.energy_wh, read.current_peak_a, read.voltage_avg_v),
            (stored.energy_wh, Some(48.5), Some(238.7))
        );
        assert_eq!((read.start_ms, read.end_ms, read.id), (stored.start_ms, stored.end_ms, stored.id));
        // a connector that is not one, or not known to be: as it was saved
        for market in [Market::Other, Market::Unknown] {
            assert_eq!(stored.clone().for_market(market), stored);
        }
        // a power that agrees with the current at the voltage (40 A at 240 V) is kept, and so is a session with
        // nothing to compare it to
        let mut agrees = Session::start("wc1", 5);
        (agrees.phases, agrees.power_peak_kw) = (Some(1), Some(9.6));
        (agrees.current_peak_a, agrees.voltage_avg_v) = (Some(40.0), Some(240.0));
        assert_eq!(agrees.clone().for_market(Market::NorthAmerica), agrees);
        let mut bare = Session::start("wc1", 6);
        (bare.phases, bare.power_peak_kw) = (Some(3), Some(15.0));
        let read = bare.for_market(Market::NorthAmerica);
        assert_eq!((read.phases, read.power_peak_kw), (Some(1), Some(15.0)));
    }

    #[test]
    fn a_builder_goes_on_from_an_open_session_without_any_car() {
        // the poller writes what it reads: the word, the car and the car found are the store's, never put back
        let mut open = Session::start("wc1", 1000);
        (open.car, open.assigned, open.auto_car, open.auto_charged) = (Some(3), true, Some(4), true);
        let b = Builder::new("wc1", Some(open.clone()));
        let kept = b.open().unwrap();
        assert_eq!((kept.car, kept.assigned, kept.auto_car, kept.auto_charged), (None, false, None, false));
        assert_eq!((kept.id, kept.start_ms), (open.id, open.start_ms));
        // a session saved before the field existed reads as one with no car found
        let old: Session =
            serde_json::from_str(r#"{"id": 5, "connector": "wc1", "start_ms": 5, "last_ms": 5}"#).unwrap();
        assert_eq!((old.auto_car, old.auto_charged), (None, false));
    }

    #[test]
    fn a_temperature_that_is_no_reading_is_no_maximum_and_no_point() {
        let mut b = Builder::new("wc1", None);
        let hot = |h: f64, p: f64| {
            let mut x = charging(16.0, Some(0.0));
            (x.handle_temp_c, x.pcba_temp_c) = (Some(h), Some(p));
            x
        };
        b.feed(0, &hot(255.0, 255.0));
        assert_eq!(b.open().map(|s| (s.handle_temp_max_c, s.pcba_temp_max_c)), Some((None, None)));
        b.feed(5_000, &hot(31.0, 42.0));
        b.feed(10_000, &hot(255.0, -40.0));
        let s = b.open().unwrap();
        assert_eq!((s.handle_temp_max_c, s.pcba_temp_max_c), (Some(31.0), Some(42.0)));
        assert_eq!(s.points.iter().map(|p| p.handle_temp_c).collect::<Vec<_>>(), [None, Some(31.0), None]);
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
