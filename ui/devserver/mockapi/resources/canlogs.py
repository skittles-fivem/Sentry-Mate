"""A car's CAN logs with their check results, and the owner's word on unsigned ones (crates/web/src/resources/logs.rs,
docs/ui-api.md "Server, settings and health", docs/security.md "Pairing and the owner's word").

The dev data keeps no logs of its own, so the logs here are made up, for one car only (PAIRED_CAR, the others list
none): its CAN Bridge key was paired by its first signed log, then sent older logs without a signature (an app from
before it signed logs) and a few after; one has a bad signature and one is signed by another key: those two are
never used. Times are whole days back from today (UTC), so the names stay the same all day. Before those, a long
history of verified logs (22 to 60 days back, about 60 a day: a few thousand rows for the Connections view's list).

Each row also has `size_bytes`, `format`, `closed_because` and `app_version` (made up from its name); the files of a
log (as uploaded, candump text, its sidecar) and a window of what a key recorded are made up from the same numbers:
a few frames of a few CAN ids, one of them unknown to the DBC.

`trimmed` is null until old logs are trimmed (`can_trim` of the settings, played by system.py `_can_trim`): then the log
has lost the frames the DBC does not know, and its downloads and the window say that it is trimmed.
"""

from __future__ import annotations

import json
import lzma

from ..conventions import Response, page, readable
from ..errors import ApiError, bad_input, invalid, not_found
from ..util import DAY, MIN, h01

PAIRED_CAR = "c1"
NAMES_MAX = 100_000
REFUSED_SHOWN = 10
NOT_SIGNED_BUT_PAIRED = "not signed, but this car is paired"
KIND_WORDS = {"no_sidecar": "with no sidecar", "no_integrity": "from before the app signed logs",
              "signed_false": "the app said were not signed", "could_not_sign": "the app could not sign",
              "unknown": "of a kind not known"}


def _stamp(ms):
    import datetime
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def _key(req, cid):
    keys = [k for k in req.store.keys if k["car"] == cid]
    keys.sort(key=lambda k: (not k.get("preferred"), k["key"]))
    return keys[0]["key"] if keys else "cbk_00000000"


def made_up(req, cid):
    """The car's made-up logs, oldest first, as rows of `/cars/{car}/logs` (with the owner's word as it is now)."""
    if cid != PAIRED_CAR:
        return []
    key = _key(req, cid)
    day0 = req.now - req.now % DAY
    first_signed = day0 - 20 * DAY + 9 * 60 * MIN
    plan = []
    # 21 days back: logs from before the app signed them, sent after the first signed one
    t = day0 - 21 * DAY + 8 * 60 * MIN
    kinds = ["no_integrity"] * 6 + ["no_sidecar", "signed_false", "could_not_sign"]
    for i, k in enumerate(kinds):
        plan.append((t + i * 10 * MIN, "unsigned", k))
    plan.append((t + len(kinds) * 10 * MIN, "bad_signature", None))
    for i in range(6):
        plan.append((first_signed + i * 10 * MIN, "verified", None))
    # 5 days back: two more without a signature, and one signed by another key
    t5 = day0 - 5 * DAY + 17 * 60 * MIN
    plan.append((t5, "unsigned", "no_integrity"))
    plan.append((t5 + 10 * MIN, "unsigned", "signed_false"))
    plan.append((t5 + 20 * MIN, "other_key", None))
    for i in range(3):
        plan.append((t5 + (3 + i) * 10 * MIN, "verified", None))
    used = req.store.__dict__.setdefault("unsigned_used", {}).setdefault(cid, set())
    rows = _history(key, day0)
    for seq, (start, what, kind) in enumerate(plan, start=1):
        name = f"{key}_{_stamp(start)}_{seq}.log.xz"
        if what == "verified":
            result, reason = "verified", None
        elif what == "bad_signature":
            result, reason = "failed", "the signature does not match"
        elif what == "other_key":
            result, reason = "failed", "signed by another key"
        elif kind == "could_not_sign":
            result, reason = "could_not_sign", "the CAN Bridge could not sign it (keystore was busy)"
        else:
            result, reason = "failed", NOT_SIGNED_BUT_PAIRED
        override = name in used and what == "unsigned"
        ok = result == "verified" or override
        rows.append({
            "name": name, "key": key, "start_ms": start, "result": result, "reason": reason, "used": ok,
            "override_use": override, "unsigned_kind": kind if what == "unsigned" else None,
            "before_first_signed": start < first_signed,
            "arrived_ms": max(start + 11 * MIN, first_signed + 2 * MIN + seq * 1000),
            "decoded": "decoded" if ok else "left_out", "samples": 600 if ok else None, "dropped": 0 if ok else None,
            "buses": ["CH", "VEH"] if ok else [], "data_from_ms": start, "data_to_ms": start + 10 * MIN,
            "decoded_ms": max(start + 12 * MIN, first_signed + 3 * MIN + seq * 1000),
        })
        _facts(rows[-1])
    done = (req.store.can_trim or {}).get("done", {})
    for r in rows:
        r["trimmed"] = trim_facts(r, done[r["name"]]) if r["name"] in done else None
    return rows


