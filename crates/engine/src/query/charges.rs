//! `/charges` (one car or several), a charge, its curve, `/charging-stats`, its places and the DC curve.
//!
//! Every list here reads the db a page at a time ([`each`]) and keeps only what it answers: the page asked for (the
//! best `limit` rows after the cursor, whatever the sort), running totals, and fixed-size tallies. Nothing loads a
//! period's rows to sort them. What the imports fill into a live charge is worked out once and kept, in memory and
//! across restarts, while what it was made from stays the same ([`FillDone`]).

use super::charge_mend;
use super::not_logged::Estimates;
use super::now::kind_word;
use super::system::Shown;
use super::{
    Address, CarRef, CursorBody, Money, Paging, Period, QResult, QueryError, Scoped, car_of, money, paginate,
    place_ref, r, scoped, sig_hash,
};
use crate::records::{self, CostEntry};
use crate::{Engine, costs};
use base64::Engine as _;
use model::{Car, CarId, Charge, ChargeKind, ChargePoint, Drive, Source};
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChargePlace {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Position {
    pub lat: f64,
    pub lon: f64,
    pub accuracy_m: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
    /// `tariff`, `manual`, `free_supercharging`, `teslamate`, or `estimated` (as the other charges at the place cost:
    /// [`super::not_logged`]).
    pub source: String,
    /// A Supercharger invoice's cost with its tax (its PDF gave it): the part before tax and the tax (`amount` is
    /// their sum). Left out otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_tax: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax: Option<f64>,
    /// An invoice of Tesla's whose tax is not in `amount` (it is the charging history's figure, before tax): `no_pdf`
    /// (its PDF is not downloaded yet), `not_read` (not read yet) or `unreadable`. Left out otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_note: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PricePerKwh {
    pub value: f64,
    /// `billed` (a Supercharger invoice's rate: its charging billed by the kWh over those kWh; or the rate typed, over
    /// the kWh billed typed with it), `billed_with_tax`
    /// (that rate with the invoice's tax, where its PDF gave it, as the cost is), `billed_total` (an invoice's total
    /// over the kWh it billed: charging billed by the minute, or no rate given; or a typed cost's over the kWh billed
    /// typed with it), `grid` (over the grid energy) or
    /// `pack` (over the energy into the pack). All but `billed` and a price entered per kWh are worked out.
    pub basis: &'static str,
    /// The energy the cost is over for an average of several charges (kWh): the kWh billed, the grid's, or the pack's.
    #[serde(skip)]
    pub kwh: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ChargeFlags {
    pub in_progress: bool,
    pub gap_ms: u64,
    /// A charge under way that the history has no row of yet (its logs wait for the car's work): shown from the car's
    /// newest values in a list sorted by start, with no detail page, no cost and none of the figures the row
    /// will have.
    pub provisional: bool,
    /// An estimate: the battery rose while the car stood still and no input logged a charge ([`super::not_logged`]). Its
    /// start and end are the window it lies in.
    pub not_logged: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChargeView {
    pub id: String,
    pub car: CarRef,
    pub time_zone: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    /// Null only for a charge no input logged ([`ChargeFlags::not_logged`]).
    pub charging_ms: Option<u64>,
    /// How long the cable was in: null until the plug-in span is decoded (the charging time is no stand-in for it).
    pub plugged_ms: Option<u64>,
    /// `ac`, `dc` or null: as an input said, else as told from the rest of the charge ([`kind_of`]).
    pub kind: Option<&'static str>,
    /// Whether `kind` was told from the charge's power, place or phases because no input said it.
    pub kind_inferred: bool,
    /// Why, as a sentence to show with the kind (null unless `kind_inferred`).
    pub kind_note: Option<String>,
    /// The fast charger's type, brand, class and billed energy: null while nothing about the charger is decoded.
    pub fast_charger: Option<serde_json::Value>,
    /// The kind of charger: `supercharger`, `service_center`, `destination`, `home`, `work` or `other`, as set on the
    /// charge, else as told from its invoice, its place and its name ([`crate::charger_types::told`]); null while the
    /// history has no row of it yet.
    pub charger_type: Option<&'static str>,
    /// Whether an admin set `charger_type`.
    pub charger_type_set: bool,
    pub place: Option<ChargePlace>,
    pub address: Address,
    pub position: Option<Position>,
    pub odometer_km: Option<f64>,
    pub energy_added_kwh: Option<f64>,
    /// Why `energy_added_kwh` is null although the row has one (it cannot be the charge's: [`energy_added_of`]).
    pub energy_note: Option<String>,
    pub energy_grid_kwh: Option<f64>,
    /// Where `energy_grid_kwh` came from: `measured` (the car's grid energy: an AC charge's, or one of no stored kind),
    /// `imported` (a DC charge's, kept from an import: TeslaMate works it out from the car's own charger power, the
    /// power at the inlet, so it is not the fast charger's grid side), or `invoice` (the kWh its Supercharger invoices
    /// billed by the kWh, for a charge with none kept: [`grid_from_invoice`]), or `typed` (the kWh the charger billed,
    /// typed with its cost: [`grid_typed`]), or `estimated` (a TeslaFi fast charge's with none of these, worked out from
    /// the charging power the car reported: [`grid_estimated`]; or an imported charge's from its curve:
    /// [`charge_mend`]); null when it is null.
    pub energy_grid_source: Option<&'static str>,
    /// Why `energy_grid_kwh` is null although the row has one (an imported charge's that cannot be right by what went into
    /// the battery, with no better figure: [`charge_mend::mended`]), as a sentence to show with it; else null.
    pub energy_grid_note: Option<&'static str>,
    pub dc_inlet_kwh: Option<f64>,
    /// Grid energy less energy added, and their ratio: null unless both are known over the same span.
    pub losses_kwh: Option<f64>,
    pub efficiency_pct: Option<f64>,
    /// What `efficiency_pct` compares the energy added with: `car` (an AC charge's grid energy, measured by the car),
    /// `imported` (a DC charge's imported energy used, `energy_grid_source` `imported`) or `billed` (the kWh a fast
    /// charge's Supercharger invoices billed: [`grid_from_invoice`]) or `typed` (the kWh billed as typed with the cost:
    /// [`grid_typed`]) or `estimated` ([`grid_estimated`], or an AC charge one of whose energies was worked out:
    /// [`charge_mend`]) or `typical` (the car's usual one, where this charge's is not known); `too_short` without an
    /// efficiency, else null when there is none.
    pub efficiency_basis: Option<&'static str>,
    /// Why `efficiency_pct` and `losses_kwh` are null although both energies are known (they were measured over
    /// different parts of the charge, or a DC charge's two do not fit: [`dc_compared`]), as a sentence to show with
    /// them; else null.
    pub efficiency_note: Option<String>,
    pub cost: Option<Cost>,
    pub price_per_kwh: Option<PricePerKwh>,
    pub start_soc_pct: Option<f64>,
    pub end_soc_pct: Option<f64>,
    pub start_range_km: Option<f64>,
    pub end_range_km: Option<f64>,
    pub range_added_km: Option<f64>,
    pub range_per_hour_km: Option<f64>,
    pub power_max_kw: Option<f64>,
    /// Where `power_max_kw` came from: `reported`, or `estimated` (an imported charge that says 0 kW throughout: the most
    /// its volts times its amps were, so at the wall and not into the pack: [`charge_mend::top_worked`]); null when it is
    /// null.
    pub power_max_source: Option<&'static str>,
    pub power_avg_kw: Option<f64>,
    /// Why `power_avg_kw` is null although the energy added and the time are known ([`power_avg_of`]).
    pub power_avg_note: Option<String>,
    pub outside_avg_c: Option<f64>,
    pub battery_avg_c: Option<f64>,
    #[serde(flatten)]
    pub from: super::Sources,
    /// The values an import filled where the live row had none (field → the import): empty for a row's own values.
    pub value_sources: super::gapfill::ValueSources,
    pub has_gaps: bool,
    pub flags: ChargeFlags,
    /// Where `address.short` came from (not sent): how sure a name it is, for a label several charges share
    /// ([`charging_places`]).
    #[serde(skip)]
    pub(crate) name_from: NameFrom,
}

/// Where a charge view's `address.short` came from, least sure first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NameFrom {
    /// No name (the row shows its position).
    #[default]
    None,
    /// The town it is in ([`super::towns`]).
    Town,
    /// The address its source kept.
    Address,
    /// The Supercharger site its invoice names ([`Engine::invoice_site_of`]).
    Invoice,
}

pub(crate) struct Ctx {
    pub places: std::sync::Arc<crate::placing::Places>,
    pub live: Option<u64>,
    /// Names for charges at no saved place with no address of their own ([`name_unnamed`]).
    pub towns: super::towns::Towns,
    /// The kinds of charger set on the car's charges.
    pub chargers: crate::charger_types::Sets,
}

/// The charge still going: the newest CAN charge, when the car's newest snapshot says it is charging, that charge
/// is the one going on ([`super::now::row_under_way`]: the snapshot, or the second the newest values show it going on
/// from, is within the engine's `charge_gap_ms` after its end), and the snapshot is fresh (the data has not stopped: no upload for longer than
/// [`super::now::STALE_MS`] means the charge stopped where its data did, as `/cars` and `/gaps` say), and the
/// engine has not settled it (the car's data goes on past it).
pub(crate) fn ctx(e: &Engine, c: &Car) -> QResult<Ctx> {
    let now = crate::now_ms();
    let snap = e
        .db()
        .entry(c.id)?
        .and_then(|x| x.summary.now)
        .filter(|n| n.sample.charging == Some(true) && now.saturating_sub(n.at_ms) <= super::now::STALE_MS);
    let live = match snap {
        Some(n) => e
            .db()
            .list::<Charge>(c.id, &db::Query { source: Some(Source::Live), ..db::Query::default().limit(1) })?
            .items
            .into_iter()
            .next()
            .filter(|ch| {
                let activity = e.inner.live.activity(c.id, n.at_ms);
                super::now::row_under_way(
                    e,
                    ch.end_ms,
                    ch.inputs,
                    n.at_ms,
                    activity.as_ref(),
                    crate::live::Doing::Charging,
                )
            })
            .map(|ch| costs::ended(e, c.id, &ch).map(|done| (!done).then_some(ch.id)))
            .transpose()?
            .flatten(),
        None => None,
    };
    let chargers = crate::charger_types::sets(e.db(), c.id)?;
    Ok(Ctx { places: e.places(), live, towns: super::towns::Towns::new(e), chargers })
}

/// The cost a charge shows: kept (an imported one's own, or its place's price given since: [`crate::place_costs`]),
/// else from the place's price now (a logged charge).
pub(crate) fn cost_of(e: &Engine, c: &Car, ch: &Charge) -> QResult<Option<CostEntry>> {
    cost_live(e, c, ch, false)
}

/// [`cost_of`], for a charge known to be still going or not: one still going follows its place's price (only a typed
/// cost holds), whatever cost was kept for it before.
fn cost_live(e: &Engine, c: &Car, ch: &Charge, live: bool) -> QResult<Option<CostEntry>> {
    let kept = records::cost(e.db(), c.id, ch.id, ch.start_ms)?;
    let typed = kept.as_ref().is_some_and(|k| k.source == "manual");
    // a Supercharger invoice matched to it wins over every price; only a typed cost holds over it
    if !typed && let Some(inv) = e.invoice_cost(c.id, ch)? {
        return Ok(Some(inv));
    }
    // free Supercharging (the car's settings) wins over a place price, kept or not; only a typed cost holds, and an
    // import's own
    if !typed
        && !kept.as_ref().is_some_and(|k| costs::imports_own(ch, k))
        && let Some(free) = costs::free_now(e, ch, &c.time_zone)
    {
        return Ok(Some(free));
    }
    if let Some(k) = kept.filter(|k| !live || k.source == "manual") {
        // (a rate typed per kWh or per minute is over the charge as it is now, with the energy its page shows)
        return Ok(Some(costs::typed_now(k, ch, |grid| costs::typed_kwh(e, ch, grid, live))));
    }
    if ch.source == Source::Live {
        // an ended charge that had no cost when a place change was saved has none until the background run prices it
        if !live && costs::kept_none(e, c.id, ch.id)? {
            return Ok(None);
        }
        // (prices by the hour need the curve, as [`costs::settle`] prices it: without it all of the energy would be at
        // the rate it began in. One that can't be read is priced so)
        let places = e.places();
        let curve = if costs::by_the_hour(&places, ch) && costs::covered(&places, ch, &c.time_zone) {
            costs::curve_of(e, c.id, ch).unwrap_or_default()
        } else {
            Vec::new()
        };
        return Ok(costs::price_now(e, ch, &curve, &c.time_zone));
    }
    Ok(None)
}

pub(crate) fn view(e: &Engine, c: &Car, ch: &Charge, x: &Ctx) -> QResult<ChargeView> {
    let kept = cost_live(e, c, ch, x.live == Some(ch.id))?;
    read_view(e, c, ch, x, kept.as_ref())
}

/// [`view`] at the cost given: the energies put right where the row's own are not the charge's ([`charge_mend`]), then the
/// grid side and the efficiency.
fn read_view(e: &Engine, c: &Car, ch: &Charge, x: &Ctx, kept: Option<&CostEntry>) -> QResult<ChargeView> {
    // (one still going is shown as it comes in)
    let (ch, worked) = if x.live == Some(ch.id) {
        (std::borrow::Cow::Borrowed(ch), charge_mend::Worked::default())
    } else {
        charge_mend::mended(e, c.id, ch)?
    };
    let ch = ch.as_ref();
    let mut v = view_with(c, ch, x, kept);
    if worked.added {
        charge_mend::say_worked(&mut v);
    }
    if worked.grid {
        charge_mend::say_grid_worked(&mut v);
    }
    v.energy_grid_note = worked.grid_gone;
    if let Some(top) = charge_mend::top_worked(e, c.id, ch, kind_of(ch, &x.places).kind)? {
        v.power_max_kw = r(top, 1);
        v.power_max_source = top.map(|_| "estimated");
    }
    name_unnamed(e, c, ch, x, &mut v)?;
    charger_type(e, c.id, ch, x, &mut v)?;
    grid_side(e, c, ch, kept, &mut v)?;
    charge_mend::finish(e, c.id, ch, &mut v)?;
    // (a place's price over the grid energy worked out: its price per kWh is over that one too)
    let over_grid = kept.filter(|k| k.source == "tariff" && k.energy_basis.as_deref() == Some("grid"));
    if v.energy_grid_source == Some("estimated")
        && let (Some(k), Some(kwh)) = (over_grid, v.energy_grid_kwh.filter(|g| *g > 0.0))
    {
        let value = (k.amount / kwh * 10_000.0).round() / 10_000.0;
        v.price_per_kwh = Some(PricePerKwh { value, basis: "grid", kwh: Some(kwh) });
    }
    Ok(v)
}

/// Says what kind of charger a charge was at (its place and name are in the view already).
fn charger_type(e: &Engine, car: CarId, ch: &Charge, x: &Ctx, v: &mut ChargeView) -> QResult<()> {
    let set = x.chargers.of(ch);
    v.charger_type_set = set.is_some();
    v.charger_type = match set {
        Some(k) => Some(k),
        None => {
            let names = [v.place.as_ref().map(|p| p.name.as_str()), v.address.short.as_deref()];
            let ac = v.kind == Some("ac");
            let invoiced = !e.invoice_sessions_of(car, ch.id)?.is_empty();
            Some(crate::charger_types::told(invoiced, ac, v.place.as_ref().map(|p| p.kind), names))
        }
    };
    Ok(())
}

/// Gives a charge whose grid side the car did not measure the best figure there is: the kWh billed as typed with its
/// cost ([`grid_typed`]), the kWh its invoices billed ([`grid_from_invoice`]), an import's energy used (there
/// already), else a TeslaFi fast charge's worked out from the charging power it reported ([`grid_estimated`]).
fn grid_side(e: &Engine, c: &Car, ch: &Charge, kept: Option<&CostEntry>, v: &mut ChargeView) -> QResult<()> {
    if !grid_typed(kept, v) {
        grid_from_invoice(e, c, ch, v)?;
        grid_estimated(e, c.id, ch, v)?;
    }
    Ok(())
}

/// Puts `kwh` on a charge as its grid energy with the efficiency over it, in place of what it said of another figure.
fn put_grid(v: &mut ChargeView, kwh: f64, source: &'static str, basis: &'static str) {
    v.energy_grid_kwh = r(Some(kwh), 3);
    v.energy_grid_source = Some(source);
    v.energy_grid_note = None;
    (v.losses_kwh, v.efficiency_pct, v.efficiency_basis, v.efficiency_note) = (None, None, None, None);
    billed_efficiency(v, basis);
}

/// The day stamps of the car's charge curves, read once while its imported data stays the same ([`grid_estimated`]).
type StampsKept = std::sync::Mutex<CurveStamps>;

/// The name a TeslaFi fast charge's energy worked out from its charging power is kept under, in memory and in the
/// key/value store (as a DC session's points: [`dc_points`]).
const DC_POWER: &str = "dc-power-energy";

/// What [`power_kwh`] worked out, as kept (`None`: nothing to go by).
#[derive(serde::Serialize, serde::Deserialize)]
struct KeptPower(#[serde(with = "super::dayparts::exact_opt")] Option<f64>);

/// Gives a TeslaFi fast charge with no other figure (a free charger sends no invoice) the energy at the car's inlet,
/// worked out from the charging power the car reported each minute ([`power_kwh`]), labelled `estimated`: the way
/// TeslaMate works out the energy used it keeps (`imported`). Not the charger's grid side, and only where it fits the
/// energy added, which the car counts by itself ([`dc_compared`]). Never for a charge logged here: its energy added
/// can be the same power added up, which would say 100 %. Worked out when read, so charges already kept have it.
fn grid_estimated(e: &Engine, car: CarId, ch: &Charge, v: &mut ChargeView) -> QResult<()> {
    let fast = v.kind == Some(kind_word(ChargeKind::Dc));
    if ch.source != Source::Teslafi || !fast || v.energy_grid_kwh.is_some() || v.flags.in_progress {
        return Ok(());
    }
    let stamps =
        e.memo(car, "dc-power-stamps", crate::memo::On::Imported, 0, || Ok::<_, QueryError>(StampsKept::default()))?;
    let stamp = stamps.lock().unwrap_or_else(std::sync::PoisonError::into_inner).of(e, car, ch)?;
    let key = super::dayparts::key_of(&[&ch.source, &ch.id]);
    let kwh = if let Some(k) = e.grouped::<Option<f64>>(car, DC_POWER, key, stamp) {
        *k
    } else {
        let kv_key = format!("car/{car}/{DC_POWER}/{key}");
        let k = if let Some(KeptPower(k)) = super::dayparts::read_kept(e, &kv_key, stamp) {
            k
        } else {
            // (points that can't be read give no estimate, never an error for the whole list; tried again next time)
            let Ok(points) = costs::curve_of(e, car, ch) else { return Ok(()) };
            let k = power_kwh(&points, ch.end_ms.saturating_sub(ch.start_ms));
            super::dayparts::write_kept(e, &kv_key, stamp, &KeptPower(k));
            k
        };
        e.keep_grouped(car, DC_POWER, key, stamp, Arc::new(k), std::mem::size_of::<Option<f64>>() + 64);
        k
    };
    if let Some(kwh) = kwh
        && dc_compared(Some(ChargeKind::Dc), v.energy_added_kwh, Some(kwh), true).is_some()
    {
        put_grid(v, kwh, "estimated", "estimated");
    }
    Ok(())
}

/// Two power readings further apart than this (ms) say nothing of the time between them.
const POWER_GAP_MS: u64 = 3 * 60_000;
/// A charge shorter than this (ms) has too few readings a minute apart (in whole kW) to add up.
const POWER_MIN_MS: u64 = 10 * 60_000;

/// The energy (kWh) the power readings of a charge of `ms` add up to; `None` for a short one, or where they leave out
/// more than a tenth of its time.
fn power_kwh(points: &[model::ChargePoint], ms: u64) -> Option<f64> {
    let read: Vec<(u64, f64)> =
        points.iter().filter_map(|p| Some((p.t_ms, p.power_kw.filter(|k| k.is_finite() && *k >= 0.0)?))).collect();
    let (mut kwh, mut covered) = (0.0, 0);
    for w in read.windows(2) {
        let [(a, x), (b, y)] = w else { continue };
        let dt = b.saturating_sub(*a);
        if dt <= POWER_GAP_MS {
            kwh += (x + y) / 2.0 * dt as f64 / 3_600_000.0;
            covered += dt;
        }
    }
    (ms >= POWER_MIN_MS && covered.saturating_mul(10) >= ms.saturating_mul(9) && kwh > 0.0).then_some(kwh)
}

/// Gives a charge the kWh its charger billed, typed with its cost ([`costs::set_manual_billed`]), as its grid energy,
/// labelled `typed`, and the efficiency over them. They go over an import's energy used (the car's inlet reading, not
/// the charger's side) and an invoice's kWh, never over a measured one. Answers whether it did.
fn grid_typed(kept: Option<&CostEntry>, v: &mut ChargeView) -> bool {
    let Some(kwh) = kept.filter(|k| k.source == "manual").and_then(|k| k.billed).map(|b| b.kwh) else { return false };
    if v.energy_grid_source == Some("measured") || v.flags.in_progress {
        return false;
    }
    put_grid(v, kwh, "typed", "typed");
    true
}

/// Gives a finished charge whose grid energy was not measured (a Supercharger's grid side is out of sight) the kWh
/// its matched invoices billed by the kWh ([`Engine::invoice_grid_kwh`]), labelled `invoice`. Worked out when read,
/// never stored, so every charge already kept gets it once the update is in; a measured value is never replaced (an
/// import's energy used on a DC charge is, so the charges with an invoice all read alike: it is the car's own inlet
/// reading, not the charger's side; only where the billed kWh do not fit the energy added and it does, it stays), and
/// an AC charge's efficiency and losses and a typed cost's grid basis stay on the measured value alone (a DC
/// charge's efficiency is over the billed kWh, labelled `billed`: [`billed_efficiency`]).
fn grid_from_invoice(e: &Engine, c: &Car, ch: &Charge, v: &mut ChargeView) -> QResult<()> {
    // (what an import's was put right to is no more than the car's inlet reading either)
    let worked = v.energy_grid_source == Some("estimated") && v.kind != Some(kind_word(ChargeKind::Ac));
    let imported = v.energy_grid_source == Some("imported") || worked;
    if (imported || ch.energy_used_kwh.is_none() && v.energy_grid_kwh.is_none())
        && !v.flags.in_progress
        && let Some(kwh) = e.invoice_grid_kwh(c.id, ch)?
        && (v.efficiency_pct.is_none()
            || dc_compared(Some(ChargeKind::Dc), v.energy_added_kwh, Some(kwh), true).is_some())
    {
        put_grid(v, kwh, "invoice", "billed");
    }
    Ok(())
}

/// A charge's efficiency over the kWh billed, labelled `basis`: `billed` by its invoices ([`grid_from_invoice`]), or
/// `typed` with its cost ([`grid_typed`], AC where the car measured no grid energy too). The energy
/// added over the billed kWh when the two fit ([`dc_compared`]), else a note saying they do not. Worked out when
/// read, so every DC charge already kept with a matched invoice gets it once the update is in.
///
/// Whatever kind the charge is listed as: the invoices are matched only to a DC charge or to one no input said the
/// kind of that lies inside a Supercharger session (`could_be` in [`crate::invoices`]), which the match shows was a
/// fast charge; so a charge with billed kWh always has its billed efficiency (or the note why not), never billed kWh
/// beside an efficiency said to be unknown for want of a grid reading.
fn billed_efficiency(v: &mut ChargeView, basis: &'static str) {
    if v.efficiency_pct.is_some() {
        return;
    }
    let (added, grid) = (v.energy_added_kwh, v.energy_grid_kwh);
    match dc_compared(Some(ChargeKind::Dc), added, grid, true) {
        Some((a, g)) => {
            v.losses_kwh = r(Some(g - a), 3);
            v.efficiency_pct = r(Some(a / g * 100.0), 1);
            v.efficiency_basis = Some(basis);
        }
        None if v.efficiency_note.is_none() => {
            v.efficiency_note = dc_misfit(Some(ChargeKind::Dc), added, grid, true).map(dc_misfit_note);
        }
        None => {}
    }
}

/// The lowest and highest share of a DC charge's grid energy (measured at the fast charger, or billed) that may have
/// gone into the pack and be shown as its efficiency: more than all of it, or under half, is two values that do not
/// belong to the same charge (or a grid figure of more than this charge), never a fast charge's real losses.
pub(crate) const DC_EFF_MIN: f64 = 0.5;
pub(crate) const DC_EFF_MAX: f64 = 1.0;

/// A DC charge's energy added and grid energy `(added, grid)` where the two may be compared: both known, above zero
/// and measured over the same span (`spans_ok`: [`Charge::energies_comparable`]), and their ratio between
/// [`DC_EFF_MIN`] and [`DC_EFF_MAX`]. Kept apart from [`compared_energies`] (AC only), so the AC totals never mix in
/// a figure measured at a fast charger or billed.
pub(crate) fn dc_compared(
    kind: Option<ChargeKind>,
    added: Option<f64>,
    grid: Option<f64>,
    spans_ok: bool,
) -> Option<(f64, f64)> {
    let (a, g) = dc_pair(kind, added, grid, spans_ok)?;
    (DC_EFF_MIN..=DC_EFF_MAX).contains(&(a / g)).then_some((a, g))
}

/// Both of a DC charge's energies: known, finite, above zero and over the same span (whatever their ratio).
fn dc_pair(kind: Option<ChargeKind>, added: Option<f64>, grid: Option<f64>, spans_ok: bool) -> Option<(f64, f64)> {
    let (a, g) = (added?, grid?);
    (kind == Some(ChargeKind::Dc) && spans_ok && a.is_finite() && g.is_finite() && a > 0.0 && g > 0.0).then_some((a, g))
}

/// The ratio of a DC charge's two energies when both are known but do not fit ([`dc_compared`]); else `None`.
fn dc_misfit(kind: Option<ChargeKind>, added: Option<f64>, grid: Option<f64>, spans_ok: bool) -> Option<f64> {
    let (a, g) = dc_pair(kind, added, grid, spans_ok)?;
    let ratio = a / g;
    (!(DC_EFF_MIN..=DC_EFF_MAX).contains(&ratio)).then_some(ratio)
}

/// Why a DC charge whose two energies do not fit shows no efficiency ([`ChargeView::efficiency_note`]).
fn dc_misfit_note(ratio: f64) -> String {
    format!("Energy added and from grid do not fit ({:.0}%), so no efficiency is shown.", ratio * 100.0)
}

/// What a charge at no saved place and with no address of its own (TeslaFi's and the live charges keep none) is
/// called: the Supercharger its invoice names ([`Engine::invoice_site_of`]), else the town it is in
/// ([`super::towns`]); `None` when neither is known. Worked out when read, never stored, so every charge already
/// kept is named once the update is in, and a stored address or a saved place always wins.
pub(crate) fn fallback_name(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    towns: &super::towns::Towns,
) -> QResult<Option<String>> {
    Ok(fallback_named(e, car, ch, towns)?.map(|(name, _)| name))
}

/// [`fallback_name`] and where it came from.
fn fallback_named(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    towns: &super::towns::Towns,
) -> QResult<Option<(String, NameFrom)>> {
    if let Some(site) = e.invoice_site_of(car, ch.id)? {
        return Ok(Some((site, NameFrom::Invoice)));
    }
    Ok(ch.position.as_ref().and_then(|p| towns.line_at(p.lat, p.lon)).map(|t| (t, NameFrom::Town)))
}

/// Gives a charge view with no place and no address the name [`fallback_name`] finds.
pub(crate) fn name_unnamed(e: &Engine, c: &Car, ch: &Charge, x: &Ctx, v: &mut ChargeView) -> QResult<()> {
    if v.place.is_none()
        && v.address.short.is_none()
        && let Some((name, from)) = fallback_named(e, c.id, ch, &x.towns)?
    {
        v.address.short = Some(name);
        v.name_from = from;
    }
    Ok(())
}

/// [`view`] with the values the chosen import fills where the live row has none ([`super::gapfill`]), named in
/// `value_sources` and `sources`. The cost stays the row's own (worked out from the charge as stored).
pub(crate) fn view_filled(
    e: &Engine,
    c: &Car,
    ch: &Charge,
    x: &Ctx,
    fill: &super::gapfill::Gaps,
) -> QResult<ChargeView> {
    let kept = cost_live(e, c, ch, x.live == Some(ch.id))?;
    filled_with(e, c, ch, x, kept.as_ref(), fill)
}

/// A live charge as the imports filled it, and which values they gave ([`super::gapfill::Gaps::charge`]).
pub(crate) type FilledCharge = Arc<(Charge, super::gapfill::Filled)>;

/// Live charges as the imports filled them (by a key of the charge as stored), kept in memory while the car's imported
/// data and what the filling rests on ([`super::gapfill::Gaps::key`]) stay the same: filling reads a day or two of
/// import samples per charge, and every list and report goes through every charge.
type FillKept = std::sync::Mutex<std::collections::HashMap<u64, FilledCharge>>;

/// Charges kept filled in memory per car at most; past it they are all made again.
const FILL_KEPT: usize = 20_000;

/// Where filled charges are kept across restarts: `car/{car}/charge/{id}` → [`FillDone`].
const FILL_NS: &str = "charge-fill";

/// How charges are filled, in [`FillDone::stamp`]: a change to the filling rules ([`timeline::gapfill`]) moves it
/// on, and every kept fill is made again.
const FILL_VERSION: u32 = 3;

/// The one before: it filled from an import's readings that can't be right too. A page is given its fills until the
/// background made them all again ([`super::dayparts::made_again`]), but none with a value no car can have.
const FILL_BEFORE: u32 = 2;

/// The API words a filled charge value can have ([`super::gapfill::Filled`]): a kept fill naming another is made
/// again.
const FILL_WORDS: &[&str] = &[
    "position",
    "odometer_km",
    "start_soc_pct",
    "end_soc_pct",
    "start_range_km",
    "end_range_km",
    "outside_avg_c",
    "battery_avg_c",
];

/// A charge's fill kept across restarts, with a stamp of everything it was made from: the charge as stored, the
/// rules, which import shows where and whether filling is on, and the files of each import day it read.
#[derive(serde::Serialize, serde::Deserialize)]
struct FillDone {
    stamp: String,
    charge: Charge,
    filled: Vec<(String, model::ImportSite)>,
}

/// A charge with the values the chosen import fills, and which they are: kept in memory, else across restarts while
/// what it was made from stays the same ([`FillDone`]), else filled (and kept). An import's day that is damaged fills
/// nothing, the others what they have, and that is not kept.
pub(crate) fn filled_charge(e: &Engine, car: CarId, ch: &Charge, fill: &super::gapfill::Gaps) -> QResult<FilledCharge> {
    // (only live charges are ever filled)
    if ch.source != Source::Live || !fill.is_on() {
        return fill_one(ch, fill);
    }
    let kept = fill_kept(e, car, fill)?;
    let key = crate::memo::key(ch);
    if let Some(v) = lock_kept(&kept).get(&key) {
        return Ok(v.clone());
    }
    let v = match fill_done(e, car, ch, fill)? {
        (Some((v, true)), _) => v,
        // (an earlier version's: not kept in memory, where it would outlive the one made again)
        (Some((v, false)), _) => return Ok(v),
        (None, stamp) => match make_fill(e, car, ch, fill, stamp)? {
            (v, true) => v,
            (v, false) => return Ok(v),
        },
    };
    keep_fill(&kept, key, v.clone());
    Ok(v)
}

fn fill_kept(e: &Engine, car: CarId, fill: &super::gapfill::Gaps) -> QResult<Arc<FillKept>> {
    e.memo(car, "charges-filled", crate::memo::On::Imported, fill.key(), || Ok::<_, QueryError>(FillKept::default()))
}

fn lock_kept(kept: &FillKept) -> std::sync::MutexGuard<'_, std::collections::HashMap<u64, FilledCharge>> {
    kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn keep_fill(kept: &FillKept, key: u64, v: FilledCharge) {
    let mut m = lock_kept(kept);
    if m.len() >= FILL_KEPT {
        m.clear();
    }
    m.insert(key, v);
}

/// A charge's fill kept across restarts, if what it was made from is the same, with whether this version made it (else
/// the one before did, [`FILL_BEFORE`]); and the stamp of that.
fn fill_done(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    fill: &super::gapfill::Gaps,
) -> QResult<(Option<(FilledCharge, bool)>, String)> {
    let stamp = fill_stamp(e, car, ch, fill, FILL_VERSION)?;
    // (one that cannot be read is made again)
    let done = records::kept::<FillDone>(e.db(), FILL_NS, &fill_db_key(car, ch)).ok().flatten();
    let now = done.as_ref().is_some_and(|d| d.stamp == stamp);
    let done = match done {
        Some(d) if now => Some(d),
        Some(d) if !super::workers::is_background() && !super::dayparts::made_again(e, car) => {
            (d.stamp == fill_stamp(e, car, ch, fill, FILL_BEFORE)?).then_some(d)
        }
        _ => None,
    };
    let done = done.filter(|d| super::possible::row(d.charge.clone()) == d.charge).and_then(|d| {
        let words: Option<Vec<_>> = d
            .filled
            .iter()
            .map(|(w, site)| FILL_WORDS.iter().find(|k| **k == w.as_str()).map(|k| (*k, *site)))
            .collect();
        Some((Arc::new((d.charge, super::gapfill::Filled(words?))), now))
    });
    Ok((done, stamp))
}

fn fill_db_key(car: CarId, ch: &Charge) -> String {
    format!("car/{car}/charge/{}", ch.id)
}

/// Fills a charge and keeps the fill across restarts under `stamp`, and whether it is whole: one made past a damaged
/// import day is not, and is kept nowhere.
fn make_fill(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    fill: &super::gapfill::Gaps,
    stamp: String,
) -> QResult<(FilledCharge, bool)> {
    let met = e.db().damage_met(car);
    let v = fill_one(ch, fill)?;
    if e.db().damage_met(car) != met {
        return Ok((v, false));
    }
    let filled = v.1.0.iter().map(|(w, site)| ((*w).to_string(), *site)).collect();
    // (a fill that cannot be kept, as on a full disk, is made again next time)
    let _ = records::put(e.db(), FILL_NS, &fill_db_key(car, ch), &FillDone { stamp, charge: v.0.clone(), filled });
    Ok((v, true))
}

/// Makes ready the fills of the live charges of `car` starting in `[a, b)` that are not kept in memory: those kept
/// across restarts are taken, the rest are filled a few stretches at a time (each with its own days of
/// import samples, a stretch of neighbouring charges each), so that the pass over the rows that follows finds them
/// all kept.
pub(crate) fn prefill(e: &Engine, car: CarId, a: u64, b: u64, fill: &super::gapfill::Gaps) -> QResult<()> {
    if !fill.is_on() || a >= b {
        return Ok(());
    }
    let kept = fill_kept(e, car, fill)?;
    let mut todo: Vec<(u64, Charge, String)> = Vec::new();
    let mut q = db::Query::between(a, b).limit(db::MAX_PAGE).oldest_first();
    q.source = Some(Source::Live);
    loop {
        let page = e.db().list::<Charge>(car, &q)?;
        // (as [`each`] gives them: what was filled of a row is found by the row)
        for ch in page.items.into_iter().map(|ch| e.row_read(ch)) {
            if ch.source != Source::Live || ch.start_ms < a || ch.start_ms >= b {
                continue;
            }
            let key = crate::memo::key(&ch);
            if lock_kept(&kept).contains_key(&key) {
                continue;
            }
            match fill_done(e, car, &ch, fill)? {
                (Some((v, true)), _) => keep_fill(&kept, key, v),
                // (an earlier version's: read as its row comes)
                (Some(_), _) => {}
                (None, stamp) => todo.push((key, ch, stamp)),
            }
        }
        match page.next {
            Some(c) => q.after = Some(c),
            None => break,
        }
    }
    let as_asked = fill.key();
    super::parked::spread(&todo, |part| {
        let fill = super::gapfill::Gaps::new(e, car, None)?;
        // (the filling switched, or another import chosen, since the stamps were taken: nothing is made of that under
        // them; the pass over the rows makes each with the choice it began with)
        if fill.key() != as_asked {
            return Ok(Vec::<()>::new());
        }
        for (key, ch, stamp) in part {
            // (one charge at a time: a cancelled query, or the engine stopping, ends here)
            super::decoding::go_on()?;
            // (one made past a damaged import day is made again as its row comes, [`filled_charge`])
            if let (v, true) = make_fill(e, car, ch, &fill, stamp.clone())? {
                keep_fill(&kept, *key, v);
            }
        }
        Ok(Vec::<()>::new())
    })?;
    Ok(())
}

/// Makes the fills of the car's live charges again where the version before kept them (in the background:
/// [`crate::warm`]). Whether it has any.
pub(crate) fn make_fills_again(e: &Engine, car: CarId) -> QResult<bool> {
    let fill = super::gapfill::Gaps::new(e, car, None)?;
    if !fill.is_on() {
        return Ok(false);
    }
    prefill(e, car, 0, u64::MAX, &fill)?;
    let mut q = db::Query::between(0, u64::MAX).limit(1);
    q.source = Some(Source::Live);
    Ok(!e.db().list::<Charge>(car, &q)?.items.is_empty())
}

fn fill_one(ch: &Charge, fill: &super::gapfill::Gaps) -> QResult<FilledCharge> {
    let mut filled = ch.clone();
    let got = fill.charge(&mut filled)?;
    Ok(Arc::new((filled, got)))
}

/// The stamp of a charge's fill ([`FillDone`]): the import days it may read are those around the charge, by the
/// fuse margin ([`super::gapfill::Gaps::charge`]), and those its samples there are judged by
/// ([`crate::guarding::AROUND_MS`]). (The version before, [`FILL_BEFORE`], went by the first alone and their sizes.)
fn fill_stamp(e: &Engine, car: CarId, ch: &Charge, fill: &super::gapfill::Gaps, version: u32) -> QResult<String> {
    use sha2::{Digest, Sha256};
    const DAY: u64 = 86_400_000;
    let before = version == FILL_BEFORE;
    let (name, around) =
        if before { ("import-day-sizes", 0) } else { ("import-day-stamps", crate::guarding::AROUND_MS) };
    let days = e.memo(car, name, crate::memo::On::Imported, 0, || {
        let mut out = Vec::new();
        for site in model::ImportSite::ALL {
            let stream = model::Stream::of_site(site);
            let d: BTreeMap<u64, u64> = if before {
                let days = e.db().days_past_damage::<model::Sample>(car, stream)?;
                days.into_iter().map(|d| (d.start_ms, d.bytes)).collect()
            } else {
                e.db().day_stamps_past_damage::<model::Sample>(car, stream)?.into_iter().collect()
            };
            out.push((site, d));
        }
        Ok::<_, QueryError>(out)
    })?;
    let p = &e.inner.opts.fuse;
    let m = p.margin_ms().saturating_add(around);
    let (a, b) = (ch.start_ms.saturating_sub(m), ch.end_ms.saturating_add(m + 1));
    let read: Vec<(model::ImportSite, Vec<(u64, u64)>)> =
        days.iter().map(|(site, d)| (*site, d.range(a / DAY * DAY..b).map(|(s, n)| (*s, *n)).collect())).collect();
    let mut h = Sha256::new();
    h.update(version.to_be_bytes());
    h.update(fill.key_over(a, b).to_be_bytes());
    h.update(serde_json::to_vec(&(ch, p, &read)).unwrap_or_default());
    Ok(h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect())
}

fn filled_with(
    e: &Engine,
    c: &Car,
    ch: &Charge,
    x: &Ctx,
    kept: Option<&CostEntry>,
    fill: &super::gapfill::Gaps,
) -> QResult<ChargeView> {
    let f = filled_charge(e, c.id, ch, fill)?;
    let (filled, got) = (&f.0, &f.1);
    let mut v = read_view(e, c, filled, x, kept)?;
    if !got.is_empty() {
        v.value_sources = got.value_sources();
        v.from = got.sources(&v.from);
    }
    Ok(v)
}

/// A charge's energy added and grid energy `(added, grid)` where the two may be compared (its efficiency and losses,
/// and the totals of charging efficiency over many charges): every page that shows an efficiency asks this, so a
/// charge is in all of them or in none. Only an AC charge (a DC charger's grid side is out of sight, and an unknown
/// kind may be DC), both energies known and above zero, and no more into the pack than came from the grid: more is two
/// energies that were not measured over the same span by the same input (or one in the wrong unit), never a real
/// charge, so it is left out rather than counted as an efficiency over 100 %. Nor a charge whose two energies cover
/// different spans of it ([`Charge::energy_spans`]: its `efficiency_note` says why).
///
/// The kind is the stored one, else the one its phases, charger voltage, power and length tell ([`inferred_kind`] with no place): never AC
/// where [`kind_of`] is not (a saved place only adds AC at home or work and DC at a charger, never undoes it).
pub(crate) fn compared_energies(ch: &Charge) -> Option<(f64, f64)> {
    if !is_ac(ch) || !ch.energies_comparable() {
        return None;
    }
    let (added, grid) = (ch.energy_added_kwh?, ch.energy_used_kwh?);
    (added.is_finite() && grid.is_finite() && added > 0.0 && grid > 0.0 && added <= grid).then_some((added, grid))
}

/// Whether a charge was on AC, as far as it says itself (no place asked).
pub(crate) fn is_ac(ch: &Charge) -> bool {
    ch.kind.or_else(|| inferred_kind(ch, None).map(|(k, _)| k)) == Some(ChargeKind::Ac)
}

/// A charge's kind as shown and counted: the one an input said, else the one its power, place and length tell
/// ([`model::charge_kind`]), with why. Worked out when read, so rows stored before (and imports that never said it)
/// are told too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KindOf {
    pub kind: Option<ChargeKind>,
    /// Set when `kind` was inferred.
    pub why: Option<model::charge_kind::KindWhy>,
}

/// The kind of `ch` ([`KindOf`]); `places` for the kind of saved place it was at.
pub(crate) fn kind_of(ch: &Charge, places: &crate::placing::Places) -> KindOf {
    if let Some(k) = ch.kind {
        return KindOf { kind: Some(k), why: None };
    }
    let place = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.kind);
    match inferred_kind(ch, place) {
        Some((k, why)) => KindOf { kind: Some(k), why: Some(why) },
        None => KindOf { kind: None, why: None },
    }
}

/// The kind `ch`'s phases, charger voltage, power and length (and the kind of saved place it was at) tell, whatever
/// its stored one.
fn inferred_kind(ch: &Charge, place: Option<model::PlaceKind>) -> Option<(ChargeKind, model::charge_kind::KindWhy)> {
    let mut hints = ch.kind_hints(place);
    hints.power_kw = hints.power_kw.or_else(|| power_avg_of(ch).0);
    model::charge_kind::infer_charge_kind(&hints)
}

/// What a charge whose % did not move (by less than 1) may add (kWh): heating, a % shown rounded, a short top-up
/// whose samples hold one % throughout...
const KWH_FLAT_SOC: f64 = 5.0;
/// ... and per % it did move (the most a % can take, with room for the largest packs and their losses).
const KWH_PER_PCT_MAX: f64 = 1.5;
/// Over this average power (kW) the energy cannot have come in the charge's time: no car charges faster.
pub(crate) const POWER_PHYSICAL_KW: f64 = 350.0;
/// A charge shorter than this (ms) whose % did not move has no average power worth showing.
const SHORT_FLAT_MS: u64 = 10 * 60_000;

/// The energy a charge added as shown and totalled, or `None` with why when the row's own cannot be the charge's:
/// far more than its % change can take, at a power no onboard heater explains (a stale `charge_energy_added`
/// counter: the charge before's energy again on a brief "Charging" flicker), or faster than any car charges.
pub(crate) fn energy_added_of(ch: &Charge) -> (Option<f64>, Option<&'static str>) {
    let Some(added) = ch.energy_added_kwh.filter(|a| a.is_finite()) else { return (None, None) };
    let hours = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 3_600_000.0;
    // (only a % that did not move: a % change that is off itself, as an import's, is no proof against the energy)
    let soc_up = ch.end_soc.zip(ch.start_soc).map(|(b, a)| (b - a).max(0.0)).filter(|up| *up < 1.0);
    let flat_but_much = soc_up.is_some_and(|up| added > KWH_FLAT_SOC + KWH_PER_PCT_MAX * up)
        && (hours <= 0.0 || added / hours > model::charge_kind::AC_MAX_KW / 2.0);
    if flat_but_much {
        return (
            None,
            Some(
                "The row's energy added is far more than its battery % change can take in its time (most likely a \
                 counter still holding the charge before's energy), so it is not shown or counted.",
            ),
        );
    }
    if hours > 0.0 && added / hours > POWER_PHYSICAL_KW {
        return (
            None,
            Some("The row's energy added would mean charging faster than any car can, so it is not shown or counted."),
        );
    }
    (Some(added), None)
}

/// A charge's average power over its charging time, or `None` with why when it would be absurd: more than the
/// charge's own top power by far (or than any car charges at), or a charge under 10 min that moved no %.
pub(crate) fn power_avg_of(ch: &Charge) -> (Option<f64>, Option<&'static str>) {
    let ms = ch.end_ms.saturating_sub(ch.start_ms);
    let hours = ms as f64 / 3_600_000.0;
    let Some(added) = energy_added_of(ch).0 else { return (None, None) };
    if hours <= 0.001 {
        return (None, None);
    }
    let avg = added / hours;
    let flat = ch.end_soc.zip(ch.start_soc).is_some_and(|(b, a)| (b - a).abs() < 0.5);
    if ms < SHORT_FLAT_MS && flat {
        return (None, Some("Too short, with no % change, for an average power."));
    }
    // (the top power is a reading now and then: the average may pass it a little, never by far)
    let over_top = ch.power_max_kw.filter(|m| *m > 0.0).is_some_and(|m| avg > m * 1.5 + 1.0);
    if over_top || avg > POWER_PHYSICAL_KW {
        return (None, Some("The energy added over the charging time is more than the charge's power allows."));
    }
    (Some(avg), None)
}

/// The energy a charge added as its page shows it: the row's own, else worked out ([`charge_mend::mended`]).
pub fn energy_into_pack(e: &Engine, ch: &Charge) -> Option<f64> {
    let m = charge_mend::mended(e, ch.car, ch).map_or_else(|_| ch.clone(), |m| m.0.into_owned());
    energy_added_of(&m).0
}

/// The energy a finished charge took from the grid, put right where the row's own is not the charge's
/// ([`charge_mend::mended`]).
pub fn energy_from_grid(e: &Engine, ch: &Charge) -> Option<f64> {
    charge_mend::mended(e, ch.car, ch).map_or(ch.energy_used_kwh, |m| m.0.energy_used_kwh)
}

/// A finished charge as stored but for its energies, which are those its page shows ([`charge_mend::mended`],
/// [`energy_added_of`]). And whether they tell of the pack's capacity: not where an import missed most of the energy
/// added, and what stands for it is only the car's own figure per km over again.
pub(crate) fn with_own_energies(e: &Engine, ch: &Charge) -> QResult<(Charge, bool)> {
    let (own, worked) = charge_mend::mended(e, ch.car, ch)?;
    let mut m = own.into_owned();
    m.energy_added_kwh = energy_added_of(&m).0;
    Ok((m, !worked.added_missed))
}

/// A finished charge as its `charge_ended` event tells it (MQTT's and the events list's): with the energies
/// ([`with_own_energies`], and the grid's its volts times amps give: [`charge_mend::page_grid`]), the kind
/// ([`kind_of`]) and the top power its page shows. Never for one still going, which is told as it comes in.
pub(crate) fn as_ended(e: &Engine, ch: &Charge, x: &Ctx) -> QResult<Charge> {
    let (own, worked) = charge_mend::mended(e, ch.car, ch)?;
    let line = if worked.grid || worked.grid_gone.is_some() { None } else { charge_mend::page_grid(e, ch.car, &own)? };
    let mut m = own.into_owned();
    m.energy_added_kwh = energy_added_of(&m).0;
    m.energy_used_kwh = line.or(m.energy_used_kwh);
    m.kind = kind_of(&m, &x.places).kind;
    if let Some(top) = charge_mend::top_worked(e, m.car, &m, m.kind)? {
        m.power_max_kw = top;
    }
    Ok(m)
}

/// A charge as its `charge_started` event tells it: an import's row, whole when it comes, with the figures its page
/// shows ([`as_ended`]); any other as it is.
pub(crate) fn as_started(e: &Engine, ch: &Charge, x: &Ctx) -> QResult<Charge> {
    if ch.source.is_imported() { as_ended(e, ch, x) } else { Ok(ch.clone()) }
}

pub(crate) fn view_with(c: &Car, ch: &Charge, x: &Ctx, kept: Option<&CostEntry>) -> ChargeView {
    let live = x.live == Some(ch.id);
    let ms = ch.end_ms.saturating_sub(ch.start_ms);
    let place = ch.position.as_ref().and_then(|p| x.places.place_at(p.lat, p.lon));
    // an imported charge's TeslaMate cost is kept (as an entry) only in the currency the import was started with:
    // without one, its amount alone could not be told apart from another currency's, so it shows none of its own
    let tax = kept.and_then(|k| k.billed).and_then(|b| b.tax);
    let cost = kept.map(|k| Cost {
        amount: k.amount,
        currency: k.currency.clone(),
        source: k.source.clone(),
        before_tax: tax.map(|t| t.before_tax),
        tax: tax.map(|t| t.tax),
        tax_note: k.billed.and_then(|b| b.tax_unread).map(crate::records::TaxUnread::word),
    });
    let grid = ch.energy_used_kwh;
    let (added, energy_note) = energy_added_of(ch);
    let (power_avg, power_avg_note) = power_avg_of(ch);
    let kind = kind_of(ch, &x.places);
    let price_per_kwh = cost.as_ref().and_then(|cst| {
        // an invoice's: the rate its charging was billed at, else its total over the kWh it billed
        if let Some(b) = kept.and_then(|k| k.billed).filter(|b| b.kwh > 0.0) {
            let (value, basis) = match b.rate {
                Some(rate) if b.with_tax => (rate, "billed_with_tax"),
                Some(rate) => (rate, "billed"),
                None => (cst.amount / b.kwh, "billed_total"),
            };
            // (a rate typed comes back as it was typed)
            let typed = b.rate.is_some() && kept.is_some_and(|k| k.source == "manual");
            let value = if typed { value } else { (value * 10_000.0).round() / 10_000.0 };
            return value.is_finite().then_some(PricePerKwh { value, basis, kwh: Some(b.kwh) });
        }
        // a typed cost is over the energy it was entered for; else the grid's where measured, else the pack's
        let typed_basis = kept.filter(|k| k.source == "manual").and_then(|k| k.energy_basis.as_deref());
        let (basis, kwh) = match grid.filter(|_| typed_basis != Some("pack")) {
            Some(g) => ("grid", g),
            None => ("pack", added?),
        };
        let value = match kept {
            Some(k) if k.mode.as_deref() == Some("per_kwh") => k.entered?,
            _ if kwh > 0.0 => (cst.amount / kwh * 10_000.0).round() / 10_000.0,
            _ => return None,
        };
        Some(PricePerKwh { value, basis, kwh: Some(kwh) })
    });
    let hours = ms as f64 / 3_600_000.0;
    // AC: over the grid energy the car measured; DC: over the energy used its import kept (the car's inlet reading as
    // the import worked it out, never the fast charger's grid side), if they fit
    let (compared, basis) = match compared_energies(ch) {
        Some(c) => (Some(c), "car"),
        None => (dc_compared(kind.kind, added, grid, ch.energies_comparable()), "imported"),
    };
    // compared only when measured over the same span
    let range_added = ch.end_range_km.zip(ch.start_range_km).map(|(b, a)| b - a);
    ChargeView {
        id: ch.id.to_string(),
        car: CarRef(c.id),
        time_zone: c.time_zone.clone(),
        start_ms: ch.start_ms,
        end_ms: (!live).then_some(ch.end_ms),
        charging_ms: Some(ms),
        plugged_ms: None,
        kind: kind.kind.map(kind_word),
        kind_inferred: kind.why.is_some(),
        kind_note: kind.why.map(|w| w.sentence().to_string()),
        fast_charger: None,
        charger_type: None,
        charger_type_set: false,
        place: place.map(|p| ChargePlace { id: place_ref(p.id), name: p.name.clone(), kind: x.places.kind_word(p) }),
        address: Address { short: ch.address.clone(), ..Address::default() },
        position: ch.position.as_ref().map(|p| Position {
            lat: r(Some(p.lat), 6).unwrap_or(p.lat),
            lon: r(Some(p.lon), 6).unwrap_or(p.lon),
            accuracy_m: None,
        }),
        odometer_km: r(ch.position.as_ref().and_then(|p| p.odometer_km), 3),
        energy_added_kwh: r(added, 3),
        energy_note: energy_note.map(str::to_string),
        energy_grid_kwh: r(grid, 3),
        energy_grid_source: grid.map(|_| if kind.kind == Some(ChargeKind::Dc) { "imported" } else { "measured" }),
        energy_grid_note: None,
        dc_inlet_kwh: None,
        losses_kwh: r(compared.map(|(a, g)| g - a), 3),
        efficiency_pct: r(compared.map(|(a, g)| a / g * 100.0), 1),
        efficiency_basis: compared.map(|_| basis),
        efficiency_note: ch
            .energy_spans
            .filter(|_| grid.is_some() && added.is_some())
            .map(efficiency_note)
            .or_else(|| dc_misfit(kind.kind, added, grid, ch.energies_comparable()).map(dc_misfit_note)),
        cost,
        price_per_kwh,
        start_soc_pct: r(ch.start_soc, 1),
        end_soc_pct: r(ch.end_soc, 1),
        start_range_km: r(ch.start_range_km, 1),
        end_range_km: r(ch.end_range_km, 1),
        range_added_km: r(range_added, 1),
        range_per_hour_km: r(range_added.filter(|_| hours > 0.01).map(|ra| ra / hours), 1),
        power_max_kw: r(ch.power_max_kw, 1),
        power_max_source: ch.power_max_kw.map(|_| "reported"),
        power_avg_kw: r(power_avg, 1),
        power_avg_note: power_avg_note.map(str::to_string),
        outside_avg_c: r(ch.outside_temp_avg_c, 1),
        battery_avg_c: r(ch.battery_temp_avg_c, 1),
        from: super::Sources::of(ch.source, ch.inputs),
        value_sources: Default::default(),
        has_gaps: false,
        flags: ChargeFlags { in_progress: live, ..ChargeFlags::default() },
        name_from: if ch.address.is_some() { NameFrom::Address } else { NameFrom::None },
    }
}

/// The row of a charge under way that the history has no row of yet ([`super::now::provisional_of`]): the id its row
/// will get (from where it starts), its start, the time charging so far, and where its values came from. Nothing
/// else is known yet (no energy, power, level, place or cost), so every other figure is null (never a guess).
pub(crate) fn provisional_view(c: &Car, p: &super::now::Provisional) -> ChargeView {
    let a = &p.activity;
    ChargeView {
        id: timeline::charge_id(c.id, a.start_ms).to_string(),
        car: CarRef(c.id),
        time_zone: c.time_zone.clone(),
        start_ms: a.start_ms,
        end_ms: None,
        charging_ms: Some(p.at_ms.saturating_sub(a.start_ms)),
        plugged_ms: None,
        kind: None,
        kind_inferred: false,
        kind_note: None,
        fast_charger: None,
        charger_type: None,
        charger_type_set: false,
        place: None,
        address: Address::default(),
        position: None,
        odometer_km: None,
        energy_added_kwh: None,
        energy_note: None,
        energy_grid_kwh: None,
        energy_grid_source: None,
        energy_grid_note: None,
        dc_inlet_kwh: None,
        losses_kwh: None,
        efficiency_pct: None,
        efficiency_basis: None,
        efficiency_note: None,
        cost: None,
        price_per_kwh: None,
        start_soc_pct: None,
        end_soc_pct: None,
        start_range_km: None,
        end_range_km: None,
        range_added_km: None,
        range_per_hour_km: None,
        power_max_kw: None,
        power_max_source: None,
        power_avg_kw: None,
        power_avg_note: None,
        outside_avg_c: None,
        battery_avg_c: None,
        from: super::Sources::of(Source::Live, a.inputs),
        value_sources: Default::default(),
        has_gaps: false,
        flags: ChargeFlags { in_progress: true, provisional: true, ..ChargeFlags::default() },
        name_from: NameFrom::None,
    }
}

/// The provisional row ([`provisional_view`]) of `car`'s charge under way, when it passes the list's filters: its
/// start in the period, its inputs those `source=` asks for, and every other filter (its place is not known yet,
/// so no place filter keeps it, `place_kind=none` neither; its kind is unknown).
fn provisional_row(e: &Engine, car: CarId, flt: &Filter) -> QResult<Option<ChargeView>> {
    let Some(p) = super::now::provisional_of(e, car, crate::live::Doing::Charging)? else { return Ok(None) };
    let (a, b) = flt.q.period.bounds()?;
    let (start, inputs) = (p.activity.start_ms, p.activity.inputs);
    if !(a..b).contains(&start) || flt.source.is_some_and(|s| !s.keeps(Source::Live, inputs)) {
        return Ok(None);
    }
    let kinds = flt.q.kind.as_deref().filter(|k| !k.is_empty());
    let place_kind = flt.q.place_kind.as_deref().is_some_and(|k| !k.is_empty());
    if flt.places.is_some() || place_kind || kinds.is_some_and(|k| !k.split(',').any(|w| w == "unknown")) {
        return Ok(None);
    }
    if !Shown::new(e, car, flt.source)?.keep(Source::Live, inputs, start) {
        return Ok(None);
    }
    let v = provisional_view(&car_of(e, car)?, &p);
    Ok(flt.matches(&v).then_some(v))
}

/// Why a charge's energies are not compared ([`ChargeView::efficiency_note`]).
fn efficiency_note(s: model::EnergySpans) -> String {
    let min = |ms: u64| {
        let s = ms.div_ceil(1000);
        if s < 60 { format!("{s} s") } else { format!("{} min", (s + 30) / 60) }
    };
    format!(
        "Not measured over the same time: the energy added covers {} of this charge and the grid energy {} \
         ({} both), so no efficiency or losses are shown.",
        min(s.added_ms),
        min(s.grid_ms),
        min(s.both_ms)
    )
}

/// Calls `f` with each shown row of `car` whose start is in `[a, b)`, newest or oldest first, reading the db a page
/// at a time (nothing is held but that page); `f` answers whether to go on.
#[allow(clippy::too_many_arguments)]
fn each<T: db::Item>(
    e: &Engine,
    car: CarId,
    a: u64,
    b: u64,
    source: Option<super::SourceFilter>,
    shown: &Shown,
    newest_first: bool,
    mut f: impl FnMut(T) -> QResult<bool>,
) -> QResult<()> {
    if a >= b {
        return Ok(());
    }
    let mut q = db::Query::between(a, b).limit(500);
    if !newest_first {
        q = q.oldest_first();
    }
    q.source = source.map(super::SourceFilter::family);
    loop {
        let page = e.db().list::<T>(car, &q)?;
        for row in page.items {
            let (start, src) = (row.start_ms(), row.source());
            if start >= a && start < b && shown.keep(src, row.inputs(), start) && !f(e.row_read(row))? {
                return Ok(());
            }
        }
        match page.next {
            Some(c) => q.after = Some(c),
            None => return Ok(()),
        }
    }
}

/// The charges of a car in a period (by start, oldest first), as shown.
pub(crate) fn rows(
    e: &Engine,
    car: CarId,
    period: &Period,
    source: Option<super::SourceFilter>,
) -> QResult<Vec<Charge>> {
    let (a, b) = period.bounds()?;
    let shown = Shown::new(e, car, source)?;
    let mut out = Vec::new();
    each::<Charge>(e, car, a, b, source, &shown, false, |c| {
        out.push(c);
        Ok(true)
    })?;
    Ok(out)
}

/// The charges of a car that overlap `[a, b)` (one that began before `a` and goes on into it included), oldest first,
/// as the pages show them: an import's copy of a charge the live side has is left out ([`Shown`]), and a live charge
/// has the values the chosen import fills (a position it lacks, for one).
pub fn shown_charges(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<Charge>> {
    let shown = Shown::new(e, car, None)?;
    let fill = super::gapfill::Gaps::new(e, car, None)?;
    // (a fill that cannot be made, an import day that does not read say, leaves its charge as it is stored)
    let _ = prefill(e, car, a, b, &fill);
    let mut out = Vec::new();
    super::reports::overlapping::<Charge>(e, car, a, b, None, false, |ch| {
        if shown.keep(ch.source, ch.inputs, ch.start_ms) {
            out.push(filled_charge(e, car, &ch, &fill).map_or(ch, |f| f.0.clone()));
        }
        Ok(true)
    })?;
    Ok(out)
}

/// A stretch without data: `unknown` (no log, a log that failed its check, a pause in recording), `dropped` (lost
/// frames) or `chain` (a log missing from the bridge's chain).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Gap {
    pub start_ms: u64,
    pub end_ms: u64,
    pub kind: &'static str,
}

/// How long a car's chain gaps are kept: reading a key's chain looks at the link of every log it sent, too slow for
/// every page of a list. A log that comes late shows within this time.
const CHAIN_MEMO: std::time::Duration = std::time::Duration::from_secs(30);

/// The chain gaps found lately: (the db, the car, when it was made, its keys) → when read, the gaps.
type ChainKey = (usize, CarId, u64, Vec<String>);
type ChainMemoRow = (ChainKey, std::time::Instant, std::sync::Arc<Vec<(u64, u64)>>);
static CHAINS: std::sync::Mutex<Vec<ChainMemoRow>> = std::sync::Mutex::new(Vec::new());

/// The spans of a car's missing chain links ([`super::timeline::chain_gaps`]), read at most every [`CHAIN_MEMO`].
fn chain_gaps(e: &Engine, c: &Car) -> QResult<std::sync::Arc<Vec<(u64, u64)>>> {
    let key: ChainKey = (std::ptr::from_ref(e.db()) as usize, c.id, c.created_ms, c.vehicle_keys.clone());
    let fresh = |t: &std::time::Instant| t.elapsed() < CHAIN_MEMO;
    if let Ok(m) = CHAINS.lock()
        && let Some((_, _, gaps)) = m.iter().find(|(k, t, _)| *k == key && fresh(t))
    {
        return Ok(gaps.clone());
    }
    // reading the chain waits on the engine's runtime: from inside a runtime (a caller that did not move off the
    // async threads), on a thread of its own
    let read = || super::timeline::chain_gaps(e, c.id);
    let gaps = if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(read).join())
            .map_err(|_| QueryError::Engine(crate::Error::Damaged("reading a key's chain failed".into())))??
    } else {
        read()?
    };
    let gaps = std::sync::Arc::new(gaps);
    if let Ok(mut m) = CHAINS.lock() {
        m.retain(|(k, t, _)| *k != key && fresh(t));
        m.truncate(255);
        m.push((key, std::time::Instant::now(), gaps.clone()));
    }
    Ok(gaps)
}

