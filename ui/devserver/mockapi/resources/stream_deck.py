"""The Stream Deck link (docs/ui-api.md, "Stream Deck"): a read-only link with its own token for the cars an admin
picks, the values of their Now on Stream Deck keys, and the plugin that reads it.

As the real server: making a link asks for the admin's own password again (and the code with two-step sign-in on);
the token is answered once and only its SHA-256 is kept; a new link stops the older one; `car=` that is not one of the
link's cars answers as a car that does not exist; wrong tokens are counted per address, and with no link every token is
a wrong one. The stats are the plugin's own list (ui/streamdeck/com.sentrymate.stats.sdPlugin/stats.js), worked out from
the mock's Now. Nothing is served over HTTPS here (the dev server is plain HTTP on this computer): the real server
answers only over TLS.
"""

from __future__ import annotations

import hashlib
import hmac
import io
import json
import math
import re
import secrets
import time
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

from ..conventions import Response
from ..errors import ApiError, bad_input, invalid, not_found
from ..live import now_object
from .integrations import cert_sha256
from . import wall_connector
from .tesla import _only, reconfirm

PLUGIN_DIR = Path(__file__).resolve().parents[3] / "streamdeck" / "com.sentrymate.stats.sdPlugin"
PLUGIN_FILE = "Sentry Mate Stats.streamDeckPlugin"
READ_PATH = "/api/v1/deck/now"
# how much older than SMO's newest value a value shown only while driving may be, ms (stats.rs LIVE_MS)
LIVE_MS = 5_000
WC_READ_PATH = "/api/v1/deck/wall-connector"
STALE_S = 300
WRONG_FREE = 20
WRONG_WINDOW_MS = 10 * 60_000
# (twice what the plugin asks at its fastest: every 1 s, a car request and a Wall Connector request, 120 a minute)
PER_MINUTE = 240
# a waiting request that newer values end is answered no sooner than this after it came (ms), and waiting requests
# have their own budget a minute (two decks at the fastest the gap allows), as the real server's
WATCH_GAP_MS = 250
WATCH_PER_MINUTE = 2 * (60_000 // WATCH_GAP_MS)
# how often the mock looks for newer values while a request waits (s)
WATCH_POLL_S = 0.05
TARGET = "stream-deck:link"


def stats_list():
    """[(id, label)] of the plugin's stats.js, in its order."""
    js = (PLUGIN_DIR / "stats.js").read_text(encoding="utf-8")
    body = js.split("var DECK_STATS = [", 1)[1].split("];", 1)[0]
    return re.findall(r"\['([A-Za-z0-9]+)', '([^']*)'\]", body)


def wall_connector_stats_list():
    """[(id, label)] of the plugin's Wall Connector values (stats.js, DECK_WALL_CONNECTOR_STATS), in its order."""
    js = (PLUGIN_DIR / "stats.js").read_text(encoding="utf-8")
    body = js.split("var DECK_WALL_CONNECTOR_STATS = [", 1)[1].split("];", 1)[0]
    return re.findall(r"\['([A-Za-z0-9]+)', '([^']*)'\]", body)


def plugin_zip():
    """The .streamDeckPlugin file: the folder zipped, stored, the zip format's first day as every file's time."""
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as z:
        for p in sorted(x for x in PLUGIN_DIR.rglob("*") if x.is_file()):
            info = zipfile.ZipInfo(f"{PLUGIN_DIR.name}/{p.relative_to(PLUGIN_DIR).as_posix()}", (1980, 1, 1, 0, 0, 0))
            info.external_attr = 0o100644 << 16
            z.writestr(info, p.read_bytes())
    return out.getvalue()


def plugin_version():
    return json.loads((PLUGIN_DIR / "manifest.json").read_text(encoding="utf-8")).get("Version")


def _state(st):
    if not hasattr(st, "stream_deck"):
        st.stream_deck = {"link": None, "wrong": {}, "used": [0, 0], "watched": [0, 0]}
    return st.stream_deck


def _pin(st):
    sha = cert_sha256(st)
    return f"cert:{sha.replace(':', '').lower()}" if sha else None


def _name(st, cid):
    try:
        return st.car_meta(cid).get("name") or None
    except Exception:  # noqa: BLE001 - a car that went: no name
        return None


def _cars(req, link):
    return [c for c in link["cars"] if req.ds.exists(c)]


EVERY_CAR = ("Only an admin who sees every car can make a new Stream Deck link, or turn it off, while it reads a car "
             "they do not see.")


def _theirs(req, link):
    """Whether the account may know of the link whole and change it (as the server): an admin who sees every car
    each one, an admin of some cars one whose cars (those that still exist) are all theirs."""
    return req.account["cars"] == "all" or all(req.store.sees(req.account, c) for c in _cars(req, link))


def _mine(req, link):
    """A link that reads a car the account does not see is an admin who sees every car's to change (`403`)."""
    if link is not None and not _theirs(req, link):
        raise ApiError(403, "not_allowed", EVERY_CAR)


def _maker_gone(req, link):
    """Whether the account that made the link may no longer read its cars itself (the link goes on working)."""
    from .auth import maker_now
    a = maker_now(req.store, link["made_by"], link["made_ms"])
    return a is None or not all(req.store.sees(a, c) for c in _cars(req, link))


def _maker_told(req, link):
    """The maker's name, when the account may know of them."""
    from .auth import _account_seen
    a = next((x for x in req.store.accounts.values() if x["name"] == link["made_by"]), None)
    return link["made_by"] if req.account["cars"] == "all" or (a and _account_seen(req, a)) else None


def left_by(req, a):
    """The link in the answer of the account `a`, when it made it and it works on though its maker is gone."""
    link = _state(req.store)["link"]
    if link is None or link["made_by"] != a["name"] or a["created_ms"] > link["made_ms"]:
        return []
    if not _theirs(req, link) or not _maker_gone(req, link):
        return []
    return [{"kind": "stream_deck", "id": None, "name": "Stream Deck link", "car": None}]


def notices(req):
    link = _state(req.store)["link"]
    if link is None or not _theirs(req, link) or not _maker_gone(req, link):
        return []
    by = _maker_told(req, link)
    return [{"code": "stream_deck_maker_gone", "level": "warning",
             "message": f"The Stream Deck link still works, but the account that made it{f' ({by})' if by else ''} may "
                        "no longer see its cars. Make a new link if your deck uses it, or turn it off.",
             "since_ms": None, "fix_link": "/settings/integrations#stream-deck",
             "detail": {"made_by": by, "made_ms": link["made_ms"]}}]


def view(req, link):
    """The link as the account may see it: only its cars they see, and while it reads another car not when or by whom
    it was made, and `changeable` false (as the server)."""
    z = plugin_zip()
    whole = link is None or _theirs(req, link)
    return {
        "enabled": link is not None,
        "made_ms": link["made_ms"] if link and whole else None,
        "made_by": _maker_told(req, link) if link and whole else None,
        "maker_gone": _maker_gone(req, link) if link and whole else None,
        "changeable": whole,
        "cars": [{"id": c, "name": _name(req.store, c)} for c in _cars(req, link)
                 if req.store.sees(req.account, c)] if link else [],
        "pin": _pin(req.store),
        "path": READ_PATH,
        "stats": [{"id": i, "label": label} for i, label in stats_list()],
        "plugin": {"file": PLUGIN_FILE, "version": plugin_version(), "bytes": len(z),
                   "sha256": hashlib.sha256(z).hexdigest()},
    }


def get(req):
    return view(req, _state(req.store)["link"])


def post(req):
    body = req.json()
    _only(body, ("cars", "confirm_password", "code"))
    cars = body.get("cars")
    if cars == "all":
        raise invalid({"cars": "Pick the cars one by one: a link is for those cars only."})
    if cars is not None and (not isinstance(cars, list) or not all(isinstance(c, str) for c in cars)):
        raise bad_input({"cars": "Must be \"all\" or a list of car ids."})
    cars = sorted(set(cars or []), key=lambda c: (len(c), c))
    if not cars:
        raise invalid({"cars": "Pick at least one car."})
    if not all(req.ds.exists(c) and req.store.sees(req.account, c) for c in cars):
        raise invalid({"cars": "There is no such car, or your account may not see it."})
    reconfirm(req, body)
    st = req.store
    s = _state(st)
    _mine(req, s["link"])
    token = "smd_" + secrets.token_urlsafe(32)
    was_on = s["link"] is not None
    with st.lock:
        s.update({"link": {"token_sha256": hashlib.sha256(token.encode()).hexdigest(), "cars": cars,
                           "made_ms": req.now, "made_by": req.account["name"]}, "wrong": {}, "used": [0, 0],
                  "watched": [0, 0]})
        st.rev += 1
    names = ", ".join(_name(st, c) or f"car {c}" for c in cars)
    st.record(req.account, "stream-deck-link-made", TARGET,
              f"Made a Stream Deck link for {names}{' (a new token: the older link stops working)' if was_on else ''}.")
    out = view(req, s["link"])
    out["token"] = token
    out["link_path"] = f"{READ_PATH}?token={token}" + (f"&pin={out['pin']}" if out["pin"] else "")
    out["_created"] = True
    return out


def delete(req):
    st = req.store
    s = _state(st)
    if s["link"] is None:
        raise ApiError(404, "no_link", "There is no Stream Deck link: an admin makes one in Settings: Integrations.")
    _mine(req, s["link"])
    with st.lock:
        s.update({"link": None, "wrong": {}, "used": [0, 0], "watched": [0, 0]})
        st.rev += 1
    st.record(req.account, "stream-deck-link-off", TARGET, "Turned the Stream Deck link off: its token no longer works.")
    return view(req, None)


def download(req):
    z = plugin_zip()
    req.store.record(req.account, "stream-deck-plugin-downloaded", "stream-deck:plugin",
                     f"Downloaded the Stream Deck plugin {plugin_version()} (SHA-256 {hashlib.sha256(z).hexdigest()[:12]}…).")
    return Response(200, z, "application/octet-stream",
                    {"Content-Disposition": f'attachment; filename="{PLUGIN_FILE}"'})


# ---------------------------------------------------------------- the link's own routes


def _token(req):
    auth = req.headers.get("Authorization") or ""
    if auth[:7].lower() == "bearer " and auth[7:].strip():
        return auth[7:].strip()
    t = (req.q("token") or "").strip()
    return t or None


def _admit(req, budget="plain"):
    """The link, the token checked; `budget`: what the request counts against (`plain`: PER_MINUTE, `watch`: a
    waiting request's own WATCH_PER_MINUTE). With no link every token is a wrong one, counted and answered as one, so a
    stranger can't tell whether there is a link."""
    st = req.store
    s = _state(st)
    link = s["link"]
    t = _token(req)
    right = (link is not None and t is not None
             and hmac.compare_digest(hashlib.sha256(t.encode()).hexdigest(), link["token_sha256"]))
    now = req.now
    if not right:
        addr = req.headers.get("X-Forwarded-For") or "127.0.0.1"
        n, since = s["wrong"].get(addr, (0, now))
        if now - since >= WRONG_WINDOW_MS:
            n, since = 0, now
        if n >= WRONG_FREE:
            raise ApiError(429, "throttled", "Too many requests: wait a moment.",
                           headers={"Retry-After": str(max(1, (since + WRONG_WINDOW_MS - now + 999) // 1000))})
        s["wrong"][addr] = (n + 1, since)
        raise ApiError(401, "bad_token", "The Stream Deck link's token is missing or wrong, or the link was turned off: "
                                         "paste the whole link again, or ask an admin for a new one.")
    used = s.setdefault("watched", [0, 0]) if budget == "watch" else s["used"]
    limit = WATCH_PER_MINUTE if budget == "watch" else PER_MINUTE
    if now - used[1] >= 60_000:
        used[0], used[1] = 0, now
    if used[0] >= limit:
        raise ApiError(429, "throttled", "Too many requests: wait a moment.",
                       headers={"Retry-After": str(max(1, (used[1] + 60_000 - now + 999) // 1000))})
    used[0] += 1
    return link


def _choice(req):
    ss = req.store.server_settings
    units = dict(ss["units"])
    rng = ss.get("range", "car")
    # "rated", what "car" (the range the car's screen shows) was called, is still taken and answered as "car"
    allowed = {"units": ("km", "mi"), "distance": ("km", "mi"), "temperature": ("c", "f"), "pressure": ("bar", "psi"),
               "range": ("car", "ideal", "rated")}
    got = {}
    for k, vals in allowed.items():
        v = req.q(k)
        if v in (None, ""):
            continue
        if v not in vals:
            raise bad_input({k: f"Must be one of {', '.join(vals)}."})
        got[k] = v
    if got.get("units") == "km":
        units = {"distance": "km", "temperature": "c", "pressure": "bar"}
    elif got.get("units") == "mi":
        units = {"distance": "mi", "temperature": "f", "pressure": "psi"}
    for k in ("distance", "temperature", "pressure"):
        if k in got:
            units[k] = got[k]
    shown = got.get("range", rng)
    return {**units, "range": "car" if shown == "rated" else shown}


def _half_away(x, dp=0):
    """Rounded half away from zero, as the real server rounds (Python's round() goes half to even)."""
    f = 10 ** dp
    r = math.floor(abs(x) * f + 0.5) / f
    return -r if x < 0 else r


def _round(x, dp):
    r = _half_away(x, dp) + 0.0
    return (0.0 if r == 0 else r), f"{r:.{dp}f}"


def _stat(label, value, unit, text=None):
    return {"label": label, "value": value, "unit": unit, "text": "—" if value is None else text}


def _number(label, x, dp, unit):
    if x is None:
        return _stat(label, None, unit)
    r, t = _round(float(x), dp)
    text = f"{t}%" if unit == "%" else t if not unit else f"{t} {unit}"
    return _stat(label, r, unit, text)


def _watts(label, w):
    """A power in watts: whole watts below 1000 W, from 1 kW up (by the rounded watts) kilowatts to one place, the
    sign kept; `value` and `unit` switch with the text (as the server)."""
    if w is not None and abs(_half_away(float(w), 0)) >= 1000:
        return _number(label, float(w) / 1000, 1, "kW")
    return _number(label, w, 0, "W")


def _word(label, w):
    return _stat(label, w or None, "", w or None)


def _capital(w):
    w = str(w).replace("_", " ")
    return w[:1].upper() + w[1:]


def _duration(m):
    m = max(0, int(_half_away(m)))
    h, mm = divmod(m, 60)
    return f"{mm} min" if not h else f"{h} h" if not mm else f"{h} h {mm} min"


def _clock(ms, now, zone):
    try:
        tz = ZoneInfo(zone)
    except Exception:  # noqa: BLE001 - an unknown zone: UTC
        tz = timezone.utc
    t = datetime.fromtimestamp(ms / 1000, tz)
    today = datetime.fromtimestamp(now / 1000, tz).date()
    return t.strftime("%H:%M") if t.date() == today else t.strftime("%a %H:%M")


def stats_of(n, c, now):
    """Every stat of a Now object (as /cars/{car}/now answers it), in the units of `c` (as the real server)."""
    def val(x):
        return x.get("value") if isinstance(x, dict) else None
    km = c["distance"] == "km"
    def dist(x):
        return None if x is None else x if km else x / 1.609344
    def temp(x):
        return None if x is None else x if c["temperature"] == "c" else x * 9 / 5 + 32
    pres, pres_unit, pres_dp = ((lambda k: k / 100.0), "bar", 1) if c["pressure"] == "bar" else ((lambda k: k / 6.894757), "psi", 0)
    charging = n.get("state") == "charging"
    ch = n.get("charge") or {}
    def while_charging(x):
        return x if charging else None
    st = n.get("state")
    # the charge's power, the energy still to add and the minutes to full: the Now's while charging, 0 while the car is
    # known not to charge (parked, driving, asleep), none while its state is unknown (as the real server)
    def charge_figure(x):
        return x if charging else None if st in (None, "unknown") else 0
    rng = val(n.get("ideal_range_km")) if c["range"] == "ideal" else None
    rng = rng if rng is not None else val(n.get("range_km"))
    to_full = while_charging(val(ch.get("to_full_min")))
    done = ch.get("finish_ms") if charging else None
    if done is None and to_full is not None:
        # counted from when the car said the minutes (that value's own time), as the real server
        done = ch["to_full_min"]["at_ms"] + int(max(0.0, to_full) * 60_000)
    ckw = charge_figure(val(ch.get("power_kw")))
    to_full_shown = charge_figure(val(ch.get("to_full_min")))
    # a tyre's pressure only while the sensor slots are known to be the wheels
    tyres = (n.get("tyres_kpa") or [None] * 4) if n.get("tyres_slots_mapped") else [None] * 4
    soft = (n.get("software") or {}).get("version") or val((n.get("off_can") or {}).get("version"))
    tu = "°C" if c["temperature"] == "c" else "°F"
    su = "km/h" if km else "mph"
    def kw_dp(x):
        return 0 if x is not None and abs(x) >= 100 else 1
    pack_a = val(n.get("pack_a"))
    lv_a, lv_v = val(n.get("lv_dcdc_a")), val(n.get("lv_dcdc_v"))
    lv_v = lv_v if lv_v is not None else val(n.get("lv_v"))
    lv_w = lv_v * lv_a if lv_v is not None and lv_a is not None else None
    lv_b = val(n.get("lv_battery_a"))
    # (next to no current: held by the car while the DC-DC converter gives 1 A or more, as on the Overview)
    held = lv_a is not None and lv_a >= 1
    lv_state = (None if lv_b is None else ("Kept charged" if held else "Resting") if abs(lv_b) < 0.2
                else "Charging" if lv_b > 0 else "Discharging")
    # the set speed, the limit and the drive units' power: only while driving, and only as their own reading from
    # about SMO's newest value (LIVE_MS; the Now keeps the last drive's), as the real server. They come only from the
    # car's logs, so not against the Now's newest sample: an API input moves that on every few seconds
    driving = st == "driving" or bool(n.get("driving"))
    newest = next((i.get("last_ms") for i in n.get("inputs") or [] if i.get("kind") == "smo"), None)

    def live(x):
        ok = driving and isinstance(x, dict) and newest is not None and newest - x.get("at_ms", 0) <= LIVE_MS
        return val(x) if ok else None
    rear_kw, front_kw = live(n.get("rear_motor_kw")), live(n.get("front_motor_kw"))
    ats = stat_times(n, c)
    out = {}
    for sid, label in stats_list():
        d = {
            "state": lambda: _word(label, _capital(st) if st and st != "unknown" else None),
            "battery": lambda: _number(label, val(n.get("soc_pct")), 0, "%"),
            "range": lambda: _number(label, dist(rng), 0, "km" if km else "mi"),
            "speed": lambda: _number(label, dist(val(n.get("speed_kph"))), 0, "km/h" if km else "mph"),
            "gear": lambda: _word(label, val(n.get("gear"))),
            "power": lambda: _number(label, val(n.get("power_kw")), 0, "kW"),
            "setSpeed": lambda: _number(label, dist(live(n.get("set_speed_kph"))), 0, su),
            "speedLimit": lambda: _number(label, dist(live(n.get("speed_limit_kph"))), 0, su),
            "batteryVoltage": lambda: _number(label, val(n.get("pack_v")), 1, "V"),
            # positive out of the pack, as Sentry Six Manager shows it (the Now's pack_a is positive into it)
            "batteryCurrent": lambda: _number(label, None if pack_a is None else -pack_a + 0.0, kw_dp(None if pack_a is None else -pack_a), "A"),
            "rearMotorPower": lambda: _number(label, rear_kw, kw_dp(rear_kw), "kW"),
            "frontMotorPower": lambda: _number(label, front_kw, kw_dp(front_kw), "kW"),
            "chargeStatus": lambda: _word(label, _capital(val(ch.get("status"))) if val(ch.get("status")) else None),
            "chargePower": lambda: _number(label, ckw, 0 if ckw is not None and abs(ckw) >= 100 else 1, "kW"),
            "energyAdded": lambda: _number(label, val(ch.get("added_kwh")), 1, "kWh"),
            "toAdd": lambda: _number(label, charge_figure(val(ch.get("to_full_kwh"))), 1, "kWh"),
            "timeToFull": lambda: _stat(label, max(0, int(_half_away(to_full_shown))) if to_full_shown is not None else None, "min",
                                        _duration(to_full_shown) if to_full_shown is not None else None),
            "doneAt": lambda: _stat(label, done, "", _clock(done, now, n.get("time_zone") or "UTC") if done else None),
            "chargeLimit": lambda: _number(label, val(ch.get("limit_pct")), 0, "%"),
            "energyLeft": lambda: _number(label, val(n.get("energy_remaining_kwh")), 1, "kWh"),
            # the pack's temperatures to a tenth, as the real server
            "batteryTemp": lambda: _number(label, temp(val(n.get("battery_c"))), 1, tu),
            "batteryInletTemp": lambda: _number(label, temp(val(n.get("battery_inlet_c"))), 1, tu),
            "powertrainInletTemp": lambda: _number(label, temp(val(n.get("powertrain_inlet_c"))), 0, tu),
            "rearMotorTemp": lambda: _number(label, temp(val(n.get("rear_motor_c"))), 0, tu),
            "frontMotorTemp": lambda: _number(label, temp(val(n.get("front_motor_c"))), 0, tu),
            "insideTemp": lambda: _number(label, temp(val(n.get("cabin_c"))), 0, "°C" if c["temperature"] == "c" else "°F"),
            "outsideTemp": lambda: _number(label, temp(val(n.get("outside_c"))), 0, "°C" if c["temperature"] == "c" else "°F"),
            "tyreFL": lambda: _number(label, None if val(tyres[0]) is None else pres(val(tyres[0])), pres_dp, pres_unit),
            "tyreFR": lambda: _number(label, None if val(tyres[1]) is None else pres(val(tyres[1])), pres_dp, pres_unit),
            "tyreRL": lambda: _number(label, None if val(tyres[2]) is None else pres(val(tyres[2])), pres_dp, pres_unit),
            "tyreRR": lambda: _number(label, None if val(tyres[3]) is None else pres(val(tyres[3])), pres_dp, pres_unit),
            "lv12": lambda: _number(label, val(n.get("lv_v")), 1, "V"),
            "lv12Current": lambda: _number(label, lv_a, kw_dp(lv_a), "A"),
            "lv12Power": lambda: _watts(label, lv_w),
            "lv12State": lambda: _word(label, lv_state),
            "odometer": lambda: _number(label, dist(val(n.get("odometer_km"))), 0, "km" if km else "mi"),
            "software": lambda: _word(label, soft),
        }.get(sid, lambda: _stat(label, None, ""))
        v = d()
        # when the car said the value shown (none without one), as the real server's at_of
        v["at_ms"] = None if v["value"] is None else ats.get(sid)
        out[sid] = v
    return out


def _at(x):
    return x.get("at_ms") if isinstance(x, dict) else None


def stat_times(n, c):
    """{ stat id: when the car said the value it shows } (stats.rs at_of): of two values, the older; none for the
    software's version (no reading)."""
    ch = n.get("charge") or {}
    # a car known not to charge shows 0 for the charge's power and what is still to add: said as of the Now's newest
    # sample, as the time to full is (stats.rs at_of)
    idle = n.get("state") not in (None, "charging", "unknown")
    def first(*xs):
        return next((x for x in xs if x is not None), None)
    rng = first(_at(n.get("ideal_range_km")), _at(n.get("range_km"))) if c["range"] == "ideal" else _at(n.get("range_km"))
    volts = first(_at(n.get("lv_dcdc_v")), _at(n.get("lv_v")))
    amps = _at(n.get("lv_dcdc_a"))
    tyres = list(n.get("tyres_kpa") or [None] * 4) + [None] * 4
    out = {
        "state": n.get("at_ms"), "battery": _at(n.get("soc_pct")), "range": rng, "speed": _at(n.get("speed_kph")),
        "gear": _at(n.get("gear")), "power": _at(n.get("power_kw")), "setSpeed": _at(n.get("set_speed_kph")),
        "speedLimit": _at(n.get("speed_limit_kph")), "batteryVoltage": _at(n.get("pack_v")),
        "batteryCurrent": _at(n.get("pack_a")), "rearMotorPower": _at(n.get("rear_motor_kw")),
        "frontMotorPower": _at(n.get("front_motor_kw")), "chargeStatus": _at(ch.get("status")),
        "chargePower": n.get("at_ms") if idle else _at(ch.get("power_kw")), "energyAdded": _at(ch.get("added_kwh")),
        # (counted down to now and checked for freshness by the Now: as current as the car's newest values)
        "toAdd": n.get("at_ms") if idle else _at(ch.get("to_full_kwh")), "timeToFull": n.get("at_ms"),
        "doneAt": n.get("at_ms"), "chargeLimit": _at(ch.get("limit_pct")),
        "energyLeft": _at(n.get("energy_remaining_kwh")), "batteryTemp": _at(n.get("battery_c")),
        "batteryInletTemp": _at(n.get("battery_inlet_c")), "powertrainInletTemp": _at(n.get("powertrain_inlet_c")),
        "rearMotorTemp": _at(n.get("rear_motor_c")), "frontMotorTemp": _at(n.get("front_motor_c")),
        "insideTemp": _at(n.get("cabin_c")), "outsideTemp": _at(n.get("outside_c")),
        "tyreFL": _at(tyres[0]), "tyreFR": _at(tyres[1]), "tyreRL": _at(tyres[2]), "tyreRR": _at(tyres[3]),
        "lv12": _at(n.get("lv_v")), "lv12Current": amps,
        "lv12Power": min(volts, amps) if volts is not None and amps is not None else None,
        "lv12State": _at(n.get("lv_battery_a")), "odometer": _at(n.get("odometer_km")), "software": None,
    }
    return out


def _answer_for(req, cid, c):
    n = now_object(req.app, cid, req.now)
    at = n.get("at_ms")
    age = None if at is None else max(0, req.now - at) // 1000
    return {"car": {"id": cid, "name": _name(req.store, cid)}, "at_ms": at, "age_s": age,
            "stale": age is None or age > STALE_S, "units": c, "stats": stats_of(n, c, req.now)}


def _answer(req, link=None):
    link = link if link is not None else _admit(req)
    c = _choice(req)
    mine = _cars(req, link)
    want = (req.q("car") or "").strip().lower()
    if want:
        # only the link's own cars are looked at: any other answers as no car at all
        hit = [cid for cid in mine if cid == want or (_name(req.store, cid) or "").strip().lower() == want]
        if not hit:
            raise ApiError(404, "no_such_car", "There is no such car, or your account may not see it.")
        mine = hit[:1]
    best = None
    for cid in mine:
        a = _answer_for(req, cid, c)
        if best is None or (a["at_ms"] or 0) > (best["at_ms"] or 0):
            best = a
    if best is None:
        raise ApiError(404, "no_such_car", "There is no such car, or your account may not see it.")
    return best


# The longest a request with `wait` waits for newer values (s), as the real server's MAX_WAIT_S.
MAX_WAIT_S = 6


def _wait_of(req):
    try:
        after = int((req.q("after_ms") or "").strip())
        wait = min(int((req.q("wait") or "").strip()), MAX_WAIT_S)
    except ValueError:
        return None
    return (after, wait) if wait > 0 else None


def _answer_when_newer(req):
    # with after_ms and wait: the answer waits until the car's values are newer than after_ms, or the wait is over
    # (counted against the waiting requests' own budget); newer values are answered WATCH_GAP_MS after the request
    # came at the soonest, with any that came meanwhile, as the real server. The mock keeps no answers, so every one is
    # the values as they are.
    w = _wait_of(req)
    if w is None:
        return _answer(req, _admit(req))
    began = time.monotonic()
    link = _admit(req, "watch")
    a = _answer(req, link)
    until = began + w[1]
    while (a["at_ms"] or 0) <= w[0] and time.monotonic() < until:
        time.sleep(WATCH_POLL_S)
        req.now = req.app.clock.now()
        a = _answer(req, link)
    if (a["at_ms"] or 0) > w[0]:
        gap = min(began + WATCH_GAP_MS / 1000, until) - time.monotonic()
        if gap > 0:
            time.sleep(gap)
            req.now = req.app.clock.now()
            a = _answer(req, link)
    return a


def now_all(req):
    return _answer_when_newer(req)


def live(req):
    # the stream of answers (the real server sends one each time a stat changes, and `again` after 10 minutes): here
    # the answer of now and `again` a few seconds later, so the plugin asks again after them
    a = _answer(req)
    a["live"] = False
    body = f"event: now\ndata: {json.dumps(a, separators=(',', ':'), ensure_ascii=False)}\n\n" \
        'event: again\ndata: {"after_s":3}\n\n'
    return Response(200, body, "text/event-stream; charset=utf-8", {"Cache-Control": "no-store"})


def now_one(req):
    a = _answer_when_newer(req)
    stat = req.params.get("stat", "")
    stat = stat[:-4] if stat.endswith(".txt") else stat
    if stat not in a["stats"]:
        raise ApiError(404, "no_such_stat", "There is no such stat. Stats: " + ", ".join(i for i, _ in stats_list()) + ".")
    return Response(200, a["stats"][stat]["text"], "text/plain; charset=utf-8")


# ---------------------------------------------------------------- the Wall Connector readings

def on_link(wc_cars, mine, existing=None):
    """Whether a connector naming `wc_cars` is on a link of `mine` (as the server): it names cars, and all of them are
    the link's; or it names none (it could charge any car), the link has cars and every one of `existing` (the cars a
    link must read for that: every car that exists, a sold one too unless the link's maker is now an admin who sees
    every car; `None`: not known) is among them."""
    if wc_cars:
        return all(c in mine for c in wc_cars)
    return bool(mine) and existing is not None and all(c in mine for c in existing)


def _maker_sees_every_car(req, link):
    """Whether the account that made the link is, now, an admin who sees every car (as the server): an account of that
    name exists, was there when the link was made, is an admin and is not limited to some cars. Gone, demoted or limited
    to some cars: no."""
    a = req.store.account_by_name(link.get("made_by"))
    return bool(a) and a["role"] == "admin" and a["cars"] == "all" and a["created_ms"] <= link["made_ms"]


def _sold(req, cid):
    try:
        return bool(req.store.car_meta(cid).get("sold"))
    except Exception:  # noqa: BLE001 - a sold flag that cannot be read: the car counts
        return False


def _cars_to_cover(req, link):
    """Every car that exists, a sold one too (a flag the owner can take off again: it is still in the fleet and an admin
    of some cars does not see it); the sold cars left out only when the link's maker is, now, an admin who sees every
    car (they see the sold car anyway)."""
    ds = req.ds
    cars = list(ds.car_ids_featured()) + [f"c{i}" for i in range(4, ds.synthetic.n + 1)]
    if _maker_sees_every_car(req, link):
        cars = [c for c in cars if not _sold(req, c)]
    return cars


def _wc_item(app, wc, now):
    """One connector's answer (as the real server's): its vitals as the connector view has them."""
    v = wall_connector.view(app, wc, now)
    vit = None if wc["paused"] else v["vitals"]
    at = vit["at_ms"] if vit else None
    age = None if at is None else max(0, now - at) // 1000

    session = v["session"] if vit and v["session"] and v["session"]["end_ms"] is None else None
    return {
        "connector": {"id": wc["id"], "name": wc["name"]},
        "at_ms": at, "age_s": age, "stale": age is None or age > STALE_S,
        "charging": None if vit is None else bool(vit["contactor_closed"]),
        "stats": {
            "power": _number("Power", vit and vit["power_kw"], 1, "kW"),
            "amps": _number("Current", vit and vit["current_a"], 1, "A"),
            "volts": _number("Voltage", vit and vit["voltage_v"], 0, "V"),
            "sessionEnergy": _number("Session", session and session["energy_kwh"], 1, "kWh"),
        },
    }


def _wc_items(req):
    """The connectors on the link, by id: one that names cars, all of them the link's (that still exist), or one that
    names none when the link's cars are every car that exists."""
    link = _admit(req)
    mine = _cars(req, link)
    items = sorted(wall_connector._t(req)["items"].values(), key=lambda w: w["id"])
    assign = wall_connector._t(req).get("assign", {})
    existing = _cars_to_cover(req, link) if any(not w["cars"] for w in items) else None

    def open_on_link(wc):
        # as the server: an admin's word that the open session is a car's outside the link takes it off the link
        sess = wall_connector.view(req.app, wc, req.now)["session"]
        if not sess or sess.get("end_ms") is not None or sess.get("id") not in assign:
            return True
        return assign[sess["id"]] in mine

    return [_wc_item(req.app, wc, req.now) for wc in items if on_link(wc["cars"], mine, existing) and open_on_link(wc)]


def _wc_one(req):
    want = (req.params.get("connector") or "").strip().lower()
    hit = [i for i in _wc_items(req) if i["connector"]["id"] == want or i["connector"]["name"].strip().lower() == want]
    if not hit:
        # as one that does not exist: whoever it is
        raise not_found("no_such_wall_connector", "Not found. It may have been removed, or your account may not see it.")
    return hit[0]


def wc_all(req):
    return {"items": _wc_items(req)}


def wc_one(req):
    return _wc_one(req)


def wc_stat(req):
    a = _wc_one(req)
    stat = req.params.get("stat", "")
    stat = stat[:-4] if stat.endswith(".txt") else stat
    if stat not in a["stats"]:
        raise ApiError(404, "no_such_stat",
                       "There is no such stat. Stats: " + ", ".join(i for i, _ in wall_connector_stats_list()) + ".")
    return Response(200, a["stats"][stat]["text"], "text/plain; charset=utf-8")


def register(router):
    admin_all = ("GET", "POST", "DELETE")
    router.add("/api/v1/integrations/stream-deck", GET=get, POST=post, DELETE=delete, admin=admin_all)
    router.add("/api/v1/integrations/stream-deck/plugin", GET=download, admin=("GET",))
    router.add("/api/v1/deck/now", GET=now_all, public=("GET",))
    router.add("/api/v1/deck/now/{stat}", GET=now_one, public=("GET",))
    router.add("/api/v1/deck/live", GET=live, public=("GET",))
    router.add("/api/v1/deck/wall-connector", GET=wc_all, public=("GET",))
    router.add("/api/v1/deck/wall-connector/{connector}", GET=wc_one, public=("GET",))
    router.add("/api/v1/deck/wall-connector/{connector}/{stat}", GET=wc_stat, public=("GET",))
