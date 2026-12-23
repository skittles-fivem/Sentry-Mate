//! What charges cost. A charge is priced at its place's price in force on the charge's day (a place has dated prices:
//! [`crate::placing::DatedPrice`]; one price or time-of-use rates in the place's time zone, else the car's; a session
//! fee and a price per minute where set) from its curve, the energy taken from the grid
//! where known. Once a charge has ended its cost is kept ([`records::CostEntry`]) and stays put: rebuilding the
//! charge, or changing the place's price, does not change it (only a charge that has grown since, its logs having
//! come late, is priced again as a whole, and one a late log split in two costs its own part). A price change
//! reaches past charges that have a cost only through [`reprice`]; one without a cost, imported or logged here, gets
//! its place's price in the background ([`crate::place_costs`]).
//! A cost typed in ([`set_manual`]) is never repriced. A charge matched to a Supercharger invoice
//! ([`crate::invoices`]) costs what the invoice says, over any price; a typed cost still wins over it.

use crate::query::{CarRef, QueryError, not_logged};
use crate::records::{self, CostEntry, CostPart};
use crate::{Engine, Result, now_ms};
use model::{CarId, Charge, ChargePoint, Source};
use serde::Serialize;

/// The cost a charge has now (kept, else worked out from its place's price), and keeps it once `ended`.
pub fn settle(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    curve: &[ChargePoint],
    car_tz: &str,
    ended: bool,
) -> Result<Option<CostEntry>> {
    settle_among(e, car, ch, curve, car_tz, ended, &|a, b| starts_in(e, car, a, b))
}

/// [`settle`] of a charge whose window is being built, its rows not stored yet: `another` says whether another logged
/// charge of the car starts in `[a, b)`.
pub(crate) fn settle_among(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    curve: &[ChargePoint],
    car_tz: &str,
    ended: bool,
    another: &dyn Fn(u64, u64) -> Result<bool>,
) -> Result<Option<CostEntry>> {
    let db = &e.inner.db;
    let kept = records::cost(db, car, ch.id, ch.start_ms)?;
    let typed = kept.as_ref().is_some_and(|k| k.source == "manual");
    // an invoice's cost is worked out from the invoice whenever it is read (never kept with the charge): only a
    // typed cost wins over it
    if !typed && let Some(inv) = e.invoice_cost(car, ch)? {
        return Ok(Some(inv));
    }
    if ch.source == Source::Live
        && !typed
        && let Some(free) = free_now(e, ch, car_tz)
    {
        return Ok(Some(free));
    }
    let mut grown = false;
    if let Some(kept) = kept {
        if typed {
            // a rate typed per kWh or per minute follows the charge as it is now (over the row's own energy: the
            // window may be half built here, and what is shown is worked out again whenever it is read)
            let own = |grid: bool| ch.energy_used_kwh.filter(|_| grid).or(ch.energy_added_kwh);
            let now = typed_now(kept.clone(), ch, own);
            if now.amount != kept.amount {
                records::put_cost(db, car, ch.id, ch.start_ms, Some(now.clone()))?;
            }
            return Ok(Some(now));
        }
        // a place's price worked out before the charge was whole (logs that came late or out of order: it was
        // settled as far as it was known, and has grown since) is worked out again, at the price as it is now, and
        // kept, its end seen or not: a cost kept is always that of the whole charge as it is stored
        grown = out_of_date(&kept, ch, another)?;
        if !grown {
            return Ok(Some(kept));
        }
        if let Some(part) = part_of(&kept, ch, curve) {
            records::put_cost(db, car, ch.id, ch.start_ms, Some(part.clone()))?;
            return Ok(Some(part));
        }
    }
    if ended && kept_none(e, car, ch.id)? {
        return Ok(None);
    }
    let Some(c) = price_now(e, ch, curve, car_tz) else { return Ok(None) };
    if ended || grown {
        records::put_cost(db, car, ch.id, ch.start_ms, Some(c.clone()))?;
    }
    Ok(Some(c))
}

fn none_key(car: CarId, charge: u64) -> String {
    format!("car/{car}/cost-kept-none/{charge}")
}

/// Whether an ended charge is marked as having no cost: it had none when a place change was saved over it (no place,
/// or a place without a price). It shows none until the background run prices it ([`crate::place_costs`]), so no
/// list shows a first guess meanwhile; the mark goes once it has a cost.
pub(crate) fn kept_none(e: &Engine, car: CarId, charge: u64) -> Result<bool> {
    Ok(records::get::<bool>(&e.inner.db, records::NS, &none_key(car, charge))?.unwrap_or(false))
}

pub(crate) fn put_kept_none(e: &Engine, car: CarId, charge: u64, on: bool) -> Result<()> {
    let key = none_key(car, charge);
    if on {
        records::put(&e.inner.db, records::NS, &key, &true)
    } else {
        e.inner.db.kv().delete(records::NS, &key)?;
        Ok(())
    }
}

/// Keeps `c` as an ended charge's cost (a reprice), `None` keeping that it has none.
pub(crate) fn keep(e: &Engine, car: CarId, ch: &Charge, c: Option<CostEntry>) -> Result<()> {
    let none = c.is_none();
    records::put_cost(&e.inner.db, car, ch.id, ch.start_ms, c)?;
    put_kept_none(e, car, ch.id, none)
}

/// Keeps the costs of a window's charges when it is rebuilt: a charge's id comes from its start, so a late log that
/// moves the start (or new rules) gives it a new id. Each kept cost of an old charge that is gone goes to the new
/// charge it overlaps most (a typed cost first, then the larger overlap), unless that one has a cost kept already;
/// a cost with no new charge to go to stays where it was (the charge may come back). A charge that keeps its id but
/// starts in another month now takes its cost there ([`move_month`]).
pub(crate) fn carry(e: &Engine, car: CarId, old: &[Charge], new: &[Charge]) -> Result<()> {
    let db = &e.inner.db;
    let new_ids: std::collections::HashMap<u64, &Charge> = new.iter().map(|c| (c.id, c)).collect();
    for o in old.iter().filter(|o| o.source == Source::Live) {
        if let Some(n) = new_ids.get(&o.id) {
            if n.start_ms > o.start_ms {
                note_start(e, car, o)?;
            }
            move_month(e, car, o.start_ms, n)?;
        }
    }
    let overlap = |a: &Charge, b: &Charge| {
        let (x, y) = (a.start_ms.max(b.start_ms), a.end_ms.max(a.start_ms + 1).min(b.end_ms.max(b.start_ms + 1)));
        y.saturating_sub(x)
    };
    let mut moves: Vec<(bool, u64, &Charge, &Charge, CostEntry)> = Vec::new();
    for o in old.iter().filter(|o| !new_ids.contains_key(&o.id) && o.source == Source::Live) {
        note_start(e, car, o)?;
        let Some(kept) = records::cost(db, car, o.id, o.start_ms)? else { continue };
        let best = new.iter().map(|n| (overlap(o, n), n)).filter(|(v, _)| *v > 0).max_by_key(|(v, _)| *v);
        if let Some((v, n)) = best {
            moves.push((kept.source != "manual", u64::MAX - v, o, n, kept));
        }
    }
    moves.sort_by_key(|m| (m.0, m.1));
    let mut taken = std::collections::HashSet::new();
    for (_, _, o, n, kept) in moves {
        if !taken.insert(n.id) || records::cost(db, car, n.id, n.start_ms)?.is_some() {
            continue;
        }
        let typed = kept.source == "manual";
        records::put_cost(db, car, n.id, n.start_ms, Some(kept))?;
        records::put_cost(db, car, o.id, o.start_ms, None)?;
        if typed && let Some(before) = replaced(e, car, o.id)? {
            put_replaced(e, car, n.id, Some(&before))?;
            put_replaced(e, car, o.id, None)?;
        }
    }
    // a kept "no cost" goes the same way, to a new charge with no cost of its own
    for o in old.iter().filter(|o| !new_ids.contains_key(&o.id) && o.source == Source::Live) {
        if !kept_none(e, car, o.id)? || records::cost(db, car, o.id, o.start_ms)?.is_some() {
            continue;
        }
        let best = new.iter().map(|n| (overlap(o, n), n)).filter(|(v, _)| *v > 0).max_by_key(|(v, _)| *v);
        if let Some((_, n)) = best
            && records::cost(db, car, n.id, n.start_ms)?.is_none()
        {
            put_kept_none(e, car, n.id, true)?;
            put_kept_none(e, car, o.id, false)?;
        }
    }
    Ok(())
}

/// Notes the start a charge had on a place's price a server before kept of it, which did not note it
/// ([`out_of_date`] tells by it that the charge lost its first part). Not of one that has less energy than was priced
/// though it ends when it did: it may have lost its first part already, and this start would hide it
/// ([`last_part_left`] tells those).
fn note_start(e: &Engine, car: CarId, ch: &Charge) -> Result<()> {
    records::change_costs(&e.inner.db, car, ch.start_ms, |all| {
        let Some(of) = all.get_mut(&ch.id).and_then(|k| k.of.as_mut()).filter(|of| of.start_ms.is_none()) else {
            return false;
        };
        if lost_energy(of, ch).is_some() {
            return false;
        }
        of.start_ms = Some(ch.start_ms);
        true
    })
}

