"""Car control: commands and the Controls tab (docs/ui-api.md, "Car control: Commands"; docs/car-control.md G
and H): what an account may send to a car, sending it, what became of it, and the log of the Sentry USB itself.

Nothing is signed or sent: each command's answers are made up, a moment apart, as `--control SCENARIO` says (`SCENARIOS`
below; `POST /__dev/control` changes it while the server runs). Without the flag no car is set up by this module.
`--control` pairs car c1, turns its control on with every group, and gives the watch-only account a driver's grant on
it (`--role watch` signs in as that driver). With `--schedules` beside it the schedules group is on too and the same
Sentry USB holds the schedules (resources/schedules.py); with `--schedules` alone, that one says what the link and the car
are, and GET /cars/{car}/control is still the one here. Who may do what is kept by `car_control_settings`; the rules of F.3 are
read from it here.
"""

from __future__ import annotations

import hashlib
import json
import re
import threading
import time
from types import SimpleNamespace

from ..conventions import Response, json_bytes
from ..errors import ApiError, conflict, invalid, no_such_car
from . import car_control, mqtt_broker
from . import car_control_settings as rules
from .auth import _account_seen
from .tesla import DEV_PASSWORD

# name -> what the car and its Sentry USB do
SCENARIOS = {
    "ok": "everything works: commands are accepted, done and confirmed",
    "asleep": "the car sleeps: a command wakes it first",
    "offline": "the Sentry USB was last heard 3 hours ago",
    "never-heard": "paired, and no status came yet",
    "ble-down": "the Sentry USB is online without its Bluetooth link to the car",
    "driving": "the car is in Drive",
    "refused": "the car refuses every command, with its own words",
    "unknown": "commands are accepted and nothing more ever comes",
    "silent": "the Sentry USB never answers at all",
    "restarted": "the Sentry USB restarts during every command",
    "timeout": "the car does not answer in time",
    "already": "every command finds the car as it should be",
    "unconfirmed": "the car takes commands, and no CAN frame shows them",
    "steps": "risky commands ask for the password, a 2FA code and the car code (123456)",
    "pi-car-code": "the Sentry USB asks for a car code this server does not know of yet",
    "off": "control is off for the car on this server",
    "main-off": "control is off for every car on this server",
    "no-groups": "control is on for the car, and no group of commands is",
    "not-verified": "just paired: the first signed answer of the Sentry USB has not come yet",
    "broker-off": "the built-in broker is off, so nothing reaches the Sentry USB",
    "no-login": "the broker login of the Sentry USB was removed",
    "pi-no-groups": "the Sentry USB takes commands, and no kind of them is turned on there (as right after pairing)",
    "relock-failed": "the Sentry USB could not lock the car again by itself 20 minutes ago",
    "charging": "a cable is plugged in and the car charges with at most 16 A",
    "open-door": "the car is unlocked, and the driver's door is open",
    "no-2fa": "an admin asks for a 2FA code, and the account has no authenticator app",
    "no-car-code": "the car asks for a car code, and the account has none",
    "right-hand": "the car is right-hand drive",
    "taken-away": "the person's permission goes while a command runs, and the Sentry USB could not be told",
    "pi-off": "control is off on the Sentry USB",
    "takeover": "the Sentry USB's link was replaced an hour ago",
    "takeover-off": "three takeovers turned control off",
    "bad-signature": "a message came with a wrong signature",
    "clock": "the Sentry USB's clock is not synced",
    "skew": "the Sentry USB's clock is 12 seconds off",
    "unpaired": "no Sentry USB is paired with the car",
    "needs-repair": "restored data: the pairing no longer works",
    "server-clock": "this server's own clock is not synced",
    "late": "every command is cancelled, and the Sentry USB had run it already",
    "few": "the Sentry USB allows only locking and climate, and knows no seat commands",
    "viewer": "the watch-only account may look only",
    "no-permission": "the watch-only account has no grant",
    "comfort-only": "the watch-only account may use climate only",
    "ble-off": "Bluetooth car data is turned off on the Sentry USB",
    "ble-no-answer": "the car has not answered the Sentry USB over Bluetooth since it started",
    "ble-repair": "the car no longer takes the Bluetooth key of the Sentry USB",
    "ble-paused": "the Sentry USB uses its Bluetooth to keep the car awake",
    "ble-lost": "the Sentry USB lost the Bluetooth link and connects again",
    "no-zone": "the Sentry USB does not know its time zone, so it runs no schedules",
    "maybe-refused": "a send got no answer, and the car refused the next one: it may have happened",
    "maybe-expired": "a send got no answer until the command's time was over: it may have happened",
    "maybe-cancelled": "every command is cancelled after a send without an answer: it may have happened",
    "maybe-late": "every command is cancelled, and later the Sentry USB says that it may have happened",
    "turned-off": "control is turned off for the car while a command runs: it and those that wait are cancelled",
    "server-restarted": "what waits for another command is ended, as after a restart of this server",
    "openings-used": "the Sentry USB counted openings that this server does not know, so no time is told for the next",
    "sparse-history": "the history is read 6 hours at a time: a part of it may be short or empty, with more behind it",
}
# why there is no Bluetooth link (the status's `ble_why`)
BLE_WHY = {"ble-off": "telemetry_off", "ble-no-answer": "no_answer_yet", "ble-repair": "repair_required",
           "ble-paused": "paused", "ble-lost": "reconnecting"}
# how a command ends that may have happened all the same: the Sentry USB's status, code and words
MAYBE = {
    "maybe-refused": ("refused", "car_refused", "vehicle is moving; a send got no usable reply; it may have happened"),
    "maybe-expired": ("expired", "expired", "no usable reply from the car; it may have happened"),
    "maybe-cancelled": ("cancelled", "cancelled", "cancelled after a send with no reply; it may have happened"),
}
BASE = "/api/v1/cars/{car}"
DEADLINE_MS = 30_000
FRESH_MS = 75_000
# the Sentry USB runs one command at a time: so many more wait here, each at most this long
WAITING, WAIT_MS = 5, 15_000
# these go before what waits, and count for no limit of the car (a lock and a stop must always get through)
FIRST = {("lock", None), ("trunk-stop", None), ("tonneau", "stop"), ("warmup-test-stop", None)}
# how many of each kind may go, in how long: all but a lock and a stop; risky ones; what opens the car (the Sentry USB's
# own); horn and lights
LIMITS = {"car": (9, 60_000), "risky": (3, 600_000), "opening": (3, 3_600_000), "alert": (3, 600_000)}
ALERTS = {"honk", "flash"}
OPENING = {"unlock", "frunk-open", "trunk-open", "door-open", "windows-vent", "homelink", "remote-start"}
HOUR = 3_600_000
LIVE = ("queued", "accepted")
KEY = re.compile(r"[A-Za-z0-9_-]{16,64}")
ULID = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
TARGET = {
    "wake": {"asleep": False}, "lock": {"locked": True}, "unlock": {"locked": False},
    "auto-secure": {"locked": True, "doors_open": 0}, "frunk-open": {"frunk_open": True},
    "trunk-open": {"trunk_open": True}, "trunk-close": {"trunk_open": False},
    "charge-port-open": {"charge_port_open": True}, "charge-port-close": {"charge_port_open": False},
    "charge-cable-unlatch": {"cable_latched": False}, "charge-start": {"charging": True},
    "charge-stop": {"charging": False}, "climate-on": {"hvac_on": True}, "climate-off": {"hvac_on": False},
    "windows-vent": {"windows_open": True}, "windows-close": {"windows_open": False},
    "sentry-on": {"sentry_on": True}, "sentry-off": {"sentry_on": False},
}
BY_ARG = {
    "set-charge-limit": ("limit_pct", "pct"), "set-charging-amps": ("amps", "amps"),
    "climate-set-temp": ("set_dc", "driver_dc"), "defrost-max": ("defrost_on", "on"),
    "battery-precondition": ("precond_on", "on"), "steering-heater": ("wheel_heat", "on"),
    "bioweapon-mode": ("bioweapon", "on"), "climate-keeper": ("keeper", "mode"), "cop-temp": ("cop_level", "level"),
    "seat-heater": ("seat_level", "level"), "seat-cooler": ("seat_cool", "level"),
    "auto-seat-climate": ("auto_seat", "on"), "guest-mode": ("guest_on", "on"), "keep-accessory": ("keep_acc", "on"),
    "low-power-mode": ("low_power", "on"), "speed-limit-set": ("limit_mph", "mph"), "valet-mode": ("valet_on", "on"),
    "pin-to-drive": ("p2d_on", "on"),
}
# the verbs a CAN frame can confirm (the registry's `can` column)
ON_CAN = {"lock", "remote-start", "frunk-open", "trunk-open", "trunk-close", "trunk-stop", "door-open", "door-close",
          "charge-port-open", "charge-port-close", "charge-cable-unlatch", "charge-start", "charge-stop",
          "set-charge-limit", "set-charging-amps", "climate-on", "climate-off", "climate-set-temp", "defrost-max",
          "battery-precondition", "seat-heater", "climate-keeper", "sentry-on", "sentry-off", "honk", "flash", "homelink",
          "keep-accessory", "speed-limit-set", "speed-limit-activate", "speed-limit-deactivate", "valet-mode",
          "pin-to-drive", "pin-to-drive-reset"}
