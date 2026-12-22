//! The updates TeslaFi's rows said waited to be installed (`newVersion`, `newVersionStatus`, `download_perc`): from
//! the first row that said so to the last, step by step, never a row per poll. An empty status says nothing (TeslaFi
//! leaves it empty when the car did not answer, too), so nothing here says that an update went.

use crate::rows::{OfferedStep, UpdateOffered};

/// Rows this far apart that name the same version are of two offers.
const APART_MS: u64 = 30 * 86_400_000;
/// The most offers one import hands over for a car (the newest).
const MOST: usize = 400;

/// What a car's rows said so far.
#[derive(Debug, Default)]
pub(crate) struct Offers {
    /// Each with how many rows said it.
    seen: Vec<(UpdateOffered, u64)>,
}

impl Offers {
    /// One row, at `t`: the status, version and % it gave of a waiting update, and the version the car ran (`own`).
    pub fn note(&mut self, t: u64, status: Option<&str>, version: Option<&str>, pct: Option<f64>, own: Option<&str>) {
        let Some(status) = status.map(|s| s.trim().to_ascii_lowercase()) else { return };
        if !model::off_can::update_words(&status).is_some_and(|w| w.0) {
            return;
        }
        let first_word = |s: &str| s.split_whitespace().next().map(str::to_string);
        let (version, own) = (version.and_then(first_word), own.and_then(first_word));
        if version.is_some() && version == own {
            return;
        }
        let near = |o: &UpdateOffered| {
            o.version == version
                && t.saturating_add(APART_MS) >= o.first_ms
                && t <= o.last_ms.saturating_add(APART_MS)
                && (version.is_some() || o.installed == own)
        };
        let k = match self.seen.iter().rposition(|(o, _)| near(o)) {
            Some(k) => k,
            None => {
                let o = UpdateOffered { version, installed: own.clone(), first_ms: t, last_ms: t, steps: Vec::new() };
                self.seen.push((o, 0));
                self.seen.len() - 1
            }
        };
        let (o, rows) = &mut self.seen[k];
        *rows += 1;
        o.first_ms = o.first_ms.min(t);
        o.last_ms = o.last_ms.max(t);
        if o.installed.is_none() {
            o.installed = own;
        }
        let pct = pct.filter(|p| (0.0..=100.0).contains(p));
        match o.steps.iter_mut().find(|s| s.status == status) {
            Some(s) => {
                s.first_ms = s.first_ms.min(t);
                s.last_ms = s.last_ms.max(t);
                s.pct = s.pct.into_iter().chain(pct).reduce(f64::max);
            }
            None => o.steps.push(OfferedStep { status, first_ms: t, last_ms: t, pct }),
        }
    }

    /// The offers at least two rows told of, oldest first.
    pub fn take(&mut self) -> Vec<UpdateOffered> {
        let mut v: Vec<UpdateOffered> =
            std::mem::take(&mut self.seen).into_iter().filter(|(_, rows)| *rows >= 2).map(|(o, _)| o).collect();
        v.sort_by_key(|o| o.first_ms);
        let over = v.len().saturating_sub(MOST);
        v.drain(..over);
        v
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn rows_are_one_offer_with_its_steps_and_the_highest_percent() {
        let mut o = Offers::default();
        let own = Some("2026.38.1 abcdef");
        o.note(1_000, Some("Downloading"), Some("2026.44.5"), Some(10.0), own);
        o.note(2_000, Some("downloading"), Some("2026.44.5"), Some(60.0), own);
        // nothing said, and a word not known
        o.note(3_000, None, Some("2026.44.5"), None, own);
        o.note(3_000, Some("something"), Some("2026.44.5"), None, own);
        o.note(4_000, Some("available"), Some("2026.44.5"), Some(100.0), own);
        // installed: the car's own version waits no more
        o.note(5_000, Some("available"), Some("2026.44.5"), None, Some("2026.44.5"));
        let v = o.take();
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].first_ms, v[0].last_ms), (1_000, 4_000));
        assert_eq!((v[0].version.as_deref(), v[0].installed.as_deref()), (Some("2026.44.5"), Some("2026.38.1")));
        assert_eq!(v[0].steps.len(), 2);
        assert_eq!((v[0].steps[0].last_ms, v[0].steps[0].pct), (2_000, Some(60.0)));
        assert!(o.take().is_empty());
    }

    #[test]
    fn a_single_row_is_no_offer_and_months_apart_are_two() {
        let mut o = Offers::default();
        o.note(1_000, Some("available"), Some("2026.44.5"), None, None);
        for t in [1, 2, 3 + 2 * APART_MS, 4 + 2 * APART_MS] {
            o.note(t, Some("available"), Some("2026.38.4"), None, None);
        }
        assert_eq!(o.take().len(), 2);
    }
}
