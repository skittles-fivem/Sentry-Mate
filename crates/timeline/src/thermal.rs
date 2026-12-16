//! The thermal system's readings (pumps, flows, valves, refrigerant): where each is in a Model 3/Y's frames, in
//! a table of its own.
//!
//! The table is apart from the DBC sets on purpose: a car's history carries a digest of those (`derived_version` in
//! the engine), so a line added to one would rebuild every car's history. These readings are in no history: only the
//! newest of each is kept, with its time ([`model::Thermal`]), in the car's Now and in the live view. The legacy S/X
//! set has none.
//!
//! **A reading whose place becomes known** is a name in [`THERMAL_NAMES`] and one line in [`LAYOUTS`]: the logs, the
//! live stream, the messages asked of the CAN Bridge and the API follow.

use std::collections::BTreeMap;

/// Every reading the API names, in its order. One without a line in [`LAYOUTS`] is null for every car.
pub const THERMAL_NAMES: &[&str] = &[
    "powertrain_pump_rpm",
    "battery_pump_rpm",
    "powertrain_flow_lpm",
    "battery_flow_lpm",
    "powertrain_inlet_c",
    "battery_inlet_c",
    "outside_c",
    "dcdc_c",
    "charger_c",
    "infotainment_c",
    "battery_max_c",
    "battery_min_c",
    "rear_inverter_c",
    "front_inverter_c",
    "suction_kpa",
    "discharge_kpa",
    "liquid_kpa",
    "suction_c",
    "discharge_c",
    "liquid_c",
    "compressor_on",
    "compressor_rpm",
    "chiller_pct",
    "recirc_pct",
    "lcc_pct",
    "cabin_left_pct",
    "cabin_right_pct",
    "evaporator_pct",
    "octovalve_deg",
    "heat_pump_mode",
    "fan_rpm",
    "autopilot_c",
    "lcc_solenoid",
];

/// How long a reading of the live stream is the car's current one after it was last sent (ms). The bridge sends each
/// message and page at least once a second, and the slowest page here (0x381's) comes about once a second on the car's
/// bus, the others about twice: five seconds bridge a few missed ones, and a message that stopped (the drive units
/// asleep) is gone soon after. A reading the car sends more seldom has its own ([`Layout::hold_ms`]).
pub const THERMAL_HOLD_MS: u64 = 5_000;

/// What a reading's number says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThermalKind {
    Number,
    /// On while the raw value is above 0.
    Flag,
    /// On (or open) at the first raw value, off at the second; any other is no reading.
    Switch(u32, u32),
    /// One of these words by the raw value; any other raw value is no reading.
    Word(&'static [(u32, &'static str)]),
}

/// Where a reading is: `len` bits from `start` (little-endian, as a DBC's `start|len@1`), on the page whose byte 0
/// under `page.0` is `page.1`.
#[derive(Debug, Clone, Copy)]
struct Layout {
    name: &'static str,
    id: u32,
    /// The DBC's name of the bus its message is on: the same number is another message on another bus.
    bus: &'static str,
    page: (u8, u8),
    start: u32,
    len: u32,
    signed: bool,
    scale: f64,
    offset: f64,
    /// A value outside these is no reading.
    min: f64,
    max: f64,
    /// Cut down to a whole number of these (0: as it is), as the car's screen shows it.
    step: f64,
    kind: ThermalKind,
    /// A raw value the car sends in the first frames after a wake before it has measured: believed only once it is
    /// repeated ([`WAKE_FRAMES`]).
    wake_raw: Option<i64>,
    hold_ms: u64,
}

/// So many frames in a row with [`Layout::wake_raw`] may be the wake's default.
const WAKE_FRAMES: u8 = 2;

const NO_PAGE: (u8, u8) = (0, 0);

