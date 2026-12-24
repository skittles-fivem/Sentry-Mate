"""How good the connection of a car's SMO app is (docs/smo-link.md; the real readings come in over POST /api/can/link,
crates/ingest/src/link.rs, and crates/ingest/src/link_view.rs works out what they come to).

Made-up readings for c1, as the scene of `--link` says (config.py LINK), with three spells offline; the other cars never
sent any. They are made anew at each look, so a reading of a connected app is always a few seconds old. `POST
/__dev/link` `{ car, scene }` (the dev server only) puts a car in another scene and tells its open pages (`link`).
"""

from __future__ import annotations

import json

from ..config import LINK
from ..errors import bad_input, no_such_car
from ..util import HOUR, MIN

CAR = "c1"
RUN = "9f2c4e10a7b3d852"
SEC = 1000
EVERY = 5 * MIN
OUTAGE_KEYS = ("start_ms", "end_ms", "why", "alive", "net", "rssi_dbm")


def _scenes(app):
    st = app.store.__dict__
    return st.setdefault("link_scenes", {CAR: app.cfg.link})


def _reading(now, ago, **more):
    r = {"run": RUN, "seq": 412, "t": now - ago, "received_ms": now - ago, "event": "tick", "up_s": 8120, "net": "wifi",
         "rssi_dbm": -61, "level": 3, "internet": True, "rtt_ms": 84, "can_age_ms": 40, "logs_waiting": 0,
         "last_upload_ms": now - ago - 3 * MIN, "upload_error": None, "temp_c": 41.5}
    r.update(more)
    return r


def _state(scene, now):
    """(the newest reading, the state, since when, all that is wrong, whether the unit started again)."""
    if scene == "weak":
        return _reading(now, 8 * SEC, rssi_dbm=-86, level=1), "weak", now - 12 * MIN, ["weak"], False
    if scene == "no-internet":
        return _reading(now, 8 * SEC, internet=False, rssi_dbm=-48, level=4), "no_internet", now - 6 * MIN, \
            ["no_internet"], False
    if scene == "lost":
        return _reading(now, 4 * MIN, rssi_dbm=-86, level=1), "lost", now - 4 * MIN, ["weak"], False
    if scene in ("asleep", "off"):
        event = "sleep" if scene == "asleep" else "shutdown"
        return _reading(now, 4 * HOUR, event=event), scene, now - 4 * HOUR, [], False
    if scene in ("restarted", "rebooted"):
        up = 45 if scene == "rebooted" else 91_000
        return _reading(now, 5 * SEC, run="41d07be2c95a6f38", seq=4, up_s=up, last_upload_ms=None), "restarted", \
            now - MIN, [], scene == "rebooted"
    if scene == "can-quiet":
        return _reading(now, 8 * SEC, can_age_ms=12 * MIN - 8 * SEC), "can_quiet", now - 12 * MIN, ["can_quiet"], False
    if scene == "uploads-stuck":
        return _reading(now, 8 * SEC, logs_waiting=3, last_upload_ms=now - 22 * MIN, upload_error="timeout"), \
            "uploads_stuck", now - 15 * MIN, ["uploads_stuck"], False
    if scene == "live-only":  # its readings stopped, its live stream goes on
        return _reading(now, 9 * HOUR), "ok", None, [], False
    return _reading(now, 8 * SEC), "ok", now - 50 * MIN, [], False


def link(req):
    scene, now = _scenes(req.app).get(req.car, "none"), req.now
    if scene == "none":
        return {"last": None, "heard_ms": None, "live_ms": None, "state": "none", "state_since_ms": None, "reasons": [],
                "rebooted": False, "recent": [], "outages": []}
    last, state, since, reasons, rebooted = _state(scene, now)
    outages = [dict(zip(OUTAGE_KEYS, o)) for o in (
        (now - 5 * HOUR, now - 5 * HOUR + 12 * MIN, "signal", True, "cellular", -119),
        (now - 9 * HOUR, now - 9 * HOUR + 25 * MIN, "unit", False, "wifi", -64),
        (now - 26 * HOUR, now - 26 * HOUR + 7 * MIN, "server", True, "wifi", -58),
    )]
    recent = []
    for t in range(now - 24 * HOUR, last["t"], EVERY):
        if any(o["start_ms"] <= t < o["end_ms"] and not o["alive"] for o in outages):
            continue
        out = any(o["start_ms"] <= t < o["end_ms"] and o["why"] == "signal" for o in outages)
        recent.append({"t": t, "net": "none" if out else "wifi",
                       "rssi_dbm": None if out else -58 - (t // EVERY) % 9, "internet": not out})
    recent.append({k: last[k] for k in ("t", "net", "rssi_dbm", "internet")})
    return {"last": last, "heard_ms": last["received_ms"], "live_ms": now - SEC if scene == "live-only" else None,
            "state": state, "state_since_ms": since, "reasons": reasons, "rebooted": rebooted, "recent": recent, "outages": outages}


def dev(app, raw):
    """`POST /__dev/link` `{ car, scene }`: the car's app says so from now on."""
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    body = body if isinstance(body, dict) else {}
    car, scene = body.get("car"), body.get("scene")
    if not isinstance(car, str) or not app.ds.exists(car):
        raise no_such_car()
    if scene not in LINK:
        raise bad_input({"scene": f"One of {', '.join(LINK)}."})
    with app.write_lock:
        _scenes(app)[car] = scene
    app.events.publish("link", {"car": car}, car=car)
    return {"car": car, "scene": scene}


def register(router):
    router.add("/api/v1/cars/{car}/link", GET=link)
