"""The SMO app's own log of a car: what the app on the Screenmate says about itself (docs/ui-api.md "Server, settings and
health"; the real lines come in over POST /api/can/app-logs, crates/ingest/src/app_logs.rs). Nothing to do with the CAN
logs (canlogs.py).

The lines here are made up, for c1 only (the others have none, the empty state): a run that froze for 13 hours and then
crashed (a stack trace of several lines), the run after it, and one of a newer build, with a message that holds HTML and
a tag nobody knows. They are made at the first look and stay until they are deleted, which tells the open pages
(`app_log`). Nothing comes in by itself: `POST /__dev/app-log` (the dev server only) stands for a line the app sends.
"""

from __future__ import annotations

import datetime
import json
import re

from ..conventions import Response, page
from ..errors import bad_input, no_such_car
from ..util import HOUR, MIN

CAR = "c1"
LEVELS = ("debug", "info", "warn", "error")
KEEP_DAYS = 30
MAX_BYTES = 50 * 1024 * 1024
MAX_RUNS = 200
GAP_MS = 10 * MIN
SEC = 1000
RUNS = ("9f2c4e10a7b3d852", "41d07be2c95a6f38", "c3a8805f1e7294bd")
RUN = re.compile(r"[0-9a-fA-F]{16}")

CRASH = "\n".join([
    "java.lang.IllegalStateException: the capture stopped answering",
    "    at app.example.smo.capture.CaptureService.restart(CaptureService.kt:214)",
    "    at app.example.smo.capture.CaptureService.access$watch(CaptureService.kt:41)",
    "    at app.example.smo.capture.CaptureService$watch$1.invokeSuspend(CaptureService.kt:187)",
    "    at kotlinx.coroutines.DispatchedTask.run(DispatchedTask.kt:108)",
    "    at java.lang.Thread.run(Thread.java:1012)",
    "Caused by: java.io.IOException: read failed: ENODEV (No such device)",
    "    ... 5 more",
])
HTML = "Odd name in the list: <img src=x onerror=alert(1)><b>bold</b>"


def _json(obj):
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=False)


