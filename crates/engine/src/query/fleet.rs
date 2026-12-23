//! `/cars`, `/fleet/summary`, `/fleet/attention`, `/cars/{car}` and `/cars/{car}/settings`: read from the fleet index
//! (every car's record and small summary). Only the cars of the page answered read one more small thing each, their
//! log records in the db's key/value store (when their newest state began, when their newest log arrived, whether it
//! failed its check); the attention list reads the same for each car, and the summary reads nothing more. A car's
//! store is read only for the few things said below. What an admin sets for a car (its name, time zone, typed build
//! facts and settings) is kept in the db's sealed key/value store with a version each, so two changes sent with the
//! same version can't both win.
//!
//! The lists over the cars (`/cars`, `/fleet/attention`, `/fleet/summary`) never decode a log or write anything: a
//! car's build there is the one kept ([`BuildRead::Kept`]). The few reads of a car's store some cars need (the zone
//! of a car whose Now has no position, whether a car with no upload has an import) wait no longer than a Now's do
//! ([`crate::live::live_reads`]: what was read before, or nothing, while long work holds the store), and the loop
//! over the cars stops at its next car once its request is gone ([`super::decoding::with_cancel`]).
//!
//! With the lists' digest on ([`crate::Options::list_digest`], [`crate::digest`]) the records the lists read of each
//! car (its owner and meta records, its newest judged log, its door placard's pressures) come from memory once known,
//! as they are on disk; a car's own pages read the store as always.

