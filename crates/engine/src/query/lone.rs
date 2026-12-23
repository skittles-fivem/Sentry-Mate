//! Drives and charges that only the import not shown logged. Where two imports cover the same time one site's rows are
//! shown ([`super::system::Sites`]); a whole drive or charge the other one alone has would be in no list and no total.
//! Such a row is shown where it explains a hole in the shown history: the odometer, or the battery, moved between the
//! shown rows beside it, and the row says how.
//!
//! One import's rows may be stored hours off, so a copy of a shown row can stand where nothing else is: a row that does
//! not fit, or that cannot be judged (no odometer, no level, nothing shown before or after it), stays hidden.

use super::charges::energy_added_of;
use super::system::{joined_within, starts_in};
use model::{Charge, Drive, ImportSite};

/// A span of one import site's rows.
pub(super) type SiteSpan = (u64, u64, ImportSite);

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;
/// A row shorter than this is a flicker.
const LEAST_MS: u64 = 60_000;
/// The least a drive moved the odometer: with less, a copy would fit in the slack alone.
const LEAST_KM: f64 = 1.0;
/// What two readings of one odometer may differ by (two imports round it their own way).
const SLACK_KM: f64 = 0.5;
/// The most the odometer moved while the car stood still (km): a rounded reading.
const STOOD_KM: f64 = 1.0;
/// A charge that gained no more than this (kWh, points of % and km alike) took nothing: a rounded reading.
const NOTHING: f64 = 0.1;
/// The least a charge raised the battery (points).
const LEAST_RISE: f64 = 3.0;
/// What two readings of one level may differ by (points), and what a car standing still loses in a day.
const SLACK_POINTS: f64 = 2.0;
const DRAIN_POINTS: f64 = 1.0;
/// The rated range one point of the battery is, about: levels are judged by the range where a % is missing.
const KM_A_POINT: f64 = 5.0;
/// A time stored wrong is off by a time zone at most, and a bit.
const TWIN_MS: u64 = 15 * HOUR_MS;
/// Two copies of one charge: their levels (points; a poll a minute misses the ends of a fast charge), their energy
/// (a share of it) and where they were (m).
const TWIN_POINTS: f64 = 3.0;
const TWIN_ENERGY: f64 = 0.1;
const TWIN_M: f64 = 2_000.0;
/// How far from a row the live rows beside it are looked for, where the imports have no drive on that side.
const FAR_MS: u64 = 30 * DAY_MS;

/// What a row says at its start and at its end.
type Ends = (Option<f64>, Option<f64>);

/// A drive or charge, as far as this goes.
#[derive(Debug, Clone)]
pub(super) struct Row {
    pub start: u64,
    /// At least a millisecond after the start.
    pub end: u64,
    /// The import's; `None` for a live row.
    pub site: Option<ImportSite>,
    pub charge: bool,
    odometer: Ends,
    soc: Ends,
    range: Ends,
    /// The km a drive logged, the kWh a charge added.
    amount: Option<f64>,
    /// It says something of the battery (a charge that took nothing and has no level does not).
    tells: bool,
    at: Option<(f64, f64)>,
}

impl Row {
    pub(super) fn of_drive(d: &Drive) -> Row {
        Row {
            start: d.start_ms,
            end: d.end_ms.max(d.start_ms.saturating_add(1)),
            site: d.source.site(),
            charge: false,
            odometer: (d.start_odometer_km, d.end_odometer_km),
            soc: (d.start_soc, d.end_soc),
            range: (d.start_range_km, d.end_range_km),
            amount: d.distance_km,
            tells: true,
            at: None,
        }
    }

    pub(super) fn of_charge(ch: &Charge) -> Row {
        // (a position from before the charge may have the odometer of before the drive to it)
        let own = ch.position.as_ref().filter(|p| p.t_ms >= ch.start_ms).and_then(|p| p.odometer_km);
        let (soc, range) = ((ch.start_soc, ch.end_soc), (ch.start_range_km, ch.end_range_km));
        Row {
            start: ch.start_ms,
            end: ch.end_ms.max(ch.start_ms.saturating_add(1)),
            site: ch.source.site(),
            charge: true,
            odometer: (own, own),
            soc,
            range,
            amount: energy_added_of(ch).0,
            tells: took_some(ch) || [soc.0, soc.1, range.0, range.1].iter().any(Option::is_some),
            at: ch.position.as_ref().map(|p| (p.lat, p.lon)),
        }
    }

