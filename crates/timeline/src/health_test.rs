//! The battery health test (Tesla's Service mode test): the car plugged in to AC drains its pack to a low battery %
//! with its own load (the climate heaters and fans, about 6 kW while parked), charges on AC to 100 %, and shows a health
//! % in Service mode. 12 to 48 hours in all. No public DBC names a signal for it, so the test is found from the
//! **pattern** of the car's power while plugged in; `BMS_state` TEST (8) or DIAG (10) is supported as an explicit
//! marker too, but it is not confirmed to be what the car shows, so it stays off ([`USE_BMS_STATE_MARKER`]) until
//! someone's captured signals say so.
//!
//! A pure state machine over time-ordered samples ([`Detector`]): feed it samples a stretch at a time (a day, a
//! window) and read the tests so far, or all of them at once ([`find`]). It holds no clock and no database.
//!
//! The phases of one test, and what moves it on (every threshold is a constant below):
//!
//! 1. **Idle**: nothing going on. A test **starts** (a *run* becomes a test) when, for [`START_SUSTAIN_MS`] without a
//!    break longer than [`RUN_BREAK_MS`], the car is plugged in, not charging, parked, and the pack gives more than
//!    [`MIN_LOAD_KW`]. It starts at the run's first second. (Or at the first second `BMS_state` is TEST or DIAG, with
//!    the marker switched on and the cable not unplugged.)
//! 2. **Discharge**: the battery % falls toward the floor ([`FLOOR_SOC`]). Kept: the start %, the pack's full energy
//!    (NFP) before it, the energy out of the pack, the peak and mean load. It goes on to Charge when AC charging has
//!    run [`CHARGE_START_MS`] with the battery at or under [`CHARGE_FROM_SOC`] (the floor and a margin).
//! 3. **Charge**: energy into the pack is counted. It is **done** when the car has stopped charging for
//!    [`COMPLETE_DEBOUNCE_MS`] with the battery at [`DONE_SOC`] or more: the end is the second charging stopped. The
//!    NFP is then read again for [`SETTLE_MS`] (the pack's full energy steps once, near the end, when the car has
//!    recalculated it): the last reading is the one after.
//! 4. **Aborted**: unplugged or driven (gear not P, or moving) for [`ABORT_DEBOUNCE_MS`] before it is done; DC
//!    charging; charging stopped under [`DONE_SOC`] for [`CHARGE_STALL_MS`] (the owner's limit, or the charger); the
//!    load gone for [`LOAD_LOST_MS`] above the floor, or for [`FLOOR_WAIT_MS`] at it with no charge coming; AC charging
//!    that starts above [`CHARGE_FROM_SOC`] (the discharge stopped short and the car is charged to its limit).
//!
//! A gap in the samples (more than [`GAP_MS`] with none) is not a reason to end a test that is going: the car may have
//! stopped sending while it went on. Energy across it is the pack's energy counter's change when both ends have one,
//! else the mean of the two powers; the clocks that end a phase (load gone, charging stopped) start again after it.
//!
//! **False-start guard.** An ordinary plugged-in parked drain (climate on, Sentry, camp mode) has the same pattern
//! at first. While a test is not *visible* it is not reported: it becomes visible once its battery % has reached
//! [`NOT_A_TEST_SOC`] or under (a drain that low is a test attempt), or [`CONFIRM_MS`] after its start (long enough,
//! at that load, not to be a short climate run). When a test ends in any way other than done, it is kept (as
//! aborted) only if its battery % reached [`NOT_A_TEST_SOC`] or under (or the marker started it); otherwise it was
//! not a test and is dropped, whatever it showed meanwhile.

use model::{CarId, Gear, HealthDetected, HealthOutcome, HealthPhase, HealthTest, Sample};

/// Whether `BMS_state` TEST or DIAG starts a test by itself. Off until captured signals confirm that the car shows
/// it ([`BMS_MARKER_STATES`]).
pub const USE_BMS_STATE_MARKER: bool = false;
/// The `BMS_state` codes that mark a test when [`USE_BMS_STATE_MARKER`] is on: `BMS_TEST` 8 and `BMS_DIAG` 10.
pub const BMS_MARKER_STATES: [u8; 2] = [8, 10];

