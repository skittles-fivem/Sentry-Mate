//! The verb registry of E.3 as data: every verb's group, tier, wake rule, window, state keys, confirmation
//! evidence, phase and backend, with the args validator both sides run, and the BLOCK, reserved (L) and internal
//! names.
//!
//! `tier()`, `group()`, `wake()`, `pi_only()` and `opening()` take the verb's args; they assume args that passed
//! [`validate_args`] (I.3 checks args before the tier).

use serde_json::{Map, Value};

use crate::enc::{self, ItemId};
use crate::json::MAX_INT;
use crate::sched::DAY_NAMES;

/// The only backend in v1 (L).
pub const BACKEND: &str = "pi";

/// Permission groups (E.4), plus `internal` for the rows that are the Pi's builders only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Basic,
    Security,
    Access,
    Charging,
    Comfort,
    Schedules,
    Alerts,
    Media,
    Software,
    Admin,
    System,
    Internal,
}

impl Group {
    pub const ALL: [Group; 12] = [
        Group::Basic,
        Group::Security,
        Group::Access,
        Group::Charging,
        Group::Comfort,
        Group::Schedules,
        Group::Alerts,
        Group::Media,
        Group::Software,
        Group::Admin,
        Group::System,
        Group::Internal,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Group::Basic => "basic",
            Group::Security => "security",
            Group::Access => "access",
            Group::Charging => "charging",
            Group::Comfort => "comfort",
            Group::Schedules => "schedules",
            Group::Alerts => "alerts",
            Group::Media => "media",
            Group::Software => "software",
            Group::Admin => "admin",
            Group::System => "system",
            Group::Internal => "internal",
        }
    }

    pub fn from_name(s: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.name() == s)
    }

    /// The groups a Pi switch turns on (I.7), the only names allowed in status `allow` (D.7): `basic` follows the
    /// other groups, `system` is always accepted, and `internal` is not a group on the wire.
    pub const SWITCHABLE: [Group; 9] = [
        Group::Security,
        Group::Access,
        Group::Charging,
        Group::Comfort,
        Group::Schedules,
        Group::Alerts,
        Group::Media,
        Group::Software,
        Group::Admin,
    ];

    /// A name of status `allow` (one of [`Group::SWITCHABLE`]).
    pub fn from_allow_name(s: &str) -> Option<Group> {
        Group::SWITCHABLE.into_iter().find(|g| g.name() == s)
    }

    /// Admin-only groups (E.4): never grantable to a driver.
    pub fn admin_only(self) -> bool {
        matches!(self, Group::Software | Group::Admin | Group::System)
    }
}

/// The Pi's wake rule (E.3 "wake").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// The verb is `wake` itself.
    IsWake,
    /// VCSEC only, works asleep.
    None,
    /// Wake first when BCS reports asleep.
    IfAsleep,
    /// Never wakes; refused `precondition` if the car is asleep (media verbs).
    NoneRefusedIfAsleep,
    /// Never wakes; while BCS says asleep the answer is `done`/`already` with nothing sent (`sentry-off`: Sentry
    /// Mode keeps a car awake, so an asleep car has it off; `warmup-test-stop`: a sleeping car is not heating).
    /// Awake, it is an infotainment send.
    NoneAlreadyIfAsleep,
    /// System verbs: nothing to wake.
    NotApplicable,
}

impl Wake {
    pub fn name(self) -> &'static str {
        match self {
            Wake::IsWake => "is_wake",
            Wake::None => "none",
            Wake::IfAsleep => "if_asleep",
            Wake::NoneRefusedIfAsleep => "none_refused_if_asleep",
            Wake::NoneAlreadyIfAsleep => "none_already_if_asleep",
            Wake::NotApplicable => "not_applicable",
        }
    }
}

/// How one arg is checked.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    /// A JSON integer in `lo..=hi`.
    Int(i64, i64),
    /// JSON `true`/`false`.
    Bool,
    /// Exactly `true`.
    True,
    /// A string from the list.
    Enum(&'static [&'static str]),
    /// A string `^[0-9]{4}$`.
    Pin,
    /// A display name of 1..=n Unicode scalar values (see [`name_ok`]).
    Name(usize),
    /// A car schedule id string (`zero_ok`: `"0"` = new).
    SchedId(bool),
    /// Per-day clock times (`battery_heat` `times`): an object whose keys are day names (`sun` … `sat`) and whose
    /// values are 0..=1439.
    Times,
    /// 1..=32 ULID strings.
    Ulids,
    /// `smk1:` key text.
    SmkText,
    /// A kid: `^[0-9a-f]{16}$`.
    Kid,
    /// base64url of a 65-byte uncompressed SEC1 P-256 point on the curve.
    P256,
}

/// One arg of a verb.
#[derive(Clone, Copy, Debug)]
pub struct Arg {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
}

const fn req(name: &'static str, kind: Kind) -> Arg {
    Arg { name, kind, required: true }
}
const fn opt(name: &'static str, kind: Kind) -> Arg {
    Arg { name, kind, required: false }
}

/// A refused args object: `bad_args`, with the field (informative: SM names it in its 400; the Pi sends only the
/// code). `field` is `""` when no single field is at fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgError {
    pub field: String,
    pub why: &'static str,
}

fn bad(field: &str, why: &'static str) -> ArgError {
    ArgError { field: field.to_string(), why }
}

type Check = fn(&Map<String, Value>) -> Result<(), ArgError>;

/// One registry row.
#[derive(Clone, Copy, Debug)]
pub struct Verb {
    pub name: &'static str,
    /// The group (for `tonneau`, `sunroof`: the group of the opening case; see [`group`]).
    pub group: Group,
    /// The tier (for verbs whose tier depends on args: the highest; see [`tier`]).
    pub tier: u8,
    pub wake: Wake,
    /// `exec_deadline_ms − issued_ms` may be at most this many seconds.
    pub window_s: u32,
    /// The only keys a result's `before`/`after` may carry.
    pub state_keys: &'static [&'static str],
    /// CAN signals (Model3CAN.dbc names) that confirm it (H.3); empty when none.
    pub can: &'static [&'static str],
    /// The E.3 "confirm" column.
    pub evidence: &'static str,
    pub phase: &'static str,
    /// The S verbs (`sched-*`, `warmup-*`): only on `…/schedules/commands`.
    pub s_verb: bool,
    /// Internal rows (S.3): the Pi's builders, never wire verbs.
    pub internal: bool,
    /// For internal rows: the group they had before S.3.
    pub was: Option<Group>,
    /// Admin-only verbs (E.4) besides those of admin-only groups.
    pub admin_only_flag: bool,
    pub args: &'static [Arg],
    /// Rules across args, after each arg passed.
    pub check: Option<Check>,
    /// For the S verbs: the whole validator (type-dependent field sets).
    pub custom: Option<Check>,
}

