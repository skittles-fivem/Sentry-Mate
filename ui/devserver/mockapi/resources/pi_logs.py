"""The Sentry USB's own logs of a car (docs/sentry-usb-logs.md; docs/ui-api.md, `/cars/{car}/pi-logs`): what the Pi in the
car wrote and sent to the server. The real ones come in signed over POST /sentry-usb/logs; nothing here is a Sentry USB, so
that call is not answered.

The lines here are made up, for c1 only (the others have none, the empty state): logs over two starts of the Pi, with a
stretch it no longer had, a whole file that never came, some minutes in which its clock was not set, a line that holds
HTML, one that is very long, lines without a time, a name nobody has words for, and small files kept in versions. They are
made at the first look and stay until they are deleted, which tells the open pages (`pi_log`). Nothing comes in by itself,
but for a new report when the logs are asked for: `POST /__dev/pi-log` (the dev server only) stands for a line the Pi sends.
"""

from __future__ import annotations

import datetime
import io
import json
import re
import zipfile

from ..conventions import Response, page
from ..errors import bad_input, conflict, no_such_car, not_found
from ..util import HOUR, MIN
from . import car_commands, car_control

CAR = "c1"
KEEP_DAYS = 90
MAX_BYTES = 500 * 1024 * 1024
MAX_TEXT = 8000
MAX_VERSIONS = 200
SEC = 1000
BOOTS = ("3b1f6c0e9a5d4872b6e1d0c94f7a2835", "c47e90ad12f64b0f8d3a5e7160b9f2dc")
NAME = re.compile(r"[a-z0-9][a-z0-9._-]{0,63}")
KID = "5e0c1d7a9b2f4836"  # of the key the Pi signed with: a line and a version are named after it
MAX_NAME = 100
HTML = "Odd folder name on the stick: <img src=x onerror=alert(1)><b>bold</b>"
LONG = "Checked clips: " + ", ".join(f"clip-{i:03d}-front.mp4" for i in range(60))


def _iso(ms):
    """A time as the Pi writes it: six hours behind UTC, the zone named."""
    zone = datetime.timezone(datetime.timedelta(hours=-6))
    return datetime.datetime.fromtimestamp(ms / 1000, zone).strftime("%Y-%m-%dT%H:%M:%S%z")


def _bytes(text):
    return len(text.encode("utf-8"))


class _Log:
    """A log file: its lines oldest first, each with its place (the generation, then the bytes before it)."""

    kind = "log"

    def __init__(self):
        self.rows = []

    def add(self, text, at, received, boot, gen=1, at_from="line", lost=False, synced=True):
        last = self.rows[-1] if self.rows else None
        place = last["place"] + _bytes(last["text"]) + 1 if last and last["gen"] == gen else 0
        if last and gen > last["gen"] + 1:
            lost = True  # (a generation in between never came)
        if lost and last and last["gen"] == gen:
            place += 4096
        self.rows.append({"id": f"{KID}-{gen}-{place}", "gen": gen, "place": place, "text": text, "at_ms": at,
                          "at_from": at_from, "received_ms": received, "boot": boot, "lost": lost, "synced": synced})

    def text(self):
        return "".join(r["text"] + "\n" for r in self.rows)

    def view(self, name):
        ats = [r["at_ms"] for r in self.rows]
        return {"name": name, "kind": "log", "bytes": _bytes(self.text()), "first_ms": min(ats), "last_ms": max(ats),
                "last_received_ms": max(r["received_ms"] for r in self.rows),
                "parts_lost": any(r["lost"] for r in self.rows), "versions": len({r["gen"] for r in self.rows})}


class _State:
    """A small file written whole each time: its versions, oldest first."""

    kind = "state"

    def __init__(self):
        self.versions = []

    def add(self, text, at, received, boot):
        self.versions.append({"version": f"{KID}-{len(self.versions) + 1}", "text": text, "at_ms": at,
                              "received_ms": received, "boot": boot})

    def text(self):
        return self.versions[-1]["text"]

    def view(self, name):
        return {"name": name, "kind": "state", "bytes": sum(_bytes(v["text"]) for v in self.versions),
                "first_ms": self.versions[0]["at_ms"], "last_ms": self.versions[-1]["at_ms"],
                "last_received_ms": self.versions[-1]["received_ms"], "parts_lost": False,
                "versions": len(self.versions)}


