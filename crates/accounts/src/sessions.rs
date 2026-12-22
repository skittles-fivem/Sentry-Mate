//! Signed-in sessions: a random 256-bit token in a cookie; only its SHA-256 is kept.
//!
//! - **Lifetime**: at most [`SESSION_MS`] (30 days) from sign-in, and ended after [`IDLE_MS`] (7 days) unused.
//! - **Lookups are O(1)**: live sessions are held in a map by token hash (a few hundred bytes each; at most
//!   [`MAX_PER_ACCOUNT`] per account, the least recently used signed out first).
//! - **Kept in a sealed journal** (see [`crate::journal`]): a line when a session starts or ends (synced at once, so
//!   a sign-out survives a crash), and "last seen" updates gathered in memory and written together at most once a
//!   minute ([`SEEN_FLUSH_MS`]), so requests never rewrite a file. A crash loses at most a minute of "last seen".
//!   On a server whose data moved away requests write none ([`crate::Accounts::no_last_seen_while`]).
//!   An end that could not be written (a full disk) is kept and written with the next line, or by the upkeep.
//!   A journal damaged at its end (a power cut) opens without what was lost, or with no session at all when that may
//!   have ended one ([`mend`]).
//! - **CSRF**: each session's token is derived from its cookie token ([`csrf_token`]), so nothing more is stored and
//!   it changes with every sign-in. Every change the web layer accepts must carry it in [`CSRF_HEADER`].
//!
//! # The cookie
//!
//! The web layer sets it exactly as [`set_cookie`] writes it:
//!
//! ```text
//! Set-Cookie: __Host-sentry-mate=<token>; Path=/; Max-Age=2592000; Secure; HttpOnly; SameSite=Strict
//! ```
//!
//! - `__Host-` prefix: the browser only takes it from HTTPS, with `Path=/` and no `Domain`, so another site, a
//!   subdomain or a plain-HTTP page can't plant or overwrite it;
//! - `Secure`: never sent over plain HTTP;
//! - `HttpOnly`: page scripts (a UI pack's included) can't read it;
//! - `SameSite=Strict`: other sites' pages can't make the browser send it (CSRF's first line; the CSRF token is the
//!   second).

use crate::error::{Error, Result, corrupt};
use crate::journal::{self, Journal};
use crate::{AccountId, one_line};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use subtle::ConstantTimeEq;
use vault::Vault;
use vault::records::Condition;
use zeroize::Zeroizing;

const DAY_MS: u64 = 24 * 3600 * 1000;
/// The longest a session lasts, however much it is used.
pub const SESSION_MS: u64 = 30 * DAY_MS;
/// A session unused this long is ended.
pub const IDLE_MS: u64 = 7 * DAY_MS;
/// "Last seen" is written at most this often.
pub const SEEN_FLUSH_MS: u64 = 60_000;
/// Sessions per account at most (the least recently used one is ended for a new one).
pub const MAX_PER_ACCOUNT: usize = 50;
/// The cookie's name (the `__Host-` prefix makes browsers enforce `Secure`, `Path=/` and no `Domain`).
pub const COOKIE: &str = "__Host-sentry-mate";
/// The attributes the cookie is always set with.
pub const COOKIE_ATTRIBUTES: &str = "Path=/; Secure; HttpOnly; SameSite=Strict";
/// The request header every change must carry the session's CSRF token in.
pub const CSRF_HEADER: &str = "X-CSRF-Token";
const TOKEN_PREFIX: &str = "sms_";
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub(crate) type Hash = [u8; 32];

/// The `Set-Cookie` header value that signs a browser in.
pub fn set_cookie(token: &str) -> String {
    format!("{COOKIE}={token}; Max-Age={}; {COOKIE_ATTRIBUTES}", SESSION_MS / 1000)
}

/// The `Set-Cookie` header value that signs a browser out (clears the cookie).
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Max-Age=0; {COOKIE_ATTRIBUTES}")
}

/// The session token in a `Cookie` header, if there is one that looks like ours.
pub fn token_from_cookies(header: &str) -> Option<&str> {
    header
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value.trim())
        .filter(|t| token_hash(t).is_some())
}

/// The CSRF token of the session a cookie token belongs to (HMAC-SHA256 keyed with the token: only who holds the
/// cookie can make it, and it says nothing about the cookie).
pub fn csrf_token(token: &str) -> String {
    // HMAC takes a key of any length, so this can't fail
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(token.as_bytes()) else { return String::new() };
    mac.update(b"sentry-mate csrf v1");
    B64.encode(mac.finalize().into_bytes())
}