const fn v(name: &'static str, group: Group, tier: u8, wake: Wake, window_s: u32, phase: &'static str) -> Verb {
    Verb {
        name,
        group,
        tier,
        wake,
        window_s,
        state_keys: &[],
        can: &[],
        evidence: "",
        phase,
        s_verb: false,
        internal: false,
        was: None,
        admin_only_flag: false,
        args: &[],
        check: None,
        custom: None,
    }
}

impl Verb {
    const fn keys(mut self, k: &'static [&'static str]) -> Verb {
        self.state_keys = k;
        self
    }
    const fn can(mut self, c: &'static [&'static str], evidence: &'static str) -> Verb {
        self.can = c;
        self.evidence = evidence;
        self
    }
    const fn ev(mut self, evidence: &'static str) -> Verb {
        self.evidence = evidence;
        self
    }
    const fn args(mut self, a: &'static [Arg]) -> Verb {
        self.args = a;
        self
    }
    const fn check(mut self, c: Check) -> Verb {
        self.check = Some(c);
        self
    }
    const fn custom(mut self, c: Check) -> Verb {
        self.custom = Some(c);
        self.s_verb = true;
        self
    }
    const fn internal(mut self, was: Group) -> Verb {
        self.internal = true;
        self.was = Some(was);
        self
    }
    const fn admin(mut self) -> Verb {
        self.admin_only_flag = true;
        self
    }
    const fn s(mut self) -> Verb {
        self.s_verb = true;
        self
    }

    /// Admin-only (E.4): the flagged verbs and every verb of an admin-only group.
    pub fn admin_only(&self) -> bool {
        self.admin_only_flag || self.group.admin_only()
    }

    /// The backend (L): `"pi"` for every v1 row.
    pub fn backend(&self) -> &'static str {
        BACKEND
    }
}

use Group as G;
use Kind as K;
use Wake as W;

const MINUTES: Kind = K::Int(0, 1439);
const DAYS: Kind = K::Int(1, 127);
/// `days` of the car's own schedules (`charge`, `precond` and their internal add rows): 0 is allowed only with
/// `one_time` true, the car's own rule ([`days_rule`]).
const CAR_DAYS: Kind = K::Int(0, 127);
const LAT: Kind = K::Int(-90_000_000, 90_000_000);
const LON: Kind = K::Int(-180_000_000, 180_000_000);
/// Schedule names (B.1a "Names"): 1..=40 scalar values.
const SCHED_NAME: Kind = K::Name(40);
/// Deci-°C for 32..=100 °F (`battery_heat` `target_dc`/`start_below_dc`, warm-up `target_dc`).
const DC_32_100: Kind = K::Int(0, 378);
const MODES: &[&str] = &["off", "all", "weekdays"];
/// The warm-up's heating methods (S.3): manual battery preconditioning, cabin climate, Max preconditioning.
pub const HOW: &[&str] = &["manual", "climate", "max"];
/// The warm-up modes (S.3): keep in range, warm once.
const WARMUP_MODES: &[&str] = &["range", "once"];
/// Doors by the car's own driver/passenger names (VCSEC `frontDriverDoor` … `rearPassengerDoor`).
const DOORS: &[&str] = &["driver_front", "passenger_front", "driver_rear", "passenger_rear"];
const ON: &[Arg] = &[req("on", K::Bool)];
const PIN: &[Arg] = &[req("pin", K::Pin)];
const ROLES: &[&str] = &["driver", "charging_manager", "vehicle_monitor"];
/// Key form factors for `key-add`/`key-temporary` (KeyFormFactor 6, 7, 9).
const FORMS: &[&str] = &["ios_device", "android_device", "cloud_key"];
const WARMUP_STATE_CAN: &[&str] =
    &["UI_batteryPreconditioningRequest", "UI_hvacReqUserPowerState", "UI_hvacReqManualDefogState"];

const CHARGE_SCHED_ADD: &[Arg] = &[
    req("sched_id", K::SchedId(false)),
    opt("name", SCHED_NAME),
    req("days", CAR_DAYS),
    opt("start", MINUTES),
    opt("end", MINUTES),
    req("lat", LAT),
    req("lon", LON),
    req("enabled", K::Bool),
    req("one_time", K::Bool),
];
const PRECOND_SCHED_ADD: &[Arg] = &[
    req("sched_id", K::SchedId(false)),
    opt("name", SCHED_NAME),
    req("days", CAR_DAYS),
    req("precondition_time", MINUTES),
    req("lat", LAT),
    req("lon", LON),
    req("enabled", K::Bool),
    req("one_time", K::Bool),
];
const SCHED_REMOVE: &[Arg] = &[req("sched_id", K::SchedId(false))];
const BATCH: &[Arg] = &[req("home", K::Bool), req("work", K::Bool), req("other", K::Bool)];
const LEGACY_DEPARTURE: &[Arg] = &[
    req("enabled", K::Bool),
    req("minutes", MINUTES),
    req("precond", K::Enum(MODES)),
    req("off_peak", K::Enum(MODES)),
    req("off_peak_end", MINUTES),
];
const LEGACY_CHARGE: &[Arg] = &[req("enabled", K::Bool), req("minutes", MINUTES)];

