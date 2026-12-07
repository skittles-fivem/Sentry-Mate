//! The cold page-load probe (on unless `--no-browser`): every [`EVERY`] while the run goes (the history's settle
//! included), headless Chromium (Playwright, the browser watcher's machinery: see `browser`) opens a fresh context (no
//! cache, no cookies, no service worker) and, as a person who just opened the site does, signs in on the real sign-in
//! page, then opens in turn, each as a whole new page load: the All cars page (`/`), one car's Overview
//! (`/cars/<car>`) and that car's Drives page (`/cars/<car>/drives`), the car taken in turn from the run's cars. Its
//! connections come from a loopback address of its own ([`SOURCE`], through a [`Relay`]).
//!
//! A page is **drawn** once `<html data-ready>` is its page id (`fleet`, `car`, `drives`): the app's router sets it
//! when the page called `ctx.ready()` after its first render with data and the fonts it uses are in
//! (`ui/packs/instrument/web/core/router.js`); each page calls it once its own first reads are drawn (All cars: the
//! fleet summary, the attention list and the first page of the car list; Overview: the car's Now and settings, the
//! period's charts and today; Drives: its list). The Overview's map is set up after that, once in view, and is not
//! waited for. A page that failed says `error:<id>` and one sent to sign in says `sign-in`: both are failed loads,
//! with what the page said. Sign-in is timed from the navigation to `/sign-in` until the app left the sign-in page
//! signed in (the form drawn, filled and sent, the session made). Each is timed from its navigation's start, at most
//! [`TIMEOUT`]; an exception in the page fails its load.
//!
//! A load slower than `--max-page-load-ms` (5 s), failed or timed out fails the run unless it overlapped a restart's
//! window or a host freeze (as the lists probe's: [`crate::lists::excused`]), and so does a run that made no load at
//! all (the browser never ran). A round the browser did not finish (it ended, took over [`ROUND_LIMIT`], or said a
//! line not read) counts each page it did not report as a failed load. Each minute's p50, p99 and max per page go to
//! `summary.log` (`page load ...` lines) and the whole run's to `report.json` (`page_load`, by page and by minute;
//! `summary.page_load_ms`).

use crate::lists::{append, excused, minute_of, ms32};
use crate::relay::Relay;
use crate::state::{Restart, Rules, S, with};
use crate::util::{Res, Stop, nap, now_ms, quantile, stopped, utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// What a round times, in order: the sign-in, then each page.
pub const PAGES: [&str; 4] = ["sign_in", "all_cars", "overview", "car_drives"];
/// How each is taken as drawn (`report.json`'s `page_load.drawn_when`).
const DRAWN_WHEN: [&str; 4] = [
    "/sign-in drawn (<html data-ready=\"sign-in\">), filled and sent, until the app left /sign-in signed in",
    "/ (All cars): <html data-ready=\"fleet\">",
    "/cars/<car> (Overview): <html data-ready=\"car\">",
    "/cars/<car>/drives (Drives): <html data-ready=\"drives\">",
];
/// How often a round starts (the next waits for the one before).
pub const EVERY: Duration = Duration::from_secs(60);
/// A load not drawn in this long timed out.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// A round the browser did not finish in this long is ended (each page its timeout, and the context's making).
const ROUND_LIMIT: Duration = Duration::from_secs(60 * PAGES.len() as u64 + 60);
/// How long the browser gets to start.
const START_LIMIT: Duration = Duration::from_secs(120);
/// The probe's own loopback address: not the run's (127.0.0.1), the captures' client's (127.0.0.2), the lists
/// probe's (127.0.0.3), the browser watcher's ([`crate::browser::SOURCE`]), a capture slot's (127.0.0.10 on) or a
/// bridge's (127.1.x.x).
pub const SOURCE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 4);
/// The probe's connections at once at most (the relay holds one more until one ends): Chromium opens at most 6 to a
/// server at once.
pub const AT_ONCE: usize = 16;
const _: () = assert!(AT_ONCE <= crate::watch::SERVER_MAX_PER_ADDRESS);
const _: () = assert!(SOURCE.octets()[3] > 2 && SOURCE.octets()[3] < crate::watch::CAPTURE_SRC_BASE);
const _: () = assert!(SOURCE.octets()[3] != crate::lists::SOURCE.octets()[3]);
const _: () = assert!(SOURCE.octets()[3] != crate::browser::SOURCE.octets()[3]);
/// Loads kept for the report at most (a run of a week makes 40 320).
const KEEP: usize = 100_000;

