//! What came in on each connection, lately: a small ring per connection of the newest [`CAPACITY`] items (a TeslaFi
//! poll, a Tesla API request, a local TeslaMate MQTT message, a message published to the MQTT broker, a map tile, an
//! address lookup), for the live "incoming" view of a connection (`GET /api/v1/integrations/connections/{connection}/feed`).
//!
//! **Kept in memory only**, at most [`CAPACITY`] items for at most [`MAX_CONNECTIONS`] connections; older items are
//! dropped as new ones come, and a restart starts every ring empty. The inputs push into it ([`push`]) where they
//! already handle an answer; the web server reads it ([`page`]).
//!
//! **Nothing secret** ever goes in: an input names what it asked (a kind of request, never an address with its
//! query), the answer's status and a few values. Messages are scrubbed once more as they are pushed ([`scrub`]):
//! anything after `token=`, `access_token`, `refresh_token`, `password`, `Bearer ` or `Basic ` is cut. Fields that
//! say where a car is (a latitude and longitude) are marked private: the web server leaves them out for a viewer who
//! cannot see the car.
//!
//! Connection ids are the overview's (`tesla:<account>`, `teslafi:<account>`, `teslamate_mqtt`, `mqtt`, `tiles`,
//! `geocoding`).

use crate::CarId;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// Items kept per connection.
pub const CAPACITY: usize = 2000;
/// Connections with a ring at most (a push for one more is dropped).
pub const MAX_CONNECTIONS: usize = 512;
/// Items one read gives at most.
pub const PAGE_MAX: usize = 500;
/// Longest message kept (in characters).
const MESSAGE_MAX: usize = 300;
/// Longest text value of a field kept (in characters): an MQTT payload, say.
const VALUE_MAX: usize = 500;

/// One item that came in (or went out).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    /// Rises by one per item over every connection: a reader asks for what came after the newest it has.
    pub seq: u64,
    /// When this server had it.
    pub at_ms: u64,
    /// What it was: `poll`, `vehicle_data`, `vehicle_list`, `token_refresh`, `charging_history`, `invoice`,
    /// `message`, `publish`, `tile`, `lookup`, `connect`, ...
    pub kind: String,
    pub ok: bool,
    /// The HTTP status, when there was an answer.
    pub status: Option<u16>,
    /// A short code for what went wrong (`rate_limited`, `refused`, `unreachable`, ...), or for a note on a good
    /// item (`same` for a TeslaFi poll with nothing new).
    pub code: Option<String>,
    pub message: Option<String>,
    /// The car it was about, when known.
    pub car: Option<CarId>,
    /// A few values (no secrets).
    pub fields: Map<String, Value>,
    /// The fields that say where the car is.
    #[serde(skip)]
    pub private: Vec<String>,
}

/// An item to push: build it, then [`push`] it.
#[derive(Debug, Clone)]
pub struct Entry(Item);

impl Entry {
    pub fn new(at_ms: u64, kind: &str) -> Entry {
        Entry(Item {
            seq: 0,
            at_ms,
            kind: kind.to_string(),
            ok: true,
            status: None,
            code: None,
            message: None,
            car: None,
            fields: Map::new(),
            private: Vec::new(),
        })
    }
    pub fn ok(mut self, ok: bool) -> Entry {
        self.0.ok = ok;
        self
    }
    pub fn status(mut self, s: Option<u16>) -> Entry {
        self.0.status = s;
        self
    }
    pub fn code(mut self, c: impl Into<String>) -> Entry {
        self.0.code = Some(c.into());
        self
    }
    pub fn message(mut self, m: impl AsRef<str>) -> Entry {
        self.0.message = Some(clip(&scrub(m.as_ref()), MESSAGE_MAX));
        self
    }
    pub fn car(mut self, c: Option<CarId>) -> Entry {
        self.0.car = c;
        self
    }
    /// A value; `None` leaves it out. Text is cut at a few hundred characters.
    pub fn field(mut self, k: &str, v: impl Into<Value>) -> Entry {
        let v = match v.into() {
            Value::String(s) => Value::String(clip(&scrub(&s), VALUE_MAX)),
            Value::Null => return self,
            v => v,
        };
        self.0.fields.insert(k.to_string(), v);
        self
    }
    /// A value that says where the car is: left out for a viewer who cannot see the car.
    pub fn private_field(mut self, k: &str, v: impl Into<Value>) -> Entry {
        let before = self.0.fields.len();
        self = self.field(k, v);
        if self.0.fields.len() > before {
            self.0.private.push(k.to_string());
        }
        self
    }
}

