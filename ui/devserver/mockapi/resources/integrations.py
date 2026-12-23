"""Integrations (docs/ui-api.md, "Integrations"): MQTT settings, status, a preview of what a broker
would get, a connection test, and every network connection the server makes.

The preview follows the server's MQTT publisher (crates/mqtt): one retained topic per value under
`<namespace>/cars/<car>/`, events on `<namespace>/cars/<car>/event`, values as text in the server's
units, nothing published for a value the car did not send, position topics empty unless the owner
turns location publishing on. The VIN is never published. Nothing here leaves the dev server.
"""

from __future__ import annotations

import hashlib
import ipaddress
import re
import time

from ..errors import ApiError, bad_input, conflict, invalid, not_allowed, throttled
from ..live import now_object
from ..util import h01, iso_utc
from . import mqtt_broker, tesla, teslafi, teslamate, wall_connector
from .moving import DEV_CERT_SHA256

HOST_RX = re.compile(r"[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*")
PIN_RX = re.compile(r"[0-9A-Fa-f]{64}|([0-9A-Fa-f]{2}:){31}[0-9A-Fa-f]{2}")
FIELDS = ("enabled", "host", "port", "username", "password", "tls", "pin_sha256", "namespace", "publish_location",
          "ha_discovery", "no_place_text")


def mqtt_view(m):
    out = {k: m[k] for k in FIELDS if k != "password"}
    out["password"] = None  # write-only
    out["password_set"] = bool(m.get("password_set"))
    out["ha_discovery"] = dict(m["ha_discovery"])
    # the cars that publish: None for every car (new ones included), else a list of those alone
    out["cars"] = list(m["cars"]) if m.get("cars") is not None else None
    out["version"] = m["version"]
    return out


def _car_number(car_id):
    return int(car_id[1:]) if car_id[1:].isdigit() else 0


def _cars_of_body(req, body, bad):
    """PUT's `cars`: absent keeps the saved choice, null is every car, a list those cars alone (each once, in id
    order). 400 on `cars` for anything else or a car the server does not have, as the server."""
    if "cars" not in body:
        return ...
    v = body["cars"]
    if v is None:
        return None
    if not isinstance(v, list):
        bad["cars"] = 'Must be null (every car, new ones included) or a list of car ids, such as ["c1"].'
        return ...
    if not all(isinstance(c, str) and len(c) > 1 and c[0] == "c" and c[1:].isdigit() for c in v):
        bad["cars"] = "Each must be a car id, such as c1."
        return ...
    unknown = [c for c in v if not req.store.ds.exists(c)]
    if unknown:
        bad["cars"] = f"No such car: {', '.join(unknown[:5])}."
        return ...
    return sorted(set(v), key=_car_number)


# the MQTT link publishes every car (as the server): its settings, a change and a test are for an admin who sees every
# car only, else an admin of some cars could point the feed at a broker of their own and read the other cars' values
EVERY_CAR = "Only an admin who sees every car can read, change or test the MQTT link: it publishes every car."


def _every_car(req):
    if not tesla.every_car(req):
        raise not_allowed(EVERY_CAR)


def get_mqtt(req):
    _every_car(req)
    return mqtt_view(req.store.mqtt)


def _check_prefix(v):
    """A topic prefix a broker and Home Assistant both take."""
    if not isinstance(v, str) or not v:
        return "Must be text."
    if len(v) > 200:
        return "At most 200 characters."
    if "+" in v or "#" in v:
        return "No + or # (they are wildcards)."
    if v.startswith("$"):
        return "Topics starting with $ belong to the broker."
    if any(ord(c) < 32 for c in v) or any(not p for p in v.split("/")):
        return "No empty level (a / at either end, or //) and no control characters."
    return None


def _broker_of(m):
    """Where the MQTT link goes: the host, port, TLS and certificate pin."""
    return (m["host"] or "").lower(), m["port"], m["tls"], (m["pin_sha256"] or "").strip().replace(":", "").lower()


def _hands_on_more(cur, new, cars):
    """Whether a PUT publishes more than before, or to another broker (the server's hands_on_more): it then needs the
    password again."""
    if new["host"] and _broker_of(new) != _broker_of(cur):
        return True
    old = cur.get("cars")
    more_cars = cars is not ... and old is not None and (cars is None or not set(cars) <= set(old))
    return new["enabled"] and (not cur["enabled"] or more_cars
                               or (new["publish_location"] and not cur["publish_location"]))


