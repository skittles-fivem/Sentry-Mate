"""Car control's settings (docs/ui-api.md, "Car control: Settings and permissions"): the switches, each car's groups, what
an account may do on a car, the steps it asks of itself, and turning it all off.

The rules are the server's (crates/web/src/control/perm.rs and settings.rs): everything is off until an admin turns it
on, a car only once it is paired (`car_control`); what only takes rights away or adds protection asks for the password,
anything else for a two-step code too. In memory, like the rest.
"""

from __future__ import annotations

import copy
import hashlib
import json
import re

from ..errors import ApiError, bad_input, conflict, invalid, no_such_car, not_allowed, not_found, stale_version
from ..util import DAY
from . import car_control
from .tesla import DEV_PASSWORD, _only, reconfirm

# the verbs a person can send, `name:tier`, `!` for admins only (a test compares them with the server's own registry)
VERBS = {
    "security": "lock:0 auto-secure:1 sentry-on:0 sentry-off:2 guest-mode:1 pin-to-drive:2! pin-to-drive-reset:2!",
    "access": "unlock:2 remote-start:2! frunk-open:2 trunk-open:2 trunk-close:1 trunk-stop:0 door-open:2 "
              "door-close:1 tonneau:2 windows-vent:2 sunroof:2 homelink:2",
    "charging": "charge-port-open:0 charge-port-close:1 charge-cable-unlatch:1 charge-start:0 charge-stop:0 "
                "set-charge-limit:0 set-charging-amps:0",
    "comfort": "climate-on:0 climate-off:0 climate-set-temp:0 defrost-max:0 battery-precondition:0 seat-heater:0 "
               "seat-cooler:0 auto-seat-climate:0 steering-heater:0 climate-keeper:1 bioweapon-mode:0 "
               "cabin-overheat:0 cop-temp:0 windows-close:0 warmup-test-start:0 warmup-test-stop:0",
    "schedules": "sched-add:0 sched-edit:1 sched-delete:1 warmup-set:1",
    "alerts": "honk:1 flash:1",
    "media": "media-toggle:0 media-next:0 media-prev:0 media-fav-next:0 media-fav-prev:0 volume:0",
    "software": "sw-update-schedule:2! sw-update-cancel:1!",
    "admin": "keep-accessory:1! low-power-mode:1! speed-limit-set:1! speed-limit-activate:2! "
             "speed-limit-deactivate:2! speed-limit-clear-pin:2! valet-mode:2! valet-reset-pin:2! "
             "set-vehicle-name:1! key-add:2! key-remove:2! key-temporary:2!",
}
ADMIN_GROUPS = ("software", "admin")
CATALOG = [{"group": g, "admin_only": g in ADMIN_GROUPS,
            "verbs": [{"verb": v.split(":")[0], "tier": int(v.split(":")[1].rstrip("!")), "admin_only": v.endswith("!")}
                      for v in text.split()]} for g, text in VERBS.items()]
ROW = {v["verb"]: dict(v, group=g["group"]) for g in CATALOG for v in g["verbs"]}
NAMES = set(ROW) | {"wake"}
SLOT = re.compile(r"cc-[0-9a-f]{8}")
FLAGS = ("enabled", "remote_start", "key_mgmt", "key_temporary", "schedules", "car_code")
GAINED_MS = 7 * DAY
PAIRED = ("pinned", "verified", "pi_key_mismatch")


def _steps():
    return {"password": False, "code": False}


def _car():
    return {"enabled": False, "groups": [], "verbs_off": [], "remote_start": False, "key_mgmt": False,
            "key_temporary": False, "schedules": False, "auto_off": None, "car_code": False, "min": _steps(),
            "admin_cc": {}, "grants": {}}


def _settings(st):
    if not hasattr(st, "car_control"):
        st.car_control = {"enabled": False, "outside_password": True, "steps": {}, "cars": {}, "admin_gained": []}
    return st.car_control


def _of(s, car):
    return s["cars"].get(car) or _car()


def _version(shown):
    return int(hashlib.sha256(json.dumps(shown, sort_keys=True).encode()).hexdigest()[:12], 16) or 1


