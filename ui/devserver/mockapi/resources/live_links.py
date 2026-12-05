"""A car's live stream (docs/ui-api.md, "Live stream of a car's CAN Bridge"): where its CAN Bridge streams the car's values as
each CAN frame is seen. The car's upload token opens it while an admin has the car's live stream on (off by default).

As the real server: a sold car's live stream cannot be turned on (409 `car_sold`; one that is on can be turned off);
turning a car's live stream on asks for the admin's own password again (and the code with
two-step sign-in on); an admin of some cars sees and changes only their cars' streams. The stream itself
(`/api/can/live`) is on the real server's upload port only: the dev server has none, so no car has a newest frame here
(`last_frame_ms` and `age_ms` null) until a test says one arrived: `POST /__dev/live-frame` `{ car, age_ms? }` (the dev
server only; 409 `live_off` while the car's stream is off). The age is worked out here, by the server's clock.

The car's Overview shows its stream (`overview`, `PATCH {overview}`: admin only, 409 `live_off` while the stream is
off, 409 `car_sold` for a sold car, off with the stream and for good when the car is sold, audited `live-overview-enabled` / `-disabled`): its /now and
`now` events then carry `live` (`{ state: live | stopped, last_frame_ms, arrived_ms, age_s, every_s }`) and, while a
frame came in the last 10 s, the values the stream carries stamped `smo_live` ("Live stream from the car"), the
input `smo_live` first. Marking a sold car not sold turns a switch still on from before the sale off first
(audited); `POST /__dev/live-streams-file` `{ readable }` (the dev server only) stands for the real server's file of the
switches not being readable: a sale then leaves the switch in it as it was, and marking a sold car not sold is
`503 streams_unreadable` (with `Retry-After`; the car stays sold); readable again, a sold car's switch still on goes
off, audited by the server. `--live-now live` starts with car c1's stream and Overview switch on and frames coming
(the newest 1 to 4 s old); `--live-now stopped` with its newest frame 70 s before the start.
"""

from __future__ import annotations

from .. import sources as S
from ..errors import ApiError, bad_input
from .tesla import _only, reconfirm

BASE = "/api/v1/integrations/live-links"
IDLE_MS = 600_000  # the real live view lets go of a car 10 minutes after its newest frame
FRESH_MS = 10_000  # a frame this recent is live on the Overview (the server's live_now_fresh_ms)
EVERY_S = 5  # the Overview gets the live values about this often
# the values the live stream carries (the server's live CAN view): put over the Now while it is fresh
LIVE_KEYS = ("speed_kph", "power_kw", "soc_pct", "usable_soc_pct", "soc_bms_pct", "range_km", "ideal_range_km",
             "est_range_km", "energy_remaining_kwh", "battery_c", "battery_inlet_c", "powertrain_inlet_c",
             "rear_motor_c", "front_motor_c", "rear_motor_kw", "front_motor_kw", "lv_v", "lv_battery_a", "lv_dcdc_a",
             "lv_dcdc_v", "pack_v", "pack_a", "gear")
LIVE_CHARGE_KEYS = ("power_kw", "limit_pct", "amps_a", "volts_v")


def _streams(st):
    if not hasattr(st, "live_streams"):
        st.live_streams = {}
        # --live-now: car c1's stream and its Overview switch on from the start
        if getattr(st.cfg, "live_now", "none") != "none":
            st.live_streams["c1"] = {"since_ms": st.cfg.now_ms - 86_400_000, "by": "alex", "overview": True}
    return st.live_streams


def _sold(st, cid):
    try:
        return bool(st.car_meta(cid).get("sold"))
    except Exception:  # noqa: BLE001 - a car that went
        return False


