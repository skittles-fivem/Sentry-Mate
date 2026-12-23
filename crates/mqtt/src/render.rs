//! What goes on the wire: a car's values as one retained topic each, and its drive and charge events as JSON. Pure
//! functions of their inputs, so Settings → MQTT can preview exactly what a broker would get.
//!
//! Values are text (`80.5`, `true`, `driving`), in the owner's units; a value the car didn't send is not published
//! (the broker keeps the last one), never sent as 0. Positions, and the route's destination, go out only when
//! location publishing is on; while it is off, those topics are published empty, which clears anything a broker kept
//! from before.

use crate::error::Error;
use crate::settings::{Settings, Units};
use crate::topics::{Topics, check_prefix};
use model::off_can::{Kind, max_age_ms};
use model::{CarId, Charge, ChargeKind, Drive, Gear, Now, Position, SampleExtra, Sourced, State};
use serde_json::{Map, Value, json};

/// One MQTT message. Everything is sent at QoS 1 (at least once).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub topic: String,
    pub payload: String,
    pub retain: bool,
    /// The car it is about (none: the server's own status).
    pub car: Option<CarId>,
}

/// What Home Assistant shows for a car's device.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
pub struct CarInfo {
    pub name: String,
    /// e.g. `Model Y 2022`.
    pub model: Option<String>,
}

impl CarInfo {
    pub fn of(car: &model::Car) -> CarInfo {
        let model = car.vin.as_ref().and_then(|v| {
            let m = v.model_name()?;
            Some(match v.year {
                Some(y) => format!("{m} {y}"),
                None => m.to_string(),
            })
        });
        CarInfo { name: car.name.clone(), model }
    }
}

/// Where and how things are published: made once from the settings.
#[derive(Debug, Clone)]
pub struct Layout {
    pub topics: Topics,
    pub units: Units,
    pub location: bool,
    pub discovery: bool,
    /// This server's address (`https://host[:port]`), which each car's Home Assistant device links to: its Car
    /// overview. `None`: the devices have no link.
    pub device_url: Option<String>,
}

impl Layout {
    /// Needs only the prefixes to be valid (not a broker), so Settings → MQTT can preview before one is set.
    pub fn new(settings: &Settings) -> Result<Layout, Error> {
        check_prefix(&settings.prefix)?;
        check_prefix(&settings.discovery_prefix)?;
        Ok(Layout {
            topics: Topics::new(&settings.prefix, &settings.discovery_prefix),
            units: settings.units,
            location: settings.publish_location,
            discovery: settings.discovery,
            device_url: None,
        })
    }

    /// Links each car's device to its Car overview on `url` (Settings → Integrations, "Link on the device page").
    /// Only the `https://host[:port]` part is kept: the pages are served from the server's root, and a user name or
    /// password in the address never reaches Home Assistant. Anything else gives no link.
    #[must_use]
    pub fn with_device_url(mut self, url: Option<&str>) -> Layout {
        self.device_url = url.and_then(device_origin);
        self
    }
}

/// `https://host[:port]` of an https address, lowercased; `None` for any other address. The host is a name (letters,
/// digits, `-` and `_` between the dots) or an IPv6 address in brackets, and a port is 1 to 65535: Home Assistant
/// refuses a device link with anything else there, and with it every config of every car, so a user name or password,
/// a space, an empty host or a mistyped port gives no link. The settings' check for the link is this too, so a link
/// that saves is one the devices get.
pub fn device_origin(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let (host, after) = if let Some(v6) = authority.strip_prefix('[') {
        let close = v6.find(']')?;
        let inner = &v6[..close];
        if !inner.contains(':') || !inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return None;
        }
        authority.split_at(close + 2)
    } else {
        let at = authority.find(':').unwrap_or(authority.len());
        let (host, after) = authority.split_at(at);
        let label = |l: &str| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !host.split('.').all(label) {
            return None;
        }
        (host, after)
    };
    let host = host.to_ascii_lowercase();
    match after.strip_prefix(':') {
        None if after.is_empty() => Some(format!("https://{host}")),
        Some(p) if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) => {
            let port: u32 = p.parse().ok()?;
            (1..=65_535).contains(&port).then(|| format!("https://{host}:{port}"))
        }
        _ => None,
    }
}

/// A car's published values, one retained topic each (`<prefix>/cars/<id>/<key>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    /// `driving`, `charging`, `online`, `asleep` or `unknown`.
    State,
    Driving,
    Charging,
    /// The saved place's name, empty when the car is at none.
    Place,
    Soc,
    Range,
    Speed,
    /// Battery power, kW, positive out of the pack.
    Power,
    ChargePower,
    /// `ac` or `dc`.
    ChargeKind,
    EnergyRemaining,
    BatteryTemp,
    /// The coolant at the battery's inlet (CAN only).
    BatteryInletTemp,
    /// The coolant at the powertrain's inlet, the drive units' stator end windings (CAN only).
    PowertrainInletTemp,
    RearMotorTemp,
    FrontMotorTemp,
    OutsideTemp,
    InsideTemp,
    TireFrontLeft,
    TireFrontRight,
    TireRearLeft,
    TireRearRight,
    Odometer,
    /// `P`, `R`, `N` or `D`.
    Gear,
    /// The 12 V system's voltage.
    LvVoltage,
    /// The car's configuration, as the car names it (`code_<n>` for a value without a name).
    Paint,
    Wheels,
    Spoiler,
    Roof,
    /// GPS heading, degrees (not a position: published with location publishing off too).
    Heading,
    Elevation,
    SentryMode,
    ServiceMode,
    /// A technician's laptop with Tesla's Toolbox is or was connected (on only with `ServiceMode`).
    ServiceModePlus,
    /// `off`, `sentry`, `dog`, `camp` or `on`: what the screen shows.
    DisplayMode,
    /// Any of the four doors open.
    DoorsOpen,
    DoorFrontLeft,
    DoorFrontRight,
    DoorRearLeft,
    DoorRearRight,
    TrunkOpen,
    FrunkOpen,
    UserPresent,
    ClimateOn,
    PreconditioningCabin,
    PreconditioningBattery,
    RangeIdeal,
    /// Sentry Mate's own estimate: the energy left at the recent consumption.
    RangeEstimated,
    SocUsable,
    PluggedIn,
    /// `disconnected`, `no_power`, `about_to_charge`, `charging`, `complete` or `stopped`.
    ChargeStatus,
    /// The pack's lifetime charge counter, kWh: it never resets.
    ChargeEnergyAdded,
    ChargeLimit,
    ChargePortOpen,
    ChargerCurrent,
    ChargerVoltage,
    ChargerPhases,
    /// The AC current set on the screen, A.
    ChargeCurrentRequest,
    /// The AC current the car may draw, A.
    ChargeCurrentLimit,
    /// Minutes.
    TimeToFull,
    TireLow,
    /// kWh left on arrival, only while navigating.
    EnergyAtDestination,
    Navigating,
    /// A software update installing.
    Installing,
    /// The software version the car reports (an API input; the version text is not on CAN).
    Version,
    /// An update is waiting (available, scheduled, downloading or installing).
    UpdateAvailable,
    /// The waiting update's version.
    UpdateVersion,
    /// How much of the waiting update is downloaded, %.
    UpdateDownload,
    /// Locked, as an API input read it (never from a lock request).
    Locked,
    /// Any window open.
    WindowsOpen,
    WindowDriverFront,
    WindowPassengerFront,
    WindowDriverRear,
    WindowPassengerRear,
    /// The sunroof's position word (`closed`, `open`, `vent` ...).
    SunroofState,
    /// How far the sunroof is open, %.
    SunroofOpen,
    /// When a scheduled charge starts (ISO 8601, UTC).
    ScheduledChargeStart,
    /// The scheduled departure (ISO 8601, UTC).
    ScheduledDeparture,
    /// The navigation's destination.
    RouteDestination,
    /// Distance left on the route.
    RouteDistance,
    /// Minutes left on the route.
    RouteMinutes,
    /// The traffic delay on the route, minutes.
    RouteTrafficDelay,
    /// The electric parking brake engaged (the rear calipers' own state), apart from the gear.
    ParkingBrake,
    /// The car heating its battery.
    BatteryHeating,
    /// The energy the pack still takes to reach the charge limit, kWh; only while charging.
    EnergyToCharge,
    /// The pack's nominal full energy, kWh, as the Service mode's health test measures it.
    BatteryCapacity,
    /// The car's recommended (cold) tyre pressure, front axle.
    TirePressureFrontRecommended,
    /// The car's recommended (cold) tyre pressure, rear axle.
    TirePressureRearRecommended,
    /// The speed limit the car knows for the road it is on.
    SpeedLimit,
    /// Since when the car is in its state (ISO 8601, UTC).
    Since,
    /// The trim, as Car settings shows it.
    Trim,
    /// The Data health rule's verdict.
    Healthy,
    /// The gear is P.
    InPark,
    /// When these values were recorded on the car (ISO 8601, UTC); about a minute behind live.
    Updated,
    Latitude,
    Longitude,
    /// `{"latitude":…,"longitude":…,"gps_accuracy":…}`, for Home Assistant's device tracker.
    Location,
}

impl Field {
    pub const COUNT: usize = 97;
    pub const ALL: [Field; Field::COUNT] = [
        Field::State,
        Field::Driving,
        Field::Charging,
        Field::Place,
        Field::Soc,
        Field::Range,
        Field::Speed,
        Field::Power,
        Field::ChargePower,
        Field::ChargeKind,
        Field::EnergyRemaining,
        Field::BatteryTemp,
        Field::BatteryInletTemp,
        Field::PowertrainInletTemp,
        Field::RearMotorTemp,
        Field::FrontMotorTemp,
        Field::OutsideTemp,
        Field::InsideTemp,
        Field::TireFrontLeft,
        Field::TireFrontRight,
        Field::TireRearLeft,
        Field::TireRearRight,
        Field::Odometer,
        Field::Gear,
        Field::LvVoltage,
        Field::Paint,
        Field::Wheels,
        Field::Spoiler,
        Field::Roof,
        Field::Heading,
        Field::Elevation,
        Field::SentryMode,
        Field::ServiceMode,
        Field::ServiceModePlus,
        Field::DisplayMode,
        Field::DoorsOpen,
        Field::DoorFrontLeft,
        Field::DoorFrontRight,
        Field::DoorRearLeft,
        Field::DoorRearRight,
        Field::TrunkOpen,
        Field::FrunkOpen,
        Field::UserPresent,
        Field::ClimateOn,
        Field::PreconditioningCabin,
        Field::PreconditioningBattery,
        Field::RangeIdeal,
        Field::RangeEstimated,
        Field::SocUsable,
        Field::PluggedIn,
        Field::ChargeStatus,
        Field::ChargeEnergyAdded,
        Field::ChargeLimit,
        Field::ChargePortOpen,
        Field::ChargerCurrent,
        Field::ChargerVoltage,
        Field::ChargerPhases,
        Field::ChargeCurrentRequest,
        Field::ChargeCurrentLimit,
        Field::TimeToFull,
        Field::TireLow,
        Field::EnergyAtDestination,
        Field::Navigating,
        Field::Installing,
        Field::Version,
        Field::UpdateAvailable,
        Field::UpdateVersion,
        Field::UpdateDownload,
        Field::Locked,
        Field::WindowsOpen,
        Field::WindowDriverFront,
        Field::WindowPassengerFront,
        Field::WindowDriverRear,
        Field::WindowPassengerRear,
        Field::SunroofState,
        Field::SunroofOpen,
        Field::ScheduledChargeStart,
        Field::ScheduledDeparture,
        Field::RouteDestination,
        Field::RouteDistance,
        Field::RouteMinutes,
        Field::RouteTrafficDelay,
        Field::ParkingBrake,
        Field::BatteryHeating,
        Field::EnergyToCharge,
        Field::BatteryCapacity,
        Field::TirePressureFrontRecommended,
        Field::TirePressureRearRecommended,
        Field::SpeedLimit,
        Field::Since,
        Field::Trim,
        Field::Healthy,
        Field::InPark,
        Field::Updated,
        Field::Latitude,
        Field::Longitude,
        Field::Location,
    ];