# what the newest stored logs of car c1 said last (minutes ago, value), and what its configuration says it has
LOGGED = {"frunk_open": (26, False), "trunk_open": (26, False), "charge_port_open": (41, False), "cable_latched": (41, False),
          "charging": (41, False), "limit_pct": (190, 80), "amps": (190, 32), "hvac_on": (26, False), "set_dc": (26, 205),
          "defrost_on": (26, False), "precond_on": (26, False), "keeper": (26, "off"), "sentry_on": (26, True),
          "valet_on": (190, False), "p2d_on": (190, False), "keep_acc": (190, False), "limit_mph": (190, 85)}
# the args of each command: name -> whether it is needed (crates/carlink/src/registry.rs; tests/test_car_commands.py holds
# the two together). A command that is not here has none.
_ON, _PIN = {"on": True}, {"pin": True}
ARGS = {
    "door-open": {"door": True}, "door-close": {"door": True}, "tonneau": {"action": True}, "sunroof": {"action": True},
    "set-charge-limit": {"pct": True}, "set-charging-amps": {"amps": True},
    "climate-set-temp": {"driver_dc": True, "passenger_dc": False}, "defrost-max": _ON, "battery-precondition": _ON,
    "seat-heater": {"seat": True, "level": True}, "seat-cooler": {"seat": True, "level": True},
    "auto-seat-climate": {"seat": True, "on": True}, "steering-heater": _ON, "climate-keeper": {"mode": True},
    "bioweapon-mode": _ON, "cabin-overheat": {"on": True, "fan_only": True}, "cop-temp": {"level": True},
    "volume": {"abs_x10": False, "delta": False}, "guest-mode": _ON, "keep-accessory": _ON, "low-power-mode": _ON,
    "speed-limit-set": {"mph": True}, "speed-limit-activate": _PIN, "speed-limit-deactivate": _PIN,
    "speed-limit-clear-pin": _PIN, "valet-mode": {"on": True, "pin": False}, "pin-to-drive": {"on": True, "pin": True},
    "sw-update-schedule": {"offset_s": True}, "set-vehicle-name": {"name": True},
    "key-add": {"pub": True, "role": True, "form": True}, "key-remove": {"pub": True},
    "key-temporary": {"pub": True, "seconds": True, "role": True, "form": True},
}
# the commands that wake a sleeping car first: all but these (the music is refused then, the rest works asleep)
NO_WAKE = {"lock", "unlock", "auto-secure", "remote-start", "frunk-open", "trunk-open", "trunk-close", "trunk-stop",
           "door-open", "door-close", "tonneau", "sentry-off", "key-add", "key-remove", "key-temporary"}
SECRET = {"pin": "••••", "pub": "(a key)"}


# ------------------------------------------------------------------ the made-up car


def _state(app):
    st = app.store
    if not hasattr(st, "car_commands"):
        st.car_commands = _empty(None, 0)
        if app.cfg.control != "none":
            _scenario(app, app.cfg.control)
    return st.car_commands


def _empty(name, now):
    return {"scenario": name, "log": [], "pi": [], "keys": {}, "seq": 1043, "fails": {}, "acked": False, "told": False,
            "set_ms": now, "car": {}, "seg": 2, "gaps": [], "strangers": {}, "queue": [], "used": {}, "relock_ms": None,
            "takeover_seen": False}


def _scenario(app, name):
    """The server as `name` says, from the start: settings, pairing, the car and the two histories."""
    st, now = app.store, app.clock.now()
    pair(app, needs_repair=name == "needs-repair")
    _link_trouble(st, name, now)
    for a in st.accounts.values():   # (only where the scenario asks for a 2FA code has an account an authenticator app)
        if a.pop("two_step_made_up", None):
            a["two_step"] = False
        if name == "steps" and not a.get("two_step"):
            a.update(two_step=True, two_step_made_up=True)
    if name == "unpaired":
        del st.car_pairings["c1"]
    c = rules._car()
    sched = app.cfg.schedules != "none"
    groups = [g["group"] for g in rules.CATALOG if sched or g["group"] != "schedules"] if name != "no-groups" else []
    c.update(enabled=name not in ("off", "unpaired"), groups=groups, remote_start=True, key_mgmt=True,
             key_temporary=True, auto_off={"takeover-off": "takeover", "needs-repair": "needs_repair"}.get(name),
             admin_cc={"a1": "cc-5e6f7a8b"})
    grant = {"role": "driver", "groups": ["security", "comfort", "charging", "access"], "allow": ["flash"], "deny": [],
             "sched": "view" if sched else "none", "t2": True, "cc_slot": "cc-1a2b3c4d", "min": rules._steps(), "expires_ms": None,
             "by": "a1", "at_ms": now - 20 * 24 * HOUR}
    if name == "viewer":
        grant.update(role="viewer", groups=[], allow=[], t2=False, cc_slot=None)
    if name == "comfort-only":
        grant.update(groups=["comfort"], allow=[], t2=False, cc_slot=None)
    if name != "no-permission":
        c["grants"]["a2"] = grant
    s = {"enabled": name != "main-off", "steps": {}, "cars": {"c1": c}, "admin_gained": []}
    if name == "steps":
        c.update(car_code=True, min={"password": True, "code": False})
        s["steps"] = {a: {"password": True, "code": True} for a in ("a1", "a2")}
    if name == "no-2fa":
        c["min"] = {"password": False, "code": True}
    if name == "no-car-code":
        c.update(car_code=True, admin_cc={})
        grant["cc_slot"] = None
    with st.lock:
        st.car_control = s
        st.rev += 1
    values = {"asleep": name == "asleep", "gear": "D" if name == "driving" else "P", "locked": True, "doors_open": 0,
              "frunk_open": False, "trunk_open": False, "charge_port_open": False,
              "sentry_on": name not in ("driving", "asleep"), "hvac_on": name == "driving", "set_dc": 210,
              "charging": False, "limit_pct": 80, "amps": 32, "windows_open": False, "defrost_on": False,
              "precond_on": False, "wheel_heat": False, "cable_latched": False}
    x = st.car_commands = _empty(name, now)
    if name != "unpaired":
        x["car"] = {k: (v, "pi", now - 9_000) for k, v in values.items()}
        x["car"]["amps_max"] = (48, "can", now - 9_000)
    if name == "charging":
        x["car"].update({k: (v, "pi", now - 9_000) for k, v in (("charging", True), ("cable_latched", True),
                                                                ("charge_port_open", True), ("amps", 32))})
        x["car"]["amps_max"] = (16, "can", now - 9_000)
    if name == "open-door":
        x["car"].update(locked=(False, "pi", now - 9_000), doors_open=(1, "pi", now - 9_000))
    if name == "relock-failed":
        x["relock_ms"] = now - 1_200_000
    if name not in ("unpaired", "never-heard"):
        _past(x, now)


