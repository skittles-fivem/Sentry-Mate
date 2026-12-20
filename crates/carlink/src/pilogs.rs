//! The uploads of the Sentry USB's logs (`docs/sentry-usb-logs.md`): the signed list in front of the packed parts,
//! its schema, and the rules of how far a file is confirmed.
//!
//! The list is the outer object of D.1 with a type of its own, `files`. It is no [`crate::envelope::Kind`]: it
//! never travels over the broker, so no topic may ever carry it.

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::enc::{b64url, b64url_decode, is_car_slug, is_hex_of_len};
use crate::json::{self, uint};
use crate::{envelope, keys};

/// The contract these rules implement, as the vectors name it.
pub const CONTRACT: &str = "docs/sentry-usb-logs.md v1.0 2026-12-19";

/// The longest envelope line, without its line feed.
pub const MAX_ENVELOPE: usize = 65_536;
/// The longest body: the envelope, its line feed and the packed parts.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
/// The longest part, unpacked.
pub const MAX_PART: usize = 1024 * 1024;
/// All parts of one upload together, unpacked.
pub const MAX_UNPACKED: usize = 16 * 1024 * 1024;
/// The most parts of one upload.
pub const MAX_PARTS: usize = 64;
/// So many generations of a file have a mark, the newest. Any other lower one is `old_gen`.
pub const KEPT_GENS: usize = 32;
/// The file names one Pi key may ever use: their marks are kept for good, so there must be an end to them.
pub const MAX_NAMES: usize = 256;

/// The word of [`Refused::Bad`] for a list that names more bytes than section 2 allows. It is answered
/// `413 too_large`, every other word `400 bad_upload` (a line over [`MAX_ENVELOPE`] too).
pub const TOO_LARGE: &str = "too_large";

/// The message type.
const TYPE: &str = "files";

/// What a file is (section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    /// It grows at its end.
    Log,
    /// A small file, written whole each time.
    State,
}

/// One part of an upload: some bytes of one generation of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Part {
    pub name: String,
    pub kind: FileKind,
    /// The file's generation, from 1.
    #[serde(rename = "gen")]
    pub gen_no: u64,
    /// The boot these bytes were written in; `None` when the Pi can't tell.
    pub boot: Option<String>,
    /// The bytes of the generation in this part, `to` not included.
    pub from: u64,
    pub to: u64,
    /// The Pi no longer has bytes that came before these and were not confirmed: of this generation or, when `from`
    /// is 0, of those before it. Never of a state file.
    pub lost: bool,
    /// Of the unpacked bytes, 64 hex.
    pub sha256: String,
    /// The length of its gzip stream in the body.
    pub packed: u64,
}

impl Part {
    /// What [`Marks::take`] looks at. `bad`: its bytes are not what the list says.
    pub fn head(&self, bad: bool) -> PartHead {
        let Part { name, kind, gen_no, from, to, lost, .. } = self.clone();
        PartHead { name, kind, gen_no, from, to, lost, bad }
    }
}

/// The signed list of an upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Upload {
    pub car: String,
    /// The Sentry Mate it is for: the kid of the command key the Pi pinned.
    pub sm_kid: String,
    /// The upload's number, from 1, higher each time.
    pub n: u64,
    /// The Pi's clock, and whether it is set from the network.
    pub at_ms: u64,
    pub synced: bool,
    /// The Pi's boot id now.
    pub boot: String,
    /// Minutes the Pi's local time is ahead of UTC.
    pub tz_min: i32,
    /// The Pi has more to send after this one.
    pub more: bool,
    pub files: Vec<Part>,
}

impl Upload {
    /// Whether it is meant for this car of this Sentry Mate. One Pi key may be pinned for more than one car, each
    /// with an `sm_kid` of its pairing, so the caller asks for each of them. For none of them the answer is
    /// `401 not_paired`, like for a bad signature.
    pub fn is_for(&self, car: &str, sm_kid: &str) -> bool {
        self.car == car && self.sm_kid == sm_kid
    }
}

