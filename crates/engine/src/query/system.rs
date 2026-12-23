//! Overlaps between imported and CAN history and between two imports, a car's logs and their check results, `/cars/{car}/health`,
//! `/cars/{car}/storage`, and the engine's own figures for `/system/health`.

use super::lone::{self, Row, SiteSpan};
use super::{List, Paging, Period, QResult, QueryError, Scoped, SourceFilter, car_of, paginate, scoped};
use crate::records::{self, NS, Outcome};
use crate::{Engine, now_ms};
use db::StateRow;
use model::{CarId, ImportSite, Inputs, Source, State};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Which side of an overlap a span shows: of live and imported history `can` or `teslamate` (the imported side), of
/// two imports the site (`teslamate` or `teslafi`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flip {
    pub start_ms: u64,
    pub end_ms: u64,
    pub shown: String,
}

impl Flip {
    /// Whether this choice was made for a span that meets `[a, b)`: a span keeps its choice when a later import
    /// moves its start or end (and with it its id), so a choice is matched by the time it covers, not its start.
    fn meets(&self, a: u64, b: u64) -> bool {
        self.start_ms < b.max(a.saturating_add(1)) && a < self.end_ms.max(self.start_ms.saturating_add(1))
    }
}

/// The latest choice made for a span that meets `[a, b)`.
fn chosen_for(chosen: &[Flip], a: u64, b: u64) -> Option<&Flip> {
    chosen.iter().rev().find(|f| f.meets(a, b))
}

fn flips(e: &Engine, car: CarId) -> QResult<Vec<Flip>> {
    Ok(records::get(e.db(), NS, &format!("car/{car}/overlaps"))?.unwrap_or_default())
}

/// The sites chosen for spans both imports cover (`car/{car}/import-overlaps`), and how often a car's overlap choices
/// (of either kind) were changed: the rows' `version` is one more.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Choices {
    changes: u64,
    sites: Vec<Flip>,
}

fn choices(e: &Engine, car: CarId) -> QResult<Choices> {
    Ok(records::get(e.db(), NS, &format!("car/{car}/import-overlaps"))?.unwrap_or_default())
}

/// The import site shown in each span both imports cover (by start, apart): elsewhere every site's rows are shown.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Sites {
    spans: Vec<SiteSpan>,
    /// The drives and charges that only the site not shown there has, each its own time (by start, apart): shown too,
    /// where they fill a hole ([`super::lone`]). No row of the site shown starts in one.
    lone: Vec<SiteSpan>,
}

// (what is kept on disk goes by these two: with no lone rows they are what they were before there were any)
impl std::fmt::Debug for Sites {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut t = f.debug_tuple("Sites");
        t.field(&self.spans);
        if !self.lone.is_empty() {
            t.field(&self.lone);
        }
        t.finish()
    }
}

impl std::hash::Hash for Sites {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.spans.hash(h);
        if !self.lone.is_empty() {
            self.lone.hash(h);
        }
    }
}

/// The site of the span `t` is in.
fn site_at(spans: &[SiteSpan], t: u64) -> Option<ImportSite> {
    spans.get(spans.partition_point(|s| s.1 <= t)).filter(|s| s.0 <= t).map(|s| s.2)
}

impl Sites {
    pub(crate) fn new(e: &Engine, car: CarId) -> QResult<Sites> {
        let ch = choices(e, car)?;
        let im = imports(e, car, &ch.sites)?;
        let spans = im.pairs.iter().map(|p| (p.start_ms, p.end_ms, p.shown)).collect();
        if im.hidden.is_empty() {
            return Ok(Sites { spans, lone: Vec::new() });
        }
        // (a live row written later may be the one the import's copies)
        let flipped = flipped_spans(e, car)?;
        let lone =
            e.memo(car, "import-lone", crate::memo::On::Rows, crate::memo::key(&(&ch.sites, &flipped)), || {
                let im = imports(e, car, &ch.sites)?;
                lone_beside_live(e, car, &im, &flipped)
            })?;
        Ok(Sites { spans, lone: lone.to_vec() })
    }

    /// Whether a row or point of `site` at `t` is shown.
    pub(crate) fn shows(&self, site: ImportSite, t: u64) -> bool {
        site_at(&self.lone, t).or_else(|| site_at(&self.spans, t)).is_none_or(|s| s == site)
    }

    pub(crate) fn keeps(&self, source: Source, t: u64) -> bool {
        source.site().is_none_or(|site| self.shows(site, t))
    }

    /// Whether `source` is shown at `a`, at `b`, or in a span both imports cover anywhere between them. (A lone drive
    /// or charge in there shows itself, not what else its site says of the time.)
    pub(crate) fn keeps_within(&self, source: Source, a: u64, b: u64) -> bool {
        source.site().is_none_or(|site| {
            [a, b].iter().any(|&t| site_at(&self.spans, t).is_none_or(|s| s == site))
                || self.spans.iter().any(|s| s.2 == site && s.0 <= b && s.1 > a)
        })
    }

    /// These with only the lone rows that meet `[a, b)`: what an answer over that time rests on.
    pub(crate) fn over(&self, a: u64, b: u64) -> Sites {
        let lone = self.lone.iter().copied().filter(|s| s.0 < b && s.1 > a).collect();
        Sites { spans: self.spans.clone(), lone }
    }

    pub(crate) fn has_lone(&self) -> bool {
        !self.lone.is_empty()
    }
}

/// What the car's two imports say of the time both cover, kept while the imports and the choices stay the same (it may
/// read every position both have there).
struct Imports {
    pairs: Vec<Pair>,
    /// The hidden rows that may be shown ([`lone::candidates`]), and with any the rows shown, by start.
    hidden: Vec<Row>,
    shown: Vec<Row>,
}

fn imports(e: &Engine, car: CarId, chosen: &[Flip]) -> QResult<std::sync::Arc<Imports>> {
    e.memo(car, "import-sites", crate::memo::On::Imported, crate::memo::key(&chosen), || {
        let (pairs, mut rows) = import_pairs(e, car, chosen)?;
        rows.sort_by_key(|r| (r.start, r.end));
        let spans: Vec<SiteSpan> = pairs.iter().map(|p| (p.start_ms, p.end_ms, p.shown)).collect();
        let (hidden, shown): (Vec<Row>, Vec<Row>) =
            rows.into_iter().partition(|r| site_at(&spans, r.start).is_some_and(|s| r.site != Some(s)));
        let mut hidden = lone::candidates(&shown, hidden);
        // (a side the owner chose is shown alone)
        hidden.retain(|h| !pairs.iter().any(|p| p.by_hand && p.start_ms <= h.start && h.start < p.end_ms));
        let shown = if hidden.is_empty() { Vec::new() } else { shown };
        Ok(Imports { pairs, hidden, shown })
    })
}

/// The hidden rows of `im` that are shown, the car's live rows beside them taken in: one that is a live row's too, or
/// does not fit between the live rows, is not. (A live row hidden as its span shows the imported side says nothing:
/// `flipped`, [`flipped_spans`].)
fn lone_beside_live(e: &Engine, car: CarId, im: &Imports, flipped: &[(u64, u64)]) -> QResult<Vec<SiteSpan>> {
    let mut shown = im.shown.clone();
    for (a, b) in joined_within(im.hidden.iter().map(|h| lone::around(&im.shown, h)).collect(), 0) {
        let mut add = |r: Row| {
            if !flipped.iter().any(|f| f.0 <= r.start && r.start < f.1) {
                shown.push(r);
            }
            Ok(true)
        };
        let live = Some(Source::Live);
        super::reports::overlapping::<model::Drive>(e, car, a, b, live, false, |d| add(Row::of_drive(&d)))?;
        super::reports::overlapping::<model::Charge>(e, car, a, b, live, false, |ch| add(Row::of_charge(&ch)))?;
    }
    let lone = lone::lone(shown, &im.hidden);
    let is_lone = |h: &&Row| h.charge && lone.binary_search_by_key(&h.start, |s| s.0).is_ok();
    price_lone(e, car, im.hidden.iter().filter(is_lone).map(|h| h.start).collect());
    Ok(lone)
}

/// Has the lone charges that were not shown before (`starts`: all there are now) priced at their places: a row written
/// beside one, at a time of its own, may be what shows it.
fn price_lone(e: &Engine, car: CarId, starts: Vec<u64>) {
    let before = crate::lock(&e.inner.lone_charges).insert(car, starts.clone()).unwrap_or_default();
    for t in starts.into_iter().filter(|t| !before.contains(t)) {
        e.place_costs_in(car, t, t.saturating_add(1));
    }
}

/// Whether a row is shown: with `source=all` an imported row inside CAN history is hidden (CAN wins), unless that
/// overlap was flipped to show the imported side; where both imports cover the same time only one site's rows are
/// shown (with `source=all` and `source=import`), and what only the other one has ([`super::lone`]).
pub(crate) struct Shown {
    filter: Option<SourceFilter>,
    coverage: Vec<(u64, u64)>,
    flips: Vec<Flip>,
    sites: Sites,
}

