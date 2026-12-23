//! Reports → Wall Connector: `GET /api/v1/wall-connector-report` (docs/ui-api.md, "Reports: Wall Connector"). A
//! Wall Connector is shared by the cars that charge at its place, so its report is the fleet's, not a car's.
//!
//! **Which car a session charged** ([`attributed`], shared with the charge page's energy from the wall). An admin's
//! word ([`assign`]: `PUT /integrations/wall-connectors/{id}/sessions/{session}/car`, audited) wins; otherwise the
//! car is found ([`pick`]) among the cars the connector charges (every car when it names none): from their AC
//! charges that overlap the session and are not at another place (matched from the position as the places are now;
//! no position, or a connector without a place: a place not known), and for a session going on their live values;
//! one car is it, of several the only one known to be at the place or the clear best match of coverage, power and
//! energy, else an unknown car's (with why). A DC charge is never a Wall Connector's. One car is never given to
//! sessions of two connectors at once. A car marked sold is never one of the cars looked for by its live values, nor
//! for a session that began after the day it was sold (its charges tell no such session's car; with no day typed,
//! none); an admin's word and a car kept before still name it, with its charges. The car found for a session going on
//! is written down as it is found ([`remember`]), so that a restart does not lose it: it is the car again only where
//! the charges and live values tell none (or several alike including it) and no charge of that car that belongs to the
//! session speaks against it, and better evidence changes it. It is so only for a session going on or one that ended
//! less than [`SETTLE_MS`] ago (the cars' charges have not come in yet; [`SETTLE_ELSEWHERE_MS`] when its place is not
//! known and a charge of it tells it, as long as the upkeep waits to keep it): after that the charges tell the car or
//! none, and only a car they tell is kept ([`remember`]). The cars charging now are laid over the session going on only
//! while the connector's last reading of it is no older than a gap (a connector out of reach tells nothing of who
//! charges now).
//!
//! **Who sees what.** Every signed-in account reads it, over the cars it may see: those cars' sessions in detail,
//! nothing of the rest: other cars' sessions (and an unknown car's, for an account that does not see every car,
//! admin or not) are left out whole, from the totals, shares, efficiency and days too, so no window it asks for shows
//! one. Nor does such an account get the lifetime counters or the temperatures now of a connector that may charge a car it does not see.
//! An account that does not see every car (an admin of some cars too) sees only the connectors that charge one of
//! its cars (or name no car), and a connector's place only where the places allow it (a watch account: the places
//! its cars have used); another connector is `404 no_such_wall_connector`. An admin of some cars changes the car
//! of their own cars' sessions only. No address or serial number is in it.
//!
//! The sessions (`items`) download as CSV (`format=csv`).

use super::wall_connector::{WallConnectorService, share_of};
use crate::ctx::{Admin, target_of_car};
use crate::{ApiError, ApiResult, AppState, JsonBody, Params, Viewer, ids};
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use model::{CarId, Charge, ChargeKind, PlaceId};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use wallconnector::{Connector, ServiceError, Session};

const DAY_MS: u64 = 86_400_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/wall-connector-report", get(report))
        .route("/api/v1/wall-connector-report/live", get(live))
        .route("/api/v1/integrations/wall-connectors/{id}/sessions/{session}/car", axum::routing::put(assign))
}

/// How a session's car is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum How {
    /// An admin said it ([`assign`]).
    Admin,
    /// Found from the cars' charges and live values ([`pick`]): kept on the session once it ended, else worked out
    /// as it is read.
    Auto,
    /// No car could be told.
    Unknown,
}

impl How {
    pub(super) fn word(self) -> &'static str {
        match self {
            How::Admin => "admin",
            How::Auto => "auto",
            How::Unknown => "unknown",
        }
    }
}

/// Why no car could be told for a session (for an account that sees every car only: it says other cars charged).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    /// No AC charge of a car the connector charges overlaps it, and no such car charges now.
    NoCharge,
    /// Several cars charged then, at that place or where it is not known, and neither the power nor the energy
    /// tells them apart.
    Several,
}

impl Why {
    pub(super) fn word(self) -> &'static str {
        match self {
            Why::NoCharge => "no_charge",
            Why::Several => "several",
        }
    }
}

/// A session with the car it charged and that car's charge.
pub(super) struct Attributed {
    pub connector: Connector,
    pub session: Session,
    pub car: Option<CarId>,
    /// The car's charge that shares the session most.
    pub charge: Option<Charge>,
    /// Every charge of the car the session went to (a car asleep in the middle has its charge in parts).
    pub charges: Vec<Charge>,
    pub how: How,
    pub why: Option<Why>,
    /// The car found is known to be at the connector's place (its charge's position, or its live one).
    pub here: bool,
    /// The car found was told by its charges alone ([`Case::by_charge`]): what the upkeep notes as found with a charge.
    pub by_charge: bool,
}

/// A car's clock and the connector's may differ: a charge's times are widened by this much when they are laid over
/// a session.
const SKEW_MS: u64 = 5 * 60_000;
/// A charge whose position is this far outside the connector's place's circle is another place's.
const PLACE_MARGIN_M: f64 = 250.0;
/// Of several cars, the best is taken only when its match is this much better than the next one's (0 to 3).
const CLEAR_LEAD: f64 = 0.35;

/// How long `s` and `ch` overlap (the charge widened by [`SKEW_MS`]), when that is enough to be the same charge.
fn overlap(s: &Session, ch: &Charge) -> Option<u64> {
    wallconnector::overlaps(s, ch.start_ms.saturating_sub(SKEW_MS), ch.end_ms.saturating_add(SKEW_MS))
}

/// Metres between two points (haversine).
fn metres(a: (f64, f64), b: (f64, f64)) -> f64 {
    let r = 6_371_000.0_f64;
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let (dla, dlo) = ((b.0 - a.0).to_radians(), (b.1 - a.1).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * r * h.sqrt().asin()
}

/// Where a point is against the connector's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum At {
    /// Far from it: another place's charge.
    Elsewhere,
    /// Not known (no position, or the connector has no place).
    Unknown,
    /// At it (its circle and [`PLACE_MARGIN_M`]).
    Here,
}

/// Where `pos` is against `place`. The place is matched as every read matches it (from the position, as the places
/// are now: a charge built before the place was saved, or moved since, still counts).
fn at(place: Option<&model::Place>, pos: Option<(f64, f64)>) -> At {
    match (place, pos) {
        (Some(p), Some(x)) if metres((p.lat, p.lon), x) <= p.radius_m + PLACE_MARGIN_M => At::Here,
        (Some(_), Some(_)) => At::Elsewhere,
        _ => At::Unknown,
    }
}

/// The cars' AC charges from `from` to `to` (a day either side), with where each is against the connector's place
/// (DC is never a Wall Connector's). Those at another place than the connector's are not the charges a Wall Connector
/// there can have given: the caller sets them apart (they still tell their car was elsewhere). They are the charges the
/// pages show ([`engine::query::charges::shown_charges`]): an import's copy of a live charge would count its energy and
/// its cost twice.
fn charges(e: &Engine, cars: &[CarId], place: Option<&model::Place>, from: u64, to: u64) -> Vec<(Charge, At)> {
    let (a, b) = (from.saturating_sub(DAY_MS), to.saturating_add(DAY_MS));
    let mut out = Vec::new();
    for c in cars {
        let shown = engine::query::charges::shown_charges(e, *c, a, b).unwrap_or_default();
        for ch in shown.into_iter().filter(|ch| ch.kind != Some(ChargeKind::Dc)) {
            let where_ = at(place, ch.position.as_ref().map(|p| (p.lat, p.lon)));
            out.push((ch, where_));
        }
    }
    out
}

/// How alike two figures are, 0 to 1 (`None` when one is missing).
fn alike(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    let (a, b) = (a.filter(|x| *x > 0.0)?, b.filter(|x| *x > 0.0)?);
    Some(1.0 - ((a - b).abs() / a.max(b)).min(1.0))
}

/// One car's case for a session.
#[derive(Clone)]
struct Case {
    car: CarId,
    /// Its charge that overlaps the session most (none: told from its live values alone).
    charge: Option<Charge>,
    /// All its charges counted for the session.
    charges: Vec<Charge>,
    at: At,
    /// How much of the shorter of the session and its charges they share and how alike their power and energy are
    /// (up to 3), and, for a session going on, how alike its charger's power is now (up to 3 more).
    score: f64,
    /// Enough to be the one on it ([`STRONG_COVER_HERE`], [`STRONG_COVER_UNKNOWN`]): a weak case is never picked,
    /// even alone (a car that unplugged just before, or charged where it is not known, is not the one).
    strong: bool,
    /// A weak case whose weakness may come from a part of the car's charging that is missing (see [`lacks_a_part`]):
    /// it says nothing against the car found for the session before.
    partial: bool,
    /// Strong from its charges alone, before any live values are laid over it: a car whose charge of the session is
    /// weak and that its live values alone made strong was not told by a charge, so it is not noted as found with one
    /// ([`remember`]) and settles no tie later.
    by_charge: bool,
}

