//! `/cars/{car}/thermal`: the newest readings of the car's thermal system, from its logs and, while its Overview shows
//! its live stream, from that. Apart from the Now: their changes go only to the pages that show them (the web
//! server's `thermal_feed`), and are no change of the Now's for every open Overview.

use super::{QResult, car_of, r};
use crate::{Engine, records};
use model::CarId;
use serde::Serialize;
use std::collections::BTreeMap;
use timeline::thermal::{THERMAL_NAMES, ThermalKind, thermal_kind};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThermalView {
    /// The car's newest CAN data (its logs', and the live stream's where that is shown): what a reading's age is judged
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
    /// While it is `live`: the readings the car has sent before and now does not, because it put their computer's bus
    /// to sleep (`autopilot_c`). One a car never sent is not here.
    pub asleep: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThermalValue {
    pub value: ThermalWord,
    /// When the car sent it.
    pub at_ms: u64,
    /// The live stream gave it and it still holds; else it is an uploaded log's, or the stream's last word from before
    /// it stopped.
    pub live: bool,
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

/// A car's thermal readings as its logs left them: the part of [`ThermalView`] that is read from the db. A reader of
/// the live stream keeps it a moment and works out only [`ThermalStored::view`] again.
#[derive(Debug, Clone, Default)]
pub struct ThermalStored {
    at_ms: Option<u64>,
    thermal: model::Thermal,
    sold: bool,
    /// The car is set to the legacy set: it has none, whatever its logs gave under another.
    none: bool,
}

/// The car's stored thermal readings. Its reads of the store wait no longer than the Now's do.
pub fn thermal_stored(e: &Engine, car: CarId) -> QResult<ThermalStored> {
    crate::live::live_reads(|| {
        let c = car_of(e, car)?;
        let db = e.db();
        let stored = db.entry(car)?.and_then(super::possible::now_of);
        Ok(ThermalStored {
            at_ms: super::now::newest_can_ms(stored.as_ref(), &records::now_at(db, car)?, &records::now_from(db, car)?),
            thermal: stored.and_then(|n| n.sample.extra.thermal).map(|t| *t).unwrap_or_default(),
            sold: super::fleet::is_sold(e, car),
            none: dbc::Profile::from_name(c.profile().dbc_name()) != dbc::Profile::Tesla3Y,
        })
    })
    .0
}

/// The car's thermal readings.
pub fn thermal_view(e: &Engine, car: CarId) -> QResult<ThermalView> {
    Ok(thermal_stored(e, car)?.view(e, car))
}

impl ThermalStored {
    /// These with the car's live stream over them. Memory only.
    pub fn view(&self, e: &Engine, car: CarId) -> ThermalView {
        let shown = e.live_now_on(car);
        // (the stream of a car marked sold is no longer the car's: as with the Now, nothing is said of it)
        let view = e.live_can_thermal(car).filter(|_| !self.sold);
        let fresh = view.as_ref().is_some_and(|v| v.age_ms <= e.inner.opts.live_now_fresh_ms);
        let mut live = ThermalLive {
            state: match (fresh, shown) {
                (true, true) => "live",
                (true, false) => "hidden",
                (false, _) => "stopped",
            },
            age_ms: view.as_ref().filter(|_| fresh || shown).map(|v| v.age_ms),
            asleep: Vec::new(),
        };
        // (stopped, its last word stays while no log has a newer one: an older log would be a step back. Ten minutes
        // without a frame and the live view is let go, crate::live_can::IDLE_MS: then the logs' are the newest known)
        let stream = view.filter(|_| shown);
        let mut thermal = self.thermal.clone();
        let mut at_ms = self.at_ms;
        if let Some(v) = &stream {
            thermal.merge(&v.thermal);
            at_ms = at_ms.max(Some(v.newest_frame_ms));
        }
        if let Some(t) = at_ms {
            thermal.age_out(t);
        }
        let value = |name: &'static str| {
            let (v, at_ms) = thermal.get(name).filter(|_| !self.none)?;
            let live = fresh && stream.as_ref().is_some_and(|s| s.thermal.get(name) == Some((v, at_ms)));
            Some(ThermalValue { value: word(name, v)?, at_ms, live })
        };
        let values: BTreeMap<_, _> = THERMAL_NAMES.iter().map(|n| (*n, value(n))).collect();
        if let Some(s) = stream.as_ref().filter(|_| fresh && !self.none) {
            let held = |name: &str| values.get(name).is_some_and(|v| v.as_ref().is_some_and(|v| v.live));
            let known = |name: &str| self.thermal.word(name).is_some();
            live.asleep = s.quiet.iter().filter(|(n, had)| !held(n) && (*had || known(n))).map(|(n, _)| *n).collect();
        }
        ThermalView { at_ms, live, values }
    }
}
