//! The thermal system's readings (pumps, flows, valves, refrigerant): where each is in a Model 3/Y's frames, in
//! a table of its own.
//!
//! The table is apart from the DBC sets on purpose: a car's history carries a digest of those (`derived_version` in
//! the engine), so a line added to one would rebuild every car's history (but for a signal `dbc::NOT_IN_HISTORY`
//! names, of a message the sets already have). These readings are in no history: only the
//! newest of each is kept, with its time ([`model::Thermal`]), in the car's Now and in the live view. The legacy S/X
//! set has none. The 12 V battery's cells travel with them, under names the API does not list ([`crate::lv_cells`]).
//!
//! **A reading whose place becomes known** is a name in [`THERMAL_NAMES`] and one line in [`LAYOUTS`]: the logs, the
//! live stream, the messages asked of the CAN Bridge and the API follow.

use crate::lv_cells::LV_IDS;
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
    "radiator_w_per_c",
    "autopilot_c",
    "lcc_solenoid",
    "rear_oil_c",
    "rear_oil_sure",
    "rear_oil_flow_lpm",
    "front_oil_c",
    "front_oil_sure",
    "front_oil_flow_lpm",
    "coolant_ok",
    "brake_fluid_ok",
    "washer_fluid_ok",
    "climate_on",
    "cabin_air",
    "cabin_fan_level",
    "defrost",
];

/// How long a reading of the live stream is the car's current one after it was last sent (ms): longer than the longest
/// time between two frames in logs (3 s) and the second or two lost as the bridge opens its next stream (every four
/// minutes) together, with a missed frame on top, so no reading blinks; one whose message stopped (the drive units
/// asleep) is gone soon after. A reading the car sends more seldom has its own ([`Layout::hold_ms`]).
pub const THERMAL_HOLD_MS: u64 = 10_000;
/// The hold of the messages whose frames come up to 7 and 9 s apart (0x3FC, 0x321).
const SELDOM_HOLD_MS: u64 = 15_000;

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
    /// `(start, len)` of the frame's own word for whether the part is on: while it is 0 the reading's bits still say
    /// what they said last, and it is read as raw 0.
    power: Option<(u32, u32)>,
    /// A raw value the car sends in the first frames after a wake before it has measured: believed only once it is
    /// repeated ([`WAKE_FRAMES`]).
    wake_raw: Option<i64>,
    /// So many frames in a row must say a new word before it counts (the one before stays until then).
    agree: u8,
    hold_ms: u64,
}

/// So many frames in a row with [`Layout::wake_raw`] may be the wake's default.
const WAKE_FRAMES: u8 = 2;

const NO_PAGE: (u8, u8) = (0, 0);

/// The bus the car puts to sleep while the rest of it is awake (never in Drive or Reverse).
const SLEEPING_BUS: &str = "ChassisBus";

/// Whether what was sent at `t_us` is past its hold at `now_us`, the hold counted from `resumed_us` at the earliest.
pub(crate) fn ran_out(t_us: u64, now_us: u64, resumed_us: u64, hold_us: u64) -> bool {
    now_us.saturating_sub(t_us.max(resumed_us)) > hold_us
}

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
        power: None,
        wake_raw: None,
        agree: 1,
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
        Layout { bus: SLEEPING_BUS, ..self }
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
    const fn power(self, start: u32, len: u32) -> Layout {
        Layout { power: Some((start, len)), ..self }
    }
    const fn wake(self, raw: i64) -> Layout {
        Layout { wake_raw: Some(raw), ..self }
    }
    /// True at the raw value `on`, false at `off`.
    const fn switch(self, on: u32, off: u32) -> Layout {
        self.kind(ThermalKind::Switch(on, off))
    }
    /// A fluid's flag of 0x321, sent once a second: one frame alone never changes it.
    const fn fluid(self) -> Layout {
        Layout { agree: 2, ..self.hold(SELDOM_HOLD_MS) }
    }
}

/// The heat pump's modes whose meaning is known.
const HEAT_PUMP_MODES: &[(u32, &str)] =
    &[(0, "off"), (1, "battery_heat"), (2, "cabin_heat"), (3, "cabin_battery_heat"), (10, "cabin_heat_from_coolant")];

/// Where the cabin's air blows.
const CABIN_AIR: &[(u32, &str)] = &[
    (0, "none"),
    (1, "floor"),
    (2, "vents"),
    (3, "vents_floor"),
    (4, "windshield"),
    (5, "windshield_floor"),
    (6, "windshield_vents"),
    (7, "windshield_vents_floor"),
];

