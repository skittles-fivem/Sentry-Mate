"""Charges (docs/ui-api.md, "Charges"): lists for one car or several, detail with the cost
breakdown, the 1 Hz curve, manual costs, charging stats, stats per place and the DC curve.
"""

from __future__ import annotations

from .. import derive, gapfill
from .. import sources as S
from ..conventions import MAX_MS, nk, page
from ..dataset.notlogged import is_estimate, with_estimates
from ..dataset.segments import CURVE_FIELDS
from ..errors import bad_input, invalid, not_found
from .. import placing
from ..placing import piece_pid
from ..rows import CHARGER_TYPES, charge_row, in_progress, place_obj, provisional_charge, provisional_split
from ..util import DAY, MIN, local_dt, median, r
from . import invoices, wall_connector

SORTS = {"start": lambda c: c["start_ms"], "energy": lambda c: c["energy_added_kwh"],
         "cost": lambda c: (c["cost"] or {}).get("amount"), "duration": lambda c: c["charging_ms"],
         "power_max": lambda c: c["power_max_kw"], "end_soc": lambda c: c["end_soc_pct"]}
PLACE_KINDS = ("home", "work", "charger", "service", "other", "none")
CURRENCIES = ("USD", "CAD", "EUR", "GBP", "NOK", "SEK", "DKK", "CHF", "AUD", "NZD", "JPY", "CNY")


def cached_charge_row(req, h, c):
    if in_progress(c, req.now):
        return charge_row(req.app, h, c, req.now, with_breakdown=True)
    cache = req.app.cache.setdefault("charge_rows", {})
    if cache.get("_rev") != req.store.rev:  # something changed: start the cache again
        cache.clear()
        cache["_rev"] = req.store.rev
    key = (c.id, req.store.rev)
    row = cache.get(key)
    if row is None:
        row = charge_row(req.app, h, c, req.now, with_breakdown=True)
        cache[key] = row
    return dict(row)


def _charges_of(req, h, a, b, source="all", estimates=False):
    return derive.shown_charges(h, a, b, req.now, source, estimates)


def _short(x, min_dur):
    """Whether a row is left out by the shortest time (an estimate has none, so it never passes)."""
    return min_dur is not None and (x["charging_ms"] is None or x["charging_ms"] < min_dur * MIN)


def _place_ids(req, name="places"):
    ids = req.list_param(name)
    if ids:
        unknown = [p for p in ids if place_obj(req.app, p) is None]
        if unknown:
            raise bad_input({name: "Unknown place: " + ", ".join(unknown[:5]) + "."})
    return ids


def _filtered(req, car_ids):
    a, b = req.period()
    places = _place_ids(req)
    pkind = req.enum("place_kind", PLACE_KINDS)
    kind = req.enum("kind", ("ac", "dc", "unknown"))
    q = (req.q("q") or "").strip().lower()
    min_cost = req.float_param("min_cost", None, 0, 1e9)
    incl_unpriced = req.bool_param("include_unpriced", False)
    priced = req.enum("priced", ("yes", "no"))
    min_dur = req.float_param("min_duration_min", None, 0, 1e6)
    source = S.canon(req.enum("source", S.FILTER_WORDS, "all"))
    flags = req.list_param("flags", ("gap", "in_progress"))
    logged = req.enum("not_logged", ("yes", "no"))
    rows = []
    for cid in car_ids:
        h = req.ds.history(cid)
        if h is None:
            continue
        for c in _charges_of(req, h, a, b, source, logged != "no"):
            if logged == "yes" and not is_estimate(c):
                continue
            # --provisional: the charge under way is filtered as the server's provisional row, its place, kind and
            # cost not known yet (charges.rs provisional_row): never by a place or a place kind, by a kind only when
            # that is unknown, and by the rest on its blanked values
            prov = req.app.cfg.provisional and in_progress(c, req.now)
            if prov and (places or pkind or (kind and kind != "unknown")):
                continue
            if places and piece_pid(req.app, c) not in places:
                continue
            x = cached_charge_row(req, h, c)
            if kind and not prov and (x["kind"] or "unknown") != kind:
                continue
            if source != "all":  # one source alone: nothing filled from an import
                x = gapfill.unfill(x)
            if prov:
                x = provisional_charge(x)
            if pkind:
                pk = (x["place"] or {}).get("kind") or "none"
                if pk != pkind:
                    continue
            if _short(x, min_dur):
                continue
            if priced and (x["cost"] is not None) != (priced == "yes"):
                continue
            if min_cost is not None:
                if x["cost"] is None:
                    if not incl_unpriced:
                        continue
                elif x["cost"]["amount"] < min_cost:
                    continue
            if flags:
                if not (("gap" in flags and x["has_gaps"]) or ("in_progress" in flags and x["flags"]["in_progress"])):
                    continue
            if q:
                text = " ".join(filter(None, [(x["place"] or {}).get("name"), x["address"]["short"],
                                              x["address"]["locality"], x["kind"],
                                              (x["fast_charger"] or {}).get("type")])).lower()
                if q not in text:
                    continue
            rows.append(x)
    return rows