def _pairing(req, car):
    """The car's pairing in one word, turning its control off by itself when that needs a repair."""
    state = car_control.view(req, car)["state"]
    c = _settings(req.store)["cars"].get(car)
    if state == "needs_repair" and c and c["enabled"] and not c["auto_off"]:
        c["auto_off"] = "needs_repair"
    return state


def paired(st, account, car, first):
    """Pairing again wiped the car codes on the Sentry USB, so the slots known here go; a car that was not paired starts
    with its control off too."""
    before = _settings(st)
    after = copy.deepcopy(before)
    c = after["cars"].get(car)
    if c:
        if first:
            c.update(enabled=False, auto_off=None)
        c["admin_cc"] = {}
        for g in c["grants"].values():
            g["cc_slot"] = None
    _save(st, account, before, after)


def _cars_seen(req):
    ds, cars = req.app.ds, req.account["cars"]
    return list(ds.featured) if cars == "all" else [c for c in cars if ds.exists(c)]


# ------------------------------------------------------------------ the rules


def _expired(g, now):
    return g["expires_ms"] is not None and now >= g["expires_ms"]


def _role(req, s, a, car):
    if not req.store.sees(a, car):
        return None
    if a["role"] == "admin":
        return "admin"
    g = _of(s, car)["grants"].get(a["id"])
    return g["role"] if g and not _expired(g, req.now) else None


def _minimum(s, a, car):
    c = _of(s, car)
    g = c["grants"].get(a["id"]) if a["role"] != "admin" else None
    return {k: c["min"][k] or bool(g and g["min"][k]) for k in ("password", "code")}


def _asked(s, a, car):
    c, own, least = _of(s, car), s["steps"].get(a["id"]) or _steps(), _minimum(s, a, car)
    slot = c["admin_cc"].get(a["id"]) if a["role"] == "admin" else (c["grants"].get(a["id"]) or {}).get("cc_slot")
    return {"password": own["password"] or least["password"], "code": own["code"] or least["code"],
            "car_code": c["car_code"], "slot": bool(slot)}


def _lower(b, a):
    return any(b[k] and not a[k] for k in ("password", "code"))


def _more(b, a):
    """Whether the grant `a` gives more than `b` did."""
    far = 1 << 60
    return (a["role"] == "driver" and b["role"] != "driver" or bool(set(a["groups"]) - set(b["groups"]))
            or bool(set(a["allow"]) - set(b["allow"])) or bool(set(b["deny"]) - set(a["deny"]))
            or ("none", "view", "edit").index(a["sched"]) > ("none", "view", "edit").index(b["sched"])
            or a["t2"] and not b["t2"] or a["cc_slot"] is not None and a["cc_slot"] != b["cc_slot"]
            or _lower(b["min"], a["min"]) or (a["expires_ms"] or far) > (b["expires_ms"] or far))


def _asks_code(before, after):
    """Whether a change allows anything that was not, or protects less: only then a two-step code is asked for too."""
    if after["enabled"] and not before["enabled"] or before["outside_password"] and not after["outside_password"]:
        return True
    if any(_lower(s, after["steps"].get(a) or _steps()) for a, s in before["steps"].items()):
        return True
    for car in set(before["cars"]) | set(after["cars"]):
        b, a = _of(before, car), _of(after, car)
        if any(a[k] and not b[k] for k in FLAGS if k != "car_code") or b["car_code"] and not a["car_code"]:
            return True
        if set(a["groups"]) - set(b["groups"]) or set(b["verbs_off"]) - set(a["verbs_off"]) or _lower(b["min"], a["min"]):
            return True
        if b["auto_off"] and not a["auto_off"] or any(b["admin_cc"].get(k) != v for k, v in a["admin_cc"].items()):
            return True
        if any(k not in b["grants"] or _more(b["grants"][k], g) for k, g in a["grants"].items()):
            return True
    return False


def _password_alone(req, body):
    account = req.account
    req.account = {"password": account.get("password", DEV_PASSWORD)}
    try:
        reconfirm(req, body)
    finally:
        req.account = account


def _change(req, body, f):
    """`f` made on the settings once it was confirmed as far as it asks for, and written in the audit log."""
    st = req.store
    before = _settings(st)
    after = copy.deepcopy(before)
    f(after)
    if _asks_code(before, after):
        reconfirm(req, body)
    else:
        _password_alone(req, body)
    _save(req.store, req.account, before, after)


