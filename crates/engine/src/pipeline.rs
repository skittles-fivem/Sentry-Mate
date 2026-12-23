//! Working on one log: its car, its decoding, the window of the timeline it changes, the car's Now.

use crate::live::{NowRead, Spend};
use crate::records::{self, CarMeta, DAY_MS, LogEntry, Outcome};
use crate::{Engine, Error, Event, NewKeys, Result, Work, live_gps, lock, now_ms};
use db::{Query, StateRow};
use model::{Car, CarId, Charge, ChargePoint, Drive, Input, Now, Sample, Source, StateSpan, VinInfo};
use std::sync::atomic::Ordering;
use std::time::Instant;

/// The name a car made for a new CAN key carries until its VIN is seen (then it is named after its model).
pub const NEW_CAR_NAME: &str = "New car";

/// The logs of a new key looked in for its VIN before it is given to the only car.
pub(crate) const VIN_LOGS: usize = 20;
/// A rebuild of a period that cuts a drive or charge rebuilds a window per log from this long before its start
/// (ms; at least the parking and charging gaps): a log is about a minute long, so none before carries a sample of
/// it, unless a rebuild makes it start earlier than the one stored by more than this.
pub(crate) const TAIL_MARGIN_MS: u64 = 3_600_000;
/// Why a run of logs ended part way: the server stopped (a restart, or its data moved away); the next start goes on.
pub(crate) const STOPPING_LOGS: &str = "the server is stopping: the logs left are decoded at its next start";

/// The VIN in a log's own frames.
pub(crate) fn log_vin(log: &[u8]) -> Option<VinInfo> {
    let mut c = timeline::VinCollector::new();
    // a log that can't be read to its end still gives what came before
    let _ = logfmt::read_log(log, logfmt::Limits::default(), |l| {
        if c.vin().is_none()
            && let logfmt::Line::Frame(f) = logfmt::Line::parse(l)
        {
            c.add_frame(&f);
        }
    });
    c.vin().cloned()
}

/// The VIN a sidecar names (`vin`, or `car.vin`; not signed, so only while the log's own frames have none).
pub(crate) fn sidecar_vin(side: &serde_json::Value) -> Option<VinInfo> {
    let text = side.get("vin").or_else(|| side.get("car").and_then(|c| c.get("vin")))?.as_str()?;
    timeline::decode_vin(text, 0)
}

/// A car's name from its VIN: `Model Y XP7YGC`.
pub(crate) fn name_from_vin(v: &VinInfo) -> String {
    let short: String = v.vin_prefix.chars().take(6).collect();
    match v.model_name() {
        Some(m) => format!("{m} {short}"),
        None => format!("Car {short}"),
    }
}

pub(crate) fn status_word(s: &ingest::judge::Status) -> &'static str {
    use ingest::judge::Status;
    match s {
        Status::Verified => "verified",
        Status::Failed => "failed",
        Status::CouldNotSign => "could_not_sign",
        Status::Unsigned => "unsigned",
        Status::Waiting => "waiting",
    }
}

/// Whether a log's entry is still what working on it now would give: its check allows its data the same way (a key
/// distrusted, a log judged again, or the owner's "use it anyway" all change that), and it was decoded with these
/// rules and this DBC set.
pub(crate) fn fresh(e: &LogEntry, r: &ingest::judge::Record, profile: &str) -> bool {
    e.rules == records::rules() && fresh_but_rules(e, r, profile)
}

/// [`fresh`] but for the rules it was made with (made with older ones, it is the same log checked the same way).
pub(crate) fn fresh_but_rules(e: &LogEntry, r: &ingest::judge::Record, profile: &str) -> bool {
    e.usable == r.usable() && e.status == status_word(&r.status) && e.profile == profile
}

/// Whether a log decoded without its sidecar (`facts`: its times are its frames' and nothing says why it was closed)
/// reads otherwise with this one. Never so once it was decoded with it.
fn sidecar_adds(facts: &timeline::LogFacts, side: &serde_json::Value) -> bool {
    let s = timeline::LogFacts::from_sidecar(side);
    let start = if s.start_ms > 0 { s.start_ms } else { facts.start_ms };
    let end = if s.end_ms > 0 { s.end_ms } else { facts.end_ms };
    (s.closed, start, end.max(start)) != (facts.closed, facts.start_ms, facts.end_ms)
}

/// How far before its name's start a left-out log's hole may begin, and how long after it it may end. A log holds a
/// minute of frames (frames queued before it opened come a few seconds early); its sidecar's span is not signed.
pub(crate) const HOLE_BEFORE_MS: u64 = 60_000;
pub(crate) const HOLE_AFTER_MS: u64 = 60_000;

/// Where a log's data goes when it was left out: the span its sidecar names (not signed, so held to its name's minute
/// and the few seconds before it), else its name's minute. A forged sidecar can't turn days of the car's history
/// unknown. The span is the log's own alone, never bounded by the car's other data (its newest when the log is worked
/// on), so a log worked on after newer ones (a logger's backlog behind its new logs) gets the span a full rebuild,
/// which works on a car's logs oldest first, gives it.
pub(crate) fn side_span(side: &serde_json::Value, start: u64) -> (u64, u64) {
    let f = timeline::LogFacts::from_sidecar(side);
    if f.start_ms > 0 && f.end_ms > f.start_ms {
        let a = f.start_ms.clamp(start.saturating_sub(HOLE_BEFORE_MS), start);
        (a, f.end_ms.clamp(a.saturating_add(1), start.saturating_add(HOLE_AFTER_MS)))
    } else {
        (start, start.saturating_add(60_000))
    }
}

/// How a log ranks as the one source of a span its key shares with another key's (lower first): the car's preferred
/// key, else a verified log, else the one with fewer drops; then the key and the start, so the choice is the same
/// every time.
type Rank = (bool, bool, u32, String, u64);

fn rank(c: &Car, key: &str, status: &str, dropped: u32, start: u64) -> Rank {
    (c.preferred_key.as_deref() != Some(key), status != "verified", dropped, key.to_string(), start)
}

/// The samples a log decoded with, to write.
pub(crate) struct Mine<'a> {
    pub key: &'a str,
    pub status: &'a str,
    pub dropped: u32,
    pub samples: &'a [Sample],
}

/// Merges `new` points into `old` by time (`new` wins), sorted.
pub(crate) fn merge_points<P: db::Point>(old: Vec<P>, new: &[P]) -> Vec<P> {
    let mut by: std::collections::BTreeMap<u64, P> = old.into_iter().map(|p| (p.t_ms(), p)).collect();
    for p in new {
        by.insert(p.t_ms(), p.clone());
    }
    by.into_values().collect()
}

/// Whether a log's own frames name another car than the one whose VIN came from frames.
pub(crate) fn other_vin(c: &Car, seen: Option<&VinInfo>) -> bool {
    match (&c.vin, seen) {
        (Some(have), Some(v)) => have.via != 0 && v.via != 0 && have.vin_prefix != v.vin_prefix,
        _ => false,
    }
}

/// All rows of a table of a car meeting `[from_ms, to_ms)`, oldest first.
pub(crate) fn all_rows<T: db::Item>(
    db: &db::Db,
    car: CarId,
    from_ms: u64,
    to_ms: u64,
    source: Option<Source>,
) -> Result<Vec<T>> {
    let mut out = Vec::new();
    let mut q = Query::between(from_ms, to_ms).oldest_first().limit(db::MAX_PAGE);
    q.source = source;
    loop {
        let page = db.list::<T>(car, &q)?;
        out.extend(page.items);
        match page.next {
            Some(c) => q.after = Some(c),
            None => return Ok(out),
        }
    }
}

impl Engine {
    /// The car a CAN key belongs to; a key no car claims makes one or waits ([`NewKeys`]).
    pub(crate) fn car_of_key(&self, key: &str) -> Result<Option<CarId>> {
        let db = &self.inner.db;
        if let Some(c) = db.car_for_key(key)? {
            return Ok(Some(c));
        }
        let _one = lock(&self.inner.claim);
        if let Some(c) = db.car_for_key(key)? {
            return Ok(Some(c));
        }
        let held = records::waiting_keys(db)?.get(key).is_some_and(|w| w.held);
        let token = if held { None } else { self.token_of(key)? };
        // a token made on a car's page names its car
        let named = match &token {
            Some(t) => records::token_cars(db)?.get(&t.id).copied().filter(|&c| db.car(c).ok().flatten().is_some()),
            None => None,
        };
        let cars = db.fleet(&db::FleetQuery { search: None, limit: 2, after: None })?.cars;
        let take = match self.inner.opts.new_keys {
            _ if held => None,
            _ if named.is_some() => named.map(Some),
            NewKeys::NewCar => Some(None),
            NewKeys::OnlyCarElseWait if cars.is_empty() => Some(None),
            NewKeys::OnlyCarElseWait if cars.len() == 1 => match cars.first() {
                Some(e) if self.same_car(&e.car, key, token.as_ref())? => Some(Some(e.car.id)),
                // another car's logger (another VIN, or a token made for another car): a car of its own
                Some(_) => Some(None),
                None => None,
            },
            NewKeys::OnlyCarElseWait => match &token {
                Some(t) => self.car_by_token_name(&t.car)?.map(Some),
                None => None,
            },
            NewKeys::Wait => None,
        };
        match take {
            Some(None) => {
                let car = db.create_car(Car {
                    id: 0,
                    name: NEW_CAR_NAME.into(),
                    vehicle_keys: vec![key.to_string()],
                    preferred_key: None,
                    vin: None,
                    profile_setting: None,
                    time_zone: self.inner.default_zone(),
                    time_zone_typed: Some(false),
                    efficiency_wh_km: None,
                    created_ms: now_ms(),
                    inputs: model::Inputs::SMO,
                })?;
                self.forget_waiting(key)?;
                self.emit(Event::Fleet { car: car.id, change: "added", name: Some(car.name.clone()) });
                Ok(Some(car.id))
            }
            Some(Some(id)) => {
                self.add_key(id, key)?;
                Ok(Some(id))
            }
            None => {
                // counted from the key's records, so telling it again (or a restart) counts no log twice
                let book = self.inner.judge.book_here(key);
                let waiting = book.logs.values().filter(|r| r.status != ingest::judge::Status::Waiting).count();
                let newest = book.logs.values().map(|r| r.arrived_ms).max();
                let mut w = records::waiting_keys(db)?;
                let now = now_ms();
                let e = w.entry(key.to_string()).or_insert(records::WaitingKey {
                    first_seen_ms: now,
                    last_upload_ms: now,
                    logs_waiting: 0,
                    held: false,
                });
                e.last_upload_ms = newest.unwrap_or(now).max(e.last_upload_ms);
                e.logs_waiting = waiting as u64;
                records::put_waiting_keys(db, &w)?;
                Ok(None)
            }
        }
    }

    /// The upload token tied to a CAN key (its first upload tied them), when the engine knows the tokens.
    pub(crate) fn token_of(&self, key: &str) -> Result<Option<ingest::tokens::Token>> {
        let Some(tokens) = self.tokens() else { return Ok(None) };
        let list = self.handle()?.block_on(tokens.list());
        Ok(list.into_iter().find(|t| t.vehicle_key.as_deref() == Some(key)))
    }

    /// The car the upload token tied to a key no car has yet gives it, as [`Engine::car_of_key`] decides: the car the
    /// token was made for on that car's page, else (with [`NewKeys::OnlyCarElseWait`]) the one its name is of. `None`:
    /// no such token or car, or a key that waits for an admin whatever its token.
    pub(crate) fn token_car(&self, key: &str) -> Result<Option<CarId>> {
        let db = &self.inner.db;
        if records::waiting_keys(db)?.get(key).is_some_and(|w| w.held) {
            return Ok(None);
        }
        let Some(token) = self.token_of(key)? else { return Ok(None) };
        let named = records::token_cars(db)?.get(&token.id).copied();
        if let Some(c) = named
            && db.car(c)?.is_some()
        {
            return Ok(Some(c));
        }
        match self.inner.opts.new_keys {
            NewKeys::OnlyCarElseWait => self.car_by_token_name(&token.car),
            NewKeys::NewCar | NewKeys::Wait => Ok(None),
        }
    }

