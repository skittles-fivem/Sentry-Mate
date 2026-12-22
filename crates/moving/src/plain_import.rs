//! Restoring a plain export ([`crate::plain`]) into a new server: no recovery key, since nothing in it is sealed.
//! Every file is sealed again as it arrives, with this server's own vault (the one its first start made), under the
//! same labels, so nothing of it is ever on the disk in the clear: a member being written goes straight into a sealed
//! file of the staging folder, and the logical parts too.
//!
//! It shares the sealed import's staging folder, state, `pending`, `cancel` and [`crate::import::switch`]: the
//! staging state is sealed with this server's vault (no staging key), the switch brings the staged entries in and
//! keeps this server's own `vault.json`, key file, recovery key file and certificate.
//!
//! 1. [`PlainFile::from_head`]: the file's first bytes hold `README.txt` and `manifest.json`: kind, format, version
//!    no newer than this one, and the size.
//! 2. [`begin`]: the server is new, there is room for the data, the staging folder is made.
//! 3. [`PlainImport::feed`]: the members as they come, each checked (its name by the rule of [`crate::tree`] and
//!    [`crate::plain::rule`], in walk order, none twice; its SHA-256), the place reached saved at a member's end every
//!    256 MiB or so. After a restart it carries on from there ([`resume`]): the member under way then starts again.
//! 4. The end: the file count and the manifest as the header said; the state is `complete`. The caller then puts in
//!    what needs this server's own parts ([`PlainImport::finish`]: the first admin, the database's settings and
//!    store, the integrations turned off), and only then is it `ready` for the switch.

use crate::Error;
use crate::export::create_private;
use crate::import::{
    BEING_MADE, Opts, Phase, STAGED, STAGING, State, discard, now_ms, open_state, remove_all, save_state, sync_dir,
    unused_but,
};
use crate::plain::{self, DATA, KIND, KV, MANIFEST, README, Rule, SETTINGS, label_of};
use crate::tar::{self, Event};
use crate::tree::{Purpose, walk_cmp};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vault::Vault;

/// Where the logical parts are staged, sealed (`.importing/logical/settings.json`, `.../kv.records`).
pub const LOGICAL: &str = "logical";

/// A plain export's restore, as its state keeps it.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PlainState {
    /// The file's bytes taken and on disk: a member's end (where it carries on after a restart).
    pub at: u64,
    pub files_done: u64,
    pub members_done: u64,
    /// The last data member's path (walk order).
    pub prev: Option<String>,
    /// The bytes of the data members so far.
    pub bytes_done: u64,
    /// The end was read and checked: [`PlainImport::finish`] is next.
    pub complete: bool,
    /// What the owner adds again (from the manifest).
    pub add_again: Vec<String>,
}

/// A plain export file whose first bytes have been checked.
#[derive(Debug, Clone)]
pub struct PlainFile {
    pub name: String,
    pub size: u64,
    pub id: String,
    pub app: String,
    pub made_ms: u64,
    /// The data files it carries.
    pub files: u64,
    /// The members after the two first (the logical parts and the data files).
    pub members: u64,
    pub bytes: u64,
    pub manifest: Value,
    manifest_text: Vec<u8>,
    /// SHA-256 of the file's first bytes up to the manifest's end (hex): names this file.
    prefix_sha256: String,
}

/// Whether a file's first bytes look like a plain export (a tar file that starts with `README.txt`).
pub fn is_plain(head: &[u8]) -> bool {
    head.len() >= 512 && head.starts_with(README.as_bytes()) && head[README.len()] == 0 && &head[257..263] == b"ustar\0"
}

fn bad(why: impl Into<String>) -> Error {
    Error::Malformed(why.into())
}

