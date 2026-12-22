"""Removing a car for good (docs/ui-api.md, "Removing a car"): `DELETE /cars/{car}`, what it would take with it
(`GET /cars/{car}/removal-preview`) and what is not done yet (`GET /system/car-removals`).

As the real server: only an admin who sees every car; the body is checked first, then the version, the name, what is in
the way (409) and the password; the answer is 202 and the work follows a restart (asked again while it is under way: the
same 202, and nothing twice). While a removal is listed no export and no move code is made. Here the featured cars and
the sold car can go (a synthetic car has nothing stored: 409 `changed_meanwhile`). It moves on with real time, also with
--freeze-clock, at each request. `--car-removal` says how it goes:

- `quick` (the default): no restart is played; the car is gone after about a second, all of it after two.
- `restart`: the server is away for about 3 s (every /api answer is a bare 503, the event streams end), and comes back
  without the car. No `fleet` event tells it: a page open elsewhere finds out by its next read.
- `fail`: the first try stops before anything is deleted (`waiting`, with a reason); the next one goes through.
- `stuck`: the car is gone, but the last of its files can't be deleted (`waiting`, with a reason).
"""

from __future__ import annotations

import time

from ..conventions import Response, json_bytes
from ..errors import ApiError, bad_input, conflict, invalid
from .tesla import _only, need_every_car, reconfirm

GONE_S, DONE_S = 1.0, 2.0  # quick: since the request
DOWN_S, UP_S, BACK_DONE_S = 0.4, 3.4, 5.0  # restart
NO_CAR = (None, "new", "leave_out", "needs_car")  # what a row of another service is matched to when that is no car here
FAILED = "Could not delete the car's folder (made up)."
STUCK = "Could not delete 2 files of the car (made up)."

BLOCKED = {
    "import_running": "An import is under way or not finished. Finish or discard it first.",
    "export_preparing": "An export file is being made. Wait for it, or cancel it.",
    "move_under_way": "A move to another server is under way, or a move code waits. Wait for it, or cancel it.",
    "full_rebuild_running": "A full rebuild is running or planned. Wait for it, or cancel it.",
}


def _all(st):
    if not hasattr(st, "car_removals"):
        st.car_removals = {}  # car -> { name, state, error, asked_ms, _t (monotonic), _gone, _fail, _cut }
        st.car_removal_failed = set()  # --car-removal fail: the cars whose first try stopped
    return st.car_removals


def down(app):
    """--car-removal restart: whether the server is away now (server.py answers 503)."""
    if app.cfg.car_removal != "restart":
        return False
    t = time.monotonic()
    return any(DOWN_S <= t - r["_t"] < UP_S for r in list(_all(app.store).values()))


def advance(app):
    """Moves each removal on by the time that passed (at each request)."""
    st = app.store
    if not _all(st):
        return
    how = app.cfg.car_removal
    with st.lock:
        for car, r in list(st.car_removals.items()):
            if r["state"] == "waiting":
                continue
            t = time.monotonic() - r["_t"]
            if how == "restart" and t >= DOWN_S and not r["_cut"]:
                r["_cut"] = True
                app.events.cut()
            if t < (UP_S if how == "restart" else GONE_S):
                continue
            if r["_fail"]:
                r.update(state="waiting", error=FAILED)
                st.rev += 1
                continue
            if not r["_gone"]:
                r.update(_gone=True, state="finishing")
                _forget(app, car, tell=how != "restart")
            if t < (BACK_DONE_S if how == "restart" else DONE_S):
                continue
            if how == "stuck":
                r.update(state="waiting", error=STUCK)
                continue
            del st.car_removals[car]
            st.record(None, "car-removed", f"car:{car}", f"Removed {r['name']} and everything recorded for it.", car=car)