use super::now::STALE_MS;
use super::vehicle::BuildRead;
use super::{CarRef, List, Paging, PlaceBrief, QResult, QueryError, Scoped, car_of, paginate, place_ref, r, scoped};
use crate::car_picture::{self, Clean, Crop, Kind as PictureKind};
use crate::{Engine, now_ms, records};
use db::FleetEntry;
use model::vehicle::{FactSource, OwnerKind, OwnerValue, VehicleInfo, VehicleInputs};
use model::{CarId, VinInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CarNow {
    pub state: &'static str,
    pub since_ms: Option<u64>,
    pub at_ms: Option<u64>,
    pub received_ms: Option<u64>,
    /// When the car's newest log arrived (`received_ms` is an API input's newest reading too).
    pub smo_received_ms: Option<u64>,
    pub stale: bool,
    pub soc_pct: Option<f64>,
    /// What of it can be used now (below it while the battery is cold), as the car's app shows; none when not known.
    pub usable_soc_pct: Option<f64>,
    pub range_km: Option<f64>,
    pub ideal_range_km: Option<f64>,
    pub place: Option<PlaceBrief>,
    pub plugged: Option<bool>,
    pub charge_power_kw: Option<f64>,
    /// The update it installs, as its Now's `off_can.update_installing` says; none while none does, and for a sold car.
    pub updating: Option<super::now::Updating>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CarItem {
    pub id: CarRef,
    pub name: String,
    /// `Model Y`, from the VIN.
    pub model: Option<String>,
    pub year: Option<u16>,
    pub vin_prefix: Option<String>,
    pub trim: Option<String>,
    /// The DBC set: `tesla-3y` or `tesla-sx-legacy`.
    pub profile: &'static str,
    /// The zone the car's days and clocks follow ([`crate::Engine::car_zone`]).
    pub time_zone: String,
    /// Where `time_zone` comes from: `owner` (set for the car), `position` (the zone of its newest position) or
    /// `default` (the server's `default_time_zone`).
    pub time_zone_source: &'static str,
    pub last_activity_ms: Option<u64>,
    pub now: CarNow,
    pub attention: Vec<&'static str>,
    /// What the car has data from: its live inputs and its imports (empty for a car with no data yet).
    pub sources: Vec<super::SourceRef>,
    pub source_label: String,
    /// The owner marked the car sold: its history stays, but it leaves the car pickers' default lists, raises no
    /// attention and is matched by no live input.
    pub sold: bool,
    /// The day it was sold (`YYYY-MM-DD`), when typed.
    pub sold_date: Option<String>,
}

/// The inputs and imports a car has data from, from its fleet entry (no car store is opened).
fn car_origins(x: &FleetEntry) -> Vec<model::Origin> {
    let t = &x.summary.tally;
    let mut out = Vec::new();
    let inputs = x.car.inputs;
    // (a car recorded before inputs were kept: SMO, the only live input there was)
    let older = inputs.is_empty() && (x.summary.now.is_some() || t.can.drives + t.can.charges > 0);
    if inputs.contains(model::Input::Smo) || !x.car.vehicle_keys.is_empty() || older {
        out.push(model::Origin::Smo);
    }
    out.extend(model::Input::apis().filter(|i| inputs.contains(*i)).map(model::Origin::from));
    for site in model::ImportSite::ALL {
        let s = t.of_site(site);
        if s.drives + s.charges > 0 {
            out.push(model::Origin::Import(site));
        }
    }
    out
}

/// One thing about a car its people should look at: its code, since when (null when the start isn't known), and its
/// detail in metric units.
#[derive(Debug, Clone, PartialEq)]
pub struct Noted {
    pub code: &'static str,
    pub since_ms: Option<u64>,
    pub detail: serde_json::Value,
}

/// The newest log of the car whose check has been done (not waiting): its start, what the check said and why. Read
/// from the newest day that has one (the db's small key/value records, not the car's store).
///
/// What a car's newest days gave is kept ([`JUDGED`]), with what each day's record was stored as then (its bytes'
/// length and SHA-256, [`records::DayStamp`]): a day whose stored bytes are the same is neither read into a record
/// nor looked through again, whether or not its record is still kept read in memory (other bytes, by any writer, or
/// another day, are looked through again; so is a day held in memory and not yet written, every time).
fn last_judged(e: &Engine, car: CarId, meta: &records::CarMeta) -> QResult<Option<Judged>> {
    let at = (records::kv_of(e.db()), car);
    let memo = crate::lock(&JUDGED).get(&at).cloned();
    // the days read, newest first, while they are the ones the memo was made of (each one before its last held no
    // judged log, so it is not looked through again)
    let mut same = memo.as_ref();
    let mut walked: Vec<(u32, Option<records::DayStamp>)> = Vec::new();
    let mut found = None;
    for (i, &d) in meta.days.iter().rev().enumerate() {
        let stored = records::day_stored(e.db(), car, d)?;
        let stamp = stored.stamp();
        walked.push((d, stamp));
        if let Some(m) = same
            && stamp.is_some()
            && m.days.get(i) == Some(&(d, stamp))
        {
            if i + 1 == m.days.len()
                && let Some(j) = &m.judged
            {
                return Ok(Some(j.clone()));
            }
            continue;
        }
        same = None;
        let rec = stored.read(e.db())?;
        if let Some(j) = judged_of(&rec) {
            found = Some(j);
            break;
        }
    }
    let mut kept = crate::lock(&JUDGED);
    if kept.len() >= JUDGED_KEPT && !kept.contains_key(&at) {
        kept.clear();
    }
    kept.insert(at, JudgedMemo { days: walked, judged: found.clone() });
    Ok(found)
}

/// A log's start, what its check said and why ([`last_judged`]).
pub(crate) type Judged = (u64, String, Option<String>);

/// The newest log of a day's record whose check has been done (not waiting): its start, what the check said and why.
pub(crate) fn judged_of(rec: &records::DayRec) -> Option<Judged> {
    rec.logs
        .iter()
        .filter(|(_, en)| en.status != "waiting")
        .filter_map(|(n, en)| records::name_start_ms(n).map(|t| (t, n, en)))
        .max_by(|x, y| (x.0, x.1).cmp(&(y.0, y.1)))
        .map(|(t, _, en)| (t, en.status.clone(), en.reason.clone()))
}

/// The car's owner record as the lists read it: from the lists' digest when it is on ([`crate::digest`]), else from
/// the store.
fn listed_owner(e: &Engine, car: CarId) -> QResult<std::sync::Arc<Owner>> {
    match e.list_digest() {
        Some(d) => d.owner(car, || owner(e, car)),
        None => Ok(std::sync::Arc::new(owner(e, car)?)),
    }
}

/// The car's meta record as the lists read it: from the lists' digest when it is on (the record as written), else
/// from the store (what a hold keeps, while one does).
fn listed_meta(e: &Engine, car: CarId) -> QResult<std::sync::Arc<records::CarMeta>> {
    match e.list_digest() {
        Some(d) => d.meta(car, || Ok(records::meta_stored(e.db(), car)?)),
        None => Ok(std::sync::Arc::new(records::meta(e.db(), car)?)),
    }
}

/// [`last_judged`] as the lists read it: from the lists' digest when it is on (each day's as written).
fn listed_last_judged(e: &Engine, car: CarId, meta: &records::CarMeta) -> QResult<Option<Judged>> {
    match e.list_digest() {
        Some(d) => d.last_judged(car, meta, |day| Ok(records::day_written(e.db(), car, day).map(|r| judged_of(&r))?)),
        None => last_judged(e, car, meta),
    }
}

/// Where a car's meta record, newest judged log and door placard's pressures are read from: by a list
/// ([`Reads::Listed`]: through the lists' digest when it is on, the records as written), or by the car's own page
/// ([`Reads::Stored`]: from the store as always, what a hold keeps while one does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reads {
    Listed,
    Stored,
}

/// The car's meta record as `reads` says.
fn meta_as(e: &Engine, car: CarId, reads: Reads) -> QResult<std::sync::Arc<records::CarMeta>> {
    match reads {
        Reads::Listed => listed_meta(e, car),
        Reads::Stored => Ok(std::sync::Arc::new(records::meta(e.db(), car)?)),
    }
}

/// Reads a car's records the lists read into the lists' digest, as a list would read them ([`crate::digest`]'s
/// start): its owner and meta records, its newest judged log and its door placard's pressures.
pub(crate) fn seed_listed(e: &Engine, car: CarId) -> QResult<()> {
    let o = listed_owner(e, car)?;
    let meta = listed_meta(e, car)?;
    listed_last_judged(e, car, &meta)?;
    tyre_recommended_of(e, car, &o, Some(&meta), [None, None], BuildRead::Kept, Reads::Listed)?;
    if let Some(x) = e.db().entry(car)?.map(super::possible::entry) {
        car_now(e, &x, &meta, o.sold, true, now_ms());
    }
    Ok(())
}

/// Whether the lists' digest holds of the car what the store does (tests): its owner and meta records, each day's
/// newest judged log, and the door placard's pressures it keeps.
pub(crate) fn digest_agrees(e: &Engine, car: CarId) -> Result<(), String> {
    let d = e.list_digest().ok_or("the lists' digest is off")?;
    let s = d.snapshot(car);
    let err = |x: QueryError| format!("{x:?}");
    if let Some(o) = &s.owner
        && **o != owner(e, car).map_err(err)?
    {
        return Err(format!("car {car}: owner {o:?}"));
    }
    if let Some(m) = &s.meta
        && **m != records::meta_stored(e.db(), car).map_err(|x| x.to_string())?
    {
        return Err(format!("car {car}: meta {m:?}"));
    }
    for (day, j) in &s.judged {
        let disk = records::day_written(e.db(), car, *day).map(|r| judged_of(&r)).map_err(|x| x.to_string())?;
        if *j != disk {
            return Err(format!("car {car}: day {day} judged {j:?}, on disk {disk:?}"));
        }
    }
    if let Some((key, v)) = &s.placard {
        let c = car_of(e, car).map_err(err)?;
        let o = owner(e, car).map_err(err)?;
        let m = records::meta_stored(e.db(), car).map_err(|x| x.to_string())?;
        let can = super::vehicle::can_build_kept_of(e, &c, &m).map_err(err)?;
        let disk = placard_tyres(&vehicle_from(e, &c, &o, can).map_err(err)?);
        if *key != (c.vin.clone(), c.profile().dbc_name()) || *v != disk {
            return Err(format!("car {car}: placard {v:?}, from the store {disk:?}"));
        }
    }
    Ok(())
}

/// What [`last_judged`] gave of a car: the days it read, newest first, each with what its record was stored as
/// (`None`: held in memory, never taken as the same again), and the newest judged log, of the last of those days
/// (`None`: none of them has one).
#[derive(Clone)]
struct JudgedMemo {
    days: Vec<(u32, Option<records::DayStamp>)>,
    judged: Option<Judged>,
}

/// [`JudgedMemo`]s by data folder (its key/value store's address) and car.
static JUDGED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(usize, CarId), JudgedMemo>>> =
    std::sync::LazyLock::new(Default::default);

/// Cars kept in [`JUDGED`] at most (all are forgotten at once past it).
const JUDGED_KEPT: usize = 8192;

/// What a car's people should look at (`stopped_mid_drive`, `stopped_mid_charge`, `upload_silence`, `trust_failed`,
/// `low_battery`), from its fleet entry and its log records. `upload_silence` and `trust_failed` follow the rules of
/// `/cars/{car}/health`: nothing new (its newest log's data, else its last upload) for a day (a car that never
/// uploaded is silent too, unless it has no key and no token and its history is an import's or an API's), and its
/// newest judged log failed its check. `tyre_low`: a tyre of the Now more than 10 % under its recommended pressure (as the Now's
/// `tyre_low`: typed, else the car's, else the door placard's; each tyre against the lower axle's while which wheel
/// each sensor is is not known), with `{ tyre: "fl" | "fr" | "rl" | "rr" | null (not known), pressure_kpa,
/// recommended_kpa, source }` for the lowest, the placard's read from the car's build as kept ([`BuildRead::Kept`]:
/// nothing decoded or written here). Not said yet: `door_open_asleep` (the Now keeps no doors).
pub fn attention_of(e: &Engine, x: &FleetEntry, meta: &records::CarMeta, now: u64) -> QResult<Vec<Noted>> {
    attention_with(e, x, meta, &owner(e, x.car.id)?, now, Reads::Stored)
}

/// [`attention_of`] with the car's owner record `o` as read (by the list, once for the car), its other records read
/// as `reads` says.
fn attention_with(
    e: &Engine,
    x: &FleetEntry,
    meta: &records::CarMeta,
    o: &Owner,
    now: u64,
    reads: Reads,
) -> QResult<Vec<Noted>> {
    let mut out = Vec::new();
    // a sold car is not watched any more
    if o.sold {
        return Ok(out);
    }
    if let Some(n) = &x.summary.now {
        let silent = now.saturating_sub(n.at_ms) > STALE_MS;
        let detail = serde_json::json!({ "last_data_ms": n.at_ms });
        // (a charging car whose buses sleep sends nothing: it still charges for as long as its last word of it holds,
        // and once the car is asleep the charge has ended, not stopped)
        let charge_over = now.saturating_sub(n.at_ms) >= timeline::charge_carry_ms(&n.sample);
        let asleep = n.state == Some(model::State::Asleep) || meta.state_since_word.as_deref() == Some("asleep");
        if silent && n.drives() {
            out.push(Noted { code: "stopped_mid_drive", since_ms: Some(n.at_ms), detail });
        } else if silent && charge_over && !asleep && n.sample.charging == Some(true) {
            out.push(Noted { code: "stopped_mid_charge", since_ms: Some(n.at_ms), detail });
        }
    }
    if let Some(n) = &x.summary.now
        && let Some(t) = super::now::tyres_judged_by(&n.sample, BuildRead::Kept, |can| {
            tyre_recommended_of(e, x.car.id, o, Some(meta), can, BuildRead::Kept, reads)
        })?
        && let Some(i) = t.lowest_low()
    {
        out.push(Noted {
            code: "tyre_low",
            since_ms: Some(n.at_ms),
            detail: serde_json::json!({
                "tyre": t.mapped.then(|| ["fl", "fr", "rl", "rr"][i]),
                "pressure_kpa": t.kpa[i],
                "recommended_kpa": t.against[i],
                "source": t.recommended.source.word(),
            }),
        });
    }
    let last_upload = meta.arrived_ms(now);
    let last_seen = meta.newest_ms.or(last_upload);
    let silent = match last_seen {
        Some(t) => now.saturating_sub(t) > 24 * STALE_MS,
        // (a car that only has imported or API history, with no key and no token: no upload is expected of it)
        // (whether it has an import is read of the car's store as a Now reads it, wherever this is asked: the list of
        // cars never waits long for long work that holds the store, [`super::system::no_upload_expected`])
        None => !crate::live::live_reads(|| super::system::no_upload_expected(e, &x.car, meta)).0?,
    };
    if silent {
        out.push(Noted {
            code: "upload_silence",
            since_ms: last_seen,
            detail: serde_json::json!({ "last_upload_ms": last_upload }),
        });
    }
    let judged = match reads {
        Reads::Listed => listed_last_judged(e, x.car.id, meta)?,
        Reads::Stored => last_judged(e, x.car.id, meta)?,
    };
    if let Some((start, status, reason)) = judged
        && status == "failed"
    {
        out.push(Noted {
            code: "trust_failed",
            since_ms: Some(start),
            detail: serde_json::json!({ "reason": reason, "log_start_ms": start }),
        });
    }
    // a low battery is judged by the % the pages show: what can be used now where it is known, else what is stored
    if let Some(n) = &x.summary.now {
        let (soc, usable) = (n.sample.car_soc(), super::now::usable_of(&n.sample));
        if usable.or(soc).is_some_and(|s| s < 10.0) {
            let mut detail = serde_json::json!({ "soc_pct": r(soc, 1) });
            if let Some(u) = r(usable, 2) {
                detail["usable_soc_pct"] = u.into();
            }
            // (when it went low is not kept)
            out.push(Noted { code: "low_battery", since_ms: None, detail });
        }
    }
    Ok(out)
}

/// The car's Now in a list item, by the Overview's rules ([`super::now::listed_now`]; `since`: with since when it is
/// in its state).
fn car_now(
    e: &Engine,
    x: &FleetEntry,
    meta: &std::sync::Arc<records::CarMeta>,
    sold: bool,
    since: bool,
    now: u64,
) -> CarNow {
    let places = e.places();
    let n = x.summary.now.as_ref();
    let place = n.and_then(|n| n.sample.lat.zip(n.sample.lon)).and_then(|(a, b)| places.place_at(a, b));
    let l = super::now::listed_now(e, &x.car, n, meta, sold, since, now);
    CarNow {
        state: l.state,
        since_ms: l.since_ms,
        at_ms: l.at_ms,
        received_ms: l.received_ms,
        smo_received_ms: l.smo_received_ms,
        stale: l.stale,
        soc_pct: l.soc_pct,
        usable_soc_pct: l.usable_soc_pct,
        range_km: l.range_km,
        ideal_range_km: l.ideal_range_km,
        place: place.map(|p| PlaceBrief { id: place_ref(p.id), name: p.name.clone() }),
        plugged: l.plugged,
        charge_power_kw: l.charge_power_kw,
        updating: l.updating,
    }
}

/// A car's list item, from its fleet entry, its meta record and whether it is sold (as the caller read both).
fn item(e: &Engine, x: &FleetEntry, meta: &std::sync::Arc<records::CarMeta>, sold: bool, now: u64) -> CarItem {
    let c = &x.car;
    let (zone, zone_source) = e.car_zone(c);
    CarItem {
        id: CarRef(c.id),
        name: c.name.clone(),
        model: c.vin.as_ref().and_then(VinInfo::model_name).map(String::from),
        year: c.vin.as_ref().and_then(|v| v.year),
        vin_prefix: c.vin.as_ref().map(|v| v.vin_prefix.clone()),
        trim: None,
        profile: c.profile().dbc_name(),
        time_zone: zone,
        time_zone_source: zone_source.word(),
        last_activity_ms: x.summary.last_activity_ms,
        sources: super::source_refs(&car_origins(x)),
        source_label: model::Origin::label_of(&car_origins(x)),
        now: car_now(e, x, meta, sold, false, now),
        attention: Vec::new(),
        sold: false,
        sold_date: None,
    }
}

/// What an admin typed for the car's model and model year, over the VIN's in a list item (the same values
/// `vehicle` settles on: a typed value beats every other source).
fn typed_over(i: &mut CarItem, o: &Owner) {
    i.sold = o.sold;
    i.sold_date = o.sold_date.clone();
    if let Some(m) = o.config.get("model").and_then(|v| v.as_str()) {
        i.model = Some(m.to_string());
    }
    if let Some(y) = o.config.get("model_year").and_then(serde_json::Value::as_f64).filter(|y| y.fract() == 0.0) {
        i.year = Some(y as u16);
    }
}

/// Every fleet entry the caller may see.
fn entries(e: &Engine, visible: &[CarId]) -> QResult<Vec<FleetEntry>> {
    let mut out = Vec::new();
    let mut q = db::FleetQuery { search: None, limit: 500, after: None };
    loop {
        let page = e.db().fleet(&q)?;
        out.extend(page.cars.into_iter().filter(|x| visible.contains(&x.car.id)).map(super::possible::entry));
        match page.next {
            Some(n) => q.after = Some(n),
            None => return Ok(out),
        }
    }
}

/// `/cars` filters.
#[derive(Debug, Clone, Default)]
pub struct CarsQuery {
    pub search: Option<String>,
    pub state: Option<String>,
    /// `last_activity` (default), `name`, `soc`, `custom` (`pinned` then `order`, then by last activity).
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub pinned: Vec<CarId>,
    pub order: Vec<CarId>,
}

/// `/cars`: the cars the caller may see, searched (name, model, VIN prefix), filtered by state, sorted and paged.
pub fn cars(e: &Engine, visible: &[CarId], q: &CarsQuery, paging: &Paging) -> QResult<List<CarItem>> {
    let now = now_ms();
    let needle = q.search.as_deref().map(str::to_lowercase).filter(|s| !s.is_empty());
    if let Some(st) = &q.state
        && !["driving", "charging", "parked", "asleep", "unknown"].contains(&st.as_str())
    {
        return Err(QueryError::bad("state", "driving, charging, parked, asleep or unknown"));
    }
    let all = entries(e, visible)?;
    // (the cars' reads of their stores wait no longer than a Now's: a car whose store long work holds never holds the
    // list back, nor the cars after it)
    crate::live::live_reads(|| cars_of(e, &all, q, paging, now, needle)).0
}

/// [`cars`] over the fleet entries the caller may see (`all`), `needle` the search in lower case.
fn cars_of(
    e: &Engine,
    all: &[FleetEntry],
    q: &CarsQuery,
    paging: &Paging,
    now: u64,
    needle: Option<String>,
) -> QResult<List<CarItem>> {
    let mut items: Vec<CarItem> = Vec::with_capacity(all.len());
    // (each car's owner record read once: the page's cars use it again)
    let mut owners: std::collections::HashMap<CarId, std::sync::Arc<Owner>> =
        std::collections::HashMap::with_capacity(all.len());
    for x in all {
        next_car(e, x.car.id)?;
        let o = listed_owner(e, x.car.id)?;
        let mut i = item(e, x, &listed_meta(e, x.car.id)?, o.sold, now);
        typed_over(&mut i, &o);
        owners.insert(x.car.id, o);
        items.push(i);
    }
    let items: Vec<CarItem> = items
        .into_iter()
        .filter(|i| {
            needle.as_ref().is_none_or(|n| {
                i.name.to_lowercase().contains(n)
                    || i.model.as_deref().is_some_and(|m| m.to_lowercase().contains(n))
                    || i.vin_prefix.as_deref().is_some_and(|v| v.to_lowercase().contains(n))
            })
        })
        .filter(|i| q.state.as_deref().is_none_or(|s| i.now.state == s))
        .collect();
    let sort = q.sort.as_deref().unwrap_or("last_activity");
    let cheap_total = q.search.is_none() && q.state.is_none();
    // a custom order's cursor is of that order: pins or the order changed between pages start the list again
    let custom = if sort == "custom" { format!("{:?}|{:?}", q.pinned, q.order) } else { String::new() };
    let sig = format!("cars|{:?}|{:?}|{sort}|{:?}|{custom}", q.search, q.state, q.dir);
    let mut page = cars_sorted(items, q, sort, &sig, paging, cheap_total)?;
    for i in &mut page.items {
        next_car(e, i.id.0)?;
        if let Some(x) = all.iter().find(|x| x.car.id == i.id.0)
            && let Some(o) = owners.get(&x.car.id)
        {
            fill_page(e, x, o, i, now, Reads::Listed)?;
        }
    }
    Ok(page)
}

/// Before each car of a list's loop over the cars: the list stops once its request is gone (its cancel flag,
/// [`super::decoding::go_on`]), and a test's hook ([`Engine::fleet_car_hook_for_tests`]) is called.
fn next_car(e: &Engine, car: CarId) -> QResult<()> {
    super::decoding::go_on()?;
    let hook = crate::lock(&e.inner.fleet_car_hook).clone();
    if let Some(h) = hook {
        h(car);
    }
    Ok(())
}

fn cars_sorted(
    items: Vec<CarItem>,
    q: &CarsQuery,
    sort: &str,
    sig: &str,
    paging: &Paging,
    cheap_total: bool,
) -> QResult<List<CarItem>> {
    match sort {
        "last_activity" => {
            let desc = super::parse_dir(q.dir.as_deref(), true)?;
            paginate(
                items,
                |i| (i.last_activity_ms.map_or(-1.0, |t| t as f64), i.id.0.to_string()),
                desc,
                sig,
                paging,
                cheap_total,
            )
        }
        "name" => {
            let desc = super::parse_dir(q.dir.as_deref(), false)?;
            // by name: the position in the A-to-Z order is the key
            let mut v = items;
            v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
            let pos: Vec<(CarItem, f64)> = v.into_iter().enumerate().map(|(i, x)| (x, i as f64)).collect();
            let page = paginate(pos, |(x, k)| (*k, x.id.0.to_string()), desc, sig, paging, cheap_total)?;
            Ok(List { items: page.items.into_iter().map(|(x, _)| x).collect(), next: page.next, total: page.total })
        }
        "soc" => {
            let desc = super::parse_dir(q.dir.as_deref(), true)?;
            // (by the % the list shows: the usable one where there is one)
            let shown = |i: &CarItem| i.now.usable_soc_pct.or(i.now.soc_pct).unwrap_or(-1.0);
            paginate(items, |i| (shown(i), i.id.0.to_string()), desc, sig, paging, cheap_total)
        }
        "custom" => {
            let rank = |i: &CarItem| -> f64 {
                if let Some(p) = q.pinned.iter().position(|&c| c == i.id.0) {
                    return -2.0e15 + p as f64;
                }
                if let Some(p) = q.order.iter().position(|&c| c == i.id.0) {
                    return -1.0e15 + p as f64;
                }
                -(i.last_activity_ms.unwrap_or(0) as f64)
            };
            paginate(items, |i| (rank(i), i.id.0.to_string()), false, sig, paging, cheap_total)
        }
        _ => Err(QueryError::bad("sort", "last_activity, name, soc or custom")),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ByState {
    pub driving: u64,
    pub charging: u64,
    pub parked: u64,
    pub asleep: u64,
    pub unknown: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FleetSummary {
    /// The cars not sold (the others are counted in `sold` only).
    pub cars: u64,
    pub by_state: ByState,
    pub stale: u64,
    pub sold: u64,
}

/// `/fleet/summary`.
pub fn summary(e: &Engine, visible: &[CarId]) -> QResult<FleetSummary> {
    let all = entries(e, visible)?;
    // (as the list of cars: no car's store waited for long)
    crate::live::live_reads(|| summary_of(e, &all)).0
}

/// [`summary`] over the fleet entries the caller may see.
fn summary_of(e: &Engine, all: &[FleetEntry]) -> QResult<FleetSummary> {
    let now = now_ms();
    let mut s = FleetSummary { cars: 0, by_state: ByState::default(), stale: 0, sold: 0 };
    for x in all {
        next_car(e, x.car.id)?;
        if listed_owner(e, x.car.id)?.sold {
            s.sold += 1;
            continue;
        }
        let n = car_now(e, x, &listed_meta(e, x.car.id)?, false, false, now);
        s.cars += 1;
        s.stale += u64::from(n.stale);
        let b = &mut s.by_state;
        *match n.state {
            "driving" => &mut b.driving,
            "charging" => &mut b.charging,
            "parked" => &mut b.parked,
            "asleep" => &mut b.asleep,
            _ => &mut b.unknown,
        } += 1;
    }
    Ok(s)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Attention {
    pub car: CarRef,
    /// The name of the car, as `/cars` gives it (empty for one without).
    pub name: String,
    pub code: &'static str,
    pub since_ms: Option<u64>,
    pub detail: serde_json::Value,
}

/// Cars from which the attention list's loop over them is shared out ([`ATTENTION_PARTS`]).
const ATTENTION_SPLIT_FROM: usize = 32;
/// Threads the attention list's loop over many cars is shared out to (each car's reads are its own).
const ATTENTION_PARTS: usize = 4;

/// Attention lists shared out to threads at once at most ([`attention_items`]: another one past these is worked out
/// on its own thread, so that many lists at once do not start threads without end).
const ATTENTION_SPLITS_AT_ONCE: usize = 2;

/// Attention lists being shared out to threads now ([`ATTENTION_SPLITS_AT_ONCE`]).
static ATTENTION_SPLITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The attention items of the cars `all`, in their order: from [`ATTENTION_SPLIT_FROM`] cars on (while fewer than
/// [`ATTENTION_SPLITS_AT_ONCE`] other lists are), worked out by [`ATTENTION_PARTS`] threads ([`in_parts`]).
fn attention_items(e: &Engine, all: &[FleetEntry], now: u64) -> QResult<Vec<Attention>> {
    use std::sync::atomic::Ordering;
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            ATTENTION_SPLITS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let one = || crate::live::live_reads(|| attention_part(e, all, now)).0;
    if all.len() < ATTENTION_SPLIT_FROM {
        return one();
    }
    let _done = Done;
    if ATTENTION_SPLITS.fetch_add(1, Ordering::Relaxed) >= ATTENTION_SPLITS_AT_ONCE {
        return one();
    }
    in_parts(all, ATTENTION_PARTS, |part| attention_part(e, part, now))
}

/// What `f` gives of `all` in `parts` parts, each worked out on its own thread over its part in order, under the
/// request's cancel flag and as the list's reads ([`crate::live::live_reads`], what they gave noted for this thread
/// as well), and put back together in the order of `all` (the first part's error is the one said, as one thread
/// would have met it first).
fn in_parts<X: Sync, T: Send>(all: &[X], parts: usize, f: impl Fn(&[X]) -> QResult<Vec<T>> + Sync) -> QResult<Vec<T>> {
    let flag = super::decoding::flag();
    let f = &f;
    let done: Vec<_> = std::thread::scope(|s| {
        let running: Vec<_> = all
            .chunks(all.len().div_ceil(parts.max(1)).max(1))
            .map(|part| {
                let flag = flag.clone();
                s.spawn(move || super::decoding::carried(flag, || crate::live::live_reads_blanks(|| f(part))))
            })
            .collect();
        running.into_iter().map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
    });
    // (the parts after an error's are not noted: one thread would not have come to them)
    let mut items = Vec::new();
    for (r, kept, blanks) in done {
        crate::live::reads_made_for_this_thread(kept, blanks);
        items.extend(r?);
    }
    Ok(items)
}

/// The attention items of the cars `part`, in order (as the list reads them: no car's store waited for long).
fn attention_part(e: &Engine, part: &[FleetEntry], now: u64) -> QResult<Vec<Attention>> {
    let mut items = Vec::new();
    for x in part {
        next_car(e, x.car.id)?;
        let meta = listed_meta(e, x.car.id)?;
        let o = listed_owner(e, x.car.id)?;
        for a in attention_with(e, x, &meta, &o, now, Reads::Listed)? {
            items.push(Attention {
                car: CarRef(x.car.id),
                name: x.car.name.clone(),
                code: a.code,
                since_ms: a.since_ms,
                detail: a.detail,
            });
        }
    }
    Ok(items)
}

/// `/fleet/attention`.
pub fn attention(e: &Engine, visible: &[CarId], paging: &Paging) -> QResult<List<Attention>> {
    let now = now_ms();
    let all = entries(e, visible)?;
    // (as the list of cars: no car's store waited for long, no build decoded or written, [`attention_of`])
    let items = attention_items(e, &all, now)?;
    paginate(
        items,
        |a| (a.since_ms.unwrap_or(0) as f64, format!("{}:{}", a.car.0, a.code)),
        true,
        "attention",
        paging,
        false,
    )
}

/// A build fact of the car and where it came from; `value` and `source` are null when it is not known.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Configured {
    pub value: serde_json::Value,
    /// `can`, `vin`, `owner`, `teslamate`, `teslafi`.
    pub source: Option<&'static str>,
    /// The input it was read from (a VIN comes from SMO's frames); empty when an admin typed it or it is unknown.
    pub sources: Vec<super::SourceRef>,
}

impl Configured {
    fn new(value: serde_json::Value, source: Option<&'static str>) -> Configured {
        let origin = match source {
            Some("can" | "vin") => Some(model::Origin::Smo),
            Some(w) if model::ImportSite::from_word(w).is_some() => {
                model::ImportSite::from_word(w).map(model::Origin::Import)
            }
            // an API input's own word (`tesla_api`, `teslafi_api`)
            Some(w) => model::Input::apis().map(model::Origin::from).find(|o| o.kind() == w),
            None => None,
        };
        Configured { value, source, sources: origin.into_iter().map(super::SourceRef::from).collect() }
    }
}

/// The build facts `config` names, each of which an admin may set (`PATCH /cars/{car}` with `config`).
pub const CONFIG_KEYS: &[&str] = &[
    "trim",
    "drivetrain",
    "performance_package",
    "pack_kwh_code",
    "wheel",
    "paint",
    "roof",
    "spoiler",
    "right_hand_drive",
    "map_region",
    "supercharging_access",
];

/// The facts that are true or false (the others are text).
const CONFIG_BOOLS: &[&str] = &["performance_package", "right_hand_drive"];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CarDetail {
    #[serde(flatten)]
    pub item: CarItem,
    /// Every key of [`CONFIG_KEYS`], plus `model`, `year` and `plant` (the VIN's plant letter): each the value
    /// [`CarDetail::vehicle`] settled on, in the words `config` has always used; and the recommended tyre pressures
    /// an admin typed (`tyre_pressure_front_kpa`, `tyre_pressure_rear_kpa`: null when none is).
    pub config: BTreeMap<&'static str, Configured>,
    /// Everything known of the car's build, each fact with its source and confidence.
    pub vehicle: VehicleInfo,
    /// Goes up with every change an admin makes (for `PATCH` with `version`), a change of the picture included.
    pub version: u64,
    pub created_ms: u64,
    /// The top-down picture an admin gave the car (its bytes are `/cars/{car}/picture`), null when there is none.
    pub picture: Option<PictureInfo>,
}

/// What the car's detail says of its picture.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PictureInfo {
    /// Changes when the picture's bytes do (not with the crop): the address to load it by, and its `ETag`.
    pub etag: String,
    pub width: u32,
    pub height: u32,
    /// The part of the picture the car's drawing on Settings: Cars shows, in fractions of the picture.
    pub crop: Crop,
    pub updated_ms: u64,
}

/// What is kept of a car's picture besides its bytes, in the owner's record. The bytes are under the key this names
/// (`car/{car}/picture/{etag}`), so a new picture never replaces the old one's bytes before the record that names it
/// is written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PictureMeta {
    /// The db key of the bytes, empty in a record written before it was kept (the car's one fixed key then).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    key: String,
    kind: PictureKind,
    etag: String,
    width: u32,
    height: u32,
    crop: Crop,
    updated_ms: u64,
}

impl PictureMeta {
    fn bytes_key(&self, car: CarId) -> String {
        if self.key.is_empty() { picture_key(car) } else { self.key.clone() }
    }

    fn info(&self) -> PictureInfo {
        PictureInfo {
            etag: self.etag.clone(),
            width: self.width,
            height: self.height,
            crop: self.crop,
            updated_ms: self.updated_ms,
        }
    }
}

/// Where the owner's choices for a car are kept (the db's sealed key/value store), apart from the car's record that
/// the engine also writes (its keys, its VIN).
pub(crate) const NS: &str = "fleet";

fn owner_key(car: CarId) -> String {
    format!("car/{car}/owner")
}

/// What an admin set for a car.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Owner {
    /// Changes made to the car (name, time zone, config): its `version` is one more.
    #[serde(default)]
    car_changes: u64,
    /// Build facts typed in (`config`), by key.
    #[serde(default)]
    config: BTreeMap<String, serde_json::Value>,
    /// Changes made to its settings: their `version` is one more.
    #[serde(default)]
    settings_changes: u64,
    #[serde(default)]
    settings: CarSettings,
    /// The car's consumption factor before the owner's override (it comes back when the override is taken away).
    #[serde(default)]
    efficiency_before: Option<f64>,
    /// Marked sold by an admin (and the day, when typed).
    #[serde(default)]
    sold: bool,
    #[serde(default)]
    sold_date: Option<String>,
    /// The top-down picture's facts; its bytes are the db's key it names.
    #[serde(default)]
    picture: Option<PictureMeta>,
}

/// Whether an admin marked the car sold (live inputs leave such a car alone).
pub fn is_sold(e: &Engine, car: CarId) -> bool {
    owner(e, car).is_ok_and(|o| o.sold)
}

/// When an admin marked the car sold: `None` while it is not; else the day typed (`YYYY-MM-DD`), itself `None` when
/// no day was typed.
pub fn sold_on(e: &Engine, car: CarId) -> Option<Option<String>> {
    let o = owner(e, car).ok()?;
    o.sold.then_some(o.sold_date)
}

/// Until when a car marked sold was the owner's: the end of the day typed, in the car's time zone; itself `None` when no
/// day was typed (or one that is not a date). `None` while the car is not sold.
pub fn sold_until(e: &Engine, car: CarId) -> Option<Option<u64>> {
    let day = sold_on(e, car)?;
    let zone = e.db().car(car).ok().flatten().map(|c| c.time_zone).unwrap_or_else(|| "UTC".into());
    let next = day.and_then(|d| date(&d)).and_then(|d| d.succ_opt());
    Some(next.map(|d| crate::tz::start_of(d, crate::tz::zone(&zone))))
}

fn owner(e: &Engine, car: CarId) -> QResult<Owner> {
    Ok(records::get(e.db(), NS, &owner_key(car))?.unwrap_or_default())
}

fn put_owner(e: &Engine, car: CarId, o: &Owner) -> QResult<()> {
    let note = || crate::digest::Note::Owner(std::sync::Arc::new(o.clone()));
    Ok(records::put_noted(e.db(), NS, &owner_key(car), o, note)?)
}

/// Whether the car is without an import's consumption factor that it would take: it has no factor at all, or the
/// owner's override stands with none kept behind it.
pub fn lacks_factor(e: &Engine, car: CarId) -> crate::Result<bool> {
    let Some(c) = e.db().car(car)? else { return Ok(false) };
    if c.efficiency_wh_km.is_none() {
        return Ok(true);
    }
    let o: Owner = records::get(e.db(), NS, &owner_key(car))?.unwrap_or_default();
    Ok(o.settings.efficiency_wh_per_km_override.is_some() && o.efficiency_before.is_none())
}

/// Keeps the consumption factor an import brought (Wh per km) behind the owner's override when there was none to keep,
/// so taking the override away gives the import's figure and not none ([`crate::importer::fill_factor`]).
pub(crate) fn note_imported_factor(e: &Engine, car: CarId, v: f64) -> crate::Result<()> {
    let _one = crate::lock(&e.inner.claim);
    let mut o: Owner = records::get(e.db(), NS, &owner_key(car))?.unwrap_or_default();
    if o.settings.efficiency_wh_per_km_override.is_none() || o.efficiency_before.is_some() {
        return Ok(());
    }
    o.efficiency_before = Some(v);
    let note = || crate::digest::Note::Owner(std::sync::Arc::new(o.clone()));
    records::put_noted(e.db(), NS, &owner_key(car), &o, note)
}

/// The consumption factor the owner typed for the car (Wh per km), and the imported one kept behind it (the car itself
/// holds the typed one then). `None`: none is typed.
pub(super) fn typed_factor(e: &Engine, car: CarId) -> QResult<Option<(f64, Option<f64>)>> {
    let o = owner(e, car)?;
    Ok(o.settings.efficiency_wh_per_km_override.map(|v| (v, o.efficiency_before)))
}

/// What the cars of one page add to their list item: since when they are in their state and their attention codes,
/// from the db's small per-car records. A car's store is read only when something of the car changed since the last
/// list ([`super::now::listed_now`]) and for a car with no key, no token and no history of its own, whose import is
/// read ([`attention_of`]), waiting no longer than a Now's read. A list reads the records through its digest, the
/// car's own page from the store ([`Reads`]).
fn fill_page(e: &Engine, x: &FleetEntry, o: &Owner, i: &mut CarItem, now: u64, reads: Reads) -> QResult<()> {
    let meta = meta_as(e, i.id.0, reads)?;
    i.now = car_now(e, x, &meta, o.sold, true, now);
    i.attention = attention_with(e, x, &meta, o, now, reads)?.into_iter().map(|a| a.code).collect();
    Ok(())
}

/// The car's build from everything that says something of it (no lookup: built-in tables only).
fn vehicle_of(e: &Engine, c: &model::Car, o: &Owner) -> QResult<VehicleInfo> {
    vehicle_as(e, c, o, BuildRead::Fresh)
}

/// [`vehicle_of`] with the car's CAN build read as `read` says ([`BuildRead::Kept`]: nothing decoded or written).
fn vehicle_as(e: &Engine, c: &model::Car, o: &Owner, read: BuildRead) -> QResult<VehicleInfo> {
    let can = super::vehicle::can_build_as(e, c, read)?;
    vehicle_from(e, c, o, can)
}

/// [`vehicle_of`] with the car's CAN build given.
fn vehicle_from(e: &Engine, c: &model::Car, o: &Owner, can: model::vehicle::CanBuild) -> QResult<VehicleInfo> {
    let mut owner: BTreeMap<String, OwnerValue> = BTreeMap::new();
    for (k, v) in &o.config {
        let value = match v {
            serde_json::Value::String(s) => OwnerValue::Text(s.clone()),
            serde_json::Value::Bool(b) => OwnerValue::Bool(*b),
            serde_json::Value::Number(n) => match n.as_f64() {
                Some(n) => OwnerValue::Number(n),
                None => continue,
            },
            _ => continue,
        };
        owner.insert(k.clone(), value);
    }
    // the battery setting is the owner's word on the chemistry, unless the config names one
    if matches!(o.settings.chemistry.as_str(), "lfp" | "nca_nmc") {
        owner.entry("chemistry".into()).or_insert_with(|| OwnerValue::Text(o.settings.chemistry.clone()));
    }
    let api = records::api_meta(e.db(), c.id, model::Input::TeslaApi)?.meta;
    let inputs = VehicleInputs {
        vin: c.vin.as_ref().map(|v| v.vin_prefix.clone()),
        can,
        tesla_api: super::vehicle::from_api(&api),
        import: super::vehicle::imported(e, c.id)?.map(|b| (FactSource::Teslamate, b)),
        wheel_code: super::vehicle::wheel_code(e, c.id)?,
        owner,
    };
    Ok(model::vehicle::vehicle_info(&inputs))
}

/// The reference values the car's build gives when new (VIN, CAN configuration, imported or typed build facts; the
/// pack's own readings now are left out): the usable capacity (else the full pack, `true`), the rated range (EPA)
/// and the consumption factor they make (Wh per km of rated range).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct VehicleDefaults {
    pub capacity_new_kwh: Option<(f64, bool)>,
    pub full_range_new_km: Option<f64>,
    pub efficiency_wh_per_km: Option<f64>,
}

impl VehicleDefaults {
    pub const SOURCE: &'static str = "vehicle_info";

    /// The usable capacity when new, when the build names it (the settings' default: the owner types usable kWh).
    pub fn usable_new_kwh(&self) -> Option<f64> {
        self.capacity_new_kwh.filter(|(_, full)| !full).map(|(v, _)| v)
    }
}

fn vehicle_defaults_of(e: &Engine, c: &model::Car, o: &Owner) -> QResult<VehicleDefaults> {
    // "when new" is the build's, not the pack's reading now
    let mut can = super::vehicle::can_build(e, c)?;
    (can.full_pack_kwh, can.buffer_kwh) = (None, None);
    let v = vehicle_from(e, c, o, can)?;
    let mid = |f: &model::vehicle::Fact<model::vehicle::KwhRange>| {
        f.value.as_ref().map(|k| ((k.min + k.max) / 2.0 * 10.0).round() / 10.0).filter(|k| *k > 0.0)
    };
    let capacity = mid(&v.usable_kwh).map(|k| (k, false)).or(mid(&v.nominal_kwh).map(|k| (k, true)));
    let range = v.epa_range_km.value.filter(|k| *k > 0.0);
    let usable = capacity.filter(|(_, full)| !full).map(|(k, _)| k);
    Ok(VehicleDefaults {
        capacity_new_kwh: capacity,
        full_range_new_km: range,
        efficiency_wh_per_km: usable.zip(range).map(|(k, r)| (k * 1000.0 / r * 10.0).round() / 10.0),
    })
}

/// Where a car's recommended tyre pressures come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TyreSource {
    /// An admin typed them (`config.tyre_pressure_front_kpa`, `_rear_kpa`).
    Owner,
    /// The car sent them (0x219 page 4).
    Can,
    /// The door placard's for the car's model, year and wheel size (`tyre_pressure.csv`).
    Placard,
}

