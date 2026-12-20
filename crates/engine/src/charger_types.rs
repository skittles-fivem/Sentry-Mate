//! What kind of charger a charge was at: told from its invoice, its place and its name when read ([`told`]), or as an
//! admin set it. One set is kept by the time of the charge it was set on, not by its id, so it stays with the charge
//! when its history is built again, joined or split; and goes with it to another car or another time
//! ([`crate::rehome`]).

use crate::query::QueryError;
use crate::records::{self, NS};
use crate::{Engine, Result};
use db::Db;
use model::{CarId, Charge, Source};
use serde::{Deserialize, Serialize};

/// The kinds of charger an admin can set.
pub const KINDS: [&str; 6] = ["supercharger", "service_center", "destination", "home", "work", "other"];

/// A kind set on the charge of a stretch of time, and the family of rows that charge was of: what moves an import's rows
/// takes their kinds with it, not those of the car's own charges at the same time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Set {
    pub start_ms: u64,
    pub end_ms: u64,
    pub source: Source,
    pub kind: String,
}

impl Set {
    fn of(ch: &Charge, kind: &str) -> Set {
        Set { start_ms: ch.start_ms, end_ms: ch.end_ms.max(ch.start_ms + 1), source: ch.source, kind: kind.into() }
    }

    /// How long it and the charge share (ms).
    fn shared(&self, ch: &Charge) -> u64 {
        self.end_ms.min(ch.end_ms.max(ch.start_ms + 1)).saturating_sub(self.start_ms.max(ch.start_ms))
    }
}

/// The kinds set on a car's charges, read once for an answer.
#[derive(Debug, Default)]
pub(crate) struct Sets(Vec<Set>);

impl Sets {
    /// The kind set on `ch`: the one that shares the most of its time, one set on a charge of its own family first.
    pub fn of(&self, ch: &Charge) -> Option<&'static str> {
        let best = self.0.iter().filter(|s| s.shared(ch) > 0).max_by_key(|s| (s.source == ch.source, s.shared(ch)))?;
        KINDS.into_iter().find(|k| *k == best.kind)
    }
}

static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn key(car: CarId) -> String {
    format!("car/{car}/charger-types")
}

fn all(db: &Db, car: CarId) -> Result<Vec<Set>> {
    Ok(records::get(db, NS, &key(car))?.unwrap_or_default())
}

pub(crate) fn sets(db: &Db, car: CarId) -> Result<Sets> {
    Ok(Sets(all(db, car)?))
}

/// Changes a car's kinds in one write (nothing is written when `f` leaves them as they are).
fn change(db: &Db, car: CarId, f: impl FnOnce(&mut Vec<Set>)) -> Result<()> {
    let _one = crate::lock(&WRITING);
    let before = all(db, car)?;
    let mut now = before.clone();
    f(&mut now);
    if now == before {
        return Ok(());
    }
    now.sort_by_key(|s| (s.start_ms, s.end_ms));
    records::put(db, NS, &key(car), &now)
}

/// The kinds set on these charges of `source`.
pub(crate) fn on(db: &Db, car: CarId, source: Source, charges: &[Charge]) -> Result<Vec<Set>> {
    if charges.is_empty() {
        return Ok(Vec::new());
    }
    Ok(all(db, car)?.into_iter().filter(|s| s.source == source && charges.iter().any(|c| s.shared(c) > 0)).collect())
}

pub(crate) fn take(db: &Db, car: CarId, sets: &[Set]) -> Result<()> {
    change(db, car, |v| v.retain(|s| !sets.contains(s)))
}

/// Puts the kinds of charges whose data was dated again at their new times, in one write: the same again when done twice.
pub(crate) fn redate(db: &Db, car: CarId, sets: &[Set], f: impl Fn(u64) -> u64) -> Result<()> {
    if sets.is_empty() {
        return Ok(());
    }
    change(db, car, |v| dated(v, sets, f))
}

fn dated(v: &mut Vec<Set>, sets: &[Set], f: impl Fn(u64) -> u64) {
    v.retain(|s| !sets.contains(s));
    for s in sets {
        let start_ms = f(s.start_ms);
        let new = Set { start_ms, end_ms: f(s.end_ms).max(start_ms + 1), ..s.clone() };
        if !v.contains(&new) {
            v.push(new);
        }
    }
}

pub(crate) fn add(db: &Db, car: CarId, sets: &[Set]) -> Result<()> {
    change(db, car, |v| {
        for s in sets {
            if !v.contains(s) {
                v.push(s.clone());
            }
        }
    })
}

/// Puts a kind (or none) at the time of `ch`; the parts of older ones outside its time stay (another charge's, where one
/// was split).
fn put_at(v: &mut Vec<Set>, ch: &Charge, kind: Option<&str>) {
    let (a, z) = (ch.start_ms, ch.end_ms.max(ch.start_ms + 1));
    let mut out = Vec::new();
    for s in v.drain(..) {
        if s.shared(ch) == 0 {
            out.push(s);
            continue;
        }
        if s.start_ms < a {
            out.push(Set { end_ms: a, ..s.clone() });
        }
        if s.end_ms > z {
            out.push(Set { start_ms: z, ..s });
        }
    }
    out.extend(kind.map(|k| Set::of(ch, k)));
    *v = out;
}

