//! Car control (docs/car-control.md): Sentry Mate sends signed commands to a Sentry USB (the Pi in the car) over the
//! built-in MQTT broker. Off, and nothing of it stored, until an admin pairs a car's Pi.
//!
//! - [`keys`]: the command key, the cars' `seq` and the actor secret, in `<data>/.carlink/` (never carried by an
//!   export or a move).
//! - [`pairing`]: pairing a car with its Pi (B.2), unpairing, the Pi's broker password, and the check at start that
//!   this server still has the key its pairings were made with (B.4).

pub mod keys;
pub mod pairing;

use crate::AppState;
use axum::Router;

pub fn routes() -> Router<AppState> {
    Router::new().merge(pairing::routes())
}