impl Case {
    /// The car found for the session before, with nothing but that to say for it (no charge, nor live values, tells
    /// it now): its place is not known and it ranks last.
    fn prior(car: CarId) -> Case {
        Case {
            car,
            charge: None,
            charges: Vec::new(),
            at: At::Unknown,
            score: 0.0,
            strong: true,
            partial: false,
            by_charge: false,
        }
    }
}

/// A car's charges at the connector's place must share at least this much of the shorter of the session and them.
const STRONG_COVER_HERE: f64 = 0.5;
/// Charges whose place is not known (no position, or a connector without a place) must share this much, and their
/// energy (or, without it, their power) be this alike to the session's.
const STRONG_COVER_UNKNOWN: f64 = 0.8;
const STRONG_ALIKE: f64 = 0.7;
/// A car charging now whose place is not known: its charger's power this alike to the connector's.
const STRONG_LIVE_POWER: f64 = 0.85;

/// A car at the connector's place whose figures are known must have them at least this alike to the session's: its
/// charge's energy (else its power), or its charger's power now.
const HERE_ALIKE: f64 = 0.4;
const HERE_LIVE_POWER: f64 = 0.5;

/// Whether `ch` belongs to session `s` of a connector whose sessions are `all`: it shares at least half of the
/// shorter of the two (one that only touches the session, the car leaving just before or plugging in just after,
/// is not part of it), on their own times (the clocks' skew lets a charge be found, it adds nothing to how much they
/// share); and of the connector's sessions it shares most with this one, unless it holds most of this one too (a
/// charge going on over two sessions, the connector's session cut in two, is each one's).
fn belongs(s: &Session, ch: &Charge, all: &[Session]) -> Option<u64> {
    overlap(s, ch)?;
    let o = s.overlap_ms(ch.start_ms, ch.end_ms);
    let real = s.end_ms.unwrap_or(s.last_ms).saturating_sub(s.start_ms).max(1);
    let charge_len = ch.end_ms.saturating_sub(ch.start_ms).max(1);
    if o == 0 || o.saturating_mul(2) < charge_len.min(real) {
        return None;
    }
    if o.saturating_mul(2) >= real {
        return Some(o);
    }
    let theirs = |x: &Session| x.overlap_ms(ch.start_ms, ch.end_ms);
    let beaten = all.iter().filter(|x| x.id != s.id).any(|x| {
        let t = theirs(x);
        t > o || (t == o && x.start_ms < s.start_ms)
    });
    (!beaten).then_some(o)
}

/// Each car's case for session `s` (of a connector whose sessions are `all`) from its charges `chs` (none when no
/// charge of it belongs to the session).
fn cases(s: &Session, all: &[Session], chs: &[(Charge, At)], cars: &[CarId]) -> Vec<Case> {
    let real = s.end_ms.unwrap_or(s.last_ms).saturating_sub(s.start_ms).max(1);
    let len = real.max(60_000);
    let mut out = Vec::new();
    for &car in cars {
        let mine: Vec<(&Charge, At, u64)> = chs
            .iter()
            .filter(|(ch, _)| ch.car == car)
            .filter_map(|(ch, a)| belongs(s, ch, all).map(|o| (ch, *a, o)))
            .collect();
        let Some((best, _, _)) = mine.iter().max_by_key(|x| x.2) else { continue };
        // (a car asleep in the middle of a session has its charge in two: they are summed; a session longer than the
        // charge, the car left plugged in once full, is covered by a charge that lies within it)
        let charged: u64 = mine.iter().map(|x| x.0.end_ms.saturating_sub(x.0.start_ms)).sum::<u64>().max(60_000);
        let cover = (mine.iter().map(|x| x.2).sum::<u64>() as f64 / len.min(charged) as f64).min(1.0);
        let power = alike(s.power_peak_kw, mine.iter().filter_map(|x| x.0.power_max_kw).reduce(f64::max));
        let wall = s.energy_kwh();
        // (a charge that belongs to several sessions, the car unplugged and plugged in again while it charged, gives
        // each its share of its energy, by the time it shares with each: the whole of it is no session's)
        let share = |ch: &Charge, o: u64| {
            let others: u64 = all.iter().filter(|x| x.id != s.id).filter_map(|x| belongs(x, ch, all)).sum();
            o as f64 / (o + others).max(1) as f64
        };
        let pack: f64 =
            mine.iter().filter_map(|x| x.0.energy_used_kwh.or(x.0.energy_added_kwh).map(|k| k * share(x.0, x.2))).sum();
        // (a part of the car's charging that has no energy, such as a charge split in two by a restart whose first part
        // the pack did not count, is no part of the pack's energy: the wall's is weighed for the time that has one)
        let (counted, all_time) = mine.iter().fold((0u64, 0u64), |(c, a), x| {
            let known = x.0.energy_used_kwh.or(x.0.energy_added_kwh).is_some();
            (if known { c + x.2 } else { c }, a + x.2)
        });
        let part = if pack > 0.0 && counted > 0 && counted < all_time { counted as f64 / all_time as f64 } else { 1.0 };
        // (the pack takes less than the wall gives: up to a fifth goes in losses)
        let energy = alike(wall.map(|w| w * 0.9 * part), (pack > 0.0).then_some(pack));
        let at = mine.iter().map(|x| x.1).max().unwrap_or(At::Unknown);
        let strong = match at {
            // (at the place, and its figures not unlike the session's where they are known)
            At::Here => cover >= STRONG_COVER_HERE && energy.or(power).is_none_or(|x| x >= HERE_ALIKE),
            _ => {
                cover >= STRONG_COVER_UNKNOWN
                    && match energy {
                        Some(e) => e >= STRONG_ALIKE,
                        None => power.is_some_and(|p| p >= STRONG_LIVE_POWER),
                    }
            }
        };
        let score = cover + power.unwrap_or(0.5) + energy.unwrap_or(0.5);
        let partial = !strong
            && cover >= if at == At::Here { STRONG_COVER_HERE } else { STRONG_COVER_UNKNOWN }
            && wall.is_some_and(|w| {
                let first = mine.iter().map(|x| x.0.start_ms).min().unwrap_or(s.start_ms);
                lacks_a_part(w * 0.9 * part, pack, s.start_ms, first)
            });
        let charges = mine.iter().map(|x| x.0.clone()).collect();
        out.push(Case { car, charge: Some((*best).clone()), charges, at, score, strong, partial, by_charge: strong });
    }
    out
}

/// Whether a car's charging may lack a part: the pack took less than the wall gave (`expected`, the wall's energy less
/// its losses, for the time the pack has an energy for) and its charges begin later than the session by more than the
/// clocks' skew (a charge split by a restart whose first part is not in the db: the car's charge covers the second
/// part alone). Then the pack's energy being unlike the wall's tells nothing against the car.
fn lacks_a_part(expected: f64, pack: f64, session_start: u64, first_charge_start: u64) -> bool {
    pack > 0.0 && pack < expected && first_charge_start > session_start.saturating_add(SKEW_MS)
}

/// The cars charging now, from their live values: AC, not at another place than the connector's, with how alike
/// their charger's power is to the connector's (for an open session only).
fn live_cases(e: &Engine, place: Option<&model::Place>, power_kw: Option<f64>, cars: &[CarId]) -> Vec<Case> {
    let mut out = Vec::new();
    for &car in cars {
        // (a car marked sold is never the one charging: its last values are stale, it is not a candidate)
        if engine::query::fleet::is_sold(e, car) {
            continue;
        }
        let Ok(v) = engine::query::now::now_view(e, car, engine::query::vehicle::BuildRead::Kept) else { continue };
        let charging = v.state == "charging" || v.charge.status.as_ref().is_some_and(|x| x.value == "charging");
        let ac = v.charge.kind.as_ref().is_none_or(|k| k.value != "dc");
        if !charging || !ac {
            continue;
        }
        let pos = v.location.as_ref().and_then(|l| Some((l.lat.as_ref()?.value, l.lon.as_ref()?.value)));
        let here = at(place, pos);
        if here == At::Elsewhere {
            continue;
        }
        let power = alike(power_kw, v.charge.power_kw.as_ref().map(|p| p.value));
        // (at the place: it, unless its charger's power is unlike the connector's; where it is not known, only with
        // the connector's power)
        let strong = match here {
            At::Here => power.is_none_or(|p| p >= HERE_LIVE_POWER),
            _ => power.is_some_and(|p| p >= STRONG_LIVE_POWER),
        };
        out.push(Case {
            car,
            charge: None,
            charges: Vec::new(),
            at: here,
            score: 1.0 + power.unwrap_or(0.5) * 2.0,
            strong,
            partial: false,
            by_charge: false,
        });
    }
    out
}