def not_logged_part(rows):
    """What of these rows no input logged: their count, and their part of the cost."""
    est = [x for x in rows if x["flags"]["not_logged"]]
    by_cur = {}
    for x in est:
        if x["cost"]:
            by_cur[x["cost"]["currency"]] = by_cur.get(x["cost"]["currency"], 0.0) + x["cost"]["amount"]
    return {"charges_not_logged": len(est),
            "cost_not_logged_by_currency": [{"currency": k, "amount": round(v, 2)} for k, v in sorted(by_cur.items())]}


def totals(rows):
    by_cur = {}
    timed = [x["charging_ms"] for x in rows if x["charging_ms"] is not None]
    for x in rows:
        if x["cost"]:
            by_cur[x["cost"]["currency"]] = by_cur.get(x["cost"]["currency"], 0.0) + x["cost"]["amount"]
    grid_known = [x for x in rows if x["energy_grid_kwh"] is not None]
    return {
        "count": len(rows),
        "energy_added_kwh": r(sum(x["energy_added_kwh"] or 0 for x in rows), 3),
        "energy_grid_kwh": r(sum(x["energy_grid_kwh"] for x in grid_known), 3),
        "energy_grid_known": len(grid_known),
        "energy_grid_invoiced": sum(1 for x in grid_known if x.get("energy_grid_source") == "invoice"),
        "energy_grid_imported": sum(1 for x in grid_known if x.get("energy_grid_source") == "imported"),
        "energy_grid_typed": sum(1 for x in grid_known if x.get("energy_grid_source") == "typed"),
        # (the server works these out for TeslaFi's fast charges from the charging power; none here)
        "energy_grid_estimated": sum(1 for x in grid_known if x.get("energy_grid_source") == "estimated"),
        "dc_inlet_kwh": r(sum(x["dc_inlet_kwh"] or 0 for x in rows), 3),
        "cost_by_currency": [{"currency": k, "amount": round(v, 2)} for k, v in sorted(by_cur.items())],
        "unpriced": sum(1 for x in rows if x["cost"] is None),
        "avg_duration_ms": int(sum(timed) / len(timed)) if timed else None,
        **not_logged_part(rows),
    }


def _list(req, car_ids, one_car):
    sort = req.enum("sort", tuple(SORTS), "start")
    d = req.enum("dir", ("asc", "desc"), "desc")
    history, rows = provisional_split(req.app, _filtered(req, car_ids), sort)
    rev = d == "desc"
    items, nxt = page(req, rows, key=lambda x: (nk(SORTS[sort](x), rev), x["start_ms"], x["id"]), reverse=rev)
    out = {"items": items, "next": nxt, "totals": totals(history)}
    if one_car:
        out.update({"car": req.car, "time_zone": req.tz()})
    else:
        out["cars"] = car_ids
    return out


def list_all(req):
    return _list(req, req.cars(), False)


def list_car(req):
    return _list(req, [req.car], True)


def _charge(req):
    h = req.history()
    c = h.by_id.get(req.params["charge"]) if h else None
    if c is None or c.kind != "charge" or c.start > req.now:
        raise not_found("no_such_charge", "There is no such charge for this car.")
    return h, c


