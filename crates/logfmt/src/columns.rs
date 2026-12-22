//! The `canbridge-columns-xz/2` body (after xz): the same lines as a candump text log, kept as columns.
//!
//! Spec: SMO `docs/sentry-manager-format.md`, "Columns format". Decoding gives back exactly the candump text a
//! `/1` log of the same frames holds, in the same order. Anything malformed is refused. Decoding holds the body and
//! 9 bytes per frame besides the frames' data (the notes, times and keys are checked first and read again as the lines
//! go out, so none of them is kept as a list), and a body holds at most [`MAX_FRAMES`] frames (the caller can set
//! fewer), so a crafted file can't exhaust memory: the body's own size is bounded by the caller (`crate::Limits`, also
//! by how much it may unpack per packed byte).

use crate::Error;

/// The 20 bytes a columns body starts with.
pub const MAGIC: &[u8; 20] = b"CANBRIDGE-COLUMNS/2\n";
const MAX_KEYS: u64 = 65_536;
const MAX_KEY_BYTES: u64 = 64;
const MAX_DATA: u8 = 64;
const MAX_NOTE: u64 = 65_536;
const MAX_TIME_US: i64 = 999_999_999_999_999_999;
/// Frames one body may hold. The bridge closes a log at 48 MB of body, and a real frame takes 10 bytes or more
/// (a time, a key, a length and its data), so a real log holds under 5 million.
pub const MAX_FRAMES: u64 = 8_000_000;

/// Whether `body` (an unpacked log) is a columns log.
pub fn is_columns(body: &[u8]) -> bool {
    body.starts_with(MAGIC)
}

struct Reader<'a> {
    body: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, Error> {
        let b = *self.body.get(self.pos).ok_or(Error::Malformed("cut off"))?;
        self.pos += 1;
        Ok(b)
    }

    /// Unsigned LEB128 of up to ten bytes (as the reference decoder reads it, into a wide number).
    fn varint(&mut self) -> Result<u128, Error> {
        let mut v: u128 = 0;
        let mut shift = 0u32;
        loop {
            if shift > 63 {
                return Err(Error::Malformed("varint too long"));
            }
            let c = self.byte()?;
            v |= u128::from(c & 0x7f) << shift;
            if c & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }

    /// A varint of at most eight bytes, in one go: nearly all of them. `None` when it is longer or the body ends
    /// first (nothing is read then: [`Reader::varint`] says which).
    fn short_varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for (i, &c) in self.body[self.pos..].iter().take(8).enumerate() {
            v |= u64::from(c & 0x7f) << (7 * i);
            if c & 0x80 == 0 {
                self.pos += i + 1;
                return Some(v);
            }
        }
        None
    }

    /// Varints used for counts and indexes: at most eight bytes.
    fn small(&mut self) -> Result<u64, Error> {
        let mut v: u64 = 0;
        for i in 0..8u32 {
            let c = self.byte()?;
            v += u64::from(c & 0x7f) << (7 * i);
            if c & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error::Malformed("number too large"))
    }

    fn count(&mut self, max: u64) -> Result<usize, Error> {
        let n = self.small()?;
        self.count_of(n, max)
    }

    fn count_of(&self, n: u64, max: u64) -> Result<usize, Error> {
        if n > max {
            return Err(Error::Malformed("count out of range"));
        }
        usize::try_from(n).map_err(|_| Error::Malformed("count out of range"))
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.body.len() - self.pos {
            return Err(Error::Malformed("cut off"));
        }
        let b = &self.body[self.pos..self.pos + n];
        self.pos += n;
        Ok(b)
    }

    fn left(&self) -> usize {
        self.body.len() - self.pos
    }
}

/// Decodes a whole columns body and calls `on_line` with each line (without its LF), in the original order.
pub fn decode(body: &[u8], mut on_line: impl FnMut(&[u8])) -> Result<(), Error> {
    decode_until(body, MAX_FRAMES, |l| {
        on_line(l);
        true
    })
    .map(|_| ())
}

