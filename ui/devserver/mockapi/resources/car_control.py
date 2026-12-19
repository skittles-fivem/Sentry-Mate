"""Car control (docs/ui-api.md, "Car control: Pairing a Sentry USB"): pairing a car with the Sentry USB in it. Admins
who see the car only, reads included.

Everything is made up and in memory: no Sentry USB is paired and nothing is signed here. As on the real server nothing
is kept until a pairing starts; its login is one of the built-in MQTT broker's (`mqtt_broker.carlink_login`), which must
be on. A pinned pairing becomes `verified` 20 seconds later, as if the Sentry USB had answered. `--carlink-login` starts
with car c1 paired; `needs_repair(st, car)` is what a restored server looks like, for the tests. A pasted key is checked
for its prefix and its length, not for being a point of the curve.
"""

from __future__ import annotations

import base64
import hashlib
import re

from ..errors import bad_input, conflict, invalid
from . import mqtt_broker
from .tesla import DEV_PASSWORD, _only, _str, reconfirm

BASE = "/api/v1/cars/{car}/control/pairing"
STARTED_MS = 30 * 60_000
VERIFY_MS = 20_000
# made-up keys: the public keys of RFC 8032's first two test vectors
SM_KEY = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
PI_KEY = bytes.fromhex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c")


def _b64(b):
    return base64.urlsafe_b64encode(b).decode().rstrip("=")


def kid(key):
    return hashlib.sha256(key).digest()[:8].hex()


def fingerprint(key):
    s = base64.b32encode(hashlib.sha256(b"sentrymate-carlink-fp\0" + key).digest()[:20]).decode()
    return "-".join(s[i:i + 4] for i in range(0, 32, 4))


def _vin_h(vin):
    return hashlib.sha256(b"sentrymate-vin\0" + vin.encode()).digest()[:8].hex()


def _cars(req):
    """Car id -> {paired, started}, what waited too long dropped."""
    st = req.store
    with st.lock:
        if not hasattr(st, "car_pairings"):
            made = {}
            if req.app.cfg.carlink_login:
                l = next(x for x in mqtt_broker._t(req).mqtt_broker["logins"] if x.get("kind") == "carlink")
                made["c1"] = {"started": None, "paired": _pin(l["username"], PI_KEY, _vin_h("7SAYGDEE0SF000001"),
                                                              l["created_ms"])}
            st.car_pairings = made
    for car, p in list(st.car_pairings.items()):
        s = p["started"]
        if s and req.now >= s["started_ms"] + STARTED_MS:
            _remove_logins(st, lambda l: l["username"] == s["login"])
            p["started"] = None
            st.record(None, "car-link-removed", f"car:{car}", "Removed the unfinished pairing of "
                      f"{st.car_meta(car)['name']} with its Sentry USB, and its login.")
        d = p["paired"]
        if d and d["state"] == "pinned" and not d.get("silent") and req.now >= d["pinned_ms"] + VERIFY_MS:
            d.update(state="verified", verified_ms=d["pinned_ms"] + VERIFY_MS)
        if not p["paired"] and not p["started"]:
            del st.car_pairings[car]
    return st.car_pairings


def _pin(login, key, vin_h, now):
    return {"state": "pinned", "login": login, "key": key, "vin_h": vin_h, "pinned_ms": now, "verified_ms": None}


def needs_repair(st, car):
    st.car_pairings[car]["paired"].update(state="needs_repair", verified_ms=None)
    for l in st.mqtt_broker["logins"]:
        if l["username"] == st.car_pairings[car]["paired"]["login"]:
            l["disabled"] = True


def pins_certificate(req):
    """Whether a paired Sentry USB (or one being paired) pins the server's certificate."""
    return any(p["started"] or (p["paired"] and p["paired"]["state"] != "needs_repair") for p in _cars(req).values())


def tls_pin(sha256):
    """The made-up pin of the certificate with this SHA-256."""
    spki = hashlib.sha256(("spki " + str(sha256)).encode()).hexdigest().upper()
    return ":".join(spki[i:i + 2] for i in range(0, 64, 2))


