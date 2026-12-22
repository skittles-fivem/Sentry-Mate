"""The Tesla Wall Connector (Gen 3) input (docs/ui-api.md, "Integrations: Wall Connector"): read-only, over the
connector's own local HTTP API (four GETs: /api/1/vitals, /lifetime, /version, /wifi_status). Admins only.

Everything is made up and in memory: no connection is made. The connectors:

  wc1 "Garage"     192.0.2.50  reads fine; it is the connector of car c2 at the place "Work garage" (p31), so the
                   live AC charge of c2 shows on it (its amps, volts and energy come from that charge's curve)
  wc2 "Driveway"   192.0.2.51  reads fine; car c1's connector at home (p1); idle unless c1 charges there
  wc3 "Old garage" 192.0.2.52  answers 404 (`no_api`: a Gen 2 Wall Connector has no API)

A host plays a connector in a test (POST .../test and POST .../wall-connectors): `192.0.2.99` is a Gen 2 (`no_api`),
`192.0.2.98` never answers (`timeout`), `192.0.2.97` refuses the connection (`connect`), a public address such as
`8.8.8.8` is `not_local`, a name ending in `.invalid` is `no_host`; anything else on the local network answers as a
Gen 3 with made-up firmware and part number and a serial number like WC-TEST-0001 (never a real one).

Adding, changing (PATCH) and removing ask for the admin's own password again (`confirm_password`, and the two-step
`code`) like the TeslaFi section; a test takes the admin session alone and stores nothing. No answer holds a
password or a token: the connector has none.

Helpers for the other resources (all take `app` and the virtual time): `live_of_car` (the car's `/now`),
`wall_of_charge` (a charge's detail), `notices`, `network_rows`, `rows_for_overview`. In tests `trouble()` puts a
connector in a state (unreachable, no_api, an alert, a thermal foldback, a hot handle) and `clear()` ends it.
"""

from __future__ import annotations

import ipaddress
import re

from .. import placing
from ..errors import bad_input, conflict, invalid, not_allowed, not_found
from ..rows import in_progress, place_obj
from ..util import DAY, HOUR, MIN, h01, r
from .tesla import _only, _str, reconfirm

MAX = 16
READS = ["/api/1/vitals", "/api/1/lifetime", "/api/1/version", "/api/1/wifi_status"]
PACE = {"active_s": 5, "idle_s": 60}
RING = 120
HANDLE_HOT_C = 55
HOST_RX = re.compile(r"[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?")
STATES = ("checking", "ok", "paused", "no_api", "unreachable", "error")

ERRORS = {
    "no_api": "It answered, but it has no Wall Connector API (404). A Gen 2 Wall Connector has none: only a Gen 3 "
              "Wall Connector can be read.",
    "not_local": "That address is not on your local network: the server reads a Wall Connector on the local network "
                 "only.",
    "timeout": "It did not answer in time.",
    "connect": "The connection was refused or the address cannot be reached.",
    "no_host": "That name did not resolve to an address.",
}


# ------------------------------------------------------------------ seed


def seed(st, now):
    st.wallconnectors = {
        "items": {
            "wc1": _new("wc1", "Garage", "192.0.2.50", ["c2"], "p31", now - 90 * DAY, "WC-TEST-0001", version=3),
            "wc2": _new("wc2", "Driveway", "192.0.2.51", ["c1"], "p1", now - 120 * DAY, "WC-TEST-0002", version=2),
            "wc3": _new("wc3", "Old garage", "192.0.2.52", [], None, now - 3 * DAY, None, version=1, sim="no_api"),
        },
        "next": 4,
    }


def _new(wid, name, host, cars, place, added, serial, version=1, sim="ok"):
    ok = sim == "ok"
    return {
        "id": wid, "name": name, "host": host, "cars": list(cars), "place": place, "paused": False, "version": version,
        "added_ms": added, "sim": sim, "serial_number": serial, "alerts": [], "foldbacks": 0, "handle_c": None,
        "firmware_version": "24.12.3" if ok else None, "part_number": "1529455-02-D" if ok else None,
        "failing_since_ms": None if ok else added, "errors_extra": 0,
    }


def _t(app_or_req):
    return (app_or_req.store if hasattr(app_or_req, "store") else app_or_req).wallconnectors


# ------------------------------------------------------------------ what a host plays


def _host(v):
    if not isinstance(v, str) or not v.strip():
        raise invalid({"host": "Must be an IP address or a host name on your network (no http://, port or path)."})
    h = v.strip().rstrip(".").lower()
    ok = False
    try:
        ipaddress.ip_address(h)
        ok = True
    except ValueError:
        ok = bool(HOST_RX.fullmatch(h)) and ".." not in h
    if not ok:
        raise invalid({"host": "Must be an IP address or a host name on your network (no http://, port or path)."})
    return h


def _answer(host):
    """What a host answers to /api/1/version: ("ok", identity) or (error code, None)."""
    try:
        ip = ipaddress.ip_address(host)
        local = ip.is_private or ip.is_link_local or ip.is_loopback
    except ValueError:
        if host.endswith(".invalid"):
            return "no_host", None
        local = "." not in host or host.endswith((".local", ".lan", ".home", ".home.arpa", ".internal"))
    if not local:
        return "not_local", None
    if host.endswith(".99"):
        return "no_api", None
    if host.endswith(".98"):
        return "timeout", None
    if host.endswith(".97"):
        return "connect", None
    n = int(h01("wc-host", host) * 8999) + 1000
    return "ok", {"firmware_version": "24.12.3", "part_number": "1529455-02-D", "serial_number": f"WC-TEST-{n}"}


def _err(code, at):
    return {"code": code, "message": ERRORS[code], "at_ms": at}


# ------------------------------------------------------------------ what a connector shows now


def _cars_of(app, wc):
    return wc["cars"] or [c for c in app.ds.car_ids_featured() if not app.store.car_meta(c).get("sold")]


def _active(wc):
    return not wc["paused"] and wc["sim"] == "ok"


