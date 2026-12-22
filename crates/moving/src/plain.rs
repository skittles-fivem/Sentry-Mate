//! The plain export: the server's data in one tar file, nothing sealed and every secret left out, for an owner who
//! has no recovery key to give (docs/moving.md, "Export without encryption"). It opens anywhere; anyone with it can
//! read the cars' history and places, but it holds no password, token or key, so it restores on a new server only
//! as data: that server's own keys seal it again, and the owner adds the integrations again.
//!
//! ```text
//! archive = README.txt | manifest.json | logical/settings.json | logical/kv.records | data/<path>* | the end
//! ```
//!
//! ([`crate::tar`] for the framing.) Every data file is a member `data/<path>` with its path under the data folder,
//! opened (`SENTRYMATE.kind` `sealed`: a sealed whole file, its plaintext; `records`: a growing file, each record as
//! a 4-byte big-endian length and its bytes; `plain`: as stored). What can't be carried as files is carried as what
//! it means: the database's settings (`logical/settings.json`, secrets blank) and its key/value store
//! (`logical/kv.records`: each entry three pieces, namespace, key and value, each a 4-byte big-endian length and its
//! bytes), whose file names are a keyed hash a new server makes with its own key.
//!
//! What is left out, what is kept with fields blank, and why: [`rule`], and the manifest's `left_out` and `stripped`.
//! A file this version does not know is left out and named (never carried on a guess).
//!
//! # Made like the sealed export
//!
//! The same snapshot ([`crate::export::collect`]), under the same pause, with the database's settings and key/value
//! store read in that pause too (the caller's [`Logical`]). Then, with the writes going on, every member is read once
//! from the snapshot (phase `decrypting`): its length and SHA-256 go in the list of members, so the file's bytes are
//! known before a byte is sent, are the same every time, and start from any byte (a resumed download). Nothing
//! opened is written to the disk: what the snapshot holds stays sealed, the file is opened as it is sent.

use crate::Error;
use crate::export::{
    FILES, KEEP, Phase, SNAPSHOTS, Watch, collect, count, create_private, day_of, lock_snapshot, open_entries,
    remove_unused_snapshots,
};
use crate::format::Entry;
use crate::tar;
use crate::tree::{Kind, Skips};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use vault::Vault;

/// The manifest's `kind`.
pub const KIND: &str = "plain_no_secrets";
/// The manifest's `format`.
pub const FORMAT_NAME: &str = "sentry-mate plain export";
pub const FORMAT_VERSION: u32 = 1;
pub const README: &str = "README.txt";
pub const MANIFEST: &str = "manifest.json";
pub const SETTINGS: &str = "logical/settings.json";
pub const KV: &str = "logical/kv.records";
/// The prefix of the data folder's files in the archive.
pub const DATA: &str = "data/";
const PLAN: &str = "plain-plan.sealed";
const MEMBERS: &str = "members.sealed";
const LOGICAL: &str = "logical";
const STRIPPED: &str = "stripped";

/// The vault label a data folder file is sealed under (most are sealed under their own path; these are not).
pub fn label_of(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["accounts", "index.journal"] => "accounts/index".into(),
        ["accounts", "sessions.journal"] => "accounts/sessions".into(),
        ["accounts", "policy.sealed"] => "accounts/policy".into(),
        ["accounts", "setup.sealed"] => "accounts/setup".into(),
        ["accounts", f] if f.starts_with("account-") && f.ends_with(".sealed") => {
            format!("accounts/{}", &f["account-".len()..f.len() - ".sealed".len()])
        }
        ["accounts", f] if f.starts_with("cars-") && f.ends_with(".sealed") => {
            format!("accounts/{}/cars", &f["cars-".len()..f.len() - ".sealed".len()])
        }
        ["audit", f] if f.ends_with(".log") => format!("audit/{}", &f[..f.len() - ".log".len()]),
        ["web", "prefs", _] => "web/prefs".into(),
        ["web", "overview.sealed"] => "web/overview".into(),
        ["web", "stream-deck.sealed"] => "web/stream-deck".into(),
        ["web", "live-streams.sealed"] => "web/live-streams".into(),
        ["web", "packs", "index.sealed"] => "web/ui-packs".into(),
        ["web", "packs", "chosen.sealed"] => "web/ui-pack-chosen".into(),
        ["web", "packs", _] => "web/ui-pack".into(),
        ["tls", "key.sealed" | "next-key.sealed"] => "tls/key".into(),
        ["can", key, "quarantine", name] => format!("can/{key}/{name}"),
        _ => path.to_string(),
    }
}

/// What a plain export does with a file of the data folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Carried, opened.
    Keep,
    /// Carried with its secret fields blank.
    Strip(Strip),
    /// Left out.
    Leave(Out),
}

/// The files carried with fields blank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strip {
    Tesla,
    TeslaFi,
    TeslaMateLocal,
    WallConnector,
}

/// Why a file is left out (the manifest's `left_out`, one line each).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Out {
    AccountSecrets,
    Sessions,
    SetupCode,
    Tls,
    UploadTokens,
    KvFiles,
    SettingsFiles,
    Uploading,
    Overview,
    StreamDeck,
    LiveLinks,
    Transient,
    ImportUploads,
    NotOpened,
    Damaged,
    Unknown,
}

impl Out {
    /// What it is, and why it is left out.
    pub fn words(self) -> (&'static str, &'static str) {
        match self {
            Out::AccountSecrets => (
                "account passwords (their hashes), two-step secrets and recovery codes",
                "secrets: after a restore, the first admin is made again and the other accounts need a new password",
            ),
            Out::Sessions => ("sign-in sessions", "secrets: everyone signs in again"),
            Out::SetupCode => ("the first-run set-up code", "a secret, and used up already"),
            Out::Tls => (
                "the server's TLS private key and certificate",
                "a secret: the new server keeps its own (the CAN Bridge takes its certificate SHA-256)",
            ),
            Out::UploadTokens => (
                "the CAN Bridge upload tokens (their hashes) and their last contacts",
                "secrets: make new tokens in Settings, Cars, and put them in the app",
            ),
            Out::KvFiles => (
                "the database's key/value files and their name-hashing key",
                "a key of this server: carried as logical/kv.records instead, named again by the new server's key",
            ),
            Out::SettingsFiles => (
                "the database's settings files",
                "they hold the MQTT password: carried as logical/settings.json instead, secrets blank",
            ),
            Out::Uploading => ("CAN logs still being uploaded", "not whole yet: the CAN Bridge sends them again"),
            Out::Overview => ("the connections overview's counters", "made again as the server runs"),
            Out::StreamDeck => (
                "the Stream Deck link (its token's check value)",
                "the new server has its own certificate, which the link pins: an admin makes a new link there",
            ),
            Out::LiveLinks => ("links to live streams an older version kept", "this version uses none of them"),
            Out::Transient => ("temporary files", "work under way, of no use elsewhere"),
            Out::ImportUploads => (
                "the TeslaMate backups and other files uploaded to import",
                "they can hold TeslaMate's own Tesla tokens: the imported history is carried (and the import's job and \
                 report); upload the backup again to import it again",
            ),
            Out::NotOpened => (
                "files in one of the server's own formats this export can't open",
                "carried, they would be the old server's ciphertext, unreadable on the new one: their paths are listed \
                 in `not_opened`",
            ),
            Out::Damaged => {
                ("files that don't open (damaged)", "they can't be read: their paths are listed in `damaged`")
            }
            Out::Unknown => (
                "files this version does not know",
                "never carried on a guess: they could hold a secret; their paths are listed in `unknown`",
            ),
        }
    }
}