/// The car of a session no admin gave one, from the cases: of the strong ones, one car, or of several the one at the
/// place when only it is known to be, else the clear best match; `Err` says why there is none (no strong case at
/// all: no charge fits).
///
/// `prior` is the car found for the session before (an open one's, kept so a restart does not lose it), when it may
/// still be one (it is a candidate, no charge of it at another place belongs to the session, no other connector's
/// session at once has it): it is the car only where the evidence tells none (no strong case, or the strong cases
/// include it and none is a clear best, unless all of those are told by their live values alone, or it was itself
/// found from live values alone ([`Prior::charged`]): it came from such values while the others' were late, so it is
/// no better evidence than theirs, charges that came in since or not), and only once every session has been given its
/// car by its evidence alone ([`settle`]), so that it never takes a car from a session that evidence tells it for.
/// Evidence that tells one car, or a clear best, changes it. A charge of that car that belongs to the session yet is
/// not enough for it (a weak case: it shares too little, or its energy is unlike the wall's) is evidence against it,
/// not an absence of evidence: then the car found before is not the car either, unless the weakness may come from a
/// part of that car's charging that is missing ([`lacks_a_part`], a charge split by a restart whose first part is not
/// in the db) and the car found before was found with a charge of its own: then it is the car, with its charge. A car
/// found from live values alone fills only an absence of evidence, so a weak charge of it is always against it.
fn pick(cases: Vec<Case>, prior: Option<Prior>) -> Result<Case, Why> {
    let (mut cases, weak): (Vec<Case>, Vec<Case>) = cases.into_iter().partition(|c| c.strong);
    if cases.is_empty() {
        // (a weak case that may lack a part is the car's only with a car found before with a charge of its own: one found
        // from live values alone may fill no evidence, and a weak charge of it is evidence, so it never makes that charge
        // the car's, to be noted as found with a charge and kept for good)
        return match prior {
            Some(p) => match weak.into_iter().find(|c| c.car == p.car) {
                None => Ok(Case::prior(p.car)),
                Some(c) if c.partial && p.charged => Ok(c),
                Some(_) => Err(Why::NoCharge),
            },
            None => Err(Why::NoCharge),
        };
    }
    if cases.iter().filter(|c| c.at == At::Here).count() == 1 && cases.len() > 1 {
        cases.retain(|c| c.at == At::Here);
    }
    cases.sort_by(|a, b| b.score.total_cmp(&a.score));
    if cases.len() == 1 || cases[0].score - cases[1].score >= CLEAR_LEAD {
        return Ok(cases.swap_remove(0));
    }
    // (cars told by their live values alone, none with a charge yet: the car found before was itself found from such
    // values, when the others' had not come in yet, so it is no better evidence than theirs and settles no tie; nor
    // does a car found from such values alone settle a tie of charges that came in since: the others' were late then
    // too, and nothing says its own charge is the better one)
    let live_only = cases.iter().all(|c| c.charge.is_none());
    let prior = prior.filter(|p| p.charged && !live_only);
    match prior.and_then(|p| cases.iter().position(|c| c.car == p.car)) {
        Some(i) => Ok(cases.swap_remove(i)),
        None => Err(Why::Several),
    }
}

/// Two sessions of different connectors overlap so much that one car cannot have charged on both: they share more
/// than [`SKEW_MS`] (the clocks, and a car moved from one to the other), or half of the shorter one.
fn at_once(a: &Session, b: &Session) -> bool {
    let shared = a.overlap_ms(b.start_ms, b.end_ms.unwrap_or(b.last_ms));
    let len = |s: &Session| s.end_ms.unwrap_or(s.last_ms).saturating_sub(s.start_ms);
    shared > 0 && shared.saturating_mul(2) >= len(a).min(len(b)).min(2 * SKEW_MS)
}

/// Whether the car found for `s` before may still be its car at `now_ms`: while it goes on, or until `wait` after it
/// ended ([`prior_wait`]: the cars' charges may not have come in yet). After that the charges tell its car or none: a
/// car found from a live value alone (a car whose Now still said it charged when another plugged in) is never the car
/// then.
fn prior_applies(s: &Session, now_ms: u64, wait: u64) -> bool {
    s.end_ms.is_none_or(|end| end.saturating_add(wait) > now_ms)
}

/// How long after the session ended the car found for it before may still be its car, given `case`, its own case among
/// the session's: the time the upkeep waits to keep a car with that case ([`remember`]), so that a read never stops using
/// the car found before while the upkeep has not kept it yet (the session would show no car, then the car again). A
/// car that a charge of its own tells and that is not known to be at the place waits [`SETTLE_ELSEWHERE_MS`], else
/// [`SETTLE_MS`] (a car with no charge is never kept, so it is never worth waiting for).
fn prior_wait(case: Option<&Case>) -> u64 {
    match case {
        Some(c) if c.charge.is_some() && c.at != At::Here => SETTLE_ELSEWHERE_MS,
        _ => SETTLE_MS,
    }
}

/// From when a car marked sold is no candidate for a session: sessions that begin at or after the returned moment (the
/// end of the day it was sold, in the car's time zone). `None` while the car is not sold; `Some(0)` when no day was
/// typed (nothing says which sessions it charged: none), or one that is not a date.
fn sold_from(e: &Engine, car: CarId) -> Option<u64> {
    let day = engine::query::fleet::sold_on(e, car)?;
    let zone = e.db().car(car).ok().flatten().map(|c| c.time_zone).unwrap_or_else(|| "UTC".into());
    let end = day
        .and_then(|d| chrono::NaiveDate::parse_from_str(&d, "%Y-%m-%d").ok())
        .and_then(|d| d.succ_opt())
        .map(|d| engine::tz::start_of(d, engine::tz::zone(&zone)));
    Some(end.unwrap_or(0))
}

/// Whether the connector's reading of `open` (its open session, as the poller has it) is current at `now_ms`: its last
/// reading is no older than a gap. A connector that stays out of reach (a restart with the connector away, Wi-Fi
/// down) keeps its last session as its status for as long as it is silent, but who charges now tells nothing of it.
fn live_is_current(open: &Session, now_ms: u64) -> bool {
    now_ms.saturating_sub(open.last_ms) <= wallconnector::session::GAP_MS
}

/// The car found for a session before ([`Session::auto_car`]), and whether it was found with a charge of its own
/// ([`Session::auto_charged`]) or from the cars' live values alone.
#[derive(Clone, Copy)]
struct Prior {
    car: CarId,
    charged: bool,
}

/// A session waiting for its car to be found: where it is in the list and the cars' cases for it.
struct Open {
    at: usize,
    found: Vec<Case>,
    /// The car found for it before, when it may still be one (a candidate): see [`pick`].
    prior: Option<Prior>,
}

/// Gives the session `o` its car from its cases, without a car a session of another connector at the same time has
/// (an admin's word, one kept, or one found before it), and with the car found for it before only when `with_prior`
/// and that car is free (when it is not, the session stays as an earlier go left it). Whether it was given a car; when
/// not, the session says why.
fn settle(out: &mut [Attributed], o: &Open, with_prior: bool) -> bool {
    let s = &out[o.at];
    let taken: Vec<CarId> = out
        .iter()
        .filter(|x| x.car.is_some() && x.connector.id != s.connector.id && at_once(&x.session, &s.session))
        .filter_map(|x| x.car)
        .collect();
    let prior = match o.prior.filter(|_| with_prior) {
        Some(p) if taken.contains(&p.car) => return false,
        prior => prior,
    };
    let found: Vec<Case> = o.found.iter().filter(|x| !taken.contains(&x.car)).cloned().collect();
    let a = &mut out[o.at];
    match pick(found, prior) {
        Ok(x) => {
            a.here = x.at == At::Here;
            (a.car, a.charge, a.charges, a.how, a.why) = (Some(x.car), x.charge, x.charges, How::Auto, None);
            a.by_charge = x.by_charge;
            true
        }
        Err(w) => {
            a.why = Some(w);
            false
        }
    }
}

/// Every session of the connectors (one, or all) from `from` to `to`, with its car (see the module's notes). One car
/// is never given to sessions of two connectors at once: the car an admin gave or one kept is the session's alone,
/// and of the sessions a car would be found for, the one it matches best has it (the others are worked out without
/// it), whichever connector or window is asked for. `now_ms` is the time now: the car found for a session before is
/// used only while the session goes on or ended less than [`SETTLE_MS`] ago, [`SETTLE_ELSEWHERE_MS`] for a car whose
/// place is not known and that a charge tells ([`prior_applies`], [`prior_wait`]), and the cars charging
/// now are laid over the session going on only while the connector's reading of it is current ([`live_is_current`]).
pub(super) fn attributed(
    e: &Engine,
    svc: &WallConnectorService,
    only: Option<&str>,
    from: u64,
    to: u64,
    now_ms: u64,
) -> Vec<Attributed> {
    attributed_as(e, svc, only, from, to, now_ms, false)
}