def trim_facts(r, ms):
    """What a log trimmed at `ms` says of itself (a bit under half its size, as measured on real logs)."""
    x = h01("cantrim", r["name"])
    before = 150_000 + int(x * 60_000)
    return {"ms": ms, "bytes": int(r["size_bytes"] * (0.45 + 0.08 * x)), "frames_before": before,
            "frames_after": int(before * 0.42)}


def left_whole(r):
    """Why an old log is not trimmed (`whole` of `can_trim`), or None: a few made-up ones would hardly get smaller."""
    if r["result"] != "verified":
        return "not_verified"
    return "not_worth" if h01("canwhole", r["name"]) < 0.02 else None


HISTORY_DAYS = (22, 60)
PER_DAY = 60


def _facts(r):
    """The made-up size and sidecar facts of a row."""
    x = h01("canlog", r["name"])
    r["size_bytes"] = 40_000 + int(x * 2_400_000)
    r["format"] = "columns" if x < 0.7 else "candump"
    r["closed_because"] = "quiet" if x > 0.85 else "rotate"
    r["app_version"] = "0.2.14" if r["start_ms"] % 3 else "0.2.15"
    return r


def _history(key, day0):
    """The long verified history before the made-up story: PER_DAY logs a day, 6:00 to 22:00 UTC, oldest first."""
    rows = []
    seq = 1000
    for back in range(HISTORY_DAYS[1], HISTORY_DAYS[0] - 1, -1):
        d = day0 - back * DAY
        for i in range(PER_DAY):
            start = d + 6 * 60 * MIN + i * 16 * MIN
            seq += 1
            name = f"{key}_{_stamp(start)}_{seq}.log.xz"
            rows.append(_facts({
                "name": name, "key": key, "start_ms": start, "result": "verified", "reason": None, "used": True,
                "override_use": False, "unsigned_kind": None, "before_first_signed": False,
                "arrived_ms": start + 11 * MIN, "decoded": "decoded", "samples": 600, "dropped": 0,
                "buses": ["CH", "VEH"], "data_from_ms": start, "data_to_ms": start + 10 * MIN,
                "decoded_ms": start + 12 * MIN,
            }))
    return rows


RESULTS = ("verified", "unsigned", "failed", "could_not_sign", "waiting")


def _filtered(req):
    a, b = req.int_param("from_ms", None, 0), req.int_param("to_ms", None, 0)
    if a is not None and b is not None and a >= b:
        raise bad_input({"to_ms": "Must be after from_ms."})
    result = req.q("result")
    if result is not None and result not in RESULTS:
        raise bad_input({"result": "Must be one of " + ", ".join(RESULTS) + "."})
    key = req.q("key")
    text = (req.q("q") or "").strip().lower()
    return [r for r in made_up(req, req.car)
            if (a is None or r["start_ms"] >= a) and (b is None or r["start_ms"] < b)
            and (result is None or r["result"] == result) and (key is None or r["key"] == key)
            and (not text or text in r["name"].lower() or text in r["key"].lower())]


