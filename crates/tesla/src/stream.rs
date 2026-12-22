//! Tesla's streaming websocket, opened only while a car drives: about a record a second with speed, position,
//! power, gear, battery and odometer. It does not wake the car; it ends when the car goes quiet, and polling takes
//! over. A record names none of its values, so one that is not laid out as asked for is left out whole, and several in
//! a row end the stream. Messages are capped at 16 KB; the only thing sent is the subscription (with the access token).

use crate::convert::{KM_PER_MILE, gear};
use crate::http::{Http, USER_AGENT};
use crate::secret::Secret;
use futures_util::{SinkExt, StreamExt};
use model::Sample;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// The fields asked for, in the order Tesla sends them back after the time.
pub const FIELDS: &str =
    "speed,odometer,soc,elevation,est_heading,est_lat,est_lng,power,shift_state,range,est_range,heading";

const MAX_MESSAGE: usize = 16 * 1024;

/// This many records in a row that are not laid out as asked for end the stream, for [`BAD_RECORDS`].
pub const BAD_IN_A_ROW: u32 = 5;
/// Why such a stream ended ([`StreamEvent::Ended`]): the poller goes on by polling alone for a while.
pub const BAD_RECORDS: &str = "bad_records";

/// A record less than this before the last one (ms) came late, and is passed over.
const LATE_MS: u64 = 60_000;

/// What a stream tells the poller.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// Seconds of driving (one sample per second, the last record of that second).
    Samples(Vec<Sample>),
    /// Tesla refused the token or the tag: refresh once before trying again.
    AuthFailed,
    /// The stream is over (the reason in a word).
    Ended(&'static str),
}

/// A running stream. Dropping it closes the stream.
pub struct StreamHandle {
    rx: mpsc::UnboundedReceiver<StreamEvent>,
    task: Option<JoinHandle<()>>,
    ended: bool,
    /// Events taken by [`StreamHandle::ready`] and not yet drained.
    held: VecDeque<StreamEvent>,
}

/// What came in since the last look.
#[derive(Debug, Default, PartialEq)]
pub struct Drained {
    pub samples: Vec<Sample>,
    pub auth_failed: bool,
    pub ended: bool,
    /// It ended because its records were not laid out as asked for ([`BAD_RECORDS`]).
    pub bad: bool,
}

impl StreamHandle {
    /// A handle over a channel (`task`: the task feeding it, stopped when the handle is dropped).
    pub fn new(rx: mpsc::UnboundedReceiver<StreamEvent>, task: Option<JoinHandle<()>>) -> StreamHandle {
        StreamHandle { rx, task, ended: false, held: VecDeque::new() }
    }

    /// Returns once something is waiting to be drained: an event, or the end of the stream. Cancel safe (nothing is
    /// lost when the wait is dropped), so a poller can sleep on it beside its timer and drain the moment a record
    /// arrives. Pending forever once the stream is known to be over.
    pub async fn ready(&mut self) {
        if !self.held.is_empty() {
            return;
        }
        if self.ended {
            std::future::pending::<()>().await;
        }
        let ev = self.rx.recv().await.unwrap_or(StreamEvent::Ended("closed"));
        self.held.push_back(ev);
    }