impl PlainFile {
    /// Checks a plain export from its first bytes `head` (up to 64 KiB, or all of it when smaller) and its whole
    /// length `size`. Nothing is read or written.
    pub fn from_head(head: &[u8], size: u64, app: &str) -> Result<PlainFile, Error> {
        if !is_plain(head) {
            return Err(Error::NotAnExport);
        }
        let mut r = tar::Reader::default();
        let (mut n, mut manifest, mut done, mut end_at) = (0u32, Vec::new(), false, 0usize);
        let res = r.feed(head, &mut |e| {
            if done {
                return Ok(());
            }
            match e {
                Event::Begin(m) => {
                    let want = if n == 0 { README } else { MANIFEST };
                    if m.name != want {
                        return Err(io::Error::other(format!("{want} is not where it should be")));
                    }
                    if m.size > 60_000 {
                        return Err(io::Error::other("a manifest too long"));
                    }
                }
                Event::Data(d) if n == 1 => manifest.extend_from_slice(d),
                Event::Boundary(at) => {
                    n += 1;
                    if n == 2 {
                        done = true;
                        end_at = at;
                    }
                }
                Event::End => return Err(io::Error::other("it ends before its data")),
                _ => {}
            }
            Ok(())
        });
        if let Err(e) = res
            && !done
        {
            return Err(bad(e.to_string()));
        }
        if !done {
            return Err(if head.len() as u64 >= size {
                Error::CutShort { need: size + 1, have: size }
            } else {
                bad("its manifest isn't in its first bytes")
            });
        }
        let m: Value = serde_json::from_slice(&manifest).map_err(|e| bad(format!("its manifest: {e}")))?;
        if m["kind"] != KIND || m["format"] != plain::FORMAT_NAME {
            return Err(Error::NotAnExport);
        }
        let fv = m["format_version"].as_u64().unwrap_or(0);
        if fv > u64::from(plain::FORMAT_VERSION) {
            return Err(Error::NewerFormat(fv as u32));
        }
        if fv != u64::from(plain::FORMAT_VERSION) {
            return Err(bad(format!("an unknown format {fv}")));
        }
        let made_by = m["app"].as_str().unwrap_or("").to_string();
        match (crate::import::version(&made_by), crate::import::version(app)) {
            (Some(made), Some(this)) if made > this => {
                return Err(Error::NewerApp { made_by, this: app.to_string() });
            }
            (Some(_), Some(_)) => {}
            _ => return Err(bad("its version can't be read")),
        }
        let df = m["data_format"].as_u64().unwrap_or(0);
        if df > u64::from(crate::DATA_FORMAT) {
            return Err(Error::NewerFormat(u32::try_from(df).unwrap_or(u32::MAX)));
        }
        let want = m["size"].as_u64().ok_or_else(|| bad("its size"))?;
        if size < want {
            return Err(Error::CutShort { need: want, have: size });
        }
        if size > want {
            return Err(bad("longer than its manifest says"));
        }
        let num = |k: &str| m[k].as_u64().ok_or_else(|| bad(format!("its {k}")));
        let id = m["id"].as_str().filter(|s| s.len() == 32 && hex::decode(s).is_ok()).ok_or_else(|| bad("its id"))?;
        Ok(PlainFile {
            name: String::new(),
            size,
            id: id.to_string(),
            app: made_by.clone(),
            made_ms: num("made_ms")?,
            files: num("files")?,
            members: num("members")?,
            bytes: num("bytes")?,
            prefix_sha256: hex::encode(Sha256::digest(&head[..end_at])),
            manifest_text: manifest,
            manifest: m,
        })
    }

    /// The same, with the name the owner gave the file.
    pub fn named(mut self, name: &str) -> PlainFile {
        self.name = name.to_string();
        self
    }

    pub fn prefix_sha256(&self) -> &str {
        &self.prefix_sha256
    }

    /// What the owner adds again after the restore (the manifest's `add_again`).
    pub fn add_again(&self) -> Vec<String> {
        self.manifest["add_again"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }
}

/// The member being written.
enum Out {
    Plain(BufWriter<File>),
    Sealed(vault::SealWriter<BufWriter<File>>),
    Records { rec: vault::Records, buf: Vec<u8>, batch: Vec<Vec<u8>>, batch_len: usize },
}

struct Cur {
    member: tar::Member,
    full: PathBuf,
    h: Sha256,
    written: u64,
    out: Option<Out>,
}

/// A plain export being restored.
pub struct PlainImport<'a> {
    reader: tar::Reader,
    w: Writer<'a>,
}

struct Writer<'a> {
    data: PathBuf,
    vault: Arc<Vault>,
    file: PlainFile,
    state: State,
    opts: Opts<'a>,
    cur: Option<Cur>,
    /// The file's bytes given so far.
    given: u64,
    /// Where the last feed began.
    base: u64,
    /// Bytes since the place was last saved.
    since: u64,
    /// The manifest as it came again in the body.
    manifest_again: Vec<u8>,
}

