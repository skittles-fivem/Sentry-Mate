//! Home Assistant MQTT discovery: one device per car, with its sensors, binary sensors, a device tracker (only with
//! location publishing on) and an event entity (drives, charges, new software, someone in the car). Configs are
//! retained, so Home Assistant finds them again after a restart without the server listening for it; each car's are
//! sent once per connection (again only if its name changes or it was out of the recent-car cache).
//!
//! Every config is read-only: sensors, binary sensors, a tracker and an event, never a command topic. Each one names
//! the entity id Home Assistant should give a new entity (`sensor.sentry_mate_c7_soc`), so dashboards and automations
//! don't depend on the car's name; entities made before keep theirs, because the unique id never changes.

use crate::render::{CHARGE_STATUSES, DISPLAY_MODES, Event, Field, Layout, MAX_NAME, Message, STATES, clip};
use model::CarId;
use serde_json::{Map, Value, json};

/// The unit a sensor shows, in the owner's choice where there is one.
#[derive(Debug, Clone, Copy)]
enum Unit {
    None,
    Percent,
    Distance,
    Speed,
    Power,
    Energy,
    Temperature,
    Pressure,
    Volt,
    Amp,
    Degree,
    Elevation,
    Minutes,
}

struct Entity {
    field: Field,
    component: &'static str,
    name: &'static str,
    device_class: Option<&'static str>,
    state_class: Option<&'static str>,
    unit: Unit,
    icon: Option<&'static str>,
    /// The values an `enum` sensor can take.
    options: &'static [&'static str],
    /// Decimals Home Assistant shows by default (the value itself may carry more). Tyre pressures take theirs from
    /// the unit instead, see [`precision`].
    precision: Option<u8>,
    diagnostic: bool,
}

impl Entity {
    const fn digits(self, decimals: u8) -> Entity {
        Entity { precision: Some(decimals), ..self }
    }

    const fn icon(self, icon: &'static str) -> Entity {
        Entity { icon: Some(icon), ..self }
    }
}

const fn sensor(field: Field, name: &'static str, device_class: &'static str, unit: Unit) -> Entity {
    Entity {
        field,
        component: "sensor",
        name,
        device_class: Some(device_class),
        state_class: Some("measurement"),
        unit,
        icon: None,
        options: &[],
        precision: None,
        diagnostic: false,
    }
}

const fn text(field: Field, name: &'static str, icon: &'static str, options: &'static [&'static str]) -> Entity {
    Entity {
        field,
        component: "sensor",
        name,
        device_class: if options.is_empty() { None } else { Some("enum") },
        state_class: None,
        unit: Unit::None,
        icon: Some(icon),
        options,
        precision: None,
        diagnostic: false,
    }
}

/// A number without a Home Assistant device class (heading, phases).
const fn number(field: Field, name: &'static str, icon: &'static str, unit: Unit) -> Entity {
    Entity { device_class: None, icon: Some(icon), ..sensor(field, name, "", unit) }
}

/// A binary sensor without a device class.
const fn flag(field: Field, name: &'static str, icon: &'static str) -> Entity {
    Entity { device_class: None, icon: Some(icon), ..binary(field, name, "") }
}

const fn binary(field: Field, name: &'static str, device_class: &'static str) -> Entity {
    Entity {
        field,
        component: "binary_sensor",
        name,
        device_class: Some(device_class),
        state_class: None,
        unit: Unit::None,
        icon: None,
        options: &[],
        precision: None,
        diagnostic: false,
    }
}

const TIRE: &str = "mdi:car-tire-alert";