/// The stretches without data in `[a, b)`, by start: logs left out (failed their check, or never stored), pauses in
/// recording and lost frames of decoded logs (from the records), and gaps in each key's chain.
fn holes(e: &Engine, c: &Car, a: u64, b: u64) -> QResult<Vec<Gap>> {
    use crate::records::Outcome;
    if a >= b {
        return Ok(Vec::new());
    }
    let db = e.db();
    let meta = records::meta(db, c.id)?;
    let mut out = Vec::new();
    for (_, en) in records::entries_between(db, c.id, &meta, a, b)? {
        match &en.outcome {
            Outcome::Hole { from_ms, to_ms, .. } => {
                out.push(Gap { start_ms: *from_ms, end_ms: *to_ms, kind: "unknown" });
            }
            Outcome::Decoded { facts, .. } => {
                for n in &facts.not_recorded {
                    let from = n.paused_ms.map_or(n.at_ms.saturating_sub(1), |p| n.at_ms.saturating_sub(p));
                    out.push(Gap { start_ms: from, end_ms: n.at_ms, kind: "unknown" });
                }
                if facts.dropped > 0 {
                    let (x, y) = facts.span();
                    out.push(Gap { start_ms: x, end_ms: y, kind: "dropped" });
                }
            }
        }
    }
    for &(x, y) in chain_gaps(e, c)?.iter() {
        if y > a && x < b {
            out.push(Gap { start_ms: x, end_ms: y, kind: "chain" });
        }
    }
    out.retain(|g| g.end_ms > g.start_ms && g.end_ms > a && g.start_ms < b);
    out.sort_by_key(|g| (g.start_ms, g.end_ms));
    Ok(out)
}