/// Moves the cost kept of a charge to the month it starts in now (costs are kept by the month of the start), `was_ms`
/// being in the month it is kept in. Answers whether there was one to move. Where that month has a cost of it too
/// (made while the first was out of sight), a typed one wins and the newer of two typed ones; a place's price loses to
/// a typed cost and is put aside as the cost before it, and of two the one worked out first stays, unless the charge
/// has grown since. The new month is written first: a stop in between leaves both, and this can run again.
pub(crate) fn move_month(e: &Engine, car: CarId, was_ms: u64, ch: &Charge) -> Result<bool> {
    take_cost(e, car, (ch.id, was_ms), ch)
}

/// [`move_month`] of the cost kept of the charge `id` by the month of `was_ms`, which `ch` is now (under another id, or
/// the same): by the same rules it becomes the cost of `ch`, and the cost it had before a typed one goes with it.
pub(crate) fn take_cost(e: &Engine, car: CarId, (id, was_ms): (u64, u64), ch: &Charge) -> Result<bool> {
    let db = &e.inner.db;
    if id == ch.id && records::month_of(was_ms) == records::month_of(ch.start_ms) {
        return Ok(false);
    }
    let Some(from) = records::cost(db, car, id, was_ms)? else { return Ok(false) };
    let there = records::cost(db, car, ch.id, ch.start_ms)?;
    let typed = |k: &CostEntry| k.source == "manual";
    let any_typed = typed(&from) || there.as_ref().is_some_and(typed);
    let moves = match &there {
        None => true,
        Some(t) => match (typed(&from), typed(t)) {
            (true, true) => from.at_ms > t.at_ms,
            (true, false) => true,
            (false, true) => false,
            (false, false) => from.at_ms < t.at_ms && !from.of.is_some_and(|of| grew(&of, ch)),
        },
    };
    let left = if moves {
        records::put_cost(db, car, ch.id, ch.start_ms, Some(from))?;
        there
    } else {
        Some(from)
    };
    let behind = if id == ch.id { None } else { replaced(e, car, id)? };
    if any_typed
        && let Some(before) = behind.clone().or(left.filter(|k| !typed(k)))
        && replaced(e, car, ch.id)?.is_none()
    {
        put_replaced(e, car, ch.id, Some(&before))?;
    }
    records::put_cost(db, car, id, was_ms, None)?;
    if behind.is_some() {
        put_replaced(e, car, id, None)?;
    }
    Ok(true)
}

/// What is kept of the charge `was` (its id, start and end) goes with it as a window rebuilt carries it ([`carry`]): it
/// is `ch` now, made again under the id `made` and given its own back; a cost kept by `made` meanwhile is its cost too,
/// by the rules of [`move_month`].
pub(crate) fn take_back(e: &Engine, car: CarId, was: records::RowSpan, made: u64, ch: &Charge) -> Result<()> {
    let before = Charge { start_ms: was.1, end_ms: was.2, ..ch.clone() };
    carry(e, car, &[before], std::slice::from_ref(ch))?;
    take_cost(e, car, (made, ch.start_ms), ch)?;
    Ok(())
}

/// The logged charge a cost kept of charge `id` belongs to now, when no charge has that id (a rebuild of before its
/// ids were kept made the charge again under another): the one that overlaps the second the id names, where a charge
/// began once, or the first one within the gap that ends a charge after it (a charge made again can begin a little
/// later: the two would have been one). An imported row's id is the import's and never moves.
fn home_of(e: &Engine, car: CarId, id: u64) -> Result<Option<Charge>> {
    if crate::importer::is_imported(id) || CarId::try_from(id >> 32).ok() != Some(car) {
        return Ok(None);
    }
    let from = (id & 0xFFFF_FFFF) * 1000;
    let near = e.inner.opts.params.charge_gap_ms.max(1000);
    let mut q = db::Query::between(from, from + near).oldest_first().limit(10);
    q.source = Some(Source::Live);
    Ok(e.inner.db.list::<Charge>(car, &q)?.items.into_iter().next())
}

/// Before any Tesla that could be logged: the first month looked at for costs kept.
pub(crate) const FIRST_MS: u64 = 1_325_376_000_000;

/// A time in each month costs can be kept by, oldest first.
fn cost_months() -> impl Iterator<Item = u64> {
    let last = records::month_of(now_ms().saturating_add(records::DAY_MS));
    let next = |t: &u64| {
        let (month, mut t) = (records::month_of(*t), *t);
        // (27 days on is the next month at most one step later, never past it)
        while records::month_of(t) == month {
            t += 27 * records::DAY_MS;
        }
        Some(t)
    };
    std::iter::successors(Some(FIRST_MS), next).take_while(move |t| records::month_of(*t) <= last)
}

/// The costs of a car kept where their logged charge does not find them: by another month than the one it starts in
/// now (a server before left it there when a late log or a full rebuild moved the start), or under an id no charge has
/// any more ([`home_of`]). Each with the id and a time in the month it is kept by, and its charge: a charge's own
/// first, then the typed ones, the one typed last before the others. Those that [`stays_put`] says are not among them.
pub(crate) fn strays(e: &Engine, car: CarId) -> Result<Vec<((u64, u64), Charge)>> {
    let db = &e.inner.db;
    // (while a rebuild makes the car's charges again, one that is not there may only not be made yet)
    let rebuilding = records::rebuild_mark(db, car)?.is_some();
    let mut out = Vec::new();
    for t in cost_months() {
        let month = records::month_of(t);
        for (id, kept) in records::costs(db, car, t)? {
            let its = match db.get::<Charge>(car, id)? {
                Some(ch) if ch.source != Source::Live || records::month_of(ch.start_ms) == month => None,
                None if !rebuilding => home_of(e, car, id)?,
                its => its,
            };
            let Some(ch) = its else { continue };
            if stays_put(e, car, id, &kept, &ch)? {
                continue;
            }
            let typed_ms = if kept.source == "manual" { kept.at_ms } else { 0 };
            out.push(((id != ch.id, std::cmp::Reverse(typed_ms)), ((id, t), ch)));
        }
    }
    out.sort_by_key(|x| x.0);
    Ok(out.into_iter().map(|x| x.1).collect())
}

/// Whether the cost `kept` under `id`, an id no charge has any more, stays there though `ch` covers it now: a typed
/// one does if the charge has a typed one itself (typed since, it was out of sight, or that of another charge a late
/// log joined with this one: either way it is the one shown), or had one that was taken off ([`clear_manual`]).
fn stays_put(e: &Engine, car: CarId, id: u64, kept: &CostEntry, ch: &Charge) -> Result<bool> {
    if id == ch.id || kept.source != "manual" {
        return Ok(false);
    }
    // (the charge's own first: one taken off meanwhile was marked before it went)
    if records::cost(&e.inner.db, car, ch.id, ch.start_ms)?.is_some_and(|c| c.source == "manual") {
        return Ok(true);
    }
    Ok(taken_off(e, car, id)?.is_some_and(|at_ms| kept.at_ms <= at_ms))
}

/// Moves every cost kept where its charge does not find it to that charge ([`strays`], the car's lock held). Answers
/// the charges whose cost moved.
pub(crate) fn mend_months(e: &Engine, car: CarId) -> Result<Vec<Charge>> {
    let mut out = Vec::new();
    for ((id, t), ch) in strays(e, car)? {
        let Some(kept) = records::cost(&e.inner.db, car, id, t)? else { continue };
        // (asked again: of two typed costs that belong to one charge now, the first moved is its typed cost, and the
        // other stays where it is)
        if !stays_put(e, car, id, &kept, &ch)? && take_cost(e, car, (id, t), &ch)? {
            out.push(ch);
        }
    }
    Ok(out)
}

/// The cost at the place's price as it is now (nothing kept, nothing written).
pub fn price_now(e: &Engine, ch: &Charge, curve: &[ChargePoint], car_tz: &str) -> Option<CostEntry> {
    free_now(e, ch, car_tz).or_else(|| price_in(e, &e.places(), ch, curve, car_tz))
}

/// The free Supercharging cost of a charge, where the car's settings make it free ([`free_supercharging`]).
pub(crate) fn free_now(e: &Engine, ch: &Charge, car_tz: &str) -> Option<CostEntry> {
    free_supercharging(e, &e.places(), ch, car_tz)
}

