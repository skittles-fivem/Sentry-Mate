//! The C allocator, kept from holding on to memory the server freed.
//!
//! On Linux with glibc the server's memory comes from glibc's malloc. glibc gives each thread that allocates while
//! the others hold their arena an arena of its own, up to 8 per core (256 on 32 cores), and keeps what is freed in
//! them for later. The engine starts a thread per job, so over a day a busy server ends up with hundreds of arenas
//! holding gigabytes that are free but never given back: the process's memory (RSS) grows without a leak. So:
//!
//! - [`cap_arenas`], first thing in `main` (before any thread): at most [`ARENAS`] arenas, unless the owner set
//!   `MALLOC_ARENA_MAX` (glibc reads that itself, and it wins);
//! - [`start_trimmer`]: a thread that every [`TRIM_EVERY`] gives the freed pages back (`malloc_trim(0)`) when the
//!   freed memory still in the process is large next to what is in use ([`should_trim`]);
//! - [`figures`]: what the allocator holds, for `/system/health`.
//!
//! Elsewhere (the image's static musl binary, other systems) each of these does nothing and [`figures`] says
//! `"other"` with no numbers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The arenas glibc may make when the owner did not say (`MALLOC_ARENA_MAX`).
pub const ARENAS: u32 = 4;
/// How often the trimmer looks.
pub const TRIM_EVERY: Duration = Duration::from_secs(30);
/// Freed memory below this is never worth a trim.
pub const TRIM_FLOOR: u64 = 256 << 20;

/// What the allocator holds, as `/system/health` gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Figures {
    /// `"glibc"`, or `"other"` (then every figure is `None`).
    pub allocator: &'static str,
    /// Bytes in use by the program (allocated and not freed).
    pub in_use_bytes: Option<u64>,
    /// Bytes the allocator took from the system (its arenas and its own mappings). Pages a trim gave back stay
    /// counted here (glibc keeps the address space); [`Figures::resident_bytes`] shows what was given back.
    pub held_bytes: Option<u64>,
    /// Bytes freed and kept by the allocator for later.
    pub free_bytes: Option<u64>,
    /// The process's anonymous memory in RAM (`RssAnon`): the heap plus thread stacks and the like.
    pub resident_bytes: Option<u64>,
    /// The most arenas glibc may make (ours, or the owner's `MALLOC_ARENA_MAX`); `None` when not known.
    pub arenas_max: Option<u32>,
    /// When the trimmer last gave memory back (Unix ms), `None` before the first time.
    pub last_trim_ms: Option<u64>,
    /// The anonymous memory that trim gave back, in bytes.
    pub last_trim_released_bytes: Option<u64>,
    /// How many trims since the start.
    pub trims: u64,
}

/// Whether a trim is worth it: the freed memory still in RAM (the allocator's free bytes, at most what is resident
/// beyond what is in use) is over [`TRIM_FLOOR`] and over twice what is in use. After a trim the freed pages are not
/// resident any more, so the next look does not trim again until freed memory piles up again.
pub fn should_trim(in_use: u64, free: u64, resident: Option<u64>) -> bool {
    let retained = match resident {
        Some(r) => free.min(r.saturating_sub(in_use)),
        None => free,
    };
    retained > TRIM_FLOOR.max(in_use.saturating_mul(2))
}

static ARENAS_SET: AtomicU64 = AtomicU64::new(0);
static LAST_TRIM_MS: AtomicU64 = AtomicU64::new(0);
static LAST_RELEASED: AtomicU64 = AtomicU64::new(0);
static TRIMS: AtomicU64 = AtomicU64::new(0);

/// `MALLOC_ARENA_MAX` as glibc reads it (a positive number), when the owner set it.
fn arenas_from_env() -> Option<u32> {
    std::env::var("MALLOC_ARENA_MAX").ok()?.trim().parse::<u32>().ok().filter(|&n| n > 0)
}

/// Caps glibc's arenas at [`ARENAS`] unless `MALLOC_ARENA_MAX` is set. Call it first in `main`, before any thread
/// starts: threads that already have an arena keep it.
pub fn cap_arenas() {
    if std::env::var_os("MALLOC_ARENA_MAX").is_some() {
        // (glibc read it at its start: the owner's number stands)
        return;
    }
    if sys::set_arena_max(ARENAS) {
        ARENAS_SET.store(u64::from(ARENAS), Ordering::Relaxed);
    }
}

/// The process's `RssAnon`, from `/proc/self/status`.
fn resident_anon() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = text.lines().find(|l| l.starts_with("RssAnon:"))?;
    let kb: u64 = line.trim_start_matches("RssAnon:").trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb * 1024)
}

/// What the allocator holds now. It reads every arena (each locked for a moment): not for a hot path.
pub fn figures() -> Figures {
    let last = LAST_TRIM_MS.load(Ordering::Relaxed);
    let trims = TRIMS.load(Ordering::Relaxed);
    match sys::info() {
        None => Figures {
            allocator: "other",
            in_use_bytes: None,
            held_bytes: None,
            free_bytes: None,
            resident_bytes: None,
            arenas_max: None,
            last_trim_ms: None,
            last_trim_released_bytes: None,
            trims,
        },
        Some(i) => Figures {
            allocator: "glibc",
            in_use_bytes: Some(i.in_use),
            held_bytes: Some(i.held),
            free_bytes: Some(i.free),
            resident_bytes: resident_anon(),
            arenas_max: arenas_from_env().or(match ARENAS_SET.load(Ordering::Relaxed) {
                0 => None,
                n => u32::try_from(n).ok(),
            }),
            last_trim_ms: (last > 0).then_some(last),
            last_trim_released_bytes: (last > 0).then(|| LAST_RELEASED.load(Ordering::Relaxed)),
            trims,
        },
    }
}

