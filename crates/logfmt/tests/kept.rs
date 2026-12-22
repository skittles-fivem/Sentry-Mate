#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A columns body read the quick ways (short time steps in one go, data of one length frame by frame, the frames
//! nobody reads never made) against a decoder written the plain way, one checked byte at a time in wide numbers: the
//! same lines, and the same refusals for the same reasons, also for bodies cut short or changed.

use logfmt::{Error, Given, Limits, Line, Summary, columns, read_kept_lines, read_lines_while};

struct Plain<'a> {
    rest: &'a [u8],
}

impl<'a> Plain<'a> {
    fn byte(&mut self) -> Result<u8, &'static str> {
        let (&b, rest) = self.rest.split_first().ok_or("cut off")?;
        self.rest = rest;
        Ok(b)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let (a, rest) = self.rest.split_at_checked(n).ok_or("cut off")?;
        self.rest = rest;
        Ok(a)
    }

    fn varint(&mut self, max_bytes: usize, too_long: &'static str) -> Result<u128, &'static str> {
        let mut v = 0u128;
        for i in 0..max_bytes {
            let c = self.byte()?;
            v |= u128::from(c & 0x7f) << (7 * i);
            if c < 0x80 {
                return Ok(v);
            }
        }
        Err(too_long)
    }

    fn small(&mut self) -> Result<usize, &'static str> {
        self.varint(8, "number too large").map(|v| v as usize)
    }

    fn count(&mut self, max: usize) -> Result<usize, &'static str> {
        self.small().and_then(|n| if n > max { Err("count out of range") } else { Ok(n) })
    }
}

/// Every line of a columns body, or why it is refused.
fn plain(body: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut r = Plain { rest: body.strip_prefix(columns::MAGIC.as_slice()).ok_or("not a columns log")? };
    let mut keys = Vec::new();
    for _ in 0..r.count(65_536)? {
        let n = r.count(64)?;
        keys.push(r.bytes(n)?);
    }
    let mut notes: Vec<(usize, &[u8])> = Vec::new();
    for _ in 0..r.count(body.len())? {
        let at = r.small()?;
        if notes.last().is_some_and(|n| at < n.0) {
            return Err("notes out of order");
        }
        let n = r.count(65_536)?;
        notes.push((at, r.bytes(n)?));
    }
    let frames = r.small()?;
    if frames as u64 > columns::MAX_FRAMES {
        return Err("too many frames");
    }
    if frames > r.rest.len() / 3 {
        return Err("count out of range");
    }
    if notes.last().is_some_and(|n| n.0 > frames) {
        return Err("note after the last frame");
    }
    let mut times = Vec::new();
    let mut t = 0i128;
    for _ in 0..frames {
        let z = r.varint(10, "varint too long")?;
        let half = (z >> 1) as i128;
        t += if z & 1 == 1 { -half - 1 } else { half };
        if !(0..1_000_000_000_000_000_000).contains(&t) {
            return Err("time out of range");
        }
        times.push(t);
    }
    let mut key_of = Vec::new();
    let mut groups: Vec<Vec<usize>> = vec![Vec::new(); keys.len()];
    for f in 0..frames {
        let k = r.small()?;
        groups.get_mut(k).ok_or("bad key index")?.push(f);
        key_of.push(k);
    }
    let mut lens = vec![0u8; frames];
    for &f in groups.iter().flatten() {
        lens[f] = r.byte()?;
        if lens[f] > 64 {
            return Err("data too long");
        }
    }
    if lens.iter().map(|&n| usize::from(n)).sum::<usize>() > r.rest.len() {
        return Err("data cut off");
    }
    let mut data: Vec<Vec<u8>> = vec![Vec::new(); frames];
    for g in &groups {
        for j in 0..64 {
            for &f in g.iter().filter(|&&f| lens[f] > j) {
                data[f].push(r.byte()?);
            }
        }
    }
    if !r.rest.is_empty() {
        return Err("trailing bytes");
    }
    let mut out = Vec::new();
    let mut notes = notes.into_iter().peekable();
    for f in 0..=frames {
        while let Some((_, n)) = notes.next_if(|n| n.0 == f) {
            out.push(n.to_vec());
        }
        if f < frames {
            let mut l = format!("({}.{:06}) ", times[f] / 1_000_000, times[f] % 1_000_000).into_bytes();
            l.extend_from_slice(keys[key_of[f]]);
            l.push(b'#');
            l.extend(data[f].iter().flat_map(|b| format!("{b:02X}").into_bytes()));
            out.push(l);
        }
    }
    Ok(out)
}