def _pi_url(req, b):
    """The first saved host name, else name of the certificate, another machine can dial, as the server picks it."""
    for n in req.store.server_settings["host_names"] + b["hosts"]:
        if n != "localhost" and not n.endswith(".localhost") and "*" not in n and n != "::1" and not n.startswith("127."):
            return f"mqtts://[{n}]:{b['port']}" if ":" in n else f"mqtts://{n}:{b['port']}"
    return None


def _remove_logins(st, gone):
    b = getattr(st, "mqtt_broker", None)
    if b is None:
        return
    keep = [l for l in b["logins"] if l.get("kind") != "carlink" or not gone(l)]
    if len(keep) != len(b["logins"]):
        b["logins"] = keep
        b["version"] += 1


def _login(req, username):
    b = mqtt_broker._t(req).mqtt_broker
    l = next((x for x in (b or {}).get("logins", []) if x["username"] == username), None)
    if l is None:
        return None
    return {"id": l["id"], "username": username, "disabled": bool(l.get("disabled")),
            "connected": any(c["login"] == l["id"] for c in mqtt_broker._clients(req, b))}


def broker_on(req):
    """Whether the built-in broker, which carries every link, is on."""
    b = mqtt_broker._t(req).mqtt_broker
    return bool(b and b["enabled"])


def login_ok(req, car):
    """Whether the paired Sentry USB of a car can still sign in to the broker; None while none is paired."""
    d = (_cars(req).get(car) or {}).get("paired")
    if not d:
        return None
    l = _login(req, d["login"])
    return l is not None and not l["disabled"]


def view(req, car):
    p = _cars(req).get(car) or {"paired": None, "started": None}
    d, s = p["paired"], p["started"]
    b = mqtt_broker.view(req)
    return {
        "car": car,
        "state": d["state"] if d else "awaiting_pi_key" if s else "unpaired",
        "vin_h": s["vin_h"] if s else d["vin_h"] if d else None,
        "sentry_mate": {"key": "smk1:" + _b64(SM_KEY), "kid": kid(SM_KEY), "fingerprint": fingerprint(SM_KEY)}
        if s or (d and d["state"] != "needs_repair") else None,
        "pi": {"key": "spk1:" + _b64(d["key"]), "kid": kid(d["key"]), "fingerprint": fingerprint(d["key"]),
               "pinned_ms": d["pinned_ms"]} if d else None,
        "verified_ms": d["verified_ms"] if d else None,
        # (the code a Pi refused the check of its key with: this made-up one never does)
        "ping_refused": None,
        "login": _login(req, d["login"]) if d else None,
        "started": {"login": _login(req, s["login"]), "started_ms": s["started_ms"],
                    "expires_ms": s["started_ms"] + STARTED_MS} if s else None,
        "broker": {"enabled": b["enabled"], "url": _pi_url(req, b), "tls_pin": tls_pin(b["certificate"]["sha256"])},
    }


# ------------------------------------------------------------------ routes


def get(req):
    return view(req, req.params["car"])