const SCRIPT: &str = r#"'use strict';
// soak's cold page-load probe: a round per line on stdin, a JSON line per load (see crates/soak/src/pageload.rs)
const playwright = require('playwright');
const readline = require('readline');
const [origin, limitArg] = process.argv.slice(2);
const name = process.env.SOAK_NAME || '';
const password = process.env.SOAK_PASSWORD || '';
const LIMIT = Number(limitArg) || 60000;
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const short = (e) => String((e && e.message) || e).split('\n')[0].slice(0, 300);

// drawn: <html data-ready> is the page's id (the router sets it once the page drew its first data and its fonts are
// in); anything else it says (error:<id>, sign-in, not-found) is a failed load
function drawn(id) {
  const r = document.documentElement.dataset.ready;
  if (!r) return null;
  if (r === id) return { ok: true };
  const view = document.querySelector('main') || document.body;
  return { ok: false, said: r, text: ((view && view.innerText) || '').replace(/\s+/g, ' ').trim().slice(0, 200) };
}

async function timed(round, page, car, errs, work) {
  const at = Date.now();
  const deadline = at + LIMIT;
  const left = () => Math.max(1, deadline - Date.now());
  let ok = false;
  let error = '';
  try {
    const r = await work(left);
    ok = r.ok;
    if (!ok) error = `the page said ${r.said}: ${r.text}`;
  } catch (e) {
    error = short(e);
  }
  const ms = Date.now() - at;
  if (errs.length) {
    ok = false;
    error = (error ? error + '; ' : '') + errs.splice(0).join('; ');
  }
  out({ round, page, car, at_ms: at, ms, ok, error });
  return ok;
}

async function open(page, path, id, left) {
  await page.goto(origin + path, { waitUntil: 'commit', timeout: left() });
  const h = await page.waitForFunction(drawn, id, { timeout: left(), polling: 'raf' });
  return h.jsonValue();
}

async function round(browser, job) {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, serviceWorkers: 'block',
  });
  try {
    const page = await context.newPage();
    const errs = [];
    page.on('pageerror', (e) => errs.push('page exception: ' + short(e)));
    const signedIn = await timed(job.round, 'sign_in', null, errs, async (left) => {
      const r = await open(page, '/sign-in', 'sign-in', left);
      if (!r.ok) return r;
      await page.fill('input[name="name"]', name, { timeout: left() });
      await page.fill('input[name="password"]', password, { timeout: left() });
      await page.click('button[type="submit"]', { timeout: left() });
      try {
        await page.waitForFunction(() => location.pathname !== '/sign-in', null, { timeout: left(), polling: 'raf' });
      } catch (e) {
        const said = await page.evaluate(() => (document.body.innerText || '').replace(/\s+/g, ' ').slice(0, 200)).catch(() => '');
        throw new Error(`${short(e)} (the page says: ${said})`);
      }
      return { ok: true };
    });
    if (!signedIn) return;
    const c = encodeURIComponent(job.car);
    await timed(job.round, 'all_cars', null, errs, (left) => open(page, '/', 'fleet', left));
    await timed(job.round, 'overview', job.car, errs, (left) => open(page, `/cars/${c}`, 'car', left));
    await timed(job.round, 'car_drives', job.car, errs, (left) => open(page, `/cars/${c}/drives`, 'drives', left));
  } finally {
    await context.close().catch(() => {});
  }
}

