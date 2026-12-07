//! The CPU the soak itself and the browsers it runs use, a minute at a time, beside each minute's latency: the bench
//! shares the machine with the server it measures, so a minute whose latency rose while the soak or its Chromium
//! were busy says so.
//!
//! Read from `/proc` every [`EVERY`]: the soak's own process (its threads' user and system time; not the time of
//! children it reaped, which would be the server's after each restart), and every process descended from it outside
//! the server's subtree (node and Chromium: the browser watcher and the page-load probe), each by its own time since
//! it was last seen. A process that ended since the last look loses what it used after that look (at most
//! [`EVERY`]); one first seen counts from its start. Off Linux (no `/proc`) every figure is 0.

use std::collections::HashMap;
use std::time::Duration;

/// How often `/proc` is read.
pub const EVERY: Duration = Duration::from_secs(2);

/// `/proc`'s clock ticks a second (`USER_HZ`, 100 on Linux).
pub const TICKS_PER_S: u64 = 100;

/// A process as its `/proc/<pid>/stat` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    /// Its own user and system time, ticks.
    pub ticks: u64,
    /// When it started (ticks after boot): a pid used again is another process.
    pub start: u64,
}

/// A `/proc/<pid>/stat` line read ([`Proc`]): the name is between the first `(` and the last `)` (it may hold spaces
/// and parentheses), then the state, the parent, ... `utime` and `stime` (fields 14 and 15) and `starttime` (22).
pub fn parse_stat(s: &str) -> Option<Proc> {
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let pid = s.get(..open)?.trim().parse().ok()?;
    let comm = s.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = s.get(close + 1..)?.split_whitespace().collect();
    // (rest[0] is field 3, the state)
    let field = |n: usize| rest.get(n - 3).and_then(|x| x.parse::<u64>().ok());
    Some(Proc { pid, ppid: u32::try_from(field(4)?).ok()?, comm, ticks: field(14)? + field(15)?, start: field(22)? })
}

/// Every process now (those that could not be read left out: ended meanwhile).
pub fn read_procs() -> Vec<Proc> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.filter_map(|e| {
        let e = e.ok()?;
        e.file_name().to_str()?.parse::<u32>().ok()?;
        parse_stat(&std::fs::read_to_string(e.path().join("stat")).ok()?)
    })
    .collect()
}

/// The processes descended from `root` outside the subtree of any process named `server` (the server and whatever it
/// runs): the soak's browsers.
pub fn browsers<'a>(procs: &'a [Proc], root: u32, server: &str) -> Vec<&'a Proc> {
    let mut kids: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in procs {
        kids.entry(p.ppid).or_default().push(p);
    }
    let mut out = Vec::new();
    let mut todo: Vec<u32> = vec![root];
    while let Some(pid) = todo.pop() {
        for &k in kids.get(&pid).map(Vec::as_slice).unwrap_or(&[]) {
            if k.comm == server || k.pid == root {
                continue;
            }
            out.push(k);
            todo.push(k.pid);
        }
    }
    out
}

/// A minute's CPU ([`Meter::take`]): each a share of one core, %.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Minute {
    pub soak_pct: f64,
    pub browsers_pct: f64,
    /// The browser processes at the last look.
    pub browsers: usize,
}

/// The CPU used since the last [`Meter::take`], from the looks at `/proc` ([`Meter::look`]).
#[derive(Debug)]
pub struct Meter {
    root: u32,
    /// The server's process name (`/proc`'s, at most 15 bytes).
    server: String,
    /// Each browser process seen at the last look (pid, start) and its ticks then.
    last: HashMap<(u32, u64), u64>,
    own_last: Option<u64>,
    /// Whether a look was taken: what ran before the first only sets where it counts from.
    looked: bool,
    own: u64,
    browsers_ticks: u64,
    browsers_now: usize,
    since: std::time::Instant,
}

impl Meter {
    /// For the soak's process `root`, the server's binary named `server_bin` (its file name).
    pub fn new(root: u32, server_bin: &str) -> Meter {
        Meter {
            root,
            server: server_bin.chars().take(15).collect(),
            last: HashMap::new(),
            own_last: None,
            looked: false,
            own: 0,
            browsers_ticks: 0,
            browsers_now: 0,
            since: std::time::Instant::now(),
        }
    }

    /// A look at the processes (`procs`): what each used since the last, added up. The first look of the soak's own
    /// processes (the soak's own and each browser) only sets where they count from, so what they used before the meter
    /// started is not put in its first minute; a browser first seen at a later look counts from its start.
    pub fn look(&mut self, procs: &[Proc]) {
        if let Some(me) = procs.iter().find(|p| p.pid == self.root) {
            if let Some(before) = self.own_last {
                self.own += me.ticks.saturating_sub(before);
            }
            self.own_last = Some(me.ticks);
        }
        let now = browsers(procs, self.root, &self.server);
        self.browsers_now = now.len();
        let mut seen = HashMap::with_capacity(now.len());
        for p in now {
            let key = (p.pid, p.start);
            if self.looked {
                self.browsers_ticks += p.ticks.saturating_sub(self.last.get(&key).copied().unwrap_or(0));
            }
            seen.insert(key, p.ticks);
        }
        self.last = seen;
        self.looked = true;
    }

