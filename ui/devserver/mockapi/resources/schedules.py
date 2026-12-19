"""The schedules of car c1 and its Sentry USB (docs/car-control.md S and G.1; docs/ui-api.md "Car control: Schedules"), made
up, with the commands that change them and their events. Off unless the dev server starts with --schedules; everything is
in memory.

A command goes through what a real one does (with another of the car's under way it waits its turn), on timers of `step_ms`: queued, accepted, a final, then the Pi's new list
(`command` and `sched` events). POST /__dev/schedules stands for the rest of the world (see dev() and README.md): another
state of the car or the Pi, a change made on the Pi's own page, and how the next command ends.

GET /cars/{car}/control is car_commands' alone. With --schedules on its own, the link and the car it shows are the ones of
this module's scene (link(), car_values()); with --control beside it, the scenario's count for both pages, and `pi`,
`gear` and `asleep` of a scene do not. The commands sent here are in that module's history too.
"""

from __future__ import annotations

import copy
import json
import re
import threading
import time

from ..conventions import Response, json_bytes
from ..errors import ApiError, bad_input, no_such_car
from ..util import HOUR, MIN
from . import car_commands
from . import car_control_settings as ccs
from .auth import _account_seen

CAR = "c1"
TZ = "America/Los_Angeles"
EDITS = ("sched-add", "sched-edit", "sched-delete", "warmup-set")
HEAT = ("warmup-test-start", "warmup-test-stop")
ORDER = ("charge", "precond", "legacy_charge", "legacy_departure", "battery_heat", "warmup")
PREFIX = {"charge": "ch-", "precond": "pc-", "battery_heat": "bh-", "legacy_charge": "lc", "legacy_departure": "ld", "warmup": "wu"}
DAYS = ("sun", "mon", "tue", "wed", "thu", "fri", "sat")
COMMON = ("id", "type", "ver", "origin", "at_ms")
MIN_OF_DAY = ("int", 0, 1439)
# type -> field -> (needed, kind); S.3
FIELDS = {
    "charge": {"name": (0, "name"), "days": (1, ("int", 0, 127)), "start": (0, MIN_OF_DAY), "end": (0, MIN_OF_DAY),
               "one_time": (1, "bool"), "enabled": (1, "bool"), "lat": (1, ("int", -90_000_000, 90_000_000)),
               "lon": (1, ("int", -180_000_000, 180_000_000))},
    "precond": {"name": (0, "name"), "days": (1, ("int", 0, 127)), "precondition_time": (1, MIN_OF_DAY),
                "one_time": (1, "bool"), "enabled": (1, "bool"), "lat": (1, ("int", -90_000_000, 90_000_000)),
                "lon": (1, ("int", -180_000_000, 180_000_000))},
    "legacy_charge": {"enabled": (1, "bool"), "minutes": (1, MIN_OF_DAY)},
    "legacy_departure": {"enabled": (1, "bool"), "minutes": (1, MIN_OF_DAY), "precond": (1, ("off", "all", "weekdays")),
                         "off_peak": (1, ("off", "all", "weekdays")), "off_peak_end": (1, MIN_OF_DAY)},
    "battery_heat": {"name": (0, "name"), "days": (1, ("int", 1, 127)), "start": (1, MIN_OF_DAY),
                     "max_minutes": (0, ("int", 5, 120)), "one_time": (1, "bool"), "times": (0, "times"),
                     "target_dc": (0, ("int", 0, 378)), "start_below_dc": (0, ("int", 0, 378)), "enabled": (1, "bool")},
    "warmup": {"on": (1, "bool"), "mode": (1, ("range", "once")), "low_dc": (1, ("int", -289, 267)),
               "high_dc": (1, ("int", -262, 378)), "target_dc": (1, ("int", 0, 378)),
               "how": (1, ("manual", "climate", "max")), "start": (1, MIN_OF_DAY), "end": (1, MIN_OF_DAY),
               "days": (1, ("int", 1, 127))},
}
STOPS = ("warmup-test-stop",)   # these go before the others that wait
# 409 code -> the words
NOW_NOT = {
    "bad_signature": car_commands.BAD_SIGNATURE,
    "pi_offline": "The Sentry USB is offline.", "pi_control_off": "Control is turned off on the Sentry USB.",
    "ble_down": "The Sentry USB has no Bluetooth link to the car.", "clock_skew": "The Sentry USB's clock is not set.",
    "not_in_park": "The car is not in Park.", "sched_sharing_off": "The Sentry USB does not share its schedules.",
    "changed_on_pi": "This changed on the Sentry USB or in the car since you opened it.",
    "busy": "Too many commands wait already.", "server_clock": "This server's own clock is not synced.", "idempotency_mismatch": "This key was used for another command.",
}