def _report(at, boot):
    return "\n".join([f"Sentry USB report, {_iso(at)}", f"Boot {boot[:8]}, up 18 hours", "Disk: 61 % used, healthy",
                      "Wi-Fi: ExampleNet, 192.0.2.61, -58 dBm", "Bluetooth to the car: connected"]) + "\n"


def _made_up(now):
    """name -> file, as the Pi would have sent them by `now`."""
    old, new = BOOTS
    restart = now - 18 * HOUR
    # the Pi has no clock of its own: after a start it goes on from the last time it knew, until the network tells it
    wrong = restart - 3 * HOUR

    journal = _Log()
    for i, t in enumerate(range(now - 30 * HOUR, restart - 3 * HOUR, 10 * MIN)):
        journal.add(f"{_iso(t)} sentryusb archiveloop[412]: Waiting for the home network (look {i + 1})", t, t + 20 * MIN, old)
    for i in range(4):
        t = wrong + i * 5 * SEC
        journal.add(f"{_iso(t)} sentryusb systemd[1]: Started service {i + 1} of 4", t, restart + 2 * MIN, new, gen=2, synced=False)
    for i, t in enumerate(range(restart + 3 * MIN, now - MIN, 15 * MIN)):
        journal.add(f"{_iso(t)} sentryusb sentryusb-ble[630]: The car answered in {180 + i % 9 * 10} ms", t, t + MIN, new, gen=2)

    archive = _Log()
    a = now - 28 * HOUR
    archive.add(f"{_iso(a)} Started the archive loop", a, a + MIN, old)
    archive.add(f"{_iso(a + MIN)} {HTML}", a + MIN, a + 2 * MIN, old)
    archive.add(f"{_iso(a + 2 * MIN)} Copying failed, the share did not answer", a + 2 * MIN, a + 3 * MIN, old)
    for text in ("    rsync: connection unexpectedly closed", "    rsync error: error in socket IO (code 10)"):
        archive.add(text, a + 2 * MIN, a + 3 * MIN, old, at_from="before")
    b = now - 25 * HOUR
    archive.add(f"{_iso(b)} Archiving again, 12 clips left", b, b + MIN, old, lost=True)
    archive.add(f"{_iso(b + MIN)} {LONG}", b + MIN, b + 2 * MIN, old)
    c = restart + 5 * MIN
    archive.add(f"{_iso(c)} Started the archive loop", c, c + MIN, new)
    archive.add(f"{_iso(c + MIN)} Nothing to archive", c + MIN, c + 2 * MIN, new)

    ble = _Log()
    for gen, t in ((1, now - 12 * HOUR), (3, now - 6 * HOUR)):  # (the second file was gone before it could be sent)
        for i in range(3):
            ble.add(f"{_iso(t + i * MIN)} Connected to the car, strength -{61 + i} dBm", t + i * MIN, t + 5 * MIN, new, gen=gen)

    kernel = _Log()
    for i in range(5):
        kernel.add(f"[    {i}.214006] usb 1-1: made-up kernel line {i + 1}", restart + 4 * MIN, restart + 4 * MIN, new,
                   at_from="received")

    own = _Log()
    own.add(f"{_iso(now - 5 * HOUR)} A file this server was never told of", now - 5 * HOUR, now - 5 * HOUR + MIN, new)

    wifi = _State()
    for i, dbm in enumerate((-71, -64, -58)):
        t = now - (9 - 3 * i) * HOUR
        wifi.add(f"Network: ExampleNet\nAddress: 192.0.2.61\nStrength: {dbm} dBm\n<b>Drop-outs today:</b> {i}\n", t, t + MIN, new)
    report = _State()
    report.add(_report(now - 10 * HOUR, new), now - 10 * HOUR, now - 10 * HOUR + MIN, new)

    return {"journal.log": journal, "archiveloop.log": archive, "sentryusb-ble.log": ble, "kernel.log": kernel,
            "my-own-script.log": own, "wifi-health-latest.txt": wifi, "diagnostics.txt": report}


def _kept(app):
    """What each car's Sentry USB sent: {files, pi_ms, synced, more}."""
    st = app.store.__dict__
    if "pi_logs" not in st:
        now = app.clock.now()
        now -= now % SEC
        # (setdefault: of two first looks at once, one's lines stay)
        st.setdefault("pi_logs", {CAR: {"files": _made_up(now), "pi_ms": now - MIN, "synced": True, "more": False}})
    return st["pi_logs"]


