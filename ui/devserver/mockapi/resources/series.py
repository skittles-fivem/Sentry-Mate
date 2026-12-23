"""Time series and decoded signals (docs/ui-api.md, "Time series")."""

from __future__ import annotations

import bisect
import hashlib

from .. import series as S
from .. import gapfill as G
from .. import sources as SRC
from ..conventions import page
from ..dataset.segments import SERIES_FIELDS
from ..errors import bad_input, not_found
from ..live import last_sample, now_object
from ..rows import in_progress
from ..util import HOUR

SIGNALS_MAX = 5000  # the most rows of a page of /signals/latest: the pages read the list in one

# Decoded signals: our series name, message id, bus, unit, what it is, and the series field it feeds.
SIGNALS = [
    ("vehicle_speed", "0x257", "chassis", "km/h", "Speed the car shows", "speed_kph"),
    ("pack_power", "0x132", "vehicle", "kW", "Pack power, positive out of the pack", "power_kw"),
    ("soc_display", "0x33A", "vehicle", "%", "Battery % on the screen", "soc_pct"),
    ("soc_usable", "0x33A", "vehicle", "%", "Usable battery % (cold-locked part removed)", "usable_soc_pct"),
    ("soc_bms", "0x292", "vehicle", "%", "Battery % from the battery controller", "soc_bms_pct"),
    ("range_rated", "0x33A", "vehicle", "km", "Rated range", "range_km"),
    ("range_ideal", "0x33A", "vehicle", "km", "Ideal range", "ideal_range_km"),
    ("energy_remaining", "0x352", "vehicle", "kWh", "Energy left in the pack", "energy_remaining_kwh"),
    ("odometer", "0x3B6", "vehicle", "km", "Odometer", "odometer_km"),
    ("temp_outside", "0x321", "vehicle", "°C", "Outside temperature", "outside_c"),
    ("temp_cabin", "0x243", "vehicle", "°C", "Cabin temperature", "cabin_c"),
    ("temp_battery", "0x312", "vehicle", "°C", "Battery temperature (lowest module)", "battery_c"),
    ("hvac_setpoint_left", "0x2F3", "vehicle", "°C", "Climate set point, driver side", "setpoint_left_c"),
    ("hvac_setpoint_right", "0x2F3", "vehicle", "°C", "Climate set point, passenger side", "setpoint_right_c"),
    ("gps_latitude", "0x04F", "chassis", "°", "Latitude", "lat"),
    ("gps_longitude", "0x04F", "chassis", "°", "Longitude", "lon"),
    ("gps_accuracy", "0x04F", "chassis", "m", "GPS accuracy", "accuracy_m"),
    ("gps_elevation", "0x3D8", "chassis", "m", "Elevation", "elevation_m"),
    ("gps_heading", "0x3D9", "chassis", "°", "Heading", "heading_deg"),
    ("tpms_front_left", "0x219", "vehicle", "kPa", "Tyre pressure, front left", "tyre_fl_kpa"),
    ("tpms_front_right", "0x219", "vehicle", "kPa", "Tyre pressure, front right", "tyre_fr_kpa"),
    ("tpms_rear_left", "0x219", "vehicle", "kPa", "Tyre pressure, rear left", "tyre_rl_kpa"),
    ("tpms_rear_right", "0x219", "vehicle", "kPa", "Tyre pressure, rear right", "tyre_rr_kpa"),
    ("lv_battery_voltage", "0x261", "vehicle", "V", "Low-voltage battery", "lv_v"),
]
# Signals with named values: series, message id, bus, unit, what it is, the DBC's whole value table.
ENUM_SIGNALS = [
    ("gear", "0x118", "vehicle", None, "Gear", {0: "P", 1: "R", 2: "N", 3: "D"}),
    ("sentry_mode", "0x284", "vehicle", None, "Sentry mode", {0: "Off", 1: "On"}),
    ("charge_status", "0x212", "vehicle", None, "Charging status",
     {0: "Disconnected", 1: "No power", 2: "About to charge", 3: "Charging", 4: "Complete", 5: "Stopped"}),
    ("bms_state", "0x2A4", "vehicle", None, "Battery controller state",
     {0: "STANDBY", 1: "DRIVE", 2: "SUPPORT", 3: "CHARGE", 4: "FEIM", 5: "CLEAR_FAULT", 6: "FAULT", 7: "WELD",
      8: "TEST", 9: "SNA", 10: "DIAG"}),
]
ENUM_BY_SERIES = {e[0]: e for e in ENUM_SIGNALS}
BY_SERIES = {s[0]: s for s in SIGNALS}
NAMED = {e[0] for e in ENUM_SIGNALS}


def _fields(req):
    fields = req.list_param("fields", SERIES_FIELDS) or ["soc_pct", "range_km"]
    return list(dict.fromkeys(fields))