def start(app):
    """--schedules, without --control: car c1 is paired, and its control is on with the schedules and comfort groups; a2
    may look at the schedules. (With --control, car_commands sets all of it up.)"""
    st, s = app.store, _state(app.store)
    if s is None or app.cfg.control != "none":
        return
    car_commands.pair(app, needs_repair=s.name == "control-off")
    c = ccs._car()
    c.update(enabled=True, groups=["comfort", "schedules"])
    c["grants"]["a2"] = {"role": "viewer", "groups": [], "allow": [], "deny": [], "sched": "view", "t2": False,
                         "cc_slot": None, "min": {"password": False, "code": False}, "expires_ms": None, "by": "a1",
                         "at_ms": st.clock.now()}
    st.car_control = {"enabled": True, "outside_password": True, "steps": {}, "cars": {CAR: c}, "admin_gained": []}


# ------------------------------------------------------------------ the made-up list


def _items(now, scene):
    home = {"lat": 37_750_800, "lon": -122_433_000}
    it = [
        {"id": "ch-1765300000", "type": "charge", "ver": 410, "origin": "car", "at_ms": now - 26 * HOUR, "name": "Home nights",
         "days": 127, "start": 30, "end": 360, "one_time": False, "enabled": True, **home},
        {"id": "ch-1765300200", "type": "charge", "ver": 396, "origin": "sm", "at_ms": now - 9 * 24 * HOUR, "days": 65,
         "end": 480, "one_time": False, "enabled": False, "lat": 37_331_700, "lon": -122_030_100},
        {"id": "pc-1765300500", "type": "precond", "ver": 398, "origin": "sm", "at_ms": now - 6 * 24 * HOUR, "name": "Work days",
         "days": 62, "precondition_time": 450, "one_time": False, "enabled": True, **home},
        {"id": "pc-1765300900", "type": "precond", "ver": 409, "origin": "car", "at_ms": now - 30 * HOUR, "days": 0,
         "name": "<img src=x onerror=alert(1)>", "precondition_time": 600, "one_time": True, "enabled": True, **home},
    ]
    if scene == "older":
        it += [{"id": "lc", "type": "legacy_charge", "ver": 12, "origin": "car", "at_ms": now - 40 * 24 * HOUR,
                "enabled": True, "minutes": 60},
               {"id": "ld", "type": "legacy_departure", "ver": 12, "origin": "car", "at_ms": now - 40 * 24 * HOUR,
                "enabled": False, "minutes": 420, "precond": "weekdays", "off_peak": "all", "off_peak_end": 360}]
    it += [
        {"id": "bh-1765380000", "type": "battery_heat", "ver": 405, "origin": "pi", "at_ms": now - 3 * 24 * HOUR, "name": "Morning",
         "days": 127, "start": 300, "max_minutes": 30, "one_time": False, "times": {"sun": 480, "sat": 420},
         "target_dc": 100, "start_below_dc": 0, "enabled": True},
        {"id": "bh-1765380700", "type": "battery_heat", "ver": 407, "origin": "sm", "at_ms": now - 2 * 24 * HOUR, "days": 127,
         "start": 1080, "one_time": True, "enabled": False},
    ]
    wu = {"id": "wu", "type": "warmup", "ver": 412, "origin": "pi", "at_ms": now - 5 * HOUR, "on": True, "mode": "range",
          "low_dc": 44, "high_dc": 211, "target_dc": 156, "how": "manual", "start": 300, "end": 480, "days": 127}
    return [dict(wu, on=False, ver=1, start=300, end=480)] if scene == "empty" else it + [wu]


WARMUP = {"state": "waiting", "held": False, "test": False, "how": "manual", "in_window": True,
          "pack_min_dc": 61, "pack_max_dc": 83, "plugged_in": True, "age_ms": 4000, "msg": None}


def _details(old, new):
    """What a version says of one of its items: its times (`at`), and for a changed one the fields with their values before
    and after. Positions are never in it, only that the place is another one (`moved`)."""
    it = new or old or {}
    out = {"at": {k: it[k] for k in ("start", "end", "precondition_time", "minutes") if it.get(k) is not None}}
    if old and new:
        keys = [k for k in {**old, **new} if k not in (*COMMON, "lat", "lon") and old.get(k) != new.get(k)]
        out.update(was={k: old.get(k) for k in keys}, now={k: new.get(k) for k in keys})
        if any(old.get(k) != new.get(k) for k in ("lat", "lon")):
            out["moved"] = True
    return out


