"""The built-in MQTT broker (docs/ui-api.md, "Integrations: Built-in MQTT broker"): MQTT over TLS on the web port, for
the CAN Bridge app and Sentry USB. Admins who see every car only, reads included.

Everything is made up and in memory: no broker runs here. Off and not set up at the start (nothing stored, as on the
real server); turning it on makes its setting. While it is on, each login a client is "connected" with (made-up client
ids and 192.0.2.x addresses) once it is a minute old, so the page has something to show. Passwords are `smq_` and
made-up random text, shown once; only their SHA-256 is kept.

Car control's logins (`kind: "carlink"`) are made where a Sentry USB is paired (`car_control`), not here: `--carlink-login` starts with
one (`carlink_login`). They are listed, and refused a new password or a removal.

Every change asks for the admin's own password again (`confirm_password`, and the two-step `code`), and is audited.
Helpers for the other resources: `network_rows`, `overview_row`, `set_up`.
"""

from __future__ import annotations

import base64
import hashlib
import re
import secrets

from ..errors import ApiError, bad_input, conflict, invalid, not_allowed, not_found
from .tesla import _only, _str, reconfirm

BASE = "/api/v1/integrations/mqtt-broker"
MAX_LOGINS = 16
MAX_READ = 8
OWN = "sentrymate"
BRIDGE = "canbridge"
PREFIX_RX = re.compile(r"[A-Za-z0-9_\-/]{1,64}")
EVERY_CAR = ("Only an admin who sees every car can read or change the built-in MQTT broker: its logins read every "
             "car's topics.")
LIMITS = {"clients": 32, "logins": MAX_LOGINS, "sessions_per_login": 4, "subscriptions": 32, "packet_bytes": 65536,
          "retained": 4096, "messages_per_s": 12000, "qos": 1}


def _t(req):
    st = req.store
    # (made once: of two first requests at the same time the second would put another login in the place of the one the
    # car's pairing was made with)
    with st.lock:
        if not hasattr(st, "mqtt_broker"):
            st.mqtt_broker = _with_carlink(req) if req.app.cfg.carlink_login else None
    return st


def carlink_login(b, car, name, now_ms):
    """The login car control makes for a car's paired Sentry USB, added to the broker `b`: (login, password)."""
    b["next_id"] += 1
    pw = _password()
    l = {"id": f"b{b['next_id']}", "name": f"Car control: {name}"[:64], "username": f"carlink-{car}-{secrets.token_hex(4)}",
         "kind": "carlink", "car": car, "access": "carlink", "prefix": None, "read": [], "created_ms": now_ms,
         "sha256": _sha(pw)}
    b["logins"].append(l)
    b["version"] += 1
    return l, pw


def _with_carlink(req):
    """A broker turned on two days ago, with a CAN Bridge's login and the first car's control link."""
    at = req.app.cfg.now_ms - 2 * 86_400_000
    b = {"version": 2, "enabled": True, "enabled_ms": at, "next_id": 1, "topics": {"enabled": False, "cars": {}},
         "logins": [{"id": "b1", "name": "CAN Bridge", "username": "can-bridge", "access": "bridge", "prefix": BRIDGE,
                     "read": [], "created_ms": at, "sha256": _sha(_password())}]}
    carlink_login(b, "c1", req.store.car_meta("c1")["name"], at)
    return b


def set_up(req):
    return _t(req).mqtt_broker is not None


def _every(req):
    if req.account is None or req.account["cars"] != "all":
        raise not_allowed(EVERY_CAR)


def prefix_ok(p):
    return (isinstance(p, str) and PREFIX_RX.fullmatch(p) is not None and not p.startswith("/")
            and not p.endswith("/") and "//" not in p)


def _overlap(a, b):
    return a == b or a.startswith(b + "/") or b.startswith(a + "/")


CMD = "sentrymate-cmd"
CMD_TAKEN = "sentrymate-cmd is kept for car control: choose another prefix."


