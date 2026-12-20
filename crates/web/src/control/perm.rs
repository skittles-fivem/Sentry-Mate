//! Who may send which car command, and what is asked of them first (docs/car-control.md, F): the settings document as
//! types ([`Control`], kept by [`super::settings`]) and pure functions over it, with no database, clock or request in
//! them.
//!
//! - [`may`]: whether an account may use a verb on a car. Checked on every command, and again when a scheduled one
//!   fires.
//! - [`steps`]: what a risky (T2) command asks for before it is sent. Nothing, unless the account itself, an admin or
//!   the car code asks for it.
//! - [`may_view_sched`]: the Schedules tab.
//! - [`level`]: how much a change of the document asks for: the password alone when it only takes rights away or adds
//!   protection, else the two-step code too (G.4).
//! - [`Grant::check`], [`Car::check`]: what may be saved.
//!
//! Every field is off or empty until an admin says otherwise, so a document of an older version reads as it was. The one
//! exception takes nothing away at home: [`Control::outside_password`] is on until an admin turns it off.

use carlink::registry::{self, Group, Name, VERBS, Verb};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The document's version.
const V: u32 = 1;

/// The whole setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Control {
    pub v: u32,
    /// The switch for every car.
    pub enabled: bool,
    /// A risky command that comes from outside the home network asks for the account's password, whoever sends it and
    /// to whichever car. On by itself, also in a document from before there was a choice.
    pub outside_password: bool,
    /// Account id (`a2`) -> the steps it asks of itself, on every car.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub steps: BTreeMap<String, Steps>,
    /// Car id (`c1`) -> its settings.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cars: BTreeMap<String, Car>,
    /// Admins who came to see a car with control on, for the notice to the others.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub admin_gained: Vec<Gained>,
}

impl Default for Control {
    fn default() -> Control {
        Control {
            v: V,
            enabled: false,
            outside_password: true,
            steps: BTreeMap::new(),
            cars: BTreeMap::new(),
            admin_gained: Vec::new(),
        }
    }
}

/// The account's password and a code of its authenticator app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Steps {
    pub password: bool,
    pub code: bool,
}

impl Steps {
    fn or(self, o: Steps) -> Steps {
        Steps { password: self.password || o.password, code: self.code || o.code }
    }

    /// Whether `self` asks for less than `before` did.
    fn lower_than(self, before: Steps) -> bool {
        (before.password && !self.password) || (before.code && !self.code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gained {
    pub car: String,
    pub account: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Car {
    pub enabled: bool,
    /// The verb groups on for the car (`basic` follows them, and is never listed).
    pub groups: BTreeSet<String>,
    pub verbs_off: BTreeSet<String>,
    pub remote_start: bool,
    pub key_mgmt: bool,
    pub key_temporary: bool,
    /// Commands Sentry Mate sends at set times (not the group `schedules`, the car's own).
    pub schedules: bool,
    /// Turned off by the server itself (`takeover`, `needs_repair`), until an admin turns it back on.
    pub auto_off: Option<String>,
    /// Every risky command asks for a code the Pi checks.
    pub car_code: bool,
    /// Asked of everyone on this car, admins included.
    pub min: Steps,
    /// An admin's account id -> their car-code slot on this car's Pi.
    pub admin_cc: BTreeMap<String, String>,
    /// Account id -> what it may do.
    pub grants: BTreeMap<String, Grant>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantRole {
    Driver,
    #[default]
    Viewer,
}

/// The car's and the Pi's own schedules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sched {
    #[default]
    None,
    View,
    Edit,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    pub role: GrantRole,
    pub groups: BTreeSet<String>,
    pub allow: BTreeSet<String>,
    pub deny: BTreeSet<String>,
    pub sched: Sched,
    /// Risky commands too.
    pub t2: bool,
    pub cc_slot: Option<String>,
    /// Asked of this account on this car.
    pub min: Steps,
    pub expires_ms: Option<u64>,
    /// The admin who gave it, and when.
    pub by: String,
    pub at_ms: u64,
}

/// Who asks, as the accounts say now.
#[derive(Debug, Clone, Copy)]
pub struct Who<'a> {
    /// `a2`.
    pub id: &'a str,
    pub admin: bool,
    /// Whether the account sees the car.
    pub sees: bool,
}

/// Why [`may`] says no.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// No verb a person sends (a system or internal one included).
    UnknownVerb,
    /// The account does not see the car: answered as a car that does not exist.
    NoSuchCar,
    ControlOff,
    /// The car's control, or this command on the car, is off.
    CarOff,
    Unpaired,
    GroupNotGranted,
    AdminOnly,
    T2NotGranted,
    ExpiredGrant,
}

impl Refused {
    /// The `reason` of a `403 not_allowed`.
    pub fn reason(self) -> &'static str {
        match self {
            Refused::UnknownVerb => "unknown_verb",
            Refused::NoSuchCar => "no_such_car",
            Refused::ControlOff => "control_off",
            Refused::CarOff => "car_off",
            Refused::Unpaired => "unpaired",
            Refused::GroupNotGranted => "group_not_granted",
            Refused::AdminOnly => "admin_only",
            Refused::T2NotGranted => "t2_not_granted",
            Refused::ExpiredGrant => "expired_grant",
        }
    }
}

impl Car {
    /// Whether commands may go to it: on, and not turned off by the server itself.
    pub fn on(&self) -> bool {
        self.enabled && self.auto_off.is_none()
    }

