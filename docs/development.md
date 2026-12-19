# Development

[← Back to the README](../README.md)

- [Toolchain](#toolchain)
- [The gates](#the-gates)
- [CI and the published image](#ci-and-the-published-image)
- [Checking an image you built](#checking-an-image-you-built)
- [Running your own build](#running-your-own-build)
- [After the first publish](#after-the-first-publish)
- [Pure Rust](#pure-rust)
- [Previewing the UI packs](#previewing-the-ui-packs)
- [Crates](#crates)
- [Layout](#layout)

## Toolchain

Rust 1.88 or newer (`rust-version`: the locked `time` and `sha2` crates need 1.88), edition 2024. `unsafe` is
forbidden in every crate here, and clippy denies `unwrap`.

Building the image needs a clone, internet for the Rust build image and crates, and about 3 GB of free disk.

## The gates

```bash
cargo fmt --all --check
```

```bash
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p sentry-mate --all-targets --features dev-seed --locked -- -D warnings
```

The second checks the hidden `dev seed` command, which only a build with the `dev-seed` feature has (made-up cars
for development: `cargo run -p sentry-mate --features dev-seed -- --data DIR --keys DIR dev seed --days 3 --light`,
into a data folder of its own). Then `serve` with the same `--data` and `--keys` decodes the made-up logs and shows
them on the web port (`--web-port`, 10101); the setup code for the first admin is in the log and in the keys folder's
`SETUP-CODE.txt`. The end-to-end test (`crates/sentry-mate/src/e2e.rs`) does the same in-process: seed, `serve` on
free ports, setup, the cars, drives and charges, and the built-in pack with its CSP.

```bash
cargo test --workspace --locked
```

That is the **fast set**: every unit test and the quick integration tests (cargo runs one test binary at a time). It
still takes each main feature end to end at least
once: logs uploaded, checked and decoded into a drive and a charge on the web API (one made-up light day), sign-in and
accounts, places, the TeslaMate, TeslaFi and CAN imports, the Tesla API client against its fake server, moving and the export
file, the certificate, the server settings and MQTT, and the packs served. CI runs it in four parts on four machines
at once, each part a plain `cargo test`; run one part locally the same way:

```bash
cargo test --locked -p web
cargo test --locked -p synth -p engine -p moving
cargo test --locked -p import -p places -p sentry-mate -p accounts -p timeline
cargo test --locked --workspace --exclude web --exclude synth --exclude engine --exclude moving \
  --exclude import --exclude places --exclude sentry-mate --exclude accounts --exclude timeline
```

The **full set** adds the slow tests, marked `#[ignore = "slow: full tests (cargo test -- --include-ignored)"]`:
the tests that each decode several days of made-up logs through the whole engine at opt-level 0 (reports, places,
charges, battery, settings, drives, the system pages; 3 to 6 minutes each on CI's 4 cores), the long move, the
2,000-car upload and database, and the big CAN export imported in bounded memory. They take most of half an hour more:

```bash
cargo test --workspace --locked -- --include-ignored --skip measure_ --skip perf_
```

(`--skip measure_` leaves out the measurements, which are for a `--release` run by hand: the two in
`crates/db/tests/compression.rs` and the pages' times on a year of made-up history in `crates/sentry-mate/src/perf.rs`.
`--skip perf_` leaves out the pages' time budget, which only means something in a release build:
`cargo test --release --locked -p sentry-mate perf_ -- --ignored --nocapture`, about 6 minutes; the Full tests workflow
runs it after the rest. How the pages are timed: [`docs/plans/performance.md`](plans/performance.md).) Only the slow ones: `cargo test --workspace --locked -- --ignored`. One file's, for example:
`cargo test --workspace --locked --test places -- --include-ignored`. A test that takes more than about 20 seconds
on 4 cores belongs in the full set; a feature whose only tests are slow gets a small fast one too (no logs, or one
light day).

## CI and the published image

CI is [`.github/workflows/image.yml`](../.github/workflows/image.yml). It runs on a push to `main` that changes code
(a push that changes only `README.md`, `docs/` or `truenas/` runs nothing), and by hand (*Actions → Image → Run
workflow*). The owner's limit is 5 minutes for the whole run.
First the gates (above), once: the fast set in its parts (on several machines: `web` on two, `engine` and `sentry-mate`
on three), and `cargo fmt` with clippy (both commands) beside them on a machine of its own. Each part builds its test
binaries once and
[`.github/run-tests.py`](../.github/run-tests.py) runs them as many at a time as the machine has cores, with the doc
tests beside them; the log ends with the slowest binaries. The binaries whose tests hold the engine to a wall-clock bar
(`live_during_rebuild`, `full_rebuild_stops`, `pipeline`: a car's Now within 2 s while a full rebuild works, a car lock
the test holds that must outlast the logs it sends) never run beside others: they run alone after them, and the two
rebuild ones each on a machine of their own (`--only`, `--skip`). The `engine` part also runs `engine`'s own unit tests
and `tesla_input` alone (`--alone pipeline,engine,tesla_input`): beside three other binaries, 16 test threads on 4
cores, their timing tests failed one by one (runs 47724134647, 47732042696, 47737957046). Beside three other
binaries on 4 cores
`live_during_rebuild` took 548 s and its bars failed one by one (run 47462181843); alone on 4 cores it takes 120 to
170 s. The bars are the same as on a developer's machine. `sentry-mate`'s own test binary took 22 minutes on its one
machine (run 47596715308, almost all of it the `window_batch` rebuild proofs), so its tests are dealt out one by one
to three (`--part K/3 --by-test sentry-mate`, by the times in run-tests.py's `TEST_SECS`), with `accounts` beside
them. No test is left out or run twice: each part runs the binary once with its own tests by their whole names and
fails when its summary counts other than those, and `crates/sentry-mate/tests/repo_hygiene.rs` checks that the
matrix has every part of each split once, with the same arguments, and that the `--only` parts and the `--skip` part
beside them name the same binaries. The parts that test the same packages share one compile cache
(`Swatinem/rust-cache`), which runs on `main` write, also when a test failed (a failed test does not spoil the
compiled dependencies); a branch run by hand only reads it.

What is known about that limit, from the Image workflow's runs (ubuntu-latest, 4 cores):

- Run 24 took 7.5 minutes. The tests: about a minute to build each part's workspace crates (the dependencies come
  from GitHub's cache, `Swatinem/rust-cache`, one per part, written only by runs on `main`), then the test binaries one
  after another: 300 s for `web` (of which `web/tests/firmware.rs`, 190 s, is now in the full set), 34 s for
  `moving`, 16 s for `sentry-mate`, 164 s for every other crate together. So the fast set is now in four parts of
  45 to 105 s of tests each, parted by those times.
- The image: in the Docker build every workspace crate was built again each run (the dependencies were a cached
  layer): 4.5 minutes on arm64, 6 on amd64 (with full LTO and one codegen unit 9, so the release profile in
  `Cargo.toml` has neither). Now `.github/build-binary.sh` builds the binary on each arch's runner, in the
  Dockerfile's own pinned Rust image with the Dockerfile's command, with its build folder (`target/` and the downloaded
  crates) kept per arch as an artifact of `main`'s last run (14 days), so a push builds again only the crates it changed and
  those that use them, and those incremental (measured on 4 cores: a change to `web` or `engine` 20 to 40 s, where
  `web` and `sentry-mate` alone took 3.5 minutes without). The image is then made from the Dockerfile with that binary in place of its two build stages
  (`build-contexts: binary=`); a plain `docker build .` still builds them. The first run after a change of the Rust
  image or with no kept folder builds everything once.
- Everything else takes about 80 seconds (the jobs starting, the image check about 20 s, the push by digest under
  10 s, the tags about 15 s).
- Runs 78 to 80 took 7.5 to 10.5 minutes again, with half an hour and more from a push to `latest` while pushes
  came every few minutes (a newer push cancelled the running build). Three causes, found with the build's
  `--timings` and the logs:
  - The kept build folder was dropped every other run. rustc leaves a crate's previous incremental session beside
    the new one (it removes it only at that crate's next build), so the folder kept two of each crate built: 2.9 GB
    after run 77, 3.9 GB after run 78, past the 3 GB limit, and run 79 built everything from nothing (8 minutes per
    arch, dependencies too). `build-binary.sh` now keeps only each crate's newest session (1.2 of 1.7 GB on a test
    folder); the kept folder stayed at 2.2 GB (`target/`) and 0.2 GB (cargo's home) over runs 81 to 88.
  - The build number, commit and date were read with `option_env!` in the `release` crate, which `web` uses, so
    `release`, `web` and `sentry-mate` were built again for every new number. The binary reads them now and hands
    them to `web`: a new number alone builds again only `sentry-mate` (8 s on 4 cores, measured with a kept folder).
  - The tests ran their binaries one at a time: `web` 5.1 minutes (about 2 to build, 3 of tests, `audit_log` 46 s
    and `charges` 35 s the slowest). Now several at a time, and `web` on two machines (`--part 1/2`, `--part 2/2`:
    the binaries dealt out by their times in run 85, `--slow` in `image.yml`).
  A newer push to `main` now waits for the running build instead of cancelling it, so every build that starts
  moves `latest` and keeps its folder. The other causes looked at made no difference: the UI bundle keeps its
  sources' times (its folder too), so it does not build `web` again by itself; the Rust image, its toolchain path
  and `RUSTFLAGS` are the same each run; the dependencies are not built again with a kept folder.
- Measured on the throwaway branch `ci-speed` (runs by hand; for this only, it kept and read a build folder of its
  own, so each push built on the one before, as on `main`). From the run's start to the last tag:

  | Run | What changed since the kept build | Binary build (amd64 / arm64) | Slowest units | Slowest tests job | Whole run |
  |---|---|---|---|---|---|
  | 81 | `web`'s builder, `release`, the binary (this change) | 193 / 196 s | web 116 s, sentry-mate 54 s | tests (web) 3.4 min | 4.8 min |
  | 83 | `engine`: a log line | 52 / 52 s | | tests (import) 4.2 min (the doc tests built the libraries again) | 4.5 min |
  | 84 | `web`: a log line | 65 / 85 s | web 32 s, sentry-mate 13 s | tests (import) 3.3 min | 3.4 min |
  | 85 | `ui/packs`: one file | 88 / 94 s | | tests (web) 3.6 min | 4.1 min |
  | 88 | all of the above with `web` on two machines, and `engine`: a log line | 88 / 51 s | web 47 s, engine 19 s, sentry-mate 15 s (amd64, from run 84's folder); sentry-mate 18 s, engine 15 s (arm64) | tests (web 2) 3.3 min, tests (import) 3.2 min | 3.7 min |

  Main's run 80 took 7.1 minutes (an incremental build of 5 minutes: 83 files changed). The builds of the image
  jobs (`build`) end at 2.5 to 3.3 minutes now; the tests decide the run. Not taken: a Docker layer cache (the image's
  build takes 4 s: two layers), an npm cache (`npm ci` takes 2 s), `actions/cache` in place of the kept artifact
  (its download and unpack take 30 to 40 s and the build job is no longer the slowest), sccache or a cache of the
  workspace crates for the tests (a change to `engine` or `web` builds most of them again anyway), merging the two
  clippy commands (the one without `dev-seed` checks the binary as released; clippy ends at about 2.5 minutes, before
  the tests).

The times of each job are on the run's page (*Actions → Image*).

The full set runs in [`.github/workflows/full-tests.yml`](../.github/workflows/full-tests.yml): every Monday and by
hand (*Actions → Full tests → Run workflow*). It publishes nothing; a failure there shows on the Actions page.

At the same time it builds the image for amd64 and arm64, each on a machine of its kind. It checks each one with
[`.github/check-image.sh`](../.github/check-image.sh), as 1000:1000 and as TrueNAS's 568:568: folders it can't keep
are refused (root's, not mounted, the keys inside the data, the same folder at both), no capabilities, a read-only
root, healthy, TLS 1.3 only, the recovery key file, a token made with `docker exec`, a clean stop, and the same
certificate after a restart. Only when all of that passed does it publish both as one image,
`ghcr.io/skittles-fivem/sentry-mate`, tagged `latest`, `build-N` (the workflow's run number) and `sha-<commit>`.
`latest` is tagged last, and only forward: the publish job reads the build number in the label of the image `latest`
is on right before it tags, and a run whose number is lower (an older run started again after a newer one published,
which GitHub's concurrency does not hold back) gets its `build-N` and `sha-` tags but leaves `latest` where it is, with
a warning and a line in the run's summary. If it cannot read what `latest` is on, the job fails and `latest` stays as
it is: run the job again. Only runs created from the commit that added this check on are guarded: GitHub starts a run
again with the workflow file of that run's own commit, so a run created before it (run 196 and any other run from
before it) still has the old tag step and would move `latest` back. Do not re-run those; a rule that also held for
them would have to live outside the workflow file (a tag protection or ruleset, or a separate promote workflow that
alone may push `latest`). The binary in it is built by `.github/build-binary.sh` with the build folder of `main`'s last
run (above); a plain `docker build .` builds the dependencies in a layer of their own (the `manifests` stage of the
Dockerfile builds them from the Cargo files alone), then the workspace's own crates.
A run by hand for another branch gets the branch's name as its tag, never `latest` or a
`build-N`.

`cargo deny`, `cargo audit` and fuzzing in CI are planned.

## Checking an image you built

Check an image you built yourself the same way. The check needs docker, curl and openssl, and sudo when not run as
root. It uses port 10100 on 127.0.0.1 (`CHECK_PORT` picks another, for a server that runs Sentry Mate already):

```bash
docker build -t sentry-mate:check .
```

```bash
.github/check-image.sh sentry-mate:check
```

```bash
.github/check-image.sh sentry-mate:check 568
```

## Running your own build

A local build shows no build number in `--version`. To run your own build instead of the published one, turn on the
OPTIONAL `build: .` line in `docker-compose.yml` (in a clone) and start it with `docker compose up -d --build`. Your
build takes the published image's name. A later `docker compose pull` puts the published image back.

To update it: `git pull`, then `docker compose up -d --build`. The build leaves out `data/`, `keys/` and `.env`
(`.dockerignore`).

## After the first publish

The repo owner, once. GitHub makes a new package private. Until it is public, every pull fails with `denied`, on
Docker Compose and on TrueNAS. Make it public once: on GitHub, *Packages → sentry-mate → Package settings → Change
visibility → Public*. Then check that it pulls without a login:

```bash
docker pull ghcr.io/skittles-fivem/sentry-mate:latest
```

## The soak run

`soak` runs the real `sentry-mate serve` for a long time and looks for whatever makes a car's Overview stop
updating. It starts the server on a fresh data folder and free localhost ports, sets it up as an owner does (the first
admin from the setup code, the cars from a made-up TeslaMate backup, each car's CAN Bridge given an upload token from
its own page), then:

- every car's made-up CAN Bridge (`synth`) uploads a log a minute over the upload port as its minute ends, and a
  quarter of the cars (at most 8) also stream live frames (`/api/can/live`: load only, the live view feeds the
  Stream Deck, not a car's Now);
- the chaos fires every heavy action through the HTTP API at random and overlapping: full rebuilds (started, paused,
  put off, resumed, cancelled), rebuilds of a period, the drives table repaired, GPS layouts set and fitted, spare CAN
  keys assigned, moved and taken away, a key made preferred, the source order and the server's time zone changed,
  years of made-up TeslaMate history and TeslaFi months imported into a car, Sentry Six Manager CAN exports imported,
  the storage compacted, the heavy reads; and the server is restarted now and then (SIGTERM or SIGKILL);
- it reads `/api/v1/events` as the Overview page does, and as the page does each time that stream opens (again,
  after a restart say) it waits up to 10 s for the stream's opening `now` events and its `nows` event: once `nows`
  came, complete or not, it reads `GET /api/v1/cars/{car}/now` only of the cars the stream sent no `now` of, as the
  page reads no more (a car whose opening Now is stale stays stalled, as it stays on the page; a stream not complete
  still sends the Nows it has as it opens, and a car it had none of gets its Now only with the car's next change);
  when none came in time, it reads every car's once, 8 at a time (`report.json`'s `stream.rest_nows`). A log is shown once a `now` of its car, on
  the stream or from that read, brings values from the car with an `at_ms` at its newest sample: values new against
  the Now the stream had (the one before, for a stream opened again), never the Now's whole newest time, which can be
  a log's before (a log due later whose values are older), and each `now` by its own values, even ones older than a
  `now` before brought. The browser's page says only its whole Now's newest time: a draw shows a log by a time newer
  than any it drew before, or once the server took the log (or the stream carried it) by the draw. A car whose oldest
  unshown data is older than `--threshold-secs` (5 s) is a **stall**, and a report of its own is written at once
  (`stalls/stall-NNNN-<car>.json`: `/system/health` with what holds each car and the live stats, the car's REST Now
  and health, the full rebuild, the chaos running, the server's log, the car's Now as this stream built it,
  `stream_now`, and when its latest `now` came, `stream_now_seen_ms`, null when this stream has sent none yet), again
  every minute while it lasts, and its `stall` gets its `ended_ms` once the run saw it end (written off the watcher's
  tick, and once more as the run ends). The car's live values (its bridge's live stream) are not in it: a signed-in
  read has them only in `GET /cars/{car}/now` with the car's Overview live switch on, which the soak leaves off (they
  would be in the Now it measures), and a Stream Deck link's reads are formatted stats, capped a minute, from a link
  that would replace any other. Its `verdict` says whether the REST Now had the data (the live stream did not carry
  it) or was behind too; the stream's state (the SMO time of its latest `now` of the car that brought values from the
  car; REST reads set none of the stream's fields) is read before the REST reads and after them, and a stream that
  caught up while they were out is named in the verdict (which came first is then not known). A REST Now with the
  log's values from the car whose own `at_ms` is over 30 s older than the log was read half-written (`data: /now read
  mid-merge`). A REST read reset or closed within 50 ms of going out was `refused` (the server dropped it as it came;
  not `unknown`), one whose connection was refused outside a restart is `not listening`, and one that failed here
  (its source address, say) is `unknown: ... never sent` (`rest_now_error` in the capture). The REST Now and the
  stream are judged against the log the stall waits on as the capture begins (`waits_on`): a stall goes on with the
  car's next log while that one is late too, and is `ended` only once the run saw it end.
- the browser watcher (on unless `--no-browser`; `--browser` is still taken, from older command lines) has the
  Overview of the first `--browser-cars` (4) cars open in headless Chromium (Playwright, `NODE_PATH`), at any number
  of cars, and measures the page's drawing of each log (`summary."page_ms (due to drawn)"`, each watched car's
  `page`). The run checks for `node` and Playwright before it starts the server and stops at once without them (exit
  2: install them or give `--no-browser`): it was an opt-in once, and a 256-car run without it reported `page_ms`
  `n 0` and passed. A run of 5 minutes or more whose watcher measured no draw at all fails (exit 3). The pages connect
  through a relay from an address of their own (127.0.0.5): Chromium cannot choose its source address, and on
  127.0.0.1 the pages shared the server's 32 connections per address with the run's own client. A line of the watcher
  it cannot read is kept as a watch error of its car and fails the run, as a page exception does.
- the captures take 16 slots at most, and one car's at a time (a car's next waits its turn; a stall wanted again
  while its capture waits is still one capture). Each slot's 4 reads come from a loopback address of its own
  (127.0.0.10 on, `source_address` in the capture): the server takes 32 connections from one address and drops the
  rest unanswered, which 16 captures from one address went over. A capture is written once `/system/health` and the
  car's REST Now answered; the car's health and the full rebuild get 5 s, and the connections row it shows
  (`overview_row`, with `overview_row_read_ms`) is the one the 15 s look at `/integrations/overview` read, never a
  read of the whole page of its own. None starts while the server is being restarted. One whose read the server was
  not there to answer (refused, reset or closed) while it was down for a restart (its window and 2 s, or the one
  under way), when the restart began within 5 s of the reads going out, is that restart's (`down: ...` verdict, never
  `unknown`; its `held_by` is `/system/health`'s when that answered) and is taken again once it is back. A read that
  got no answer in time (`timed_out` in the capture) is never a restart's: captures start only once the server
  listens, so it is a server that took the read and did not answer, and a read out longer than 5 s when a restart
  began had got no answer before it; both stay `unknown`, as does no answer outside a restart that was neither
  `refused` nor `not listening`. A capture whose stall ended before it began is
  left out (the stall's verdict, if it had none yet, is `ended ... (none taken)`; one that had only a `down: ...`
  verdict gets `ended ... before it could be captured again (... restart n; none taken)`), and one that waited over
  30 s for its slot is late: a repeat is left out (the next minute's comes), a stall's first is taken all the same,
  marked `late` with `waited_for_slot_ms`. `report.json`'s `summary.captures` counts them (`late`, `late_left_out`,
  `ended_left_out`, `server_down`), and each minute's line the late ones.
- the lists probe reads the list of cars (`GET /api/v1/cars?limit=50`, the Cars page's first page) and the attention
  list (`GET /api/v1/fleet/attention`) every 10 s, one read at a time from an address of its own (127.0.0.3, its own
  session), from the history's settle on (a backlog of logs once left these lists unanswered for over a minute). Each
  minute's p50, p99 and max go to `summary.log` (`lists ...` lines) and the whole run's to `report.json` (`lists`, by
  path and by minute; `summary.lists_ms`). A read over 2 s, unanswered or not `2xx` fails the run (exit 3) unless it
  overlapped a restart's window (from its start until `--restart-grace-secs` after the server listened again) or a
  host freeze.
- the page-load probe (on unless `--no-browser`) times page loads as a person who just opened the site sees them,
  every 60 s from the history's settle on (started before the run waits for it, ended and joined before the server's
  last stop). Each round signs in on the real sign-in page as the run's admin in a fresh browser context (no cache,
  no cookies, service workers blocked), going on to a light page (Display and units) once signed in, not to All
  cars. Then each page opens in a context of its own with only the session's cookie, so every one is fully cold (its
  code, styles and fonts fetched as well as its reads): the All cars page (`/`), and there a click on to another
  car's Overview (`overview_in_app`: an in-app step, the code in, the car's reads not), then one car's Overview
  (`/cars/<car>`) and that car's Drives page (`/cars/<car>/drives`), the cars taken in turn from the run's cars (the
  in-app step's half the cars on). The round's session is ended at its end (`DELETE /api/v1/session`): the server
  keeps 50 sessions an account and ends the least recently used one for a new one, which would be the run's own
  (the captures'); `page_load.sign_out_failed` counts those the server did not end. Its connections come through a
  relay from an address of its own (127.0.0.4, at most 16 at once, under the server's 32). A page counts as **drawn**
  once `<html data-ready>` is its page id (`fleet`, `car`, `drives`): the router sets it once the page called
  `ctx.ready()` after its first render with data (All cars: the fleet summary, the attention list and the car list's
  first page; Overview: the car's Now and settings, the period's charts and today; Drives: its list) and the fonts it
  uses are in; the Overview's map, set up after that once in view, is not waited for. A page that says `error:<id>`
  or `sign-in` instead is a failed load, and so is one drawn with a part it says "could not be loaded", an exception
  in the page, an `/api/` answer of 400 or more (but a 401 before signing in) or a request of the site that failed
  (not one cut off) while it is timed: a page draws its error panels and still says it is ready. What goes wrong in
  the 2 s a page stays open after it was drawn is kept apart (`page_load.after_drawn`: `n` and the first 100) and
  fails nothing. Sign-in is timed from the navigation to `/sign-in` until the app left it signed in (the form drawn,
  filled and sent). Each is timed from its navigation's start (the in-app step's from its click), at most 60 s. Each
  minute's p50, p99 and max per page go to `summary.log` (`page load <minute>: sign_in n ... p50 ... ms p99 ... ms
  max ... ms, k failed, all_cars ..., overview_in_app ..., overview ..., car_drives ...`; the settle's minutes say
  `page load <minute> (settle): ...`) and the whole run's to `report.json`: `page_load` (`max_ms`, `drawn_when` for
  each page, `pages.<page>` of the measured run with `n`, `p50`, `p99`, `max`, `failed`, `failed_excused` and the
  first 100 `failed_counted` loads, `settle_pages.<page>` of the settle with the first 20 failed as
  `failed_first`, and `minutes`, each with its `phase`) and `summary.page_load_ms` (the `pages`). A load of the
  measured run slower than `--max-page-load-ms` (5000), failed or timed out fails the run (exit 3) unless it
  overlapped a restart's window or a host freeze, as a lists read is excused; so does a run of 5 minutes or more
  whose probe made no load in its measured run. The settle's loads fail nothing: the history is being digested
  then. A round the browser did not finish (it ended, took over 7 minutes or said a line not read) counts each page
  it did not report as a failed load (the next round waits for it: a hung round is a gap of up to 7 minutes with one
  failed load a page); a sign-in that failed leaves that round's pages unopened. `report.json`'s `browsing` says
  whether the browser ran (its `options` show `browser`, the old opt-in, false on a default run).

It prints a summary a minute and writes `report.json`; it exits 1 when a car stalled outside a restart's grace
(`--restart-grace-secs`) and outside a host freeze (a watcher tick over 5 s, with 30 s of lead; see `report.json`'s
`host_freezes`), 3 when none did but another check failed, for example: the run measured too little (too few logs taken,
too little full-rebuild work, the history not digested when it began after a full settle: see below), a car went too
long with no log taken, the list of cars or the attention list was slow (the lists probe above), a cold page load was
slow or failed (the page-load probe above), the browser measured no page draw or load at all, the car back from days
away (`--return-after-mins`) was not digested, a restart was too slow or needed the kill, a stall a restart excuses
whose log the server took before it listened again ended only after its car's next log was due (the first due after that
log and 5 s, the threshold, or more after the server listened again from the restart that left it; a page stall has 2 s
more): the log the stop left was shown by the car's next upload, not by the server's start (a stall whose log was taken
only once the server was back, or never, left nothing in a lane and is the grace's alone), a page threw, a heavy chaos
kind never ended well, or the connections page fell behind a car's uploads (a row behind after a kill that began after
the car's last upload is excused until the kill's grace ends: a kill loses the bridge contacts the server had not saved
yet, and the car's next upload puts the row right; a graceful restart saves them as it stops, so a row behind after one
is behind). `report.json`'s `checks.failures` names each one. It exits 0 when none of that, 2 when the run failed.
Upload latency (a log due to taken) is given whole (`upload_ms (due to taken)`), for the logs whose upload overlapped no
restart (`upload_ms outside restarts (due to taken)`), and for each restart from when the server listened again
(`restarts[].uploads_after_back_ms`): a bridge tries an unreachable server again every second, so a log due while it was
down waits out the down window, which is not the server queueing it. The stream's delivery is measured apart from the
server's lag: each `now` on the live stream says when the server sent it (`sent_ms`), and the time from that to its
arrival here (the soak runs on the server's machine: one clock) goes to each minute's line in `summary.log` (`delivery n
... p50 ... ms p99 ... ms max ... ms`; `n 0` against a server that sends no `sent_ms`) and to `report.json`
(`summary."delivery_ms (server sent to seen)"` for the run, `delivery_minutes` `[{ minute, n, p50, p99, max }]` for each
minute). A log's latency (due to shown) less its upload and that delivery is the server's own time from taking the log
to sending its Now.

Short legs (15 minutes, say) are judged by their own length:

- **The settle.** The run waits at most `--settle-mins` (30) for the history to be digested. The history still queued
  after the default (or a longer settle) fails the run as before. After a shorter settle it is a note instead (`history
  still queued after N s ...`, in `notes` and `summary.settle.note`; `summary.settle.check` is `backlog (a note)`) that
  gives the digest time the server's pace gives (`summary.settle.expected_digest_ms`: the time waited and what was still
  queued at the rate it decoded; not known when nothing was decoded): the early minutes are measured with the backlog,
  and each minute's line says `history backlog N queued` until a look finds it digested
  (`summary.settle.backlog_minutes`, `backlog_cleared_minute`). The minutes are kept a whole minute apart from the run's
  start, so that look does not stretch them.
- **The full rebuild.** `--min-full-rebuild-mins` defaults to a third of `--minutes`, at most 10 (5 for a 15-minute
  leg); the flag still sets it (`summary.min_full_rebuild_mins`).
- **An import a restart cut off.** The server resumes a cut CAN import on its own as it starts, but only one it finds
  still `importing` (its status's `resumes` one more), and puts another back to `ready`, which the chaos starts again;
  such an import ends `ok` (the notes say how many times it was resumed). A `failed` status is final, so an import that
  failed within a restart's stop (its `finished_ms` from 5 s before the restart began until 15 s after the server
  listened again, or during one under way) is labelled, not rescued: it fails at once as `cut off by restart N and not
  resumed (resumed K times before)`. One still importing at the end is `stopped:still running at the end`, as before.

Restarts and the bench are reported more closely:

- **What ended a stall.** Each stall records what ended it (`ended_by`: `stream`, `stream_opening`, `rest_sweep` or
  `page_draw`) and when
  the server took the log that did (`taken_ms`); a stall that ended in a restart's window (from its start until the
  grace after the server listened again) is labelled by it (`restart_window`, `ended_in_restart_window_by`):
  `rest_sweep` (the REST sweep as the stream opened again read the Now), `stream_opening` (one of the Nows the stream
  sent as it opened again, before its `nows` event), `lane_requeue` (the log was taken before the server listened
  again and its Now came on the stream later: the start handed back the log the stop left), `stream` (a log
  taken once the server was back), `stream_before_down` (the old process's stream, before the server listened again)
  or `page_draw`. A stall that ran on past the window is not labelled (the check of the car's next log grades it).
  `summary.restart_stalls_ended_by` counts each.
- **The REST sweeps.** Each sweep of `GET /cars/{car}/now` as the stream opened (again) is in `report.json`'s
  `rest_sweeps`: `started_ms`, `ended_ms` (`cut_off` when the stream dropped again or the run ended first), `took_ms`,
  `cars`, `reads`, `errors`, `stalls_ended`, `after_restart` and the time per read (`read_ms`: `mean`, `p50`, `p99`,
  `max`).
- **How each reopen recovered.** `report.json`'s `stream_reopens` counts the stream's openings that recovered by
  `nows_complete` and `nows_incomplete` (the opening `now` events, then REST reads only of the cars not among them;
  the `nows` event said complete or not) and by `sweep` (no `nows` in time, every car read: `why` is `no_nows`),
  those `cut_off` before every car's Now was in, and their `took_ms` (`p50`, `max`: from the opening to the last Now
  in, per way); `each` lists every opening with `opening_nows`,
  `nows_after_ms`, `rest_cars`, `rest_sweep` (its index in `rest_sweeps`, null when nothing was read) and `took_ms`.
- **The server process.** A record of the server's health names the process it came from: each stall capture's
  `server` (`process_started_ms`, `uptime_ms` from this run's spawn of it, the server's own `server_uptime_ms`,
  `restarts_before`, `restarting`) beside its `system_health`, the settle's lines (`settling (server up N s, K restarts
  before)`) and `summary.settle.server`.
- **The bench's CPU.** `/proc` is read every 2 s for the soak's own process (its threads; not the children it reaped,
  which would be the server's) and every process descended from it outside the server's subtree (node and Chromium):
  each minute's line says `cpu soak N % browsers M % (K processes)` (shares of one core) beside its latency, and
  `report.json`'s `cpu_minutes` has `{ minute, soak_cpu_pct, browsers_cpu_pct, browser_processes, shown, shown_p50_ms,
  shown_p99_ms }`. A process that ended since the last look loses its last 2 s at most. The first look only sets where
  each process counts from, so what the soak and its browsers (the page-load probe's, started before the settle) used
  before it is not put in minute 1; a browser first seen later counts from its start.

The same `--seed` makes the same cars, logs and chaos choices. Build both in release (the server's speed is what is
measured) and run it in WSL with a memory cap:

```bash
cargo build --release -p sentry-mate -p soak
TZ=UTC crates/soak/run-soak.sh /root/soak-runs/s1.out \
  systemd-run --scope -p MemoryMax=10G -p MemorySwapMax=0 target/release/soak --cars 16 --minutes 120 --seed 1 --out /root/soak-runs/s1
```

`run-soak.sh` shows the soak's output, keeps it in the log file it is given and exits with the soak's own code (a plain
`soak ... | tee file` exits 0 whatever the soak gave): launch soaks through it so a failed or stalled run is not read
as a pass.

`--cars 64` or `256` for a bigger fleet (the bridges share at most 16 upload connections: the upload port takes 32
per address), `--no-chaos`, `--no-restarts`, `--restart-every-mins`, `--chaos-every-secs`, `--import-days` (730),
`--teslafi-months` (24) and `--live-cars` change the load. Everything it makes is made up (cars in the open sea,
`FAKE` VINs, keys from a public seed): use it on its own data folder only, as it makes one.

## Pure Rust

The aim is pure Rust. Today only `aws-lc-rs` (used by rustls and rcgen for TLS) and `ring` (named by rumqttc, not used) build C code. Check that nothing else
does:

```bash
cargo tree -e normal,build -i cc --depth 1
```

## Previewing the UI packs

The packs ([`ui/README.md`](../ui/README.md)) are built into the server and served on its web port. To work on them
without a server, the dev API server answers all of `/api/v1` on made-up data
([`ui/devserver/README.md`](../ui/devserver/README.md)):

```bash
python3 ui/devserver/serve.py --pack ui/packs/instrument --port 8000
```

Then open `http://127.0.0.1:8000/`. The pages load map tiles from `tile.openstreetmap.org`.
Instrument is the one built-in pack. The other designs (Logbook, Horizon, Console, Pebble, Manager) are archived in
`ui/archived` and not built, served or tested; [`ui/archived/README.md`](../ui/archived/README.md) says how to bring
one back.

Before a pack change goes in, check its pages ([`ui/tools/README.md`](../ui/tools/README.md)): the normal check at
`1440x900,390x844`, `--pixel` at `1440x900,3840x2160,390x844@3`, `--stable` at `1440x900,390x844`, and `--jumps`
(every page loaded and scrolled through on two iPhones in WebKit, a phone in Chromium and a desktop:
`npx playwright install webkit` once for WebKit).

The stability rule (the owner's): a page you are on must not jump around, and nothing may show up, go away and
come back while live updates arrive. A refresh keeps what is on screen until the new data is there (no loading
text, spinner or empty state in between), a block that fills in later has its room from the start, and a value
changes its text in place. `--stable` stays on each page for 30 s while the dev server sends live values and list
changes, and fails a page whose layout shifts (more than 0.01), whose blocks move, or whose elements come and go.

```bash
node ui/tools/check.js --pack instrument --stable --sizes 1440x900,390x844
node ui/tools/check.js --pack instrument --jumps
```

The jump rule (the owner's, after a phone that was unusable): nothing on screen moves unless the person scrolls it. Not
while a page loads, not while it is scrolled (a chart or a map drawn as it comes near has its room already), not when
something above the screen changes, and the page never scrolls by itself. `--jumps` fails a page whose jump score or
layout shift is over 0.02, that resizes a block above the screen while it is scrolled, or that scrolls by itself.

## Crates

| Crate | Job | In the program |
|---|---|---|
| `logfmt` | Reads the logs (both formats, xz in pure Rust) | yes |
| `trust` | Signatures, pairing, chain report | yes |
| `vault` | Encryption at rest | yes |
| `dbc` | Decodes signals | yes |
| `ingest` | Upload API, storage, tokens, trust records, TLS server | yes |
| `gate` | One server per data folder, and the pause of the writes an export or a move takes | yes |
| `moving` | The export file, the import and the direct move (`docs/plans/move-server.md`) | yes |
| `model` | The shared types | yes |
| `timeline` | States, drives, charges from the signals | yes, through the engine |
| `db` | Sealed storage for what the timeline works out | yes |
| `places` | Geofences, prices, addresses, map settings | yes, through the engine and the web server (Places page) |
| `accounts` | People and sign-in | yes, through the web server |
| `import` | TeslaMate's backup and TeslaFi's data download | yes, through the engine (the web UI's import page) |
| `engine` | Checked logs into each car's history in the background, and the read side of `/api/v1` | yes |
| `web` | The web port: UI packs, sign-in, accounts, preferences, the live stream, the frame every `/api/v1` route shares | yes |
| `mqtt` | Home Assistant | yes, through the engine and the web server |
| `synth` | Made-up CAN Bridge logs (signed, chained, both formats) for tests | only the hidden `dev seed`, in a build with `--features dev-seed` (never the image) |
| `soak` | The soak run: the real server under made-up cars and every heavy action at once, watching each car's Overview (see "The soak run") | no (a tool of its own) |
| `sentry-mate` | The program: `serve` runs the upload port, the engine and the web port together (`src/site.rs`); the `/api/v1` reads over the engine are in `src/api.rs` | |

## Layout

| Path | What |
|---|---|
| `crates/` | The Rust workspace |
| `crates/dbc/files/` | The DBC files, with their licences |
| `docs/plans/` | The plan |
| `docs/parity/`, `docs/ui-api.md` | The UI plan and the API it needs |
| `ui/packs/` | The UI packs |
| `Dockerfile`, `docker-compose.yml` | The image and how to run it |
| `truenas/sentry-mate.yaml` | The TrueNAS SCALE app |
| `docs/install.md` | The install guide |
| `docs/commands.md`, `docs/moving.md`, `docs/security.md`, `docs/cars-and-bridge.md`, `docs/development.md` | The other guides |
| `tools/move-e2e.sh` | The move's end-to-end test: two servers in Docker |
| `.github/workflows/image.yml`, `.github/check-image.sh` | CI: the gates, the image, its check, publishing |
