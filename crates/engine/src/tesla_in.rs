//! The Tesla API and TeslaFi's API as live inputs beside SMO. The `tesla` crate's poller hands the engine what it
//! read ([`TeslaSink`]), the `teslafi` crate's what TeslaFi polled ([`TeslafiSink`]); the engine keeps each apart from
//! SMO's data (its own sample stream, `tesla-api` or `teslafi-api`, and its own state spans) and builds the timeline
//! from all of them at once ([`timeline::fuse_ordered`]): one drive seen by several inputs is one row naming them, the
//! inputs winning in the car's `source_order` (by default SMO's values where it has them, then the Tesla API's, then
//! TeslaFi's, then the local TeslaMate's), each filling what the one above did not send or the time it was offline. TeslaFi's samples go through the same steps as the Tesla API's, below; only its
//! values beside the samples (1, 3) are not taken (TeslaFi's software version and settings are left to the Tesla API
//! and SMO), but for the values no CAN message carries (3, below).
//!
//! 1. **Stored first** ([`Engine::api_points`], in the background): the samples to the car's `tesla-api` stream, what
//!    the API saw of the car's state to day records, the span noted as waiting to be built, the car's Now.
//! 2. **Built** at most every [`crate::Options::api_rebuild_ms`] per car (a car polled every half minute, or streaming
//!    while driving, is not rebuilt for every reading): the windows the new data falls in, through the same rebuild a
//!    late SMO log uses. Imported rows are never touched.
//! 3. **Values beside the samples** ([`Engine::api_meta`], kept per input): the software version (a change is an
//!    update row naming the input), the car's build (trim, paint, wheels: `config` with source `tesla_api`), the
//!    charge limit and the car's flags for Now. Local TeslaMate hands on only the energy added and the estimated
//!    range this way ([`TeslamateLocalSink`]); its values carry its own input.
//!    The values no CAN message carries (lock, windows, update, route ...) are kept from both inputs (TeslaFi's:
//!    [`Engine::teslafi_off_can`]) and fused into the car's Now when it is read ([`crate::query::now::off_can_now`]).
//!
//! A car for a Tesla vehicle is one an admin picked ([`Engine::suggest_car`] names the one car with the same VIN
//! prefix), or a new one ([`Engine::api_new_car`]). Restart-safe: what is stored and not built yet is built on the
//! next start.

use crate::pipeline::{MOVING_KMH, NEW_CAR_NAME, merge_points, name_from_vin};
use crate::records;
use crate::{Engine, Event, Result, Work, lock, now_ms};
use db::UpdateRow;
use model::{Car, CarId, Gear, Input, Inputs, Sample, Source, Stream, Update, VinInfo};
use timeline::{ApiSpan, ApiState};

/// API samples this close are one stretch the car was seen awake in (ms): polled every minute while parked.
const SEEN_JOIN_MS: u64 = 150_000;

/// SMO's newest log came this recently: SMO is live for the car (ms).
pub const SMO_LIVE_MS: u64 = 5 * 60_000;

/// How far before a read of the local TeslaMate's samples the newest battery % stored is looked for
/// ([`Engine::teslamate_points`]): a % carried after a longer quiet than this is judged within the read alone.
pub const TESLAMATE_LOOK_BACK_MS: u64 = 2 * 86_400_000;

/// What the poller saw of the car's state, as the timeline takes it.
pub fn span_of(f: &tesla::ApiFact) -> ApiSpan {
    let state = match f.state {
        tesla::ApiState::Online => ApiState::Online,
        tesla::ApiState::Asleep => ApiState::Asleep,
        tesla::ApiState::Offline => ApiState::Offline,
    };
    // one look counts for its second (the input is named when the spans are read: each input keeps its own)
    ApiSpan {
        start_ms: f.start_ms,
        end_ms: f.end_ms.max(f.start_ms.saturating_add(1000)),
        state,
        data: false,
        inputs: Inputs::NONE,
    }
}

/// The API's samples as the timeline takes them: on whole seconds, one per second, and parked when the car answered
/// with no gear and no speed (the API sends no gear while parked), or with no gear while charging and not clearly
/// moving.
/// [`normalize`] for the live fast path.
pub(crate) fn normalized(samples: Vec<Sample>) -> Vec<Sample> {
    normalize(samples)
}

fn normalize(mut samples: Vec<Sample>) -> Vec<Sample> {
    for s in &mut samples {
        s.t_ms -= s.t_ms % 1000;
        // (a Tesla can't leave P while it charges: a charging sample with no gear is in P when its speed says the car
        // is not clearly moving, a TeslaFi blank shift with a whole mph, or TeslaMate's empty shift beside its last
        // speed carried; one clearly moving is a sample made between two messages, a new speed beside the old charge)
        let still = s.speed_kmh.is_none() && (s.lat.is_some() || s.odometer_km.is_some());
        let parked_charging = s.charging == Some(true) && s.speed_kmh.is_none_or(|v| v.abs() <= MOVING_KMH);
        if s.gear.is_none() && (still || parked_charging) {
            s.gear = Some(Gear::P);
        }
    }
    samples.sort_by_key(|s| s.t_ms);
    let mut out: Vec<Sample> = Vec::with_capacity(samples.len());
    for s in samples {
        match out.last_mut() {
            Some(l) if l.t_ms == s.t_ms => *l = s,
            _ => out.push(s),
        }
    }
    out
}