/// The pack gives at least this much while the car is parked and plugged in, not charging: the load of a test (about
/// 6 kW) against an ordinary parked drain (a few hundred watts, a climate run 1 to 2 kW), kW.
pub const MIN_LOAD_KW: f64 = 2.0;
/// The load must last this long before a test starts (ms).
pub const START_SUSTAIN_MS: u64 = 10 * 60_000;
/// A run before the start goes on across seconds that do not fit for this long at most (ms).
pub const RUN_BREAK_MS: u64 = 2 * 60_000;
/// The battery % the test drains to (what the car stops at is not known: a guess), %.
pub const FLOOR_SOC: f64 = 5.0;
/// AC charging that starts at or under this battery % is the test's charge, %.
pub const CHARGE_FROM_SOC: f64 = FLOOR_SOC + 3.0;
/// A drain that did not get down to this battery % is not a test when it ends (see the module's note), %.
pub const NOT_A_TEST_SOC: f64 = 15.0;
/// A test is reported while going on once its load has lasted this long, below [`NOT_A_TEST_SOC`] or not (ms).
pub const CONFIRM_MS: u64 = 60 * 60_000;
/// The charge is complete at this battery % or more, %.
pub const DONE_SOC: f64 = 99.0;
/// Samples further apart than this leave a gap (ms).
pub const GAP_MS: u64 = 5 * 60_000;
/// Samples this close or closer hold their reading across the time between them, when energy is summed (ms).
pub const HOLD_MS: u64 = 10_000;
/// Unplugged or driven this long ends a test (ms).
pub const ABORT_DEBOUNCE_MS: u64 = 30_000;
/// Moving faster than this is driving, km/h.
pub const MOVE_KMH: f64 = 1.0;
/// The car must say it is charging this long before the discharge is over (ms).
pub const CHARGE_START_MS: u64 = 2 * 60_000;
/// Stopped charging this long at [`DONE_SOC`] or more is the charge complete (ms).
pub const COMPLETE_DEBOUNCE_MS: u64 = 60_000;
/// Stopped charging this long under [`DONE_SOC`] ends the test (ms).
pub const CHARGE_STALL_MS: u64 = 30 * 60_000;
/// The load gone this long above [`CHARGE_FROM_SOC`] ends the test (ms).
pub const LOAD_LOST_MS: u64 = 30 * 60_000;
/// The load gone this long at the floor with no charging ends the test (ms).
pub const FLOOR_WAIT_MS: u64 = 6 * 60 * 60_000;
/// After the charge is done the pack's full energy is read again for this long (ms).
pub const SETTLE_MS: u64 = 2 * 60 * 60_000;

/// What the detector is told apart by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// `BMS_state` TEST or DIAG starts a test (default [`USE_BMS_STATE_MARKER`]).
    pub bms_marker: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules { bms_marker: USE_BMS_STATE_MARKER }
    }
}

/// The values of a second a test is worked out from.
#[derive(Debug, Clone, Copy)]
struct Pt {
    t: u64,
    soc: Option<f64>,
    /// The pack's power, positive out of it, kW.
    out_kw: Option<f64>,
    /// The pack's energy, kWh.
    energy: Option<f64>,
}

impl Pt {
    fn of(s: &Sample) -> Pt {
        Pt { t: s.t_ms, soc: s.soc, out_kw: s.battery_power_kw, energy: s.energy_remaining_kwh }
    }
}

/// The energy that went out of the pack between two points, kWh (negative: into it); `None` when it is not known.
fn out_between(a: &Pt, b: &Pt) -> Option<f64> {
    let dt = b.t.saturating_sub(a.t);
    if dt == 0 {
        return Some(0.0);
    }
    let hours = dt as f64 / 3_600_000.0;
    if dt <= HOLD_MS {
        return a.out_kw.or(b.out_kw).map(|k| k * hours);
    }
    // across a gap: the pack's own count, else the mean of the two powers
    if let (Some(x), Some(y)) = (a.energy, b.energy) {
        return Some(x - y);
    }
    match (a.out_kw, b.out_kw) {
        (Some(x), Some(y)) => Some((x + y) / 2.0 * hours),
        _ => None,
    }
}

/// Whether the cable is in, from the cable state, else from the charge status; `None` when neither is known.
fn cable(s: &Sample) -> Option<bool> {
    match (s.extra.plugged_in, s.extra.bms_charge_status) {
        (Some(p), _) => Some(p),
        (None, Some(0)) => Some(false),
        (None, Some(1..=5)) => Some(true),
        _ => None,
    }
}

fn moving(s: &Sample) -> bool {
    s.speed_kmh.is_some_and(|v| v.abs() > MOVE_KMH) || s.gear.is_some_and(|g| g != Gear::P)
}