    /// The topic's last level.
    pub fn key(self) -> &'static str {
        match self {
            Field::State => "state",
            Field::Driving => "driving",
            Field::Charging => "charging",
            Field::Place => "place",
            Field::Soc => "soc",
            Field::Range => "range",
            Field::Speed => "speed",
            Field::Power => "power",
            Field::ChargePower => "charge_power",
            Field::ChargeKind => "charge_kind",
            Field::EnergyRemaining => "energy_remaining",
            Field::BatteryTemp => "battery_temp",
            Field::BatteryInletTemp => "battery_inlet_temp",
            Field::PowertrainInletTemp => "powertrain_inlet_temp",
            Field::RearMotorTemp => "rear_motor_temp",
            Field::FrontMotorTemp => "front_motor_temp",
            Field::OutsideTemp => "outside_temp",
            Field::InsideTemp => "inside_temp",
            Field::TireFrontLeft => "tire_pressure_fl",
            Field::TireFrontRight => "tire_pressure_fr",
            Field::TireRearLeft => "tire_pressure_rl",
            Field::TireRearRight => "tire_pressure_rr",
            Field::Odometer => "odometer",
            Field::Gear => "gear",
            Field::LvVoltage => "lv_voltage",
            Field::Paint => "paint",
            Field::Wheels => "wheels",
            Field::Spoiler => "spoiler",
            Field::Roof => "roof",
            Field::Heading => "heading",
            Field::Elevation => "elevation",
            Field::SentryMode => "sentry_mode",
            Field::ServiceMode => "service_mode",
            Field::ServiceModePlus => "service_mode_plus",
            Field::DisplayMode => "display_mode",
            Field::DoorsOpen => "doors_open",
            Field::DoorFrontLeft => "door_front_left",
            Field::DoorFrontRight => "door_front_right",
            Field::DoorRearLeft => "door_rear_left",
            Field::DoorRearRight => "door_rear_right",
            Field::TrunkOpen => "trunk_open",
            Field::FrunkOpen => "frunk_open",
            Field::UserPresent => "user_present",
            Field::ClimateOn => "climate_on",
            Field::PreconditioningCabin => "preconditioning_cabin",
            Field::PreconditioningBattery => "preconditioning_battery",
            Field::RangeIdeal => "range_ideal",
            Field::RangeEstimated => "range_estimated",
            Field::SocUsable => "soc_usable",
            Field::PluggedIn => "plugged_in",
            Field::ChargeStatus => "charge_status",
            Field::ChargeEnergyAdded => "charge_energy_added",
            Field::ChargeLimit => "charge_limit",
            Field::ChargePortOpen => "charge_port_open",
            Field::ChargerCurrent => "charger_current",
            Field::ChargerVoltage => "charger_voltage",
            Field::ChargerPhases => "charger_phases",
            Field::ChargeCurrentRequest => "charge_current_request",
            Field::ChargeCurrentLimit => "charge_current_limit",
            Field::TimeToFull => "time_to_full",
            Field::TireLow => "tire_low",
            Field::EnergyAtDestination => "energy_at_destination",
            Field::Navigating => "navigating",
            Field::Installing => "installing",
            Field::Version => "version",
            Field::UpdateAvailable => "update_available",
            Field::UpdateVersion => "update_version",
            Field::UpdateDownload => "update_download",
            Field::Locked => "locked",
            Field::WindowsOpen => "windows_open",
            Field::WindowDriverFront => "window_driver_front",
            Field::WindowPassengerFront => "window_passenger_front",
            Field::WindowDriverRear => "window_driver_rear",
            Field::WindowPassengerRear => "window_passenger_rear",
            Field::SunroofState => "sunroof_state",
            Field::SunroofOpen => "sunroof_open",
            Field::ScheduledChargeStart => "scheduled_charge_start",
            Field::ScheduledDeparture => "scheduled_departure",
            Field::RouteDestination => "route_destination",
            Field::RouteDistance => "route_distance",
            Field::RouteMinutes => "route_minutes",
            Field::RouteTrafficDelay => "route_traffic_delay",
            Field::ParkingBrake => "parking_brake",
            Field::BatteryHeating => "battery_heating",
            Field::EnergyToCharge => "energy_to_charge",
            Field::BatteryCapacity => "battery_capacity",
            Field::TirePressureFrontRecommended => "tire_pressure_front_recommended",
            Field::TirePressureRearRecommended => "tire_pressure_rear_recommended",
            Field::SpeedLimit => "speed_limit",
            Field::Since => "since",
            Field::Trim => "trim",
            Field::Healthy => "healthy",
            Field::InPark => "in_park",
            Field::Updated => "updated",
            Field::Latitude => "latitude",
            Field::Longitude => "longitude",
            Field::Location => "location",
        }
    }

    /// Published only with location publishing on (and cleared while it is off): the position, and the route's
    /// destination, which says where the car is going.
    pub fn is_location(self) -> bool {
        matches!(self, Field::Latitude | Field::Longitude | Field::Location | Field::RouteDestination)
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// `v` rounded to `decimals`, or `None` if it isn't a finite number. Negative zero becomes 0.
pub(crate) fn round(v: f64, decimals: i32) -> Option<f64> {
    if !v.is_finite() {
        return None;
    }
    let m = 10f64.powi(decimals);
    let r = (v * m).round() / m;
    // so large that scaling overflows: it has no decimals to round anyway
    let r = if r.is_finite() { r } else { v };
    Some(if r == 0.0 { 0.0 } else { r })
}

/// Longest car name, model or place name published, in bytes (longer ones are cut).
pub const MAX_NAME: usize = 256;
/// Longest address published, in bytes (longer ones are cut).
pub const MAX_ADDRESS: usize = 1024;

/// `s` cut to at most `max` bytes, at a character boundary. Names and addresses are typed by people or looked up, so
/// without a bound one could make a message larger than the link sends (or the broker takes); that message would fail
/// the connection, be first in line again after reconnecting, and stop publishing for every car.
pub(crate) fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// A recommended tyre pressure (bar) that is one: [`model::MIN_RECOMMENDED_BAR`] or more.
fn recommended_bar(v: Option<f64>) -> Option<f64> {
    v.filter(|b| *b >= model::MIN_RECOMMENDED_BAR)
}

fn text(v: Option<f64>, decimals: i32) -> Option<String> {
    v.and_then(|v| round(v, decimals)).map(|r| r.to_string())
}

fn bool_text(b: bool) -> String {
    if b { "true" } else { "false" }.to_string()
}

/// The state Home Assistant shows: what the car is doing, else whether it is awake.
pub fn car_state(now: &Now) -> &'static str {
    if now.drives() {
        "driving"
    } else if now.sample.charging == Some(true) {
        "charging"
    } else {
        match now.state {
            Some(State::Online) => "online",
            Some(State::Asleep) => "asleep",
            Some(State::Unknown) | None => "unknown",
        }
    }
}

pub const STATES: [&str; 5] = ["driving", "charging", "online", "asleep", "unknown"];

fn valid_position(lat: Option<f64>, lon: Option<f64>) -> Option<(f64, f64)> {
    match (lat, lon) {
        (Some(la), Some(lo)) if (-90.0..=90.0).contains(&la) && (-180.0..=180.0).contains(&lo) => Some((la, lo)),
        _ => None,
    }
}

