//! Reports → Wall Connector: `GET /api/v1/wall-connector-report` (docs/ui-api.md, "Reports: Wall Connector"). A
//! Wall Connector is shared by the cars that charge at its place, so its report is the fleet's, not a car's.
//!
//! **Which car a session charged.** An admin's word ([`assign`]: `PATCH
//! /integrations/wall-connectors/{id}/sessions/{session}`, audited) wins; otherwise the car whose charge overlaps the
//! session most at the connector's place (by a minute, or half the shorter of the two), among the cars the
//! connector charges (every car when it names none). A session no charge overlaps is an unknown car's.
//!
//! **Who sees what.** Every signed-in account reads it, over the cars it may see: those cars' sessions in detail,
//! the rest (other cars', and an unknown car's for an account that does not see every car) as one "other cars"
//! total without details. Admins see the unknown car's sessions in detail. No address or serial number is in it.
//!
//! The sessions (`items`) download as CSV (`format=csv`).

use super::wall_connector::WallConnectorService;
use crate::ctx::{Admin, target_of_car};
use crate::{ApiError, ApiResult, AppState, JsonBody, Params, Viewer, ids};
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use model::{CarId, Charge};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use wallconnector::{Connector, ServiceError, Session};

const DAY_MS: u64 = 86_400_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/wall-connector-report", get(report))
        .route("/api/v1/integrations/wall-connectors/{id}/sessions/{session}/car", axum::routing::put(assign))
}

/// A session with the car it charged and that car's charge.
struct Attributed {
    connector: Connector,
    session: Session,
    car: Option<CarId>,
    charge: Option<Charge>,
}

/// How long `s` and `ch` overlap, when that is enough to be the same charge.
fn overlap(s: &Session, ch: &Charge) -> Option<u64> {
    let o = s.overlap_ms(ch.start_ms, ch.end_ms);
    let shorter = ch.end_ms.saturating_sub(ch.start_ms).min(s.overlap_ms(0, u64::MAX));
    (o > 0 && o >= wallconnector::MIN_OVERLAP_MS.min(shorter / 2)).then_some(o)
}

/// The cars' charges from `from` to `to` (a day either side).
fn charges(e: &Engine, cars: &[CarId], from: u64, to: u64) -> Vec<Charge> {
    let mut out = Vec::new();
    for c in cars {
        let q = db::Query {
            from_ms: from.saturating_sub(DAY_MS),
            to_ms: to.saturating_add(DAY_MS),
            limit: db::MAX_PAGE,
            ..db::Query::default()
        };
        if let Ok(p) = e.db().list::<Charge>(*c, &q) {
            out.extend(p.items);
        }
    }
    out
}

/// Every session of the connectors (one, or all) from `from` to `to`, with its car.
fn attributed(e: &Engine, svc: &WallConnectorService, only: Option<&str>, from: u64, to: u64) -> Vec<Attributed> {
    let all_cars = engine::query::all_cars(e).unwrap_or_default();
    let mut out = Vec::new();
    for (c, _) in svc.list().into_iter().filter(|(c, _)| only.is_none_or(|o| o == c.id)) {
        let Ok(sessions) = svc.sessions(&c.id) else { continue };
        let sessions: Vec<Session> = sessions
            .into_iter()
            .filter(|s| s.charged && s.start_ms < to && s.end_ms.unwrap_or(s.last_ms) >= from)
            .collect();
        if sessions.is_empty() {
            continue;
        }
        let cands: Vec<CarId> = if c.cars.is_empty() { all_cars.clone() } else { c.cars.clone() };
        let (lo, hi) = (
            sessions.iter().map(|s| s.start_ms).min().unwrap_or(from),
            sessions.iter().map(|s| s.end_ms.unwrap_or(s.last_ms)).max().unwrap_or(to),
        );
        let chs: Vec<Charge> =
            charges(e, &cands, lo, hi).into_iter().filter(|ch| c.place.is_none() || ch.place == c.place).collect();
        for s in sessions {
            let best = |car: Option<CarId>| {
                chs.iter()
                    .filter(|ch| car.is_none_or(|x| ch.car == x))
                    .filter_map(|ch| overlap(&s, ch).map(|o| (o, ch)))
                    .max_by_key(|(o, _)| *o)
                    .map(|(_, ch)| ch.clone())
            };
            let (car, charge) = if s.assigned {
                (s.car, best(s.car))
            } else {
                let ch = best(None);
                (ch.as_ref().map(|c| c.car), ch)
            };
            out.push(Attributed { connector: c.clone(), session: s, car, charge });
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.session.start_ms));
    out
}