/// A connection's ring.
#[derive(Debug, Default)]
struct Ring {
    items: VecDeque<Item>,
    /// Since this server started: items, errors, answers that asked to slow down.
    count: u64,
    errors: u64,
    rate_limited: u64,
    since_ms: Option<u64>,
    /// The newest `seq` of an item every admin may see (no car, nothing about where one is), and per car.
    open: u64,
    by_car: HashMap<CarId, u64>,
}

#[derive(Debug, Default)]
struct Feeds {
    rings: HashMap<String, Ring>,
    seq: u64,
}

fn feeds() -> std::sync::MutexGuard<'static, Feeds> {
    static FEEDS: OnceLock<Mutex<Feeds>> = OnceLock::new();
    FEEDS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Adds an item to a connection's ring (dropping its oldest when full). Returns its `seq` (0: not kept, the
/// connections are full).
pub fn push(connection: &str, e: Entry) -> u64 {
    let mut f = feeds();
    if !f.rings.contains_key(connection) && f.rings.len() >= MAX_CONNECTIONS {
        return 0;
    }
    f.seq += 1;
    let seq = f.seq;
    let mut item = e.0;
    item.seq = seq;
    let ring = f.rings.entry(connection.to_string()).or_default();
    ring.count += 1;
    if !item.ok {
        ring.errors += 1;
    }
    if item.status == Some(429) || item.code.as_deref() == Some("rate_limited") {
        ring.rate_limited += 1;
    }
    ring.since_ms.get_or_insert(item.at_ms);
    match item.car {
        Some(c) => {
            ring.by_car.insert(c, seq);
        }
        None if item.private.is_empty() => ring.open = seq,
        None => {}
    }
    if ring.items.len() >= CAPACITY {
        ring.items.pop_front();
    }
    ring.items.push_back(item);
    seq
}

/// The newest `seq` of every connection with items.
pub fn seqs() -> Vec<(String, u64)> {
    let f = feeds();
    let mut out: Vec<_> = f.rings.iter().filter_map(|(k, r)| r.items.back().map(|i| (k.clone(), i.seq))).collect();
    out.sort();
    out
}

/// The newest `seq` of one connection's ring, for each kind of reader.
#[derive(Debug, Clone, PartialEq)]
pub struct Newest {
    pub connection: String,
    /// Of any item (a reader who sees every car).
    pub all: u64,
    /// Of an item about no car that says nothing of where one is.
    pub open: u64,
    /// Of an item about each car.
    pub cars: Vec<(CarId, u64)>,
}

impl Newest {
    /// The newest `seq` a reader sees: one who sees every car, or one who sees the cars `sees` keeps (they never
    /// see an item about no car that says where one is). 0: none.
    pub fn shown(&self, every_car: bool, sees: impl Fn(CarId) -> bool) -> u64 {
        if every_car {
            return self.all;
        }
        self.cars.iter().filter(|(c, _)| sees(*c)).map(|(_, s)| *s).fold(self.open, u64::max)
    }
}

/// [`seqs`] for each kind of reader: every connection with items.
pub fn newest() -> Vec<Newest> {
    let f = feeds();
    let mut out: Vec<Newest> = f
        .rings
        .iter()
        .filter_map(|(k, r)| {
            let all = r.items.back()?.seq;
            let mut cars: Vec<(CarId, u64)> = r.by_car.iter().map(|(c, s)| (*c, *s)).collect();
            cars.sort();
            Some(Newest { connection: k.clone(), all, open: r.open, cars })
        })
        .collect();
    out.sort_by(|a, b| a.connection.cmp(&b.connection));
    out
}