/// A DC charge (its kind as listed: stored, else inferred, [`crate::query::charges::kind_of`]) on a day the car's
/// free Supercharging covers (its settings, days in the car's time zone) costs
/// nothing. The charger's own name is not decoded, so a DC charge counts as Supercharging unless it is at a saved
/// place with a price whose name does not say Supercharger (a priced third-party charger keeps its price). The zero
/// is in the place's currency, else that of the first priced place; with no currency known at all it is left to
/// the place price (none).
fn free_supercharging(e: &Engine, places: &crate::placing::Places, ch: &Charge, car_tz: &str) -> Option<CostEntry> {
    // (the kind as listed: one no input said but its power or place tells is DC here too)
    if crate::query::charges::kind_of(ch, places).kind != Some(model::ChargeKind::Dc) {
        return None;
    }
    let ranges = crate::query::fleet::settings_of(e, ch.car).ok()?.free_supercharging;
    if ranges.is_empty() {
        return None;
    }
    let day = crate::tz::date_str(ch.start_ms, crate::tz::zone(car_tz));
    let covered = ranges.iter().any(|r| r.from_date <= day && r.to_date.as_ref().is_none_or(|t| day <= *t));
    if !covered {
        return None;
    }
    let here = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon));
    // a price worked out from Supercharger invoices does not make a place a third-party charger
    let priced = here.and_then(|p| places.typed_price(p.id)).map(|d| &d.price.currency);
    if let (Some(p), Some(_)) = (here, priced)
        && !p.name.to_lowercase().contains("supercharger")
    {
        return None;
    }
    let currency = priced
        .or_else(|| here.and_then(|p| places.prices(p.id).last()).map(|d| &d.price.currency))
        .or_else(|| places.all().iter().find_map(|p| p.price.as_ref()).map(|p| &p.currency))
        .cloned()?;
    Some(CostEntry {
        amount: 0.0,
        currency,
        source: "free_supercharging".into(),
        mode: None,
        entered: None,
        energy_basis: Some(if ch.energy_used_kwh.is_some() { "grid" } else { "pack" }.into()),
        place: here.map(|p| p.id),
        parts: Vec::new(),
        session_fee: None,
        gap_ms: 0,
        at_ms: now_ms(),
        cycle: None,
        of: None,
        billed: None,
        stood: None,
    })
}

/// The cost at the price of the place it is at among `places` (the saved ones, or a draft set for a preview): the
/// place's price in force on the day the charge started, in the place's time zone (else the car's). With tiered prices
/// the charge follows on from the kWh of the earlier charges at that place in its billing cycle (every car's, matched
/// among `places`), as [`Cycles`] reads them.
pub fn price_in(
    e: &Engine,
    places: &crate::placing::Places,
    ch: &Charge,
    curve: &[ChargePoint],
    car_tz: &str,
) -> Option<CostEntry> {
    price_with(e, places, ch, curve, car_tz, &mut Cycles::default())
}

/// [`price_in`] with the billing cycles read so far (pricing many charges: each cycle's charges are read once).
pub(crate) fn price_with(
    e: &Engine,
    places: &crate::placing::Places,
    ch: &Charge,
    curve: &[ChargePoint],
    car_tz: &str,
    cycles: &mut Cycles,
) -> Option<CostEntry> {
    let mended = priced_as(e, ch);
    let ch = mended.as_ref();
    let pos = ch.position.as_ref()?;
    let place = places.place_at(pos.lat, pos.lon)?;
    let extra = places.extra(place.id);
    let tz = extra.and_then(|x| x.time_zone.as_deref()).unwrap_or(car_tz);
    let day = crate::tz::date_str(ch.start_ms, crate::tz::zone(tz));
    let given = &places.price_on(place.id, &day)?.price;
    let grid_kwh = grid_of(ch);
    let plan = &crate::query::places::plan_of(given);
    let mut tariff = places::Tariff::new(plan, tz).or_else(|_| places::Tariff::new(plan, "UTC")).ok()?;
    if let Some(t) = given.tiers.as_ref() {
        // (the steps price a rate with no price per kWh of its own too)
        let no_price = |i: usize| given.rates.get(i).is_some_and(|r| r.per_kwh.is_none());
        tariff = tariff.with_tiers(t).ok()?.with_steps_in(no_price);
    }
    let cycle = match tariff.cycle_of(ch.start_ms) {
        Some(span) => Some((span.0, span.1, cycles.before(e, places, place.id, span, ch).ok()?)),
        None => None,
    };
    let before = cycle.map_or(0.0, |c| c.2);
    let per_minute = minute_price(&tariff, given, ch.start_ms);
    let minutes = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0;
    let c = cost_at(&tariff, ch, curve, before)?;
    let parts = c
        .parts
        .iter()
        .map(|p| CostPart {
            rate: p.rate.clone(),
            per_kwh: p.per_kwh,
            kwh: p.kwh,
            cost: p.cost,
            from_kwh: p.from_kwh,
            to_kwh: p.to_kwh,
        })
        .collect();
    let amount = c.total + per_minute * minutes;
    if !amount.is_finite() {
        return None;
    }
    Some(CostEntry {
        amount: round2(amount),
        currency: tariff.currency().to_string(),
        source: "tariff".into(),
        mode: None,
        entered: None,
        energy_basis: Some(if grid_kwh.is_some() { "grid" } else { "pack" }.into()),
        place: Some(place.id),
        parts,
        session_fee: plan.session_fee,
        gap_ms: c.gap_ms,
        at_ms: now_ms(),
        cycle: cycle.map(|(start_ms, end_ms, _)| records::TierCycle {
            start_ms,
            end_ms,
            before_kwh: c.tier_start_kwh.unwrap_or(before),
        }),
        of: Some(priced_of(ch)),
        billed: None,
        stood: Some(pos).filter(|p| p.t_ms < ch.start_ms).map(|p| (p.lat, p.lon)),
    })
}

/// What a charge costs at its place's price over the energy a meter at the wall counted in the meter's `sessions`
/// (each its start, end and kWh of this charge, oldest first): the amount of each session, and the currency. Each
/// one's kWh are at the rates of the hours the charge took them in, by its curve in that time (without one at the rate
/// the session's part began in). The charge's minutes are shared out by how long each session shares it, and its
/// session fee is paid once, in the one that shares it most; the cents of them all add up to the whole charge's cost.
/// The day's price, the price per minute and the tiers go by the charge's own start, as in [`price_in`]. `None` where
/// its place has no price, or it is free Supercharging.
pub fn price_at_wall(e: &Engine, ch: &Charge, sessions: &[(u64, u64, f64)]) -> Option<(Vec<f64>, String)> {
    let car = e.inner.db.car(ch.car).ok().flatten();
    let car_tz = car.map_or_else(|| "UTC".to_string(), |c| e.car_zone(&c).0);
    let places = e.places();
    if free_supercharging(e, &places, ch, &car_tz).is_some() {
        return None;
    }
    let pos = ch.position.as_ref()?;
    let place = places.place_at(pos.lat, pos.lon)?;
    let tz = places.extra(place.id).and_then(|x| x.time_zone.as_deref()).unwrap_or(&car_tz);
    let day = crate::tz::date_str(ch.start_ms, crate::tz::zone(tz));
    let given = &places.price_on(place.id, &day)?.price;
    let plan = &crate::query::places::plan_of(given);
    let mut tariff = places::Tariff::new(plan, tz).or_else(|_| places::Tariff::new(plan, "UTC")).ok()?;
    if let Some(t) = given.tiers.as_ref() {
        let no_price = |i: usize| given.rates.get(i).is_some_and(|r| r.per_kwh.is_none());
        tariff = tariff.with_tiers(t).ok()?.with_steps_in(no_price);
    }
    let mut before = match tariff.cycle_of(ch.start_ms) {
        Some(span) => Cycles::default().before(e, &places, place.id, span, ch).ok()?,
        None => 0.0,
    };
    // (only prices by the hour need the curve; one that can't be read is none, as for the charge's own cost)
    let curve = if given.rates.is_empty() { Vec::new() } else { curve_of(e, ch.car, ch).unwrap_or_default() };
    let shared: Vec<u64> =
        sessions.iter().map(|s| s.1.min(ch.end_ms).saturating_sub(s.0.max(ch.start_ms)).max(1)).collect();
    let all = shared.iter().sum::<u64>() as f64;
    let most = (0..shared.len()).min_by_key(|&i| std::cmp::Reverse(shared[i]));
    let minutes = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0;
    let by_minutes = minute_price(&tariff, given, ch.start_ms) * minutes;
    let (mut total, mut out) = (0.0f64, Vec::with_capacity(sessions.len()));
    for (i, &(from, to, kwh)) in sessions.iter().enumerate() {
        let own: Vec<ChargePoint> = curve
            .iter()
            .filter(|p| (from..=to).contains(&p.t_ms) && p.power_kw.is_some_and(f64::is_finite))
            .cloned()
            .collect();
        let c = if own.len() < 2 {
            tariff.energy_cost(kwh, from.max(ch.start_ms), before)
        } else {
            let opts = places::CostOptions { grid_kwh: Some(kwh), ..places::CostOptions::default() };
            tariff.charge_cost_after(&own, &opts, before)
        };
        before += kwh;
        let fee = if most == Some(i) { c.session_fee } else { 0.0 };
        let so_far = total + c.energy_cost + by_minutes * shared[i] as f64 / all + fee;
        if !so_far.is_finite() {
            return None;
        }
        out.push(round2(round2(so_far) - round2(total)));
        total = so_far;
    }
    Some((out, tariff.currency().to_string()))
}

