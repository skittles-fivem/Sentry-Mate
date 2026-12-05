"""Time series from a car's history, generated on demand and bucketed.

Each piece is sampled at its own rate (1 Hz while driving or charging, every 30 s while parked
and awake, nothing while asleep), never finer than a quarter bucket, plus its first and last
moment and its peak moments, so minima and maxima survive any bucket size. Buckets with no
sample hold null; a parallel `state` column says why (asleep or unknown).
"""

from __future__ import annotations

import bisect
import math

from . import gapfill as G
from . import sources as S
from .dataset.segments import SERIES_FIELDS, pack_reading
from .util import percentile

NICE = [1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000,
        3_600_000, 7_200_000, 10_800_000, 21_600_000, 43_200_000, 86_400_000, 172_800_000, 604_800_000]
AGGS = ("last", "min", "max", "mean", "p15", "p85")
LAST_BY_DEFAULT = {"lat", "lon", "accuracy_m", "odometer_km", "heading_deg", "climate"}
STATE_OF = {"driving": "driving", "charging": "charging", "online": "parked", "online_vehicle_bus_only": "parked",
            "updating": "parked", "asleep": "asleep", "unknown": "unknown"}
STATE_RANK = ("driving", "charging", "parked", "asleep", "unknown")
PEAK_FIELDS = {"power_kw", "speed_kph"}  # the fields a piece's peak moments are peaks of
PACK_FIELDS = {"pack_v", "pack_a"}  # the BMS's own readings on CAN: only a piece SMO logged has them


def nice_bucket(span_ms, max_points):
    need = span_ms / max(1, max_points)
    for b in NICE:
        if b >= need:
            return b
    return int(math.ceil(need / 86_400_000)) * 86_400_000


def pieces(h, a, b, now, source):
    out = []
    for s in h.segs_between(a, b, now):
        if not S.keeps(source, s.source, getattr(s, "inputs", None), S.site_of(s)):
            continue
        # where both imports cover the same time, the chosen site's drives and charges only
        if s.kind in ("drive", "charge") and not h.site_shown(s, source):
            continue
        out.append(s)
    w = S.canon(source or "all")
    for s in h.shadow:
        if not (s.end > a and s.start < min(b, now)):
            continue
        if S.site_of(s) == "teslafi":
            # TeslaFi's copies of TeslaMate's rows: where TeslaFi is the import shown, or asked for alone
            if S.keeps(source, s.source, None, "teslafi") and h.site_shown(s, source):
                out.append(s)
        elif w in ("import", "import:teslamate"):
            out.append(s)
    return out


