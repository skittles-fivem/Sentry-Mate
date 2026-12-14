//! What a car's Sentry USB (the Pi) sends (docs/car-control.md, G.6): only from the login of the car's pairing, signed
//! with the key pinned then, and only what its type may hold. Everything else is dropped and counted, and nothing of it
//! is kept. All of it runs under the command service's lock ([`super::service::St`]).

use super::confirm;
use super::limits;
use super::pairing::PairState;
use super::service::{Link, LogSync, SAID_EVERY_MS, St, Status, Todo, again_after, online_log, trouble};
use super::store::{self, Gap, KEEP_MS, Origin, PiEntry, Relock, Row};
use super::words;
use crate::broker::InternalMsg;
use crate::broker::acl::CMD_ROOT;
use crate::{ApiResult, AppState, ids};
use carlink::envelope::{self, DropReason, Kind};
use carlink::{enc, log, msg, registry};
use engine::Engine;
use model::CarId;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// The connections whose last status number is remembered.
const HEARD: usize = 64;
/// The connections verified last that are remembered over a restart, as the Pi may name one of them as its last.
const CONNS: usize = 8;
/// A relock that failed longer ago than this is no news any more (an old log that is read again).
const RELOCK_MS: u64 = 86_400_000;
/// The log of a Pi with fixed limits is asked for only while so many commands may still go to the car in this minute:
/// people go first.
const LOG_ROOM: usize = limits::SENT - 2;
/// How often "last heard" is written down.
const HEARD_EVERY_MS: u64 = 10 * 60_000;
/// The entries of one `log-sync` (D.8), and how long the next waits when no more of them come.
const SYNC: u64 = 200;
const SYNC_WAIT_MS: u64 = 30_000;
/// The messages kept that came ahead of the entries before them.
const EARLY: usize = 50;
/// The gaps and unknown commands kept of a car's log.
const MAX_GAPS: usize = 100;
const MAX_STRANGERS: usize = 50;
/// How many of the last entries of the Pi's log are compared with the history again.
const LOOK_BACK: u64 = 500;

/// A message of a `sentrymate-cmd/...` topic.
pub fn message(app: &AppState, st: &mut St, m: InternalMsg) -> ApiResult<()> {
    let rest = m.topic.strip_prefix(CMD_ROOT).and_then(|r| r.strip_prefix('/'));
    let of = rest.and_then(|r| r.split_once('/'));
    let of = of.and_then(|(slug, kind)| Some((ids::parse_car(slug)?, Kind::from_name(kind)?)));
    let Some((car, kind)) = of.filter(|(_, k)| *k != Kind::Req) else {
        st.drop_one("other_topic");
        return Ok(());
    };
    let Some(l) = st.link(app, car)? else {
        st.drop_one("not_paired");
        return Ok(());
    };
    // (the login of a pairing that only starts, or one that was replaced, says nothing of the car)
    if l.login.as_ref() != Some(&m.login_id) {
        st.drop_one("other_login");
        return Ok(());
    }
    let opened = match envelope::open(kind, &m.payload, &l.paired.pi_kid, &l.key) {
        Ok(o) => o,
        Err(why) => {
            st.drop_one(why.code());
            if matches!(why, DropReason::BadSignature | DropReason::WrongKid) {
                return not_signed(app, st, car, &m);
            }
            return Ok(());
        }
    };
    let v = opened.value;
    let is = |k: &str, want: &str| v.get(k).and_then(Value::as_str) == Some(want);
    let of_pairing = is("car", &ids::car(car))
        && (!matches!(kind, Kind::Status | Kind::Sched)
            || (is("vin_h", &l.paired.vin_h) && is("pi_kid", &l.paired.pi_kid)))
        && (kind != Kind::Status || is("sm_kid", &l.paired.sm_kid));
    if !of_pairing {
        st.drop_one("other_pairing");
        return Ok(());
    }
    // (the list of schedules is checked by who keeps it)
    if kind != Kind::Sched
        && let Err(e) = msg::check(kind, &v)
    {
        tracing::warn!("car control: a {} of {} was dropped: {} {}", kind.name(), ids::car(car), e.field, e.why);
        st.drop_one("schema");
        return Ok(());
    }
    match kind {
        Kind::Status => status(app, st, car, &m, v),
        Kind::Res => result(app, st, car, &m, &v),
        Kind::Log => entries(app, st, car, &m, &v),
        Kind::Will => {
            let conn = v.get("conn").and_then(Value::as_str);
            if let Some(l) = st.links.get_mut(&car)
                && l.status.as_ref().is_some_and(|s| Some(s.conn.as_str()) == conn)
            {
                l.gone = true;
                st.tell_links(app);
            }
            Ok(())
        }
        Kind::Sched => {
            st.todo.push_back(Todo::Sched(car, m));
            Ok(())
        }
        Kind::Req => Ok(()),
    }
}

