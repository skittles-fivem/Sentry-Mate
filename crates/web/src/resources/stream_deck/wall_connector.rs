//! The Stream Deck link's Wall Connector readings: `GET /api/v1/deck/wall-connector[/<connector>[/<stat>]]` with the
//! link's token, like `deck/now` (the same guard, token, caching and rate limits; the token opens these routes and
//! the `deck/now` ones, nothing else).
//!
//! - `/deck/wall-connector`: `{ items: [one] }`, every connector on the link, by id.
//! - `/deck/wall-connector/<connector>`: one, by id (`wc1`) or name (any case).
//! - `/deck/wall-connector/<connector>/<stat>`: one stat as plain text with its unit (`7.7 kW`, `—` without a value).
//!
//! One is `{ connector: { id, name }, at_ms, age_s, stale, charging, stats: { power, amps, volts, sessionEnergy } }`
//! (each stat `{ label, value, unit, text }`).
//!
//! **Which connectors are on the link.** The link never shows data, ids or activity of a car it cannot see, so a
//! connector is on it only when it names cars and every one of them is one of the link's cars that still exist, or
//! when it names none (it could charge any car) and the link's cars are every car that exists on the server (there
//! is no other car for it to tell of). A car an admin marked sold counts as one that exists, unless the account that
//! made the link is, now, an admin who sees every car (it sees the sold car too, so the link shows nothing its maker
//! could not see): then the link need not read the sold cars. The maker gone, unknown, demoted or limited to some
//! cars, and the sold car counts again. A connector that is not on the link is not
//! listed and a request for it answers as one that does not exist (`404 no_such_wall_connector`, the same code and
//! body as a made-up id). Nor is one whose open session an admin said a car outside the link charged (or whose
//! attribution names one): it is off the link for as long as that session is open. Nothing in an answer names a
//! car, a serial number, the connector's address or its place.

use super::{Budget, CACHE_MS, Link, STALE_S, admit, cars_of, made_by_every_car_admin, stats::number, token_of};
use crate::resources::wall_connector::WallConnectorService;
use crate::{ApiError, ApiResult, AppState, Conn, Params};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use std::net::IpAddr;
use wallconnector::{Connector, Session, Status};

/// Where the token is read for these routes (below `/api/v1`): the route and everything under it.
pub const READ_PATH: &str = "/deck/wall-connector";

/// Every stat: `(id, label)`, in the key picker's order (`ui/streamdeck/.../stats.js`, `DECK_WALL_CONNECTOR_STATS`).
pub const STATS: &[(&str, &str)] =
    &[("power", "Power"), ("amps", "Current"), ("volts", "Voltage"), ("sessionEnergy", "Session")];

/// Whether a connector naming `cars` is on a link of `mine` (the link's cars that still exist), `existing` being the
/// cars the link must read for a connector that names none ([`cars_to_cover`]; `None`: not known). It names cars and
/// all of them are the link's; or it names none (it could charge any car) and the link has cars and every one of
/// `existing` is among them (another car could be the one it charges, so it is not shown on any other link).
pub fn on_link(cars: &[CarId], mine: &[CarId], existing: Option<&[CarId]>) -> bool {
    if cars.is_empty() { covers_every_car(mine, existing) } else { cars.iter().all(|c| mine.contains(c)) }
}

/// The cars a link must read for a connector that names none to be on it: every car that exists, one an admin marked
/// sold too (that is a reversible flag: the car is still in the fleet, an admin of some cars does not see it, and it
/// can still plug in without any charge of it being read to tell its session). Only when the link's maker is, now, an
/// admin who sees every car are the sold cars left out: the maker sees them anyway, so the link shows nothing the
/// maker could not see. The maker gone, unknown or limited to some cars, a car whose sold flag cannot be read, or an
/// engine that is not there: the sold car counts. `None`: the server cannot list its cars.
fn cars_to_cover(app: &AppState, link: &Link) -> Option<Vec<CarId>> {
    let all = app.cars_existing()?;
    let engine = app.service::<Engine>().ok();
    let every = engine.is_some() && made_by_every_car_admin(app, link);
    Some(cover(all, every, |c| engine.as_ref().is_some_and(|e| engine::query::fleet::is_sold(e, c))))
}

/// The cars of `all` a link must read: every one, or (`maker_sees_every_car`) those that are not `sold`.
fn cover(all: Vec<CarId>, maker_sees_every_car: bool, sold: impl Fn(CarId) -> bool) -> Vec<CarId> {
    if maker_sees_every_car { all.into_iter().filter(|c| !sold(*c)).collect() } else { all }
}

