//! TeslaMate's MQTT values (one topic per value, `<prefix>/cars/<id>/<name>`, plain text payloads, per TeslaMate's
//! public documentation) to [`model::Sample`]s: the newest value of each, kept per car, and a sample of all of them at
//! most about once a second while values change. The `state` topic says what TeslaMate sees of the car
//! ([`ApiFact`]: online, asleep, offline). Values a `Sample` has no field for but [`tesla::ApiMeta`] has (locked, the
//! software version and update, the scheduled charge start ...) go into an `ApiMeta` handed on beside. [`target`] is
//! the whole table: every topic, and where it goes (or that it is left out).

use model::{Gear, Sample};
use std::collections::BTreeMap;
use tesla::{ApiFact, ApiMeta, ApiState};

/// The longest TeslaMate car id taken (digits only).
pub const MAX_CAR_ID: usize = 9;

/// At most one `ApiMeta` per car this often.
pub const META_EVERY_MS: u64 = 10_000;

/// The same `ApiMeta` values are handed on again once TeslaMate's newest message about the car is this much newer
/// (ms): TeslaMate sends only what changed, so while it reads the car, the values it sent last still hold.
pub const META_AGAIN_MS: u64 = 60_000;

/// A new latitude (or longitude) waits this long for its other half (TeslaMate sends them as two topics, a few
/// milliseconds apart) before a sample is made. After it the sample goes out without a position (a new latitude is
/// never paired with the longitude of an earlier position), and the half stays open: when the other half comes, the
/// next sample has both.
pub const PAIR_WAIT_MS: u64 = 250;

/// A lone half still open this long is a true change of one coordinate only (driving due north: TeslaMate sends only
/// what changed, and a published longitude would have followed within milliseconds). The other half is then taken as
/// unchanged and the position goes out.
pub const PAIR_GIVE_UP_MS: u64 = 2_000;

/// TeslaMate sends one reading as a burst of topics a few milliseconds apart (speed, power, odometer, latitude,
/// longitude...). A sample waits until the car has been quiet this long, so one reading is one sample (not its first
/// topic with the rest of the last reading, and the rest a second later).
pub const SETTLE_MS: u64 = 50;

/// A burst that never goes quiet waits no longer than this after its first message.
pub const SETTLE_MAX_MS: u64 = 250;

/// A topic's place: `<prefix>/cars/<id>/<name>` → (`id`, `name`). Anything else (another prefix, more levels, an id
/// that is not a number): `None`.
pub fn split_topic<'a>(prefix: &str, topic: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = topic.strip_prefix(prefix)?.strip_prefix("/cars/")?;
    let (id, name) = rest.split_once('/')?;
    let ok_id = !id.is_empty() && id.len() <= MAX_CAR_ID && id.bytes().all(|b| b.is_ascii_digit());
    let ok_name = !name.is_empty() && !name.contains('/') && name.len() <= 64;
    (ok_id && ok_name).then_some((id, name))
}

/// A value of the sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleField {
    Lat,
    Lon,
    Elevation,
    Speed,
    Heading,
    Power,
    Odometer,
    Soc,
    UsableSoc,
    RatedRange,
    IdealRange,
    ChargePower,
    ChargerVoltage,
    ChargerCurrent,
    ChargerPhases,
    ChargeLimit,
    /// Hours in TeslaMate, minutes in the sample.
    TimeToFull,
    PluggedIn,
    InsideTemp,
    OutsideTemp,
    Gear,
    Sentry,
    Trunk,
    Frunk,
    Climate,
    UserPresent,
    /// Front left, front right, rear left, rear right.
    Tpms(usize),
}

/// A value of the `ApiMeta` beside the samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaField {
    Locked,
    /// The software version.
    Version,
    /// `true`: an update is available (`software_update_status` `available`). That one installs is the state's word
    /// (`updating`).
    UpdateAvailable,
    UpdateVersion,
    /// An ISO 8601 time.
    ScheduledChargeStart,
    ChargeEnergyAdded,
    EstRange,
    /// One flag for all four windows.
    WindowsOpen,
    RouteDestination,
    /// Miles left on the route.
    RouteMiles,
    RouteMinutes,
    RouteTrafficMinutes,
}

/// Where a topic goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Sample(SampleField),
    Meta(MetaField),
    DisplayName,
    State,
    /// `{"latitude": .., "longitude": ..}` (newer TeslaMate versions).
    Location,
    /// Nothing here holds it (yet).
    LeftOut,
}

/// The table: every topic TeslaMate's documentation lists, and where it goes.
pub fn target(name: &str) -> Target {
    use MetaField as M;
    use SampleField as S;
    use Target::{Meta, Sample as V};
    match name {
        "display_name" => Target::DisplayName,
        "state" => Target::State,
        "location" => Target::Location,
        "latitude" => V(S::Lat),
        "longitude" => V(S::Lon),
        "elevation" => V(S::Elevation),
        "speed" => V(S::Speed),
        "heading" => V(S::Heading),
        "power" => V(S::Power),
        "odometer" => V(S::Odometer),
        "battery_level" => V(S::Soc),
        "usable_battery_level" => V(S::UsableSoc),
        "rated_battery_range_km" => V(S::RatedRange),
        "ideal_battery_range_km" => V(S::IdealRange),
        "est_battery_range_km" => Meta(M::EstRange),
        "charger_power" => V(S::ChargePower),
        "charger_voltage" => V(S::ChargerVoltage),
        "charger_actual_current" => V(S::ChargerCurrent),
        "charger_phases" => V(S::ChargerPhases),
        "charge_energy_added" => Meta(M::ChargeEnergyAdded),
        "charge_limit_soc" => V(S::ChargeLimit),
        "time_to_full_charge" => V(S::TimeToFull),
        "plugged_in" => V(S::PluggedIn),
        "inside_temp" => V(S::InsideTemp),
        "outside_temp" => V(S::OutsideTemp),
        "shift_state" => V(S::Gear),
        "sentry_mode" => V(S::Sentry),
        "trunk_open" => V(S::Trunk),
        "frunk_open" => V(S::Frunk),
        "is_climate_on" => V(S::Climate),
        "is_user_present" => V(S::UserPresent),
        "tpms_pressure_fl" => V(S::Tpms(0)),
        "tpms_pressure_fr" => V(S::Tpms(1)),
        "tpms_pressure_rl" => V(S::Tpms(2)),
        "tpms_pressure_rr" => V(S::Tpms(3)),
        "locked" => Meta(M::Locked),
        "version" => Meta(M::Version),
        "update_available" => Meta(M::UpdateAvailable),
        "update_version" => Meta(M::UpdateVersion),
        "scheduled_charging_start_time" => Meta(M::ScheduledChargeStart),
        "windows_open" => Meta(M::WindowsOpen),
        "active_route_destination" => Meta(M::RouteDestination),
        "active_route_miles_to_arrival" => Meta(M::RouteMiles),
        "active_route_minutes_to_arrival" => Meta(M::RouteMinutes),
        "active_route_traffic_minutes_delay" => Meta(M::RouteTrafficMinutes),
        // one flag for all doors (the sample has a flag per door, and one flag cannot say which), `since`, `healthy`,
        // the charge port door, ...: nothing holds them yet
        _ => Target::LeftOut,
    }
}