const fn at(name: &'static str, id: u32, page: (u8, u8), start: u32, len: u32, scale: f64) -> Layout {
    Layout {
        name,
        id,
        bus: "VehicleBus",
        page,
        start,
        len,
        signed: false,
        scale,
        offset: 0.0,
        min: 0.0,
        max: f64::MAX,
        step: 0.0,
        kind: ThermalKind::Number,
        wake_raw: None,
        hold_ms: THERMAL_HOLD_MS,
    }
}

impl Layout {
    const fn signed(self) -> Layout {
        Layout { signed: true, ..self }
    }
    /// A temperature: `offset` °C, and what a sensor of the car can read (-40 itself is the raw 0 of an empty frame).
    const fn temp(self, offset: f64) -> Layout {
        Layout { offset, min: -39.95, max: 200.0, ..self }
    }
    const fn chassis_bus(self) -> Layout {
        Layout { bus: "ChassisBus", ..self }
    }
    const fn hold(self, hold_ms: u64) -> Layout {
        Layout { hold_ms, ..self }
    }
    const fn max(self, max: f64) -> Layout {
        Layout { max, ..self }
    }
    const fn step(self, step: f64) -> Layout {
        Layout { step, ..self }
    }
    const fn kind(self, kind: ThermalKind) -> Layout {
        Layout { kind, ..self }
    }
    const fn wake(self, raw: i64) -> Layout {
        Layout { wake_raw: Some(raw), ..self }
    }
}

/// The heat pump's modes whose meaning is known.
const HEAT_PUMP_MODES: &[(u32, &str)] =
    &[(0, "off"), (1, "battery_heat"), (2, "cabin_heat"), (3, "cabin_battery_heat"), (10, "cabin_heat_from_coolant")];

/// Every reading whose place is known. Pressures are absolute, in kPa.
const LAYOUTS: &[Layout] = &[
    at("powertrain_pump_rpm", 0x2BF, (0x07, 2), 48, 8, 30.0),
    at("battery_pump_rpm", 0x2BF, (0x07, 5), 56, 8, 30.0),
    at("powertrain_flow_lpm", 0x241, NO_PAGE, 22, 9, 0.1),
    at("battery_flow_lpm", 0x241, NO_PAGE, 0, 9, 0.1),
    at("powertrain_inlet_c", 0x321, NO_PAGE, 10, 11, 0.125).temp(-40.0),
    at("battery_inlet_c", 0x321, NO_PAGE, 0, 10, 0.125).temp(-40.0).max(85.0),
    at("outside_c", 0x321, NO_PAGE, 40, 8, 0.5).temp(-40.0),
    at("dcdc_c", 0x2A4, NO_PAGE, 33, 11, 0.1).signed().temp(40.0),
    at("charger_c", 0x2A4, NO_PAGE, 0, 11, 0.1).signed().temp(40.0),
    at("infotainment_c", 0x353, NO_PAGE, 56, 8, 1.0).signed().temp(40.0),
    at("battery_max_c", 0x332, (0x03, 0), 16, 8, 0.5).temp(-40.0),
    at("battery_min_c", 0x332, (0x03, 0), 24, 8, 0.5).temp(-40.0),
    at("rear_inverter_c", 0x315, (0xFF, 1), 16, 8, 1.0).temp(-40.0).wake(40),
    at("front_inverter_c", 0x376, (0xFF, 1), 16, 8, 1.0).temp(-40.0).wake(40),
    at("suction_kpa", 0x2E1, (0x07, 2), 32, 8, 12.5),
    at("discharge_kpa", 0x2E1, (0x07, 2), 40, 9, 7.8125),
    at("liquid_kpa", 0x2BF, (0x07, 1), 49, 9, 7.8125),
    at("suction_c", 0x381, (0x1F, 1), 25, 8, 0.5).temp(-40.0),
    at("discharge_c", 0x381, (0x1F, 21), 16, 11, 0.125).temp(-40.0),
    at("liquid_c", 0x381, (0x1F, 14), 45, 11, 0.125).temp(-40.0),
    // tenths of a percent of 11000 rpm
    at("compressor_on", 0x2A1, NO_PAGE, 0, 16, 1.0).max(1000.0).kind(ThermalKind::Flag),
    at("compressor_rpm", 0x2A1, NO_PAGE, 0, 16, 11.0).max(11_000.0).step(10.0),
    at("chiller_pct", 0x2BF, (0x0F, 6), 8, 8, 0.5).max(100.0),
    at("evaporator_pct", 0x2BF, (0x0F, 6), 16, 8, 0.5).max(100.0),
    at("recirc_pct", 0x2BF, (0x0F, 6), 24, 8, 0.5).max(100.0),
    at("lcc_pct", 0x2BF, (0x0F, 6), 32, 8, 0.5).max(100.0),
    at("cabin_left_pct", 0x2BF, (0x0F, 6), 40, 8, 0.5).max(100.0),
    at("cabin_right_pct", 0x2BF, (0x0F, 6), 48, 8, 0.5).max(100.0),
    at("octovalve_deg", 0x2C1, (0x03, 2), 16, 8, 1.0).max(180.0),
    at("heat_pump_mode", 0x2C1, (0x03, 1), 46, 4, 1.0).kind(ThermalKind::Word(HEAT_PUMP_MODES)),
    at("fan_rpm", 0x2BF, (0x07, 2), 56, 8, 40.0),
    // (its top bit says the value is one: from 0 °C up. About once a second, at times some seconds apart)
    Layout { offset: -128.0, ..at("autopilot_c", 0x3FC, NO_PAGE, 0, 8, 1.0) }.chassis_bus().hold(12_000),
    at("lcc_solenoid", 0x2BF, (0x0F, 1), 40, 2, 1.0).kind(ThermalKind::Switch(1, 2)),
];