def _drive_span(req):
    """drive=: from the drive's start to a second past its end (past now while it is going)."""
    if req.q("from_ms") or req.q("to_ms"):
        raise bad_input({"drive": "Not together with from_ms or to_ms."})
    h = req.history()
    d = h.by_id.get(req.q("drive")) if h else None
    if d is None or d.kind != "drive" or d.start > req.now:
        raise not_found("no_such_drive", "There is no such drive for this car.")
    return d.start, (req.now if in_progress(d, req.now) else d.data_end) + 1000


def get_series(req):
    fields = _fields(req)
    a, b = _drive_span(req) if req.q("drive") else req.period(24 * HOUR)
    max_points = req.int_param("max_points", 1000, 2, 20000)
    aggs = req.list_param("agg", S.AGGS, 6)
    source = SRC.canon(req.enum("source", SRC.FILTER_WORDS, "all"))
    h = req.history()
    out = {"car": req.car, "time_zone": req.tz(), "fields": fields}
    if h is None:
        out.update({"t_ms": [], "values": {f: [] for f in fields}, "bucket_ms": 1000, "coverage_pct": [], "state": [],
                    "value_sources": {f: [] for f in fields}})
        return out
    # with source=all, the import shown fills what live history lacks (mockapi/gapfill.py)
    fill = source == "all" and G.on(req.store, req.car)
    out.update(S.build(h, fields, a, b, max_points, aggs, req.now, source, explicit_aggs=aggs is not None, fill=fill,
                       order=SRC.order_of(req.store, req.car)))
    return out


def _enum_value(name, n, cur):
    if name == "gear":
        return 3 if n.get("driving") else 0
    if name == "sentry_mode":
        f = (n.get("flags") or {}).get("sentry")
        return None if f is None else int(bool(f["value"]))
    st = ((n.get("charge") or {}).get("status") or {}).get("value")
    if name == "bms_state":
        return 1 if n.get("driving") else 3 if st == "charging" else 0
    return {"disconnected": 0, "no_power": 1, "about_to_charge": 2, "charging": 3, "complete": 4,
            "stopped": 5}.get(st)


def signals_latest(req):
    search = (req.q("search") or "").strip().lower()
    h = req.history()
    rows = []
    if h is not None:
        n = now_object(req.app, req.car, req.now)
        seg, ts, vals = last_sample(h, n["at_ms"] or req.now)
        vals = vals or {}
        for name, mid, bus, unit, comment, field in SIGNALS:
            v = vals.get(field)
            if field == "odometer_km" and v is None and n.get("odometer_km"):
                v = n["odometer_km"]["value"]
            rows.append({"series": name, "message_id": mid, "bus": bus, "value": v, "unit": unit, "value_name": None,
                         "comment": comment, "at_ms": ts if v is not None else None, "has_series": True,
                         "available": True,
                         "kind": "number"})
        for name, mid, bus, unit, comment, names in ENUM_SIGNALS:
            v = _enum_value(name, n, seg)
            rows.append({"series": name, "message_id": mid, "bus": bus, "value": v, "unit": unit,
                         "value_name": names.get(v) if v is not None else None, "comment": comment,
                         "at_ms": ts if v is not None else None, "has_series": True, "available": True,
                         "kind": "named"})
        if search:
            rows = [x for x in rows if search in x["series"] or search in x["comment"].lower()
                    or search in x["message_id"].lower()]
    items, nxt = page(req, rows, key=lambda x: (x["series"],), limit=None if req.csv else req.limit(SIGNALS_MAX))
    return {"car": req.car, "time_zone": req.tz(), "items": items, "next": nxt}


def h01(*parts):
    """A repeatable number in [0, 1) from the parts."""
    d = hashlib.blake2b(repr(parts).encode(), digest_size=4).digest()
    return int.from_bytes(d, "big") / 2 ** 32