def _forget(app, car, tell):
    """Everything the dev server keeps under this car's id goes, and nothing of another car's."""
    st, ds = app.store, app.ds
    ds.featured = {c: h for c, h in ds.featured.items() if c != car}  # (a new dict: other threads go through the old one)
    if tell:  # (once the car is gone, and before the accounts lose it: only who saw the car is told)
        app.events.publish("fleet", {"car": car, "change": "removed", "name": None}, car=car)
    for name in ("car_over", "car_settings", "health_service", "tokens", "rules", "rebuilds", "car_pictures", "repairs",
                 "live_streams", "car_pairings"):
        d = getattr(st, name, None)
        if isinstance(d, dict):
            d.pop(car, None)
    st.keys = [k for k in st.keys if k["car"] != car]
    st.trips = {i: t for i, t in st.trips.items() if t.get("car") != car}
    st.full_stale = {c for c in st.full_stale if c != car}
    for a in st.accounts.values():
        if a["cars"] != "all":  # (a list stays a list: an empty one sees no car, never every car)
            a["cars"] = [c for c in a["cars"] if c != car]
    for p in st.prefs.values():
        for k in ("main_car", "last_car"):
            if p.get(k) == car:
                p[k] = None
        for k in ("pinned_cars", "car_order"):
            if car in (p.get(k) or ()):
                p[k] = [c for c in p[k] if c != car]
    # an import only this car was in goes with it; one with rows of other cars, or rows waiting for a car, stays
    held = {h.get("import") for h in st.holds.values() if h["status"] == "waiting"}
    alone = {i for i, j in st.imports.items() if i not in held and any(c.get("match") == car for c in j["cars"])
             and all(c.get("match") in (car, *NO_CAR) for c in j["cars"])}
    st.imports = {i: j for i, j in st.imports.items() if i not in alone}
    # a car of another service that was matched to it is left out: it never makes this car again by itself
    rows = [c for t in (st.tesla, st.teslafi) for a in t["accounts"].values() for c in a["cars"]]
    for c in rows + list(st.teslamate.get("cars") or []) + [c for j in st.imports.values() for c in j["cars"]]:
        if c.get("match") == car:
            c["match"] = "leave_out"
    for wc in st.wallconnectors["items"].values():
        if car in wc["cars"]:
            wc["cars"] = [c for c in wc["cars"] if c != car]
            if not wc["cars"]:  # (an empty list would mean every car)
                wc["paused"] = True
    if st.mqtt.get("cars") is not None:
        st.mqtt["cars"] = [c for c in st.mqtt["cars"] if c != car]
    link = (getattr(st, "stream_deck", None) or {}).get("link")
    if link:
        link["cars"] = [c for c in link["cars"] if c != car]
    broker = getattr(st, "mqtt_broker", None)
    if broker:
        broker["topics"]["cars"].pop(car, None)
    control = getattr(st, "car_control", None)
    if control:
        control["cars"].pop(car, None)
    # rows given to it went with it (rows that came off another car stay noted as off that one); rows off it stay
    for i, h in list(st.holds.items()):
        if h.get("to_car") == car:
            if h.get("import") is None and h.get("from_car"):
                h.update(to_car=None, name=None)
            else:
                del st.holds[i]
        elif h.get("from_car") == car:
            h.update(from_car=None, off_removed=True)
    for j in st.imports.values():
        j["moves"] = [m for m in j.get("moves") or [] if m.get("from_car") != car]
        for m in j["moves"]:
            if m.get("to_car") == car:
                m.update(to_car=None, to_name=None)
    st.exports.clear()  # each holds this car too
    if app.cache.get("invoices") is not None:  # (the other cars' sessions keep their ids)
        app.cache["invoices"] = [s for s in app.cache["invoices"] if s["car"] != car]
    st.rev += 1


def _blockers(req):
    from . import fullrebuild, imports, moving
    st = req.store
    out = []
    if imports.running_import(req):
        out.append("import_running")
    if any(moving.export_view(e, req.now)["state"] == "preparing" for e in list(st.exports.values())):
        out.append("export_preparing")
    if moving._old_phase(st, req.now)[0] in ("offered", "copying", "paused"):
        out.append("move_under_way")
    if fullrebuild._seen_running(req):
        out.append("full_rebuild_running")
    return out


