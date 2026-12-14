//! What became of the edits sent from here (docs/car-control.md, S.4 "Pending edits"): pure functions over a command's
//! row and the list the Pi sent last. Nothing here can send anything, whatever an edit came to: its end is what a page
//! shows, no more (S.3, "No echo").

use super::List;
use carlink::registry;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// How long an edit whose read-back failed waits for a newer read of the car.
pub const READ_BACK_MS: u64 = 30 * 60_000;
/// How long one that ended is still listed (its tick, or why it failed).
pub const SHOWN_MS: u64 = 2 * 60_000;

/// A command of the schedules' route as the command service keeps it (its row).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    pub id: String,
    /// Who sent it (`a2`).
    pub account: String,
    pub verb: String,
    /// As it was sent (nothing in these verbs' args is secret).
    pub args: Map<String, Value>,
    /// `queued`, `accepted`, a final's status (D.6), or `unknown` (none by the deadline and 10 s).
    pub status: String,
    pub code: Option<String>,
    /// The Pi's words, cleaned (D.6).
    pub msg: Option<String>,
    pub sched: Option<ResSched>,
    /// The final's `at_ms` (the Pi's clock).
    pub at_ms: Option<u64>,
    /// When it ended here: the final came, or it became `unknown` or `cancelled` (this server's clock).
    pub ended_ms: Option<u64>,
    pub exec_deadline_ms: u64,
    /// Not sent yet: another command of the car runs first.
    pub waiting: bool,
    /// Why it was cancelled here.
    pub cancel_why: Option<String>,
}

/// A result's `sched` (D.6), as `carlink::msg::res_sched` keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResSched {
    pub ver: u64,
    pub item: String,
    /// `false`: the read after the write failed, so `ver` is the one before it.
    pub read_back: bool,
}

impl ResSched {
    pub fn read(m: &Map<String, Value>) -> Option<ResSched> {
        Some(ResSched {
            ver: m.get("ver")?.as_u64()?,
            item: m.get("item")?.as_str()?.to_string(),
            read_back: m.get("read_back").and_then(Value::as_bool) != Some(false),
        })
    }
}

/// How an edit that may have been made ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The list shows it.
    Saved,
    /// The list is as new as the edit, and shows something else.
    ChangedAgain,
    /// No read of the car showed it in [`READ_BACK_MS`].
    NotSeen,
    /// Nobody knows whether it was made: the newer list is what there is.
    Cleared,
}

/// Whether the verb changes the list (`warmup-test-*` do not).
pub fn is_edit(verb: &str) -> bool {
    matches!(verb, "sched-add" | "sched-edit" | "sched-delete" | "warmup-set")
}

/// The item a command is about, once it is known (an added one's id is the Pi's to choose).
pub fn item_of(row: &Row) -> Option<&str> {
    match row.verb.as_str() {
        "warmup-set" => Some("wu"),
        "sched-add" => row.sched.as_ref().map(|s| s.item.as_str()),
        _ => row.args.get("item").and_then(Value::as_str),
    }
}

/// Whether the list shows the edit (S.4): an added item is there, a deleted one is not, an edited one has the values
/// that were sent.
fn shows(row: &Row, list: &List) -> bool {
    let there = item_of(row).and_then(|id| list.item(id));
    match row.verb.as_str() {
        "sched-add" => there.is_some(),
        "sched-delete" => there.is_none(),
        _ => there.is_some_and(|i| same_fields(i, &row.args)),
    }
}

/// Whether an item has the fields of `args`: each of its type's, an absent one being absent in both; a place within
/// the tolerance of S.2 (the car keeps it as a 32-bit float).
fn same_fields(item: &Map<String, Value>, args: &Map<String, Value>) -> bool {
    let fields = item.get("type").and_then(Value::as_str).and_then(registry::item_fields).unwrap_or_default();
    !fields.is_empty()
        && fields.iter().all(|f| {
            let get = |m: &Map<String, Value>| m.get(f.name).filter(|v| !v.is_null()).cloned();
            match (get(item), get(args)) {
                (Some(a), Some(b)) if matches!(f.name, "lat" | "lon") => {
                    a.as_i64().zip(b.as_i64()).is_some_and(|(a, b)| carlink::sched::latlon_equal(a, b))
                }
                (a, b) => a == b,
            }
        })
}