/// The price per minute of a charge that started at `start_ms`: a rate's own (the one in force then), else the price's.
fn minute_price(tariff: &places::Tariff, given: &crate::query::places::Price, start_ms: u64) -> f64 {
    let rate = tariff.rate_at(start_ms).and_then(|i| given.rates.get(i)).and_then(|r| r.per_minute);
    rate.or(given.per_minute).unwrap_or(0.0)
}

/// Whether a place's price kept of a charge has the energy of a rate without a price per kWh at 0 though its place has
/// a standard price for it, as servers before charged it ([`crate::query::places::rate_left_free`]), and for no other
/// reason: but for that rate it is, figure by figure (each part's price, the session fee, the minutes), what the
/// price in force on its day gives. One kept at a price that was another since is not told so, and stays.
pub(crate) fn rate_left_free(places: &crate::placing::Places, k: &CostEntry, ch: &Charge, car_tz: &str) -> bool {
    let here = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
    let Some(place) = here.filter(|_| k.source == "tariff" && k.place == here) else { return false };
    let tz = places.extra(place).and_then(|x| x.time_zone.as_deref()).unwrap_or(car_tz);
    let day = crate::tz::date_str(ch.start_ms, crate::tz::zone(tz));
    let Some(p) = places.price_on(place, &day).map(|d| &d.price) else { return false };
    if !crate::query::places::rate_left_free(p, &k.parts) {
        return false;
    }
    let plan = &crate::query::places::plan_of(p);
    let Ok(tariff) = places::Tariff::new(plan, tz).or_else(|_| places::Tariff::new(plan, "UTC")) else { return false };
    let near = |a: f64, b: f64| (a - b).abs() < 1e-4;
    let steps = p.tiers.as_ref().map_or(&[][..], |t| &t.steps[..]);
    let as_now = |x: &CostPart| match &x.rate {
        Some(n) => p.rates.iter().any(|r| r.name.trim() == n && near(r.per_kwh.unwrap_or(0.0), x.per_kwh)),
        None if x.from_kwh.is_some() => steps.iter().any(|s| near(s.per_kwh, x.per_kwh)),
        None => p.per_kwh.is_some_and(|v| near(v, x.per_kwh)),
    };
    let (start, end) = k.of.map_or((ch.start_ms, ch.end_ms), |of| (of.start_ms.unwrap_or(ch.start_ms), of.end_ms));
    let minutes = end.saturating_sub(start) as f64 / 60_000.0;
    let energy: f64 = k.parts.iter().map(|x| x.cost).sum();
    let fee = p.session_fee.unwrap_or(0.0);
    k.currency == tariff.currency()
        && near(k.session_fee.unwrap_or(0.0), fee)
        && k.parts.iter().all(as_now)
        && (k.amount - energy - fee - minute_price(&tariff, p, start) * minutes).abs() < 0.011
}

/// Takes off the place's price kept behind a typed cost where it is one of [`rate_left_free`]: the typed cost taken
/// off, the charge is priced at its place's price. The typed cost itself stays as it is.
pub(crate) fn drop_free_behind(e: &Engine, places: &crate::placing::Places, ch: &Charge, car_tz: &str) -> Result<()> {
    if replaced(e, ch.car, ch.id)?.is_some_and(|k| rate_left_free(places, &k, ch, car_tz)) {
        put_replaced(e, ch.car, ch.id, None)?;
    }
    Ok(())
}

/// Whether a place's price of a charge is by a position from before it ([`CostEntry::stood`]) that is not where the
/// charge is now.
fn is_elsewhere(k: &CostEntry, ch: &Charge) -> bool {
    let far = |(lat, lon): (f64, f64)| {
        let near = |p: &model::Position| places::distance_m(lat, lon, p.lat, p.lon) <= crate::stayed::SAME_M;
        !ch.position.as_ref().is_some_and(near)
    };
    k.source == "tariff" && k.stood.is_some_and(far)
}

/// Whether the cost `k` kept of a charge, or the place's price put aside when `k` was typed, is of a position from
/// before the charge that is not where the charge is now.
pub(crate) fn elsewhere(e: &Engine, k: &CostEntry, ch: &Charge) -> Result<bool> {
    if k.source != "manual" {
        return Ok(is_elsewhere(k, ch));
    }
    Ok(replaced(e, ch.car, ch.id)?.is_some_and(|k| is_elsewhere(&k, ch)))
}

/// Takes off what [`elsewhere`] tells of. Answers whether the charge's own kept cost went.
pub(crate) fn drop_elsewhere(e: &Engine, ch: &Charge) -> Result<bool> {
    if replaced(e, ch.car, ch.id)?.is_some_and(|k| is_elsewhere(&k, ch)) {
        put_replaced(e, ch.car, ch.id, None)?;
    }
    let mut gone = false;
    records::change_costs(&e.inner.db, ch.car, ch.start_ms, |all| {
        gone = all.get(&ch.id).is_some_and(|k| is_elsewhere(k, ch));
        gone && all.remove(&ch.id).is_some()
    })?;
    Ok(gone)
}

/// Takes off the place's prices kept behind the typed costs of a car that are of `place`: a typed cost taken off, its
/// charge is priced at the place's price as it is then. The typed costs themselves stay as they are, and one under an
/// id no charge has now ([`strays`]) loses what is behind it too: it would go along to its charge.
pub(crate) fn drop_behind_at(e: &Engine, car: CarId, place: model::PlaceId) -> Result<()> {
    for t in cost_months() {
        for (id, _) in records::costs(&e.inner.db, car, t)?.into_iter().filter(|(_, k)| k.source == "manual") {
            if replaced(e, car, id)?.is_some_and(|k| k.source == "tariff" && k.place == Some(place)) {
                put_replaced(e, car, id, None)?;
            }
        }
    }
    Ok(())
}

/// What the energy of a charge costs at `tariff`, with the session fee: by its curve, else the charge's own energy at
/// the price of its start. `before`: the kWh of its billing cycle before it. `None`: neither says its energy.
fn cost_at(tariff: &places::Tariff, ch: &Charge, curve: &[ChargePoint], before: f64) -> Option<places::ChargeCost> {
    let grid_kwh = grid_of(ch);
    let known = grid_kwh.or(ch.energy_added_kwh);
    if curve.len() < 2 {
        return Some(tariff.energy_cost(known?, ch.start_ms, before));
    }
    // (an import's curve has whole kW: it tells when the energy was taken, the charge itself how much)
    let total = if ch.source == Source::Live { grid_kwh } else { known };
    let over = |grid_kwh: Option<f64>| {
        let opts = places::CostOptions { grid_kwh, ..places::CostOptions::default() };
        tariff.charge_cost_after(curve, &opts, before)
    };
    let mut by_curve = over(total);
    // (a logged curve with holes can have a fraction of the energy under it: the charge itself says how much then)
    if total.is_none()
        && by_curve.kwh > 0.0
        && let Some(whole) = far_over(by_curve.kwh, by_curve.gap_ms, ch)
    {
        by_curve = over(Some(whole));
    }
    Some(match known.filter(|k| k.is_finite() && *k > 0.0) {
        // a curve with no energy under it (its points too far apart, or all at 0 kW as an API's whole kW say
        // of a slow charge) prices nothing: the charge's own energy then, as for a charge without a curve
        Some(kwh) if by_curve.kwh <= 0.0 => {
            places::ChargeCost { gap_ms: by_curve.gap_ms, ..tariff.energy_cost(kwh, ch.start_ms, before) }
        }
        _ => by_curve,
    })
}

/// The energy a logged charge added, where the `kwh` under its curve, `gap_ms` of which is holes, are far less. Only
/// where the car's CAN data is part of it: an API's counter can be the charge before's, or the power at the wall.
fn far_over(kwh: f64, gap_ms: u64, ch: &Charge) -> Option<f64> {
    let added = crate::query::charges::energy_added_of(ch).0.filter(|a| gap_ms > 0 && kwh < a * 0.9 - 0.05);
    added.filter(|_| crate::query::charge_mend::has_can(ch))
}

/// The kWh a place's price was worked out over, by its parts; `None` where they say none.
fn kwh_of(k: &CostEntry) -> Option<f64> {
    let kwh: f64 = k.parts.iter().map(|p| p.kwh).sum();
    (k.source == "tariff" && kwh.is_finite() && kwh > 0.0).then_some(kwh)
}

/// The energy of a logged charge whose kept place's price is over only a part of it, as servers before could leave
/// one: priced while the charge was under way without a note of what it was worked out from ([`records::PricedOf`]),
/// so that nothing told it had grown, or by a curve with holes alone.
fn fell_short(k: &CostEntry, ch: &Charge) -> Option<f64> {
    let kwh = kwh_of(k).filter(|_| ch.source == Source::Live)?;
    match grid_of(ch).filter(|g| g.is_finite()) {
        Some(grid) => (kwh + (grid * 0.01).max(0.05) < grid).then_some(grid),
        None => far_over(kwh, k.gap_ms, ch),
    }
}

