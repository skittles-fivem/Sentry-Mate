Sentry Mate browser-delivery measurement (made-up data only)
============================================================

Files
  compare.js   node compare.js before.json after.json [...]: a markdown table of runs side by side, and means
  idle.js      what an open page costs while nothing is touched, on the dev API server (no seeded server needed):
               node idle.js --pack horizon [--page /cars/c1] [--seconds 120] [--server-args "--rows-every-s 3"];
               main-thread and whole-browser CPU, heap, DOM nodes and listeners over time (a leak shows as a rise), and
               the API requests a minute, in all and by kind of read (the event stream itself is not one).
               --hidden: the page is told it is hidden and measured from 150 s after (the stream is let go of after
               2 min): the requests have to be 0. The browser's own slowing of hidden tabs is not reproduced, so go by
               the requests, not by the CPU. Runs worth comparing before and after a change:
                 --page / , /cars/c1 and /cars/c1/timeline with --hidden --seconds 300
                   --server-args "--sse-interval-ms 500 --rows-every-s 60"
                 /cars/c1 (also with ?preset=7d) and /cars/c1/timeline with --seconds 600
                   --server-args "--rows-every-s 60", then --server-args "--rebuild-running"
  measure.js   the harness: per pack x page, a cold load, a warm load and a return visit on an emulated phone; writes
               JSON + a markdown table
  pages.js     the pages measure.js can open, each with its address
  setup.js     first-run setup of a freshly seeded server (reads SETUP-CODE.txt, POST /api/v1/setup over HTTPS)
  settled.js   waits until the engine has decoded the seeded logs (drive/charge counts stop changing)
  run.sh       stop/start a given binary on the seeded data folder and run the harness

Needs: Node with Playwright resolvable via require('playwright') and its Chromium; a sentry-mate binary built
with --features dev-seed only for seeding (serving works with any build).

Below, P is a scratch folder holding a copy of these files, with ui/tools/builtin-packs.js in the folder above it (data/ and keys/ go next to them; keep it out of the
repository), D=$P/data, K=$P/keys.

1. Seed once (already done for the baseline: 30 light days, 2 cars, start 31 days before 2026-11-23)
     cargo build --release -p sentry-mate --features dev-seed --locked
     B=target/release/sentry-mate
     mkdir -p $D $K
     $B --data $D --keys $K init                       # prints a recovery key (made-up server; not needed)
     $B --data $D --keys $K dev seed --days 30 --cars 2 --light --start $(date -u -d '31 days ago' +%F)   # ~3 min
     $B --data $D --keys $K serve --bind 127.0.0.1 > $P/server.log 2>&1 &
     until curl -sk -o /dev/null https://127.0.0.1:10101/health; do sleep 1; done
     node $P/setup.js --base https://127.0.0.1:10101 --keys $K      # admin "owner" / "correct horse battery staple"
     node $P/settled.js --base https://127.0.0.1:10101              # ~4 min until 64 drives per car
   Note: the seed is relative to "today", so a period preset (24h, 30d) shows less history as days pass. For a
   fair A/B compare both binaries on the same day, or reseed into a new folder (--start fixed) for both.

2. Rerun with another binary on the same data folder (the account and the seeded history are kept; the engine
   may rebuild for a while after a newer binary starts, so settled.js runs first):
     $P/run.sh /path/to/sentry-mate improved          # -> $P/improved.json, $P/improved.md, $P/improved.log
   or by hand:
     pkill -f -- "--data $D --keys $K serve" ; $BIN --data $D --keys $K serve --bind 127.0.0.1 > $P/server.log 2>&1 &
     until curl -sk -o /dev/null https://127.0.0.1:10101/health; do sleep 1; done
     node $P/settled.js
     TMPDIR=$P node $P/measure.js --label improved --out $P/improved.json --md $P/improved.md
     pkill -f -- "--data $D --keys $K serve"