/// Empties a connection's ring (an account removed).
pub fn forget(connection: &str) {
    feeds().rings.remove(connection);
}

/// What a reader asks for.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Older than this `seq` (the next page back).
    pub before: Option<u64>,
    /// Newer than this `seq` (what came since the newest a reader has).
    pub since: Option<u64>,
    pub limit: usize,
    /// Text to find in the kind, code, message or a value (any case).
    pub q: Option<String>,
    pub kind: Option<String>,
    /// `Some(false)`: errors only.
    pub ok: Option<bool>,
}

/// Counts over a ring.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Totals {
    /// Since this server started (or the ring was first used).
    pub count: u64,
    pub errors: u64,
    pub rate_limited: u64,
    pub since_ms: Option<u64>,
    /// Items in the last minute, and errors among them.
    pub last_minute: u64,
    pub last_minute_errors: u64,
    /// The kinds kept now, most first.
    pub kinds: Vec<KindCount>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KindCount {
    pub kind: String,
    pub count: u64,
}

/// A page of a ring, newest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Page {
    pub items: Vec<Item>,
    /// The `seq` to ask `before` for the next page back; `None`: no older item matches.
    pub next: Option<u64>,
    /// The ring's newest `seq` (0 when empty).
    pub seq: u64,
    /// Items kept now, of [`CAPACITY`].
    pub kept: usize,
    pub capacity: usize,
    /// Items kept now that match the filters.
    pub matching: usize,
    pub totals: Totals,
}

fn matches(i: &Item, q: &Query, needle: Option<&str>) -> bool {
    if q.kind.as_deref().is_some_and(|k| k != i.kind) || q.ok.is_some_and(|ok| ok != i.ok) {
        return false;
    }
    let Some(n) = needle else { return true };
    let has = |s: &str| s.to_lowercase().contains(n);
    has(&i.kind)
        || i.code.as_deref().is_some_and(has)
        || i.message.as_deref().is_some_and(has)
        || i.fields.iter().any(|(k, v)| {
            !i.private.contains(k)
                && (has(k)
                    || match v {
                        Value::String(s) => has(s),
                        Value::Number(x) => has(&x.to_string()),
                        Value::Bool(b) => has(if *b { "true" } else { "false" }),
                        _ => false,
                    })
        })
}

/// A page of a connection's ring, newest first (an unknown connection reads as empty).
pub fn page(connection: &str, q: &Query, now_ms: u64) -> Page {
    page_shown(connection, q, now_ms, None)
}

/// [`page`] for a reader who sees only the items `shown` keeps (some cars), or every item (`None`). The others are
/// not there at all: not in the items, `matching` and the cursors, nor in `seq`, `kept` and the totals, so nothing
/// says when a car the reader may not see was busy or failing. For such a reader the totals count the items kept
/// now (not since the server started), and `seq` is the newest item they see.
pub fn page_shown(connection: &str, q: &Query, now_ms: u64, shown: Option<&dyn Fn(&Item) -> bool>) -> Page {
    let shown_all = shown.is_none();
    let shown = |i: &Item| shown.is_none_or(|f| f(i));
    let f = feeds();
    let limit = q.limit.clamp(1, PAGE_MAX);
    let Some(r) = f.rings.get(connection) else {
        return Page { capacity: CAPACITY, ..Page::default() };
    };
    let needle = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
    let mut items = Vec::new();
    let mut matching = 0;
    let mut next = None;
    let mut kinds: HashMap<&str, u64> = HashMap::new();
    let (mut minute, mut minute_err) = (0, 0);
    // what the reader sees of the ring: kept, the newest, errors, slow-downs and the oldest time
    let (mut kept, mut newest, mut errors, mut slowed, mut oldest) = (0usize, 0u64, 0u64, 0u64, None);
    for i in r.items.iter().rev() {
        if !shown(i) {
            continue;
        }
        kept += 1;
        newest = newest.max(i.seq);
        errors += u64::from(!i.ok);
        slowed += u64::from(i.status == Some(429) || i.code.as_deref() == Some("rate_limited"));
        oldest = Some(i.at_ms);
        *kinds.entry(&i.kind).or_default() += 1;
        if i.at_ms + 60_000 > now_ms && i.at_ms <= now_ms + 60_000 {
            minute += 1;
            if !i.ok {
                minute_err += 1;
            }
        }
        if !matches(i, q, needle.as_deref()) {
            continue;
        }
        matching += 1;
        if q.before.is_some_and(|b| i.seq >= b) || q.since.is_some_and(|s| i.seq <= s) {
            continue;
        }
        if items.len() < limit {
            items.push(i.clone());
        } else if next.is_none() {
            next = items.last().map(|x: &Item| x.seq);
        }
    }
    let mut kinds: Vec<KindCount> =
        kinds.into_iter().map(|(k, n)| KindCount { kind: k.to_string(), count: n }).collect();
    kinds.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));
    Page {
        items,
        next,
        seq: newest,
        kept,
        capacity: CAPACITY,
        matching,
        totals: Totals {
            count: if shown_all { r.count } else { kept as u64 },
            errors: if shown_all { r.errors } else { errors },
            rate_limited: if shown_all { r.rate_limited } else { slowed },
            since_ms: if shown_all { r.since_ms } else { oldest },
            last_minute: minute,
            last_minute_errors: minute_err,
            kinds,
        },
    }
}