/// Whether a request's CSRF header matches its session's token (constant time).
pub fn csrf_matches(expected: &str, given: Option<&str>) -> bool {
    match given {
        Some(g) if !expected.is_empty() => bool::from(expected.as_bytes().ct_eq(g.trim().as_bytes())),
        _ => false,
    }
}

/// The SHA-256 of a token that has our shape (`sms_` and 43 base64url characters), else `None`.
pub(crate) fn token_hash(token: &str) -> Option<Hash> {
    let body = token.strip_prefix(TOKEN_PREFIX)?;
    if body.len() != 43 || !body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        return None;
    }
    Some(Sha256::digest(token.as_bytes()).into())
}

/// A new token: 256 random bits.
pub(crate) fn new_token() -> Result<Zeroizing<String>> {
    let mut raw = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *raw).map_err(|e| Error::Io(std::io::Error::other(e)))?;
    Ok(Zeroizing::new(format!("{TOKEN_PREFIX}{}", B64.encode(*raw))))
}

/// A session's public id (for lists and "sign out that device"): derived from its hash, so it gives nothing away
/// about the token and needs no storing.
pub(crate) fn public_id(h: &Hash) -> String {
    let mut d = Sha256::new();
    d.update(b"sentry-mate session id v1");
    d.update(h);
    hex::encode(&d.finalize()[..8])
}

/// A session, as listed on the Account page.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SessionView {
    pub id: String,
    pub account: AccountId,
    /// The device, as the web layer described it (e.g. from the User-Agent).
    pub device: String,
    /// The address it was last used from.
    pub address: String,
    pub created_ms: u64,
    pub last_seen_ms: u64,
    /// When it ends unless used again (idle), or for good, whichever is sooner.
    pub expires_ms: u64,
}

struct Live {
    account: AccountId,
    created_ms: u64,
    seen_ms: u64,
    journaled_ms: u64,
    address: String,
    device: String,
}

impl Live {
    fn expires_ms(&self) -> u64 {
        (self.created_ms + SESSION_MS).min(self.seen_ms + IDLE_MS)
    }

    fn view(&self, h: &Hash) -> SessionView {
        SessionView {
            id: public_id(h),
            account: self.account,
            device: self.device.clone(),
            address: self.address.clone(),
            created_ms: self.created_ms,
            last_seen_ms: self.seen_ms,
            expires_ms: self.expires_ms(),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "e", rename_all = "kebab-case")]
enum Event {
    New { h: String, a: AccountId, c: u64, s: u64, ip: String, d: String },
    Seen { h: String, s: u64, ip: String },
    End { h: String },
}

#[derive(Default)]
struct State {
    by_hash: HashMap<Hash, Live>,
    by_account: HashMap<AccountId, Vec<Hash>>,
    dirty: HashSet<Hash>,
    oldest_dirty_ms: Option<u64>,
    /// Sessions ended here whose `end` line is not known to be on the disk yet: each write puts them in front, and
    /// only one that went well takes them out, else a restart would bring the session back.
    unwritten_ends: HashSet<Hash>,
}

impl State {
    fn insert(&mut self, h: Hash, live: Live) {
        self.by_account.entry(live.account).or_default().push(h);
        self.by_hash.insert(h, live);
    }

    fn remove(&mut self, h: &Hash) -> Option<Live> {
        let live = self.by_hash.remove(h)?;
        if let Some(list) = self.by_account.get_mut(&live.account) {
            list.retain(|x| x != h);
            if list.is_empty() {
                self.by_account.remove(&live.account);
            }
        }
        self.dirty.remove(h);
        Some(live)
    }

    /// Removes a session whose times don't say that it has ended: its `end` line is to be written.
    fn end(&mut self, h: &Hash) -> Option<Live> {
        let live = self.remove(h)?;
        self.unwritten_ends.insert(*h);
        Some(live)
    }

    fn ends_to_write(&self) -> Vec<Hash> {
        self.unwritten_ends.iter().copied().collect()
    }

    /// Every live session as a `new` line, as of now (for compaction); nothing is left to flush after it.
    fn snapshot(&mut self) -> Vec<Event> {
        self.dirty.clear();
        self.oldest_dirty_ms = None;
        self.by_hash
            .iter_mut()
            .map(|(h, l)| {
                l.journaled_ms = l.seen_ms;
                Event::New {
                    h: hex::encode(h),
                    a: l.account,
                    c: l.created_ms,
                    s: l.seen_ms,
                    ip: l.address.clone(),
                    d: l.device.clone(),
                }
            })
            .collect()
    }

