//! The format of a day pack: one car's finished logs and sidecars of one UTC day in one file, so thousands of small
//! files don't each take a storage block and a seal of their own. The store seals the pack whole with the vault;
//! this is its plaintext:
//!
//! ```text
//! "SMLP" | version 1
//! entries u32 | logs area bytes u64 | sidecars' bytes u64 | sidecars' bytes as packed u64      (little-endian)
//! per entry, in name order:
//!     name length u16 | name | kind (0 log, 1 sidecar) | length u64 | SHA-256 (32) | offset u64
//! logs area: the logs' bytes one after the other, exactly as uploaded (they are xz already and signed: never
//!     compressed again or changed)
//! sidecars: their bytes one after the other, compressed together as one brotli stream (they are nearly the same
//!     JSON, so together they take a fraction of their size)
//! ```
//!
//! A log trimmed since it was uploaded is in the pack as the store keeps it, with its note in front
//! (`crate::trimmed`): the format is the same, and "as uploaded" is then "as stored".
//!
//! An entry's offset counts from the start of its area (the logs area, or the sidecars' bytes once unpacked). Its
//! SHA-256 is of the bytes as uploaded; reading an entry checks it.
//!
//! The index is at the start and the sidecars are at the end, so both are read without the logs between them
//! ([`read_sides`]): the sealed file opens from any of its chunks, each checked as it is in a read of the whole.

use crate::trimmed::{self, TrimNote};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};
use std::sync::Arc;
use trust::LogName;
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"SMLP";
const VERSION: u8 = 1;
const HEAD: usize = 4 + 1 + 4 + 8 + 8 + 8;
/// Nothing a pack holds unpacks past this: a guard against a header that claims to be huge.
const MAX_AREA: u64 = 1 << 32;

/// Sidecars up to this are compressed as small as they go (brotli 11); more of them at once at brotli 9, which takes a
/// fraction of the time (the car's uploads wait meanwhile). The format is the same.
const SIDES_AT_BEST: usize = 512 << 10;

/// One file in a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) sidecar: bool,
    /// Bytes as uploaded.
    pub(crate) len: u64,
    /// SHA-256 of the bytes as uploaded.
    pub(crate) sha: [u8; 32],
    offset: u64,
    /// A trimmed log's note, read from the start of its bytes when the pack is opened (the index does not hold it:
    /// `len` and `sha` are those of the bytes as they are in the pack).
    pub(crate) trimmed: Option<Arc<TrimNote>>,
}

/// The note of a log's bytes in a pack, if it is a trimmed one. (One whose note doesn't read is told when it is read.)
fn note_of(sidecar: bool, bytes: &[u8]) -> Option<Arc<TrimNote>> {
    if sidecar {
        return None;
    }
    trimmed::note_of(bytes).ok().flatten().map(|(n, _)| Arc::new(n))
}

impl Entry {
    /// Whether both are the same file (name, kind, length and SHA-256), wherever they sit in their packs.
    pub(crate) fn same_file(&self, other: &Entry) -> bool {
        self.name == other.name && self.sidecar == other.sidecar && self.len == other.len && self.sha == other.sha
    }
}

/// A pack's entries, in name order.
pub(crate) type Index = Arc<[Entry]>;

pub(crate) fn find<'a>(index: &'a [Entry], name: &str) -> Option<&'a Entry> {
    index.binary_search_by(|e| e.name.as_str().cmp(name)).ok().map(|i| &index[i])
}

/// An opened pack: its index and its bytes, wiped when dropped.
pub(crate) struct Pack {
    pub(crate) index: Index,
    plain: Zeroizing<Vec<u8>>,
    logs_at: usize,
    sides: Zeroizing<Vec<u8>>,
}

fn bad(what: &str) -> String {
    format!("not a day pack: {what}")
}

/// Why a pack did not read: the read itself failed (it may read later), or what is there is no whole day pack.
#[derive(Debug)]
pub(crate) enum ReadError {
    Io(std::io::Error),
    Damaged(String),
}

impl From<std::io::Error> for ReadError {
    fn from(e: std::io::Error) -> ReadError {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            return ReadError::Damaged(bad("it ends early"));
        }
        match vault::unwrap_io(e) {
            vault::Error::Io(e) => ReadError::Io(e),
            e => ReadError::Damaged(e.to_string()),
        }
    }
}