def pair(app, needs_repair=False):
    """Car c1 is paired with its Sentry USB (for 30 days now)."""
    st, now = app.store, app.clock.now()
    broker = mqtt_broker._t(SimpleNamespace(app=app, store=st, now=now)).mqtt_broker
    if broker is None:
        broker = st.mqtt_broker = mqtt_broker._with_carlink(SimpleNamespace(app=app, store=st, now=now))
    # (a scenario before may have turned it off, or taken the login away)
    broker.update(enabled=True, enabled_ms=broker["enabled_ms"] or now - 2 * 24 * HOUR)
    login = next((l for l in broker["logins"] if l.get("kind") == "carlink"), None) or \
        mqtt_broker.carlink_login(broker, "c1", st.car_meta("c1")["name"], now - 30 * 24 * HOUR)[0]
    if not hasattr(st, "car_pairings"):
        st.car_pairings = {}
    st.car_pairings["c1"] = {"started": None, "paired": car_control._pin(login["username"], car_control.PI_KEY,
                                                                         "0" * 16, now - 30 * 24 * HOUR)}
    login["disabled"] = False
    if needs_repair:
        car_control.needs_repair(st, "c1")


def _link_trouble(st, name, now):
    """What is wrong with the link of the Sentry USB, kept where Settings reads it too."""
    if name == "broker-off":
        st.mqtt_broker.update(enabled=False, enabled_ms=None)
    if name == "no-login":
        car_control._remove_logins(st, lambda l: l.get("car") == "c1")
    if name == "not-verified":
        # (its first answer never comes here)
        st.car_pairings["c1"]["paired"].update(pinned_ms=now - 30_000, silent=True)


def _past(x, now):
    """What was sent before: by the admin, the driver and a scheduled command, and the Sentry USB's own log of it."""
    admin, driver = {"kind": "account", "id": "a1"}, {"kind": "account", "id": "a2"}
    sched = {"kind": "sched", "name": "Warm the cabin on workdays"}
    rows = [  # (how long ago, who, verb, args, status, code, took_ms, how it was confirmed, in the Sentry USB's log)
        (26 * HOUR, admin, "wake", {}, "done", "ok", 8200, "reported", True),
        (25 * HOUR, driver, "climate-set-temp", {"driver_dc": 215, "passenger_dc": 215}, "done", "ok", 2100,
         "confirmed", True),
        (20 * HOUR, sched, "climate-on", {}, "done", "ok", 11400, "confirmed", True),
        (9 * HOUR, driver, "trunk-open", {}, "refused", "not_in_park", 300, None, True),
        (6 * HOUR, admin, "set-charge-limit", {"pct": 80}, "done", "already", 1500, "already", True),
        (5 * HOUR, admin, "unlock", {}, "done", "ok", 1900, "reported", True),
        (3 * HOUR + 600_000, admin, "honk", {}, "failed", "timeout", 20000, None, False),
    ]
    # (an older segment, from before it was paired again; then this one, whose oldest entries it no longer keeps)
    x["pi"] += [{"segment": 1, "n": 1, "at_ms": now - 31 * 24 * HOUR, "kind": "pair", "what": "paired"},
                {"segment": 1, "n": 2, "at_ms": now - 30 * 24 * HOUR - 600_000, "kind": "pair", "what": "unpaired"}]
    n = 5490
    x["gaps"] = [{"seg": 2, "kind": "rotated", "from_n": 1, "to_n": n - 1, "at_ms": now - 27 * HOUR}]
    x["pi"].append({"segment": 2, "n": n, "at_ms": now - 27 * HOUR, "kind": "boot", "version": "2.4.1"})
    for kind, more in (("sched", {"ver": 407, "origin": "car", "items_changed": ["ch-1765300000"]}),
                       ("kill", {"what": "master_off", "ids": ["01JE0000000000000000000000"], "more": 1}),
                       ("relock", {"id": "01JE0000000000000000000000", "why": "no_door", "status": "failed", "code": "internal",
                                   "attempts": 0, "dropped": "master_off"})):
        n += 1
        x["pi"].append({"segment": 2, "n": n, "at_ms": now - 27 * HOUR + (n - 5490) * 1000, "kind": kind, **more})
    for ago, who, verb, args, status, code, took, how, logged in rows:
        n += 1
        at, after = now - ago, _after(verb, args) if status == "done" else {}
        c = _row(x, who, verb, args, at)
        c.update(status=status, code=code, accepted_ms=None if status == "refused" else at + 260, final_ms=at + took,
                 took_ms=took, in_pi_log=logged, after=after)
        if how:
            c["confirm"] = {"state": how, "source": {"confirmed": "can", "reported": "pi"}.get(how),
                            "at_ms": at + took + 900}
        if logged:
            x["pi"].append(_entry(n, c))
        if verb == "unlock":
            n += 1
            x["pi"].append({"segment": 2, "n": n, "at_ms": at + 62_000, "kind": "relock", "id": c["id"],
                            "why": "no_door", "status": "done", "code": "ok", "attempts": 1})
    x["pi"] += [{"segment": 2, "n": n + 1, "at_ms": now - 2 * HOUR, "kind": "dropped", "count": 3,
                 "reasons": {"old_seq": 3}},
                # (an entry between the two is missing here)
                {"segment": 2, "n": n + 3, "at_ms": now - HOUR, "kind": "cmd", "id": "01JF0000000000000000000000",
                 "verb": "flash", "status": "done", "code": "ok", "actor": "a0000000"}]
    x["gaps"].append({"seg": 2, "kind": "gap", "from_n": n + 2, "to_n": n + 2, "at_ms": now - HOUR})
    x["strangers"] = {"01JF0000000000000000000000": now - HOUR}


def _row(x, actor, verb, args, now, car="c1", deadline_ms=DEADLINE_MS):
    x["seq"] += 1
    cid = _ulid(now, int(hashlib.sha256(f"{now}-{x['seq']}".encode()).hexdigest()[:20], 16))
    c = {"id": cid, "car": car, "verb": verb, "args": {k: SECRET.get(k, v) for k, v in args.items()}, "actor": actor,
         "tier": tier(verb, args), "group": group(verb, args), "status": "queued", "code": None, "msg": "",
         "sent_ms": now, "accepted_ms": None, "final_ms": None, "exec_deadline_ms": now + deadline_ms, "took_ms": None,
         "woke": None, "attempts": None, "before": {}, "after": {}, "confirm": None, "late": False, "late_status": None,
         "conflict": False, "sched": None, "in_pi_log": None, "waiting": False, "cancel_why": None, "cancel_told": None}
    x["log"].append(c)
    return c


def _entry(n, c):
    return {"segment": 2, "n": n, "at_ms": c["final_ms"], "kind": "cmd", "id": c["id"], "verb": c["verb"],
            "status": c["status"], "code": c["code"], "actor": "a1234567"}


def tier(verb, args):
    if verb == "wake":
        return 0
    if verb == "tonneau":
        return {"open": 2, "close": 1}.get(args.get("action"), 0)
    if verb == "sunroof":
        return 0 if args.get("action") == "close" else 2
    if verb == "climate-keeper":
        return 1 if args.get("mode") == "dog" else 0
    return rules.ROW[verb]["tier"]


def group(verb, args):
    if verb == "wake":
        return "basic"
    return "comfort" if verb == "sunroof" and args.get("action") == "close" else rules.ROW[verb]["group"]


def _after(verb, args):
    if verb in BY_ARG:
        key, arg = BY_ARG[verb]
        return {key: args[arg]}
    if verb == "cabin-overheat":
        return {"cop": "off" if not args.get("on") else "fan_only" if args.get("fan_only") else "on"}
    if verb == "tonneau":
        return {} if args["action"] == "stop" else {"tonneau_open": args["action"] == "open"}
    if verb == "sunroof":
        return {"sunroof_pct": {"close": 0, "vent": 10, "open": 100}[args["action"]]}
    if verb == "volume" and "abs_x10" in args:
        return {"volume": args["abs_x10"]}
    return dict(TARGET.get(verb, {}))


