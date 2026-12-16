//! Past charges without a cost, priced at their place's price in the background.
//!
//! A charge is settled when it ends ([`crate::costs::settle`]), so one that was imported, or that ended before its
//! place had a price, has no cost of its own. [`run`] gives each such charge, at a saved place whose price covers its
//! day, that price ([`crate::costs::place_cost`]: dated prices, time of use through the curve, tiers, the fees) and
//! keeps it as a settled charge's cost is kept, so every list, total, report and page shows the one amount.
//!
//! - **Only where there is none**: a typed cost, an import's own cost (0 too) and any cost already kept stay as they
//!   are; a charge an invoice or the car's free Supercharging prices (both worked out when read) is left alone. An
//!   import that later brings a real cost for the charge replaces the place's ([`crate::costs::put_imported`]).
//! - **Imported rows that change**: a place's cost of an imported charge whose end or energy changed since is worked
//!   out again (with no price for it any more it keeps the one it has), and one whose row is gone is taken off (not
//!   while an import reads the row's stretch again: it comes back, [`crate::importer::reading_again`]).
//! - **One charge that can't be read** (a damaged day of its curve) is passed over, the others are priced.
//! - **Only the rows shown** are priced: an imported charge hidden by the overlap rules gets its cost once it shows.
//! - **When** ([`Engine::place_costs_soon`]): at the server's start, after a place or its price is saved, after an
//!   import, a rebuild, a move of rows, a change of what an overlap shows or of the free Supercharging days. One run
//!   at a time; what is asked for while one is queued folds into it.
//! - **Crash-safe**: a month's costs are kept in one write, and the next start looks at every charge again.
//!   A server with nothing to price writes nothing.
//! - **Audited**: one entry per run ([`Engine::place_cost_audits`]).

use crate::costs::{self, Cycles};
use crate::placing::Places;
use crate::query::QResult;
use crate::records::{self, CostEntry};
use crate::{Engine, Error, Result, lock, now_ms};
use model::{CarId, Charge, Source};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const NS: &str = "place-costs";
/// Charges priced by a run so far (a run a stop cut short is counted with the next).
const COUNTED: &str = "counted";
/// The entries the audit log has not taken yet.
const PENDING: &str = "audit";
const MAX_PENDING: usize = 100;
/// The most charges written at once (the car is held while they are).
const BATCH: usize = 200;
/// Before any Tesla that could be logged: the first month looked at for costs left behind.
const FIRST_MS: u64 = 1_325_376_000_000;

/// What the next run looks at.
#[derive(Debug, Default)]
pub(crate) struct Wanted {
    all: bool,
    /// `[from, to)` of the charges' starts, by car.
    cars: BTreeMap<CarId, (u64, u64)>,
}

impl Wanted {
    fn add(&mut self, car: CarId, from: u64, to: u64) {
        let x = self.cars.entry(car).or_insert((from, to));
        *x = (x.0.min(from), x.1.max(to));
    }
}

/// One run that priced charges, as the audit log tells it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Audited {
    pub at_ms: u64,
    pub charges: u64,
}

impl Audited {
    pub fn summary(&self) -> String {
        match self.charges {
            1 => "Gave 1 past charge without a cost its place's price.".into(),
            n => format!("Gave {n} past charges without a cost their place's price."),
        }
    }
}

/// A charge to price (or price again), and the cost it has now.
struct Todo {
    ch: Charge,
    had: Option<CostEntry>,
}

/// A charge priced: the cost it gets.
struct Priced {
    todo: Todo,
    cost: CostEntry,
}

fn stopped() -> Error {
    Error::Other(crate::STOPPED_HERE.into())
}

fn engine_err(x: crate::query::QueryError) -> Error {
    match x {
        crate::query::QueryError::Engine(x) => x,
        crate::query::QueryError::Db(x) => Error::Db(x),
        other => Error::Other(other.to_string()),
    }
}