def can_use(r):
    return r["unsigned_kind"] is not None and r["result"] in ("failed", "could_not_sign") and not r["override_use"]


def car_logs(req):
    items, nxt = page(req, _filtered(req), lambda r: (-r["start_ms"], r["name"]))
    return {"items": items, "next": nxt}


def totals(req):
    rows = _filtered(req)
    keys = [k["key"] for k in sorted((k for k in req.store.keys if k["car"] == req.car),
                                     key=lambda k: (not k.get("preferred"), k["key"]))]
    starts = [r["start_ms"] for r in rows]
    out = {"count": len(rows), "bytes": sum(r["size_bytes"] for r in rows), "used": sum(1 for r in rows if r["used"]),
           "first_ms": min(starts) if starts else None, "last_ms": max(starts) if starts else None, "keys": keys}
    for w in RESULTS:
        out[w] = sum(1 for r in rows if r["result"] == w)
    return out


# the made-up frames: (CAN id, bytes); 0x7F3 is not in the DBC
FRAMES = [(0x132, 8), (0x292, 8), (0x3D2, 8), (0x7F3, 4)]
DBC_KNOWN = {0x132, 0x292, 0x3D2}


def _frames(r, a=None, b=None):
    """The made-up frames of a log, one every 2 s per id, as candump lines (with the id's time in µs)."""
    start = r["start_ms"]
    out = []
    for t in range(start, start + 10 * MIN, 2000):
        if (a is not None and t < a) or (b is not None and t >= b):
            continue
        for i, (cid, n) in enumerate(FRAMES):
            if r["trimmed"] and cid not in DBC_KNOWN:
                continue
            data = "".join(f"{int(h01(r['name'], t, cid, k) * 256):02X}" for k in range(n))
            us = (t + i * 3) * 1000
            out.append((t, cid, f"({us // 1_000_000}.{us % 1_000_000:06d}) can{i % 2} {cid:03X}#{data}"))
    return out


def _sidecar(r):
    return {"format": f"canbridge-{r['format']}-xz/1", "file": r["name"], "start_wall_ms": r["start_ms"],
            "end_wall_ms": r["start_ms"] + 10 * MIN, "closed_because": r["closed_because"],
            "app_version": r["app_version"], "made_up": True}


def _row(req, name):
    for r in made_up(req, req.car):
        if r["name"] == name:
            return r
    raise not_found("no_such_log", "No log of this car's keys has that name.")


def _attach(body, ctype, name):
    return Response(200, body, ctype, {"Content-Disposition": f'attachment; filename="{name}"',
                                       "Cache-Control": "no-store"})


TRIMMED_LINE = "# trimmed by Sentry Mate: messages it can't identify were removed; not the signed original\n"


def log_file(req):
    r = _row(req, req.params["name"])
    how = req.q("as") or "log"
    if how not in ("log", "candump", "sidecar"):
        raise bad_input({"as": "Must be log, candump or sidecar."})
    words = {"log": "as uploaded", "candump": "as candump text", "sidecar": "its sidecar"}[how]
    trimmed = r["trimmed"] is not None and how != "sidecar"
    if trimmed:
        words = ("as candump text, " if how == "candump" else "") + "trimmed: not the signed original"
    car = req.store.car_meta(req.car)["name"]
    req.store.record(req.account, "can-log-downloaded", f"car:{req.car}",
                     f"Downloaded the CAN log {r['name']} of {car} ({words})")
    text = "\n".join(line for _, _, line in _frames(r)) + "\n"
    base = r["name"][:-len(".log.xz")] + (".trimmed" if trimmed else "")
    if how == "sidecar":
        return _attach(json.dumps(_sidecar(r)).encode(), "application/json", r["name"] + ".json")
    if how == "candump":
        text = (TRIMMED_LINE if trimmed else "") + text
        return _attach(text.encode(), "text/plain; charset=utf-8", base + ".log")
    return _attach(lzma.compress(text.encode()), "application/x-xz", base + ".log.xz")


WINDOW_MAX = 6 * 60 * MIN