(async () => {
  const browser = await playwright.chromium.launch();
  browser.on('disconnected', () => { out({ fatal: 'the browser ended' }); process.exit(1); });
  out({ ready: true });
  for await (const l of readline.createInterface({ input: process.stdin })) {
    let job;
    try { job = JSON.parse(l); } catch { continue; }
    try { await round(browser, job); } catch (e) { out({ round: job.round, round_error: short(e) }); }
    out({ round_done: job.round });
  }
  await browser.close();
})().catch((e) => { out({ fatal: String((e && e.stack) || e).slice(0, 2000) }); process.exit(1); });
"#;

/// One timed load: the sign-in or a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Load {
    pub round: u64,
    pub page: &'static str,
    /// The car of a car's page.
    pub car: Option<String>,
    /// When its navigation started.
    pub at_ms: u64,
    /// From then until it was drawn, or failed.
    pub ms: u64,
    /// Drawn (not failed, not timed out, no exception in the page).
    pub ok: bool,
    /// Why not.
    pub error: String,
}

impl Load {
    /// Slower than `max_ms`, failed or timed out.
    pub fn failed(&self, max_ms: u64) -> bool {
        !self.ok || self.ms > max_ms
    }

    /// It overlapped a restart's window or a host freeze ([`crate::lists::excused`]).
    pub fn excused(&self, restarts: &[Restart], freezes: &[(u64, u64)], rules: &Rules) -> bool {
        excused(self.at_ms, self.at_ms + self.ms, restarts, freezes, rules)
    }

    fn json(&self) -> Value {
        json!({ "round": self.round, "page": self.page, "car": self.car, "at": utc(self.at_ms), "at_ms": self.at_ms,
                "ms": self.ms, "ok": self.ok, "error": self.error })
    }
}

/// The car of `page` in a round of `car` (None: not a car's page).
fn page_car(page: &str, car: &str) -> Option<String> {
    matches!(page, "overview" | "car_drives").then(|| car.to_string())
}

/// A line of the probe's script, read.
#[derive(Debug, PartialEq)]
enum Line {
    Ready,
    Load(Load),
    RoundError { round: u64, e: String },
    RoundDone(u64),
    Fatal(String),
    Unread,
}

fn parse(line: &str) -> Line {
    let j: Value = serde_json::from_str(line).unwrap_or(Value::Null);
    if let Some(f) = j["fatal"].as_str() {
        return Line::Fatal(f.to_string());
    }
    if j["ready"] == true {
        return Line::Ready;
    }
    if let Some(r) = j["round_done"].as_u64() {
        return Line::RoundDone(r);
    }
    let Some(round) = j["round"].as_u64() else { return Line::Unread };
    if let Some(e) = j["round_error"].as_str() {
        return Line::RoundError { round, e: e.to_string() };
    }
    let page = j["page"].as_str().and_then(|p| PAGES.iter().copied().find(|x| *x == p));
    match (page, j["at_ms"].as_u64(), j["ms"].as_u64(), j["ok"].as_bool(), j["error"].as_str()) {
        (Some(page), Some(at_ms), Some(ms), Some(ok), Some(error)) => Line::Load(Load {
            round,
            page,
            car: j["car"].as_str().map(str::to_string),
            at_ms,
            ms,
            ok,
            error: error.to_string(),
        }),
        _ => Line::Unread,
    }
}

/// How a round ended.
#[derive(Debug, Default)]
struct RoundEnd {
    loads: Vec<Load>,
    /// Why the round did not finish whole (its pages not reported are failed loads).
    trouble: Option<String>,
    /// The browser is to be started again.
    gone: bool,
    /// The run stopped meanwhile.
    stopped: bool,
}