/// Whether a second looks like the load of a test: plugged in, not charging, parked, the pack giving the load.
fn loaded(s: &Sample) -> bool {
    cable(s) == Some(true)
        && s.charging != Some(true)
        && !moving(s)
        && s.battery_power_kw.is_some_and(|k| k >= MIN_LOAD_KW)
}

/// Whether any of the samples could start a test (a cheap look before a longer one): a loaded second, or the marker.
pub fn might_start(samples: &[Sample], rules: Rules) -> bool {
    samples.iter().any(|s| loaded(s) || (rules.bms_marker && marker(s)))
}

fn marker(s: &Sample) -> bool {
    s.extra.bms_state.is_some_and(|c| BMS_MARKER_STATES.contains(&c)) && cable(s) != Some(false)
}

/// A run of loaded seconds, before it is long enough to be a test.
#[derive(Debug, Clone)]
struct Run {
    start_ms: u64,
    soc_start: Option<f64>,
    nfp_before: Option<f64>,
    /// The seconds since the start (the ones that did not fit included, up to [`RUN_BREAK_MS`]).
    pts: Vec<Pt>,
    break_since: Option<u64>,
}

/// A test going on (or done and settling).
#[derive(Debug, Clone)]
struct Active {
    test: HealthTest,
    marker: bool,
    prev: Option<Pt>,
    dis_kwh: f64,
    dis_known: bool,
    chg_kwh: f64,
    chg_known: bool,
    peak_kw: Option<f64>,
    min_soc: Option<f64>,
    last_soc: Option<f64>,
    last_load_ms: u64,
    low_since: Option<u64>,
    unplug_since: Option<u64>,
    move_since: Option<u64>,
    /// Charging since (discharge phase): the seconds since, and the battery % at the first.
    charging_since: Option<u64>,
    charging_soc: Option<f64>,
    charging_pts: Vec<Pt>,
    /// Not charging since (charge phase).
    idle_since: Option<u64>,
}

impl Active {
    fn new(car: CarId, start_ms: u64, by: HealthDetected, soc_start: Option<f64>, nfp: Option<f64>) -> Active {
        Active {
            test: HealthTest {
                id: crate::drive_id(car, start_ms),
                car,
                start_ms,
                discharge_end_ms: None,
                charge_start_ms: None,
                end_ms: None,
                last_ms: start_ms,
                phase: HealthPhase::Discharge,
                outcome: HealthOutcome::Ongoing,
                abort_reason: None,
                soc_start,
                soc_floor: None,
                soc_end: None,
                nfp_before_kwh: nfp,
                nfp_after_kwh: None,
                discharged_kwh: None,
                charged_kwh: None,
                peak_load_kw: None,
                mean_load_kw: None,
                detected_by: by,
            },
            marker: by == HealthDetected::BmsState,
            prev: None,
            dis_kwh: 0.0,
            dis_known: false,
            chg_kwh: 0.0,
            chg_known: false,
            peak_kw: None,
            min_soc: soc_start,
            last_soc: soc_start,
            last_load_ms: start_ms,
            low_since: None,
            unplug_since: None,
            move_since: None,
            charging_since: None,
            charging_soc: None,
            charging_pts: Vec::new(),
            idle_since: None,
        }
    }

    fn note_soc(&mut self, soc: Option<f64>) {
        if let Some(x) = soc {
            self.last_soc = Some(x);
            self.min_soc = Some(self.min_soc.map_or(x, |m| m.min(x)));
        }
    }

    /// A second of the discharge.
    fn take_discharge(&mut self, p: Pt) {
        if let Some(e) = self.prev.as_ref().and_then(|a| out_between(a, &p)) {
            self.dis_kwh += e;
            self.dis_known = true;
        }
        if let Some(k) = p.out_kw {
            if k >= MIN_LOAD_KW {
                self.last_load_ms = p.t;
            }
            self.peak_kw = Some(self.peak_kw.map_or(k, |m| m.max(k)));
        }
        self.note_soc(p.soc);
        self.prev = Some(p);
    }

    /// A second of the charge.
    fn take_charge(&mut self, p: Pt) {
        if let Some(e) = self.prev.as_ref().and_then(|a| out_between(a, &p)) {
            self.chg_kwh -= e;
            self.chg_known = true;
        }
        self.note_soc(p.soc);
        self.prev = Some(p);
    }