/// Sets the kind of charger of a charge (`None`: told by itself again).
pub fn set(e: &Engine, car: CarId, charge: u64, kind: Option<&str>) -> std::result::Result<(), QueryError> {
    let db = e.db();
    let ch: Charge = db.get(car, charge)?.ok_or(QueryError::NotFound("no_such_charge"))?;
    if kind.is_some_and(|k| !KINDS.contains(&k)) {
        return Err(QueryError::invalid("type", "Not a kind of charger."));
    }
    change(db, car, |v| put_at(v, &ch, kind))?;
    e.emit(crate::Event::Rows {
        car,
        kinds: vec!["charges"],
        from_ms: ch.start_ms,
        to_ms: ch.end_ms.max(ch.start_ms + 1),
    });
    Ok(())
}

/// The kind of charger as far as it can be told: a Supercharger by its invoice or its name (never an AC charge by the
/// name alone), else by the kind of saved place (`home`, `work`, `service`) or a name that says service center; else
/// `other`.
pub(crate) fn told(invoiced: bool, ac: bool, place_kind: Option<&str>, names: [Option<&str>; 2]) -> &'static str {
    let says = |w: &str| names.iter().flatten().any(|n| n.to_lowercase().contains(w));
    match place_kind {
        _ if invoiced => "supercharger",
        Some("home") => "home",
        Some("work") => "work",
        Some("service") => "service_center",
        _ if !ac && says("supercharger") => "supercharger",
        _ if says("service center") || says("service centre") || says("tesla service") => "service_center",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn charge(start_ms: u64, end_ms: u64, source: Source) -> Charge {
        let row = serde_json::json!({ "id": 1, "car": 1, "start_ms": start_ms, "end_ms": end_ms, "source": source, "rules_version": 1 });
        serde_json::from_value(row).unwrap()
    }

    #[test]
    fn a_kind_stays_on_both_parts_of_a_split_charge_and_one_part_changes_alone() {
        let whole = charge(1_000, 9_000, Source::Live);
        let (first, second) = (charge(1_000, 4_000, Source::Live), charge(5_000, 9_000, Source::Live));
        let mut v = Vec::new();
        put_at(&mut v, &whole, Some("destination"));
        let of = |v: &Vec<Set>, c: &Charge| Sets(v.clone()).of(c);
        assert_eq!((of(&v, &first), of(&v, &second)), (Some("destination"), Some("destination")));
        put_at(&mut v, &first, Some("other"));
        assert_eq!((of(&v, &first), of(&v, &second)), (Some("other"), Some("destination")));
        put_at(&mut v, &first, None);
        assert_eq!((of(&v, &first), of(&v, &second)), (None, Some("destination")));
    }

    #[test]
    fn kinds_dated_again_move_once_also_when_done_twice() {
        let (a, b) = (charge(1_000, 2_000, Source::Live), charge(3_000, 4_000, Source::Live));
        let kept = vec![Set::of(&a, "work"), Set::of(&b, "other")];
        let mut v = kept.clone();
        for _ in 0..2 {
            // (the first lands where the second was)
            dated(&mut v, &kept, |t| t + 2_000);
            assert_eq!(
                v.iter().map(|s| (s.start_ms, s.kind.as_str())).collect::<Vec<_>>(),
                [(3_000, "work"), (5_000, "other")]
            );
        }
    }

    #[test]
    fn a_kind_set_on_a_charge_of_the_same_family_goes_first() {
        let (own, import) = (charge(1_000, 9_000, Source::Live), charge(1_000, 9_000, Source::Teslafi));
        let v = vec![Set::of(&own, "work"), Set::of(&import, "other")];
        assert_eq!(Sets(v.clone()).of(&own), Some("work"));
        assert_eq!(Sets(v).of(&import), Some("other"));
    }

    #[test]
    fn the_kind_of_charger_is_told_from_the_invoice_the_place_and_the_name() {
        let none = [None, None];
        let at = |n: &'static str| [None, Some(n)];
        assert_eq!(told(true, false, Some("work"), none), "supercharger", "an invoice says it for sure");
        assert_eq!(told(false, false, None, at("Tesla Supercharger, Testville")), "supercharger");
        assert_eq!(told(false, true, None, at("Tesla Supercharger, Testville")), "other", "AC beside one");
        assert_eq!(told(false, true, Some("home"), none), "home");
        assert_eq!(told(false, false, Some("work"), none), "work");
        assert_eq!(told(false, false, Some("service"), none), "service_center");
        assert_eq!(told(false, false, None, at("Tesla Service Center, Testville")), "service_center");
        assert_eq!(told(false, false, Some("charger"), at("Testville, XA, US")), "other");
        for k in ["supercharger", "service_center", "home", "work", "other"] {
            assert!(KINDS.contains(&k));
        }
    }
}