/// One time of the times column: the running time `t` moved by the zigzag delta read, checked.
fn next_time(r: &mut Reader<'_>, t: &mut i64) -> Result<u64, Error> {
    let Some(z) = r.short_varint() else { return next_time_long(r, t) };
    // (at most 56 bits, and `t` is within MAX_TIME_US: no overflow)
    let half = (z >> 1) as i64;
    *t += if z & 1 == 1 { -(half + 1) } else { half };
    if !(0..=MAX_TIME_US).contains(t) {
        return Err(Error::Malformed("time out of range"));
    }
    Ok(*t as u64)
}

/// [`next_time`] of a delta over eight bytes long, or one the body ends in: in wide numbers.
#[cold]
fn next_time_long(r: &mut Reader<'_>, t: &mut i64) -> Result<u64, Error> {
    let z = r.varint()?;
    let half = i128::try_from(z >> 1).map_err(|_| Error::Malformed("time out of range"))?;
    let wide = i128::from(*t) + if z & 1 == 1 { -(half + 1) } else { half };
    *t = i64::try_from(wide)
        .ok()
        .filter(|t| (0..=MAX_TIME_US).contains(t))
        .ok_or(Error::Malformed("time out of range"))?;
    Ok(*t as u64)
}

fn next_key(r: &mut Reader<'_>, key_count: usize) -> Result<usize, Error> {
    let k = r.small()?;
    if k >= key_count as u64 {
        return Err(Error::Malformed("bad key index"));
    }
    Ok(k as usize)
}

/// One note of the notes column: the frame it stands before and its text. `last` is the place of the note before it
/// (0 for the first one): a place never goes back.
fn next_note<'a>(r: &mut Reader<'a>, last: &mut u64) -> Result<(u64, &'a [u8]), Error> {
    let at = r.small()?;
    if at < *last {
        return Err(Error::Malformed("notes out of order"));
    }
    *last = at;
    let n = r.count(MAX_NOTE)?;
    Ok((at, r.bytes(n)?))
}

/// [`decode`] with at most `max_frames` frames (more is refused before anything is allocated for them), stopping
/// early when `on_line` returns false. `Ok(false)`: stopped early.
pub fn decode_until(body: &[u8], max_frames: u64, mut on_line: impl FnMut(&[u8]) -> bool) -> Result<bool, Error> {
    let mut line = Vec::with_capacity(160);
    let every = |_: &[u8]| None;
    parts_until(body, max_frames, every, |p| match p {
        Part::Note(l) => on_line(l),
        Part::Frame { time_us, text, data, .. } => {
            frame_line(&mut line, time_us, text, data);
            on_line(&line)
        }
        // (no key is left out)
        Part::LeftOut { .. } => true,
    })
}