# ------------------------------------------------------------------ who may do what (F.3)


def _why_not(req, car, verb, args):
    """None, or the reason of a 403 not_allowed."""
    s, a = rules._settings(req.store), req.account
    c = rules._of(s, car)
    if not s["enabled"]:
        return "control_off"
    if rules._pairing(req, car) in ("unpaired", "awaiting_pi_key", "needs_repair"):
        return "unpaired"
    g, row = group(verb, args), rules.ROW.get(verb)
    on = bool(set(c["groups"]) - {"schedules"}) if g == "basic" else g in c["groups"]
    flag = {"remote-start": "remote_start", "key-add": "key_mgmt", "key-remove": "key_mgmt",
            "key-temporary": "key_temporary"}.get(verb)
    if not c["enabled"] or c["auto_off"] or not on or verb in c["verbs_off"] or flag and not c[flag]:
        return "car_off"
    if a["role"] == "admin":
        return None
    grant = c["grants"].get(a["id"])
    if g == "schedules" and grant and not rules._expired(grant, req.now):
        return None if grant["sched"] == "edit" else "group_not_granted"
    if not grant or grant["role"] != "driver" or verb in grant["deny"]:
        return "group_not_granted"
    if rules._expired(grant, req.now):
        return "expired_grant"
    if row and row["admin_only"] or g in rules.ADMIN_GROUPS:
        return "admin_only"
    if not (g in grant["groups"] or verb in grant["allow"] or verb == "wake" and (grant["groups"] or grant["allow"])):
        return "group_not_granted"
    return "t2_not_granted" if tier(verb, args) >= 2 and not grant["t2"] else None


CASES = {"sunroof": [{"action": "open"}, {"action": "close"}], "tonneau": [{"action": "open"}, {"action": "close"}],
         "climate-keeper": [{"mode": "dog"}, {"mode": "off"}]}


def _verbs(req, car):
    """Every verb the account may use and the Sentry USB knows, once for each group it can be in."""
    out, few = [], _state(req.app)["scenario"] == "few"
    for verb in ["wake", *rules.ROW]:
        if verb.startswith(("sched-", "warmup-")) or few and "seat" in verb:
            continue
        fits = {}
        for args in CASES.get(verb, [{}]):
            if _why_not(req, car, verb, args) is None:
                g = group(verb, args)
                fits[g] = max(tier(verb, args), fits.get(g, 0))
        out += [{"verb": verb, "tier": t, "group": g} for g, t in fits.items()]
    return out


def _seen(req, car):
    """The account's control role on the car, else the 404 of a car it does not see."""
    _state(req.app)
    role = rules._role(req, rules._settings(req.store), req.account, car)
    if role is None:
        raise no_such_car()
    return role


def _steps(req, car):
    x = _state(req.app)
    asked = rules._asked(rules._settings(req.store), req.account, car)
    if car == "c1" and x["scenario"] == "pi-car-code" and x["told"]:
        asked["car_code"] = True
    return asked


# ------------------------------------------------------------------ reading


def _link(x, now):
    """What the Sentry USB's last status said, as of `now`."""
    sc = x["scenario"]
    age = None if sc in (None, "never-heard", "unpaired") else \
        3 * HOUR + now - x["set_ms"] if sc in ("offline", "needs-repair") else \
        600_000 + now - x["set_ms"] if sc in ("broker-off", "no-login") else 4_000 + (now - x["set_ms"]) % 30_000
    if sc == "not-verified":
        age = None
    heard, down = age is not None, sc == "ble-down" or sc in BLE_WHY
    online = heard and age <= FRESH_MS
    return {
        "online": online, "status_age_ms": age, "ble": None if not heard else "error" if down else "connected",
        "ble_why": BLE_WHY.get(sc) if heard else None, "sched_off": "tz_unknown" if heard and sc == "no-zone" else None,
        "rssi": -58 if online and not down else None,
        "session": {"vcsec": not down, "infotainment": not down and sc != "asleep"} if heard else None,
        "clock_synced": sc != "clock" if heard else None,
        "clock_skew_ms": None if not heard else 12_000 if sc == "skew" else 180, "server_clock_ok": sc != "server-clock",
        "control_on": sc != "pi-off" if heard else None,
        "takeover_ms": x["set_ms"] - (HOUR if sc == "takeover" else 600_000) if sc in ("takeover", "takeover-off") else None,
    }


def _live(app, car):
    """(the state of the car's Sentry USB, what its last status said): the schedules' own one while only those are on."""
    from . import schedules
    x, now = _state(app), app.clock.now()
    if car != "c1" or "c1" not in getattr(app.store, "car_pairings", {}):
        x = _empty(None, 0)
    elif x["scenario"] is None and schedules._state(app.store):
        return x, schedules.link(app)
    return x, _link(x, now)


def _banners(word, link, gear, admin, x, now):
    """Why buttons are off, as the server says it."""
    out, at = [], None if link["status_age_ms"] is None else now - link["status_age_ms"]

    def add(code, when, **more):
        out.append({"code": code, "at_ms": when, **more})
    if word in ("unpaired", "needs_repair"):
        add(word, None)
    else:
        if word != "on":
            add("control_off", None)
        sc = x["scenario"]
        if word == "on" and sc == "no-groups":
            add("no_groups", None)
        if sc in ("not-verified", "broker-off", "no-login"):
            add(sc.replace("-", "_"), None)
        elif not link["online"]:
            add("pi_offline", at)
        else:
            for code, is_so in (("pi_control_off", link["control_on"] is False), ("ble_down", link["ble"] != "connected"),
                                ("not_in_park", gear not in (None, "P")),
                                ("clock", link["clock_synced"] is False or abs(link["clock_skew_ms"]) > 3000)):
                if is_so:
                    add(code, now if code == "not_in_park" else at)
        if not link["server_clock_ok"]:
            add("server_clock", now)
    if x["relock_ms"] is not None:
        add("relock_failed", x["relock_ms"])
    if link["takeover_ms"] is not None and not x["takeover_seen"]:
        add("takeover", link["takeover_ms"], **({"address": "192.0.2.44"} if admin else {}))
    if bad_signature(x):
        add("bad_signature", bad_signature(x))
    if admin and x["strangers"]:
        add("not_in_history", max(x["strangers"].values()), ids=list(x["strangers"]))
    return out


def bad_signature(x):
    """Since when a message that the Sentry USB did not sign waits for an admin (ms), or None. Every new command and
    edit is refused until then; what is under way goes on."""
    return x["set_ms"] - 900_000 if x["scenario"] == "bad-signature" and not x["acked"] else None


BAD_SIGNATURE = ("Something came over this car's link that its Sentry USB did not sign. Nothing new is sent until an admin "
                 "has checked it on the car's Controls tab.")


def _pi_verbs(x):
    return [v for v in ("wake", *rules.ROW) if x["scenario"] != "few" or "seat" not in v]


def _allow(x):
    if x["scenario"] == "pi-no-groups":
        return []
    return ["security", "comfort"] if x["scenario"] == "few" else \
        [g["group"] for g in rules.CATALOG if x["scenario"] != "no-zone" or g["group"] != "schedules"]


def own_switches(app, car):
    """What the Sentry USB's last status says of its own switches, for the settings; None while it was not heard."""
    x, link = _live(app, car)
    if link["status_age_ms"] is None:
        return None
    asks = x["scenario"] == "steps" or x["told"]
    return {"status_age_ms": link["status_age_ms"], "online": link["online"], "control_on": link["control_on"],
            "allow": _allow(x), "car_code_required": asks, "car_code_slots": 2 if asks else 0,
            "remote_start": "remote-start" in _pi_verbs(x), "key_add": "key-add" in _pi_verbs(x),
            "key_remove": "key-remove" in _pi_verbs(x), "key_temporary": "key-temporary" in _pi_verbs(x), "version": "2.4.1"}