/// What a plain export does with the file at `path` (under the data folder).
pub fn rule(path: &str) -> Rule {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["migrated.json"] => Rule::Keep,
        ["accounts", "index.journal" | "policy.sealed"] => Rule::Keep,
        // (left of an account that is not in the list, moved aside: of no use elsewhere)
        ["accounts", f] if f.contains(".sealed.unlisted-") => Rule::Leave(Out::AccountSecrets),
        ["accounts", f] if f.starts_with("cars-") => Rule::Keep,
        ["accounts", f] if f.starts_with("account-") => Rule::Leave(Out::AccountSecrets),
        ["accounts", "sessions.journal"] => Rule::Leave(Out::Sessions),
        ["accounts", "setup.sealed"] => Rule::Leave(Out::SetupCode),
        ["audit", _] => Rule::Keep,
        // (the SMO app's own log: the app leaves tokens, keys, passwords, the VIN and positions out of it)
        ["app-logs", _, _] => Rule::Keep,
        // (its connection readings: signal, times and counts)
        ["link", _, _] => Rule::Keep,
        // (the Sentry USB's logs: the Pi leaves the VIN, keys, tokens, passwords and exact positions out of them)
        ["pi-logs", _, _, _] => Rule::Keep,
        ["tls", ..] => Rule::Leave(Out::Tls),
        ["tokens", ..] | ["tokens.json"] => Rule::Leave(Out::UploadTokens),
        ["can", _, "uploading", ..] => Rule::Leave(Out::Uploading),
        ["can", ..] => Rule::Keep,
        ["db", "kv", ..] => Rule::Leave(Out::KvFiles),
        ["db", "settings.snap" | "settings.log"] => Rule::Leave(Out::SettingsFiles),
        ["db", ..] => Rule::Keep,
        ["web", "overview.sealed"] => Rule::Leave(Out::Overview),
        ["web", "stream-deck.sealed"] => Rule::Leave(Out::StreamDeck),
        // (which cars show their live stream on the Overview)
        ["web", "live-streams.sealed"] => Rule::Keep,
        ["web", "live-links.sealed"] => Rule::Leave(Out::LiveLinks),
        ["web", "imports", _, "spool"] => Rule::Leave(Out::Transient),
        ["web", "imports", _, f] if f.starts_with("backup") => Rule::Leave(Out::ImportUploads),
        ["web", "prefs" | "packs" | "imports", ..] => Rule::Keep,
        ["tesla", "accounts", f] if f.ends_with(".json") => Rule::Strip(Strip::Tesla),
        ["teslafi", "accounts", f] if f.ends_with(".json") => Rule::Strip(Strip::TeslaFi),
        ["teslamate-local", "config.json"] => Rule::Strip(Strip::TeslaMateLocal),
        ["teslamate-local", f] if f.starts_with("catchup.dump") => Rule::Leave(Out::Transient),
        ["wall-connector", "connectors.json"] => Rule::Strip(Strip::WallConnector),
        ["wall-connector", "sessions", f] if f.ends_with(".json") => Rule::Keep,
        _ => Rule::Leave(Out::Unknown),
    }
}

/// A file carried with fields blank: what was blanked, and what the owner adds again after a restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stripped {
    /// The member's name (`data/...`).
    pub path: String,
    /// The fields blanked (dotted paths in its JSON).
    pub fields: Vec<String>,
    /// In words: "the Tesla account \"Family\": its sign-in tokens".
    pub what: String,
}

fn set_if(v: &mut Value, ptr: &str, to: Value, fields: &mut Vec<String>, name: &str) {
    if let Some(x) = v.pointer_mut(ptr) {
        let blank = matches!((&*x, &to), (Value::String(s), _) if s.is_empty()) || x.is_null() || *x == to;
        if !blank {
            fields.push(name.to_string());
        }
        *x = to;
    }
}

/// Blanks the secret fields of a file the plain export strips. Returns the new bytes and what was blanked.
pub fn strip(which: Strip, path: &str, plain: &[u8]) -> Result<(Vec<u8>, Stripped), Error> {
    let mut v: Value =
        serde_json::from_slice(plain).map_err(|e| Error::Malformed(format!("{path} does not read: {e}")))?;
    let mut fields = Vec::new();
    let label = v.pointer("/account/label").and_then(Value::as_str).unwrap_or("").to_string();
    // the cars' VIN tags: keyed with this server's own key, of no use elsewhere (made again on the new server)
    if matches!(which, Strip::Tesla | Strip::TeslaFi)
        && let Some(Value::Array(cars)) = v.pointer_mut("/account/cars")
    {
        let mut any = false;
        for c in cars {
            if let Some(t) = c.get_mut("vin_tag")
                && !t.is_null()
            {
                *t = Value::Null;
                any = true;
            }
        }
        if any {
            fields.push("account.cars[].vin_tag".into());
        }
    }
    let what = match which {
        Strip::Tesla => {
            set_if(&mut v, "/tokens/refresh", json!(""), &mut fields, "tokens.refresh");
            set_if(&mut v, "/tokens/access", Value::Null, &mut fields, "tokens.access");
            set_if(&mut v, "/tokens/access_expires_ms", json!(0), &mut fields, "tokens.access_expires_ms");
            format!("the Tesla account \"{label}\": sign in to Tesla again")
        }
        Strip::TeslaFi => {
            set_if(&mut v, "/token/token", json!(""), &mut fields, "token.token");
            format!("the TeslaFi account \"{label}\": its TeslaFi API token")
        }
        Strip::TeslaMateLocal => {
            set_if(&mut v, "/mqtt_password", Value::Null, &mut fields, "mqtt_password");
            set_if(&mut v, "/db_password", Value::Null, &mut fields, "db_password");
            set_if(&mut v, "/config/mqtt/password_set", json!(false), &mut Vec::new(), "");
            set_if(&mut v, "/config/database/password_set", json!(false), &mut Vec::new(), "");
            "the local TeslaMate: its MQTT and database passwords".to_string()
        }
        Strip::WallConnector => {
            for c in v.get_mut("items").and_then(Value::as_array_mut).into_iter().flatten() {
                set_if(c, "/identity/serial_number", Value::Null, &mut fields, "items[].identity.serial_number");
            }
            fields.dedup();
            "the Wall Connectors: their serial numbers (each is read again from the Wall Connector)".to_string()
        }
    };
    let out = serde_json::to_vec(&v).map_err(|e| Error::Malformed(e.to_string()))?;
    Ok((out, Stripped { path: format!("{DATA}{path}"), fields, what }))
}