def _named_runs(h, name, a, b, now):
    """The named signal over [a, b) as (start, end, raw) spans of what the car was doing, raw None where no frame
    was seen (asleep, unknown). Made up from the car's own activity, so it is the same every time."""
    out = []
    prev = None  # the kind of the piece before
    for s in S.pieces(h, a - 3_600_000, b, now, "can"):
        for st, x, y in s.activity():
            x, y = max(x, a), min(y, b, now)
            if y <= x:
                continue
            if st in ("asleep", "unknown"):
                out.append((x, y, None))
            elif name == "gear":
                out.append((x, y, 3 if st == "driving" else 0))
            elif name == "sentry_mode":
                out.append((x, y, 1 if st != "driving" and int(h01(s.start, 3) * 3) == 0 else 0))
            elif st == "charging":  # a minute of getting ready, then charging
                cut = min(y, max(x, s.start + 60_000))
                out.append((x, cut, 2))
                if y > cut:
                    out.append((cut, y, 3))
            elif getattr(s, "ht", None) is not None:  # a battery health test: the heaters drain a car that says "complete"
                out.append((x, y, s.ht_codes[0] if name == "bms_state" else 4))
            elif name == "bms_state":
                out.append((x, y, 1 if st == "driving" else 0))
            else:  # charge_status
                out.append((x, y, 4 if st != "driving" and prev == "charge" else 0))
        prev = s.kind
    # a battery health test whose CAN Bridge lost its power: no frame of the battery controller from there on
    for t in getattr(h.car, "health_tests", []) if name in ("bms_state", "charge_status") else []:
        if t.silent_from is None:
            continue
        s0, e0 = t.silent_from, t.end if t.end is not None else b
        cut = []
        for x, y, v in out:
            if y <= s0 or x >= e0:
                cut.append((x, y, v))
                continue
            if x < s0:
                cut.append((x, s0, v))
            cut.append((max(x, s0), min(y, e0), None))
            if y > e0:
                cut.append((e0, y, v))
        out = cut
    out.sort(key=lambda r: r[0])
    return out


def _changes(runs, gap_ms=120_000):
    """Where the value changes, oldest first, as (t, raw); raw None marks no data from here."""
    out = []
    last = "start"
    end = None
    for x, y, v in runs:
        if end is not None and x - end > gap_ms and last is not None:
            out.append((end, None))
            last = None
        if v != last:
            out.append((x, v))
            last = v
        end = y
    if end is not None and last is not None:
        out.append((end, None))
    return out


def _thin(changes, a0, bucket):
    """At most one change per bucket (the last in it); also whether some were left out."""
    kept, dropped = [], False
    for c in changes:
        if kept and (kept[-1]["t_ms"] - a0) // bucket == (c["t_ms"] - a0) // bucket:
            kept[-1] = c
            dropped = True
        else:
            kept.append(c)
    return kept, dropped


def get_signals(req):
    names = req.list_param("series", [s[0] for s in SIGNALS] + [e[0] for e in ENUM_SIGNALS])
    if not names:
        raise bad_input({"series": "Name at least one series (see /signals/latest)."})
    a, b = req.period(HOUR)
    max_points = req.int_param("max_points", 2000, 2, 20000)
    h = req.history()
    numbers = [n for n in names if n not in NAMED]
    out = {"car": req.car, "time_zone": req.tz(), "series": names,
           "units": {n: (BY_SERIES[n][3] if n not in NAMED else None) for n in names},
           "kinds": {n: ("named" if n in NAMED else "number") for n in names}}
    if h is None:
        out.update({"t_ms": [], "values": {n: [] for n in names}, "bucket_ms": 1000, "coverage_pct": [], "state": [],
                    "min": {n: [] for n in numbers}, "max": {n: [] for n in numbers}, "changes": {}, "thinned": {},
                    "value_names": {}})
        return out
    fields = [BY_SERIES[n][5] for n in numbers] or ["soc_pct"]
    cols = S.build(h, fields, a, b, max_points, ["mean", "min", "max"], req.now, "can")
    t_ms, bucket = cols["t_ms"], cols["bucket_ms"]
    vals, lo, hi, changes, thinned, vnames = {}, {}, {}, {}, {}, {}
    for n in names:
        if n not in NAMED:
            f = BY_SERIES[n][5]
            vals[n], lo[n], hi[n] = cols["values"][f], cols["values"][f + ".min"], cols["values"][f + ".max"]
            continue
        table = ENUM_BY_SERIES[n][5]
        ch = [{"t_ms": t, "value": v, "name": table.get(v) if v is not None else None}
              for t, v in _changes(_named_runs(h, n, a, b, req.now))]
        ch, thinned[n] = _thin(ch, t_ms[0], bucket) if t_ms else (ch, False)
        changes[n] = ch
        vnames[n] = {str(k): v for k, v in table.items()}
        starts = [c["t_ms"] for c in ch]
        col = []
        for t in t_ms:  # the raw value of the last frame in the bucket
            i = bisect.bisect_right(starts, t + bucket - 1) - 1
            col.append(ch[i]["value"] if i >= 0 else None)
        vals[n] = col
    out.update({"t_ms": t_ms, "values": vals, "bucket_ms": bucket, "coverage_pct": cols["coverage_pct"],
                "state": cols["state"], "min": lo, "max": hi, "changes": changes, "thinned": thinned,
                "value_names": vnames})
    return out


def register(router):
    router.add("/api/v1/cars/{car}/series", GET=get_series)
    router.add("/api/v1/cars/{car}/signals/latest", GET=signals_latest)
    router.add("/api/v1/cars/{car}/signals", GET=get_signals)
