"""Car control: "Ready to drive" (docs/ui-api.md, "Car control: ready by a time"; the server's control/ready.rs): the plans
of a car, made up. Nothing is sent by them here: a plan is shown as it waits, or as `POST /__dev/ready` says."""

from __future__ import annotations

import json
from datetime import datetime, timedelta
from zoneinfo import ZoneInfo

from ..conventions import Response
from ..errors import ApiError, bad_input, conflict, invalid
from . import car_commands
from . import car_control_settings as rules

MIN = 60_000
MOST = 10
HEAT_MS = 45 * MIN
KEYS = ("on", "once", "days", "minute", "pct", "back_pct", "heat", "heat_to_dc")
BASE = "/api/v1/cars/{car}/control/ready"


def _state(st):
    if not hasattr(st, "ready"):
        st.ready = {"last_id": 0, "cars": {}, "shown": {}, "car": {}}
    return st.ready


def _why_not(req, car, heat=False):
    verb, args = ("battery-precondition", {"on": True}) if heat else ("set-charge-limit", {"pct": 80})
    why = car_commands._why_not(req, car, verb, args)
    if why is None and not rules._of(rules._settings(req.store), car)["schedules"]:
        return "set_times_off"
    return why


def _granted(req, car, heat):
    """Whether the account's own rights reach that far, whatever is off for the car."""
    if req.account["role"] == "admin":
        return True
    g = rules._of(rules._settings(req.store), car)["grants"].get(req.account["id"])
    return bool(g) and g["role"] == "driver" and ("comfort" if heat else "charging") in g["groups"]