/// Every value topic but the position ones, which the device tracker covers.
const ENTITIES: &[Entity] = &[
    text(Field::State, "State", "mdi:car", &STATES),
    binary(Field::Driving, "Driving", "moving"),
    binary(Field::Charging, "Charging", "battery_charging"),
    text(Field::Place, "Place", "mdi:map-marker", &[]),
    sensor(Field::Soc, "Battery", "battery", Unit::Percent).digits(0),
    sensor(Field::Range, "Range", "distance", Unit::Distance).digits(0).icon("mdi:map-marker-distance"),
    sensor(Field::Speed, "Speed", "speed", Unit::Speed).digits(0),
    sensor(Field::Power, "Power", "power", Unit::Power).digits(1),
    sensor(Field::ChargePower, "Charge power", "power", Unit::Power).digits(1),
    text(Field::ChargeKind, "Charger type", "mdi:ev-plug-type2", &["ac", "dc"]),
    sensor(Field::EnergyRemaining, "Energy remaining", "energy_storage", Unit::Energy).digits(1),
    sensor(Field::BatteryTemp, "Battery temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::BatteryInletTemp, "Battery inlet temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::PowertrainInletTemp, "Powertrain inlet temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::RearMotorTemp, "Rear motor temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::FrontMotorTemp, "Front motor temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::OutsideTemp, "Outside temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::InsideTemp, "Inside temperature", "temperature", Unit::Temperature).digits(1),
    sensor(Field::TireFrontLeft, "Tire pressure front left", "pressure", Unit::Pressure).icon(TIRE),
    sensor(Field::TireFrontRight, "Tire pressure front right", "pressure", Unit::Pressure).icon(TIRE),
    sensor(Field::TireRearLeft, "Tire pressure rear left", "pressure", Unit::Pressure).icon(TIRE),
    sensor(Field::TireRearRight, "Tire pressure rear right", "pressure", Unit::Pressure).icon(TIRE),
    Entity { state_class: Some("total_increasing"), ..sensor(Field::Odometer, "Odometer", "distance", Unit::Distance) }
        .digits(0)
        .icon("mdi:counter"),
    text(Field::Gear, "Gear", "mdi:car-shift-pattern", &["P", "R", "N", "D"]),
    Entity { diagnostic: true, ..sensor(Field::LvVoltage, "12 V battery", "voltage", Unit::Volt) }.digits(1),
    Entity { diagnostic: true, ..text(Field::Paint, "Paint", "mdi:palette", &[]) },
    Entity { diagnostic: true, ..text(Field::Wheels, "Wheels", "mdi:tire", &[]) },
    Entity { diagnostic: true, ..text(Field::Spoiler, "Spoiler", "mdi:car-sports", &[]) },
    Entity { diagnostic: true, ..text(Field::Roof, "Roof", "mdi:car-select", &[]) },
    number(Field::Heading, "Heading", "mdi:compass", Unit::Degree).digits(0),
    sensor(Field::Elevation, "Elevation", "distance", Unit::Elevation).digits(0),
    flag(Field::SentryMode, "Sentry mode", "mdi:cctv"),
    Entity { diagnostic: true, ..flag(Field::ServiceMode, "Service mode", "mdi:wrench") },
    Entity { diagnostic: true, ..flag(Field::ServiceModePlus, "Service Mode Plus", "mdi:laptop") },
    text(Field::DisplayMode, "Display mode", "mdi:monitor", &DISPLAY_MODES),
    binary(Field::DoorsOpen, "Doors", "door"),
    binary(Field::DoorFrontLeft, "Door front left", "door"),
    binary(Field::DoorFrontRight, "Door front right", "door"),
    binary(Field::DoorRearLeft, "Door rear left", "door"),
    binary(Field::DoorRearRight, "Door rear right", "door"),
    binary(Field::TrunkOpen, "Trunk", "opening"),
    binary(Field::FrunkOpen, "Frunk", "opening"),
    binary(Field::UserPresent, "User present", "occupancy"),
    flag(Field::ClimateOn, "Climate", "mdi:fan"),
    flag(Field::PreconditioningCabin, "Preconditioning cabin", "mdi:car-defrost-front"),
    flag(Field::PreconditioningBattery, "Preconditioning battery", "mdi:battery-heart-variant"),
    sensor(Field::RangeIdeal, "Ideal range", "distance", Unit::Distance).digits(0).icon("mdi:map-marker-distance"),
    sensor(Field::RangeEstimated, "Estimated range", "distance", Unit::Distance)
        .digits(0)
        .icon("mdi:map-marker-distance"),
    sensor(Field::SocUsable, "Usable battery", "battery", Unit::Percent).digits(0),
    binary(Field::PluggedIn, "Plugged in", "plug"),
    text(Field::ChargeStatus, "Charge status", "mdi:ev-station", &CHARGE_STATUSES),
    Entity {
        state_class: Some("total_increasing"),
        ..sensor(Field::ChargeEnergyAdded, "Energy charged (lifetime)", "energy", Unit::Energy)
    }
    .digits(1),
    Entity {
        icon: Some("mdi:battery-lock"),
        device_class: None,
        ..sensor(Field::ChargeLimit, "Charge limit", "", Unit::Percent)
    }
    .digits(0),
    binary(Field::ChargePortOpen, "Charge port", "opening"),
    sensor(Field::ChargerCurrent, "Charger current", "current", Unit::Amp).digits(1),
    sensor(Field::ChargerVoltage, "Charger voltage", "voltage", Unit::Volt).digits(0),
    number(Field::ChargerPhases, "Charger phases", "mdi:sine-wave", Unit::None),
    sensor(Field::ChargeCurrentRequest, "Charge current requested", "current", Unit::Amp).digits(1),
    sensor(Field::ChargeCurrentLimit, "Charge current limit", "current", Unit::Amp).digits(1),
    sensor(Field::TimeToFull, "Time to full", "duration", Unit::Minutes).digits(0),
    binary(Field::TireLow, "Tire pressure low", "problem"),
    sensor(Field::EnergyAtDestination, "Energy at destination", "energy_storage", Unit::Energy).digits(1),
    flag(Field::Navigating, "Navigating", "mdi:navigation"),
    binary(Field::Installing, "Software installing", "update"),
    Entity { diagnostic: true, ..text(Field::Version, "Software version", "mdi:package-variant", &[]) },
    binary(Field::UpdateAvailable, "Software update", "update"),
    Entity { diagnostic: true, ..text(Field::UpdateVersion, "Update version", "mdi:package-up", &[]) },
    number(Field::UpdateDownload, "Update downloaded", "mdi:download", Unit::Percent).digits(0),
    binary(Field::Locked, "Lock", "lock"),
    binary(Field::WindowsOpen, "Windows", "window"),
    binary(Field::WindowDriverFront, "Window driver front", "window"),
    binary(Field::WindowPassengerFront, "Window passenger front", "window"),
    binary(Field::WindowDriverRear, "Window driver rear", "window"),
    binary(Field::WindowPassengerRear, "Window passenger rear", "window"),
    text(Field::SunroofState, "Sunroof", "mdi:car-select", &[]),
    number(Field::SunroofOpen, "Sunroof open", "mdi:car-select", Unit::Percent).digits(0),
    Entity {
        device_class: Some("timestamp"),
        state_class: None,
        ..sensor(Field::ScheduledChargeStart, "Scheduled charge start", "timestamp", Unit::None)
    },
    Entity {
        device_class: Some("timestamp"),
        state_class: None,
        ..sensor(Field::ScheduledDeparture, "Scheduled departure", "timestamp", Unit::None)
    },
    text(Field::RouteDestination, "Route destination", "mdi:map-marker-path", &[]),
    sensor(Field::RouteDistance, "Route distance", "distance", Unit::Distance).digits(0),
    sensor(Field::RouteMinutes, "Route time left", "duration", Unit::Minutes).digits(0),
    sensor(Field::RouteTrafficDelay, "Route traffic delay", "duration", Unit::Minutes).digits(0),
    flag(Field::ParkingBrake, "Parking brake", "mdi:car-brake-parking"),
    flag(Field::BatteryHeating, "Battery heating", "mdi:heat-wave"),
    sensor(Field::EnergyToCharge, "Energy to finish charging", "energy_storage", Unit::Energy).digits(1),
    Entity { diagnostic: true, ..sensor(Field::BatteryCapacity, "Battery capacity", "energy_storage", Unit::Energy) }
        .digits(1),
    Entity {
        diagnostic: true,
        ..sensor(Field::TirePressureFrontRecommended, "Recommended front tire pressure", "pressure", Unit::Pressure)
    },
    Entity {
        diagnostic: true,
        ..sensor(Field::TirePressureRearRecommended, "Recommended rear tire pressure", "pressure", Unit::Pressure)
    },
    sensor(Field::SpeedLimit, "Speed limit", "speed", Unit::Speed).digits(0),
    Entity {
        device_class: Some("timestamp"),
        state_class: None,
        ..sensor(Field::Since, "State since", "timestamp", Unit::None)
    }
    .icon("mdi:clock-start"),
    Entity { diagnostic: true, ..text(Field::Trim, "Trim", "mdi:car-info", &[]) },
    Entity { diagnostic: true, ..flag(Field::Healthy, "Data healthy", "mdi:heart-pulse") },
    flag(Field::InPark, "In park", "mdi:alpha-p-box"),
    Entity {
        device_class: Some("timestamp"),
        state_class: None,
        diagnostic: true,
        ..sensor(Field::Updated, "Last data", "timestamp", Unit::None)
    },
];

