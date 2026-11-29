"""Tesla's Service-mode battery health test, made up for the dev server (`--health-test`).

The car, plugged in to AC and charge-complete, drains its pack with the heaters (about 6 kW while parked), charges on AC
to 100 %, then shows a health % in Service mode. A test is laid over a car's history as real pieces: a parked spell
for the discharge, a real AC charge, and a parked spell for the hold after it, so the car's own lists, series and
timeline carry it. The spells carry the test (`.ht`), so the timeline leaves them out of its parked rows (the time
inside a test belongs to the test), and answer the signals the test is found by (full pack energy, BMS state, PTC
power). All figures are invented.

`--health-test ongoing` (the default of the server's command line): c2 has a test that ran through, and c1 one going
on, in its discharge, with the CAN Bridge unpowered for the last hours (the car cut accessory power at a low charge:
only the Tesla API still reports). `done`: the finished test only. `none`: neither.
"""

from __future__ import annotations

import copy

from ..util import HOUR, MIN, h01
from .segments import Charge, Parked

# the BMS state words (DBC codes) and the HV contactor state words of the signals the test is found by
BMS_DISCHARGE, BMS_CHARGE, BMS_HOLD = 2, 3, 2     # SUPPORT, CHARGE, SUPPORT
HV_DISCHARGE, HV_CHARGE, HV_HOLD = 6, 4, 6        # up, up for charge, up
CHARGE_STATUS_COMPLETE = 4                          # the car says "complete" while the heaters drain it


