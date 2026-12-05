//! Freed memory spread over many threads' arenas is given back by one trim pass (Linux with glibc only). Its own test
//! binary, one test: no other test's allocations move the figures.

#![cfg(all(target_os = "linux", target_env = "gnu"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

const MB: u64 = 1 << 20;
const THREADS: usize = 16;
/// About 200 MB in all.
const PER_THREAD: usize = 200 * (1 << 20) / THREADS;
const CHUNK: usize = 4000;
/// One chunk in this many stays allocated until the end: the freed chunks between can't fall back to the top of
/// their arena and be given back by free itself, as a busy server's are not.
const PIN_EVERY: usize = 64;

#[test]
fn a_trim_pass_gives_back_memory_freed_on_many_threads() {
    let threads: Vec<_> = (0..THREADS)
        .map(|t| {
            std::thread::spawn(move || {
                let mut all: Vec<Vec<u8>> = (0..PER_THREAD / CHUNK).map(|i| vec![(t + i) as u8 | 1; CHUNK]).collect();
                let sum: u64 = all.iter().map(|c| u64::from(c[CHUNK - 1])).sum();
                std::hint::black_box(sum);
                // free all but the pins
                let mut pins = Vec::new();
                for (i, c) in all.drain(..).enumerate() {
                    if i % PIN_EVERY == 0 {
                        pins.push(c);
                    }
                }
                pins
            })
        })
        .collect();
    let pins: Vec<Vec<Vec<u8>>> = threads.into_iter().map(|t| t.join().unwrap()).collect();

    let before = heap::figures();
    assert_eq!(before.allocator, "glibc");
    let free = before.free_bytes.unwrap();
    let resident = before.resident_bytes.unwrap();
    assert!(free >= 150 * MB, "about 200 MB freed and kept by the allocator: {before:?}");
    assert!(resident >= 150 * MB, "the freed memory still in RAM: {before:?}");

    // (200 MB is under the trimmer's floor of 256 MiB: its own look leaves it, so the pass is forced)
    assert_eq!(heap::trim_pass(false), None, "under the floor: {before:?}");
    let released = heap::trim_pass(true).expect("glibc trims");
    let after = heap::figures();
    assert!(released >= 150 * MB, "most of the 200 MB given back: {released} bytes; {before:?} -> {after:?}");
    assert!(after.resident_bytes.unwrap() + 150 * MB <= resident, "{before:?} -> {after:?}");
    assert_eq!(after.last_trim_released_bytes, Some(released));
    assert!(after.last_trim_ms.is_some() && after.last_trim_took_ms.is_some() && after.trims == Some(1));
    assert!(after.last_look_took_ms.is_some(), "the forced pass read the figures and timed it: {after:?}");
    // and the next look leaves it alone: the freed pages are not in RAM any more
    assert_eq!(heap::trim_pass(false), None, "{after:?}");
    drop(pins);
}