def _place_price(req, row):
    """The price in force and the zone of the charge's place, as GET /places/{place} gives them; nothing without a
    place or with one the account does not see."""
    from . import places
    p = place_obj(req.app, row["place"]["id"]) if row["place"] else None
    if p is None or not places._visible(req, p, places.place_counts(req)):
        return {}
    return {"place_price": placing.price_on(p, req.now), "place_time_zone": p.get("time_zone")}


def get_charge(req):
    h, c = _charge(req)
    row = cached_charge_row(req, h, c)
    vis = [x for x in with_estimates(h) if x.start <= req.now and h.shown(x)]
    ids = [x.id for x in vis]
    i = ids.index(c.id) if c.id in ids else None
    row["prev"] = ids[i - 1] if i else None
    row["next"] = ids[i + 1] if i is not None and i + 1 < len(ids) else None
    # the drives around it, by their start, as the timeline lists them
    drives = sorted((d for d in h.drives if d.start <= req.now and h.shown(d)), key=lambda d: d.start)
    end = row["end_ms"]
    row["drive_before"] = next((d.id for d in reversed(drives) if d.start < row["start_ms"]), None)
    row["drive_after"] = None if end is None else next((d.id for d in drives if d.start >= end), None)
    row["cost_breakdown"] = row.pop("_breakdown")
    gaps = [{"start_ms": a, "end_ms": b, "kind": k} for a, b, k in c.gaps]
    if c.cut_ms is not None:
        gaps.append({"start_ms": c.cut_ms, "end_ms": None, "kind": "unknown"})
    row["gaps"] = gaps
    row["manual_cost"] = req.store.costs.get(c.id)
    kept = c.figures(req.now if in_progress(c, req.now) else None)["grid"]
    row["energy_grid_kept_kwh"] = r(kept, 3)
    row["invoices"] = invoices.refs(req.app, c.id, row["manual_cost"] is not None)
    row["wall_connector"] = None if is_estimate(c) else \
        wall_connector.wall_of_charge(req.app, req.car, c, row, req.now)
    if req.method == "GET":
        row.update(_place_price(req, row))
    return row


def _curve(req, c):
    fields = req.list_param("fields", CURVE_FIELDS) or ["power_kw", "soc_pct", "volts_v", "amps_a", "battery_c"]
    end = min(req.now, c.data_end)
    span = max(1000, end - c.start)
    max_points = req.int_param("max_points", 4000, 2, 100000)
    step = 1000 if c.source == "can" else 30_000
    while span / step > max_points:
        step *= 2
    t_ms, cols = [], {f: [] for f in fields}
    t = c.start
    while t <= end:
        v = c.curve(t)
        t_ms.append(t)
        for f in fields:
            cols[f].append(None if v is None else v.get(f))
        t += step
    if is_estimate(c):  # nothing was logged: no curve
        return {"charge": c.id, "kind": None if c.few else c.ckind, "t_ms": [], "values": {f: [] for f in fields},
                "step_ms": step}
    return {"charge": c.id, "kind": c.ckind, "t_ms": t_ms, "values": cols, "step_ms": step}


def get_curve(req):
    _, c = _charge(req)
    return {"car": req.car, "time_zone": req.tz(), **_curve(req, c)}


def get_curves(req):
    """The curves of the newest charges that reach into the period, newest first (as many as `last`)."""
    a, b = req.period()
    last = req.int_param("last", 10, 1, 20)
    h = req.history()

    def reaches(c):
        if in_progress(c, req.now):  # (one the history has no row of yet, --provisional, has no curve)
            return not req.app.cfg.provisional
        return c.data_end > a

    # (a slow one may have begun days before the period)
    rows = [c for c in _charges_of(req, h, a - 7 * DAY, b) if reaches(c)] if h else []
    rows.sort(key=lambda c: c.start, reverse=True)
    items = [{"charge": c.id, "curve": _curve(req, c)} for c in rows[:last]]
    return {"car": req.car, "time_zone": req.tz(), "items": items}