def _car_values(x, now):
    """Each value with its source and its age: the Sentry USB reads them again for every status while it can."""
    age, out = _link(x, now)["status_age_ms"], {}
    if age is None:
        return out
    for k, (v, source, at) in x["car"].items():
        if source == "pi":
            at = x["set_ms"] - 600_000 if x["scenario"] == "ble-down" or x["scenario"] in BLE_WHY else max(at, now - age - 4_000) if age < HOUR else now - age
        out[k] = {"value": v, "source": source, "age_ms": max(0, now - at)}
    if x["scenario"] == "driving":
        out["gear"] = {"value": "D", "source": "can", "age_ms": 2_000}
    return out


def control(req):
    from . import schedules
    car = req.params["car"]
    role, s = _seen(req, car), rules._settings(req.store)
    pairing, c, now = rules._pairing(req, car), rules._of(s, car), req.now
    live, link = _live(req.app, car)
    word = "unpaired" if pairing in ("unpaired", "awaiting_pi_key") else "needs_repair" if pairing == "needs_repair" else \
        "off" if not s["enabled"] else c["auto_off"] or ("on" if c["enabled"] else "car_off")
    asked, least = _steps(req, car), rules._minimum(s, req.account, car)
    heard = link["status_age_ms"] is not None
    own = live["scenario"] is None and heard
    values = schedules.car_values(req.app, link) if own else _car_values(live, now)
    gear = (values.get("gear") or {}).get("value")
    return {
        "car": car, "role": role, "verbs": [] if role == "viewer" else _verbs(req, car),
        "steps": {**{k: asked[k] for k in ("password", "code", "car_code")}, "car_code_slot": asked["slot"],
                  "set_by_admin": [k for k in ("password", "code", "car_code") if asked[k] and least.get(k, True)]},
        "reachability": {"control": word, **link},
        "car_state": values,
        "limits": _limits(live, req, now),
        "driver_right": None if live["scenario"] is None else live["scenario"] == "right-hand",
        "pi": {"version": "2.4.1" if heard else None, "allow": _allow(live) if heard else [], "clock_synced": link["clock_synced"],
               "car_code_required": live["scenario"] == "steps" or live["told"] if heard else None, "relock_s": 60,
               "verbs": _pi_verbs(live) if heard else []},
        "pending": [r["id"] for r in _mine(req, car) if r["status"] in LIVE],
        "banners": _banners(word, link, gear, role == "admin", live, now),
    }


def _used(x, kind, now):
    """When the commands that still count for a limit went."""
    x["used"][kind] = [t for t in x["used"].get(kind, []) if now - t < LIMITS[kind][1]]
    return x["used"][kind]


def _next_ms(x, kind, now):
    """When the next one may go: None while some are left."""
    at, (most, window) = _used(x, kind, now), LIMITS[kind]
    return None if len(at) < most else at[-most] + window


def _limits(x, req, now):
    out = {}
    for kind in LIMITS:
        out |= {f"{kind}_left": max(0, LIMITS[kind][0] - len(_used(x, kind, now))), f"{kind}_next_ms": _next_ms(x, kind, now)}
    if x["scenario"] is None:
        out |= {"opening_left": None, "opening_next_ms": None}
    if x["scenario"] == "openings-used":
        out |= {"opening_left": 0, "opening_next_ms": None}
    return {**out, "steps_locked_until_ms": _locked(x, req.account["id"], now)}


def _locked(x, account, now):
    """Until when the risky commands of an account are blocked after wrong tries, or None."""
    fails = [t for t in x["fails"].get(account, []) if now - t < HOUR]
    return fails[-1] + HOUR if len(fails) >= 5 else None


def last_known(req):
    """What the car's newest stored logs said last, whatever its Sentry USB says now. Only car c1's are made up, and as on
    the real server a car that is not paired has none."""
    car = req.params["car"]
    _seen(req, car)
    own = car == "c1" and bool(getattr(req.store, "car_pairings", {}).get(car, {}).get("paired"))
    return {"state": {k: {"value": v, "source": "smo", "at_ms": req.now - ago * 60_000}
                      for k, (ago, v) in (LOGGED if own else {}).items()},
            # (the most it took when it last charged)
            "amps_max": {"value": 32, "source": "smo", "at_ms": req.now - 190 * 60_000} if own else None,
            "fitted": {"homelink": True if own else None, "rear_seat_heat": True if own else None}}


def _mine(req, car):
    """The commands of the car the account may see: an admin every one, a driver its own, a viewer none."""
    if rules._role(req, rules._settings(req.store), req.account, car) == "viewer":
        return []
    rows = [c for c in _state(req.app)["log"] if c["car"] == car]
    return rows if req.account["role"] == "admin" else [c for c in rows if c["actor"].get("id") == req.account["id"]]


def _shown(req, c):
    out = {k: v for k, v in c.items() if k not in ("actor", "pi_only")}
    if c["status"] in LIVE and not c["waiting"] and req.now > c["exec_deadline_ms"] + 10_000:
        out["status"] = "unknown"
    out["answer_by_ms"] = c["exec_deadline_ms"] + 10_000   # when it is given up at the latest (the real server: a minute)
    out["actor"] = None
    if req.account["role"] == "admin":
        a, who = c["actor"], req.store.accounts.get(c["actor"].get("id"))
        # (an admin of some cars is not told of an account that has others too)
        hidden = bool(who) and not _account_seen(req, who)
        out["actor"] = {"kind": a["kind"], "name": a.get("name") or (who["name"] if who and not hidden else None),
                        "hidden": hidden}
    else:
        out["in_pi_log"] = None
    return out


def _whole(req, name, default, least, most):
    raw = req.q(name)
    if raw is None:
        return default
    if not raw.isascii() or not raw.isdigit() or not least <= int(raw) <= most:
        raise ApiError(400, "bad_input", "Some values are not valid. See fields.",
                       fields={name: f"A whole number from {least} to {most}."})
    return int(raw)


def history(req):
    car = req.params["car"]
    _seen(req, car)
    limit, before = _whole(req, "limit", 50, 1, 100), req.q("before")
    rows = sorted((c for c in _mine(req, car) if not before or c["id"] < before), key=lambda c: c["id"], reverse=True)
    items, more = rows[:limit], len(rows) > limit
    end = items[-1]["id"] if more else None
    if _state(req.app)["scenario"] == "sparse-history":
        # (as the real server, which looks through so many hours for one answer)
        least = _ulid((_time_of(before) if before else req.now) - 6 * HOUR, 0)
        near = [c for c in items if c["id"] >= least]
        if len(near) < len(rows) and len(near) < limit:
            items, more, end = near, True, least
    # next: what to send as `before` for the next ones
    return {"items": [_shown(req, c) for c in items], "more": more, "next": end}


def _ulid(ms, rest):
    n, out = (ms << 80) | rest, ""
    for _ in range(26):
        n, out = n >> 5, ULID[n & 31] + out
    return out


def _time_of(cid):
    n = 0
    for ch in cid[:10]:
        n = n * 32 + ULID.index(ch)
    return n


def one(req):
    car = req.params["car"]
    _seen(req, car)
    c = next((c for c in _mine(req, car) if c["id"] == req.params["id"]), None)
    if c is None:
        raise ApiError(404, "not_found", "No such command.")
    until, was = time.monotonic() + _whole(req, "wait", 0, 0, 10), c["status"]
    while c["status"] == was and was in LIVE and time.monotonic() < until:
        time.sleep(0.05)
    return _shown(req, c)


