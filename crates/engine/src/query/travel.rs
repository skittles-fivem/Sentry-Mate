//! `/visits` (one stop: from arriving to leaving), `/visits/summary`, the stops grouped by place, city, region and
//! country, `/visits/days`, and `/tracks`.
//!
//! A stop is the time between two drives: it starts where a drive ended and ends when the next one starts (the stop
//! going on now has no end). Its place is matched live ([`crate::placing::Places`]), so a renamed or moved place
//! changes every stop at once. Stops are made from the drives as they are read, a db page at a time: a list stops
//! reading once its page is full (arrival order) or keeps only its page while it reads (longest stays); the summary
//! and the groups keep counters and one entry per group, never the stops themselves.
//!
//! Addresses: a stop's town, region and country come from the offline town list ([`Engine::set_offline_towns`]; the
//! nearest GeoNames town within 50 km, nothing is sent anywhere), looked up once per position rounded to about 10 m.
//! The short address its drive kept (imported history has them) is a street line: it is kept as `short` and `street`
//! and never taken for the city. With no town list loaded (or no town near) a stop's town, region and country are
//! null, and grouping by them puts those stops under one unknown key (`-`).

use super::dayparts::DriveStamps;
use super::drives::{Best, each, page_of};
use super::not_logged::Estimates;
use super::reports::{LONGEST_DRIVE_MS, drive_from, still_unknown, unknown_spans};
use super::system::Shown;
use super::towns::Town;
use super::workers::Ended;
use super::{
    CarRef, Money, Paging, Period, PlaceBrief, QResult, QueryError, car_of, cmp_key, money, place_ref, r, read_after,
};
use crate::Engine;
use crate::tz;
use model::{Car, CarId, Charge, Drive};
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const DAY: u64 = 86_400_000;

/// A stop's address as rows carry it (see the module's notes).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct VisitAddress {
    pub short: Option<String>,
    pub street: Option<String>,
    pub neighbourhood: Option<String>,
    pub locality: Option<String>,
    pub region: Option<String>,
    pub country_code: Option<String>,
    pub country: Option<String>,
    /// Where `short` comes from: `teslamate` (kept by imported history), `offline` (the town list), else null.
    pub source: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Visit {
    pub id: String,
    pub car: CarRef,
    pub time_zone: String,
    pub arrived_ms: u64,
    /// Null for the stop going on now.
    pub left_ms: Option<u64>,
    pub lat: f64,
    pub lon: f64,
    pub accuracy_m: Option<f64>,
    pub place: Option<PlaceBrief>,
    /// The place's name, else the short address.
    pub label: Option<String>,
    pub address: VisitAddress,
    /// `<country code>/<region>/<town>`; null while the address parts are unknown.
    pub city_key: Option<String>,
    pub drive_in: Option<String>,
    pub drive_out: Option<String>,
    pub charges: Vec<String>,
    /// When each of `charges` started (to place it on its day).
    #[serde(skip)]
    pub(crate) charge_starts: Vec<u64>,
    /// Where a stop with no drive after it ends for counting: left out while the car can still report (it lasts until
    /// now), else when its history stops (a car with only imported history, or one marked sold: nothing is known after
    /// that; [`super::timeline::history_end`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_until_ms: Option<u64>,
    /// Time inside the stop with no data (up to now when the car's data stopped during it).
    pub unknown_ms: u64,
    #[serde(flatten)]
    pub from: super::Sources,
}

/// `/visits` filters (the groups and days take the same).
#[derive(Debug, Clone, Default)]
pub struct VisitsQuery {
    pub period: Period,
    pub q: Option<String>,
    pub place: Option<String>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub city: Option<String>,
    /// `arrived_desc` (default), `arrived_asc`, `dwell_desc`.
    pub sort: Option<String>,
}

impl VisitsQuery {
    fn sig(&self) -> String {
        format!(
            "{}|{:?}|{:?}|{:?}|{:?}|{:?}",
            self.period.sig(),
            self.q,
            self.place,
            self.country,
            self.region,
            self.city
        )
    }
}

/// The checked filters.
struct Filter {
    a: u64,
    b: u64,
    place: Option<model::PlaceId>,
    needle: Option<String>,
    country: Option<String>,
    region: Option<String>,
    city: Option<String>,
}

impl Filter {
    fn new(q: &VisitsQuery) -> QResult<Filter> {
        let (a, b) = q.period.bounds()?;
        let place = match q.place.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => Some(super::parse_place(p).ok_or_else(|| QueryError::bad("place", "a place id such as p3"))?),
            None => None,
        };
        let clean = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
        Ok(Filter {
            a,
            b,
            place,
            needle: clean(&q.q),
            country: clean(&q.country),
            region: clean(&q.region),
            city: q.city.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        })
    }

    fn keeps(&self, v: &Visit) -> bool {
        if !(self.a..self.b).contains(&v.arrived_ms) {
            return false;
        }
        if self.place.is_some_and(|id| v.place.as_ref().is_none_or(|p| p.id != place_ref(id))) {
            return false;
        }
        let ad = &v.address;
        // an unknown part matches `-`, the key its group row hands out
        let part = |x: &Option<String>| x.as_deref().map_or_else(|| "-".to_string(), str::to_lowercase);
        if self.country.as_ref().is_some_and(|c| part(&ad.country_code) != *c) {
            return false;
        }
        if self.region.as_ref().is_some_and(|c| part(&ad.region) != *c) {
            return false;
        }
        if self.city.as_ref().is_some_and(|c| group_key(Level::City, v) != *c) {
            return false;
        }
        if let Some(n) = &self.needle {
            let text = [
                v.place.as_ref().map(|p| p.name.as_str()),
                ad.short.as_deref(),
                ad.street.as_deref(),
                ad.neighbourhood.as_deref(),
                ad.locality.as_deref(),
                ad.region.as_deref(),
                ad.country.as_deref(),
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
        true
    }
}

/// What making a car's stops needs.
struct Stops<'a> {
    e: &'a Engine,
    /// The car as it is (its own zone): what its charges are priced by.
    c: Car,
    /// The zone the visits are put on days by: the viewer's own, else the car's ([`Engine::day_zone_name`]).
    day_zone: String,
    shown: Shown,
    places: std::sync::Arc<crate::placing::Places>,
    live: Option<u64>,
    /// When the car's data stopped, if its newest state is unknown.
    still: Option<u64>,
    /// When the history of a car with no CAN history, or one marked sold, stops (see [`Visit::open_until_ms`]).
    history_end: Option<u64>,
    /// The offline town list, and the towns found so far by rounded position.
    towns: super::towns::Towns,
    /// The drives whose positions are a far island ([`far_island_drives`]): no stop is made of them.
    islands: std::collections::HashSet<u64>,
    /// The charges no input logged ([`super::not_logged`]): when each window starts, and its id.
    not_logged: Vec<(u64, u64)>,
}