/// The registry, in E.3 order.
pub static VERBS: &[Verb] = &[
    v("wake", G::Basic, 0, W::IsWake, 40, "P1").keys(&["asleep"]).ev("BCS asleep→false; any CAN frame"),
    v("lock", G::Security, 0, W::None, 25, "P2").keys(&["locked"]).can(&["VCLEFT_*LatchStatus"], "CAN / BCS locked"),
    v("unlock", G::Access, 2, W::None, 25, "P2").keys(&["locked"]).ev("BCS locked=false"),
    v("auto-secure", G::Security, 1, W::None, 40, "P3").keys(&["locked", "doors_open"]).ev("BCS"),
    v("remote-start", G::Access, 2, W::None, 25, "P4")
        .keys(&["drive_enabled"])
        .can(&["DI_driveBlocked"], "CAN")
        .admin(),
    v("frunk-open", G::Access, 2, W::None, 25, "P2").keys(&["frunk_open"]).can(&["VCFRONT_frunkLatchStatus"], "CAN"),
    v("trunk-open", G::Access, 2, W::None, 25, "P2")
        .keys(&["trunk_open"])
        .can(&["VCRIGHT_trunkLatchStatus", "VCLEFT_liftgateState"], "CAN"),
    v("trunk-close", G::Access, 1, W::None, 40, "P2")
        .keys(&["trunk_open"])
        .can(&["VCRIGHT_trunkLatchStatus", "VCLEFT_liftgateState"], "CAN"),
    v("trunk-stop", G::Access, 0, W::None, 25, "P2")
        .keys(&["trunk_open"])
        .can(&["VCRIGHT_trunkLatchStatus", "VCLEFT_liftgateState"], "CAN"),
    v("door-open", G::Access, 2, W::None, 25, "P3")
        .keys(&["doors_open"])
        .can(
            &["VCLEFT_frontDoorState", "VCLEFT_rearDoorState", "VCRIGHT_frontDoorState", "VCRIGHT_rearDoorState"],
            "CAN",
        )
        .args(&[req("door", K::Enum(DOORS))]),
    v("door-close", G::Access, 1, W::None, 40, "P3")
        .keys(&["doors_open"])
        .can(
            &["VCLEFT_frontDoorState", "VCLEFT_rearDoorState", "VCRIGHT_frontDoorState", "VCRIGHT_rearDoorState"],
            "CAN",
        )
        .args(&[req("door", K::Enum(DOORS))]),
    v("tonneau", G::Access, 2, W::None, 40, "P3")
        .keys(&["tonneau_open"])
        .ev("BCS")
        .args(&[req("action", K::Enum(&["open", "close", "stop"]))]),
    v("charge-port-open", G::Charging, 0, W::IfAsleep, 40, "P1")
        .keys(&["charge_port_open"])
        .can(&["CP_chargeDoorOpen"], "CAN"),
    v("charge-port-close", G::Charging, 1, W::IfAsleep, 40, "P1")
        .keys(&["charge_port_open"])
        .can(&["CP_chargeDoorOpen"], "CAN"),
    v("charge-cable-unlatch", G::Charging, 1, W::IfAsleep, 40, "P2")
        .keys(&["cable_latched"])
        .can(&["CP_latchState"], "CAN"),
    v("charge-start", G::Charging, 0, W::IfAsleep, 40, "P1")
        .keys(&["charging"])
        .can(&["CP_hvChargeStatus", "BMS_uiChargeStatus"], "CAN"),
    v("charge-stop", G::Charging, 0, W::IfAsleep, 40, "P1")
        .keys(&["charging"])
        .can(&["CP_hvChargeStatus", "BMS_uiChargeStatus"], "CAN"),
    v("set-charge-limit", G::Charging, 0, W::IfAsleep, 40, "P1")
        .keys(&["limit_pct"])
        .can(&["UI_chargeTerminationPct"], "CAN")
        .args(&[req("pct", K::Int(50, 100))]),
    v("set-charging-amps", G::Charging, 0, W::IfAsleep, 40, "P1")
        .keys(&["amps"])
        .can(&["UI_acChargeCurrentLimit"], "CAN")
        .args(&[req("amps", K::Int(1, 80))]),
    v("scheduled-charging", G::Internal, 0, W::IfAsleep, 40, "P3")
        .keys(&["sched_on"])
        .ev("GVD.Charge")
        .args(LEGACY_CHARGE)
        .internal(G::Charging),
    v("scheduled-departure", G::Internal, 0, W::IfAsleep, 40, "P3")
        .keys(&["departure_on"])
        .can(&["UI_scheduledDepartureEnabled"], "CAN")
        .args(LEGACY_DEPARTURE)
        .internal(G::Charging),
    v("charge-schedule-add", G::Internal, 0, W::IfAsleep, 40, "P1")
        .ev("GVD.ChargeSched")
        .args(CHARGE_SCHED_ADD)
        .check(charge_add_rule)
        .internal(G::Charging),
    v("charge-schedule-remove", G::Internal, 0, W::IfAsleep, 40, "P1")
        .ev("GVD.ChargeSched")
        .args(SCHED_REMOVE)
        .internal(G::Charging),
    v("charge-schedule-remove-batch", G::Internal, 1, W::IfAsleep, 40, "P3")
        .ev("GVD.ChargeSched")
        .args(BATCH)
        .check(one_flag)
        .internal(G::Charging),
    v("climate-on", G::Comfort, 0, W::IfAsleep, 40, "P1").keys(&["hvac_on"]).can(&["UI_hvacReqUserPowerState"], "CAN"),
    v("climate-off", G::Comfort, 0, W::IfAsleep, 40, "P1").keys(&["hvac_on"]).can(&["UI_hvacReqUserPowerState"], "CAN"),
    v("climate-set-temp", G::Comfort, 0, W::IfAsleep, 40, "P1")
        .keys(&["set_dc"])
        .can(&["UI_hvacReqTempSetpointLeft", "UI_hvacReqTempSetpointRight"], "CAN")
        .args(&[req("driver_dc", K::Int(150, 280)), opt("passenger_dc", K::Int(150, 280))]),
    v("defrost-max", G::Comfort, 0, W::IfAsleep, 40, "P1")
        .keys(&["defrost_on"])
        .can(&["UI_hvacReqManualDefogState"], "CAN")
        .args(ON),
    v("battery-precondition", G::Comfort, 0, W::IfAsleep, 75, "P1")
        .keys(&["precond_on"])
        .can(&["UI_batteryPreconditioningRequest"], "CAN")
        .args(ON),
    v("seat-heater", G::Comfort, 0, W::IfAsleep, 40, "P2")
        .keys(&["seat_level"])
        .can(&["UI_frontLeftSeatHeatReq"], "CAN (UI_frontLeftSeatHeatReq etc.)")
        .args(&[req("seat", K::Enum(&["fl", "fr", "rl", "rc", "rr", "3l", "3r"])), req("level", K::Int(0, 3))]),
    v("seat-cooler", G::Comfort, 0, W::IfAsleep, 40, "P2")
        .keys(&["seat_cool"])
        .ev("GVD.Climate")
        .args(&[req("seat", K::Enum(&["fl", "fr"])), req("level", K::Int(0, 3))]),
    v("auto-seat-climate", G::Comfort, 0, W::IfAsleep, 40, "P2")
        .keys(&["auto_seat"])
        .ev("GVD.Climate")
        .args(&[req("seat", K::Enum(&["fl", "fr"])), req("on", K::Bool)]),
    v("steering-heater", G::Comfort, 0, W::IfAsleep, 40, "P2").keys(&["wheel_heat"]).ev("GVD.Climate").args(ON),
    v("climate-keeper", G::Comfort, 1, W::IfAsleep, 40, "P2")
        .keys(&["keeper"])
        .can(&["UI_hvacReqKeepClimateOn"], "CAN")
        .args(&[req("mode", K::Enum(&["off", "keep", "dog", "camp"]))]),
    v("bioweapon-mode", G::Comfort, 0, W::IfAsleep, 40, "P3").keys(&["bioweapon"]).ev("GVD.Climate").args(ON),
    v("cabin-overheat", G::Comfort, 0, W::IfAsleep, 40, "P2")
        .keys(&["cop"])
        .ev("GVD.Climate")
        .args(&[req("on", K::Bool), req("fan_only", K::Bool)]),
    v("cop-temp", G::Comfort, 0, W::IfAsleep, 40, "P3")
        .keys(&["cop_level"])
        .ev("GVD.Climate")
        .args(&[req("level", K::Enum(&["low", "medium", "high"]))]),
    v("precondition-schedule-add", G::Internal, 0, W::IfAsleep, 40, "P1")
        .ev("GVD.PrecondSched")
        .args(PRECOND_SCHED_ADD)
        .check(days_rule)
        .internal(G::Comfort),
    v("precondition-schedule-remove", G::Internal, 0, W::IfAsleep, 40, "P1")
        .ev("GVD.PrecondSched")
        .args(SCHED_REMOVE)
        .internal(G::Comfort),
    v("precondition-schedule-remove-batch", G::Internal, 1, W::IfAsleep, 40, "P3")
        .ev("GVD.PrecondSched")
        .args(BATCH)
        .check(one_flag)
        .internal(G::Comfort),
    v("windows-vent", G::Access, 2, W::IfAsleep, 40, "P2").keys(&["windows_open"]).ev("GVD.Closures"),
    v("windows-close", G::Comfort, 0, W::IfAsleep, 40, "P2").keys(&["windows_open"]).ev("GVD.Closures"),
    v("sunroof", G::Access, 2, W::IfAsleep, 40, "P3")
        .keys(&["sunroof_pct"])
        .ev("GVD.Closures")
        .args(&[req("action", K::Enum(&["vent", "open", "close"]))]),
    v("sentry-on", G::Security, 0, W::IfAsleep, 40, "P1").keys(&["sentry_on"]).can(&["UIsentryMode284"], "CAN"),
    v("sentry-off", G::Security, 2, W::NoneAlreadyIfAsleep, 40, "P1")
        .keys(&["sentry_on"])
        .can(&["UIsentryMode284"], "CAN"),
    v("honk", G::Alerts, 1, W::IfAsleep, 25, "P2").can(&["VCFRONT_hornOn"], "CAN"),
    v("flash", G::Alerts, 1, W::IfAsleep, 25, "P2").can(&["VCFRONT_hazardLightRequest"], "CAN (indirect)"),
    v("homelink", G::Access, 2, W::IfAsleep, 40, "P3").can(&["UI_a040_HomelinkTransmit"], "CAN"),
    v("media-toggle", G::Media, 0, W::NoneRefusedIfAsleep, 25, "P3").ev("GVD.Media"),
    v("media-next", G::Media, 0, W::NoneRefusedIfAsleep, 25, "P3").ev("GVD.Media"),
    v("media-prev", G::Media, 0, W::NoneRefusedIfAsleep, 25, "P3").ev("GVD.Media"),
    v("media-fav-next", G::Media, 0, W::NoneRefusedIfAsleep, 25, "P3").ev("GVD.Media"),
    v("media-fav-prev", G::Media, 0, W::NoneRefusedIfAsleep, 25, "P3").ev("GVD.Media"),
    v("volume", G::Media, 0, W::NoneRefusedIfAsleep, 25, "P3")
        .keys(&["volume"])
        .ev("GVD.Media")
        .args(&[opt("abs_x10", K::Int(0, 110)), opt("delta", K::Int(-1, 1))])
        .check(volume_rule),
    v("guest-mode", G::Security, 1, W::IfAsleep, 40, "P4").keys(&["guest_on"]).ev("GVD").args(ON),
    v("keep-accessory", G::Admin, 1, W::IfAsleep, 40, "P1")
        .keys(&["keep_acc"])
        .can(&["UI_accessoryPowerRequest"], "CAN")
        .args(ON),
    v("low-power-mode", G::Admin, 1, W::IfAsleep, 40, "P4").keys(&["low_power"]).args(ON),
    v("speed-limit-set", G::Admin, 1, W::IfAsleep, 40, "P4")
        .keys(&["limit_mph"])
        .can(&["UI_speedLimit"], "CAN")
        .args(&[req("mph", K::Int(50, 120))]),
    v("speed-limit-activate", G::Admin, 2, W::IfAsleep, 40, "P4")
        .keys(&["limit_on"])
        .can(&["UI_limitMode"], "CAN")
        .args(PIN),
    v("speed-limit-deactivate", G::Admin, 2, W::IfAsleep, 40, "P4")
        .keys(&["limit_on"])
        .can(&["UI_limitMode"], "CAN")
        .args(PIN),
    v("speed-limit-clear-pin", G::Admin, 2, W::IfAsleep, 40, "P4").ev("GVD.ParentalControls").args(PIN),
    v("valet-mode", G::Admin, 2, W::IfAsleep, 40, "P4")
        .keys(&["valet_on"])
        .can(&["UIvaletMode284"], "CAN")
        .args(&[req("on", K::Bool), opt("pin", K::Pin)])
        .check(valet_rule),
    v("valet-reset-pin", G::Admin, 2, W::IfAsleep, 40, "P4"),
    v("pin-to-drive", G::Security, 2, W::IfAsleep, 40, "P4")
        .keys(&["p2d_on"])
        .can(&["UI_PINToDriveEnabled"], "CAN")
        .args(&[req("on", K::Bool), req("pin", K::Pin)])
        .admin(),
    v("pin-to-drive-reset", G::Security, 2, W::IfAsleep, 40, "P4")
        .keys(&["p2d_on"])
        .can(&["UI_PINToDriveEnabled"], "CAN")
        .admin(),
    v("sw-update-schedule", G::Software, 2, W::IfAsleep, 40, "P4")
        .keys(&["update_state"])
        .ev("GVD.SwUpdate")
        .args(&[req("offset_s", K::Int(0, 86400))]),
    v("sw-update-cancel", G::Software, 1, W::IfAsleep, 40, "P4").keys(&["update_state"]).ev("GVD.SwUpdate"),
    v("set-vehicle-name", G::Admin, 1, W::IfAsleep, 40, "P4").ev("GVD").args(&[req("name", K::Name(20))]),
    v("key-add", G::Admin, 2, W::None, 90, "P4").ev("VCSEC whitelist info").args(&[
        req("pub", K::P256),
        req("role", K::Enum(ROLES)),
        req("form", K::Enum(FORMS)),
    ]),
    v("key-remove", G::Admin, 2, W::None, 40, "P4").ev("whitelist info").args(&[req("pub", K::P256)]),
    v("key-temporary", G::Admin, 2, W::None, 90, "P4").ev("whitelist info").args(&[
        req("pub", K::P256),
        req("seconds", K::Int(60, 604_800)),
        req("role", K::Enum(ROLES)),
        req("form", K::Enum(FORMS)),
    ]),
    v("sched-add", G::Schedules, 0, W::IfAsleep, 75, "PS").ev("the next sched with the new item").custom(sched_add),
    v("sched-edit", G::Schedules, 1, W::IfAsleep, 75, "PS").ev("the next sched showing the edit").custom(sched_edit),
    v("sched-delete", G::Schedules, 1, W::IfAsleep, 75, "PS")
        .ev("the next sched without the item")
        .custom(sched_delete),
    v("warmup-set", G::Schedules, 1, W::None, 25, "PS").ev("the next sched with the new wu").custom(warmup_set),
    v("warmup-test-start", G::Comfort, 0, W::IfAsleep, 75, "PS")
        .keys(&["warmup_state"])
        .can(WARMUP_STATE_CAN, "CAN per saved how; then status warmup.state")
        .s(),
    v("warmup-test-stop", G::Comfort, 0, W::NoneAlreadyIfAsleep, 40, "PS")
        .keys(&["warmup_state"])
        .can(WARMUP_STATE_CAN, "status warmup.state; CAN informative only")
        .s(),
    v("ping", G::System, 0, W::NotApplicable, 25, "P1").ev("reply"),
    v("cancel", G::System, 0, W::NotApplicable, 25, "P1")
        .ev("reply")
        .args(&[opt("ids", K::Ulids), opt("all", K::True)])
        .check(cancel_rule),
    v("log-sync", G::System, 0, W::NotApplicable, 25, "P1").ev("reply").args(&[req("from_n", K::Int(1, MAX_INT))]),
    // (docs/sentry-usb-logs.md, section 6: "send every log you have now, with a new report")
    v("log-push-now", G::System, 0, W::NotApplicable, 25, "P2").ev("reply"),
    v("rotate-key", G::System, 2, W::NotApplicable, 60, "P1")
        .ev("reply")
        .args(&[req("new_pub", K::SmkText), req("new_kid", K::Kid)])
        .check(rotate_rule),
];