def put_cost(req):
    _, c = _charge(req)
    body = req.json()
    bad, rule = {}, {}
    for k in body:
        if k not in ("mode", "amount", "currency", "energy_basis", "kwh_billed"):
            bad[k] = "Unknown field."
    for k in ("mode", "amount", "currency"):
        if k not in body:
            bad[k] = "Required."
    if "amount" in body and (isinstance(body["amount"], bool) or not isinstance(body["amount"], (int, float))):
        bad["amount"] = "Must be a number."
    paid = body.get("kwh_billed")
    if paid is not None and (isinstance(paid, bool) or not isinstance(paid, (int, float))):
        bad["kwh_billed"] = "Must be a number."
    if bad:
        raise bad_input(bad)
    if body["mode"] not in ("total", "per_kwh", "per_minute"):
        rule["mode"] = "Must be total, per_kwh or per_minute."
    elif body["mode"] == "per_minute" and is_estimate(c):
        rule["mode"] = "This charge was not logged, so its minutes are not known. Enter the total."
    if not 0 <= body["amount"] <= 100000:
        rule["amount"] = "Must be between 0 and 100000."
    if body["currency"] not in CURRENCIES:
        rule["currency"] = "A currency code such as USD, CAD or EUR."
    if body.get("energy_basis") not in (None, "grid", "pack"):
        rule["energy_basis"] = "Must be grid or pack."
    elif body.get("energy_basis") and paid is not None:
        rule["energy_basis"] = "Leave this out with kwh_billed: a price per kWh is then over the kWh billed."
    paid = None if paid is None else round(paid, 3)
    if paid is not None and not 0.001 <= paid <= 1000:
        rule["kwh_billed"] = "Must be above 0 and at most 1000."
    if not rule and body["mode"] == "per_kwh" and paid is None:
        # a rate per kWh is over the charge's energy (the grid's with that basis, else the pack's): with none there
        # is nothing to multiply, and a cost of 0.00 would be kept as if it were entered
        now = get_charge(req)
        grid = now.get("energy_grid_kwh") if body.get("energy_basis") != "pack" else None
        if not ((grid if grid is not None else now.get("energy_added_kwh")) or 0) > 0:
            rule["mode"] = "This charge has no energy to price per kWh. Enter the total."
    if rule:
        raise invalid(rule)
    st = req.store
    with st.lock:
        st.costs[c.id] = {"mode": body["mode"], "amount": float(body["amount"]), "currency": body["currency"],
                          "energy_basis": "billed" if paid is not None else body.get("energy_basis"),
                          "kwh_billed": paid}
    st.record(req.account, "charge-cost-entered", f"charge:{req.car}:{c.id}",
              f"Entered a cost for a charge of {st.car_meta(req.car)['name']}: {body['amount']} {body['currency']} ({body['mode']}).", car=req.car)
    return get_charge(req)


def put_charger_type(req):
    _, c = _charge(req)
    if is_estimate(c):
        raise not_found("no_such_charge", "There is no such charge for this car.")
    body = req.json()
    if any(k != "type" for k in body):
        raise bad_input({k: "Unknown field." for k in body if k != "type"})
    kind = body.get("type")
    if kind is not None and not isinstance(kind, str):
        raise bad_input({"type": "Must be text."})
    if kind is not None and kind not in CHARGER_TYPES:
        raise invalid({"type": "Must be supercharger, service_center, destination, home, work, other or null."})
    st = req.store
    with st.lock:
        st.charger_types.pop(c.id, None)
        if kind:
            st.charger_types[c.id] = kind
    name = st.car_meta(req.car)["name"]
    st.record(req.account, "charger-type-set", f"charge:{req.car}:{c.id}",
              f"Set the kind of charger of a charge of {name}: {kind.replace('_', ' ')}." if kind else
              f"Took off the kind of charger set on a charge of {name}; it is told by itself again.", car=req.car)
    return get_charge(req)


def delete_cost(req):
    h, c = _charge(req)
    st = req.store
    with st.lock:
        st.costs.pop(c.id, None)
    st.record(req.account, "charge-cost-removed", f"charge:{req.car}:{c.id}",
              f"Removed the entered cost of a charge of {st.car_meta(req.car)['name']}; the place price applies.", car=req.car)
    return get_charge(req)


# ------------------------------------------------------------------ stats