/// The car's drives whose positions are a far island ([`timeline::far_islands`]): a run of drives from the
/// Screenmate's own GPS reached by a jump of hundreds of km and left by another back to where the car was, a
/// stretch decoded with a wrong GPS layout. Their tracks and stops are left out of the Travel map, its places and
/// its towns; the drives stay listed.
pub(crate) fn far_island_drives(e: &Engine, car: CarId, shown: &Shown) -> QResult<std::collections::HashSet<u64>> {
    let (mut ids, mut ends) = (Vec::new(), Vec::new());
    each::<Drive>(e, car, 0, u64::MAX, None, shown, false, |d| {
        let own_gps = d.source == model::Source::Live && (d.inputs.is_empty() || d.inputs.contains(model::Input::Smo));
        ids.push(d.id);
        ends.push(timeline::DriveEnds {
            start: d.start.as_ref().map(|p| (p.lat, p.lon)),
            end: d.end.as_ref().map(|p| (p.lat, p.lon)),
            own_gps,
        });
        Ok(true)
    })?;
    Ok(ids.into_iter().zip(timeline::far_islands(&ends)).filter(|(_, far)| *far).map(|(id, _)| id).collect())
}

impl Visit {
    /// When the stop ends for counting: when the car left, else when its history stops, else `now`.
    fn end_or(&self, now: u64) -> u64 {
        self.left_ms.or(self.open_until_ms).unwrap_or(now).min(now)
    }
}