fn round(x: f64, places: i32) -> f64 {
    (x * 10f64.powi(places)).round() / 10f64.powi(places)
}

/// A session's cost: as its charge at the place's price over the wall's kWh, else the place's flat price.
fn cost(e: &Engine, a: &Attributed, kwh: f64) -> Option<(f64, String)> {
    if let Some(ch) = &a.charge {
        let mut priced = ch.clone();
        priced.energy_used_kwh = Some(kwh);
        priced.energy_spans = None;
        let tz = e.db().car(ch.car).ok().flatten().map(|c| c.time_zone).unwrap_or_else(|| "UTC".into());
        if let Some(c) = engine::costs::price_now(e, &priced, &[], &tz).filter(|c| c.source != "free_supercharging") {
            return Some((c.amount, c.currency));
        }
    }
    let place = e.db().place(a.connector.place?).ok().flatten()?;
    let p = place.price?;
    Some((kwh * p.per_kwh + p.session_fee.unwrap_or(0.0), p.currency))
}

#[derive(Default)]
struct Sum {
    kwh: f64,
    sessions: u64,
    pack_kwh: f64,
    /// The wall's kWh of the sessions that have the pack's energy too (for the efficiency).
    paired_kwh: f64,
    cost: f64,
    currency: Option<String>,
}

impl Sum {
    fn add(&mut self, kwh: f64, pack: Option<f64>, cost: Option<&(f64, String)>) {
        self.kwh += kwh;
        self.sessions += 1;
        if let Some(p) = pack {
            self.pack_kwh += p;
            self.paired_kwh += kwh;
        }
        if let Some((c, cur)) = cost {
            self.cost += c;
            self.currency.get_or_insert_with(|| cur.clone());
        }
    }

    fn efficiency(&self) -> Option<f64> {
        let e = self.pack_kwh / self.paired_kwh;
        (self.paired_kwh > 0.0 && (wallconnector::EFFICIENCY_RANGE.0..=wallconnector::EFFICIENCY_RANGE.1).contains(&e))
            .then(|| round(e, 4))
    }
}

/// Where a session's car stands for this viewer.
enum Who {
    Car(CarId),
    Unknown,
    Other,
}

async fn report(State(app): State<AppState>, v: Viewer, p: Params) -> ApiResult<Response> {
    let period = super::now::period(&p)?;
    let group = p.one_of("group", &["day", "week"])?.unwrap_or("day");
    let only = super::now::text(&p, "connector")?;
    let svc = app.service::<WallConnectorService>()?;
    let e = app.service::<Engine>()?;
    let out = app
        .blocking(move |app| {
            if let Some(o) = &only
                && svc.get(o).is_err()
            {
                return Err(ApiError::not_found("no_such_wall_connector"));
            }
            Ok(build(app, &e, &svc, &v, only.as_deref(), period.from_ms, period.to_ms, group))
        })
        .await?;
    crate::csv::answer(&p, "wall-connector-sessions", out)
}