def _save(st, account, before, after):
    for car, c in list(after["cars"].items()):
        if c != _of(before, car):
            for a in [a for a in c["grants"] if a not in st.accounts or not st.sees(st.accounts[a], car)]:
                del c["grants"][a]
        if c == _car():
            del after["cars"][car]
    after["steps"] = {a: s for a, s in after["steps"].items() if s != _steps()}
    if after == before:
        return
    with st.lock:
        st.car_control = after
        st.rev += 1
    _audit(st, account, before, after)


def _audit(st, account, b, a):
    def name(i):
        return st.accounts[i]["name"] if i in st.accounts else "an account no longer here"

    if b["enabled"] != a["enabled"]:
        st.record(account, "car-control-switched", "settings:car_control",
                  f"Turned car control {'on' if a['enabled'] else 'off'} for every car.")
    if b["outside_password"] != a["outside_password"]:
        st.record(account, "car-control-switched", "settings:car_control", "Risky car commands from outside the home network "
                  f"{'now ask' if a['outside_password'] else 'no longer ask'} for the password, on every car.")
    for i in sorted(set(b["steps"]) | set(a["steps"])):
        x, y = b["steps"].get(i) or _steps(), a["steps"].get(i) or _steps()
        if x != y:
            st.record(account, "car-control-steps-changed", f"account:{i}",
                      f"Risky car commands of {name(i)} now ask for {_said(y)} (their own choice), before {_said(x)}.")
    for car in sorted(set(b["cars"]) | set(a["cars"])):
        x, y, n = _of(b, car), _of(a, car), st.car_meta(car)["name"]
        said = [f"{k.replace('_', ' ')} {'on' if y[k] else 'off'}" for k in FLAGS if x[k] != y[k]]
        said += [f"{k.replace('_', ' ')} from {', '.join(x[k]) or 'none'} to {', '.join(y[k]) or 'none'}"
                 for k in ("groups", "verbs_off") if x[k] != y[k]]
        if x["auto_off"] and not y["auto_off"] and x["enabled"] == y["enabled"]:
            said.append("control on")
        if x["min"] != y["min"]:
            said.append(f"risky commands ask everyone for {_said(y['min'])}, before {_said(x['min'])}")
        if any(x["admin_cc"].get(i) != v for i, v in y["admin_cc"].items()):
            said.append("an admin's car-code slot set")
        if set(x["admin_cc"]) - set(y["admin_cc"]):
            said.append("an admin's car-code slot removed")
        if said:
            st.record(account, "car-control-changed", f"car:{car}", f"Changed the control of {n}: {'; '.join(said)}.")
        for i in sorted(set(x["grants"]) | set(y["grants"])):
            g, h = x["grants"].get(i), y["grants"].get(i)
            if g != h:
                st.record(account, "car-control-grant-changed", f"account:{i}",
                          f"Changed what {name(i)} may do with {n}: from {_grant_said(g)} to {_grant_said(h)}.", car=car)


def _said(s):
    return " and ".join(w for k, w in (("password", "the password"), ("code", "a 2FA code")) if s[k]) or "nothing more"


def _grant_said(g):
    if g is None:
        return "nothing"
    if g["role"] == "viewer":
        return "viewer"
    return f"driver (groups: {', '.join(g['groups']) or 'none'})" + ("; risky commands too" if g["t2"] else "")


# ------------------------------------------------------------------ reading a body


def _obj(at, v):
    if not isinstance(v, dict):
        raise bad_input({at: "Must be an object."})
    return v


def _fields(at, v, allowed):
    for k in _obj(at, v):
        if k not in allowed:
            raise bad_input({f"{at}.{k}": "Unknown field."})


def _bools(at, v, keys):
    for k in keys:
        if k in v and not isinstance(v[k], bool):
            raise bad_input({f"{at}.{k}": "Must be true or false."})


def _steps_of(at, v):
    _fields(at, v, ("password", "code"))
    _bools(at, v, ("password", "code"))
    return v