    /// The test as it stands.
    fn snapshot(&self) -> HealthTest {
        let mut t = self.test.clone();
        t.soc_floor = self.min_soc;
        t.soc_end = self.last_soc;
        t.discharged_kwh = self.dis_known.then_some(self.dis_kwh);
        t.charged_kwh = self.chg_known.then_some(self.chg_kwh);
        t.peak_load_kw = self.peak_kw;
        let until = t.discharge_end_ms.unwrap_or(t.last_ms);
        let hours = until.saturating_sub(t.start_ms) as f64 / 3_600_000.0;
        t.mean_load_kw = self.dis_known.then_some(self.dis_kwh).filter(|_| hours > 0.0).map(|k| k / hours);
        t
    }

    /// Whether the test is reported while it goes on (see the module's note on the false-start guard).
    fn visible(&self) -> bool {
        self.marker
            || self.min_soc.is_some_and(|m| m <= NOT_A_TEST_SOC)
            || self.test.last_ms.saturating_sub(self.test.start_ms) >= CONFIRM_MS
    }
}

#[derive(Debug, Clone)]
enum State {
    Idle(Option<Run>),
    Active(Box<Active>),
    /// Done: the pack's full energy is read for [`SETTLE_MS`] more.
    Settle(Box<Active>),
}

/// Finds battery health tests in samples fed in time order.
#[derive(Debug, Clone)]
pub struct Detector {
    car: CarId,
    rules: Rules,
    state: State,
    finished: Vec<HealthTest>,
    prev_t: Option<u64>,
    last_nfp: Option<f64>,
}

impl Detector {
    pub fn new(car: CarId, rules: Rules) -> Detector {
        Detector { car, rules, state: State::Idle(None), finished: Vec::new(), prev_t: None, last_nfp: None }
    }

    /// The next second. Seconds not after the last one fed are left out.
    pub fn feed(&mut self, s: &Sample) {
        let t = s.t_ms;
        if self.prev_t.is_some_and(|p| t <= p) {
            return;
        }
        let gap = self.prev_t.is_some_and(|p| t - p > GAP_MS);
        let nfp_now = s.extra.full_pack_kwh;
        let state = std::mem::replace(&mut self.state, State::Idle(None));
        self.state = match state {
            State::Idle(run) => self.idle(run, s, gap),
            State::Active(a) => self.active(a, s, gap),
            State::Settle(a) => self.settle(a, s),
        };
        if nfp_now.is_some() {
            self.last_nfp = nfp_now;
        }
        self.prev_t = Some(t);
    }

    /// The tests so far: the finished ones, and the one going on if it is visible. Oldest first.
    pub fn tests(&self) -> Vec<HealthTest> {
        let mut out = self.finished.clone();
        match &self.state {
            State::Active(a) if a.visible() => out.push(a.snapshot()),
            State::Settle(a) => out.push(a.snapshot()),
            _ => {}
        }
        out
    }

    /// The test going on (or settling after it was done), if it is visible.
    pub fn current(&self) -> Option<HealthTest> {
        match &self.state {
            State::Active(a) if a.visible() => Some(a.snapshot()),
            State::Settle(a) => Some(a.snapshot()),
            _ => None,
        }
    }

    fn idle(&mut self, run: Option<Run>, s: &Sample, gap: bool) -> State {
        let t = s.t_ms;
        let p = Pt::of(s);
        if self.rules.bms_marker && marker(s) {
            let mut a =
                Active::new(self.car, t, HealthDetected::BmsState, s.soc, self.last_nfp.or(s.extra.full_pack_kwh));
            a.take_discharge(p);
            a.test.last_ms = t;
            return State::Active(Box::new(a));
        }
        let mut run = run.filter(|_| !gap);
        if loaded(s) {
            let r = run.get_or_insert_with(|| Run {
                start_ms: t,
                soc_start: s.soc,
                nfp_before: self.last_nfp,
                pts: Vec::new(),
                break_since: None,
            });
            r.pts.push(p);
            r.break_since = None;
            r.soc_start = r.soc_start.or(s.soc);
            if let Some(r) = run.take_if(|r| t - r.start_ms >= START_SUSTAIN_MS) {
                let mut a = Active::new(self.car, r.start_ms, HealthDetected::Pattern, r.soc_start, r.nfp_before);
                for q in r.pts {
                    a.take_discharge(q);
                }
                a.test.last_ms = t;
                return State::Active(Box::new(a));
            }
        } else if let Some(r) = run.as_mut() {
            r.pts.push(p);
            let since = *r.break_since.get_or_insert(t);
            if t - since > RUN_BREAK_MS {
                run = None;
            }
        }
        State::Idle(run)
    }