def _files(req):
    return _kept(req.app).get(req.car, {}).get("files", {})


def _file(req, kind=None):
    """(name, file) of `?name=`, of this kind when one is given."""
    name = req.q("name")
    if not name:
        raise bad_input({"name": "Required: a file's name."})
    if len(name) > MAX_NAME:
        raise bad_input({"name": f"At most {MAX_NAME} characters."})
    f = _files(req).get(name)
    if f is None or (kind and f.kind != kind):
        raise not_found("no_such_log", "There is no such log of this car.")
    return name, f


def _link(req):
    """(paired, online, whether its version can be asked for its logs) of the car's Sentry USB."""
    x = car_commands._state(req.app)  # (first: it pairs c1 when the server was started so)
    d = (car_control._cars(req).get(req.car) or {}).get("paired")
    if not d or d["state"] == "needs_repair":
        return False, False, False
    return True, car_commands._live(req.app, req.car)[1]["online"], x["scenario"] not in ("few", "older-usb")


def overview(req):
    paired, online, knows = _link(req)
    k = _kept(req.app).get(req.car) or {"files": {}}
    files = sorted((f.view(n) for n, f in k["files"].items()), key=lambda v: (-v["last_received_ms"], v["name"]))
    return {"paired": paired, "online": online, "can_ask": paired and online and knows,
            "last_received_ms": files[0]["last_received_ms"] if files else None,
            "last_pi_ms": k["pi_ms"] if files else None, "synced": k["synced"] if files else None,
            "more": k["more"] if files else None, "bytes": sum(v["bytes"] for v in files), "keep_days": KEEP_DAYS,
            "max_bytes": MAX_BYTES, "files": files}


def _marks(r, older):
    """What lies between a line and the next older one, in the real server's order."""
    out = []
    if older is not None:
        if older["boot"] and r["boot"] and older["boot"] != r["boot"]:
            out.append("boot")
        if older["gen"] != r["gen"]:
            out.append("new_file")
    if r["lost"]:
        out.append("lost")
    if not r["synced"]:
        out.append("clock")
    return out


def lines(req):
    _, f = _file(req)
    text = req.q("q") or ""
    if len(text) > 200:
        raise bad_input({"q": "At most 200 characters."})
    text = text.lower()
    a, b = req.period()
    if req.q("to_ms") in (None, ""):
        b = None  # (a Pi's clock may be ahead: with no end asked for, its lines are not left out)
    rows, out = f.rows if f.kind == "log" else [], []  # (a small file has versions, no lines)
    for i in range(len(rows) - 1, -1, -1):
        r = rows[i]
        marks = _marks(r, rows[i - 1] if i else None)
        if text in r["text"].lower() and a <= r["at_ms"] and (b is None or r["at_ms"] < b):
            out.append((i, r, marks))
        elif out:
            # what a filter hides still counts for the line before it in the list
            out[-1][2].extend([m for m in marks if m not in out[-1][2]])
    items, nxt = page(req, out, lambda p: (-p[0],))
    return {"items": [{"id": r["id"], "at_ms": r["at_ms"], "at_from": r["at_from"], "received_ms": r["received_ms"],
                       "text": r["text"][:MAX_TEXT], "boot": r["boot"], "marks": marks}
                      for _, r, marks in items], "next": nxt}


def state(req):
    name, f = _file(req, "state")
    want = req.q("version") or ""
    if len(want) > MAX_NAME:
        raise bad_input({"version": f"At most {MAX_NAME} characters."})
    v = f.versions[-1] if not want else next((x for x in f.versions if x["version"] == want), None)
    if v is None:
        raise not_found("no_such_log", "There is no such version of this file.")
    return {"name": name, **v, "versions": [{"version": x["version"], "received_ms": x["received_ms"], "at_ms": x["at_ms"],
                                            "bytes": _bytes(x["text"])} for x in f.versions[::-1][:MAX_VERSIONS]]}


def _today(req):
    return datetime.datetime.fromtimestamp(req.now / 1000, datetime.timezone.utc)


