#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A columns body full of notes is decoded in bounded memory (alone in its test binary: it reads the process's peak
//! memory).

use logfmt::columns;

const NOTES: usize = 8_000_000;

/// The process's peak resident memory, bytes (Linux).
fn peak() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse::<u64>().ok().map(|kb| kb * 1024)
}

#[test]
fn a_body_full_of_notes_is_decoded_in_bounded_memory() {
    // no keys, the notes (each empty and before the first frame: two zero bytes), no frames; room for all of it at
    // once, so building it leaves no higher peak behind
    let mut body = Vec::with_capacity(16 << 20);
    body.extend_from_slice(columns::MAGIC);
    body.push(0);
    let mut n = NOTES;
    while n >= 0x80 {
        body.push((n & 0x7f) as u8 | 0x80);
        n >>= 7;
    }
    body.push(n as u8);
    body.resize(body.len() + 2 * NOTES + 1, 0);
    assert!(body.len() < 16 << 20);

    let before = peak();
    let mut given = 0;
    let whole = columns::decode_until(&body, columns::MAX_FRAMES, |l| {
        given += usize::from(l.is_empty());
        true
    });
    assert!(matches!(whole, Ok(true)), "{whole:?}");
    assert_eq!(given, NOTES);
    // (no /proc: nothing to measure with)
    if let (Some(before), Some(after)) = (before, peak()) {
        let grew = after - before;
        assert!(grew < 32 << 20, "the peak grew by {} MiB", grew >> 20);
    }
}