def build(h, fields, a, b, max_points, aggs, now, source="all", value_fn=None, explicit_aggs=True, bucket=None,
          align=None, edges=None, sample_ms=None, fill=False, order=None):
    """Columns { t_ms, values, bucket_ms, coverage_pct, state } for [a, b).

    `bucket` fixes the bucket size (else the smallest nice one for max_points); `align` is a moment
    buckets start from (for example a local midnight), else buckets are aligned to UTC. `edges` gives
    the buckets outright (sorted starts plus the last end, for example local midnights, whose days are
    23 or 25 hours long when the clocks change); `bucket` is then only the size the answer names.
    `sample_ms` caps the sampling step inside long buckets (else a quarter bucket), for answers whose
    minima and maxima must hold every reading a finer series shows. `fill`: a live piece's value that is null
    comes from its import's copy of the same time (mockapi/gapfill.py), and `value_sources` names it. `order`: the
    car's input order (`source_order`, else the default), which `sources` and `value_sources` follow."""
    b = min(b, now)
    if b <= a or (edges is not None and len(edges) < 2):
        return {"t_ms": [], "values": {f: [] for f in fields}, "bucket_ms": bucket or 1000, "coverage_pct": [],
                "state": [], "sources": [], "source_label": S.label_of([]), "value_sources": {f: [] for f in fields}}
    if edges is not None:
        edges = list(edges)
        a0, n = edges[0], len(edges) - 1
        bucket = bucket or max(1, (edges[-1] - edges[0]) // n)

        def idx(t):
            return bisect.bisect_right(edges, t) - 1

        def end_of(i):
            return edges[i + 1]
    else:
        fixed = bucket is not None
        bucket = bucket or nice_bucket(b - a, max_points)
        while True:
            a0 = a - a % bucket if align is None else align + ((a - align) // bucket) * bucket
            n = int(math.ceil((b - a0) / bucket))
            if fixed or n <= max(1, max_points):
                break
            # aligned buckets can start before `a` and need one more than max_points: take the next size
            bucket = next((x for x in NICE if x > bucket), None) or (bucket // 86_400_000 + 1) * 86_400_000

        def idx(t):
            return (t - a0) // bucket

        def end_of(i):
            return a0 + (i + 1) * bucket
    # sampling step inside long buckets: a quarter of the shortest bucket
    quarter = (min(edges[i + 1] - edges[i] for i in range(n)) if edges is not None else bucket) // 4
    if sample_ms:
        quarter = min(quarter, sample_ms)
    peaks = bool(PEAK_FIELDS & set(fields))
    want_pack = bool(PACK_FIELDS & set(fields))
    samples = [[] for _ in range(n)]  # (t, values)
    gave = []  # the origins that gave a point, in the order first seen
    by_field = {f: [] for f in fields}  # per field, the origins that gave it a value
    state_ms = [dict() for _ in range(n)]
    for s in pieces(h, a0, b, now, source):
        lo, hi = max(s.start, a0), min(s.end, b, getattr(s, "data_end", s.end) if s.kind != "parked" else s.end)
        if hi <= lo:
            continue
        pack = want_pack and s.source == "can" and "smo" in (getattr(s, "inputs", None) or [])
        # state time per bucket
        for kind, x, y in s.activity():
            x, y = max(x, lo), min(y, hi)
            if y <= x:
                continue
            st = STATE_OF[kind]
            i = idx(x)
            while x < y and 0 <= i < n:
                e = min(y, end_of(i))
                state_ms[i][st] = state_ms[i].get(st, 0) + (e - x)
                x = e
                i += 1
        # sample times
        times = set()
        t = lo
        while t < hi:
            native = s.native_step_ms(t)
            if native is None:  # asleep: jump to the end of this sleep
                if s.kind == "parked":
                    _, sub = s.sub_at(t)
                    t = max(t + 1000, sub[1])
                    continue
                break
            step = max(native, quarter) if quarter * 4 > native else native
            times.add(t - t % 1000)
            t = (t // step + 1) * step
        times.add(lo - lo % 1000 + (1000 if lo % 1000 else 0))
        times.add(hi - 1000 - (hi - 1000) % 1000)
        if peaks:  # speed and power peaks; other fields gain nothing from them
            for p in s.peak_times():
                if p is not None and lo <= p < hi:
                    times.add(p)
        own = S.of_seg(s)["sources"]
        tw = G.twin(h, s) if fill and value_fn is None else None
        imp = [S.ref("import", S.site_of(tw))] if tw is not None else []
        for t in sorted(times):
            if t < lo or t >= hi:
                continue
            v = value_fn(s, t) if value_fn else s.values(t)
            if v is None:
                continue
            if pack and v.get("pack_v") is None:
                pv, pa = pack_reading(v.get("soc_pct"), v.get("power_kw"))
                if pv is not None:
                    v = {**v, "pack_v": pv, "pack_a": pa}
            filled = []
            if tw is not None and any(v.get(f) is None for f in fields):
                o = tw.values(t) or {}
                v = dict(v)
                for f in fields:
                    if v.get(f) is None and o.get(f) is not None:
                        v[f] = o[f]
                        filled.append(f)
            i = idx(t)
            if 0 <= i < n:
                samples[i].append((t, v))
                for f in fields:
                    if v.get(f) is not None:
                        # the pack's readings are the BMS's on CAN: SMO's alone, whatever else saw the piece
                        for x in (imp if f in filled else [y for y in own if y["kind"] == "smo"] if f in PACK_FIELDS else own):
                            if x not in by_field[f]:
                                by_field[f].append(x)
                for x in own + (imp if filled else []):
                    if x not in gave:
                        gave.append(x)
    t_ms = edges[:-1] if edges is not None else [a0 + i * bucket for i in range(n)]
    want = list(aggs) if aggs else []
    default = not explicit_aggs
    values = {}
    for f in fields:
        first_agg = want[0] if want else ("last" if f in LAST_BY_DEFAULT else "mean")
        cols = {first_agg: []}
        extra = list(dict.fromkeys(want[1:] if want else ([] if bucket <= 1000 or f in LAST_BY_DEFAULT else ["min", "max"])))
        for ag in extra:
            cols[ag] = []
        for i in range(n):
            xs = [(t, v.get(f)) for t, v in samples[i] if v.get(f) is not None]
            for ag in cols:
                cols[ag].append(_agg(ag, xs))
        values[f] = cols[first_agg]
        if want and len(want) > 1:
            for ag in want:
                values[f"{f}.{ag}"] = cols[ag]
        elif not want:
            for ag in extra:
                values[f"{f}.{ag}"] = cols[ag]
    coverage = []
    states = []
    for i in range(n):
        span = min(end_of(i), b) - t_ms[i]
        known = sum(v for k, v in state_ms[i].items() if k != "unknown")
        coverage.append(round(100 * known / span, 1) if span > 0 else 0.0)
        if state_ms[i]:
            best = max(state_ms[i].items(), key=lambda kv: (kv[1], -STATE_RANK.index(kv[0])))
            states.append(best[0])
        else:
            states.append("unknown")
    _ = default
    key = S.rank(order or S.DEFAULT_ORDER)
    gave.sort(key=key)
    for f in by_field:
        by_field[f].sort(key=key)
    return {"t_ms": t_ms, "values": values, "bucket_ms": bucket, "coverage_pct": coverage, "state": states,
            "sources": gave, "source_label": S.label_of(gave), "value_sources": by_field}


def _agg(ag, xs):
    if not xs:
        return None
    if ag == "last":
        v = xs[-1][1]
        return round(v, 4) if isinstance(v, float) else v
    # a word in a number field (a set point of LO or HI) counts only when the bucket holds nothing else
    vs = [v for _, v in xs if not isinstance(v, str)]
    if not vs:
        return xs[-1][1]
    if ag == "min":
        v = min(vs)
    elif ag == "max":
        v = max(vs)
    elif ag == "mean":
        v = sum(vs) / len(vs)
    elif ag == "p15":
        v = percentile(vs, 0.15)
    else:
        v = percentile(vs, 0.85)
    return round(v, 4) if isinstance(v, float) else v


__all__ = ["build", "nice_bucket", "AGGS", "SERIES_FIELDS"]