def _names(at, v, known, why):
    if not isinstance(v, list) or not all(isinstance(n, str) for n in v):
        raise bad_input({at: "Must be a list of names."})
    for n in v:
        if n not in known:
            raise bad_input({at: why.format(n)})
    return sorted(set(v))


def _named_cars(req, body, key):
    given = _obj(key, body.get(key, {}))
    for car in given:
        if not req.app.ds.exists(car) or not req.store.sees(req.account, car):
            raise no_such_car()
    return given


def _asked_version(body, current):
    if not isinstance(body.get("version"), int):
        raise bad_input({"version": "Required: the version you loaded."})
    if body["version"] != current:
        raise stale_version(current)


# ------------------------------------------------------------------ GET and PUT /settings/car-control


def _settings_version(s, cars):
    return _version([s["enabled"], s["outside_password"], [[c, {k: v for k, v in _of(s, c).items() if k not in ("grants", "admin_cc")}]
                                    for c in cars]])


def _grant_view(req, g):
    """A grant, who gave it only for an admin who may know of that account."""
    from .auth import _account_seen
    by = g and req.store.accounts.get(g["by"])
    known = req.account["cars"] == "all" or (by and _account_seen(req, by))
    return g and dict(g, by=g["by"] if known else None)


def view(req):
    from . import car_commands
    from .auth import _account_seen
    st, s = req.store, _settings(req.store)
    seen = _cars_seen(req)
    pairing = {c: _pairing(req, c) for c in seen}
    people = sorted((a for a in st.accounts.values() if _account_seen(req, a)), key=lambda a: a["name"].lower())
    hidden = [a for a in st.accounts.values() if not _account_seen(req, a)]
    cars = []
    for car in seen:
        c, who = _of(s, car), []
        for a in people:
            role = _role(req, s, a, car)
            g = c["grants"].get(a["id"]) if a["role"] != "admin" and st.sees(a, car) else None
            if role or g:
                who.append({"account": a["id"], "name": a["name"], "two_step": bool(a.get("two_step")), "role": role,
                            "grant": _grant_view(req, g), "steps": _asked(s, a, car)})
        cars.append(dict({k: v for k, v in c.items() if k not in ("grants", "admin_cc")}, car=car,
                         pairing=pairing[car], who=who, login_ok=car_control.login_ok(req, car),
                         pi=car_commands.own_switches(req.app, car) if pairing[car] in PAIRED else None, others=any(_role(req, s, a, car) for a in hidden)))
    return {"version": _settings_version(s, seen), "enabled": s["enabled"], "can_turn_on": req.account["cars"] == "all",
            "outside_password": s["outside_password"],
            "broker_on": car_control.broker_on(req), "groups": CATALOG, "cars": cars}


def put(req):
    body = req.json()
    _only(body, ("version", "enabled", "outside_password", "cars", "confirm_password", "code"))
    for k in ("enabled", "outside_password"):
        if k in body and not isinstance(body[k], bool):
            raise bad_input({k: "Must be true or false."})
    given = _named_cars(req, body, "cars")
    for car, p in given.items():
        at = f"cars.{car}"
        _fields(at, p, FLAGS + ("groups", "verbs_off", "auto_off", "min"))
        _bools(at, p, FLAGS)
        if p.get("auto_off") is not None:
            raise bad_input({f"{at}.auto_off": "Only the server sets it: null turns the car back on."})
        if "groups" in p:
            p["groups"] = _names(f"{at}.groups", p["groups"], VERBS, 'There is no group "{}" to turn on.')
        if "verbs_off" in p:
            p["verbs_off"] = _names(f"{at}.verbs_off", p["verbs_off"], NAMES, 'There is no command "{}".')
        _steps_of(f"{at}.min", p.get("min", {}))
    pairing = {c: _pairing(req, c) for c in given}

    def change(s):
        _asked_version(body, _settings_version(s, _cars_seen(req)))
        if body.get("enabled") and not s["enabled"] and req.account["cars"] != "all":
            raise not_allowed("Only an admin who sees every car can turn car control on.")
        if body.get("outside_password") is False and s["outside_password"] and req.account["cars"] != "all":
            raise not_allowed("Only an admin who sees every car can turn this off.")
        s["enabled"] = body.get("enabled", s["enabled"])
        s["outside_password"] = body.get("outside_password", s["outside_password"])
        for car, p in given.items():
            c = s["cars"].setdefault(car, _car())
            if p.get("enabled") and not c["enabled"] or "auto_off" in p and c["auto_off"]:
                if pairing[car] in ("unpaired", "awaiting_pi_key"):
                    raise conflict(*car_control.NOT_PAIRED)
                if pairing[car] == "needs_repair":
                    raise conflict(*car_control.NEEDS_REPAIR)
                c["auto_off"] = None
            c["min"].update(p.get("min", {}))
            c.update({k: v for k, v in p.items() if k not in ("min", "auto_off")})

    _change(req, body, change)
    return view(req)