/// Whether a link of `mine` has cars and every car that exists (`existing`, `None`: not known) is one of them.
fn covers_every_car(mine: &[CarId], existing: Option<&[CarId]>) -> bool {
    !mine.is_empty() && existing.is_some_and(|all| all.iter().all(|c| mine.contains(c)))
}

fn no_such() -> ApiError {
    ApiError::not_found("no_such_wall_connector")
}

/// The connectors on the link now, each with its status, by id. Blocking.
fn visible(svc: &WallConnectorService, mine: &[CarId], existing: Option<&[CarId]>) -> Vec<(Connector, Status)> {
    visible_of(svc.list(), |id| svc.sessions(id).ok(), mine, existing)
}

/// [`visible`] of the connectors `list`, their saved sessions read by `sessions` (`None`: they could not be read).
fn visible_of(
    list: Vec<(Connector, Status)>,
    sessions: impl Fn(&str) -> Option<Vec<Session>>,
    mine: &[CarId],
    existing: Option<&[CarId]>,
) -> Vec<(Connector, Status)> {
    let mut out: Vec<(Connector, Status)> =
        list.into_iter().filter(|(c, _)| on_link(&c.cars, mine, existing)).collect();
    out.retain(|(c, st)| match &st.session {
        None => true,
        // an admin's word that the open session is a car's outside the link takes the connector off it; sessions that
        // cannot be read (the word not known) take it off too: it fails closed
        Some(open) => sessions(&c.id).is_some_and(|all| open_session_on_link(&all, open.id, mine)),
    });
    out.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    out
}

/// Whether the open session `open` of a connector whose saved sessions are `all` may be on a link of `mine`: not
/// when an admin said it is a car's outside the link (or no car's).
fn open_session_on_link(all: &[Session], open: u64, mine: &[CarId]) -> bool {
    all.iter().find(|s| s.id == open).is_none_or(|s| !s.assigned || s.car.is_some_and(|x| mine.contains(&x)))
}

/// One connector's answer, from its status at `now_ms`.
fn item(c: &Connector, st: &Status, now_ms: u64) -> Value {
    let vitals = st.vitals.as_ref().filter(|_| !c.paused);
    let at = vitals.and(st.vitals_ms);
    let age = at.map(|a| now_ms.saturating_sub(a) / 1000);
    // the contactor open: no current flows, whatever the last reading of the phases said
    let idle = vitals.is_some_and(|v| v.contactor_closed == Some(false));
    let amps = vitals.and_then(|v| if idle { Some(0.0) } else { v.current() });
    let power = vitals.and_then(|v| if idle { Some(0.0) } else { v.power_kw(c.market()) });
    let volts = vitals.and_then(|v| v.voltage());
    let session = st.session.as_ref().filter(|s| s.end_ms.is_none() && vitals.is_some());
    let energy = session.and_then(Session::energy_kwh);
    json!({
        "connector": { "id": c.id, "name": c.name },
        "at_ms": at,
        "age_s": age,
        "stale": age.is_none_or(|a| a > STALE_S),
        "charging": vitals.map(|v| v.contactor_closed == Some(true)),
        "stats": {
            "power": number("Power", power, 1, "kW"),
            "amps": number("Current", amps, 1, "A"),
            "volts": number("Voltage", volts, 0, "V"),
            "sessionEnergy": number("Session", energy, 1, "kWh"),
        },
    })
}

