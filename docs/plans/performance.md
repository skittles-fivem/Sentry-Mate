# Performance

## Delivery

How fast the pages reach the browser and paint: what the server sends and how (compression, caching, HTTP/2), and
what a page asks for before it is usable. The server's own work on each answer (queries over long histories) is
a separate part.

### How it is measured

`ui/tools/perf/` (how to run it: `ui/tools/perf/README.txt`):
- **Server:** the release binary (`--features dev-seed`) on a seeded data folder: 2 made-up cars, 30 light days,
  64 drives per car.
- **Browser:** Chromium through Playwright, an emulated phone (390x844 at 3x, touch), with:
  - CPU 4x slower (`Emulation.setCPUThrottlingRate`);
  - a Fast 3G-like network: 150 ms latency, 1.44 Mbit/s down, 675 kbit/s up.
- **Pages:** each pack's car (`/cars/c1`), drives, charges and battery pages, and Settings: Display and units.
- **Loads:** each page cold (a new browser profile, empty cache) and then warm (the same URL again in the same
  page).
- **What is counted:**
  - **bytes:** on the wire, headers included;
  - **requests:** pack files plus API calls;
  - **FCP:** first contentful paint;
  - **TTU, time to usable:** the main view has its content, nothing in it is busy or a placeholder, and the last
    file or API answer the page asked for has arrived;
  - **long tasks:** over 50 ms;
  - **duplicate API GETs:** the same URL asked for twice in one load.
- **Noise:** one run per row, so allow a few hundred ms on TTU.

Runs:
- **baseline:** origin/main `5fdaf34`, before any of the changes below.
- **step1:** the server changes only (below), on the same data folder the same day. Its base is a little older
  (`880fa26`); the commits in between change no page measured here.
- **step2:** step 1 and the page changes (below), on origin/main `a14f0cf` (with that day's page-speed work by another session), the same
  data folder the same day.

### What changed

Step 1, the server (`crates/web`):
- **Compressed pack files:** built-in pack files go in brotli (quality 11) or gzip (level 9), made at build time
  (`build.rs`, kept in `OUT_DIR` by content hash, one copy per distinct file). An uploaded pack's files are
  compressed the first time they are asked for. `Content-Encoding`, `Vary: Accept-Encoding`, and a tag per
  encoding.
  Later: only the brotli copies of what the built-in packs serve are made at build time; every other copy (gzip, the
  sources a bundle replaces) is made the first time it is asked for, at a quicker level.
  - MapLibre GL: 1.1 MB → 243 KB.
  - A pack's `app.css`: about 135 KB → 14 to 22 KB.
- **Versioned addresses:**
  - `index.html` loads the pack's files from `/_v/<version>/...`, where the version is a hash of every file the
    pack serves. Those are `Cache-Control: public, max-age=31536000, immutable`; a new build or pack changes
    every address.
  - Files load each other by relative addresses, so they stay under the same version.
  - `index.html` itself is `no-cache` with an `ETag`. Any other address of a file is `no-cache` with an `ETag`
    and `304`: an unversioned path, or a version that is no longer the pack's (a tab left open across an update).
  - The CSP and the rest of the per-pack rules are unchanged.
- **Module preloading:** `index.html` names every module the first page imports statically (following imports all
  the way down) as `<link rel="modulepreload">`, so the browser asks for them at once instead of level by level.
- **API answers** (`crates/web/src/delivery.rs`):
  - JSON and CSV answers of 1 KB or more go in brotli (quality 4) or gzip.
  - A successful `GET` with a JSON body gets a weak `ETag` (a hash of the body) and `Cache-Control: private,
    no-cache`, and `304` with no body when `If-None-Match` names it.
  - Paths that may carry a secret (tokens, keys, setup, `/me`, sessions, two-step, exports, the move) stay
    `no-store`, untagged and uncompressed.
  - Streams (`/api/v1/events`) go as they are.
  - Compression gives another site nothing to measure: the session cookie is `SameSite=Strict`.
- **HTTP/2:** the web port offers `h2` by ALPN, still TLS 1.3 only. One connection carries every request of a tab;
  HTTP/1.1 with keep-alive stays for clients that don't offer `h2`.

Step 2, the pages (`ui/`):
- **Map and chart style sheets:** they are no longer in `index.html`'s head (console, horizon, instrument,
  manager), where they held up the first paint. The map and chart loaders fetch the library and its style sheet
  together and draw nothing until both are in.
- **Relative addresses:** fonts in CSS, page style sheets, uPlot, MapLibre and its worker, and the brand image are
  named relative to the file. They load under `/_v/<version>/` too, so a warm load revalidates nothing.
- **Fonts:** every `@font-face` already had `font-display: swap`. Each pack now preloads the 2 or 3 font files
  its first paint uses (measured), and no others.
- **API reads** (`ui/shared/api.js`):
  - **Identical reads in flight** share one request, keyed by URL, accept and headers.
  - **Kept answers:** the session's `/me` at start is read with `keep: true`, so the map's tile settings
    (`maxAgeMs`) take that answer. That removed the second `/api/v1/me` on every map page.
  - **Revalidation:** reads go with `cache: 'no-cache'`, so the browser revalidates with the server's `ETag`
    and an unchanged answer comes back as `304` without a body.
- **Pages fixed:** logbook battery and console settings each asked for the same data twice; they now reuse it.

### Results

Means over the 6 packs x 5 pages:

| mean over 6 packs × 5 pages | baseline | step1 | step2 |
|---|---|---|---|
| cold TTU s | 11.1 | 5.4 | 5.3 |
| cold FCP s | 3.6 | 1.7 | 1.6 |
| cold KiB | 1279 | 512 | 472 |
| warm TTU s | 7.2 | 2.8 | 2.6 |
| warm FCP s | 1.7 | 0.5 | 0.5 |
| warm KiB | 476 | 120 | 60 |

- **Protocol:** every request of step1 and step2 went over HTTP/2; every request of the baseline over HTTP/1.1.
- **Duplicate API GETs** (the same URL twice in one load), summed over all 60 loads: 28 in the baseline, none in step2.
- **API bytes** per page load: 56 KiB → 10 KiB.
- **Warm loads in step2:** no pack file is asked for again (no `304` either).
- **Long tasks** per cold load are a little higher in step2: 1.4 s → 1.6 s (warm: 1.1 s in both). With the files
  arriving sooner and at once, more script runs in the same stretch. They are the pages' own work (drawing the
  map, the lists), which this part doesn't change.

<details><summary>Every pack and page (baseline → step1 → step2)</summary>

| pack | page | phase | TTU s (baseline → step1 → step2) | FCP s | KiB | requests (static+api) | long tasks ms |
|---|---|---|---|---|---|---|---|
| instrument | car | cold | 17.9 → 7.3 → 7.0 | 3.9 → 1.7 → 1.7 | 2184 → 838 → 841 | 57+17 → 57+17 → 57+16 | 1851 → 1916 → 2365 |
| instrument | car | warm | 14.0 → 3.1 → 3.4 | 1.5 → 0.4 → 0.5 | 1231 → 149 → 130 | 57+17 → 57+17 → 57+16 | 1811 → 1473 → 2016 |
| instrument | drives | cold | 7.4 → 4.4 → 4.4 | 3.9 → 1.8 → 1.7 | 961 → 442 → 436 | 46+12 → 46+12 → 45+12 | 1210 → 1328 → 1459 |
| instrument | drives | warm | 3.5 → 2.0 → 1.9 | 1.5 → 0.4 → 0.4 | 87 → 10 → 9 | 46+12 → 46+12 → 45+12 | 945 → 758 → 792 |
| instrument | charges | cold | 18.6 → 8.0 → 8.1 | 3.9 → 1.6 → 1.7 | 2123 → 823 → 825 | 50+21 → 50+21 → 50+20 | 2719 → 2531 → 2670 |
| instrument | charges | warm | 16.1 → 4.1 → 4.0 | 2.4 → 0.4 → 0.4 | 1634 → 154 → 131 | 50+21 → 50+21 → 50+20 | 2190 → 2066 → 2252 |
| instrument | battery | cold | 9.6 → 5.2 → 5.4 | 4.0 → 1.7 → 1.7 | 1103 → 464 → 459 | 47+22 → 47+22 → 46+22 | 1675 → 1530 → 2009 |
| instrument | battery | warm | 4.8 → 3.0 → 3.3 | 1.5 → 0.4 → 0.7 | 191 → 23 → 23 | 47+22 → 47+22 → 46+22 | 1385 → 1260 → 1608 |
| instrument | settings | cold | 6.2 → 3.4 → 3.4 | 3.9 → 1.7 → 1.7 | 869 → 418 → 411 | 44+14 → 44+14 → 42+14 | 523 → 475 → 554 |
| instrument | settings | warm | 2.7 → 1.1 → 1.2 | 1.4 → 0.4 → 0.5 | 62 → 9 → 9 | 44+14 → 44+14 → 42+14 | 274 → 183 → 602 |
| logbook | car | cold | 16.6 → 6.3 → 6.6 | 2.5 → 0.8 → 1.0 | 2004 → 762 → 710 | 45+22 → 47+22 → 45+21 | 2622 → 2955 → 3367 |
| logbook | car | warm | 15.6 → 4.3 → 4.4 | 2.0 → 0.4 → 0.4 | 1843 → 456 → 132 | 45+22 → 47+22 → 45+21 | 2137 → 2145 → 2963 |
| logbook | drives | cold | 6.6 → 4.0 → 4.0 | 2.5 → 0.9 → 1.0 | 724 → 361 → 308 | 37+13 → 39+13 → 37+13 | 730 → 640 → 845 |
| logbook | drives | warm | 3.4 → 2.0 → 1.9 | 0.4 → 0.3 → 0.3 | 83 → 67 → 13 | 37+13 → 39+13 → 37+13 | 475 → 496 → 477 |
| logbook | charges | cold | 17.4 → 7.3 → 7.8 | 2.5 → 0.9 → 1.0 | 1925 → 737 → 685 | 42+21 → 44+21 → 42+20 | 2931 → 2667 → 3865 |
| logbook | charges | warm | 16.9 → 5.2 → 4.1 | 2.0 → 0.4 → 0.5 | 1764 → 433 → 129 | 42+21 → 44+21 → 42+20 | 2625 → 2131 → 2355 |
| logbook | battery | cold | 10.1 → 7.5 → 7.9 | 2.5 → 0.9 → 1.0 | 940 → 409 → 356 | 41+27 → 43+27 → 41+26 | 4376 → 4577 → 5322 |
| logbook | battery | warm | 8.8 → 5.8 → 5.0 | 1.9 → 0.5 → 0.3 | 768 → 104 → 26 | 41+27 → 43+27 → 41+26 | 3829 → 4283 → 3913 |
| logbook | settings | cold | 5.5 → 3.3 → 3.2 | 2.6 → 0.9 → 1.0 | 637 → 341 → 288 | 34+13 → 36+13 → 34+13 | 560 → 493 → 484 |
| logbook | settings | warm | 2.7 → 1.5 → 1.2 | 0.4 → 0.3 → 0.3 | 43 → 61 → 7 | 34+13 → 36+13 → 34+13 | 219 → 297 → 234 |
| horizon | car | cold | 17.8 → 7.2 → 6.3 | 4.0 → 1.7 → 1.6 | 2028 → 682 → 659 | 60+17 → 63+17 → 60+16 | 2644 → 2188 → 2956 |
| horizon | car | warm | 14.1 → 3.5 → 4.1 | 1.6 → 0.5 → 0.6 | 1184 → 156 → 129 | 60+17 → 63+17 → 60+16 | 2388 → 1857 → 2586 |
| horizon | drives | cold | 6.5 → 4.3 → 4.2 | 3.9 → 1.7 → 1.6 | 804 → 285 → 253 | 49+12 → 52+12 → 48+12 | 1476 → 1667 → 1712 |
| horizon | drives | warm | 3.8 → 2.3 → 2.0 | 1.6 → 0.5 → 0.5 | 90 → 36 → 10 | 49+12 → 52+12 → 48+12 | 1299 → 1006 → 1024 |
| horizon | charges | cold | 18.2 → 8.0 → 8.2 | 4.0 → 1.7 → 1.7 | 1966 → 667 → 643 | 53+21 → 56+21 → 53+20 | 3445 → 3245 → 3669 |
| horizon | charges | warm | 17.6 → 4.3 → 4.2 | 3.6 → 0.5 → 0.5 | 1875 → 180 → 131 | 53+21 → 56+21 → 53+20 | 2728 → 2294 → 2560 |
| horizon | battery | cold | 8.5 → 5.0 → 5.5 | 4.0 → 1.8 → 1.6 | 946 → 308 → 277 | 50+22 → 53+22 → 49+22 | 2115 → 2030 → 2397 |
| horizon | battery | warm | 5.3 → 4.1 → 3.1 | 1.8 → 0.8 → 0.7 | 194 → 49 → 23 | 50+22 → 53+22 → 49+22 | 1608 → 2132 → 1593 |
| horizon | settings | cold | 5.8 → 3.1 → 2.9 | 4.0 → 1.7 → 1.6 | 713 → 262 → 229 | 47+14 → 50+14 → 45+14 | 918 → 712 → 536 |
| horizon | settings | warm | 2.7 → 1.3 → 1.1 | 1.5 → 0.4 → 0.4 | 65 → 36 → 9 | 47+14 → 50+14 → 45+14 | 290 → 363 → 506 |
| console | car | cold | 15.8 → 6.4 → 5.6 | 3.4 → 1.7 → 1.4 | 1771 → 689 → 603 | 49+17 → 53+17 → 49+16 | 845 → 831 → 800 |
| console | car | warm | 6.8 → 2.7 → 2.3 | 1.4 → 0.3 → 0.3 | 81 → 217 → 128 | 49+17 → 53+17 → 49+16 | 393 → 399 → 333 |
| console | drives | cold | 5.7 → 3.8 → 3.1 | 3.3 → 1.7 → 1.3 | 625 → 302 → 208 | 44+11 → 48+11 → 42+11 | 305 → 346 → 213 |
| console | drives | warm | 3.2 → 1.6 → 1.4 | 1.4 → 0.3 → 0.4 | 100 → 97 → 9 | 44+11 → 48+11 → 42+11 | 131 → 107 → 79 |
| console | charges | cold | 16.4 → 6.8 → 6.6 | 3.4 → 1.7 → 1.3 | 1820 → 704 → 619 | 52+26 → 56+26 → 52+25 | 571 → 529 → 619 |
| console | charges | warm | 7.2 → 3.1 → 2.8 | 1.4 → 0.4 → 0.3 | 86 → 219 → 130 | 52+26 → 56+26 → 52+25 | 223 → 129 → 166 |
| console | battery | cold | 6.8 → 4.0 → 3.7 | 3.4 → 1.6 → 1.4 | 749 → 329 → 237 | 43+16 → 47+16 → 42+16 | 538 → 486 → 506 |
| console | battery | warm | 4.3 → 2.0 → 2.2 | 1.4 → 0.4 → 0.4 | 173 → 106 → 18 | 43+16 → 47+16 → 42+16 | 251 → 123 → 347 |
| console | settings | cold | 4.9 → 2.8 → 2.5 | 3.4 → 1.7 → 1.3 | 559 → 294 → 199 | 41+13 → 45+13 → 39+12 | 202 → 198 → 197 |
| console | settings | warm | 2.5 → 1.1 → 0.9 | 1.4 → 0.4 → 0.3 | 50 → 95 → 6 | 41+13 → 45+12 → 39+12 | 71 → 93 → 50 |
| pebble | car | cold | 16.3 → 6.4 → 6.2 | 3.6 → 2.2 → 2.1 | 1861 → 675 → 609 | 48+18 → 52+18 → 48+17 | 765 → 785 → 948 |
| pebble | car | warm | 6.7 → 2.8 → 2.4 | 1.8 → 0.9 → 0.9 | 89 → 198 → 129 | 48+18 → 52+18 → 48+17 | 244 → 390 → 355 |
| pebble | drives | cold | 5.1 → 3.4 → 3.2 | 3.7 → 2.3 → 2.2 | 509 → 225 → 158 | 36+12 → 39+12 → 35+12 | 353 → 376 → 350 |
| pebble | drives | warm | 2.8 → 1.6 → 1.4 | 1.8 → 0.9 → 0.9 | 54 → 75 → 6 | 36+12 → 39+12 → 35+12 | 0 → 0 → 0 |
| pebble | charges | cold | 15.9 → 6.5 → 6.2 | 3.7 → 2.2 → 2.1 | 1726 → 608 → 541 | 41+18 → 44+18 → 40+17 | 666 → 602 → 633 |
| pebble | charges | warm | 6.8 → 3.3 → 2.9 | 1.9 → 1.1 → 1.1 | 65 → 197 → 127 | 41+18 → 44+18 → 40+17 | 244 → 219 → 134 |
| pebble | battery | cold | 6.0 → 4.0 → 3.7 | 3.7 → 2.3 → 2.2 | 613 → 256 → 189 | 38+17 → 41+17 → 37+17 | 741 → 683 → 522 |
| pebble | battery | warm | 3.3 → 2.1 → 1.9 | 1.8 → 1.0 → 0.9 | 95 → 84 → 14 | 38+17 → 41+17 → 37+17 | 72 → 82 → 79 |
| pebble | settings | cold | 5.0 → 3.4 → 3.1 | 3.6 → 2.3 → 2.1 | 536 → 237 → 170 | 38+13 → 41+13 → 37+13 | 142 → 325 → 199 |
| pebble | settings | warm | 2.7 → 1.3 → 1.3 | 1.8 → 0.9 → 0.8 | 46 → 76 → 6 | 38+13 → 41+13 → 37+13 | 0 → 0 → 0 |
| manager | car | cold | 18.9 → 8.0 → 7.1 | 4.1 → 1.8 → 1.8 | 2282 → 894 → 896 | 58+18 → 58+18 → 58+17 | 1406 → 2162 → 1808 |
| manager | car | warm | 7.5 → 3.4 → 2.8 | 1.4 → 0.5 → 0.4 | 103 → 131 → 131 | 58+18 → 58+18 → 58+17 | 902 → 1596 → 1338 |
| manager | drives | cold | 8.4 → 4.7 → 4.8 | 4.2 → 1.8 → 1.7 | 1046 → 494 → 488 | 47+12 → 47+12 → 46+12 | 1463 → 1545 → 1606 |
| manager | drives | warm | 3.6 → 2.1 → 2.2 | 1.4 → 0.4 → 0.6 | 88 → 10 → 9 | 47+12 → 47+12 → 46+12 | 898 → 1198 → 1031 |
| manager | charges | cold | 19.3 → 8.6 → 9.1 | 4.1 → 1.8 → 1.8 | 2208 → 875 → 878 | 51+21 → 51+21 → 51+20 | 2944 → 2970 → 3702 |
| manager | charges | warm | 17.5 → 4.4 → 4.4 | 3.6 → 0.5 → 0.4 | 1880 → 154 → 131 | 51+21 → 51+21 → 51+20 | 2436 → 2256 → 2699 |
| manager | battery | cold | 9.8 → 5.9 → 5.8 | 4.2 → 1.7 → 1.7 | 1188 → 517 → 512 | 48+22 → 48+22 → 47+22 | 1914 → 1983 → 1995 |
| manager | battery | warm | 5.2 → 3.4 → 3.5 | 1.6 → 0.6 → 0.6 | 192 → 23 → 23 | 48+22 → 48+22 → 47+22 | 1608 → 1646 → 1853 |
| manager | settings | cold | 7.0 → 3.8 → 3.7 | 4.1 → 1.8 → 1.8 | 954 → 471 → 464 | 45+14 → 45+14 → 43+14 | 591 → 678 → 675 |
| manager | settings | warm | 2.9 → 1.3 → 1.0 | 1.5 → 0.5 → 0.4 | 63 → 9 → 9 | 45+14 → 45+14 → 43+14 | 368 → 379 → 481 |

</details>

Caveats:
- **Warm loads of the map pages, baseline:** in instrument, logbook, horizon and manager, the warm car and
  charges pages fetched some `no-cache` files again in full under network emulation instead of revalidating them.
  MapLibre GL was one of them. Their warm bytes are high for that reason. In step1 a warm load asks for no file under
  `/_v/`. Its few remaining `304`s (0 to 10 per page) were files the pages still named by a root address, which
  step 2 made relative.
- **Duplicate API GETs in the baseline** (all fixed in step 2):
  - `/api/v1/me` twice on the car and charges pages of every pack;
  - logbook battery: `/api/v1/cars/c1/battery` twice;
  - console settings: `/api/v1/cars?limit=200&sort=name` twice.

### Pages in milliseconds (bundle, service worker, lazy panels, in-app cache)

**Target:** on the slowed phone, a return visit usable under 500 ms with its first paint under 200 ms; on an
unthrottled desktop, usable under 150 ms warm and under 400 ms cold; in-app navigation under 100 ms.

Measured with the same harness, extended (`measure.js`): the pages are now car, drives, drive, charges, battery,
statistics, Settings: Display and units, and Settings: Integrations (8 per pack, 48 loads per phase);
`--desktop` runs a 1440x900 window with no throttling; `--nav` clicks the pack's own link from the car page to each
other page (a hover and touchstart first) and times the click to the new page's `data-ready`. The same seeded data
folder (2 made-up cars, 30 light days) and day for every run; one run per row (allow a few hundred ms on TTU).

What changed, each its own commit:
1. **Bundled and minified** (`ui/tools/bundle`, esbuild pinned by its lock file, run by `build-binary.sh` in the
   Image workflow, about 5 s): each page an entry at `pages/<id>.js`, the shared code in `core/c-<hash>.js` chunks,
   style sheets and `boot.js` minified, `vendor/` as it was. The server serves them in place of the sources
   (`SENTRY_MATE_UI_BUNDLE` in `build.rs`); a download, an uploaded pack laid over a built-in one, the tests and the
   dev server keep the sources. Instrument's scripts: 1.68 MB of sources, 1.08 MB bundled.
2. **A service worker** (`GET /sw.js`, embedded, `no-cache`): the kept `index.html` at once and refreshed behind,
   `/_v/` files cache first, the last API answers in the worker's memory only (never on disk, never a `no-store`
   one) for a page that can take them; all of it cleared on sign-out and on any change of who is signed in or which
   pack they see.
3. **Below the fold later** (`ui/shared/lazy.js`): charts (and the maps of the car and charges pages) built when
   they come within a screen, in the room they already have; `check.js` scrolls each page through before checking.
4. **In-app pages from memory** (`ui/shared/api.js`, `ui/shared/prefetch.js`, every router): answers kept per tab
   with their `ETag` (a `304` gives the kept one), a link's page module, style sheet and first reads loaded under
   the pointer (hover, touchstart, focus), the main sections' modules on idle 2 s after the first page; a first
   read may show the kept (or the worker's) answer when the network's is not in within 100 ms, the view dimmed
   (`data-stale`) until the fresh one is in and the page built again in place.
5. **The server:** hyper's server sends no `103 Early Hints` (only its client reads them) and browsers dropped
   HTTP/2 push, so the first modules stay named with `modulepreload`; `index.html` is about 3 KB compressed with
   no inline script (a test keeps it under 8 KB).

Means over 6 packs x 8 pages (ms):

| run | phone cold TTU | cold FCP | warm TTU | warm FCP | nav | desktop cold | warm | nav |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| origin/main `4889351` | 5001 | 1593 | 2206 | 440 | 1606 | 439 | 291 | 242 |
| 1 bundled | 4462 | 1274 | 2093 | 405 | 1521 | 415 | 282 | 233 |
| 2 + service worker (on `cf81f68`) | 3125 | 1227 | 1123 | 229 | 844 | 479 | 372 | 264 |
| 3 + below the fold later | 3201 | 1242 | 1182 | 271 | 786 | 492 | 386 | 260 |
| 4 + in-app cache and prefetch | 3186 | 1328 | 1214 | 298 | 503 | 647 | 513 | 140 |
| 4b + fresh answer first within 100 ms, `/me` once | 3204 | 1315 | 1078 | 289 | 507 | 652 | 495 | 145 |
| 4c + idle warming 2 s after the first page | **2842** | 1286 | **783** | 252 | **437** | **415** | **293** | **140** |
| all of it, rebased on origin/main `46e9d0f` | 3191 | 1351 | 1057 | 352 | 573 | 447 | 310 | 158 |
| 6 + one whole-pixel snap per page drawn | 2857 | 1296 | 806 | 265 | 451 | 403 | 288 | 146 |
| 7 + the first page warmed while the session is checked | 2877 | 1292 | **743** | 261 | 452 | **395** | **265** | **136** |

- From the start to the end: phone cold 5.0 → 2.8 s, warm 2.2 → 0.78 s (first paint 0.44 → 0.25 s), in-app
  navigation 1.6 → 0.44 s; desktop cold 439 → 415 ms, warm 291 → 293 ms, navigation 242 → 140 ms. Warm loads now
  ask the network for no pack file and no `index.html` (0 KiB of files on the phone).
- Step 2's run is on a newer origin/main (`cf81f68`, with other sessions' page and map changes): part of its cold
  change is theirs. The last row is the same changes on a still newer origin/main (`46e9d0f`: 84 more commits of
  other sessions, among them the build check on every answer, windowed long lists and tiered prices); warm loads
  there are slower again (783 → 1057 ms on the phone), which was not looked into yet.
