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
file, the certificate, the server settings and MQTT, and the packs served. CI runs it in five groups of crates on
thirteen machines at once (below); run one group locally the same way:

```bash
cargo test --locked -p web
cargo test --locked -p synth -p engine -p moving
cargo test --locked -p import -p places -p timeline
cargo test --locked -p sentry-mate -p accounts
cargo test --locked --workspace --exclude web --exclude synth --exclude engine --exclude moving \
  --exclude import --exclude places --exclude sentry-mate --exclude accounts --exclude timeline
```

The **full set** adds the slow tests, marked `#[ignore = "slow: full tests (cargo test -- --include-ignored)"]`:
the tests that each decode several days of made-up logs through the whole engine at opt-level 0 (reports, places,
charges, battery, settings, drives, the system pages; 3 to 6 minutes each on CI's 4 cores), the long move, the
2,000-car upload and database, the big CAN export imported in bounded memory, the one-day `window_batch` comparisons
that take over a minute (`crates/sentry-mate/src/window_batch.rs`: window batches, periods, full rebuilds and GPS
layout changes, 1 to 11 minutes each; the quicker ones stay in the fast set beside the engine's own tests), and a
whole day of driving polled from Tesla's API (an hour of it stays in the fast set). They take most of half an hour more:

```bash
cargo test --workspace --locked -- --include-ignored --skip measure_ --skip perf_
```

(`--skip measure_` leaves out the measurements, which are for a `--release` run by hand: the two in
`crates/db/tests/compression.rs` and the pages' times on a year of made-up history in `crates/sentry-mate/src/perf.rs`.
`--skip perf_` leaves out the pages' time budget, which only means something in a release build:
`cargo test --release --locked -p sentry-mate perf_ -- --ignored --nocapture`, about 6 minutes; the Full tests workflow
runs it in a job of its own. How the pages are timed: [`docs/plans/performance.md`](plans/performance.md).) Only the slow ones: `cargo test --workspace --locked -- --ignored`. One file's, for example:
`cargo test --workspace --locked --test places -- --include-ignored`. A test that takes more than about a minute
on CI (4 cores, beside three others) belongs in the full set; a feature whose only tests are slow gets a small fast one too (no logs, or one
light day).

## CI and the published image

CI is [`.github/workflows/image.yml`](../.github/workflows/image.yml). It runs on a push to `main` that changes code
(a push that changes only `README.md`, `docs/` or `truenas/` runs nothing), and by hand (*Actions → Image → Run
workflow*). The owner's limit is 3 minutes for the whole run.
First the gates (above), once: the fast set in its five groups on thirteen machines (`web` on four; `synth`, `engine`
and `moving` on four; every other crate on three; `import`, `places` and `timeline` on one; `sentry-mate` and
`accounts` on one), and `cargo fmt` with clippy (both commands) beside them on a machine of its own. Each machine
builds its group's test binaries once and [`.github/run-tests.py`](../.github/run-tests.py) runs its share of them as
many at a time as the machine has cores, with the doc tests beside them; the log ends with the slowest. A group's
binaries are dealt out to its machines by the times they took (`SLOW` in `image.yml`), and a test named there on its
own (`PACKAGE/TARGET::TEST`) runs as a unit of its own, dealt out like a binary, with the rest of its binary run
without it: one binary's slow tests then run on several cores and machines at once. A test named there that is gone
fails the run, so the list follows the tests.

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

- Runs 145 to 159 of `main` took 14 to 22 minutes (run 158, efb64a5: 18.7). Two causes:
  - `tests (sentry-mate)` was one test binary, `sentry-mate`'s own unit tests, of 1,031 s: ten one-day
    `window_batch` comparisons of 1 to 11 minutes each (timed one by one with libtest's `--report-time`). They are in the
    full set now, with the day of Tesla polls (117 s; an hour stays) and a 2-day, 2-car decode that only checked a cost
    of minus zero (96 s; the check is in the one-day charges test now).
  - The image's binary: the kept build folder was found and used (dependencies never built again), but `main`'s
    pushes change 20 to 70 files, and the build took 5 to 8 minutes, `web` alone 150 to 310 s. Not the cache: the
    alpine image's rustc is itself a musl program, and musl's memory allocator made it about 2.5 times as slow. The same
    push (50ce06d to efb64a5) took 174 s with a rustc built for glibc (`web` 104 s), against 487 s on CI (`web` 313 s),
    on a machine where CI's test builds take as long as on CI; a build from nothing 255 s against 11.9 minutes. The
    binary is now built in the Dockerfile's `ci-rust` image (`rust:<same version>-slim`, pinned by digest) for
    `<arch>-unknown-linux-musl`, with Debian's `musl-tools` for `ring`'s C: the same Rust, target and command, a
    static binary as before. The stage installs `musl-tools` at an exact Debian version and adds the musl target for
    its own Rust, so nothing the build takes comes from an unpinned download (the crates are checked against
    `Cargo.lock`; a Debian update of musl fails the stage until its `MUSL_VERSION` is bumped); the kept build folder is
    named by the stage's lines. `repo_hygiene.rs` fails when the two images' Rust versions differ. (Tried and not
    taken: a lower `opt-level` for the release, 152 s at 1 and 209 s at 2 against 315 s at 3 for every workspace crate,
    which would change the binary; release builds without incremental, 178 s against 192 s for that push, but much
    slower for a small change.)
- Measured on the throwaway branch `ci-speed-2` (runs by hand, each keeping a build folder of its own as above;
  `sentry-mate`'s tests failed on a test that failed on `main` too, so nothing was published):

  | Run | What changed since the kept build | Binary build job (amd64 / arm64) | Slowest units | Slowest tests job | Whole run |
  |---|---|---|---|---|---|
  | 158 (`main`, before) | 61 files (17 commits) | 594 / 549 s (alpine) | web 313 s, engine 205 s | tests (sentry-mate) 18.7 min | 19 min |
  | 168 | nothing kept (new image): everything, dependencies too | 384 / 350 s | engine 102 s, web 84 s, web's build script 62 s | tests (web 1) 3.8 min | 6.5 min |
  | 170 | a line in `model`, `engine` and `web` | 179 / 162 s (cargo 67 s) | engine 49 s, web 22 s | tests (engine 4) 3.3 min | 3.4 min |
  | 171 | the same again | 157 / 144 s | | tests (web 4) 3.6 min (web's test build 99 to 117 s) | 3.7 min |
  | 178 | the release at opt-level 1 but for the decoding path (below): every workspace crate | 395 / 327 s | engine 85 s, web 83 s | tests (web 1) 3.4 min | 7.1 min (published) |
  | 180 | a line in `model`, `engine` and `web`, at the new opt-levels | 141 / 122 s | | tests (web 4) 3.5 min | 5.0 min, of which 1.7 min the build jobs waited for a runner (a run of `main` at the same time: 20 jobs at most at once); 3.9 min without |

  (Run 179 built everything again: the kept folder held both opt-levels' builds, 4.4 GB, past the 3 GB limit. On
  `main` the first run after this change keeps nothing anyway: the build image is new.) So a push now takes 3.5 to 4
  minutes, not 3: what is left is each test machine's own start and build (25 s of
  set-up, then 35 to 50 s for most groups and 100 to 120 s for `web`, whose 45 test binaries are each linked), and the
  image job's fixed part (the kept folder's download, 20 s; the image's check and push, 35 s). Not taken yet: one test
  binary for `web` in place of 45 (a change to how its tests are laid out), a kept build folder for the tests (several
  GB each to download).

- The release's optimisation, measured before choosing (the owner's rule: the fastest build whose decoding stays
  within about 10 % of opt-level 3). Built with rustc 1.100 for glibc on 4 cores (the `ci-rust` image's), the
  dependencies always at 3. Build: incremental, `cargo build --release -p sentry-mate`, from nothing at 50ce06d, then
  `main`'s push to efb64a5 (61 files), then a log line in `web`. Decoding: `measure_full_rebuild`
  (`crates/sentry-mate/src/perf_engine.rs`, `PERF_DAYS=5 PERF_READ_AHEAD=0`, 733 logs), logs a second. Pages: the
  budget test `perf_pages_stay_within_their_budget` (48 calls, summed); it passed in every case. One run each; the
  same configuration varies by a few % from run to run.

  | Workspace crates | From nothing | The push | A line in `web` | Logs/s: found at start / rebuilt whole / full rebuild | Pages cold / after a restart / warm (ms) |
  |---|---:|---:|---:|---|---|
  | 3 (before) | 269 s | 161 s | 12 s | 73.9 / 87.0 / 143.7 | 2083 / 1050 / 394 |
  | 2 | 267 s | 161 s | 12 s | 68.6 / 76.0 / 151.4 | 2061 / 1083 / 420 |
  | 1 | 213 s | 112 s | 10 s | 65.0 / 74.0 / 130.8 | 2369 / 1188 / 441 |
  | 1, the decoding path at 3 (`engine`, `db`, `dbc`, `logfmt`, `timeline`): **taken** | 246 s | 136 s | 11 s | 69.9 / 81.0 / 140.6 | 2095 / 1047 / 430 |

  Opt-level 2 built no faster than 3; 1 everywhere decoded 9 to 15 % slower. The release profile in `Cargo.toml` is
  the last row.

The times of each job are on the run's page (*Actions → Image*).

The full set runs in [`.github/workflows/full-tests.yml`](../.github/workflows/full-tests.yml) on every push to `main`
that changes code, every Monday and by hand (*Actions → Full tests → Run workflow*): a workflow of its own beside the
Image workflow, so it never holds the image back or fails its publish (a newer push waits for the running one, so each
run that starts finishes). One machine took over its 90-minute limit, so the tests are dealt out to six
(`.github/run-tests.py --part K/6 ... -- --include-ignored --skip measure_ --skip perf_`, in the `fasttest` profile),
with every slow test and every `window_batch` test named in its `SLOW` to run as a unit of its own; the pages' time
budget (`perf_`, a release build) runs in a job of its own beside them. Whether the six parts hold every test exactly
once can be checked without running any: `--list` before the cargo arguments prints each part's tests. It publishes
nothing; a failure there shows on the Actions page.

At the same time it builds the image for amd64 and arm64, each on a machine of its kind. It checks each one with
[`.github/check-image.sh`](../.github/check-image.sh), as 1000:1000 and as TrueNAS's 568:568: folders it can't keep
are refused (root's, not mounted, the keys inside the data, the same folder at both), no capabilities, a read-only
root, healthy, TLS 1.3 only, the recovery key file, a token made with `docker exec`, a clean stop, and the same
certificate after a restart. Only when all of that passed does it publish both as one image,
`ghcr.io/skittles-fivem/sentry-mate`, tagged `latest`, `build-N` (the workflow's run number) and `sha-<commit>`.
`latest` is tagged last. The binary in it is built by `.github/build-binary.sh` with the build folder of `main`'s last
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

## Pure Rust

The aim is pure Rust. Today only `ring` (used by rustls and rcgen for TLS) builds C code. Check that nothing else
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