/// Something of the right login that the pinned key did not sign.
fn not_signed(app: &AppState, st: &mut St, car: CarId, m: &InternalMsg) -> ApiResult<()> {
    let now = app.now();
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    if matches!(l.paired.state, PairState::Pinned) {
        // (said once, as the pairing's own state; the pairing writes the audit entry)
        st.todo.push_back(Todo::KeyMismatch(car, Box::new(l.paired.clone())));
    } else if l.due("car-link-bad-signature", now) {
        let said = format!(
            "Something came over the link of {}'s Sentry USB that its key did not sign. It was not used.",
            app.car_name(car)
        );
        st.audit("car-link-bad-signature", car, None, said);
    }
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    let taken = l.replaced.take_if(|r| r.conn == m.conn).map(|r| (std::mem::take(&mut l.unproven), r));
    let first = l.rec.bad_signature_ms.is_none_or(|t| now.saturating_sub(t) >= SAID_EVERY_MS);
    if first {
        l.rec.bad_signature_ms = Some(now);
    }
    if let Some((before, r)) = taken {
        before.iter().chain([&r]).for_each(|r| st.taken_over(app, car, r, false));
    }
    if first { st.save_link(app, car) } else { Ok(()) }
}

fn status(app: &AppState, st: &mut St, car: CarId, m: &InternalMsg, v: Map<String, Value>) -> ApiResult<()> {
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let num = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let (conn, n) = (text("conn").unwrap_or_default().to_string(), num("n"));
    // (a connection never heard of, that names one that was verified: no status sent again can say both)
    let new = !l.knew(&conn);
    let proven = new && (l.rec.conn.is_none() || text("prev_conn").is_some_and(|p| l.knew(p)));
    match l.heard.iter_mut().find(|h| h.0 == conn) {
        Some(h) if n <= h.1 => {
            st.drop_one("old_n");
            return Ok(());
        }
        Some(h) => h.1 = n,
        None => {
            l.heard.push_back((conn.clone(), n));
            if l.heard.len() > HEARD {
                l.heard.pop_front();
            }
        }
    }
    // a connection that took the place of another shows that it is the same Pi, or does not (C.2)
    let mut taken = Vec::new();
    let mut again = false;
    if let Some(r) = l.replaced.take_if(|r| r.conn == m.conn) {
        let before = std::mem::take(&mut l.unproven);
        let passed = !r.over(m.recv_ms) && proven;
        again = passed;
        taken.extend(before.into_iter().map(|r| (r, passed)));
        if !passed {
            taken.push((r, false));
        }
    } else if proven {
        // (its first status came late, over a slow link: it was the Pi all the same. That one connection alone)
        let all = l.rec.takeovers.len();
        l.rec.takeovers.retain(|t| t.conn != Some(m.conn));
        again = l.rec.takeovers.len() < all;
    }
    if again && l.due("car-link-reconnect", app.now()) {
        let said = format!("The Sentry USB of {} connected again over another connection.", app.car_name(car));
        st.audit("car-link-reconnect", car, None, said);
    }
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    l.skew_before = l.status.as_ref().map(|s| s.skew_ms);
    let skew_ms = num("pi_ms") as i64 - (m.recv_ms as i64 - 300);
    let heard = l.rec.heard_ms.is_none_or(|t| m.recv_ms.saturating_sub(t) >= HEARD_EVERY_MS);
    let first = l.rec.conn.as_ref() != Some(&conn);
    if first {
        // (a new connection: what refused the `ping` may be put right)
        (l.ping_after_ms, l.pings) = (0, 0);
    }
    let was = (l.rec.conn.clone(), l.rec.conns.clone(), l.rec.heard_ms);
    if first && let Some(old) = l.rec.conn.take() {
        l.rec.conns.retain(|c| *c != old && *c != conn);
        l.rec.conns.push(old);
        let over = l.rec.conns.len().saturating_sub(CONNS);
        l.rec.conns.drain(..over);
    }
    if heard || first {
        (l.rec.conn, l.rec.heard_ms) = (Some(conn.clone()), Some(m.recv_ms));
    }
    l.gone = false;
    car_said(l, &v, m.recv_ms);
    l.status = Some(Status { v: v.clone(), recv_ms: m.recv_ms, link: m.conn, conn, skew_ms });
    let (paired, ping, ping_after_ms) = (l.paired.clone(), l.ping.clone(), l.ping_after_ms);
    for (r, passed) in taken {
        st.taken_over(app, car, &r, passed);
    }
    // (a disk that is full hides neither the status nor a takeover: it is written down with the next one)
    if (heard || first || again)
        && let Err(e) = st.save_link(app, car)
    {
        trouble(&ids::car(car), &e);
        if let Some(l) = st.links.get_mut(&car) {
            (l.rec.conn, l.rec.conns, l.rec.heard_ms) = was;
        }
    }
    st.look_at_relock(app, car);
    look_for_relock(app, st, car)?;
    // (before anything else goes out: what is owed may be everything)
    st.settle_owed(app, car)?;
    // what had no answer may be looked up in the car's state now (H.2)
    st.unknown.retain(|(c, _), at| *c != car || *at >= m.recv_ms);
    // the first good word of a new pairing, also of one whose first word was not: a `ping`, whose signed answer makes
    // it verified (B.2). One that was refused goes out again, each time later; none while the Pi's clock can't be right
    // (it refuses every command then)
    let waits = ping.is_some_and(|id| st.live.get(&id).is_some_and(Row::in_flight));
    let synced = v.get("clock_synced") != Some(&json!(false));
    if matches!(paired.state, PairState::Pinned | PairState::PiKeyMismatch)
        && !waits
        && synced
        && m.recv_ms >= ping_after_ms
    {
        let sent = st.system(app, car, "ping", Map::new(), "sys", None)?;
        if let Some(l) = st.links.get_mut(&car) {
            if sent.is_some() {
                l.ping_after_ms = m.recv_ms + again_after(l.pings);
                l.pings += 1;
            }
            l.ping = sent;
        }
    }
    ask_log(app, st, car)?;
    st.confirm(app)?;
    st.go_on(app, car);
    st.tell_links(app);
    st.todo.push_back(Todo::Status(car, v, m.recv_ms));
    Ok(())
}