    fn active(&mut self, mut a: Box<Active>, s: &Sample, gap: bool) -> State {
        let t = s.t_ms;
        let p = Pt::of(s);
        a.test.last_ms = t;
        if a.test.nfp_before_kwh.is_none() {
            a.test.nfp_before_kwh = s.extra.full_pack_kwh;
        }
        // stopped by the car being unplugged or driven away
        if cable(s) == Some(false) {
            let since = *a.unplug_since.get_or_insert(t);
            if t - since >= ABORT_DEBOUNCE_MS {
                return self.abort(a, "unplugged", since);
            }
        } else {
            a.unplug_since = None;
        }
        if moving(s) {
            let since = *a.move_since.get_or_insert(t);
            if t - since >= ABORT_DEBOUNCE_MS {
                return self.abort(a, "driven", since);
            }
        } else {
            a.move_since = None;
        }
        if a.test.phase == HealthPhase::Charge {
            return self.charge(a, s, p, gap);
        }
        // the discharge
        if gap {
            // what was waiting on a charge that may have been a blip is part of the discharge now
            for q in std::mem::take(&mut a.charging_pts) {
                a.take_discharge(q);
            }
            a.charging_since = None;
            a.low_since = None;
        }
        if s.charging == Some(true) {
            let since = *a.charging_since.get_or_insert(t);
            if a.charging_pts.is_empty() {
                a.charging_soc = p.soc.or(a.last_soc);
            }
            a.charging_pts.push(p);
            if t - since >= CHARGE_START_MS {
                return if a.charging_soc.is_some_and(|x| x <= CHARGE_FROM_SOC) {
                    a.test.discharge_end_ms = Some(a.last_load_ms.min(since).max(a.test.start_ms));
                    a.test.charge_start_ms = Some(since);
                    a.test.phase = HealthPhase::Charge;
                    a.prev = None;
                    a.low_since = None;
                    a.idle_since = None;
                    for q in std::mem::take(&mut a.charging_pts) {
                        a.take_charge(q);
                    }
                    State::Active(a)
                } else {
                    self.abort(a, "charged_before_floor", since)
                };
            }
            return State::Active(a);
        }
        for q in std::mem::take(&mut a.charging_pts) {
            a.take_discharge(q);
        }
        a.charging_since = None;
        a.take_discharge(p);
        if let Some(k) = p.out_kw {
            if k < MIN_LOAD_KW {
                let since = *a.low_since.get_or_insert(t);
                let at_floor = a.last_soc.is_some_and(|x| x <= CHARGE_FROM_SOC);
                let (limit, why) =
                    if at_floor { (FLOOR_WAIT_MS, "no_charge_after_floor") } else { (LOAD_LOST_MS, "load_stopped") };
                if t - since >= limit {
                    return self.abort(a, why, since);
                }
            } else {
                a.low_since = None;
            }
        }
        State::Active(a)
    }

    fn charge(&mut self, mut a: Box<Active>, s: &Sample, p: Pt, gap: bool) -> State {
        let t = s.t_ms;
        if s.charge_kind == Some(model::ChargeKind::Dc) {
            return self.abort(a, "dc_charge", t);
        }
        a.take_charge(p);
        if gap {
            a.idle_since = None;
        }
        match s.charging {
            Some(true) => a.idle_since = None,
            Some(false) => {
                let since = *a.idle_since.get_or_insert(t);
                let full = a.last_soc.is_some_and(|x| x >= DONE_SOC);
                if full && t - since >= COMPLETE_DEBOUNCE_MS {
                    a.test.end_ms = Some(since);
                    a.test.phase = HealthPhase::Done;
                    a.test.outcome = HealthOutcome::Done;
                    a.test.nfp_after_kwh = s.extra.full_pack_kwh.or(self.last_nfp);
                    return State::Settle(a);
                }
                if !full && t - since >= CHARGE_STALL_MS {
                    return self.abort(a, "charge_stopped_below_full", since);
                }
            }
            None => {}
        }
        State::Active(a)
    }

    fn settle(&mut self, mut a: Box<Active>, s: &Sample) -> State {
        let t = s.t_ms;
        a.test.last_ms = t;
        if let Some(n) = s.extra.full_pack_kwh {
            a.test.nfp_after_kwh = Some(n);
        }
        let end = a.test.end_ms.unwrap_or(a.test.start_ms);
        if t.saturating_sub(end) >= SETTLE_MS || moving(s) || cable(s) == Some(false) {
            self.finished.push(a.snapshot());
            return State::Idle(None);
        }
        State::Settle(a)
    }

