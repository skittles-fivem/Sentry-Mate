//! Car control (docs/car-control.md): Sentry Mate sends signed commands to a Sentry USB (the Pi in the car) over the
//! built-in MQTT broker. Off, and nothing of it stored, until an admin pairs a car's Pi.
//!
//! - [`keys`]: the command key, the cars' `seq` and the actor secret, in `<data>/.carlink/` (never carried by an
//!   export or a move).
//! - [`pairing`]: pairing a car with its Pi (B.2), unpairing, the Pi's broker password, and the check at start that
//!   this server still has the key its pairings were made with (B.4).
//! - [`perm`]: who may send which command and what is asked of them first (F), as pure functions.
//! - [`ready`]: the car charged to a % by a time and not before, with commands Sentry Mate sends itself.
//! - [`sched`]: the car's and the Pi's own schedules, mirrored from the Pi's signed list, and the edits of them (S).
//! - [`settings`]: the switches, the cars' groups, the accounts' grants and steps, and the routes that change them (G).
//! - [`service`]: sending a command and everything that comes back; start there for a part that sends or listens. Its
//!   parts: `issue` (the checks before one is sent), `ingest` (what the Pi sends), [`confirm`] (whether it had its
//!   effect), [`limits`], [`store`] (what is kept), `words` (a command in plain words) and [`routes`].

pub mod confirm;
mod ingest;
mod issue;
pub mod keys;
pub mod limits;
pub mod pairing;
pub mod perm;
pub mod ready;
pub mod routes;
pub mod sched;
pub mod service;
pub mod settings;
pub mod store;
mod words;

use crate::AppState;
use axum::Router;

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(pairing::routes())
        .merge(settings::routes())
        .merge(routes::routes())
        .merge(ready::routes())
        .merge(sched::routes())
}