/// Whether a value of this field that stops being known gets Home Assistant's `None` first: every sensor and binary
/// sensor. Home Assistant's MQTT sensor checks for `None` before anything else, so a number, text, enum or timestamp
/// sensor turns unknown with it; the empty message alone would be ignored by a number, refused by an enum (not one of
/// its options) and logged as invalid by a timestamp, and the entity would keep its last value. Not the place: its
/// empty text is a value (at no saved place), not an unknown one. The position topics only feed the tracker's
/// attributes: those get only the empty retained message.
///
/// The empty retained message that follows the `None` reaches Home Assistant too: a plain text sensor would take it
/// as its state (an empty one, not unknown), so every sensor that is not a number reads it through
/// [`EMPTY_IS_UNKNOWN`] ([`empty_is_unknown`]).
pub(crate) fn takes_none(field: Field) -> bool {
    field != Field::Place
        && ENTITIES.iter().any(|e| e.field == field && matches!(e.component, "sensor" | "binary_sensor"))
}

/// The value template of a sensor whose empty message is unknown: Home Assistant compares what it renders with its
/// `None` (`PAYLOAD_NONE`), so the empty message turns the sensor unknown instead of an empty state; any other text
/// is the state as sent (Home Assistant trims what a template renders, so only spaces at either end are dropped).
pub(crate) const EMPTY_IS_UNKNOWN: &str = "{{ value if value != '' else 'None' }}";

/// Whether `e` reads its state through [`EMPTY_IS_UNKNOWN`]: every sensor that is not a number (a text, an enum or a
/// timestamp: no state class), but the place, whose empty text is a value of its own. A number ignores the empty
/// message already, and a binary sensor never takes one as on or off.
fn empty_is_unknown(e: &Entity) -> bool {
    e.component == "sensor" && e.state_class.is_none() && e.field != Field::Place
}

fn unit_text(layout: &Layout, unit: Unit) -> Option<&'static str> {
    let u = &layout.units;
    match unit {
        Unit::None => None,
        Unit::Percent => Some("%"),
        Unit::Distance => Some(u.distance_unit()),
        Unit::Speed => Some(u.speed_unit()),
        Unit::Power => Some("kW"),
        Unit::Energy => Some("kWh"),
        Unit::Temperature => Some(u.temperature_unit()),
        Unit::Pressure => Some(u.pressure_unit()),
        Unit::Volt => Some("V"),
        Unit::Amp => Some("A"),
        Unit::Degree => Some("°"),
        Unit::Elevation => Some(u.elevation_unit()),
        Unit::Minutes => Some("min"),
    }
}

/// The decimals Home Assistant shows: a pressure's follow its unit (2.85 bar, 41.3 psi), as the value does.
fn precision(layout: &Layout, e: &Entity) -> Option<u8> {
    match e.unit {
        Unit::Pressure => u8::try_from(layout.units.pressure_decimals()).ok(),
        _ => e.precision,
    }
}

/// The entity id a new entity gets, e.g. `sensor.sentry_mate_c7_soc`. Home Assistant takes only lowercase letters,
/// digits and single underscores, none at either end, so the rest of the node id is folded into one underscore.
fn entity_id(component: &str, node: &str, object: &str) -> String {
    let mut id = String::with_capacity(node.len() + object.len() + 1);
    for c in node.chars().chain(['_']).chain(object.chars()) {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('_') {
            id.push('_');
        }
    }
    while id.ends_with('_') {
        id.pop();
    }
    format!("{component}.{id}")
}

/// What every entity of a car shares: its device, availability (the connection's status topic) and origin.
fn base(
    layout: &Layout,
    car: CarId,
    info: &crate::CarInfo,
    component: &str,
    name: &str,
    object: &str,
) -> Map<String, Value> {
    let t = &layout.topics;
    let node = t.node_id(car);
    let mut device = Map::new();
    device.insert("identifiers".into(), json!([node]));
    let car_name =
        if info.name.trim().is_empty() { format!("Car {car}") } else { clip(&info.name, MAX_NAME).to_string() };
    device.insert("name".into(), car_name.into());
    device.insert("manufacturer".into(), "Tesla".into());
    if let Some(m) = &info.model {
        device.insert("model".into(), clip(m, MAX_NAME).into());
    }
    // Home Assistant's "Visit" on the device page: the car's overview (the page `car`, `/cars/c<n>`)
    if let Some(url) = &layout.device_url {
        device.insert("configuration_url".into(), format!("{url}/cars/c{car}").into());
    }
    let mut o = Map::new();
    o.insert("name".into(), name.into());
    o.insert("unique_id".into(), format!("{node}_{object}").into());
    o.insert("default_entity_id".into(), entity_id(component, &node, object).into());
    o.insert("availability_topic".into(), t.status().into());
    o.insert("payload_available".into(), "online".into());
    o.insert("payload_not_available".into(), "offline".into());
    o.insert("qos".into(), 1.into());
    o.insert("device".into(), Value::Object(device));
    o.insert("origin".into(), json!({"name": "Sentry Mate", "sw_version": env!("CARGO_PKG_VERSION")}));
    o
}