/// [`attributed`], and with `settling` (the upkeep deciding which car to keep: [`remember`]) the car found for a
/// session before counts whatever its age: a car is kept only once the session is older than [`prior_wait`] gives, when
/// [`prior_applies`] no longer holds, so a car that only the car found before tells (a charge with a part missing, a tie
/// it settles) would never be kept otherwise.
fn attributed_as(
    e: &Engine,
    svc: &WallConnectorService,
    only: Option<&str>,
    from: u64,
    to: u64,
    now_ms: u64,
    settling: bool,
) -> Vec<Attributed> {
    let all_cars = engine::query::all_cars(e).unwrap_or_default();
    let places = e.places();
    let near = |s: &Session, from: u64, to: u64| s.start_ms < to && s.end_ms.unwrap_or(s.last_ms) >= from;
    let mut out: Vec<Attributed> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    // every connector's sessions asked for and those a day either side (also of a connector not asked for): which
    // session a charge goes with is told among all the sessions near it, and which connector's session a car is on
    // among all connectors', whatever the connector or the window asked
    for (c, st) in svc.list() {
        let Ok(sessions) = svc.sessions(&c.id) else { continue };
        let sessions: Vec<Session> = sessions
            .into_iter()
            .filter(|s| s.charged && near(s, from.saturating_sub(DAY_MS), to.saturating_add(DAY_MS)))
            .collect();
        if sessions.is_empty() {
            continue;
        }
        // (a car marked sold is a candidate only for the sessions that began before its sale ended: its charges of
        // those still tell their car, as they did before; its live values never do, they are stale. An admin's word, or
        // a car kept before, still names one)
        let named = if c.cars.is_empty() { &all_cars } else { &c.cars };
        let sold: Vec<(CarId, u64)> = named.iter().filter_map(|&car| Some((car, sold_from(e, car)?))).collect();
        let cands_for = |s: &Session| -> Vec<CarId> {
            named
                .iter()
                .copied()
                .filter(|car| sold.iter().find(|x| x.0 == *car).is_none_or(|x| s.start_ms < x.1))
                .collect()
        };
        let (lo, hi) = (
            sessions.iter().map(|s| s.start_ms).min().unwrap_or(from),
            sessions.iter().map(|s| s.end_ms.unwrap_or(s.last_ms)).max().unwrap_or(to),
        );
        let place = c.place.and_then(|p| places.get(p));
        // (the charges of every car the connector names, a sold car's too: a session kept for it or given it by an admin
        // still has its charge, pack energy and cost, and the charge's page its energy from the wall; only `cands` are
        // looked for. Those at another place are no case, but they say their car was away then)
        let (away, chs): (Vec<_>, Vec<_>) =
            charges(e, named, place, lo, hi).into_iter().partition(|(_, a)| *a == At::Elsewhere);
        for s in &sessions {
            let of = |car: Option<CarId>| {
                car.and_then(|car| cases(s, &sessions, &chs, &[car]).pop())
                    .map_or((None, Vec::new(), false), |x| (x.charge, x.charges, x.at == At::Here))
            };
            let (car, (charge, charges, here), how) = if s.assigned {
                (s.car, of(s.car), How::Admin)
            } else if let Some(car) = s.car {
                // kept when it ended
                (Some(car), of(Some(car)), How::Auto)
            } else {
                let cands = cands_for(s);
                let mut found = cases(s, &sessions, &chs, &cands);
                if s.is_open() && st.session.as_ref().is_some_and(|o| o.id == s.id && live_is_current(o, now_ms)) {
                    // a session going on: the cars that charge now say it at once, beside their charges so far (only
                    // while the connector is read: out of reach for longer than a gap, it is not known to be going on
                    // and a car charging now may be another plug-in's)
                    let power = st.vitals.as_ref().filter(|_| !c.paused).and_then(|v| v.power_kw(c.market()));
                    for l in live_cases(e, place, power, &cands) {
                        match found.iter_mut().find(|x| x.car == l.car) {
                            Some(x) => {
                                // (its charge and its live values both say it; `by_charge` stays what its charges
                                // alone said: a weak charge made strong by live values is no charge that told it)
                                x.score += l.score;
                                x.strong |= l.strong;
                                x.at = x.at.max(l.at);
                            }
                            None => found.push(l),
                        }
                    }
                }
                // (not once the session ended and its charges had time to come in, nor when a charge of that car at
                // another place belongs to the session: it was away then)
                // (the upkeep settling which car to keep takes it whatever the session's age: see `attributed_as`)
                // (a car whose place is not known is kept only after [`SETTLE_ELSEWHERE_MS`]: it is the car until then)
                let prior = s
                    .auto_car
                    .filter(|car| cands.contains(car))
                    .filter(|&car| {
                        settling || prior_applies(s, now_ms, prior_wait(found.iter().find(|x| x.car == car)))
                    })
                    .filter(|car| !away.iter().any(|(ch, _)| ch.car == *car && belongs(s, ch, &sessions).is_some()))
                    .map(|car| Prior { car, charged: s.auto_charged });
                open.push(Open { at: out.len(), found, prior });
                (None, (None, Vec::new(), false), How::Unknown)
            };
            out.push(Attributed {
                connector: c.clone(),
                session: s.clone(),
                car,
                charge,
                charges,
                how,
                why: None,
                here,
                by_charge: false,
            });
        }
    }
    // the sessions whose car is to be found, the best match first: each takes a car no session of another connector
    // at the same time has (an admin's word, one kept, or one found before it)
    let best = |o: &Open| o.found.iter().filter(|x| x.strong).map(|x| x.score).fold(f64::NEG_INFINITY, f64::max);
    open.sort_by(|a, b| best(b).total_cmp(&best(a)));
    // (the car found for a session before is the car only where the evidence tells none, and a session that has no
    // other car to tell by must not take from one whose evidence tells that car: so every session goes by its evidence
    // alone first, and the ones it told none for go again, in the same order, with the car found before)
    let mut undecided: Vec<&Open> = Vec::new();
    for o in &open {
        if !settle(&mut out, o, false) {
            undecided.push(o);
        }
    }
    for o in undecided.into_iter().filter(|o| o.prior.is_some()) {
        settle(&mut out, o, true);
    }
    out.retain(|a| only.is_none_or(|o| o == a.connector.id) && near(&a.session, from, to));
    out.sort_by_key(|a| std::cmp::Reverse(a.session.start_ms));
    out
}
/// Keeps the car of each session that ended in the last [`REMEMBER_FOR_MS`] and that no admin gave one, once it is
/// found ([`attributed`]): from then on it no longer follows the cars' charges (a charge dated again by a rebuild
/// does not move it). An admin's word still wins, and taking it back ("work it out again") lets it be found again.
/// The car found for a session still going on is written down too, without being kept (`auto_car`, used by `pick`),
/// with whether a charge of its own told it (`auto_charged`: a car found from live values alone settles no tie; a car
/// whose charge of the session is weak and that its live values made strong counts as found from live values alone).
/// The car found before counts here whatever the session's age (`attributed_as`): a car only it tells, with its
/// charge (a charge with a part missing, a tie it settles), is kept once the session settled, when a read no longer
/// uses it.
/// The server's upkeep, every minute, off the async threads.
pub fn remember(e: &Engine, svc: &WallConnectorService, now_ms: u64) {
    let from = now_ms.saturating_sub(REMEMBER_FOR_MS);
    for a in attributed_as(e, svc, None, from, now_ms + 1, now_ms, true) {
        let s = &a.session;
        // a session going on: the car found is written down as it is (not kept: it may still change), so that a restart
        // does not lose it
        if s.is_open()
            && !s.assigned
            && s.car.is_none()
            && a.how == How::Auto
            && let Some(car) = a.car
            && (s.auto_car != Some(car) || (a.by_charge && !s.auto_charged))
            && let Err(err) = svc.note_auto(&a.connector.id, s.id, car, a.by_charge)
        {
            tracing::warn!(connector = %a.connector.id, error = %err, "a Wall Connector session's car found was not noted");
        }
        // (a car not known to be at the place, its charge's position missing or the connector's place unset, is kept
        // only later: a charge of another car at the place may still come in and tell it otherwise)
        let wait = if a.here { SETTLE_MS } else { SETTLE_ELSEWHERE_MS };
        // (only a car a charge of it tells is kept: the car found before, with no charge to say for it, is not)
        let settled = s.end_ms.is_some_and(|end| end + wait <= now_ms && end >= from);
        if settled
            && !s.assigned
            && s.car.is_none()
            && a.how == How::Auto
            && a.charge.is_some()
            && let Some(car) = a.car
            && let Err(err) = svc.remember(&a.connector.id, s.id, car)
        {
            tracing::warn!(connector = %a.connector.id, error = %err, "a Wall Connector session's car was not kept");
        }
    }
}

/// How long after it ended a session's car is looked for to be kept ([`remember`]): the cars' charges may come
/// late (TeslaFi's polls, a car's logs sent once it is home).
pub const REMEMBER_FOR_MS: u64 = 3 * DAY_MS;
/// A session's car is kept only once it ended this long ago: the cars' charges have come in (TeslaFi's polls, a
/// car's logs sent once it is home), so a car that left just before is not kept for want of the right one's.
pub const SETTLE_MS: u64 = 2 * 3_600_000;
/// A car found whose place is not known is kept only this long after the session ended (within
/// [`REMEMBER_FOR_MS`]): until then it is worked out again as it is read.
pub const SETTLE_ELSEWHERE_MS: u64 = 2 * DAY_MS;

fn round(x: f64, places: i32) -> f64 {
    (x * 10f64.powi(places)).round() / 10f64.powi(places)
}

