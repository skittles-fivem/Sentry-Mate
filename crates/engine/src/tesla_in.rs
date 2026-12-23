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
//!    What is stored of them is read back first only when a reading does not go on from the newest one stored
//!    ([`Engine::put_api_samples`]).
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
//! A car for a Tesla vehicle is the one car whose whole VIN is the vehicle's, matched at once when the vehicle is first
//! seen ([`Engine::car_for_full_vin`]), else one an admin picked ([`Engine::suggest_car`] names the one car with the
//! same VIN prefix), or a new one ([`Engine::api_new_car`]). Restart-safe: what is stored and not built yet is built on the
//! next start.

use crate::guarding::not_ahead;
use crate::pipeline::{MOVING_KMH, NEW_CAR_NAME, merge_points, name_from_vin};
use crate::records;
use crate::{Engine, Event, Result, Work, lock, now_ms};
use db::UpdateRow;
use model::off_can::Installing;
use model::{Car, CarId, Gear, Input, Inputs, Sample, Source, Stream, Update, VinInfo};
use std::collections::BTreeMap;
use timeline::streamed::is_record;
use timeline::{ApiSpan, ApiState};

/// API samples this close are one stretch the car was seen awake in (ms): polled every minute while parked.
const SEEN_JOIN_MS: u64 = 150_000;

/// SMO's newest log came this recently: SMO is live for the car (ms).
pub const SMO_LIVE_MS: u64 = 5 * 60_000;

/// Where the new cars asked for and not matched yet are kept ([`Engine::api_new_car_asked`]): each ask with the moment
/// its car was made.
const NEW_CARS_KEY: &str = "source/new_cars";

/// The new cars asked for that made the car made at `created_ms` (no other car was): of a vehicle whose match may still
/// ask for a new car.
pub(crate) fn new_car_asks(db: &db::Db, created_ms: u64) -> Result<Vec<String>> {
    let asks = records::get::<BTreeMap<String, u64>>(db, records::NS, NEW_CARS_KEY)?.unwrap_or_default();
    Ok(asks.into_iter().filter(|(_, at)| *at == created_ms).map(|(ask, _)| ask).collect())
}

/// Takes the ask that made the removed car (at `created_ms`) out of the new cars asked for, so that nothing makes it
/// again. No engine runs.
pub(crate) fn forget_new_car(db: &db::Db, created_ms: u64) -> Result<()> {
    let Some(mut asks) = records::get::<BTreeMap<String, u64>>(db, records::NS, NEW_CARS_KEY)? else { return Ok(()) };
    let n = asks.len();
    asks.retain(|_, at| *at != created_ms);
    if asks.len() == n { Ok(()) } else { records::put(db, records::NS, NEW_CARS_KEY, &asks) }
}

/// How far before a read of the local TeslaMate's samples the newest battery % stored is looked for
/// ([`Engine::teslamate_judged`]): a % carried after a longer quiet than this is judged within the read alone.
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

/// The API's samples as the timeline takes them: without the values no car can have
/// ([`timeline::guard::drop_impossible`]), on whole seconds, one per second, and parked when the car answered
/// with no gear and no speed (the API sends no gear while parked), or with no gear while charging and not clearly
/// moving. A record of Tesla's driving stream with neither says nothing of the gear (one is left out now and then
/// while the car drives); nor does one take the place of an answer of its second, which has the temperatures, tyres and
/// charge beside. Nor does a sample of local TeslaMate's whose speed's age is not known (`Car::take` of `tmlocal`).
pub(crate) fn normalized(input: Input, mut samples: Vec<Sample>) -> Vec<Sample> {
    let record = |s: &Sample| input == Input::TeslaApi && is_record(s);
    for s in &mut samples {
        s.t_ms -= s.t_ms % 1000;
        // (first: what is left of a sample says whether the car stands)
        timeline::guard::drop_impossible(s);
        // (a Tesla can't leave P while it charges: a charging sample with no gear is in P when its speed says the car
        // is not clearly moving, a TeslaFi blank shift with a whole mph, or TeslaMate's empty shift beside its last
        // speed carried; one clearly moving is a sample made between two messages, a new speed beside the old charge)
        let still = !record(s)
            && !s.extra.signal_ms.contains_key("speed_kmh")
            && s.speed_kmh.is_none()
            && (s.lat.is_some() || s.odometer_km.is_some());
        let parked_charging = s.charging == Some(true) && s.speed_kmh.is_none_or(|v| v.abs() <= MOVING_KMH);
        if s.gear.is_none() && (still || parked_charging) {
            s.gear = Some(Gear::P);
        }
    }
    samples.sort_by_key(|s| s.t_ms);
    let mut out: Vec<Sample> = Vec::with_capacity(samples.len());
    for s in samples {
        match out.last_mut() {
            Some(l) if l.t_ms == s.t_ms => {
                if record(l) || !record(&s) {
                    *l = s;
                }
            }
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

/// Told when a vehicle a Tesla account sees for the first time was matched to its car by its whole VIN
/// ([`Engine::car_for_full_vin`]), with the account as saved and the vehicle: the web side writes the audit entry in
/// the server's name.
pub type AutoMatchHook = std::sync::Arc<dyn Fn(&tesla::Account, &tesla::AccountCar) + Send + Sync>;

/// The engine as the `tesla` crate's poller sees it.
#[derive(Clone)]
pub struct TeslaSink {
    pub engine: Engine,
    pub on_account: Option<AccountHook>,
    pub on_rate_limit: Option<RateLimitHook>,
    pub on_auto_match: Option<AutoMatchHook>,
}

impl TeslaSink {
    pub fn new(engine: Engine) -> TeslaSink {
        TeslaSink { engine, on_account: None, on_rate_limit: None, on_auto_match: None }
    }
}

/// The one car of a whole VIN, for a poller (an error reading the cars: none, the vehicle waits for an admin).
fn car_for_vin(engine: &Engine, vin: &tesla::FullVin) -> Option<CarId> {
    engine.car_for_full_vin(vin.expose()).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "the car of a whole VIN could not be looked up");
        None
    })
}

/// A poller read the whole VIN of a vehicle matched to `car`: kept on the car (an error only logged: it is noted again
/// on the poller's next run).
fn whole_vin(engine: &Engine, car: CarId, vin: &tesla::FullVin) {
    if let Err(e) = engine.note_whole_vin(car, vin.expose()) {
        tracing::warn!(car, error = %e, "a car's whole VIN could not be noted");
    }
}

/// A vehicle was moved off `car` by an admin: the whole VINs vehicles reported for it no longer count (an error is
/// only logged).
fn unmatched(engine: &Engine, car: CarId) {
    if let Err(e) = engine.forget_reported_vins(car) {
        tracing::warn!(car, error = %e, "the whole VINs reported for a car could not be dropped");
    }
}

/// The match of a new car is saved: its note goes (an error is only logged: an admin's next choice drops it).
fn new_car_done(engine: &Engine, ask: &str) {
    if let Err(e) = engine.api_new_car_done(ask) {
        tracing::warn!(error = %e, "the note of a new car could not be dropped");
    }
}