/// The holes inside `[a, b)`, cut at its edges.
fn holes_in(holes: &[Gap], a: u64, b: u64) -> Vec<Gap> {
    holes
        .iter()
        .filter(|g| g.start_ms < b && g.end_ms > a)
        .map(|g| Gap { start_ms: g.start_ms.max(a), end_ms: g.end_ms.min(b), kind: g.kind })
        .collect()
}

/// How long the gaps cover (overlaps counted once).
fn covered_ms(gaps: &[Gap]) -> u64 {
    let mut spans: Vec<(u64, u64)> = gaps.iter().map(|g| (g.start_ms, g.end_ms)).collect();
    spans.sort_unstable();
    let (mut total, mut until) = (0u64, 0u64);
    for (a, b) in spans {
        let a = a.max(until);
        if b > a {
            total += b - a;
            until = b;
        }
    }
    total
}

/// `/charges` filters.
#[derive(Debug, Clone, Default)]
pub struct ChargesQuery {
    pub period: Period,
    pub places: Option<String>,
    /// `home`, `work`, `charger`, `service`, `other`, `none` (at no saved place).
    pub place_kind: Option<String>,
    /// `ac`, `dc`, `unknown`.
    pub kind: Option<String>,
    pub q: Option<String>,
    pub min_cost: Option<f64>,
    pub include_unpriced: Option<bool>,
    /// Only charges with a cost (`true`), or only those without one (`false`).
    pub priced: Option<bool>,
    pub min_duration_min: Option<f64>,
    pub source: Option<String>,
    pub flags: Option<String>,
    /// Only the charges no input logged (`true`), or none of them (`false`): [`super::not_logged`].
    pub not_logged: Option<bool>,
    /// `start` (default), `energy`, `duration`, `cost`, `power_max`, `end_soc`.
    pub sort: Option<String>,
    pub dir: Option<String>,
}