/// The loads of round `round` (of `car`, started at `start_ms`) the browser did not report, each failed with
/// `trouble`, timed until `now`. A round that reported a failed sign-in and no trouble has none (the pages are not
/// opened without a session).
fn unreported(loads: &[Load], trouble: Option<&str>, round: u64, car: &str, start_ms: u64, now: u64) -> Vec<Load> {
    let Some(trouble) = trouble else { return Vec::new() };
    PAGES
        .iter()
        .filter(|p| !loads.iter().any(|l| l.page == **p))
        .map(|page| Load {
            round,
            page,
            car: page_car(page, car),
            at_ms: start_ms,
            ms: now.saturating_sub(start_ms),
            ok: false,
            error: format!("not reported: {trouble}"),
        })
        .collect()
}

struct Browser {
    // (killed when let go)
    _child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

async fn start(script: &Path, origin: &str, name: &str, password: &str) -> Res<Browser> {
    let mut child = crate::browser::node(script)
        .arg(origin)
        .arg(TIMEOUT.as_millis().to_string())
        .env("SOAK_NAME", name)
        .env("SOAK_PASSWORD", password)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("starting node: {e}"))?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("no stdout")?).lines();
    match tokio::time::timeout(START_LIMIT, lines.next_line()).await {
        Ok(Ok(Some(l))) => match parse(&l) {
            Line::Ready => Ok(Browser { _child: child, stdin, lines }),
            Line::Fatal(f) => Err(format!("the browser did not start: {f}")),
            _ => Err(format!("the browser's first line: {}", l.chars().take(200).collect::<String>())),
        },
        Ok(Ok(None)) => Err(format!("node ended before its browser was up: {:?}", child.wait().await)),
        Ok(Err(e)) => Err(format!("reading node: {e}")),
        Err(_) => Err(format!("the browser was not up in {} s", START_LIMIT.as_secs())),
    }
}

async fn round(b: &mut Browser, n: u64, car: &str, stop: &mut Stop) -> RoundEnd {
    let mut end = RoundEnd::default();
    let job = format!("{}\n", json!({ "round": n, "car": car }));
    if let Err(e) = b.stdin.write_all(job.as_bytes()).await {
        end.trouble = Some(format!("writing to the browser: {e}"));
        end.gone = true;
        return end;
    }
    let deadline = tokio::time::Instant::now() + ROUND_LIMIT;
    loop {
        let line = tokio::select! {
            l = tokio::time::timeout_at(deadline, b.lines.next_line()) => l,
            _ = stop.changed() => {
                end.stopped = true;
                return end;
            }
        };
        let line = match line {
            Err(_) => Err(format!("the browser did not finish the round in {} s", ROUND_LIMIT.as_secs())),
            Ok(Err(e)) => Err(format!("reading node: {e}")),
            Ok(Ok(None)) => Err("the browser ended".to_string()),
            Ok(Ok(Some(l))) => Ok(l),
        };
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                end.trouble = Some(e);
                end.gone = true;
                return end;
            }
        };
        match parse(&line) {
            Line::Load(l) if l.round == n => end.loads.push(l),
            Line::RoundError { round, e } if round == n => end.trouble = Some(e),
            Line::RoundDone(r) if r == n => return end,
            Line::Fatal(f) => {
                end.trouble = Some(f);
                end.gone = true;
                return end;
            }
            // (a line not read, or of no round of ours: a load it hid is not reported, so the round counts failed)
            _ => {
                if end.trouble.is_none() {
                    end.trouble = Some(format!("a line not read: {}", line.chars().take(200).collect::<String>()));
                }
            }
        }
    }
}

/// What the probe needs: the run's account (signed in on the sign-in page), the server's web port, the cars (one a
/// round, in turn), where the script and the summary go, and the slow limit.
pub struct Probe {
    pub name: String,
    pub password: String,
    pub server_port: u16,
    pub cars: Vec<String>,
    pub dir: PathBuf,
    pub summary: PathBuf,
    pub max_ms: u64,
}