/// A URL with its user, password and query left out (`https://h/p?key=x` -> `https://h/p`): an address an owner
/// typed may carry an API key.
fn bare_url(u: &str) -> String {
    let (scheme, rest) = match u.split_once("://") {
        Some((s, r)) => (format!("{s}://"), r),
        None => (String::new(), u),
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    format!("{scheme}{host}{path}")
}

/// Blanks the secrets of the database's settings (`key -> value`): the MQTT broker's password, and the user, password
/// and query of the addresses an owner typed. Returns what was blanked.
pub fn strip_settings(settings: &mut Value) -> Vec<Stripped> {
    let mut out = Vec::new();
    let mut fields = Vec::new();
    // the MQTT setting is stored flat (its settings and the pages' own fields side by side): `/mqtt/password`; the
    // nested place is looked at too
    set_if(settings, "/mqtt/password", Value::Null, &mut fields, "mqtt.password");
    set_if(settings, "/mqtt/settings/password", Value::Null, &mut fields, "mqtt.settings.password");
    if !fields.is_empty() {
        out.push(Stripped { path: SETTINGS.into(), fields, what: "MQTT publishing: the broker's password".into() });
    }
    // the built-in MQTT broker: its logins (their password hashes) left out and the broker off, as every integration
    let mut fields = Vec::new();
    set_if(settings, "/mqtt_broker/logins", json!([]), &mut fields, "mqtt_broker.logins");
    set_if(settings, "/mqtt_broker/enabled", json!(false), &mut fields, "mqtt_broker.enabled");
    if !fields.is_empty() {
        out.push(Stripped {
            path: SETTINGS.into(),
            fields,
            what: "the built-in MQTT broker: its logins (add them again) and turned off".into(),
        });
    }
    // car control's pairings: of no use without the command key, which stays (and what a VIN's hash tells is the VIN)
    if settings.as_object_mut().is_some_and(|o| o.remove("car_control_pairing").is_some()) {
        out.push(Stripped {
            path: SETTINGS.into(),
            fields: vec!["car_control_pairing".into()],
            what: "car control: the cars paired with a Sentry USB (pair them again)".into(),
        });
    }
    let mut fields = Vec::new();
    for (ptr, name) in [
        ("/server/geocode/url", "server.geocode.url"),
        ("/server/tiles/online_url", "server.tiles.online_url"),
        ("/mqtt/ha_url", "mqtt.ha_url"),
    ] {
        if let Some(Value::String(s)) = settings.pointer_mut(ptr) {
            let bare = bare_url(s);
            if bare != *s {
                *s = bare;
                fields.push(name.to_string());
            }
        }
    }
    if !fields.is_empty() {
        out.push(Stripped {
            path: SETTINGS.into(),
            fields,
            what: "the addresses typed in Settings: the parts after `?` (an API key there, say)".into(),
        });
    }
    out
}

/// What the caller reads in the snapshot's pause: the database's settings and key/value store ([`LogicalOut`]).
pub trait Logical {
    fn write(&self, out: &mut LogicalOut) -> Result<(), Error>;
}

/// Where a [`Logical`] writes: sealed into the snapshot's folder, never in the clear.
pub struct LogicalOut<'a> {
    dir: PathBuf,
    hid: String,
    vault: &'a Vault,
    settings: Option<Value>,
    kv: Option<vault::SealWriter<BufWriter<File>>>,
    kv_len: u64,
    /// Key/value entries of VIN tags left out.
    vin_tags: u64,
    /// The namespaces the caller leaves out, and why.
    left: Vec<Stripped>,
}

/// A key/value key that holds VIN tags (`car/<id>/vin_tags`).
pub fn is_vin_tags(key: &str) -> bool {
    key.ends_with("/vin_tags")
}

/// What the manifest's `stripped` says of the VIN tags.
pub const VIN_TAGS_NOTE: &str =
    "VIN tags are re-made on the new server (keyed with the old server's own key, they match nothing there)";

fn piece(out: &mut (impl Write + ?Sized), b: &[u8]) -> io::Result<u64> {
    let n = u32::try_from(b.len()).map_err(|_| io::Error::other("a piece too long"))?;
    out.write_all(&n.to_be_bytes())?;
    out.write_all(b)?;
    Ok(4 + b.len() as u64)
}

impl LogicalOut<'_> {
    /// The database's settings, `key -> value` (their secrets are blanked here).
    pub fn settings(&mut self, settings: Value) {
        self.settings = Some(settings);
    }

    /// Says in the manifest that the entries of a namespace are not in the file.
    pub fn leave(&mut self, ns: &str, what: &str) {
        self.left.push(Stripped { path: KV.into(), fields: vec![ns.into()], what: what.into() });
    }

    /// One entry of the database's key/value store.
    pub fn kv(&mut self, ns: &str, key: &str, value: &[u8]) -> Result<(), Error> {
        // the VIN tags imports brought: keyed with this server's own key, made again on the new server
        if is_vin_tags(key) {
            self.vin_tags += 1;
            return Ok(());
        }
        if self.kv.is_none() {
            let label = format!("{SNAPSHOTS}/{}/{LOGICAL}/kv.sealed", self.hid);
            let f = create_private(&self.dir.join(LOGICAL).join("kv.sealed"))?;
            self.kv = Some(self.vault.seal_writer(&label, BufWriter::with_capacity(1 << 16, f))?);
        }
        let Some(w) = self.kv.as_mut() else { return Ok(()) };
        self.kv_len += piece(w, ns.as_bytes())? + piece(w, key.as_bytes())? + piece(w, value)?;
        Ok(())
    }
}