class State:
    def __init__(self, st, scene):
        self.lock = threading.RLock()
        self.step_ms = 450
        self.commands = {}   # id -> row, newest last
        self.keys = {}       # (account, key) -> (body, id)
        self.next = []       # how the next commands end
        self.unknown = []    # the verbs this Sentry USB does not know yet
        self.seq = 0
        self.scene(st, scene)

    def scene(self, st, scene):
        now = st.clock.now()
        self.name, self.ver, self.tz, self.shared = scene, 412, TZ, True
        self.items = _items(now, scene)
        if scene == "empty":
            self.ver = 1
        self.at = now - 12_000
        self.car_read = {"state": "ok", "ok_ms": now - 2 * MIN}
        self.pi_invalid = 0
        self.pi = {"online": True, "ble": "connected", "control_on": True}
        self.gear, self.asleep, self.clock_synced = "P", False, True
        self.warmup = dict(WARMUP)
        self.seen_ms = None      # when the Pi was last heard (None: just now)
        self.recent = [] if scene == "empty" else [
            {"ver": 412, "origin": "pi", "at_ms": now - 5 * HOUR, "added": [], "changed": ["wu"], "removed": [], "first": False, "names": {}},
            {"ver": 410, "origin": "car", "at_ms": now - 26 * HOUR, "added": [], "changed": ["ch-1765300000"],
             "removed": [], "first": False, "names": {"ch-1765300000": "Home nights"}},
            {"ver": 409, "origin": "car", "at_ms": now - 30 * HOUR, "added": ["pc-1765300900"], "changed": [], "removed": [], "first": False, "names": {}},
            {"ver": 407, "origin": "sm", "at_ms": now - 48 * HOUR, "added": ["bh-1765380700"], "changed": [],
             "removed": ["bh-1765370000"], "first": False, "names": {}, "actor": "a1"},
        ]
        if scene == "empty":
            self.warmup.update(state="off", in_window=False)
        elif scene == "trouble":
            self.pi_invalid = 2
            self.car_read = {"state": "failed", "ok_ms": now - 3 * HOUR, "unaddressable": 1, "truncated": True}
            self.warmup.update(state="error", msg="The car refused: battery too low to heat")
        elif scene == "offline":
            self.pi.update(online=False, ble=None)
            self.seen_ms = now - 2 * HOUR - 14 * MIN
            self.at = self.seen_ms
            self.car_read["ok_ms"] = self.seen_ms - 3 * MIN
        elif scene == "no-ble":
            self.pi["ble"] = "error"
            self.car_read = {"state": "no_ble", "ok_ms": now - 42 * MIN}
            self.warmup.update(state="no_data", pack_min_dc=None, pack_max_dc=None, plugged_in=None, age_ms=None)
        elif scene == "asleep":
            self.asleep, self.car_read = True, {"state": "asleep", "ok_ms": now - 3 * HOUR}
            self.warmup.update(state="outside_window", in_window=False, age_ms=3 * HOUR)
        elif scene == "driving":
            self.gear = "D"
            self.warmup.update(state="not_in_park", plugged_in=False)
        elif scene == "clock":
            self.clock_synced = False
        elif scene == "pi-off":
            self.pi["control_on"] = False
        elif scene in ("sharing-off", "no-zone"):
            self.shared, self.items, self.car_read = False, [], None
        elif scene == "waiting":
            self.ver = self.shared = self.tz = self.car_read = None
            self.items, self.recent = [], []

    def item(self, i):
        return next((x for x in self.items if x["id"] == i), None)

    def _names(self, ids):
        return {i: x["name"] for i in ids if (x := self.item(i)) and x.get("name")}

    def change(self, now, origin, added=(), changed=(), removed=(), actor=None, gone=(), old=None):
        """The list's next version with these items in it (as they are now). old: what a changed or removed one was."""
        self.ver, self.at, gone = self.ver + 1, now, dict(gone)
        details = {i: _details(old if i not in added else None, self.item(i)) for i in (*added, *changed, *removed)}
        for i in (*added, *changed):
            self.item(i).update(ver=self.ver, origin=origin, at_ms=now)
        self.items.sort(key=lambda x: (ORDER.index(x["type"]), len(x["id"]), x["id"]))
        self.recent.insert(0, {"ver": self.ver, "origin": origin, "at_ms": now, "added": list(added),
                               "changed": list(changed), "removed": list(removed), "first": False, "details": details, "names": {**gone, **self._names((*added, *changed))}, **({"actor": actor} if actor else {})})
        del self.recent[20:]


def _state(st):
    with st.lock:
        if not hasattr(st, "schedules"):
            st.schedules = None if st.cfg.schedules == "none" else State(st, st.cfg.schedules)
        return st.schedules


# ------------------------------------------------------------------ reading