/// BLOCK (E.3 notes): never in the registry, hard-coded on the Pi, refused `blocked_verb`.
pub const BLOCKED: &[&str] = &[
    "erase-user-data",
    "speed-limit-clear-pin-admin",
    "pin-to-drive-reset-admin",
    "key-remove-all",
    "summon",
    "smart-summon",
    "come-to-me",
];

/// Reserved (L): the later Fleet API phase, and `nearby-chargers` until a typed result field exists. Refused
/// `unknown_verb`, never used for anything else.
pub const RESERVED: &[&str] = &["navigation-share", "boombox", "calendar-sync", "nearby-chargers"];

/// What a verb name is.
#[derive(Clone, Copy, Debug)]
pub enum Name {
    /// A wire verb of the registry.
    Verb(&'static Verb),
    /// An internal row: in the registry as the Pi's builder, refused `unknown_verb` on the wire.
    Internal(&'static Verb),
    /// BLOCK: `blocked_verb`.
    Blocked,
    /// A reserved L name: `unknown_verb`.
    Reserved,
    /// Anything else: `unknown_verb`.
    Unknown,
}

/// The registry row of a name (wire or internal).
pub fn row(name: &str) -> Option<&'static Verb> {
    VERBS.iter().find(|v| v.name == name)
}

/// Classifies a name as an envelope's `verb`.
pub fn classify(name: &str) -> Name {
    if BLOCKED.contains(&name) {
        return Name::Blocked;
    }
    if RESERVED.contains(&name) {
        return Name::Reserved;
    }
    match row(name) {
        Some(v) if v.internal => Name::Internal(v),
        Some(v) => Name::Verb(v),
        None => Name::Unknown,
    }
}

/// `admin_only_verb(verb)` (E.4).
pub fn admin_only_verb(name: &str) -> bool {
    row(name).is_some_and(Verb::admin_only)
}

fn s<'a>(args: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    args.get(k).and_then(Value::as_str)
}
fn b(args: &Map<String, Value>, k: &str) -> Option<bool> {
    args.get(k).and_then(Value::as_bool)
}