    fn take_dirty(&mut self) -> Vec<Event> {
        self.oldest_dirty_ms = None;
        let dirty: Vec<Hash> = self.dirty.drain().collect();
        dirty
            .into_iter()
            .filter_map(|h| {
                let l = self.by_hash.get_mut(&h)?;
                l.journaled_ms = l.seen_ms;
                Some(Event::Seen { h: hex::encode(h), s: l.seen_ms, ip: l.address.clone() })
            })
            .collect()
    }
}

pub(crate) struct Sessions {
    state: Mutex<State>,
    /// Always taken while `state` is still held (then `state` is let go before writing), so lines reach the journal
    /// in the order the changes were made, and requests aren't held up by the disk.
    journal: Mutex<Journal>,
    vault: Arc<Vault>,
    /// Set by [`Sessions::retire`] (under `state`): the journal is another instance's from then on, and nothing here
    /// writes it again, neither a change, a flush nor the drop.
    retired: AtomicBool,
    /// While it says yes, requests write no "last seen" times ([`crate::Accounts::no_last_seen_while`]).
    unseen: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
    /// What was done about a damaged journal when this opened it, in words.
    pub(crate) mended: Option<String>,
}

impl crate::Accounts {
    /// While `when` says yes, requests write no "last seen" times: they are gathered in memory and written once it
    /// says no again. For a server whose data moved away: an open page would change the journal about once a minute,
    /// and the new server, which copies it, could find the two different again and again. It is asked at each use of
    /// a session, so it must be quick. The first one given stays.
    pub fn no_last_seen_while(&self, when: impl Fn() -> bool + Send + Sync + 'static) {
        self.sessions.unseen.get_or_init(|| Box::new(when));
    }
}

/// The `end` lines of `ends`, then `events`.
fn with_ends(ends: &[Hash], events: Vec<Event>) -> Vec<Event> {
    ends.iter().map(|h| Event::End { h: hex::encode(h) }).chain(events).collect()
}

/// The sessions journal's label.
const LABEL: &str = "accounts/sessions";

/// The bytes a line takes in the journal.
fn line_len(e: &Event) -> Option<u64> {
    serde_json::to_vec(e).ok().map(|line| line.len() as u64 + 1)
}

/// The bytes an `end` line takes (they are all as long).
fn end_len() -> Option<u64> {
    line_len(&Event::End { h: "0".repeat(64) })
}

/// Whether one lost write of `n` bytes, begun on a new line, held no `end` line for sure, by its length alone: long
/// enough for a `new` or `seen` line, too short for an `end` line and another beside it, and not one or two `end` lines.
fn held_no_end(n: u64) -> bool {
    // (the shortest there is: a time in ms has 13 digits, an address two characters)
    let seen = line_len(&Event::Seen { h: "0".repeat(64), s: 1_000_000_000_000, ip: "::".into() });
    let (Some(seen), Some(end)) = (seen, end_len()) else { return false };
    (seen..end + seen).contains(&n) && !n.is_multiple_of(end)
}

/// Whether the journal at `path` shows for sure that no session was ever written to it: it reads whole and has no line,
/// or is not there. Nothing is changed.
pub(crate) fn never_any(vault: &Vault, path: &Path) -> Result<bool> {
    let mut any = false;
    let (found, torn) = journal::examine(vault, path, LABEL, |_| any = true)?;
    Ok(matches!(found, Condition::Whole | Condition::Empty) && !any && !torn)
}

/// Looks at the sessions journal before it is opened: one a power cut damaged at its end must not keep the server from
/// starting. Losing sessions only signs people out, so the damaged end is left out (a copy of the file is kept) when it
/// can't have held the end of a session. When it can, or that is not known for sure (the lost record's length does not
/// read, a cut line comes before it), or the file does not start as it should, every session ends: one that was signed
/// out never comes back. A last record cut short is dropped, as an append that never ended, only while it is too short
/// to be a whole `end` line with a damaged length. Damage in the middle is no power cut's and stays an error. What was
/// done, in words.
fn mend(vault: &Vault, path: &Path, now: u64) -> Result<Option<String>> {
    let (found, torn) = journal::examine(vault, path, LABEL, |_| {})?;
    let all_out = || -> Result<String> {
        let kept = journal::set_aside(path, now)?;
        Ok(format!(
            "The list of signed-in devices is damaged, and what was lost may have signed a device out (or there was no \
             room to keep a copy): everyone has to sign in again. The damaged file is kept: {}",
            kept.display()
        ))
    };
    Ok(match found {
        Condition::Whole | Condition::Empty => None,
        Condition::Short { room, .. } if !torn && end_len().is_some_and(|end| room < end) => None,
        Condition::Middle => {
            return Err(corrupt(format!(
                "{}, the list of signed-in devices, is damaged in the middle, which a power cut does not do. Nothing \
                 was changed. Stop Sentry Mate, move that file out of the folder and start it again: everyone signs in \
                 again, nothing else is lost (docs/install.md, \"The list of accounts or of signed-in devices is \
                 damaged\")",
                path.display()
            )));
        }
        Condition::Tail { end, plain: Some(n), sure: true } if !torn && held_no_end(n) => {
            Some(match journal::cut_tail(path, end, now) {
                Ok(kept) => format!(
                    "The end of the list of signed-in devices did not read and was left out: the devices before it \
                     stay signed in. A copy of the damaged file is kept: {}",
                    kept.display()
                ),
                // (a full disk has no room for a copy; moving the file needs none)
                Err(_) => all_out()?,
            })
        }
        Condition::Short { .. } | Condition::Tail { .. } | Condition::Header => Some(all_out()?),
    })
}

fn parse_hash(s: &str) -> Option<Hash> {
    let mut h = [0u8; 32];
    hex::decode_to_slice(s, &mut h).ok()?;
    Some(h)
}

impl Sessions {
    pub(crate) fn open(vault: Arc<Vault>, path: &Path, now: u64) -> Result<Sessions> {
        let mended = mend(&vault, path, now)?;
        let mut st = State::default();
        // a line that doesn't read is the cut end of an interrupted append (the vault checked everything else)
        let journal = Journal::open(&vault, path, LABEL, |line| match serde_json::from_slice(line) {
            Ok(Event::New { h, a, c, s, ip, d }) => {
                if let Some(h) = parse_hash(&h) {
                    st.remove(&h);
                    st.insert(
                        h,
                        Live { account: a, created_ms: c, seen_ms: s, journaled_ms: s, address: ip, device: d },
                    )
                }
            }
            Ok(Event::Seen { h, s, ip }) => {
                if let Some(l) = parse_hash(&h).and_then(|h| st.by_hash.get_mut(&h)) {
                    l.seen_ms = l.seen_ms.max(s);
                    l.journaled_ms = l.seen_ms;
                    l.address = ip;
                }
            }
            Ok(Event::End { h }) => {
                if let Some(h) = parse_hash(&h) {
                    st.remove(&h);
                }
            }
            Err(_) => {}
        })?;
        let s = Sessions {
            state: Mutex::new(st),
            journal: Mutex::new(journal),
            vault,
            retired: AtomicBool::new(false),
            unseen: OnceLock::new(),
            mended,
        };
        s.sweep(now);
        Ok(s)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes lines for changes just made to `st`, the ends still to be written first (compacting instead when the
    /// journal has grown enough: what it writes then leaves the ended ones out).
    fn write(&self, mut st: MutexGuard<'_, State>, events: Vec<Event>) -> Result<()> {
        if self.is_retired() {
            return Err(retired());
        }
        let mut j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        let ends = st.ends_to_write();
        if j.wants_compaction(st.by_hash.len()) {
            let all = st.snapshot();
            drop(st);
            j.rewrite(&self.vault, &all)?;
        } else {
            drop(st);
            j.append(&self.vault, &with_ends(&ends, events))?;
        }
        // (`state` is never waited for while the journal is held)
        drop(j);
        self.ends_written(&ends);
        Ok(())
    }

    fn ends_written(&self, ends: &[Hash]) {
        if ends.is_empty() {
            return;
        }
        let mut st = self.lock();
        for h in ends {
            st.unwritten_ends.remove(h);
        }
    }

    /// Starts a session; returns its token (for the cookie, never kept) and how it is listed.
    pub(crate) fn create(
        &self,
        account: AccountId,
        address: IpAddr,
        device: &str,
        now: u64,
    ) -> Result<(Zeroizing<String>, Hash, SessionView)> {
        let token = new_token()?;
        let h = token_hash(&token).ok_or_else(|| corrupt("a new token has the wrong shape"))?;
        let live = Live {
            account,
            created_ms: now,
            seen_ms: now,
            journaled_ms: now,
            address: crate::net::canonical(address).to_string(),
            device: one_line(device, 120),
        };
        let view = live.view(&h);
        let mut st = self.lock();
        // the least recently used beyond the limit are signed out
        while st.by_account.get(&account).is_some_and(|l| l.len() >= MAX_PER_ACCOUNT) {
            let oldest = st
                .by_account
                .get(&account)
                .and_then(|l| l.iter().min_by_key(|x| st.by_hash.get(*x).map_or(0, |s| s.seen_ms)).copied());
            let Some(old) = oldest else { break };
            st.end(&old);
        }
        let new = Event::New {
            h: hex::encode(h),
            a: account,
            c: now,
            s: now,
            ip: live.address.clone(),
            d: live.device.clone(),
        };
        st.insert(h, live);
        if let Err(e) = self.write(st, vec![new]) {
            // nobody was given its token: it is not a device that is signed in
            self.lock().end(&h);
            return Err(e);
        }
        Ok((token, h, view))
    }

    /// The session of a cookie token, if it is live; notes that it was used now, from `address`.
    pub(crate) fn touch(&self, token: &str, address: IpAddr, now: u64) -> Result<(Hash, SessionView)> {
        let h = token_hash(token).ok_or(Error::NotSignedIn)?;
        // (asked before `state` is taken: what it looks at has locks of its own)
        let unseen = self.unseen.get().is_some_and(|when| when());
        let mut st = self.lock();
        let Some(l) = st.by_hash.get_mut(&h) else { return Err(Error::NotSignedIn) };
        if l.expires_ms() <= now {
            // nothing to write: the journal's times say it has ended too
            st.remove(&h);
            return Err(Error::NotSignedIn);
        }
        let address = crate::net::canonical(address).to_string();
        l.seen_ms = l.seen_ms.max(now);
        let moved = l.address != address;
        if moved {
            l.address = address;
        }
        let view = l.view(&h);
        if moved || l.seen_ms >= l.journaled_ms + SEEN_FLUSH_MS {
            st.dirty.insert(h);
            st.oldest_dirty_ms.get_or_insert(now);
        }
        if !unseen && st.oldest_dirty_ms.is_some_and(|t| t + SEEN_FLUSH_MS <= now) && !self.is_retired() {
            // write what has gathered, unless the journal is busy (then the next request does)
            let j = match self.journal.try_lock() {
                Ok(j) => Some(j),
                Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            };
            if let Some(mut j) = j {
                let ends = st.ends_to_write();
                let events = with_ends(&ends, st.take_dirty());
                drop(st);
                // a failed write loses only "last seen" times (the ends wait for the next one)
                let written = j.append(&self.vault, &events).is_ok();
                drop(j);
                if written {
                    self.ends_written(&ends);
                }
            }
        }
        Ok((h, view))
    }

    /// Whether a session (by its hash) is live at `now`. Only asked: it is not noted as used.
    pub(crate) fn is_live(&self, h: &Hash, now: u64) -> bool {
        self.lock().by_hash.get(h).is_some_and(|l| l.expires_ms() > now)
    }

    /// Writes the "last seen" times gathered so far, and the ends that could not be written before.
    pub(crate) fn flush(&self) -> Result<()> {
        let mut st = self.lock();
        if (st.dirty.is_empty() && st.unwritten_ends.is_empty()) || self.is_retired() {
            return Ok(());
        }
        let events = st.take_dirty();
        self.write(st, events)
    }

    /// Ends one session (by its hash). The account it was of, if it was live.
    pub(crate) fn end(&self, h: &Hash) -> Result<Option<AccountId>> {
        let mut st = self.lock();
        let Some(live) = st.end(h) else { return Ok(None) };
        self.write(st, Vec::new())?;
        Ok(Some(live.account))
    }

    /// Ends one of an account's sessions by its public id.
    pub(crate) fn end_by_id(&self, account: AccountId, id: &str) -> Result<bool> {
        let mut st = self.lock();
        let found = st.by_account.get(&account).and_then(|l| l.iter().find(|h| public_id(h) == id).copied());
        let Some(h) = found else { return Ok(false) };
        st.end(&h);
        self.write(st, Vec::new())?;
        Ok(true)
    }

    /// Ends all of an account's sessions but `keep`. Returns how many were ended.
    pub(crate) fn end_account(&self, account: AccountId, keep: Option<&Hash>) -> Result<usize> {
        let mut st = self.lock();
        let hashes: Vec<Hash> = st
            .by_account
            .get(&account)
            .map(|l| l.iter().filter(|h| Some(*h) != keep).copied().collect())
            .unwrap_or_default();
        if hashes.is_empty() {
            return Ok(0);
        }
        for h in &hashes {
            st.end(h);
        }
        self.write(st, Vec::new())?;
        Ok(hashes.len())
    }

    /// An account's live sessions, most recently used first.
    pub(crate) fn list(&self, account: AccountId, now: u64) -> Vec<SessionView> {
        let st = self.lock();
        let mut out: Vec<SessionView> = st
            .by_account
            .get(&account)
            .map(|l| l.iter().filter_map(|h| st.by_hash.get(h).map(|s| s.view(h))).collect())
            .unwrap_or_default();
        out.retain(|s| s.expires_ms > now);
        out.sort_by(|a, b| b.last_seen_ms.cmp(&a.last_seen_ms).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Drops ended sessions from memory (their end needs no line: their times say so).
    pub(crate) fn sweep(&self, now: u64) {
        let mut st = self.lock();
        let ended: Vec<Hash> = st.by_hash.iter().filter(|(_, l)| l.expires_ms() <= now).map(|(h, _)| *h).collect();
        for h in ended {
            st.remove(&h);
        }
    }

    pub(crate) fn live(&self) -> usize {
        self.lock().by_hash.len()
    }

    /// The last write of this instance (what [`Sessions::flush`] would write, when `flush`): the journal is about to be
    /// another instance's (a restart in the same process opens it again, an import's switch replaces it). From now on
    /// nothing here writes it, neither a change (refused), a request's batch, a flush nor the drop: an instance that
    /// outlives the new one's opening (a clone of the old server's state still held somewhere) never writes beside it.
    pub(crate) fn retire(&self, flush: bool) -> Result<()> {
        let mut st = self.lock();
        // (set under `state`, as every write looks at it there: none comes after this one)
        self.retired.store(true, Ordering::SeqCst);
        // always taken, even with nothing to write: a write that saw `retired` unset may have let `state` go and still
        // be appending (it holds the journal), and the journal must be done with before it is opened again
        let mut j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        if !flush || (st.dirty.is_empty() && st.unwritten_ends.is_empty()) {
            return Ok(());
        }
        let ends = st.ends_to_write();
        let events = with_ends(&ends, st.take_dirty());
        drop(st);
        j.append(&self.vault, &events)
    }

    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }
}

/// A change refused once the sessions were retired ([`Sessions::retire`]).
fn retired() -> Error {
    Error::Io(std::io::Error::other(
        "the sessions are being opened again (a restart or a switch): try again in a moment",
    ))
}

impl Drop for Sessions {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    const T0: u64 = 1_794_830_400_000;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn last_seen_is_written_in_batches_not_per_request() {
        let (_t, data, v) = crate::journal::tests::vault();
        let v = Arc::new(v);
        let path = data.join("sessions.journal");
        let s = Sessions::open(v.clone(), &path, T0).unwrap();
        let (tok, _, _) = s.create(1, ip("192.0.2.2"), "Firefox", T0).unwrap();
        let after_create = lock_journal(&s).lines();
        // 1,000 requests within a minute: nothing written
        for i in 0..1000 {
            s.touch(&tok, ip("192.0.2.2"), T0 + i * 50).unwrap();
        }
        assert_eq!(lock_journal(&s).lines(), after_create);
        // past a minute: one line, then quiet again
        s.touch(&tok, ip("192.0.2.2"), T0 + 61_000).unwrap();
        s.touch(&tok, ip("192.0.2.2"), T0 + 122_000).unwrap();
        assert_eq!(lock_journal(&s).lines(), after_create + 1);
        s.touch(&tok, ip("192.0.2.9"), T0 + 123_000).unwrap();
        s.flush().unwrap();
        drop(s);
        let s = Sessions::open(v, &path, T0 + 124_000).unwrap();
        let l = s.list(1, T0 + 124_000);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].last_seen_ms, T0 + 123_000);
        assert_eq!(l[0].address, "192.0.2.9");
    }

    fn lock_journal(s: &Sessions) -> MutexGuard<'_, Journal> {
        s.journal.lock().unwrap()
    }