def pi_log(req):
    car = req.params["car"]
    role, x = _seen(req, car), _state(req.app)
    limit = _whole(req, "limit", 50, 1, 100)
    before, seg = _whole(req, "before_n", 1 << 53, 1, 1 << 53), _whole(req, "segment", x["seg"], 1, (1 << 32) - 1)
    rows = [e for e in reversed(x["pi"]) if car == "c1" and (e["segment"] < seg or e["segment"] == seg and e["n"] < before)]
    if role != "admin":
        own = {c["id"] for c in _mine(req, car)}
        rows = [{k: v for k, v in e.items() if k != "actor"} for e in rows
                if e["kind"] in ("cmd", "sched") and e.get("id") in own]
    gaps = x["gaps"] if role == "admin" else []

    def flags(e):
        out = ["not_in_history"] if role == "admin" and e.get("id") == "01JF0000000000000000000000" else []
        return out + [g["kind"] for g in gaps
                      if g["kind"] != "rotated" and g["seg"] == e["segment"] and g["from_n"] <= e["n"] <= g["to_n"]]
    items, more = [{**e, "flags": flags(e)} for e in rows[:limit]], len(rows) > limit
    return {"items": items, "more": more, "gaps": gaps,
            "next": {"segment": items[-1]["segment"], "before_n": items[-1]["n"]} if more else None}


# ------------------------------------------------------------------ sending


def _bad(field, why):
    raise ApiError(400, "bad_args", f'The command\'s "{field}" can\'t be sent ({why}).', fields={field: why},
                   extra={"field": field, "why": why})


WORDS = {"seat": ("fl", "fr", "rl", "rc", "rr", "3l", "3r"), "mode": ("off", "keep", "dog", "camp"),
         "door": ("driver_front", "passenger_front", "driver_rear", "passenger_rear"),
         "role": ("driver", "charging_manager", "vehicle_monitor"), "form": ("ios_device", "android_device", "cloud_key")}
RANGE = {"pct": (50, 100), "amps": (1, 48), "driver_dc": (150, 280), "passenger_dc": (150, 280), "level": (0, 3),
         "abs_x10": (0, 110), "delta": (-1, 1), "mph": (50, 120), "offset_s": (0, 86_400), "seconds": (60, 604_800)}


def _check(verb, args):
    if not isinstance(args, dict):
        _bad("args", "not_an_object")
    known = ARGS.get(verb, {})
    for k in args:
        if k not in known:
            _bad(k, "unknown_field")
    for k, needed in known.items():
        if needed and k not in args:
            _bad(k, "missing")
    for k, v in args.items():
        words = ("low", "medium", "high") if verb == "cop-temp" and k == "level" else \
            {"tonneau": ("open", "close", "stop"), "sunroof": ("vent", "open", "close")}[verb] if k == "action" else WORDS.get(k)
        if words and v not in words:
            _bad(k, "not_in_list")
        if not words and k in RANGE and not (type(v) is int and RANGE[k][0] <= v <= RANGE[k][1]):
            _bad(k, "out_of_range" if type(v) is int else "not_an_integer")
        if k in ("on", "fan_only") and type(v) is not bool:
            _bad(k, "not_a_bool")
        if k == "pin" and not (isinstance(v, str) and re.fullmatch(r"[0-9]{4}", v)):
            _bad("pin", "bad_pin")
        if k == "pub" and not (isinstance(v, str) and re.fullmatch(r"B[A-Za-z0-9_-]{86}", v)):
            _bad("pub", "bad_pub")
        if k == "name" and not (isinstance(v, str) and 0 < len(v) <= 20 and v == v.strip() and v.isprintable()):
            _bad("name", "bad_name")
    if verb == "volume" and len(args) != 1:
        _bad("abs_x10", "missing" if not args else "not_for_this_command")
    if verb == "valet-mode" and args["on"] and "pin" not in args:
        _bad("pin", "missing")


def send(req):
    car, st, x = req.params["car"], req.store, _state(req.app)
    if (req.headers.get("Content-Type") or "").split(";")[0].strip() != "application/json":
        raise ApiError(415, "json_only", "Send JSON.")
    key = req.headers.get("Idempotency-Key") or ""
    if not KEY.fullmatch(key):
        raise ApiError(400, "bad_input", "Some values are not valid. See fields.",
                       fields={"Idempotency-Key": "16 to 64 letters, digits, - or _."})
    body = _object(req.body)
    if car not in rules._cars_seen(req):
        raise no_such_car()
    digest = hashlib.sha256(req.body).hexdigest()
    old = x["keys"].get((req.account["id"], key))
    if old:
        if old[0] != digest:
            raise conflict("idempotency_mismatch", "This key was used for another command.")
        return Response(202, json_bytes({**old[1], "replayed": True}))
    verb, args = body.get("verb"), body.get("args", {})
    if not isinstance(verb, str) or verb != "wake" and verb not in rules.ROW or verb.startswith(("sched-", "warmup-")):
        raise ApiError(400, "unknown_verb", "No such command.")
    _check(verb, args)
    t, g = tier(verb, args), group(verb, args)
    given = next((k for k in ("confirm", "car_code") if body.get(k) is not None), None)
    if t < 2 and given:
        _bad(given, "not_for_this_command")
    why = _why_not(req, car, verb, args)
    if why:
        raise ApiError(403, "not_allowed", "This account may not send this command to this car.", extra={"reason": why})
    _gates(req, car, x, verb, args)
    cc = _step_checks(req, car, x, body) if t == 2 else None
    _take(x, req.now, verb, args, t)
    waits, queue = bool(x["queue"]) or _running(x, req.now) is not None, x["queue"]
    c = _row(x, {"kind": "account", "id": req.account["id"]}, verb, args, req.now, car)
    c["waiting"] = waits
    if c["waiting"] and verb == "lock":
        # (after a lock nothing is opened: what waits to open the car is not sent)
        for q in [q for q in queue if q["c"]["verb"] in OPENING]:
            queue.remove(q)
            q["c"].update(waiting=False, status="cancelled", code="cancelled", final_ms=req.now, attempts=0,
                          cancel_why="superseded", msg="It was not sent: a later press took its place.")
            _tell(req.app, q["c"])
    if c["waiting"]:
        queue.insert(sum(_first(q["c"]) for q in queue) if _first(c) else len(queue), {"c": c, "args": args, "cc": cc})
        if x["scenario"] == "server-restarted":
            _later(req.app, 0.5, lambda: _waited(req.app, x, c, "server_restarted", "The server was restarted, so this one was "
                                                 "not sent. Press again if you still want it."))
        _later(req.app, WAIT_MS / 1000, lambda: _waited(req.app, x, c))
    answer = {"id": c["id"], "status": "queued", "waiting": c["waiting"], "verb": verb, "tier": t,
              "exec_deadline_ms": c["exec_deadline_ms"], "replayed": False}
    x["keys"][(req.account["id"], key)] = (digest, answer)
    if not c["waiting"]:
        _play(req.app, x, c, args, cc)
    return Response(202, json_bytes(answer))


def _first(c):
    return (c["verb"], c["args"].get("action")) in FIRST


def _running(x, now):
    """The command the Sentry USB works on: it is done with one that ended, or whose time passed."""
    return next((c for c in x["log"] if c["status"] in LIVE and not c["waiting"] and not c.get("pi_only")
                 and now <= c["exec_deadline_ms"]), None)


def _counts(verb, args, t):
    """The limits a command counts for."""
    if (verb, args.get("action")) in FIRST:
        return []
    opens = verb in OPENING or verb == "tonneau" and args["action"] == "open" or verb == "sunroof" and args["action"] != "close"
    return ["car", *(["risky"] if t == 2 else []), *(["opening"] if opens else []), *(["alert"] if verb in ALERTS else [])]