measure.js options
  --base URL (https://127.0.0.1:10101)  --user owner  --pass '...'  --car c1 (default: first car)
  --packs instrument,logbook,horizon,console,pebble,manager
  --pages car,drives,drive,charges,battery,statistics,settings,settings-integrations (these when left out; also:
          fleet, thermal, timeline, charge, logbook, trip, software, health, signals-chart, efficiency, logs, travel,
          places, wall-connector-report, settings-cars, settings-server, settings-maps, import, system), or all for
          every one. The pages asked for are written into the results: compare means only of runs over the same pages.
          "Live" has no page of its own: thermal and car are the ones the live stream keeps up to date
  --out FILE.json  --md FILE.md  --label NAME  --timeout 90000  --quiet 500
  --cpu 4  --latency 150  --no-throttle  --warm-pause MS  --verbose (every request in the JSON)
  --desktop  1440x900 at 1x, no touch, no CPU or network throttling
  --nav      after the first page's warm load, in-app navigation to each other page (the pack's own link clicked,
             after a hover and touchstart on it; else history.pushState + popstate), timed in the page's clock from the
             click to the new view ready (its data-ready set again by the page, the path the new one); rows "nav"
  --back [N] on drives, charges and timeline over all time, last: "Show more" N times (2), a row past the first page
             opened, then Back: ms until that row is where it was and until ready, rows, reads of the list, long tasks
             ("backs" in the JSON, a table of its own in the markdown; timeline only when --pages names it)
  --drive ID the drive page's drive (default: the car's first drive)
  --charge ID the charge page's charge (default: the car's first charge)
  --no-return leaves the return visits out (see "return" below)
  --query Q  put behind the address of every page loaded: --query preset=all (not for the pages of --nav)
  --device laptop (1440x900 at 1x, CPU 2x, no network throttling unless --latency)  --scroll (scroll the list: fps)
  --pages logbook (also: the Logbook). rows ms / list ms: first list row painted, from navigation / from the list's
  request; dom rows and nodes at the end. The dev server works too: --base http://127.0.0.1:PORT --user admin
  --pass sentry-mate-dev (serve.py --drives 3000 for a long Logbook)

