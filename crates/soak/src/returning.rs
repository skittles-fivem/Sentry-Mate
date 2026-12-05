//! A car back from days away in the middle of the run (`--return-after-mins`): one more car whose bridge holds back
//! its `--history-days` of logs until some minutes into the measured run, then sends them all at once while every
//! other car is measured. That is the heaviest catch-up there is for the server: days of logs of one car decoded
//! beside the other cars' live logs and the chaos. The report says how long the server took to digest it.
//!
//! The car's own logs are measured once its backlog is sent (the logs due while it was sent are sent too, as backlog,
//! not measured).

use crate::feed::{self, Bridge};
use crate::http::Web;
use crate::state::{CarTrack, S, with};
use crate::util::{Stop, nap, now_ms, stopped};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

pub struct Returning {
    /// The car's bridge with its logs not sent yet (from `--history-days` back).
    pub bridge: Bridge,
    pub key: String,
    /// Into the measured run: when the backlog is sent.
    pub after: Duration,
    /// The run's cars (the level of the engine's queue that is idle: see `settle`).
    pub cars: u32,
    /// How long the server has to digest the backlog.
    pub digest_limit: Duration,
}

/// How the digest went, for the report: `digested` (the engine's queue went down to idle), `not digested` (it did
/// not within the limit) or `run ended` (the run ended first).
pub fn digest_json(state: &str, took_ms: u64, queued: &Value, decoded: u64, per_s: f64) -> Value {
    json!({ "state": state, "took_ms": took_ms, "queued": queued, "logs_decoded": decoded,
            "decoded_per_s": (per_s * 10.0).round() / 10.0 })
}

/// A failure of the run the returning car's record means, if any.
pub fn failure(r: &Value, expected: bool) -> Option<String> {
    if r.is_null() {
        return expected.then(|| "the car that was to come back from days away never did (the run ended first)".into());
    }
    let state = r["state"].as_str().unwrap_or("");
    match state {
        "digested" | "run ended" | "sending" => None,
        "send failed" => Some(format!(
            "the car back from days away: its backlog was not sent ({})",
            r["error"].as_str().unwrap_or("?")
        )),
        _ => Some(format!(
            "the car back from days away: the server had not digested its {} logs in {:.0} s ({} still queued)",
            r["logs"],
            r["digest"]["took_ms"].as_u64().unwrap_or(0) as f64 / 1000.0,
            r["digest"]["queued"]
        )),
    }
}

pub async fn run(r: Returning, web: Arc<Web>, s: S, mut stop: Stop) {
    let Returning { mut bridge, key, after, cars, digest_limit } = r;
    if nap(&mut stop, after).await {
        return;
    }
    let car = bridge.car.clone();
    let began = now_ms();
    with(&s, |sh| sh.returning = json!({ "car": car, "state": "sending", "began_ms": began }));
    crate::say(&format!("{car}: back from days away, sending its backlog at once"));
    let logs = match feed::history(&mut bridge, began, &s, &mut stop).await {
        Ok(n) => n,
        Err(e) => {
            if !stopped(&stop) {
                with(&s, |sh| {
                    sh.returning = json!({ "car": car, "state": "send failed", "began_ms": began, "error": e });
                    sh.note(format!("{car}: its backlog was not sent: {e}"));
                });
            }
            return;
        }
    };
    let sent = now_ms();
    crate::say(&format!(
        "{car}: backlog of {logs} logs sent in {:.0} s; the server digests it",
        (sent - began) as f64 / 1000.0
    ));
    // (its own logs are measured from now: those due while the backlog went are sent as backlog)
    let live_from = Arc::new(AtomicU64::new(sent));
    with(&s, |sh| {
        sh.cars.insert(
            car.clone(),
            CarTrack {
                id: car.clone(),
                key,
                role: vec!["back from days away in the run"],
                measured_from_ms: sent,
                ..Default::default()
            },
        );
        sh.returning = json!({ "car": car, "state": "digesting", "began_ms": began, "logs": logs, "sent_ms": sent,
                               "send_took_ms": sent - began });
    });
    let digest = async {
        let mut stop2 = stop.clone();
        let st = tokio::select! {
            st = crate::settle(&web, digest_limit, cars, "the returned car's backlog", false) => Some(st),
            () = async { while !stopped(&stop2) && stop2.changed().await.is_ok() {} } => None,
        };
        let (state, st) = match st {
            Some(st) if st.settled => ("digested", st),
            Some(st) => ("not digested", st),
            None => ("run ended", crate::Settle { took_ms: now_ms() - sent, ..Default::default() }),
        };
        let d = digest_json(state, st.took_ms, &st.queued, st.decoded, st.decoded_per_s);
        with(&s, |sh| {
            sh.returning = json!({ "car": car, "state": state, "began_ms": began, "logs": logs, "sent_ms": sent,
                                   "send_took_ms": sent - began, "digest": d });
        });
    };
    tokio::join!(feed::run(bridge, s.clone(), stop.clone(), live_from), digest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backlog_the_server_did_not_digest_or_never_sent_fails_the_run() {
        assert_eq!(failure(&Value::Null, false), None);
        assert!(failure(&Value::Null, true).is_some());
        let ok = json!({ "state": "digested", "logs": 10 });
        assert_eq!(failure(&ok, true), None);
        assert_eq!(failure(&json!({ "state": "run ended" }), true), None);
        let late = json!({ "state": "not digested", "logs": 10_000,
                           "digest": digest_json("not digested", 1_800_000, &json!(412), 3_000, 1.7) });
        let f = failure(&late, true).unwrap();
        assert!(f.contains("10000 logs") && f.contains("1800 s") && f.contains("412 still queued"), "{f}");
        assert!(failure(&json!({ "state": "send failed", "error": "gave up" }), true).unwrap().contains("gave up"));
    }
}