/// The place reached is saved at a member's end after about this many bytes.
fn checkpoint(opts: &Opts<'_>) -> u64 {
    opts.checkpoint
}

const BATCH: usize = 4 << 20;

fn staging(data: &Path) -> PathBuf {
    data.join(STAGING)
}

/// The staged path of member `name` (`None`: the manifest and the readme, not kept), and the label it is sealed with.
fn target(data: &Path, name: &str) -> Option<(PathBuf, String)> {
    if let Some(p) = name.strip_prefix(DATA) {
        return Some((staging(data).join(STAGED).join(p), label_of(p)));
    }
    if name == SETTINGS || name == KV {
        let file = name.rsplit('/').next().unwrap_or(name);
        return Some((staging(data).join(LOGICAL).join(file), format!("{STAGING}/{LOGICAL}/{file}")));
    }
    None
}

fn io_bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

impl Writer<'_> {
    fn plain(&mut self) -> &mut crate::plain_import::PlainState {
        self.state.plain.get_or_insert_with(PlainState::default)
    }

    fn save(&mut self) -> io::Result<()> {
        save_state(&self.vault, &staging(&self.data), &self.state).map_err(|e| io::Error::other(e.to_string()))
    }

    /// Everything written so far on disk.
    fn sync(&self) -> io::Result<()> {
        let root = File::open(staging(&self.data))?;
        #[cfg(target_os = "linux")]
        rustix::fs::syncfs(&root)?;
        #[cfg(not(target_os = "linux"))]
        root.sync_all()?;
        Ok(())
    }

    fn begin(&mut self, m: tar::Member) -> io::Result<()> {
        let n = self.plain().members_done;
        let name = m.name.clone();
        match n {
            0 if name != README => return Err(io_bad("README.txt is not first")),
            1 if name != MANIFEST => return Err(io_bad("manifest.json is not second")),
            0 | 1 => {
                self.cur = Some(Cur { member: m, full: PathBuf::new(), h: Sha256::new(), written: 0, out: None });
                return Ok(());
            }
            _ => {}
        }
        let kind = m.kind.clone().unwrap_or_default();
        if let Some(p) = name.strip_prefix(DATA) {
            if !crate::tree::carried(p, Purpose::Export) || matches!(plain::rule(p), Rule::Leave(_)) {
                return Err(io_bad(format!("a file a plain export never holds: {p}")));
            }
            let prev = self.plain().prev.clone();
            if let Some(prev) = prev
                && walk_cmp(&prev, p) != std::cmp::Ordering::Less
            {
                return Err(io_bad("its files out of order"));
            }
            if !matches!(kind.as_str(), "sealed" | "records" | "plain") {
                return Err(io_bad(format!("{p}: an unknown kind")));
            }
            self.plain().prev = Some(p.to_string());
        } else if name == SETTINGS || name == KV {
            if kind != "logical" || self.plain().prev.is_some() {
                return Err(io_bad(format!("{name} where it shouldn't be")));
            }
        } else {
            return Err(io_bad(format!("a member it never holds: {name}")));
        }
        if m.sha256.as_deref().is_none_or(|s| s.len() != 64) {
            return Err(io_bad(format!("{name} has no checksum")));
        }
        let Some((full, label)) = target(&self.data, &name) else { return Err(io_bad("a member out of place")) };
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // what a restart left of it is written again
        match std::fs::remove_file(&full) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let _ = std::fs::remove_file(vault::records::converting_path(&full));
        let out = match kind.as_str() {
            "plain" => Out::Plain(BufWriter::with_capacity(1 << 16, create_private(&full)?)),
            "records" => {
                let rec = self.vault.records(&full, &label).map_err(io::Error::other)?;
                Out::Records { rec, buf: Vec::new(), batch: Vec::new(), batch_len: 0 }
            }
            _ => {
                let f = BufWriter::with_capacity(1 << 16, create_private(&full)?);
                Out::Sealed(self.vault.seal_writer(&label, f).map_err(io::Error::other)?)
            }
        };
        self.cur = Some(Cur { member: m, full, h: Sha256::new(), written: 0, out: Some(out) });
        Ok(())
    }

    fn data(&mut self, d: &[u8]) -> io::Result<()> {
        let n = self.plain().members_done;
        let Some(cur) = self.cur.as_mut() else { return Err(io_bad("bytes outside a member")) };
        cur.h.update(d);
        cur.written += d.len() as u64;
        if n == 1 {
            self.manifest_again.extend_from_slice(d);
        }
        match &mut cur.out {
            None => {}
            Some(Out::Plain(w)) => w.write_all(d)?,
            Some(Out::Sealed(w)) => w.write_all(d)?,
            Some(Out::Records { rec, buf, batch, batch_len }) => {
                buf.extend_from_slice(d);
                let mut at = 0;
                while buf.len() - at >= 4 {
                    let len = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize;
                    if len > vault::stream::CHUNK {
                        return Err(io_bad("a record too long"));
                    }
                    if buf.len() - at < 4 + len {
                        break;
                    }
                    batch.push(buf[at + 4..at + 4 + len].to_vec());
                    *batch_len += len;
                    at += 4 + len;
                }
                buf.drain(..at);
                if *batch_len >= BATCH {
                    rec.append_each(batch)?;
                    batch.clear();
                    *batch_len = 0;
                }
            }
        }
        self.since += d.len() as u64;
        Ok(())
    }

    fn end_member(&mut self) -> io::Result<()> {
        let Some(cur) = self.cur.take() else { return Err(io_bad("a member's end outside one")) };
        let n = self.plain().members_done;
        if n >= 2 {
            let sha = hex::encode(cur.h.finalize());
            if Some(sha.as_str()) != cur.member.sha256.as_deref() {
                return Err(io_bad(format!("{} doesn't match its checksum: the file is damaged", cur.member.name)));
            }
            let f = match cur.out {
                Some(Out::Plain(w)) => Some(w.into_inner().map_err(|e| e.into_error())?),
                Some(Out::Sealed(w)) => Some(w.finish()?.into_inner().map_err(|e| e.into_error())?),
                Some(Out::Records { mut rec, buf, batch, .. }) => {
                    if !buf.is_empty() {
                        return Err(io_bad(format!("{}: a record cut short", cur.member.name)));
                    }
                    if !batch.is_empty() {
                        rec.append_each(&batch)?;
                    }
                    drop(rec);
                    Some(std::fs::OpenOptions::new().write(true).open(&cur.full)?)
                }
                None => None,
            };
            if let Some(f) = f
                && cur.member.name.starts_with(DATA)
            {
                f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_micros(cur.member.mtime_us))?;
            }
            let data_member = cur.member.name.starts_with(DATA);
            let p = self.plain();
            if data_member {
                p.files_done += 1;
            }
            p.bytes_done += cur.written;
        }
        if n == 1 && self.manifest_again != self.file.manifest_text {
            return Err(io_bad("its manifest isn't the one its first bytes had"));
        }
        self.plain().members_done += 1;
        Ok(())
    }

    fn boundary(&mut self, at: usize) -> io::Result<()> {
        if self.since < checkpoint(&self.opts) {
            return Ok(());
        }
        self.sync()?;
        let pos = self.base + at as u64;
        self.plain().at = pos;
        self.since = 0;
        self.save()
    }

    fn end(&mut self) -> io::Result<()> {
        let (files, members) = {
            let p = self.plain();
            (p.files_done, p.members_done)
        };
        if files != self.file.files || members != self.file.members + 2 {
            return Err(io_bad("it holds another number of files than its manifest says"));
        }
        if self.given != self.file.size {
            return Err(io_bad("bytes after its end"));
        }
        self.sync()?;
        let size = self.file.size;
        let p = self.plain();
        p.at = size;
        p.complete = true;
        self.save()
    }

    fn on(&mut self, e: Event<'_>) -> io::Result<()> {
        match e {
            Event::Begin(m) => self.begin(m),
            Event::Data(d) => self.data(d),
            Event::EndMember => self.end_member(),
            Event::Boundary(at) => self.boundary(at),
            Event::End => self.end(),
        }
    }
}