enum Slot<'a> {
    Num(&'a mut Option<f64>),
    Flag(&'a mut Option<bool>),
    Gear(&'a mut Option<Gear>),
}

fn slot(s: &mut Sample, f: SampleField) -> Slot<'_> {
    use SampleField as F;
    let x = &mut s.extra;
    match f {
        F::Lat => Slot::Num(&mut s.lat),
        F::Lon => Slot::Num(&mut s.lon),
        F::Elevation => Slot::Num(&mut s.elevation_m),
        F::Speed => Slot::Num(&mut s.speed_kmh),
        F::Heading => Slot::Num(&mut x.heading_deg),
        F::Power => Slot::Num(&mut s.battery_power_kw),
        F::Odometer => Slot::Num(&mut s.odometer_km),
        F::Soc => Slot::Num(&mut s.soc),
        F::UsableSoc => Slot::Num(&mut x.usable_soc),
        F::RatedRange => Slot::Num(&mut s.range_km),
        F::IdealRange => Slot::Num(&mut s.ideal_range_km),
        F::ChargePower => Slot::Num(&mut s.charge_power_kw),
        F::ChargerVoltage => Slot::Num(&mut s.charger_voltage_v),
        F::ChargerCurrent => Slot::Num(&mut s.charger_current_a),
        F::ChargerPhases => Slot::Num(&mut x.charger_phases),
        F::ChargeLimit => Slot::Num(&mut x.charge_limit_pct),
        F::TimeToFull => Slot::Num(&mut x.time_to_full_min),
        F::PluggedIn => Slot::Flag(&mut x.plugged_in),
        F::InsideTemp => Slot::Num(&mut s.inside_temp_c),
        F::OutsideTemp => Slot::Num(&mut s.outside_temp_c),
        F::Gear => Slot::Gear(&mut s.gear),
        F::Sentry => Slot::Flag(&mut x.sentry_mode),
        F::Trunk => Slot::Flag(&mut x.trunk_open),
        F::Frunk => Slot::Flag(&mut x.frunk_open),
        F::Climate => Slot::Flag(&mut x.climate_on),
        F::UserPresent => Slot::Flag(&mut x.user_present),
        F::Tpms(i) => Slot::Num(&mut s.tpms_bar[i.min(3)]),
    }
}

/// What one message did.
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    /// A value of the sample (or of the `ApiMeta`) changed.
    Value,
    /// The car's state (TeslaMate's word, lower case) changed.
    State(String),
    /// TeslaMate's name of the car.
    Name(String),
    /// Nothing this server keeps (or the same value again).
    Nothing,
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|x| x.is_finite())
}

fn flag(s: &str) -> Option<bool> {
    match s.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn text(s: &str) -> Option<String> {
    let t: String = s.trim().chars().filter(|c| !c.is_control()).take(64).collect();
    (!t.is_empty()).then_some(t)
}

/// `2026-11-22T05:00:00Z`, with fractions of a second or a `+hh:mm` offset → ms since 1970.
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let (date, rest) = s.split_once(['T', ' '])?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (clock, offset_s) = if let Some(c) = rest.strip_suffix('Z') {
        (c, 0)
    } else if let Some(i) = rest.rfind(['+', '-']).filter(|i| *i >= 8) {
        let (c, o) = rest.split_at(i);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let mut hm = o[1..].split(':').map(|p| p.parse::<i64>().ok());
        let (h, mi) = (hm.next()??, hm.next().flatten().unwrap_or(0));
        (c, sign * (h * 3600 + mi * 60))
    } else {
        (rest, 0)
    };
    let mut t = clock.split(':');
    let h = t.next()?.parse::<i64>().ok()?;
    let mi = t.next()?.parse::<i64>().ok()?;
    let sec = t.next().map_or(Some(0.0), |x| x.parse::<f64>().ok())?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || h > 23 || mi > 59 || !(0.0..61.0).contains(&sec) {
        return None;
    }
    // days from the civil date (Howard Hinnant's algorithm)
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let ms = (days * 86_400 + h * 3600 + mi * 60 - offset_s) * 1000 + (sec * 1000.0).round() as i64;
    u64::try_from(ms).ok()
}

/// TeslaMate's state word as what the API saw.
pub fn api_state(word: &str) -> Option<ApiState> {
    match word {
        "online" | "driving" | "charging" | "updating" => Some(ApiState::Online),
        "asleep" | "suspended" => Some(ApiState::Asleep),
        "offline" => Some(ApiState::Offline),
        _ => None,
    }
}

/// The name a slow value goes by among the times its values were sent ([`model::SampleExtra::signal_ms`]): one that
/// stays the same for minutes or hours, which another input may have read since. The rest go with each sample as they
/// are (a power or a speed that stays the same is still the car's now).
fn slow_name(f: SampleField) -> Option<&'static str> {
    use SampleField as F;
    Some(match f {
        F::Odometer => "odometer_km",
        F::RatedRange => "range_km",
        F::IdealRange => "ideal_range_km",
        F::InsideTemp => "inside_temp_c",
        F::OutsideTemp => "outside_temp_c",
        F::Tpms(_) => "tpms_bar",
        F::ChargeLimit => "extra.charge_limit_pct",
        F::PluggedIn => "extra.plugged_in",
        F::Sentry => "extra.sentry_mode",
        F::Trunk => "extra.trunk_open",
        F::Frunk => "extra.frunk_open",
        F::Climate => "extra.climate_on",
        F::UserPresent => "extra.user_present",
        _ => return None,
    })
}

/// The fast values, by the bit [`Car::unsure`] notes them with: the position, the speed, the gear and the power.
fn fast_bit(f: SampleField) -> u8 {
    use SampleField as F;
    match f {
        F::Lat | F::Lon => 1,
        F::Speed => 2,
        F::Gear => 4,
        F::Power => 8,
        _ => 0,
    }
}

/// One car's newest values.
#[derive(Debug, Clone, Default)]
pub struct Car {
    values: Sample,
    /// When TeslaMate sent each slow value ([`slow_name`]), 0: not known (the broker's kept copy).
    sent_ms: BTreeMap<&'static str, u64>,
    /// The fast values ([`fast_bit`]) there are only the broker's kept copies of: how old they are is not known, and a
    /// sample made for a newer value of another kind must not make them the car's now (a TeslaMate that stopped mid
    /// drive leaves a speed for days).
    unsure: u8,
    /// A message that is new changed a value of the next sample; with none, all that changed since the last one came as
    /// the broker's kept copies.
    live_waits: bool,
    meta: ApiMeta,
    state: Option<String>,
    /// When the current state was first seen, and when last.
    state_since_ms: u64,
    state_seen_ms: u64,
    dirty: bool,
    meta_dirty: bool,
    last_emit_ms: u64,
    last_meta_ms: u64,
    pub last_message_ms: Option<u64>,
    /// When TeslaMate last sent something new of the car: not the broker's kept copies ([`Car::apply_as`]), whose age
    /// is not known.
    last_new_ms: u64,
    /// When the current burst of messages began (the first after a [`SETTLE_MS`] quiet gap).
    burst_since_ms: u64,
    /// Which half of the position changed since the last whole one (latitude, longitude), and since when.
    half: (bool, bool),
    half_since_ms: u64,
    /// TeslaMate sent a new battery % (`battery_level`, `usable_battery_level`) since the last sample. The battery %
    /// is in a sample only then: TeslaMate sends a value only when it changes, so the one it sent last can be hours
    /// old (the car asleep, or its figure not read again), and a sample made for another value must not give it a
    /// new time (it would be shown over the car's newer figure).
    soc_new: bool,
    usable_new: bool,
    /// Whether an update is available, as TeslaMate said last (as [`tesla::ApiMeta`]'s status: `available`, or empty),
    /// and whether that is only the broker's kept copy.
    waits: Option<String>,
    waits_kept: bool,
    /// TeslaMate's state is `updating`: `true` while it says so itself, `false` where that is not known (the broker's
    /// kept copy, of any age, or TeslaMate has not reached the car since). `None`: it is not.
    installs: Option<bool>,
    /// The message being taken is the broker's kept copy ([`Car::apply_as`]).
    replaying: bool,
    /// The newest battery % and usable % stored before this reader began (after a start), for the broker's kept
    /// copy to be judged against ([`Car::know_stored`]).
    stored_soc: Option<f64>,
    stored_usable: Option<f64>,
}

