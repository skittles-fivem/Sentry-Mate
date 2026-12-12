//! The C allocator, kept from holding on to memory the server freed.
//!
//! On Linux with glibc the server's memory comes from glibc's malloc. glibc gives each thread that allocates while
//! the others hold their arena an arena of its own, up to 8 per core (256 on 32 cores), and keeps what is freed in
//! them for later. The engine starts a thread per job, so over a day a busy server ends up with hundreds of arenas
//! holding gigabytes that are free but never given back: the process's memory (RSS) grows without a leak. So:
//!
//! - [`cap_arenas`], first thing in `main` (before any thread): at most [`ARENAS`] arenas, unless the owner set
//!   `MALLOC_ARENA_MAX`, or `glibc.malloc.arena_max` in `GLIBC_TUNABLES` (glibc reads those itself, and whatever
//!   glibc makes of them stands: this crate then never changes the arenas);
//! - [`start_trimmer`]: a thread that every [`TRIM_EVERY`] (longer while reading the figures is slow, up to
//!   [`TRIM_EVERY_MAX`]) gives the freed pages back (`malloc_trim(0)`) when the freed memory still in the process is
//!   large next to what is in use ([`should_trim`]);
//! - [`figures`]: what the allocator holds, for `/system/health`.
//!
//! The figures come from `mallinfo2`, which glibc has since 2.33. It is looked up when the program runs, so a build
//! links and runs on an older glibc (2.28, 2.31): there the arenas are still capped, but there are no figures
//! (`"other"`) and no trimmer.
//!
//! **The published image does not use any of this.** Its binary is static, built with musl, where each of these does
//! nothing and [`figures`] says `"other"` with no numbers (as on other systems). Only a server built for Linux with
//! glibc (a development build, or one built by its owner) runs it.

mod clock;

pub use clock::clock_synced;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The arenas glibc may make when the owner did not say (`MALLOC_ARENA_MAX` or `GLIBC_TUNABLES`).
pub const ARENAS: u32 = 4;
/// How often the trimmer looks while reading the allocator's figures is quick.
pub const TRIM_EVERY: Duration = Duration::from_secs(30);
/// The longest the trimmer waits between looks: each look whose read of the figures took over [`TRIM_SLOW`] doubles
/// the wait, up to this; a quick one sets it back to [`TRIM_EVERY`].
pub const TRIM_EVERY_MAX: Duration = Duration::from_secs(600);
/// Freed memory below this is never worth a trim.
pub const TRIM_FLOOR: u64 = 256 << 20;
/// A trim, or a look at the allocator's figures, that takes longer than this is logged as a warning: it held the
/// arenas' locks (and the threads waiting on them) that long. A look that slow also makes the trimmer wait longer.
pub const TRIM_SLOW: Duration = Duration::from_millis(50);
/// At least one look in this many reads the figures, whatever `RssAnon` says ([`skip_look`]).
pub const FULL_LOOK_EVERY: u64 = 10;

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
    /// The most arenas glibc may make: ours ([`ARENAS`]), or the owner's when they set a plain decimal number
    /// (`MALLOC_ARENA_MAX`, or `glibc.malloc.arena_max` in `GLIBC_TUNABLES`); `None` when not known (the owner set
    /// something else, which glibc reads its own way).
    pub arenas_max: Option<u32>,
    /// When the trimmer last gave memory back (Unix ms), `None` before the first time.
    pub last_trim_ms: Option<u64>,
    /// The anonymous memory that trim gave back, in bytes.
    pub last_trim_released_bytes: Option<u64>,
    /// How long that trim took (ms), the arenas locked one after the other meanwhile.
    pub last_trim_took_ms: Option<u64>,
    /// How long the trimmer's last read of the allocator's figures took (ms), the arenas locked one after the other
    /// meanwhile; `None` before the first. A look that skips the read ([`trim_pass`]) leaves this as it was.
    pub last_look_took_ms: Option<u64>,
    /// How many trims since the start.
    pub trims: Option<u64>,
}

/// The freed memory still in RAM: the allocator's free bytes, at most what is resident beyond what is in use.
/// glibc still counts the pages a trim gave back as free, so what is resident bounds it.
pub fn retained(in_use: u64, free: u64, resident: Option<u64>) -> u64 {
    match resident {
        Some(r) => free.min(r.saturating_sub(in_use)),
        None => free,
    }
}

