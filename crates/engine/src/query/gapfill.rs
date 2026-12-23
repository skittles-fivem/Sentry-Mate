//! Import gap filling at read time ([`timeline::gapfill`]): where the live inputs (SMO, the Tesla API, TeslaFi's API)
//! all have nothing for a value at a time, the import shown for that time fills it, labelled as imported. Priority
//! SMO > the Tesla API > TeslaFi's API > the chosen import (TeslaMate's or TeslaFi's, one per span:
//! [`super::system::Sites`]).
//!
//! Only with `source=all` (asking for one source shows that source alone), and only while the car's setting (else
//! the server's, on by default) says so. Drives, charges and states still come from one source per span: a live row
//! gets only its null values from the import, never a second row, and never its distance, energy or cost, so totals
//! do not change. Filled values are named in the answers' `value_sources` (and the import in `sources`).

use super::system::Sites;
use super::{QResult, SourceFilter, SourceRef, Sources};
use crate::Engine;
use model::{CarId, Charge, Drive, ImportSite, Origin, Position, Sample, Source, Stream};
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

const DAY: u64 = 86_400_000;

/// Days of import samples kept read at once (a list walks its rows in time order), unless told
/// ([`Gaps::for_days_apart`]).
const KEPT_DAYS: usize = 6;

/// A site's day of samples, kept read.
type Kept = ((ImportSite, u64), Rc<Vec<Sample>>);

/// Where live drives without a start position started, as the import has it (by a key of the drive as stored; `None`:
/// it has none either): kept in memory while the car's imported data and [`Gaps::key`] stay the same, as finding one
/// reads a day or two of import samples and the counts of the places go through every drive.
type Starts = Mutex<HashMap<u64, Option<Position>>>;

/// The start and end odometer of live drives without one of them, as the import fills them, kept as [`Starts`]: the
/// car's odometer series is made again after every live write.
type Odometers = Mutex<HashMap<u64, (Option<f64>, Option<f64>)>>;

/// Starts (and odometers) kept per car at most; past it they are all found again.
const STARTS_KEPT: usize = 20_000;

/// Which values of an answer came from an import: field → the imports that gave it (`value_sources`).
pub type ValueSources = BTreeMap<String, Vec<SourceRef>>;

/// A car's import gap filling for one answer.
pub(crate) struct Gaps<'e> {
    e: &'e Engine,
    car: CarId,
    /// Values are filled (else the imports are only read, for a series' seconds where live history has none).
    on: bool,
    sites: Sites,
    /// Each import site's sample days (UTC day starts).
    days: Vec<(ImportSite, BTreeSet<u64>)>,
    kept: RefCell<Vec<Kept>>,
    /// How many of them at most.
    keep: usize,
    /// Only the asked part of a day is read, and none kept here ([`Gaps::for_kept_windows`]).
    asked_only: bool,
    /// The kept starts ([`Gaps::start_of`]), once asked for.
    starts: OnceCell<Arc<Starts>>,
    /// The kept odometers ([`Gaps::odometers`]), once asked for.
    odometers: OnceCell<Arc<Odometers>>,
}

impl<'e> Gaps<'e> {
    /// Filling for an answer with `filter` (`source=`): on only for `source=all`, while the car's setting says so,
    /// for a car with imported samples.
    pub(crate) fn new(e: &'e Engine, car: CarId, filter: Option<SourceFilter>) -> QResult<Gaps<'e>> {
        let mut g = Gaps {
            e,
            car,
            on: false,
            sites: Sites::default(),
            days: Vec::new(),
            kept: RefCell::default(),
            keep: KEPT_DAYS,
            asked_only: false,
            starts: OnceCell::new(),
            odometers: OnceCell::new(),
        };
        if filter.is_some() {
            return Ok(g);
        }
        // (the import sites' days change only with imported points)
        let days = e.memo(car, "import-sample-days", crate::memo::On::Imported, 0, || -> QResult<_> {
            let mut out = Vec::new();
            for site in ImportSite::ALL {
                let d: BTreeSet<u64> = e
                    .db()
                    .days_past_damage::<Sample>(car, Stream::of_site(site))?
                    .into_iter()
                    .map(|d| d.start_ms)
                    .collect();
                if !d.is_empty() {
                    out.push((site, d));
                }
            }
            Ok(out)
        })?;
        g.days = days.as_ref().clone();
        if g.days.is_empty() {
            return Ok(g);
        }
        g.sites = Sites::new(e, car)?;
        g.on = super::fleet::gap_fill_on(e, car)?;
        Ok(g)
    }

    /// This filling for a thread that works out whole days mostly not beside each other: only the days one of them
    /// reads are kept (its own and those its margin reaches, of each import), as each holds a day of whole samples.
    pub(crate) fn for_days_apart(mut self) -> Gaps<'e> {
        let margin = usize::try_from(self.e.inner.opts.fuse.margin_ms().div_ceil(DAY)).unwrap_or(1);
        self.keep = (self.days.len() * (1 + 2 * margin)).clamp(1, KEPT_DAYS);
        self
    }