/// Why an upload is refused as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The envelope or the payload is not as the contract says; the word says what ([`TOO_LARGE`]: a size).
    Bad(&'static str),
    /// Not signed by this key. Never said to the sender in more detail.
    NotPaired,
}

/// A file's name: `^[a-z0-9][a-z0-9._-]{0,63}$` without `..`, so it is safe as the name of a file anywhere.
pub fn valid_name(name: &str) -> bool {
    let small = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.len() <= 64
        && name.bytes().next().is_some_and(small)
        && name.bytes().all(|b| small(b) || matches!(b, b'.' | b'_' | b'-'))
        && !name.contains("..")
}

/// The exact bytes that are signed: `"sentrymate-cmd/v1/files"`, a 0x00 byte, then the payload bytes.
pub fn signed_message(payload: &[u8]) -> Vec<u8> {
    let mut m = format!("sentrymate-cmd/v1/{TYPE}").into_bytes();
    m.push(0);
    m.extend_from_slice(payload);
    m
}

/// The envelope line for a payload, without its line feed.
pub fn seal(key: &SigningKey, payload: &[u8]) -> Vec<u8> {
    let kid = keys::kid(&key.verifying_key().to_bytes());
    let sig = key.sign(&signed_message(payload)).to_bytes();
    envelope::outer(TYPE, &kid, &b64url(payload), &b64url(&sig))
}

/// The outer object, decoded and not verified.
struct Line {
    kid: String,
    payload: Vec<u8>,
    sig: [u8; 64],
}

fn read_line(line: &[u8]) -> Result<Line, Refused> {
    if line.len() > MAX_ENVELOPE {
        return Err(Refused::Bad("too_long"));
    }
    // (JSON allows one between its tokens, but here it ends the line)
    if line.contains(&b'\n') {
        return Err(Refused::Bad("line_feed"));
    }
    let o = envelope::read_outer(line).map_err(|e| Refused::Bad(e.detail()))?;
    if o.t != TYPE {
        return Err(Refused::Bad("t"));
    }
    if !is_hex_of_len(&o.kid, 16) {
        return Err(Refused::Bad("kid"));
    }
    let payload = b64url_decode(&o.p).ok_or(Refused::Bad("p"))?;
    let sig = b64url_decode(&o.sig).and_then(|s| s.try_into().ok()).ok_or(Refused::Bad("sig"))?;
    Ok(Line { kid: o.kid, payload, sig })
}

/// The kid an envelope line names, to find the pairing whose key [`open`] needs. Nothing is verified yet. `None`
/// when the line is no envelope of this type at all; [`open`] refuses those as bad with any key.
pub fn kid_of(line: &[u8]) -> Option<String> {
    read_line(line).ok().map(|l| l.kid)
}

/// Opens an envelope line: its shape, then the kid and the signature (`verify_strict`), and only then the payload,
/// with the sizes it names. The caller goes on in the order of section 3: whether it is for a car of this Sentry Mate
/// ([`Upload::is_for`]), the rate, one at a time, its number, and that the body is as long as the list says.
pub fn open(line: &[u8], kid: &str, key: &VerifyingKey) -> Result<Upload, Refused> {
    let l = read_line(line)?;
    if l.kid != kid {
        return Err(Refused::NotPaired);
    }
    key.verify_strict(&signed_message(&l.payload), &Signature::from_bytes(&l.sig)).map_err(|_| Refused::NotPaired)?;
    let m = json::parse_object(&l.payload).map_err(|e| Refused::Bad(e.code()))?;
    let up = read_upload(&m).map_err(Refused::Bad)?;
    let sum = |size: fn(&Part) -> u64| up.files.iter().fold(0u64, |a, p| a.saturating_add(size(p)));
    let packed = sum(|p| p.packed).saturating_add(line.len() as u64 + 1);
    if up.files.iter().any(|p| p.to - p.from > MAX_PART as u64)
        || sum(|p| p.to - p.from) > MAX_UNPACKED as u64
        || packed > MAX_BODY as u64
    {
        return Err(Refused::Bad(TOO_LARGE));
    }
    Ok(up)
}

/// A field that is there (`null` is as if it were not, D.1).
fn field<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k).filter(|v| !v.is_null())
}