def start(req):
    body = req.json()
    _only(body, ("vin", "confirm_password", "code"))
    car, st = req.params["car"], mqtt_broker._t(req)
    b = st.mqtt_broker
    if b is None or not b["enabled"]:
        raise conflict("mqtt_broker_off", "Turn the built-in MQTT broker on first.")
    p = _cars(req).get(car) or {"paired": None, "started": None}
    vin = _str(body, "vin")
    if vin is None:
        known = p["started"] or p["paired"]
        if not known:
            raise invalid({"vin": "Type the car's whole VIN (17 characters): this server keeps only its hash."})
        vin_h = known["vin_h"]
    else:
        vin = vin.strip().upper()
        if not re.fullmatch(r"[A-Z0-9]{17}", vin):
            raise invalid({"vin": "A VIN is 17 letters and digits."})
        if not vin.startswith(req.store.car_meta(car).get("vin_prefix") or ""):
            raise invalid({"vin": "That is not this car's VIN."})
        vin_h = _vin_h(vin)
    reconfirm(req, body)
    with st.lock:
        # (this car's older one goes once the new one is paired: it takes no second place)
        if sum(l.get("car") != car for l in b["logins"]) >= mqtt_broker.MAX_LOGINS:
            raise conflict("too_many_logins", "The built-in MQTT broker has 16 logins already: remove one first.")
        if p["started"]:
            _remove_logins(st, lambda l: l["username"] == p["started"]["login"])
        name = st.car_meta(car)["name"]
        l, pw = mqtt_broker.carlink_login(b, car, name, req.now)
        p["started"] = {"login": l["username"], "vin_h": vin_h, "started_ms": req.now}
        _cars(req)[car] = p
        st.rev += 1
    st.record(req.account, "car-link-pairing-started", f"car:{car}",
              f"Started pairing {name} with its Sentry USB (broker user {l['username']}, Sentry Mate's fingerprint "
              f"{fingerprint(SM_KEY)}).")
    return dict(view(req, car), password=pw, _created=True)


def _pi_key(body):
    text = _str(body, "pi_key")
    if text is None:
        raise bad_input({"pi_key": "Needed."})
    reason, why = None, "This is not a valid key."
    raw = b""
    if text.startswith("smk1:"):
        reason, why = "is_sm_key", "This is a Sentry Mate key; paste the Pi key here."
    elif not text.startswith("spk1:"):
        reason = "bad_prefix"
    elif not re.fullmatch(r"[A-Za-z0-9_-]*", text[5:]) or len(text[5:]) % 4 == 1:
        reason = "bad_base64"
    else:
        raw = base64.urlsafe_b64decode(text[5:] + "=" * (-len(text[5:]) % 4))
        reason = "bad_base64" if _b64(raw) != text[5:] else "bad_length" if len(raw) != 32 else None
    if reason:
        e = invalid({"pi_key": why})
        e.extra["reason"] = reason
        raise e
    return raw


def read_key(req):
    body = req.json()
    _only(body, ("pi_key",))
    key = _pi_key(body)
    return {"kid": kid(key), "fingerprint": fingerprint(key)}


NEEDS_REPAIR = ("needs_repair", "This server has no command key for this car (restored or moved). Pair it again.")
NOT_STARTED = ("pairing_not_started", "No pairing is waiting for the Pi's key (one not finished within 30 minutes is "
                                      "removed): start it again.")
NOT_PAIRED = ("not_paired", "This car is not paired with a Sentry USB.")
LOGIN_REMOVED = ("login_removed", "The Pi's login went with the built-in MQTT broker when that was removed. Pair the "
                                  "car again.")