impl Shown {
    /// A key of what it shows (a kept answer built with it rests on it).
    pub(crate) fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", self.filter).hash(&mut h);
        self.coverage.hash(&mut h);
        self.sites.hash(&mut h);
        crate::memo::key(&self.flips).hash(&mut h);
        h.finish()
    }

    pub(crate) fn new(e: &Engine, car: CarId, filter: Option<SourceFilter>) -> QResult<Shown> {
        let sites = match filter {
            None | Some(SourceFilter::Import(None)) => Sites::new(e, car)?,
            Some(_) => Sites::default(),
        };
        let imported = e.db().entry(car)?.is_some_and(|x| {
            let t = &x.summary.tally.teslamate;
            t.drives > 0 || t.charges > 0 || x.summary.tally.states > 0 && t.drives + t.charges > 0
        });
        if filter.is_some() || !imported {
            return Ok(Shown { filter, coverage: Vec::new(), flips: Vec::new(), sites });
        }
        Ok(Shown { filter, coverage: imported_coverage(e, car)?.to_vec(), flips: flips(e, car)?, sites })
    }

    /// Where a lone row starts or ends next after `t` (`u64::MAX`: nowhere): the import shown changes there.
    pub(crate) fn lone_edge_after(&self, t: u64) -> u64 {
        let lone = &self.sites.lone;
        lone.get(lone.partition_point(|s| s.1 <= t)).map_or(u64::MAX, |s| if s.0 > t { s.0 } else { s.1 })
    }

    /// Whether a row of `source` from `inputs`, starting at `t`, is shown.
    pub(crate) fn keep(&self, source: Source, inputs: Inputs, t: u64) -> bool {
        if let Some(f) = self.filter {
            return f.keeps(source, inputs) && self.sites.keeps(source, t);
        }
        // the CAN span `t` is in, and the choice made for it (matched by the time it covers, as the list does)
        let i = self.coverage.partition_point(|s| s.1 <= t);
        let span = self.coverage.get(i).filter(|s| s.0 <= t);
        let flipped = span.and_then(|s| chosen_for(&self.flips, s.0, s.1)).map(|f| f.shown.as_str());
        match source {
            Source::Live => flipped != Some("teslamate"),
            Source::Teslamate | Source::Teslafi => {
                (span.is_none() || flipped == Some("teslamate")) && self.sites.keeps(source, t)
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Counts {
    pub drives: u64,
    pub charges: u64,
}

/// Each import site's drives and charges in a span.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SiteCounts {
    pub teslamate: Counts,
    pub teslafi: Counts,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Overlap {
    /// `overlap:<start_ms>` (live and imported history) or `imports:<start_ms>` (two imports).
    pub id: String,
    /// `live` (live and imported history both exist) or `imports` (both import sites have rows).
    pub kind: &'static str,
    pub start_ms: u64,
    pub end_ms: u64,
    /// `can` or `teslamate` (the old words, kept for one release; `teslamate` is any imported side).
    pub shown: String,
    /// `live`, or the imported side: `import:teslamate`, `import:teslafi` (`import` when both are in a `live` span:
    /// which one shows there is the `imports` span's choice).
    pub shown_source: String,
    /// What the span shows when no one chose: `live`, or (an `imports` span) the import with more data.
    pub default_source: String,
    /// Why that import: `more_drives_and_charges`, `more_samples`, or `tie` (TeslaMate's then); null on a `live`
    /// span.
    pub default_reason: Option<&'static str>,
    /// The live side's counts (`can` is the same, kept for one release).
    pub live: Counts,
    /// The imported side's counts as the lists show it: each real drive and charge once (where both imports cover
    /// the time, the shown site's rows; each site's own are in `sites`). `teslamate` is the same, kept for one release.
    pub imported: Counts,
    /// Each import site's counts.
    pub sites: SiteCounts,
    pub can: Counts,
    pub teslamate: Counts,
    /// The sides, live first.
    pub sources: Vec<super::SourceRef>,
    /// The car's overlap choices' version: a PATCH may send it, and one sent stale is refused.
    pub version: u64,
}

impl Overlap {
    fn settle_words(&mut self) {
        // the imported side by its site (`import:teslamate`, `import:teslafi`), `import` when both sites are in it
        let sites: Vec<&str> = self.sources.iter().filter_map(|s| s.site).collect();
        if self.kind == "live" {
            self.shown_source = match (self.shown == "teslamate", sites.as_slice()) {
                (false, _) => "live".to_string(),
                (true, [one]) => format!("import:{one}"),
                (true, _) => "import".to_string(),
            };
        }
        self.live = self.can.clone();
        self.imported = self.teslamate.clone();
    }
}

/// `shown` as a PATCH of a `live` span may write it: `live` or `can`, `import` (`import:teslamate`, `import:teslafi`)
/// or `teslamate`. Answers the old word.
fn shown_word(w: &str) -> Option<&'static str> {
    match w {
        "live" | "can" | "smo" => Some("can"),
        "import:teslamate" | "import:teslafi" | "teslamate" | "import" => Some("teslamate"),
        _ => None,
    }
}

/// The site a PATCH of an `imports` span names (`import:teslamate`, `import:teslafi`, or the bare site word).
fn site_word(w: &str) -> Option<ImportSite> {
    match w.strip_prefix("import:").unwrap_or(w) {
        "teslamate" => Some(ImportSite::Teslamate),
        "teslafi" => Some(ImportSite::Teslafi),
        _ => None,
    }
}

/// The spans the CAN history covers (online or asleep) over `[from, to)`, joined: the state rows stream past a page at
/// a time, only the joined spans are kept.
fn can_coverage(e: &Engine, car: CarId, from: u64, to: u64) -> QResult<Vec<(u64, u64)>> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    if from >= to {
        return Ok(out);
    }
    let mut q = db::Query::between(from, to).oldest_first().limit(db::MAX_PAGE);
    q.source = Some(Source::Live);
    loop {
        let page = e.db().list::<StateRow>(car, &q)?;
        for s in &page.items {
            if s.span.state == State::Unknown {
                continue;
            }
            match out.last_mut() {
                Some(last) if s.span.start_ms <= last.1.saturating_add(60_000) => last.1 = last.1.max(s.span.end_ms),
                _ => out.push((s.span.start_ms, s.span.end_ms)),
            }
        }
        match page.next {
            Some(c) => q.after = Some(c),
            None => return Ok(out),
        }
    }
}

/// From the first start of a car's imported drives and charges to the end of the last one to start (at least its
/// start, `[first, last + 1)`): imported history can overlap CAN history only there. (To the last one's end, not its
/// start: live logging that began while it was going on meets it.)
pub(crate) fn imported_span(e: &Engine, car: CarId) -> QResult<Option<(u64, u64)>> {
    fn ends<T: db::Item>(e: &Engine, car: CarId) -> QResult<Option<(u64, u64)>> {
        let mut q = db::Query::default().oldest_first().limit(1);
        q.source = Some(Source::Teslamate);
        let Some(first) = e.db().list::<T>(car, &q)?.items.first().map(db::Item::start_ms) else { return Ok(None) };
        let mut q = db::Query::default().limit(1);
        q.source = Some(Source::Teslamate);
        let last = e.db().list::<T>(car, &q)?.items.first().map_or(first, |r| r.start_ms().max(r.end_ms()));
        Ok(Some((first, last.max(first).saturating_add(1))))
    }
    let join = |x: Option<(u64, u64)>, y: Option<(u64, u64)>| match (x, y) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    };
    Ok(join(ends::<model::Drive>(e, car)?, ends::<model::Charge>(e, car)?))
}

/// Where a row of `source` is counted: its place in [`Source::ALL`] (live 0, TeslaMate 1, TeslaFi 2); an imported row
/// the lists show (of the site its span shows, where both imports cover it) also in [`SHOWN`].
fn slot(source: Source) -> usize {
    source.index()
}

/// The slot of an import site's rows ([`slot`]).
fn import_slot(site: ImportSite) -> usize {
    slot(Source::of_site(site))
}

/// The slots of every import site's rows.
fn import_slots() -> Vec<usize> {
    ImportSite::ALL.into_iter().map(import_slot).collect()
}

/// Counts each row of a table (of one source's family) into the span its start falls in, by its source ([`slot`]):
/// one pass, oldest first and a page at a time, over the spans' reach, with a pointer that only moves forward.
fn count_into<T: db::Item>(
    e: &Engine,
    car: CarId,
    family: Source,
    spans: &[(u64, u64)],
    sites: &Sites,
    counts: &mut [Slots],
) -> QResult<()> {
    let (Some(first), Some(last)) = (spans.first(), spans.last()) else { return Ok(()) };
    let mut q = db::Query::between(first.0, last.1).oldest_first().limit(db::MAX_PAGE);
    q.source = Some(family);
    let mut i = 0usize;
    loop {
        let page = e.db().list::<T>(car, &q)?;
        for r in &page.items {
            let t = r.start_ms();
            while spans.get(i).is_some_and(|s| s.1 <= t) {
                i += 1;
            }
            if spans.get(i).is_some_and(|s| s.0 <= t)
                && let Some(c) = counts.get_mut(i)
            {
                if let Some(n) = c.get_mut(slot(r.source())) {
                    *n += 1;
                }
                if r.source().site().is_some_and(|site| sites.shows(site, t))
                    && let Some(n) = c.get_mut(SHOWN)
                {
                    *n += 1;
                }
            }
        }
        match page.next {
            Some(c) => q.after = Some(c),
            None => return Ok(()),
        }
    }
}

/// The slot of the imported rows the lists show ([`slot`]): one per real drive or charge where both imports cover a
/// span.
const SHOWN: usize = Source::ALL.len();

/// A span's count per [`slot`], and the shown imported rows in [`SHOWN`].
type Slots = [u64; SHOWN + 1];

/// Drives and charges of a span from its counts: every import site's, one site's, the shown ones, or the live side's.
fn counts_of(d: &Slots, c: &Slots, slots: &[usize]) -> Counts {
    let sum = |v: &Slots| slots.iter().filter_map(|&k| v.get(k)).sum();
    Counts { drives: sum(d), charges: sum(c) }
}

/// A span's drives and charges, by source ([`slot`]).
type SpanCounts = (Slots, Slots);

/// The spans' counts of drives and charges, by source (the imported rows `sites` shows in [`SHOWN`]).
fn span_counts(
    e: &Engine,
    car: CarId,
    family: Source,
    spans: &[(u64, u64)],
    sites: &Sites,
) -> QResult<Vec<SpanCounts>> {
    let (mut d, mut c) = (vec![Slots::default(); spans.len()], vec![Slots::default(); spans.len()]);
    count_into::<model::Drive>(e, car, family, spans, sites, &mut d)?;
    count_into::<model::Charge>(e, car, family, spans, sites, &mut c)?;
    Ok(d.into_iter().zip(c).collect())
}

/// The `live` overlaps among `spans` (CAN coverage): the spans that hold imported drives or charges, with both sides'
/// counts. The imported side counts each real drive and charge once, as the lists show it: where both imports cover
/// the time, only the rows of the site `sites` shows there (each site's own counts are in `sites`).
fn overlaps_of(
    e: &Engine,
    car: CarId,
    spans: &[(u64, u64)],
    fl: &[Flip],
    sites: &Sites,
    version: u64,
) -> QResult<Vec<Overlap>> {
    let imported = span_counts(e, car, Source::Teslamate, spans, sites)?;
    let held: Vec<((u64, u64), SpanCounts)> = spans
        .iter()
        .copied()
        .zip(imported)
        .filter(|(_, (d, c))| counts_of(d, c, &import_slots()) != Counts::default())
        .collect();
    // the CAN side counted over the overlaps only
    let live = span_counts(e, car, Source::Live, &held.iter().map(|h| h.0).collect::<Vec<_>>(), &Sites::default())?;
    let mut items = Vec::new();
    for (((a, b), (d, c)), (ld, lc)) in held.into_iter().zip(live) {
        let sites = site_counts(&d, &c);
        let origins: Vec<model::Origin> = std::iter::once(model::Origin::Smo)
            .chain(
                [(ImportSite::Teslamate, &sites.teslamate), (ImportSite::Teslafi, &sites.teslafi)]
                    .into_iter()
                    .filter(|(_, n)| **n != Counts::default())
                    .map(|(s, _)| model::Origin::Import(s)),
            )
            .collect();
        let shown = chosen_for(fl, a, b).map_or_else(|| "can".to_string(), |f| f.shown.clone());
        let mut o = Overlap {
            id: format!("overlap:{a}"),
            kind: "live",
            start_ms: a,
            end_ms: b,
            shown,
            shown_source: String::new(),
            default_source: "live".into(),
            default_reason: None,
            live: Counts::default(),
            imported: Counts::default(),
            sites,
            can: counts_of(&ld, &lc, &[slot(Source::Live)]),
            teslamate: counts_of(&d, &c, &[SHOWN]),
            sources: super::source_refs(&origins),
            version,
        };
        o.settle_words();
        items.push(o);
    }
    Ok(items)
}

/// A span both import sites cover, and which one it shows.
#[derive(Debug, Clone)]
struct Pair {
    start_ms: u64,
    end_ms: u64,
    shown: ImportSite,
    /// The owner chose it.
    by_hand: bool,
    default: ImportSite,
    reason: &'static str,
}