/// Whether a trim is worth it: the freed memory still in RAM ([`retained`]) is over [`TRIM_FLOOR`], over twice what
/// is in use, and over `baseline` (what was left of it after the last trim: [`retained`] then) by more than
/// [`TRIM_FLOOR`]. What is resident also counts anonymous memory malloc does not manage (the threads' stacks and the
/// like): that stays after a trim, and the baseline keeps it from passing the gate at every look.
pub fn should_trim(in_use: u64, free: u64, resident: Option<u64>, baseline: u64) -> bool {
    let r = retained(in_use, free, resident);
    r > TRIM_FLOOR.max(in_use.saturating_mul(2)) && r > baseline.saturating_add(TRIM_FLOOR)
}

/// Whether a look skips reading the figures: `RssAnon` (`resident`) has not grown by more than [`TRIM_FLOOR`] since
/// the last look that read them (`last_full`, `RssAnon` then, or after its trim), and fewer than
/// [`FULL_LOOK_EVERY`]` - 1` looks in a row (`skipped`) skipped it. A guess, not a proof: memory freed without
/// `RssAnon` growing (the program freeing what it had in use) is only seen at the next read, at most
/// [`FULL_LOOK_EVERY`] looks later.
pub fn skip_look(resident: u64, last_full: Option<u64>, skipped: u64) -> bool {
    match last_full {
        None => false,
        Some(l) => skipped.saturating_add(1) < FULL_LOOK_EVERY && resident <= l.saturating_add(TRIM_FLOOR),
    }
}

/// The trimmer's wait before its next look: twice `current` (at most [`TRIM_EVERY_MAX`]) after a read of the figures
/// (`look`) that took over [`TRIM_SLOW`], [`TRIM_EVERY`] after a quicker one, `current` when the look read nothing.
pub fn next_wait(current: Duration, look: Option<Duration>) -> Duration {
    match look {
        None => current,
        Some(l) if l > TRIM_SLOW => current.saturating_mul(2).min(TRIM_EVERY_MAX),
        Some(_) => TRIM_EVERY,
    }
}

static ARENAS_SET: AtomicU64 = AtomicU64::new(0);
static LAST_TRIM_MS: AtomicU64 = AtomicU64::new(0);
static LAST_RELEASED: AtomicU64 = AtomicU64::new(0);
static LAST_TOOK_MS: AtomicU64 = AtomicU64::new(0);
static TRIMS: AtomicU64 = AtomicU64::new(0);
/// How long the trimmer's last read of the figures took (ms); `u64::MAX` before the first.
static LOOK_TOOK_MS: AtomicU64 = AtomicU64::new(u64::MAX);
/// [`retained`] right after the last trim, lowered when it is seen lower since (0 before the first trim).
static BASELINE: AtomicU64 = AtomicU64::new(0);
/// `RssAnon` at the last look that read the figures (after its trim, if it trimmed), lowered when a look that skips the
/// read sees it lower since; `u64::MAX` before the first.
static LAST_FULL_RSS: AtomicU64 = AtomicU64::new(u64::MAX);
/// Looks in a row that skipped the read ([`skip_look`]).
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// Whether the owner set the arenas, and how many: `None` when they did not (no `MALLOC_ARENA_MAX`, or an empty
/// one, and no `glibc.malloc.arena_max` in `GLIBC_TUNABLES`), else `Some` of the number when it is a plain decimal one
/// ([`plain_number`]; the tunable's when both are set, its last one) and `Some(None)` when it is anything else.
/// glibc's reading of other values (hex, octal, signs, spaces, huge numbers) has changed between its versions, so
/// those are left to glibc and not guessed at. The tunable's number is reported only when every entry of
/// `GLIBC_TUNABLES` is well formed (not empty, one `=`): glibc rejects some malformed strings outright (seen on 2.43,
/// when a bad entry follows the tunable, and `MALLOC_ARENA_MAX` may then stand) and reads others in part.
fn owners_arenas(malloc_arena_max: Option<&str>, tunables: Option<&str>) -> Option<Option<u32>> {
    const NAME: &str = "glibc.malloc.arena_max";
    if let Some(t) = tunables.filter(|t| t.contains(NAME)) {
        let well_formed = t.split(':').all(|kv| kv.bytes().filter(|&b| b == b'=').count() == 1);
        let v = t.split(':').filter_map(|kv| kv.split_once('=')).rfind(|(k, _)| *k == NAME);
        return Some(v.filter(|_| well_formed).and_then(|(_, v)| plain_number(v)));
    }
    malloc_arena_max.filter(|m| !m.is_empty()).map(plain_number)
}