impl TyreSource {
    pub(crate) fn word(self) -> &'static str {
        match self {
            TyreSource::Owner => "owner",
            TyreSource::Can => "can",
            TyreSource::Placard => "placard",
        }
    }
}

/// A car's recommended (cold) tyre pressures, kPa: front and rear axle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TyreRecommended {
    pub front_kpa: f64,
    pub rear_kpa: f64,
    pub source: TyreSource,
    /// The wheel size the placard's are for (placard only).
    pub wheel_in: Option<u8>,
    /// Where that wheel size comes from (placard only): `owner`, `can`, `vin`, `tesla_api` or `teslamate`.
    pub wheel_from: Option<&'static str>,
    /// That wheel size is a guess the owner may correct (placard only).
    pub wheel_guess: Option<bool>,
}

/// A car's recommended tyre pressures: what an admin typed (one alone is both axles'), else what the car sends
/// (`can`, kPa: front and rear, both needed), else the door placard's for its build (its model, model year and
/// wheel size all known; the build is only worked out when neither of the others is there, its CAN readings as `read`
/// says: [`BuildRead::Kept`] decodes and writes nothing).
pub(crate) fn tyre_recommended(
    e: &Engine,
    car: CarId,
    can: [Option<f64>; 2],
    read: BuildRead,
) -> QResult<Option<TyreRecommended>> {
    tyre_recommended_of(e, car, &owner(e, car)?, None, can, read, Reads::Stored)
}