/// What the edit came to, as far as `list` (the one stored now) can tell; `None`: nothing yet.
pub fn decide(row: &Row, list: Option<&List>, now: u64) -> Option<Outcome> {
    let by_list = |l: &List| match (l.shared, shows(row, l)) {
        // (the Pi shares no list any more: there is nothing to see the edit in)
        (false, _) => Outcome::Cleared,
        (true, true) => Outcome::Saved,
        (true, false) => Outcome::ChangedAgain,
    };
    match (row.status.as_str(), &row.sched) {
        ("done", Some(s)) if is_edit(&row.verb) && s.read_back => list.filter(|l| l.ver >= s.ver).map(by_list),
        ("done", Some(_)) if is_edit(&row.verb) => {
            let newer = |l: &&List| !l.shared || l.car_ok_ms().zip(row.at_ms).is_some_and(|(read, done)| read > done);
            let late = row.ended_ms.is_some_and(|t| now >= t.saturating_add(READ_BACK_MS));
            list.filter(newer).map(by_list).or(late.then_some(Outcome::NotSeen))
        }
        // (a `done` without the version it is in, or no final at all: the next list is the truth)
        ("done", None) if is_edit(&row.verb) => {
            list.filter(|l| row.ended_ms.is_some_and(|t| l.recv_ms > t)).map(|_| Outcome::Cleared)
        }
        ("unknown", _) => list.filter(|l| l.recv_ms > row.exec_deadline_ms).map(|_| Outcome::Cleared),
        _ => None,
    }
}

