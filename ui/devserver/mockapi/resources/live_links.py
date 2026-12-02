"""A car's live stream (docs/ui-api.md, "Live stream of a car's CAN Bridge"): where its CAN Bridge streams the car's values as
each CAN frame is seen. The car's upload token opens it while an admin has the car's live stream on (off by default).

As the real server: a sold car's live stream cannot be turned on (409 `car_sold`; one that is on can be turned off);
turning a car's live stream on asks for the admin's own password again (and the code with
two-step sign-in on); an admin of some cars sees and changes only their cars' streams. The stream itself
(`/api/can/live`) is on the real server's upload port only: the dev server has none, so no car has a newest frame here
(`last_frame_ms` and `age_ms` null) until a test says one arrived: `POST /__dev/live-frame` `{ car, age_ms? }` (the dev
server only; 409 `live_off` while the car's stream is off). The age is worked out here, by the server's clock.
"""

from __future__ import annotations

from ..errors import ApiError, bad_input
from .tesla import _only, reconfirm

BASE = "/api/v1/integrations/live-links"
IDLE_MS = 600_000  # the real live view lets go of a car 10 minutes after its newest frame


def _streams(st):
    if not hasattr(st, "live_streams"):
        st.live_streams = {}
    return st.live_streams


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


def _last(st, cid, now):
    """(last_frame_ms, age_ms) as the real server's live view gives them: the age is worked out here, by the server's own
    clock, and both are null once the car has sent nothing for 10 minutes."""
    at = _frames(st).get(cid)
    if at is None or now - at > IDLE_MS:
        return None, None
    return at, max(0, now - at)


def view(req):
    st = req.store
    seen = lambda cid: req.ds.exists(cid) and st.sees(req.account, cid)  # noqa: E731
    streams = []
    for cid, on in _order(_streams(st).items()):
        if seen(cid):
            last, age = _last(st, cid, req.now)
            streams.append({"car": {"id": cid, "name": _name(st, cid)}, "since_ms": on["since_ms"],
                            "last_frame_ms": last, "age_ms": age})
    return {"streams": streams}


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
    _only(body, ("stream", "confirm_password", "code"))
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
                del streams[cid]
                _frames(st).pop(cid, None)
            st.rev += 1
        name = _name(st, cid) or f"car {cid}"
        if on:
            st.record(req.account, "live-stream-enabled", f"live-link:{cid}",
                      f"Turned the live stream of {name} on: its upload tokens stream its values.")
        else:
            st.record(req.account, "live-stream-disabled", f"live-link:{cid}", f"Turned the live stream of {name} off.")
    return view(req)


def register(router):
    router.add(BASE, GET=get, admin=("GET",))
    router.add(BASE + "/{car}", PATCH=patch, admin=("PATCH",))
