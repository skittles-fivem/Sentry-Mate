"""A car's live stream (docs/ui-api.md, "Live stream of a car's CAN Bridge"): where its CAN Bridge streams the car's values as
each CAN frame is seen. The car's upload token opens it while an admin has the car's live stream on (off by default).

As the real server: a sold car's live stream cannot be turned on (409 `car_sold`; one that is on can be turned off);
turning a car's live stream on asks for the admin's own password again (and the code with
two-step sign-in on); an admin of some cars sees and changes only their cars' streams. The stream itself
(`/api/can/live`) is on the real server's upload port only: the dev server has none, so no car has a newest frame here
(`last_frame_ms` and `age_ms` null) until a test says one arrived: `POST /__dev/live-frame` `{ car, age_ms?, values? }` (the dev
server only; 409 `live_off` while the car's stream is off). The age is worked out here, by the server's clock.

The car's Overview shows its stream (`overview`: on with the stream; `PATCH {overview}`: admin only, 409 `live_off`
while the stream is off, 409 `car_sold` for a sold car, off with the stream and for good when the car is sold, audited
`live-overview-enabled` / `-disabled`; `overview_applied` beside it, the real server's engine's state, here always the
switch's): its /now and `now` events then carry `live` (`{ state: live | stopped, last_frame_ms, arrived_ms, age_s,
every_ms, every_s }`; `hidden`, with no value of the stream, while the switch is off and a frame came in the last
15 s) and, while a frame came in the last 15 s, the values the stream carries stamped `smo_live` ("Live stream from the car"), the
input `smo_live` first. Marking a sold car not sold turns a switch still on from before the sale off first
(audited); `POST /__dev/live-streams-file` `{ readable }` (the dev server only) stands for the real server's file of the
switches not being readable: a sale then leaves the switch in it as it was, and marking a sold car not sold is
`503 streams_unreadable` (with `Retry-After`; the car stays sold); readable again, a sold car's switch still on goes
off, audited by the server. `--live-now live` starts with car c1's stream and Overview switch on and frames coming
(the newest under 250 ms old, as frames come several times a second); `--live-now stopped` with its newest frame 70 s
before the start. While a car's Overview shows its stream, its `now` events go as the server's live tick sends them:
every 250 ms (events.LIVE_TICK_S) while its values change (a frame's `values`), every 2 s (events.LIVE_REFRESH_S)
while only their times move, with the stopped Now once the newest frame is 15 s old
(`overview_cars`); the other featured cars' every --sse-interval-ms.
"""

from __future__ import annotations

from .. import sources as S
from ..errors import ApiError, bad_input
from .tesla import _only, reconfirm

BASE = "/api/v1/integrations/live-links"
IDLE_MS = 600_000  # the real live view lets go of a car 10 minutes after its newest frame
FRESH_MS = 15_000  # a frame this recent is live, on the Overview and the Stream Deck (the server's LIVE_FRESH_MS)
EVERY_MS = 250  # the Overview gets the live values as they change, at most this often (live_now_every_ms)
# the values the live stream carries (the server's live CAN view: every value of the Now read on the CAN bus but a
# position and the bricks): put over the Now while it is fresh
LIVE_KEYS = ("speed_kph", "power_kw", "soc_pct", "usable_soc_pct", "soc_bms_pct", "range_km", "ideal_range_km",
             "est_range_km", "energy_remaining_kwh", "odometer_km", "outside_c", "cabin_c", "battery_c",
             "battery_inlet_c", "powertrain_inlet_c", "rear_motor_c", "front_motor_c", "rear_motor_kw",
             "front_motor_kw", "rear_magnet_c", "front_magnet_c", "rear_inverter_c", "front_inverter_c",
             "charge_pin1_c", "charge_pin2_c", "charge_pin3_c", "setpoint_left_c", "setpoint_right_c", "lv_v",
             "lv_battery_a", "lv_dcdc_a", "lv_dcdc_v", "set_speed_kph", "speed_limit_kph", "pack_v", "pack_a",
             "tyre_low", "gear")
