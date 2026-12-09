//! Which API inputs (the Tesla API, TeslaFi, local TeslaMate) are set up for each car now: the Overview's Live inputs
//! ([`crate::query::now::NowView::inputs`]) lists an API input only while it is, so a connection removed or paused
//! (or a vehicle of it unmatched) drops out of it at once, while the car's history keeps all it ever sent. An input set
//! up whose car sleeps stays listed with its old time: being set up, not being recent, is what counts.
//!
//! The engine does not keep the integrations' settings itself: the web side gives it a reader of them
//! ([`Engine::set_inputs_set_up`]), asked each time a Now is made (it answers from memory until a setting is written
//! again), and says when they changed ([`Engine::inputs_set_up_changed`]), which sends the Now of every car whose
//! Live inputs change. The engine also asks the reader itself every [`WATCH_MS`], so a change the integrations make
//! on their own (a poller matching a vehicle to a car, or one merged away) is sent too. A Now made before a change and
//! sent after its resend is made and sent again ([`Engine::set_up_resend`]), so the newest Now sent never
//! lists an input removed. An engine never given a reader (a tool, a test) lists every API input with data, as before.

use crate::{Engine, lock};
use model::{CarId, Input, Inputs};
use std::collections::HashMap;
use std::sync::Arc;

/// The API inputs set up for each car now (a car missing: none), or `None` when not known (the web side's integrations
/// are gone, as in a stop): every API input with data is listed then. Cheap: asked for every Now made.
pub type InputsSetUp = Arc<dyn Fn() -> Option<Arc<HashMap<CarId, Inputs>>> + Send + Sync>;

/// How often the engine asks the reader whether the integrations changed on their own, ms.
pub const WATCH_MS: u64 = 2_000;

/// The reader, what it said when the engine was last told of a change, and how many changes were told.
#[derive(Default)]
pub(crate) struct SetUp {
    of: Option<InputsSetUp>,
    told: Option<Arc<HashMap<CarId, Inputs>>>,
    /// Counts the readers given and the changes told ([`crate::query::now::NowView`]'s `set_up_epoch`).
    epoch: u64,
    /// Whether the watch of the reader runs.
    watching: bool,
}

impl Engine {
    /// Gives the engine the reader of which API inputs are set up for each car ([`InputsSetUp`]; the web side's, over
    /// its integrations). One given later replaces it (a web side started again). The Nows already sent that list an
    /// input no longer set up are sent again.
    pub fn set_inputs_set_up(&self, of: InputsSetUp) {
        let watch = {
            let mut s = lock(&self.inner.set_up);
            s.of = Some(of);
            s.told = None;
            s.epoch += 1;
            !std::mem::replace(&mut s.watching, true)
        };
        if watch {
            self.watch_inputs_set_up();
        }
        self.inputs_set_up_changed();
    }

    /// The integrations' settings changed (an account or a local TeslaMate added, removed, paused, resumed, its cars
    /// matched): each car's Now sent whose Live inputs list an input no longer set up, or whose inputs set up changed
    /// since the last change told, is sent again. Cheap when nothing changed (the watch calls it every [`WATCH_MS`]).
    pub fn inputs_set_up_changed(&self) {
        let of = {
            let s = lock(&self.inner.set_up);
            let Some(of) = s.of.clone() else { return };
            of
        };
        let Some(after) = of() else { return };
        let before = {
            let mut s = lock(&self.inner.set_up);
            let before = s.told.replace(after.clone());
            let same = before.as_ref().is_some_and(|b| Arc::ptr_eq(b, &after) || **b == *after);
            if same {
                return;
            }
            // (counted before the Nows are sent again: one made with the word before, sent after them, is behind)
            s.epoch += 1;
            before
        };
        if self.is_stopping() {
            return;
        }
        for (car, _, n) in self.latest_nows().0 {
            let now = after.get(&car).copied().unwrap_or(Inputs::NONE);
            let stale = n
                .inputs
                .iter()
                .filter_map(|i| Input::from_word(i.input.kind))
                .any(|i| i != Input::Smo && !now.contains(i));
            let moved = before.as_ref().is_some_and(|b| b.get(&car).copied().unwrap_or(Inputs::NONE) != now);
            if stale || moved {
                self.send_now_kept(car);
            }
        }
    }

    /// The API inputs set up for `car` now, or `None` when not known (no reader given, or it could not say): every
    /// API input with data counts then.
    pub fn api_inputs_set_up(&self, car: CarId) -> Option<Inputs> {
        self.api_inputs_set_up_at(car).1
    }

    /// [`Engine::api_inputs_set_up`], with the count of changes told it was read at (read first).
    pub(crate) fn api_inputs_set_up_at(&self, car: CarId) -> (u64, Option<Inputs>) {
        let (epoch, of) = {
            let s = lock(&self.inner.set_up);
            (s.epoch, s.of.clone())
        };
        let set_up = of.and_then(|of| of()).map(|m| m.get(&car).copied().unwrap_or(Inputs::NONE));
        (epoch, set_up)
    }

    /// Whether a Now made at `epoch` (its `set_up_epoch`) was made before a change of the integrations told since.
    pub(crate) fn set_up_behind(&self, epoch: u64) -> bool {
        lock(&self.inner.set_up).epoch != epoch
    }

    /// A Now of `car` made before a change of the integrations was sent after the change's resend (it was being made
    /// as the change was told): it is made and sent again, on a thread of its own (never within the send that found
    /// it), so the newest Now sent lists the inputs set up now.
    pub(crate) fn set_up_resend(&self, car: CarId) {
        let e = self.clone();
        let _ = std::thread::Builder::new().name("now-set-up".into()).spawn(move || {
            if !e.is_stopping() {
                e.send_now_kept(car);
            }
        });
    }

    /// Asks the reader every [`WATCH_MS`] whether the integrations changed (a match a poller made itself), until the
    /// engine stops or is dropped.
    fn watch_inputs_set_up(&self) {
        let weak = Arc::downgrade(&self.inner);
        let _ = std::thread::Builder::new().name("inputs-set-up".into()).spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(WATCH_MS));
                let Some(inner) = weak.upgrade() else { return };
                let e = Engine { inner, view_zone: None };
                if e.is_stopping() {
                    return;
                }
                e.inputs_set_up_changed();
            }
        });
    }
}
