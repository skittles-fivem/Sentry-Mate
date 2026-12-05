//! The battery health tests of a car as the API shows them: in `/battery` (`health_tests`, `current_test`), as a flag
//! of the Now (`flags.battery_health_test`), as capacity readings (`method: "health_test"`), as an event of the
//! timeline, and the Service mode's percentage the owner types for each (`PUT .../battery/health-tests/{id}`).
//!
//! The tests are found by [`timeline::health_test`] from the car's samples and kept by the pipeline
//! ([`crate::records::health_tests`]); what the owner read in the Service mode is kept apart from them
//! ([`crate::records::health_service`]), so a rebuild finds the tests again and keeps it.

use super::{QResult, QueryError, r};
use crate::{Engine, lock, records};
use model::{CarId, HealthOutcome, HealthPhase, HealthTest};
use serde_json::{Value, json};

/// A test with no second newer than this before the reference time is no longer shown as going on (ms): the car has
/// not been heard for as long as a test is carried across a gap. Until then it is shown with the time of its newest
/// second (`at_ms`), so a page can show how old what it says is.
pub const STALE_MS: u64 = timeline::health_test::GAP_CARRY_MS;

/// The id as the API gives it (a string, as every id).
pub fn id_word(id: u64) -> String {
    id.to_string()
}

/// One test, as `/battery` lists it. `service_health_pct`: what the owner read in the Service mode, if they said.
pub fn view(t: &HealthTest, service: Option<f64>) -> Value {
    json!({
        "id": id_word(t.id),
        "start_ms": t.start_ms,
        "discharge_end_ms": t.discharge_end_ms,
        "charge_start_ms": t.charge_start_ms,
        "end_ms": t.end_ms,
        "last_ms": t.last_ms,
        "phase": t.phase,
        "outcome": t.outcome,
        "abort_reason": t.abort_reason,
        "soc_start_pct": r(t.soc_start, 1),
        "soc_floor_pct": r(t.soc_floor, 1),
        "soc_end_pct": r(t.soc_end, 1),
        "nfp_before_kwh": r(t.nfp_before_kwh, 2),
        "nfp_after_kwh": r(t.nfp_after_kwh, 2),
        "nfp_change_kwh": r(t.nfp_after_kwh.zip(t.nfp_before_kwh).map(|(a, b)| a - b), 2),
        "discharged_kwh": r(t.discharged_kwh, 2),
        "charged_kwh": r(t.charged_kwh, 2),
        "peak_load_kw": r(t.peak_load_kw, 2),
        "mean_load_kw": r(t.mean_load_kw, 2),
        "odometer_km": r(t.odometer_km, 1),
        "can_silent_since_ms": t.can_silent_since_ms,
        "detected_by": t.detected_by.word(),
        "service_health_pct": service,
    })
}

/// The car's tests with what the owner read for each, oldest first.
pub(crate) fn stored(e: &Engine, car: CarId) -> QResult<Vec<(HealthTest, Option<f64>)>> {
    let service = records::health_service(e.db(), car)?;
    Ok(records::health_tests(e.db(), car)?
        .into_iter()
        .map(|t| {
            let s = service.get(&t.id).copied();
            (t, s)
        })
        .collect())
}

/// The test going on at `reference_ms` (the car's newest data): the newest one that is ongoing and not stale.
pub(crate) fn ongoing(e: &Engine, car: CarId, reference_ms: u64) -> QResult<Option<(HealthTest, Option<f64>)>> {
    Ok(stored(e, car)?
        .into_iter()
        .rev()
        .find(|(t, _)| t.outcome == HealthOutcome::Ongoing && t.last_ms.saturating_add(STALE_MS) >= reference_ms))
}

/// `/battery`'s `health_tests` (newest first) and `current_test`.
pub(crate) fn battery_part(e: &Engine, car: CarId, reference_ms: u64) -> QResult<(Vec<Value>, Value)> {
    let all = stored(e, car)?;
    let current = ongoing(e, car, reference_ms)?.map_or(Value::Null, |(t, s)| view(&t, s));
    Ok((all.iter().rev().map(|(t, s)| view(t, *s)).collect(), current))
}

/// The Now's `flags.battery_health_test`: null, or `{ value: { phase, since_ms, soc_pct, load_kw, start_ms }, at_ms,
/// sources }` while a test goes on. `at_ms` is the newest second of the test's data (the car may not have been heard
/// since: the age is for the page to show); `load_kw` is what the pack gave then in the discharge, else null.
pub(crate) fn now_flag(e: &Engine, car: CarId) -> QResult<Value> {
    let Some((t, _)) = ongoing(e, car, crate::now_ms())? else { return Ok(Value::Null) };
    let power_kw = t.load_kw;
    let discharging = t.phase == HealthPhase::Discharge;
    let since = if discharging { t.start_ms } else { t.charge_start_ms.unwrap_or(t.start_ms) };
    let value = json!({
        "phase": t.phase,
        "since_ms": since,
        "soc_pct": r(t.soc_end, 1),
        "load_kw": r(power_kw.filter(|_| discharging), 2),
        "start_ms": t.start_ms,
        "can_silent_since_ms": t.can_silent_since_ms,
    });
    Ok(json!(super::now::V { value, at_ms: t.last_ms, origin: model::Origin::Smo }))
}

/// Sets (or, with `None`, takes away) what the owner read in the Service mode for a test; answers the test.
pub fn set_service(e: &Engine, car: CarId, id: u64, pct: Option<f64>) -> QResult<Value> {
    if let Some(p) = pct
        && !(p.is_finite() && (0.0..=100.0).contains(&p))
    {
        return Err(QueryError::invalid("service_health_pct", "Must be a percentage between 0 and 100."));
    }
    let l = e.car_lock(car);
    let _held = lock(&l);
    let _by = e.held_by(car, "an owner's edit of a battery health test");
    let test = records::health_tests(e.db(), car)?
        .into_iter()
        .find(|t| t.id == id)
        .ok_or(QueryError::NotFound("no_such_health_test"))?;
    let mut service = records::health_service(e.db(), car)?;
    match pct.map(|p| (p * 10.0).round() / 10.0) {
        Some(p) => {
            service.insert(id, p);
        }
        None => {
            service.remove(&id);
        }
    }
    records::put_health_service(e.db(), car, &service)?;
    Ok(view(&test, service.get(&id).copied()))
}
