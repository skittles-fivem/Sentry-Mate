# Handoff: Stream Deck live stream, test it locally

Written 2026-12-01 at the end of a Claude Code cloud session, for a Claude Code session on the owner's own PC. The
same file was put in both repos (`SMO/HANDOFF-live-stream.md`, `Sentry-Mate/docs/handoff-live-stream.md`); only this
copy says what the car's Overview shows of the stream.

## What was built

The Stream Deck keys lagged about a minute behind the car, because they read Sentry Mate's Now, which is built from
SMO's minute-long logs. Now the SMO streams the CAN frames those keys read, as it sees them, and Sentry Mate keeps
them in **RAM only**. They are never stored and never in the history, and the logs upload as before. The car's
Overview shows them over its Now when an admin opts the car in (the **Show on the Overview** switch under the Live
stream switch): shown, never stored, falling back to the stored values 10 s after the last frame.

- **SMO** (`log/LiveFeed.kt`): every **Sentry Mate** upload server also gets the live stream, with its own address,
  certificate pin and upload token, whenever the car's Live stream switch is on in Sentry Mate (`404 live_off` while
  it is off: shown as off, not a problem, asked again every minute). There is no Live link setting and no live token.
  Sentry Mate makes no live links any more (the car's Live stream switch and its upload token replace them), so the
  SMO build has to be `aeada22` or later: `1d862e0` streams only to a pasted live link and gets `401 bad_token`.
  - `GET /api/can/live` names the message ids to send.
  - Then one chunked `POST /api/can/live` of candump lines, on buses 0/1 only.
  - A message is sent when its bytes change, at most every 100 ms (`liveMinMs`) and at least once a second.
  - Pinned TLS 1.3, token in the header, nothing written to storage.
  - "Live stream only on Wi-Fi" is off by default.
- **Sentry Mate**:
  - **Live stream** (Settings → Cars, the car's page, Uploads, tokens and keys): the car's live stream switch, off by
    default and never on for a sold car; while on, the car's upload token opens the stream.
  - The upload port takes the live stream (`crates/ingest/src/live.rs`).
  - The engine's RAM-only live view (`crates/engine/src/live_can.rs`).
  - `engine::query::now::with_live` puts the live values over the Now by the Now's own rules: the charge word and
    figures, a state that follows the stream both ways, and a value the stream stops giving shown as none.
  - `GET /api/v1/deck/live` pushes the deck's answer each time a stat's text changes or what a key shows of its age
    does (its foot, a stat older than 2 minutes, `stale`), at most every 50 ms, and goes back to the Now within about
    16 s of the stream stopping (15 s without a frame: the feed goes quiet for seconds while it still streams, and a
    5 s window had LIVE come and go), at once when the car's live stream is turned off.
    While the answer is not live it looks again every 5 s, so a value that stops coming dims on its key.
- **Stream Deck plugin 1.3.1.0**: one `deck/live` stream for all car keys, a key redrawn only when its picture
  changes, and polling against an older server. It keeps its connections, asks again after 0.5 to 5 s (or the
  server's Retry-After) when the server is busy or out of reach, and draws a stat older than 2 minutes dimmed with its
  age and not LIVE, even in a live answer. 1.3.1.0 lets a key ask as often as every second (the setting was 2 s at the least; the server now takes 240 plain requests a minute, not 120) and the server may send a frame every 50 ms, not 100.

Streamed messages on a Model Y at first (now 67: see cars-and-bridge.md): 0x118, 0x132, 0x13D, 0x204, 0x20C, 0x212, 0x23D, 0x243, 0x257, 0x261, 0x266, 0x292,
0x293, 0x2B4, 0x2B9, 0x2E5, 0x321, 0x332, 0x333, 0x33A, 0x352, 0x399, 0x3D9, 0x757, 0x7D5.
- None of them is a position.
- 0x3D9 carries the GPS heading next to the speed and speed limit it is sent for; the heading is not used live.

Keys that update live:
- **Always:** battery %, range, energy left, power, battery volts and amps, battery temp, both coolant inlets, both
  motor temps, inside and outside temp, speed, gear, the four 12 V keys, the charging word, charge limit.
- **While charging:** charge power, still to add, time to full, done at.
- **While driving:** set speed, speed limit, both motor kW.

Still from the logs:
- energy added at the very start of a charge, until the charge has a row;
- software (the tyres and the odometer stream too since the stream was widened to every CAN value the Overview
  shows (and the Thermal page's): 67 messages on a Model 3/Y, still no position; see [cars-and-bridge.md](cars-and-bridge.md#the-live-stream));
- an "ideal" range key on this Model Y (its CAN ideal range fails the sanity check, so the Tesla API's is shown).

## Where it is

Branch `claude/youthful-hamilton-t25tx3` in both repos (not merged to `main`):
- **SMO:** `1d862e0` (live stream, to a pasted live link: it no longer works with this server) and, on SMO's `main`,
  `aeada22` (every Sentry Mate upload server streams with its own address, pin and upload token): the build to test
  with.
- **Sentry-Mate:** `1dd19ab` (live links, intake, deck, plugin, UI), `7994fad` (the five fixes: charge word,
  two-way state, live charge figures, stop → back to the Now, a value going not available → none), then the
  review's fixes.

Tested in the cloud, never on the car or a real Stream Deck:
- **Sentry Mate:** clippy clean; the timeline, engine, ingest and web tests pass, including end-to-end tests that
  send DBC-encoded frames to the live view and read `deck/now` and `deck/live`. The dev-server tests (570) pass.
  The Stream Deck plugin tests (34) and the shared UI tests (277) pass.
- **SMO:** all 203 unit tests pass, `LiveFeedTest` among them (a local TLS server: the link, then built from the upload server's address, pin and token, the asked-for ids only,
  sent at once, the change/interval/refresh rules, reconnects, a refused token, a wrong pin).
- An independent review of `7994fad` (4 lenses, each finding put to 3 skeptics) confirmed 5 bugs, all fixed in the
  next Sentry-Mate commit on the branch, each with a test that fails without its fix:
  - parked flickering back to driving when the gear goes not available;
  - the last session's API energy added at a charge's start;
  - done at flipping between two minutes (and `deck/live` sending ten events a second);
  - values blanking when frames come again after a pause;
  - a new Now right after the stream stops answered from the kept answer.

**No SMO APK of `1d862e0` has this.** CI (`.github/workflows/build.yml`) builds and publishes `build-N` only on pushes
to `main`. SMO `aeada22` is on SMO's `main`: take the `build-N` of a push at or after it, or build it locally (below).
Sentry Mate's own branch is not merged to `main`.

## Run a test Sentry Mate on this PC (web 600, upload/live 700)

A separate server with its own data, so the owner's real Sentry Mate is not touched. Docker Desktop is needed.

1. Pull the branch in both repos:
   `git fetch origin claude/youthful-hamilton-t25tx3` then `git checkout claude/youthful-hamilton-t25tx3`.
2. Make a folder outside the repos, e.g. `C:\sentry-mate-test`, with `data` and `keys` folders in it, and this
   `docker-compose.yml`. Set the `build` path to the Sentry-Mate checkout:

   ```yaml
   services:
     sentry-mate-test:
       build: C:/path/to/Sentry-Mate
       container_name: sentry-mate-test
       restart: unless-stopped
       environment:
         SENTRY_MATE_UPLOAD_PORT: "700"
         SENTRY_MATE_WEB_PORT: "600"
       # (ports under 1024 for the non-root user it runs as)
       sysctls:
         net.ipv4.ip_unprivileged_port_start: "0"
       ports:
         - "700:700"
         - "600:600"
       volumes:
         - ./data:/data
         - ./keys:/keys
       user: "1000:1000"
       read_only: true
       cap_drop: [ALL]
       security_opt: ["no-new-privileges:true"]
   ```
3. `docker compose up -d --build`, then `docker logs sentry-mate-test`. Note:
   - the certificate SHA-256;
   - the one-time setup code;
   - the recovery key in `keys\RECOVERY-KEY.txt`. A test server, but keep it until the test is over.
4. Open `https://<PC IP>:600/` (the browser warns once: compare the SHA-256) and make the first admin with the
   setup code. Then Settings → Server and access → **Change names**: save this PC's LAN IP, so that the links have it (a
   home address is not written into the certificate, which strangers can read).
5. **A car first.** A car appears when its first log arrives.
   - Make an upload token: Settings → Cars, or
     `docker exec sentry-mate-test /sentry-mate token new --car "Model Y"`.
   - In the SMO add the test server as an extra upload server (More upload servers, type Sentry Mate, address
     `https://<PC IP>:700/api/can/logs`, the token, the certificate SHA-256).
   - Wait for one log (about a minute).
6. Settings → Cars → the car → Uploads, tokens and keys → **Live stream** → turn the car's live stream on (nothing to paste
   into the SMO: it streams with the upload server's own address, pin and token, from SMO `aeada22`).
7. Settings → Integrations → **Stream Deck** → make a link for the car, and download the plugin (1.3.1.0).

Allow ports 600 and 700 in the Windows firewall for the private network. Forward 700 on the router only for
streaming while the car is away from home. That exposes the upload port: TLS 1.3 and tokens only, but open to the
internet. Never forward 600.

## Build and install the SMO

- **Locally, signed:** the keystore and password are in `..\screenmate-can-bridge-keys\` (never commit them).
  `set CANBRIDGE_KEYSTORE=...\canbridge-release.jks`, `set CANBRIDGE_KEYSTORE_PASSWORD=...`, then
  `gradlew.bat :app:assembleRelease`. Install with `adb install -r app\build\outputs\apk\release\app-release.apk`
  (DEV USB-C port, or adb over Wi-Fi).
- **Or merge to `main`**, and the app's updater installs the next `build-N`.

Then in the app: add the test server as a Sentry Mate upload server and Apply & restart. There is no live link to paste:
the **Live stream (Stream Deck)** section only has "Fastest per value" and "Live stream only on Wi-Fi", and the server's
card on the Status tab has the Live line (streaming, frames and data sent, off in Sentry Mate, or why not). The app's own help text there still names the old place (Settings → Integrations → Live links) for the switch: it is on the car's page now.

## What to check on the car

- Plugin installed, the Stream Deck link pasted, a few **Car stat** keys (Battery volts, Power, Battery inlet, State,
  Charging, Time to full).
- Keys follow within a fraction of a second while the SMO's `live :` line says streaming.
  - A drive: Driving, speed, motor kW.
  - Back in P: Parked, and the driving-only keys blank.
  - Plug in: Charging, charge power, time to full, still to add.
  - Charge complete: Parked, the charge figures blank.
- Turn the car's live stream off (Settings → Cars → the car → Live stream): the keys show the Now's values again at once
  (within a second), LIVE gone. Stopping the server is another case: the keys then show an error (the server out of
  reach), not the Now.
- Data use: the `live :` line shows bytes sent. If too much on mobile data, raise "Fastest per value" or tick "Live
  stream only on Wi-Fi".

## After the test

Remove the test server from the SMO's upload servers. With it gone for good, logs would otherwise wait for it on the
Screenmate up to "Keep up to (GB)". Then add the real Sentry Mate as an upload server once it runs this branch, and
turn the car's live stream on there.