# ------------------------------------------------------------------ off


def all_off(req):
    body = req.json(required=False)
    _only(body, ("confirm_password",))
    _change(req, body, lambda s: s.update(enabled=False))
    return {"enabled": False}


def car_off(req):
    body = req.json(required=False)
    _only(body, ("confirm_password",))
    car = req.params["car"]
    _change(req, body, lambda s: car in s["cars"] and s["cars"][car].update(enabled=False))
    return {"car": car, "enabled": False}


# ------------------------------------------------------------------ GET and PUT /account/car-control


def sched_level(req, s, a, car):
    """What the account may do in the car's Schedules tab (perm.rs may_view_sched): "none", "view" or "edit"."""
    c = _of(s, car)
    if not _role(req, s, a, car) or not (s["enabled"] and c["enabled"] and "schedules" in c["groups"]):
        return "none"
    return "edit" if a["role"] == "admin" else c["grants"][a["id"]]["sched"]


def _risky(s, a, car):
    """Whether the account may be allowed what opens the car: an admin, or a driver given those too."""
    g = _of(s, car)["grants"].get(a["id"])
    return a["role"] == "admin" or bool(g) and g["role"] == "driver" and g["t2"]


def own(req):
    s, me = _settings(req.store), req.account
    cars = [{"car": c, "role": _role(req, s, me, c), "risky": _risky(s, me, c), "min": _minimum(s, me, c), "car_code": _of(s, c)["car_code"],
             "sched": sched_level(req, s, me, c), "paired": c in s["cars"] or _pairing(req, c) in PAIRED + ("needs_repair",)}
            for c in _cars_seen(req) if _role(req, s, me, c)]
    return {"steps": s["steps"].get(me["id"]) or _steps(), "two_step": bool(me.get("two_step")),
            "outside_password": s["outside_password"], "cars": cars}


def put_own(req):
    body = req.json()
    _only(body, ("steps", "confirm_password", "code"))
    p = _steps_of("steps", body.get("steps"))
    if not own(req)["cars"]:
        raise not_allowed("Your account controls no car.")

    def change(s):
        mine = s["steps"].setdefault(req.account["id"], _steps())
        if p.get("code") and not mine["code"] and not req.account.get("two_step"):
            raise invalid({"steps.code": "Set up two-step sign-in for your account first."})
        mine.update(p)

    _change(req, body, change)
    return own(req)


# ------------------------------------------------------------------ GET and PUT /accounts/{account}/car-control


def _account(req):
    from .auth import _account_seen
    a = req.store.accounts.get(req.params["account"])
    if a is None or not _account_seen(req, a):
        raise not_found("no_such_account", "There is no such account.")
    return a, [c for c in _cars_seen(req) if req.store.sees(a, c)]


def _account_version(s, a, cars):
    return _version([a["role"], [[c, _of(s, c)["grants"].get(a["id"]), _of(s, c)["admin_cc"].get(a["id"])]
                                 for c in cars]])


def account(req):
    a, shared = _account(req)
    s = _settings(req.store)
    cars = []
    for car in shared:
        c = _of(s, car)
        cars.append({"car": car, "pairing": _pairing(req, car), "role": _role(req, s, a, car), "on": s["enabled"] and c["enabled"] and not c["auto_off"],
                     "groups": c["groups"], "grant": _grant_view(req, c["grants"].get(a["id"])), "admin_cc": c["admin_cc"].get(a["id"]),
                     "min": c["min"], "car_code": c["car_code"], "steps": _asked(s, a, car)})
    return {"account": a["id"], "name": a["name"], "admin": a["role"] == "admin", "own": a["id"] == req.account["id"],
            "two_step": bool(a.get("two_step")), "version": _account_version(s, a, shared), "cars": cars}