def put_mqtt(req):
    _every_car(req)
    st = req.store
    cur = st.mqtt
    body = req.json()
    req.version_check(cur["version"])
    bad, rule = {}, {}
    for k in body:
        if k not in FIELDS + ("version", "cars", "confirm_password", "code"):
            bad[k] = "Unknown field."
    for k in FIELDS:
        if k not in body and k != "password":
            bad[k] = "Required (PUT sends the whole setting; leave out only password to keep it)."
    for k in ("enabled", "tls", "publish_location"):
        if k in body and not isinstance(body[k], bool):
            bad[k] = "Must be true or false."
    for k in ("host", "namespace", "no_place_text"):
        if k in body and not isinstance(body[k], str):
            bad[k] = "Must be text."
    for k in ("username", "password", "pin_sha256"):
        if k in body and body[k] is not None and not isinstance(body[k], str):
            bad[k] = "Must be text or null."
    if "port" in body and (not isinstance(body["port"], int) or isinstance(body["port"], bool)):
        bad["port"] = "Must be a whole number."
    ha = body.get("ha_discovery")
    if "ha_discovery" in body:
        if not isinstance(ha, dict):
            bad["ha_discovery"] = "Must be { enabled, prefix, url }."
        else:
            for k in ha:
                if k not in ("enabled", "prefix", "url"):
                    bad[f"ha_discovery.{k}"] = "Unknown field."
            if not isinstance(ha.get("enabled"), bool):
                bad["ha_discovery.enabled"] = "Must be true or false."
            if not isinstance(ha.get("prefix"), str):
                bad["ha_discovery.prefix"] = "Must be text."
            if ha.get("url") is not None and not isinstance(ha.get("url"), str):
                bad["ha_discovery.url"] = "Must be text or null."
    cars = _cars_of_body(req, body, bad)
    if bad:
        raise bad_input(bad)
    if body["enabled"] and not HOST_RX.fullmatch(body["host"] or ""):
        rule["host"] = "A host name such as broker.local."
    elif body["host"] and not HOST_RX.fullmatch(body["host"]):
        rule["host"] = "A host name such as broker.local."
    if not 1 <= body["port"] <= 65535:
        rule["port"] = "Must be between 1 and 65535."
    if body["pin_sha256"] is not None and not PIN_RX.fullmatch(body["pin_sha256"].strip()):
        rule["pin_sha256"] = "The broker certificate's SHA-256: 64 hex digits, with or without colons."
    if body["pin_sha256"] and not body["tls"]:
        rule["pin_sha256"] = "A certificate pin needs TLS."
    for k, v in (("namespace", body["namespace"]), ("ha_discovery.prefix", ha["prefix"])):
        why = _check_prefix(v)
        if why:
            rule[k] = why
    if ha["url"] is not None and _device_origin(ha["url"]) is None:
        rule["ha_discovery.url"] = ("An https:// address of a host name or [IPv6] address, with a port from 1 to 65535 "
                                    "if any, without a user name, password or spaces, or null.")
    if len(body["no_place_text"]) > 40:
        rule["no_place_text"] = "At most 40 characters."
    if body["username"] is not None and not 1 <= len(body["username"]) <= 128:
        rule["username"] = "1 to 128 characters, or null."
    has_pw = body.get("password") if "password" in body else (cur.get("password_set") or None)
    if has_pw and not body["tls"]:
        rule["tls"] = "A password is only ever sent over TLS. Turn TLS on, or remove the password."
    if rule:
        raise invalid(rule)
    if _hands_on_more(cur, body, cars):
        tesla.reconfirm(req, body)
    with st.lock:
        for k in FIELDS:
            if k == "password":
                continue
            cur[k] = dict(body[k]) if k == "ha_discovery" else body[k]
        if "password" in body:
            cur["password_set"] = bool(body["password"])
            cur["_password"] = body["password"]
        if cars is not ...:
            cur["cars"] = cars
        cur["pin_sha256"] = cur["pin_sha256"].strip() if cur["pin_sha256"] else None
        cur["version"] += 1
        stt = cur["status"]
        stt["connected"] = bool(cur["enabled"]) and not cur["host"].startswith(("fail", "auth", "slow"))
        if not cur["enabled"]:
            stt["waiting"] = 0
    what = "on" if body["enabled"] else "off"
    chosen = cur.get("cars")
    which = "" if chosen is None else (", 1 chosen car" if len(chosen) == 1 else f", {len(chosen)} chosen cars")
    st.record(req.account, "mqtt-changed", "settings:mqtt",
              f"Changed the MQTT settings (publishing {what}, broker {body['host']}:{body['port']}{which}).")
    return mqtt_view(cur)