/// A member of the archive, as the snapshot's list keeps it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Member {
    /// Its name in the archive.
    name: String,
    /// `sealed`, `records`, `plain` (data files) or `logical`.
    kind: String,
    /// Where its bytes come from.
    src: Src,
    len: u64,
    mtime_us: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Src {
    /// A file of the snapshot, by its path under the data folder.
    Snap(String),
    /// A sealed file of the snapshot's folder, by its path there.
    Own(String),
}

/// What a plain snapshot's plan file holds.
#[derive(Clone, Serialize, Deserialize)]
struct PlainPlan {
    v: u32,
    id: String,
    app: String,
    made_ms: u64,
    files: u64,
    bytes: u64,
    size: u64,
    members: u64,
    readme: String,
    manifest: String,
    skipped: Vec<(String, String)>,
    skip_count: u64,
}

/// A snapshot for a plain export (removed when dropped, unless kept).
pub struct PlainSnapshot {
    dir: PathBuf,
    plan: PlainPlan,
    skips: Skips,
    keep: AtomicBool,
    _lock: File,
}

impl Drop for PlainSnapshot {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::SeqCst) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// The words of `README.txt`.
fn readme(app: &str, made_ms: u64) -> String {
    format!(
        "Sentry Mate: an export without encryption ({KIND})\n\
         Made by Sentry Mate {app} on {} (UTC).\n\
         \n\
         KEEP THIS FILE PRIVATE. It holds your cars' history: where they drove, parked and charged, their places\n\
         (home, work), the logbook, the CAN logs, the imports and the audit log. Nothing in it is encrypted: anyone\n\
         who has the file can read all of that.\n\
         \n\
         It holds no password, token or key: account passwords and two-step secrets, sign-in sessions, the Tesla,\n\
         TeslaFi and TeslaMate tokens and passwords, the MQTT password, the CAN Bridge upload tokens, the files\n\
         uploaded to import (a TeslaMate backup holds TeslaMate's own Tesla tokens) and the server's own keys were\n\
         left out (manifest.json, `left_out` and `stripped`, says what and why).\n\
         \n\
         To use it: install Sentry Mate on a new server, open its first page and choose \"Restore from an export\n\
         file\". It asks for no recovery key; you make the admin account there. The other accounts come across with\n\
         \"password needed\": set their passwords in Settings, Accounts. The integrations come across turned off; add\n\
         their tokens and passwords again (the server lists them). Make new upload tokens for the CAN Bridge.\n\
         \n\
         What is inside: data/ is the server's data folder, each file opened (see manifest.json, `layout`);\n\
         logical/ holds the database's settings and key/value store as what they mean. Any tar program opens it.\n\
         \n\
         A CAN log that was trimmed (Settings, trimming old CAN logs) starts with a note of what it was, before the\n\
         xz data: \"SMTRIM1\", a line feed, the note's length (4 bytes, the lowest first) and the note (JSON). Xz\n\
         tools don't open such a file as it is; Sentry Mate's restore does.\n",
        day_of(made_ms)
    )
}

/// The members' bytes in the archive's order, for [`PlainSnapshot::write_from`].
struct Gen<'a> {
    snap: &'a PlainSnapshot,
    vault: &'a Vault,
}

/// A writer that passes over the first `skip` bytes and stops after `left` (`None`: no end).
struct Window<'a> {
    out: &'a mut dyn Write,
    skip: u64,
    left: Option<u64>,
    written: u64,
    started: bool,
}

const STOP: &str = "the window is full";

impl Window<'_> {
    /// The first piece written starts at `pos`: the bytes before `from` of it are passed over.
    fn start(&mut self, from: u64, pos: u64) {
        if !self.started {
            self.started = true;
            self.skip = from.saturating_sub(pos);
        }
    }
}

impl Write for Window<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let mut take = b;
        if self.skip > 0 {
            let n = self.skip.min(take.len() as u64) as usize;
            self.skip -= n as u64;
            take = &take[n..];
        }
        if let Some(l) = self.left {
            if l == 0 && !take.is_empty() {
                return Err(io::Error::other(STOP));
            }
            take = &take[..(l.min(take.len() as u64) as usize)];
        }
        if !take.is_empty() {
            self.out.write_all(take)?;
            self.written += take.len() as u64;
            if let Some(l) = &mut self.left {
                *l -= take.len() as u64;
            }
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn is_stop(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Other && e.to_string() == STOP
}

/// Counts and hashes what passes.
struct Tally {
    n: u64,
    h: Sha256,
}

impl Write for Tally {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.n += b.len() as u64;
        self.h.update(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Copies `src` to `out` a MiB at a time, telling `watch` (when given) and stopping once it is cancelled.
fn pump(src: &mut impl Read, out: &mut dyn Write, watch: Option<&Watch>) -> io::Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if watch.is_some_and(Watch::cancelled) {
            return Err(io::Error::other("cancelled"));
        }
        let got = crate::export::read_up_to(src, &mut buf)?;
        if got == 0 {
            return Ok(());
        }
        out.write_all(&buf[..got])?;
        if let Some(w) = watch {
            w.step(0, got as u64);
        }
    }
}

/// Writes a member's bytes from the snapshot folder `dir` (`hid` its name).
fn content(
    vault: &Vault,
    dir: &Path,
    hid: &str,
    kind: &str,
    src: &Src,
    out: &mut dyn Write,
    watch: Option<&Watch>,
) -> io::Result<()> {
    match src {
        Src::Own(rel) => {
            let p = dir.join(rel);
            let f = File::open(&p)?;
            let len = f.metadata()?.len();
            let label = format!("{SNAPSHOTS}/{hid}/{rel}");
            let mut r =
                vault.open_reader(&label, BufReader::with_capacity(1 << 16, f), len).map_err(io::Error::other)?;
            pump(&mut r, out, watch)
        }
        Src::Snap(path) => {
            let p = dir.join(FILES).join(path);
            match kind {
                "plain" => pump(&mut File::open(&p)?, out, watch),
                "sealed" => {
                    let f = File::open(&p)?;
                    let len = f.metadata()?.len();
                    let mut r = vault
                        .open_reader(&label_of(path), BufReader::with_capacity(1 << 16, f), len)
                        .map_err(io::Error::other)?;
                    pump(&mut r, out, watch)
                }
                "records" => {
                    let mut r = vault.records_read(&p, &label_of(path)).map_err(io::Error::other)?;
                    r.read_all(|rec| {
                        if watch.is_some_and(Watch::cancelled) {
                            return Err(io::Error::other("cancelled"));
                        }
                        piece(out, rec)?;
                        if let Some(w) = watch {
                            w.step(0, rec.len() as u64 + 4);
                        }
                        Ok(())
                    })
                }
                k => Err(io::Error::other(format!("a member of an unknown kind {k}"))),
            }
        }
    }
}

impl Gen<'_> {
    fn members(&self) -> io::Result<impl Iterator<Item = io::Result<Member>> + use<'_>> {
        let p = self.snap.dir.join(MEMBERS);
        let f = File::open(&p)?;
        let len = f.metadata()?.len();
        let label = format!("{SNAPSHOTS}/{}/{MEMBERS}", self.snap.plan.id);
        let r = self.vault.open_reader(&label, BufReader::with_capacity(1 << 16, f), len).map_err(io::Error::other)?;
        Ok(BufReader::new(r).lines().map(|l| {
            let l = l?;
            serde_json::from_str::<Member>(&l).map_err(|e| io::Error::other(e.to_string()))
        }))
    }

    /// Writes the archive from byte `from` on into `out`.
    fn write(&self, from: u64, out: &mut Window<'_>) -> io::Result<()> {
        let plan = &self.snap.plan;
        let mut pos = 0u64;
        let made = plan.made_ms * 1000;
        let fixed = [(README, plan.readme.as_bytes()), (MANIFEST, plan.manifest.as_bytes())];
        for (name, body) in fixed {
            let mut m = tar::header(name, body.len() as u64, made, None, "");
            m.extend_from_slice(body);
            m.resize(m.len() + (tar::padded(body.len() as u64) - body.len() as u64) as usize, 0);
            if pos + m.len() as u64 > from {
                out.start(from, pos);
                out.write_all(&m)?;
            }
            pos += m.len() as u64;
        }
        for m in self.members()? {
            let m = m?;
            let head = tar::header(&m.name, m.len, m.mtime_us, Some(&m.kind), &m.sha256);
            let whole = head.len() as u64 + tar::padded(m.len);
            if pos + whole <= from {
                pos += whole;
                continue;
            }
            out.start(from, pos);
            out.write_all(&head)?;
            let mut t = Tally { n: 0, h: Sha256::new() };
            {
                let mut both = Both { a: out, b: &mut t };
                content(self.vault, &self.snap.dir, &plan.id, &m.kind, &m.src, &mut both, None)?;
            }
            if t.n != m.len {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{} changed in the snapshot", m.name),
                ));
            }
            out.write_all(&vec![0u8; (tar::padded(m.len) - m.len) as usize])?;
            pos += whole;
        }
        out.start(from, pos);
        out.write_all(&[0u8; tar::END as usize])?;
        Ok(())
    }
}