/// One look of the trimmer: trims when [`should_trim`] says so (or always with `force`) and answers the anonymous
/// memory given back (`None`: no trim, or not glibc).
pub fn trim_pass(force: bool) -> Option<u64> {
    let i = sys::info()?;
    let before = resident_anon();
    if !force && !should_trim(i.in_use, i.free, before) {
        return None;
    }
    let t0 = std::time::Instant::now();
    sys::trim();
    let after = resident_anon();
    let released = match (before, after) {
        (Some(b), Some(a)) => b.saturating_sub(a),
        _ => 0,
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64);
    LAST_TRIM_MS.store(now.unwrap_or(1).max(1), Ordering::Relaxed);
    LAST_RELEASED.store(released, Ordering::Relaxed);
    TRIMS.fetch_add(1, Ordering::Relaxed);
    tracing::debug!(
        in_use = i.in_use,
        free = i.free,
        released,
        took_ms = t0.elapsed().as_millis() as u64,
        "gave freed memory back to the system"
    );
    Some(released)
}

/// Starts the trimmer thread (once; later calls do nothing). Nothing on other allocators.
pub fn start_trimmer() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if sys::info().is_none() {
        return;
    }
    STARTED.call_once(|| {
        let r = std::thread::Builder::new().name("heap-trim".into()).spawn(|| {
            loop {
                std::thread::sleep(TRIM_EVERY);
                trim_pass(false);
            }
        });
        if let Err(e) = r {
            tracing::warn!("can't start the memory trimmer: {e}");
        }
    });
}

/// glibc's own figures, summed over its arenas.
#[derive(Debug, Clone, Copy)]
struct Info {
    in_use: u64,
    held: u64,
    free: u64,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod sys {
    use super::Info;

    pub(super) fn set_arena_max(n: u32) -> bool {
        let Ok(n) = libc::c_int::try_from(n) else { return false };
        // SAFETY: mallopt takes a parameter and a value and changes the allocator's settings; any value is safe
        // (a bad one is refused with 0).
        #[allow(unsafe_code)]
        let r = unsafe { libc::mallopt(libc::M_ARENA_MAX, n) };
        r == 1
    }

    pub(super) fn trim() {
        // SAFETY: malloc_trim only gives free pages back to the system; it takes the arenas' locks itself.
        #[allow(unsafe_code)]
        unsafe {
            libc::malloc_trim(0);
        }
    }

    pub(super) fn info() -> Option<Info> {
        // SAFETY: mallinfo2 reads the arenas' counters under their locks and answers a plain struct by value.
        #[allow(unsafe_code)]
        let m = unsafe { libc::mallinfo2() };
        Some(Info {
            in_use: (m.uordblks + m.hblkhd) as u64,
            held: (m.arena + m.hblkhd) as u64,
            free: m.fordblks as u64,
        })
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod sys {
    use super::Info;

    pub(super) fn set_arena_max(_: u32) -> bool {
        false
    }

    pub(super) fn trim() {}

    pub(super) fn info() -> Option<Info> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn little_freed_memory_is_left_alone() {
        assert!(!should_trim(10 * MB, 100 * MB, None));
        assert!(!should_trim(10 * MB, TRIM_FLOOR, None), "the floor itself is not over it");
        assert!(should_trim(10 * MB, TRIM_FLOOR + 1, None));
    }

    #[test]
    fn freed_memory_must_be_over_twice_what_is_in_use() {
        assert!(!should_trim(500 * MB, 900 * MB, None));
        assert!(!should_trim(500 * MB, 1000 * MB, None));
        assert!(should_trim(500 * MB, 1001 * MB, None));
        assert!(should_trim(150 * MB, 2200 * MB, None), "the probe's 2.2 GB free beside 150 MB in use");
    }

    #[test]
    fn freed_memory_already_given_back_does_not_trim_again() {
        // glibc still counts the pages a trim gave back as free: what is resident says they are gone
        assert!(!should_trim(100 * MB, 2000 * MB, Some(300 * MB)));
        assert!(should_trim(100 * MB, 2000 * MB, Some(2100 * MB)));
        // resident below what is in use (shared pages, a racing read) counts as nothing retained
        assert!(!should_trim(100 * MB, 2000 * MB, Some(50 * MB)));
    }

    #[test]
    fn huge_figures_do_not_overflow() {
        assert!(!should_trim(u64::MAX, u64::MAX, None));
        assert!(!should_trim(u64::MAX, u64::MAX, Some(u64::MAX)));
    }

    #[test]
    fn the_figures_name_the_allocator() {
        let f = figures();
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            assert_eq!(f.allocator, "glibc");
            assert!(f.in_use_bytes.is_some_and(|n| n > 0));
            assert!(f.held_bytes.is_some_and(|n| n > 0) && f.free_bytes.is_some());
        } else {
            assert_eq!(f.allocator, "other");
            assert_eq!(f.in_use_bytes, None);
        }
    }
}