    /// The VIN in the frames of a key's first usable logs (the first [`VIN_LOGS`] looked at), when one names it.
    pub(crate) fn key_vin(&self, key: &str) -> Result<Option<VinInfo>> {
        let book = self.inner.judge.book_here(key);
        let mut names: Vec<(u64, String)> = book
            .logs
            .iter()
            .filter(|(_, r)| r.usable())
            .filter_map(|(n, _)| records::name_start_ms(n).map(|t| (t, n.clone())))
            .collect();
        names.sort();
        for (_, name) in names.into_iter().take(VIN_LOGS) {
            let bytes = self.inner.store.read_here(&name).map_err(|e| Error::Store(e.to_string()))?;
            if let Some(v) = bytes.as_deref().and_then(|b| log_vin(b)) {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// A car's VIN as its logs' frames give it: the car's own when it came from frames, else its keys' first logs'.
    fn car_vin(&self, c: &Car) -> Result<Option<VinInfo>> {
        if let Some(v) = c.vin.as_ref().filter(|v| v.via != 0) {
            return Ok(Some(v.clone()));
        }
        for k in &c.vehicle_keys {
            if let Some(v) = self.key_vin(k)? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// Whether a key no car claims is the car's (a new Screenmate, or the app reinstalled, on the same car): not when
    /// its token was made for another car's name than the car's tokens, nor when its logs' frames name another VIN.
    fn same_car(&self, c: &Car, key: &str, token: Option<&ingest::tokens::Token>) -> Result<bool> {
        if let (Some(t), Some(tokens)) = (token, self.tokens())
            && !t.car.trim().is_empty()
        {
            let list = self.handle()?.block_on(tokens.list());
            let names: Vec<&str> = list
                .iter()
                .filter(|o| o.vehicle_key.as_ref().is_some_and(|k| c.vehicle_keys.contains(k)))
                .map(|o| o.car.trim())
                .filter(|n| !n.is_empty())
                .collect();
            if !names.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(t.car.trim())) {
                return Ok(false);
            }
        }
        match (self.key_vin(key)?, self.car_vin(c)?) {
            (Some(theirs), Some(ours)) => Ok(theirs.vin_prefix == ours.vin_prefix),
            _ => Ok(true),
        }
    }

    /// The one car, among several, whose keys' tokens carry this car name.
    fn car_by_token_name(&self, name: &str) -> Result<Option<CarId>> {
        let (name, Some(tokens)) = (name.trim(), self.tokens()) else { return Ok(None) };
        if name.is_empty() {
            return Ok(None);
        }
        let db = &self.inner.db;
        let mut found: Vec<CarId> = Vec::new();
        for t in self.handle()?.block_on(tokens.list()) {
            if t.car.trim().eq_ignore_ascii_case(name)
                && let Some(k) = &t.vehicle_key
                && let Some(c) = db.car_for_key(k)?
                && !found.contains(&c)
            {
                found.push(c);
            }
        }
        Ok(if found.len() == 1 { found.first().copied() } else { None })
    }

    fn forget_waiting(&self, key: &str) -> Result<()> {
        let mut w = records::waiting_keys(&self.inner.db)?;
        if w.remove(key).is_some() {
            records::put_waiting_keys(&self.inner.db, &w)?;
        }
        Ok(())
    }

    fn add_key(&self, car: CarId, key: &str) -> Result<()> {
        let db = &self.inner.db;
        {
            let _record = lock(&self.inner.car_record);
            let mut c = db.car(car)?.ok_or(db::Error::NoSuchCar(car))?;
            if !c.vehicle_keys.iter().any(|k| k == key) {
                c.vehicle_keys.push(key.to_string());
                db.update_car(c)?;
            }
        }
        self.forget_waiting(key)
    }

    /// CAN keys no car claims yet, and since when (for `/can-keys?assigned=false`).
    pub fn waiting_keys(&self) -> Result<std::collections::BTreeMap<String, records::WaitingKey>> {
        records::waiting_keys(&self.inner.db)
    }

    /// Gives a CAN key to a car (a waiting key, or one moved from another car), then works on its logs.
    pub fn assign_key(&self, key: &str, car: CarId) -> Result<()> {
        // (the car the key left: what the key gave it is taken out once the claim is let go)
        let mut left = None;
        {
            // (only the cars' records under the claim, never a car's lock: a car's long work would keep every new
            // key's logs, and this key's, waiting for it)
            let _one = lock(&self.inner.claim);
            let db = &self.inner.db;
            db.car(car)?.ok_or(db::Error::NoSuchCar(car))?;
            if let Some(other) = db.car_for_key(key)?.filter(|&o| o != car)
                && let Some(mut o) = db.car(other)?
            {
                let _record = lock(&self.inner.car_record);
                o = db.car(other)?.unwrap_or(o);
                o.vehicle_keys.retain(|k| k != key);
                if o.preferred_key.as_deref() == Some(key) {
                    o.preferred_key = None;
                }
                Self::note_dropped_key(db, other, key)?;
                db.update_car(o)?;
                left = Some(other);
            }
            self.add_key(car, key)?;
        }
        // the key's logs worked on in the car it goes to at once, not after the car it leaves is done with: taking
        // out what they gave that car waits for its lock piece by piece (a long job of it lets it in only between
        // its steps), and meanwhile the new car's timeline would have only the key's new logs, not the drives and
        // charges before them that its stretches start from
        self.reconcile(Some(car));
        // what the key's logs gave the car it leaves goes with it: its trips and positions are the other car's
        // (a failure part way: a look at that car a little later carries it on, also while a full rebuild makes it)
        if let Some(other) = left {
            self.drop_key(other, key).and_then(|()| self.drop_key_rest(other)).inspect_err(|_| {
                self.reconcile_later(other);
            })?;
        }
        Ok(())
    }

    /// Takes a CAN key from its car (what its logs gave the car goes with it); it then waits for an admin.
    pub fn unassign_key(&self, key: &str) -> Result<()> {
        let db = &self.inner.db;
        // (what the key gave the car is taken out once the claim is let go: the car's lock is never waited for
        // under it)
        let car = {
            let _one = lock(&self.inner.claim);
            let Some(car) = db.car_for_key(key)? else { return Ok(()) };
            {
                let _record = lock(&self.inner.car_record);
                if let Some(mut c) = db.car(car)? {
                    c.vehicle_keys.retain(|k| k != key);
                    if c.preferred_key.as_deref() == Some(key) {
                        c.preferred_key = None;
                    }
                    Self::note_dropped_key(db, car, key)?;
                    db.update_car(c)?;
                }
            }
            let book = self.inner.judge.book_here(key);
            let now = now_ms();
            let mut w = records::waiting_keys(db)?;
            w.insert(
                key.to_string(),
                records::WaitingKey {
                    first_seen_ms: book.logs.values().map(|r| r.arrived_ms).min().unwrap_or(now),
                    last_upload_ms: book.logs.values().map(|r| r.arrived_ms).max().unwrap_or(now),
                    logs_waiting: book.logs.values().filter(|r| r.status != ingest::judge::Status::Waiting).count()
                        as u64,
                    held: true,
                },
            );
            records::put_waiting_keys(db, &w)?;
            car
        };
        // (a failure part way: a look at the car a little later carries it on, also while a full rebuild makes it)
        self.drop_key(car, key).and_then(|()| self.drop_key_rest(car)).inspect_err(|_| self.reconcile_later(car))
    }

    /// Notes `key` taken from `car` before its entries there are taken out ([`records::dropped_keys`]); the caller
    /// holds the lock of the cars' records.
    fn note_dropped_key(db: &db::Db, car: CarId, key: &str) -> Result<()> {
        let mut keys = records::dropped_keys(db, car)?;
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_string());
            records::put_dropped_keys(db, car, &keys)?;
        }
        Ok(())
    }

    /// `key` crossed off the keys taken from `car` whose entries are left to take out.
    fn forget_dropped_key(&self, car: CarId, key: &str) -> Result<()> {
        let db = &self.inner.db;
        let _record = lock(&self.inner.car_record);
        let mut keys = records::dropped_keys(db, car)?;
        if let Some(i) = keys.iter().position(|k| k == key) {
            keys.remove(i);
            records::put_dropped_keys(db, car, &keys)?;
        }
        Ok(())
    }

    /// What CAN keys taken from `car` left to do there, carried on (a restart part way through, or the key's own
    /// taking out stopped by a failure): their entries taken out ([`Engine::drop_key`]), their samples written again
    /// and their windows noted to rebuild ([`Engine::drop_key_samples`]). Quick when nothing is left. From a look at
    /// the car ([`Engine::reconcile_car`]), which rebuilds the windows noted next; also while a full rebuild makes the
    /// car ([`Engine::lane_look`], `live`: the car's lock taken as live work takes it, the windows noted then left to
    /// its lane), or the key's drives, charges and positions would stay in the history in use until its switch, hours
    /// away maybe. Never under the claim: the car's lock is waited for here.
    pub(crate) fn finish_dropped_keys(&self, car: CarId, live: bool) -> Result<()> {
        let db = &self.inner.db;
        // (tests: a failure that lasts, as a damaged record would give)
        if self.inner.look_fail.load(Ordering::SeqCst) {
            return Err(Error::Other(format!("a test's lasting failure carrying on the keys taken from car {car}")));
        }
        let keys = records::dropped_keys(db, car)?;
        if keys.is_empty() && records::key_samples(db, car)?.is_empty() {
            return Ok(());
        }
        for key in keys {
            self.drop_key(car, &key)?;
        }
        self.drop_key_samples(car, live)
    }

    /// The names admins gave CAN Bridge keys (key → name).
    pub fn key_names(&self) -> Result<std::collections::BTreeMap<String, String>> {
        records::key_names(&self.inner.db)
    }

    /// Names a CAN Bridge key (`None`: forgets its name); whether that changed anything. The caller checks the name.
    pub fn set_key_name(&self, key: &str, name: Option<&str>) -> Result<bool> {
        let _one = lock(&self.inner.claim);
        let db = &self.inner.db;
        let mut m = records::key_names(db)?;
        let changed = match name {
            Some(n) => m.insert(key.to_string(), n.to_string()).as_deref() != Some(n),
            None => m.remove(key).is_some(),
        };
        if changed {
            records::put_key_names(db, &m)?;
        }
        Ok(changed)
    }

    /// Makes `key` its car's preferred key (`true`), or no longer (`false`); the car's samples are written again so
    /// each second's source follows it.
    pub fn set_preferred(&self, key: &str, preferred: bool) -> Result<Option<CarId>> {
        let db = &self.inner.db;
        let Some(car) = db.car_for_key(key)? else { return Ok(None) };
        let changed = {
            let _record = lock(&self.inner.car_record);
            let Some(mut c) = db.car(car)? else { return Ok(None) };
            let was = c.preferred_key.clone();
            if preferred {
                c.preferred_key = Some(key.to_string());
            } else if c.preferred_key.as_deref() == Some(key) {
                c.preferred_key = None;
            }
            let changed = c.preferred_key != was;
            if changed {
                // (the rebuild it asks for noted first: a server killed from here on does it at its next start)
                if self.handle().is_ok() {
                    self.note_whole_asked(car)?;
                    records::put_preferred_asked(db, car)?;
                }
                db.update_car(c)?;
            }
            changed
        };
        if changed && self.handle().is_ok() {
            self.rebuild_because(
                crate::Scope::car(car),
                crate::jobs::What::WHOLE,
                crate::versions::Cause::preferred_key(),
                true,
            )?;
        }
        Ok(Some(car))
    }

    /// Takes out of `car` the entries of one key's logs, under one short hold of the car's lock (records only),
    /// noting what that leaves to do ([`records::KeySamples`]: the seconds of samples they gave and the windows they
    /// were in) before the entries go, for [`Engine::drop_key_rest`], which writes those samples again and then
    /// rebuilds the windows without them, a piece at a time; kept until done, so a crash or an error from here on
    /// leaves it for the next look at the car. The lock is taken as live work takes it ([`Engine::lock_live`]): a
    /// long job of the car lets it in between its steps. Never called under the claim: the car's long work would
    /// keep every new key's logs waiting for it. A key given back to the car meanwhile keeps its entries.
    fn drop_key(&self, car: CarId, key: &str) -> Result<()> {
        let db = &self.inner.db;
        let l = self.car_lock(car);
        let _held = self.lock_live(car, &l);
        let _by = self.held_by(car, "a CAN key taken from it");
        let Some(c) = db.car(car)? else { return self.forget_dropped_key(car, key) };
        if c.vehicle_keys.iter().any(|k| k == key) {
            return self.forget_dropped_key(car, key);
        }
        let mut meta = records::meta(db, car)?;
        let mut spans = Vec::new();
        let mut sample_spans = Vec::new();
        let mut names = Vec::new();
        let mut changed = Vec::new();
        for d in meta.days.clone() {
            let mut rec = records::day(db, car, d)?;
            let before = rec.logs.len();
            rec.logs.retain(|name, e| {
                if e.key != key {
                    return true;
                }
                names.push(name.clone());
                spans.push(e.span());
                meta.uncount(e);
                if let Outcome::Decoded { samples_from_ms: Some(a), samples_to_ms: Some(b), .. } = &e.outcome {
                    sample_spans.push((*a, *b));
                }
                false
            });
            if rec.logs.len() != before {
                changed.push((d, rec));
            }
        }
        if !spans.is_empty() {
            // what is left to do noted before the entries go: a restart in between takes them out again and notes
            // the same
            let mut left = records::key_samples(db, car)?;
            left.samples.extend(sample_spans);
            left.samples = join_spans(std::mem::take(&mut left.samples));
            left.windows.extend(spans);
            left.windows = join_spans(std::mem::take(&mut left.windows));
            records::put_key_samples(db, car, &left)?;
            // the logs' firmware fingerprints taken out before their entries: their names are known only from the
            // entries, so once those are written out a restart would find none to take out (taking them out again is
            // harmless)
            self.fw_forget(car, &names)?;
            for (d, rec) in changed {
                records::put_day(db, car, d, &rec)?;
                if rec.logs.is_empty() && rec.cuts.is_empty() {
                    meta.days.remove(&d);
                }
            }
            // (tests: stopped here, as by a crash, the day records written and the meta not)
            if self.inner.drop_key_crash_days.swap(false, Ordering::SeqCst) {
                return Err(Error::Other("a made-up crash once a CAN key's day records were written".into()));
            }
            records::put_meta(db, car, &meta)?;
        }
        self.forget_dropped_key(car, key)
    }

    /// The rest of [`Engine::drop_key`]: the samples of the keys taken from `car` written again without theirs
    /// ([`Engine::drop_key_samples`]), then the windows they were in rebuilt without them ([`Engine::rebuild_dirty`]:
    /// in pieces, the car let go between them).
    fn drop_key_rest(&self, car: CarId) -> Result<()> {
        if self.inner.drop_key_crash.swap(false, Ordering::SeqCst) {
            return Err(Error::Other("a made-up crash before a CAN key's samples were taken out".into()));
        }
        self.drop_key_samples(car, false)?;
        self.rebuild_dirty(car)?;
        // Windows left noted: a full rebuild of the car wants it ([`Engine::full_wants_car`]), and the noted rebuild
        // leaves them to its switch, hours away maybe, the keys' drives, charges and positions shown all that while
        // (another owner's car's, maybe). The car's lane rebuilds them in the history in use now, between its new logs
        // and before a CAN import's backlog, as live work: the full rebuild's switch still sees the car's keys
        // changed and makes the car again.
        if !records::dirty(&self.inner.db, car)?.is_empty() {
            self.lane_dirty_soon(car);
        }
        Ok(())
    }

    /// The samples of the CAN keys taken from `car` still noted ([`records::KeySamples`]) written again without
    /// theirs (the car's other keys' come back where they shared seconds), a span per hold of the car's lock, each
    /// crossed off the note as it is written, the car let go between them (what waits for the car goes first): a key
    /// with years of logs held the car (and every key's claim) for as long as all of it took. Only once none is left
    /// are the windows their logs were in noted to rebuild: noted before, any rebuild of the car's noted windows in
    /// between (another key's taking out, a look at the car's logs, its lane) would build them again from the samples
    /// the keys gave and cross them off, and the keys' drives and positions would stay. Two keys taken out at once
    /// share the work: whichever writes the last span notes the windows of both. Also from a look at the car
    /// ([`Engine::finish_dropped_keys`]): what a crash or an error left of it is done there. `live`: each hold taken as
    /// live work takes the car's lock ([`Engine::car_hold_live`]: a long job of the car lets it in between its steps).
    fn drop_key_samples(&self, car: CarId, live: bool) -> Result<()> {
        let db = &self.inner.db;
        let l = self.car_lock(car);
        let what = "the samples of a CAN key taken from it";
        loop {
            self.let_live_in(car);
            let hold = if live { self.car_hold_live(car, &l, what) } else { self.car_hold(car, &l, what) };
            let mut left = records::key_samples(db, car)?;
            let Some(c) = db.car(car)? else {
                return records::put_key_samples(db, car, &records::KeySamples::default());
            };
            let Some(&(a, b)) = left.samples.first() else {
                // every second the keys gave written again: their windows rebuilt from samples without them
                if !left.windows.is_empty() {
                    let mut dirty = records::dirty(db, car)?;
                    dirty.append(&mut left.windows);
                    records::put_dirty(db, car, &dirty)?;
                    records::put_key_samples(db, car, &left)?;
                }
                return Ok(());
            };
            // (the car as it is now: the keys are not its keys any more)
            self.write_samples(car, &c, "", a, b, None)?;
            left.samples.remove(0);
            records::put_key_samples(db, car, &left)?;
            drop(hold);
            // (tests: a failure part way, the rest left to the next start; a wait between two spans, the car let go)
            if self.inner.drop_samples_fail.swap(false, Ordering::SeqCst) {
                return Err(Error::Other(format!("a test's failure writing the samples of car {car} again")));
            }
            let pause = self.inner.drop_samples_pause_ms.load(Ordering::SeqCst);
            if pause > 0 {
                std::thread::sleep(std::time::Duration::from_millis(pause));
            }
        }
    }

    /// Makes the next CAN key taken from a car stop as by a crash before its samples are taken out (tests).
    #[doc(hidden)]
    pub fn drop_key_crash_for_tests(&self) {
        self.inner.drop_key_crash.store(true, Ordering::SeqCst);
    }

    /// Makes the next CAN key taken from a car stop as by a crash once its day records are written, before the car's
    /// meta is (tests).
    #[doc(hidden)]
    pub fn drop_key_crash_days_for_tests(&self) {
        self.inner.drop_key_crash_days.store(true, Ordering::SeqCst);
    }

    /// One log told of by the judge whose key no car had when it came (a worker of its own: the key's car is made
    /// or found here, [`Engine::car_of_key`]): handed to that car's lane ([`crate::lane`]), which works on it.
    /// Whether it was handed on (else it was let go: its key waits for an admin, or it failed). The key's logs told
    /// after it, which waited behind it ([`crate::Inner::key_wait`]), go the same way, after it and in the order told:
    /// handed on under the wait's lock, so a log of the key told meanwhile, which finds the car, goes after them.
    /// Should finding the car fail (a db read failing for a moment), only this log is let go, as it always was: the
    /// first of those that waited behind it tries again here, the rest still waiting behind it (never sent again:
    /// a log of the key told meanwhile, already taken off the queue, would go ahead of them).
    pub(crate) fn work_log(&self, key: &str, name: &str, bulk: bool) -> Result<bool> {
        // (the log that looks for the car: this worker's own first, then one that waited behind a failed look)
        let (mut finder, mut finder_bulk) = (name.to_string(), bulk);
        // (the failure that let this worker's own log go: what it answers once the key's logs are handed on)
        let mut own_err: Option<crate::Error> = None;
        loop {
            // (tests: a failure for a moment, once)
            let fail = lock(&self.inner.key_car_fail).take();
            let found = match fail {
                Some(ms) => {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    Err(crate::Error::Other(format!("a test's failure finding the car of the key {key}")))
                }
                None => self.car_of_key(key),
            };
            let own = own_err.is_none();
            let answer = |handed: bool, err: Option<crate::Error>| match err {
                Some(err) => Err(err),
                None => Ok(handed),
            };
            let mut wait = lock(&self.inner.key_wait);
            match found {
                Ok(Some(car)) => {
                    let rest = wait.remove(key).unwrap_or_default();
                    self.lane_push(car, key.to_string(), finder, finder_bulk);
                    for (n, b) in rest {
                        self.lane_push(car, key.to_string(), n, b);
                    }
                    // (this worker's own log handed on only when it was the finder)
                    return answer(own, own_err);
                }
                Ok(None) => {
                    let rest = wait.remove(key).unwrap_or_default();
                    // (the key waits for an admin: its logs too)
                    self.take_told(key, &finder);
                    for (n, _) in &rest {
                        self.take_told(key, n);
                    }
                    // (each was counted as work sent when told; the worker counts its own done)
                    let others = rest.len() as u64 + u64::from(!own);
                    self.inner.outstanding.fetch_sub(others, Ordering::SeqCst);
                    return answer(false, own_err);
                }
                Err(err) => {
                    self.take_told(key, &finder);
                    if own {
                        own_err = Some(err);
                    } else {
                        // (a log that waited, let go: counted done here, its failure shown)
                        self.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
                        self.failed(&err);
                    }
                    // (the first that waited tries again, the rest left waiting behind it, under the wait's lock: the
                    // key's logs told meanwhile still queue behind them)
                    match wait.get_mut(key).filter(|q| !q.is_empty()).map(|q| q.remove(0)) {
                        Some((n, b)) => (finder, finder_bulk) = (n, b),
                        None => {
                            wait.remove(key);
                            return answer(false, own_err);
                        }
                    }
                }
            }
        }
    }

    /// Takes `name` off the logs of `key` told and not yet taken (see `Inner::told`).
    pub(crate) fn take_told(&self, key: &str, name: &str) {
        let mut told = lock(&self.inner.told);
        let Some(q) = told.get_mut(key) else { return };
        if let Some(i) = q.iter().position(|n| n == name) {
            q.remove(i);
        }
        if q.is_empty() {
            told.remove(key);
        }
    }

    /// Whether a log whose entry is as its check says ([`fresh`]) is to be worked on again all the same, its file
    /// readable now:
    /// - the server had lost it when it was worked on, and it is back (the car sent it again, a backup was restored);
    /// - it was decoded while its sidecar was lost, and that is back;
    /// - it has more samples than its span has seconds, so some were never written: a version before took them as they
    ///   came from a log whose frame times step back (its span could even be the wrong way round).
    ///
    /// Working on it ends each of these, so it is never asked for over and over. A file is read only for an entry
    /// that may be one of them (hardly any).
    pub(crate) fn log_to_redo(&self, name: &str, e: &LogEntry, r: &ingest::judge::Record) -> bool {
        let read = |n: &str| self.inner.store.read_here(n).ok().flatten();
        let redo = match &e.outcome {
            Outcome::Hole { reason, .. } => reason == "not_stored",
            Outcome::Decoded { samples_from_ms: Some(a), samples_to_ms: Some(b), samples, .. }
                if u64::from(*samples) * 1000 > b.saturating_sub(*a) =>
            {
                true
            }
            Outcome::Decoded { facts, .. } => {
                facts.closed == timeline::Closed::Unknown
                    && r.had_sidecar()
                    && facts.start_ms == facts.first_frame_ms.unwrap_or(0)
                    && read(&format!("{name}.json"))
                        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                        .is_some_and(|side| sidecar_adds(facts, &side))
            }
        };
        redo && read(name).is_some()
    }

    /// Works on one log of `car` (its lock held): decoded (or left out) and recorded, then the window it changes is
    /// rebuilt. A log already worked on the same way is left as it is unless `force`.
    ///
    /// `rebuild`: `false` leaves the window for [`Self::rebuild_dirty`] (it stays noted dirty, as when a crash came
    /// between the two: several logs' windows are then rebuilt as one).
    pub(crate) fn log_locked(&self, car: CarId, key: &str, name: &str, force: bool, rebuild: bool) -> Result<()> {
        self.log_read(car, key, name, force, rebuild, None)
    }

    /// [`Self::log_locked`], with the log read and decoded ahead (`ahead`, [`crate::ahead`]): its reading is used
    /// where it was made with the DBC set and GPS layout the car has now, else the log is decoded here as it would
    /// be without it.
    pub(crate) fn log_read(
        &self,
        car: CarId,
        key: &str,
        name: &str,
        force: bool,
        rebuild: bool,
        ahead: Option<crate::ahead::Read>,
    ) -> Result<()> {
        self.log_read_noted(car, key, name, force, rebuild, ahead).map(drop)
    }

    /// [`Self::log_read`], answering the span the log noted dirty when it was worked on and its window left
    /// (`rebuild` false) for the caller to rebuild (`None`: nothing noted, or rebuilt here).
    pub(crate) fn log_read_noted(
        &self,
        car: CarId,
        key: &str,
        name: &str,
        force: bool,
        rebuild: bool,
        mut ahead: Option<crate::ahead::Read>,
    ) -> Result<Option<(u64, u64)>> {
        let db = &self.inner.db;
        let Some(record) = self.inner.judge.record_here(key, name) else { return Ok(None) };
        if record.status == ingest::judge::Status::Waiting {
            return Ok(None);
        }
        let Some(start) = records::name_start_ms(name) else { return Ok(None) };
        let Some(mut c) = db.car(car)? else { return Ok(None) };
        let old = records::entry(db, car, name)?;
        let usable = record.usable();
        let status = status_word(&record.status);
        if !force
            && let Some(e) = &old
            && fresh(e, &record, c.profile().dbc_name())
            && !self.log_to_redo(name, e, &record)
        {
            // (kept from before the arrival time was noted: noted once, then left)
            let mut meta = records::meta(db, car)?;
            if meta.note_arrived(record.arrived_ms) {
                records::put_meta(db, car, &meta)?;
            }
            // (its data were in when the rows that waited for it were made)
            self.ids_log_worked(car, name, None)?;
            return Ok(None);
        }
        let began = Instant::now();
        let read = |n: &str| self.inner.store.read_here(n).map_err(|e| Error::Store(e.to_string()));
        let us = |t: Instant| u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
        let mut profile_changed = false;
        let old_samples = match &old {
            Some(LogEntry {
                outcome: Outcome::Decoded { samples_from_ms: Some(a), samples_to_ms: Some(b), .. },
                ..
            }) => Some((*a, *b)),
            _ => None,
        };
        let mut wrote_samples = false;
        let mut firmware: Option<(timeline::LogFirmware, bool)> = None;
        let mut internal_gps: Option<bool> = None;
        let outcome = if usable {
            let t = Instant::now();
            let stored = match ahead.as_mut() {
                Some(a) => std::mem::replace(&mut a.stored, Ok(None))?,
                None => self.read_stored(name)?,
            };
            self.inner.counters.read_us.fetch_add(us(t), Ordering::Relaxed);
            match stored {
                None => Outcome::Hole { from_ms: start, to_ms: start + 60_000, reason: "not_stored".into() },
                Some((bytes, side)) => {
                    // the VIN: from the log's own frames (signed with the log), else its sidecar while the car has
                    // none; a VIN from a sidecar (`via` 0) gives way to one from frames
                    let from_sidecar = c.vin.as_ref().is_none_or(|v| v.via == 0);
                    let seen = if from_sidecar { log_vin(&bytes) } else { None };
                    let seen = match seen {
                        Some(v) => Some(v),
                        None if c.vin.is_none() => sidecar_vin(&side),
                        None => None,
                    };
                    if let Some(v) = seen
                        && c.vin.as_ref() != Some(&v)
                        && (c.vin.is_none() || v.via != 0)
                    {
                        // the record read again as it is now: only its VIN and its own name change, so an admin's
                        // change made while this log was read stays
                        let _record = lock(&self.inner.car_record);
                        let Some(mut now) = db.car(car)? else { return Ok(None) };
                        let before = now.profile();
                        if now.name == NEW_CAR_NAME || now.vin.as_ref().is_some_and(|o| now.name == name_from_vin(o)) {
                            now.name = name_from_vin(&v);
                        }
                        now.vin = Some(v);
                        profile_changed = now.profile() != before;
                        db.update_car(now.clone())?;
                        c = now;
                        self.emit(Event::Fleet { car, change: "renamed", name: Some(c.name.clone()) });
                    }
                    let profile = dbc::Profile::from_name(c.profile().dbc_name());
                    let gps = self.gps_layout(car)?;
                    let t = Instant::now();
                    // (the GPS layout of a log decoded here, read by no one before: the live fast path, behind, may
                    // not have read it yet)
                    let mut here = None;
                    let decoded =
                        match ahead.as_mut().and_then(|a| a.decoded_with(c.profile().dbc_name(), gps.as_ref())) {
                            Some(d) => {
                                self.inner.counters.read_ahead.fetch_add(1, Ordering::Relaxed);
                                d
                            }
                            None => {
                                here = Some(gps);
                                timeline::read_log_with(&bytes, &side, profile, self.inner.opts.sample, gps)
                            }
                        };
                    self.inner.counters.read_us.fetch_add(us(t), Ordering::Relaxed);
                    if let (Some(gps), Ok(r)) = (here, &decoded) {
                        // (it merges what was read here rather than decode the log again)
                        self.live_keep_lane_read(car, name, c.profile().dbc_name(), gps, r)?;
                    }
                    match decoded {
                        Ok(r) if other_vin(&c, r.vin.as_ref()) => {
                            tracing::warn!(
                                "car {car}: log {name} names another car's VIN than the car's; it is left out"
                            );
                            let (a, b) = side_span(&side, start);
                            if b.saturating_add(crate::live_can::OTHER_CAR_MS) > now_ms() {
                                self.live_can_other_car(car);
                            }
                            Outcome::Hole { from_ms: a, to_ms: b, reason: "other_vin".into() }
                        }
                        Ok(r) => {
                            internal_gps = Some(r.internal_gps);
                            firmware = Some((r.firmware.clone(), r.facts.closed == timeline::Closed::Quiet));
                            let (from, to) = match (r.samples.first(), r.samples.last()) {
                                (Some(a), Some(b)) => (Some(a.t_ms), Some(b.t_ms + 1000)),
                                _ => (None, None),
                            };
                            if let (Some(a), Some(b)) = (from, to) {
                                let (a, b) = old_samples.map_or((a, b), |(x, y)| (a.min(x), b.max(y)));
                                let mine = Mine { key, status, dropped: r.facts.dropped, samples: &r.samples };
                                let t = Instant::now();
                                self.write_samples(car, &c, name, a, b, Some(mine))?;
                                self.inner.counters.samples_us.fetch_add(us(t), Ordering::Relaxed);
                                wrote_samples = true;
                            }
                            let n = u32::try_from(r.samples.len()).unwrap_or(u32::MAX);
                            let t = Instant::now();
                            self.note_now_from_log(car, &self.guarded(car, &r.samples, Input::Smo)?)?;
                            self.inner.counters.now_us.fetch_add(us(t), Ordering::Relaxed);
                            if !c.inputs.contains(Input::Smo) {
                                let _record = lock(&self.inner.car_record);
                                if let Some(mut now) = db.car(car)? {
                                    now.inputs.insert(Input::Smo);
                                    db.update_car(now.clone())?;
                                    c = now;
                                }
                            }
                            Outcome::Decoded { facts: r.facts, samples_from_ms: from, samples_to_ms: to, samples: n }
                        }
                        Err(e) => {
                            Outcome::Hole { from_ms: start, to_ms: start + 60_000, reason: format!("unreadable: {e}") }
                        }
                    }
                }
            }
        } else {
            let side: serde_json::Value =
                read(&format!("{name}.json"))?.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let (a, b) = side_span(&side, start);
            Outcome::Hole { from_ms: a, to_ms: b, reason: "failed_check".into() }
        };
        // a log whose data was used before and is not now: its samples go, and the other logs' that share its
        // seconds come back
        if let Some((a, b)) = old_samples
            && !wrote_samples
        {
            self.write_samples(car, &c, name, a, b, None)?;
        }
        let decoded = matches!(outcome, Outcome::Decoded { .. });
        let entry = LogEntry {
            key: key.to_string(),
            outcome,
            profile: c.profile().dbc_name().to_string(),
            rules: records::rules(),
            usable,
            status: status.to_string(),
            reason: record.reason.clone(),
            done_ms: now_ms(),
            internal_gps,
        };
        let kind = entry.hole_kind();
        let mut span = entry.span();
        if let Some(o) = &old {
            let (a, b) = o.span();
            span = (span.0.min(a), span.1.max(b));
        }
        // noted dirty before anything of the window changes, cleared once it is rebuilt
        let mut dirty = records::dirty(db, car)?;
        dirty.push(span);
        records::put_dirty(db, car, &dirty)?;
        // (a row made while this log waited, whose start it may move, keeps no id in the window rebuilt for it,
        // [`crate::lane::IdsGivingWay`])
        self.ids_log_worked(car, name, Some(span))?;
        let d = records::day_of(start);
        records::edit_day(db, car, d, |rec| {
            rec.logs.insert(name.to_string(), entry);
        })?;
        self.fw_note_log(car, name, firmware.as_ref().map(|(f, q)| (f, *q)))?;
        let mut meta = records::meta(db, car)?;
        meta.days.insert(d);
        meta.first_ms = Some(meta.first_ms.map_or(span.0, |f| f.min(span.0)));
        meta.newest_ms = Some(meta.newest_ms.map_or(span.1, |n| n.max(span.1)));
        if let Some(o) = &old {
            meta.uncount(o);
        }
        // the first log of a history (a new car's, or one cleared whole) names the decoding it is made with
        if meta.decoded == 0 && meta.holes == 0 {
            meta.version = Some(crate::full::derived_version());
        }
        meta.count(kind);
        let counter = if decoded { &self.inner.counters.decoded } else { &self.inner.counters.left_out };
        counter.fetch_add(1, Ordering::Relaxed);
        let took = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.inner.counters.decode_ms.fetch_add(took, Ordering::Relaxed);
        meta.last_done_ms = Some(now_ms());
        meta.last_took_ms = Some(took);
        meta.note_arrived(record.arrived_ms);
        records::put_meta(db, car, &meta)?;

        if rebuild {
            // (a window longer than a slice keeps its note: the car's lane builds it in slices, live work let in
            // between them, never in this one hold that nothing stops)
            if self.rebuild_span_if_short(car, &mut meta, span.0, span.1)?.1 {
                let mut dirty = records::dirty(db, car)?;
                if let Some(i) = dirty.iter().position(|&s| s == span) {
                    dirty.remove(i);
                }
                records::put_dirty(db, car, &dirty)?;
            } else {
                tracing::info!("car {car}: a long window of a log worked on again left to its lane's slices");
                self.lane_dirty_soon(car);
            }
            self.ids_settle(car)?;
        }
        if profile_changed && meta.decoded > 1 {
            // logs decoded before the VIN was seen used another DBC set
            self.send(Work::Reconcile { car: Some(car) });
        }
        Ok((!rebuild).then_some(span))
    }

    /// Writes the CAN samples of `[a, b)` after the log `me` was decoded (`mine`, its samples) or is no longer used
    /// (`None`). Each second has one source: of the decoded logs covering it, the best ranked ([`rank`]), so two keys
    /// recording at once never interleave, and a log taken out gives its seconds back to the others' samples. Only
    /// when another key's log shares the span (or a log goes) are the other logs decoded again; logs of one key meet
    /// at most on the second they share.
    pub(crate) fn write_samples(
        &self,
        car: CarId,
        c: &Car,
        me: &str,
        a: u64,
        b: u64,
        mine: Option<Mine<'_>>,
    ) -> Result<()> {
        if a >= b {
            return Ok(());
        }
        let db = &self.inner.db;
        let meta = records::meta(db, car)?;
        // a log's samples can start a little before its span (frames queued before it opened)
        let near = records::entries_between(db, car, &meta, a.saturating_sub(10 * 60_000), b.saturating_add(60_000))?;
        let others: Vec<(String, LogEntry, (u64, u64))> = near
            .into_iter()
            .filter(|(n, _)| n != me)
            .filter_map(|(n, e)| match &e.outcome {
                Outcome::Decoded { samples_from_ms: Some(x), samples_to_ms: Some(y), .. } if *y > a && *x < b => {
                    let s = (*x, *y);
                    Some((n, e, s))
                }
                _ => None,
            })
            .collect();
        if let Some(m) = &mine
            && others.iter().all(|(_, e, _)| e.key == m.key)
        {
            // (most logs: written as they are, never copied first)
            if others.is_empty() {
                self.write_smo_points(car, a, b, m.samples)?;
            } else {
                self.write_smo_points(car, a, b, &merge_points(self.smo_points(car, a, b)?, m.samples))?;
            }
            return Ok(());
        }
        let mut cands: Vec<(Rank, (u64, u64), Vec<Sample>)> = Vec::new();
        if let Some(m) = &mine
            && let (Some(x), Some(y)) = (m.samples.first(), m.samples.last())
        {
            let start = records::name_start_ms(me).unwrap_or(x.t_ms);
            cands.push((rank(c, m.key, m.status, m.dropped, start), (x.t_ms, y.t_ms + 1000), m.samples.to_vec()));
        }
        for (n, e, span) in &others {
            let Outcome::Decoded { facts, .. } = &e.outcome else { continue };
            let Some(samples) = self.decode_samples(c, n)? else { continue };
            let start = records::name_start_ms(n).unwrap_or(span.0);
            cands.push((rank(c, &e.key, &e.status, facts.dropped, start), *span, samples));
        }
        // worst first: each better log takes its whole span over
        cands.sort_by(|x, y| y.0.cmp(&x.0));
        let mut by: std::collections::BTreeMap<u64, Sample> = std::collections::BTreeMap::new();
        for (_, (x, y), samples) in cands {
            let (x, y) = (x.max(a), y.min(b));
            if x < y {
                let drop: Vec<u64> = by.range(x..y).map(|(t, _)| *t).collect();
                for t in drop {
                    by.remove(&t);
                }
            }
            for p in samples.into_iter().filter(|p| p.t_ms >= a && p.t_ms < b) {
                by.insert(p.t_ms, p);
            }
        }
        let points: Vec<Sample> = by.into_values().collect();
        self.write_smo_points(car, a, b, &points)?;
        Ok(())
    }

    /// A stored log's samples, decoded again with the car's DBC set (`None` when it is gone or can't be read).
    fn decode_samples(&self, c: &Car, name: &str) -> Result<Option<Vec<Sample>>> {
        let read = |n: &str| self.inner.store.read_here(n).map_err(|e| Error::Store(e.to_string()));
        let Some(bytes) = read(name)? else { return Ok(None) };
        let side: serde_json::Value =
            read(&format!("{name}.json"))?.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let profile = dbc::Profile::from_name(c.profile().dbc_name());
        let gps = self.gps_layout(c.id)?;
        Ok(timeline::read_log_with(&bytes, &side, profile, self.inner.opts.sample, gps).ok().map(|r| r.samples))
    }

    /// [`Engine::decode_samples`] as the car's series gives them back once written (what it does not keep of a sample
    /// left out), to compare with what is stored. `None` also where the log's stored file does not read.
    pub(crate) fn samples_as_stored(&self, c: &Car, name: &str) -> Option<Vec<Sample>> {
        let samples = self.decode_samples(c, name).ok().flatten()?;
        db::segment::decode(&db::segment::encode(&samples)).ok()
    }

    /// The car's newest values, from an input's samples. Each value keeps when it was recorded
    /// ([`records::now_at`]) and which input sent it ([`records::now_from`]); of two inputs the newer value wins, but
    /// for the fast values (speed, power, gear, position) the value of the input higher in the car's `source_order`
    /// (by default SMO's over the API's) beats the lower one's for a minute (the API's time lags). The charge's kind and power (and its phases, current limit and its source, and the time to full) go once
    /// the newest values say the car is not charging, or it drives.
    ///
    /// Nothing of the car's store is read or written under the car's Now lock: long work may hold the store (a build
    /// writing or reading the car's days), and the car's live Now waits for that lock ([`Engine::note_now_live`]). The
    /// one read of it a merge may need, the newest fix an API input stored (SMO's position against an API's), is made
    /// with the lock let go, and the merge made again from the start with it.
    pub(crate) fn note_now_from(&self, car: CarId, samples: &[Sample], input: Input) -> Result<()> {
        self.note_now_with(car, samples, input, false).map(drop)
    }

    /// [`Self::note_now_from`] for a log's newest values (the car's lane, or a worker, working on it): once its merge
    /// stored the car's Now (not only into a rebuild's day holding it, which a stop drops unwritten) and the log is
    /// newer than every value SMO's logs put in the Now before (SMO's newest; not the Now's own second, which an API
    /// input's newer values move on past each log), the car's sending thread sends it at once
    /// ([`Engine::live_send_ask`]), as the live fast path's merge does. Not only after the log's window is rebuilt: a
    /// rebuild of the car running holds that send back to one a [`crate::Options::rebuild_now_gap_ms`], and a log the
    /// fast path did not read (its queue full, the log left to the pipeline) would reach the page seconds after its
    /// Now was stored. A log no newer than SMO's newest in the Now (a backlog's older than a log merged already, or
    /// one the fast path merged and sent already) that still filled a value in leaves that to its window's send, held
    /// back as ever while a rebuild runs: a log the fast path sent is not sent twice. Nobody listening (a full
    /// rebuild's shadow): nothing to send.
    pub(crate) fn note_now_from_log(&self, car: CarId, samples: &[Sample]) -> Result<()> {
        let merged = self.note_now_with(car, samples, Input::Smo, false)?;
        if merged.changed && merged.newest && self.inner.events.receiver_count() > 0 {
            self.inner.live.note_sent_by_log();
            self.live_send_ask(car);
        }
        Ok(())
    }

    /// [`Self::note_now_from`] for the live fast path ([`crate::live`]): straight into the stored Now, with when and
    /// from where each value came written at once, even while a rebuild's day holds them. While a day holds the
    /// car's Now, the live values go on from that one and into it too ([`Engine::now_kept`]). The API's newest fix is
    /// read waiting only a moment for long work that holds the car's store ([`Engine::live_try_read`]); past it the
    /// newest an API sent as known here stands in for it (else the Now's own position where an API sent it); with
    /// none known, the merge leaves the position as it is (neither SMO's put nor an API's), and the next data or the
    /// pipeline's pass put it.
    pub(crate) fn note_now_live(&self, car: CarId, samples: &[Sample], input: Input) -> Result<()> {
        self.note_now_with(car, samples, input, true).map(drop)
    }

    /// The merge into the car's Now: what it did ([`NowMerged`]). Of samples dated ahead of the server's clock, by the
    /// rule of [`by_the_clock`].
    fn note_now_with(&self, car: CarId, samples: &[Sample], input: Input, live: bool) -> Result<NowMerged> {
        let samples = by_the_clock(samples, input, crate::now_ms());
        let samples: &[Sample] = &samples;
        if samples.is_empty() {
            return Ok(NowMerged::NOTHING);
        }
        // (an API's fix merged: the newest known, should a merge not be able to read the store's)
        if input != Input::Smo {
            self.inner.live.note_api_fix(car, live_gps::newest_fix_in(samples, input), false);
        }
        let mut fix = ApiFix::Unread;
        loop {
            {
                let l = self.now_lock(car);
                let waited = Instant::now();
                // (a live merge waiting for the Now lock: the car's lane, which takes it under the car's lock, begins
                // no run meanwhile, [`crate::live::Live::wait_not_busy`])
                let waiting = live.then(|| self.inner.live.waiting_on_car(car));
                let _now = lock(&l);
                drop(waiting);
                if live {
                    self.inner.live.note_spent(Spend::LockWait, waited);
                }
                if let Some(stored) = self.note_now_locked(car, samples, input, live, &fix)? {
                    return Ok(stored);
                }
            }
            // (the merge asked for the API's newest fix: read with the Now lock let go, once)
            let mark = self.inner.live.api_fix_mark(car);
            let read = if live {
                self.live_try_read(car, || live_gps::newest_api_fix(self, car))?
            } else {
                Some(live_gps::newest_api_fix(self, car)?)
            };
            fix = match read {
                Some(f) => {
                    // (what the store gives now replaces what was known: stored fixes may have moved since)
                    self.inner.live.api_fix_read(car, f.clone(), mark);
                    ApiFix::Read(Box::new(f))
                }
                None => ApiFix::Busy,
            };
        }
    }

    /// The merge into the car's Now, under its Now lock: `None` (nothing written) when it needs the API's newest fix
    /// and `fix` has not read it yet, else what it did ([`Self::note_now_with`]).
    fn note_now_locked(
        &self,
        car: CarId,
        samples: &[Sample],
        input: Input,
        live: bool,
        fix: &ApiFix,
    ) -> Result<Option<NowMerged>> {
        let Some(last) = samples.last() else { return Ok(Some(NowMerged::NOTHING)) };
        let db = &self.inner.db;
        let kept = self.now_kept(car)?;
        let mut from = records::now_from(db, car)?;
        if input == Input::Smo
            && from.is_empty()
            && let Some(kept) = kept.as_ref().filter(|n| n.at_ms > last.t_ms)
        {
            // SMO alone, and an older log than what is kept
            return self.note_older_tire_batteries(car, kept, samples, live).map(Some);
        }
        // each value from the newest second that has it, starting from what was kept
        let mut merged = kept.as_ref().map(|n| n.sample.clone()).unwrap_or_default();
        let mut at = if kept.is_some() { records::now_at(db, car)? } else { Default::default() };
        if kept.is_none() {
            from.clear();
        }
        // (the times and inputs of the Now this merge replaces, for a read that does not wait for its write)
        let before = NowRead { now: None, at: at.clone(), from: from.clone() };
        // (the newest second SMO's logs put a value of the Now in, before this merge: the values no API input sent
        // ([`overlay`] notes only theirs); with none noted and SMO alone, the Now's own second. Not the Now's: an API
        // input (TeslaMate local stamping each value with its own now, the Tesla API polled every half minute) moves
        // that on past each SMO log as it comes, which would never be newer)
        let smo_newest = at
            .iter()
            .filter(|(f, _)| !from.contains_key(*f))
            .map(|(_, &t)| t)
            .max()
            .or_else(|| kept.as_ref().filter(|_| from.is_empty()).map(|n| n.at_ms));
        // (the API's newest fix not read, long work holding the car's store: the newest one an API sent as known here
        // ([`crate::live::Live::api_fix`]), else the Now's own position where an API sent it, as after a restart with
        // the car's API history stored before: SMO's position judged against it, the Now's map never left frozen for
        // the hold)
        let busy = matches!(fix, ApiFix::Busy);
        let known;
        let fix = match fix {
            ApiFix::Busy => match self.inner.live.api_fix(car).or_else(|| now_api_fix(&merged, &at, &from)) {
                Some(f) => {
                    known = ApiFix::Read(Box::new(Some(f)));
                    &known
                }
                None => fix,
            },
            _ => fix,
        };
        // SMO's fixes out of step with an API's (a rebuild's word, else its newest fix against the APIs' newest): an
        // API's position, never SMO's. `None`: not known, no API fix known (the API's newest not read, long work holding
        // the car's store, [`ApiFix::Busy`]): SMO's position is left out and none put in its place, the Now keeps the
        // one it has
        let verdict = records::smo_gps(db, car)?;
        let smo_out = if verdict.is_some() {
            Some(live_gps::smo_out(verdict, None, None))
        } else {
            let smo_fix = if input == Input::Smo {
                samples.iter().rev().find_map(live_gps::fix_of)
            } else if from.contains_key("lat") {
                None
            } else {
                let t = at.get("lat").copied().unwrap_or(merged.t_ms);
                live_gps::fix_of(&Sample { t_ms: t, ..merged.clone() })
            };
            let api = if input == Input::Smo { None } else { live_gps::newest_fix_in(samples, input) };
            let api = match (smo_fix, api) {
                (None, _) => Some(None),
                (Some(_), Some(a)) => Some(Some(a)),
                (Some(_), None) => match fix {
                    ApiFix::Unread => return Ok(None),
                    ApiFix::Read(f) => Some((**f).clone()),
                    ApiFix::Busy => None,
                },
            };
            api.map(|api| live_gps::smo_out(None, smo_fix, api.as_ref().and_then(|a| live_gps::fix_of(&a.0))))
        };
        if smo_out == Some(true) && !from.contains_key("lat") && merged.lat.is_some() {
            match fix {
                ApiFix::Unread => return Ok(None),
                ApiFix::Read(api) => live_gps::put_api_position(&mut merged, &mut at, &mut from, (**api).as_ref()),
                // (never `put_api_position` with no fix: that would take the Now's position away)
                ApiFix::Busy => {}
            }
        }
        if busy {
            self.inner.live.note_fix_skipped();
        }
        let order = self.source_order(car);
        for s in samples {
            if smo_out != Some(false) && input == Input::Smo {
                overlay(&mut merged, &live_gps::without_position(s), &mut at, &mut from, input, &order);
            } else {
                overlay(&mut merged, s, &mut at, &mut from, input, &order);
            }
        }
        let ota_on = at.get(OTA_ON) != before.at.get(OTA_ON);
        // (when the car was last read by these samples: a broker's kept copies say nothing of that)
        let read_ms = samples.iter().rev().find(|s| !s.is_kept_copy()).map(|s| s.t_ms);
        let at_ms = kept.as_ref().map_or(last.t_ms, |n| n.at_ms.max(read_ms.unwrap_or(0)));
        // (an old log come late, or kept copies alone, leave the car's state as it is: a car asleep since stays so)
        let state = kept.as_ref().filter(|k| read_ms.is_none_or(|t| t < k.at_ms)).and_then(|k| k.state);
        // (these samples are newer than all SMO's logs put in the Now before: SMO's newest)
        let newest = smo_newest.is_none_or(|t| t < last.t_ms);
        merged.t_ms = at_ms;
        // driving by the gear; by the speed only with no gear known and no charge going on (a car in P, or plugged in
        // and charging, that shows a km/h or two stands still). A P or a charge older than the speed by more than
        // [`STILL_HOLDS_MS`] doesn't hold a car clearly moving (over [`MOVING_KMH`]) still; a km/h or two (another
        // input's whole mph, or its last speed carried with a new time) never overrules it.
        let moving = merged.speed_kmh.is_some_and(|v| v.abs() > MOVING_KMH);
        let older = |f: &str| match (at.get(f), at.get("speed_kmh")) {
            (Some(&t), Some(&v)) => moving && t.saturating_add(STILL_HOLDS_MS) < v,
            _ => false,
        };
        // and the other way: a D, R or N older than the speed by more than [`STILL_HOLDS_MS`] doesn't keep a car whose
        // speed says it is not clearly moving driving (SMO's last log said D and SMO went quiet, the API inputs send
        // no gear, only their 0 km/h, and nothing ever says P): the car is in P
        let stale = |f: &str| match (at.get(f), at.get("speed_kmh")) {
            (Some(&t), Some(&v)) => !moving && t.saturating_add(STILL_HOLDS_MS) < v,
            _ => false,
        };
        // (the car stands: it is in P, not with no gear known, where a speed of a km/h or two, TeslaFi's whole mph with
        // a blank shift or TeslaMate's last speed carried, would read as driving on every reader of the Now; that holds
        // too for the gear a speed clearly moving cleared below, kept as none with its time: a gear never known has no
        // time and never runs out)
        let gear_ran_out = merged.gear != Some(model::Gear::P) && stale("gear");
        let gear = if gear_ran_out {
            Some(model::Gear::P)
        } else {
            merged.gear.filter(|g| *g != model::Gear::P || !older("gear"))
        };
        let charging = merged.charging.filter(|_| !older("charging"));
        let driving = crate::live::drives(gear, merged.speed_kmh, charging);
        if gear_ran_out {
            // (stored as the P a speed overruled is gone: with the speed's input and the time [`STILL_HOLDS_MS`]
            // before it, so a late D from before then can't take its place, and a speed clearly moving drops it at
            // once)
            merged.gear = Some(model::Gear::P);
            overruled("gear", "speed_kmh", STILL_HOLDS_MS, &mut at, &mut from);
        }
        // a P or a charge the speed overruled goes from the stored sample too, so every reader of the Now
        // ([`model::Now::drives`]) sees the car driving, not one in P or charging with no power; it keeps the input of
        // the speed that overruled it and the time [`STILL_HOLDS_MS`] before it, so an older value (a log come out of
        // order) can't take its place and stick ([`newer`] takes any value of a field with no time), while one from
        // inside that window takes and holds the car still as it would have in time order
        if driving {
            if gear.is_none() && merged.gear.is_some() {
                merged.gear = None;
                overruled("gear", "speed_kmh", STILL_HOLDS_MS, &mut at, &mut from);
            }
            if charging.is_none() && merged.charging == Some(true) {
                merged.charging = None;
                overruled("charging", "speed_kmh", STILL_HOLDS_MS, &mut at, &mut from);
            } else if merged.charging == Some(true) && gear.is_some_and(|g| g != model::Gear::P) {
                // (driving with a charge said: in D, R or N) a car in gear cannot charge, whichever was said last: the
                // gear that won often keeps an older time than the charge (SMO's gear wins over an API's for a
                // minute with its log's time, while TeslaMate stamps every value with its own now), and a charge
                // left beside it would read as driving and charging at once (MQTT, the charges list, the Now page)
                merged.charging = None;
                overruled("charging", "gear", 0, &mut at, &mut from);
            }
        }
        // the newest word on charging: a value that old charge left must not look current
        let not_charging = driving || merged.charging == Some(false);
        if not_charging {
            for f in CHARGE_FIELDS {
                clear(&mut merged, f);
                at.remove(*f);
                from.remove(*f);
            }
        }
        stands_in_park(&mut merged, &mut at, &mut from);
        // what the Now does, as every reader sees it: driving, else charging by the stored charge (after all clears);
        // its stored gear and charge are what a second that says none has
        let (now_gear, now_charging) = (merged.gear, merged.charging);
        let now_doing = if driving {
            Some(crate::live::Doing::Driving)
        } else if merged.charging == Some(true) {
            Some(crate::live::Doing::Charging)
        } else {
            None
        };
        let place = match (merged.lat, merged.lon) {
            (Some(lat), Some(lon)) => self.places().place_at(lat, lon).map(|p| p.id),
            _ => None,
        };
        let now = Now {
            range_estimated_km: None,
            healthy: None,
            since_ms: None,
            trim: None,
            off_can: Box::default(),
            software: None,
            car,
            at_ms,
            state: state.or(Some(model::State::Online)),
            driving,
            sample: merged,
            place,
        };
        let newer = kept.as_ref().is_none_or(|k| k.at_ms <= now.at_ms);
        let _writing = self.inner.live.now_writing_over(car, NowRead { now: kept, ..before });
        // (each record of the Now's times written only when it changed: [`records::put_now_at`])
        let times_moved;
        if live {
            // (the fast path holds no lock of the car's: never only into a hold of its records, which a rebuild that
            // stops drops unwritten)
            let t = Instant::now();
            let put = records::put_now_times_through(db, car, &at, &from)?;
            times_moved = put.written;
            self.inner.live.note_spent(Spend::NowTimes, t);
            self.inner.live.note_waited(Spend::ThroughWait, put.waited);
            if newer {
                self.now_held_follows(&now);
            }
        } else {
            let at_moved = records::put_now_at(db, car, &at)?;
            times_moved = records::put_now_from(db, car, &from)? || at_moved;
            // a full rebuild's day of logs: held, written with the day's records (as `set_now`, the newer one kept)
            let mine = self.holds_for(car);
            if let Some(h) = lock(&self.inner.now_held).as_mut().filter(|_| mine) {
                if newer {
                    h.insert(car, now);
                }
                return Ok(Some(NowMerged::NOTHING));
            }
        }
        let at_ms = now.at_ms;
        let t = Instant::now();
        // (the very Now stored already: nothing written to the fleet's journal, [`Db::set_now`])
        let now_moved = db.set_now(now)?;
        if ota_on {
            // (of a late log it may be all that changed: the list of cars reads the car again for it)
            crate::query::now::listed_forget(self, car);
        }
        if live {
            self.inner.live.note_spent(Spend::SetNow, t);
        }
        // the drive or charge going on, for the Now until the history has it
        if read_ms.is_some() {
            self.inner.live.note_activity(car, input, samples, at_ms, now_gear, now_charging, now_doing);
        }
        Ok(Some(NowMerged { changed: now_moved || times_moved, newest }))
    }

    /// What an SMO log older than the car's Now still gives it: the tyre sensors' batteries, which are sent mostly
    /// while driving, so the newest logs often have none (a car parked since its last drive, after a full rebuild
    /// that reads them for the first time). Nothing else of the Now changes, its time neither, but for when the car
    /// last said that an update installs ([`note_ota_on`]). Under the Now lock.
    fn note_older_tire_batteries(&self, car: CarId, kept: &Now, samples: &[Sample], live: bool) -> Result<NowMerged> {
        let db = &self.inner.db;
        let (mut now, mut at, mut from) = (kept.clone(), records::now_at(db, car)?, Default::default());
        let order = self.source_order(car);
        let (mut filled, mut ota_on) = (false, false);
        for s in samples {
            filled |= overlay_tire_batteries(&mut now.sample, s, &mut at, &mut from, Input::Smo, &order);
            ota_on |= note_ota_on(s, &mut at, Input::Smo);
        }
        if !filled && !ota_on {
            return Ok(NowMerged::NOTHING);
        }
        let _writing = self.now_writing(car)?;
        if live {
            records::put_now_times_through(db, car, &at, &from)?;
            self.now_held_follows(&now);
        } else {
            records::put_now_at(db, car, &at)?;
            let mine = self.holds_for(car);
            if let Some(h) = lock(&self.inner.now_held).as_mut().filter(|_| mine) {
                h.insert(car, now);
                return Ok(NowMerged::NOTHING);
            }
        }
        db.set_now(now)?;
        if ota_on {
            crate::query::now::listed_forget(self, car);
        }
        Ok(NowMerged { changed: true, newest: false })
    }

    /// The car's Now as a full rebuild's history (`sdb`) works it out from its logs, put in the history in use unless
    /// a newer one came meanwhile (an input's): the one kept was worked out with the old decoding (a position of
    /// another layout). With the times the new history noted for its values, and which input sent each: the ones of
    /// the Now it replaces are of other values, and a value with no time would look as new as the Now. A newer kept
    /// Now stays with its own times; only the tyre sensors' batteries the rebuild read later than it has them are put
    /// in it (the car may send none until its next drive). Under the Now lock, where the fast path writes a Now with
    /// its times.
    pub(crate) fn adopt_rebuilt_now(&self, car: CarId, sdb: &db::Db) -> Result<()> {
        let db = &self.inner.db;
        let Some(now) = sdb.entry(car)?.and_then(|e| e.summary.now) else { return Ok(()) };
        let l = self.now_lock(car);
        let _now = lock(&l);
        let rebuilt_at = records::now_at(sdb, car)?;
        let Some(mut kept) = db.entry(car)?.and_then(|e| e.summary.now).filter(|k| k.at_ms > now.at_ms) else {
            let rebuilt_from = records::now_from(sdb, car)?;
            let _writing = self.now_writing(car)?;
            records::put_now_at(db, car, &rebuilt_at)?;
            records::put_now_from(db, car, &rebuilt_from)?;
            db.set_now(now)?;
            return Ok(());
        };
        let mut at = records::now_at(db, car)?;
        let mut filled = false;
        for (i, v) in now.sample.extra.tire_battery_v.iter().enumerate().filter(|(_, v)| v.is_some()) {
            let field = model::tire_battery_field(i);
            if let Some(&t) = rebuilt_at.get(field).filter(|t| at.get(field).is_none_or(|k| k < t)) {
                kept.sample.extra.tire_battery_v[i] = *v;
                at.insert(field.into(), t);
                filled = true;
            }
        }
        if filled {
            let _writing = self.now_writing(car)?;
            records::put_now_at(db, car, &at)?;
            db.set_now(kept)?;
        }
        Ok(())
    }

    /// Holds the cars' Now worked out from logs in memory (`on`) until [`Engine::now_write_held`] writes them;
    /// `false`: no longer, and what was not written is not (as a kill would leave it).
    /// Whether the samples, Now and firmware notes of `car` are held while holds are on ([`Engine::hold_car`]).
    pub(crate) fn holds_for(&self, car: CarId) -> bool {
        lock(&self.inner.held_car).is_none_or(|c| c == car)
    }

    /// The holds that are turned on next ([`Engine::smo_hold`], [`Engine::now_hold`], [`Engine::fw_hold`]) hold
    /// only this car's (`Some`), or every car's (`None`, a full rebuild's shadow, which has no other writer).
    pub(crate) fn hold_car(&self, car: Option<CarId>) {
        *lock(&self.inner.held_car) = car;
    }

    /// The car's Now the next values are merged into: the one a rebuild's day holds for it ([`Engine::now_hold`]),
    /// else the stored one. One line of Nows, whoever writes them: when and from where each value came
    /// ([`records::now_at`], held with the day's records) is noted for the values of the newest Now written, and a
    /// Now merged from another one would pair its values with the times of others (a charge the live path saw
    /// start, its times then dropped by a day's older log merged into a held Now that still had the car not
    /// charging, so the charge's figures showed as an hour old).
    pub(crate) fn now_kept(&self, car: CarId) -> Result<Option<Now>> {
        if let Some(n) = lock(&self.inner.now_held).as_ref().and_then(|h| h.get(&car).cloned()) {
            return Ok(Some(n));
        }
        Ok(self.inner.db.entry(car)?.and_then(|e| e.summary.now))
    }

    /// A Now written straight to the store (the live path's) while a rebuild's day holds the car's Now: held too,
    /// so the day's next logs go on from it ([`Engine::now_kept`]).
    pub(crate) fn now_held_follows(&self, now: &Now) {
        let mine = self.holds_for(now.car);
        if let Some(h) = lock(&self.inner.now_held).as_mut().filter(|_| mine) {
            h.insert(now.car, now.clone());
        }
    }

    /// Puts the usable battery % of a Now stored by an older version right, with nothing decoded or rebuilt: one that
    /// does not go with its battery % is taken out ([`usable_paired`]), and where the battery % is the Tesla API's, the
    /// usable % of the same reading, which older versions kept only beside the samples, is put in. A car that sleeps
    /// for days shows it at once, on every page. Whether the Now changed.
    pub(crate) fn now_usable_put_right(&self, car: CarId) -> Result<bool> {
        let db = &self.inner.db;
        let l = self.now_lock(car);
        let _now = lock(&l);
        let Some(mut n) = self.now_kept(car)? else { return Ok(false) };
        let (mut at, mut from) = (records::now_at(db, car)?, records::now_from(db, car)?);
        let was = n.sample.extra.usable_soc;
        usable_paired(&mut n.sample, &mut at, &mut from);
        if n.sample.extra.usable_soc.is_none()
            && n.sample.car_soc().is_some()
            && from.get("soc") == Some(&Input::TeslaApi)
            && let Some(&soc_at) = at.get("soc")
        {
            let api = records::api_meta(db, car, Input::TeslaApi)?.meta;
            // (the same reading: a sample's time is its reading's, cut to the second)
            if api.usable_battery_level.is_some() && api.at_ms / 1000 == soc_at / 1000 {
                n.sample.extra.usable_soc = api.usable_battery_level;
                at.insert(USABLE_SOC.to_string(), soc_at);
                from.insert(USABLE_SOC.to_string(), Input::TeslaApi);
                usable_paired(&mut n.sample, &mut at, &mut from);
            }
        }
        if n.sample.extra.usable_soc == was {
            return Ok(false);
        }
        let _writing = self.now_writing(car)?;
        records::put_now_times_through(db, car, &at, &from)?;
        self.now_held_follows(&n);
        self.now_written(car);
        db.set_now(n)?;
        Ok(true)
    }

    /// Takes the values the Tesla API sent at the seconds `out` out of the car's Now, and puts the newest ones of its
    /// other stored samples in their place (each a value newer than what is there, as ever): a car asleep since shows
    /// them at once. The car's store is read before its Now lock is taken. Whether the Now changed.
    pub(crate) fn now_without(&self, car: CarId, out: &crate::stream_out::Out) -> Result<bool> {
        let db = &self.inner.db;
        let theirs = |at: &std::collections::BTreeMap<String, u64>,
                      from: &std::collections::BTreeMap<String, Input>| {
            let bad = at.iter().filter(|(f, t)| from.get(*f) == Some(&Input::TeslaApi) && out.has(**t));
            bad.map(|(f, _)| f.clone()).collect::<Vec<String>>()
        };
        let Some(n) = self.now_kept(car)? else { return Ok(false) };
        if theirs(&records::now_at(db, car)?, &records::now_from(db, car)?).is_empty() {
            return Ok(false);
        }
        let from_ms = n.at_ms.saturating_sub(NOW_AGAIN_MS);
        let good = self.input_points(car, Input::TeslaApi, from_ms, n.at_ms.saturating_add(1000))?;
        let order = self.source_order(car);
        let l = self.now_lock(car);
        let _now = lock(&l);
        let Some(mut n) = self.now_kept(car)? else { return Ok(false) };
        let (mut at, mut from) = (records::now_at(db, car)?, records::now_from(db, car)?);
        let fields = theirs(&at, &from);
        if fields.is_empty() {
            return Ok(false);
        }
        for f in &fields {
            clear_record_value(&mut n.sample, f);
            at.remove(f);
            from.remove(f);
        }
        for s in &good {
            overlay(&mut n.sample, s, &mut at, &mut from, Input::TeslaApi, &order);
        }
        stands_in_park(&mut n.sample, &mut at, &mut from);
        n.driving = crate::live::drives(n.sample.gear, n.sample.speed_kmh, n.sample.charging);
        let places = self.places();
        n.place = n.sample.lat.zip(n.sample.lon).and_then(|(a, o)| places.place_at(a, o)).map(|p| p.id);
        let _writing = self.now_writing(car)?;
        records::put_now_times_through(db, car, &at, &from)?;
        self.now_held_follows(&n);
        self.now_written(car);
        db.set_now(n)?;
        Ok(true)
    }

    /// Puts right what an older server stored wrong in the car's Now: one dated ahead of the server's clock
    /// ([`Engine::now_back_to_the_clock`]), and a car asleep whose Now says online since an old log of it came late:
    /// the state is the newest span's again where that reaches the Now, as a build of the timeline puts it.
    pub(crate) fn mend_now(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        let kept = || Ok::<_, Error>(db.entry(car)?.and_then(|e| e.summary.now));
        let Some(n) = kept()? else { return Ok(()) };
        if n.at_ms > now_ms().saturating_add(AHEAD_MS) {
            return self.now_back_to_the_clock(car);
        }
        let from = n.at_ms.saturating_sub(1);
        let Some(last) = all_rows::<StateRow>(db, car, from, u64::MAX, Some(Source::Live))?.pop() else {
            return Ok(());
        };
        let l = self.now_lock(car);
        let _now = lock(&l);
        if let Some(mut n) = kept()?
            && last.span.end_ms >= n.at_ms
            && n.state != Some(last.span.state)
        {
            n.state = Some(last.span.state);
            self.now_written(car);
            db.set_now(n)?;
        }
        Ok(())
    }

    /// Takes a car's Now dated ahead of the server's clock back to its newest data that is not: the values dated ahead
    /// stay, as old as can be, and the seconds stored in the hour before now go over them. Until then no true value
    /// was new enough for it, and no log either.
    fn now_back_to_the_clock(&self, car: CarId) -> Result<()> {
        let db = &self.inner.db;
        let now = now_ms();
        let limit = now.saturating_add(AHEAD_MS);
        let order = self.source_order(car);
        let mut read = Vec::new();
        for input in order.iter() {
            let points = self.input_points(car, input, now.saturating_sub(NOW_AGAIN_MS), now.saturating_add(1000))?;
            read.push((input, points));
        }
        let l = self.now_lock(car);
        let _now = lock(&l);
        let Some(mut n) = db.entry(car)?.and_then(|e| e.summary.now).filter(|n| n.at_ms > limit) else {
            return Ok(());
        };
        let (mut at, mut from) = (records::now_at(db, car)?, records::now_from(db, car)?);
        let newest = read.iter().filter_map(|(_, p)| p.last()).map(|s| s.t_ms);
        let at_ms = newest.chain(at.values().copied().filter(|&t| t <= limit)).max().unwrap_or(now);
        for t in at.values_mut().filter(|t| **t > limit) {
            *t = at_ms.saturating_sub(NOW_AGAIN_MS);
        }
        let extra = &mut n.sample.extra;
        if extra.bricks.as_deref().and_then(model::PackBricks::newest_ms).is_some_and(|t| t > limit) {
            extra.bricks = None;
        }
        if extra.thermal.as_deref().and_then(model::Thermal::newest_ms).is_some_and(|t| t > limit) {
            extra.thermal = None;
        }
        n.sample.t_ms = at_ms;
        for (input, points) in &read {
            for s in points {
                // (the car's place stays the one it has: SMO's fixes are judged against another input's where one goes
                // in, by the next log)
                let s = if *input == Input::Smo { live_gps::without_position(s) } else { s.clone() };
                overlay(&mut n.sample, &s, &mut at, &mut from, *input, &order);
            }
        }
        stands_in_park(&mut n.sample, &mut at, &mut from);
        n.at_ms = at_ms;
        n.driving = crate::live::drives(n.sample.gear, n.sample.speed_kmh, n.sample.charging);
        self.now_written(car);
        let _writing = self.now_writing(car)?;
        // (the times only with the Now they are of)
        if db.set_now(n)? {
            records::put_now_times_through(db, car, &at, &from)?;
            tracing::info!("car {car}: its newest values were dated ahead of the server's clock, now worked out again");
        }
        Ok(())
    }

    pub(crate) fn now_hold(&self, on: bool) {
        *lock(&self.inner.now_held) = on.then(std::collections::BTreeMap::new);
    }

    /// Writes the cars' Now held ([`Engine::now_hold`]), as the last log's would have been, and holds on. Each car's
    /// Now is stored, then taken out of the held ones, under the car's Now lock, so the live path
    /// ([`Engine::note_now_live`], which takes that lock alone) reads either the held Now or the stored one, never the
    /// older stored one while the held one is on its way (its merge written first would win over the held Now, and the
    /// values of the day's newest Now would be lost while their times, held with the day's records, stayed). One that
    /// could not be stored stays held, beside its times, until the hold ends for both.
    pub(crate) fn now_write_held(&self) -> Result<()> {
        let cars: Vec<CarId> = match lock(&self.inner.now_held).as_ref() {
            Some(h) => h.keys().copied().collect(),
            None => return Ok(()),
        };
        for car in cars {
            let l = self.now_lock(car);
            let _now = lock(&l);
            let _writing = self.now_writing(car)?;
            let held = lock(&self.inner.now_held).as_ref().and_then(|h| h.get(&car).cloned());
            if let Some(now) = held {
                self.now_written(car);
                self.inner.db.set_now(now)?;
                // (only once stored: the times held are this Now's, not those of the older one stored before it)
                if let Some(h) = lock(&self.inner.now_held).as_mut() {
                    h.remove(&car);
                }
            }
        }
        Ok(())
    }

    /// Rebuilds the window of `car`'s timeline that data in `[a, b]` changes, reaching over the windows of the logs
    /// noted dirty whose data lies in it as far as it stays short ([`Engine::windows_over`], [`Reach::Hold`]), when it
    /// is no longer than a slice of the noted windows' builds ([`Engine::short_ms`]: a log's minute among the car's
    /// others), never given up then: always built. A longer one (no settled point before it but long ago, as a first
    /// log after days of stored API data with no cut point), or one that a noted span reaching on past its end would
    /// make longer, is not built here: the car's lane builds it in slices from its note ([`Engine::rebuild_noted_by`]),
    /// letting live work in between them, never in one hold that nothing stops, nor alone and cut where that span's
    /// data reaches on. Returns the window, and whether it was built.
    pub(crate) fn rebuild_span_if_short(
        &self,
        car: CarId,
        meta: &mut CarMeta,
        a: u64,
        b: u64,
    ) -> Result<((u64, u64), bool)> {
        let noted = join_spans(records::dirty(&self.inner.db, car)?);
        let short = self.short_ms();
        let over = self.window_over(car, meta, (a, b), &noted, Reach::Hold(short))?;
        let (from, to) = over.window;
        if over.left || is_long(meta, (from, to), short) {
            return Ok(((from, to), false));
        }
        self.build_window(car, meta, from, to, None, None, &|| false)?;
        Ok(((from, to), true))
    }

    /// Rebuilds the windows of `car`'s timeline that data in each of `spans` changes, reaching over the windows of the
    /// logs noted dirty whose data lies in them as far as each stays short, and those that overlap built as one
    /// ([`Engine::windows_over`], [`Reach::Hold`]), as [`Engine::rebuild_span_if_short`] builds one. Returns the
    /// spans of the data of those left unbuilt (longer than a slice, or one a noted span reaching on past its end
    /// would make longer): their logs' notes stay, for the lane's slices.
    pub(crate) fn rebuild_spans(&self, car: CarId, meta: &mut CarMeta, spans: &[Span]) -> Result<Vec<Span>> {
        let noted = join_spans(records::dirty(&self.inner.db, car)?);
        let short = self.short_ms();
        let mut long = Vec::new();
        for over in self.windows_over(car, meta, spans, &noted, Reach::Hold(short))? {
            let (from, to) = over.window;
            if over.left || is_long(meta, (from, to), short) {
                long.push(over.held);
                continue;
            }
            // (never given up: always built)
            self.build_window(car, meta, from, to, None, None, &|| false)?;
        }
        Ok(long)
    }

    /// The most data (ms, [`data_end`]) a window built whole under one hold of the car may hold: a slice of the
    /// noted windows' builds and its guard ([`crate::Options::noted_slice_ms`], [`slice_guard_ms`]); `None` while
    /// the noted windows are built whole (tests).
    fn short_ms(&self) -> Option<u64> {
        let slice = if self.inner.noted_whole.load(Ordering::SeqCst) { 0 } else { self.inner.opts.noted_slice_ms };
        (slice != 0).then(|| slice.saturating_add(slice_guard_ms(&self.inner.opts.params)))
    }

    /// The windows of `car`'s timeline that data in each of `spans` changes ([`Engine::window_of`]), all worked out
    /// from the rows as they are, each reaching over the window of the spans of `noted` (data stored and not yet
    /// built: a log worked on whose window waits) that have data in it as far as `reach` lets it, and those that
    /// overlap joined; in order ([`Over`]).
    ///
    /// A window ends at a row's start (the settled point after the data it was worked out for), though data stored
    /// inside it may reach on into that row (a log of the day before's window, bounded by a charge's start, holding
    /// the late log of that start, both noted): built alone, the row would be cut there in two, and the late log's
    /// window would join the pieces under the new piece's id, so the ids would depend on which logs were rebuilt
    /// together (one hold's, or a failed hold's retry, or the next start's look after a stop). Built as one with the
    /// window of that data, it is never cut.
    ///
    /// The noted spans are taken oldest first, none into a window already longer than the reach's bound; one whose
    /// window would make one longer is passed over, and the next looked at (a span of a key taken from the car ahead of
    /// a late log never keeps the late log out). A window's start is the start of the settled span before its data,
    /// which often begins in the noted data of the day before, so taking all would reach over a whole backlog of noted
    /// days (a key taken from the car, a slice's rest), and a live hold would build all of it in one go: the bound
    /// keeps it a slice ([`Reach::Hold`]), or a few ([`Reach::Slices`], which takes only spans that start in a
    /// window, never reaching back over its settled start). What is passed over stays noted, for its own window.
    /// Under a hold, a window that a noted span with data in it would make too long, the span's own window reaching on
    /// past its end (the row there holding that data), is left whole to [`Engine::rebuild_noted_by`]'s slices
    /// ([`Over::left`]: they take it in, and build it in slices that end only where no row goes on across, letting
    /// live work in between), never built alone and cut there; one whose window reaches only back over its settled
    /// start (the day before's data, a key's day taken from the car that the window holds) is not: no row goes on
    /// across a settled start, and that data's window is built on its own, after it. Only the
    /// noted spans with data in a window are looked at, and those only while it is within the bound, so a backlog of
    /// them costs no more than a short window's worth.
    pub(crate) fn windows_over(
        &self,
        car: CarId,
        meta: &CarMeta,
        spans: &[Span],
        noted: &[Span],
        reach: Reach,
    ) -> Result<Vec<Over>> {
        let mut parts: Vec<Over> = Vec::with_capacity(spans.len());
        for &(a, b) in spans {
            parts.push(Over { window: self.window_of(car, meta, a, b)?, held: (a, b), taken: Vec::new(), left: false });
        }
        parts = join_overs(parts);
        let (bound, hold) = match reach {
            Reach::Hold(short) => (short, true),
            Reach::Slices(most) => (most, false),
        };
        // (a window that takes more: not left to the slices, within the bound)
        let open = |p: &Over| !p.left && !is_long(meta, p.window, bound);
        // (a noted span with data in the window `w`; for the slices, one that starts in it)
        let meets = |(x, y): Span, w: Span| x < w.1 && y >= w.0 && (hold || x >= w.0);
        // (a noted span inside one of `spans` is in its window already)
        let mut left: Vec<Span> =
            noted.iter().copied().filter(|&(x, y)| !spans.iter().any(|&(a, b)| a <= x && y <= b)).collect();
        left.sort_unstable();
        // (the oldest with data in a window that takes more)
        while let Some(i) = left.iter().position(|&s| parts.iter().any(|p| open(p) && meets(s, p.window))) {
            let s = left.remove(i);
            let ws = self.window_of(car, meta, s.0, s.1)?;
            let mut grown = parts.clone();
            grown.push(Over { window: ws, held: s, taken: vec![s], left: false });
            let grown = join_overs(grown);
            if grown.iter().any(|p| p.taken.contains(&s) && is_long(meta, p.window, bound)) {
                // (passed over, the next looked at; under a hold, a window it has data in whose end its own window
                // reaches past is left to the slices)
                if hold {
                    for p in parts.iter_mut().filter(|p| !p.left && meets(s, p.window) && ws.1 > p.window.1) {
                        p.left = true;
                    }
                }
                continue;
            }
            parts = grown;
        }
        Ok(parts)
    }

    /// [`Engine::windows_over`] for one span: one [`Over`], from the first of its windows to the end of the last (one
    /// window: each noted span taken in has data in a window it joins).
    fn window_over(&self, car: CarId, meta: &CarMeta, span: Span, noted: &[Span], reach: Reach) -> Result<Over> {
        let parts = self.windows_over(car, meta, &[span], noted, reach)?;
        let first = Over { window: (u64::MAX, 0), held: span, taken: Vec::new(), left: false };
        Ok(parts.into_iter().fold(first, |mut o, p| {
            o.window = (o.window.0.min(p.window.0), o.window.1.max(p.window.1));
            o.held = (o.held.0.min(p.held.0), o.held.1.max(p.held.1));
            o.taken.extend(p.taken);
            o.left |= p.left;
            o
        }))
    }

    /// The window of `car`'s timeline that data in `[a, b]` changes: from the settled point (or idle cut point)
    /// before it to the one after it ([`timeline::rebuild_window`]), or the car's first and newest data.
    fn window_of(&self, car: CarId, meta: &CarMeta, a: u64, b: u64) -> Result<(u64, u64)> {
        let began = Instant::now();
        let db = &self.inner.db;
        let p = &self.inner.opts.params;
        // First a short stretch around the log (`window_look_ms`): where both bounds are found in it (a cut point
        // or settled span either side) they are the bounds any longer stretch gives, and the two days below would
        // give; else the two days, four times as far each time no bound is found, as always.
        let near = self.inner.opts.window_look_ms;
        let mut found = None;
        if near < 2 * DAY_MS {
            let (lo, hi) = (a.saturating_sub(near), b.saturating_add(near));
            let spans: Vec<StateSpan> =
                all_rows::<StateRow>(db, car, lo, hi, Some(Source::Live))?.into_iter().map(|r| r.span).collect();
            let cuts = records::cuts_between(db, car, meta, lo, hi)?;
            let w = timeline::rebuild_window(&spans, &cuts, a, b, p);
            // (the spans the log falls in or between, which the bounds are looked for from, are the same as in a
            // longer stretch only when the stretch has one that starts at or before the log and one that ends after
            // it: else the nearest are further away)
            let before = spans.iter().any(|s| s.start_ms <= a) && w.from_ms > lo;
            // After the log: a bound found there, or nothing stored at all between the stretch's end and the two
            // days' and no newer data than them (a log at the newest end of a history, as in a full rebuild): then
            // the two days see what the stretch sees after the log, and give its bound or none, and look no further.
            let far = b.saturating_add(2 * DAY_MS);
            let after = (spans.iter().any(|s| s.end_ms > b.max(a)) && w.to_ms.is_some_and(|t| t < hi))
                || before && meta.newest_ms.is_none_or(|n| n <= far) && {
                    let q = db::Query { limit: 1, source: Some(Source::Live), ..db::Query::between(hi, far) };
                    db.list::<StateRow>(car, &q)?.items.is_empty()
                        && records::cuts_between(db, car, meta, hi, far)?.is_empty()
                };
            if before && after {
                self.inner.counters.bounded_near.fetch_add(1, Ordering::Relaxed);
                found = Some((w.from_ms, w.to_ms));
            }
        }
        let mut look = 2 * DAY_MS;
        let (from, to) = match found {
            Some(w) => w,
            None => loop {
                let (lo, hi) = (a.saturating_sub(look), b.saturating_add(look));
                let spans: Vec<StateSpan> =
                    all_rows::<StateRow>(db, car, lo, hi, Some(Source::Live))?.into_iter().map(|r| r.span).collect();
                let cuts = records::cuts_between(db, car, meta, lo, hi)?;
                let w = timeline::rebuild_window(&spans, &cuts, a, b, p);
                let more_before = w.from_ms == 0 && meta.first_ms.is_some_and(|f| f < lo);
                let more_after = w.to_ms.is_none() && meta.newest_ms.is_some_and(|n| n > hi);
                if !(more_before || more_after) || look > 4000 * DAY_MS {
                    break (w.from_ms, w.to_ms);
                }
                look = look.saturating_mul(4);
            },
        };
        let first = meta.first_ms.unwrap_or(a).min(a);
        let from = from.max(first.saturating_sub(1));
        let to = to.unwrap_or_else(|| b.max(meta.newest_ms.unwrap_or(b)).saturating_add(1)).max(from + 1);
        // (counted with the window's own reading, as when they were one step)
        let us = u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.inner.counters.window_parts[0].fetch_add(us, Ordering::Relaxed);
        self.inner.counters.rebuild_ms.fetch_add(us / 1000, Ordering::Relaxed);
        Ok((from, to))
    }

    /// Builds `car`'s timeline over the window `[from, to)` and writes it; returns where what was written ends.
    ///
    /// `slice` (a guard, ms): the window is the first slice of a longer one (see [`Engine::rebuild_noted`]), its end
    /// `to` no settled point, and only what lies before the last settled point (or idle cut point) at least the guard
    /// before `to` is written: where a late log at that moment would start its window ([`timeline::rebuild_window`]
    /// on the rows just built), with no state, drive or charge going on across it ([`slice_end`]). Nothing after it
    /// can change what lies before it, so what is written is what the longer window gives there. `None` (nothing
    /// written) where there is no such point.
    ///
    /// `whole`: the longer window this is a slice of, and its [`timeline::FixPlan`] worked out over all of it
    /// ([`Engine::plan_window`]; its GPS word already noted): the slice's samples are read and fused on their own
    /// with it ([`Engine::fuse_planned`]), and are the window's. Whether an input's fixes are trusted, and which run
    /// of fixes is kept, is decided over the samples fused together, so a slice fused on its own could decide
    /// otherwise than the window built whole. `None`: the window's own, fused here.
    ///
    /// `stop`: asked between its reads and before it writes anything; once it says so the build is given up, nothing
    /// written ([`Built::GivenUp`]). A piece of noted windows ([`Engine::rebuild_noted`]) is given up so for a full
    /// rebuild that wants the car: whatever the piece (a window with no bound before it reaches back to the car's first
    /// data), the full rebuild never waits for more than one of its reads.
    #[allow(clippy::too_many_arguments)]
    fn build_window(
        &self,
        car: CarId,
        meta: &mut CarMeta,
        from: u64,
        to: u64,
        slice: Option<u64>,
        whole: Option<&WindowPlan>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Built> {
        let began = Instant::now();
        let mut mark = began;
        let part = |i: usize, mark: &mut Instant| {
            let now = Instant::now();
            let us = u64::try_from((now - *mark).as_micros()).unwrap_or(u64::MAX);
            self.inner.counters.window_parts[i].fetch_add(us, Ordering::Relaxed);
            *mark = now;
        };
        let db = &self.inner.db;
        let p = &self.inner.opts.params;
        // (tests: a build that takes as long as its days of data, the car held; and the data it held, counted for the
        // hold it is built under: [`Engine::window_data_held_for_tests`])
        let data = data_end(meta, from, to).saturating_sub(from);
        crate::WINDOW_DATA_MS.with(|c| c.set(c.get().saturating_add(data)));
        let pause = self.inner.window_day_pause_ms.load(Ordering::SeqCst);
        if pause > 0 {
            std::thread::sleep(std::time::Duration::from_millis(pause.saturating_mul(data / DAY_MS)));
        }
        let t_entries = Instant::now();
        let entries = records::entries_between(db, car, meta, from, to)?;
        let mut logs = Vec::new();
        let mut holes = Vec::new();
        for (_, e) in &entries {
            match &e.outcome {
                Outcome::Decoded { facts, .. } => logs.push(facts.clone()),
                Outcome::Hole { from_ms, to_ms, .. } => holes.push((*from_ms, *to_ms)),
            }
        }
        let t_nearest = Instant::now();
        let us = |t: Instant| u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.inner.counters.window_parts[6].fetch_add(us(t_entries), Ordering::Relaxed);
        if let Some(f) = records::nearest_decoded(db, car, meta, from, true)? {
            logs.push(f);
        }
        if let Some(f) = records::nearest_decoded(db, car, meta, to, false)? {
            logs.push(f);
        }
        self.inner.counters.window_parts[7].fetch_add(us(t_nearest), Ordering::Relaxed);
        logs.sort_by_key(|f| f.span());
        logs.dedup();
        part(0, &mut mark);
        if stop() {
            return Ok(Built::GivenUp);
        }
        let order = self.source_order(car);
        let fused = match whole {
            // (a slice: its seconds as the window fused whole has them)
            Some(w) => self.fuse_planned(car, from, to, w, stop)?,
            None => self.fuse_window(car, from, to, stop)?,
        };
        let Some(mut fused) = fused else { return Ok(Built::GivenUp) };
        // (the reading and the fusing counted by `fuse_window`)
        mark = Instant::now();
        let seen = records::api_between(db, car, meta, from, to)?;
        part(2, &mut mark);
        let input = timeline::Input {
            car,
            from_ms: from,
            to_ms: to,
            samples: &fused.samples,
            logs: &logs,
            holes: &holes,
            api: &seen,
            marks: &fused.marks,
            order,
        };
        let mut t = timeline::build(&input, p);
        part(3, &mut mark);
        let end = match slice {
            None => to,
            Some(guard) => match slice_end(&t, from, to.saturating_sub(guard), p, |x| stored_across(db, car, x))? {
                Some(end) => {
                    keep_before(&mut t, end);
                    fused.samples.retain(|s| s.t_ms < end);
                    end
                }
                None => {
                    let took = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
                    self.inner.counters.rebuild_ms.fetch_add(took, Ordering::Relaxed);
                    return Ok(Built::NoEnd);
                }
            },
        };
        // (the last moment it can be given up: nothing written yet)
        if stop() {
            return Ok(Built::GivenUp);
        }
        // (a slice of a window fused whole: the window's word was noted with its fusing)
        if whole.is_none() {
            self.note_gps(car, &fused, from, end)?;
        }
        // (a slice's cut point at its very end is its own: the next slice starts there and keeps what is after it)
        let cuts_to = if slice.is_some() { end.saturating_add(1) } else { end };
        self.write_timeline(car, meta, from, end, cuts_to, t)?;
        // (the battery health tests: a failing one never stops the timeline)
        if let Err(e) = self.health_tests_after(car, meta, from, end, &fused.samples) {
            tracing::warn!(car, error = %e, "the battery health tests of a window could not be worked out");
        }
        self.inner.counters.windows.fetch_add(1, Ordering::Relaxed);
        let took = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.inner.counters.rebuild_ms.fetch_add(took, Ordering::Relaxed);
        Ok(Built::Wrote(end))
    }

    /// The live inputs' samples of `car` over `[from, to)` made one in the car's order (each read a margin around the
    /// window as its place asks, so a second inside it fuses as in a longer one), by time; the GPS word on the
    /// inputs' fixes ([`timeline::fuse::gps_cross_check`]) and the runs of fixes kept ([`timeline::drop_bad_fixes`])
    /// are the window's. `None`: given up between its reads as `stop` said ([`Engine::build_window`]).
    fn fuse_window(&self, car: CarId, from: u64, to: u64, stop: &dyn Fn() -> bool) -> Result<Option<timeline::Fused>> {
        let began = Instant::now();
        let fp = &self.inner.opts.fuse;
        let order = self.source_order(car);
        let mut by = Vec::new();
        for (rank, input) in order.iter().enumerate() {
            let m = fp.read_margin_ms(input, rank);
            let (lo, hi) = (from.saturating_sub(m), to.saturating_add(m));
            let points = match input {
                // (the day the log's samples were just written to: from memory when it is kept there)
                Input::Smo => self.smo_settled(car, lo, hi)?,
                Input::TeslaApi | Input::TeslafiApi | Input::TeslamateLocal => self.input_points(car, input, lo, hi)?,
                // in no car's order
                Input::WallConnector => Vec::new(),
            };
            by.push((points, input));
            if stop() {
                return Ok(None);
            }
        }
        let by: Vec<(&[Sample], Input)> = by.iter().map(|(v, i)| (v.as_slice(), *i)).collect();
        self.inner.fuse_read_most.fetch_max(by.iter().map(|(v, _)| v.len() as u64).sum(), Ordering::Relaxed);
        let read = Instant::now();
        self.inner.counters.window_parts[1]
            .fetch_add(u64::try_from((read - began).as_micros()).unwrap_or(u64::MAX), Ordering::Relaxed);
        let mut fused = timeline::fuse_ordered(&by, &order, fp);
        if stop() {
            return Ok(None);
        }
        self.inner.counters.gps_fixes_dropped.fetch_add(fused.fixes_dropped, Ordering::Relaxed);
        fused.samples.retain(|s| s.t_ms >= from && s.t_ms < to);
        fused.marks.retain(|m| m.0 >= from && m.0 < to);
        self.inner.counters.window_parts[2]
            .fetch_add(u64::try_from(read.elapsed().as_micros()).unwrap_or(u64::MAX), Ordering::Relaxed);
        Ok(Some(fused))
    }

    /// The seconds of `[from, to)`, a stretch of the window `w` built in slices, as the window fused whole has them:
    /// the stretch's samples (and a margin around it, [`timeline::stretch_margin_ms`]) read and fused on their own
    /// with the window's [`timeline::FixPlan`]. (The fixes the plan leaves out were counted with it.) `None`: given up
    /// after its reading as `stop` said ([`Engine::build_window`]).
    fn fuse_planned(
        &self,
        car: CarId,
        from: u64,
        to: u64,
        w: &WindowPlan,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<timeline::Fused>> {
        let began = Instant::now();
        let order = self.source_order(car);
        let data = self.read_stretch(car, (w.from, w.to), Some(from), Some(to))?;
        if stop() {
            return Ok(None);
        }
        let by: Vec<(&[Sample], Input)> = data.iter().map(|(v, i)| (v.as_slice(), *i)).collect();
        let read = Instant::now();
        self.inner.counters.window_parts[1]
            .fetch_add(u64::try_from((read - began).as_micros()).unwrap_or(u64::MAX), Ordering::Relaxed);
        let mut fused = timeline::fuse_ordered_planned(&by, &order, &self.inner.opts.fuse, &w.plan);
        fused.samples.retain(|s| s.t_ms >= from && s.t_ms < to);
        fused.marks.retain(|m| m.0 >= from && m.0 < to);
        self.inner.counters.window_parts[2]
            .fetch_add(u64::try_from(read.elapsed().as_micros()).unwrap_or(u64::MAX), Ordering::Relaxed);
        Ok(Some(fused))
    }

    /// The live inputs' samples of the stretch `[from, to)` (`None`: the window's own end) of the window `window`, and
    /// of [`timeline::stretch_margin_ms`] around it, no further than the window itself is read
    /// ([`Engine::fuse_window`]: each input a margin around it as its place asks).
    fn read_stretch(
        &self,
        car: CarId,
        window: (u64, u64),
        from: Option<u64>,
        to: Option<u64>,
    ) -> Result<Vec<(Vec<Sample>, Input)>> {
        let fp = &self.inner.opts.fuse;
        let order = self.source_order(car);
        let m = timeline::stretch_margin_ms(fp, &order);
        let mut out = Vec::new();
        for (rank, input) in order.iter().enumerate() {
            let r = fp.read_margin_ms(input, rank);
            let (lo, hi) = (window.0.saturating_sub(r), window.1.saturating_add(r));
            let lo = from.map_or(lo, |f| lo.max(f.saturating_sub(m)));
            let hi = to.map_or(hi, |e| hi.min(e.saturating_add(m)));
            let points = match input {
                _ if lo >= hi => Vec::new(),
                Input::Smo => self.smo_settled(car, lo, hi)?,
                Input::TeslaApi | Input::TeslafiApi | Input::TeslamateLocal => self.input_points(car, input, lo, hi)?,
                // in no car's order
                Input::WallConnector => Vec::new(),
            };
            out.push((points, input));
        }
        self.inner.fuse_read_most.fetch_max(out.iter().map(|(v, _)| v.len() as u64).sum(), Ordering::Relaxed);
        Ok(out)
    }

    /// The [`timeline::FixPlan`] of `car`'s window `[from, to)`, to be built in slices: worked out a stretch (a slice's
    /// length) at a time, each stretch read under the car's lock and the lock let go between them (what waits for the
    /// car goes first), so neither the car is held nor all of the window's samples are kept for as long as the whole
    /// window takes ([`timeline::plan_fixes`]). The plan the window's samples fused whole give. `None`: `left` says the
    /// work is left to a full rebuild of the car ([`Engine::rebuild_noted_by`]), the plan left. `count`: its fixes left
    /// out are counted (the window's first plan). Returned with the car's source order it was worked out under: which
    /// input's fixes are trusted and which runs are left out follow it, so a plan is for that order alone.
    fn plan_window(
        &self,
        car: CarId,
        from: u64,
        to: u64,
        count: bool,
        left_to_full: &dyn Fn() -> bool,
    ) -> Result<Option<(timeline::FixPlan, model::SourceOrder)>> {
        {
            // (tests: the windows planned, the last few)
            let mut v = lock(&self.inner.window_plans);
            if v.len() >= 64 {
                v.remove(0);
            }
            v.push((car, from, to));
        }
        let step = self.inner.opts.noted_slice_ms.max(1);
        // (cuts only as far as the car's data goes: a window noted to the end of time, as an input's data that came
        // during a full rebuild is, ends at u64::MAX, and a cut a slice apart up to there is ~2e11 of them; the last
        // stretch reads all after the last cut to the window's end, data stored since the meta was read included)
        let last = data_end(&records::meta(&self.inner.db, car)?, from, to);
        let mut cuts = Vec::new();
        let mut at = from.saturating_add(step);
        while at < last {
            cuts.push(at);
            at = at.saturating_add(step);
        }
        let mut stretches = Vec::with_capacity(cuts.len() + 1);
        let mut start = None;
        for &c in &cuts {
            stretches.push((start, Some(c)));
            start = Some(c);
        }
        stretches.push((start, None));
        let order = self.source_order(car);
        let mut left = false;
        let plan = timeline::plan_fixes(&order, &self.inner.opts.fuse, &stretches, |a, b| {
            if left || left_to_full() {
                left = true;
                return Ok(Vec::new());
            }
            let hook = lock(&self.inner.plan_stretch_hook).clone();
            if let Some(h) = hook {
                h(car);
            }
            self.let_live_in(car);
            let l = self.car_lock(car);
            let _held = lock(&l);
            let _by = self.held_by(car, "the reading of its long window's GPS fixes");
            self.read_stretch(car, (from, to), a, b)
        })?;
        if left {
            return Ok(None);
        }
        if count {
            self.inner.counters.gps_fixes_dropped.fetch_add(plan.fixes_dropped, Ordering::Relaxed);
        }
        Ok(Some((plan, order)))
    }

    /// Notes the GPS word of the samples of `[from, to)` fused ([`Engine::fuse_window`]): the car's live position by
    /// the same word on SMO's fixes as its history's, and the inputs whose fixes disagreed.
    fn note_gps(&self, car: CarId, fused: &timeline::Fused, from: u64, to: u64) -> Result<()> {
        let word = timeline::GpsCross {
            disagree: fused.gps_disagree,
            distrusted: fused.gps_distrusted,
            agree: fused.gps_agree,
        };
        self.note_gps_word(car, word, from, to)
    }

    /// [`Engine::note_gps`] of the word itself.
    fn note_gps_word(&self, car: CarId, word: timeline::GpsCross, from: u64, to: u64) -> Result<()> {
        if word.distrusted.contains(Input::Smo) {
            self.note_smo_gps(car, false, to)?;
        } else if word.agree.contains(Input::Smo) {
            self.note_smo_gps(car, true, to)?;
        }
        if !word.disagree.is_empty() {
            let seen =
                crate::GpsDisagreement { disagree: word.disagree, not_used: word.distrusted, from_ms: from, to_ms: to };
            let mut m = crate::lock(&self.inner.gps_cross);
            if m.get(&car).is_none_or(|x| x.to_ms <= to) {
                if word.distrusted.contains(Input::Smo) {
                    tracing::warn!(car, "SMO's GPS disagrees with the other inputs; its fixes are left out there");
                }
                m.insert(car, seen);
            }
        }
        Ok(())
    }

    /// Writes the timeline `t` built over `[from, to)`, and its idle cut points over `(from, cuts_to)`.
    fn write_timeline(
        &self,
        car: CarId,
        meta: &mut CarMeta,
        from: u64,
        to: u64,
        cuts_to: u64,
        mut t: timeline::Timeline,
    ) -> Result<()> {
        let began = Instant::now();
        let db = &self.inner.db;
        let places = self.places();
        // a drive or charge that was already there (seen first by one input, then by the other, or by a late log)
        // keeps its id, so what points at it (purpose, notes, costs) stays with it
        let in_window = |s: u64| s >= from && s < to;
        // (except one made while live logs that may move its start waited, one of which was worked on since and may
        // have moved it, its window not rebuilt before this: the ids come out as one hold over all those logs gives
        // them, [`crate::lane::IdsGivingWay`])
        let giving_way = self.ids_giving_way(car)?;
        let stored_drives: Vec<(u64, u64, u64)> = all_rows::<Drive>(db, car, from, to, Some(Source::Live))?
            .into_iter()
            .filter(|d| in_window(d.start_ms))
            .map(|d| (d.id, d.start_ms, d.end_ms))
            .collect();
        let spans: Vec<(u64, u64)> = t.drives.iter().map(|d| (d.start_ms, d.end_ms)).collect();
        let ids: Vec<u64> = t.drives.iter().map(|d| d.id).collect();
        let drives_carried = crate::lane::carry_unsettled(&stored_drives, &giving_way.drives, &ids, &spans);
        for (d, id) in t.drives.iter_mut().zip(&drives_carried.ids) {
            d.id = *id;
        }
        let stored_charges: Vec<(u64, u64, u64)> = all_rows::<Charge>(db, car, from, to, Some(Source::Live))?
            .into_iter()
            .filter(|c| in_window(c.start_ms))
            .map(|c| (c.id, c.start_ms, c.end_ms))
            .collect();
        let spans: Vec<(u64, u64)> = t.charges.iter().map(|c| (c.start_ms, c.end_ms)).collect();
        let new_ids: Vec<u64> = t.charges.iter().map(|c| c.id).collect();
        let charges_carried = crate::lane::carry_unsettled(&stored_charges, &giving_way.charges, &new_ids, &spans);
        for (c, id) in t.charges.iter_mut().zip(&charges_carried.ids) {
            c.id = *id;
        }
        for (cid, _) in &mut t.charge_points {
            if let Some(i) = new_ids.iter().position(|x| x == cid) {
                *cid = charges_carried.ids[i];
            }
        }
        // (a drive's purpose is kept by the month it starts in, as a charge's cost is below)
        let moved: Vec<(u64, u64, u64)> = t
            .drives
            .iter()
            .filter_map(|d| stored_drives.iter().find(|s| s.0 == d.id).map(|s| (d.id, s.1, d.start_ms)))
            .collect();
        crate::query::logbook::follow_starts(db, car, &moved)?;
        // (the rows made now noted, once written, against the live logs still waiting that may move their start, those
        // taken out no longer: [`crate::lane::WindowRows`])
        let drive_rows = crate::lane::WindowRows {
            charges: false,
            stored: &stored_drives,
            carried: drives_carried,
            now: t.drives.iter().map(|d| (d.id, d.start_ms, d.end_ms)).collect(),
        };
        let charge_rows = crate::lane::WindowRows {
            charges: true,
            stored: &stored_charges,
            carried: charges_carried,
            now: t.charges.iter().map(|c| (c.id, c.start_ms, c.end_ms)).collect(),
        };
        let mut drives: Vec<Drive> = t.drives;
        for d in &mut drives {
            d.start_place = d.start.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
            d.end_place = d.end.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
        }
        let c = db.car(car)?;
        let tz = c.as_ref().map_or_else(|| "UTC".to_string(), |c| self.inner.car_zone(c).0);
        let mut charges: Vec<Charge> = t.charges;
        let mut points: Vec<ChargePoint> = t.charge_points.iter().map(|(_, p)| p.clone()).collect();
        points.sort_by_key(|p| p.t_ms);
        points.dedup_by_key(|p| p.t_ms);
        let newest = meta.newest_ms.unwrap_or(0);
        // the costs the window's charges keep, carried to the charges they became
        let old: Vec<Charge> = all_rows::<Charge>(db, car, from, to, Some(Source::Live))?
            .into_iter()
            .filter(|c| c.start_ms >= from && c.start_ms < to)
            .collect();
        let t_costs = Instant::now();
        crate::costs::carry(self, car, &old, &charges)?;
        // (an ended charge marked as having no cost, at a place that has a price for its day: one carried from
        // before, priced once the rows are stored)
        let mut unpriced: Option<(u64, u64)> = None;
        // (the window's charges as they are now, those after it as stored)
        let starts: Vec<u64> = charges.iter().map(|c| c.start_ms).collect();
        let another = |a: u64, b: u64| -> Result<bool> {
            Ok(starts.iter().any(|s| (a..b).contains(s)) || crate::costs::starts_in(self, car, a.max(to), b)?)
        };
        for ch in &mut charges {
            ch.place = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).map(|p| p.id);
            let curve: Vec<ChargePoint> =
                t.charge_points.iter().filter(|(id, _)| *id == ch.id).map(|(_, p)| p.clone()).collect();
            let ended = newest > ch.end_ms + self.inner.opts.params.charge_gap_ms;
            ch.cost = crate::costs::settle_among(self, car, ch, &curve, &tz, ended, &another)?.map(|c| c.amount);
            if ended
                && ch.cost.is_none()
                && crate::costs::covered(&places, ch, &tz)
                && crate::costs::kept_none(self, car, ch.id)?
            {
                let s = unpriced.get_or_insert((ch.start_ms, ch.start_ms + 1));
                *s = (s.0.min(ch.start_ms), s.1.max(ch.start_ms + 1));
            }
        }
        let us = |t: Instant| u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.inner.counters.window_parts[8].fetch_add(us(t_costs), Ordering::Relaxed);
        let t_replace = Instant::now();
        let states: Vec<StateRow> = t.states.into_iter().map(|span| StateRow { id: span.start_ms, span }).collect();
        db.replace_window::<Drive>(car, from, to, &drives)?;
        db.replace_window::<Charge>(car, from, to, &charges)?;
        db.replace_window::<StateRow>(car, from, to, &states)?;
        db.write_points::<ChargePoint>(car, Source::Live, from, to, &points)?;
        self.ids_written(car, drive_rows, charge_rows)?;
        self.inner.counters.window_parts[9].fetch_add(us(t_replace), Ordering::Relaxed);
        let t_cuts = Instant::now();
        records::replace_cuts(db, car, meta, from, cuts_to, &t.cuts)?;
        self.inner.counters.window_parts[10].fetch_add(us(t_cuts), Ordering::Relaxed);
        let rows_written = Instant::now();
        let rows = u64::try_from((rows_written - began).as_micros()).unwrap_or(u64::MAX);
        self.inner.counters.window_parts[4].fetch_add(rows, Ordering::Relaxed);
        if let Some(last) = states.last() {
            // the car's state now: the last span's (under the Now lock: the fast path merges new values meanwhile)
            let l = self.now_lock(car);
            let _now = lock(&l);
            if let Some(mut e) = db.entry(car)?.and_then(|e| e.summary.now)
                && last.span.end_ms >= e.at_ms
                && e.state != Some(last.span.state)
            {
                e.state = Some(last.span.state);
                self.now_written(car);
                db.set_now(e)?;
            }
        }
        // Since when the car is in its state, kept for the list of cars (which opens no car's store): what the
        // car's Now says, by the same rule. Not the start of the window's last span: that is often a sliver at the
        // end of the newest log, after the newest sample, and a drive or a charge under way began long before it;
        // and a window that ends before the newest data can still move the start of the span the newest rows go on.
        let t_state = Instant::now();
        let now = db.entry(car)?.and_then(|e| e.summary.now);
        if let Ok(s) = crate::query::now::state_now(self, car, now.as_ref()) {
            meta.state_since_ms = s.since_ms;
            meta.state_since_word = Some(s.state.to_string());
        }
        self.inner.counters.window_parts[11].fetch_add(us(t_state), Ordering::Relaxed);
        records::put_meta(db, car, meta)?;
        self.emit(Event::Rows { car, kinds: vec!["drives", "charges", "states", "visits"], from_ms: from, to_ms: to });
        if let Some((a, b)) = unpriced {
            self.place_costs_in(car, a, b);
        }
        self.stayed_soon(car, from, to)?;
        // (worked out only for someone listening: nobody listens to a full rebuild's engine over its shadow, and the
        // view reads the car's last 30 days of drives, imported ones included, for its range estimate; during a
        // rebuild at most once a second, and the rebuild's end sends the last)
        self.send_now(car);
        let rest = u64::try_from(rows_written.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.inner.counters.window_parts[5].fetch_add(rest, Ordering::Relaxed);
        Ok(())
    }

    /// Compares a car's (or every car's) logs with what was recorded and works on what is missing or out of date, in
    /// time order; rebuilds the windows a crash left dirty and carries on with rebuilds under way.
    pub(crate) fn work_reconcile(&self, car: Option<CarId>) -> Result<()> {
        let db = &self.inner.db;
        let cars: Vec<CarId> = match car {
            Some(c) => vec![c],
            None => {
                // first the new logs a stop left in the cars' lanes, and the cars' stored Now, over every car the fleet
                // holds (its ids, at one read: no listing, no car's lock, no rebuild), before anything else of the
                // start: the look at the stored keys below and the listing of the fleet take seconds with many cars,
                // and the look at each car after them seconds a car
                let known = db.car_ids();
                if let Ok(known) = &known {
                    self.lane_hand_fresh(known);
                }
                // (done, or ended: the reading of the stored Nows goes on with the cars it left; set already once the
                // sends of the stored Nows ended, beside the hand-off, and here too when there was no fleet to read)
                self.inner.fresh_sent.store(true, Ordering::SeqCst);
                known?;
                // (tests: the start held here, after its quick hand-off)
                while self.inner.keys_pass_held.load(Ordering::SeqCst) && !self.is_stopping() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                // keys with logs that no car claims yet (a car is made for them, a car already there takes them (a
                // token naming it, the only car of the same VIN), or they wait)
                let mut claimed: Vec<CarId> = Vec::new();
                for key in self.stored_keys()? {
                    if db.car_for_key(&key)?.is_none() {
                        let book = self.inner.judge.book_here(&key);
                        if book.logs.values().any(|r| r.status != ingest::judge::Status::Waiting)
                            && let Some(id) = self.car_of_key(&key)?
                            && !claimed.contains(&id)
                        {
                            claimed.push(id);
                        }
                    }
                }
                let mut out = Vec::new();
                let mut q = db::FleetQuery { search: None, limit: 500, after: None };
                loop {
                    let page = db.fleet(&q)?;
                    out.extend(page.cars.iter().map(|e| e.car.id));
                    match page.next {
                        Some(n) => q.after = Some(n),
                        None => break,
                    }
                }
                // then the same for the cars that took keys no car claimed just now, made for them or already there (a
                // second pass: those alone; a log already waiting in its lane or recorded is not handed again)
                if !claimed.is_empty() {
                    self.lane_hand_fresh(&claimed);
                }
                // (tests: the look at every car held here)
                while self.inner.look_pass_held.load(Ordering::SeqCst) && !self.is_stopping() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                out
            }
        };
        // the usable battery % of Nows an older version stored, or a full rebuild made from readings stored by one:
        // every car's before the looks at their logs, which take seconds a car
        for &c in &cars {
            if self.is_stopping() {
                break;
            }
            match self.now_usable_put_right(c) {
                Ok(true) => self.emit_now(c),
                Ok(false) => {}
                Err(e) => self.failed(&e),
            }
        }
        for c in cars {
            // the server stopping (or its data moved away): the next start goes on
            if self.is_stopping() {
                break;
            }
            // (a panic in one car's look ends that look alone, as an error does)
            let look = std::panic::AssertUnwindSafe(|| self.reconcile_car(c, None));
            let r = std::panic::catch_unwind(look)
                .unwrap_or_else(|_| Err(Error::Other(format!("car {c}: the look at its stored logs panicked"))));
            if let Err(e) = r
                && !self.is_stopping()
            {
                self.failed(&e);
                // (a rebuild of the car it did not get done, its period cleared maybe: tried again a little later)
                self.rebuild_owed_later(c, &e);
            }
        }
        Ok(())
    }

    /// The CAN keys that have a folder in the store.
    fn stored_keys(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let rd = match std::fs::read_dir(self.inner.store.dir()) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for e in rd {
            let e = e?;
            if e.file_type()?.is_dir()
                && let Ok(name) = e.file_name().into_string()
                && self.inner.judge.known(&name)
            {
                out.push(name);
            }
        }
        out.sort();
        Ok(out)
    }

    /// Rebuilds the windows noted dirty for `car` (logs worked on whose windows wait, or a crash between a log's
    /// writing and its rebuild), joined where they meet ([`join_spans`]), and clears the note.
    pub(crate) fn rebuild_dirty(&self, car: CarId) -> Result<()> {
        // (tests: a failure that lasts, as a damaged record would give)
        if self.inner.rebuild_fail.load(Ordering::SeqCst) {
            return Err(Error::Other(format!("a test's lasting failure rebuilding the windows noted for car {car}")));
        }
        self.rebuild_noted(car, Noted::Logs)?;
        self.ids_settle(car)
    }

    /// Rebuilds the windows noted for `car` ([`Noted`]) as a job of the car does ([`NotedBy::Job`]): all of them, or
    /// until a full rebuild of the car is about to switch it.
    pub(crate) fn rebuild_noted(&self, car: CarId, which: Noted) -> Result<()> {
        self.rebuild_noted_by(car, which, NotedBy::Job, &|| false)
    }

    /// Rebuilds the windows noted for `car` ([`Noted`]) a piece at a time, the car's lock taken for each piece and let go
    /// between them (what waits for the car goes first: [`Engine::let_live_in`]; a full rebuild waiting for the car
    /// names the piece that holds it), each piece crossed off the note as it is done. `by` says who builds them and
    /// how far ([`NotedBy`]): a job of the car stops, the rest noted, once a full rebuild of the car is about to switch
    /// it ([`Engine::full_wants_car`]): its switch replaces all this; the car's lane goes on while the full rebuild
    /// runs, and stops after a piece once its hold has lasted [`crate::LOCK_BUDGET`] or other work waits for the car as
    /// live work does, the rest left to its next turn.
    ///
    /// A noted span's window reaches over the windows of the spans noted after it that start in it, as long as it stays
    /// no longer than a few pieces ([`NOTED_REACH_SLICES`], [`Reach::Slices`]), and all are built as one, in slices
    /// when that makes it long, and crossed off together ([`Engine::windows_over`]: a window built alone could end at
    /// a row's start that their data reaches into, and cut it there in two, the ids then depending on which logs were
    /// rebuilt together, or on how long the window they make together is). Its slices end only where no row goes on
    /// across, so the row is never cut. Spans passed over (one that would make it longer still) stay noted, built
    /// after it in turn; no span's window reaches back over the settled start of the one before (each day's window
    /// of a key taken from the car starts in the day before's data), so a backlog of noted days is built a day at a
    /// time, as it was before.
    ///
    /// A noted span's window ([`Engine::window_of`]) of about a day or less is one piece, as it always was. A longer
    /// one (an input's data that came during a full rebuild, noted from then to the end of time; the whole history
    /// after a rebuild of the car cleared it) is built in slices of about a day ([`crate::Options::noted_slice_ms`]),
    /// each ending only at a settled point of what it built (the start of a settled span, or an idle cut point, well
    /// before the slice's end, no drive or charge going on across it: [`slice_end`]), where a log that came after it
    /// would start its window, so nothing after it changes what lies before it; the next slice starts there. Never at
    /// midnight or any other set time: a drive or charge going on across it would be cut and give another history.
    /// The same history as the window built whole, ids included (crates/sentry-mate/src/window_batch.rs). Which
    /// input's fixes are trusted, and which run of fixes is kept, is decided over the whole window, as built whole:
    /// worked out first a stretch at a time, the car let go between them ([`Engine::plan_window`]), then each slice's
    /// samples read and fused on their own with it ([`Engine::fuse_planned`]), the window's last piece as well;
    /// no hold of the car reads or fuses more than a slice's samples. The window is carried from slice to slice while
    /// nothing else wrote the car between them. Its start and end are kept beside the rest of it noted
    /// ([`records::noted_going`]), so the rest is the window's whatever comes between two slices (a live log, a
    /// change of a place or setting, a restart): its plan worked out again over all of it from its start, as built
    /// whole, never over the rest alone. A few times at most per window ([`KEEP_AFTER`]): after that the last plan is
    /// kept for the rest of the window, the car's live data never keeping its window from being built, nor making each
    /// slice read all the rest of it again. Each write of a window's rest noted as going carries a stamp of its own
    /// ([`going_stamp`]); the plan is kept from slice to slice only while the rest noted is the one this call wrote
    /// itself. A window that something else built to its end or cleared (or that is noted again before its rest)
    /// between two slices is done: noted again from the same start, it is another window, planned afresh over the
    /// car's data as it is then, its plans counted anew. One built again from its start by something else is planned
    /// again however often it was planned, its plans counted on; one something else built rows inside of is planned
    /// again a few times more than [`KEEP_AFTER`] at most ([`KEEP_AFTER_BUILT_IN`]), its plans counted on, so builds
    /// that come steadily never have it planned again before each slice.
    ///
    /// A piece is given up in its middle, unwritten and still noted ([`Engine::build_window`]'s stop), once a full
    /// rebuild of the car wants it, as a job of the car stops before a piece: a full rebuild that asks for the car while
    /// a piece is built (a window with no bound before it reaches back to the car's first data, hours of work) has it
    /// within one of the piece's reads, never once the piece is done. Live work that waits for the car meanwhile (a new
    /// log) has it the same way, the piece begun again after it (built to its end once it was given up so
    /// [`NOTED_LIVE_TRIES`] times running).
    ///
    /// The car's lane keeps nothing of its long window from turn to turn but the window's start and end noted beside
    /// its rest: each turn plans the window again over all of it from its start, over the car's data as it is then.
    /// The turn's budget is counted from once the window is planned (the planning lets go of the car between its
    /// stretches, never holding it), so one plan builds several slices a turn, not one.
    pub(crate) fn rebuild_noted_by(
        &self,
        car: CarId,
        which: Noted,
        by: NotedBy,
        give_back: &dyn Fn() -> bool,
    ) -> Result<()> {
        let db = &self.inner.db;
        let (get, put): (SpansGet, SpansPut) = match which {
            Noted::Logs => (records::dirty, records::put_dirty),
            Noted::Api => (records::api_dirty, records::put_api_dirty),
        };
        let api = which == Noted::Api;
        let what = match which {
            Noted::Logs => "the windows its logs left to rebuild",
            Noted::Api => "the stored API data built into the timeline",
        };
        // (tests: each window whole, the history its slices must give)
        let slice = if self.inner.noted_whole.load(Ordering::SeqCst) { 0 } else { self.inner.opts.noted_slice_ms };
        let guard = slice_guard_ms(&self.inner.opts.params);
        // (a window built in slices: where the next one starts, the window's start and end, the note, the noted spans
        // whose data it holds and the car's data as the last slice left them)
        let mut going: Option<(u64, u64, u64, Span, Vec<Span>, db::Version)> = None;
        // (its plan of the GPS fixes, worked out over all of it, its word noted yet or not)
        let mut planned: Option<(WindowPlan, bool)> = None;
        // (the start of the window last planned, and how many plans were worked out for it since this began)
        let mut plans: (u64, u32) = (u64::MAX, 0);
        // (the stamps of the rest of the window planned noted as going by the last slice built here with its plan, its
        // write's and its last build from its start's: `None`, none built since it was planned)
        let mut mine: Option<(u64, u64)> = None;
        // (what the work leaves to a full rebuild of the car: a job all of it once the full rebuild is about to switch
        // the car; the lane none, its logs' windows built in the history in use while the full rebuild runs)
        let full_wants = || match by {
            NotedBy::Job => self.full_wants_car(car),
            NotedBy::Lane => self.full_waits_for_car(car),
        };
        let l = self.car_lock(car);
        // (the lane's turn's budget: from its start, or from its window's last plan; tests may set another, and count
        // the turns)
        let mut began = Instant::now();
        let budget = match self.inner.lane_budget_ms.load(Ordering::SeqCst) {
            0 => crate::LOCK_BUDGET,
            ms => std::time::Duration::from_millis(ms),
        };
        if by == NotedBy::Lane {
            *lock(&self.inner.lane_turns).entry(car).or_insert(0) += 1;
        }
        // (the times running the piece under way was given up for live work: the lane's kept in the lane, each
        // give-up ending its turn)
        let mut live_gave_up = match by {
            NotedBy::Job => 0u32,
            NotedBy::Lane => self.lane_gave_up(car),
        };
        loop {
            if full_wants() {
                return Ok(());
            }
            self.let_live_in(car);
            // (a full rebuild waiting for the car names what holds it, piece by piece; the lane takes it as live work)
            let hold = match by {
                NotedBy::Job => self.car_hold(car, &l, what),
                NotedBy::Lane => self.car_hold_live(car, &l, what),
            };
            // (stored API data noted over many days, a span of each day's data: one window, planned once and built in
            // slices, never a window a day each planned over all the rest of the data)
            let spans = if api { join_spans_whole(get(db, car)?) } else { join_spans(get(db, car)?) };
            let Some(&(a, b)) = spans.first() else {
                // (nothing noted: no window is going on either)
                if !records::noted_going(db, car, api)?.is_empty() {
                    records::put_noted_going(db, car, api, &[])?;
                }
                return Ok(());
            };
            if db.car(car)?.is_none() {
                records::put_noted_going(db, car, api, &[])?;
                return put(db, car, &[]);
            }
            let mut meta = records::meta(db, car)?;
            // (the windows built in slices whose rest is still noted: one no longer noted is done, or gone)
            let kept = records::noted_going(db, car, api)?;
            let mut slices = kept.clone();
            slices.retain(|&(_, _, at, _, _)| spans.iter().any(|&(x, y)| x <= at && at < y));
            // (the window carried on, nothing else having written the car since the last slice or its plan)
            // (`held`: the noted spans whose data the window holds, crossed off once it is built)
            let (carried, start, from, to, held) = match going.take() {
                Some((at, start, to, note, held, seen)) if note == (a, b) && seen == db.version(car) => {
                    (true, start, at, to, held)
                }
                _ => {
                    // (reaching over the windows of the noted spans after it that start in it, built as one, in slices
                    // when that makes it long, as far as a few slices: never cut at a row's start that their data
                    // reaches into, nor grown over a whole backlog of noted days, [`Engine::windows_over`]; the spans
                    // taken in crossed off with it, those passed over left noted)
                    let reach = Reach::Slices(self.short_ms().map(|s| s.saturating_mul(NOTED_REACH_SLICES)));
                    let over = self.window_over(car, &meta, (a, b), &spans[1..], reach)?;
                    let (from, to) = over.window;
                    let mut held = over.taken;
                    held.push((a, b));
                    // (the rest of a window built in slices, anything having written the car since its last slice or
                    // a restart between them: the window's start and end are that window's, as built whole)
                    let (start, to) = window_going(&slices, from, to);
                    // (its next piece from where the rest starts, as when carried on: the window worked out again
                    // from the rows may start before it, at the window's start, and a piece from there ends where the
                    // last one did, the rest never built)
                    (false, start, rest_from(&slices, a, from, to), to, held)
                }
            };
            // (long by the window as a whole, from its start: the last piece of a window carried on, however short,
            // is built with the window's plan as its slices before it were, never fused on its own)
            // (as far as the car's data goes: a window noted to the end of time over little data is not long)
            let long = slice != 0 && data_end(&meta, start, to).saturating_sub(start) > slice.saturating_add(guard);
            // A window built in slices: which input's fixes are trusted and which runs of fixes are kept is decided
            // over all of it, as built whole, worked out first a stretch at a time, the car let go between them
            // (never all of its samples read and fused under the car's lock, nor kept), then each slice read and
            // fused on its own with it. The plan is kept only for the window it was worked out for (from its start),
            // and while that window is carried on unchanged; anything written to the car meanwhile (its new fixes in
            // no run planned, its word not on them; a live log's rows, fused as they should be, would be written over)
            // has it worked out again over all of the window. At most [`KEEP_AFTER`] times per window: after that the
            // last plan is kept for the rest of it, its new seconds fused with it as it is, so the car's live data
            // never keeps its window from being built, nor makes each slice read all the rest of the window again.
            hold.name(&format!("{what}, {} to {}", day_words(from), day_words(to)));
            // (the car's source order changed since the window was planned, an owner's save: which input's fixes the
            // plan trusts and which runs it leaves out follow the order, so the plan is the old order's, never fused
            // with again, however often the window was planned already (its inputs job, building the car's windows
            // again day by day meanwhile, would have its rows written over with it for good); planned again, counted
            // as one more of the window's plans)
            if planned.as_ref().is_some_and(|(w, _)| w.from == start && w.order != self.source_order(car)) {
                planned = None;
                mine = None;
            }
            // (the window planned, a slice of it built here, its rest noted as going no longer the one this wrote,
            // between two slices:
            // - its rest gone (something else built it to its end, or cleared it), or something noted again before its
            //   rest (what was built of it, as a key's samples taken out or a rezone note it): another window that
            //   starts where it did, built again over the car's data as it is now, never fused with the plan of the
            //   one before nor counted in its plans;
            // - built again from its start (by another build of the window, or a piece of another window or note
            //   that holds its start, or put in a new history): the rows from its start written with another plan,
            //   so this one is never fused with again, however often the window was planned; planned again over the
            //   car's data as it is now, counted on as one more of its plans;
            // - something built rows only inside it (a piece of another window or note): new data the plan never
            //   saw, as a write between two slices but where this build may never write again, planned again while
            //   the window has had fewer than [`KEEP_AFTER_BUILT_IN`] plans, counted on, never anew (builds that
            //   come steadily, as the Tesla API's every half minute, would else have the window planned again over
            //   all of it before each slice); after that the last plan is kept as after [`KEEP_AFTER`];
            // a write meanwhile alone, the rest as this left it, is [`KEEP_AFTER`]'s)
            if let Some((stamp, whole)) = mine
                && planned.as_ref().is_some_and(|(w, _)| w.from == start)
            {
                match slices.iter().find(|s| s.0 == start) {
                    Some(&(_, _, at, st, wh)) if a >= at => {
                        if wh != whole || (st != stamp && plans.1 < KEEP_AFTER_BUILT_IN) {
                            planned = None;
                            mine = None;
                        }
                    }
                    _ => {
                        planned = None;
                        plans = (u64::MAX, 0);
                        mine = None;
                    }
                }
            }
            if plans.0 != start {
                plans = (start, 0);
            }
            if long && replan(planned.as_ref().map(|(w, _)| w.from), start, carried, plans.1) {
                going = Some((from, start, to, (a, b), held, db.version(car)));
                drop(hold);
                // (its fixes left out counted once per window, however often it is planned: the lane, which plans it
                // again each turn, only before its first slice is built)
                let count = plans.1 == 0 && (by == NotedBy::Job || !slices.iter().any(|s| s.0 == start));
                let Some((plan, order)) = self.plan_window(car, start, to, count, &full_wants)? else {
                    return Ok(());
                };
                // (no slice built with this plan yet)
                mine = None;
                planned = Some((WindowPlan { from: start, to, plan, order }, false));
                plans.1 = plans.1.saturating_add(1);
                // (the planning held the car only a stretch at a time: the turn's budget is for its slices)
                began = Instant::now();
                continue;
            }
            let whole = match planned.as_mut() {
                Some((w, noted)) if long && w.from == start => {
                    if !*noted {
                        self.note_gps_word(car, w.plan.cross, w.from, w.to)?;
                        *noted = true;
                    }
                    // (read as far as the window as it is now: live data after the plan's end is in it)
                    w.to = w.to.max(to);
                    Some(&*w)
                }
                _ => None,
            };
            // given up, unwritten and the note left as it is, as soon as a full rebuild of the car wants it (its
            // switch replaces all this): a full rebuild never waits for a piece, however long its window. Given up
            // too, unwritten and the note kept, once live work waits for the car (a new log, an input's new data): it
            // goes in, then the piece is begun again. A piece given up so [`NOTED_LIVE_TRIES`] times running is done
            // to its end the next time (a car whose new logs come faster than one of its pieces is built would else
            // never have it done): a log waits for one piece at most once in a while, never for a backlog.
            let live_ok = live_gave_up < NOTED_LIVE_TRIES;
            let live = || self.live_waiting(car) || (by == NotedBy::Lane && self.lane_has_live(car));
            let wants = || full_wants() || (live_ok && live());
            let stop = self.piece_stop(&wants);
            // (where what the piece wrote ends, and how far it read; `None`: given up)
            let built = if !long {
                match self.build_window(car, &mut meta, from, to, None, None, &stop)? {
                    Built::GivenUp => None,
                    _ => Some((to, to)),
                }
            } else {
                // (a slice with no settled point clear of its end: twice as long, at most the rest of the window; one
                // reaching past the car's data is the rest of the window, never doubled on to a window's open end)
                let mut len = slice.saturating_add(guard);
                loop {
                    let e = from.saturating_add(len);
                    if e >= to || e > data_end(&meta, from, to).saturating_add(guard) {
                        break match self.build_window(car, &mut meta, from, to, None, whole, &stop)? {
                            Built::GivenUp => None,
                            _ => Some((to, to)),
                        };
                    }
                    match self.build_window(car, &mut meta, from, e, Some(guard), whole, &stop)? {
                        Built::Wrote(end) => break Some((end, e)),
                        Built::GivenUp => break None,
                        Built::NoEnd => len = len.saturating_mul(2),
                    }
                }
            };
            let Some((end, built_to)) = built else {
                if full_wants() {
                    self.inner.noted_given_up.fetch_add(1, Ordering::SeqCst);
                    tracing::info!("car {car}: {what} given up for its full rebuild, which makes it again");
                    return Ok(());
                }
                // (live work waits: let in, the piece begun again after it, the window carried on as it was; the
                // lane's turn ends, its live logs first)
                live_gave_up += 1;
                self.inner.noted_live_given_up.fetch_add(1, Ordering::SeqCst);
                if by == NotedBy::Lane {
                    self.set_lane_gave_up(car, live_gave_up);
                    return Ok(());
                }
                going = Some((from, start, to, (a, b), held, db.version(car)));
                continue;
            };
            if live_gave_up != 0 {
                live_gave_up = 0;
                if by == NotedBy::Lane {
                    self.set_lane_gave_up(car, 0);
                }
            }
            // (tests: a piece that takes long, the car held; the pieces and what they built over)
            self.inner.noted_spans.fetch_add(1, Ordering::SeqCst);
            if let Some(v) = lock(&self.inner.noted_windows).as_mut() {
                v.push(((from, end, end < to), (from, built_to)));
            }
            let pause = self.inner.noted_pause_ms.load(Ordering::SeqCst);
            if pause > 0 {
                std::thread::sleep(std::time::Duration::from_millis(pause));
            }
            let join: fn(Vec<Span>) -> Vec<Span> = if api { join_spans_whole } else { join_spans };
            // the spans whose data the window holds crossed off, the rest of its window (when a slice ended before its
            // end) noted in their place; the window carried to the next pass only for that rest, never for another
            // span of the note
            let (left, carry) = noted_after_by(get(db, car)?, &held, end, to, join);
            put(db, car, &left)?;
            // (the window's start and end kept beside its rest, so the rest is built as the window's whatever comes
            // before the next slice; what this piece built is done, and so is this window's rest noted before)
            let stamp = going_stamp();
            going_after(&mut slices, start, from, end, to, stamp);
            if slices != kept {
                records::put_noted_going(db, car, api, &slices)?;
            }
            // (the other note's windows built in slices are over the same rows: one this piece built some of is
            // planned again by its build too)
            records::restamp_noted_going(db, car, !api, from, end)?;
            match carry {
                Some(rest) => going = Some((end, start, to, rest, vec![rest], db.version(car))),
                // (the window done: its plan is for it alone, never for another that starts where it did)
                None if end >= to => {
                    planned = None;
                    plans = (u64::MAX, 0);
                }
                None => {}
            }
            // (a slice of the window planned built, its rest left noted as going with this stamp, and the stamp of the
            // window's last build from its start)
            mine = planned
                .as_ref()
                .is_some_and(|(w, _)| long && w.from == start && end < to)
                .then(|| slices.iter().find(|g| g.0 == start).map(|g| (g.3, g.4)))
                .flatten();
            drop(hold);
            let hook = lock(&self.inner.noted_piece_hook).clone();
            if let Some(h) = hook {
                h(car);
            }
            // (tests: stopped here, as by a crash, the rest of the window noted)
            if self.inner.noted_stop_once.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            // (the lane's turn is about a hold's budget, or ends once other work waits for the car as live work
            // does, or the lane's own live logs, which only its thread takes: the rest waits for its next turn, its
            // new logs first; so does a piece built whole past live work, the next never also run past it; and once a
            // live merge or send of the car is under way, which may wait for its store or Now lock: the piece written,
            // none given up for it; or once the lane's run is over the places of a burst of the fast path's, its place
            // given back, `give_back`)
            if by == NotedBy::Lane
                && (!live_ok
                    || began.elapsed() >= budget
                    || self.live_waiting(car)
                    || self.lane_has_live(car)
                    || self.inner.live.is_busy(car)
                    || give_back())
            {
                return Ok(());
            }
        }
    }

    /// `wants` as the stop of a piece of noted windows ([`Engine::build_window`]), with the tests' wait inside the
    /// piece at its first ask ([`crate::Inner::noted_piece_pause_ms`]: a piece that takes that long, the car held,
    /// given up as a real one is once `wants` says so).
    pub(crate) fn piece_stop<'a>(&'a self, wants: &'a dyn Fn() -> bool) -> impl Fn() -> bool + 'a {
        let paused = std::cell::Cell::new(false);
        move || {
            let pause = self.inner.noted_piece_pause_ms.load(Ordering::SeqCst);
            if pause > 0 && !paused.replace(true) {
                let until = Instant::now() + std::time::Duration::from_millis(pause);
                while Instant::now() < until && self.inner.noted_piece_pause_ms.load(Ordering::SeqCst) > 0 && !wants() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            wants()
        }
    }

    /// One car's comparison; `job` counts progress and can stop it.
    pub(crate) fn reconcile_car(&self, car: CarId, job: Option<&crate::jobs::JobState>) -> Result<()> {
        // (a look left to this one while it cleared the car, and this one then failing, or a job's, which leaves out
        // what only a look of no job does: asked for again, never lost)
        let mut owed = false;
        let r = self.look_at_car(car, job, &mut owed);
        if r.is_ok() {
            lock(&self.inner.look_failed).remove(&car);
        }
        // (the older logs a stop left, waiting since the start handed the car's new ones to its lane, wait no more:
        // the look worked on them, as it does on every log with no record, or it failed and asks for another)
        self.start_waits_done(car);
        if owed && (r.is_err() || job.is_some()) {
            self.reconcile(Some(car));
        }
        // (the logs it worked on, or none: the car's build readings brought up to date soon, so the Now, which reads
        // them as kept, has the car's placard, also when the look failed, as the logs already recorded have their
        // placard then; not a full rebuild's, whose engine is its own)
        if job.is_none_or(|j| !j.full) {
            self.build_fresh_soon(car);
        }
        // (whole rebuilds asked for that the server was killed before they began, a repair's too: asked for now the look
        // is over, also when it failed, as the table it met damaged may be the one to mend)
        if job.is_none() {
            let again = self.repair_carry_on(car).and_then(|()| self.preferred_key_followed(car));
            if let Err(x) = again.and_then(|()| self.ask_again(car))
                && !self.is_stopping()
            {
                tracing::warn!("car {car}: a rebuild asked for before the start was not asked for again: {x}");
            }
        }
        r
    }

    /// [`Engine::reconcile_car`]; `owed` set where a look left to this one was owed.
    fn look_at_car(&self, car: CarId, job: Option<&crate::jobs::JobState>, owed: &mut bool) -> Result<()> {
        let _hot = crate::hot::Keep::new(self, car);
        let db = &self.inner.db;
        if db.car(car)?.is_none() {
            return Ok(());
        }
        // (a Now that cannot be put right keeps no look from the car's logs)
        if let Err(e) = self.mend_now(car) {
            tracing::warn!("car {car}: its newest values as an older server stored them: {e}");
        }
        // a car a full rebuild is switching: left to it (the switch asks for this look once it is done, on the new
        // history; done now on the old one it would only keep the switch waiting for the car), all but the logs the
        // history in use has no record of and the windows left to rebuild, which the car's lane takes now: a log
        // shows whatever phase the full rebuild is in ([`Engine::lane_look`])
        // (asked again between its steps: a look begun before the full rebuild came to the car stops at the next)
        let left_to_full = || {
            let yes = job.is_none() && self.full_wants_car(car);
            if yes {
                tracing::info!(
                    "car {car}: its look at the stored logs is left to its full rebuild's switch, its new logs to its lane"
                );
            }
            yes
        };
        if left_to_full() {
            return self.lane_look(car);
        }
        // a rebuild cut off by a restart: its clearing again (it is the same every time), then its logs below
        if records::rebuild_mark(db, car)?.is_some_and(|m| !m.cleared) {
            // (one clearing at a time: a rebuild job that clears the car now, or another look carrying on this one,
            // goes on with the car's logs once it is done; this look leaves the car to it, noted as owed, so the
            // holder asks for it again should it not look at the car afresh itself)
            let gate = self.clear_gate(car);
            let Some(clearing) = self.try_clear_gate(car, &gate) else { return Ok(()) };
            // (as it is now: cleared, or gone, while the gate was another's)
            if let Some(m) = records::rebuild_mark(db, car)?
                && !m.cleared
            {
                // (a part at a time, the car let go between them; a full rebuild that switched the car meanwhile
                // made it all again, and asks for this look again)
                if !self.clear_in_parts(car, m.from_ms, m.to_ms, m.started_ms)? {
                    return Ok(());
                }
                let l = self.car_lock(car);
                let _held = lock(&l);
                let _by = self.held_by(car, "the end of the clearing its rebuild mark asked for");
                // (the mark as it is now: the clearing may have grown its window over a damaged file)
                if let Some(mut now) = records::rebuild_mark(db, car)?
                    && now.started_ms == m.started_ms
                {
                    now.cleared = true;
                    now.cleared_ms = Some(now_ms());
                    records::put_rebuild_mark(db, car, Some(&now))?;
                }
            }
            // (the car is read afresh below, after the gate: a look left to this one is this one)
            *owed = clearing.then_look();
        }
        // windows a crash left between their writing and their rebuild
        if left_to_full() {
            return self.lane_look(car);
        }
        // (the car as it is now, after the clearing, which can take long, the car let go between its parts: a key
        // given to it or a change of its DBC set meanwhile asked for a look that left the car to this one)
        let Some(c) = db.car(car)? else { return Ok(()) };
        {
            let l = self.car_lock(car);
            let _held = lock(&l);
            let _by = self.held_by(car, "the regrouping of its software updates");
            // updates stored before an install's fingerprint changes were one update are found again
            self.fw_regroup(car)?;
        }
        // (the rebuild this look finishes: the one whose clearing was done before the logs are listed below. Another's
        // mark put meanwhile, a rebuild asked for while this look carries an older one on, is not its to take away)
        let finishes = records::rebuild_mark(db, car)?.filter(|m| m.cleared).map(|m| m.started_ms);
        let mut todo: Vec<(u64, String, String, ingest::judge::Record)> = Vec::new();
        for key in &c.vehicle_keys {
            let book = self.inner.judge.book_here(key);
            for (name, r) in book.logs {
                if r.status == ingest::judge::Status::Waiting {
                    continue;
                }
                let Some(start) = records::name_start_ms(&name) else { continue };
                todo.push((start, key.clone(), name, r));
            }
        }
        todo.sort_by(|x, y| (x.0, &x.1, &x.2).cmp(&(y.0, &y.1, &y.2)));
        // only those not recorded the same way (read per day, so this is cheap)
        let mut day_cache: Option<(u32, std::sync::Arc<records::DayRec>)> = None;
        let profile = c.profile().dbc_name();
        // a car whose history waits for a full rebuild (the server's decoding changed): its logs are not decoded
        // again in place for the new rules alone, the full rebuild makes them again beside the old history
        let hold = self.version_held(car);
        let mut wanted = Vec::new();
        // (those read and decoded ahead: the usable ones)
        let mut usable = Vec::new();
        let mut bytes = 0;
        // (a full rebuild carried on after a restart: the logs it decoded before, for its counts)
        let (mut skipped, mut skipped_bytes) = (0u64, 0u64);
        for (start, key, name, r) in todo {
            let d = records::day_of(start);
            if day_cache.as_ref().is_none_or(|(cd, _)| *cd != d) {
                day_cache = Some((d, records::day_shared(db, car, d)?));
            }
            let rec = day_cache.as_ref().map(|(_, r)| r);
            // also a log whose check changed while no one was told (a key distrusted, a log judged again), and one the
            // server had lost that is back
            let fresh = rec
                .and_then(|d| d.logs.get(&name))
                .filter(|e| !self.log_to_redo(&name, e, &r))
                .is_some_and(|e| fresh(e, &r, profile) || (hold && fresh_but_rules(e, &r, profile)));
            if !fresh {
                let len = r.length.unwrap_or(0);
                bytes += len;
                if r.usable() {
                    usable.push(name.clone());
                }
                wanted.push((key, name, len));
            } else {
                skipped += 1;
                skipped_bytes += r.length.unwrap_or(0);
            }
        }
        // (the unsettled rows wait only for logs that still come: those worked on below, a log the last stop left
        // among them, and those waiting for the car's lane, [`crate::lane::IdsGivingWay`])
        let mut coming = self.lane_waiting_names(car);
        coming.extend(wanted.iter().map(|(_, n, _)| n.clone()));
        self.ids_prune(car, &coming)?;
        // (the logs this look will work on wait while it runs: a row made before they are worked on, as in the windows
        // a stop left noted, rebuilt just below, is noted against those that may move its start,
        // [`crate::lane::IdsGivingWay`])
        let _waits = self.look_waits(car, wanted.iter().map(|(_, n, _)| n));
        // keys taken from the car that a crash, a restart or an error stopped part way: carried on, and the windows
        // that notes rebuilt; a failure there asks for another look a little later, as the lane's look does, so a look
        // tried again that fails again asks for the next (the chain of [`Engine::reconcile_later`] goes on while the
        // failure lasts, each wait twice the last, with no full rebuild running too): the keys' drives, charges and
        // positions are never left shown until a restart
        self.finish_dropped_keys(car, false)
            .and_then(|()| self.rebuild_dirty(car))
            .inspect_err(|_| self.reconcile_later(car))?;
        // (with a rebuild left to do, the look went through only once that is done, at its end)
        if !self.rebuild_owed(car) {
            self.look_retry_ok(car);
        }
        // logs judged before their length was kept: their size as stored (a job's bytes then add up to its logs')
        if job.is_some() {
            let unknown: Vec<String> = wanted.iter().filter(|w| w.2 == 0).map(|w| w.1.clone()).collect();
            if !unknown.is_empty() {
                let sizes: std::collections::HashMap<String, u64> = self
                    .inner
                    .store
                    .status_here(&unknown, None)
                    .into_iter()
                    .filter_map(|(n, st)| st.length.map(|l| (n, l)))
                    .collect();
                for w in &mut wanted {
                    if w.2 == 0
                        && let Some(l) = sizes.get(&w.1)
                    {
                        w.2 = *l;
                        bytes += *l;
                    }
                }
            }
        }
        if let Some(j) = job {
            j.add_total(wanted.len() as u64, bytes);
            j.counted(skipped, skipped_bytes);
            // a full rebuild's days before its first log to decode (decoded before a restart, every log of them): final
            // now, counted at once (every day when there is no log to decode); each day after is counted as the
            // decoding passes its end, below
            let first = wanted.first().and_then(|(_, name, _)| records::name_start_ms(name)).map(records::day_of);
            match first {
                Some(d) => j.mark_days_final(self, car, ..d),
                None => j.mark_days_final(self, car, ..),
            }
        }
        // the windows the logs change are rebuilt once per run of logs, not after each log (a window reaches back
        // to the last settled point, and in a rebuild on to the car's newest data: far more than a log)
        //
        // Only where it gives the very timeline that a rebuild after every log gives: nothing of the timeline is
        // stored yet at or after the first of these logs (a first start over a full store, a car rebuilt whole, a
        // period rebuilt: see `in_period`), and the car has no API input. Where logs fill a gap before rows that
        // are there, a drive or charge keeps the id of the piece of it that was there first, and which piece that
        // is depends on the windows rebuilt on the way: there every log's window is rebuilt as before. The same
        // beside an API's samples: a rebuild builds rows from them ahead of the logs, and five made-up days with
        // TeslaFi's API and local TeslaMate gave a drive another id when rebuilt per run
        // (crates/sentry-mate/src/window_batch.rs): in place the car's
        // newest data is the API's, so each window runs on to it. A full rebuild's shadow has no such rows and its
        // newest data is its newest log's: it goes once per day of logs, beside an API too ([`Engine::full_by_day`]).
        let mut batch = self.inner.opts.window_batch.max(1);
        // (the logs from this one on get a window each: a period that cuts a drive or charge, see `in_period`)
        let mut per_log_from = usize::MAX;
        if batch > 1 {
            let first = wanted.first().and_then(|(_, name, _)| records::name_start_ms(name));
            let meta = records::meta(db, car)?;
            let apis = !(meta.api_days.is_empty() && meta.teslafi_days.is_empty() && meta.tmlocal_days.is_empty());
            // A rebuild of a period: its window was cleared, so nothing worked out from logs is stored in it. Where
            // every log wanted lies in it, only what is stored between the first of them and the period's end
            // counts: the rows after it are kept, and the windows that reach them are rebuilt either way.
            //
            // A drive or charge that went on across the period's end lost its row but not its samples after the
            // end, and a window that reaches past the end before the drive's head is decoded builds those as a row
            // of their own, with the id of its first sample; the whole drive rebuilt keeps its start's id only if
            // a row with that id is stored, else the id of the first old row it overlaps (`carry_ids`). So its id
            // depends on which windows were rebuilt before its head: those logs get a window each (`cut_from_ms`
            // of the mark: from an hour before the earliest such start, [`TAIL_MARGIN_MS`]). The logs before
            // carry none of its samples: their windows build the same piece from the samples after the end either
            // way, and at the switch the store is the same, so the logs from there run as one per log does.
            let in_period = records::rebuild_mark(db, car)?.filter(|m| {
                m.cleared
                    && (m.end_clear || m.cut_from_ms.is_some())
                    && (m.from_ms, m.to_ms) != (0, u64::MAX)
                    && wanted
                        .iter()
                        .all(|(_, n, _)| records::name_start_ms(n).is_some_and(|s| s >= m.from_ms && s < m.to_ms))
            });
            let cut_from = in_period.as_ref().and_then(|m| m.cut_from_ms);
            let ahead = match (first, in_period) {
                // A full rebuild carried on after a restart: its shadow started empty of everything worked out
                // from logs, so what is stored there at or after these logs (a state that goes on past the last
                // log done, say) is only what the logs it decoded before gave, all of them older than these. An
                // uninterrupted one stands the same at that point, between two runs of logs, and goes on per run:
                // so does this (crates/sentry-mate/src/window_batch.rs cuts one twice and compares everything).
                (Some(t), _) if job.is_some_and(|j| j.full) && skipped > 0 => {
                    let mut later = false;
                    for d in meta.days.range(records::day_of(t)..) {
                        let rec = records::day_shared(db, car, *d)?;
                        if rec.logs.keys().any(|n| records::name_start_ms(n).is_some_and(|s| s >= t)) {
                            later = true;
                            break;
                        }
                    }
                    later
                }
                // A rebuild of a period (see `in_period`): what starts between the first of its logs and its end.
                // A row that starts before them and goes on into the period (the state, drive or charge its start
                // cut) is kept and rebuilt the same either way.
                (Some(t), Some(m)) => {
                    fn starts<T: db::Item>(db: &db::Db, car: CarId, t: u64, to: u64) -> Result<bool> {
                        // (rows that overlap, at most one of them begun before `t`: two tell)
                        let q = db::Query { limit: 2, source: Some(Source::Live), ..db::Query::between(t, to) };
                        Ok(db.list::<T>(car, &q)?.items.iter().any(|r| r.start_ms() >= t))
                    }
                    starts::<StateRow>(db, car, t, m.to_ms)?
                        || starts::<Drive>(db, car, t, m.to_ms)?
                        || starts::<Charge>(db, car, t, m.to_ms)?
                }
                (Some(t), None) => {
                    let q = db::Query { limit: 1, source: Some(Source::Live), ..db::Query::between(t, u64::MAX) };
                    !(db.list::<StateRow>(car, &q)?.items.is_empty()
                        && db.list::<Drive>(car, &q)?.items.is_empty()
                        && db.list::<Charge>(car, &q)?.items.is_empty())
                }
                (None, _) => true,
            };
            if apis || ahead {
                batch = 1;
            } else if let Some(c) = cut_from {
                // (the switch: from the first log that starts at or after the margin before the cut drive's start)
                let p = &self.inner.opts.params;
                let tail = c.saturating_sub(TAIL_MARGIN_MS.max(p.park_ms).max(p.charge_gap_ms));
                if let Some(i) =
                    wanted.iter().position(|(_, n, _)| records::name_start_ms(n).is_some_and(|s| s >= tail))
                {
                    per_log_from = i;
                }
            }
        }
        // a full rebuild: once per day of logs instead ([`Engine::full_by_day`])
        let first = wanted.first().and_then(|(_, name, _)| records::name_start_ms(name));
        let by_day = self.full_by_day(car, job, first, skipped)?;
        if by_day {
            batch = crate::full::FULL_RUN_LOGS;
        }
        // a full rebuild by day: the samples and records each log changes are held in memory and written once a
        // day, around the day's window ([`records::Hold`], [`Engine::smo_hold`])
        let hold = (by_day && self.inner.opts.full_hold_records).then(|| records::Hold::new(db));
        // (their writing counts as the logs' own work, the stage of the logs' records)
        let write_held = |h: &records::Hold| -> Result<()> {
            let t = Instant::now();
            self.smo_write_held()?;
            // (the samples' part counted as theirs)
            let smo = u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
            self.inner.counters.samples_us.fetch_add(smo, Ordering::Relaxed);
            self.now_write_held()?;
            self.fw_write_held()?;
            h.write()?;
            let took = u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX);
            self.inner.counters.decode_ms.fetch_add(took, Ordering::Relaxed);
            Ok(())
        };
        let written = |rebuild: bool| -> Result<()> {
            if let Some(h) = &hold {
                write_held(h)?;
            }
            if rebuild {
                self.rebuild_dirty(car)?;
                if let Some(h) = &hold {
                    write_held(h)?;
                }
            }
            Ok(())
        };
        if hold.is_some() {
            self.smo_hold(true);
            self.now_hold(true);
            self.fw_hold(true);
        }
        // the logs read and decoded ahead on the other cores, worked on here in order ([`crate::ahead`])
        let threads = self.inner.opts.read_ahead;
        let ended = crate::ahead::Ahead::run(self, car, usable, threads, |ahead| -> Result<bool> {
            let (mut waiting, mut run_day) = (0, None);
            for (i, (key, name, len)) in wanted.into_iter().enumerate() {
                if i == per_log_from {
                    // (the windows of the logs before are rebuilt first, as after every log they would be)
                    self.rebuild_dirty(car)?;
                }
                let each = batch == 1 || i >= per_log_from;
                if job.is_some_and(|j| j.cancelled()) {
                    written(true)?;
                    return Ok(true);
                }
                // a full rebuild whose server is stopping: nothing more is asked of a runtime that is going away
                if job.is_some_and(|j| j.stopping()) {
                    return Err(Error::Other(crate::full::STOPPING.into()));
                }
                // any other run of logs too, a rebuild job's as well (the server stopping, or its data moved away): it
                // writes nothing more, and the next start compares the car's logs with what it recorded and goes on
                // from there (a rebuild job's mark left as it is: its clearing again unless it says cleared, then the
                // logs it did not reach)
                if job.is_none_or(|j| !j.full) && self.is_stopping() {
                    return Err(Error::Other(STOPPING_LOGS.into()));
                }
                // (a full rebuild's run ends where a log of another day starts)
                let day = records::name_start_ms(&name).map(records::day_of);
                if by_day && waiting > 0 && run_day != day {
                    waiting = 0;
                    written(true)?;
                }
                // (a full rebuild's days from the last log's up to this one's are final, their logs in time order all
                // decoded and written: counted now, the days of no log to decode between them too)
                if let (Some(j), Some(from), Some(to)) = (job, run_day, day)
                    && j.full
                    && from < to
                {
                    j.mark_days_final(self, car, from..to);
                }
                run_day = day;
                let read = ahead.and_then(|a| a.take(&name));
                // (a look at the car in place lets in what waits for the car between its logs: a full rebuild's
                // copy or switch, live work; the lock is not fair and it takes it again at once)
                // (the logs decoded so far keep their windows noted: the switch replaces them all)
                if job.is_none() && left_to_full() {
                    written(false)?;
                    return Ok(true);
                }
                // A rebuild job lets them in too: a live log of the car falls after the job's window (its clearing
                // is behind it), or is one the job finds recorded when it gets to it (read per day, `day_cache`), and
                // is passed over then. (On a full rebuild's own engine nothing else waits: this returns at once.)
                self.let_live_in(car);
                let l = self.car_lock(car);
                let held = lock(&l);
                let by = self.held_by(car, "the look at its stored logs (a log decoded again)");
                // (decoded under this hold, its window left noted: rebuilt after it, below; a log the decoder panics
                // on is one that could not be worked on, the logs after it go on)
                let one = std::panic::AssertUnwindSafe(|| {
                    if read.is_none() {
                        self.decode_panic_point(&name);
                    }
                    self.log_read(car, &key, &name, false, false, read)
                });
                let r = std::panic::catch_unwind(one).unwrap_or_else(|_| Err(crate::ahead::panicked_on(&name)));
                drop(by);
                drop(held);
                if let Err(e) = r {
                    if let Some(j) = job {
                        j.log_failed(&name, &e);
                    }
                    self.failed(&e);
                }
                // A log's own window ([`Engine::rebuild_noted`]): given up unwritten for live work that waits for
                // the car, which goes in first. In a rebuild of the car with API data the first such window runs on
                // to the newest of it (months, the rows after it cleared): a new log never waits for it whole.
                if each {
                    self.rebuild_dirty(car)?;
                }
                waiting += 1;
                if !each && waiting >= batch {
                    waiting = 0;
                    if by_day {
                        written(true)?;
                    } else {
                        self.rebuild_dirty(car)?;
                    }
                }
                if let Some(j) = job {
                    j.step(self, Some(car), len);
                    if j.crash_now() {
                        return Err(Error::Other(crate::full::CRASHED.into()));
                    }
                }
            }
            written(false)?;
            // (a full rebuild's last day and those after it: every log decoded; never on a cancel or a stop above,
            // the day under way is not final then)
            if let (Some(j), Some(from)) = (job, run_day)
                && j.full
            {
                j.mark_days_final(self, car, from..);
            }
            Ok(false)
        });
        if hold.is_some() {
            self.smo_hold(false);
            self.now_hold(false);
            self.fw_hold(false);
        }
        drop(hold);
        let ended = ended?;
        if ended {
            return Ok(());
        }
        self.rebuild_dirty(car)?;
        // Tesla API data stored and not built yet (a restart, or a rebuild of the car)
        if left_to_full() {
            return Ok(());
        }
        self.rebuild_noted(car, Noted::Api)?;
        if job.is_none_or(|j| !j.cancelled()) {
            // (never once the engine is stopping: a mark a rebuild job stopped before its start put meanwhile is the
            // next start's to do, [`Engine::rebuild_left_for_next_start`])
            if job.is_none_or(|j| !j.full) {
                self.stop_point()?;
            }
            // (not a mark a rebuild job has put since and clears now, its gate held: it is that job's)
            let gate = self.clear_gate(car);
            let free = self.try_clear_gate(car, &gate);
            let mut rebuilt = None;
            if free.is_some() {
                // (only the one it finished: with another's gone, the rows that one has still to make would keep new
                // ids, and a restart would not know of it)
                rebuilt = records::rebuild_mark(db, car)?.filter(|m| finishes == Some(m.started_ms));
                if rebuilt.is_some() {
                    self.give_ids_back(car)?;
                    records::put_rebuild_mark(db, car, None)?;
                }
            }
            drop(free);
            // (a rebuild a restart cut off, finished by this look: a repair of the drives table it makes the rows of is
            // done with it. A job does so itself)
            if job.is_none()
                && let Some(m) = rebuilt.as_ref().filter(|m| m.cleared)
            {
                self.repair_after_rebuild(car, m.cleared_ms.unwrap_or(m.started_ms), m.from_ms, m.to_ms)?;
            }
            // (what is kept under an id no row has is left alone while a rebuild may still make that row: looked at
            // now that it is done)
            if rebuilt.is_some() {
                self.place_costs_in(car, 0, u64::MAX);
                self.stream_check_after_rebuild(car)?;
            }
        }
        // a narrow rebuild asked for and not done (a restart came before its job, or its job was cancelled)
        if job.is_none() {
            // (not while a full rebuild will make the car again: it decodes every log with the car's layout and
            // order of now, and the redo in place would decode them all once more, one at a time, under the car's
            // lock, before the rebuild could copy or switch the car; the note stays on the history in use, done
            // should the rebuild end without switching it)
            if self.full_will_make(car) {
                if records::redo(db, car, records::Redo::Positions)?.is_some()
                    || records::redo(db, car, records::Redo::Inputs)?.is_some()
                {
                    tracing::info!(
                        "car {car}: its noted rebuild of positions or inputs is left to the full rebuild under way"
                    );
                }
                return Ok(());
            }
            // (not while a job that does them is pending or runs: a full rebuild's switch starts one and asks for
            // this look at the car too, and both would decode every log with the Screenmate's GPS)
            if !self.positions_job_live(car) {
                self.redo_positions(car, None)?;
            }
            self.redo_inputs(car, None)?;
        }
        self.look_retry_ok(car);
        Ok(())
    }

    /// Gives the drives and charges a rebuild in place made again the ids they had before it cleared them
    /// ([`records::ClearedRows`]), as a full rebuild's switch does, so what points at them stays with them: a
    /// typed cost or purpose, a cost kept (by the month the row starts in now). Once the rebuild is done, all of the
    /// car's noted windows built and its mark still there: which piece of a row was made first, and so which id it had
    /// meanwhile, depends on the windows built on the way. A stop in between does it again at the next look.
    fn give_ids_back(&self, car: CarId) -> Result<()> {
        fn made_again<T: db::Item>(
            db: &db::Db,
            car: CarId,
            noted: &records::ClearedRows,
            of: &[records::RowSpan],
        ) -> Result<Vec<(T, records::RowSpan)>> {
            let (Some(a), Some(b)) = (of.iter().map(|r| r.1).min(), of.iter().map(|r| r.2).max()) else {
                return Ok(Vec::new());
            };
            let (a, b) = (a.saturating_sub(DAY_MS), b.saturating_add(DAY_MS));
            let rows = all_rows::<T>(db, car, a, b, Some(Source::Live))?;
            let spans: Vec<records::RowSpan> = rows.iter().map(|r| (r.id(), r.start_ms(), r.end_ms())).collect();
            let was: std::collections::HashMap<u64, records::RowSpan> =
                noted.made_again(of, &spans).into_iter().collect();
            Ok(rows.into_iter().filter_map(|r| was.get(&r.id()).copied().map(|w| (r, w))).collect())
        }
        /// The rows that start where the rows `now` do, in one write (those between them as they are).
        fn put_back<T: db::Item>(db: &db::Db, car: CarId, now: Vec<T>) -> Result<Option<(u64, u64)>> {
            let (Some(a), Some(b)) = (now.iter().map(T::start_ms).min(), now.iter().map(T::start_ms).max()) else {
                return Ok(None);
            };
            let b = b.saturating_add(1);
            let starts: std::collections::HashSet<u64> = now.iter().map(T::start_ms).collect();
            let mut rows = all_rows::<T>(db, car, a, b, Some(Source::Live))?;
            rows.retain(|r| r.start_ms() >= a && r.start_ms() < b && !starts.contains(&r.start_ms()));
            let end = now.iter().map(T::end_ms).max().unwrap_or(b).max(b);
            rows.extend(now);
            db.replace_window::<T>(car, a, b, &rows)?;
            Ok(Some((a, end)))
        }
        let db = &self.inner.db;
        if records::cleared_rows(db, car)?.is_none() {
            return Ok(());
        }
        self.let_live_in(car);
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "its rebuild giving the drives and charges made again their ids");
        // (as it is under the lock: a full rebuild that switched the car meanwhile took it away)
        let Some(noted) = records::cleared_rows(db, car)? else { return Ok(()) };
        let mut drives = Vec::new();
        for (mut d, was) in made_again::<Drive>(db, car, &noted, &noted.drives)? {
            crate::query::logbook::take_over(db, car, (was.0, was.1), d.id, d.start_ms)?;
            d.id = was.0;
            drives.push(d);
        }
        let mut charges = Vec::new();
        for (mut c, was) in made_again::<Charge>(db, car, &noted, &noted.charges)? {
            let made = c.id;
            c.id = was.0;
            crate::costs::take_back(self, car, was, made, &c)?;
            charges.push(c);
        }
        let again = charges.clone();
        for (a, b) in [put_back(db, car, drives)?, put_back(db, car, charges)?].into_iter().flatten() {
            self.emit(Event::Rows { car, kinds: vec!["drives", "charges"], from_ms: a, to_ms: b });
        }
        // (a cost kept of a charge that has grown since, or a rate typed per kWh, follows the charge, as when its
        // window is built)
        let tz = db.car(car)?.map_or_else(|| "UTC".to_string(), |c| self.car_zone(&c).0);
        for mut c in again {
            let curve = crate::costs::curve_of(self, car, &c)?;
            let ended = crate::costs::ended(self, car, &c)?;
            let cost = crate::costs::settle(self, car, &c, &curve, &tz, ended)?.map(|k| k.amount);
            if cost != c.cost {
                c.cost = cost;
                db.upsert(car, std::slice::from_ref(&c))?;
                self.emit(Event::Rows { car, kinds: vec!["charges"], from_ms: c.start_ms, to_ms: c.end_ms + 1 });
            }
        }
        records::put_cleared_rows(db, car, None)
    }

    /// Notes the drives and charges a rebuild in place is about to take out of `[from_ms, to_ms)`
    /// ([`records::ClearedRows`]). A clearing with no rebuild's mark (a full rebuild's copy) notes none: its switch
    /// keeps the ids of the history in use.
    fn note_cleared(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<()> {
        fn rows<T: db::Item>(db: &db::Db, car: CarId, from: u64, to: u64) -> Result<Vec<records::RowSpan>> {
            let mut rows = all_rows::<T>(db, car, from, to, Some(Source::Live))?;
            rows.retain(|r| r.start_ms() >= from && r.start_ms() < to);
            Ok(rows.iter().map(|r| (r.id(), r.start_ms(), r.end_ms())).collect())
        }
        let db = &self.inner.db;
        let Some(mark) = records::rebuild_mark(db, car)? else { return Ok(()) };
        let (drives, charges) = (rows::<Drive>(db, car, from_ms, to_ms)?, rows::<Charge>(db, car, from_ms, to_ms)?);
        if drives.is_empty() && charges.is_empty() {
            return Ok(());
        }
        let mut noted = records::cleared_rows(db, car)?.unwrap_or_default();
        noted.add((mark.from_ms, mark.to_ms), drives, charges);
        records::put_cleared_rows(db, car, Some(&noted))
    }

    /// Takes out everything worked out from CAN logs for `[from_ms, to_ms)`, and the records of the logs that start in
    /// it, so they are worked on again. Imported rows stay.
    pub(crate) fn clear_window(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<()> {
        let (from_ms, to_ms) = self.clear_part(car, from_ms, to_ms)?;
        self.clear_done(car, from_ms, to_ms)
    }

    /// [`Engine::clear_window`] a part at a time, oldest first, the car's lock taken for each part (about a week of
    /// the car's data) and let go between them (what waits for the car goes first: [`Engine::let_live_in`]): the
    /// clearing of a car's whole history (a rebuild of the car) held its live data for as long as every day of it
    /// took. The same as one clearing: each part takes out what starts in it; what follows the clearing of all of it
    /// ([`Engine::clear_done`]) is done once, after the last part. The rebuild's mark says not cleared yet meanwhile,
    /// so a restart clears it all again (the same every time); a log that came meanwhile, in a part not cleared yet,
    /// is cleared with it and worked on again with the rest; one in a part cleared before that goes on into the next
    /// part loses its record with that part ([`Engine::unrecord_across`]), as its samples there go.
    ///
    /// The caller holds the car's clearing gate ([`Engine::clear_gate`]) throughout: a look at the car meanwhile
    /// leaves the clearing to it. `started_ms`: the rebuild's mark's; where the mark is gone or another before a
    /// part (a full rebuild switched the car meanwhile: its history is all made again), nothing more is cleared, and
    /// `false` is returned.
    pub(crate) fn clear_in_parts(&self, car: CarId, from_ms: u64, to_ms: u64, started_ms: u64) -> Result<bool> {
        let part = self.inner.opts.clear_part_ms;
        let db = &self.inner.db;
        let meta = records::meta(db, car)?;
        let api = self.api_span(car)?;
        // (where the car's data lies: nothing to clear before or after it, those parts are not cut)
        let lo = [meta.first_ms, api.map(|a| a.0)].into_iter().flatten().min();
        let hi = [meta.newest_ms, api.map(|a| a.1)].into_iter().flatten().max();
        let mut ends = Vec::new();
        if let (Some(lo), Some(hi)) = (lo, hi)
            && part > 0
        {
            let mut e = lo.saturating_add(part);
            while e < hi.min(to_ms) {
                if e > from_ms {
                    ends.push(e);
                }
                e = e.saturating_add(part);
            }
        }
        ends.push(to_ms);
        // (the mark as it was put, cleared or not yet: none other's)
        let ours = || -> Result<bool> {
            Ok(records::rebuild_mark(db, car)?.is_some_and(|m| m.started_ms == started_ms && !m.cleared))
        };
        let (mut at, mut lo, mut hi) = (from_ms, from_ms, to_ms);
        for end in ends {
            if end <= at {
                continue;
            }
            // (the engine stopping ends it between two parts, the mark still saying not cleared: the next start's look
            // at the car clears it all again, the same every time)
            self.stop_point()?;
            self.let_live_in(car);
            {
                let l = self.car_lock(car);
                let _held = lock(&l);
                let _by = self.held_by(car, "the clearing of what its rebuild makes again");
                if !ours()? {
                    return Ok(false);
                }
                // (a log of a part cleared before, worked on again meanwhile, that goes on into this one: its record
                // goes too, so it is worked on again, as its samples here go now)
                if at > from_ms {
                    self.unrecord_across(car, from_ms, at)?;
                }
                // (the part that ends at the period's end: a log worked on since the mark was put may have made a drive
                // or charge across that end, which this part takes out and keeps its samples past the end of; the
                // mark tells the look after the clearing, as it told of one there before)
                if end == to_ms && to_ms != u64::MAX {
                    self.mark_cut_at_end(car, from_ms, to_ms)?;
                }
                let (x, y) = self.clear_part(car, at, end)?;
                (lo, hi) = (lo.min(x), hi.max(y));
                at = end;
            }
            let hook = lock(&self.inner.clear_part_hook).clone();
            if let Some(h) = hook {
                h(car);
            }
        }
        self.stop_point()?;
        let l = self.car_lock(car);
        let _held = lock(&l);
        let _by = self.held_by(car, "the end of the clearing of what its rebuild makes again");
        if !ours()? {
            return Ok(false);
        }
        self.clear_done(car, lo, hi)?;
        Ok(true)
    }

    /// The rebuild mark's drive or charge across its period's end (`cut_from_ms`, `end_clear`) as the car is now,
    /// its lock held, just before the part that ends there is cleared: the earliest of the one found when the mark was
    /// put and one a log worked on between the parts made since. Not for a window grown over a damaged file (its end
    /// is another: neither is kept).
    fn mark_cut_at_end(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<()> {
        let db = &self.inner.db;
        let Some(mut m) = records::rebuild_mark(db, car)? else { return Ok(()) };
        if m.cleared || (m.from_ms, m.to_ms) != (from_ms, to_ms) || !(m.end_clear || m.cut_from_ms.is_some()) {
            return Ok(());
        }
        let Some(now) = self.cut_from(car, to_ms)? else { return Ok(()) };
        let cut = m.cut_from_ms.map_or(now, |c| c.min(now));
        if m.cut_from_ms != Some(cut) || m.end_clear {
            m.cut_from_ms = Some(cut);
            m.end_clear = false;
            records::put_rebuild_mark(db, car, Some(&m))?;
        }
        Ok(())
    }

    /// Takes out the records of the logs that start in `[from_ms, at)` and go on past `at` (their span, or their
    /// samples), so they are worked on again: a part of a clearing ending at `at` took out their records, they were
    /// worked on again before the next part, and that part takes out their samples after `at`
    /// ([`Engine::clear_in_parts`]). Their records left, they would count as worked on, those samples gone for good.
    fn unrecord_across(&self, car: CarId, from_ms: u64, at: u64) -> Result<()> {
        let db = &self.inner.db;
        let mut meta = records::meta(db, car)?;
        // (a log starts at most a day before it ends)
        let first = records::day_of(at.saturating_sub(DAY_MS).max(from_ms));
        let days: Vec<u32> = meta.days.range(first..=records::day_of(at)).copied().collect();
        let mut names = Vec::new();
        for d in days {
            let mut rec = records::day(db, car, d)?;
            let before = rec.logs.len();
            rec.logs.retain(|name, e| {
                let starts = records::name_start_ms(name).is_some_and(|s| s >= from_ms && s < at);
                let samples_to = match &e.outcome {
                    Outcome::Decoded { samples_to_ms: Some(b), .. } => *b,
                    _ => 0,
                };
                let across = e.span().1.max(samples_to) > at;
                if starts && across {
                    names.push(name.clone());
                    meta.uncount(e);
                    return false;
                }
                true
            });
            if rec.logs.len() != before {
                records::put_day(db, car, d, &rec)?;
                if rec.logs.is_empty() && rec.cuts.is_empty() {
                    meta.days.remove(&d);
                }
            }
        }
        if !names.is_empty() {
            records::put_meta(db, car, &meta)?;
            self.fw_forget(car, &names)?;
        }
        Ok(())
    }

    /// The part of [`Engine::clear_window`] that takes out what starts in `[from_ms, to_ms)` (grown over a damaged
    /// file); returns the window it took out.
    fn clear_part(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<(u64, u64)> {
        let db = &self.inner.db;
        // software updates the live inputs named (the Tesla API, TeslaFi, local TeslaMate) are not made again from
        // logs: they stay
        let api_updates: Vec<db::UpdateRow> = all_rows::<db::UpdateRow>(db, car, from_ms, to_ms, Some(Source::Live))?
            .into_iter()
            .filter(|u| {
                crate::query::software::input_update(&u.update)
                    && u.update.start_ms >= from_ms
                    && u.update.start_ms < to_ms
            })
            .collect();
        // A damaged file of the samples or charge points decoded from the logs must not stop the rebuild that makes
        // them again: it is set aside, and the window grows over the time it covered (and an hour before: a log
        // that started earlier may reach into it), so every log with points in it is decoded again. Noted on the
        // rebuild's mark, so a restart clears the same.
        let (asked_from, asked_to) = (from_ms, to_ms);
        let (mut from_ms, mut to_ms) = (from_ms, to_ms);
        loop {
            // (the rows about to go noted first, for their ids)
            let noted = self.note_cleared(car, from_ms, to_ms);
            let err = match noted.and_then(|()| Ok(db.delete_window(car, from_ms, to_ms)?)) {
                Ok(_) => break,
                Err(Error::Db(e)) => e,
                Err(e) => return Err(e),
            };
            let aside = match db.set_aside_damaged_can_series(car, &err)? {
                Some(span) => Some(span),
                // the drives table: mended (what reads is kept, imported rows are read again from their kept
                // uploads), and the window grows over what was lost, to the end: the logs of that time are decoded
                // again, and the purposes are put back on their drives when the rebuild is done
                None if crate::repair::is_drives_damage(car, &err) => {
                    self.repair_drives_locked(car)?.and_then(|r| r.rebuild_from_ms).map(|from| (from, u64::MAX))
                }
                None => None,
            };
            let Some((a, b)) = aside else { return Err(err.into()) };
            tracing::warn!(
                "car {car}: {err}; what it held that the stored logs give is decoded again (the damaged file was set \
                 aside, never deleted)"
            );
            from_ms = from_ms.min(a.saturating_sub(3_600_000));
            to_ms = to_ms.max(b);
            if let Some(mut m) = records::rebuild_mark(db, car)?
                && !m.cleared
            {
                m.from_ms = m.from_ms.min(from_ms);
                m.to_ms = m.to_ms.max(to_ms);
                m.end_clear = false;
                m.cut_from_ms = None;
                records::put_rebuild_mark(db, car, Some(&m))?;
            }
        }
        if (from_ms, to_ms) != (asked_from, asked_to) {
            // (the part the window grew by was not looked at above: once more over all of it, the API's updates
            // of the part cleared put back first, to be kept as they are below)
            if !api_updates.is_empty() {
                db.replace_window::<db::UpdateRow>(car, asked_from, asked_to, &api_updates)?;
            }
            return self.clear_part(car, from_ms, to_ms);
        }
        if !api_updates.is_empty() {
            db.replace_window::<db::UpdateRow>(car, from_ms, to_ms, &api_updates)?;
        }
        let mut meta = records::meta(db, car)?;
        let days: Vec<u32> = meta
            .days
            .range(records::day_of(from_ms)..=records::day_of(to_ms.saturating_sub(1).max(from_ms)))
            .copied()
            .collect();
        let mut names = Vec::new();
        for d in days {
            let mut rec = records::day(db, car, d)?;
            rec.logs.retain(|name, e| {
                let keep = records::name_start_ms(name).is_none_or(|s| s < from_ms || s >= to_ms);
                if !keep {
                    names.push(name.clone());
                    meta.uncount(e);
                }
                keep
            });
            rec.cuts.retain(|&c| c < from_ms || c >= to_ms);
            records::put_day(db, car, d, &rec)?;
            if rec.logs.is_empty() && rec.cuts.is_empty() {
                meta.days.remove(&d);
            }
        }
        records::put_meta(db, car, &meta)?;
        // the fingerprints of those logs go too (the updates found from them are found again once all is cleared)
        self.fw_forget(car, &names)?;
        Ok((from_ms, to_ms))
    }

    /// What follows the clearing of `[from_ms, to_ms)`: the Tesla API's data there noted to be built again from what
    /// is stored, the software updates found again from the logs' fingerprints left (the rows in the window went
    /// with it), and the change told.
    fn clear_done(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<()> {
        let db = &self.inner.db;
        if let Some((a, b)) = self.api_span(car)? {
            let (a, b) = (a.max(from_ms), b.min(to_ms));
            if b > a {
                let mut dirty = records::api_dirty(db, car)?;
                dirty.push((a, b));
                records::put_api_dirty(db, car, &join_spans(dirty))?;
            }
        }
        self.fw_sync_rows(car, &crate::firmware::history(db, car)?)?;
        // (with `updates`: the four others alone are what every log says, and a page may wait minutes to draw those)
        self.emit(Event::Rows { car, kinds: vec!["drives", "charges", "updates", "visits", "states"], from_ms, to_ms });
        Ok(())
    }
}

/// Who builds a car's noted windows ([`Engine::rebuild_noted_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotedBy {
    /// A job of the car (a look at its logs, its stored API data built in, a key taken from it): long work, the car's
    /// lock taken as long work takes it, all of the note built, the rest left once a full rebuild is about to switch
    /// the car ([`Engine::full_wants_car`]).
    Job,
    /// The car's lane ([`crate::lane`]): live work, the car's lock taken as live work takes it, for about
    /// [`crate::LOCK_BUDGET`] a turn, also while a full rebuild of the car runs (its logs and their windows are in the
    /// history in use as they come).
    Lane,
}

/// What [`Engine::build_window`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Built {
    /// Built and written up to here.
    Wrote(u64),
    /// A slice with no settled point clear of its end: nothing written.
    NoEnd,
    /// Given up as its `stop` said: nothing written.
    GivenUp,
}

/// A window built in slices ([`Engine::rebuild_noted`]), `[from, to)`, and its plan of the GPS fixes worked out over
/// all of it ([`Engine::plan_window`]), under the car's source order `order`.
pub(crate) struct WindowPlan {
    from: u64,
    to: u64,
    plan: timeline::FixPlan,
    order: model::SourceOrder,
}

/// How many plans of a long window's GPS fixes ([`Engine::plan_window`]) are worked out at most, over all of it, as
/// something written to the car between its slices makes the last one stale ([`Engine::rebuild_noted`]): after that
/// the last is kept for the rest of the window, its new seconds fused with it as it is.
const KEEP_AFTER: u32 = 3;

/// How many plans of a long window are worked out at most where another build wrote rows inside the window between
/// two of its slices ([`going_built`]: its rest given another stamp, not built from its start), the window's plans
/// counted on, never anew: a few more than [`KEEP_AFTER`], as such a build is new data the plan never saw where the
/// window's own build may never write again, but bounded, so builds that come steadily (the Tesla API's, every half
/// minute) never have the window planned again over all of it before each slice.
const KEEP_AFTER_BUILT_IN: u32 = KEEP_AFTER + 2;

/// Whether a long window from `start` gets its plan worked out (again) ([`Engine::rebuild_noted`]), the last plan
/// worked out for the window from `planned` (`None`: none), `plans` of them for this window so far: always where the
/// last is another window's (or none); else only where the window is not carried on unchanged (something was written
/// to the car since), and at most [`KEEP_AFTER`] times.
fn replan(planned: Option<u64>, start: u64, carried: bool, plans: u32) -> bool {
    planned != Some(start) || !carried && plans < KEEP_AFTER
}

/// The window `[from, to)` of the note's first span ([`Engine::window_of`]) as it is built: where it is the rest of a
/// window built in slices (`slices`: each one's start, end, and where its rest noted starts, [`records::noted_going`]),
/// that window from its start, to its end or further (data came after it); else itself. Returns its start and end.
fn window_going(slices: &[Going], from: u64, to: u64) -> (u64, u64) {
    match slices.iter().find(|&&(s, _, at, _, _)| s <= from && from <= at && at < to) {
        Some(&(s, t, _, _, _)) => (s, to.max(t)),
        None => (from, to),
    }
}

/// Where the next piece of the note's first span (from `a`) starts, its window `[from, to)` worked out again from the
/// rows ([`Engine::window_of`]): where it is the rest of a window built in slices ([`window_going`]) and nothing noted
/// starts before the rest, at the rest's start, as when the window is carried on (the window worked out again may
/// start before it, as far back as the window's start: a piece from there ends again where the last one did, and the
/// rest is never built); else `from`.
fn rest_from(slices: &[Going], a: u64, from: u64, to: u64) -> u64 {
    match slices.iter().find(|&&(s, _, at, _, _)| s <= from && from <= at && at < to) {
        Some(&(_, _, at, _, _)) if at <= a => at,
        _ => from,
    }
}

/// The windows built in slices whose rest is still noted (`slices`, as [`window_going`] reads them) once a piece
/// `[from, end)` of the window from `start` to `to` is built ([`Engine::rebuild_noted`]): this window's rest noted
/// before is done, and so is another's whose rest starts in what this piece built; one whose rest starts at `end` or
/// after is kept (a piece ending exactly where it starts built none of it). This window's rest, when the piece ended
/// before `to`, is kept in its place, with `stamp` ([`going_stamp`]), also as the stamp of its last build from its
/// start when the piece was built from there (else that one is kept); so is every other window kept whose span (its
/// start to its end, [`going_built`]) the piece built some of: its build plans it again.
fn going_after(slices: &mut Vec<Going>, start: u64, from: u64, end: u64, to: u64, stamp: u64) {
    let whole = match slices.iter().find(|g| g.0 == start) {
        Some(g) if from > start => g.4,
        _ => stamp,
    };
    slices.retain(|&(s, _, at, _, _)| s != start && (at < from || at >= end));
    going_built(slices, from, end, stamp);
    if end < to {
        slices.push((start, to, end, stamp, whole));
    }
}

/// The windows built in slices (`slices`) once something built `[from, end)`: each one whose span `[start, end)`
/// meets it takes `stamp`, a write other than the one its build left, so that build plans it again. Its whole span,
/// not only what was built of it: what is built is built because the car's data there changed (a late log, a key's
/// samples taken out, an API's fixes), and the window's plan covers all of it, so a plan made before is stale
/// wherever the build was, in what the build of the window already built or in its rest. One whose start `[from,
/// end)` holds was built from its start (its rows from there written with another plan, or in a new history): it
/// takes `stamp` as the stamp of its last build from its start too, which its build never fuses with a plan made
/// before ([`Engine::rebuild_noted`]); a build only inside it counts toward the window's few plans.
pub(crate) fn going_built(slices: &mut [Going], from: u64, end: u64, stamp: u64) {
    for g in slices.iter_mut().filter(|g| g.0 < end && from < g.1) {
        g.3 = stamp;
        if from <= g.0 {
            g.4 = stamp;
        }
    }
}

/// A long window built in slices whose rest is still noted ([`records::noted_going`]): its start, its end, where its
/// rest noted starts, the stamp of the write that put it there ([`going_stamp`]), and the stamp of the last write
/// that built it from its start ([`going_built`]).
pub(crate) type Going = (u64, u64, u64, u64, u64);

/// A stamp no other write of a window's rest noted as going ([`records::noted_going`]) gave in this run (never 0, the
/// stamp of an entry kept with none): a build of the window keeps its plan from slice to slice only while the entry is
/// still the one it wrote itself ([`Engine::rebuild_noted`]). An entry kept from a run before is never one a build of
/// this run wrote: its own write took its place.
pub(crate) fn going_stamp() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// How far before a slice's end its last settled point must lie (ms, at least): the end of a built window says
/// "no data after here", and the rows near it read what comes after them (a sign of charging carried across a quiet
/// gap, at most [`timeline::MAX_CHARGE_CARRY_MS`]; whether the car charged as it woke; the newest data still online),
/// so the point is looked for well clear of it, as a log that came that much later would see it.
pub(crate) fn slice_guard_ms(p: &timeline::Params) -> u64 {
    (timeline::MAX_CHARGE_CARRY_MS + TAIL_MARGIN_MS)
        .max(p.settle_ms.saturating_mul(2))
        .max(p.charge_gap_ms.saturating_mul(2))
        .max(p.park_ms.saturating_mul(2))
        .max(p.join_ms.saturating_mul(2))
}

/// The end of the window `[from, to)` as far as the car's data goes (`meta`: just past its newest data of any input,
/// never past `to` nor before `from`). A window noted to the end of time (`to` u64::MAX: an input's data that came
/// during a full rebuild) is walked a slice at a time only this far, never to its open end.
pub(crate) fn data_end(meta: &CarMeta, from: u64, to: u64) -> u64 {
    to.min(meta.newest_ms.map_or(from, |n| n.saturating_add(1)).max(from))
}

/// Whether the window `(from, to)` holds more data than `short` ([`data_end`]; `None`: no window is long).
fn is_long(meta: &CarMeta, (from, to): Span, short: Option<u64>) -> bool {
    short.is_some_and(|s| data_end(meta, from, to).saturating_sub(from) > s)
}

/// How far a window of [`Engine::windows_over`] reaches over the windows of the noted spans with data in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// A hold's build, never given up (the lane's, a log's own, a day of a job's): any noted span with data in the
    /// window, as long as it stays no longer than this ([`Engine::short_ms`]; `None`: no bound); a window that one
    /// whose own window reaches past its end would make longer is left to the slices ([`Over::left`]).
    Hold(Option<u64>),
    /// The noted windows' slices ([`Engine::rebuild_noted_by`]): the noted spans that start in the window, as long as
    /// it stays no longer than this (`None`: no bound).
    Slices(Option<u64>),
}

/// How many slices of the noted windows' builds ([`Engine::short_ms`]) a noted span's window may reach over the
/// windows of the spans noted after it ([`Reach::Slices`]): enough for a day's window and the late logs of its rows,
/// never a backlog of days.
const NOTED_REACH_SLICES: u64 = 4;

/// A window [`Engine::windows_over`] works out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Over {
    /// From its start to its end.
    pub(crate) window: Span,
    /// From the first to the last data of the spans and the noted spans it holds.
    pub(crate) held: Span,
    /// The noted spans it reaches over, their windows in it.
    pub(crate) taken: Vec<Span>,
    /// Left whole to the noted windows' slices: a noted span with data in it, its own window reaching past its end,
    /// would make it too long for a hold ([`Reach::Hold`]).
    pub(crate) left: bool,
}

/// Windows ([`Over`]) joined where they overlap, in order.
fn join_overs(mut parts: Vec<Over>) -> Vec<Over> {
    parts.sort_unstable_by_key(|p| (p.window, p.held));
    let mut joined: Vec<Over> = Vec::with_capacity(parts.len());
    for p in parts {
        match joined.last_mut() {
            Some(l) if p.window.0 < l.window.1 => {
                l.window.1 = l.window.1.max(p.window.1);
                l.held = (l.held.0.min(p.held.0), l.held.1.max(p.held.1));
                l.taken.extend(p.taken);
                l.left |= p.left;
            }
            _ => joined.push(p),
        }
    }
    joined
}

/// Where a slice `[from, ..)` of a longer window may end, its timeline `t` built: where a late log at `at` would
/// start its window on these rows ([`timeline::rebuild_window`]: the start of the last settled span that ends by
/// then, or the last idle cut point clear of what the log can change), after `from`, with no state, drive or charge
/// of `t` going on across it, nor a drive or charge stored before (`stored_across`: the rows after it would carry
/// its id, as built whole). Else the settled point before that one, and so on.
fn slice_end(
    t: &timeline::Timeline,
    from: u64,
    at: u64,
    p: &timeline::Params,
    mut stored_across: impl FnMut(u64) -> Result<bool>,
) -> Result<Option<u64>> {
    let mut states = std::borrow::Cow::Borrowed(&t.states);
    if !states.is_sorted_by_key(|s| s.start_ms) {
        states.to_mut().sort_by_key(|s| s.start_ms);
    }
    let mut cuts = std::borrow::Cow::Borrowed(&t.cuts);
    if !cuts.is_sorted() {
        cuts.to_mut().sort_unstable();
    }
    let mut at = at;
    while at > from {
        let end = timeline::rebuild_window(&states, &cuts, at, at, p).from_ms;
        if end <= from {
            return Ok(None);
        }
        let across = |a: u64, b: u64| a < end && b > end;
        if end < at
            && !states.iter().any(|s| across(s.start_ms, s.end_ms))
            && !t.drives.iter().any(|d| across(d.start_ms, d.end_ms))
            && !t.charges.iter().any(|c| across(c.start_ms, c.end_ms))
            && !stored_across(end)?
        {
            return Ok(Some(end));
        }
        // (the one before: a late log just before this point would start its window there)
        at = end.min(at).saturating_sub(1);
    }
    Ok(None)
}

/// Whether a drive or charge worked out from logs that is stored now goes on across `t` (begun before it, ended
/// after it).
fn stored_across(db: &db::Db, car: CarId, t: u64) -> Result<bool> {
    fn across<T: db::Item>(db: &db::Db, car: CarId, t: u64) -> Result<bool> {
        let q = db::Query { limit: 10, source: Some(Source::Live), ..db::Query::between(t, t.saturating_add(1)) };
        Ok(db.list::<T>(car, &q)?.items.iter().any(|r| r.start_ms() < t))
    }
    Ok(across::<Drive>(db, car, t)? || across::<Charge>(db, car, t)?)
}

/// Keeps of a slice's timeline what starts before `end` ([`slice_end`]: nothing goes on across it), its cut points
/// up to `end` itself.
fn keep_before(t: &mut timeline::Timeline, end: u64) {
    t.states.retain(|s| s.start_ms < end);
    t.drives.retain(|d| d.start_ms < end);
    t.charges.retain(|c| c.start_ms < end);
    let kept: std::collections::HashSet<_> = t.charges.iter().map(|c| c.id).collect();
    t.charge_points.retain(|(id, p)| kept.contains(id) && p.t_ms < end);
    t.positions.retain(|x| x.t_ms < end);
    t.cuts.retain(|&c| c <= end);
}

/// The note of windows to build (`note`, as it is now) once a piece of the window `[.., to)` worked out for its first
/// span and the noted spans it reaches over (`held`, their data up to `b`: [`Engine::windows_over`]) is built up to
/// `end` ([`Engine::rebuild_noted`]): each of those spans crossed off (a span between them that the window passed
/// over is left as it is, for its own window) and, where the window is not built to its end, the rest of it noted in
/// their place: `(end, b)` while the piece ended before `b`, `(end, to - 1)` once it reached past it (the rows after
/// `end` up to the window's end are still to build, as built whole). A noted span is of data in `[a, b]`
/// ([`Engine::window_of`]), and the window's data ends before `to`: noted
/// as `(end, to)`, a window at the car's newest data (`to` just past it) was worked out again to one more ms, its last
/// state a ms longer than built whole. So nothing of the window is left out should the next pass work out a window of
/// its own (a live log came between, or a restart). Returns the note, and the rest when it is the note's first span as it stands: only then
/// is the window `[end, to)` carried to the next pass. Another span (a later one first, or the rest joined with
/// one) gets a window of its own: the rest of this one was worked out for `held` alone and may not reach it. The
/// note's spans are joined by `join`, as the build reads that note ([`join_spans`], or [`join_spans_whole`] for the
/// stored API data's).
fn noted_after_by(
    note: Vec<Span>,
    held: &[Span],
    end: u64,
    to: u64,
    join: fn(Vec<Span>) -> Vec<Span>,
) -> (Vec<Span>, Option<Span>) {
    // (an empty span is no window: dropped)
    let mut left: Vec<Span> = note.into_iter().filter(|&(x, y)| y > x).collect();
    // (each span the window holds crossed off; a span of the note between them that the window passed over is not)
    for &(a, b) in held {
        let mut kept = Vec::with_capacity(left.len());
        for (x, y) in left {
            if y <= a || x >= b {
                kept.push((x, y));
                continue;
            }
            if x < a {
                kept.push((x, a));
            }
            if y > b {
                kept.push((b, y));
            }
        }
        left = kept;
    }
    let b = held.iter().map(|s| s.1).max().unwrap_or(end);
    // (a slice ends well before the window's end, so the rest is never empty: at least `(end, end + 1)` all the same)
    let rest = (end < to).then_some((end, if end < b { b } else { to.saturating_sub(1).max(end.saturating_add(1)) }));
    left.extend(rest);
    let left = join(left);
    let carry = rest.filter(|r| left.first() == Some(r));
    (left, carry)
}

/// [`noted_after_by`] for the logs' note ([`join_spans`]).
#[cfg(test)]
fn noted_after(note: Vec<Span>, span: Span, end: u64, to: u64) -> (Vec<Span>, Option<Span>) {
    noted_after_by(note, &[span], end, to, join_spans)
}

/// Spans joined where they meet or lie close (an hour apart), each at most a day long, so a key's many logs give a
/// few windows to rebuild, none too large to hold.
pub(crate) fn join_spans(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(l) if a <= l.1.saturating_add(3_600_000) && b.max(l.1) - l.0 <= DAY_MS => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// [`join_spans`] with no limit on how long a span gets: the noted stored API data's windows, built in slices of
/// their own ([`Engine::rebuild_noted_by`]), so a long one is held a slice at a time all the same.
fn join_spans_whole(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(l) if a <= l.1.saturating_add(3_600_000) => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// A span of time, `[from, to)` (ms).
type Span = (u64, u64);

/// The newest fix an API input stored, as a merge into a car's Now has it ([`Engine::note_now_from`]): not read yet
/// (read, with the Now lock let go, should the merge need it), read, or not read because long work held the car's
/// store past the live merge's wait.
enum ApiFix {
    Unread,
    Read(Box<Option<(Sample, Input)>>),
    Busy,
}

/// What a merge into a car's Now did ([`Engine::note_now_with`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NowMerged {
    /// What is stored of the Now changed (the Now, [`Db::set_now`], or when and from where its values came); `false`:
    /// nothing to merge, nothing changed, or held by a rebuild's day.
    changed: bool,
    /// The merged samples are SMO's newest: their newest second is newer than every value SMO's logs put in the Now
    /// before (with none noted and SMO alone, than the Now's second; or there was no Now). Not the Now's own second,
    /// which an API input's newer values move on.
    newest: bool,
}

impl NowMerged {
    const NOTHING: Self = Self { changed: false, newest: false };
}

/// The Now's own position as an API's fix, where an API input sent it (`s` its values, `at` when each was recorded,
/// `from` which input sent it): what a merge that cannot read the API's newest fix from the store judges SMO's against
/// when none is known otherwise ([`Engine::note_now_from`]).
fn now_api_fix(
    s: &Sample,
    at: &std::collections::BTreeMap<String, u64>,
    from: &std::collections::BTreeMap<String, Input>,
) -> Option<(Sample, Input)> {
    let input = *from.get("lat")?;
    if !Input::apis().any(|i| i == input) {
        return None;
    }
    let fix = Sample { t_ms: *at.get("lat")?, lat: s.lat, lon: s.lon, ..Sample::default() };
    live_gps::fix_of(&fix).map(|_| (fix, input))
}

/// How many times running a piece of a noted span is given up for live work waiting for its car before it is built
/// to its end regardless ([`Engine::rebuild_noted_by`]).
pub(crate) const NOTED_LIVE_TRIES: u32 = 3;

/// A moment in words for what holds a car ([`Engine::held_by`]): its UTC day and time, or "the end" for none.
fn day_words(ms: u64) -> String {
    i64::try_from(ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map_or_else(|| "the end".to_string(), |d| d.format("%Y-%m-%d %H:%M UTC").to_string())
}

type SpansGet = fn(&db::Db, CarId) -> Result<Vec<(u64, u64)>>;
type SpansPut = fn(&db::Db, CarId, &[(u64, u64)]) -> Result<()>;

/// Which windows noted to rebuild ([`Engine::rebuild_noted`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Noted {
    /// Those its logs left (worked on with their windows waiting, or a crash between a log's writing and its rebuild).
    Logs,
    /// Those an input's data left (its data stored, not yet built into the timeline).
    Api,
}

/// How much older than the speed a gear of P, or a charge, may be and still say the car stands still (ms).
const STILL_HOLDS_MS: u64 = 120_000;

/// The speed over which a car is clearly moving, so a P or a charge older than [`STILL_HOLDS_MS`] no longer holds it
/// still (km/h): above a whole mph or two an input carries.
pub(crate) const MOVING_KMH: f64 = 5.0;

/// The values of a charge, cleared from the Now once the car is not charging. The charger's volts and amps stay: a
/// car plugged in with its charge complete still runs from the line, and the CAN bus's sample reads both as 0 while
/// the cable is out or the line is under 10 V, so the Now drops to 0 at their own time once the cable is pulled.
const CHARGE_FIELDS: &[&str] = &[
    "charge_kind",
    "charge_power_kw",
    "extra.time_to_full_min",
    "extra.energy_to_charge_kwh",
    "extra.charger_phases",
    "extra.charge_current_limit_a",
    "extra.charge_limit_source",
];

/// A sample dated further ahead of the server's clock than this is not merged into a car's Now with its own time (ms):
/// a logger's clock that runs ahead, or an API's times read in another time zone. The Now's newest time would be then,
/// and every true value of the car since older than it, left out until the clock got there. (A clock a few seconds
/// off, and a log whose minute is not over, are within it.)
pub(crate) const AHEAD_MS: u64 = 60_000;

/// A log's sample dated further ahead than this is not merged into the Now at all (ms): a log sent by a logger whose
/// clock runs a little ahead is of about now, but one dated far ahead stays ahead however often it is read again, and
/// it is not known when it is from.
pub(crate) const AHEAD_LOG_MS: u64 = 600_000;

/// `samples` of `input` (by time) as the car's Now takes them at the server's time `now`: those dated ahead of it
/// ([`AHEAD_MS`]) are of the server's now, but for a log's dated far ahead ([`AHEAD_LOG_MS`]), left out. Only for the
/// Now: the history keeps the times the car's data has.
fn by_the_clock(samples: &[Sample], input: Input, now: u64) -> std::borrow::Cow<'_, [Sample]> {
    let ahead = |t: u64| t > now.saturating_add(AHEAD_MS);
    if !samples.iter().any(|s| ahead(s.t_ms)) {
        return std::borrow::Cow::Borrowed(samples);
    }
    let far = |t: u64| input == Input::Smo && t > now.saturating_add(AHEAD_LOG_MS);
    let here = now - now % 1000;
    let mut out: Vec<Sample> = samples.iter().filter(|s| !far(s.t_ms)).cloned().collect();
    for s in out.iter_mut().filter(|s| ahead(s.t_ms)) {
        s.t_ms = here;
        for t in s.extra.signal_ms.values_mut() {
            *t = (*t).min(here);
        }
    }
    out.sort_by_key(|s| s.t_ms);
    std::borrow::Cow::Owned(out)
}

/// How far before the car's Now its values are looked for again ([`Engine::now_without`]), ms.
const NOW_AGAIN_MS: u64 = 3_600_000;

/// Takes a value a streaming record can have sent out of a Now's values.
fn clear_record_value(s: &mut Sample, field: &str) {
    match field {
        "lat" => s.lat = None,
        "lon" => s.lon = None,
        "elevation_m" => s.elevation_m = None,
        "speed_kmh" => s.speed_kmh = None,
        "gear" => s.gear = None,
        "odometer_km" => s.odometer_km = None,
        "soc" => (s.soc, s.soc_basis) = (None, None),
        "battery_power_kw" => s.battery_power_kw = None,
        "range_km" => s.range_km = None,
        _ => {}
    }
}

fn clear(s: &mut Sample, field: &str) {
    match field {
        "charge_kind" => s.charge_kind = None,
        "charge_power_kw" => s.charge_power_kw = None,
        "extra.time_to_full_min" => s.extra.time_to_full_min = None,
        "extra.energy_to_charge_kwh" => s.extra.energy_to_charge_kwh = None,
        "extra.charger_phases" => s.extra.charger_phases = None,
        "extra.charge_current_limit_a" => s.extra.charge_current_limit_a = None,
        "extra.charge_limit_source" => s.extra.charge_limit_source = None,
        _ => {}
    }
}

/// (shared with the Overview's live values: [`crate::rank`])
pub(crate) use crate::rank::SOC_FALLBACK_AFTER_MS;

/// A value overruled by `by` (cleared from the Now): its input becomes `by`'s and its time `back_ms` before `by`'s,
/// so only a value at least that new takes its place ([`newer`]). For a P or a charge a speed overruled that is the
/// start of the [`STILL_HOLDS_MS`] a P or a charge holds against it: one from inside that window come late takes and
/// holds the car still, as it would in time order, and an older one is overruled again.
fn overruled(
    field: &str,
    by: &str,
    back_ms: u64,
    at: &mut std::collections::BTreeMap<String, u64>,
    from: &mut std::collections::BTreeMap<String, Input>,
) {
    match at.get(by).copied() {
        Some(t) => at.insert(field.to_string(), t.saturating_sub(back_ms)),
        None => at.remove(field),
    };
    match from.get(by).copied() {
        Some(i) => from.insert(field.to_string(), i),
        None => from.remove(field),
    };
}

/// A car in P stands still: a speed kept from before its P (an API input sends none while the car is parked, so the
/// last drive's stayed) is 0, by the P's input and at its time. Only where both have a time and the P is the newer: a P
/// put in for a gear that ran out, or one a speed overruled, is always timed before that speed. Also where the Now is
/// read ([`crate::query::now`]), for one stored before this rule.
pub(crate) fn stands_in_park(
    s: &mut Sample,
    at: &mut std::collections::BTreeMap<String, u64>,
    from: &mut std::collections::BTreeMap<String, Input>,
) {
    if s.gear != Some(model::Gear::P) || s.speed_kmh.is_none_or(|v| v == 0.0) {
        return;
    }
    if at.get("gear").zip(at.get("speed_kmh")).is_some_and(|(gear, speed)| gear > speed) {
        s.speed_kmh = Some(0.0);
        overruled("speed_kmh", "gear", 0, at, from);
    }
}

/// The tyre sensors' batteries of `s` laid over the Now's (`to`): SMO's alone, by wheel, each at its own time. The
/// sensors send only while they are awake, so the last reading stays (the pages say how old it is) until that wheel's
/// next one. Whether any was taken.
fn overlay_tire_batteries(
    to: &mut Sample,
    s: &Sample,
    at: &mut std::collections::BTreeMap<String, u64>,
    from: &mut std::collections::BTreeMap<String, Input>,
    input: Input,
    order: &model::SourceOrder,
) -> bool {
    if input != Input::Smo {
        return false;
    }
    let mut taken = false;
    for (i, v) in s.extra.tire_battery_v.iter().enumerate().filter(|(_, v)| v.is_some()) {
        let field = model::tire_battery_field(i);
        if newer(field, s.t_ms, input, at, from, order) {
            to.extra.tire_battery_v[i] = *v;
            at.insert(field.into(), s.t_ms);
            from.remove(field);
            taken = true;
        }
    }
    taken
}

/// Whether `input`'s value of `field` recorded at `t` replaces the kept one (the inputs winning in `order`, the
/// car's): [`crate::rank::takes`].
fn newer(
    field: &str,
    t: u64,
    input: Input,
    at: &std::collections::BTreeMap<String, u64>,
    from: &std::collections::BTreeMap<String, Input>,
    order: &model::SourceOrder,
) -> bool {
    let kept = at.get(field).map(|&k| (k, from.get(field).copied().unwrap_or(Input::Smo)));
    crate::rank::takes(field, t, input, kept, order)
}

/// Whether the car's battery % from `input` recorded at `t` replaces the Now's (`to`): [`crate::rank::soc_takes`].
fn soc_takes(
    to: &Sample,
    t: u64,
    input: Input,
    at: &std::collections::BTreeMap<String, u64>,
    from: &std::collections::BTreeMap<String, Input>,
    order: &model::SourceOrder,
) -> bool {
    let kept = to.soc.and(at.get("soc")).map(|&k| (k, from.get("soc").copied().unwrap_or(Input::Smo), to.soc_basis));
    crate::rank::soc_takes(t, input, kept, order)
}

/// The car's bit that an update installs, among the times and inputs of the Now's values.
pub(crate) const OTA: &str = "extra.update_installing";
/// When that bit last was on, among the times of the Now's values ([`note_ota_on`]).
pub(crate) const OTA_ON: &str = "extra.update_installing.on";

/// Notes when the car's bit (CAN) was on in `s`, kept once it is off: the end of an install
/// ([`model::off_can::Did::can_on_ms`]). Also of a log that comes late. Whether it was newer than what was noted.
fn note_ota_on(s: &Sample, at: &mut std::collections::BTreeMap<String, u64>, input: Input) -> bool {
    let on = input == Input::Smo && s.extra.update_installing == Some(true);
    let newer = on && at.get(OTA_ON).is_none_or(|t| *t < s.t_ms);
    if newer {
        at.insert(OTA_ON.to_string(), s.t_ms);
    }
    newer
}

/// The usable battery %'s name among the times and inputs of the Now's values.
const USABLE_SOC: &str = "extra.usable_soc";

/// Takes the usable battery % out of a Now's values where it does not go with their battery %
/// ([`crate::rank::usable_beside`]). One with no time of its own beside values that have one is of some older moment.
fn usable_paired(
    to: &mut Sample,
    at: &mut std::collections::BTreeMap<String, u64>,
    from: &mut std::collections::BTreeMap<String, Input>,
) {
    let (Some(usable), Some(soc)) = (to.extra.usable_soc, to.car_soc()) else { return };
    let input = |f: &str| from.get(f).copied().unwrap_or(Input::Smo);
    let of = |f: &str| (at.get(f).copied().unwrap_or(0), model::Origin::from(input(f)));
    let ((usable_at, usable_from), (soc_at, soc_from)) = (of(USABLE_SOC), of("soc"));
    if !crate::rank::usable_beside((usable, usable_at, usable_from), (soc, soc_at, soc_from)) {
        to.extra.usable_soc = None;
        at.remove(USABLE_SOC);
        from.remove(USABLE_SOC);
    }
}

/// Each value of `s` that is there and newer over `to`, noting when it was recorded in `at` (field name → ms) and
/// which input sent it in `from` (only the API's are noted).
fn overlay(
    to: &mut Sample,
    s: &Sample,
    at: &mut std::collections::BTreeMap<String, u64>,
    from: &mut std::collections::BTreeMap<String, Input>,
    input: Input,
    order: &model::SourceOrder,
) {
    let note_at = |field: &str,
                   t: u64,
                   at: &mut std::collections::BTreeMap<String, u64>,
                   from: &mut std::collections::BTreeMap<String, Input>| {
        at.insert(field.to_string(), t);
        match input {
            Input::Smo => from.remove(field),
            other => from.insert(field.to_string(), other),
        };
    };
    let note = |field: &str,
                at: &mut std::collections::BTreeMap<String, u64>,
                from: &mut std::collections::BTreeMap<String, Input>| note_at(field, s.t_ms, at, from);
    // the time `s`'s value of a field is taken with, `None`: the one there stays (`held`: there is one, `same`: it is
    // the same). An API input's value that has a time of its own ([`model::SampleExtra::signal_ms`]) was sent then: it
    // is no newer than that, however new the sample made for another value is. One of an age not known (a broker's kept
    // copy) is taken only where there is none, or in the place of the same input's other one, which it follows, and is
    // as old as the Now it is put in
    let to_ms = to.t_ms;
    let when = |field: &str,
                held: bool,
                same: bool,
                at: &std::collections::BTreeMap<String, u64>,
                from: &std::collections::BTreeMap<String, Input>|
     -> Option<u64> {
        let sent = s.extra.signal_ms.get(field).or_else(|| s.extra.signal_ms.get(model::EVERY_VALUE));
        let sent = sent.copied().filter(|_| input != Input::Smo);
        let own = from.get(field) == Some(&input);
        let t = match sent {
            Some(0) if held && (!own || same) => return None,
            Some(0) if to_ms > 0 => to_ms,
            Some(t) if t > 0 => t,
            _ => s.t_ms,
        };
        newer(field, t, input, at, from, order).then_some(t)
    };
    macro_rules! take {
        ($($f:ident),*) => { $(
            if s.$f.is_some()
                && let Some(t) = when(stringify!($f), to.$f.is_some(), to.$f == s.$f, at, from)
            {
                to.$f = s.$f;
                note_at(stringify!($f), t, at, from);
            }
        )* };
    }
    take!(
        lat,
        lon,
        gps_accuracy_m,
        elevation_m,
        speed_kmh,
        gear,
        odometer_km,
        soc_bms,
        range_km,
        ideal_range_km,
        energy_remaining_kwh,
        battery_voltage_v,
        battery_current_a,
        battery_power_kw,
        battery_temp_c,
        outside_temp_c,
        inside_temp_c,
        charging,
        charge_kind,
        charge_power_kw,
        charger_voltage_v,
        charger_current_a,
        total_charge_kwh,
        total_discharge_kwh,
        lv_voltage_v
    );
    // the accuracy is the position's own: one another input sent with an older position is none of this one's
    if s.lat.is_some() && to.gps_accuracy_m.is_some() && from.get("lat") != from.get("gps_accuracy_m") {
        to.gps_accuracy_m = None;
        at.remove("gps_accuracy_m");
        from.remove("gps_accuracy_m");
    }
    // the car's ideal range goes with its rated range (one message has both): an SMO sample newer than the held ideal
    // range of SMO's, with a rated range and no ideal range beside it, leaves none held (the Model 3/Y's
    // `UI_idealRange`, a counter that a Now kept from before still holds, or a legacy one that cannot go with the rated
    // range). Whichever input's rated range the Now shows: a car whose order puts an API input first for the range
    // drops the counter too. An API input's ideal range stays
    if input == Input::Smo
        && s.range_km.is_some()
        && s.ideal_range_km.is_none()
        && to.ideal_range_km.is_some()
        && !from.contains_key("ideal_range_km")
        && at.get("ideal_range_km").is_none_or(|&k| k < s.t_ms)
    {
        to.ideal_range_km = None;
        at.remove("ideal_range_km");
    }
    // the battery %: the car's own figure alone, by the source's rank ([`soc_takes`]); Sentry Mate's estimate is
    // kept apart for the Now's own figures and is never the battery %
    if let Some(v) = s.soc {
        if s.soc_basis.is_some_and(model::SocBasis::is_estimate) {
            if input == Input::Smo && newer("extra.soc_estimate", s.t_ms, input, at, from, order) {
                to.extra.soc_estimate = Some(v);
                note("extra.soc_estimate", at, from);
            }
        } else if soc_takes(to, s.t_ms, input, at, from, order) {
            to.soc = s.soc;
            to.soc_basis = s.soc_basis;
            note("soc", at, from);
        }
    }
    // the usable %, by the battery %'s own rule (SMO's while it comes, an API's once SMO has sent none for a while)
    // and only from the input whose battery % the Now has: the Now keeps the two as one pair ([`usable_paired`]), so
    // every reader of it (the Overview, the list of cars, the Battery page) shows the same
    if s.extra.usable_soc.is_some() {
        let of = |f: &str| from.get(f).copied().unwrap_or(Input::Smo);
        let kept = to.extra.usable_soc.and(at.get(USABLE_SOC)).map(|&k| (k, of(USABLE_SOC), None));
        if (to.car_soc().is_none() || of("soc") == input) && crate::rank::soc_takes(s.t_ms, input, kept, order) {
            to.extra.usable_soc = s.extra.usable_soc;
            note(USABLE_SOC, at, from);
        }
    }
    usable_paired(to, at, from);
    // the four tyre pressures are one value, with their order (`extra.tires_mapped`: a Now kept from an older server may
    // not know it, every input does), so all four come from one input (keys of older Nows, one per
    // slot, go)
    for i in 0..4 {
        let old = format!("tpms_bar{i}");
        at.remove(&old);
        from.remove(&old);
    }
    if s.tpms_bar.iter().any(Option::is_some)
        && let Some(t) = when("tpms_bar", to.tpms_bar.iter().any(Option::is_some), to.tpms_bar == s.tpms_bar, at, from)
    {
        to.tpms_bar = s.tpms_bar;
        to.extra.tires_mapped = s.extra.tires_mapped;
        note_at("tpms_bar", t, at, from);
        // the temperatures are the pressures' own, in their order and from their input: they are replaced with them,
        // so an all-SNA frame, a frame without them (0x31F's pressures, in wheel order) or an API's pressures leave
        // none of the earlier ones (in the slots' order, maybe) beside them
        let field = "extra.tire_temp_c";
        to.extra.tire_temp_c = if input == Input::Smo { s.extra.tire_temp_c } else { [None; 4] };
        if to.extra.tire_temp_c.iter().any(Option::is_some) {
            note(field, at, from);
        } else {
            at.remove(field);
            from.remove(field);
        }
    }
    overlay_tire_batteries(to, s, at, from, input, order);
    // the less frequent values, kept as `extra.<name>`
    macro_rules! take_extra {
        ($($f:ident),*) => { $(
            let field = concat!("extra.", stringify!($f));
            if s.extra.$f.is_some()
                && let Some(t) = when(field, to.extra.$f.is_some(), to.extra.$f == s.extra.$f, at, from)
            {
                to.extra.$f = s.extra.$f;
                note_at(field, t, at, from);
            }
        )* };
    }
    macro_rules! take_extra_text {
        ($($f:ident),*) => { $(
            let field = concat!("extra.", stringify!($f));
            if s.extra.$f.is_some()
                && let Some(t) = when(field, to.extra.$f.is_some(), to.extra.$f == s.extra.$f, at, from)
            {
                to.extra.$f.clone_from(&s.extra.$f);
                note_at(field, t, at, from);
            }
        )* };
    }
    // the CAN-only readings ([`model::CAN_READINGS`]): each at the time its signal was received (held a few seconds,
    // it may be older than the sample); an SNA the car sent clears the kept one, at its own time; and the car's newer
    // CAN data leaves no reading more than [`model::CAN_READING_STALE_MS`] older than itself (the signal stopped:
    // the car's coolant or speeds are not what they were then; Sentry Six Manager shows none either). An API's
    // sample never says anything of them.
    macro_rules! take_can {
        ($($f:ident),*) => { $(
            let field = concat!("extra.", stringify!($f));
            let sent = s.extra.signal_ms.get(stringify!($f)).copied();
            let t = sent.unwrap_or(s.t_ms);
            if (s.extra.$f.is_some() || sent.is_some()) && newer(field, t, input, at, from, order) {
                to.extra.$f = s.extra.$f;
                note_at(field, t, at, from);
            } else if input == Input::Smo
                && to.extra.$f.is_some()
                && at.get(field).copied().unwrap_or(to.t_ms).saturating_add(model::CAN_READING_STALE_MS) < s.t_ms
            {
                to.extra.$f = None;
            }
        )* };
    }
    take_can!(
        battery_inlet_c,
        powertrain_inlet_c,
        rear_motor_kw,
        front_motor_kw,
        rear_motor_c,
        front_motor_c,
        rear_magnet_c,
        front_magnet_c,
        rear_inverter_c,
        front_inverter_c,
        charge_pin1_c,
        charge_pin2_c,
        charge_pin3_c,
        setpoint_left_c,
        setpoint_right_c,
        lv_dcdc_a,
        lv_dcdc_v,
        lv_battery_a,
        set_speed_kph,
        speed_limit_kph
    );
    // the four tyre temperatures were taken with the pressures above (SMO's alone: 0x219 is the only message with
    // them, in the pressures' order) and are cleared like a CAN-only reading when the car's newer CAN data leaves
    // them more than [`model::CAN_READING_STALE_MS`] behind. The Now shows them only beside SMO's own pressures
    {
        let field = "extra.tire_temp_c";
        if input == Input::Smo
            && to.extra.tire_temp_c.iter().any(Option::is_some)
            && at.get(field).copied().unwrap_or(to.t_ms).saturating_add(model::CAN_READING_STALE_MS) < s.t_ms
        {
            to.extra.tire_temp_c = [None; 4];
        }
    }
    // the pack's bricks ([`model::PackBricks`]): each brick and each temperature at its own time, the newer wins (so
    // an older log never moves one back); an SNA clears one at its time; and newer CAN data clears one more than
    // [`model::CAN_READING_STALE_MS`] older than itself, as above. SMO only: no API input sends them.
    if input == Input::Smo {
        if let Some(b) = s.extra.bricks.as_deref() {
            to.extra.bricks.get_or_insert_default().merge(b);
            if let Some(t) = to.extra.bricks.as_deref().and_then(model::PackBricks::newest_ms) {
                note_at("extra.bricks", t, at, from);
            }
        }
        if let Some(k) = to.extra.bricks.as_deref_mut() {
            k.age_out(s.t_ms);
        }
        // the thermal readings ([`model::Thermal`]) by the same rules
        if let Some(new) = s.extra.thermal.as_deref() {
            to.extra.thermal.get_or_insert_default().merge(new);
            if let Some(t) = to.extra.thermal.as_deref().and_then(model::Thermal::newest_ms) {
                note_at("extra.thermal", t, at, from);
            }
        }
        if let Some(k) = to.extra.thermal.as_deref_mut() {
            k.age_out(s.t_ms);
        }
    }
    take_extra_text!(
        paint,
        wheels,
        spoiler,
        roof,
        keep_climate,
        power_state,
        charge_status,
        charge_limit_source,
        trailer
    );
    take_extra!(
        right_hand_drive,
        heading_deg,
        sentry_mode,
        service_mode,
        service_mode_plus,
        display_on,
        accessory_power,
        parking_brake,
        tow_mode,
        lights_on,
        turn_left,
        turn_right,
        door_fl,
        door_fr,
        door_rl,
        door_rr,
        trunk_open,
        frunk_open,
        user_present,
        climate_on,
        preconditioning_cabin,
        preconditioning_battery,
        plugged_in,
        charge_port_open,
        charge_limit_pct,
        charge_current_request_a,
        charge_current_limit_a,
        charger_phases,
        time_to_full_min,
        tire_low,
        tire_recommended_front_bar,
        tire_recommended_rear_bar,
        energy_at_destination_kwh,
        navigating,
        update_installing,
        full_pack_kwh,
        buffer_kwh,
        energy_to_charge_kwh,
        bms_state,
        bms_hv_state,
        bms_charge_status,
        keep_warm,
        ptc_kw,
        battery_heating_active,
        waste_heat_type
    );
    note_ota_on(s, at, input);
    // a GPS heading of raw 0 or 1 ([`model::heading_near_north`]: 0° or 0.0078°) is one only while the car sends other
    // headings too (the sample builder's rule): one of SMO's held that a newer sample of the car's does not give again
    // goes (a Now kept from before that rule holds the 0 or 0.0078° of a car that sends nothing else); any other
    // heading, a few tenths of a degree from north too, is held as before
    let heading = "extra.heading_deg";
    if input == Input::Smo
        && s.extra.heading_deg.is_none()
        && to.extra.heading_deg.is_some_and(model::heading_near_north)
        && !from.contains_key(heading)
        && at.get(heading).is_none_or(|&k| k < s.t_ms)
    {
        to.extra.heading_deg = None;
        at.remove(heading);
    }
    // a recommended tyre pressure under [`timeline::MIN_RECOMMENDED_BAR`] is no reading (the raw 0 of a car with none
    // to give): one a Now kept from before that rule still holds goes, from whichever input it came
    for (rec, field) in [
        (&mut to.extra.tire_recommended_front_bar, "extra.tire_recommended_front_bar"),
        (&mut to.extra.tire_recommended_rear_bar, "extra.tire_recommended_rear_bar"),
    ] {
        if rec.is_some_and(|b| b < timeline::MIN_RECOMMENDED_BAR) {
            *rec = None;
            at.remove(field);
            from.remove(field);
        }
    }
}

/// The ids the window's new rows (`new_ids`, spans `new`) take: a row with the id of an old one keeps it; else the
/// first old row (`(id, start, end)`, oldest first) that it overlaps and no other row took (on any day: a start
/// may move across midnight); else its own.
pub(crate) fn carry_ids(old: &[(u64, u64, u64)], new_ids: &[u64], new: &[(u64, u64)]) -> Vec<u64> {
    let mut old: Vec<(u64, u64, u64)> = old.to_vec();
    old.sort_by_key(|o| (o.1, o.0));
    let mut taken: std::collections::HashSet<u64> =
        new_ids.iter().copied().filter(|id| old.iter().any(|o| o.0 == *id)).collect();
    let mut out = Vec::with_capacity(new_ids.len());
    for (&id, &(a, b)) in new_ids.iter().zip(new) {
        if old.iter().any(|o| o.0 == id) {
            out.push(id);
            continue;
        }
        // overlapping is enough: the other input may move the start across midnight
        let hit = old.iter().find(|o| !taken.contains(&o.0) && o.1 < b.max(a + 1) && a < o.2.max(o.1 + 1));
        match hit {
            Some(o) => {
                taken.insert(o.0);
                out.push(o.0);
            }
            None => out.push(id),
        }
    }
    out
}

#[cfg(test)]
mod carry_tests {
    use super::carry_ids;

    #[test]
    fn a_start_moved_across_midnight_keeps_the_id() {
        // 2026-01-02T00:00:00Z
        let d = 1_767_312_000_000;
        assert_eq!(carry_ids(&[(11, d + 20_000, d + 600_000)], &[22], &[(d - 10_000, d + 600_000)]), vec![11]);
        // no overlap: its own id
        assert_eq!(carry_ids(&[(11, d + 20_000, d + 600_000)], &[22], &[(d - 90_000, d - 30_000)]), vec![22]);
    }
}

#[cfg(test)]
mod noted_tests {
    use super::noted_after;

    const H: u64 = 3_600_000;

    /// Whether `t` lies in a span of `note`.
    fn noted(note: &[(u64, u64)], t: u64) -> bool {
        note.iter().any(|&(x, y)| x <= t && t < y)
    }

    /// A slice of a noted window that ends past the window's first span (before the window's end): the rest of the
    /// window is noted in the span's place, and the window is carried to the next pass only for that rest, never for
    /// the note's next span (built over the rest of a window worked out for another span, and crossed off whole
    /// once it reached that window's end, it was never built past it).
    #[test]
    fn a_slice_past_its_span_never_carries_its_window_to_the_next_span() {
        // (span, window's end, slice's end, the note's other span)
        for (span, to, end, other) in [
            // the next span begins after the window's end
            ((0, 10 * H), 20 * H, 12 * H, (40 * H, 50 * H)),
            // the next span reaches past the window's end
            ((0, 24 * H), 36 * H, 29 * H, (24 * H + 30 * 60_000, 48 * H)),
            // the slice ended inside the span
            ((0, 24 * H), 36 * H, 20 * H, (40 * H, 50 * H)),
            // and before it
            ((5 * H, 10 * H), 30 * H, 3 * H, (40 * H, 50 * H)),
        ] {
            let (left, carry) = noted_after(vec![span, other], span, end, to);
            // nothing of the span from the slice's end on (of the window, once the slice reached past the span), nor of
            // the other span, is crossed off
            let must = if end < span.1 { span.1 } else { to };
            for t in (end..must).step_by(600_000).chain((other.0..other.1).step_by(600_000)) {
                assert!(noted(&left, t), "{span:?} to {to}, slice to {end}: {t} left out of {left:?}");
            }
            // the window carried is the rest of this one's, for a span that lies in it
            if let Some(c) = carry {
                assert!(c.0 >= end && c.1 <= to, "{span:?} to {to}, slice to {end}: {c:?} carried over [{end}, {to})");
                assert_eq!(left.first(), Some(&c));
            }
        }
        // the window built to its end: the span crossed off, nothing carried
        let (left, carry) = noted_after(vec![(0, 10 * H), (40 * H, 50 * H)], (0, 10 * H), 20 * H, 20 * H);
        assert_eq!((left, carry), (vec![(40 * H, 50 * H)], None));
        // a slice inside the span: the rest of it carried, as before
        let (left, carry) = noted_after(vec![(0, 20 * H), (40 * H, 50 * H)], (0, 20 * H), 8 * H, 30 * H);
        assert_eq!((left, carry), (vec![(8 * H, 20 * H), (40 * H, 50 * H)], Some((8 * H, 20 * H))));
    }

    /// A window that reached over two noted spans and passed over one between them (its window would have made the
    /// window too long): built to its end, the two are crossed off and the one passed over is left whole, never
    /// crossed off unbuilt as lying between them; built in part, the rest is noted from the slice's end to the last
    /// one's end.
    #[test]
    fn a_window_crosses_off_only_the_noted_spans_it_reached_over() {
        use super::{join_spans, noted_after_by};
        let (first, passed, taken) = ((0, H), (3 * H, 4 * H), (6 * H, 7 * H));
        let note = vec![first, passed, taken, (40 * H, 41 * H)];
        let (left, carry) = noted_after_by(note.clone(), &[taken, first], 20 * H, 20 * H, join_spans);
        assert_eq!((left, carry), (vec![passed, (40 * H, 41 * H)], None));
        let (left, _) = noted_after_by(note, &[taken, first], 2 * H, 20 * H, join_spans);
        assert!(noted(&left, 3 * H + 1) && noted(&left, 6 * H + 1) && !noted(&left, H - 1), "{left:?}");
    }

    /// A window's plan is worked out again as something written to the car makes it stale, a few times at most per
    /// window however many slices it has (never once per slice, each reading all the rest of the window); never kept
    /// for another window, and kept while the window is carried on unchanged.
    #[test]
    fn a_windows_plan_is_worked_out_again_a_few_times_at_most() {
        use super::{KEEP_AFTER, replan};
        // none yet, or another window's: worked out
        assert!(replan(None, 5 * H, true, 0));
        assert!(replan(Some(4 * H), 5 * H, true, 7));
        // carried on unchanged: kept
        assert!(!replan(Some(5 * H), 5 * H, true, 1));
        // made stale between slices: worked out again, up to the cap, counted per window (not per slice)
        for n in 1..KEEP_AFTER {
            assert!(replan(Some(5 * H), 5 * H, false, n), "plan {n}");
        }
        assert!(!replan(Some(5 * H), 5 * H, false, KEEP_AFTER));
        assert!(!replan(Some(5 * H), 5 * H, false, KEEP_AFTER + 10));
    }

    /// The rest of a window built in slices, its window worked out again from the rows (something written to the car
    /// between two slices, or a restart), is built as the window's: from its start, to its end or further. Another
    /// span's window is its own.
    #[test]
    fn the_rest_of_a_window_built_in_slices_is_that_windows() {
        use super::window_going;
        // a window [5, 200) built in slices up to 50: its rest's window from the settled point there
        let slices = [(5 * H, 200 * H, 50 * H, 7, 7)];
        assert_eq!(window_going(&slices, 50 * H, 200 * H), (5 * H, 200 * H));
        // the rest's window ending sooner (a settled point found after the rest's span), or later (data came)
        assert_eq!(window_going(&slices, 48 * H, 120 * H), (5 * H, 200 * H));
        assert_eq!(window_going(&slices, 50 * H, 230 * H), (5 * H, 230 * H));
        // a window before the rest (a live log's in what is built), or after it, or one starting before the window
        assert_eq!(window_going(&slices, 20 * H, 30 * H), (20 * H, 30 * H));
        assert_eq!(window_going(&slices, 60 * H, 90 * H), (60 * H, 90 * H));
        assert_eq!(window_going(&slices, 2 * H, 90 * H), (2 * H, 90 * H));
        assert_eq!(window_going(&[], 50 * H, 200 * H), (50 * H, 200 * H));
    }

    /// The rest of a window built in slices, worked out again from the rows after each slice (something written to
    /// the car each time), is built on from where the rest starts: the window worked out again starts back at the
    /// window's start (the slice ended a minute in, at an idle point after its first log), and a piece from there
    /// ended there again, forever. The passes of [`Engine::rebuild_noted`] played out, a pass at most per settled
    /// point (a few dozen at most here, never without end).
    #[test]
    fn the_rest_of_a_window_worked_out_again_after_each_slice_is_built_to_its_end() {
        use super::{going_after, noted_after, rest_from, window_going};
        // the settled points of a window [5, 200): a slice from `from` ends at the first one after it
        let points = [5 * H + 60_000, 50 * H, 120 * H];
        let end_of = |from: u64| points.iter().copied().find(|&p| p > from).unwrap_or(200 * H);
        // the window of a span from `a` worked out from the rows: from the settled point before it (or the start)
        let window_of = |a: u64| (points.iter().copied().rev().find(|&p| p < a).unwrap_or(5 * H), 200 * H);
        let mut note = vec![(5 * H, 200 * H)];
        let mut slices: Vec<super::Going> = Vec::new();
        let mut passes = 0;
        while let Some(&(a, b)) = note.first() {
            passes += 1;
            assert!(passes <= 3 * points.len() + 3, "no end: still noted {note:?}, going {slices:?}");
            let (from, to) = window_of(a);
            let (start, to) = window_going(&slices, from, to);
            let from = rest_from(&slices, a, from, to);
            let end = end_of(from);
            assert!(end > from, "a piece [{from}, {end}) built nothing");
            note = noted_after(note, (a, b), end, to).0;
            going_after(&mut slices, start, from, end, to, passes as u64 + 1);
        }
        assert!(slices.is_empty(), "{slices:?}");
        // a span noted before the rest (a live log in what is built): its own window, from where it starts
        let slices = [(5 * H, 200 * H, 50 * H, 7, 7)];
        assert_eq!(rest_from(&slices, 50 * H, 5 * H, 200 * H), 50 * H);
        assert_eq!(rest_from(&slices, 40 * H, 30 * H, 200 * H), 30 * H);
        assert_eq!(rest_from(&slices, 60 * H, 60 * H, 200 * H), 60 * H);
        assert_eq!(rest_from(&[], 50 * H, 5 * H, 200 * H), 5 * H);
    }

    /// Another window's record of its rest is crossed off only where a piece built past the rest's start: a short
    /// window of an older span ending exactly where the rest starts (an idle cut point a slice ended at) leaves it,
    /// so the rest is still built as its window's, from its start. A record kept whose window the piece built some of
    /// takes the piece's stamp, so its build plans the window again (whatever the piece built is new data in it); as
    /// the stamp of its last build from its start too only where the piece held the window's start.
    #[test]
    fn a_window_ending_where_anothers_rest_starts_keeps_its_record() {
        use super::{going_after, window_going};
        let going = (5 * H, 200 * H, 50 * H, 7, 7);
        let stamped = (5 * H, 200 * H, 50 * H, 9, 7);
        // an older span's window [20, 50) built whole, ending at the rest's start: the record kept, stamped anew
        let mut slices = vec![going];
        going_after(&mut slices, 20 * H, 20 * H, 50 * H, 50 * H, 9);
        assert_eq!(slices, vec![stamped]);
        // so the rest's window, worked out again next pass, is the window's from its start
        assert_eq!(window_going(&slices, 49 * H, 120 * H), (5 * H, 200 * H));
        // a piece that built past the rest's start: done
        let mut slices = vec![going];
        going_after(&mut slices, 20 * H, 20 * H, 51 * H, 51 * H, 9);
        assert!(slices.is_empty());
        // a piece before the rest, or after it: kept, stamped anew (in the window); one outside the window as it was
        let mut slices = vec![going];
        going_after(&mut slices, 10 * H, 10 * H, 30 * H, 30 * H, 9);
        assert_eq!(slices, vec![stamped]);
        let mut slices = vec![going];
        going_after(&mut slices, 60 * H, 60 * H, 90 * H, 90 * H, 9);
        assert_eq!(slices, vec![stamped]);
        let mut slices = vec![going];
        going_after(&mut slices, 200 * H, 200 * H, 210 * H, 210 * H, 9);
        assert_eq!(slices, vec![going]);
        let mut slices = vec![going];
        going_after(&mut slices, H, H, 5 * H, 5 * H, 9);
        assert_eq!(slices, vec![going]);
        // a piece of another window that holds the window's start: built from its start again
        let mut slices = vec![going];
        going_after(&mut slices, 2 * H, 2 * H, 30 * H, 30 * H, 9);
        assert_eq!(slices, vec![(5 * H, 200 * H, 50 * H, 9, 9)]);
        // the window's own rest built in a further slice: replaced by the new rest (its last build from its start
        // kept), or done at its end
        let mut slices = vec![going];
        going_after(&mut slices, 5 * H, 50 * H, 100 * H, 200 * H, 9);
        assert_eq!(slices, vec![(5 * H, 200 * H, 100 * H, 9, 7)]);
        going_after(&mut slices, 5 * H, 100 * H, 200 * H, 200 * H, 9);
        assert!(slices.is_empty());
        // the window's first slice, or another build of it from its start: built from its start
        let mut slices = Vec::new();
        going_after(&mut slices, 5 * H, 5 * H, 50 * H, 200 * H, 9);
        assert_eq!(slices, vec![(5 * H, 200 * H, 50 * H, 9, 9)]);
        let mut slices = vec![going];
        going_after(&mut slices, 5 * H, 5 * H, 50 * H, 200 * H, 9);
        assert_eq!(slices, vec![(5 * H, 200 * H, 50 * H, 9, 9)]);
    }
}

#[cfg(test)]
mod plan_tests {
    use crate::records::{self, DAY_MS};
    use crate::{Engine, Options};
    use std::sync::Arc;
    use std::time::Duration;

    /// A made-up car's engine, with no data and no work of its own.
    fn engine() -> (Engine, model::CarId, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(model::Car {
                id: 0,
                name: "Plan".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let store = ingest::Store::new(data.join("can"), v);
        (Engine::new(db, store, Options::default()), car, dir)
    }

    /// A Now an older server dated ahead of the clock goes back to the car's newest data at its next look.
    #[test]
    fn a_now_stored_ahead_of_the_clock_goes_back_to_it() {
        let (e, car, _dir) = engine();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
        let t = crate::now_ms() / 1_000 * 1_000 - 60_000;
        let s = model::Sample { t_ms: t, outside_temp_c: Some(12.0), ..Default::default() };
        e.note_now_live(car, &[s], model::Input::Smo).unwrap();
        let stored = || e.inner.db.entry(car).unwrap().and_then(|x| x.summary.now).unwrap();
        let mut n = stored();
        assert_eq!(n.at_ms, t);
        n.at_ms = crate::now_ms() + 3 * 3_600_000;
        e.inner.db.set_now(n).unwrap();
        e.mend_now(car).unwrap();
        assert_eq!((stored().at_ms, stored().sample.outside_temp_c), (t, Some(12.0)));
    }

    /// A window noted to the end of time (an input's data that came during a full rebuild) is planned a slice at a
    /// time only as far as the car's data goes: cut a day apart up to u64::MAX, its cuts alone (~2e11) took all the
    /// memory there was.
    #[test]
    fn a_window_noted_to_the_end_of_time_is_planned_as_far_as_its_data() {
        let (e, car, _dir) = engine();
        // 2026-01-02T00:00:00Z
        let x = 1_767_312_000_000;
        for newest in [None, Some(x + 3 * DAY_MS + 5)] {
            let mut meta = records::meta(&e.inner.db, car).unwrap();
            meta.newest_ms = newest;
            records::put_meta(&e.inner.db, car, &meta).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let e2 = e.clone();
            std::thread::spawn(move || {
                tx.send(e2.plan_window(car, x, u64::MAX, false, &|| false).map(|p| p.is_some())).ok();
            });
            let got = rx.recv_timeout(Duration::from_secs(20));
            assert!(matches!(got, Ok(Ok(true))), "newest {newest:?}: {got:?}");
            assert_eq!(e.window_plans_for_tests(car).last(), Some(&(x, u64::MAX)));
        }
        // and the window's end as far as the data goes
        let mut meta = records::meta(&e.inner.db, car).unwrap();
        meta.newest_ms = Some(x + DAY_MS);
        assert_eq!(super::data_end(&meta, x, u64::MAX), x + DAY_MS + 1);
        assert_eq!(super::data_end(&meta, x, x + 10), x + 10);
        assert_eq!(super::data_end(&meta, x + 2 * DAY_MS, u64::MAX), x + 2 * DAY_MS);
        meta.newest_ms = None;
        assert_eq!(super::data_end(&meta, x, u64::MAX), x);
    }

    /// The rest of a window at the car's newest data, noted once a slice of it reached past its span, is worked out
    /// again (nothing carried: something was written to the car between, or the rest joined another span) to the
    /// window's own end, just past the newest data: noted to that end, it was worked out to a ms further, and the car's
    /// last state, asleep to the window's end, ended a ms later than when built whole or after every log.
    #[test]
    fn the_rest_of_a_window_at_the_newest_data_ends_where_the_window_does() {
        let (e, car, _dir) = engine();
        let h = 3_600_000;
        // 2026-01-02T00:00:00Z, the car's data to ten hours into the next day
        let x = 1_767_312_000_000;
        let newest = x + DAY_MS + 10 * h;
        let mut meta = records::meta(&e.inner.db, car).unwrap();
        (meta.first_ms, meta.newest_ms) = (Some(x), Some(newest));
        records::put_meta(&e.inner.db, car, &meta).unwrap();
        let span = (x, x + DAY_MS);
        let (_, to) = e.window_of(car, &meta, span.0, span.1).unwrap();
        assert_eq!(to, newest + 1, "the window to just past the newest data");
        // a slice of it ended two hours past its span; alone in the note, or with a later log's span after it
        let end = x + DAY_MS + 2 * h;
        for note in [vec![span], vec![span, (x + DAY_MS + 5 * h, newest)]] {
            let (left, _) = super::noted_after(note.clone(), span, end, to);
            let &(a, b) = left.first().unwrap();
            assert_eq!(a, end, "{note:?}: {left:?}");
            assert_eq!(e.window_of(car, &meta, a, b).unwrap().1, to, "{note:?}: the rest {left:?} past the window");
        }
    }
}

#[cfg(test)]
mod soc_tests {
    use super::{SOC_FALLBACK_AFTER_MS, overlay};
    use model::{Input, Sample, SocBasis};
    use std::collections::BTreeMap;

    /// The Now after each sample is laid over it in turn (input, sample), the way the pipeline lays a log's and the
    /// APIs': the battery % shown and the input it came from (none: SMO), at each step.
    fn steps(layers: &[(Input, Sample)]) -> Vec<(Option<f64>, Option<Input>)> {
        let (mut now, mut at, mut from) = (Sample::default(), BTreeMap::new(), BTreeMap::new());
        let order = model::SourceOrder::default();
        let mut out = Vec::new();
        for (input, s) in layers {
            overlay(&mut now, s, &mut at, &mut from, *input, &order);
            out.push((now.car_soc(), from.get("soc").copied()));
        }
        out
    }

    fn shown(layers: &[(Input, Sample)]) -> (Option<f64>, Option<Input>) {
        steps(layers).pop().unwrap_or_default()
    }

    fn can(t_ms: u64, soc: f64, basis: SocBasis) -> (Input, Sample) {
        (Input::Smo, Sample { t_ms, soc: Some(soc), soc_basis: Some(basis), ..Sample::default() })
    }

    fn api(input: Input, t_ms: u64, battery_level: f64) -> (Input, Sample) {
        (input, Sample { t_ms, soc: Some(battery_level), ..Sample::default() })
    }

    const MIN: u64 = 60_000;

    #[test]
    fn the_screen_percent_stays_through_the_estimate_and_newer_api_levels_that_come_in_turn() {
        // after a battery health test's charge: the screen shows 99 (UI_uSOE), the pack's energy over the pack it
        // measured again gives 93, and the API inputs send 80 (a stale level sent again with a new time) and 95, each
        // newer than the screen's newest second; over six minutes, in turn
        let mut layers = Vec::new();
        for k in 0..36u64 {
            let t = 1_000_000 + k * 10_000;
            layers.push(match k % 4 {
                0 => can(t, 99.0, SocBasis::Screen),
                1 => can(t + 1_000, 93.0, SocBasis::BmsEnergy),
                2 => api(Input::TeslamateLocal, t + 2_000, 80.0),
                _ => api(Input::TeslaApi, t + 3_000, 95.0),
            });
        }
        for (k, step) in steps(&layers).into_iter().enumerate() {
            assert_eq!(step, (Some(99.0), None), "step {k}");
        }
        // the estimate is kept apart, for the Now's own figures only
        let (mut now, mut at, mut from) = (Sample::default(), BTreeMap::new(), BTreeMap::new());
        for (input, s) in &layers {
            overlay(&mut now, s, &mut at, &mut from, *input, &model::SourceOrder::default());
        }
        assert_eq!((now.soc, now.extra.soc_estimate), (Some(99.0), Some(93.0)));
    }

    #[test]
    fn an_api_level_shows_only_once_the_screen_has_been_silent_ten_minutes_and_the_screen_takes_over_again() {
        assert_eq!(SOC_FALLBACK_AFTER_MS, 10 * MIN);
        let t0 = 10_000_000;
        let quiet = t0 + SOC_FALLBACK_AFTER_MS;
        // the CAN went silent at t0; the API's level 9 minutes later does not show, one after 10 minutes does
        assert_eq!(shown(&[can(t0, 71.0, SocBasis::Screen), api(Input::TeslaApi, t0 + 9 * MIN, 70.0)]).0, Some(71.0));
        let layers = [
            can(t0, 71.0, SocBasis::Screen),
            api(Input::TeslaApi, t0 + 9 * MIN, 70.0),
            api(Input::TeslaApi, quiet + 1_000, 69.0),
        ];
        assert_eq!(shown(&layers), (Some(69.0), Some(Input::TeslaApi)));
        // the screen back: its figure at once, though the API sent one just before it
        let mut back = layers.to_vec();
        back.push(api(Input::TeslaApi, quiet + 60_000, 68.0));
        back.push(can(quiet + 61_000, 67.0, SocBasis::Screen));
        assert_eq!(shown(&back), (Some(67.0), None));
        // an old log's screen figure that comes late does not push out the API's level of long after it
        assert_eq!(
            shown(&[api(Input::TeslaApi, t0 + 60 * MIN, 50.0), can(t0, 71.0, SocBasis::Screen)]),
            (Some(50.0), Some(Input::TeslaApi))
        );
        // ... though one of just before it does (the API's times lag behind the car)
        assert_eq!(shown(&[api(Input::TeslaApi, t0 + 5 * MIN, 50.0), can(t0, 71.0, SocBasis::Screen)]).0, Some(71.0));
    }

    #[test]
    fn the_estimate_alone_is_never_the_battery_percent() {
        // computed only (no screen figure, no API input ever): no battery % at all, the UI shows "—" (this used to
        // show the computed % where nothing else was; the battery % is the car's own figure alone now)
        let layers = [
            can(10_000, 93.0, SocBasis::BmsEnergy),
            can(11_000, 93.0, SocBasis::RatedRange),
            can(12_000, 0.0, SocBasis::BmsEnergy),
        ];
        for step in steps(&layers) {
            assert_eq!(step, (None, None));
        }
        // an estimate after the screen's figure leaves the screen's, however much newer
        assert_eq!(
            shown(&[can(10_000, 4.7, SocBasis::Screen), can(10_000 + 60 * MIN, 0.0, SocBasis::BmsEnergy)]).0,
            Some(4.7)
        );
        // an API level, older or newer than the estimate, is shown
        assert_eq!(shown(&[can(20_000, 0.0, SocBasis::BmsEnergy), api(Input::TeslaApi, 10_000, 5.0)]).0, Some(5.0));
        assert_eq!(shown(&[api(Input::TeslaApi, 10_000, 5.0), can(20_000, 0.0, SocBasis::RatedRange)]).0, Some(5.0));
        // a Now kept from before with an estimate as its %: not shown, and any figure of the car's replaces it
        let mut now = Sample { soc: Some(80.0), soc_basis: Some(SocBasis::RatedRange), ..Sample::default() };
        assert_eq!(now.car_soc(), None);
        let mut at = BTreeMap::from([("soc".to_string(), 50 * MIN)]);
        let (input, s) = api(Input::TeslafiApi, 10_000, 99.0);
        overlay(&mut now, &s, &mut at, &mut BTreeMap::new(), input, &model::SourceOrder::default());
        assert_eq!(now.car_soc(), Some(99.0));
    }

    #[test]
    fn the_screen_percent_is_shown_where_the_computed_one_is_inside_the_buffer() {
        // SOCUI292 reads 4.7 while the pack's energy is inside the buffer (computed 0 %): 4.7, which the UI rounds to 5
        let (soc, from) = shown(&[can(10_000, 4.7, SocBasis::Screen), can(11_000, 0.0, SocBasis::BmsEnergy)]);
        assert_eq!((soc, from), (Some(4.7), None));
        let (soc, _) = shown(&[can(10_000, 0.0, SocBasis::BmsEnergy), can(11_000, 4.7, SocBasis::Screen)]);
        assert_eq!(soc, Some(4.7));
    }

    /// The battery % and the usable % of the Now after the samples are laid over it in turn.
    fn pair(layers: &[(Input, Sample)]) -> (Option<f64>, Option<f64>) {
        let (mut now, mut at, mut from) = (Sample::default(), BTreeMap::new(), BTreeMap::new());
        for (input, s) in layers {
            overlay(&mut now, s, &mut at, &mut from, *input, &model::SourceOrder::default());
        }
        (now.car_soc(), now.extra.usable_soc)
    }

    /// The sample with a usable % too.
    fn with((input, mut s): (Input, Sample), usable: f64) -> (Input, Sample) {
        s.extra.usable_soc = Some(usable);
        (input, s)
    }

    #[test]
    fn an_api_usable_percent_never_stands_over_the_cars_own_newer_battery_percent() {
        // a car whose CAN gives no usable %: the API read 41 and 40 usable, then its polls stopped while the car
        // charged (the pages show the usable % first, so they would have stayed at 40)
        let t = 10_000_000;
        let read = with(api(Input::TeslaApi, t, 41.0), 40.0);
        assert_eq!(pair(std::slice::from_ref(&read)), (Some(41.0), Some(40.0)));
        let smo = can(t + MIN, 45.0, SocBasis::Screen);
        assert_eq!(pair(&[read.clone(), smo.clone()]), (Some(45.0), None));
        // an API reading after it, while the car's own figure still stands
        let again = with(api(Input::TeslaApi, t + 2 * MIN, 46.0), 45.0);
        assert_eq!(pair(&[read.clone(), smo.clone(), again]), (Some(45.0), None));
        // the car silent for ten minutes: both are the API's
        let later = with(api(Input::TeslaApi, t + 12 * MIN, 50.0), 49.0);
        assert_eq!(pair(&[read, smo, later]), (Some(50.0), Some(49.0)));
    }

    #[test]
    fn a_usable_percent_the_battery_percent_fell_below_goes() {
        let t = 10_000_000;
        let cold = with(can(t, 80.0, SocBasis::Screen), 78.0);
        assert_eq!(pair(&[cold.clone(), can(t + MIN, 79.0, SocBasis::Screen)]), (Some(79.0), Some(78.0)));
        assert_eq!(pair(&[cold, can(t + 5 * MIN, 72.0, SocBasis::Screen)]), (Some(72.0), None));
    }

    #[test]
    fn among_the_api_inputs_the_newer_level_wins_in_the_cars_order() {
        // with no screen figure: TeslaFi's newer level replaces the Tesla API's once a minute has passed
        let a = api(Input::TeslaApi, 10_000, 60.0);
        assert_eq!(shown(&[a.clone(), api(Input::TeslafiApi, 40_000, 61.0)]).0, Some(60.0));
        assert_eq!(shown(&[a, api(Input::TeslafiApi, 80_000, 61.0)]), (Some(61.0), Some(Input::TeslafiApi)));
    }
}

#[cfg(test)]
mod held_tests {
    use super::overlay;
    use model::{Input, Sample};
    use std::collections::BTreeMap;

    /// A Now (`now`, with when each value was recorded in `at`) after the samples are laid over it in turn.
    fn laid(now: &mut Sample, at: &mut BTreeMap<String, u64>, layers: &[(Input, Sample)]) -> BTreeMap<String, Input> {
        let mut from = BTreeMap::new();
        laid_in(now, at, &mut from, &model::SourceOrder::default(), layers);
        from
    }

    /// As [`laid`], with the car's own order of inputs and what the Now kept of which input sent each value.
    fn laid_in(
        now: &mut Sample,
        at: &mut BTreeMap<String, u64>,
        from: &mut BTreeMap<String, Input>,
        order: &model::SourceOrder,
        layers: &[(Input, Sample)],
    ) {
        for (input, s) in layers {
            overlay(now, s, at, from, *input, order);
        }
    }

    #[test]
    fn a_kept_recommended_pressure_of_0_goes_and_a_real_one_stays() {
        // a Now kept from before raw 0 was no reading: 0 bar front and rear
        let mut now = Sample::default();
        now.extra.tire_recommended_front_bar = Some(0.0);
        now.extra.tire_recommended_rear_bar = Some(0.0);
        let mut at = BTreeMap::from([
            ("extra.tire_recommended_front_bar".to_string(), 1_000),
            ("extra.tire_recommended_rear_bar".to_string(), 1_000),
        ]);
        // the car's next sample, which has none (raw 0 is no reading now)
        laid(&mut now, &mut at, &[(Input::Smo, Sample { t_ms: 2_000, speed_kmh: Some(0.0), ..Sample::default() })]);
        assert_eq!((now.extra.tire_recommended_front_bar, now.extra.tire_recommended_rear_bar), (None, None));
        assert!(!at.contains_key("extra.tire_recommended_front_bar"));
        // a real one is kept as before, held through samples without it
        let mut s = Sample { t_ms: 3_000, ..Sample::default() };
        s.extra.tire_recommended_front_bar = Some(2.9);
        s.extra.tire_recommended_rear_bar = Some(3.1);
        laid(&mut now, &mut at, &[(Input::Smo, s), (Input::Smo, Sample { t_ms: 4_000, ..Sample::default() })]);
        assert_eq!((now.extra.tire_recommended_front_bar, now.extra.tire_recommended_rear_bar), (Some(2.9), Some(3.1)));
    }

    fn heading(t_ms: u64, deg: Option<f64>) -> Sample {
        let mut s = Sample { t_ms, ..Sample::default() };
        s.extra.heading_deg = deg;
        s
    }

    #[test]
    fn a_kept_heading_of_0_goes_unless_the_car_gives_it_again() {
        // a Now kept from before: the 0 of a car that sends no other heading
        let mut now = heading(1_000, Some(0.0));
        let mut at = BTreeMap::from([("extra.heading_deg".to_string(), 1_000)]);
        laid(&mut now, &mut at, &[(Input::Smo, heading(2_000, None))]);
        assert_eq!(now.extra.heading_deg, None);
        // the raw 1 (0.0078°) of such a car, held after its drive: goes too; a real heading a few tenths either side
        // of north is held as any other
        for (deg, held) in [(0.007_812_5, None), (0.3, Some(0.3)), (359.6, Some(359.6))] {
            let mut kept = heading(1_000, Some(deg));
            let mut kept_at = BTreeMap::from([("extra.heading_deg".to_string(), 1_000)]);
            laid(&mut kept, &mut kept_at, &[(Input::Smo, heading(2_000, None))]);
            assert_eq!(kept.extra.heading_deg, held, "{deg}");
        }
        // due north from a car that sends headings: given again by each sample, kept
        laid(&mut now, &mut at, &[(Input::Smo, heading(3_000, Some(359.6))), (Input::Smo, heading(4_000, Some(0.0)))]);
        assert_eq!(now.extra.heading_deg, Some(0.0));
        // an older log's sample without it leaves it
        laid(&mut now, &mut at, &[(Input::Smo, heading(500, None))]);
        assert_eq!(now.extra.heading_deg, Some(0.0));
        // any other heading is held through samples without one, as before
        laid(&mut now, &mut at, &[(Input::Smo, heading(5_000, Some(87.0))), (Input::Smo, heading(6_000, None))]);
        assert_eq!(now.extra.heading_deg, Some(87.0));
        // an API input's 0 stays
        let mut now = Sample::default();
        let mut at = BTreeMap::new();
        laid(&mut now, &mut at, &[(Input::TeslaApi, heading(1_000, Some(0.0))), (Input::Smo, heading(2_000, None))]);
        assert_eq!(now.extra.heading_deg, Some(0.0));
    }

    fn ranges(t_ms: u64, rated: Option<f64>, ideal: Option<f64>) -> Sample {
        Sample { t_ms, range_km: rated, ideal_range_km: ideal, ..Sample::default() }
    }

    #[test]
    fn a_kept_can_ideal_range_goes_with_the_next_rated_range_that_has_none() {
        // a Now kept from before: a Model 3/Y's UI_idealRange counter (393 km) beside its rated range
        let mut now = ranges(1_000, Some(320.0), Some(393.0));
        let mut at = BTreeMap::from([("range_km".to_string(), 1_000), ("ideal_range_km".to_string(), 1_000)]);
        // a sample of the car's without its rated range (another message): the ideal range is held
        laid(&mut now, &mut at, &[(Input::Smo, Sample { t_ms: 2_000, speed_kmh: Some(0.0), ..Sample::default() })]);
        assert_eq!(now.ideal_range_km, Some(393.0));
        // the car's next rated range, with no ideal range beside it: none held
        laid(&mut now, &mut at, &[(Input::Smo, ranges(3_000, Some(319.0), None))]);
        assert_eq!((now.range_km, now.ideal_range_km), (Some(319.0), None));
        assert!(!at.contains_key("ideal_range_km"));
        // a legacy car's ideal range beside its rated range is kept
        laid(&mut now, &mut at, &[(Input::Smo, ranges(4_000, Some(319.0), Some(330.0)))]);
        assert_eq!(now.ideal_range_km, Some(330.0));
        // an API input's ideal range stays through the car's rated ranges
        let mut now = Sample::default();
        let mut at = BTreeMap::new();
        let from = laid(
            &mut now,
            &mut at,
            &[
                (Input::TeslaApi, ranges(1_000, Some(320.0), Some(330.0))),
                (Input::Smo, ranges(2_000, Some(319.0), None)),
            ],
        );
        assert_eq!(now.ideal_range_km, Some(330.0), "{from:?}");
        // an older log's sample, whose rated range is not taken, leaves the ideal range held
        let mut now = ranges(5_000, Some(320.0), Some(330.0));
        let mut at = BTreeMap::from([("range_km".to_string(), 5_000), ("ideal_range_km".to_string(), 5_000)]);
        laid(&mut now, &mut at, &[(Input::Smo, ranges(1_000, Some(300.0), None))]);
        assert_eq!((now.range_km, now.ideal_range_km), (Some(320.0), Some(330.0)));
    }

    #[test]
    fn a_kept_can_ideal_range_goes_also_where_an_api_input_ranks_first_for_the_range() {
        // the car's order puts the Tesla API first: its rated range is the one the Now shows, and SMO's is not taken
        let order: model::SourceOrder =
            serde_json::from_str(r#"["tesla_api","smo","teslafi_api","teslamate_local"]"#).expect("an order");
        // a Now kept from before: the Tesla API's rated range (it gives no ideal one) beside SMO's UI_idealRange
        // counter (393 km)
        let mut now = ranges(1_000, Some(320.0), Some(393.0));
        let mut at = BTreeMap::from([("range_km".to_string(), 1_000), ("ideal_range_km".to_string(), 1_000)]);
        let mut from = BTreeMap::from([("range_km".to_string(), Input::TeslaApi)]);
        laid_in(&mut now, &mut at, &mut from, &order, &[(Input::Smo, ranges(2_000, Some(319.0), None))]);
        assert_eq!(now.ideal_range_km, None, "{from:?}");
        assert!(!at.contains_key("ideal_range_km"));
        // the Tesla API's ideal range, once it gives one, stays through SMO's samples
        laid_in(
            &mut now,
            &mut at,
            &mut from,
            &order,
            &[
                (Input::TeslaApi, ranges(3_000, Some(318.0), Some(330.0))),
                (Input::Smo, ranges(4_000, Some(317.0), None)),
            ],
        );
        assert_eq!(now.ideal_range_km, Some(330.0), "{from:?}");
    }
}