    /// The CPU since the last take (over `secs` of wall time), each as a share of one core, and counted from now.
    pub fn take_over(&mut self, secs: f64) -> Minute {
        let pct = |ticks: u64| {
            let p = ticks as f64 * 100.0 / (TICKS_PER_S as f64 * secs.max(0.001));
            (p * 10.0).round() / 10.0
        };
        let m = Minute { soak_pct: pct(self.own), browsers_pct: pct(self.browsers_ticks), browsers: self.browsers_now };
        (self.own, self.browsers_ticks) = (0, 0);
        m
    }

    /// [`Meter::take_over`] the wall time since the last take.
    pub fn take(&mut self) -> Minute {
        let secs = self.since.elapsed().as_secs_f64();
        self.since = std::time::Instant::now();
        self.take_over(secs)
    }
}

/// Looks at `/proc` every [`EVERY`] until the run stops.
pub async fn run(meter: std::sync::Arc<std::sync::Mutex<Meter>>, mut stop: crate::util::Stop) {
    loop {
        let procs = tokio::task::spawn_blocking(read_procs).await.unwrap_or_default();
        crate::util::lk(&meter).look(&procs);
        if crate::util::nap(&mut stop, EVERY).await {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, comm: &str, ticks: u64) -> Proc {
        Proc { pid, ppid, comm: comm.into(), ticks, start: u64::from(pid) * 10 }
    }

    #[test]
    fn a_stat_line_is_read_even_with_spaces_and_parentheses_in_its_name() {
        // (a made-up line: pid, name, state, ppid, then fields 5 to 22 and more)
        let line = "4242 (Web Content (x)) S 4100 4242 4242 0 -1 4194560 100 0 0 0 250 75 9 3 20 0 12 0 98765 1000 50";
        let got = parse_stat(line).expect("read");
        assert_eq!(got, Proc { pid: 4242, ppid: 4100, comm: "Web Content (x)".into(), ticks: 325, start: 98_765 });
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat("1 (init) S"), None);
    }

    #[test]
    fn the_browsers_are_the_soaks_descendants_outside_the_servers_subtree() {
        let procs = vec![
            p(1, 0, "init", 5),
            p(100, 1, "soak", 500),
            p(200, 100, "sentry-mate", 9_000),
            // (something the server runs is the server's)
            p(201, 200, "kill", 1),
            p(300, 100, "node", 40),
            p(301, 300, "chrome", 300),
            p(302, 301, "chrome", 200),
            p(400, 1, "chrome", 70),
        ];
        let mut got: Vec<u32> = browsers(&procs, 100, "sentry-mate").iter().map(|x| x.pid).collect();
        got.sort_unstable();
        assert_eq!(got, vec![300, 301, 302]);
    }

    #[test]
    fn a_minute_counts_each_process_by_what_it_used_since_it_was_last_seen() {
        let mut m = Meter::new(100, "sentry-mate");
        m.look(&[p(100, 1, "soak", 1_000), p(200, 100, "sentry-mate", 50_000), p(300, 100, "node", 40)]);
        // the first look sets where each counts from (the node's 40 before it is not counted); a browser first seen
        // after it counts from its start
        m.look(&[
            p(100, 1, "soak", 1_600),
            p(200, 100, "sentry-mate", 90_000),
            p(300, 100, "node", 100),
            p(301, 300, "chrome", 900),
        ]);
        // a page-load browser ended (its last ticks lost); the server restarted (a new pid): never counted
        m.look(&[p(100, 1, "soak", 1_900), p(210, 100, "sentry-mate", 5_000), p(300, 100, "node", 160)]);
        // over 60 s: the soak 900 ticks (15 % of a core), the browsers 60 + 900 + 60
        let got = m.take_over(60.0);
        assert_eq!(got, Minute { soak_pct: 15.0, browsers_pct: 17.0, browsers: 1 });
        // the next minute counts from here
        m.look(&[p(100, 1, "soak", 1_900), p(300, 100, "node", 160)]);
        assert_eq!(m.take_over(60.0), Minute { soak_pct: 0.0, browsers_pct: 0.0, browsers: 1 });
        // a pid used again by another process (another start) counts from that one's start
        m.look(&[p(100, 1, "soak", 1_900), Proc { start: 1, ..p(300, 100, "node", 30) }]);
        assert_eq!(m.take_over(60.0).browsers_pct, 0.5);
    }

    #[test]
    fn this_process_is_read_from_proc_where_there_is_one() {
        if !std::path::Path::new("/proc/self/stat").exists() {
            return;
        }
        let me = std::process::id();
        let procs = read_procs();
        assert!(procs.iter().any(|x| x.pid == me), "this process is not among {} read", procs.len());
    }
}