/// A positive decimal number with no sign, spaces or leading zero (which glibc would read as octal) that fits a
/// `u32`, as every glibc reads it.
fn plain_number(v: &str) -> Option<u32> {
    if v.is_empty() || v.starts_with('0') || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok()
}

/// [`owners_arenas`] from the process's environment. A value that is not UTF-8 is still set (and not a plain number).
fn owners_arenas_env() -> Option<Option<u32>> {
    let m = std::env::var_os("MALLOC_ARENA_MAX").map(|v| v.to_string_lossy().into_owned());
    let t = std::env::var_os("GLIBC_TUNABLES").map(|v| v.to_string_lossy().into_owned());
    owners_arenas(m.as_deref(), t.as_deref())
}

/// Caps glibc's arenas at [`ARENAS`] unless the owner set them at all ([`owners_arenas`]). Call it first in `main`,
/// before any thread starts: threads that already have an arena keep it.
pub fn cap_arenas() {
    if owners_arenas_env().is_some() {
        // (glibc read it at its start: whatever it made of it stands)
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

/// What the allocator holds now. It reads every arena (each locked while glibc walks its free chunks): not for a hot
/// path.
pub fn figures() -> Figures {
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
            last_trim_took_ms: None,
            last_look_took_ms: None,
            trims: None,
        },
        Some(i) => {
            let last = LAST_TRIM_MS.load(Ordering::Relaxed);
            Figures {
                allocator: "glibc",
                in_use_bytes: Some(i.in_use),
                held_bytes: Some(i.held),
                free_bytes: Some(i.free),
                resident_bytes: resident_anon(),
                arenas_max: match owners_arenas_env() {
                    Some(owners) => owners,
                    None => match ARENAS_SET.load(Ordering::Relaxed) {
                        0 => None,
                        n => u32::try_from(n).ok(),
                    },
                },
                last_trim_ms: (last > 0).then_some(last),
                last_trim_released_bytes: (last > 0).then(|| LAST_RELEASED.load(Ordering::Relaxed)),
                last_trim_took_ms: (last > 0).then(|| LAST_TOOK_MS.load(Ordering::Relaxed)),
                last_look_took_ms: match LOOK_TOOK_MS.load(Ordering::Relaxed) {
                    u64::MAX => None,
                    n => Some(n),
                },
                trims: Some(TRIMS.load(Ordering::Relaxed)),
            }
        }
    }
}

/// One look of the trimmer: trims when [`should_trim`] says so (or always with `force`) and answers the anonymous
/// memory given back (`None`: no trim, or not glibc).
///
/// Reading the allocator's figures (`mallinfo2`) locks each arena in turn while glibc walks its free chunks, so a look
/// that is not forced first reads `RssAnon` (no lock) and skips the read when:
/// - `RssAnon` is not over [`TRIM_FLOOR`] past the baseline: [`retained`] is never above it, so no trim could pass.
///   That only happens while what is in use and retained together stay under about [`TRIM_FLOOR`], on a small server;
/// - or [`skip_look`] says so: `RssAnon` has not grown by [`TRIM_FLOOR`] since the last read, and that read was
///   fewer than [`FULL_LOOK_EVERY`] looks ago.
///
/// So on a large server (gigabytes in use) the figures are still read, under the arenas' locks, at least every
/// [`FULL_LOOK_EVERY`] looks, and at every look while `RssAnon` keeps growing. The read is timed
/// (`last_look_took_ms`) and logged as a warning over [`TRIM_SLOW`], as the trim is, and the trimmer
/// ([`start_trimmer`]) waits longer between looks while it is slow ([`next_wait`]).
pub fn trim_pass(force: bool) -> Option<u64> {
    pass(force).0
}