/// The link's connectors as answers (from the last [`CACHE_MS`] when nothing that decides who is on the link, or
/// which session is open, has changed since). Blocking.
fn items(app: &AppState, link: &Link, mine: &[CarId]) -> ApiResult<Vec<Value>> {
    let Ok(svc) = app.service::<WallConnectorService>() else { return Ok(Vec::new()) };
    let engine = app.service::<Engine>().ok();
    let existing = cars_to_cover(app, link);
    let on = visible(&svc, mine, existing.as_deref());
    let now = wallconnector::now_ms();
    // the key says which cars the link reads, whether they are every car it must read (a connector that names none is
    // on the link then; who made the link now, and which cars are sold, decide which cars it must read, so they are
    // in this one answer), and which connectors (and versions, and open sessions) the answer is for: a change of any is
    // new (and a link never gets the answer made for another link's cars)
    let key = format!(
        "wall-connector|{}|{}|{}",
        mine.iter().map(CarId::to_string).collect::<Vec<_>>().join(","),
        covers_every_car(mine, existing.as_deref()),
        on.iter()
            .map(|(c, st)| format!("{}.{}.{}", c.id, c.version, st.session.as_ref().map_or(0, |s| s.id)))
            .collect::<Vec<_>>()
            .join(",")
    );
    if let Some((at, v)) = app.deck.mem().cache.get(&key)
        && app.now().saturating_sub(*at) <= CACHE_MS
    {
        return Ok(v.as_array().cloned().unwrap_or_default());
    }
    // the open session's car, as the report and the car's Now work it out: never a car outside the link
    let mut out = Vec::new();
    for (c, st) in &on {
        if let (Some(e), Some(open)) = (&engine, &st.session) {
            let rows =
                crate::resources::wall_connector_report::attributed(e, &svc, Some(&c.id), open.start_ms, now + 1, now);
            if rows.iter().any(|a| a.session.id == open.id && a.car.is_some_and(|x| !mine.contains(&x))) {
                continue;
            }
        }
        out.push(item(c, st, now));
    }
    let at = app.now();
    let mut m = app.deck.mem();
    if m.cache.len() >= 64 {
        m.cache.retain(|_, (t, _)| at.saturating_sub(*t) <= CACHE_MS);
    }
    m.cache.insert(key, (at, Value::Array(out.clone())));
    Ok(out)
}

/// The answers of a request: the link's connectors, or the one it names by id or name. Blocking.
fn answer(app: &AppState, ip: IpAddr, token: Option<String>, which: Option<&str>) -> ApiResult<Vec<Value>> {
    let link = admit(app, ip, token.as_deref(), Budget::Plain)?;
    let mine = cars_of(app, &link);
    let all = items(app, &link, &mine)?;
    let Some(want) = which.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(all) };
    let w = want.to_lowercase();
    // only the link's own connectors are looked at: any other answers as none at all
    let hit = all.into_iter().find(|v| {
        v["connector"]["id"].as_str().is_some_and(|id| id == w)
            || v["connector"]["name"].as_str().is_some_and(|n| n.trim().to_lowercase() == w)
    });
    hit.map(|v| vec![v]).ok_or_else(no_such)
}

/// `GET /deck/wall-connector`.
pub(super) async fn list(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    headers: HeaderMap,
    p: Params,
) -> ApiResult<Response> {
    let token = token_of(&headers, &p);
    let items = app.blocking(move |app| answer(app, conn.ip, token, None)).await?;
    Ok(Json(json!({ "items": items })).into_response())
}

/// `GET /deck/wall-connector/<connector>`.
pub(super) async fn one(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    Path(which): Path<String>,
    headers: HeaderMap,
    p: Params,
) -> ApiResult<Response> {
    let token = token_of(&headers, &p);
    let v = app.blocking(move |app| Ok(answer(app, conn.ip, token, Some(&which))?.into_iter().next())).await?;
    Ok(Json(v.ok_or_else(no_such)?).into_response())
}