def link(app):
    """The last status of the Sentry USB, as GET /cars/{car}/control says it (car_commands._link)."""
    s, x = _state(app.store), car_commands._state(app)
    now = app.clock.now()
    if x["scenario"] is not None:
        return car_commands._link(x, now)
    age, ok = 12_000 if s.seen_ms is None else max(0, now - s.seen_ms), s.pi["ble"] == "connected"
    if s.name == "waiting":
        age = 12_000
    return {"online": s.pi["online"], "status_age_ms": age, "ble": s.pi["ble"], "rssi": -61 if ok else None,
            "ble_why": "reconnecting" if s.pi["ble"] == "error" else None, "sched_off": "tz_unknown" if s.name == "no-zone" else None,
            "session": {"vcsec": ok, "infotainment": ok and not s.asleep}, "clock_synced": s.clock_synced,
            "clock_skew_ms": 120, "server_clock_ok": True, "control_on": s.pi["control_on"], "takeover_ms": None}


def car_values(app, at):
    """The car's state as that status says it; with a scenario of --control, that one's."""
    s, x = _state(app.store), car_commands._state(app)
    if x["scenario"] is not None:
        return car_commands._car_values(x, app.clock.now())
    age = at["status_age_ms"] + 3_000
    return {k: {"value": v, "source": "pi", "age_ms": age} for k, v in (("asleep", s.asleep), ("gear", s.gear), ("locked", True))}


def _level(req):
    car = req.params["car"]
    level = ccs.sched_level(req, ccs._settings(req.store), req.account, car)
    if level == "none" or car != CAR or _state(req.store) is None:
        raise no_such_car()
    return level


def _verbs(req):
    s = _state(req.store)
    return [{"verb": v, "tier": 0} for v in EDITS + HEAT if v not in s.unknown and car_commands._why_not(req, CAR, v, {}) is None]


def _verbs_why(req):
    """Why an account that may edit can't send one of the edits: verb -> the word of its 403, or `not_supported`."""
    s, off, out = _state(req.store), ccs._of(ccs._settings(req.store), CAR)["verbs_off"], {}
    for v in EDITS:
        why = car_commands._why_not(req, CAR, v, {})
        if v in s.unknown:
            out[v] = "not_supported"
        elif why:
            out[v] = "verb_off" if v in off else why
    return out


def _warmup(app, s):
    wu = s.item("wu")
    shown = {"how": "heating", "msg": "error"}   # (S.5: only while it is so)
    w = None if not s.shared else {k: v for k, v in s.warmup.items() if v is not None
                                  and s.warmup["state"] == shown.get(k, s.warmup["state"])}
    return {"settings": copy.deepcopy(wu), "status": w, "status_age_ms": link(app)["status_age_ms"]}


def _car_read(s):
    if s.car_read is None:
        return None
    return dict(s.car_read, as_of_ms=s.car_read.get("ok_ms"))


SHOWN_MS = 2 * MIN   # how long an ended command stays in `pending`


def _pending(req, s, c):
    """A SchedPending row; a command that ended without an `outcome` still waits for the list that shows it."""
    out = None
    if c["verb"] in EDITS and c["status"] == "done" and c["ver"] is not None:
        if c.get("read_back") is False:
            out = None
        elif s.ver is not None and s.ver >= c["ver"]:
            it = s.item(c["item"])
            same = it is None if c["verb"] == "sched-delete" else it is not None and all(it.get(k) == v for k, v in c["fields"].items())
            out = "saved" if same else "changed_again"
    if out and c.get("ended") is None:
        c["ended"] = req.now
    return {"id": c["id"], "verb": c["verb"], "item": c["item"], "status": c["status"], "ver": c["ver"],
            "read_back": None if c["ver"] is None else c.get("read_back", True), "outcome": out, "code": c.get("code"),
            "msg": c.get("msg") or None, "args": copy.deepcopy(c["args"]), "at_ms": c.get("at_ms"),
            "deadline_ms": c["exec_deadline_ms"], "waiting": c["waiting"], "cancel_why": c.get("cancel_why"), "you": c["account"] == req.account["id"]}


def get(req):
    level, s, now = _level(req), _state(req.store), req.now
    with s.lock:
        pending = [_pending(req, s, c) for c in s.commands.values()
                   if (req.account["role"] == "admin" or c["account"] == req.account["id"])
                   and (c.get("ended") is None or now - c["ended"] < SHOWN_MS)]
        recent = []
        for r in s.recent:
            r = {"details": {}, **r}   # (none of the first ones: an older release kept them)
            actor = r.pop("actor", None)
            r["you"] = actor == req.account["id"]
            if req.account["role"] == "admin":
                a = req.store.accounts.get(actor)
                known = a and _account_seen(req, a)
                r["by"] = a and {"account": actor if known else None, "name": a["name"] if known else None, "hidden": not known}
            recent.append(r)
        at = link(req.app)
        heard = now - (at["status_age_ms"] or 0)
        return {"level": level, "shared": s.shared, "ver": s.ver, "tz": s.tz,
                "recv_ms": None if s.ver is None else min(s.at, heard), "pi_ms": s.at,
                "car_read": _car_read(s), "items": copy.deepcopy(s.items), "updating": False,
                **({"pi_invalid": s.pi_invalid} if s.pi_invalid else {}),
                "warmup": _warmup(req.app, s), "pending": pending, "verbs": _verbs(req), "why_not": _verbs_why(req), "recent": recent,
                "pi": {k: at[k] for k in ("online", "ble", "control_on")}}