impl From<String> for ReadError {
    fn from(what: String) -> ReadError {
        ReadError::Damaged(what)
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Io(e) => write!(f, "{e}"),
            ReadError::Damaged(what) => f.write_str(what),
        }
    }
}

/// The next `N` bytes.
fn take<const N: usize>(r: &mut impl Read) -> Result<[u8; N], ReadError> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

/// What stands before a pack's logs area.
struct Front {
    entries: Vec<Entry>,
    /// Where the logs area starts.
    logs_at: u64,
    logs_len: u64,
    sides_len: u64,
    packed_len: u64,
}

impl Front {
    /// The pack's whole length, by its header.
    fn total(&self) -> u64 {
        self.logs_at + self.logs_len + self.packed_len
    }
}

/// Where the logs area of a pack of these entries starts.
fn logs_start(entries: &[Entry]) -> u64 {
    (HEAD + entries.iter().map(|e| 2 + e.name.len() + 1 + 8 + 32 + 8).sum::<usize>()) as u64
}

/// Reads a pack's header and index. Every entry is checked against its area; the trimmed logs' notes are not read.
fn read_front(r: &mut impl Read) -> Result<Front, ReadError> {
    if take::<4>(r)? != *MAGIC {
        return Err(bad("it starts with something else").into());
    }
    let [version] = take::<1>(r)?;
    if version != VERSION {
        return Err(format!("a day pack of format {version}, which this version doesn't read").into());
    }
    let count = u32::from_le_bytes(take(r)?) as usize;
    let logs_len = u64::from_le_bytes(take(r)?);
    let sides_len = u64::from_le_bytes(take(r)?);
    let packed_len = u64::from_le_bytes(take(r)?);
    if logs_len > MAX_AREA || sides_len > MAX_AREA || packed_len > MAX_AREA {
        return Err(bad("its sizes are impossible").into());
    }
    let mut entries: Vec<Entry> = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let mut name = vec![0u8; usize::from(u16::from_le_bytes(take(r)?))];
        r.read_exact(&mut name)?;
        let name = String::from_utf8(name).map_err(|_| bad("a name is not text"))?;
        let sidecar = match take::<1>(r)? {
            [0] => false,
            [1] => true,
            _ => return Err(bad("an entry of an unknown kind").into()),
        };
        let len = u64::from_le_bytes(take(r)?);
        let sha = take::<32>(r)?;
        let offset = u64::from_le_bytes(take(r)?);
        if LogName::parse(&name).is_none_or(|n| n.sidecar != sidecar) {
            return Err(bad("an entry's name is not a log's or a sidecar's").into());
        }
        if entries.last().is_some_and(|e| e.name >= name) {
            return Err(bad("its entries are out of order").into());
        }
        let area = if sidecar { sides_len } else { logs_len };
        if offset.checked_add(len).is_none_or(|end| end > area) {
            return Err(bad("an entry reaches past its area").into());
        }
        entries.push(Entry { name, sidecar, len, sha, offset, trimmed: None });
    }
    let logs_at = logs_start(&entries);
    Ok(Front { entries, logs_at, logs_len, sides_len, packed_len })
}

/// The sidecars' bytes, unpacked.
fn unpack_sides(packed: &[u8], sides_len: u64) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut sides = Zeroizing::new(Vec::with_capacity(sides_len as usize));
    if !packed.is_empty() {
        brotli::Decompressor::new(packed, 1 << 16)
            .take(sides_len + 1)
            .read_to_end(&mut sides)
            .map_err(|e| bad(&format!("its sidecars don't unpack ({e})")))?;
    }
    if sides.len() as u64 != sides_len {
        return Err(bad("its sidecars unpack to another size"));
    }
    Ok(sides)
}

/// Whether bytes are those an entry promises.
fn is_entry(bytes: &[u8], e: &Entry) -> bool {
    let got: [u8; 32] = Sha256::digest(bytes).into();
    got == e.sha
}

fn differs() -> String {
    "a day pack's entry differs from its SHA-256".to_string()
}