fn text(m: &Map<String, Value>, k: &str, ok: fn(&str) -> bool) -> Option<String> {
    field(m, k).and_then(Value::as_str).filter(|s| ok(s)).map(str::to_string)
}

fn is_boot(s: &str) -> bool {
    is_hex_of_len(s, 32)
}

/// The payload's schema (section 2). The error is the first bad field; unknown keys are ignored.
fn read_upload(m: &Map<String, Value>) -> Result<Upload, &'static str> {
    if field(m, "v").and_then(uint) != Some(1) {
        return Err("v");
    }
    let up = Upload {
        car: text(m, "car", is_car_slug).ok_or("car")?,
        sm_kid: text(m, "sm_kid", |s| is_hex_of_len(s, 16)).ok_or("sm_kid")?,
        n: field(m, "n").and_then(uint).filter(|n| *n >= 1).ok_or("n")?,
        at_ms: field(m, "at_ms").and_then(uint).ok_or("at_ms")?,
        synced: field(m, "synced").and_then(Value::as_bool).ok_or("synced")?,
        boot: text(m, "boot", is_boot).ok_or("boot")?,
        tz_min: field(m, "tz_min")
            .and_then(Value::as_i64)
            .and_then(|z| i32::try_from(z).ok())
            .filter(|z| (-1440..=1440).contains(z))
            .ok_or("tz_min")?,
        more: field(m, "more").and_then(Value::as_bool).ok_or("more")?,
        files: field(m, "files")
            .and_then(Value::as_array)
            .filter(|a| (1..=MAX_PARTS).contains(&a.len()))
            .ok_or("files")?
            .iter()
            .map(|p| p.as_object().ok_or("files").and_then(read_part))
            .collect::<Result<_, _>>()?,
    };
    // (a version of a state file comes whole, in one part)
    let same = |p: &Part| up.files.iter().filter(|o| o.gen_no == p.gen_no && o.name == p.name).count();
    if up.files.iter().any(|p| p.kind == FileKind::State && same(p) > 1) {
        return Err("files.gen");
    }
    Ok(up)
}

fn read_part(m: &Map<String, Value>) -> Result<Part, &'static str> {
    let kind = match field(m, "kind").and_then(Value::as_str) {
        Some("log") => FileKind::Log,
        Some("state") => FileKind::State,
        _ => return Err("files.kind"),
    };
    let from = field(m, "from").and_then(uint).ok_or("files.from")?;
    if kind == FileKind::State && from != 0 {
        return Err("files.from");
    }
    Ok(Part {
        name: text(m, "name", valid_name).ok_or("files.name")?,
        kind,
        gen_no: field(m, "gen").and_then(uint).filter(|g| *g >= 1).ok_or("files.gen")?,
        boot: match field(m, "boot") {
            None => None,
            Some(_) => Some(text(m, "boot", is_boot).ok_or("files.boot")?),
        },
        from,
        to: field(m, "to").and_then(uint).filter(|t| *t > from).ok_or("files.to")?,
        lost: match field(m, "lost") {
            None => false,
            Some(l) => l.as_bool().filter(|l| !l || kind == FileKind::Log).ok_or("files.lost")?,
        },
        sha256: text(m, "sha256", |s| is_hex_of_len(s, 64)).ok_or("files.sha256")?,
        packed: field(m, "packed").and_then(uint).filter(|p| *p >= 1).ok_or("files.packed")?,
    })
}

/// What a part says of its place in the file, and whether its bytes are any good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartHead {
    pub name: String,
    pub kind: FileKind,
    pub gen_no: u64,
    pub from: u64,
    pub to: u64,
    pub lost: bool,
    /// The gzip stream, the length or the `sha256` is wrong.
    pub bad: bool,
}

/// What becomes of a part (section 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Its bytes from this offset on are stored; those before it were held already. `hole`: "some lines are missing
    /// here" is shown before them (the Pi said so, or generations were left out). The answer doesn't say it.
    Ok {
        from: u64,
        hole: bool,
    },
    Duplicate,
    Gap,
    BadPart,
    /// The newest generation known of that name.
    OldGen {
        newest: u64,
    },
}