/// The probe until the run stops: each minute's line appended to the summary, each load kept in the run's state
/// (`page_loads`).
pub async fn run(p: Probe, s: S, stop: Stop) {
    let script = p.dir.join("page-load.js");
    if let Err(e) = std::fs::write(&script, SCRIPT) {
        with(&s, |sh| sh.note(format!("page-load probe: {e}")));
        return;
    }
    let relay = match Relay::bind().await {
        Ok(r) => r,
        Err(e) => {
            with(&s, |sh| sh.note(format!("page-load probe: {e}")));
            return;
        }
    };
    let origin = relay.origin();
    tokio::select! {
        () = relay.run(p.server_port, SOURCE, AT_ONCE, stop.clone()) => {}
        () = rounds(&p, &origin, &script, &s, stop.clone()) => {}
    }
}

async fn rounds(p: &Probe, origin: &str, script: &Path, s: &S, mut stop: Stop) {
    if p.cars.is_empty() {
        return;
    }
    let mut minute = Minute::default();
    let mut browser: Option<Browser> = None;
    let mut n = 0u64;
    loop {
        let t = tokio::time::Instant::now();
        let car = &p.cars[(n % p.cars.len() as u64) as usize];
        let start_ms = now_ms();
        if browser.is_none() {
            let started = tokio::select! {
                b = start(script, origin, &p.name, &p.password) => Some(b),
                _ = stop.changed() => None,
            };
            match started {
                None => break,
                Some(Ok(b)) => browser = Some(b),
                Some(Err(e)) => {
                    with(s, |sh| sh.note(format!("page-load probe: {e}")));
                    keep(s, &mut minute, p, unreported(&[], Some(&e), n, car, start_ms, now_ms()));
                }
            }
        }
        if let Some(b) = browser.as_mut() {
            let end = round(b, n, car, &mut stop).await;
            if end.gone {
                browser = None;
            }
            let mut loads = end.loads;
            if !end.stopped {
                let more = unreported(&loads, end.trouble.as_deref(), n, car, start_ms, now_ms());
                loads.extend(more);
            }
            keep(s, &mut minute, p, loads);
            if end.stopped {
                break;
            }
        }
        n += 1;
        if stopped(&stop) || nap(&mut stop, EVERY.saturating_sub(t.elapsed())).await {
            break;
        }
    }
    if let Some(line) = minute.flush(p.max_ms) {
        append(&p.summary, &line);
    }
}

fn keep(s: &S, minute: &mut Minute, p: &Probe, loads: Vec<Load>) {
    for l in loads {
        if let Some(line) = minute.add(&l, p.max_ms) {
            append(&p.summary, &line);
        }
        with(s, |sh| {
            if sh.page_loads.len() < KEEP {
                sh.page_loads.push(l);
            }
        });
    }
}

/// The loads of one minute, for its line.
#[derive(Debug, Default)]
struct Minute {
    start_ms: u64,
    loads: Vec<Load>,
}

impl Minute {
    /// Keeps a load: the line of the minute before when this load is the first of a new minute.
    fn add(&mut self, l: &Load, max_ms: u64) -> Option<String> {
        let m = minute_of(l.at_ms);
        let line = if m == self.start_ms { None } else { self.flush(max_ms) };
        self.start_ms = m;
        self.loads.push(l.clone());
        line
    }

    /// The line of the loads kept (None: none), and they are let go.
    fn flush(&mut self, max_ms: u64) -> Option<String> {
        if self.loads.is_empty() {
            return None;
        }
        let words: Vec<String> = PAGES
            .iter()
            .map(|page| format!("{page} {}", Stats::of(self.loads.iter().filter(|l| l.page == *page), max_ms).words()))
            .collect();
        self.loads.clear();
        Some(format!("page load {}: {}", utc(self.start_ms), words.join(", ")))
    }
}

/// Some loads' times (ms) and how many failed ([`Load::failed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stats {
    n: usize,
    p50: u32,
    p99: u32,
    max: u32,
    failed: usize,
}