def window(req):
    key = req.q("key")
    if not key:
        raise bad_input({"key": "Name the CAN key."})
    a, b = req.int_param("from_ms", None, 0), req.int_param("to_ms", None, 0)
    if a is None:
        raise bad_input({"from_ms": "Give the start."})
    if b is None:
        raise bad_input({"to_ms": "Give the end."})
    if b <= a:
        raise bad_input({"to_ms": "Must be after from_ms."})
    if b - a > WINDOW_MAX:
        raise invalid({"to_ms": "A window is at most 6 hours long."})
    how = req.q("as") or "raw"
    if how not in ("raw", "signals"):
        raise bad_input({"as": "Must be raw or signals."})
    rows = made_up(req, req.car)
    if key not in {r["key"] for r in rows} and key not in {k["key"] for k in req.store.keys if k["car"] == req.car}:
        raise bad_input({"key": "Not a CAN key of this car."})
    logs = [r for r in rows if r["key"] == key and a - 60 * MIN <= r["start_ms"] < b]
    car = req.store.car_meta(req.car)["name"]
    what = "raw frames" if how == "raw" else "decoded signals"
    req.store.record(req.account, "can-window-downloaded", f"car:{req.car}",
                     f"Downloaded what CAN key {key} of {car} recorded from {a} to {b} (ms), as {what} "
                     f"({len(logs)} logs looked at)")
    short = key[:16]
    if how == "raw":
        out = [f"# Sentry Mate: what CAN key {key} recorded from {a} to {b}; every CAN id the stored logs still hold (made up)"]
        n = unknown = used = 0
        for r in logs:
            fr = _frames(r, a, b)
            if not fr:
                continue
            used += 1
            out.append(f"# log {r['name']} ({r['result']}{', trimmed' if r['trimmed'] else ''})")
            for _, cid, line in fr:
                n += 1
                if cid not in DBC_KNOWN:
                    unknown += 1
                    line += " UNKNOWN"
                out.append(line)
        out.append(f"# end: {used} logs, {n} frames, {unknown} with an id the DBC does not know")
        return _attach(("\n".join(out) + "\n").encode(), "text/plain; charset=utf-8", f"can-{short}-{a}-{b}.log")
    zone = req.viewer_zone() or req.tz()
    out = ["timestamp_utc,t_ms,signal,message,value,unit,value_name,t_time"]
    import datetime
    for r in logs:
        for t, cid, _ in _frames(r, a, b):
            if cid == 0x132:
                ts = datetime.datetime.fromtimestamp(t / 1000, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.") + f"{t % 1000:03d}Z"
                v = round(380 + 20 * h01(r["name"], t), 1)
                out.append(f"{ts},{t},BattVoltage132,ID132HVBattAmpVolt,{v},V,,{readable(t, zone, millis=True)}")
    return _attach(("\n".join(out) + "\n").encode(), "text/csv; charset=utf-8", f"can-{short}-{a}-{b}-signals.csv")


def unsigned(req):
    rows = made_up(req, req.car)
    kinds = {}
    for r in rows:
        if can_use(r):
            kinds[r["unsigned_kind"]] = kinds.get(r["unsigned_kind"], 0) + 1
    shown = [r for r in rows if can_use(r) or r["override_use"]]
    shown.sort(key=lambda r: (-r["start_ms"], r["name"]))
    firsts = {}
    for r in rows:
        if r["result"] == "verified":
            firsts.setdefault(r["key"], r["start_ms"])
    keys = sorted({r["key"] for r in rows})
    return {
        "can_use": sum(1 for r in rows if can_use(r)),
        "can_use_before_first_signed": sum(1 for r in rows if can_use(r) and r["before_first_signed"]),
        "kinds": kinds,
        "in_use": sum(1 for r in rows if r["override_use"]),
        "never": sum(1 for r in rows if r["result"] == "failed" and r["unsigned_kind"] is None),
        "keys": [{"key": k, "first_signed_ms": firsts.get(k)} for k in keys],
        "items": shown[:req.app.cfg.health_list_max], "items_total": len(shown),
    }


def _pick(body):
    for k in body:
        if k not in ("names", "all", "before_first_signed", "confirm_password", "code"):
            raise bad_input({k: "Unknown field."})
    names, every, before = body.get("names"), body.get("all", False), body.get("before_first_signed")
    if not isinstance(every, bool):
        raise bad_input({"all": "true or false."})
    if before is not None and not isinstance(before, bool):
        raise bad_input({"before_first_signed": "true or false."})
    if names is not None:
        if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
            raise bad_input({"names": "A list of log names."})
        if len(names) > NAMES_MAX:
            raise bad_input({"names": f"At most {NAMES_MAX} names at a time."})
    if names is not None and every:
        raise bad_input({"names": "Either names or all, not both."})
    if names is None and not every:
        raise bad_input({"names": "Name the logs, or say all: true."})
    if names is not None and not names:
        raise bad_input({"names": "Name at least one log."})
    if names is not None and before is not None:
        raise bad_input({"before_first_signed": "Only with all: true."})
    return names, bool(before)


def _why_not(r):
    if r is None:
        return "not a log of this car"
    if r["result"] == "verified":
        return "verified: its data is used already"
    return r["reason"] or "failed its check"


def _change(req, on):
    from .tesla import reconfirm
    st, cid = req.store, req.car
    body = req.json(required=False)
    names, before = _pick(body)
    reconfirm(req, body)
    rows = {r["name"]: r for r in made_up(req, cid)}
    refused, changed = [], []
    if names is not None:
        for n in sorted(set(names)):
            r = rows.get(n)
            if r is None or (on and r["unsigned_kind"] is None) or (on and r["result"] == "verified"):
                refused.append((n, _why_not(r)))
            elif r["override_use"] != on:
                changed.append(r)
    else:
        for r in rows.values():
            if on and can_use(r) and (not before or r["before_first_signed"]):
                changed.append(r)
            elif not on and r["override_use"]:
                changed.append(r)
    if refused:
        n = len(refused)
        listed = ", ".join(f"{a} ({b})" for a, b in refused[:REFUSED_SHOWN])
        more = f" and {n - REFUSED_SHOWN} more" if n > REFUSED_SHOWN else ""
        what = "only a log that failed its check for being unsigned can be used" if on else "not a log of this car"
        logs = "1 of these logs" if n == 1 else f"{n} of these logs"
        raise invalid({"names": f"{logs}: {what}, and nothing was changed: {listed}{more}."})
    used = st.__dict__.setdefault("unsigned_used", {}).setdefault(cid, set())
    kinds = {}
    for r in changed:
        (used.add if on else used.discard)(r["name"])
        kinds[r["unsigned_kind"]] = kinds.get(r["unsigned_kind"], 0) + 1
    if changed:
        n = len(changed)
        what = "1 unsigned CAN log" if n == 1 else f"{n} unsigned CAN logs"
        which = ", ".join(f"{v} {KIND_WORDS.get(k, k)}" for k, v in sorted(kinds.items()))
        car = st.car_meta(cid)["name"]
        if on:
            st.record(req.account, "can-logs-unsigned-used", f"car:{cid}",
                      f"Used {what} of {car} that had failed their check only for being unsigned ({which}); "
                      "bad and other-key logs are never used")
        else:
            st.record(req.account, "can-logs-unsigned-stopped", f"car:{cid}", f"Stopped using {what} of {car} ({which})")
        st.rev += 1
    return {"changed": len(changed), "kinds": kinds, "names": sorted(r["name"] for r in changed)}


def use_unsigned(req):
    return _change(req, True)


def stop_using(req):
    return _change(req, False)


def register(router):
    router.add("/api/v1/cars/{car}/logs", GET=car_logs, admin=("GET",))
    router.add("/api/v1/cars/{car}/logs/unsigned", GET=unsigned, admin=("GET",))
    router.add("/api/v1/cars/{car}/logs/use-unsigned", POST=use_unsigned, DELETE=stop_using,
               admin=("POST", "DELETE"))
    router.add("/api/v1/cars/{car}/logs/totals", GET=totals, admin=("GET",))
    router.add("/api/v1/cars/{car}/logs/files/{name}", GET=log_file, admin=("GET",))
    router.add("/api/v1/cars/{car}/logs/window", GET=window, admin=("GET",))