/// The stretches the API's samples show the car awake in (its values came).
fn seen(samples: &[Sample]) -> Vec<ApiSpan> {
    let mut out: Vec<ApiSpan> = Vec::new();
    for s in samples {
        let end = s.t_ms + 1000;
        match out.last_mut() {
            Some(l) if s.t_ms <= l.end_ms.saturating_add(SEEN_JOIN_MS) => l.end_ms = l.end_ms.max(end),
            _ => out.push(ApiSpan {
                start_ms: s.t_ms,
                end_ms: end,
                state: ApiState::Online,
                data: true,
                inputs: Inputs::NONE,
            }),
        }
    }
    out
}

/// Told when a Tesla account's state changes (it needs a new sign-in, Tesla refuses it): the web side writes the
/// audit entry and the notice.
pub type AccountHook = std::sync::Arc<dyn Fn(&tesla::Account) + Send + Sync>;

/// Told when Tesla starts limiting an account's requests (a 429), with when the next try is: the web side writes the
/// audit entry and the notice.
pub type RateLimitHook = std::sync::Arc<dyn Fn(&tesla::Account, u64) + Send + Sync>;

/// The engine as the `tesla` crate's poller sees it.
#[derive(Clone)]
pub struct TeslaSink {
    pub engine: Engine,
    pub on_account: Option<AccountHook>,
    pub on_rate_limit: Option<RateLimitHook>,
}

impl TeslaSink {
    pub fn new(engine: Engine) -> TeslaSink {
        TeslaSink { engine, on_account: None, on_rate_limit: None }
    }
}