    /// `car_group_on`.
    fn group_on(&self, g: Group) -> bool {
        match g {
            Group::Basic => self.groups.iter().any(|g| g != Group::Schedules.name()),
            g => self.groups.contains(g.name()),
        }
    }

    /// Whether the car's own settings let this command through.
    fn lets(&self, verb: &Verb, args: &Map<String, Value>) -> bool {
        self.group_on(registry::group(verb, args))
            && !self.verbs_off.contains(verb.name)
            && match verb.name {
                "remote-start" => self.remote_start,
                "key-add" | "key-remove" => self.key_mgmt,
                "key-temporary" => self.key_temporary,
                _ => true,
            }
    }

    /// What can't be saved: the field, and why.
    pub fn check(&self) -> Result<(), (&'static str, String)> {
        if let Some(g) = self.groups.iter().find(|g| Group::from_allow_name(g).is_none()) {
            return Err(("groups", format!("There is no group \"{g}\" to turn on.")));
        }
        known_verbs("verbs_off", &self.verbs_off)
    }
}

impl Grant {
    pub fn expired(&self, now: u64) -> bool {
        self.expires_ms.is_some_and(|e| now >= e)
    }

    /// Whether a driver's grant gives this verb (not `wake`'s implied one).
    fn gives(&self, verb: &Verb, args: &Map<String, Value>) -> bool {
        let g = registry::group(verb, args);
        !self.deny.contains(verb.name)
            && !admin_only(verb, g)
            && match g {
                Group::Schedules => self.sched == Sched::Edit,
                g => self.groups.contains(g.name()) || self.allow.contains(verb.name),
            }
    }

    /// Whether `wake` comes with another verb the account can really use on the car.
    fn implies_wake(&self, car: &Car) -> bool {
        let close: Map<String, Value> = [("action".to_string(), json!("close"))].into_iter().collect();
        VERBS.iter().filter(|v| !v.internal && v.name != "wake").any(|v| {
            [&Map::new(), &close].into_iter().any(|args| {
                registry::group(v, args) != Group::Schedules
                    && self.gives(v, args)
                    && car.lets(v, args)
                    && (registry::tier(v, args) < 2 || self.t2)
            })
        })
    }

    /// What can't be saved: the field, and why.
    pub fn check(&self) -> Result<(), (&'static str, String)> {
        let grantable =
            |g: &&String| Group::from_allow_name(g).is_some_and(|g| !g.admin_only() && g != Group::Schedules);
        if self.groups.contains(Group::Schedules.name()) {
            return Err(("groups", "Schedules are given with \"sched\", not as a group.".into()));
        }
        if let Some(g) = self.groups.iter().find(|g| !grantable(g)) {
            return Err(("groups", format!("The group \"{g}\" can't be given to a driver.")));
        }
        known_verbs("allow", &self.allow)?;
        known_verbs("deny", &self.deny)?;
        for name in &self.allow {
            let Some(v) = registry::row(name) else { continue };
            if v.admin_only() {
                return Err(("allow", format!("\"{name}\" is for admins only.")));
            }
            if v.group == Group::Schedules {
                return Err(("allow", format!("\"{name}\" comes with \"sched\": \"edit\".")));
            }
        }
        if self.role == GrantRole::Viewer {
            if !self.groups.is_empty() || !self.allow.is_empty() || self.t2 {
                return Err(("role", "A viewer can't be given commands: make them a driver.".into()));
            }
            if self.sched == Sched::Edit {
                return Err(("sched", "A viewer can see the schedules, not change them.".into()));
            }
        }
        if self.cc_slot.as_ref().is_some_and(|s| !carlink::carcode::is_slot_id(s)) {
            return Err(("cc_slot", SLOT_FORM.into()));
        }
        Ok(())
    }
}

pub const SLOT_FORM: &str = "A car-code slot is cc- and 8 characters (0-9, a-f), as the Sentry USB shows it.";

fn known_verbs(field: &'static str, names: &BTreeSet<String>) -> Result<(), (&'static str, String)> {
    match names.iter().find(|n| command(n).is_none()) {
        Some(n) => Err((field, format!("There is no command \"{n}\"."))),
        None => Ok(()),
    }
}

fn admin_only(verb: &Verb, group: Group) -> bool {
    verb.admin_only() || group.admin_only()
}

/// The verb a person can send by this name (no system, internal or blocked one).
pub fn command(name: &str) -> Option<&'static Verb> {
    match registry::classify(name) {
        Name::Verb(v) if v.group != Group::System => Some(v),
        _ => None,
    }
}

