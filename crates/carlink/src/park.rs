//! The Park gate of E.2, as one pure function both sides run on the same inputs.
//!
//! The caller supplies the reads; this decides. The caller's own duties (E.2): wake first when `wake(verb, args)`
//! says so, then read; the BCS read is at most 2 s old; the GVD.Drive read started after `accepted` was sent; the
//! gate's read finished at most 2 s before each BLE send, and the gate runs again before every retry.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::registry::{self, Verb, Wake};

/// The BCS (`body_controller_state`) read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bcs {
    /// `vehicleSleepStatus = ASLEEP`.
    pub asleep: bool,
    /// `user_present`; `None` when the read did not say.
    #[serde(default)]
    pub user_present: Option<bool>,
    /// The lock state; `None` when the read did not say.
    #[serde(default)]
    pub locked: Option<bool>,
}

/// The GVD.Drive read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Drive {
    /// `shift_state` as the car names it (`P`, `R`, `N`, `D`, `SNA`, `Invalid`), `None` when absent.
    #[serde(default)]
    pub shift_state: Option<String>,
    /// The speed the gate reads (E.2): `max(|speed|, |speed_float|)` over the GVD.Drive fields present (102, 106),
    /// unrounded; `None` only when both are absent. Only exactly 0 is still; NaN or infinity is moving.
    #[serde(default)]
    pub speed: Option<f64>,
}

/// A read: not taken, failed, or its value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "read")]
pub enum Read<T> {
    NotTaken,
    Failed,
    Ok { value: T },
}

/// The gate's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// `wake`, a system verb or a Pi-only case: no gate, no read needed.
    Exempt,
    /// Step 1: the car is asleep and the verb does not wake; it stays VCSEC-only.
    PassAsleep,
    /// Step 2: GVD shows P, or an unknown gear at standstill with nobody in the car.
    Pass,
    /// Refused with this code (`not_in_park`, `gear_unknown`, or `precondition` for remote start).
    Refuse(&'static str),
}

impl Gate {
    pub fn word(self) -> &'static str {
        match self {
            Gate::Exempt => "exempt",
            Gate::PassAsleep => "pass_asleep",
            Gate::Pass => "pass",
            Gate::Refuse(code) => code,
        }
    }
}

/// E.2 for one verb and its reads. `remote-start` also needs BCS `locked = true` and `user_present = false`
/// once the gate passes (else `precondition`).
pub fn gate(verb: &Verb, args: &Map<String, Value>, bcs: &Read<Bcs>, drive: &Read<Drive>) -> Gate {
    if registry::park_exempt(verb, args) {
        return Gate::Exempt;
    }
    // step 1: BCS; a missing or failed BCS read is a failed gate read (step 3)
    let Read::Ok { value: bcs } = bcs else { return Gate::Refuse("gear_unknown") };
    let w = registry::wake(verb, args);
    // (media verbs never wake and are refused while the car sleeps)
    if bcs.asleep && w == Wake::NoneRefusedIfAsleep {
        return Gate::Refuse("precondition");
    }
    // (`sentry-off` and `warmup-test-stop` never wake either: asleep, the Pi answers `done`/`already` with nothing
    // sent)
    let passed = if bcs.asleep && matches!(w, Wake::None | Wake::NoneAlreadyIfAsleep) {
        Gate::PassAsleep
    } else {
        // step 2: GVD.Drive
        let Read::Ok { value: d } = drive else { return Gate::Refuse("gear_unknown") };
        match d.shift_state.as_deref() {
            Some("P") => Gate::Pass,
            Some("R" | "N" | "D") => return Gate::Refuse("not_in_park"),
            // SNA, Invalid, absent (and any other value): only at standstill with nobody in the car
            _ => {
                let still = d.speed.is_none_or(|s| s == 0.0);
                if still && bcs.user_present == Some(false) {
                    Gate::Pass
                } else {
                    return Gate::Refuse("gear_unknown");
                }
            }
        }
    };
    if verb.name == "remote-start" && (bcs.locked != Some(true) || bcs.user_present != Some(false)) {
        return Gate::Refuse("precondition");
    }
    passed
}