/// [`tyre_recommended`] with the car's owner record `o` as read, and its meta record `meta` when read too (the build
/// as kept is read of the days it names: [`super::vehicle::can_build_kept_of`]).
fn tyre_recommended_of(
    e: &Engine,
    car: CarId,
    o: &Owner,
    meta: Option<&records::CarMeta>,
    can: [Option<f64>; 2],
    read: BuildRead,
    reads: Reads,
) -> QResult<Option<TyreRecommended>> {
    let typed = |k: &str| o.config.get(k).and_then(serde_json::Value::as_f64).filter(|x| x.is_finite() && *x > 0.0);
    if let (f, r) = (typed("tyre_pressure_front_kpa"), typed("tyre_pressure_rear_kpa"))
        && let Some(front) = f.or(r)
    {
        let rear = r.unwrap_or(front);
        return Ok(Some(TyreRecommended {
            front_kpa: front,
            rear_kpa: rear,
            source: TyreSource::Owner,
            wheel_in: None,
            wheel_from: None,
            wheel_guess: None,
        }));
    }
    let can = can.map(|x| x.filter(|x| x.is_finite() && *x > 0.0));
    if let [Some(front), Some(rear)] = can {
        return Ok(Some(TyreRecommended {
            front_kpa: front,
            rear_kpa: rear,
            source: TyreSource::Can,
            wheel_in: None,
            wheel_from: None,
            wheel_guess: None,
        }));
    }
    let c = car_of(e, car)?;
    if let (BuildRead::Kept, Some(_), Reads::Listed, Some(d)) = (read, meta, reads, e.list_digest()) {
        // (a list: the placard's as kept while nothing it is worked out of changed; else worked out of the records
        // as they are now, read through the digest too)
        let key = (c.vin.clone(), c.profile().dbc_name());
        return d.placard(car, key, || {
            let o = listed_owner(e, car)?;
            let m = listed_meta(e, car)?;
            Ok(placard_tyres(&vehicle_from(e, &c, &o, super::vehicle::can_build_kept_of(e, &c, &m)?)?))
        });
    }
    let v = match (read, meta) {
        (BuildRead::Kept, Some(m)) => vehicle_from(e, &c, o, super::vehicle::can_build_kept_of(e, &c, m)?)?,
        _ => vehicle_as(e, &c, o, read)?,
    };
    Ok(placard_tyres(&v))
}

/// The door placard's pressures for the car's build `v` (its model, model year and wheel size all known).
fn placard_tyres(v: &VehicleInfo) -> Option<TyreRecommended> {
    model::vehicle::placard_pressure(v).map(|p| TyreRecommended {
        front_kpa: p.front_kpa,
        rear_kpa: p.rear_kpa,
        source: TyreSource::Placard,
        wheel_in: Some(p.wheel_in),
        wheel_from: p.wheel_from.map(model::vehicle::FactSource::word),
        wheel_guess: Some(p.wheel_guess),
    })
}

/// [`VehicleDefaults`] of one car.
pub(crate) fn vehicle_defaults(e: &Engine, car: CarId) -> QResult<VehicleDefaults> {
    let c = car_of(e, car)?;
    vehicle_defaults_of(e, &c, &owner(e, car)?)
}

/// What the car's data says of its pack's chemistry, the owner's setting left out.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DetectedChemistry {
    /// `lfp` or `nca_nmc`.
    pub value: &'static str,
    /// `low`, `medium` or `high`.
    pub confidence: Option<&'static str>,
    /// What it rests on, in words.
    pub evidence: Option<String>,
}

/// The chemistry the car's build gives (its VIN, its CAN configuration, an import), as the build card shows it but
/// without the owner's word: Car settings' `battery_chemistry.detected` and `/battery`'s chemistry (while the setting
/// is automatic) both show this one, so the pages never disagree.
fn detected_chemistry(e: &Engine, c: &model::Car, o: &Owner) -> QResult<Option<DetectedChemistry>> {
    let mut o = o.clone();
    o.settings.chemistry = "auto".into();
    o.config.remove("chemistry");
    let f = vehicle_of(e, c, &o)?.chemistry;
    let value = match f.value.as_deref() {
        Some("lfp") => "lfp",
        Some("nca_nmc") => "nca_nmc",
        _ => return Ok(None),
    };
    let confidence = f.confidence.map(|x| match x {
        model::vehicle::Confidence::Low => "low",
        model::vehicle::Confidence::Medium => "medium",
        model::vehicle::Confidence::High => "high",
    });
    Ok(Some(DetectedChemistry { value, confidence, evidence: f.note }))
}

/// The chemistry a car's pages use: the owner's setting (`lfp`, `nca_nmc`), else what its data says
/// ([`detected_chemistry`]). `(value, source: "owner" | "detected", the detection)`.
pub(crate) fn chemistry_of(
    e: &Engine,
    car: CarId,
) -> QResult<(Option<&'static str>, Option<&'static str>, Option<DetectedChemistry>)> {
    let c = car_of(e, car)?;
    let o = owner(e, car)?;
    let found = detected_chemistry(e, &c, &o)?;
    Ok(match o.settings.chemistry.as_str() {
        "lfp" => (Some("lfp"), Some("owner"), found),
        "nca_nmc" => (Some("nca_nmc"), Some("owner"), found),
        _ => (found.as_ref().map(|f| f.value), found.as_ref().map(|_| "detected"), found),
    })
}

/// The trim as Car settings shows it (`config.trim`): the build's trim when something names it.
fn shown_trim(v: &VehicleInfo) -> Option<String> {
    v.trim.value.clone().filter(|_| v.trim.source.is_some())
}

/// [`shown_trim`] of a car (its build worked out from the car's small records).
pub(crate) fn trim_of(e: &Engine, c: &model::Car) -> QResult<Option<String>> {
    Ok(shown_trim(&vehicle_of(e, c, &owner(e, c.id)?)?))
}

/// `/cars/{car}`.
pub fn car(e: &Engine, car: CarId) -> QResult<CarDetail> {
    let x = e.db().entry(car)?.ok_or(QueryError::NoSuchCar)?;
    let o = owner(e, car)?;
    let c = &x.car;
    let vehicle = vehicle_of(e, c, &o)?;
    let mut config: BTreeMap<&'static str, Configured> = BTreeMap::new();
    fn put<T: Clone + Into<serde_json::Value>>(f: &model::vehicle::Fact<T>) -> Configured {
        match (&f.value, f.source) {
            (Some(v), Some(s)) => Configured::new(v.clone().into(), Some(s.word())),
            _ => Configured::new(serde_json::Value::Null, None),
        }
    }
    let v = &vehicle;
    config.insert("model", put(&v.model));
    config.insert("year", put(&v.model_year));
    let plant = c.vin.as_ref().and_then(|v| v.plant).map(|p| p.to_string());
    config.insert(
        "plant",
        match (plant, v.plant.source) {
            (_, Some(FactSource::Owner)) => put(&v.plant),
            (Some(p), _) => Configured::new(p.into(), Some("vin")),
            (None, _) => Configured::new(serde_json::Value::Null, None),
        },
    );
    let steering = model::vehicle::Fact {
        value: v.steering.value.as_deref().map(|s| s == "right"),
        source: v.steering.source,
        confidence: v.steering.confidence,
        note: None,
    };
    for &k in CONFIG_KEYS {
        let shown = match k {
            "trim" => put(&v.trim),
            "drivetrain" => put(&v.drive),
            "performance_package" => put(&v.performance),
            "pack_kwh_code" => put(&v.pack_code),
            "wheel" => put(&v.wheel),
            "paint" => put(&v.paint),
            "roof" => put(&v.roof),
            "spoiler" => put(&v.spoiler),
            "right_hand_drive" => put(&steering),
            "map_region" => put(&v.region),
            "supercharging_access" => put(&v.supercharging_access),
            _ => Configured::new(serde_json::Value::Null, None),
        };
        config.insert(k, shown);
    }
    // the recommended tyre pressures an admin typed (kPa; the Now's `tyre_recommended_*` say what is used)
    for k in ["tyre_pressure_front_kpa", "tyre_pressure_rear_kpa"] {
        let typed = o.config.get(k).filter(|v| v.is_number()).cloned();
        let shown = match typed {
            Some(v) => Configured::new(v, Some(FactSource::Owner.word())),
            None => Configured::new(serde_json::Value::Null, None),
        };
        config.insert(k, shown);
    }
    // the body colour an admin chose for the drawing (`#rrggbb`); the paint the car reports is `config.paint`
    let colour = match o.config.get("paint_color").filter(|v| v.is_string()).cloned() {
        Some(v) => Configured::new(v, Some(FactSource::Owner.word())),
        None => Configured::new(serde_json::Value::Null, None),
    };
    config.insert("paint_color", colour);
    let mut it = item(e, &x, &meta_as(e, c.id, Reads::Stored)?, o.sold, now_ms());
    typed_over(&mut it, &o);
    if let Some(t) = shown_trim(&vehicle) {
        it.trim = Some(t);
    }
    fill_page(e, &x, &o, &mut it, now_ms(), Reads::Stored)?;
    let picture = o.picture.as_ref().map(PictureMeta::info);
    Ok(CarDetail { item: it, config, vehicle, version: o.car_changes + 1, created_ms: c.created_ms, picture })
}

/// A change made, or refused because it was sent with an old `version` (`409 stale_version` with the current one).
#[derive(Debug, Clone, PartialEq)]
pub enum Patched<T> {
    Done(T),
    Stale { version: u64 },
}

type Body = serde_json::Map<String, serde_json::Value>;

/// Field errors of a change: wrong types (`400`) and broken rules (`422`).
#[derive(Default)]
struct Errs {
    bad: BTreeMap<String, String>,
    rule: BTreeMap<String, String>,
}

impl Errs {
    fn bad(&mut self, k: &str, why: &str) {
        self.bad.insert(k.to_string(), why.to_string());
    }

    fn rule(&mut self, k: &str, why: &str) {
        self.rule.insert(k.to_string(), why.to_string());
    }

    fn check(self) -> QResult<()> {
        if !self.bad.is_empty() {
            return Err(QueryError::BadInput { fields: self.bad });
        }
        if !self.rule.is_empty() {
            return Err(QueryError::Invalid { fields: self.rule });
        }
        Ok(())
    }

    /// Unknown fields, and the `version` (a whole number).
    fn head(&mut self, body: &Body, known: &[&str]) -> Option<u64> {
        for k in body.keys() {
            if k != "version" && !known.contains(&k.as_str()) {
                self.bad(k, "Unknown field.");
            }
        }
        match body.get("version") {
            Some(v) if v.as_u64().is_some() => v.as_u64(),
            Some(_) => {
                self.bad("version", "Must be a whole number.");
                None
            }
            None => {
                self.bad("version", "Required: the version you loaded.");
                None
            }
        }
    }
}

/// One of [`model::vehicle::OWNER_EXTRA_KEYS`] as typed: null (to forget it), or a value of its kind.
fn owner_extra(path: &str, kind: OwnerKind, v: &serde_json::Value, errs: &mut Errs) -> Option<serde_json::Value> {
    use serde_json::Value as J;
    match (kind, v) {
        (_, J::Null) => Some(J::Null),
        (OwnerKind::Bool, J::Bool(_)) => Some(v.clone()),
        (OwnerKind::Bool, _) => {
            errs.bad(path, "Must be true, false or null.");
            None
        }
        (OwnerKind::Text, J::String(s)) => {
            let t = s.trim();
            if t.is_empty() || t.chars().count() > 100 || super::not_plain_text(t) {
                errs.rule(path, "1 to 100 characters, or null to forget it.");
                return None;
            }
            Some(t.into())
        }
        (OwnerKind::Word(words), J::String(s)) if words.contains(&s.as_str()) => Some(v.clone()),
        (OwnerKind::Word(words), _) => {
            errs.bad(path, &format!("One of {}, or null.", words.join(", ")));
            None
        }
        (OwnerKind::Whole(lo, hi) | OwnerKind::Number(lo, hi), J::Number(n)) => {
            let whole = matches!(kind, OwnerKind::Whole(..));
            match n.as_f64() {
                Some(x) if (lo..=hi).contains(&x) && (!whole || x.fract() == 0.0) => Some(v.clone()),
                _ => {
                    let what = if whole { "A whole number" } else { "A number" };
                    errs.rule(path, &format!("{what} from {lo} to {hi}, or null."));
                    None
                }
            }
        }
        (OwnerKind::Whole(..) | OwnerKind::Number(..), _) => {
            errs.bad(path, "Must be a number or null.");
            None
        }
        (OwnerKind::Text, _) => {
            errs.bad(path, "Must be text or null.");
            None
        }
        (OwnerKind::Hex, J::String(s)) if hex_colour(s.trim()) => Some(s.trim().to_ascii_lowercase().into()),
        (OwnerKind::Hex, J::String(_)) => {
            errs.rule(path, "A colour as #rrggbb, or null.");
            None
        }
        (OwnerKind::Hex, _) => {
            errs.bad(path, "Must be a colour as #rrggbb, or null.");
            None
        }
    }
}

