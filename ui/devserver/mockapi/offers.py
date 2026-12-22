"""The updates a car was offered (docs/ui-api.md, `/cars/{car}/update-offers`): the list, the timeline's `update_offered`
and `update_gone` rows, `off_can.update_gone` of the Now, and the events.

Made up: Comet (`c1`) waits on the update its Now shows; Maple (`c2`) had one that was downloaded and went yesterday
without installing, and one long before that installed. Other cars were offered none. The times are of whole UTC days,
so that an id stays the same all day.
"""

from __future__ import annotations

from . import sources as S
from .util import DAY, HOUR, MIN, iso_utc

TOLD = 7 * DAY


def _step(kind, first, last, pct):
    return {"kind": kind, "first_ms": first, "last_ms": last, "pct": pct}


def _offer(version, installed, state, steps, last, ended=None, service=False):
    first = steps[0]["first_ms"]
    api = [S.ref("tesla_api")]
    a, b = ended or (None, None)
    pcts = [s["pct"] for s in steps if s["pct"] is not None]
    return {"id": str(first), "version": version, "installed_version": installed, "state": state, "first_ms": first,
            "first_known": True, "last_waiting_ms": last, "download_pct": max(pcts) if pcts else None, "steps": steps,
            "ended_from_ms": a, "ended_to_ms": b, "replaced_by": None, "installed_later_ms": None,
            "service_mode": service, "sources": api, "ended_sources": api if ended else []}


def offers(car_id, now):
    """The car's offers, newest first."""
    day = now // DAY * DAY - DAY
    if car_id == "c1":
        t = day + 16 * HOUR
        return [_offer("2026.38.4", "2026.32.6", "waiting",
                       [_step("offered", t, t + 20 * MIN, 0), _step("downloading", t + 25 * MIN, now, 64)], now)]
    if car_id != "c2":
        return []
    t, done = day + 15 * HOUR + 10 * MIN, day + 17 * HOUR + 2 * MIN
    a, b = day + 19 * HOUR + 40 * MIN, day + 20 * HOUR + 5 * MIN
    old = day - 40 * DAY + 14 * HOUR
    return [
        _offer("2026.44.5", "2026.38.4", "gone",
               [_step("offered", t, t + 30 * MIN, 0), _step("downloading", t + 35 * MIN, done - 5 * MIN, 95),
                _step("downloaded", done, a, 100)], a, (a, b)),
        _offer("2026.38.4", "2026.32.6", "installed",
               [_step("offered", old, old + HOUR, 0), _step("downloaded", old + 2 * HOUR, old + 9 * HOUR, 100),
                _step("installing", old + 10 * HOUR, old + 10 * HOUR, 100)], old + 10 * HOUR,
               (old + 10 * HOUR, old + 11 * HOUR)),
    ]


def recent_gone(car_id, now):
    """`off_can.update_gone`: the last one, when it went in the last 7 days."""
    o = next(iter(offers(car_id, now)), None)
    if o is None or o["state"] != "gone" or now - o["ended_to_ms"] > TOLD:
        return None
    return {"version": o["version"], "from_ms": o["ended_from_ms"], "to_ms": o["ended_to_ms"],
            "service_mode": o["service_mode"], "sources": o["ended_sources"]}


class Piece:
    """An `update_offered` or `update_gone` row among the pieces of the timeline (it pages with them)."""

    def __init__(self, kind, start, end, offer):
        self.kind, self.start, self.end, self.offer = kind, start, end, offer

    def row(self):
        return {"id": f"{self.kind}:{self.start}", "kind": self.kind, "start_ms": self.start, "end_ms": self.end,
                "start": None, "end": None, "odometer_km": None, "distance_km": None,
                "duration_ms": self.end - self.start, "soc_end_pct": None, "soc_delta_pct": None, "range_end_km": None,
                "range_delta_km": None, "energy_delta_kwh": None, "energy_basis": None, "outside_avg_c": None,
                "cost": None, "ref": {"update_offer": self.offer["id"]}, "parked_ms": None, "awake_reasons": [],
                "gap_reason": None, "value_sources": {}, "flags": None, "version": self.offer["version"],
                "version_source": None, **S.fields("can", ["tesla_api"])}


def pieces(car_id, now):
    out = []
    for o in offers(car_id, now):
        out.append(Piece("update_offered", o["first_ms"], o["first_ms"], o))
        if o["state"] == "gone":
            out.append(Piece("update_gone", o["ended_from_ms"], o["ended_to_ms"], o))
    return out


def events(car_id, now):
    """(at, type, id, payload) as MQTT sends them."""
    def iso(ms):
        return iso_utc(ms).replace("Z", "+00:00")

    out = []
    for o in offers(car_id, now):
        base = {"car": int(car_id[1:]), "version": o["version"], "installed_version": o["installed_version"]}
        out.append((o["first_ms"], "update_offered", o["id"],
                    dict(base, event_type="update_offered", at=iso(o["first_ms"]))))
        if o["state"] == "gone":
            sure = o["ended_to_ms"] + 6 * MIN
            out.append((sure, "update_gone", o["id"],
                        dict(base, event_type="update_gone", at=iso(sure), last_waiting=iso(o["ended_from_ms"]),
                             first_gone=iso(o["ended_to_ms"]), service_mode=o["service_mode"])))
    return out