const SORTS: &[&str] = &["start", "energy", "duration", "cost", "power_max", "end_soc"];
const PLACE_KINDS: &[&str] = &["home", "work", "charger", "service", "other", "none"];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Totals {
    pub count: u64,
    pub energy_added_kwh: f64,
    pub energy_grid_kwh: f64,
    pub energy_grid_known: u64,
    /// Of `energy_grid_known`, those whose grid energy is the kWh their Supercharger invoices billed (not measured).
    pub energy_grid_invoiced: u64,
    /// Of `energy_grid_known`, those whose grid energy is a DC charge's imported energy used (`imported`).
    pub energy_grid_imported: u64,
    /// Of `energy_grid_known`, those whose grid energy is the kWh billed as typed with their cost (`typed`).
    pub energy_grid_typed: u64,
    /// Of `energy_grid_known`, those worked out from the charging power the car reported (`estimated`).
    pub energy_grid_estimated: u64,
    pub dc_inlet_kwh: Option<f64>,
    pub cost_by_currency: Vec<Money>,
    pub unpriced: u64,
    /// Over the charges whose time is known.
    pub avg_duration_ms: Option<u64>,
    /// Of `count`, the charges no input logged ([`super::not_logged`]), and what of `cost_by_currency` is theirs.
    pub charges_not_logged: u64,
    pub cost_not_logged_by_currency: Vec<Money>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChargesPage {
    /// One car's list (`/cars/{car}/charges`): the car and its time zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub car: Option<CarRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Several cars' (`/charges`): the cars.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cars: Option<Vec<CarRef>>,
    pub items: Vec<ChargeView>,
    pub next: Option<String>,
    pub totals: Totals,
}

/// The checked filters of a query.
struct Filter<'a> {
    q: &'a ChargesQuery,
    source: Option<super::SourceFilter>,
    places: Option<Vec<u32>>,
    needle: Option<String>,
    flags: Vec<&'a str>,
    /// Whether every row is marked with the gaps inside it while the rows stream by (`flags=gap` needs it to choose
    /// rows; without it a list marks only its page's rows, [`mark_gaps`], and the stats none).
    gaps: bool,
}

impl<'a> Filter<'a> {
    fn new(e: &Engine, q: &'a ChargesQuery) -> QResult<Filter<'a>> {
        let source = super::parse_source(q.source.as_deref())?;
        if let Some(k) = q.kind.as_deref().filter(|k| !k.is_empty())
            && k.split(',').any(|w| !["ac", "dc", "unknown"].contains(&w))
        {
            return Err(QueryError::bad("kind", "ac, dc or unknown"));
        }
        if let Some(k) = q.place_kind.as_deref().filter(|k| !k.is_empty())
            && !PLACE_KINDS.contains(&k)
        {
            return Err(QueryError::bad("place_kind", "home, work, charger, service, other or none"));
        }
        let flags: Vec<&str> =
            q.flags.as_deref().map_or_else(Vec::new, |f| f.split(',').filter(|s| !s.is_empty()).collect());
        if flags.iter().any(|f| !["gap", "in_progress"].contains(f)) {
            return Err(QueryError::bad("flags", "gap or in_progress"));
        }
        let places = super::drives::place_list(q.places.as_deref(), &e.places())?;
        let needle = q.q.as_deref().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let gaps = flags.contains(&"gap");
        Ok(Filter { q, source, places, needle, flags, gaps })
    }

    /// Whether a row can match before its view is made (its place and kind).
    fn row_may(&self, ch: &Charge, x: &Ctx) -> bool {
        if let Some(k) = self.q.kind.as_deref().filter(|k| !k.is_empty()) {
            let have = kind_of(ch, &x.places).kind.map_or("unknown", kind_word);
            if !k.split(',').any(|w| w == have) {
                return false;
            }
        }
        if let Some(ps) = &self.places {
            let here = ch.position.as_ref().and_then(|p| x.places.place_at(p.lat, p.lon)).map(|p| p.id);
            if !here.is_some_and(|id| ps.contains(&id)) {
                return false;
            }
        }
        true
    }

    /// [`Filter::row_may`] for the finished view of a charge no input logged: its kind is not told from its time.
    fn view_may(&self, v: &ChargeView) -> bool {
        let kinds = self.q.kind.as_deref().filter(|k| !k.is_empty());
        let here = v.place.as_ref().and_then(|p| super::parse_place(&p.id));
        kinds.is_none_or(|k| k.split(',').any(|w| w == v.kind.unwrap_or("unknown")))
            && self.places.as_ref().is_none_or(|ps| here.is_some_and(|id| ps.contains(&id)))
    }

    fn matches(&self, v: &ChargeView) -> bool {
        let q = self.q;
        if q.not_logged.is_some_and(|want| v.flags.not_logged != want) {
            return false;
        }
        if let Some(k) = q.place_kind.as_deref().filter(|k| !k.is_empty()) {
            let have = v.place.as_ref().map_or("none", |p| p.kind);
            if have != k {
                return false;
            }
        }
        if let Some(n) = &self.needle {
            let text = [
                v.place.as_ref().map(|p| p.name.as_str()),
                v.address.short.as_deref(),
                v.address.locality.as_deref(),
                v.kind,
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
            if !text.contains(n.as_str()) {
                return false;
            }
        }
        if q.priced.is_some_and(|want| v.cost.is_some() != want) {
            return false;
        }
        if let Some(m) = q.min_cost {
            match &v.cost {
                Some(c) if c.amount < m => return false,
                None if !q.include_unpriced.unwrap_or(false) => return false,
                _ => {}
            }
        }
        // (one whose time is not known is not known to be that long)
        if q.min_duration_min.is_some_and(|m| v.charging_ms.is_none_or(|ms| (ms as f64) < m * 60_000.0)) {
            return false;
        }
        if !self.flags.is_empty()
            && !self.flags.iter().any(|f| if *f == "gap" { v.has_gaps } else { v.flags.in_progress })
        {
            return false;
        }
        true
    }
}

/// Calls `f` with the view of each charge of `cars` that matches the filters (newest or oldest first per car, then the
/// car's charges no input logged: [`super::not_logged`]). With [`Filter::gaps`] each is marked with its gaps, read a
/// week of rows at a time ([`HoleWindow`]).
fn each_view(
    e: &Engine,
    cars: &[CarId],
    flt: &Filter,
    newest_first: bool,
    mut f: impl FnMut(&Car, &Charge, ChargeView) -> QResult<bool>,
) -> QResult<()> {
    let (a, b) = flt.q.period.bounds()?;
    for &car in cars {
        let c = car_of(e, car)?;
        let x = ctx(e, &c)?;
        let shown = Shown::new(e, car, flt.source)?;
        let fill = super::gapfill::Gaps::new(e, car, flt.source)?;
        prefill(e, car, a, b, &fill)?;
        let mut win = HoleWindow::default();
        let mut go = true;
        each::<Charge>(e, car, a, b, flt.source, &shown, newest_first, |ch| {
            if !flt.row_may(&ch, &x) {
                return Ok(true);
            }
            let mut v = view_filled(e, &c, &ch, &x, &fill)?;
            if flt.gaps {
                mark(&mut v, &win.of(e, &c, &ch)?);
            }
            if !flt.matches(&v) {
                return Ok(true);
            }
            go = f(&c, &ch, v)?;
            Ok(go)
        })?;
        if go && flt.q.not_logged != Some(false) {
            for n in Estimates::new(e, &c, flt.source, &shown)?.between(a, b)? {
                let v = n.view(e, &c, &x)?;
                if go && flt.view_may(&v) && flt.matches(&v) {
                    go = f(&c, &n.charge, v)?;
                }
            }
        }
        if !go {
            break;
        }
    }
    Ok(())
}

/// A charge's span for its gaps (at least 1 ms).
fn span_of(ch: &Charge) -> (u64, u64) {
    (ch.start_ms, ch.end_ms.max(ch.start_ms + 1))
}

/// Marks a view with the gaps inside its charge.
fn mark(v: &mut ChargeView, gaps: &[Gap]) {
    v.has_gaps = !gaps.is_empty();
    v.flags.gap_ms = covered_ms(gaps);
}

/// The length of the stretch [`HoleWindow`] reads at once.
const HOLE_WINDOW_MS: u64 = 7 * 86_400_000;

/// The holes of one stretch of a car (a week, widened to the charge that needed it), read again only when a charge
/// falls outside it: rows stream by in order, so each week's records are read about once.
#[derive(Default)]
struct HoleWindow {
    at: Option<(u64, u64)>,
    holes: Vec<Gap>,
}

impl HoleWindow {
    fn of(&mut self, e: &Engine, c: &Car, ch: &Charge) -> QResult<Vec<Gap>> {
        let (a, b) = span_of(ch);
        if !self.at.is_some_and(|(x, y)| x <= a && b <= y) {
            let lo = a - a % HOLE_WINDOW_MS;
            let hi = b.max(lo.saturating_add(HOLE_WINDOW_MS));
            self.holes = holes(e, c, lo, hi)?;
            self.at = Some((lo, hi));
        }
        Ok(holes_in(&self.holes, a, b))
    }
}

/// Marks a page's rows with their gaps: each car's holes read over its rows' spans, merged where they are within a
/// day of each other, so a page costs about the records of the days it shows.
fn mark_gaps(e: &Engine, rows: &mut [ChargeView]) -> QResult<()> {
    let mut by_car: BTreeMap<CarId, Vec<usize>> = BTreeMap::new();
    // (a provisional row's stretch is not in the records yet, and a charge no input logged is a gap itself: neither has
    // gaps to show)
    for (i, v) in rows.iter().enumerate().filter(|(_, v)| !v.flags.provisional && !v.flags.not_logged) {
        by_car.entry(v.car.0).or_default().push(i);
    }
    for (car, mut idx) in by_car {
        let c = car_of(e, car)?;
        let end = |v: &ChargeView| v.end_ms.unwrap_or(v.start_ms + v.charging_ms.unwrap_or(0));
        let span = |v: &ChargeView| (v.start_ms, end(v).max(v.start_ms + 1));
        idx.sort_by_key(|&i| span(&rows[i]));
        let mut k = 0;
        while k < idx.len() {
            let (lo, mut hi) = span(&rows[idx[k]]);
            let mut j = k + 1;
            while j < idx.len() && span(&rows[idx[j]]).0 <= hi.saturating_add(86_400_000) {
                hi = hi.max(span(&rows[idx[j]]).1);
                j += 1;
            }
            let found = holes(e, &c, lo, hi)?;
            for &i in &idx[k..j] {
                let (a, b) = span(&rows[i]);
                mark(&mut rows[i], &holes_in(&found, a, b));
            }
            k = j;
        }
    }
    Ok(())
}

/// Running totals of a list.
#[derive(Default)]
struct Acc {
    count: u64,
    added: f64,
    grid: f64,
    grid_known: u64,
    grid_invoiced: u64,
    grid_imported: u64,
    grid_typed: u64,
    grid_estimated: u64,
    by_cur: BTreeMap<String, f64>,
    unpriced: u64,
    ms: u64,
    timed: u64,
    not_logged: u64,
    not_logged_by_cur: BTreeMap<String, f64>,
}

impl Acc {
    fn add(&mut self, v: &ChargeView) {
        self.count += 1;
        self.added += v.energy_added_kwh.unwrap_or(0.0);
        if let Some(g) = v.energy_grid_kwh {
            self.grid += g;
            self.grid_known += 1;
            self.grid_invoiced += u64::from(v.energy_grid_source == Some("invoice"));
            self.grid_imported += u64::from(v.energy_grid_source == Some("imported"));
            self.grid_typed += u64::from(v.energy_grid_source == Some("typed"));
            self.grid_estimated += u64::from(v.energy_grid_source == Some("estimated"));
        }
        match &v.cost {
            Some(c) => *self.by_cur.entry(c.currency.clone()).or_default() += c.amount,
            None => self.unpriced += 1,
        }
        if let Some(ms) = v.charging_ms {
            self.ms += ms;
            self.timed += 1;
        }
        if v.flags.not_logged {
            self.not_logged += 1;
            if let Some(c) = &v.cost {
                *self.not_logged_by_cur.entry(c.currency.clone()).or_default() += c.amount;
            }
        }
    }

    fn totals(self) -> Totals {
        Totals {
            count: self.count,
            energy_added_kwh: r(Some(self.added), 3).unwrap_or(0.0),
            energy_grid_kwh: r(Some(self.grid), 3).unwrap_or(0.0),
            energy_grid_known: self.grid_known,
            energy_grid_invoiced: self.grid_invoiced,
            energy_grid_imported: self.grid_imported,
            energy_grid_typed: self.grid_typed,
            energy_grid_estimated: self.grid_estimated,
            dc_inlet_kwh: None,
            cost_by_currency: money(self.by_cur),
            unpriced: self.unpriced,
            avg_duration_ms: (self.timed > 0).then(|| self.ms / self.timed),
            charges_not_logged: self.not_logged,
            cost_not_logged_by_currency: money(self.not_logged_by_cur),
        }
    }
}

/// Where a row stands in a list: its sort key, then its car and id.
type Rank = (f64, CarId, u64);

fn cmp_rank(a: &Rank, b: &Rank, desc: bool) -> Ordering {
    let o = a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2));
    if desc { o.reverse() } else { o }
}

/// A row in the bounded heap of a page: the greatest is the one that comes last in the list.
struct Ranked<T> {
    rank: Rank,
    desc: bool,
    row: T,
}

impl<T> PartialEq for Ranked<T> {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl<T> Eq for Ranked<T> {}
impl<T> PartialOrd for Ranked<T> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl<T> Ord for Ranked<T> {
    fn cmp(&self, o: &Self) -> Ordering {
        cmp_rank(&self.rank, &o.rank, self.desc)
    }
}

/// The best `limit + 1` rows after a cursor, kept while rows stream by.
struct Best<T> {
    heap: BinaryHeap<Ranked<T>>,
    keep: usize,
    desc: bool,
    after: Option<Rank>,
}

impl<T> Best<T> {
    fn new(limit: usize, desc: bool, after: Option<Rank>) -> Best<T> {
        Best { heap: BinaryHeap::new(), keep: limit + 1, desc, after }
    }

    fn offer(&mut self, rank: Rank, row: T) {
        if self.after.as_ref().is_some_and(|a| cmp_rank(&rank, a, self.desc) != Ordering::Greater) {
            return;
        }
        if self.heap.len() == self.keep
            && self.heap.peek().is_some_and(|w| cmp_rank(&rank, &w.rank, self.desc) != Ordering::Less)
        {
            return;
        }
        self.heap.push(Ranked { rank, desc: self.desc, row });
        if self.heap.len() > self.keep {
            self.heap.pop();
        }
    }

