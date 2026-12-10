"""What came in on a connection, lately (crates/web/src/resources/feeds.rs, docs/ui-api.md "Integrations: Overview"):
`GET /api/v1/integrations/connections/{connection}/feed`, the ring of each connection's newest 2,000 items.

Made up from the clock, the same for the same time: each connection has items at a steady pace (a TeslaFi poll a
minute, a Tesla API request every 30 s, a local TeslaMate MQTT message every 2 s, a message published to the broker
every 5 s, a tile every 20 s, an address lookup every 3 minutes), item `i` at `i * pace`, its `seq` `i`, so the ring
grows by itself as the virtual clock runs and a page that asks `since` its newest gets what came after. A few are
errors (a 429 with its retry, a timeout); values are made up from the item's number. Only for an admin who sees every
car (403 not_allowed for an admin of some cars, who gets no `feed` event either); a position (lat, lon, TeslaMate's
topics that say where the car is) on an item that names no car is left out of it. An account removed has no ring
(404 no_feed).
"""

from __future__ import annotations

from ..errors import ApiError, not_allowed
from ..util import h01

CAPACITY = 2000
PAGE_MAX = 500
DEFAULT_LIMIT = 100

# connection kind: (pace in ms, offset in ms)
PACE = {"teslafi": 60_000, "tesla": 30_000, "teslamate_mqtt": 2_000, "mqtt": 5_000, "tiles": 20_000,
        "geocoding": 180_000, "wall_connector": 5_000, "mqtt_broker": 60_000}

TM_TOPICS = [("battery_level", lambda x: str(40 + int(x * 50))), ("state", lambda x: "online" if x < 0.7 else "asleep"),
             ("speed", lambda x: str(int(x * 110))), ("odometer", lambda x: f"{48_200 + x * 30:.1f}"),
             ("latitude", lambda x: f"{37.76 + x / 100:.5f}"), ("longitude", lambda x: f"{-122.43 + x / 100:.5f}"),
             ("charging_state", lambda x: "Disconnected" if x < 0.8 else "Charging"),
             ("outside_temp", lambda x: f"{8 + x * 6:.1f}"), ("plugged_in", lambda x: "true" if x > 0.8 else "false")]


def private_topic(name):
    """Whether a TeslaMate topic's value says where the car is or is going (crates/tmlocal: private_topic)."""
    n = name.lower()
    return any(w in n for w in ("latitude", "longitude", "location", "geofence")) or n.startswith("active_route")

MQTT_TOPICS = ["state", "soc", "range_km", "speed_kmh", "power_kw", "odometer_km", "charging", "location", "inside_temp"]


def kind_of(cid):
    if cid in ("teslamate_mqtt", "mqtt", "mqtt_broker", "tiles", "geocoding"):
        return cid
    for p in ("tesla:", "teslafi:", "wall_connector:"):
        if cid.startswith(p) and 0 < len(cid) - len(p) <= 64:
            return p[:-1]
    return None


def _car_of(req, cid, kind):
    """The car an input's items are about (the account's matched car), or None."""
    if kind == "tesla":
        a = req.store.tesla["accounts"].get(cid.split(":", 1)[1])
        cars = [x["match"] for x in (a or {}).get("cars", []) if x["match"] not in (None, "new", "leave_out")]
        return cars[0] if cars else None
    if kind == "teslafi":
        a = req.store.teslafi["accounts"].get(cid.split(":", 1)[1])
        cars = [x["match"] for x in (a or {}).get("cars", []) if x.get("match") not in (None, "new", "leave_out")]
        return cars[0] if cars else None
    if kind == "teslamate_mqtt":
        return "c3"
    return None


def _known(req, cid, kind):
    if kind == "tesla":
        return cid.split(":", 1)[1] in req.store.tesla["accounts"]
    if kind == "teslafi":
        return cid.split(":", 1)[1] in req.store.teslafi["accounts"]
    if kind == "wall_connector":
        return cid.split(":", 1)[1] in req.store.wallconnectors["items"]
    if kind == "mqtt_broker":
        from .mqtt_broker import set_up
        return set_up(req)
    return True


def newest(req, cid):
    """The newest item's number (its seq) of a connection now: 0 when it keeps none."""
    kind = kind_of(cid)
    if kind is None or not _known(req, cid, kind):
        return 0
    return req.now // PACE[kind]