def _is_cmd(p):
    return p.split("/")[0] == CMD


CAR_LEVELS = 14
OWN_TAKEN = "sentrymate itself holds every car's own prefix (sentrymate/<car>): choose another prefix."


def car_prefix_problem(p):
    """Why a car's prefix may not be `p` (any prefix by Sentry USB's rule, at most 14 levels, not sentrymate itself),
    or None."""
    if not prefix_ok(p) or len(p.split("/")) > CAR_LEVELS:
        return ("A car's prefix is 1 to 64 characters of A-Z a-z 0-9 _ - /, not starting or ending with /, at most "
                "14 levels (as Sentry USB takes it).")
    if _is_cmd(p):
        return CMD_TAKEN
    return OWN_TAKEN if p == OWN else None


def _bridges(logins):
    return [(l["name"], l["prefix"] or BRIDGE) for l in logins if l["access"] == "bridge"]


def _readers_below_own(logins):
    """The prefixes under sentrymate/ read-only logins list: a new car's default steps around them (as the server)."""
    return [q for l in logins if l["access"] == "read" for q in (l.get("read") or [])
            if q != OWN and q.startswith(f"{OWN}/")]


def _slug(name, taken, base_prefix=""):
    s = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")[:32].strip("-")
    out = s
    n = 2
    while out in taken:
        out = f"{s}-{n}"
        n += 1
    return out


def _clients(req, b):
    """Made-up clients: one per login older than a minute, while it is on."""
    if not b["enabled"]:
        return []
    out = []
    for i, l in enumerate(b["logins"]):
        if req.now - l["created_ms"] < 60_000 or l.get("disabled"):
            continue
        kind = {"bridge": "canbridge", "carlink": "sentryusb-control"}.get(l["access"], "sentryusb")
        out.append({"login": l["id"], "username": l["username"], "client_id": f"{kind}-{l['id']}",
                    "ip": f"192.0.2.{20 + i}", "since_ms": l["created_ms"] + 60_000,
                    "subscriptions": {"bridge": 0, "carlink": 1}.get(l["access"], 3)})
    return out


def _cars_view(req, b):
    streams = getattr(req.store, "live_streams", {}) or {}
    out = []
    for car, prefix in sorted(b["topics"]["cars"].items()):
        on = car in streams
        out.append({"car": car, "prefix": prefix, "live": b["enabled"] and b["topics"]["enabled"] and on,
                    "stream_on": on})
    return out


