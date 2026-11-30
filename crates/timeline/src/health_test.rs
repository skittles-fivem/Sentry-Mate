//! The battery health test (Tesla's Service mode test): the car plugged in to AC drains its pack to a low battery %
//! with its own load (the battery heating, about 6 kW while parked), charges on AC to 100 %, and shows a health % in
//! Service mode. 12 to 48 hours in all. No signal names it (a first capture showed no `BMS_state` TEST or DIAG and no
//! service-mode flag), so it is found from the **pattern** of the car's signals; `BMS_state` TEST or DIAG is still
//! supported as an explicit marker ([`USE_BMS_STATE_MARKER`]), off.
//!
//! A pure state machine over time-ordered samples ([`Detector`]): feed it samples a stretch at a time and read the
//! tests so far, or all at once ([`find`]). It holds no clock and no database. The battery % it uses is the battery
//! controller's own (`soc_bms`, `SOCave292`), else the screen's (the two disagree near empty); power is positive out
//! of the pack.
//!
//! What moves a test on (every threshold is a constant below):
//!
//! 1. **Idle**: a test **starts** when, for [`START_SUSTAIN_MS`] (breaks of up to [`RUN_BREAK_MS`] let be), all of:
//!    the cable is in (charge status not DISCONNECTED); the charge status is CHARGE_COMPLETE while the battery is at
//!    least [`BELOW_LIMIT_PCT`] points under the charge limit (50 % when the limit is not known); the car is actively
//!    heating the battery; the pack gives more than [`MIN_LOAD_KW`]; the car is parked. Its start time is the plug-in
//!    blip when one was seen up to [`BLIP_LEAD_MS`] before the pattern (the charge status CHARGING for no more than
//!    [`BLIP_MAX_MS`], then CHARGE_COMPLETE, at such a low battery %), else the pattern's first second. (Or the first
//!    second `BMS_state` is TEST or DIAG, with the marker on.)
//! 2. **Discharge**: steady load; the lowest battery % is recorded. It goes to Charge when the car says it is charging
//!    for [`CHARGE_START_MS`] with no unplugging between; no floor is needed.
//! 3. **Charge**: energy into the pack is counted. **Done** when the car has stopped charging for
//!    [`COMPLETE_DEBOUNCE_MS`] with the battery at [`DONE_SOC`] or more: the end is the second charging stopped. The
//!    pack's full energy (NFP) is read for [`SETTLE_MS`] more; the last reading is the one after.
//! 4. **Aborted**: unplugged, or the battery controller in DRIVE, or driven, for [`ABORT_DEBOUNCE_MS`]; DC charging;
//!    charging stopped under [`DONE_SOC`] for [`CHARGE_STALL_MS`]; the load gone for [`LOAD_LOST_MS`] (at the floor,
//!    near [`FLOOR_SOC`], for [`FLOOR_WAIT_MS`]). One that ends before [`SHORT_MS`] is not kept: not a test.
//!
//! **Gaps.** Missing samples never end a test. A test is carried across a gap of up to [`GAP_CARRY_MS`]; the phase
//! is derived again from the samples after it (charging again: the charge; charged to full and stopped: done; still
//! loaded: still the discharge), and the clocks that end a phase start again. Energy across a gap is the pack's own
//! energy count's change when both ends have one, else the mean of the two powers. After a longer gap the test is
//! left as it was (ongoing, with its newest second) and a new one may start: it is not called aborted.
//!
//! **False starts.** Preconditioning or a plugged-in drain at the charge limit has its CHARGE_COMPLETE at the limit,
//! not far below it, so it does not match.

use model::{CarId, Gear, HealthDetected, HealthOutcome, HealthPhase, HealthTest, Sample};

/// Whether `BMS_state` TEST or DIAG starts a test by itself. Off: a first capture of a test showed neither.
pub const USE_BMS_STATE_MARKER: bool = false;
/// The `BMS_state` codes that mark a test when [`USE_BMS_STATE_MARKER`] is on: `BMS_TEST` 8 and `BMS_DIAG` 10.
pub const BMS_MARKER_STATES: [u8; 2] = [8, 10];
/// `BMS_state` DRIVE.
pub const BMS_DRIVE: u8 = 1;
/// The `BMS_uiChargeStatus` codes: DISCONNECTED, CHARGING, CHARGE_COMPLETE.
pub const STATUS_DISCONNECTED: u8 = 0;
pub const STATUS_CHARGING: u8 = 3;
pub const STATUS_COMPLETE: u8 = 4;