/// Whether `who` may use `verb` with `args` (that passed the registry's check) on `car` now. `verified`: the car's
/// pairing is ([`super::pairing::PairState::Verified`]).
pub fn may(
    s: &Control,
    who: Who<'_>,
    car: &str,
    verified: bool,
    verb: &str,
    args: &Map<String, Value>,
    now: u64,
) -> Result<&'static Verb, Refused> {
    let verb = command(verb).ok_or(Refused::UnknownVerb)?;
    if !who.sees {
        return Err(Refused::NoSuchCar);
    }
    if !s.enabled {
        return Err(Refused::ControlOff);
    }
    let c = s.cars.get(car).filter(|c| c.on()).ok_or(Refused::CarOff)?;
    if !verified {
        return Err(Refused::Unpaired);
    }
    if !who.admin {
        let g = c.grants.get(who.id).filter(|g| g.role == GrantRole::Driver).ok_or(Refused::GroupNotGranted)?;
        if g.expired(now) {
            return Err(Refused::ExpiredGrant);
        }
        if admin_only(verb, registry::group(verb, args)) {
            return Err(Refused::AdminOnly);
        }
        let waking = verb.name == "wake" && !g.deny.contains("wake") && g.implies_wake(c);
        if !g.gives(verb, args) && !waking {
            return Err(Refused::GroupNotGranted);
        }
        if registry::tier(verb, args) >= 2 && !g.t2 {
            return Err(Refused::T2NotGranted);
        }
    }
    if c.lets(verb, args) { Ok(verb) } else { Err(Refused::CarOff) }
}

/// What a command asks for before it is sent ([`steps`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    pub password: bool,
    pub code: bool,
    pub car_code: bool,
    /// The slot the Pi checks the car code with (`None` with `car_code`: the command can't be sent).
    pub slot: Option<String>,
}

/// What an admin asks of this account on this car, whatever it asks of itself.
pub fn minimum(s: &Control, who: Who<'_>, car: &str) -> Steps {
    let Some(c) = s.cars.get(car) else { return Steps::default() };
    let own = if who.admin { None } else { c.grants.get(who.id) };
    c.min.or(own.map(|g| g.min).unwrap_or_default())
}

/// What a risky (T2) command of `who` on `car` asks for. `pi_car_code`: the Pi's own switch, from its last verified
/// status. `outside`: the request does not come from the home network.
pub fn risky_steps(s: &Control, who: Who<'_>, car: &str, pi_car_code: bool, outside: bool) -> Asked {
    let c = s.cars.get(car);
    let asked = s.steps.get(who.id).copied().unwrap_or_default().or(minimum(s, who, car));
    let slot = c.and_then(|c| {
        if who.admin { c.admin_cc.get(who.id).cloned() } else { c.grants.get(who.id).and_then(|g| g.cc_slot.clone()) }
    });
    Asked {
        password: asked.password || (outside && s.outside_password),
        code: asked.code,
        car_code: pi_car_code || c.is_some_and(|c| c.car_code),
        slot,
    }
}

/// [`risky_steps`] for a risky command, nothing for any other. Only asked once [`may`] said yes.
pub fn steps(
    s: &Control,
    who: Who<'_>,
    car: &str,
    verb: &Verb,
    args: &Map<String, Value>,
    pi_car_code: bool,
    outside: bool,
) -> Asked {
    if registry::tier(verb, args) < 2 { Asked::default() } else { risky_steps(s, who, car, pi_car_code, outside) }
}

/// The Schedules tab: also while commands are off by themselves or the pairing is not verified (the tab then shows what
/// came last). It gives no verb.
pub fn may_view_sched(s: &Control, who: Who<'_>, car: &str, now: u64) -> bool {
    let Some(c) = s.cars.get(car).filter(|c| s.enabled && c.enabled && c.group_on(Group::Schedules)) else {
        return false;
    };
    who.sees && (who.admin || c.grants.get(who.id).is_some_and(|g| g.sched >= Sched::View && !g.expired(now)))
}

/// An account's control role on a car (`None`: the car's control is not for it).
pub fn role(s: &Control, who: Who<'_>, car: &str, now: u64) -> Option<&'static str> {
    if !who.sees {
        return None;
    }
    if who.admin {
        return Some("admin");
    }
    let g = s.cars.get(car)?.grants.get(who.id).filter(|g| !g.expired(now))?;
    Some(match g.role {
        GrantRole::Driver => "driver",
        GrantRole::Viewer => "viewer",
    })
}

// ---- what a change asks for

/// What a change of the document asks of who makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Nothing more is allowed than before: the password alone, so that an emergency off is one field.
    Password,
    /// The password, and a two-step code when two-step sign-in is on.
    Full,
}

