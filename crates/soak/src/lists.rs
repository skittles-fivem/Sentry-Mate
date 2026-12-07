//! The lists probe: every [`EVERY`] while the run goes (the history's settle included), the list of cars as the Cars
//! page asks for it and the attention list (`PATHS`), each read timed from a loopback address of the probe's own
//! ([`SOURCE`]), one read at a time and unpaced (two reads in 10 s: far under the server's request rate per address).
//! A server busy with a backlog of logs once left these lists without an answer for over a minute. A read slower than
//! [`SLOW_MS`], or unanswered, or not `2xx`, fails the run unless it overlapped a restart's window (from its start
//! until the restart grace after the server listened again) or a host freeze (as a stall is excused). Each minute's
//! p50, p99 and max go to `summary.log` as the minute ends, and the whole run's to `report.json` (`lists`).

use crate::http::Web;
use crate::state::{FREEZE_LEAD_MS, Restart, Rules, S, with};
use crate::util::{Stop, nap, now_ms, quantile, utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// What the probe reads: the first page of the list of cars, as the Cars page asks for it, and the attention list.
pub const PATHS: [&str; 2] = ["/api/v1/cars?limit=50", "/api/v1/fleet/attention"];
/// How often it reads them.
pub const EVERY: Duration = Duration::from_secs(10);
/// A read slower than this fails the run (outside a restart's window or a host freeze).
pub const SLOW_MS: u64 = 2_000;
/// How long a read is waited for before it counts as unanswered.
const TIMEOUT: Duration = Duration::from_secs(60);
/// The probe's own loopback address: not the run's (127.0.0.1), the stall captures' client's (127.0.0.2), a capture
/// slot's (127.0.0.10 on) or a bridge's (127.1.x.x).
pub const SOURCE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);
/// The probe's connections at once (one read at a time).
const AT_ONCE: usize = 1;
const _: () = assert!(AT_ONCE <= crate::watch::SERVER_MAX_PER_ADDRESS);
const _: () = assert!(SOURCE.octets()[3] > 2 && SOURCE.octets()[3] < crate::watch::CAPTURE_SRC_BASE);
/// Reads kept for the report at most (a run of a week reads 120 960).
const KEEP: usize = 200_000;

/// A probe's timed span from `from` to `to` (ms) overlapped a restart's window (from its start until the grace after
/// the server listened again) or a host freeze (from [`FREEZE_LEAD_MS`] before it until the grace after it): a slow or
/// failed answer in it is excused (the lists probe's and the page-load probe's alike).
pub fn excused(from: u64, to: u64, restarts: &[Restart], freezes: &[(u64, u64)], rules: &Rules) -> bool {
    restarts.iter().any(|r| r.at_ms <= to && from <= r.back_ms() + rules.grace_ms)
        || freezes.iter().any(|&(a, b)| a.saturating_sub(FREEZE_LEAD_MS) <= to && from <= b + rules.grace_ms)
}

/// One timed read of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub path: &'static str,
    /// When it went out.
    pub at_ms: u64,
    /// From then until its answer, or until it failed.
    pub ms: u64,
    /// The answer's status (None: no answer, `error` says why).
    pub status: Option<u16>,
    /// The start of a failed answer's body, or why there was none.
    pub error: String,
}

impl Probe {
    /// Slower than [`SLOW_MS`], unanswered or not `2xx`.
    pub fn failed(&self) -> bool {
        self.ms > SLOW_MS || self.status.is_none_or(|s| !(200..300).contains(&s))
    }

    /// The read overlapped a restart's window (from its start until the grace after the server listened again) or a
    /// host freeze (from [`FREEZE_LEAD_MS`] before it until the grace after it).
    pub fn excused(&self, restarts: &[Restart], freezes: &[(u64, u64)], rules: &Rules) -> bool {
        excused(self.at_ms, self.at_ms + self.ms, restarts, freezes, rules)
    }