def view(req):
    b = _t(req).mqtt_broker
    from .integrations import cert_sha256
    names = list(req.store.cert_names)
    # (the saved host names first: the certificate may leave a name of the home network out)
    known = req.store.server_settings["host_names"] + names
    host = next((n for n in known if n != "localhost"), names[0] if names else None)
    port = 443
    url = (lambda s: f"{s}://[{host}]:{port}" if host and ":" in host else f"{s}://{host}:{port}" if host else None)
    sha = cert_sha256(req.store)
    if b is None:
        b = {"enabled": False, "version": 0, "enabled_ms": None, "logins": [], "topics": {"enabled": False, "cars": {}}}
        set_up_now = False
    else:
        set_up_now = True
    clients = _clients(req, b)
    bridge = next((l for l in b["logins"] if l["access"] == "bridge"), None)
    reader = next((l for l in b["logins"] if l["access"] == "read"), None)
    prefixes = list(b["topics"]["cars"].values()) + [l["prefix"] for l in b["logins"] if l["access"] == "bridge"]
    # Sentry USB's: the prefixes its read-only login may read (as the server)
    readable = lambda p: reader is not None and any(p == r or p.startswith(r + "/") for r in reader["read"])
    usb_prefixes = [p for p in prefixes if readable(p)] if reader else prefixes
    usb_prefix = (usb_prefixes or prefixes or [OWN])[0]
    on = b["enabled"]
    return {
        "enabled": on, "set_up": set_up_now, "version": b["version"], "enabled_ms": b["enabled_ms"], "port": port,
        "hosts": names, "certificate": {"sha256": sha, "own": bool(getattr(req.store, "cert_own", False))},
        "logins": [_login(req, l, sum(1 for c in clients if c["login"] == l["id"])) for l in b["logins"]],
        "topics": {"enabled": b["topics"]["enabled"], "cars": _cars_view(req, b)},
        "status": {
            "running": on, "clients": clients,
            "messages_per_min": 240 * len(clients) if on else 0,
            "messages_in": (req.now - (b["enabled_ms"] or req.now)) // 250 if on and clients else 0,
            "messages_out": (req.now - (b["enabled_ms"] or req.now)) // 500 if on and clients else 0,
            "retained": 2 * len(clients) + 3 * len(b["topics"]["cars"]) if on else 0,
            "dropped": 0, "refused": 0, "auth_failures": 0, "last_error": None,
        },
        "limits": dict(LIMITS),
        "paste": {
            "can_bridge": {"url": url("ssl"), "pin": sha, "prefix": bridge["prefix"] if bridge else BRIDGE,
                           "username": bridge["username"] if bridge else None},
            "sentry_usb": {"url": url("mqtts"), "pin": sha, "prefix": usb_prefix, "prefixes": usb_prefixes,
                           "prefix_readable": reader is None or readable(usb_prefix),
                           "username": reader["username"] if reader else None},
        },
    }


def _maker_gone(req, l):
    """Whether the account that made the login is no longer an admin who sees every car (None: not known)."""
    if not l.get("made_by"):
        return None
    from .auth import maker_now
    a = maker_now(req.store, l["made_by"], l["made_by_ms"])
    return a is None or a["cars"] != "all"


def left_by(req, a):
    """The logins in the answer of the account `a`: those it made that work on though their maker is gone."""
    b = _t(req).mqtt_broker
    if b is None or not b["enabled"]:
        return []
    return [{"kind": "mqtt_login", "id": l["id"], "name": l["name"], "car": None} for l in b["logins"]
            if l.get("made_by") == a["name"] and a["created_ms"] <= l["made_by_ms"] and _maker_gone(req, l)]


def notices(req):
    b = _t(req).mqtt_broker
    left = [l for l in b["logins"] if _maker_gone(req, l)] if b and b["enabled"] else []
    if not left:
        return []
    names = ", ".join(f"{l['name']} (made by {l['made_by']})" for l in left)
    return [{"code": "mqtt_login_maker_gone", "level": "warning",
             "message": f"The built-in MQTT broker still lets in {names}, though that account is no longer an admin who "
                        "sees every car. Give a login you use a new password, or remove it.",
             "since_ms": None, "fix_link": "/settings/integrations#mqtt-broker",
             "detail": {"logins": [l["id"] for l in left]}}]


def _login(req, l, connected):
    return {"id": l["id"], "name": l["name"], "username": l["username"], "access": l["access"],
            "kind": l.get("kind"), "car": l.get("car"), "disabled": bool(l.get("disabled")),
            "prefix": l["prefix"] if l["access"] == "bridge" else None,
            "read": list(l["read"]) if l["access"] == "read" else [], "created_ms": l["created_ms"],
            "connected": connected, "made_by": l.get("made_by"), "maker_gone": _maker_gone(req, l)}


def _password():
    return "smq_" + base64.urlsafe_b64encode(secrets.token_bytes(32)).decode().rstrip("=")


def _sha(p):
    return hashlib.sha256(p.encode()).hexdigest()


# ------------------------------------------------------------------ routes


def get(req):
    _every(req)
    return view(req)