impl Verdict {
    /// The answer's `code`.
    pub fn code(self) -> &'static str {
        match self {
            Verdict::Ok { .. } => "ok",
            Verdict::Duplicate => "duplicate",
            Verdict::Gap => "gap",
            Verdict::BadPart => "bad_part",
            Verdict::OldGen { .. } => "old_gen",
        }
    }
}

/// What `409 old_upload` says beside its code, so that a Pi that lost its marks can go on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OldUpload {
    /// The highest number accepted.
    pub last_n: u64,
    /// For each file, the newest generation there ever was of it.
    pub gens: BTreeMap<String, u64>,
}

/// What is known of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileMarks {
    /// Of the first part taken. It never changes.
    kind: FileKind,
    /// For each generation, the end of the last byte taken. Never empty.
    gens: BTreeMap<u64, u64>,
}

/// How far the files of one Pi key and one car are confirmed: the rules of sections 3 to 5 with nothing stored, so that
/// both sides can run the same cases. A mark says what was taken, also when those bytes were deleted since.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    last_n: u64,
    files: BTreeMap<String, FileMarks>,
}

impl Marks {
    /// Begins an upload that is answered `200`: that alone uses its number up, so one refused as a whole never comes
    /// here. `Err`: the number is not above the highest one accepted.
    pub fn begin(&mut self, n: u64) -> Result<(), OldUpload> {
        if n <= self.last_n {
            let newest = |f: &FileMarks| f.gens.last_key_value().map(|(g, _)| *g);
            let gens = self.files.iter().filter_map(|(name, f)| Some((name.clone(), newest(f)?))).collect();
            return Err(OldUpload { last_n: self.last_n, gens });
        }
        self.last_n = n;
        // (only now, not as parts are taken: the answer to an upload still tells the mark of each of its generations)
        for f in self.files.values_mut() {
            while f.gens.len() > KEPT_GENS {
                f.gens.pop_first();
            }
        }
        Ok(())
    }

    /// Takes the next part of the upload. A version of a state file is one part from 0 of a generation of its own
    /// ([`open`] sees to that), so it needs no rule of its own.
    pub fn take(&mut self, part: &PartHead) -> Verdict {
        let file = self.files.get(&part.name);
        if file.is_some_and(|f| f.kind != part.kind) || (file.is_none() && self.files.len() >= MAX_NAMES) {
            return Verdict::BadPart;
        }
        let newest = file.and_then(|f| f.gens.last_key_value()).map(|(g, _)| *g);
        let held = file.and_then(|f| f.gens.get(&part.gen_no)).copied();
        // a lower generation nobody here knows may be one a Pi without its marks numbered again: never mixed in
        if let (None, Some(newest)) = (held, newest)
            && part.gen_no < newest
        {
            return Verdict::OldGen { newest };
        }
        if part.bad {
            return Verdict::BadPart;
        }
        let mark = held.unwrap_or(0);
        if part.to <= mark {
            return Verdict::Duplicate;
        }
        if part.from > mark && !part.lost {
            return Verdict::Gap;
        }
        // (of a state file every version is whole, and versions may be left out)
        let before = held.is_none() && (part.lost || newest.is_some_and(|g| part.gen_no.saturating_sub(g) > 1));
        let hole = part.kind == FileKind::Log && (part.from > mark || before);
        let file = self.files.entry(part.name.clone());
        let file = file.or_insert_with(|| FileMarks { kind: part.kind, gens: BTreeMap::new() });
        file.gens.insert(part.gen_no, part.to);
        Verdict::Ok { from: part.from.max(mark), hole }
    }

