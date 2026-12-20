//! The car-control wire contract between Sentry Mate (SM) and Sentry USB (the Pi in the car), per
//! `docs/car-control.md` v1.3 (J.1).
//!
//! - [`envelope`]: the signed envelope (D.1): Ed25519 over `"sentrymate-cmd/v1/" ‖ t ‖ 0x00 ‖ payload`, checked
//!   with `ed25519_dalek::VerifyingKey::verify_strict`; size caps; the order of the drop checks.
//! - [`json`]: the strict payload reader (D.1): duplicate keys, non-integer numbers, BOMs and lone surrogates
//!   refused.
//! - [`enc`], [`keys`]: the canonical encodings and hashes of B.1 / B.1a (base64url, hex, ULIDs, car slugs, item
//!   ids, `kid`, fingerprint, `vin_h`, `actor`, `idem`).
//! - [`msg`], [`sched`], [`log`]: the payloads of D.2 to D.9 and S.2, their schema checks, the S.4 mirror rules
//!   and the D.8 hash chain.
//! - [`registry`]: the E.3 verb table as data, with `tier()`, `group()`, `wake()` and the args validator.
//! - [`park`]: the E.2 Park gate. [`carcode`]: car codes (B.5). [`checks`]: the Pi's I.3 check order.
//! - [`pilogs`]: the uploads of the Sentry USB's logs (`docs/sentry-usb-logs.md`), which the pairing's keys sign too.
//!
//! The test vectors in `vectors/` are normative for both sides (see `vectors/README.md`); `cargo test -p carlink`
//! checks this crate against them, and `cargo test -p carlink -- --ignored regenerate` writes them again.

pub mod carcode;
pub mod checks;
pub mod enc;
pub mod envelope;
pub mod json;
pub mod keys;
pub mod log;
pub mod msg;
pub mod park;
pub mod pilogs;
pub mod registry;
pub mod sched;

/// The contract version these rules implement (`docs/car-control.md`).
pub const CONTRACT: &str = "v1.3 2026-12-11";
