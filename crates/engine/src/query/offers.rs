//! The updates a car was offered ([`crate::offers`]), as the pages show them: `/cars/{car}/update-offers`, the
//! timeline's `update_offered` and `update_gone` rows, the Overview's word of an update that went, and the events for
//! MQTT. Never why one went: only when it was last seen waiting and first seen gone.

use super::timeline::Row;
use super::{QResult, Scoped, SourceRef, Sources, car_of, r, scoped, source_refs};
use crate::Engine;
use crate::offers::{End, Offer, Outcome, Step};
use db::UpdateRow;
use model::{CarId, ImportSite, Inputs, Origin, Source};
use serde::Serialize;

/// How long the Overview tells that an update went.
const TOLD_MS: u64 = 7 * 86_400_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepView {
    /// `offered`, `downloading`, `downloaded`, `scheduled`, `installing`.
    pub kind: &'static str,
    pub first_ms: u64,
    pub last_ms: u64,
    /// The highest % seen in it.
    pub pct: Option<f64>,
}

impl From<&Step> for StepView {
    fn from(s: &Step) -> StepView {
        StepView { kind: s.kind.word(), first_ms: s.first_ms, last_ms: s.last_ms, pct: r(s.pct, 0) }
    }
}

/// One update a car was offered.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OfferView {
    pub id: String,
    pub version: Option<String>,
    /// The version the car ran then.
    pub installed_version: Option<String>,
    /// `waiting`, `not_heard` (no input said in the last day that it waits, none surely that it went), `installed`,
    /// `gone`, `replaced`.
    pub state: &'static str,
    /// When it was first seen, and whether that is when it was offered (false: it waited already when the server
    /// began to keep this).
    pub first_ms: u64,
    pub first_known: bool,
    pub last_waiting_ms: u64,
    /// The highest % downloaded that was seen.
    pub download_pct: Option<f64>,
    pub steps: Vec<StepView>,
    /// It ended between the two: last seen waiting, first seen otherwise. Null while it has not.
    pub ended_from_ms: Option<u64>,
    pub ended_to_ms: Option<u64>,
    /// The version that took its place (`replaced`).
    pub replaced_by: Option<String>,
    /// The car ran it later, after it had gone.
    pub installed_later_ms: Option<u64>,
    /// The car said it was in service mode in the time it went in.
    pub service_mode: bool,
    /// What told that it waited, and what told how it ended.
    pub sources: Vec<SourceRef>,
    pub ended_sources: Vec<SourceRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Offers {
    /// Newest first.
    pub items: Vec<OfferView>,
}

/// An update that waited and is gone, as the Overview tells it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateGone {
    pub version: Option<String>,
    /// Last seen waiting, first seen gone.
    pub from_ms: u64,
    pub to_ms: u64,
    pub service_mode: bool,
    pub sources: Vec<SourceRef>,
}

/// An offer with what the pages say beside it.
struct Known {
    offer: Offer,
    /// A live input told of it, an import did.
    live: bool,
    imported: bool,
    waits: bool,
}

impl Known {
    fn sources(&self) -> Vec<SourceRef> {
        let mut v: Vec<Origin> = self.offer.inputs.iter().map(Origin::from).collect();
        if self.imported {
            v.push(Origin::Import(ImportSite::Teslafi));
        }
        source_refs(&v)
    }

    fn row_sources(&self) -> Sources {
        if self.live {
            Sources::of(Source::Live, self.offer.inputs)
        } else {
            Sources::of(Source::Teslafi, Inputs::NONE)
        }
    }
}

fn origins(i: Inputs) -> Vec<SourceRef> {
    source_refs(&i.iter().map(Origin::from).collect::<Vec<_>>())
}

/// Every offer, oldest first: the live inputs' and the imports', one that both told of once. One no input told the end
/// of is taken as installed when a stored update of the car has its version.
fn known(e: &Engine, car: CarId) -> QResult<Vec<Known>> {
    let db = e.db();
    let (mut live, waits) = crate::offers::offers(db, car)?;
    let mut alone: Vec<Offer> = Vec::new();
    let mut both: Vec<usize> = Vec::new();
    for o in crate::offers::imported(db, car)? {
        match crate::offers::with_imported(&mut live, &o) {
            Some(i) => both.push(i),
            None => alone.push(o),
        }
    }
    let n = live.len();
    let mut all: Vec<Known> = live
        .into_iter()
        .enumerate()
        .map(|(i, offer)| Known { offer, live: true, imported: both.contains(&i), waits: waits && i + 1 == n })
        .collect();
    all.extend(alone.into_iter().map(|offer| Known { offer, live: false, imported: true, waits: false }));
    all.sort_by_key(|k| k.offer.first_ms);
    if all.iter().any(|k| k.offer.end.is_none() && !k.waits) {
        let rows = crate::pipeline::all_rows::<UpdateRow>(db, car, 0, u64::MAX, None)?;
        for k in all.iter_mut().filter(|k| k.offer.end.is_none() && !k.waits) {
            k.offer.end = installed_by(&k.offer, &rows);
        }
    }
    Ok(all)
}

/// The first stored update to the version of `o` after it was offered.
fn installed_by(o: &Offer, rows: &[UpdateRow]) -> Option<End> {
    let v = o.version.as_deref()?;
    let end = |u: &UpdateRow| u.update.end_ms.unwrap_or(u.update.start_ms);
    let u = rows
        .iter()
        .filter(|u| !crate::firmware::is_fingerprint(u.id) && super::software::agree(&u.update.version, v))
        .filter(|u| end(u) >= o.first_ms)
        .min_by_key(|u| end(u))?;
    let to_ms = end(u);
    Some(End {
        outcome: Outcome::Installed,
        from_ms: o.last_ms.min(to_ms),
        to_ms,
        known_ms: to_ms,
        inputs: u.update.inputs,
        by: None,
        service: false,
    })
}