/// A place's price kept of a charge, over the energy the charge has now, at the prices it was kept at (the place's may
/// have changed since): an import's whose grid energy is worked out since, every part grown alike, and a logged one's
/// that fell short of it ([`fell_short`]) at one price per kWh. `None` where that is not all there is to it: the
/// charge changed otherwise, or steps or hours priced it.
pub(crate) fn at_its_prices(e: &Engine, k: &CostEntry, ch: &Charge) -> Option<CostEntry> {
    let steps = k.cycle.is_some() || k.parts.iter().any(|p| p.from_kwh.is_some());
    let was = kwh_of(k).filter(|_| !steps)?;
    let (as_priced, at_wall) = priced_over(e, ch);
    let ch = as_priced.as_ref();
    let fee = k.session_fee.unwrap_or(0.0);
    // (what the minutes cost, but for the rounding of the amount)
    let rest = k.amount - fee - k.parts.iter().map(|p| p.cost).sum::<f64>();
    let rest = if rest.abs() < 0.0051 { 0.0 } else { rest };
    let kwh = if ch.source == Source::Live {
        let one_price = matches!(k.parts.as_slice(), [p] if p.rate.is_none());
        if !one_price || rest != 0.0 || k.of.is_some_and(|of| grew(&of, ch)) || by_the_hour(&e.places(), ch) {
            return None;
        }
        fell_short(k, ch)?
    } else {
        let of = k.of.filter(|_| at_wall)?;
        if of.end_ms != ch.end_ms || of.start_ms.is_some_and(|s| s != ch.start_ms) {
            return None;
        }
        grid_of(ch)?
    };
    let by = kwh / was;
    let parts: Vec<CostPart> =
        k.parts.iter().map(|p| CostPart { kwh: p.kwh * by, cost: p.cost * by, ..p.clone() }).collect();
    let amount = parts.iter().map(|p| p.cost).sum::<f64>() + fee + rest;
    amount.is_finite().then(|| CostEntry {
        amount: round2(amount),
        parts,
        energy_basis: Some(if grid_of(ch).is_some() { "grid" } else { "pack" }.into()),
        at_ms: now_ms(),
        of: Some(priced_of(ch)),
        ..k.clone()
    })
}

/// The kWh of the charges at places with tiered prices, by billing cycle, as [`Cycles::before`] reads them: kept for
/// pricing many charges one after another (against one set of places), never longer.
#[derive(Default)]
pub(crate) struct Cycles {
    /// The charges of each place and cycle start.
    read: std::collections::HashMap<(model::PlaceId, u64), Vec<InCycle>>,
}

/// A charge in a billing cycle: what it is ordered by (its start, car and id), and its kWh.
type InCycle = ((u64, CarId, u64), f64);

impl Cycles {
    /// The kWh charged at `place` (matched among `places`) in the cycle `[start, end)` up to `ch`, by every car: the
    /// charges shown (imported history settled as the lists settle it) that started before it, or at the same moment
    /// and listed before it (by car, then id). Each counts its grid energy, else what went into the pack.
    fn before(
        &mut self,
        e: &Engine,
        places: &crate::placing::Places,
        place: model::PlaceId,
        (start, end): (u64, u64),
        ch: &Charge,
    ) -> std::result::Result<f64, QueryError> {
        let me = (ch.start_ms, ch.car, ch.id);
        if let std::collections::hash_map::Entry::Vacant(slot) = self.read.entry((place, start)) {
            let mut all = Vec::new();
            for car in crate::query::all_cars(e)? {
                let shown = crate::query::system::Shown::new(e, car, None)?;
                crate::query::drives::each::<Charge>(e, car, start, end, None, &shown, false, |o| {
                    let here = o.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
                    let as_priced = priced_as(e, &o);
                    let kwh = grid_of(&as_priced).or(as_priced.energy_added_kwh);
                    let kwh = kwh.filter(|k| k.is_finite() && *k > 0.0);
                    if let (true, Some(kwh)) = (here == Some(place), kwh) {
                        all.push(((o.start_ms, o.car, o.id), kwh));
                    }
                    Ok(true)
                })?;
            }
            all.sort_by_key(|x| x.0);
            slot.insert(all);
        }
        let all = self.read.get(&(place, start)).map_or(&[][..], Vec::as_slice);
        Ok(all.iter().take_while(|x| x.0 < me).map(|x| x.1).sum())
    }
}

/// The grid energy a charge is priced over, where known: an import's 0 (a charger it could not read) is not.
fn grid_of(ch: &Charge) -> Option<f64> {
    ch.energy_used_kwh.filter(|k| ch.source == Source::Live || k.is_finite() && *k > 0.0)
}

/// The cost a past charge without one gets at its place ([`crate::place_costs`], a reprice): the place's price of its
/// day. An imported charge its import said was free (a 0 without the currency its import was not told) costs 0 in the
/// price's currency; any other amount of unknown currency gives way to the place's price.
pub(crate) fn place_cost(
    e: &Engine,
    places: &crate::placing::Places,
    ch: &Charge,
    curve: &[ChargePoint],
    car_tz: &str,
    cycles: &mut Cycles,
) -> Option<CostEntry> {
    let priced = price_with(e, places, ch, curve, car_tz, cycles)?;
    match ch.source.site() {
        Some(site) if ch.cost == Some(0.0) => Some(CostEntry {
            amount: 0.0,
            source: site.word().into(),
            energy_basis: None,
            parts: Vec::new(),
            session_fee: None,
            gap_ms: 0,
            cycle: None,
            of: None,
            ..priced
        }),
        _ => Some(priced),
    }
}

/// Whether a charge is at a saved place with a price in force on its day.
pub(crate) fn covered(places: &crate::placing::Places, ch: &Charge, car_tz: &str) -> bool {
    let place = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon));
    place.is_some_and(|p| {
        let tz = places.extra(p.id).and_then(|x| x.time_zone.as_deref()).unwrap_or(car_tz);
        places.price_on(p.id, &crate::tz::date_str(ch.start_ms, crate::tz::zone(tz))).is_some()
    })
}

/// Whether pricing a charge takes its curve: a logged one's always (as it is settled); an import's where its place has
/// prices by the hour, or the charge does not say its energy.
pub(crate) fn needs_curve(places: &crate::placing::Places, ch: &Charge) -> bool {
    ch.source == Source::Live || grid_of(ch).or(ch.energy_added_kwh).is_none() || by_the_hour(places, ch)
}

/// Whether a charge's place has prices by the hour (of any day).
pub(crate) fn by_the_hour(places: &crate::placing::Places, ch: &Charge) -> bool {
    ch.position
        .as_ref()
        .and_then(|p| places.place_at(p.lat, p.lon))
        .is_some_and(|p| places.prices(p.id).iter().any(|d| !d.price.rates.is_empty()))
}

/// Whether a kept cost is the import's own (an admin's, a place's price and free Supercharging are not).
pub(crate) fn imports_own(ch: &Charge, k: &CostEntry) -> bool {
    ch.source.site().is_some_and(|s| k.source == s.word())
}

/// A charge with the energies it is priced over: an imported one's put right where its row holds another charge's, or
/// none ([`crate::query::charge_mend::mended`]), and over the grid energy its page works out for it
/// ([`crate::query::charge_mend::at_the_wall`]).
pub(crate) fn priced_as<'a>(e: &Engine, ch: &'a Charge) -> std::borrow::Cow<'a, Charge> {
    priced_over(e, ch).0
}

/// [`priced_as`], and whether its grid energy was worked out from its volts and amps.
fn priced_over<'a>(e: &Engine, ch: &'a Charge) -> (std::borrow::Cow<'a, Charge>, bool) {
    use crate::query::charge_mend;
    use std::borrow::Cow;
    if ch.source == Source::Live {
        return (Cow::Borrowed(ch), false);
    }
    let Ok((own, worked)) = charge_mend::mended(e, ch.car, ch) else { return (Cow::Borrowed(ch), false) };
    // (its page shows none where its curve gives no better one)
    if worked.grid_gone.is_some() {
        return (own, false);
    }
    // (nor does its page put another over one worked out from the curve already)
    if worked.grid {
        return (own, true);
    }
    match charge_mend::at_the_wall(e, ch.car, &own) {
        Ok(Some(c)) => (Cow::Owned(c), true),
        _ => (own, false),
    }
}

/// Whether an imported charge's curve can't be read, or is of a stretch a TeslaFi import took away to read it again
/// ([`crate::importer::reading_again`]).
fn curve_away(e: &Engine, ch: &Charge) -> bool {
    let again = || crate::importer::reading_again(&e.inner.db, ch.car).unwrap_or(true);
    ch.source == Source::Teslafi && again() || curve_of(e, ch.car, ch).is_err()
}