def _topics(req, body, cur, logins=()):
    if not isinstance(body, dict):
        raise bad_input({"topics": "An object."})
    extra = sorted(set(body) - {"enabled", "cars"})
    if extra:
        raise bad_input({"topics": f"Unknown field {extra[0]}."})
    t = {"enabled": cur["enabled"], "cars": dict(cur["cars"])}
    if "enabled" in body:
        if not isinstance(body["enabled"], bool):
            raise bad_input({"topics.enabled": "true or false."})
        t["enabled"] = body["enabled"]
    if "cars" in body:
        if not isinstance(body["cars"], list):
            raise bad_input({"topics.cars": "A list."})
        out = {}
        bridges = _bridges(logins)
        for item in body["cars"]:
            car = item.get("car") if isinstance(item, dict) else None
            if not isinstance(car, str) or not req.ds.exists(car):
                raise invalid({"topics.cars": "No such car."})
            given = item.get("prefix")
            if given is not None and not isinstance(given, str):
                raise bad_input({"topics.cars": "A prefix is text."})
            if car in out:
                raise invalid({"topics.cars": "Each car once."})
            p = given.strip() if given is not None else cur["cars"].get(car)
            if p is None:
                name = req.store.car_meta(car)["name"]
                slug = _slug(name, set()) or car
                taken = list(out.values()) + [q for _, q in bridges] + _readers_below_own(logins)
                p = f"{OWN}/{slug}"
                n = 2
                while any(_overlap(p, q) for q in taken):
                    p = f"{OWN}/{slug}-{n}"
                    n += 1
            else:
                why = car_prefix_problem(p)
                if why:
                    raise invalid({"topics.cars": why})
                other = next((q for q in out.values() if _overlap(p, q)), None)
                if other:
                    raise invalid({"topics.cars": f"Another car is under {other}: two cars' prefixes never overlap "
                                                  "(one within the other)."})
                bridge = next(((n, q) for n, q in bridges if _overlap(p, q)), None)
                if bridge:
                    raise invalid({"topics.cars": f"The bridge login {bridge[0]} publishes under {bridge[1]}: choose "
                                                  "a prefix outside it."})
            out[car] = p
        t["cars"] = out
    return t


def put(req):
    body = req.json()
    _only(body, ("version", "enabled", "topics", "confirm_password", "code"))
    _every(req)
    v = body.get("version")
    if not isinstance(v, int) or isinstance(v, bool):
        raise bad_input({"version": "Send the version you loaded."})
    enabled = body.get("enabled")
    if enabled is not None and not isinstance(enabled, bool):
        raise bad_input({"enabled": "true or false."})
    reconfirm(req, body)
    st = _t(req)
    with st.lock:
        cur = st.mqtt_broker
        cur_v = cur["version"] if cur else 0
        if v != cur_v:
            raise ApiError(409, "stale_version", "Someone changed this since you loaded it. Load it again.",
                           extra={"version": cur_v})
        b = dict(cur) if cur else {"version": 0, "enabled": False, "enabled_ms": None, "next_id": 0, "logins": [],
                                   "topics": {"enabled": False, "cars": {}}}
        was_on = b["enabled"]
        topics_before = b["topics"]
        if enabled is not None:
            if enabled and not was_on:
                b["enabled_ms"] = req.now
            b["enabled"] = enabled
        if "topics" in body:
            b["topics"] = _topics(req, body["topics"], b["topics"], b["logins"])
        if cur is None and not b["enabled"]:
            return view(req)
        b["version"] = cur_v + 1
        st.mqtt_broker = b
        st.rev += 1
    if was_on != b["enabled"]:
        if b["enabled"]:
            st.record(req.account, "mqtt-broker-enabled", "settings:mqtt_broker",
                      "Turned the built-in MQTT broker on (MQTT over TLS on the web port).")
        else:
            st.record(req.account, "mqtt-broker-disabled", "settings:mqtt_broker",
                      "Turned the built-in MQTT broker off: its clients were disconnected.")
    if b["topics"] != topics_before:
        cars = ", ".join(f"{c} as {p}" for c, p in sorted(b["topics"]["cars"].items())) or "no car"
        st.record(req.account, "mqtt-broker-changed", "settings:mqtt_broker",
                  f"Changed Sentry Mate's CAN topics on the built-in MQTT broker: "
                  f"{'on' if b['topics']['enabled'] else 'off'}, {cars}.")
    return view(req)


