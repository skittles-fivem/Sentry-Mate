//! The page-load probe (on unless `--no-browser`): every [`EVERY`] while the run goes (the history's settle included,
//! reported apart), headless Chromium (Playwright, the browser watcher's machinery: see `browser`) signs in on the real
//! sign-in page, as a person who just opened the site does, then opens each page in a browser context of its own with
//! only the session's cookie (no cache, nothing kept, no service worker): each load is fully cold, its code, styles and
//! fonts fetched as well as its reads. The pages: the All cars page (`/`), and there a click on to another car's
//! Overview (an in-app step, the way a person goes on from All cars: the code is in by then, the car's reads are not),
//! then one car's Overview (`/cars/<car>`) and that car's Drives page (`/cars/<car>/drives`), the cars taken in turn
//! from the run's cars. The round's session is ended at its end (`DELETE /api/v1/session`): the server keeps 50
//! sessions an account and ends the least recently used one for a new one, which would be the run's own. Its
//! connections come from a loopback address of its own ([`SOURCE`], through a [`Relay`]).
//!
//! A page is **drawn** once `<html data-ready>` is its page id (`fleet`, `car`, `drives`): the app's router sets it
//! when the page called `ctx.ready()` after its first render with data and the fonts it uses are in
//! (`ui/packs/instrument/web/core/router.js`); each page calls it once its own first reads are drawn (All cars: the
//! fleet summary, the attention list and the first page of the car list; Overview: the car's Now and settings, the
//! period's charts and today; Drives: its list). The Overview's map is set up after that, once in view, and is not
//! waited for. A page that failed says `error:<id>` and one sent to sign in says `sign-in`: both are failed loads,
//! with what the page said. A page drawn with a part it says "could not be loaded", an exception in the page, an
//! `/api/` answer of 400 or more (but a 401 before signing in) or a request of the site that failed (not one cut off)
//! while the load is timed fail it too: a page draws its error panels and still says it is ready. What goes wrong in
//! the [`LINGER`] after a page was drawn is kept apart (`after_drawn`), not failing the run. Sign-in is timed from the
//! navigation to `/sign-in` until the app left the sign-in page signed in (the form drawn, filled and sent, the
//! session made; it then goes on to a light page, Display and units, not to All cars, whose reads the probe would only
//! cut off). Each is timed from its navigation's start (the in-app step's from its click), at most [`TIMEOUT`].
//!
//! A load of the measured run (from the history's settle on) slower than `--max-page-load-ms` (5 s), failed or timed
//! out fails the run unless it overlapped a restart's window or a host freeze (as the lists probe's:
//! [`crate::lists::excused`]), and so does a run of 5 minutes or more that made no load in its measured run (the
//! browser never ran). The settle's loads are reported apart (`settle_pages`) and fail nothing: the history is being
//! digested then. A round the browser did not finish (it ended, took over [`ROUND_LIMIT`], or said a line not read)
//! counts each page it did not report as a failed load; the next round waits for it, so a hung one leaves a gap of up
//! to [`ROUND_LIMIT`] with one failed load a page. Each minute's p50, p99 and max per page go to `summary.log` (`page
//! load ...` lines, the settle's marked) and the whole run's to `report.json` (`page_load`, by page and by minute;
//! `summary.page_load_ms`).