fn put<T: PartialEq>(slot: &mut Option<T>, v: Option<T>) -> bool {
    if *slot == v {
        return false;
    }
    *slot = v;
    true
}

impl Car {
    pub fn state(&self) -> Option<&str> {
        self.state.as_deref()
    }

    /// One half of the position changed: a whole position once the other half changed too.
    fn half_changed(&mut self, lat: bool, now_ms: u64) {
        if self.half == (false, false) {
            self.half_since_ms = now_ms;
        }
        if lat {
            self.half.0 = true;
        } else {
            self.half.1 = true;
        }
        if self.half == (true, true) {
            self.half = (false, false);
        }
    }

    /// The newest battery % and usable % stored before this reader began: a kept copy (retained) the same as these is
    /// no new reading, another one is.
    pub fn know_stored(&mut self, soc: Option<f64>, usable: Option<f64>) {
        (self.stored_soc, self.stored_usable) = (soc, usable);
    }

    fn sample_value(&mut self, f: SampleField, p: &str, now_ms: u64) -> bool {
        let (stored_soc, stored_usable) = (self.stored_soc, self.stored_usable);
        let changed = match slot(&mut self.values, f) {
            Slot::Num(n) => {
                let v = match f {
                    SampleField::Lat => num(p).filter(|v| (-90.0..=90.0).contains(v)),
                    SampleField::Lon => num(p).filter(|v| (-180.0..=180.0).contains(v)),
                    SampleField::TimeToFull => num(p).map(|h| (h * 60.0).round()),
                    // (the API's count, passed on as it is: 2 is three phases)
                    SampleField::ChargerPhases => num(p).and_then(model::api_phases),
                    _ => num(p),
                };
                let was = *n;
                let changed = put(n, v);
                // a new %: sent now, or the broker's kept copy when it is another one than the reader had (the car
                // charged while the connection was down) or, before it had any, than the one stored (after a start;
                // with none stored its age is not known: it waits for TeslaMate's next figure)
                let stored = if f == SampleField::Soc { stored_soc } else { stored_usable };
                let new =
                    changed && v.is_some() && (!self.replaying || was.is_some() || (stored.is_some() && v != stored));
                if new {
                    match f {
                        SampleField::Soc => self.soc_new = true,
                        SampleField::UsableSoc => self.usable_new = true,
                        _ => {}
                    }
                }
                if changed && matches!(f, SampleField::Lat | SampleField::Lon) {
                    self.half_changed(f == SampleField::Lat, now_ms);
                }
                changed
            }
            Slot::Flag(b) => put(b, flag(p)),
            Slot::Gear(g) => {
                let v = match p.to_ascii_uppercase().as_str() {
                    "P" => Some(Gear::P),
                    "R" => Some(Gear::R),
                    "N" => Some(Gear::N),
                    "D" => Some(Gear::D),
                    _ => None,
                };
                put(g, v)
            }
        };
        self.dirty |= changed;
        changed
    }

    fn meta_value(&mut self, f: MetaField, p: &str) -> bool {
        let m = &mut self.meta;
        let changed = match f {
            MetaField::Locked => put(&mut m.locked, flag(p)) | put(&mut m.off_can.locked, flag(p)),
            MetaField::Version => {
                let v = text(p).and_then(|v| v.split_whitespace().next().map(str::to_string));
                put(&mut m.car_version, v.clone()) | put(&mut m.off_can.version, v)
            }
            MetaField::UpdateAvailable => {
                // true: one is available; false: none waiting ("" as the Tesla API writes it)
                let w = flag(p).map(|a| if a { "available" } else { "" }.to_string());
                (self.waits, self.waits_kept) = (w.clone(), self.replaying);
                let changed = put(&mut m.software_update_status, w.filter(|w| !w.is_empty()));
                let status = self.update_status();
                put(&mut self.meta.off_can.update_status, status) | changed
            }
            MetaField::UpdateVersion => {
                put(&mut m.software_update_version, text(p)) | put(&mut m.off_can.update_version, text(p))
            }
            MetaField::ScheduledChargeStart => {
                let t = parse_time(p);
                put(&mut m.scheduled_charging_pending, Some(t.is_some()))
                    | put(&mut m.scheduled_charging_start_ms, t)
                    | put(&mut m.off_can.scheduled_charge_start_ms, t)
            }
            MetaField::ChargeEnergyAdded => put(&mut m.charge_energy_added_kwh, num(p)),
            MetaField::EstRange => put(&mut m.est_range_km, num(p)),
            MetaField::WindowsOpen => put(&mut m.off_can.windows_open, flag(p)),
            MetaField::RouteDestination => put(&mut m.off_can.route_destination, text(p)),
            MetaField::RouteMiles => put(&mut m.off_can.route_km, num(p).map(|mi| mi * tesla::convert::KM_PER_MILE)),
            MetaField::RouteMinutes => put(&mut m.off_can.route_min, num(p)),
            MetaField::RouteTrafficMinutes => put(&mut m.off_can.route_traffic_min, num(p)),
        };
        self.meta_dirty |= changed;
        changed
    }

    /// The update's status as an API gives it: `installing` while TeslaMate says it updates the car, none (no word of
    /// it) where it may, else whether one is available. The kept copy of that alone, with no state yet, is no word that
    /// none installs: the state may still come.
    fn update_status(&self) -> Option<String> {
        match self.installs {
            Some(true) => Some("installing".to_string()),
            Some(false) => None,
            None if self.state.is_none() && self.waits_kept => None,
            None => self.waits.clone(),
        }
    }

    /// Takes the state `w` for whether an update installs, before it is the car's.
    fn note_installs(&mut self, w: &str) {
        let was = self.installs;
        self.installs = match api_state(w) {
            _ if w == "updating" => Some(!self.replaying || was == Some(true)),
            Some(ApiState::Online | ApiState::Asleep) => None,
            _ => was.map(|_| false),
        };
        if was.is_some() && self.installs.is_none() {
            // (it left the install: a word that ends it, also where it never said whether one is available)
            self.waits.get_or_insert_default();
        }
    }

    fn set_state(&mut self, p: &str, now_ms: u64) -> Applied {
        let w = p.to_ascii_lowercase();
        if w.is_empty() || w.len() > 32 {
            return Applied::Nothing;
        }
        self.state_seen_ms = now_ms;
        self.note_installs(&w);
        let same = self.state.as_deref() == Some(w.as_str());
        if !same {
            self.state_since_ms = now_ms;
            self.state = Some(w.clone());
            self.dirty = true;
            self.values.charging = Some(w == "charging");
        }
        let status = self.update_status();
        self.meta_dirty |= put(&mut self.meta.off_can.update_status, status);
        if same { Applied::Nothing } else { Applied::State(w) }
    }

    fn location(&mut self, p: &str) -> bool {
        let v: Option<serde_json::Value> = serde_json::from_str(p).ok();
        let lat = v.as_ref().and_then(|v| v["latitude"].as_f64()).filter(|v| (-90.0..=90.0).contains(v));
        let lon = v.as_ref().and_then(|v| v["longitude"].as_f64()).filter(|v| (-180.0..=180.0).contains(v));
        if lat.is_none() || lon.is_none() || (self.values.lat, self.values.lon) == (lat, lon) {
            return false;
        }
        (self.values.lat, self.values.lon) = (lat, lon);
        self.half = (false, false);
        self.dirty = true;
        true
    }

    /// Takes one message (`name`: the topic's last level). `now_ms`: when it came.
    pub fn apply(&mut self, name: &str, payload: &str, now_ms: u64) -> Applied {
        self.apply_as(name, payload, false, now_ms)
    }