#[allow(clippy::too_many_arguments)]
fn build(
    app: &AppState,
    e: &Engine,
    svc: &WallConnectorService,
    v: &Viewer,
    only: Option<&str>,
    from: Option<u64>,
    to: Option<u64>,
    group: &str,
) -> Value {
    let now = app.now();
    let to = to.unwrap_or(now + 1);
    let from = from.unwrap_or(to.saturating_sub(30 * DAY_MS));
    let tz_name = e.default_time_zone();
    let tz = engine::tz::zone(&tz_name);
    let all_cars = engine::query::all_cars(e).unwrap_or_default();
    let sees_all = v.is_admin() || all_cars.iter().all(|c| v.sees(*c));
    let rows = attributed(e, svc, only, from, to);

    let mut totals = Sum::default();
    let mut by_car: BTreeMap<CarId, Sum> = BTreeMap::new();
    let mut unknown = Sum::default();
    let mut other = Sum::default();
    let mut buckets: BTreeMap<String, (u64, Map<String, Value>, f64, f64)> = BTreeMap::new();
    let mut items = Vec::new();
    for a in &rows {
        let s = &a.session;
        let kwh = s.energy_kwh().unwrap_or(0.0);
        let pack = a.charge.as_ref().and_then(|c| c.energy_added_kwh);
        let c = cost(e, a, kwh);
        totals.add(kwh, pack, c.as_ref());
        let who = match a.car {
            Some(car) if v.sees(car) => Who::Car(car),
            Some(_) => Who::Other,
            None if sees_all => Who::Unknown,
            None => Who::Other,
        };
        let key = match &who {
            Who::Car(car) => ids::car(*car),
            Who::Unknown => "unknown".into(),
            Who::Other => "other".into(),
        };
        match who {
            Who::Car(car) => by_car.entry(car).or_default().add(kwh, pack, c.as_ref()),
            Who::Unknown => unknown.add(kwh, pack, c.as_ref()),
            Who::Other => other.add(kwh, pack, c.as_ref()),
        }
        // the period it falls in (its start, in the server's time zone)
        let (bkey, bstart) = if group == "week" {
            let (_, wd) = engine::tz::hour_weekday(s.start_ms, tz);
            let monday = s.start_ms.saturating_sub(u64::from(wd) * DAY_MS);
            (engine::tz::date_str(monday, tz), monday)
        } else {
            (engine::tz::date_str(s.start_ms, tz), s.start_ms)
        };
        let b = buckets.entry(bkey).or_insert_with(|| (bstart, Map::new(), 0.0, 0.0));
        b.0 = b.0.min(bstart);
        let prev = b.1.get(&key).and_then(Value::as_f64).unwrap_or(0.0);
        b.1.insert(key.clone(), json!(round(prev + kwh, 3)));
        b.2 += kwh;
        b.3 = b.3.max(s.power_peak_kw.unwrap_or(0.0));
        if key == "other" {
            continue;
        }
        let eff = pack
            .filter(|p| *p > 0.0 && kwh > 0.0)
            .map(|p| p / kwh)
            .filter(|x| (wallconnector::EFFICIENCY_RANGE.0..=wallconnector::EFFICIENCY_RANGE.1).contains(x));
        items.push(json!({
            "connector": a.connector.id,
            "connector_name": a.connector.name,
            "session": s.id.to_string(),
            "start_ms": s.start_ms,
            "end_ms": s.end_ms,
            "car": a.car.map(ids::car),
            "car_name": a.car.map(|c| app.car_name(c)),
            "assigned": s.assigned,
            "energy_kwh": round(kwh, 3),
            "pack_kwh": pack.map(|p| round(p, 3)),
            "efficiency": eff.map(|x| round(x, 4)),
            "current_peak_a": s.current_peak_a,
            "power_peak_kw": s.power_peak_kw.map(|x| round(x, 2)),
            "phases": s.phases,
            "handle_temp_max_c": s.handle_temp_max_c,
            "cost": c.as_ref().map(|x| round(x.0, 2)),
            "currency": c.as_ref().map(|x| x.1.clone()),
            "charge": a.charge.as_ref().map(|ch| ch.id.to_string()),
            "in_progress": s.is_open(),
        }));
    }
    let sum_json = |s: &Sum| {
        json!({
            "energy_kwh": round(s.kwh, 3),
            "sessions": s.sessions,
            "share_pct": if totals.kwh > 0.0 { Some(round(100.0 * s.kwh / totals.kwh, 1)) } else { None },
            "cost": s.currency.as_ref().map(|_| round(s.cost, 2)),
            "currency": s.currency,
        })
    };
    let cars: Vec<Value> = by_car
        .iter()
        .map(|(car, s)| {
            let mut j = sum_json(s);
            j["car"] = json!(ids::car(*car));
            j["name"] = json!(app.car_name(*car));
            j["pack_kwh"] = json!(round(s.pack_kwh, 3));
            j["efficiency"] = json!(s.efficiency());
            j
        })
        .collect();
    let connectors: Vec<Value> = svc
        .list()
        .iter()
        .map(|(c, st)| {
            let l = st.lifetime.as_ref();
            json!({
                "id": c.id,
                "name": c.name,
                "place": c.place.and_then(|p| e.db().place(p).ok().flatten()).map(|p| json!({ "id": ids::place(p.id), "name": p.name })),
                "state": st.state.word(),
                "last_contact_ms": st.last_contact_ms,
                "lifetime": l.map(|l| json!({
                    "energy_kwh": l.energy_wh.map(|wh| wh / 1000.0),
                    "charge_starts": l.charge_starts,
                    "contactor_cycles": l.contactor_cycles,
                    "connector_cycles": l.connector_cycles,
                    "thermal_foldbacks": l.thermal_foldbacks,
                    "alert_count": l.alert_count,
                    "charging_time_s": l.charging_time_s,
                })),
                "thermal_foldbacks_since_added": l.and_then(|l| l.thermal_foldbacks).zip(c.foldbacks_seen).map(|(n, s)| n.saturating_sub(s)),
                "alerts": st.vitals.as_ref().map(|v| v.current_alerts.clone()).unwrap_or_default(),
            })
        })
        .collect();
    let buckets: Vec<Value> = buckets
        .into_iter()
        .map(|(k, (start, by, total, peak))| {
            json!({ "key": k, "start_ms": start, "by_car": by, "energy_kwh": round(total, 3), "power_peak_kw": round(peak, 2) })
        })
        .collect();
    let mut t = sum_json(&totals);
    t["efficiency"] = json!(totals.efficiency());
    json!({
        "connector": only,
        "connectors": connectors,
        "from_ms": from,
        "to_ms": to,
        "group": group,
        "time_zone": tz_name,
        "totals": t,
        "cars": cars,
        "unknown": if sees_all { sum_json(&unknown) } else { Value::Null },
        "other_cars": if other.sessions > 0 { sum_json(&other) } else { Value::Null },
        "buckets": buckets,
        "items": items,
        "source": model::Origin::WallConnector.label(),
    })
}

