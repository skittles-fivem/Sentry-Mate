//! The last few rebuilds the server ran, with what started them and how long they took (Data health shows them):
//! full rebuilds, a car's history made again, its positions read again, its inputs joined again. Kept in the engine's
//! record (`engine` / `rebuild-history`), newest first: the newest [`KEPT`] of each car (and of no car), so another
//! car's rebuilds never push a car's out of it.

use crate::full::CarPart;
use crate::versions::Cause;
use crate::{Engine, Result, lock, records};
use model::CarId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const KEY: &str = "rebuild-history";
/// Runs kept of each car.
pub const KEPT: usize = 10;

/// One rebuild that ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// `full` (everything made again beside the history), `car` (a car's history made again from its logs, or a
    /// period of it), `positions` (only the logs whose positions change read again), `inputs` (the car's inputs
    /// joined again, nothing decoded again).
    pub kind: String,
    pub cars: Vec<CarId>,
    /// Every car.
    pub all: bool,
    pub causes: Vec<Cause>,
    /// `done`, `failed`, `cancelled`.
    pub state: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    /// Logs decoded again.
    pub logs: u64,
    /// A full rebuild's cars, each as it was taken in and ended ([`crate::full::FullRecord::parts`]): what an
    /// account that does not see every car is shown of it ([`crate::full_view::entries_seen`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<CarPart>,
}

impl Run {
    pub fn took_ms(&self) -> u64 {
        self.finished_ms.saturating_sub(self.started_ms)
    }
}

/// The runs kept of `v` (newest first): each that is among the newest [`KEPT`] of one of its cars, or of the runs of
/// no car.
fn kept(mut v: Vec<Run>) -> Vec<Run> {
    let mut per: HashMap<CarId, usize> = HashMap::new();
    let mut none = 0usize;
    v.retain(|x| {
        if x.cars.is_empty() {
            none += 1;
            return none <= KEPT;
        }
        let mut keep = false;
        for c in &x.cars {
            let n = per.entry(*c).or_default();
            *n += 1;
            keep |= *n <= KEPT;
        }
        keep
    });
    v
}

/// Takes the removed `car` out of the rebuilds' history: a rebuild of it alone goes. No engine runs.
pub(crate) fn forget_car(db: &db::Db, car: CarId) -> Result<()> {
    let Some(mut v) = records::get::<Vec<Run>>(db, records::NS, KEY)? else { return Ok(()) };
    if !v.iter().any(|r| r.cars.contains(&car) || r.parts.iter().any(|p| p.car == car)) {
        return Ok(());
    }
    v.retain_mut(|r| {
        let had = r.cars.contains(&car);
        r.cars.retain(|c| *c != car);
        r.parts.retain(|p| p.car != car);
        !(had && r.cars.is_empty())
    });
    records::put(db, records::NS, KEY, &v)
}

impl Engine {
    /// The last rebuilds, newest first.
    pub fn rebuild_history(&self) -> Result<Vec<Run>> {
        Ok(records::get::<Vec<Run>>(&self.inner.db, records::NS, KEY)?.unwrap_or_default())
    }

    /// Notes a rebuild that ended. Called before the rebuild is told as ended (its record, its job's status), so
    /// that an end seen is an end in the history.
    pub(crate) fn note_rebuild(&self, run: Run) {
        let _one = lock(&self.inner.history);
        let mut v = self.rebuild_history().unwrap_or_default();
        // (a full rebuild's end is noted before its record says it ended: one cut off between the two ends again
        // when the server starts, and is still one run)
        v.retain(|x| {
            !(run.kind == "full" && x.kind == run.kind && x.started_ms == run.started_ms && x.cars == run.cars)
        });
        v.insert(0, run);
        let v = kept(v);
        if let Err(e) = records::put(&self.inner.db, records::NS, KEY, &v) {
            tracing::warn!("the rebuilds' history: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(cars: &[CarId], at: u64) -> Run {
        Run {
            kind: "car".into(),
            cars: cars.to_vec(),
            all: false,
            causes: Vec::new(),
            state: "done".into(),
            started_ms: at,
            finished_ms: at,
            logs: 0,
            parts: Vec::new(),
        }
    }

    /// Another car's rebuilds never push a car's out: each car keeps its newest [`KEPT`].
    #[test]
    fn each_car_keeps_its_newest_runs_whatever_other_cars_ran() {
        let mut v: Vec<Run> = (0..30).map(|i| run(&[2], 100 - i)).collect();
        v.insert(5, run(&[1], 1000));
        v.push(run(&[1], 1));
        let k = kept(v);
        assert_eq!(k.iter().filter(|x| x.cars == [1]).count(), 2);
        assert_eq!(k.iter().filter(|x| x.cars == [2]).count(), KEPT);
        let mixed: Vec<Run> = (0..12).map(|i| run(&[1, 2], 50 - i)).chain([run(&[1], 0)]).collect();
        assert_eq!(kept(mixed).len(), KEPT, "the newest ten of car 1 are of both");
    }
}