/// `#rrggbb`.
fn hex_colour(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// `PATCH /cars/{car}`: `{ version, name?, time_zone?, config? }` (each config key a value, or null to forget the
/// one typed in; `time_zone` an IANA zone the owner sets, or null or `auto` to have it worked out again). One
/// change at a time; a stale `version` changes nothing.
pub fn patch_car(e: &Engine, car: CarId, body: &Body) -> QResult<Patched<CarDetail>> {
    let mut errs = Errs::default();
    let version = errs.head(body, &["name", "time_zone", "config", "sold", "sold_date"]);
    let sold = match body.get("sold") {
        None => None,
        Some(serde_json::Value::Bool(b)) => Some(*b),
        Some(_) => {
            errs.bad("sold", "Must be true or false.");
            None
        }
    };
    let sold_date = match body.get("sold_date") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(serde_json::Value::String(s)) if date(s.trim()).is_some() => Some(Some(s.trim().to_string())),
        Some(_) => {
            errs.rule("sold_date", "A date (YYYY-MM-DD), or null.");
            None
        }
    };
    let name = match body.get("name") {
        None => None,
        Some(serde_json::Value::String(s)) => {
            let t = s.trim();
            if t.chars().count() > 64 || t.is_empty() {
                errs.rule("name", "1 to 64 characters.");
            } else if super::not_plain_text(t) {
                errs.rule("name", "No line breaks or control characters.");
            }
            Some(t.to_string())
        }
        Some(_) => {
            errs.bad("name", "Must be text.");
            None
        }
    };
    let zone = match body.get("time_zone") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(serde_json::Value::String(s)) if s.trim().eq_ignore_ascii_case("auto") => Some(None),
        Some(serde_json::Value::String(s)) => {
            if !crate::tz::is_zone(s.trim()) {
                errs.rule("time_zone", "Not a known time zone (for example Europe/Amsterdam), or null for automatic.");
            }
            Some(Some(s.trim().to_string()))
        }
        Some(_) => {
            errs.bad("time_zone", "Must be text or null.");
            None
        }
    };
    let mut config: Vec<(String, serde_json::Value)> = Vec::new();
    match body.get("config") {
        None => {}
        Some(serde_json::Value::Object(m)) => {
            for (k, v) in m {
                let path = format!("config.{k}");
                if let Some((_, kind)) = model::vehicle::OWNER_EXTRA_KEYS.iter().find(|(n, _)| *n == k.as_str()) {
                    if let Some(v) = owner_extra(&path, *kind, v, &mut errs) {
                        config.push((k.clone(), v));
                    }
                    continue;
                }
                if !CONFIG_KEYS.contains(&k.as_str()) {
                    errs.bad(&path, "Unknown setting.");
                    continue;
                }
                let is_bool = CONFIG_BOOLS.contains(&k.as_str());
                match v {
                    serde_json::Value::Null => config.push((k.clone(), v.clone())),
                    serde_json::Value::Bool(_) if is_bool => config.push((k.clone(), v.clone())),
                    serde_json::Value::String(s) if !is_bool => {
                        let t = s.trim();
                        if t.is_empty() || t.chars().count() > 100 || super::not_plain_text(t) {
                            errs.rule(&path, "1 to 100 characters, or null to forget it.");
                        }
                        config.push((k.clone(), t.into()));
                    }
                    _ if is_bool => errs.bad(&path, "Must be true, false or null."),
                    _ => errs.bad(&path, "Must be text or null."),
                }
            }
        }
        Some(_) => errs.bad("config", "Must be an object."),
    }
    let _one = crate::lock(&e.inner.claim);
    // the car's record is read and written back under its own lock (the pipeline's VIN and key changes take it too)
    let record = crate::lock(&e.inner.car_record);
    // (the stored record, not the zone worked out for it: it is written back)
    let mut c = e.db().car(car)?.ok_or(QueryError::NoSuchCar)?;
    let mut o = owner(e, car)?;
    if errs.bad.is_empty()
        && let Some(v) = version
        && v != o.car_changes + 1
    {
        return Ok(Patched::Stale { version: o.car_changes + 1 });
    }
    errs.check()?;
    let renamed = name.as_ref().is_some_and(|n| *n != c.name);
    let typed = !config.is_empty() || zone.is_some();
    if let Some(n) = name {
        c.name = n;
    }
    match zone {
        Some(Some(z)) => {
            c.time_zone = z;
            c.time_zone_typed = Some(true);
        }
        Some(None) => c.time_zone_typed = Some(false),
        None => {}
    }
    if let Some(b) = sold {
        o.sold = b;
        if !b {
            o.sold_date = None;
        }
    }
    if let Some(d) = sold_date
        && o.sold
    {
        o.sold_date = d;
    }
    for (k, v) in config {
        if v.is_null() {
            o.config.remove(&k);
        } else {
            o.config.insert(k, v);
        }
    }
    o.car_changes += 1;
    e.db().update_car(c.clone())?;
    drop(record);
    put_owner(e, car, &o)?;
    if renamed {
        e.emit(crate::Event::Fleet { car, change: "renamed", name: Some(c.name.clone()) });
    }
    if sold.is_some() {
        e.emit(crate::Event::Fleet { car, change: "sold", name: None });
    }
    // (its trim, model, year or time zone, which every page that names the car shows)
    if typed && !renamed {
        e.emit(crate::Event::Fleet { car, change: "config", name: None });
    }
    Ok(Patched::Done(self::car(e, car)?))
}

/// The key of the car's picture bytes before they were kept by etag (still read, and left when a picture is replaced).
fn picture_key(car: CarId) -> String {
    format!("car/{car}/picture")
}

/// The key a picture of this etag is kept under.
fn picture_key_of(car: CarId, etag: &str) -> String {
    format!("car/{car}/picture/{etag}")
}

/// Takes bytes away that no record names any more. A failure is only logged: the change is already made, and what
/// stays is unreachable.
fn drop_picture_bytes(e: &Engine, car: CarId, key: &str) {
    if let Err(err) = e.db().kv().delete(NS, key) {
        tracing::warn!(car, error = %err, "a car's old picture bytes could not be removed");
    }
}

fn crop_invalid(why: &'static str) -> QueryError {
    QueryError::invalid("crop", why)
}

/// A car's picture as kept: what the first bytes say it is (never what a client called it), its etag (of the bytes
/// now) and the bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredPicture {
    pub kind: PictureKind,
    pub etag: String,
    pub bytes: Vec<u8>,
}

/// `GET /cars/{car}/picture`: the car's picture, `None` when it has none (or the bytes are gone or are not a picture).
pub fn picture(e: &Engine, car: CarId) -> QResult<Option<StoredPicture>> {
    e.db().entry(car)?.ok_or(QueryError::NoSuchCar)?;
    let Some(meta) = owner(e, car)?.picture else { return Ok(None) };
    let Some(bytes) = e.db().kv().get(NS, &meta.bytes_key(car))? else { return Ok(None) };
    let Some(kind) = PictureKind::of(&bytes) else { return Ok(None) };
    Ok(Some(StoredPicture { kind, etag: car_picture::etag(&bytes), bytes }))
}

/// `PUT /cars/{car}/picture`: keeps a checked and cleaned picture ([`car_picture::clean`]) with the crop box the
/// drawing shows (the whole picture when none is given). One change at a time, with the car's `version`: the
/// bytes are written first under a key of their own etag, then the record that names them, then the old bytes are
/// taken away. A failed write of the record leaves the old picture whole.
pub fn put_picture(
    e: &Engine,
    car: CarId,
    version: u64,
    pic: &Clean,
    crop: Option<Crop>,
) -> QResult<Patched<CarDetail>> {
    let crop = crop.unwrap_or_else(|| Crop::fit(pic.width, pic.height));
    crop.check(pic.width, pic.height).map_err(crop_invalid)?;
    let _one = crate::lock(&e.inner.claim);
    e.db().entry(car)?.ok_or(QueryError::NoSuchCar)?;
    let mut o = owner(e, car)?;
    if version != o.car_changes + 1 {
        return Ok(Patched::Stale { version: o.car_changes + 1 });
    }
    let etag = car_picture::etag(&pic.bytes);
    let key = picture_key_of(car, &etag);
    let old = o.picture.as_ref().map(|m| m.bytes_key(car));
    e.db().kv().put(NS, &key, &pic.bytes)?;
    o.picture = Some(PictureMeta {
        key: key.clone(),
        kind: pic.kind,
        etag,
        width: pic.width,
        height: pic.height,
        crop,
        updated_ms: now_ms(),
    });
    o.car_changes += 1;
    if let Err(err) = put_owner(e, car, &o) {
        // the record still names the old bytes: the new ones are not wanted (unless they are the same key)
        if old.as_deref() != Some(key.as_str()) {
            drop_picture_bytes(e, car, &key);
        }
        return Err(err);
    }
    if let Some(old) = old.filter(|k| *k != key) {
        drop_picture_bytes(e, car, &old);
    }
    Ok(Patched::Done(self::car(e, car)?))
}

/// `PATCH /cars/{car}/picture`: moves the crop box of the picture the car has (`404 no_picture` when it has none).
/// The picture's bytes and etag stay, so a browser does not load it again.
pub fn patch_picture_crop(e: &Engine, car: CarId, version: u64, crop: Crop) -> QResult<Patched<CarDetail>> {
    let _one = crate::lock(&e.inner.claim);
    e.db().entry(car)?.ok_or(QueryError::NoSuchCar)?;
    let mut o = owner(e, car)?;
    if version != o.car_changes + 1 {
        return Ok(Patched::Stale { version: o.car_changes + 1 });
    }
    let Some(meta) = o.picture.as_mut() else { return Err(QueryError::NotFound("no_picture")) };
    crop.check(meta.width, meta.height).map_err(crop_invalid)?;
    meta.crop = crop;
    meta.updated_ms = now_ms();
    o.car_changes += 1;
    put_owner(e, car, &o)?;
    Ok(Patched::Done(self::car(e, car)?))
}

/// `DELETE /cars/{car}/picture`: takes the picture away (`404 no_picture` when there is none): the record first, then
/// the bytes (a failure to remove them is logged and does not undo the change).
pub fn delete_picture(e: &Engine, car: CarId, version: u64) -> QResult<Patched<CarDetail>> {
    let _one = crate::lock(&e.inner.claim);
    e.db().entry(car)?.ok_or(QueryError::NoSuchCar)?;
    let mut o = owner(e, car)?;
    if version != o.car_changes + 1 {
        return Ok(Patched::Stale { version: o.car_changes + 1 });
    }
    let Some(old) = o.picture.take() else { return Err(QueryError::NotFound("no_picture")) };
    o.car_changes += 1;
    put_owner(e, car, &o)?;
    drop_picture_bytes(e, car, &old.bytes_key(car));
    Ok(Patched::Done(self::car(e, car)?))
}

/// A stretch of days with free Supercharging (`to_date` null: no end yet), dates as `YYYY-MM-DD`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreeRange {
    pub from_date: String,
    pub to_date: Option<String>,
}

/// A price per kWh in one currency (`currency`: three letters).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricePerKwh {
    pub value: f64,
    pub currency: String,
}

/// What an admin set for a car's battery, range, consumption and software (`/cars/{car}/settings`). The battery,
/// efficiency and software answers read it with [`settings_of`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CarSettings {
    /// `auto`, `lfp` or `nca_nmc`.
    pub chemistry: String,
    pub free_supercharging: Vec<FreeRange>,
    pub capacity_new_kwh: Option<f64>,
    pub full_range_new_km: Option<f64>,
    pub warranty_threshold_pct: f64,
    pub efficiency_wh_per_km_override: Option<f64>,
    pub software_version_typed: Option<String>,
    /// Whether the car's import fills what its live history lacks: null follows the server setting.
    #[serde(default)]
    pub import_gap_fill: Option<bool>,
    /// The day (YYYY-MM-DD, the car's local date) the battery pack was replaced, and the new pack's usable capacity
    /// when new: the battery figures follow the new pack from then on.
    #[serde(default)]
    pub pack_replaced_date: Option<String>,
    #[serde(default)]
    pub pack_new_kwh: Option<f64>,
    /// The order the car's live inputs win in where two cover the same time (null: the default, SMO, the Tesla API,
    /// TeslaFi, local TeslaMate). Absent on records written before it was kept: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_order: Option<model::SourceOrder>,
    /// A price the owner typed for the car. No charge gets a cost from it: the pages offer its currency where one is
    /// asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_price_per_kwh: Option<PricePerKwh>,
}

impl Default for CarSettings {
    fn default() -> CarSettings {
        CarSettings {
            chemistry: "auto".into(),
            free_supercharging: Vec::new(),
            capacity_new_kwh: None,
            full_range_new_km: None,
            warranty_threshold_pct: 70.0,
            efficiency_wh_per_km_override: None,
            software_version_typed: None,
            import_gap_fill: None,
            pack_replaced_date: None,
            pack_new_kwh: None,
            source_order: None,
            default_price_per_kwh: None,
        }
    }
}

/// Whether a car's import fills what its live history lacks: its own setting, else the server's.
pub(crate) fn gap_fill_on(e: &Engine, car: CarId) -> QResult<bool> {
    Ok(settings_of(e, car)?.import_gap_fill.unwrap_or_else(|| e.import_gap_fill()))
}

/// The order a car's live inputs win in: its own setting, else the default (also for a car whose record can't be
/// read: the fusion never fails over it).
pub(crate) fn source_order_of(e: &Engine, car: CarId) -> model::SourceOrder {
    settings_of(e, car).ok().and_then(|s| s.source_order).unwrap_or_default()
}

/// A car's settings as an admin set them (the defaults until then).
pub fn settings_of(e: &Engine, car: CarId) -> QResult<CarSettings> {
    Ok(owner(e, car)?.settings)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Chemistry {
    pub setting: String,
    /// What the car's data says (`lfp`, `nca_nmc`); null until it can be told.
    pub detected: Option<&'static str>,
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SettingsView {
    pub version: u64,
    pub battery_chemistry: Chemistry,
    pub free_supercharging: Vec<FreeRange>,
    pub capacity_new_kwh: Option<f64>,
    pub full_range_new_km: Option<f64>,
    pub warranty_threshold_pct: f64,
    pub efficiency_wh_per_km_override: Option<f64>,
    pub software_version_typed: Option<String>,
    /// The car's own choice (null: the server's), and whether filling is on for it now.
    pub import_gap_fill: Option<bool>,
    pub import_gap_fill_on: bool,
    pub pack_replaced_date: Option<String>,
    pub pack_new_kwh: Option<f64>,
    /// The owner's typed price (null: none). No charge gets a cost from it.
    pub default_price_per_kwh: Option<PricePerKwh>,
    /// What the car's build gives for the three reference values when the owner has typed none (the inputs'
    /// prefill; the owner's value, where typed, still wins), and where it comes from (`vehicle_info`, else null).
    pub capacity_new_kwh_default: Option<f64>,
    pub full_range_new_km_default: Option<f64>,
    pub efficiency_wh_per_km_default: Option<f64>,
    pub defaults_source: Option<&'static str>,
    /// The server's `import_gap_fill.enabled` (what a null `import_gap_fill` follows).
    pub import_gap_fill_default: bool,
    /// The order the car's live inputs win in, highest first (the car's choice, else the default), and the default.
    pub source_order: Vec<&'static str>,
    pub source_order_default: Vec<&'static str>,
    /// Each live input, in `source_order`'s order: whether it is set up or feeding this car, and its newest data.
    pub inputs: Vec<InputSetup>,
    /// The car's imported history, by site (empty when none).
    pub imports: Vec<ImportHeld>,
}

/// One live input of a car's settings (`inputs`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InputSetup {
    pub kind: &'static str,
    pub label: &'static str,
    /// Set up for or feeding this car: SMO with a bridge key or logs, an API that sent the car's data. (The web side
    /// answers the Tesla API, TeslaFi and local TeslaMate itself: on only while a vehicle of that service is linked
    /// to the car now, so a removed connection is off again.)
    pub on: bool,
    pub last_ms: Option<u64>,
}

/// One import site's history of a car (`imports`): the first and last time it covers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportHeld {
    pub site: &'static str,
    pub label: String,
    pub from_ms: u64,
    pub to_ms: u64,
}

/// The newest data of one live input of a car.
fn input_last_ms(meta: &records::CarMeta, i: model::Input) -> Option<u64> {
    match i {
        model::Input::Smo => meta.newest_ms,
        model::Input::TeslaApi | model::Input::TeslafiApi | model::Input::TeslamateLocal => meta.api_times(i).0,
        model::Input::WallConnector => None,
    }
}

