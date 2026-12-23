"""Live values: what the car is doing at a moment, as the "now" object and the car list summary.

Values arrive about 60 to 90 s late (the CAN Bridge uploads a log a minute or so). Each value
carries its own `at_ms`: while the car sleeps, values keep the time they were last seen.
"""

from __future__ import annotations

from . import offcan, placing
from . import healthtests
from . import sources as S
from .util import DAY, HOUR, MIN, h01, r

FLEET_STATE = {"drive": "driving", "charge": "charging", "update": "parked", "gap": "unknown"}


def W(v, at):
    return None if v is None else {"value": v, "at_ms": at}


def delay_s(t):
    return 60 + (t // 1000) % 30


def newest_ms(t):
    """The newest moment of the car's data at t: `delay_s` behind, the end of the last upload. A log comes every 30 s,
    so it stays in the same second for 30 s; its milliseconds move on through that second over the 30 s and never
    go back. (They were t's own, which go round once a second, so the Now's sample time went back every second:
    a Stream Deck waiting for values newer than its last answer's could be answered with older ones.)"""
    return t - delay_s(t) * 1000 - t % 1000 + (t % 30_000) // 30


def last_sample(h, tv):
    """(piece, sample time, values) for the newest moment at or before tv that has data."""
    t = tv
    for _ in range(12):
        s = h.seg_at(t)
        if s is None:
            return None, None, None
        v = s.values(t)
        if v is not None:
            return s, t, v
        if s.kind == "parked":
            _, sub = s.sub_at(t)
            t = max(s.start, sub[0]) - 1000
        elif s.kind == "drive":
            for a, b in s.drops:
                if a <= t < b:
                    t = a - 1000
                    break
            else:
                t = min(t, s.data_end) - 1000
        elif s.kind == "charge":
            for a, b, _k in s.gaps:
                if a <= t < b:
                    t = a - 1000
                    break
            else:
                t = min(t, s.data_end) - 1000
        else:
            t = s.start - 1000
    return None, None, None


# How long after a fingerprint update a live input's new version still names it.
INPUT_NAME_WINDOW_MS = 24 * HOUR


def _in_order(app, car_id, inputs):
    """`inputs` in the car's input order (`source_order`), highest priority first."""
    order = S.order_of(app.store, car_id)
    return sorted(set(inputs), key=lambda i: order.index(i) if i in order else len(order))


def input_versions(h):
    """[(input, version, first_ms)] in time order: each version a live input started reporting (made up, from the
    car spec's `input_versions`; a record stays whatever the input's state is now)."""
    got = getattr(h, "_input_versions", None)
    if got is None:
        from .dataset.segments import update_id
        car = h.car
        got = []
        for inp, ver, seq, after_h in getattr(car, "input_versions", None) or ():
            u = h.by_id.get(update_id(car.n, seq))
            if u is not None:
                got.append((inp, ver, u.end + int(after_h * HOUR)))
        got.sort(key=lambda x: x[2])
        h._input_versions = got
    return got


def input_named(app, h, from_ms, to_ms):
    """(version, input) a live input started reporting from `from_ms` until a day after `to_ms` that is not the one
    it said before `from_ms`, from the inputs in the car's order (`source_order`); else None."""
    seen = input_versions(h)
    until = to_ms + INPUT_NAME_WINDOW_MS
    for inp in _in_order(app, h.car.id, (s[0] for s in seen)):
        mine = [s for s in seen if s[0] == inp]
        before = next((s[1] for s in reversed(mine) if s[2] < from_ms), None)
        hit = next((s for s in mine if from_ms <= s[2] <= until), None)
        if hit is not None and hit[1] != before:
            return hit[1], inp
    return None


def teslamate_local_on(app, car_id):
    """Whether the owner's local TeslaMate is read for this car now: on, not paused, no trouble, the car matched."""
    t = getattr(app.store, "teslamate", None) or {}
    if not t.get("enabled") or t.get("paused") or t.get("mqtt_error") or t.get("mqtt_quiet"):
        return False
    return any(c.get("match") == car_id for c in t.get("cars") or [])


def live_version(app, h, t):
    """(version, read at, input) the car's live input reads now, or None: the newest version that input reported
    by t, while the input is read."""
    seen = [s for s in input_versions(h) if s[2] <= t]
    for inp in _in_order(app, h.car.id, (s[0] for s in seen)):
        mine = [s for s in seen if s[0] == inp]
        if not mine:
            continue
        if inp == "teslafi_api" and offcan.api_input(app, h.car.id) == "teslafi_api":
            return mine[-1][1], offcan.teslafi_read_ms(t), inp
        if inp == "teslamate_local" and teslamate_local_on(app, h.car.id):
            return mine[-1][1], t - 30_000, inp
    return None


def software_at(app, h, t):
    """The car's software at t (crates/engine query/software.rs `current`): the version typed on the newest update;
    else the live input's when it read it after the newest update started (not one it began saying before that
    update while the update names another, or none and the fingerprints found it); else the newest update's (named
    from the other sources by itself); else the car settings' typed version when it is newer than the newest named
    one before it, or none was ever named; else that newest named one (the build changed since)."""
    ups = [u for u in h.updates if u.start <= t]
    newest = ups[-1] if ups else None
    nv, ns = update_version(app, newest) if newest else (None, None)
    end = newest.end if newest else None
    changed = end if newest and not nv else None
    if newest and ns == "owner":
        return {"version": nv, "version_source": "owner", "version_since_ms": end, "changed_since_ms": None}
    live = live_version(app, h, t)
    if live and newest is not None and (nv != live[0] if nv else is_fingerprint(newest)):
        # still the version the input said before the newest update: not what the car runs now
        began = next((s[2] for s in reversed(input_versions(h)) if s[0] == live[2] and s[1] == live[0]), None)
        if began is None or began < newest.start:
            live = None
    if live and (newest is None or live[1] >= newest.start):
        v, _at, inp = live
        if newest and (nv is None or nv == v):
            since = end
        else:
            since = next((s[2] for s in reversed(input_versions(h)) if s[0] == inp and s[1] == v), None)
        return {"version": v, "version_source": inp, "version_since_ms": since, "changed_since_ms": None}
    if nv:
        return {"version": nv, "version_source": ns, "version_since_ms": end, "changed_since_ms": None}
    typed = (app.store.car_settings.get(h.car.id) or {}).get("software_version_typed")
    for u in reversed(ups[:-1]):
        v, vs = update_version(app, u)
        if v:
            if typed and newer(typed, v):
                return {"version": typed, "version_source": "owner", "version_since_ms": end, "changed_since_ms": changed}
            return {"version": v, "version_source": vs, "version_since_ms": u.end, "changed_since_ms": changed}
    ver, src = h.car.first_version if newest is None else (None, None)
    if typed and not ver:
        ver, src = typed, "owner"
    return {"version": ver, "version_source": src, "version_since_ms": end if newest else h.first_ms,
            "changed_since_ms": changed}


def is_fingerprint(u):
    return u.source == "can" and u.detected_by == "fingerprint"


def import_named(h, u):
    """(version, site) an imported update of the same install says (made up, from the car spec's `update_history`:
    (site, version, update seq): TeslaMate's or TeslaFi's update history has that install); else None."""
    for site, ver, seq in getattr(h.car, "update_history", None) or ():
        if seq == u.seq:
            return ver, site
    return None


def agree(a, b):
    """Two versions that say the same: equal (a hotfix, one with more parts, is another version)."""
    return a.strip() == b.strip()


def newer(a, b):
    """Whether version a is newer than b, part by part as numbers."""
    def parts(v):
        return [int(p) if p.isdigit() else 0 for p in v.strip().split(".")]
    return parts(a) > parts(b)


def update_naming(app, u):
    """(version, version_source, version_others) of an update (crates/engine query/software.rs `named_of`): the
    owner's typed one (a name an owner cleared stays cleared); for one found from fingerprints, else an imported
    update of the same install, else the version a live input started reporting around it, else one learned from the
    same build; else the dataset's. `version_others`: what the other sources said that does not agree."""
    st = app.store
    cands = []
    if u.id in st.update_versions:
        own = st.update_versions[u.id]
        if own is None:
            return None, None, []
        cands.append((own, "owner"))
    elif u.version_source == "owner":
        cands.append((u.version, "owner"))
    if is_fingerprint(u):
        h = app.ds.history(u.car.id)
        if h is not None:
            for c in (import_named(h, u), input_named(app, h, u.start, u.end)):
                if c:
                    cands.append(c)
    learned = st.builds.get((u.car.id, u.build_id))
    if learned and learned["from_update"] != u.id:
        cands.append((learned["version"], "build_match"))
    if u.version and u.version_source != "owner":
        cands.append((u.version, u.version_source))
    if not cands:
        return u.version, u.version_source, []
    v, vs = cands[0]
    others = []
    for cv, cs in cands:
        if not agree(cv, v) and all(o["version"] != cv for o in others):
            others.append({"version": cv, "source": cs})
    return v, vs, others


def update_version(app, u):
    """(version, version_source) of an update (`update_naming`)."""
    v, vs, _ = update_naming(app, u)
    return v, vs


def avg_wh_per_km(app, h, t):
    key = (h.car.id, t // DAY)
    cache = app.cache.setdefault("whkm", {})
    if key not in cache:
        e = d = 0.0
        for dr in h.drives:
            if t - 30 * DAY <= dr.start < t and dr.data_end <= t and dr.source == "can":
                f = dr.figures()
                e += f["energy"]
                d += f["dist_km"]
        cache[key] = e / d * 1000 if d > 5 else h.car.base_wh_per_km
    return cache[key]


def now_object(app, car_id, t):
    """The live "now" object for a car at virtual time t: every value names its input (`sources`), and `inputs`
    lists the car's live inputs with each one's newest value."""
    obj = _now_object(app, car_id, t)
    scene = getattr(app.cfg, "now_scene", "data")
    if car_id == "c1" and scene != "data" and obj.get("at_ms") is not None:
        now_scene(obj, scene)

    def mark(x, key=None):
        if isinstance(x, dict):
            if set(x) == {"value", "at_ms"}:
                x["sources"] = [S.value_ref(car_id, key)]
                return
            for k, v in x.items():
                mark(v, k)
        elif isinstance(x, list):
            for v in x:
                mark(v, key)

    for k, v in obj.items():
        mark(v, k)
    at = obj.get("at_ms")
    inputs = []
    if at is not None:
        # (SMO's own: when its newest log arrived, by the server's clock)
        inputs.append({**S.ref("smo"), "last_ms": at, "received_ms": obj.get("received_ms")})
        if car_id in ("c1", "c2"):
            inputs.append({**S.ref("tesla_api"), "last_ms": at - 45_000, "received_ms": at - 40_000})
        elif offcan.api_input(app, car_id) == "teslafi_api":
            last, came = offcan.teslafi_times(app, car_id, t)
            inputs.append({**S.ref("teslafi_api"), "last_ms": last, "received_ms": came})
        if teslamate_local_on(app, car_id):
            inputs.append({**S.ref("teslamate_local"), "last_ms": t - 30_000, "received_ms": t - 29_000})
    # in the car's input order (`source_order`), highest priority first
    inputs.sort(key=S.rank(S.order_of(app.store, car_id)))
    obj["inputs"] = inputs
    # the car's live stream over it while its Overview shows it (`live`: null otherwise), as the server's shown_view
    from .resources import live_links
    live_links.overlay(app, car_id, t, obj)
    obj["lv_cells"] = lv_cells(obj, car_id, t)
    obj["off_can"] = offcan.off_can(app, car_id, t, obj)
    # the Wall Connector this car charges at now (the connector's own reading), else null
    from .resources import wall_connector
    obj["wall_connector"] = wall_connector.live_of_car(app, car_id, t)
    return obj


def _now_object(app, car_id, t):
    h = app.ds.history(car_id)
    meta = app.store.car_meta(car_id)
    if h is None:
        return synthetic_now(app, car_id, t, meta)
    car = h.car
    legacy = car.profile == "tesla-sx-legacy"
    dl = delay_s(t)
    tv = newest_ms(t)
    cur = h.seg_at(tv)
    seg, ts, vals = last_sample(h, tv)
    silent = cur is not None and cur.kind == "gap" and cur.open_end
    received = (cur.start if silent else t - (t // 1000 % 12) * 1000) if cur is not None else None
    if vals is None:
        return {"car": car_id, "time_zone": meta["time_zone"], "state": "unknown", "since_ms": None, "at_ms": None,
                "here_since_ms": None, "last_known": None, "received_ms": received, "smo_received_ms": received, "delay_s": None,
                "stale": True, "buses": [], "driving": False}
    # state and since
    if silent and seg is not None and seg.kind == "parked":
        # nothing since the newest log, which ended parked: the car stays parked (or asleep, if that log closed quiet)
        _, sub = seg.sub_at(ts)
        state, since = ("asleep" if sub[2] == "asleep" else "parked"), max(seg.start, sub[0])
    elif cur is None or cur.kind == "gap":
        state, since = "unknown", cur.start if cur else None
    elif cur.kind == "parked":
        i, sub = cur.sub_at(tv)
        state = "asleep" if sub[2] == "asleep" else "parked"
        since = cur.start if state == "parked" else max(cur.start, sub[0])
        if state == "parked":  # since the last time it fell asleep or arrived
            for j in range(i, -1, -1):
                if cur.subs[j][2] == "asleep":
                    since = cur.subs[j][1]
                    break
            since = max(since, cur.start)
    else:
        state, since = FLEET_STATE[cur.kind], cur.start
    # since when it stands where it is, charging there or not: its newest drive's end
    here = None
    if state in ("parked", "asleep", "charging"):
        here = next((s.end for s in reversed(h.segs) if s.kind == "drive" and s.end <= tv), None)
    awake = state in ("driving", "charging", "parked")
    vbus_only = False
    reasons = []
    if cur is not None and cur.kind == "parked":
        _, sub = cur.sub_at(tv)
        vbus_only = sub[2] == "vbus"
        reasons = list(sub[3])
    elif cur is not None and cur.kind == "charge":
        reasons = ["charging"]
    bus_at = ts if awake else (ts if seg is not None else None)
    buses = [{"bus": "vehicle", "awake": awake, "at_ms": bus_at},
             {"bus": "chassis", "awake": awake and not vbus_only, "at_ms": bus_at}]
    odo = vals.get("odometer_km")
    if odo is None:
        odo = getattr(seg, "odo", None)
    lat, lon = vals.get("lat"), vals.get("lon")
    pl = None
    if lat is not None and seg.kind != "drive":
        pl = placing.eff_place(app, lat, lon, getattr(seg, "pid", None))
    addr = placing.full_address(app, lat, lon, getattr(seg, "pid", None) if seg.kind != "drive" else None) \
        if lat is not None else None
    ty_keys = ("tyre_fl_kpa", "tyre_fr_kpa", "tyre_rl_kpa", "tyre_rr_kpa")
    has_ty = vals.get("tyre_fl_kpa") is not None
    soc = vals["soc_pct"]
    usable = car.usable_kwh(ts)
    avg = avg_wh_per_km(app, h, ts)
    est = usable * soc / 100 * 1000 / avg if avg else None
    driving = seg.kind == "drive" and cur is seg
    speed = vals.get("speed_kph")
    flags_at = ts
    st_reasons = set(reasons)
    climate = "off"
    keep = "off"
    if "preconditioning_cabin" in st_reasons:
        climate = "precondition"
    elif driving or "keep_climate_dog" in st_reasons or "keep_climate_on" in st_reasons:
        climate = "on"
    if "keep_climate_dog" in st_reasons:
        keep = "dog"
    elif "keep_climate_camp" in st_reasons:
        keep = "camp"
    elif "keep_climate_on" in st_reasons:
        keep = "on"
    doors = {k: W(False, flags_at) for k in ("fl", "fr", "rl", "rr")}
    if "user_present" in st_reasons:
        doors["fl"] = W(True, flags_at)
    sentry = "sentry" in st_reasons
    pack_v = pack_a = None
    if seg.source == "can":
        from .dataset.segments import pack_reading
        pack_v, pack_a = pack_reading(soc, vals.get("power_kw"))
    flags = {
        "sentry": None if legacy else W(sentry, flags_at),
        # null unless Sentry is on (as the server); then a guess, made up every 37th minute, and never while a
        # keep-climate mode keeps the screen lit by itself
        "sentry_event_guess": None if legacy or not sentry else W((ts // MIN) % 37 == 0 and keep == "off", flags_at),
        "service_mode": None if legacy else W(seg.kind == "parked" and seg.pid == "p18", flags_at),
        "service_mode_plus": None if legacy else W(False, flags_at),
        "user_present": W(driving or "user_present" in st_reasons, flags_at),
        "keep_climate": None if legacy else W(keep, flags_at),
        "climate": None if legacy else W(climate, flags_at),
        "battery_preconditioning": None if legacy else W(False, flags_at),
        "keep_warm": W("keep_warm" in st_reasons, flags_at),
        "battery_health_test": healthtests.now_flag(app, car_id, t, dl * 1000),
        "accessory_power": None if legacy else W("accessory_power" in st_reasons, flags_at),
        # (the car powered or not, whatever that setting: 0x225 / 0x242, vehicle-bus messages too)
        "power_state": None if legacy else W("drive" if driving else "conditioning" if awake else "off", flags_at),
        # (0x228/0x288, 0x273 and 0x00C/0x353 are vehicle-bus messages: current while that bus is awake)
        "parking_brake": None if legacy else W(not driving, flags_at),
        # Tow mode (0x293) and a trailer's wiring (0x3E2): vehicle-bus messages, no trailer made up
        "tow_mode": None if legacy else W(False, flags_at),
        "trailer": None if legacy else W("not_connected", flags_at),
        # the outside lights (0x3E2) and the turn signals (0x3F5): lit on a drive, none left on
        "lights": None if legacy else W(driving, flags_at),
        "turn_left": None if legacy else W(False, flags_at), "turn_right": None if legacy else W(False, flags_at),
        # as the real server: no CAN message or API value says the range is reduced by the cold, so the page
        # estimates a cold battery from its temperature (only a drive's own flag is kept)
        "reduced_range": None,
        "doors": doors,
        # (a Model Y's power liftgate is its trunk: one value, as the server's)
        "trunk": W(False, flags_at), "frunk": W(False, flags_at),
        "charge_port_open": W(False, flags_at),
        # the screen: on while someone drives or sits in the car (dark while Sentry only watches)
        "display_on": None if legacy else W(driving or "user_present" in st_reasons, flags_at),
    }
    wake = _wake_reasons(reasons, flags) if state in ("parked", "charging") else []
    charge = charge_now(app, h, cur, seg, ts, tv, t, flags)
    drive = None
    if driving:
        f = seg.figures(tv)
        drive = {"drive_id": seg.id, "start_ms": seg.start, "distance_km": r(f["dist_km"], 3),
                 "energy_kwh": r(f["energy"], 3), "provisional": bool(app.cfg.provisional)}
    obj = {
        "car": car_id, "time_zone": meta["time_zone"],
        "state": state, "since_ms": since, "here_since_ms": here, "at_ms": ts, "last_known": None, "received_ms": received,
        "smo_received_ms": received, "delay_s": dl if not silent else None,
        "stale": (t - received) > HOUR if received else True,
        "buses": buses, "driving": driving,
        "gear": None if legacy and seg.source != "can" else W("D" if driving and speed else "P", ts),
        "speed_kph": W(speed if driving else 0.0, ts),
        "power_kw": W(vals.get("power_kw"), ts),
        "soc_pct": W(soc, ts), "soc_bms_pct": W(vals.get("soc_bms_pct"), ts),
        "usable_soc_pct": W(vals.get("usable_soc_pct"), ts),
        "range_km": W(vals.get("range_km"), ts), "ideal_range_km": W(vals.get("ideal_range_km"), ts),
        "est_range_km": W(r(est, 1), ts), "est_basis": "wh_per_km_30d",
        # the car's own estimate from an API input (the Tesla API's, else local TeslaMate's): none in the dev data
        "car_est_range_km": None,
        "energy_remaining_kwh": W(vals.get("energy_remaining_kwh"), ts),
        "odometer_km": W(odo if odo is None else round(odo, 3), ts),
        "outside_c": W(vals.get("outside_c"), ts), "cabin_c": W(vals.get("cabin_c"), ts),
        "battery_c": W(vals.get("battery_c"), ts),
        # the coolant at the battery's inlet: CAN only (0x321), a little under the pack while it is cooled
        "battery_inlet_c": None if seg.source != "can" or vals.get("battery_c") is None
        else W(round(vals["battery_c"] - (1.5 if driving else 0.5), 1), ts),
        # the values Sentry Six Manager's Stream Deck plugin shows too (CAN only): the powertrain's coolant inlet, the
        # drive units' power and stator temperatures, the 12 V system, the set speed and the limit (parked: the last
        # drive's with its own time for 5 minutes, then null, as the server gives them)
        **_can_extras(seg.source == "can", driving, vals, ts, since, legacy=legacy,
                      port_open=bool((flags["charge_port_open"] or {}).get("value")),
                      charging=state == "charging", t=t),
        # the voltage of every brick of the pack, with the coolest and warmest sensor (CAN only: not the legacy S/X)
        "bricks": None if legacy or seg.source != "can" or soc is None
        else drop_stale_bricks(bricks_now(car, soc, vals.get("battery_c"), ts, count=pack_bricks(app, car)), ts),
        "setpoint_left_c": W(vals.get("setpoint_left_c"), ts), "setpoint_right_c": W(vals.get("setpoint_right_c"), ts),
        "lv_v": W(vals.get("lv_v"), ts),
        # the pack's voltage and current (the BMS on the CAN bus; current positive into the pack)
        "pack_v": W(pack_v, ts), "pack_a": W(pack_a, ts),
        "location": {
            "lat": W(lat, ts), "lon": W(lon, ts), "accuracy_m": W(vals.get("accuracy_m"), ts),
            "elevation_m": W(vals.get("elevation_m"), ts), "heading_deg": W(vals.get("heading_deg"), ts),
            "place": {"id": pl["id"], "name": pl["name"]} if pl else None,
            "address": addr,
        },
        "tyres_kpa": [W(vals.get(k), ts - 20_000) for k in ty_keys] if has_ty else None,
        # the tyres' temperatures (0x219, CAN only), in the order of `tyres_kpa`: the wheels' while the slots are mapped
        "tyres_c": tyre_temps_now(has_ty and seg.source == "can", car.id not in PLACARD_CARS, driving, vals.get("outside_c"), ts - 20_000),
        # the tyre sensors' own batteries (0x219, CAN only), always by wheel: each wheel's last reading, from the last drive
        "tyres_battery_v": ([W(v, ts - 20_000 if driving else ts - 5 * 3_600_000) for v in (2.98, 2.96, 3.01, 2.93)]
                            if has_ty and seg.source == "can" else [None] * 4),
        **tyres_now(car, meta, legacy, has_ty, [vals.get(k) for k in ty_keys], ts - 20_000, h.first_ms),
        "flags": flags,
        "charge": charge,
        "drive": drive,
        "awake_reasons": wake,
        "software": software_at(app, h, ts),
    }
    return obj


# the server's CAN-only readings (`model::CAN_READINGS`): null once more than this older than the car's newest CAN data
# (the car stopped sending them; an SNA the car sends clears one at once), as Sentry Six Manager shows them
CAN_READINGS = ("battery_inlet_c", "powertrain_inlet_c", "rear_motor_kw", "front_motor_kw", "rear_motor_c",
                "front_motor_c", "rear_magnet_c", "front_magnet_c", "rear_inverter_c", "front_inverter_c",
                "charge_pin1_c", "charge_pin2_c", "charge_pin3_c", "setpoint_left_c", "setpoint_right_c",
                "lv_dcdc_a", "lv_dcdc_v", "lv_battery_a", "set_speed_kph", "speed_limit_kph")
CAN_READING_STALE_MS = 5 * 60_000


def drop_stale_can(obj, newest):
    """The server's rule on a Now: each CAN-only reading more than `CAN_READING_STALE_MS` older than the car's newest
    CAN data (`newest`, ms) is null, not its old figure."""
    for k in CAN_READINGS:
        v = obj.get(k)
        if v is not None and v["at_ms"] + CAN_READING_STALE_MS < newest:
            obj[k] = None
    return obj


# the server's order of the Now's awake reasons (engine query::now::wake_reasons)
WAKE_ORDER = ("sentry", "charging", "keep_climate_on", "keep_climate_dog", "keep_climate_camp", "user_present",
              "accessory_power", "preconditioning_cabin", "preconditioning_battery", "keep_warm", "door_open",
              "service_mode", "service_mode_plus", "software_update")


def _wake_reasons(reasons, flags):
    """The Now's awake reasons as the server builds them: from the same values the flags show (an open door, trunk or
    frunk is `door_open`, service mode `service_mode`, or `service_mode_plus` in its place when that is on), with the
    made-up parked spell's own reasons, in the server's order. Only while the car is parked or charging (the caller's
    check, as the server's)."""
    def on(w):
        return isinstance(w, dict) and w.get("value") is True
    out = set(reasons)
    keep = (flags.get("keep_climate") or {}).get("value")
    for k in ("sentry", "user_present", "accessory_power", "keep_warm", "service_mode"):
        if on(flags.get(k)):
            out.add(k)
    if on(flags.get("service_mode_plus")) and (flags.get("service_mode") or {}).get("value") is not False:
        out.discard("service_mode")
        out.add("service_mode_plus")
    if keep in ("on", "dog", "camp"):
        out.add("keep_climate_" + keep)
    if on(flags.get("battery_preconditioning")):
        out.add("preconditioning_battery")
    if any(on(d) for d in flags["doors"].values()) or on(flags.get("trunk")) or on(flags.get("frunk")):
        out.add("door_open")
    return [r for r in WAKE_ORDER if r in out] + [r for r in reasons if r not in WAKE_ORDER]


def _can_extras(can, driving, vals, ts, since, legacy=False, port_open=False, charging=False, t=0):
    """The Now's CAN-only values of the drive units, the 12 V system and the speeds (made-up, plausible figures).
    Parked, the set speed and the limit are the last drive's, from when it ended (`since`), while that is within 5
    minutes of the newest CAN data (`ts`); after that the server gives them as null (the chassis bus sleeps). A legacy
    Model S/X sends only its one motor's temperature (the rear); the charge port's pins are sent only while the port door is open, the
    climate set points (`setpoint_*`, from the made-up history: 15 °C is LO, 28 °C HI) when the car sends them."""
    keys = ("powertrain_inlet_c", "rear_motor_kw", "front_motor_kw", "rear_motor_c", "front_motor_c", "rear_magnet_c",
            "front_magnet_c", "rear_inverter_c", "front_inverter_c", "charge_pin1_c", "charge_pin2_c", "charge_pin3_c",
            "lv_dcdc_a", "lv_dcdc_v", "lv_battery_a", "set_speed_kph", "speed_limit_kph")
    if not can:
        return dict.fromkeys(keys)
    out = vals.get("outside_c")
    power = vals.get("power_kw") or 0.0
    warm = (out if out is not None else 15.0) + 4.0
    rear, front = round(warm + (42.0 if driving else 6.0)), round(warm + (30.0 if driving else 4.0))
    # the magnet and the inverter run a little under the stator while driving, close to it while parked
    modern = not legacy
    pins = (24.2, 23.4, 25.1) if charging else (19.6, 19.1, 20.0)
    # the split of the power between the drive units moves a little each second of the virtual clock, as a car's torque
    # split does, so a page that draws its live values once a second sees new drive unit figures at each draw while the
    # car drives (the pack's power alone can move by 0.01 kW, which rounds to the same tenth, and the sample time the
    # Now reads can go back and forth between two: ui/tools/overview-live.test.js)
    split = 0.7 + 0.04 * ((t // 1000) % 5 - 2)
    return drop_stale_can({
        "powertrain_inlet_c": W(round(warm + (18.0 if driving else 2.0), 1), ts),
        "rear_motor_kw": W(round(power * split, 1) if driving else 0.0, ts),
        "front_motor_kw": W(round(power * (1 - split), 1) if driving else 0.0, ts),
        "rear_motor_c": W(rear, ts),
        "front_motor_c": W(front, ts) if modern else None,
        "rear_magnet_c": W(rear - (8 if driving else 1), ts) if modern else None,
        "front_magnet_c": W(front - (7 if driving else 1), ts) if modern else None,
        "rear_inverter_c": W(rear - (35 if driving else 2), ts) if modern else None,
        "front_inverter_c": W(front - (14 if driving else 2), ts) if modern else None,
        "charge_pin1_c": W(pins[0], ts) if modern and port_open else None,
        "charge_pin2_c": W(pins[1], ts) if modern and port_open else None,
        "charge_pin3_c": W(pins[2], ts) if modern and port_open else None,
        "lv_dcdc_a": W(24.5 if driving else 9.5, ts),
        "lv_dcdc_v": W(14.1, ts),
        "lv_battery_a": W(0.6 if driving else 0.1, ts),
        "set_speed_kph": W(105.0, ts if driving or since is None else since),
        "speed_limit_kph": W(100.0, ts if driving or since is None else since),
    }, ts)


# the Thermal page's readings (/cars/{car}/thermal), by name
THERMAL_KEYS = ("powertrain_pump_rpm", "battery_pump_rpm", "powertrain_flow_lpm", "battery_flow_lpm",
                "powertrain_inlet_c", "battery_inlet_c", "outside_c", "dcdc_c", "charger_c", "infotainment_c",
                "battery_max_c", "battery_min_c", "rear_inverter_c", "front_inverter_c", "suction_kpa", "discharge_kpa",
                "liquid_kpa", "suction_c", "discharge_c", "liquid_c", "compressor_on", "compressor_rpm", "chiller_pct", "recirc_pct",
                "lcc_pct", "cabin_left_pct", "cabin_right_pct", "evaporator_pct", "octovalve_deg", "heat_pump_mode",
                "fan_rpm", "radiator_w_per_c", "autopilot_c", "lcc_solenoid", "coolant_ok", "brake_fluid_ok", "washer_fluid_ok",
                "rear_oil_c", "rear_oil_sure", "rear_oil_flow_lpm", "front_oil_c", "front_oil_sure", "front_oil_flow_lpm",
                "climate_on", "cabin_air", "cabin_fan_level", "defrost")
# where c1's cabin air blows, one after the other every 10 s of its live stream: direction, fan level, defrost
CABIN_AIR = (("vents_floor", 4, "off"), ("vents", 6, "off"), ("windshield_floor", 7, "defog"), ("windshield", 10, "defrost"),
             ("windshield_vents", 8, "defrost"))


def thermal_object(app, car_id, t):
    """`GET /cars/{car}/thermal`: the newest reading of each, or null. Made-up, plausible figures: c1 and the other
    modern cars warm the cabin from the battery's coolant (c2, charging, the battery from outside air). The readings the Now has too
    are the Now's own, so the pages agree. A car with no CAN Bridge, a legacy Model S/X and the scenes `asleep` (the
    last readings are hours behind the car's newest CAN data) and `never-seen` have none but those. While c1's live
    stream runs (`--live-now live`) the pumps and the compressor move a little each second and the cabin's air goes
    another way every 10 s (CABIN_AIR). c2 has its climate off, one motor, woke a
    moment ago (its oil temperature is not sure yet) and is low on washer fluid. Each reading says whether the car's live
    stream gives it (`live`); `live.asleep` names the one whose computer sleeps. What `/__dev/thermal` set
    (thermal_feed.dev) goes over all this."""
    n = now_object(app, car_id, t)
    lv = n.get("live")
    out = dict.fromkeys(THERMAL_KEYS)

    def put(key, v, at):
        out[key] = W(v, at)
    for k in ("powertrain_inlet_c", "battery_inlet_c", "outside_c", "rear_inverter_c", "front_inverter_c"):
        w = n.get(k)
        if w is not None:
            put(k, w["value"], w["at_ms"])
    b = n.get("bricks") or {}
    for k, of in (("battery_max_c", "warmest_c"), ("battery_min_c", "coolest_c")):
        if b.get(of):
            put(k, b[of]["value"], b[of]["at_ms"])
    h = app.ds.history(car_id)
    scene = getattr(app.cfg, "now_scene", "data") if car_id == "c1" else "data"
    at = (n.get("powertrain_inlet_c") or {}).get("at_ms")
    if h is not None and h.car.profile != "tesla-sx-legacy" and at is not None and scene not in ("asleep", "never-seen"):
        step = (t // 1000) % 5 if lv and lv["state"] == "live" else 0
        warm = out["powertrain_inlet_c"]["value"]
        charging = n.get("state") == "charging"
        air, level, defrost = CABIN_AIR[(t // 10_000) % len(CABIN_AIR) if lv and lv["state"] == "live" else 0]
        if charging:  # (the climate is off: nothing blows)
            air, level, defrost = "none", 0, "off"
        for k, v in {
            "powertrain_pump_rpm": 3600 + 30 * step, "battery_pump_rpm": 3750 + 30 * step,
            "powertrain_flow_lpm": round(9.0 + 0.1 * step, 1), "battery_flow_lpm": round(9.2 + 0.1 * step, 1),
            "dcdc_c": round(warm + 1.4, 1), "charger_c": round(warm + (9.0 if charging else 0.3), 1), "infotainment_c": 23.0,
            "autopilot_c": 35.0, "fan_rpm": (1400 if charging else 800) + 40 * (step % 2), "radiator_w_per_c": 104.0 if charging else 64.0,
            "suction_kpa": 337.5, "discharge_kpa": 1500.0, "liquid_kpa": 1437.5,
            "suction_c": 6.5, "discharge_c": 66.0, "liquid_c": 50.0, "compressor_on": True, "compressor_rpm": 3080 + 10 * step,
            "chiller_pct": 46.0, "recirc_pct": 0.0, "lcc_pct": 100.0 if charging else 0.0, "lcc_solenoid": charging,
            "cabin_left_pct": 0.0 if charging else 100.0, "cabin_right_pct": 0.0 if charging else 100.0, "evaporator_pct": 0.0,
            "octovalve_deg": 65 if charging else 95, "heat_pump_mode": "battery_heat" if charging else "cabin_heat", "coolant_ok": True,
            "brake_fluid_ok": True, "washer_fluid_ok": car_id != "c2",
            "rear_oil_c": 14 if car_id == "c2" else 39, "rear_oil_sure": car_id != "c2",
            "rear_oil_flow_lpm": round(1.2 + 0.06 * step, 2),
            "climate_on": not charging, "cabin_air": air, "cabin_fan_level": level, "defrost": defrost,
        }.items():
            put(k, v, at)
        if car_id != "c2":
            put("front_oil_c", 22, at)
            put("front_oil_sure", True, at)
            put("front_oil_flow_lpm", round(1.8 + 0.06 * step, 2), at)
    newest = n.get("at_ms")
    for k in ("battery_max_c", "battery_min_c"):
        if out[k] is not None and newest is not None and out[k]["at_ms"] + CAN_READING_STALE_MS < newest:
            out[k] = None
    live = {"state": "stopped", "age_ms": None} if not lv else {"state": lv["state"], "age_ms": max(0, t - lv["arrived_ms"])}
    own = app.thermal_dev.get(car_id) or {"values": {}, "stopped_ms": None}
    stopped = own["stopped_ms"]
    if stopped is not None:
        newest, live = min(newest or stopped, stopped), {"state": "stopped", "age_ms": None}
    flows = live["state"] == "live"
    for k, w in out.items():
        if k in own["values"]:
            v = own["values"][k]
            at2 = newest if newest is not None else t
            out[k] = {"value": v["value"], "at_ms": at2 - v.get("age_ms", 0), "live": flows and v.get("live", True)} \
                if isinstance(v, dict) else None if v is None else {"value": v, "at_ms": at2, "live": flows}
        elif w is not None:
            out[k] = {"value": w["value"], "at_ms": w["at_ms"] if stopped is None else min(w["at_ms"], stopped), "live": flows}
    # (a part on a bus the car puts to sleep: it sent its reading before, and `/__dev/thermal` says it stopped)
    live["asleep"] = [k for k in ("autopilot_c",) if flows and own["values"].get(k, 0) is None]
    return {"at_ms": newest, "live": live, "values": out}


def lv_cells(obj, car, t):
    """The Now's `lv_cells`: the four cells of a lithium 12 V battery with how far they are apart, its temperature and the
    voltage it is charged to. Made up, for car c1 alone (beside its `lv_v`, a new frame every 3 s of the live stream);
    null for the others, which have the voltage only."""
    lv = obj.get("lv_v")
    if car != "c1" or lv is None or obj.get("at_ms") is None or obj["at_ms"] - lv["at_ms"] > CAN_READING_STALE_MS \
            or obj.get("state") == "asleep":
        return None
    live = (obj.get("live") or {}).get("state") == "live"
    k = (t // 3000) % 4 if live else 0
    v = [round(lv["value"] / 4 + d / 1000, 3) for d in (6 + 4 * k, -9, 12 - 4 * k, 1)]
    return {"at_ms": lv["at_ms"] // 3000 * 3000 if live else lv["at_ms"], "live": live, "v": v,
            "imbalance_v": 0.022, "temp_c": 9.5, "target_v": 15.8}


def pack_bricks(app, car):
    """--pack-bricks: the brick count car c1 reports instead of its own 96 (110: a Model S/X's five modules lying across
    the car; 108, 92: the guessed layouts; any other number, say 64: a pack with no published layout). 0: as the car has it."""
    n = getattr(app.cfg, "pack_bricks", 0)
    return n if n and car.id == "c1" else None


def bricks_now(car, soc, battery_c, ts, count=None):
    """The Now's `bricks` (0x401's voltages, 0x332's coolest and warmest sensor): made-up and plausible. A Model Y's
    2170 pack has 96 bricks (so has any NCA/NMC car here); the LFP Model 3 sends 106 (its prismatic cells' layout: 4
    modules of 25, 28, 28 and 25). `count` is another number for a page to be seen with (--pack-bricks). Each brick has
    its own fixed offset from the pack's level and a little noise that changes every 5 s (so a page open can be seen to
    follow); brick 37 sits 9 mV low. `at_ms` is the car's newest."""
    lfp = car.chemistry == "lfp"
    n = count or (106 if lfp else 96)
    base = 3.20 + 0.0015 * soc if lfp else 3.45 + 0.0072 * soc
    v = []
    for i in range(n):
        x = base + (h01("brick", car.id, i) - 0.5) * 0.012 + (h01("brick-n", car.id, i, ts // 5000) - 0.5) * 0.002
        if i == 36:
            x -= 0.009
        v.append(r(x, 4))
    cool = int(h01("brick-cool", car.id, ts // 60_000) * 16)
    warm = (cool + 1 + int(h01("brick-warm", car.id, ts // 60_000) * 15)) % 16
    return {
        "at_ms": ts, "count": n, "v": v,
        "coolest_c": None if battery_c is None else {"value": r(battery_c - 1.0, 1), "at_ms": ts, "sensor": cool},
        "warmest_c": None if battery_c is None else {"value": r(battery_c + 1.0, 1), "at_ms": ts, "sensor": warm},
    }


def drop_stale_bricks(b, newest):
    """The server's rule on a Now's bricks: each value (a brick's voltage, a temperature) more than
    `CAN_READING_STALE_MS` older than the car's newest CAN data (`newest`, ms) is null; `at_ms` (the time of the last
    word) and `count` stay."""
    if b is None:
        return None
    if b["at_ms"] + CAN_READING_STALE_MS < newest:
        b["v"] = [None] * len(b["v"])
        b["coolest_c"] = b["warmest_c"] = None
    return b


def now_scene(obj, scene):
    """--now-scene for car c1, parked at home and plugged in, the charge complete (as a car left plugged in overnight).
    `parked-sentry`: parked with Sentry on, only its vehicle bus awake: the doors, modes, display, accessory power and
    parking brake (all vehicle-bus messages) current. `asleep`: both buses asleep for 2 hours, Sentry off: the flags
    are the last ones sent when the car fell asleep, older than the newest values (the battery's, from its last log).
    `never-seen`: as parked-sentry, from a car that never sent its display, accessory power, parking brake or battery
    coolant inlet (no such message in its logs: the server's values are null). `flags-only`: as parked-sentry, the
    battery kept warm too, but no awake reason listed (the flags and the reasons disagree, as an older server's).
    `updating`, `updating-old`: as parked-sentry while a software update installs (`offcan.INSTALLING_AGE`)."""
    ts = obj["at_ms"]
    gone = ts - 2 * HOUR
    obj.update(state="parked", since_ms=ts - 3 * HOUR, driving=False, drive=None,
               buses=[{"bus": "vehicle", "awake": True, "at_ms": ts}, {"bus": "chassis", "awake": False, "at_ms": gone}])
    obj["gear"] = W("P", gone)
    obj["speed_kph"] = W(0.0, gone)
    obj["power_kw"] = W(0.3, ts)
    f = obj["flags"]
    for k in ("fl", "fr", "rl", "rr"):
        f["doors"][k] = W(False, ts)
    f.update(sentry=W(True, ts), sentry_event_guess=W(False, ts), user_present=W(False, ts), climate=W("off", ts),
             keep_climate=W("off", ts), trunk=W(False, ts), frunk=W(False, ts), charge_port_open=W(False, ts),
             display_on=W(False, ts), accessory_power=W(False, ts), power_state=W("conditioning", ts),
             parking_brake=W(True, ts), tow_mode=W(False, ts), trailer=W("not_connected", ts),
             lights=W(False, ts), turn_left=W(False, ts), turn_right=W(False, ts))
    # parked: the reasons as the server builds them from these flags (Sentry, and any other the car's flags show);
    # asleep has none, and flags-only lists none on purpose (below)
    if scene not in ("asleep", "flags-only"):
        installs = ["software_update"] if scene in offcan.INSTALLING_AGE else []
        obj["awake_reasons"] = _wake_reasons(["sentry"] + installs, f)
    # the battery's coolant inlet (0x321) is a vehicle-bus message too: current while that bus is awake
    obj["battery_inlet_c"] = W(18.5, ts)
    # parked: the drive units still; the set speed and the limit the last drive's, three hours old (the chassis bus
    # sleeps): null, as the server gives a CAN-only reading more than 5 minutes older than the car's newest CAN data
    obj.update(set_speed_kph=None, speed_limit_kph=None, rear_motor_kw=W(0.0, ts), front_motor_kw=W(0.0, ts),
               rear_motor_c=W(22.0, ts), front_motor_c=W(20.0, ts), powertrain_inlet_c=W(19.5, ts),
               lv_dcdc_a=W(9.5, ts), lv_dcdc_v=W(14.1, ts), lv_battery_a=W(0.1, ts))
    # the drive units' magnets and inverters (a little under the stators), the tyres' temperatures (mapped, in wheel
    # order) and the climate's set points; the charge port's door is closed, so the car sends no pin temperatures
    obj.update(rear_magnet_c=W(21.0, ts), front_magnet_c=W(19.0, ts), rear_inverter_c=W(20.0, ts), front_inverter_c=W(18.0, ts),
               charge_pin1_c=None, charge_pin2_c=None, charge_pin3_c=None,
               setpoint_left_c=W(21.0, ts), setpoint_right_c=W(21.0, ts))
    if obj.get("tyres_kpa"):
        obj["tyres_c"] = [W(t, ts - 20_000) for t in (12.0, 12.0, 13.0, 13.0)]
        # the sensors' batteries were last read on the drive before
        obj["tyres_battery_v"] = [W(v, ts - 5 * 3_600_000) for v in (2.98, 2.96, 3.01, 2.93)]
    if scene == "asleep":
        obj.update(state="asleep", since_ms=gone, awake_reasons=[],
                   buses=[{"bus": "vehicle", "awake": False, "at_ms": gone}, {"bus": "chassis", "awake": False, "at_ms": gone}])
        obj["power_kw"] = W(0.0, gone)

        def old(x):
            for k, v in x.items():
                if isinstance(v, dict) and set(v) == {"value", "at_ms"}:
                    v["at_ms"] = gone
                elif isinstance(v, dict):
                    old(v)
        old(f)
        f.update(sentry=W(False, gone), sentry_event_guess=None)
        # the CAN-only readings were last sent as the car fell asleep, two hours before the battery's newest values:
        # null, as on the server
        obj["battery_inlet_c"] = W(18.5, gone)
        for k in ("rear_motor_kw", "front_motor_kw", "rear_motor_c", "front_motor_c", "powertrain_inlet_c", "lv_dcdc_a",
                  "lv_dcdc_v", "lv_battery_a", "rear_magnet_c", "front_magnet_c", "rear_inverter_c", "front_inverter_c",
                  "setpoint_left_c", "setpoint_right_c"):
            obj[k]["at_ms"] = gone
        drop_stale_can(obj, ts)
        # what the car's other inputs read stays as it was when it fell asleep: the battery's, the cabin's and the
        # outside temperature and the tyres' pressures (the Overview says each one's age). The
        # tyres' temperatures are CAN only (0x219) like the readings above, two hours behind the newest CAN data: none,
        # as the server has them (the pressures stay)
        for k in ("battery_c", "cabin_c", "outside_c"):
            obj[k] = W(obj[k]["value"] if obj.get(k) else {"battery_c": 31.0, "cabin_c": 22.0, "outside_c": 18.0}[k], gone)
        if obj.get("tyres_kpa"):
            obj["tyres_kpa"] = [W(w["value"], gone) if w else None for w in obj["tyres_kpa"]]
        if obj.get("tyres_c"):
            obj["tyres_c"] = [None] * 4
    if scene == "never-seen":
        f.update(display_on=None, accessory_power=None, power_state=None, parking_brake=None, tow_mode=None,
                 trailer=None, lights=None, turn_left=None, turn_right=None)
        obj["battery_inlet_c"] = None
        obj["bricks"] = None
        # no inverter temperature, tyre temperature, charge port pin or set point in its logs either
        obj.update(rear_inverter_c=None, front_inverter_c=None, setpoint_left_c=None, setpoint_right_c=None)
        obj["tyres_c"] = [None] * 4 if obj.get("tyres_kpa") else None
        obj["tyres_battery_v"] = [None] * 4
    if scene == "flags-only":
        # the flags and the reasons disagree (the flags are not built from the reasons here): Sentry on, keep_warm on,
        # no reason listed
        obj["awake_reasons"] = []
        f.update(keep_warm=W(True, ts))
    c = obj["charge"]
    for k in list(c):
        if isinstance(c[k], dict) and set(c[k]) == {"value", "at_ms"}:
            c[k] = None
    c.update(status=W("complete", ts), plugged=W(True, ts), limit_pct=W(80.0, ts))


# made-up variety: c2's sensors are not mapped yet and the car sends no recommended pressure (the door placard's for
# its 18 in wheels is used, a size taken from its factory tyre until an admin types one); the other cars send theirs
# on CAN
PLACARD_CARS = {"c2": 18}


def tyre_temps_now(can, mapped, driving, outside, at):
    """The Now's `tyres_c` (0x219's temperatures, CAN only): made-up and plausible, the rear tyres a little warmer than
    the front ones. In the order of `tyres_kpa`: the wheels' while the slots are `mapped` (front left, front right, rear
    left, rear right), else the car's own slot order, which here is the rear right, the front left, the rear left, the
    front right. None for a car with no tyre sensors or no CAN."""
    if not can:
        return None
    base = (outside if outside is not None else 15.0) + (23.0 if driving else 2.0)
    wheels = [round(base + d) for d in (0.0, 3.0, 6.0, 8.0)]
    temps = wheels if mapped else [wheels[3], wheels[0], wheels[2], wheels[1]]
    return [W(float(t), at) for t in temps]


def tyres_now(car, meta, legacy, has_ty, kpa, tyres_at, rec_at):
    """The Now's tyre fields: whether the slots are mapped, the recommended pressures (typed, else CAN, else the
    door placard's), and the low flag (each tyre against its axle's, or the lower one while not mapped)."""
    cfg = meta.get("config", {})
    typed = [(cfg.get(k) or {}).get("value") if (cfg.get(k) or {}).get("source") == "owner" else None
             for k in ("tyre_pressure_front_kpa", "tyre_pressure_rear_kpa")]
    mapped = has_ty and car.id not in PLACARD_CARS
    src = wheel = wheel_from = wheel_guess = None
    front = rear = None
    if typed[0] is not None or typed[1] is not None:
        front = typed[0] if typed[0] is not None else typed[1]
        rear = typed[1] if typed[1] is not None else front
        src = "owner"
    elif car.id in PLACARD_CARS:
        front = rear = 290.0
        typed_wheel = (cfg.get("wheel_in") or {}).get("value") if (cfg.get("wheel_in") or {}).get("source") == "owner" else None
        src, wheel = "placard", int(typed_wheel) if typed_wheel is not None else PLACARD_CARS[car.id]
        wheel_from, wheel_guess = ("owner", False) if typed_wheel is not None else ("can", True)
    elif not legacy:
        front = rear = float(car.tyre_rec_kpa)
        src = "can"

    def rec(x):
        if x is None:
            return None
        return W(x, rec_at) if src == "can" else {"value": x, "at_ms": None, "sources": []}

    low = None
    if has_ty and front is not None and None not in kpa:
        against = [front, front, rear, rear] if mapped else [min(front, rear)] * 4
        low = W(any(p < a * 0.9 for p, a in zip(kpa, against)), tyres_at)
    return {"tyres_slots_mapped": bool(mapped), "tyre_recommended_kpa": rec(front), "tyre_recommended_rear_kpa": rec(rear),
            "tyre_recommended_source": src, "tyre_recommended_wheel_in": wheel, "tyre_recommended_wheel_from": wheel_from,
            "tyre_recommended_wheel_guess": wheel_guess, "tyre_low": low}


def charge_now(app, h, cur, seg, ts, tv, t, flags):
    """The charge block at the sample time `tv`, read at the wall-clock `t`."""
    car = h.car
    keys = ("status", "plugged", "kind", "power_kw", "volts_v", "amps_a", "phases", "pilot_a", "limit_source",
            "added_kwh", "limit_pct", "to_full_kwh", "to_full_min")
    out = {k: None for k in keys}
    out["finish_ms"] = None
    out["charge_id"] = None
    out["target_pct"] = None
    out["to_full_kwh_basis"] = None
    out["to_full_basis"] = None
    ch = None
    status = "disconnected"
    plugged = False
    if cur is not None and cur.kind == "charge":
        ch = cur
        status = "charging"
        plugged = True
    elif cur is not None and cur.kind == "parked" and cur.plugged:
        ch = cur.charge
        plugged = True
        status = "about_to_charge" if cur.plugged == "before" else "complete"
    out["status"] = W(status, ts)
    out["plugged"] = W(plugged, ts)
    if plugged:
        flags["charge_port_open"] = W(True, ts)
    if ch is None:
        return out
    made = min(tv, ch.data_end)  # the newest sample of the charge: its figures are of then
    c = ch.curve(made) if status == "charging" else None
    limit = car.charge_limit if ch.ckind == "ac" else round(ch.target)
    out["kind"] = W(ch.ckind, ts)
    out["limit_pct"] = W(limit, ts)
    out["charge_id"] = ch.id
    out["target_pct"] = limit if status == "charging" else None
    if c:
        out["power_kw"] = W(c["power_kw"], ts)
        out["volts_v"] = W(c["_volts"], ts)
        out["amps_a"] = W(c["_amps"], ts)
        out["phases"] = W(c["phases"], ts)
        out["pilot_a"] = W(c["pilot_a"], ts)
        out["limit_source"] = W("pilot" if ch.ckind == "ac" else "station", ts)
        soc = ch.soc_at(tv)
        added = (soc - ch.soc0) / 100 * ch.usable
        to_full = max(0.0, (limit - soc) / 100 * ch.usable)
        p = c["power_kw"] or 0.0
        mins = to_full / p * 60 if p > 0.5 else None
        out["added_kwh"] = W(r(added, 3), ts)
        out["to_full_kwh"] = W(r(to_full, 3), ts)
        # as the server: the end is the figure's own time plus the time to full, and the time to full counts down to
        # it by the wall clock; an end that has passed while the charge is not done is no figure
        finish = int(made + mins * MIN) if mins is not None else None
        if finish is not None and finish > t:
            out["to_full_min"] = W(max(1, round((finish - t) / MIN)), made)
            out["finish_ms"] = finish
        # (as the server says them: the car's own energy to go, the time from this car's learned curve on a fast
        # charger and from the power now on AC)
        out["to_full_kwh_basis"] = "can"
        out["to_full_basis"] = ("learned" if ch.ckind == "dc" else "power") if mins is not None else None
    else:
        # (not charging: as the server, the charge's figures are null, waiting or done)
        out["power_kw"] = W(0.0, ts)
    return out


def synthetic_now(app, car_id, t, meta):
    sm = app.ds.synthetic.summary(int(car_id[1:]), t)
    n = sm["now"]
    at = n["at_ms"]
    depot = sm["_depot"]
    awake = n["state"] in ("driving", "charging", "parked")
    return {
        "car": car_id, "time_zone": meta["time_zone"], "state": n["state"], "since_ms": n["since_ms"], "at_ms": at,
        "here_since_ms": n["since_ms"] if n["state"] in ("parked", "asleep", "charging") else None,
        "received_ms": n["received_ms"], "smo_received_ms": n["smo_received_ms"], "delay_s": 75, "stale": n["stale"],
        "buses": [{"bus": "vehicle", "awake": awake, "at_ms": at}, {"bus": "chassis", "awake": awake, "at_ms": at}],
        "driving": n["state"] == "driving",
        "soc_pct": W(n["soc_pct"], at), "usable_soc_pct": W(n["usable_soc_pct"], at), "range_km": W(n["range_km"], at),
        "ideal_range_km": W(n.get("ideal_range_km"), at),
        "location": {"lat": W(depot[1], at), "lon": W(depot[2], at), "accuracy_m": W(8.0, at),
                     "elevation_m": None, "heading_deg": None, "place": None, "address": None},
        "charge": {"status": W("charging" if n["state"] == "charging" else None if n["plugged"] else "disconnected", at),
                   "plugged": W(n["plugged"], at), "power_kw": W(n["charge_power_kw"], at)},
        "awake_reasons": [], "drive": None, "bricks": None,
        "software": {"version": None, "version_source": None, "version_since_ms": None, "changed_since_ms": None},
    }


def list_item(app, car_id, t):
    """The /api/v1/cars item for a car at virtual time t."""
    meta = app.store.car_meta(car_id)
    h = app.ds.history(car_id)
    if h is None:
        sm = app.ds.synthetic.summary(int(car_id[1:]), t)
        sm = {k: v for k, v in sm.items() if not k.startswith("_")}
        sm["name"] = meta["name"]
        sm["time_zone"] = meta["time_zone"]
        sm["time_zone_source"] = meta["time_zone_source"]
        sm["sources"] = [S.ref("smo")]
        sm["source_label"] = S.label_of(sm["sources"])
        return sm
    n = now_object(app, car_id, t)
    pl = n.get("location", {}).get("place") if n.get("location") else None
    ch = n.get("charge") or {}
    last = last_activity(h, t)
    installs = n["off_can"]["update_installing"]
    return {
        "id": car_id, "name": meta["name"], "model": meta["model"], "year": meta["year"],
        "vin_prefix": meta["vin_prefix"], "trim": meta["config"].get("trim", {}).get("value") or meta["trim"],
        "profile": meta["profile"], "time_zone": meta["time_zone"], "time_zone_source": meta["time_zone_source"],
        "last_activity_ms": last,
        "now": {
            "state": n["state"], "since_ms": n["since_ms"], "at_ms": n["at_ms"], "received_ms": n["received_ms"],
            "smo_received_ms": n["smo_received_ms"], "stale": n["stale"], "soc_pct": _v(n.get("soc_pct")), "usable_soc_pct": _v(n.get("usable_soc_pct")),
            "range_km": _v(n.get("range_km")),
            "ideal_range_km": _v(n.get("ideal_range_km")),
            "place": pl, "plugged": _v(ch.get("plugged")),
            "charge_power_kw": _v(ch.get("power_kw")) if _v(ch.get("status")) == "charging" else None,
            "updating": {"version": _v(n["off_can"]["update_version"]), "at_ms": installs["at_ms"]}
            if _v(installs) else None,
        },
        "attention": [a["code"] for a in attention(app, car_id, t, n)],
        **_car_sources(h, car_id),
    }


def _car_sources(h, car_id):
    shadow = getattr(h, "shadow", None) or []
    has_import = any(s.source == "teslamate" for s in h.segs) or any(S.site_of(s) == "teslamate" for s in shadow)
    refs = S.car_refs(car_id, True, has_import, any(S.site_of(s) == "teslafi" for s in shadow))
    return {"sources": refs, "source_label": S.label_of(refs)}


def _v(w):
    return None if w is None else w["value"]


def last_activity(h, t):
    """The last time the car drove, charged or woke up (by t)."""
    tv = newest_ms(t)
    i = h.seg_index_at(tv)
    if i is None:
        return h.first_ms
    for j in range(i, -1, -1):
        s = h.segs[j]
        if s.kind in ("drive", "charge", "update"):
            return min(tv, s.data_end if hasattr(s, "data_end") else s.end)
        if s.kind == "parked":
            for sub in reversed(s.subs):
                if sub[0] < min(tv, s.end) and sub[2] != "asleep":
                    return min(tv, sub[1], s.end)
    return h.first_ms


def attention(app, car_id, t, n=None):
    """[{car, code, since_ms, detail}] for a featured car at t."""
    h = app.ds.history(car_id)
    if h is None:
        sm = app.ds.synthetic.summary(int(car_id[1:]), t)
        out = []
        for code in sm["attention"]:
            out.append({"car": car_id, "code": code, "since_ms": sm["last_activity_ms"],
                        "detail": _synthetic_detail(code, sm)})
        return out
    n = n or now_object(app, car_id, t)
    out = []
    car = h.car
    cur = h.seg_at(newest_ms(t))
    if n.get("stale") and n.get("received_ms"):
        out.append({"car": car_id, "code": "upload_silence", "since_ms": n["received_ms"],
                    "detail": {"last_upload_ms": n["received_ms"]}})
    if cur is not None and cur.kind == "gap" and cur.open_end:
        idx = h.segs.index(cur)
        prev = h.segs[idx - 1] if idx > 0 else None
        if prev is not None and prev.kind == "gap" and prev.reason == "failed_check":
            out.append({"car": car_id, "code": "trust_failed", "since_ms": prev.start,
                        "detail": {"reason": "signature_mismatch", "log_start_ms": prev.start}})
    # judged by the % the pages show: what can be used now where it is known, else what is stored
    soc, usable = _v(n.get("soc_pct")), _v(n.get("usable_soc_pct"))
    shown = soc if usable is None else usable
    if shown is not None and shown < 15:
        detail = {"soc_pct": soc} if usable is None else {"soc_pct": soc, "usable_soc_pct": usable}
        out.append({"car": car_id, "code": "low_battery", "since_ms": n["at_ms"], "detail": detail})
    ty = n.get("tyres_kpa")
    if ty:
        rec = car.tyre_rec_kpa
        for name, w in zip(("fl", "fr", "rl", "rr"), ty):
            if w and w["value"] < rec * 0.9:
                since = t
                day = 0
                while day < 60:
                    probe = t - day * DAY
                    from .dataset.segments import tyres as tyre_fn
                    v = tyre_fn(car, probe, 15.0, 0.0)
                    if v is None or v[("fl", "fr", "rl", "rr").index(name)] >= rec * 0.9:
                        break
                    since = probe
                    day += 1
                out.append({"car": car_id, "code": "tyre_low", "since_ms": since,
                            "detail": {"tyre": name, "pressure_kpa": w["value"], "recommended_kpa": rec, "source": "can"}})
    return out


def _synthetic_detail(code, sm):
    if code == "low_battery":
        return {"soc_pct": sm["now"]["soc_pct"]}
    if code == "upload_silence":
        return {"last_upload_ms": sm["now"]["received_ms"]}
    if code == "tyre_low":
        return {"tyre": "rr", "pressure_kpa": 241.0, "recommended_kpa": 290, "source": "can"}
    if code == "door_open_asleep":
        return {"door": "rl"}
    if code == "trust_failed":
        return {"reason": "signature_mismatch", "log_start_ms": sm["last_activity_ms"]}
    if code in ("stopped_mid_drive", "stopped_mid_charge"):
        return {"last_data_ms": sm["last_activity_ms"]}
    return {}