fn space_needed(file: &PlainFile, opts: &Opts<'_>, data: &Path) -> Result<(), Error> {
    // sealed again: a little more than the plaintext
    let need = file.bytes + file.bytes / 64 + opts.min_free;
    let free = (opts.free_bytes)(data);
    if free < need {
        return Err(Error::NoSpace { need, free });
    }
    Ok(())
}

/// Starts restoring `file` into this server (`vault`: its own, the one its first start made). Refused, with nothing
/// written, for a server that isn't new or hasn't the room. A half-done import still being read is removed first.
pub fn begin<'a>(
    data: &Path,
    keys: &Path,
    vault: Arc<Vault>,
    file: &PlainFile,
    opts: impl Into<Opts<'a>>,
) -> Result<PlainImport<'a>, Error> {
    let opts = opts.into();
    unused_but(data, keys, &opts.first_start_also)?;
    match open_state(data, keys) {
        Ok(Some((_, st))) if st.phase != Phase::Reading => {
            return Err(if st.phase == Phase::Switching { Error::Switching } else { Error::OtherImport });
        }
        Ok(_) => discard(data, keys)?,
        Err(Error::Unreadable) => return Err(Error::Unreadable),
        Err(e) => return Err(e),
    }
    space_needed(file, &opts, data)?;
    let made = data.join(BEING_MADE);
    remove_all(&made)?;
    std::fs::create_dir_all(made.join(STAGED))?;
    std::fs::create_dir_all(made.join(LOGICAL))?;
    let state = State {
        v: 1,
        export_id: file.id.clone(),
        prefix_sha256: file.prefix_sha256.clone(),
        file_len: file.size,
        app: file.app.clone(),
        made_ms: file.made_ms,
        files: file.files,
        bytes: file.bytes,
        phase: Phase::Reading,
        next_chunk: 0,
        plain_done: 0,
        parser: Default::default(),
        prefix_len: 0,
        name: file.name.clone(),
        started_ms: now_ms(),
        // this server keeps its own certificate: the export has none
        first_start_also: opts.first_start_also.iter().filter(|n| *n != "tls").cloned().collect(),
        aside: None,
        plain: Some(PlainState { add_again: file.add_again(), ..Default::default() }),
        refused: None,
    };
    save_state(&vault, &made, &state)?;
    std::fs::rename(&made, data.join(STAGING))?;
    sync_dir(data);
    Ok(PlainImport::new(data, vault, file, state, opts))
}