def _charging(app, wc, now):
    """(car id, charge) of the AC charge under way at the connector now, or None."""
    if not _active(wc):
        return None
    for car in _cars_of(app, wc):
        h = app.ds.history(car)
        if h is None:
            continue
        seg = h.seg_at(now)
        if seg is None or seg.kind != "charge" or getattr(seg, "ckind", None) != "ac" or seg.source == "teslamate":
            continue
        if not in_progress(seg, now) or seg.start < wc["added_ms"]:
            continue
        if wc["place"] and placing.piece_pid(app, seg) != wc["place"]:
            continue
        return car, seg
    return None


def _fits(app, wc, car, seg):
    """Whether an AC charge of `car` was at this connector (after it was added)."""
    if getattr(seg, "ckind", None) != "ac" or seg.source == "teslamate" or seg.start < wc["added_ms"]:
        return False
    if wc["cars"] and car not in wc["cars"]:
        return False
    # a connector without a place matches no charge (it could be anywhere)
    return bool(wc["place"]) and placing.piece_pid(app, seg) == wc["place"]


def _state(wc):
    if wc["paused"]:
        return "paused"
    return wc["sim"]  # ok | no_api | unreachable | error


def _pace(app, wc, now):
    return PACE["active_s"] if _charging(app, wc, now) else PACE["idle_s"]


def _last_contact(app, wc, now):
    st = _state(wc)
    if st == "paused":
        return now - 6 * HOUR
    if st in ("no_api", "unreachable", "error"):
        return now - now % (60 * 1000) if st == "no_api" else wc["added_ms"]
    step = _pace(app, wc, now) * 1000
    return now - now % step


def _contact(app, wc, now):
    """When it last answered, None when it never did: as the server, where only a good read of the vitals counts."""
    if wc["sim"] == "unreachable":
        return None
    if wc["sim"] != "ok":
        return wc["failing_since_ms"] if wc["firmware_version"] else None
    return _last_contact(app, wc, now)


def _session_of(app, car, seg, now, wc):
    live = in_progress(seg, now)
    f = seg.figures(now if live else None)
    end = min(now, seg.data_end)
    cur = seg.amps_ac
    n = int(seg.id) if str(seg.id).isdigit() else 0
    peak = min(cur, 32.0) if cur else None
    return {
        "id": str(seg.id), "start_ms": seg.start, "end_ms": None if live else seg.data_end, "last_ms": end,
        "energy_kwh": r(f["grid"], 3), "energy_source": "summed" if n % 7 == 0 else "connector",
        "current_peak_a": r(peak, 1), "current_avg_a": r(peak * 0.96, 1) if peak else None,
        "voltage_avg_v": r(seg.volts_ac, 1), "phases": seg.phases,
        "handle_temp_max_c": r(30 + 3.5 * h01("wc-handle", seg.id), 1), "pcba_temp_max_c": r(40 + 4 * h01("wc-pcba", seg.id), 1),
        "charged": True,
    }


def _matching(app, wc, now):
    """Every finished or running AC charge at the connector, newest first: [(car, seg)]."""
    out = []
    for car in _cars_of(app, wc):
        h = app.ds.history(car)
        if h is None:
            continue
        for seg in h.charges:
            if seg.start <= now and _fits(app, wc, car, seg) and h.shown(seg):
                out.append((car, seg))
    out.sort(key=lambda x: (x[1].start, str(x[1].id)), reverse=True)
    return out