/// Whether a place's cost was worked out from the charge as it was before it changed (its end or energy, or over the
/// energy added where its grid energy is known now). An energy added that is worked out may differ a little as more
/// charges tell the car's figures: that alone is no change. Nor is a change of its energies alone while its curve is
/// away ([`curve_away`]): what they are can't be told then.
pub(crate) fn outdated(e: &Engine, k: &CostEntry, ch: &Charge) -> bool {
    let Some(of) = k.of.filter(|_| k.source == "tariff") else { return false };
    let as_priced = priced_as(e, ch);
    let now = priced_of(&as_priced);
    let grid = grid_of(&as_priced).is_some();
    let worked = matches!(as_priced, std::borrow::Cow::Owned(_)) && !grid;
    let differs = match (of.kwh, now.kwh) {
        (Some(a), Some(b)) => (a - b).abs() > if worked { 0.05 + b * 0.05 } else { 0.01 },
        (a, b) => a.is_some() != b.is_some(),
    };
    if of.end_ms != now.end_ms {
        return true;
    }
    let other_basis = match k.energy_basis.as_deref() {
        Some("grid") => !grid,
        Some("pack") => grid,
        _ => false,
    };
    // (its curve can't be read now, or an import has yet to store it again: no word that it has no grid energy, nor
    // that the row's own, which the curve had put right or shown to be impossible, is the charge's)
    if k.energy_basis.is_some() && (other_basis || differs) && curve_away(e, ch) {
        return false;
    }
    // (over an energy added that is worked out, and moved a little past its volts times amps: no change)
    other_basis && !worked || differs
}

/// Whether two readings of a charge are priced the same.
pub(crate) fn priced_alike(a: &Charge, b: &Charge) -> bool {
    let of = |c: &Charge| {
        (c.start_ms, c.end_ms, c.energy_used_kwh, c.energy_added_kwh, c.cost.filter(|_| c.source != Source::Live))
    };
    let at = |c: &Charge| c.position.as_ref().map(|p| (p.lat, p.lon));
    of(a) == of(b) && at(a) == at(b)
}

/// Keeps an import's own cost of a charge, over a place's price it was given before. A typed cost holds: the import's
/// is put aside, as the cost it had before ([`clear_manual`] brings it back).
pub(crate) fn put_imported(e: &Engine, car: CarId, ch: &Charge, c: CostEntry) -> Result<()> {
    let mut aside = false;
    records::change_costs(&e.inner.db, car, ch.start_ms, |all| {
        aside = all.get(&ch.id).is_some_and(|k| k.source == "manual");
        if !aside {
            all.insert(ch.id, c.clone());
        }
        !aside
    })?;
    if aside { put_replaced(e, car, ch.id, Some(&c)) } else { Ok(()) }
}

/// Whether a charge has its import's own cost, kept or put aside behind a typed one. A 0 kept in the currency of the
/// place's price ([`place_cost`]: its import was told none) is not it yet.
pub(crate) fn has_imports_own(e: &Engine, car: CarId, ch: &Charge) -> Result<bool> {
    let own = |k: &CostEntry| imports_own(ch, k) && k.place.is_none();
    Ok(match records::cost(&e.inner.db, car, ch.id, ch.start_ms)? {
        Some(k) if k.source == "manual" => replaced(e, car, ch.id)?.is_some_and(|b| own(&b)),
        k => k.is_some_and(|k| own(&k)),
    })
}

/// What a tariff cost of `ch` is worked out from.
fn priced_of(ch: &Charge) -> records::PricedOf {
    records::PricedOf {
        start_ms: Some(ch.start_ms),
        end_ms: ch.end_ms,
        kwh: ch.energy_used_kwh.or(ch.energy_added_kwh),
    }
}

/// Whether the charge has grown since its cost was worked out: it ends later, or has more energy (by more than
/// rounding; a rebuild that gives the same charge again changes nothing).
fn grew(of: &records::PricedOf, ch: &Charge) -> bool {
    let now = priced_of(ch);
    let more = match (of.kwh, now.kwh) {
        (Some(a), Some(b)) => b > a + 0.01,
        (None, Some(b)) => b > 0.01,
        _ => false,
    };
    now.end_ms > of.end_ms || more
}

/// Whether a place's price kept of a logged charge is not that of the charge as it is now: it has grown since
/// ([`grew`]), or a late log split it (it ends earlier, or starts later, and what it lost there is a charge of its
/// own, with a cost of its own). One that only lost something keeps its cost. `another`: see [`settle_among`].
fn out_of_date(k: &CostEntry, ch: &Charge, another: &dyn Fn(u64, u64) -> Result<bool>) -> Result<bool> {
    let Some(of) = k.of.filter(|_| k.source == "tariff") else { return Ok(false) };
    if grew(&of, ch) || ch.source != Source::Live {
        return Ok(grew(&of, ch));
    }
    let after = ch.end_ms.max(ch.start_ms + 1);
    if after < of.end_ms && another(after, of.end_ms)? {
        return Ok(true);
    }
    // (a charge first seen by its later logs has their id: split again, its last part keeps that id, and the cost of
    // the whole with it)
    match of.start_ms.filter(|was| *was < ch.start_ms) {
        Some(was) => another(was, ch.start_ms),
        None => Ok(false),
    }
}

/// [`out_of_date`] of a charge as it is stored, or left so by a server before ([`last_part_left`], [`fell_short`]).
pub(crate) fn stale(e: &Engine, car: CarId, k: &CostEntry, ch: &Charge) -> Result<bool> {
    if out_of_date(k, ch, &|a, b| starts_in(e, car, a, b))? || last_part_left(e, car, k, ch)? {
        return Ok(true);
    }
    // (a grid energy its page does not show, as it cannot be the charge's, is no word against a cost)
    Ok(fell_short(k, ch).is_some()
        && (grid_of(ch).is_none() || crate::query::charges::energy_from_grid(e, ch).is_some()))
}

/// The energy a charge was priced over and the less it has now (kWh), where it ends when it did then.
fn lost_energy(of: &records::PricedOf, ch: &Charge) -> Option<(f64, f64)> {
    let now = priced_of(ch);
    let (was, has) = (of.kwh?, now.kwh?);
    (now.end_ms == of.end_ms && was > has + 0.01).then_some((was, has))
}

/// Whether a logged charge is the last part of one that a server before priced whole and a late log split since, the
/// whole's cost left on it: that server did not note the whole's start ([`records::PricedOf`]), so the parts tell. It
/// ends when the whole did with less energy, and it and the charges right before it (each ending within the quiet that
/// settles the timeline, which the whole went on across) have the whole's together. With no such charges before it, it
/// only lost something and keeps its cost.
fn last_part_left(e: &Engine, car: CarId, k: &CostEntry, ch: &Charge) -> Result<bool> {
    let of = k.of.filter(|of| k.source == "tariff" && ch.source == Source::Live && of.start_ms.is_none());
    let Some((was, has)) = of.and_then(|of| lost_energy(&of, ch)) else { return Ok(false) };
    // (the whole may have counted a little across the time missing between its parts)
    let near = (was * 0.05).max(0.3);
    let gap = e.inner.opts.params.settle_ms;
    let (mut all, mut at, mut parts) = (has, ch.start_ms, 0);
    while all < was - near {
        let from = at.saturating_sub(gap.saturating_add(1));
        let rows = crate::pipeline::all_rows::<Charge>(&e.inner.db, car, from, at, Some(Source::Live))?;
        let before = rows.into_iter().filter(|c| c.start_ms < at && c.end_ms <= at).max_by_key(|c| c.end_ms);
        let Some(c) = before.filter(|c| at - c.end_ms <= gap) else { break };
        all += priced_of(&c).kwh.unwrap_or(0.0);
        at = c.start_ms;
        parts += 1;
    }
    Ok(parts > 0 && (all - was).abs() <= near)
}

/// Whether a logged charge of the car as stored starts in `[from_ms, to_ms)`.
pub(crate) fn starts_in(e: &Engine, car: CarId, from_ms: u64, to_ms: u64) -> Result<bool> {
    if from_ms >= to_ms {
        return Ok(false);
    }
    let rows = crate::pipeline::all_rows::<Charge>(&e.inner.db, car, from_ms, to_ms, Some(Source::Live))?;
    Ok(rows.iter().any(|c| (from_ms..to_ms).contains(&c.start_ms)))
}

/// What a part of a charge a late log split costs, at the price its whole was kept at (the place's may have
/// changed since): its own energy, read from its own `curve` as any charge's, and the session fee. Never its share of
/// the whole's cost: the curve of the whole went on across a gap of a few minutes, and what it counted there belongs
/// to neither part. `None` where one price per kWh is not all there is to it (rates by the hour, tiers, a price per
/// minute), or the charge grew: it is priced at the price as it is now.
pub(crate) fn part_of(k: &CostEntry, ch: &Charge, curve: &[ChargePoint]) -> Option<CostEntry> {
    let (of, now) = (k.of?, priced_of(ch));
    let [p] = k.parts.as_slice() else { return None };
    let fee = k.session_fee.unwrap_or(0.0);
    let basis = if grid_of(ch).is_some() { "grid" } else { "pack" };
    if ch.source != Source::Live
        || grew(&of, ch)
        || now.kwh.is_none_or(|v| !v.is_finite() || v <= 0.0)
        || k.cycle.is_some()
        || p.from_kwh.is_some()
        || k.energy_basis.as_deref() != Some(basis)
        || (k.amount - fee - p.cost).abs() > 0.01
    {
        return None;
    }
    let plan = model::PricePlan {
        currency: k.currency.clone(),
        per_kwh: p.per_kwh,
        rates: Vec::new(),
        session_fee: k.session_fee,
    };
    // (one price at every hour: the time zone does not matter)
    let c = cost_at(&places::Tariff::new(&plan, "UTC").ok()?, ch, curve, 0.0)?;
    let [own] = c.parts.as_slice() else { return None };
    Some(CostEntry {
        amount: round2(c.total),
        parts: vec![CostPart { kwh: own.kwh, cost: own.cost, ..p.clone() }],
        gap_ms: c.gap_ms,
        at_ms: now_ms(),
        of: Some(now),
        ..k.clone()
    })
}