/// The messages of [`LAYOUTS`], by id: a frame of any other message costs one look.
static HAS: [bool; 0x800] = {
    let mut has = [false; 0x800];
    let mut i = 0;
    while i < LAYOUTS.len() {
        has[LAYOUTS[i].id as usize] = true;
        i += 1;
    }
    has
};

/// Whether a message carries a thermal reading.
pub(crate) fn has_thermal(id: u32) -> bool {
    HAS.get(id as usize).copied().unwrap_or(false)
}

/// The messages the readings are in, each with whether it has pages. None carries a position.
pub(crate) fn thermal_ids() -> BTreeMap<u32, bool> {
    let mut ids = BTreeMap::new();
    for l in LAYOUTS {
        *ids.entry(l.id).or_insert(false) |= l.page != NO_PAGE;
    }
    ids
}

/// What a reading's number says ([`ThermalKind::Number`] for one not in the table).
pub fn thermal_kind(name: &str) -> ThermalKind {
    LAYOUTS.iter().find(|l| l.name == name).map_or(ThermalKind::Number, |l| l.kind)
}

impl Layout {
    /// The raw bits; `None` when the frame is of another page or ends before them.
    fn raw(&self, data: &[u8]) -> Option<i64> {
        let first = *data.first()?;
        if first & self.page.0 != self.page.1 || (self.start + self.len) as usize > data.len() * 8 {
            return None;
        }
        let raw = (0..self.len).fold(0i64, |v, i| {
            let bit = self.start + i;
            v | i64::from(data[(bit / 8) as usize] >> (bit % 8) & 1) << i
        });
        Some(if self.signed && raw >> (self.len - 1) & 1 == 1 { raw - (1 << self.len) } else { raw })
    }

