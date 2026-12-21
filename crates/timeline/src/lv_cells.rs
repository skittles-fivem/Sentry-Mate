//! The four cells of a 16 V lithium low-voltage battery (VehicleBus 0x73A, 0x677 and 0x261), from the frames of a
//! log or of the live stream, and when a car is believed to have one.
//!
//! No message says which battery a car has, and on a car with another one these messages may mean something else. So
//! the details are all or nothing: they are there only while two messages agree on the cells and their sum is the
//! 12 V system's own voltage ([`LvSlots::judge`]), [`CONFIRM`] cell frames in a row. They ride with the thermal
//! readings ([`model::Thermal`], under [`LV_NAMES`], which `/thermal` does not name), all seven with the time of the
//! cell frame they were judged at: the newer of two logs, or of a log and the stream, wins whole.

use crate::thermal::ran_out;
use std::collections::VecDeque;

/// The details' names among the thermal readings: the cells (V), then the imbalance (V), the battery's temperature
/// (°C) and the voltage the car aims at (V). The last two can be none while the cells are there.
pub const LV_NAMES: [&str; 7] =
    ["lv_cell1_v", "lv_cell2_v", "lv_cell3_v", "lv_cell4_v", "lv_imbalance_v", "lv_battery_c", "lv_target_v"];

const CELLS: u32 = 0x73A;
const SUMS: u32 = 0x677;
const STATUS: u32 = 0x261;

/// The cells come every 3 s, at times some 20 s apart: how long the live stream's are the car's current ones (µs).
const CELLS_HOLD_US: u64 = 30_000_000;
/// The other two messages come several times a second: how old what they said may be at a cell frame (µs).
const OTHERS_HOLD_US: u64 = 10_000_000;
/// None of the three for this long (the stream's change-over, a log's hole): the others are waited for again (µs).
const PAUSE_US: u64 = 3_000_000;
/// So many cell frames in a row must agree before the details first appear.
const CONFIRM: u8 = 3;
/// The imbalance is the median of so many cell frames: it jumps with the load.
const SPREADS: usize = 5;

/// The messages the details are in; each has pages.
pub(crate) const LV_IDS: [u32; 3] = [STATUS, SUMS, CELLS];
/// The bus they are read on (as the DBC names it).
pub(crate) const LV_BUS: &str = "VehicleBus";

/// What a cell frame was judged: the cells, the imbalance (mV), the temperature and the target.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Details {
    cells_mv: [u16; 4],
    imbalance_mv: f64,
    temp_c: Option<f64>,
    target_v: Option<f64>,
}

/// The newest of each field and when it was sent (µs). Fixed memory.
#[derive(Debug, Default)]
pub(crate) struct LvSlots {
    /// The newest frame of the three, and the first one since the last pause.
    any_us: Option<u64>,
    began_us: u64,
    /// 0x261: the 12 V system's voltage, and the target.
    battery_v: Option<(f64, u64)>,
    target_v: Option<(f64, u64)>,
    /// 0x677: the cells' sum (mV) with the highest cell's number, the lowest cell's number, the temperature.
    high: Option<((u16, u8), u64)>,
    low: Option<(u8, u64)>,
    temp_c: Option<(f64, u64)>,
    /// The newest cell frame, how many in a row agreed, and their spreads (mV).
    cells_us: Option<u64>,
    agreed: u8,
    spreads: VecDeque<u16>,
    /// The newest verdict: `None` in it, the car has no such battery or its frames do not agree.
    word: Option<(Option<Details>, u64)>,
    /// The verdict's hold had run out before the stream paused: the pause does not bring it back.
    gone: bool,
}

fn bits(data: &[u8; 8], start: u32, len: u32) -> u64 {
    u64::from_le_bytes(*data) >> start & ((1 << len) - 1)
}

/// Notes a field sent at `t_us`, unless a frame as new was read already.
fn note<T>(slot: &mut Option<(T, u64)>, v: T, t_us: u64) {
    if slot.as_ref().is_none_or(|(_, t)| *t < t_us) {
        *slot = Some((v, t_us));
    }
}

/// What a field said, while that is no older than it may be at a cell frame.
fn fresh<T: Copy>(slot: Option<(T, u64)>, t_us: u64) -> Option<T> {
    slot.filter(|(_, t)| t_us.saturating_sub(*t) <= OTHERS_HOLD_US).map(|(v, _)| v)
}

impl LvSlots {
    /// A frame of one of [`LV_IDS`] on the vehicle bus, sent at `t_us`.
    pub(crate) fn feed(&mut self, id: u32, data: &[u8], t_us: u64) {
        let Some(data) = data.first_chunk::<8>() else { return };
        if self.any_us.is_none_or(|t| t_us.saturating_sub(t) > PAUSE_US) {
            self.began_us = t_us;
        }
        self.any_us = Some(self.any_us.map_or(t_us, |t| t.max(t_us)));
        match (id, data[0]) {
            (STATUS, b) if b & 7 == 1 => note(&mut self.battery_v, bits(data, 32, 12) as f64 * 0.005_443_68, t_us),
            (STATUS, b) if b & 7 == 2 => note(&mut self.target_v, bits(data, 3, 11) as f64 * 0.01, t_us),
            (SUMS, 1) => note(&mut self.high, (bits(data, 8, 16) as u16, data[5]), t_us),
            (SUMS, 4) => note(&mut self.low, data[7], t_us),
            (SUMS, b) if b & 7 == 0 => note(&mut self.temp_c, bits(data, 41, 9) as f64 * 0.5 - 50.0, t_us),
            (CELLS, 0) if self.cells_us.is_none_or(|t| t < t_us) => self.cells(data, t_us),
            _ => {}
        }
    }