/// How much the change from `before` to `after` asks for. Anything allowed that was not, or asked for no more: `Full`.
pub fn level(before: &Control, after: &Control) -> Level {
    let (none, no_car) = (Steps::default(), Car::default());
    let own_steps = before.steps.iter().any(|(a, s)| after.steps.get(a).unwrap_or(&none).lower_than(*s));
    let slugs: BTreeSet<&String> = before.cars.keys().chain(after.cars.keys()).collect();
    let cars =
        slugs.into_iter().any(|c| adds(before.cars.get(c).unwrap_or(&no_car), after.cars.get(c).unwrap_or(&no_car)));
    let outside = before.outside_password && !after.outside_password;
    if (after.enabled && !before.enabled) || outside || own_steps || cars { Level::Full } else { Level::Password }
}

fn adds(b: &Car, a: &Car) -> bool {
    let on = |b: bool, a: bool| a && !b;
    on(b.enabled, a.enabled)
        || !a.groups.is_subset(&b.groups)
        || !b.verbs_off.is_subset(&a.verbs_off)
        || on(b.remote_start, a.remote_start)
        || on(b.key_mgmt, a.key_mgmt)
        || on(b.key_temporary, a.key_temporary)
        || on(b.schedules, a.schedules)
        || (b.auto_off.is_some() && a.auto_off.is_none())
        || on(a.car_code, b.car_code)
        || a.min.lower_than(b.min)
        || a.admin_cc.iter().any(|(who, slot)| b.admin_cc.get(who) != Some(slot))
        || a.grants.iter().any(|(who, g)| b.grants.get(who).is_none_or(|was| gives_more(was, g)))
}