    fn json(&self) -> Value {
        json!({ "path": self.path, "at": utc(self.at_ms), "at_ms": self.at_ms, "ms": self.ms, "status": self.status,
                "error": self.error })
    }
}

/// The probe until the run stops: `web` its client (from [`SOURCE`], unpaced), each minute's line appended to
/// `summary`, each read kept in the run's state (`lists`).
pub async fn run(web: Arc<Web>, s: S, summary: PathBuf, mut stop: Stop) {
    // (a sign-in that fails, the server restarting say, is made again by the first read that needs it)
    let _ = web.sign_in().await;
    let mut minute = Minute::default();
    loop {
        let round = tokio::time::Instant::now();
        for path in PATHS {
            let p = read(&web, path).await;
            if let Some(line) = minute.add(&p) {
                append(&summary, &line);
            }
            with(&s, |sh| {
                if sh.lists.len() < KEEP {
                    sh.lists.push(p);
                }
            });
        }
        if nap(&mut stop, EVERY.saturating_sub(round.elapsed())).await {
            break;
        }
    }
    if let Some(line) = minute.flush() {
        append(&summary, &line);
    }
}

/// One read of `path`, timed. A session the server lost (a restart) is made again and the read timed anew.
async fn read(web: &Web, path: &'static str) -> Probe {
    let mut signed_in_again = false;
    loop {
        let at_ms = now_ms();
        let t = tokio::time::Instant::now();
        let r = web.raw("GET", path, &[], &[], false, TIMEOUT).await;
        let ms = t.elapsed().as_millis() as u64;
        let r = match r {
            Ok(r) => r,
            Err(e) => return Probe { path, at_ms, ms, status: None, error: e },
        };
        if r.status == 401 && r.code() == "not_signed_in" && !signed_in_again {
            signed_in_again = true;
            web.signed_in_again.fetch_add(1, Ordering::Relaxed);
            if web.sign_in().await.is_ok() {
                continue;
            }
        }
        let error = if r.ok() { String::new() } else { r.short() };
        return Probe { path, at_ms, ms, status: Some(r.status), error };
    }
}

/// `line` appended to `summary.log` (and printed) with the time, as the run's minute lines are.
pub(crate) fn append(summary: &Path, line: &str) {
    let at = utc(now_ms());
    println!("[{at}] {line}");
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(summary)
        .and_then(|mut f| std::io::Write::write_all(&mut f, format!("{at} {line}\n").as_bytes()));
}

pub(crate) fn minute_of(ms: u64) -> u64 {
    ms - ms % 60_000
}

pub(crate) fn ms32(ms: u64) -> u32 {
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// The reads of one minute, for its line.
#[derive(Debug, Default)]
struct Minute {
    start_ms: u64,
    reads: Vec<Probe>,
}

impl Minute {
    /// Keeps a read: the line of the minute before when this read is the first of a new minute.
    fn add(&mut self, p: &Probe) -> Option<String> {
        let m = minute_of(p.at_ms);
        let line = if m == self.start_ms { None } else { self.flush() };
        self.start_ms = m;
        self.reads.push(p.clone());
        line
    }

    /// The line of the reads kept (None: none), and they are let go.
    fn flush(&mut self) -> Option<String> {
        if self.reads.is_empty() {
            return None;
        }
        let words: Vec<String> = PATHS
            .iter()
            .map(|path| {
                let st = Stats::of(self.reads.iter().filter(|p| p.path == *path));
                format!("{} {}", path.trim_start_matches("/api/v1/"), st.words())
            })
            .collect();
        self.reads.clear();
        Some(format!("lists {}: {}", utc(self.start_ms), words.join(", ")))
    }
}

/// Some reads' times (ms) and how many failed ([`Probe::failed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stats {
    n: usize,
    p50: u32,
    p99: u32,
    max: u32,
    failed: usize,
}

