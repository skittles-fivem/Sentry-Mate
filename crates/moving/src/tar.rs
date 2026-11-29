//! The tar framing of a plain export ([`crate::plain`]): POSIX ustar headers, each data file with a pax header before
//! it, so every byte of the archive follows from the list of files and their lengths (a download resumed from any
//! byte gets the same bytes). Any tar reader opens it (`tar -xf`, Windows' `tar.exe`, 7-Zip).
//!
//! ```text
//! archive = member* | 1,024 zero bytes
//! member  = [pax header block | pax records, padded to 512] | ustar header block | the file's bytes, padded to 512
//! ```
//!
//! The pax records a data file carries: `path` (the whole path, so any length fits), `size` (any size fits),
//! `mtime` (seconds and microseconds), `SENTRYMATE.kind` (`sealed`, `records` or `plain`: how the file is stored
//! on a server, so a restore stores it the same way again) and `SENTRYMATE.sha256` (of the member's bytes, checked
//! by a restore). The ustar header repeats what fits of them.

use std::io;

pub const BLOCK: u64 = 512;
/// The end of an archive: two zero blocks.
pub const END: u64 = 2 * BLOCK;

/// Bytes `n` takes when padded to whole blocks.
pub fn padded(n: u64) -> u64 {
    n.div_ceil(BLOCK) * BLOCK
}

/// One pax record: `"<len> <key>=<value>\n"`, where `<len>` counts the whole record, itself included.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let rest = key.len() + value.len() + 3;
    let mut len = rest + 1;
    while len.to_string().len() + rest != len {
        len += 1;
    }
    format!("{len} {key}={value}\n").into_bytes()
}

/// Writes `v` as octal into `field` (zero-padded, NUL at the end); 0 when it does not fit (pax carries it then).
fn octal(field: &mut [u8], v: u64) {
    let digits = field.len() - 1;
    let s = format!("{v:0digits$o}");
    if s.len() == digits {
        field[..digits].copy_from_slice(s.as_bytes());
    } else {
        field[..digits].fill(b'0');
    }
    field[digits] = 0;
}

/// A ustar header block for `name` (cut to what fits: pax carries the whole), `size` and `mtime` (seconds).
fn ustar(name: &str, size: u64, mtime: u64, flag: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    let n = name.as_bytes();
    // the last 99 bytes at most: a reader that ignores pax still finds the file's own name
    let cut = &n[n.len().saturating_sub(99)..];
    h[..cut.len()].copy_from_slice(cut);
    octal(&mut h[100..108], 0o600);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime);
    h[156] = flag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    h
}

/// The header bytes of a member: its pax header and its ustar header. `kind` is `None` for the archive's own files
/// (`README.txt`, `manifest.json`), which carry no pax header; `sha256` (hex) goes with a kind.
pub fn header(name: &str, size: u64, mtime_us: u64, kind: Option<&str>, sha256: &str) -> Vec<u8> {
    let mtime = mtime_us / 1_000_000;
    let mut out = Vec::with_capacity(1536);
    if let Some(kind) = kind {
        let mut pax = pax_record("path", name);
        pax.extend(pax_record("size", &size.to_string()));
        pax.extend(pax_record("mtime", &format!("{mtime}.{:06}", mtime_us % 1_000_000)));
        pax.extend(pax_record("SENTRYMATE.kind", kind));
        pax.extend(pax_record("SENTRYMATE.sha256", sha256));
        out.extend_from_slice(&ustar("PaxHeader", pax.len() as u64, mtime, b'x'));
        let plen = pax.len() as u64;
        out.extend(pax);
        out.resize(out.len() + (padded(plen) - plen) as usize, 0);
    }
    out.extend_from_slice(&ustar(name, size, mtime, b'0'));
    out
}

/// The length of a member's header bytes ([`header`]) without making them.
pub fn header_len(name: &str, size: u64, mtime_us: u64, kind: Option<&str>) -> u64 {
    header(name, size, mtime_us, kind, &"0".repeat(64)).len() as u64
}

/// A member read back ([`Reader`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub size: u64,
    pub mtime_us: u64,
    /// `SENTRYMATE.kind`, when it had one.
    pub kind: Option<String>,
    /// `SENTRYMATE.sha256`, when it had one.
    pub sha256: Option<String>,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a Sentry Mate plain export: {why}"))
}

fn parse_octal(f: &[u8]) -> io::Result<u64> {
    let s = std::str::from_utf8(f).map_err(|_| bad("a header number"))?;
    let s = s.trim_matches(|c: char| c == '\0' || c == ' ');
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| bad("a header number"))
}

fn check_sum(h: &[u8; 512]) -> io::Result<()> {
    let want = parse_octal(&h[148..156])?;
    let sum: u64 = h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { u64::from(b) }).sum();
    if sum != want {
        return Err(bad("a header's checksum"));
    }
    Ok(())
}