    #[test]
    fn no_last_seen_is_written_while_the_data_moved_away_and_all_of_it_after() {
        let (_t, data, v) = crate::journal::tests::vault();
        let path = data.join("sessions.journal");
        let s = Sessions::open(Arc::new(v), &path, T0).unwrap();
        let (tok, _, _) = s.create(1, ip("192.0.2.2"), "Firefox", T0).unwrap();
        let moved = Arc::new(AtomicBool::new(true));
        let m = moved.clone();
        assert!(s.unseen.set(Box::new(move || m.load(Ordering::SeqCst))).is_ok());
        let before = lock_journal(&s).lines();
        // a page left open for an hour, from another address half way
        for i in 1..=60 {
            let from = if i < 30 { "192.0.2.2" } else { "192.0.2.9" };
            s.touch(&tok, ip(from), T0 + i * 60_000).unwrap();
        }
        assert_eq!(lock_journal(&s).lines(), before, "a use of the session was written");
        assert_eq!(s.list(1, T0 + 3_600_000)[0].last_seen_ms, T0 + 3_600_000, "it is known here all the same");
        // the move undone: the next use writes what was gathered
        moved.store(false, Ordering::SeqCst);
        s.touch(&tok, ip("192.0.2.9"), T0 + 3_601_000).unwrap();
        assert_eq!(lock_journal(&s).lines(), before + 1);
    }