/// The pack gives more than this while the car is parked and plugged in, kW.
pub const MIN_LOAD_KW: f64 = 3.0;
/// The pattern must last this long before a test starts (ms).
pub const START_SUSTAIN_MS: u64 = 5 * 60_000;
/// A run before the start goes on across seconds that do not fit for this long at most (ms).
pub const RUN_BREAK_MS: u64 = 2 * 60_000;
/// The charge status CHARGE_COMPLETE counts when the battery is at least this many points under the charge limit.
pub const BELOW_LIMIT_PCT: f64 = 10.0;
/// With no charge limit known, the battery % must be under this, %.
pub const NO_LIMIT_SOC: f64 = 50.0;
/// The plug-in blip: charging for no longer than this (ms)...
pub const BLIP_MAX_MS: u64 = 2 * 60_000;
/// ... and seen no longer before the pattern than this (ms).
pub const BLIP_LEAD_MS: u64 = 15 * 60_000;
/// The battery % the test drains to (the battery controller's figure; a guess), %.
pub const FLOOR_SOC: f64 = 10.0;
/// A load that stops at or under this battery % may wait for the charge ([`FLOOR_WAIT_MS`]), %.
pub const NEAR_FLOOR_SOC: f64 = FLOOR_SOC + 5.0;
/// The charge is complete at this battery % or more, %.
pub const DONE_SOC: f64 = 99.0;
/// Samples further apart than this leave a gap (ms).
pub const GAP_MS: u64 = 5 * 60_000;
/// A test is carried across a gap of this length at most (ms).
pub const GAP_CARRY_MS: u64 = 24 * 3_600_000;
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
/// The load gone this long ends the test (ms).
pub const LOAD_LOST_MS: u64 = 30 * 60_000;
/// The load gone this long near the floor with no charging ends the test (ms).
pub const FLOOR_WAIT_MS: u64 = 6 * 60 * 60_000;
/// After the charge is done the pack's full energy is read again for this long (ms).
pub const SETTLE_MS: u64 = 2 * 60 * 60_000;
/// No CAN second for this long and the test is marked as without CAN data (ms).
pub const CAN_SILENT_MS: u64 = 2 * 60_000;
/// A test that is aborted before it has lasted this long was not one (ms).
pub const SHORT_MS: u64 = 20 * 60_000;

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

/// Whether a second has values only the car's CAN gives (the charge status, the battery controller's state, the
/// battery heating): a second from an API or TeslaMate has none.
fn has_can(s: &Sample) -> bool {
    s.extra.bms_charge_status.is_some() || s.extra.bms_state.is_some() || s.extra.battery_heating_active.is_some()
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

/// The battery % the rules use: the battery controller's, else the screen's.
fn soc_of(s: &Sample) -> Option<f64> {
    s.soc_bms.or(s.soc)
}

impl Pt {
    fn of(s: &Sample) -> Pt {
        // (the pack's power, else what the charger gives, turned round: an API's reading while charging)
        let out_kw = s.battery_power_kw.or_else(|| s.charge_power_kw.map(|p| -p));
        Pt { t: s.t_ms, soc: soc_of(s), out_kw, energy: s.energy_remaining_kwh }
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
        (_, Some(STATUS_DISCONNECTED)) => Some(false),
        (Some(p), _) => Some(p),
        (None, Some(1..=5)) => Some(true),
        _ => None,
    }
}

fn moving(s: &Sample) -> bool {
    s.speed_kmh.is_some_and(|v| v.abs() > MOVE_KMH)
        || s.gear.is_some_and(|g| g != Gear::P)
        || s.extra.bms_state == Some(BMS_DRIVE)
}

/// Whether the battery is far enough under the charge limit for a charge that is complete there to be odd.
fn far_below_limit(s: &Sample) -> bool {
    soc_of(s).is_some_and(|soc| far_below(soc, s.extra.charge_limit_pct))
}

fn far_below(soc: f64, limit: Option<f64>) -> bool {
    match limit {
        Some(limit) => soc <= limit - BELOW_LIMIT_PCT,
        None => soc < NO_LIMIT_SOC,
    }
}

/// Whether a second is the pattern of a test: plugged in, the charge complete far under the limit, the battery
/// heating, the pack giving the load, parked.
fn loaded(s: &Sample) -> bool {
    cable(s) == Some(true)
        && s.extra.bms_charge_status == Some(STATUS_COMPLETE)
        && far_below_limit(s)
        && s.extra.battery_heating_active == Some(true)
        && s.battery_power_kw.is_some_and(|k| k > MIN_LOAD_KW)
        && !moving(s)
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
    prev: Option<Pt>,
    dis_kwh: f64,
    dis_known: bool,
    chg_kwh: f64,
    chg_known: bool,
    peak_kw: Option<f64>,
    min_soc: Option<f64>,
    last_soc: Option<f64>,
    low_since: Option<u64>,
    unplug_since: Option<u64>,
    move_since: Option<u64>,
    /// Charging since (discharge phase): the seconds since.
    charging_since: Option<u64>,
    charging_pts: Vec<Pt>,
    /// Not charging since (charge phase).
    idle_since: Option<u64>,
    /// The newest second that had CAN values.
    last_can_ms: u64,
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
                odometer_km: None,
                load_kw: None,
                can_silent_since_ms: None,
                detected_by: by,
            },
            prev: None,
            dis_kwh: 0.0,
            dis_known: false,
            chg_kwh: 0.0,
            chg_known: false,
            peak_kw: None,
            min_soc: soc_start,
            last_soc: soc_start,
            low_since: None,
            unplug_since: None,
            move_since: None,
            charging_since: None,
            charging_pts: Vec::new(),
            idle_since: None,
            last_can_ms: start_ms,
        }
    }

    fn note_soc(&mut self, soc: Option<f64>) {
        if let Some(x) = soc {
            self.last_soc = Some(x);
            self.min_soc = Some(self.min_soc.map_or(x, |m| m.min(x)));
        }
    }

    /// The last second the pack gave the load (the discharge's end when the load stops).
    fn note_load(&mut self, p: &Pt) {
        if p.out_kw.is_some_and(|k| k > MIN_LOAD_KW) {
            self.test.discharge_end_ms = Some(p.t);
        }
    }

    /// A second of the discharge.
    fn take_discharge(&mut self, p: Pt) {
        // (energy that went into the pack across a gap was not a discharge: the car was charged while not heard)
        let across_gap = |a: &Pt| p.t.saturating_sub(a.t) > GAP_MS;
        if let Some(e) = self.prev.as_ref().and_then(|a| out_between(a, &p).filter(|e| *e >= 0.0 || !across_gap(a))) {
            self.dis_kwh += e;
            self.dis_known = true;
        }
        if let Some(k) = p.out_kw {
            self.peak_kw = Some(self.peak_kw.map_or(k, |m| m.max(k)));
        }
        self.note_load(&p);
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
}