/// Parses pax records into (key, value) pairs.
fn parse_pax(mut b: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let sp = b.iter().position(|&c| c == b' ').ok_or_else(|| bad("a pax record"))?;
        let len: usize =
            std::str::from_utf8(&b[..sp]).ok().and_then(|s| s.parse().ok()).ok_or_else(|| bad("a pax record"))?;
        if len <= sp + 1 || len > b.len() || b[len - 1] != b'\n' {
            return Err(bad("a pax record"));
        }
        let rec = std::str::from_utf8(&b[sp + 1..len - 1]).map_err(|_| bad("a pax record"))?;
        let (k, v) = rec.split_once('=').ok_or_else(|| bad("a pax record"))?;
        out.push((k.to_string(), v.to_string()));
        b = &b[len..];
    }
    Ok(out)
}

/// Where a [`Reader`] is.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum At {
    /// Waiting for a header block (`pax`: the pax records read just before, for the member that follows).
    #[default]
    Header,
    /// Reading the pax records of `left` more bytes (then padding).
    Pax { left: u64, pad: u64 },
    /// A member's bytes: `left` more, then `pad` bytes of padding.
    Body { left: u64, pad: u64 },
    /// One zero block seen: the second must follow.
    Zero,
    /// The end: nothing more may come.
    End,
}

/// What [`Reader::feed`] found in the bytes given.
pub enum Event<'a> {
    /// A member begins.
    Begin(Member),
    /// Bytes of the member begun last.
    Data(&'a [u8]),
    /// The member begun last is whole.
    EndMember,
    /// The archive ended (its two zero blocks).
    End,
    /// A member and its padding are over, and nothing of the next has come: the reader's state is the default one
    /// here, so a restore can carry on from this byte. The number is how many of the bytes given were taken so far.
    Boundary(usize),
}

/// Reads an archive as its bytes come, a piece at a time, never holding a member's bytes: a state that can be saved
/// (a restore that carries on after a restart).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Reader {
    at: At,
    /// A header block or pax records not yet whole.
    #[serde(with = "crate::import::hexed")]
    partial: Vec<u8>,
    pax: Vec<(String, String)>,
}

/// The longest pax header a plain export has (a 1,024-byte path and a few numbers).
const MAX_PAX: u64 = 4096;

impl Reader {
    pub fn ended(&self) -> bool {
        self.at == At::End
    }

