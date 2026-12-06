//! The browser watcher (`--browser`): headless Chromium (Playwright, as `ui/tools/overview-live.test.js` drives it)
//! with the Overview page of a few measured cars open against the real server, signed in with the run's session.
//! The page notes each drawing of its live values once all its paint calls are done (`<html data-live-drawn>`), with
//! the newest time of a value read from the car (SMO) in its own merged Now (`data-live-smo-at`): a delta the page
//! failed to merge, or a paint that threw, is not drawn. Each time it changes the wall-clock time and that SMO time
//! are printed. A log is drawn once the page drew an SMO time at or past its newest sample: from its due time to then
//! is the page's latency, and a log the live stream showed but the page did not draw within its pace (and the
//! threshold from its due time) is a page stall. An exception in a page (`pageerror`) fails the run (exit 3), as does
//! a line of the script the watcher cannot read (kept as a watch error of its car too): a draw dropped unread would
//! show as a page stall that never was.
//!
//! It needs `node` and Playwright's Chromium (`NODE_PATH=/usr/lib/node_modules`, browsers in
//! `~/.cache/ms-playwright`). A page sent to the sign-in page (a restart that lost the session) is signed in again
//! with the run's cookies.

use crate::http::Web;
use crate::state::{S, Shared, with};
use crate::util::{Res, Stop, nap, now_ms, stopped};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const SCRIPT: &str = r#"'use strict';
// soak's browser watcher: prints a JSON line per drawing of each car's Overview (see crates/soak/src/browser.rs)
const playwright = require('playwright');
const readline = require('readline');
const [origin, carsArg, cookiesArg] = process.argv.slice(2);
const cars = carsArg.split(',');
let cookies = JSON.parse(cookiesArg);
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');

// (the page notes each drawing of its live values once it is done: <html data-live-drawn>, with data-live-smo-at the
// newest time of a value read from the car in its own merged Now; read each frame)
function instrument() {
  window.__soak = { draws: [] };
  let seen = null;
  const read = () => {
    const ds = document.documentElement && document.documentElement.dataset;
    const d = ds && ds.liveDrawn;
    if (d && d !== seen) { seen = d; window.__soak.draws.push([Math.round(performance.timeOrigin + Number(d)), Number(ds.liveSmoAt) || 0]); }
    requestAnimationFrame(read);
  };
  requestAnimationFrame(read);
}

(async () => {
  const browser = await playwright.chromium.launch();
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 } });
  const setCookies = async () => context.addCookies(cookies.map(([name, value]) => ({ name, value, url: origin })));
  await setCookies();
  await context.addInitScript(instrument);
  const pages = {};
  for (const car of cars) {
    const page = await context.newPage();
    page.on('pageerror', (e) => out({ car, pageerror: String(e.message).slice(0, 300) }));
    pages[car] = page;
    await page.goto(`${origin}/cars/${car}`).catch((e) => out({ car, error: 'goto: ' + e.message }));
  }
  readline.createInterface({ input: process.stdin }).on('line', async (l) => {
    try { cookies = JSON.parse(l); await setCookies(); } catch { /* not ours */ }
  });
  out({ ready: true });
  const lastDraw = {};
  for (;;) {
    await new Promise((r) => setTimeout(r, 250));
    for (const car of cars) {
      const page = pages[car];
      try {
        if (!new URL(page.url()).pathname.startsWith(`/cars/${car}`)) {
          out({ car, need: 'session', at: page.url() });
          await new Promise((r) => setTimeout(r, 1000));
          await page.goto(`${origin}/cars/${car}`).catch(() => {});
          continue;
        }
        const draws = await page.evaluate(() => { const d = window.__soak ? window.__soak.draws : []; if (window.__soak) window.__soak.draws = []; return d; });
        for (const [ms, smo] of draws) { out({ car, drawn_ms: ms, smo_at_ms: smo }); lastDraw[car] = ms; }
      } catch (e) {
        out({ car, error: 'watch: ' + String(e.message).slice(0, 200) });
      }
    }
  }
})().catch((e) => { out({ fatal: String(e && e.stack || e).slice(0, 2000) }); process.exit(1); });
"#;

/// Runs the watcher for `cars` until the run stops (started again if it ends).
pub async fn run(web: Arc<Web>, port: u16, cars: Vec<String>, dir: std::path::PathBuf, s: S, mut stop: Stop) {
    let script = dir.join("browser-watch.js");
    if let Err(e) = std::fs::write(&script, SCRIPT) {
        with(&s, |sh| sh.note(format!("browser: {e}")));
        return;
    }
    with(&s, |sh| {
        for c in &cars {
            if let Some(t) = sh.cars.get_mut(c) {
                t.page = true;
            }
        }
    });
    while !stopped(&stop) {
        if let Err(e) = once(&web, port, &cars, &script, &s, &mut stop).await {
            with(&s, |sh| sh.note(format!("browser watcher ended: {e}")));
        }
        nap(&mut stop, Duration::from_secs(5)).await;
    }
}

fn cookies_json(web: &Web) -> String {
    serde_json::to_string(&web.cookies()).unwrap_or_else(|_| "[]".into())
}

