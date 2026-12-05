//! The browser watcher (`--browser`): headless Chromium (Playwright, as `ui/tools/overview-live.test.js` drives it)
//! with the Overview page of a few measured cars open against the real server, signed in with the run's session.
//! Before the page's own scripts the live stream is watched as the page gets it (each car's Now merged from its
//! deltas, its newest SMO time), and each time the page draws its live values (`<html data-live-drawn>`) the
//! wall-clock time and that SMO time are printed. A log is drawn once the page drew an SMO time at or past its newest
//! sample: from its due time to then is the page's latency, and a log the live stream showed but the page did not
//! draw within the threshold (and a second more for the page's own pace) is a page stall.
//!
//! It needs `node` and Playwright's Chromium (`NODE_PATH=/usr/lib/node_modules`, browsers in
//! `~/.cache/ms-playwright`). A page sent to the sign-in page (a restart that lost the session) is signed in again
//! with the run's cookies.

use crate::http::Web;
use crate::state::{S, with};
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

function instrument() {
  const merge = (d, p) => {
    if (p && typeof p === 'object' && !Array.isArray(p) && !('at_ms' in p && 'value' in p) && d && typeof d === 'object' && !Array.isArray(d)) {
      for (const [k, v] of Object.entries(p)) {
        if (v === null) delete d[k];
        else if (d[k] && typeof d[k] === 'object' && typeof v === 'object' && !Array.isArray(v)) d[k] = merge(d[k], v);
        else d[k] = v;
      }
      return d;
    }
    return p;
  };
  const smoAt = (v) => {
    let best = 0;
    const walk = (x) => {
      if (!x || typeof x !== 'object') return;
      if (Array.isArray(x)) { x.forEach(walk); return; }
      if ('at_ms' in x && 'value' in x && Array.isArray(x.sources)) {
        if (x.sources.some((s) => s && s.kind === 'smo')) best = Math.max(best, x.at_ms || 0);
        return;
      }
      for (const [k, y] of Object.entries(x)) {
        if (k === 'buses' && Array.isArray(y)) y.forEach((b) => { best = Math.max(best, (b && b.at_ms) || 0); });
        else if (k !== 'inputs') walk(y);
      }
    };
    walk(v);
    return best;
  };
  const car = (location.pathname.match(/^\/cars\/([^/]+)/) || [])[1];
  window.__soak = { now: null, smo: 0, draws: [] };
  const Real = window.EventSource;
  window.EventSource = class extends Real {
    constructor(...a) {
      super(...a);
      window.__soak.now = null;
      this.addEventListener('now', (e) => {
        try {
          const j = JSON.parse(e.data);
          if (j.car !== car) return;
          window.__soak.now = window.__soak.now == null ? j.now : merge(window.__soak.now, j.now);
          window.__soak.smo = smoAt(window.__soak.now);
        } catch { /* not JSON */ }
      });
    }
  };
  let seen = null;
  const read = () => {
    const d = document.documentElement && document.documentElement.dataset.liveDrawn;
    if (d && d !== seen) { seen = d; window.__soak.draws.push([Date.now(), window.__soak.smo]); }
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
    page.on('pageerror', (e) => out({ car, error: String(e.message).slice(0, 300) }));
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
        let j: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if let Some(f) = j["fatal"].as_str() {
            return Err(f.to_string());
        }
        let car = j["car"].as_str().unwrap_or("").to_string();
        if let (Some(ms), Some(smo)) = (j["drawn_ms"].as_u64(), j["smo_at_ms"].as_u64()) {
            with(s, |sh| sh.page_drawn(&car, smo, ms));
        } else if let Some(e) = j["error"].as_str() {
            with(s, |sh| {
                if let Some(t) = sh.cars.get_mut(&car)
                    && t.page_errors.len() < 50
                {
                    t.page_errors.push(format!("{} {e}", crate::util::utc(now_ms())));
                }
            });
        } else if j["need"] == "session" && now_ms() > asked + 10_000 {
            asked = now_ms();
            let _ = web.sign_in().await;
            let _ = stdin.write_all(format!("{}\n", cookies_json(web)).as_bytes()).await;
            with(s, |sh| *sh.mqtt.entry("browser_signed_in_again".into()).or_default() += 1);
        } else if j["ready"] == true {
            with(s, |sh| sh.note(format!("browser watcher: Overview open for {}", json!(cars))));
        }
    }
}