impl<'a> Stops<'a> {
    fn new(e: &'a Engine, car: CarId) -> QResult<Stops<'a>> {
        // the car stays as it is (money is in its own zone); only the days follow the viewer's
        let c = car_of(e, car)?;
        let day_zone = e.day_zone_name(&c);
        let live = super::drives::ctx(e, &c)?.live;
        let still = still_unknown(e, car)?;
        let history_end = super::timeline::history_end(e, car)?;
        let shown = Shown::new(e, car, None)?;
        let islands = far_island_drives(e, car, &shown)?;
        let not_logged = Estimates::new(e, &c, None, &shown)?.windows().map(|w| (w.0, w.2)).collect();
        Ok(Stops {
            e,
            islands,
            not_logged,
            shown,
            places: e.places(),
            live,
            still,
            history_end,
            c,
            day_zone,
            towns: super::towns::Towns::new(e),
        })
    }

    /// The town at a position (cached per position rounded to about 10 m); `None` with no town list or no town near.
    fn town_at(&self, lat: f64, lon: f64) -> Option<Town> {
        self.towns.at(lat, lon)
    }

    /// The stop after drive `d` (until `next` starts), without its charges and unknown time ([`Stops::fill`]).
    fn stop(&self, d: &Drive, next: Option<&Drive>) -> Option<Visit> {
        if self.live == Some(d.id) || self.islands.contains(&d.id) {
            return None;
        }
        let at = d.end.as_ref().or(next.and_then(|n| n.start.as_ref()))?;
        let place = self.places.place_at(at.lat, at.lon);
        let imported = d.end_address.clone().or_else(|| next.and_then(|n| n.start_address.clone()));
        let town = self.town_at(at.lat, at.lon);
        // the imported text is a street line, never the town
        let (short, source) = match (&imported, &town) {
            (Some(s), _) => (Some(s.clone()), Some("teslamate")),
            (None, Some(t)) => (Some(t.line()), Some("offline")),
            (None, None) => (None, None),
        };
        let city_key =
            town.as_ref().map(|t| format!("{}/{}/{}", t.country_code, t.region.as_deref().unwrap_or("-"), t.name));
        let address = VisitAddress {
            street: imported.clone(),
            locality: town.as_ref().map(|t| t.name.clone()),
            region: town.as_ref().and_then(|t| t.region.clone()),
            country_code: town.as_ref().map(|t| t.country_code.clone()),
            country: town
                .as_ref()
                .map(|t| places::geocode::country_name(&t.country_code).unwrap_or(&t.country_code).to_string()),
            source,
            short: short.clone(),
            ..VisitAddress::default()
        };
        let car = self.c.id;
        Some(Visit {
            id: format!("c{car}-{}", d.end_ms),
            car: CarRef(car),
            time_zone: self.day_zone.clone(),
            arrived_ms: d.end_ms,
            left_ms: next.map(|n| n.start_ms),
            lat: r(Some(at.lat), 6).unwrap_or(at.lat),
            lon: r(Some(at.lon), 6).unwrap_or(at.lon),
            accuracy_m: None,
            place: place.map(|p| PlaceBrief { id: place_ref(p.id), name: p.name.clone() }),
            label: place.map(|p| p.name.clone()).or_else(|| short.clone()),
            address,
            city_key,
            drive_in: Some(d.id.to_string()),
            drive_out: next.map(|n| n.id.to_string()),
            charges: Vec::new(),
            charge_starts: Vec::new(),
            open_until_ms: if next.is_none() { self.history_end.map(|t| t.max(d.end_ms)) } else { None },
            unknown_ms: 0,
            from: super::Sources::of(d.source, d.inputs),
        })
    }

    /// A stop's charges (those that started in it, and one no input logged) and its time with no data: the unknown
    /// states inside it, and, when the car's data stopped during it, the time from then on ([`still_unknown`]).
    fn fill(&self, v: &mut Visit) -> QResult<()> {
        let (x, y) = (v.arrived_ms, v.end_or(crate::now_ms()).max(v.arrived_ms));
        let mut charges: Vec<(u64, u64)> = Vec::new();
        each::<Charge>(self.e, self.c.id, x, y.max(x + 1), None, &self.shown, false, |ch| {
            charges.push((ch.start_ms, ch.id));
            Ok(charges.len() < 1000)
        })?;
        charges.extend(self.not_logged.iter().filter(|n| (x..y.max(x + 1)).contains(&n.0)));
        charges.sort_unstable();
        v.charges = charges.iter().map(|ch| ch.1.to_string()).collect();
        v.charge_starts = charges.iter().map(|ch| ch.0).collect();
        let mut unknown = 0;
        unknown_spans(self.e, self.c.id, (x, y), &self.shown, self.still, |from, to| unknown += to - from)?;
        v.unknown_ms = unknown;
        Ok(())
    }

    /// Calls `f` with each stop that arrived in `[a, b)`, newest or oldest first, reading the drives a page at a
    /// time; `f` answers whether to go on.
    fn walk(&self, a: u64, b: u64, newest_first: bool, mut f: impl FnMut(Visit) -> QResult<bool>) -> QResult<()> {
        // a stop arrives when its drive ends: read the drives that started a little before the period too
        let from = a.saturating_sub(LONGEST_DRIVE_MS);
        let car = self.c.id;
        let mut held: Option<Drive> = None;
        let mut go = true;
        if newest_first {
            each::<Drive>(self.e, car, from, b, None, &self.shown, true, |d| {
                let next = match held.take() {
                    Some(n) => Some(n),
                    None => drive_from(self.e, car, d.start_ms.saturating_add(1), &self.shown)?,
                };
                if (a..b).contains(&d.end_ms)
                    && let Some(v) = self.stop(&d, next.as_ref())
                {
                    go = f(v)?;
                }
                let older = d.end_ms < a;
                held = Some(d);
                Ok(go && !older)
            })?;
        } else {
            each::<Drive>(self.e, car, from, b, None, &self.shown, false, |d| {
                if let Some(prev) = held.take()
                    && (a..b).contains(&prev.end_ms)
                    && let Some(v) = self.stop(&prev, Some(&d))
                {
                    go = f(v)?;
                }
                held = Some(d);
                Ok(go)
            })?;
            if go
                && let Some(prev) = held.take()
                && (a..b).contains(&prev.end_ms)
            {
                let next = drive_from(self.e, car, prev.start_ms.saturating_add(1), &self.shown)?;
                if let Some(v) = self.stop(&prev, next.as_ref()) {
                    f(v)?;
                }
            }
        }
        Ok(())
    }
}

/// The `now` a list's first page measured with, from the cursor's row key (`<key>@<now>`), else now.
fn cursor_now(after: Option<&(f64, String)>) -> u64 {
    after
        .and_then(|k| k.1.rsplit_once('@'))
        .and_then(|(_, n)| n.parse::<u64>().ok())
        .map_or_else(crate::now_ms, |n| n.min(crate::now_ms()))
}

/// How long a stop lasted within `[a, b)` and up to now.
fn dwell(v: &Visit, a: u64, b: u64, now: u64) -> u64 {
    let x = v.arrived_ms.max(a);
    let y = v.end_or(now).min(b);
    y.saturating_sub(x)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Visits {
    pub cars: Vec<CarRef>,
    pub items: Vec<Visit>,
    pub next: Option<String>,
}

/// `/visits` for the cars given.
pub fn visits(e: &Engine, cars: &[CarId], q: &VisitsQuery, paging: &Paging) -> QResult<Visits> {
    let f = Filter::new(q)?;
    let limit = paging.limit()?;
    let sort = q.sort.as_deref().unwrap_or("arrived_desc");
    let (desc, by_dwell) = match sort {
        "arrived_desc" => (true, false),
        "arrived_asc" => (false, false),
        "dwell_desc" => (true, true),
        _ => return Err(QueryError::bad("sort", "arrived_desc, arrived_asc or dwell_desc")),
    };
    let sig = format!("visits|{cars:?}|{}|{sort}", q.sig());
    let after = read_after(paging, &sig)?;
    // the stop going on now grows: by dwell, every page measures it up to the first page's now (kept in the cursor)
    let now = cursor_now(after.as_ref());
    let key = |v: &Visit| -> (f64, String) {
        if by_dwell {
            (dwell(v, f.a, f.b, now) as f64, format!("{}@{now}", v.id))
        } else {
            (v.arrived_ms as f64, v.id.clone())
        }
    };
    let past = |k: &(f64, String)| after.as_ref().is_none_or(|a| cmp_key(k, a, desc) == Ordering::Greater);
    let mut best: Best<(usize, Visit)> = Best::new(limit + 1, desc, after.clone());
    let mut makers = Vec::with_capacity(cars.len());
    for (i, &car) in cars.iter().enumerate() {
        let s = Stops::new(e, car)?;
        let mut n = 0;
        s.walk(f.a, f.b, desc || by_dwell, |v| {
            if !f.keeps(&v) {
                return Ok(true);
            }
            let k = key(&v);
            if !past(&k) {
                return Ok(true);
            }
            best.offer(k, (i, v));
            n += 1;
            Ok(by_dwell || n <= limit)
        })?;
        makers.push(s);
    }
    let (rows, next) = page_of(best, limit, &sig)?;
    let mut items = Vec::with_capacity(rows.len());
    for (i, mut v) in rows {
        makers[i].fill(&mut v)?;
        items.push(v);
    }
    Ok(Visits { cars: cars.iter().map(|&c| CarRef(c)).collect(), items, next })
}

// ---------------------------------------------------------------- groups and the summary

/// Which visits a group row gathers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Place,
    City,
    Region,
    Country,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "places" | "place" => Some(Level::Place),
            "cities" | "city" => Some(Level::City),
            "regions" | "region" => Some(Level::Region),
            "countries" | "country" => Some(Level::Country),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Level::Place => "place",
            Level::City => "city",
            Level::Region => "region",
            Level::Country => "country",
        }
    }
}