/// Cuts what follows a word that names a secret (`token=`, `password`, `Bearer `...), up to the next space, `&` or
/// quote: `feed.php?token=abc&x=1` gives `feed.php?token=…&x=1`.
pub fn scrub(s: &str) -> String {
    const MARKS: [&str; 7] = ["token=", "access_token", "refresh_token", "password", "bearer ", "basic ", "secret"];
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let b = s.as_bytes();
    'outer: while i < s.len() {
        for m in MARKS {
            if lower[i..].starts_with(m) {
                out.push_str(&s[i..i + m.len()]);
                i += m.len();
                // a name like `access_token": "..."` or `password: x`: skip the separator, then the value
                while i < s.len() && matches!(b[i], b'"' | b'\'' | b':' | b'=' | b' ') {
                    out.push(b[i] as char);
                    i += 1;
                }
                let start = i;
                while i < s.len() && !matches!(b[i], b' ' | b'&' | b'"' | b'\'' | b',' | b'}') {
                    i += 1;
                }
                if i > start {
                    out.push('…');
                }
                continue 'outer;
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_keeps_the_newest_and_pages_back() {
        let c = "test:ring";
        for i in 0..(CAPACITY as u64 + 10) {
            push(c, Entry::new(1_000 + i, "poll").ok(i % 10 != 0).field("n", i));
        }
        let p = page(c, &Query { limit: 3, ..Query::default() }, 1_000 + CAPACITY as u64 + 10);
        assert_eq!(p.kept, CAPACITY);
        assert_eq!(p.items.len(), 3);
        assert!(p.items[0].seq > p.items[1].seq);
        assert_eq!(p.totals.count, CAPACITY as u64 + 10);
        let back = page(c, &Query { limit: 3, before: p.next, ..Query::default() }, 0);
        assert!(back.items[0].seq < p.items[2].seq);
        let errs = page(c, &Query { limit: 500, ok: Some(false), ..Query::default() }, 0);
        assert!(errs.items.iter().all(|i| !i.ok));
        let since = page(c, &Query { limit: 500, since: Some(p.items[1].seq), ..Query::default() }, 0);
        assert_eq!(since.items.len(), 1);
        forget(c);
        assert_eq!(page(c, &Query::default(), 0).kept, 0);
    }

    #[test]
    fn search_finds_values_but_not_private_ones() {
        let c = "test:search";
        push(c, Entry::new(1, "message").field("topic", "teslamate/cars/1/state").private_field("lat", 45.1));
        push(c, Entry::new(2, "message").field("topic", "teslamate/cars/1/speed"));
        let q = |s: &str| page(c, &Query { limit: 10, q: Some(s.into()), ..Query::default() }, 0).items.len();
        assert_eq!(q("STATE"), 1);
        assert_eq!(q("cars/1"), 2);
        assert_eq!(q("45.1"), 0);
        forget(c);
    }

    #[test]
    fn items_not_shown_are_not_there() {
        let c = "test:shown";
        push(c, Entry::new(1, "message").car(Some(1)).field("soc", 50));
        push(c, Entry::new(2, "message").car(Some(2)).field("soc", 60));
        push(c, Entry::new(3, "message").car(Some(1)).field("soc", 70));
        let car1: &dyn Fn(&Item) -> bool = &|i| i.car == Some(1);
        let p = page_shown(c, &Query { limit: 1, ..Query::default() }, 0, Some(car1));
        assert_eq!((p.items.len(), p.matching, p.kept), (1, 2, 2));
        let back = page_shown(c, &Query { limit: 5, before: p.next, ..Query::default() }, 0, Some(car1));
        assert!(back.items.iter().all(|i| i.car == Some(1)));
        assert_eq!(back.items.len(), 1);
        assert_eq!(
            page_shown(c, &Query { limit: 5, q: Some("60".into()), ..Query::default() }, 0, Some(car1)).matching,
            0
        );
        forget(c);
    }

    #[test]
    fn a_hidden_cars_burst_says_nothing_to_a_reader_who_may_not_see_it() {
        let c = "test:burst";
        let now = 1_000_000;
        push(c, Entry::new(now - 120_000, "vehicle_data").car(Some(1)));
        push(c, Entry::new(now - 120_000, "vehicle_list"));
        let car1: &dyn Fn(&Item) -> bool = &|i| i.car.is_none_or(|x| x == 1) && i.private.is_empty();
        let before = page_shown(c, &Query { limit: 10, ..Query::default() }, now, Some(car1));
        let newest_before = newest().into_iter().find(|n| n.connection == c).unwrap();
        // car 2 (hidden) is busy and failing, and says where it is on a message about no car
        for k in 0..30 {
            push(c, Entry::new(now - 1_000 + k, "vehicle_data").car(Some(2)).ok(false).status(Some(429)));
        }
        // the sequence is shared by every connection, so another test may take numbers in between
        let car2_last = newest().into_iter().find(|n| n.connection == c).unwrap().all;
        push(c, Entry::new(now, "message").private_field("latitude", 45.1));
        let after = page_shown(c, &Query { limit: 10, ..Query::default() }, now, Some(car1));
        assert_eq!(after, before, "nothing about car 2 shows");
        assert_eq!((after.seq, after.kept, after.totals.count, after.totals.errors), (before.seq, 2, 2, 0));
        assert_eq!((after.totals.last_minute, after.totals.rate_limited), (0, 0));
        assert_eq!(after.totals.kinds.iter().map(|k| k.count).sum::<u64>(), 2);
        let n = newest().into_iter().find(|n| n.connection == c).unwrap();
        assert_eq!(n.shown(false, |x| x == 1), newest_before.shown(false, |x| x == 1));
        assert_eq!(n.shown(false, |x| x == 2), car2_last, "car 2's newest, not the place");
        assert!(n.all > car2_last);
        assert!(n.shown(true, |_| false) > newest_before.all);
        // a reader of every car sees all of it, counted since the ring began
        let whole = page(c, &Query { limit: 10, ..Query::default() }, now);
        assert_eq!((whole.kept, whole.totals.count, whole.totals.errors, whole.totals.rate_limited), (33, 33, 30, 30));
        assert_eq!(whole.totals.last_minute, 31);
        forget(c);
    }

    #[test]
    fn secrets_are_scrubbed() {
        assert_eq!(scrub("GET /feed.php?token=abc123&command=x failed"), "GET /feed.php?token=…&command=x failed");
        assert_eq!(scrub("Authorization: Bearer eyJabc.def"), "Authorization: Bearer …");
        assert_eq!(scrub(r#"{"refresh_token": "xyz"}"#), r#"{"refresh_token": "…"}"#);
        assert_eq!(scrub("plain words"), "plain words");
        let e = Entry::new(1, "x").message("password=hunter2 refused").field("v", "token=zz");
        assert_eq!(e.0.message.as_deref(), Some("password=… refused"));
        assert_eq!(e.0.fields["v"], "token=…");
    }
}