/// Which frames a caller keeps, by interface and id.
type Keep = fn(u8, u32) -> bool;
const KEEPS: [Keep; 4] = [|_, _| true, |_, _| false, |bus, _| bus == 0, |_, id| id == 0x123 || id > 0x7FF];

fn said(g: Given<'_>) -> String {
    match g {
        Given::Line(l) => format!("{l:?}"),
        Given::LeftOut { time_us, bus } => format!("left out: {time_us} on {bus}"),
    }
}

/// What a caller that keeps these frames and stops after `stop` lines is given of these lines, and the summary's
/// lines, lines skipped and whether it was stopped.
fn want(lines: &[Vec<u8>], keep: Keep, max_line: usize, stop: usize) -> (Vec<String>, (u64, u64, bool)) {
    let (mut out, mut skipped) = (Vec::new(), 0);
    for l in lines {
        if l.len() > max_line {
            skipped += 1;
        } else if !l.is_empty() {
            let line = Line::parse(l);
            out.push(match &line {
                Line::Frame(f) if !keep(f.bus, f.id) => said(Given::LeftOut { time_us: f.time_us, bus: f.bus }),
                l => said(Given::Line(l)),
            });
            if out.len() == stop {
                break;
            }
        }
    }
    let n = out.len();
    (out, (n as u64, skipped, n == stop))
}

fn reason(e: Error) -> &'static str {
    match e {
        Error::Malformed(why) => why,
        e => panic!("{e}"),
    }
}

/// Reads a body every way and compares with the plain decoder. Whether it was read.
fn check(body: &[u8], max_lines: &[usize], stops: &[usize], what: &str) -> bool {
    let by_plain = plain(body);
    let mut text = Vec::new();
    let r = columns::decode(body, |l| text.push(l.to_vec())).map_err(reason);
    assert_eq!(r.map(|()| text.clone()), by_plain, "{what}");
    assert!(by_plain.is_ok() || text.is_empty(), "{what}: lines given before the refusal");

    let xz = logfmt::pack(body, 0).unwrap();
    let figures = |s: Summary| (s.lines, s.skipped_long_lines, s.truncated);
    for &max_line in max_lines {
        let limits = Limits { max_line, ..Limits::default() };
        for &stop in stops {
            for (i, keep) in KEEPS.into_iter().enumerate() {
                let what = format!("{what}, keep {i}, lines up to {max_line}, stopped after {stop}");
                let mut got = Vec::new();
                let s = read_kept_lines(&xz, limits, keep, |g| {
                    got.push(said(g));
                    got.len() < stop
                });
                let got = s.map(|s| (got, figures(s))).map_err(reason);
                assert_eq!(got, by_plain.as_ref().map(|l| want(l, keep, max_line, stop)).map_err(|e| *e), "{what}");
            }
            let mut got = Vec::new();
            let s = read_lines_while(&xz, limits, |l| {
                got.push(format!("{l:?}"));
                got.len() < stop
            });
            let got = s.map(|s| (got, figures(s))).map_err(reason);
            assert_eq!(got, by_plain.as_ref().map(|l| want(l, KEEPS[0], max_line, stop)).map_err(|e| *e), "{what}");
        }
    }
    by_plain.is_ok()
}

const EVERY: &[usize] = &[usize::MAX];