/// Keeps what a status says of the car's locks and openings (`vehicle.bcs`) and of the rest of it (`vehicle.state`,
/// D.7), each from when the Pi read it, so it stays known once the Pi says it no more. What is of no known key or of
/// another type in `state` is left out.
fn car_said(l: &mut Link, v: &Map<String, Value>, recv_ms: u64) {
    let of = |k: &str| v.get("vehicle").and_then(|c| c.get(k)).and_then(Value::as_object);
    if let Some(b) = of("bcs") {
        let at = recv_ms.saturating_sub(b.get("age_ms").and_then(Value::as_u64).unwrap_or(0));
        for k in ["locked", "doors_open", "frunk_open", "trunk_open", "charge_port_open"] {
            l.say(k, b.get(k).unwrap_or(&Value::Null), at);
        }
    }
    for (k, one) in of("state").into_iter().flatten() {
        if let (Some(v), Some(age)) = (one.get("v"), one.get("age_ms").and_then(Value::as_u64))
            && confirm::status_value_ok(k, v)
        {
            l.say(k, v, recv_ms.saturating_sub(age));
        }
    }
}

/// Text of the Pi or the car for people: no control or format characters, one space for any, at most 200 characters.
fn plain(text: &str) -> String {
    let seen: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !registry::is_format_char(*c))
        .collect();
    let words: Vec<&str> = seen.split_whitespace().collect();
    words.join(" ").chars().take(200).collect::<String>().trim_end().to_string()
}