/// Each live input of a car in the car's order, with whether the engine has it set up and its newest data.
fn inputs_of(e: &Engine, c: &model::Car, order: &model::SourceOrder) -> QResult<Vec<InputSetup>> {
    let meta = records::meta(e.db(), c.id)?;
    Ok(order
        .iter()
        .map(|i| {
            let on = match i {
                model::Input::Smo => !c.vehicle_keys.is_empty() || c.inputs.contains(i) || meta.decoded > 0,
                model::Input::TeslaApi | model::Input::TeslafiApi | model::Input::TeslamateLocal => {
                    c.inputs.contains(i)
                }
                model::Input::WallConnector => false,
            };
            InputSetup { kind: i.word(), label: i.name(), on, last_ms: input_last_ms(&meta, i) }
        })
        .collect())
}

/// The span a car's imported points of `site` cover, from its sample stream (the first day's first point to the
/// last day's last, of the days that read).
fn import_points_span(e: &Engine, car: CarId, site: model::ImportSite) -> QResult<Option<(u64, u64)>> {
    let stream = model::Stream::of_site(site);
    let days = e.db().days_past_damage::<model::Sample>(car, stream)?;
    const DAY: u64 = 86_400_000;
    // the times alone: no field of the points is needed (they are in time order)
    let times = |day: u64| -> QResult<Vec<u64>> {
        Ok(e.db().read_fields_past_damage::<model::Sample>(car, stream, day, day.saturating_add(DAY), &[])?.t_ms)
    };
    let mut lo = None;
    for d in &days {
        lo = times(d.start_ms)?.first().copied();
        if lo.is_some() {
            break;
        }
    }
    let Some(lo) = lo else { return Ok(None) };
    for d in days.iter().rev() {
        if let Some(&hi) = times(d.start_ms)?.last() {
            return Ok(Some((lo, hi.max(lo))));
        }
    }
    Ok(None)
}

/// The car's imported history, by site: where its points are, else where its rows are.
pub(crate) fn imports_of(e: &Engine, car: CarId) -> QResult<Vec<ImportHeld>> {
    let mut rows: Option<[Option<(u64, u64)>; model::ImportSite::ALL.len()]> = None;
    let mut out = Vec::new();
    for site in model::ImportSite::ALL {
        let span = match import_points_span(e, car, site)? {
            Some(s) => Some(s),
            None => {
                let has_rows = e.db().entry(car)?.is_some_and(|x| {
                    let t = x.summary.tally.of_site(site);
                    t.drives + t.charges > 0
                });
                if has_rows {
                    if rows.is_none() {
                        rows = Some(import_row_spans(e, car)?);
                    }
                    rows.as_ref().and_then(|r| r.get(site.index()).copied().flatten())
                } else {
                    None
                }
            }
        };
        if let Some((from_ms, to_ms)) = span {
            let label = model::Origin::Import(site).label();
            out.push(ImportHeld { site: site.word(), label, from_ms, to_ms });
        }
    }
    Ok(out)
}

/// Where each import site's drives and charges are (by [`model::ImportSite::index`]).
fn import_row_spans(e: &Engine, car: CarId) -> QResult<[Option<(u64, u64)>; model::ImportSite::ALL.len()]> {
    let mut by: [Option<(u64, u64)>; model::ImportSite::ALL.len()] = Default::default();
    fn gather<T: db::Item>(
        e: &Engine,
        car: CarId,
        by: &mut [Option<(u64, u64)>; model::ImportSite::ALL.len()],
    ) -> QResult<()> {
        super::reports::overlapping::<T>(e, car, 0, u64::MAX, Some(model::Source::Teslamate), false, |r| {
            if let Some(slot) = r.source().site().and_then(|site| by.get_mut(site.index())) {
                let (a, b) = (r.start_ms(), r.end_ms().max(r.start_ms()));
                *slot = Some(slot.map_or((a, b), |(x, y)| (x.min(a), y.max(b))));
            }
            Ok(true)
        })
    }
    gather::<model::Drive>(e, car, &mut by)?;
    gather::<model::Charge>(e, car, &mut by)?;
    Ok(by)
}

fn settings_view(e: &Engine, c: &model::Car, o: &Owner, d: VehicleDefaults) -> QResult<SettingsView> {
    let s = &o.settings;
    let order = s.source_order.unwrap_or_default();
    Ok(SettingsView {
        version: o.settings_changes + 1,
        battery_chemistry: {
            let found = detected_chemistry(e, c, o)?;
            Chemistry {
                setting: s.chemistry.clone(),
                detected: found.as_ref().map(|f| f.value),
                evidence: found.and_then(|f| f.evidence),
            }
        },
        free_supercharging: s.free_supercharging.clone(),
        capacity_new_kwh: s.capacity_new_kwh,
        full_range_new_km: s.full_range_new_km,
        warranty_threshold_pct: s.warranty_threshold_pct,
        efficiency_wh_per_km_override: s.efficiency_wh_per_km_override,
        software_version_typed: s.software_version_typed.clone(),
        import_gap_fill: s.import_gap_fill,
        import_gap_fill_on: s.import_gap_fill.unwrap_or_else(|| e.import_gap_fill()),
        pack_replaced_date: s.pack_replaced_date.clone(),
        pack_new_kwh: s.pack_new_kwh,
        default_price_per_kwh: s.default_price_per_kwh.clone(),
        capacity_new_kwh_default: d.usable_new_kwh(),
        full_range_new_km_default: d.full_range_new_km,
        efficiency_wh_per_km_default: d.efficiency_wh_per_km,
        defaults_source: (d.usable_new_kwh().is_some()
            || d.full_range_new_km.is_some()
            || d.efficiency_wh_per_km.is_some())
        .then_some(VehicleDefaults::SOURCE),
        import_gap_fill_default: e.import_gap_fill(),
        source_order: order.words(),
        source_order_default: model::SourceOrder::default().words(),
        inputs: inputs_of(e, c, &order)?,
        imports: imports_of(e, c.id)?,
    })
}

/// `GET /cars/{car}/settings`.
pub fn car_settings(e: &Engine, car: CarId) -> QResult<Scoped<SettingsView>> {
    let c = car_of(e, car)?;
    let o = owner(e, car)?;
    let d = vehicle_defaults_of(e, &c, &o)?;
    Ok(scoped(&c, settings_view(e, &c, &o, d)?))
}

const CHEMISTRIES: &[&str] = &["auto", "lfp", "nca_nmc"];

/// `source_order`: every live input's word exactly once (`Some(None)`: null, the default).
fn source_order(v: &serde_json::Value, errs: &mut Errs) -> Option<Option<model::SourceOrder>> {
    const WHAT: &str = "Must list smo, tesla_api, teslafi_api and teslamate_local, each once, highest first (or null for the default order).";
    match v {
        serde_json::Value::Null => Some(None),
        serde_json::Value::Array(list) => {
            let words: Option<Vec<model::Input>> =
                list.iter().map(|w| w.as_str().and_then(model::Input::from_word)).collect();
            match words.as_deref().and_then(model::SourceOrder::new) {
                Some(o) => Some(Some(o)),
                None => {
                    errs.rule("source_order", WHAT);
                    None
                }
            }
        }
        // (a wrong type breaks the same rule: 422, as the contract says)
        serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_)
        | serde_json::Value::Object(_) => {
            errs.rule("source_order", WHAT);
            None
        }
    }
}
const MAX_RANGES: usize = 100;

/// A number field (`Some(None)`: null, when `nullable`) within `lo..=hi`.
fn number(body: &Body, k: &str, lo: f64, hi: f64, nullable: bool, errs: &mut Errs) -> Option<Option<f64>> {
    let v = body.get(k)?;
    if v.is_null() {
        if nullable {
            return Some(None);
        }
        errs.bad(k, "Must be a number.");
        return None;
    }
    match v.as_f64().filter(|x| x.is_finite() && !v.is_boolean()) {
        Some(x) if (lo..=hi).contains(&x) => Some(Some(x)),
        Some(_) => {
            errs.rule(k, &format!("Must be between {lo} and {hi}."));
            None
        }
        None => {
            errs.bad(k, if nullable { "Must be a number or null." } else { "Must be a number." });
            None
        }
    }
}

/// `default_price_per_kwh`: `{ value, currency }` (0 to 100000 a kWh, three letters), or null to forget it.
fn price_per_kwh(v: &serde_json::Value, errs: &mut Errs) -> Option<Option<PricePerKwh>> {
    const K: &str = "default_price_per_kwh";
    let m = match v {
        serde_json::Value::Null => return Some(None),
        serde_json::Value::Object(m) => m,
        _ => {
            errs.bad(K, "Send { \"value\": 0.15, \"currency\": \"USD\" } or null.");
            return None;
        }
    };
    for k in m.keys().filter(|k| *k != "value" && *k != "currency") {
        errs.bad(&format!("{K}.{k}"), "Unknown field.");
    }
    let value = match m.get("value").and_then(serde_json::Value::as_f64).filter(|x| x.is_finite()) {
        Some(x) if (0.0..=places::price::MAX_PER_KWH).contains(&x) => Some(x),
        Some(_) => {
            errs.rule(&format!("{K}.value"), "Must be between 0 and 100000.");
            None
        }
        None => {
            errs.bad(&format!("{K}.value"), "Must be a number.");
            None
        }
    };
    let currency = match m.get("currency").and_then(serde_json::Value::as_str).map(str::trim) {
        Some(c) if c.len() == 3 && c.chars().all(|x| x.is_ascii_alphabetic()) => Some(c.to_ascii_uppercase()),
        _ => {
            errs.rule(&format!("{K}.currency"), "Three letters, such as USD or EUR.");
            None
        }
    };
    Some(Some(PricePerKwh { value: value?, currency: currency? }))
}

fn date(s: &str) -> Option<chrono::NaiveDate> {
    if s.len() != 10 {
        return None;
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// `2026.38.4` style: a four-digit year, a week of one or two digits, and up to two more parts of up to three.
fn software_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    let digits = |p: &str, lo: usize, hi: usize| (lo..=hi).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    (2..=4).contains(&parts.len())
        && digits(parts[0], 4, 4)
        && digits(parts[1], 1, 2)
        && parts[2..].iter().all(|p| digits(p, 1, 3))
}

fn ranges(v: &serde_json::Value, errs: &mut Errs) -> Option<Vec<FreeRange>> {
    let Some(list) = v.as_array() else {
        errs.bad("free_supercharging", "Must be a list of { from_date, to_date }.");
        return None;
    };
    if list.len() > MAX_RANGES {
        errs.rule("free_supercharging", &format!("At most {MAX_RANGES} ranges."));
        return None;
    }
    let mut out: Vec<(usize, chrono::NaiveDate, Option<chrono::NaiveDate>)> = Vec::new();
    for (i, r) in list.iter().enumerate() {
        let Some(m) = r.as_object() else {
            errs.bad(&format!("free_supercharging.{i}"), "Must be { from_date, to_date }.");
            continue;
        };
        for k in m.keys() {
            if k != "from_date" && k != "to_date" {
                errs.bad(&format!("free_supercharging.{i}.{k}"), "Unknown field.");
            }
        }
        let from = match m.get("from_date") {
            Some(serde_json::Value::String(s)) => date(s),
            _ => None,
        };
        let to = match m.get("to_date") {
            None | Some(serde_json::Value::Null) => Some(None),
            Some(serde_json::Value::String(s)) => date(s).map(Some),
            Some(_) => None,
        };
        match (from, to) {
            (None, _) => errs.rule(&format!("free_supercharging.{i}.from_date"), "A date as YYYY-MM-DD."),
            (_, None) => {
                errs.rule(&format!("free_supercharging.{i}.to_date"), "A date as YYYY-MM-DD, or null for no end.")
            }
            (Some(a), Some(Some(b))) if b < a => {
                errs.rule(&format!("free_supercharging.{i}.to_date"), "Must not be before from_date.")
            }
            (Some(a), Some(b)) => out.push((i, a, b)),
        }
    }
    if !errs.bad.is_empty() || !errs.rule.is_empty() {
        return None;
    }
    out.sort_by_key(|r| r.1);
    for w in out.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if a.2.is_none_or(|end| b.1 <= end) {
            let (x, y) = (a.0.min(b.0) + 1, a.0.max(b.0) + 1);
            errs.rule("free_supercharging", &format!("Ranges {x} and {y} share days: a day can be in one range only."));
            return None;
        }
    }
    Some(
        out.into_iter()
            .map(|(_, a, b)| FreeRange {
                from_date: a.format("%Y-%m-%d").to_string(),
                to_date: b.map(|b| b.format("%Y-%m-%d").to_string()),
            })
            .collect(),
    )
}