/// Made-up lines: keys with data of one length and of several, odd keys, notes and times that step back.
fn odd_lines() -> Vec<String> {
    let mut out: Vec<String> = [
        "# canbridge v1 app=test",
        "(1767225600.000001) can0 123#0102030405060708",
        "(1767225600.000002) can1 7FF#",
        "(1767225600.000001) can0 123#1112131415161718",
        "(1767225599.900000) can1 0AA#01",
        "",
        "# dropped 3 frames",
        "(1767225600.000003) can1 0AA#010203",
        "(1767225600.000004) can0 1ABCDEF0#DEADBEEF",
        "(1767225600.000005) can1 7FF#",
        "(01767225600.000006) can1 0AA#00",
        "(1767225600.000007) can1 0AA#",
        "(1767225600.000008) can007 123#0A0B",
        "(1767225600.000009) can256 123#00",
        "(1767225600.000010) can0  123#00",
        "(1767225600.000011) can0 123) x#00",
        "(1767225600.000012) can1 0AA#0102030405060708",
        "(0.000000) can1 0AA#FF",
        "(999999999999.999999) can3 04F#0011",
        "(1767225601.000000) can0 123#2122232425262728",
    ]
    .map(String::from)
    .into();
    out.push(format!("(1767225601.000001) can0 123 x#{}", "AB".repeat(64)));
    out.push(format!("(1767225601.000002) can1 0AA#{}", "CD".repeat(64)));
    out.push("# clock wall=1767225602.000000 mono_ns=5000000000 end".into());
    out
}

fn body_of(lines: &[String]) -> Vec<u8> {
    columns::encode(lines.iter().map(String::as_bytes))
}

#[test]
fn odd_lines_come_as_the_plain_decoder_gives_them() {
    let lines = odd_lines();
    let body = body_of(&lines);
    let text: Vec<Vec<u8>> = lines.iter().map(|l| l.clone().into_bytes()).collect();
    assert_eq!(plain(&body).unwrap(), text);
    assert!(check(&body, &[512, 200, 60, 38, 30, 0], &[usize::MAX, 1, 2, 5, 18], "odd lines"));
}

#[test]
fn a_long_body_of_even_and_mixed_lengths_comes_as_the_plain_decoder_gives_it() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut t = 1_767_225_600_000_000u64;
    let mut lines = Vec::new();
    for i in 0..4_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        // (now and then a step back, as two buses' frames come)
        t = if x.is_multiple_of(11) { t - x % 900 } else { t + x % 3_000 };
        let k = (x >> 32) & 15;
        // half the keys always as long (one of them empty, one of 64 bytes), the others of any length
        let len = match k {
            0 => 0,
            1 => 64,
            2..8 => k as usize,
            _ => (x >> 40) as usize % 9,
        };
        let data: String = (0..len).map(|j| format!("{:02X}", (x >> (j % 57)) as u8)).collect();
        let id = 0x120 + k;
        lines.push(format!("({}.{:06}) can{} {id:03X}#{data}", t / 1_000_000, t % 1_000_000, k % 4));
        if i % 500 == 0 {
            lines.push(format!("# dropped {i} frames"));
        }
    }
    let body = body_of(&lines);
    let text: Vec<Vec<u8>> = lines.iter().map(|l| l.clone().into_bytes()).collect();
    assert_eq!(plain(&body).unwrap(), text);
    assert!(check(&body, &[512, 40], &[usize::MAX, 1_000], "a long body"));
}

#[test]
fn a_body_cut_short_or_changed_is_read_or_refused_as_the_plain_decoder_does() {
    let body = body_of(&odd_lines());
    let from = columns::MAGIC.len();
    let (mut read, mut refused) = (0, 0);
    let mut count = |ok: bool| if ok { read += 1 } else { refused += 1 };
    for at in from..body.len() {
        count(check(&body[..at], &[512], EVERY, &format!("cut at {at}")));
        for flip in [0x01, 0x10, 0x80, 0xFF] {
            let mut bad = body.clone();
            bad[at] ^= flip;
            count(check(&bad, &[512], EVERY, &format!("byte {at} changed by {flip:02X}")));
        }
        let mut longer = body.clone();
        longer.insert(at, 0);
        count(check(&longer, &[512], EVERY, &format!("a byte more at {at}")));
    }
    assert!(read > 100 && refused > 100, "{read} read, {refused} refused");
}

