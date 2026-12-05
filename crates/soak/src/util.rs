//! Small things every part of the run uses: the error type, the clock, a seeded random source and a stop signal.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;

pub type Res<T> = Result<T, String>;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A lock that a panicked holder does not make unusable (the run goes on and reports).
pub fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// SplitMix64: the same seed gives the same choices, so a run's chaos can be played again with `--seed`.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// 0 to `n - 1` (0 when `n` is 0).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        items.get(self.below(items.len() as u64) as usize)
    }

    /// An exponential wait with this mean (at most 4 means, at least a tenth of one).
    pub fn wait(&mut self, mean: Duration) -> Duration {
        let x = -(1.0 - self.unit()).max(1e-9).ln();
        mean.mul_f64(x.clamp(0.1, 4.0))
    }

    /// A child source for one part of the run (its choices do not depend on another part's).
    pub fn fork(&mut self, salt: u64) -> Rng {
        Rng::new(self.next_u64() ^ salt.wrapping_mul(0xA24B_AED4_963E_E407))
    }
}

/// The run's stop signal: `true` once the run is to end.
pub type Stop = watch::Receiver<bool>;

pub fn stopped(s: &Stop) -> bool {
    *s.borrow()
}

/// Sleeps `d`, or less when the run stops meanwhile: `true` when it stopped.
pub async fn nap(s: &mut Stop, d: Duration) -> bool {
    if stopped(s) {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(d) => stopped(s),
        _ = s.changed() => true,
    }
}

/// `2026-12-04T10:11:12Z` of a time in ms.
pub fn utc(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The p-th quantile (0 to 1) of some values (sorted here), 0 when none.
pub fn quantile(v: &mut [u32], p: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    let i = ((v.len() - 1) as f64 * p).round() as usize;
    v.get(i.min(v.len() - 1)).copied().unwrap_or(0)
}