def _arrived(app, cid, t):
    """When the car's newest frame arrived (ms), by the scene or the frames a test sent; None without one."""
    scene = getattr(app.cfg, "live_now", "none")
    if cid == "c1" and scene == "live":
        return t - 1000 - ((t // 1000) % 4) * 1000
    if cid == "c1" and scene == "stopped" and cid not in _frames(app.store):
        return app.cfg.now_ms - 70_000
    return _frames(app.store).get(cid)


def overlay(app, cid, t, obj):
    """The Now as the Overview shows it: `live` set while the car's Overview shows its stream and a frame came in the
    last 10 minutes; the stream's values over the stored ones while one came in the last 10 s (else the stored
    values, each with its own source and age)."""
    obj["live"] = None
    st = app.store
    on = _streams(st).get(cid)
    if not on or not on.get("overview") or _sold(st, cid):
        return
    at = _arrived(app, cid, t)
    if at is None or t - at > IDLE_MS:
        return
    age = max(0, t - at)
    fresh = age <= FRESH_MS
    obj["live"] = {"state": "live" if fresh else "stopped", "last_frame_ms": at, "arrived_ms": at,
                   "age_s": age // 1000, "every_s": EVERY_S}
    if not fresh:
        return
    src = [S.ref("smo_live")]

    def stamp(x):
        if isinstance(x, dict) and "value" in x and x.get("value") is not None:
            x["at_ms"] = at
            x["sources"] = list(src)
    for k in LIVE_KEYS:
        stamp(obj.get(k))
    for k in LIVE_CHARGE_KEYS:
        stamp((obj.get("charge") or {}).get(k))
    obj["inputs"] = [{**S.ref("smo_live"), "last_ms": at, "received_ms": at}] + \
        [i for i in obj.get("inputs") or [] if i.get("kind") != "smo_live"]
    obj["stale"] = False
    obj["at_ms"] = max(obj.get("at_ms") or 0, at)


def _name(st, cid):
    try:
        return st.car_meta(cid).get("name") or None
    except Exception:  # noqa: BLE001 - a car that went: no name
        return None


def _order(items):
    return sorted(items, key=lambda kv: (len(kv[0]), kv[0]))


def _frames(st):
    """When each car's newest live frame arrived (virtual clock, ms): only what `dev_frame` put there."""
    if not hasattr(st, "live_frames"):
        st.live_frames = {}
    return st.live_frames


def _last(app, cid, now):
    """(last_frame_ms, age_ms) as the real server's live view gives them: the age is worked out here, by the server's own
    clock, and both are null once the car has sent nothing for 10 minutes."""
    at = _arrived(app, cid, now)
    if at is None or now - at > IDLE_MS:
        return None, None
    return at, max(0, now - at)


def view(req):
    st = req.store
    seen = lambda cid: req.ds.exists(cid) and st.sees(req.account, cid)  # noqa: E731
    streams = []
    for cid, on in _order(_streams(st).items()):
        if seen(cid):
            last, age = _last(req.app, cid, req.now)
            streams.append({"car": {"id": cid, "name": _name(st, cid)}, "since_ms": on["since_ms"],
                            "last_frame_ms": last, "age_ms": age,
                            "overview": bool(on.get("overview")) and not _sold(st, cid)})
    return {"streams": streams}


def car_sold(st, account, cid):
    """A car was marked sold: its Overview switch goes off for good (it stays off if the car is not sold again), audited
    `live-overview-disabled`, as the real server's `live_link::car_sold`."""
    on = _streams(st).get(cid)
    if not on or not on.get("overview") or _unreadable(st):  # (the file can't be read: it stays as it is)
        return
    with st.lock:
        on["overview"] = False
        st.rev += 1
    name = _name(st, cid) or f"car {cid}"
    st.record(account, "live-overview-disabled", f"live-link:{cid}",
              f"Turned the live stream off on the Overview of {name}: the car was marked sold.")


def _unreadable(st):
    return bool(getattr(st, "live_streams_unreadable", False))


def unsell_check(st):
    """A sold car about to be marked not sold: `503 streams_unreadable` while the switches' file can't be read, as the
    real server (its Overview switch must be known to be off before the car is not sold)."""
    if _unreadable(st):
        raise ApiError(503, "streams_unreadable",
                       "The cars' live stream switches can't be read just now, so the car stays marked sold until its "
                       "Overview's live stream is known to be off. Try again in a moment.",
                       headers={"Retry-After": "5"})


def unsell_clear(st, cid):
    """A sold car about to be marked not sold, its file readable (`unsell_check`): a switch still on from before the
    sale goes off first, while the car is still sold, whatever the change then does. Whether it was on."""
    on = _streams(st).get(cid)
    if not on or not on.get("overview"):
        return False
    with st.lock:
        on["overview"] = False
        st.rev += 1
    return True


def car_unsold(st, account, cid, failed=False):
    """The audit entry, `live-overview-disabled`, of a switch `unsell_clear` turned off, as the real server's
    `live_link::car_unsold`: after the car's own entry when the car was marked not sold, alone (the car is still sold)
    when the change failed."""
    name = _name(st, cid) or f"car {cid}"
    words = "the car was marked sold." if failed else "it was on from before the car was marked sold."
    st.record(None if failed else account, "live-overview-disabled", f"live-link:{cid}",
              f"Turned the live stream off on the Overview of {name}: {words}")


def dev_streams_file(app, raw):
    """`POST /__dev/live-streams-file` `{ readable }` (the dev server only, no sign-in): the real server's file of the
    cars' live stream switches can be read or not. Readable again, a sold car's switch still on goes off (the real
    server's next read of it), audited by the server."""
    import json
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    readable = body.get("readable") if isinstance(body, dict) else None
    if not isinstance(readable, bool):
        raise bad_input({"readable": "Required: true or false."})
    st = app.store
    st.live_streams_unreadable = not readable
    if readable:
        for cid, on in _order(list(_streams(st).items())):
            if on.get("overview") and _sold(st, cid):
                with st.lock:
                    on["overview"] = False
                    st.rev += 1
                name = _name(st, cid) or f"car {cid}"
                st.record(None, "live-overview-disabled", f"live-link:{cid}",
                          f"Turned the live stream off on the Overview of {name}: the car was marked sold.")
    return {"readable": readable}


def dev_frame(app, raw):
    """`POST /__dev/live-frame` `{ car, age_ms? }` (the dev server only, no sign-in): a frame of the car's live stream
    arrived `age_ms` ago (default now), as a CAN Bridge's stream would do on the real server's upload port. 409
    `live_off` while the car's live stream is off, as the upload port answers."""
    import json
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    cid = body.get("car") if isinstance(body, dict) else None
    age = body.get("age_ms", 0) if isinstance(body, dict) else 0
    if not isinstance(cid, str) or not app.ds.exists(cid):
        raise ApiError(404, "no_such_car", "There is no such car.")
    if not isinstance(age, int) or isinstance(age, bool) or age < 0:
        raise bad_input({"age_ms": "A whole number of milliseconds, 0 or more."})
    st = app.store
    if cid not in _streams(st):
        raise ApiError(409, "live_off", "This car's live stream is off.")
    _frames(st)[cid] = app.clock.now() - age
    return {"car": cid, "last_frame_ms": _frames(st)[cid]}


def get(req):
    return view(req)


def _car(req):
    cid = req.params["car"]
    if not req.ds.exists(cid) or not req.store.sees(req.account, cid):
        raise ApiError(404, "no_such_car", "There is no such car, or your account may not see it.")
    return cid


def patch(req):
    cid = _car(req)
    body = req.json()
    _only(body, ("stream", "overview", "confirm_password", "code"))
    if "overview" in body:
        if "stream" in body:
            raise bad_input({"overview": "One at a time: stream or overview."})
        return _overview(req, cid, body.get("overview"))
    on = body.get("stream")
    if not isinstance(on, bool):
        raise bad_input({"stream": "Required: true or false."})
    if on:
        if req.store.car_meta(cid).get("sold"):
            raise ApiError(409, "car_sold", "A sold car is not read, so its live stream stays off.")
        reconfirm(req, body)
    st = req.store
    streams = _streams(st)
    if (cid in streams) != on:
        with st.lock:
            if on:
                streams[cid] = {"since_ms": req.now, "by": req.account["name"]}
            else:
                shown = streams.pop(cid).get("overview")
                _frames(st).pop(cid, None)
            st.rev += 1
        name = _name(st, cid) or f"car {cid}"
        if not on and shown:
            st.record(req.account, "live-overview-disabled", f"live-link:{cid}",
                      f"Turned the live stream off on the Overview of {name}, with its live stream.")
        if on:
            st.record(req.account, "live-stream-enabled", f"live-link:{cid}",
                      f"Turned the live stream of {name} on: its upload tokens stream its values.")
        else:
            st.record(req.account, "live-stream-disabled", f"live-link:{cid}", f"Turned the live stream of {name} off.")
    return view(req)


def _overview(req, cid, on):
    """`PATCH {overview}`: the car's Overview shows its live stream or not (no password again: the stream's was)."""
    if not isinstance(on, bool):
        raise bad_input({"overview": "Required: true or false."})
    st = req.store
    if on and _sold(st, cid):
        raise ApiError(409, "car_sold", "A sold car is not read, so its Overview shows no live stream.")
    stream = _streams(st).get(cid)
    if stream is None:
        if on:
            raise ApiError(409, "live_off", "Turn the car's live stream on first.")
        return view(req)
    if bool(stream.get("overview")) != on:
        with st.lock:
            stream["overview"] = on
            st.rev += 1
        name = _name(st, cid) or f"car {cid}"
        if on:
            st.record(req.account, "live-overview-enabled", f"live-link:{cid}",
                      f"Turned the live stream on on the Overview of {name}: about every 5 s.")
        else:
            st.record(req.account, "live-overview-disabled", f"live-link:{cid}",
                      f"Turned the live stream off on the Overview of {name}.")
    return view(req)


def register(router):
    router.add(BASE, GET=get, admin=("GET",))
    router.add(BASE + "/{car}", PATCH=patch, admin=("PATCH",))