    pub fn drain(&mut self) -> Drained {
        let mut d = Drained { ended: self.ended, ..Drained::default() };
        loop {
            let next = match self.held.pop_front() {
                Some(e) => Ok(e),
                None => self.rx.try_recv(),
            };
            match next {
                Ok(StreamEvent::Samples(s)) => d.samples.extend(s),
                Ok(StreamEvent::AuthFailed) => d.auth_failed = true,
                Ok(StreamEvent::Ended(why)) => {
                    d.ended = true;
                    d.bad = why == BAD_RECORDS;
                    break;
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    d.ended = true;
                    break;
                }
                Err(mpsc::error::TryRecvError::Empty) => break,
            }
        }
        self.ended = d.ended;
        d
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

/// Opens streams. The real one is [`WsStreamer`]; tests use a fake.
pub trait Streamer: Send + Sync + 'static {
    /// `None`: no streaming for this account (no streaming host in its region).
    fn open(&self, tag: &str, access: &Secret) -> Option<StreamHandle>;
}

/// How long the stream waits, ms.
#[derive(Debug, Clone)]
pub struct StreamTiming {
    pub hello_ms: u64,
    /// No record for this long: the stream ends.
    pub quiet_ms: u64,
    /// Waits before subscribing again after `vehicle_disconnected`; when they are used up the stream ends.
    pub resubscribe_ms: Vec<u64>,
}

impl Default for StreamTiming {
    fn default() -> Self {
        StreamTiming { hello_ms: 10_000, quiet_ms: 60_000, resubscribe_ms: vec![1_000, 5_000, 20_000, 60_000] }
    }
}

/// Streams over Tesla's websocket.
pub struct WsStreamer {
    pub http: Arc<Http>,
    pub timing: StreamTiming,
}

impl Streamer for WsStreamer {
    fn open(&self, tag: &str, access: &Secret) -> Option<StreamHandle> {
        self.http.endpoints().stream.as_ref()?;
        let (tx, rx) = mpsc::unbounded_channel();
        let http = self.http.clone();
        let timing = self.timing.clone();
        let tag = tag.to_string();
        let access = access.clone();
        let task = tokio::spawn(async move {
            let why = run(&http, &timing, &tag, &access, &tx).await;
            tracing::debug!(reason = why, "tesla stream ended");
            let _ = tx.send(StreamEvent::Ended(why));
        });
        Some(StreamHandle::new(rx, Some(task)))
    }
}

/// What is wrong with a record: its shape alone, never a value of it (a value may tell a place).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadRecord {
    /// How many items it has after the time.
    pub items: usize,
    /// The first field whose item can't be one of it.
    pub field: &'static str,
}

/// One record (`data:update` value): the time in ms, then [`FIELDS`] in order. Empty items are `None`.
///
/// The items name no field, so a record counts only when it is laid out as asked for: as many items as [`FIELDS`],
/// each of them empty or a value that field can have. One that is not is no reading at all: a record with an item
/// too many or too few reads as values of other things (the heading as the latitude, the longitude as the range).
///
/// One without its range alone, the items after it one place on, has every value within its field: the estimated range
/// (by how the car was driven, often far off the range) stands as the range. Its heading then stands as the estimated
/// range: no range is taken from it, the rest is in its place ([`range_missing`]).
pub fn parse_record(value: &str) -> Result<Sample, BadRecord> {
    let mut it = value.split(',').map(str::trim);
    let time = it.next().unwrap_or_default();
    let items: Vec<&str> = it.collect();
    let bad = |field: &'static str| BadRecord { items: items.len(), field };
    if items.len() != FIELDS.split(',').count() {
        return Err(bad("items"));
    }
    // (ms since 1970: a smaller number is another value in the time's place)
    let t = time.parse::<u64>().ok().filter(|t| *t >= 1_000_000_000_000).ok_or_else(|| bad("time"))?;
    let num = |i: usize, field: &'static str, lo: f64, hi: f64| match items[i] {
        "" => Ok(None),
        x => match x.parse::<f64>() {
            Ok(v) if (lo..=hi).contains(&v) => Ok(Some(v)),
            _ => Err(bad(field)),
        },
    };
    let speed = num(0, "speed", 0.0, 250.0)?;
    let odometer = num(1, "odometer", 0.0, 1_000_000.0)?;
    let soc = num(2, "soc", 0.0, 100.0)?;
    let elevation_m = num(3, "elevation", -500.0, 9_000.0)?;
    let est_heading = num(4, "est_heading", 0.0, 360.0)?;
    let (lat, lon) = (num(5, "est_lat", -90.0, 90.0)?, num(6, "est_lng", -180.0, 180.0)?);
    match (lat, lon) {
        (None, None) => {}
        (Some(a), Some(o)) if timeline::real_fix(a, o) => {}
        _ => return Err(bad("position")),
    }
    let power = num(7, "power", -1_000.0, 1_500.0)?;
    let gear = match items[8] {
        // (the words for no gear known)
        "" | "SNA" | "<invalid>" => None,
        w => Some(gear(w).ok_or_else(|| bad("shift_state"))?),
    };
    let range = num(9, "range", 0.0, 1_000.0)?;
    let est_range = num(10, "est_range", 0.0, 1_000.0)?;
    let heading = num(11, "heading", 0.0, 360.0)?;
    let range = range.filter(|_| !range_missing(est_heading, est_range, heading));
    Ok(Sample {
        t_ms: t - t % 1000,
        speed_kmh: speed.map(|v| v * KM_PER_MILE),
        odometer_km: odometer.map(|v| v * KM_PER_MILE),
        soc,
        elevation_m,
        lat,
        lon,
        battery_power_kw: power,
        gear,
        range_km: range.map(|v| v * KM_PER_MILE),
        ..Sample::default()
    })
}