/// What a stop of heating the Pi itself started does (E.2 "stop rule").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeatStop {
    /// Send the stop.
    Send,
    /// Send nothing; the Pi records the heating as no longer its own.
    Release,
    /// Nothing is known of the gear: send nothing, keep the heating on record, and try the stop again in 60 s.
    Retry,
    /// The same once the heating is past its 2-hour cap: send nothing and end it as an error ("could not confirm the
    /// heating stopped, check the car").
    GiveUp,
    /// BCS says asleep: send nothing (and never wake); a sleeping car is not heating, so the Pi records the heating
    /// as ended.
    Nothing,
}

impl HeatStop {
    pub fn word(self) -> &'static str {
        match self {
            HeatStop::Send => "send",
            HeatStop::Release => "release",
            HeatStop::Retry => "retry",
            HeatStop::GiveUp => "give_up",
            HeatStop::Nothing => "nothing",
        }
    }
}

/// E.2's stop rule for heating the Pi started, on reads the caller took for this stop (each finished at most 2000 ms
/// before the send; the stop itself is not gated and never wakes the car). BCS asleep: there is nothing to stop,
/// whatever the method. Otherwise `manual` (battery preconditioning only) is always stopped, a failed BCS read
/// included, and `climate` and `max` (cabin climate, defrost) are stopped only when GVD.Drive positively shows `P`.
/// A good GVD.Drive read of anything else (R/N/D, `SNA`, `Invalid`, an absent gear) counts as out of P and releases
/// them with nothing sent, because switching off climate or defrost in a moving car could surprise the driver and
/// reduce visibility. A read that failed or was not taken says nothing of the car: the stop is tried again, until the
/// heating is `past_cap` (its 2 hours from the real start are over).
pub fn heat_stop(how: &str, bcs: &Read<Bcs>, drive: &Read<Drive>, past_cap: bool) -> HeatStop {
    if matches!(bcs, Read::Ok { value } if value.asleep) {
        return HeatStop::Nothing;
    }
    match drive {
        _ if how == "manual" => HeatStop::Send,
        Read::Ok { value } if value.shift_state.as_deref() == Some("P") => HeatStop::Send,
        Read::Ok { .. } => HeatStop::Release,
        _ if past_cap => HeatStop::GiveUp,
        _ => HeatStop::Retry,
    }
}

/// Whether the reads may be used for a send (E.2 "Freshness at send"). Every time here is on the Pi's **monotonic**
/// clock (`CLOCK_BOOTTIME`, ms), never the wall clock, which can step (a first NTP sync, a step from the car's
/// clock) and would make a stale read look fresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// Both reads may be used.
    Fresh,
    /// The BCS read finished more than 2000 ms before the send: take it again.
    NeedBcs,
    /// The GVD.Drive read did not start after `accepted` was sent, or finished more than 2000 ms before the send:
    /// take it again.
    NeedDrive,
}

impl Fresh {
    pub fn word(self) -> &'static str {
        match self {
            Fresh::Fresh => "ok",
            Fresh::NeedBcs => "need_bcs",
            Fresh::NeedDrive => "need_drive",
        }
    }
}

/// The freshness rule of E.2. All inputs are on the Pi's monotonic clock (see [`Fresh`]). Each read used finished at
/// most 2000 ms before the send (exactly 2000 passes), and the GVD.Drive read started strictly after `accepted_ms`
/// (taken when the `accepted` publish call returned). `drive` is `None` when the gate needs no GVD.Drive read
/// (step 1). A stale or too-early read is taken again, never used.
pub fn reads_fresh(accepted_ms: u64, send_ms: u64, bcs_finished_ms: u64, drive: Option<(u64, u64)>) -> Fresh {
    let fresh = |finished: u64| finished.saturating_add(2000) >= send_ms;
    if !fresh(bcs_finished_ms) {
        return Fresh::NeedBcs;
    }
    match drive {
        Some((started, finished)) if started <= accepted_ms || !fresh(finished) => Fresh::NeedDrive,
        _ => Fresh::Fresh,
    }
}
