"""Command-line flags of the dev server (see README.md)."""

from __future__ import annotations

import argparse
import dataclasses
import os
import threading
import time

# 2026-11-16T17:30:00Z: "now" at server start unless --now-ms says otherwise.
DEFAULT_NOW_MS = 1_794_850_200_000
# where --move-state starts the old server's side of a move (resources/moving.py)
MOVE_STATES = ("none", "offered", "expired", "copying", "paused", "moved", "done")
# --export: how a new export file is made (resources/moving.py EXPORT_PROFILES); --export-state: one there at start
EXPORT_PROFILES = ("quick", "slow", "stall", "fail")
EXPORT_STATES = ("none", "preparing", "stalled", "failed", "ready")


# --map-tiles: how the maps start (see parse_args)
MAP_TILES = ("online", "none", "offline")
# --car-pictures: which cars have a top-down picture and a chosen body colour (mockapi/picture.py)
CAR_PICTURES = ("some", "none", "broken", "every")
# --release-check: off (the default), or on with this result of the last check (resources/system.py release_state)
RELEASE_CHECK = ("off", "newer", "up_to_date", "error", "never", "checking")
# --teslamate-trouble: the local TeslaMate starts in this trouble, with its admins' notice (resources/teslamate.py)
# --full-rebuild: the full rebuild the server starts with (resources/fullrebuild.py)
FULL_REBUILD = ("none", "running", "failed", "offered", "planned", "paused", "switch-waiting", "switch-copying", "switch-stopped",
                "switch-failed")
# --schedules: what car c1's Schedules tab shows (resources/schedules.py)
SCHEDULES = ("none", "ready", "empty", "older", "trouble", "offline", "no-ble", "asleep", "driving", "clock", "control-off",
             "pi-off", "sharing-off", "no-zone", "waiting")
# --link: how good the connection of car c1's SMO app is (resources/link.py)
# --car-removal: how removing a car goes (resources/removal.py)
CAR_REMOVAL = ("quick", "restart", "fail", "stuck")
LINK = ("ok", "weak", "no-internet", "lost", "asleep", "off", "restarted", "rebooted", "can-quiet", "uploads-stuck",
        "live-only", "none")
HEALTH_TEST = ("none", "done", "ongoing")
GPS_FIT = ("none", "disagree", "running", "done", "history")
CAN_IMPORT = ("none", "running")
ALLOCATOR = ("glibc", "other")
# --control: what the paired Sentry USB of car c1 does (resources/car_commands.py SCENARIOS)
CONTROL = ("ok", "asleep", "offline", "never-heard", "ble-down", "driving", "refused", "unknown", "silent", "restarted",
           "timeout", "already", "unconfirmed", "steps", "outside", "pi-car-code", "off", "pi-off", "takeover", "takeover-off",
           "bad-signature", "clock", "skew", "server-clock", "late", "unpaired", "needs-repair", "few", "viewer", "no-permission", "comfort-only",
           "main-off", "no-groups", "not-verified", "broker-off", "no-login", "pi-no-groups", "relock-failed", "charging",
           "open-door", "no-2fa", "no-car-code", "right-hand", "taken-away", "ble-off", "ble-no-answer", "ble-repair",
           "ble-paused", "ble-lost", "no-zone", "maybe-refused", "maybe-expired", "maybe-cancelled", "maybe-late", "turned-off",
           "server-restarted", "older-usb", "sparse-history")
TESLAMATE_TROUBLE = ("none", "connection_refused", "auth_failed", "pin_mismatch", "quiet", "catchup_failed")


@dataclasses.dataclass
class Config:
    pack: str
    host: str = "127.0.0.1"
    port: int = 8000
    cars: int = 3
    latency_ms: int = 0
    seed: int = 1
    signed_out: bool = False
    role: str = "admin"
    now_ms: int = DEFAULT_NOW_MS
    needs_setup: bool = False
    move_state: str = "none"
    move_peer_after_s: int = 15
    export_profile: str = "quick"
    export_state: str = "none"
    freeze_clock: bool = False
    sse_interval_ms: int = 2000
    rows_every_s: float = 0
    rebuild_running: bool = False
    health_list_max: int = 500
    gps_fit: str = "none"
    verbose: bool = False
    own_certificate: bool = False
    carlink_login: bool = False
    control: str = "none"
    schedules: str = "none"
    map_tiles: str = "online"
    release_check: str = "off"
    teslamate_trouble: str = "none"
    full_rebuild: str = "none"
    drives: int = 0
    health_test: str = "none"
    now_scene: str = "data"
    pack_bricks: int = 0
    provisional: bool = False
    not_logged: bool = False
    car_pictures: str = "some"
    live_now: str = "none"
    can_import: str = "none"
    link: str = "ok"
    allocator: str = "glibc"
    car_removal: str = "quick"

    def __post_init__(self):
        # (either one needs its car paired with a Sentry USB)
        self.carlink_login = self.carlink_login or self.control != "none" or self.schedules != "none"