    /// The reading of a raw value: `None` where the car has none (filler, or a value the reading can not have).
    fn read(&self, raw: i64, filler: bool) -> Option<f64> {
        // (all ones are the filler of an unsigned field; of a signed one they are -1, a reading, unless the whole
        // frame is filled)
        if filler || (!self.signed && raw == (1 << self.len) - 1) {
            return None;
        }
        let known = match self.kind {
            ThermalKind::Word(words) => words.iter().any(|(w, _)| i64::from(*w) == raw),
            ThermalKind::Switch(on, off) => [on, off].map(i64::from).contains(&raw),
            ThermalKind::Number | ThermalKind::Flag => true,
        };
        if !known {
            return None;
        }
        let v = raw as f64 * self.scale + self.offset;
        if !(self.min..=self.max).contains(&v) {
            return None;
        }
        Some(if self.step > 0.0 { (v / self.step).floor() * self.step } else { v })
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    /// The newest word of the reading (`None`: the car has none) and when it was sent (µs).
    last: Option<(Option<f64>, u64)>,
    /// How many frames in a row had [`Layout::wake_raw`].
    waking: u8,
}

/// The newest of each reading as the frames come ([`crate::SampleBuilder`]). Fixed memory.
#[derive(Debug)]
pub(crate) struct ThermalSlots([Slot; LAYOUTS.len()]);

impl Default for ThermalSlots {
    fn default() -> Self {
        ThermalSlots([Slot::default(); LAYOUTS.len()])
    }
}

impl ThermalSlots {
    /// A frame's payload, sent at `t_us` on the bus `on_bus` is true of. An older frame than a reading's newest leaves it as it is.
    pub(crate) fn feed(&mut self, on_bus: impl Fn(&str) -> bool, id: u32, data: &[u8], t_us: u64) {
        let filler = data.iter().all(|b| *b == 0xFF);
        for (l, slot) in LAYOUTS.iter().zip(&mut self.0).filter(|(l, _)| l.id == id) {
            if !on_bus(l.bus) {
                continue;
            }
            let Some(raw) = l.raw(data) else { continue };
            if slot.last.is_some_and(|(_, t)| t > t_us) {
                continue;
            }
            if l.wake_raw == Some(raw) {
                slot.waking = slot.waking.saturating_add(1);
                if slot.waking <= WAKE_FRAMES {
                    continue;
                }
            } else {
                slot.waking = 0;
            }
            slot.last = Some((l.read(raw, filler), t_us));
        }
    }

    /// Forgets what was sent up to `t_us` (the live view after a long pause of the stream).
    pub(crate) fn forget(&mut self, t_us: u64) {
        for s in &mut self.0 {
            if s.last.is_some_and(|(_, t)| t <= t_us) {
                *s = Slot::default();
            }
        }
    }

    /// Every reading sent so far with its own time.
    pub(crate) fn newest(&self) -> model::Thermal {
        let mut out = model::Thermal::default();
        for (l, s) in LAYOUTS.iter().zip(&self.0) {
            if let Some((v, t)) = s.last {
                out.set(l.name, v, t / 1000);
            }
        }
        out
    }

    /// The readings as the live stream has them at `now_us`: one not sent again for its hold (counted
    /// from `resumed_us` at the earliest, when the stream came again after a pause) is none as of now.
    pub(crate) fn live(&self, now_us: u64, resumed_us: u64) -> model::Thermal {
        let mut out = model::Thermal::default();
        for (l, s) in LAYOUTS.iter().zip(&self.0) {
            if let Some((v, t)) = s.last {
                if now_us.saturating_sub(t.max(resumed_us)) > l.hold_ms * 1000 {
                    out.set(l.name, None, now_us / 1000);
                } else {
                    out.set(l.name, v, t / 1000);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_layout_is_named_in_the_api_once_and_fits_a_frame() {
        for (i, l) in LAYOUTS.iter().enumerate() {
            assert!(THERMAL_NAMES.contains(&l.name), "{}", l.name);
            assert!(!LAYOUTS[..i].iter().any(|o| o.name == l.name), "{} twice", l.name);
            assert!(l.start + l.len <= 64 && l.page.1 & !l.page.0 == 0, "{}", l.name);
            assert!(has_thermal(l.id));
        }
        assert_eq!(LAYOUTS.len(), THERMAL_NAMES.len(), "every reading has its place");
        assert!(!has_thermal(0x132) && !has_thermal(0x1FFF_FFFF));
    }
}