/// The signed part of an envelope, to tell a second answer from the first one sent again.
fn signed_part(envelope: &[u8]) -> Option<String> {
    envelope::read_outer(envelope).ok().map(|o| o.p)
}

fn result(app: &AppState, st: &mut St, car: CarId, m: &InternalMsg, v: &Map<String, Value>) -> ApiResult<()> {
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let num = |k: &str| v.get(k).and_then(Value::as_u64);
    let id = text("id").unwrap_or_default();
    let row = st.sent_row(app, car, id)?.filter(|r| r.wire_id() == id && num("seq") == Some(r.seq));
    let Some(mut row) = row else {
        st.drop_one("unknown_id");
        return Ok(());
    };
    let (status, code) = (text("status").unwrap_or_default(), text("code").unwrap_or_default());
    if status != "accepted" {
        st.over(car, id);
        // (it did something else and has not looked at this one: it goes out again)
        if (status, code) == ("refused", "busy") && st.busy(app, car, &row)? {
            return Ok(());
        }
    }
    let signed = enc::b64url(&m.payload);
    if status == "accepted" {
        if row.accepted_ms.is_some() {
            return Ok(());
        }
        (row.accepted_ms, row.signed_accepted) = (Some(m.recv_ms), Some(signed));
        if row.status == "queued" {
            row.status = "accepted".into();
            return st.changed(app, &row);
        }
        return st.keep(app, &row);
    }
    if let Some(first) = &row.signed_final {
        let same = enc::b64url_decode(first).and_then(|b| signed_part(&b)) == signed_part(&m.payload);
        if !same && row.signed_conflict.is_none() {
            row.signed_conflict = Some(signed);
            st.changed(app, &row)?;
            let said = format!("the Sentry USB gave a second, different answer ({status}); the first one counts.");
            st.audit_row(app, "car-command-conflict", &row, &said);
        }
        return Ok(());
    }

    let was = std::mem::take(&mut row.status);
    (row.final_ms, row.signed_final) = (Some(m.recv_ms), Some(signed));
    row.msg = text("msg").map(plain).filter(|t| !t.is_empty());
    (row.took_ms, row.attempts, row.log_n) = (num("took_ms"), num("attempts"), num("log_n"));
    row.woke = v.get("woke").and_then(Value::as_bool);
    let state = |k: &str| v.get(k).and_then(Value::as_object).map(|s| msg::filter_state(&row.verb, s));
    (row.before, row.after) = (state("before"), state("after"));
    row.sched = msg::res_sched(&row.verb, v).cloned();
    let code = msg::stored_code(status, code).to_string();
    let late = was == "cancelled" && status != "cancelled";
    if late {
        // (it was cancelled here, and the Pi was faster)
        row.status = was.clone();
        row.late = Some(status.to_string());
    } else {
        (row.status, row.code) = (status.to_string(), Some(code.clone()));
        confirm::start(&mut row);
    }
    if was == "unknown" {
        st.unknown.remove(&(car, row.verb.clone()));
    }
    if let Some(l) = st.links.get_mut(&car) {
        // (a final may come long after the Pi made it: when its link was down)
        let skew_ms = l.status.as_ref().map(|s| s.skew_ms);
        let made = num("at_ms").zip(skew_ms).map(|(t, skew)| (t as i64 - skew).max(0) as u64);
        let at = made.unwrap_or(m.recv_ms).max(row.sent_ms).min(m.recv_ms);
        for (k, v) in row.after.iter().flatten() {
            l.say(k, v, at);
        }
        if status == "done" && matches!(row.verb.as_str(), "lock" | "auto-secure") {
            l.say("locked", &json!(true), at);
        }
        if l.ping.as_deref() == Some(id) {
            l.ping = None;
            l.ping_code = (status != "done").then(|| code.clone());
            if status == "done" {
                st.todo.push_back(Todo::Verified(car, Box::new(l.paired.clone())));
            }
        }
    }
    st.changed(app, &row)?;
    st.look_at_relock(app, car);
    let words = row.msg.as_deref().map(|m| format!(" The Sentry USB said: \"{m}\".")).unwrap_or_default();
    let after = if late { ", after it was cancelled" } else { "" };
    let why = words::why(&code);
    let maybe = status != "done" && row.msg.as_deref().is_some_and(words::may_have_happened);
    let (audit, said) = match status {
        "done" => ("car-command-done", format!("done{after}.{words}")),
        "refused" if !maybe => ("car-command-refused", format!("not done{after}: {why}.{words}")),
        "refused" => ("car-command-refused", format!("it may have happened{after}: {why}.{words}")),
        "expired" if !maybe => ("car-command-expired", format!("not done{after}: {why}.{words}")),
        "expired" => ("car-command-expired", format!("it may have happened{after}: {why}.{words}")),
        "cancelled" if !maybe => ("car-command-cancelled", "cancelled.".to_string()),
        "cancelled" => ("car-command-cancelled", format!("cancelled, but it may have happened.{words}")),
        _ if maybe => ("car-command-failed", format!("it may have happened{after}: {why}.{words}")),
        _ => ("car-command-failed", format!("it did not work{after}: {why}.{words}")),
    };
    // (its cancelling was written down when it was cancelled here, but not that it may have happened before)
    if maybe || !(status == "cancelled" && was == "cancelled") {
        st.audit_row(app, audit, &row, &said);
    }
    if row.verb == "cancel" && status == "done" {
        st.cancelled(app, car, id)?;
    }
    st.confirm(app)?;
    // (the Pi is free for the next one)
    st.go_on(app, car);
    Ok(())
}