def _item(req, cid, kind, i, car):
    pace = PACE[kind]
    at = i * pace - int(h01(cid, i, "jitter") * pace * 0.4)
    x = h01(cid, i)
    it = {"seq": i, "at_ms": at, "kind": "", "ok": True, "status": 200, "code": None, "message": None, "car": car,
          "fields": {}, "_private": []}
    f = it["fields"]
    if kind == "teslafi":
        it["kind"] = "poll"
        if x > 0.985:
            it.update(ok=False, status=429, code="rate_limited", message="TeslaFi asked us to wait")
            f["retry_after_s"] = 300
        elif x > 0.975:
            it.update(ok=False, status=None, code="timeout", message="TeslaFi did not answer within 20 s")
        else:
            state = "Driving" if x < 0.25 else "Charging" if x < 0.35 else "Idling" if x < 0.6 else "Sleeping"
            f.update(date=None, poll_ms=at - 20_000, data_id=9_100_000 + i // 2, state=state,
                     soc=round(30 + h01(cid, i // 60) * 60, 1), charging=state == "Charging",
                     charging_state="Charging" if state == "Charging" else "Disconnected",
                     odometer_km=round(48_200 + (i % 20_000) * 0.05, 1), new=i % 2 == 0)
            import datetime
            f["date"] = datetime.datetime.fromtimestamp((at - 20_000) / 1000, datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%S")
            if i % 2:
                it["code"] = "same"
            f["lat"], f["lon"] = round(37.76 + x / 100, 5), round(-122.43 + x / 100, 5)
            it["_private"] = ["lat", "lon"]
    elif kind == "tesla":
        k = "vehicle_list" if i % 4 == 0 else "token_refresh" if i % 480 == 7 else "vehicle_data"
        it["kind"] = k
        if x > 0.985:
            it.update(ok=False, status=429, code="rate_limited", message="Tesla asked us to wait")
            f["retry_after_s"] = 120
        elif k == "vehicle_list":
            f.update(vehicles=1, states=["online" if x < 0.6 else "asleep"])
        elif k == "token_refresh":
            pass
        elif x > 0.6:
            it.update(status=408, code="unavailable")
            f["state"] = "asleep_or_offline"
        else:
            f.update(state="online", soc=round(30 + h01(cid, i // 60) * 60, 1), charging=x < 0.1,
                     speed_kmh=round(x * 180, 1) if x < 0.4 else None, odometer_km=round(48_200 + (i % 20_000) * 0.03, 1),
                     location=x < 0.4)
            if f["speed_kmh"] is None:
                del f["speed_kmh"]
            if x < 0.4:
                f["lat"], f["lon"] = round(37.76 + x / 100, 5), round(-122.43 + x / 100, 5)
                it["_private"] = ["lat", "lon"]
        if k != "vehicle_data":
            it["car"] = None
    elif kind == "teslamate_mqtt":
        name, val = TM_TOPICS[i % len(TM_TOPICS)]
        it.update(kind="message", status=None)
        f.update(topic=f"teslamate/cars/1/{name}", name=name, value=val(x))
        if private_topic(name):
            it["_private"] = ["value"]
    elif kind == "mqtt":
        name = MQTT_TOPICS[i % len(MQTT_TOPICS)]
        it.update(kind="publish", status=None, car=None)
        f.update(topic=f"sentrymate/c1/{name}", bytes=2 + int(x * 30), retained=True)
        if x > 0.995:
            it.update(kind="connect", ok=False, code="connection_refused", message="The broker refused the connection")
            f.clear()
            f["retry_s"] = 5
    elif kind == "tiles":
        it.update(kind="tile", car=None)
        f["z"] = 10 + int(x * 7)
        if x > 0.9:
            it["status"] = 204
    elif kind == "wall_connector":
        # its reads of its own local API: vitals every 5 s, the others now and then; numbers and yes/no only
        k = "lifetime" if i % 60 == 1 else "version" if i % 360 == 2 else "wifi_status" if i % 120 == 3 else "vitals"
        it.update(kind=k, car=None)
        f["took_ms"] = 20 + int(x * 60)
        if x > 0.99:
            it.update(ok=False, status=None, code="timeout", message="It did not answer in time.")
        elif k == "vitals":
            plugged = h01(cid, i // 720) > 0.5
            f.update(contactor_closed=plugged and x < 0.9, vehicle_connected=plugged, grid_v=round(238 + x * 6, 1),
                     vehicle_current_a=round(x * 32, 1) if plugged else 0.0, handle_temp_c=round(18 + x * 12, 1),
                     session_energy_wh=round((i % 720) * 9.5, 1) if plugged else 0.0, evse_state=11 if plugged else 1)
        elif k == "lifetime":
            f.update(energy_wh=4_210_000 + i * 3, charge_starts=812 + i // 720, uptime_s=i * 5)
        elif k == "wifi_status":
            f.update(wifi_signal_strength=50 + int(x * 40), wifi_rssi=-70 + int(x * 25), internet=True)
    elif kind == "mqtt_broker":
        # sign-ins, refusals and disconnects: made-up clients and documentation addresses, never a password
        k = "connected" if i % 3 == 0 else "disconnected" if i % 3 == 1 else "refused"
        bridge = i % 2 == 0
        it.update(kind=k, status=None, car=None)
        f.update(login="b1" if bridge else "b2", client_id=f"{'canbridge' if bridge else 'sentryusb'}-{i % 7}",
                 ip=f"192.0.2.{20 + i % 5}")
        if k == "refused":
            it.update(ok=False, code="wrong_password", message="Wrong user name or password")
            f.pop("login")
        elif k == "disconnected":
            it.update(code="lost")
    elif kind == "geocoding":
        it.update(kind="lookup", car=None)
        if x > 0.95:
            it.update(ok=False, status=429, code="rate_limited", message="address server answered HTTP 429")
            f["retry_s"] = 600
    return it


def _matches(it, kind, ok, needle):
    if kind and it["kind"] != kind:
        return False
    if ok is not None and it["ok"] != ok:
        return False
    if not needle:
        return True
    hay = [it["kind"], it["code"] or "", it["message"] or ""]
    for k, v in it["fields"].items():
        if k in it["_private"]:
            continue
        hay.append(k)
        if isinstance(v, bool):
            hay.append("true" if v else "false")
        elif isinstance(v, (str, int, float)):
            hay.append(str(v))
    return any(needle in h.lower() for h in hay)


def feed(req):
    # only for an admin who sees every car: a ring is about any car, and its counts, newest seq and the pace of its
    # events would say when a car they may not see was busy or failing
    if req.account is None or req.account["cars"] != "all":
        raise not_allowed("What comes in on a connection is only for an admin who sees every car: it may be about "
                          "any car.")
    cid = req.params["connection"]
    kind = kind_of(cid)
    if kind is None:
        raise ApiError(404, "no_feed", "This connection keeps no list of what came in (a CAN Bridge's logs are in "
                                       "the car's logs).")
    limit = req.int_param("limit", DEFAULT_LIMIT, 1, PAGE_MAX)
    before = req.int_param("before", None, 1)
    since = req.int_param("since", None, 0)
    q = (req.q("q") or "").strip().lower()
    want_kind = req.q("kind")
    errors = req.q("errors")
    ok = False if errors == "true" else None
    if not _known(req, cid, kind):
        raise ApiError(404, "no_feed", "No such connection: it may have been removed.")
    n = newest(req, cid)
    car = _car_of(req, cid, kind)
    every = req.account is not None and req.account["cars"] == "all"

    def shown(it):
        if it["car"]:
            return req.store.sees(req.account, it["car"])
        return not it["_private"] or every
    first = max(1, n - CAPACITY + 1) if n else 1
    ring = [_item(req, cid, kind, i, car) for i in range(n, first - 1, -1)] if n else []
    now = req.now
    items, matching, nxt = [], 0, None
    kinds, minute, minute_err = {}, 0, 0
    for it in ring:
        kinds[it["kind"]] = kinds.get(it["kind"], 0) + 1
        if now - 60_000 < it["at_ms"] <= now + 60_000:
            minute += 1
            minute_err += 0 if it["ok"] else 1
        if not shown(it) or not _matches(it, want_kind, ok, q):
            continue
        matching += 1
        if (before is not None and it["seq"] >= before) or (since is not None and it["seq"] <= since):
            continue
        if len(items) < limit:
            items.append(it)
        elif nxt is None:
            nxt = items[-1]["seq"]
    out = []
    for it in items:
        it = dict(it)
        fields = dict(it["fields"])
        private = it.pop("_private")
        hide = bool(private) and not it["car"]
        if hide:
            for k in private:
                fields.pop(k, None)
        it["fields"] = fields
        it["location_hidden"] = hide
        out.append(it)
    # since the dev server's made-up start, three days back
    count = n - (now - 3 * 86_400_000) // PACE[kind] if n else 0
    errs = sum(1 for it in ring if not it["ok"])
    limited = sum(1 for it in ring if it["status"] == 429 or it["code"] == "rate_limited")
    return {
        "connection": cid, "kind": kind, "read_ms": now, "items": out, "next": nxt, "seq": n, "kept": len(ring),
        "capacity": CAPACITY, "matching": matching,
        "totals": {"count": count, "errors": errs, "rate_limited": limited,
                   "since_ms": ring[-1]["at_ms"] if ring else None, "last_minute": minute,
                   "last_minute_errors": minute_err,
                   "kinds": [{"kind": k, "count": v} for k, v in sorted(kinds.items(), key=lambda kv: (-kv[1], kv[0]))]},
    }


def seqs(req):
    """The `feed` live event's body: each connection's newest seq."""
    from .overview import overview
    # every ring, as the real server's: the map tiles and the address lookup keep one though the overview has no row for them
    ids = [c["id"] for c in overview(req)["connections"] if kind_of(c["id"])] + ["tiles", "geocoding"]
    return {"seqs": {cid: newest(req, cid) for cid in ids if newest(req, cid)}}


def register(router):
    router.add("/api/v1/integrations/connections/{connection}/feed", GET=feed, admin=("GET",))