/// The text `field` is published as. `None`: not known, so nothing is published (one this server sent before is
/// cleared, see `worker::changed`). With location publishing off, the position fields are `Some("")`: an empty
/// retained message, which clears the broker's copy; so are the tyre slots while they are not the wheels.
pub fn field_payload(layout: &Layout, field: Field, now: &Now, place: Option<&str>) -> Option<String> {
    let (s, u) = (&now.sample, &layout.units);
    if field.is_location() && !layout.location {
        return Some(String::new());
    }
    let x = &s.extra;
    let o = &now.off_can;
    let name = |v: &Option<String>| v.as_deref().map(|t| clip(t, MAX_NAME).to_string());
    // the four slots are the wheels (front left, front right, rear left, rear right) unless the car says they are not
    // mapped yet: then a slot's pressure is no particular wheel's, and each is published empty (as the position with
    // location off), which clears what the broker has, one an older build or an earlier run sent included. A car that
    // never says either way keeps its four
    let tire = |i: usize| {
        if x.tires_mapped == Some(false) {
            return Some(String::new());
        }
        text(s.tpms_bar[i].map(|v| u.pressure(v)), u.pressure_decimals())
    };
    match field {
        Field::State => Some(car_state(now).to_string()),
        Field::Driving => Some(bool_text(now.drives())),
        Field::Charging => s.charging.map(bool_text),
        Field::Place => Some(clip(place.unwrap_or_default(), MAX_NAME).to_string()),
        Field::Soc => text(s.car_soc(), 1),
        Field::Range => text(s.range_km.filter(|v| *v >= 0.0).map(|v| u.distance(v)), 1),
        Field::Speed => text(s.speed_kmh.map(|v| u.speed(v)), 1),
        Field::Power => text(s.battery_power_kw, 2),
        Field::ChargePower => text(s.charge_power_kw, 2),
        Field::ChargeKind => s.charge_kind.map(|k| kind_text(k).to_string()),
        Field::EnergyRemaining => text(s.energy_remaining_kwh, 2),
        Field::BatteryTemp => text(s.battery_temp_c.map(|v| u.temperature(v)), 1),
        Field::BatteryInletTemp => text(x.battery_inlet_c.map(|v| u.temperature(v)), 1),
        Field::PowertrainInletTemp => text(x.powertrain_inlet_c.map(|v| u.temperature(v)), 1),
        Field::RearMotorTemp => text(x.rear_motor_c.map(|v| u.temperature(v)), 1),
        Field::FrontMotorTemp => text(x.front_motor_c.map(|v| u.temperature(v)), 1),
        Field::OutsideTemp => text(s.outside_temp_c.map(|v| u.temperature(v)), 1),
        Field::InsideTemp => text(s.inside_temp_c.map(|v| u.temperature(v)), 1),
        Field::TireFrontLeft => tire(0),
        Field::TireFrontRight => tire(1),
        Field::TireRearLeft => tire(2),
        Field::TireRearRight => tire(3),
        Field::Odometer => text(s.odometer_km.map(|v| u.distance(v)), 1),
        Field::Gear => s.gear.map(|g| gear_text(g).to_string()),
        Field::LvVoltage => text(s.lv_voltage_v, 2),
        Field::Paint => name(&x.paint),
        Field::Wheels => name(&x.wheels),
        Field::Spoiler => name(&x.spoiler),
        Field::Roof => name(&x.roof),
        Field::Heading => text(x.heading_deg, 0),
        Field::Elevation => text(s.elevation_m.map(|v| u.elevation(v)), 0),
        Field::SentryMode => x.sentry_mode.map(bool_text),
        Field::ServiceMode => x.service_mode.map(bool_text),
        Field::ServiceModePlus => x.service_mode_plus.map(bool_text),
        Field::DisplayMode => display_mode(x).map(str::to_string),
        Field::DoorsOpen => doors_open(x).map(bool_text),
        Field::DoorFrontLeft => x.door_fl.map(bool_text),
        Field::DoorFrontRight => x.door_fr.map(bool_text),
        Field::DoorRearLeft => x.door_rl.map(bool_text),
        Field::DoorRearRight => x.door_rr.map(bool_text),
        Field::TrunkOpen => x.trunk_open.map(bool_text),
        Field::FrunkOpen => x.frunk_open.map(bool_text),
        Field::UserPresent => x.user_present.map(bool_text),
        Field::ClimateOn => x.climate_on.map(bool_text),
        Field::PreconditioningCabin => x.preconditioning_cabin.map(bool_text),
        Field::PreconditioningBattery => x.preconditioning_battery.map(bool_text),
        Field::RangeIdeal => text(s.ideal_range_km.filter(|v| *v >= 0.0).map(|v| u.distance(v)), 1),
        Field::RangeEstimated => text(now.range_estimated_km.map(|v| u.distance(v)), 1),
        Field::SocUsable => text(x.usable_soc, 1),
        Field::PluggedIn => x.plugged_in.map(bool_text),
        Field::ChargeStatus => x.charge_status.as_deref().filter(|w| CHARGE_STATUSES.contains(w)).map(str::to_string),
        Field::ChargeEnergyAdded => text(s.total_charge_kwh, 2),
        Field::ChargeLimit => text(x.charge_limit_pct, 0),
        Field::ChargePortOpen => x.charge_port_open.map(bool_text),
        Field::ChargerCurrent => text(s.charger_current_a, 1),
        Field::ChargerVoltage => text(s.charger_voltage_v, 0),
        Field::ChargerPhases => text(x.charger_phases, 0),
        Field::ChargeCurrentRequest => text(x.charge_current_request_a, 1),
        Field::ChargeCurrentLimit => text(x.charge_current_limit_a, 1),
        Field::TimeToFull => text(x.time_to_full_min, 0),
        Field::TireLow => x.tire_low.map(bool_text),
        // the energy at the destination of a route only while there is one
        Field::EnergyAtDestination => {
            if x.navigating == Some(true) {
                text(x.energy_at_destination_kwh, 2)
            } else {
                None
            }
        }
        Field::Navigating => x.navigating.map(bool_text),
        Field::Installing => api(&o.update_installing, |b| Some(bool_text(*b))),
        // the version the Now page shows: the API input's, or the newest update row's (`Now::software`)
        Field::Version => {
            now.software.as_ref().map(|v| if v.stale { String::new() } else { clip(&v.version, MAX_NAME).to_string() })
        }
        Field::UpdateAvailable => api(&o.update_available, |b| Some(bool_text(*b))),
        Field::UpdateVersion => api(&o.update_version, |v| Some(clip(v, MAX_NAME).to_string())),
        Field::UpdateDownload => api(&o.update_download_pct, |p| text(Some(*p), 0)),
        Field::Locked => api(&o.locked, |b| Some(bool_text(*b))),
        Field::WindowsOpen => api(&o.windows_open, |b| Some(bool_text(*b))),
        Field::WindowDriverFront => api(&o.windows[0], |b| Some(bool_text(*b))),
        Field::WindowPassengerFront => api(&o.windows[1], |b| Some(bool_text(*b))),
        Field::WindowDriverRear => api(&o.windows[2], |b| Some(bool_text(*b))),
        Field::WindowPassengerRear => api(&o.windows[3], |b| Some(bool_text(*b))),
        Field::SunroofState => api(&o.sunroof_state, |v| Some(clip(v, MAX_NAME).to_string())),
        Field::SunroofOpen => api(&o.sunroof_pct, |p| text(Some(*p), 0)),
        Field::ScheduledChargeStart => api(&o.scheduled_charge_start_ms, |t| Some(iso_utc(*t))),
        Field::ScheduledDeparture => api(&o.scheduled_departure_ms, |t| Some(iso_utc(*t))),
        Field::RouteDestination => api(&o.route_destination, |v| Some(clip(v, MAX_NAME).to_string())),
        Field::RouteDistance => api(&o.route_km, |k| text(Some(u.distance(*k)), 1)),
        Field::RouteMinutes => api(&o.route_min, |m| text(Some(*m), 0)),
        Field::RouteTrafficDelay => api(&o.route_traffic_min, |m| text(Some(*m), 0)),
        Field::ParkingBrake => x.parking_brake.map(bool_text),
        Field::BatteryHeating => x.battery_heating_active.map(bool_text),
        Field::EnergyToCharge => text(x.energy_to_charge_kwh, 2),
        Field::BatteryCapacity => text(x.full_pack_kwh, 2),
        // an axle's, not a wheel's: published whether or not the four slots are mapped. Under 1 bar is no reading (the
        // raw 0 a car with none to give sends, which a Now kept from before may still hold): unknown, never 0
        Field::TirePressureFrontRecommended => {
            text(recommended_bar(x.tire_recommended_front_bar).map(|v| u.pressure(v)), u.pressure_decimals())
        }
        Field::TirePressureRearRecommended => {
            text(recommended_bar(x.tire_recommended_rear_bar).map(|v| u.pressure(v)), u.pressure_decimals())
        }
        Field::SpeedLimit => text(x.speed_limit_kph.map(|v| u.speed(v)), 0),
        Field::Since => now.since_ms.filter(|t| *t > 0).map(iso_utc),
        Field::Trim => name(&now.trim),
        Field::Healthy => now.healthy.map(bool_text),
        Field::InPark => s.gear.map(|g| bool_text(g == Gear::P)),
        Field::Updated => (now.at_ms > 0).then(|| iso_utc(now.at_ms)),
        Field::Latitude => valid_position(s.lat, s.lon).and_then(|(la, _)| text(Some(la), 6)),
        Field::Longitude => valid_position(s.lat, s.lon).and_then(|(_, lo)| text(Some(lo), 6)),
        Field::Location => valid_position(s.lat, s.lon).map(|(la, lo)| {
            let mut o = Map::new();
            o.insert("latitude".into(), num(Some(la), 6));
            o.insert("longitude".into(), num(Some(lo), 6));
            if let Some(acc) = s.gps_accuracy_m.and_then(|a| round(a, 0)) {
                o.insert("gps_accuracy".into(), acc.into());
            }
            Value::Object(o).to_string()
        }),
    }
}

/// An API input's value as text: `None` when no input gave it, empty when it is stale (which clears the broker's copy:
/// the lock state of an hour ago is not the lock state).
fn api<T>(v: &Option<Sourced<T>>, f: impl Fn(&T) -> Option<String>) -> Option<String> {
    match v {
        None => None,
        Some(s) if s.stale => Some(String::new()),
        Some(s) => f(&s.value),
    }
}

/// Which input gave `field`'s value, when it was read and whether it is stale: for the values no CAN message carries
/// (`None` for the others), and `installing`, which may be the car's own on CAN. The version's is the API input's or
/// the import's its update row came from (`None` for a live row no API input gave).
pub fn field_source(field: Field, now: &Now) -> Option<(model::Origin, u64, bool)> {
    let o = &now.off_can;
    fn of<T>(v: &Option<Sourced<T>>) -> Option<(model::Origin, u64, bool)> {
        v.as_ref().map(|s| (model::Origin::from(s.input), s.at_ms, s.stale))
    }
    match field {
        Field::Installing => of(&o.update_installing),
        Field::Version => now.software.as_ref().and_then(|s| Some((s.origin?, s.at_ms, s.stale))),
        Field::UpdateAvailable => of(&o.update_available),
        Field::UpdateVersion => of(&o.update_version),
        Field::UpdateDownload => of(&o.update_download_pct),
        Field::Locked => of(&o.locked),
        Field::WindowsOpen => of(&o.windows_open),
        Field::WindowDriverFront => of(&o.windows[0]),
        Field::WindowPassengerFront => of(&o.windows[1]),
        Field::WindowDriverRear => of(&o.windows[2]),
        Field::WindowPassengerRear => of(&o.windows[3]),
        Field::SunroofState => of(&o.sunroof_state),
        Field::SunroofOpen => of(&o.sunroof_pct),
        Field::ScheduledChargeStart => of(&o.scheduled_charge_start_ms),
        Field::ScheduledDeparture => of(&o.scheduled_departure_ms),
        Field::RouteDestination => of(&o.route_destination),
        Field::RouteDistance => of(&o.route_km),
        Field::RouteMinutes => of(&o.route_min),
        Field::RouteTrafficDelay => of(&o.route_traffic_min),
        _ => None,
    }
}

/// Which age limit `field`'s value has, for those [`field_source`] gives.
fn age_kind(field: Field) -> Option<Kind> {
    Some(match field {
        Field::Version => Kind::Version,
        Field::Installing | Field::UpdateAvailable | Field::UpdateVersion | Field::UpdateDownload => Kind::Update,
        Field::Locked
        | Field::WindowsOpen
        | Field::WindowDriverFront
        | Field::WindowPassengerFront
        | Field::WindowDriverRear
        | Field::WindowPassengerRear
        | Field::SunroofState
        | Field::SunroofOpen => Kind::Body,
        Field::ScheduledChargeStart | Field::ScheduledDeparture => Kind::Schedule,
        Field::RouteDestination | Field::RouteDistance | Field::RouteMinutes | Field::RouteTrafficDelay => Kind::Route,
        _ => return None,
    })
}

/// When the next of `now`'s values turns stale, after `at_ms`, or a schedule time passes, which is then none (`None`:
/// none will). A stale value is published empty, but only when its car is published, and an input that stopped
/// answering brings no new Now: the publisher publishes the car again then.
pub fn next_stale_ms(now: &Now, at_ms: u64) -> Option<u64> {
    let o = &now.off_can;
    let schedule = [&o.scheduled_charge_start_ms, &o.scheduled_departure_ms];
    let passes = schedule.into_iter().flatten().filter(|s| !s.stale).map(|s| s.value).filter(|t| *t > at_ms);
    let turns = |f: Field| {
        let (_, read_ms, stale) = field_source(f, now)?;
        // (that an update installs stands shorter than that none does)
        let installs = f == Field::Installing && o.update_installing.as_ref().is_some_and(|i| i.value);
        let kind = if installs { Kind::Installing } else { age_kind(f)? };
        // (stale once older than the limit, not at it)
        let t = read_ms.saturating_add(max_age_ms(kind)).saturating_add(1);
        (!stale && t > at_ms).then_some(t)
    };
    Field::ALL.into_iter().filter_map(turns).chain(passes).min()
}

/// What the screen shows: `off`, else `sentry` in Sentry mode, else `dog` or `camp` (keep climate), else `on`; `None`
/// when the car did not say whether the screen is on.
pub fn display_mode(x: &SampleExtra) -> Option<&'static str> {
    Some(match x.display_on? {
        false => "off",
        true if x.sentry_mode == Some(true) => "sentry",
        true => match x.keep_climate.as_deref() {
            Some("dog") => "dog",
            Some("camp") => "camp",
            _ => "on",
        },
    })
}