/// The config messages of a car's entities (retained). With location publishing off the device tracker's config is
/// sent empty, which removes a tracker made while it was on.
pub fn configs(layout: &Layout, car: CarId, info: &crate::CarInfo) -> Vec<Message> {
    let t = &layout.topics;
    let mut out = Vec::with_capacity(ENTITIES.len() + 2);
    for e in ENTITIES {
        let key = e.field.key();
        let mut o = base(layout, car, info, e.component, e.name, key);
        o.insert("state_topic".into(), t.field(car, key).into());
        if let Some(c) = e.device_class {
            o.insert("device_class".into(), c.into());
        }
        if let Some(c) = e.state_class {
            o.insert("state_class".into(), c.into());
        }
        if let Some(u) = unit_text(layout, e.unit) {
            o.insert("unit_of_measurement".into(), u.into());
        }
        if let Some(p) = precision(layout, e) {
            o.insert("suggested_display_precision".into(), p.into());
        }
        if let Some(i) = e.icon {
            o.insert("icon".into(), i.into());
        }
        if !e.options.is_empty() {
            o.insert("options".into(), json!(e.options));
        }
        if empty_is_unknown(e) {
            o.insert("value_template".into(), EMPTY_IS_UNKNOWN.into());
        }
        if e.component == "binary_sensor" {
            // Home Assistant's lock class is on when unlocked: the `locked` topic's true is its off
            let (on, off) = if e.field == Field::Locked { ("false", "true") } else { ("true", "false") };
            o.insert("payload_on".into(), on.into());
            o.insert("payload_off".into(), off.into());
        }
        if e.diagnostic {
            o.insert("entity_category".into(), "diagnostic".into());
        }
        out.push(Message {
            topic: t.discovery(e.component, car, key),
            payload: Value::Object(o).to_string(),
            retain: true,
            car: Some(car),
        });
    }
    let tracker = t.discovery("device_tracker", car, Field::Location.key());
    let payload = if layout.location {
        let mut o = base(layout, car, info, "device_tracker", "Location", Field::Location.key());
        o.insert("json_attributes_topic".into(), t.field(car, Field::Location.key()).into());
        o.insert("source_type".into(), "gps".into());
        Value::Object(o).to_string()
    } else {
        String::new()
    };
    out.push(Message { topic: tracker, payload, retain: true, car: Some(car) });
    let mut o = base(layout, car, info, "event", "Events", "event");
    o.insert("state_topic".into(), t.event(car).into());
    o.insert("event_types".into(), json!(Event::TYPES));
    o.insert("icon".into(), "mdi:car-clock".into());
    out.push(Message {
        topic: t.discovery("event", car, "event"),
        payload: Value::Object(o).to_string(),
        retain: true,
        car: Some(car),
    });
    out
}

