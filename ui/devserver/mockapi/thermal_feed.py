"""The Thermal page's readings pushed as they change: `GET /cars/{car}/thermal?watch=1` and the `thermal` events of
/api/v1/events (as the real server's feed). Reading with `watch=1` lets the event streams of that sign-in session get the
car's events for WATCH_S; in memory only. Each event carries only the readings that changed, with the number of the state
before it (`prev`) and after it (`seq`, one counter for the whole server).

`POST /__dev/thermal` (the dev server only, no sign-in) stands for what the car sends and for lost events; see `dev`."""

from __future__ import annotations

import json
import threading
import time

from .errors import ApiError, bad_input
from .live import THERMAL_KEYS, thermal_object

WATCH_S = 30.0
GAP_S = 0.25
REFRESH_S = 5.0


def _value(pair):
    """What a page shows of a pair: not its time."""
    return None if pair is None else (pair["value"], pair["live"])


class ThermalFeed:
    def __init__(self, app):
        self.app = app
        self.lock = threading.Lock()
        self.seq = 1000
        self.cars = {}  # car -> { body (with its seq), sent (time.monotonic()) }
        self.watches = {}  # (session token, car) -> time.monotonic() it ends
        self.drop = 0  # events that get lost on their way (`dev`)

    def watched(self, token, car):
        return self.watches.get((token, car), 0) > time.monotonic()

    def read(self, car, token=None):
        """The answer of a GET: with `token` (watch=1) the state the next event builds on, with its number."""
        if token is None:
            return {"seq": None, **thermal_object(self.app, car, self.app.clock.now())}
        with self.lock:
            self.watches[(token, car)] = time.monotonic() + WATCH_S
            return self._step(car, asked=True)

    def look(self, streams):
        """One look at the watched cars (every 250 ms while an event stream is open)."""
        with self.lock:
            now = time.monotonic()
            self.watches = {k: t for k, t in self.watches.items() if t > now}
            open_tokens = {s.session.get("token") for s in streams}
            for car in sorted({c for t, c in self.watches if t in open_tokens}):
                self._step(car)

    def _step(self, car, asked=False):
        body = thermal_object(self.app, car, self.app.clock.now())
        mono = time.monotonic()
        old = self.cars.get(car)
        if old is None:
            self.seq += 1
            self.cars[car] = {"body": {**body, "seq": self.seq}, "sent": mono}
            return self.cars[car]["body"]
        was = old["body"]
        moved = {k: v for k, v in body["values"].items() if v != was["values"].get(k)}
        other = any(body["live"][k] != was["live"][k] for k in ("state", "asleep")) \
            or any(_value(v) != _value(was["values"].get(k)) for k, v in moved.items())
        since = mono - old["sent"]
        if not asked and not (other and since >= GAP_S or body["live"]["state"] == "live" and since >= REFRESH_S):
            return was
        if asked and not moved and not other:
            return {**body, "seq": was["seq"]}
        self.seq += 1
        new = {**body, "seq": self.seq}
        self.cars[car] = {"body": new, "sent": mono}
        self._send(car, {"car": car, "seq": new["seq"], "prev": was["seq"], "at_ms": new["at_ms"],
                         "sent_ms": self.app.clock.now(), "live": new["live"], "values": moved})
        return new

    def _send(self, car, data):
        if self.drop > 0:
            self.drop -= 1
            return
        hub = self.app.events
        with hub.lock:
            streams = list(hub.streams)
        for s in streams:
            if self.watched(s.session.get("token"), car) and self.app.store.sees(s.session["account"], car):
                s.push("thermal", data)


def dev(app, raw):
    """`POST /__dev/thermal` `{ car, values?, live?, drop?, forget? }`: what the car's thermal readings are from now on.
    `values`: `{ name: value | null }`, or for an uploaded log's reading `{ value, age_ms, live: false }`, over the
    made-up ones and kept (`autopilot_c: null`: its computer sleeps). `live`: `live`, or `stopped` (the stream ended: every reading keeps the time it has now).
    `drop`: the next that many `thermal` events are lost. `forget`: the watching ends, as 30 s after the last read."""
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    body = body if isinstance(body, dict) else {}
    car, values, live, drop = body.get("car"), body.get("values") or {}, body.get("live"), body.get("drop", 0)
    if not isinstance(car, str) or not app.ds.exists(car):
        raise ApiError(404, "no_such_car", "There is no such car.")
    if not isinstance(values, dict) or set(values) - set(THERMAL_KEYS):
        raise bad_input({"values": "An object of the thermal readings by name."})
    if live not in (None, "live", "stopped"):
        raise bad_input({"live": "One of live, stopped."})
    if type(drop) is not int or drop < 0:
        raise bad_input({"drop": "A whole number, 0 or more."})
    feed = app.thermal
    with feed.lock:
        own = app.thermal_dev.setdefault(car, {"values": {}, "stopped_ms": None})
        own["values"].update(values)
        if live is not None:
            own["stopped_ms"] = app.clock.now() if live == "stopped" else None
        feed.drop = drop
        if body.get("forget"):
            feed.watches.clear()
    return {"car": car}