/// The plaintext of a pack of `files` (name and bytes as uploaded; any order, each name once), and its index.
pub(crate) fn build(mut files: Vec<(String, Zeroizing<Vec<u8>>)>) -> std::io::Result<(Zeroizing<Vec<u8>>, Vec<Entry>)> {
    let invalid = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, m.to_string());
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut entries = Vec::with_capacity(files.len());
    let (mut logs_len, mut sides_len) = (0u64, 0u64);
    for (name, bytes) in &files {
        let n = LogName::parse(name).ok_or_else(|| invalid("a pack holds only CAN Bridge logs and sidecars"))?;
        if entries.last().is_some_and(|e: &Entry| e.name == *name) {
            return Err(invalid("a name twice in one pack"));
        }
        let area = if n.sidecar { &mut sides_len } else { &mut logs_len };
        entries.push(Entry {
            name: name.clone(),
            sidecar: n.sidecar,
            len: bytes.len() as u64,
            sha: Sha256::digest(bytes.as_slice()).into(),
            offset: *area,
            trimmed: note_of(n.sidecar, bytes),
        });
        *area += bytes.len() as u64;
    }
    let mut sides = Zeroizing::new(Vec::with_capacity(sides_len as usize));
    for (_, bytes) in files.iter().filter(|(n, _)| n.ends_with(".json")) {
        sides.extend_from_slice(bytes);
    }
    let mut packed = Vec::new();
    if !sides.is_empty() {
        let quality = if sides.len() > SIDES_AT_BEST { 9 } else { 11 };
        let params =
            brotli::enc::BrotliEncoderParams { quality, lgwin: 24, size_hint: sides.len(), ..Default::default() };
        brotli::BrotliCompress(&mut sides.as_slice(), &mut packed, &params)?;
    }
    let front = logs_start(&entries) as usize;
    let mut out = Zeroizing::new(Vec::with_capacity(front + logs_len as usize + packed.len()));
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&u32::try_from(entries.len()).map_err(|_| invalid("too many files"))?.to_le_bytes());
    out.extend_from_slice(&logs_len.to_le_bytes());
    out.extend_from_slice(&sides_len.to_le_bytes());
    out.extend_from_slice(&(packed.len() as u64).to_le_bytes());
    for e in &entries {
        out.extend_from_slice(&u16::try_from(e.name.len()).map_err(|_| invalid("a name too long"))?.to_le_bytes());
        out.extend_from_slice(e.name.as_bytes());
        out.push(u8::from(e.sidecar));
        out.extend_from_slice(&e.len.to_le_bytes());
        out.extend_from_slice(&e.sha);
        out.extend_from_slice(&e.offset.to_le_bytes());
    }
    for (_, bytes) in files.iter().filter(|(n, _)| !n.ends_with(".json")) {
        out.extend_from_slice(bytes);
    }
    out.extend_from_slice(&packed);
    Ok((out, entries))
}

/// A pack's index and its sidecars, read without its logs. The entries' `trimmed` is not filled in.
pub(crate) struct Sides {
    pub(crate) index: Index,
    sides: Zeroizing<Vec<u8>>,
}

impl Sides {
    /// A sidecar's bytes exactly as uploaded, checked against its SHA-256. `Ok(None)`: not in this pack.
    pub(crate) fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let Some(e) = find(&self.index, name).filter(|e| e.sidecar) else { return Ok(None) };
        // in range: `read_front` checked every entry against its area
        let bytes = &self.sides[e.offset as usize..(e.offset + e.len) as usize];
        if !is_entry(bytes, e) {
            return Err(differs());
        }
        Ok(Some(Zeroizing::new(bytes.to_vec())))
    }
}

/// Reads a sealed pack's index and sidecars, none of the logs between them. `plain_len`: the whole pack's plaintext
/// length by its file's size. The sidecars reach the file's end, so a pack cut short is found here too (the last byte
/// is read when it has none).
pub(crate) fn read_sides<R: Read + Seek>(r: &mut vault::OpenReader<R>, plain_len: u64) -> Result<Sides, ReadError> {
    let f = read_front(r)?;
    if f.total() != plain_len {
        return Err(bad("its length differs from what its header says").into());
    }
    let mut packed = Zeroizing::new(vec![0u8; f.packed_len as usize]);
    if packed.is_empty() {
        r.go_to(plain_len - 1)?;
    } else {
        r.go_to(f.logs_at + f.logs_len)?;
        r.read_exact(&mut packed)?;
    }
    let sides = unpack_sides(&packed, f.sides_len)?;
    Ok(Sides { index: f.entries.into(), sides })
}