/// Empty retained configs for every entity of a car: Home Assistant removes the device.
pub fn removals(layout: &Layout, car: CarId) -> Vec<Message> {
    let t = &layout.topics;
    ENTITIES
        .iter()
        .map(|e| t.discovery(e.component, car, e.field.key()))
        .chain([t.discovery("device_tracker", car, Field::Location.key()), t.discovery("event", car, "event")])
        .map(|topic| Message { topic, payload: String::new(), retain: true, car: Some(car) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CarInfo;
    use crate::settings::{DistanceUnit, PressureUnit, TemperatureUnit, Units};
    use crate::topics::Topics;
    use std::collections::HashSet;

    fn layout(location: bool, units: Units) -> Layout {
        Layout {
            topics: Topics::new("sentry-mate", "homeassistant"),
            units,
            location,
            discovery: true,
            device_url: None,
        }
    }

    fn info() -> CarInfo {
        CarInfo { name: "Model Y".into(), model: Some("Model Y 2022".into()) }
    }

    fn find<'a>(msgs: &'a [Message], topic: &str) -> &'a Message {
        msgs.iter().find(|m| m.topic == topic).unwrap_or_else(|| panic!("no {topic}"))
    }

    fn json_of(m: &Message) -> Value {
        serde_json::from_str(&m.payload).unwrap()
    }

    #[test]
    fn battery_sensor() {
        let msgs = configs(&layout(false, Units::default()), 7, &info());
        assert!(msgs.iter().all(|m| m.retain && m.topic.starts_with("homeassistant/")));
        let soc = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/soc/config"));
        assert_eq!(
            soc,
            json!({
                "name": "Battery",
                "unique_id": "sentry-mate_c7_soc",
                "default_entity_id": "sensor.sentry_mate_c7_soc",
                "state_topic": "sentry-mate/cars/c7/soc",
                "availability_topic": "sentry-mate/status",
                "payload_available": "online",
                "payload_not_available": "offline",
                "qos": 1,
                "device_class": "battery",
                "state_class": "measurement",
                "unit_of_measurement": "%",
                "suggested_display_precision": 0,
                "device": {
                    "identifiers": ["sentry-mate_c7"],
                    "name": "Model Y",
                    "manufacturer": "Tesla",
                    "model": "Model Y 2022"
                },
                "origin": {"name": "Sentry Mate", "sw_version": env!("CARGO_PKG_VERSION")}
            })
        );
    }

    #[test]
    fn none_for_every_sensor_home_assistant_reads_it_on() {
        // numbers (with a device class or without, with a unit or only a state class) and binary sensors
        for f in [Field::Soc, Field::EnergyAtDestination, Field::Heading, Field::ChargerPhases, Field::TimeToFull] {
            assert!(takes_none(f), "{f:?}");
        }
        for f in [Field::Locked, Field::Driving, Field::SentryMode, Field::TireLow] {
            assert!(takes_none(f), "{f:?}");
        }
        for f in [
            Field::ParkingBrake,
            Field::BatteryHeating,
            Field::EnergyToCharge,
            Field::BatteryCapacity,
            Field::TirePressureFrontRecommended,
            Field::TirePressureRearRecommended,
            Field::SpeedLimit,
        ] {
            assert!(takes_none(f), "{f:?}");
        }
        // text, enum and timestamp sensors too: Home Assistant reads `None` first on every sensor (an enum would
        // refuse the empty message and keep its last option)
        for f in [Field::RouteDestination, Field::Version, Field::SunroofState, Field::Trim] {
            assert!(takes_none(f), "{f:?}");
        }
        for f in [Field::ChargeKind, Field::ChargeStatus, Field::Gear, Field::DisplayMode, Field::State] {
            assert!(takes_none(f), "{f:?}");
        }
        for f in [Field::ScheduledChargeStart, Field::ScheduledDeparture, Field::Since, Field::Updated] {
            assert!(takes_none(f), "{f:?}");
        }
        // not the place (empty is a value there), nor the position topics (no entity of their own, or the tracker's)
        for f in [Field::Place, Field::Latitude, Field::Longitude, Field::Location] {
            assert!(!takes_none(f), "{f:?}");
        }
    }

    /// A value that stops being known is sent as `None` and then as the empty retained message
    /// (`worker::changed`). Home Assistant's plain text sensor takes the empty one as its state, so every sensor that
    /// is not a number reads its state through a template that makes the empty message `None` (unknown), as it does
    /// a retained empty message after Home Assistant restarts; any other text passes as it is. Not the place, nor the
    /// numbers (which ignore the empty message) and binary sensors.
    #[test]
    fn the_empty_message_is_unknown_on_every_sensor_but_numbers_and_the_place() {
        let msgs = configs(&layout(true, Units::default()), 7, &info());
        let template = |component: &str, key: &str| {
            json_of(find(&msgs, &format!("homeassistant/{component}/sentry-mate_c7/{key}/config")))
                .get("value_template")
                .map(|t| t.as_str().unwrap().to_string())
        };
        let want = Some("{{ value if value != '' else 'None' }}".to_string());
        // text sensors (the live check: the route's destination went empty, not unknown), enums and timestamps
        for key in ["route_destination", "version", "update_version", "paint", "trim", "sunroof_state"] {
            assert_eq!(template("sensor", key), want, "{key}");
        }
        for key in ["state", "charge_kind", "gear", "charge_status", "display_mode"] {
            assert_eq!(template("sensor", key), want, "{key}");
        }
        for key in ["since", "updated", "scheduled_charge_start", "scheduled_departure"] {
            assert_eq!(template("sensor", key), want, "{key}");
        }
        assert_eq!(template("sensor", "place"), None, "an empty place is a value: at no saved place");
        for key in ["soc", "heading", "charger_current", "time_to_full"] {
            assert_eq!(template("sensor", key), None, "{key}");
        }
        for key in ["locked", "driving"] {
            assert_eq!(template("binary_sensor", key), None, "{key}");
        }
        // every entity that has the template is a sensor that takes `None` first, with no unit or state class
        for e in ENTITIES {
            let has = template(e.component, e.field.key()).is_some();
            assert_eq!(has, empty_is_unknown(e), "{:?}", e.field);
            if has {
                assert!(takes_none(e.field), "{:?}", e.field);
                assert!(e.state_class.is_none() && matches!(e.unit, Unit::None), "{:?}", e.field);
            }
        }
    }

    #[test]
    fn kinds_of_entities() {
        let msgs = configs(&layout(false, Units::default()), 7, &info());
        let driving = json_of(find(&msgs, "homeassistant/binary_sensor/sentry-mate_c7/driving/config"));
        assert_eq!((driving["payload_on"].as_str(), driving["payload_off"].as_str()), (Some("true"), Some("false")));
        assert_eq!(driving["device_class"], "moving");
        let state = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/state/config"));
        assert_eq!(state["device_class"], "enum");
        assert_eq!(state["options"], json!(["driving", "charging", "online", "asleep", "unknown"]));
        let odo = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/odometer/config"));
        assert_eq!(
            (odo["state_class"].as_str(), odo["unit_of_measurement"].as_str()),
            (Some("total_increasing"), Some("km"))
        );
        let updated = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/updated/config"));
        assert_eq!(updated["device_class"], "timestamp");
        assert!(updated.get("state_class").is_none() && updated.get("unit_of_measurement").is_none());
        assert_eq!(updated["entity_category"], "diagnostic");
        let place = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/place/config"));
        assert!(place.get("device_class").is_none() && place.get("options").is_none());
        assert!(place.get("value_template").is_none(), "an empty place is a value: at no saved place");
        let event = json_of(find(&msgs, "homeassistant/event/sentry-mate_c7/event/config"));
        assert_eq!(event["state_topic"], "sentry-mate/cars/c7/event");
        // (every type the publisher sends: Home Assistant drops an event of a type it was not told of)
        let types = [
            "drive_started",
            "drive_ended",
            "charge_started",
            "charge_ended",
            "software_changed",
            "user_present",
            "update_offered",
            "update_gone",
        ];
        assert_eq!(event["event_types"], json!(types));
    }

    #[test]
    fn tracker_only_with_location() {
        let off = configs(&layout(false, Units::default()), 7, &info());
        let tracker = "homeassistant/device_tracker/sentry-mate_c7/location/config";
        assert_eq!(find(&off, tracker).payload, "", "location off: any old tracker is removed");
        let on = configs(&layout(true, Units::default()), 7, &info());
        let t = json_of(find(&on, tracker));
        assert_eq!(t["json_attributes_topic"], "sentry-mate/cars/c7/location");
        assert_eq!(t["source_type"], "gps");
        assert!(off.iter().chain(&on).all(|m| !m.topic.contains("/latitude/") && !m.topic.contains("/longitude/")));
    }

    #[test]
    fn units_follow_settings() {
        let us = Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi };
        let msgs = configs(&layout(false, us), 7, &info());
        let unit = |key: &str| {
            msgs.iter()
                .find(|m| m.topic.ends_with(&format!("/{key}/config")))
                .map(|m| json_of(m)["unit_of_measurement"].as_str().map(String::from))
                .unwrap()
        };
        assert_eq!(unit("range").as_deref(), Some("mi"));
        assert_eq!(unit("speed").as_deref(), Some("mph"));
        assert_eq!(unit("outside_temp").as_deref(), Some("°F"));
        assert_eq!(unit("tire_pressure_rr").as_deref(), Some("psi"));
        assert_eq!(unit("power").as_deref(), Some("kW"));
        assert_eq!(unit("soc").as_deref(), Some("%"));
    }

    #[test]
    fn ids_unique_across_cars_and_fields() {
        let l = layout(true, Units::default());
        let mut ids = HashSet::new();
        let mut topics = HashSet::new();
        for car in [1, 2, 10, 4_000_000_000] {
            for m in configs(&l, car, &info()) {
                assert!(topics.insert(m.topic.clone()), "{}", m.topic);
                let v = json_of(&m);
                assert!(ids.insert(v["unique_id"].as_str().unwrap().to_string()));
                assert_eq!(v["device"]["identifiers"][0], format!("sentry-mate_c{car}"));
            }
        }
        // every value topic but the positions has an entity
        let covered: HashSet<_> = ENTITIES.iter().map(|e| e.field).collect();
        assert!(Field::ALL.iter().all(|f| f.is_location() || covered.contains(f)));
    }

    /// How many configs a car has, and that every value topic is in `Field::ALL` at its own place.
    #[test]
    fn counts_per_car() {
        assert_eq!(Field::COUNT, 97);
        assert!(Field::ALL.iter().enumerate().all(|(i, f)| f.index() == i), "ALL is in the enum's order");
        // every value topic but the three position ones has an entity; with the tracker and the event, 96 configs
        assert_eq!(ENTITIES.len(), 94);
        for l in [layout(true, Units::default()), layout(false, Units::default())] {
            assert_eq!(configs(&l, 7, &info()).len(), 96);
            assert_eq!(removals(&l, 7).len(), 96);
            assert_eq!(crate::render::clear_messages(&l, 7).len(), Field::COUNT);
        }
    }

    /// The entities from the car's own messages added later: what each one is in Home Assistant.
    #[test]
    fn brake_heating_charge_capacity_pressures_and_limit() {
        let us = Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi };
        for (units, pressure, speed, tire) in [(Units::default(), "bar", "km/h", 2), (us, "psi", "mph", 1)] {
            let msgs = configs(&layout(false, units), 7, &info());
            let get = |component: &str, key: &str| {
                json_of(find(&msgs, &format!("homeassistant/{component}/sentry-mate_c7/{key}/config")))
            };
            let brake = get("binary_sensor", "parking_brake");
            assert_eq!(
                (brake["name"].as_str(), brake["icon"].as_str()),
                (Some("Parking brake"), Some("mdi:car-brake-parking"))
            );
            assert!(brake.get("device_class").is_none() && brake.get("entity_category").is_none());
            assert_eq!(brake["default_entity_id"], "binary_sensor.sentry_mate_c7_parking_brake");
            let heating = get("binary_sensor", "battery_heating");
            assert_eq!(
                (heating["name"].as_str(), heating["icon"].as_str()),
                (Some("Battery heating"), Some("mdi:heat-wave"))
            );
            assert!(heating.get("device_class").is_none());
            for (key, name, diagnostic) in [
                ("energy_to_charge", "Energy to finish charging", false),
                ("battery_capacity", "Battery capacity", true),
            ] {
                let e = get("sensor", key);
                assert_eq!(e["name"], name);
                assert_eq!(
                    (e["device_class"].as_str(), e["state_class"].as_str()),
                    (Some("energy_storage"), Some("measurement"))
                );
                assert_eq!(
                    (e["unit_of_measurement"].as_str(), e["suggested_display_precision"].as_u64()),
                    (Some("kWh"), Some(1))
                );
                assert_eq!(e.get("entity_category").is_some(), diagnostic, "{key}");
            }
            for (key, name) in [
                ("tire_pressure_front_recommended", "Recommended front tire pressure"),
                ("tire_pressure_rear_recommended", "Recommended rear tire pressure"),
            ] {
                let e = get("sensor", key);
                assert_eq!(e["name"], name);
                assert_eq!(
                    (e["device_class"].as_str(), e["state_class"].as_str()),
                    (Some("pressure"), Some("measurement"))
                );
                assert_eq!(e["unit_of_measurement"], pressure);
                assert_eq!(e["suggested_display_precision"], tire);
                assert_eq!(e["entity_category"], "diagnostic");
            }
            let limit = get("sensor", "speed_limit");
            assert_eq!((limit["name"].as_str(), limit["device_class"].as_str()), (Some("Speed limit"), Some("speed")));
            assert_eq!(
                (limit["unit_of_measurement"].as_str(), limit["suggested_display_precision"].as_u64()),
                (Some(speed), Some(0))
            );
            assert!(limit.get("entity_category").is_none());
        }
    }

    #[test]
    fn unnamed_car_and_removal() {
        let msgs = configs(&layout(false, Units::default()), 3, &CarInfo::default());
        let v = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c3/range/config"));
        assert_eq!(v["device"]["name"], "Car 3");
        assert!(v["device"].get("model").is_none());
        let gone = removals(&layout(false, Units::default()), 3);
        let made: HashSet<_> =
            configs(&layout(true, Units::default()), 3, &CarInfo::default()).into_iter().map(|m| m.topic).collect();
        assert_eq!(gone.len(), made.len());
        assert!(gone.iter().all(|m| m.payload.is_empty() && m.retain && made.contains(&m.topic)));
    }

    /// Home Assistant's own rule for an entity id: `<domain>.<object>`, lowercase letters, digits and underscores,
    /// no double underscore and none at either end of either part.
    fn valid_entity_id(id: &str) -> bool {
        let Some((domain, object)) = id.split_once('.') else { return false };
        let part = |p: &str, digits: bool| {
            !p.is_empty()
                && p.chars().all(|c| c.is_ascii_lowercase() || c == '_' || (digits && c.is_ascii_digit()))
                && !p.starts_with('_')
                && !p.ends_with('_')
                && !p.contains("__")
        };
        part(domain, false) && part(object, true)
    }

    /// The link on each config's device, or `None` when a config has none; every config of the car agrees.
    fn device_link(l: &Layout) -> Option<String> {
        let links: HashSet<Option<String>> = configs(l, 7, &info())
            .iter()
            .filter(|m| !m.payload.is_empty())
            .map(|m| json_of(m)["device"].get("configuration_url").map(|u| u.as_str().unwrap().to_string()))
            .collect();
        assert_eq!(links.len(), 1, "{links:?}");
        links.into_iter().next().unwrap()
    }

    #[test]
    fn device_links_to_the_car_overview() {
        let l = layout(true, Units::default());
        assert_eq!(device_link(&l), None, "no address: no link");
        assert_eq!(device_link(&l.clone().with_device_url(None)), None);
        // the car overview's route (`/cars/:car`), on the server's address only
        for url in ["https://sm.example", "https://sm.example/", " https://SM.example/old/path?x=1#y "] {
            assert_eq!(
                device_link(&l.clone().with_device_url(Some(url))).as_deref(),
                Some("https://sm.example/cars/c7"),
                "{url:?}"
            );
        }
        assert_eq!(
            device_link(&l.clone().with_device_url(Some("https://192.0.2.10:8443"))).as_deref(),
            Some("https://192.0.2.10:8443/cars/c7")
        );
        for (url, want) in [
            ("https://[2001:DB8::10]:8443/", "https://[2001:db8::10]:8443/cars/c7"),
            ("https://sm-1.example:08443", "https://sm-1.example:8443/cars/c7"),
            ("https://sm.example:65535", "https://sm.example:65535/cars/c7"),
        ] {
            assert_eq!(device_link(&l.clone().with_device_url(Some(url))).as_deref(), Some(want), "{url:?}");
        }
        // never a user name or password, never a plain or odd address
        for url in [
            "https://user:made-up@sm.example",
            "https://@sm.example",
            "http://sm.example",
            "sm.example",
            "https://",
            "https://sm .example",
            "",
            // Home Assistant refuses these as a device link, and with it the whole config: no link instead
            "https://sm.example:84x3",
            "https://sm.example:99999",
            "https://sm.example:0",
            "https://sm.example:",
            "https://:443",
            "https://sm..example",
            "https://[]:443",
            "https://[sm.example]",
            "https://[2001:db8::10]x",
            "https://sm.example:8443:1",
        ] {
            let linked = l.clone().with_device_url(Some(url));
            assert_eq!(device_link(&linked), None, "{url:?}");
            assert!(configs(&linked, 7, &info()).iter().all(|m| !m.payload.contains("made-up")), "{url:?}");
        }
        // an @ further on is not the host's: only the host is kept
        let at = l.clone().with_device_url(Some("https://sm.example/a@b"));
        assert_eq!(device_link(&at).as_deref(), Some("https://sm.example/cars/c7"));
        // each car links to its own overview
        let linked = l.with_device_url(Some("https://sm.example"));
        let soc = json_of(find(&configs(&linked, 1, &info()), "homeassistant/sensor/sentry-mate_c1/soc/config"));
        assert_eq!(soc["device"]["configuration_url"], "https://sm.example/cars/c1");
        assert!(removals(&linked, 1).iter().all(|m| m.payload.is_empty()), "a removal stays empty");
    }

    #[test]
    fn stable_entity_ids() {
        let msgs = configs(&layout(true, Units::default()), 1, &info());
        let id = |topic: &str| json_of(find(&msgs, topic))["default_entity_id"].as_str().map(String::from);
        assert_eq!(id("homeassistant/sensor/sentry-mate_c1/soc/config").as_deref(), Some("sensor.sentry_mate_c1_soc"));
        assert_eq!(
            id("homeassistant/binary_sensor/sentry-mate_c1/doors_open/config").as_deref(),
            Some("binary_sensor.sentry_mate_c1_doors_open")
        );
        assert_eq!(
            id("homeassistant/device_tracker/sentry-mate_c1/location/config").as_deref(),
            Some("device_tracker.sentry_mate_c1_location")
        );
        assert_eq!(
            id("homeassistant/event/sentry-mate_c1/event/config").as_deref(),
            Some("event.sentry_mate_c1_event")
        );
        for prefix in ["sentry-mate", "home/garage.cars", "-Odd--Prefix_", "Sentry Mate", "_"] {
            let l = Layout { topics: Topics::new(prefix, "homeassistant"), ..layout(true, Units::default()) };
            let mut ids = HashSet::new();
            for car in [1, 4_000_000_000] {
                for m in configs(&l, car, &info()) {
                    let v = json_of(&m);
                    let id = v["default_entity_id"].as_str().unwrap_or_else(|| panic!("{}: no entity id", m.topic));
                    assert!(valid_entity_id(id), "{prefix:?}: {id}");
                    // the id's domain is the component the config is sent as
                    assert_eq!(Some(id.split('.').next().unwrap()), m.topic.split('/').nth(1), "{id}");
                    assert!(ids.insert(id.to_string()), "{prefix:?}: {id} twice");
                    // the deprecated way of naming it is not sent
                    assert!(v.get("object_id").is_none());
                }
            }
        }
        assert_eq!(entity_id("sensor", "_Odd--Prefix__c1", "soc"), "sensor.odd_prefix_c1_soc");
    }

    /// What a renamed entity keeps: its unique id, so Home Assistant keeps the entity and its history.
    #[test]
    fn renames_keep_unique_ids() {
        let msgs = configs(&layout(false, Units::default()), 7, &info());
        let kind = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/charge_kind/config"));
        assert_eq!(
            (kind["name"].as_str(), kind["unique_id"].as_str()),
            (Some("Charger type"), Some("sentry-mate_c7_charge_kind"))
        );
        let display = json_of(find(&msgs, "homeassistant/sensor/sentry-mate_c7/display_mode/config"));
        assert_eq!(
            (display["name"].as_str(), display["unique_id"].as_str()),
            (Some("Display mode"), Some("sentry-mate_c7_display_mode"))
        );
    }

    #[test]
    fn precision_and_icons() {
        for (units, tire) in [
            (Units::default(), 2),
            (Units { pressure: PressureUnit::Psi, ..Units::default() }, 1),
            (Units { distance: DistanceUnit::Mi, temperature: TemperatureUnit::F, pressure: PressureUnit::Psi }, 1),
        ] {
            let msgs = configs(&layout(true, units), 7, &info());
            for m in &msgs {
                let v = json_of_or_empty(m);
                // a number with a unit always says how many decimals to show
                if v.get("unit_of_measurement").is_some() {
                    assert!(v["suggested_display_precision"].is_u64(), "{} has no precision", m.topic);
                }
            }
            let get = |key: &str| {
                let m = msgs.iter().find(|m| m.topic.ends_with(&format!("/{key}/config"))).unwrap();
                json_of(m)
            };
            assert_eq!(get("tire_pressure_fl")["suggested_display_precision"], tire);
            assert_eq!(get("tire_pressure_rr")["icon"], "mdi:car-tire-alert");
            assert_eq!(get("soc")["suggested_display_precision"], 0);
            assert_eq!(get("outside_temp")["suggested_display_precision"], 1);
            assert_eq!(get("odometer")["icon"], "mdi:counter");
            assert_eq!(get("range_estimated")["icon"], "mdi:map-marker-distance");
            assert_eq!(get("charger_phases")["icon"], "mdi:sine-wave");
            assert_eq!(get("since")["icon"], "mdi:clock-start");
            assert!(get("updated").get("suggested_display_precision").is_none());
        }
    }

    fn json_of_or_empty(m: &Message) -> Value {
        if m.payload.is_empty() { json!({}) } else { json_of(m) }
    }

    /// Home Assistant marks an enum sensor's state an error when it is not one of the options, so every word render
    /// can publish for one has to be listed.
    #[test]
    fn enum_options_cover_every_rendered_value() {
        use crate::render::field_payload;
        use model::{ChargeKind, Gear, State};
        // a new variant fails to build here, which brings it into the lists below
        let every_state = |s: State| match s {
            State::Online | State::Asleep | State::Unknown => (),
        };
        let every_gear = |g: Gear| match g {
            Gear::P | Gear::R | Gear::N | Gear::D => (),
        };
        let every_kind = |k: ChargeKind| match k {
            ChargeKind::Ac | ChargeKind::Dc => (),
        };
        let states = [None, Some(State::Online), Some(State::Asleep), Some(State::Unknown)];
        let gears = [None, Some(Gear::P), Some(Gear::R), Some(Gear::N), Some(Gear::D)];
        let kinds = [None, Some(ChargeKind::Ac), Some(ChargeKind::Dc)];
        states.iter().flatten().for_each(|s| every_state(*s));
        gears.iter().flatten().for_each(|g| every_gear(*g));
        kinds.iter().flatten().for_each(|k| every_kind(*k));
        let flags = [None, Some(false), Some(true)];
        let climates = [None, Some("dog"), Some("camp"), Some("off"), Some("other")];
        let statuses: Vec<Option<&str>> = [None, Some(""), Some("unplugged"), Some("Charging")]
            .into_iter()
            .chain(CHARGE_STATUSES.map(Some))
            .collect();

        let mut cars = Vec::new();
        for state in states {
            for driving in [false, true] {
                for charging in flags {
                    for gear in gears {
                        let mut n = crate::render::tests::parked(1);
                        (n.state, n.driving, n.sample.charging, n.sample.gear) = (state, driving, charging, gear);
                        cars.push(n);
                    }
                }
            }
        }
        for kind in kinds {
            let mut n = crate::render::tests::parked(1);
            n.sample.charge_kind = kind;
            cars.push(n);
        }
        for display in flags {
            for sentry in flags {
                for climate in climates {
                    let mut n = crate::render::tests::parked(1);
                    let x = &mut n.sample.extra;
                    (x.display_on, x.sentry_mode, x.keep_climate) = (display, sentry, climate.map(String::from));
                    cars.push(n);
                }
            }
        }
        for status in &statuses {
            let mut n = crate::render::tests::parked(1);
            n.sample.extra.charge_status = status.map(String::from);
            cars.push(n);
        }

        let l = layout(true, Units::default());
        let enums: Vec<&Entity> = ENTITIES.iter().filter(|e| !e.options.is_empty()).collect();
        let keys: HashSet<_> = enums.iter().map(|e| e.field.key()).collect();
        assert_eq!(keys, HashSet::from(["state", "charge_kind", "gear", "display_mode", "charge_status"]));
        for e in enums {
            assert_eq!(e.device_class, Some("enum"), "{}", e.field.key());
            let seen: HashSet<String> = cars.iter().filter_map(|n| field_payload(&l, e.field, n, None)).collect();
            let options: HashSet<String> = e.options.iter().map(|o| o.to_string()).collect();
            // nothing published outside the options, and no option that can never be published
            assert_eq!(seen, options, "{}", e.field.key());
        }
    }

    /// The link only ever reports: no entity Home Assistant could use to send something back.
    #[test]
    fn read_only_entities() {
        let msgs = configs(&layout(true, Units::default()), 7, &info());
        let read_only = ["sensor", "binary_sensor", "device_tracker", "event"];
        assert!(ENTITIES.iter().all(|e| read_only.contains(&e.component)));
        for m in msgs.iter().chain(&removals(&layout(true, Units::default()), 7)) {
            let component = m.topic.split('/').nth(1).unwrap();
            assert!(read_only.contains(&component), "{}", m.topic);
            assert!(!m.payload.contains("command_topic"), "{}", m.topic);
            if let Value::Object(o) = json_of_or_empty(m) {
                assert!(o.keys().all(|k| !k.contains("command")), "{}", m.topic);
            }
        }
    }
}