/// When the command stopped pending (`None`: it has not).
pub fn ended(row: &Row, outcome: Option<(Outcome, u64)>) -> Option<u64> {
    match row.status.as_str() {
        "refused" | "failed" | "expired" | "cancelled" => row.ended_ms,
        "done" if !is_edit(&row.verb) => row.ended_ms,
        "done" | "unknown" => outcome.map(|o| o.1),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::tests::{charge, list, warmup};
    use super::*;
    use serde_json::json;

    fn row(verb: &str, args: Value, sched: Option<(u64, &str, bool)>) -> Row {
        Row {
            id: "x".into(),
            account: "a1".into(),
            verb: verb.into(),
            args: args.as_object().unwrap().clone(),
            status: "done".into(),
            sched: sched.map(|(ver, item, read_back)| ResSched { ver, item: item.into(), read_back }),
            at_ms: Some(1_000),
            ended_ms: Some(2_000),
            exec_deadline_ms: 3_000,
            ..Row::default()
        }
    }

    fn edit_args(lat: i64) -> Value {
        json!({ "base_version": 4, "item": "ch-5", "type": "charge", "name": "Home", "days": 62, "start": 120,
                "end": 360, "one_time": false, "enabled": true, "lat": lat, "lon": -122_000_000 })
    }

    #[test]
    fn done_waits_for_the_version_it_is_in() {
        let r = row("sched-edit", edit_args(37_000_015), Some((5, "ch-5", true)));
        let at = |ver| list(ver, vec![charge(5, ver.min(5)), warmup(1)]);
        assert_eq!(decide(&r, None, 9), None);
        assert_eq!(decide(&r, Some(&at(4)), u64::MAX), None, "however long it takes");
        // (15 micro-degrees off still counts)
        assert_eq!(decide(&r, Some(&at(5)), 9), Some(Outcome::Saved));
        assert_eq!(decide(&r, Some(&at(8)), 9), Some(Outcome::Saved));
        let far = row("sched-edit", edit_args(37_000_021), Some((5, "ch-5", true)));
        assert_eq!(decide(&far, Some(&at(5)), 9), Some(Outcome::ChangedAgain));
        let gone = list(6, vec![warmup(1)]);
        assert_eq!(decide(&r, Some(&gone), 9), Some(Outcome::ChangedAgain));
        // an optional field left out must be gone too
        let mut args = edit_args(37_000_000);
        args.as_object_mut().unwrap().remove("name");
        assert_eq!(
            decide(&row("sched-edit", args, Some((5, "ch-5", true))), Some(&at(5)), 9),
            Some(Outcome::ChangedAgain)
        );
    }

    #[test]
    fn adds_deletes_and_the_warm_up() {
        let l = list(5, vec![charge(5, 5), warmup(5)]);
        let add = |id| row("sched-add", json!({ "base_version": 4, "type": "charge" }), Some((5, id, true)));
        assert_eq!(decide(&add("ch-5"), Some(&l), 9), Some(Outcome::Saved));
        assert_eq!(decide(&add("ch-6"), Some(&l), 9), Some(Outcome::ChangedAgain));
        let del = |id: &str| row("sched-delete", json!({ "base_version": 4, "item": id }), Some((5, id, true)));
        assert_eq!(decide(&del("ch-6"), Some(&l), 9), Some(Outcome::Saved));
        assert_eq!(decide(&del("ch-5"), Some(&l), 9), Some(Outcome::ChangedAgain));
        let mut set = warmup(5);
        for k in ["id", "type", "ver", "origin", "at_ms"] {
            set.as_object_mut().unwrap().remove(k);
        }
        set["base_version"] = json!(4);
        assert_eq!(decide(&row("warmup-set", set.clone(), Some((5, "wu", true))), Some(&l), 9), Some(Outcome::Saved));
        set["high_dc"] = json!(212);
        assert_eq!(decide(&row("warmup-set", set, Some((5, "wu", true))), Some(&l), 9), Some(Outcome::ChangedAgain));
    }

    #[test]
    fn a_failed_read_back_waits_for_a_newer_read_of_the_car() {
        let r = row("sched-edit", edit_args(37_000_000), Some((4, "ch-5", false)));
        // the list's read of the car was at `pi_ms` - 500: not after the result, then after it
        let read_at = |ok: u64, ver| {
            let mut l = list(ver, vec![charge(5, ver), warmup(1)]);
            l.car_read = Some(json!({ "state": "ok", "ok_ms": ok }));
            l
        };
        assert_eq!(decide(&r, Some(&read_at(900, 4)), 2_001), None);
        assert_eq!(decide(&r, Some(&read_at(1_000, 7)), 2_001), None, "a newer list, not a newer read");
        assert_eq!(decide(&r, Some(&read_at(1_001, 7)), 2_001), Some(Outcome::Saved));
        assert_eq!(decide(&r, Some(&read_at(900, 4)), 2_000 + READ_BACK_MS - 1), None);
        assert_eq!(decide(&r, Some(&read_at(900, 4)), 2_000 + READ_BACK_MS), Some(Outcome::NotSeen));
    }

    #[test]
    fn unknown_until_the_next_list_and_failures_at_once() {
        let mut r = row("sched-delete", json!({ "base_version": 1, "item": "ch-5" }), None);
        let got = |recv| {
            let mut l = list(5, vec![warmup(1)]);
            l.recv_ms = recv;
            l
        };
        r.status = "unknown".into();
        assert_eq!(decide(&r, Some(&got(3_000)), 9), None);
        assert_eq!(decide(&r, Some(&got(3_001)), 9), Some(Outcome::Cleared));
        assert_eq!(ended(&r, None), None);
        for s in ["refused", "failed", "expired", "cancelled"] {
            r.status = s.into();
            assert_eq!((decide(&r, Some(&got(9_000)), 9), ended(&r, None)), (None, Some(2_000)), "{s}");
        }
        for s in ["queued", "accepted"] {
            r.status = s.into();
            assert_eq!((decide(&r, Some(&got(9_000)), 9), ended(&r, None)), (None, None), "{s}");
        }
        // the Pi stopped sharing: nothing to see it in
        r = row("sched-add", json!({}), Some((5, "ch-9", true)));
        let mut off = got(1);
        (off.shared, off.ver) = (false, 6);
        assert_eq!(decide(&r, Some(&off), 9), Some(Outcome::Cleared));
        // a test run ends with its final
        assert_eq!(ended(&row("warmup-test-stop", json!({}), None), None), Some(2_000));
    }
}
