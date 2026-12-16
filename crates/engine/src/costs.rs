//! What charges cost. A charge is priced at its place's price in force on the charge's day (a place has dated prices:
//! [`crate::placing::DatedPrice`]; one price or time-of-use rates in the place's time zone, else the car's; a session
//! fee and a price per minute where set) from its curve, the energy taken from the grid
//! where known. Once a charge has ended its cost is kept ([`records::CostEntry`]) and stays put: rebuilding the
//! charge, or changing the place's price, does not change it (only a charge that has grown since, its logs having
//! come late, is priced again as a whole). A price change reaches past charges that have a cost only through
//! [`reprice`]; one without a cost, imported or logged here, gets its place's price in the background
//! ([`crate::place_costs`]). A cost typed in ([`set_manual`]) is never repriced. A charge matched to a Supercharger invoice
//! ([`crate::invoices`]) costs what the invoice says, over any price; a typed cost still wins over it.

use crate::query::{CarRef, QueryError};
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
            // a rate typed per kWh or per minute follows the charge as it is now
            let now = typed_now(kept.clone(), ch);
            if now.amount != kept.amount {
                records::put_cost(db, car, ch.id, ch.start_ms, Some(now.clone()))?;
            }
            return Ok(Some(now));
        }
        // a place's price worked out before the charge was whole (logs that came late or out of order: it was
        // settled as far as it was known, and has grown since) is worked out again, at the price as it is now, and
        // kept, its end seen or not: a cost kept is always that of the whole charge as it is stored
        grown = kept.source == "tariff" && kept.of.is_some_and(|of| grew(&of, ch));
        if !grown {
            return Ok(Some(kept));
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
/// a cost with no new charge to go to stays where it was (the charge may come back).
pub(crate) fn carry(e: &Engine, car: CarId, old: &[Charge], new: &[Charge]) -> Result<()> {
    let db = &e.inner.db;
    let new_ids: std::collections::HashSet<u64> = new.iter().map(|c| c.id).collect();
    let overlap = |a: &Charge, b: &Charge| {
        let (x, y) = (a.start_ms.max(b.start_ms), a.end_ms.max(a.start_ms + 1).min(b.end_ms.max(b.start_ms + 1)));
        y.saturating_sub(x)
    };
    let mut moves: Vec<(bool, u64, &Charge, &Charge, CostEntry)> = Vec::new();
    for o in old.iter().filter(|o| !new_ids.contains(&o.id) && o.source == Source::Live) {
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
    for o in old.iter().filter(|o| !new_ids.contains(&o.id) && o.source == Source::Live) {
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
        tariff = tariff.with_tiers(t).ok()?;
    }
    let cycle = match tariff.cycle_of(ch.start_ms) {
        Some(span) => Some((span.0, span.1, cycles.before(e, places, place.id, span, ch).ok()?)),
        None => None,
    };
    let before = cycle.map_or(0.0, |c| c.2);
    // a rate's own price per minute (the rate in force when the charge started), else the price's
    let rate_per_minute = tariff.rate_at(ch.start_ms).and_then(|i| given.rates.get(i)).and_then(|r| r.per_minute);
    let per_minute = rate_per_minute.or(given.per_minute).unwrap_or(0.0);
    let minutes = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0;
    let known = grid_kwh.or(ch.energy_added_kwh);
    let c = if curve.len() >= 2 {
        // (an import's curve has whole kW: it tells when the energy was taken, the charge itself how much)
        let total = if ch.source == Source::Live { grid_kwh } else { known };
        let opts = places::CostOptions { grid_kwh: total, ..places::CostOptions::default() };
        let by_curve = tariff.charge_cost_after(curve, &opts, before);
        match known.filter(|k| k.is_finite() && *k > 0.0) {
            // a curve with no energy under it (its points too far apart, or all at 0 kW as an API's whole kW say
            // of a slow charge) prices nothing: the charge's own energy then, as for a charge without a curve
            Some(kwh) if by_curve.kwh <= 0.0 => {
                places::ChargeCost { gap_ms: by_curve.gap_ms, ..tariff.energy_cost(kwh, ch.start_ms, before) }
            }
            _ => by_curve,
        }
    } else {
        tariff.energy_cost(known?, ch.start_ms, before)
    };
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
                    let kwh = grid_of(&o).or(o.energy_added_kwh).filter(|k| k.is_finite() && *k > 0.0);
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
    ch.source == Source::Live
        || grid_of(ch).or(ch.energy_added_kwh).is_none()
        || ch
            .position
            .as_ref()
            .and_then(|p| places.place_at(p.lat, p.lon))
            .is_some_and(|p| places.prices(p.id).iter().any(|d| !d.price.rates.is_empty()))
}

/// Whether a kept cost is the import's own (an admin's, a place's price and free Supercharging are not).
pub(crate) fn imports_own(ch: &Charge, k: &CostEntry) -> bool {
    ch.source.site().is_some_and(|s| k.source == s.word())
}

/// Whether a place's cost was worked out from the charge as it was before it changed (its end or energy).
pub(crate) fn outdated(k: &CostEntry, ch: &Charge) -> bool {
    let now = priced_of(ch);
    k.source == "tariff"
        && k.of.is_some_and(|of| {
            of.end_ms != now.end_ms
                || match (of.kwh, now.kwh) {
                    (Some(a), Some(b)) => (a - b).abs() > 0.01,
                    (a, b) => a.is_some() != b.is_some(),
                }
        })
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
    records::PricedOf { end_ms: ch.end_ms, kwh: ch.energy_used_kwh.or(ch.energy_added_kwh) }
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

/// The energy a cost typed per kWh is over: the grid's with that basis (the pack's where the charge did not
/// measure the grid's), else the pack's.
fn typed_kwh(ch: &Charge, grid_basis: bool) -> Option<f64> {
    let grid = ch.energy_used_kwh.filter(|_| grid_basis);
    grid.or(ch.energy_added_kwh).filter(|k| k.is_finite() && *k > 0.0)
}

/// A typed cost as it is for the charge now: a rate per kWh or per minute is over the charge's energy or minutes as
/// they are (typed while the charge was going on, or before a late log made it longer, it follows the charge); a
/// total stays as typed. A rate per kWh on a charge that has lost its energy keeps the amount it had.
pub(crate) fn typed_now(mut k: CostEntry, ch: &Charge) -> CostEntry {
    let (Some(rate), true) = (k.entered, k.source == "manual") else { return k };
    let amount = match k.mode.as_deref() {
        Some("per_kwh") => typed_kwh(ch, k.energy_basis.as_deref() == Some("grid")).map(|kwh| rate * kwh),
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
    let db = &e.inner.db;
    let ch: Charge = db.get(car, charge)?.ok_or(QueryError::NotFound("no_such_charge"))?;
    if !amount.is_finite() || amount < 0.0 {
        return Err(QueryError::invalid("amount", "a cost is a number of 0 or more"));
    }
    let grid_basis = grid_basis && ch.energy_used_kwh.is_some();
    let minutes = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0;
    let total = match mode {
        Mode::Total => amount,
        // (with no energy there is nothing to multiply: a cost of 0.00 would be kept as if it were typed)
        Mode::PerKwh => {
            amount
                * typed_kwh(&ch, grid_basis).ok_or_else(|| {
                    QueryError::invalid("mode", "This charge has no energy to price per kWh. Enter the total.")
                })?
        }
        Mode::PerMinute => amount * minutes,
    };
    let c = CostEntry {
        amount: round2(total),
        currency: currency.to_string(),
        source: "manual".into(),
        mode: Some(mode.word().into()),
        entered: Some(amount),
        energy_basis: Some(if grid_basis { "grid" } else { "pack" }.into()),
        place: None,
        parts: Vec::new(),
        session_fee: None,
        gap_ms: 0,
        at_ms: now_ms(),
        cycle: None,
        of: None,
        billed: None,
    };
    if let Some(before) = records::cost(db, car, charge, ch.start_ms)?.filter(|k| k.source != "manual") {
        put_replaced(e, car, charge, Some(&before))?;
    }
    records::put_cost(db, car, charge, ch.start_ms, Some(c.clone()))?;
    e.emit(crate::Event::Rows {
        car,
        kinds: vec!["charges"],
        from_ms: ch.start_ms,
        to_ms: ch.end_ms.max(ch.start_ms + 1),
    });
    Ok(c)
}

/// Takes a typed cost off (`DELETE .../cost`), and answers whether there was one: a charge without one is left as it
/// is (its kept cost stays put). The charge gets back the cost it kept before the typed one; without one (typed while
/// it was going on), a charge that has ended is priced at its place's price as it is now, and an imported one shows
/// its own again.
pub fn clear_manual(e: &Engine, car: CarId, charge: u64) -> Result<bool, QueryError> {
    let db = &e.inner.db;
    let ch: Charge = db.get(car, charge)?.ok_or(QueryError::NotFound("no_such_charge"))?;
    if records::cost(db, car, charge, ch.start_ms)?.is_none_or(|k| k.source != "manual") {
        return Ok(false);
    }
    let before = replaced(e, car, charge)?;
    records::put_cost(db, car, charge, ch.start_ms, before)?;
    put_replaced(e, car, charge, None)?;
    if ch.source == Source::Live && records::cost(db, car, charge, ch.start_ms)?.is_none() && ended(e, car, &ch)? {
        let tz = db.car(car)?.map_or_else(|| "UTC".to_string(), |c| e.car_zone(&c).0);
        let curve = curve_of(e, car, &ch)?;
        settle(e, car, &ch, &curve, &tz, true)?;
    }
    e.emit(crate::Event::Rows {
        car,
        kinds: vec!["charges"],
        from_ms: ch.start_ms,
        to_ms: ch.end_ms.max(ch.start_ms + 1),
    });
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

fn put_replaced(e: &Engine, car: CarId, charge: u64, c: Option<&CostEntry>) -> Result<()> {
    let key = replaced_key(car, charge);
    match c {
        Some(c) => records::put(&e.inner.db, records::NS, &key, c),
        None => {
            e.inner.db.kv().delete(records::NS, &key)?;
            Ok(())
        }
    }
}

pub(crate) fn curve_of(e: &Engine, car: CarId, ch: &Charge) -> Result<Vec<ChargePoint>> {
    Ok(e.inner.db.read_points::<ChargePoint>(car, ch.source, ch.start_ms, ch.end_ms.max(ch.start_ms) + 1)?)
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
