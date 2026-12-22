//! The battery % of stored points in time order, as the Now shows it: the car's screen figure first, an API input's
//! or an import's `battery_level` only once the screen has sent none for [`crate::pipeline::SOC_FALLBACK_AFTER_MS`].
//! What the chart's battery line (`/series`) and the battery level chart (`/battery-level`) are read with.

use super::QResult;
use crate::Engine;
use model::{CarId, Input, Sample, SocBasis};

/// Points read in time order, noting when the screen last sent its figure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ScreenFirst {
    /// The newest screen figure's time so far.
    last: Option<u64>,
}

impl ScreenFirst {
    /// From the newest screen figure in the time just before `x` (the stretch before a day or a range counts too; a
    /// damaged day before `x` has none, and costs what is read from `x` on nothing).
    pub(crate) fn before(e: &Engine, car: CarId, x: u64) -> QResult<ScreenFirst> {
        let back = x.saturating_sub(crate::pipeline::SOC_FALLBACK_AFTER_MS);
        if back >= x {
            return Ok(ScreenFirst::default());
        }
        let f = e.db().read_fields_past_damage::<Sample>(car, Input::Smo, back, x, &["soc_basis"])?;
        let basis = f.values.first().map(|(_, v)| v.as_slice()).unwrap_or_default();
        let last = f
            .t_ms
            .iter()
            .zip(basis)
            .rev()
            .find(|(_, b)| b.and_then(db::soc_basis_of) == Some(SocBasis::Screen))
            .map(|(t, _)| *t);
        Ok(ScreenFirst { last })
    }

    /// Whether a battery % at `t` with this basis stays (points taken in time order): the screen's figure always (it
    /// is noted), another figure of the car's (an API input's or an import's, no basis) only once the screen has sent
    /// none for [`crate::pipeline::SOC_FALLBACK_AFTER_MS`]. Sentry Mate's estimate is left to the caller (it is
    /// never shown: [`Sample::car_soc`]).
    pub(crate) fn keep(&mut self, t: u64, basis: Option<SocBasis>) -> bool {
        match basis {
            Some(SocBasis::Screen) => {
                self.last = Some(self.last.map_or(t, |l| l.max(t)));
                true
            }
            Some(_) => true,
            None => !self.last.is_some_and(|l| t <= l.saturating_add(crate::pipeline::SOC_FALLBACK_AFTER_MS)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ScreenFirst;
    use model::SocBasis;

    #[test]
    fn another_figure_stays_only_once_the_screen_has_been_silent_ten_minutes() {
        let mut s = ScreenFirst::default();
        assert!(s.keep(0, None), "no screen figure yet: an API level stays");
        assert!(s.keep(1_000, Some(SocBasis::Screen)));
        assert!(!s.keep(2_000, None));
        assert!(s.keep(3_000, Some(SocBasis::BmsEnergy)), "an estimate is the caller's");
        assert!(!s.keep(601_000, None));
        assert!(s.keep(601_001, None));
        // seeded with a screen figure from before the range
        let mut s = ScreenFirst { last: Some(0) };
        assert!(!s.keep(100, None));
    }
}