#[derive(Debug, Clone)]
enum State {
    Idle(Option<Run>),
    Active(Box<Active>),
    /// Done: the pack's full energy is read for [`SETTLE_MS`] more.
    Settle(Box<Active>),
}

/// The plug-in blip: when the charge status was CHARGING for a short while and then CHARGE_COMPLETE.
#[derive(Debug, Clone, Copy)]
struct Blip {
    start_ms: u64,
    soc: Option<f64>,
    nfp: Option<f64>,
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
    /// The charge status CHARGING since (and the battery % then).
    charging: Option<(u64, Option<f64>, Option<f64>)>,
    blip: Option<Blip>,
    /// The highest battery % since the charge status last was not CHARGE_COMPLETE.
    stretch_max: Option<f64>,
}

impl Detector {
    pub fn new(car: CarId, rules: Rules) -> Detector {
        Detector {
            car,
            rules,
            state: State::Idle(None),
            finished: Vec::new(),
            prev_t: None,
            last_nfp: None,
            charging: None,
            blip: None,
            stretch_max: None,
        }
    }

    /// The next second. Seconds not after the last one fed are left out.
    pub fn feed(&mut self, s: &Sample) {
        let t = s.t_ms;
        if self.prev_t.is_some_and(|p| t <= p) {
            return;
        }
        let gap = self.prev_t.is_some_and(|p| t - p > GAP_MS);
        let lost = self.prev_t.is_some_and(|p| t - p > GAP_CARRY_MS);
        let nfp_now = s.extra.full_pack_kwh;
        self.note_blip(s);
        match s.extra.bms_charge_status {
            Some(STATUS_COMPLETE) => {
                self.stretch_max = soc_of(s).map(|x| self.stretch_max.map_or(x, |m| m.max(x))).or(self.stretch_max)
            }
            Some(_) => self.stretch_max = None,
            None => {}
        }
        let mut state = std::mem::replace(&mut self.state, State::Idle(None));
        if lost {
            // too long without data to say what happened: the test is left as it was, not called aborted
            state = match state {
                State::Active(a) | State::Settle(a) => {
                    self.finished.push(a.snapshot());
                    State::Idle(None)
                }
                other => other,
            };
        }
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

    /// Looks for the plug-in blip: CHARGING, then CHARGE_COMPLETE, within [`BLIP_MAX_MS`], far under the limit.
    fn note_blip(&mut self, s: &Sample) {
        let t = s.t_ms;
        match s.extra.bms_charge_status {
            Some(STATUS_CHARGING) => {
                if self.charging.is_none() {
                    self.charging = Some((t, soc_of(s), self.last_nfp.or(s.extra.full_pack_kwh)));
                }
            }
            Some(STATUS_COMPLETE) => {
                if let Some((since, soc, nfp)) = self.charging.take()
                    && t - since <= BLIP_MAX_MS
                    && far_below_limit(s)
                {
                    self.blip = Some(Blip { start_ms: since, soc, nfp });
                }
            }
            Some(_) => self.charging = None,
            None => {}
        }
    }

    /// The tests so far: the finished ones, and the one going on. Oldest first.
    pub fn tests(&self) -> Vec<HealthTest> {
        let mut out: Vec<HealthTest> = self.finished.iter().filter(|t| self.kept(t)).cloned().collect();
        match &self.state {
            State::Active(a) | State::Settle(a) => out.push(a.snapshot()),
            State::Idle(_) => {}
        }
        out
    }

    /// Aborted tests that did not last [`SHORT_MS`] were not tests.
    fn kept(&self, t: &HealthTest) -> bool {
        t.outcome != HealthOutcome::Aborted
            || t.detected_by == HealthDetected::BmsState
            || t.end_ms.unwrap_or(t.last_ms).saturating_sub(t.start_ms) >= SHORT_MS
    }

    /// Whether more samples could change what [`Detector::tests`] says: a test is going on or settling, or a load that
    /// may become a test has started.
    pub fn is_open(&self) -> bool {
        !matches!(self.state, State::Idle(None))
    }

    /// The test going on (or settling after it was done).
    pub fn current(&self) -> Option<HealthTest> {
        match &self.state {
            State::Active(a) | State::Settle(a) => Some(a.snapshot()),
            State::Idle(_) => None,
        }
    }

    fn idle(&mut self, run: Option<Run>, s: &Sample, gap: bool) -> State {
        let t = s.t_ms;
        let p = Pt::of(s);
        if self.rules.bms_marker && marker(s) {
            let mut a =
                Active::new(self.car, t, HealthDetected::BmsState, soc_of(s), self.last_nfp.or(s.extra.full_pack_kwh));
            a.take_discharge(p);
            a.test.last_ms = t;
            a.test.odometer_km = s.odometer_km;
            a.test.load_kw = s.battery_power_kw;
            return State::Active(Box::new(a));
        }
        let mut run = run.filter(|_| !gap);
        // (a charge complete at the limit that then drains has not got far below it by drifting: it is not the pattern)
        let started_low = self.stretch_max.is_none_or(|m| far_below(m, s.extra.charge_limit_pct));
        if loaded(s) && (started_low || run.is_some()) {
            let r = run.get_or_insert_with(|| Run {
                start_ms: t,
                soc_start: soc_of(s),
                nfp_before: self.last_nfp,
                pts: Vec::new(),
                break_since: None,
            });
            r.pts.push(p);
            r.break_since = None;
            r.soc_start = r.soc_start.or(soc_of(s));
            if let Some(r) = run.take_if(|r| t - r.start_ms >= START_SUSTAIN_MS) {
                // the start is the plug-in blip, when it was just before the pattern
                let blip =
                    self.blip.take().filter(|b| b.start_ms < r.start_ms && r.start_ms - b.start_ms <= BLIP_LEAD_MS);
                let (start, soc, nfp) = match blip {
                    Some(b) => (b.start_ms, b.soc.or(r.soc_start), b.nfp.or(r.nfp_before)),
                    None => (r.start_ms, r.soc_start, r.nfp_before),
                };
                let mut a = Active::new(self.car, start, HealthDetected::Pattern, soc, nfp);
                for q in r.pts {
                    a.take_discharge(q);
                }
                a.test.last_ms = t;
                a.test.odometer_km = s.odometer_km;
                a.test.load_kw = s.battery_power_kw;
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
        a.test.odometer_km = s.odometer_km.or(a.test.odometer_km);
        a.test.load_kw = s.battery_power_kw;
        if has_can(s) {
            a.last_can_ms = t;
            a.test.can_silent_since_ms = None;
        } else if t.saturating_sub(a.last_can_ms) > CAN_SILENT_MS {
            a.test.can_silent_since_ms = Some(a.last_can_ms);
        }
        if a.test.nfp_before_kwh.is_none() {
            a.test.nfp_before_kwh = s.extra.full_pack_kwh;
        }
        if gap {
            // what the clocks of a phase counted is not known across it
            a.low_since = None;
            a.idle_since = None;
            a.unplug_since = None;
            a.move_since = None;
            for q in std::mem::take(&mut a.charging_pts) {
                a.take_discharge(q);
            }
            a.charging_since = None;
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
        // the discharge. Charged to full while the car was not heard: the charge is over
        // (the battery % before the gap is the discharge's, so it is the one after it that says it was charged)
        if gap && s.charging != Some(true) && soc_of(s).is_some_and(|x| x >= DONE_SOC) {
            a.take_charge(p);
            return self.done(a, s, t);
        }
        if s.charging == Some(true) {
            let since = *a.charging_since.get_or_insert(t);
            a.charging_pts.push(p);
            if t - since >= CHARGE_START_MS {
                a.test.charge_start_ms = Some(since);
                a.test.discharge_end_ms =
                    Some(a.test.discharge_end_ms.unwrap_or(since).min(since).max(a.test.start_ms));
                a.test.phase = HealthPhase::Charge;
                a.prev = None;
                a.low_since = None;
                a.idle_since = None;
                for q in std::mem::take(&mut a.charging_pts) {
                    a.take_charge(q);
                }
            }
            return State::Active(a);
        }
        for q in std::mem::take(&mut a.charging_pts) {
            a.take_discharge(q);
        }
        a.charging_since = None;
        a.take_discharge(p);
        // (a second without CAN says nothing of the load: an API reads no pack power while parked)
        if let Some(k) = p.out_kw.filter(|_| has_can(s)) {
            if k <= MIN_LOAD_KW {
                let since = *a.low_since.get_or_insert(t);
                let near_floor = a.last_soc.is_some_and(|x| x <= NEAR_FLOOR_SOC);
                let (limit, why) =
                    if near_floor { (FLOOR_WAIT_MS, "no_charge_after_floor") } else { (LOAD_LOST_MS, "load_stopped") };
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
                    return self.done(a, s, since);
                }
                if !full && t - since >= CHARGE_STALL_MS {
                    return self.abort(a, "charge_stopped_below_full", since);
                }
            }
            None => {}
        }
        State::Active(a)
    }

    /// The charge is complete (it ended at `at`).
    fn done(&mut self, mut a: Box<Active>, s: &Sample, at: u64) -> State {
        a.test.end_ms = Some(at);
        a.test.phase = HealthPhase::Done;
        a.test.outcome = HealthOutcome::Done;
        a.test.nfp_after_kwh = s.extra.full_pack_kwh.or(self.last_nfp);
        State::Settle(a)
    }

    fn settle(&mut self, mut a: Box<Active>, s: &Sample) -> State {
        let t = s.t_ms;
        a.test.last_ms = t;
        a.test.load_kw = s.battery_power_kw;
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

    /// The test ends here without having run through (not for want of data).
    fn abort(&mut self, a: Box<Active>, why: &str, at: u64) -> State {
        let mut t = a.snapshot();
        t.phase = HealthPhase::Aborted;
        t.outcome = HealthOutcome::Aborted;
        t.abort_reason = Some(why.to_string());
        t.end_ms = Some(at);
        self.finished.push(t);
        State::Idle(None)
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
    const MIN: u64 = 60_000;

    /// Made-up scenes of a car on a charger (the numbers are made up, not any car's).
    struct Scene {
        t: u64,
        energy: f64,
        nfp: f64,
        limit: f64,
        out: Vec<Sample>,
    }

    impl Scene {
        fn new(soc: f64) -> Scene {
            Scene { t: T0, energy: soc * 0.75, nfp: NFP, limit: 90.0, out: Vec::new() }
        }

        fn soc(&self) -> f64 {
            (self.energy / 0.75).clamp(0.0, 100.0)
        }

        /// A second with the car's CAN values: `status` the charge status code, the pack giving `kw`.
        fn can(&mut self, kw: f64, status: u8, heating: bool, plugged: bool, bms_state: u8) {
            self.energy -= kw * STEP as f64 / 3_600_000.0;
            let charging = status == STATUS_CHARGING;
            self.out.push(Sample {
                t_ms: self.t,
                // the screen's figure reads differently from the battery controller's near empty
                soc: Some((self.soc() - 4.0).max(0.0).round()),
                soc_bms: Some(self.soc()),
                energy_remaining_kwh: Some(self.energy),
                battery_power_kw: Some(kw),
                charging: Some(charging),
                charge_kind: charging.then_some(ChargeKind::Ac),
                gear: Some(Gear::P),
                speed_kmh: Some(0.0),
                odometer_km: Some(12_000.0),
                extra: SampleExtra {
                    plugged_in: Some(plugged),
                    full_pack_kwh: Some(self.nfp),
                    bms_charge_status: Some(status),
                    bms_state: Some(bms_state),
                    battery_heating_active: Some(heating),
                    charge_limit_pct: Some(self.limit),
                    ..SampleExtra::default()
                },
                ..Sample::default()
            });
            self.t += STEP;
        }

        /// A second from an API: the battery %, whether charging, the charger's power; no CAN values.
        fn api(&mut self, kw: f64, charging: bool) {
            self.energy -= kw * 60.0 / 3600.0;
            self.out.push(Sample {
                t_ms: self.t,
                soc: Some(self.soc().round()),
                charging: Some(charging),
                charge_power_kw: charging.then_some(-kw),
                extra: SampleExtra { plugged_in: Some(true), ..SampleExtra::default() },
                ..Sample::default()
            });
            self.t += MIN;
        }

        /// `m` minutes of the charge complete (status 4), plugged in, the pack giving `kw`.
        fn complete(&mut self, m: u64, kw: f64, heating: bool) {
            for _ in 0..m * 6 {
                self.can(kw, STATUS_COMPLETE, heating, true, 2);
            }
        }

        /// The plug-in: the charge status for a few seconds CHARGING, then CHARGE_COMPLETE.
        fn plug_in(&mut self) {
            for _ in 0..3 {
                self.can(-0.5, 1, false, true, 2);
            }
            for _ in 0..2 {
                self.can(-9.0, STATUS_CHARGING, false, true, 3);
            }
        }

        fn drain_to(&mut self, soc: f64, kw: f64) {
            while self.soc() > soc {
                self.can(kw, STATUS_COMPLETE, true, true, 2);
            }
        }

        fn charge_to(&mut self, soc: f64, kw: f64) {
            while self.soc() < soc {
                self.can(-kw, STATUS_CHARGING, false, true, 3);
            }
        }

        /// The charge is done: complete at full, the full pack energy as it reads after.
        fn finish_charge(&mut self, nfp: f64) {
            self.nfp = nfp;
            self.complete(30, 0.1, false);
        }
    }

    fn rules() -> Rules {
        Rules { bms_marker: false }
    }

    #[test]
    fn the_real_shape_a_blip_a_drain_a_gap_then_the_charge_to_full() {
        let mut s = Scene::new(60.0);
        s.complete(20, 0.05, false);
        s.t += 0;
        let blip = s.t + 3 * STEP;
        s.plug_in();
        s.complete(1, 0.2, false);
        for _ in 0..40 * 6 {
            s.can(6.3, STATUS_COMPLETE, true, true, 2); // SUPPORT, heating, 6.3 kW
        }
        let before_gap = s.out.len();
        s.t += 3 * 3_600_000; // the bridge not heard for three hours; the car kept draining
        s.energy -= 3.0 * 6.3;
        s.drain_to(10.0, 6.3);
        s.charge_to(99.5, 10.0);
        s.finish_charge(NFP - 1.4);
        let tests = find(5, &s.out, rules());
        assert_eq!(tests.len(), 1, "{tests:?}");
        let t = &tests[0];
        assert_eq!((t.phase, t.outcome), (HealthPhase::Done, HealthOutcome::Done), "{t:?}");
        assert_eq!(t.start_ms, blip, "the plug-in blip");
        assert_eq!(t.detected_by, HealthDetected::Pattern);
        assert!(t.soc_start.unwrap() > 55.0, "{t:?}");
        assert!(t.soc_floor.unwrap() <= 10.0 && t.soc_floor.unwrap() > 9.0, "{t:?}");
        assert!(t.soc_end.unwrap() >= 99.0);
        assert!(t.charge_start_ms.unwrap() > t.start_ms && t.end_ms.unwrap() > t.charge_start_ms.unwrap());
        assert_eq!((t.nfp_before_kwh, t.nfp_after_kwh), (Some(NFP), Some(NFP - 1.4)));
        // 50 % of 0.75 kWh each out: the gap's energy is the pack's own count of it, not left out
        let out = t.discharged_kwh.unwrap();
        assert!((out - 37.5).abs() < 1.0, "{out}");
        assert!((t.charged_kwh.unwrap() - 0.75 * 89.5).abs() < 2.0, "{:?}", t.charged_kwh);
        assert!((t.peak_load_kw.unwrap() - 6.3).abs() < 1e-9);
        assert_eq!(t.abort_reason, None);
        // before the gap it was already a test going on
        let early = find(5, &s.out[..before_gap], rules());
        assert_eq!((early[0].outcome, early[0].phase), (HealthOutcome::Ongoing, HealthPhase::Discharge));
        assert_eq!(early[0].start_ms, blip);
    }

    #[test]
    fn without_the_blip_the_start_is_the_first_second_of_the_pattern() {
        let mut s = Scene::new(60.0);
        s.complete(20, 0.05, false);
        let at = s.t;
        s.drain_to(40.0, 6.0);
        let t = &find(1, &s.out, rules())[0];
        assert_eq!(t.start_ms, at);
        assert_eq!(t.outcome, HealthOutcome::Ongoing);
    }

    #[test]
    fn preconditioning_at_the_charge_limit_is_not_a_test() {
        // plugged in, charge complete AT the limit (88 of 90), the battery heating, 6 kW, for two hours
        let mut s = Scene::new(88.0);
        s.complete(120, 6.0, true);
        assert!(find(1, &s.out, rules()).is_empty());
        // far below the limit but nothing heating the battery: not either
        let mut s = Scene::new(40.0);
        s.complete(120, 6.0, false);
        assert!(find(1, &s.out, rules()).is_empty());
        // heating, far below the limit, but under 3 kW
        let mut s = Scene::new(40.0);
        s.complete(120, 2.0, true);
        assert!(find(1, &s.out, rules()).is_empty());
    }

    #[test]
    fn unplugging_during_the_discharge_aborts_it() {
        let mut s = Scene::new(60.0);
        s.complete(2, 0.1, false);
        s.drain_to(40.0, 6.0);
        for _ in 0..12 {
            s.can(0.0, 0, false, false, 2); // DISCONNECTED
        }
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!((tests[0].outcome, tests[0].phase), (HealthOutcome::Aborted, HealthPhase::Aborted));
        assert_eq!(tests[0].abort_reason.as_deref(), Some("unplugged"));
        // one that was no test for long is dropped
        let mut s = Scene::new(60.0);
        s.complete(6, 6.0, true);
        for _ in 0..12 {
            s.can(0.0, 0, false, false, 2);
        }
        assert!(find(1, &s.out, rules()).is_empty(), "a few minutes: not a test");
    }

    #[test]
    fn the_battery_controller_in_drive_during_the_charge_aborts_it() {
        let mut s = Scene::new(60.0);
        s.complete(2, 0.1, false);
        s.drain_to(12.0, 6.0);
        s.charge_to(40.0, 10.0);
        for _ in 0..12 {
            s.can(20.0, STATUS_COMPLETE, false, true, BMS_DRIVE);
        }
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0].abort_reason.as_deref(), Some("driven"));
        assert!(tests[0].charge_start_ms.is_some(), "it was in the charge phase");
    }

    #[test]
    fn a_charge_that_stops_below_full_is_aborted() {
        let mut s = Scene::new(60.0);
        s.complete(2, 0.1, false);
        s.drain_to(12.0, 6.0);
        s.charge_to(80.0, 10.0);
        s.complete(40, 0.0, false);
        let tests = find(1, &s.out, rules());
        assert_eq!(tests[0].abort_reason.as_deref(), Some("charge_stopped_below_full"));
        assert!(tests[0].charged_kwh.is_some());
    }

    #[test]
    fn a_charge_goes_on_to_the_charge_phase_with_no_floor_needed() {
        let mut s = Scene::new(60.0);
        s.complete(2, 0.1, false);
        s.drain_to(35.0, 6.0); // the car may stop wherever
        s.charge_to(99.5, 10.0);
        s.finish_charge(NFP - 0.5);
        let t = &find(1, &s.out, rules())[0];
        assert_eq!(t.outcome, HealthOutcome::Done);
        assert!(t.soc_floor.unwrap() > 30.0);
    }

    #[test]
    fn the_can_going_silent_the_api_carries_the_test_to_the_charge_and_the_done() {
        let mut s = Scene::new(60.0);
        s.complete(2, 0.1, false);
        s.drain_to(30.0, 6.3);
        let last_can = s.t - STEP;
        // the bridge loses power: the Tesla API's readings every minute, the battery % falling to the floor
        while s.soc() > 12.0 {
            s.api(6.3, false);
        }
        let mid = find(1, &s.out, rules());
        assert_eq!((mid[0].outcome, mid[0].phase), (HealthOutcome::Ongoing, HealthPhase::Discharge), "{mid:?}");
        assert_eq!(mid[0].can_silent_since_ms, Some(last_can), "the time of the last CAN second");
        // charging starts, as the API says (a few minutes with no CAN)
        for _ in 0..4 {
            s.api(-10.0, true);
        }
        let mid = find(1, &s.out, rules());
        assert_eq!(mid[0].phase, HealthPhase::Charge, "{:?}", mid[0]);
        // the bridge is back, charging goes on to full
        s.charge_to(99.5, 10.0);
        s.finish_charge(NFP - 0.8);
        let t = &find(1, &s.out, rules())[0];
        assert_eq!((t.outcome, t.phase), (HealthOutcome::Done, HealthPhase::Done), "{t:?}");
        assert_eq!(t.can_silent_since_ms, None, "CAN is current again");
        assert!(t.soc_floor.unwrap() <= 12.0);
        assert_eq!(t.abort_reason, None);
    }

    #[test]
    fn an_api_alone_never_starts_a_test_and_its_zero_power_does_not_end_one() {
        // API seconds only: no charge status, no heating: nothing starts
        let mut s = Scene::new(60.0);
        for _ in 0..300 {
            s.api(6.3, false);
        }
        assert!(find(1, &s.out, rules()).is_empty());
        // a test going on, the API reading no power for two hours (it reads none while parked): not a lost load
        let mut s = Scene::new(70.0);
        s.complete(2, 0.1, false);
        s.drain_to(60.0, 6.3);
        for _ in 0..120 {
            s.out.push(Sample { t_ms: s.t, soc: Some(55.0), battery_power_kw: Some(0.0), ..Sample::default() });
            s.t += MIN;
        }
        let t = &find(1, &s.out, rules())[0];
        assert_eq!(t.outcome, HealthOutcome::Ongoing, "{t:?}");
        assert_eq!(t.abort_reason, None);
    }

    #[test]
    fn a_gap_longer_than_a_day_leaves_the_test_as_it_was_never_aborted() {
        let mut s = Scene::new(60.0);
        s.complete(2, 0.1, false);
        s.drain_to(40.0, 6.0);
        s.t += GAP_CARRY_MS + 3_600_000;
        s.complete(10, 0.1, false); // the car, plugged in at rest, much later
        let tests = find(1, &s.out, rules());
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!((tests[0].outcome, tests[0].abort_reason.clone()), (HealthOutcome::Ongoing, None));
        assert!(tests[0].last_ms < s.t - GAP_CARRY_MS);
    }

    #[test]
    fn the_bms_state_marker_starts_a_test_only_when_it_is_switched_on() {
        let mut s = Scene::new(60.0);
        for _ in 0..30 {
            s.can(0.1, STATUS_COMPLETE, false, true, 8); // BMS_TEST
        }
        s.drain_to(30.0, 6.0);
        let on = find(1, &s.out, Rules { bms_marker: true });
        assert_eq!(on.len(), 1, "{on:?}");
        assert_eq!((on[0].detected_by, on[0].start_ms), (HealthDetected::BmsState, T0));
        assert!(
            find(1, &s.out, rules()).is_empty() || find(1, &s.out, rules())[0].detected_by == HealthDetected::Pattern
        );
    }

    #[test]
    fn feeding_in_pieces_gives_what_feeding_at_once_gives() {
        let mut s = Scene::new(60.0);
        s.complete(20, 0.05, false);
        s.plug_in();
        s.complete(1, 0.2, false);
        s.drain_to(10.0, 6.3);
        s.charge_to(99.5, 10.0);
        s.finish_charge(NFP - 0.9);
        let once = find(3, &s.out, rules());
        let mut d = Detector::new(3, rules());
        for chunk in s.out.chunks(777) {
            for x in chunk {
                d.feed(x);
            }
            let _ = d.tests();
        }
        assert_eq!(d.tests(), once);
        assert_eq!(once[0].outcome, HealthOutcome::Done);
    }

    #[test]
    fn a_charge_that_finishes_while_the_can_is_silent_is_done_with_no_negative_discharge() {
        let mut s = Scene::new(60.0);
        s.complete(20, 0.05, false);
        s.plug_in();
        s.complete(1, 0.2, false);
        s.drain_to(40.0, 6.3);
        let before = s.out.len();
        s.t += 10 * 3_600_000; // the bridge not heard; the car drained on, charged, and stopped at full
        s.energy = 100.0 * 0.75;
        s.nfp = NFP - 1.1;
        s.complete(30, 0.1, false);
        let tests = find(5, &s.out, rules());
        assert_eq!(tests.len(), 1, "{tests:?}");
        let t = &tests[0];
        assert_eq!(
            (t.phase, t.outcome, t.abort_reason.clone()),
            (HealthPhase::Done, HealthOutcome::Done, None),
            "{t:?}"
        );
        assert_eq!(t.nfp_after_kwh, Some(NFP - 1.1));
        assert!(t.end_ms.unwrap() >= s.out[before].t_ms);
        // only what was drained before the gap (20 points of 0.75 kWh), never the gap's gain taken off it
        let out = t.discharged_kwh.unwrap();
        assert!((out - 15.0).abs() < 1.5, "{out}");
        assert!(t.charged_kwh.is_none_or(|c| c > 0.0 && c < 80.0), "{:?}", t.charged_kwh);
    }

    #[test]
    fn energy_into_the_pack_across_a_gap_is_not_taken_off_the_discharge() {
        let mut s = Scene::new(60.0);
        s.complete(20, 0.05, false);
        s.drain_to(40.0, 6.3);
        s.t += 2 * 3_600_000;
        s.energy = 80.0 * 0.75; // charged in the gap, not to full, and the load again
        for _ in 0..30 {
            s.can(6.3, STATUS_COMPLETE, true, true, 2);
        }
        let t = &find(5, &s.out, rules())[0];
        let out = t.discharged_kwh.unwrap();
        assert!(out > 14.0 && out < 20.0, "{out}");
    }
}