# ------------------------------------------------------------------ commands


def _kind_ok(kind, v):
    if kind == "bool":
        return isinstance(v, bool)
    if kind == "name":
        return isinstance(v, str) and 0 < len(v) <= 40 and v == v.strip() and v.isprintable()
    if kind == "times":
        return isinstance(v, dict) and v and all(k in DAYS and type(m) is int and 0 <= m <= 1439 for k, m in v.items())
    if kind[0] == "int":
        return type(v) is int and kind[1] <= v <= kind[2]
    return v in kind


def check_fields(kind, f):
    """The S.3 rules; the first field that breaks one and why, or None."""
    for k in f:
        if k not in FIELDS[kind]:
            return k, "unknown_field"
    for k, (needed, rule) in FIELDS[kind].items():
        if f.get(k) is None:
            if needed:
                return k, "missing"
        elif not _kind_ok(rule, f[k]):
            return k, {"bool": "not_a_bool", "name": "bad_name", "times": "out_of_range"}.get(rule) if isinstance(rule, str) \
                else "not_in_list" if rule[0] != "int" else "out_of_range" if type(f[k]) is int else "not_an_integer"
    if f.get("days") == 0 and not f["one_time"]:
        return "days", "out_of_range"
    if kind == "charge" and (f.get("start") is None and f.get("end") is None or f.get("start") == f.get("end")):
        return "end", "out_of_range"
    if kind == "battery_heat":
        t = f.get("times") or {}
        if any(not f["days"] >> DAYS.index(k) & 1 or m == f["start"] for k, m in t.items()):
            return "times", "out_of_range"
        if None not in (f.get("target_dc"), f.get("start_below_dc")) and f["target_dc"] < f["start_below_dc"]:
            return "target_dc", "out_of_range"
    if kind == "warmup" and f["start"] == f["end"]:
        return "end", "out_of_range"
    if kind == "warmup" and f["high_dc"] < f["low_dc"] + 27:
        return "high_dc", "out_of_range"
    return None


def _bad_args(field, why="out_of_range"):
    return ApiError(400, "bad_args", f'The command\'s "{field}" can\'t be sent ({why}).', fields={field: why}, extra={"field": field, "why": why})


def _now_not(code, **extra):
    return ApiError(409, code, NOW_NOT[code], extra=extra)


