//! Which of the connector's temperatures are readings at all.
//!
//! A sensor that has nothing to say answers a filler: 255 (0xFF, seen from a real connector's handle), 127 or 128
//! (0x7F, 0x80), -40 (a raw 0 in the usual "value minus 40"), -127, 32767, 65535 and the like. [`real`] keeps what
//! is above [`ABOVE_C`] and at most [`MOST_C`], the range electronics of this kind are made for: every filler above
//! is outside it, and no working connector comes near its ends (it slows down, then stops, long before).
//!
//! A filler inside that range can only be told by its jump. [`Steady`] holds back one reading that is more than
//! [`JUMP_C`] from the one just before it, until the next reading says the same: a lone spike is dropped, and a
//! handle that really is that hot shows one reading later. A first reading (after a start, or a long time without one)
//! has nothing to be compared with: above [`FIRST_C`] it is held back the same way, so a spike that comes first is not
//! kept as an open session's highest, nor told as a hot handle.

use crate::api::Vitals;

/// A temperature this low or lower is no reading (°C).
pub const ABOVE_C: f64 = -40.0;
/// A temperature above this is no reading (°C).
pub const MOST_C: f64 = 125.0;
/// A change larger than this from one reading to the next has to be read twice (°C).
pub const JUMP_C: f64 = 40.0;
/// Two readings further apart than this are not compared (ms): a longer time can change a temperature by that much.
pub const JUMP_WITHIN_MS: u64 = 90_000;

/// A reading with none just before it has to be read twice above this (°C): where a handle is told as hot.
pub const FIRST_C: f64 = crate::HANDLE_HOT_C;

/// `c` when it can be a reading, else none.
pub fn real(c: Option<f64>) -> Option<f64> {
    c.filter(|c| *c > ABOVE_C && *c <= MOST_C)
}

/// One sensor's last reading, and the one held back since, if any.
#[derive(Debug, Clone, Copy, Default)]
struct Sensor {
    last: Option<(u64, f64)>,
    held: Option<f64>,
}

impl Sensor {
    fn take(&mut self, t_ms: u64, c: Option<f64>) -> Option<f64> {
        let c = real(c)?;
        let far = |from: f64| (c - from).abs() > JUMP_C;
        let doubtful = match self.last.filter(|(at, _)| t_ms.saturating_sub(*at) <= JUMP_WITHIN_MS) {
            Some((_, was)) => far(was),
            None => c > FIRST_C,
        };
        if doubtful && self.held.is_none_or(far) {
            self.held = Some(c);
            return None;
        }
        (self.last, self.held) = (Some((t_ms, c)), None);
        Some(c)
    }
}

/// The readings before, of one connector's three sensors.
#[derive(Debug, Clone, Default)]
pub struct Steady {
    handle: Sensor,
    pcba: Sensor,
    mcu: Sensor,
}

impl Steady {
    /// Takes the temperatures that are no reading out of `v`, read at `t_ms`.
    pub fn apply(&mut self, t_ms: u64, v: &mut Vitals) {
        v.handle_temp_c = self.handle.take(t_ms, v.handle_temp_c);
        v.pcba_temp_c = self.pcba.take(t_ms, v.pcba_temp_c);
        v.mcu_temp_c = self.mcu.take(t_ms, v.mcu_temp_c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fillers_are_no_reading_and_real_ones_are() {
        for filler in [255.0, 254.0, 128.0, 127.0, 125.1, -40.0, -127.0, -128.0, 32767.0, 65535.0, f64::NAN] {
            assert_eq!(real(Some(filler)), None, "{filler}");
        }
        for c in [-39.9, -12.0, 0.0, 22.9, 60.5, 99.0, 125.0] {
            assert_eq!(real(Some(c)), Some(c), "{c}");
        }
        assert_eq!(real(None), None);
    }

    fn fed(readings: &[(u64, f64)]) -> Vec<Option<f64>> {
        let mut s = Sensor::default();
        readings.iter().map(|(t, c)| s.take(*t, Some(*c))).collect()
    }

    #[test]
    fn one_spike_is_dropped_and_a_heat_read_twice_is_kept() {
        assert_eq!(
            fed(&[(0, 30.0), (5_000, 110.0), (10_000, 31.0), (15_000, 110.0)]),
            [Some(30.0), None, Some(31.0), None]
        );
        // a handle that really is that hot: one reading later
        assert_eq!(
            fed(&[(0, 30.0), (5_000, 80.0), (10_000, 84.0), (15_000, 88.0)]),
            [Some(30.0), None, Some(84.0), Some(88.0)]
        );
        // a fast but steady rise is never held back
        assert_eq!(fed(&[(0, 30.0), (5_000, 65.0), (10_000, 100.0)]), [Some(30.0), Some(65.0), Some(100.0)]);
        // after a long time nothing is compared
        assert_eq!(fed(&[(0, 10.0), (JUMP_WITHIN_MS + 1, 60.0)]), [Some(10.0), Some(60.0)]);
        // a first reading that is the spike is dropped too; real heat found at a start is read twice
        assert_eq!(fed(&[(0, 100.0), (5_000, 30.0), (10_000, 30.0)]), [None, Some(30.0), Some(30.0)]);
        assert_eq!(fed(&[(0, 71.0), (5_000, 72.0), (10_000, 73.0)]), [None, Some(72.0), Some(73.0)]);
        assert_eq!(fed(&[(0, FIRST_C), (5_000, 61.0)]), [Some(FIRST_C), Some(61.0)]);
        // the same after a long time without a reading
        let late = JUMP_WITHIN_MS + 1;
        assert_eq!(fed(&[(0, 30.0), (late, 100.0), (late + 5_000, 31.0)]), [Some(30.0), None, Some(31.0)]);
        // a filler in between is no reading and says nothing of the ones around it
        assert_eq!(fed(&[(0, 30.0), (5_000, 255.0), (10_000, 31.0)]), [Some(30.0), None, Some(31.0)]);
    }
}