/// What the screen asks of the climate for clear glass (3 has no known meaning).
const DEFROST: &[(u32, &str)] = &[(0, "off"), (1, "defog"), (2, "defrost")];

/// The cabin's climate: what it does now, on page 0.
const CLIMATE: u32 = 0x243;

/// The oil pumps of the rear and the front drive unit.
const REAR_OIL: u32 = 0x395;
const FRONT_OIL: u32 = 0x396;

/// Whether an oil pump's frame holds no reading, whatever its bytes say: the car has none yet (state 7, then a made-up
/// temperature beside a fifth byte of all ones), or the pump was just switched off and the frame repeats old values
/// (state 6). Left out whole, so a temperature, its flag and its flow are always one frame's.
fn no_oil(data: &[u8]) -> bool {
    data.len() < 8 || matches!(data[0] & 7, 6 | 7) || data[4] == 0xFF
}

/// Every reading whose place is known. Pressures are absolute, in kPa.
const LAYOUTS: &[Layout] = &[
    at("powertrain_pump_rpm", 0x2BF, (0x07, 2), 48, 8, 30.0),
    at("battery_pump_rpm", 0x2BF, (0x07, 5), 56, 8, 30.0),
    at("powertrain_flow_lpm", 0x241, NO_PAGE, 22, 9, 0.1),
    at("battery_flow_lpm", 0x241, NO_PAGE, 0, 9, 0.1),
    at("powertrain_inlet_c", 0x321, NO_PAGE, 10, 11, 0.125).temp(-40.0).hold(SELDOM_HOLD_MS),
    at("battery_inlet_c", 0x321, NO_PAGE, 0, 10, 0.125).temp(-40.0).max(85.0).hold(SELDOM_HOLD_MS),
    at("outside_c", 0x321, NO_PAGE, 40, 8, 0.5).temp(-40.0).hold(SELDOM_HOLD_MS),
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
    // the heat the radiator moves for each degree between its coolant and the air, as the car works it out from the air
    // that goes through it: 0 parked with the fan off, more with the fan's and the car's speed. (The DBC's place for it
    // on this page is an older car software's)
    at("radiator_w_per_c", 0x381, (0x1F, 15), 34, 7, 8.0),
    // (its top bit says the value is one: from 0 °C up. About once a second, at times some seconds apart)
    Layout { offset: -128.0, ..at("autopilot_c", 0x3FC, NO_PAGE, 0, 8, 1.0) }.chassis_bus().hold(SELDOM_HOLD_MS),
    at("lcc_solenoid", 0x2BF, (0x0F, 1), 40, 2, 1.0).switch(1, 2),
    // (frames that hold no reading are left out whole: `no_oil`)
    at("rear_oil_c", REAR_OIL, NO_PAGE, 24, 8, 1.0).temp(-40.0),
    at("rear_oil_sure", REAR_OIL, NO_PAGE, 3, 1, 1.0).switch(1, 0),
    at("rear_oil_flow_lpm", REAR_OIL, NO_PAGE, 16, 8, 0.06),
    at("front_oil_c", FRONT_OIL, NO_PAGE, 24, 8, 1.0).temp(-40.0),
    at("front_oil_sure", FRONT_OIL, NO_PAGE, 3, 1, 1.0).switch(1, 0),
    at("front_oil_flow_lpm", FRONT_OIL, NO_PAGE, 16, 8, 0.06),
    at("coolant_ok", 0x321, NO_PAGE, 21, 1, 1.0).switch(1, 0).fluid(),
    at("brake_fluid_ok", 0x321, NO_PAGE, 22, 2, 1.0).switch(2, 1).fluid(),
    at("washer_fluid_ok", 0x321, NO_PAGE, 32, 2, 1.0).switch(2, 1).fluid(),
    // (off, the frame still has the direction and the fan's level of before: nothing blows then)
    at("climate_on", CLIMATE, (0x07, 0), 51, 3, 1.0).kind(ThermalKind::Flag),
    at("cabin_air", CLIMATE, (0x07, 0), 41, 3, 1.0).kind(ThermalKind::Word(CABIN_AIR)).power(51, 3),
    at("cabin_fan_level", CLIMATE, (0x07, 0), 44, 4, 1.0).max(10.0).power(51, 3),
    at("defrost", 0x2F3, NO_PAGE, 24, 2, 1.0).kind(ThermalKind::Word(DEFROST)),
];