def _made_up(now):
    """The lines, oldest first (as they came in)."""
    out = []

    def add(run, build, t, level, tag, msg, data=None, late=0):
        seq = 1 + sum(1 for x in out if x["run"] == RUNS[run])
        row = {"run": RUNS[run], "seq": seq, "t": t, "received": t + late + 2 * SEC, "level": level, "tag": tag,
               "msg": msg, "build": build}
        if data is not None:
            row["data"] = data
        out.append(row)

    def statuses(run, build, a, b):
        for i, t in enumerate(range(a, b, 5 * MIN)):
            add(run, build, t, "info", "status", "Recording, uploads up to date",
                {"memory_mb": 180 + i % 7, "queue": i % 3, "uptime_s": (t - a) // SEC})

    # the first run: fine for two hours, silent for 13 hours and 4 minutes, then a crash
    a = now - 22 * HOUR
    add(0, 412, a, "info", "app", "SMO started", {"reason": "boot"})
    statuses(0, 412, a + MIN, now - 20 * HOUR)
    last = out[-1]["t"]
    woke = last + 13 * HOUR + 4 * MIN
    add(0, 412, woke, "warn", "stall", "The main thread did not answer for 13 h 4 min", {"stalled_ms": woke - last})
    # (sent only by the run after it: the server got it minutes later than the app's clock says)
    add(0, 412, woke + 5 * SEC, "error", "crash", CRASH, {"thread": "capture"}, late=4 * MIN - 10 * SEC)
    # the second run
    b = woke + 4 * MIN
    add(1, 412, b, "info", "app", "SMO started", {"reason": "after a crash"})
    add(1, 412, b + 3 * SEC, "debug", "upload", "Read the queue: 2 logs waiting")
    add(1, 412, b + 20 * SEC, "error", "upload", "The server did not answer (timeout after 15 s); trying again")
    statuses(1, 412, b + MIN, now - 44 * MIN)
    # the third, of a newer build
    c = now - 40 * MIN
    add(2, 415, c, "info", "app", "SMO started", {"reason": "updated"})
    add(2, 415, c + 10 * SEC, "warn", "ui", HTML)
    add(2, 415, c + 12 * SEC, "info", "zorblax", "A tag this page was never told of")
    statuses(2, 415, c + MIN, now - MIN)
    return out


def _kept(app):
    """The lines by car, oldest first."""
    st = app.store.__dict__
    if "app_logs" not in st:
        now = app.clock.now()
        # (setdefault: of two first reads at once, one's lines stay)
        st.setdefault("app_logs", {CAR: _made_up(now - now % SEC)})
    return st["app_logs"]


def _lines(req):
    return _kept(req.app).get(req.car, [])


def _filter(req):
    levels = req.list_param("level", LEVELS)
    tags = [t.lower() for t in req.list_param("tag") or []]
    run = req.q("run")
    if run and not RUN.fullmatch(run):
        raise bad_input({"run": "Must be the 16 hex digits of a run."})
    text = req.q("q") or ""
    if len(text) > 200:
        raise bad_input({"q": "At most 200 characters."})
    run, text = (run or "").lower(), text.lower()

    def shows(r):
        return ((not levels or r["level"] in levels) and (not tags or r["tag"] in tags)
                and (not run or r["run"] == run)
                and (not text or text in r["msg"].lower()
                     or ("data" in r and text in _json(r["data"]).lower())))
    return shows, run


def _audit_download(req):
    req.store.record(req.account, "app-log-downloaded", f"car:{req.car}",
                     f"Downloaded the SMO app's log of {req.store.car_meta(req.car)['name']}.")


def app_logs(req):
    shows, run = _filter(req)
    rows = _lines(req)
    out, newer = [], {"run_start": False, "gap_ms": None}
    for i in range(len(rows) - 1, -1, -1):
        r, older = rows[i], rows[i - 1] if i else None
        start = r["seq"] == 1 if older is None else older["run"] != r["run"]
        gap = r["t"] - older["t"] if older is not None and r["t"] - older["t"] > GAP_MS else None
        if shows(r):
            out.append((i, dict(r, run_start=start, gap_ms=gap)))
        elif not run or r["run"] == run:
            # what a filter hides still counts for the line before it in the list: a freeze is never hidden
            last = out[-1][1] if out else newer
            last["run_start"] = last["run_start"] or start
            last["gap_ms"] = max((g for g in (last["gap_ms"], gap) if g is not None), default=None)
    items, nxt = page(req, out, lambda p: (-p[0],))
    items = [r for _, r in items]
    if req.csv:  # (the data as JSON text, in one column)
        _audit_download(req)
        items = [dict(r, data=_json(r["data"])) if "data" in r else r for r in items]
    if req.q("after"):
        newer = {"run_start": False, "gap_ms": None}
    return {"items": items, "next": nxt, "newer": newer}


def _bytes(rows):
    return sum(len(_json(r).encode()) + 1 for r in rows)


def summary(req):
    rows = _lines(req)
    runs = {}
    for r in rows:
        x = runs.setdefault(r["run"], {"run": r["run"], "first_ms": r["t"], "last_ms": r["t"], "lines": 0, "build": None})
        x["first_ms"], x["last_ms"] = min(x["first_ms"], r["t"]), max(x["last_ms"], r["t"])
        x["lines"] += 1
        x["build"] = r.get("build", x["build"])
    return {
        "lines": len(rows), "bytes": _bytes(rows),
        "last_received_ms": max((r["received"] for r in rows), default=None),
        "build": next((r["build"] for r in reversed(rows) if "build" in r), None),
        "errors_24h": sum(1 for r in rows if r["level"] == "error" and r["received"] >= req.now - 24 * HOUR),
        "tags": sorted({r["tag"] for r in rows}), "runs": list(reversed(runs.values()))[:MAX_RUNS],
        "keep_days": KEEP_DAYS, "max_bytes": MAX_BYTES,
    }


def file(req):
    shows, _ = _filter(req)
    rows = [r for r in _lines(req) if shows(r)]
    _audit_download(req)
    body = "".join(_json(r) + "\n" for r in rows)
    day = datetime.datetime.fromtimestamp(req.now / 1000, datetime.timezone.utc).strftime("%Y-%m-%d")
    return Response(200, body, "application/x-ndjson",
                    {"Content-Disposition": f'attachment; filename="smo-app-log-{req.car}-{day}.ndjson"',
                     "Cache-Control": "no-store"})


def delete(req):
    n = len(_lines(req))
    if n:
        st = req.store
        _kept(req.app)[req.car] = []
        st.record(req.account, "app-log-deleted", f"car:{req.car}",
                  f"Deleted the SMO app's log of {st.car_meta(req.car)['name']} ({n} {'line' if n == 1 else 'lines'}).")
        req.app.events.publish("app_log", {"car": req.car}, car=req.car, admins_only=True)
    return {"deleted": n}


def dev(app, raw):
    """`POST /__dev/app-log` `{ car, msg, level?, tag? }`: the car's app sends one more line of its newest run."""
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    body = body if isinstance(body, dict) else {}
    car, level, tag, msg = body.get("car"), body.get("level", "info"), body.get("tag", "app"), body.get("msg")
    if not isinstance(car, str) or not app.ds.exists(car):
        raise no_such_car()
    if level not in LEVELS or not isinstance(tag, str) or not tag or not isinstance(msg, str):
        raise bad_input({"msg": "Text, with a level (debug, info, warn, error) and a tag."})
    now = app.clock.now()
    with app.write_lock:
        rows = _kept(app).setdefault(car, [])
        run, seq = (rows[-1]["run"], rows[-1]["seq"] + 1) if rows else (RUNS[2], 1)
        rows.append({"run": run, "seq": seq, "t": now, "received": now, "level": level, "tag": tag, "msg": msg,
                     "build": 415})
    app.events.publish("app_log", {"car": car}, car=car, admins_only=True)
    return {"run": run, "seq": seq}


def register(router):
    router.add("/api/v1/cars/{car}/app-logs", GET=app_logs, DELETE=delete, admin=("GET", "DELETE"))
    router.add("/api/v1/cars/{car}/app-logs/summary", GET=summary, admin=("GET",))
    router.add("/api/v1/cars/{car}/app-logs/file", GET=file, admin=("GET",))