class HTest:
    """One test: its times, its figures and what the pack does at any moment."""

    def __init__(self, car, start, soc_start, floor, load_kw, hold_ms, silent_from, ongoing_mode, odo):
        self.car_id = car.id
        self.car = car
        self.id = str(int(start))
        self.start = int(start)
        self.soc_start = float(soc_start)
        self.floor = float(floor)
        self.load_kw = float(load_kw)
        usable = car.usable_kwh(start)
        self.discharge_kwh = (self.soc_start - self.floor) / 100 * usable
        self.discharge_end = self.start + int(self.discharge_kwh / self.load_kw * HOUR)
        self.charge_start = self.discharge_end + 7 * MIN  # the plug-in's charge ramp: the pack rests, then charges
        self.hold_ms = hold_ms
        self.silent_from = silent_from  # the CAN Bridge's last second, or None
        self.mode = ongoing_mode
        self.odo = None if odo is None else round(odo, 1)
        self.nfp_before = round(car.full_pack_kwh(start), 2)
        self.nfp_after = round(self.nfp_before * (0.991 if car.chemistry == "lfp" else 0.984), 2)
        self.charge = None       # the real charge of the test (segments.Charge)
        self.charge_id = None
        self.end = None          # the last second of the test (hold included), set when the charge is made

    # --- laying it over the history
    def set_charge(self, charge):
        self.charge = charge
        self.charge_id = charge.id
        self.charge_start = charge.start
        self.charged_kwh = charge.pack_kw * (charge.end - charge.start) / HOUR
        self.charge_end = charge.end
        self.end = charge.end + self.hold_ms

    # --- the pack
    def phase_at(self, t):
        if t < self.discharge_end:
            return "discharge"
        return "charge"

    def soc(self, t):
        if t <= self.start:
            return self.soc_start
        if t < self.discharge_end:
            return self.soc_start - (t - self.start) / (self.discharge_end - self.start) * (self.soc_start - self.floor)
        if self.charge is None or t < self.charge_start:
            return self.floor
        return self.charge.soc_at(t)

    def load(self, t):
        """What the pack gives (kW, positive) in the discharge."""
        if not self.start <= t < self.discharge_end:
            return 0.0
        ramp = min(1.0, (t - self.start) / (4 * MIN))
        wob = 1 + 0.03 * h01("htload", self.id, t // 60_000) - 0.015
        return round(self.load_kw * ramp * wob, 2)

    def ptc(self, t):
        return round(max(0.0, self.load(t) - 0.45), 2)

    def silent(self, t):
        return self.silent_from is not None and t > self.silent_from

    def battery_c(self, t):
        k = min(1.0, max(0.0, (t - self.start) / (2.5 * HOUR)))
        if t >= self.discharge_end:
            return None
        return round(21.0 + 9.5 * k, 1)

    def nfp(self, t):
        return self.nfp_before if self.charge is None or t < self.charge_end + 10 * MIN else self.nfp_after

    # --- the figures of the test as of `now` (what /battery shows)
    def figures(self, now):
        t = now if self.end is None else min(now, self.end)
        done = self.end is not None and now >= self.end
        dis = t >= self.discharge_end
        ch = self.charge is not None and t >= self.charge_start
        dis_to = min(t, self.discharge_end)
        discharged = max(0.0, (dis_to - self.start) / HOUR * self.load_kw)
        charged = 0.0
        if ch:
            charged = self.charge.pack_kw * (min(t, self.charge_end) - self.charge_start) / HOUR
        after = self.nfp_after if (self.charge is not None and t >= self.charge_end + 10 * MIN) else None
        floor_now = self.floor if dis else self.soc(t)
        silent = self.silent_from is not None and now > self.silent_from and not done
        return {
            "id": self.id, "start_ms": self.start,
            "discharge_end_ms": self.discharge_end if dis else None,
            "charge_start_ms": self.charge_start if ch else None,
            "end_ms": self.end if done else None, "last_ms": t,
            "phase": "done" if done else self.phase_at(t), "outcome": "done" if done else "ongoing",
            "abort_reason": None,
            "soc_start_pct": round(self.soc_start, 1), "soc_floor_pct": round(floor_now, 1),
            "soc_end_pct": round(self.soc(t), 1),
            "nfp_before_kwh": self.nfp_before, "nfp_after_kwh": after,
            "nfp_change_kwh": round(after - self.nfp_before, 2) if after is not None else None,
            "discharged_kwh": round(discharged, 2), "charged_kwh": round(charged, 2) if ch else None,
            "peak_load_kw": round(self.load_kw * 1.06, 2), "mean_load_kw": round(self.load_kw, 2),
            "odometer_km": self.odo, "can_silent_since_ms": self.silent_from if silent else None,
            "detected_by": self.mode,
        }


class HTSpell(Parked):
    """A parked spell of a test: the discharge or the hold after the charge. The car is plugged in and awake."""

    def __init__(self, base, start, end, test, phase):
        # a copy of the spell it is cut from, so its place, odometer and cooling are kept
        c = copy.copy(base)
        self.__dict__.update(c.__dict__)
        self.start, self.end = int(start), int(end)
        self.ht, self.ht_phase = test, phase
        self.plugged = "before"
        self.subs = [[self.start, self.end, "awake", ("charging",), 0.0]]
        self.cum_kwh = [0.0, 0.0]
        self.base_start = self.start
        self.ht_codes = ((BMS_DISCHARGE, HV_DISCHARGE) if phase == "discharge" else (BMS_HOLD, HV_HOLD))

    def clip(self, start, end):
        c = copy.copy(self)
        c.start, c.end = int(start), int(end)
        return c

    def soc_at(self, t):
        return self.ht.soc(t)

    def kwh_at(self, t):
        return 0.0 if self.ht_phase != "discharge" else max(0.0, (min(t, self.end) - self.start) / HOUR * self.ht.load_kw)

    def values(self, t):
        if t < self.start or t >= self.end:
            return None
        v = Parked.values(self, t)
        if v is None:
            return None
        ht = self.ht
        if self.ht_phase == "discharge":
            v.update({"power_kw": ht.load(t), "battery_c": ht.battery_c(t), "battery_heat_kw": ht.ptc(t)})
            codes = (BMS_DISCHARGE, HV_DISCHARGE)
            ptc = ht.ptc(t)
        else:
            v.update({"power_kw": 0.4, "battery_c": round(max(22.0, 30.0 - (t - self.start) / HOUR * 2.0), 1)})
            codes, ptc = (BMS_HOLD, HV_HOLD), 0.0
        v.update({"full_pack_kwh": ht.nfp(t), "bms_state": codes[0], "bms_hv_state": codes[1], "ptc_kw": ptc})
        if ht.silent(t):
            # the CAN Bridge has no power: only what the Tesla API reports is left
            for f in ("power_kw", "battery_c", "battery_heat_kw", "soc_bms_pct", "full_pack_kwh", "bms_state",
                      "bms_hv_state", "ptc_kw", "lv_v", "cabin_c"):
                v[f] = None
        return v


class HTCharge(Charge):
    """The AC charge of a test: a real charge, with the signals of the test on its curve."""

    def values(self, t):
        v = Charge.values(self, t)
        if v is None:
            return None
        ht = self.ht
        v.update({"full_pack_kwh": ht.nfp(t), "bms_state": BMS_CHARGE, "bms_hv_state": HV_CHARGE, "ptc_kw": 0.0})
        if ht.silent(t):
            for f in ("power_kw", "battery_c", "battery_heat_kw", "soc_bms_pct", "full_pack_kwh", "bms_state",
                      "bms_hv_state", "ptc_kw", "lv_v", "cabin_c"):
                v[f] = None
        return v


def _lay(sim, before, p, test, rnd):
    """The pieces of a test cut out of the parked spell `p`: what comes before it, its discharge spell, the charge and
    the hold; the rest of `p` follows when the test ends inside it."""
    car = sim.car
    # a seq of its own for the charge (the car's others stay as they are)
    seq = 100_000 + 1000 * len(car.health_tests)
    ch = HTCharge(car, seq, test.charge_start, p.pid, "ac", test.floor, 100.0, None, p.batt_at(test.charge_start), rnd,
                  source="can", ac=car.home_ac, lat=p.lat, lon=p.lon)
    ch.ht = test
    ch.odo = getattr(p, "odo", None)
    test.set_charge(ch)
    ch.plug_start = test.start
    ch.plug_end = ch.end
    out = []
    if test.start > p.start:
        out.append(p.clip(p.start, test.start))
    out.append(HTSpell(p, test.start, test.charge_start, test, "discharge"))
    out.append(ch)
    out.append(HTSpell(p, ch.end, test.end, test, "hold"))
    if test.end < p.end:
        out.append(p.clip(test.end, p.end))
    return out


def apply(sim, segs):
    """Lay the car's test over its pieces (after gaps and updates). Sets `car.health_tests`."""
    car = sim.car
    car.health_tests = []
    mode = getattr(car, "health_test", "none")
    if mode == "none":
        return segs
    rnd = sim.rnd("health_test")
    now = car.now_ms
    if car.id == "c2":
        # the last two quiet parked spells of the weeks before that hold a whole test (the older one first in time)
        limit = now - 2 * HOUR
        for _ in range(2):
            best = None
            for i, s in enumerate(segs):
                if s.kind == "parked" and getattr(s, "ht", None) is None and s.end < limit \
                        and s.start > now - 90 * 24 * HOUR and s.end - s.start >= 30 * HOUR:
                    best = i
            if best is None:
                break
            p = segs[best]
            start = p.start + 40 * MIN
            t = HTest(car, start, round(p.soc_at(start), 1), 6.0, 6.1, 150 * MIN, None, "pattern", getattr(p, "odo", None))
            car.health_tests.insert(0, t)
            segs = segs[:best] + _lay(sim, segs[:best], p, t, rnd) + segs[best + 1:]
            limit = start
        return segs
    if car.id == "c1" and mode == "ongoing":
        start = now - 6 * HOUR
        i = next((j for j, s in enumerate(segs) if s.kind == "parked" and s.start <= start < s.end), None)
        if i is None:
            return segs
        # the car stays plugged in and parked from there on: what the plan had after it (a drive, a charge) is left out
        p = segs[i].clip(segs[i].start, sim.plan_end)
        t = HTest(car, start, round(p.soc_at(start), 1), 6.0, 6.1, 150 * MIN, now - int(2.5 * HOUR), "bms_state",
                  getattr(p, "odo", None))
        car.health_tests.append(t)
        return segs[:i] + _lay(sim, segs[:i], p, t, rnd)
    return segs