/// The item a `sched-*` verb's args name (`sched-add`: by `type`).
fn sched_target_pi_only(verb: &str, args: &Map<String, Value>) -> bool {
    match verb {
        "sched-add" => s(args, "type") == Some("battery_heat"),
        "sched-edit" | "sched-delete" => s(args, "item").and_then(ItemId::parse).is_some_and(ItemId::pi_only),
        "warmup-set" => true,
        _ => false,
    }
}

/// `tier(verb, args)`: 0, 1 or 2.
pub fn tier(verb: &Verb, args: &Map<String, Value>) -> u8 {
    match verb.name {
        "tonneau" => match s(args, "action") {
            Some("stop") => 0,
            Some("close") => 1,
            _ => 2,
        },
        "sunroof" => match s(args, "action") {
            Some("close") => 0,
            _ => 2,
        },
        "climate-keeper" => u8::from(s(args, "mode").is_none_or(|m| m == "dog")),
        "sched-edit" => u8::from(b(args, "enabled") != Some(true)),
        "warmup-set" => u8::from(b(args, "on") != Some(true)),
        _ => verb.tier,
    }
}

/// `group(verb, args)`.
pub fn group(verb: &Verb, args: &Map<String, Value>) -> Group {
    match verb.name {
        "sunroof" if s(args, "action") == Some("close") => Group::Comfort,
        _ => verb.group,
    }
}

/// `wake(verb, args)`.
pub fn wake(verb: &Verb, args: &Map<String, Value>) -> Wake {
    match verb.name {
        "sched-add" | "sched-edit" | "sched-delete" if sched_target_pi_only(verb.name, args) => Wake::None,
        _ => verb.wake,
    }
}

/// A Pi-only case (E.1): changes only data stored on the Pi, no BLE send, no Park gate, allowed while driving.
pub fn pi_only(verb: &Verb, args: &Map<String, Value>) -> bool {
    sched_target_pi_only(verb.name, args)
}

/// Exempt from the Park gate (E.2): `wake`, the system verbs and the Pi-only cases.
pub fn park_exempt(verb: &Verb, args: &Map<String, Value>) -> bool {
    verb.wake == Wake::IsWake || verb.group == Group::System || pi_only(verb, args)
}