    fn cells(&mut self, data: &[u8; 8], t_us: u64) {
        let gap = self.cells_us.replace(t_us).map_or(0, |t| t_us - t);
        if gap > CELLS_HOLD_US {
            self.agreed = 0;
            self.spreads.clear();
        }
        let others = (fresh(self.battery_v, t_us), fresh(self.high, t_us), fresh(self.low, t_us));
        let (Some(battery_v), Some((sum_mv, high)), Some(low)) = others else {
            // (a stream or a log that just began: the others are still to come, and this frame says nothing yet)
            if t_us.saturating_sub(self.began_us) > OTHERS_HOLD_US {
                self.refuse(t_us);
            }
            return;
        };
        let cells_mv = [8, 24, 37, 50].map(|start| bits(data, start, 13) as u16);
        let empty = bits(data, 21, 3) == 0 && bits(data, 63, 1) == 0;
        if !empty || !Self::judge(cells_mv, battery_v, sum_mv, high, low) {
            self.refuse(t_us);
            return;
        }
        let [min, max] = cells_mv.iter().fold([u16::MAX, 0], |[lo, hi], v| [lo.min(*v), hi.max(*v)]);
        if self.spreads.len() == SPREADS {
            self.spreads.pop_front();
        }
        self.spreads.push_back(max - min);
        self.agreed = self.agreed.saturating_add(1);
        if self.agreed < CONFIRM {
            return;
        }
        let mut s: Vec<f64> = self.spreads.iter().map(|v| f64::from(*v)).collect();
        s.sort_by(f64::total_cmp);
        let details = Details {
            cells_mv,
            imbalance_mv: (s[(s.len() - 1) / 2] + s[s.len() / 2]) / 2.0,
            temp_c: fresh(self.temp_c, t_us).filter(|c| (-40.0..=90.0).contains(c)),
            target_v: fresh(self.target_v, t_us).filter(|v| (12.0..=17.0).contains(v)),
        };
        self.word = Some((Some(details), t_us));
        self.gone = false;
    }

    /// Whether four cells are a 16 V lithium battery's: each 2.5 to 4.4 V, their sum within 5 % of the 12 V system's
    /// voltage and within 2 % of the sum the other message gives, whose highest and lowest cells are two of the four.
    fn judge(cells_mv: [u16; 4], battery_v: f64, sum_mv: u16, high: u8, low: u8) -> bool {
        let sum: f64 = cells_mv.iter().map(|v| f64::from(*v)).sum();
        cells_mv.iter().all(|v| (2_500..=4_400).contains(v))
            && (sum / 1000.0 - battery_v).abs() <= battery_v * 0.05
            && (f64::from(sum_mv) - sum).abs() <= sum * 0.02
            && [high, low].iter().all(|n| (1..=4).contains(n))
    }

    fn refuse(&mut self, t_us: u64) {
        self.agreed = 0;
        self.spreads.clear();
        self.word = Some((None, t_us));
    }

    /// The live stream came again after a pause ([`crate::thermal::ThermalSlots::paused`]).
    pub(crate) fn paused(&mut self, before_us: u64, resumed_us: u64) {
        self.gone |= self.word.is_some_and(|(_, t)| ran_out(t, before_us, resumed_us, CELLS_HOLD_US));
    }

    /// Starts anew (the live view after a long pause of the stream), but reads no cell frame a second time.
    pub(crate) fn forget(&mut self) {
        *self = LvSlots { cells_us: self.cells_us, ..LvSlots::default() };
    }

    /// The newest verdict, as [`LV_NAMES`] of `out`; nothing while there is none yet.
    pub(crate) fn newest(&self, out: &mut model::Thermal) {
        if let Some((w, t)) = self.word {
            put(out, w, t);
        }
    }

    /// The same as the live stream has it at `now_us`: none once the cells were not sent for [`CELLS_HOLD_US`] (counted
    /// from `resumed_us` at the earliest), and while they had run out before the stream's last pause.
    pub(crate) fn live(&self, now_us: u64, resumed_us: u64, out: &mut model::Thermal) {
        match self.word {
            Some((Some(_), t)) if self.gone || ran_out(t, now_us, resumed_us, CELLS_HOLD_US) => {
                put(out, None, now_us);
            }
            _ => self.newest(out),
        }
    }
}

fn put(out: &mut model::Thermal, w: Option<Details>, t_us: u64) {
    let volts = |mv: f64| (mv / 1000.0 * 1e4).round() / 1e4;
    let values: [Option<f64>; 7] = match w {
        None => [None; 7],
        Some(d) => {
            let [a, b, c, e] = d.cells_mv.map(|mv| Some(volts(f64::from(mv))));
            [a, b, c, e, Some(volts(d.imbalance_mv)), d.temp_c, d.target_v.map(|v| (v * 100.0).round() / 100.0)]
        }
    };
    for (name, v) in LV_NAMES.iter().zip(values) {
        out.set(name, v, t_us / 1000);
    }
}