What is measured (see the header of measure.js for detail)
  device   390x844 CSS px, deviceScaleFactor 3, isMobile, hasTouch (Android Chrome UA)
  CPU      Emulation.setCPUThrottlingRate {rate: 4}
  network  Network.emulateNetworkConditions {latency 150 ms, download 180000 B/s (1.6 Mbit/s x 0.9),
           upload 84375 B/s (750 kbit/s x 0.9)}
           on the page and on the site's service worker (the browser's CDP endpoint, auto-attached): the page's
           throttling does not reach a request the worker answers, so before 2026-11-24 the worker's API reads (warm
           loads, navigations) took no round trip; --no-sw-throttle measures that way still, for comparison
  cold     a new persistent Chromium profile (empty disk cache) per pack/page, session cookie copied in
  warm     page.goto of the same URL again in that same page (HTTP cache warm; packs answer
           Cache-Control: no-cache + ETag, so static files come back as 304s)
  return   the same URL once more, last of all, with every service worker stopped just before (ServiceWorker.enable and
           ServiceWorker.stopAllWorkers over CDP, from a blank page so that the page before does not wake it): a person
           who comes back after a while. The browser stops an idle worker by itself after half a minute or so, but not
           one a debugger is attached to, as here, so a pause would measure a warm load again. The files are still kept;
           the worker's memory of answers is empty and it has to start. worker_stopped in the JSON: true, false (still
           running after 5 s: the row is a warm one, and the run says WORKER NOT STOPPED) or null (no worker there)
  bytes    sum of encodedDataLength from Network.loadingFinished (headers + body on the wire); split static vs /api/
           (the module worker's own script is sized through Playwright, its response never reaches the page session)
  requests count split static vs /api/ (the SSE stream /api/v1/events counts as one api request, never its bytes)
  protocol Network.responseReceived response.protocol
  FCP      performance 'first-contentful-paint'
  TTU      "time to usable", in the page's clock from navigation start: max( the moment the main view (#view in
           instrument/horizon/console/manager, #main in logbook/pebble) last became ready = it has an element child
           and text, no aria-busy="true" on it or inside it, and no loading placeholder inside it (.loading,
           .page--loading, .lb-loading, .loading-grid, .loading-head, .skeleton*) ; the last responseEnd of any
           resource except /api/v1/events ). The run waits for that plus 500 ms with nothing in flight
           (Playwright's view of requests, workers included; SSE excluded). Counts are taken up to that point.
           It counts what loads in the background after the view is ready too, so read it with:
  view ready  (view_ready_ms) the view's part of it alone
  page     (page_ms) the later of view ready and the last answer to anything asked for before it (the page's own work,
           without the background loads; after_ready counts those)
  --warm-pause 6000 lets the service worker finish installing and the background loads end before the warm load, as for
           a person who comes back; without it a warm row can hold the rest of the cold load
  --signed-in  the profile carries the note of a browser that was signed in at its last page (an emptied cache, not a
           first visit): its session reads leave from boot.js
  long tasks  PerformanceObserver 'longtask' (buffered, injected by addInitScript): count, total ms, max
  snaps    the runs of core/snap.js over the whole page (its performance measures sm-snap): count, the one as the page
           is put in place (snap_ready_ms), the longest, all of them, and document.fonts.status when the view was ready
  dup GETs    identical API GET URLs (path+query) requested more than once during the load (SSE excluded): sum of n-1;
              a stale-ok read the service worker answers from its memory (X-Sentry-Mate-Stale) reaches no server
              and is not counted (memory_api_gets in the JSON counts those)

Page paths (all packs share ui/packs/*/web/shared/state.js ROUTES):
  fleet / (All cars, where the installed app starts), thermal /cars/{car}/thermal, timeline /cars/{car}/timeline,
  charge /cars/{car}/charges/{charge}, logbook /cars/{car}/logbook, trip /cars/{car}/trip,
  software /cars/{car}/software, health /cars/{car}/health, signals-chart /cars/{car}/signals-chart,
  efficiency /cars/{car}/efficiency, logs /cars/{car}/logs, travel /travel, places /places,
  wall-connector-report /reports/wall-connector, settings-cars /settings/cars, settings-server /settings/server,
  settings-maps /settings/maps, import /settings/import, system /system (Health, for the whole server),
  car /cars/{car}, drives /cars/{car}/drives, drive /cars/{car}/drives/{drive}, charges /cars/{car}/charges,
  battery /cars/{car}/battery, statistics /cars/{car}/statistics, settings-integrations /settings/integrations,
  settings /settings/display ("Settings: Display and units"; no pack has a plain /settings route of its own,
  manager's 'settings' hub page id aside)
The pack is chosen per account with PATCH /api/v1/me/preferences {ui_pack: "<id>"} (set back to null at the end).

Caveats seen on the baseline (origin/main 5fdaf34, 2026-11-23)
  - Warm loads of the pages that load the map (car, charges) in instrument, logbook, horizon and manager, plus
    logbook battery, fetched some files again in full (200, not 304): maplibre-gl.mjs (1.1 MB), sometimes app.css
    or a page module. With --no-throttle the same instrument car warm load is all 304s (98 KiB), and pebble and
    console warm loads are 304s under throttling too, so it is tied to Chrome's cache under DevTools network
    emulation and/or how those packs load the module; cause not established. Compare runs made under the same
    conditions; check the "biggest" list in the JSON (status 200 vs 304).
  - The worker script (maplibre-gl-worker.mjs) is sized via Playwright (its CDP events go to the worker target).
  - The server speaks HTTP/1.1 only here, so every request is h1 in the baseline.
  - One run per row: expect some noise on TTU; run twice for close calls.