    /// [`Car::apply`] of a message that is new (`retained` false) or the broker's kept copy of the topic's last value
    /// (`retained`, sent at a subscription: of unknown age). A kept battery % is noted, never put in a sample with
    /// this time: the car's own figure since may be another.
    pub fn apply_as(&mut self, name: &str, payload: &str, retained: bool, now_ms: u64) -> Applied {
        self.replaying = retained;
        if !retained {
            self.last_new_ms = now_ms;
        }
        // (only what goes in a sample counts: a new word on the lock or the version makes no reading of the kept copies
        // that come after it)
        let waited = std::mem::take(&mut self.dirty);
        let a = self.apply_one(name, payload, now_ms);
        self.replaying = false;
        self.live_waits |= self.dirty && !retained;
        self.dirty |= waited;
        a
    }

    fn apply_one(&mut self, name: &str, payload: &str, now_ms: u64) -> Applied {
        if self.last_message_ms.is_none_or(|t| now_ms >= t.saturating_add(SETTLE_MS)) {
            self.burst_since_ms = now_ms;
        }
        self.last_message_ms = Some(now_ms);
        // TeslaMate publishes `nil` (Elixir's null) for a value it does not have, as for the route when none is set:
        // no value, as an empty payload, on every topic
        let p = match payload.trim() {
            w if w.eq_ignore_ascii_case("nil") || w.eq_ignore_ascii_case("null") => "",
            w => w,
        };
        let changed = match target(name) {
            Target::DisplayName => {
                let n = text(p);
                if let Some(n) = &n
                    && put(&mut self.meta.display_name, Some(n.clone()))
                {
                    self.meta_dirty = true;
                }
                return n.map_or(Applied::Nothing, Applied::Name);
            }
            Target::State => return self.set_state(p, now_ms),
            Target::Location => {
                let changed = self.location(p);
                self.note_age(fast_bit(SampleField::Lat), changed);
                changed
            }
            Target::Sample(f) => {
                let changed = self.sample_value(f, p, now_ms);
                if (changed || !self.replaying)
                    && let Some(n) = slow_name(f)
                {
                    self.sent_ms.insert(n, if self.replaying { 0 } else { now_ms });
                }
                self.note_age(fast_bit(f), changed);
                changed
            }
            Target::Meta(f) => self.meta_value(f, p),
            Target::LeftOut => false,
        };
        if changed { Applied::Value } else { Applied::Nothing }
    }

    /// A sample of the newest values when one changed and the last sample is `every_ms` old (its time: the start of
    /// the second). Charge values only while TeslaMate says the car charges. It says when each slow value was sent, and
    /// whether all it has are the broker's kept copies ([`Sample::is_kept_copy`]): not with a battery % that is another
    /// one than the last known, which the car was read for since.
    pub fn take(&mut self, now_ms: u64, every_ms: u64) -> Option<Sample> {
        // a lone half held back from its sample goes out (as a position) once it has waited out PAIR_GIVE_UP_MS
        let give_up = self.half != (false, false) && now_ms >= self.half_since_ms.saturating_add(PAIR_GIVE_UP_MS);
        if !(self.dirty || give_up) || (self.last_emit_ms != 0 && now_ms < self.last_emit_ms + every_ms) {
            return None;
        }
        if self.dirty && now_ms < self.settled_at() {
            // the rest of this reading is still coming
            return None;
        }
        let mut no_position = false;
        if self.half != (false, false) {
            let age = now_ms.saturating_sub(self.half_since_ms);
            if age < PAIR_WAIT_MS {
                // half a new position: wait a moment for the other half
                return None;
            }
            if age >= PAIR_GIVE_UP_MS {
                self.half = (false, false);
            } else {
                // the other half is late: this sample has no position, and the half stays open
                no_position = true;
            }
        }
        // (a lone half given up on with nothing else new: as it was before, a reading)
        let kept_copy = self.dirty && !self.live_waits && !self.soc_new && !self.usable_new;
        self.dirty = false;
        self.live_waits = false;
        self.last_emit_ms = now_ms;
        let mut s = self.values.clone();
        s.t_ms = now_ms / 1000 * 1000;
        if no_position {
            (s.lat, s.lon) = (None, None);
        }

        if s.charging == Some(false) {
            // (the charger's volts and amps 0, not none, where TeslaMate reaches the car and it does not charge: none
            // would leave the charge's last figures standing in the Now and on MQTT; none while it is not known, the
            // car offline or its state a word not known)
            let reached = self
                .state
                .as_deref()
                .and_then(api_state)
                .is_some_and(|a| matches!(a, ApiState::Online | ApiState::Asleep));
            let zero = reached.then_some(0.0);
            s.charge_power_kw = None;
            s.charger_voltage_v = zero;
            s.charger_current_a = zero;
        }
        // (TeslaMate publishes no topic for the charger's kind: it stays unknown, and is told from the charge's phases,
        // charger voltage, power and place when read, said to be inferred)
        let any = s.lat.is_some()
            || s.soc.is_some()
            || s.odometer_km.is_some()
            || s.range_km.is_some()
            || s.speed_kmh.is_some()
            || s.battery_power_kw.is_some();
        // the battery % only when TeslaMate sent it since the last sample: never its last figure again with a new time
        if !std::mem::take(&mut self.soc_new) {
            s.soc = None;
        }
        if !std::mem::take(&mut self.usable_new) {
            s.extra.usable_soc = None;
        }
        let older = self.sent_ms.iter().filter(|(_, t)| **t < s.t_ms);
        s.extra.signal_ms = older.map(|(n, t)| (n.to_string(), *t)).collect();
        if kept_copy {
            s.extra.signal_ms.insert(model::EVERY_VALUE.into(), 0);
        } else {
            self.leave_unsure_out(&mut s);
        }
        any.then_some(s)
    }

    /// A message of a fast value ([`fast_bit`]) came: sent now, or the broker's kept copy.
    fn note_age(&mut self, bit: u8, changed: bool) {
        if !self.replaying {
            self.unsure &= !bit;
        } else if changed {
            self.unsure |= bit;
        }
    }

    /// Takes the fast values of an age not known out of a sample that is a reading. A speed left out is named with an
    /// age not known (0): the sample does not say the car stands.
    fn leave_unsure_out(&self, s: &mut Sample) {
        let unsure = |f: SampleField| self.unsure & fast_bit(f) != 0;
        if unsure(SampleField::Lat) {
            (s.lat, s.lon) = (None, None);
        }
        if unsure(SampleField::Speed) && s.speed_kmh.take().is_some() {
            s.extra.signal_ms.insert("speed_kmh".into(), 0);
        }
        if unsure(SampleField::Gear) {
            s.gear = None;
        }
        if unsure(SampleField::Power) {
            s.battery_power_kw = None;
        }
    }

    /// When the burst of messages being taken is over: [`SETTLE_MS`] after its last message, at most
    /// [`SETTLE_MAX_MS`] after its first.
    fn settled_at(&self) -> u64 {
        let Some(last) = self.last_message_ms else { return 0 };
        last.saturating_add(SETTLE_MS).min(self.burst_since_ms.saturating_add(SETTLE_MAX_MS))
    }

    /// When [`Car::take`] has something to send, if it has (a sample waiting for its second to pass, for the other
    /// half of a position, or a lone half to be given up): the time to ask again, ms. `None`: nothing waits.
    pub fn next_due(&self, every_ms: u64) -> Option<u64> {
        let rate = if self.last_emit_ms == 0 { 0 } else { self.last_emit_ms.saturating_add(every_ms) };
        let mut due = None;
        if self.dirty {
            let mut at = rate.max(self.settled_at());
            if self.half != (false, false) {
                at = at.max(self.half_since_ms.saturating_add(PAIR_WAIT_MS));
            }
            due = Some(at);
        }
        if self.half != (false, false) {
            let at = rate.max(self.half_since_ms.saturating_add(PAIR_GIVE_UP_MS));
            due = Some(due.map_or(at, |d: u64| d.min(at)));
        }
        due
    }