/// `PUT /integrations/wall-connectors/{id}/sessions/{session}/car` `{ car: "c1" | null }`: an admin says which car
/// a session charged (`null`: worked out from the charges again). No password asked again (it stores and shows no
/// credential); audited.
async fn assign(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path((id, session)): Path<(String, String)>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["car"])?;
    let n: u64 = session.parse().map_err(|_| ApiError::not_found("no_such_session"))?;
    let car = body.car(&app, &v, "car")?;
    let svc: Arc<WallConnectorService> = app.service::<WallConnectorService>()?;
    let (before, name) = {
        let (svc, id) = (svc.clone(), id.clone());
        app.blocking(move |_| {
            let (c, _) = svc.get(&id).map_err(|_| ApiError::not_found("no_such_wall_connector"))?;
            let before = svc.assign(&id, n, car).map_err(|e| match e {
                ServiceError::NotFound => ApiError::not_found("no_such_session"),
                e => ApiError::server(format!("wall connector: {e}")),
            })?;
            Ok((before, c.name))
        })
        .await?
    };
    if before == car {
        v.mark_audited();
    } else {
        let summary = match car {
            Some(c) => {
                let cn = app.blocking(move |app| Ok(app.car_name(c))).await?;
                format!("Said a session of the Wall Connector {name} charged {cn}.")
            }
            None => format!("Took back which car a session of the Wall Connector {name} charged: worked out again."),
        };
        let t = target_of_car(&super::wall_connector::target(&id), car.or(before));
        v.audit(&app, "wall-connector-session-assigned", Some(&t), &summary).await?;
    }
    Ok(Json(json!({ "session": n.to_string(), "car": car.map(ids::car), "assigned": car.is_some() })))
}