fn gives_more(b: &Grant, a: &Grant) -> bool {
    let until = |g: &Grant| g.expires_ms.unwrap_or(u64::MAX);
    (a.role == GrantRole::Driver && b.role != GrantRole::Driver)
        || !a.groups.is_subset(&b.groups)
        || !a.allow.is_subset(&b.allow)
        || !b.deny.is_subset(&a.deny)
        || a.sched > b.sched
        || (a.t2 && !b.t2)
        || (a.cc_slot.is_some() && a.cc_slot != b.cc_slot)
        || a.min.lower_than(b.min)
        || until(a) > until(b)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: u64 = 1_790_000_000_000;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    const ADMIN: Who<'_> = Who { id: "a1", admin: true, sees: true };
    const DRIVER: Who<'_> = Who { id: "a2", admin: false, sees: true };

    fn driver(groups: &[&str]) -> Grant {
        Grant { role: GrantRole::Driver, groups: set(groups), t2: true, ..Grant::default() }
    }

    /// Everything on for c1, and a driver of `g`.
    fn all_on(g: Grant) -> Control {
        let car = Car {
            enabled: true,
            groups: Group::SWITCHABLE.iter().map(|g| g.name().to_string()).collect(),
            remote_start: true,
            key_mgmt: true,
            key_temporary: true,
            grants: BTreeMap::from([("a2".to_string(), g)]),
            ..Car::default()
        };
        Control { enabled: true, cars: BTreeMap::from([("c1".to_string(), car)]), ..Control::default() }
    }

    fn ask(s: &Control, who: Who<'_>, verb: &str, a: Value) -> Result<(), Refused> {
        may(s, who, "c1", true, verb, &args(a), NOW).map(|v| assert_eq!(v.name, verb))
    }

    #[test]
    fn may_clause_by_clause() {
        use Refused::*;
        let base = || all_on(driver(&["security", "access", "charging", "comfort", "alerts", "media"]));
        type Change = fn(&mut Control);
        type Row = (&'static str, Change, &'static str, Result<(), Refused>, Result<(), Refused>);
        fn car(s: &mut Control) -> &mut Car {
            s.cars.get_mut("c1").unwrap()
        }
        fn grant(s: &mut Control) -> &mut Grant {
            car(s).grants.get_mut("a2").unwrap()
        }
        // (what is changed, the verb, what an admin gets, what the driver gets)
        let table: &[Row] = &[
            ("all on", |_| {}, "unlock", Ok(()), Ok(())),
            ("T0", |_| {}, "climate-on", Ok(()), Ok(())),
            ("global off", |s| s.enabled = false, "unlock", Err(ControlOff), Err(ControlOff)),
            ("car off", |s| car(s).enabled = false, "lock", Err(CarOff), Err(CarOff)),
            ("no such settings", |s| s.cars.clear(), "lock", Err(CarOff), Err(CarOff)),
            ("auto off", |s| car(s).auto_off = Some("takeover".into()), "lock", Err(CarOff), Err(CarOff)),
            ("group off", |s| car(s).groups = set(&["comfort"]), "lock", Err(CarOff), Err(CarOff)),
            ("verb off", |s| car(s).verbs_off = set(&["honk"]), "honk", Err(CarOff), Err(CarOff)),
            ("remote start off", |s| car(s).remote_start = false, "remote-start", Err(CarOff), Err(AdminOnly)),
            ("remote start on", |_| {}, "remote-start", Ok(()), Err(AdminOnly)),
            ("keys off", |s| car(s).key_mgmt = false, "key-add", Err(CarOff), Err(AdminOnly)),
            ("keys off, remove", |s| car(s).key_mgmt = false, "key-remove", Err(CarOff), Err(AdminOnly)),
            ("keys off, temporary on", |s| car(s).key_mgmt = false, "key-temporary", Ok(()), Err(AdminOnly)),
            ("temporary off", |s| car(s).key_temporary = false, "key-temporary", Err(CarOff), Err(AdminOnly)),
            ("admin group", |_| {}, "valet-mode", Ok(()), Err(AdminOnly)),
            ("software", |_| {}, "sw-update-cancel", Ok(()), Err(AdminOnly)),
            ("security, not its admin verbs", |_| {}, "pin-to-drive", Ok(()), Err(AdminOnly)),
            ("no grant", |s| car(s).grants.clear(), "lock", Ok(()), Err(GroupNotGranted)),
            ("another group", |s| grant(s).groups = set(&["comfort"]), "lock", Ok(()), Err(GroupNotGranted)),
            (
                "a verb alone",
                |s| (grant(s).groups, grant(s).allow) = (set(&[]), set(&["lock"])),
                "lock",
                Ok(()),
                Ok(()),
            ),
            ("deny over the group", |s| grant(s).deny = set(&["lock"]), "lock", Ok(()), Err(GroupNotGranted)),
            (
                "deny over allow",
                |s| (grant(s).allow, grant(s).deny) = (set(&["lock"]), set(&["lock"])),
                "lock",
                Ok(()),
                Err(GroupNotGranted),
            ),
            ("expired", |s| grant(s).expires_ms = Some(NOW), "lock", Ok(()), Err(ExpiredGrant)),
            ("not yet", |s| grant(s).expires_ms = Some(NOW + 1), "lock", Ok(()), Ok(())),
            ("T2 not given", |s| grant(s).t2 = false, "unlock", Ok(()), Err(T2NotGranted)),
            ("T2 not given, T1", |s| grant(s).t2 = false, "honk", Ok(()), Ok(())),
            ("a viewer", |s| grant(s).role = GrantRole::Viewer, "lock", Ok(()), Err(GroupNotGranted)),
            ("a viewer and wake", |s| grant(s).role = GrantRole::Viewer, "wake", Ok(()), Err(GroupNotGranted)),
            ("schedules not given", |_| {}, "sched-delete", Ok(()), Err(GroupNotGranted)),
            ("schedules to look at", |s| grant(s).sched = Sched::View, "warmup-set", Ok(()), Err(GroupNotGranted)),
            ("schedules to change", |s| grant(s).sched = Sched::Edit, "warmup-set", Ok(()), Ok(())),
            ("heating is comfort", |_| {}, "warmup-test-start", Ok(()), Ok(())),
            ("wake", |_| {}, "wake", Ok(()), Ok(())),
            ("wake denied", |s| grant(s).deny = set(&["wake"]), "wake", Ok(()), Err(GroupNotGranted)),
            (
                "only the car's schedules on",
                |s| car(s).groups = set(&["schedules"]),
                "wake",
                Err(CarOff),
                Err(GroupNotGranted),
            ),
        ];
        for (what, change, verb, admin, drv) in table {
            let mut s = base();
            change(&mut s);
            assert_eq!(ask(&s, ADMIN, verb, json!({})), *admin, "{what}: an admin's {verb}");
            assert_eq!(ask(&s, DRIVER, verb, json!({})), *drv, "{what}: the driver's {verb}");
        }
        let s = base();
        for who in [ADMIN, DRIVER] {
            let unseen = Who { sees: false, ..who };
            assert_eq!(ask(&s, unseen, "lock", json!({})), Err(NoSuchCar));
            assert_eq!(may(&s, who, "c1", false, "lock", &Map::new(), NOW).err(), Some(Unpaired));
            assert_eq!(may(&s, who, "c2", true, "lock", &Map::new(), NOW).err(), Some(CarOff));
            // the server's own verbs, the Pi's internal ones, and names that are none
            for verb in [
                "ping",
                "cancel",
                "log-sync",
                "log-push-now",
                "rotate-key",
                "charge-schedule-add",
                "summon",
                "boombox",
                "",
            ] {
                assert_eq!(ask(&s, who, verb, json!({})), Err(UnknownVerb), "{verb}");
            }
        }
    }

    #[test]
    fn what_a_verb_does_decides() {
        let (close, vent) = (json!({ "action": "close" }), json!({ "action": "vent" }));
        let s = all_on(Grant { t2: false, ..driver(&["comfort"]) });
        assert_eq!(ask(&s, DRIVER, "sunroof", close.clone()), Ok(()));
        assert_eq!(ask(&s, DRIVER, "sunroof", vent.clone()), Err(Refused::GroupNotGranted));
        let s = all_on(Grant { t2: false, ..driver(&["access"]) });
        assert_eq!(ask(&s, DRIVER, "sunroof", vent), Err(Refused::T2NotGranted));
        assert_eq!(ask(&s, DRIVER, "sunroof", close.clone()), Err(Refused::GroupNotGranted));
        assert_eq!(ask(&s, DRIVER, "tonneau", close), Ok(()));
        assert_eq!(ask(&s, DRIVER, "tonneau", json!({ "action": "open" })), Err(Refused::T2NotGranted));
    }

    #[test]
    fn wake_comes_with_a_verb_that_can_be_used() {
        let no = Err(Refused::GroupNotGranted);
        // schedules alone give no wake, nor do verbs the car has off or that need t2
        assert_eq!(ask(&all_on(Grant { sched: Sched::Edit, ..driver(&[]) }), DRIVER, "wake", json!({})), no);
        let mut s = all_on(Grant { allow: set(&["honk"]), ..driver(&[]) });
        assert_eq!(ask(&s, DRIVER, "wake", json!({})), Ok(()));
        s.cars.get_mut("c1").unwrap().verbs_off = set(&["honk"]);
        assert_eq!(ask(&s, DRIVER, "wake", json!({})), no);
        let only_t2 = Grant { allow: set(&["unlock"]), t2: false, ..driver(&[]) };
        assert_eq!(ask(&all_on(only_t2.clone()), DRIVER, "wake", json!({})), no);
        assert_eq!(ask(&all_on(Grant { t2: true, ..only_t2 }), DRIVER, "wake", json!({})), Ok(()));
        // (a verb given only for what it does with some args)
        let closing = Grant { allow: set(&["sunroof"]), t2: false, ..driver(&[]) };
        assert_eq!(ask(&all_on(closing), DRIVER, "wake", json!({})), Ok(()));
    }

    #[test]
    fn steps_source_by_source() {
        let unlock = registry::row("unlock").unwrap();
        type Change = fn(&mut Control);
        fn car(s: &mut Control) -> &mut Car {
            s.cars.get_mut("c1").unwrap()
        }
        fn grant(s: &mut Control) -> &mut Grant {
            car(s).grants.get_mut("a2").unwrap()
        }
        const PW: Steps = Steps { password: true, code: false };
        const CODE: Steps = Steps { password: false, code: true };
        // (what is set, the Pi's switch, (password, code, car code) for the admin, and for the driver)
        type Want = (bool, bool, bool);
        let none: Want = (false, false, false);
        let table: &[(&str, Change, bool, Want, Want)] = &[
            ("nothing", |_| {}, false, none, none),
            ("the driver's own", |s| _ = s.steps.insert("a2".into(), PW), false, none, (true, false, false)),
            ("the admin's own", |s| _ = s.steps.insert("a1".into(), CODE), false, (false, true, false), none),
            ("the car's", |s| car(s).min = PW, false, (true, false, false), (true, false, false)),
            ("the car's code", |s| car(s).min = CODE, false, (false, true, false), (false, true, false)),
            ("the grant's", |s| grant(s).min = CODE, false, none, (false, true, false)),
            ("the car code", |s| car(s).car_code = true, false, (false, false, true), (false, false, true)),
            ("the Pi's switch", |_| {}, true, (false, false, true), (false, false, true)),
            (
                "one's own off does not undo a minimum",
                |s| {
                    s.steps.insert("a2".into(), Steps::default());
                    grant(s).min = PW;
                },
                false,
                none,
                (true, false, false),
            ),
            (
                "one's own adds to it",
                |s| {
                    s.steps.insert("a2".into(), CODE);
                    grant(s).min = PW;
                },
                false,
                none,
                (true, true, false),
            ),
        ];
        for (what, change, pi, admin, drv) in table {
            let mut s = all_on(driver(&["access"]));
            change(&mut s);
            for (who, want) in [(ADMIN, admin), (DRIVER, drv)] {
                let a = steps(&s, who, "c1", unlock, &Map::new(), *pi, false);
                assert_eq!((a.password, a.code, a.car_code), *want, "{what}: {}", who.id);
                // never for a T0 or T1 command
                for verb in ["climate-on", "honk", "trunk-close"] {
                    let a = steps(&s, who, "c1", registry::row(verb).unwrap(), &Map::new(), *pi, true);
                    assert_eq!(a, Asked::default(), "{what}: {verb}");
                }
            }
        }
        // away from home: the password of everyone, admins too, beside what else is asked, until the switch is off
        let mut s = all_on(driver(&["access"]));
        assert!(serde_json::from_value::<Control>(json!({ "enabled": true })).unwrap().outside_password);
        for who in [ADMIN, DRIVER] {
            let asked = |s: &Control, outside| {
                let a = steps(s, who, "c1", unlock, &Map::new(), true, outside);
                (a.password, a.code, a.car_code)
            };
            assert_eq!((asked(&s, true), asked(&s, false)), ((true, false, true), (false, false, true)));
            s.outside_password = false;
            assert_eq!(asked(&s, true), (false, false, true));
            s.cars.get_mut("c1").unwrap().min = PW;
            assert_eq!(asked(&s, true), (true, false, true), "the car's own minimum stays");
            s = all_on(driver(&["access"]));
        }
        let mut s = all_on(Grant { cc_slot: Some("cc-00000002".into()), ..driver(&["access"]) });
        let slot = |s: &Control, who| steps(s, who, "c1", unlock, &Map::new(), true, false).slot;
        assert_eq!((slot(&s, ADMIN), slot(&s, DRIVER).as_deref()), (None, Some("cc-00000002")));
        s.cars.get_mut("c1").unwrap().admin_cc.insert("a1".into(), "cc-00000001".into());
        assert_eq!(slot(&s, ADMIN).as_deref(), Some("cc-00000001"));
        assert_eq!(minimum(&s, DRIVER, "c1"), Steps::default());
    }

    #[test]
    fn who_sees_the_schedules() {
        let view = |s: &Control, who| may_view_sched(s, who, "c1", NOW);
        let with = |sched, role| all_on(Grant { sched, role, ..Grant::default() });
        use GrantRole::*;
        for (sched, role, sees) in [
            (Sched::None, Driver, false),
            (Sched::View, Driver, true),
            (Sched::Edit, Driver, true),
            (Sched::View, Viewer, true),
        ] {
            let s = with(sched, role);
            assert_eq!((view(&s, ADMIN), view(&s, DRIVER)), (true, sees), "{sched:?} {role:?}");
        }
        let on = with(Sched::View, Viewer);
        let gone = |f: fn(&mut Control)| {
            let mut s = on.clone();
            f(&mut s);
            (view(&s, ADMIN), view(&s, DRIVER))
        };
        assert_eq!(gone(|s| s.enabled = false), (false, false));
        assert_eq!(gone(|s| s.cars.get_mut("c1").unwrap().enabled = false), (false, false));
        assert_eq!(gone(|s| _ = s.cars.get_mut("c1").unwrap().groups.remove("schedules")), (false, false));
        assert_eq!(gone(|s| s.cars.get_mut("c1").unwrap().auto_off = Some("takeover".into())), (true, true));
        let expired = |s: &mut Control| {
            s.cars.get_mut("c1").unwrap().grants.get_mut("a2").unwrap().expires_ms = Some(NOW);
        };
        assert_eq!(gone(expired), (true, false));
        assert!(!view(&on, Who { sees: false, ..ADMIN }) && !view(&on, Who { sees: false, ..DRIVER }));
        assert!(!view(&on, Who { id: "a3", ..DRIVER }));
    }

    #[test]
    fn what_a_change_asks_for() {
        let mut full = all_on(Grant {
            allow: set(&["lock"]),
            deny: set(&["honk"]),
            sched: Sched::View,
            cc_slot: Some("cc-00000002".into()),
            min: Steps { password: true, code: true },
            expires_ms: Some(NOW + 10),
            ..driver(&["comfort"])
        });
        full.steps.insert("a2".into(), Steps { password: true, code: true });
        {
            let c = full.cars.get_mut("c1").unwrap();
            c.schedules = true;
            c.car_code = true;
            c.min = Steps { password: true, code: true };
            c.verbs_off = set(&["flash"]);
            c.admin_cc.insert("a1".into(), "cc-00000001".into());
        }
        type Change = fn(&mut Control);
        fn car(s: &mut Control) -> &mut Car {
            s.cars.get_mut("c1").unwrap()
        }
        fn grant(s: &mut Control) -> &mut Grant {
            car(s).grants.get_mut("a2").unwrap()
        }
        // each takes a right away or adds protection: the password alone, and the two-step code too to undo it
        let offs: &[(&str, Change)] = &[
            ("global", |s| s.enabled = false),
            ("car", |s| car(s).enabled = false),
            ("group", |s| _ = car(s).groups.remove("media")),
            ("verb off", |s| _ = car(s).verbs_off.insert("honk".into())),
            ("remote start", |s| car(s).remote_start = false),
            ("keys", |s| car(s).key_mgmt = false),
            ("temporary keys", |s| car(s).key_temporary = false),
            ("scheduled commands", |s| car(s).schedules = false),
            ("turned off by itself", |s| car(s).auto_off = Some("takeover".into())),
            ("an admin's slot", |s| car(s).admin_cc.clear()),
            ("the grant", |s| car(s).grants.clear()),
            ("a viewer now", |s| grant(s).role = GrantRole::Viewer),
            ("a group of it", |s| grant(s).groups.clear()),
            ("a verb of it", |s| grant(s).allow.clear()),
            ("a verb denied", |s| _ = grant(s).deny.insert("lock".into())),
            ("the schedules", |s| grant(s).sched = Sched::None),
            ("risky commands", |s| grant(s).t2 = false),
            ("the slot", |s| grant(s).cc_slot = None),
            ("sooner", |s| grant(s).expires_ms = Some(NOW + 9)),
        ];
        for (what, change) in offs {
            let mut less = full.clone();
            change(&mut less);
            assert_ne!(less, full, "{what}");
            assert_eq!(level(&full, &less), Level::Password, "{what}: off");
            assert_eq!(level(&less, &full), Level::Full, "{what}: on");
        }
        // protection taken away: the code too, and the password alone to add it again
        let lower: &[(&str, Change)] = &[
            ("one's own steps", |s| s.steps.clear()),
            ("one of them", |s| s.steps.get_mut("a2").unwrap().code = false),
            ("the password away from home", |s| s.outside_password = false),
            ("the car's password", |s| car(s).min.password = false),
            ("the car's code", |s| car(s).min.code = false),
            ("the car code", |s| car(s).car_code = false),
            ("the grant's password", |s| grant(s).min.password = false),
            ("the grant's code", |s| grant(s).min.code = false),
        ];
        for (what, change) in lower {
            let mut less = full.clone();
            change(&mut less);
            assert_eq!(level(&full, &less), Level::Full, "{what}: lowered");
            assert_eq!(level(&less, &full), Level::Password, "{what}: raised");
        }
        let both = |f: Change| {
            let mut s = full.clone();
            f(&mut s);
            level(&full, &s)
        };
        assert_eq!(both(|s| grant(s).cc_slot = Some("cc-00000003".into())), Level::Full, "another slot");
        assert_eq!(both(|s| grant(s).expires_ms = None), Level::Full, "for good");
        assert_eq!(both(|s| (car(s).enabled, car(s).remote_start) = (false, false)), Level::Password);
        assert_eq!(level(&full, &full), Level::Password);
        // an added minimum beside an added right is still an added right
        let mut mixed = full.clone();
        grant(&mut mixed).groups = set(&["media"]);
        assert_eq!(level(&full, &mixed), Level::Full);
    }

    #[test]
    fn what_may_be_saved() {
        let bad = |g: Grant| g.check().unwrap_err().0;
        assert!(driver(&["security", "access", "charging", "comfort", "alerts", "media"]).check().is_ok());
        for g in ["schedules", "software", "admin", "basic", "system", "internal", "doors"] {
            assert_eq!(bad(driver(&[g])), "groups", "{g}");
        }
        for v in ["remote-start", "pin-to-drive", "valet-mode", "sw-update-cancel", "sched-add", "warmup-set"] {
            assert_eq!(bad(Grant { allow: set(&[v]), ..driver(&[]) }), "allow", "{v}");
        }
        for v in ["ping", "rotate-key", "summon", "charge-schedule-add", "nothing"] {
            assert_eq!(bad(Grant { allow: set(&[v]), ..driver(&[]) }), "allow", "{v}");
            assert_eq!(bad(Grant { deny: set(&[v]), ..driver(&[]) }), "deny", "{v}");
            assert_eq!(Car { verbs_off: set(&[v]), ..Car::default() }.check().unwrap_err().0, "verbs_off");
        }
        assert!(Grant { allow: set(&["warmup-test-start", "lock"]), ..driver(&[]) }.check().is_ok());
        assert!(Grant { deny: set(&["sched-add", "remote-start"]), ..driver(&[]) }.check().is_ok());
        let viewer = Grant { sched: Sched::View, ..Grant::default() };
        assert!(viewer.check().is_ok());
        assert_eq!(bad(Grant { sched: Sched::Edit, ..viewer.clone() }), "sched");
        assert_eq!(bad(Grant { t2: true, ..viewer.clone() }), "role");
        assert_eq!(bad(Grant { groups: set(&["comfort"]), ..viewer.clone() }), "role");
        for slot in ["cc-1a2b3c4", "cc-1A2B3C4D", "1a2b3c4d", ""] {
            assert_eq!(bad(Grant { cc_slot: Some(slot.into()), ..driver(&[]) }), "cc_slot", "{slot}");
        }
        assert!(Grant { cc_slot: Some("cc-1a2b3c4d".into()), ..driver(&[]) }.check().is_ok());
        assert!(Car { groups: set(&["schedules", "admin"]), ..Car::default() }.check().is_ok());
        assert_eq!(Car { groups: set(&["basic"]), ..Car::default() }.check().unwrap_err().0, "groups");
    }

    #[test]
    fn a_document_with_little_in_it_is_all_off() {
        for text in ["{}", r#"{"v":1}"#, r#"{"cars":{"c1":{}}}"#, r#"{"cars":{"c1":{"grants":{"a2":{}}}}}"#] {
            let s: Control = serde_json::from_str(text).unwrap();
            assert!(!s.enabled && s.v == 1, "{text}");
            for c in s.cars.values() {
                let g = c.grants.values().next().cloned().unwrap_or_default();
                assert_eq!((c, g), (&Car { grants: c.grants.clone(), ..Car::default() }, Grant::default()));
            }
            assert_eq!(ask(&s, ADMIN, "lock", json!({})), Err(Refused::ControlOff));
        }
        let s = all_on(Grant { cc_slot: Some("cc-1a2b3c4d".into()), sched: Sched::View, ..driver(&["comfort"]) });
        let kept = serde_json::to_value(&s).unwrap();
        assert_eq!(kept["cars"]["c1"]["grants"]["a2"]["role"], json!("driver"));
        assert_eq!(kept["cars"]["c1"]["grants"]["a2"]["sched"], json!("view"));
        assert_eq!(serde_json::from_value::<Control>(kept).unwrap(), s);
    }
}