def send(req):
    st, s = req.store, _state(req.store)
    _level(req)
    if "json" not in (req.headers.get("Content-Type") or ""):
        raise ApiError(415, "json_only", "Send JSON.")
    body = req.json()
    for k in body:
        if k not in ("verb", "args"):   # (a step for risky commands: none of these has one)
            raise bad_input({k: "Not used for schedules."})
    key = req.headers.get("Idempotency-Key") or ""
    if not re.fullmatch(r"[A-Za-z0-9_-]{16,64}", key):
        raise bad_input({"Idempotency-Key": "Required: 16 to 64 letters, digits, - or _."})
    with s.lock:
        old = s.keys.get((req.account["id"], key))
        if old:
            if old[0] != body:
                raise _now_not("idempotency_mismatch")
            return _queued(s.commands[old[1]], True)
        verb, args = body.get("verb"), body.get("args") or {}
        if verb not in EDITS + HEAT:
            raise ApiError(400, "unknown_verb", "There is no such command for the schedules.")
        fields, item, kind = _read_args(s, verb, args)
        why = car_commands._why_not(req, CAR, verb, args)
        if why:
            raise ApiError(403, "not_allowed", "Your account may not do this.", extra={"reason": why})
        on_car = verb in HEAT or kind in ("charge", "precond", "legacy_charge", "legacy_departure")
        at = link(req.app)
        gear = car_values(req.app, at).get("gear", {}).get("value")
        for code, hit in (("bad_signature", car_commands.bad_signature(car_commands._state(req.app))),
                          ("pi_offline", not at["online"]), ("pi_control_off", not at["control_on"]),
                          ("ble_down", on_car and at["ble"] != "connected"),
                          ("clock_skew", not at["clock_synced"] or abs(at["clock_skew_ms"]) > 3000),
                          ("server_clock", not at["server_clock_ok"]), ("not_in_park", on_car and gear != "P"),
                          ("sched_sharing_off", not s.shared)):
            if hit:
                raise _now_not(code, **({"gear": gear} if code == "not_in_park" else {}))
        if verb in EDITS and verb != "sched-add":
            it = s.item(item)
            if it is None or it["ver"] > args["base_version"]:
                raise _now_not("changed_on_pi", current_ver=s.ver)
        # (what changes only the Sentry USB's own list waits for nothing)
        x, before = car_commands._state(req.app), [c for c in s.commands.values() if c["waiting"]]
        waits = on_car and bool(before or car_commands._running(x, req.now))
        if waits and len(before) + len(x["queue"]) >= car_commands.WAITING:
            raise _now_not("busy")
        s.seq += 1
        row = car_commands._row(x, {"kind": "account", "id": req.account["id"]}, verb, args, req.now, CAR, 75_000)
        row.update(pi_only=not on_car, waiting=waits)
        c = {"id": row["id"], "row": row, "verb": verb, "item": item, "kind": kind, "fields": fields,
             "args": copy.deepcopy(args), "tier": row["tier"],
             "status": "queued", "waiting": waits, "seq": s.seq, "exec_deadline_ms": row["exec_deadline_ms"], "account": req.account["id"], "ver": None,
             "end": s.next.pop(0) if s.next else {}}
        s.commands[c["id"]] = c
        s.keys[(req.account["id"], key)] = (copy.deepcopy(body), c["id"])
        # (a Start that still waits is not sent once Stop is pressed after it)
        undone = [x for x in before if x["verb"] == "warmup-test-start"] if verb == "warmup-test-stop" else []
        for x in undone:
            x["waiting"] = x["row"]["waiting"] = False
    for x in undone:   # (not in this request: it holds the lock that `_final` takes)
        _after(s, 0, lambda x=x: _final(req.app, s, x, "cancelled", "cancelled", "It was not sent: a later press took its place.",
                                        cancel_why="superseded"))
    if waits:
        _wait(req.app, s, c, time.monotonic() + car_commands.WAIT_MS / 1000)
    else:
        _after(s, 1, lambda: _accept(req.app, s, c))
    st.rev += 1
    return _queued(c, False)


def _queued(c, replayed):
    return Response(202, json_bytes({"id": c["id"], "status": "queued", "waiting": c["waiting"], "verb": c["verb"], "tier": c["tier"],
                                     "exec_deadline_ms": c["exec_deadline_ms"], "replayed": replayed}))


def _read_args(s, verb, args):
    """(the fields, the item, its type); raises bad_args."""
    if not isinstance(args, dict):
        raise _bad_args("args", "not_an_object")
    if verb in HEAT:
        if args:
            raise _bad_args(next(iter(args)), "unknown_field")
        return {}, None, "heat"
    f = {k: v for k, v in args.items() if v is not None}
    base = f.pop("base_version", None)
    if type(base) is not int or base < 0:
        raise _bad_args("base_version", "missing" if base is None else "not_an_integer")
    if s.ver is not None and base > s.ver:
        raise _bad_args("base_version", "newer_than_the_list")
    item, kind = f.pop("item", None), f.pop("type", None)
    if verb == "warmup-set":
        item, kind = "wu", "warmup"
    elif verb == "sched-add":
        if item is not None or kind not in ("charge", "precond", "battery_heat"):
            raise _bad_args("type", "not_in_list")
    else:
        of = next((k for k, p in PREFIX.items() if isinstance(item, str) and (item == p or p[-1] == "-" and re.fullmatch(p + r"[1-9]\d{0,19}", item))), None)
        if of is None or of == "warmup":
            raise _bad_args("item", "bad_sched_id")
        if verb == "sched-delete":
            if f or kind or of.startswith("legacy"):
                raise _bad_args("item", "not_for_this_verb")
            return {}, item, of
        if kind != of:
            raise _bad_args("type", "not_for_this_verb")
    bad = check_fields(kind, f)
    if bad:
        raise _bad_args(*bad)
    return f, item, kind


# ------------------------------------------------------------------ the Pi's part


def _after(s, steps, fn):
    t = threading.Timer(steps * s.step_ms / 1000, fn)
    t.daemon = True
    t.start()