/// The charge status words (another word is not published).
pub const CHARGE_STATUSES: [&str; 6] =
    ["disconnected", "no_power", "about_to_charge", "charging", "complete", "stopped"];

pub const DISPLAY_MODES: [&str; 5] = ["off", "sentry", "dog", "camp", "on"];

/// Whether any door is open: `true` when one is, `false` when all four are known closed.
fn doors_open(x: &SampleExtra) -> Option<bool> {
    let doors = [x.door_fl, x.door_fr, x.door_rl, x.door_rr];
    if doors.contains(&Some(true)) {
        Some(true)
    } else if doors.iter().all(|d| *d == Some(false)) {
        Some(false)
    } else {
        None
    }
}

fn kind_text(k: ChargeKind) -> &'static str {
    match k {
        ChargeKind::Ac => "ac",
        ChargeKind::Dc => "dc",
    }
}

fn gear_text(g: Gear) -> &'static str {
    match g {
        Gear::P => "P",
        Gear::R => "R",
        Gear::N => "N",
        Gear::D => "D",
    }
}

/// Every known value of a car, as retained messages in [`Field::ALL`] order.
pub fn now_messages(layout: &Layout, now: &Now, place: Option<&str>) -> Vec<Message> {
    Field::ALL
        .iter()
        .filter_map(|&f| {
            field_payload(layout, f, now, place).map(|payload| Message {
                topic: layout.topics.field(now.car, f.key()),
                payload,
                retain: true,
                car: Some(now.car),
            })
        })
        .collect()
}

/// Empty retained messages for every value topic of a car: a broker forgets them.
pub fn clear_messages(layout: &Layout, car: CarId) -> Vec<Message> {
    Field::ALL
        .iter()
        .map(|f| Message {
            topic: layout.topics.field(car, f.key()),
            payload: String::new(),
            retain: true,
            car: Some(car),
        })
        .collect()
}

/// A drive or a charge starting or ending, a new software version, or someone seen in the car. Place names are the
/// saved places' names (the caller looks them up); positions and addresses go out only with location publishing on.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    DriveStarted {
        drive: Box<Drive>,
        start_place: Option<String>,
    },
    DriveEnded {
        drive: Box<Drive>,
        start_place: Option<String>,
        end_place: Option<String>,
    },
    ChargeStarted {
        charge: Box<Charge>,
        place: Option<String>,
    },
    ChargeEnded {
        charge: Box<Charge>,
        place: Option<String>,
    },
    /// The car runs other software than before: the update's id, when, and the version with where it came from, when
    /// known.
    SoftwareChanged {
        car: CarId,
        update: String,
        at_ms: u64,
        version: Option<String>,
        source: Option<String>,
    },
    /// Someone is in the car, nobody was before.
    UserPresent {
        car: CarId,
        at_ms: u64,
        place: Option<String>,
        position: Option<Box<Position>>,
    },
    /// An update waits to be installed: when it was first seen, and the version the car runs.
    UpdateOffered {
        car: CarId,
        at_ms: u64,
        version: Option<String>,
        installed: Option<String>,
    },
    /// An update that waited is gone without having installed: last seen waiting, first seen gone, and when that was
    /// sure (`at_ms`).
    UpdateGone {
        car: CarId,
        at_ms: u64,
        version: Option<String>,
        installed: Option<String>,
        last_waiting_ms: u64,
        first_gone_ms: u64,
        /// The car said it was in service mode in that time.
        service_mode: bool,
    },
}

impl Event {
    /// Home Assistant's event types, as its event entity lists them.
    pub const TYPES: [&'static str; 8] = [
        "drive_started",
        "drive_ended",
        "charge_started",
        "charge_ended",
        "software_changed",
        "user_present",
        "update_offered",
        "update_gone",
    ];

    pub fn car(&self) -> CarId {
        match self {
            Event::DriveStarted { drive, .. } | Event::DriveEnded { drive, .. } => drive.car,
            Event::ChargeStarted { charge, .. } | Event::ChargeEnded { charge, .. } => charge.car,
            Event::SoftwareChanged { car, .. } | Event::UserPresent { car, .. } => *car,
            Event::UpdateOffered { car, .. } | Event::UpdateGone { car, .. } => *car,
        }
    }

    pub fn event_type(&self) -> &'static str {
        match self {
            Event::DriveStarted { .. } => "drive_started",
            Event::DriveEnded { .. } => "drive_ended",
            Event::ChargeStarted { .. } => "charge_started",
            Event::ChargeEnded { .. } => "charge_ended",
            Event::SoftwareChanged { .. } => "software_changed",
            Event::UserPresent { .. } => "user_present",
            Event::UpdateOffered { .. } => "update_offered",
            Event::UpdateGone { .. } => "update_gone",
        }
    }
}

/// A number rounded to `decimals`, or `null` when not known.
fn num(v: Option<f64>, decimals: i32) -> Value {
    v.and_then(|v| round(v, decimals)).map_or(Value::Null, Value::from)
}

fn put(o: &mut Map<String, Value>, key: &str, v: Value) {
    o.insert(key.to_string(), v);
}

fn put_position(
    o: &mut Map<String, Value>,
    layout: &Layout,
    prefix: &str,
    p: Option<&Position>,
    address: Option<&str>,
) {
    if !layout.location {
        return;
    }
    let pos = p.and_then(|p| valid_position(Some(p.lat), Some(p.lon)));
    put(o, &format!("{prefix}latitude"), num(pos.map(|(la, _)| la), 6));
    put(o, &format!("{prefix}longitude"), num(pos.map(|(_, lo)| lo), 6));
    put(o, &format!("{prefix}address"), address.map_or(Value::Null, |a| clip(a, MAX_ADDRESS).into()));
}

/// The event as JSON on `<prefix>/cars/<id>/event`, not retained: `event_type` (as Home Assistant's event entity
/// wants it), the ids (the car's number; the drive's or charge's id as text, as the API has it: an imported row's id is
/// over 2^53 and would lose digits as a JSON number), times in ISO 8601 UTC, and the summary in the owner's units (named in `units`). Unknown values
/// are `null`.
pub fn event_message(layout: &Layout, event: &Event) -> Message {
    let u = &layout.units;
    let dist = |v: Option<f64>| num(v.map(|v| u.distance(v)), 1);
    let temp = |v: Option<f64>| num(v.map(|v| u.temperature(v)), 1);
    let place = |p: &Option<String>| p.as_deref().map_or(Value::Null, |s| clip(s, MAX_NAME).into());
    let text = |t: &Option<String>| t.as_deref().map_or(Value::Null, |s| clip(s, MAX_NAME).into());
    let mut o = Map::new();
    put(&mut o, "event_type", event.event_type().into());
    put(&mut o, "car", event.car().into());
    match event {
        Event::DriveStarted { drive, start_place } | Event::DriveEnded { drive, start_place, .. } => {
            let d = drive;
            put(&mut o, "drive", d.id.to_string().into());
            put(&mut o, "start", iso_utc(d.start_ms).into());
            put(&mut o, "start_place", place(start_place));
            put(&mut o, "start_soc", num(d.start_soc, 1));
            put(&mut o, "start_range", dist(d.start_range_km));
            put(&mut o, "start_odometer", dist(d.start_odometer_km));
            put_position(&mut o, layout, "start_", d.start.as_ref(), d.start_address.as_deref());
            if let Event::DriveEnded { end_place, .. } = event {
                put(&mut o, "end", iso_utc(d.end_ms).into());
                put(&mut o, "end_place", place(end_place));
                put(&mut o, "duration_min", num(Some(d.duration_min()), 1));
                put(&mut o, "distance", dist(d.distance_km));
                put(&mut o, "energy_used_kwh", num(d.energy_used_kwh, 2));
                put(&mut o, "efficiency", num(d.efficiency_wh_km().map(|e| u.efficiency(e)), 0));
                put(&mut o, "speed_max", num(d.speed_max_kmh.map(|v| u.speed(v)), 1));
                put(&mut o, "power_max_kw", num(d.power_max_kw, 1));
                put(&mut o, "power_min_kw", num(d.power_min_kw, 1));
                put(&mut o, "end_soc", num(d.end_soc, 1));
                put(&mut o, "end_range", dist(d.end_range_km));
                put(&mut o, "end_odometer", dist(d.end_odometer_km));
                put(&mut o, "outside_temp_avg", temp(d.outside_temp_avg_c));
                put(&mut o, "inside_temp_avg", temp(d.inside_temp_avg_c));
                put(&mut o, "ascent", num(d.ascent_m.map(|v| u.elevation(v)), 0));
                put(&mut o, "descent", num(d.descent_m.map(|v| u.elevation(v)), 0));
                put_position(&mut o, layout, "end_", d.end.as_ref(), d.end_address.as_deref());
            }
        }
        Event::ChargeStarted { charge, place: at } | Event::ChargeEnded { charge, place: at } => {
            let c = charge;
            put(&mut o, "charge", c.id.to_string().into());
            put(&mut o, "start", iso_utc(c.start_ms).into());
            put(&mut o, "place", place(at));
            put(&mut o, "kind", c.kind.map_or(Value::Null, |k| kind_text(k).into()));
            put(&mut o, "start_soc", num(c.start_soc, 1));
            put(&mut o, "start_range", dist(c.start_range_km));
            put_position(&mut o, layout, "", c.position.as_ref(), c.address.as_deref());
            if let Event::ChargeEnded { .. } = event {
                put(&mut o, "end", iso_utc(c.end_ms).into());
                put(&mut o, "duration_min", num(Some(c.duration_min()), 1));
                put(&mut o, "energy_added_kwh", num(c.energy_added_kwh, 2));
                put(&mut o, "energy_used_kwh", num(c.energy_used_kwh, 2));
                put(&mut o, "power_max_kw", num(c.power_max_kw, 1));
                put(&mut o, "end_soc", num(c.end_soc, 1));
                put(&mut o, "end_range", dist(c.end_range_km));
                put(&mut o, "battery_temp_avg", temp(c.battery_temp_avg_c));
                put(&mut o, "outside_temp_avg", temp(c.outside_temp_avg_c));
                // in the place's currency
                put(&mut o, "cost", num(c.cost, 2));
            }
        }
        // (as the API's events list has it)
        Event::SoftwareChanged { update, at_ms, version, source, .. } => {
            put(&mut o, "update", update.as_str().into());
            put(&mut o, "at", iso_utc(*at_ms).into());
            put(&mut o, "version", text(version));
            put(&mut o, "version_source", text(source));
        }
        Event::UserPresent { at_ms, place: at, position, .. } => {
            put(&mut o, "at", iso_utc(*at_ms).into());
            put(&mut o, "place", place(at));
            put_position(&mut o, layout, "", position.as_deref(), None);
        }
        Event::UpdateOffered { at_ms, version, installed, .. } => {
            put(&mut o, "at", iso_utc(*at_ms).into());
            put(&mut o, "version", text(version));
            put(&mut o, "installed_version", text(installed));
        }
        Event::UpdateGone { at_ms, version, installed, last_waiting_ms, first_gone_ms, service_mode, .. } => {
            put(&mut o, "at", iso_utc(*at_ms).into());
            put(&mut o, "version", text(version));
            put(&mut o, "installed_version", text(installed));
            put(&mut o, "last_waiting", iso_utc(*last_waiting_ms).into());
            put(&mut o, "first_gone", iso_utc(*first_gone_ms).into());
            put(&mut o, "service_mode", (*service_mode).into());
        }
    }
    // (only a drive's and a charge's carry values that have a unit)
    if event.event_type().starts_with("drive_") || event.event_type().starts_with("charge_") {
        put(
            &mut o,
            "units",
            json!({
                "distance": u.distance_unit(),
                "speed": u.speed_unit(),
                "temperature": u.temperature_unit(),
                "efficiency": u.efficiency_unit(),
                "elevation": u.elevation_unit(),
            }),
        );
    }
    Message {
        topic: layout.topics.event(event.car()),
        payload: Value::Object(o).to_string(),
        retain: false,
        car: Some(event.car()),
    }
}