# (each tyre's pair of these arrays)
LIVE_TYRE_KEYS = ("tyres_kpa", "tyres_c")
LIVE_CHARGE_KEYS = ("status", "plugged", "kind", "power_kw", "volts_v", "amps_a", "phases", "pilot_a", "limit_source",
                    "limit_pct")
# the flags the car sends (not battery_health_test, reduced_range); `doors` is { fl, fr, rl, rr }
LIVE_FLAG_KEYS = ("sentry", "sentry_event_guess", "service_mode", "service_mode_plus", "user_present", "keep_climate",
                  "climate", "battery_preconditioning", "keep_warm", "accessory_power", "power_state", "parking_brake",
                  "tow_mode", "trailer", "lights", "turn_left", "turn_right", "trunk", "frunk", "charge_port_open", "display_on")
DOORS = ("fl", "fr", "rl", "rr")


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
        return t - t % EVERY_MS
    if cid == "c1" and scene == "stopped" and cid not in _frames(app.store):
        return app.cfg.now_ms - 70_000
    return _frames(app.store).get(cid)


def overlay(app, cid, t, obj):
    """The Now as the Overview shows it: `live` set while the car's Overview shows its stream and a frame came in the
    last 10 minutes; the stream's values over the stored ones while one came in the last 15 s (else the stored
    values, each with its own source and age). The stream on and sending (a frame in the last 15 s) while the car's
    Overview switch is off: `live` `hidden` (the frame's times only), none of the stream's values. (The server sends a
    hidden car's Now again every 5 s while frames come; the featured car's Now pushed every --sse-interval-ms stands in
    for it here.)"""
    obj["live"] = None
    st = app.store
    on = _streams(st).get(cid)
    if not on or _sold(st, cid):
        return
    at = _arrived(app, cid, t)
    if at is None or t - at > IDLE_MS:
        return
    age = max(0, t - at)
    fresh = age <= FRESH_MS
    if not on.get("overview"):
        if fresh:
            obj["live"] = {"state": "hidden", "last_frame_ms": at, "arrived_ms": at, "age_s": age // 1000,
                           "every_ms": EVERY_MS, "every_s": max(1, -(-EVERY_MS // 1000))}
        return
    obj["live"] = {"state": "live" if fresh else "stopped", "last_frame_ms": at, "arrived_ms": at,
                   "age_s": age // 1000, "every_ms": EVERY_MS, "every_s": max(1, -(-EVERY_MS // 1000))}
    if not fresh:
        return
    src = [S.ref("smo_live")]

    def stamp(x):
        if isinstance(x, dict) and "value" in x and x.get("value") is not None:
            x["at_ms"] = at
            x["sources"] = list(src)
    for k in LIVE_KEYS:
        stamp(obj.get(k))
    for k in LIVE_TYRE_KEYS:
        for x in obj.get(k) or []:
            stamp(x)
    for k in LIVE_CHARGE_KEYS:
        stamp((obj.get("charge") or {}).get(k))
    flags = obj.get("flags") or {}
    for k in LIVE_FLAG_KEYS:
        stamp(flags.get(k))
    for k in DOORS:
        stamp((flags.get("doors") or {}).get(k))
    # the values the newest frame carried (`/__dev/live-frame` `values`): the stream's own, over the stored ones (a
    # dotted name, `flags.sentry`, `flags.doors.fl`, `charge.plugged`, goes into its object)
    for k, v in _frame_values(st).get(cid, {}).items():
        *path, last = k.split(".")
        into = obj
        for p in path:
            if not isinstance(into.get(p), dict):
                into[p] = {}
            into = into[p]
        into[last] = {"value": v, "at_ms": at, "sources": list(src)}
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


def _frame_values(st):
    """The values each car's newest live frame carried, of LIVE_KEYS (`dev_frame`'s `values`): none by default, the
    stored values stamped as the stream's."""
    if not hasattr(st, "live_frame_values"):
        st.live_frame_values = {}
    return st.live_frame_values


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
                            "overview": bool(on.get("overview")) and not _sold(st, cid),
                            # (the real server's engine has it on: here always as the switch says)
                            "overview_applied": bool(on.get("overview")) and not _sold(st, cid)})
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


def _frame_value_ok(k, v):
    """A `/__dev/live-frame` value: a number of LIVE_KEYS (not the gear; `tyre_low` true or false, as the server's), or a
    flag's or a charge value's by its dotted name, a number, a bool or a word."""
    if k == "tyre_low":
        return isinstance(v, bool)
    if k in LIVE_KEYS:
        return k != "gear" and isinstance(v, (int, float)) and not isinstance(v, bool)
    named = (k.startswith("flags.") and (k[6:] in LIVE_FLAG_KEYS or k[6:] in tuple(f"doors.{d}" for d in DOORS))
             or k.startswith("charge.") and k[7:] in LIVE_CHARGE_KEYS)
    return named and isinstance(v, (int, float, bool, str))


def dev_frame(app, raw):
    """`POST /__dev/live-frame` `{ car, age_ms?, values? }` (the dev server only, no sign-in): a frame of the car's live
    stream arrived `age_ms` ago (default now), as a CAN Bridge's stream would do on the real server's upload port;
    `values` (`{ speed_kph: 52, "flags.sentry": true, ... }`, of the values the stream carries: a number of LIVE_KEYS
    (`tyre_low` true or false),
    or by a dotted name a flag (`flags.<LIVE_FLAG_KEYS>`, `flags.doors.<fl|fr|rl|rr>`) or a charge value
    (`charge.<LIVE_CHARGE_KEYS>`), a number, true or false, or a word) are what it carried, kept until the next frame
    that gives some. 409 `live_off` while the car's live stream is off, as the upload port answers."""
    import json
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    cid = body.get("car") if isinstance(body, dict) else None
    age = body.get("age_ms", 0) if isinstance(body, dict) else 0
    values = body.get("values") if isinstance(body, dict) else None
    if not isinstance(cid, str) or not app.ds.exists(cid):
        raise ApiError(404, "no_such_car", "There is no such car.")
    if not isinstance(age, int) or isinstance(age, bool) or age < 0:
        raise bad_input({"age_ms": "A whole number of milliseconds, 0 or more."})
    if values is not None and not (isinstance(values, dict) and all(_frame_value_ok(k, v) for k, v in values.items())):
        raise bad_input({"values": "An object of the values the stream carries: each a number, or a flag's or a "
                                   "charge value's (by its dotted name) a number, true or false, or a word."})
    st = app.store
    if cid not in _streams(st):
        raise ApiError(409, "live_off", "This car's live stream is off.")
    _frames(st)[cid] = app.clock.now() - age
    if values:
        _frame_values(st)[cid] = dict(values)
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
                # (on with the stream: the car's Overview shows it, an admin's to turn off)
                streams[cid] = {"since_ms": req.now, "by": req.account["name"], "overview": True}
            else:
                shown = streams.pop(cid).get("overview")
                _frames(st).pop(cid, None)
                _frame_values(st).pop(cid, None)
            st.rev += 1
        name = _name(st, cid) or f"car {cid}"
        if not on and shown:
            st.record(req.account, "live-overview-disabled", f"live-link:{cid}",
                      f"Turned the live stream off on the Overview of {name}, with its live stream.")
        if on:
            st.record(req.account, "live-stream-enabled", f"live-link:{cid}",
                      f"Turned the live stream of {name} on: its upload tokens stream its values.")
            st.record(req.account, "live-overview-enabled", f"live-link:{cid}",
                      f"Showed the live stream on the Overview of {name}, with its live stream.")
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
                      f"Turned the live stream on on the Overview of {name}: as its values change.")
        else:
            st.record(req.account, "live-overview-disabled", f"live-link:{cid}",
                      f"Turned the live stream off on the Overview of {name}.")
    return view(req)


def register(router):
    router.add(BASE, GET=get, admin=("GET",))
    router.add(BASE + "/{car}", PATCH=patch, admin=("PATCH",))


def overview_cars(app):
    """The cars whose Overview shows their live stream now (stream and switch on, not sold): their `now` events go
    as the server's live tick sends them (events.EventHub.live_round)."""
    st = app.store
    return [cid for cid, on in _order(_streams(st).items())
            if on.get("overview") and not _sold(st, cid) and app.ds.exists(cid)]