    /// This filling for work under [`db::keeping_days`], which keeps the days it reads decoded, cut to the work's own
    /// windows and limited in bytes: the import is read by the same windows as the live data, no whole day of it.
    pub(crate) fn for_kept_windows(mut self) -> Gaps<'e> {
        self.asked_only = true;
        self
    }

    /// Takes the choices as they are now (whether values are filled, which import shows where): a thread works out
    /// many days with one of these, and a choice changed and changed back since it was made must not be in the days
    /// after.
    pub(crate) fn renew(&mut self, filter: Option<SourceFilter>) -> QResult<()> {
        let now = Gaps::new(self.e, self.car, filter)?;
        (self.on, self.sites, self.days) = (now.on, now.sites, now.days);
        self.starts = OnceCell::new();
        self.odometers = OnceCell::new();
        Ok(())
    }

    /// A key of what the filling rests on besides the imported samples themselves (whether it is on, which import
    /// shows where, the import days): with the car's imported data version, what a kept fill was made from.
    pub(crate) fn key(&self) -> u64 {
        self.key_over(0, u64::MAX)
    }

    /// [`Self::key`] for a fill that reads the imports in `[a, b)` alone: a lone row elsewhere ([`super::lone`]) leaves
    /// it as it is.
    pub(crate) fn key_over(&self, a: u64, b: u64) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.on, &self.sites.over(a, b), &self.days, crate::guarding::IMPORTS_JUDGED).hash(&mut h);
        h.finish()
    }

    /// Whether values are filled.
    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    /// One site's samples of a UTC day (read once, a few days kept). A damaged one has none: what the other days fill
    /// is filled. It is not kept, so each answer that asks for it meets the damage ([`db::Db::damage_met`]).
    fn day(&self, site: ImportSite, day: u64) -> QResult<Rc<Vec<Sample>>> {
        if let Some((_, v)) = self.kept.borrow().iter().find(|(k, _)| *k == (site, day)) {
            return Ok(v.clone());
        }
        let met = self.e.db().damage_met(self.car);
        let pts = match self.e.points_read(self.car, Stream::of_site(site), day, day + DAY) {
            Err(err) if err.is_damage() => return Ok(Rc::default()),
            pts => pts?,
        };
        let v = Rc::new(pts);
        // (nor one that was judged without a damaged day beside it)
        if self.e.db().damage_met(self.car) != met {
            return Ok(v);
        }
        let mut kept = self.kept.borrow_mut();
        if kept.len() >= self.keep {
            kept.remove(0);
        }
        kept.push(((site, day), v.clone()));
        Ok(v)
    }

    /// Each import site's samples in `[a, b)` that are shown (where both imports cover a span, the chosen one's
    /// only), TeslaMate's first; sites with none are left out. A damaged day of an import gives none.
    pub(crate) fn import(&self, a: u64, b: u64) -> QResult<Vec<(ImportSite, Vec<Sample>)>> {
        let mut out = Vec::new();
        if a >= b {
            return Ok(out);
        }
        for (site, days) in &self.days {
            let mut pts = Vec::new();
            if self.asked_only {
                if days.range(a / DAY * DAY..b).next().is_some() {
                    pts = self.e.points_read_past_damage(self.car, Stream::of_site(*site), a, b)?;
                    pts.retain(|p| self.sites.shows(*site, p.t_ms));
                }
                if !pts.is_empty() {
                    out.push((*site, pts));
                }
                continue;
            }
            for &d in days.range(a / DAY * DAY..b) {
                pts.extend(
                    self.day(*site, d)?
                        .iter()
                        .filter(|p| p.t_ms >= a && p.t_ms < b && self.sites.shows(*site, p.t_ms))
                        .cloned(),
                );
            }
            if !pts.is_empty() {
                out.push((*site, pts));
            }
        }
        Ok(out)
    }

    /// Fills a live drive's null values (its row is otherwise as stored): `(field, site)` of each value filled,
    /// the API's field names. An import's day that is damaged fills nothing, the others what they have.
    pub(crate) fn drive(&self, d: &mut Drive) -> QResult<Filled> {
        if !self.on || d.source != Source::Live || !drive_lacks(d) {
            return Ok(Filled::default());
        }
        let p = &self.e.inner.opts.fuse;
        let m = p.margin_ms();
        let mut out = Filled::default();
        for (site, pts) in self.import(d.start_ms.saturating_sub(m), d.end_ms.saturating_add(m + 1))? {
            for f in timeline::gapfill::fill_drive(d, &pts, p) {
                out.0.push((drive_word(f), site));
            }
        }
        Ok(out)
    }

    /// Where a drive started: its own position, else the one [`Self::drive`] fills (the import is read only for a
    /// drive that has none).
    pub(crate) fn start_of<'a>(&self, d: &'a Drive) -> QResult<Option<Cow<'a, Position>>> {
        if d.start.is_some() || !self.on || d.source != Source::Live {
            return Ok(d.start.as_ref().map(Cow::Borrowed));
        }
        let starts = self.starts()?;
        let key = crate::memo::key(d);
        if let Some(p) = starts.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Ok(p.clone().map(Cow::Owned));
        }
        let met = self.e.db().damage_met(self.car);
        let mut filled = d.clone();
        self.drive(&mut filled)?;
        // (one looked for past a damaged import day is not kept)
        if self.e.db().damage_met(self.car) == met {
            let mut m = starts.lock().unwrap_or_else(PoisonError::into_inner);
            if m.len() >= STARTS_KEPT {
                m.clear();
            }
            m.insert(key, filled.start.clone());
        }
        Ok(filled.start.map(Cow::Owned))
    }

    fn starts(&self) -> QResult<Arc<Starts>> {
        if let Some(s) = self.starts.get() {
            return Ok(s.clone());
        }
        let s = self.e.memo(self.car, "drive-starts-filled", crate::memo::On::Imported, self.key(), || {
            Ok::<_, super::QueryError>(Starts::default())
        })?;
        Ok(self.starts.get_or_init(|| s).clone())
    }

    /// Gives a live drive without its start or end odometer the ones [`Self::drive`] fills, and nothing else: the
    /// import is read once for a drive, not again after every live write.
    pub(crate) fn odometers(&self, d: &mut Drive) -> QResult<()> {
        let whole = d.start_odometer_km.is_some() && d.end_odometer_km.is_some();
        if whole || !self.on || d.source != Source::Live {
            return Ok(());
        }
        let kept = self.odometers_kept()?;
        let key = crate::memo::key(d);
        let had = kept.lock().unwrap_or_else(PoisonError::into_inner).get(&key).copied();
        let found = if let Some(k) = had {
            k
        } else {
            let met = self.e.db().damage_met(self.car);
            let mut filled = d.clone();
            self.drive(&mut filled)?;
            let k = (filled.start_odometer_km, filled.end_odometer_km);
            // (nor one looked for past a damaged import day)
            if self.e.db().damage_met(self.car) == met {
                let mut m = kept.lock().unwrap_or_else(PoisonError::into_inner);
                if m.len() >= STARTS_KEPT {
                    m.clear();
                }
                m.insert(key, k);
            }
            k
        };
        (d.start_odometer_km, d.end_odometer_km) = found;
        Ok(())
    }

    fn odometers_kept(&self) -> QResult<Arc<Odometers>> {
        if let Some(s) = self.odometers.get() {
            return Ok(s.clone());
        }
        let s = self.e.memo(self.car, "drive-odometers-filled", crate::memo::On::Imported, self.key(), || {
            Ok::<_, super::QueryError>(Odometers::default())
        })?;
        Ok(self.odometers.get_or_init(|| s).clone())
    }

    /// Fills a live charge's null values, as [`Self::drive`].
    pub(crate) fn charge(&self, c: &mut Charge) -> QResult<Filled> {
        if !self.on || c.source != Source::Live || !charge_lacks(c) {
            return Ok(Filled::default());
        }
        let p = &self.e.inner.opts.fuse;
        let m = p.margin_ms();
        let mut out = Filled::default();
        for (site, pts) in self.import(c.start_ms.saturating_sub(m), c.end_ms.saturating_add(m + 1))? {
            for f in timeline::gapfill::fill_charge(c, &pts, p) {
                out.0.push((charge_word(f), site));
                if f == "position" && c.position.as_ref().is_some_and(|x| x.odometer_km.is_some()) {
                    out.0.push(("odometer_km", site));
                }
            }
        }
        Ok(out)
    }

    /// Live samples of `[a, b)` (fused, in order) with the values the import fills while filling is on, and the
    /// import's own seconds outside their coverage when `own` asks for them (`own` is taken only while filling is
    /// on unless [`Own::Always`]: a series shows the import where there is no live history whatever the switch says).
    /// Where a live value still holds (its hold time, as the Tesla API's fills SMO's), an import second never shows
    /// another one for that field; with filling off it is left out there altogether.
    pub(crate) fn samples(&self, live: Vec<Sample>, a: u64, b: u64, cover_ms: u64, own: Own) -> QResult<Given> {
        let (own, values) = match own {
            Own::Always => (true, self.on),
            Own::WhenOn => (self.on, self.on),
        };
        if !own && !values {
            return Ok(Given { samples: live, masks: Vec::new() });
        }
        let p = &self.e.inner.opts.fuse;
        let m = p.margin_ms();
        let mut cur = live;
        let mut masks: Vec<(u64, ImportSite, u64)> = Vec::new();
        for (site, pts) in self.import(a.saturating_sub(m), b.saturating_add(m))? {
            let how = timeline::gapfill::How { cover_ms, own, values };
            let f = timeline::gapfill::fill(&cur, &pts, p, how);
            masks.extend(f.filled.iter().map(|(t, mk)| (*t, site, *mk)));
            masks.extend(f.own.iter().map(|t| (*t, site, u64::MAX)));
            cur = f.samples;
        }
        cur.retain(|s| s.t_ms >= a && s.t_ms < b);
        masks.sort_by_key(|x| x.0);
        Ok(Given { samples: cur, masks })
    }
}