/// The messages of [`LAYOUTS`] and of the 12 V battery's cells ([`crate::lv_cells`]), by id: a frame of
/// any other message costs one look.
static HAS: [bool; 0x800] = {
    let mut has = [false; 0x800];
    let mut i = 0;
    while i < LAYOUTS.len() {
        has[LAYOUTS[i].id as usize] = true;
        i += 1;
    }
    let mut i = 0;
    while i < LV_IDS.len() {
        has[LV_IDS[i] as usize] = true;
        i += 1;
    }
    has
};

/// Whether a message carries a thermal reading.
pub(crate) fn has_thermal(id: u32) -> bool {
    HAS.get(id as usize).copied().unwrap_or(false)
}

/// The messages of [`LAYOUTS`], each with the bus it is read on.
pub(crate) fn thermal_buses() -> Vec<(u32, &'static str)> {
    LAYOUTS.iter().map(|l| (l.id, l.bus)).collect()
}

/// The messages the readings are in, each with whether it has pages. None carries a position.
pub(crate) fn thermal_ids() -> BTreeMap<u32, bool> {
    let mut ids = BTreeMap::new();
    for l in LAYOUTS {
        *ids.entry(l.id).or_insert(false) |= l.page != NO_PAGE;
    }
    // (each of these has pages)
    ids.extend(LV_IDS.map(|id| (id, true)));
    ids
}

/// What a reading's number says ([`ThermalKind::Number`] for one not in the table).
pub fn thermal_kind(name: &str) -> ThermalKind {
    LAYOUTS.iter().find(|l| l.name == name).map_or(ThermalKind::Number, |l| l.kind)
}

/// The `len` bits from `start` of a frame that has them.
fn bits(data: &[u8], start: u32, len: u32) -> i64 {
    (0..len).fold(0i64, |v, i| {
        let bit = start + i;
        v | i64::from(data[(bit / 8) as usize] >> (bit % 8) & 1) << i
    })
}

impl Layout {
    /// The raw bits; `None` when the frame is of another page or ends before them.
    fn raw(&self, data: &[u8]) -> Option<i64> {
        let first = *data.first()?;
        let end = self.power.map_or(0, |(start, len)| start + len).max(self.start + self.len);
        if first & self.page.0 != self.page.1 || end as usize > data.len() * 8 {
            return None;
        }
        if self.power.is_some_and(|(start, len)| bits(data, start, len) == 0) {
            return Some(0);
        }
        let raw = bits(data, self.start, self.len);
        Some(if self.signed && raw >> (self.len - 1) & 1 == 1 { raw - (1 << self.len) } else { raw })
    }

