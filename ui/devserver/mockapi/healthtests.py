"""The battery health tests as the API shows them (docs/ui-api.md, "Battery"): the tests of a car, the one going on,
the Now's flag, the capacity readings and the rows of the timeline. The tests themselves are laid over the car's
history by dataset/healthtest.py."""

from __future__ import annotations

from .util import HOUR, r

# a test with no data for this long is no longer shown as going on
STALE_MS = 24 * HOUR


def tests(app, car_id, now):
    """The car's tests that have begun by `now`, oldest first."""
    h = app.ds.history(car_id)
    if h is None:
        return []
    return [t for t in getattr(h.car, "health_tests", []) if t.start <= now]


def service_of(store, car_id, test_id):
    return (store.health_service.get(car_id) or {}).get(test_id)


def view(store, car_id, t, now):
    """One test as /battery lists it."""
    out = t.figures(now)
    out["service_health_pct"] = service_of(store, car_id, t.id)
    return out


def battery_part(app, car_id, now):
    ts = tests(app, car_id, now)
    views = [view(app.store, car_id, t, now) for t in ts]
    cur = next((v for v in reversed(views) if v["outcome"] == "ongoing" and v["last_ms"] + STALE_MS >= now), None)
    return list(reversed(views)), cur


def now_flag(app, car_id, now, delay_ms=0):
    """flags.battery_health_test: null, or { value, at_ms } while a test goes on (the age of its newest second is the
    page's to show)."""
    ts = [t for t in tests(app, car_id, now) if t.end is None or now < t.end]
    if not ts:
        return None
    t = ts[-1]
    f = t.figures(now)
    at = max(t.start, now - delay_ms)
    disch = f["phase"] == "discharge"
    silent = f["can_silent_since_ms"]
    load = None if (not disch or silent) else t.load(at)
    since = t.start if disch else (f["charge_start_ms"] or t.start)
    return {"value": {"phase": f["phase"], "since_ms": since, "soc_pct": round(t.soc(at), 1),
                      "load_kw": load, "start_ms": t.start, "can_silent_since_ms": silent},
            "at_ms": at}


def capacity_rows(app, car_id, now):
    """One reading of each test that ran through (group=charge of /battery/capacity)."""
    h = app.ds.history(car_id)
    out = []
    if h is None:
        return out
    from . import sources as SRC
    for t in tests(app, car_id, now):
        if t.end is None or now < t.charge_end + 10 * 60_000:
            continue
        f = t.figures(now)
        out.append({"t_ms": t.end if now >= t.end else int(f["last_ms"]), "odometer_km": r(t.odo, 1),
                    "full_pack_kwh": t.nfp_after, "usable_kwh": r(t.nfp_after - h.car.buffer_kwh, 2),
                    "usable_basis": "health_test", "energy_added_kwh": r(t.charged_kwh, 3), "stored_kwh": None,
                    **SRC.of_seg(t.charge), "method": "health_test", "charge": t.id})
    return out


def timeline_row(app, h, t, now):
    """The `health_test` row of the timeline."""
    from . import sources as SRC
    f = t.figures(now)
    open_ = f["outcome"] == "ongoing"
    end = t.end if not open_ else f["last_ms"]
    seg = lambda kind, a, b, kwh: {"kind": kind, "start_ms": a, "end_ms": b, "energy_kwh": r(kwh, 2)}  # noqa: E731
    segments = [seg("discharge", t.start, f["discharge_end_ms"] or end, f["discharged_kwh"])]
    if f["charge_start_ms"]:
        segments.append(seg("charge", f["charge_start_ms"], end, f["charged_kwh"]))
    return {"id": f"health_test:{t.start}", "kind": "health_test", "start_ms": t.start, **SRC.of_seg(t.charge),
            "end_ms": f["end_ms"], "start": None, "end": None, "odometer_km": r(t.odo, 1), "distance_km": None,
            "duration_ms": end - t.start, "soc_end_pct": f["soc_end_pct"],
            "soc_delta_pct": r(f["soc_end_pct"] - t.soc_start, 1), "range_end_km": None, "range_delta_km": None,
            "energy_delta_kwh": r((f["charged_kwh"] or 0.0) - f["discharged_kwh"], 2), "energy_basis": "measured",
            "outside_avg_c": None, "cost": None, "ref": {"health_test": t.id}, "parked_ms": None,
            "awake_reasons": ["charging"], "gap_reason": None, "value_sources": {}, "detected_by": t.mode,
            "flags": {"in_progress": open_, "phase": f["phase"], "outcome": f["outcome"], "abort_reason": None,
                      "soc_start_pct": f["soc_start_pct"], "soc_floor_pct": f["soc_floor_pct"],
                      "discharged_kwh": f["discharged_kwh"], "charged_kwh": f["charged_kwh"],
                      "nfp_before_kwh": f["nfp_before_kwh"], "nfp_after_kwh": f["nfp_after_kwh"],
                      "service_health_pct": service_of(app.store, h.car.id, t.id), "segments": segments}}
