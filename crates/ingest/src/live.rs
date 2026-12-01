//! The CAN Bridge's live stream, on the upload port:
//!
//! - `GET /api/can/live`: `{ car, ids, paged, maxSeconds, idleSeconds }`, the messages to stream (hex ids; `paged`:
//!   those with a multiplexer).
//! - `POST /api/can/live`: one long request whose body is candump lines (`(1700000000.123456) can0 132#A01F...`),
//!   written as the frames are seen, of those messages only. Read as they come and handed to a [`LiveSink`] (the
//!   engine's live CAN view, memory only): nothing of it is stored.
//!
//! `Authorization: Bearer <token>`, TLS 1.3 like the uploads: the car's upload token (its car's live stream, while an
//! admin has it on), or a car's live link's own token (older CAN Bridge apps). One stream per link, and one per car
//! for its upload tokens: a new one ends the older (`200 { "ended": "replaced" }`). A stream ends after
//! [`MAX_STREAM`] (`"again"`: the bridge opens the next at once) or when nothing came for [`IDLE`] (the bridge sends an
//! empty line every few seconds while the car is quiet), and at its next frames once its link is made again or
//! turned off (`"bad_token"`) or its car's live stream is turned off (`"live_off"`). `404 not_found` on a server
//! without live streams; `401 bad_token` for a token that is neither an upload token in use nor a live link's;
//! `404 live_off` for an upload token while its car's live stream is off; `409 no_car` while its car is gone or sold
//! (or an upload token has no car yet).

use crate::api::{Conn, Uploads};
use crate::error::ApiError;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;

/// Why a token opens nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// No live link has this token.
    BadToken,
    /// Its car is gone or sold (an upload token: or it has no car yet).
    NoCar,
    /// An upload token whose car's live stream is off.
    Off,
}

/// A live link opened by its token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The link (one stream at a time per link), and its car as the bridge is told it (`c1`).
    pub id: String,
    pub car: String,
    /// The messages its live view reads: `(id, has pages)`.
    pub ids: Vec<(u32, bool)>,
}

/// Where the live view reads a CAN Bridge's frames, and whose live links and upload tokens open it.
pub trait LiveSink: Send + Sync {
    /// The live link of `token`. May read files and the db (called off the async threads).
    fn open(&self, token: &str) -> Result<Opened, Refused>;
    /// The live stream of an upload token's car (`Refused::Off` while that car's live stream is off). May read files
    /// and the db (called off the async threads).
    fn open_upload(&self, token: &crate::tokens::Token) -> Result<Opened, Refused>;
    /// Frames of an opened link (its `id`): quick, memory only. `false`: open it again.
    fn frames(&self, id: &str, frames: &[logfmt::Frame]) -> bool;
}

/// The path of the live stream.
pub const PATH: &str = "/api/can/live";
/// A stream is ended after this (the bridge opens the next at once).
pub const MAX_STREAM: Duration = Duration::from_secs(300);
/// A stream with nothing for this long is ended.
pub const IDLE: Duration = Duration::from_secs(30);
/// A line longer than this is not a frame (dropped whole).
const MAX_LINE: usize = 256;

/// `GET /api/can/live`'s answer: which messages to stream (`ids`, hex), those with pages also in `paged`.
pub fn what_entry(o: &Opened) -> serde_json::Value {
    let hex = |id: &u32| format!("{id:03X}");
    let ids = &o.ids;
    serde_json::json!({
        "ok": true,
        "car": o.car,
        "path": PATH,
        "ids": ids.iter().map(|(id, _)| hex(id)).collect::<Vec<_>>(),
        "paged": ids.iter().filter(|(_, p)| *p).map(|(id, _)| hex(id)).collect::<Vec<_>>(),
        "maxSeconds": MAX_STREAM.as_secs(),
        "idleSeconds": IDLE.as_secs(),
    })
}

fn token_of(h: &HeaderMap) -> Option<String> {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|t| !t.is_empty() && t.len() < 200)
        .map(str::to_string)
}

/// The live sink's open of a token, off the async threads: a live link's, else an upload token's (its car's live
/// stream). With what the request counts against: the link's stream, or the upload token (none for a wrong token).
async fn open_token(up: &Uploads, sink: &Arc<dyn LiveSink>, token: &str) -> (Result<Opened, Refused>, Option<String>) {
    let (s, t) = (sink.clone(), token.to_string());
    match tokio::task::spawn_blocking(move || s.open(&t)).await.unwrap_or(Err(Refused::NoCar)) {
        Err(Refused::BadToken) => {}
        r => {
            let key = r.as_ref().ok().map(|o| o.id.clone());
            return (r, key);
        }
    }
    let Some(t) = up.tokens.find(token).await else {
        return (Err(Refused::BadToken), None);
    };
    let key = format!("upload:{}", t.id);
    let s = sink.clone();
    (tokio::task::spawn_blocking(move || s.open_upload(&t)).await.unwrap_or(Err(Refused::NoCar)), Some(key))
}

fn live_off() -> ApiError {
    ApiError::new(
        404,
        "live_off",
        "This car's live stream is off: an admin turns it on in Settings, Integrations, Live feed.",
    )
}

/// The request's live link (TLS, the server takes live streams, the token right and within its requests).
/// What is read of the request before any wait (a request is not shared between threads).
type Asked = (Conn, Option<String>, Option<crate::api::TokenShown>);

fn asked(req: &Request) -> Result<Asked, ApiError> {
    let conn = crate::api::conn_of(req.extensions().get::<Conn>())?;
    Ok((conn, token_of(req.headers()), req.extensions().get::<crate::api::TokenShown>().cloned()))
}