// ---- the Pi's log (D.8)

fn note_gap(st: &mut St, app: &AppState, car: CarId, kind: &str, from_n: u64, to_n: u64) {
    let now = app.now();
    let Some(l) = st.links.get_mut(&car) else { return };
    let seg = l.rec.log.seg;
    match l.rec.log.gaps.last_mut() {
        Some(g) if g.seg == seg && g.kind == kind && g.from_n <= from_n && from_n <= g.to_n + 1 => {
            g.to_n = g.to_n.max(to_n);
        }
        _ => l.rec.log.gaps.push(Gap { seg, kind: kind.into(), from_n, to_n, at_ms: now }),
    }
    let over = l.rec.log.gaps.len().saturating_sub(MAX_GAPS);
    l.rec.log.gaps.drain(..over);
    if kind == "gap" && l.due("car-link-pi-log-gap", now) {
        let said = format!(
            "The log of {}'s Sentry USB does not fit together at entry {from_n}: entries were changed or are missing.",
            app.car_name(car)
        );
        st.audit("car-link-pi-log-gap", car, None, said);
    }
}

fn entries(app: &AppState, st: &mut St, car: CarId, m: &InternalMsg, v: &Map<String, Value>) -> ApiResult<()> {
    let e = app.service::<Engine>()?;
    let slug = ids::car(car);
    let first = v.get("first_n").and_then(Value::as_u64).unwrap_or(0);
    let list = v.get("entries").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let mut list: Vec<String> = list.map(str::to_string).collect();
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    let (seg, held) = (l.rec.log.seg, l.rec.log.last_n);
    if first == 0 {
        st.drop_one("bad_log");
        return Ok(());
    }
    // what is held already: the same bytes say nothing new
    let again = (held + 1).saturating_sub(first).min(list.len() as u64);
    for (i, line) in list.drain(..again as usize).enumerate() {
        let n = first + i as u64;
        let Some(had) = store::pi_entry(e.db(), &slug, seg, n)? else { continue };
        if enc::b64url_decode(&line).as_deref() != Some(had.line.as_bytes()) {
            note_gap(st, app, car, "gap", n, n);
            return st.save_link(app, car);
        }
    }
    if list.is_empty() {
        return Ok(());
    }
    let first = first + again;
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    if first > held + 1 {
        // entries in between are missing: the Pi no longer has them when they were asked for and these answer that;
        // else they are asked for first
        let answers = l.sync.as_ref().is_some_and(|s| !s.started && s.from == held + 1 && first <= s.newest);
        if !answers {
            // (kept until the ones before it are here: a `log-sync` is an entry itself, sent ahead of what it asked
            // for, and would be asked for with the next one for ever)
            if l.early.len() < EARLY {
                l.early.push((first, m.clone(), v.clone()));
            }
            return ask_log(app, st, car);
        }
        note_gap(st, app, car, "rotated", held + 1, first - 1);
    }
    if held == 0 && seg > 1 {
        note_gap(st, app, car, "new_log", first, first);
    }
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    if let Some(s) = &mut l.sync {
        if !s.started && first <= s.newest {
            (s.started, s.upto) = (true, (first + SYNC - 1).min(s.newest));
        }
        s.at_ms = app.now();
    }

    // the chain, from entry to entry: one that does not fit is said, and the chain goes on from it
    let mut prev = (first == held + 1 && held > 0).then(|| l.rec.log.last_hash.clone()).filter(|h| !h.is_empty());
    let (mut new, mut last_hash) = (Vec::new(), String::new());
    for (i, line) in list.iter().enumerate() {
        let n = first + i as u64;
        let one = std::slice::from_ref(line);
        let bytes = enc::b64url_decode(line);
        let fits = match log::check_batch(n, one, prev.as_deref()) {
            Ok(hash) => Some(hash),
            Err(log::LogIssue::Break(_)) => {
                note_gap(st, app, car, "gap", n, n);
                bytes.as_deref().map(log::entry_hash)
            }
            Err(_) => {
                note_gap(st, app, car, "gap", n, n);
                None
            }
        };
        if let Some(line) = fits.as_ref().and(bytes).and_then(|b| String::from_utf8(b).ok()) {
            new.push(PiEntry { n, recv_ms: m.recv_ms, line });
        }
        last_hash = fits.unwrap_or_default();
        prev = Some(last_hash.clone()).filter(|h| !h.is_empty());
    }
    store::put_pi_entries(e.db(), &slug, seg, &new)?;
    for entry in &new {
        compare(app, st, car, entry, &mut None)?;
    }
    let last = first + list.len() as u64 - 1;
    if let Some(l) = st.links.get_mut(&car) {
        let log = &mut l.rec.log;
        log.first_n = if log.first_n == 0 { first } else { log.first_n };
        (log.last_n, log.last_hash) = (last, last_hash);
        if l.sync.as_ref().is_some_and(|s| last >= s.upto) {
            l.sync = None;
        }
    }
    st.save_link(app, car)?;
    // what came ahead of these and fits now
    let next = st.links.get_mut(&car).and_then(|l| {
        l.early.retain(|(first, ..)| *first > last);
        let at = l.early.iter().position(|(first, ..)| *first == last + 1)?;
        Some(l.early.swap_remove(at))
    });
    match next {
        Some((_, m, v)) => entries(app, st, car, &m, &v),
        None => ask_log(app, st, car),
    }
}