/// A stop at no saved place, keyed by where it was (about 150 m squares).
fn pos_key(lat: f64, lon: f64) -> String {
    let k = 1.0 / 0.0014;
    format!("pos:{}:{}", (lat * k).round(), (lon * k * lat.to_radians().cos()).round())
}

fn group_key(level: Level, v: &Visit) -> String {
    let a = &v.address;
    let part = |s: &Option<String>| s.clone().unwrap_or_else(|| "-".into());
    match level {
        Level::Place => v.place.as_ref().map_or_else(|| pos_key(v.lat, v.lon), |p| p.id.clone()),
        Level::City => v.city_key.clone().unwrap_or_else(|| "-/-/-".into()),
        Level::Region => format!("{}/{}", part(&a.country_code), part(&a.region)),
        Level::Country => part(&a.country_code),
    }
}

/// The local dates a stop covers within `[a, b)` and up to now, at most 400 (a stop counts in a period by its arrival,
/// and its days only as far as the period goes, as its time does: [`dwell`]).
fn days_of(v: &Visit, a: u64, b: u64, now: u64) -> Vec<chrono::NaiveDate> {
    let z = tz::zone(&v.time_zone);
    let x = v.arrived_ms.max(a);
    let y = v.end_or(now).min(b).max(x + 1);
    let (d0, d1) = (tz::date(x, z), tz::date(y - 1, z));
    let mut out = Vec::new();
    let mut d = d0;
    while d <= d1 && out.len() < 400 {
        out.push(d);
        match d.succ_opt() {
            Some(n) => d = n,
            None => break,
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisitGroup {
    pub key: String,
    pub label: Option<String>,
    pub level: &'static str,
    /// The saved place (`/visits/places` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<Option<PlaceBrief>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub street: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neighbourhood: Option<Option<String>>,
    pub locality: Option<String>,
    pub region: Option<String>,
    pub country_code: Option<String>,
    pub country: Option<String>,
    pub lat: f64,
    pub lon: f64,
    pub visits: u64,
    pub places: u64,
    pub days: u64,
    pub dwell_ms: u64,
    pub first_ms: u64,
    pub last_ms: u64,
    pub first_car: CarRef,
    pub last_car: CarRef,
    pub cars: Vec<CarRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisitGroups {
    pub cars: Vec<CarRef>,
    pub level: &'static str,
    pub items: Vec<VisitGroup>,
    pub next: Option<String>,
}

struct GroupAcc {
    g: VisitGroup,
    lat: f64,
    lon: f64,
    places: BTreeSet<String>,
    days: BTreeSet<(CarId, chrono::NaiveDate)>,
}

/// `/visits/places`, `/visits/cities`, `/visits/regions`, `/visits/countries`: the stops grouped, `sort=visits`
/// (default), `dwell`, `last` (most first) or `name`.
pub fn visit_groups(
    e: &Engine,
    cars: &[CarId],
    q: &VisitsQuery,
    level: Level,
    sort: Option<&str>,
    paging: &Paging,
) -> QResult<VisitGroups> {
    let f = Filter::new(q)?;
    let s = sort.unwrap_or("visits");
    if !["visits", "dwell", "last", "name"].contains(&s) {
        return Err(QueryError::bad("sort", "visits, dwell, last or name"));
    }
    // every page measures the stop going on now up to the first page's now (kept in the cursor), so the keys of the
    // `visits`, `dwell` and `last` orders do not move between pages
    let sig = format!("visit-groups|{cars:?}|{}|{}|{s}", q.sig(), level.word());
    let now = cursor_now(read_after(paging, &sig)?.as_ref());
    let mut by: BTreeMap<String, GroupAcc> = BTreeMap::new();
    for &car in cars {
        let st = Stops::new(e, car)?;
        st.walk(f.a, f.b, false, |v| {
            if !f.keeps(&v) {
                return Ok(true);
            }
            let key = group_key(level, &v);
            let ad = &v.address;
            let acc = by.entry(key.clone()).or_insert_with(|| {
                let label = match level {
                    Level::Place => v.label.clone(),
                    Level::City => ad.locality.clone(),
                    Level::Region => ad.region.clone(),
                    Level::Country => ad.country.clone().or_else(|| ad.country_code.clone()),
                };
                let place_level = level == Level::Place;
                GroupAcc {
                    g: VisitGroup {
                        key,
                        label,
                        level: level.word(),
                        place: place_level.then(|| v.place.clone()),
                        street: place_level.then(|| ad.street.clone()),
                        neighbourhood: place_level.then(|| ad.neighbourhood.clone()),
                        locality: if matches!(level, Level::Place | Level::City) { ad.locality.clone() } else { None },
                        region: if level == Level::Country { None } else { ad.region.clone() },
                        country_code: ad.country_code.clone(),
                        country: ad.country.clone(),
                        lat: 0.0,
                        lon: 0.0,
                        visits: 0,
                        places: 0,
                        days: 0,
                        dwell_ms: 0,
                        first_ms: v.arrived_ms,
                        last_ms: v.arrived_ms,
                        first_car: v.car,
                        last_car: v.car,
                        cars: Vec::new(),
                    },
                    lat: 0.0,
                    lon: 0.0,
                    places: BTreeSet::new(),
                    days: BTreeSet::new(),
                }
            });
            acc.g.visits += 1;
            acc.lat += v.lat;
            acc.lon += v.lon;
            acc.places.insert(v.place.as_ref().map_or_else(|| pos_key(v.lat, v.lon), |p| p.id.clone()));
            for d in days_of(&v, f.a, f.b, now) {
                acc.days.insert((v.car.0, d));
            }
            acc.g.dwell_ms += dwell(&v, f.a, f.b, now);
            if v.arrived_ms < acc.g.first_ms {
                acc.g.first_ms = v.arrived_ms;
                acc.g.first_car = v.car;
            }
            let left = v.end_or(now);
            if left > acc.g.last_ms {
                acc.g.last_ms = left;
                acc.g.last_car = v.car;
            }
            if !acc.g.cars.contains(&v.car) {
                acc.g.cars.push(v.car);
            }
            Ok(true)
        })?;
    }
    let places = e.places();
    let rows: Vec<VisitGroup> = by
        .into_values()
        .map(|mut a| {
            let n = a.g.visits.max(1) as f64;
            let centre = match a.g.place.as_ref().and_then(|p| p.as_ref()).and_then(|p| super::parse_place(&p.id)) {
                Some(id) => places.get(id).map(|p| (p.lat, p.lon)),
                None => None,
            };
            let (lat, lon) = centre.unwrap_or((a.lat / n, a.lon / n));
            a.g.lat = r(Some(lat), 6).unwrap_or(lat);
            a.g.lon = r(Some(lon), 6).unwrap_or(lon);
            a.g.places = a.places.len() as u64;
            a.g.days = a.days.len() as u64;
            a.g.cars.sort();
            a.g
        })
        .collect();
    let page = if s == "name" {
        // keyed by the lowercased label (no label first), then the group's key: a group added between pages moves
        // no other row
        let name_key = |g: &VisitGroup| {
            let label =
                g.label.as_deref().map_or_else(|| "\u{0}".to_string(), |l| format!("\u{1}{}", l.to_lowercase()));
            (0.0, format!("{label}\u{0}{}", g.key))
        };
        super::paginate(rows, name_key, false, &sig, paging, false)?
    } else {
        super::paginate(
            rows,
            |g| {
                let k = match s {
                    "dwell" => g.dwell_ms as f64,
                    "last" => g.last_ms as f64,
                    _ => g.visits as f64 + (g.dwell_ms as f64 / 1e14).min(0.999),
                };
                (k, format!("{}@{now}", g.key))
            },
            true,
            &sig,
            paging,
            false,
        )?
    };
    Ok(VisitGroups {
        cars: cars.iter().map(|&c| CarRef(c)).collect(),
        level: level.word(),
        items: page.items,
        next: page.next,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Efficiency {
    /// Energy into the pack over the energy from the grid, of the charges that know both, %.
    pub value: Option<f64>,
    pub charges_counted: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisitsSummary {
    pub cars: Vec<CarRef>,
    pub visits: u64,
    /// Saved places visited plus distinct spots (about 150 m squares) of the stops at no saved place:
    /// `named_places + unnamed_spots`.
    pub places: u64,
    /// Distinct saved places visited.
    pub named_places: u64,
    /// Distinct spots (about 150 m squares) of the stops at no saved place.
    pub unnamed_spots: u64,
    /// Null while no stop's address part is known.
    pub cities: Option<u64>,
    pub regions: Option<u64>,
    pub countries: Option<u64>,
    pub days: u64,
    pub first_ms: Option<u64>,
    pub last_ms: Option<u64>,
    pub first_car: Option<CarRef>,
    pub last_car: Option<CarRef>,
    /// Stops at no saved place (every stop counted, not distinct spots).
    pub unnamed_stops: u64,
    pub distance_km: f64,
    pub energy_added_kwh: f64,
    pub energy_grid_kwh: f64,
    pub efficiency: Efficiency,
    pub cost_by_currency: Vec<Money>,
    pub charges_without_cost: u64,
    /// The period's charges no input logged ([`super::not_logged`]): in the energies above, not in the efficiency; and
    /// what of `cost_by_currency` is theirs.
    pub charges_not_logged: u64,
    pub cost_not_logged_by_currency: Vec<Money>,
}

/// `/visits/summary`: the stops' counts with the same filters, and the period's driving and charging (as the
/// lists give them) for the same cars.
pub fn visits_summary(e: &Engine, cars: &[CarId], q: &VisitsQuery) -> QResult<VisitsSummary> {
    let f = Filter::new(q)?;
    let now = crate::now_ms();
    let (mut visits, mut unnamed) = (0u64, 0u64);
    let (mut named, mut spots) = (BTreeSet::new(), BTreeSet::new());
    let (mut cities, mut regions, mut countries) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut days = BTreeSet::new();
    let mut first: Option<(u64, CarRef)> = None;
    let mut last: Option<(u64, CarRef)> = None;
    let (mut km, mut added, mut grid, mut unpriced) = (0.0, 0.0, 0.0, 0u64);
    let (mut added_g, mut grid_g, mut counted) = (0.0, 0.0, 0u64);
    let mut cost: BTreeMap<String, f64> = BTreeMap::new();
    let (mut not_logged, mut cost_not_logged) = (0u64, BTreeMap::<String, f64>::new());
    for &car in cars {
        let st = Stops::new(e, car)?;
        st.walk(f.a, f.b, false, |v| {
            if !f.keeps(&v) {
                return Ok(true);
            }
            visits += 1;
            match &v.place {
                Some(p) => {
                    named.insert(p.id.clone());
                }
                None => {
                    unnamed += 1;
                    spots.insert(pos_key(v.lat, v.lon));
                }
            }
            let ad = &v.address;
            if let Some(k) = &v.city_key {
                cities.insert(k.clone());
            }
            if let Some(rg) = &ad.region {
                regions.insert((ad.country_code.clone(), rg.clone()));
            }
            if let Some(cc) = &ad.country_code {
                countries.insert(cc.clone());
            }
            for d in days_of(&v, f.a, f.b, now) {
                days.insert((car, d));
            }
            if first.is_none_or(|x| v.arrived_ms < x.0) {
                first = Some((v.arrived_ms, v.car));
            }
            let left = v.end_or(now);
            if last.is_none_or(|x| left > x.0) {
                last = Some((left, v.car));
            }
            Ok(true)
        })?;
        each::<Drive>(e, car, f.a, f.b, None, &st.shown, false, |d| {
            km += r(d.distance_km, 3).unwrap_or(0.0);
            Ok(true)
        })?;
        let cx = super::charges::ctx(e, &st.c)?;
        each::<Charge>(e, car, f.a, f.b, None, &st.shown, false, |ch| {
            let v = super::charges::view(e, &st.c, &ch, &cx)?;
            added += v.energy_added_kwh.unwrap_or(0.0);
            grid += v.energy_grid_kwh.unwrap_or(0.0);
            // the efficiency: over the charges whose two energies may be compared (as each charge's own)
            if let Some((a, g)) = super::charges::compared_energies(&super::charge_mend::mended(e, car, &ch)?.0) {
                added_g += a;
                grid_g += g;
                counted += 1;
            }
            match v.cost {
                Some(x) => *cost.entry(x.currency).or_default() += x.amount,
                None => unpriced += 1,
            }
            Ok(true)
        })?;
        for n in Estimates::new(e, &st.c, None, &st.shown)?.between(f.a, f.b)? {
            not_logged += 1;
            added += n.charge.energy_added_kwh.unwrap_or(0.0);
            grid += n.grid().unwrap_or(0.0);
            match n.cost {
                Some(x) => {
                    *cost_not_logged.entry(x.currency.clone()).or_default() += x.amount;
                    *cost.entry(x.currency).or_default() += x.amount;
                }
                None => unpriced += 1,
            }
        }
    }
    let known = |n: usize| if n == 0 && visits > 0 { None } else { Some(n as u64) };
    Ok(VisitsSummary {
        cars: cars.iter().map(|&c| CarRef(c)).collect(),
        visits,
        places: (named.len() + spots.len()) as u64,
        named_places: named.len() as u64,
        unnamed_spots: spots.len() as u64,
        cities: known(cities.len()),
        regions: known(regions.len()),
        countries: known(countries.len()),
        days: days.len() as u64,
        first_ms: first.map(|x| x.0),
        last_ms: last.map(|x| x.0),
        first_car: first.map(|x| x.1),
        last_car: last.map(|x| x.1),
        unnamed_stops: unnamed,
        distance_km: r(Some(km), 3).unwrap_or(0.0),
        energy_added_kwh: r(Some(added), 3).unwrap_or(0.0),
        energy_grid_kwh: r(Some(grid), 3).unwrap_or(0.0),
        efficiency: Efficiency {
            value: r((grid_g > 0.0).then(|| added_g / grid_g * 100.0), 1),
            charges_counted: counted,
        },
        cost_by_currency: money(cost),
        charges_without_cost: unpriced,
        charges_not_logged: not_logged,
        cost_not_logged_by_currency: money(cost_not_logged),
    })
}

// ---------------------------------------------------------------- days

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisitDay {
    pub date: String,
    pub car: CarRef,
    pub time_zone: String,
    pub first_ms: u64,
    pub last_ms: u64,
    pub drives: Vec<String>,
    pub charges: Vec<String>,
    pub places: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisitDays {
    pub cars: Vec<CarRef>,
    pub city: Option<String>,
    pub items: Vec<VisitDay>,
    pub next: Option<String>,
}

fn day_key(d: chrono::NaiveDate, car: CarId) -> (f64, String) {
    use chrono::Datelike;
    (f64::from(d.num_days_from_ce()), format!("c{car}"))
}

/// `/visits/days`: each car's local days with stops that pass the filters (a city's days, mostly), newest first:
/// when it was there, its drives in and out that day, the charges that started that day, and the places. Each car's
/// stops are read newest first until the page is full. A stop that goes on past the period is listed up to its end.
pub fn visit_days(e: &Engine, cars: &[CarId], q: &VisitsQuery, paging: &Paging) -> QResult<VisitDays> {
    let f = Filter::new(q)?;
    let limit = paging.limit()?;
    let sig = format!("visit-days|{cars:?}|{}|{}", q.sig(), e.zone_sig());
    let after = read_after(paging, &sig)?;
    let now = crate::now_ms();
    let past = |k: &(f64, String)| after.as_ref().is_none_or(|a| cmp_key(k, a, true) == Ordering::Greater);
    let mut best: Best<VisitDay> = Best::new(limit + 1, true, after.clone());
    for &car in cars {
        let st = Stops::new(e, car)?;
        let z = tz::zone(&st.day_zone);
        let mut per: BTreeMap<chrono::NaiveDate, VisitDay> = BTreeMap::new();
        let mut done_days = 0usize;
        st.walk(f.a, f.b, true, |mut v| {
            if !f.keeps(&v) {
                return Ok(true);
            }
            st.fill(&mut v)?;
            let ds = days_of(&v, f.a, f.b, now);
            for d in &ds {
                if !past(&day_key(*d, car)) {
                    continue;
                }
                let a = tz::start_of(*d, z);
                let b = d.succ_opt().map_or(a + DAY, |n| tz::start_of(n, z));
                // (the period's end may fall inside the day)
                let b = b.min(f.b);
                let (x, y) = (a.max(v.arrived_ms), b.min(v.end_or(now)));
                if y <= x {
                    continue;
                }
                let row = per.entry(*d).or_insert_with(|| VisitDay {
                    date: d.format("%Y-%m-%d").to_string(),
                    car: CarRef(car),
                    time_zone: st.day_zone.clone(),
                    first_ms: x,
                    last_ms: y,
                    drives: Vec::new(),
                    charges: Vec::new(),
                    places: Vec::new(),
                });
                row.first_ms = row.first_ms.min(x);
                row.last_ms = row.last_ms.max(y);
                // the drive in ended that day, the drive out started that day
                if let Some(din) = &v.drive_in
                    && (a..b).contains(&v.arrived_ms)
                    && !row.drives.contains(din)
                {
                    row.drives.push(din.clone());
                }
                if let (Some(dout), Some(l)) = (&v.drive_out, v.left_ms)
                    && (a..b).contains(&l)
                    && !row.drives.contains(dout)
                {
                    row.drives.push(dout.clone());
                }
                // the charges that started that day
                for (ch, at) in v.charges.iter().zip(&v.charge_starts) {
                    if (a..b).contains(at) && !row.charges.contains(ch) {
                        row.charges.push(ch.clone());
                    }
                }
                if let Some(l) = &v.label
                    && !row.places.contains(l)
                {
                    row.places.push(l.clone());
                }
            }
            // the days after this stop's first are done (stops of a car never overlap)
            if let Some(d0) = ds.first() {
                done_days = per.range(d0.succ_opt().unwrap_or(*d0)..).count();
            }
            Ok(done_days <= limit)
        })?;
        for (d, row) in per {
            best.offer(day_key(d, car), row);
        }
    }
    let (items, next) = page_of(best, limit, &sig)?;
    Ok(VisitDays {
        cars: cars.iter().map(|&c| CarRef(c)).collect(),
        city: q.city.clone(),
        items: items
            .into_iter()
            .map(|mut d| {
                d.drives.sort_by(|a, b| super::cmp_ids(a, b));
                d
            })
            .collect(),
        next,
    })
}

// ---------------------------------------------------------------- tracks

/// Bytes of decoded points each run of drives keeps, about (its drives follow one another, so the days of the last are
/// read again): several days' driving, of every input. Only what is around its drives is decoded.
const TRACK_KEPT_BYTES: usize = 48 << 20;

/// A point of a drive's track, as the map is sent it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MapPoint {
    t_ms: u64,
    lat: f64,
    lon: f64,
    accuracy_m: Option<f64>,
}

/// The name the drives' tracks are kept under in memory.
const TRACKS: &str = "map-tracks";

/// The most an answer's tracks may take in memory to be kept (a point a second: some 460 hours of driving, more than a
/// year of most cars): a longer period's are read each time.
const TRACKS_KEPT_BYTES: u64 = 64 << 20;

/// The whole track of a drive (none for one gone meanwhile), kept in memory with a stamp of what it is read from
/// (`stamps`, and the key of the car's gap filling beside it), so that a map opened again reads nothing: finished
/// drives do not change. One read past a damaged day is not kept.
fn map_track(
    e: &Engine,
    car: CarId,
    id: u64,
    gaps: Option<(&super::gapfill::Gaps<'_>, u64)>,
    stamps: Option<&DriveStamps>,
) -> QResult<Arc<Vec<MapPoint>>> {
    let c = match car_of(e, car) {
        Ok(c) => c,
        Err(QueryError::NotFound(_)) => return Ok(Arc::default()),
        Err(x) => return Err(x),
    };
    let Some(d) = e.db().get::<Drive>(car, id)?.map(|d| e.row_read(d)) else { return Ok(Arc::default()) };
    let stamp = stamps.zip(gaps).map(|(s, (_, key))| s.stamp(&d, key));
    if let Some(st) = stamp
        && let Some(t) = e.grouped::<Vec<MapPoint>>(car, TRACKS, id, st)
    {
        return Ok(t);
    }
    let met = e.db().damage_met(car);
    let track = super::drives::track_of(e, &c, &d, gaps.map(|(g, _)| g))?;
    let mut points: Vec<MapPoint> = Vec::with_capacity(track.stretches.iter().map(Vec::len).sum());
    for p in track.stretches.iter().flatten() {
        points.push(MapPoint { t_ms: p.t_ms, lat: p.lat, lon: p.lon, accuracy_m: p.accuracy_m });
    }
    let points = Arc::new(points);
    if let Some(st) = stamp
        && e.db().damage_met(car) == met
        && stamps.is_some_and(|s| s.holds(e, car))
    {
        e.keep_grouped(car, TRACKS, id, st, points.clone(), std::mem::size_of_val(points.as_slice()) + 64);
    }
    Ok(points)
}

/// The points of each drive's track (`(car, drive id, start, end, ..)`, in their order; none for a drive gone
/// meanwhile): read in the process's few places ([`super::workers`]), a run of drives that follow one another at a
/// time, each keeping the days it read decoded. A cancelled query ends at its next drive.
fn drive_tracks(e: &Engine, drives: &[(CarId, u64, u64, u64, model::Source)]) -> QResult<Vec<Arc<Vec<MapPoint>>>> {
    let mut stamps: Vec<(CarId, Option<DriveStamps>)> = Vec::new();
    let seconds: u64 = drives.iter().map(|d| d.3.saturating_sub(d.2) / 1000 + 1).sum();
    if seconds.saturating_mul(std::mem::size_of::<MapPoint>() as u64) <= TRACKS_KEPT_BYTES {
        for &(car, ..) in drives {
            if !stamps.iter().any(|(c, _)| *c == car) {
                stamps.push((car, DriveStamps::of(e, car)));
            }
        }
    }
    let fuse = &e.inner.opts.fuse;
    let near = fuse.lower_margin_ms().max(fuse.margin_ms()) + crate::guarding::AROUND_MS;
    let run = |part: &[(CarId, u64, u64, u64, model::Source)]| -> QResult<Vec<Arc<Vec<MapPoint>>>> {
        // each drive's time and as far around it as its samples are read (a read outside, as of a drive that changed
        // meanwhile, is only slower)
        let windows = part.iter().map(|d| (d.2.saturating_sub(near), d.3.max(d.2).saturating_add(near + 1))).collect();
        db::keeping_days(windows, TRACK_KEPT_BYTES, || {
            // each car's import gap filling and its key, for all its tracks
            let mut gaps: Vec<(CarId, super::gapfill::Gaps<'_>, u64)> = Vec::new();
            let mut out = Vec::with_capacity(part.len());
            for &(car, id, ..) in part {
                super::dayparts::held(e);
                super::decoding::go_on()?;
                if !gaps.iter().any(|(c, ..)| *c == car) {
                    let g = super::gapfill::Gaps::new(e, car, None)?.for_kept_windows();
                    let key = g.key();
                    gaps.push((car, g, key));
                }
                let g = gaps.iter().find(|(c, ..)| *c == car).map(|(_, g, key)| (g, *key));
                let s = stamps.iter().find(|(c, _)| *c == car).and_then(|(_, s)| s.as_ref());
                out.push(map_track(e, car, id, g, s)?);
            }
            Ok(out)
        })
    };
    // (a dozen drives at least, whose days are mostly the same ones, and at most: some two weeks' of them)
    let runs: Vec<_> = drives.chunks(super::workers::run_len(drives.len(), 12, 64)).collect();
    let parts = match super::workers::run(runs.len(), |_: &mut Option<()>, i| run(runs[i])) {
        Ok(v) => v,
        Err(Ended::Cancelled) => return Err(super::decoding::stopped()),
        Err(Ended::Panicked(_)) => return Err(QueryError::Engine(crate::Error::Store("a track failed".into()))),
    };
    let mut out = Vec::with_capacity(drives.len());
    for p in parts {
        out.extend(p?);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DriveTrack {
    pub car: CarRef,
    pub drive: String,
    #[serde(flatten)]
    pub from: super::Sources,
    pub t_ms: Vec<u64>,
    pub lat: Vec<f64>,
    pub lon: Vec<f64>,
    pub accuracy_m: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tracks {
    pub cars: Vec<CarRef>,
    pub from_ms: u64,
    pub to_ms: u64,
    /// Points sent, never more than `max_points`.
    pub points: u64,
    pub drives: Vec<DriveTrack>,
}

/// `/tracks`: every drive's track in the period, oldest first, thinned on the server: `max_points` (2 to 200000,
/// default 10000) is shared by duration, at least two each (`400` on `max_points` when the drives need more than
/// that), and the answer never holds more. One drive's points are read at a time.
pub fn tracks(e: &Engine, cars: &[CarId], period: &Period, max_points: Option<u64>) -> QResult<Tracks> {
    let max = max_points.unwrap_or(10_000);
    if !(2..=200_000).contains(&max) {
        return Err(QueryError::bad("max_points", "2 to 200000"));
    }
    let (a, b) = period.bounds()?;
    let end = b.min(crate::now_ms());
    let too_many = || {
        QueryError::bad("max_points", "too few for the drives of the period: ask for more points, or a shorter period")
    };
    // (car, drive id, start, end, source): small, and at most max / 2 of them
    let mut drives: Vec<(CarId, u64, u64, u64, model::Source)> = Vec::new();
    for &car in cars {
        let c = car_of(e, car)?;
        let shown = Shown::new(e, car, None)?;
        let live = super::drives::ctx(e, &c)?.live;
        let islands = far_island_drives(e, car, &shown)?;
        let mut over = false;
        each::<Drive>(e, car, a, end.max(a), None, &shown, false, |d| {
            if islands.contains(&d.id) {
                return Ok(true);
            }
            let to = if live == Some(d.id) { crate::now_ms() } else { d.end_ms };
            drives.push((car, d.id, d.start_ms, to.max(d.start_ms), d.source));
            over = drives.len() as u64 * 2 > max;
            Ok(!over)
        })?;
        if over {
            return Err(too_many());
        }
    }
    let total_ms: u64 = drives.iter().map(|d| (d.3 - d.2).max(1000)).sum::<u64>().max(1);
    let spare = max - 2 * drives.len() as u64;
    let mut out = Vec::with_capacity(drives.len());
    let mut points = 0u64;
    let tracks = drive_tracks(e, &drives)?;
    for ((car, id, start, to, source), pts) in drives.into_iter().zip(tracks) {
        let dur = (to - start).max(1000);
        let share = (spare as f64 * dur as f64 / total_ms as f64).floor() as u64;
        let want = (2 + share).min(dur / 1000 + 1).max(2) as usize;
        let picked: Vec<&MapPoint> = if pts.len() <= want {
            pts.iter().collect()
        } else {
            // evenly by index, the first and the last kept
            (0..want).map(|k| &pts[k * (pts.len() - 1) / (want - 1)]).collect()
        };
        points += picked.len() as u64;
        out.push(DriveTrack {
            car: CarRef(car),
            drive: id.to_string(),
            from: super::Sources::family(source),
            t_ms: picked.iter().map(|p| p.t_ms).collect(),
            lat: picked.iter().map(|p| r(Some(p.lat), 6).unwrap_or(p.lat)).collect(),
            lon: picked.iter().map(|p| r(Some(p.lon), 6).unwrap_or(p.lon)).collect(),
            accuracy_m: picked.iter().map(|p| r(p.accuracy_m, 1)).collect(),
        });
    }
    Ok(Tracks { cars: cars.iter().map(|&c| CarRef(c)).collect(), from_ms: a, to_ms: end, points, drives: out })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::dayparts::tests::{a_car, engine, until};
    use super::super::{dayparts, decoding, workers};
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Many drives' tracks wait for a place, are read in short runs of drives (so whoever waits for one of their
    /// places waits for no more than that), and end at the next drive once their query is cancelled.
    #[test]
    fn tracks_are_read_in_short_runs_in_the_places_and_stop_at_the_next_drive() {
        let (_dir, e) = engine();
        let car = a_car(&e);
        // (none of them kept: a drive gone meanwhile has an empty track)
        let drives: Vec<_> = (1..=2000).map(|id| (car, id, 0, 0, model::Source::Live)).collect();
        let p = workers::own_places(2);
        std::thread::scope(|s| {
            let taken = p.all_taken();
            let asked = s.spawn(|| workers::in_places(p, || drive_tracks(&e, &drives)));
            until(|| p.waiting() == (1, 0));
            assert_eq!(p.pieces_begun(), 0);
            drop(taken);
            assert_eq!(asked.join().unwrap().unwrap().len(), 2000);
        });
        assert_eq!(p.pieces_begun(), 2000_usize.div_ceil(64));

        // a single run, cancelled at its first drive
        let flag = Arc::new(AtomicBool::new(false));
        dayparts::hold(&e, true);
        std::thread::scope(|s| {
            let asked = s.spawn(|| {
                workers::in_places(p, || decoding::with_cancel(flag.clone(), || drive_tracks(&e, &drives[..10])))
            });
            until(|| dayparts::held_now(&e) == 1);
            flag.store(true, Ordering::SeqCst);
            assert!(asked.join().unwrap().is_err(), "the other drives were read");
        });
    }
}