/// [`trim_pass`], also answering how long the read of the figures took (`None`: no read).
fn pass(force: bool) -> (Option<u64>, Option<Duration>) {
    let before = resident_anon();
    if let (false, Some(r)) = (force, before) {
        // (the baseline follows what is resident down too: what is retained is at most that)
        let baseline = BASELINE.fetch_min(r, Ordering::Relaxed).min(r);
        if r <= baseline.saturating_add(TRIM_FLOOR) {
            return (None, None);
        }
        let last_full = match LAST_FULL_RSS.load(Ordering::Relaxed) {
            u64::MAX => None,
            l => Some(l),
        };
        if skip_look(r, last_full, SKIPPED.load(Ordering::Relaxed)) {
            // (growth is measured from the lowest point since the read: memory given back and taken again counts)
            LAST_FULL_RSS.fetch_min(r, Ordering::Relaxed);
            SKIPPED.fetch_add(1, Ordering::Relaxed);
            return (None, None);
        }
    }
    SKIPPED.store(0, Ordering::Relaxed);
    let t0 = std::time::Instant::now();
    let Some(i) = sys::info() else { return (None, None) };
    let look = t0.elapsed();
    let look_ms = u64::try_from(look.as_millis()).unwrap_or(u64::MAX - 1).min(u64::MAX - 1);
    LOOK_TOOK_MS.store(look_ms, Ordering::Relaxed);
    if let Some(b) = before {
        LAST_FULL_RSS.store(b.min(u64::MAX - 1), Ordering::Relaxed);
    }
    if look > TRIM_SLOW {
        tracing::warn!(
            in_use = i.in_use,
            free = i.free,
            look_ms,
            "reading the allocator's figures held its locks for {look_ms} ms"
        );
    }
    let kept = retained(i.in_use, i.free, before);
    // (what malloc does not manage may have shrunk since the last trim: the baseline follows it down)
    let baseline = BASELINE.fetch_min(kept, Ordering::Relaxed).min(kept);
    if !force && !should_trim(i.in_use, i.free, before, baseline) {
        return (None, Some(look));
    }
    let t0 = std::time::Instant::now();
    sys::trim();
    let took = t0.elapsed();
    let after = resident_anon();
    if let Some(a) = after {
        LAST_FULL_RSS.store(a.min(u64::MAX - 1), Ordering::Relaxed);
    }
    let released = match (before, after) {
        (Some(b), Some(a)) => b.saturating_sub(a),
        _ => 0,
    };
    // (from the figures read before the trim, not a second read and its locks: a trim frees nothing in use, and glibc
    // still counts the pages it gave back as free, so what is resident now is what bounds it)
    let left = retained(i.in_use, i.free, after);
    BASELINE.store(left, Ordering::Relaxed);
    let took_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64);
    LAST_TRIM_MS.store(now.unwrap_or(1).max(1), Ordering::Relaxed);
    LAST_RELEASED.store(released, Ordering::Relaxed);
    LAST_TOOK_MS.store(took_ms, Ordering::Relaxed);
    TRIMS.fetch_add(1, Ordering::Relaxed);
    if took > TRIM_SLOW {
        tracing::warn!(
            in_use = i.in_use,
            free = i.free,
            released,
            left,
            took_ms,
            "giving freed memory back to the system held the allocator's locks for {took_ms} ms"
        );
    } else {
        tracing::debug!(
            in_use = i.in_use,
            free = i.free,
            released,
            left,
            took_ms,
            "gave freed memory back to the system"
        );
    }
    (Some(released), Some(look))
}

/// Starts the trimmer thread (once; later calls do nothing). Nothing without the allocator's figures (other
/// allocators, glibc before 2.33).
pub fn start_trimmer() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if sys::info().is_none() {
        return;
    }
    STARTED.call_once(|| {
        let r = std::thread::Builder::new().name("heap-trim".into()).spawn(|| {
            let mut wait = TRIM_EVERY;
            loop {
                std::thread::sleep(wait);
                let (_, look) = pass(false);
                let next = next_wait(wait, look);
                if next > wait {
                    tracing::info!(
                        "reading the allocator's figures is slow: the trimmer now looks every {} s",
                        next.as_secs()
                    );
                }
                wait = next;
            }
        });
        if let Err(e) = r {
            tracing::warn!("can't start the memory trimmer: {e}");
        }
    });
}