def delete(req):
    from . import car_control
    body = req.json(required=False)
    _only(body, ("confirm_password", "code", "paired_pis"))
    if (body or {}).get("paired_pis") is not None and not isinstance(body["paired_pis"], bool):
        raise bad_input({"paired_pis": "Must be true or false."})
    _every(req)
    # (before the password, so a two-step code is not used up)
    if not (body or {}).get("paired_pis") and _t(req).mqtt_broker and car_control.pins_certificate(req):
        raise conflict("paired_pis", "A car is paired with its Sentry USB through this broker. Without it no command reaches the "
                                     "car, and each car must be paired again.")
    reconfirm(req, body)
    st = _t(req)
    with st.lock:
        before = st.mqtt_broker
        st.mqtt_broker = None
        st.rev += 1
    if before is not None:
        n = len(before["logins"])
        st.record(req.account, "mqtt-broker-disabled", "settings:mqtt_broker",
                  f"Turned the built-in MQTT broker off and removed it: its {n} login{'' if n == 1 else 's'} and "
                  "settings are deleted.")
    return {"deleted": True}


def add_login(req):
    body = req.json()
    _only(body, ("name", "access", "prefix", "read", "confirm_password", "code"))
    _every(req)
    name = (_str(body, "name") or "").strip()
    if not name or len(name) > 64:
        raise invalid({"name": "1 to 64 characters."})
    access = _str(body, "access")
    if access not in ("bridge", "read"):
        raise invalid({"access": "bridge or read."})
    prefix = _str(body, "prefix")
    read = body.get("read")
    if read is not None and not (isinstance(read, list) and all(isinstance(x, str) for x in read)):
        raise bad_input({"read": "A list of topic prefixes."})
    if access == "read" and prefix is not None:
        raise invalid({"prefix": "A read-only login has `read`, a list of prefixes."})
    if access == "bridge" and read is not None:
        raise invalid({"read": "A bridge login has one `prefix`."})
    reconfirm(req, body)
    st = _t(req)
    with st.lock:
        b = st.mqtt_broker
        if b is None:
            raise conflict("mqtt_broker_off", "Turn the built-in MQTT broker on first.")
        if len(b["logins"]) >= MAX_LOGINS:
            raise invalid({"name": "At most 16 logins: remove one first."})
        l = {"name": name, "access": access, "prefix": None, "read": [], "created_ms": req.now,
             "made_by": req.account["name"], "made_by_ms": req.now}
        if access == "bridge":
            p = prefix or BRIDGE
            if not prefix_ok(p):
                raise invalid({"prefix": "A topic prefix is 1 to 64 characters of A-Z a-z 0-9 _ - /, not starting "
                                         "or ending with /."})
            if p == OWN:
                raise invalid({"prefix": OWN_TAKEN})
            if _is_cmd(p):
                raise invalid({"prefix": CMD_TAKEN})
            car = next((q for q in b["topics"]["cars"].values() if _overlap(p, q)), None)
            if car:
                raise invalid({"prefix": f"Sentry Mate publishes a car's CAN topics under {car}: choose a prefix "
                                         "outside it."})
            if any(o["access"] == "bridge" and _overlap(o["prefix"], p) for o in b["logins"]):
                raise invalid({"prefix": "Another bridge login publishes under this prefix: give each bridge its "
                                         "own (canbridge-2, ...)."})
            l["prefix"] = p
        else:
            lst = read if read is not None else [OWN]
            if not lst or len(lst) > MAX_READ or not all(prefix_ok(p) for p in lst):
                raise invalid({"read": f"1 to {MAX_READ} prefixes, each 1 to 64 characters of A-Z a-z 0-9 _ - /."})
            if any(_is_cmd(p) for p in lst):
                raise invalid({"read": CMD_TAKEN})
            l["read"] = lst
        b["next_id"] += 1
        l["id"] = f"b{b['next_id']}"
        l["username"] = _slug(name, {x["username"] for x in b["logins"]}) or "client"
        pw = _password()
        l["sha256"] = _sha(pw)
        b["logins"].append(l)
        b["version"] += 1
        st.rev += 1
    what = (f"publish and read under {l['prefix']}" if access == "bridge"
            else f"read only under {', '.join(l['read'])}")
    st.record(req.account, "mqtt-broker-login-added", f"mqtt-broker:{l['id']}",
              f"Added the MQTT broker login {name} (user {l['username']}, {what}).")
    return {"login": _login(req, l, 0), "password": pw, "version": b["version"], "_created": True}