def _read_grant(req, at, v):
    _fields(at, v, ("role", "groups", "allow", "deny", "sched", "t2", "cc_slot", "min", "expires_ms"))
    role, sched = v.get("role"), v.get("sched") or "none"
    if role not in ("none", "viewer", "driver"):
        raise bad_input({f"{at}.role": "Must be none, viewer or driver."})
    if role == "none":
        for k in v:
            if k != "role":
                raise bad_input({f"{at}.{k}": 'Nothing more with "role": "none".'})
        return None
    _bools(at, v, ("t2",))
    if sched not in ("none", "view", "edit"):
        raise bad_input({f"{at}.sched": "Must be none, view or edit."})
    given = [g for g in VERBS if g not in ADMIN_GROUPS and g != "schedules"]
    g = {"role": role, "sched": sched, "t2": v.get("t2", False), "cc_slot": v.get("cc_slot"),
         "groups": _names(f"{at}.groups", v.get("groups", []), given, 'The group "{}" can\'t be given to a driver.'),
         "allow": _names(f"{at}.allow", v.get("allow", []), NAMES, 'There is no command "{}".'),
         "deny": _names(f"{at}.deny", v.get("deny", []), NAMES, 'There is no command "{}".'),
         "min": dict(_steps(), **_steps_of(f"{at}.min", v.get("min", {}))), "expires_ms": v.get("expires_ms")}
    for n in g["allow"]:
        if n in ROW and (ROW[n]["admin_only"] or ROW[n]["group"] == "schedules"):
            raise bad_input({f"{at}.allow": f'"{n}" can\'t be given to a driver by name.'})
    if role == "viewer" and (g["groups"] or g["allow"] or g["t2"]):
        raise bad_input({f"{at}.role": "A viewer can't be given commands: make them a driver."})
    if role == "viewer" and sched == "edit":
        raise bad_input({f"{at}.sched": "A viewer can see the schedules, not change them."})
    if g["cc_slot"] is not None and not (isinstance(g["cc_slot"], str) and SLOT.fullmatch(g["cc_slot"])):
        raise bad_input({f"{at}.cc_slot": SLOT_FORM})
    if g["expires_ms"] is not None and (not isinstance(g["expires_ms"], int) or isinstance(g["expires_ms"], bool)):
        raise bad_input({f"{at}.expires_ms": "Must be a time in ms."})
    return g


SLOT_FORM = "A car-code slot is cc- and 8 characters (0-9, a-f), as the Pi shows it."


def put_account(req):
    a, shared = _account(req)
    body = req.json()
    _only(body, ("version", "cars", "admin_cc", "confirm_password", "code"))
    grants = {c: _read_grant(req, f"cars.{c}", g) for c, g in _named_cars(req, body, "cars").items()}
    slots = _named_cars(req, body, "admin_cc")
    for c, slot in slots.items():
        if slot is not None and not (isinstance(slot, str) and SLOT.fullmatch(slot)):
            raise bad_input({f"admin_cc.{c}": SLOT_FORM})
    mine = a["id"] == req.account["id"]
    if mine and grants:
        raise not_allowed("You can't change your own rights: ask another admin.")
    if not mine and slots:
        raise not_allowed("An admin's car-code slot is theirs to set.")
    if any(c not in shared for c in grants):
        raise no_such_car()

    def change(s):
        _asked_version(body, _account_version(s, a, shared))
        for car, g in grants.items():
            if g and a["role"] == "admin":
                raise invalid({f"cars.{car}": "An admin can use everything turned on for the car already."})
            c = s["cars"].setdefault(car, _car())
            was = c["grants"].pop(a["id"], None)
            if g is None:
                continue
            if was and dict(g, by=was["by"], at_ms=was["at_ms"]) == was:
                g = was
            elif _expired(g, req.now) and (was is None or was["expires_ms"] != g["expires_ms"]):
                raise bad_input({f"cars.{car}.expires_ms": "That time is past already."})
            c["grants"][a["id"]] = dict({"by": req.account["id"], "at_ms": req.now}, **g)
        for car, slot in slots.items():
            c = s["cars"].setdefault(car, _car())
            c["admin_cc"].pop(a["id"], None)
            if slot:
                c["admin_cc"][a["id"]] = slot

    _change(req, body, change)
    return account(req)