def _next(p, now, zone):
    """The next time the car's clock shows the plan's on one of its days, in ms."""
    here = datetime.fromtimestamp(now / 1000, ZoneInfo(zone))
    for n in range(9):
        d = (here + timedelta(days=n)).replace(hour=p["minute"] // 60, minute=p["minute"] % 60, second=0, microsecond=0)
        ms = int(d.timestamp() * 1000)
        if ms > now and (p["once"] or p["days"] >> d.isoweekday() % 7 & 1):
            return ms
    return None


def _shown(req, car, p, zone, soc):
    st, now = req.store, req.now
    ready = _next(p, now, zone) if p["on"] else None
    takes = round(max(0, p["pct"] - soc) * 0.75 / 7.4 * 60)
    lead = round(takes * 1.1 * MIN) + 10 * MIN + (30 * MIN if p["heat"] and takes else 0)
    own = p["account"] == req.account["id"]
    out = {"id": str(p["id"]), **{k: p[k] for k in KEYS}, "at_ms": p["at_ms"], "you": own,
           "by": st.accounts[p["account"]]["name"] if req.account["role"] == "admin" and p["account"] in st.accounts else None,
           "may_edit": _granted(req, car, False) and (own or req.account["role"] == "admin"),
           "ready_ms": ready, "start_ms": ready and ready - lead, "takes_min": takes, "takes_kw": 7.4, "takes_from": "here",
           "phase": "waiting" if p["on"] else "off", "why": None, "why_not": _why_not(req, car),
           "heat_ms": ready - HEAT_MS if ready and p["heat"] else None, "heating": False, "heat_warm": False, "heat_why": None,
           "heat_why_not": _why_not(req, car, True) if p["heat"] else None, "last": None}
    out.update(_state(st)["shown"].get(p["id"], {}))
    return out


def view(req):
    car = req.params["car"]
    car_commands._seen(req, car)
    s, zone = _state(req.store), req.store.car_meta(car).get("time_zone") or "UTC"
    now = {"soc_pct": 78.0, "limit_pct": 80, "plugged": True, "battery_c": 8.5, **s["car"]}
    return {"level": "edit" if _granted(req, car, False) else "view", "why_not": _why_not(req, car),
            "may_heat": _granted(req, car, False) and _granted(req, car, True), "heat_why_not": _why_not(req, car, True),
            "time_zone": zone, "most": MOST, "car": now,
            "items": [_shown(req, car, p, zone, now["soc_pct"]) for p in s["cars"].get(car, [])]}


def _asked(req, car):
    b = req.json()
    wrong = {k: "There is no such field." for k in b if k not in KEYS}
    out = {"on": True, "once": False, "days": 127, "heat": False, "heat_to_dc": 250, **b}
    for k, least, most in (("days", 0, 127), ("minute", 0, 1439), ("pct", 50, 100), ("back_pct", 50, 100), ("heat_to_dc", 100, 450)):
        v = out.get(k)
        if type(v) is not int or not least <= v <= most:
            wrong[k] = f"Must be a whole number from {least} to {most}."
    for k in ("on", "once", "heat"):
        if type(out[k]) is not bool:
            wrong[k] = "Must be true or false."
    if wrong:
        raise bad_input(wrong)
    if not out["days"] and not out["once"]:
        wrong["days"] = "Pick at least one day."
    if out["back_pct"] >= out["pct"]:
        wrong["back_pct"] = "Must be lower than what it charges to."
    if wrong:
        raise invalid(wrong)
    _may(req, car, out["heat"])
    return out


def _may(req, car, heat=False):
    car_commands._seen(req, car)
    for no, why in ((not _granted(req, car, False), "group_not_granted"), (heat and not _granted(req, car, True), "heat_not_granted")):
        if no:
            raise ApiError(403, "not_allowed", "Your account can't do this.", extra={"reason": why})


def _said(req, car, what):
    name = req.store.car_meta(car)["name"]
    req.store.record(req.account, "car-control-ready-changed", f"car:{car}", f"{name}: {what}.")


def _name(p):
    return f"\"Ready by {p['minute'] // 60:02}:{p['minute'] % 60:02} at {p['pct']}%{' and warm' if p['heat'] else ''}\""


def create(req):
    car, p, s = req.params["car"], _asked(req, req.params["car"]), _state(req.store)
    plans = s["cars"].setdefault(car, [])
    if len(plans) >= MOST:
        raise conflict("too_many", f"A car has at most {MOST} of these. Remove one first.")
    s["last_id"] += 1
    plans.append({**p, "id": s["last_id"], "account": req.account["id"], "at_ms": req.now})
    _said(req, car, f"added {_name(p)}")
    return Response(201, json.dumps({"id": str(s["last_id"])}).encode())


def _plan(req):
    car = req.params["car"]
    p = next((p for p in _state(req.store)["cars"].get(car, []) if str(p["id"]) == req.params["plan"]), None)
    if p is None:
        raise ApiError(404, "not_found", "Not found. It may have been removed, or your account may not see it.")
    if req.account["role"] != "admin" and p["account"] != req.account["id"]:
        raise ApiError(403, "not_allowed", "Your account can't do this.", extra={"reason": "not_yours"})
    return car, p


def change(req):
    new = _asked(req, req.params["car"])
    car, p = _plan(req)
    was = _name(p)
    p.update(new, at_ms=req.now)
    _state(req.store)["shown"].pop(p["id"], None)
    _said(req, car, f"changed {was} to {_name(p)}")
    return {"id": str(p["id"])}


def remove(req):
    _may(req, req.params["car"])
    car, p = _plan(req)
    _state(req.store)["cars"][car].remove(p)
    _said(req, car, f"removed {_name(p)}")
    return {"id": str(p["id"]), "removed": True}


def dev(app, raw):
    """`{ clear?, add?: { plan }, shown?: { id: { fields } }, car?: { soc_pct, limit_pct, plugged }, set_times? }`."""
    b, s = json.loads(raw or b"{}"), _state(app.store)
    if b.get("clear"):
        s.update(last_id=0, cars={}, shown={}, car={})
    if "set_times" in b:
        cars = rules._settings(app.store)["cars"]
        cars.setdefault("c1", rules._car())["schedules"] = bool(b["set_times"])
    if "add" in b:
        s["last_id"] += 1
        s["cars"].setdefault("c1", []).append({"on": True, "once": False, "days": 62, "minute": 420, "pct": 90, "back_pct": 80,
                                               "heat": False, "heat_to_dc": 250, "account": "a1", "at_ms": app.clock.now(), **b["add"], "id": s["last_id"]})
    s["shown"].update({int(k): v for k, v in b.get("shown", {}).items()})
    s["car"].update(b.get("car", {}))
    return {"last_id": s["last_id"]}


def register(router):
    router.add(BASE, GET=view, POST=create)
    router.add(BASE + "/{plan}", PUT=change, DELETE=remove)