/// glibc's own figures, summed over its arenas.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(all(target_os = "linux", target_env = "gnu")), allow(dead_code))]
struct Info {
    in_use: u64,
    held: u64,
    free: u64,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod sys {
    use super::Info;
    use std::sync::OnceLock;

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

    type Mallinfo2 = unsafe extern "C" fn() -> libc::mallinfo2;

    /// glibc's `mallinfo2` (2.33 and later), looked up when the program runs: calling `libc::mallinfo2` would make
    /// the binary need it to link and to start.
    fn mallinfo2() -> Option<Mallinfo2> {
        static F: OnceLock<Option<Mallinfo2>> = OnceLock::new();
        *F.get_or_init(|| {
            // SAFETY: dlsym with RTLD_DEFAULT looks a symbol up in the loaded objects; the name is a C string.
            #[allow(unsafe_code)]
            let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallinfo2".as_ptr()) };
            if p.is_null() {
                return None;
            }
            // SAFETY: glibc's mallinfo2 is `struct mallinfo2 mallinfo2(void)`, which is what Mallinfo2 is.
            #[allow(unsafe_code)]
            let f = unsafe { std::mem::transmute::<*mut libc::c_void, Mallinfo2>(p) };
            Some(f)
        })
    }

    pub(super) fn info() -> Option<Info> {
        let f = mallinfo2()?;
        // SAFETY: mallinfo2 reads the arenas' counters under their locks and answers a plain struct by value.
        #[allow(unsafe_code)]
        let m = unsafe { f() };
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
        assert!(!should_trim(10 * MB, 100 * MB, None, 0));
        assert!(!should_trim(10 * MB, TRIM_FLOOR, None, 0), "the floor itself is not over it");
        assert!(should_trim(10 * MB, TRIM_FLOOR + 1, None, 0));
    }

    #[test]
    fn freed_memory_must_be_over_twice_what_is_in_use() {
        assert!(!should_trim(500 * MB, 900 * MB, None, 0));
        assert!(!should_trim(500 * MB, 1000 * MB, None, 0));
        assert!(should_trim(500 * MB, 1001 * MB, None, 0));
        assert!(should_trim(150 * MB, 2200 * MB, None, 0), "the probe's 2.2 GB free beside 150 MB in use");
    }

    #[test]
    fn freed_memory_already_given_back_does_not_trim_again() {
        // glibc still counts the pages a trim gave back as free: what is resident says they are gone
        assert!(!should_trim(100 * MB, 2000 * MB, Some(300 * MB), 0));
        assert!(should_trim(100 * MB, 2000 * MB, Some(2100 * MB), 0));
        // resident below what is in use (shared pages, a racing read) counts as nothing retained
        assert!(!should_trim(100 * MB, 2000 * MB, Some(50 * MB), 0));
    }

    #[test]
    fn memory_malloc_does_not_manage_does_not_trim_at_every_look() {
        // 600 MB of thread stacks and the like beside 50 MB in use, 2 GB counted free (most given back already)
        let (in_use, free, stacks) = (50 * MB, 2000 * MB, 600 * MB);
        let resident = Some(in_use + stacks);
        assert!(should_trim(in_use, free, resident, 0), "the first look trims: nothing known yet");
        // what was left after that trim is the stacks: the looks after leave it alone
        let baseline = retained(in_use, free, resident);
        assert_eq!(baseline, stacks);
        for _ in 0..10 {
            assert!(!should_trim(in_use, free, resident, baseline));
        }
        // freed memory piling up again past the baseline by the floor trims again, not before
        assert!(!should_trim(in_use, free, Some(in_use + stacks + TRIM_FLOOR), baseline));
        assert!(should_trim(in_use, free, Some(in_use + stacks + TRIM_FLOOR + 1), baseline));
    }

    #[test]
    fn huge_figures_do_not_overflow() {
        assert!(!should_trim(u64::MAX, u64::MAX, None, 0));
        assert!(!should_trim(u64::MAX, u64::MAX, Some(u64::MAX), 0));
        assert!(!should_trim(0, u64::MAX, None, u64::MAX));
        assert!(!skip_look(u64::MAX, Some(u64::MAX), u64::MAX));
        assert_eq!(next_wait(Duration::MAX, Some(Duration::MAX)), TRIM_EVERY_MAX);
    }

    #[test]
    fn a_look_skips_the_read_while_rss_is_flat_but_not_for_long() {
        let gb = 1 << 30;
        assert!(!skip_look(10 * gb, None, 0), "the first look reads");
        assert!(skip_look(10 * gb, Some(10 * gb), 0));
        assert!(skip_look(10 * gb + TRIM_FLOOR, Some(10 * gb), 0), "grown by the floor, not over it");
        assert!(!skip_look(10 * gb + TRIM_FLOOR + 1, Some(10 * gb), 0), "grown past it");
        assert!(skip_look(9 * gb, Some(10 * gb), 0), "shrunk");
        // a read at least every FULL_LOOK_EVERY looks
        let skips = (0..100).take_while(|&n| skip_look(10 * gb, Some(10 * gb), n)).count() as u64;
        assert_eq!(skips, FULL_LOOK_EVERY - 1);
    }

    #[test]
    fn the_trimmer_waits_longer_while_reading_is_slow() {
        let slow = Some(TRIM_SLOW + Duration::from_millis(1));
        let quick = Some(TRIM_SLOW);
        assert_eq!(next_wait(TRIM_EVERY, quick), TRIM_EVERY);
        assert_eq!(next_wait(TRIM_EVERY, None), TRIM_EVERY, "no read: no change");
        assert_eq!(next_wait(TRIM_EVERY, slow), TRIM_EVERY * 2);
        let mut w = TRIM_EVERY;
        for _ in 0..20 {
            w = next_wait(w, slow);
        }
        assert_eq!(w, TRIM_EVERY_MAX, "capped");
        assert_eq!(next_wait(w, None), TRIM_EVERY_MAX, "a skipped read keeps the wait");
        assert_eq!(next_wait(w, quick), TRIM_EVERY, "a quick read sets it back");
    }

    #[test]
    fn the_owners_arenas_are_left_to_glibc() {
        assert_eq!(owners_arenas(None, None), None);
        assert_eq!(owners_arenas(Some(""), None), None, "empty: not set");
        assert_eq!(owners_arenas(None, Some("glibc.malloc.arena_test=2")), None);
        assert_eq!(owners_arenas(Some(""), Some("glibc.malloc.check=0")), None);
        // a plain number is reported
        assert_eq!(owners_arenas(Some("2"), None), Some(Some(2)));
        assert_eq!(owners_arenas(Some("4294967295"), None), Some(Some(u32::MAX)));
        // anything else set is the owner's too (never capped over), but not reported: glibc's reading of it has
        // changed between its versions
        for other in
            [" 8 ", "8 ", "-1", "+4", "0", "00", "010", "0x10", "4x", "four", "99999999999999999999999", "4294967296"]
        {
            assert_eq!(owners_arenas(Some(other), None), Some(None), "{other:?}");
        }
        assert_eq!(owners_arenas(None, Some("glibc.malloc.arena_max=3")), Some(Some(3)));
        assert_eq!(
            owners_arenas(None, Some("glibc.malloc.check=0:glibc.malloc.arena_max=6:glibc.malloc.trim_threshold=1")),
            Some(Some(6))
        );
        assert_eq!(owners_arenas(None, Some("glibc.malloc.arena_max=2:glibc.malloc.arena_max=5")), Some(Some(5)));
        for other in [
            "glibc.malloc.arena_max=0",
            "glibc.malloc.arena_max=0x10",
            "glibc.malloc.arena_max",
            "glibc.malloc.arena_max=",
            // (a malformed entry: not reported; glibc 2.43 ignores these whole strings)
            "glibc.malloc.arena_max=3:junk",
            "glibc.malloc.arena_max=3::",
            "glibc.malloc.arena_max=3=4",
        ] {
            assert_eq!(owners_arenas(None, Some(other)), Some(None), "{other:?}");
        }
        // both: the tunable's when it is a plain number, else not known (glibc may fall back to MALLOC_ARENA_MAX)
        assert_eq!(owners_arenas(Some("2"), Some("glibc.malloc.arena_max=7")), Some(Some(7)));
        assert_eq!(owners_arenas(Some("2"), Some("glibc.malloc.arena_max=0")), Some(None));
        assert_eq!(owners_arenas(Some("2"), Some("glibc.malloc.arena_max=3:junk")), Some(None));
    }

    #[test]
    fn the_figures_name_the_allocator() {
        let f = figures();
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            assert_eq!(f.allocator, "glibc");
            assert!(f.in_use_bytes.is_some_and(|n| n > 0));
            assert!(f.held_bytes.is_some_and(|n| n > 0) && f.free_bytes.is_some());
            assert!(f.trims.is_some());
        } else {
            assert_eq!(f.allocator, "other");
            assert_eq!(f.in_use_bytes, None);
            assert_eq!(f.trims, None);
        }
    }
}