def mqtt_status(req):
    m = req.store.mqtt
    s = m["status"]
    on = m["enabled"]
    # the dev server pretends a broker takes about one message a second while connected
    ticks = max(0, (req.now - req.app.cfg.now_ms) // 1000)
    return {"enabled": on, "connected": bool(on and s["connected"]),
            "delivered": s["delivered"] + (ticks if on and s["connected"] else 0),
            "waiting": s["waiting"] if on else 0, "dropped": s["dropped"],
            "rediscoveries": s.get("rediscoveries", 0), "last_rediscover_ms": s.get("last_rediscover_ms"),
            "last_error": s["last_error"], "last_error_message": s.get("last_error_message"),
            "last_error_ms": s["last_error_ms"],
            "broker": f"{m['host']}:{m['port']}" if m["host"] else None, "tls": m["tls"],
            **({} if req.account["cars"] == "all" else
               # the publisher's counters and its last error move as any car's values go out (as the server): for an
               # account that sees every car only
               dict.fromkeys(("delivered", "waiting", "dropped", "rediscoveries", "last_rediscover_ms", "last_error",
                              "last_error_message", "last_error_ms"))),
            # where the broker is: for those who may read the MQTT settings
            **({} if req.is_admin and req.account["cars"] == "all" else {"broker": None, "tls": None})}


# ------------------------------------------------------------------ preview

ENTITIES = [  # key, name, unit kind, device class
    ("state", "State", None, "enum"), ("driving", "Driving", None, "moving"),
    ("charging", "Charging", None, "battery_charging"), ("place", "Place", None, None),
    ("soc", "Battery", "%", "battery"), ("range", "Range", "distance", "distance"),
    ("speed", "Speed", "speed", "speed"), ("power", "Power", "kW", "power"),
    ("charge_power", "Charge power", "kW", "power"), ("charge_kind", "Charger type", None, "enum"),
    ("energy_remaining", "Energy remaining", "kWh", "energy_storage"),
    ("battery_temp", "Battery temperature", "temperature", "temperature"),
    # CAN only: the coolant at the battery's and the powertrain's inlets, the drive units' stator end windings
    ("battery_inlet_temp", "Battery inlet temperature", "temperature", "temperature"),
    ("powertrain_inlet_temp", "Powertrain inlet temperature", "temperature", "temperature"),
    ("rear_motor_temp", "Rear motor temperature", "temperature", "temperature"),
    ("front_motor_temp", "Front motor temperature", "temperature", "temperature"),
    ("outside_temp", "Outside temperature", "temperature", "temperature"),
    ("inside_temp", "Inside temperature", "temperature", "temperature"),
    ("tire_pressure_fl", "Tire pressure front left", "pressure", "pressure"),
    ("tire_pressure_fr", "Tire pressure front right", "pressure", "pressure"),
    ("tire_pressure_rl", "Tire pressure rear left", "pressure", "pressure"),
    ("tire_pressure_rr", "Tire pressure rear right", "pressure", "pressure"),
    ("odometer", "Odometer", "distance", "distance"), ("gear", "Gear", None, "enum"),
    ("lv_voltage", "12 V battery", "V", "voltage"), ("updated", "Last data", None, "timestamp"),
    # build
    ("paint", "Paint", None, None), ("wheels", "Wheels", None, None), ("spoiler", "Spoiler", None, None),
    ("roof", "Roof", None, None),
    # motion and status
    ("heading", "Heading", "°", None), ("elevation", "Elevation", "elevation", "distance"),
    ("in_park", "In park", None, None), ("display_mode", "Display mode", None, "enum"),
    ("sentry_mode", "Sentry mode", None, None), ("service_mode", "Service mode", None, None),
    ("service_mode_plus", "Service Mode Plus", None, None),
    ("installing", "Update installing", None, "update"), ("healthy", "Logger healthy", None, None),
    # openings and people
    ("doors_open", "Doors", None, "door"), ("door_front_left", "Door front left", None, "door"),
    ("door_front_right", "Door front right", None, "door"), ("door_rear_left", "Door rear left", None, "door"),
    ("door_rear_right", "Door rear right", None, "door"), ("trunk_open", "Trunk", None, "opening"),
    ("frunk_open", "Frunk", None, "opening"), ("user_present", "Someone in the car", None, "occupancy"),
    # climate
    ("climate_on", "Climate", None, None), ("preconditioning_cabin", "Preconditioning cabin", None, None),
    ("preconditioning_battery", "Preconditioning battery", None, None),
    # range and charging
    ("range_ideal", "Ideal range", "distance", "distance"), ("range_estimated", "Estimated range", "distance", "distance"),
    ("soc_usable", "Usable battery", "%", "battery"), ("plugged_in", "Plugged in", None, "plug"),
    ("charge_status", "Charge status", None, "enum"), ("charge_energy_added", "Energy added", "kWh", "energy"),
    ("charge_limit", "Charge limit", "%", None), ("charge_port_open", "Charge port", None, "opening"),
    ("charger_current", "Charger current", "A", "current"), ("charger_voltage", "Charger voltage", "V", "voltage"),
    ("charger_phases", "Charger phases", None, None), ("charge_current_request", "Current asked for", "A", "current"),
    ("charge_current_limit", "Current limit", "A", "current"), ("time_to_full", "Time to full", "min", "duration"),
    ("tire_low", "Tire pressure low", None, "problem"),
    # navigation
    ("navigating", "Navigating", None, None), ("energy_at_destination", "Energy at destination", "kWh", "energy_storage"),
    # from the Tesla API or TeslaFi (no CAN message carries them)
    ("version", "Software version", None, None), ("update_available", "Software update", None, "update"),
    ("update_version", "Update version", None, None), ("update_download", "Update downloaded", "%", None),
    ("locked", "Lock", None, "lock"), ("windows_open", "Windows", None, "window"),
    ("window_driver_front", "Window driver front", None, "window"),
    ("window_passenger_front", "Window passenger front", None, "window"),
    ("window_driver_rear", "Window driver rear", None, "window"),
    ("window_passenger_rear", "Window passenger rear", None, "window"),
    ("sunroof_state", "Sunroof", None, None), ("sunroof_open", "Sunroof open", "%", None),
    ("scheduled_charge_start", "Scheduled charge start", None, "timestamp"),
    ("scheduled_departure", "Scheduled departure", None, "timestamp"),
    ("route_destination", "Route destination", None, None), ("route_distance", "Route distance", "distance", "distance"),
    ("route_minutes", "Route time left", "min", "duration"), ("route_traffic_delay", "Route traffic delay", "min", "duration"),
    ("since", "State since", None, "timestamp"), ("trim", "Trim", None, None),
]
# true / false topics: Home Assistant gets a binary_sensor for each, the rest are sensors
BINARY = {"driving", "charging", "in_park", "sentry_mode", "service_mode", "service_mode_plus", "installing", "healthy",
          "doors_open",
          "door_front_left", "door_front_right", "door_rear_left", "door_rear_right", "trunk_open", "frunk_open",
          "user_present", "climate_on", "preconditioning_cabin", "preconditioning_battery", "plugged_in",
          "charge_port_open", "tire_low", "navigating", "update_available", "locked", "windows_open",
          "window_driver_front", "window_passenger_front", "window_driver_rear", "window_passenger_rear"}


def _units(req):
    u = req.store.server_settings["units"]
    return u


def _unit_text(kind, u):
    return {"distance": "mi" if u["distance"] == "mi" else "km", "speed": "mph" if u["distance"] == "mi" else "km/h",
            "temperature": "°F" if u["temperature"] == "f" else "°C",
            "pressure": "psi" if u["pressure"] == "psi" else "bar",
            "elevation": "ft" if u["distance"] == "mi" else "m"}.get(kind, kind)


def _num(v, d):
    if v is None:
        return None
    x = round(float(v), d)
    return str(int(x)) if d == 0 else (str(x) if x != 0 else "0.0")


def _tf(x):
    return None if x is None else ("true" if x else "false")


def _new_values(req, car, n, u, v, dist, pres):
    """The topics decoded from the car's own signals (build, openings, modes, charging detail, navigation).
    Made-up values from the dev dataset; a value the car did not send stays unpublished."""
    meta = req.store.car_meta(car)
    cfg = meta.get("config") or {}
    fl = n.get("flags") or {}
    ch = n.get("charge") or {}
    loc = n.get("location") or {}
    mi = u["distance"] == "mi"
    doors = fl.get("doors") or {}
    door = {k: v(doors.get(k)) for k in ("fl", "fr", "rl", "rr")}
    climate, keep = v(fl.get("climate")), v(fl.get("keep_climate"))
    display_on, sentry = v(fl.get("display_on")), v(fl.get("sentry"))
    if display_on is None:
        display = None
    elif sentry:
        display = "sentry"
    elif keep in ("dog", "camp"):
        display = keep
    else:
        display = "on" if display_on else "off"
    status = v(ch.get("status"))
    charging = status == "charging"
    # the Now's own judgment (typed, CAN or the door placard's recommended pressure; 10 % under)
    tire_low = v(n.get("tyre_low"))
    odo = v(n.get("odometer_km"))
    pilot = v(ch.get("pilot_a"))
    driving = bool(n.get("driving"))
    remaining = v(n.get("energy_remaining_kwh"))
    gear = v(n.get("gear"))
    elev = v(loc.get("elevation_m"))
    h = req.ds.history(car)
    limit = v(ch.get("limit_pct"))
    if limit is None and h is not None:
        limit = h.car.charge_limit  # the limit set in the car holds while no charge runs
    return {
        "paint": (cfg.get("paint") or {}).get("value"), "wheels": (cfg.get("wheel") or {}).get("value"),
        "spoiler": (cfg.get("spoiler") or {}).get("value"), "roof": (cfg.get("roof") or {}).get("value"),
        "heading": _num(v(loc.get("heading_deg")), 0),
        "elevation": _num(None if elev is None else (elev / 0.3048 if mi else elev), 0),
        "in_park": None if gear is None else _tf(gear == "P"),
        "display_mode": display, "sentry_mode": _tf(sentry), "service_mode": _tf(v(fl.get("service_mode"))),
        "service_mode_plus": _tf(v(fl.get("service_mode_plus"))),
        "installing": None if n.get("at_ms") is None else "false",
        "healthy": None if n.get("at_ms") is None else _tf(not n.get("stale")),
        "doors_open": None if None in door.values() else _tf(any(door.values())),
        "door_front_left": _tf(door["fl"]), "door_front_right": _tf(door["fr"]),
        "door_rear_left": _tf(door["rl"]), "door_rear_right": _tf(door["rr"]),
        "trunk_open": _tf(v(fl.get("trunk"))), "frunk_open": _tf(v(fl.get("frunk"))),
        "user_present": _tf(v(fl.get("user_present"))),
        "climate_on": None if climate is None else _tf(climate in ("on", "precondition")),
        "preconditioning_cabin": None if climate is None else _tf(climate == "precondition"),
        "preconditioning_battery": _tf(v(fl.get("battery_preconditioning"))),
        "range_ideal": _num(dist(v(n.get("ideal_range_km"))), 1),
        "range_estimated": _num(dist(v(n.get("est_range_km"))), 1),
        "soc_usable": _num(v(n.get("usable_soc_pct")), 1),
        "plugged_in": _tf(v(ch.get("plugged"))), "charge_status": status,
        # the pack's lifetime charge counter: made up from the odometer, it only grows
        "charge_energy_added": None if odo is None else _num(odo * 0.172 + 41.3, 1),
        "charge_limit": _num(limit, 0), "charge_port_open": _tf(v(fl.get("charge_port_open"))),
        "charger_current": _num(v(ch.get("amps_a")), 1) if charging else None,
        "charger_voltage": _num(v(ch.get("volts_v")), 0) if charging else None,
        "charger_phases": _num(v(ch.get("phases")), 0) if charging else None,
        "charge_current_request": _num(pilot, 0) if charging else None,
        "charge_current_limit": _num(pilot, 0) if charging else None,
        "time_to_full": _num(v(ch.get("to_full_min")), 0) if charging else None,
        "tire_low": _tf(tire_low),
        # made up: a driving car navigates, and expects to arrive with a little less than it has now
        "navigating": None if n.get("at_ms") is None else _tf(driving),
        "energy_at_destination": _num(max(0.0, remaining - 7.4), 1) if driving and remaining is not None else None,
    }


def _iso(ms):
    return iso_utc(ms).replace("Z", "+00:00")


def _off_can_values(n, u):
    """The topics an API input gives (`off_can` of the now object) and, for each, where its value came from: a stale
    value is published empty (which clears the broker's copy), one no input gives is not published."""
    o = n.get("off_can") or {}
    mi = u["distance"] == "mi"
    w = o.get("windows") or {}
    rt = o.get("route") or {}
    text = {
        "version": (o.get("version"), str), "update_available": (o.get("update_available"), _tf),
        "update_version": (o.get("update_version"), str),
        "update_download": (o.get("update_download_pct"), lambda p: _num(p, 0)),
        "locked": (o.get("locked"), _tf), "windows_open": (o.get("windows_open"), _tf),
        "window_driver_front": (w.get("driver_front"), _tf), "window_passenger_front": (w.get("passenger_front"), _tf),
        "window_driver_rear": (w.get("driver_rear"), _tf), "window_passenger_rear": (w.get("passenger_rear"), _tf),
        "sunroof_state": (o.get("sunroof_state"), str), "sunroof_open": (o.get("sunroof_pct"), lambda p: _num(p, 0)),
        "scheduled_charge_start": (o.get("scheduled_charge_start_ms"), _iso),
        "scheduled_departure": (o.get("scheduled_departure_ms"), _iso),
        "route_destination": (rt.get("destination"), str),
        "route_distance": (rt.get("km"), lambda k: _num(k / 1.609344 if mi else k, 1)),
        "route_minutes": (rt.get("minutes"), lambda m: _num(m, 0)),
        "route_traffic_delay": (rt.get("traffic_min"), lambda m: _num(m, 0)),
    }
    vals, srcs = {}, {}
    for key, (sv, fmt) in text.items():
        if sv is None:
            vals[key] = None
            continue
        vals[key] = "" if sv["stale"] else fmt(sv["value"])
        s0 = sv["sources"][0]
        srcs[key] = {"kind": s0["kind"], "label": s0["label"], "at_ms": sv["at_ms"], "stale": sv["stale"]}
    return vals, srcs


def _entity_id(component, node, key):
    """The entity id the server asks Home Assistant for (`default_entity_id`, crates/mqtt/src/discovery.rs), e.g.
    sensor.sentrymate_c1_soc: lowercase letters, digits and single underscores, none at either end."""
    return f"{component}." + re.sub(r"[^a-z0-9]+", "_", f"{node}_{key}".lower()).strip("_")


def preview(req):
    st = req.store
    m = st.mqtt
    car = req.q("car") or next((c for c in req.ds.car_ids_featured() if st.sees(req.account, c)), None)
    if car is None:
        return {"car": None, "messages": [], "ha_entities": [], "inputs": [], "sources": {}}
    if not req.ds.exists(car) or not st.sees(req.account, car):
        from ..errors import no_such_car
        raise no_such_car()
    u = _units(req)
    mi = u["distance"] == "mi"
    n = now_object(req.app, car, req.now)

    def v(w):
        return None if w is None else w["value"]

    def dist(x):
        return None if x is None else (x / 1.609344 if mi else x)

    def temp(x):
        return None if x is None else (x * 9 / 5 + 32 if u["temperature"] == "f" else x)

    def pres(kpa):
        if kpa is None:
            return None
        bar = kpa / 100
        return bar * 14.5038 if u["pressure"] == "psi" else bar

    ch = n.get("charge") or {}
    charging = v(ch.get("status")) == "charging"
    state = "driving" if n.get("driving") else "charging" if charging else (
        "online" if n["state"] in ("parked",) else n["state"])
    loc = n.get("location") or {}
    place = (loc.get("place") or {}).get("name")
    # the four slots are no particular wheel's until the car has mapped them: nothing is published for them then
    tyres = (n.get("tyres_kpa") or [None] * 4) if n.get("tyres_slots_mapped", True) else [None] * 4
    vals = {
        "state": state, "driving": "true" if n.get("driving") else "false",
        "charging": None if ch.get("status") is None else ("true" if charging else "false"),
        "place": place or m["no_place_text"],
        "soc": _num(v(n.get("soc_pct")), 1), "range": _num(dist(v(n.get("range_km"))), 1),
        "speed": _num(dist(v(n.get("speed_kph"))), 1), "power": _num(v(n.get("power_kw")), 2),
        "charge_power": _num(v(ch.get("power_kw")), 2), "charge_kind": v(ch.get("kind")),
        "energy_remaining": _num(v(n.get("energy_remaining_kwh")), 2),
        "battery_temp": _num(temp(v(n.get("battery_c"))), 1),
        "battery_inlet_temp": _num(temp(v(n.get("battery_inlet_c"))), 1),
        "powertrain_inlet_temp": _num(temp(v(n.get("powertrain_inlet_c"))), 1),
        "rear_motor_temp": _num(temp(v(n.get("rear_motor_c"))), 1),
        "front_motor_temp": _num(temp(v(n.get("front_motor_c"))), 1),
        "outside_temp": _num(temp(v(n.get("outside_c"))), 1),
        "inside_temp": _num(temp(v(n.get("cabin_c"))), 1),
        "tire_pressure_fl": _num(pres(v(tyres[0])), 2 if u["pressure"] == "bar" else 1),
        "tire_pressure_fr": _num(pres(v(tyres[1])), 2 if u["pressure"] == "bar" else 1),
        "tire_pressure_rl": _num(pres(v(tyres[2])), 2 if u["pressure"] == "bar" else 1),
        "tire_pressure_rr": _num(pres(v(tyres[3])), 2 if u["pressure"] == "bar" else 1),
        "odometer": _num(dist(v(n.get("odometer_km"))), 1), "gear": v(n.get("gear")),
        "lv_voltage": _num(v(n.get("lv_v")), 2),
        "updated": iso_utc(n["at_ms"]).replace("Z", "+00:00") if n.get("at_ms") else None,
    }
    vals.update(_new_values(req, car, n, u, v, dist, pres))
    api_vals, sources = _off_can_values(n, u)
    vals.update(api_vals)
    inst = (n.get("off_can") or {}).get("update_installing")
    if inst is not None:  # the server's one answer of every input; "false" (above) stands for a car with CAN alone
        vals["installing"] = "" if inst["stale"] else _tf(inst["value"])
        sources["installing"] = {"kind": inst["sources"][0]["kind"], "label": inst["sources"][0]["label"],
                                 "at_ms": inst["at_ms"], "stale": inst["stale"]}
    vals["since"] = _iso(n["since_ms"]) if n.get("since_ms") else None
    meta = st.car_meta(car)
    vals["trim"] = (meta.get("config") or {}).get("trim", {}).get("value") or meta.get("trim") or None
    lat, lon = v(loc.get("lat")), v(loc.get("lon"))
    if m["publish_location"] and lat is not None:
        vals["latitude"] = _num(lat, 6)
        vals["longitude"] = _num(lon, 6)
        acc = v(loc.get("accuracy_m"))
        vals["location"] = ('{"latitude":%s,"longitude":%s%s}' %
                            (_num(lat, 6), _num(lon, 6), f',"gps_accuracy":{round(acc)}' if acc is not None else ""))
    else:
        vals.update({"latitude": "", "longitude": "", "location": ""})
    if not m["publish_location"]:
        vals["route_destination"] = ""  # where the car is going: only with location publishing on
    ns = m["namespace"]
    msgs = [{"topic": f"{ns}/status", "payload": "online", "retained": True}]
    for k, p in vals.items():
        if p is None:
            continue  # not known: nothing is published, the broker keeps the last value
        msgs.append({"topic": f"{ns}/cars/{car}/{k}", "payload": p, "retained": True})
    node = re.sub(r"[^A-Za-z0-9_-]", "_", ns) + f"_{car}"
    ents = []
    if m["ha_discovery"]["enabled"]:
        for key, name, unit, dc in ENTITIES:
            ents.append({"id": f"{node}_{key}", "name": name,
                         "unit": _unit_text(unit, u) if unit else None, "device_class": dc,
                         "state_topic": f"{ns}/cars/{car}/{key}",
                         "config_topic": f"{m['ha_discovery']['prefix']}/"
                                         f"{'binary_sensor' if key in BINARY else 'sensor'}"
                                         f"/{node}/{key}/config"})
        if m["publish_location"]:
            ents.append({"id": f"{node}_location", "name": "Location", "unit": None, "device_class": None,
                         "state_topic": f"{ns}/cars/{car}/location",
                         "config_topic": f"{m['ha_discovery']['prefix']}/device_tracker/{node}/location/config"})
        ents.append({"id": f"{node}_event", "name": "Event", "unit": None, "device_class": None,
                     "state_topic": f"{ns}/cars/{car}/event",
                     "config_topic": f"{m['ha_discovery']['prefix']}/event/{node}/event/config",
                     "event_types": ["drive_started", "drive_ended", "charge_started", "charge_ended"]})
        for e in ents:  # <prefix>/<component>/<node>/<key>/config, and the prefix may have several levels
            e["entity_id"] = _entity_id(e["config_topic"].split("/")[-4], node, e["state_topic"].rsplit("/", 1)[1])
    device = {"name": meta["name"], "model": f"{meta['model']} {meta['year']}", "identifiers": [node]}
    url = m["ha_discovery"]["url"]
    if url and tesla.every_car(req):
        # Home Assistant's "Visit": the car's overview on that address, for the accounts that may read the setting
        device["configuration_url"] = _device_origin(url) + f"/cars/{car}"
    inputs = [{"kind": i["kind"], "label": i["label"]} for i in n.get("inputs") or []]
    return {"car": car, "name": meta["name"], "units": u, "messages": msgs, "ha_entities": ents,
            "inputs": inputs, "sources": sources, "device": device}


def test(req):
    _every_car(req)
    st = req.store
    m = st.mqtt
    body = req.json(required=False)
    if body:  # the test uses the saved settings
        raise bad_input({k: "Unknown field (the test uses the saved settings)." for k in body})
    host = m["host"]
    t0 = req.now
    if not host:
        res = {"ok": False, "error": "no_host", "message": "Set a broker host first.", "latency_ms": None}
    elif host.startswith(("fail", "auth", "slow")) or host.endswith(".invalid"):
        # made-up hosts that fail: fail... refuses, auth... refuses the user, slow... never answers
        code, words = (("auth_failed", "refused the user name or password") if host.startswith("auth") else
                       ("timeout", "did not answer in time") if host.startswith("slow") else
                       ("connection_refused", "refused the connection"))
        res = {"ok": False, "error": code, "message": f"{host}:{m['port']} {words}.", "latency_ms": None}
        with st.lock:
            m["status"]["last_error"] = code
            m["status"]["last_error_message"] = res["message"]
            m["status"]["last_error_ms"] = t0
    elif m["tls"] and m["pin_sha256"] and m["pin_sha256"].lower().startswith("00"):
        res = {"ok": False, "error": "pin_mismatch",
               "message": "The broker's certificate does not match the pinned SHA-256.", "latency_ms": None}
    else:
        res = {"ok": True, "error": None, "message": f"Connected to {host}:{m['port']} and published one test message.",
               "latency_ms": 8 + int(h01("mqtt", t0 // 1000) * 30),
               "topic": f"{m['namespace']}/test", "tls": m["tls"]}
    st.record(req.account, "mqtt-tested", "settings:mqtt",
              "Tested the MQTT broker: " + ("connected." if res["ok"] else res["error"] + "."))
    res["at_ms"] = t0
    return res


REDISCOVER_GAP_MS = 10_000  # the server's mqtt::REDISCOVER_GAP


def _device_origin(url):
    """The server's device_origin (crates/mqtt/src/render.rs): https://host[:port], lowercased, or None."""
    m = re.fullmatch(r"https://(\[[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*\]|[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*)"
                     r"(?::([0-9]{1,5}))?(?:[/?#].*)?", url.strip(), re.S)
    if not m or (m.group(2) is not None and not 1 <= int(m.group(2)) <= 65535):
        return None
    return "https://" + m.group(1).lower() + (f":{int(m.group(2))}" if m.group(2) else "")


def rediscover(req):
    """POST /settings/mqtt/rediscover: the running publisher sends every car again; 409 mqtt_off while off."""
    _every_car(req)
    st = req.store
    body = req.json(required=False)
    if body:  # it takes no body
        raise bad_input({k: "Unknown field (this takes no body)." for k in body})
    if not st.mqtt["enabled"]:
        raise conflict("mqtt_off", "MQTT publishing is off: turn it on first.")
    # one round at a time, as the server: on real time (its Instant), not the virtual clock, which --freeze-clock holds
    mono = int(time.monotonic() * 1000)
    last = getattr(st, "mqtt_rediscovered_mono_ms", None)
    if last is not None and mono - last < REDISCOVER_GAP_MS:
        raise throttled(max(1, -(-(REDISCOVER_GAP_MS - (mono - last)) // 1000)))
    st.mqtt_rediscovered_mono_ms = mono
    st.record(req.account, "mqtt-rediscovered", "settings:mqtt",
              "Sent every car to the MQTT broker again (Home Assistant discovery and values).")
    return {"ok": True, "at_ms": req.now}


# ------------------------------------------------------------------ network


def network(req):
    st = req.store
    ss = st.server_settings
    m = st.mqtt
    now = req.now
    geo_online = ss["geocode"]["mode"] == "online"
    geo_host = None
    if ss["geocode"].get("url"):
        geo_host = re.sub(r"^https?://([^/:]+).*$", r"\1", ss["geocode"]["url"])
    tiles_online = ss["tiles"]["mode"] == "online"
    from .system import geonames_download, tile_chosen_id, tile_hosts
    hosts = tile_hosts(ss["tiles"]) if tiles_online else []
    tile_host = hosts[0] if hosts else None
    return {
        "outbound": [
            {"purpose": "geocoding", "host": geo_host, "enabled": geo_online and bool(geo_host),
             "last_used_ms": now - 40 * 60_000 if geo_online and geo_host else None},
            {"purpose": "tiles", "host": tile_host, "hosts": hosts, "preset": tile_chosen_id(ss["tiles"]),
             "enabled": tiles_online,
             "last_used_ms": now - 3 * 60_000 if tiles_online else None},
            # the offline town list: the server downloads it by itself once a car exists (done a while ago here)
            {"purpose": "geonames_download", "host": "download.geonames.org", "enabled": True,
             "last_used_ms": geonames_download(req)["last_used_ms"]},
            {"purpose": "mqtt", "host": m["host"] or None, "enabled": bool(m["enabled"]),
             "last_used_ms": now - 1500 if m["enabled"] and tesla.every_car(req) else None},
            {"purpose": "release_check", "host": "api.github.com", "enabled": bool(ss["release_check"]["enabled"]),
             "last_used_ms": now - 6 * 3_600_000 if ss["release_check"]["enabled"] else None},
        ] + tesla.network_rows(req) + teslafi.network_rows(req) + teslamate.network_rows(req)
        + wall_connector.network_rows(req),
        "inbound": [{"purpose": "web", "port": 443, "tls": True}, {"purpose": "upload", "port": 10100, "tls": True}]
        + mqtt_broker.network_rows(req),
        "certificate": {"names": list(req.store.cert_names), "sha256": cert_sha256(req.store),
                        "own": bool(getattr(req.store, "cert_own", False))},
        "upload_address": bridge_address(req),
        "reached": {"host": req.headers.get("Host"),
                    "proxied": any(req.headers.get(h) for h in ("Forwarded", "Via", "X-Forwarded-For", "X-Forwarded-Host",
                                                                 "X-Forwarded-Proto", "X-Real-IP")),
                    "http2": True},  # (this one speaks HTTP/1.1: as a browser reaches the real one)
    }


def cert_sha256(st):
    """The SHA-256 of the certificate the dev server pretends to run with (a new one after each POST)."""
    return getattr(st, "cert_sha256", None) or DEV_CERT_SHA256


# the names of the home network, as the server's private_name (crates/ingest/src/server.rs)
HOME_NETS = [ipaddress.ip_network(n) for n in (
    "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16", "0.0.0.0/32",
    "::1/128", "::/128", "fc00::/7", "fe80::/9")]
HOME_ENDINGS = ("local", "lan", "home", "internal", "localdomain", "localhost", "intranet", "corp", "private", "arpa")


def private_name(n):
    """Whether a name says something of the home network: a new certificate leaves it out unless asked."""
    try:
        ip = ipaddress.ip_address(n)
    except ValueError:
        end = n.rpartition(".")[2]
        return n != "localhost" if "." not in n else end in HOME_ENDINGS or end.isdigit()
    ip = getattr(ip, "ipv4_mapped", None) or ip
    return any(ip in net for net in HOME_NETS)


def bridge_address(req):
    """The address the CAN Bridge sends logs to: the first of the saved host names, else of the certificate's, other
    than localhost, and the upload port."""
    st = req.store
    names = [n for n in st.server_settings["host_names"] + st.cert_names if n != "localhost"] or list(st.cert_names)
    host = f"[{names[0]}]" if ":" in names[0] else names[0]
    return f"https://{host}:10100/api/can/logs"


def bridge_fields(req, secret):
    """The three fields of the CAN Bridge app's "Second Sentry Six Manager" section, for a new token."""
    return {"address": bridge_address(req), "token": secret, "certificate_sha256": cert_sha256(req.store)}


def post_certificate(req):
    """A new self-signed certificate for localhost and the saved host names, the ones of the home network only with
    `cert_private_names` (as the real server makes it): the password again (and the two-step code), refused to an admin
    of some cars before anything else, while a move or restore runs, or with the owner's own certificate (`cert_own` on
    the store). A made-up SHA-256, new each time."""
    from . import car_control
    from .moving import _only, _reauth, _old_phase
    if not tesla.every_car(req):
        raise not_allowed("A new certificate cuts off every device that pins the old one: only an admin who sees every "
                          "car can make one.")
    st = req.store
    body = req.json(required=False) or {}
    _only(body, ("password", "two_step", "paired_pis"))
    if body.get("paired_pis") is not None and not isinstance(body["paired_pis"], bool):
        raise bad_input({"paired_pis": "Must be true or false."})
    _refuse_if_moving(req, _old_phase)
    # before the password, so a two-step code is not used up on a request that can't work
    if getattr(st, "cert_own", False):
        raise ApiError(409, "own_certificate",
                       "The server runs with your own certificate (the cert.pem you put in data/tls, its key sealed "
                       "into key.sealed at start), so it does not replace it. To change it, put the new cert.pem and "
                       "key.pem in data/tls and start the server again; for a certificate the server makes, delete "
                       "data/tls/cert.pem and start it again.")
    if not body.get("paired_pis") and car_control.pins_certificate(req):
        raise ApiError(409, "paired_pis",
                       "Paired Pis pin this certificate. After renewing, enter the new pin on each Pi (Sentry Mate "
                       "control > Pairing > Change broker password): until then it can't connect.")
    _reauth(req, body)
    with st.lock:
        st.cert_made = getattr(st, "cert_made", 0) + 1
        ss = st.server_settings
        names = ["localhost"] + [n for n in ss["host_names"]
                                 if n != "localhost" and (ss["cert_private_names"] or not private_name(n))]
        st.cert_names = names
        hexd = hashlib.sha256(f"sentry-mate dev certificate {st.cert_made}".encode()).hexdigest().upper()
        st.cert_sha256 = ":".join(hexd[i:i + 2] for i in range(0, 64, 2))
    st.record(req.account, "certificate-made", "server:certificate",
              f"Made a new certificate for {', '.join(names)}; its SHA-256 starts {st.cert_sha256[:11]}.")
    return {"names": list(names), "sha256": st.cert_sha256, "tls_pin": car_control.tls_pin(st.cert_sha256),
            "upload_address": bridge_address(req)}


def _refuse_if_moving(req, old_phase):
    st = req.store
    state = old_phase(st, req.now)[0]
    if state in ("moved", "done"):
        raise ApiError(409, "moved", "The data moved to another server: undo the move first.")
    if state in ("offered", "copying", "paused"):
        raise ApiError(409, "move_under_way",
                       "A move code is waiting or a new server is copying from here, and it uses this certificate's "
                       "SHA-256: cancel the move first, or make the new certificate after it.")


def register(router):
    router.add("/api/v1/settings/mqtt", GET=get_mqtt, PUT=put_mqtt, admin=("GET", "PUT"))
    router.add("/api/v1/settings/mqtt/status", GET=mqtt_status)
    router.add("/api/v1/settings/mqtt/preview", GET=preview)
    router.add("/api/v1/settings/mqtt/test", POST=test, admin=("POST",))
    router.add("/api/v1/settings/mqtt/rediscover", POST=rediscover, admin=("POST",))
    router.add("/api/v1/network", GET=network, admin=("GET",))
    router.add("/api/v1/network/certificate", POST=post_certificate, admin=("POST",))