/// One line of a columns body, before it is put back into text.
pub(crate) enum Part<'a> {
    /// A line that is not a frame, as it was written.
    Note(&'a [u8]),
    /// A frame: its time, its key (`can0 123`: the interface and the id, as the line has them; `key` is its place
    /// among the body's keys) and its data.
    Frame { time_us: u64, key: usize, text: &'a [u8], data: &'a [u8] },
    /// A frame of a key the caller leaves out: its time, the interface the caller gave for the key, the key and how
    /// many bytes of data it has.
    LeftOut { time_us: u64, bus: u8, text: &'a [u8], len: usize },
}

/// The candump line of a frame: `(seconds.microseconds) key#DATA`.
pub(crate) fn frame_line(line: &mut Vec<u8>, time_us: u64, key: &[u8], data: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    line.clear();
    line.push(b'(');
    line.extend_from_slice((time_us / 1_000_000).to_string().as_bytes());
    line.extend_from_slice(format!(".{:06}) ", time_us % 1_000_000).as_bytes());
    line.extend_from_slice(key);
    line.push(b'#');
    for &v in data {
        line.push(HEX[usize::from(v >> 4)]);
        line.push(HEX[usize::from(v & 15)]);
    }
}

/// How long [`frame_line`]'s line is, of a frame with `len` bytes of data.
pub(crate) fn frame_line_len(time_us: u64, key: &[u8], len: usize) -> usize {
    let mut secs = time_us / 1_000_000;
    let mut digits = 1;
    while secs >= 10 {
        secs /= 10;
        digits += 1;
    }
    1 + digits + 9 + key.len() + 1 + 2 * len
}

/// [`decode_until`] before the frames are put back into text: every line in order, a frame as its parts.
/// `left_out` is asked once for each key that has frames: `Some(interface)` when nobody reads them. Those come as
/// [`Part::LeftOut`], their data checked as any other's but never put together.
pub(crate) fn parts_until(
    body: &[u8],
    max_frames: u64,
    left_out: impl Fn(&[u8]) -> Option<u8>,
    mut on: impl FnMut(Part<'_>) -> bool,
) -> Result<bool, Error> {
    if !is_columns(body) {
        return Err(Error::Malformed("not a columns log"));
    }
    let mut r = Reader { body, pos: MAGIC.len() };

    let key_count = r.count(MAX_KEYS)?;
    let mut keys = Vec::with_capacity(key_count);
    for _ in 0..key_count {
        let n = r.count(MAX_KEY_BYTES)?;
        keys.push(r.bytes(n)?);
    }

    let note_count = r.count(body.len() as u64)?;
    // the notes are checked now and read again as the lines go out
    let notes_at = r.pos;
    let mut last_note = 0u64;
    for _ in 0..note_count {
        next_note(&mut r, &mut last_note)?;
    }

    // each frame takes at least 3 bytes (a time, a key, a length)
    let frames = r.small()?;
    if frames > max_frames {
        return Err(Error::Malformed("too many frames"));
    }
    let frames = r.count_of(frames, (r.left() / 3) as u64)?;
    if last_note > frames as u64 {
        return Err(Error::Malformed("note after the last frame"));
    }

    // the times are checked now and read again as the lines go out
    let times_at = r.pos;
    let mut t = 0i64;
    for _ in 0..frames {
        next_time(&mut r, &mut t)?;
    }

    // the keys too: counted per key now, read again for the order and for the lines
    let keys_at = r.pos;
    let mut start = vec![0usize; key_count + 1];
    for _ in 0..frames {
        start[next_key(&mut r, key_count)? + 1] += 1;
    }
    for k in 0..key_count {
        start[k + 1] += start[k];
    }

    // frames grouped by key, in their original order within each key
    let mut fill = start[..key_count].to_vec();
    let mut order = vec![0u32; frames];
    let mut kr = Reader { body, pos: keys_at };
    for f in 0..frames {
        let k = next_key(&mut kr, key_count)?;
        order[fill[k]] = u32::try_from(f).map_err(|_| Error::Malformed("too many frames"))?;
        fill[k] += 1;
    }
    drop(fill);

    let mut lens = vec![0u8; frames];
    for &f in &order {
        let n = r.byte()?;
        if n > MAX_DATA {
            return Err(Error::Malformed("data too long"));
        }
        lens[f as usize] = n;
    }
    let mut at = Vec::with_capacity(frames);
    let mut total = 0usize;
    for &n in &lens {
        at.push(u32::try_from(total).map_err(|_| Error::Malformed("data too long"))?);
        total += usize::from(n);
    }
    if total > r.left() {
        return Err(Error::Malformed("data cut off"));
    }
    let mut data = vec![0u8; total];
    let mut left = vec![None::<u8>; key_count];
    for k in 0..key_count {
        let group = &order[start[k]..start[k + 1]];
        if group.is_empty() {
            continue;
        }
        let (mut shortest, mut longest, mut sum) = (MAX_DATA, 0u8, 0usize);
        for &f in group {
            let n = lens[f as usize];
            (shortest, longest, sum) = (shortest.min(n), longest.max(n), sum + usize::from(n));
        }
        left[k] = left_out(keys[k]);
        if left[k].is_some() {
            r.bytes(sum)?;
            continue;
        }
        if shortest == longest {
            // every column has a byte of every frame (nearly every message is always as long): frame by frame
            let columns = r.bytes(sum)?;
            for (i, &f) in group.iter().enumerate().take(sum) {
                let a = at[f as usize] as usize;
                let own = columns[i..].iter().step_by(group.len());
                for (to, &b) in data[a..a + usize::from(longest)].iter_mut().zip(own) {
                    *to = b;
                }
            }
            continue;
        }
        for j in 0..longest {
            for &f in group {
                if lens[f as usize] > j {
                    data[at[f as usize] as usize + usize::from(j)] = r.byte()?;
                }
            }
        }
    }
    if r.left() != 0 {
        return Err(Error::Malformed("trailing bytes"));
    }
    drop(order);

    let (mut nr, mut last_note) = (Reader { body, pos: notes_at }, 0u64);
    let mut notes = (0..note_count).map(|_| next_note(&mut nr, &mut last_note));
    let mut note = notes.next().transpose()?;
    let (mut tr, mut kr) = (Reader { body, pos: times_at }, Reader { body, pos: keys_at });
    let mut t = 0i64;
    for f in 0..=frames {
        while let Some((_, text)) = note.filter(|n| n.0 == f as u64) {
            if !on(Part::Note(text)) {
                return Ok(false);
            }
            note = notes.next().transpose()?;
        }
        if f == frames {
            break;
        }
        let time_us = next_time(&mut tr, &mut t)?;
        let k = next_key(&mut kr, key_count)?;
        let (a, n) = (at[f] as usize, usize::from(lens[f]));
        let part = match left[k] {
            Some(bus) => Part::LeftOut { time_us, bus, text: keys[k], len: n },
            None => Part::Frame { time_us, key: k, text: keys[k], data: &data[a..a + n] },
        };
        if !on(part) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// A line in the exact frame form, split as (time µs, key, its data as hex), else `None` (it is kept as a note).
fn frame_parts(l: &[u8]) -> Option<(u64, &[u8], &[u8])> {
    let rest = l.strip_prefix(b"(")?;
    let close = rest.iter().position(|&c| c == b')')?;
    let (time, rest) = rest.split_at(close);
    let dot = time.iter().position(|&c| c == b'.')?;
    let (sec, usec) = (&time[..dot], &time[dot + 1..]);
    let digits = |s: &[u8]| !s.is_empty() && s.iter().all(u8::is_ascii_digit);
    if !digits(sec) || sec.len() > 12 || (sec.len() > 1 && sec[0] == b'0') || usec.len() != 6 || !digits(usec) {
        return None;
    }
    let rest = rest.strip_prefix(b") ")?;
    let hash = rest.iter().position(|&c| c == b'#')?;
    let (key, hexd) = (&rest[..hash], &rest[hash + 1..]);
    if key.is_empty() || key.len() > 64 || !key.iter().all(|c| (0x20..0x7f).contains(c) && *c != b'#') {
        return None;
    }
    if hexd.len() % 2 != 0 || hexd.len() > 128 || !hexd.iter().all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(c))
    {
        return None;
    }
    let t = std::str::from_utf8(sec).ok()?.parse::<u64>().ok()? * 1_000_000
        + std::str::from_utf8(usec).ok()?.parse::<u64>().ok()?;
    Some((t, key, hexd))
}

/// Encodes candump text lines (each without its LF) as a columns body, the way the CAN Bridge makes it: [`decode`]
/// gives the same lines back. (Used where a trimmed log is written, and to make up logs for the tests.)
pub fn encode<'a>(lines: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut keys: Vec<&[u8]> = Vec::new();
    let mut key_index: std::collections::HashMap<&[u8], u32> = std::collections::HashMap::new();
    // the notes column as it is written, and how many notes it holds
    let mut notes: Vec<u8> = Vec::new();
    let mut note_count = 0u64;
    let mut times: Vec<u64> = Vec::new();
    let mut key_of: Vec<u32> = Vec::new();
    // every frame's data one after the other; `at[f]` is where frame `f`'s starts, and the last one the end
    let mut data: Vec<u8> = Vec::new();
    let mut at: Vec<usize> = vec![0];
    for l in lines {
        match frame_parts(l) {
            Some((t, key, hexd)) => {
                let k = *key_index.entry(key).or_insert_with(|| {
                    keys.push(key);
                    (keys.len() - 1) as u32
                });
                times.push(t);
                key_of.push(k);
                // (only digits and A to F, looked at above)
                let digit = |c: u8| crate::line::hex_val(c).unwrap_or(0);
                data.extend(hexd.as_chunks::<2>().0.iter().map(|p| (digit(p[0]) << 4) | digit(p[1])));
                at.push(data.len());
            }
            None => {
                varint(&mut notes, times.len() as u64);
                varint(&mut notes, l.len() as u64);
                notes.extend_from_slice(l);
                note_count += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(16 + times.len() * 12);
    out.extend_from_slice(MAGIC);
    varint(&mut out, keys.len() as u64);
    for k in &keys {
        varint(&mut out, k.len() as u64);
        out.extend_from_slice(k);
    }
    varint(&mut out, note_count);
    out.extend_from_slice(&notes);
    drop(notes);
    varint(&mut out, times.len() as u64);
    let mut prev: i64 = 0;
    for &t in &times {
        let d = t as i64 - prev;
        prev = t as i64;
        varint(&mut out, ((d << 1) ^ (d >> 63)) as u64);
    }
    for &k in &key_of {
        varint(&mut out, u64::from(k));
    }
    // frames grouped by key, in order within each key
    let mut groups: Vec<Vec<usize>> = vec![Vec::new(); keys.len()];
    for (f, &k) in key_of.iter().enumerate() {
        groups[k as usize].push(f);
    }
    for g in &groups {
        for &f in g {
            out.push((at[f + 1] - at[f]) as u8);
        }
    }
    for g in &groups {
        let longest = g.iter().map(|&f| at[f + 1] - at[f]).max().unwrap_or(0);
        for j in 0..longest {
            for &f in g {
                if at[f] + j < at[f + 1] {
                    out.push(data[at[f] + j]);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    #[test]
    fn decodes_back_to_the_same_lines() {
        let text = "# canbridge v1 app=0.2.150\n# clock wall=1772409600.000000 mono_ns=5000\n\
                    (1772409600.001000) can0 118#0102030405060708\n(1772409600.000500) can1 3F3#AABBCC\n\
                    (1772409600.002000) can0 118#01\n(01772409600.002000) can0 118#01\n(1772409600.003000) can3 04F#\n\
                    # dropped 3 chunks of frames: logger fell behind\n(1772409600.004000) can0 12345678#00FF\n\
                    # clock wall=1772409660.000000 mono_ns=60000005000 end";
        let lines: Vec<&[u8]> = text.lines().map(str::as_bytes).collect();
        let body = encode(lines.iter().copied());
        let mut back: Vec<Vec<u8>> = Vec::new();
        decode(&body, |l| back.push(l.to_vec())).unwrap();
        let back: Vec<&[u8]> = back.iter().map(|l| l.as_slice()).collect();
        assert_eq!(back, lines);
    }

    #[test]
    fn encodes_to_exactly_these_bytes() {
        let long = [b'n'; 200];
        let lines: [&[u8]; 7] = [
            b"# a",
            b"(0.000002) can0 123#0A0B",
            b"# b",
            b"",
            b"(0.000001) can1 7FF#",
            b"(0.000003) can0 123#0C",
            &long,
        ];
        let mut want = MAGIC.to_vec();
        // the keys
        want.push(2);
        want.extend_from_slice(b"\x08can0 123\x08can1 7FF");
        // the notes: how many, then the place, length and text of each
        want.push(4);
        want.extend_from_slice(b"\x00\x03# a\x01\x03# b\x01\x00\x03\xC8\x01");
        want.extend_from_slice(&long);
        // the frames: how many, the time steps (+2, -1, +2), the keys, the lengths by key, the data by key
        want.extend_from_slice(&[3, 4, 1, 4, 0, 1, 0, 2, 1, 0, 0x0A, 0x0C, 0x0B]);
        assert_eq!(encode(lines), want);
    }
}