/// The energy a cost typed per kWh is over, as the charge's page shows it: the grid's with that basis (the pack's
/// where the charge did not measure the grid's), else the pack's, each put right where the row's own is not the
/// charge's ([`crate::query::charges::energy_from_grid`], [`crate::query::charges::energy_into_pack`]). `live`: the
/// charge is still going, and shown as it comes in.
pub(crate) fn typed_kwh(e: &Engine, ch: &Charge, grid_basis: bool, live: bool) -> Option<f64> {
    let grid = match (grid_basis, live) {
        (false, _) => None,
        (true, true) => ch.energy_used_kwh,
        (true, false) => crate::query::charges::energy_from_grid(e, ch),
    };
    match grid {
        Some(grid) => Some(grid),
        None if live => crate::query::charges::energy_added_of(ch).0,
        None => crate::query::charges::energy_into_pack(e, ch),
    }
}

/// Whether there is an energy to multiply a rate by.
fn some_energy(kwh: &f64) -> bool {
    kwh.is_finite() && *kwh > 0.0
}

/// A typed cost as it is for the charge now: a rate per kWh or per minute is over the charge's energy or minutes as
/// they are (typed while the charge was going on, or before a late log made it longer, it follows the charge); a
/// total stays as typed. A rate per kWh on a charge that has lost its energy keeps the amount it had, and one typed
/// with the kWh billed is over those, whatever the charge becomes. `kwh`: the charge's energy, with the grid basis or
/// not ([`typed_kwh`]), asked only for a rate that is over it.
pub(crate) fn typed_now(mut k: CostEntry, ch: &Charge, kwh: impl FnOnce(bool) -> Option<f64>) -> CostEntry {
    let (Some(rate), true) = (k.entered, k.source == "manual") else { return k };
    let billed = k.billed.map(|b| b.kwh);
    let amount = match k.mode.as_deref() {
        Some("per_kwh") if billed.is_some() => billed.map(|kwh| rate * kwh),
        Some("per_kwh") => kwh(k.energy_basis.as_deref() == Some("grid")).filter(some_energy).map(|kwh| rate * kwh),
        Some("per_minute") => Some(rate * ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0),
        _ => None,
    };
    if let Some(a) = amount.filter(|a| a.is_finite()) {
        k.amount = round2(a);
    }
    k
}

pub(crate) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// How a typed cost is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Total,
    PerKwh,
    PerMinute,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "total" => Some(Mode::Total),
            "per_kwh" => Some(Mode::PerKwh),
            "per_minute" => Some(Mode::PerMinute),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Mode::Total => "total",
            Mode::PerKwh => "per_kwh",
            Mode::PerMinute => "per_minute",
        }
    }
}

/// A cost typed on a charge (`PUT .../cost`): kept across rebuilds and never repriced. `grid_basis`: the energy a
/// per-kWh amount is over is the grid's (else the pack's; the pack's too where the charge did not measure the grid's).
/// A rate per kWh or per minute is kept as the rate: its amount follows the charge's energy or minutes
/// ([`typed_now`]); per kWh on a charge with no energy is refused.
/// The cost the charge kept before (its place's price when it ended, an imported one) is put aside, and comes back
/// when the typed one is taken off ([`clear_manual`]).
pub fn set_manual(
    e: &Engine,
    car: CarId,
    charge: u64,
    mode: Mode,
    amount: f64,
    currency: &str,
    grid_basis: bool,
) -> Result<CostEntry, QueryError> {
    set_manual_billed(e, car, charge, mode, amount, currency, grid_basis, None)
}

/// [`set_manual`] with the kWh the charger billed, as the receipt says (`None`: not known). A rate per kWh is then
/// over them, and a charge whose grid side the car did not measure shows them as its energy from the grid, with the
/// efficiency over them ([`crate::query::charges`]). Kept with the cost, and taken off with it. One typed on a charge no
/// input logged is kept by its window ([`crate::query::not_logged`]).
#[allow(clippy::too_many_arguments)]
pub fn set_manual_billed(
    e: &Engine,
    car: CarId,
    charge: u64,
    mode: Mode,
    amount: f64,
    currency: &str,
    grid_basis: bool,
    kwh_billed: Option<f64>,
) -> Result<CostEntry, QueryError> {
    let db = &e.inner.db;
    let estimate = estimate_of(e, car, charge)?;
    let ch: Charge = match &estimate {
        Some(n) => n.charge.clone(),
        None => db.get(car, charge)?.ok_or(QueryError::NotFound("no_such_charge"))?,
    };
    if !amount.is_finite() || amount < 0.0 {
        return Err(QueryError::invalid("amount", "a cost is a number of 0 or more"));
    }
    if kwh_billed.is_some_and(|k| !k.is_finite() || k <= 0.0) {
        return Err(QueryError::invalid("kwh_billed", "the kWh billed are a number above 0"));
    }
    if estimate.is_some() && mode == Mode::PerMinute {
        let why = "This charge was not logged, so its minutes are not known. Enter the total.";
        return Err(QueryError::invalid("mode", why));
    }
    let grid = match &estimate {
        Some(n) => n.charge.energy_used_kwh,
        None => crate::query::charges::energy_from_grid(e, &ch),
    };
    let grid_basis = grid_basis && grid.is_some();
    let minutes = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0;
    let total = match mode {
        Mode::Total => amount,
        // (with no energy there is nothing to multiply: a cost of 0.00 would be kept as if it were typed)
        Mode::PerKwh => {
            let kwh = match (kwh_billed, &estimate) {
                (Some(kwh), _) => Some(kwh),
                (None, Some(n)) => n.kwh(grid_basis).filter(some_energy),
                (None, None) => {
                    let c = crate::query::car_of(e, car)?;
                    let live = crate::query::charges::ctx(e, &c)?.live == Some(ch.id);
                    typed_kwh(e, &ch, grid_basis, live).filter(some_energy)
                }
            };
            let kwh = kwh.ok_or_else(|| {
                QueryError::invalid("mode", "This charge has no energy to price per kWh. Enter the total.")
            })?;
            amount * kwh
        }
        Mode::PerMinute => amount * minutes,
    };
    let c = CostEntry {
        amount: round2(total),
        currency: currency.to_string(),
        source: "manual".into(),
        mode: Some(mode.word().into()),
        entered: Some(amount),
        energy_basis: Some(
            match kwh_billed {
                Some(_) => "billed",
                None if grid_basis => "grid",
                None => "pack",
            }
            .into(),
        ),
        place: None,
        parts: Vec::new(),
        session_fee: None,
        gap_ms: 0,
        at_ms: now_ms(),
        cycle: None,
        of: None,
        stood: None,
        billed: kwh_billed.map(|kwh| records::Billed {
            kwh,
            rate: (mode == Mode::PerKwh).then_some(amount),
            with_tax: false,
            rate_before_tax: None,
            tax: None,
            tax_unread: None,
        }),
    };
    if let Some(n) = &estimate {
        not_logged::put_typed(db, car, n, c.clone())?;
    } else {
        if let Some(before) = records::cost(db, car, charge, ch.start_ms)?.filter(|k| k.source != "manual") {
            put_replaced(e, car, charge, Some(&before))?;
        }
        records::put_cost(db, car, charge, ch.start_ms, Some(c.clone()))?;
    }
    e.emit(crate::Event::Rows {
        car,
        kinds: vec!["charges"],
        from_ms: ch.start_ms,
        to_ms: ch.end_ms.max(ch.start_ms + 1),
    });
    Ok(c)
}

/// The estimate with this id; `None` for the id of a stored charge.
fn estimate_of(e: &Engine, car: CarId, charge: u64) -> Result<Option<not_logged::NotLogged>, QueryError> {
    if !not_logged::is_id(charge) {
        return Ok(None);
    }
    Ok(Some(not_logged::by_id(e, &crate::query::car_of(e, car)?, charge)?))
}