    /// The reading of a raw value: `None` where the car has none (filler, or a value the reading can not have).
    fn read(&self, raw: i64, filler: bool, blank: bool) -> Option<f64> {
        // (a frame of nothing but zeros says nothing of a switch that is off at 0, nor of the climate: its cabin would
        // be at -40 °C)
        if blank && (matches!(self.kind, ThermalKind::Switch(_, 0)) || self.id == CLIMATE) {
            return None;
        }
        let number = matches!(self.kind, ThermalKind::Number | ThermalKind::Flag);
        // (all ones are the filler of an unsigned number; of a signed one they are -1, a reading, unless the whole
        // frame is filled)
        if filler || (number && !self.signed && raw == (1 << self.len) - 1) {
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
    /// When the newest frame with the reading was sent (µs). One sent again with the same time, as a bridge may do on a
    /// new stream, or an older one, says nothing new.
    seen: Option<u64>,
    /// How many frames in a row had [`Layout::wake_raw`].
    waking: u8,
    /// A word other than the last one, and how many frames in a row said it ([`Layout::agree`]).
    other: Option<(Option<f64>, u8)>,
    /// The last word's hold had run out before the stream paused: the pause does not bring it back.
    gone: bool,
}

/// The newest of each reading as the frames come ([`crate::SampleBuilder`]). Fixed memory.
#[derive(Debug)]
pub(crate) struct ThermalSlots {
    slots: [Slot; LAYOUTS.len()],
    lv: crate::lv_cells::LvSlots,
}

impl Default for ThermalSlots {
    fn default() -> Self {
        ThermalSlots { slots: [Slot::default(); LAYOUTS.len()], lv: crate::lv_cells::LvSlots::default() }
    }
}

impl ThermalSlots {
    /// A frame's payload, sent at `t_us` on the bus `on_bus` is true of. A frame no newer than a reading's newest leaves
    /// it as it is.
    pub(crate) fn feed(&mut self, on_bus: impl Fn(&str) -> bool, id: u32, data: &[u8], t_us: u64) {
        if LV_IDS.contains(&id) && on_bus(crate::lv_cells::LV_BUS) {
            self.lv.feed(id, data, t_us);
        }
        if matches!(id, REAR_OIL | FRONT_OIL) && no_oil(data) {
            return;
        }
        let (filler, blank) = (data.iter().all(|b| *b == 0xFF), data.iter().all(|b| *b == 0));
        for (l, slot) in LAYOUTS.iter().zip(&mut self.slots).filter(|(l, _)| l.id == id) {
            if !on_bus(l.bus) {
                continue;
            }
            let Some(raw) = l.raw(data) else { continue };
            if slot.seen.is_some_and(|t| t >= t_us) {
                continue;
            }
            slot.seen = Some(t_us);
            if l.wake_raw == Some(raw) {
                slot.waking = slot.waking.saturating_add(1);
                if slot.waking <= WAKE_FRAMES {
                    continue;
                }
            } else {
                slot.waking = 0;
            }
            let word = l.read(raw, filler, blank);
            if l.agree > 1 && slot.last.is_none_or(|(last, _)| last != word) {
                let said = slot.other.filter(|(w, _)| *w == word).map_or(1, |(_, n)| n + 1);
                if said < l.agree {
                    slot.other = Some((word, said));
                    continue;
                }
            }
            slot.other = None;
            slot.last = Some((word, t_us));
            slot.gone = false;
        }
    }

    /// The live stream came again after a pause that began at `before_us` (`resumed_us`: when it last came again
    /// before that). Only what still held then has its hold counted anew ([`ThermalSlots::live`]).
    pub(crate) fn paused(&mut self, before_us: u64, resumed_us: u64) {
        for (l, s) in LAYOUTS.iter().zip(&mut self.slots) {
            s.gone |= s.last.is_some_and(|(_, t)| ran_out(t, before_us, resumed_us, l.hold_ms * 1000));
        }
        self.lv.paused(before_us, resumed_us);
    }

    /// The readings of the bus the car puts to sleep whose message did not come for its hold (counted from `began_us`
    /// at the earliest, when the stream began), each with whether the stream ever had it.
    pub(crate) fn quiet(&self, now_us: u64, began_us: u64) -> Vec<(&'static str, bool)> {
        LAYOUTS
            .iter()
            .zip(&self.slots)
            .filter(|(l, s)| l.bus == SLEEPING_BUS && ran_out(s.seen.unwrap_or(0), now_us, began_us, l.hold_ms * 1000))
            .map(|(l, s)| (l.name, s.seen.is_some()))
            .collect()
    }

    /// Forgets what was sent up to `t_us` (the live view after a long pause of the stream).
    pub(crate) fn forget(&mut self, t_us: u64) {
        for s in &mut self.slots {
            s.last = s.last.filter(|(_, t)| *t > t_us);
            if s.seen.is_some_and(|t| t <= t_us) {
                *s = Slot { seen: s.seen, ..Slot::default() };
            }
        }
        self.lv.forget();
    }

    /// [`ThermalSlots::live`] of the 12 V battery's cells alone.
    pub(crate) fn lv_live(&self, now_us: u64, resumed_us: u64, out: &mut model::Thermal) {
        self.lv.live(now_us, resumed_us, out);
    }

    /// Every reading sent so far with its own time.
    pub(crate) fn newest(&self) -> model::Thermal {
        let mut out = model::Thermal::default();
        for (l, s) in LAYOUTS.iter().zip(&self.slots) {
            if let Some((v, t)) = s.last {
                out.set(l.name, v, t / 1000);
            }
        }
        self.lv.newest(&mut out);
        out
    }

    /// The readings as the live stream has them at `now_us`: one not sent again for its hold (counted
    /// from `resumed_us` at the earliest, when the stream came again after a pause) is none as of now, and one that
    /// had run out before the pause stays none ([`ThermalSlots::paused`]).
    pub(crate) fn live(&self, now_us: u64, resumed_us: u64) -> model::Thermal {
        let mut out = model::Thermal::default();
        for (l, s) in LAYOUTS.iter().zip(&self.slots) {
            if let Some((v, t)) = s.last {
                if s.gone || ran_out(t, now_us, resumed_us, l.hold_ms * 1000) {
                    out.set(l.name, None, now_us / 1000);
                } else {
                    out.set(l.name, v, t / 1000);
                }
            }
        }
        self.lv.live(now_us, resumed_us, &mut out);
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
            assert!(l.power.is_none_or(|(start, len)| start + len <= 64), "{}", l.name);
            assert!(has_thermal(l.id));
        }
        assert_eq!(LAYOUTS.len(), THERMAL_NAMES.len(), "every reading has its place");
        assert!(!has_thermal(0x132) && !has_thermal(0x1FFF_FFFF));
    }
}