async fn admit_with(
    up: &Uploads,
    conn: Conn,
    token: Option<String>,
    shown: Option<crate::api::TokenShown>,
) -> Result<(Arc<dyn LiveSink>, String, Opened), ApiError> {
    let Some(sink) = up.live_sink() else {
        return Err(ApiError::new(404, "not_found", "Nothing here."));
    };
    let bad = || ApiError::new(401, "bad_token", "No token, or not an upload token in use nor a live link's.");
    let Some(token) = token else {
        up.live_bad_token(conn.ip)?;
        return Err(bad());
    };
    let (opened, counts) = open_token(up, &sink, &token).await;
    if let Some(key) = counts {
        up.live_request(&key)?;
    }
    match opened {
        Ok(o) => {
            if let Some(crate::api::TokenShown(shown)) = shown {
                shown();
            }
            Ok((sink, token, o))
        }
        Err(Refused::BadToken) => {
            up.live_bad_token(conn.ip)?;
            Err(bad())
        }
        Err(Refused::NoCar) => {
            Err(ApiError::new(409, "no_car", "This token's car is gone or sold, or it has none yet."))
        }
        Err(Refused::Off) => Err(live_off()),
    }
}

/// `GET /api/can/live`: which messages to stream.
pub(crate) async fn what(State(up): State<Arc<Uploads>>, req: Request) -> Result<Json<serde_json::Value>, ApiError> {
    let (conn, token, shown) = asked(&req)?;
    let (_, _, o) = admit_with(&up, conn, token, shown).await?;
    Ok(Json(what_entry(&o)))
}

/// Splits bytes into lines, keeping a partial last line for the next piece.
#[derive(Default)]
pub(crate) struct Lines {
    buf: Vec<u8>,
    /// The line being read is too long: dropped up to its end.
    skipping: bool,
}

impl Lines {
    /// The frames of the whole lines in `piece` (and what was kept before it).
    pub(crate) fn frames(&mut self, piece: &[u8], out: &mut Vec<logfmt::Frame>) {
        for &b in piece {
            if b == b'\n' {
                if !self.skipping
                    && let logfmt::Line::Frame(f) = logfmt::Line::parse(self.buf.trim_ascii_end())
                {
                    out.push(f);
                }
                self.buf.clear();
                self.skipping = false;
            } else if !self.skipping {
                if self.buf.len() >= MAX_LINE {
                    self.buf.clear();
                    self.skipping = true;
                } else {
                    self.buf.push(b);
                }
            }
        }
    }
}

pub(crate) async fn stream(State(up): State<Arc<Uploads>>, req: Request) -> Result<Json<serde_json::Value>, ApiError> {
    let (conn, token, shown) = asked(&req)?;
    let (sink, token, opened) = admit_with(&up, conn, token, shown).await?;
    let key = opened.id;
    let generation = up.live_begin(&key);
    let until = tokio::time::Instant::now() + MAX_STREAM;
    let mut body = req.into_body();
    let mut lines = Lines::default();
    let mut frames = Vec::new();
    let mut read = 0u64;
    let ended = loop {
        if !up.live_current(&key, generation) {
            break "replaced";
        }
        let next = tokio::time::timeout_at(until.min(tokio::time::Instant::now() + IDLE), body.frame()).await;
        let piece = match next {
            Err(_) if tokio::time::Instant::now() >= until => break "again",
            Err(_) => break "idle",
            Ok(None) => break "done",
            Ok(Some(Err(_))) => break "cut",
            Ok(Some(Ok(f))) => match f.into_data() {
                Ok(d) => d,
                Err(_) => continue,
            },
        };
        frames.clear();
        lines.frames(&piece, &mut frames);
        if frames.is_empty() {
            continue;
        }
        read += frames.len() as u64;
        if !sink.frames(&key, &frames) {
            match open_token(&up, &sink, &token).await.0 {
                Ok(o) if o.id == key => {
                    sink.frames(&key, &frames);
                }
                // (the link was made again or turned off meanwhile, or the upload token revoked)
                Ok(_) | Err(Refused::BadToken) => break "bad_token",
                Err(Refused::NoCar) => break "no_car",
                // (the car's live stream was turned off)
                Err(Refused::Off) => break "live_off",
            }
        }
    };
    up.live_end(&key, generation);
    Ok(Json(serde_json::json!({ "ok": true, "ended": ended, "frames": read })))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_across_pieces_and_long_or_odd_lines_are_dropped() {
        let mut l = Lines::default();
        let mut out = Vec::new();
        l.frames(b"(1700000000.123456) can0 132#0102", &mut out);
        assert!(out.is_empty());
        l.frames(b"030405060708\n\n# hello\n", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].bus, out[0].id, out[0].len, out[0].time_us), (0, 0x132, 8, 1_700_000_000_123_456));
        let long = vec![b'a'; MAX_LINE * 3];
        l.frames(&long, &mut out);
        l.frames(b" (1700000000.000001) can1 321#00\n(1700000000.000002) can1 321#01\n", &mut out);
        assert_eq!(out.len(), 2, "the long line dropped whole, the next read");
        assert_eq!(out[1].payload(), &[1]);
    }

    #[test]
    fn the_answer_names_ids_in_hex() {
        let v = what_entry(&Opened { id: "l1".into(), car: "c1".into(), ids: vec![(0x132, false), (0x352, true)] });
        assert_eq!(v["ids"], serde_json::json!(["132", "352"]));
        assert_eq!(v["paged"], serde_json::json!(["352"]));
        assert_eq!(v["path"], PATH);
    }
}