impl tesla::Sink for TeslaSink {
    fn new_car(&self, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car(car).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn points(
        &self,
        car: CarId,
        samples: &[Sample],
        facts: &[tesla::ApiFact],
    ) -> std::result::Result<(), tesla::SinkError> {
        self.engine.api_points(car, samples.to_vec(), facts.iter().map(span_of).collect());
        Ok(())
    }

    fn meta(&self, car: CarId, meta: &tesla::ApiMeta) -> std::result::Result<(), tesla::SinkError> {
        self.engine.api_meta(Input::TeslaApi, car, meta.clone());
        Ok(())
    }

    fn account_changed(&self, account: &tesla::Account) {
        if let Some(h) = &self.on_account {
            h(account);
        }
    }

    fn rate_limited(&self, account: &tesla::Account, until_ms: u64) {
        if let Some(h) = &self.on_rate_limit {
            h(account, until_ms);
        }
    }

    fn invoices(&self, found: &[tesla::invoices::Found]) -> std::result::Result<u64, tesla::SinkError> {
        let sessions: Vec<crate::invoices::Session> = found.iter().map(session_of).collect();
        self.engine.invoice_upsert(&sessions).map(|u| u.new).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn invoice_known(&self, key: &str) -> bool {
        self.engine.invoice_known(key).unwrap_or(false)
    }

    fn invoice_pdfs_wanted(&self, account: &str) -> Vec<(String, String, Option<String>)> {
        self.engine.invoice_pdfs_wanted("tesla", account).unwrap_or_default()
    }

    fn invoice_pdf(&self, key: &str, pdf: &[u8]) -> std::result::Result<bool, tesla::SinkError> {
        self.engine.invoice_put_pdf(key, pdf).map_err(|e| tesla::SinkError(e.to_string()))
    }
}

/// A session the Tesla API input read, as the engine keeps it (no VIN).
fn session_of(f: &tesla::invoices::Found) -> crate::invoices::Session {
    let s = &f.session;
    crate::invoices::Session {
        key: f.key.clone(),
        source: if f.key.starts_with("teslafi-") { "teslafi" } else { "tesla" }.into(),
        account: f.account.clone(),
        vehicle: f.vehicle.clone(),
        car: f.car,
        invoice_id: s.invoice_id.clone(),
        invoice_name: s.invoice_name.clone(),
        site: s.site.clone(),
        lat: s.lat,
        lon: s.lon,
        country_code: s.country_code.clone(),
        start_ms: s.start_ms,
        end_ms: s.end_ms,
        total: s.total,
        currency: s.currency.clone(),
        kwh_billed: s.kwh_billed,
        minutes_billed: s.minutes_billed,
        fees: s
            .fees
            .iter()
            .map(|x| crate::invoices::Fee {
                kind: x.kind.clone(),
                amount: x.amount,
                rate: x.rate,
                usage: x.usage,
                unit: x.unit.clone(),
            })
            .collect(),
        first_seen_ms: 0,
        updated_ms: 0,
        pdf: false,
        pdf_bytes: 0,
    }
}

/// Told when a TeslaFi account's state changes (TeslaFi refuses its token): the web side writes the audit entry
/// and the notice.
pub type TeslafiHook = std::sync::Arc<dyn Fn(&teslafi::Account) + Send + Sync>;

/// Told when TeslaFi starts limiting an account's requests (a 429), with when the next try is: the web side writes
/// the audit entry and the notice.
pub type TeslafiRateLimitHook = std::sync::Arc<dyn Fn(&teslafi::Account, u64) + Send + Sync>;

/// The engine as the `teslafi` crate's poller sees it.
#[derive(Clone)]
pub struct TeslafiSink {
    pub engine: Engine,
    pub on_account: Option<TeslafiHook>,
    pub on_rate_limit: Option<TeslafiRateLimitHook>,
}

impl TeslafiSink {
    pub fn new(engine: Engine) -> TeslafiSink {
        TeslafiSink { engine, on_account: None, on_rate_limit: None }
    }
}

impl teslafi::Sink for TeslafiSink {
    fn new_car(&self, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car_for(car, Input::TeslafiApi).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn points(
        &self,
        car: CarId,
        samples: &[Sample],
        facts: &[tesla::ApiFact],
    ) -> std::result::Result<(), tesla::SinkError> {
        self.engine.feed_points(Input::TeslafiApi, car, samples.to_vec(), facts.iter().map(span_of).collect());
        Ok(())
    }

    fn off_can(&self, car: CarId, at_ms: u64, values: &model::OffCan) -> std::result::Result<(), tesla::SinkError> {
        self.engine.off_can(Input::TeslafiApi, car, at_ms, values.clone());
        Ok(())
    }

    fn account_changed(&self, account: &teslafi::Account) {
        if let Some(h) = &self.on_account {
            h(account);
        }
    }

    fn rate_limited(&self, account: &teslafi::Account, until_ms: u64) {
        if let Some(h) = &self.on_rate_limit {
            h(account, until_ms);
        }
    }

    fn invoices(&self, found: &[tesla::invoices::Found]) -> std::result::Result<u64, tesla::SinkError> {
        let sessions: Vec<crate::invoices::Session> = found.iter().map(session_of).collect();
        self.engine.invoice_upsert(&sessions).map(|u| u.new).map_err(|e| tesla::SinkError(e.to_string()))
    }
}

/// Told when local TeslaMate's settings or status change (a connection refused, a password refused, a pin that does
/// not match, the broker gone quiet, a catch-up failed, and each of those ending), with its status now: the web side
/// writes the audit entry and the notice.
pub type TeslamateLocalHook = std::sync::Arc<dyn Fn(&tmlocal::Status) + Send + Sync>;

/// The engine as the `tmlocal` crate (the owner's own TeslaMate) sees it.
#[derive(Clone)]
pub struct TeslamateLocalSink {
    pub engine: Engine,
    pub on_change: Option<TeslamateLocalHook>,
}

impl TeslamateLocalSink {
    pub fn new(engine: Engine) -> TeslamateLocalSink {
        TeslamateLocalSink { engine, on_change: None }
    }
}

impl tmlocal::Sink for TeslamateLocalSink {
    fn stored_soc(&self, car: CarId) -> (Option<f64>, Option<f64>) {
        Engine::teslamate_newest_soc(self.engine.db(), car, now_ms() + 1).unwrap_or_default()
    }

    fn new_car(&self, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car_for(car, Input::TeslamateLocal).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn points(
        &self,
        car: CarId,
        samples: &[Sample],
        facts: &[tesla::ApiFact],
    ) -> std::result::Result<(), tesla::SinkError> {
        self.engine.feed_points(Input::TeslamateLocal, car, samples.to_vec(), facts.iter().map(span_of).collect());
        Ok(())
    }

    fn catch_up(
        &self,
        dump: &std::path::Path,
        cars: &[(i64, CarId)],
    ) -> std::result::Result<tmlocal::catchup::Counts, tesla::SinkError> {
        self.engine.teslamate_local_catch_up(dump, cars).map_err(|e| tesla::SinkError(e.to_string()))
    }

    /// A writer of the engine ([`Engine::hold_writer`]): a stop waits for the catch-up's writes around its import.
    fn hold(&self) -> Option<tmlocal::Hold> {
        self.engine.hold_writer().map(|h| Box::new(h) as tmlocal::Hold)
    }

    /// TeslaMate's values no CAN message carries (lock, version, update, schedule, windows, route), and the energy
    /// added by the charge under way and the estimated range, all tagged as local TeslaMate's. The rest of what it
    /// maps into the `ApiMeta` (its version text, its name) is left out there: the version is in the values no CAN
    /// message carries, and the name is the admin's match.
    fn meta(&self, car: CarId, meta: &tesla::ApiMeta) {
        self.engine.off_can(Input::TeslamateLocal, car, meta.at_ms, meta.off_can.clone());
        if meta.charge_energy_added_kwh.is_some() || meta.est_range_km.is_some() {
            let kept = tesla::ApiMeta {
                at_ms: meta.at_ms,
                charge_energy_added_kwh: meta.charge_energy_added_kwh,
                est_range_km: meta.est_range_km,
                ..tesla::ApiMeta::default()
            };
            self.engine.api_meta(Input::TeslamateLocal, car, kept);
        }
    }

    fn changed(&self, status: &tmlocal::Status) {
        if let Some(h) = &self.on_change {
            h(status);
        }
    }
}

/// An API input's samples and what it saw, waiting to be stored ([`crate::Inner::api_told`]).
pub(crate) struct ApiData {
    input: Input,
    samples: Vec<Sample>,
    facts: Vec<ApiSpan>,
}

impl Engine {
    /// The Tesla API's samples and what it saw of the car's state: stored and built into the timeline in the
    /// background; returns at once.
    pub fn api_points(&self, car: CarId, samples: Vec<Sample>, facts: Vec<ApiSpan>) {
        self.feed_points(Input::TeslaApi, car, samples, facts);
    }

    /// An API input's samples and what it saw of the car's state (`input`: the Tesla API or TeslaFi's): stored and
    /// built into the timeline in the background; returns at once.
    pub fn feed_points(&self, input: Input, car: CarId, samples: Vec<Sample>, facts: Vec<ApiSpan>) {
        // (a sold car's live inputs are left alone: its history stays as it was)
        if (samples.is_empty() && facts.is_empty()) || input == Input::Smo || crate::query::fleet::is_sold(self, car) {
            return;
        }
        // the car's Now at once (the fast path), the history in the background
        self.live_points(input, car, &samples);
        // (queued before the work goes out, in the order fed: see `api_told`)
        lock(&self.inner.api_told).entry(car).or_default().push_back(ApiData { input, samples, facts });
        self.send(Work::ApiData { input, car });
    }

    /// Whether the Tesla API sent the car's data in the last few minutes.
    pub fn tesla_api_live(&self, car: CarId) -> bool {
        records::meta(&self.inner.db, car)
            .ok()
            .and_then(|m| m.api_received_ms)
            .is_some_and(|t| now_ms().saturating_sub(t) <= SMO_LIVE_MS)
    }

    /// An API input's values beside its samples (`input`: the Tesla API, or local TeslaMate's energy added and
    /// estimated range): kept in the background, apart per input, so each value names the input it came from;
    /// returns at once.
    pub fn api_meta(&self, input: Input, car: CarId, meta: tesla::ApiMeta) {
        if input == Input::Smo || crate::query::fleet::is_sold(self, car) {
            return;
        }
        self.live_meta(input, car, &meta);
        self.send(Work::ApiMeta { input, car, meta: Box::new(meta) });
    }

    /// TeslaFi's values no CAN message carries, from its poll at `at_ms`: kept in the background; returns at once.
    pub fn off_can(&self, input: Input, car: CarId, at_ms: u64, values: model::OffCan) {
        if values.is_empty() || crate::query::fleet::is_sold(self, car) {
            return;
        }
        self.live_off_can(input, car, at_ms, &values);
        self.send(Work::OffCan { input, car, at_ms, values: Box::new(values) });
    }

    /// Keeps an input's values no CAN message carries (its newest reading wins) and tells the car's Now.
    pub(crate) fn work_off_can(&self, input: Input, car: CarId, at_ms: u64, values: model::OffCan) -> Result<()> {
        let newer = {
            let l = self.car_lock(car);
            let _held = self.lock_live_named(car, &l, &format!("{input:?}'s readings"));
            self.put_off_can(input, car, at_ms, values)?
        };
        // (the fast path sent it already when it kept it first)
        if newer {
            self.emit_now(car);
        }
        Ok(())
    }

    /// Keeps an input's values no CAN message carries, unless a newer reading is kept (or the very same one):
    /// whether they were kept. Under the car's Now lock only ([`Engine::now_lock`]), so the fast path can.
    pub(crate) fn put_off_can(&self, input: Input, car: CarId, at_ms: u64, values: model::OffCan) -> Result<bool> {
        let l = self.now_lock(car);
        let _now = lock(&l);
        let db = &self.inner.db;
        if db.car(car)?.is_none() {
            return Ok(false);
        }
        let kept = records::off_can_of(db, car, input)?;
        if kept.at_ms > at_ms || (kept.at_ms == at_ms && kept.values == values) {
            return Ok(false);
        }
        if let Some(v) = values.version.as_deref() {
            records::note_input_version(db, car, input, v, at_ms)?;
        }
        records::put_off_can_of(db, car, input, &records::TeslafiOffCan { at_ms, values })?;
        Ok(true)
    }

    /// An API input's values beside its samples kept for the car's Now (the fast path: the version and the name
    /// they may give are the background's, [`Engine::work_api_meta`]); whether they were newer than those kept.
    pub(crate) fn put_api_meta_values(&self, input: Input, car: CarId, meta: tesla::ApiMeta) -> Result<bool> {
        let l = self.now_lock(car);
        let _now = lock(&l);
        let db = &self.inner.db;
        if db.car(car)?.is_none() {
            return Ok(false);
        }
        let mut rec = records::api_meta(db, car, input)?;
        if meta.at_ms <= rec.meta.at_ms {
            return Ok(false);
        }
        rec.meta = meta;
        records::put_api_meta(db, car, input, &rec)?;
        Ok(true)
    }

    /// Whether SMO sends live data for the car (its newest log came in the last few minutes).
    pub fn smo_live(&self, car: CarId) -> bool {
        records::meta(&self.inner.db, car)
            .ok()
            .and_then(|m| m.last_arrived_ms)
            .is_some_and(|t| now_ms().saturating_sub(t) <= SMO_LIVE_MS)
    }

    /// The car a Tesla vehicle with this VIN prefix most likely is: the one car with that prefix, if exactly one has
    /// it. Only a suggestion: an admin confirms it.
    pub fn suggest_car(&self, vin_prefix: &str) -> Result<Option<CarId>> {
        if vin_prefix.is_empty() {
            return Ok(None);
        }
        let db = &self.inner.db;
        let mut found = Vec::new();
        let mut q = db::FleetQuery { search: None, limit: 500, after: None };
        loop {
            let page = db.fleet(&q)?;
            found.extend(
                page.cars
                    .iter()
                    .filter(|e| e.car.vin.as_ref().is_some_and(|v| v.vin_prefix == vin_prefix))
                    .map(|e| e.car.id)
                    .filter(|&c| !crate::query::fleet::is_sold(self, c)),
            );
            match page.next {
                Some(n) => q.after = Some(n),
                None => break,
            }
        }
        Ok(if found.len() == 1 { found.first().copied() } else { None })
    }

    /// Makes a car for a Tesla vehicle an admin chose to add as a new car: named after the vehicle's name in the
    /// Tesla app, else its model and VIN prefix. Its VIN prefix counts as told, not read from its frames, so a VIN SMO
    /// reads from the car's own frames later wins.
    pub fn api_new_car(&self, new: &tesla::NewCar) -> Result<CarId> {
        self.api_new_car_for(new, Input::TeslaApi)
    }

    /// [`Self::api_new_car`] for a car an API `input` (the Tesla API or TeslaFi's) reads.
    pub fn api_new_car_for(&self, new: &tesla::NewCar, input: Input) -> Result<CarId> {
        // (it writes the db, from an input's poller or a page: none once the engine is stopping, and a stop waits for
        // one under way, [`Engine::hold_writer`])
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let _one = lock(&self.inner.claim);
        let vin = new.vin_prefix.as_ref().filter(|p| !p.is_empty()).map(|p| VinInfo {
            vin_prefix: p.clone(),
            model: new.model,
            year: new.year,
            plant: p.chars().nth(10),
            via: 0,
        });
        let name = new
            .display_name
            .as_deref()
            .map(|n| n.trim().chars().filter(|c| !c.is_control()).take(64).collect::<String>())
            .filter(|n| !n.is_empty())
            .or_else(|| vin.as_ref().map(name_from_vin))
            .unwrap_or_else(|| NEW_CAR_NAME.to_string());
        let car = self.inner.db.create_car(Car {
            id: 0,
            name: name.clone(),
            vehicle_keys: Vec::new(),
            preferred_key: None,
            vin,
            profile_setting: None,
            time_zone: self.inner.default_zone(),
            time_zone_typed: Some(false),
            efficiency_wh_km: None,
            created_ms: now_ms(),
            inputs: Inputs::from(input),
        })?;
        self.emit(Event::Fleet { car: car.id, change: "added", name: Some(name) });
        Ok(car.id)
    }

    /// Stores the first of what an API sent for the car and is not stored yet (the car's lock taken here, so the
    /// car's data is stored in the order it came: [`crate::Inner::api_told`]), then has it built.
    pub(crate) fn work_api_data(&self, car: CarId) -> Result<()> {
        {
            let l = self.car_lock(car);
            let _held = self.lock_live(car, &l);
            let next = {
                let mut told = lock(&self.inner.api_told);
                let next = told.get_mut(&car).and_then(std::collections::VecDeque::pop_front);
                if told.get(&car).is_some_and(std::collections::VecDeque::is_empty) {
                    told.remove(&car);
                }
                next
            };
            let Some(ApiData { input, samples, facts }) = next else { return Ok(()) };
            let _by = self.held_by(car, &format!("{input:?}'s new data stored ({} samples)", samples.len()));
            self.api_store(input, car, samples, facts)?;
        }
        self.schedule_api(car);
        Ok(())
    }

    /// An API input's samples and what it saw, stored now as they come (the car's lock taken as for live data), and
    /// not built into the timeline (tests: data stored at a given instant).
    #[doc(hidden)]
    pub fn api_store_for_tests(
        &self,
        input: Input,
        car: CarId,
        samples: Vec<Sample>,
        facts: Vec<ApiSpan>,
    ) -> Result<()> {
        let l = self.car_lock(car);
        let _held = self.lock_live_named(car, &l, &format!("{input:?}'s data stored by a test"));
        self.api_store(input, car, samples, facts)
    }

    fn api_store(&self, input: Input, car: CarId, samples: Vec<Sample>, facts: Vec<ApiSpan>) -> Result<()> {
        let db = &self.inner.db;
        let Some(c) = db.car(car)? else { return Ok(()) };
        let samples = normalize(samples);
        let mut spans: Vec<ApiSpan> = facts.into_iter().filter(|f| f.end_ms > f.start_ms).collect();
        spans.extend(seen(&samples));
        // (a span that ends where it starts covers no day: never laid, and never a day loop to the end of time)
        spans.retain(|f| f.end_ms > f.start_ms);
        if samples.is_empty() && spans.is_empty() {
            return Ok(());
        }
        let a = spans.iter().map(|s| s.start_ms).chain(samples.first().map(|s| s.t_ms)).min().unwrap_or(0);
        let b = spans.iter().map(|s| s.end_ms).chain(samples.last().map(|s| s.t_ms + 1000)).max().unwrap_or(a + 1);
        if let (Some(x), Some(y)) = (samples.first(), samples.last()) {
            let (x, y) = (x.t_ms, y.t_ms + 1000);
            let stream = Stream::from(input);
            let old = db.read_points::<Sample>(car, stream, x, y)?;
            db.write_points(car, stream, x, y, &merge_points(old, &samples))?;
        }
        self.api_stored_told(car, false);
        // (the newest fix an API stored, known should a merge not be able to read the store's: noted once the store
        // finds it, the input's newest time in its small records put down, never before: a merge reading the store's
        // newest fix in between reads around the time before, and its read, made after the note, would step the fix
        // known back to an older one, or to none for an input's first data)
        let stored_fix = crate::live_gps::newest_fix_in(&samples, input);
        let mut meta = records::meta(db, car)?;
        // (SMO is not an API input: its data never comes this way)
        let Some(track) = meta.api_track(input) else {
            self.inner.live.note_api_fix(car, stored_fix, true);
            return Ok(());
        };
        for sp in &spans {
            let mut d = records::day_of(sp.start_ms);
            while d <= records::day_of(sp.end_ms - 1) {
                let (lo, hi) = (u64::from(d) * records::DAY_MS, (u64::from(d) + 1) * records::DAY_MS);
                let part = ApiSpan { start_ms: sp.start_ms.max(lo), end_ms: sp.end_ms.min(hi), ..*sp };
                let laid = records::lay_api(&records::api_day(db, car, input, d)?, &part);
                records::put_api_day(db, car, input, d, &laid)?;
                track.days.insert(d);
                d += 1;
            }
        }
        if let Some(l) = samples.last() {
            *track.last_ms = (*track.last_ms).max(Some(l.t_ms));
        }
        *track.received_ms = Some(now_ms());
        meta.first_ms = Some(meta.first_ms.map_or(a, |f| f.min(a)));
        meta.newest_ms = Some(meta.newest_ms.map_or(b, |n| n.max(b)));
        records::put_meta(db, car, &meta)?;
        self.inner.live.note_api_fix(car, stored_fix, true);
        self.api_stored_told(car, true);
        records::note_api_stored(db, car, (a, b))?;
        if !c.inputs.contains(input) {
            let _record = lock(&self.inner.car_record);
            if let Some(mut now) = db.car(car)? {
                now.inputs.insert(input);
                db.update_car(now)?;
                self.emit(Event::Fleet { car, change: "inputs", name: None });
            }
        }
        if !samples.is_empty() {
            self.note_now_from(car, &samples, input)?;
        }
        Ok(())
    }

    /// Tests: [`crate::live::Live::api_stored_hook`] told where an API input's data stored has got to.
    fn api_stored_told(&self, car: CarId, noted: bool) {
        let hook = lock(&self.inner.live.api_stored_hook).clone();
        if let Some(h) = hook {
            h(self, car, noted);
        }
    }

    /// Has the car's stored API data built: now, or once [`crate::Options::api_rebuild_ms`] has passed since the
    /// last build. One build waits at a time per car.
    pub(crate) fn schedule_api(&self, car: CarId) {
        if !lock(&self.inner.api_pending).insert(car) {
            return;
        }
        let last = lock(&self.inner.api_built).get(&car).copied();
        let wait = last.map_or(0, |l| l.saturating_add(self.inner.opts.api_rebuild_ms).saturating_sub(now_ms()));
        match self.handle() {
            Ok(h) if wait > 0 => {
                self.inner.outstanding_add();
                let e = self.clone();
                h.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                    if e.inner.tx.send(Work::ApiBuild { car }).is_err() {
                        e.inner.outstanding_sub();
                    }
                });
            }
            _ => self.send(Work::ApiBuild { car }),
        }
    }

    /// Builds the car's API data that waits into its timeline.
    pub(crate) fn work_api_build(&self, car: CarId) -> Result<()> {
        lock(&self.inner.api_pending).remove(&car);
        lock(&self.inner.api_built).insert(car, now_ms());
        // (a piece at a time, the car's lock let go between them)
        self.rebuild_noted(car, crate::pipeline::Noted::Api)
    }

    /// The span of the car's API data (the Tesla API's and TeslaFi's), when it has some: what a rebuild of the car
    /// builds again from it.
    pub(crate) fn api_span(&self, car: CarId) -> Result<Option<(u64, u64)>> {
        let db = &self.inner.db;
        let meta = records::meta(db, car)?;
        // from where the first data of any input begins to where the last ends (as they were built when they came),
        // not the starts and ends of their days: the hours of those days without data of them were made unknown, or
        // the last state was drawn on to midnight, by a window over the whole days
        let (mut first, mut last): (Option<u64>, Option<u64>) = (None, None);
        for i in Input::apis() {
            let Some(days) = meta.api_days_of(i) else { continue };
            if let Some(&d) = days.first() {
                let day = u64::from(d) * records::DAY_MS;
                let at = records::api_day(db, car, i, d)?.iter().map(|s| s.start_ms).min().unwrap_or(day).max(day);
                first = Some(first.map_or(at, |f| f.min(at)));
            }
            if let Some(&d) = days.last() {
                let end = (u64::from(d) + 1) * records::DAY_MS;
                let at = records::api_day(db, car, i, d)?.iter().map(|s| s.end_ms).max().unwrap_or(end).min(end);
                last = Some(last.map_or(at, |l| l.max(at)));
            }
        }
        match (first, last) {
            (Some(a), Some(b)) if b > a => Ok(Some((a, b))),
            _ => Ok(None),
        }
    }

    /// Keeps an API input's values beside its samples: a new software version is an update row (naming the input), a
    /// car still called "New car" takes the name it has in the Tesla app, and the rest is kept for the car's `config`
    /// and Now.
    pub(crate) fn work_api_meta(&self, input: Input, car: CarId, meta: tesla::ApiMeta) -> Result<()> {
        let l = self.car_lock(car);
        let _held = self.lock_live_named(car, &l, &format!("{input:?}'s values"));
        let db = &self.inner.db;
        if db.car(car)?.is_none() {
            return Ok(());
        }
        // (the fast path may keep the values meanwhile: the record is read, changed and written under the Now lock,
        // and nothing of the car's store is read or written under it, which long work may hold while the car's live
        // Now waits for that lock. The version and when it was seen are this work's alone, under the car's lock: the
        // update rows they make are written first, with the Now lock let go, then the record)
        let rec = {
            let nl = self.now_lock(car);
            let _now = lock(&nl);
            records::api_meta(db, car, input)?
        };
        if meta.at_ms < rec.meta.at_ms {
            return Ok(());
        }
        let version = meta.car_version.as_ref().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        if let Some(v) = &version {
            match rec.version.clone() {
                Some(old) if old == *v => {}
                Some(_) => {
                    // installed after the last time the old one was named, by now
                    let start = rec.version_seen_ms.map_or(meta.at_ms, |t| t.saturating_add(1000)).min(meta.at_ms);
                    self.put_api_update(input, car, start, Some(meta.at_ms), v)?;
                }
                None => {
                    // the first version the API names: the car's current one, unless the car already has updates
                    let any = db.list::<UpdateRow>(car, &db::Query::default().limit(1))?.items.into_iter().next();
                    if any.is_none() {
                        self.put_api_update(input, car, meta.at_ms, Some(meta.at_ms), v)?;
                    }
                }
            }
        }
        if let Some(name) = meta.display_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            let _record = lock(&self.inner.car_record);
            if let Some(mut c) = db.car(car)?
                && c.name == NEW_CAR_NAME
            {
                c.name = name.chars().filter(|c| !c.is_control()).take(64).collect();
                let n = c.name.clone();
                db.update_car(c)?;
                self.emit(Event::Fleet { car, change: "renamed", name: Some(n) });
            }
        }
        {
            let nl = self.now_lock(car);
            let _now = lock(&nl);
            let mut rec = records::api_meta(db, car, input)?;
            if let Some(v) = version {
                records::note_input_version(db, car, input, &v, meta.at_ms)?;
                rec.version = Some(v);
                rec.version_seen_ms = Some(meta.at_ms);
            }
            // (values the fast path kept meanwhile that are newer stay)
            if meta.at_ms >= rec.meta.at_ms {
                rec.meta = meta;
            }
            records::put_api_meta(db, car, input, &rec)?;
        }
        // (the Now read with the car's Now lock let go)
        self.emit_now(car);
        Ok(())
    }

    fn put_api_update(
        &self,
        input: Input,
        car: CarId,
        start_ms: u64,
        end_ms: Option<u64>,
        version: &str,
    ) -> Result<()> {
        let db = &self.inner.db;
        let id = timeline::drive_id(car, start_ms);
        let (a, b) = (start_ms, start_ms + 1);
        let mut rows: Vec<UpdateRow> = crate::pipeline::all_rows::<UpdateRow>(db, car, a, b, Some(Source::Live))?
            .into_iter()
            .filter(|u| (a..b).contains(&u.update.start_ms) && u.id != id)
            .collect();
        rows.push(UpdateRow {
            id,
            update: Update {
                car,
                start_ms,
                end_ms,
                version: version.to_string(),
                source: Source::Live,
                inputs: Inputs::from(input),
            },
        });
        rows.sort_by_key(|u| (u.update.start_ms, u.id));
        db.replace_window::<UpdateRow>(car, a, b, &rows)?;
        self.emit(Event::Rows { car, kinds: vec!["updates"], from_ms: a, to_ms: b });
        Ok(())
    }

    /// The local TeslaMate's samples in `[lo, hi)` without a battery % it had sent before
    /// ([`timeline::sample::drop_carried_soc`], rules-8), judged after the newest % stored before `lo` (looked for up
    /// to [`TESLAMATE_LOOK_BACK_MS`] back, nearest first), so a read's first sample with a % is judged as in a longer
    /// one.
    pub(crate) fn teslamate_points(db: &db::Db, car: CarId, lo: u64, hi: u64) -> db::Result<Vec<Sample>> {
        let mut pts = db.read_points::<Sample>(car, Stream::from(Input::TeslamateLocal), lo, hi)?;
        // (whenever a sample of the read carries a %: the first that does is judged against the one stored before,
        // whatever the samples before it in the read carry)
        let (soc, usable) = if pts.iter().any(|p| p.soc.is_some() || p.extra.usable_soc.is_some()) {
            Self::teslamate_newest_soc(db, car, lo)?
        } else {
            (None, None)
        };
        timeline::sample::drop_carried_soc_after(&mut pts, soc, usable);
        Ok(pts)
    }

    /// The newest battery % and usable % the local TeslaMate's stream holds before `before_ms` (each looked for up to
    /// [`TESLAMATE_LOOK_BACK_MS`] back, nearest first).
    pub(crate) fn teslamate_newest_soc(
        db: &db::Db,
        car: CarId,
        before_ms: u64,
    ) -> db::Result<(Option<f64>, Option<f64>)> {
        let (mut soc, mut usable) = (None, None);
        let floor = before_ms.saturating_sub(TESLAMATE_LOOK_BACK_MS);
        let mut to = before_ms;
        let mut step = 3_600_000;
        while to > floor && (soc.is_none() || usable.is_none()) {
            let from = to.saturating_sub(step).max(floor);
            let before = db.read_points::<Sample>(car, Stream::from(Input::TeslamateLocal), from, to)?;
            soc = soc.or_else(|| before.iter().rev().find_map(|p| p.soc));
            usable = usable.or_else(|| before.iter().rev().find_map(|p| p.extra.usable_soc));
            to = from;
            step *= 4;
        }
        Ok((soc, usable))
    }

    /// A drive's or a stretch's live samples, as the timeline was built from them (SMO's, the Tesla API's, TeslaFi's
    /// API's and the local TeslaMate's, fused in the car's order), and the seconds that are not SMO's alone
    /// ([`timeline::Fused::marks`]).
    pub(crate) fn live_fused(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<LiveFused> {
        let db = &self.inner.db;
        let p = &self.inner.opts.fuse;
        let order = self.source_order(car);
        // each input's samples, read as far around the window as its place in the car's order fills seconds
        let mut by = Vec::new();
        for (rank, input) in order.iter().enumerate() {
            let m = p.read_margin_ms(input, rank);
            let (lo, hi) = (from_ms.saturating_sub(m), to_ms.saturating_add(m));
            let pts = if input == Input::TeslamateLocal {
                Self::teslamate_points(db, car, lo, hi)?
            } else {
                db.read_points::<Sample>(car, Stream::from(input), lo, hi)?
            };
            by.push((pts, input));
        }
        let by: Vec<(&[Sample], Input)> = by.iter().map(|(v, i)| (v.as_slice(), *i)).collect();
        let mut f = timeline::fuse_ordered(&by, &order, p);
        f.samples.retain(|s| s.t_ms >= from_ms && s.t_ms < to_ms);
        f.marks.retain(|(t, _)| *t >= from_ms && *t < to_ms);
        Ok(LiveFused { samples: f.samples, marks: f.marks })
    }
}

/// A stretch's live samples ([`Engine::live_fused`]).
pub(crate) struct LiveFused {
    pub samples: Vec<Sample>,
    /// `(t_ms, inputs)` of the seconds not SMO's alone, by time.
    pub marks: Vec<(u64, Inputs)>,
}

#[cfg(test)]
mod teslamate_points_tests {
    use super::*;

    fn db() -> (db::Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        (db::Db::open(&data, std::sync::Arc::new(v), db::Options::default()).unwrap(), dir)
    }

    fn at(t_ms: u64, soc: Option<f64>, odo: f64) -> Sample {
        Sample { t_ms, soc, odometer_km: Some(odo), ..Sample::default() }
    }

    /// A read whose first sample carries another value than the battery %: its first sample with a % is still judged
    /// against the % stored before the read (before rules-8, a sample made for another value carried the last one).
    #[test]
    fn a_reads_first_sample_with_a_percent_is_judged_against_the_one_stored_before() {
        let (db, _dir) = db();
        let car = db
            .create_car(Car {
                id: 0,
                name: "Made-up".into(),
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
        let h = 3_600_000;
        let day = 1_780_000_000_000;
        let stored =
            [at(day, Some(80.0), 100.0), at(day + 5 * h, None, 101.0), at(day + 5 * h + 1000, Some(80.0), 101.0)];
        db.write_points(car, Stream::from(Input::TeslamateLocal), day, day + 6 * h, &stored).unwrap();
        // a read from four hours on: its first sample has no %, its second carries the 80 % from hours before
        let read = Engine::teslamate_points(&db, car, day + 4 * h, day + 6 * h).unwrap();
        assert_eq!(read.iter().map(|p| p.soc).collect::<Vec<_>>(), [None, None], "the carried 80 % is no reading");
        // a new figure is
        db.write_points(
            car,
            Stream::from(Input::TeslamateLocal),
            day + 6 * h,
            day + 7 * h,
            &[at(day + 6 * h, Some(81.0), 102.0)],
        )
        .unwrap();
        let read = Engine::teslamate_points(&db, car, day + 4 * h, day + 7 * h).unwrap();
        assert_eq!(read.iter().map(|p| p.soc).collect::<Vec<_>>(), [None, None, Some(81.0)]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod api_order_tests {
    use super::*;

    fn kit() -> (tempfile::TempDir, Engine, CarId) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(Car {
                id: 0,
                name: "Made-up".into(),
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
        let opts = crate::Options { live_now: false, ..crate::Options::default() };
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), opts);
        (dir, e, car)
    }

    /// A stream sends a second as it was so far, then the same second again with a newer record merged in: whichever
    /// of the two work items gets the car's lock first, the stored second is the newer one (the work items take the
    /// car's data in the order it came, not the one they carry).
    #[test]
    fn the_same_second_sent_twice_is_stored_as_the_newer_whichever_work_runs_first() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let first = Sample { t_ms: t, speed_kmh: Some(20.0), ..Sample::default() };
        let merged = Sample { t_ms: t, speed_kmh: Some(22.0), elevation_m: Some(100.0), ..Sample::default() };
        e.feed_points(Input::TeslaApi, car, vec![first], Vec::new());
        e.feed_points(Input::TeslaApi, car, vec![merged.clone()], Vec::new());
        // (the engine is not running: the two work items run here, one after the other, as the lock lets them)
        e.work_api_data(car).unwrap();
        e.work_api_data(car).unwrap();
        let stored = e.inner.db.read_points::<Sample>(car, Stream::from(Input::TeslaApi), t, t + 1000).unwrap();
        assert_eq!(stored.len(), 1, "{stored:?}");
        assert_eq!((stored[0].speed_kmh, stored[0].elevation_m), (merged.speed_kmh, merged.elevation_m));
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
        // a work item with nothing left to store does nothing
        e.work_api_data(car).unwrap();
    }
}