/// Gives every past charge asked for that has no cost its place's price. Answers how many got one.
pub fn run(e: &Engine) -> Result<u64> {
    e.inner.place_costs_queued.store(false, Ordering::SeqCst);
    // (after the places' prices from invoices: that run prices and tells of its own charges)
    let _one = lock(&e.inner.invoice_prices_run);
    let want = std::mem::take(&mut *lock(&e.inner.place_costs_wanted));
    let cars: Vec<(CarId, u64, u64)> = if want.all {
        crate::query::all_cars(e).map_err(engine_err)?.into_iter().map(|c| (c, 0, u64::MAX)).collect()
    } else {
        want.cars.into_iter().map(|(c, (a, b))| (c, a, b)).collect()
    };
    let places = e.places();
    let mut cycles = Cycles::default();
    let mut n = 0;
    for (i, &(car, from, to)) in cars.iter().enumerate() {
        if e.db().car(car)?.is_none() {
            continue;
        }
        let mut job = CarJob { e, car, places: &places, cycles: &mut cycles, n: 0, span: (u64::MAX, 0) };
        let done = job.run(from, to);
        let (got, (lo, hi)) = (job.n, job.span);
        n += got;
        if lo < hi {
            // (sent past [`Engine::emit`]: costs move no row and no invoice match)
            let _ = e.inner.events.send(crate::Event::Rows { car, kinds: vec!["charges"], from_ms: lo, to_ms: hi });
        }
        match done.map_err(engine_err) {
            Ok(true) => {}
            Ok(false) => {
                // a place was saved meanwhile: this car and the rest again, at the places as they are now
                {
                    let mut w = lock(&e.inner.place_costs_wanted);
                    for &(c, a, b) in &cars[i..] {
                        w.add(c, a, b);
                    }
                }
                e.place_costs_queue();
                return Ok(n);
            }
            Err(x) if e.is_stopping() => return Err(x),
            // (the other cars are priced all the same; the next start looks at this one again)
            Err(x) => e.failed(&x),
        }
    }
    let counted: u64 = records::get(e.db(), NS, COUNTED)?.unwrap_or(0);
    if counted > 0 {
        // (a live import's charge now and then is everyday work, not an entry each)
        if want.all || counted > 1 {
            let _w = lock(&e.inner.invoice_write);
            let mut pending: Vec<Audited> = records::get(e.db(), NS, PENDING)?.unwrap_or_default();
            pending.push(Audited { at_ms: now_ms(), charges: counted });
            let over = pending.len().saturating_sub(MAX_PENDING);
            pending.drain(..over);
            records::put(e.db(), NS, PENDING, &pending)?;
        }
        e.db().kv().delete(NS, COUNTED)?;
        tracing::info!("costs: {counted} past charge(s) without a cost priced at their place's price");
    }
    Ok(n)
}

struct CarJob<'a> {
    e: &'a Engine,
    car: CarId,
    places: &'a Arc<Places>,
    cycles: &'a mut Cycles,
    /// Charges that got a cost.
    n: u64,
    /// The starts and ends of the charges changed.
    span: (u64, u64),
}