/// What [`resume`] found.
pub enum Resume<'a> {
    None,
    /// A half-done restore of this same file: carry on from [`PlainImport::received`].
    Same(Box<PlainImport<'a>>),
    /// One of another file, in this phase.
    Other(Phase),
}

/// Carries on a half-done restore of `file`, if there is one.
pub fn resume<'a>(
    data: &Path,
    keys: &Path,
    vault: Arc<Vault>,
    file: &PlainFile,
    opts: impl Into<Opts<'a>>,
) -> Result<Resume<'a>, Error> {
    let Some((_, state)) = open_state(data, keys)? else { return Ok(Resume::None) };
    if state.plain.is_none() || state.export_id != file.id || state.prefix_sha256 != file.prefix_sha256 {
        return Ok(Resume::Other(state.phase));
    }
    // the place saved is a member's end: past the file's first byte, at least the readme was taken
    if state.plain.as_ref().is_some_and(|p| (p.at == 0) != (p.members_done == 0)) {
        return Err(Error::Unreadable);
    }
    Ok(Resume::Same(Box::new(PlainImport::new(data, vault, file, state, opts.into()))))
}

impl<'a> PlainImport<'a> {
    fn new(data: &Path, vault: Arc<Vault>, file: &PlainFile, state: State, opts: Opts<'a>) -> Self {
        let at = state.plain.as_ref().map_or(0, |p| p.at);
        PlainImport {
            reader: tar::Reader::default(),
            w: Writer {
                data: data.to_path_buf(),
                vault,
                file: file.clone(),
                state,
                opts,
                cur: None,
                given: at,
                base: at,
                since: 0,
                manifest_again: Vec::new(),
            },
        }
    }
}

