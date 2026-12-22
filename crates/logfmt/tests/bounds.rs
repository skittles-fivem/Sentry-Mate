#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A small file crafted to unpack to far more than a real log of its size is refused or cut, and a read can be
//! stopped by its caller.

use logfmt::{Error, Format, Limits, Line, RATIO_FLOOR, columns, read_lines, read_log, read_log_while};
use std::io::Write;

fn pack(body: &[u8]) -> Vec<u8> {
    let mut w = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    w.write_all(body).unwrap();
    w.finish().unwrap()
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

/// A columns body of one key, no notes, and `frames` frames of no time step, key 0 and no data: all zero bytes
/// after the first time.
fn empty_frames(frames: u64) -> Vec<u8> {
    let mut b = columns::MAGIC.to_vec();
    b.push(1);
    b.push(8);
    b.extend_from_slice(b"can0 257");
    b.push(0);
    varint(&mut b, frames);
    varint(&mut b, 1_795_024_800_000_000 << 1);
    b.resize(b.len() + (frames as usize - 1) + 2 * frames as usize, 0);
    b
}

#[test]
fn millions_of_empty_frames_in_a_few_kilobytes_are_refused() {
    // 5.6 million frames, 16 MiB of body, a few KB packed: a real log of that size holds a few thousand
    let body = empty_frames(5_592_000);
    let xz = pack(&body);
    assert!(xz.len() < 64 * 1024, "{}", xz.len());
    let mut lines = 0u64;
    let r = read_log(&xz, Limits::default(), |_| lines += 1);
    assert!(r.is_err(), "decoded: {r:?}");
    assert_eq!(lines, 0, "no line given before the refusal");
}

#[test]
fn a_columns_body_with_more_frames_than_allowed_is_refused_before_it_is_decoded() {
    let body = empty_frames(1001);
    assert!(columns::decode_until(&body, 1000, |_| true).is_err());
    assert!(columns::decode_until(&body, 1001, |_| true).unwrap());
    let limits = Limits { max_frames: 1000, ..Limits::default() };
    assert!(read_log(&pack(&body), limits, |_| {}).is_err());
    let mut n = 0;
    let s = read_log(&pack(&body), Limits::default(), |_| n += 1).unwrap();
    assert_eq!((s.format, s.lines, n), (Format::Columns, 1001, 1001));
}

#[test]
fn candump_text_that_packs_too_well_is_cut() {
    let mut text = Vec::new();
    while text.len() < 16 << 20 {
        text.extend_from_slice(b"(1795024800.000000) can0 257#0000000000000000\n");
    }
    let xz = pack(&text);
    assert!((text.len() / xz.len()) as u64 > Limits::default().max_ratio);
    let mut bytes = 0u64;
    let s = read_log(&xz, Limits::default(), |l| bytes += l.len() as u64 + 1).unwrap();
    assert!(s.truncated, "{s:?}");
    let budget = (xz.len() as u64 * Limits::default().max_ratio).max(RATIO_FLOOR);
    assert!(bytes <= budget, "{bytes} > {budget}");
    // the same text with room for it reads whole
    let roomy = Limits { max_ratio: u64::MAX, ..Limits::default() };
    let s = read_log(&xz, roomy, |_| {}).unwrap();
    assert!(!s.truncated);
}

#[test]
fn the_caller_can_stop_a_read() {
    let mut text = Vec::new();
    for i in 0..1000 {
        text.extend_from_slice(format!("(1.{i:06}) can0 123#00\n").as_bytes());
    }
    let mut n = 0;
    let s = read_log_while(&pack(&text), Limits::default(), |_| {
        n += 1;
        n < 10
    })
    .unwrap();
    assert!(s.truncated && n == 10, "{s:?} {n}");
    let body = empty_frames(1000);
    let mut n = 0;
    let s = read_log_while(&pack(&body), Limits::default(), |_| {
        n += 1;
        n < 10
    })
    .unwrap();
    assert!(s.truncated && n == 10, "{s:?} {n}");
}

/// A columns body of one frame, with a note at each of these places.
fn notes_at(places: &[u64]) -> Vec<u8> {
    let mut b = columns::MAGIC.to_vec();
    b.extend_from_slice(b"\x01\x08can0 257");
    varint(&mut b, places.len() as u64);
    for &at in places {
        varint(&mut b, at);
        b.extend_from_slice(b"\x03# n");
    }
    b.extend_from_slice(&[1, 4, 0, 0]);
    b
}

#[test]
fn more_notes_declared_than_the_body_holds_is_refused() {
    let mut b = columns::MAGIC.to_vec();
    b.push(0);
    varint(&mut b, 60_000);
    for _ in 0..3 {
        b.push(0);
        varint(&mut b, 20_000);
        b.resize(b.len() + 20_000, b'n');
    }
    b.push(0);
    assert!(b.len() > 60_000, "the count is one the body's length allows");
    let mut lines = 0;
    let r = columns::decode_until(&b, 1000, |_| {
        lines += 1;
        true
    });
    assert!(matches!(r, Err(Error::Malformed("cut off"))), "{r:?}");
    assert!(read_log(&pack(&b), Limits::default(), |_| lines += 1).is_err());
    assert_eq!(lines, 0, "no line given before the refusal");
}

#[test]
fn notes_come_out_where_they_were_written() {
    let text = "# first\n# second\n(1.000001) can0 257#01\n(1.000002) can0 257#02\n# between\n# between too\n\
                # and a third\n(1.000003) can1 118#03\n# last\n# the very last";
    let lines: Vec<&str> = text.lines().collect();
    let xz = pack(&columns::encode(text.lines().map(str::as_bytes)));

    let mut read = Vec::new();
    let s = read_log(&xz, Limits::default(), |l| read.push(String::from_utf8(l.to_vec()).unwrap())).unwrap();
    assert_eq!((s.format, s.lines), (Format::Columns, 10));
    assert_eq!(read, lines);

    let mut parsed = Vec::new();
    assert_eq!(read_lines(&xz, Limits::default(), |l| parsed.push(format!("{l:?}"))).unwrap(), s);
    let want: Vec<String> = lines.iter().map(|l| format!("{:?}", Line::parse(l.as_bytes()))).collect();
    assert_eq!(parsed, want);

    // stopped among the notes: nothing more is given
    let mut n = 0;
    let s = read_log_while(&xz, Limits::default(), |_| {
        n += 1;
        n < 6
    })
    .unwrap();
    assert!(s.truncated && n == 6, "{s:?} {n}");
}

#[test]
fn notes_out_of_order_or_after_the_last_frame_are_refused() {
    let read = |places: &[u64]| {
        let mut lines = 0;
        let r = columns::decode_until(&notes_at(places), 1000, |_| {
            lines += 1;
            true
        });
        (r, lines)
    };
    let (r, lines) = read(&[0, 0, 1]);
    assert!(matches!(r, Ok(true)) && lines == 4, "{r:?} {lines}");
    let (r, lines) = read(&[0, 1, 0]);
    assert!(matches!(r, Err(Error::Malformed("notes out of order"))) && lines == 0, "{r:?} {lines}");
    let (r, lines) = read(&[0, 2]);
    assert!(matches!(r, Err(Error::Malformed("note after the last frame"))) && lines == 0, "{r:?} {lines}");
}