/// `PATCH /cars/{car}/settings`: only the fields sent change. One change at a time; a stale `version` changes
/// nothing. The consumption factor override is the one the car's range figures use from then on.
pub fn patch_settings(e: &Engine, car: CarId, body: &Body) -> QResult<Patched<Scoped<SettingsView>>> {
    let mut errs = Errs::default();
    let known = [
        "battery_chemistry",
        "free_supercharging",
        "capacity_new_kwh",
        "full_range_new_km",
        "warranty_threshold_pct",
        "efficiency_wh_per_km_override",
        "software_version_typed",
        "import_gap_fill",
        "pack_replaced_date",
        "pack_new_kwh",
        "source_order",
        "default_price_per_kwh",
    ];
    let version = errs.head(body, &known);
    let chemistry = match body.get("battery_chemistry") {
        None => None,
        Some(serde_json::Value::Object(m)) if m.keys().any(|k| k != "setting") => {
            for k in m.keys().filter(|k| *k != "setting") {
                errs.bad(&format!("battery_chemistry.{k}"), "Unknown field.");
            }
            None
        }
        Some(serde_json::Value::Object(m)) => match m.get("setting") {
            Some(serde_json::Value::String(s)) if CHEMISTRIES.contains(&s.as_str()) => Some(s.clone()),
            Some(serde_json::Value::String(_)) => {
                errs.rule("battery_chemistry.setting", "Must be auto, lfp or nca_nmc.");
                None
            }
            _ => {
                errs.bad("battery_chemistry", "Send { \"setting\": \"auto\" | \"lfp\" | \"nca_nmc\" }.");
                None
            }
        },
        Some(_) => {
            errs.bad("battery_chemistry", "Send { \"setting\": \"auto\" | \"lfp\" | \"nca_nmc\" }.");
            None
        }
    };
    let free = body.get("free_supercharging").and_then(|v| ranges(v, &mut errs));
    let capacity = number(body, "capacity_new_kwh", 10.0, 250.0, true, &mut errs);
    let range = number(body, "full_range_new_km", 100.0, 1500.0, true, &mut errs);
    let warranty = number(body, "warranty_threshold_pct", 50.0, 95.0, false, &mut errs);
    let efficiency = number(body, "efficiency_wh_per_km_override", 60.0, 500.0, true, &mut errs);
    let software = match body.get("software_version_typed") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => Some(None),
        Some(serde_json::Value::String(s)) if software_version(s.trim()) => Some(Some(s.trim().to_string())),
        Some(serde_json::Value::String(_)) => {
            errs.rule("software_version_typed", "A version such as 2026.38.4.");
            None
        }
        Some(_) => {
            errs.bad("software_version_typed", "Must be text or null.");
            None
        }
    };
    let gap_fill = match body.get("import_gap_fill") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(serde_json::Value::Bool(b)) => Some(Some(*b)),
        Some(_) => {
            errs.bad("import_gap_fill", "Must be true, false or null (the server's setting).");
            None
        }
    };
    let pack_date = match body.get("pack_replaced_date") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => Some(None),
        Some(serde_json::Value::String(s)) if date(s.trim()).is_some() => Some(Some(s.trim().to_string())),
        Some(_) => {
            errs.rule("pack_replaced_date", "A date as YYYY-MM-DD, or null.");
            None
        }
    };
    let pack_kwh = number(body, "pack_new_kwh", 10.0, 250.0, true, &mut errs);
    let order = body.get("source_order").and_then(|v| source_order(v, &mut errs));
    let default_price = body.get("default_price_per_kwh").and_then(|v| price_per_kwh(v, &mut errs));
    let one = crate::lock(&e.inner.claim);
    // the car's record is read and written back under its own lock (the pipeline's VIN and key changes take it too)
    let record = crate::lock(&e.inner.car_record);
    // (the stored record, not the zone worked out for it: it is written back)
    let mut c = e.db().car(car)?.ok_or(QueryError::NoSuchCar)?;
    let mut o = owner(e, car)?;
    if errs.bad.is_empty()
        && let Some(v) = version
        && v != o.settings_changes + 1
    {
        return Ok(Patched::Stale { version: o.settings_changes + 1 });
    }
    errs.check()?;
    let s = &mut o.settings;
    if let Some(x) = chemistry {
        s.chemistry = x;
    }
    let mut free_changed = false;
    if let Some(x) = free {
        free_changed = s.free_supercharging != x;
        s.free_supercharging = x;
    }
    if let Some(x) = capacity {
        s.capacity_new_kwh = x;
    }
    if let Some(x) = range {
        s.full_range_new_km = x;
    }
    if let Some(Some(x)) = warranty {
        s.warranty_threshold_pct = x;
    }
    if let Some(x) = software {
        s.software_version_typed = x;
    }
    if let Some(x) = gap_fill {
        s.import_gap_fill = x;
    }
    if let Some(x) = pack_date {
        s.pack_replaced_date = x;
    }
    if let Some(x) = pack_kwh {
        s.pack_new_kwh = x;
    }
    if let Some(x) = default_price {
        s.default_price_per_kwh = x;
    }
    // (null and the default list are the same order: no rebuild between them)
    let order_changed = order.is_some_and(|x| x.unwrap_or_default() != s.source_order.unwrap_or_default());
    if let Some(x) = order {
        s.source_order = x;
    }
    if let Some(x) = efficiency {
        let before = s.efficiency_wh_per_km_override;
        s.efficiency_wh_per_km_override = x;
        let factor = match (before, x) {
            (None, Some(v)) => {
                o.efficiency_before = c.efficiency_wh_km;
                Some(v)
            }
            (Some(_), Some(v)) => Some(v),
            (Some(_), None) => o.efficiency_before.take(),
            (None, None) => c.efficiency_wh_km,
        };
        if factor != c.efficiency_wh_km {
            c.efficiency_wh_km = factor;
            e.db().update_car(c.clone())?;
        }
    }
    drop(record);
    o.settings_changes += 1;
    put_owner(e, car, &o)?;
    drop(one);
    if order_changed {
        e.rebuild_for_order(car)?;
    }
    if free_changed {
        // (what its DC charges cost is worked out as they are read; one free no longer takes its place's price)
        e.emit(crate::Event::Rows { car, kinds: vec!["charges"], from_ms: 0, to_ms: crate::now_ms() });
        e.place_costs_in(car, 0, u64::MAX);
    }
    let d = vehicle_defaults_of(e, &c, &o)?;
    Ok(Patched::Done(scoped(&c, settings_view(e, &c, &o, d)?)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    /// The newest judged log of a car is kept by what its days are stored as, not by the record read of them still
    /// being kept in memory: a day put out of the day records kept (as a list over hundreds of cars with big days
    /// does) is not read into a record again while its bytes are the same, and other bytes are.
    #[test]
    fn the_newest_judged_log_is_kept_by_its_days_stored_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let e = Engine::new(db::Db::open(&data, v, db::Options::default()).unwrap(), store, crate::Options::default());
        let (car, d): (CarId, u32) = (7, 20454);
        let put = |status: &str| {
            let mut rec = records::DayRec::default();
            for (n, s) in [(100, status), (101, "waiting")] {
                let entry = records::LogEntry {
                    key: "0dd1000000a4".into(),
                    outcome: records::Outcome::Hole { from_ms: 0, to_ms: 1, reason: "failed_check".into() },
                    profile: "tesla-3y".into(),
                    rules: 1,
                    usable: s != "failed",
                    status: s.into(),
                    reason: (s == "failed").then(|| "made-up bad signature".into()),
                    done_ms: 1,
                    internal_gps: None,
                };
                rec.logs.insert(format!("0dd1000000a4_20260101T0{}0000Z_{n}.log.xz", n - 92), entry);
            }
            e.db().kv().put("engine", &format!("car/{car}/day/{d}"), &serde_json::to_vec(&rec).unwrap()).unwrap();
        };
        let meta = records::CarMeta { days: [d].into(), ..records::CarMeta::default() };
        let read = || records::DAYS_READ_HERE.get();
        put("failed");
        let first = last_judged(&e, car, &meta).unwrap();
        assert_eq!(first.as_ref().map(|j| j.1.as_str()), Some("failed"));
        let n = read();
        records::forget_kept_day(e.db(), car, d);
        assert_eq!(last_judged(&e, car, &meta).unwrap(), first);
        assert_eq!(read(), n, "not read into a record again");
        // other bytes: read again, and what they say
        put("verified");
        records::forget_kept_day(e.db(), car, d);
        assert_eq!(last_judged(&e, car, &meta).unwrap().map(|j| j.1), Some("verified".to_string()));
        assert_eq!(read(), n + 1);
    }

    /// A loop shared out to threads gives its items in the order of what it loops over, not in the order the parts
    /// end in (the first part ends last here), and the first part's error, not the first to happen.
    #[test]
    fn parts_put_back_in_order() {
        let all: Vec<usize> = (0..40).collect();
        let slow_first = |part: &[usize]| -> QResult<Vec<(usize, usize)>> {
            if part.first() == Some(&0) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Ok(part.iter().flat_map(|&i| [(i, 0), (i, 1)]).collect())
        };
        let want: Vec<(usize, usize)> = all.iter().flat_map(|&i| [(i, 0), (i, 1)]).collect();
        assert_eq!(in_parts(&all, 4, slow_first).unwrap(), want);
        assert_eq!(in_parts(&all[..3], 4, slow_first).unwrap(), want[..6]);
        assert!(in_parts(&all[..0], 4, slow_first).unwrap().is_empty());
        let errs = |part: &[usize]| -> QResult<Vec<usize>> {
            match part.first() {
                Some(10) => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    Err(QueryError::NotFound("second"))
                }
                Some(20) => Err(QueryError::NotFound("third")),
                _ => Ok(part.to_vec()),
            }
        };
        assert!(matches!(in_parts(&all, 4, errs), Err(QueryError::NotFound("second"))));
    }

    #[test]
    fn software_versions_and_dates() {
        assert!(software_version("2026.38.4") && software_version("2026.2") && software_version("2026.38.4.1"));
        assert!(!software_version("26.38") && !software_version("2026") && !software_version("2026.38.x"));
        assert!(date("2026-02-28").is_some() && date("2026-02-30").is_none() && date("2026-2-3").is_none());
    }

    #[test]
    fn source_orders_are_kept_and_older_records_read_as_the_default() {
        let old: CarSettings = serde_json::from_value(json!({
            "chemistry": "auto", "free_supercharging": [], "capacity_new_kwh": null, "full_range_new_km": null,
            "warranty_threshold_pct": 70.0, "efficiency_wh_per_km_override": null, "software_version_typed": null
        }))
        .unwrap();
        assert_eq!(old.source_order, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("source_order"), "nothing written until one is set");
        let order = model::SourceOrder::new(&[
            model::Input::TeslaApi,
            model::Input::Smo,
            model::Input::TeslafiApi,
            model::Input::TeslamateLocal,
        ]);
        let s = CarSettings { source_order: order, ..CarSettings::default() };
        let back: CarSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.source_order, order);
        let mut errs = Errs::default();
        assert_eq!(source_order(&json!(null), &mut errs), Some(None));
        assert_eq!(
            source_order(&json!(["tesla_api", "smo", "teslafi_api", "teslamate_local"]), &mut errs),
            Some(order)
        );
        for bad in [json!(["smo"]), json!("smo"), json!(["smo", "smo", "tesla_api", "teslafi_api"])] {
            let mut errs = Errs::default();
            assert_eq!(source_order(&bad, &mut errs), None);
            assert!(errs.rule.contains_key("source_order") && errs.bad.is_empty(), "{bad}");
        }
    }

    #[test]
    fn ranges_are_checked_and_kept_in_order() {
        let mut errs = Errs::default();
        let v = json!([{ "from_date": "2026-05-01", "to_date": null }, { "from_date": "2025-01-01", "to_date": "2025-12-31" }]);
        let r = ranges(&v, &mut errs).unwrap();
        assert_eq!(r[0].from_date, "2025-01-01");
        assert_eq!(r[1].to_date, None);
        let mut errs = Errs::default();
        let v = json!([{ "from_date": "2025-01-01", "to_date": null }, { "from_date": "2026-01-01", "to_date": null }]);
        assert!(ranges(&v, &mut errs).is_none());
        assert!(errs.rule.contains_key("free_supercharging"), "{:?}", errs.rule);
        let mut errs = Errs::default();
        let v = json!([{ "from_date": "2025-02-01", "to_date": "2025-01-01" }, { "from_date": 3 }]);
        assert!(ranges(&v, &mut errs).is_none());
        assert!(
            errs.rule.contains_key("free_supercharging.0.to_date")
                && errs.rule.contains_key("free_supercharging.1.from_date")
        );
    }
}