/// Each import site's drives and charges of a span ([`span_counts`]).
fn site_counts(d: &Slots, c: &Slots) -> SiteCounts {
    let of = |site| counts_of(d, c, &[import_slot(site)]);
    SiteCounts { teslamate: of(ImportSite::Teslamate), teslafi: of(ImportSite::Teslafi) }
}

/// Spans (in start order) joined where they meet or are less than a minute apart.
fn joined(v: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    joined_within(v, 60_000)
}

/// A hole in one import's history shorter than this is taken as covered when two imports are matched: TeslaFi does not
/// poll for a while when it lets the car fall asleep, and a drive or charge in such a hole (seen by the other import)
/// must still be in the span both imports cover, or both copies of it would be shown.
const IMPORT_HOLE_MS: u64 = 2 * 3_600_000;

/// Spans (in start order) joined where they meet or are less than `gap` apart.
pub(super) fn joined_within(mut v: Vec<(u64, u64)>, gap: u64) -> Vec<(u64, u64)> {
    v.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1.saturating_add(gap) => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Where two lists of spans (each in order, apart) both are.
fn intersect(x: &[(u64, u64)], y: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while let (Some(a), Some(b)) = (x.get(i), y.get(j)) {
        let (lo, hi) = (a.0.max(b.0), a.1.min(b.1));
        if lo < hi {
            out.push((lo, hi));
        }
        if a.1 < b.1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// `[a, b)`, at least a millisecond long: a row or state that ends where it starts (one poll) still covers its moment,
/// else no span of the other import could ever meet it, and its twin there would be shown beside it.
fn at_least_a_moment(a: u64, b: u64) -> (u64, u64) {
    (a, b.max(a.saturating_add(1)))
}

/// How many of the starts (in order) are in `[a, b)`.
pub(super) fn starts_in(v: &[u64], a: u64, b: u64) -> u64 {
    (v.partition_point(|&t| t < b) - v.partition_point(|&t| t < a)) as u64
}

/// The positions an import site has in `[a, b)`, by day (read only when two imports tie on drives and charges), and
/// whether these are all of them: the days that are damaged are left out.
fn samples_in(e: &Engine, car: CarId, site: ImportSite, a: u64, b: u64) -> QResult<(BTreeMap<u64, u64>, bool)> {
    const DAY: u64 = 86_400_000;
    let stream = model::Stream::of_site(site);
    let (mut out, mut whole) = (BTreeMap::new(), true);
    let days = match e.db().days::<model::Sample>(car, stream) {
        Err(err) if err.is_damage() => {
            whole = false;
            e.db().days_past_damage::<model::Sample>(car, stream)?
        }
        days => days?,
    };
    for d in days {
        let (x, y) = (d.start_ms.max(a), d.start_ms.saturating_add(DAY).min(b));
        if x < y {
            // (their times alone: no field is decoded)
            match e.db().read_fields::<model::Sample>(car, stream, x, y, &[]) {
                Err(err) if err.is_damage() => whole = false,
                f => {
                    out.insert(d.start_ms, f?.t_ms.len() as u64);
                }
            }
        }
    }
    Ok((out, whole))
}

/// The import shown by default over a span where both have as many drives and charges ([`tie_broken`]), kept from the
/// last time (`car/{car}/import-ties` of [`super::dayparts::NS`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Tie {
    start_ms: u64,
    end_ms: u64,
    site: ImportSite,
    /// Neither had more positions.
    same: bool,
}

/// Which import shows over `[a, b)`, where both have as many drives and charges: the one with more positions. While
/// days of either are damaged, the one shown before (`kept`), so that no list changes for the damage; with none kept,
/// the one with more on the days that read in both.
fn tie_broken(e: &Engine, car: CarId, kept: &[Tie], a: u64, b: u64) -> QResult<Tie> {
    let (tm, tm_whole) = samples_in(e, car, ImportSite::Teslamate, a, b)?;
    let (tf, tf_whole) = samples_in(e, car, ImportSite::Teslafi, a, b)?;
    let whole = tm_whole && tf_whole;
    if !whole && let Some(k) = kept.iter().find(|k| k.start_ms < b && k.end_ms > a) {
        return Ok(Tie { start_ms: a, end_ms: b, ..k.clone() });
    }
    let sum = |of: &BTreeMap<u64, u64>, other: &BTreeMap<u64, u64>| -> u64 {
        of.iter().filter(|(d, _)| whole || other.contains_key(*d)).map(|(_, n)| n).sum()
    };
    let (x, y) = (sum(&tm, &tf), sum(&tf, &tm));
    // (as many: the older format, which most owners came from)
    let site = if x >= y { ImportSite::Teslamate } else { ImportSite::Teslafi };
    Ok(Tie { start_ms: a, end_ms: b, site, same: x == y })
}

/// What one import site has: the spans its states, drives and charges cover, and the starts of its drives, its
/// charges and every row.
#[derive(Default)]
struct SiteRows {
    cover: Vec<(u64, u64)>,
    drives: Vec<u64>,
    charges: Vec<u64>,
    starts: Vec<u64>,
}

/// The spans where both import sites have history (only when a car has both): where both sites' states, drives and
/// charges cover the same time, widened over the drives and charges that reach into it (so each starts in the span it
/// is in), and only where each site has a row starting. Each shows the site `chosen` names for its start, else the
/// one with more drives and charges, then more positions, then TeslaMate's ([`tie_broken`]). With them every drive and
/// charge of either site (none where there is no such span).
fn import_pairs(e: &Engine, car: CarId, chosen: &[Flip]) -> QResult<(Vec<Pair>, Vec<Row>)> {
    let both = e.db().entry(car)?.is_some_and(|x| {
        ImportSite::ALL.iter().all(|s| {
            let t = x.summary.tally.of_site(*s);
            t.drives + t.charges > 0
        })
    });
    if !both {
        return Ok(Default::default());
    }
    let mut by: [SiteRows; ImportSite::ALL.len()] = Default::default();
    let mut rows: Vec<Row> = Vec::new();
    let family = Some(Source::Teslamate);
    super::reports::overlapping::<StateRow>(e, car, 0, u64::MAX, family, false, |s| {
        if let Some(site) = s.span.source.site()
            && s.span.state != State::Unknown
            && let Some(r) = by.get_mut(site.index())
        {
            r.cover.push(at_least_a_moment(s.span.start_ms, s.span.end_ms));
            r.starts.push(s.span.start_ms);
        }
        Ok(true)
    })?;
    fn gather<T: db::Item>(
        e: &Engine,
        car: CarId,
        by: &mut [SiteRows; ImportSite::ALL.len()],
        rows: &mut Vec<Row>,
        row: fn(&T) -> Row,
    ) -> QResult<()> {
        super::reports::overlapping::<T>(e, car, 0, u64::MAX, Some(Source::Teslamate), false, |r| {
            if let Some(s) = r.source().site().and_then(|site| by.get_mut(site.index())) {
                // a row of one poll (TeslaFi's short drives and charges) ends where it starts: it still covers
                // its moment ([`Row::end`]), so the same drive from the other import meets it
                let r = row(&r);
                s.cover.push((r.start, r.end));
                s.starts.push(r.start);
                if r.charge {
                    s.charges.push(r.start)
                } else {
                    s.drives.push(r.start)
                }
                rows.push(r);
            }
            Ok(true)
        })
    }
    gather::<model::Drive>(e, car, &mut by, &mut rows, Row::of_drive)?;
    gather::<model::Charge>(e, car, &mut by, &mut rows, Row::of_charge)?;
    for r in &mut by {
        r.cover = joined_within(std::mem::take(&mut r.cover), IMPORT_HOLE_MS);
        r.drives.sort_unstable();
        r.charges.sort_unstable();
        r.starts.sort_unstable();
    }
    let [tm, tf] = &by;
    let core = intersect(&tm.cover, &tf.cover);
    if core.is_empty() {
        return Ok(Default::default());
    }
    // widened over the drives and charges that meet a span
    let mut wide = core.clone();
    for &Row { start: a, end: b, .. } in &rows {
        let mut i = core.partition_point(|s| s.1 <= a);
        while core.get(i).is_some_and(|s| s.0 < b) {
            if let Some(w) = wide.get_mut(i) {
                w.0 = w.0.min(a);
                w.1 = w.1.max(b);
            }
            i += 1;
        }
    }
    let mut out = Vec::new();
    // the ties broken before, and now
    let ties_key = format!("car/{car}/import-ties");
    let (mut before, mut ties) = (None::<Vec<Tie>>, Vec::new());
    for (a, b) in joined(wide) {
        if by.iter().any(|r| starts_in(&r.starts, a, b) == 0) {
            continue;
        }
        let n = |r: &SiteRows| starts_in(&r.drives, a, b) + starts_in(&r.charges, a, b);
        let (default, reason) = match n(tm).cmp(&n(tf)) {
            std::cmp::Ordering::Greater => (ImportSite::Teslamate, "more_drives_and_charges"),
            std::cmp::Ordering::Less => (ImportSite::Teslafi, "more_drives_and_charges"),
            std::cmp::Ordering::Equal => {
                let kept =
                    before.get_or_insert_with(|| super::dayparts::read_kept(e, &ties_key, 0).unwrap_or_default());
                let tie = tie_broken(e, car, kept, a, b)?;
                let default = (tie.site, if tie.same { "tie" } else { "more_samples" });
                ties.push(tie);
                default
            }
        };
        let picked = chosen_for(chosen, a, b).and_then(|f| site_word(&f.shown));
        let (shown, by_hand) = (picked.unwrap_or(default), picked.is_some());
        out.push(Pair { start_ms: a, end_ms: b, shown, by_hand, default, reason });
    }
    if before.is_some_and(|b| b != ties) {
        super::dayparts::write_kept(e, &ties_key, 0, &ties);
    }
    Ok((out, rows))
}

/// The `imports` overlaps: [`import_pairs`] with each site's counts, the rows `sites` shows as the imported side (each
/// real drive once, as the lists show it), and the live side's, which still wins inside its own coverage.
fn pair_overlaps(e: &Engine, car: CarId, ch: &Choices, pairs: &[Pair], sites: &Sites) -> QResult<Vec<Overlap>> {
    let spans: Vec<(u64, u64)> = pairs.iter().map(|p| (p.start_ms, p.end_ms)).collect();
    let imported = span_counts(e, car, Source::Teslamate, &spans, sites)?;
    let live = span_counts(e, car, Source::Live, &spans, &Sites::default())?;
    let mut items = Vec::new();
    for ((p, (d, c)), (ld, lc)) in pairs.iter().zip(imported).zip(live) {
        let word = |s: ImportSite| format!("import:{}", s.word());
        items.push(Overlap {
            id: format!("imports:{}", p.start_ms),
            kind: "imports",
            start_ms: p.start_ms,
            end_ms: p.end_ms,
            shown: "teslamate".into(),
            shown_source: word(p.shown),
            default_source: word(p.default),
            default_reason: Some(p.reason),
            live: counts_of(&ld, &lc, &[slot(Source::Live)]),
            imported: counts_of(&d, &c, &[SHOWN]),
            sites: site_counts(&d, &c),
            can: counts_of(&ld, &lc, &[slot(Source::Live)]),
            teslamate: counts_of(&d, &c, &[SHOWN]),
            sources: super::source_refs(&ImportSite::ALL.map(model::Origin::Import)),
            version: ch.changes + 1,
        });
    }
    Ok(items)
}

/// The CAN coverage where imported history exists (none when nothing was imported); kept while the car's data
/// stays the same.
fn imported_coverage(e: &Engine, car: CarId) -> QResult<std::sync::Arc<Vec<(u64, u64)>>> {
    e.memo(car, "imported-coverage", crate::memo::On::All, 0, || match imported_span(e, car)? {
        Some((lo, hi)) => with_straddlers(e, car, can_coverage(e, car, lo, hi)?),
        None => Ok(Vec::new()),
    })
}

/// The CAN coverage with the imported drives and charges that were going on when a span of it began (the first live
/// day, or live logging coming back after a gap: the import has the whole drive or charge, the live side the rest
/// of it from where its logging began). Such a row starts before the span, so by its start alone it would be shown
/// beside the live row of the same drive. Where the live side has a row of the same kind starting while the
/// imported one goes on, the time the imported row covers becomes a span of its own, cut off the front of the live
/// one: the two rows are then one overlap, the live one shown unless that span is flipped. With no live row there
/// the imported one stays as it is (nothing shows twice).
fn with_straddlers(e: &Engine, car: CarId, cov: Vec<(u64, u64)>) -> QResult<Vec<(u64, u64)>> {
    let (Some(first), Some(last)) = (cov.first().copied(), cov.last().copied()) else { return Ok(cov) };
    // per span, the reach of the imported rows that go on into its start
    let mut reach: Vec<Option<(u64, u64)>> = vec![None; cov.len()];
    fn gather<T: db::Item>(
        e: &Engine,
        car: CarId,
        cov: &[(u64, u64)],
        (from, to): (u64, u64),
        reach: &mut [Option<(u64, u64)>],
    ) -> QResult<()> {
        // (only rows that meet a span's start can be going on into one)
        super::reports::overlapping::<T>(e, car, from, to, Some(Source::Teslamate), false, |r| {
            let (a, b) = (r.start_ms(), r.end_ms());
            // the first span that starts after the row does; the row itself outside every span
            let i = cov.partition_point(|s| s.0 <= a);
            let outside = i.checked_sub(1).and_then(|k| cov.get(k)).is_none_or(|s| s.1 <= a);
            let Some(&(s, _)) = cov.get(i).filter(|s| outside && s.0 < b) else { return Ok(true) };
            // the live row of the same drive or charge: one that starts while the imported one goes on
            let mut twin = false;
            super::reports::overlapping::<T>(e, car, s, b, Some(Source::Live), false, |l| {
                twin = (s..b).contains(&l.start_ms());
                Ok(!twin)
            })?;
            if twin && let Some(slot) = reach.get_mut(i) {
                *slot = Some(slot.map_or((a, b), |(x, y)| (x.min(a), y.max(b))));
            }
            Ok(true)
        })
    }
    let range = (first.0, last.0.saturating_add(1));
    gather::<model::Drive>(e, car, &cov, range, &mut reach)?;
    gather::<model::Charge>(e, car, &cov, range, &mut reach)?;
    let mut out = Vec::with_capacity(cov.len() + 1);
    for ((s, end), r) in cov.into_iter().zip(reach) {
        match r {
            None => out.push((s, end)),
            Some((a, b)) => {
                let cut = b.min(end);
                out.push((a, cut));
                if cut < end {
                    out.push((cut, end));
                }
            }
        }
    }
    Ok(out)
}

/// The live spans flipped to show the imported side (in order, apart): a series shows the import there.
pub(crate) fn flipped_spans(e: &Engine, car: CarId) -> QResult<Vec<(u64, u64)>> {
    let fl = flips(e, car)?;
    if fl.is_empty() {
        return Ok(Vec::new());
    }
    Ok(imported_coverage(e, car)?
        .iter()
        .copied()
        .filter(|s| chosen_for(&fl, s.0, s.1).is_some_and(|f| f.shown == "teslamate"))
        .collect())
}

/// Every overlap of a car, both kinds.
fn all_overlaps(e: &Engine, car: CarId) -> QResult<Vec<Overlap>> {
    let ch = choices(e, car)?;
    let im = imports(e, car, &ch.sites)?;
    let sites = Sites::new(e, car)?;
    let mut items =
        overlaps_of(e, car, imported_coverage(e, car)?.as_slice(), &flips(e, car)?, &sites, ch.changes + 1)?;
    items.extend(pair_overlaps(e, car, &ch, &im.pairs, &sites)?);
    Ok(items)
}

/// `/cars/{car}/overlaps`: spans where imported and CAN history both exist, and spans where both import sites do.
/// Only the span imported history reaches is read; each table streams past once or twice.
pub fn overlaps(e: &Engine, car: CarId, paging: &Paging) -> QResult<Scoped<List<Overlap>>> {
    let c = car_of(e, car)?;
    let items = all_overlaps(e, car)?;
    let page = paginate(items, |o| (o.start_ms as f64, o.id.clone()), true, &format!("overlaps|{car}"), paging, false)?;
    Ok(scoped(&c, page))
}

/// Flips an overlap (`PATCH /cars/{car}/overlaps` with `{ id, shown, version? }`), found by its id wherever it is in
/// the list: a `live` span to `live` or the imported side, an `imports` span to one site. A `version` sent that is
/// not the current one changes nothing.
pub fn set_overlap(
    e: &Engine,
    car: CarId,
    id: &str,
    shown: &str,
    version: Option<u64>,
) -> QResult<super::fleet::Patched<Overlap>> {
    use super::fleet::Patched;
    car_of(e, car)?;
    let none = || QueryError::NotFound("no_such_overlap");
    let (pair, start) = match (id.strip_prefix("overlap:"), id.strip_prefix("imports:")) {
        (Some(t), _) => (false, t.parse::<u64>().ok()),
        (_, Some(t)) => (true, t.parse::<u64>().ok()),
        _ => (false, None),
    };
    let start = start.ok_or_else(none)?;
    // the word first: of an `imports` span a site, of a `live` one a side
    let word: String = if pair {
        site_word(shown)
            .ok_or_else(|| QueryError::invalid("shown", "import:teslamate or import:teslafi (the site to show)"))?
            .word()
            .to_string()
    } else {
        shown_word(shown)
            .ok_or_else(|| QueryError::invalid("shown", "live or import:teslamate (old words: can, teslamate)"))?
            .to_string()
    };
    let ch = choices(e, car)?;
    let sites = Sites::new(e, car)?;
    let mut o = if pair {
        let im = imports(e, car, &ch.sites)?;
        pair_overlaps(e, car, &ch, &im.pairs, &sites)?.into_iter().find(|o| o.start_ms == start).ok_or_else(none)?
    } else {
        let span = imported_coverage(e, car)?.iter().copied().find(|s| s.0 == start).ok_or_else(none)?;
        overlaps_of(e, car, &[span], &flips(e, car)?, &sites, ch.changes + 1)?.into_iter().next().ok_or_else(none)?
    };
    {
        // read, checked and written back one change at a time
        let _record = crate::lock(&e.inner.car_record);
        let mut ch = choices(e, car)?;
        if let Some(v) = version
            && v != ch.changes + 1
        {
            return Ok(Patched::Stale { version: ch.changes + 1 });
        }
        let flip = Flip { start_ms: o.start_ms, end_ms: o.end_ms, shown: word.clone() };
        // a new choice replaces every earlier one made for this span, whatever its start was then
        if pair {
            ch.sites.retain(|f| !f.meets(o.start_ms, o.end_ms));
            ch.sites.push(flip);
        } else {
            let mut fl = flips(e, car)?;
            fl.retain(|f| !f.meets(o.start_ms, o.end_ms));
            if word == "teslamate" {
                fl.push(flip);
            }
            records::put(e.db(), NS, &format!("car/{car}/overlaps"), &fl)?;
        }
        ch.changes += 1;
        records::put(e.db(), NS, &format!("car/{car}/import-overlaps"), &ch)?;
        o.version = ch.changes + 1;
    }
    if pair {
        o.shown_source = format!("import:{word}");
        // the imported side is now the chosen site's rows, those alone
        let n = if word == ImportSite::Teslafi.word() { &o.sites.teslafi } else { &o.sites.teslamate };
        (o.imported, o.teslamate) = (n.clone(), n.clone());
    } else {
        o.shown = word;
        o.settle_words();
    }
    e.emit(crate::Event::Rows {
        car,
        // (all five: the four without `updates` are what every log says, and a page may wait minutes to draw those)
        kinds: vec!["drives", "charges", "updates", "visits", "states"],
        from_ms: o.start_ms,
        to_ms: o.end_ms,
    });
    // (the charges now shown that had none because they were hidden)
    e.place_costs_in(car, o.start_ms, o.end_ms.saturating_add(1));
    Ok(Patched::Done(o))
}

/// One log of a car and what became of it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogRow {
    pub name: String,
    pub key: String,
    pub start_ms: u64,
    /// `verified`, `unsigned`, `failed`, `could_not_sign`, `waiting`.
    pub result: String,
    pub reason: Option<String>,
    pub used: bool,
    /// Used on the owner's word although it failed only for being unsigned.
    pub override_use: bool,
    /// Why it has no signature: `no_sidecar`, `no_integrity`, `signed_false`, `could_not_sign` (or `unknown`, judged
    /// before the kind was kept); `None` for a log that is signed (well or badly) or not judged yet.
    pub unsigned_kind: Option<&'static str>,
    /// Its time (from its name) is before its car key's first signed log. Shown only: the name is the uploader's.
    pub before_first_signed: bool,
    pub arrived_ms: u64,
    /// `decoded`, `left_out` or `not_yet` (not worked on yet).
    pub decoded: &'static str,
    pub samples: Option<u32>,
    pub dropped: Option<u32>,
    pub buses: Vec<String>,
    pub data_from_ms: Option<u64>,
    pub data_to_ms: Option<u64>,
    pub decoded_ms: Option<u64>,
    /// The log's length in bytes as uploaded (its `.log.xz`), when known.
    pub size_bytes: Option<u64>,
    /// From its sidecar (in [`logs_where`] only, else `None`): `candump` or `columns`, why the bridge closed it
    /// (`quiet`, `rotate`, ...) and the version of the app that wrote it.
    pub format: Option<String>,
    pub closed_because: Option<String>,
    pub app_version: Option<String>,
    /// It was trimmed since it was uploaded (in [`logs_where`] only, else `None`): the check result and `size_bytes`
    /// are the original's.
    pub trimmed: Option<TrimmedLog>,
}

/// What a trimmed log says of itself in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrimmedLog {
    /// When it was trimmed.
    pub ms: u64,
    /// The bytes of its `.log.xz` now.
    pub bytes: u64,
    pub frames_before: u64,
    pub frames_after: u64,
}