def _band(soc):
    b = min(9, int(soc // 10))
    return f"{b * 10}-{b * 10 + 10}"


def _end_band(soc):
    """The band a charge ended in, closed at its top: 80 % is in 70-80 (only more than 80 % is above it)."""
    b = max(0, min(9, int(-(-soc // 10)) - 1))
    return f"{b * 10}-{b * 10 + 10}"


def _stats_rows(req):
    car_ids = req.cars() if "car" not in req.params else [req.car]
    a, b = req.period()
    places = _place_ids(req)
    min_dur = req.float_param("min_duration_min", None, 0, 1e6)
    logged = req.enum("not_logged", ("yes", "no"))
    rows = []
    for cid in car_ids:
        h = req.ds.history(cid)
        if h is None:
            continue
        for c in _charges_of(req, h, a, b, estimates=logged != "no"):
            if logged == "yes" and not is_estimate(c):
                continue
            if places and piece_pid(req.app, c) not in places:
                continue
            x = cached_charge_row(req, h, c)
            if _short(x, min_dur):
                continue
            x["_tz"] = req.day_tz(h.car.id)
            rows.append(x)
    return car_ids, a, b, rows


def charging_stats(req):
    car_ids, a, b, every = _stats_rows(req)
    by_kind = {k: {"kwh": 0.0, "ms": 0} for k in ("ac", "dc", "unknown")}
    for x in every:
        k = by_kind[x["kind"] if x["kind"] in by_kind else "unknown"]
        k["kwh"] += x["energy_added_kwh"] or 0
        k["ms"] += x["charging_ms"] or 0
    for k in by_kind.values():
        k["kwh"] = r(k["kwh"], 3)
    t = totals(every)
    # an estimated charge has energy and a cost, but no time: it is in no price per kWh, hour, band or run
    rows = [x for x in every if not x["flags"]["not_logged"]]

    def ppk(sel):
        priced = [x for x in sel if x["cost"] and x["price_per_kwh"]]
        cur = {}
        for x in priced:
            e = cur.setdefault(x["cost"]["currency"], [0.0, 0.0])
            basis = x["price_per_kwh"]["basis"]
            basis_kwh = (invoices.billed_kwh(req.app, x["id"]) if basis.startswith("billed") else
                         x["energy_grid_kwh"] if basis == "grid" else (x["dc_inlet_kwh"] or x["energy_added_kwh"]))
            e[0] += x["cost"]["amount"]
            e[1] += basis_kwh or 0
        return [{"currency": k, "value": round(v[0] / v[1], 4) if v[1] else None} for k, v in sorted(cur.items())]

    sc = {}
    for x in rows:
        # the charges priced by a Supercharger invoice
        if x["cost"] and x["cost"]["source"] in ("tesla_invoice", "teslafi"):
            sc[x["cost"]["currency"]] = sc.get(x["cost"]["currency"], 0.0) + x["cost"]["amount"]
    # cost per 100 km: money spent over distance driven in the period
    dist = 0.0
    for cid in car_ids:
        h = req.ds.history(cid)
        if h is None:
            continue
        for d in h.drives:
            if a <= d.start < min(b, req.now) and h.shown(d):
                dist += d.figures(req.now if in_progress(d, req.now) else None)["dist_km"]
    heat_s = [[0] * 24 for _ in range(7)]
    heat_e = [[0] * 24 for _ in range(7)]
    sb, eb = {}, {}
    for x in rows:
        ls = local_dt(x["start_ms"], x["_tz"])
        heat_s[ls.weekday()][ls.hour] += 1
        if x["end_ms"]:
            le = local_dt(x["end_ms"], x["_tz"])
            heat_e[le.weekday()][le.hour] += 1
        sb[_band(x["start_soc_pct"])] = sb.get(_band(x["start_soc_pct"]), 0) + 1
        eb[_end_band(x["end_soc_pct"])] = eb.get(_end_band(x["end_soc_pct"]), 0) + 1
    bands = [f"{i * 10}-{i * 10 + 10}" for i in range(10)]
    runs = []
    cur = None
    for x in sorted(rows, key=lambda z: (z["car"], z["start_ms"])):
        if cur and cur["car"] == x["car"] and x["start_ms"] - cur["_last_end"] < DAY:
            cur["charges"] += 1
            cur["min_start_soc_pct"] = min(cur["min_start_soc_pct"], x["start_soc_pct"])
            cur["max_end_soc_pct"] = max(cur["max_end_soc_pct"], x["end_soc_pct"])
            cur["_last_end"] = x["end_ms"] or req.now
        else:
            cur = {"car": x["car"], "charges": 1, "start_ms": x["start_ms"], "min_start_soc_pct": x["start_soc_pct"],
                   "max_end_soc_pct": x["end_soc_pct"], "_last_end": x["end_ms"] or req.now}
            runs.append(cur)
    runs = [z for z in runs if z["charges"] > 1]
    n = len(rows) or 1
    out = {
        "cars": car_ids, "count": len(every), "energy_added_kwh": t["energy_added_kwh"], "by_kind": by_kind,
        "cost_by_currency": t["cost_by_currency"], **not_logged_part(every),
        "price_per_kwh": {"all": ppk(rows), "ac": ppk([x for x in rows if x["kind"] == "ac"]),
                          "dc": ppk([x for x in rows if x["kind"] == "dc"]), "basis": "the energy billed (Supercharger invoices, or as entered), else grid energy where measured (AC), else the energy into the pack",
                          "priced": sum(1 for x in rows if x["cost"])},
        "supercharger_cost": [{"currency": k, "amount": round(v, 2)} for k, v in sorted(sc.items())],
        "cost_per_100km": {"value": [{"currency": c["currency"], "amount": round(c["amount"] / dist * 100, 2)}
                                     for c in t["cost_by_currency"]] if dist > 1 else [],
                           "method": "cost of the charges in the period over the distance driven in it",
                           "distance_km": r(dist, 1)},
        "start_bands": [{"band": bd, "count": sb.get(bd, 0)} for bd in bands],
        "end_bands": [{"band": bd, "count": eb.get(bd, 0)} for bd in bands],
        "heatmap": {"start": heat_s, "end": heat_e, "rows": "weekday, Monday first", "columns": "hour, local time"},
        "runs": [{k: v for k, v in z.items() if not k.startswith("_")} for z in runs],
        "share_above_80_pct": r(100 * sum(1 for x in rows if x["end_soc_pct"] > 80) / n, 1) if rows else None,
        "share_below_20_pct": r(100 * sum(1 for x in rows if x["start_soc_pct"] < 20) / n, 1) if rows else None,
    }
    return out


def charging_places(req):
    car_ids, a, b, rows = _stats_rows(req)
    sort = req.enum("sort", ("energy", "cost", "sessions"), "energy")
    groups = {}
    for x in rows:
        pid = (x["place"] or {}).get("id")
        key = pid or f"addr:{x['address']['short']}"
        g = groups.setdefault(key, {"place": pid, "label": (x["place"] or {}).get("name") or x["address"]["short"],
                                    "lat": x["position"]["lat"], "lon": x["position"]["lon"], "sessions": 0,
                                    "energy_added_kwh": 0.0, "_cost": {}, "_priced": 0.0, "_basis_kwh": 0.0,
                                    "cars": set(), "_key": key, "_rows": []})
        g["sessions"] += 1
        g["_rows"].append(x)
        g["energy_added_kwh"] += x["energy_added_kwh"] or 0
        g["cars"].add(x["car"])
        if x["cost"]:
            g["_cost"][x["cost"]["currency"]] = g["_cost"].get(x["cost"]["currency"], 0.0) + x["cost"]["amount"]
        if x["cost"] and not x["flags"]["not_logged"]:  # (an estimate is in no price per kWh)
            g["_priced"] += x["cost"]["amount"]
            billed = (invoices.billed_kwh(req.app, x["id"])
                      if (x["price_per_kwh"] or {}).get("basis", "").startswith("billed") else None)
            g["_basis_kwh"] += billed or x["energy_grid_kwh"] or x["dc_inlet_kwh"] or x["energy_added_kwh"] or 0
    out = []
    for g in groups.values():
        pl = place_obj(req.app, g["place"])
        cbc = [{"currency": k, "amount": round(v, 2)} for k, v in sorted(g["_cost"].items())]
        total = sum(v for v in g["_cost"].values())
        out.append({"place": g["place"], "label": g["label"], "lat": g["lat"], "lon": g["lon"],
                    "sessions": g["sessions"], "energy_added_kwh": r(g["energy_added_kwh"], 3),
                    "cost_by_currency": cbc, **not_logged_part(g["_rows"]),
                    "price_per_kwh": round(g["_priced"] / g["_basis_kwh"], 4) if g["_basis_kwh"] and len(cbc) == 1 else None,
                    "place_price": placing.price_on(pl, req.now), "price_source": placing.source_on(pl, req.now),
                    "cars": sorted(g["cars"], key=lambda c: int(c[1:])), "_total": total, "_key": g["_key"]})
    # the group key last: two places may share a name and a figure, and a page must not skip one of them
    keyf = {"energy": lambda g: (g["energy_added_kwh"], g["label"], g["_key"]),
            "cost": lambda g: (g["_total"], g["label"], g["_key"]),
            "sessions": lambda g: (g["sessions"], g["label"], g["_key"])}[sort]
    items, nxt = page(req, out, key=keyf, reverse=True)
    return {"cars": car_ids, "items": items, "next": nxt}


DC_SESSIONS_MAX = 200


def dc_curve(req):
    h = req.history()
    a, b = req.period()
    places = _place_ids(req)
    # the page's period while the curve shows all time: its sessions are sent too, and counted
    ma = req.int_param("mark_from_ms", None, 0, MAX_MS)
    mb = req.int_param("mark_to_ms", None, 0, MAX_MS)
    if ma is not None and mb is not None and ma >= mb:
        raise bad_input({"mark_to_ms": "Must be after mark_from_ms."})
    marking = ma is not None or mb is not None
    # without from_ms and to_ms: all of the car's history (the Charges page's curve shows all time)
    out = {"car": req.car, "time_zone": req.tz(), "median": [], "sessions": [], "total": 0, "since_ms": None,
           "in_period_total": 0 if marking else None}
    if h is None:
        return out
    by_soc = {}
    matching = [c for c in _charges_of(req, h, a, b)
                if c.ckind == "dc" and not (places and piece_pid(req.app, c) not in places)]
    matching.sort(key=lambda c: c.start, reverse=True)
    out["total"] = len(matching)
    out["since_ms"] = matching[-1].start if matching else None
    # newest first: every session goes into the median; the newest 200 are sent, and as many more of the mark's
    extra = 0
    for i, c in enumerate(matching):
        in_mark = marking and (ma is None or c.start >= ma) and (mb is None or c.start < mb)
        if in_mark:
            out["in_period_total"] += 1
        pts = []
        last = None
        end = min(req.now, c.data_end)
        t = c.start + 30_000
        while t <= end:
            v = c.curve(t)
            if v is not None and v["power_kw"] > 0.05:  # (readings without power do not count, as on the real server)
                s = int(v["soc_pct"])
                if s != last:
                    pts.append({"soc_pct": s, "power_kw": v["power_kw"], "battery_c": v["battery_c"]})
                    by_soc.setdefault(s, []).append(v["power_kw"])
                    last = s
            t += 5000
        if i >= DC_SESSIONS_MAX:
            if not in_mark or extra >= DC_SESSIONS_MAX:
                continue
            extra += 1
        pl = place_obj(req.app, piece_pid(req.app, c))
        out["sessions"].append({"charge": c.id, "label": pl["name"] if pl else "Fast charger", "start_ms": c.start,
                                "points": pts})
    out["sessions"].reverse()
    out["median"] = [{"soc_pct": s, "power_kw": r(median(v), 1)} for s, v in sorted(by_soc.items())]
    return out


def register(router):
    router.add("/api/v1/charges", GET=list_all)
    router.add("/api/v1/cars/{car}/charges", GET=list_car)
    router.add("/api/v1/cars/{car}/charges/{charge}", GET=get_charge)
    router.add("/api/v1/cars/{car}/charges/{charge}/curve", GET=get_curve)
    router.add("/api/v1/cars/{car}/charges/{charge}/charger-type", PUT=put_charger_type, admin=("PUT",))
    router.add("/api/v1/cars/{car}/charges/{charge}/cost", PUT=put_cost, DELETE=delete_cost, admin=("PUT", "DELETE"))
    router.add("/api/v1/charging-stats", GET=charging_stats)
    router.add("/api/v1/cars/{car}/charging-stats", GET=charging_stats)
    router.add("/api/v1/charging-stats/places", GET=charging_places)
    router.add("/api/v1/cars/{car}/charging-stats/curves", GET=get_curves)
    router.add("/api/v1/cars/{car}/charging-stats/dc-curve", GET=dc_curve)