/// The lists' digest ([`crate::digest`]) against the store, writer by writer (made-up cars, VINs and keys only).
#[cfg(test)]
mod digest_tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use crate::records::{CarMeta, DayRec, LogEntry, Outcome};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// 2026-01-01T00:00:00Z (record day 20454).
    const T0_MS: u64 = 1_767_225_600_000;
    const D0: u32 = 20_454;
    const DAY_MS: u64 = 86_400_000;

    fn engine() -> (Engine, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let store = ingest::Store::new(data.join("can"), v.clone());
        let db = db::Db::open(&data, v, db::Options::default()).unwrap();
        (Engine::new(db, store, crate::Options::default()), dir)
    }

    fn entry(status: &str) -> LogEntry {
        LogEntry {
            key: "0dd1000000b1".into(),
            outcome: Outcome::Hole { from_ms: 0, to_ms: 1, reason: "failed_check".into() },
            profile: "tesla-3y".into(),
            rules: 1,
            usable: status != "failed",
            status: status.into(),
            reason: (status == "failed").then(|| "made-up bad signature".into()),
            done_ms: T0_MS,
            internal_gps: None,
        }
    }

    /// A day's record with logs at these hours.
    fn day_of(d: u32, logs: &[(u32, &str)]) -> DayRec {
        let mut rec = DayRec::default();
        for (i, &(hour, status)) in logs.iter().enumerate() {
            rec.logs.insert(format!("0dd1000000b1_202601{:02}T{hour:02}0000Z_{}.log.xz", d + 1, i + 1), entry(status));
        }
        rec
    }

    fn meta_of(days: &[u32]) -> CarMeta {
        let newest = days.iter().max().map(|&d| T0_MS + u64::from(d) * DAY_MS);
        CarMeta {
            days: days.iter().map(|d| D0 + d).collect(),
            first_ms: Some(T0_MS),
            newest_ms: newest,
            last_arrived_ms: newest,
            state_since_ms: newest,
            ..CarMeta::default()
        }
    }

    fn patch(e: &Engine, car: CarId, body: serde_json::Value) {
        let mut body = body.as_object().unwrap().clone();
        body.insert("version".into(), json!(super::car(e, car).unwrap().version));
        let Patched::Done(_) = patch_car(e, car, &body).unwrap() else { panic!("stale") };
    }

    /// Three cars: a Model 3 typed 2022 on 18-inch wheels whose rear left is under the door placard's, a car with a
    /// failed log a day older than its waiting ones, and a car that never uploaded.
    fn three(e: &Engine) -> Vec<CarId> {
        let db = e.db();
        let mut ids = Vec::new();
        for (i, (name, serial, key)) in [
            ("Placard", "E1EA7C", Some("0dd1000000b1")),
            ("Failed", "E1EA7D", Some("0dd1000000b2")),
            ("Never", "A1E26E", None),
        ]
        .into_iter()
        .enumerate()
        {
            let c = model::Car {
                id: 0,
                name: name.into(),
                vehicle_keys: key.map(|k| vec![k.to_string()]).unwrap_or_default(),
                preferred_key: None,
                vin: Some(VinInfo {
                    vin_prefix: format!("5YJ3{serial}F"),
                    model: Some('3'),
                    year: Some(2021 + i as u16),
                    plant: Some('F'),
                    via: 0x405,
                }),
                profile_setting: None,
                time_zone: "Europe/Amsterdam".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: T0_MS,
                inputs: Default::default(),
            };
            ids.push(db.create_car(c).unwrap().id);
        }
        patch(e, ids[0], json!({ "config": { "model": "Model 3", "model_year": 2022 } }));
        for (car, days) in [
            (ids[0], vec![(0, vec![(9, "verified")]), (1, vec![(9, "verified")])]),
            (ids[1], vec![(0, vec![(8, "verified"), (9, "failed")]), (1, vec![(8, "waiting")])]),
        ] {
            for (d, logs) in &days {
                records::put_day(db, car, D0 + d, &day_of(*d, logs)).unwrap();
            }
            records::put_meta(db, car, &meta_of(&days.iter().map(|(d, _)| *d).collect::<Vec<_>>())).unwrap();
        }
        for d in 0..2 {
            let rec = json!({ "stamp": "made-up", "can": { "wheel_type": 0 } });
            let key = format!("car/{}/day/{}", ids[0], D0 + d);
            db.kv().put(super::super::vehicle::NS, &key, &serde_json::to_vec(&rec).unwrap()).unwrap();
        }
        let low = [Some(2.9), Some(2.9), Some(2.0), Some(2.9)];
        for (car, tpms) in [(ids[0], low), (ids[1], [None; 4])] {
            let sample = model::Sample {
                t_ms: T0_MS + DAY_MS,
                soc: Some(60.0),
                charging: Some(false),
                tpms_bar: tpms,
                speed_kmh: Some(0.0),
                ..model::Sample::default()
            };
            let n = model::Now {
                car,
                at_ms: T0_MS + DAY_MS,
                state: Some(model::State::Online),
                sample,
                ..Default::default()
            };
            db.set_now(n).unwrap();
        }
        ids
    }

    /// The three lists over `cars`, the time they were asked left out.
    fn lists(e: &Engine, cars: &[CarId]) -> serde_json::Value {
        let whole = Paging { limit: Some(500), after: None };
        let mut v = json!({
            "attention": attention(e, cars, &whole).unwrap(),
            "cars": super::cars(e, cars, &CarsQuery::default(), &whole).unwrap(),
            "summary": summary(e, cars).unwrap(),
        });
        fn strip(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(m) => {
                    m.remove("as_of_ms");
                    m.values_mut().for_each(strip);
                }
                serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
                _ => {}
            }
        }
        strip(&mut v);
        v
    }

    /// The lists as the store gives them, the digest passed by (on this thread).
    fn lists_from_disk(e: &Engine, cars: &[CarId]) -> serde_json::Value {
        crate::digest_tests::BYPASS.set(true);
        let v = lists(e, cars);
        crate::digest_tests::BYPASS.set(false);
        v
    }

    /// The lists with the digest answer as the store does, and what the digest holds of each car is the store's.
    fn same(e: &Engine, cars: &[CarId], after: &str) {
        let got = lists(e, cars);
        assert_eq!(got, lists_from_disk(e, cars), "after {after}");
        // (and again, from what the digest kept)
        assert_eq!(lists(e, cars), got, "after {after}, asked again");
        for &c in cars {
            if let Err(why) = digest_agrees(e, c) {
                panic!("after {after}: {why}");
            }
        }
    }

    /// Test 2: each writer of a record the lists read, in turn, leaves the digest as the store has it.
    #[test]
    fn every_writer_keeps_the_digest_equal_to_disk() {
        let (e, _dir) = engine();
        let ids = three(&e);
        let (a, b) = (ids[0], ids[1]);
        let db = e.db();
        same(&e, &ids, "the start");
        assert!(lists(&e, &ids)["attention"].to_string().contains("tyre_low"), "the placard's low tyre");
        assert!(e.list_digest_known_for_tests(a).contains(&"placard".to_string()));
        patch(&e, b, json!({ "config": { "model": "Model Y" } }));
        same(&e, &ids, "patch_car");
        let version = owner(&e, a).unwrap().settings_changes + 1;
        let body = json!({ "version": version, "battery_chemistry": { "setting": "lfp" } });
        let Patched::Done(_) = patch_settings(&e, a, body.as_object().unwrap()).unwrap() else { panic!("stale") };
        same(&e, &ids, "patch_settings");
        patch(&e, a, json!({ "config": { "model_year": 2020 } }));
        same(&e, &ids, "a typed model year the placard follows");
        records::put_day(db, b, D0 + 2, &day_of(2, &[(7, "failed")])).unwrap();
        records::put_meta(db, b, &meta_of(&[0, 1, 2])).unwrap();
        same(&e, &ids, "a log's day and meta (as the pipeline writes them)");
        records::edit_day(db, b, D0 + 2, |r| r.logs.values_mut().for_each(|en| en.status = "verified".into())).unwrap();
        same(&e, &ids, "edit_day");
        records::put_day(db, b, D0 + 2, &DayRec::default()).unwrap();
        same(&e, &ids, "a day emptied (removed)");
        let mut api = records::ApiMetaRec::default();
        api.meta.car_type = Some("model3".into());
        api.meta.wheel_type = Some("Pinwheel18".into());
        records::put_api_meta(db, a, model::Input::TeslaApi, &api).unwrap();
        same(&e, &ids, "the Tesla API's values");
        let build = model::vehicle::TextBuild { car_type: Some("model3".into()), ..Default::default() };
        super::super::vehicle::put_imported(db, a, &build).unwrap();
        same(&e, &ids, "an import's build");
        let rec = json!({ "stamp": "made-up", "can": { "wheel_type": 3 } });
        let key = format!("car/{a}/day/{}", D0 + 1);
        db.kv().put(super::super::vehicle::NS, &key, &serde_json::to_vec(&rec).unwrap()).unwrap();
        same(&e, &ids, "a day's build readings kept (another wheel)");
        super::car(&e, a).unwrap();
        same(&e, &ids, "the car's page (its build brought up to date)");
        {
            let hold = records::Hold::of(db, Some(b));
            records::put_day(db, b, D0 + 3, &day_of(3, &[(6, "failed")])).unwrap();
            records::put_meta(db, b, &meta_of(&[0, 1, 3])).unwrap();
            hold.write().unwrap();
        }
        same(&e, &ids, "a day of logs held and written");
        // a full rebuild's switch: the car's records removed and copied over straight in the store
        db.kv().delete(records::NS, &format!("car/{b}")).unwrap();
        db.kv().delete(records::NS, &format!("car/{b}/day/{}", D0 + 3)).unwrap();
        same(&e, &ids, "records removed straight");
        let m = serde_json::to_vec(&meta_of(&[0])).unwrap();
        db.kv().put(records::NS, &format!("car/{b}"), &m).unwrap();
        let d = serde_json::to_vec(&day_of(0, &[(5, "failed")])).unwrap();
        db.kv().put(records::NS, &format!("car/{b}/day/{D0}"), &d).unwrap();
        same(&e, &ids, "records copied straight");
        db.kv().delete(NS, &owner_key(a)).unwrap();
        same(&e, &ids, "the owner record removed");
        db.kv().put(NS, &owner_key(a), br#"{"sold":true}"#).unwrap();
        same(&e, &ids, "an owner record written straight");
        let st = e.list_digest_stats().unwrap();
        assert!(st.notes > 0 && st.unsure > 0, "{st:?}");
    }

    /// Test 3: the digest takes one key's writes in the order the disk did: a write stopped after its rename and before
    /// its note holds the key's write lock, so a second write of the key cannot finish before it.
    #[test]
    fn notes_follow_write_order() {
        let (e, _dir) = engine();
        let car = three(&e)[0];
        let key = owner_key(car);
        let (parked_tx, parked_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let once = Arc::new(Mutex::new(Some((parked_tx, go_rx))));
        let k = key.clone();
        e.db().kv().after_write_for_tests(Some(Arc::new(move |ns: &str, key: &str| {
            if ns == NS && key == k {
                let taken = crate::lock(&once).take();
                if let Some((parked, go)) = taken {
                    parked.send(()).unwrap();
                    go.recv().unwrap();
                }
            }
        })));
        let o = |changes: u64| Owner { car_changes: changes, ..owner(&e, car).unwrap() };
        let (oa, ob) = (o(100), o(200));
        let ea = e.clone();
        let a = std::thread::spawn(move || put_owner(&ea, car, &oa).unwrap());
        parked_rx.recv().unwrap();
        assert!(e.db().kv().write_locked_for_tests(NS, &key).unwrap());
        let eb = e.clone();
        let b = std::thread::spawn(move || put_owner(&eb, car, &ob).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!b.is_finished(), "the second write finished while the first held the key");
        go_tx.send(()).unwrap();
        a.join().unwrap();
        b.join().unwrap();
        e.db().kv().after_write_for_tests(None);
        assert_eq!(owner(&e, car).unwrap().car_changes, 200);
        assert_eq!(listed_owner(&e, car).unwrap().car_changes, 200);
        digest_agrees(&e, car).unwrap();
    }

    /// Test 4: a value read from the store while a write of the car lands is not kept; the next read is the new one.
    #[test]
    fn fallback_never_installs_a_stale_value() {
        let (e, _dir) = engine();
        let car = three(&e)[1];
        e.list_digest_forget_for_tests();
        let was = owner(&e, car).unwrap().car_changes;
        // a write with its note lands between the read and the keep
        let ew = e.clone();
        let once = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let first = once.clone();
        e.list_digest_install_hook_for_tests(Some(Arc::new(move |c| {
            if c == car && first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let o = Owner { car_changes: 300, ..owner(&ew, c).unwrap() };
                put_owner(&ew, c, &o).unwrap();
            }
        })));
        assert_eq!(listed_owner(&e, car).unwrap().car_changes, was, "what it read");
        let fallbacks = e.list_digest_stats().unwrap().fallbacks;
        assert_eq!(listed_owner(&e, car).unwrap().car_changes, 300);
        assert_eq!(e.list_digest_stats().unwrap().fallbacks, fallbacks, "the write's note, not a read");
        // a write with no note lands between the read and the keep: unknown, read again
        e.list_digest_forget_for_tests();
        once.store(true, std::sync::atomic::Ordering::SeqCst);
        let ew = e.clone();
        let first = once.clone();
        e.list_digest_install_hook_for_tests(Some(Arc::new(move |c| {
            if c == car && first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                ew.db()
                    .kv()
                    .put(records::NS, &format!("car/{c}"), &serde_json::to_vec(&meta_of(&[5])).unwrap())
                    .unwrap();
            }
        })));
        assert_eq!(listed_meta(&e, car).unwrap().days.len(), 2, "what it read");
        assert!(!e.list_digest_known_for_tests(car).contains(&"meta".to_string()));
        assert_eq!(listed_meta(&e, car).unwrap().days, [D0 + 5].into());
        e.list_digest_install_hook_for_tests(None);
        digest_agrees(&e, car).unwrap();
    }

    /// The engine and car [`meta_before_write`] looks at, and the meta records' newest times it saw.
    type HeldAt = (Engine, CarId, Vec<Option<u64>>);

    thread_local! {
        /// The engine whose digest [`meta_before_write`] looks at, and the meta records it saw there.
        static HELD_AT: std::cell::RefCell<Option<HeldAt>> = const { std::cell::RefCell::new(None) };
    }

    /// Before each record a hold writes: what the lists' digest says of the car's meta record then.
    fn meta_before_write(_: &db::Db, key: &str) {
        HELD_AT.with_borrow_mut(|h| {
            if let Some((e, car, seen)) = h
                && key == format!("car/{car}")
            {
                seen.push(listed_meta(e, *car).unwrap().newest_ms);
            }
        });
    }

    /// Test 8: a meta record held while a day of logs is worked through is not listed until the hold writes it.
    #[test]
    fn held_meta_not_listed_until_written() {
        let (e, _dir) = engine();
        let car = three(&e)[1];
        let before = lists(&e, &[car]);
        let was = listed_meta(&e, car).unwrap().newest_ms;
        let hold = records::Hold::of(e.db(), Some(car));
        let newer = meta_of(&[0, 1, 4]);
        records::put_meta(e.db(), car, &newer).unwrap();
        records::put_day(e.db(), car, D0 + 4, &day_of(4, &[(3, "failed")])).unwrap();
        // held: the lists show the records as written
        assert_eq!(listed_meta(&e, car).unwrap().newest_ms, was);
        assert_eq!(lists(&e, &[car]), before);
        HELD_AT.set(Some((e.clone(), car, Vec::new())));
        records::BEFORE_WRITE.set(Some(meta_before_write));
        hold.write().unwrap();
        records::BEFORE_WRITE.set(None);
        let seen = HELD_AT.take().map(|h| h.2).unwrap_or_default();
        assert_eq!(seen, vec![was], "the meta record listed just before its write");
        drop(hold);
        let fallbacks = e.list_digest_stats().unwrap().fallbacks;
        assert_eq!(listed_meta(&e, car).unwrap().newest_ms, newer.newest_ms);
        assert_eq!(e.list_digest_stats().unwrap().fallbacks, fallbacks, "from the write's note");
        same(&e, &[car], "the hold's write");
        let codes = lists(&e, &[car])["attention"].to_string();
        assert!(codes.contains("trust_failed"), "{codes}");
    }

    /// The car's own page ([`super::car`]) while a hold keeps a newer meta record and day: what the hold keeps, as
    /// with the lists' digest off (only the lists read the records as written).
    #[test]
    fn car_page_reads_what_a_hold_keeps() {
        let (e, _dir) = engine();
        let car = three(&e)[1];
        lists(&e, &[car]);
        let hold = records::Hold::of(e.db(), Some(car));
        let mut newer = meta_of(&[0, 1, 4]);
        newer.last_arrived_ms = newer.newest_ms.map(|t| t + 60_000);
        records::put_meta(e.db(), car, &newer).unwrap();
        records::put_day(e.db(), car, D0 + 4, &day_of(4, &[(3, "failed")])).unwrap();
        let page = super::car(&e, car).unwrap();
        assert_eq!(page.item.now.since_ms, newer.state_since_ms, "the held meta's state");
        crate::digest_tests::BYPASS.set(true);
        let off = super::car(&e, car).unwrap();
        crate::digest_tests::BYPASS.set(false);
        assert_eq!(serde_json::to_value(&page).unwrap(), serde_json::to_value(&off).unwrap());
        // (the lists still show the records as written until the hold writes them)
        assert_ne!(listed_meta(&e, car).unwrap().newest_ms, newer.newest_ms);
        hold.write().unwrap();
        drop(hold);
        same(&e, &[car], "the hold's write");
    }

    /// An import's span is the first and last time of its points, read as times alone; it follows every write.
    #[test]
    fn an_imports_span_is_that_of_its_points() {
        use super::super::dayparts::tests::{a_car, engine};
        use model::ImportSite::{Teslafi, Teslamate};
        const DAY: u64 = 86_400_000;
        const T: u64 = 20_454 * DAY;
        let (_dir, e) = engine();
        let (car, other) = (a_car(&e), a_car(&e));
        let put = |car: CarId, site: model::ImportSite, from: u64, to: u64, times: &[u64]| {
            let pts: Vec<model::Sample> =
                times.iter().map(|&t_ms| model::Sample { t_ms, ..model::Sample::default() }).collect();
            e.db().write_points(car, model::Stream::of_site(site), from, to, &pts).unwrap();
        };
        // the spans, and that whole points say the same
        let spans = |car: CarId| -> Vec<(&'static str, u64, u64)> {
            let got: Vec<_> = imports_of(&e, car).unwrap().iter().map(|i| (i.site, i.from_ms, i.to_ms)).collect();
            let mut want = Vec::new();
            for site in model::ImportSite::ALL {
                let pts = e.db().read_points::<model::Sample>(car, model::Stream::of_site(site), 0, u64::MAX).unwrap();
                if let (Some(a), Some(b)) = (pts.first(), pts.last()) {
                    want.push((site.word(), a.t_ms, b.t_ms));
                }
            }
            assert_eq!(got, want);
            got
        };
        assert!(spans(car).is_empty());
        // one day, one point; then more of that day; then many days
        put(car, Teslamate, T, T + DAY, &[T + 5_000]);
        assert_eq!(spans(car), [("teslamate", T + 5_000, T + 5_000)]);
        put(car, Teslamate, T, T + DAY, &[T + 5_000, T + 9_000, T + DAY - 1]);
        assert_eq!(spans(car), [("teslamate", T + 5_000, T + DAY - 1)]);
        put(car, Teslamate, T + 40 * DAY, T + 41 * DAY, &[T + 40 * DAY, T + 40 * DAY + 1_000]);
        assert_eq!(spans(car), [("teslamate", T + 5_000, T + 40 * DAY + 1_000)]);
        // a second site; the last day of the first taken off; all of it moved to the other car
        put(car, Teslafi, T - DAY, T, &[T - 7_000]);
        put(car, Teslamate, T + 40 * DAY, T + 41 * DAY, &[]);
        assert_eq!(spans(car), [("teslamate", T + 5_000, T + DAY - 1), ("teslafi", T - 7_000, T - 7_000)]);
        put(car, Teslamate, T, T + DAY, &[]);
        put(other, Teslamate, T, T + DAY, &[T + 5_000, T + DAY - 1]);
        assert_eq!(spans(car), [("teslafi", T - 7_000, T - 7_000)]);
        assert_eq!(spans(other), [("teslamate", T + 5_000, T + DAY - 1)]);
    }
}