def _vitals(app, wc, now, hit):
    if not _active(wc):
        return None
    at = _last_contact(app, wc, now)
    jitter = h01("wc-v", wc["id"], now // 5000)
    handle = wc["handle_c"]
    if hit is None:
        return {"contactor_closed": False, "vehicle_connected": False, "current_a": 0.0, "voltage_v": r(240.6 + jitter, 1),
                "phases": None, "power_kw": 0.0, "grid_hz": r(59.97 + 0.06 * jitter, 2), "session_energy_kwh": None,
                "session_s": None, "handle_temp_c": handle if handle is not None else r(22.5 + 0.5 * jitter, 1),
                "pcba_temp_c": r(27 + jitter, 1), "mcu_temp_c": r(30 + jitter, 1), "evse_state": 1,
                "uptime_s": int((now - wc["added_ms"]) / 1000), "at_ms": at}
    car, seg = hit
    c = seg.curve(min(now, seg.data_end)) or {}
    amps = c.get("ac_amps_a") or 0.0
    volts = c.get("ac_volts_v") or seg.volts_ac
    phases = c.get("phases") or seg.phases
    f = seg.figures(now)
    return {"contactor_closed": True, "vehicle_connected": True, "current_a": amps, "voltage_v": volts,
            "phases": phases, "power_kw": r(amps * volts * (3 if phases == 3 else 1) / 1000, 2),
            "grid_hz": r(59.98 + 0.05 * jitter, 2), "session_energy_kwh": r(f["grid"], 3),
            "session_s": int((now - seg.start) / 1000),
            "handle_temp_c": handle if handle is not None else r(28 + 5 * amps / 32 + 0.4 * jitter, 1),
            "pcba_temp_c": r(37 + 6 * amps / 32 + jitter, 1), "mcu_temp_c": r(35 + 3 * amps / 32 + jitter, 1),
            "evse_state": 11, "uptime_s": int((now - wc["added_ms"]) / 1000), "at_ms": at}


def _lifetime(app, wc, now):
    if not _active(wc):
        return None
    days = (now - wc["added_ms"]) / DAY
    seed_n = int(h01("wc-life", wc["id"]) * 40)
    starts = 300 + seed_n + int(days * 0.9)
    return {"energy_kwh": r(2400 + seed_n * 20 + days * 11.5, 1), "charge_starts": starts,
            "contactor_cycles": starts + 3, "contactor_cycles_loaded": 12 + seed_n // 4,
            "connector_cycles": starts // 2 + 40, "thermal_foldbacks": wc["foldbacks"],
            "alert_count": 3 if wc["id"] == "wc2" else 0, "avg_startup_temp_c": 21.5,
            "uptime_s": int((now - wc["added_ms"]) / 1000), "charging_time_s": int(days * 3600 * 2.4),
            "at_ms": now - now % (5 * MIN)}


def _wifi(wc, now):
    if not _active(wc):
        return None
    k = h01("wc-wifi", wc["id"])
    pct = int(58 + 30 * k)
    return {"ssid": "HomeNet-TEST", "signal_strength_pct": pct, "rssi_dbm": -90 + int(pct * 0.45),
            "snr_db": 18 + int(15 * k), "connected": True, "internet": True, "at_ms": now - now % MIN}


def view(app, wc, now):
    st = _state(wc)
    hit = _charging(app, wc, now)
    active = _active(wc)
    pace = _pace(app, wc, now) if active else (PACE["idle_s"] if st != "paused" else 0)
    last = _last_contact(app, wc, now)
    err = None
    if st in ("no_api", "unreachable", "error"):
        code = {"no_api": "no_api", "unreachable": "timeout", "error": "connect"}[st]
        err = _err(code, wc["failing_since_ms"] or now - MIN)
    reads = int(max(0, now - wc["added_ms"]) / 1000 / (PACE["idle_s"] if not hit else 60)) if st != "paused" else 0
    sess = None
    if active:
        if hit:
            sess = _session_of(app, hit[0], hit[1], now, wc)
        else:
            m = _matching(app, wc, now)
            sess = _session_of(app, m[0][0], m[0][1], now, wc) if m else None
    return {
        "id": wc["id"], "name": wc["name"], "host": wc["host"], "cars": list(wc["cars"]), "place": wc["place"],
        "paused": wc["paused"], "version": wc["version"], "added_ms": wc["added_ms"],
        "firmware_version": wc["firmware_version"], "part_number": wc["part_number"],
        "serial_number": wc["serial_number"],
        "status": {"state": st, "last_contact_ms": _contact(app, wc, now), "last_error": err,
                   "failing_since_ms": wc["failing_since_ms"] if st in ("no_api", "unreachable", "error") else None,
                   "next_ms": last + pace * 1000 if pace and st != "paused" else None, "pace_s": pace or None,
                   "reads": reads, "errors": 3 + wc["errors_extra"] + (reads if st in ("no_api", "unreachable") else 0)},
        "wifi": _wifi(wc, now), "vitals": _vitals(app, wc, now, hit), "session": sess,
        "lifetime": _lifetime(app, wc, now), "alerts": list(wc["alerts"]) if active else [],
    }


# ------------------------------------------------------------------ the routes


def _one(req):
    wc = _t(req)["items"].get(req.params["id"])
    if wc is None:
        raise not_found("no_such_wall_connector", "There is no such Wall Connector.")
    return wc


EVERY_CAR = "Only an admin who sees every car can add, change or remove a Wall Connector: it may charge any car."


def admin_sees(req, wc):
    """As the server: an admin of some cars reads a connector here only when it names cars, all of them theirs."""
    if req.account["cars"] == "all":
        return True
    return bool(wc["cars"]) and all(req.store.sees(req.account, c) for c in wc["cars"])


def _seen(req):
    wc = _one(req)
    if not admin_sees(req, wc):
        raise not_found("no_such_wall_connector", "There is no such Wall Connector.")
    return wc


def _every_car(req):
    if req.account["cars"] != "all":
        raise not_allowed(EVERY_CAR)


def list_all(req):
    items = [view(req.app, wc, req.now) for wc in _t(req)["items"].values() if admin_sees(req, wc)]
    return {"items": items, "max": MAX, "reads": list(READS), "pace": dict(PACE)}


def get_one(req):
    return view(req.app, _seen(req), req.now)


def _name(body, required=False):
    v = _str(body, "name")
    if v is None:
        if required:
            raise invalid({"name": "Required."})
        return None
    if not v.strip():
        raise invalid({"name": "Must not be empty."})
    if len(v.strip()) > 64:
        raise invalid({"name": "At most 64 characters."})
    return v.strip()


def _cars(req, body):
    """Absent: `...`; else a list of car ids (empty: whichever car charges there)."""
    if "cars" not in body:
        return ...
    v = body["cars"]
    if v is None:
        return []
    if not isinstance(v, list) or not all(isinstance(x, str) for x in v):
        raise bad_input({"cars": "Must be a list of car ids."})
    bad = [c for c in v if not req.ds.exists(c) or not req.store.sees(req.account, c)]
    if bad:
        raise invalid({"cars": "No such car: " + ", ".join(bad[:5]) + "."})
    return list(dict.fromkeys(v))


def _place(req, body):
    """Absent: `...`; else a place id or None."""
    if "place" not in body:
        return ...
    v = body["place"]
    if v is None:
        return None
    if not isinstance(v, str) or place_obj(req.app, v) is None:
        raise invalid({"place": "No such place."})
    return v


def _check(req, version):
    """The version the change was based on (`409 stale_version` when it is not the connector's now)."""
    req.version_check(version)


def add(req):
    body = req.json()
    _only(body, ("name", "host", "cars", "place", "confirm_password", "code"))
    _every_car(req)
    name = _name(body, required=True)
    host = _host(body.get("host"))
    cars = _cars(req, body)
    place = _place(req, body)
    reconfirm(req, body)
    t = _t(req)
    st = req.store
    with st.lock:
        if len(t["items"]) >= MAX:
            raise invalid({"host": "There are as many Wall Connectors as can be added."})
        if any(w["host"] == host for w in t["items"].values()):
            raise conflict("host_taken", "A Wall Connector at that address is added already.")
        code, ident = _answer(host)
        wid = f"wc{t['next']}"
        t["next"] += 1
        sim = "ok" if code == "ok" else code if code == "no_api" else "unreachable"
        wc = _new(wid, name, host, [] if cars is ... else cars, None if place is ... else place, req.now,
                  (ident or {}).get("serial_number"), sim=sim)
        if ident:
            wc.update(firmware_version=ident["firmware_version"], part_number=ident["part_number"])
        if sim != "ok":
            wc["failing_since_ms"] = req.now
        t["items"][wid] = wc
        st.rev += 1
    st.record(req.account, "wall-connector-added", f"wall-connector:{wid}",
              f"Added the Wall Connector {name} at {host}.")
    return dict(view(req.app, wc, req.now), _created=True)


def patch(req):
    body = req.json()
    _only(body, ("version", "name", "host", "cars", "place", "paused", "confirm_password", "code"))
    wc = _seen(req)
    _every_car(req)
    name = _name(body)
    host = _host(body["host"]) if "host" in body else None
    cars = _cars(req, body)
    place = _place(req, body)
    paused = body.get("paused")
    if paused is not None and not isinstance(paused, bool):
        raise bad_input({"paused": "Must be true or false."})
    reconfirm(req, body)
    st = req.store
    with st.lock:
        _check(req, wc["version"])
        t = _t(req)
        if host is not None and any(w["host"] == host and w["id"] != wc["id"] for w in t["items"].values()):
            raise conflict("host_taken", "A Wall Connector at that address is added already.")
        target = f"wall-connector:{wc['id']}"
        what, changed = [], False
        if paused is not None and paused != wc["paused"]:
            wc["paused"] = paused
            changed = True
            if paused:
                st.record(req.account, "wall-connector-paused", target,
                          f"Paused the Wall Connector {wc['name']}: it is not read.")
            else:
                st.record(req.account, "wall-connector-resumed", target, f"Resumed the Wall Connector {wc['name']}.")
        if name is not None and name != wc["name"]:
            what.append(f"renamed it from {wc['name']}")
            wc["name"] = name
        if host is not None and host != wc["host"]:
            what.append(f"moved it from {wc['host']} to {host}")
            wc["host"] = host
            code, ident = _answer(host)
            wc["sim"] = "ok" if code == "ok" else "no_api" if code == "no_api" else "unreachable"
            if ident:
                wc.update(firmware_version=ident["firmware_version"], part_number=ident["part_number"],
                          serial_number=ident["serial_number"], failing_since_ms=None)
            else:
                wc["failing_since_ms"] = req.now
        if cars is not ... and cars != wc["cars"]:
            what.append("set its cars to " + (", ".join(cars) if cars else "whichever car charges there"))
            wc["cars"] = cars
        if place is not ... and place != wc["place"]:
            what.append("set its place to " + (place or "none"))
            wc["place"] = place
        if what:
            changed = True
            st.record(req.account, "wall-connector-changed", target,
                      f"Changed the Wall Connector {wc['name']}: {', '.join(what)}.")
        if changed:
            wc["version"] += 1
            st.rev += 1
    return view(req.app, wc, req.now)


def delete(req):
    body = req.json(required=False)
    _only(body, ("version", "confirm_password", "code"))
    wc = _seen(req)
    _every_car(req)
    reconfirm(req, body)
    st = req.store
    with st.lock:
        if "version" in body:
            _check(req, wc["version"])
        _t(req)["items"].pop(wc["id"], None)
        st.rev += 1
    st.record(req.account, "wall-connector-removed", f"wall-connector:{wc['id']}",
              f"Removed the Wall Connector {wc['name']}: its settings and session log are deleted here.")
    return {"deleted": True}


def test(req):
    body = req.json()
    _only(body, ("host",))
    _every_car(req)
    host = _host(body.get("host"))
    code, ident = _answer(host)
    if code == "ok":
        out = {"ok": True, "host": host, **ident}
        how = "it answered as a Wall Connector"
    else:
        out = {"ok": False, "host": host, "error": {"code": code, "message": ERRORS[code]}}
        how = "it did not answer as one"
    req.store.record(req.account, "wall-connector-tested", None, f"Tested a Wall Connector at {host}: {how}.")
    return out


def readings(req):
    wc = _seen(req)
    now = req.now
    st = _state(wc)
    if st == "paused":
        return {"items": [], "max": RING}
    step = (PACE["active_s"] if _charging(req.app, wc, now) else PACE["idle_s"]) * 1000
    last = now - now % step
    events = []
    k = 0
    while len(events) < RING * 2 and k < RING * 2:
        t = last - k * step
        events.append((t, "vitals"))
        if t % (60_000) < step:
            events.append((t, "wifi_status"))
        if t % (300_000) < step:
            events.append((t, "lifetime"))
        if t % (3_600_000) < step:
            events.append((t, "version"))
        k += 1
    order = {"vitals": 0, "wifi_status": 1, "lifetime": 2, "version": 3}
    events.sort(key=lambda e: (-e[0], order[e[1]]))
    items = []
    for t, kind in events[:RING]:
        took = 18 + int(h01("wc-took", wc["id"], kind, t) * 70)
        if st in ("no_api", "unreachable", "error"):
            code = "no_api" if st == "no_api" else "timeout"
            items.append({"t_ms": t, "read": kind, "ok": False, "error": {"code": code, "message": ERRORS[code]},
                          "took_ms": 5000 if code == "timeout" else took})
            continue
        items.append({"t_ms": t, "read": kind, "ok": True, "took_ms": took, "values": _read_values(app=req.app, wc=wc, kind=kind, t=t)})
    items.reverse()  # oldest first
    return {"items": items, "max": RING}


def _read_values(app, wc, kind, t):
    if kind == "vitals":
        v = _vitals(app, wc, t, _charging(app, wc, t)) or {}
        return {k: v.get(k) for k in ("contactor_closed", "vehicle_connected", "current_a", "voltage_v", "power_kw",
                                       "handle_temp_c", "evse_state")}
    if kind == "lifetime":
        l = _lifetime(app, wc, t) or {}
        return {k: l.get(k) for k in ("energy_kwh", "charge_starts", "thermal_foldbacks", "alert_count")}
    if kind == "wifi_status":
        w = _wifi(wc, t) or {}
        return {k: w.get(k) for k in ("signal_strength_pct", "rssi_dbm", "connected", "internet")}
    return {"firmware_version": wc["firmware_version"], "part_number": wc["part_number"]}


def sessions(req):
    wc = _seen(req)
    limit = req.int_param("limit", 50, 1, 1000)
    m = _matching(req.app, wc, req.now) if _active(wc) or wc["paused"] else []
    items = [_session_of(req.app, car, seg, req.now, wc) for car, seg in m[:limit]]
    return {"items": items, "total": len(m)}


# ------------------------------------------------------------------ for the other resources


def session_one(req):
    """One session with its thinned `points` (the newest 60 sessions only: older ones have none)."""
    wc = _seen(req)
    m = _matching(req.app, wc, req.now)
    for i, (car, seg) in enumerate(m):
        if str(seg.id) != req.params["session"]:
            continue
        out = _session_of(req.app, car, seg, req.now, wc)
        pts = []
        if i < 60:
            end = min(req.now, seg.data_end)
            n = 400
            for k in range(n):
                t = seg.start + (end - seg.start) * k // (n - 1)
                c = seg.curve(t)
                if c is None:
                    continue
                a, v = c["ac_amps_a"] or 0.0, c["ac_volts_v"] or seg.volts_ac
                f = seg.figures(t)
                pts.append({"t_ms": int(t), "current_a": a, "voltage_v": v,
                            "power_kw": r(a * v * (3 if seg.phases == 3 else 1) / 1000, 2),
                            "energy_wh": int((f["grid"] or 0) * 1000), "handle_temp_c": r(28 + 5 * a / 32, 1)})
        out["points"] = pts
        return out
    raise not_found("no_such_session", "There is no such session at this Wall Connector.")


def live_of_car(app, car, now):
    """The `wall_connector` of a car's `/now`: the connector it charges AC at now, or None. As the server: only the
    car charging there (another car's charge is never shown), only a connector with a place."""
    for wc in _t(app)["items"].values():
        if (wc["cars"] and car not in wc["cars"]) or not wc["place"]:
            continue
        hit = _charging(app, wc, now)
        if hit is None or hit[0] != car:
            continue
        v = _vitals(app, wc, now, hit)
        return {"connector": wc["id"], "name": wc["name"], "at_ms": v["at_ms"], "contactor_closed": v["contactor_closed"],
                "vehicle_connected": v["vehicle_connected"], "current_a": v["current_a"], "voltage_v": v["voltage_v"],
                "phases": v["phases"], "power_kw": v["power_kw"], "session_energy_kwh": v["session_energy_kwh"],
                "session_start_ms": hit[1].start, "handle_temp_c": v["handle_temp_c"],
                "source": "Data from the Wall Connector"}
    return None


def wall_of_charge(app, car, seg, row, now):
    """The `wall_connector` of a charge's detail: the connector it charged at and the energy it drew, or None."""
    if seg.kind != "charge":
        return None
    for wc in _t(app)["items"].values():
        if not _fits(app, wc, car, seg):
            continue
        live = in_progress(seg, now)
        f = seg.figures(now if live else None)
        wall = f["grid"]
        if not wall or wall <= 0:
            return None
        added = row.get("energy_added_kwh")
        s = _session_of(app, car, seg, now, wc)
        ppk = (row.get("price_per_kwh") or {}).get("value")
        cost = row.get("cost")
        wall_cost = r(ppk * wall, 2) if ppk is not None and cost else None
        return {"connector": wc["id"], "name": wc["name"], "sessions": [s["id"]], "energy_kwh": r(wall, 3),
                "energy_source": s["energy_source"], "current_peak_a": s["current_peak_a"],
                "current_avg_a": s["current_avg_a"], "voltage_avg_v": s["voltage_avg_v"], "phases": s["phases"],
                "handle_temp_max_c": s["handle_temp_max_c"], "pcba_temp_max_c": s["pcba_temp_max_c"],
                "in_progress": live, "source": "Data from the Wall Connector",
                "efficiency": r(added / wall, 3) if added else None,
                "losses_kwh": r(max(0.0, wall - added), 3) if added else None,
                "cost": wall_cost, "currency": cost["currency"] if wall_cost is not None else None}
    return None


def _problems(app, now):
    """[(connector, kind, value, since_ms, message)] for the notices."""
    out = []
    for wc in _t(app)["items"].values():
        if wc["paused"]:
            continue
        n = wc["name"]
        if wc["sim"] == "no_api":
            out.append((wc, "no_api", None, wc["failing_since_ms"],
                        f"The device at the Wall Connector {n}'s address has no Wall Connector API. A Gen 2 Wall "
                        "Connector has none: only the Gen 3 Wall Connector can be read."))
        elif wc["sim"] in ("unreachable", "error"):
            out.append((wc, "unreachable", "timeout", wc["failing_since_ms"],
                        f"The Wall Connector {n} cannot be read (timeout): check that it is on and on this network, "
                        "and its address. The server tries again by itself."))
        for a in wc["alerts"]:
            out.append((wc, "alert", a, now - 20 * MIN, f"The Wall Connector {n} reports an alert: {a}."))
        if wc["foldbacks"]:
            k = wc["foldbacks"]
            out.append((wc, "thermal_foldback", str(k), None,
                        f"The Wall Connector {n} slowed charging for heat {k} time{'' if k == 1 else 's'} since it "
                        "was added (a thermal foldback). Check the wiring and the handle for heat, or ask an "
                        "electrician."))
        if wc["handle_c"] is not None and wc["handle_c"] > HANDLE_HOT_C:
            out.append((wc, "handle_hot", str(wc["handle_c"]), now - 5 * MIN,
                        f"The Wall Connector {n}'s handle reached {wc['handle_c']} °C (over {HANDLE_HOT_C} °C). "
                        "Check the handle and the car's charge port."))
    return out


def notices(req):
    """For admins who see every car (a connector's troubles say when it charged, whichever car)."""
    out = []
    if req.account is not None and req.account["cars"] != "all":
        return out
    for wc, kind, value, since, msg in _problems(req.app, req.now):
        out.append({"code": f"wall_connector_{kind}", "level": "warning", "message": msg, "since_ms": since,
                    "fix_link": "/settings/integrations#wall-connector",
                    "detail": {"connector": wc["id"], "kind": kind, "value": value}})
    return out


def network_rows(req):
    if req.account is not None and req.account["cars"] != "all":
        return []  # not for an admin of some cars
    return [{"purpose": "wall_connector", "host": wc["host"], "enabled": not wc["paused"],
             "last_used_ms": _contact(req.app, wc, req.now)}
            for wc in _t(req)["items"].values()]


def health_counts(req):
    items = list(_t(req)["items"].values())
    return {"connectors": len(items), "reading": sum(1 for w in items if _state(w) == "ok")}


# ------------------------------------------------------------------ for tests and the dev data


def trouble(st, wid, kind, now, value=None):
    """Put a connector in trouble: `unreachable`, `no_api`, `alert` (text in `value`), `foldback` (count),
    `hot` (the handle's temperature)."""
    with st.lock:
        wc = st.wallconnectors["items"][wid]
        if kind in ("unreachable", "no_api", "error"):
            wc["sim"] = kind
            wc["failing_since_ms"] = now - 10 * MIN
        elif kind == "alert":
            wc["alerts"].append(value or "Wi-Fi connection lost")
        elif kind == "foldback":
            wc["foldbacks"] = int(value or 2)
        elif kind == "hot":
            wc["handle_c"] = float(value or 62.0)
        wc["version"] += 1
        st.rev += 1


def clear(st, wid):
    with st.lock:
        wc = st.wallconnectors["items"][wid]
        wc.update(sim="ok", alerts=[], foldbacks=0, handle_c=None, failing_since_ms=None)
        wc["version"] += 1
        st.rev += 1


# ------------------------------------------------------------------ the report (every signed-in account)

REPORT_DAYS = 45


def _report_sessions(app, wc, now):
    """Every session of a connector for the report, newest first: dicts with the connector's own figures.

    The home connector (`wc2`) has made-up sessions for three cars over the last weeks (and one of no known car); the
    others have the AC charges they were at."""
    out = []
    if wc["sim"] in ("no_api", "unreachable", "error"):
        return out  # nothing was ever read from it
    if wc["id"] == "wc2":
        day0 = now - now % DAY
        for d in range(REPORT_DAYS):
            k = h01("wc-rep", d)
            if k > 0.86:
                continue  # no charge that day
            car = "c1" if k < 0.42 else "c2" if k < 0.66 else "c3" if k < 0.82 else None
            if d == 9:
                car = None
            kwh = r(9 + 21 * h01("wc-rep-kwh", d), 3)
            amps = 32.0 if car != "c3" else 24.0
            start = day0 - d * DAY + int((18 + 3 * h01("wc-rep-st", d)) * HOUR)
            if start > now:
                continue
            end = start + int(kwh / (7.0 if car != "c3" else 5.5) * HOUR)
            live = end > now
            out.append({"connector": wc["id"], "session": f"{wc['id']}-s{d}", "start_ms": start,
                        "end_ms": None if live else end, "car": car, "energy_kwh": kwh, "in_progress": live,
                        "pack_kwh": r(kwh * (0.9 if car != "c3" else 0.93), 3), "current_peak_a": amps,
                        "power_peak_kw": r(amps * 240 / 1000, 2), "phases": 1,
                        # (one session whose handle sensor gave no reading)
                        "handle_temp_max_c": None if d == 4 else r(29 + 4 * h01("wc-rep-h", d), 1),
                        "pcba_temp_max_c": r(40 + 5 * h01("wc-rep-p", d), 1), "charge": None})
    else:
        for car, seg in _matching(app, wc, now):
            s = _session_of(app, car, seg, now, wc)
            f = seg.figures(now if in_progress(seg, now) else None)
            out.append({"connector": wc["id"], "session": s["id"], "start_ms": s["start_ms"], "end_ms": s["end_ms"],
                        "car": car, "energy_kwh": s["energy_kwh"], "in_progress": s["end_ms"] is None,
                        "pack_kwh": r(f["added"], 3), "current_peak_a": s["current_peak_a"],
                        "power_peak_kw": r((s["current_peak_a"] or 0) * (s["voltage_avg_v"] or 240) / 1000, 2),
                        "phases": s["phases"], "handle_temp_max_c": s["handle_temp_max_c"],
                        "pcba_temp_max_c": s["pcba_temp_max_c"], "charge": str(seg.id)})
    out.sort(key=lambda x: x["start_ms"], reverse=True)
    return out


PRICE_PER_KWH = 0.25


def _share(x, total):
    return r(100.0 * x / total, 1) if total else 0.0


def _eff(pack, wall):
    return r(pack / wall, 3) if wall else None


MAX_BUCKETS = 1000  # as the server: a longer period by day is refused


def report(req):
    st = req.store
    app = req.app
    now = req.now
    want = req.q("connector")
    # an account that does not see every car (an admin of some cars too) sees the connectors that charge one of its
    # cars (or name no car)
    conns = [w for w in _t(req)["items"].values() if sees_connector(req, w)]
    if want is not None and want not in {w["id"] for w in conns}:
        raise not_found("no_such_wall_connector", "There is no such Wall Connector.")
    shown = [w for w in conns if want in (None, w["id"])]
    group = req.enum("group", ("day", "week"), "day")
    # (without a start: all time, from the first session the account sees)
    all_time = req.q("from_ms") is None
    a, b = req.period()
    a, b = a, min(b, now + 1)
    featured = [c for c in app.ds.car_ids_featured()]
    full = all(st.sees(req.account, c) for c in featured)
    names = {c: st.car_meta(c)["name"] for c in featured}
    assign = _t(req).setdefault("assign", {})
    items = []
    for wc in shown:
        for x in _report_sessions(app, wc, now):
            if not (a <= x["start_ms"] < b):
                continue
            car = assign.get(x["session"], x["car"])
            guest = car == "none"  # an admin said it was none of the cars here (a guest's)
            if guest:
                car = None
            wall = x["energy_kwh"]
            items.append({"connector": wc["id"], "connector_name": wc["name"], "session": x["session"],
                          "start_ms": x["start_ms"], "end_ms": x["end_ms"], "car": car,
                          "car_name": names.get(car), "assigned": x["session"] in assign, "guest": guest,
                          # as the server: an admin's word, else the car found ("auto"), else none told
                          "car_by": "admin" if guest or (x["session"] in assign and car) else ("auto" if car else "unknown"),
                          "unknown_why": None if car or guest or not full else "no_charge",
                          "energy_kwh": wall,
                          "pack_kwh": x["pack_kwh"] if car else None,
                          "efficiency": _eff(x["pack_kwh"], wall) if car else None,
                          "current_peak_a": x["current_peak_a"], "power_peak_kw": x["power_peak_kw"],
                          "phases": x["phases"], "handle_temp_max_c": x["handle_temp_max_c"],
                          "pcba_temp_max_c": x["pcba_temp_max_c"],
                          "cost": r(wall * PRICE_PER_KWH, 2), "currency": "USD", "charge": x["charge"],
                          "in_progress": x["in_progress"], "_pack": x["pack_kwh"]})
    items.sort(key=lambda x: x["start_ms"], reverse=True)

    def mine(x):
        return x["car"] is not None and st.sees(req.account, x["car"])

    def tot(rows):
        return sum(x["energy_kwh"] for x in rows), len(rows)

    def paid(rows):
        """What a sum's sessions cost, as the server gives it (one currency here)."""
        cost = r(sum(x["cost"] for x in rows), 2)
        return {"cost": cost if rows else None, "currency": "USD" if rows else None,
                "cost_by_currency": [{"currency": "USD", "amount": cost}] if rows else []}

    # as the server: another car's session (and an unknown car's, for an account that does not see every car) is
    # left out whole: no total, share, efficiency, day or item is made from it
    items = [x for x in items if mine(x) or (full and x["car"] is None)]
    if all_time:
        a = min((x["start_ms"] for x in items), default=b)
    all_e = sum(x["energy_kwh"] for x in items)
    cars = []
    for c in featured:
        if not st.sees(req.account, c):
            continue
        rows = [x for x in items if x["car"] == c]
        if not rows:
            continue
        e, n = tot(rows)
        pack = sum(x["_pack"] for x in rows)
        cars.append({"car": c, "name": names[c], "energy_kwh": r(e, 3), "sessions": n, "share_pct": _share(e, all_e),
                     **paid(rows), "pack_kwh": r(pack, 3), "efficiency": _eff(pack, e)})

    def bucket(rows):
        e, n = tot(rows)
        return {"energy_kwh": r(e, 3), "sessions": n, "share_pct": _share(e, all_e), **paid(rows)}

    unknown_rows = [x for x in items if x["car"] is None and not x["guest"]]
    unknown = bucket(unknown_rows) if unknown_rows else None
    guest_rows = [x for x in items if x["guest"]]
    guest = bucket(guest_rows) if guest_rows else None
    tot_pack = sum(x["_pack"] for x in items if mine(x))
    tot_wall_cars = sum(x["energy_kwh"] for x in items if mine(x))
    e_all, n_all = tot(items)
    totals = {"energy_kwh": r(e_all, 3), "sessions": n_all, "share_pct": 100.0 if items else 0.0, **paid(items),
              "efficiency": _eff(tot_pack, tot_wall_cars)}
    # the buckets
    import datetime as _dt
    from zoneinfo import ZoneInfo
    # the days are the viewer's own when they chose a zone (as the real server; it says the server's
    # default_time_zone otherwise, the dev server UTC)
    zone = req.viewer_zone() or "UTC"
    ztz = ZoneInfo(zone)
    if all_time and group == "day" and (b - a) // DAY > MAX_BUCKETS - 2:
        group = "week"  # as the server: all time with more days than a report has bars
    span = 1 if group == "day" else 7

    def midnight(d):
        return int(_dt.datetime(d.year, d.month, d.day, tzinfo=ztz).timestamp() * 1000)

    def start_of(ms):
        d = _dt.datetime.fromtimestamp(ms / 1000, ztz).date()
        if group == "week":
            d -= _dt.timedelta(days=d.weekday())
        return midnight(d)

    def after(k):
        return midnight(_dt.datetime.fromtimestamp(k / 1000, ztz).date() + _dt.timedelta(days=span))

    def _empty_bucket():
        # as the server: a key only for a car (or the unknown car) that drew energy that day
        return {"by_car": {}, "energy_kwh": 0.0, "power_peak_kw": 0.0, "handle_temp_max_c": None, "pcba_temp_max_c": None}

    buckets = {}
    for x in items:
        who = x["car"] if x["car"] is not None else "guest" if x["guest"] else "unknown"
        k = start_of(x["start_ms"])
        bk = buckets.setdefault(k, _empty_bucket())
        if x["energy_kwh"] > 0:
            bk["by_car"][who] = r(bk["by_car"].get(who, 0.0) + x["energy_kwh"], 3)
        bk["energy_kwh"] = r(bk["energy_kwh"] + x["energy_kwh"], 3)
        bk["power_peak_kw"] = max(bk["power_peak_kw"], x["power_peak_kw"] or 0.0)
        for t in ("handle_temp_max_c", "pcba_temp_max_c"):
            bk[t] = max((c for c in (bk[t], x[t]) if c is not None), default=None)
    out_b = []
    k = start_of(a)
    if -(-(b - k) // (span * DAY)) > MAX_BUCKETS:
        hint = " Ask by week (group=week) or for a shorter period." if group == "day" else " Ask for a shorter period."
        raise bad_input({"group": f"At most {MAX_BUCKETS} bars a report.{hint}"})
    while k < b:
        v = buckets.get(k) or _empty_bucket()
        out_b.append({"key": _dt.datetime.fromtimestamp(k / 1000, ztz).strftime("%Y-%m-%d"), "start_ms": k, **v})
        k = after(k)
    cons = []
    from .places import _visible as places_visible, place_counts  # (here: places imports charges, which imports this)
    counts = place_counts(req)

    def place_of(wc):
        # a connector's place only where the places allow it (as /places lists them for the account)
        p = place_obj(app, wc["place"]) if wc["place"] else None
        if p is None or not places_visible(req, p, counts):
            return None
        return {"id": wc["place"], "name": p["name"]}
    for wc in shown:
        v = view(app, wc, now)
        # its lifetime counters count every car it charged: only for an account that sees all of them
        temps, contact = _temps(req, wc, v["vitals"]), _contact_shown(req, wc, v)
        if not _sees_all_of(req, wc):
            v = {**v, "lifetime": None}
            wc = {**wc, "foldbacks": None}
        cons.append({"id": wc["id"], "name": wc["name"], "place": place_of(wc),
                     "state": v["status"]["state"], "last_contact_ms": contact,
                     "temps": temps,
                     "lifetime": ({k2: v["lifetime"][k2] for k2 in ("energy_kwh", "charge_starts", "contactor_cycles", "connector_cycles", "thermal_foldbacks", "alert_count", "charging_time_s")} if v["lifetime"] else None),
                     "thermal_foldbacks_since_added": wc["foldbacks"], "alerts": list(v["alerts"])})
    out_items = []
    for x in items:
        out_items.append({k2: v2 for k2, v2 in x.items() if k2 != "_pack"})
    return {"connector": want, "connectors": cons, "all_connectors": [{"id": w["id"], "name": w["name"]} for w in conns],
            "from_ms": a, "to_ms": b, "group": group, "time_zone": zone,
            "totals": totals, "cars": cars, "unknown": unknown, "guest": guest, "buckets": out_b,
            "items": out_items, "source": "Data from the Wall Connector"}


def _sees_all_of(req, wc):
    """Whether the account sees every car the connector may charge."""
    sees = [req.store.sees(req.account, c) for c in (wc["cars"] or req.app.ds.car_ids_featured())]
    return req.account["cars"] == "all" or (all(sees) if wc["cars"] else False)


def _temps(req, wc, v):
    """Its temperatures as last read; None for an account that does not see every car it may charge."""
    if not _sees_all_of(req, wc):
        return None
    v = v or {}
    return {"at_ms": v.get("at_ms"), "handle_c": v.get("handle_temp_c"), "pcba_c": v.get("pcba_temp_c"),
            "mcu_c": v.get("mcu_temp_c")}


def _contact_shown(req, wc, v):
    """When it was last read; None for an account that does not see every car it may charge (it is read more often
    while a car is plugged in)."""
    return v["status"]["last_contact_ms"] if _sees_all_of(req, wc) else None


def report_live(req):
    """Each connector's state and temperatures now: what the open report page reads every few seconds."""
    want = req.q("connector")
    conns = [w for w in _t(req)["items"].values() if sees_connector(req, w) and want in (None, w["id"])]
    if want is not None and not conns:
        raise not_found("no_such_wall_connector", "There is no such Wall Connector.")
    out = []
    for wc in conns:
        v = view(req.app, wc, req.now)
        out.append({"id": wc["id"], "state": v["status"]["state"], "last_contact_ms": _contact_shown(req, wc, v),
                    "temps": _temps(req, wc, v["vitals"])})
    return {"connectors": out}


def sees_connector(req, wc):
    """An account that sees every car: every connector; any other (an admin of some cars too): one that charges one of
    its cars, or names no car."""
    return req.account["cars"] == "all" or not wc["cars"] or any(req.store.sees(req.account, c) for c in wc["cars"])


def put_session_car(req):
    body = req.json()
    _only(body, ("car",))
    if "car" not in body:
        raise bad_input({"car": "Required: a car id, or null to work it out again."})
    wc = _one(req)
    if not sees_connector(req, wc):
        raise not_found("no_such_wall_connector", "There is no such Wall Connector.")
    sid = req.params["session"]
    now_row = next((x for x in _report_sessions(req.app, wc, req.now) if x["session"] == sid), None)
    # an admin of some cars changes only a session whose car (as it is now) is one they see: any other answers as one
    # that does not exist
    if now_row is not None and req.account["cars"] != "all":
        cur = _t(req).get("assign", {}).get(sid, now_row["car"])
        if cur is None or not req.store.sees(req.account, cur):
            now_row = None
    if now_row is None:
        raise not_found("no_such_session", "There is no such session at this Wall Connector.")
    car = body["car"]
    a = _t(req).setdefault("assign", {})
    if car is None:
        a.pop(sid, None)
    elif car == "none":
        a[sid] = "none"  # none of the cars here (a guest's): no car is looked for again
    else:
        if not isinstance(car, str) or not req.ds.exists(car):
            raise invalid({"car": "No such car."})
        a[sid] = car
    req.store.rev += 1
    guest = car == "none"
    who = req.store.car_meta(car)["name"] if car and not guest else None
    req.store.record(req.account, "wall-connector-session-assigned", f"wall-connector:{wc['id']}",
                     f"Set the car of a Wall Connector session at {wc['name']} to {who}." if who else
                     f"Said a Wall Connector session at {wc['name']} charged none of the cars here (a guest's)." if guest
                     else f"Gave a Wall Connector session at {wc['name']} back to the charges: its car is worked out again.",
                     car=None if guest else car)
    mine = next(x for x in _report_sessions(req.app, wc, req.now) if x["session"] == sid)
    return {"session": sid, "car": car if car is not None else mine["car"], "assigned": car is not None}


def pull(req):
    """`POST .../{id}/pull` `{}`: the made-up connector's vitals read now."""
    _only(req.json(), ())
    wc = _seen(req)
    if wc["paused"]:
        raise conflict("not_reading", "This Wall Connector is not read now (it is paused, or reading is off).")
    now = req.now
    out = {"state": "read", "at_ms": now, "data_ms": now, "code": None, "message": None, "repeated": False,
           "pending": False}
    st = _state(wc)
    if st != "ok":
        e = _err({"no_api": "no_api", "unreachable": "connect"}.get(st, "timeout"), now)
        out.update(state="failed", data_ms=None, code=e["code"], message=e["message"])
    return out


def register(router):
    base = "/api/v1/integrations/wall-connectors"
    allm = ("GET", "POST", "PUT", "PATCH", "DELETE")
    router.add(base, GET=list_all, POST=add, admin=allm)
    router.add(base + "/test", POST=test, admin=allm)
    router.add(base + "/{id}", GET=get_one, PATCH=patch, DELETE=delete, admin=allm)
    router.add(base + "/{id}/readings", GET=readings, admin=allm)
    router.add(base + "/{id}/pull", POST=pull, admin=allm)
    router.add(base + "/{id}/sessions", GET=sessions, admin=allm)
    router.add(base + "/{id}/sessions/{session}", GET=session_one, admin=allm)
    router.add(base + "/{id}/sessions/{session}/car", PUT=put_session_car, admin=allm)
    router.add("/api/v1/wall-connector-report", GET=report)
    router.add("/api/v1/wall-connector-report/live", GET=report_live)
