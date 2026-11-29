//! The battery health test: Tesla's Service mode test that drains the pack with the car plugged in (the climate
//! heaters and fans as the load), charges it on AC to 100 % and then shows a health percentage. The timeline finds
//! tests from the stored samples (the `timeline` crate's `health_test`); this is what it finds.

use crate::CarId;
use serde::{Deserialize, Serialize};

/// Where a test is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthPhase {
    /// The pack is being drained by the car's own load.
    Discharge,
    /// Charging on AC from the floor to full.
    Charge,
    /// Charged to full: the test ran through (the pack's full energy afterwards is still read for a while).
    Done,
    /// It stopped before the end ([`HealthTest::abort_reason`]).
    Aborted,
}

/// How a test went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthOutcome {
    Ongoing,
    Done,
    Aborted,
}

/// What told that a test was going on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthDetected {
    /// The pattern of the car's power while plugged in (the working rule).
    Pattern,
    /// The battery controller's state said TEST or DIAG (only where that is switched on: not confirmed).
    BmsState,
}

impl HealthDetected {
    pub fn word(self) -> &'static str {
        match self {
            HealthDetected::Pattern => "pattern",
            HealthDetected::BmsState => "bms_state",
        }
    }
}

/// One battery health test, worked out from the car's samples.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthTest {
    /// Made from the car and the start, as a drive's id is.
    pub id: u64,
    pub car: CarId,
    pub start_ms: u64,
    /// When the load stopped or the charge took over, once it has.
    pub discharge_end_ms: Option<u64>,
    pub charge_start_ms: Option<u64>,
    /// When it ended (done or aborted); none while it goes on.
    pub end_ms: Option<u64>,
    /// The newest second worked on.
    pub last_ms: u64,
    pub phase: HealthPhase,
    pub outcome: HealthOutcome,
    /// Why it stopped, as a word (`unplugged`, `driven`, `charged_before_floor`, ...).
    pub abort_reason: Option<String>,
    pub soc_start: Option<f64>,
    /// The lowest battery % it reached.
    pub soc_floor: Option<f64>,
    pub soc_end: Option<f64>,
    /// The nominal full pack energy before the test and after it, kWh.
    pub nfp_before_kwh: Option<f64>,
    pub nfp_after_kwh: Option<f64>,
    /// Energy out of the pack while it was drained, and into it while charging, kWh.
    pub discharged_kwh: Option<f64>,
    pub charged_kwh: Option<f64>,
    pub peak_load_kw: Option<f64>,
    pub mean_load_kw: Option<f64>,
    /// The odometer at its newest second, km (the car stands still through a test).
    #[serde(default)]
    pub odometer_km: Option<f64>,
    /// What the pack gave at the newest second, kW (positive out of it).
    #[serde(default)]
    pub load_kw: Option<f64>,
    /// While the car's CAN data is not current (the bridge lost power: the car cuts accessory power at a low charge,
    /// and the Tesla API or TeslaMate carry the test on): the time of the last CAN second, else null.
    #[serde(default)]
    pub can_silent_since_ms: Option<u64>,
    pub detected_by: HealthDetected,
}