use crate::lists::{append, excused, minute_of, ms32};
use crate::relay::Relay;
use crate::state::{Restart, Rules, S, Shared, with};
use crate::util::{Res, Stop, nap, now_ms, quantile, stopped, utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// What a round times: the sign-in, then each page (in the order the script opens them).
pub const PAGES: [&str; 5] = ["sign_in", "all_cars", "overview_in_app", "overview", "car_drives"];
/// How each is taken as drawn (`report.json`'s `page_load.drawn_when`).
const DRAWN_WHEN: [&str; 5] = [
    "/sign-in drawn (<html data-ready=\"sign-in\">), filled and sent, until the app left /sign-in signed in (cold: a \
     fresh context)",
    "/ (All cars) in a fresh context with the session's cookie only: <html data-ready=\"fleet\">",
    "on All cars, a click on to another car's Overview (in the app, its code in): <html data-ready=\"car\">",
    "/cars/<car> (Overview) in a fresh context with the session's cookie only: <html data-ready=\"car\">",
    "/cars/<car>/drives (Drives) in a fresh context with the session's cookie only: <html data-ready=\"drives\">",
];
/// How often a round starts (the next waits for the one before).
pub const EVERY: Duration = Duration::from_secs(60);
/// A load not drawn in this long timed out.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// How long a page stays open after it was drawn, for what goes wrong just after (`after_drawn`).
pub const LINGER: Duration = Duration::from_secs(2);
/// A round the browser did not finish in this long is ended (each page its timeout and linger, the contexts' making
/// and the sign-out).
const ROUND_LIMIT: Duration = Duration::from_secs(TIMEOUT.as_secs() * PAGES.len() as u64 + 120);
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
/// Loads kept for the report at most (a run of a week makes 50 400).
const KEEP: usize = 100_000;
/// What went wrong after a page was drawn, kept for the report at most (all are counted).
const KEEP_AFTER: usize = 100;

const SCRIPT: &str = r#"'use strict';
// soak's page-load probe: a round per line on stdin, a JSON line per load (see crates/soak/src/pageload.rs)
const playwright = require('playwright');
const readline = require('readline');
const [origin, limitArg, lingerArg] = process.argv.slice(2);
const name = process.env.SOAK_NAME || '';
const password = process.env.SOAK_PASSWORD || '';
const LIMIT = Number(limitArg) || 60000;
const LINGER = Number(lingerArg) || 2000;
// (the app's mark on a change: the server answers 403 csrf without it)
const CSRF = { 'X-Sentry-Mate': '1' };
// where the app goes once signed in: a light page (its reads are cut off as the round goes on)
const AFTER_SIGN_IN = '/settings/display';
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const short = (e) => String((e && e.message) || e).split('\n')[0].slice(0, 300);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// drawn: <html data-ready> is the page's id (the router sets it once the page drew its first data and its fonts are
// in) and the page says no part of it "could not be loaded"; anything else it says (error:<id>, sign-in, not-found)
// is a failed load; `from` is the page an in-app step left, still on screen
function drawn([id, from]) {
  const r = document.documentElement.dataset.ready;
  if (!r || r === from) return null;
  const view = document.querySelector('main') || document.body;
  const text = ((view && view.innerText) || '').replace(/\s+/g, ' ').trim();
  if (r !== id) return { ok: false, said: r, text: text.slice(0, 200) };
  const i = text.indexOf('could not be loaded');
  return i < 0 ? { ok: true } : { ok: false, said: `${r}, a part not loaded`, text: text.slice(Math.max(0, i - 150), i + 50) };
}

// what goes wrong in a page from `since` on: an exception, an /api/ answer of 400 or more (a 401 is expected before
// signing in), a request of the site that failed (not one cut off: a page left, a context closed); a request that
// went out before `since` is the page before's
function watch(page, signingIn) {
  const t = { list: [], since: Date.now() };
  const sent = new WeakMap();
  const ours = (q) => (sent.get(q) || 0) >= t.since;
  const path = (u) => { try { return new URL(u).pathname; } catch { return u.slice(0, 100); } };
  page.on('request', (q) => sent.set(q, Date.now()));
  page.on('pageerror', (e) => t.list.push('page exception: ' + short(e)));
  page.on('response', (r) => {
    const s = r.status();
    if (s < 400 || !r.url().startsWith(origin + '/api/') || !ours(r.request())) return;
    if (signingIn && s === 401) return;
    t.list.push(`${r.request().method()} ${path(r.url())} answered ${s}`);
  });
  page.on('requestfailed', (q) => {
    const f = (q.failure() && q.failure().errorText) || '';
    if (!q.url().startsWith(origin) || !ours(q) || /abort|cancel/i.test(f)) return;
    t.list.push(`${q.method()} ${path(q.url())} failed: ${f}`);
  });
  return t;
}

async function timed(round, page, car, t, work) {
  const at = Date.now();
  t.list.length = 0;
  t.since = at;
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
  if (t.list.length) {
    ok = false;
    error = (error ? error + '; ' : '') + t.list.splice(0).slice(0, 10).join('; ');
  }
  out({ round, page, car, at_ms: at, ms, ok, error });
  return ok;
}

// what went wrong in the LINGER after a page was drawn (or failed): kept apart, not its load's
async function after(round, page, car, t) {
  await sleep(LINGER);
  if (t.list.length) out({ round, page, car, after_drawn: t.list.splice(0).slice(0, 10).join('; ') });
}

async function settled(page, id, from, left) {
  const h = await page.waitForFunction(drawn, [id, from], { timeout: left(), polling: 'raf' });
  return h.jsonValue();
}

async function open(page, path, id, left) {
  await page.goto(origin + path, { waitUntil: 'commit', timeout: left() });
  return settled(page, id, null, left);
}

// an in-app step: a click on a link to `path`, as a person's (the router takes clicks on the app's own links)
async function step(page, path, id, left) {
  const from = await page.evaluate((p) => {
    const was = document.documentElement.dataset.ready || null;
    const a = document.createElement('a');
    a.href = p;
    a.hidden = true;
    document.body.append(a);
    a.click();
    a.remove();
    return was;
  }, path);
  return settled(page, id, from, left);
}

// a fresh context: no cache, nothing kept, no service worker; with the session's cookies when given
async function fresh(browser, cookies) {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, serviceWorkers: 'block',
  });
  if (cookies) await context.addCookies(cookies);
  return context;
}