impl Stats {
    fn of<'a>(loads: impl Iterator<Item = &'a Load>, max_ms: u64) -> Stats {
        let mut ms = Vec::new();
        let mut failed = 0;
        for l in loads {
            ms.push(ms32(l.ms));
            failed += usize::from(l.failed(max_ms));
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

/// `report.json`'s `page_load` of the run's loads, and a failure line for each page with loads slower than `max_ms`,
/// failed or timed out outside a restart's window or a host freeze ([`Load::excused`]); with the probe `on`, a run
/// that made no load at all fails too.
pub fn report(
    loads: &[Load],
    restarts: &[Restart],
    freezes: &[(u64, u64)],
    rules: &Rules,
    max_ms: u64,
    on: bool,
) -> (Value, Vec<String>) {
    let mut pages = serde_json::Map::new();
    let mut failures = Vec::new();
    if on && loads.is_empty() {
        failures.push("the page-load probe made no load (the headless browser never ran: see the notes)".to_string());
    }
    for page in PAGES {
        let mine: Vec<&Load> = loads.iter().filter(|l| l.page == page).collect();
        let (excused, counted): (Vec<&Load>, Vec<&Load>) =
            mine.iter().copied().filter(|l| l.failed(max_ms)).partition(|l| l.excused(restarts, freezes, rules));
        if let Some(worst) = counted.iter().max_by_key(|l| (!l.ok, l.ms)) {
            failures.push(format!(
                "page load {page}: {} loads over {max_ms} ms, failed or timed out outside a restart (the worst {} ms \
                 at {}{}: {})",
                counted.len(),
                worst.ms,
                utc(worst.at_ms),
                worst.car.as_ref().map(|c| format!(" of {c}")).unwrap_or_default(),
                if worst.ok { "drawn, slow".to_string() } else { worst.error.clone() }
            ));
        }
        let mut j = Stats::of(mine.iter().copied(), max_ms).json();
        j["failed_excused"] = json!(excused.len());
        j["failed_counted"] = json!(counted.iter().take(100).map(|l| l.json()).collect::<Vec<_>>());
        pages.insert(page.to_string(), j);
    }
    let mut minutes: BTreeMap<u64, Vec<&Load>> = BTreeMap::new();
    for l in loads {
        minutes.entry(minute_of(l.at_ms)).or_default().push(l);
    }
    let minutes: Vec<Value> = minutes
        .iter()
        .map(|(m, ls)| {
            let mut j = json!({ "minute": utc(*m) });
            for page in PAGES {
                j[page] = Stats::of(ls.iter().copied().filter(|l| l.page == page), max_ms).json();
            }
            j
        })
        .collect();
    let drawn_when: serde_json::Map<String, Value> =
        PAGES.iter().zip(DRAWN_WHEN).map(|(p, w)| ((*p).to_string(), json!(w))).collect();
    let section = json!({
        "on": on, "every_s": EVERY.as_secs(), "max_ms": max_ms, "timeout_s": TIMEOUT.as_secs(),
        "source_address": SOURCE.to_string(), "drawn_when": drawn_when, "pages": pages, "minutes": minutes,
    });
    (section, failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-01T00:00:00Z.
    const T: u64 = 1_767_225_600_000;

    fn load(page: &'static str, at_ms: u64, ms: u64, ok: bool) -> Load {
        Load {
            round: 0,
            page,
            car: page_car(page, "c1"),
            at_ms,
            ms,
            ok,
            error: if ok { String::new() } else { "made up".into() },
        }
    }

    #[test]
    fn each_minute_has_its_line_once_it_ends() {
        let mut m = Minute::default();
        assert_eq!(m.add(&load("sign_in", T + 1_000, 900, true), 5_000), None);
        assert_eq!(m.add(&load("all_cars", T + 2_000, 1_200, true), 5_000), None);
        assert_eq!(m.add(&load("overview", T + 3_500, 6_000, true), 5_000), None);
        assert_eq!(m.add(&load("car_drives", T + 9_600, 60_000, false), 5_000), None);
        // the next minute's first load ends the minute before
        let line = m.add(&load("sign_in", T + 61_000, 700, true), 5_000).expect("the first minute's line");
        assert_eq!(
            line,
            "page load 2026-01-01T00:00:00Z: sign_in n 1 p50 900 ms p99 900 ms max 900 ms, 0 failed, \
             all_cars n 1 p50 1200 ms p99 1200 ms max 1200 ms, 0 failed, \
             overview n 1 p50 6000 ms p99 6000 ms max 6000 ms, 1 failed, \
             car_drives n 1 p50 60000 ms p99 60000 ms max 60000 ms, 1 failed"
        );
        let last = m.flush(5_000).expect("the last minute's line");
        assert!(last.starts_with("page load 2026-01-01T00:01:00Z: sign_in n 1 p50 700 ms"), "{last}");
        assert!(last.ends_with("car_drives n 0 p50 0 ms p99 0 ms max 0 ms, 0 failed"), "{last}");
        assert_eq!(m.flush(5_000), None, "nothing left");
    }

    #[test]
    fn a_slow_failed_or_timed_out_load_fails_the_run_outside_a_restart_or_a_freeze() {
        let rules = Rules { grace_ms: 90_000, threshold_ms: 5_000, restart_max_ms: 90_000 };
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
        let loads = vec![
            // fast and drawn: fine wherever it is
            load("overview", T, 4_000, true),
            // slow or failed inside the restart's window (to the grace after it was back): excused
            load("overview", T + 99_000, 6_000, true),
            load("overview", T + 200_000, 300, false),
            // slow while the host stood still (or just before): excused
            load("overview", T + 580_000, 9_000, true),
            // slow, after the grace and away from the freeze: counted; the timed out one is the worst
            load("overview", T + 300_000, 5_001, true),
            load("overview", T + 310_000, 60_000, false),
            // failed, fast: counted
            load("overview", T + 320_000, 40, false),
            // a sign-in that failed: counted
            load("sign_in", T + 330_000, 2_000, false),
        ];
        assert!(!loads[0].failed(5_000));
        assert!(loads[1..].iter().all(|l| l.failed(5_000)));
        let (j, failures) = report(&loads, &[restart], &freezes, &rules, 5_000, true);
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(failures[0].starts_with("page load sign_in: 1 loads over 5000 ms"), "{failures:?}");
        assert!(failures[1].starts_with("page load overview: 3 loads over 5000 ms"), "{failures:?}");
        assert!(failures[1].contains("the worst 60000 ms at 2026-01-01T00:05:10Z of c1: made up"), "{failures:?}");
        let o = &j["pages"]["overview"];
        assert_eq!((o["n"].clone(), o["failed"].clone(), o["failed_excused"].clone()), (json!(7), json!(6), json!(3)));
        assert_eq!(o["failed_counted"].as_array().map(Vec::len), Some(3));
        assert_eq!(j["max_ms"], json!(5_000));
        assert_eq!(j["minutes"][0]["minute"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(j["minutes"][0]["overview"]["n"], json!(1));
        // a higher limit and no restart: the slow ones drawn are fine, the three failed ones fail
        let (_, higher) = report(&loads, &[], &[], &rules, 10_000, true);
        assert!(higher.iter().any(|f| f.starts_with("page load overview: 3 loads over 10000 ms")), "{higher:?}");
        // none failed: no failure line; none made at all: a failure when the probe was on
        assert!(report(&loads[..1], &[], &[], &rules, 5_000, true).1.is_empty());
        let (_, none) = report(&[], &[], &[], &rules, 5_000, true);
        assert_eq!(none.len(), 1, "{none:?}");
        assert!(report(&[], &[], &[], &rules, 5_000, false).1.is_empty());
    }

    #[test]
    fn a_round_the_browser_did_not_finish_counts_its_pages_not_reported() {
        let signed_in = vec![load("sign_in", T, 800, true), load("all_cars", T + 900, 1_000, true)];
        let missing = unreported(&signed_in, Some("the browser ended"), 3, "c7", T, T + 5_000);
        assert_eq!(missing.iter().map(|l| l.page).collect::<Vec<_>>(), ["overview", "car_drives"]);
        assert!(missing.iter().all(|l| !l.ok && l.ms == 5_000 && l.car.as_deref() == Some("c7") && l.round == 3));
        assert!(missing[0].error.contains("the browser ended"));
        // a finished round reports what it opened: a sign-in that failed leaves the pages unopened, not failed
        assert!(unreported(&[load("sign_in", T, 800, false)], None, 3, "c7", T, T + 5_000).is_empty());
        // the browser never started: every page failed
        assert_eq!(unreported(&[], Some("no node"), 0, "c1", T, T).len(), PAGES.len());
    }

    #[test]
    fn the_scripts_lines_are_read() {
        assert_eq!(parse(r#"{"ready":true}"#), Line::Ready);
        assert_eq!(parse(r#"{"round_done":4}"#), Line::RoundDone(4));
        assert_eq!(parse(r#"{"round":4,"round_error":"x"}"#), Line::RoundError { round: 4, e: "x".into() });
        assert_eq!(parse(r#"{"fatal":"boom"}"#), Line::Fatal("boom".into()));
        assert_eq!(
            parse(r#"{"round":4,"page":"overview","car":"c2","at_ms":5,"ms":1234,"ok":true,"error":""}"#),
            Line::Load(Load {
                round: 4,
                page: "overview",
                car: Some("c2".into()),
                at_ms: 5,
                ms: 1234,
                ok: true,
                error: String::new()
            })
        );
        assert_eq!(parse(r#"{"round":4,"page":"sign_in","car":null,"at_ms":5,"ms":9,"ok":false,"error":"e"}"#), {
            Line::Load(Load { round: 4, page: "sign_in", car: None, at_ms: 5, ms: 9, ok: false, error: "e".into() })
        });
        // a page it does not know, a time that is not one, not JSON: not read
        assert_eq!(parse(r#"{"round":4,"page":"x","at_ms":5,"ms":9,"ok":true,"error":""}"#), Line::Unread);
        assert_eq!(parse(r#"{"round":4,"page":"overview","at_ms":5,"ms":-9,"ok":true,"error":""}"#), Line::Unread);
        assert_eq!(parse("not json"), Line::Unread);
    }

    #[test]
    fn the_probe_loads_from_an_address_of_its_own_before_the_history_settles_and_ends_before_the_server_stops() {
        // not the run's (127.0.0.1), the captures' client's (127.0.0.2), the lists probe's or the browser watcher's;
        // below the capture slots', not a bridge's; under the server's limit per address
        let o = SOURCE.octets();
        assert_eq!(o[..3], [127, 0, 0]);
        assert!(o[3] > 2 && o[3] < crate::watch::CAPTURE_SRC_BASE, "{SOURCE}");
        assert_ne!(SOURCE, crate::lists::SOURCE);
        assert_ne!(SOURCE, crate::browser::SOURCE);
        // (and under the server's limit per address: asserted where AT_ONCE is)
        let main = include_str!("main.rs");
        // started with the run's tasks before the run waits for the history to settle, through its relay
        let started = main.find("tasks.spawn(pageload::run(").expect("the probe started with the run's tasks");
        assert!(started < main.find("let settle = settle(").expect("the settle"), "the probe starts before the settle");
        // the run's tasks are told to stop and joined before the server's last stop
        let told = main.find("let _ = stop_tx.send(true);").expect("the stop");
        let joined = main[told..].find("tasks.join_next()").map(|i| told + i).expect("the join");
        let server_stop = main.find("server.lock().await.stop(false)").expect("the server's last stop");
        assert!(told < joined && joined < server_stop, "the probe ends before the server's last stop");
        // the script times each page to the router's ready mark, with nothing kept from before
        for id in ["'fleet'", "'car'", "'drives'", "'sign-in'"] {
            assert!(SCRIPT.contains(id), "{id}");
        }
        assert!(SCRIPT.contains("document.documentElement.dataset.ready"));
        assert!(SCRIPT.contains("serviceWorkers: 'block'") && SCRIPT.contains("browser.newContext("));
    }
}