- Step 3 made little difference here (the dev server showed the long tasks of a cold car or charges page about
  halved; on the real server's pages the measured TTU did not move beyond noise). Long tasks per cold load overall:
  1142 → 638 ms.
- Tried and dropped, each measured: a static route of the service worker for `/_v/` files (warm loads fetched
  137 KiB again: a route's cache miss skips the worker's keeping), and leaving `/_v/` files to the browser's cache
  while online (warm first paint 1.0 s and 270 KiB: with a worker in place Chrome did not serve them from its cache).
- Step 6: the routers held the whole-pixel snap (`core/snap.js`) while a page was built, but let it go when the
  page's `mount()` returned, before its data was in; every part drawn after, and every resize and font load (which
  did not look at the hold), ran a snap of the whole page: 5 or 6 per load, 30 to 150 ms each on the slowed phone.
  Now one, at `ready()`; maps and charts are never walked into. Step 7: the first page's module, car and first
  reads start with the router (when a note in this browser says it was signed in), not after the session check.
- A static route for `/_v/` files was tried once more, with the page telling the worker every file it loaded:
  slower again (phone warm 1000 ms, cold 3935 ms), dropped.
- **Not met yet:** phone warm 743 ms (target 500) and first paint 261 ms (200); desktop warm 265 ms (150);
  navigation 136 ms on the desktop (100) and 452 ms on the phone. Desktop cold (395 ms) is within its 400. What is left is
  mostly the pages' own drawing (long tasks 408 ms per warm phone load) and the API round trips a warm load still
  waits for (TTU counts the last answer): the next steps would be drawing less on the first frame (`core/snap.js`'s
  whole-document passes, long lists), and not waiting on answers that are only below the fold.

#### Instrument alone: reads sent twice

Since the other packs were archived the runs are Instrument's 8 pages only (8 loads per phase, 7 navigations), on
the same data folder; the baseline is origin/main `768cec29`, which carries other sessions' work since the last row
above (the off-screen first draw, the bug hunt's fixes), so its numbers are not those of the table above.

The harness counts a GET of the same address twice in one load as a duplicate: there were 4 to 10 per cold load
(`/cars/c1` on every page, ten on Battery) and up to 4 per warm load. Each costs a round trip (150 ms) and its bytes
on the phone. Four causes, each its own commit:
1. **The service worker** answered a page's stale-ok read (the second read a first page sends when the network's
   answer is not in within 100 ms) from the network when it had nothing kept: it joins the read of the same address
   under way now (one sent without a tag).
2. **No worker at all** (a first visit) still got that second read: the router asks for it only when a worker
   controls the page.
3. **A page built again** because a fresh answer differed from the worker's read everything once more: the fresh
   answers are warm now (taken at once, like a prefetched one).
4. **Settings: Integrations**' invoices block read each input's overview again right after its section had
   (`follow()` takes `initial`).

| run | phone cold TTU | cold FCP | warm TTU | warm FCP | nav | desktop cold | warm | nav |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| origin/main `768cec29` | 3992 | 1704 | 1037 | 353 | 802 | 607 | 396 | 180 |
| 1 the worker joins the read under way | 4035 | 1650 | 898 | 343 | 678 | 533 | 350 | 177 |
| 2, 4 + no second read without a worker, Integrations once | 3926 | 1653 | 986 | 316 | 703 | 540 | 371 | 175 |
| 3 + a page built again takes the fresh answers | **3774** | 1608 | **937** | 325 | **668** | 579 | **349** | 177 |

- Duplicates per run: cold loads none left (from 4 to 10 each); warm loads 3 to 4 left on Car, Battery and
  Integrations (reads made after the page is drawn, looked at next).
- Long tasks per cold phone load 970 → 741 ms (fewer answers to parse and draw twice).

#### The phone's network for the service worker too: a corrected baseline

The harness slowed the page's network with Chrome's `Network.emulateNetworkConditions`, which does not reach the
service worker's own requests: a warm or in-app read the worker passed to the server cost about 6 ms instead of a
round trip (150 ms) and its bytes at 1.44 Mbit/s. **Every phone warm and nav figure above, and the cold ones, were
measured without the service worker slowed**, so they are too low. The harness now attaches to each service worker as
it starts (`Target.setAutoAttach`, through a debugging port of its own) and sets the same conditions there; the
results say `service_worker_throttled`, and `--no-sw-throttle` gives the old way. It also no longer counts a read the
worker answers from its memory (`X-Sentry-Mate-Stale`) as a duplicate request: those are `memory_api_gets`.