    /// Takes `bytes`, calling `each` for what they hold, in order.
    pub fn feed(&mut self, mut bytes: &[u8], each: &mut dyn FnMut(Event<'_>) -> io::Result<()>) -> io::Result<()> {
        let total = bytes.len();
        while !bytes.is_empty() {
            match self.at.clone() {
                At::End => return Err(bad("bytes after its end")),
                At::Body { left, pad } => {
                    if left > 0 {
                        let n = (left.min(bytes.len() as u64)) as usize;
                        each(Event::Data(&bytes[..n]))?;
                        bytes = &bytes[n..];
                        self.at = At::Body { left: left - n as u64, pad };
                        if left - n as u64 == 0 {
                            each(Event::EndMember)?;
                            if pad == 0 {
                                self.at = At::Header;
                                each(Event::Boundary(total - bytes.len()))?;
                            }
                        }
                    } else {
                        let n = (pad.min(bytes.len() as u64)) as usize;
                        if bytes[..n].iter().any(|&b| b != 0) {
                            return Err(bad("padding that isn't zeros"));
                        }
                        bytes = &bytes[n..];
                        if pad - n as u64 == 0 {
                            self.at = At::Header;
                            each(Event::Boundary(total - bytes.len()))?;
                        } else {
                            self.at = At::Body { left: 0, pad: pad - n as u64 };
                        }
                    }
                }
                At::Pax { left, pad } => {
                    let want = (left + pad) as usize - self.partial.len();
                    let n = want.min(bytes.len());
                    self.partial.extend_from_slice(&bytes[..n]);
                    bytes = &bytes[n..];
                    if self.partial.len() as u64 == left + pad {
                        self.pax = parse_pax(&self.partial[..left as usize])?;
                        self.partial.clear();
                        self.at = At::Header;
                    }
                }
                At::Header | At::Zero => {
                    let n = (512 - self.partial.len()).min(bytes.len());
                    self.partial.extend_from_slice(&bytes[..n]);
                    bytes = &bytes[n..];
                    if self.partial.len() < 512 {
                        continue;
                    }
                    let mut h = [0u8; 512];
                    h.copy_from_slice(&self.partial);
                    self.partial.clear();
                    if h.iter().all(|&b| b == 0) {
                        if self.at == At::Zero {
                            self.at = At::End;
                            each(Event::End)?;
                        } else {
                            self.at = At::Zero;
                        }
                        continue;
                    }
                    if self.at == At::Zero {
                        return Err(bad("a header after a zero block"));
                    }
                    check_sum(&h)?;
                    if &h[257..263] != b"ustar\0" {
                        return Err(bad("not a ustar header"));
                    }
                    let size = parse_octal(&h[124..136])?;
                    match h[156] {
                        b'x' => {
                            if !self.pax.is_empty() {
                                return Err(bad("two pax headers in a row"));
                            }
                            if size == 0 || size > MAX_PAX {
                                return Err(bad("a pax header too long"));
                            }
                            self.at = At::Pax { left: size, pad: padded(size) - size };
                        }
                        b'0' | 0 => {
                            let pax = std::mem::take(&mut self.pax);
                            let get = |k: &str| pax.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.clone());
                            let name = match get("path") {
                                Some(p) => p,
                                None => {
                                    let end = h[..100].iter().position(|&b| b == 0).unwrap_or(100);
                                    String::from_utf8(h[..end].to_vec()).map_err(|_| bad("a name"))?
                                }
                            };
                            let size = match get("size") {
                                Some(s) => s.parse().map_err(|_| bad("a pax size"))?,
                                None => size,
                            };
                            let mtime_us = match get("mtime") {
                                Some(t) => {
                                    let (s, f) = t.split_once('.').unwrap_or((&t, "0"));
                                    let s: u64 = s.parse().map_err(|_| bad("a pax time"))?;
                                    let f = format!("{f:0<6}");
                                    let f: u64 = f[..6].parse().map_err(|_| bad("a pax time"))?;
                                    s.saturating_mul(1_000_000).saturating_add(f)
                                }
                                None => parse_octal(&h[136..148])?.saturating_mul(1_000_000),
                            };
                            let kind = get("SENTRYMATE.kind");
                            let sha256 = get("SENTRYMATE.sha256");
                            each(Event::Begin(Member { name, size, mtime_us, kind, sha256 }))?;
                            let pad = padded(size) - size;
                            if size == 0 {
                                each(Event::EndMember)?;
                                self.at = At::Header;
                                each(Event::Boundary(total - bytes.len()))?;
                            } else {
                                self.at = At::Body { left: size, pad };
                            }
                        }
                        _ => return Err(bad("a member that isn't a file")),
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn archive(members: &[(&str, &[u8], u64, Option<&str>)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, body, t, kind) in members {
            let h = header(name, body.len() as u64, *t, *kind, &"ab".repeat(32));
            assert_eq!(h.len() as u64, header_len(name, body.len() as u64, *t, *kind));
            out.extend(h);
            out.extend_from_slice(body);
            out.resize(out.len() + (padded(body.len() as u64) - body.len() as u64) as usize, 0);
        }
        out.resize(out.len() + END as usize, 0);
        out
    }

    #[test]
    fn pax_records_count_themselves() {
        for v in ["", "a", &"x".repeat(90), &"y".repeat(1020)] {
            let r = pax_record("path", v);
            let s = String::from_utf8(r.clone()).unwrap();
            let n: usize = s.split(' ').next().unwrap().parse().unwrap();
            assert_eq!(n, r.len(), "{s}");
        }
    }

    #[test]
    fn an_archive_reads_back_in_any_pieces() {
        let long = format!("data/{}/x.log.xz", "a".repeat(300));
        let a = archive(&[
            ("README.txt", b"hello", 1_700_000_000_000_000, None),
            (&long, &[7u8; 1500], 1_700_000_000_123_456, Some("sealed")),
            ("data/empty", b"", 5, Some("plain")),
        ]);
        for piece in [1usize, 7, 511, 512, 513, 4096, a.len()] {
            let mut r = Reader::default();
            let mut got: Vec<(Member, Vec<u8>)> = Vec::new();
            let mut ended = false;
            for c in a.chunks(piece) {
                r.feed(c, &mut |e| {
                    match e {
                        Event::Begin(m) => got.push((m, Vec::new())),
                        Event::Data(d) => got.last_mut().unwrap().1.extend_from_slice(d),
                        Event::EndMember | Event::Boundary(_) => {}
                        Event::End => ended = true,
                    }
                    Ok(())
                })
                .unwrap();
            }
            assert!(ended && r.ended());
            assert_eq!(got.len(), 3);
            assert_eq!(got[0].0.name, "README.txt");
            assert_eq!(got[0].1, b"hello");
            assert_eq!(
                got[1].0,
                Member {
                    name: long.clone(),
                    size: 1500,
                    mtime_us: 1_700_000_000_123_456,
                    kind: Some("sealed".into()),
                    sha256: Some("ab".repeat(32)),
                }
            );
            assert_eq!(got[1].1, vec![7u8; 1500]);
            assert_eq!(got[2].0.size, 0);
        }
        // a changed byte in a header fails its checksum
        let mut b = a.clone();
        b[10] ^= 1;
        assert!(Reader::default().feed(&b, &mut |_| Ok(())).is_err());
        // bytes after the end
        let mut c = a.clone();
        c.push(1);
        assert!(Reader::default().feed(&c, &mut |_| Ok(())).is_err());
    }
}