impl Stats {
    fn of<'a>(reads: impl Iterator<Item = &'a Probe>) -> Stats {
        let mut ms = Vec::new();
        let mut failed = 0;
        for p in reads {
            ms.push(ms32(p.ms));
            failed += usize::from(p.failed());
        }
        let max = ms.iter().max().copied().unwrap_or(0);
        Stats { n: ms.len(), p50: quantile(&mut ms, 0.5), p99: quantile(&mut ms, 0.99), max, failed }
    }

    fn words(&self) -> String {
        format!("n {} p50 {} ms p99 {} ms max {} ms, {} failed", self.n, self.p50, self.p99, self.max, self.failed)
    }

    fn json(&self) -> Value {
        json!({ "n": self.n, "p50": self.p50, "p99": self.p99, "max": self.max, "failed": self.failed })
    }
}

/// `report.json`'s `lists` of the run's reads, and a failure line for each path with reads that failed outside a
/// restart's window or a host freeze ([`Probe::excused`]).
pub fn report(reads: &[Probe], restarts: &[Restart], freezes: &[(u64, u64)], rules: &Rules) -> (Value, Vec<String>) {
    let mut paths = serde_json::Map::new();
    let mut failures = Vec::new();
    for path in PATHS {
        let mine: Vec<&Probe> = reads.iter().filter(|p| p.path == path).collect();
        let (excused, counted): (Vec<&Probe>, Vec<&Probe>) =
            mine.iter().copied().filter(|p| p.failed()).partition(|p| p.excused(restarts, freezes, rules));
        if let Some(worst) = counted.iter().max_by_key(|p| p.ms) {
            failures.push(format!(
                "{path}: {} reads over {} s, unanswered or failed outside a restart (the slowest {} ms at {}: {})",
                counted.len(),
                SLOW_MS / 1000,
                worst.ms,
                utc(worst.at_ms),
                match worst.status {
                    Some(st) if worst.error.is_empty() => st.to_string(),
                    Some(st) => format!("{st} {}", worst.error),
                    None => worst.error.clone(),
                }
            ));
        }
        let mut j = Stats::of(mine.iter().copied()).json();
        j["failed_excused"] = json!(excused.len());
        j["failed_counted"] = json!(counted.iter().take(100).map(|p| p.json()).collect::<Vec<_>>());
        paths.insert(path.to_string(), j);
    }
    let mut minutes: BTreeMap<u64, Vec<&Probe>> = BTreeMap::new();
    for p in reads {
        minutes.entry(minute_of(p.at_ms)).or_default().push(p);
    }
    let minutes: Vec<Value> = minutes
        .iter()
        .map(|(m, ps)| {
            let mut j = json!({ "minute": utc(*m) });
            for path in PATHS {
                j[path] = Stats::of(ps.iter().copied().filter(|p| p.path == path)).json();
            }
            j
        })
        .collect();
    let section = json!({
        "every_s": EVERY.as_secs(), "slow_ms": SLOW_MS, "source_address": SOURCE.to_string(),
        "paths": paths, "minutes": minutes,
    });
    (section, failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-01T00:00:00Z.
    const T: u64 = 1_767_225_600_000;

    fn probe(path: &'static str, at_ms: u64, ms: u64, status: Option<u16>) -> Probe {
        Probe { path, at_ms, ms, status, error: if status == Some(200) { String::new() } else { "made up".into() } }
    }

    #[test]
    fn each_minute_has_its_line_once_it_ends() {
        let mut m = Minute::default();
        let (cars, attention) = (PATHS[0], PATHS[1]);
        assert_eq!(m.add(&probe(cars, T + 1_000, 120, Some(200))), None);
        assert_eq!(m.add(&probe(attention, T + 1_200, 80, Some(200))), None);
        assert_eq!(m.add(&probe(cars, T + 11_000, 2_500, Some(200))), None);
        // the next minute's first read ends the minute before
        let line = m.add(&probe(cars, T + 61_000, 90, Some(200))).expect("the first minute's line");
        assert_eq!(
            line,
            "lists 2026-01-01T00:00:00Z: cars?limit=50 n 2 p50 2500 ms p99 2500 ms max 2500 ms, 1 failed, \
             fleet/attention n 1 p50 80 ms p99 80 ms max 80 ms, 0 failed"
        );
        let last = m.flush().expect("the last minute's line");
        assert!(last.starts_with("lists 2026-01-01T00:01:00Z: cars?limit=50 n 1 p50 90 ms"), "{last}");
        assert!(last.ends_with("fleet/attention n 0 p50 0 ms p99 0 ms max 0 ms, 0 failed"), "{last}");
        assert_eq!(m.flush(), None, "nothing left");
    }

    #[test]
    fn a_slow_or_failed_read_fails_the_run_outside_a_restart_or_a_freeze() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
        let cars = PATHS[0];
        // a restart at T + 100 s, back 20 s later; a host freeze from T + 600 s to T + 610 s
        let restart = Restart {
            kind: "kill",
            why: "chaos",
            at_ms: T + 100_000,
            stop_ms: 10,
            down_ms: 20_000,
            needed_kill: false,
            failed: false,
        };
        let freezes = [(T + 600_000, T + 610_000)];
        let reads = vec![
            // fast: fine wherever it is
            probe(cars, T, 300, Some(200)),
            // slow, unanswered or not 2xx inside the restart's window (to the grace after it was back): excused
            probe(cars, T + 99_000, 2_500, Some(200)),
            probe(cars, T + 105_000, 3, None),
            probe(cars, T + 200_000, 5_000, Some(503)),
            // slow while the host stood still (or just before): excused
            probe(cars, T + 580_000, 9_000, Some(200)),
            // slow, after the grace and away from the freeze: counted, the slowest named
            probe(cars, T + 300_000, 2_001, Some(200)),
            probe(cars, T + 310_000, 7_000, Some(200)),
            // not 2xx, fast: counted
            probe(cars, T + 320_000, 40, Some(500)),
            // unanswered: counted
            probe(PATHS[1], T + 330_000, 60_000, None),
        ];
        assert!(!reads[0].failed());
        assert!(reads[1..].iter().all(Probe::failed));
        let (j, failures) = report(&reads, &[restart], &freezes, &rules);
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(failures[0].starts_with("/api/v1/cars?limit=50: 3 reads over 2 s"), "{failures:?}");
        assert!(failures[0].contains("the slowest 7000 ms at 2026-01-01T00:05:10Z: 200"), "{failures:?}");
        assert!(failures[1].starts_with("/api/v1/fleet/attention: 1 reads over 2 s"), "{failures:?}");
        assert!(failures[1].ends_with(": made up)"), "{failures:?}");
        let c = &j["paths"][cars];
        assert_eq!((c["n"].clone(), c["failed"].clone(), c["failed_excused"].clone()), (json!(8), json!(7), json!(4)));
        assert_eq!(c["failed_counted"].as_array().map(Vec::len), Some(3));
        assert_eq!(c["max"], json!(9_000));
        assert_eq!(j["minutes"][0]["minute"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(j["minutes"][0][cars]["n"], json!(1));
        // none failed: no failure line
        let (_, none) = report(&reads[..1], &[], &[], &rules);
        assert!(none.is_empty());
    }

    #[test]
    fn the_probe_reads_from_an_address_of_its_own_before_the_history_settles() {
        // not the run's (127.0.0.1) nor the captures' client's (127.0.0.2), below the capture slots', not a bridge's
        let o = SOURCE.octets();
        assert_eq!(o[..3], [127, 0, 0]);
        assert!(o[3] > 2 && o[3] < crate::watch::CAPTURE_SRC_BASE, "{SOURCE}");
        // started before the run waits for the history to settle, from its own address
        let main = include_str!("main.rs");
        let started = main.find("lists::run(").expect("the probe started");
        assert!(started < main.find("let settle = settle(").expect("the settle"), "the probe starts before the settle");
        assert!(main.contains(".with_source(lists::SOURCE)"));
    }
}