/// Reads a sealed pack's index with its trimmed logs' notes filled in, each from the start of its log: at most a chunk
/// or two a log, in the order they lie in the file. `plain_len` as in [`read_sides`].
pub(crate) fn read_notes<R: Read + Seek>(r: &mut vault::OpenReader<R>, plain_len: u64) -> Result<Index, ReadError> {
    let mut f = read_front(r)?;
    if f.total() != plain_len {
        return Err(bad("its length differs from what its header says").into());
    }
    for e in f.entries.iter_mut().filter(|e| !e.sidecar && e.len >= trimmed::MAGIC.len() as u64) {
        r.go_to(f.logs_at + e.offset)?;
        let mut head = Zeroizing::new(take::<{ trimmed::MAGIC.len() }>(r)?.to_vec());
        if head.starts_with(trimmed::MAGIC) {
            let rest = e.len.min(trimmed::HEAD as u64) - head.len() as u64;
            r.by_ref().take(rest).read_to_end(&mut head)?;
            e.trimmed = note_of(false, &head);
        }
    }
    // (the last byte: the file was not cut short)
    r.go_to(plain_len - 1)?;
    Ok(f.entries.into())
}

impl Pack {
    /// Opens a pack's plaintext. Everything the index says is checked against what is there, so an entry read later
    /// is always inside its area.
    pub(crate) fn parse(plain: Zeroizing<Vec<u8>>) -> Result<Pack, String> {
        let mut f = read_front(&mut plain.as_slice()).map_err(|e| e.to_string())?;
        if f.total() != plain.len() as u64 {
            return Err(bad("its length differs from what its header says"));
        }
        let logs_at = f.logs_at as usize;
        let sides = unpack_sides(&plain[logs_at + f.logs_len as usize..], f.sides_len)?;
        // (in range: every entry was checked against its area)
        for e in f.entries.iter_mut().filter(|e| !e.sidecar) {
            let at = logs_at + e.offset as usize;
            e.trimmed = note_of(false, &plain[at..at + e.len as usize]);
        }
        Ok(Pack { index: f.entries.into(), plain, logs_at, sides })
    }

    /// An entry's bytes as stored (not checked against its SHA-256: see [`Pack::read`]).
    pub(crate) fn bytes(&self, e: &Entry) -> &[u8] {
        // in range: `parse` checked every entry against its area
        let (a, b) = (e.offset as usize, (e.offset + e.len) as usize);
        if e.sidecar { &self.sides[a..b] } else { &self.plain[self.logs_at + a..self.logs_at + b] }
    }

    /// Whether an entry's bytes are those its index promises.
    pub(crate) fn intact(&self, e: &Entry) -> bool {
        is_entry(self.bytes(e), e)
    }