/// D.3 `est_ms`: the time one BLE send of this verb may take, for the check `now + est_ms ≤ exec_deadline_ms`
/// before the wake, every retry and the action. 3000 for a VCSEC verb (wake `none`, and `wake` itself), 5000 for an
/// infotainment verb (wake `if-asleep`, and the media verbs, `sentry-off` and `warmup-test-stop`, which need the
/// infotainment session although they never wake). `None`: no BLE send (system verbs, Pi-only cases). Per verb, so the wake sent before an
/// infotainment verb is checked with 5000.
pub fn est_ms(verb: &Verb, args: &Map<String, Value>) -> Option<u64> {
    if pi_only(verb, args) {
        return None;
    }
    match wake(verb, args) {
        Wake::IsWake | Wake::None => Some(3000),
        Wake::IfAsleep | Wake::NoneRefusedIfAsleep | Wake::NoneAlreadyIfAsleep => Some(5000),
        Wake::NotApplicable => None,
    }
}

/// What goes before all that wait, and is held back by no limit: a lock, and what stops something (G.2, I.4).
pub fn first(verb: &str, args: &Map<String, Value>) -> bool {
    match verb {
        "lock" | "trunk-stop" | "warmup-test-stop" => true,
        "tonneau" => s(args, "action") == Some("stop"),
        _ => false,
    }
}

/// An opening verb (the owner may limit them by the hour, I.4): unlock, frunk/trunk/door open, tonneau open, windows-vent, sunroof
/// open/vent, homelink, remote-start.
pub fn opening(verb: &Verb, args: &Map<String, Value>) -> bool {
    match verb.name {
        "unlock" | "frunk-open" | "trunk-open" | "door-open" | "windows-vent" | "homelink" | "remote-start" => true,
        "tonneau" => s(args, "action") == Some("open"),
        "sunroof" => matches!(s(args, "action"), Some("open" | "vent")),
        _ => false,
    }
}

/// The GVD.Charge `charging_state` values that mean a charge cable is plugged in (E.3 `charge-cable-unlatch`).
pub const CABLE_PLUGGED: &[&str] = &["NoPower", "Starting", "Charging", "Complete", "Stopped", "Calibrating"];

/// The cable check of the two verbs that send `ChargePortDoorOpen` (E.3), on the GVD.Charge read taken for this
/// command, as the car names it (`None` when the field is absent or the read failed). `charge-cable-unlatch` needs a
/// plugged-in state; `charge-port-open` needs `Disconnected` exactly, because the same car message also releases a
/// plugged-in cable (which would stop charging behind the T1 tier of `charge-cable-unlatch`). Anything else, an
/// unknown or unreadable state included, refuses `precondition` with nothing sent (fail closed). Other verbs: no
/// check (`None`).
pub fn cable_check(verb: &str, charging_state: Option<&str>) -> Option<&'static str> {
    let plugged = charging_state.is_some_and(|c| CABLE_PLUGGED.contains(&c));
    match verb {
        "charge-cable-unlatch" if !plugged => Some("precondition"),
        "charge-port-open" if charging_state != Some("Disconnected") => Some("precondition"),
        _ => None,
    }
}

/// Validates a verb's args (E.3, S.3): unknown keys refused, every required arg present, each in its range, then
/// the rules across args. A key with `null` counts as absent (D.1).
pub fn validate_args(verb: &Verb, args: &Map<String, Value>) -> Result<(), ArgError> {
    if let Some(c) = verb.custom {
        return c(args);
    }
    check_fields(verb.args, args, &[])?;
    match verb.check {
        Some(c) => c(args),
        None => Ok(()),
    }
}

/// Checks `args` against a field table: no key outside `fields` and `extra_keys`, then each field.
fn check_fields(fields: &[Arg], args: &Map<String, Value>, extra_keys: &[&str]) -> Result<(), ArgError> {
    if let Some(k) =
        args.keys().find(|k| !fields.iter().any(|f| f.name == k.as_str()) && !extra_keys.contains(&k.as_str()))
    {
        return Err(bad(k, "unknown_field"));
    }
    for f in fields {
        match args.get(f.name) {
            None | Some(Value::Null) => {
                if f.required {
                    return Err(bad(f.name, "missing"));
                }
            }
            Some(v) => check_kind(f.kind, v).map_err(|why| bad(f.name, why))?,
        }
    }
    Ok(())
}

fn check_kind(kind: Kind, v: &Value) -> Result<(), &'static str> {
    match kind {
        K::Int(lo, hi) => match v.as_i64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(()),
            Some(_) => Err("out_of_range"),
            None => Err("not_an_integer"),
        },
        K::Bool => v.as_bool().map(|_| ()).ok_or("not_a_bool"),
        K::True => (v.as_bool() == Some(true)).then_some(()).ok_or("not_true"),
        K::Enum(list) => match v.as_str() {
            Some(x) if list.contains(&x) => Ok(()),
            Some(_) => Err("not_in_list"),
            None => Err("not_a_string"),
        },
        K::Pin => v.as_str().filter(|x| enc::is_digits(x, 4)).map(|_| ()).ok_or("bad_pin"),
        K::Name(n) => v.as_str().filter(|x| name_ok(x, n)).map(|_| ()).ok_or("bad_name"),
        K::SchedId(zero_ok) => v.as_str().and_then(|x| enc::sched_id(x, zero_ok)).map(|_| ()).ok_or("bad_sched_id"),
        K::Times => match v.as_object() {
            Some(m) => m.iter().try_for_each(|(k, v)| {
                if !DAY_NAMES.contains(&k.as_str()) {
                    return Err("unknown_day");
                }
                check_kind(MINUTES, v)
            }),
            None => Err("not_an_object"),
        },
        K::Ulids => match v.as_array() {
            Some(a) if (1..=32).contains(&a.len()) && a.iter().all(|x| x.as_str().is_some_and(enc::is_ulid)) => Ok(()),
            _ => Err("bad_ids"),
        },
        K::SmkText => v
            .as_str()
            .and_then(|x| crate::keys::parse_key_text(crate::keys::Side::Sm, x).ok())
            .map(|_| ())
            .ok_or("bad_key"),
        K::Kid => v.as_str().filter(|x| enc::is_hex_of_len(x, 16)).map(|_| ()).ok_or("bad_kid"),
        K::P256 => v.as_str().filter(|x| p256_point_ok(x)).map(|_| ()).ok_or("bad_pub"),
    }
}

/// base64url (B.1a) of a 65-byte uncompressed SEC1 P-256 point (first byte 0x04) that is on the curve.
pub fn p256_point_ok(text: &str) -> bool {
    let Some(raw) = enc::b64url_decode(text) else { return false };
    raw.len() == 65 && raw[0] == 0x04 && p256::PublicKey::from_sec1_bytes(&raw).is_ok()
}

/// Unicode general category Cf (format characters, bidi controls included), Unicode 16.0.
pub fn is_format_char(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB
        | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001
        | 0xE0020..=0xE007F)
}