    /// The odometer a drive went over: none where the two readings do not go with the km it logged (another car's, or
    /// one in another unit).
    fn went(&self) -> Option<(f64, f64)> {
        let (a, b) = self.odometer.0.zip(self.odometer.1)?;
        (b >= a && self.amount.is_none_or(|km| b - a <= km * 1.5 + LEAST_KM)).then_some((a, b))
    }
}

/// Whether a charge took anything: one with no energy and no gain in % or range is a charger's flicker, or an import's
/// empty row.
fn took_some(ch: &Charge) -> bool {
    let gained = |a: Option<f64>, b: Option<f64>| b.zip(a).map(|(b, a)| b - a);
    let took = [
        energy_added_of(ch).0,
        ch.energy_used_kwh,
        gained(ch.start_soc, ch.end_soc),
        gained(ch.start_range_km, ch.end_range_km),
    ];
    took.into_iter().flatten().any(|x| x > NOTHING)
}

/// The rows either side of `t` that `of` keeps: none where one side has none (a hole has two ends).
fn beside(shown: &[Row], t: u64, of: impl Fn(&Row) -> bool) -> Option<(&Row, &Row)> {
    let (before, after) = shown.split_at(shown.partition_point(|r| r.start < t));
    Some((before.iter().rev().find(|r| of(r))?, after.iter().find(|r| of(r))?))
}

/// Whether the odometer may have said `km` at `t`, by the shown drives beside it.
fn stood_at(shown: &[Row], t: u64, km: f64) -> bool {
    beside(shown, t, |r| !r.charge).is_none_or(|(p, n)| {
        p.odometer.1.is_none_or(|x| km >= x - SLACK_KM) && n.odometer.0.is_none_or(|x| km <= x + SLACK_KM)
    })
}

/// Whether `h` may be a copy of a shown row: a drive over km a shown drive went over (at any time: no km is driven
/// twice), a charge as one shown within [`TWIN_MS`] and at the same odometer.
fn copied(shown: &[Row], h: &Row) -> bool {
    let off = |a: Option<f64>, b: Option<f64>, by: f64| a.zip(b).map(|(a, b)| (a - b).abs() > by);
    if !h.charge {
        let Some((a, b)) = h.went() else { return true };
        let shares = |(x, y): (f64, f64)| y.min(b) - x.max(a) > SLACK_KM;
        return shown.iter().any(|r| !r.charge && r.went().is_some_and(shares));
    }
    shown.iter().any(|r| {
        let near = r.charge && r.tells && r.start.abs_diff(h.start) <= TWIN_MS;
        let elsewhere = || r.at.zip(h.at).is_some_and(|(a, b)| places::distance_m(a.0, a.1, b.0, b.1) > TWIN_M);
        let levels = || [off(r.soc.0, h.soc.0, TWIN_POINTS), off(r.soc.1, h.soc.1, TWIN_POINTS)];
        let energy = || off(r.amount, h.amount, TWIN_ENERGY * h.amount.unwrap_or_default());
        let differs = || match levels() {
            [Some(a), Some(b)] => a || b,
            [a, b] => a == Some(true) || b == Some(true) || energy() == Some(true),
        };
        // (the car drove between the two)
        let drove = || h.odometer.0.is_some_and(|km| !stood_at(shown, r.start, km));
        near && !elsewhere() && !drove() && !differs()
    })
}

/// Whether a drive's km are what the shown drives beside it leave open: more than the odometer of a car that stood still
/// may show.
fn drive_fits(shown: &[Row], h: &Row) -> bool {
    let Some((p, n)) = beside(shown, h.start, |r| !r.charge) else { return false };
    let (Some(from), Some(to), Some((a, b))) = (p.odometer.1, n.odometer.0, h.went()) else { return false };
    let within = a >= from - SLACK_KM && b <= to + SLACK_KM;
    within && to - from > STOOD_KM && b - a >= LEAST_KM && b - a <= to - from + SLACK_KM
}