async function inFresh(browser, cookies, work) {
  const context = await fresh(browser, cookies);
  try {
    const page = await context.newPage();
    await work(page, watch(page, false));
  } finally {
    await context.close().catch(() => {});
  }
}

// ends the round's session: the server keeps 50 an account and ends the least recently used for a new one (the run's)
async function signOut(round, cookies) {
  let req = null;
  try {
    req = await playwright.request.newContext({
      baseURL: origin, ignoreHTTPSErrors: true, storageState: { cookies, origins: [] }, timeout: 10000,
    });
    const r = await req.delete('/api/v1/session', { headers: CSRF });
    out({ round, signed_out: r.status(), error: '' });
  } catch (e) {
    out({ round, signed_out: 0, error: short(e) });
  } finally {
    if (req) await req.dispose().catch(() => {});
  }
}

async function round(browser, job) {
  const r = job.round;
  let cookies = null;
  try {
    let signedIn = false;
    const context = await fresh(browser, null);
    try {
      const page = await context.newPage();
      const t = watch(page, true);
      signedIn = await timed(r, 'sign_in', null, t, async (left) => {
        const d = await open(page, '/sign-in?next=' + encodeURIComponent(AFTER_SIGN_IN), 'sign-in', left);
        if (!d.ok) return d;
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
      // (taken whatever the timing said: a session made is ended at the round's end)
      const st = await context.storageState().catch(() => null);
      cookies = st && st.cookies && st.cookies.length ? st.cookies : null;
    } finally {
      await context.close().catch(() => {});
    }
    if (!signedIn) return;
    if (!cookies) throw new Error('signed in, but the browser kept no session cookie');
    const c = encodeURIComponent(job.car);
    const c2 = encodeURIComponent(job.car2 || job.car);
    await inFresh(browser, cookies, async (page, t) => {
      await timed(r, 'all_cars', null, t, (left) => open(page, '/', 'fleet', left));
      await after(r, 'all_cars', null, t);
      await timed(r, 'overview_in_app', job.car2, t, (left) => step(page, `/cars/${c2}`, 'car', left));
      await after(r, 'overview_in_app', job.car2, t);
    });
    await inFresh(browser, cookies, async (page, t) => {
      await timed(r, 'overview', job.car, t, (left) => open(page, `/cars/${c}`, 'car', left));
      await after(r, 'overview', job.car, t);
    });
    await inFresh(browser, cookies, async (page, t) => {
      await timed(r, 'car_drives', job.car, t, (left) => open(page, `/cars/${c}/drives`, 'drives', left));
      await after(r, 'car_drives', job.car, t);
    });
  } finally {
    if (cookies) await signOut(r, cookies);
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
    /// When its navigation (or the in-app step's click) started.
    pub at_ms: u64,
    /// From then until it was drawn, or failed.
    pub ms: u64,
    /// Drawn (not failed, not timed out, nothing went wrong in the page meanwhile).
    pub ok: bool,
    /// Why not.
    pub error: String,
    /// Started in the measured run (from the history's settle on), not in the settle.
    pub live: bool,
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
                "ms": self.ms, "ok": self.ok, "error": self.error, "phase": phase(self.live) })
    }
}

fn phase(live: bool) -> &'static str {
    if live { "live" } else { "settle" }
}