    /// The `ApiMeta` values when one changed, at most every [`META_EVERY_MS`]; the same ones again, with the time of
    /// TeslaMate's newest message, once that is [`META_AGAIN_MS`] newer and TeslaMate reaches the car (a lock that
    /// stays as it is must not look as old as its last change; a sleeping car's keeps its age). Those wait for the
    /// end of the burst of messages: one that wakes the car can start with its state, the lock that changed after it.
    pub fn take_meta(&mut self, now_ms: u64) -> Option<ApiMeta> {
        if self.last_meta_ms != 0 && now_ms < self.last_meta_ms.saturating_add(META_EVERY_MS) {
            return None;
        }
        let at_ms = if self.meta_dirty {
            now_ms
        } else {
            let read = self.state().and_then(api_state) == Some(ApiState::Online);
            let newer = self.last_new_ms >= self.last_meta_ms.saturating_add(META_AGAIN_MS);
            if self.last_meta_ms == 0 || !read || !newer || now_ms < self.settled_at() {
                return None;
            }
            self.last_new_ms
        };
        self.meta_dirty = false;
        self.last_meta_ms = now_ms;
        Some(ApiMeta { at_ms, ..self.meta.clone() })
    }

    /// What TeslaMate says of the car's state, from when it first said so until now, while it said so in the last
    /// `fresh_ms` (TeslaMate sends nothing while a car sleeps, so a state is taken as lasting that long after it was
    /// last said, no longer).
    pub fn fact(&self, now_ms: u64, fresh_ms: u64) -> Option<ApiFact> {
        let state = api_state(self.state.as_deref()?)?;
        let seen = self.state_seen_ms.max(self.last_message_ms.unwrap_or(0));
        let end = now_ms.min(seen.saturating_add(fresh_ms));
        (end >= self.state_since_ms).then_some(ApiFact { start_ms: self.state_since_ms, end_ms: end, state })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics() {
        assert_eq!(split_topic("teslamate", "teslamate/cars/1/speed"), Some(("1", "speed")));
        assert_eq!(split_topic("a/b", "a/b/cars/12/state"), Some(("12", "state")));
        for bad in ["teslamate/cars/x/speed", "teslamate/cars/1/a/b", "other/cars/1/speed", "teslamate/cars/1/"] {
            assert_eq!(split_topic("teslamate", bad), None, "{bad}");
        }
        assert_eq!(target("doors_open"), Target::LeftOut);
        assert_eq!(target("windows_open"), Target::Meta(MetaField::WindowsOpen));
        assert_eq!(target("locked"), Target::Meta(MetaField::Locked));
    }

    #[test]
    fn an_old_battery_level_is_never_given_a_new_time() {
        // TeslaMate sent 80 % hours ago and nothing of the battery since (it sends a value only when it changes);
        // the car's own figure is 99 % now. A sample made for another value carries no battery %.
        let mut c = Car::default();
        c.apply("battery_level", "80", 1_000);
        c.apply("usable_battery_level", "79", 1_000);
        c.apply("odometer", "12345.6", 1_000);
        let s = c.take(1_500, 1_000).unwrap();
        assert_eq!((s.soc, s.extra.usable_soc, s.t_ms), (Some(80.0), Some(79.0), 1_000));
        let later = 5 * 3_600_000;
        c.apply("state", "online", later);
        c.apply("odometer", "12346.0", later);
        let s = c.take(later + 500, 1_000).unwrap();
        assert_eq!(s.odometer_km, Some(12346.0));
        assert_eq!((s.soc, s.extra.usable_soc), (None, None), "80 % stamped five hours late");
        // the same figure again is nothing new either; a new one is
        assert_eq!(c.apply("battery_level", "80", later + 2_000), Applied::Nothing);
        c.apply("speed", "10", later + 2_000);
        assert_eq!(c.take(later + 2_500, 1_000).unwrap().soc, None);
        c.apply("battery_level", "81", later + 4_000);
        let s = c.take(later + 4_500, 1_000).unwrap();
        assert_eq!((s.soc, s.t_ms), (Some(81.0), later + 4_000));
    }

    #[test]
    fn the_brokers_kept_battery_level_at_a_subscription_is_not_a_new_reading() {
        // at a (re)connection the broker sends each topic's last value again, retained: 80 % from long ago
        let mut c = Car::default();
        let now = 10 * 3_600_000;
        c.apply_as("battery_level", "80", true, now);
        c.apply_as("odometer", "12345.6", true, now);
        c.apply_as("state", "asleep", true, now);
        let s = c.take(now + 500, 1_000).unwrap();
        assert_eq!(s.odometer_km, Some(12345.6));
        assert_eq!(s.soc, None, "a kept 80 % with the time of the connection");
        // TeslaMate's next figure, sent now, is
        c.apply_as("battery_level", "99", false, now + 60_000);
        assert_eq!(c.take(now + 60_500, 1_000).unwrap().soc, Some(99.0));
    }

    #[test]
    fn a_kept_speed_of_days_ago_does_not_make_a_parked_car_drive() {
        // a TeslaMate that stopped mid drive: the broker still has its last speed, gear and place
        let mut c = Car::default();
        let t = 10 * 3_600_000;
        for (topic, v) in [("speed", "97"), ("shift_state", "D"), ("latitude", "40.0"), ("longitude", "-20.0")] {
            c.apply_as(topic, v, true, t);
        }
        c.apply_as("odometer", "100", true, t);
        let s = c.take(t + 5_000, 1_000).unwrap();
        assert!(s.is_kept_copy() && s.speed_kmh == Some(97.0), "{s:?}");
        c.apply("outside_temp", "5", t + 60_000);
        let s = c.take(t + 65_000, 1_000).unwrap();
        assert!(!s.is_kept_copy());
        assert_eq!((s.speed_kmh, s.gear, s.lat, s.lon, s.outside_temp_c), (None, None, None, None, Some(5.0)));
        assert_eq!(s.extra.signal_ms.get("speed_kmh"), Some(&0), "nor does it say the car stands");
        // sent anew, each counts again
        c.apply("speed", "50", t + 120_000);
        c.apply("shift_state", "D", t + 120_000);
        let s = c.take(t + 125_000, 1_000).unwrap();
        assert_eq!((s.speed_kmh, s.gear, s.lat), (Some(50.0), Some(Gear::D), None));
        assert!(!s.extra.signal_ms.contains_key("speed_kmh"));
    }

    #[test]
    fn a_sample_says_when_teslamate_sent_each_slow_value() {
        let mut c = Car::default();
        let t = 10 * 3_600_000;
        c.apply("rated_battery_range_km", "300", t);
        c.apply("odometer", "100", t);
        let s = c.take(t + 500, 1_000).unwrap();
        assert!(s.extra.signal_ms.is_empty() && !s.is_kept_copy(), "{:?}", s.extra.signal_ms);
        // an hour on only the odometer is sent: the range goes with it, sent an hour before
        c.apply("odometer", "101", t + 3_600_000);
        let s = c.take(t + 3_600_500, 1_000).unwrap();
        assert_eq!((s.range_km, s.odometer_km), (Some(300.0), Some(101.0)));
        assert_eq!(s.extra.signal_ms, BTreeMap::from([("range_km".to_string(), t)]));

        // after a start all there is are the broker's kept copies, of an age not known; the next message is new
        let mut c = Car::default();
        c.apply_as("rated_battery_range_km", "300", true, t);
        c.apply_as("state", "asleep", true, t);
        let s = c.take(t + 500, 1_000).unwrap();
        assert!(s.is_kept_copy() && s.range_km == Some(300.0), "{s:?}");
        c.apply("outside_temp", "12", t + 60_000);
        let s = c.take(t + 60_500, 1_000).unwrap();
        assert!(!s.is_kept_copy(), "{:?}", s.extra.signal_ms);
        assert_eq!(s.extra.signal_ms, BTreeMap::from([("range_km".to_string(), 0)]));
        // a new message in the middle of the kept copies of a connection made again: a reading
        c.apply("odometer", "102", t + 120_000);
        c.apply_as("inside_temp", "20", true, t + 120_010);
        assert!(!c.take(t + 120_500, 1_000).unwrap().is_kept_copy());
        // the kept copies after a new message of a value no sample has (the lock) are still no reading
        c.apply("locked", "true", t + 180_000);
        c.apply_as("inside_temp", "21", true, t + 240_000);
        assert!(c.take(t + 240_500, 1_000).unwrap().is_kept_copy());
        // a battery % that is another one than the last known is: the car was read while the connection was down
        c.know_stored(Some(80.0), None);
        c.apply_as("battery_level", "95", true, t + 300_000);
        c.apply_as("inside_temp", "22", true, t + 300_000);
        let s = c.take(t + 300_500, 1_000).unwrap();
        assert!(s.soc == Some(95.0) && !s.is_kept_copy(), "{s:?}");
    }

    #[test]
    fn the_brokers_kept_battery_level_is_a_reading_when_it_is_another_one() {
        // the connection dropped at 80 %; the car charged meanwhile: at the reconnection the kept copy says 95 %
        let mut c = Car::default();
        let t = 10 * 3_600_000;
        c.apply("battery_level", "80", t);
        c.apply("odometer", "100", t);
        assert_eq!(c.take(t + 500, 1_000).unwrap().soc, Some(80.0));
        c.apply_as("battery_level", "95", true, t + 3_600_000);
        assert_eq!(c.take(t + 3_600_500, 1_000).unwrap().soc, Some(95.0), "newer than the one it had");
        // the same again at the next reconnection: nothing new
        c.apply_as("battery_level", "95", true, t + 7_200_000);
        c.apply_as("odometer", "101", true, t + 7_200_000);
        assert_eq!(c.take(t + 7_200_500, 1_000).unwrap().soc, None);

        // after a start (an empty reader): judged against the % stored before
        let mut c = Car::default();
        c.know_stored(Some(80.0), Some(78.0));
        c.apply_as("battery_level", "80", true, t);
        c.apply_as("usable_battery_level", "78", true, t);
        c.apply_as("odometer", "100", true, t);
        let s = c.take(t + 500, 1_000).unwrap();
        assert_eq!((s.soc, s.extra.usable_soc), (None, None), "the one stored, sent again");
        let mut c = Car::default();
        c.know_stored(Some(80.0), Some(78.0));
        c.apply_as("battery_level", "95", true, t);
        c.apply_as("usable_battery_level", "78", true, t);
        c.apply_as("odometer", "100", true, t);
        let s = c.take(t + 500, 1_000).unwrap();
        assert_eq!((s.soc, s.extra.usable_soc), (Some(95.0), None), "the car charged while the server was off");
    }

    #[test]
    fn values_to_a_sample_about_once_a_second() {
        let mut c = Car::default();
        assert_eq!(c.apply("display_name", "Made-up Car", 1_000), Applied::Name("Made-up Car".into()));
        assert_eq!(c.apply("state", "charging", 1_000), Applied::State("charging".into()));
        assert_eq!(c.apply("battery_level", "55", 1_000), Applied::Value);
        assert_eq!(c.apply("battery_level", "55", 1_000), Applied::Nothing);
        c.apply("latitude", "45.0", 1_000);
        c.apply("longitude", "-93.0", 1_000);
        c.apply("charger_power", "7", 1_000);
        c.apply("time_to_full_charge", "1.5", 1_000);
        c.apply("charger_phases", "2", 1_000);
        c.apply("tpms_pressure_rr", "2.9", 1_000);
        c.apply("shift_state", "", 1_000);
        assert_eq!(c.apply("doors_open", "true", 1_000), Applied::Nothing);
        let s = c.take(1_500, 1_000).unwrap();
        assert_eq!((s.t_ms, s.soc, s.lat, s.lon), (1_000, Some(55.0), Some(45.0), Some(-93.0)));
        assert_eq!((s.charging, s.charge_power_kw, s.extra.time_to_full_min), (Some(true), Some(7.0), Some(90.0)));
        assert_eq!(s.extra.charger_phases, Some(3.0), "the API's 2 is three phases");
        assert_eq!(s.tpms_bar[3], Some(2.9));
        assert!(c.take(1_600, 1_000).is_none(), "nothing new");
        c.apply("battery_level", "56", 1_700);
        assert!(c.take(1_800, 1_000).is_none(), "not yet a second");
        assert_eq!(c.take(2_600, 1_000).unwrap().soc, Some(56.0));
        c.apply("state", "online", 3_000);
        let s = c.take(3_700, 1_000).unwrap();
        assert_eq!((s.charging, s.charge_power_kw), (Some(false), None), "no charge power while not charging");
    }

    #[test]
    fn a_new_latitude_waits_for_its_longitude() {
        let mut c = Car::default();
        c.apply("latitude", "45.0", 1_000);
        c.apply("longitude", "-93.0", 1_000);
        assert_eq!(c.take(1_500, 1_000).map(|s| (s.lat, s.lon)), Some((Some(45.0), Some(-93.0))));
        // a new latitude: no sample with the old longitude, the next has both
        c.apply("latitude", "45.01", 3_000);
        assert!(c.take(3_100, 1_000).is_none(), "half a position waits");
        c.apply("longitude", "-93.01", 3_400);
        assert_eq!(c.take(3_500, 1_000).map(|s| (s.lat, s.lon)), Some((Some(45.01), Some(-93.01))));
        // only the latitude changes (driving due north): after the wait no position, and with nothing else to send no
        // sample at all; the longitude as it stood once the lone half has waited out the give-up time
        c.apply("latitude", "45.02", 6_000);
        assert!(c.take(6_100, 1_000).is_none(), "half a position waits");
        let held = c.take(6_300, 1_000).map(|s| (s.lat, s.lon));
        assert_eq!(held, None, "no new latitude with the old longitude, and nothing else to send");
        assert_eq!(c.take(8_000, 1_000).map(|s| (s.lat, s.lon)), Some((Some(45.02), Some(-93.01))));
        // the location topic is a whole position
        c.apply("location", r#"{"latitude": 45.03, "longitude": -93.02}"#, 10_000);
        assert_eq!(c.take(10_100, 1_000).map(|s| (s.lat, s.lon)), Some((Some(45.03), Some(-93.02))));
    }

    #[test]
    fn a_late_longitude_completes_the_position_not_the_old_one() {
        let mut c = Car::default();
        c.apply("latitude", "45.0", 1_000);
        c.apply("longitude", "-93.0", 1_000);
        assert!(c.take(1_100, 1_000).is_some());
        c.apply("latitude", "45.01", 3_000);
        c.apply("speed", "30", 3_100);
        // the wait is over (250 ms) and the longitude has not come: the speed goes out, the position does not
        let s = c.take(3_300, 1_000).unwrap();
        assert_eq!((s.speed_kmh, s.lat, s.lon), (Some(30.0), None, None));
        // the longitude comes late: the next sample has both new halves
        c.apply("longitude", "-93.01", 3_900);
        let s = c.take(4_300, 1_000).unwrap();
        assert_eq!((s.lat, s.lon), (Some(45.01), Some(-93.01)));
        assert!(c.take(9_000, 1_000).is_none(), "nothing open any more");
    }

    #[test]
    fn next_due_says_when_a_sample_can_go() {
        let mut c = Car::default();
        assert_eq!(c.next_due(1_000), None);
        c.apply("speed", "10", 5_000);
        assert_eq!(c.next_due(1_000), Some(5_050), "the first sample goes once the burst is over");
        assert!(c.take(5_050, 1_000).is_some());
        c.apply("speed", "11", 5_200);
        assert_eq!(c.next_due(1_000), Some(6_050), "a second after the last sample");
        assert!(c.take(5_300, 1_000).is_none());
        assert!(c.take(6_050, 1_000).is_some());
        assert_eq!(c.next_due(1_000), None);
        // a new latitude: the wait for the longitude, then the give-up of the lone half
        c.apply("latitude", "45.5", 9_000);
        assert_eq!(c.next_due(1_000), Some(9_250));
        assert!(c.take(9_250, 1_000).is_some());
        assert_eq!(c.next_due(1_000), Some(11_000), "the lone half is given up after two seconds");
        assert_eq!(c.take(11_000, 1_000).map(|s| s.lat), Some(Some(45.5)));
        assert_eq!(c.next_due(1_000), None);
    }

    #[test]
    fn one_burst_of_topics_is_one_sample() {
        let mut c = Car::default();
        c.apply("speed", "10", 1_000);
        c.apply("odometer", "100", 1_000);
        c.apply("latitude", "45.0", 1_000);
        c.apply("longitude", "-93.0", 1_000);
        assert!(c.take(1_100, 1_000).is_some());
        // the next reading: speed first, the rest a few ms later; asked as each topic arrives
        c.apply("speed", "20", 5_000);
        assert!(c.take(5_000, 1_000).is_none(), "not the new speed with the old place");
        c.apply("odometer", "100.1", 5_004);
        assert!(c.take(5_004, 1_000).is_none());
        c.apply("latitude", "45.01", 5_008);
        c.apply("longitude", "-93.01", 5_012);
        assert!(c.take(5_012, 1_000).is_none());
        assert_eq!(c.next_due(1_000), Some(5_062), "once the car is quiet");
        let s = c.take(5_062, 1_000).unwrap();
        assert_eq!((s.t_ms, s.speed_kmh, s.odometer_km), (5_000, Some(20.0), Some(100.1)));
        assert_eq!((s.lat, s.lon), (Some(45.01), Some(-93.01)));
        // a stream that never goes quiet still goes out, SETTLE_MAX_MS after its first message
        for t in (8_000..8_400).step_by(20) {
            c.apply("power", &format!("{}", t - 7_990), t);
        }
        assert_eq!(c.next_due(1_000), Some(8_250));
        assert!(c.take(8_250, 1_000).is_some());
    }

    #[test]
    fn no_topic_says_the_charger_so_the_samples_leave_it_unknown() {
        // (phases, voltage and power are kept; the charge's kind is told from them when read, said to be inferred)
        let mut c = Car::default();
        c.apply("state", "charging", 1_000);
        c.apply("battery_level", "60", 1_000);
        c.apply("charger_phases", "2", 1_000);
        c.apply("charger_voltage", "231", 1_000);
        c.apply("charger_power", "11", 1_000);
        let s = c.take(1_100, 1_000).unwrap();
        assert_eq!((s.charge_kind, s.extra.charger_phases, s.charger_voltage_v), (None, Some(3.0), Some(231.0)));
        c.apply("charger_phases", "nil", 2_000);
        c.apply("charger_voltage", "389", 2_000);
        c.apply("charger_power", "140", 2_000);
        let s = c.take(2_100, 1_000).unwrap();
        assert_eq!((s.charge_kind, s.charge_power_kw), (None, Some(140.0)));
    }

    #[test]
    fn a_car_not_charging_sends_zero_charger_volts_and_amps_and_none_while_not_known() {
        // a charge at 231 V and 16 A, then the car parked (TeslaMate sends no new charger figures as it ends)
        let mut c = Car::default();
        c.apply("state", "charging", 1_000);
        c.apply("battery_level", "60", 1_000);
        c.apply("charger_voltage", "231", 1_000);
        c.apply("charger_actual_current", "16", 1_000);
        // (each sample asked for once its burst of topics settled)
        let s = c.take(1_100, 1_000).unwrap();
        assert_eq!((s.charger_voltage_v, s.charger_current_a), (Some(231.0), Some(16.0)));
        for (t, state) in [(2_000, "online"), (3_000, "asleep"), (4_000, "suspended")] {
            c.apply("state", state, t);
            let s = c.take(t + 100, 1_000).unwrap();
            assert_eq!((s.charging, s.charger_voltage_v, s.charger_current_a), (Some(false), Some(0.0), Some(0.0)));
        }
        // offline, or a state word not known: whether it charges is not known, nor its charger's figures
        for (t, state) in [(5_000, "offline"), (6_000, "start")] {
            c.apply("state", state, t);
            let s = c.take(t + 100, 1_000).unwrap();
            assert_eq!((s.charger_voltage_v, s.charger_current_a), (None, None), "{state}");
        }
    }

    #[test]
    fn meta_values() {
        let mut c = Car::default();
        c.apply("locked", "true", 1);
        c.apply("version", "2026.32.5 abc123", 1);
        c.apply("update_available", "true", 1);
        c.apply("update_version", "2026.38.1", 1);
        c.apply("scheduled_charging_start_time", "2026-11-22T05:00:00Z", 1);
        c.apply("charge_energy_added", "12.5", 1);
        let m = c.take_meta(1_000).unwrap();
        assert_eq!((m.locked, m.car_version.as_deref()), (Some(true), Some("2026.32.5")));
        assert_eq!(m.software_update_status.as_deref(), Some("available"));
        assert_eq!(m.software_update_version.as_deref(), Some("2026.38.1"));
        assert_eq!(
            (m.scheduled_charging_pending, m.scheduled_charging_start_ms),
            (Some(true), Some(1_795_323_600_000))
        );
        assert_eq!(m.charge_energy_added_kwh, Some(12.5));
        // the values no CAN message carries, for the car's Now (tagged local TeslaMate by the engine)
        let o = &m.off_can;
        assert_eq!((o.locked, o.version.as_deref()), (Some(true), Some("2026.32.5")));
        assert_eq!((o.update_status.as_deref(), o.update_version.as_deref()), (Some("available"), Some("2026.38.1")));
        assert_eq!(o.scheduled_charge_start_ms, Some(1_795_323_600_000));
        c.apply("windows_open", "false", 3_000_000);
        c.apply("active_route_destination", "Made-up Lake", 3_000_000);
        c.apply("active_route_miles_to_arrival", "10", 3_000_000);
        c.apply("active_route_minutes_to_arrival", "14", 3_000_000);
        c.apply("active_route_traffic_minutes_delay", "2", 3_000_000);
        c.apply("update_available", "false", 3_000_000);
        let o = c.take_meta(3_000_000).unwrap().off_can;
        assert_eq!((o.windows_open, o.windows), (Some(false), [None; 4]), "one flag, no window of its own");
        assert_eq!(o.route_destination.as_deref(), Some("Made-up Lake"));
        assert!(o.route_km.is_some_and(|k| (k - 16.093_44).abs() < 1e-9));
        assert_eq!((o.route_min, o.route_traffic_min), (Some(14.0), Some(2.0)));
        assert_eq!(o.update_status.as_deref(), Some(""), "none waiting");
        assert!(c.take_meta(2_000).is_none());
        assert_eq!(parse_time("2026-11-22T06:00:00.000+01:00"), Some(1_795_323_600_000));
        assert_eq!(parse_time("1970-01-01T00:00:01Z"), Some(1_000));
        assert_eq!(parse_time("not a time"), None);
    }

    #[test]
    fn the_state_updating_is_an_update_being_installed() {
        let status = |c: &Car| c.meta.off_can.update_status.clone();
        let is = |w: &str| Some(w.to_string());
        let mut c = Car::default();
        c.apply("state", "online", 1);
        c.apply("update_available", "true", 1);
        c.apply("update_version", "2026.38.1", 1);
        assert_eq!(status(&c), is("available"));
        c.apply("state", "updating", 2);
        assert_eq!(status(&c), is("installing"));
        assert!(c.meta_dirty, "it is sent on");
        // whether one is available, said meanwhile, does not end it
        c.apply("update_available", "false", 3);
        assert_eq!(status(&c), is("installing"));
        // TeslaMate cannot reach the car: no word of it; back: installing again
        c.apply("state", "offline", 4);
        assert_eq!(status(&c), None);
        c.apply("state", "updating", 5);
        assert_eq!(status(&c), is("installing"));
        c.apply("state", "online", 6);
        assert_eq!(status(&c), is(""), "none waits any more");
        assert_eq!(c.meta.software_update_status, None);
        // the sample's flag is the car's own on CAN
        assert_eq!(c.values.extra.update_installing, None);
        // it never said whether one is available: leaving the state ends it all the same
        let mut c = Car::default();
        c.apply("state", "updating", 1);
        c.apply("state", "asleep", 2);
        assert_eq!(status(&c), is(""));
    }

    /// After a start the broker sends its kept copies, however old: `updating` among them is no new word of an install,
    /// and one available is none that it is over, before the state came.
    #[test]
    fn a_kept_updating_is_no_new_word_of_an_install() {
        let mut c = Car::default();
        c.apply_as("update_available", "true", true, 1);
        assert_eq!(c.meta.off_can.update_status, None);
        c.apply_as("state", "updating", true, 1);
        assert_eq!(c.meta.off_can.update_status, None);
        // TeslaMate says it itself; the kept copy after a reconnection changes nothing
        c.apply("state", "updating", 2);
        assert_eq!(c.meta.off_can.update_status.as_deref(), Some("installing"));
        c.apply_as("state", "updating", true, 3);
        assert_eq!(c.meta.off_can.update_status.as_deref(), Some("installing"));
        // a kept state that is another: it left the install meanwhile
        let mut c = Car::default();
        c.apply_as("update_available", "true", true, 1);
        c.apply_as("state", "online", true, 1);
        assert_eq!(c.meta.off_can.update_status.as_deref(), Some("available"));
    }

    #[test]
    fn nil_null_and_empty_are_no_value_on_every_topic() {
        let mut c = Car::default();
        c.apply("display_name", "Made-up car", 1);
        c.apply("active_route_destination", "Made-up Lake", 1);
        c.apply("active_route_miles_to_arrival", "10", 1);
        c.apply("version", "2026.32.5", 1);
        c.apply("battery_level", "70", 1);
        c.apply("speed", "30", 1);
        c.apply("locked", "true", 1);
        c.apply("shift_state", "D", 1);
        assert!(c.take_meta(1_000).is_some() && c.take(1_000, 1_000).is_some());
        // the route ended, and TeslaMate has no value for the rest for a while
        for (name, empty) in [
            ("active_route_destination", "nil"),
            ("active_route_miles_to_arrival", "nil"),
            ("version", "NULL"),
            ("speed", ""),
            ("locked", " nil "),
            ("shift_state", "null"),
        ] {
            assert_eq!(c.apply(name, empty, 2_000), Applied::Value, "{name} {empty:?} clears it");
        }
        let o = c.take_meta(1_000 + META_EVERY_MS).unwrap();
        assert_eq!(o.off_can.route_destination, None, "no route, not a route to \"nil\"");
        assert_eq!((o.off_can.route_km, o.off_can.version.as_deref(), o.locked), (None, None, None));
        let s = c.take(2_100, 1_000).unwrap();
        assert_eq!((s.speed_kmh, s.gear), (None, None));
        // (the battery % it still has is not sent again with this time: it came at 1)
        assert_eq!(s.soc, None);
        // a name, a state and a place are never \"nil\" either
        assert_eq!(c.apply("display_name", "nil", 3_000), Applied::Nothing);
        assert_eq!(c.apply("state", "nil", 3_000), Applied::Nothing);
        assert_eq!(c.apply("location", "null", 3_000), Applied::Nothing);
        assert_eq!(c.meta.display_name.as_deref(), Some("Made-up car"));
        assert!(c.state().is_none());
    }

    const T: u64 = 1_790_000_000_000;

    /// Two hours of a car that stands locked in `state`, one message of another value every five minutes (`retained`:
    /// the broker's kept copies): the times and locks handed on after the first.
    fn two_quiet_hours(state: &str, retained: bool) -> Vec<(u64, Option<bool>)> {
        let mut c = Car::default();
        c.apply("state", state, T);
        c.apply("locked", "true", T);
        assert_eq!(c.take_meta(T).map(|m| (m.at_ms, m.off_can.locked)), Some((T, Some(true))));
        let mut told = Vec::new();
        for i in 1..=24u64 {
            let at = T + i * 300_000;
            c.apply_as("inside_temp", &format!("{}.5", 10 + i), retained, at);
            told.extend(c.take_meta(at + 1_000).map(|m| (m.at_ms, m.off_can.locked)));
            assert!(c.take_meta(at + 120_000).is_none(), "nothing new since: not again");
        }
        told
    }

    #[test]
    fn values_that_stay_the_same_are_as_new_as_teslamates_last_message() {
        let each: Vec<_> = (1..=24u64).map(|i| (T + i * 300_000, Some(true))).collect();
        assert_eq!(two_quiet_hours("online", false), each);
    }

    #[test]
    fn the_brokers_kept_copies_give_the_values_no_new_time() {
        assert!(two_quiet_hours("online", true).is_empty());
    }

    #[test]
    fn a_sleeping_cars_values_get_no_new_time() {
        assert!(two_quiet_hours("asleep", false).is_empty());
    }

    /// A car that wakes because it was unlocked: its state comes a moment before its lock, and the lock from before
    /// its sleep is not handed on in between as new.
    #[test]
    fn values_from_before_a_sleep_are_not_new_while_the_wake_is_still_coming_in() {
        let mut c = Car::default();
        c.apply("state", "online", T);
        c.apply("locked", "true", T);
        assert!(c.take_meta(T).is_some());
        c.apply("state", "asleep", T + 60_000);
        let woke = T + 7_200_000;
        c.apply("state", "online", woke);
        assert!(c.take_meta(woke).is_none(), "the rest of the burst is still to come");
        c.apply("locked", "false", woke + 10);
        let m = c.take_meta(woke + 10).unwrap();
        assert_eq!((m.at_ms, m.off_can.locked), (woke + 10, Some(false)));
    }

    #[test]
    fn states_as_facts() {
        let mut c = Car::default();
        assert!(c.fact(1, 10).is_none());
        c.apply("state", "asleep", 1_000);
        assert_eq!(c.fact(5_000, 60_000), Some(ApiFact { start_ms: 1_000, end_ms: 5_000, state: ApiState::Asleep }));
        assert_eq!(c.fact(500_000, 60_000).unwrap().end_ms, 61_000, "only as long as it is fresh");
        c.apply("state", "driving", 600_000);
        assert_eq!(c.fact(601_000, 60_000).unwrap().state, ApiState::Online);
        assert_eq!(api_state("offline"), Some(ApiState::Offline));
        assert_eq!(api_state("start"), None);
    }
}