/// The two headings of a record are at most this far from each other (degrees).
const SAME_WAY_DEG: f64 = 45.0;

/// Whether the heading stands in the estimated range's place, and another value or none in its own: the estimated
/// range is then in the range's. (With no `est_heading` to know it by: when its own place is empty.)
fn range_missing(est_heading: Option<f64>, est_range: Option<f64>, heading: Option<f64>) -> bool {
    let is_heading = |v: Option<f64>| {
        v.filter(|v| *v <= 360.0).is_some_and(|v| {
            est_heading.is_none_or(|h| {
                let turned = (h - v).abs();
                turned.min(360.0 - turned) <= SAME_WAY_DEG
            })
        })
    };
    is_heading(est_range) && !is_heading(heading)
}

/// Joins a record into the second being collected: later values win, missing ones keep the earlier. Only records that
/// can be the car's: a refused one leaves nothing in the next.
pub(crate) fn merge(into: &mut Sample, s: Sample) {
    macro_rules! keep {
        ($($f:ident),*) => { $( if s.$f.is_some() { into.$f = s.$f; } )* };
    }
    keep!(speed_kmh, odometer_km, soc, elevation_m, lat, lon, battery_power_kw, gear, range_km);
}

async fn run(
    http: &Http,
    timing: &StreamTiming,
    tag: &str,
    access: &Secret,
    tx: &mpsc::UnboundedSender<StreamEvent>,
) -> &'static str {
    let Some(origin) = http.endpoints().stream.clone() else { return "no_stream_host" };
    let tls = match http.tls(&origin, false).await {
        Ok(t) => t,
        Err(e) => return e.code(),
    };
    let Ok(mut req) = format!("wss://{}/streaming/", origin.authority()).into_client_request() else {
        return "bad_request";
    };
    if let Ok(ua) = USER_AGENT.parse() {
        req.headers_mut().insert("user-agent", ua);
    }
    let cfg = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let mut ws = match timeout(
        Duration::from_millis(timing.hello_ms),
        tokio_tungstenite::client_async_with_config(req, tls, Some(cfg)),
    )
    .await
    {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(_)) => return "handshake",
        Err(_) => return "timeout",
    };
    let subscribe = || {
        Message::text(
            json!({"msg_type": "data:subscribe_oauth", "token": access.expose(), "value": FIELDS, "tag": tag})
                .to_string(),
        )
    };
    let mut hello = false;
    let mut retries = timing.resubscribe_ms.iter();
    // the time of the newest record: each is sent on at once, on its own (whoever drains the stream judges it, then
    // merges it into its second)
    let mut newest_ms = 0;
    // when the car was last heard from: a bad record is not hearing from it
    let mut heard = Instant::now();
    let mut bad_run = 0;
    let mut bad_said = false;
    let why = loop {
        let wait = if hello { timing.quiet_ms } else { timing.hello_ms };
        let msg = match timeout_at(heard + Duration::from_millis(wait), ws.next()).await {
            Err(_) => break if hello { "quiet" } else { "no_hello" },
            Ok(None) => break "closed",
            Ok(Some(Err(_))) => break "broken",
            Ok(Some(Ok(m))) => m,
        };
        let heard_before = std::mem::replace(&mut heard, Instant::now());
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            Message::Close(_) => break "closed",
            _ => continue,
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        match v.get("msg_type").and_then(Value::as_str).unwrap_or_default() {
            "control:hello" if !hello => {
                hello = true;
                if ws.send(subscribe()).await.is_err() {
                    break "broken";
                }
            }
            "data:update" => {
                if v.get("tag").and_then(Value::as_str).is_some_and(|t| t != tag) {
                    continue;
                }
                let s = match parse_record(v.get("value").and_then(Value::as_str).unwrap_or_default()) {
                    Ok(s) => s,
                    Err(BadRecord { items, field }) => {
                        heard = heard_before;
                        bad_run += 1;
                        if !std::mem::replace(&mut bad_said, true) {
                            tracing::warn!(
                                items,
                                field,
                                "a record of Tesla's stream is not laid out as asked for: left out (said once a stream)"
                            );
                        }
                        if bad_run >= BAD_IN_A_ROW {
                            break BAD_RECORDS;
                        }
                        continue;
                    }
                };
                bad_run = 0;
                retries = timing.resubscribe_ms.iter();
                // (a record a little late; one far before it says the time of the last was none, and is followed)
                if s.t_ms < newest_ms && newest_ms - s.t_ms < LATE_MS {
                    continue;
                }
                newest_ms = s.t_ms;
                let _ = tx.send(StreamEvent::Samples(vec![s]));
            }
            "data:error" => {
                let kind = v.get("error_type").and_then(Value::as_str).unwrap_or_default();
                if kind == "vehicle_disconnected" {
                    let Some(ms) = retries.next() else { break "disconnected" };
                    tokio::time::sleep(Duration::from_millis(*ms)).await;
                    if ws.send(subscribe()).await.is_err() {
                        break "broken";
                    }
                    heard = Instant::now();
                } else if kind == "client_error" {
                    let _ = tx.send(StreamEvent::AuthFailed);
                    break "refused";
                } else {
                    break "vehicle_error";
                }
            }
            _ => {}
        }
    };
    let _ = ws.close(None).await;
    why
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use model::Gear;

    const T: &str = "1800000000438";
    /// The items of a made-up record after its time.
    const ITEMS: [&str; 12] = ["27", "17195.7", "68", "169", "270", "12.5", "-45.25", "-50", "D", "235", "245", "271"];

    fn parse(items: &[&str]) -> Result<Sample, BadRecord> {
        parse_record(&format!("{T},{}", items.join(",")))
    }

    #[test]
    fn records() {
        let s = parse(&ITEMS).unwrap();
        assert_eq!(s.t_ms, 1_800_000_000_000);
        assert!((s.speed_kmh.unwrap() - 43.452288).abs() < 1e-6);
        assert_eq!(s.soc, Some(68.0));
        assert_eq!(s.elevation_m, Some(169.0));
        assert_eq!((s.lat, s.lon), (Some(12.5), Some(-45.25)));
        assert_eq!(s.battery_power_kw, Some(-50.0));
        assert_eq!(s.gear, Some(Gear::D));
        let empty = parse_record("1800000001000,,,,,,,,,,,,").unwrap();
        assert_eq!(empty, Sample { t_ms: 1_800_000_001_000, ..Sample::default() });
        assert!(parse_record("x,1,2").is_err());
        assert!(parse_record("").is_err());
    }

    #[test]
    fn a_record_whose_items_stand_elsewhere_is_none_at_all() {
        for gear in ["D", ""] {
            let mut items = ITEMS;
            items[8] = gear;
            assert!(parse(&items).is_ok());
            for by in 1..items.len() {
                // round the end, and with the places left empty instead
                let mut round = items;
                round.rotate_right(by);
                assert!(parse(&round).is_err(), "{by} on, gear {gear:?}");
                let (mut on, mut back) = ([""; 12], [""; 12]);
                on[by..].copy_from_slice(&items[..12 - by]);
                back[..12 - by].copy_from_slice(&items[by..]);
                // (the last items alone, in the first places, may each be possible: nothing of them is out of place)
                if by < 11 {
                    assert!(parse(&on).is_err(), "{by} on, empty before, gear {gear:?}");
                }
                if by != 10 {
                    assert!(parse(&back).is_err(), "{by} back, empty after, gear {gear:?}");
                }
            }
        }
    }

    #[test]
    fn a_record_with_an_item_too_many_or_too_few_is_none() {
        assert_eq!(parse(&ITEMS[..11]), Err(BadRecord { items: 11, field: "items" }));
        let mut more = ITEMS.to_vec();
        more.insert(4, "1");
        assert_eq!(parse(&more), Err(BadRecord { items: 13, field: "items" }));
        // without its time: the speed stands there
        assert_eq!(parse_record(&ITEMS.join(",")), Err(BadRecord { items: 11, field: "items" }));
        assert_eq!(parse_record(&format!("27,{}", ITEMS.join(","))), Err(BadRecord { items: 12, field: "time" }));
    }

    #[test]
    fn a_record_without_its_range_gives_no_other_ranges() {
        let with = |f: fn(&mut [&'static str; 12])| {
            let mut items = ITEMS;
            f(&mut items);
            parse(&items).unwrap()
        };
        // the estimated range in the range's place, the heading in its, then nothing or another value
        for last in ["", "3"] {
            let mut items = ITEMS;
            (items[9], items[10], items[11]) = ("245", "271", last);
            let s = parse(&items).unwrap();
            assert_eq!((s.range_km, s.soc, s.lat), (None, Some(68.0), Some(12.5)), "{last:?} at the end");
        }
        let north = with(|r| (r[4], r[9], r[10], r[11]) = ("359", "245", "2", ""));
        assert_eq!(north.range_km, None, "across north");
        let unknown = with(|r| (r[4], r[9], r[10], r[11]) = ("", "245", "271", ""));
        assert_eq!(unknown.range_km, None, "nothing tells the two apart");
        assert_eq!(with(|r| r[11] = "").range_km, None, "the 245 may be the way the car goes");
        // laid out as asked for: its range stays, whatever the car's way and whatever is empty
        let range = Some(235.0 * KM_PER_MILE);
        assert_eq!(with(|_| {}).range_km, range);
        assert_eq!(with(|r| (r[4], r[11]) = ("90", "")).range_km, range);
        assert_eq!(with(|r| (r[4], r[11]) = ("", "245")).range_km, range);
        assert_eq!(with(|r| (r[4], r[11]) = ("245", "246")).range_km, range);
        assert_eq!(with(|r| (r[10], r[11]) = ("", "")).range_km, range);
        assert_eq!(with(|r| (r[4], r[10], r[11]) = ("", "400", "")).range_km, range);
    }

    #[test]
    fn one_item_out_of_its_field_drops_the_record_and_names_the_field_alone() {
        for (i, item, field) in [
            (0, "-1", "speed"),
            (1, "-3", "odometer"),
            (1, "9999999", "odometer"),
            (2, "101", "soc"),
            (2, "D", "soc"),
            (3, "17195.7", "elevation"),
            (4, "361", "est_heading"),
            (5, "91", "est_lat"),
            (5, "", "position"),
            (6, "-181", "est_lng"),
            (6, "", "position"),
            (6, "134.217728", "position"),
            (7, "17195.7", "power"),
            (8, "68", "shift_state"),
            (9, "-45.25", "range"),
            (10, "NaN", "est_range"),
            (11, "-50", "heading"),
        ] {
            let mut items = ITEMS;
            items[i] = item;
            assert_eq!(parse(&items), Err(BadRecord { items: 12, field }), "{item:?} at {i}");
        }
        let mut none = ITEMS;
        (none[5], none[6]) = ("0", "0");
        assert_eq!(parse(&none), Err(BadRecord { items: 12, field: "position" }));
    }
}
