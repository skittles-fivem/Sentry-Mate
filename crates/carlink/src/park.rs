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
    /// `speed`, `None` when absent.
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
    let passed = if bcs.asleep && w == Wake::None {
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