def _login_of(req):
    b = _t(req).mqtt_broker
    if b is None:
        raise not_found("no_such_login", "There is no such login.")
    l = next((x for x in b["logins"] if x["id"] == req.params["id"]), None)
    if l is None:
        raise not_found("no_such_login", "There is no such login.")
    return b, l


def _not_carlink(l):
    if l.get("kind") == "carlink":
        raise conflict("car_control_login", "Car control made this login for a paired Sentry USB: it is changed and "
                                            "removed there, not here.")


def reset_login(req):
    body = req.json(required=False)
    _only(body, ("confirm_password", "code"))
    _every(req)
    reconfirm(req, body)
    st = _t(req)
    with st.lock:
        b, l = _login_of(req)
        _not_carlink(l)
        pw = _password()
        l["sha256"] = _sha(pw)
        l["made_by"], l["made_by_ms"] = req.account["name"], req.now  # the login is this admin's now
        b["version"] += 1
        st.rev += 1
    st.record(req.account, "mqtt-broker-login-reset", f"mqtt-broker:{l['id']}",
              f"Gave the MQTT broker login {l['name']} a new password; its clients were disconnected.")
    return {"login": _login(req, l, 0), "password": pw, "version": b["version"]}


def remove_login(req):
    body = req.json(required=False)
    _only(body, ("confirm_password", "code"))
    _every(req)
    reconfirm(req, body)
    st = _t(req)
    with st.lock:
        b, l = _login_of(req)
        _not_carlink(l)
        b["logins"] = [x for x in b["logins"] if x["id"] != l["id"]]
        b["version"] += 1
        st.rev += 1
    st.record(req.account, "mqtt-broker-login-removed", f"mqtt-broker:{l['id']}",
              f"Removed the MQTT broker login {l['name']} (user {l['username']}): its clients were disconnected.")
    return {"deleted": True}


# ------------------------------------------------------------------ for the other resources


def network_rows(req):
    """The `/network` inbound row, once it was turned on."""
    b = _t(req).mqtt_broker
    return [] if b is None else [{"purpose": "mqtt_broker", "port": 443, "tls": True, "enabled": b["enabled"]}]


def overview_status(req):
    """(status, reason, clients, last_ok_ms) of its overview row, or None before it was turned on."""
    b = _t(req).mqtt_broker
    if b is None:
        return None
    if not b["enabled"]:
        return "off", "turned_off", [], None
    clients = _clients(req, b)
    if not clients:
        return "idle", "no_clients", [], None
    return "live", None, clients, max(c["since_ms"] for c in clients)


def register(router):
    allm = ("GET", "POST", "PUT", "PATCH", "DELETE")
    router.add(BASE, GET=get, PUT=put, DELETE=delete, admin=allm)
    router.add(BASE + "/logins", POST=add_login, admin=allm)
    router.add(BASE + "/logins/{id}", DELETE=remove_login, admin=allm)
    router.add(BASE + "/logins/{id}/password", POST=reset_login, admin=allm)