/// Writes to two writers.
struct Both<'a, 'b> {
    a: &'a mut Window<'b>,
    b: &'a mut Tally,
}

impl Write for Both<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.b.write_all(buf)?;
        self.a.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.a.flush()
    }
}

/// The manifest's description of the archive's parts.
fn layout() -> Value {
    json!({
        "README.txt": "what this file is, in words",
        "manifest.json": "this list",
        "logical/settings.json": "the database's settings, key -> value, secrets blank",
        "logical/kv.records": "the database's key/value store: each entry three pieces (namespace, key, value), each a 4-byte big-endian length and its bytes",
        "data/": "the data folder's files at their paths, opened; each member's pax header says SENTRYMATE.kind and SENTRYMATE.sha256",
        "kinds": {
            "sealed": "a file the server keeps sealed whole: here its plaintext",
            "records": "a file the server keeps growing a record at a time: here each record as a 4-byte big-endian length and its bytes",
            "plain": "a file the server keeps as it is (a certificate, an empty marker)",
            "logical": "made for this file from the database (logical/)",
        },
    })
}

impl PlainSnapshot {
    /// Takes the snapshot (as [`crate::Snapshot::make_watched`] does: counting, waiting, collecting, with `logical`
    /// read in the pause), then reads every member once (decrypting) for its length and SHA-256.
    #[allow(clippy::too_many_arguments)]
    pub fn make_watched(
        data: &Path,
        vault: &Vault,
        gate: &gate::Gate,
        app: &str,
        wait: Duration,
        watch: &Watch,
        logical: &dyn Logical,
    ) -> Result<PlainSnapshot, Error> {
        crate::no_removal(data)?;
        watch.begin(Phase::Counting, 0, 0);
        let counts = count(data, watch)?;
        remove_unused_snapshots(data);
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
        let hid = hex::encode(id);
        let dir = data.join(SNAPSHOTS).join(&hid);
        std::fs::create_dir_all(dir.join(FILES))?;
        std::fs::create_dir_all(dir.join(LOGICAL))?;
        std::fs::create_dir_all(dir.join(STRIPPED))?;
        let Some(lock) = lock_snapshot(&dir)? else {
            return Err(Error::Io(io::Error::other("a new snapshot's lock is held")));
        };
        match make(data, &dir, &hid, vault, gate, app, wait, watch, counts, logical) {
            Ok((plan, skips)) => Ok(PlainSnapshot { dir, plan, skips, keep: AtomicBool::new(false), _lock: lock }),
            Err(e) => {
                drop(lock);
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    /// Opens a kept plain snapshot again (after a restart). `None`: `hid` is not a plain snapshot.
    pub fn reopen(data: &Path, vault: &Vault, hid: &str) -> Result<Option<PlainSnapshot>, Error> {
        let bad = |m: &str| Error::Malformed(m.to_string());
        if hid.len() != 32 || hex::decode(hid).is_err() {
            return Err(bad("not a snapshot's name"));
        }
        let dir = data.join(SNAPSHOTS).join(hid);
        if !dir.join(PLAN).is_file() {
            return Ok(None);
        }
        let Some(lock) = lock_snapshot(&dir)? else {
            return Err(bad("the snapshot is in use"));
        };
        let plan = vault
            .read_file(&dir.join(PLAN), &format!("{SNAPSHOTS}/{hid}/{PLAN}"))?
            .ok_or_else(|| bad("a snapshot that was not finished"))?;
        let plan: PlainPlan = serde_json::from_slice(&plan).map_err(|e| Error::Malformed(e.to_string()))?;
        if plan.id != hid || plan.v != 1 {
            return Err(bad("a snapshot of an older make"));
        }
        let mut skips = Skips::default();
        for (path, why) in &plan.skipped {
            skips.add(path.clone(), crate::tree::why_of(why));
        }
        skips.count = skips.count.max(plan.skip_count);
        Ok(Some(PlainSnapshot { dir, plan, skips, keep: AtomicBool::new(false), _lock: lock }))
    }

    /// Kept when dropped (a ready file that outlives a restart), as [`crate::Snapshot::keep_on_drop`].
    pub fn keep_on_drop(&self, keep: bool) -> io::Result<()> {
        if keep {
            std::fs::write(self.dir.join(KEEP), b"")?;
        } else if let Err(e) = std::fs::remove_file(self.dir.join(KEEP))
            && e.kind() != io::ErrorKind::NotFound
        {
            self.keep.store(false, Ordering::SeqCst);
            return Err(e);
        }
        self.keep.store(keep, Ordering::SeqCst);
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.plan.id
    }

    pub fn size(&self) -> u64 {
        self.plan.size
    }

    /// The data files carried.
    pub fn files(&self) -> u64 {
        self.plan.files
    }

    /// Their bytes, opened (and the logical parts').
    pub fn bytes(&self) -> u64 {
        self.plan.bytes
    }

    pub fn made_ms(&self) -> u64 {
        self.plan.made_ms
    }

    pub fn skips(&self) -> &Skips {
        &self.skips
    }

    /// The manifest (JSON text), as the file carries it.
    pub fn manifest(&self) -> &str {
        &self.plan.manifest
    }

    /// `sentry-mate-2026-11-17-plain.tar`.
    pub fn file_name(&self) -> String {
        format!("sentry-mate-{}-plain.tar", day_of(self.plan.made_ms))
    }

    /// Writes the file from byte `from` on, `len` bytes at most (`None`: to the end), into `out`. Returns how many.
    pub fn write_from(&self, vault: &Vault, from: u64, len: Option<u64>, out: &mut dyn Write) -> Result<u64, Error> {
        let from = from.min(self.plan.size);
        let mut w = Window { out, skip: 0, left: len, written: 0, started: false };
        let r = Gen { snap: self, vault }.write(from, &mut w);
        match r {
            Ok(()) => {}
            Err(e) if is_stop(&e) => return Ok(w.written),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(Error::Changed(e.to_string())),
            Err(e) => return Err(Error::Io(e)),
        }
        w.flush()?;
        if len.is_none() && w.written != self.plan.size - from {
            return Err(Error::Changed("the export came out at another length".into()));
        }
        Ok(w.written)
    }

    /// The file's SHA-256 (hex), reading it once, telling `watch` (phase checking).
    pub fn sha256(&self, vault: &Vault, watch: &Watch) -> Result<String, Error> {
        watch.begin(Phase::Checking, 0, self.plan.size);
        struct Hashing<'a> {
            h: Sha256,
            watch: &'a Watch,
        }
        impl Write for Hashing<'_> {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                if self.watch.cancelled() {
                    return Err(io::Error::other("cancelled"));
                }
                self.h.update(b);
                self.watch.step(0, b.len() as u64);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut h = Hashing { h: Sha256::new(), watch };
        match self.write_from(vault, 0, None, &mut h) {
            Ok(_) => {}
            Err(_) if watch.cancelled() => return Err(Error::Cancelled),
            Err(e) => return Err(e),
        }
        Ok(hex::encode(h.h.finalize()))
    }
}

/// Whether a file the server keeps as it is starts like one of its own sealed or packed formats (`SM` and two to four
/// capitals: `SMENC`, `SMPRT`, `SMKPK`, `SMDB`...): carried as it is, it would be the old server's ciphertext.
fn server_format(p: &Path) -> bool {
    let mut head = [0u8; 6];
    let n = File::open(p).and_then(|mut f| crate::export::read_up_to(&mut f, &mut head)).unwrap_or(0);
    n >= 4 && head.starts_with(b"SM") && head[2..4].iter().all(u8::is_ascii_uppercase)
}

fn e_path(_e: &Error, src: &Src) -> String {
    match src {
        Src::Snap(p) | Src::Own(p) => p.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn make(
    data: &Path,
    dir: &Path,
    hid: &str,
    vault: &Vault,
    gate: &gate::Gate,
    app: &str,
    wait: Duration,
    watch: &Watch,
    counts: (u64, u64),
    logical: &dyn Logical,
) -> Result<(PlainPlan, Skips), Error> {
    let mut lo = LogicalOut {
        dir: dir.to_path_buf(),
        hid: hid.to_string(),
        vault,
        settings: None,
        kv: None,
        kv_len: 0,
        vin_tags: 0,
        left: Vec::new(),
    };
    let mut failed = None;
    let c = collect(data, dir, hid, vault, gate, wait, watch, counts, true, &mut || {
        if let Err(e) = logical.write(&mut lo) {
            failed = Some(e.to_string());
        }
        Ok(())
    })?;
    if let Some(e) = failed {
        return Err(Error::Malformed(format!("the database's settings and store didn't read: {e}")));
    }
    let mut skips = c.skips;
    // the logical parts: sealed in the snapshot's folder
    let mut stripped: Vec<Stripped> = Vec::new();
    let settings_rel = format!("{LOGICAL}/settings.sealed");
    let mut settings = lo.settings.take().unwrap_or_else(|| json!({}));
    stripped.extend(strip_settings(&mut settings));
    stripped.append(&mut lo.left);
    let settings = serde_json::to_vec_pretty(&settings).map_err(|e| Error::Malformed(e.to_string()))?;
    vault.write_file(&dir.join(&settings_rel), &format!("{SNAPSHOTS}/{hid}/{settings_rel}"), &settings)?;
    let kv_rel = format!("{LOGICAL}/kv.sealed");
    match lo.kv.take() {
        Some(w) => w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?,
        None => vault.write_file(&dir.join(&kv_rel), &format!("{SNAPSHOTS}/{hid}/{kv_rel}"), b"")?,
    }
    // the list of members, each read once for its length and SHA-256
    watch.begin(Phase::Decrypting, c.files, c.bytes);
    let mlabel = format!("{SNAPSHOTS}/{hid}/{MEMBERS}");
    let mf = create_private(&dir.join(MEMBERS))?;
    let mut mw = vault.seal_writer(&mlabel, BufWriter::with_capacity(1 << 16, mf))?;
    let mut left_out: BTreeMap<Out, u64> = BTreeMap::new();
    let mut unknown: Vec<String> = Vec::new();
    let mut damaged: Vec<String> = Vec::new();
    let mut not_opened: Vec<String> = Vec::new();
    let (mut files, mut bytes, mut members, mut size) = (0u64, 0u64, 0u64, 0u64);
    let mut add = |m: &Member, mw: &mut vault::SealWriter<BufWriter<File>>| -> Result<(), Error> {
        let line = serde_json::to_string(m).map_err(|e| Error::Malformed(e.to_string()))?;
        mw.write_all(line.as_bytes())?;
        mw.write_all(b"\n")?;
        size += tar::header_len(&m.name, m.len, m.mtime_us, Some(&m.kind)) + tar::padded(m.len);
        bytes += m.len;
        members += 1;
        Ok(())
    };
    let tally = |kind: &str, src: &Src| -> Result<(u64, String), Error> {
        let mut t = Tally { n: 0, h: Sha256::new() };
        content(vault, dir, hid, kind, src, &mut t, Some(watch))
            .map_err(|e| if watch.cancelled() { Error::Cancelled } else { Error::Io(e) })?;
        Ok((t.n, hex::encode(t.h.finalize())))
    };
    let made_us = c.made_ms * 1000;
    for (name, rel) in [(SETTINGS, settings_rel), (KV, kv_rel)] {
        let src = Src::Own(rel);
        let (n, sha) = tally("logical", &src)?;
        let m = Member { name: name.into(), kind: "logical".into(), src, len: n, mtime_us: made_us, sha256: sha };
        add(&m, &mut mw)?;
    }
    let mut entries = open_entries(vault, dir, hid)?;
    let mut n_strip = 0u64;
    while let Some(e) = Entry::read_from(&mut entries)? {
        watch.check()?;
        let kind = match e.kind {
            Kind::Sealed => "sealed",
            Kind::Records => "records",
            Kind::Plain => "plain",
        };
        let src = match rule(&e.path) {
            Rule::Leave(out) => {
                *left_out.entry(out).or_default() += 1;
                if out == Out::Unknown && unknown.len() < 100 {
                    unknown.push(e.path.clone());
                }
                watch.step(1, e.len);
                continue;
            }
            Rule::Keep if e.kind == Kind::Plain && server_format(&dir.join(FILES).join(&e.path)) => {
                *left_out.entry(Out::NotOpened).or_default() += 1;
                if not_opened.len() < 100 {
                    not_opened.push(e.path.clone());
                }
                watch.step(1, e.len);
                continue;
            }
            Rule::Keep => Src::Snap(e.path.clone()),
            Rule::Strip(which) => {
                if e.kind != Kind::Sealed {
                    *left_out.entry(Out::Unknown).or_default() += 1;
                    unknown.push(e.path.clone());
                    continue;
                }
                let f = dir.join(FILES).join(&e.path);
                let opened = vault
                    .read_file(&f, &label_of(&e.path))
                    .map_err(Error::from)
                    .and_then(|p| p.ok_or_else(|| Error::Changed(e.path.clone())))
                    .and_then(|p| strip(which, &e.path, &p));
                let (out, s) = match opened {
                    Ok(x) => x,
                    Err(err) => {
                        tracing::warn!("plain export: {} is left out, it doesn't open: {err}", e.path);
                        *left_out.entry(Out::Damaged).or_default() += 1;
                        damaged.push(e.path.clone());
                        continue;
                    }
                };
                let rel = format!("{STRIPPED}/{n_strip}.sealed");
                n_strip += 1;
                vault.write_file(&dir.join(&rel), &format!("{SNAPSHOTS}/{hid}/{rel}"), &out)?;
                stripped.push(s);
                Src::Own(rel)
            }
        };
        let k = if matches!(src, Src::Own(_)) { "sealed" } else { kind };
        let (n, sha) = match tally(k, &src) {
            Ok(t) => t,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                tracing::warn!("plain export: {} is left out, it doesn't open: {e}", e_path(&e, &src));
                *left_out.entry(Out::Damaged).or_default() += 1;
                if damaged.len() < 100 {
                    damaged.push(match &src {
                        Src::Snap(p) => p.clone(),
                        Src::Own(_) => e.to_string(),
                    });
                }
                continue;
            }
        };
        watch.step(1, 0);
        add(
            &Member {
                name: format!("{DATA}{}", e.path),
                kind: k.into(),
                src,
                len: n,
                mtime_us: e.mtime_us,
                sha256: sha,
            },
            &mut mw,
        )?;
        files += 1;
    }
    mw.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    // what the owner adds again after a restore
    let wall_connectors = format!("{DATA}wall-connector/connectors.json");
    let mut add_again: Vec<String> = stripped
        .iter()
        .filter(|s| !s.fields.is_empty() || s.path != SETTINGS)
        // (nothing to add: the server reads the serial numbers again by itself)
        .filter(|s| s.path != wall_connectors)
        .map(|s| s.what.clone())
        .collect();
    if left_out.contains_key(&Out::AccountSecrets) {
        add_again.push("the accounts' passwords: the first admin is made at the restore, the others need a new password (Settings, Accounts), and two-step sign-in is set up again".into());
    }
    if left_out.contains_key(&Out::UploadTokens) {
        add_again.push("the CAN Bridge upload tokens: make new ones in Settings, Cars, and put them in the app with the new server's certificate SHA-256".into());
    }
    // (counted in `left_out`: `unknown` names the first hundred)
    if let Some(n) = left_out.get(&Out::Unknown) {
        add_again.push(format!("what {n} file(s) this version does not know held: `unknown` lists them"));
    }
    add_again.dedup();
    let tags_in_files = stripped.iter().any(|s| s.fields.iter().any(|f| f.ends_with("vin_tag")));
    if lo.vin_tags > 0 || tags_in_files {
        stripped.push(Stripped {
            path: KV.into(),
            fields: vec!["*/vin_tags".into(), "account.cars[].vin_tag".into()],
            what: VIN_TAGS_NOTE.into(),
        });
    }
    let readme = readme(app, c.made_ms);
    let lo_json: Vec<Value> = left_out
        .iter()
        .map(|(o, n)| {
            let (what, why) = o.words();
            json!({ "what": what, "files": n, "why": why })
        })
        .collect();
    let mut manifest_v = json!({
        "format": FORMAT_NAME,
        "format_version": FORMAT_VERSION,
        "kind": KIND,
        "app": app,
        "data_format": crate::DATA_FORMAT,
        "id": hid,
        "made_ms": c.made_ms,
        "made": day_of(c.made_ms),
        "files": files,
        "members": members,
        "bytes": bytes,
        "size": 0,
        "left_out": lo_json,
        "stripped": stripped,
        "unknown": unknown,
        "damaged": damaged,
        "not_opened": not_opened,
        "add_again": add_again,
        "layout": layout(),
        "private": "This file holds the cars' history and places, unencrypted: keep it private.",
    });
    // the manifest holds the size, which holds the manifest's length: a few rounds settle it
    let fixed = |m: &str| {
        let made = c.made_ms * 1000;
        tar::header_len(README, readme.len() as u64, made, None)
            + tar::padded(readme.len() as u64)
            + tar::header_len(MANIFEST, m.len() as u64, made, None)
            + tar::padded(m.len() as u64)
            + tar::END
    };
    let mut text = String::new();
    for _ in 0..8 {
        text = serde_json::to_string_pretty(&manifest_v).map_err(|e| Error::Malformed(e.to_string()))?;
        let total = size + fixed(&text);
        if manifest_v["size"] == json!(total) {
            break;
        }
        manifest_v["size"] = json!(total);
    }
    let total = size + fixed(&text);
    if manifest_v["size"] != json!(total) {
        return Err(Error::Malformed("the plain export's size doesn't settle".into()));
    }
    skips.count = skips.count.max(skips.named.len() as u64);
    let plan = PlainPlan {
        v: 1,
        id: hid.to_string(),
        app: app.to_string(),
        made_ms: c.made_ms,
        files,
        bytes,
        size: total,
        members,
        readme,
        manifest: text,
        skipped: skips.named.iter().map(|k| (k.path.clone(), k.why.to_string())).collect(),
        skip_count: skips.count,
    };
    let pj = serde_json::to_vec(&plan).map_err(|e| Error::Malformed(e.to_string()))?;
    vault.write_file(&dir.join(PLAN), &format!("{SNAPSHOTS}/{hid}/{PLAN}"), &pj)?;
    watch.begin(Phase::Done, files, bytes);
    Ok((plan, skips))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn labels_and_rules() {
        assert_eq!(label_of("accounts/account-3.sealed"), "accounts/3");
        assert_eq!(label_of("accounts/cars-3.sealed"), "accounts/3/cars");
        assert_eq!(label_of("audit/2026-11.0001.log"), "audit/2026-11.0001");
        assert_eq!(label_of("can/k1/quarantine/x.log.xz"), "can/k1/x.log.xz");
        assert_eq!(label_of("db/cars/1/drives.snap"), "db/cars/1/drives.snap");
        assert_eq!(rule("accounts/account-1.sealed"), Rule::Leave(Out::AccountSecrets));
        assert_eq!(rule("accounts/cars-1.sealed"), Rule::Keep);
        assert_eq!(rule("accounts/cars-1.sealed.unlisted-1794830400000"), Rule::Leave(Out::AccountSecrets));
        assert_eq!(rule("tls/key.sealed"), Rule::Leave(Out::Tls));
        assert_eq!(rule("tokens/ab.json"), Rule::Leave(Out::UploadTokens));
        assert_eq!(rule("db/kv/names.key"), Rule::Leave(Out::KvFiles));
        assert_eq!(rule("db/settings.log"), Rule::Leave(Out::SettingsFiles));
        assert_eq!(rule("db/places.snap"), Rule::Keep);
        assert_eq!(rule("app-logs/k1/2026-12-16.0001.log"), Rule::Keep);
        assert_eq!(label_of("app-logs/k1/2026-12-16.0001.log"), "app-logs/k1/2026-12-16.0001.log");
        let link = "link/k1/2026-12-16.0001.log";
        assert_eq!((rule(link), label_of(link).as_str()), (Rule::Keep, link));
        for f in ["2026-12-19.0001.archiveloop.log.part", "state.sealed"] {
            let path = format!("pi-logs/c1/0123456789abcdef/{f}");
            assert_eq!((rule(&path), label_of(&path)), (Rule::Keep, path.clone()));
        }
        assert_eq!(rule("tesla/accounts/ta1.json"), Rule::Strip(Strip::Tesla));
        assert_eq!(rule("wall-connector/connectors.json"), Rule::Strip(Strip::WallConnector));
        assert_eq!(rule("wall-connector/sessions/wc1.json"), Rule::Keep);
        assert_eq!(rule("web/live-streams.sealed"), Rule::Keep);
        assert_eq!(label_of("web/live-streams.sealed"), "web/live-streams");
        assert_eq!(rule("web/live-links.sealed"), Rule::Leave(Out::LiveLinks));
        assert_eq!(rule("something-new/x"), Rule::Leave(Out::Unknown));
    }

    #[test]
    fn a_wall_connector_goes_without_its_serial_number() {
        let t = br#"{"items":[{"id":"w1","identity":{"serial_number":"MADEUP1","firmware":"1.2"}},{"id":"w2","identity":{"serial_number":"MADEUP2"}},{"id":"w3"}]}"#;
        let (out, s) = strip(Strip::WallConnector, "wall-connector/connectors.json", t).unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert!(!v.to_string().contains("MADEUP"), "{v}");
        assert_eq!(v["items"][0]["identity"]["firmware"], "1.2");
        assert_eq!(v["items"][2]["id"], "w3");
        assert_eq!(s.fields, ["items[].identity.serial_number"]);
    }

    #[test]
    fn stripping_blanks_the_secrets() {
        let t = br#"{"account":{"label":"Family"},"tokens":{"refresh":"made-up-refresh","access":"made-up-access","access_expires_ms":5},"pacing":{}}"#;
        let (out, s) = strip(Strip::Tesla, "tesla/accounts/ta1.json", t).unwrap();
        let o = String::from_utf8(out).unwrap();
        assert!(!o.contains("made-up"), "{o}");
        assert_eq!(s.fields, ["tokens.refresh", "tokens.access", "tokens.access_expires_ms"]);
        let mut set = json!({ "mqtt": { "settings": { "password": "made-up-pw", "enabled": true },
                                         "ha_url": "https://user:pw@192.0.2.5/ha?token=made-up" },
                              "server": { "geocode": { "url": "https://geo.example/api?key=made-up" } },
                              "mqtt_broker": { "enabled": true, "version": 3,
                                               "logins": [{ "id": "b1", "password_sha256": "made-up-hash" }] },
                              "car_control_pairing": { "cars": { "c1": { "paired": { "vin_h": "made-up-vin-hash" } } } } });
        let s = strip_settings(&mut set);
        assert!(set.get("car_control_pairing").is_none(), "{set}");
        assert!(!set.to_string().contains("made-up"), "{set}");
        assert_eq!(set["mqtt"]["ha_url"], "https://192.0.2.5/ha");
        assert_eq!(
            (set["mqtt_broker"]["enabled"].clone(), set["mqtt_broker"]["logins"].clone()),
            (json!(false), json!([]))
        );
        assert_eq!(set["mqtt_broker"]["version"], 3, "the rest kept");
        assert_eq!(s.len(), 4);
        assert!(s.iter().any(|x| x.fields == ["car_control_pairing"] && x.what.contains("pair them again")));
        let s: Vec<_> = s.into_iter().filter(|x| x.fields != ["car_control_pairing"]).collect();
        assert_eq!(s[1].fields, ["mqtt_broker.logins", "mqtt_broker.enabled"]);
        // a server with no broker set up: nothing of it added
        let mut set = json!({ "server": {} });
        assert!(strip_settings(&mut set).is_empty());
        assert_eq!(set, json!({ "server": {} }));
    }
}