def parse_args(argv=None) -> Config:
    ap = argparse.ArgumentParser(prog="serve.py", description="Sentry Mate dev API server (made-up data).")
    ap.add_argument("--pack", required=True, help="UI pack folder, e.g. ui/packs/instrument (serves its web/)")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8000, help="0 picks a free port")
    ap.add_argument("--cars", type=int, default=3, help="fleet size; above 3 adds light synthetic cars")
    ap.add_argument("--latency-ms", type=int, default=0, help="delay every /api answer by this much")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--signed-out", action="store_true", help="start with no session (test the sign-in page)")
    ap.add_argument("--role", choices=("admin", "watch"), default="admin")
    ap.add_argument("--now-ms", type=int, default=DEFAULT_NOW_MS, help="virtual 'now' at start (epoch ms)")
    ap.add_argument("--fresh", "--needs-setup", dest="needs_setup", action="store_true",
                    help="start as a fresh server: no accounts, the first-run set-up page (code SETUP-DEV-0000)")
    ap.add_argument("--move-state", choices=MOVE_STATES, default="none",
                    help="start the 'move to another server' section in this state (screenshots)")
    ap.add_argument("--move-peer-after-s", type=int, default=15,
                    help="a made-up new server claims a waiting move code this many seconds after it is made (0: never)")
    ap.add_argument("--export", dest="export_profile", choices=EXPORT_PROFILES, default="quick",
                    help="how a new export file is made: quick (3 s), slow (18 GB in 2 min), stall (stops at 40 %%) "
                         "or fail (no space at 55 %%)")
    ap.add_argument("--export-state", choices=EXPORT_STATES, default="none",
                    help="an export file there at start: preparing (slow, a third done), stalled, failed or ready "
                         "(screenshots; add --freeze-clock to hold it there)")
    ap.add_argument("--freeze-clock", action="store_true", help="keep 'now' fixed instead of advancing")
    ap.add_argument("--sse-interval-ms", type=int, default=2000, help="how often live values are pushed")
    ap.add_argument("--rows-every-s", type=float, default=0,
                    help="also send a `rows` event for every featured car this often, as if rows changed (0: only "
                         "when a piece really starts or ends); pages load their lists again on it")
    ap.add_argument("--rebuild-running", action="store_true",
                    help="every featured car's history is being rebuilt the whole time: its health says "
                         "rebuild_pending and it gets a `rows` event every second (or every --rows-every-s)")
    ap.add_argument("--health-list-max", type=int, default=500,
                    help="how many (the newest) of a car's chain gaps, dropped frames and unknown spans its health "
                         "lists; the *_total beside each counts them all (the real server: 500)")
    ap.add_argument("--gps-fit", choices=GPS_FIT, default="none",
                    help="every featured car's positions from one input are out of step (Data health's "
                         "gps_inputs_disagree, with Find GPS layout for admins), and its GPS layout fit: not run "
                         "(disagree), under way and never ending (running), or done with a layout found (done), or four finished runs with one applied (history)")
    ap.add_argument("--can-import", choices=CAN_IMPORT, default="none",
                    help="a CAN export's import under way from the start (running): resumed once after a restart, "
                         "waiting for the engine, and never ending; it holds the one import slot")
    ap.add_argument("--allocator", choices=ALLOCATOR, default="glibc",
                    help="the allocator /system/health reports: glibc (its memory figures) or other (a build "
                         "without them: every figure null)")
    ap.add_argument("--verbose", action="store_true", help="log every request to stderr")
    ap.add_argument("--own-certificate", action="store_true",
                    help="run with the owner's own certificate (expiring in 12 days): no new one can be made here")
    ap.add_argument("--carlink-login", action="store_true",
                    help="the built-in MQTT broker is on from the start, with the login car control made for the first "
                         "car's paired Sentry USB (shown read-only on the broker's page) beside a CAN Bridge's")
    ap.add_argument("--control", metavar="SCENARIO", choices=("none", *CONTROL), default="none",
                    help="car control is set up for car c1, and its Sentry USB behaves as this says (README.md; the list "
                         "with what each does: mockapi/resources/car_commands.py); implies --carlink-login")
    ap.add_argument("--schedules", choices=SCHEDULES, default="none",
                    help="car c1 is paired and its control is on (as --carlink-login), with the schedules of its car "
                         "and its Pi in this state; the watch account may look at them")
    ap.add_argument("--map-tiles", choices=MAP_TILES, default="online",
                    help="map tiles at start: online (OpenStreetMap, the default here), none (a new server: offline with "
                         "no map file, every map shows its 'No map tiles yet' note) or offline (a made-up offline map file)")
    ap.add_argument("--release-check", choices=RELEASE_CHECK, default="off",
                    help="the release check at start: off (the default), or on with the last check's result "
                         "(newer: a newer build is ready; up_to_date; error: GitHub's rate limit; never: not checked "
                         "yet; checking: a check in flight)")
    ap.add_argument("--teslamate-trouble", choices=TESLAMATE_TROUBLE, default="none",
                    help="the local TeslaMate starts in trouble, with its notice for admins: its broker refuses the "
                         "connection, the user name or password, or has another certificate than the pinned one, goes "
                         "quiet, or the database catch-up (then on) fails")
    ap.add_argument("--full-rebuild", choices=FULL_REBUILD, default="none",
                    help="start with a full rebuild of every car under way (running: a long one, a third through), "
                         "one that failed on the second car (failed), or the first car's history made with an older "
                         "decoding and the automatic run off (offered: the notice offers one), or a new version's "
                         "full rebuild of every car planned, waiting its grace (planned: start now, tonight or pause), or a run paused part way after an "
                         "earlier one was cancelled (paused), or one switching its first car: waiting for the car's lock held by a "
                         "rebuild job (switch-waiting), copying the inputs' series (switch-copying), its worker stopped by a "
                         "panic and the switch tried again soon (switch-stopped), or failed with the car half switched (switch-failed)")
    ap.add_argument("--drives", type=int, default=0,
                    help="give car c1 about this many drives in all (short errands from home added each day; "
                         "0: the usual history, about 1150)")
    ap.add_argument("--health-test", choices=HEALTH_TEST, default="none",
                    help="Tesla's Service-mode battery health test: ongoing (car c2 has one that ran through, car c1 "
                         "one in its discharge with the CAN Bridge unpowered), done (the finished one only) or none "
                         "(the default; ui/tools/check.js asks for ongoing)")
    ap.add_argument("--now-scene", choices=("data", "parked-sentry", "asleep", "never-seen", "flags-only"),
                    default="data",
                    help="car c1's Now: as the made-up data has it (data); parked at home with Sentry on and only the "
                         "vehicle bus awake, every flag current (parked-sentry); asleep for 2 h, the flags the last ones "
                         "sent (asleep); parked-sentry with the display, accessory power and parking brake never "
                         "sent (never-seen); or parked-sentry with Sentry on in the flags but no awake reason listed, "
                         "as an older server sent it (flags-only)")
    ap.add_argument("--pack-bricks", type=int, default=0,
                    help="car c1's pack reports this many bricks instead of 96, to see the other pack layouts (106: a Model 3 "
                         "LFP, 108, 110: a Model S/X with five modules across the car, 92, or a number with no published "
                         "layout such as 64: the plain numbered grid); car c2 (LFP) always has 106; 0: as the data has it")
    ap.add_argument("--live-now", choices=("none", "live", "stopped"), default="none",
                    help="car c1's live stream on, shown on its Overview: frames coming now, the newest under 250 ms old "
                         "(live), or the newest 70 s before the start (stopped); none: every stream off at the start")
    ap.add_argument("--link", choices=LINK, default="ok",
                    help="how good the connection of car c1's SMO app is, as its readings say (the Logs page): ok, over a "
                         "weak signal, on a network without internet, quiet for 4 minutes without a goodbye (lost), after one "
                         "(asleep, off), started again a minute ago (restarted: the app; rebooted: the unit), connected with "
                         "the car's CAN quiet or its uploads stuck, or none: it never sent a reading")
    ap.add_argument("--car-removal", choices=CAR_REMOVAL, default="quick",
                    help="how removing a car goes: quick (gone within 2 s), restart (the server is away for 3 s first), fail "
                         "(the first try stops before anything is deleted) or stuck (the last of its files stay)")
    ap.add_argument("--provisional", action="store_true",
                    help="the history is behind: a drive or charge under way is served as the server serves one it has "
                         "no row of yet (flags.provisional, only its start, time and odometer distance; the Now's "
                         "drive.provisional)")
    ap.add_argument("--not-logged", action="store_true",
                    help="two past charges of car c1 were not logged: the server shows an estimate for each "
                         "(flags.not_logged), one with the cost of its other charges at home, one with its energy alone")
    ap.add_argument("--car-pictures", choices=CAR_PICTURES, default="some",
                    help="the cars' top-down pictures and body colours: some (the default: car c2 has a made-up picture, "
                         "car c3 a body colour of its own over the paint it reports, car c1 neither, so its drawn car is "
                         "painted in its reported paint), none (no car has either) or broken (as some, but c2's picture "
                         "cannot be read: Settings: Cars shows the drawn car) or every (as some, with the same picture on every car there is)")
    a = ap.parse_args(argv)
    if a.cars < 0 or a.cars > 5_000_000:
        ap.error("--cars must be between 0 and 5000000")
    if a.pack_bricks < 0 or a.pack_bricks > 400:
        ap.error("--pack-bricks must be between 0 and 400")
    if a.drives < 0 or a.drives > 100_000:
        ap.error("--drives must be between 0 and 100000")
    if a.latency_ms < 0:
        ap.error("--latency-ms must be 0 or more")
    if a.rows_every_s < 0:
        ap.error("--rows-every-s must be 0 or more")
    if a.health_list_max < 1:
        ap.error("--health-list-max must be 1 or more")
    if a.move_peer_after_s < 0:
        ap.error("--move-peer-after-s must be 0 or more")
    if a.needs_setup and a.export_state != "none":
        ap.error("--export-state needs a server that is set up (not --fresh)")
    if a.needs_setup and a.move_state != "none":
        ap.error("--move-state needs a server that is set up (not --fresh)")
    if not os.path.isdir(os.path.join(a.pack, "web")):
        ap.error(f"--pack {a.pack!r} has no web/ folder")
    return Config(pack=a.pack, host=a.host, port=a.port, cars=a.cars, latency_ms=a.latency_ms, seed=a.seed,
                  signed_out=a.signed_out, role=a.role, now_ms=a.now_ms, needs_setup=a.needs_setup,
                  move_state=a.move_state, move_peer_after_s=a.move_peer_after_s,
                  export_profile=a.export_profile, export_state=a.export_state,
                  freeze_clock=a.freeze_clock, sse_interval_ms=max(200, a.sse_interval_ms),
                  rows_every_s=a.rows_every_s, rebuild_running=a.rebuild_running, health_list_max=a.health_list_max,
                  gps_fit=a.gps_fit, verbose=a.verbose,
                  own_certificate=a.own_certificate, map_tiles=a.map_tiles,
                  carlink_login=a.carlink_login, control=a.control, schedules=a.schedules,
                  release_check=a.release_check, teslamate_trouble=a.teslamate_trouble,
                  full_rebuild=a.full_rebuild, drives=a.drives, health_test=a.health_test,
                  now_scene=a.now_scene, pack_bricks=a.pack_bricks, provisional=a.provisional,
                  not_logged=a.not_logged,
                  car_pictures=a.car_pictures, live_now=a.live_now, can_import=a.can_import, link=a.link,
                  allocator=a.allocator, car_removal=a.car_removal)


class Clock:
    """The virtual clock: starts at --now-ms and advances with real time (unless frozen)."""

    def __init__(self, now0_ms: int, frozen: bool = False):
        self.now0 = now0_ms
        self.frozen = frozen
        self._t0 = time.monotonic()
        self._lock = threading.Lock()
        self._offset = 0

    def now(self) -> int:
        if self.frozen:
            return self.now0 + self._offset
        return self.now0 + self._offset + int((time.monotonic() - self._t0) * 1000)

    def advance(self, ms: int):
        """Move the clock forward (tests)."""
        with self._lock:
            self._offset += ms