/// `GET /deck/wall-connector/<connector>/<stat>`: one stat as plain text (`7.7 kW`, `—` without a value).
pub(super) async fn one_stat(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    Path((which, stat)): Path<(String, String)>,
    headers: HeaderMap,
    p: Params,
) -> ApiResult<Response> {
    let stat = stat.strip_suffix(".txt").unwrap_or(&stat).to_string();
    let token = token_of(&headers, &p);
    let text = app
        .blocking(move |app| {
            let v = answer(app, conn.ip, token, Some(&which))?.into_iter().next().ok_or_else(no_such)?;
            if !STATS.iter().any(|(id, _)| *id == stat) {
                return Err(ApiError::new(
                    404,
                    "no_such_stat",
                    format!(
                        "There is no such stat. Stats: {}.",
                        STATS.iter().map(|s| s.0).collect::<Vec<_>>().join(", ")
                    ),
                ));
            }
            Ok(v["stats"][&stat]["text"].as_str().unwrap_or("—").to_string())
        })
        .await?;
    let mut res = text.into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    Ok(res)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use wallconnector::Vitals;

    #[test]
    fn a_connector_whose_sessions_cannot_be_read_is_off_the_link_while_one_goes_on() {
        let c = connector(&[1]);
        let open = Session::start("wc1", 1_000);
        let going = Status { session: Some(open.clone()), ..Status::default() };
        let idle = Status::default();
        let ids = |v: Vec<(Connector, Status)>| v.into_iter().map(|x| x.0.id).collect::<Vec<_>>();
        // read: on it; not read: off it while a session goes on (an admin's word on it is not known), on it when none
        assert_eq!(
            ids(visible_of(vec![(c.clone(), going.clone())], |_| Some(vec![open.clone()]), &[1], None)),
            ["wc1"]
        );
        assert!(visible_of(vec![(c.clone(), going.clone())], |_| None, &[1], None).is_empty());
        assert_eq!(ids(visible_of(vec![(c.clone(), idle)], |_| None, &[1], None)), ["wc1"]);
        // the open session said to be another car's
        let mut said = open.clone();
        (said.car, said.assigned) = (Some(2), true);
        assert!(visible_of(vec![(c, going)], |_| Some(vec![said.clone()]), &[1], None).is_empty());
    }

    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    fn connector(cars: &[CarId]) -> Connector {
        Connector {
            id: "wc1".into(),
            name: "Garage".into(),
            host: "192.0.2.50".into(),
            cars: cars.to_vec(),
            place: None,
            paused: false,
            added_ms: 1,
            version: 1,
            identity: Default::default(),
            foldbacks_seen: None,
            known_market: Default::default(),
        }
    }

    fn charging_status(at: u64) -> Status {
        Status {
            vitals: Some(Vitals {
                contactor_closed: Some(true),
                vehicle_connected: Some(true),
                vehicle_current_a: Some(32.0),
                grid_v: Some(240.0),
                ..Vitals::default()
            }),
            vitals_ms: Some(at),
            ..Status::default()
        }
    }

    #[test]
    fn a_connector_is_on_the_link_when_it_names_cars_and_all_are_the_links() {
        let all = Some(&[1, 2][..]);
        assert!(on_link(&[1], &[1, 2], all));
        assert!(on_link(&[1, 2], &[2, 1], all));
        assert!(!on_link(&[3], &[1, 2], all));
        assert!(!on_link(&[1, 3], &[1, 2], all), "one car outside the link is enough");
        assert!(!on_link(&[1], &[], all));
        // what is named is the whole question: which cars exist does not matter, and not knowing them neither
        assert!(on_link(&[1], &[1], all));
        assert!(on_link(&[1], &[1], None));
    }

    #[test]
    fn a_connector_that_names_no_car_is_on_a_link_of_every_car_that_exists_only() {
        // the link's cars are every car there is: no other car for it to tell of
        assert!(on_link(&[], &[1, 2], Some(&[1, 2])));
        assert!(on_link(&[], &[2, 1], Some(&[1, 2])), "in any order");
        assert!(on_link(&[], &[7], Some(&[7])));
        // a link of some cars: another car exists, so it could be that car's
        assert!(!on_link(&[], &[1], Some(&[1, 2])));
        assert!(!on_link(&[], &[1, 2], Some(&[1, 2, 3])));
        assert!(!on_link(&[], &[2], Some(&[1, 2])), "any one car outside the link is enough");
        // a car that is gone is not in `existing`, and the link's own `mine` has only cars that exist: the rest is covered
        assert!(on_link(&[], &[1], Some(&[1])));
        assert!(on_link(&[], &[1, 2], Some(&[1, 2])));
        // an empty server, a link of no cars, or a set of cars that is not known: none (it fails closed)
        assert!(!on_link(&[], &[], Some(&[])));
        assert!(!on_link(&[], &[1], None));
        assert!(!on_link(&[], &[], None));
        assert!(!on_link(&[], &[], Some(&[1, 2])));
    }

    #[test]
    fn a_sold_car_need_not_be_read_by_a_link_made_by_an_admin_of_every_car_only() {
        // cars 1 (not sold) and 2 (sold): the owner's case, a link of car 1 made by an admin of every car
        let sold = |c: CarId| c == 2;
        let must = cover(vec![1, 2], true, sold);
        assert_eq!(must, [1]);
        assert!(on_link(&[], &[1], Some(must.as_slice())), "the sold car is left out for such a maker");
        // any other maker (some cars, demoted, gone, unknown): the sold car counts, as before
        let must = cover(vec![1, 2], false, sold);
        assert_eq!(must, [1, 2]);
        assert!(!on_link(&[], &[1], Some(must.as_slice())));
        // a car that is not sold still counts for an admin of every car
        let must = cover(vec![1, 2, 3], true, sold);
        assert_eq!(must, [1, 3]);
        assert!(!on_link(&[], &[1], Some(must.as_slice())), "car 3 is not sold and not on the link");
        assert!(on_link(&[], &[1, 3], Some(must.as_slice())));
        // nothing left to read (every car sold): a link that has a car is covered, one of no cars is not
        let must = cover(vec![2], true, sold);
        assert!(must.is_empty());
        assert!(on_link(&[], &[2], Some(must.as_slice())));
        assert!(!on_link(&[], &[], Some(must.as_slice())));
    }

    #[test]
    fn only_an_account_that_is_now_an_admin_of_every_car_is_a_maker_who_sees_every_car() {
        use super::super::maker_sees_every_car;
        let account = |role, cars, created_ms| accounts::AccountView {
            id: 1,
            name: "owner".into(),
            role,
            two_step: false,
            cars,
            ui_pack: None,
            created_ms,
            password_needed: false,
        };
        assert!(maker_sees_every_car(&account(accounts::Role::Admin, None, 100), 200));
        assert!(maker_sees_every_car(&account(accounts::Role::Admin, None, 200), 200));
        // an admin of some cars (or of none), or a watcher, whatever cars: not
        assert!(!maker_sees_every_car(&account(accounts::Role::Admin, Some(2), 100), 200));
        assert!(!maker_sees_every_car(&account(accounts::Role::Admin, Some(0), 100), 200));
        assert!(!maker_sees_every_car(&account(accounts::Role::WatchOnly, None, 100), 200));
        // an account of the same name made after the link was: not the one that made it
        assert!(!maker_sees_every_car(&account(accounts::Role::Admin, None, 201), 200));
    }

    #[test]
    fn a_connector_that_names_no_car_still_goes_off_the_link_with_a_session_an_admin_gave_to_a_car_outside_it() {
        let anyone = connector(&[]);
        let open = Session::start("wc1", 1_000);
        let going = Status { session: Some(open.clone()), ..Status::default() };
        let ids = |v: Vec<(Connector, Status)>| v.into_iter().map(|x| x.0.id).collect::<Vec<_>>();
        let every = Some(&[1, 2][..]);
        // a link of every car: on it, unless the session is said to be a car it does not read (one that does not exist)
        assert_eq!(
            ids(visible_of(vec![(anyone.clone(), going.clone())], |_| Some(vec![open.clone()]), &[1, 2], every)),
            ["wc1"]
        );
        let mut said = open.clone();
        (said.car, said.assigned) = (Some(2), true);
        assert_eq!(
            ids(visible_of(vec![(anyone.clone(), going.clone())], |_| Some(vec![said.clone()]), &[1, 2], every)),
            ["wc1"]
        );
        (said.car, said.assigned) = (Some(9), true);
        assert!(
            visible_of(vec![(anyone.clone(), going.clone())], |_| Some(vec![said.clone()]), &[1, 2], every).is_empty()
        );
        (said.car, said.assigned) = (None, true);
        assert!(
            visible_of(vec![(anyone.clone(), going.clone())], |_| Some(vec![said.clone()]), &[1, 2], every).is_empty(),
            "said to be no car's"
        );
        // sessions that cannot be read: off it while one goes on
        assert!(visible_of(vec![(anyone.clone(), going)], |_| None, &[1, 2], every).is_empty());
        // a link of some cars: off it, whatever the session
        assert!(visible_of(vec![(anyone.clone(), Status::default())], |_| None, &[1], every).is_empty());
        assert_eq!(ids(visible_of(vec![(anyone, Status::default())], |_| None, &[1, 2], every)), ["wc1"]);
    }

    #[test]
    fn an_answer_has_the_readings_and_no_identity() {
        let c = connector(&[1]);
        let v = item(&c, &charging_status(1_000_000), 1_012_000);
        assert_eq!(v["connector"], json!({ "id": "wc1", "name": "Garage" }));
        assert_eq!(
            (v["age_s"].clone(), v["stale"].clone(), v["charging"].clone()),
            (json!(12), json!(false), json!(true))
        );
        assert_eq!(v["stats"]["power"]["text"], "7.7 kW");
        assert_eq!(v["stats"]["amps"]["text"], "32.0 A");
        assert_eq!(v["stats"]["volts"]["text"], "240 V");
        assert_eq!(v["stats"]["sessionEnergy"]["value"], Value::Null, "no open session: no energy");
        let text = v.to_string();
        for secret in ["192.0.2.50", "serial", "host", "place", "cars"] {
            assert!(!text.contains(secret), "{secret}");
        }
        // old readings are stale; none at all is stale without a value
        assert_eq!(item(&c, &charging_status(1_000_000), 1_000_000 + (STALE_S + 1) * 1000)["stale"], true);
        let none = item(&c, &Status::default(), 5);
        assert_eq!((none["stale"].clone(), none["stats"]["power"]["text"].clone()), (json!(true), json!("—")));
        // contactor open: nothing flows; paused: nothing is known
        let mut idle = charging_status(1_000_000);
        idle.vitals.as_mut().unwrap().contactor_closed = Some(false);
        assert_eq!(item(&c, &idle, 1_000_000)["stats"]["power"]["value"], 0.0);
        let mut paused = connector(&[1]);
        paused.paused = true;
        assert_eq!(item(&paused, &charging_status(1), 2)["stats"]["power"]["value"], Value::Null);
    }

    /// A North American Gen 3 connector's real vitals at 48 A on one phase: its channels read 22.3, 26.2 and 26.1 A
    /// and a third voltage of 120.5 V, and the car drew 11.6 kW, not their 15.0 kW.
    fn north_american_48a() -> Status {
        let body =
            std::fs::read(format!("{ROOT}/crates/wallconnector/tests/fixtures/gen3_north_america_48a_vitals.json"))
                .unwrap();
        Status { vitals: Some(Vitals::parse(&body).unwrap()), vitals_ms: Some(1_000_000), ..Status::default() }
    }

    #[test]
    fn a_north_american_connectors_power_is_the_cars_current_at_the_grid_voltage() {
        let st = north_american_48a();
        let mut c = connector(&[1]);
        for part in [None, Some("1457768-02-H")] {
            c.identity.part_number = part.map(String::from);
            let v = item(&c, &st, 1_005_000);
            assert_eq!(v["stats"]["power"]["text"], "11.6 kW", "{part:?}");
            assert_eq!(v["stats"]["amps"]["text"], "48.5 A", "{part:?}");
            assert_eq!(v["stats"]["volts"]["text"], "239 V", "{part:?}");
        }
    }

    /// Vitals that look three phase (three supply voltages and three currents): the power is the car's or the three
    /// phases' by the connector's part number (`item` hands the connector's market on), not by the vitals alone.
    #[test]
    fn the_power_goes_by_the_connectors_part_number_where_the_vitals_look_three_phase() {
        let st = Status {
            vitals: Some(Vitals {
                contactor_closed: Some(true),
                vehicle_connected: Some(true),
                vehicle_current_a: Some(32.0),
                grid_v: Some(240.0),
                current_a_a: Some(32.0),
                current_b_a: Some(31.0),
                current_c_a: Some(30.0),
                voltage_a_v: Some(240.0),
                voltage_b_v: Some(241.0),
                voltage_c_v: Some(239.0),
                ..Vitals::default()
            }),
            vitals_ms: Some(1_000_000),
            ..Status::default()
        };
        let mut c = connector(&[1]);
        for (part, kw) in [(Some("1457768-02-H"), "7.7 kW"), (Some("1529455-02-D"), "22.3 kW"), (None, "22.3 kW")] {
            c.identity.part_number = part.map(String::from);
            assert_eq!(item(&c, &st, 1_005_000)["stats"]["power"]["text"], kw, "{part:?}");
        }
    }

    #[test]
    fn the_plugins_and_the_servers_wall_connector_stats_are_the_same() {
        let js =
            std::fs::read_to_string(format!("{ROOT}/ui/streamdeck/com.sentrymate.stats.sdPlugin/stats.js")).unwrap();
        let list = js.split("var DECK_WALL_CONNECTOR_STATS = [").nth(1).unwrap().split("];").next().unwrap();
        let theirs: Vec<(String, String)> = list
            .split("['")
            .skip(1)
            .map(|p| {
                let mut it = p.split("', '");
                let id = it.next().unwrap().to_string();
                (id, it.next().unwrap().split("']").next().unwrap().to_string())
            })
            .collect();
        let ours: Vec<(String, String)> = STATS.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect();
        assert_eq!(theirs, ours, "stats.js and STATS");
        let doc = std::fs::read_to_string(format!("{ROOT}/docs/ui-api.md")).unwrap();
        let line = doc.lines().find(|l| l.starts_with("- **Wall Connector stats** ")).expect("the docs' list");
        let ids: Vec<&str> = line.split(" (").next().unwrap().split('`').skip(1).step_by(2).collect();
        assert_eq!(ids, STATS.iter().map(|s| s.0).collect::<Vec<_>>(), "docs/ui-api.md and STATS");
    }
}