def get_preview(req):
    need_every_car(req)
    st, car = req.store, req.car
    shared = []
    for j in st.imports.values():
        cars = {c.get("match") for c in j["cars"]} - set(NO_CAR)
        if car in cars and len(cars) > 1:
            shared.append(j["name"])
    on = []
    if any(k["car"] == car for k in st.keys):
        on.append("can")
    if car in (getattr(st, "car_pairings", None) or {}):
        on.append("sentry_usb")
    if any(c["match"] == car for a in st.tesla["accounts"].values() for c in a["cars"]):
        on.append("tesla")
    if any(c["match"] == car for a in st.teslafi["accounts"].values() for c in a["cars"]):
        on.append("teslafi")
    if any(c["match"] == car for c in st.teslamate.get("cars") or []):
        on.append("teslamate")
    if any(car in wc["cars"] for wc in st.wallconnectors["items"].values()):
        on.append("wall_connector")
    return {"shared_imports": shared, "unclaimed_keys": [k["key"] for k in st.keys if k["car"] is None],
            "other_lots": sum(1 for h in st.holds.values() if h.get("from_car") == car and h["status"] != "assigned"),
            "connected": on, "blockers": _blockers(req)}


def delete_car(req):
    need_every_car(req)
    st, car = req.store, req.car
    body = req.json()
    _only(body, ("version", "name", "confirm_password", "code"))
    if not isinstance(body.get("name"), str):
        raise bad_input({"name": "Type the car's name."})
    meta = st.car_meta(car)
    req.version_check(meta["version"])
    if body["name"].strip() != meta["name"].strip():
        raise invalid({"name": "Type the car's name exactly as it is shown."})
    for code in _blockers(req):
        raise conflict(code, BLOCKED[code])
    if car not in req.ds.featured:
        raise conflict("changed_meanwhile", "The dev server can't remove a car made up on the fly.")
    reconfirm(req, body)
    answer = Response(202, json_bytes({"accepted": True, "restarting": True, "car": car}))
    old = _all(st).get(car)
    if old and old["state"] != "waiting":
        return answer
    fail = req.app.cfg.car_removal == "fail" and car not in st.car_removal_failed
    if fail:
        st.car_removal_failed.add(car)
    st.car_removals[car] = {"name": meta["name"], "state": "asked", "error": None, "asked_ms": req.now,
                            "_t": time.monotonic(), "_gone": False, "_fail": fail, "_cut": False}
    st.record(req.account, "car-remove-started", f"car:{car}",
              f"Started removing {meta['name']} and everything recorded for it.", car=car)
    return answer


def list_removals(req):
    need_every_car(req)
    return {"items": [{"car": c, **{k: r[k] for k in ("name", "state", "error", "asked_ms")}}
                      for c, r in list(_all(req.store).items())]}


def notices(req):
    """`car_removal_waiting` for a removal that stopped (an admin of every car)."""
    out = []
    for c, r in list(_all(req.store).items()):
        if not r["error"]:
            continue
        why = r["error"].rstrip(".")
        if r["_gone"]:
            said = f"{r['name']} is removed, but not all of it is gone yet: {why}. The server tries again."
            link = "/settings/cars"
        else:
            said = f"{r['name']} could not be removed, and part of its data may be gone: {why}. Remove it again."
            link = f"/settings/cars/{c}"
        out.append({"code": "car_removal_waiting", "level": "warning", "message": said, "since_ms": r["asked_ms"],
                    "fix_link": link, "detail": {"car": c, "name": r["name"]}})
    return out


def refuse_while_removing(req):
    """No export and no move code is made while a car is being removed: it would carry a part of it."""
    if _all(req.store):
        raise conflict("car_removing", "A car is being removed: wait until that is done.")


def refuse_while_down(app):
    if down(app):
        raise ApiError(503, None, "The server is starting again.")


def register(router):
    router.add("/api/v1/cars/{car}", DELETE=delete_car, admin=("DELETE",))
    router.add("/api/v1/cars/{car}/removal-preview", GET=get_preview, admin=("GET",))
    router.add("/api/v1/system/car-removals", GET=list_removals, admin=("GET",))