    /// The page in order, and the rank of its last row when more follow.
    fn page(self) -> (Vec<T>, Option<Rank>) {
        let keep = self.keep;
        let mut all = self.heap.into_sorted_vec();
        let more = all.len() == keep;
        all.truncate(keep - 1);
        let last = if more { all.last().map(|x| x.rank) } else { None };
        (all.into_iter().map(|x| x.row).collect(), last)
    }
}

fn read_cursor(paging: &Paging, sig: &str) -> QResult<Option<Rank>> {
    let Some(c) = &paging.after else { return Ok(None) };
    let bad = || QueryError::bad("after", "not a cursor of this list: start again without it");
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(c).map_err(|_| bad())?;
    let body: CursorBody = serde_json::from_slice(&raw).map_err(|_| bad())?;
    if body.h != sig_hash(sig) {
        return Err(bad());
    }
    let (car, id) = body.id.split_once(':').ok_or_else(bad)?;
    Ok(Some((f64::from_bits(body.k), car.parse().map_err(|_| bad())?, id.parse().map_err(|_| bad())?)))
}

fn make_cursor(rank: &Rank, sig: &str) -> QResult<String> {
    let body = CursorBody { k: rank.0.to_bits(), id: format!("{}:{}", rank.1, rank.2), h: sig_hash(sig) };
    let raw = serde_json::to_vec(&body).map_err(|e| QueryError::Engine(crate::Error::Damaged(e.to_string())))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

/// A row's sort key; a value that is not known comes last in either direction.
fn sort_key(sort: &str, desc: bool, v: &ChargeView) -> f64 {
    let n = |x: Option<f64>| x.unwrap_or(if desc { f64::NEG_INFINITY } else { f64::INFINITY });
    match sort {
        "energy" => n(v.energy_added_kwh),
        "duration" => n(v.charging_ms.map(|ms| ms as f64)),
        "cost" => n(v.cost.as_ref().map(|c| c.amount)),
        "power_max" => n(v.power_max_kw),
        "end_soc" => n(v.end_soc_pct),
        _ => v.start_ms as f64,
    }
}

/// `/charges` for the cars given: one page (at most `limit` rows, any sort, read in one pass over the rows while only
/// the page is kept) and the totals of every matching charge.
pub fn charges(e: &Engine, cars: &[CarId], q: &ChargesQuery, paging: &Paging) -> QResult<ChargesPage> {
    let flt = Filter::new(e, q)?;
    let sort = q.sort.as_deref().filter(|s| !s.is_empty()).unwrap_or("start");
    if !SORTS.contains(&sort) {
        return Err(QueryError::bad("sort", "start, energy, duration, cost, power_max or end_soc"));
    }
    let desc = super::parse_dir(q.dir.as_deref(), true)?;
    let limit = paging.limit()?;
    let sig = format!("charges|{cars:?}|{}|{q:?}", q.period.sig());
    let after = read_cursor(paging, &sig)?;
    let mut acc = Acc::default();
    let mut best = Best::new(limit, desc, after);
    each_view(e, cars, &flt, desc, |c, ch, v| {
        acc.add(&v);
        best.offer((sort_key(sort, desc, &v), c.id, ch.id), v);
        Ok(true)
    })?;
    // each car's charge under way the history has no row of yet, ranked as any row on the page its start falls on
    // (oldest first, that is the last page; the totals count the history's rows alone). `cars` are the cars the
    // account sees. In a list sorted by start only: its time grows as it goes on, and a list sorted by it would show
    // it on two pages or on none.
    if sort == "start" {
        for &car in cars {
            if let Some(v) = provisional_row(e, car, &flt)? {
                let id = timeline::charge_id(car, v.start_ms);
                best.offer((sort_key(sort, desc, &v), car, id), v);
            }
        }
    }
    let (mut items, last) = best.page();
    if !flt.gaps {
        mark_gaps(e, &mut items)?;
    }
    let next = last.map(|l| make_cursor(&l, &sig)).transpose()?;
    Ok(ChargesPage {
        car: None,
        time_zone: None,
        cars: Some(cars.iter().map(|&c| CarRef(c)).collect()),
        items,
        next,
        totals: acc.totals(),
    })
}

/// `/cars/{car}/charges`: [`charges`] for one car, with the car and its time zone.
pub fn car_charges(e: &Engine, car: CarId, q: &ChargesQuery, paging: &Paging) -> QResult<ChargesPage> {
    let c = car_of(e, car)?;
    let mut page = charges(e, &[car], q, paging)?;
    page.car = Some(CarRef(car));
    page.time_zone = Some(c.time_zone);
    page.cars = None;
    Ok(page)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BreakdownPart {
    pub rate: Option<String>,
    pub per_kwh: Option<f64>,
    pub per_minute: Option<f64>,
    pub kwh: Option<f64>,
    pub minutes: Option<f64>,
    pub cost: f64,
    /// A step of tiered prices: its range of the cycle's kWh (`to_kwh` null: no end); null for other parts.
    pub from_kwh: Option<f64>,
    pub to_kwh: Option<f64>,
}

/// The billing cycle of a charge priced by steps, and the cycle's kWh before it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BreakdownCycle {
    pub start_ms: u64,
    pub end_ms: u64,
    pub before_kwh: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Breakdown {
    pub parts: Vec<BreakdownPart>,
    pub session_fee: Option<f64>,
    pub total: Option<f64>,
    pub gap_ms: u64,
    /// Tiered prices: the billing cycle; null otherwise.
    pub cycle: Option<BreakdownCycle>,
    /// `tariff` (each rate of the place's price), `total`, `per_kwh` or `per_minute` (typed in), or the cost's own
    /// source (`teslamate`, `free_supercharging`, `tesla_invoice`, `teslafi`); null without a cost.
    pub mode: Option<String>,
}

/// A cost typed on the charge, as it was entered.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManualCost {
    pub mode: Option<String>,
    pub amount: Option<f64>,
    pub currency: String,
    /// `grid`, `pack` or `billed` (over `kwh_billed`).
    pub energy_basis: Option<String>,
    /// The kWh the charger billed, where they were typed.
    pub kwh_billed: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChargeDetail {
    #[serde(flatten)]
    pub charge: ChargeView,
    pub prev: Option<String>,
    pub next: Option<String>,
    /// The newest drive that started before the charge.
    pub drive_before: Option<String>,
    /// The first drive that started after the charge ended (null while it goes on, and until there is one).
    pub drive_after: Option<String>,
    pub cost_breakdown: Breakdown,
    pub manual_cost: Option<ManualCost>,
    /// The grid energy the charge keeps (measured, or a DC charge's import's), which a typed cost's `grid` basis is
    /// over: `energy_grid_kwh` can be an invoice's or a typed figure instead.
    pub energy_grid_kept_kwh: Option<f64>,
    pub gaps: Vec<Gap>,
    /// The Supercharger sessions matched to it ([`crate::invoices`]), oldest first; empty without one.
    pub invoices: Vec<InvoiceRef>,
}

/// A Supercharger session matched to a charge, as the charge's page shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InvoiceRef {
    /// The session's key (`tesla-...`), for its PDF (`.../invoices/{invoice}/pdf`).
    pub id: String,
    /// `tesla` or `teslafi`.
    pub source: String,
    pub site: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    /// What was billed: with the tax where the invoice's PDF gave it, else the charging history's total (before tax).
    pub total: Option<f64>,
    /// The total before tax (the charging history's), and the tax where the invoice's PDF gave it (else null).
    pub before_tax: Option<f64>,
    pub tax: Option<f64>,
    /// Why `tax` is null for an invoice of Tesla's: `no_pdf`, `not_read` or `unreadable` (null otherwise).
    pub tax_note: Option<&'static str>,
    pub currency: Option<String>,
    pub kwh_billed: Option<f64>,
    pub minutes_billed: Option<f64>,
    pub idle_fee: Option<f64>,
    pub fees: Vec<crate::invoices::Fee>,
    /// The invoice's own file name.
    pub invoice_name: Option<String>,
    /// The share of its total that is this charge's: 1 but for a charge split in two rows (its total spread over them
    /// by the energy each added).
    pub share: f64,
    /// The PDF is kept here (else not given by the source, or not downloaded yet).
    pub pdf: bool,
    /// The charge's cost is this invoice's (false while a typed cost wins over it).
    pub applied: bool,
}

/// `/cars/{car}/charges/{charge}`. The charges before and after it are read from the db from it outwards.
pub fn charge(e: &Engine, car: CarId, id: u64) -> QResult<ChargeDetail> {
    let c = car_of(e, car)?;
    if super::not_logged::is_id(id) {
        return not_logged(e, &c, id);
    }
    let ch: Charge = e.row_read(e.db().get(car, id)?.ok_or(QueryError::NotFound("no_such_charge"))?);
    let x = ctx(e, &c)?;
    let shown = Shown::new(e, car, None)?;
    let (prev, next) = charges_beside(e, &c, &shown, (ch.start_ms, ch.id))?;
    // the same gaps the lists mark (the records' and the chain's), so a charge reads alike in both
    let end = ch.end_ms.max(ch.start_ms + 1);
    let gaps = holes_in(&holes(e, &c, ch.start_ms, end)?, ch.start_ms, end);
    let live = x.live == Some(ch.id);
    let kept = cost_live(e, &c, &ch, live)?;
    let minutes = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 60_000.0;
    let cost_breakdown = match &kept {
        Some(k) if k.source == "manual" => entered(k, |grid| costs::typed_kwh(e, &ch, grid, live), minutes),
        Some(k) => Breakdown {
            parts: k
                .parts
                .iter()
                .map(|p| BreakdownPart {
                    rate: p.rate.clone().or_else(|| Some("Standard".into())),
                    per_kwh: Some(p.per_kwh),
                    per_minute: None,
                    kwh: r(Some(p.kwh), 3),
                    minutes: None,
                    cost: (p.cost * 100.0).round() / 100.0,
                    from_kwh: p.from_kwh,
                    to_kwh: p.to_kwh,
                })
                .collect(),
            session_fee: k.session_fee,
            total: Some(k.amount),
            gap_ms: k.gap_ms,
            cycle: k.cycle.as_ref().map(|c| BreakdownCycle {
                start_ms: c.start_ms,
                end_ms: c.end_ms,
                before_kwh: (c.before_kwh * 1000.0).round() / 1000.0,
            }),
            mode: Some(k.source.clone()),
        },
        None => no_parts(None),
    };
    let parts = e.invoice_parts_of(car, ch.id)?;
    // each session as far as it is this charge's (all of it but for a charge split in two rows)
    let sessions: Vec<crate::invoices::Session> =
        parts.iter().map(|(s, share)| crate::invoices::scaled(s, *share)).collect();
    let applied = kept.as_ref().is_some_and(|k| k.source == "tesla_invoice" || k.source == "teslafi");
    // (of one visit read by two inputs, one session counts: the other is shown, its cost not used)
    let counted: Vec<&str> = crate::invoices::counted(&sessions).iter().map(|s| s.key.as_str()).collect();
    let cost_breakdown = match &kept {
        // an invoice's fees: energy at its rate, minutes (idle, or billed by time) at theirs
        Some(k) if applied => Breakdown {
            parts: sessions
                .iter()
                .filter(|s| counted.contains(&s.key.as_str()))
                .flat_map(|s| s.fees.iter())
                .map(|f| BreakdownPart {
                    rate: Some(
                        match f.kind.as_str() {
                            "charging" => "Charging",
                            "idle" => "Idle fee",
                            _ => "Other fee",
                        }
                        .into(),
                    ),
                    per_kwh: f.rate.filter(|_| f.unit.as_deref() == Some("kwh")),
                    per_minute: f.rate.filter(|_| f.unit.as_deref() == Some("min")),
                    kwh: f.usage.filter(|_| f.unit.as_deref() == Some("kwh")),
                    minutes: f.usage.filter(|_| f.unit.as_deref() == Some("min")),
                    cost: (f.amount * 100.0).round() / 100.0,
                    from_kwh: None,
                    to_kwh: None,
                })
                // the tax the invoices' PDFs gave (the total is with it)
                .chain(k.billed.and_then(|b| b.tax).map(|t| BreakdownPart {
                    rate: Some("Tax".into()),
                    per_kwh: None,
                    per_minute: None,
                    kwh: None,
                    minutes: None,
                    cost: t.tax,
                    from_kwh: None,
                    to_kwh: None,
                }))
                .collect(),
            session_fee: None,
            total: Some(k.amount),
            gap_ms: 0,
            cycle: None,
            mode: Some(k.source.clone()),
        },
        _ => cost_breakdown,
    };
    let invoices = parts
        .iter()
        .map(|(s, share)| InvoiceRef {
            id: s.key.clone(),
            source: s.source.clone(),
            site: s.site.clone(),
            start_ms: s.start_ms,
            end_ms: s.end_ms,
            total: s.billed_total(),
            before_tax: s.total,
            tax: s.taxed_ok().map(|t| t.tax),
            tax_note: crate::invoices::tax_unread(s).map(crate::records::TaxUnread::word),
            currency: s.currency.clone(),
            kwh_billed: s.kwh_billed,
            minutes_billed: s.minutes_billed,
            idle_fee: s.idle_fee(),
            fees: s.fees.clone(),
            invoice_name: s.invoice_name.clone(),
            share: (share * 10_000.0).round() / 10_000.0,
            pdf: s.pdf,
            applied: applied && counted.contains(&s.key.as_str()),
        })
        .collect();
    let manual_cost = manual_of(kept.as_ref());
    let fill = super::gapfill::Gaps::new(e, car, None)?;
    let mut v = filled_with(e, &c, &ch, &x, kept.as_ref(), &fill)?;
    v.has_gaps = !gaps.is_empty();
    v.flags.gap_ms = covered_ms(&gaps);
    let energy_grid_kept_kwh = r(if live { ch.energy_used_kwh } else { energy_from_grid(e, &ch) }, 3);
    let (drive_before, drive_after) = drives_beside(e, car, &shown, v.start_ms, v.end_ms)?;
    Ok(ChargeDetail {
        charge: v,
        prev,
        next,
        drive_before,
        drive_after,
        cost_breakdown,
        manual_cost,
        energy_grid_kept_kwh,
        gaps,
        invoices,
    })
}

/// The ids of the shown charges before and after the one at `at` (its start and id), those no input logged too.
fn charges_beside(e: &Engine, c: &Car, shown: &Shown, at: (u64, u64)) -> QResult<(Option<String>, Option<String>)> {
    let (mut prev, mut next) = (None, None);
    each::<Charge>(e, c.id, 0, at.0.saturating_add(1), None, shown, true, |o| {
        prev = Some((o.start_ms, o.id)).filter(|x| *x < at);
        Ok(prev.is_none())
    })?;
    each::<Charge>(e, c.id, at.0, u64::MAX, None, shown, false, |o| {
        next = Some((o.start_ms, o.id)).filter(|x| *x > at);
        Ok(next.is_none())
    })?;
    for x in Estimates::new(e, c, None, shown)?.windows().map(|w| (w.0, w.2)) {
        if x < at {
            prev = prev.max(Some(x));
        } else if x > at {
            next = Some(next.map_or(x, |n| n.min(x)));
        }
    }
    let id = |x: Option<(u64, u64)>| x.map(|x| x.1.to_string());
    Ok((id(prev), id(next)))
}

/// The drives around a charge, as the timeline lists them: by their start, nothing that starts after now.
fn drives_beside(
    e: &Engine,
    car: CarId,
    shown: &Shown,
    start_ms: u64,
    end_ms: Option<u64>,
) -> QResult<(Option<String>, Option<String>)> {
    let drive = |a: u64, b: u64, newest: bool| -> QResult<Option<String>> {
        Ok(super::parked::first_of::<Drive>(e, car, a, b, shown, newest)?.map(|d| d.id.to_string()))
    };
    let after = match end_ms {
        Some(end) => drive(end, crate::now_ms().saturating_add(1), false)?,
        None => None,
    };
    Ok((drive(0, start_ms, true)?, after))
}

/// A cost with no parts to show.
fn no_parts(k: Option<&CostEntry>) -> Breakdown {
    Breakdown {
        parts: Vec::new(),
        session_fee: None,
        total: k.map(|k| k.amount),
        gap_ms: 0,
        mode: k.map(|k| k.source.clone()),
        cycle: None,
    }
}

/// The one part of a typed cost, over the energy `kwh` gives (the grid's or the pack's).
fn entered(k: &CostEntry, kwh: impl FnOnce(bool) -> Option<f64>, minutes: f64) -> Breakdown {
    Breakdown {
        parts: vec![BreakdownPart {
            rate: Some("Entered".into()),
            per_kwh: if k.mode.as_deref() == Some("per_kwh") { k.entered } else { None },
            per_minute: if k.mode.as_deref() == Some("per_minute") { k.entered } else { None },
            kwh: r(
                match k.billed {
                    Some(b) => Some(b.kwh),
                    None => kwh(k.energy_basis.as_deref() == Some("grid")),
                },
                3,
            ),
            minutes: (k.mode.as_deref() == Some("per_minute")).then(|| (minutes * 10.0).round() / 10.0),
            cost: k.amount,
            from_kwh: None,
            to_kwh: None,
        }],
        session_fee: None,
        total: Some(k.amount),
        gap_ms: 0,
        cycle: None,
        mode: k.mode.clone(),
    }
}

/// A typed cost as it was entered; none of any other cost.
fn manual_of(kept: Option<&CostEntry>) -> Option<ManualCost> {
    kept.filter(|k| k.source == "manual").map(|k| ManualCost {
        mode: k.mode.clone(),
        amount: k.entered,
        currency: k.currency.clone(),
        energy_basis: k.energy_basis.clone(),
        kwh_billed: k.billed.map(|b| b.kwh),
    })
}

/// [`charge`] of a charge no input logged ([`super::not_logged`]).
fn not_logged(e: &Engine, c: &Car, id: u64) -> QResult<ChargeDetail> {
    let n = super::not_logged::by_id(e, c, id)?;
    let shown = Shown::new(e, c.id, None)?;
    let (start_ms, end_ms) = (n.charge.start_ms, n.charge.end_ms);
    let (prev, next) = charges_beside(e, c, &shown, (start_ms, id))?;
    let (drive_before, drive_after) = drives_beside(e, c.id, &shown, start_ms, Some(end_ms))?;
    let cost_breakdown = match &n.cost {
        Some(k) if n.typed() => entered(k, |grid| n.kwh(grid), 0.0),
        k => no_parts(k.as_ref()),
    };
    Ok(ChargeDetail {
        charge: n.view(e, c, &ctx(e, c)?)?,
        prev,
        next,
        drive_before,
        drive_after,
        cost_breakdown,
        manual_cost: manual_of(n.cost.as_ref()),
        energy_grid_kept_kwh: r(n.charge.energy_used_kwh, 3),
        gaps: Vec::new(),
        invoices: Vec::new(),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Curve {
    pub charge: String,
    /// `ac`, `dc` or null.
    pub kind: Option<&'static str>,
    pub t_ms: Vec<u64>,
    pub values: BTreeMap<String, Column>,
    pub step_ms: u64,
}

/// One field of a curve, a value (or null) per `t_ms`: numbers, or words (`limit_source`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Column {
    Numbers(Vec<Option<f64>>),
    Words(Vec<Option<&'static str>>),
}

impl Column {
    /// The column's length.
    pub fn len(&self) -> usize {
        match self {
            Column::Numbers(v) => v.len(),
            Column::Words(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The values of a column of numbers (none for words).
    pub fn numbers(&self) -> &[Option<f64>] {
        match self {
            Column::Numbers(v) => v,
            Column::Words(_) => &[],
        }
    }
}

/// Every field the curve takes. Those this server does not record yet come as a column of nulls.
pub const CURVE_FIELDS: &[&str] = &[
    "power_kw",
    "volts_v",
    "amps_a",
    "soc_pct",
    "usable_soc_pct",
    "battery_c",
    "range_km",
    "outside_c",
    "phases",
    "pilot_a",
    "ac_line_kw",
    "heater_kw",
    "dc_volts_v",
    "dc_amps_a",
    "ac_volts_v",
    "ac_amps_a",
    "limit_source",
];

/// The curve fields whose values are words, not numbers.
const WORD_FIELDS: &[&str] = &["limit_source"];

/// The fields asked for when none are named.
const DEFAULT_CURVE_FIELDS: &[&str] = &["power_kw", "soc_pct", "volts_v", "amps_a", "battery_c"];

/// The car's own samples' columns a curve field comes from (the pack side and the outside temperature).
fn sample_field(f: &str) -> Option<&'static str> {
    match f {
        "volts_v" => Some("battery_voltage_v"),
        "amps_a" => Some("battery_current_a"),
        "outside_c" => Some("outside_temp_c"),
        _ => None,
    }
}

/// `/cars/{car}/charges/{charge}/curve`: 1 Hz up to `max_points` (default 4000, 2 to 20000), coarser beyond (`step_ms`
/// says). `power_kw` is the charging power (positive); `volts_v` and `amps_a` the pack side; `dc_*` the DC
/// charger's output and `ac_*` the AC line at the inlet (each null on the other kind).
pub fn curve(e: &Engine, car: CarId, id: u64, fields: &[&str], max_points: Option<usize>) -> QResult<Scoped<Curve>> {
    let c = car_of(e, car)?;
    if super::not_logged::is_id(id) {
        let kind = super::not_logged::by_id(e, &c, id)?.charge.kind.map(kind_word);
        let mut values = BTreeMap::new();
        for f in curve_asked(fields, max_points)?.0 {
            let words = WORD_FIELDS.contains(&f);
            let empty = if words { Column::Words(Vec::new()) } else { Column::Numbers(Vec::new()) };
            values.insert(f.to_string(), empty);
        }
        return Ok(scoped(&c, Curve { charge: id.to_string(), kind, t_ms: Vec::new(), values, step_ms: 1000 }));
    }
    let ch: Charge = e.row_read(e.db().get(car, id)?.ok_or(QueryError::NotFound("no_such_charge"))?);
    let (fields, max) = curve_asked(fields, max_points)?;
    Ok(scoped(&c, charge_curve(e, &ch, &fields, max)?))
}

/// The most curves [`curves`] gives at once, and how many without `last`.
pub const MAX_CURVES: usize = 20;
const DEFAULT_CURVES: usize = 10;
/// How long before a period a charge may have begun and still reach into it: a slow one takes days.
const CURVES_LOOKBACK_MS: u64 = 7 * 86_400_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChargeCurve {
    pub charge: String,
    pub curve: Curve,
}

/// The curves of the newest charges that reach into a period, newest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Curves {
    pub items: Vec<ChargeCurve>,
}

/// `/cars/{car}/charging-stats/curves`: the curves of the newest `last` charges (default 10, at most [`MAX_CURVES`])
/// that reach into the period: ended after its start, or still going on, and started before its end (at most a week
/// before its start). Each curve is the one [`curve`] gives for the charge; one in a damaged file is left out.
pub fn curves(
    e: &Engine,
    car: CarId,
    period: &Period,
    fields: &[&str],
    max_points: Option<usize>,
    last: Option<usize>,
) -> QResult<Scoped<Curves>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let (fields, max) = curve_asked(fields, max_points)?;
    let last = last.unwrap_or(DEFAULT_CURVES);
    if !(1..=MAX_CURVES).contains(&last) {
        return Err(QueryError::bad("last", &format!("1 to {MAX_CURVES}")));
    }
    let live = ctx(e, &c)?.live;
    let shown = Shown::new(e, car, None)?;
    let mut picked: Vec<Charge> = Vec::new();
    each::<Charge>(e, car, a.saturating_sub(CURVES_LOOKBACK_MS), b, None, &shown, true, |ch| {
        if ch.end_ms > a || live == Some(ch.id) {
            picked.push(ch);
        }
        Ok(picked.len() < last)
    })?;
    let mut items = Vec::with_capacity(picked.len());
    for ch in &picked {
        let curve = match charge_curve(e, ch, &fields, max) {
            Err(err) if err.is_damage() => continue,
            curve => curve?,
        };
        items.push(ChargeCurve { charge: ch.id.to_string(), curve });
    }
    Ok(scoped(&c, Curves { items }))
}

/// The fields and the most points asked of a curve, checked (with neither: the default ones, 4000).
fn curve_asked<'a>(fields: &[&'a str], max_points: Option<usize>) -> QResult<(Vec<&'a str>, usize)> {
    let max = max_points.unwrap_or(4000);
    if !(2..=20_000).contains(&max) {
        return Err(QueryError::bad("max_points", "2 to 20000"));
    }
    let fields: Vec<&str> = if fields.is_empty() { DEFAULT_CURVE_FIELDS.to_vec() } else { fields.to_vec() };
    if let Some(bad) = fields.iter().find(|f| !CURVE_FIELDS.contains(f)) {
        return Err(QueryError::bad("fields", &format!("{bad} is not a curve field")));
    }
    Ok((fields, max))
}

/// The curve of a charge ([`curve`]), its fields and points already checked ([`curve_asked`]). Its points damaged fail;
/// samples that are damaged leave their own columns empty.
fn charge_curve(e: &Engine, ch: &Charge, fields: &[&str], max: usize) -> QResult<Curve> {
    let car = ch.car;
    let pts = costs::curve_of(e, car, ch)?;
    // seconds a point stands for, from the curve's span: at most `max` buckets from its first point
    let t0 = pts.first().map_or(0, |p| p.t_ms);
    let span_s = pts.last().map_or(0, |p| p.t_ms.saturating_sub(t0)) / 1000 + 1;
    let step = span_s.div_ceil(max as u64).max(1) * 1000;
    let mut t_ms = Vec::new();
    let mut picked: Vec<&ChargePoint> = Vec::new();
    let mut last_bucket = None;
    for p in &pts {
        let b = p.t_ms.saturating_sub(t0) / step;
        if last_bucket != Some(b) {
            last_bucket = Some(b);
            t_ms.push(p.t_ms);
            picked.push(p);
        }
    }
    // the samples' columns, each read at the curve's times (the newest sample within 30 s at or before)
    let wanted: Vec<&str> =
        fields.iter().filter_map(|f| sample_field(f)).collect::<BTreeSet<_>>().into_iter().collect();
    let mut from_samples: BTreeMap<&str, Vec<Option<f64>>> = BTreeMap::new();
    if !wanted.is_empty() && !t_ms.is_empty() {
        let to = ch.end_ms.max(ch.start_ms) + 1;
        let cols = e.fields_read_past_damage(car, ch.source, ch.start_ms, to, &wanted)?;
        for (name, col) in &cols.values {
            let mut out = Vec::with_capacity(t_ms.len());
            let mut i = 0usize;
            let mut have: Option<(u64, f64)> = None;
            for &t in &t_ms {
                while i < cols.t_ms.len() && cols.t_ms[i] <= t {
                    if let Some(v) = col.get(i).copied().flatten() {
                        have = Some((cols.t_ms[i], v));
                    }
                    i += 1;
                }
                out.push(have.filter(|(at, _)| t - at <= 30_000).map(|(_, v)| v));
            }
            if let Some(n) = wanted.iter().find(|w| **w == name.as_str()) {
                from_samples.insert(n, out);
            }
        }
    }
    // (the kind as listed: an inferred DC charge has DC columns too)
    let kind = kind_of(ch, &e.places()).kind;
    let (ac, dc) = (kind == Some(ChargeKind::Ac), kind == Some(ChargeKind::Dc));
    let mut values = BTreeMap::new();
    for f in fields {
        if WORD_FIELDS.contains(f) {
            // what sets the current (`station`, `cable`, `car`, `setting`): not decoded into the charge points yet,
            // so null at every point, as for a car that does not say
            values.insert((*f).to_string(), Column::Words(vec![None; picked.len()]));
            continue;
        }
        let col: Vec<Option<f64>> = if let Some(s) = sample_field(f) {
            let src = from_samples.get(s);
            (0..picked.len())
                .map(|i| {
                    let v = src.and_then(|c| c.get(i).copied().flatten());
                    match *f {
                        "volts_v" => r(v.filter(|v| *v >= super::series::PACK_MIN_V), 1),
                        "amps_a" => r(v.map(f64::abs), 1),
                        _ => r(v, 1),
                    }
                })
                .collect()
        } else {
            picked
                .iter()
                .map(|p| match *f {
                    // charging power, positive
                    "power_kw" => r(p.power_kw.map(f64::abs), 2),
                    "soc_pct" => r(p.soc, 1),
                    "battery_c" => r(p.battery_temp_c, 1),
                    "range_km" => r(p.range_km, 1),
                    "dc_volts_v" if dc => r(p.voltage_v, 1),
                    "dc_amps_a" if dc => r(p.current_a.map(f64::abs), 1),
                    "ac_volts_v" if ac => r(p.voltage_v, 1),
                    "ac_amps_a" if ac => r(p.current_a.map(f64::abs), 1),
                    _ => None,
                })
                .collect()
        };
        values.insert((*f).to_string(), Column::Numbers(col));
    }
    let kind = kind.map(kind_word);
    Ok(Curve { charge: ch.id.to_string(), kind, t_ms, values, step_ms: step })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KindStat {
    pub kwh: f64,
    pub ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PriceOf {
    pub currency: String,
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Prices {
    pub all: Vec<PriceOf>,
    pub ac: Vec<PriceOf>,
    pub dc: Vec<PriceOf>,
    pub basis: &'static str,
    /// Charges with a cost.
    pub priced: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CostPer100 {
    pub value: Vec<Money>,
    pub method: &'static str,
    pub distance_km: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Heatmap {
    pub start: Vec<Vec<u64>>,
    pub end: Vec<Vec<u64>>,
    pub rows: &'static str,
    pub columns: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Band {
    pub band: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Run {
    pub car: CarRef,
    pub charges: u64,
    pub start_ms: u64,
    pub min_start_soc_pct: Option<f64>,
    pub max_end_soc_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChargingStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub car: Option<CarRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    pub cars: Vec<CarRef>,
    pub count: u64,
    pub energy_added_kwh: f64,
    pub by_kind: BTreeMap<&'static str, KindStat>,
    pub cost_by_currency: Vec<Money>,
    /// As in [`Totals`]: they count in the energy and the costs, and in nothing that needs a time, a power or a price.
    pub charges_not_logged: u64,
    pub cost_not_logged_by_currency: Vec<Money>,
    pub price_per_kwh: Prices,
    /// The cost of the charges priced by a Supercharger invoice (Tesla's, or TeslaFi's cost of the session), per
    /// currency.
    pub supercharger_cost: Vec<Money>,
    pub cost_per_100km: CostPer100,
    pub start_bands: Vec<Band>,
    pub end_bands: Vec<Band>,
    pub heatmap: Heatmap,
    pub runs: Vec<Run>,
    pub share_above_80_pct: Option<f64>,
    pub share_below_20_pct: Option<f64>,
}

/// Runs kept at most (the newest).
pub const MAX_RUNS: usize = 1000;

/// Cost and the energy it is over, per currency.
#[derive(Default)]
struct PriceAcc(BTreeMap<String, (f64, f64)>);

impl PriceAcc {
    fn add(&mut self, v: &ChargeView) {
        let (Some(c), Some(p)) = (&v.cost, &v.price_per_kwh) else { return };
        let kwh = p.kwh.or(if p.basis == "grid" { v.energy_grid_kwh } else { v.energy_added_kwh });
        let e = self.0.entry(c.currency.clone()).or_default();
        e.0 += c.amount;
        e.1 += kwh.unwrap_or(0.0);
    }

    fn list(self) -> Vec<PriceOf> {
        self.0
            .into_iter()
            .map(|(currency, (cost, kwh))| PriceOf { currency, value: r((kwh > 0.0).then(|| cost / kwh), 4) })
            .collect()
    }
}

/// The band of a level a charge ended at. Closed at its top: a charge stopped at the usual 80 % is in `70-80`, and
/// only what went above 80 % (as `share_above_80_pct` counts) is in the bands over it. Start levels are the other way
/// round (20 % is in `20-30`, not below 20 %).
fn end_band(soc: f64) -> usize {
    ((soc / 10.0).ceil().max(1.0) as usize - 1).min(9)
}

fn bands(b: [u64; 10]) -> Vec<Band> {
    b.iter().enumerate().map(|(i, n)| Band { band: format!("{}-{}", i * 10, i * 10 + 10), count: *n }).collect()
}

/// `/charging-stats` for the cars given (`/cars/{car}/charging-stats` is one car): one pass over the charges (each
/// car oldest first), only tallies kept.
pub fn charging_stats(e: &Engine, cars: &[CarId], q: &ChargesQuery) -> QResult<ChargingStats> {
    let mut flt = Filter::new(e, q)?;
    flt.gaps = false;
    let (a, b) = q.period.bounds()?;
    let mut acc = Acc::default();
    let mut by_kind: BTreeMap<&'static str, KindStat> =
        ["ac", "dc", "unknown"].into_iter().map(|k| (k, KindStat { kwh: 0.0, ms: 0 })).collect();
    let (mut p_all, mut p_ac, mut p_dc) = (PriceAcc::default(), PriceAcc::default(), PriceAcc::default());
    let mut priced = 0u64;
    let mut supercharger: BTreeMap<String, f64> = BTreeMap::new();
    let mut start_bands = [0u64; 10];
    let mut end_bands = [0u64; 10];
    let mut heat_start = vec![vec![0u64; 24]; 7];
    let mut heat_end = vec![vec![0u64; 24]; 7];
    let (mut above, mut below, mut with_end, mut with_start) = (0u64, 0u64, 0u64, 0u64);
    let mut runs: VecDeque<Run> = VecDeque::new();
    // the run being followed (its car, the start of its last charge) and whether it counts yet
    let mut cur: Option<(Run, u64)> = None;
    each_view(e, cars, &flt, false, |c, _, v| {
        acc.add(&v);
        let k = by_kind.entry(v.kind.unwrap_or("unknown")).or_insert(KindStat { kwh: 0.0, ms: 0 });
        k.kwh += v.energy_added_kwh.unwrap_or(0.0);
        if v.flags.not_logged {
            return Ok(true);
        }
        k.ms += v.charging_ms.unwrap_or(0);
        if let Some(cost) = &v.cost {
            priced += 1;
            // priced by a Supercharger invoice (Tesla's, or the cost TeslaFi lists for the session)
            if cost.source == "tesla_invoice" || cost.source == "teslafi" {
                *supercharger.entry(cost.currency.clone()).or_default() += cost.amount;
            }
        }
        p_all.add(&v);
        match v.kind {
            Some("ac") => p_ac.add(&v),
            Some("dc") => p_dc.add(&v),
            _ => {}
        }
        let tz = e.day_zone(c);
        let (h, w) = crate::tz::hour_weekday(v.start_ms, tz);
        heat_start[w as usize][h as usize] += 1;
        if let Some(end) = v.end_ms {
            let (h, w) = crate::tz::hour_weekday(end, tz);
            heat_end[w as usize][h as usize] += 1;
        }
        if let Some(s) = v.start_soc_pct {
            start_bands[((s / 10.0).floor().max(0.0) as usize).min(9)] += 1;
            with_start += 1;
            below += u64::from(s < 20.0);
        }
        if let Some(s) = v.end_soc_pct {
            end_bands[end_band(s)] += 1;
            with_end += 1;
            above += u64::from(s > 80.0);
        }
        // runs: two or more charges of a car, each starting within a day of the one before
        let joins = cur
            .as_ref()
            .is_some_and(|(run, last)| run.car == CarRef(c.id) && v.start_ms.saturating_sub(*last) <= 86_400_000);
        if joins {
            if let Some((run, last)) = cur.as_mut() {
                run.charges += 1;
                run.min_start_soc_pct = min_opt(run.min_start_soc_pct, v.start_soc_pct);
                run.max_end_soc_pct = max_opt(run.max_end_soc_pct, v.end_soc_pct);
                *last = v.start_ms;
            }
        } else {
            close_run(&mut cur, &mut runs);
            cur = Some((
                Run {
                    car: CarRef(c.id),
                    charges: 1,
                    start_ms: v.start_ms,
                    min_start_soc_pct: v.start_soc_pct,
                    max_end_soc_pct: v.end_soc_pct,
                },
                v.start_ms,
            ));
        }
        Ok(true)
    })?;
    close_run(&mut cur, &mut runs);
    for k in by_kind.values_mut() {
        k.kwh = r(Some(k.kwh), 3).unwrap_or(0.0);
    }
    // the distance driven in the period, for the cost per 100 km
    let mut km = 0.0;
    for &car in cars {
        let shown = Shown::new(e, car, flt.source)?;
        each::<Drive>(e, car, a, b, flt.source, &shown, false, |d| {
            km += d.distance_km.unwrap_or(0.0);
            Ok(true)
        })?;
    }
    let totals = acc.totals();
    let cost_per_100km = CostPer100 {
        value: if km > 1.0 {
            totals
                .cost_by_currency
                .iter()
                .map(|m| Money {
                    currency: m.currency.clone(),
                    amount: (m.amount / km * 100.0 * 100.0).round() / 100.0,
                })
                .collect()
        } else {
            Vec::new()
        },
        method: "cost of the charges in the period over the distance driven in it",
        distance_km: r(Some(km), 1),
    };
    Ok(ChargingStats {
        car: None,
        time_zone: None,
        cars: cars.iter().map(|&c| CarRef(c)).collect(),
        count: totals.count,
        energy_added_kwh: totals.energy_added_kwh,
        by_kind,
        cost_by_currency: totals.cost_by_currency,
        charges_not_logged: totals.charges_not_logged,
        cost_not_logged_by_currency: totals.cost_not_logged_by_currency,
        price_per_kwh: Prices {
            all: p_all.list(),
            ac: p_ac.list(),
            dc: p_dc.list(),
            basis: "the energy billed (Supercharger invoices, or as entered), else grid energy where measured (AC), else the energy into the pack",
            priced,
        },
        supercharger_cost: money(supercharger),
        cost_per_100km,
        start_bands: bands(start_bands),
        end_bands: bands(end_bands),
        heatmap: Heatmap {
            start: heat_start,
            end: heat_end,
            rows: "weekday, Monday first",
            columns: "hour, local time",
        },
        runs: runs.into_iter().collect(),
        share_above_80_pct: r((with_end > 0).then(|| above as f64 / with_end as f64 * 100.0), 1),
        share_below_20_pct: r((with_start > 0).then(|| below as f64 / with_start as f64 * 100.0), 1),
    })
}

/// `/cars/{car}/charging-stats`: [`charging_stats`] for one car, with the car and its time zone.
pub fn car_charging_stats(e: &Engine, car: CarId, q: &ChargesQuery) -> QResult<ChargingStats> {
    let c = car_of(e, car)?;
    let mut s = charging_stats(e, &[car], q)?;
    s.car = Some(CarRef(car));
    s.time_zone = Some(e.day_zone_name(&c));
    Ok(s)
}

/// Ends the run being followed: kept when it has two charges or more (the newest [`MAX_RUNS`]).
fn close_run(cur: &mut Option<(Run, u64)>, runs: &mut VecDeque<Run>) {
    if let Some((run, _)) = cur.take()
        && run.charges >= 2
    {
        runs.push_back(run);
        if runs.len() > MAX_RUNS {
            runs.pop_front();
        }
    }
}

fn min_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

fn max_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlaceStat {
    /// The saved place's id, or null for a spot that is not one.
    pub place: Option<String>,
    pub label: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub sessions: u64,
    pub energy_added_kwh: f64,
    pub cost_by_currency: Vec<Money>,
    /// How many of `sessions` no input logged, and their part of `cost_by_currency` ([`super::not_logged`]).
    pub charges_not_logged: u64,
    pub cost_not_logged_by_currency: Vec<Money>,
    /// Over the grid energy where known, else the energy into the pack, of the charges whose energy is known; null with
    /// more than one currency.
    pub price_per_kwh: Option<f64>,
    /// The saved place's price in force today (null for a spot that is no saved place, or a place with no price).
    pub place_price: Option<super::places::Price>,
    /// Who set it: `typed`, or `invoice` (worked out from Supercharger invoices).
    pub price_source: Option<crate::placing::PriceSource>,
    pub cars: Vec<CarRef>,
}

/// A page of `/charging-stats/places`, with the cars it covers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlacesPage {
    pub cars: Vec<CarRef>,
    pub items: Vec<PlaceStat>,
    pub next: Option<String>,
}

/// One spot of `/charging-stats/places` while it is summed.
struct Spot {
    stat: PlaceStat,
    /// Where the label of a spot at no saved place came from: the surest name among its charges wins, the newest of
    /// those when several are as sure, so the label does not hang on which charge there is the oldest.
    named: NameFrom,
    cost: BTreeMap<String, f64>,
    cost_not_logged: BTreeMap<String, f64>,
    /// The cost of the charges whose energy is known, and that energy: the price per kWh is over them alone.
    basis_cost: f64,
    basis_kwh: f64,
    cars: BTreeSet<CarId>,
}

/// `/charging-stats/places`: where the cars charged, by saved place, else by position (about 100 m), never by
/// address text. Charges with neither are left out. `sort=energy|cost|sessions`, most first.
pub fn charging_places(
    e: &Engine,
    cars: &[CarId],
    q: &ChargesQuery,
    sort: Option<&str>,
    paging: &Paging,
) -> QResult<PlacesPage> {
    let sort = sort.filter(|s| !s.is_empty()).unwrap_or("energy");
    if !["energy", "cost", "sessions"].contains(&sort) {
        return Err(QueryError::bad("sort", "energy, cost or sessions"));
    }
    let mut flt = Filter::new(e, q)?;
    flt.gaps = false;
    let places = e.places();
    let mut by: BTreeMap<String, Spot> = BTreeMap::new();
    each_view(e, cars, &flt, false, |c, _, v| {
        let (key, place, label, lat, lon, named) = match (&v.place, &v.position) {
            (Some(p), _) => {
                let centre = super::parse_place(&p.id).and_then(|id| places.get(id)).map(|pl| (pl.lat, pl.lon));
                let (lat, lon) = match (centre, &v.position) {
                    (Some((a, b)), _) => (Some(a), Some(b)),
                    (None, Some(pos)) => (Some(pos.lat), Some(pos.lon)),
                    (None, None) => (None, None),
                };
                (format!("#place {}", p.id), Some(p.id.clone()), Some(p.name.clone()), lat, lon, NameFrom::None)
            }
            (None, Some(pos)) => {
                let (la, lo) = ((pos.lat * 1000.0).round() / 1000.0, (pos.lon * 1000.0).round() / 1000.0);
                let label = v.address.short.clone().unwrap_or_else(|| format!("{la:.3}, {lo:.3}"));
                (format!("#at {la:.3},{lo:.3}"), None, Some(label), Some(pos.lat), Some(pos.lon), v.name_from)
            }
            (None, None) => return Ok(true),
        };
        let s = by.entry(key).or_insert_with(|| Spot {
            named,
            stat: PlaceStat {
                place,
                label: label.clone(),
                lat: r(lat, 6),
                lon: r(lon, 6),
                sessions: 0,
                energy_added_kwh: 0.0,
                cost_by_currency: Vec::new(),
                charges_not_logged: 0,
                cost_not_logged_by_currency: Vec::new(),
                price_per_kwh: None,
                place_price: None,
                price_source: None,
                cars: Vec::new(),
            },
            cost: BTreeMap::new(),
            cost_not_logged: BTreeMap::new(),
            basis_cost: 0.0,
            basis_kwh: 0.0,
            cars: BTreeSet::new(),
        });
        // (charges come oldest first: a later one named as surely names the spot as it is called now)
        if s.stat.place.is_none() && named >= s.named {
            s.named = named;
            s.stat.label = label;
        }
        s.stat.sessions += 1;
        s.stat.charges_not_logged += u64::from(v.flags.not_logged);
        s.stat.energy_added_kwh += v.energy_added_kwh.unwrap_or(0.0);
        s.cars.insert(c.id);
        if let Some(cost) = &v.cost {
            *s.cost.entry(cost.currency.clone()).or_default() += cost.amount;
            if v.flags.not_logged {
                *s.cost_not_logged.entry(cost.currency.clone()).or_default() += cost.amount;
            }
            // (the energy its price is over: the kWh billed, the grid's it keeps or the pack's, which can be another
            // figure than the grid energy shown)
            let over = v.price_per_kwh.as_ref().and_then(|p| p.kwh);
            if !v.flags.not_logged
                && let Some(kwh) = over.or(v.energy_grid_kwh).or(v.energy_added_kwh).filter(|k| *k > 0.0)
            {
                s.basis_cost += cost.amount;
                s.basis_kwh += kwh;
            }
        }
        Ok(true)
    })?;
    let items: Vec<(String, PlaceStat)> = by
        .into_iter()
        .map(|(key, s)| {
            let mut st = s.stat;
            st.price_per_kwh = r((s.cost.len() == 1 && s.basis_kwh > 0.0).then(|| s.basis_cost / s.basis_kwh), 4);
            st.energy_added_kwh = r(Some(st.energy_added_kwh), 3).unwrap_or(0.0);
            st.cost_by_currency = money(s.cost);
            st.cost_not_logged_by_currency = money(s.cost_not_logged);
            st.cars = s.cars.into_iter().map(CarRef).collect();
            if let Some(id) = st.place.as_deref().and_then(super::parse_place) {
                let zone = places.extra(id).and_then(|x| x.time_zone.as_deref());
                if let Some(d) = places.price_on(id, &super::places::today(zone)) {
                    st.place_price = Some(d.price.clone());
                    st.price_source = Some(d.source);
                }
            }
            (key, st)
        })
        .collect();
    let sig = format!("charging-places|{cars:?}|{q:?}|{sort}");
    let page = paginate(
        items,
        |(key, s)| {
            let k = match sort {
                "cost" => s.cost_by_currency.iter().map(|m| m.amount).sum(),
                "sessions" => s.sessions as f64,
                _ => s.energy_added_kwh,
            };
            // the key last: two spots may share a name and a figure, and a page must not skip one
            (k, format!("#{}\u{1f}{key}", s.label.clone().unwrap_or_default()))
        },
        true,
        &sig,
        paging,
        false,
    )?;
    Ok(PlacesPage {
        cars: cars.iter().map(|&c| CarRef(c)).collect(),
        items: page.items.into_iter().map(|(_, s)| s).collect(),
        next: page.next,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DcPoint {
    /// The whole percent.
    pub soc_pct: i64,
    pub power_kw: f64,
    pub battery_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DcSession {
    pub charge: String,
    pub label: String,
    pub start_ms: u64,
    /// Shared with the session's points kept in memory ([`dc_points`]), so a kept answer holds no copy of them.
    pub points: Arc<Vec<DcPoint>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MedianPoint {
    pub soc_pct: i64,
    pub power_kw: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DcCurve {
    pub median: Vec<MedianPoint>,
    pub sessions: Vec<DcSession>,
    /// The DC sessions that match (the period and the places), also those past [`MAX_DC_SESSIONS`].
    pub total: u64,
    /// The start of the oldest of them (null with none).
    pub since_ms: Option<u64>,
    /// With a marked period: how many of them start in it, also those not sent (null without one).
    pub in_period_total: Option<u64>,
}

/// DC sessions sent at most (the newest that match); with a marked period, as many more of its newest.
pub const MAX_DC_SESSIONS: usize = 200;

/// The name a DC session's points are kept under, in memory (one group per car: [`Engine::grouped`]) and in the
/// key/value store ([`super::dayparts::NS`], `car/<id>/dc-curve/<key>`).
const DC_POINTS: &str = "dc-curve";

/// The name a whole [`DcCurve`] answer is kept under in memory ([`Engine::kept_answer`]).
const DC_CURVE: &str = "dc-curve-answer";

/// A period that ends this close to now (a page's "this year" sends its own now, a new one each load) is kept as one
/// that goes on, so one kept answer serves every load; a session started since still changes the answer's stamp.
/// Within one version of the car's charges, an answer made for an end a little before now is sent for any end up to
/// now: harmless, as a session written since moves that version on. The mark's end is the same.
const DC_NOW_SLACK_MS: u64 = 5 * 60_000;

/// The edges of a period and a mark are keyed to the minute, so a rolling period ("the last 7 days", a new start each
/// load) reloaded within the minute is sent the kept answer. While the car's charges stay the same, one made for an
/// edge up to a minute off can be sent: a session starting in that minute can be in or out of it.
const DC_KEY_MS: u64 = 60_000;

/// What a DC session's points are worked out by: a change of it makes every kept session's points again (2: the
/// readings with no power before and after the charging are left out; 3: the values no car can have are too).
const DC_POINTS_RULES: u32 = 3;

/// What a charge curve's stamp is worked out by ([`CurveStamps::of`]), and how the curve is read (2: without the values
/// no charge can have).
const CURVE_STAMP_RULES: u32 = 2;

/// A charge's power up to this (kW) is no charging: the readings while it starts and once it stopped.
const NO_POWER_KW: f64 = 0.05;

/// A DC session's point as kept (its figures to the last bit).
#[derive(serde::Serialize, serde::Deserialize)]
struct KeptDcPoint {
    soc_pct: i64,
    #[serde(with = "super::dayparts::exact")]
    power_kw: f64,
    #[serde(with = "super::dayparts::exact_opt")]
    battery_c: Option<f64>,
}

#[cfg(test)]
thread_local! {
    /// DC sessions whose points this thread read from the charge's curve (not kept ones).
    static DC_POINTS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// [`DcCurve`] answers this thread worked out (not kept ones).
    static DC_CURVES_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Times this thread listed a car's DC sessions and stamped their curves ([`dc_sessions`]).
    static DC_LISTS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The day stamps of each source's charge curves ([`db::Db::day_stamps`]), read once per answer and only for the
/// sources a session needs.
#[derive(Default)]
pub(crate) struct CurveStamps(Vec<(Source, BTreeMap<u64, u64>)>);

impl CurveStamps {
    /// A stamp of a charge's points: its span and the files of the days it meets.
    pub(crate) fn of(&mut self, e: &Engine, car: CarId, ch: &Charge) -> QResult<u64> {
        use std::hash::{Hash, Hasher};
        let i = match self.0.iter().position(|(s, _)| *s == ch.source) {
            Some(i) => i,
            None => {
                // (a damaged month's pack costs the charges in it alone: their points then do not read)
                let days = e.db().day_stamps_past_damage::<ChargePoint>(car, ch.source)?;
                self.0.push((ch.source, days.into_iter().collect()));
                self.0.len() - 1
            }
        };
        let day = super::dayparts::DAY;
        let end = ch.end_ms.max(ch.start_ms);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (CURVE_STAMP_RULES, ch.start_ms, end).hash(&mut h);
        for (d, st) in self.0[i].1.range(ch.start_ms / day * day..=end) {
            (d, st).hash(&mut h);
        }
        if ch.source.is_imported() {
            crate::guarding::IMPORTS_JUDGED.hash(&mut h);
        }
        Ok(h.finish())
    }
}

/// A DC session's points, one per whole percent (the mean power over it, the battery temperature at its end): kept
/// per session with a stamp of its span and of its curve's files, so a session is read from its curve again only
/// once it changed; else from memory (all of a car's sessions as one entry), or from the key/value store (also after
/// a restart). `stamp` is [`CurveStamps::of`] the charge. A session whose curve is damaged has none, which is not kept.
fn dc_points(e: &Engine, car: CarId, ch: &Charge, stamp: u64) -> QResult<Arc<Vec<DcPoint>>> {
    let stamp = crate::memo::key(&(DC_POINTS_RULES, stamp));
    let key = super::dayparts::key_of(&[&ch.source, &ch.id]);
    if let Some(p) = e.grouped::<Vec<DcPoint>>(car, DC_POINTS, key, stamp) {
        return Ok(p);
    }
    let kv_key = format!("car/{car}/{DC_POINTS}/{key}");
    let points = match super::dayparts::read_kept::<Vec<KeptDcPoint>>(e, &kv_key, stamp) {
        Some(kept) => kept
            .into_iter()
            .map(|p| DcPoint { soc_pct: p.soc_pct, power_kw: p.power_kw, battery_c: p.battery_c })
            .collect(),
        None => {
            #[cfg(test)]
            DC_POINTS_MADE.with(|n| n.set(n.get() + 1));
            let curve = match costs::curve_of(e, car, ch).map_err(QueryError::from) {
                Err(err) if err.is_damage() => return Ok(Arc::default()),
                curve => curve?,
            };
            let points = dc_points_of(&curve);
            let kept: Vec<KeptDcPoint> = points
                .iter()
                .map(|p| KeptDcPoint { soc_pct: p.soc_pct, power_kw: p.power_kw, battery_c: p.battery_c })
                .collect();
            super::dayparts::write_kept(e, &kv_key, stamp, &kept);
            points
        }
    };
    let bytes = dc_points_bytes(&points);
    let points = Arc::new(points);
    e.keep_grouped(car, DC_POINTS, key, stamp, points.clone(), bytes);
    Ok(points)
}

/// About how much memory a session's points take, kept.
fn dc_points_bytes(points: &[DcPoint]) -> usize {
    std::mem::size_of_val(points) + std::mem::size_of::<Vec<DcPoint>>() + 64
}

/// A curve's points, one per whole percent: the mean power over it and the battery temperature at its end. Only the
/// readings that charge count: a session that ends holds its last percent with no power, which is not how fast the car
/// charges there.
fn dc_points_of(curve: &[ChargePoint]) -> Vec<DcPoint> {
    let mut points: Vec<DcPoint> = Vec::new();
    let mut cur: Option<(i64, f64, u32, Option<f64>)> = None;
    let point = |(at, sum, n, temp): (i64, f64, u32, Option<f64>)| DcPoint {
        soc_pct: at,
        power_kw: r(Some(sum / f64::from(n)), 1).unwrap_or(0.0),
        battery_c: r(temp, 1),
    };
    for p in curve {
        let (Some(soc), Some(kw)) = (p.soc, p.power_kw) else { continue };
        if kw.abs() <= NO_POWER_KW {
            continue;
        }
        let pct = soc.floor() as i64;
        match &mut cur {
            Some((at, sum, n, temp)) if *at == pct => {
                *sum += kw.abs();
                *n += 1;
                *temp = p.battery_temp_c.or(*temp);
            }
            _ => {
                if let Some(c) = cur.take() {
                    points.push(point(c));
                }
                cur = Some((pct, kw.abs(), 1, p.battery_temp_c));
            }
        }
    }
    if let Some(c) = cur {
        points.push(point(c));
    }
    points
}

/// `/cars/{car}/charging-stats/dc-curve`: each DC charge's power by battery percent (one point per whole percent:
/// the mean power over it, the battery temperature at its end), and the median of those per percent over every
/// session that matches. The newest [`MAX_DC_SESSIONS`] sessions of the period (all of the car's history when it has
/// no edges) are sent, at most about 100 points each, with how many sessions match in all and since when. A `mark`
/// (the page's period while the curve shows all time) also sends up to as many more of its own newest sessions, so
/// they never go missing behind newer ones, and counts how many of the sessions start in it. A session's points are
/// kept ([`dc_points`]), so all of a car's history reads only the sessions that changed, and the whole answer is kept
/// too: while the car's charges and charge points (and the places and settings) stay the same it is sent again as it
/// is, without listing the car's charges, also while the car streams samples or writes drives; once they moved on,
/// the car's DC sessions are listed and their curves' stamps worked out ([`dc_sessions`]), and the kept answer is
/// still sent while those and the places they are at are the same.
pub fn dc_curve(
    e: &Engine,
    car: CarId,
    period: &Period,
    places: Option<&str>,
    mark: Option<&Period>,
) -> QResult<Scoped<DcCurve>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let mark = mark.map(Period::bounds).transpose()?;
    let x = ctx(e, &c)?;
    let want = super::drives::place_list(places, &x.places)?;
    let shown = Shown::new(e, car, None)?;
    let soon = crate::now_ms().saturating_sub(DC_NOW_SLACK_MS);
    let open = |end: u64| if end >= soon { u64::MAX } else { end / DC_KEY_MS };
    let at = |start: u64| start / DC_KEY_MS;
    // (the sessions' names follow the invoices matched and the town list: a change to either is a new answer)
    let names = (e.invoice_stamp(), super::towns::list_key(e));
    let extra = crate::memo::key(&(at(a), open(b), &want, mark.map(|(ma, mb)| (at(ma), open(mb))), shown.key(), names));
    let body = e.kept_answer(
        car,
        DC_CURVE,
        crate::memo::On::Charges,
        extra,
        || dc_sessions(e, car, (a, b), &x, want.as_deref(), &shown),
        |list| {
            let c = dc_curve_of(e, car, list, mark)?;
            let bytes = dc_curve_bytes(&c);
            Ok((c, bytes))
        },
    )?;
    Ok(scoped(&c, body.as_ref().clone()))
}

/// About how much memory a kept [`DcCurve`] takes: its sessions' points counted in full, though they are shared with
/// the points kept per session, which may have let them go.
fn dc_curve_bytes(c: &DcCurve) -> usize {
    let sessions: usize = c
        .sessions
        .iter()
        .map(|s| std::mem::size_of::<DcSession>() + s.charge.len() + s.label.len() + dc_points_bytes(&s.points))
        .sum();
    std::mem::size_of::<DcCurve>() + std::mem::size_of_val(c.median.as_slice()) + sessions
}

/// A DC session that matches, with what its label says and its points' stamp ([`CurveStamps::of`]).
struct DcListed {
    ch: Charge,
    label: String,
    stamp: u64,
}

/// The car's DC sessions in `[a, b)` at the places `want` names (any without), newest first, and a stamp of them: of
/// each one's row, its points' stamp, the place it is at and its label, so it changes once any of them is built again
/// (a rebuild, an import, a key's data moved to or from the car), its curve is written, a place moves or is renamed,
/// or it is named otherwise (an invoice matched to it, a town list read: [`fallback_name`]).
fn dc_sessions(
    e: &Engine,
    car: CarId,
    (a, b): (u64, u64),
    x: &Ctx,
    want: Option<&[u32]>,
    shown: &Shown,
) -> QResult<(u64, Vec<DcListed>)> {
    use std::hash::{Hash, Hasher};
    #[cfg(test)]
    DC_LISTS_MADE.with(|n| n.set(n.get() + 1));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut list = Vec::new();
    let mut stamps = CurveStamps::default();
    let places = &*x.places;
    each::<Charge>(e, car, a, b, None, shown, true, |ch| {
        if kind_of(&ch, places).kind != Some(ChargeKind::Dc) {
            return Ok(true);
        }
        let here = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon));
        if let Some(ps) = want
            && !here.is_some_and(|p| ps.contains(&p.id))
        {
            return Ok(true);
        }
        let stamp = stamps.of(e, car, &ch)?;
        let named = match (here, &ch.address) {
            (Some(p), _) => Some(p.name.clone()),
            (None, Some(s)) => Some(s.clone()),
            (None, None) => fallback_name(e, car, &ch, &x.towns)?,
        };
        let label = named.unwrap_or_else(|| "Fast charger".to_string());
        (crate::memo::key(&ch), stamp, here.map(|p| p.id), &label).hash(&mut h);
        list.push(DcListed { ch, label, stamp });
        Ok(true)
    })?;
    list.len().hash(&mut h);
    Ok((h.finish(), list))
}

/// The curve of the DC sessions [`dc_sessions`] listed (newest first), with `mark` (see [`dc_curve`]).
fn dc_curve_of(e: &Engine, car: CarId, list: Vec<DcListed>, mark: Option<(u64, u64)>) -> QResult<DcCurve> {
    #[cfg(test)]
    DC_CURVES_MADE.with(|n| n.set(n.get() + 1));
    let mut sessions = Vec::new();
    let (mut total, mut since_ms, mut marked, mut extra) = (0u64, None, 0u64, 0usize);
    let mut by_pct: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
    for DcListed { ch, label, stamp } in list {
        // newest first: every session counts and goes into the median; the newest are sent, and past them as many
        // more of the marked period's newest
        total += 1;
        since_ms = Some(ch.start_ms);
        let in_mark = mark.is_some_and(|(ma, mb)| ch.start_ms >= ma && ch.start_ms < mb);
        marked += u64::from(in_mark);
        let points = dc_points(e, car, &ch, stamp)?;
        for p in points.iter() {
            by_pct.entry(p.soc_pct).or_default().push(p.power_kw);
        }
        let send = if total as usize <= MAX_DC_SESSIONS {
            true
        } else if in_mark && extra < MAX_DC_SESSIONS {
            extra += 1;
            true
        } else {
            false
        };
        if send {
            sessions.push(DcSession { charge: ch.id.to_string(), label, start_ms: ch.start_ms, points });
        }
    }
    sessions.reverse();
    let median = by_pct
        .into_iter()
        .map(|(pct, mut v)| {
            v.sort_by(f64::total_cmp);
            let m = if v.len() % 2 == 1 {
                v.get(v.len() / 2).copied()
            } else {
                v.get(v.len() / 2 - 1).zip(v.get(v.len() / 2)).map(|(a, b)| (a + b) / 2.0)
            };
            MedianPoint { soc_pct: pct, power_kw: r(m, 1) }
        })
        .collect();
    let in_period_total = mark.map(|_| marked);
    Ok(DcCurve { median, sessions, total, since_ms, in_period_total })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const DAY_MS: u64 = 86_400_000;
    /// 2026-01-01T00:00:00Z.
    const T0: u64 = 1_767_225_600_000;

    /// An engine with two made-up cars, doing no work of its own.
    fn two_cars() -> (Engine, CarId, CarId, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let mut ids = Vec::new();
        for name in ["First", "Second"] {
            let car = db
                .create_car(Car {
                    id: 0,
                    name: name.into(),
                    vehicle_keys: Vec::new(),
                    preferred_key: None,
                    vin: None,
                    profile_setting: None,
                    time_zone: "UTC".into(),
                    time_zone_typed: Some(true),
                    efficiency_wh_km: None,
                    created_ms: T0,
                    inputs: Default::default(),
                })
                .unwrap();
            ids.push(car.id);
        }
        let store = ingest::Store::new(data.join("can"), v);
        let engine = Engine::new(db, store, crate::Options::default());
        (engine, ids[0], ids[1], dir)
    }

    /// A DC charge of `car` from `start` for half an hour, 20 % to 50 %, at `kw` all along (a point a minute).
    fn dc_charge(e: &Engine, car: CarId, start: u64, kw: f64) -> Charge {
        let ch = Charge {
            id: timeline::charge_id(car, start),
            car,
            start_ms: start,
            end_ms: start + 30 * 60_000,
            position: None,
            place: None,
            address: None,
            kind: Some(ChargeKind::Dc),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(25.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(20.0),
            end_soc: Some(50.0),
            start_range_km: None,
            end_range_km: None,
            power_max_kw: Some(kw),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: Source::Live,
            inputs: Default::default(),
            rules_version: timeline::RULES_VERSION,
        };
        e.db().upsert(car, std::slice::from_ref(&ch)).unwrap();
        dc_points_written(e, &ch, kw);
        ch
    }

    fn dc_points_written(e: &Engine, ch: &Charge, kw: f64) {
        let pts: Vec<ChargePoint> = (0..=30u64)
            .map(|i| ChargePoint {
                t_ms: ch.start_ms + i * 60_000,
                power_kw: Some(kw),
                soc: Some(20.0 + i as f64),
                battery_temp_c: Some(30.0),
                ..ChargePoint::default()
            })
            .collect();
        e.db().write_points(ch.car, ch.source, ch.start_ms, ch.end_ms + 1, &pts).unwrap();
    }

    fn made() -> usize {
        DC_POINTS_MADE.with(std::cell::Cell::get)
    }

    #[test]
    fn the_curves_of_a_period_are_those_of_its_newest_charges_each_as_read_alone() {
        let (e, car, other, _dir) = two_cars();
        let from = T0 + 10 * DAY_MS;
        dc_charge(&e, car, from - DAY_MS, 90.0); // over before the period
        let into = dc_charge(&e, car, from - 10 * 60_000, 100.0); // began before it, ended in it
        let first = dc_charge(&e, car, from + DAY_MS, 110.0);
        let last = dc_charge(&e, car, from + 2 * DAY_MS, 120.0);
        dc_charge(&e, car, from + 5 * DAY_MS, 130.0); // after it
        dc_charge(&e, other, from + DAY_MS, 140.0); // the other car's
        let per = Period::new(Some(from), Some(from + 3 * DAY_MS));
        let fields = ["power_kw", "volts_v"];
        let ids = |c: &Curves| c.items.iter().map(|i| i.charge.clone()).collect::<Vec<_>>();

        let all = curves(&e, car, &per, &fields, Some(10), None).unwrap().body;
        assert_eq!(ids(&all), [last.id.to_string(), first.id.to_string(), into.id.to_string()]);
        for (i, ch) in all.items.iter().zip([&last, &first, &into]) {
            assert_eq!(i.curve, curve(&e, car, ch.id, &fields, Some(10)).unwrap().body);
        }
        let two = curves(&e, car, &per, &fields, Some(10), Some(2)).unwrap().body;
        assert_eq!(two.items, all.items[..2]);
        // the rules of one curve hold here too
        assert!(curves(&e, car, &per, &["nope"], None, None).is_err());
        assert!(curves(&e, car, &per, &fields, Some(1), None).is_err());
        assert!(curves(&e, car, &per, &fields, None, Some(0)).is_err());
        assert!(curves(&e, car, &per, &fields, None, Some(MAX_CURVES + 1)).is_err());
        assert!(curves(&e, 999, &per, &fields, None, None).is_err());
    }

    #[test]
    fn the_dc_curve_of_all_time_has_every_session_of_the_car_and_reads_each_once() {
        let (e, car, other, _dir) = two_cars();
        let old = dc_charge(&e, car, T0 + DAY_MS, 120.0);
        let new = dc_charge(&e, car, T0 + 60 * DAY_MS, 150.0);
        let theirs = dc_charge(&e, other, T0 + 30 * DAY_MS, 90.0);
        let ids = |d: &DcCurve| d.sessions.iter().map(|s| s.charge.clone()).collect::<Vec<_>>();

        // all time (no edges): both of the car's sessions, oldest first, none of the other car's
        let all = dc_curve(&e, car, &Period::all(), None, None).unwrap().body;
        assert_eq!(ids(&all), [old.id.to_string(), new.id.to_string()]);
        assert!(!ids(&all).contains(&theirs.id.to_string()));
        assert_eq!((all.total, all.since_ms), (2, Some(old.start_ms)));
        assert_eq!(all.sessions[0].points.len(), 31);
        assert_eq!(all.sessions[1].points[0].power_kw, 150.0);
        assert_eq!(made(), 2);

        // a period of the newest month: only the new session, read from what was kept
        let month = Period::new(Some(T0 + 45 * DAY_MS), Some(T0 + 75 * DAY_MS));
        let some = dc_curve(&e, car, &month, None, None).unwrap().body;
        assert_eq!(ids(&some), [new.id.to_string()]);
        assert_eq!((some.total, some.since_ms), (1, Some(new.start_ms)));
        assert_eq!(made(), 2, "a kept session is not read again");

        // asked again, and after a restart (kept in the key/value store): the same answer, nothing read again
        assert_eq!(dc_curve(&e, car, &Period::all(), None, None).unwrap().body, all);
        e.forget_stamped();
        assert_eq!(dc_curve(&e, car, &Period::all(), None, None).unwrap().body, all);
        assert_eq!(made(), 2, "the kept sessions are read from the store");

        // the old session's curve is written again: only it is read again, with its new figures
        dc_points_written(&e, &old, 60.0);
        let again = dc_curve(&e, car, &Period::all(), None, None).unwrap().body;
        assert_eq!(made(), 3);
        assert_eq!(again.sessions[0].points[0].power_kw, 60.0);
        assert_eq!(again.sessions[1], all.sessions[1]);

        // the other car's curve has only its own session
        let theirs_all = dc_curve(&e, other, &Period::all(), None, None).unwrap().body;
        assert_eq!(ids(&theirs_all), [theirs.id.to_string()]);
    }

    #[test]
    fn past_the_newest_sessions_the_median_has_every_one_and_an_old_marked_period_keeps_its_own() {
        let (e, car, _other, _dir) = two_cars();
        // a session a day, each at its own power: the n-th at n kW
        let n = MAX_DC_SESSIONS + 60;
        let all: Vec<Charge> = (0..n).map(|i| dc_charge(&e, car, T0 + i as u64 * DAY_MS, (i + 1) as f64)).collect();
        let ids = |d: &DcCurve| d.sessions.iter().map(|s| s.charge.clone()).collect::<Vec<_>>();
        let id = |i: usize| all[i].id.to_string();
        let median_at = |d: &DcCurve, pct: i64| d.median.iter().find(|m| m.soc_pct == pct).and_then(|m| m.power_kw);

        // no mark: the newest 200 are sent, oldest first; the median is of all 260 (1..=260 kW), not the newest 200
        let plain = dc_curve(&e, car, &Period::all(), None, None).unwrap().body;
        assert_eq!(ids(&plain), (n - MAX_DC_SESSIONS..n).map(id).collect::<Vec<_>>());
        assert_eq!((plain.total, plain.since_ms, plain.in_period_total), (n as u64, Some(T0), None));
        assert_eq!(median_at(&plain, 30), Some(130.5));

        // an old marked period (days 10 to 19, all past the newest 200): its sessions are sent too, and counted
        let old = Period::new(Some(T0 + 10 * DAY_MS), Some(T0 + 20 * DAY_MS));
        let marked = dc_curve(&e, car, &Period::all(), None, Some(&old)).unwrap().body;
        let want: Vec<String> = (10..20).chain(n - MAX_DC_SESSIONS..n).map(id).collect();
        assert_eq!(ids(&marked), want);
        assert_eq!((marked.total, marked.in_period_total), (n as u64, Some(10)));
        assert_eq!(marked.median, plain.median, "the mark changes what is sent, not the median");

        // a marked period among the newest: nothing more to send
        let new = Period::new(Some(T0 + (n as u64 - 5) * DAY_MS), None);
        let recent = dc_curve(&e, car, &Period::all(), None, Some(&new)).unwrap().body;
        assert_eq!(ids(&recent), ids(&plain));
        assert_eq!(recent.in_period_total, Some(5));

        // a mark of all time: as many more as the 60 left, at most 200 more
        let every = dc_curve(&e, car, &Period::all(), None, Some(&Period::all())).unwrap().body;
        assert_eq!(every.sessions.len(), n);
        assert_eq!(every.in_period_total, Some(n as u64));
    }

    #[test]
    fn the_dc_curve_answer_is_kept_until_a_dc_session_of_the_car_changes() {
        let (e, car, other, _dir) = two_cars();
        let one = dc_charge(&e, car, T0 + DAY_MS, 120.0);
        let curves = || DC_CURVES_MADE.with(std::cell::Cell::get);
        let start = curves();
        let all = || dc_curve(&e, car, &Period::all(), None, None).unwrap().body;
        let month = Period::new(Some(T0), Some(T0 + 30 * DAY_MS));
        let first = all();
        let some = dc_curve(&e, car, &month, None, None).unwrap().body;
        assert_eq!(curves(), start + 2);

        // asked again and the span toggled back and forth: the kept answers, nothing worked out again
        assert_eq!(all(), first);
        assert_eq!(dc_curve(&e, car, &month, None, None).unwrap().body, some);
        assert_eq!(all(), first);
        assert_eq!(curves(), start + 2);

        // the car's data moves on but none of its DC sessions does (an AC charge), nor for the other car's: still kept
        let ac = Charge {
            id: timeline::charge_id(car, T0 + 10 * DAY_MS),
            start_ms: T0 + 10 * DAY_MS,
            end_ms: T0 + 10 * DAY_MS + 3_600_000,
            kind: Some(ChargeKind::Ac),
            power_max_kw: Some(7.0),
            ..one.clone()
        };
        e.db().upsert(car, &[ac]).unwrap();
        dc_charge(&e, other, T0 + 2 * DAY_MS, 90.0);
        assert_eq!(all(), first);
        assert_eq!(curves(), start + 2);

        // a DC session's curve written again: worked out again, with its new figures
        dc_points_written(&e, &one, 60.0);
        let again = all();
        assert_eq!(curves(), start + 3);
        assert_eq!(again.sessions[0].points[0].power_kw, 60.0);

        // its row built again (as a rebuild, an import or a key's data moving would write it), here with an address
        e.db().upsert(car, &[Charge { address: Some("1 Example Road".into()), ..one.clone() }]).unwrap();
        let built = all();
        assert_eq!(curves(), start + 4);
        assert_eq!(built.sessions[0].label, "1 Example Road");

        // a new DC session: worked out again, with it
        dc_charge(&e, car, T0 + 3 * DAY_MS, 150.0);
        let more = all();
        assert_eq!(curves(), start + 5);
        assert_eq!(more.total, 2);
        assert_eq!(all(), more);
        assert_eq!(curves(), start + 5);
    }

    /// A live charge with no battery % of its own, beside an import's samples at 40 %.
    fn a_charge_to_fill(e: &Engine, car: CarId) -> Charge {
        let ch: Charge = serde_json::from_value(serde_json::json!({
            "id": 5, "car": car, "start_ms": T0, "end_ms": T0 + 3_600_000, "source": Source::Live, "rules_version": 0,
        }))
        .unwrap();
        e.db().upsert(car, std::slice::from_ref(&ch)).unwrap();
        let pts: Vec<model::Sample> = (0..60)
            .map(|m| model::Sample { t_ms: T0 + m * 60_000, soc: Some(40.0), ..model::Sample::default() })
            .collect();
        e.db().write_points(car, Source::Teslamate, T0, T0 + 3_600_000, &pts).unwrap();
        ch
    }

    #[test]
    fn a_fill_made_while_the_filling_was_switched_off_is_not_kept_as_one_with_it_on() {
        let (e, car, _, _dir) = two_cars();
        let ch = a_charge_to_fill(&e, car);
        let gaps = || super::super::gapfill::Gaps::new(&e, car, None).unwrap();
        let on = gaps();
        e.set_import_gap_fill(false);
        prefill(&e, car, 0, u64::MAX, &on).unwrap();
        e.set_import_gap_fill(true);
        assert_eq!(filled_charge(&e, car, &ch, &gaps()).unwrap().0.start_soc, Some(40.0));
    }

    /// A charge over midnight, the first of its import days damaged: filled with what the other has, which is kept
    /// nowhere, and whole once the day is put back.
    #[test]
    fn a_charge_gets_what_the_import_days_that_read_fill() {
        let (e, car, _, dir) = two_cars();
        let midnight = T0 + DAY_MS;
        let ch: Charge = serde_json::from_value(serde_json::json!({
            "id": 5, "car": car, "start_ms": midnight - 1_800_000, "end_ms": midnight + 1_800_000,
            "source": Source::Live, "rules_version": 0,
        }))
        .unwrap();
        e.db().upsert(car, std::slice::from_ref(&ch)).unwrap();
        let pts: Vec<model::Sample> = (0..120)
            .map(|m| model::Sample {
                t_ms: midnight - 3_600_000 + m * 60_000,
                soc: Some(40.0),
                ..model::Sample::default()
            })
            .collect();
        e.db().write_points(car, Source::Teslamate, T0, T0 + 2 * DAY_MS, &pts).unwrap();
        e.db().settle(car, u64::MAX).unwrap();
        let day = dir.path().join(format!("data/db/cars/{car}/seg/samples.teslamate/2026-01-01.snap"));
        let good = std::fs::read(&day).unwrap();
        std::fs::write(&day, b"not a day").unwrap();
        let ends = || {
            let gaps = super::super::gapfill::Gaps::new(&e, car, None).unwrap();
            prefill(&e, car, 0, u64::MAX, &gaps).unwrap();
            let f = filled_charge(&e, car, &ch, &gaps).unwrap();
            (f.0.start_soc, f.0.end_soc)
        };
        for _ in 0..2 {
            assert_eq!(ends(), (None, Some(40.0)));
            assert!(records::kept::<FillDone>(e.db(), FILL_NS, &fill_db_key(car, &ch)).unwrap().is_none());
        }
        std::fs::write(&day, good).unwrap();
        assert_eq!(ends(), (Some(40.0), Some(40.0)));
    }

    #[test]
    fn a_fill_an_earlier_version_kept_is_shown_until_the_background_made_it_again() {
        let (e, car, _, _dir) = two_cars();
        assert!(!make_fills_again(&e, car).unwrap(), "none to fill");
        let ch = a_charge_to_fill(&e, car);
        let gaps = super::super::gapfill::Gaps::new(&e, car, None).unwrap();
        // as that version could keep it: nothing filled, under the stamp of the filling on
        let stamp = fill_stamp(&e, car, &ch, &gaps, FILL_BEFORE).unwrap();
        let bare = FillDone { stamp, charge: ch.clone(), filled: Vec::new() };
        records::put(e.db(), FILL_NS, &fill_db_key(car, &ch), &bare).unwrap();
        let soc = || {
            prefill(&e, car, 0, u64::MAX, &gaps).unwrap();
            filled_charge(&e, car, &ch, &gaps).unwrap().0.start_soc
        };
        assert_eq!(soc(), None);
        assert!(super::super::workers::in_background(|| make_fills_again(&e, car)).unwrap());
        assert_eq!(soc(), Some(40.0));
        let kept = records::kept::<FillDone>(e.db(), FILL_NS, &fill_db_key(car, &ch)).unwrap().unwrap();
        assert_eq!(kept.charge.start_soc, Some(40.0), "on disk too");
    }

    #[test]
    fn a_charge_stopped_at_80_is_not_in_the_band_above_it() {
        assert_eq!([0.0, 4.0, 10.0, 79.9, 80.0].map(end_band), [0, 0, 0, 7, 7]);
        assert_eq!([80.1, 90.0, 99.0, 100.0, 101.0].map(end_band), [8, 8, 9, 9, 9]);
    }

    #[test]
    fn a_fast_charges_last_percent_is_not_drawn_down_by_the_time_after_it_stopped() {
        let at = |i: u64, soc: f64, kw: f64| ChargePoint {
            t_ms: T0 + i * 10_000,
            power_kw: Some(kw),
            soc: Some(soc),
            ..ChargePoint::default()
        };
        let curve = [at(0, 78.0, 0.0), at(1, 78.5, 60.0), at(2, 79.0, 50.0), at(3, 79.5, 0.0), at(4, 80.0, 0.0)];
        let points: Vec<(i64, f64)> = dc_points_of(&curve).iter().map(|p| (p.soc_pct, p.power_kw)).collect();
        assert_eq!(points, [(78, 60.0), (79, 50.0)]);
    }

    #[test]
    fn a_car_with_thousands_of_dc_sessions_keeps_them_as_one_entry_and_pushes_out_nothing_else() {
        let (e, car, other, _dir) = two_cars();
        // a day part of the car and a DC session of the other car, kept first
        e.keep_stamped(car, "day-parts-test", 1, 11, Arc::new(7u32));
        let curve: Vec<ChargePoint> = (0..=70u64)
            .map(|i| ChargePoint {
                t_ms: T0 + i * 20_000,
                power_kw: Some(150.0),
                soc: Some(20.0 + i as f64),
                battery_temp_c: Some(30.0),
                ..ChargePoint::default()
            })
            .collect();
        let points = dc_points_of(&curve);
        assert_eq!(points.len(), 71);
        let bytes = dc_points_bytes(&points);
        e.keep_grouped(other, DC_POINTS, 1, 21, Arc::new(points.clone()), bytes);

        // 5000 sessions of the car: all kept, and nothing else pushed out
        let n = 5000u64;
        for i in 0..n {
            e.keep_grouped(car, DC_POINTS, 100 + i, i, Arc::new(points.clone()), bytes);
        }
        assert_eq!(e.stamped::<u32>(car, "day-parts-test", 1, 11).as_deref(), Some(&7), "the day part stays");
        assert!(e.grouped::<Vec<DcPoint>>(other, DC_POINTS, 1, 21).is_some(), "the other car's sessions stay");
        assert!((0..n).all(|i| e.grouped::<Vec<DcPoint>>(car, DC_POINTS, 100 + i, i).is_some()));
        assert!(e.grouped::<Vec<DcPoint>>(car, DC_POINTS, 100, n).is_none(), "kept with another stamp");

        // past the groups there may be the one used longest ago goes (the other car's: the car's was just used)
        for c in 0..(crate::memo::MAX_GROUPS as CarId - 1) {
            e.keep_grouped(10_000 + c, DC_POINTS, 1, 1, Arc::new(points.clone()), bytes);
        }
        assert!(e.grouped::<Vec<DcPoint>>(other, DC_POINTS, 1, 21).is_none(), "the oldest group went");
        assert!(e.grouped::<Vec<DcPoint>>(car, DC_POINTS, 100, 0).is_some());
        assert!(e.grouped::<Vec<DcPoint>>(10_000, DC_POINTS, 1, 1).is_some());
        assert_eq!(e.stamped::<u32>(car, "day-parts-test", 1, 11).as_deref(), Some(&7), "the day part still stays");
    }

    #[test]
    fn the_answers_kept_never_take_more_than_their_bytes_and_the_one_used_last_stays() {
        use crate::memo::{MAX_ANSWER_BYTES, On};
        let (e, car, _other, _dir) = two_cars();
        let mib = 1usize << 20;
        let made = std::cell::Cell::new(0usize);
        let keep = |extra: u64, bytes: usize| {
            e.kept_answer(
                car,
                "bytes-test",
                On::Charges,
                extra,
                || Ok::<_, ()>((extra, ())),
                |()| {
                    made.set(made.get() + 1);
                    Ok((extra, bytes))
                },
            )
            .unwrap()
        };
        let cap = MAX_ANSWER_BYTES / mib;
        keep(0, mib);
        // many answers of 1 MiB each, every one a new key: never past the bytes, the one used each time kept
        for i in 1..(4 * cap as u64) {
            assert_eq!(*keep(i, mib), i);
            assert_eq!(*keep(0, mib), 0);
            let (n, bytes) = e.answers_kept();
            assert!(bytes <= MAX_ANSWER_BYTES && n <= cap, "{n} answers of {bytes} bytes");
        }
        assert_eq!(e.answers_kept(), (cap, cap * mib));
        assert_eq!(made.get(), 4 * cap, "the answer used each time was never made again");
        // the newest of the others are kept, the oldest went
        let before = made.get();
        keep(4 * cap as u64 - 1, mib);
        assert_eq!(made.get(), before);
        keep(1, mib);
        assert_eq!(made.get(), before + 1);
        // one answer bigger than all the bytes is sent, not kept
        let (n, bytes) = e.answers_kept();
        assert_eq!(*keep(u64::MAX, MAX_ANSWER_BYTES + 1), u64::MAX);
        assert_eq!(e.answers_kept(), (n, bytes));
    }

    #[test]
    fn a_rolling_period_loaded_again_within_the_minute_is_sent_the_kept_answer() {
        let (e, car, _other, _dir) = two_cars();
        dc_charge(&e, car, T0 + DAY_MS, 120.0);
        dc_charge(&e, car, T0 + 8 * DAY_MS, 150.0);
        let curves = || DC_CURVES_MADE.with(std::cell::Cell::get);
        // "the last 7 days" loaded 5 s into a minute: its start and end are new each load
        let now = T0 + 10 * DAY_MS + 5_000;
        let week = |t: u64| Period::new(Some(t - 7 * DAY_MS), Some(t));
        let marked = |t: u64| dc_curve(&e, car, &Period::all(), None, Some(&week(t))).unwrap().body;
        let alone = |t: u64| dc_curve(&e, car, &week(t), None, None).unwrap().body;
        let start = curves();
        let (m, a) = (marked(now), alone(now));
        assert_eq!((m.total, m.in_period_total, a.total), (2, Some(1), 1));
        assert_eq!(curves(), start + 2);
        // reloaded 20 s and 50 s later, in the same minute: the kept answers
        for later in [now + 20_000, now + 50_000] {
            assert_eq!(marked(later), m);
            assert_eq!(alone(later), a);
        }
        assert_eq!(curves(), start + 2);
        // in the next minute: worked out again
        marked(now + 60_000);
        assert_eq!(curves(), start + 3);
    }

    #[test]
    fn a_live_sample_keeps_the_dc_curve_answer_and_a_new_dc_charge_does_not() {
        let (e, car, _other, _dir) = two_cars();
        dc_charge(&e, car, T0 + DAY_MS, 120.0);
        let lists = || DC_LISTS_MADE.with(std::cell::Cell::get);
        let curves = || DC_CURVES_MADE.with(std::cell::Cell::get);
        let all = || dc_curve(&e, car, &Period::all(), None, None).unwrap().body;
        let first = all();
        let (l, c) = (lists(), curves());
        // the car streams: a sample at a time, each moving its live version on
        for i in 0..5u64 {
            let t = T0 + 2 * DAY_MS + i * 1_000;
            let live = e.db().version(car).live;
            let sample = model::Sample { t_ms: t, ..model::Sample::default() };
            e.db().write_points(car, Source::Live, t, t + 1, &[sample]).unwrap();
            assert!(e.db().version(car).live > live);
            assert_eq!(all(), first);
        }
        assert_eq!((lists(), curves()), (l, c), "the car's charges are not listed again");
        // a new DC charge: listed and worked out again, with it
        dc_charge(&e, car, T0 + 3 * DAY_MS, 150.0);
        let more = all();
        assert_eq!((lists(), curves()), (l + 1, c + 1));
        assert_eq!(more.total, 2);
    }

    #[test]
    fn the_best_rows_after_a_cursor_come_in_order_whatever_order_they_arrive_in() {
        let ranks: Vec<Rank> = (0..23u64).map(|i| (((i * 7) % 5) as f64, (i % 3) as u32, i)).collect();
        for desc in [true, false] {
            let mut want = ranks.clone();
            want.sort_by(|a, b| cmp_rank(a, b, desc));
            let mut got = Vec::new();
            let mut after = None;
            loop {
                let mut best = Best::new(4, desc, after);
                for r in ranks.iter().rev() {
                    best.offer(*r, *r);
                }
                let (rows, last) = best.page();
                assert!(rows.len() <= 4);
                got.extend(rows);
                match last {
                    Some(l) => after = Some(l),
                    None => break,
                }
            }
            assert_eq!(got, want, "desc={desc}");
        }
    }

    #[test]
    fn cursors_go_round_and_belong_to_their_list() {
        let rank: Rank = (f64::NEG_INFINITY, 3, u64::MAX - 1);
        let c = make_cursor(&rank, "a").unwrap();
        let back = read_cursor(&Paging { limit: None, after: Some(c.clone()) }, "a").unwrap().unwrap();
        assert_eq!((back.0.to_bits(), back.1, back.2), (rank.0.to_bits(), rank.1, rank.2));
        let other = read_cursor(&Paging { limit: None, after: Some(c) }, "b");
        assert_eq!(other.unwrap_err().code(), "bad_input");
    }

    #[test]
    fn gaps_are_cut_at_the_charge_and_counted_once() {
        let holes = vec![
            Gap { start_ms: 0, end_ms: 50, kind: "unknown" },
            Gap { start_ms: 40, end_ms: 70, kind: "dropped" },
            Gap { start_ms: 200, end_ms: 300, kind: "chain" },
        ];
        let inside = holes_in(&holes, 30, 100);
        assert_eq!(inside.len(), 2);
        assert_eq!(inside[0].start_ms, 30);
        assert_eq!(covered_ms(&inside), 40);
        assert!(holes_in(&holes, 100, 200).is_empty());
    }

    #[test]
    fn energies_are_compared_only_where_both_sides_can_be() {
        let ch = |kind, added: Option<f64>, used: Option<f64>| Charge {
            id: 1,
            car: 1,
            start_ms: 0,
            end_ms: 3_600_000,
            position: None,
            place: None,
            address: None,
            kind,
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: added,
            energy_used_kwh: used,
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            power_max_kw: None,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            energy_spans: None,
            source: Source::Live,
            inputs: model::Inputs::SMO,
            rules_version: 0,
        };
        let ac = Some(ChargeKind::Ac);
        assert_eq!(compared_energies(&ch(ac, Some(18.0), Some(20.0))), Some((18.0, 20.0)));
        assert_eq!(compared_energies(&ch(ac, Some(20.0), Some(20.0))), Some((20.0, 20.0)));
        // more into the pack than from the grid: not one span or one unit
        assert_eq!(compared_energies(&ch(ac, Some(23.1), Some(20.0))), None);
        assert_eq!(compared_energies(&ch(ac, Some(18.0), Some(0.0))), None);
        // AC only: a DC charge's grid energy is the fast charger's or billed, never the car's, so it is compared apart
        // ([`dc_compared`]) and kept out of the AC totals; an unknown kind may be DC
        assert_eq!(compared_energies(&ch(Some(ChargeKind::Dc), Some(30.0), Some(31.0))), None);
        assert_eq!(compared_energies(&ch(None, Some(18.0), Some(20.0))), None);
        // no stored kind but 7 kW for the hour: AC as listed, so compared too
        let slow = Charge { power_max_kw: Some(7.0), ..ch(None, Some(6.5), Some(7.0)) };
        assert_eq!(compared_energies(&slow), Some((6.5, 7.0)));
        assert_eq!(compared_energies(&ch(ac, None, Some(20.0))), None);
        assert_eq!(compared_energies(&ch(ac, Some(18.0), None)), None);
    }

    #[test]
    fn dc_efficiency_when_both_known() {
        let dc = Some(ChargeKind::Dc);
        assert_eq!(dc_compared(dc, Some(30.5), Some(32.4), true), Some((30.5, 32.4)));
        assert_eq!(dc_misfit(dc, Some(30.5), Some(32.4), true), None);
        // over 100 %, or under half: they do not fit, and the note says so
        assert_eq!(dc_compared(dc, Some(33.0), Some(32.4), true), None);
        let over = dc_misfit(dc, Some(33.0), Some(32.4), true).unwrap();
        assert_eq!(dc_misfit_note(over), "Energy added and from grid do not fit (102%), so no efficiency is shown.");
        assert_eq!(dc_compared(dc, Some(10.0), Some(32.4), true), None);
        assert!(dc_misfit(dc, Some(10.0), Some(32.4), true).is_some());
        // the ends count
        assert_eq!(dc_compared(dc, Some(16.2), Some(32.4), true), Some((16.2, 32.4)));
        assert_eq!(dc_compared(dc, Some(32.4), Some(32.4), true), Some((32.4, 32.4)));
        // one missing, zero, or not over the same span: nothing (and no note)
        for (a, g, spans) in [(None, Some(32.4), true), (Some(30.5), None, true), (Some(30.5), Some(0.0), true)] {
            assert_eq!(dc_compared(dc, a, g, spans), None);
            assert_eq!(dc_misfit(dc, a, g, spans), None);
        }
        assert_eq!(dc_compared(dc, Some(30.5), Some(32.4), false), None);
        assert_eq!(dc_misfit(dc, Some(30.5), Some(32.4), false), None);
        // AC or unknown: never here
        assert_eq!(dc_compared(Some(ChargeKind::Ac), Some(30.5), Some(32.4), true), None);
        assert_eq!(dc_compared(None, Some(30.5), Some(32.4), true), None);
    }
    /// The owner's three charges with no kind, made up: a long one at work, an afternoon one at home, and a 4 min
    /// flicker at the limit whose energy is the stale counter's (30.7 kWh over no % change).
    fn owners_three() -> (crate::placing::Places, [Charge; 3]) {
        let place = |id, name: &str, kind, lat| model::Place {
            id,
            name: name.into(),
            kind,
            lat,
            lon: -140.2,
            radius_m: 100.0,
            price: None,
        };
        let places = crate::placing::Places::new(
            vec![place(1, "Home", model::PlaceKind::Home, -30.5), place(2, "Office", model::PlaceKind::Work, -30.6)],
            Default::default(),
        );
        let at = |lat| model::Position {
            t_ms: 0,
            lat,
            lon: -140.2,
            elevation_m: None,
            speed_kmh: None,
            power_kw: None,
            soc: None,
            odometer_km: None,
            range_km: None,
            outside_temp_c: None,
            inside_temp_c: None,
        };
        let ch = |lat, min: u64, kwh, top, soc: (f64, f64)| Charge {
            id: 1,
            car: 1,
            start_ms: 1_700_000_000_000,
            end_ms: 1_700_000_000_000 + min * 60_000,
            position: Some(at(lat)),
            place: None,
            address: None,
            kind: None,
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(kwh),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(soc.0),
            end_soc: Some(soc.1),
            start_range_km: None,
            end_range_km: None,
            power_max_kw: top,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: Source::Teslafi,
            inputs: model::Inputs::NONE,
            rules_version: 0,
        };
        let three = [
            ch(-30.6, 371, 48.7, Some(8.0), (29.0, 99.0)),
            ch(-30.5, 172, 30.6, Some(11.0), (45.0, 89.0)),
            ch(-30.5, 5, 30.7, Some(1.0), (89.0, 89.0)),
        ];
        (places, three)
    }

    #[test]
    fn a_charge_no_input_told_the_kind_of_is_told_by_its_power_place_and_length() {
        use model::charge_kind::KindWhy;
        let (places, [work, home, flicker]) = owners_three();
        let k = |c: &Charge| kind_of(c, &places);
        assert_eq!(k(&work), KindOf { kind: Some(ChargeKind::Ac), why: Some(KindWhy::SlowForLong) });
        assert_eq!(k(&home), KindOf { kind: Some(ChargeKind::Ac), why: Some(KindWhy::SlowForLong) });
        assert_eq!(k(&flicker), KindOf { kind: Some(ChargeKind::Ac), why: Some(KindWhy::SlowAtHomeOrWork) });
        // what an input said stands
        let told = Charge { kind: Some(ChargeKind::Dc), ..home.clone() };
        assert_eq!(k(&told), KindOf { kind: Some(ChargeKind::Dc), why: None });
        // fast somewhere unknown: DC; nothing known: unknown
        let fast = Charge { position: None, power_max_kw: Some(140.0), ..home.clone() };
        assert_eq!(k(&fast).kind, Some(ChargeKind::Dc));
        let bare = Charge { position: None, power_max_kw: None, energy_added_kwh: None, ..flicker.clone() };
        assert_eq!(k(&bare), KindOf { kind: None, why: None });
    }

    #[test]
    fn the_phases_and_pack_voltage_a_charge_kept_tell_its_kind_where_power_and_place_do_not() {
        use model::charge_kind::KindWhy;
        let (places, [_, home, _]) = owners_three();
        let k = |c: &Charge| kind_of(c, &places);
        // 20 min at 11 kW somewhere unsaved: power and length alone say nothing
        let short = Charge { position: None, end_ms: home.start_ms + 20 * 60_000, ..home.clone() };
        assert_eq!(k(&short), KindOf { kind: None, why: None });
        // ... the three phases it charged on say AC
        let three = Charge { charger_phases_max: Some(3), charger_voltage_max_v: Some(229.0), ..short.clone() };
        assert_eq!(k(&three), KindOf { kind: Some(ChargeKind::Ac), why: Some(KindWhy::AcPhases) });
        // 20 kW at the pack's 390 V with no phases: DC (no AC (inferred) from a slow charge at home either)
        let dc = Charge { power_max_kw: Some(20.0), charger_voltage_max_v: Some(390.0), ..short.clone() };
        assert_eq!(k(&dc), KindOf { kind: Some(ChargeKind::Dc), why: Some(KindWhy::PackVoltage) });
        let slow_dc_at_home = Charge { power_max_kw: Some(9.0), charger_voltage_max_v: Some(388.0), ..home.clone() };
        assert_eq!(k(&slow_dc_at_home), KindOf { kind: Some(ChargeKind::Dc), why: Some(KindWhy::PackVoltage) });
        // never compared as an AC charge's energies
        let with_grid = Charge { energy_used_kwh: Some(8.0), energy_added_kwh: Some(6.5), ..dc.clone() };
        assert_eq!(compared_energies(&with_grid), None);
        // what an input said still stands over them
        let told = Charge { kind: Some(ChargeKind::Ac), ..dc.clone() };
        assert_eq!(k(&told), KindOf { kind: Some(ChargeKind::Ac), why: None });
    }

    #[test]
    fn an_energy_or_power_the_charge_cannot_have_had_is_not_shown() {
        let (_, [work, home, flicker]) = owners_three();
        // the real ones stand: 48.7 kWh over 6 h 11 min is 7.9 kW
        assert_eq!(energy_added_of(&work), (Some(48.7), None));
        assert_eq!(power_avg_of(&work).0.map(|p| (p * 10.0).round() / 10.0), Some(7.9));
        assert_eq!(energy_added_of(&home).0, Some(30.6));
        // 30.7 kWh with no % change in 5 min ("368 kW"): neither the energy nor a power is shown
        let (e, why) = energy_added_of(&flicker);
        assert!(e.is_none() && why.is_some_and(|w| w.contains("counter")), "{why:?}");
        assert_eq!(power_avg_of(&flicker).0, None);
        // the same flicker with the energy the counter really moved: a short charge with no % change, no power
        let little = Charge { energy_added_kwh: Some(0.1), ..flicker.clone() };
        assert_eq!(energy_added_of(&little), (Some(0.1), None));
        let (p, why) = power_avg_of(&little);
        assert!(p.is_none() && why.is_some(), "{p:?}");
        // an average far over the charge's own top power, or over what any car takes
        let over_top = Charge { energy_added_kwh: Some(30.0), power_max_kw: Some(11.0), ..home.clone() };
        assert_eq!(power_avg_of(&over_top).0.map(f64::round), Some(10.0));
        let too_fast = Charge { end_ms: home.start_ms + 20 * 60_000, start_soc: Some(10.0), ..over_top.clone() };
        assert!(power_avg_of(&too_fast).0.is_none(), "90 kW against an 11 kW top");
        let beyond = Charge {
            power_max_kw: None,
            energy_added_kwh: Some(60.0),
            end_ms: home.start_ms + 600_000,
            start_soc: Some(10.0),
            ..home.clone()
        };
        assert_eq!(energy_added_of(&beyond).0, None, "360 kW");
    }
}