/// Whether a charge raised the battery as the shown rows beside it say it rose, and where the odometer stood then.
fn charge_fits(shown: &[Row], h: &Row) -> bool {
    let Some((p, n)) = beside(shown, h.start, |r| r.tells) else { return false };
    // (a % and a range are never compared)
    let levels = |of: fn(&Row) -> Ends| Some([of(p).1?, of(h).0?, of(h).1?, of(n).0?]);
    let by_range = || levels(|r| r.range).map(|v| v.map(|km| km / KM_A_POINT));
    let Some([from, a, b, to]) = levels(|r| r.soc).or_else(by_range) else { return false };
    let drain = |t0: u64, t1: u64| SLACK_POINTS + DRAIN_POINTS * t1.saturating_sub(t0) as f64 / DAY_MS as f64;
    let within = a >= from - drain(p.end, h.start) && b <= to + drain(h.end, n.start);
    // (the battery did rise in between, by a good part of it: a copy may fit the slack where it stood level)
    let rose = b - a >= LEAST_RISE && to - from >= LEAST_RISE.max((b - a) / 2.0);
    let stood = h.odometer.0.is_none_or(|km| stood_at(shown, h.start, km));
    within && rose && stood
}

/// The rows of `hidden` that may be shown as far as the imports tell, by start (`shown`: the imports' rows that are):
/// whole ones no shown row touches, that are no copy of one. The time of each is then shown as its site has it, so one
/// with another hidden row starting in it is left out.
pub(super) fn candidates(shown: &[Row], mut hidden: Vec<Row>) -> Vec<Row> {
    hidden.sort_by_key(|h| (h.start, h.end));
    let starts: Vec<u64> = hidden.iter().map(|h| h.start).collect();
    let cover = joined_within(shown.iter().map(|r| (r.start, r.end)).collect(), 0);
    hidden.retain(|h| {
        let touched = cover.get(cover.partition_point(|s| s.1 <= h.start)).is_some_and(|s| s.0 < h.end);
        let whole = h.end - h.start >= LEAST_MS && h.amount.is_some_and(|x| x > 0.0);
        whole && !touched && starts_in(&starts, h.start, h.end) == 1 && !copied(shown, h)
    });
    hidden
}

/// The time around `h` in which a live row can say whether it is shown (`shown`: the imports' rows, by start).
pub(super) fn around(shown: &[Row], h: &Row) -> (u64, u64) {
    let (before, after) = shown.split_at(shown.partition_point(|r| r.start < h.start));
    let a = before.iter().rev().find(|r| !r.charge).map_or(h.start.saturating_sub(FAR_MS), |r| r.start);
    let b = after.iter().find(|r| !r.charge).map_or(h.end.saturating_add(FAR_MS), |r| r.end);
    (a.min(h.start.saturating_sub(TWIN_MS)), b.max(h.end.saturating_add(TWIN_MS)))
}