/// The cars of round `n`: the round's car (its Overview and Drives) and the one the in-app step goes on to, half the
/// run's cars on (another car's reads, not the ones the round's own pages make).
fn cars_of(cars: &[String], n: u64) -> (&str, &str) {
    let len = cars.len() as u64;
    let at = |i: u64| cars[(i % len) as usize].as_str();
    (at(n), at(n + len / 2))
}

/// The car of `page` in a round of `car` and `car2` (None: not a car's page).
fn page_car(page: &str, car: &str, car2: &str) -> Option<String> {
    match page {
        "overview" | "car_drives" => Some(car.to_string()),
        "overview_in_app" => Some(car2.to_string()),
        _ => None,
    }
}

/// A line of the probe's script, read.
#[derive(Debug, PartialEq)]
enum Line {
    Ready,
    Load(Load),
    /// What went wrong in a page after it was drawn.
    After {
        round: u64,
        page: String,
        car: Option<String>,
        e: String,
    },
    /// The round's session ended: the answer's status (0: none), or why not.
    SignedOut {
        round: u64,
        status: u64,
        e: String,
    },
    RoundError {
        round: u64,
        e: String,
    },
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
    if let Some(status) = j["signed_out"].as_u64() {
        return Line::SignedOut { round, status, e: j["error"].as_str().unwrap_or("").to_string() };
    }
    let page = j["page"].as_str().and_then(|p| PAGES.iter().copied().find(|x| *x == p));
    let car = j["car"].as_str().map(str::to_string);
    if let Some(e) = j["after_drawn"].as_str() {
        return match page {
            Some(page) => Line::After { round, page: page.to_string(), car, e: e.to_string() },
            None => Line::Unread,
        };
    }
    match (page, j["at_ms"].as_u64(), j["ms"].as_u64(), j["ok"].as_bool(), j["error"].as_str()) {
        (Some(page), Some(at_ms), Some(ms), Some(ok), Some(error)) => {
            Line::Load(Load { round, page, car, at_ms, ms, ok, error: error.to_string(), live: false })
        }
        _ => Line::Unread,
    }
}

/// A sign-out the server took: ended (2xx), or already gone (401).
fn signed_out(status: u64) -> bool {
    (200..300).contains(&status) || status == 401
}

/// How a round ended.
#[derive(Debug, Default)]
struct RoundEnd {
    loads: Vec<Load>,
    /// What went wrong in its pages after they were drawn.
    after: Vec<String>,
    /// Its session's ending: the status and why not (None: not said).
    signed_out: Option<(u64, String)>,
    /// Why the round did not finish whole (its pages not reported are failed loads).
    trouble: Option<String>,
    /// The browser is to be started again.
    gone: bool,
    /// The run stopped meanwhile.
    stopped: bool,
}