/// An entry of the Pi's log beside the history: its command is in the log now, or is none this server sent.
/// `hour`: the kept commands of an hour, for many entries of it.
fn compare(
    app: &AppState,
    st: &mut St,
    car: CarId,
    entry: &PiEntry,
    hour: &mut Option<(u64, BTreeSet<String>)>,
) -> ApiResult<()> {
    let Ok(v) = log::parse_entry(entry.line.as_bytes()) else { return Ok(()) };
    if hour.is_none() && v.get("kind").and_then(Value::as_str) == Some("relock") {
        return relock(app, st, car, &v);
    }
    let (Some("cmd"), Some(id)) = (v.get("kind").and_then(Value::as_str), v.get("id").and_then(Value::as_str)) else {
        return Ok(());
    };
    if let Some((_, logged)) = hour.as_ref().filter(|h| store::hour_of(id) == Some(h.0))
        && logged.contains(id)
    {
        return Ok(());
    }
    if let Some(mut row) = st.row(app, car, id)? {
        if !row.logged {
            row.logged = true;
            return st.keep(app, &row);
        }
        return Ok(());
    }
    let now = app.now();
    let at = v.get("at_ms").and_then(Value::as_u64).unwrap_or(0);
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    // (those of an earlier pairing, maybe with another server, and those older than the history are none of its)
    if at < l.paired.pinned_ms || now.saturating_sub(at) >= KEEP_MS || !enc::is_ulid(id) {
        return Ok(());
    }
    let known = l.rec.strangers.contains_key(id) || l.rec.seen_strangers.contains(id);
    if !known && l.rec.strangers.len() < MAX_STRANGERS {
        l.rec.strangers.insert(id.to_string(), now);
        st.save_link(app, car)?;
    }
    Ok(())
}