    #[test]
    fn an_end_whose_write_failed_is_written_later_and_survives_a_restart() {
        // the three ways a session is ended, each with the disk full at that moment
        type EndOne = fn(&Sessions, &Hash) -> Result<()>;
        let ways: [(&str, EndOne); 3] = [
            ("end", |s, h| s.end(h).map(|_| ())),
            ("end_by_id", |s, h| s.end_by_id(1, &public_id(h)).map(|_| ())),
            ("end_account", |s, _| s.end_account(1, None).map(|_| ())),
        ];
        // what writes it after: the upkeep, another change, the last write before a restart, or the drop alone
        type Later = fn(&Sessions);
        let laters: [(&str, Later); 4] = [
            ("flush", |s| s.flush().unwrap()),
            ("another change", |s| {
                s.create(3, ip("192.0.2.3"), "Safari", T0 + 1).unwrap();
            }),
            ("retire", |s| s.retire(true).unwrap()),
            ("drop", |_| ()),
        ];
        for (way, end) in ways {
            for (later, write) in laters {
                let (_t, data, v) = crate::journal::tests::vault();
                let v = Arc::new(v);
                let path = data.join("sessions.journal");
                let s = Sessions::open(v.clone(), &path, T0).unwrap();
                let (lost, h, _) = s.create(1, ip("192.0.2.1"), "a lost phone", T0).unwrap();
                let (kept, _, _) = s.create(2, ip("192.0.2.2"), "Firefox", T0).unwrap();
                lock_journal(&s).fail_next_append = true;
                assert!(end(&s, &h).is_err(), "{way}: the person is told");
                assert!(matches!(s.touch(&lost, ip("192.0.2.1"), T0), Err(Error::NotSignedIn)), "{way}");
                write(&s);
                drop(s);
                let s = Sessions::open(v, &path, T0 + 2).unwrap();
                let back = s.touch(&lost, ip("192.0.2.1"), T0 + 2);
                assert!(matches!(back, Err(Error::NotSignedIn)), "{way}, then {later}: it came back");
                s.touch(&kept, ip("192.0.2.2"), T0 + 2).unwrap();
            }
        }
    }

