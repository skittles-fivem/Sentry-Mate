"""--not-logged: charges of car c1 no input logged, as the server works them out (docs/ui-api.md, "Estimated charges").

Two of its made-up charges lose their data: the stay each was in keeps its first minutes and then has no log, and an
estimate stands beside it, from the end of the drive before to the start of the drive after. The one at home has the
kind, grid energy and cost of its other charges there; the other one has too few charges like it, so its energy alone.
"""

from __future__ import annotations

import bisect

from .segments import Charge, Gap, Parked
from ..util import DAY, MIN

CAR = "c1"
KEPT_MS = 8 * MIN  # of the stay, before its log stops
LEAST_SOC = 12  # points of the battery an estimate here gained
NOTE = "Estimated from how far the battery rose while the car stood still: no input logged this charge."


class NotLogged(Charge):
    """An estimated charge: the made-up charge `was`, known only by the window it was in."""
    not_logged = True

    def __init__(self, was, start, end, few):
        self.__dict__.update(was.__dict__)
        self.was = was
        self.few = few  # too few charges like it: energy only
        self.start, self.end = int(start), int(end)
        self.plug_start, self.plug_end = self.start, self.end
        self.gaps = []
        self.id = str((1 << 61) | (was.car.n << 32) | (self.start // 1000))

    def figures(self, upto=None):
        f = dict(self.was.figures(), gap_ms=0)
        return dict(f, grid=None) if self.few else f

    def curve(self, t):
        return None

    def activity(self):
        return []

    def awake_spans(self):
        return []


def is_estimate(c):
    return getattr(c, "not_logged", False)


def _stay(segs, i):
    """(first piece, piece after the last) of the stay charge `i` is in: parked time alone around it, between two
    drives with their whole data; else None."""
    a, b = i - 1, i + 1
    while a > 0 and segs[a].kind == "parked":
        a -= 1
    while b < len(segs) and segs[b].kind == "parked":
        b += 1
    if a < 0 or b >= len(segs) or a == i - 1 or any(getattr(s, "ht", None) for s in segs[a:b + 1]):
        return None
    if segs[a].kind != "drive" or segs[b].kind != "drive" or segs[a].cut_ms is not None:
        return None
    return a + 1, b


def apply(car, segs, shadow, now_ms):
    """(the pieces with two charges' data gone, the estimates in their place), oldest first."""
    copied = {getattr(s, k, None) for s in shadow for k in ("tm_copy_of", "tf_copy_of")}
    found = []  # newest first: (index, few)
    for i in range(len(segs) - 1, 0, -1):
        c = segs[i]
        if c.kind != "charge" or c.ckind != "ac" or c.source != "can" or c.cut_ms is not None \
                or c.end > now_ms - 3 * DAY or c.id in copied or c.soc1 - c.soc0 < LEAST_SOC or _stay(segs, i) is None:
            continue
        few = bool(found)
        # (the second: some weeks before the first, so that a month has one of them)
        if few and c.start > segs[found[0][0]].start - 30 * DAY:
            continue
        if few or c.pid == car.home:
            found.append((i, few))
        if len(found) == 2:
            break
    out, estimates = list(segs), []
    for i, few in found:  # (the newest first: the pieces before it keep their place)
        a, b = _stay(segs, i)
        first, was = segs[a], segs[i]
        t0, t1 = first.start, segs[b].start
        kept = Parked(car, t0, t0 + KEPT_MS, first.pid, first.lat, first.lon, first.soc0, first.batt0, {}, None,
                      source=first.source)
        kept.odo = first.odo
        at = (first.lat, first.lon)
        gap = Gap(car, t0 + KEPT_MS, t1, "no_log", before=at, after=at)
        est = NotLogged(was, t0, t1, few)
        gap.estimate = est
        out[a:b] = [kept, gap]
        estimates.append(est)
    return out, estimates[::-1]


def with_estimates(h):
    """A car's charges with its estimated ones, by their start."""
    if not h.not_logged:
        return h.charges
    out = list(h.charges)
    for c in h.not_logged:
        bisect.insort(out, c, key=lambda s: (s.start, s.id))
    return out


__all__ = ["NOTE", "NotLogged", "apply", "is_estimate", "with_estimates"]