    /// The test ends here without having run through: kept as aborted when it counts as a test, else dropped.
    fn abort(&mut self, a: Box<Active>, why: &str, at: u64) -> State {
        if a.visible_as_test() {
            let mut t = a.snapshot();
            t.phase = HealthPhase::Aborted;
            t.outcome = HealthOutcome::Aborted;
            t.abort_reason = Some(why.to_string());
            t.end_ms = Some(at);
            self.finished.push(t);
        }
        State::Idle(None)
    }
}

impl Active {
    /// Whether a test that ends without running through is a test: the marker started it, or it got down to
    /// [`NOT_A_TEST_SOC`] (time alone does not make it one).
    fn visible_as_test(&self) -> bool {
        self.marker || self.min_soc.is_some_and(|m| m <= NOT_A_TEST_SOC)
    }
}

/// The tests in `samples` (time order), the last one possibly still going on.
pub fn find<'a>(car: CarId, samples: impl IntoIterator<Item = &'a Sample>, rules: Rules) -> Vec<HealthTest> {
    let mut d = Detector::new(car, rules);
    for s in samples {
        d.feed(s);
    }
    d.tests()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use model::{ChargeKind, SampleExtra};

    const STEP: u64 = 10_000;
    const T0: u64 = 1_767_225_600_000; // 2026-01-01T00:00:00Z
    const NFP: f64 = 78.0;

    /// Made-up second-by-second scenes of a car on a charger.
    struct Scene {
        t: u64,
        soc: f64,
        energy: f64,
        nfp: f64,
        out: Vec<Sample>,
    }

    impl Scene {
        fn new(soc: f64) -> Scene {
            Scene { t: T0, soc, energy: soc * 0.75, nfp: NFP, out: Vec::new() }
        }

        fn push(&mut self, kw: f64, charging: bool, plugged: bool, gear: Gear, nfp: f64) {
            // energy: kw out of the pack for one step
            let kwh = kw * STEP as f64 / 3_600_000.0;
            self.energy -= kwh;
            self.soc = (self.energy / 0.75).clamp(0.0, 100.0);
            self.out.push(Sample {
                t_ms: self.t,
                soc: Some(self.soc),
                energy_remaining_kwh: Some(self.energy),
                battery_power_kw: Some(kw),
                charging: Some(charging),
                charge_kind: charging.then_some(ChargeKind::Ac),
                gear: Some(gear),
                speed_kmh: Some(0.0),
                extra: SampleExtra { plugged_in: Some(plugged), full_pack_kwh: Some(nfp), ..SampleExtra::default() },
                ..Sample::default()
            });
            self.t += STEP;
        }

        /// `minutes` of one thing, parked and plugged in.
        fn run(&mut self, minutes: u64, kw: f64, charging: bool) -> &mut Scene {
            for _ in 0..minutes * 6 {
                self.push(kw, charging, true, Gear::P, self.nfp);
            }
            self
        }

        fn skip(&mut self, minutes: u64) -> &mut Scene {
            self.t += minutes * 60_000;
            self.energy -= 0.0;
            self
        }

        /// Drains with `kw` until the battery is at `to` %.
        fn drain_to(&mut self, to: f64, kw: f64) -> &mut Scene {
            while self.soc > to {
                self.push(kw, false, true, Gear::P, NFP);
            }
            self
        }

        /// Charges at `kw` until `to` %.
        fn charge_to(&mut self, to: f64, kw: f64, nfp: f64) -> &mut Scene {
            while self.soc < to {
                self.push(-kw, true, true, Gear::P, nfp);
            }
            self
        }
    }

    fn rules() -> Rules {
        Rules { bms_marker: false }
    }

    #[test]
    fn a_full_discharge_charge_and_done_run() {
        let mut s = Scene::new(60.0);
        s.run(30, 0.05, false); // plugged in, charge complete
        s.drain_to(5.0, 6.0);
        s.run(20, 0.0, false); // at the floor, waiting
        s.charge_to(99.5, 10.0, NFP);
        s.run(5, -0.5, true);
        s.nfp = NFP + 0.9; // done: the full energy steps once, near the end
        s.run(150, 0.1, false);
        let tests = find(7, &s.out, rules());
        assert_eq!(tests.len(), 1, "{tests:?}");
        let t = &tests[0];
        assert_eq!((t.phase, t.outcome), (HealthPhase::Done, HealthOutcome::Done));
        assert_eq!(t.detected_by, HealthDetected::Pattern);
        assert_eq!(t.id, crate::drive_id(7, t.start_ms));
        assert_eq!(t.start_ms, T0 + 30 * 60_000, "the first second of the load");
        assert!(t.soc_start.unwrap() < 60.1 && t.soc_start.unwrap() > 59.0);
        assert!(t.soc_floor.unwrap() <= 5.0 && t.soc_floor.unwrap() > 4.5, "{t:?}");
        assert!(t.soc_end.unwrap() >= 99.0);
        assert!(t.discharge_end_ms.unwrap() > t.start_ms && t.discharge_end_ms.unwrap() <= t.charge_start_ms.unwrap());
        assert!(t.end_ms.unwrap() > t.charge_start_ms.unwrap());
        assert_eq!(t.nfp_before_kwh, Some(NFP));
        assert_eq!(t.nfp_after_kwh, Some(NFP + 0.9), "the last reading, after the step");
        // 55 % of 0.75 kWh each, and what the load took
        let out = t.discharged_kwh.unwrap();
        assert!((out - 41.25).abs() < 1.0, "{out}");
        let into = t.charged_kwh.unwrap();
        assert!((into - 0.75 * 94.5).abs() < 2.0, "{into}");
        assert!((t.peak_load_kw.unwrap() - 6.0).abs() < 1e-9);
        assert!((t.mean_load_kw.unwrap() - 6.0).abs() < 0.7, "{:?}", t.mean_load_kw);
        assert_eq!(t.abort_reason, None);
    }

    #[test]
    fn unplugging_during_the_discharge_aborts_it() {
        let mut s = Scene::new(60.0);
        s.drain_to(12.0, 6.0);
        for _ in 0..12 {
            s.push(0.0, false, false, Gear::P, NFP); // the cable out
        }
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!((tests[0].outcome, tests[0].phase), (HealthOutcome::Aborted, HealthPhase::Aborted));
        assert_eq!(tests[0].abort_reason.as_deref(), Some("unplugged"));
        assert!(tests[0].end_ms.unwrap() > tests[0].start_ms);
    }

    #[test]
    fn driving_during_the_charge_aborts_it() {
        let mut s = Scene::new(60.0);
        s.drain_to(5.0, 6.0);
        s.charge_to(40.0, 10.0, NFP);
        for _ in 0..12 {
            s.push(20.0, false, true, Gear::D, NFP);
        }
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0].abort_reason.as_deref(), Some("driven"));
        assert!(tests[0].charge_start_ms.is_some(), "it was in the charge phase");
        assert_eq!(tests[0].outcome, HealthOutcome::Aborted);
    }

    #[test]
    fn an_ordinary_parked_drain_is_not_a_test() {
        // climate on for three hours from 80 % to about 60 %, then the car is unplugged
        let mut s = Scene::new(80.0);
        s.run(180, 2.6, false);
        for _ in 0..12 {
            s.push(0.0, false, false, Gear::P, NFP);
        }
        let tests = find(1, &s.out, rules());
        assert!(tests.is_empty(), "dropped, not stored as aborted: {tests:?}");
        // going on, it shows once an hour has gone by, but not before
        let early = find(1, &s.out[..(30 * 6)], rules());
        assert!(early.is_empty());
        let late = find(1, &s.out[..(90 * 6)], rules());
        assert_eq!(late.len(), 1);
        assert_eq!(late[0].outcome, HealthOutcome::Ongoing);
        // a drain that reaches 15 % is a test attempt whatever ends it
        let mut s = Scene::new(40.0);
        s.drain_to(14.0, 6.0);
        s.run(40, 0.0, false);
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0].abort_reason.as_deref(), Some("load_stopped"));
    }

    #[test]
    fn a_pause_in_the_data_during_the_discharge_keeps_the_test() {
        let mut s = Scene::new(60.0);
        s.drain_to(30.0, 6.0);
        s.skip(30); // 30 minutes with no samples: the car is not heard, it goes on
        s.energy -= 3.0; // 6 kW for half an hour
        s.drain_to(5.0, 6.0);
        s.charge_to(99.5, 10.0, NFP);
        for _ in 0..30 {
            s.push(0.1, false, true, Gear::P, NFP + 0.5);
        }
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!(tests[0].outcome, HealthOutcome::Done);
        // the gap's energy is the pack's own count of it, not left out
        let out = tests[0].discharged_kwh.unwrap();
        assert!((out - 0.75 * 55.0).abs() < 1.5, "{out}");
    }

    #[test]
    fn a_discharge_that_stops_short_and_charges_normally_is_aborted_or_dropped() {
        // down to 12 %, then an ordinary charge to 80 %: below the not-a-test line, so a test attempt
        let mut s = Scene::new(40.0);
        s.drain_to(12.0, 6.0);
        s.charge_to(80.0, 10.0, NFP);
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0].abort_reason.as_deref(), Some("charged_before_floor"));
        // down to 30 % only: not a test
        let mut s = Scene::new(60.0);
        s.drain_to(30.0, 6.0);
        s.charge_to(80.0, 10.0, NFP);
        assert!(find(1, &s.out, rules()).is_empty());
    }

    #[test]
    fn a_charge_that_stops_below_full_is_aborted() {
        let mut s = Scene::new(60.0);
        s.drain_to(5.0, 6.0);
        s.charge_to(80.0, 10.0, NFP);
        s.run(40, 0.0, false);
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0].abort_reason.as_deref(), Some("charge_stopped_below_full"));
        assert!(tests[0].charged_kwh.is_some());
    }

    #[test]
    fn the_pack_full_energy_steps_once_near_the_end_and_the_last_reading_is_the_one_after() {
        let mut s = Scene::new(30.0);
        s.drain_to(5.0, 6.0);
        s.charge_to(97.0, 10.0, NFP);
        s.charge_to(99.5, 10.0, NFP - 0.4); // a step while charging
        for _ in 0..20 {
            s.push(0.1, false, true, Gear::P, NFP - 0.4);
        }
        for _ in 0..20 {
            s.push(0.1, false, true, Gear::P, NFP - 0.6); // and one more after it is done
        }
        let tests = find(1, &s.out, rules());
        assert_eq!(tests[0].nfp_before_kwh, Some(NFP));
        assert_eq!(tests[0].nfp_after_kwh, Some(NFP - 0.6));
        assert_eq!(tests[0].outcome, HealthOutcome::Done);
    }

    #[test]
    fn the_bms_state_marker_starts_a_test_only_when_it_is_switched_on() {
        let mut s = Scene::new(60.0);
        s.run(5, 0.1, false);
        for x in s.out.iter_mut() {
            x.extra.bms_state = Some(8);
        }
        s.drain_to(5.0, 6.0);
        s.charge_to(99.5, 10.0, NFP);
        for _ in 0..30 {
            s.push(0.1, false, true, Gear::P, NFP);
        }
        let on = find(1, &s.out, Rules { bms_marker: true });
        assert_eq!(on.len(), 1, "{on:?}");
        assert_eq!(on[0].detected_by, HealthDetected::BmsState);
        assert_eq!(on[0].start_ms, T0, "from the first second of the marker, not ten minutes on");
        assert_eq!(on[0].outcome, HealthOutcome::Done);
        // off, the same samples are found by their pattern, later
        let off = find(1, &s.out, rules());
        assert_eq!(off.len(), 1);
        assert_eq!(off[0].detected_by, HealthDetected::Pattern);
        assert!(off[0].start_ms > T0);
        // the marker alone, a test that stops at once, is kept as aborted (it was explicit)
        let mut m = Scene::new(70.0);
        m.run(2, 0.1, false);
        for x in m.out.iter_mut() {
            x.extra.bms_state = Some(10);
        }
        for _ in 0..12 {
            m.push(0.0, false, false, Gear::P, NFP);
        }
        let t = find(1, &m.out, Rules { bms_marker: true });
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].abort_reason.as_deref(), Some("unplugged"));
    }

    #[test]
    fn feeding_in_pieces_gives_what_feeding_at_once_gives() {
        let mut s = Scene::new(60.0);
        s.run(30, 0.05, false);
        s.drain_to(5.0, 6.0);
        s.charge_to(99.5, 10.0, NFP);
        for _ in 0..30 {
            s.push(0.1, false, true, Gear::P, NFP + 0.9);
        }
        let once = find(3, &s.out, rules());
        let mut d = Detector::new(3, rules());
        for chunk in s.out.chunks(777) {
            for x in chunk {
                d.feed(x);
            }
            let _ = d.tests();
        }
        assert_eq!(d.tests(), once);
    }

    #[test]
    fn a_test_going_on_shows_its_phase() {
        let mut s = Scene::new(60.0);
        s.drain_to(10.0, 6.0);
        let d = find(1, &s.out, rules());
        assert_eq!((d[0].outcome, d[0].phase), (HealthOutcome::Ongoing, HealthPhase::Discharge));
        assert_eq!(d[0].end_ms, None);
        s.drain_to(5.0, 6.0);
        s.charge_to(30.0, 10.0, NFP);
        let d = find(1, &s.out, rules());
        assert_eq!((d[0].outcome, d[0].phase), (HealthOutcome::Ongoing, HealthPhase::Charge));
        assert!(d[0].charge_start_ms.is_some());
    }
}