def _wait(app, s, c, until):
    """Looks whether it is this command's turn; it goes out then, or ends when that took too long."""
    with s.lock:
        if s.commands.get(c["id"]) is not c or not c["waiting"]:   # another scene, or a later press took its place
            return
        first = min((x for x in s.commands.values() if x["waiting"]), key=lambda x: (x["verb"] not in STOPS, x["seq"]))
        now, late = app.clock.now(), time.monotonic() > until
        turn = first is c and car_commands._running(car_commands._state(app), now) is None
        if turn or late:
            c["waiting"] = c["row"]["waiting"] = False
            c["exec_deadline_ms"] = c["row"]["exec_deadline_ms"] = now + 75_000
    if turn:
        _tell(app, c)
        _after(s, 1, lambda: _accept(app, s, c))
    elif late:
        _final(app, s, c, "failed", "waited_too_long")
    else:
        _after(s, 0.25, lambda: _wait(app, s, c, until))


def _tell(app, c):
    """The `command` event; the command's row in the history says the same."""
    row = c["row"]
    row.update(status=c["status"], code=c.get("code"), msg=c.get("msg") or "")
    if c["status"] == "queued":
        pass   # (its turn came)
    elif c["status"] == "accepted":
        row["accepted_ms"] = app.clock.now()
    elif row["final_ms"] is None:
        row.update(final_ms=c["at_ms"], took_ms=max(0, c["at_ms"] - row["sent_ms"]), attempts=1, in_pi_log=c["status"] != "unknown")
        if c["code"] == "waited_too_long" or c.get("cancel_why") == "superseded":   # never sent
            row["cancel_why"] = c.get("cancel_why")
            row.update(attempts=0, in_pi_log=None)
        elif c["status"] != "unknown":
            car_commands.log(car_commands._state(app), row)
        if c["status"] == "done" and c["verb"] in EDITS:
            row["sched"] = {"ver": c["ver"], "item": c["item"], **({"read_back": False} if c.get("read_back") is False else {})}
            row["confirm"] = {"state": "waiting", "source": None, "at_ms": c["at_ms"]}
    ev = {"car": CAR, "id": c["id"], "verb": c["verb"], "status": c["status"], "code": c.get("code"), "msg": row["msg"],
          "at_ms": app.clock.now(), "confirm": row["confirm"], "late": False, "late_status": None, "conflict": False,
          "waiting": c["waiting"], "cancel_why": c.get("cancel_why"), "exec_deadline_ms": c["exec_deadline_ms"],
          "sched": row["sched"]}
    for a in list(app.store.accounts.values()):
        if a["role"] == "admin" or a["id"] == c["account"]:
            app.events.publish("command", ev, car=CAR, account_id=a["id"])


def publish(app, pending=()):
    """The `sched` event, to every account that may look at the schedules."""
    s, st = _state(app.store), app.store
    ev = {"car": CAR, "ver": s.ver, "shared": s.shared, "car_read": None if s.car_read is None else {
              "state": s.car_read["state"], "as_of_ms": s.car_read.get("ok_ms")},
          "warmup_status": _warmup(app, s)["status"], "updating": False, "pending_changed": list(pending)}
    grants = ccs._of(ccs._settings(st), CAR)["grants"]
    for a in list(st.accounts.values()):
        if a["role"] == "admin" or grants.get(a["id"], {}).get("sched", "none") != "none":
            app.events.publish("sched", ev, car=CAR, account_id=a["id"])


def _over(s, c):
    """Whether another scene was set since the command was sent: its timers then change nothing of the new one."""
    return s.commands.get(c["id"]) is not c


def _accept(app, s, c):
    if _over(s, c):
        return
    end = c["end"]
    if end.get("status") == "silent":   # no answer at all
        return _after(s, 4, lambda: _final(app, s, c, "unknown", None))
    if end.get("status") == "refused":
        return _final(app, s, c, "refused", end.get("code", "internal"), end.get("msg"))
    with s.lock:
        c["status"] = "accepted"
    _tell(app, c)
    _after(s, 2, lambda: _run(app, s, c))


def _final(app, s, c, status, code, msg=None, **more):
    if _over(s, c):
        return
    with s.lock:
        c.update(status=status, code=code, msg=msg, at_ms=app.clock.now(), **more)
        if status != "done" or c["verb"] in HEAT:
            c["ended"] = c["at_ms"]
    _tell(app, c)
    car_commands._next(app, car_commands._state(app))   # (one of the Controls tab may wait behind it)