/// What became of an automatic relock (I.6): after one that failed, or that the Pi dropped, the car may be unlocked.
fn relock(app: &AppState, st: &mut St, car: CarId, v: &Map<String, Value>) -> ApiResult<()> {
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let now = app.now();
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    let skew = l.status.as_ref().map_or(0, |s| s.skew_ms);
    let said_ms = v.get("at_ms").and_then(Value::as_u64).unwrap_or(0);
    let at_ms = (said_ms as i64 - skew).max(0) as u64;
    // (any unlock or remote start: also one that did not end `done` and may have happened all the same, I.6)
    let Some(id) = text("id").filter(|i| enc::is_ulid(i)) else { return Ok(()) };
    if text("status") == Some("done") {
        // (it locked the car: what went wrong before it is over)
        l.say("locked", &json!(true), at_ms);
        st.look_at_relock(app, car);
        return Ok(());
    }
    // (a log that is read again brings old ones too: those say nothing of the car as it is)
    let held = |at, said| Relock::held(at, said, at_ms, said_ms);
    let known = l.rec.relock.as_ref().is_some_and(|r| held(r.at_ms, r.said_ms))
        || l.rec.relock_seen_ms.is_some_and(|at| held(at, l.rec.relock_seen_said_ms));
    if known || said_ms < l.paired.pinned_ms || now.saturating_sub(at_ms) >= RELOCK_MS {
        return Ok(());
    }
    // (a later try has an id of its own at the Pi: the history knows the command by its first one)
    let id = st.sent_row(app, car, id)?.map_or_else(|| id.to_string(), |r| r.id);
    let Some(l) = st.links.get_mut(&car) else { return Ok(()) };
    let dropped = text("dropped").filter(|d| matches!(*d, "master_off" | "unpaired" | "restart")).map(str::to_string);
    l.rec.relock = Some(Relock { id: id.clone(), at_ms, said_ms: Some(said_ms), dropped });
    if let Err(e) = st.save_link(app, car) {
        trouble(&ids::car(car), &e);
    }
    if st.relock_of(car).is_none() {
        // (it was seen locked since)
        st.look_at_relock(app, car);
        return Ok(());
    }
    let name = app.car_name(car);
    let said = format!("The Sentry USB could not lock {name} again by itself. The car may be unlocked.");
    st.audit("car-link-relock-failed", car, None, said);
    st.tell_of(app, car, &id);
    Ok(())
}

/// The last relock in the log that is held, looked at once in a run of the server: a version that did not know of them
/// may have stored one that failed and said nothing. Called with each status, once it is known what that one says.
fn look_for_relock(app: &AppState, st: &mut St, car: CarId) -> ApiResult<()> {
    let Some(l) = st.links.get_mut(&car).filter(|l| !l.looked_relock) else { return Ok(()) };
    l.looked_relock = true;
    let (seg, last) = (l.rec.log.seg, l.rec.log.last_n);
    let skew = l.status.as_ref().map_or(0, |s| s.skew_ms);
    if last == 0 {
        return Ok(());
    }
    let e = app.service::<Engine>()?;
    let of = |e: &PiEntry| log::parse_entry(e.line.as_bytes()).ok();
    let is = |e: &PiEntry| of(e).is_some_and(|v| v.get("kind").and_then(Value::as_str) == Some("relock"));
    let (found, _) = store::pi_entries(e.db(), &ids::car(car), (seg, last + 1), 1, LOOK_BACK, is)?;
    let Some(v) = found.first().filter(|(s, _)| *s == seg).and_then(|(_, e)| of(e)) else { return Ok(()) };
    if v.get("status").and_then(Value::as_str) == Some("done") {
        return Ok(());
    }
    // (somebody locked the car after it)
    let at = v.get("at_ms").and_then(Value::as_u64).unwrap_or(0).saturating_add_signed(skew.saturating_neg());
    let locks = |r: &Row| r.status == "done" && matches!(r.verb.as_str(), "lock" | "auto-secure");
    if st.list(app, car, (at, None), 1, locks)?.is_empty() { relock(app, st, car, &v) } else { Ok(()) }
}