    #[test]
    fn a_written_end_is_written_once_and_a_session_that_was_not_is_none() {
        let (_t, data, v) = crate::journal::tests::vault();
        let s = Sessions::open(Arc::new(v), &data.join("s.journal"), T0).unwrap();
        let (_, h, _) = s.create(1, ip("192.0.2.1"), "first", T0).unwrap();
        s.end(&h).unwrap();
        let lines = lock_journal(&s).lines();
        s.flush().unwrap();
        assert_eq!(lock_journal(&s).lines(), lines);
        // a sign-in whose line could not be written gave nobody a token: it is not listed
        lock_journal(&s).fail_next_append = true;
        assert!(s.create(1, ip("192.0.2.1"), "never given", T0).is_err());
        assert!(s.list(1, T0).is_empty());
    }

    #[test]
    fn a_new_password_ends_the_other_devices_also_when_that_could_not_be_written_at_once() {
        use crate::{Accounts, Audit, Client, Hashing, Options, SignIn};
        let (t, data, v) = crate::journal::tests::vault();
        let v = Arc::new(v);
        let clock: crate::Clock = Arc::new(|| T0);
        let open = || {
            let audit = Arc::new(Audit::open(data.join("audit"), v.clone(), clock.clone()).unwrap());
            let options = Options { hashing: Hashing::FAST_FOR_TESTS, clock: clock.clone(), ..Options::default() };
            Accounts::open(data.join("accounts"), v.clone(), audit, options).unwrap()
        };
        let acc = open();
        let home = Client::new(ip("192.0.2.2"), "Firefox");
        let code = acc.start_setup(&t.path().join("SETUP-CODE.txt")).unwrap().code;
        let ns = acc.setup(&code, "owner", "a first long passphrase", &home).unwrap();
        let me = acc.authenticate(&ns.token, &home).unwrap();
        let Ok(SignIn::Done(other)) = acc.sign_in("owner", "a first long passphrase", &home) else {
            panic!("the owner has no two-step sign-in")
        };
        lock_journal(&acc.sessions).fail_next_append = true;
        assert!(acc.set_password(&me, "a first long passphrase", me.account.id, "a second long passphrase").is_err());
        drop(acc);
        let acc = open();
        assert!(matches!(acc.authenticate(&other.token, &home), Err(Error::NotSignedIn)));
        acc.authenticate(&ns.token, &home).unwrap();
        assert!(matches!(acc.sign_in("owner", "a second long passphrase", &home), Ok(SignIn::Done(_))));
    }