    /// A file's bytes exactly as uploaded, checked against its SHA-256. `Ok(None)`: not in this pack.
    pub(crate) fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let Some(e) = find(&self.index, name) else { return Ok(None) };
        if !self.intact(e) {
            return Err(differs());
        }
        Ok(Some(Zeroizing::new(self.bytes(e).to_vec())))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn z(b: &[u8]) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(b.to_vec())
    }

    fn files() -> Vec<(String, Zeroizing<Vec<u8>>)> {
        let n = |i: u32| format!("k1_20261108T10{i:02}00Z_{i}.log.xz");
        vec![
            (format!("{}.json", n(2)), z(br#"{"v":1,"index":2,"note":"made up"}"#)),
            (n(1), z(&[0xfd, b'7', b'z', 0, 1, 2, 3, 255])),
            (format!("{}.json", n(1)), z(b"")),
            (n(3), z(b"x")),
            (n(2), z(&(0..5000u32).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>())),
            (format!("{}.json", n(3)), z(br#"{"v":1,"index":3,"note":"made up"}"#)),
        ]
    }

    #[test]
    fn every_file_comes_back_byte_for_byte() {
        let (plain, entries) = build(files()).unwrap();
        let p = Pack::parse(plain).unwrap();
        assert_eq!(&p.index[..], &entries[..]);
        assert_eq!(p.index.len(), 6);
        for (name, bytes) in files() {
            assert_eq!(p.read(&name).unwrap().unwrap().as_slice(), bytes.as_slice(), "{name}");
            let e = find(&p.index, &name).unwrap();
            assert_eq!((e.len, e.sidecar), (bytes.len() as u64, name.ends_with(".json")));
        }
        assert!(p.read("k1_20261108T109900Z_9.log.xz").unwrap().is_none());
        assert!(p.index.windows(2).all(|w| w[0].name < w[1].name));
    }

    #[test]
    fn an_empty_pack_and_one_without_sidecars_open() {
        let (plain, _) = build(Vec::new()).unwrap();
        assert_eq!(Pack::parse(plain).unwrap().index.len(), 0);
        let only_logs: Vec<_> = files().into_iter().filter(|(n, _)| !n.ends_with(".json")).collect();
        let (plain, _) = build(only_logs.clone()).unwrap();
        let p = Pack::parse(plain).unwrap();
        for (name, bytes) in only_logs {
            assert_eq!(p.read(&name).unwrap().unwrap().as_slice(), bytes.as_slice());
        }
    }

    #[test]
    fn what_is_not_a_pack_is_refused_and_never_read_as_empty() {
        let (plain, _) = build(files()).unwrap();
        assert!(Pack::parse(z(b"")).is_err());
        assert!(Pack::parse(z(b"SMLP")).is_err());
        let mut other = plain.clone();
        other[4] = 2;
        assert!(Pack::parse(other).err().unwrap().contains("format 2"));
        for cut in [5, HEAD, HEAD + 10, plain.len() - 1] {
            assert!(Pack::parse(z(&plain[..cut])).is_err(), "cut at {cut}");
        }
        let mut longer = plain.clone();
        longer.push(0);
        assert!(Pack::parse(longer).is_err());
        // a changed byte in a log's bytes: the index still reads, the entry doesn't
        let (logs_only, _) = build(files().into_iter().filter(|(n, _)| !n.ends_with(".json")).collect()).unwrap();
        let mut flipped = logs_only.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        let p = Pack::parse(flipped).unwrap();
        assert!(p.read("k1_20261108T100300Z_3.log.xz").is_err());
        assert!(p.read("k1_20261108T100100Z_1.log.xz").unwrap().is_some());
    }

    /// The index and the sidecars read alone are those of the whole pack, the logs between them are not looked at, and
    /// a change in what is read, or a file cut short, is found.
    #[test]
    fn the_index_and_the_sidecars_read_without_the_logs() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &t.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let n = |i: u32| format!("k1_20261108T10{i:02}00Z_{i}.log.xz");
        let bytes = |i: u32, len: u32| -> Vec<u8> { (0..len).map(|k| (k * 31 + i + k / 251) as u8).collect() };
        // a trimmed log in the middle of the logs, its note over the edge of a chunk
        let xz = bytes(9, 3000);
        let note = TrimNote {
            sha256: "ab".repeat(32),
            length: 9000,
            trimmed_sha256: hex::encode(Sha256::digest(&xz)),
            trimmed_length: xz.len() as u64,
            trimmed_ms: 1_795_478_400_000,
            profile: "tesla-3y".into(),
            set: "0011223344556677".into(),
            frames_before: 100,
            frames_after: 40,
        };
        let mut files = vec![(n(2), trimmed::wrap(&note, &xz).unwrap()), (n(4), z(b"")), (n(5), z(b"ab"))];
        for i in [1, 3] {
            files.push((n(i), z(&bytes(i, 200_000))));
        }
        for i in 1..6 {
            files.push((format!("{}.json", n(i)), z(format!(r#"{{"v":1,"index":{i}}}"#).as_bytes())));
        }
        let front = logs_start(&build(files.clone()).unwrap().1);
        // (log 1 ends 40 bytes before a chunk does)
        let first = 4 * vault::stream::CHUNK - 40 - front as usize;
        files.iter_mut().find(|(name, _)| *name == n(1)).unwrap().1 = z(&bytes(1, first as u32));
        let no_sides: Vec<_> = files.iter().filter(|(name, _)| !name.ends_with(".json")).cloned().collect();
        for (files, sidecars) in [(files, 5), (no_sides, 0)] {
            let (plain, entries) = build(files.clone()).unwrap();
            let len = plain.len() as u64;
            let sealed = v.seal("a pack", &plain).unwrap();
            let open = |b: &[u8]| {
                let r = v.open_reader("a pack", std::io::Cursor::new(b.to_vec()), b.len() as u64).unwrap();
                (r, vault::plaintext_len(b.len() as u64).unwrap())
            };
            let (mut r, l) = open(&sealed);
            assert_eq!(l, len);
            let s = read_sides(&mut r, l).unwrap();
            assert!(s.index.len() == entries.len() && s.index.iter().zip(&entries).all(|(a, b)| a.same_file(b)));
            assert_eq!(s.index.iter().filter(|e| e.sidecar).count(), sidecars);
            for (name, b) in &files {
                let got = s.read(name).unwrap();
                assert_eq!(got.is_some(), name.ends_with(".json"), "{name}");
                assert!(got.is_none_or(|g| g == *b), "{name}");
            }
            let (mut r, l) = open(&sealed);
            assert_eq!(&read_notes(&mut r, l).unwrap()[..], &entries[..], "the notes too");
            assert_eq!(entries.iter().filter(|e| e.trimmed.is_some()).count(), 1);

            let both = |b: &[u8]| {
                let ((mut a, l), (mut c, _)) = (open(b), open(b));
                (read_sides(&mut a, l).is_ok(), read_notes(&mut c, l).is_ok())
            };
            let changed = |at: usize| {
                let mut b = sealed.clone();
                b[at] ^= 1;
                both(&b)
            };
            assert_eq!(changed(100), (false, false), "the index");
            assert_eq!(changed(sealed.len() - 1), (false, false), "the end");
            assert_eq!(changed(100_000), (true, true), "a log's bytes, which neither reads");
            let whole = vault::stream::CHUNK + vault::stream::TAG;
            for cut in [sealed.len() - 1, vault::stream::HEADER + 2 * whole, vault::stream::HEADER + whole] {
                assert_eq!(both(&sealed[..cut]), (false, false), "cut at {cut}");
            }
        }
    }

    #[test]
    fn a_name_twice_or_a_foreign_name_is_not_packed() {
        let n = "k1_20261108T100100Z_1.log.xz".to_string();
        assert!(build(vec![(n.clone(), z(b"a")), (n, z(b"b"))]).is_err());
        assert!(build(vec![("counts.json".to_string(), z(b"{}"))]).is_err());
    }

    /// `n` sidecars nearly the same.
    fn sidecars(n: u32) -> Vec<(String, Zeroizing<Vec<u8>>)> {
        let mut v = Vec::new();
        for i in 0..n {
            let side = format!(
                r#"{{"v":1,"vehicleKey":"k1","index":{i},"sha256":"{:064x}","prev":"{:064x}","buses":{{"0":"chassis","1":"vehicle"}},"signature":"{:0128x}"}}"#,
                u128::from(i) * 0x9e37_79b9_7f4a_7c15,
                u128::from(i) * 0x5851_f42d_4c95_7f2d,
                u128::from(i) * 0xda94_2042_e4dd_58b5
            );
            let (h, m, s) = (i / 3600, i / 60 % 60, i % 60);
            v.push((format!("k1_20261108T{h:02}{m:02}{s:02}Z_{i}.log.xz.json"), z(side.as_bytes())));
        }
        v
    }

    #[test]
    fn near_identical_sidecars_pack_to_a_fraction() {
        // (the second lot is over what is compressed at best)
        for n in [200, 2000] {
            let files = sidecars(n);
            let raw: usize = files.iter().map(|(_, b)| b.len()).sum();
            assert_eq!(raw > SIDES_AT_BEST, n == 2000, "{raw}");
            let (plain, _) = build(files.clone()).unwrap();
            assert!(plain.len() < raw * 2 / 3, "{} of {raw}", plain.len());
            let p = Pack::parse(plain).unwrap();
            for (name, bytes) in &files {
                assert_eq!(p.read(name).unwrap().unwrap().as_slice(), bytes.as_slice(), "{name}");
            }
        }
    }
}