    /// The end of the last byte taken of a generation, 0 when none was. The answer gives it as it is after the whole
    /// upload.
    pub fn confirmed(&self, name: &str, gen_no: u64) -> u64 {
        self.files.get(name).and_then(|f| f.gens.get(&gen_no)).copied().unwrap_or(0)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pi() -> SigningKey {
        envelope::signing_key(&[7; 32])
    }

    fn kid() -> String {
        keys::kid(&pi().verifying_key().to_bytes())
    }

    fn payload() -> Value {
        json!({"v": 1, "car": "c1", "sm_kid": "0011223344556677", "n": 42, "at_ms": 1_797_700_000_000u64,
               "synced": true, "boot": "0".repeat(32), "tz_min": -360, "more": false,
               "files": [{"name": "archiveloop.log", "kind": "log", "gen": 3, "boot": null, "from": 100, "to": 250,
                          "sha256": "a".repeat(64), "packed": 120}]})
    }

    fn opened(p: &Value) -> Result<Upload, Refused> {
        let line = seal(&pi(), p.to_string().as_bytes());
        open(&line, &kid(), &pi().verifying_key())
    }

    #[test]
    fn a_pi_key_has_so_many_names_and_no_more() {
        let part = |name: String, to: u64| PartHead {
            name,
            kind: FileKind::Log,
            gen_no: 1,
            from: 0,
            to,
            lost: false,
            bad: false,
        };
        let mut m = Marks::default();
        m.begin(1).unwrap();
        for i in 0..MAX_NAMES {
            assert!(matches!(m.take(&part(format!("f{i}.log"), 10)), Verdict::Ok { .. }));
        }
        assert_eq!(m.take(&part("one-more.log".into(), 10)), Verdict::BadPart);
        assert!(matches!(m.take(&part("f0.log".into(), 20)), Verdict::Ok { .. }), "the names it has go on");
    }

    #[test]
    fn a_sealed_list_opens() {
        let up = opened(&payload()).unwrap();
        assert_eq!((up.car.as_str(), up.n, up.tz_min, up.synced, up.more), ("c1", 42, -360, true, false));
        assert!(up.is_for("c1", "0011223344556677"));
        assert!(!up.is_for("c2", "0011223344556677") && !up.is_for("c1", "0011223344556678"));
        assert_eq!(up.files.len(), 1);
        let p = &up.files[0];
        assert_eq!((p.name.as_str(), p.kind, p.gen_no, p.from, p.to), ("archiveloop.log", FileKind::Log, 3, 100, 250));
        assert_eq!((p.boot.as_deref(), p.lost, p.packed), (None, false, 120));
        assert_eq!(serde_json::to_value(p).unwrap()["gen"], 3);
    }

    #[test]
    fn the_kid_is_read_before_anything_is_verified() {
        let line = seal(&pi(), b"not even json");
        assert_eq!(kid_of(&line), Some(kid()));
        assert_eq!(open(&line, &kid(), &pi().verifying_key()), Err(Refused::Bad("bad_json")));
        assert_eq!(kid_of(b"{}"), None);
        // a message of the broker is no list of files
        let status = envelope::seal(envelope::Kind::Status, &pi(), b"{\"v\":1}");
        assert_eq!(kid_of(&status), None);
        assert_eq!(open(&status, &kid(), &pi().verifying_key()), Err(Refused::Bad("t")));
    }

    #[test]
    fn another_key_or_type_is_not_paired() {
        let text = payload().to_string();
        let line = seal(&pi(), text.as_bytes());
        let other = envelope::signing_key(&[8; 32]);
        assert_eq!(open(&line, &kid(), &other.verifying_key()), Err(Refused::NotPaired));
        assert_eq!(open(&line, "0011223344556677", &pi().verifying_key()), Err(Refused::NotPaired));
        // signed as a status, shown as a list of files
        let sig = envelope::sign(envelope::Kind::Status, &pi(), text.as_bytes());
        let re = envelope::outer("files", &kid(), &b64url(text.as_bytes()), &b64url(&sig));
        assert_eq!(open(&re, &kid(), &pi().verifying_key()), Err(Refused::NotPaired));
    }

    #[test]
    fn sizes_have_a_word_of_their_own() {
        let mut p = payload();
        p["files"][0]["from"] = json!(0);
        p["files"][0]["to"] = json!(MAX_PART);
        assert!(opened(&p).is_ok());
        p["files"][0]["to"] = json!(MAX_PART + 1);
        assert_eq!(opened(&p), Err(Refused::Bad(TOO_LARGE)));
        let mut p = payload();
        p["files"][0]["packed"] = json!(MAX_BODY);
        assert_eq!(opened(&p), Err(Refused::Bad(TOO_LARGE)));
        p["files"][0]["packed"] = json!(json::MAX_INT);
        assert_eq!(opened(&p), Err(Refused::Bad(TOO_LARGE)));
        let line = vec![b' '; MAX_ENVELOPE + 1];
        assert_eq!(open(&line, &kid(), &pi().verifying_key()), Err(Refused::Bad("too_long")));
        assert_eq!(kid_of(&line), None);
    }

    #[test]
    fn a_state_file_comes_whole_and_once() {
        let state = json!({"name": "disk_health.json", "kind": "state", "gen": 3, "from": 0, "to": 40,
                           "sha256": "a".repeat(64), "packed": 30});
        let with = |k: &str, v: Value| {
            let mut s = state.clone();
            s[k] = v;
            s
        };
        let of = |files: Value| {
            let mut p = payload();
            p["files"] = files;
            opened(&p).map(|up| up.files.len())
        };
        assert_eq!(of(json!([state])), Ok(1));
        assert_eq!(of(json!([with("lost", json!(false))])), Ok(1));
        assert_eq!(of(json!([with("lost", json!(true))])), Err(Refused::Bad("files.lost")));
        assert_eq!(of(json!([with("from", json!(1))])), Err(Refused::Bad("files.from")));
        assert_eq!(of(json!([state, with("gen", json!(4))])), Ok(2));
        assert_eq!(of(json!([state, state])), Err(Refused::Bad("files.gen")));
        // a log may have a generation in pieces
        let log = with("kind", json!("log"));
        assert_eq!(of(json!([log, state])), Err(Refused::Bad("files.gen")));
        assert_eq!(of(json!([log, log])), Ok(2));
    }

    #[test]
    fn names() {
        for good in ["a", "0", "archiveloop.log", "sentryusb-ble_x.1", &"a".repeat(64)] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", ".a", "-a", "_a", "A.log", "a/b", "a\\b", "a b", "a..b", "a..", "a\n", "é", &"a".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    fn head(gen_no: u64, from: u64, to: u64) -> PartHead {
        PartHead { name: "kernel.log".into(), kind: FileKind::Log, gen_no, from, to, lost: false, bad: false }
    }

    fn lost(gen_no: u64, from: u64, to: u64) -> PartHead {
        PartHead { lost: true, ..head(gen_no, from, to) }
    }

    fn state(gen_no: u64, to: u64) -> PartHead {
        PartHead { name: "disk_health.json".into(), kind: FileKind::State, ..head(gen_no, 0, to) }
    }

    /// Stored from there on, with nothing missing before it, and with something missing.
    fn ok(from: u64) -> Verdict {
        Verdict::Ok { from, hole: false }
    }
    fn after_hole(from: u64) -> Verdict {
        Verdict::Ok { from, hole: true }
    }

    #[test]
    fn the_mark_moves_only_over_what_is_taken() {
        let mut m = Marks::default();
        assert_eq!(m.take(&head(1, 0, 100)), ok(0));
        assert_eq!(m.take(&head(1, 0, 100)), Verdict::Duplicate);
        assert_eq!(m.take(&head(1, 50, 150)), ok(100));
        assert_eq!(m.take(&head(1, 151, 200)), Verdict::Gap);
        assert_eq!(m.take(&PartHead { bad: true, ..head(1, 150, 200) }), Verdict::BadPart);
        assert_eq!(m.confirmed("kernel.log", 1), 150);
        assert_eq!(m.take(&lost(1, 180, 200)), after_hole(180));
        assert_eq!(m.confirmed("kernel.log", 1), 200);
        // the hole is closed: what was in it is not taken any more
        assert_eq!(m.take(&head(1, 150, 180)), Verdict::Duplicate);
        assert_eq!((m.confirmed("kernel.log", 2), m.confirmed("journal.log", 1)), (0, 0));
    }

    #[test]
    fn lost_changes_nothing_at_or_below_the_mark() {
        let mut m = Marks::default();
        assert_eq!(m.take(&head(1, 0, 100)), ok(0));
        assert_eq!(m.take(&lost(1, 0, 100)), Verdict::Duplicate);
        assert_eq!(m.take(&lost(1, 0, 120)), ok(100));
        assert_eq!(m.take(&lost(1, 120, 130)), ok(120));
        assert_eq!(m.take(&lost(1, 131, 140)), after_hole(131));
    }

    #[test]
    fn missing_generations_are_a_hole() {
        let mut m = Marks::default();
        // the first generation there is at all: nothing is known to be missing before it
        assert_eq!(m.take(&head(4, 0, 10)), ok(0));
        assert_eq!(m.take(&head(5, 0, 10)), ok(0));
        // the end of 5 is gone
        assert_eq!(m.take(&lost(6, 0, 10)), after_hole(0));
        // 7 is gone, and the Pi doesn't say so
        assert_eq!(m.take(&head(8, 0, 10)), after_hole(0));
        assert_eq!(m.take(&head(8, 10, 20)), ok(10));
        // versions of a state file are left out all the time
        assert_eq!(m.take(&state(1, 10)), ok(0));
        assert_eq!(m.take(&state(9, 10)), ok(0));
        let mut m = Marks::default();
        assert_eq!(m.take(&lost(1, 0, 10)), after_hole(0));
    }

    #[test]
    fn a_lower_generation_is_taken_only_when_known() {
        let mut m = Marks::default();
        // a part that was not stored says nothing of its generation
        assert_eq!(m.take(&head(9, 5, 6)), Verdict::Gap);
        assert_eq!(m.take(&head(3, 0, 10)), ok(0));
        assert_eq!(m.take(&head(5, 0, 10)), after_hole(0));
        for unknown in [1, 2, 4] {
            assert_eq!(m.take(&head(unknown, 0, 10)), Verdict::OldGen { newest: 5 });
            assert_eq!(m.take(&lost(unknown, 0, 10)), Verdict::OldGen { newest: 5 });
        }
        assert_eq!(m.take(&head(3, 10, 20)), ok(10));
    }

    #[test]
    fn the_marks_of_the_newest_generations_are_kept() {
        let mut m = Marks::default();
        let most = KEPT_GENS as u64;
        m.begin(1).unwrap();
        for g in 1..=most + 1 {
            assert_eq!(m.take(&head(g, 0, 10)), ok(0));
        }
        // (the answer to this upload still has all of them)
        assert_eq!(m.confirmed("kernel.log", 1), 10);
        m.begin(2).unwrap();
        assert_eq!(m.take(&head(1, 10, 20)), Verdict::OldGen { newest: most + 1 });
        assert_eq!(m.take(&head(2, 10, 20)), ok(10));
    }

    #[test]
    fn a_name_keeps_its_kind() {
        let mut m = Marks::default();
        let other = PartHead { kind: FileKind::State, ..head(1, 0, 10) };
        // (nothing was stored, so the name has no kind yet)
        assert_eq!(m.take(&PartHead { bad: true, ..other.clone() }), Verdict::BadPart);
        assert_eq!(m.take(&head(1, 0, 10)), ok(0));
        assert_eq!(m.take(&other), Verdict::BadPart);
        assert_eq!(m.take(&PartHead { gen_no: 2, ..other }), Verdict::BadPart);
        assert_eq!((m.confirmed("kernel.log", 1), m.confirmed("kernel.log", 2)), (10, 0));
    }

    #[test]
    fn a_number_is_taken_once() {
        let mut m = Marks::default();
        assert_eq!(m.begin(7), Ok(()));
        assert_eq!(m.begin(7), Err(OldUpload { last_n: 7, gens: BTreeMap::new() }));
        m.take(&head(3, 0, 10));
        m.take(&head(6, 0, 10));
        m.take(&state(2, 10));
        m.take(&PartHead { name: "journal.log".into(), ..head(1, 5, 10) });
        let gens = BTreeMap::from([("disk_health.json".to_string(), 2), ("kernel.log".to_string(), 6)]);
        assert_eq!(m.begin(3), Err(OldUpload { last_n: 7, gens }));
        assert_eq!(m.begin(9), Ok(()));
    }
}