def _take(x, now, verb, args, t):
    """One went for each limit it counts for; 429 when one of them is used up."""
    kinds = _counts(verb, args, t)
    waits = [(_next_ms(x, k, now), k) for k in kinds if _next_ms(x, k, now) is not None]
    if x["scenario"] == "openings-used" and "opening" in kinds:
        raise ApiError(429, "rate_limited", "Too many commands in a short time.", extra={"retry_after_s": 600})
    if waits:
        at, _ = max(waits)
        raise ApiError(429, "rate_limited", "Too many commands in a short time.",
                       extra={"retry_after_s": max(1, -(-(at - now) // 1000))})
    for k in kinds:
        _used(x, k, now).append(now)


def _later(app, delay, fn):
    t = threading.Timer(delay, fn)
    t.daemon = True
    t.start()


def _next(app, x):
    """The command before is over: the next one that waits goes out now."""
    with app.write_lock:
        now = app.clock.now()
        if app.store.car_commands is not x or not x["queue"] or _running(x, now):
            return
        q = x["queue"].pop(0)
        q["c"].update(waiting=False, exec_deadline_ms=now + DEADLINE_MS)
    _tell(app, q["c"])
    _play(app, x, q["c"], q["args"], q["cc"])


def _drop_waiting(app, x, why):
    """What waits may not go any more (control was turned off, a permission went): it never went out. Under the write lock."""
    now, gone, x["queue"] = app.clock.now(), [q["c"] for q in x["queue"]], []
    for c in gone:
        c.update(waiting=False, status="cancelled", code="cancelled", final_ms=now, attempts=0, cancel_why=why,
                 msg="It was not sent: it may not run any more.")
        _later(app, 0, lambda c=c: _tell(app, c))


def _waited(app, x, c, code="waited_too_long", msg=""):
    """It could not go out in time: nothing is sent for a press that long ago."""
    with app.write_lock:
        if not c["waiting"] or app.store.car_commands is not x:
            return
        x["queue"] = [q for q in x["queue"] if q["c"] is not c]
        now = app.clock.now()
        c.update(waiting=False, status="failed", code=code, msg=msg, final_ms=now, took_ms=now - c["sent_ms"], attempts=0)
    _tell(app, c)


def _object(raw):
    try:
        body = json.loads(raw or b"")
    except ValueError:
        body = None
    if not isinstance(body, dict):
        raise ApiError(400, "bad_input", "The body must be a JSON object.")
    return body


def _step_checks(req, car, x, body):
    """The steps the car and the account ask for; gives the car code when one is asked for."""
    asked, me, given = _steps(req, car), req.account, body.get("confirm") or {}
    fails, until = x["fails"].setdefault(me["id"], []), _locked(x, me["id"], req.now)
    if until:
        raise ApiError(403, "t2_locked", "Too many wrong passwords or codes: risky commands are blocked for your account "
                                         "for an hour.", extra={"until_ms": until})
    if asked["code"] and not me.get("two_step"):
        raise ApiError(403, "two_step_needed", "This asks for a 2FA code, and this account has no authenticator app.")
    if asked["car_code"] and not asked["slot"]:
        raise ApiError(403, "no_car_code_slot", "This account has no car code on this car.")
    have = {"password": given.get("password"), "code": given.get("code"), "car_code": body.get("car_code")}
    needs = [k for k in have if asked[k]]
    if any(not have[k] for k in needs):
        raise ApiError(403, "step_needed", "This command asks for more.", extra={"needs": needs})
    # any six digits but 000000 are a right 2FA code here: the mock has no authenticator
    if asked["password"] and have["password"] != me.get("password", DEV_PASSWORD) or \
            asked["code"] and (not re.fullmatch(r"[0-9]{6}", str(have["code"])) or have["code"] == "000000"):
        fails.append(req.now)
        left, until = max(0, 5 - len([t for t in fails if req.now - t < HOUR])), _locked(x, me["id"], req.now)
        raise ApiError(403, "step_failed", "The password or the code is wrong.",
                       extra={"left": left, **({"until_ms": until} if until else {})})
    if asked["car_code"] and not re.fullmatch(r"[0-9]{6}", str(have["car_code"])):
        _bad("car_code", "six digits, as text")
    return have["car_code"] if asked["car_code"] else None


def _gates(req, car, x, verb, args):
    from . import schedules
    live, link = _live(req.app, car)
    sc = live["scenario"]
    if bad_signature(live):
        raise conflict("bad_signature", BAD_SIGNATURE)
    if not link["online"]:
        raise conflict("pi_offline", "The Sentry USB in the car is offline.")
    if not link["control_on"]:
        raise conflict("pi_control_off", "Control is off on the Sentry USB.")
    if link["ble"] != "connected":
        raise ApiError(409, "ble_down", "The Sentry USB has no Bluetooth link to the car.", extra={"ble": link["ble"], **({"ble_why": link["ble_why"]} if link["ble_why"] else {})})
    if not link["clock_synced"]:
        raise conflict("clock_skew", "The Sentry USB's clock is not synced yet.")
    if sc == "skew":
        raise ApiError(409, "clock_skew", "The Sentry USB's clock is off by 12 s.", extra={"skew_ms": 12_000})
    if not link["server_clock_ok"]:
        raise conflict("server_clock", "This server's own clock is not synced: a command would carry a wrong time.")
    gear = "D" if sc == "driving" else schedules.car_values(req.app, link)["gear"]["value"] if sc is None else "P"
    if gear != "P" and verb != "wake":
        raise ApiError(409, "not_in_park", f"The car is in {gear}.", extra={"gear": gear})
    for c in x["log"]:
        end = c["exec_deadline_ms"] + 10_000
        if c["status"] in LIVE and not c["waiting"] and end < req.now < end + 120_000 and c["verb"] == verb:
            raise conflict("pending_unknown", "The last try got no answer.")
    if _running(x, req.now) and len(x["queue"]) >= WAITING:
        own = [c for c in x["log"] if c["waiting"] and (req.account["role"] == "admin" or c["actor"].get("id") == req.account["id"])]
        raise ApiError(409, "busy", "Too many commands wait already.", extra={"verb": own[0]["verb"]} if own else {})


def log(x, c):
    """The Sentry USB writes a command that ended into its own log."""
    x["pi"].append(_entry(x["pi"][-1]["n"] + 1 if x["pi"] else 1, c))


def _play(app, x, c, args, cc):
    """The answers of the Sentry USB, by real time, each with its `command` event."""
    sc, after = x["scenario"], _after(c["verb"], args)

    def step(delay, change):
        def run():
            with app.write_lock:
                if app.store.car_commands is not x or change() is False:
                    return
            _tell(app, c)
            if c["status"] not in LIVE and not c["confirm"]:
                _next(app, x)
        _later(app, delay, run)

    def accepted():
        c.update(status="accepted", code="ok", accepted_ms=app.clock.now())

    def final(status, code, msg=""):
        def change():
            if c["status"] not in LIVE:
                return False
            now = app.clock.now()
            before = {k: x["car"][k][0] if k in x["car"] else None for k in after}
            c.update(status=status, code=code, msg=msg, final_ms=now, took_ms=max(0, now - c["sent_ms"]), before=before,
                     after=after if status == "done" else before, in_pi_log=True, woke=sc == "asleep", attempts=1)
            if status == "done":
                x["car"].update({k: (v, "pi", now) for k, v in after.items()})
                if c["verb"] == "volume" and "delta" in args and "volume" in x["car"]:
                    x["car"]["volume"] = (min(110, max(0, x["car"]["volume"][0] + 5 * args["delta"])), "pi", now)
                if c["verb"] not in NO_WAKE:
                    x["car"]["asleep"] = (False, "pi", now)
                if c["verb"] == "lock":
                    x["relock_ms"] = None
            log(x, c)
            return True
        return change

    def confirm(state, source):
        def change():
            now = app.clock.now()
            c["confirm"] = {"state": state, "source": source, "at_ms": now}
            if source == "can":
                x["car"].update({k: (v, "can", now) for k, v in after.items()})
        return change

    if cc is not None and cc != "123456":
        return step(0.3, final("refused", "car_code_wrong"))
    if sc == "pi-car-code" and c["tier"] == 2 and cc is None:
        x["told"] = True
        return step(0.3, final("refused", "car_code_needed"))
    def lost():
        # (no final came: the server gives it up 10 s after its deadline, and says so)
        if c["status"] not in LIVE:
            return False
        c["status"] = "unknown"
        return True
    if sc in ("silent", "unknown"):
        # (its time passed: the next one may go)
        _later(app, DEADLINE_MS / 1000 + 0.2, lambda: _next(app, x))
        step(DEADLINE_MS / 1000 + 10, lost)
    if sc == "silent":
        return None
    step(0.3, accepted)
    asleep = x["car"].get("asleep", (False,))[0]
    if sc == "asleep" and asleep and (c["verb"] == "volume" or c["verb"].startswith("media-")):
        return step(0.6, final("refused", "precondition", "the car is asleep"))
    if c["verb"] == "charge-port-open" and x["car"].get("cable_latched", (False,))[0]:
        return step(0.9, final("refused", "precondition", "a charge cable is plugged in; use Release cable"))
    end = 3.2 if asleep and c["verb"] not in NO_WAKE else 1.6
    if sc == "unknown":
        return None
    if sc == "refused":
        # (the car's own words, as text only: a page must never run them)
        return step(end, final("refused", "car_refused", "cabin_comfort_disabled <img src=x onerror=alert(1)>"))
    if sc == "restarted":
        return step(end, final("failed", "internal", "Pi restarted during the command; it may have happened"))
    if sc == "timeout":
        return step(end, final("failed", "timeout"))
    if sc == "late":
        def ran():
            c.update(late=True, late_status="done")
        step(end, final("cancelled", "cancelled", "control was turned off"))
        return step(end + 0.4, ran)
    if sc in MAYBE:
        return step(end, final(*MAYBE[sc]))
    if sc == "maybe-late":
        def unsure():
            c.update(late=True, late_status="failed", msg="no usable reply from the car; it may have happened")
        step(end, final("cancelled", "cancelled"))
        return step(end + 0.4, unsure)
    if sc == "taken-away":
        def taken():
            c.update(cancel_why="permission", cancel_told=False)
            _drop_waiting(app, x, "permission")
            return final("cancelled", "cancelled", "the permission was taken away")()
        return step(end, taken)
    if sc == "turned-off":
        def off():
            rules._of(rules._settings(app.store), "c1")["enabled"] = False
            c.update(cancel_why="control_off", cancel_told=True)
            _drop_waiting(app, x, "control_off")
            return final("cancelled", "cancelled")()
        return step(end, off)
    already = sc == "already" or bool(after) and all(x["car"].get(k, (None,))[0] == v for k, v in after.items())
    step(end, final("done", "already" if already else "ok"))
    if already:
        return step(end + 0.2, confirm("already", "pi"))
    if c["verb"] not in ON_CAN:
        return step(end + 0.2, confirm("reported", "pi")) if after else None
    return step(end + 1.2, confirm("unconfirmed", None) if sc == "unconfirmed" else confirm("confirmed", "can"))


# ------------------------------------------------------------------ events and the dev server's own switch


def _tell(app, c):
    """A `command` event: to the admins who see the car, and to the account that sent it."""
    data = {"car": c["car"], "id": c["id"], "verb": c["verb"], "status": c["status"], "code": c["code"],
            "msg": c["msg"] or "", "at_ms": app.clock.now(), "confirm": c["confirm"],
            **{k: c[k] for k in ("late", "late_status", "conflict", "sched", "waiting", "cancel_why", "cancel_told", "sent_ms", "exec_deadline_ms")},
            "answer_by_ms": c["exec_deadline_ms"] + 10_000,
            "relock_failed": _state(app)["relock_ms"] is not None and c["verb"] in OPENING}
    app.events.publish("command", data, car=c["car"], admins_only=True)
    who = app.store.accounts.get(c["actor"].get("id"))
    if who and who["role"] != "admin":
        app.events.publish("command", data, car=c["car"], account_id=who["id"])


def tell_link(app):
    """A `carlink` event, to every account with a control role on the car."""
    st = app.store
    x, link = _live(app, "c1")
    data = {"car": "c1", **{k: link[k] for k in ("online", "ble", "ble_why", "sched_off", "session", "clock_synced", "control_on",
                                                "status_age_ms", "takeover_ms")},
            "car_code_required": x["scenario"] == "steps" or x["told"], "bad_signature_ms": bad_signature(x)}
    grants = rules._of(rules._settings(st), "c1")["grants"]
    for a in list(st.accounts.values()):
        if a["role"] == "admin" or a["id"] in grants:
            app.events.publish("carlink", data, car="c1", account_id=a["id"])


def acknowledge(req):
    """An admin has looked at what the link was marked for: that notice and its banner go, and no other."""
    x, raw = _state(req.app), req.body
    what = (_object(raw) if raw else {}).get("what")
    if what not in (None, "bad_signature", "pi_log", "takeover", "relock"):
        raise ApiError(400, "bad_input", "Some values are not valid. See fields.",
                       fields={"what": "One of: bad_signature, pi_log, takeover, relock."})
    if req.params["car"] not in getattr(req.store, "car_pairings", {}):
        raise conflict("not_paired", "No Sentry USB is paired with this car.")
    if req.params["car"] == "c1":
        # (without a word, as a page of an older version sends it: the first of the two that waits)
        what = what or ("bad_signature" if bad_signature(x) else "pi_log")
        x.update({"bad_signature": {"acked": True}, "pi_log": {"strangers": {}}, "takeover": {"takeover_seen": True},
                  "relock": {"relock_ms": None}}[what])
        tell_link(req.app)
        req.app.events.publish("notice", {"codes": ["car_link_bad_signature", "car_command_not_in_history"]}, admins_only=True)
    return {"car": req.params["car"], "acknowledged": True}


def dev_scenario(app, raw):
    """`POST /__dev/control { scenario }`: the car and its Sentry USB as that scenario says, from now on."""
    name = _object(raw).get("scenario")
    if name not in SCENARIOS:
        raise invalid({"scenario": "One of: " + ", ".join(SCENARIOS) + "."})
    if app.cfg.control == "none":
        raise conflict("control_flag_needed", "Start the dev server with --control.")
    with app.write_lock:
        _state(app)
        _scenario(app, name)
    tell_link(app)
    return {"scenario": name}


def notices(req):
    """What an admin should look at (docs/ui-api.md, `/notices`)."""
    x, out = _state(req.app), []
    if "c1" not in getattr(req.store, "car_pairings", {}) or not req.store.sees(req.account, "c1"):
        return out
    name = req.store.car_meta("c1")["name"]

    def add(code, level, said, at, **more):
        out.append({"code": code, "level": level, "message": said, "since_ms": at, "fix_link": "/cars/c1/controls",
                    "detail": {"car": "c1", **more}})
    took = _live(req.app, "c1")[1]["takeover_ms"]
    if took is not None and not x["takeover_seen"]:
        add("car_link_takeover", "warning", f"The Sentry USB's link for {name} was replaced by a new connection from "
                                            "192.0.2.44.", took)
    if bad_signature(x):
        add("car_link_bad_signature", "error", f"Something came over the link of {name}'s Sentry USB that it did not "
                                               "sign. It was not used.", bad_signature(x))
    if x["strangers"]:
        add("car_command_not_in_history", "error", f"The log of {name}'s Sentry USB has commands that are not in Sentry "
            f"Mate's history ({len(x['strangers'])}).", max(x["strangers"].values()), ids=list(x["strangers"]))
    if x["relock_ms"] is not None:
        add("car_link_relock_failed", "error", f"The Sentry USB could not lock {name} again by itself. The car may be "
                                               "unlocked: lock it, or look at it.", x["relock_ms"])
    return out


def start(app):
    """`--control`: its scenario holds from the first request on, for the settings pages too."""
    _state(app)


def register(router):
    router.add(BASE + "/control", GET=control)
    router.add(BASE + "/control/last-known", GET=last_known)
    router.add(BASE + "/control/pi-log", GET=pi_log)
    router.add(BASE + "/control/acknowledge", POST=acknowledge, admin=("POST",))
    router.add(BASE + "/commands", GET=history, POST=send)
    router.add(BASE + "/commands/{id}", GET=one)