/// `v` as a varint of exactly `n` bytes, if it fits in them.
fn varint_of(v: u128, n: usize) -> Option<Vec<u8>> {
    let last = n - 1;
    (v >> (7 * n) == 0).then(|| (0..n).map(|i| ((v >> (7 * i)) as u8 & 0x7f) | (u8::from(i < last) << 7)).collect())
}

/// A body of these time steps as they are written, each a frame of one of two keys with a byte of data.
fn timed(steps: &[&[u8]]) -> Vec<u8> {
    let mut b = columns::MAGIC.to_vec();
    b.extend_from_slice(b"\x02\x08can0 123\x08can1 0AA\x00");
    b.push(steps.len() as u8);
    b.extend(steps.iter().flat_map(|s| s.iter()));
    b.extend((0..steps.len()).map(|f| (f % 2) as u8));
    b.extend(steps.iter().map(|_| 1));
    b.extend((0..steps.len()).map(|f| f as u8));
    b
}

#[test]
fn time_steps_of_every_length_are_read_or_refused_as_the_plain_decoder_does() {
    const LAST: u128 = 999_999_999_999_999_999;
    let steps: [u128; 14] = [
        0,
        1,
        2,
        (1 << 55) - 1,
        1 << 55,
        (1 << 56) - 1,
        1 << 56,
        1_767_225_600_000_000 << 1,
        LAST << 1,
        (LAST << 1) + 1,
        (LAST + 1) << 1,
        u64::MAX as u128 - 1,
        u64::MAX as u128,
        (1 << 70) - 1,
    ];
    let first = |t: u128| varint_of(t << 1, 9).unwrap();
    let (mut read, mut why) = (0, std::collections::BTreeSet::<&str>::new());
    // the step after a frame at the first time there is, one in the middle and the last there is
    for t in [0, 1, 1_767_225_600_000_000, LAST - 1, LAST] {
        for step in steps {
            for n in 1..=12 {
                let Some(written) = varint_of(step, n) else { continue };
                let body = timed(&[&first(t), &written, &[0]]);
                let what = format!("{step} after {t} in {n} bytes");
                let r = plain(&body);
                assert!(n <= 10 || r == Err("varint too long"), "{what}: {r:?}");
                if check(&body, &[512], EVERY, &what) {
                    read += 1;
                } else {
                    why.extend(r.err());
                }
            }
        }
    }
    assert!(read > 50, "{read}");
    assert_eq!(why.into_iter().collect::<Vec<_>>(), ["time out of range", "varint too long"]);
    // in as many bytes as it likes up to ten: the same time
    for n in 8..=10 {
        let body = timed(&[&varint_of(1_767_225_600_000_000 << 1, n).unwrap()]);
        assert_eq!(plain(&body).unwrap(), [b"(1767225600.000000) can0 123#00".to_vec()], "{n} bytes");
        assert!(check(&body, &[512], EVERY, "one frame"));
    }
}

#[test]
fn a_key_is_asked_for_once_and_only_when_it_has_frames() {
    let mut body = columns::MAGIC.to_vec();
    // three keys, the second without a frame; four frames
    body.extend_from_slice(b"\x03\x08can0 123\x08can0 124\x08can1 0AA\x00\x04\x02\x02\x02\x02\x00\x02\x02\x00");
    body.extend_from_slice(&[1, 1, 1, 1, 0xA0, 0xA1, 0xB0, 0xB1]);
    let asked = std::cell::RefCell::new(Vec::new());
    let mut got = Vec::new();
    let keep = |bus: u8, id: u32| {
        asked.borrow_mut().push((bus, id));
        bus == 0
    };
    read_kept_lines(&logfmt::pack(&body, 0).unwrap(), Limits::default(), keep, |g| {
        got.push(match g {
            Given::Line(Line::Frame(f)) => (f.time_us, f.bus, f.payload().to_vec()),
            Given::LeftOut { time_us, bus } => (time_us, bus, Vec::new()),
            g => panic!("{g:?}"),
        });
        true
    })
    .unwrap();
    assert_eq!(asked.into_inner(), [(0, 0x123), (1, 0x0AA)]);
    assert_eq!(got, [(1, 0, vec![0xA0]), (2, 1, vec![]), (3, 1, vec![]), (4, 0, vec![0xA1])]);
}