/// What charge `ch` costs at its place's price over the wall's kWh, in those of the sessions it went with among `all`
/// that `within` picks. It is priced over all of them at once, each one's share of it ([`share_of`]) at the rates of
/// its own hours ([`engine::costs::price_at_wall`]), so its minutes and session fee count once however many sessions it
/// went with, and its page and the report give the same cost. `None` without a price.
pub(super) fn cost_within(
    e: &Engine,
    ch: &Charge,
    all: &[Attributed],
    within: impl Fn(&Attributed) -> bool,
) -> Option<(f64, String)> {
    let mut its: Vec<&Attributed> =
        all.iter().filter(|a| a.car == Some(ch.car) && a.charges.iter().any(|x| x.id == ch.id)).collect();
    its.sort_by_key(|a| a.session.start_ms);
    if !its.iter().any(|a| within(a)) {
        return None;
    }
    let sessions: Vec<(u64, u64, f64)> = its
        .iter()
        .map(|a| {
            let s = &a.session;
            let kwh = s.energy_kwh().unwrap_or(0.0) * share_of(e, s, &a.charges, ch.id);
            (s.start_ms, s.end_ms.unwrap_or(s.last_ms), kwh)
        })
        .collect();
    let (costs, currency) = engine::costs::price_at_wall(e, ch, &sessions)?;
    let sum: f64 = its.iter().zip(costs).filter(|(a, _)| within(a)).map(|(_, c)| c).sum();
    Some((round(sum, 2), currency))
}

/// A session's cost: what its charges cost in it ([`cost_within`], `all` the sessions they may have gone with), the
/// share of those without a price of their own at the connector's place's flat price (its session fee once), as is a
/// session with no charge. Empty without a price.
fn cost(e: &Engine, a: &Attributed, all: &[Attributed], kwh: f64) -> Costs {
    let flat = |kwh: f64| {
        let p = e.db().place(a.connector.place?).ok().flatten()?.price?;
        Some((kwh * p.per_kwh + p.session_fee.unwrap_or(0.0), p.currency))
    };
    let here = |x: &Attributed| x.session.id == a.session.id && x.connector.id == a.connector.id;
    let (mut costs, mut without) = (Vec::new(), a.charges.is_empty().then_some(kwh));
    for ch in &a.charges {
        match cost_within(e, ch, all, here) {
            Some(c) => costs.push(c),
            None => *without.get_or_insert(0.0) += kwh * share_of(e, &a.session, &a.charges, ch.id),
        }
    }
    costs.extend(without.and_then(flat));
    let mut by = Costs::new();
    for (amount, currency) in costs {
        *by.entry(currency).or_default() += amount;
    }
    by
}

/// What was paid, per currency: amounts of two currencies are never added.
type Costs = BTreeMap<String, f64>;

/// The amount and the currency of costs that are all in one currency.
fn in_one(costs: &Costs) -> Option<(f64, &str)> {
    let (currency, amount) = costs.iter().next().filter(|_| costs.len() == 1)?;
    Some((round(*amount, 2), currency.as_str()))
}

/// Costs as `cost_by_currency` gives them.
fn per_currency(costs: &Costs) -> Vec<Value> {
    costs.iter().map(|(currency, amount)| json!({ "currency": currency, "amount": round(*amount, 2) })).collect()
}

#[derive(Default)]
struct Sum {
    kwh: f64,
    sessions: u64,
    pack_kwh: f64,
    /// The wall's kWh of the sessions that have the pack's energy too (for the efficiency).
    paired_kwh: f64,
    costs: Costs,
}

impl Sum {
    fn add(&mut self, kwh: f64, pack: Option<f64>, costs: &Costs) {
        self.kwh += kwh;
        self.sessions += 1;
        if let Some(p) = pack {
            self.pack_kwh += p;
            self.paired_kwh += kwh;
        }
        for (currency, amount) in costs {
            *self.costs.entry(currency.clone()).or_default() += amount;
        }
    }

    fn efficiency(&self) -> Option<f64> {
        let e = self.pack_kwh / self.paired_kwh;
        (self.paired_kwh > 0.0 && (wallconnector::EFFICIENCY_RANGE.0..=wallconnector::EFFICIENCY_RANGE.1).contains(&e))
            .then(|| round(e, 4))
    }
}

/// A day or week of the report: what its sessions drew, by car, and their highest power and temperatures.
#[derive(Default)]
struct Bucket {
    start_ms: u64,
    by_car: Map<String, Value>,
    kwh: f64,
    peak_kw: f64,
    handle_c: Option<f64>,
    pcba_c: Option<f64>,
}

/// The higher of two temperatures, either of which may not be known.
fn hotter(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    a.into_iter().chain(b).reduce(f64::max)
}

/// Whether `v` sees every car connector `c` may charge: what it counts, how warm it is now and how often it is read
/// say when any of them charges.
fn sees_all_of(v: &Viewer, c: &Connector) -> bool {
    v.sees_every_car() || (!c.cars.is_empty() && c.cars.iter().all(|car| v.sees(*car)))
}

/// When connector `c` was last read; `null` for an account that does not see every car it may charge
/// ([`sees_all_of`]): it is read every few seconds while a car is plugged in and once a minute otherwise, so this time,
/// asked again and again, says whether one is.
fn last_contact(v: &Viewer, c: &Connector, st: &wallconnector::Status) -> Option<u64> {
    st.last_contact_ms.filter(|_| sees_all_of(v, c))
}

/// Connector `c`'s temperatures as last read (each `null` while not known), and when; `null` for an account that does
/// not see every car it may charge ([`sees_all_of`]).
fn temps(v: &Viewer, c: &Connector, st: &wallconnector::Status) -> Value {
    if !sees_all_of(v, c) {
        return Value::Null;
    }
    let x = st.vitals.as_ref();
    json!({
        "at_ms": st.vitals_ms,
        "handle_c": x.and_then(|x| x.handle_temp_c),
        "pcba_c": x.and_then(|x| x.pcba_temp_c),
        "mcu_c": x.and_then(|x| x.mcu_temp_c),
    })
}

/// `GET /wall-connector-report/live?connector=`: each connector's state and temperatures as last read (from memory:
/// nothing is asked of a connector), which the open page reads every few seconds in place of the whole report.
async fn live(State(app): State<AppState>, v: Viewer, p: Params) -> ApiResult<Json<Value>> {
    let only = super::now::text(&p, "connector")?;
    let svc = app.service::<WallConnectorService>()?;
    app.blocking(move |_| {
        let items: Vec<Value> = svc
            .list()
            .iter()
            .filter(|(c, _)| sees_connector(&v, c) && only.as_ref().is_none_or(|o| *o == c.id))
            .map(|(c, st)| {
                json!({
                    "id": c.id,
                    "state": st.state.word(),
                    "last_contact_ms": last_contact(&v, c, st),
                    "temps": temps(&v, c, st),
                })
            })
            .collect();
        if only.is_some() && items.is_empty() {
            return Err(ApiError::not_found("no_such_wall_connector"));
        }
        Ok(Json(json!({ "connectors": items })))
    })
    .await
}

/// The day (or the week, from Monday) `ms` falls in, in `tz`: its key (`2026-05-25`) and its local midnight. Days
/// are counted as dates, so a week across a change of clocks still starts on its Monday.
fn period_of(ms: u64, group: &str, tz: engine::tz::Tz) -> (String, u64) {
    let d = engine::tz::date(ms, tz);
    let d = if group == "week" {
        d - chrono::Days::new(u64::from(chrono::Datelike::weekday(&d).num_days_from_monday()))
    } else {
        d
    };
    (d.to_string(), engine::tz::start_of(d, tz))
}

/// The most buckets a report has (a longer period by day is refused: ask by week).
pub const MAX_BUCKETS: usize = 1000;

/// Every day (or week) from the one `from` falls in up to `to`, empty ones too (the chart plots them in a row):
/// key and local midnight. `None` for more than [`MAX_BUCKETS`].
fn periods(from: u64, to: u64, group: &str, tz: engine::tz::Tz) -> Option<Vec<(String, u64)>> {
    let mut d = engine::tz::date(period_of(from, group, tz).1, tz);
    let step = chrono::Days::new(if group == "week" { 7 } else { 1 });
    let mut out = Vec::new();
    while engine::tz::start_of(d, tz) < to {
        if out.len() == MAX_BUCKETS {
            return None;
        }
        out.push((d.to_string(), engine::tz::start_of(d, tz)));
        d = d + step;
    }
    Some(out)
}

/// Whether `v` may see connector `c`: an admin every one, another account one that charges a car it sees (or names
/// no car).
fn sees_connector(v: &Viewer, c: &Connector) -> bool {
    v.sees_every_car() || c.cars.is_empty() || c.cars.iter().any(|car| v.sees(*car))
}

async fn report(State(app): State<AppState>, v: Viewer, p: Params) -> ApiResult<Response> {
    let period = super::now::period(&p)?;
    let group = p.one_of("group", &["day", "week"])?.unwrap_or("day");
    let only = super::now::text(&p, "connector")?;
    let svc = app.service::<WallConnectorService>()?;
    let e = app.service::<Engine>()?;
    let out = app
        .blocking(move |app| {
            if let Some(o) = &only
                && !svc.get(o).is_ok_and(|(c, _)| sees_connector(&v, &c))
            {
                return Err(ApiError::not_found("no_such_wall_connector"));
            }
            build(app, &e, &svc, &v, only.as_deref(), period.from_ms, period.to_ms, group)
        })
        .await?;
    crate::csv::answer(&p, "wall-connector-sessions", out)
}