/// A display name (`set-vehicle-name`, schedule `name`): 1..=`max` Unicode scalar values as sent, no control
/// (Cc), format (Cf, which includes bidi) or line/paragraph separator (U+2028/U+2029) characters, not all
/// whitespace (Unicode White_Space). Counted as scalar values as received (B.1a), never normalised: SM sends names
/// in NFC.
pub fn name_ok(text: &str, max: usize) -> bool {
    let n = text.chars().count();
    (1..=max).contains(&n)
        && !text.chars().any(|c| c.is_control() || is_format_char(c) || c == '\u{2028}' || c == '\u{2029}')
        && !text.chars().all(char::is_whitespace)
}

fn one_flag(args: &Map<String, Value>) -> Result<(), ArgError> {
    if ["home", "work", "other"].iter().any(|k| b(args, k) == Some(true)) { Ok(()) } else { Err(bad("", "no_flag")) }
}

fn volume_rule(args: &Map<String, Value>) -> Result<(), ArgError> {
    let abs = args.get("abs_x10").is_some_and(|v| !v.is_null());
    let delta = args.get("delta").and_then(Value::as_i64);
    match (abs, delta) {
        (true, None) => Ok(()),
        (false, Some(0)) => Err(bad("delta", "out_of_range")),
        (false, Some(_)) => Ok(()),
        _ => Err(bad("", "exactly_one_of_abs_x10_delta")),
    }
}

fn valet_rule(args: &Map<String, Value>) -> Result<(), ArgError> {
    if b(args, "on") == Some(true) && args.get("pin").is_none_or(Value::is_null) {
        return Err(bad("pin", "missing"));
    }
    Ok(())
}

fn cancel_rule(args: &Map<String, Value>) -> Result<(), ArgError> {
    let ids = args.get("ids").is_some_and(|v| !v.is_null());
    let all = args.get("all").is_some_and(|v| !v.is_null());
    if ids == all { Err(bad("", "exactly_one_of_ids_all")) } else { Ok(()) }
}

fn rotate_rule(args: &Map<String, Value>) -> Result<(), ArgError> {
    let pk = s(args, "new_pub").and_then(|t| crate::keys::parse_key_text(crate::keys::Side::Sm, t).ok());
    match pk {
        Some(pk) if s(args, "new_kid") == Some(crate::keys::kid(&pk).as_str()) => Ok(()),
        _ => Err(bad("new_kid", "kid_mismatch")),
    }
}

// --- S.3 field sets ---------------------------------------------------------------------------------------------

const CHARGE_ITEM: &[Arg] = &[
    opt("name", SCHED_NAME),
    req("days", CAR_DAYS),
    opt("start", MINUTES),
    opt("end", MINUTES),
    req("one_time", K::Bool),
    req("enabled", K::Bool),
    req("lat", LAT),
    req("lon", LON),
];
const PRECOND_ITEM: &[Arg] = &[
    opt("name", SCHED_NAME),
    req("days", CAR_DAYS),
    req("precondition_time", MINUTES),
    req("one_time", K::Bool),
    req("enabled", K::Bool),
    req("lat", LAT),
    req("lon", LON),
];
/// `battery_heat` (S.3, the Pi's model): a start time, optionally capped by `max_minutes` (absent: the car ends
/// by itself, the Pi stops it after 120 min), no end and no method (always manual battery preconditioning).
const HEAT_ITEM: &[Arg] = &[
    opt("name", SCHED_NAME),
    req("days", DAYS),
    req("start", MINUTES),
    opt("max_minutes", K::Int(5, 120)),
    req("one_time", K::Bool),
    opt("times", K::Times),
    opt("target_dc", DC_32_100),
    opt("start_below_dc", DC_32_100),
    req("enabled", K::Bool),
];
/// The warm-up (`wu`, `warmup-set`): all three temperatures are kept whatever the mode.
const WARMUP_ITEM: &[Arg] = &[
    req("on", K::Bool),
    req("mode", K::Enum(WARMUP_MODES)),
    req("low_dc", K::Int(-289, 267)),
    req("high_dc", K::Int(-262, 378)),
    req("target_dc", DC_32_100),
    req("how", K::Enum(HOW)),
    req("start", MINUTES),
    req("end", MINUTES),
    req("days", DAYS),
];

/// The fields of each schedule item type (S.3), without `base_version`/`item`/`type`.
pub fn item_fields(item_type: &str) -> Option<&'static [Arg]> {
    Some(match item_type {
        "charge" => CHARGE_ITEM,
        "precond" => PRECOND_ITEM,
        "legacy_charge" => LEGACY_CHARGE,
        "legacy_departure" => LEGACY_DEPARTURE,
        "battery_heat" => HEAT_ITEM,
        "warmup" => WARMUP_ITEM,
        _ => return None,
    })
}

/// `days` of a car schedule (`charge`, `precond`, their internal add rows): 0 only with `one_time` true.
fn days_rule(f: &Map<String, Value>) -> Result<(), ArgError> {
    if f.get("days").and_then(Value::as_i64) == Some(0) && b(f, "one_time") != Some(true) {
        return Err(bad("days", "zero_needs_one_time"));
    }
    Ok(())
}

/// `charge-schedule-add`: the `charge` item rules (`start` or `end`, not equal; `days` 0 only with `one_time`).
fn charge_add_rule(f: &Map<String, Value>) -> Result<(), ArgError> {
    item_rules("charge", f)
}