/// Compares the last entries of the Pi's log with the history again: a command taken out of it since is found too.
pub fn look_for_strangers(app: &AppState, st: &mut St, car: CarId) -> ApiResult<()> {
    let e = app.service::<Engine>()?;
    let Some(l) = st.links.get(&car).filter(|l| l.rec.log.last_n > 0) else { return Ok(()) };
    let (seg, last) = (l.rec.log.seg, l.rec.log.last_n);
    let look = LOOK_BACK as usize;
    let (found, _) = store::pi_entries(e.db(), &ids::car(car), (seg, last + 1), look, LOOK_BACK, |_| true)?;
    let mut hour: Option<(u64, BTreeSet<String>)> = Some((u64::MAX, BTreeSet::new()));
    for (_, entry) in found.iter().filter(|(s, _)| *s == seg) {
        // (the commands of an hour are one record: read once, not for each of them)
        let of = carlink::log::parse_entry(entry.line.as_bytes()).ok();
        let of = of.and_then(|v| store::hour_of(v.get("id")?.as_str()?));
        if let Some(at) = of.filter(|at| hour.as_ref().is_none_or(|h| h.0 != *at)) {
            hour = Some((at, store::logged_in(e.db(), &ids::car(car), at)?));
        }
        compare(app, st, car, entry, &mut hour)?;
    }
    Ok(())
}

/// Asks for the entries of the Pi's log that are not held yet, one `log-sync` at a time (D.8).
pub fn ask_log(app: &AppState, st: &mut St, car: CarId) -> ApiResult<()> {
    let now = app.now();
    let Some(newest) = st.fresh(car, now).map(|s| s.num("log_n")) else { return Ok(()) };
    let room = st.minute(app, car).is_none_or(|(left, _)| left >= LOG_ROOM);
    let Some(l) = st.links.get_mut(&car).filter(|l| l.paired.state == PairState::Verified) else { return Ok(()) };
    if l.sync.as_ref().is_some_and(|s| now.saturating_sub(s.at_ms) < SYNC_WAIT_MS) {
        return Ok(());
    }
    l.sync = None;
    let from = l.rec.log.last_n + 1;
    if newest < from || !room {
        return Ok(());
    }
    let args = Map::from_iter([("from_n".to_string(), json!(from))]);
    if st.system(app, car, "log-sync", args, "sys", None)?.is_some()
        && let Some(l) = st.links.get_mut(&car)
    {
        let upto = (from + SYNC - 1).min(newest);
        l.sync = Some(LogSync { from, newest, upto, started: false, at_ms: now });
    }
    Ok(())
}

/// Whether a command is in the Pi's log: `None` while that can't be told (it is under a minute old, or the log that
/// was heard does not reach so far yet).
pub fn in_log(st: &St, car: CarId, row: &Row, now: u64) -> Option<bool> {
    if row.logged {
        return Some(true);
    }
    if !row.was_sent() {
        return None;
    }
    let reaches = online_log(st, car).is_some_and(|heard_ms| heard_ms > row.exec_deadline_ms.max(row.sent_ms + 60_000));
    (row.origin != Origin::System && now.saturating_sub(row.sent_ms) >= 60_000 && reaches).then_some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_of_the_pi_are_made_plain() {
        assert_eq!(plain("a\u{202e}b\r\n\t <script>\u{7}x\u{200b}"), "ab <script>x");
        assert_eq!(plain(&"é ".repeat(300)).chars().count(), 199);
    }
}