# ------------------------------------------------------------------ what the accounts' page tells it


def account_changed(req, a, was):
    """`a` was made or changed (`was`: its role and cars before, None for a new one): what it had on cars it no longer
    sees goes, and an admin who came to see cars with control on is said, in the audit log and to the other admins for a
    week."""
    st = req.store
    if not hasattr(st, "car_control"):
        return
    before = _settings(st)
    after = copy.deepcopy(before)
    # (an admin made a watch account again keeps nothing from before it was an admin)
    demoted = was is not None and was[0] == "admin" and a["role"] != "admin"
    for car, c in after["cars"].items():
        if demoted or not st.sees(a, car):
            c["grants"].pop(a["id"], None)
            c["admin_cc"].pop(a["id"], None)
    _save(st, req.account, before, after)
    if a["role"] != "admin":
        return
    for car, c in st.car_control["cars"].items():
        had = was is not None and was[0] == "admin" and (was[1] == "all" or car in was[1])
        if c["enabled"] and st.sees(a, car) and not had:
            kept = [g for g in st.car_control["admin_gained"] if (g["car"], g["account"]) != (car, a["id"])]
            st.car_control["admin_gained"] = kept + [{"car": car, "account": a["id"], "at_ms": req.now}]
            st.record(req.account, "car-control-admin-gained", f"account:{a['id']}",
                      f"{a['name']} now sees {st.car_meta(car)['name']} as an admin, and its control is on.", car=car)


def account_removed(req, i):
    if not hasattr(req.store, "car_control"):
        return
    before = _settings(req.store)
    after = copy.deepcopy(before)
    after["steps"].pop(i, None)
    after["admin_gained"] = [g for g in after["admin_gained"] if g["account"] != i]
    for c in after["cars"].values():
        c["grants"].pop(i, None)
        c["admin_cc"].pop(i, None)
    _save(req.store, req.account, before, after)


def notices(req):
    from .auth import _account_seen
    st, out = req.store, []
    for g in _settings(st)["admin_gained"] if hasattr(st, "car_control") else []:
        a = st.accounts.get(g["account"])
        if a is None or a["role"] != "admin" or a["id"] == req.account["id"] or req.now - g["at_ms"] >= GAINED_MS:
            continue
        if not st.sees(a, g["car"]) or not st.sees(req.account, g["car"]):
            continue
        known = _account_seen(req, a)
        out.append({"code": "car_control_admin_gained", "level": "warning", "since_ms": g["at_ms"],
                    "message": f"{a['name'] if known else 'Another admin'} now sees {st.car_meta(g['car'])['name']} as an "
                               "admin, and its control is on.",
                    "fix_link": "/settings/server", "detail": {"car": g["car"], "account": a["id"] if known else None}})
    return out


SESSION_ONLY = re.compile(r"/api/v1/(cars/[^/]+/(commands|control|schedules)|car-control|settings/car-control|"
                          r"account/car-control|accounts/[^/]+/car-control)(/.*)?")


def refuse_token(path, headers, query):
    """Car control's routes take a browser's session alone: never a token, even beside a good cookie."""
    if SESSION_ONLY.fullmatch(path) and (headers.get("Authorization") is not None or "token" in query):
        raise ApiError(401, "session_only", "Car control takes no token: sign in to Sentry Mate in a browser and use it "
                                            "there.")


def register(router):
    router.add("/api/v1/settings/car-control", GET=view, PUT=put, admin=("GET", "PUT"))
    router.add("/api/v1/account/car-control", GET=own, PUT=put_own)
    router.add("/api/v1/accounts/{account}/car-control", GET=account, PUT=put_account, admin=("GET", "PUT"))
    router.add("/api/v1/car-control/off", POST=all_off, admin=("POST",))
    router.add("/api/v1/cars/{car}/control/off", POST=car_off, admin=("POST",))