/// The rules across an item's fields (S.3), shared by the S verbs and the `sched` message items:
/// - `charge`: `start` or `end` (not both equal); `days` 0 only with `one_time`;
/// - `precond`: `days` 0 only with `one_time`;
/// - `battery_heat`: `target_dc ≥ start_below_dc` when both are present;
/// - `warmup`: `start != end`, `high_dc ≥ low_dc + 27` (5 °F).
fn item_rules(item_type: &str, f: &Map<String, Value>) -> Result<(), ArgError> {
    let int = |k: &str| f.get(k).and_then(Value::as_i64);
    match item_type {
        "charge" => {
            days_rule(f)?;
            match (int("start"), int("end")) {
                (None, None) => Err(bad("", "start_or_end_needed")),
                (Some(a), Some(b)) if a == b => Err(bad("end", "equals_start")),
                _ => Ok(()),
            }
        }
        "precond" => days_rule(f),
        "battery_heat" => match (int("target_dc"), int("start_below_dc")) {
            (Some(t), Some(s)) if t < s => Err(bad("target_dc", "below_start_below")),
            _ => Ok(()),
        },
        "warmup" => {
            if int("start") == int("end") {
                return Err(bad("end", "equals_start"));
            }
            if let (Some(low), Some(high)) = (int("low_dc"), int("high_dc"))
                && high < low + 27
            {
                return Err(bad("high_dc", "below_plus_27"));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// S command args only (not `sched` items): a `battery_heat` `times` must be in its canonical form, so what SM
/// sends is exactly what the Pi stores: only days set in `days`, no value equal to `start`, at least one key.
fn canonical_times(f: &Map<String, Value>) -> Result<(), ArgError> {
    let Some(times) = f.get("times").and_then(Value::as_object) else { return Ok(()) };
    let days = f.get("days").and_then(Value::as_i64).unwrap_or(0);
    let start = f.get("start").and_then(Value::as_i64);
    let canonical = !times.is_empty()
        && times.iter().all(|(k, v)| {
            DAY_NAMES.iter().position(|d| d == k).is_some_and(|bit| days & (1 << bit) != 0) && v.as_i64() != start
        });
    if canonical { Ok(()) } else { Err(bad("times", "not_normalized")) }
}

/// Validates an item's fields for its type (the S.3 rules shared by the S verbs and the `sched` message items).
/// `extra_keys` are the other keys allowed beside the fields.
pub fn validate_item_fields(item_type: &str, f: &Map<String, Value>, extra_keys: &[&str]) -> Result<(), ArgError> {
    let fields = item_fields(item_type).ok_or_else(|| bad("type", "not_in_list"))?;
    check_fields(fields, f, extra_keys)?;
    item_rules(item_type, f)
}

/// [`validate_item_fields`] plus the rules for S command args only (canonical `times`).
fn validate_item_args(item_type: &str, f: &Map<String, Value>, extra_keys: &[&str]) -> Result<(), ArgError> {
    validate_item_fields(item_type, f, extra_keys)?;
    if item_type == "battery_heat" {
        canonical_times(f)?;
    }
    Ok(())
}

const BASE_VERSION: Arg = req("base_version", K::Int(0, MAX_INT));

fn sched_add(args: &Map<String, Value>) -> Result<(), ArgError> {
    check_fields(&[BASE_VERSION, req("type", K::Enum(&["charge", "precond", "battery_heat"]))], args, &ALL_ITEM_KEYS)?;
    let t = s(args, "type").unwrap_or_default();
    validate_item_args(t, args, &["base_version", "type"])
}

/// Every key any item type uses (so the first pass of `sched_add`/`sched_edit` refuses only keys no type has).
const ALL_ITEM_KEYS: [&str; 24] = [
    "name",
    "days",
    "start",
    "end",
    "one_time",
    "enabled",
    "lat",
    "lon",
    "precondition_time",
    "minutes",
    "precond",
    "off_peak",
    "off_peak_end",
    "max_minutes",
    "times",
    "target_dc",
    "start_below_dc",
    "how",
    "on",
    "mode",
    "low_dc",
    "high_dc",
    "item",
    "type",
];

fn sched_edit(args: &Map<String, Value>) -> Result<(), ArgError> {
    check_fields(&[BASE_VERSION], args, &ALL_ITEM_KEYS)?;
    let item = match args.get("item") {
        None | Some(Value::Null) => return Err(bad("item", "missing")),
        Some(v) => v.as_str().and_then(ItemId::parse).ok_or_else(|| bad("item", "bad_item_id"))?,
    };
    if item == ItemId::Warmup {
        return Err(bad("item", "use_warmup_set"));
    }
    match args.get("type") {
        None | Some(Value::Null) => return Err(bad("type", "missing")),
        Some(v) if v.as_str() != Some(item.item_type()) => return Err(bad("type", "does_not_match_item")),
        _ => {}
    }
    validate_item_args(item.item_type(), args, &["base_version", "item", "type"])
}

fn sched_delete(args: &Map<String, Value>) -> Result<(), ArgError> {
    check_fields(&[BASE_VERSION], args, &["item"])?;
    let item = match args.get("item") {
        None | Some(Value::Null) => return Err(bad("item", "missing")),
        Some(v) => v.as_str().and_then(ItemId::parse).ok_or_else(|| bad("item", "bad_item_id"))?,
    };
    match item {
        ItemId::Charge(_) | ItemId::Precond(_) | ItemId::BatteryHeat(_) => Ok(()),
        _ => Err(bad("item", "not_deletable")),
    }
}

fn warmup_set(args: &Map<String, Value>) -> Result<(), ArgError> {
    check_fields(
        &[BASE_VERSION],
        args,
        &["on", "mode", "low_dc", "high_dc", "target_dc", "how", "start", "end", "days"],
    )?;
    validate_item_fields("warmup", args, &["base_version"])
}

/// The resend class of a verb (I.5): whether a send that got no usable answer from the car may be sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resend {
    /// Sending it twice leaves the car as sending it once: resent while the deadline allows.
    Safe,
    /// Not idempotent (or a one-shot action): never resent after a send with no usable answer.
    Once,
}

impl Resend {
    pub fn name(self) -> &'static str {
        match self {
            Resend::Safe => "safe",
            Resend::Once => "once",
        }
    }
}

/// `resend(verb, args)` (I.5, E.3 "resend"). `volume` depends on args: `delta` is `once`, `abs_x10` is `safe`;
/// `tonneau` `open`/`close` are `once`, `stop` is `safe`. Every powered motion (trunk, doors, charge-port close,
/// windows, sunroof, tonneau) is `once`: if the first frame worked but its answer was lost and a person or the car's
/// pinch protection stopped or reversed the motion, a resend would start it again. Latch releases (`frunk-open`,
/// `charge-port-open`, `charge-cable-unlatch`), stops and state setters stay `safe`.
/// For system verbs and Pi-only cases (no BLE send) the class is `safe` and unused.
pub fn resend(verb: &Verb, args: &Map<String, Value>) -> Resend {
    match verb.name {
        "auto-secure"
        | "remote-start"
        | "honk"
        | "flash"
        | "homelink"
        | "media-toggle"
        | "media-next"
        | "media-prev"
        | "media-fav-next"
        | "media-fav-prev"
        | "speed-limit-activate"
        | "speed-limit-deactivate"
        | "speed-limit-clear-pin"
        | "valet-mode"
        | "valet-reset-pin"
        | "pin-to-drive"
        | "pin-to-drive-reset"
        | "sw-update-schedule"
        | "key-add"
        | "key-temporary"
        | "trunk-open"
        | "trunk-close"
        | "door-open"
        | "door-close"
        | "charge-port-close"
        | "windows-vent"
        | "windows-close"
        | "sunroof" => Resend::Once,
        "tonneau" if matches!(s(args, "action"), Some("open" | "close")) => Resend::Once,
        "volume" if args.get("delta").is_some_and(|v| !v.is_null()) => Resend::Once,
        _ => Resend::Safe,
    }
}