fn trimmed_log(e: &Engine, name: &str) -> Option<TrimmedLog> {
    let n = e.store().trimmed(name).ok().flatten()?;
    Some(TrimmedLog {
        ms: n.trimmed_ms,
        bytes: n.trimmed_length,
        frames_before: n.frames_before,
        frames_after: n.frames_after,
    })
}

/// Which logs of a car a list keeps: one CAN key, one check result, text in the name or key (any case).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFilter {
    pub key: Option<String>,
    /// `verified`, `unsigned`, `failed`, `could_not_sign` or `waiting`.
    pub result: Option<String>,
    pub q: Option<String>,
}

impl LogFilter {
    fn sig(&self) -> String {
        format!("{:?}|{:?}|{:?}", self.key, self.result, self.q.as_deref().map(str::to_lowercase))
    }

    fn keys<'a>(&self, all: &'a [String]) -> Vec<&'a String> {
        all.iter().filter(|k| self.key.as_ref().is_none_or(|x| x == *k)).collect()
    }

    fn keeps(&self, name: &str, key: &str, rec: &ingest::judge::Record) -> bool {
        self.result.as_deref().is_none_or(|r| r == result_word(&rec.status))
            && self
                .q
                .as_deref()
                .map(|q| q.trim().to_lowercase())
                .filter(|q| !q.is_empty())
                .is_none_or(|q| name.to_lowercase().contains(&q) || key.to_lowercase().contains(&q))
    }
}