/// When the oldest session of the connectors `v` sees (`only` one of them) began: where a report of all time starts.
fn oldest_session(svc: &WallConnectorService, v: &Viewer, only: Option<&str>) -> Option<u64> {
    svc.list()
        .iter()
        .filter(|(c, _)| sees_connector(v, c) && only.is_none_or(|o| o == c.id))
        .filter_map(|(c, _)| svc.sessions(&c.id).ok())
        .flat_map(|sessions| sessions.into_iter().filter(|s| s.charged).map(|s| s.start_ms))
        .min()
}

#[allow(clippy::too_many_arguments)]
fn build(
    app: &AppState,
    e: &Engine,
    svc: &WallConnectorService,
    v: &Viewer,
    only: Option<&str>,
    from: Option<u64>,
    to: Option<u64>,
    group: &str,
) -> ApiResult<Value> {
    let now = app.now();
    // nothing is drawn after now: the period (and its buckets) ends there
    let to = to.unwrap_or(now + 1).min(now + 1);
    // (no start asked: all time, from the first session on)
    let all_time = from.is_none();
    let from = from.or_else(|| oldest_session(svc, v, only)).unwrap_or(to).min(to);
    let sees_every = v.sees_every_car();
    // (an unknown car's sessions may be any car's: for an account that sees every car only, admin or not)
    let sees_all = sees_every;
    // a session counts whole in the period it starts in, and only there: one that began before `from` is the period
    // before's, else two periods in a row would both count it
    let rows: Vec<Attributed> = attributed(e, svc, only, from, to, now)
        .into_iter()
        .filter(|a| a.session.start_ms >= from && sees_connector(v, &a.connector))
        .filter(|a| a.car.map_or(sees_all, |car| v.sees(car)))
        .collect();
    // (all time begins with the first session this account sees: when another car's first one was is not told)
    let from = if all_time { rows.iter().map(|a| a.session.start_ms).min().unwrap_or(to) } else { from };
    // the days are the viewer's own when they chose a zone, else the server's
    let tz_name = crate::prefs::account_zone(app, v.id()).unwrap_or_else(|| e.default_time_zone());
    let tz = engine::tz::zone(&tz_name);
    // (all time by day, more days than a report has bars: by week)
    let by_week = || periods(from, to, "week", tz).filter(|_| all_time).map(|p| ("week", p));
    let Some((group, periods)) = periods(from, to, group, tz).map(|p| (group, p)).or_else(by_week) else {
        let ask = if group == "day" {
            " Ask by week (group=week) or for a shorter period."
        } else {
            " Ask for a shorter period."
        };
        return Err(ApiError::bad_input("group", &format!("At most {MAX_BUCKETS} bars a report.{ask}")));
    };
    // how long each charge is shared with the sessions it went with, at any connector and a day either side of the
    // period: a charge that spans two sessions gives each its share of the pack's energy and of its cost, never the
    // whole to both
    let around = attributed(e, svc, None, from.saturating_sub(DAY_MS), to.saturating_add(DAY_MS), now);
    let mut shared: std::collections::HashMap<(CarId, u64), u64> = std::collections::HashMap::new();
    for a in &around {
        for ch in &a.charges {
            *shared.entry((ch.car, ch.id)).or_default() += a.session.overlap_ms(ch.start_ms, ch.end_ms).max(1);
        }
    }
    // the places this account may see a connector's place of
    let asker = super::places::asker(e, v).ok();
    let place_shown = |p: PlaceId| {
        asker
            .as_ref()
            .and_then(|a| engine::query::places::place(e, a, p).ok())
            .map(|pv| json!({ "id": ids::place(p), "name": pv.name }))
    };

    let mut totals = Sum::default();
    let mut by_car: BTreeMap<CarId, Sum> = BTreeMap::new();
    let mut unknown = Sum::default();
    // the sessions an admin said were none of the cars here (a guest's)
    let mut guest = Sum::default();
    // one bucket per day or week (from Monday) of the period, empty ones too: the chart plots them in a row
    let mut buckets: BTreeMap<String, Bucket> =
        periods.into_iter().map(|(k, start_ms)| (k, Bucket { start_ms, ..Bucket::default() })).collect();
    let mut items = Vec::new();
    for a in &rows {
        // (another car's session, and an unknown car's for an account that does not see every car, is not in `rows`:
        // no total, share, efficiency, day or item is made from it, which would show a hidden car's)
        let mine = a.car;
        let s = &a.session;
        let is_guest = mine.is_none() && a.how == How::Admin;
        let kwh = s.energy_kwh().unwrap_or(0.0);
        // (every charge of the session's car: a car asleep in the middle has it in parts; a charge shared with another
        // session gives this one its share, by how long each shares it)
        let pack = a
            .charges
            .iter()
            .filter_map(|c| {
                let mine = s.overlap_ms(c.start_ms, c.end_ms).max(1) as f64;
                let all = shared.get(&(c.car, c.id)).copied().unwrap_or(0).max(1) as f64;
                engine::query::charges::energy_into_pack(e, c).map(|k| k * (mine / all).min(1.0))
            })
            .reduce(|x, y| x + y);
        let costs = cost(e, a, &around, kwh);
        totals.add(kwh, pack, &costs);
        match mine {
            Some(car) => by_car.entry(car).or_default().add(kwh, pack, &costs),
            None if is_guest => guest.add(kwh, pack, &costs),
            None => unknown.add(kwh, pack, &costs),
        }
        let key = match mine {
            Some(car) => ids::car(car),
            None if is_guest => "guest".to_string(),
            None => "unknown".to_string(),
        };
        // the period it falls in (its start, in the viewer's own time zone, else the server's; local midnights, DST or not); a key only
        // for energy drawn
        let (bkey, bstart) = period_of(s.start_ms, group, tz);
        let b = buckets.entry(bkey).or_insert_with(|| Bucket { start_ms: bstart, ..Bucket::default() });
        if kwh > 0.0 {
            let prev = b.by_car.get(&key).and_then(Value::as_f64).unwrap_or(0.0);
            b.by_car.insert(key.clone(), json!(round(prev + kwh, 3)));
        }
        b.kwh += kwh;
        b.peak_kw = b.peak_kw.max(s.power_peak_kw.unwrap_or(0.0));
        b.handle_c = hotter(b.handle_c, s.handle_temp_max_c);
        b.pcba_c = hotter(b.pcba_c, s.pcba_temp_max_c);
        let eff = pack
            .filter(|p| *p > 0.0 && kwh > 0.0)
            .map(|p| p / kwh)
            .filter(|x| (wallconnector::EFFICIENCY_RANGE.0..=wallconnector::EFFICIENCY_RANGE.1).contains(x));
        let one = in_one(&costs);
        let mut item = json!({
            "connector": a.connector.id,
            "connector_name": a.connector.name,
            "session": s.id.to_string(),
            "start_ms": s.start_ms,
            "end_ms": s.end_ms,
            "car": a.car.map(ids::car),
            "car_name": a.car.map(|c| app.car_name(c)),
            "assigned": s.assigned,
            "car_by": a.how.word(),
            // (an admin said it was none of the cars here)
            "guest": is_guest,
            // (why no car could be told says that other cars charged then: for an account that sees every car only)
            "unknown_why": if sees_every { a.why.map(Why::word) } else { None },
            "energy_kwh": round(kwh, 3),
            "pack_kwh": pack.map(|p| round(p, 3)),
            "efficiency": eff.map(|x| round(x, 4)),
            "current_peak_a": s.current_peak_a,
            "power_peak_kw": s.power_peak_kw.map(|x| round(x, 2)),
            "phases": s.phases,
            "handle_temp_max_c": s.handle_temp_max_c,
            "pcba_temp_max_c": s.pcba_temp_max_c,
            "cost": one.map(|x| x.0),
            "currency": one.map(|x| x.1),
            "charge": a.charge.as_ref().map(|ch| ch.id.to_string()),
            "in_progress": s.is_open(),
        });
        // (parts of it paid in two currencies: no single cost)
        if costs.len() > 1 {
            item["cost_by_currency"] = json!(per_currency(&costs));
        }
        items.push(item);
    }
    let sum_json = |s: &Sum| {
        let one = in_one(&s.costs);
        json!({
            "energy_kwh": round(s.kwh, 3),
            "sessions": s.sessions,
            "share_pct": if totals.kwh > 0.0 { Some(round(100.0 * s.kwh / totals.kwh, 1)) } else { None },
            "cost": one.map(|x| x.0),
            "currency": one.map(|x| x.1),
            "cost_by_currency": per_currency(&s.costs),
        })
    };
    let cars: Vec<Value> = by_car
        .iter()
        .map(|(car, s)| {
            let mut j = sum_json(s);
            j["car"] = json!(ids::car(*car));
            j["name"] = json!(app.car_name(*car));
            j["pack_kwh"] = json!(round(s.pack_kwh, 3));
            j["efficiency"] = json!(s.efficiency());
            j
        })
        .collect();
    let visible: Vec<(Connector, wallconnector::Status)> =
        svc.list().into_iter().filter(|(c, _)| sees_connector(v, c)).collect();
    let all_connectors: Vec<Value> = visible.iter().map(|(c, _)| json!({ "id": c.id, "name": c.name })).collect();
    let connectors: Vec<Value> = visible
        .iter()
        .filter(|(c, _)| only.is_none_or(|o| o == c.id))
        .map(|(c, st)| {
            // its lifetime counters count every car it charged: only for an account that sees all of them
            let l = st.lifetime.as_ref().filter(|_| sees_all_of(v, c));
            json!({
                "id": c.id,
                "name": c.name,
                "place": c.place.and_then(place_shown),
                "state": st.state.word(),
                "last_contact_ms": last_contact(v, c, st),
                "temps": temps(v, c, st),
                "lifetime": l.map(|l| json!({
                    "energy_kwh": l.energy_wh.map(|wh| wh / 1000.0),
                    "charge_starts": l.charge_starts,
                    "contactor_cycles": l.contactor_cycles,
                    "connector_cycles": l.connector_cycles,
                    "thermal_foldbacks": l.thermal_foldbacks,
                    "alert_count": l.alert_count,
                    "charging_time_s": l.charging_time_s,
                })),
                "thermal_foldbacks_since_added": l.and_then(|l| l.thermal_foldbacks).zip(c.foldbacks_seen).map(|(n, s)| n.saturating_sub(s)),
                "alerts": st.vitals.as_ref().map(|v| v.current_alerts.clone()).unwrap_or_default(),
            })
        })
        .collect();
    let buckets: Vec<Value> = buckets
        .into_iter()
        .map(|(k, b)| {
            json!({
                "key": k,
                "start_ms": b.start_ms,
                "by_car": b.by_car,
                "energy_kwh": round(b.kwh, 3),
                "power_peak_kw": round(b.peak_kw, 2),
                "handle_temp_max_c": b.handle_c,
                "pcba_temp_max_c": b.pcba_c,
            })
        })
        .collect();
    let mut t = sum_json(&totals);
    t["efficiency"] = json!(totals.efficiency());
    Ok(json!({
        "connector": only,
        "connectors": connectors,
        "all_connectors": all_connectors,
        "from_ms": from,
        "to_ms": to,
        "group": group,
        "time_zone": tz_name,
        "totals": t,
        "cars": cars,
        "unknown": if sees_all && unknown.sessions > 0 { sum_json(&unknown) } else { Value::Null },
        "guest": if sees_all && guest.sessions > 0 { sum_json(&guest) } else { Value::Null },
        "buckets": buckets,
        "items": items,
        "source": model::Origin::WallConnector.label(),
    }))
}