/// When the import's own seconds join live samples ([`Gaps::samples`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Own {
    /// Whatever the switch says (a series: the import is shown where there is no live history).
    Always,
    /// Only while filling is on (a drive's track gap).
    WhenOn,
}

/// The values a row got from an import: `(field, site)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Filled(pub Vec<(&'static str, ImportSite)>);

impl Filled {
    /// `value_sources` of the filled fields.
    pub(crate) fn value_sources(&self) -> ValueSources {
        let mut out = ValueSources::new();
        for (f, site) in &self.0 {
            let r = SourceRef::from(Origin::Import(*site));
            let v = out.entry((*f).to_string()).or_default();
            if !v.contains(&r) {
                v.push(r);
            }
        }
        out
    }

    /// The row's sources with the imports that filled it added (its old `source` word kept: the row is still its
    /// own source's).
    pub(crate) fn sources(&self, from: &Sources) -> Sources {
        let mut origins: Vec<Origin> = from.sources.iter().filter_map(origin_of).collect();
        for (_, site) in &self.0 {
            let o = Origin::Import(*site);
            if !origins.contains(&o) {
                origins.push(o);
            }
        }
        Sources { source: from.source, sources: super::source_refs(&origins), source_label: Origin::label_of(&origins) }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The origin a source ref names.
fn origin_of(r: &SourceRef) -> Option<Origin> {
    match r.kind {
        "import" => r.site.and_then(ImportSite::from_word).map(Origin::Import),
        // a live input's own word (`smo`, `tesla_api`, `teslafi_api`, `teslamate_local`)
        k => model::Input::ALL.into_iter().map(Origin::from).find(|o| o.kind() == k),
    }
}

/// Filled samples and, by time, the values each import gave: `(t_ms, site, mask)` (mask bits of
/// [`timeline::gapfill::slot_names`]; all bits for one of the import's own seconds).
#[derive(Debug, Clone, Default)]
pub(crate) struct Given {
    pub samples: Vec<Sample>,
    pub masks: Vec<(u64, ImportSite, u64)>,
}

impl Given {
    /// The sites (and their masks) that gave values to the second at `t`.
    pub(crate) fn at(&self, t: u64) -> &[(u64, ImportSite, u64)] {
        let i = self.masks.partition_point(|m| m.0 < t);
        let j = self.masks.partition_point(|m| m.0 <= t);
        &self.masks[i..j]
    }
}

fn drive_lacks(d: &Drive) -> bool {
    // (never its end: a live drive without one is one whose data stopped, [`timeline::gapfill::fill_drive`])
    d.start.is_none()
        || d.start_odometer_km.is_none()
        || d.end_odometer_km.is_none()
        || d.start_soc.is_none()
        || d.end_soc.is_none()
        || d.start_range_km.is_none()
        || d.end_range_km.is_none()
        || d.outside_temp_avg_c.is_none()
        || d.inside_temp_avg_c.is_none()
        || d.ascent_m.is_none() && d.descent_m.is_none()
}

fn charge_lacks(c: &Charge) -> bool {
    c.position.is_none()
        || c.start_soc.is_none()
        || c.end_soc.is_none()
        || c.start_range_km.is_none()
        || c.end_range_km.is_none()
        || c.outside_temp_avg_c.is_none()
        || c.battery_temp_avg_c.is_none()
}

/// A drive field's name in the API.
fn drive_word(f: &'static str) -> &'static str {
    match f {
        "start_soc" => "start_soc_pct",
        "end_soc" => "end_soc_pct",
        "outside_temp_avg_c" => "outside_avg_c",
        "inside_temp_avg_c" => "cabin_avg_c",
        "ascent_m" => "climb_m",
        other => other,
    }
}

/// A charge field's name in the API.
fn charge_word(f: &'static str) -> &'static str {
    match f {
        "start_soc" => "start_soc_pct",
        "end_soc" => "end_soc_pct",
        "outside_temp_avg_c" => "outside_avg_c",
        "battery_temp_avg_c" => "battery_avg_c",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A thread that works out whole days not beside each other keeps only the import days one of them reads.
    #[test]
    fn filling_for_days_apart_keeps_fewer_import_days_and_reads_the_same() {
        use super::super::dayparts::tests::{a_car, engine};
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        let pts: Vec<Sample> =
            (0..240).map(|h| Sample { t_ms: day0 + h * DAY / 24, soc: Some(h as f64), ..Sample::default() }).collect();
        e.db().write_points(car, Source::Teslamate, day0, day0 + 10 * DAY, &pts).unwrap();
        let (usual, apart) = (Gaps::new(&e, car, None).unwrap(), Gaps::new(&e, car, None).unwrap().for_days_apart());
        for d in 0..10 {
            let (a, b) = (day0 + d * DAY, day0 + (d + 1) * DAY);
            let got = apart.import(a, b).unwrap();
            assert_eq!(got, usual.import(a, b).unwrap());
            assert_eq!(got[0].1.len(), 24);
        }
        assert_eq!(usual.kept.borrow().len(), 6);
        assert_eq!(apart.kept.borrow().len(), 3);
    }

    /// Under `db::keeping_days` the import is read by the windows asked for: the same samples, and no whole day kept
    /// here.
    #[test]
    fn filling_in_kept_windows_reads_the_same_and_keeps_no_day() {
        use super::super::dayparts::tests::{a_car, engine};
        let (_dir, e) = engine();
        let car = a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        let minute = DAY / 1440;
        // (the third day has nothing)
        for d in [0, 1, 3] {
            let from = day0 + d * DAY;
            let pts: Vec<Sample> = (0..1440)
                .map(|m| Sample { t_ms: from + m * minute, soc: Some((m % 100) as f64), ..Sample::default() })
                .collect();
            e.db().write_points(car, Source::Teslamate, from, from + DAY, &pts).unwrap();
        }
        let usual = Gaps::new(&e, car, None).unwrap();
        let asked = Gaps::new(&e, car, None).unwrap().for_kept_windows();
        // two on one day, one over midnight, one into the day with nothing, one on it, one outside the windows kept
        let hour = 60 * minute;
        let reads: Vec<(u64, u64)> = [(2, 3), (20, 21), (47, 50), (60, 61), (95, 97), (30, 31)]
            .map(|(a, b)| (day0 + a * hour + 7, day0 + b * hour))
            .to_vec();
        db::keeping_days(reads[..5].to_vec(), 1 << 20, || {
            for _ in 0..2 {
                for &(a, b) in &reads {
                    assert_eq!(asked.import(a, b).unwrap(), usual.import(a, b).unwrap(), "{a} to {b}");
                }
            }
        });
        assert_eq!(asked.import(reads[0].0, reads[0].1).unwrap()[0].1.len(), 59);
        assert!(asked.import(reads[3].0, reads[3].1).unwrap().is_empty());
        assert!(asked.kept.borrow().is_empty());
        assert!(asked.import(5, 5).unwrap().is_empty());
    }

    #[test]
    fn filled_rows_keep_their_word_and_name_the_import() {
        let row = Sources::of(Source::Live, model::Inputs::SMO);
        let f = Filled(vec![("outside_avg_c", ImportSite::Teslamate), ("climb_m", ImportSite::Teslamate)]);
        let s = f.sources(&row);
        assert_eq!(s.source, "can");
        assert_eq!(s.source_label, "Data from SMO; imported from TeslaMate");
        let v = f.value_sources();
        assert_eq!(v.len(), 2);
        assert_eq!(v["outside_avg_c"][0].label, "Imported from TeslaMate");
        assert!(Filled::default().sources(&row) == row && Filled::default().is_empty());
    }
}