fn result_word(s: &ingest::judge::Status) -> &'static str {
    match s {
        ingest::judge::Status::Verified => "verified",
        ingest::judge::Status::Failed => "failed",
        ingest::judge::Status::CouldNotSign => "could_not_sign",
        ingest::judge::Status::Unsigned => "unsigned",
        ingest::judge::Status::Waiting => "waiting",
    }
}

/// What a log's sidecar says of it: its format, why it was closed, the app's version (each `None` when the sidecar
/// is not here or does not say).
fn sidecar_facts(e: &Engine, name: &str) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(Some(b)) = e.store().read_here(&format!("{name}.json")) else { return (None, None, None) };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b) else { return (None, None, None) };
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|s| s.chars().take(80).collect::<String>());
    let format = text("format").map(|f| {
        if f.contains("candump") {
            "candump".to_string()
        } else if f.contains("columns") {
            "columns".to_string()
        } else {
            f
        }
    });
    (format, text("closed_because"), text("app_version"))
}

/// Makes the rows of one car's logs, reading each day's record once for the logs of that day in a row.
struct RowMaker<'a> {
    e: &'a Engine,
    car: CarId,
    day: Option<(u32, std::sync::Arc<records::DayRec>)>,
}

impl RowMaker<'_> {
    fn row(
        &mut self,
        start: u64,
        name: String,
        key: String,
        rec: &ingest::judge::Record,
        first_signed: Option<i64>,
    ) -> QResult<LogRow> {
        let d = records::day_of(start);
        if self.day.as_ref().is_none_or(|(x, _)| *x != d) {
            self.day = Some((d, records::day_shared(self.e.db(), self.car, d)?));
        }
        let entry = self.day.as_ref().and_then(|(_, r)| r.logs.get(&name));
        let (decoded, samples, dropped, buses, from, to) = match entry.map(|x| &x.outcome) {
            Some(Outcome::Decoded { facts, samples, samples_from_ms, samples_to_ms }) => {
                ("decoded", Some(*samples), Some(facts.dropped), facts.buses.clone(), *samples_from_ms, *samples_to_ms)
            }
            Some(Outcome::Hole { from_ms, to_ms, .. }) => {
                ("left_out", None, None, Vec::new(), Some(*from_ms), Some(*to_ms))
            }
            None => ("not_yet", None, None, Vec::new(), None, None),
        };
        let result = result_word(&rec.status);
        let before_first_signed = first_signed.is_some_and(|f| i64::try_from(start).is_ok_and(|s| s < f));
        Ok(LogRow {
            used: rec.usable(),
            override_use: rec.override_use,
            unsigned_kind: rec.unsigned_kind(),
            before_first_signed,
            arrived_ms: rec.arrived_ms,
            result: result.into(),
            reason: rec.reason.clone(),
            decoded_ms: entry.map(|x| x.done_ms),
            name,
            key,
            start_ms: start,
            decoded,
            samples,
            dropped,
            buses,
            data_from_ms: from,
            data_to_ms: to,
            size_bytes: rec.length,
            format: None,
            closed_because: None,
            app_version: None,
            trimmed: None,
        })
    }
}

/// A car's unsigned logs as the owner's choice sees them (`/cars/{car}/logs/unsigned`): its keys' counts added up,
/// and the newest [`HEALTH_LIST_MAX`] logs that failed only for being unsigned or are used on the owner's word.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnsignedLogs {
    /// Logs that failed only for being unsigned and are not used: what an admin can choose to use.
    pub can_use: u64,
    /// Of those, the ones whose time (from their name) is before their key's first signed log.
    pub can_use_before_first_signed: u64,
    /// Of those, per kind (`no_sidecar`, `no_integrity`, `signed_false`, `could_not_sign`, `unknown`).
    pub kinds: std::collections::BTreeMap<&'static str, u64>,
    /// Logs used on the owner's word.
    pub in_use: u64,
    /// Logs that failed for anything else (a bad signature, another key's, a changed file...): never used.
    pub never: u64,
    /// Each key's first signed log (its time from its name), `null` before one.
    pub keys: Vec<KeyFirstSigned>,
    pub items: Vec<LogRow>,
    pub items_total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyFirstSigned {
    pub key: String,
    pub first_signed_ms: Option<i64>,
}

pub fn unsigned_logs(e: &Engine, car: CarId) -> QResult<Scoped<UnsignedLogs>> {
    let c = car_of(e, car)?;
    let mut out = UnsignedLogs {
        can_use: 0,
        can_use_before_first_signed: 0,
        kinds: Default::default(),
        in_use: 0,
        never: 0,
        keys: Vec::new(),
        items: Vec::new(),
        items_total: 0,
    };
    let mut found = Vec::new();
    for key in &c.vehicle_keys {
        let s = e
            .judge()
            .unsigned_summary_here(key, HEALTH_LIST_MAX)
            .map_err(|x| QueryError::Engine(crate::Error::Io(x)))?;
        out.can_use += s.can_use;
        out.can_use_before_first_signed += s.can_use_before_first_signed;
        for (k, n) in &s.kinds {
            *out.kinds.entry(k).or_default() += n;
        }
        out.in_use += s.in_use;
        out.never += s.never;
        out.items_total += s.logs_total;
        out.keys.push(KeyFirstSigned { key: key.clone(), first_signed_ms: s.first_signed_ms });
        for (name, rec) in s.logs {
            if let Some(t) = records::name_start_ms(&name) {
                found.push((t, name, key.clone(), rec, s.first_signed_ms));
            }
        }
    }
    found.sort_by(|x, y| super::cmp_key(&(x.0 as f64, x.1.clone()), &(y.0 as f64, y.1.clone()), true));
    found.truncate(HEALTH_LIST_MAX);
    let mut rows = RowMaker { e, car, day: None };
    for (start, name, key, rec, first) in found {
        out.items.push(rows.row(start, name, key, &rec, first)?);
    }
    Ok(scoped(&c, out))
}

/// A car's logs (every CAN key of it), newest first, with their check results and what was decoded. Each key's trust
/// records are read in order up to the cursor (or the period's end) keeping only a page and one more, and only the
/// page's day records are read: a page holds `limit + 1` rows whatever the history's length.
pub fn logs(e: &Engine, car: CarId, period: &Period, paging: &Paging) -> QResult<Scoped<List<LogRow>>> {
    logs_where(e, car, period, &LogFilter::default(), paging)
}

/// [`logs`] that the filter keeps; each row on the page also says what its sidecar says ([`sidecar_facts`]).
pub fn logs_where(
    e: &Engine,
    car: CarId,
    period: &Period,
    filter: &LogFilter,
    paging: &Paging,
) -> QResult<Scoped<List<LogRow>>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let limit = paging.limit()?;
    let sig = format!("logs|{car}|{}|{}", period.sig(), filter.sig());
    let after = super::read_after(paging, &sig)?;
    let mut found: Vec<(u64, String, String, ingest::judge::Record)> = Vec::new();
    for key in filter.keys(&c.vehicle_keys) {
        let (cur, cur_start) = (after.clone(), after.as_ref().map(|x| x.0));
        let (f, k) = (filter.clone(), key.clone());
        let keep = move |name: &str, rec: &ingest::judge::Record| {
            let Some(s) = records::name_start_ms(name) else { return false };
            f.keeps(name, &k, rec)
                && s >= a
                && s < b
                && cur.as_ref().is_none_or(|at| {
                    super::cmp_key(&(s as f64, name.to_string()), at, true) == std::cmp::Ordering::Greater
                })
        };
        let stop = move |name: &str| {
            records::name_start_ms(name).is_some_and(|s| s >= b || cur_start.is_some_and(|at| s as f64 > at))
        };
        let got =
            e.judge().newest_here(key, limit + 1, keep, stop).map_err(|x| QueryError::Engine(crate::Error::Io(x)))?;
        for (name, rec) in got {
            if let Some(s) = records::name_start_ms(&name) {
                found.push((s, name, key.clone(), rec));
            }
        }
    }
    found.sort_by(|x, y| super::cmp_key(&(x.0 as f64, x.1.clone()), &(y.0 as f64, y.1.clone()), true));
    let more = found.len() > limit;
    found.truncate(limit);
    let next = match found.last() {
        Some(last) if more => Some(super::make_after(&(last.0 as f64, last.1.clone()), &sig)?),
        _ => None,
    };
    let mut firsts = std::collections::HashMap::new();
    for key in &c.vehicle_keys {
        let f = e.judge().first_signed_ms_here(key).map_err(|x| QueryError::Engine(crate::Error::Io(x)))?;
        firsts.insert(key.clone(), f);
    }
    let mut rows = RowMaker { e, car, day: None };
    let mut items = Vec::with_capacity(found.len());
    for (start, name, key, rec) in found {
        let first = firsts.get(&key).copied().flatten();
        let mut row = rows.row(start, name, key, &rec, first)?;
        (row.format, row.closed_because, row.app_version) = sidecar_facts(e, &row.name);
        row.trimmed = trimmed_log(e, &row.name);
        items.push(row);
    }
    Ok(scoped(&c, List { items, next, total: None }))
}

/// A car's logs added up, as [`logs_where`] keeps them (the whole period, not a page).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LogTotals {
    pub count: u64,
    /// Their bytes as uploaded (the logs whose length is known).
    pub bytes: u64,
    pub verified: u64,
    pub failed: u64,
    pub unsigned: u64,
    pub could_not_sign: u64,
    pub waiting: u64,
    /// Used in the car's history.
    pub used: u64,
    pub first_ms: Option<u64>,
    pub last_ms: Option<u64>,
    /// The car's CAN keys (every one, whatever the filter).
    pub keys: Vec<String>,
}

