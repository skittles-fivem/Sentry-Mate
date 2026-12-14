//! The schedules and the command service joined: what the schedules ask of it ([`Commands`]) and what it tells them of
//! the Pi ([`Onward`]). [`crate::Builder::build`] puts it in place, so no server runs with one and not the other.

use super::commands::{self, Answer, Ask, Commands};
use super::pending::{self, Outcome, ResSched};
use super::{Took, command_changed, received, status_changed};
use crate::broker::InternalMsg;
use crate::control::service::{self, By, Done, Onward, Route, is_schedule_verb};
use crate::control::store;
use crate::ctx::Viewer;
use crate::{ApiResult, AppState, ids};
use carlink::{enc, envelope};
use model::CarId;
use serde_json::{Map, Value};

pub struct Joined;

impl Commands for Joined {
    fn seen<'a>(
        &'a self,
        app: &'a AppState,
        viewer: &'a Viewer,
        car: CarId,
        key: Option<&'a str>,
        body: &'a Map<String, Value>,
    ) -> Answer<'a, Option<Value>> {
        Box::pin(service::seen(app, viewer.id(), car, Route::Schedules, key, body))
    }

    fn issue<'a>(&'a self, app: &'a AppState, ask: Ask) -> Answer<'a, Value> {
        let ask = service::Ask {
            by: By::Person(ask.viewer),
            car: ask.car,
            route: Route::Schedules,
            body: ask.body,
            key: ask.key,
            gates: Some(ask.gates),
        };
        Box::pin(service::issue(app, ask))
    }

    fn rows(&self, app: &AppState, car: CarId, since_ms: u64) -> ApiResult<Vec<pending::Row>> {
        Ok(service::rows(app, car, since_ms, is_schedule_verb)?.iter().map(row).collect())
    }

    fn edit_seen(&self, app: &AppState, car: CarId, id: &str, outcome: Outcome) {
        let state = match outcome {
            Outcome::Saved => Some("in_pi_list"),
            Outcome::ChangedAgain => Some("changed_again"),
            Outcome::NotSeen => Some("unconfirmed"),
            Outcome::Cleared => None,
        };
        logged("what became of an edit", service::edit_seen(app, car, id, state));
    }
}

impl Onward for Joined {
    fn sched<'a>(&'a self, app: &'a AppState, car: CarId, m: InternalMsg) -> Done<'a> {
        Box::pin(async move {
            // (an old one is what the broker kept, or what the Pi sent twice)
            if let Some(Took::Dropped(why)) = logged("a schedule list", received(app, m).await)
                && why != "old"
            {
                tracing::warn!("car control: a schedule list of {} was dropped: {why}", ids::car(car));
            }
        })
    }

    fn status<'a>(&'a self, app: &'a AppState, car: CarId, status: Map<String, Value>, recv_ms: u64) -> Done<'a> {
        Box::pin(async move {
            logged("a status", status_changed(app, car, status, recv_ms).await);
        })
    }

    fn command<'a>(&'a self, app: &'a AppState, car: CarId, of: store::Row) -> Done<'a> {
        Box::pin(async move {
            logged("a command", command_changed(app, car, row(&of)).await);
        })
    }
}

/// What the service has in hand goes on whatever becomes of it here.
fn logged<T>(what: &str, r: ApiResult<T>) -> Option<T> {
    match r {
        Ok(t) => Some(t),
        // (while the server stops or its data is moved, nothing is done: not an error)
        Err(e) if e.status == 503 => None,
        Err(e) => {
            tracing::error!("car control: {what} could not be taken in by the schedules: {e}");
            None
        }
    }
}

/// The service's row as the schedules look at it.
fn row(r: &store::Row) -> pending::Row {
    pending::Row {
        id: r.id.clone(),
        account: r.account.map(ids::account).unwrap_or_default(),
        verb: r.verb.clone(),
        args: r.args.clone(),
        status: r.status.clone(),
        code: r.code.clone(),
        msg: r.msg.clone(),
        sched: r.sched.as_ref().and_then(ResSched::read),
        at_ms: r.signed_final.as_deref().and_then(said_at),
        // (`unknown`, and `cancelled` before the Pi said so, have no final: when that was decided here)
        ended_ms: r.final_ms.or((!r.in_flight()).then_some(r.at_ms)),
        exec_deadline_ms: r.exec_deadline_ms,
        waiting: r.waiting,
        cancel_why: r.cancel_why.clone(),
    }
}

/// When the Pi says it answered: `at_ms` of the answer it signed (checked when it came), by its own clock.
fn said_at(signed: &str) -> Option<u64> {
    let outer = envelope::read_outer(&enc::b64url_decode(signed)?).ok()?;
    carlink::json::parse_object(&enc::b64url_decode(&outer.p)?).ok()?.get("at_ms")?.as_u64()
}

/// What [`crate::Builder::build`] registers.
pub(crate) fn commands() -> commands::Link {
    commands::Link(std::sync::Arc::new(Joined))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use carlink::envelope::Kind;
    use serde_json::json;

    #[test]
    fn a_row_has_the_pis_time_from_what_it_signed() {
        let signed = envelope::seal(
            Kind::Res,
            &envelope::signing_key(&[7; 32]),
            json!({ "v": 1, "at_ms": 5_000 }).to_string().as_bytes(),
        );
        let mut r = store::Row {
            account: Some(2),
            status: "done".into(),
            final_ms: Some(9_000),
            at_ms: 9_900,
            signed_final: Some(enc::b64url(&signed)),
            sched: json!({ "ver": 4, "item": "ch-1", "read_back": false }).as_object().cloned(),
            ..store::Row::default()
        };
        let got = row(&r);
        assert_eq!((got.account.as_str(), got.at_ms, got.ended_ms), ("a2", Some(5_000), Some(9_000)));
        assert_eq!(got.sched, Some(ResSched { ver: 4, item: "ch-1".into(), read_back: false }));
        // no final came: this server's clock says when it ended, and nothing the Pi's
        (r.status, r.final_ms, r.signed_final) = ("unknown".into(), None, None);
        assert_eq!((row(&r).at_ms, row(&r).ended_ms), (None, Some(9_900)));
        r.status = "accepted".into();
        assert_eq!(row(&r).ended_ms, None);
    }
}
