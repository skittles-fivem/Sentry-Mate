//! `/cars/{car}/thermal`: the newest readings of the car's thermal system, from its logs and, while its Overview shows
//! its live stream, from that. Apart from the Now: a page reads them about once a second, and their changes are no
//! change of the Now's for every open Overview.

use super::{QResult, car_of, r};
use crate::{Engine, records};
use model::CarId;
use serde::Serialize;
use std::collections::BTreeMap;
use timeline::thermal::{THERMAL_NAMES, ThermalKind, thermal_kind};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThermalView {
    /// The car's newest CAN data (its logs', and the live stream's while it is live): what a reading's age is judged
    /// against. `None`: the car never sent any.
    pub at_ms: Option<u64>,
    pub live: ThermalLive,
    /// Every reading by name ([`THERMAL_NAMES`]): `None` when the car has not sent it, says it has none, no longer
    /// sends it on the live stream, or sent it more than [`model::CAN_READING_STALE_MS`] before `at_ms`.
    pub values: BTreeMap<&'static str, Option<ThermalValue>>,
}

/// The car's live stream, as the Now's `live` judges it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThermalLive {
    /// `live`, `stopped` (no frame in the last [`crate::Options::live_now_fresh_ms`], or no stream), or `hidden` (it
    /// sends, but the car's **Show on the Overview** switch is off: none of its values are here).
    pub state: &'static str,
    /// How long ago its newest frame arrived; `None` with no live view of the car.
    pub age_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThermalValue {
    pub value: ThermalWord,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ThermalWord {
    Number(f64),
    Flag(bool),
    Word(&'static str),
}

fn word(name: &str, v: f64) -> Option<ThermalWord> {
    Some(match thermal_kind(name) {
        // (temperatures to the tenth, as the Now gives them)
        ThermalKind::Number => ThermalWord::Number(r(Some(v), if name.ends_with("_c") { 1 } else { 2 })?),
        ThermalKind::Flag => ThermalWord::Flag(v > 0.0),
        ThermalKind::Switch(on, _) => ThermalWord::Flag(v == f64::from(on)),
        ThermalKind::Word(words) => {
            ThermalWord::Word(words.iter().find(|(w, _)| f64::from(*w) == v).map(|(_, word)| *word)?)
        }
    })
}

/// The car's thermal readings. Its reads of the store wait no longer than the Now's do.
pub fn thermal_view(e: &Engine, car: CarId) -> QResult<ThermalView> {
    crate::live::live_reads(|| view(e, car)).0
}

fn view(e: &Engine, car: CarId) -> QResult<ThermalView> {
    let c = car_of(e, car)?;
    let db = e.db();
    let stored = db.entry(car)?.and_then(|x| x.summary.now);
    let mut at_ms =
        super::now::newest_can_ms(stored.as_ref(), &records::now_at(db, car)?, &records::now_from(db, car)?);
    let mut thermal = stored.and_then(|n| n.sample.extra.thermal).map(|t| *t).unwrap_or_default();

    let shown = e.live_now_on(car);
    // (the stream of a car marked sold is no longer the car's: as with the Now, nothing is said of it)
    let view = e.live_can_thermal(car).filter(|_| !super::fleet::is_sold(e, car));
    let fresh = view.as_ref().is_some_and(|v| v.age_ms <= e.inner.opts.live_now_fresh_ms);
    let live = ThermalLive {
        state: match (fresh, shown) {
            (true, true) => "live",
            (true, false) => "hidden",
            (false, _) => "stopped",
        },
        age_ms: view.as_ref().filter(|_| fresh || shown).map(|v| v.age_ms),
    };
    if let Some(v) = view.filter(|_| fresh && shown) {
        thermal.merge(&v.thermal);
        at_ms = at_ms.max(Some(v.newest_frame_ms));
    }
    if let Some(t) = at_ms {
        thermal.age_out(t);
    }
    // (a car set to the legacy set keeps no readings its logs gave under another)
    let none = dbc::Profile::from_name(c.profile().dbc_name()) != dbc::Profile::Tesla3Y;
    let value = |name: &'static str| {
        let (v, at_ms) = thermal.get(name).filter(|_| !none)?;
        Some(ThermalValue { value: word(name, v)?, at_ms })
    };
    Ok(ThermalView { at_ms, live, values: THERMAL_NAMES.iter().map(|n| (*n, value(n))).collect() })
}