pub fn log_totals(e: &Engine, car: CarId, period: &Period, filter: &LogFilter) -> QResult<Scoped<LogTotals>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let mut t = LogTotals { keys: c.vehicle_keys.clone(), ..LogTotals::default() };
    for key in filter.keys(&c.vehicle_keys) {
        let book = e.judge().book_here(key);
        for (name, rec) in &book.logs {
            let Some(s) = records::name_start_ms(name) else { continue };
            if s < a || s >= b || !filter.keeps(name, key, rec) {
                continue;
            }
            t.count += 1;
            t.bytes += rec.length.unwrap_or(0);
            match rec.status {
                ingest::judge::Status::Verified => t.verified += 1,
                ingest::judge::Status::Failed => t.failed += 1,
                ingest::judge::Status::CouldNotSign => t.could_not_sign += 1,
                ingest::judge::Status::Unsigned => t.unsigned += 1,
                ingest::judge::Status::Waiting => t.waiting += 1,
            }
            if rec.usable() {
                t.used += 1;
            }
            t.first_ms = Some(t.first_ms.map_or(s, |x| x.min(s)));
            t.last_ms = Some(t.last_ms.map_or(s, |x| x.max(s)));
        }
    }
    Ok(scoped(&c, t))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LastTrust {
    pub result: String,
    pub reason: Option<String>,
    pub log_start_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyHealth {
    pub key: String,
    /// The bridge's last contact: its last request the upload server accepted (a ping, a status question or an
    /// upload), else (none known) when its newest log arrived.
    pub last_upload_ms: Option<u64>,
    /// When its newest log arrived whole (null when not known).
    pub newest_log_ms: Option<u64>,
    pub preferred: bool,
    /// The name an admin gave the key, and what pages call it (that name, else an automatic label).
    pub device: Option<String>,
    pub device_label: String,
    pub logs_waiting: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Span {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnknownSpan {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub reason: &'static str,
}

/// The check result of the car's newest judged log (logs still waiting for their sidecar are not judged yet).
fn last_judged(e: &Engine, car: CarId, meta: &records::CarMeta) -> QResult<Option<LastTrust>> {
    let db = e.db();
    for &d in meta.days.iter().rev() {
        let rec = records::day_shared(db, car, d)?;
        let newest = rec
            .logs
            .iter()
            .filter(|(_, en)| en.status != "waiting")
            .filter_map(|(n, en)| records::name_start_ms(n).map(|t| (t, n, en)))
            .max_by(|x, y| (x.0, x.1).cmp(&(y.0, y.1)));
        if let Some((t, _, en)) = newest {
            return Ok(Some(LastTrust { result: en.status.clone(), reason: en.reason.clone(), log_start_ms: Some(t) }));
        }
    }
    Ok(None)
}

/// Each list of `/cars/{car}/health` holds at most this many rows (the newest); `*_total` counts them all.
pub const HEALTH_LIST_MAX: usize = 500;

/// An unknown span shorter than this counts in `unknown_ms` and is not listed.
const UNKNOWN_LISTED_MS: u64 = 60_000;
/// Unknown time told in pieces this close together is one span (an API's looks are on whole seconds, a log's are not).
const UNKNOWN_JOIN_MS: u64 = 1_000;

/// Keeps the newest `HEALTH_LIST_MAX` of a list fed oldest first (roughly: sorted at the end), counting them all.
struct Newest<T> {
    rows: std::collections::VecDeque<T>,
    total: u64,
}

impl<T> Newest<T> {
    fn new() -> Newest<T> {
        Newest { rows: std::collections::VecDeque::new(), total: 0 }
    }

    fn push(&mut self, t: T) {
        self.total += 1;
        if self.rows.len() == HEALTH_LIST_MAX {
            self.rows.pop_front();
        }
        self.rows.push_back(t);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Health {
    pub healthy: bool,
    pub reasons: Vec<&'static str>,
    /// The last contact of the car's CAN Bridge, the newest of its keys' (see [`KeyHealth::last_upload_ms`]).
    pub last_upload_ms: Option<u64>,
    /// When the car's newest log arrived whole, the newest of its keys'.
    pub newest_log_ms: Option<u64>,
    pub last_log_trust: Option<LastTrust>,
    pub keys: Vec<KeyHealth>,
    /// At most [`HEALTH_LIST_MAX`] (the newest) in each list; the `*_total` counts are of the whole period.
    pub chain_gaps: Vec<serde_json::Value>,
    pub chain_gaps_total: u64,
    pub dropped_frames: Vec<Span>,
    pub dropped_frames_total: u64,
    /// The time no input and no import knows, joined over breaks of [`UNKNOWN_JOIN_MS`]: those of
    /// [`UNKNOWN_LISTED_MS`] or more. `end_ms` is null for the one still going on.
    pub unknown_spans: Vec<UnknownSpan>,
    pub unknown_spans_total: u64,
    /// All of the period's unknown time, the shorter stretches too.
    pub unknown_ms: u64,
    pub logs_waiting: u64,
    /// The logs the server should have but no longer does (see `ingest::missing`), over all the car's keys.
    pub missing_logs: MissingLogs,
    /// Every log of the car's keys as the CAN Bridge app is told it now (`check` and `check_reason` of the upload
    /// API's status call), counted, with the runs of failed logs: what `sentry-mate log-checks` prints.
    pub log_checks: ingest::judge::LogChecks,
    pub rebuild_pending: bool,
    /// While a rebuild is pending: how fast its logs go now (null before a few seconds were measured).
    pub rebuild_speed: Option<crate::RebuildSpeed>,
    /// The newest stretch where one input's GPS fixes disagreed with another's (`gps_inputs_disagree`): which
    /// inputs, and whose fixes were left out of positions there.
    pub gps_disagreement: Option<crate::GpsDisagreement>,
    /// Per input, the readings left out of the car's values because they could not be right.
    pub left_out: Vec<crate::LeftOut>,
    /// The web server fills this from the upload settings.
    pub uploads_enabled: Option<bool>,
}

/// The "Missing on the server" figures of a car: logs (and sidecars) its keys' records or chains say were here and
/// are no longer, from the last scan.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MissingLogs {
    /// Still asked of the car (a ping's `wanted`).
    pub count: u64,
    /// The start (from its name) of the oldest of those.
    pub oldest_ms: Option<u64>,
    /// When the first of those was found missing.
    pub found_ms: Option<u64>,
    /// Whether the car has been asked to send them again, and when it first was.
    pub asked: bool,
    pub asked_ms: Option<u64>,
    /// The car no longer has these either: lost for good (their time shows as unknown).
    pub gone: u64,
    pub gone_oldest_ms: Option<u64>,
    /// When the server last looked (null before its first look).
    pub scanned_ms: Option<u64>,
    /// The UTC days (`YYYY-MM-DD`, oldest first) whose packed logs the server could not read then: not counted above
    /// and not asked of the car, as the pack may hold them.
    pub unreadable_days: Vec<String>,
}

fn earliest(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

impl MissingLogs {
    fn add(&mut self, book: ingest::missing::Missing) {
        let c = book.counts();
        self.count += c.wanted;
        self.gone += c.gone;
        self.oldest_ms = earliest(self.oldest_ms, c.oldest_ms);
        self.gone_oldest_ms = earliest(self.gone_oldest_ms, c.gone_oldest_ms);
        self.found_ms = earliest(self.found_ms, c.found_ms);
        self.asked_ms = earliest(self.asked_ms, c.asked_ms);
        self.asked = self.asked_ms.is_some();
        self.scanned_ms = self.scanned_ms.max(c.scanned_ms);
        // (two keys of a car may each have a pack of the same day)
        self.unreadable_days.extend(book.unreadable_days);
        self.unreadable_days.sort_unstable();
        self.unreadable_days.dedup();
    }
}

/// The missing-logs figures of a car, over its keys.
pub fn missing_logs(e: &Engine, car: CarId) -> QResult<MissingLogs> {
    let c = car_of(e, car)?;
    let mut m = MissingLogs::default();
    for key in &c.vehicle_keys {
        if let Ok(book) = e.judge().missing_here(key) {
            m.add(book);
        }
    }
    Ok(m)
}

/// Every log of `keys` as the CAN Bridge app is told it now, counted over the keys (one pass over each key's records).
pub fn log_checks(e: &Engine, keys: &[String]) -> QResult<ingest::judge::LogChecks> {
    let mut all = ingest::judge::LogChecks::default();
    for key in keys {
        if !e.judge().known(key) {
            continue;
        }
        let uploading = e.store().uploading_here(key);
        let c = e.judge().log_checks_here(key, uploading).map_err(|x| QueryError::Engine(crate::Error::Io(x)))?;
        all.merge(c);
    }
    Ok(all)
}

/// Whether nobody expects an upload from a car that never sent one: it has no CAN Bridge key and no upload token
/// (so nothing can upload for it), and its history comes from elsewhere (an import, or an API this server reads).
/// Such a car is not one whose uploads stopped: `upload_silence` is not said of it. A car with a key or a token that
/// never uploaded, and a car with nothing at all, are still silent.
///
/// Whether its history has an import is read of the car's store as a Now reads it ([`Engine::live_read_or_blank`]):
/// MQTT's, the pages' and the Overview's Now and list never wait long for long work that holds it. Not known (the
/// store held after a start, nothing kept of the read yet): no upload counts as expected, as with an import: a car is
/// not called silent on a guess (`healthy: false` published for the whole hold), and the next read that gets the
/// store says it.
pub(crate) fn no_upload_expected(e: &Engine, c: &model::Car, meta: &records::CarMeta) -> QResult<bool> {
    if meta.newest_ms.is_some() || meta.last_arrived_ms.is_some() || !c.vehicle_keys.is_empty() {
        return Ok(false);
    }
    let fed = !(meta.api_days.is_empty() && meta.teslafi_days.is_empty() && meta.tmlocal_days.is_empty())
        || e.live_read_or_blank(c.id, "imported span", crate::live::ReadFor::default(), || imported_span(e, c.id))?
            .is_none_or(|span| span.is_some());
    Ok(fed && !super::keys::has_live_token(e, c.id)?)
}

/// What the Data health verdict rests on: the car's keys and their uploads, the newest judged log, and the reasons
/// it is not healthy (none: healthy).
struct Verdict {
    keys: Vec<KeyHealth>,
    waiting: u64,
    last_upload: Option<u64>,
    newest_log: Option<u64>,
    last_trust: Option<LastTrust>,
    rebuild_pending: bool,
    missing: MissingLogs,
    reasons: Vec<&'static str>,
}

fn verdict(e: &Engine, c: &model::Car, meta: &records::CarMeta, now: u64) -> QResult<Verdict> {
    let car = c.id;
    let mut keys = Vec::new();
    let mut waiting = 0u64;
    let mut last_upload: Option<u64> = None;
    // the engine's own figure lags while it works through a backlog, but never says a log came later than it did
    // (nothing says a time later than now: the server's clock was ahead when it was noted)
    let mut newest_log: Option<u64> = meta.arrived_ms(now);
    let mut missing = MissingLogs::default();
    let mut names = e.key_names()?;
    let contacts = e.contacts();
    for key in &c.vehicle_keys {
        if let Ok(book) = e.judge().missing_here(key) {
            missing.add(book);
        }
        let name = names.remove(key);
        let s = e.judge().summary_here(key);
        let w = s.as_ref().map_or(0, |s| s.waiting as u64);
        waiting += w;
        // the bridge's last request, and when its newest log arrived (not the time in the log's name nor when the
        // server worked on it): the judge's records (all of them read) only when the upload server knows neither
        let contact = contacts.and_then(|x| x.key(key)).map(|x| x.at_ms);
        let log = match (contact, contacts.and_then(|x| x.newest_log(key))) {
            (_, Some(t)) => Some(t),
            (Some(_), None) => None,
            (None, None) => e
                .judge()
                .last_arrived_here(key)
                .map_err(|x| QueryError::Engine(crate::Error::Io(x)))?
                .filter(|&t| !ingest::contacts::ahead(t, now)),
        };
        let lu = contact.max(log);
        last_upload = last_upload.max(lu);
        newest_log = newest_log.max(log);
        keys.push(KeyHealth {
            key: key.clone(),
            last_upload_ms: lu,
            newest_log_ms: log,
            preferred: c.preferred_key.as_deref() == Some(key),
            device_label: super::keys::device_label(key, name.as_deref()),
            device: name,
            logs_waiting: w,
        });
    }
    let last_trust = last_judged(e, car, meta)?;
    let mut reasons = Vec::new();
    let last_seen = meta.newest_ms.or(newest_log);
    let silent = match last_seen {
        // (nothing new is expected of a car that was sold)
        _ if super::fleet::is_sold(e, car) => false,
        Some(t) => now.saturating_sub(t) > 24 * super::now::STALE_MS,
        None => !no_upload_expected(e, c, meta)?,
    };
    if silent {
        reasons.push("upload_silence");
    }
    if last_trust.as_ref().is_some_and(|t| t.result == "failed") {
        reasons.push("trust_failed");
    }
    if waiting > 0 {
        reasons.push("logs_waiting_trust");
    }
    let rebuild_pending = e.rebuild_pending(car);
    if rebuild_pending {
        reasons.push("rebuild_pending");
    }
    // logs the server lost and has asked the car for (those the car no longer has either are only shown)
    if missing.count > 0 {
        reasons.push("logs_missing");
    }
    // stored logs it can't read: only the owner can put their day's pack back
    if !missing.unreadable_days.is_empty() {
        reasons.push("logs_unreadable");
    }
    // an input's GPS out of step with the others' in the last 30 days of the car's history
    let recent = meta.newest_ms.unwrap_or(now).saturating_sub(30 * 86_400_000);
    if e.gps_disagreement(car).is_some_and(|g| g.to_ms >= recent) {
        reasons.push("gps_inputs_disagree");
    }
    Ok(Verdict { keys, waiting, last_upload, newest_log, last_trust, rebuild_pending, missing, reasons })
}

/// Whether the car's data is healthy by the Data health rule (`healthy` of `/cars/{car}/health`): uploads within a
/// day, the newest judged log trusted, no logs waiting for trust, none missing or unreadable on the server, no rebuild
/// pending and no input's GPS out of step with the others'.
pub fn healthy(e: &Engine, car: CarId) -> QResult<bool> {
    let c = car_of(e, car)?;
    let meta = records::meta(e.db(), car)?;
    Ok(verdict(e, &c, &meta, now_ms())?.reasons.is_empty())
}

/// `/cars/{car}/health` over a period (default the last 30 days). The day records stream past one day at a time, the
/// state spans a page at a time, and each key's chain is read once.
pub fn health(e: &Engine, car: CarId, period: &Period) -> QResult<Scoped<Health>> {
    use super::timeline::Why;
    let c = car_of(e, car)?;
    let now = now_ms();
    let db = e.db();
    let meta = records::meta(db, car)?;
    // the last 30 days of the car's data (a car that stopped uploading still shows its last month)
    let end = meta.newest_ms.map_or(now, |n| n.saturating_add(1).min(now));
    let (a, b) = period.window(30 * 86_400_000, end)?;
    let Verdict { keys, waiting, last_upload, newest_log, last_trust, rebuild_pending, missing, reasons } =
        verdict(e, &c, &meta, now)?;
    // (logs that arrived and are not worked on yet: on their way, not missing)
    let mut why: Vec<Why> = super::timeline::pending_why(e, car, a, b)?;
    let mut chain_gaps = Newest::new();
    for (x, y) in super::timeline::chain_gaps(e, car)? {
        if y > a && x < b {
            chain_gaps.push(serde_json::json!({ "from_ms": x, "to_ms": y }));
            why.push(Why { from_ms: x, to_ms: y, reason: "no_log", cause: "chain_gap" });
        }
    }
    // the day records of the period, one at a time (a log's data spills a day either side of its start's day)
    let mut dropped = Newest::new();
    for day in super::day_marks::over(e, car, &meta, a, b)? {
        for w in day.whys(a, b) {
            if w.reason == super::day_marks::DROPPED {
                dropped.push(Span { start_ms: w.from_ms, end_ms: Some(w.to_ms) });
            }
            // (a log that failed earlier shows as unknown time; only the newest judged log raises trust_failed)
            why.push(w.clone());
        }
    }
    // the unknown time of every input and import together, each moment once (told a piece at each row's edge)
    let mut unknown = Newest::new();
    let mut unknown_ms = 0u64;
    let until = b.min(now);
    if a < until {
        let still = super::reports::still_unknown(e, car)?;
        let mut spans: Vec<(u64, u64)> = Vec::new();
        let shown = Shown::new(e, car, None)?;
        super::reports::unknown_spans(e, car, (a, until), &shown, still, |x, y| {
            unknown_ms += y - x;
            match spans.last_mut() {
                Some(s) if x <= s.1.saturating_add(UNKNOWN_JOIN_MS) => s.1 = y,
                // (one that ended shorter than the list takes gives its place to the next)
                Some(s) if s.1 - s.0 < UNKNOWN_LISTED_MS => *s = (x, y),
                _ => spans.push((x, y)),
            }
        })?;
        for (x, y) in spans.into_iter().filter(|(x, y)| y - x >= UNKNOWN_LISTED_MS) {
            let (reason, _) = super::timeline::classify(&why, x, y);
            let going = still.is_some() && b >= now && y == until;
            unknown.push(UnknownSpan { start_ms: x, end_ms: (!going).then_some(y), reason });
        }
    }
    let mut dropped_rows: Vec<Span> = dropped.rows.into_iter().collect();
    dropped_rows.sort_by_key(|s| s.start_ms);
    Ok(scoped(
        &c,
        Health {
            healthy: reasons.is_empty(),
            reasons,
            last_upload_ms: last_upload,
            newest_log_ms: newest_log,
            last_log_trust: last_trust,
            keys,
            chain_gaps_total: chain_gaps.total,
            chain_gaps: chain_gaps.rows.into_iter().collect(),
            dropped_frames_total: dropped.total,
            dropped_frames: dropped_rows,
            unknown_spans_total: unknown.total,
            unknown_spans: unknown.rows.into_iter().collect(),
            unknown_ms,
            logs_waiting: waiting,
            missing_logs: missing,
            log_checks: log_checks(e, &c.vehicle_keys)?,
            rebuild_pending,
            rebuild_speed: if rebuild_pending { e.rebuild_speed() } else { None },
            gps_disagreement: e.gps_disagreement(car),
            left_out: e.left_out(car),
            uploads_enabled: None,
        },
    ))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Kind {
    pub kind: &'static str,
    pub label: &'static str,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StorageDay {
    pub series: &'static str,
    /// The old word (`can`, `tesla_api`, `teslamate`), kept for one release.
    pub source: &'static str,
    pub sources: Vec<super::SourceRef>,
    pub date: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Storage {
    pub kinds: Vec<Kind>,
    pub total_bytes: u64,
    pub items: Vec<StorageDay>,
    pub next: Option<String>,
}

/// Bytes of the files right in `dir` (not its folders); 0 when it can't be read.
fn files_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten().filter_map(|f| f.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
}

/// Bytes of everything under `dir` (folders followed to `depth` levels; links never followed).
pub fn tree_bytes(dir: &Path, depth: u32) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0u64;
    for f in rd.flatten() {
        let Ok(t) = f.file_type() else { continue };
        if t.is_file() {
            n += f.metadata().map_or(0, |m| m.len());
        } else if t.is_dir() && depth > 0 {
            n += tree_bytes(&f.path(), depth - 1);
        }
    }
    n
}

/// The data folder (the log store's parent: `<data>/can`).
fn data_dir(e: &Engine) -> Option<&Path> {
    e.store().dir().parent()
}

/// A car's stored CAN logs (sealed, with their sidecars) whose start falls in `[a, b)`, per UTC day of their start:
/// `(date, bytes)`, and the total of every log (the period apart). One look at each file's size in the car's key
/// folders; logs still arriving are not counted. A finished day packed into one file (see `ingest::store`) counts
/// whole for the UTC day it is of, when that day meets the period (so a log's day is the same before and after).
fn log_days(e: &Engine, c: &model::Car, a: u64, b: u64) -> (BTreeMap<String, u64>, u64) {
    let utc = crate::tz::zone("UTC");
    let mut days: BTreeMap<String, u64> = BTreeMap::new();
    let mut total = 0u64;
    for key in &c.vehicle_keys {
        let Ok(rd) = std::fs::read_dir(e.store().dir().join(key)) else { continue };
        for f in rd.flatten() {
            let Ok(m) = f.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            total += m.len();
            let name = f.file_name();
            let name = name.to_string_lossy();
            let log = name.strip_suffix(".json").unwrap_or(&name);
            if let Some(t) = records::name_start_ms(log).filter(|t| *t >= a && *t < b) {
                *days.entry(crate::tz::date_str(t, utc)).or_default() += m.len();
            }
        }
        // finished days packed into one file each: the pack's bytes count for its (UTC) day
        for (day, bytes) in e.store().pack_sizes(key) {
            total += bytes;
            let start = chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .and_then(|d| u64::try_from(d.and_utc().timestamp_millis()).ok());
            if start.is_some_and(|t| t < b && t.saturating_add(86_400_000) > a) {
                *days.entry(day).or_default() += bytes;
            }
        }
    }
    (days, total)
}

/// The kinds a car's data is kept as: `logs` (the CAN logs as uploaded, sealed), `series` (1 Hz samples), `curves`
/// (charge curves) and `rows` (drives, charges, states, updates and the rest of the car's tables).
pub const STORAGE_KINDS: [&str; 4] = ["logs", "series", "curves", "rows"];

/// `/cars/{car}/storage`: the bytes per kind, and per day and kind (newest day first, only days with data; `kinds`
/// filters the days, the period too: a log by its start, a stored day when it meets the period). Imported days carry
/// `source: "teslamate"`. Every date is a UTC day, as the files are kept: logs by their start, series and curves by
/// the day they are stored under. The per-kind bytes are of the whole history.
pub fn storage(
    e: &Engine,
    car: CarId,
    kinds: Option<&str>,
    period: &Period,
    paging: &Paging,
) -> QResult<Scoped<Storage>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let meets = |d: &db::DayInfo| d.start_ms < b && d.start_ms.saturating_add(86_400_000) > a;
    let db = e.db();
    let want: Vec<&str> = match kinds {
        Some(k) => {
            let v: Vec<&str> = k.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            if let Some(bad) = v.iter().find(|k| !STORAGE_KINDS.contains(k)) {
                return Err(QueryError::bad("kinds", &format!("{bad} is not one of logs, series, curves, rows")));
            }
            v
        }
        None => STORAGE_KINDS.to_vec(),
    };
    let mut items = Vec::new();
    let (mut series_b, mut curves_b) = (0u64, 0u64);
    for stream in model::Stream::ALL {
        let word = match stream {
            model::Stream::Smo => "can",
            model::Stream::TeslaApi => "tesla_api",
            model::Stream::TeslafiApi => "teslafi_api",
            model::Stream::TeslamateLocal => "teslamate_local",
            model::Stream::Teslamate => "teslamate",
            model::Stream::Teslafi => "teslafi",
            model::Stream::WallConnector => "wall_connector",
        };
        let sources = || super::source_refs(&[stream.origin()]);
        for d in db.days_past_damage::<model::Sample>(car, stream)? {
            series_b += d.bytes;
            if want.contains(&"series") && d.bytes > 0 && meets(&d) {
                items.push(StorageDay {
                    series: "series",
                    source: word,
                    sources: sources(),
                    date: d.date,
                    bytes: d.bytes,
                });
            }
        }
        for d in db.days_past_damage::<model::ChargePoint>(car, stream)? {
            curves_b += d.bytes;
            if want.contains(&"curves") && d.bytes > 0 && meets(&d) {
                items.push(StorageDay {
                    series: "curves",
                    source: word,
                    sources: sources(),
                    date: d.date,
                    bytes: d.bytes,
                });
            }
        }
    }
    let (logs, logs_b) = log_days(e, &c, a, b);
    if want.contains(&"logs") {
        for (date, bytes) in logs {
            items.push(StorageDay {
                series: "logs",
                source: "can",
                sources: super::source_refs(&[model::Origin::Smo]),
                date,
                bytes,
            });
        }
    }
    let rows_b = data_dir(e).map_or(0, |d| files_bytes(&d.join("db").join("cars").join(car.to_string())));
    let order = |s: &str| STORAGE_KINDS.iter().position(|k| *k == s).unwrap_or(9);
    // (a cursor names the viewer's zone as every paged list's does, though these days are UTC's)
    let sig = format!("storage|{car}|{want:?}|{}|{}", period.sig(), e.zone_sig());
    let page = paginate(
        items,
        |d| (0.0, format!("{}|{}|{}", d.date, 9 - order(d.series), d.source)),
        true,
        &sig,
        paging,
        false,
    )?;
    let kinds = vec![
        Kind { kind: "logs", label: "CAN logs (sealed)", bytes: logs_b },
        Kind { kind: "series", label: "Time series", bytes: series_b },
        Kind { kind: "curves", label: "Charge curves", bytes: curves_b },
        Kind { kind: "rows", label: "Drives, charges, states", bytes: rows_b },
    ];
    let total = kinds.iter().map(|k| k.bytes).sum();
    Ok(super::scoped_days(e, &c, Storage { kinds, total_bytes: total, items: page.items, next: page.next }))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Growth {
    pub date: String,
    pub bytes: u64,
}

/// `/system/storage`, but for the free space (the web server adds it).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerStorage {
    pub kinds: Vec<Kind>,
    pub total_bytes: u64,
    /// Bytes added on each of the last 30 full UTC days (every car's live data: logs, series, curves).
    pub growth: Vec<Growth>,
    pub growth_per_day_bytes: Option<u64>,
}

/// The server's stored data: every car's, imported history apart, the server's own files (accounts, settings,
/// places, the fleet list) and the offline map tiles. One pass over each car's days; the per-day sums are kept only for the last 31 days.
pub fn server_storage(e: &Engine, now_ms: u64) -> QResult<ServerStorage> {
    let db = e.db();
    let utc = crate::tz::zone("UTC");
    let today = crate::tz::date_str(now_ms, utc);
    let first = crate::tz::date_str(now_ms.saturating_sub(31 * 86_400_000), utc);
    let mut growth: BTreeMap<String, u64> = BTreeMap::new();
    let mut add = |date: &str, b: u64| {
        if date >= first.as_str() && date < today.as_str() {
            *growth.entry(date.to_string()).or_default() += b;
        }
    };
    let (mut logs, mut series, mut rows, mut imported) = (0u64, 0u64, 0u64, 0u64);
    let data = data_dir(e);
    // (a damaged month's pack is missing from its month alone)
    let points = |car: CarId, stream: model::Stream| -> QResult<Vec<db::DayInfo>> {
        let mut days = db.days_past_damage::<model::Sample>(car, stream)?;
        days.extend(db.days_past_damage::<model::ChargePoint>(car, stream)?);
        Ok(days)
    };
    for car in super::all_cars(e)? {
        let Some(c) = db.car(car)? else { continue };
        let (days, total) = log_days(e, &c, 0, u64::MAX);
        logs += total;
        for (d, b) in &days {
            add(d, *b);
        }
        // (the car's logs and every API and local TeslaMate it is read from)
        for stream in model::Stream::LIVE {
            for d in points(car, stream)? {
                series += d.bytes;
                add(&d.date, d.bytes);
            }
        }
        for stream in model::Stream::IMPORTED {
            for d in points(car, stream)? {
                imported += d.bytes;
            }
        }
        rows += data.map_or(0, |d| files_bytes(&d.join("db").join("cars").join(car.to_string())));
    }
    // the uploaded TeslaMate backups an import keeps (sealed, up to 64 GB each): their own kind, not the server's
    let backups = data.map_or(0, |d| tree_bytes(&d.join("web").join("imports"), 3));
    // the server's own: the fleet list, places, settings, the key/value store, accounts, the audit log, the SMO app
    // logs and connection readings, the Sentry USB's logs, the upload tokens, the Wall Connectors' sessions, the web
    // side
    let own_dirs = [
        "accounts",
        "audit",
        "tokens",
        "web",
        model::Stream::WallConnector.dir_name(),
        ingest::app_logs::DIR,
        ingest::link::DIR,
        ingest::pi_logs::DIR,
    ];
    let own = data.map_or(0, |d| {
        files_bytes(&d.join("db"))
            + tree_bytes(&d.join("db").join("kv"), 4)
            + own_dirs.iter().map(|x| tree_bytes(&d.join(x), 4)).sum::<u64>()
    });
    let own = own.saturating_sub(backups);
    let kinds = vec![
        Kind { kind: "logs", label: "CAN logs (sealed)", bytes: logs },
        Kind { kind: "series", label: "Time series and charge curves", bytes: series },
        Kind { kind: "rows", label: "Drives, charges, states", bytes: rows },
        Kind { kind: "imported", label: "Imported from TeslaMate and TeslaFi", bytes: imported },
        Kind { kind: "server", label: "Accounts, settings and places", bytes: own },
        Kind { kind: "import_uploads", label: "TeslaMate backups uploaded to import", bytes: backups },
        Kind { kind: "tiles", label: "Offline map tiles", bytes: data.map_or(0, |d| tree_bytes(&d.join("maps"), 3)) },
    ];
    let total = kinds.iter().map(|k| k.bytes).sum();
    let growth: Vec<Growth> = growth.into_iter().map(|(date, bytes)| Growth { date, bytes }).collect();
    let growth: Vec<Growth> = growth.into_iter().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect();
    // a mean over the days of the window, those without new data too (from the first day listed: a younger server
    // has fewer), not over the days that had some: a car driven now and then would look full far too soon
    let span = |from: &str| {
        let d = |x: &str| chrono::NaiveDate::parse_from_str(x, "%Y-%m-%d").ok();
        match (d(from), d(&today)) {
            (Some(a), Some(b)) => (b - a).num_days().clamp(1, 30) as u64,
            _ => growth.len() as u64,
        }
    };
    let per_day = growth.first().map(|f| growth.iter().map(|g| g.bytes).sum::<u64>() / span(&f.date).max(1));
    Ok(ServerStorage { kinds, total_bytes: total, growth, growth_per_day_bytes: per_day })
}

/// Engine figures for `/system/health`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SystemHealth {
    pub engine: crate::EngineStats,
    pub db: serde_json::Value,
    pub versions: serde_json::Value,
    pub timings_ms: serde_json::Value,
}

/// The files (and sockets) the process has open now (`None` where `/proc/self/fd` can't be read).
fn open_files() -> Option<u64> {
    std::fs::read_dir("/proc/self/fd").ok().map(|d| d.count() as u64)
}

pub fn system_health(e: &Engine) -> SystemHealth {
    let s = e.stats();
    let d = e.db().stats();
    let per = |total: u64, n: u64| if n == 0 { None } else { Some(total as f64 / n as f64) };
    SystemHealth {
        timings_ms: serde_json::json!({
            "decode_per_log": per(s.decode_ms_total, s.logs_decoded + s.logs_left_out),
            "rebuild_per_window": per(s.rebuild_ms_total, s.windows_rebuilt),
        }),
        versions: serde_json::json!({
            "db_format": db::FORMAT_VERSION,
            "timeline_rules": timeline::RULES_VERSION,
            "decode": records::DECODE_VERSION,
            "import_mapping": import::MAPPING_VERSION,
        }),
        db: serde_json::json!({
            "cars": d.cars, "fleet_bytes": d.fleet_bytes, "open_cars": d.open_cars, "open_bytes": d.open_bytes,
            "cars_opened": d.cars_opened, "tables_read": d.tables_read,
            "cars_opened_last_min": d.cars_opened_last_min, "tables_read_last_min": d.tables_read_last_min,
            "max_open_cars": d.max_open_cars, "open_files": open_files(), "open_files_limit": vault::open_files_limit(),
            "cache_bytes": d.cache_bytes,
            "cache_entries": d.cache_entries, "cache_limit_bytes": d.cache_limit_bytes,
            "cache_limit_from": d.cache_limit_from, "cache_cap_bytes": d.cache_cap_bytes,
            "fleet_commits": d.fleet_commits, "fleet_syncs": d.fleet_syncs, "fleet_max_batch": d.fleet_max_batch,
        }),
        engine: s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{Hash, Hasher};

    fn hash(v: &impl Hash) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    }

    /// The kept hours and charge fills of a car without lone rows stay: what they are stamped with is what it was.
    #[test]
    fn sites_without_lone_rows_are_stamped_as_before() {
        let spans = vec![(1, 5, ImportSite::Teslamate), (8, 90, ImportSite::Teslafi)];
        let sites = Sites { spans: spans.clone(), lone: vec![(10, 20, ImportSite::Teslamate)] };
        let none = sites.over(30, 40);
        assert_eq!(format!("{none:?}"), "Sites([(1, 5, Teslamate), (8, 90, Teslafi)])");
        assert_eq!(hash(&none), hash(&spans));
        assert_ne!(format!("{sites:?}"), format!("{none:?}"));
        assert_ne!(hash(&sites), hash(&none));
        assert!(sites.over(19, 40).has_lone() && !none.has_lone());
    }

    #[test]
    fn a_lone_row_shows_its_own_time_and_no_more() {
        let (tm, tf) = (ImportSite::Teslamate, ImportSite::Teslafi);
        let sites = Sites { spans: vec![(0, 100, tm)], lone: vec![(10, 20, tf)] };
        assert_eq!([9, 10, 19, 20].map(|t| sites.shows(tf, t)), [false, true, true, false]);
        assert_eq!([9, 10, 19, 20].map(|t| sites.shows(tm, t)), [true, false, false, true]);
        assert!(!sites.keeps_within(Source::Teslafi, 5, 50), "not an update seen between two polls around it");
        assert!(sites.keeps_within(Source::Teslamate, 12, 15));
        assert!(sites.keeps_within(Source::Teslafi, 5, 100), "nothing is hidden where the span ends");
    }
}