impl tesla::Sink for TeslaSink {
    fn new_car(&self, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car(car).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn new_car_for(&self, ask: &str, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car_asked(ask, car, Input::TeslaApi).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn new_car_done(&self, ask: &str) {
        new_car_done(&self.engine, ask);
    }

    fn car_for_vin(&self, vin: &tesla::FullVin) -> Option<CarId> {
        car_for_vin(&self.engine, vin)
    }

    fn whole_vin(&self, car: CarId, vin: &tesla::FullVin) {
        whole_vin(&self.engine, car, vin);
    }

    fn unmatched(&self, car: CarId) {
        unmatched(&self.engine, car);
    }

    fn auto_matched(&self, account: &tesla::Account, vehicle: &tesla::AccountCar) {
        if let Some(h) = &self.on_auto_match {
            h(account, vehicle);
        }
    }

    fn points(
        &self,
        car: CarId,
        samples: &[Sample],
        facts: &[tesla::ApiFact],
    ) -> std::result::Result<(), tesla::SinkError> {
        self.engine.api_points(car, not_ahead(Input::TeslaApi, samples), facts.iter().map(span_of).collect());
        Ok(())
    }

    /// Records of the driving stream the poller refused before they came here.
    fn left_out(&self, car: CarId, readings: u64) {
        if let Err(e) = self.engine.note_left_out(car, Input::TeslaApi, readings) {
            tracing::debug!(car, "readings left out not counted: {e}");
        }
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
        let sessions: Vec<crate::invoices::Session> = found.iter().map(|f| in_site_zone(&self.engine, f)).collect();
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

/// [`session_of`], its times put in the Supercharger's time zone where Tesla gave them with no offset (read as if
/// UTC, they would be hours from the charge and match none): the zone of the site's position where the session gives
/// it; else the zone of the car's charge (by its position) that the session, put in that zone, overlaps the most of
/// those within a day of it (the site's, as the car was there: Tesla's history gives no position); else the zone the
/// car follows ([`Engine::car_zone`]: the owner's, else its newest position's, else the server's).
fn in_site_zone(e: &Engine, f: &tesla::invoices::Found) -> crate::invoices::Session {
    let mut s = session_of(f);
    if !f.session.local_times {
        return s;
    }
    let (s0, s1) = (s.start_ms, s.end_ms);
    let put = |zone: &str| {
        let tz = crate::tz::zone(zone);
        let a = crate::tz::local_as_utc(s0, tz);
        (a, crate::tz::local_as_utc(s1, tz).max(a))
    };
    let zone = match s.lat.zip(s.lon).and_then(|(lat, lon)| crate::tz::zone_at(lat, lon)) {
        Some(z) => Some(z.to_string()),
        None => f.car.and_then(|c| e.db().car(c).ok().flatten()).map(|car| {
            const DAY_MS: u64 = 86_400_000;
            let slack = crate::invoices::TIME_SLACK_MS;
            let rows: Vec<model::Charge> = crate::pipeline::all_rows(
                &e.inner.db,
                car.id,
                s.start_ms.saturating_sub(DAY_MS),
                s.end_ms + DAY_MS,
                None,
            )
            .unwrap_or_default();
            let mut zones: Vec<&'static str> = rows
                .iter()
                .filter_map(|ch| ch.position.as_ref().and_then(|p| crate::tz::zone_at(p.lat, p.lon)))
                .collect();
            zones.sort_unstable();
            zones.dedup();
            let met = |zone: &str| {
                let (a, b) = put(zone);
                rows.iter()
                    .filter(|ch| ch.position.as_ref().and_then(|p| crate::tz::zone_at(p.lat, p.lon)) == Some(zone))
                    .map(|ch| {
                        (b + slack)
                            .min(ch.end_ms.max(ch.start_ms + 1))
                            .saturating_sub(a.saturating_sub(slack).max(ch.start_ms))
                    })
                    .max()
                    .unwrap_or(0)
            };
            zones
                .into_iter()
                .map(|z| (met(z), z))
                .filter(|(v, _)| *v > 0)
                .max_by_key(|(v, _)| *v)
                .map_or_else(|| e.car_zone(&car).0, |(_, z)| z.to_string())
        }),
    };
    if let Some(zone) = zone {
        (s.start_ms, s.end_ms) = put(&zone);
    }
    s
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
        pdf_read: 0,
        taxed: None,
    }
}

/// Told when a TeslaFi account's state changes (TeslaFi refuses its token): the web side writes the audit entry
/// and the notice.
pub type TeslafiHook = std::sync::Arc<dyn Fn(&teslafi::Account) + Send + Sync>;

/// Told when TeslaFi starts limiting an account's requests (a 429), with when the next try is: the web side writes
/// the audit entry and the notice.
pub type TeslafiRateLimitHook = std::sync::Arc<dyn Fn(&teslafi::Account, u64) + Send + Sync>;

/// Told when a car a TeslaFi account sees for the first time was matched to its car by its whole VIN
/// ([`Engine::car_for_full_vin`]): the web side writes the audit entry in the server's name.
pub type TeslafiAutoMatchHook = std::sync::Arc<dyn Fn(&teslafi::Account, &teslafi::AccountCar) + Send + Sync>;

/// The engine as the `teslafi` crate's poller sees it.
#[derive(Clone)]
pub struct TeslafiSink {
    pub engine: Engine,
    pub on_account: Option<TeslafiHook>,
    pub on_rate_limit: Option<TeslafiRateLimitHook>,
    pub on_auto_match: Option<TeslafiAutoMatchHook>,
}

impl TeslafiSink {
    pub fn new(engine: Engine) -> TeslafiSink {
        TeslafiSink { engine, on_account: None, on_rate_limit: None, on_auto_match: None }
    }
}

impl teslafi::Sink for TeslafiSink {
    fn new_car(&self, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car_for(car, Input::TeslafiApi).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn new_car_for(&self, ask: &str, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car_asked(ask, car, Input::TeslafiApi).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn new_car_done(&self, ask: &str) {
        new_car_done(&self.engine, ask);
    }

    fn car_for_vin(&self, vin: &tesla::FullVin) -> Option<CarId> {
        car_for_vin(&self.engine, vin)
    }

    fn whole_vin(&self, car: CarId, vin: &tesla::FullVin) {
        whole_vin(&self.engine, car, vin);
    }

    fn unmatched(&self, car: CarId) {
        unmatched(&self.engine, car);
    }

    fn auto_matched(&self, account: &teslafi::Account, vehicle: &teslafi::AccountCar) {
        if let Some(h) = &self.on_auto_match {
            h(account, vehicle);
        }
    }

    fn points(
        &self,
        car: CarId,
        samples: &[Sample],
        facts: &[tesla::ApiFact],
    ) -> std::result::Result<(), tesla::SinkError> {
        self.engine.feed_points(
            Input::TeslafiApi,
            car,
            not_ahead(Input::TeslafiApi, samples),
            facts.iter().map(span_of).collect(),
        );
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

    fn new_car_for(&self, ask: &str, car: &tesla::NewCar) -> std::result::Result<CarId, tesla::SinkError> {
        self.engine.api_new_car_asked(ask, car, Input::TeslamateLocal).map_err(|e| tesla::SinkError(e.to_string()))
    }

    fn new_car_done(&self, ask: &str) {
        new_car_done(&self.engine, ask);
    }

    fn points(
        &self,
        car: CarId,
        samples: &[Sample],
        facts: &[tesla::ApiFact],
    ) -> std::result::Result<(), tesla::SinkError> {
        self.engine.feed_points(
            Input::TeslamateLocal,
            car,
            not_ahead(Input::TeslamateLocal, samples),
            facts.iter().map(span_of).collect(),
        );
        Ok(())
    }

    /// Into the car's Now alone, where it fills in what is not known ([`Engine::kept_copy`]): the history has each
    /// value from when it was sent.
    fn kept_copy(&self, car: CarId, sample: &Sample) {
        self.engine.kept_copy(Input::TeslamateLocal, car, sample);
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

/// Where an API input's stored samples of a car end in the day it last stored some of ([`crate::Inner::api_ends`]), as
/// [`Engine::put_api_samples`] left them.
pub(crate) struct ApiEnd {
    /// The day's start.
    day_ms: u64,
    /// The newest sample stored in the day, whatever stored it.
    last_ms: u64,
    /// The day's files then ([`db::Db::days_stamp`]): once anything else wrote the day (its data cleared, dated again
    /// or put back, its journal folded, its folder switched after a full rebuild), what is known here no longer
    /// counts.
    stamp: u64,
    /// The newest one is an answer of the Tesla API: a record of its stream of the same second does not replace it.
    answer: bool,
}

/// The ends known, in memory only (a start knows none), and how many times samples were stored after a read of what
/// is stored in their time ([`Engine::api_reads_for_tests`]).
#[derive(Default)]
pub(crate) struct ApiEnds {
    ends: std::collections::HashMap<(CarId, Input), ApiEnd>,
    reads: u64,
}

/// What the API inputs told of a car and the background has not taken yet ([`crate::Inner::api_told`]). Work for a car
/// is coalesced while it waits, so an input that sends faster than the car's work runs (a stream under load, a car
/// held by long work) never piles up work items on the shared workers: one [`Work::ApiData`] per car and one
/// [`Work::ApiMeta`] and [`Work::OffCan`] per car and input are queued at most, each taking what waits once it holds
/// the car's lock. What is stored is what each batch or value set would store as its own work item.
#[derive(Default)]
pub(crate) struct Told {
    /// The batches waiting, in the order they came, each stored as it was sent: never joined, as a batch's samples
    /// are seen as the car online between them ([`seen`]), laid after its facts.
    data: std::collections::VecDeque<ApiData>,
    /// A [`Work::ApiData`] for the car is queued and has not taken `data` yet.
    data_queued: bool,
    /// The [`Work::ApiData`] that last took `data` (its own number, [`DATA_TAKERS`]; 0: none yet). One that let
    /// live work in between two batches has them again only when no other took them meanwhile: else the other
    /// stores them (or will, once it has the car back), and the two never hand the car back and forth.
    data_taker: u64,
    /// Per input, the values beside the samples waiting, oldest first, a [`Work::ApiMeta`] queued for each
    /// ([`wait_values`]).
    meta: std::collections::HashMap<Input, Vec<tesla::ApiMeta>>,
    /// Per input, the readings no CAN message carries waiting (when, what), oldest first, a [`Work::OffCan`] queued
    /// for each ([`wait_values`]).
    off_can: std::collections::HashMap<Input, Vec<(u64, model::OffCan)>>,
}

/// A software version a value set names, as it is kept ([`records::note_input_version`]).
fn named_version(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|v| !v.is_empty())
}

/// Adds an input's value set read at `at(&new)` to those waiting for the car's work (oldest first): whether its work
/// is to be queued (none waited). Each set is all the input's values then, so a newer one replaces an older one,
/// save for the version it names (`version`): when one was first and last seen is kept ([`Engine::work_api_meta`],
/// [`records::note_input_version`]), so the first and the last set of a run naming the same version both wait, and
/// a set naming no version waits only while it is the newest. One read before the newest waiting, sent late, is
/// passed over as its work would pass it over once the newest is kept.
pub(crate) fn wait_values<T>(
    waiting: &mut Vec<T>,
    new: T,
    at: impl Fn(&T) -> u64,
    version: impl Fn(&T) -> Option<&str>,
) -> bool {
    let Some(last) = waiting.last() else {
        waiting.push(new);
        return true;
    };
    if at(&new) < at(last) {
        return false;
    }
    if named_version(version(last)).is_none() {
        waiting.pop();
    }
    waiting.push(new);
    while let [.., a, b, c] = waiting.as_slice()
        && let Some(v) = named_version(version(c))
        && named_version(version(b)) == Some(v)
        && named_version(version(a)) == Some(v)
    {
        let between = waiting.len() - 2;
        waiting.remove(between);
    }
    false
}

/// Numbers the [`Work::ApiData`] items as they take a car's data ([`Told::data_taker`]).
static DATA_TAKERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Told {
    /// (`data_taker` alone does not keep the entry: one gone while batches given back waited was taken from, so a
    /// work item back from letting live work in that finds no entry ends, as when another took them)
    fn is_empty(&self) -> bool {
        self.data.is_empty() && !self.data_queued && self.meta.is_empty() && self.off_can.is_empty()
    }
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
        self.note_impossible(car, input, &samples);
        // the car's Now at once (the fast path), the history in the background
        self.live_points(input, car, &samples);
        // (queued before the work goes out, in the order fed, for the car's work queued that has not taken its data
        // yet when there is one: see `api_told`)
        let send = {
            let mut told = lock(&self.inner.api_told);
            let t = told.entry(car).or_default();
            t.data.push_back(ApiData { input, samples, facts });
            !std::mem::replace(&mut t.data_queued, true)
        };
        if send {
            self.send(Work::ApiData { input, car });
        }
    }

    /// What an API input's broker kept of the car's values ([`Sample::is_kept_copy`]), into the car's Now alone, in the
    /// background; returns at once.
    pub fn kept_copy(&self, input: Input, car: CarId, sample: &Sample) {
        if input != Input::Smo && !crate::query::fleet::is_sold(self, car) {
            self.live_points(input, car, std::slice::from_ref(sample));
        }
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
        // (waiting for the car's work queued, when there is one: see `api_told`)
        let send = {
            let mut told = lock(&self.inner.api_told);
            let waiting = told.entry(car).or_default().meta.entry(input).or_default();
            wait_values(waiting, meta, |m| m.at_ms, |m| m.car_version.as_deref())
        };
        if send {
            self.send(Work::ApiMeta { input, car });
        }
    }

    /// TeslaFi's values no CAN message carries, from its poll at `at_ms`: kept in the background; returns at once.
    pub fn off_can(&self, input: Input, car: CarId, at_ms: u64, values: model::OffCan) {
        if values.is_empty() || crate::query::fleet::is_sold(self, car) {
            return;
        }
        self.live_off_can(input, car, at_ms, &values);
        // (waiting for the car's work queued, when there is one: see `api_told`)
        let send = {
            let mut told = lock(&self.inner.api_told);
            let waiting = told.entry(car).or_default().off_can.entry(input).or_default();
            wait_values(waiting, (at_ms, values), |r| r.0, |r| r.1.version.as_deref())
        };
        if send {
            self.send(Work::OffCan { input, car });
        }
    }

    /// Takes what waits of the car's in [`crate::Inner::api_told`] by `take` (the car's work, once it holds the car's
    /// lock: what comes after is the next work's), the car's entry gone once nothing waits.
    fn take_api_told<T>(&self, car: CarId, take: impl FnOnce(&mut Told) -> T) -> T {
        let mut told = lock(&self.inner.api_told);
        let t = told.entry(car).or_default();
        let got = take(t);
        if t.is_empty() {
            told.remove(&car);
        }
        got
    }

    /// Tests: [`Engine::work_api_meta`] for `meta` as if it was all of the input's waiting for the car.
    #[cfg(test)]
    pub(crate) fn work_api_meta_for_tests(&self, input: Input, car: CarId, meta: tesla::ApiMeta) -> Result<()> {
        lock(&self.inner.api_told).entry(car).or_default().meta.insert(input, vec![meta]);
        self.work_api_meta(input, car)
    }

    /// Keeps an input's values no CAN message carries waiting for the car, oldest first (its newest reading wins) and
    /// tells the car's Now; a reading that names a new software version is an update row too
    /// ([`Engine::put_input_update`]). A reading that fails to be kept leaves the others kept: the first error is
    /// returned.
    pub(crate) fn work_off_can(&self, input: Input, car: CarId) -> Result<()> {
        let mut first_err = None;
        let mut newer = false;
        {
            let l = self.car_lock(car);
            let _held = self.lock_live_named(car, &l, &format!("{input:?}'s readings"));
            let waiting = self.take_api_told(car, |t| t.off_can.remove(&input)).unwrap_or_default();
            for (at_ms, values) in waiting {
                let version = values.version.clone();
                // (the update row with the Now lock let go: `put_off_can` holds it only while it keeps the values)
                let r = self.put_off_can(input, car, at_ms, values).and_then(|kept| {
                    if let Some(v) = version.as_deref() {
                        self.put_input_update(input, car, at_ms, v)?;
                    }
                    Ok(kept)
                });
                match r {
                    Ok(kept) => newer |= kept,
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
        }
        // (the fast path sent it already when it kept it first)
        if newer {
            self.emit_now(car);
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Keeps an input's values no CAN message carries, unless a newer reading is kept (or the very same one):
    /// whether they were kept. Under the car's Now lock only ([`Engine::now_lock`]), so the fast path can.
    pub(crate) fn put_off_can(&self, input: Input, car: CarId, at_ms: u64, values: model::OffCan) -> Result<bool> {
        let l = self.now_lock(car);
        let _now = lock(&l);
        // (the time it holds the Now lock, which the car's live merges wait for)
        let t = std::time::Instant::now();
        let r = self.put_off_can_locked(input, car, at_ms, values);
        self.inner.live.note_spent(crate::live::Spend::OffCan, t);
        r
    }

    fn put_off_can_locked(&self, input: Input, car: CarId, at_ms: u64, values: model::OffCan) -> Result<bool> {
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
        let (before, now) = ((kept.at_ms, &kept.values), (at_ms, &values));
        self.update_heard(input, car, before, now);
        let installing = Installing::after(kept.installing.as_ref(), before, now);
        let list_again = installing != kept.installing || values.version != kept.values.version;
        records::put_off_can_of(db, car, input, &records::TeslafiOffCan { at_ms, values, installing })?;
        if list_again {
            crate::query::now::listed_forget(self, car);
        }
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
        let list_again = self.api_meta_over(input, car, &mut rec, meta);
        records::put_api_meta(db, car, input, &rec)?;
        if list_again {
            crate::query::now::listed_forget(self, car);
        }
        Ok(true)
    }

    /// Puts an API input's newer values into its record `rec`, with what they say of an update: whether the list of
    /// cars is to read the car again for it (once `rec` is written).
    fn api_meta_over(&self, input: Input, car: CarId, rec: &mut records::ApiMetaRec, meta: tesla::ApiMeta) -> bool {
        let (before, now) = ((rec.meta.at_ms, &rec.meta.off_can), (meta.at_ms, &meta.off_can));
        self.update_heard(input, car, before, now);
        let installing = Installing::after(rec.installing.as_ref(), before, now);
        let list_again = installing != rec.installing || now.1.version != before.1.version;
        (rec.meta, rec.installing) = (meta, installing);
        list_again
    }

    /// Whether SMO sends live data for the car (its newest log came in the last few minutes).
    pub fn smo_live(&self, car: CarId) -> bool {
        let now = now_ms();
        records::meta(&self.inner.db, car)
            .ok()
            .and_then(|m| m.arrived_ms(now))
            .is_some_and(|t| now.saturating_sub(t) <= SMO_LIVE_MS)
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

    /// The car a source's vehicle with this whole VIN is for sure: the one car here (not sold) whose whole VIN is
    /// known to be `vin` (an import of its history brought it, or a Tesla API or TeslaFi vehicle matched to it reported
    /// it: [`crate::rehome::vin_tags`], [`Engine::note_whole_vin`]). `None` when no car or more
    /// than one has it, and for anything but a whole VIN; a VIN prefix alone never counts. The Tesla API and TeslaFi
    /// match a vehicle they see for the first time to it at once.
    pub fn car_for_full_vin(&self, vin: &str) -> Result<Option<CarId>> {
        let vin = vin.trim().to_ascii_uppercase();
        if vin.len() != 17 || !vin.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(None);
        }
        let db = &self.inner.db;
        let tag = db.keyed_tag(crate::rehome::VIN_TAG_PURPOSE, &vin);
        // the car a vehicle that reported this VIN is matched to now (one at most)
        let reported = crate::rehome::reported_vin_tags(db)?.get(&tag).copied();
        let mut found = Vec::new();
        for c in crate::rehome::all_cars(db)? {
            if !crate::query::fleet::is_sold(self, c.id)
                && (reported == Some(c.id) || crate::rehome::vin_tags(db, c.id)?.contains(&tag))
            {
                found.push(c.id);
            }
        }
        Ok(if found.len() == 1 { found.first().copied() } else { None })
    }

    /// Notes that `car` has this whole VIN: a Tesla API or TeslaFi vehicle matched to it (by an admin, by its VIN, or
    /// as a new car) reported it. Kept as a keyed hash apart from the ones imports bring
    /// ([`crate::rehome::reported_vin_tags`]), so another source's vehicle of that VIN is matched to the car at once
    /// ([`Engine::car_for_full_vin`]). A VIN is one vehicle: noted for one car at a time, so a vehicle an admin moves
    /// to another car takes its VIN along (and one moved off a car takes it away: [`Engine::forget_reported_vins`]).
    /// Nothing is kept for anything but a whole VIN, for a car that is gone, for a car an import already gave this VIN,
    /// or for a car whose known VIN prefix is not this VIN's (a match an admin got wrong does not mark the car with
    /// another car's VIN). `Ok(true)`: newly kept for this car.
    pub fn note_whole_vin(&self, car: CarId, vin: &str) -> Result<bool> {
        let vin = vin.trim().to_ascii_uppercase();
        if vin.len() != 17 || !vin.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(false);
        }
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let db = &self.inner.db;
        let Some(c) = db.car(car)? else { return Ok(false) };
        let prefix = c.vin.as_ref().map(|v| v.vin_prefix.to_ascii_uppercase()).unwrap_or_default();
        if !vin.starts_with(&prefix) {
            return Ok(false);
        }
        let tag = db.keyed_tag(crate::rehome::VIN_TAG_PURPOSE, &vin);
        if crate::rehome::vin_tags(db, car)?.contains(&tag) {
            return Ok(false);
        }
        // (one writer of the reported tags at a time: two pollers noting at once lose neither)
        let _one = lock(&self.inner.claim);
        let mut reported = crate::rehome::reported_vin_tags(db)?;
        if reported.get(&tag) == Some(&car) {
            return Ok(false);
        }
        reported.insert(tag, car);
        crate::rehome::put_reported_vin_tags(db, &reported)?;
        Ok(true)
    }

    /// A Tesla API or TeslaFi vehicle is no longer matched to `car` (an admin matched it to another car, unmatched or
    /// left it out, or removed its account): the whole VINs vehicles reported for `car` no longer count for it
    /// ([`Engine::note_whole_vin`]). Every one of them goes, not only that vehicle's (the engine never kept which
    /// vehicle reported which): a vehicle still matched to the car notes its VIN again once its poller starts again
    /// (the server's next start), and until then a vehicle of that VIN another source sees first waits for an admin. The ones imports brought stay. Returns how many went.
    pub fn forget_reported_vins(&self, car: CarId) -> Result<usize> {
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let db = &self.inner.db;
        let _one = lock(&self.inner.claim);
        let mut reported = crate::rehome::reported_vin_tags(db)?;
        let before = reported.len();
        reported.retain(|_, c| *c != car);
        let gone = before - reported.len();
        if gone > 0 {
            crate::rehome::put_reported_vin_tags(db, &reported)?;
        }
        Ok(gone)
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
        self.make_api_car(new, input, now_ms())
    }

    /// [`Self::api_new_car_for`] for the choice `ask` names (an account's vehicle an admin chose a new car for): asked
    /// again with it, until [`Self::api_new_car_done`], it gives the car made then while there is one. The moment the
    /// car is made (no other car's) is written down before it is, so a stop at any point between the car and its match
    /// being saved never makes a second, empty car.
    pub fn api_new_car_asked(&self, ask: &str, new: &tesla::NewCar, input: Input) -> Result<CarId> {
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let _one = lock(&self.inner.claim);
        let db = &self.inner.db;
        let mut asks: BTreeMap<String, u64> = records::get(db, records::NS, NEW_CARS_KEY)?.unwrap_or_default();
        let cars = crate::rehome::all_cars(db)?;
        if let Some(made) = asks.get(ask).and_then(|t| cars.iter().find(|c| c.created_ms == *t)) {
            return Ok(made.id);
        }
        let mut created_ms = now_ms();
        while cars.iter().any(|c| c.created_ms == created_ms) || asks.values().any(|t| *t == created_ms) {
            created_ms += 1;
        }
        asks.insert(ask.to_string(), created_ms);
        records::put(db, records::NS, NEW_CARS_KEY, &asks)?;
        self.make_api_car(new, input, created_ms)
    }

    /// The match to the car made for `ask` is saved, or an admin chooses a new car anew: the next ask makes another
    /// ([`Self::api_new_car_asked`]).
    pub fn api_new_car_done(&self, ask: &str) -> Result<()> {
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let _one = lock(&self.inner.claim);
        let db = &self.inner.db;
        let mut asks: BTreeMap<String, u64> = records::get(db, records::NS, NEW_CARS_KEY)?.unwrap_or_default();
        if asks.remove(ask).is_some() {
            records::put(db, records::NS, NEW_CARS_KEY, &asks)?;
        }
        Ok(())
    }

    /// The body of [`Self::api_new_car_for`]: the caller holds a writer and the claim lock.
    fn make_api_car(&self, new: &tesla::NewCar, input: Input, created_ms: u64) -> Result<CarId> {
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
            created_ms,
            inputs: Inputs::from(input),
        })?;
        self.emit(Event::Fleet { car: car.id, change: "added", name: Some(name) });
        Ok(car.id)
    }

    /// Stores all of what the APIs sent for the car and is not stored yet, in the order it came (taken once the car's
    /// lock is held here: what comes after is the next work's, [`crate::Inner::api_told`]), then has it built. A batch
    /// that fails to store leaves the others stored (each as its own work item would): the first error is returned.
    /// Once the engine is stopping, the first batch is stored and the rest let go, as work items not started are
    /// ([`STOPPED_HERE`](crate::STOPPED_HERE)): a stop never waits for a held car's whole backlog. Between two
    /// batches, live work waiting for the car's lock has it first ([`Engine::let_live_in`]): the batches not stored
    /// yet go back in front of what came since, so whichever work has the car next stores them first. When another
    /// of these work items for the car is queued then (data came since), or took them while this one waited for the
    /// car again, it stores them and this one ends there: the two never hand the car back and forth a batch at a
    /// time.
    pub(crate) fn work_api_data(&self, car: CarId) -> Result<()> {
        let mut first_err = None;
        let mut stored = false;
        {
            let me = DATA_TAKERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let l = self.car_lock(car);
            let mut held = self.lock_live(car, &l);
            let mut waiting = self.take_api_told(car, |t| {
                t.data_queued = false;
                t.data_taker = me;
                std::mem::take(&mut t.data)
            });
            // batches stored, in all and since the car's lock was last taken
            let (mut i, mut this_hold) = (0, 0);
            while let Some(ApiData { input, samples, facts }) = waiting.pop_front() {
                // (the batch this work item would have carried on its own is stored: the others are as work items
                // not started, let go by a stop)
                if i > 0 && self.is_stopping() {
                    tracing::debug!("car {car}: {} batches of API data let go, the server stopping", waiting.len() + 1);
                    first_err.get_or_insert(crate::Error::Other(crate::STOPPED_HERE.into()));
                    break;
                }
                // (one batch at least per hold, so live work waiting all along never keeps these from being stored)
                if this_hold > 0 && self.live_waiting(car) {
                    waiting.push_front(ApiData { input, samples, facts });
                    // (this one is still the last to have taken them: another takes only with the car's lock, and
                    // the entry may have gone once this one took them all)
                    let next_takes_them = self.take_api_told(car, |t| {
                        while let Some(d) = waiting.pop_back() {
                            t.data.push_front(d);
                        }
                        t.data_taker = me;
                        t.data_queued
                    });
                    drop(held);
                    if next_takes_them {
                        break;
                    }
                    self.let_live_in(car);
                    held = self.lock_live(car, &l);
                    // (the batches are this one's again only when no other work item took them meanwhile or is
                    // queued to: `data_queued` stays as it is, true until that one has taken them)
                    let Some(again) = self.take_api_told(car, |t| {
                        (!t.data_queued && t.data_taker == me).then(|| std::mem::take(&mut t.data))
                    }) else {
                        break;
                    };
                    waiting = again;
                    this_hold = 0;
                    continue;
                }
                (i, this_hold) = (i + 1, this_hold + 1);
                let _by = self.held_by(car, &format!("{input:?}'s new data stored ({} samples)", samples.len()));
                match self.api_store(input, car, samples, facts) {
                    Ok(()) => stored = true,
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
        }
        if stored {
            self.schedule_api(car);
        }
        first_err.map_or(Ok(()), Err)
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
        let samples = normalized(input, samples);
        let mut spans: Vec<ApiSpan> = facts.into_iter().filter(|f| f.end_ms > f.start_ms).collect();
        spans.extend(seen(&samples));
        // (a span that ends where it starts covers no day: never laid, and never a day loop to the end of time)
        spans.retain(|f| f.end_ms > f.start_ms);
        if samples.is_empty() && spans.is_empty() {
            return Ok(());
        }
        let a = spans.iter().map(|s| s.start_ms).chain(samples.first().map(|s| s.t_ms)).min().unwrap_or(0);
        let b = spans.iter().map(|s| s.end_ms).chain(samples.last().map(|s| s.t_ms + 1000)).max().unwrap_or(a + 1);
        self.put_api_samples(input, car, &samples)?;
        // (stored as they are; the Now and the fix known take what can be right)
        let told = self.guarded(car, &samples, input)?;
        self.api_stored_told(car, false);
        // (the newest fix an API stored, known should a merge not be able to read the store's: noted once the store
        // finds it, the input's newest time in its small records put down, never before: a merge reading the store's
        // newest fix in between reads around the time before, and its read, made after the note, would step the fix
        // known back to an older one, or to none for an input's first data)
        let stored_fix = crate::live_gps::newest_fix_in(&told, input);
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
        if !told.is_empty() {
            self.note_now_from(car, &told, input)?;
        }
        Ok(())
    }

    /// An API input's samples ([`normalized`]) merged into what is stored of them (a second sent again is stored as
    /// the newer). What is stored in their time is read first, but for the live readings that go on from the newest
    /// one stored ([`ApiEnd`]): nothing stored can be in their time then but the newest second itself, which they
    /// replace. The read opens the whole day, with every reading written to it since it was last folded. The car's
    /// lock is held. (Of the Tesla API, a second's answer stays when a record of its stream comes for the same second,
    /// as in [`normalized`].)
    fn put_api_samples(&self, input: Input, car: CarId, samples: &[Sample]) -> Result<()> {
        let (Some(first), Some(last)) = (samples.first(), samples.last()) else { return Ok(()) };
        let answer = |s: &Sample| input == Input::TeslaApi && !is_record(s);
        let db = &self.inner.db;
        let stream = Stream::from(input);
        let (x, y) = (first.t_ms, last.t_ms + 1000);
        let day_ms = last.t_ms - last.t_ms % records::DAY_MS;
        let day_end = day_ms.saturating_add(records::DAY_MS);
        // (taken out, and put back only once all below went well: after any error the next samples read)
        let end = lock(&self.inner.api_ends).ends.remove(&(car, input));
        let goes_on = end.is_some_and(|e| {
            e.day_ms == day_ms
                && x >= e.last_ms
                && !(e.answer && x == e.last_ms && !answer(first))
                && db.days_stamp::<Sample>(car, stream, day_ms, day_end).is_ok_and(|s| s == e.stamp)
        });
        let (newest, answered) = if goes_on {
            #[cfg(debug_assertions)]
            {
                let there = db.read_points::<Sample>(car, stream, x, day_end)?;
                assert!(there.iter().all(|p| p.t_ms == x), "nothing is stored after the newest second known");
            }
            db.write_points(car, stream, x, y, samples)?;
            (last.t_ms, answer(last))
        } else {
            lock(&self.inner.api_ends).reads += 1;
            // (to the end of the last sample's day, which is opened whole anyway: its newest sample is then known,
            // whatever stored it, a server before this one too)
            let mut old = db.read_points::<Sample>(car, stream, x, y.max(day_end))?;
            // (an answer stored in the newest second stays there, whatever comes for it)
            let mut newest = (last.t_ms, answer(last));
            if let Some(o) = old.last().filter(|o| o.t_ms >= last.t_ms) {
                newest = (o.t_ms, answer(o) || (o.t_ms == last.t_ms && answer(last)));
            }
            old.truncate(old.partition_point(|p| p.t_ms < y));
            let stays =
                |s: &Sample| !answer(s) && old.binary_search_by_key(&s.t_ms, |o| o.t_ms).is_ok_and(|i| answer(&old[i]));
            if samples.iter().any(stays) {
                let new: Vec<Sample> = samples.iter().filter(|&s| !stays(s)).cloned().collect();
                db.write_points(car, stream, x, y, &merge_points(old, &new))?;
            } else {
                db.write_points(car, stream, x, y, &merge_points(old, samples))?;
            }
            newest
        };
        // (TeslaFi's are always read: its stored samples are dated again now and then, and it is polled about once a
        // minute)
        if input != Input::TeslafiApi
            && let Ok(stamp) = db.days_stamp::<Sample>(car, stream, day_ms, day_end)
        {
            let end = ApiEnd { day_ms, last_ms: newest, stamp, answer: answered };
            lock(&self.inner.api_ends).ends.insert((car, input), end);
        }
        Ok(())
    }

    /// Tests and measurements: what is known of the ends of the cars' stored API data forgotten, as by a restart.
    #[doc(hidden)]
    pub fn forget_api_ends_for_tests(&self) {
        lock(&self.inner.api_ends).ends.clear();
    }

    /// Tests and measurements: how many times API samples were stored after a read of what is stored in their time.
    #[doc(hidden)]
    pub fn api_reads_for_tests(&self) -> u64 {
        lock(&self.inner.api_ends).reads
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
        // (first: what is found is left out of what is built)
        // (one that fails, a day of another input that does not read, does not keep the car's data from its build)
        if let Err(e) = self.check_new_records(car) {
            tracing::warn!(car, error = %e, "the new records of Tesla's stream could not be looked through");
        }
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
    /// and Now. The input's values waiting for the car are kept oldest first ([`Told::meta`]); a set that fails to be
    /// kept leaves the others kept: the first error is returned.
    pub(crate) fn work_api_meta(&self, input: Input, car: CarId) -> Result<()> {
        let l = self.car_lock(car);
        let _held = self.lock_live_named(car, &l, &format!("{input:?}'s values"));
        let mut first_err = None;
        for meta in self.take_api_told(car, |t| t.meta.remove(&input)).unwrap_or_default() {
            if let Err(e) = self.keep_api_meta(input, car, meta) {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// [`Engine::work_api_meta`] for one value set, the car's lock held.
    fn keep_api_meta(&self, input: Input, car: CarId, meta: tesla::ApiMeta) -> Result<()> {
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
        // (the fast path keeps each set's values as it comes, the car held or not, so the values kept may well be newer
        // than this set's by now: its version and name are judged by when a version was last seen, which only this
        // work keeps, so a set waiting that names a new version is seen when it was read, not when the newest set was;
        // its values are kept only when newer than those kept)
        let fresh = rec.version_seen_ms.is_none_or(|s| meta.at_ms >= s);
        if !fresh && meta.at_ms < rec.meta.at_ms {
            return Ok(());
        }
        let version = meta.car_version.as_ref().map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && fresh);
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
        if let Some(name) = meta.display_name.as_deref().map(str::trim).filter(|n| !n.is_empty() && fresh) {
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
            let mut list_again = version.is_some() && version != rec.version;
            let mut rec = records::api_meta(db, car, input)?;
            if let Some(v) = version {
                records::note_input_version(db, car, input, &v, meta.at_ms)?;
                rec.version = Some(v);
                rec.version_seen_ms = Some(meta.at_ms);
            }
            // (values the fast path kept meanwhile that are newer stay)
            if meta.at_ms > rec.meta.at_ms {
                list_again |= self.api_meta_over(input, car, &mut rec, meta);
            } else if meta.at_ms == rec.meta.at_ms {
                rec.meta = meta;
            }
            records::put_api_meta(db, car, input, &rec)?;
            if list_again {
                crate::query::now::listed_forget(self, car);
            }
        }
        // (the Now read with the car's Now lock let go)
        self.emit_now(car);
        Ok(())
    }

    /// A version TeslaFi or the local TeslaMate read at `at_ms` that the input began saying then, after another: an
    /// update row (source live, naming the input), from just after the input last said the old one until this
    /// reading, as the Tesla API's ([`Engine::keep_api_meta`]). Judged by the input's version stretches
    /// ([`records::input_versions`], which the fast path may have noted already), so a reading worked again writes
    /// nothing new; the first version an input ever says is no update. The car's lock is held.
    pub(crate) fn put_input_update(&self, input: Input, car: CarId, at_ms: u64, version: &str) -> Result<()> {
        let version = version.trim();
        // (the Tesla API's rows are its values' own: `keep_api_meta`)
        if input == Input::TeslaApi || !crate::query::software::valid_version(version) {
            return Ok(());
        }
        let db = &self.inner.db;
        let seen = records::input_versions(db, car)?;
        let mine: Vec<&records::VersionSeen> = seen.iter().filter(|s| s.input == input).collect();
        let Some(k) = mine.iter().position(|s| s.first_ms == at_ms && s.version == version) else { return Ok(()) };
        let Some(prev) = k.checked_sub(1).map(|j| mine[j]).filter(|p| p.version != version) else { return Ok(()) };
        let start = prev.last_ms.saturating_add(1000).min(at_ms);
        if db.get::<UpdateRow>(car, timeline::drive_id(car, start))?.is_some() {
            return Ok(());
        }
        self.put_api_update(input, car, start, Some(at_ms), version)
    }

    pub(crate) fn put_api_update(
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
        // (the lists date the row by its end, the first reading of the new version)
        let to_ms = end_ms.map_or(b, |e| b.max(e.saturating_add(1)));
        self.emit(Event::Rows { car, kinds: vec!["updates"], from_ms: a, to_ms });
        Ok(())
    }

    /// The local TeslaMate's samples `pts`, read from `lo` on, without a battery % it had sent before
    /// ([`timeline::sample::drop_carried_soc`], rules-8), and without an odometer or range sent before while the car is
    /// not in use ([`timeline::sample::drop_repeated`], rules-14), judged after the newest of each stored before `lo`
    /// (looked for up to [`TESLAMATE_LOOK_BACK_MS`] back, nearest first), so a read's first sample with one is judged
    /// as in a longer one.
    pub(crate) fn teslamate_judged(db: &db::Db, car: CarId, lo: u64, mut pts: Vec<Sample>) -> db::Result<Vec<Sample>> {
        // (whenever a sample of the read carries a %: the first that does is judged against the one stored before,
        // whatever the samples before it in the read carry)
        let (soc, usable) = if pts.iter().any(|p| p.soc.is_some() || p.extra.usable_soc.is_some()) {
            Self::teslamate_newest_soc(db, car, lo)?
        } else {
            (None, None)
        };
        timeline::sample::drop_carried_soc_after(&mut pts, soc, usable);
        // (only those the read has: a car that never sends an ideal range costs no look for one)
        let has = |f: fn(&Sample) -> Option<f64>| pts.iter().any(|p| f(p).is_some());
        let wanted = [has(|p| p.odometer_km), has(|p| p.range_km), has(|p| p.ideal_range_km)];
        if wanted.contains(&true) {
            let last = Self::teslamate_newest(db, car, lo, timeline::sample::REPEATED, wanted)?;
            timeline::sample::drop_repeated(&mut pts, last);
        }
        Ok(pts)
    }

    #[cfg(test)]
    fn teslamate_points(db: &db::Db, car: CarId, lo: u64, hi: u64) -> db::Result<Vec<Sample>> {
        let pts = db.read_points::<Sample>(car, Stream::from(Input::TeslamateLocal), lo, hi)?;
        Self::teslamate_judged(db, car, lo, pts)
    }

    /// The newest battery % the local TeslaMate's stream holds before `before_ms` (looked for up to
    /// [`TESLAMATE_LOOK_BACK_MS`] back, nearest first) and its usable %, which no stored sample has (it is kept in the
    /// Now alone, so none is known here).
    pub(crate) fn teslamate_newest_soc(
        db: &db::Db,
        car: CarId,
        before_ms: u64,
    ) -> db::Result<(Option<f64>, Option<f64>)> {
        let [soc] = Self::teslamate_newest(db, car, before_ms, ["soc"], [true])?;
        Ok((soc, None))
    }

    /// The newest value of each of `fields` the local TeslaMate's stream holds before `before_ms` (looked for up to
    /// [`TESLAMATE_LOOK_BACK_MS`] back). Read a UTC day at a time, nearest first, until each `wanted` is found (the
    /// others may be left `None`): a day's file is decoded whole however little of it is asked for.
    fn teslamate_newest<const N: usize>(
        db: &db::Db,
        car: CarId,
        before_ms: u64,
        fields: [&str; N],
        wanted: [bool; N],
    ) -> db::Result<[Option<f64>; N]> {
        let floor = before_ms.saturating_sub(TESLAMATE_LOOK_BACK_MS);
        let mut newest = [None; N];
        let mut to = before_ms;
        while to > floor && newest.iter().zip(wanted).any(|(v, wanted)| wanted && v.is_none()) {
            let from = ((to - 1) / records::DAY_MS * records::DAY_MS).max(floor);
            let f = match db.read_fields::<Sample>(car, Stream::from(Input::TeslamateLocal), from, to, &fields) {
                // (a damaged day before the read has nothing to judge by, and costs the read none of its own)
                Err(err) if err.is_damage() => db::Fields::default(),
                f => f?,
            };
            for (name, column) in &f.values {
                if let Some(k) = fields.iter().position(|n| n == name)
                    && newest[k].is_none()
                {
                    newest[k] = column.iter().rev().find_map(|v| *v);
                }
            }
            to = from;
        }
        Ok(newest)
    }

    /// A drive's or a stretch's live samples, as the timeline was built from them (SMO's, the Tesla API's, TeslaFi's
    /// API's and the local TeslaMate's, fused in the car's order), and the seconds that are not SMO's alone
    /// ([`timeline::Fused::marks`]). A damaged day around the stretch costs what it would have filled; one of the
    /// stretch itself fails.
    pub(crate) fn live_fused(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<LiveFused> {
        self.live_fused_by(car, from_ms, to_ms, true)
    }

    /// [`Engine::live_fused`], without SMO's fixes when not `smo_fixes` (they are known to disagree with the others').
    pub(crate) fn live_fused_by(&self, car: CarId, from_ms: u64, to_ms: u64, smo_fixes: bool) -> Result<LiveFused> {
        let db = &self.inner.db;
        let met = db.damage_met(car);
        let fused = self.fused_past_damage(car, from_ms, to_ms, smo_fixes)?;
        if db.damage_met(car) != met {
            for input in self.source_order(car).iter() {
                db.read_points::<Sample>(car, Stream::from(input), from_ms, to_ms)?;
            }
        }
        Ok(fused)
    }

    /// [`Engine::live_fused`] without the days that do not read, also the stretch's own.
    pub(crate) fn live_fused_past_damage(&self, car: CarId, from_ms: u64, to_ms: u64) -> Result<LiveFused> {
        self.fused_past_damage(car, from_ms, to_ms, true)
    }

    fn fused_past_damage(&self, car: CarId, from_ms: u64, to_ms: u64, smo_fixes: bool) -> Result<LiveFused> {
        let p = &self.inner.opts.fuse;
        let order = self.source_order(car);
        // each input's samples, read as far around the window as its place in the car's order fills seconds
        let mut by = Vec::new();
        for (rank, input) in order.iter().enumerate() {
            let m = p.read_margin_ms(input, rank);
            let (lo, hi) = (from_ms.saturating_sub(m), to_ms.saturating_add(m));
            let mut points = self.input_points_past_damage(car, input, lo, hi)?;
            if input == Input::Smo && !smo_fixes {
                points.iter_mut().for_each(|s| *s = crate::live_gps::without_position(s));
            }
            by.push((points, input));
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
        // a stored sample keeps no usable % (`teslamate_newest_soc` stops at the % for that reason)
        let mut usable = at(day + 7 * h, Some(82.0), 103.0);
        usable.extra.usable_soc = Some(80.5);
        db.write_points(car, Stream::from(Input::TeslamateLocal), day + 7 * h, day + 8 * h, &[usable]).unwrap();
        assert_eq!(Engine::teslamate_newest_soc(&db, car, day + 8 * h).unwrap(), (Some(82.0), None));
    }

    /// The odometer in a read of a parked car: judged against the one stored before the read, as in a longer one.
    #[test]
    fn an_odometer_sent_before_the_read_is_left_out_of_it() {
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
        let (h, day) = (3_600_000, 1_780_000_000_000);
        let stored = [at(day, None, 100.0), at(day + 5 * h, None, 100.0), at(day + 30 * h, None, 101.0)];
        db.write_points(car, Stream::from(Input::TeslamateLocal), day, day + 31 * h, &stored).unwrap();
        let odo = |lo: u64| -> Vec<Option<f64>> {
            let read = Engine::teslamate_points(&db, car, lo, day + 31 * h).unwrap();
            read.iter().map(|p| p.odometer_km).collect()
        };
        assert_eq!(odo(day), [Some(100.0), None, Some(101.0)]);
        assert_eq!(odo(day + 4 * h), [None, Some(101.0)]);
    }

    /// The newest % stored before a moment, read by days and as a column, is the one whole samples give; and no usable
    /// % is looked for, as no stored sample has one (this fails once samples store it: then it must be looked for).
    #[test]
    fn the_newest_percent_stored_is_the_one_the_whole_samples_give() {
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
        let stream = Stream::from(Input::TeslamateLocal);
        let (min, h) = (60_000, 3_600_000);
        let midnight = 20_600 * records::DAY_MS;
        // asked for at midnight, just after it, by day and just before the next
        for before in [midnight, midnight + 5 * min, midnight + 13 * h, midnight + 24 * h - 1000] {
            let edge = TESLAMATE_LOOK_BACK_MS;
            for (age, found) in [
                (Some(30 * min), true),
                (Some(5 * h), true),
                (Some(30 * h), true),
                (Some(edge), true),
                (Some(edge + 1000), false),
                (None, false),
            ] {
                let mut pts = Vec::new();
                if let Some(age) = age {
                    pts.push(at(before - age - 10 * h, Some(61.0), 1.0));
                    pts.push(at(before - age, Some(62.0), 2.0));
                }
                // samples without a % since, and one of the very moment, which is not before it
                pts.push(at(before - 20 * min, None, 3.0));
                pts.push(at(before - 1000, None, 4.0));
                pts.push(at(before, Some(63.0), 5.0));
                db.write_points(car, stream, before - 96 * h, before + h, &pts).unwrap();
                let whole = db.read_points::<Sample>(car, stream, before - edge, before).unwrap();
                let want = whole.iter().rev().find_map(|p| p.soc);
                assert_eq!(want, found.then_some(62.0), "{before} {age:?}");
                assert_eq!(Engine::teslamate_newest_soc(&db, car, before).unwrap(), (want, None), "{before} {age:?}");
            }
        }
        let mut usable = at(midnight, Some(70.0), 6.0);
        usable.extra.usable_soc = Some(68.0);
        db.write_points(car, stream, midnight, midnight + h, &[usable]).unwrap();
        let back = db.read_points::<Sample>(car, stream, midnight, midnight + h).unwrap();
        assert_eq!(back.iter().map(|p| (p.soc, p.extra.usable_soc)).collect::<Vec<_>>(), [(Some(70.0), None)]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod api_order_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn kit() -> (tempfile::TempDir, Engine, CarId) {
        kit_with(false)
    }

    /// [`kit`], the fast path on or off (`live_now`).
    fn kit_with(live_now: bool) -> (tempfile::TempDir, Engine, CarId) {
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
        let opts = crate::Options { live_now, ..crate::Options::default() };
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

    /// A poller that could not save the match (or a server stopped before it) asks again: the car made then. The next
    /// choice of a new car, or another vehicle, makes another.
    #[test]
    fn a_new_car_asked_for_again_is_the_one_made_before_until_its_match_is_saved() {
        use tesla::Sink as _;
        let (_dir, e, _) = kit();
        let sink = TeslaSink::new(e.clone());
        let new = tesla::NewCar { vin_prefix: None, model: None, year: None, display_name: Some("Made-up".into()) };
        let car = sink.new_car_for("ta1/5/tv1", &new).unwrap();
        assert_eq!(sink.new_car_for("ta1/5/tv1", &new).unwrap(), car);
        let other = sink.new_car_for("ta1/5/tv2", &new).unwrap();
        assert_ne!(other, car);
        assert_eq!(sink.new_car_for("ta1/5/tv1", &new).unwrap(), car);
        sink.new_car_done("ta1/5/tv1");
        let again = sink.new_car_for("ta1/5/tv1", &new).unwrap();
        assert!(![car, other].contains(&again));
        assert_eq!(sink.new_car_for("ta1/5/tv2", &new).unwrap(), other);
        // written down, then stopped before the car was made: it is made now
        let asks = BTreeMap::from([("ta2/5/tv1".to_string(), 1_u64)]);
        records::put(&e.inner.db, records::NS, NEW_CARS_KEY, &asks).unwrap();
        let made = sink.new_car_for("ta2/5/tv1", &new).unwrap();
        assert!(![car, other, again].contains(&made));
        assert_eq!(e.inner.db.car_ids().unwrap().len(), 5);
    }

    /// The same for the local TeslaMate's cars.
    #[test]
    fn a_new_car_of_the_local_teslamate_is_made_once_until_its_match_is_saved() {
        use tmlocal::Sink as _;
        let (_dir, e, _) = kit();
        let sink = TeslamateLocalSink::new(e);
        let new = tesla::NewCar { vin_prefix: None, model: None, year: None, display_name: Some("Made-up".into()) };
        let car = sink.new_car_for("tm/5/1", &new).unwrap();
        assert_eq!(sink.new_car_for("tm/5/1", &new).unwrap(), car);
        sink.new_car_done("tm/5/1");
        assert_ne!(sink.new_car_for("tm/5/1", &new).unwrap(), car);
    }

    fn new_car(e: &Engine, name: &str) -> CarId {
        e.inner
            .db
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
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id
    }

    /// The work items queued (the engine not running: what the shared workers would take), as `(kind, car, input)`.
    fn queued(e: &Engine) -> Vec<(&'static str, CarId, Input)> {
        let mut rx = lock(&e.inner.rx).take().unwrap();
        let mut out = Vec::new();
        while let Ok(w) = rx.try_recv() {
            out.push(match w {
                Work::ApiData { input, car, .. } => ("data", car, input),
                Work::ApiMeta { input, car, .. } => ("meta", car, input),
                Work::OffCan { input, car, .. } => ("off_can", car, input),
                _ => continue,
            });
        }
        *lock(&e.inner.rx) = Some(rx);
        out
    }

    fn speed_at(t_ms: u64, kmh: f64) -> Sample {
        Sample { t_ms, speed_kmh: Some(kmh), ..Sample::default() }
    }

    fn stored(e: &Engine, car: CarId, input: Input, a: u64, b: u64) -> Vec<(u64, Option<f64>)> {
        e.inner
            .db
            .read_points::<Sample>(car, Stream::from(input), a, b)
            .unwrap()
            .iter()
            .map(|s| (s.t_ms, s.speed_kmh))
            .collect()
    }

    /// Batch `i` of a made-up stream from `t`: seconds `2i` and `2i + 1` (speed `i`), and the second before them sent
    /// again with a newer value (speed `200 + i`), as a stream sends a second it had sent part of.
    fn batch(t: u64, i: u64) -> Vec<Sample> {
        let mut b = Vec::new();
        if i > 0 {
            b.push(speed_at(t + (2 * i - 1) * 1000, (200 + i) as f64));
        }
        b.push(speed_at(t + 2 * i * 1000, i as f64));
        b.push(speed_at(t + (2 * i + 1) * 1000, i as f64));
        b
    }

    /// What `n` batches of [`batch`] leave stored, second by second.
    fn batches_stored(t: u64, n: u64) -> Vec<(u64, Option<f64>)> {
        (0..2 * n)
            .map(|s| {
                let i = s / 2;
                let v = if s % 2 == 1 && i + 1 < n { 200 + i + 1 } else { i };
                (t + s * 1000, Some(v as f64))
            })
            .collect()
    }

    /// A batch stored now, as the car's work stores it.
    fn put(e: &Engine, car: CarId, input: Input, samples: Vec<Sample>) -> Result<()> {
        e.api_store_for_tests(input, car, samples, Vec::new())
    }

    /// The batch is stored; whether what is stored in its time was read first.
    fn put_read(e: &Engine, car: CarId, input: Input, samples: Vec<Sample>) -> bool {
        let before = e.api_reads_for_tests();
        put(e, car, input, samples).unwrap();
        e.api_reads_for_tests() > before
    }

    /// Every shape of batch leaves the points a read before each write leaves: the same second twice, a gap, one that
    /// overlaps the newest seconds, a late one, one across midnight, a day before, and two inputs in turn.
    #[test]
    fn readings_stored_without_a_read_leave_the_points_a_read_before_each_leaves() {
        let (_dir, e, car) = kit();
        let always = new_car(&e, "Made-up two");
        let day = 1_800_000_000_000 / records::DAY_MS * records::DAY_MS;
        let t = day + 8 * 3_600_000;
        let (api, local) = (Input::TeslaApi, Input::TeslamateLocal);
        // (when the batch begins, how many seconds, the input)
        let mut batches: Vec<(u64, u64, Input)> = (0..20).map(|i| (t + i * 1000, 1, api)).collect();
        batches.extend([
            (t + 19_000, 1, api),
            (t + 19_000, 3, api),
            (t + 60_000, 1, local),
            (t + 60_000, 5, api),
            (t + 62_000, 6, api),
            (t + 61_000, 1, local),
            (t + 5_000, 2, api),
            (t + 67_000, 1, api),
            (t + 68_000, 1, api),
            (t - 3_600_000, 30, api),
            (t + 69_000, 2, api),
            (day + records::DAY_MS - 2_000, 1, api),
            (day + records::DAY_MS - 2_000, 5, api),
            (day + records::DAY_MS + 2_000, 2, api),
            (day + records::DAY_MS - 1_000, 1, api),
            (day + records::DAY_MS + 4_000, 1, api),
            (t + 61_000, 2, local),
            (day - records::DAY_MS, 4, api),
            (day + records::DAY_MS + 5_000, 1, api),
            (day + 3 * records::DAY_MS, 1, api),
            (day + 3 * records::DAY_MS, 1, api),
        ]);
        let mut want: BTreeMap<(Input, u64), f64> = BTreeMap::new();
        let mut unread = 0;
        for (k, (from, n, input)) in batches.into_iter().enumerate() {
            // (each batch its own speed, so the points say which one stored them)
            let speed = k as f64;
            let samples: Vec<Sample> = (0..n).map(|s| speed_at(from + s * 1000, speed)).collect();
            want.extend(samples.iter().map(|s| ((input, s.t_ms), speed)));
            unread += u32::from(!put_read(&e, car, input, samples.clone()));
            // the other car: what is known forgotten before its batch, so it is always read
            let kept = std::mem::take(&mut *lock(&e.inner.api_ends));
            assert!(put_read(&e, always, input, samples));
            *lock(&e.inner.api_ends) = kept;
            for i in [api, local] {
                let read = |c: CarId| e.inner.db.read_points::<Sample>(c, Stream::from(i), 0, u64::MAX).unwrap();
                assert_eq!(read(car), read(always), "after batch {k}");
                let all: Vec<(u64, Option<f64>)> =
                    want.iter().filter(|((w, _), _)| *w == i).map(|((_, t), v)| (*t, Some(*v))).collect();
                assert_eq!(stored(&e, car, i, 0, u64::MAX), all, "after batch {k}");
            }
        }
        assert!(unread >= 25, "live readings are stored without a read: {unread}");
    }

    /// Which batches are read before: the first of a day, late ones and those over several days; not the ones going
    /// on from the newest second stored. TeslaFi's always are.
    #[test]
    fn only_readings_going_on_from_the_newest_stored_are_not_read_first() {
        let (_dir, e, car) = kit();
        let day = 1_800_000_000_000 / records::DAY_MS * records::DAY_MS;
        let t = day + 8 * 3_600_000;
        let api = Input::TeslaApi;
        let at = |ts: &[u64]| ts.iter().map(|&t| speed_at(t, 1.0)).collect::<Vec<_>>();
        assert!(put_read(&e, car, api, at(&[t])), "the first after a start");
        assert!(!put_read(&e, car, api, at(&[t])), "the same second again");
        assert!(!put_read(&e, car, api, at(&[t, t + 1000])), "from the newest second on");
        assert!(put_read(&e, car, api, at(&[t, t + 2000])), "from before the newest second");
        assert!(!put_read(&e, car, api, at(&[t + 3000])));
        assert!(put_read(&e, car, api, at(&[t - 5000])), "a late one");
        assert!(!put_read(&e, car, api, at(&[t + 3000])), "the newest is still known after a late one");
        assert!(put_read(&e, car, Input::TeslamateLocal, at(&[t + 4000])), "another input knows its own only");
        assert!(!put_read(&e, car, api, at(&[t + 4000])));
        let next = day + records::DAY_MS;
        assert!(put_read(&e, car, api, at(&[next - 1000, next])), "over midnight");
        assert!(!put_read(&e, car, api, at(&[next + 1000])));
        assert!(put_read(&e, car, api, at(&[next + records::DAY_MS])), "another day");
        for s in 0..3 {
            assert!(put_read(&e, car, Input::TeslafiApi, at(&[t + s * 60_000])), "TeslaFi's");
        }
    }

    /// Points something else stored where the next readings go stay: a server stopped after the points were stored
    /// and before the car's small records said so, and a write beside this one's.
    #[test]
    fn points_stored_by_something_else_are_never_written_over_unread() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let (api, stream) = (Input::TeslaApi, Stream::TeslaApi);
        put(&e, car, api, vec![speed_at(t, 1.0)]).unwrap();
        // the points alone, as by a crash between them and the records, newer than the records say
        let points = [speed_at(t + 2000, 2.0), speed_at(t + 4000, 2.0)];
        e.inner.db.write_points(car, stream, t + 2000, t + 5000, &points).unwrap();
        let again = Engine::new(e.inner.db.clone(), e.inner.store.clone(), e.inner.opts.clone());
        assert!(put_read(&again, car, api, vec![speed_at(t + 1000, 3.0), speed_at(t + 3000, 3.0)]));
        assert!(put_read(&again, car, api, vec![speed_at(t + 3000, 4.0), speed_at(t + 5000, 4.0)]));
        let want = [(0, 1.0), (1, 3.0), (2, 2.0), (3, 4.0), (4, 2.0), (5, 4.0)];
        let want: Vec<(u64, Option<f64>)> = want.iter().map(|&(s, v)| (t + s * 1000, Some(v))).collect();
        assert_eq!(stored(&again, car, api, t, t + 60_000), want);
        // a write beside it once the end is known: the day's files are others, so it is read again
        again.inner.db.write_points(car, stream, t + 7000, t + 8000, &[speed_at(t + 7000, 5.0)]).unwrap();
        assert!(put_read(&again, car, api, vec![speed_at(t + 6000, 6.0), speed_at(t + 8000, 6.0)]));
        assert_eq!(
            stored(&again, car, api, t + 6000, t + 60_000),
            [(t + 6000, Some(6.0)), (t + 7000, Some(5.0)), (t + 8000, Some(6.0))]
        );
        assert!(!put_read(&again, car, api, vec![speed_at(t + 9000, 7.0)]));
    }

    /// After a write that failed, whether its points got there or not, the next reading reads what is stored.
    #[test]
    fn a_failed_write_has_the_next_reading_read_what_is_stored() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let day = t / records::DAY_MS * records::DAY_MS;
        let end = day + records::DAY_MS - 1000;
        let api = Input::TeslaApi;
        put(&e, car, api, vec![speed_at(t, 0.0)]).unwrap();
        // a time that can't be kept: nothing of it is stored
        put(&e, car, api, vec![speed_at(db::END_MS + 5000, 9.0)]).unwrap_err();
        assert!(put_read(&e, car, api, vec![speed_at(t + 1000, 1.0)]));
        assert!(!put_read(&e, car, api, vec![speed_at(t + 1000, 1.5)]));
        // a day written whole and cut off once its points are there, the write an error
        e.inner.db.crash_at(Some(db::Crash::BeforeJournalRemoved));
        put(&e, car, api, vec![speed_at(day, 2.0), speed_at(end, 2.0)]).unwrap_err();
        assert!(put_read(&e, car, api, vec![speed_at(end, 3.0)]), "read after a write that failed");
        assert!(!put_read(&e, car, api, vec![speed_at(end, 4.0)]));
        assert_eq!(
            stored(&e, car, api, day, end + 1000),
            [(day, Some(2.0)), (t, Some(0.0)), (t + 1000, Some(1.5)), (end, Some(4.0))]
        );
    }

    /// Many batches for one car sent while its work waits (a worker held, the car busy) are one work item on the shared
    /// queue, not one each: it stores every point of all of them in the order they came, a batch at a time as each
    /// would be stored at once (a second sent again is stored as the newer), another input's batch between them in its
    /// place.
    #[test]
    fn many_batches_for_a_car_whose_work_waits_are_one_work_item_with_every_point_in_order() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let n = 50;
        for i in 0..n {
            e.feed_points(Input::TeslaApi, car, batch(t, i), Vec::new());
            if i == n / 2 {
                e.feed_points(Input::TeslafiApi, car, vec![speed_at(t, 7.0)], Vec::new());
            }
        }
        assert_eq!(queued(&e), vec![("data", car, Input::TeslaApi)], "one work item for all the car's batches");
        // (every batch waiting as it came, the TeslaFi one among them)
        let order = Arc::new(Mutex::new(Vec::new()));
        {
            let order = order.clone();
            *lock(&e.inner.live.api_stored_hook) = Some(Arc::new(move |_: &Engine, _: CarId, put: bool| {
                if put {
                    lock(&order).push(());
                }
            }));
        }
        e.work_api_data(car).unwrap();
        assert_eq!(lock(&order).len() as u64, n + 1, "stored by the one work item, a batch at a time");
        assert_eq!(stored(&e, car, Input::TeslaApi, t, t + 2 * n * 1000), batches_stored(t, n));
        assert_eq!(stored(&e, car, Input::TeslafiApi, t, t + 1000), vec![(t, Some(7.0))]);
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
        // data after the work took the car's is the next work item's
        e.feed_points(Input::TeslaApi, car, batch(t, n), Vec::new());
        assert_eq!(queued(&e), vec![("data", car, Input::TeslaApi)]);
        e.work_api_data(car).unwrap();
        assert_eq!(stored(&e, car, Input::TeslaApi, t, t + 2 * (n + 1) * 1000), batches_stored(t, n + 1));
    }

    /// Live work that comes for the car while its work stores a backlog of batches has the car after the batch under
    /// way, not after the whole backlog; the batches left are then stored in the order they came.
    #[test]
    fn live_work_waiting_has_the_car_between_two_batches_of_its_backlog() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let n = 6;
        for i in 0..n {
            e.feed_points(Input::TeslaApi, car, batch(t, i), Vec::new());
        }
        let order = Arc::new(Mutex::new(Vec::<&str>::new()));
        let live = Arc::new(Mutex::new(None));
        {
            let (order, live) = (order.clone(), live.clone());
            *lock(&e.inner.live.api_stored_hook) = Some(Arc::new(move |e: &Engine, car: CarId, put: bool| {
                if !put {
                    return;
                }
                lock(&order).push("batch");
                let mut live = lock(&live);
                if live.is_none() {
                    // live work for the car, waiting for it from the first batch on
                    let (e2, order) = (e.clone(), order.clone());
                    *live = Some(std::thread::spawn(move || {
                        let l = e2.car_lock(car);
                        let _held = e2.lock_live(car, &l);
                        lock(&order).push("live");
                    }));
                    let t0 = std::time::Instant::now();
                    while !e.live_waiting(car) {
                        assert!(t0.elapsed() < std::time::Duration::from_secs(10), "the live work never waited");
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }));
        }
        e.work_api_data(car).unwrap();
        lock(&live).take().unwrap().join().unwrap();
        let mut want = vec!["batch", "live"];
        want.extend(std::iter::repeat_n("batch", n as usize - 1));
        assert_eq!(*lock(&order), want);
        assert_eq!(stored(&e, car, Input::TeslaApi, t, t + 2 * n * 1000), batches_stored(t, n));
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
    }

    /// A backlog whose car's next work item (data came since) waits for the car goes to that work item whole after the
    /// batch under way: the two do not hand the car back and forth a batch at a time, and every batch is stored in
    /// the order it came.
    #[test]
    fn a_backlog_goes_whole_to_the_car_s_next_work_item() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let n = 6;
        for i in 0..n {
            e.feed_points(Input::TeslaApi, car, batch(t, i), Vec::new());
        }
        let by = Arc::new(Mutex::new(Vec::<std::thread::ThreadId>::new()));
        // (whether the batch more was sent, and the next work item's thread)
        let next = Arc::new(Mutex::new((false, None)));
        {
            let (by, next) = (by.clone(), next.clone());
            *lock(&e.inner.live.api_stored_hook) = Some(Arc::new(move |e: &Engine, car: CarId, put: bool| {
                if !put {
                    return;
                }
                lock(&by).push(std::thread::current().id());
                let mut next = lock(&next);
                if !next.0 {
                    next.0 = true;
                    // a batch more comes, and the work item it sends waits for the car
                    e.feed_points(Input::TeslaApi, car, batch(t, n), Vec::new());
                    let e2 = e.clone();
                    next.1 = Some(std::thread::spawn(move || {
                        e2.work_api_data(car).unwrap();
                        std::thread::current().id()
                    }));
                    let t0 = std::time::Instant::now();
                    while !e.live_waiting(car) {
                        assert!(t0.elapsed() < std::time::Duration::from_secs(10), "the next work never waited");
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }));
        }
        e.work_api_data(car).unwrap();
        // (the lock let go before the join: the next work item's batches call the hook too)
        let next = lock(&next).1.take().unwrap();
        let other = next.join().unwrap();
        let mut want = vec![std::thread::current().id()];
        want.extend(std::iter::repeat_n(other, n as usize));
        assert_eq!(*lock(&by), want, "one batch here, the rest by the next work item");
        assert_eq!(stored(&e, car, Input::TeslaApi, t, t + 2 * (n + 1) * 1000), batches_stored(t, n + 1));
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
    }

    /// Data that comes while the car's work lets live work in between two batches sends another work item, which
    /// waits for the car beside the first one back from letting it in: whichever of the two has the car first, they
    /// do not hand the backlog back and forth a batch at a time. The first stored one batch; the other stores the
    /// rest, in the order they came.
    #[test]
    fn two_work_items_of_a_car_never_hand_its_backlog_back_and_forth() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let n = 8;
        for i in 0..n {
            e.feed_points(Input::TeslaApi, car, batch(t, i), Vec::new());
        }
        let by = Arc::new(Mutex::new(Vec::<std::thread::ThreadId>::new()));
        // (whether the live work came, and its thread, which gives the other work item's)
        let live = Arc::new(Mutex::new((false, None)));
        {
            let (by, live) = (by.clone(), live.clone());
            *lock(&e.inner.live.api_stored_hook) = Some(Arc::new(move |e: &Engine, car: CarId, put: bool| {
                if !put {
                    return;
                }
                lock(&by).push(std::thread::current().id());
                let mut live = lock(&live);
                if std::mem::replace(&mut live.0, true) {
                    return;
                }
                // live work for the car, waiting for it from the first batch on: once it has the car, a batch more
                // comes, and it lets the car go once the work item that batch sends waits for it beside the first
                let e2 = e.clone();
                live.1 = Some(std::thread::spawn(move || {
                    let l = e2.car_lock(car);
                    let held = e2.lock_live(car, &l);
                    e2.feed_points(Input::TeslaApi, car, batch(t, n), Vec::new());
                    let e3 = e2.clone();
                    let other = std::thread::spawn(move || {
                        e3.work_api_data(car).unwrap();
                        std::thread::current().id()
                    });
                    let w = lock(&e2.inner.car_waiting).get(&car).cloned().unwrap();
                    let t0 = std::time::Instant::now();
                    while w.waiting.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                        assert!(t0.elapsed() < std::time::Duration::from_secs(10), "the two never both waited");
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    drop(held);
                    other
                }));
                let t0 = std::time::Instant::now();
                while !e.live_waiting(car) {
                    assert!(t0.elapsed() < std::time::Duration::from_secs(10), "the live work never waited");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }));
        }
        e.work_api_data(car).unwrap();
        // (the lock let go before the joins: the other work item's batches call the hook too)
        let live = lock(&live).1.take().unwrap();
        let other = live.join().unwrap().join().unwrap();
        let mut want = vec![std::thread::current().id()];
        want.extend(std::iter::repeat_n(other, n as usize));
        assert_eq!(*lock(&by), want, "one batch here, the rest by the other work item");
        assert_eq!(stored(&e, car, Input::TeslaApi, t, t + 2 * (n + 1) * 1000), batches_stored(t, n + 1));
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
    }

    /// TeslaFi's polls sent while the car's work waits are stored one at a time as they came, not joined: a poll with
    /// values, asleep polls, then a poll with values leave the car asleep between them, as when each is stored at once
    /// (joined, the two polls' values would be seen as one stretch online over the sleep).
    #[test]
    fn polls_whose_work_waits_keep_the_sleep_between_them() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let asleep = ApiSpan {
            start_ms: t + 60_000,
            end_ms: t + 120_000,
            state: ApiState::Asleep,
            data: false,
            inputs: Inputs::NONE,
        };
        e.feed_points(Input::TeslafiApi, car, vec![speed_at(t, 0.0)], Vec::new());
        e.feed_points(Input::TeslafiApi, car, Vec::new(), vec![asleep]);
        e.feed_points(Input::TeslafiApi, car, vec![speed_at(t + 140_000, 0.0)], Vec::new());
        assert_eq!(queued(&e), vec![("data", car, Input::TeslafiApi)], "one work item for the car's polls");
        e.work_api_data(car).unwrap();
        let day = records::api_day(&e.inner.db, car, Input::TeslafiApi, records::day_of(t)).unwrap();
        let of = |state: ApiState| -> Vec<(u64, u64)> {
            day.iter().filter(|s| s.state == state).map(|s| (s.start_ms, s.end_ms)).collect()
        };
        assert_eq!(of(ApiState::Asleep), vec![(t + 60_000, t + 120_000)], "{day:?}");
        assert_eq!(of(ApiState::Online), vec![(t, t + 1000), (t + 140_000, t + 141_000)], "{day:?}");
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
    }

    /// How many of the Tesla API's value sets wait for the car.
    fn waiting_values(e: &Engine, car: CarId) -> usize {
        lock(&e.inner.api_told).get(&car).and_then(|t| t.meta.get(&Input::TeslaApi)).map_or(0, Vec::len)
    }

    fn api_values(at_ms: u64, version: &str, limit: f64) -> tesla::ApiMeta {
        tesla::ApiMeta { at_ms, car_version: Some(version.into()), charge_limit_soc: Some(limit), ..Default::default() }
    }

    /// The versions `input` said the car ran, as `(version, first_ms, last_ms)`.
    fn versions_seen(e: &Engine, car: CarId, input: Input) -> Vec<(String, u64, u64)> {
        records::input_versions(&e.inner.db, car)
            .unwrap()
            .into_iter()
            .filter(|s| s.input == input)
            .map(|s| (s.version, s.first_ms, s.last_ms))
            .collect()
    }

    /// With the fast path on ([`crate::Options::live_now`]), waits (a few seconds at most) for it to have kept the
    /// Tesla API's values read at `at_ms`, as it does at once, whatever the car's work waits for.
    fn fast_path_kept(e: &Engine, car: CarId, at_ms: u64) {
        if !e.inner.opts.live_now {
            return;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while records::api_meta(&e.inner.db, car, Input::TeslaApi).unwrap().meta.at_ms != at_ms {
            assert!(std::time::Instant::now() < until, "the fast path kept the values read at {at_ms}");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Values that name a new software version, then newer values sent while their work waits: the version is seen
    /// first when it was read, not when the newer values were (its update row ends then), and a version between two
    /// others sent in the same wait keeps its update row.
    #[test]
    fn values_waiting_keep_when_each_version_was_first_seen() {
        values_waiting_keep_each_version(false);
    }

    /// [`values_waiting_keep_when_each_version_was_first_seen`] with live Now on (the default): the fast path has
    /// kept the newest values before the work runs, which still sees each version when it was read.
    #[test]
    fn values_waiting_keep_when_each_version_was_first_seen_with_live_now() {
        values_waiting_keep_each_version(true);
    }

    fn values_waiting_keep_each_version(live_now: bool) {
        let (_dir, e, car) = kit_with(live_now);
        let t = 1_800_000_000_000;
        let s = 1000;
        e.api_meta(Input::TeslaApi, car, api_values(t, "2026.20.1", 80.0));
        fast_path_kept(&e, car, t);
        queued(&e);
        e.work_api_meta(Input::TeslaApi, car).unwrap();
        // (a new version read at 60 s, then the charge limit changed at 600 s, while the work waits)
        for (at, v, limit) in [(60, "2026.32.5", 80.0), (120, "2026.32.5", 80.0), (600, "2026.32.5", 90.0)] {
            e.api_meta(Input::TeslaApi, car, api_values(t + at * s, v, limit));
        }
        assert_eq!(queued(&e), vec![("meta", car, Input::TeslaApi)], "one work item for the car's values");
        assert_eq!(waiting_values(&e, car), 2, "the first and the last of the version's waiting, not the one between");
        fast_path_kept(&e, car, t + 600 * s);
        e.work_api_meta(Input::TeslaApi, car).unwrap();
        // (two versions more in one wait)
        for (at, v) in [(1000, "2026.38.2"), (1100, "2026.38.2"), (1200, "2026.44.1"), (1300, "2026.44.1")] {
            e.api_meta(Input::TeslaApi, car, api_values(t + at * s, v, 90.0));
        }
        fast_path_kept(&e, car, t + 1300 * s);
        e.work_api_meta(Input::TeslaApi, car).unwrap();
        let db = &e.inner.db;
        let mut rows: Vec<(String, u64, Option<u64>)> = db
            .list::<UpdateRow>(car, &db::Query::default())
            .unwrap()
            .items
            .into_iter()
            .map(|u| (u.update.version, u.update.start_ms, u.update.end_ms))
            .collect();
        rows.sort_by_key(|r| r.1);
        assert_eq!(
            rows,
            vec![
                ("2026.20.1".to_string(), t, Some(t)),
                ("2026.32.5".to_string(), t + s, Some(t + 60 * s)),
                ("2026.38.2".to_string(), t + 601 * s, Some(t + 1000 * s)),
                ("2026.44.1".to_string(), t + 1101 * s, Some(t + 1200 * s)),
            ]
        );
        assert_eq!(
            versions_seen(&e, car, Input::TeslaApi),
            vec![
                ("2026.20.1".to_string(), t, t),
                ("2026.32.5".to_string(), t + 60 * s, t + 600 * s),
                ("2026.38.2".to_string(), t + 1000 * s, t + 1100 * s),
                ("2026.44.1".to_string(), t + 1200 * s, t + 1300 * s),
            ]
        );
        let api = records::api_meta(db, car, Input::TeslaApi).unwrap().meta;
        assert_eq!((api.at_ms, api.charge_limit_soc), (t + 1300 * s, Some(90.0)), "the newest kept");
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
    }

    /// Readings no CAN message carries sent while their work waits: each version is seen first when it was read, not
    /// when a newer reading was, and a version between two others sent in the same wait is kept.
    #[test]
    fn readings_waiting_keep_when_each_version_was_first_seen() {
        let (_dir, e, car) = kit();
        let t = 1_800_000_000_000;
        let s = 1000;
        let read = |v: &str, locked: bool| model::OffCan {
            version: Some(v.into()),
            locked: Some(locked),
            ..model::OffCan::default()
        };
        for (at, v, locked) in [
            (0, "2026.20.1", false),
            (60, "2026.32.5", false),
            (120, "2026.32.5", true),
            (180, "2026.32.5", false),
            (200, "2026.38.2", false),
            (300, "2026.44.1", true),
        ] {
            e.off_can(Input::TeslafiApi, car, t + at * s, read(v, locked));
        }
        assert_eq!(queued(&e), vec![("off_can", car, Input::TeslafiApi)], "one work item for the car's readings");
        e.work_off_can(Input::TeslafiApi, car).unwrap();
        assert_eq!(
            versions_seen(&e, car, Input::TeslafiApi),
            vec![
                ("2026.20.1".to_string(), t, t),
                ("2026.32.5".to_string(), t + 60 * s, t + 180 * s),
                ("2026.38.2".to_string(), t + 200 * s, t + 200 * s),
                ("2026.44.1".to_string(), t + 300 * s, t + 300 * s),
            ]
        );
        let fi = records::off_can_of(&e.inner.db, car, Input::TeslafiApi).unwrap();
        assert_eq!((fi.at_ms, fi.values.locked), (t + 300 * s, Some(true)), "the newest kept");
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
    }

    /// An input's values beside its samples, and its readings no CAN message carries, sent many times while their
    /// work waits are one work item per car and input, which keeps the newest (by when it was read: one read before
    /// it, sent late, never replaces it).
    #[test]
    fn values_waiting_for_a_car_keep_only_the_newest_per_car_and_input() {
        let (_dir, e, car) = kit();
        let other = new_car(&e, "Made-up two");
        let t = 1_800_000_000_000;
        for i in 0..20u64 {
            let meta =
                tesla::ApiMeta { at_ms: t + i * 1000, charge_limit_soc: Some(60.0 + i as f64), ..Default::default() };
            e.api_meta(Input::TeslaApi, car, meta);
            let off = model::OffCan { locked: Some(i % 2 == 1), ..model::OffCan::default() };
            e.off_can(Input::TeslafiApi, car, t + i * 1000, off);
        }
        // read before the newest, sent late
        e.api_meta(
            Input::TeslaApi,
            car,
            tesla::ApiMeta { at_ms: t, charge_limit_soc: Some(50.0), ..Default::default() },
        );
        e.off_can(Input::TeslafiApi, car, t, model::OffCan { locked: Some(false), ..model::OffCan::default() });
        assert_eq!(waiting_values(&e, car), 1, "values that name no version: the newest waits alone");
        // another input's and another car's are their own
        let tm = tesla::ApiMeta { at_ms: t, est_range_km: Some(250.0), ..Default::default() };
        e.api_meta(Input::TeslamateLocal, car, tm.clone());
        e.api_meta(Input::TeslaApi, other, tesla::ApiMeta { charge_limit_soc: Some(90.0), ..tm });
        let mut q = queued(&e);
        q.sort_unstable();
        let mut want = vec![
            ("meta", car, Input::TeslaApi),
            ("off_can", car, Input::TeslafiApi),
            ("meta", car, Input::TeslamateLocal),
            ("meta", other, Input::TeslaApi),
        ];
        want.sort_unstable();
        assert_eq!(q, want, "one work item per car and input");
        e.work_api_meta(Input::TeslaApi, car).unwrap();
        e.work_off_can(Input::TeslafiApi, car).unwrap();
        e.work_api_meta(Input::TeslamateLocal, car).unwrap();
        e.work_api_meta(Input::TeslaApi, other).unwrap();
        let db = &e.inner.db;
        let api = records::api_meta(db, car, Input::TeslaApi).unwrap().meta;
        assert_eq!((api.at_ms, api.charge_limit_soc), (t + 19_000, Some(79.0)), "the newest kept");
        let fi = records::off_can_of(db, car, Input::TeslafiApi).unwrap();
        assert_eq!((fi.at_ms, fi.values.locked), (t + 19_000, Some(true)), "the newest kept");
        assert_eq!(records::api_meta(db, car, Input::TeslamateLocal).unwrap().meta.est_range_km, Some(250.0));
        assert_eq!(records::api_meta(db, other, Input::TeslaApi).unwrap().meta.charge_limit_soc, Some(90.0));
        assert!(lock(&e.inner.api_told).is_empty(), "nothing left waiting");
        // a work item with nothing left waiting does nothing
        e.work_api_meta(Input::TeslaApi, car).unwrap();
        e.work_off_can(Input::TeslafiApi, car).unwrap();
    }

    fn running_kit(workers: usize) -> (tempfile::TempDir, Engine, CarId, ingest::Store) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = std::sync::Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let store = ingest::Store::new(data.join("can"), v);
        let opts = crate::Options { workers, api_rebuild_ms: 0, ..crate::Options::default() };
        let e = Engine::new(db, store.clone(), opts);
        let car = new_car(&e, "Made-up");
        (dir, e, car, store)
    }

    /// Waits for `f` (polled), at most `secs`: whether it came.
    async fn until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        f()
    }

    /// The car's lock held on a thread of its own until the sender returned is dropped (or sent to).
    fn hold(e: &Engine, car: CarId) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let h = {
            let e = e.clone();
            std::thread::spawn(move || {
                e.hold_car_lock_while_for_tests(car, || {
                    let _ = rx.recv();
                })
            })
        };
        while !e.car_lock_held_for_tests(car) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        (tx, h)
    }

    /// A car held (long work) while its input sends batch after batch takes one shared worker for them, not every
    /// worker: another car's data is stored meanwhile, and the held car's Now still follows its newest data at once
    /// (the fast path). Once the car is let go, all its batches are stored in order.
    #[test]
    fn a_held_cars_batches_do_not_hold_up_another_cars_data() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let (_dir, e, car, _store) = running_kit(2);
            let other = new_car(&e, "Made-up two");
            e.start().unwrap();
            e.idle().await;
            let t = crate::now_ms() / 1000 * 1000 - 3_600_000;
            let n = 20;
            let (go, held) = hold(&e, car);
            for i in 0..n {
                e.feed_points(Input::TeslaApi, car, batch(t, i), Vec::new());
            }
            e.feed_points(Input::TeslaApi, other, vec![speed_at(t, 5.0)], Vec::new());
            let other_stored = until(20, || stored(&e, other, Input::TeslaApi, t, t + 1000) == [(t, Some(5.0))]).await;
            let now_live = until(20, || {
                crate::query::now::published_now(&e, car)
                    .ok()
                    .flatten()
                    .is_some_and(|now| now.at_ms == t + (2 * (n - 1) + 1) * 1000)
            })
            .await;
            let held_back = stored(&e, car, Input::TeslaApi, t, t + 2 * n * 1000).is_empty();
            drop(go);
            held.join().unwrap();
            e.idle().await;
            assert!(other_stored, "another car's data is stored while the held car's batches wait");
            assert!(now_live, "the held car's Now follows its newest data");
            assert!(held_back, "the held car's data waits for it");
            assert_eq!(stored(&e, car, Input::TeslaApi, t, t + 2 * n * 1000), batches_stored(t, n));
            assert_eq!(e.stats().failures, 0, "{:?}", e.stats().last_error);
        });
    }

    /// A stop while a car's batches wait for its work: the work under way stores the one batch it would have carried
    /// on its own and lets the rest go, as work items not started are (a stop never waits for a held car's whole
    /// backlog), and ends at that step, no failure.
    #[test]
    fn a_stop_while_a_cars_batches_wait_stores_one_and_lets_the_rest_go() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let (_dir, e, car, store) = running_kit(1);
            e.start().unwrap();
            e.idle().await;
            let t = crate::now_ms() / 1000 * 1000 - 3_600_000;
            let n = 10;
            e.feed_points(Input::TeslaApi, car, batch(t, 0), Vec::new());
            e.idle().await;
            let puts = Arc::new(Mutex::new(0u64));
            {
                let puts = puts.clone();
                *lock(&e.inner.live.api_stored_hook) = Some(Arc::new(move |_: &Engine, _: CarId, put: bool| {
                    if put {
                        *lock(&puts) += 1;
                    }
                }));
            }
            let (go, held) = hold(&e, car);
            for i in 1..n {
                e.feed_points(Input::TeslaApi, car, batch(t, i), Vec::new());
            }
            // (the car's work under way, waiting for the car)
            assert!(until(20, || e.live_waiting(car)).await, "the car's work waits for it");
            e.stopping();
            drop(go);
            held.join().unwrap();
            assert!(e.stop_writers(std::time::Duration::from_secs(30)), "the work under way ended");
            assert_eq!(*lock(&puts), 1, "the work under way stored its own batch only");
            assert_eq!(e.stats().failures, 0, "a stop is no failure: {:?}", e.stats().last_error);
            // started again on the same db (a restart in the same process): the batches let go are not stored
            let again = Engine::new(e.inner.db.clone(), store, e.inner.opts.clone());
            drop(e);
            again.start().unwrap();
            again.idle().await;
            assert_eq!(stored(&again, car, Input::TeslaApi, t, t + 2 * n * 1000), batches_stored(t, 2));
        });
    }
}