def _attached(req, body, content_type, filename, said):
    req.store.record(req.account, "pi-log-downloaded", f"car:{req.car}",
                     f"Downloaded {said} of the Sentry USB of {req.store.car_meta(req.car)['name']}.")
    return Response(200, body, content_type,
                    {"Content-Disposition": f'attachment; filename="{filename}"', "Cache-Control": "no-store"})


def file(req):
    name, f = _file(req)
    return _attached(req, f.text(), "text/plain; charset=utf-8", f"sentry-usb-{req.car}-{_today(req):%Y-%m-%d}-{name}", name)


def zip_all(req):
    files = _files(req)
    if not files:
        raise not_found("no_such_log", "There are no logs of this car.")
    day = _today(req)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, f in sorted(files.items()):
            z.writestr(zipfile.ZipInfo(name, date_time=day.timetuple()[:6]), f.text(), zipfile.ZIP_DEFLATED)
    return _attached(req, buf.getvalue(), "application/zip", f"sentry-usb-logs-{req.car}-{day:%Y-%m-%d}.zip", "all logs")


def _tell(app, car):
    app.events.publish("pi_log", {"car": car}, car=car, admins_only=True)


def ask(req):
    for k in req.json():
        raise bad_input({k: "Unknown field."})
    paired, online, knows = _link(req)
    if not paired:
        raise conflict("not_paired", "No Sentry USB is paired with this car.")
    if not online:
        raise conflict("pi_offline", "The Sentry USB is not connected now.")
    if not knows:
        raise conflict("not_supported", "The Sentry USB's version can't be asked for its logs.")
    req.store.record(req.account, "pi-log-asked", f"car:{req.car}",
                     f"Asked the Sentry USB of {req.store.car_meta(req.car)['name']} for its logs.")
    # (the Pi makes a new report when it is asked)
    k = _kept(req.app).setdefault(req.car, {"files": {}})
    k.update(pi_ms=req.now, synced=True, more=False)
    k["files"].setdefault("diagnostics.txt", _State()).add(_report(req.now, BOOTS[1]), req.now, req.now, BOOTS[1])
    _tell(req.app, req.car)
    return {"asked": True}


def delete(req):
    n = sum(f.view(name)["bytes"] for name, f in _files(req).items())
    if n:
        _kept(req.app).pop(req.car)
        req.store.record(req.account, "pi-log-deleted", f"car:{req.car}",
                         f"Deleted the Sentry USB logs of {req.store.car_meta(req.car)['name']} ({-(-n // 1024)} KB).")
        _tell(req.app, req.car)
    return {"deleted_bytes": n}


def dev(app, raw):
    """`POST /__dev/pi-log` `{ car, text, name?, kind?, more? }`: the car's Sentry USB sends one more line of a log, or a
    new version of a state file."""
    try:
        body = json.loads(raw or b"{}")
    except ValueError:
        raise bad_input({"body": "Not JSON."}) from None
    body = body if isinstance(body, dict) else {}
    car, text, name, kind = body.get("car"), body.get("text"), body.get("name", "archiveloop.log"), body.get("kind", "log")
    if not isinstance(car, str) or not app.ds.exists(car):
        raise no_such_car()
    if not isinstance(text, str) or not text or not isinstance(name, str) or not NAME.fullmatch(name) \
            or kind not in ("log", "state"):
        raise bad_input({"text": "Text, with the name and the kind (log, state) of a file."})
    now = app.clock.now()
    with app.write_lock:
        k = _kept(app).setdefault(car, {"files": {}})
        k.update(pi_ms=now, synced=True, more=body.get("more") is True)
        f = k["files"].setdefault(name, _Log() if kind == "log" else _State())
        if f.kind != kind:
            raise bad_input({"kind": "This file is of the other kind."})
        if kind == "log":
            f.add(text, now, now, BOOTS[1], gen=f.rows[-1]["gen"] if f.rows else 1)
        else:
            f.add(text, now, now, BOOTS[1])
    _tell(app, car)
    return {"name": name}


def register(router):
    base = "/api/v1/cars/{car}/pi-logs"
    router.add(base, GET=overview, DELETE=delete, admin=("GET", "DELETE"))
    router.add(base + "/lines", GET=lines, admin=("GET",))
    router.add(base + "/state", GET=state, admin=("GET",))
    router.add(base + "/file", GET=file, admin=("GET",))
    router.add(base + "/zip", GET=zip_all, admin=("GET",))
    router.add(base + "/ask", POST=ask, admin=("POST",))