fn view(k: &Known) -> OfferView {
    let (o, end) = (&k.offer, k.offer.end.as_ref());
    let state = match end.map(|x| x.outcome) {
        Some(Outcome::Installed) => "installed",
        Some(Outcome::Gone) => "gone",
        Some(Outcome::Replaced) => "replaced",
        None if k.waits => "waiting",
        None => "not_heard",
    };
    OfferView {
        id: o.first_ms.to_string(),
        version: o.version.clone(),
        installed_version: o.installed.clone(),
        state,
        first_ms: o.first_ms,
        first_known: !o.from_start,
        last_waiting_ms: o.last_ms,
        download_pct: r(o.pct(), 0),
        steps: o.steps.iter().map(StepView::from).collect(),
        ended_from_ms: end.map(|x| x.from_ms),
        ended_to_ms: end.map(|x| x.to_ms),
        replaced_by: end.and_then(|x| x.by.clone()),
        installed_later_ms: o.ran_ms,
        service_mode: end.is_some_and(|x| x.service),
        sources: k.sources(),
        ended_sources: end.map(|x| origins(x.inputs)).unwrap_or_default(),
    }
}

/// `/cars/{car}/update-offers`: the updates the car was offered, newest first (all that are kept, a few hundred at
/// most).
pub fn offers(e: &Engine, car: CarId) -> QResult<Scoped<Offers>> {
    let c = car_of(e, car)?;
    Ok(scoped(&c, Offers { items: known(e, car)?.iter().rev().map(view).collect() }))
}

/// The update that went in the last days, for the Overview: none once the car ran it after all, or another is offered.
pub(crate) fn recent_gone(e: &Engine, car: CarId, now_ms: u64) -> Option<UpdateGone> {
    let o = crate::offers::last_gone(e.db(), car).ok().flatten()?;
    let end = o.end.as_ref()?;
    if o.ran_ms.is_some() || now_ms.saturating_sub(end.to_ms) > TOLD_MS {
        return None;
    }
    Some(UpdateGone {
        version: o.version.clone(),
        from_ms: end.from_ms,
        to_ms: end.to_ms,
        service_mode: end.service,
        sources: origins(end.inputs),
    })
}

/// The timeline's rows: each update offered, when it was, and each one gone, from when it was last seen waiting to when
/// it was first seen gone. An installed one has its update row.
pub(crate) fn timeline_rows(e: &Engine, car: CarId, out: &mut Vec<Row>) -> QResult<()> {
    for k in known(e, car)? {
        let o = &k.offer;
        let id = serde_json::json!({ "update_offer": o.first_ms.to_string() });
        if !o.from_start {
            out.push(row("update_offered", o.first_ms, o.first_ms, o, k.row_sources(), id.clone()));
        }
        if let Some(end) = o.end.as_ref().filter(|x| x.outcome == Outcome::Gone) {
            let from = Sources::of(Source::Live, end.inputs);
            out.push(row("update_gone", end.from_ms, end.to_ms, o, from, id));
        }
    }
    Ok(())
}

fn row(kind: &'static str, a: u64, z: u64, o: &Offer, from: Sources, reference: serde_json::Value) -> Row {
    Row {
        id: format!("{kind}:{a}"),
        kind,
        start_ms: a,
        end_ms: Some(z),
        start: None,
        end: None,
        odometer_km: None,
        distance_km: None,
        duration_ms: Some(z.saturating_sub(a)),
        soc_end_pct: None,
        soc_delta_pct: None,
        range_end_km: None,
        range_delta_km: None,
        energy_delta_kwh: None,
        energy_basis: None,
        outside_avg_c: None,
        cost: None,
        reference: Some(reference),
        parked_ms: None,
        awake_reasons: Vec::new(),
        gap_reason: None,
        from,
        value_sources: Default::default(),
        flags: None,
        version: o.version.clone(),
        version_source: None,
        detected_by: None,
        changed_modules: None,
        ends: Default::default(),
    }
}

/// The events of `[a, b)` as MQTT sends them, with an id each: an update offered (when it was first seen), and one gone
/// (when that was sure, some minutes after it went). Of the live inputs only, and none that waited before the server
/// began to keep this.
pub fn events(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<(String, u64, mqtt::Event)>> {
    let mut out = Vec::new();
    for o in crate::offers::offers(e.db(), car)?.0 {
        let id = o.first_ms.to_string();
        let gone = o.end.as_ref().filter(|x| x.outcome == Outcome::Gone);
        if !o.from_start {
            let (at_ms, version, installed) = (o.first_ms, o.version.clone(), o.installed.clone());
            out.push((id.clone(), at_ms, mqtt::Event::UpdateOffered { car, at_ms, version, installed }));
        }
        if let Some(x) = gone {
            let ev = mqtt::Event::UpdateGone {
                car,
                at_ms: x.known_ms,
                version: o.version.clone(),
                installed: o.installed.clone(),
                last_waiting_ms: x.from_ms,
                first_gone_ms: x.to_ms,
                service_mode: x.service,
            };
            out.push((id, x.known_ms, ev));
        }
    }
    out.retain(|(_, at, _)| (a..b).contains(at));
    Ok(out)
}