def pin(req):
    body = req.json()
    _only(body, ("pi_key", "fingerprint", "fingerprint_matches", "login", "replace", "confirm_password", "code"))
    key = _pi_key(body)
    for f in ("login", "fingerprint"):
        if _str(body, f) is None:
            raise bad_input({f: "Required."})
    if body["fingerprint"] != fingerprint(key):
        raise invalid({"fingerprint": "That is another key's fingerprint: compare this key's."})
    for f in ("fingerprint_matches", "replace"):
        if body.get(f) is not None and not isinstance(body[f], bool):
            raise bad_input({f: "true or false."})
    if body.get("fingerprint_matches") is not True:
        raise invalid({"fingerprint_matches": "Compare the fingerprint with the one the Pi shows, and say that they "
                                              "match."})
    car, st = req.params["car"], req.store
    p = _cars(req).get(car) or {"paired": None, "started": None}
    d, s = p["paired"], p["started"]
    if body.get("replace"):
        if not d:
            raise conflict(*NOT_PAIRED)
        if d["state"] == "needs_repair":
            raise conflict(*NEEDS_REPAIR)
    elif not s:
        raise conflict(*NOT_STARTED)
    login = (d if body.get("replace") else s)["login"]
    if login != body["login"]:
        raise conflict("pairing_changed", "This car's pairing was started again since: the Pi has the other one's "
                                          "login. Look at it again.")
    if _login(req, login) is None:
        raise conflict(*LOGIN_REMOVED)
    reconfirm(req, body)
    name = st.car_meta(car)["name"]
    if body.get("replace"):
        if d["key"] == key:
            return view(req, car)
        p["paired"] = _pin(d["login"], key, d["vin_h"], req.now)
        st.record(req.account, "car-link-pi-key-replaced", f"car:{car}",
                  f"Replaced the key of {name}'s Sentry USB: its fingerprint is {fingerprint(key)}.")
    else:
        p.update(started=None, paired=_pin(s["login"], key, s["vin_h"], req.now))
        _remove_logins(st, lambda l: l["car"] == car and l["username"] != s["login"])
        st.record(req.account, "car-link-paired", f"car:{car}",
                  f"Paired {name} with its Sentry USB: Sentry Mate's fingerprint {fingerprint(SM_KEY)}, the Pi's "
                  f"{fingerprint(key)}.")
        from .car_control_settings import paired
        paired(st, req.account, car, not d)
    st.rev += 1
    return view(req, car)


def new_password(req):
    body = req.json()
    _only(body, ("confirm_password", "code"))
    car, st = req.params["car"], mqtt_broker._t(req)
    p = _cars(req).get(car)
    if not p:
        raise conflict(*NOT_PAIRED)
    d = p["paired"] or p["started"]
    if d.get("state") == "needs_repair":
        raise conflict(*NEEDS_REPAIR)
    b = st.mqtt_broker
    l = next((x for x in (b or {}).get("logins", []) if x["username"] == d["login"]), None)
    if l is None:
        raise conflict(*LOGIN_REMOVED)
    reconfirm(req, body)
    pw = mqtt_broker._password()
    l["sha256"] = mqtt_broker._sha(pw)
    b["version"] += 1
    st.rev += 1
    st.record(req.account, "car-link-password-reset", f"car:{car}",
              f"Gave the Sentry USB of {st.car_meta(car)['name']} a new broker password (user {l['username']}); it was "
              "disconnected.")
    return {"username": l["username"], "password": pw}


def unpair(req):
    """The password alone, never a two-step code. `started`: only the pairing not finished goes."""
    body = req.json(required=False)
    _only(body, ("started", "confirm_password"))
    if body.get("started") is not None and not isinstance(body["started"], bool):
        raise bad_input({"started": "true or false."})
    account = req.account
    req.account = {"password": account.get("password", DEV_PASSWORD)}
    try:
        reconfirm(req, body)
    finally:
        req.account = account
    car, st = req.params["car"], req.store
    if body.get("started"):
        p = _cars(req).get(car)
        if not p or not p["started"]:
            raise conflict(*NOT_STARTED)
        login = p["started"]["login"]
        p["started"] = None
        _remove_logins(st, lambda l: l["username"] == login)
        _cars(req)
        st.rev += 1
        st.record(req.account, "car-link-removed", f"car:{car}", "Cancelled the unfinished pairing of "
                  f"{st.car_meta(car)['name']} with its Sentry USB: its login was removed.")
        return {"deleted": True}
    if _cars(req).pop(car, None) is None:
        raise conflict(*NOT_PAIRED)
    _remove_logins(st, lambda l: l["car"] == car)
    st.rev += 1
    st.record(req.account, "car-link-removed", f"car:{car}",
              f"Unpaired {st.car_meta(car)['name']} from its Sentry USB: its broker login was removed.")
    return {"deleted": True}


def register(router):
    allm = ("GET", "POST", "PUT", "DELETE")
    router.add(BASE, GET=get, POST=start, PUT=pin, DELETE=unpair, admin=allm)
    router.add(BASE + "/key", POST=read_key, admin=allm)
    router.add(BASE + "/password", POST=new_password, admin=allm)