async fn once(web: &Web, port: u16, cars: &[String], script: &Path, s: &S, stop: &mut Stop) -> Res<()> {
    let node_path = std::env::var("NODE_PATH").unwrap_or_else(|_| "/usr/lib/node_modules".into());
    let mut child = tokio::process::Command::new("node")
        .arg(script)
        .arg(format!("https://localhost:{port}"))
        .arg(cars.join(","))
        .arg(cookies_json(web))
        .env("NODE_PATH", node_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("starting node: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("no stdout")?).lines();
    let mut asked = 0u64;
    loop {
        let line = tokio::select! {
            l = lines.next_line() => l.map_err(|e| e.to_string())?,
            _ = stop.changed() => return Ok(()),
        };
        let Some(line) = line else { return Err(format!("node ended: {:?}", child.wait().await)) };
        match parse(&line) {
            Line::Fatal(f) => return Err(f),
            Line::Drawn { car, smo_at_ms, drawn_ms } => with(s, |sh| sh.page_drawn(&car, smo_at_ms, drawn_ms)),
            Line::PageError { car, e } => {
                // (an exception in the page: a failure of the run)
                with(s, |sh| {
                    if let Some(t) = sh.cars.get_mut(&car) {
                        t.page_exceptions += 1;
                        if t.page_errors.len() < 50 {
                            t.page_errors.push(format!("{} {e}", crate::util::utc(now_ms())));
                        }
                    }
                });
            }
            // (the watcher's own trouble: a page sent away or reloading as the server restarts)
            Line::Error { car, e } => with(s, |sh| watch_error(sh, &car, &e)),
            Line::NeedSession => {
                if now_ms() > asked + 10_000 {
                    asked = now_ms();
                    let _ = web.sign_in().await;
                    let _ = stdin.write_all(format!("{}\n", cookies_json(web)).as_bytes()).await;
                    with(s, |sh| *sh.mqtt.entry("browser_signed_in_again".into()).or_default() += 1);
                }
            }
            Line::Ready => with(s, |sh| sh.note(format!("browser watcher: Overview open for {}", json!(cars)))),
            Line::Unread { car } => {
                // (a line none of the above reads: counted and kept as a watch error, never dropped unseen; a
                // draw it hid would leave the page's marks waiting and be taken for a page stall)
                let short: String = line.chars().take(200).collect();
                with(s, |sh| {
                    sh.browser_unread += 1;
                    if let Some(t) = sh.cars.get_mut(&car) {
                        t.watch_unread += 1;
                    }
                    watch_error(sh, &car, &format!("unread line: {short}"));
                });
            }
        }
    }
}

/// A line of the watcher's script, read.
#[derive(Debug, PartialEq)]
enum Line {
    Fatal(String),
    Drawn {
        car: String,
        smo_at_ms: u64,
        drawn_ms: u64,
    },
    PageError {
        car: String,
        e: String,
    },
    Error {
        car: String,
        e: String,
    },
    NeedSession,
    Ready,
    /// Not JSON, or none of the above (`car` empty when it names none).
    Unread {
        car: String,
    },
}

/// A time in ms: a whole number, or a fractional one (the page's own clock is in fractions of a ms), rounded.
fn ms(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        let f = v.as_f64().filter(|f| f.is_finite() && *f >= 0.0)?;
        // (a JSON number past u64 saturates: no time is that far)
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(f.round() as u64)
    })
}

fn parse(line: &str) -> Line {
    let j: Value = serde_json::from_str(line).unwrap_or(Value::Null);
    let car = j["car"].as_str().unwrap_or("").to_string();
    if let Some(f) = j["fatal"].as_str() {
        Line::Fatal(f.to_string())
    } else if let (Some(drawn_ms), Some(smo_at_ms)) = (ms(&j["drawn_ms"]), ms(&j["smo_at_ms"])) {
        Line::Drawn { car, smo_at_ms, drawn_ms }
    } else if let Some(e) = j["pageerror"].as_str() {
        Line::PageError { car, e: e.to_string() }
    } else if let Some(e) = j["error"].as_str() {
        Line::Error { car, e: e.to_string() }
    } else if j["need"] == "session" {
        Line::NeedSession
    } else if j["ready"] == true {
        Line::Ready
    } else {
        Line::Unread { car }
    }
}

/// Keeps a watch error of `car` (the first 50), or notes it when the line names no car of the run.
fn watch_error(sh: &mut Shared, car: &str, e: &str) {
    match sh.cars.get_mut(car) {
        Some(t) => {
            if t.watch_errors.len() < 50 {
                t.watch_errors.push(format!("{} {e}", crate::util::utc(now_ms())));
            }
        }
        None => sh.note(format!("browser watcher: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fractional_draw_time_is_read_rounded_not_dropped() {
        // (the page's draw time is `performance.timeOrigin` plus its own `performance.now()`: fractions of a ms)
        assert_eq!(
            parse(r#"{"car":"c1","drawn_ms":1764961337123.6,"smo_at_ms":1764961330000}"#),
            Line::Drawn { car: "c1".into(), smo_at_ms: 1_764_961_330_000, drawn_ms: 1_764_961_337_124 }
        );
        assert_eq!(
            parse(r#"{"car":"c1","drawn_ms":5,"smo_at_ms":2.4}"#),
            Line::Drawn { car: "c1".into(), smo_at_ms: 2, drawn_ms: 5 }
        );
    }

    #[test]
    fn a_line_the_watcher_cannot_read_is_unread_not_dropped() {
        assert_eq!(parse(r#"{"car":"c1","drawn_ms":-3,"smo_at_ms":1}"#), Line::Unread { car: "c1".into() });
        assert_eq!(parse(r#"{"car":"c2","drawn_ms":"soon"}"#), Line::Unread { car: "c2".into() });
        assert_eq!(parse("not json"), Line::Unread { car: String::new() });
        assert_eq!(parse(r#"{"car":"c1","need":"session","at":"x"}"#), Line::NeedSession);
        assert_eq!(parse(r#"{"ready":true}"#), Line::Ready);
        assert_eq!(parse(r#"{"car":"c1","error":"goto: x"}"#), Line::Error { car: "c1".into(), e: "goto: x".into() });
    }
}