    #[test]
    fn retiring_waits_for_a_write_still_holding_the_journal() {
        let (_t, data, v) = crate::journal::tests::vault();
        let s = Arc::new(Sessions::open(Arc::new(v), &data.join("s.journal"), T0).unwrap());
        // a write past its `retired` check: it took the journal under `state`, let `state` go, and is appending
        let held = lock_journal(&s);
        let (tx, rx) = std::sync::mpsc::channel();
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            let r = s2.retire(false);
            let _ = tx.send(());
            r
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(),
            "retire returned while a write still held the journal"
        );
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("retire returns once the write is done");
        t.join().unwrap().unwrap();
        assert!(s.is_retired());
    }

    #[test]
    fn the_journal_stays_small_however_many_sessions_come_and_go() {
        let (_t, data, v) = crate::journal::tests::vault();
        let v = Arc::new(v);
        let path = data.join("sessions.journal");
        let s = Sessions::open(v.clone(), &path, T0).unwrap();
        let (keep, _, _) = s.create(7, ip("192.0.2.1"), "kept", T0).unwrap();
        for i in 0..3000u64 {
            let (_, h, _) = s.create(i % 40, ip("192.0.2.2"), "short", T0 + i).unwrap();
            s.end(&h).unwrap();
        }
        assert!(lock_journal(&s).lines() < 1100, "{}", lock_journal(&s).lines());
        assert_eq!(s.live(), 1);
        drop(s);
        let s = Sessions::open(v, &path, T0 + 5000).unwrap();
        assert_eq!(s.live(), 1);
        s.touch(&keep, ip("192.0.2.1"), T0 + 5000).unwrap();
    }