/// `PUT /integrations/wall-connectors/{id}/sessions/{session}/car` `{ car: "c1" | null }`: an admin says which car
/// a session charged (`null`: worked out from the charges again). No password asked again (it stores and shows no
/// credential); audited.
async fn assign(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path((id, session)): Path<(String, String)>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["car"])?;
    let n: u64 = session.parse().map_err(|_| ApiError::not_found("no_such_session"))?;
    // `"none"`: none of the cars here (a guest's car): no car is looked for again
    let none = body.get("car").and_then(Value::as_str) == Some("none");
    let car = if none { None } else { body.car(&app, &v, "car")? };
    let said = match (none, car) {
        (true, _) => wallconnector::Said::NoneOfOurs,
        (false, Some(c)) => wallconnector::Said::Car(c),
        (false, None) => wallconnector::Said::NotSaid,
    };
    let svc: Arc<WallConnectorService> = app.service::<WallConnectorService>()?;
    let (before, name) = {
        let (svc, id) = (svc.clone(), id.clone());
        let v = v.clone();
        app.blocking(move |app| {
            let (c, _) = svc
                .get(&id)
                .ok()
                .filter(|(c, _)| sees_connector(&v, c))
                .ok_or_else(|| ApiError::not_found("no_such_wall_connector"))?;
            // an admin of some cars changes only a session of a car they see (an unknown car's, or another car's,
            // answers as one that does not exist)
            if !v.sees_every_car() {
                let e = app.service::<Engine>()?;
                let now = attributed(&e, &svc, Some(&id), n, n + 1, app.now()).into_iter().find(|a| a.session.id == n);
                if !now.is_some_and(|a| a.car.is_some_and(|x| v.sees(x))) {
                    return Err(ApiError::not_found("no_such_session"));
                }
            }
            let before = svc.say(&id, n, said).map_err(|e| match e {
                ServiceError::NotFound => ApiError::not_found("no_such_session"),
                e => ApiError::server(format!("wall connector: {e}")),
            })?;
            Ok((before, c.name))
        })
        .await?
    };
    let (before_car, before_said) = before;
    let was = match (before_car, before_said) {
        (Some(c), true) => wallconnector::Said::Car(c),
        (None, true) => wallconnector::Said::NoneOfOurs,
        _ => wallconnector::Said::NotSaid,
    };
    // (taking back a car kept without an admin is a change too)
    if was == said && !(said == wallconnector::Said::NotSaid && before_car.is_some()) {
        v.mark_audited();
    } else {
        let summary = match said {
            wallconnector::Said::Car(c) => {
                let cn = app.blocking(move |app| Ok(app.car_name(c))).await?;
                format!("Said a session of the Wall Connector {name} charged {cn}.")
            }
            wallconnector::Said::NoneOfOurs => {
                format!("Said a session of the Wall Connector {name} charged none of the cars here (a guest's).")
            }
            wallconnector::Said::NotSaid => {
                format!("Took back which car a session of the Wall Connector {name} charged: worked out again.")
            }
        };
        let t = target_of_car(&super::wall_connector::target(&id), car.or(before_car));
        v.audit(&app, "wall-connector-session-assigned", Some(&t), &summary).await?;
    }
    Ok(Json(json!({
        "session": n.to_string(),
        "car": if none { json!("none") } else { json!(car.map(ids::car)) },
        "assigned": said != wallconnector::Said::NotSaid,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str, tz: engine::tz::Tz) -> u64 {
        let d = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap_or_default();
        engine::tz::start_of(d, tz)
    }

    #[test]
    fn weeks_start_on_their_monday_across_a_change_of_clocks() {
        let tz: engine::tz::Tz = "America/New_York".parse().unwrap_or(engine::tz::Tz::UTC);
        // the clocks went back on Sunday 2026-11-01: a Tuesday after it is still in the week of Monday 26 October
        let tuesday = at("2026-11-03", tz) + 30 * 60_000;
        assert_eq!(period_of(tuesday, "week", tz).0, "2026-11-02");
        let sunday = at("2026-11-01", tz) + 23 * 3_600_000;
        assert_eq!(period_of(sunday, "week", tz), ("2026-10-26".to_string(), at("2026-10-26", tz)));
        // a day of 25 hours: its own date, from its local midnight
        assert_eq!(period_of(sunday, "day", tz), ("2026-11-01".to_string(), at("2026-11-01", tz)));
        let weeks = periods(at("2026-10-20", tz), at("2026-11-10", tz), "week", tz).unwrap_or_default();
        let keys: Vec<&str> = weeks.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["2026-10-19", "2026-10-26", "2026-11-02", "2026-11-09"]);
        // the week of the change is an hour longer: its start is still a local midnight
        assert_eq!(weeks[2].1 - weeks[1].1, 7 * 86_400_000 + 3_600_000);
    }

    /// The car found before, found with a charge of its own.
    fn told(car: CarId) -> Option<Prior> {
        Some(Prior { car, charged: true })
    }

    /// The car found before, found from the cars' live values alone.
    fn live_told(car: CarId) -> Option<Prior> {
        Some(Prior { car, charged: false })
    }

    fn case(car: CarId, strong: bool, score: f64, at: At) -> Case {
        Case { car, charge: None, charges: Vec::new(), at, score, strong, partial: false, by_charge: false }
    }

    /// A case told by a charge of the car (as well as, maybe, its live values).
    fn charged(car: CarId, strong: bool, score: f64, at: At) -> Case {
        let ch = Charge {
            id: 1,
            car,
            start_ms: 0,
            end_ms: 3_600_000,
            position: None,
            place: None,
            address: None,
            kind: Some(ChargeKind::Ac),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: None,
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            power_max_kw: None,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: model::Source::Live,
            inputs: Default::default(),
            rules_version: 0,
        };
        Case { charge: Some(ch.clone()), charges: vec![ch], by_charge: strong, ..case(car, strong, score, at) }
    }

    #[test]
    fn a_pack_short_of_the_wall_with_charges_that_begin_late_may_lack_a_part() {
        const H: u64 = 3_600_000;
        // 16.2 kWh expected into the pack, 3 kWh counted, the charges begin an hour in: a part is missing
        assert!(lacks_a_part(16.2, 3.0, 10 * H, 11 * H));
        // beginning with the session (or within the clocks' skew of it): the charge is whole, its energy is evidence
        assert!(!lacks_a_part(16.2, 3.0, 10 * H, 10 * H));
        assert!(!lacks_a_part(16.2, 3.0, 10 * H, 10 * H + SKEW_MS));
        assert!(lacks_a_part(16.2, 3.0, 10 * H, 10 * H + SKEW_MS + 1));
        // a pack that took more than the wall's, or none counted, is not a missing part
        assert!(!lacks_a_part(16.2, 17.0, 10 * H, 11 * H));
        assert!(!lacks_a_part(16.2, 0.0, 10 * H, 11 * H));
    }

    #[test]
    fn the_car_found_before_is_the_car_only_where_the_evidence_tells_none() {
        let none = |r: Result<Case, Why>| r.map(|c| c.car);
        // no strong case: none, or the car found before when no charge of it speaks against it
        let weak = || vec![case(1, false, 2.0, At::Here), case(2, false, 1.0, At::Here)];
        assert_eq!(none(pick(weak(), None)), Err(Why::NoCharge));
        // (its own charge belongs to the session and is not enough for it: that is evidence against it, whatever the
        // car found before, at the place or where it is not known)
        assert_eq!(none(pick(weak(), told(2))), Err(Why::NoCharge));
        assert_eq!(none(pick(vec![case(1, false, 2.0, At::Unknown)], told(1))), Err(Why::NoCharge));
        // (unless its weakness may come from a part of its charging that is missing: then it is the car, with that case)
        let partial = || {
            let mut c = case(2, false, 1.0, At::Here);
            c.partial = true;
            vec![case(1, false, 2.0, At::Here), c]
        };
        assert_eq!(pick(partial(), told(2)).map(|c| (c.car, c.at)), Ok((2, At::Here)));
        assert_eq!(none(pick(partial(), told(1))), Err(Why::NoCharge));
        assert_eq!(none(pick(partial(), None)), Err(Why::NoCharge));
        // (a weak case of another car says nothing of it)
        assert_eq!(none(pick(weak(), told(3))), Ok(3));
        assert_eq!(none(pick(Vec::new(), told(3))), Ok(3));
        assert_eq!(pick(Vec::new(), told(3)).map(|c| c.at), Ok(At::Unknown));
        assert_eq!(none(pick(Vec::new(), None)), Err(Why::NoCharge));
        // one strong case that is another car: the evidence changes it
        let one = vec![case(2, true, 2.5, At::Here), case(1, false, 2.0, At::Here)];
        assert_eq!(none(pick(one, told(1))), Ok(2));
        // a clear best of several: it, not the car found before
        let best = vec![case(1, true, 1.0, At::Unknown), case(2, true, 2.0, At::Unknown)];
        assert_eq!(none(pick(best, told(1))), Ok(2));
        // several alike: the car found before when it is one of them, else none can be told
        let alike = || vec![charged(1, true, 2.0, At::Unknown), charged(2, true, 2.1, At::Unknown)];
        assert_eq!(none(pick(alike(), None)), Err(Why::Several));
        assert_eq!(none(pick(alike(), told(1))), Ok(1));
        assert_eq!(none(pick(alike(), told(3))), Err(Why::Several));
        // (not when every one of them is told by its live values alone, no charge yet: the car found before was found
        // from such values while the others' came late, so it is no better than theirs; one with a charge is evidence)
        let live = |car: CarId, score: f64| case(car, true, score, At::Here);
        let with_charge = |car: CarId, score: f64| charged(car, true, score, At::Here);
        let both_live = || vec![live(1, 3.0), live(2, 3.0)];
        assert_eq!(none(pick(both_live(), told(1))), Err(Why::Several));
        assert_eq!(none(pick(both_live(), None)), Err(Why::Several));
        assert_eq!(none(pick(vec![with_charge(1, 3.0), live(2, 3.0)], told(1))), Ok(1));
        assert_eq!(none(pick(vec![live(1, 3.0), with_charge(2, 3.0)], told(1))), Ok(1));
        // (a clear best still wins, and a single one is the car, whatever the car found before)
        assert_eq!(none(pick(vec![live(1, 3.0), live(2, 3.6)], told(1))), Ok(2));
        assert_eq!(none(pick(vec![live(2, 3.0)], told(1))), Ok(2));
        // a car found from live values alone settles no tie either, charges that came in since or not: its charge was
        // not there when it was found, as the others' were not, so nothing says it is the better one
        assert_eq!(none(pick(alike(), live_told(1))), Err(Why::Several));
        assert_eq!(none(pick(vec![with_charge(1, 3.0), with_charge(2, 3.0)], live_told(1))), Err(Why::Several));
        assert_eq!(none(pick(vec![with_charge(1, 3.0), with_charge(2, 3.0)], told(1))), Ok(1));
        // (it is still the car where the evidence tells none, and a clear best or a single case still wins; but a weak
        // charge of it is evidence, even one that may lack a part: it never makes that charge its car's, as the car
        // found with a charge of its own does)
        assert_eq!(none(pick(Vec::new(), live_told(3))), Ok(3));
        assert_eq!(pick(Vec::new(), live_told(3)).map(|c| c.charge.is_none()), Ok(true));
        assert_eq!(none(pick(weak(), live_told(3))), Ok(3));
        assert_eq!(none(pick(partial(), live_told(2))), Err(Why::NoCharge));
        assert_eq!(none(pick(partial(), live_told(1))), Err(Why::NoCharge));
        assert_eq!(none(pick(weak(), live_told(2))), Err(Why::NoCharge));
        let best = vec![charged(1, true, 1.0, At::Unknown), charged(2, true, 2.0, At::Unknown)];
        assert_eq!(none(pick(best, live_told(1))), Ok(2));
        // the case picked says whether its charges alone told it: a weak charge its live values made strong did not
        let by_charge = |r: Result<Case, Why>| r.map(|c| (c.car, c.charge.is_some(), c.by_charge));
        let mut merged = charged(1, false, 3.0, At::Here);
        merged.strong = true;
        assert_eq!(by_charge(pick(vec![merged], None)), Ok((1, true, false)));
        assert_eq!(by_charge(pick(vec![charged(1, true, 3.0, At::Here)], None)), Ok((1, true, true)));
        assert_eq!(by_charge(pick(vec![live(1, 3.0)], None)), Ok((1, false, false)));
        assert_eq!(by_charge(pick(Vec::new(), told(1))), Ok((1, false, false)));
    }

    #[test]
    fn the_car_found_before_is_used_only_while_the_session_goes_on_or_has_just_ended() {
        let mut s = Session::start("wc", 1_000_000);
        // going on: whatever the time
        assert!(prior_applies(&s, 1_000_000, SETTLE_MS));
        assert!(prior_applies(&s, 1_000_000 + 10 * SETTLE_MS, SETTLE_MS));
        s.end(2_000_000);
        // ended: until the charges had time to come in, not from then on
        assert!(prior_applies(&s, 2_000_000, SETTLE_MS));
        assert!(prior_applies(&s, 2_000_000 + SETTLE_MS - 1, SETTLE_MS));
        assert!(!prior_applies(&s, 2_000_000 + SETTLE_MS, SETTLE_MS));
        assert!(!prior_applies(&s, 2_000_000 + 3 * DAY_MS, SETTLE_MS));
        // a car whose place is not known and that a charge tells is kept only later: it is the car until then
        assert!(prior_applies(&s, 2_000_000 + SETTLE_ELSEWHERE_MS - 1, SETTLE_ELSEWHERE_MS));
        assert!(!prior_applies(&s, 2_000_000 + SETTLE_ELSEWHERE_MS, SETTLE_ELSEWHERE_MS));
    }

    #[test]
    fn the_car_found_before_is_the_car_as_long_as_the_upkeep_waits_to_keep_it() {
        // (`prior_wait` is the upkeep's wait in `remember`: no gap where reads drop a car not yet kept)
        assert_eq!(prior_wait(Some(&charged(1, true, 2.0, At::Here))), SETTLE_MS);
        assert_eq!(prior_wait(Some(&charged(1, true, 2.0, At::Unknown))), SETTLE_ELSEWHERE_MS);
        // no charge of it (a live value alone, or no case at all): never kept, so never waited for
        assert_eq!(prior_wait(Some(&case(1, true, 2.0, At::Unknown))), SETTLE_MS);
        assert_eq!(prior_wait(None), SETTLE_MS);
    }

    #[test]
    fn the_cars_charging_now_are_laid_over_a_session_only_while_the_connector_is_read() {
        let gap = wallconnector::session::GAP_MS;
        let mut s = Session::start("wc", 1_000_000);
        s.last_ms = 5_000_000;
        assert!(live_is_current(&s, 5_000_000));
        assert!(live_is_current(&s, 5_000_000 + gap));
        assert!(!live_is_current(&s, 5_000_000 + gap + 1));
        assert!(!live_is_current(&s, 5_000_000 + 3_600_000));
        // (a clock a little behind the reading's)
        assert!(live_is_current(&s, 4_990_000));
    }

    #[test]
    fn every_day_of_a_period_has_its_bucket() {
        let tz = engine::tz::Tz::UTC;
        let days = periods(at("2026-05-27", tz) + 5_000, at("2026-06-01", tz) + 1, "day", tz).unwrap_or_default();
        assert_eq!(days.len(), 6);
        assert_eq!(days[0], ("2026-05-27".to_string(), at("2026-05-27", tz)));
        // a thousand days at most; a longer period by day is refused (by week it fits)
        assert_eq!(
            periods(at("2020-01-01", tz), at("2020-01-01", tz) + 1000 * 86_400_000, "day", tz).map(|p| p.len()),
            Some(1000)
        );
        assert!(periods(at("2020-01-01", tz), at("2020-01-01", tz) + 1001 * 86_400_000, "day", tz).is_none());
        assert!(periods(at("2020-01-01", tz), at("2020-01-01", tz) + 1001 * 86_400_000, "week", tz).is_some());
    }
}