impl CarJob<'_> {
    /// `false`: the places changed meanwhile.
    fn run(&mut self, from: u64, to: u64) -> QResult<bool> {
        self.sweep(from, to)?;
        let (e, car) = (self.e, self.car);
        let c = crate::query::car_of(e, car)?;
        let priced: Vec<Todo> = self.todo(from, to, &c.time_zone)?;
        let mut batch: Vec<Priced> = Vec::new();
        for t in priced {
            if e.is_stopping() {
                return Err(stopped().into());
            }
            let month = records::month_of(t.ch.start_ms);
            let next =
                batch.len() >= BATCH || batch.last().is_some_and(|p| records::month_of(p.todo.ch.start_ms) != month);
            if next && !self.write(std::mem::take(&mut batch))? {
                return Ok(false);
            }
            let curve = if costs::needs_curve(self.places, &t.ch) {
                match costs::curve_of(e, car, &t.ch) {
                    Ok(v) => v,
                    Err(x) => {
                        tracing::warn!("costs: car {car}: charge {} has no price, its curve: {x}", t.ch.id);
                        continue;
                    }
                }
            } else {
                Vec::new()
            };
            // (with no price for it any more, a charge keeps the cost it has)
            if let Some(cost) = costs::place_cost(e, self.places, &t.ch, &curve, &c.time_zone, self.cycles) {
                batch.push(Priced { todo: t, cost });
            }
        }
        self.write(batch)
    }

    /// The charges to price, oldest first.
    fn todo(&self, from: u64, to: u64, car_tz: &str) -> QResult<Vec<Todo>> {
        let (e, car, now) = (self.e, self.car, now_ms());
        let shown = crate::query::system::Shown::new(e, car, None)?;
        let mut out = Vec::new();
        let mut kept: (String, BTreeMap<u64, CostEntry>) = Default::default();
        crate::query::drives::each::<Charge>(e, car, from, to, None, &shown, false, |ch| {
            if e.is_stopping() {
                return Err(stopped().into());
            }
            if !crate::query::places::ended(e, &ch, now) {
                return Ok(true);
            }
            let month = records::month_of(ch.start_ms);
            if kept.0 != month {
                kept = (month, records::costs(e.db(), car, ch.start_ms)?);
            }
            let had = kept.1.remove(&ch.id);
            let wanted = match &had {
                None => costs::covered(self.places, &ch, car_tz),
                // (a logged charge that grew, one priced here while it was still going too, is priced again as it is
                // rebuilt, [`costs::settle`])
                Some(k) => ch.source != Source::Live && costs::outdated(k, &ch),
            };
            if wanted && e.invoice_cost(car, &ch)?.is_none() && costs::free_now(e, &ch, car_tz).is_none() {
                out.push(Todo { ch, had });
            }
            Ok(true)
        })?;
        Ok(out)
    }

    /// Keeps the costs of charges of one month: of those still as they were, with no cost come meanwhile. `false`:
    /// the places changed since the run began (nothing is kept).
    fn write(&mut self, batch: Vec<Priced>) -> QResult<bool> {
        let Some(first) = batch.first() else { return Ok(true) };
        let (e, car, month) = (self.e, self.car, first.todo.ch.start_ms);
        let l = e.car_lock(car);
        let Some(_held) = e.lock_live_with(car, &l, || !e.is_stopping()) else { return Err(stopped().into()) };
        if !Arc::ptr_eq(&e.places(), self.places) {
            return Ok(false);
        }
        let mut same = Vec::with_capacity(batch.len());
        for p in batch {
            let now = e.db().get::<Charge>(car, p.todo.ch.id)?;
            if now.is_some_and(|c| costs::priced_alike(&c, &p.todo.ch)) {
                same.push(p);
            }
        }
        let mut given = 0;
        let mut marks = Vec::new();
        let span = &mut self.span;
        // (counted first: a crash between the two is told of with the next run's)
        let most = same.iter().filter(|p| p.todo.had.is_none()).count() as u64;
        if most > 0 {
            let so_far: u64 = records::get(e.db(), NS, COUNTED)?.unwrap_or(0);
            records::put(e.db(), NS, COUNTED, &(so_far + most))?;
        }
        records::change_costs(e.db(), car, month, |all| {
            let mut any = false;
            for p in same {
                let ch = &p.todo.ch;
                if all.get(&ch.id) != p.todo.had.as_ref() {
                    continue;
                }
                given += u64::from(p.todo.had.is_none());
                marks.push(ch.id);
                all.insert(ch.id, p.cost);
                *span = (span.0.min(ch.start_ms), span.1.max(ch.end_ms.max(ch.start_ms) + 1));
                any = true;
            }
            any
        })?;
        for id in marks {
            if costs::kept_none(e, car, id)? {
                costs::put_kept_none(e, car, id, false)?;
            }
        }
        self.n += given;
        Ok(true)
    }

    /// Takes off the place's costs of imported charges whose rows are gone (an import's rows read again, moved to
    /// another car or time).
    fn sweep(&self, from: u64, to: u64) -> QResult<()> {
        let (e, car) = (self.e, self.car);
        let (mut t, end) = (from.max(FIRST_MS), to.min(now_ms().saturating_add(records::DAY_MS)));
        let last = records::month_of(end);
        loop {
            let month = records::month_of(t);
            if month > last {
                return Ok(());
            }
            if e.is_stopping() {
                return Err(stopped().into());
            }
            let gone = |id: u64, k: &CostEntry| -> QResult<bool> {
                Ok(crate::importer::is_imported(id)
                    && k.place.is_some()
                    && e.db().get::<Charge>(car, id)?.is_none_or(|c| records::month_of(c.start_ms) != month))
            };
            let mut out: HashMap<u64, CostEntry> = HashMap::new();
            for (id, k) in records::costs(e.db(), car, t)? {
                if gone(id, &k)? {
                    out.insert(id, k);
                }
            }
            // (looked at after the rows: a row an import took away to read it again was marked so before it went)
            if !out.is_empty() && crate::importer::reading_again(e.db(), car)? {
                out.retain(|id, _| !crate::importer::is_teslafi(*id));
            }
            if !out.is_empty() {
                records::change_costs(e.db(), car, t, |all| {
                    let before = all.len();
                    all.retain(|id, k| out.get(id) != Some(k));
                    all.len() != before
                })?;
            }
            // (27 days on is the next month at most one step later, never past it)
            while records::month_of(t) == month {
                t += 27 * records::DAY_MS;
            }
        }
    }
}

impl Engine {
    /// Queues a run over every car's charges ([`run`]).
    pub fn place_costs_soon(&self) {
        lock(&self.inner.place_costs_wanted).all = true;
        self.place_costs_queue();
    }

    /// Queues a run over a car's charges that start in `[from_ms, to_ms)`.
    pub(crate) fn place_costs_in(&self, car: CarId, from_ms: u64, to_ms: u64) {
        lock(&self.inner.place_costs_wanted).add(car, from_ms, to_ms);
        self.place_costs_queue();
    }

    /// (nothing while the engine is not running: its start queues one over everything)
    fn place_costs_queue(&self) {
        if self.handle().is_err() || self.inner.place_costs_queued.swap(true, Ordering::SeqCst) {
            return;
        }
        self.send(crate::Work::PlaceCosts);
    }

    /// Takes the runs the audit log has not had yet, oldest first (gone from here once taken).
    pub fn place_cost_audits(&self) -> Result<Vec<Audited>> {
        let _w = lock(&self.inner.invoice_write);
        let pending: Vec<Audited> = records::get(&self.inner.db, NS, PENDING)?.unwrap_or_default();
        if !pending.is_empty() {
            self.inner.db.kv().delete(NS, PENDING)?;
        }
        Ok(pending)
    }
}