impl PlainImport<'_> {
    /// Bytes of the file taken; after a restart, the last saved place (send from there).
    pub fn received(&self) -> u64 {
        self.w.given
    }

    pub fn file(&self) -> &PlainFile {
        &self.w.file
    }

    pub fn files_done(&self) -> u64 {
        self.w.state.plain.as_ref().map_or(0, |p| p.files_done)
    }

    pub fn phase(&self) -> Phase {
        self.w.state.phase
    }

    /// The whole file was read and checked: [`PlainImport::finish`] is next.
    pub fn complete(&self) -> bool {
        self.w.state.plain.as_ref().is_some_and(|p| p.complete)
    }

    /// Takes the next bytes of the file (they follow [`PlainImport::received`]).
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.w.state.phase != Phase::Reading || self.complete() {
            return Err(Error::Malformed("it takes no more bytes".into()));
        }
        if self.w.given + bytes.len() as u64 > self.w.file.size {
            return Err(Error::Malformed("more bytes than its size".into()));
        }
        self.w.base = self.w.given;
        let start = self.w.given;
        self.w.given += bytes.len() as u64;
        let w = &mut self.w;
        let r = self.reader.feed(bytes, &mut |e| w.on(e));
        r.map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => {
                if e.to_string().contains("damaged") {
                    Error::Damaged(start)
                } else {
                    Error::Malformed(e.to_string())
                }
            }
            _ => Error::Io(e),
        })?;
        if self.reader.ended() && !self.complete() {
            return Err(Error::Malformed("it ended early".into()));
        }
        Ok(())
    }

    /// The staged data folder (`.importing/data`) and the staged logical parts (`.importing/logical`), for
    /// [`PlainImport::finish`]'s work.
    pub fn staged_dirs(&self) -> (PathBuf, PathBuf) {
        (staging(&self.w.data).join(STAGED), staging(&self.w.data).join(LOGICAL))
    }

    /// Once [`PlainImport::complete`]: runs `put_in` on the staged folders (the caller's part: the first admin, the
    /// database's settings and store, the integrations turned off), removes the staged logical parts, and makes the
    /// import ready for the switch. An error leaves it complete, not ready: `finish` can run again.
    pub fn finish(&mut self, put_in: impl FnOnce(&Path, &Path) -> Result<(), String>) -> Result<(), Error> {
        if !self.complete() {
            return Err(Error::NotReady);
        }
        let (d, l) = self.staged_dirs();
        put_in(&d, &l).map_err(Error::Move)?;
        remove_all(&l)?;
        self.w.sync()?;
        self.w.state.phase = Phase::Ready;
        self.w.save()?;
        Ok(())
    }
}

/// Reads a staged logical part (`settings.json` or `kv.records`) whole (`None`: there is none).
pub fn read_logical(vault: &Vault, logical: &Path, name: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, Error> {
    Ok(vault.read_file(&logical.join(name), &format!("{STAGING}/{LOGICAL}/{name}"))?)
}

/// Calls `each(namespace, key, value)` for every entry of the staged key/value part.
pub fn read_kv(
    vault: &Vault,
    logical: &Path,
    mut each: impl FnMut(&str, &str, &[u8]) -> Result<(), String>,
) -> Result<(), Error> {
    let p = logical.join("kv.records");
    let f = match File::open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let len = f.metadata()?.len();
    let mut r = vault.open_reader(&format!("{STAGING}/{LOGICAL}/kv.records"), io::BufReader::new(f), len)?;
    let piece = |r: &mut dyn io::Read| -> io::Result<Option<Vec<u8>>> {
        let mut n = [0u8; 4];
        let got = crate::export::read_up_to(r, &mut n)?;
        if got == 0 {
            return Ok(None);
        }
        if got < 4 {
            return Err(io_bad("a key/value entry cut short"));
        }
        let n = u32::from_be_bytes(n) as usize;
        if n > db_max() {
            return Err(io_bad("a key/value entry too long"));
        }
        let mut b = vec![0u8; n];
        io::Read::read_exact(r, &mut b)?;
        Ok(Some(b))
    };
    loop {
        let Some(ns) = piece(&mut r)? else { return Ok(()) };
        let key = piece(&mut r)?.ok_or_else(|| io_bad("a key/value entry cut short"))?;
        let value = piece(&mut r)?.ok_or_else(|| io_bad("a key/value entry cut short"))?;
        let ns = String::from_utf8(ns).map_err(|_| io_bad("a namespace that isn't text"))?;
        let key = String::from_utf8(key).map_err(|_| io_bad("a key that isn't text"))?;
        each(&ns, &key, &value).map_err(Error::Move)?;
    }
}

/// The longest piece of a key/value entry (the database's largest value, 16 MiB).
fn db_max() -> usize {
    16 << 20
}