/// The loads of round `round` (of `car` and `car2`, started at `start_ms`) the browser did not report, each failed
/// with `trouble`, timed until `now`. A round that reported a failed sign-in and no trouble has none (the pages are
/// not opened without a session).
fn unreported(
    loads: &[Load],
    trouble: Option<&str>,
    round: u64,
    (car, car2): (&str, &str),
    start_ms: u64,
    now: u64,
) -> Vec<Load> {
    let Some(trouble) = trouble else { return Vec::new() };
    PAGES
        .iter()
        .filter(|p| !loads.iter().any(|l| l.page == **p))
        .map(|page| Load {
            round,
            page,
            car: page_car(page, car, car2),
            at_ms: start_ms,
            ms: now.saturating_sub(start_ms),
            ok: false,
            error: format!("not reported: {trouble}"),
            live: false,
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
        .arg(LINGER.as_millis().to_string())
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

async fn round(b: &mut Browser, n: u64, (car, car2): (&str, &str), stop: &mut Stop) -> RoundEnd {
    let mut end = RoundEnd::default();
    let job = format!("{}\n", json!({ "round": n, "car": car, "car2": car2 }));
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
            Line::After { round, page, car, e } if round == n => end.after.push(format!(
                "{} {page}{}: {e}",
                utc(now_ms()),
                car.map(|c| format!(" of {c}")).unwrap_or_default()
            )),
            Line::SignedOut { round, status, e } if round == n => end.signed_out = Some((status, e)),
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

/// What the probe needs: the run's account (signed in on the sign-in page), the server's web port, the cars (in
/// turn), where the script and the summary go, the slow limit, and when the measured run began
/// ([`crate::feed::NOT_YET`] before).
pub struct Probe {
    pub name: String,
    pub password: String,
    pub server_port: u16,
    pub cars: Vec<String>,
    pub dir: PathBuf,
    pub summary: PathBuf,
    pub max_ms: u64,
    pub live_from: Arc<AtomicU64>,
}

/// The probe until the run stops: each minute's line appended to the summary, each load kept in the run's state
/// (`page_loads`), with what went wrong after a page was drawn and the sign-outs the server did not take.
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
    // (the relay apart: the rounds end first, their last minute's line written, then the relay goes)
    let relay = tokio::spawn(relay.run(p.server_port, SOURCE, AT_ONCE, stop.clone()));
    rounds(&p, &origin, &script, &s, stop).await;
    relay.abort();
    let _ = relay.await;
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
        let cars = cars_of(&p.cars, n);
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
                    keep(s, &mut minute, p, unreported(&[], Some(&e), n, cars, start_ms, now_ms()));
                }
            }
        }
        if let Some(b) = browser.as_mut() {
            let end = round(b, n, cars, &mut stop).await;
            if end.gone {
                browser = None;
            }
            let mut loads = end.loads;
            if !end.stopped {
                let more = unreported(&loads, end.trouble.as_deref(), n, cars, start_ms, now_ms());
                loads.extend(more);
            }
            keep(s, &mut minute, p, loads);
            with(s, |sh| after_round(sh, &end.after, end.signed_out.as_ref()));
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

/// Keeps a round's loads, in the order they started (a page not reported has the round's start), each marked live
/// when it started in the measured run.
fn keep(s: &S, minute: &mut Minute, p: &Probe, mut loads: Vec<Load>) {
    let live_from = p.live_from.load(Ordering::Relaxed);
    loads.sort_by_key(|l| l.at_ms);
    for mut l in loads {
        l.live = l.at_ms >= live_from;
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

/// Keeps what went wrong in a round's pages after they were drawn, and a sign-out the server did not take (noted the
/// first time: each one left is a session the server keeps until it ends the least recently used).
fn after_round(sh: &mut Shared, after: &[String], signed_out: Option<&(u64, String)>) {
    sh.page_load_after_n += after.len() as u64;
    for a in after {
        if sh.page_load_after.len() < KEEP_AFTER {
            sh.page_load_after.push(a.clone());
        }
    }
    if let Some((status, e)) = signed_out
        && !self::signed_out(*status)
    {
        sh.page_load_sign_out_failed += 1;
        if sh.page_load_sign_out_failed == 1 {
            sh.note(format!("page-load probe: a round's session did not end (status {status}): {e}"));
        }
    }
}

/// The loads of one minute and phase, for its line.
#[derive(Debug, Default)]
struct Minute {
    start_ms: u64,
    live: bool,
    loads: Vec<Load>,
}

impl Minute {
    /// Keeps a load: the line of the minute before when this load is the first of a new minute (or phase).
    fn add(&mut self, l: &Load, max_ms: u64) -> Option<String> {
        let m = minute_of(l.at_ms);
        let line = if m == self.start_ms && l.live == self.live { None } else { self.flush(max_ms) };
        self.start_ms = m;
        self.live = l.live;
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
        let settle = if self.live { "" } else { " (settle)" };
        Some(format!("page load {}{settle}: {}", utc(self.start_ms), words.join(", ")))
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

/// `report.json`'s `page_load` of the run's loads, and a failure line for each page with loads of the measured run
/// slower than `max_ms`, failed or timed out outside a restart's window or a host freeze ([`Load::excused`]); the
/// settle's are reported apart (`settle_pages`) and fail nothing. With `need`, a run whose measured run had no load
/// fails too (`on`: the probe ran).
pub fn report(
    loads: &[Load],
    restarts: &[Restart],
    freezes: &[(u64, u64)],
    rules: &Rules,
    max_ms: u64,
    on: bool,
    need: bool,
) -> (Value, Vec<String>) {
    let mut pages = serde_json::Map::new();
    let mut settle_pages = serde_json::Map::new();
    let mut failures = Vec::new();
    if need && !loads.iter().any(|l| l.live) {
        failures.push(
            "the page-load probe made no load in the measured run (the headless browser never ran: see the notes)"
                .to_string(),
        );
    }
    for page in PAGES {
        let live: Vec<&Load> = loads.iter().filter(|l| l.page == page && l.live).collect();
        let (excused, counted): (Vec<&Load>, Vec<&Load>) =
            live.iter().copied().filter(|l| l.failed(max_ms)).partition(|l| l.excused(restarts, freezes, rules));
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
        let mut j = Stats::of(live.iter().copied(), max_ms).json();
        j["failed_excused"] = json!(excused.len());
        j["failed_counted"] = json!(counted.iter().take(100).map(|l| l.json()).collect::<Vec<_>>());
        pages.insert(page.to_string(), j);
        let settle: Vec<&Load> = loads.iter().filter(|l| l.page == page && !l.live).collect();
        let mut j = Stats::of(settle.iter().copied(), max_ms).json();
        j["failed_first"] =
            json!(settle.iter().filter(|l| l.failed(max_ms)).take(20).map(|l| l.json()).collect::<Vec<_>>());
        settle_pages.insert(page.to_string(), j);
    }
    let mut minutes: BTreeMap<(u64, bool), Vec<&Load>> = BTreeMap::new();
    for l in loads {
        minutes.entry((minute_of(l.at_ms), l.live)).or_default().push(l);
    }
    let minutes: Vec<Value> = minutes
        .iter()
        .map(|((m, live), ls)| {
            let mut j = json!({ "minute": utc(*m), "phase": phase(*live) });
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
        "linger_s": LINGER.as_secs(), "source_address": SOURCE.to_string(), "drawn_when": drawn_when,
        "pages": pages, "settle_pages": settle_pages, "minutes": minutes,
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
            car: page_car(page, "c1", "c2"),
            at_ms,
            ms,
            ok,
            error: if ok { String::new() } else { "made up".into() },
            live: true,
        }
    }

    #[test]
    fn each_minute_has_its_line_once_it_ends() {
        let mut m = Minute::default();
        let settle = Load { live: false, ..load("all_cars", T - 30_000, 9_000, true) };
        assert_eq!(m.add(&settle, 5_000), None);
        // the measured run's first load ends the settle's line
        let line = m.add(&load("sign_in", T + 1_000, 900, true), 5_000).expect("the settle's line");
        assert!(line.starts_with("page load 2025-12-31T23:59:00Z (settle): sign_in n 0"), "{line}");
        assert!(line.contains("all_cars n 1 p50 9000 ms p99 9000 ms max 9000 ms, 1 failed"), "{line}");
        assert_eq!(m.add(&load("all_cars", T + 2_000, 1_200, true), 5_000), None);
        assert_eq!(m.add(&load("overview_in_app", T + 3_000, 400, true), 5_000), None);
        assert_eq!(m.add(&load("overview", T + 3_500, 6_000, true), 5_000), None);
        assert_eq!(m.add(&load("car_drives", T + 9_600, 60_000, false), 5_000), None);
        // the next minute's first load ends the minute before
        let line = m.add(&load("sign_in", T + 61_000, 700, true), 5_000).expect("the first minute's line");
        assert_eq!(
            line,
            "page load 2026-01-01T00:00:00Z: sign_in n 1 p50 900 ms p99 900 ms max 900 ms, 0 failed, \
             all_cars n 1 p50 1200 ms p99 1200 ms max 1200 ms, 0 failed, \
             overview_in_app n 1 p50 400 ms p99 400 ms max 400 ms, 0 failed, \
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
            // the settle's: reported apart, failing nothing
            Load { live: false, ..load("overview", T - 300_000, 30_000, true) },
            Load { live: false, ..load("all_cars", T - 240_000, 2_000, false) },
        ];
        assert!(!loads[0].failed(5_000));
        assert!(loads[1..].iter().all(|l| l.failed(5_000)));
        let (j, failures) = report(&loads, &[restart], &freezes, &rules, 5_000, true, true);
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(failures[0].starts_with("page load sign_in: 1 loads over 5000 ms"), "{failures:?}");
        assert!(failures[1].starts_with("page load overview: 3 loads over 5000 ms"), "{failures:?}");
        assert!(failures[1].contains("the worst 60000 ms at 2026-01-01T00:05:10Z of c1: made up"), "{failures:?}");
        let o = &j["pages"]["overview"];
        assert_eq!((o["n"].clone(), o["failed"].clone(), o["failed_excused"].clone()), (json!(7), json!(6), json!(3)));
        assert_eq!(o["failed_counted"].as_array().map(Vec::len), Some(3));
        assert_eq!(j["max_ms"], json!(5_000));
        let so = &j["settle_pages"]["overview"];
        assert_eq!((so["n"].clone(), so["max"].clone(), so["failed"].clone()), (json!(1), json!(30_000), json!(1)));
        assert_eq!(j["settle_pages"]["all_cars"]["failed_first"][0]["phase"], json!("settle"));
        assert_eq!(j["minutes"][0]["minute"], json!("2025-12-31T23:55:00Z"));
        assert_eq!(j["minutes"][0]["phase"], json!("settle"));
        assert_eq!(
            (j["minutes"][2]["phase"].clone(), j["minutes"][2]["overview"]["n"].clone()),
            (json!("live"), json!(1))
        );
        // a higher limit and no restart: the slow ones drawn are fine, the three failed ones fail
        let (_, higher) = report(&loads, &[], &[], &rules, 10_000, true, true);
        assert!(higher.iter().any(|f| f.starts_with("page load overview: 3 loads over 10000 ms")), "{higher:?}");
        // none failed: no failure line; none made in the measured run: a failure when one was needed
        assert!(report(&loads[..1], &[], &[], &rules, 5_000, true, true).1.is_empty());
        let (_, none) = report(&[], &[], &[], &rules, 5_000, true, true);
        assert_eq!(none.len(), 1, "{none:?}");
        let (_, settle_only) = report(&loads[8..], &[], &[], &rules, 5_000, true, true);
        assert_eq!(settle_only.len(), 1, "{settle_only:?}");
        assert!(settle_only[0].contains("no load in the measured run"), "{settle_only:?}");
        assert!(report(&[], &[], &[], &rules, 5_000, true, false).1.is_empty());
    }

    #[test]
    fn a_round_the_browser_did_not_finish_counts_its_pages_not_reported() {
        let signed_in = vec![load("sign_in", T, 800, true), load("all_cars", T + 900, 1_000, true)];
        let missing = unreported(&signed_in, Some("the browser ended"), 3, ("c7", "c3"), T, T + 5_000);
        assert_eq!(missing.iter().map(|l| l.page).collect::<Vec<_>>(), ["overview_in_app", "overview", "car_drives"]);
        assert!(missing.iter().all(|l| !l.ok && l.ms == 5_000 && l.round == 3));
        assert_eq!(missing[0].car.as_deref(), Some("c3"));
        assert!(missing[1..].iter().all(|l| l.car.as_deref() == Some("c7")));
        assert!(missing[0].error.contains("the browser ended"));
        // a finished round reports what it opened: a sign-in that failed leaves the pages unopened, not failed
        assert!(unreported(&[load("sign_in", T, 800, false)], None, 3, ("c7", "c3"), T, T + 5_000).is_empty());
        // the browser never started: every page failed
        assert_eq!(unreported(&[], Some("no node"), 0, ("c1", "c1"), T, T).len(), PAGES.len());
    }

    #[test]
    fn a_rounds_loads_are_kept_in_the_order_they_started_each_marked_live_or_not() {
        let s = crate::state::shared();
        let dir = std::env::temp_dir().join(format!("soak-pageload-keep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let p = Probe {
            name: String::new(),
            password: String::new(),
            server_port: 0,
            cars: vec!["c1".into()],
            dir: dir.clone(),
            summary: dir.join("summary.log"),
            max_ms: 5_000,
            live_from: Arc::new(AtomicU64::new(T + 1_000)),
        };
        let mut m = Minute::default();
        // a page the browser did not report has the round's start: earlier than those reported
        let late = Load { live: false, ..load("car_drives", T + 2_000, 1, true) };
        let missing = Load { live: false, ..load("overview", T, 3_000, false) };
        keep(&s, &mut m, &p, vec![late, missing]);
        let kept = with(&s, |sh| sh.page_loads.clone());
        assert_eq!(
            kept.iter().map(|l| (l.page, l.live)).collect::<Vec<_>>(),
            [("overview", false), ("car_drives", true)]
        );
        // the settle's minute had its line, the measured run's waits for its minute's end
        let summary = std::fs::read_to_string(dir.join("summary.log")).unwrap_or_default();
        assert_eq!(summary.lines().filter(|l| l.contains(" page load ")).count(), 1, "{summary}");
        assert!(summary.contains("(settle)"), "{summary}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_goes_wrong_after_a_page_was_drawn_and_a_sign_out_not_taken_are_kept_apart() {
        let mut sh = Shared::default();
        let after: Vec<String> = (0..150).map(|i| format!("made up {i}")).collect();
        after_round(&mut sh, &after, Some(&(204, String::new())));
        after_round(&mut sh, &[], Some(&(401, String::new())));
        assert_eq!(
            (sh.page_load_after_n, sh.page_load_after.len(), sh.page_load_sign_out_failed),
            (150, KEEP_AFTER, 0)
        );
        after_round(&mut sh, &[], Some(&(0, "made-up timeout".into())));
        after_round(&mut sh, &[], Some(&(500, String::new())));
        after_round(&mut sh, &[], None);
        assert_eq!(sh.page_load_sign_out_failed, 2);
        assert_eq!(sh.notes.iter().filter(|n| n.contains("did not end")).count(), 1, "noted once");
    }

    #[test]
    fn the_rounds_cars_go_in_turn_the_in_app_step_to_another() {
        let cars: Vec<String> = (1..=4).map(|i| format!("c{i}")).collect();
        assert_eq!(cars_of(&cars, 0), ("c1", "c3"));
        assert_eq!(cars_of(&cars, 5), ("c2", "c4"));
        assert_eq!(cars_of(&cars[..1], 7), ("c1", "c1"));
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
                error: String::new(),
                live: false,
            })
        );
        assert_eq!(parse(r#"{"round":4,"page":"sign_in","car":null,"at_ms":5,"ms":9,"ok":false,"error":"e"}"#), {
            Line::Load(Load {
                round: 4,
                page: "sign_in",
                car: None,
                at_ms: 5,
                ms: 9,
                ok: false,
                error: "e".into(),
                live: false,
            })
        });
        assert_eq!(
            parse(r#"{"round":4,"page":"overview","car":"c2","after_drawn":"page exception: x"}"#),
            Line::After { round: 4, page: "overview".into(), car: Some("c2".into()), e: "page exception: x".into() }
        );
        assert_eq!(
            parse(r#"{"round":4,"signed_out":204,"error":""}"#),
            Line::SignedOut { round: 4, status: 204, e: String::new() }
        );
        assert_eq!(
            parse(r#"{"round":4,"signed_out":0,"error":"t"}"#),
            Line::SignedOut { round: 4, status: 0, e: "t".into() }
        );
        assert!(signed_out(204) && signed_out(200) && signed_out(401));
        assert!(!signed_out(0) && !signed_out(403) && !signed_out(500));
        // a page it does not know, a time that is not one, not JSON: not read
        assert_eq!(parse(r#"{"round":4,"page":"x","at_ms":5,"ms":9,"ok":true,"error":""}"#), Line::Unread);
        assert_eq!(parse(r#"{"round":4,"page":"x","after_drawn":"y"}"#), Line::Unread);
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
        // told when the measured run begins (its loads before are the settle's)
        assert!(main.contains("live_from: live_from.clone()"));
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
        // each page in a context of its own, with the session's cookies only
        assert_eq!(SCRIPT.matches("await inFresh(browser, cookies,").count(), 3);
        // a page drawn with error panels, an /api/ answer of 400 or more or a failed request fails its load
        assert!(SCRIPT.contains("'could not be loaded'") && SCRIPT.contains("page.on('response'"));
        assert!(SCRIPT.contains("page.on('requestfailed'") && SCRIPT.contains("s < 400"));
        // the round's session is ended, whatever happened in it, with the app's CSRF mark
        let finally = SCRIPT.rfind("} finally {\n    if (cookies) await signOut(r, cookies);").expect("signed out");
        assert!(finally > SCRIPT.find("async function round(").expect("the round"));
        assert!(SCRIPT.contains("req.delete('/api/v1/session', { headers: CSRF })"));
        assert!(SCRIPT.contains("'X-Sentry-Mate': '1'"));
        // signed in on to a light page, not All cars
        assert!(SCRIPT.contains("const AFTER_SIGN_IN = '/settings/display'"));
    }
}