/// Takes a typed cost off (`DELETE .../cost`), and answers whether there was one: a charge without one is left as it
/// is (its kept cost stays put). The charge gets back the cost it kept before the typed one; without one (typed while
/// it was going on), a charge that has ended is priced at its place's price as it is now, and an imported one shows
/// its own again. A place's price put aside before the charge grew, or was split, is worked out again ([`settle`]).
/// Where a late log joined the charge of others, the costs typed on those do not take its place.
pub fn clear_manual(e: &Engine, car: CarId, charge: u64) -> Result<bool, QueryError> {
    let db = &e.inner.db;
    if let Some(n) = estimate_of(e, car, charge)? {
        if !n.typed() {
            return Ok(false);
        }
        not_logged::clear_typed(db, car, &n)?;
        let (from_ms, to_ms) = (n.charge.start_ms, n.charge.end_ms);
        e.emit(crate::Event::Rows { car, kinds: vec!["charges"], from_ms, to_ms });
        return Ok(true);
    }
    let ch: Charge = db.get(car, charge)?.ok_or(QueryError::NotFound("no_such_charge"))?;
    if records::cost(db, car, charge, ch.start_ms)?.is_none_or(|k| k.source != "manual") {
        return Ok(false);
    }
    if ch.source == Source::Live {
        take_off_rest(e, car, &ch)?;
    }
    let before = replaced(e, car, charge)?;
    records::put_cost(db, car, charge, ch.start_ms, before)?;
    put_replaced(e, car, charge, None)?;
    let past = ended(e, car, &ch)?;
    let again = match records::cost(db, car, charge, ch.start_ms)? {
        None => past,
        Some(k) => stale(e, car, &k, &ch)?,
    };
    if ch.source == Source::Live && again {
        let tz = db.car(car)?.map_or_else(|| "UTC".to_string(), |c| e.car_zone(&c).0);
        let curve = curve_of(e, car, &ch)?;
        settle(e, car, &ch, &curve, &tz, past)?;
    }
    e.emit(crate::Event::Rows {
        car,
        kinds: vec!["charges"],
        from_ms: ch.start_ms,
        to_ms: ch.end_ms.max(ch.start_ms + 1),
    });
    // (one typed on the estimate it took the place of is not to come back on it)
    not_logged::forget_typed(db, car, &ch)?;
    // (an imported one with no cost of its own gets its place's price)
    e.place_costs_in(car, ch.start_ms, ch.start_ms + 1);
    Ok(true)
}

/// Whether a charge has ended the way the pipeline settles it: the car's data goes on past it by more than the gap
/// that ends a charge.
pub(crate) fn ended(e: &Engine, car: CarId, ch: &Charge) -> Result<bool> {
    let newest = records::meta(&e.inner.db, car)?.newest_ms.unwrap_or(0);
    Ok(newest > ch.end_ms + e.inner.opts.params.charge_gap_ms)
}

fn replaced_key(car: CarId, charge: u64) -> String {
    format!("car/{car}/cost-before-typed/{charge}")
}

/// The cost a charge kept before a cost was typed on it.
fn replaced(e: &Engine, car: CarId, charge: u64) -> Result<Option<CostEntry>> {
    records::get(&e.inner.db, records::NS, &replaced_key(car, charge))
}

pub(crate) fn put_replaced(e: &Engine, car: CarId, charge: u64, c: Option<&CostEntry>) -> Result<()> {
    let key = replaced_key(car, charge);
    match c {
        Some(c) => records::put(&e.inner.db, records::NS, &key, c),
        None => {
            e.inner.db.kv().delete(records::NS, &key)?;
            Ok(())
        }
    }
}

fn taken_off_key(car: CarId, charge: u64) -> String {
    format!("car/{car}/cost-taken-off/{charge}")
}

/// Up to when a cost typed under the id `charge`, which no charge has any more, was taken off with the typed cost of
/// the charge it is part of now.
fn taken_off(e: &Engine, car: CarId, charge: u64) -> Result<Option<u64>> {
    records::get(&e.inner.db, records::NS, &taken_off_key(car, charge))
}

/// The typed cost of `ch` is about to be taken off: no other that is its own now may come back in its place
/// ([`strays`]). One typed under the id of a charge that is part of it now is marked, and stays under that id for a
/// charge that has it again; one left of its own by another month goes.
fn take_off_rest(e: &Engine, car: CarId, ch: &Charge) -> Result<()> {
    let db = &e.inner.db;
    let own = records::month_of(ch.start_ms);
    for t in cost_months() {
        for (id, kept) in records::costs(db, car, t)?.into_iter().filter(|(_, k)| k.source == "manual") {
            if id == ch.id {
                if records::month_of(t) != own {
                    records::put_cost(db, car, id, t, None)?;
                }
            } else if db.get::<Charge>(car, id)?.is_none()
                && home_of(e, car, id)?.is_some_and(|h| h.id == ch.id)
                && taken_off(e, car, id)?.is_none_or(|at_ms| at_ms < kept.at_ms)
            {
                records::put(db, records::NS, &taken_off_key(car, id), &kept.at_ms)?;
            }
        }
    }
    Ok(())
}

/// The points of a charge's curve without the values no charge can have, or that jump away and come back: an import's
/// by the rules of what files brought ([`timeline::guard::imported`]), any other's by [`crate::query::possible::curve`].
pub(crate) fn curve_of(e: &Engine, car: CarId, ch: &Charge) -> Result<Vec<ChargePoint>> {
    let mut points =
        e.inner.db.read_points::<ChargePoint>(car, ch.source, ch.start_ms, ch.end_ms.max(ch.start_ms) + 1)?;
    if ch.source.is_imported() {
        timeline::guard::imported::settle_points(&mut points);
    } else {
        crate::query::possible::curve(&mut points);
    }
    Ok(points)
}

/// What [`reprice`] did (or would do, `dry_run`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Repriced {
    pub place: String,
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
    pub only_without_cost: bool,
    pub dry_run: bool,
    pub charges: u64,
    pub repriced: u64,
    pub unchanged: u64,
    pub examples: Vec<String>,
    pub example_rows: Vec<serde_json::Value>,
    pub cost_before: Vec<crate::query::Money>,
    pub cost_after: Vec<crate::query::Money>,
}

/// Applies the place's price as it is now to past charges there (`POST /places/{place}/reprice`), for the cars given.
/// Typed costs are never changed; `only_without_cost` changes only charges without one.
pub fn reprice(
    e: &Engine,
    place: model::PlaceId,
    cars: &[CarId],
    from_ms: Option<u64>,
    to_ms: Option<u64>,
    only_without_cost: bool,
    dry_run: bool,
) -> Result<Repriced, QueryError> {
    let db = &e.inner.db;
    let places = e.places();
    if places.get(place).is_none() {
        return Err(QueryError::NotFound("no_such_place"));
    }
    let mut out = Repriced {
        place: crate::query::place_ref(place),
        from_ms,
        to_ms,
        only_without_cost,
        dry_run,
        ..Repriced::default()
    };
    let mut before: std::collections::BTreeMap<String, f64> = Default::default();
    let mut after: std::collections::BTreeMap<String, f64> = Default::default();
    for &car in cars {
        let tz = db.car(car)?.map_or_else(|| "UTC".to_string(), |c| e.car_zone(&c).0);
        let rows: Vec<Charge> =
            crate::pipeline::all_rows(db, car, from_ms.unwrap_or(0), to_ms.unwrap_or(u64::MAX), None)?;
        for ch in rows {
            let here = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
            if here != Some(place) || ch.source != Source::Live {
                continue;
            }
            out.charges += 1;
            let kept = records::cost(db, car, ch.id, ch.start_ms)?;
            if kept.as_ref().is_some_and(|k| k.source == "manual")
                || only_without_cost && kept.is_some()
                || e.invoice_cost(car, &ch)?.is_some()
            {
                out.unchanged += 1;
                continue;
            }
            let curve = curve_of(e, car, &ch)?;
            let new = price_now(e, &ch, &curve, &tz);
            if new.as_ref().map(|c| (c.amount, &c.currency)) == kept.as_ref().map(|c| (c.amount, &c.currency)) {
                out.unchanged += 1;
                continue;
            }
            if let Some(k) = &kept {
                *before.entry(k.currency.clone()).or_default() += k.amount;
            }
            if let Some(n) = &new {
                *after.entry(n.currency.clone()).or_default() += n.amount;
            }
            out.repriced += 1;
            if out.examples.len() < 8 {
                out.examples.push(ch.id.to_string());
                out.example_rows.push(serde_json::json!({
                    "kind": "charge", "id": ch.id.to_string(), "car": CarRef(car), "start_ms": ch.start_ms,
                    "change": "repriced",
                }));
            }
            if !dry_run {
                keep(e, car, &ch, new)?;
            }
        }
        if !dry_run && out.repriced > 0 {
            e.emit(crate::Event::Rows {
                car,
                kinds: vec!["charges"],
                from_ms: from_ms.unwrap_or(0),
                to_ms: to_ms.unwrap_or(u64::MAX),
            });
        }
    }
    let money = |m: std::collections::BTreeMap<String, f64>| {
        m.into_iter().map(|(currency, amount)| crate::query::Money { currency, amount: round2(amount) }).collect()
    };
    out.cost_before = money(before);
    out.cost_after = money(after);
    Ok(out)
}