    #[test]
    fn an_account_keeps_at_most_its_most_recent_sessions() {
        let (_t, data, v) = crate::journal::tests::vault();
        let s = Sessions::open(Arc::new(v), &data.join("s.journal"), T0).unwrap();
        let (first, _, _) = s.create(1, ip("192.0.2.1"), "first", T0).unwrap();
        let mut last = None;
        for i in 1..=MAX_PER_ACCOUNT as u64 {
            last = Some(s.create(1, ip("192.0.2.1"), "more", T0 + i).unwrap().0);
        }
        assert_eq!(s.list(1, T0 + 100).len(), MAX_PER_ACCOUNT);
        assert!(matches!(s.touch(&first, ip("192.0.2.1"), T0 + 100), Err(Error::NotSignedIn)));
        s.touch(&last.unwrap(), ip("192.0.2.1"), T0 + 100).unwrap();
    }

    #[test]
    fn cookies_and_tokens_have_one_shape() {
        let t = new_token().unwrap();
        assert!(t.starts_with("sms_") && t.len() == 47);
        assert!(token_hash(&t).is_some());
        assert!(token_hash("sms_short").is_none());
        assert!(token_hash(&t.replace("sms_", "smp_")).is_none());
        let header = format!("theme=dark; {COOKIE}={}; other=1", t.as_str());
        assert_eq!(token_from_cookies(&header), Some(t.as_str()));
        assert_eq!(token_from_cookies("sentry-mate=sms_x"), None);
        assert_eq!(token_from_cookies(&format!("{COOKIE}=not-a-token")), None);
        let c = set_cookie(&t);
        assert!(c.starts_with("__Host-sentry-mate=sms_"));
        for part in ["Path=/", "Secure", "HttpOnly", "SameSite=Strict", "Max-Age=2592000"] {
            assert!(c.split("; ").any(|p| p == part), "{part} in {c}");
        }
        assert!(!c.contains("Domain"), "__Host- cookies have no Domain");
        assert!(clear_cookie().contains("Max-Age=0"));
    }

    #[test]
    fn csrf_tokens_belong_to_one_session() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        let (ca, cb) = (csrf_token(&a), csrf_token(&b));
        assert_eq!(ca, csrf_token(&a), "the same for the same session");
        assert_ne!(ca, cb);
        assert!(!ca.contains(a.trim_start_matches("sms_")), "says nothing about the cookie");
        assert!(csrf_matches(&ca, Some(&ca)));
        assert!(!csrf_matches(&ca, Some(&cb)));
        assert!(!csrf_matches(&ca, None));
        assert!(!csrf_matches("", Some("")));
    }
}
