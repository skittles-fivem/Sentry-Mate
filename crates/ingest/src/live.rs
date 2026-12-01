//! The CAN Bridge's live stream, on the upload port but with a link of its own (a car's live link, made by an admin:
//! its own token, not an upload token, so it never shares a server slot or a token with the log uploads):
//!
//! - `GET /api/can/live`: `{ car, ids, paged, maxSeconds, idleSeconds }`, the messages to stream (hex ids; `paged`:
//!   those with a multiplexer).
//! - `POST /api/can/live`: one long request whose body is candump lines (`(1700000000.123456) can0 132#A01F...`),
//!   written as the frames are seen, of those messages only. Read as they come and handed to a [`LiveSink`] (the
//!   engine's live CAN view, memory only): nothing of it is stored.
//!
//! `Authorization: Bearer <the live link's token>`, TLS 1.3 like the uploads. One stream per link: a new one ends the
//! older (`200 { "ended": "replaced" }`). A stream ends after [`MAX_STREAM`] (`"again"`: the bridge opens the next
//! at once) or when nothing came for [`IDLE`] (the bridge sends an empty line every few seconds while the car is
//! quiet). `404 not_found` on a server without live links; `401 bad_token` for a token that is no live link's;
//! `409 no_car` while its car is gone or sold.

use crate::api::{Conn, Uploads};
use crate::error::ApiError;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;

/// Why a live link's token opens nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// No live link has this token.
    BadToken,
    /// Its car is gone or sold.
    NoCar,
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

/// Where the live view reads a CAN Bridge's frames, and whose live links open it.
pub trait LiveSink: Send + Sync {
    /// The live link of `token`. May read files and the db (called off the async threads).
    fn open(&self, token: &str) -> Result<Opened, Refused>;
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

/// The live sink's open of a token, off the async threads.
async fn open_token(sink: &Arc<dyn LiveSink>, token: &str) -> Result<Opened, Refused> {
    let (s, t) = (sink.clone(), token.to_string());
    tokio::task::spawn_blocking(move || s.open(&t)).await.unwrap_or(Err(Refused::NoCar))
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
    let bad = || ApiError::new(401, "bad_token", "No token, or not a live link's: make a new live link.");
    let Some(token) = token else {
        up.live_bad_token(conn.ip)?;
        return Err(bad());
    };
    match open_token(&sink, &token).await {
        Ok(o) => {
            up.live_request(&o.id)?;
            if let Some(crate::api::TokenShown(shown)) = shown {
                shown();
            }
            Ok((sink, token, o))
        }
        Err(Refused::BadToken) => {
            up.live_bad_token(conn.ip)?;
            Err(bad())
        }
        Err(Refused::NoCar) => Err(ApiError::new(409, "no_car", "This live link's car is gone or sold.")),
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
            match open_token(&sink, &token).await {
                Ok(o) if o.id == key => {
                    sink.frames(&key, &frames);
                }
                // (the link was made again or turned off meanwhile)
                Ok(_) | Err(Refused::BadToken) => break "bad_token",
                Err(Refused::NoCar) => break "no_car",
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