/// `2026-11-16T09:30:00+00:00`: ISO 8601 in UTC, to the second, as Home Assistant's timestamp sensors take it.
pub fn iso_utc(ms: u64) -> String {
    let secs = ms / 1000;
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Days since 1970-01-01 → (year, month, day) in the proleptic Gregorian calendar (the well-known era arithmetic:
/// 400-year eras of 146,097 days, years starting in March so leap days fall last).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::settings::{DistanceUnit, PressureUnit, TemperatureUnit};
    use model::Sample;

    pub(crate) fn layout(location: bool, units: Units) -> Layout {
        Layout {
            topics: Topics::new("sentry-mate", "homeassistant"),
            units,
            location,
            discovery: true,
            device_url: None,
        }
    }

    /// A synthetic parked car (made-up position, nowhere in particular).
    pub(crate) fn parked(car: CarId) -> Now {
        Now {
            range_estimated_km: None,
            healthy: None,
            since_ms: None,
            trim: None,
            off_can: Box::default(),
            software: None,
            car,
            at_ms: 1_794_150_000_000,
            state: Some(State::Online),
            driving: false,
            place: Some(1),
            sample: Sample {
                t_ms: 1_794_150_000_000,
                lat: Some(10.123_456_7),
                lon: Some(-20.765_432_1),
                gps_accuracy_m: Some(4.4),
                speed_kmh: Some(0.0),
                gear: Some(Gear::P),
                odometer_km: Some(12_345.67),
                soc: Some(80.46),
                range_km: Some(402.3),
                energy_remaining_kwh: Some(58.123),
                battery_power_kw: Some(-0.3),
                battery_temp_c: Some(21.04),
                outside_temp_c: Some(-3.4),
                inside_temp_c: Some(19.0),
                charging: Some(false),
                lv_voltage_v: Some(13.456),
                tpms_bar: [Some(2.9), Some(2.875), None, Some(3.0)],
                extra: model::SampleExtra {
                    battery_inlet_c: Some(22.375),
                    rear_motor_c: Some(61.0),
                    ..Default::default()
                },
                ..Sample::default()
            },
        }
    }

    fn payload(msgs: &[Message], key: &str) -> Option<String> {
        msgs.iter().find(|m| m.topic.ends_with(&format!("/{key}"))).map(|m| m.payload.clone())
    }

    #[test]
    fn values_and_topics() {
        let l = layout(false, Units::default());
        let msgs = now_messages(&l, &parked(7), Some("Home"));
        assert!(msgs.iter().all(|m| m.retain && m.topic.starts_with("sentry-mate/cars/c7/")));
        let p = |k| payload(&msgs, k);
        assert_eq!(p("state").as_deref(), Some("online"));
        assert_eq!(p("driving").as_deref(), Some("false"));
        assert_eq!(p("charging").as_deref(), Some("false"));
        assert_eq!(p("place").as_deref(), Some("Home"));
        assert_eq!(p("soc").as_deref(), Some("80.5"));
        assert_eq!(p("range").as_deref(), Some("402.3"));
        assert_eq!(p("speed").as_deref(), Some("0"));
        assert_eq!(p("power").as_deref(), Some("-0.3"));
        assert_eq!(p("energy_remaining").as_deref(), Some("58.12"));
        assert_eq!(p("battery_temp").as_deref(), Some("21"));
        assert_eq!(p("battery_inlet_temp").as_deref(), Some("22.4"));
        assert_eq!(p("rear_motor_temp").as_deref(), Some("61"));
        assert_eq!(p("front_motor_temp"), None, "not sent by the car: not published");
        assert_eq!(p("outside_temp").as_deref(), Some("-3.4"));
        assert_eq!(p("tire_pressure_fl").as_deref(), Some("2.9"));
        assert_eq!(p("tire_pressure_fr").as_deref(), Some("2.88"));
        assert_eq!(p("tire_pressure_rl"), None, "not sent by the car: not published");
        assert_eq!(p("odometer").as_deref(), Some("12345.7"));
        assert_eq!(p("gear").as_deref(), Some("P"));
        assert_eq!(p("lv_voltage").as_deref(), Some("13.46"));
        assert_eq!(p("updated").as_deref(), Some("2026-11-08T15:00:00+00:00"));
        assert_eq!(p("charge_power"), None);
        assert_eq!(p("charge_kind"), None);
        assert_eq!(p("place"), Some("Home".into()));
        assert_eq!(
            now_messages(&l, &parked(7), None).iter().find(|m| m.topic.ends_with("/place")).unwrap().payload,
            ""
        );

        // the values from the car's own messages that came later (made-up readings)
        let more = [
            "parking_brake",
            "battery_heating",
            "energy_to_charge",
            "battery_capacity",
            "tire_pressure_front_recommended",
            "tire_pressure_rear_recommended",
            "speed_limit",
        ];
        for k in more {
            assert_eq!(p(k), None, "{k}: not sent by the car, not published");
        }
        let mut n = parked(7);
        let x = &mut n.sample.extra;
        x.parking_brake = Some(true);
        x.battery_heating_active = Some(false);
        x.energy_to_charge_kwh = Some(12.346);
        x.full_pack_kwh = Some(78.84);
        x.tire_recommended_front_bar = Some(2.9);
        x.tire_recommended_rear_bar = Some(3.1);
        x.speed_limit_kph = Some(80.0);
        // the recommended pressures are the axles', so an unmapped car still has them
        x.tires_mapped = Some(false);
        let msgs = now_messages(&l, &n, None);
        let got: Vec<_> = more.iter().map(|k| payload(&msgs, k)).collect();
        let want = ["true", "false", "12.35", "78.84", "2.9", "3.1", "80"];
        assert_eq!(got, want.map(|w| Some(w.to_string())));
        let us = Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi };
        let msgs = now_messages(&layout(false, us), &n, None);
        let got: Vec<_> = more[4..].iter().map(|k| payload(&msgs, k)).collect();
        assert_eq!(got, [Some("42.1".into()), Some("45".into()), Some("50".into())], "psi and mph");
        assert_eq!(payload(&msgs, "battery_capacity").as_deref(), Some("78.84"), "kWh in any units");
    }

    /// A car with no recommended pressure to give sends raw 0: a Now kept from before that was no reading may still
    /// hold 0 bar, which is published as unknown, never 0 (the worker clears what an older build left on the broker:
    /// `a_recommended_pressure_left_on_the_broker_by_an_older_build_is_cleared_once_a_connection`).
    #[test]
    fn a_recommended_pressure_of_0_is_unknown_not_0_bar() {
        let l = layout(false, Units::default());
        let mut n = parked(7);
        n.sample.extra.tire_recommended_front_bar = Some(0.0);
        n.sample.extra.tire_recommended_rear_bar = Some(0.0);
        let msgs = now_messages(&l, &n, None);
        for k in ["tire_pressure_front_recommended", "tire_pressure_rear_recommended"] {
            assert_eq!(payload(&msgs, k), None, "{k}");
        }
        n.sample.extra.tire_recommended_front_bar = Some(2.9);
        assert_eq!(payload(&now_messages(&l, &n, None), "tire_pressure_front_recommended").as_deref(), Some("2.9"));
    }

    #[test]
    fn location_only_when_on() {
        let off = now_messages(&layout(false, Units::default()), &parked(7), Some("Home"));
        for key in ["latitude", "longitude", "location"] {
            assert_eq!(payload(&off, key).as_deref(), Some(""), "{key} is cleared while location is off");
        }
        assert!(off.iter().all(|m| !m.payload.contains("10.12") && !m.payload.contains("20.76")), "no position leaks");

        let on = now_messages(&layout(true, Units::default()), &parked(7), Some("Home"));
        assert_eq!(payload(&on, "latitude").as_deref(), Some("10.123457"));
        assert_eq!(payload(&on, "longitude").as_deref(), Some("-20.765432"));
        let loc: Value = serde_json::from_str(&payload(&on, "location").unwrap()).unwrap();
        assert_eq!(loc, json!({"latitude": 10.123457, "longitude": -20.765432, "gps_accuracy": 4.0}));

        let mut nowhere = parked(7);
        nowhere.sample.lat = Some(95.0);
        assert_eq!(payload(&now_messages(&layout(true, Units::default()), &nowhere, None), "location"), None);
        nowhere.sample.lat = None;
        assert_eq!(payload(&now_messages(&layout(true, Units::default()), &nowhere, None), "latitude"), None);
    }

    #[test]
    fn tyres_only_while_the_slots_are_the_wheels() {
        let l = layout(false, Units::default());
        let corners = ["tire_pressure_fl", "tire_pressure_fr", "tire_pressure_rl", "tire_pressure_rr"];
        let mut n = parked(7);
        n.sample.extra.tire_low = Some(true);
        for mapped in [None, Some(true)] {
            n.sample.extra.tires_mapped = mapped;
            let msgs = now_messages(&l, &n, None);
            let got: Vec<_> = corners.iter().map(|k| payload(&msgs, k)).collect();
            assert_eq!(got, [Some("2.9".into()), Some("2.88".into()), None, Some("3".into())], "{mapped:?}");
        }
        n.sample.extra.tires_mapped = Some(false);
        let msgs = now_messages(&l, &n, None);
        for k in corners {
            assert_eq!(payload(&msgs, k).as_deref(), Some(""), "{k}: not mapped, no wheel's: cleared");
        }
        assert_eq!(payload(&msgs, "tire_low").as_deref(), Some("true"), "the low flag is the car's, mapped or not");
    }

    #[test]
    fn the_route_destination_only_with_location_on() {
        use model::{Input, Sourced};
        let mut n = parked(7);
        n.off_can.route_destination =
            Some(Sourced { value: "Made-up Street 1".into(), at_ms: 1, input: Input::TeslaApi, stale: false });
        n.off_can.route_km = Some(Sourced { value: 12.0, at_ms: 1, input: Input::TeslaApi, stale: false });
        assert!(Field::RouteDestination.is_location());
        let off = now_messages(&layout(false, Units::default()), &n, None);
        assert_eq!(payload(&off, "route_destination").as_deref(), Some(""), "cleared while location is off");
        assert!(off.iter().all(|m| !m.payload.contains("Made-up Street")), "where it goes does not leak");
        assert_eq!(payload(&off, "route_distance").as_deref(), Some("12"), "how far is no place");
        let on = now_messages(&layout(true, Units::default()), &n, None);
        assert_eq!(payload(&on, "route_destination").as_deref(), Some("Made-up Street 1"));
    }

    #[test]
    fn units_as_chosen() {
        let us = Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi };
        let msgs = now_messages(&layout(false, us), &parked(7), None);
        let p = |k| payload(&msgs, k).unwrap();
        assert_eq!(p("range"), "250"); // 402.3 km
        assert_eq!(p("odometer"), "7671.2"); // 12,345.67 km
        assert_eq!(p("battery_temp"), "69.9"); // 21.04 °C
        assert_eq!(p("battery_inlet_temp"), "72.3"); // 22.375 °C
        assert_eq!(p("outside_temp"), "25.9"); // -3.4 °C
        assert_eq!(p("tire_pressure_fl"), "42.1"); // 2.9 bar
        assert_eq!(p("soc"), "80.5", "percentages don't change");
        let mut moving = parked(7);
        moving.sample.speed_kmh = Some(100.0);
        assert_eq!(payload(&now_messages(&layout(false, us), &moving, None), "speed").unwrap(), "62.1");
    }

    #[test]
    fn states() {
        let mut n = parked(1);
        assert_eq!(car_state(&n), "online");
        n.sample.charging = Some(true);
        assert_eq!(car_state(&n), "charging");
        // a Now flagged driving that is in P, or charging with no gear, stands still (the Now page's rule)
        n.driving = true;
        assert_eq!(car_state(&n), "charging");
        n.sample.gear = None;
        assert_eq!(car_state(&n), "charging");
        assert_eq!(field_payload(&layout(false, Units::default()), Field::Driving, &n, None).as_deref(), Some("false"));
        n.sample.gear = Some(model::Gear::D);
        assert_eq!(car_state(&n), "driving");
        assert_eq!(field_payload(&layout(false, Units::default()), Field::Driving, &n, None).as_deref(), Some("true"));
        n = Now { state: Some(State::Asleep), ..Now::default() };
        assert_eq!(car_state(&n), "asleep");
        n.state = None;
        assert_eq!(car_state(&n), "unknown");
        assert!(STATES.contains(&car_state(&n)));
        let msgs = now_messages(&layout(false, Units::default()), &Now::default(), None);
        let keys: Vec<_> = msgs.iter().map(|m| m.topic.rsplit('/').next().unwrap()).collect();
        assert_eq!(
            keys,
            ["state", "driving", "place", "route_destination", "latitude", "longitude", "location"],
            "nothing known, nothing made up (the location ones are cleared while location publishing is off)"
        );
    }

    #[test]
    fn body_comfort_and_charge_details() {
        // made-up values throughout
        let mut n = parked(4);
        n.range_estimated_km = Some(321.04);
        n.healthy = Some(true);
        n.sample.ideal_range_km = Some(420.0);
        n.sample.elevation_m = Some(123.4);
        n.sample.total_charge_kwh = Some(12_345.678);
        n.sample.charger_current_a = Some(15.96);
        n.sample.charger_voltage_v = Some(229.6);
        n.sample.extra = SampleExtra {
            paint: Some("synthetic_blue".into()),
            wheels: Some("code_99".into()),
            heading_deg: Some(181.6),
            sentry_mode: Some(false),
            service_mode: Some(true),
            service_mode_plus: Some(false),
            display_on: Some(true),
            keep_climate: Some("dog".into()),
            door_fl: Some(false),
            door_fr: Some(false),
            door_rl: Some(true),
            door_rr: Some(false),
            trunk_open: Some(false),
            usable_soc: Some(77.04),
            plugged_in: Some(true),
            charge_status: Some("complete".into()),
            charge_limit_pct: Some(80.0),
            charger_phases: Some(3.0),
            time_to_full_min: Some(0.0),
            energy_at_destination_kwh: Some(31.5),
            navigating: Some(false),
            ..SampleExtra::default()
        };
        n.off_can.update_installing =
            Some(Sourced { value: false, at_ms: n.at_ms, input: model::Input::Smo, stale: false });
        let msgs = now_messages(&layout(false, Units::default()), &n, None);
        let p = |k| payload(&msgs, k);
        assert_eq!(p("paint").as_deref(), Some("synthetic_blue"));
        assert_eq!(p("wheels").as_deref(), Some("code_99"));
        assert_eq!(p("spoiler"), None, "not sent: not published");
        assert_eq!(p("heading").as_deref(), Some("182"), "heading is not a position");
        assert_eq!(p("elevation").as_deref(), Some("123"));
        assert_eq!((p("service_mode").as_deref(), p("service_mode_plus").as_deref()), (Some("true"), Some("false")));
        assert_eq!(p("display_mode").as_deref(), Some("dog"));
        assert_eq!(p("doors_open").as_deref(), Some("true"), "one door open is enough");
        assert_eq!(p("door_rear_left").as_deref(), Some("true"));
        assert_eq!(p("door_front_left").as_deref(), Some("false"));
        assert_eq!(p("frunk_open"), None);
        assert_eq!(p("soc_usable").as_deref(), Some("77"));
        assert_eq!(p("range_ideal").as_deref(), Some("420"));
        assert_eq!(p("range_estimated").as_deref(), Some("321"));
        assert_eq!(p("charge_status").as_deref(), Some("complete"));
        assert_eq!(p("charge_energy_added").as_deref(), Some("12345.68"));
        assert_eq!(p("charger_current").as_deref(), Some("16"));
        assert_eq!(p("charger_voltage").as_deref(), Some("230"));
        assert_eq!(p("charger_phases").as_deref(), Some("3"));
        assert_eq!(p("time_to_full").as_deref(), Some("0"), "0 minutes is a value");
        assert_eq!(p("energy_at_destination"), None, "not navigating: no destination");
        assert_eq!(p("navigating").as_deref(), Some("false"));
        assert_eq!(p("in_park").as_deref(), Some("true"));
        assert_eq!(p("healthy").as_deref(), Some("true"));
        assert_eq!(p("installing").as_deref(), Some("false"));

        n.sample.extra.navigating = Some(true);
        n.sample.extra.door_rl = Some(false);
        n.sample.extra.sentry_mode = Some(true);
        n.sample.gear = Some(Gear::D);
        let us = Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi };
        let msgs = now_messages(&layout(false, us), &n, None);
        let p = |k| payload(&msgs, k);
        assert_eq!(p("energy_at_destination").as_deref(), Some("31.5"));
        assert_eq!(p("doors_open").as_deref(), Some("false"), "all four known closed");
        assert_eq!(p("display_mode").as_deref(), Some("sentry"));
        assert_eq!(p("in_park").as_deref(), Some("false"));
        assert_eq!(p("elevation").as_deref(), Some("405"), "123.4 m in feet");
        assert_eq!(p("range_estimated").as_deref(), Some("199.5"));
        n.sample.extra.door_rr = None;
        n.sample.extra.display_on = Some(false);
        let msgs = now_messages(&layout(false, us), &n, None);
        assert_eq!(payload(&msgs, "doors_open"), None, "a door not known: not said closed");
        assert_eq!(payload(&msgs, "display_mode").as_deref(), Some("off"));

        // Home Assistant has an entity for each of them
        let configs = crate::discovery::configs(&layout(false, Units::default()), 4, &CarInfo::default());
        let has = |component: &str, key: &str| {
            let topic = format!("homeassistant/{component}/sentry-mate_c4/{key}/config");
            configs.iter().find(|m| m.topic == topic).map(|m| serde_json::from_str::<Value>(&m.payload).unwrap())
        };
        let energy = has("sensor", "charge_energy_added").unwrap();
        assert_eq!(
            (energy["device_class"].as_str(), energy["state_class"].as_str()),
            (Some("energy"), Some("total_increasing"))
        );
        assert_eq!(energy["unit_of_measurement"], "kWh");
        assert_eq!(has("binary_sensor", "door_rear_left").unwrap()["device_class"], "door");
        assert_eq!(has("binary_sensor", "frunk_open").unwrap()["device_class"], "opening");
        assert_eq!(has("binary_sensor", "user_present").unwrap()["device_class"], "occupancy");
        assert_eq!(has("binary_sensor", "plugged_in").unwrap()["device_class"], "plug");
        assert_eq!(has("binary_sensor", "tire_low").unwrap()["device_class"], "problem");
        assert_eq!(has("binary_sensor", "installing").unwrap()["device_class"], "update");
        assert_eq!(has("sensor", "display_mode").unwrap()["options"], json!(DISPLAY_MODES));
        assert_eq!(has("sensor", "heading").unwrap()["unit_of_measurement"], "°");
        for key in [
            "paint",
            "wheels",
            "spoiler",
            "roof",
            "elevation",
            "range_ideal",
            "range_estimated",
            "soc_usable",
            "charge_status",
            "charge_limit",
            "charger_current",
            "charger_voltage",
            "charger_phases",
            "charge_current_request",
            "charge_current_limit",
            "time_to_full",
            "energy_at_destination",
        ] {
            assert!(has("sensor", key).is_some(), "{key}");
        }
        for key in [
            "sentry_mode",
            "service_mode",
            "service_mode_plus",
            "doors_open",
            "door_front_left",
            "door_front_right",
            "door_rear_right",
            "trunk_open",
            "climate_on",
            "preconditioning_cabin",
            "preconditioning_battery",
            "charge_port_open",
            "navigating",
            "healthy",
            "in_park",
        ] {
            assert!(has("binary_sensor", key).is_some(), "{key}");
        }
    }

    #[test]
    fn a_charge_ended_publishes_zero_charger_volts_and_amps() {
        // made-up values: charging, then the charge over, as the Tesla API alone gives it (0 V and 0 A, not missing)
        let l = layout(false, Units::default());
        let mut n = parked(5);
        n.sample.charger_voltage_v = Some(229.6);
        n.sample.charger_current_a = Some(15.96);
        let msgs = now_messages(&l, &n, None);
        assert_eq!(
            (payload(&msgs, "charger_voltage"), payload(&msgs, "charger_current")),
            (Some("230".into()), Some("16".into()))
        );
        n.sample.charger_voltage_v = Some(0.0);
        n.sample.charger_current_a = Some(0.0);
        let msgs = now_messages(&l, &n, None);
        assert_eq!(
            (payload(&msgs, "charger_voltage"), payload(&msgs, "charger_current")),
            (Some("0".into()), Some("0".into())),
            "published, so the charge's last values do not stay"
        );
        // (missing, nothing is published: the broker would keep the charge's last values)
        n.sample.charger_voltage_v = None;
        n.sample.charger_current_a = None;
        let msgs = now_messages(&l, &n, None);
        assert_eq!((payload(&msgs, "charger_voltage"), payload(&msgs, "charger_current")), (None, None));
    }

    #[test]
    fn numbers() {
        assert_eq!(round(0.1 + 0.2, 1), Some(0.3));
        assert_eq!(round(-0.04, 1), Some(0.0));
        assert_eq!(round(f64::NAN, 1), None);
        assert_eq!(round(f64::INFINITY, 1), None);
        assert_eq!(round(1e307, 2), Some(1e307));
        assert_eq!(text(Some(-0.0), 1).as_deref(), Some("0"));
        assert_eq!(text(Some(1234567.891), 2).as_deref(), Some("1234567.89"));
    }

    #[test]
    fn times() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(iso_utc(1_700_000_000_999), "2023-11-14T22:13:20+00:00");
        assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00+00:00");
        assert_eq!(iso_utc(4_107_542_400_000), "2100-03-01T00:00:00+00:00");
        assert_eq!(iso_utc(1_798_761_599_000), "2026-12-31T23:59:59+00:00");
    }

    pub(crate) fn drive(car: CarId) -> Drive {
        let pos = |lat: f64, lon: f64| Position { lat, lon, ..Position::default() };
        Drive {
            id: 42,
            car,
            start_ms: 1_794_150_000_000,
            end_ms: 1_794_151_800_000,
            start: Some(pos(10.5, 20.5)),
            end: Some(pos(10.6, 20.6)),
            start_place: Some(1),
            end_place: None,
            start_address: Some("1 Synthetic Road".into()),
            end_address: None,
            start_odometer_km: Some(1000.0),
            end_odometer_km: Some(1032.19),
            distance_km: Some(32.19),
            speed_max_kmh: Some(112.65),
            power_max_kw: Some(150.04),
            power_min_kw: Some(-60.0),
            energy_used_kwh: Some(5.0),
            start_soc: Some(80.0),
            end_soc: Some(73.5),
            start_range_km: Some(400.0),
            end_range_km: Some(367.0),
            outside_temp_avg_c: Some(10.0),
            inside_temp_avg_c: None,
            ascent_m: Some(120.0),
            descent_m: Some(80.0),
            source: model::Source::Live,
            inputs: model::Inputs::NONE,
            rules_version: 1,
        }
    }

    #[test]
    fn drive_events() {
        let km = layout(false, Units::default());
        let start =
            event_message(&km, &Event::DriveStarted { drive: Box::new(drive(3)), start_place: Some("Home".into()) });
        assert_eq!((start.topic.as_str(), start.retain), ("sentry-mate/cars/c3/event", false));
        let v: Value = serde_json::from_str(&start.payload).unwrap();
        assert_eq!(v["event_type"], "drive_started");
        // the drive's id is text, as the API's ids are: a JSON number that large loses digits in a browser, in
        // Home Assistant and in Node-RED (an imported row's id is over 2^53)
        assert_eq!((v["car"].as_u64(), v["drive"].as_str()), (Some(3), Some("42")));
        let mut big = drive(3);
        big.id = 13_835_061_355_494_956_640;
        let m = event_message(&km, &Event::DriveStarted { drive: Box::new(big), start_place: None });
        assert!(m.payload.contains(r#""drive":"13835061355494956640""#), "{}", m.payload);
        assert_eq!(v["start"], "2026-11-08T15:00:00+00:00");
        assert_eq!(v["start_place"], "Home");
        assert_eq!(v["start_soc"], 80.0);
        assert!(v.get("end").is_none() && v.get("distance").is_none(), "a start has no summary yet");
        assert!(v.get("start_latitude").is_none() && v.get("start_address").is_none(), "location is off");

        let end = event_message(
            &km,
            &Event::DriveEnded { drive: Box::new(drive(3)), start_place: Some("Home".into()), end_place: None },
        );
        let v: Value = serde_json::from_str(&end.payload).unwrap();
        assert_eq!(v["event_type"], "drive_ended");
        assert_eq!(v["end"], "2026-11-08T15:30:00+00:00");
        assert_eq!(v["duration_min"], 30.0);
        assert_eq!(v["distance"], 32.2);
        assert_eq!(v["energy_used_kwh"], 5.0);
        assert_eq!(v["efficiency"], 155.0); // 5 kWh / 32.19 km
        assert_eq!(v["end_place"], Value::Null);
        assert_eq!(v["inside_temp_avg"], Value::Null, "unknown is null, never 0");
        assert_eq!(v["units"]["distance"], "km");
        assert!(!end.payload.contains("Synthetic") && !end.payload.contains("10.5"), "no position or address");

        let us = Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi };
        let l = layout(true, us);
        let v: Value = serde_json::from_str(
            &event_message(&l, &Event::DriveEnded { drive: Box::new(drive(3)), start_place: None, end_place: None })
                .payload,
        )
        .unwrap();
        assert_eq!(v["distance"], 20.0); // 32.19 km
        assert_eq!(v["speed_max"], 70.0); // 112.65 km/h
        assert_eq!(v["efficiency"], 250.0); // 155.3 Wh/km
        assert_eq!(v["outside_temp_avg"], 50.0);
        assert_eq!(v["ascent"], 394.0); // 120 m
        assert_eq!(
            v["units"],
            json!({"distance":"mi","speed":"mph","temperature":"°F","efficiency":"Wh/mi","elevation":"ft"})
        );
        assert_eq!((v["start_latitude"].as_f64(), v["end_longitude"].as_f64()), (Some(10.5), Some(20.6)));
        assert_eq!(v["start_address"], "1 Synthetic Road");
        assert_eq!(v["end_address"], Value::Null);
    }

    #[test]
    fn software_and_someone_in_the_car_are_events_too() {
        let l = layout(false, Units::default());
        let new = Event::SoftwareChanged {
            car: 5,
            update: "13835061355494956640".into(),
            at_ms: 1_794_150_000_000,
            version: Some("2026.44.1".into()),
            source: None,
        };
        let m = event_message(&l, &new);
        assert_eq!((m.topic.as_str(), m.retain), ("sentry-mate/cars/c5/event", false));
        // what the API's events list gives for the same update, nothing more
        assert_eq!(
            serde_json::from_str::<Value>(&m.payload).unwrap(),
            json!({ "event_type": "software_changed", "car": 5, "update": "13835061355494956640",
                    "at": iso_utc(1_794_150_000_000), "version": "2026.44.1", "version_source": null })
        );
        let seen = Event::UserPresent {
            car: 5,
            at_ms: 1_794_150_000_000,
            place: Some("Work".into()),
            position: Some(Box::new(Position { lat: 1.25, lon: 2.5, ..Position::default() })),
        };
        let v: Value = serde_json::from_str(&event_message(&l, &seen).payload).unwrap();
        assert_eq!(
            v,
            json!({ "event_type": "user_present", "car": 5, "at": iso_utc(1_794_150_000_000), "place": "Work" })
        );
        // the position only with location publishing on
        let v: Value = serde_json::from_str(&event_message(&layout(true, Units::default()), &seen).payload).unwrap();
        assert_eq!((v["latitude"].as_f64(), v["longitude"].as_f64()), (Some(1.25), Some(2.5)));
        assert!(Event::TYPES.contains(&new.event_type()) && Event::TYPES.contains(&seen.event_type()));
    }

    #[test]
    fn an_update_offered_and_one_gone_are_events_too() {
        let l = layout(false, Units::default());
        let (a, b, c) = (1_794_150_000_000, 1_794_151_000_000, 1_794_151_300_000);
        let (version, installed) = (Some("2026.44.5".to_string()), Some("2026.38.4".to_string()));
        let offered = Event::UpdateOffered { car: 5, at_ms: a, version: version.clone(), installed: installed.clone() };
        let v: Value = serde_json::from_str(&event_message(&l, &offered).payload).unwrap();
        assert_eq!(
            v,
            json!({ "event_type": "update_offered", "car": 5, "at": iso_utc(a), "version": "2026.44.5",
                    "installed_version": "2026.38.4" })
        );
        let gone = Event::UpdateGone {
            car: 5,
            at_ms: c,
            version,
            installed,
            last_waiting_ms: a,
            first_gone_ms: b,
            service_mode: false,
        };
        let v: Value = serde_json::from_str(&event_message(&l, &gone).payload).unwrap();
        assert_eq!(
            v,
            json!({ "event_type": "update_gone", "car": 5, "at": iso_utc(c), "version": "2026.44.5",
                    "installed_version": "2026.38.4", "last_waiting": iso_utc(a), "first_gone": iso_utc(b),
                    "service_mode": false })
        );
        assert!(Event::TYPES.contains(&offered.event_type()) && Event::TYPES.contains(&gone.event_type()));
    }

    #[test]
    fn charge_events() {
        let charge = Charge {
            id: 9,
            car: 5,
            start_ms: 1_794_150_000_000,
            end_ms: 1_794_157_200_000,
            position: Some(Position { lat: 1.25, lon: 2.5, ..Position::default() }),
            place: Some(2),
            address: None,
            kind: Some(ChargeKind::Dc),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(40.123),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(10.0),
            end_soc: Some(80.0),
            start_range_km: Some(50.0),
            end_range_km: Some(400.0),
            power_max_kw: Some(250.0),
            outside_temp_avg_c: None,
            battery_temp_avg_c: Some(40.0),
            cost: Some(12.3456),
            source: model::Source::Live,
            inputs: model::Inputs::NONE,
            rules_version: 1,
        };
        let l = layout(false, Units::default());
        let s: Value = serde_json::from_str(
            &event_message(&l, &Event::ChargeStarted { charge: Box::new(charge.clone()), place: Some("Work".into()) })
                .payload,
        )
        .unwrap();
        assert_eq!(s["event_type"], "charge_started");
        assert_eq!((s["charge"].as_str(), s["car"].as_u64()), (Some("9"), Some(5)));
        assert_eq!((s["place"].as_str(), s["kind"].as_str()), (Some("Work"), Some("dc")));
        assert!(s.get("energy_added_kwh").is_none() && s.get("latitude").is_none());
        let msg = event_message(&l, &Event::ChargeEnded { charge: Box::new(charge), place: Some("Work".into()) });
        assert_eq!(msg.topic, "sentry-mate/cars/c5/event");
        let e: Value = serde_json::from_str(&msg.payload).unwrap();
        assert_eq!(e["event_type"], "charge_ended");
        assert_eq!(e["duration_min"], 120.0);
        assert_eq!(e["energy_added_kwh"], 40.12);
        assert_eq!(e["energy_used_kwh"], Value::Null);
        assert_eq!((e["end_soc"].as_f64(), e["cost"].as_f64()), (Some(80.0), Some(12.35)));
        assert!(Event::TYPES.contains(&"charge_ended"));
    }

    #[test]
    fn clipping_cuts_at_a_character() {
        assert_eq!(clip("Home", 10), "Home");
        assert_eq!(clip("Home", 2), "Ho");
        assert_eq!(clip("Café", 4), "Caf", "é is two bytes: cut before it, not through it");
        assert_eq!(clip("Café", 5), "Café");
        assert_eq!(clip("ééé", 1), "");
    }

    #[test]
    fn every_message_is_small_however_long_the_names() {
        // names and addresses people type or look up: control characters grow 6x as JSON (\u0001), and 4-byte
        // characters must not be cut through
        let long = format!("{}{}", "\u{1}".repeat(400_000), "🚗".repeat(100_000));
        let info = CarInfo { name: long.clone(), model: Some(long.clone()) };
        let mut d = drive(3);
        d.start_address = Some(long.clone());
        d.end_address = Some(long.clone());
        let c = Charge {
            id: 1,
            car: 3,
            start_ms: 0,
            end_ms: 0,
            position: d.start.clone(),
            place: None,
            address: Some(long.clone()),
            kind: None,
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: None,
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            power_max_kw: None,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: model::Source::Live,
            inputs: model::Inputs::NONE,
            rules_version: 1,
        };
        let p = || Some(long.clone());
        for l in [layout(true, Units::default()), layout(false, Units::default())] {
            let mut msgs = now_messages(&l, &parked(3), Some(&long));
            msgs.extend(crate::discovery::configs(&l, 3, &info));
            for e in [
                Event::DriveStarted { drive: Box::new(d.clone()), start_place: p() },
                Event::DriveEnded { drive: Box::new(d.clone()), start_place: p(), end_place: p() },
                Event::ChargeStarted { charge: Box::new(c.clone()), place: p() },
                Event::ChargeEnded { charge: Box::new(c.clone()), place: p() },
            ] {
                msgs.push(event_message(&l, &e));
            }
            for m in &msgs {
                let size = m.topic.len() + m.payload.len();
                assert!(size <= 32 * 1024, "{} is {size} bytes", m.topic);
                if m.payload.starts_with('{') {
                    let _: Value = serde_json::from_str(&m.payload).unwrap();
                }
            }
            let place = msgs.iter().find(|m| m.topic.ends_with("/place")).unwrap();
            assert_eq!(place.payload.len(), MAX_NAME);
        }
    }

    #[test]
    fn car_info() {
        let mut car = model::Car {
            id: 1,
            name: "Family car".into(),
            vehicle_keys: vec![],
            preferred_key: None,
            vin: None,
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 0,
            inputs: Default::default(),
        };
        assert_eq!(CarInfo::of(&car), CarInfo { name: "Family car".into(), model: None });
        car.vin = Some(model::VinInfo {
            vin_prefix: "X".into(),
            model: Some('Y'),
            year: Some(2022),
            plant: None,
            via: 0x405,
        });
        assert_eq!(CarInfo::of(&car).model.as_deref(), Some("Model Y 2022"));
    }

    #[test]
    fn values_off_the_can_bus_come_from_the_api_inputs_and_clear_when_stale() {
        use model::{Input, Origin, Sourced};
        let layout = Layout::new(&Settings::default()).unwrap();
        let src = |input, stale| (input, 1_800_000_000_000u64, stale);
        fn sv<T>(value: T, (input, at_ms, stale): (Input, u64, bool)) -> Option<Sourced<T>> {
            Some(Sourced { value, at_ms, input, stale })
        }
        let mut n = parked(1);
        n.since_ms = Some(1_800_000_000_000);
        n.trim = Some("Long Range".into());
        n.off_can.locked = sv(true, src(Input::TeslaApi, false));
        n.off_can.windows_open = sv(false, src(Input::TeslafiApi, false));
        n.off_can.windows[0] = sv(false, src(Input::TeslafiApi, false));
        n.software = Some(model::SoftwareNow {
            version: "2026.32.5".into(),
            origin: Some(Origin::TeslaApi),
            at_ms: 1_800_000_000_000,
            stale: false,
        });
        n.off_can.update_available = sv(true, src(Input::TeslaApi, false));
        n.off_can.update_installing = sv(false, src(Input::TeslaApi, false));
        n.off_can.sunroof_pct = sv(15.0, src(Input::TeslaApi, true));
        n.off_can.route_km = sv(16.093_44, src(Input::TeslaApi, false));
        let got: std::collections::HashMap<String, String> = now_messages(&layout, &n, None)
            .into_iter()
            .map(|m| (m.topic.rsplit('/').next().unwrap_or_default().to_string(), m.payload))
            .collect();
        let at = |k: &str| got.get(k).map(String::as_str);
        assert_eq!(at("locked"), Some("true"));
        assert_eq!(at("windows_open"), Some("false"));
        assert_eq!(at("window_driver_front"), Some("false"));
        assert_eq!(at("window_passenger_front"), None, "not known: not published");
        assert_eq!(at("version"), Some("2026.32.5"));
        assert_eq!(at("update_available"), Some("true"));
        assert_eq!(at("sunroof_open"), Some(""), "stale: cleared");
        assert_eq!(at("route_distance"), Some("16.1"));
        assert_eq!(at("since"), Some("2027-01-15T08:00:00+00:00"));
        assert_eq!(at("trim"), Some("Long Range"));
        assert_eq!(field_source(Field::Locked, &n), Some((Origin::TeslaApi, 1_800_000_000_000, false)));
        assert_eq!(field_source(Field::Version, &n), Some((Origin::TeslaApi, 1_800_000_000_000, false)));
        assert_eq!(field_source(Field::Soc, &n), None);
        // installing: as the engine judged it, whatever the sample's own CAN bit says
        assert_eq!(at("installing"), Some("false"));
        assert_eq!(field_source(Field::Installing, &n).map(|s| s.0), Some(Origin::TeslaApi));
        n.sample.extra.update_installing = Some(true);
        let installing = |n: &Now| field_payload(&layout, Field::Installing, n, None);
        assert_eq!(installing(&n).as_deref(), Some("false"));
        n.sample.extra.update_installing = Some(false);
        n.off_can.update_installing = sv(true, src(Input::Smo, false));
        assert_eq!(installing(&n).as_deref(), Some("true"));
        assert_eq!(field_source(Field::Installing, &n).map(|s| s.0), Some(Origin::Smo));
        // it is published again once the word is two hours old, and cleared then
        let alone = model::OffCanNow { update_installing: n.off_can.update_installing.clone(), ..Default::default() };
        (n.off_can, n.software) = (Box::new(alone), None);
        let read = 1_800_000_000_000;
        assert_eq!(next_stale_ms(&n, read), Some(read + model::off_can::INSTALLING_MAX_AGE_MS + 1));
        n.off_can.update_installing = sv(false, src(Input::TeslaApi, true));
        assert_eq!(installing(&n).as_deref(), Some(""));
    }

    /// Each API value turns stale at the moment [`next_stale_ms`] gave beforehand, the soonest first; once another
    /// input's newer reading stands in, at that one's.
    #[test]
    fn the_next_value_to_turn_stale() {
        use model::off_can::{self, OffCan, Reading, fuse};
        use model::{Input, SoftwareNow, SourceOrder};
        let all = OffCan {
            version: Some("2026.2.3".into()),
            update_status: Some("available".into()),
            update_version: Some("2026.4.1".into()),
            update_download_pct: Some(10.0),
            locked: Some(true),
            windows: [Some(false); 4],
            windows_open: None,
            sunroof_state: Some("closed".into()),
            sunroof_pct: Some(0.0),
            // (after the last of the age limits: a schedule time that has passed is none)
            scheduled_charge_start_ms: Some(1_800_000_000_000 + 40 * 86_400_000),
            scheduled_departure_ms: Some(1_800_000_000_000 + 40 * 86_400_000),
            route_destination: Some("Somewhere".into()),
            route_km: Some(10.0),
            route_min: Some(12.0),
            route_traffic_min: Some(1.0),
        };
        let read: u64 = 1_800_000_000_000;
        let now_at = |at: u64, readings: &[Reading<'_>]| {
            let mut n = parked(7);
            n.off_can = Box::new(fuse(at, readings, &SourceOrder::default()));
            n.software = n.off_can.version.as_ref().map(|v| SoftwareNow {
                version: v.value.clone(),
                origin: Some(v.input.into()),
                at_ms: v.at_ms,
                stale: v.stale,
            });
            n
        };
        let one = [Reading { input: Input::TeslaApi, at_ms: read, values: &all }];
        let stale = |at: u64| {
            let n = now_at(at, &one);
            Field::ALL.into_iter().filter(|f| field_source(*f, &n).is_some_and(|s| s.2)).count()
        };
        // every value with a source has an age limit, and no other
        let n = now_at(read, &one);
        for f in Field::ALL {
            assert_eq!(age_kind(f).is_some(), field_source(f, &n).is_some(), "{f:?}");
        }
        let mut at = read;
        for limit in [
            off_can::ROUTE_MAX_AGE_MS,
            off_can::BODY_MAX_AGE_MS,
            off_can::UPDATE_MAX_AGE_MS,
            off_can::SCHEDULE_MAX_AGE_MS,
            off_can::VERSION_MAX_AGE_MS,
        ] {
            let next = read + limit + 1;
            assert_eq!(next_stale_ms(&now_at(at, &one), at), Some(next));
            assert_eq!(stale(next - 1), stale(at), "nothing sooner");
            assert!(stale(next) > stale(at), "stale then");
            at = next;
        }
        assert_eq!(next_stale_ms(&now_at(at, &one), at), None, "all stale");
        assert_eq!(next_stale_ms(&parked(7), read), None, "no API value");

        // a schedule time passes before its reading is old: the car is published again then, and has none
        let soon = OffCan { scheduled_departure_ms: Some(read + 3_600_000), ..OffCan::default() };
        let soon = [Reading { input: Input::TeslaApi, at_ms: read, values: &soon }];
        assert_eq!(next_stale_ms(&now_at(read, &soon), read), Some(read + 3_600_000));
        let after = now_at(read + 3_600_000, &soon);
        assert_eq!(field_source(Field::ScheduledDeparture, &after), None);
        assert_eq!(next_stale_ms(&after, read + 3_600_000), None);

        // two inputs: the first one's lock state until it is stale, then the other's, read a minute later
        let locked = OffCan { locked: Some(true), ..OffCan::default() };
        let two = [
            Reading { input: Input::TeslaApi, at_ms: read, values: &locked },
            Reading { input: Input::TeslafiApi, at_ms: read + 60_000, values: &locked },
        ];
        let (now, first) = (read + 60_000, read + off_can::BODY_MAX_AGE_MS + 1);
        assert_eq!(next_stale_ms(&now_at(now, &two), now), Some(first));
        assert_eq!(next_stale_ms(&now_at(first, &two), first), Some(first + 60_000));
    }

    /// The version is the one the Now page shows (`Now::software`): an update row's when no API input reads one (a
    /// TeslaFi import's here), with that import as its source; an API input's that went stale is cleared.
    #[test]
    fn version_from_an_update_row_alone() {
        use model::{ImportSite, Input, Origin, SoftwareNow, Sourced};
        let layout = Layout::new(&Settings::default()).unwrap();
        let mut n = parked(2);
        assert_eq!(field_payload(&layout, Field::Version, &n, None), None, "no version: not published");
        assert_eq!(field_source(Field::Version, &n), None);
        n.software = Some(SoftwareNow {
            version: "2026.2.3".into(),
            origin: Some(Origin::Import(ImportSite::Teslafi)),
            at_ms: 1_800_000_000_000,
            stale: false,
        });
        assert!(n.off_can.version.is_none());
        assert_eq!(field_payload(&layout, Field::Version, &n, None).as_deref(), Some("2026.2.3"));
        assert_eq!(
            field_source(Field::Version, &n),
            Some((Origin::Import(ImportSite::Teslafi), 1_800_000_000_000, false))
        );
        // a live row no API input gave: the version, with no source to name
        n.software = Some(SoftwareNow { origin: None, ..n.software.clone().unwrap() });
        assert_eq!(field_payload(&layout, Field::Version, &n, None).as_deref(), Some("2026.2.3"));
        assert_eq!(field_source(Field::Version, &n), None);
        // the off-CAN reading alone is not what is published: the Now's software is
        n.software = None;
        n.off_can.version = Some(Sourced { value: "2026.1.1".into(), at_ms: 1, input: Input::TeslaApi, stale: false });
        assert_eq!(field_payload(&layout, Field::Version, &n, None), None);
        // stale: cleared
        n.software =
            Some(SoftwareNow { version: "2026.1.1".into(), origin: Some(Origin::TeslaApi), at_ms: 1, stale: true });
        assert_eq!(field_payload(&layout, Field::Version, &n, None).as_deref(), Some(""));
    }
}