/// The spans of the [`candidates`] that are shown beside `shown` (the live rows too), in order and apart. The drives
/// first, as one may end the hole of a charge before it; each then counts as shown for the next.
pub(super) fn lone(mut shown: Vec<Row>, hidden: &[Row]) -> Vec<SiteSpan> {
    shown.sort_by_key(|r| (r.start, r.end));
    let mut out = Vec::new();
    for charges in [false, true] {
        for h in hidden.iter().filter(|h| h.charge == charges) {
            let Some(site) = h.site else { continue };
            let fits = if charges { charge_fits(&shown, h) } else { drive_fits(&shown, h) };
            if fits && !shown.iter().any(|r| r.start < h.end && h.start < r.end) && !copied(&shown, h) {
                shown.insert(shown.partition_point(|r| r.start < h.start), h.clone());
                out.push((h.start, h.end, site));
            }
        }
    }
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::ImportSite::{Teslafi as Tf, Teslamate as Tm};

    const H: u64 = HOUR_MS;

    /// A row of the hours `h` of a made-up day.
    fn row(site: ImportSite, charge: bool, h: (f64, f64), soc: (f64, f64), amount: f64) -> Row {
        let at = |x: f64| (x * H as f64) as u64 + 100 * DAY_MS;
        Row {
            start: at(h.0),
            end: at(h.1),
            site: Some(site),
            charge,
            odometer: (None, None),
            soc: (Some(soc.0), Some(soc.1)),
            range: (None, None),
            amount: Some(amount),
            tells: true,
            at: None,
        }
    }

    fn drive(site: ImportSite, h: (f64, f64), km: (f64, f64), soc: (f64, f64)) -> Row {
        Row { odometer: (Some(km.0), Some(km.1)), ..row(site, false, h, soc, km.1 - km.0) }
    }

    fn charge(site: ImportSite, h: (f64, f64), soc: (f64, f64)) -> Row {
        row(site, true, h, soc, (soc.1 - soc.0) * 0.7)
    }

    /// The hours at which rows of `hidden` are shown.
    fn shown_at(shown: &[Row], hidden: &[Row]) -> Vec<u64> {
        let c = candidates(shown, hidden.to_vec());
        lone(shown.to_vec(), &c).iter().map(|s| (s.0 - 100 * DAY_MS) / H).collect()
    }

    /// Two shown drives: 60 to 90 km and 60 to 90 % are open between them, from 9:00 to 18:00.
    fn a_hole() -> Vec<Row> {
        vec![drive(Tm, (8.0, 9.0), (0.0, 60.0), (75.0, 60.0)), drive(Tm, (18.0, 19.0), (90.0, 130.0), (90.0, 80.0))]
    }

    #[test]
    fn a_drive_and_a_charge_that_fill_the_hole_are_shown() {
        let d = drive(Tf, (12.0, 13.0), (60.1, 89.8), (60.0, 50.0));
        let ch = charge(Tf, (14.0, 16.0), (50.0, 90.0));
        assert_eq!(shown_at(&a_hole(), &[d.clone(), ch.clone()]), [12, 14]);
        // (without the drive the battery was at 60 % before: it still lies in what rose)
        assert_eq!(shown_at(&a_hole(), &[charge(Tf, (14.0, 16.0), (60.0, 91.0))]), [14]);
        // the charge before the drive: it fits once the drive after it is there
        let mut flat = a_hole();
        flat[1].soc.0 = Some(55.0);
        let first = charge(Tf, (10.0, 11.0), (60.0, 85.0));
        let then = drive(Tf, (12.0, 13.0), (60.0, 90.0), (85.0, 55.0));
        assert_eq!(shown_at(&flat, &[then, first]), [10, 12]);
        // two parts of one hole
        let parts = [(12.0, 60.0, 75.0), (14.0, 75.0, 90.0)];
        let parts = parts.map(|(h, a, b)| drive(Tf, (h, h + 1.0), (a, b), (60.0, 58.0)));
        assert_eq!(shown_at(&a_hole(), &parts), [12, 14]);
        // the same drive twice is shown once
        let again = Row { start: d.start + 2 * H, end: d.end + 2 * H, ..d.clone() };
        assert_eq!(shown_at(&a_hole(), &[d, again]), [12]);
    }

    #[test]
    fn a_drive_that_does_not_fit_or_does_not_say_stays_hidden() {
        let ok = drive(Tf, (12.0, 13.0), (60.0, 90.0), (60.0, 50.0));
        let hidden = |change: &dyn Fn(&mut Row)| {
            let mut d = ok.clone();
            change(&mut d);
            shown_at(&a_hole(), &[d]).is_empty()
        };
        assert!(!hidden(&|_| ()));
        assert!(hidden(&|d| d.odometer = (Some(0.0), Some(60.0))), "a copy at a wrong time");
        assert!(hidden(&|d| d.odometer = (Some(30.0), Some(60.0))), "a part of one");
        assert!(hidden(&|d| d.odometer = (Some(58.0), Some(90.0))), "more than the hole");
        assert!(hidden(&|d| d.odometer = (None, Some(90.0))), "no odometer");
        assert!(hidden(&|d| d.amount = None), "no distance");
        assert!(hidden(&|d| d.amount = Some(0.0)));
        assert!(hidden(&|d| d.end = d.start + 30_000), "seconds long");
        assert!(hidden(&|d| d.start -= 4 * H), "touches a shown drive");
        assert!(hidden(&|d| (d.start, d.end) = (d.start + 10 * H, d.end + 10 * H)), "nothing shown after it");
        // a hole no larger than what a car standing still may show
        let mut small = a_hole();
        small[1].odometer.0 = Some(61.0);
        assert!(shown_at(&small, &[drive(Tf, (12.0, 13.0), (60.0, 61.0), (60.0, 60.0))]).is_empty());
        // a drive beside it without an odometer says nothing of a hole
        let mut blind = a_hole();
        blind[0].odometer.1 = None;
        assert!(shown_at(&blind, std::slice::from_ref(&ok)).is_empty());
        // one beside it with a false odometer makes a hole anything fits in: km already shown stay shown once
        let mut odd = a_hole();
        odd.push(drive(Tm, (10.0, 11.0), (1.0, 2.0), (60.0, 60.0)));
        odd.sort_by_key(|r| r.start);
        assert!(shown_at(&odd, &[drive(Tf, (12.0, 13.0), (20.0, 50.0), (60.0, 50.0))]).is_empty());
        // another hidden row starting in its time would be shown with it
        assert!(shown_at(&a_hole(), &[ok, charge(Tf, (12.5, 12.6), (60.0, 60.0))]).is_empty());
    }

    #[test]
    fn a_charge_that_does_not_fit_or_does_not_say_stays_hidden() {
        let ok = charge(Tf, (12.0, 14.0), (60.0, 90.0));
        let with = |shown: &[Row], change: &dyn Fn(&mut Row)| {
            let mut ch = ok.clone();
            change(&mut ch);
            !shown_at(shown, &[ch]).is_empty()
        };
        let hole = a_hole();
        assert!(with(&hole, &|_| ()));
        assert!(!with(&hole, &|ch| ch.soc = (Some(40.0), Some(80.0))), "from below what was there");
        assert!(!with(&hole, &|ch| ch.soc = (Some(70.0), Some(97.0))), "to more than there was");
        assert!(!with(&hole, &|ch| ch.soc = (None, Some(90.0))), "no level");
        assert!(!with(&hole, &|ch| ch.amount = None), "no energy");
        assert!(!with(&hole, &|ch| ch.end = ch.start + 30_000), "seconds long");
        // the range says it where a % is missing
        let mut by_range = a_hole();
        (by_range[0].range, by_range[1].range) = ((None, Some(300.0)), (Some(450.0), None));
        assert!(with(&by_range, &|ch| (ch.soc, ch.range) = ((None, None), (Some(300.0), Some(450.0)))));
        // the battery did not rise there
        let mut level = a_hole();
        level[1].soc.0 = Some(60.0);
        assert!(!with(&level, &|_| ()));
        assert!(!with(&level, &|ch| ch.soc = (Some(59.0), Some(62.0))));
        // the odometer it was read at lies in the hole
        assert!(with(&hole, &|ch| ch.odometer = (Some(75.0), Some(75.0))));
        assert!(!with(&hole, &|ch| ch.odometer = (Some(40.0), Some(40.0))));
    }

    /// A % comes again and again: a charge as one shown the same day at the same spot is taken for its copy.
    #[test]
    fn a_charge_like_one_shown_near_it_stays_hidden() {
        let mut shown = a_hole();
        let mut twin = charge(Tm, (22.0, 24.0), (61.0, 90.0));
        twin.at = Some((-30.0, -140.0));
        shown.push(twin);
        let mut ch = charge(Tf, (12.0, 14.0), (60.0, 90.0));
        assert!(shown_at(&shown, std::slice::from_ref(&ch)).is_empty());
        ch.at = Some((-30.0, -140.0));
        assert!(shown_at(&shown, std::slice::from_ref(&ch)).is_empty());
        ch.at = Some((-31.0, -140.0));
        assert_eq!(shown_at(&shown, &[ch]), [12], "at another spot it is another charge");
        // one that says no level, after the car drove on: the odometer tells them apart
        let mut shown = a_hole();
        shown.push(Row { soc: (None, None), amount: None, ..charge(Tm, (22.0, 22.1), (0.0, 0.0)) });
        shown.push(drive(Tm, (30.0, 31.0), (130.0, 150.0), (90.0, 80.0)));
        let mut ch = charge(Tf, (12.0, 14.0), (60.0, 90.0));
        assert!(shown_at(&shown, std::slice::from_ref(&ch)).is_empty());
        ch.odometer = (Some(75.0), Some(75.0));
        assert_eq!(shown_at(&shown, std::slice::from_ref(&ch)), [12]);
        // where it stood at the later one, that one may be its copy
        ch.odometer = (Some(130.0), Some(130.0));
        assert!(shown_at(&shown, &[ch]).is_empty());
    }
}