With it, the same pages (Instrument's 8; phone means of 3 runs, desktop one run):

| run | phone cold TTU | cold view ready | cold FCP | warm TTU | warm FCP | nav | desktop cold | warm | nav |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| origin/main `ea7ad752`, worker not slowed (as before) | 3789 | – | 1607 | 905 | 310 | 597 | 571 | 359 | 172 |
| origin/main `ea7ad752`, worker slowed | 8780 | 4618 | 1613 | 2108 | 327 | 1107 | 552 | 341 | 176 |
| + one snap, the session read with set-up | 8669 | 4489 | 1619 | 2122 | 334 | 1041 | 523 | 342 | 162 |

- With the worker slowed a phone page waits for its reads again: warm 0.9 → 2.1 s, nav 0.6 → 1.1 s. The desktop is
  not throttled, so its numbers stand.
- A cold phone TTU (8.8 s) is about 4 s after the view is ready: the other main sections' modules load on idle after
  the first page (about 250 ms each, one after another) and TTU counts the last response. The view itself is ready
  at about 4.6 s.
- Two changes, each its own commit, measured on it: the loading skeleton's copy laid over the page while it is built
  (`data-snap-over`) going away no longer runs a second whole-page snap (long tasks per warm phone load 615 → 532
  ms); and the session check asks for the account and its preferences with `/setup`, not after it. Neither moves the
  phone TTU beyond noise: what is left is the reads a page waits for, next.


#### The request chains, and the files a first visit left out of the service worker

Measured with the worker slowed too (above), on origin/main `d3b8371a` against the same with this step on it: the
phone means of 3 runs, the desktop one run.

The chain of a warm car page (`PERF_TRACE`-style timing of each request, the page's and the worker's own) was not
the API at all: the worker fetched `pages/car.js` (318 → 966 ms), then that module's 10 parts (to 1466 ms) and the
display fonts (to 1.7 s) **from the network**, about 300 KB at 1.44 Mbit/s, and the page's reads (about 340 ms each)
could only start after. On a first visit the page loads those files before the worker answers it, and the worker
kept only the files `index.html` names, so every second visit fetched them again. Each its own commit:
1. **The frame's first reads and Settings' own go out with the session check**: a browser signed in last time asks
   for about, notices (the first page waits for the notices bar) and the fleet count at once, not after `/setup`, me
   and preferences; Settings: Display warms its reads like the car pages do (not the map settings: a page with a map
   takes a warmed answer as fresh, and they change from that page; `map-tiles.test.js` caught it).
2. **A page takes the period its warm-up read with**: the router's warm-up (the first page, a link under the pointer)
   and the mount after it each resolved the period with their own "now", so every read of a period ending now went
   out twice (statistics, series, activity and charges on the car page; the harness did not count them as
   duplicates, their addresses differ by 40 ms).
3. **The worker keeps the files a first visit loaded before it answered**: the page tells it the versioned files it
   loaded, and each one that finishes loading past it later (`PerformanceObserver`), and the worker keeps this
   version's, a few at a time and none twice.
4. **The worker is registered once the first page is ready** (at most 10 s), not at the load event: its first
   fetches had taken the first page's bandwidth (with 1–3 alone, on `ea7ad752`, cold view ready went 4.6 → 6.1 s).

| run | phone cold TTU | cold view ready | cold FCP | warm TTU | warm FCP | nav | desktop cold | warm | nav |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| origin/main `d3b8371a` | 8803 | 4691 | 1708 | 1992 | 276 | 1056 | 534 | 331 | 163 |
| + 1–4 | 8726 | **4373** | 1688 | **1205** | 338 | 1216 | **399** | **309** | **158** |

- Warm phone loads 2.0 → 1.2 s (every page: car 1.9 → 1.1 s, statistics 1.65 → 0.85 s, Settings: Display 1.37 → 0.59 s, Integrations 3.0 → 1.8 s); a warm load fetches
  no file any more. Long tasks per warm phone load 548 → 507 ms. Warm FCP is within noise (one run 400 ms).
- **Nav is slower on one page**: the drive page needs the map library (maplibre, 365 KB with its worker) and is
  ready only once the map is. On main it is fast (about 0.95 s) only when the idle preloads of the main sections
  (2 s after the first page) loaded it before the harness clicked, slow (2.5 s) otherwise (2 of 6 main runs). With
  the warm load a second shorter the harness clicks before that every time: 2.5 s in every run. Without the drive
  page nav is 1070 → 1001 ms.
- The worker's fetches of the files it keeps were not answered by the browser's cache in the harness (its fetches
  showed no disk cache hit, though the page's own second load came all from it): on a first visit those files come
  down twice. Not looked into further.
- The final run is of the commits before the map settings were left out of Settings' warm-up (a read less there).
- **Not met yet:** phone warm 1.2 s (target 500 ms) and FCP 338 ms (200); in-app navigation 1.2 s on the phone and
  158 ms on the desktop (100); desktop warm 309 ms (150). Desktop cold (399 ms) is within its 400.

##### 5. The drive page is ready before its map library arrives

The drive page was ready only once MapLibre (over a megabyte with its worker) had loaded: after step 1–4, nav to a
drive took 2.5 s on the phone in every run. A map made with `onShell` (core/map.js) now lays out its foot first, the
credit and the Map / Satellite switch, which are the page's own elements, where MapLibre will put them (its 71 KB style
sheet first). The overlays above them take their room from it at once, and the page is ready then. The library draws
the map into its reserved place after; the zoom buttons come in then at the top right, where nothing moves for them.
The drive page uses it; the car and trip pages still wait for the map. The optional preload of MapLibre on idle is not
done: a page that is ready no longer needs it, and on the phone's network it would compete with the next page.

Same harness, same machine; step 1–4 (`bc2e7ba12`) against this step, phone mean of 3 runs taken alternately,
desktop 1 run, in ms:

| | phone nav | phone nav to a drive | phone cold TTU | phone warm TTU | desktop nav | desktop nav to a drive |
|---|---:|---:|---:|---:|---:|---:|
| step 1–4 | 1185 | 2477 | 8659 | 1108 | 141 | 98 |
| + 5 | **957** | **954** | 8455 | 1328 (1115 without one 6.2 s battery load) | 147 | 107 |

- Nav to a drive is back to where main was (about 0.97 s), every run, without needing the idle preloads.
- Phone nav 1.19 → 0.96 s overall. The desktop numbers are within the noise of one run (desktop cold 383 → 440).
- One warm battery load took 6.2 s in the third run (the other two: 1.5 s); its pages are not touched by this step.
- Checks: `jumps.test.js` (Instrument) clean 3 times in a row, `check.js --pixel` and `--stable` on the drive page
  pass, and the full checks before the hand-off.

#### Return visits, page changes and the first load after an update (2026-12-21)

Measured in one cloud run beside the build before it (time to usable, ms, the mean of all pages): phone warm 1442 → 1149
(without Battery, whose loads vary by seconds: about 1217 → 1113), desktop warm 358 → 323, desktop nav 129 → 113, phone
cold 8895 → 8810, phone nav 829 → 828. The harness does not see 1, 4 and 6 (below).

1. **After an update, files that did not change are not sent again.** One changed line gives every file a new address, so
   the first load fetched all of them (fonts 282 KB, MapLibre 365 KB, every chunk). The worker now asks for a file it
   holds of the older version with that copy's tag, and a `304` puts it under the new address. The older version goes
   once a page of the new one has drawn. A tab open across the update has the new files fetched 5 s later. Browsers
   without the worker gain nothing.
2. **The session's reads leave from `boot.js`** (`/setup`, `/me`, preferences, notices, the car, the map settings), before
   the modules are loaded and run; `api.js` takes each once. Only in a browser that was signed in at its last page.
3. **The 100 ms given to a fresh answer count once per page**, not once per step of its chain of reads.
4. **A page is not built twice for a period that merely ends a few seconds later** (up to a minute), nor for a car
   record that differs only in its `now`.
5. **After a reload the worker's kept answers match a period that ends now** (statistics, series, activity, lists), as the
   tab's own already did.
6. **Statistics, Charges and Drives send their first reads side by side** on Back, Forward and another period too, and
   with several cars; Statistics asks for its rows, mileage and longest drives at once.

`measure.js` shows 2, 3 and 5 in the warm rows (view ready, and the start of the first `/api/` request in a trace), and
no more: its `nav` rows hover a link first and open each page once. For 1 it needs a load on one build and the next on
another in the same profile, for 3, 4 and 6 a second visit to each page, Back and a change of period.

#### Round 2: the first visit, and what the figures count (2026-12-21)

Measured in one run on GitHub against the build before both rounds (means over 11 pages in ms, 10 for `nav`; warm loads
with the pause below). Three faults the page tests found were mended after the run and are not in it: they change what
is drawn, not what is loaded.

| | before | round 1 | round 2 |
|---|---|---|---|
| slow phone, first visit, view ready | 3876 | 3798 | 3280 (-15%) |
| slow phone, again, ready to use | 1097 | 972 | 929 (-15%) |
| slow phone, to another page, ready to use | 756 | 752 | 643 (-15%) |
| computer, first visit, ready to use | 392 | 378 | 360 |
| computer, again | 222 | 220 | 220 |
| computer, to another page | 90 | 81 | 78 |

The gains written with each change below are the estimates made from the code before that.

**What the figures said.** A cold `ttu_ms` of 8.5 to 10.5 s is not the wait for the page: it counts everything loaded
after it (the main sections' modules, from 2 s after ready). The view itself was ready at about 4.4 s. A warm load that
starts before the cold one has settled gets that work instead: that is most of Battery's 5.7 s. `ttu_ms` stays as it
was; `measure.js` now also gives `page_ms` (view ready, and everything asked for before it is in) beside
`view_ready_ms`, and how many files came after. Compare rounds on `view_ready_ms`, which older runs have too. With
`--warm-pause 6000` a warm load starts once the cold one has settled, as for a person who comes back; with `--signed-in`
a cold load is a returning browser's with an empty cache. A warm row with the pause is not comparable with one without:
measure the old build again beside the new one.

1. **A page's module and style sheet are asked for side by side, and beside its car.** They came one after another: the
   session, the car, the module, the sheet. On the first page they now leave as soon as the router starts, also in a
   browser with no note that it was signed in (files only, no read: a signed-out one may fetch up to about 35 KB it does
   not need yet), and before the four fonts loaded from script. 0.3 to 0.5 s of a first visit, about 0.15 s with the note,
   0.15 to 0.3 s on Back, Forward or another page nothing had warmed. The sheet stays off until the page is mounted. One that failed is asked for
   again when the page is mounted, so a page opened while the server was away is not left without its style. The
   check for a new build comes first as before, and once more when the car's answer is the first to name one.
2. **The main sections' style sheets load on idle with their modules** (about 20 KB in all): one request less in front of
   the first visit to each.
3. **Battery's history is asked for beside the chart library, not after it**, where nothing had loaded it yet: 0.15 to
   0.25 s of a first visit. Nothing changes once the library is in.
4. **Charges loads the chart library with its first reads**: 0.15 to 0.3 s of a first visit, nothing on a warm load.
5. **Settings: Integrations has one step less**: the Stream Deck link is read with the first reads, the Overview takes the
   connections just read, and an admin who sees every car no longer waits for the events table, which is on MQTT
   publishing's own page. 0.15 to 0.2 s, cold, warm and nav.

Left alone:
- **The table code in the core files** (`router.js` needs only `forgetSorts` of it): out of them, first paint gains about
  50 ms, but a page with a table whose other parts are all in the core would fetch it after its own module, a round trip
  more.
- **Naming the page's files in the server's first answer** (`Link: rel=modulepreload`): 0.2 to 0.4 s more, but the files
  would share the line with `app.css`, which holds the first paint. Worth trying once 1 is measured.
- **The worker's second download of the files on a first visit.** Chromium keeps no file of a server whose certificate it
  does not trust in its disk cache, which would explain it; to be confirmed.
- **The four fonts loaded from script** (155 KB): later or in parts, text would re-flow once drawn.

#### Round 3: fewer steps before a page is ready (2026-12-21)

Measured on one machine, one build after the other, means of eleven pages in ms (round 2 | round 3), with
`--warm-pause 6000` and without `--signed-in`:

| | round 2 | round 3 |
|---|---|---|
| Slow phone, first visit, view ready | 3309 | 3069 |
| Slow phone, first visit, first paint | 1767 | 1708 |
| Slow phone, return visit, view ready | 720 | 736 |
| Slow phone, to another page, ready to use | 661 | 478 |
| Computer, first visit, view ready | 326 | 306 |
| Computer, return visit, view ready | 196 | 179 |

To another page gains most: a drive 753 to 450, Thermal 731 to 396, Integrations 1529 to 472. **A slow phone's return visit
is no faster** (2 % slower, within what two runs differ by), so 6 did not show. Long tasks of a first visit went up from
351 to 386 ms and `ttu_ms` from 8893 to 9476, from the pages now loaded on idle (5). The gains named below are the
estimates from before, from file sizes and the harness's line (180 KB/s, 150 ms a request); they overlap, so they do not
add up.

1. **The first page's modules are preloaded at last.** The server wrote the `modulepreload` links between
   `<script type="module" src>` and its end tag, where they are the script's text and not links, since they were first
   added: the browser learned of the core's chunks only from `core/app.js`. They stand after the script now. One round
   trip less before the first paint on a line with room to spare; little on the harness's phone while the fonts fill
   that line, more once 8 is done.
2. **A page's chunks are asked for with its module.** The server names them (`<meta name="sentry-mate-page-files">`,
   about 1 KB, bundled packs only, the same for everyone), the router preloads them (`pageFiles()`). About 150 ms of a
   first visit and of a page change nothing had warmed. Not put into the HTML as links, which would let them share the
   line with what the first paint needs.
3. **The drive page takes one step instead of three.** Its series is asked for by the drive's id
   (`/cars/{car}/series?drive=`, the server knows its span) beside the drive and its route, and the map's style sheet and
   settings with them. MapLibre (365 KB and the longest task) is loaded once the page is ready and painted. 250 to 450 ms of
   a first visit, 200 to 300 ms to a drive; the map itself comes a little later than the rest of the page, in the
   place it had. The work of drawing the map is moved, not removed. A drive stored while its page reads has the series and
   the route read once more, as they may have been read just before its end was in.
4. **A readout is sized from a few times, not from every sample** (`shapeTimes()` in `shared/time.js`: one a day and part
   of the day has every shape). The drive and charge pages formatted up to 3600 times, Battery 744 dates and about 4500
   percentages, for the two or three widths they can have. 40 to 150 ms of long tasks on a slow phone.
5. **More pages load on idle** after the main sections: Thermal, Logbook, Display and units. For an admin, Integrations'
   files are fetched last and not run (it is the largest page, and most visits never open it). 200 to 300 ms to each.
   About 45 KB more once per build (150 KB for an admin), never with save-data on.
6. **A return visit does not wait 100 ms for an answer the line cannot give.** When none of the reads `boot.js` sent came in
   within 100 ms, the first page takes the kept answers at once (marked and checked as before). Up to 100 ms of a return
   visit on a slow line, nothing on a computer.
7. **Integrations' Overview does not wait for MQTT publishing's preview**, which it does not show: its parts are drawn when
   MQTT publishing's page is first opened. 150 to 250 ms, cold, warm and nav, and no work for them on the other visits; the
   first tap on MQTT publishing does it instead.
8. **The light display face loads on the three pages that draw with it** (Overview, Battery, All cars) and is fetched on idle, last, for the
   others: 41 KB, about 200 ms of a first visit to any other page. And `ui/tools/fonts/subset.py` cuts the alternates no
   page can show out of all seven fonts (282 KB, 170 after: only alternates went, and every character has the same width and outline as before; run in round 4):
   its gain is in round 4's table.
9. **A browser that lost its storage but kept its session** (Safari after some time without a visit) is told by the
   server that it has one (`Server-Timing: signed-in`, on the page of a valid session only), and sends the session's first
   reads from `boot.js` like any other. 150 to 300 ms of such a visit. The harness's cold rows are of this kind, a
   person's usual first load after an update is not: that one had the note already (`--signed-in`).

Left alone:
- **Integrations' connection pages in a file of their own** (about 70 KB less in front of its Overview): opening a
  connection would become asynchronous everywhere (a second tap, Back, old links, a server update in between). With 5
  it only counts for a visit that starts there.
- **Account data in the page, or one answer for all first reads:** the page is one file the worker keeps on disk, the same
  for everyone, and the reads go side by side already. Early Hints and server push are not there to use.
- **Kept answers on disk**, against the rule that they stay in memory.
- **The car's time zone kept in the browser**, to send a return visit's reads before the car is in: 50 to 100 ms, for one more
  thing to forget at every sign-out.
- **Battery's parked table drawn after ready, and `core/snap.js`:** nothing says yet how much of the long tasks is theirs. A
  profile first.
- **The Overview ready before its charging curves:** the page below them would move.

#### Round 4: the first page's reads leave without its module (2026-12-21)

Measured on one machine, one build after the other, twice each, means of eleven pages in ms, as in round 3:

| | round 3 | round 4 |
|---|---|---|
| Slow phone, first visit, view ready | 3016 | 2467 |
| Slow phone, first visit, first paint | 1679 | 1833 |
| Slow phone, first visit, bytes | 459 KB | 352 KB |
| Slow phone, reload, view ready | 641 | 642 |
| Slow phone, return visit, view ready | 711 | 718 |
| Slow phone, to another page, ready to use | 416 | 384 |
| Computer, first visit, view ready | 254 | 255 |
| Computer, return visit, view ready | 195 | 192 |

**A first visit on a slow phone gains 18 %**: the Overview 3722 to 2890, Battery 3817 to 2825. A visit with kept files and a
computer gain nothing that shows. **The first paint of a first visit comes 150 ms later**: more is asked for before it now
and shares the line. What it paints is the empty frame.

1. **The first reads of a page are in a file of the core** (`core/first-reads.js`), so they are sent beside the page's
   module and not after it. The page takes the same reads (`reads-ahead.test.js`: each address once).
2. **The chart library is preloaded for the pages that draw with it**, and `boot.js` asks for the first page's files as
   soon as the core's preloads are in.
3. **The fonts without the alternates no page can show**: 282 KB to 170.
4. **Less work at a page's first draw**: Battery's parked table shows 20 rows first, the pixel snap skips the cells a phone
   shows as cards, and values are sized from a few shapes (`shapeValues()`), as times are.
5. On the server, a log is written to disk once when it came in one piece, the answers made ahead use up to 16 threads,
   and Statistics comes first after a start. Not measured with this table.

#### Round 5: fewer steps on All cars, a charge and the Overview (2026-12-21)

Measured on one machine, one build after the other, twice each, means of eleven pages in ms (a slower machine than round
4's: compare within the table):

| | round 4 | round 5 |
|---|---|---|
| Slow phone, first visit, view ready | 2623 | 2583 |
| Slow phone, reload, view ready, without the Overview | 928 | 873 |
| Slow phone, return visit, view ready | 1007 | 942 |
| Slow phone, to another page, ready to use | 507 | 475 |
| Computer, first visit, view ready | 388 | 391 |
| Computer, to another page, ready to use | 92 | 93 |

**A phone gains about 6 %** on reloads, return visits and between pages; a computer nothing that shows. The Overview's reload
is left out of its row: one of the two runs before was slow (2072 to 1041 with it). All cars and a charge's page, which this
round changed most, are not among the eleven pages. The server's answers are as quick as before (warm 35.8 to 35.2 ms a
call); working through logs takes 9 % less CPU time and a full rebuild 10 % less time (see "less work per frame in a
columns log").

1. **All cars and a charge in one step**: the cars that need a look bring their names, and what followed another read goes
   out with it.
2. **The Overview's charging curves come in one read** (`charging-stats/curves`), not one for each charge.
3. **A press warms the page it goes to**, before the finger is up.
4. **Less work per frame of a log** in the reader.

# Plan: page speed with a long history

Status (2026-11-23): done. On the owner-sized made-up history every page's calls answer within the target warm and
after a restart; on a data folder never worked on before, the first calls of a few pages are slower while the
background pass (below) is still working (statistics 2.5 s, temperatures 1.5 s, once).

Pages were slow on a server with a long history (the owner's: one Model Y, about 2.7 million imported TeslaMate rows,
mostly positions, plus TeslaFi imports, SMO uploads and TeslaMate and TeslaFi as live inputs): the Battery page sat on
its loading skeleton, other pages were slow too. This is how the pages' API calls are timed on a history that size,
what they took, and what was changed.

**Target:** every page's API calls under 300 ms warm and under 2 s cold (the first call after the server started), in
a release build on 4 cores, on that history.

## Scrolling

A report from a 4K desktop (Instrument, Data health, while drives and charges were being rebuilt): the scroll bar
moved for a few seconds, then the page jumped to where it should be. The browser had no time to draw while it
scrolled: the page was busy, or every frame cost too much to paint.

### How it is measured

`node ui/tools/scroll.js` ([ui/tools/README.md](../../ui/tools/README.md#the-scroll-check-scrolljs)):
- **Server:** the dev server with `--rebuild-running --sse-interval-ms 500 --rows-every-s 1`. The rebuild never
  ends, so Data health reads itself again, every featured car gets a `rows` event every second, and live values
  come every 500 ms.
- **Browser:** Chromium through Playwright, headless, drawing in software with no GPU. That is harder on painting
  than most desktops.
- **Screen:** a 4K screen, at 100 % (3840x2160 at scale 1) and at 200 % (1920x1080 at scale 2).
- **Pages:** each pack's Data health, car, drives, charges, statistics, Settings: Server and logbook.
- **Scroll:** 30 mouse-wheel steps of 100 px down, 50 ms apart, then the same back up.
- **What is counted:** the time between animation frames (a page fails with one over 50 ms), long tasks, and a
  DevTools trace of the scroll.
- **Noise:** one run per row. A single frame of 66 to 166 ms on a page that is otherwise at 16 ms is often noise.

Runs, on the same machine the same day:
- **before:** origin/main `48ecb90`;
- **after:** the changes below.

### What was slow

- **Instrument painted the whole window on every frame.**
  - Every panel had a backdrop blur, and the top bar too.
  - The page's glow was a body background fixed to the window, which the browser paints again on each frame of a
    scroll.
  - On Data health at 3840x2160 that was 17 s of raster in a 4-second scroll.
- **Pages were busy on every update while a rebuild ran.**
  - On each change of content `core/snap.js` snapped the whole page to whole pixels (Instrument, Horizon,
    Manager, Logbook). That is 50 to 100 ms on a page of 2,000 elements, and again for each card that loaded.
  - Its ResizeObserver started yet another whole run for each grid that had just been taken off the page.
- **The logbook page (Instrument, Horizon, Manager) was rebuilt in one go on each `rows` event.**
  - Every drive of the period went into one table, about 41,000 elements, in tasks of 1.2 to 1.5 s.
- **Car pages drew the map again on every live value.**
  - The marker and the map's position were redone each time, even when the car had not moved.
  - The Logbook pack's car page laid its whole live column out again, the map's section included.
- **Horizon's sky kept moving under the page.**
  - The floor animates at 30 frames a second and the glow breathes, so the window is drawn again under a scrolling
    page.

### What changed

- **`core/snap.js` (Instrument, Horizon, Manager, Logbook):**
  - After a change of content, only the boxes that hold it are snapped again; rows added at the end of a table are
    snapped on their own.
  - The whole page is snapped again only when such a box changed size by something other than whole pixels.
  - Grids taken off the page are left alone, and a box that is shown or hidden is watched too.
- **Tables (Instrument, Horizon, Manager):**
  - Rows the page already has are drawn 200 at a time, the next 200 as the foot scrolls into view.
  - With `reuseRows` (the logbook, the gaps on Data health), a row that loads again with the same data keeps its
    element, so a reload that changed nothing touches nothing.
- **Data health:** draws its status card and its totals again only when they changed.
- **Car pages:** move the map only when the car moved, turned or changed state.
- **Logbook pack car page and Data health:** swap only the parts that changed (`replaceChanged`,
  `ui/shared/dom.js`).
- **Paint:**
  - No backdrop blur on panels or the top bar; the top bar and Horizon's panels are a little more solid instead.
  - The glow is a fixed layer of its own, painted once.
  - While the page scrolls (`data-scrolling`, a passive listener) the pulsing dot, the car marker's halo and
    Horizon's glow, haze and floor hold still.

### Results

Pages that pass (no frame over 50 ms): **40 of 84 before, 59 of 84 after.** The longest frame, and the longest
long task (`-`: none), in ms:

| Pack | Page | 3840x2160@1 before | after | 1920x1080@2 before | after |
|---|---|---|---|---|---|
| instrument | Data health | 750 (65) | 67 (-) | 183 (53) | 17 (-) |
| instrument | car | 667 (255) | 200 (177) | 383 (269) | 217 (187) |
| instrument | drives | 750 (54) | 83 (-) | 183 (-) | 33 (-) |
| instrument | charges | 900 (-) | 83 (-) | 167 (-) | 17 (-) |
| instrument | statistics | 850 (-) | 67 (-) | 150 (-) | 17 (-) |
| instrument | Settings: Server | 733 (-) | 50 (-) | 233 (-) | 17 (-) |
| instrument | logbook | 2100 (1279) | 50 (-) | 1967 (1309) | 50 (-) |
| horizon | Data health | 250 (88) | 133 (-) | 167 (66) | 50 (-) |
| horizon | logbook | 2017 (1238) | 133 (-) | 2017 (1250) | 50 (-) |
| manager | logbook | 1950 (1305) | 33 (-) | 1900 (1160) | 33 (-) |
| logbook | Data health | 117 (108) | 33 (-) | 117 (54) | 33 (-) |
| logbook | car | 233 (184) | 100 (100) | 250 (222) | 167 (86) |

Every page of every pack at 1920x1080@2 is at most 50 ms after, except these:

| Pack | Page | Longest frame (ms) | Why |
|---|---|---|---|
| horizon, instrument, logbook, manager | car | 100 to 217 | The mock car is driving, so the map moves with it, and the map's WebGL is drawn in software here. |
| console | car | 100 | Console's pages were not changed. |
| console | logbook | 100 | Console's pages were not changed. |
| manager | drives | 67 | One frame. |

Still over 50 ms at 3840x2160@1:
- **Horizon:** every page measured, 100 to 233 ms. The whole window is its sky: several layers that the software
  renderer blends again on every frame of a scroll. With no sky, the same page keeps under 50 ms.
- **Instrument:** its frames now sit at about 50 ms (three 60 Hz frames). The fixed glow layer is about one frame
  of that.
- **Logbook pack drives:** 92 long tasks, the same before and after; not looked into yet.

## The made-up history

All of it is made up (no one's car):

```bash
cargo build --release -p sentry-mate --features dev-seed
B=target/release/sentry-mate
$B --data D/data --keys D/keys init
$B --data D/data --keys D/keys dev seed --days 75 --light --start 2026-09-07 --seed 7 --odometer 60000   # SMO logs, the last 75 days
$B --data D/data --keys D/keys dev history --end 2026-11-21                            # the rest (about 15 min)
```

`dev history` (`crates/sentry-mate/src/history.rs`, in a `dev-seed` build only) gives the car `dev seed` made:

- a **TeslaMate import** of 330 days through the importer's own sink, as a backup's rows arrive: 2,693,072 positions (a
  position a second while driving, every 15 s while charging), 1,300 drives, 500 charges with 372,188 charge points,
  4,377 states, 10 software updates, two geofences;
- a **TeslaFi import** over its first 60 days (a point a minute: 23,296), with its own drives and charges, overlapping
  the TeslaMate one;
- **TeslaFi's API** (a sample a minute) and **local TeslaMate** (one every 5 s) as live inputs over the last 30 days:
  1,665,520 samples, built into the timeline by the engine as a poll's are;
- gap filling on (the server's default).

The SMO logs must read an odometer above the end of the history before them (`--odometer`; the perf tests give the exact
one, `Options::end_odometer_km`): the server looks once for imported drives that read above the car's own later ones and
moves them off the car as another car's, then makes the car's history again. The figures below are from before that was
so.

204 MB on disk.

## How it is timed

`crates/sentry-mate/src/perf.rs` lists every page's calls (as the packs make them; periods end at the history's end):
car, timeline, drives, charges, battery, efficiency, statistics, travel, software, places, health, and the series at a
day, 30 days, a year and all. Each call is timed **first start** (the first call after the server started on the data
folder for the first time: nothing worked out before), **after a restart** (what the server kept on disk stays, what it
kept in memory is gone) and **warm** (the faster of the next two). The tests:

- `cargo test --release -p sentry-mate perf_pages_stay_within_their_budget -- --ignored --nocapture`: a 4-month
  history (524,056 positions), the budget asserted in a release build; run weekly by the Full tests workflow.
- `PERF_DATA=DIR cargo test --release -p sentry-mate measure_pages -- --ignored --nocapture`: the owner's size, prints
  the table (keeps the data folder in `DIR` for the next run).
  `PERF_RESTART_WAIT_S=20` with it waits 20 s after the restart before the calls, so that they come after the background
  pass and not beside it. The map over a year is timed here only.

The numbers below were taken with a server process (`serve`) and `curl`, one call at a time, on this container's 4
cores (other builds sometimes ran at the same time: take them as about, ±20 %). "now" is the server after every change
below; the first start ran with the background pass that starts with the server.

## The times (ms)

| Call | origin/main: first start / restart / warm | now: first start / restart / warm |
|---|---:|---:|
| `cars/c1` | 6 / 7 / 6 | 8 / 6 / 6 |
| `cars/c1/now` | 511 / 463 / 386 | 8 / 279 / 6 |
| `cars/c1/activity?period=1d` | 1,260 / 1,205 / 1,189 | 9 / 6 / 4 |
| `cars/c1/series?5 fields&period=1d&max_points=600` | 1,282 / 1,317 / 1,310 | 99 / 78 / 31 |
| `cars/c1/timeline?limit=20` | 1,275 / 1,152 / 1,230 | 9 / 5 / 6 |
| `cars/c1/health` | 96 / 91 / 100 | 72 / 75 / 44 |
| `cars/c1/totals` | 484 / 411 / 440 | 11 / 43 / 5 |
| `cars/c1/statistics?period=month&limit=12` | 12,353 / 11,686 / 10,823 | 2,512 / 561 / 44 |
| `cars/c1/timeline?period=30d&limit=50` | 1,326 / 1,256 / 1,316 | 15 / 7 / 7 |
| `cars/c1/states?period=30d` | 4 / 5 / 4 | 5 / 4 / 5 |
| `cars/c1/activity?period=30d` | 1,340 / 1,215 / 1,221 | 7 / 6 / 7 |
| `cars/c1/drives?limit=50` | 2,045 / 1,896 / 1,663 | 56 / 67 / 47 |
| `cars/c1/drives?period=365d&limit=50` | 1,752 / 1,853 / 1,864 | 54 / 56 / 47 |
| `cars/c1/drive-stats?period=365d` | 1,861 / 1,933 / 1,838 | 75 / 48 / 58 |
| `cars/c1/gaps?limit=50` | 62 / 67 / 49 | 20 / 16 / 15 |
| `cars/c1/charges?limit=50` | 3,573 / 3,169 / 3,325 | 16 / 17 / 17 |
| `cars/c1/charging-stats?period=365d` | 4,394 / 3,416 / 3,491 | 14 / 11 / 11 |
| `charging-stats/places?cars=c1` | 3,586 / 3,255 / 3,354 | 14 / 10 / 11 |
| `cars/c1/charging-stats/dc-curve?period=365d` | 423 / 365 / 434 | 28 / 27 / 9 |
| `cars/c1/battery` | 760 / 458 / 457 | 141 / 47 / 36 |
| `cars/c1/battery/capacity?group=day&x=odometer&limit=500` | 521 / 396 / 436 | 114 / 74 / 70 |
| `cars/c1/battery/capacity?group=month&x=odometer&limit=500` | 520 / 448 / 481 | 60 / 66 / 58 |
| `cars/c1/battery-level?period=365d&bucket=day` | 2,718 / 2,560 / 2,449 | 785 / 32 / 31 |
| `cars/c1/projected-range?period=365d` | 3,210 / 3,061 / 2,882 | 67 / 25 / 23 |
| `cars/c1/parked?limit=12` | 1,692 / 1,469 / 1,577 | 44 / 29 / 25 |
| `cars/c1/settings` | 5 / 5 / 5 | 26 / 16 / 13 |
| `cars/c1/efficiency` | 2,482 / 2,302 / 2,064 | 40 / 33 / 37 |
| `cars/c1/efficiency?period=365d` | 2,425 / 2,344 / 2,310 | 49 / 37 / 38 |
| `cars/c1/temperatures?period=365d` | 2,823 / 2,768 / 2,803 | 1,494 / 18 / 14 |
| `cars/c1/statistics?period=month` | 12,411 / 11,836 / 11,828 | 47 / 47 / 44 |
| `cars/c1/statistics?period=year` | 12,807 / 11,551 / 11,644 | 43 / 45 / 43 |
| `cars/c1/statistics?period=all` | 12,534 / 11,218 / 11,710 | 42 / 45 / 41 |
| `cars/c1/mileage?group=month` | 429 / 468 / 396 | 6 / 6 / 6 |
| `visits?cars=c1&limit=50` | 455 / 443 / 432 | 4 / 5 / 4 |
| `visits/days?cars=c1` | 414 / 396 / 428 | 6 / 6 / 5 |
| `tracks?cars=c1&period=30d&max_points=2000` | 83,333 / 76,860 / 77,282 | 228 / 304 / 193 |
| `cars/c1/updates` | 424 / 419 / 420 | 4 / 5 / 3 |
| `cars/c1/firmware` | 3 / 3 / 3 | 5 / 3 / 4 |
| `cars/c1/firmware/history` | 428 / 414 / 417 | 4 / 4 / 3 |
| `places` | 492 / 399 / 4 | 7 / 11 / 4 |
| `places/suggestions` | 442 / 440 / 397 | 7 / 8 / 8 |
| `cars/c1/storage` | 60 / 32 / 29 | 33 / 33 / 28 |
| `cars/c1/gaps` | 54 / 60 / 63 | 16 / 16 / 15 |
| `cars/c1/series?5 fields&period=1d&max_points=1000` | 1,284 / 1,329 / 1,306 | 45 / 48 / 47 |
| `cars/c1/series?5 fields&period=30d&max_points=1000` | 2,312 / 2,126 / 2,213 | 9 / 11 / 8 |
| `cars/c1/series?5 fields&period=365d&max_points=1000` | 9,831 / 9,206 / 9,458 | 15 / 12 / 11 |
| `cars/c1/series?5 fields&period=all&max_points=1000` | 9,290 / 9,054 / 8,620 | 16 / 15 / 12 |

The budget test (`perf_pages_stay_within_their_budget`, the 4-month history, release, these 4 cores) passes: every
call within 300 ms warm and 2 s cold, and each page's calls sent at once (as the packs send them) all answered within
300 ms warm: car 26, timeline 10, drives 19, charges 7, battery 44, efficiency 10, statistics 11, travel 108,
software 2, places 2, health 18, series 27 ms.

## What was slow, and what changed

1. **Which import shows where, worked out on every request.** Where a TeslaMate and a TeslaFi import cover the same
   time, each car answer works out which one shows (`query/system.rs`, `Sites`), and that counted every position both
   imports have there: on every request of every page (0.1 s on 4 months, about 0.4 s here, and once per drive in
   `/tracks`: 77 s). The db now keeps a **version** of each car's data (live, imported, and the places and settings
   every car shares; in memory, moved on after each write, `db::Db::version`), and the engine keeps such parts while
   the versions they were made at stay (`engine/src/memo.rs`): the shown sites, the live coverage of imported
   history, the import sites' days. Choosing between two imports that tie counts their positions by time only.
2. **The same days read again and again, one at a time.** A day of the time series is a sealed, compressed file (with
   a journal of the minutes written since, for a day written by the minute: no day is ever folded, `Db::settle` is
   not called). Days are now kept opened and unpacked in memory (`db/src/plain.rs`: a quarter of the memory free for
   them, the machine's or a container's, at most 4 GB, the least recently used let go first, looked at again every 3
   s), each with its files' inode, size and change time: a day written again is a new file, so it is read again. A
   day of a snapshot alone is unpacked without the car's lock, a day with a journal under it, and every day is decoded
   outside it, so a page's calls (and the per-day work below) read one car side by side.
3. **Long periods read every sample.** A series of 30 days or more, the battery level, the projected range and the
   temperatures are summed from **parts kept per UTC day** (`query/dayparts.rs`: per hour for the series, per quarter
   hour for the others; in memory and in the key/value store, namespace `day-parts`), each stamped with its day's
   files (and the days beside it), the import sites, the flips, the gap filling switch, the order of the inputs: a day
   written again is worked out again, the others never. Days not kept are worked out a few at a time for the whole
   process (`query/workers.rs`), each once however many answers ask for it. One made while such a setting changed is
   not kept. A series' hours an earlier version kept without the order or the local TeslaMate's two days before (and
   the charges' fills beside them) are made again once by the background pass below, the newest first; a page is given
   the old ones until then (`made_again` in `query/dayparts.rs`).
4. **Lists that read every row's samples.** A live charge's import-filled values are worked out once and kept (in
   memory and in `charge-fill`; `FILL_VERSION` in `query/charges.rs` takes a new number when the rules change); the
   statistics no longer run the whole `/parked` answer; parked spells' sample reads are kept while their days stay
   the same; `/tracks` reads its drives in the same few places with one gap filling per car; health keeps its chain gaps while
   the keys' records stay the same.
5. **The battery page decoded logs and waited its turn.** The days' pack readings are worked out ahead
   (`query/pack_logs.rs`: after the start once the engine is idle, every 10 minutes, and when an answer finds a day not
   done), so `/battery`, `/battery/capacity`, `/battery-level`, `/projected-range` and `/efficiency` answer
   without a turn of the answers that decode logs; only `/signals` and `/signals/latest` still take turns
   (`ui/shared/api.js` sends at most two of those at once).
6. **A first page after a start or an import made what it read.** A background pass (`engine/src/warm.rs`) runs the
   long periods' answers for every car (most recently active first) once the logs waiting are decoded, and after an
   import for its cars, so their parts are kept before a page asks.
7. **The pages waited for their slowest call.** Battery and car in every pack (and efficiency, timeline, travel,
   charges, health where they waited on several calls) lay out at once with each block's room held, and fill each
   block when its own answers come. Requests asked twice on one load are asked once.

Left open: `Db::settle` is never called, so a live car's days keep their journals (the first read of such a day
replays it); folding them would make those reads cheaper still, at the cost of packing every finished day again.

# More performance: logs, rebuilds, start-up, the always-on parts

Status (2026-11-23): measured area by area; each section says what was measured, what changed and what was left.
All on made-up data, in a release build on this container's 4 cores (take the times as about, ±15 %).

## CAN logs: unpacking and decoding

**How it is measured.** `cargo test --release -p timeline --test decode_speed -- --ignored --nocapture`: the busiest
60 one-minute logs in a row of a made-up day at the car's real rates (a drive: 1,161,659 frames, 323 a second, 53 MB
as candump text), read one after the other on one core, the best of three runs. Three times per format: unpacked only
(xz, and for columns the columns put back into lines), unpacked and every line parsed, and read whole into samples
(`timeline::read_log`: what the engine does with a log).

| An hour of driving (60 logs) | before | now |
|---|---:|---:|
| candump (`/1`, 3.4 MB packed): unpack | 565 ms | 526 ms |
| candump: read whole into 3,566 samples | 1,173 ms (1,010 ns a frame) | 721 ms (621 ns a frame) |
| columns (`/2`, 2.1 MB packed): unpack | 354 ms | 385 ms |
| columns: read whole into 3,566 samples | 922 ms (794 ns a frame) | 600 ms (517 ns a frame) |

**What was slow, and what changed.**

1. **Every signal of every frame was decoded, bit by bit in floating point.** A sample is made of about 110 signals;
   the DBC set has about 2,800, and each frame's signals were all taken out (each bit a `powi`), put in a list and
   looked up by name. Now `SampleBuilder::feed` takes only the wanted signals out of a frame (a table per message,
   made once per DBC set: `timeline/src/signals.rs`, `Table::by_message`), most frames are dropped after one lookup,
   and a signal of up to 53 bits is taken out with integers (`dbc::raw_bits`; longer ones keep the bit-by-bit sum,
   which is what Sentry Six Manager's JavaScript gives). The interface name (`can0`) is no longer formatted and
   looked up per frame (`dbc::Decoder::message`).
2. Checked the same: `dbc`'s `the_quick_bits_are_the_summed_bits` (every signal of both sets and every start and
   length, on made-up payloads, whole and cut short) and `decode_speed.rs`'s
   `feeding_frames_gives_what_every_decoded_signal_gives` (a made-up day with trouble, both formats: the samples are
   those of every signal decoded and given by name).

**Left as it is.**

- **xz itself is now most of the time** (about 470 of 721 ms for candump, 230 of 600 ms for columns). The pure-Rust
  `lzma-rs` unpacks candump text at about 115 MB/s. `lzma-rust2` (already used by the tests to pack) was tried:
  the same on candump (442 against 467 ms), twice as fast on columns (119 against 226 ms, about 100 ms an hour of
  driving). Not changed here: the unpacker is where the upload limits are enforced (`logfmt` stops at the unpack
  limit through its own sink), and that wants its own change with its own tests.
- **Columns logs are put back into text lines and parsed again** (about 150 ms an hour of driving). A way straight
  from the columns to frames would save most of it; the line is what every reader of a log is written against.
- A log is a minute long, so memory per log is small (a columns log's body, at most 64 MB by the limit, in practice
  about 1 MB) and logs of different cars are already read at once (one car's are read one after the other: each
  changes the car's timeline).


### After that: the two things left

Both of the things left above are now done, for columns logs (what the bridge sends by default):

| An hour of driving (60 logs) | first | after the signals | now |
|---|---:|---:|---:|
| columns: unpack | 354 ms | 385 ms | 249 ms |
| columns: read whole into 3,566 samples | 922 ms (794 ns a frame) | 600 ms | 341 ms (294 ns a frame) |
| candump: read whole | 1,173 ms | 721 ms | 646 ms |

1. **A columns log's frames are made straight from its columns** (`logfmt::read_lines`), without the text line in
   between and its parsing. A frame is made that way only when its key reads as `can<n> <id>` (asked of the
   line parser itself, once per key); any other key, and every line that is not a frame, goes through the text
   as before. `decode_speed.rs`'s `lines_read_straight_from_columns_are_the_lines_parsed_from_text` reads a
   made-up day in both formats and a body of odd keys and lines both ways (at six line limits, stopped early at
   five places): the same lines, the same summary.
2. **The unpacker is `lzma-rust2`**, the one a backup is imported with (no unsafe code without its `optimization`
   feature, which is off), with the same limit on the xz window (64 MiB, xz's level 9; the bridge uses level 6).
   Twice as fast on columns bodies, the same on candump text. `logfmt/tests/unpackers.rs` reads the same logs with
   both unpackers: whole logs at four levels give the same bytes; of 4,222 damaged ones (cut short anywhere, a
   byte changed, bytes after the stream) both refuse the same ones, but for 13 where a byte was changed that the
   unpacker before never looked at (the range coder's first byte, always 0, and its last bytes): it gave the whole
   text, this one refuses the log. No packer writes such a stream, and a stored log cannot come to hold one (it is
   sealed, and was checked against its hash when it came). A log that cannot be unpacked is left out with the
   reason as its text, and that text now is this unpacker's.

### 2026-12-21: less work per frame in a columns log

Measured on a cloud machine, the build before and this one in turn, three times each (another machine than the table
above; each run within 1 % of its others):

| An hour of driving (60 logs), read whole | before | now | |
|---|---:|---:|---:|
| columns | 404 ms (348 ns a frame) | 318 ms (274 ns a frame) | -21 % |
| candump | 788 ms (678 ns a frame) | 735 ms (633 ns a frame) | -7 % |

1. **The frames nobody reads are never made** (`logfmt::read_kept_lines`): more than half of them. The caller says which
   messages it keeps, asked once for each key; of a frame left out it is told the time and the interface, which is all
   `timeline::read_log` uses. Its data is checked as before and stepped over. A key that is not `can<n> <id>`, and
   candump text, go through the text as before and are asked for then.
2. **Data that is always as long** (nearly every message's) is put together frame by frame from whole columns, not a
   checked byte at a time.
3. **Times** of up to eight bytes are read in 64-bit numbers; a longer one, or one the body ends in, goes the way it did.
4. **Messages by their 11-bit id** are in a table made once per DBC set, in front of the two maps
   (`dbc::Decoder::message`, `SampleBuilder::feed`).

A log is untrusted input, so the same results and refusals are tested: `logfmt/tests/kept.rs` against a decoder written
the plain way (whole bodies, bodies cut and changed at every byte, time steps of 1 to 12 bytes), and
`timeline/src/read.rs`'s tests compare whole `LogRead`s with every line made and then asked for (a made-up day in both
formats, an odd log, the same log damaged).

The engine's workers (logs of different cars worked on at once) were already sized from the machine: half its
cores, four at most. One car's logs are worked on one after the other by design, so more workers help a server
with several cars catching up at once and nothing else; left as it is.

## CAN logs through the engine, and a car rebuilt whole

**2026-12-21: mimalloc is on in the image.** Two cloud runs of the image's kind of build (musl, 6 made-up days, 766 logs),
seconds for the logs found at the start: musl's malloc 11.0 and 8.4, mimalloc 4.9 and 5.4; the car rebuilt whole 9.1 and
8.4, then 3.9 and 5.0. Memory after it 41 MB, then 150 to 300 MB; at most 144 MB, then about 360 MB. Thin link-time
optimisation with one codegen unit on top gave nothing clear and builds far longer: left out. Without mimalloc, the kept
value reads and drive figures of the same day took the logs found at the start from about 11.1 to 9.5 s.

**How it is measured.** `PERF_DAYS=30 cargo test --release -p sentry-mate measure_engine -- --ignored --nocapture`
(`crates/sentry-mate/src/perf_engine.rs`): 30 made-up days of SMO logs (2,341 one-minute logs, a frame a second per
message, with the bridge's usual trouble) are put in the store as uploads are; then the engine is started on them
(every log read, recorded and its window of the timeline rebuilt, one after the other as for one car), then the car
is rebuilt whole (`Engine::rebuild`, what a change of the source order does), then the engine is started again with
nothing to do. Memory is the process's highest (`VmHWM`), with one malloc arena (`MALLOC_ARENA_MAX=1`; glibc here,
the image's musl allocator differs).

| 30 days, 2,341 logs | before | now |
|---|---:|---:|
| the logs found at the start | 68.6 s (29.3 ms a log), 53.7 s of CPU | 38.7 s (16.5 ms a log), 25.4 s of CPU |
| the car rebuilt whole | 75.8 s (32.4 ms a log), 63.7 s of CPU | 46.2 s (19.7 ms a log), 34.8 s of CPU |
| started again, nothing to do | 0.02 s | 0.03 s |
| memory at most: the logs / the rebuild | 71 MB / 71 MB | 101 MB / 138 MB |

At the made-up car's 78 logs a day, a year is about 28,500 logs: a rebuild of the car took about 15 minutes and
takes about 9.

**Where a log's 29 ms went.** Reading the log itself (unpack, decode, samples) was under 1 ms of it. The rest was
the same things read again for every log:

| Per log (ms) | before | now |
|---|---:|---:|
| the log's trust record looked up | 3.9 | 1.3 |
| the day's samples read for the window (and once more to merge the log's into them) | 5.6 + part of 1.9 | about 1 |
| the day records read (the log's entry, the window's entries and cuts, the nearest logs) | about 3 | about 1 |
| the car's values now, worked out for the live event after every window | 3.9 | 2.4 |

What changed (nothing stored differently, nothing answered differently):

1. **The trust journal was read whole for every log.** The engine looks up each log's record (`Judge::record`), and
   that read the key's journal from the disk every time (up to 2,048 changes before it is folded). The journal as it
   was last read is kept while its file is the same file of the same size and time (`ingest/src/ledger.rs`,
   `journal_as_read`; a journal only grows or is replaced by the next generation's). The journals of four keys at
   most.
2. **A day record was parsed again for every question about it.** A day's record (every log of the day with its
   facts, as JSON in the sealed key/value store) was read about ten times per log. Its bytes are still read from the
   db every time, but a record whose bytes are the ones last read is not parsed again
   (`engine/src/records.rs`, `day_shared`: 24 days at most; it cannot be out of date, the bytes are compared).
3. **The day's samples were read from the db twice per log.** A day with a journal is opened, unpacked and replayed
   whole for every read. While a log or a car's logs are worked on, the days read last are kept
   (`engine/src/hot.rs`: three days and 32 MB at most), what the engine writes into them is put into the kept days
   as a read would give it back, and a window is answered from them while a key of the days' files
   (`Db::days_stamp`) is still the one taken after the last write. In a debug build (every test) each answer from
   memory is compared with the db's. Let go when the work is done: this is the extra memory in the table.
4. **The build readings of two logs were decoded again for every live event.** The car's values now include the
   recommended tyre pressures, which read the car's build from the newest day's two newest logs; with every log
   that arrived both were unpacked again. A log's own readings are now kept in memory as it was worked on
   (`query/vehicle.rs`), so only the new log is read.

**Measured, and left as it is.**

- **A rebuild's windows are long.** While the logs arrive in order, the window a log changes reaches from the last
  settled point to the log: 10 hours on average here. In a rebuild the car's newest data is still known, so each
  window reaches from there to the end of the history: 17 days on average here (408 hours), and a year's rebuild
  would do more per log than these 30 days did. What costs then is what is written over the whole window for every
  log (the charge curves: 4.6 ms a log, whole days packed again). Rebuilding the windows once per run of logs
  instead of after each log would take most of a rebuild's time away; it is not done here because the timeline it
  gives has to be shown to be the same one (the ids drives and charges keep, the costs carried to them).
- **Skipping a write of charge points that are already stored** was tried (read, compare, skip): reading the day
  to compare cost more than the write (5.7 against 2.0 ms a log). Not kept.
- **A smaller Brotli window for small bodies** (a log's minute of points is packed with a 4 MB window) was tried:
  no gain at the hot level, slower at the warm one. Not kept.
- **Syncs.** A log makes about 18 `fsync`/`fdatasync` calls (12,782 + 6,448 for 1,080 logs: the samples' journal,
  the tables' journals, each record written whole and renamed). On this container's disk a sync takes 40 µs, and
  the 13 s between the wall time and the CPU time above are mostly those. On a disk where a sync takes 5 ms (a
  spinning disk, a pool with synchronous writes) they would be 90 ms a log and all that counts. They are what keeps
  a crash from losing a log's work; fewer of them is a change to that, not a speed-up.
- **Start-up** with every log already worked on is the comparison of the store's logs with the day records: 0.03 s
  for these 30 days.

### After that: a rebuild's windows once per run of logs

The long windows above are now rebuilt once per 64 logs (`engine::Options::window_batch`), joined where they meet,
instead of after every log, where that gives the very same timeline: nothing of the timeline is stored yet at or
after the logs (a first start over a full store, a car rebuilt whole) and the car has no API input. A log that
arrives alone, logs that fill a gap before rows already there, and a car with an API input get a window per log as
before. It uses what a crash already left behind: a log's window is noted dirty before its samples are written, and
windows left dirty are rebuilt at the next start.

| 30 days, 2,341 logs | before this | now |
|---|---:|---:|
| the car rebuilt whole | 46.2 s (19.7 ms a log), 34.8 s of CPU | 25.4 s (10.9 ms a log), 17.0 s of CPU |
| the logs found at the start | 38.7 s (16.5 ms a log) | 35.3 s (15.1 ms a log) |
| memory at most: the logs / the rebuild | 101 MB / 138 MB | 100 MB / 114 MB |

A rebuild of this car now takes a third of what it took at the start of this work (75.8 s).

**Why not everywhere.** `crates/sentry-mate/src/window_batch.rs` puts the same made-up logs through two engines,
one rebuilding after every log and one per run, and compares everything stored for the car (drives, charges, state
spans, updates, charge curves, samples, the summary and newest values, the engine's record), after every step and
after a rebuild: all logs at the start; every seventh log and a stretch of two hours filled in later; the second
half before the first. A day runs with the tests; a week at runs of 7, 64 and all logs is run by hand
(`cargo test --release -p sentry-mate windows_rebuilt -- --ignored`). Without the condition above, the week with
its gaps filled later gave one drive with the same times and values and another id: a drive keeps the id of the
piece of it that was stored first, and which piece that is depends on the windows rebuilt on the way. What points
at a drive (its purpose, notes, costs) goes by that id, so there the windows stay one per log.

**Beside an API input it is not the same either, so such a car stays as it was.** Tried by hand with the second
condition taken out: the same logs beside a made-up TeslaMate import, TeslaFi's API and local TeslaMate over the
same days. Two days came out the same; five days, rebuilt whole per run of 7 and of 64 logs, each gave one drive
with the same times and values and another id (a rebuild builds rows from the API's samples ahead of the logs, and
which piece of a drive is stored first depends on the windows on the way). With both conditions out, two days gave
a drive without its start and end positions (which input's position is used is judged over the window). Rebuilding
after every log is deterministic there: two such engines agreed on everything. So a car with TeslaFi or TeslaMate
beside SMO gains nothing from this step; for it to, a drive's id would have to come from the data alone and not
from what was stored before, which is a change to what a rebuild keeps and not a speed-up. (A full rebuild is
another case: its windows go once per day of logs beside an API input too, see "A full rebuild's windows once per
day".)

**A rebuild of a period** clears the period first, so the rule above looks only at what starts between its first
log and its end: nothing, and it goes per run. The same two engines compare periods in the middle, at the start and
at the end of a history, with gaps inside and before them, and over two cars
(`a_rebuild_of_a_period_gives_the_same_timeline_*`). About the middle third of a week: 374 windows after every log
(6.7 s) against 12 per run of 64 (2.5 s).

**A period whose end cuts a drive or a charge** is not the same per run all through: the part after the end is
kept, a window that reaches it before the drive's head is decoded makes a drive or charge of it with the id of its
first sample, and the whole one rebuilt keeps its start's id only if a row with that id is stored (else the first
old row it overlaps). So the id depends on the windows rebuilt before its head, and a week's middle third that ends
18 minutes into a charge gave the charge its later part's id per run of 64. The logs before the drive carry none of
its samples, so for them the windows build the same piece either way: the rebuild notes where the earliest cut
drive or charge began (before clearing, on its mark, so a restart carries it on), goes per run of logs up to an
hour before that, rebuilds what is left, and gives each log from there a window of its own. The tests
(`a_rebuild_of_a_period_cutting_a_drive_or_charge_gives_the_same_timeline_*`) end periods one log after a drive's or
charge's start, in its middle, at its last log, 18 minutes into a charge and exactly at its start and end, cut both
edges, leave gaps inside its logs (left out, filled later, stored and left for the rebuild), before the period, put
a restart between the clearing and the tail, move the start earlier than the stored one, and use two cars; each
compares everything stored, ids included, against a window per log after every step, and asserts the windows are
fewer (before the change they were equal: 14 against 14 for a period one log into a drive). A day runs with the
tests; two days and a week at runs of 7, 64 and all logs by hand. About the middle third of a week (709 logs, ending 18 minutes into a charge, release build): 236
windows after every log (11.0 s), 25 now (2.1 s), where a period rebuilt per run of 64 without telling the cut apart
would have been 8 (1.8 s, and the charge with the later part's id).
Still a window per log, for the same reason as before, where it cannot be told the logs before are free of the
drive: logs stored and not worked on yet outside the period, a window grown over a damaged file, a mark kept by an
older version, a car with an API input, and any restart that finds rows already rebuilt at or after the logs left.
The hour is what a log's length (about a minute) and a start that moves earlier need; a rebuild that moves a cut
drive's start earlier by more than that is not proven.

## Start-up and the idle server, on the long history

**How it is measured.** The long made-up history above (211 MB: 2.7 million imported positions, 1.7 million API
samples, 5,695 SMO logs), `serve` started on it with a release build, the time until the web port answers, the
CPU time and memory (`/proc/<pid>/stat`, `status`) until it goes quiet, then over an idle stretch, and the system
calls of a minute idle (`strace -f -c`).

| | |
|---|---:|
| the web port answers | 0.20 to 0.25 s after the process starts (0.24 to 0.28 s of CPU, 58 MB) |
| a start after the history was made (nothing kept on disk yet of what the pages work out ahead) | quiet after about 20 s, 15.5 s of CPU, 968 MB of memory (1,029 MB at most) |
| the next start | quiet after about 5 s, 1.5 s of CPU, 159 MB |
| idle | 0.02 s of CPU in 30 s, 0.10 s in 120 s (under 0.1 % of a core); 7 threads |
| a minute idle, in system calls | 316 `futex`, 382 `epoll_wait`, 140 `statx` (the look for a move coming in, once a second), 129 `read` |

Nothing here needed changing: the vault opens and both ports listen in a quarter of a second whatever the history's
size (the car's tables are read when first asked for), and the loops that run all the time (the look for a move once
a second, the 1-minute sweep of logs waiting for their sidecar, the hourly ones) cost nothing that shows.

One thing to know, from the page-speed work rather than this one: the first start on a long history works out the
pages' long periods ahead and keeps the days it read in memory, up to a share of the machine's free memory (here,
on a 15 GB machine, 968 MB stayed; the limit follows the machine's free memory, `db/src/plain.rs`).

## MQTT

**How it is measured.** `cargo test --release -p mqtt measure_a_sample -- --ignored --nocapture`: a car's newest
values turned into the messages to send, as the publisher does for every `now` the engine gives it.

| | |
|---|---:|
| the first time on a connection | 95 Home Assistant discovery configs and 25 values, 55.0 kB |
| a sample with nothing new | 1.9 µs, no message |
| a sample with the charge level and the time new | 2.1 µs, 2 messages |
| a renamed car (every discovery config again) | 232 µs |

Measured again with the parking brake, battery heating, energy to finish charging, battery capacity, the two
recommended tyre pressures and the speed limit added (93 entities, so 95 configs a car, up from 88). The test car
sends none of the seven, so the values stay 25; a car that sends all of them adds 7 short values.

Nothing needed changing: values are sent only when their text changed, the discovery configs only when the car's
name or model did (or on a new connection), and a car's values waiting to be sent replace each other, so a burst of
logs sends the last ones. What costs more than the publishing is working out the car's values for each event (2.4 ms
after every log, above), which the live pages need too.

### A reconnect at 256 cars

**How it is measured.** `cargo test --release -p mqtt --test broker reconnect_of_256_cars_sends_bounded_messages --
--nocapture`: 256 cars with Home Assistant discovery on, against the in-process test broker over TLS 1.3 on one
thread (the broker, both ends' TLS and the publisher share it). The link is dropped once every car is in and
acknowledged, and each car's next state goes out on the new connection. The test asserts the count exactly, car by
car, that nothing is dropped or left waiting, and that every car is still remembered afterwards (the same values
again send nothing).

| | |
|---|---:|
| messages after a reconnect | 28,929: `online`, then 95 configs and 18 values a car |
| bytes (topics and payloads) | 14.8 MB, of which 14.6 MB is discovery configs (about 600 bytes each) |
| first connection, all 256 cars sent and acknowledged | 0.37 s (0.83 s in a debug build) |
| again after the reconnect | 0.57 s (1.29 s in a debug build) |
| handing the 256 states over | 0.2 ms: callers never wait |
| states dropped, left waiting | 0, 0 |

The test car sends 18 values (its position stays off, as by default); a car that sends everything sends up to 78
more short values, so the configs are what a reconnect costs: 98% of the bytes. That is about 15 MB to the broker per
reconnect at 256 cars, which a local broker takes in well under a second. Nothing needed changing. Keeping the
discovery configs' fingerprints across reconnects (the broker keeps them retained) or one device-based discovery
config a car would cut most of it, but only matters if reconnects are frequent; it stays a follow-up until a real
broker shows that.

One thing this shows about the link, not a cost: a new connection forgets what it sent, but nobody hands every car
over at once. Each car goes out in full with its next state, so a parked car that sends nothing new keeps what the
broker kept retained until it does. "Send to Home Assistant again" and Home Assistant's birth message are what send
every car at once.

## The pages while they stay open

**How it is measured.** `node ui/tools/perf/idle.js --pack horizon` (new): a pack's car page in Chromium on the dev
API server, live values every 2 s, left alone. Read from Chromium's own counters: how busy the main thread is
(script, layout, style), the heap after a collection, the DOM nodes and listeners; and with `ps`, the CPU time of
all of the browser's processes, so drawing counts too. The browser here draws without a graphics card (headless,
software): on a machine with one the drawing costs far less, but it is what a small always-on display does.

| The car page, 1440×900, a minute | main thread busy | of it script | all browser processes |
|---|---:|---:|---:|
| Horizon | 9.0 % | 0.7 % | 110 % of a core |
| Instrument | 5.0 % | 1.4 % | 108 % |
| Logbook | 6.7 % | 2.3 % | 8 % |
| Manager | 1.9 % | 0.4 % | 8 % |
| Console | 1.4 % | 0.2 % | 2 % |
| Pebble | 0.6 % | 0.1 % | 2 % |

**The scripts are not the cost.** Clocks, "… ago" texts and live values together are under 2.5 % of the main
thread as script in every pack.

**What costs is two endless animations under glass.** Instrument and Horizon blur what is behind their panels, bars
and map cards (`backdrop-filter`). Two small things on the car page never stop moving: the ring around the "live"
dot in the top bar, and the halo of the car's marker on the map. Each frame they draw, every blurred surface is
blurred again. Measured on Instrument by switching one thing off at a time:

| Instrument's car page | all browser processes |
|---|---:|
| as it is | 110 % of a core |
| without the marker's halo | 40 % |
| without any endless animation | 10 % |
| with the animations, without the blur | 15 % |

Manager has the same two animations and no blur in its default look: 8 %. Horizon without its CSS animations is at
30 % (its floor canvas, drawn at most 30 times a second, is the rest).

Left as it is, for the owner to decide: any fix changes what is seen. The choices are a halo and a ring that pulse
a few times after each new value and then rest, or panels on the car page that do not blur, or nothing (with a
graphics card the cost is small). Taking the blur off the map's own panel alone (the map covers it) was tried and
changed nothing: the cards over the map blur too.

### A page left open: the charts of every live refresh stayed in memory

**How it is measured.** The same tool with the dev server sending list changes too
(`--server-args "--sse-interval-ms 500 --rows-every-s 3"`): Horizon's car page left open for 30 minutes.

| Horizon's car page | at the start | before, after 30 minutes | now, after 10 minutes |
|---|---:|---:|---:|
| heap after a collection | 6.7 MB | 88.2 MB (21.6 MB after the first 5) | 8.7 MB |
| DOM nodes | 2,941 | 142,906 | 2,912 |
| listeners | 193 | 22,917 | 190 |

(Now the nodes stand at 2,912 at every look. The heap still rises slowly, about 0.3 MB in 200 s at a list change
every 3 s: a few kB per refresh, probably the entries of the page's clean-up list, let go when the page is left.)

It grew in a straight line, with every `rows` event (a drive, charge or parked spell started or ended: on a real
server, about every log while the car is awake) and not with the live values. The car page draws its period again
on such an event, charts included, into new boxes; the charts it replaced were never taken down. Each kept its
size observer, its display and theme subscriptions, uPlot's listeners on the window and, through the page's
clean-up list, its whole drawing, until the page was left. In 30 seconds with a list change every second:

| The car page, 30 s, a `rows` event a second | nodes before | nodes now | listeners before | listeners now |
|---|---:|---:|---:|---:|
| Horizon | 3,189 → 6,697 | 2,914 → 2,912 | 237 → 819 | 178 → 178 |
| Instrument | 3,288 → 6,796 | 3,940 → 3,025 | 235 → 805 | 187 → 182 |
| Manager | 3,158 → 6,666 | 2,883 → 2,881 | 234 → 816 | 175 → 175 |
| Logbook | 3,253 → 5,188 | 2,885 → 2,885 | 342 → 972 | 222 → 222 |
| Console | 1,694 → 2,969 | 1,580 → 1,580 | 189 → 609 | 140 → 140 |
| Pebble | 1,747 → 1,747 | (was fine) | 130 → 130 | |

What changed: where a part of a page is swapped for its newly drawn copy (`core/stage.js`, `offstage`), the charts
in the part that goes are taken down first; a chart that is taken down lets go of everything it held
(`core/chart.js` in Horizon, Instrument, Manager and Console); and Logbook's stacked charts, which the page already
took down before drawing them again, let go of their boxes and data then. What is drawn is the same.

**The pages that are built again whole kept every page before them.** Timeline, Charges, Statistics and Trip (in
Console: Charges and Statistics) answer a `rows` event by building the whole page again off screen and swapping it
in (`core/router.js`, `stageView`). The new page kept, for as long as it lived, the function that cleans the old
page up, and with it the old page; that one kept the page before it, and so on: a whole page of nodes more with
every event. Every page of every pack was left open with a `rows` event every second for 24 seconds to find them
(Pebble and Logbook: none), then with one every 8 seconds:

| 90 s, a `rows` event every 8 s | nodes before | nodes now | listeners before | listeners now |
|---|---:|---:|---:|---:|
| Horizon, Timeline | 2,722 → 25,547 | 2,722 → 2,723 | 50 → 171 | 50 → 50 |
| Horizon, Charges | 3,653 → 39,569 | 3,653 → 6,649 | 221 → 1,705 | 221 → 348 |

Now the clean-up of the old page is let go of once it has run, in the four packs' routers. Where the count still
rises once (Charges, Statistics, Trip: by one page) it stays there: three minutes of Horizon's Charges read 6,650
nodes at every look after the first event. Checked the same way after the change: Timeline, Charges, Statistics,
Trip and the car page of Horizon, Instrument and Manager, Charges, Statistics and the car page of Console, and
Logbook's car page.

## The image and the container's start

The image is one static binary on an empty base, so its size is the binary's and its start is the process's.

| | |
|---|---:|
| the binary (a release build here, glibc; the image's is musl) | 62.7 MB, 27.7 MB gzipped |
| of it code | 28.9 MB |
| of it built-in data | 24.3 MB: the six UI packs (11.5 MB once each; the 12.4 MB that are the same file in several packs are in the binary once), their brotli and gzip copies (6.4 MB), the DBC files |
| start: the web port answers | 0.20 to 0.25 s (above) |

Left as it is. The same file in several packs was thought to be in the binary several times (233 of the packs' 694
files are copies: MapLibre, uPlot, the fonts, `ui/shared`); a build that names each file's bytes once came out the
same size, the compiler already keeps one copy. The code is the larger half; link-time optimisation would shrink
it and was taken out on purpose (`Cargo.toml`: 9 minutes per architecture in the image build).
## The Logbook: a long list in a box

The owner's Logbook (`/cars/c1/logbook`, This year) held 2,035 drives and stuttered on a 4K screen: every row of the
period came in one answer and every row was drawn at once. Now the table sits in a box ten rows high whose header
stays while the rows scroll; only the rows in view and a few on either side are in the page (`ui/shared/vlist.js`),
and they load from the API 50 at a time as the box comes to them (by the `next` cursor of the chunk before, else by
`offset`; Jump to date asks with `at_ms`). The purpose filter, the search, the order and the period go to the server;
the totals, the counts per purpose, the continuity check and the rows per rule of the whole period come with every
page; the CSV is the server's, every row (written as it is sent). The server works a period's rows out once (addresses,
places, purposes, the continuity check) and keeps them while the car's data, places, settings, the shown sides of
overlaps, purposes and rules stay the same (`docs/ui-api.md`, `/logbook`). Drives and Charges were checked the same
way and left as they are: they already draw 25 to 50 rows a page (20 to 56 rows in the page with 3,000 drives).

### How it is measured

`ui/tools/perf/measure.js --device laptop --scroll --pages logbook,drives,charges` on the dev server
(`serve.py --drives 3000 --freeze-clock`: car c1 with 3,104 made-up drives, 2,222 of them this year):
- **Laptop:** 1440x900 at 1x, CPU 2x slower, no network throttling (a server on the home network).
- **rows ms:** from navigation start until the first list row was painted; **list ms:** the same from the start of the
  page's first `/logbook` request (the part this change is about: a page's own start-up comes before it).
- **dom rows / nodes:** list rows and elements in the document after the load.
- **fps:** the list (its box, else the page) scrolled 60 px a frame for 180 frames.
- **Before:** origin/main `5424832` (the pages and the dev server's full answer), with only `--drives` added to its dev
  server. **After:** this change. One run each, cold (a new profile) and warm; allow some noise.

### Results (This year, 2,222 drives)

| pack | dom rows before → after | nodes before → after | list ms cold before → after | list ms warm before → after | rows ms cold before → after | fps before → after |
|---|---:|---:|---:|---:|---:|---:|
| Instrument | 2,222 → 16 | 112,150 → 1,493 | 6,452 → 305 | 6,631 → 130 | 6,724 → 982 | 2 → 59 |
| Horizon | 2,222 → 17 | 112,064 → 1,457 | 5,439 → 348 | 6,946 → 146 | 6,415 → 1,184 | 35 → 30 |
| Simple | 2,222 → 17 | 112,040 → 1,433 | 5,207 → 328 | 4,682 → 119 | 6,686 → 1,035 | 12 → 58 |
| Logbook | 102 → 18 | 5,088 → 1,416 | 747 → 419 | 509 → 206 | 1,282 → 1,167 | 60 → 48 |
| Console | 200 → 18 | 8,883 → 1,018 | 372 → 215 | 433 → 83 | 983 → 815 | 60 → 60 |
| Pebble | 60 → 16 | 2,333 → 804 | 255 → 331 | 112 → 69 | 800 → 903 | 60 → 60 |

- The answer of the first rows: 1.14 MB (every row) → 27 KB (50 rows and the period's figures). On the dev server a page
  of a period it keeps answers in about 3 ms; the first one of a period, about 20 ms (200 ms while c1 is driving: the
  dev server works a car's year out again every 5 s while a drive goes on, so a cold load there pays it).
- First rows under 300 ms from the list's request: every pack warm (69 to 206 ms); cold, Console only, the others 305 to
  419 ms, of which about 200 ms is that dev server's working out of the year. Logbook, Console and Pebble drew a part
  of the rows before (102, 200, 60, with Show more), so their cold times move little; the three that drew all 2,222
  went from 5 to 7 s to about 0.3 s.
- Scrolling: Instrument and Simple went from 2 and 12 fps to 58 to 59. Two things made it slow: every row drawn, and
  the pack's whole-pixel snap (`core/snap.js`), which ran over the whole page on every row added; rows moving in and
  out of a window now snap once the scrolling rests (150 ms). Horizon stays at 30 fps: under 8 ms a frame goes to
  script, style and layout, and the rest is drawing its glass panel over the moving background, which it already caps at
  30 frames a second. The Logbook pack scrolls at 48 to 55 fps: about 7 ms a frame goes to style, as its ledger rule for
  every fifth row's line is matched again when a row comes in.
- The pixel checks (`check.js --pixel`) pass on Logbook, Drives and Charges in all six packs at 1440x900, 3840x2160 and
  390x844@3 with `--drives 3000`.

## CAN log checks on a backlog, and "every ounce of hardware"

What the owner saw: the CAN Bridge app said "Verified by Sentry Mate: 7,215 logs, 13,441 waiting for its check"
for hours while a full rebuild ran and a backlog was being sent again (about 23,000 uploads that day).

### How it is measured

`JUDGE_LOGS=20000 cargo test --release -p ingest --test judge_speed measure_backlog -- --ignored --nocapture`
(`crates/ingest/tests/judge_speed.rs`; 600 logs of it run with the tests): one made-up car key, 20,000 signed logs of
16 KB in one chain, sent again out of order through the upload API, 16 at a time as the app does (the log, then its
sidecar); the newest first, so the live chain after it can verify. Beside it, as on the server:

- **the live chain:** a new log every 2 s after the backlog's newest, timed from its upload to `verified`;
- **the app's status calls:** every 0.7 s (within the token's 1,200 calls in 10 minutes), up to 2,000 names: the
  live logs not answered yet, then the backlog's, oldest first;
- **the engine:** a `Judge` of its own over the same store (as `serve` has: the uploads' and the engine's), its
  decode queue looking every judged log's record up, and a full rebuild reading the car's whole book, then every
  log's record in turn, again and again.

4 cores (Xeon 2.1 GHz), a disk where a sync takes about 40 µs. Times are wall time from the first upload.

| 20,000 logs, 4 cores | before | now |
|---|---:|---:|
| every log of the backlog answered `verified` | 849 s (24 logs/s) | 84.5 to 94.7 s (211 to 237 logs/s) |
| a live log's upload (log, then sidecar: judged when the sidecar is in) | | 78 ms median, 190 ms at most |
| a live log, from its upload to `verified` in a status call (calls 0.7 s apart) | 979 ms median, 2.4 s at most | 359 to 431 ms median, 0.8 s at most |
| a status call of up to 2,000 names | 438 ms median, 1.2 s at most | 34 ms median, 95 ms at most |
| the engine's record lookups beside it | 57 a second | 7,430 to 7,970 a second |

With the engine's reads made through the uploads' own judge (a first version of the measurement, lighter: a book read
every 200 ms) the backlog took 124 s before; the engine's reads through the key's lock file are what made it 849 s,
and on the owner's server, with 41,000 logs of that key and a full rebuild, longer still: every status call that
waited more than 2 s for the key answered `pending` for all its names.

### What was slow

1. **One car's uploads took turns for everything.** An arrival held the car key (its lock in memory and its lock
   file) while it read the sidecar, read and hashed the log, checked the signature and wrote its record with a sync:
   one core, one log at a time per car.
2. **Every read held the key and read the whole history.** A status call read every record of the key from disk
   (unsealed and parsed: 41,000 on the owner's server), as did the check of a log sent again (`replaceable`), Data
   health's counts and its "last upload". The engine's lookup of one record read the records file up to that log
   (half of it on average) for every log decoded, and a rebuild read the whole book; with the key held all the
   while, so uploads and status calls waited for them, and they for the uploads.
3. **The uploads' judge and the engine's were strangers.** Two `Judge`s of the same folder in one process took
   turns only through the key's lock file (a blocking `flock` on a blocking thread), each with its own heads.

### What changed

- **Checked on every core, written together** (`ingest/src/judge.rs`, `ingest/src/pool.rs`). An arrival's log and
  sidecar are read (each once: the SHA-256 as the log is unsealed, nothing decoded) and checked against each other,
  signature included, on the judges' own threads (one per core: `available_parallelism`), without holding the key.
  Only the verdict against the pairing (pin, keys trusted before, the owner's overrides) and writing it hold the key,
  and whoever holds it next writes every arrival checked meanwhile: one journal write and one sync for all of them,
  each log's changes still whole in one sealed record (`vault::Records::append_each`, `Ledger::append_groups`). The
  arrivals of one batch are judged in the order they came, each against the head the ones before left, so a batch
  ends exactly as one arrival after the other would. A log or sidecar sent again or packed between its check and its
  writing is checked again: the verdict is of the files as they are.
- **The records in memory, read without the key.** Each key's records are kept in memory once read (all keys
  together at most 1,000,000 records, about 1 KB each; a key with more is read from its files as before), changed with
  the files when this process writes them, and read without holding the key while the files are the ones they were
  made from (checked on every read: the head file's first bytes and the journal's size and time). A status call,
  the engine's lookups, a whole book, Data health's counts and the missing-log scan no longer wait for an upload,
  nor an upload for them. The owner's command (another process) changing the files is seen at the next read, which
  then reads the files again.
- **One memory per data folder.** Every `Judge` of a folder in the process shares its keys' locks, heads and
  records; the uploads' and the engine's no longer meet at the lock file. (Tests use `Judge::alone` for "another
  process".)
- **The chain fitted from what is stored.** The chain check of a log is still worked out at every status call from
  the stored SHA-256 and index of the log before it (nothing about the chain is stored with a log), so a log whose
  log before it lands, or is sent again and verifies, is answered `verified` at the next call; with the records in
  memory that pass costs a few milliseconds instead of a read of the whole history.
- **A car judged again whole** (a key trusted, newer rules, the sweep of logs whose sidecar never came): the logs are
  read and checked on every core, then judged in name order and written as before (all at once into the next
  generation for a new pin).
- **Judging first.** The judges' threads are theirs alone (a log that just arrived goes before a car judged again
  whole). The engine's decoding, its rebuild jobs and the full rebuild run on threads of their own at nice 10
  (`Engine::background`; compaction stays at 19): they still take every core nothing else wants, but checking an
  upload and answering a page go first.

Nothing is judged differently: the same rules, a changed, cut, unsigned or wrongly signed log still fails. Tests:
arrivals at once (shuffled, sidecar sometimes first, a changed log, another key's signature, an unsigned sidecar) end
with the very records one after the other gives, and the app is told the same; every answer from memory (book, chain,
signers, last arrival, newest usable, counts, status checks, single records, waiting) equals a judge reading only the
files, after arrivals, a sweep, a key trusted, all judged again, and a change by another process.

### The rest of the server's work, measured and left as it is

- **A car's logs through the engine** (`measure_engine`, 30 days, 2,341 logs, the section above): 24.9 s at the start
  and 20.0 s for the car rebuilt whole before, 26.2 s and 21.1 s now (with a test run beside it): the same within the
  noise. That work is one car's timeline, built window after window from what the windows before stored, and almost
  all of it is the day records and samples read and written (decoding a log is under a millisecond of it), so it is
  not spread over cores; several cars are worked on side by side as before (`Options::workers`). What changed for it
  is that it no longer holds back the uploads (its own threads at nice 10, its record lookups from memory).
  (Those were light logs, a frame a second. At the car's real rates decoding is about half a log's time, and it is
  now done on the other cores: the next section.)
- **Compaction** packs a car's finished days one at a time while it holds that car's upload lock, so days of one car
  packed side by side would only wait for each other, and the automatic pass is meant to take a third of a core at
  most. Left as it is.
- **Page answers** that read every trust record of a key on each call now read them from memory: Data health's
  counts, the Connections overview's token rows and Settings' key and token rows (`Judge::arrivals`: the first and
  newest arrival and the logs waiting, instead of a copy of the whole book).

## A full rebuild on every core

Status (2026-11-25). The owner's report: a full rebuild of about 22,500 logs at about 1.1 logs/s ("about 5 h 58 min
left"), the sentry-mate process at about 100 % of one core while the machine (a Ryzen 5 8500G, 6 cores and 12
threads) was 75 % idle, no iowait, 384 MB of memory; and a GPS layout fit reading the same logs at the same time.

**How it is measured.** `PERF_DAYS=15 cargo test --release -p sentry-mate measure_full_rebuild -- --ignored
--nocapture` (`crates/sentry-mate/src/perf_engine.rs`): made-up SMO logs at the car's real rates (synth's
`Realistic`, the bridge's usual trouble, columns format: 15 days, 1,283 one-minute logs, 44.5 MB packed, about 35 KB
a log) seeded once and copied, then on each copy the engine is started (every log decoded), the car rebuilt whole,
and a full rebuild run, with the logs read ahead on 0 threads (as before) and on 3 (this container's 4 cores but
one). `PERF_API=1` adds TeslaFi's API and local TeslaMate over the same days; `PERF_READ_AHEAD=0,3,0,3` the threads
tried. Where a log's time goes is counted by the engine (`EngineStats`: `read_us_total`, `samples_us_total`,
`now_us_total`, besides the windows' `rebuild_ms_total`). Release build, this container's 4 cores (other builds
ran on the machine at times: take the times as ±20 %; the table has the two runs of each).

| 15 days, 1,283 logs | before (read in place) | now (3 threads read ahead) |
|---|---:|---:|
| a full rebuild | 16.9 s, 15.8 s (76, 81 logs/s), 13.4 s of CPU | 8.2 s, 8.2 s (156 logs/s), 13.4 s of CPU |
| the car rebuilt whole | 16.1 s, 15.7 s (79, 82 logs/s) | 9.4 s, 7.9 s (136, 162 logs/s) |
| the logs found at the start | 18.8 s, 17.1 s (68, 75 logs/s) | 12.2 s, 10.2 s (105, 125 logs/s) |
| beside TeslaFi's API and local TeslaMate: a full rebuild | 71.9 s (18 logs/s), 37 s of CPU | 111 s (12 logs/s), 38 s of CPU, one run, disk-bound (see below) |
| beside them: the car rebuilt whole | 162.5 s (7.9 logs/s), 40.8 s of CPU | 84.0 s (15.3 logs/s), 37.9 s of CPU |

**Where a log's time went** (ms, read in place, the car rebuilt whole): reading the log from the store and decoding
it 6.3, its samples written 1.2, the day records and the rest 2.3, its window 1.0 (once per run of 64 logs); 12.5 in
all. So at the car's real rates decoding is half of a log's time, not "under a millisecond" (that was a frame a
second). Beside an API input every log gets its window (see "a rebuild's windows once per run of logs"): 65 ms of
windows and 22 ms of the car's values now per log, on top of the 6.7 of reading. A full rebuild makes about 7.5
syncs a log (21 beside the APIs: `strace -f -e trace=fsync,fdatasync`, counted between the run's start and end the
test prints). The rows beside the APIs, where wall time is twice the CPU time, are bound by those syncs on this
container's shared disk and vary from run to run more than they differ.

**What changed: a car's logs are read and decoded ahead on the other cores** (`crates/engine/src/ahead.rs`,
`engine::Options::read_ahead`). A car's logs are still worked on one after the other (each changes the car's
timeline, and the windows, the samples, the day records and the ids come out of that order), but while one is
worked on, threads read the next ones from the store (unsealed, unpacked) and decode them into samples
(`timeline::read_log_with`: a pure function of the log's bytes, the car's DBC set, the sample parameters and the
car's GPS layout). When a log's turn comes its reading is taken if it was made with the DBC set and GPS layout the
car has then; one made before the car's VIN was seen (another DBC set) or before a layout was applied is not used,
and that log is decoded in place as before. Used by the logs found at the start, a car rebuilt whole and a full
rebuild (`reconcile_car`); a log that arrives alone, and the positions-only rebuild after a GPS layout change, read
in place as before.

- **Cores:** the machine's cores but one (`available_parallelism() - 1`, none on one or two cores), 16 at most since
  2026-12-21 (eight before). The threads are the rebuild's own, at its nice 10, so the web side and the uploads go
  first; on 12 threads that is 11, on 32 it is 16. A real-size log is some 52 ms of decoding (178,000 frames at
  294 ns), so a rebuild that waits for its decoding should take about half as long on 16 threads as on 8: an
  estimate. `PERF_READ_AHEAD=8,16 ... measure_full_rebuild` tells on a machine of more than nine cores; the four
  cores of a test runner can't.
- **Memory:** at most two logs a thread read ahead of the one worked on (`AHEAD_PER_THREAD`), so at most 3 x 16 = 48
  logs in flight: each a packed log (about 35 KB here; the store takes 64 MB at most) and a
  minute's samples, and while one is unpacked its text, bounded by the unpack limit (`logfmt::Limits`, 64 MB). In
  practice a few MB in all.
- **The same history:** `crates/sentry-mate/src/window_batch.rs`, `logs_read_ahead_on_other_cores_give_the_same_history`:
  the same made-up logs through an engine that reads each log in place and one with 3 threads reading ahead, at
  runs of 16 logs, and everything stored compared, ids included (drives, charges, states, updates, charge curves,
  samples, the summary and newest values, the engine's record), after the logs at the start (the first logs give
  the car its VIN, so the readings made before were made with another DBC set and are not used), after gaps filled
  later, after the car rebuilt whole and after a full rebuild; 199 of the logs were taken from the threads. A week
  at runs of 64 and of 1, and two and three days beside TeslaFi and local TeslaMate, are run by hand
  (`cargo test --release -p sentry-mate logs_read_ahead -- --ignored`).

**Is 1.1 logs/s what a 4-core box gives?** No. Here one core works a log of the car's real rates in about 12 ms
(80 logs/s) as a full rebuild, and about 30 ms beside an API input over 15 days; 1.1 logs/s is about 900 ms of CPU a
log. Reading ahead takes the decoding off the one core (about twice as fast here), but the rest of a log's work
stays on it, so a server where that rest is what costs gains less. The owner's history differs from these made-up
ones in its length (a year of logs, and a TeslaMate import of about 3 million positions under the same days, with
TeslaFi's API: every log gets its window, and a window reads every input's points over its span) and in its logs'
size. What of a log's work grows with such a history was not measured here (the made-up history at the owner's size
is a release build and a data folder too big for this machine's disk at the time): it is the next thing to measure,
on a copy of a real data folder or `history::Options::big` under a year of logs (`PERF_HISTORY=big`, with
`EngineStats`' counts: reading, samples, values now, windows). Extrapolated from 15 days: 22,500 logs as these would
take a full rebuild of about 2.5 minutes now (5 before), and with an API input, at 12 to 18 logs/s, 20 to 30
minutes, if nothing of a log's work grew with the history.

**A GPS layout fit and a rebuild don't run at once** (`crates/engine/src/gps_fit.rs`, `Engine::rebuild_running`;
docs/rebuilds.md). Both read and unpack the same logs. The fit waits while a full rebuild or a rebuild job runs,
between two of its days or logs, its progress kept and its status saying why, and goes on once none runs; the
rebuild never waits for the fit. Not chosen: the fit reading the frames the rebuild decoded (a rebuild keeps samples
read with one layout, not the raw 8 bytes of the GPS frame every layout is tried on, so that would be a new store of
frames), or one shared pass (a fit's 30 days and a rebuild's whole history are different logs, and the rebuild
would wait for the fit's own work).

# Memory: one car, 23,000 logs, in the image

Status (2026-11-25): measured state by state on made-up data the size of the owner's server; one change made (the
fusing of a long window, below), the rest listed.

The owner asked how much memory the server takes. Their server: one container on TrueNAS, one car, about 22,500 CAN
logs (about 7 GB of data). During a full rebuild they saw 316 MB for the process and 384 MB for the container, one
core busy.

## How it is measured

- **The data:** one made-up car, `dev seed --days 33 --awake-min 270 --start 2026-10-21` (a car that stays awake
  4.5 hours after each use, as in Sentry Mode: 23,141 one-minute logs in columns format, 804 MB, about 700 a day),
  then `dev history --end 2026-11-23 --days 33 --drives 80 --charges 25 --teslafi-days 0 --api-days 0
  --tesla-days 30` (a TeslaMate import over the same days and 30 days of Tesla API samples, 129,072 of them). 930 MB
  in all. The made-up logs are smaller than the owner's (36 KB packed for the busiest minute, the owner's average
  about 311 KB), so what grows with a log's size is estimated below, not measured.
- **The server:** the image as `docker build .` makes it (the static musl binary on an empty image), run as a
  container with the two folders mounted, on this container's 4 cores and 15 GB. The steps through it: the API as the
  pages use it (setup and sign-in, `full-rebuild`, `gps-layout/fit`, `imports`), three pages open in Chromium (the
  car, its Logbook, its Data health), `docker exec ... export`, and the move between two containers
  (`move code`, then a new one started with `SENTRY_MATE_MOVE_FROM` and `SENTRY_MATE_MOVE_CODE`).
- **Uploads:** `crates/moving/examples/test_bridge.rs` (signed candump logs over TLS, chunks, sidecars, as the
  bridge sends them) with a token of its own: one log a minute for 10 minutes (the bridge's pace while the car is
  awake), then a backlog sent 16 at a time as the app does after a time away.
- **The log checks of a long backlog** run in the process of `crates/ingest/tests/judge_speed.rs`
  (`JUDGE_LOGS=22000 JUDGE_LOG_KB=40`, glibc): the upload API stops one token at 1,200 requests in 10 minutes, so a
  backlog of 22,000 can't be sent to a running server in one go.
- **Sampling:** every second, the process's `VmRSS` and `VmHWM` (`/proc/<pid>/status`), its CPU time
  (`/proc/<pid>/stat`), and the container's cgroup. This machine has cgroup v1, so the container's figures are
  `memory.usage_in_bytes` and `memory.max_usage_in_bytes` (cgroup v2, as on TrueNAS SCALE 24.10 and later, calls
  them `memory.current` and `memory.peak`). Both count the page cache: the data folder's files read through the
  kernel's cache, which the kernel gives back when the container needs memory. "Steady" is the median of the last
  two thirds of a state; "peak" the highest sample (and `VmHWM` where a peak was shorter than a second).

## The results

| State | steady RSS | peak RSS | container (cgroup) peak | time, cores |
|---|---:|---:|---:|---|
| first start after the history was made (pages' long periods worked out ahead, once) | 146 MB | 662 MB (first 5 s) | 298 MB | quiet after 7 s |
| just started (a restart) | 155 MB | 228 MB | 193 MB | quiet after 5 s |
| idle, 3 pages open, 30 minutes | 164 MB | 253 MB (an idle compaction at minute 8) | 961 MB, of which 784 MB page cache | 0.14 cores on average (the compaction) |
| uploads at the bridge's pace (a log a minute, 10 minutes) | 164 MB | 164 MB | 125 MB | under 0.01 cores |
| a backlog sent 16 at a time (581 logs before the token's rate limit) | 176 MB | 177 MB | 194 MB | 1.1 cores |
| log checks of a 22,000-log backlog (in the test's process, glibc) | 87 MB | 95 MB | | 106 s (207 logs/s), 1.3 cores |
| the same with glibc's default malloc arenas | 356 MB | 412 MB | | 94 s (233 logs/s), 1.2 cores |
| a full rebuild of the 23,141 logs, before the change below | 316 MB | 3,714 MB (5 s at the end) | 4,515 MB | 35.4 min: 10.9 logs/s, 0.97 cores |
| the same, with the change | 308 MB | 2,637 MB (5 s at the end) | 2,600 MB | 38.2 min with the GPS fit beside it: 10.1 logs/s, 1.06 cores |
| the GPS layout fit over 30 days | 261 MB | 272 MB | 1,067 MB, mostly page cache | 265 s, 0.99 cores |
| the full rebuild and the GPS fit at the same time (the 6.5 minutes they overlap) | 275 MB | 332 MB (393 MB `VmHWM`) | 357 MB | the fit 390 s, 1.64 cores together |
| an export file made (`export > FILE`, 879 MB) | server 241 MB, export process 10 MB | 241 MB | 1,064 MB, mostly page cache | about 4 s |
| a move to a second instance (2,881 files, 1.5 GB), old side | 282 MB | 298 MB | 901 MB, mostly page cache | about 40 s, 0.16 cores |
| the same, new side | 135 MB | 1,035 MB (3 s: its own vault made at start, Argon2id at 1 GiB), 458 MB at the switch | 1,908 MB, mostly page cache | 0.42 cores |
| a TeslaMate import (a made-up year of two cars, 604 MB, 1.89 million rows of the one imported) | 265 MB | 578 MB | 1,189 MB, mostly page cache | about 45 s with the upload, 1.25 cores |
| `dev history`'s first decoding of the 23,141 logs (glibc, for comparison) | 230 to 270 MB | | | 450 s, 0.7 cores |

**Idle doesn't grow.** With the three pages open the process stayed at 153 MB for its first 8 minutes, went to 164 MB
with the idle compaction (44,663 log files packed into their days), and stayed at 164 MB from minute 14 to minute 30.
Ten minutes of uploads after it stayed at 164 MB too.

**The full rebuild's decoding is steady at about 300 MB**, as on the owner's server, and on one core (one car's logs
are worked on one after the other). The one exception is its end, below.

**The image's allocator matters.** The image is a static musl binary: its allocator gives freed memory back and has
no arena per thread. glibc (a build run outside the image, every test) keeps up to eight arenas per core: the same
backlog of log checks took 412 MB with glibc's default and 95 MB with `MALLOC_ARENA_MAX=2`. The live memory there is
under 100 MB. Measure the image, not a glibc build.

**The page cache is not the process.** The container's figure rose to about 1 GB in most states, with the process at
150 to 300 MB: the files the server read (a compaction, a rebuild, an export, a move) stay in the kernel's cache,
charged to the container. The kernel takes that back first when the container nears its limit; it is not a reason
to raise the limit.

## The end of a full rebuild: the car's Tesla API days built as one window

For about 5 seconds at the end of the decoding the process went from 320 MB to 3.7 GB. That step builds the car's
API data into its new history (`Engine::api_build_locked`): every day the car has Tesla API (or TeslaFi, or local
TeslaMate) data for is one span, and it is rebuilt as one window. A window reads every input's samples of its days
(here 33 days of SMO samples, 1.3 million of them at about 850 bytes, about 1.1 GB) and fuses them; the fusing held
them four times over:

1. SMO's fixes are not used when they disagree with the other inputs' (the made-up logs and the made-up API are
   different drives, so they disagree here): its samples were copied whole without their fixes first;
2. the top input's samples were copied again, with their inputs, as they were laid over the input below;
3. and copied once more out of those pairs into the samples given back.

**Changed** (`crates/timeline/src/fuse.rs`, `layered` and `lay`): a distrusted input's fixes are left out as each
sample is copied; the laid samples and their inputs are kept side by side and the two inputs merged by time (both
are sorted, so the order is the stable sort's of before: an input's second before the lower input's at the same
time); the samples given back are the ones laid. The same output, checked by
`the_samples_fused_with_one_copy_are_the_samples_fused_before`, which keeps the code from before and compares the
two on 420 made-up sets of inputs (seconds missing, twice, out of order; SMO's fixes or an API's distrusted, and
not; two and three inputs in several orders, an input with no samples). With the change: 2.6 GB instead of 3.7 GB, the
rest of the rebuild the same.

**What is left there, and why it matters:** the window still holds its samples twice (as read, and as laid), so the
step takes about **100 KB per CAN log inside the car's API days** (two copies of a log's 60 samples), on top of the
300 MB. With 30 days of Tesla API data and 700 logs a day that is the 2.6 GB above; with a year of Tesla API data
beside a year of logs it would be ten times that. A container limit below it gets the server killed at the end of
every full rebuild (and a restart carries the rebuild on into the same step). Two ways on, in order:

- **Build a long API span in pieces** (each window from where the one before it ended, as the windows of logs
  worked on one by one are). Tried here: with pieces of 3 hours, 2 made-up days whose inputs' fixes disagree gave a
  drive without its start and end positions (whether an input's fixes are used is judged over the window, as the
  window-per-run work found, above). Not kept: it changes the history where the inputs disagree. Doing it needs
  that judgement made over a fixed stretch (a day, say) instead of over the window.
- **Fuse in place:** the window's own samples moved instead of copied (`fuse_ordered` taking the samples it may
  keep), which leaves one copy: about 50 KB per log.

## Measured and left as it is

- **The days' plaintext cache** (`db/src/plain.rs`) holds what it reads up to a quarter of the memory free, at most
  4 GB, looked at every 3 s. It is what kept 968 MB after a first start on the long history (above, "Start-up and the
  idle server"). Under a memory cgroup (a container's `--memory`, a systemd unit's `MemoryMax`; v2 or v1) it reads
  the limit and use of the process's group and of each parent (`memory.max` and `memory.current`, or v1's
  `memory.limit_in_bytes` and `memory.usage_in_bytes`, less the file pages the kernel could drop, `inactive_file`)
  and takes the tightest room left when it is less than the machine's, so it shrinks with the limit. Never less than
  16 MiB (unless the cap is less). The files are read without the cache's lock held.
- **The first start after the history was made** (662 MB for 5 s here, on the engine's threads): what the pages
  show worked out ahead once. A restart after it peaked at 228 MB.
- **The judge's book of a car's records** is copied whole for a status call or a rebuild's reconcile (about 15 MB
  for 22,000 logs) and its mirror keeps up to 1,000,000 records of the keys used last (about 700 MB, worked out from
  about 170 MB for 250,000): bounded, and only a server with that many logs comes near it.
- **The bounded caches** checked: the trust journals as last read (4 keys), the day records as last parsed (24 days),
  the hot days of a car being worked on (3 days, 32 MB, though its read takes the 3 days before it checks the size),
  the memo of query answers (512 entries, counted not weighed), the opened packs (4 of up to 32 MB, and the sidecars
  alone of 4 more). An upload's
  chunk is buffered whole (16 MiB at most, 16 at once), but a log of 40 KB is one chunk of 40 KB.
- **A decode worker's buffers** (for the logs read ahead on the other cores, "A full rebuild on every core" above,
  which came after these measurements: they are of one log at a time): a log's xz window grows
  with what it unpacks (it is not allocated at the 64 MiB limit), a columns body is held whole about twice over while
  its frames are made, and a log's minute of samples is small. The busiest made-up log is 227 KB unpacked; the
  owner's logs, at about 311 KB packed, are about 2 MB unpacked: **about 10 to 20 MB per worker** at the owner's
  sizes (an estimate from those sizes, not measured). The read-ahead decodes on 16 threads at most (up to 48 logs in
  flight, but a waiting log is only its packed bytes and a minute's samples): about 160 to 320 MB on top of a
  rebuild's 300 MB (on eight threads, as before 2026-12-21, half of that).

## A full rebuild in the owner's shape

Status (2026-11-25). The owner's full rebuild runs at about 1.1 logs/s (about 900 ms of CPU a log, one core, no
iowait) over about 22,500 logs of about 18 days, with the Tesla API over the same days and a TeslaFi/TeslaMate
import reaching back to February 2026 under them; the made-up logs above cost about 12 ms a log (30 ms beside an API
input). This measures that shape, made up and small on disk, finds what grows with the history, and changes it.

**How it is measured.** `PERF_LOGS=1000,5000,10000,20000 cargo test --release -p sentry-mate measure_owner_rebuild
-- --ignored --nocapture` (`crates/sentry-mate/src/perf_engine.rs`; `PERF_OWNER_DATA=DIR` keeps each size's seeded
folder and starts from a copy of it the next time). Each size is a history of its own:

- **The logs:** a car in sentry mode (synth's `Scenario::stays_awake`: awake between its drives and charges, never
  asleep) whose bridge gets the frames of the first 3 s of every 69 s (`Scenario::snippets`): tiny logs, each closed
  `quiet`, about 1,250 a day, from 2026-11-01 (1,000 logs: 1 day; 5,000: 5; 10,000: 9; 20,000: 17). Frames once a
  second (`Rates::Light`): a log's reading is not what is measured here.
- **The Tesla API** over the same days, in sentry mode (`history::Options::tesla_sentry`): every second while
  driving, an answer every 15 to 30 s while parked, online all day.
- **A TeslaMate import** from 2026-02-01 through the same days, through the importer's own sink: 274 to 290 days,
  about 2.2 million positions (one a second while driving), 1,100 to 1,160 drives, a charge a day.
- **Then:** the engine started (every log decoded), the import and the API put in, and a full rebuild of the car run
  and timed. Its stages come from the full rebuild's own engine's counters, read while it decodes
  (`Engine::work_stats`): a log's reading, its samples written, the car's newest values ("now"), the rest of a
  log's work (its records), and its window, that in parts (finding the window and its logs, reading the inputs'
  samples, fusing, building, writing the rows, and the rest of the writing).

Release build, this container's 4 cores, the logs read ahead on 3. Other sessions' builds ran on the machine at the
same time (the load was 4 to 8 for most runs): the wall times are ±30 %, the CPU seconds closer.

**Before** (`3eb7d779`; ms a log, wall; every log gets its own window, as a car with an API input always does):

| logs | full rebuild | ms a log | CPU ms a log | samples | now | the rest of the log | windows | of the windows: finding | writing rows | the rest of the writing |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 30 s | 30.0 | 21.9 | 1.2 | 2.9 | 5.3 | 16.3 | 3.3 | 2.9 | 5.4 |
| 5,000 | 280 s | 56.0 | | 2.8 | 7.0 | 8.9 | 31.0 | | | |
| 10,000 | 455 s | 45.5 | 36.7 | 2.5 | 3.1 | 6.5 | 29.3 | 9.3 | 4.6 | 11.1 |
| 20,000 | 1,204 s | 60.2 | 42.6 | 2.9 | 4.9 | 7.9 | 38.8 | 10.2 | 6.5 | 17.4 |

(The 5,000 row is of another run, on a busier machine, before the windows' parts were counted.)

**What grows with the history.** A log's time doubles from 1,000 to 20,000 logs, all of it in the windows. Of them:

- **The rest of the writing** (5.4 → 17.4 ms, linear in the history): after every window the engine worked out the
  car's whole Now for the live stream (`query::now::now_view`) and sent it, whoever listened. That view's range
  estimate reads the car's last 30 days of drives through `Shown`, the overlap with imported history, whose CAN
  coverage (`imported_coverage`) is kept only until anything of the car changes, so every window read again every
  live state span from the import's first drive (February) to now: all of the history the rebuild had made so far.
  A full rebuild runs on an engine of its own over the shadow, which nobody listens to.
- **Finding the window** (3.3 → 10.2 ms, growing with the logs a day, flat after about five days): its bounds were
  looked for in two days of state spans and cut points either side of the log, and a car in sentry mode has a cut
  point every five minutes (about 600 state spans in those four days, and five days' records read for their cut
  points).
- **Writing the rows** (2.9 → 6.5 ms): the drives, charges and state spans replaced in the car's tables and their
  journals, and the day records the cut points are in.

**What changed** (each kept only where the stored history is proven the same, ids included, by a comparison in
`crates/sentry-mate/src/window_batch.rs`: drives, charges, states, updates, charge curves, samples, the summary and
newest values, the engine's record, after the logs at the start, gaps filled later, the car rebuilt whole and a full
rebuild):

- **A window's Now for the live stream only while someone listens** (`write_timeline`: `events.receiver_count()`).
  The stored Now, the car's state and `state_since_ms` are worked out as before; only the view sent as a `now`
  event is left out where nobody would get it: a full rebuild's engine over its shadow, a test's engine. On the
  server the live stream always listens, so a rebuild in place sent one per window (since then at most one a second:
  see What is left).
  `windows_nobody_listens_to_give_the_same_history` (in the suite: a day of a car in sentry mode, 3 s of frames every
  10 minutes, beside a TeslaMate import and the Tesla API in sentry mode, 272 `now` events sent; by hand: four usual
  days beside them, 1,248; three alone, 195; two days of the owner's shape of tiny logs beside them, 4,991): the
  same history with a listener and without.
- **A window's bounds looked for near its log first** (`engine::Options::window_look_ms`, two hours either side).
  Where both bounds are found in that stretch they are the ones the two days give: a cut point or settled span
  found near the log is the nearest one in any longer stretch, provided the stretch has the spans the log falls in
  or between (a span that starts at or before the log and one that ends after it). After the log, "no bound" counts
  too where nothing is stored between the stretch's end and the two days' and no data is newer than them (a log at
  the newest end of a history: a full rebuild, the logs at the start). Elsewhere the two days, and further, as
  before. `window_bounds_looked_for_near_the_log_give_the_same_history`: an engine looking near and one looking at
  the two days, the same history; in the suite 218 of 271 windows bounded near their log in place (the sparse day
  above), by hand 2,085 of 2,485 (a day of the owner's shape beside the import and the API), 7,551 of 10,000 (four
  days of it), 571 of 1,247 (four usual days beside them) and 11 of 259 (seven usual days alone: a car that sleeps
  has settled spans, often further away), besides the full rebuilds' (compared too, not counted). The existing
  comparisons (`windows_rebuilt_beside_api_inputs_give_the_same_timeline`, `logs_read_ahead_on_other_cores_give_the_same_history_over_a_week`)
  pass with all of it.
- **A day's record kept as it was written** (`records::put_day`): the record a log was just added to is kept
  beside the bytes written, so the next read of that day (the log's window, the next log) does not read 1,250
  entries back into a record. `a_day_record_reads_back_as_it_was_written` checks that every field of every kind of
  entry reads back as written.

**After** (`3f384802`; ms a log, wall; the windows' parts as above):

| logs | full rebuild | ms a log | CPU ms a log | samples | now | the rest of the log | windows | of the windows: finding | writing rows | the rest of the writing |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1,000 | 26 s | 26.3 | 19.7 | 1.4 | 3.2 | 5.9 | 11.8 | 2.5 | 2.9 | 1.4 |
| 5,000 | 172 s | 34.4 | 26.9 | 2.4 | 3.2 | 7.1 | 17.4 | 5.6 | 5.2 | 1.5 |
| 10,000 | 337 s | 33.7 | 25.7 | 2.6 | 3.4 | 7.2 | 16.2 | 5.7 | 4.7 | 1.6 |
| 20,000 | 818 s | 40.9 | 30.2 | 3.1 | 4.0 | 8.8 | 20.0 | 6.8 | 6.0 | 2.0 |

At 20,000 logs: 60.2 → 40.9 ms a log (16.6 → 24.4 logs/s), 42.6 → 30.2 ms of CPU, the windows 38.8 → 20.0 ms; the
rest of the writing no longer grows with the history (17.4 → 2.0 ms), and finding the window is about two thirds of
what it was (10.2 → 6.8: of it, the window's logs 2.0 and the nearest logs either side 2.6 are what is left). The
rest of the windows at 20,000: reading the inputs' samples 5.0, fusing 0.5, building 0.1.

**What is left.** The owner's 900 ms a log is not reproduced by this shape: here a log costs 25 to 60 ms beside the
Tesla API and an import under the same days, and what grew with the history is gone or bounded. So the owner's
history differs from it in something this made-up history does not have; the Rebuild speed line on Data health
(below) now says which stage takes the time on the owner's server while it rebuilds, which is the next thing to
read. What is still per log here, and grows with the logs a day rather than the history: the day's record (about
1,250 entries) copied and written again for every log (the rest of a log's work, 6 to 8 ms), a window's logs and the
nearest logs either side read from the day records (2 to 4 ms), the rows replaced in the tables (2 to 4 ms), and
the car's newest values (3 ms). A rebuild in place on the server (not a full rebuild) used to work out and send the
window's Now for every window, and with it read every live state span of the imported span. It now sends it at most
once a second per car while the rebuild runs (`Options::rebuild_now_gap_ms`), and once more when the car's rebuild ends
if one was held back, so the last state arrives; a log told outside a rebuild sends its own at once as before
(`a_rebuild_sends_the_newest_values_once_a_second_and_the_last_at_its_end`: 40 windows, 40 events before, 2 now).

**Rebuild speed on Data health** (Instrument, `ui/packs/instrument/web/pages/health.js`): while a rebuild runs, a
"Rebuild speed" row under Rebuild says the logs a second now (over about the last 30 s) and the stage that took the
most of that time with its share, for example "1.1 logs/s · most of the time: rebuilding the timeline around them
(72 %)" (`shared/fullrebuild.js` `speedText`). From `/system/full-rebuild`'s (and `/cars/{car}/full-rebuild`'s)
`speed` while a full rebuild decodes (admins, who see the full rebuild's panel), else the car health's
`rebuild_speed` while its rebuild is pending (everyone who sees the page, watch accounts too, as they see the
Rebuild row today); hidden while none runs, "Measuring…" until the first half minute is measured
(docs/ui-api.md; the engine's `Engine::rebuild_speed`, `crates/engine/src/speed.rs`, from the counters each time
it is asked). The dev server's mock says the same (`ui/devserver/tests/test_rebuild_speed.py`).

## A full rebuild's windows once per day

Status (2026-11-25). The owner's full rebuild of 23,690 logs (one car with the Tesla API, TeslaFi and local
TeslaMate, imports back to February) read "3.8 logs/s · most of the time: rebuilding the timeline around them
(85 %)" on Data health, the process at about one core of 12: the windows, one per log beside an API input, took the
time, not the decoding read ahead on the other cores.

**What changed** (`engine::Options::full_by_day`, `Engine::full_by_day` in `crates/engine/src/full.rs`). A full
rebuild's logs are still worked on one after the other (read and decoded ahead on the other cores), but the windows
they change are rebuilt once per day of logs: when the first log of the next day (UTC) comes, or after 3,000 logs
(`full::FULL_RUN_LOGS`, a day of one-minute logs is 1,440), joined where they meet as before; beside API inputs too,
where it was a window per log, and alone, where it was one per 64 logs. Only the full rebuild: a rebuild of a car or
a period in place and a log that arrives go as before.

**Why a full rebuild can, beside an API input.** A car with an API input got a window per log because a car rebuilt
whole per run gave a drive another id (above, "a rebuild's windows once per run of logs"). That is a rebuild in
place: the car's record keeps its newest time, which the API's samples give, so each log's window runs from the log
on to the API's newest sample and builds rows from the API ahead of the logs; the next windows start at those rows,
and a drive keeps the id of whichever of its pieces was stored first. A full rebuild's shadow starts with no row
worked out (the API's rows are built again at its end, `Engine::api_build_locked`) and a record whose newest time is
its newest decoded log's, so none of its windows reaches past the logs: a day's window, from the last settled point
before the day to the day's last log, is the window that log would get, and what is before it is what the windows
per log left there. A full rebuild carried on after a restart goes by day too where its shadow has nothing at or
after the logs left (as per run before).

**Proven the same** (`crates/sentry-mate/src/window_batch.rs`, `a_full_rebuild_by_day_gives_the_history_a_window_per_log_gives`):
the same made-up logs through an engine as before (`full_by_day: false`) and one by day, a car in sentry mode beside a
TeslaMate import, a TeslaFi import, TeslaFi's API, local TeslaMate and the Tesla API in sentry mode, and a car alone;
the history in use compared, then a full rebuild on each, three times (the third cut off on the second day as by a
kill and carried on by a new engine), each time the two shadows compared once their logs are done (before the switch
gives their rows the ids of the history in use, so those hide nothing) and the histories after the switch:
everything stored, ids included. In the suite two days (288 logs of 3 s every 10 minutes: 289 windows a log at a
time, 3 and 4 by day); by hand (`cargo test --release -p sentry-mate a_full_rebuild_by_day -- --ignored`) three days
of the owner's shape (3 s every 69 s) beside an import back 60 days, five usual days beside the APIs and seven alone,
each also cut off and carried on: 3,755 logs of the owner's shape, 3,756 windows a log at a time against 5 by day (6
cut off); 676 usual logs beside the APIs, 677 against 15 (16); 709 alone, 24 against 15 (16).

**Not all the logs first, and not the days at once.** Every log decoded before any window would not give the same: a
window reads its inputs a margin past its end and the nearest log after it, which a window per log never has, and
with nothing stored yet the first window would run to the newest log (the whole history in memory). The days are
built one after the other, not on several cores: a day's window starts at the last settled point before it, which
the day before's window found, and carries the ids of the rows it rebuilds there (a state, a drive or a charge that
goes on across midnight); days built apart from midnight would cut those rows and could name them otherwise. So the
other cores read and decode the next logs, as before, and the windows stay on one.

**Results** (`PERF_LOGS=23690 cargo test --release -p sentry-mate measure_owner_rebuild -- --ignored --nocapture`,
`PERF_FULL_BY_DAY=0` for before; the owner's shape of "A full rebuild in the owner's shape" at the owner's size: 20
days of 23,690 tiny logs, the Tesla API in sentry mode over them (209,738 samples), a TeslaMate import of 293 days
(2,285,357 positions, 1,172 drives); the same seeded folder copied for both; release build, this container's 4 cores
with other builds on them, ±30 %):

| 23,690 logs | before (a window per log) | by day |
|---|---:|---:|
| a full rebuild | 720 s (32.9 logs/s), 542 s of CPU | 340 s (69.7 logs/s), 259 s of CPU |
| windows rebuilt | 23,691 | 24 |
| ms a log: samples, now, the logs' records, windows | 2.5, 2.9, 6.2, 15.1 | 2.4, 2.3, 6.9, 0.2 |
| Rebuild speed's stage | rebuilding the timeline around them (57 %) | the logs' records (58 %; windows 2 %) |

**What is left.** A log's own work: its day's record (about 1,250 entries in sentry mode) copied and written again
for every log (6.9 ms), its samples (2.4) and the car's newest values (2.3). On the owner's server the windows were
85 % of 263 ms a log; if the rest stays as it was there, about 40 ms a log is left, some 25 logs/s (an estimate from
their line, not measured there: their Rebuild speed line will say).

## A full rebuild's records written once per day

Status (2026-11-26). After the windows went once per day, the owner's Data health read "22 logs/s · most of the
time: the logs' records (69 %)" and the rebuild slowed down as it went through each day. Each log read its day's
record (about 1,250 entries in sentry mode), copied it, added its entry and wrote it again whole (serialised,
compressed, sealed, written), and did the same with its day's firmware notes, the car's meta record and the windows
noted dirty. So a log's cost grew with the logs before it that day, and a day cost the square of its logs.

**What changed** (`records::Hold`, `engine::Options::full_hold_records`; `Engine::fw_hold` in
`crates/engine/src/firmware.rs`). A full rebuild by day holds those records in memory while it works through a
day of logs: a log's entry goes into the record held (`records::edit_day`, changed in place, not copied), its counts
into the meta record held, its window into the dirty list held, its fingerprints into the day's notes held, and
every read sees what is held. They are written once at the day's end, before the day's window is rebuilt and again
after it (the window's cut points and the dirty list it clears), in the order a log writes them (the dirty
windows, the day records, the meta record; the firmware notes first, written as the day's last log's note would be,
with its tallies and the history). The bytes written are those the last per-log write gave. Only a full rebuild
by day: its shadow has no other writer. A log that arrives is one write, and a rebuild of a car or a period in place
shares those records with the server's other writers (an API's samples update the car's meta record), so both still
write each log's records as before.

**Crash safety.** A run killed in the middle of a day finds the records as they were before the day's first log.
The samples of the logs it already did are written again, the same, when those logs are redone, which a kill between
a log's samples and its entry already did before. So the run goes on from the day's first log, by day as before
(an error, a stop or a cancelled run drops what is held unwritten, as a kill would).

**Proven the same** (`crates/sentry-mate/src/window_batch.rs`,
`a_full_rebuild_holding_its_records_gives_the_records_written_for_every_log`): a full rebuild that writes the
records for every log (`full_hold_records: false`) against one that holds them, the logs carrying made-up firmware
fingerprints, a car in sentry mode beside every input and a car alone, then cut off in the middle of the second day
(as by a kill) and carried on by a new engine: the shadows and the histories after the switch compared, everything
stored and ids included, and the engine's records too (`records::stored_records`: the meta record, the dirty
windows, each day's record, firmware notes and tallies, the firmware history; when each log was worked on left
out). `a_full_rebuild_by_day_gives_the_history_a_window_per_log_gives` compares those records too.

**Results** (`PERF_LOGS=5000 cargo test --release -p sentry-mate measure_owner_rebuild -- --ignored --nocapture`,
the before from the commit before this change on the same seeded folder; `PERF_HOLD=0` gives it in one build;
release build, this container's 4 cores; "within a day" is the first, middle and last third of each day's logs):

| 5,000 logs of the owner's shape | before | records held a day |
|---|---:|---:|
| a full rebuild | 106.8 s (46.8 logs/s), 62.0 s of CPU | 37.7 s (133 logs/s), 19.2 s of CPU |
| within a day: start, middle, end (logs/s) | 62.8, 47.1, 38.9 | 142.4, 144.9, 139.9 |
| within a day: start, middle, end (ms a log) | 15.9, 21.2, 25.7 | 7.0, 6.9, 7.2 |
| ms a log: samples, now, the logs' records | 2.7, 4.9, 9.7 | 2.0, 4.8, about 0 |

The slowdown within a day is gone. What was left of a log's own work: the car's newest values (4.8 ms, about two
thirds) and its samples (2.0).

**The car's newest values held a day too.** Of the 4.8 ms, 3.8 were the two small records a log's newest values
write (when each value was recorded, `now_at`, and which input sent it, `now_from`), each a sealed file written and
synced, and 0.8 the car's Now (`Db::set_now`, a fleet journal entry); the work itself (the merge, the API's newest
fix, the place) took about nothing. They are held with the day's records (`now_at` and `now_from` in
`records::Hold`, the Now in `Engine::now_hold`, kept newest as `set_now` keeps it) and written first at the day's
end, as a log writes them first. The comparison above compares them too (`now_at`, `now_from`; the Now is in the
car's summary it already compared).

| 5,000 logs of the owner's shape | records held a day | and the newest values |
|---|---:|---:|
| a full rebuild | 37.7 s (133 logs/s), 19.2 s of CPU | 13.6 s (368 logs/s), 13.4 s of CPU |
| within a day: start, middle, end (logs/s) | 142.4, 144.9, 139.9 | 422.6, 430.2, 407.3 |
| ms a log: samples, now, the logs' records | 2.0, 4.8, about 0 | 2.0, 0.1, about 0 |

By hand (`cargo test --release -p sentry-mate a_full_rebuild_holding -- --ignored --nocapture`): three days of the
owner's shape (3,755 logs) beside an import back 60 days and every API, cut off after 2,000 logs and carried on,
the same; its full rebuild 106.5 s writing per log, 9.9 s holding. What is left of a log's work is its samples
(2.0 of 2.7 ms).

**A day's samples written once.** Each log's samples were a write of their own (`Engine::write_smo_points`: the
day's journal appended and synced, and the car's activity in the fleet journal). A full rebuild by day now holds
them too (`Engine::smo_hold` in `crates/engine/src/hot.rs`): each write is kept as it is (every point of its window
replaced, the points as a read gives them back), a read of the car's samples (`Engine::smo_points`) gets what is
stored with the writes held laid over it in order, and at the day's end, first, one write per car over the span the
writes cover puts there what they leave (the points the writes one after the other leave). The samples are compared
by the same tests (everything stored).

| 5,000 logs of the owner's shape | and the newest values | and the samples |
|---|---:|---:|
| a full rebuild | 13.6 s (368 logs/s), 13.4 s of CPU | 7.9 s (633 logs/s), 10.7 s of CPU |
| within a day: start, middle, end (logs/s) | 422.6, 430.2, 407.3 | 812.3, 842.5, 717.0 |
| ms a log: samples, now, the logs' records | 2.0, 0.1, about 0 | 0.9, 0.1, about 0 |

At the owner's size (`PERF_LOGS=23690`, the same seeded folder; before: `PERF_HOLD=0`, by day with every log's
samples and records written as the commit before this section did):

| 23,690 logs of the owner's shape | before (written per log) | held a day: records, newest values, samples |
|---|---:|---:|
| a full rebuild | 715.3 s (33.1 logs/s), 332 s of CPU | 44.2 s (536 logs/s), 58.3 s of CPU |
| within a day: start, middle, end (logs/s) | 43.8, 35.9, 33.4 | 665.7, 649.4, 646.6 |
| within a day: start, middle, end (ms a log) | 22.8, 27.9, 29.9 | 1.5, 1.5, 1.5 |
| ms a log: samples, now, the logs' records, windows | 3.6, 8.0, 13.5, 0.1 | 1.2, 0.1, about 0, 0.2 |

16 times as fast here. The owner's server read 22 logs/s where this container read 33 before: at that ratio it
would read some 350 logs/s (an estimate; their Rebuild speed line will say).

What is left of a log's work (1.6 ms at 5,000 logs) is its samples worked out and merged (0.9: no longer a write) and the rest of
the log (its entry, its firmware notes, its counts: in memory). More CPU than wall time: the logs are read and
decoded ahead on the other cores while one works through them in order. Rebuild speed's stage names stay as they
are.


## A full rebuild's day before read from memory

Status (2026-11-26). After the samples were held a day, the owner's Data health read "147 logs/s · most of the
time: writing their samples (72 %)", about 6.8 ms a log of which 4.9 were samples, where this container read 536
logs/s (1.2 ms of samples) on the same shape: some four times what the machines' ratio would give.

**What was slow.** Not a sync: during a by-day rebuild of the owner's shape the process syncs 1,674 times in all
(`LD_PRELOAD` of a shim that counts `fsync`/`fdatasync`), 134 in 15 s of `strace -f -c` while about 7,900 logs went
by, none of them per log: the day ends' records and samples, and the switch. What a log did instead, in the samples
stage: it looks for the logs around it (`records::entries_between`, the day before and its own), and the day before
had been written at its end and was no longer held, so every log opened it from the store, unsealed it, unpacked it
(about 40 KB stored, a day of 1,250 entries in sentry mode) and compared its bytes with the record kept in the day
records' cache, and when that cache did not have it, read all 1,250 entries into a record again. That cache is one
for the process, of 24 days, kept by key alone: the server's own folder and a full rebuild's shadow hold the same
keys (`car/1/day/…`) with other bytes, so a day the server's engine read (its live inputs, a GPS fit reading the
stored logs) put the rebuild's out. Read again for every log (`DAY_CACHE_MISS=1` on the commit before, a
measurement switch not kept), the samples take 4.1 ms a log and the rebuild 224 logs/s here: the owner's 4.9 ms and
147 logs/s. The opens and reads themselves are dearer on ZFS too (about 6 opens a log, half of them of records
that are not there, 40,000 reads in those 15 s).

**What changed.**

- **What a hold wrote stays held** (`records::Hold::write`): written as it is and kept to be read, not written again
  until it changes, and let go two writes later (a day's end writes twice, around its window), so the day before
  is read from memory by the next day's logs and a run holds two days' records at most. Only a full rebuild by day
  holds; it is the shadow's only writer. `a_hold_keeps_what_it_wrote_to_be_read_and_lets_it_go_after_the_next_day`;
  the comparisons of "A full rebuild's records written once per day" pass with it (everything stored, ids
  included, a run cut off in the middle of a day and carried on).
- **The day records' cache per data folder** (`records::day_shared`): kept by the folder's store and key, so the
  server's engine and a full rebuild no longer put each other's days out.

**Results** (`PERF_LOGS=23690 cargo test --release -p sentry-mate measure_owner_rebuild -- --ignored --nocapture`,
the same seeded folder as before; the before is `c340fe9b`; release build, this container's 4 cores, each run
alone; "sync 5 ms": every `fsync` and `fdatasync` made 5 ms slower by an `LD_PRELOAD` shim, a model of ZFS without a
log device; "live": `PERF_LIVE=1`, the server's engine fed a Tesla API answer a second while the rebuild runs). ms a
log of the decoding:

| 23,690 logs of the owner's shape | full rebuild | logs/s | decoding, ms a log | read | samples | now | windows | syncs |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| before | 38.2 s | 620 | 1.6 | 0.0 | 1.1 | 0.1 | 0.2 | 1,674 |
| before, the cache missed | 111.9 s | 212 | 4.7 | 0.0 | 4.1 | 0.1 | 0.2 | |
| before, sync 5 ms | 43.7 s | 542 | 1.7 | 0.0 | 1.1 | 0.1 | 0.2 | 1,674 |
| before, live, sync 5 ms | 61.1 s | 388 | 1.7 | 0.0 | 1.0 | 0.1 | 0.3 | 2,350 |
| the day before held | 12.0 s | 1,974 | 0.5 | 0.0 | 0.1 | 0.1 | 0.2 | |
| the day before held, sync 5 ms | 18.5 s | 1,281 | 0.7 | 0.0 | 0.1 | 0.1 | 0.2 | 993 |
| the day before held, live, sync 5 ms | 31.1 s | 762 | 0.7 | 0.0 | 0.1 | 0.1 | 0.3 | 1,971 |

(With the live input the full rebuild's end takes longer, before and after alike: the answers that came meanwhile
are built into the shadow's history before its switch.) Within a day: 740 → 3,600 logs/s at its start, 690 → 3,000
at its end. On the owner's server the samples should fall from 4.9 ms to about the 0.1 here times their ratio, with
or without the cache missing (an estimate: their Rebuild speed line will say). What is left of a log's own work is
about 0.3 ms: four small records looked for in the store for every log (the car's GPS layout twice, its own GPS's
note and its owner), the rest in memory. The syncs are the day ends' writes, about 50 a day of logs, and the switch.

Rebuild speed's stage `samples` now reads "working out their samples" (`ui/shared/fullrebuild.js`): its time is a
log's samples worked out and merged with those around it, and their write once a day.

## A GPS layout change a day at a time

Status (2026-11-26). The owner applied a GPS layout and its rebuild read "5.5 logs/s · most of the time: rebuilding
the timeline around them (45 %)", some 75 minutes for about 24,800 logs. A layout change is not a full rebuild: it
is the narrow rebuild of the car's positions (`Engine::redo_positions`, `What::POSITIONS`), done in place on the
history in use, which decoded every log whose positions come from the Screenmate's own GPS frames (all of a car in
sentry mode's) again and rebuilt the window it changes after each one, beside the API inputs. None of the full
rebuild's speedups reached it. The other rebuilds of a car in place go that way too (a rebuild of a car or a period,
a CAN key's logs given to another car, imported rows moved): they decode every log and keep a window per log beside
an API input; a source order change decodes nothing and rebuilds every window once.

**Not as a full rebuild.** A full rebuild of the car (by day, its records held, beside the history in use) would do
it in about a minute, but it gives another history than the one built in place: beside the API inputs, the first
state of the made-up car's CAN history is the TeslaMate import's "asleep" in place and a live "unknown" from the full
rebuild (a full rebuild with no layout change gives the same difference, so it is the full rebuild's, older than
this), and the car's newest values keep the position of the layout before. So the narrow rebuild stays, and goes
faster.

**What changed** (`engine::Options::positions_by_day`, `redo_positions` in `crates/engine/src/jobs.rs`). Its logs
go a day (UTC) at a time: the car's lock is taken for the day's logs, and their records, samples, newest values and
firmware notes are held in memory as a full rebuild by day holds them, but only the car's (`records::Hold::of`,
`Engine::hold_car`: another car's are written as they always are, and one car holds at a time), and written before
the lock goes; the windows the day's logs changed are then rebuilt once. Every other writer of the car's records (a
log that arrives, the APIs' samples) takes the car's lock, so nothing is held but the day's logs' own, and a live
input of the car waits for the day's logs (a second or two for a day in sentry mode here). A kill in the middle of a day
leaves that day as it was and the change noted; the start does it again.

**Proven the same** (`crates/sentry-mate/src/window_batch.rs`,
`a_gps_layout_change_by_day_gives_the_history_a_window_per_log_gives`): the same made-up logs (with the
Screenmate's GPS frames) through an engine with a window per log and one by day, a car in sentry mode beside every
input and a car alone, a layout that moves every position, then the DBC's own put back: everything stored compared
after each, ids and the engine's records included. In the suite two days (288 logs: 288 windows against 2; 310 alone:
310 against 7); by hand (`-- --ignored`) three days of the owner's shape beside an import back 60 days and every
API, five usual days beside them and seven alone.

**Results** (`PERF_LOGS=23690 cargo test --release -p sentry-mate measure_owner_layout_change -- --ignored
--nocapture`, the seeded folder of "A full rebuild in the owner's shape", the DBC's own layout set, so every log is
decoded again and the positions come out the same; `PERF_POSITIONS_BY_DAY=0` for before, stopped after 300 s;
release build, this container's 4 cores):

| a layout change, 23,690 logs of the owner's shape | a window per log | by day |
|---|---:|---:|
| logs/s | 21.9 | 465 |
| the whole change | about 18 minutes (6,585 logs in 300 s) | 50.9 s |
| windows rebuilt | one per log | 23 |
| ms a log: read, samples, now, windows, all | 0.7, 2.4, 2.3, 27.3, 41.6 | 0.6, 0.9, 0.1, 0.1, 1.2 |

On the owner's server, at the ratio of their 5.5 logs/s to 21.9 here, some 115 logs/s: about 4 minutes for 24,800
logs where it was 75 (an estimate; their Rebuild speed line will say). Data health's unknown time and chain gaps,
read every 5 s while it ran, stayed at none here on both (this made-up history has neither); chain gaps come from
the signed chains of the car's keys, which no rebuild changes.

## A GPS layout fit on the other cores

Status (2026-11-26). On the owner's server a fit ("Find GPS layout", the last 30 days) read "Waiting (2 %)" for as
long as a rebuild ran: a fit and a rebuild read the same stored logs, so the fit waits between two of its logs while
a full rebuild or a rebuild job runs, a GPS layout change's included (above, "A GPS layout fit and a rebuild don't
run at once"), sleeping a second between looks. It took no CPU then: the server's load meanwhile was the rebuild's.
Alone, the fit read its logs one after the other on one core (each opened, unsealed, unpacked and its lines read for
the Screenmate's 0x04F frames), nearly all of its time.

**What changed** (`gps_fit::read_frames`). The logs are read on the other cores (as many threads as a rebuild reads
ahead with: the cores but one, eight at most), at most four a thread ahead of the log taken in order, and handed on
in the logs' order, so what the fit finds is the same. While the fit waits for a rebuild, its readers stop at the
logs ahead. `frames_read_on_several_threads_come_in_the_order_of_the_logs`: the frames of 41 logs (one not stored)
read on four threads and on one, the same in the same order, and a stop ends the reading there. On Data health the
fit's headline says what it waits for ("Waiting for the full rebuild to end (2 % done)", `ui/shared/gpsfit.js`).

**Results** (`PERF_LOGS=23690 cargo test --release -p sentry-mate measure_owner_gps_fit -- --ignored --nocapture`,
the seeded folder of "A full rebuild in the owner's shape", 30 days, nothing else running; this container's 4 cores,
so 3 readers; the outcome written by both, `PERF_FIT_OUT`, byte for byte the same):

| a GPS layout fit of 30 days, 23,690 logs | one by one | on the other cores |
|---|---:|---:|
| the fit | 14.3 s | 5.6 s |
| reading the logs | 13.4 s (1,767 logs/s) | 4.8 s (4,981 logs/s) |
| the positions, the fitting | 0.5 s, 0.3 s | 0.5 s, 0.3 s |

On the owner's server, with 8 readers, the logs should read some six times as fast as before (an estimate). Not
done: reading only the frames a fit needs out of a log (its xz is unpacked whole either way), and keeping each log's
frames for the next fit.

**Later (2026-12-08).** On the owner's 32-core server a fit read some 40,000 logs at about 15 logs/s with the server
at a fifth of one core, far below the made-up runs above. What the made-up runs don't have, and the code did per log
on the one thread that takes the logs in order: its progress told (three updates of the fit's record) and a look
whether a rebuild runs, which made a view of every rebuild job since the server started (`Engine::jobs`, each with
its passed-over logs written out), and the reader threads each opening the same day pack at once at every new day
(packed days: the seeded folder above has none). Now: the progress is told at most four times a second (where the fit
also waits for a rebuild), the rebuild look reads the jobs' status only (`Engine::job_running`), a day pack is
opened by one thread while the others reading its day wait for it (`ingest::store`, also for a rebuild's readers;
`threads_reading_a_packed_day_at_once_open_its_pack_once`), and the fit reads on every core but one, 32 at most,
16 logs a thread ahead (what waits is only GPS frames) but only in the day pack of the log taken in order and the
next (`PACKS_AHEAD`): a window over more days than the store keeps opened would push out a pack another reader
still needs and open it again. The store keeps four opened packs (was two: 128 MB at most), so the fit's two and
those of the server's other readers (a rebuild, an upload checked) don't push each other's out.
`readers_over_packed_days_open_each_pack_once`: 3 logs of each of 8 or more packed days read on 1, 4 and 32 threads,
the same frames in the same order, each pack opened once, and the readers never in more than two days ahead (with
the window over every day, 32 threads had opened 9 packs before the first log was handed on).

**The cause is still a guess.** None of the above is shown to be what held the owner's fit back: work done once a
log on the in-order thread would keep that thread near a whole core busy, not idle at a fifth of one, so the server
was more likely waiting on storage (a pack read and unsealed again and again, or slow disk reads). Not measured:
`PERF_LOGS=23690 PERF_OWNER_DATA=DIR PERF_PACK=1 measure_owner_gps_fit` (it now packs the finished days first and
says how often a day pack was opened during the fit), before and after. The one try (2026-12-08, an 8-CPU, 6 GB
container) never reached the fit: seeding the 23,690 logs took 29 min and their first decode 39 min, the container
at 6 % to 25 % CPU the whole time, and the history import after it was killed at the 6 GB cap. A run on a machine
with more memory, and the owner's own `pack_opens` and disk wait while a fit runs, would tell.

## A full rebuild gives the history built as the data came

Status (2026-11-27). Found while proving the GPS layout change (above): beside the API inputs, a full rebuild gave
another history than the one built as the data came. Its first CAN state was a live "unknown" from midnight of the
API's first day to its first answer (where the TeslaMate import says asleep), the engine's record of the car had the
first and newest data of its logs alone, and the car's Now stayed the one worked out with the old decoding (after a
GPS layout change, a position of the old layout). A rebuild of the car in place gave the full rebuild's history, so it
was the rebuilding that differed, not the shadow. Over five days beside the APIs, the car's last state also ran on
to midnight of the API's last day in a rebuild, and to its newest data as it came.

**Which is right.** The history built as the data came: a window is built from where an input's data begins, and the
hours before an input's first answer have no data of it, so nothing worked out from it belongs there (the import's
state shows). A rebuild marked the API's days whole (`Engine::api_span` from the start of its first day), so its
window began at midnight and made those hours unknown.

**What changed.**

- `Engine::api_span` runs from where the first stored span of any API input begins to where the last one ends, not
  from the start of its first day to the end of its last (where the last state was drawn on to midnight).
- The switch of a full rebuild works the car's first and newest data out from the shadow's (its logs') and the API
  inputs' own stored spans, never from the bounds the history in use had (a log stamped far off and taken out since
  would stay in them, and a source order change would walk every day between), and gives the car the Now its new
  history worked out, unless a newer one came meanwhile (`Db::set_now` keeps the newer).
- A GPS layout set while a full rebuild runs is noted again at its switch and done after it: the shadow decoded its
  logs with the layout of its start, and the switch takes the note away with the old history's
  (`a_gps_layout_set_during_a_full_rebuild_is_kept_at_its_switch`). The layouts are compared under the car's lock,
  after the switch, where a layout's own note is taken; a change still noted when the run switches (its own rebuild
  let go, or still settling) is noted again too, so a position of the old layout does not stay in the Now. It is noted
  at a later generation than the history in use had, so a job that began with that one does not take it away when it
  ends (`a_full_rebuild_gives_the_car_the_now_of_its_new_history`), and the look at the car the switch asks for leaves
  the positions to the job it starts (they were decoded twice).


**Proven** (`crates/sentry-mate/src/window_batch.rs`): `a_full_rebuild_gives_the_history_built_as_the_data_came`
(the same logs and inputs through two engines, one then rebuilt in full: everything stored the same, ids included; a
car in sentry mode beside every input, and alone, and the first beside a record of the history in use given first and
newest data far off; by hand three days of the owner's shape beside an import back 60
days and every API, five usual days beside them, seven alone), and `a_full_rebuild_gives_the_car_the_now_of_its_new_history`
(a layout set and its own rebuild let go, then a full rebuild, against the layout's rebuild: the summary too). The
comparisons of a GPS layout change and of the full rebuild by day pass with it.

## The live fast path's merges at 64 cars and more

**What was slow.** Under the soak's chaos at 64 cars and more, the cars' live values on the Overview were seconds
behind. Each merge of the fast path into a car's Now holds the car's Now lock while it writes when and from where the
Now's values came (`now_at`, `now_from`: two sealed records, each a file written, synced and renamed, its folder
synced) and stores the Now (`Db::set_now`, a commit of the fleet's journal, which every car shares); an input's
values no CAN message carries are kept under that lock too. A log the fast path did not read (its queue full) had
its Now stored by the car's lane, but sent only after the log's window was rebuilt, and a rebuild of the car
running holds that send back to one a second.

**What changed.**

- `/system/health`'s `engine.live.merge` counts where the merges' time goes (`{ n, total_us, max_us }` each): the Now
  lock's wait, the Now's times written, the Now stored, off-CAN values kept (null, with the rest of `engine`, for an
  account that does not see every car).
- A record of the Now's times is written only when it changed: stored as it is already (and no hold of the car's
  records on, whose own write is left as it is), nothing is written. Most merges move the times and not the inputs
  they came from, so they write one record, not two. Both in one record would be one write always, but another
  format on disk (an older server could not read it back after a downgrade), for little more: it is left out. The
  very Now stored already is no commit of the fleet (`Db::set_now`; it returns once what is stored is as safe as a
  write would have left it): the lane's merge of a log the fast path merged first writes nothing.
- A Now the lane's (or a worker's) merge changed is sent at once by the car's sending thread, as the fast path's is
  (`engine.live.sent_by_log`), not only after the window's rebuild.
- Of an input's value sets waiting in the fast path's queue (values beside its samples, values no CAN message
  carries), those a newer set of the same input makes no difference to are passed over
  (`engine.live.items_passed_over`), by the rule the pipeline's queue keeps them by: each set is kept whole by its
  merge, so the newest stands, save for the first and the last set of a run naming the same software version, whose
  times are noted. An input's samples are never passed over: their merge keeps the newest value of each field it
  has, and an input that sends one value at a time (local TeslaMate) has each value in one piece only, and what the
  Now does (driving, charging) is worked out after each merge.
- A log the car's lane decoded before the fast path read it (the fast path behind) is not decoded again by the fast
  path: the lane keeps what it read (the samples, at most 32 logs'), and the fast path merges that
  (`engine.live.logs_reused`), as before into the stored Now even while a rebuild's day holds the car's.
- Nothing is held in memory to be written later: a merge's Now and its times are on disk when it returns, as before.

**Proven** (`crates/engine`): `the_fast_path_s_merges_count_where_their_time_went`,
`a_now_s_times_as_stored_already_are_not_written_again`, `a_merge_that_changes_nothing_writes_nothing`,
`a_now_the_lane_stored_is_sent_before_its_window_is_rebuilt`,
`a_value_set_a_newer_one_waiting_stands_for_is_passed_over`, `value_sets_passed_over_store_what_merging_each_would`,
`the_fast_path_behind_the_lane_merges_what_the_lane_read`;
`crates/db`:
`the_stats_count_the_fleet_commits_and_syncs`.

## The live fast path's merges at 256 cars

**What was slow.** At 256 cars the soak's live values were 8 to 14 s behind and falling further: a merge's write of
the Now's times took 2 to 4 s on average and up to 20 s (347 ms at 64 cars), the machine's CPU mostly idle. Every
car's write of those records (`now_at`, `now_from`), and a rebuild's write of them from its hold, took one lock of
the whole process, held through the look at what is stored and the write with its two syncs: each car's merge waited
for every other car's syncs, one after the other.

**What changed.**

- That lock is one per record: the key/value store's own (`Kv::lock_record`), 64 locks a store, a record's the
  stripe its writes take too (two records that share one share the other, and wait for each other once, not twice;
  another store's records never share them). What it keeps is as before, per record: the live path's look at what is
  stored and its write are one, and a hold's write of a record and the live path's write of it never cross (the
  hold writes only what it still holds, under the record's lock). Nothing ever held two of these locks at once (a
  merge writes its two records one after the other, a hold its records one by one), so they need no order.
- The live path's write of a record the store has as it is already is left out while a hold of the car's records is
  on too: the held copy is replaced as before, nothing is written (the hold writes it later as it holds it).
- `engine.live.merge.through_wait` counts, of `now_times`, the waits for locks: those records' own, and the store's
  around their writes (`Kv::put_waited`: a compaction taking records into a bundle, a write of a key that shares the
  stripe). What is left is the look at what is stored and the writes.

**Proven** (`crates/engine`): `many_cars_now_times_are_written_through_at_once` (64 cars' writes on a disk slowed to
100 ms a write take under a third of the 6.4 s they would one after the other),
`many_cars_fast_path_merges_on_a_slow_disk_run_at_once` (the same through the engine's whole merge, 32 cars),
`a_holds_write_and_a_live_write_of_the_same_record_never_cross`,
`a_now_s_times_as_stored_already_are_not_written_again`,
`a_holds_write_never_puts_an_older_now_over_the_live_one`,
`the_live_paths_now_times_written_during_a_holds_last_write_are_kept`,
`the_fast_path_s_merges_count_where_their_time_went`.

## Restarts and open cars at 256 cars

**What was slow.** With 256 cars, the pages' p99 rose to 30 to 41 s after each graceful restart, and the db opened
about 1850 cars and read about 3700 tables again a minute.

- A stop closed the web port, and with it the live stream and the forwarding of the engine's events, before it told
  the engine to stop: the Nows the live fast path merged and stored in between reached no page, and a page that came
  back could only read each car's Now again (about a second each under load).
- The start handed the new logs a stop left in the cars' lanes back to them, and sent each car's stored Now, only
  after its look at the stored CAN keys and its listing of the fleet: 26 to 32 s into the start.
- At most 64 cars were kept open: every car's lane, send and the Overview's tick opened a car another had just
  dropped. Each table read again checked the car's summary through a write of the fleet, which takes the fleet
  writers' lock, waits while a backup or a shadow's copy holds the fleet, and waits for that car's newest change
  still waiting for its sync.

**What changed.**

- A stop tells the engine it is stopping first, while the web port still answers (writes refused, `503
  restarting`): the live fast path takes and merges no new data, no lane takes a new log, and the merges and logs
  under way end, each sending the Now it stored (a car's sending thread makes a send asked for before it goes). The
  stop waits up to 5 s for them (`site::EngineRun::quiet`, `Engine::live_sends_end`), the forwarding then passes on
  what the engine sent and the streams take it (`site::Forward::finish`, up to 2 s), and only then does the web port
  close. The engine's whole wait stays as long as before, but for the forwarding's: it is given at least 250 ms
  even when the engine's steps used the whole wait, so a stop can take up to that much longer. Every stop (a move's
  and an import's switch too) now waits for the cars' Now sends asked for or under way as it waits for the engine's
  writers, before the data folder may change: a car's sending thread makes a send asked for before it goes, and it
  reads the car's store. During the quiet step, a request whose work needs the history's writer is
  refused as `503 stopping` (with `Retry-After`), as writes are refused as `503 restarting`; plain reads still
  answer. What was not merged stays stored, and the next start hands it back first.
- The start hands the cars' new logs back, and sends each car's stored Now, first of all its work, over the fleet's
  car ids read at once; the cars that take keys no car claimed in the look at the stored keys then (made for them,
  or already there: a token naming the car, the only car of the same VIN) get the same in a second pass.
- The db keeps up to 1024 cars open by default (`max_open_cars`), so its 256 MiB of open tables (a car's about
  120 KB) is the limit that counts. A table read again checks the car's summary against the fleet as the disk holds
  it, and writes the fleet only when they differ (a table whose files are gone while the summary counts rows is
  still reported damaged, from that read). `/system/health` shows `db.cars_opened_last_min` and
  `db.tables_read_last_min` (for an account that sees every car, as the rest of `db`).
- An open table keeps its journal file open, so 1024 open cars can hold up to 4096 files (4 journals a car). The
  server raises its soft limit of open files to the hard limit at start, and the db keeps at most an eighth of that
  limit in cars open, 8 files a car: twice the 4 a car's tables hold, the rest for sockets and logs (never
  fewer than 16): under a service's default 1024 that it could not raise, 128 cars. Health shows `db.max_open_cars`,
  `db.open_files` and `db.open_files_limit`.
- The cache of open cars keeps a running total of its bytes, so a use of a car checks the limits without adding up
  every open car under the cache's lock; it looks for a car to drop only when over a limit.

**Proven**: `a_table_check_that_agrees_skips_a_pending_change_of_its_car` and
`a_lost_table_is_damaged_without_a_write_of_the_fleet` (`crates/db/tests/fleet_sync.rs`),
`per_minute_counts_the_last_sixty_seconds`, `the_running_total_is_the_open_cars_bytes` and
`open_cars_fit_the_open_files_limit` (`crates/db`), `a_stop_passes_on_a_now_sent_while_the_engine_stops`
(`crates/sentry-mate`, the stop's order end to end), `a_send_asked_for_before_a_stop_is_still_made`
(`crates/engine`, the live fast path), `a_restart_hands_the_logs_in_flight_back_before_the_look_at_the_keys`
(`crates/engine/tests/live_during_rebuild.rs`).

## Live readings stored without the day read back

**What was slow.** Each batch an API input sends (a record a second while the Tesla API streams, local TeslaMate's as
they come) was merged with what is stored in its time, read from the db first. The day being written has a journal,
so the read opened its snapshot and up to 255 entries, unpacked and decoded the day whole; the copy kept of it was no
help, as the reading before had just written the day. The answer was nearly always empty, or the same second.

**What changed.** The engine keeps in memory, per car and input, the newest second stored in the day it last wrote and
what the day's files were then (`Engine::put_api_samples`, `tesla_in.rs`). A batch of the same day that begins at that
second or after it is stored without the read: only that second can be stored in its time, and the batch replaces it.
Everything else reads as before: the first batch after a start, a late one, one over midnight or on another day, one
after a failed write, and any batch once something else wrote the day (its files are others then). TeslaFi's are always
read. Nothing is written differently, and nothing more is lost in a power cut. A debug build reads the day each time and
checks that nothing is stored after the second it knows.

**How it is measured.** `cargo test --release -p sentry-mate measure_live_readings -- --ignored --nocapture`
(`crates/sentry-mate/src/perf_engine.rs`): 3,600 readings a second apart onto a day that holds two hours of a drive,
with the read before each and without; it prints the time and the CPU time of a reading both ways, and checks that both
store the same points. Measured: 28.5 to 2.05 ms of CPU time a reading.

**Proven** (`crates/engine/src/tesla_in.rs`): `readings_stored_without_a_read_leave_the_points_a_read_before_each_leaves`,
`only_readings_going_on_from_the_newest_stored_are_not_read_first`,
`points_stored_by_something_else_are_never_written_over_unread`,
`a_failed_write_has_the_next_reading_read_what_is_stored`.

## A week's chart keeps its finished days

**What was slow.** A series is summed from parts kept per UTC day only when its buckets are whole hours (30 days and
more). A week has shorter ones: 15 minutes on the Overview (720 points), 10 on the Trip page (1500). So each opening,
and each reload after a log, read every sample of the seven days again, one day after another.

**What changed** (`FineDay` in `crates/engine/src/query/series.rs`). With buckets of 5 minutes to half an hour, `source=all`,
no quantiles and at most 8 fields, the days the period holds whole are kept too: per bucket and field asked for the
count, sum, lowest, highest and last value, and where the values came from. They are in memory alone (`Keep::Memory` in
`query/dayparts.rs`: within the 256 MB of the groups of parts, about 18 KB a day for 4 fields at 15 minutes), so nothing
more is written and a restart makes them again. The stamp is the hourly parts' and two things more: the order of the
car's inputs, and the files of the three days before (the local TeslaMate's battery % may have been carried from
there). A day made while one of its settings changed is not kept.
A log of today makes today and yesterday again, no other day. The days cut by the ends of the period are read
each time, as before. The answer is the same to the byte.

**How it is measured.** `measure_pages` and the budget test have the two charts over seven whole days and from 6 h into a
day to 14 h into another. `PERF_DATA=DIR cargo test --release -p sentry-mate measure_week_chart -- --ignored --nocapture`
times them in the engine alone, with nothing new and with a live sample stored before each call; it uses nothing the
build before lacks, so `perf.rs` copied there gives the times before on the same folder. Measured: about
690 ms to between 2 and 160 with nothing new, and about 720 to between 155 and 320 with a sample stored before each call.

**Proven** (`crates/engine/src/query/dayparts.rs`): `a_week_in_short_buckets_is_the_same_with_its_days_kept`,
`a_sample_written_makes_only_the_days_around_it_again`, `a_changed_choice_changes_a_week_in_short_buckets`,
`a_part_made_while_a_setting_changed_is_not_kept`.

## A long list comes back as it was left

**What was slow.** Drives and Charges loaded on with "Show more" came back with 25 rows, newest first, on Back, and
Charges also each time it was built again live; the reader pressed "Show more" again to find the place. Timeline kept
its length when it was built again live, with one read of 50 entries after another, and lost it on Back.

**What changed.** The router notes each list's rows and order as its page is left or built again (`takeLists` in
`core/router.js`, in memory only, the last 20 addresses with their period and filters), and the page's first read asks for
as many at once (`leftList` in `core/first-reads.js`): 500 at most, 200 on a phone for a table on Back. The reads after
it are of the usual size (`pager`'s `first` in `ui/shared/api.js`).

**How it is measured.** `node ui/tools/perf/measure.js --pages drives,charges,timeline --back` (`--back 5`: Timeline with
300 entries): the time from Back until the row that was opened is where it was, the reads of the list and the long tasks.
The server's side: `cargo test --release -p sentry-mate measure_a_long_timeline -- --ignored --nocapture`, one read of
300 entries against six of 50. Measured: 61 ms in one read against 88 in six, the same entries; the round trips
saved on a phone away from home were not timed. On the slow phone the row is back after 0.65 s (Drives) and 0.73 s
(Timeline), and the page is ready 0.25 to 0.3 s later than the short page was before: kept, as it shows the place left.
Charges was not timed (too few made-up rows).

## The phone's bars before the scripts

**What was slow.** On a slow phone's first visit nothing was on screen until all of `app.css` was in, and then two empty
bars until the core's modules had loaded and run: they build the top bar and the dock.

**What changed.** `index.html` draws the phone's top bar and dock itself, to look at only, and links two style sheets:
`first.css` in its head (the fonts, and a copy of the parts of `app.css` the empty page and the bars need, written by
`ui/tools/first-css.js`) and `app.css` at the end of its body, where the first paint does not wait for it. `core/frame.js` puts
the real bars in place of the drawn ones as before, and nothing moves. A page's own style sheet now goes behind `app.css`
wherever that stands, so which rule wins is as before. `boot.js` says before the first paint whether the page has a period
(the dock is higher then). A computer sees the empty frame sooner and nothing else new; a browser not known to be signed in
sees the empty bars, as before. The drawn bars keep the "not connected" sign's room but do not show it. An uploaded pack
whose own page links `app.css` alone gets `first.css` linked before it by the server (`link_first_css` in
`crates/web/src/packs/index.rs`), so its text keeps the fonts. Until the scripts are in, a tap on the drawn dock does nothing. Firefox may still wait for
`app.css`: it holds the first paint for every style sheet it has met by then.

**How it is measured.** `ui/tools/perf/measure.js --warm-pause 6000` with the build before and this one in the same run
(`perf/README.txt`): `fcp_ms` cold and warm, and `view_ready_ms`. By the model (180 KB/s, 150 ms a request) the first paint
of a first visit comes 0.5 to 0.7 s sooner and the view is ready about 30 ms later. Measured, 11 pages, twice:
the first paint of a first visit 1835 to 1249 ms and the view ready 2455 to 2448 (the Overview alone 2845 to 3123); of a
reload 183 to 152 and 619 to 606. A computer: no change beyond the runs' own. `app.css` is packed without the part
`first.css` holds: with both copies the view was ready 88 ms later.

**Proven**: `ui/tools/first-paint.test.js`, `ui/tools/first-css.test.js`, `ui/tools/boot-files.test.js`.

## The drives list, an import's span and the newest % stored

**What was slow.** `drives?limit=50` marks the gaps of every drive of the period, for its summary. Since f93af30e it reads,
for each drive the logs do not cover, the seconds of SMO and of each API of the drive, so that the list says what the
drive's page says. Each of those reads decoded a whole day, for one drive at a time, and made a whole sample of every row
for one speed nobody looked at. The settings and the firmware history made whole samples of an import's first and last day
for two times. The local TeslaMate's newest % before a chart was looked for in steps of hours that decoded the same days
again.

**What changed.** A read that names no field gives the times alone (`decode_fields`). A read of some fields uses one sample
for all its rows. The drives list reads a day of a stream once for all the drives of that day; nothing is held after the
answer (`Seconds` in `query/drives.rs`). An import's span is read from the times. The newest % is read a day at a time, its
column alone. `summary=0` on the drives list (`docs/ui-api.md`) stops after the page asked for: Trip's oldest and last three
drives and Software's drives before and after an update ask that way.

**How it is measured.** The timed reads of `crates/sentry-mate/src/perf.rs`, before and after in the same run. Measured
on the long history, warm, on a GitHub machine with 4 cores: `drives?limit=50` 446 to 412 ms, three drives with
`summary=0` 17, the settings 35 to 4, a one-day chart 153 to 114. The list came under its 250 ms only with "The map's
tracks in less memory" below, which reads less of each day: 401 to 248 in a run of its own.

**Proven**: `query/drives/list_tests.rs`, `query/provisional_tests.rs`, and the tests next to the code in `points.rs`,
`fleet.rs` and `tesla_in.rs`.

## The speed bands of finished days made a day at a time

**What was slow.** `/cars/{car}/drive-stats` worked out each drive's time in each speed band by itself, one drive after
the other on one thread, and each reading decoded the drive's whole day: a day of four drives was decoded four times.

**What changed** (`crates/engine/src/query/drive_bands.rs`). The drives are listed first and their bands got afterwards. The
drives of a finished UTC day (what they are read from ends before the newest day with samples) are one part of
`query/dayparts.rs`: made in the process's few places, with one reading of the speeds per source for the drives of SMO or
an import alone. The drives an API read too are read one by one as before, but in the places. A part has every shown drive
that starts that day, so a period that cuts the day and the places left out use the same one. Its stamp is each drive's
(its bounds and inputs, the files round it, the order of the inputs, the Tesla API's seconds left out) and what the bands
are counted by. The newest days' drives are read and kept one by one, as before, in memory. The answer is the same to
the byte.

The parts are kept on disk too (`Keep::StoredWhile`: one small sealed record a day with drives, the times and no
positions), so after a restart only the newest days are read. A car that is driving writes none: a day gets its record
once it is finished. The background pass asks for the year after the statistics, so the first opening after an update
finds the days made.

**How it is measured.** `measure_pages` has the call over 30 days (the page's own period) and then over a year. The year
finds the 30 days' parts made, so the two together are what a year alone takes. Measured on the long history, 4 cores,
in ms:

| | before | parts in memory | kept on disk too |
|---|---|---|---|
| The first start on the folder | 10,609 | 717 + 5,665 | 16 + 43 |
| After a restart | 6,472 | 535 + 5,407 | 7 + 16 |
| Warm | 15 | 7 + 17 | 7 + 17 |

The background pass had made the days before the call came. It has a price once, on a folder never worked on before:
there the first `drives?limit=50` of the same run took 5,285 ms, against 1,274 with the parts in memory alone (1,371
before). After a restart it did not (882 and 880). Why was not looked into; the pass still at work beside it is likely.

**Proven**: `the_days_give_what_each_drive_by_itself_gives`, `a_changed_day_is_made_again_and_changes_the_answer`,
`an_overlap_choice_changes_its_day_alone`, `each_number_of_the_stamp_counts`,
`an_engine_with_another_hold_time_makes_the_days_again`, `a_cancelled_answer_ends_before_its_next_day`,
`a_damaged_day_fails_only_the_periods_that_need_it` (`crates/engine/src/query/drive_bands.rs`),
`a_pass_keeps_the_speed_bands_of_finished_days` (`crates/engine/src/warm.rs`) and
`a_finished_days_speed_bands_are_made_once_and_serve_every_period`
(`crates/engine/tests/drives_kept.rs`).

## The signals list in one page, and Places in fewer steps

**What was slow.** Health and Signals over time read the whole list of signals in pages of 500, one after another, and the
server decodes the newest log again for each. Places asked in four steps: the cars and suggestions, then the drives of all
places and the stops, then the drives per car, then its table.

**What changed.** `/signals/latest` alone takes a `limit` up to 5000, and the two pages ask for the list in one
(`allSignals` in `core/signals.js`); its CSV is read in one page too. Places asks for all that needs no other answer at
once, with its table's first page read ahead (`warmTable` in `core/table.js`); only the drives per car wait. All cars is the
second page whose files load on idle.

**How it is measured.** `measure_pages` has `/signals/latest` with a limit of 5000 and of 500, and the reads of Trip,
Places, Travel, Software, All cars and Logs it lacked; `ui/tools/perf/measure.js --pages all` opens every page. Measured
on the slow phone, `page_ms` of Places: a first visit 2764 to 2497, a reload 1040 to 785, a return visit 1129 to 865.
The list in one page gains nothing where the newest log has 500 signals or fewer, as in the made-up cars: 2 ms either
way on the server, Signals over time 2591 to 2586.

**Proven**: `live_values_series_and_signals_of_a_decoded_day` in `crates/web/tests/now_timeline.rs`, `ui/tools/reads-ahead.test.js`,
`ui/tools/page-faults.test.js`, `ui/tools/perf-pages.test.js`.

## Trip and the Wall Connector report ask for all they know at the start

**What was slow.** Trip's two tables were asked for once every other answer was in, and the Wall
Connector report waited for the list of cars, which only fills a menu.

**What changed.** The tables' first pages go out beside the page's first reads (`warmTable` in `core/table.js`), and the
report beside the cars.

**How it is measured.** `ui/tools/perf/measure.js --pages trip,wall-connector-report` with the build before and this
one. On the slow phone Trip is ready 98 to 110 ms sooner and the report 98 (its first view 170). Travel was tried too: it
gained nothing and was taken out again.

**Proven**: `ui/tools/reads-ahead.test.js`.

## The map's tracks in less memory

**What was large.** A drive's track decoded every day it touches whole, a sample taking well over a kilobyte in memory, and
each of the up to four places `/tracks` works in kept the last 12 days it decoded, and 6 of an import beside them, counted in
days whatever they held. A year of drives, which Travel opens on, filled them.

**What changed.** A read of points decodes only the rows it is asked for (`decode_windows` in
`crates/db/src/segment/columns.rs`). Every row is still walked and checked, and the order is checked on the times, so a damaged
day is the same error whatever part of it is read. `db::keeping_days` is told the times its work will read (each drive's, with
the inputs' margins around it) and keeps those rows alone, 48 MB a place, the days used longest ago let go first and the
newest always kept. The import's gap filling in `/tracks` reads through the same windows and keeps no days of its own
(`Gaps::for_kept_windows`). The look back for the local TeslaMate's battery % stops once it has found it: it went on through
two days before every drive for a usable %, which no stored sample keeps. The answers are the same.

**The days kept opened** (`db/src/plain.rs`) now have memory of their exact size: unpacking reserves more than it fills, which
was kept and not counted. Their limit is worked out again once a minute also when nobody reads. Nothing is let go for its age.

**How it is measured.**
`PERF_DATA=DIR cargo test --release -p sentry-mate measure_tracks_of_a_year -- --ignored --nocapture` asks for a year's
tracks and nothing else, in a process of its own each round: the time, the most memory held (`VmHWM`) and a key of the
answer. It uses nothing the build before lacks, so `perf.rs` and `perf_engine.rs` copied there give the figures before
on the same folder. Measured, a year of 1,291 drives, six rounds of each build on 4 cores: the most memory 791 to 821 MB
before and 367 to 374 now, in the same time (12.4 to 12.7 s, both), the same key. In the run over all the pages' calls
the most memory went from 1,096 to 704 MB, and what reads parts of days got quicker, warm: a year's tracks 3,277 to
2,656 ms, the drives list 401 to 248, Trip 110 to 68, a week's chart from inside a day 160 to 110.

**Proven**: `a_part_decoded_is_the_whole_decoded_and_cut`, `points_out_of_order_are_refused_whatever_part_is_asked_for`,
`days_kept_are_decoded_once_and_only_in_their_windows`, `days_kept_are_limited_by_bytes_and_the_newest_always_stays` and
`opened_days_are_kept_at_their_exact_size` (`crates/db/src/segment/mod.rs`),
`a_cache_nobody_reads_from_shrinks_with_the_memory_free` (`crates/db/src/plain.rs`),
`filling_in_kept_windows_reads_the_same_and_keeps_no_day` (`crates/engine/src/query/gapfill.rs`),
`the_maps_tracks_are_the_drives_own_whatever_part_of_their_days_is_read` (`crates/engine/tests/drives_kept.rs`).

## The drives list makes only its page's rows

**What was slow.** `drives?limit=50` made the row of every drive of the period on each opening, for its summary alone: its
gaps from the records and the seconds of its inputs, what an import fills in, its places, its purpose. The same rows without
the summary (`summary=0`) come from the few drives of the page.

**What changed** (`crates/engine/src/query/drives.rs`). A summary adds up five figures of a drive (its distance, energy and
what that rests on, time and consumption), and each is on the stored drive (`Figures`, which the row shows too): none
rests on a log, a gap, a place, a setting or an import's filling, which gives no distance and no energy. So a list sorted by
start takes its page as `summary=0` does (`page_by_start`) and its summary from the stored drives (`summed`), which the db
holds in memory: in the order the rows were summed in, and rounded as they are, so the sums are the same to the last bit.
Nothing is kept from one answer to the next, in memory or on disk, so no figure can be stale, and a new log or a drive going
on costs nothing more. Lists by another sort, or with a filter that looks at the row (`places`, `q`, `min_distance_km`,
`min_avg_kph`, `flags`), and the CSV make every row as before; the source, the period and the hill-corrected basis do not need
to. The page reads the car's list of record days once, not once a drive.

A day of samples that cannot be read costs the list its own readings alone, never a page of it.

**How it is measured.** The timed reads of `crates/sentry-mate/src/perf.rs`: `drives?limit=50` beside
`drives?sort=start&dir=desc&limit=3&summary=0`, before and after in the same run. Not measured yet: if the summary still
takes most of the answer, sums kept for each finished day are the next step.

**Proven**: `query/drives/list_tests.rs` (every page against the pass over every row, after each change of the drives, the
settings, the places, an import and an overlap choice; `the_summary_makes_no_row` counts the rows made) and
`query/provisional_tests.rs` (a drive under way).

## Disk, memory and the download: four parts

The speed rounds had looked at time. This went through what the server keeps on disk, what it holds in memory and what
is sent, in four parts:

1. **A long day's sidecars go into its pack** though its logs don't all fit
   ([storage](storage.md#a-long-days-sidecars)). Measured (`day_pack_disk`, a made-up day of 700 logs of 233 KB): 1,403
   files to 560, 167.07 to 164.32 MB on the disk (1.6 %). A sidecar read cold takes 1.32 ms, where its own file took
   0.01, and a page of 50 logs 5.19 instead of 3.97. Packing the day takes 357 ms, once, and the next pass over it 2.4
   ms. The gain is the files: a disk of small files is slow to copy, move and back up.
2. **The map's tracks**: the section above, less than half the memory.
3. **A download is no longer held in the browser's memory.** The service worker copied every answer to look whether to
   keep it, so an export was held whole beside the one being saved. It now decides from the answer's headers, before the
   copy. A test downloads 500 MiB in Chromium and looks at its memory (`ui/shared/tests/worker-browser.test.js`).
4. **A smaller image.** The sources a bundle replaces have no packed copies in the program any more, and no file has a
   gzip one: such a copy is made the first time a browser asks for it. Measured, amd64, with the other parts in the same
   build: the program 87.9 to 84.1 MB, and compressed, as it is sent, 37.0 to 33.1 MB.

**Tried and left out:**
- **mimalloc's settings** (three rounds of each on the made-up cars, medians). As it is, the server rests at 417 MB and
  reaches 1,082. Giving memory back at once rests at 330 and reaches 745, but the pages are 88 % slower cold and logs
  take 30 % longer. Without huge pages it rests at 333, with the pages 24 % slower cold. The other settings, each by
  itself, changed nothing beyond the runs' own.
- **Packed relocations** in the program: 83.7 to 81.1 MB, but only 0.39 MB less to download.

## The rounds of 2026-12-21 together

| Round | What | Where |
|---|---|---|
| 1 | Return visits, page changes, the first load after an update | [Delivery](#return-visits-page-changes-and-the-first-load-after-an-update-2026-12-21) |
| 2 | The first visit, and what the figures count | [Round 2](#round-2-the-first-visit-and-what-the-figures-count-2026-12-21) |
| 3 | Fewer steps before a page is ready | [Round 3](#round-3-fewer-steps-before-a-page-is-ready-2026-12-21) |
| 4 | The first page's reads leave without its module | [Round 4](#round-4-the-first-pages-reads-leave-without-its-module-2026-12-21) |
| 5 | Fewer steps on All cars, a charge and the Overview; less work per frame of a log | [Round 5](#round-5-fewer-steps-on-all-cars-a-charge-and-the-overview-2026-12-21) |
| 6 | The bars before the scripts, lists on Back, a week's chart, live readings; then the server's slowest answers | from [Live readings stored without the day read back](#live-readings-stored-without-the-day-read-back) to [The drives list makes only its page's rows](#the-drives-list-makes-only-its-pages-rows) |

Each table compares a build with the one before it, on one machine in one run. The machines differ, so the gains of two
rounds can not be added up.

**The second half of round 6 on the pages** (the build with the bars and lists against the one with the server's
answers, means in ms, a slow phone; the eleven pages of the rounds before | eleven others: All cars, a charge, Trip,
Travel, Places, Data health, Signals over time, Software, Logs, Efficiency, the Wall Connector report):

| | eleven pages | eleven others |
|---|---|---|
| First visit, view ready | 2517 to 2502 | 2591 to 2530 |
| Reload, view ready | 778 to 727 | 967 to 918 |
| Return visit, view ready | 825 to 795 | 1055 to 991 |

Places, Trip and the Wall Connector report gain most of the second column. The other eleven pages were not timed again
on a computer; these gain nothing there that shows (first visit 359 to 355, reload 208 to 212).

**Tried in it, three or four times each on the slow phone:** the pixel snap leaves out the cells of the heat maps on a
phone (185 to 150 ms on a first visit of Charges, 173 to 123 on a reload): kept. The map made a frame after its library
ran (longest task 230 to 227) and the chart library fetched on idle (729 to 710 to a car's page) gained too little and
are out again.

### Measured against the version before

This version against the one in use before it (made-up data, both on the same GitHub machine, one after the other).

| Server, a long history | Before | This version |
|---|---:|---:|
| `drive-stats`, first call after a restart | 5,363 ms | 9 ms |
| `drives?limit=50`, warm | 358 ms | 81 ms |
| A week of series from inside a day, warm | 178 ms | 107 ms |
| A year of series, the first time ever | 1,133 ms | 9,331 ms |
| From the first call to the end of the series page, the first time ever | 25.4 s | 25.1 s |

The year of series is work that moved: before, `drive-stats` held its page for 9 s, and the background made the year's
hours meanwhile. The sum is the same.

| Pages, 30 days of data, mean of 11 pages | Before | This version |
|---|---:|---:|
| Phone, first visit: first paint | 1,266 ms | 1,275 ms |
| Phone, first visit: usable | 9,127 ms | 9,333 ms |
| Phone, later visits: usable | 1,175 ms | 1,167 ms |
| Phone, to another page | 451 ms | 455 ms |
| Computer, to another page | 90 ms | 92 ms |

The pages are no faster here, and a phone's first visit is about 2 % slower. Reading car logs, a full rebuild and the
server's memory are the same within what two runs differ.