def _run(app, s, c):
    if _over(s, c):
        return
    end, now = c["end"], app.clock.now()
    if end.get("status") in ("failed", "expired", "unknown"):
        return _final(app, s, c, end["status"], end.get("code"), end.get("msg"))
    if c["verb"] in HEAT:
        return _heat(app, s, c)
    with s.lock:
        items, kind = [], c["kind"]
        if c["verb"] == "sched-add":
            c["item"] = f"{PREFIX[kind]}{now // 1000 + s.seq}"
            items = [{"id": c["item"], "type": kind, **c["fields"]}]
        what = {"added": [c["item"]]} if c["verb"] == "sched-add" else \
            {"removed": [c["item"]]} if c["verb"] == "sched-delete" else {"changed": [c["item"]]}

        def apply():
            if _over(s, c):
                return
            with s.lock:
                old, gone = s.item(c["item"]), s._names([c["item"]])
                if old is not None:
                    s.items.remove(old)
                if c["verb"] != "sched-delete":
                    s.items.extend(items or [{"id": c["item"], "type": kind, **c["fields"]}])
                    if kind in ("legacy_charge", "legacy_departure") and c["fields"]["enabled"]:
                        s.item("ld" if c["item"] == "lc" else "lc")["enabled"] = False   # the car keeps one of them on
                s.change(app.clock.now(), "sm", actor=c["account"], gone=gone, old=old, **what)
                if kind not in ("battery_heat", "warmup") and s.car_read:
                    s.car_read.update(state="ok", ok_ms=app.clock.now())
                if kind == "warmup":
                    s.warmup.update(state="waiting" if c["fields"]["on"] else "off")
                c["row"]["confirm"] = {"state": "in_pi_list", "source": "pi", "at_ms": app.clock.now()}
            _tell(app, c)
            publish(app, [c["id"]])

        late = end.get("read_back") is False
        ver = s.ver if late else s.ver + 1
    _final(app, s, c, "done", "ok", None, ver=ver, **({"read_back": False} if late else {}))
    if not late:
        _after(s, end.get("list_after", 2), apply)


def _heat(app, s, c):
    with s.lock:
        heating, want = s.warmup["state"] == "heating", c["verb"] == "warmup-test-start"
        if heating != want:
            # (the hold of a Stop stays while a test runs: it is for the automatic heating, S.3)
            s.warmup.update(state="heating" if want else "waiting", test=want,
                            held=s.warmup["held"] if want else s.item("wu")["on"])
            s.warmup["age_ms"] = 1000
        elif want and s.warmup["held"]:
            s.warmup["test"] = True   # (heating that a Stop holds back becomes the test's own, Q117 and Q119)
    _final(app, s, c, "done", "already" if heating == want else "ok")
    publish(app)


# ------------------------------------------------------------------ POST /__dev/schedules


def dev(app, raw):
    """What happens outside Sentry Mate. Any of: `scene` (a --schedules state, set again from its start), `next` ({ status,
    code, msg, read_back, list_after }: how the next command ends; a list for several), `step_ms` (the pace of a command),
    `edit` ({ id, fields }), `add` (an item) and `remove` (an id): a change on the Pi's page, `warmup` (parts of its live
    status), `car_read`, `gear`, `asleep`, `pi`, `verbs_off` (single commands an admin turned off), `unknown` (verbs this
    Sentry USB does not know yet)."""
    try:
        b = json.loads(raw or b"{}")
    except ValueError:
        b = None
    s = _state(app.store)
    if not isinstance(b, dict) or s is None:
        raise ApiError(422, "invalid", "An object, on a dev server started with --schedules.")
    now = app.clock.now()
    with s.lock:
        if "scene" in b:
            s.scene(app.store, b["scene"])
            s.commands, s.next, s.unknown = {}, [], []
            start(app)
            x = car_commands._state(app)
            x["log"] = [r for r in x["log"] if r["status"] not in car_commands.LIVE]
        if "next" in b:
            s.next = b["next"] if isinstance(b["next"], list) else [b["next"]]
        s.step_ms = b.get("step_ms", s.step_ms)
        if "edit" in b:
            it = s.item(b["edit"]["id"])
            was = dict(it)
            for k, v in b["edit"]["fields"].items():
                it.pop(k, None) if v is None else it.update({k: v})
            s.change(now, b.get("origin", "pi"), changed=[it["id"]], old=was)
        if "add" in b:
            s.items.append(dict(b["add"]))
            s.change(now, b.get("origin", "pi"), added=[b["add"]["id"]])
        if "remove" in b:
            gone = s._names([b["remove"]])
            was = s.item(b["remove"])
            s.items.remove(was)
            s.change(now, b.get("origin", "pi"), removed=[b["remove"]], gone=gone, old=was)
        for k in ("warmup", "car_read", "pi"):
            if k in b:
                getattr(s, k).update(b[k])
        if "verbs_off" in b:
            ccs._of(ccs._settings(app.store), CAR)["verbs_off"] = list(b["verbs_off"])
        for k in ("gear", "asleep", "unknown"):
            if k in b:
                setattr(s, k, b[k])
    publish(app)
    car_commands.tell_link(app)
    return {"ver": s.ver}


def register(router):
    router.add("/api/v1/cars/{car}/schedules", GET=get)
    router.add("/api/v1/cars/{car}/schedules/commands", POST=send)
