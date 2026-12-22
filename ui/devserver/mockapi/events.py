"""Server-sent events (/api/v1/events): live `now` deltas, `rows`, `fleet`, `prefs`, `notice`, and the live figures
`job`, `health`, `connections`, `storage` and `feed` (as the real server's crates/web/src/live.rs).

A ticker computes each featured car's "now" object every --sse-interval-ms and sends what changed
to every stream whose account may see that car (a car whose Overview shows its live stream: every 250 ms while
its values change, every 2 s while only their times move, as the server's live tick, `live_nows`). A stream's first
`now` event for a car carries the whole object; later ones only the fields that changed (merge them into what you have).
With --rows-every-s N every featured car also gets a `rows` event every N seconds, the one the real server sends after
each log (its four kinds, from hours before the log): the pages load their lists again, so their refreshes can be
watched (ui/tools/check.js --stable) without waiting for a drive to end. With --rebuild-running that is every second
unless --rows-every-s says otherwise, as while a long rebuild rewrites the car's rows window by window
(ui/tools/scroll.js).

The live figures are worked out with the same handlers as their GET routes, every LIVE_TICK_S while a stream is
open, and each topic (a job's kind and id, a car's health, the connections, the storage) is sent only when its value
changed (leaving out a top-level `read_ms`) and its gap since the last one passed: 0.5 s for a job, 1 s for health
and connections, 2 s for storage. `health` goes to the streams that see the car; the others to admins' streams only.
A topic that takes long to work out is looked at less often (at most a twentieth of the time goes to it).

`thermal` goes only to the streams of a sign-in session that watches the car's Thermal page (thermal_feed.py).
"""

from __future__ import annotations

import queue
import threading
import time

from .conventions import json_bytes
from .live import now_object

LIVE_TICK_S = 0.25
# a car whose Overview shows its live stream and whose frames change no value: its Now again this long after the last
# (the server's live_tick::LIVE_REFRESH_MS)
LIVE_REFRESH_S = 2.0
# the times beside the values, which each live Now moves (sans_times)
TIMES = frozenset({"at_ms", "last_ms", "received_ms", "arrived_ms", "age_s", "last_frame_ms"})
JOB_GAP_S, HEALTH_GAP_S, CONNECTIONS_GAP_S, STORAGE_GAP_S, FEED_GAP_S = 0.5, 1.0, 1.0, 2.0, 1.0
SHARE = 20
# a compaction pass started from a page moves one notch on this often while a stream is open
COMPACTION_NOTCH_S = 2.0
# the live account the figures are read as (an admin that sees every car)
_LIVE_ACCOUNT = {"id": "_live", "name": "server", "role": "admin", "cars": "all"}

# what the real server says after every log, whatever it held (crates/engine/src/pipeline.rs), and how long before the
# log its span starts (the real one's is the last settled piece before it)
LOG_ROW_KINDS = ["drives", "charges", "states", "visits"]
LOG_ROWS_BACK_MS = 6 * 3_600_000
ROW_KINDS = {"drive": ["drives", "states"], "charge": ["charges", "states"], "parked": ["visits", "states"],
             "gap": ["states"], "update": ["updates", "states"]}


_MISSING = object()

# the look for missing CAN logs (the `job` of kind `missing_scan`) when none ran since the start
MISSING_SCAN_IDLE = {"state": "idle", "keys_done": 0, "keys_total": 0, "found": 0, "started_ms": None,
                     "finished_ms": None}


def _pair(v):
    return "value" in v and "at_ms" in v


def diff(old, new):
    """What changed from `old` to `new`, field by field, as the real server's delta: a { value, at_ms } pair
    (whatever else it carries, such as `sources`), an array and anything not an object go whole; a field
    gone is null."""
    out = {}
    for k, v in new.items():
        o = old.get(k, _MISSING)
        if isinstance(v, dict) and isinstance(o, dict) and not _pair(v):
            d = diff(o, v)
            if d:
                out[k] = d
        elif o is _MISSING or o != v:
            out[k] = v
    for k in old:
        if k not in new:
            out[k] = None
    return out


def sans_times(v):
    """`v` without the times beside its values (TIMES): the same while a page would show the same values."""
    if isinstance(v, dict):
        return {k: sans_times(x) for k, x in v.items() if k not in TIMES}
    if isinstance(v, list):
        return [sans_times(x) for x in v]
    return v


def _is_live_pair(x):
    return (isinstance(x, dict) and "value" in x and "at_ms" in x
            and any(isinstance(s, dict) and s.get("kind") == "smo_live" for s in x.get("sources") or []))


def hold_live_times(new, old):
    """Between two refreshes, each live-stream value (`sources` `smo_live`) of `new` whose value is `old`'s keeps
    `old`'s time, so a page is sent only the values that changed (as the server's query::now::hold_live_times)."""
    if not isinstance(new, dict) or not isinstance(old, dict):
        return
    for k, x in new.items():
        o = old.get(k)
        if _is_live_pair(x):
            if (_is_live_pair(o) and o.get("value") == x.get("value") and o.get("at_ms") is not None
                    and x.get("at_ms") is not None and o["at_ms"] <= x["at_ms"]):
                x["at_ms"] = o["at_ms"]
        elif isinstance(x, dict) and k not in ("live", "inputs"):
            hold_live_times(x, o)
        elif isinstance(x, list) and isinstance(o, list) and len(o) == len(x):
            # (the tyres: each one's pair)
            hold_live_times(dict(enumerate(x)), dict(enumerate(o)))


class Stream:
    def __init__(self, session):
        self.session = session
        self.q = queue.Queue(maxsize=1000)
        self.sent_full = set()
        self.closed = False
        self.shown = {}  # an admin of some cars' live figures as last sent, filtered, per topic

    def push_shown(self, event, data, topic=None):
        """Queue a filtered live figure of an admin of some cars only when it differs (leaving out `read_ms`) from
        the one last sent on its topic (`topic`, else the event's), as the server: a frame for each change of another
        car's would tell them when that car is busy."""
        topic = topic or event
        key = _comparable(data)
        if self.shown.get(topic) == key:
            return
        self.shown[topic] = key
        self.push(event, data)

    def push(self, event, data):
        """Queue one event. A reader that fell 1000 events behind would miss a `now` delta and merge the
        later ones into stale values, so its stream is ended instead: the page reconnects and loads again."""
        if self.closed and event != "_close":
            return
        try:
            self.q.put_nowait((event, data))
        except queue.Full:
            self.closed = True  # the reader is busy with the queue, so it sees `closed` at its next event


def _comparable(v):
    if isinstance(v, dict) and "read_ms" in v:
        return {k: x for k, x in v.items() if k != "read_ms"}
    return v


class Throttle:
    """What was sent last per topic: a new value goes out only when it differs and the topic's gap passed. A change
    that comes too soon is not kept: the topic is worked out again at its next look, and sent then."""

    def __init__(self):
        self.sent = {}

    def offer(self, topic, value, gap, now):
        key = _comparable(value)
        last = self.sent.get(topic)
        if last is not None and (last[0] == key or now - last[1] < gap):
            return False
        self.sent[topic] = (key, now)
        return True

    def clear(self):
        self.sent.clear()


def connections_for(sees, data):
    """The connections overview as an admin of some cars gets it (the server's `overview::shown_for`): the CAN Bridge
    rows of the cars `sees` and the row of no car (the release check), with their problems and the totals recounted."""
    keep = [c for c in data.get("connections", [])
            if c.get("kind") == "release_check"
            or (c.get("kind") == "smo" and c.get("car") and sees(c["car"]))]
    ids = {c["id"] for c in keep}
    totals = {k: 0 for k in data.get("totals", {})}
    for c in keep:
        if c.get("status") in totals:
            totals[c["status"]] += 1
    return {**data, "connections": keep, "totals": totals,
            "problems": [p for p in data.get("problems", []) if p.get("connection") in ids]}


class EventHub:
    def __init__(self, app):
        self.app = app
        self.lock = threading.Lock()
        self.streams = []
        self.last = {}
        self.last_seg = {}
        self.live_cars = set()  # the cars whose Overview showed their live stream at the last look (live_nows)
        self.live_sent = {}  # when each such car's Now last went (time.monotonic(): live_nows)
        self.live_restamped = {}  # when each such car's values' times were last made current (hold_live_times)
        self.seq = 0
        self.forced_rows_at = None  # time.monotonic() of the last --rows-every-s event
        self.throttle = Throttle()
        self.due = {}  # group -> time.monotonic() it is looked at next
        self.notch_at = None  # time.monotonic() a running compaction last moved on
        self.trim_notch_at = None  # time.monotonic() the trimming of old CAN logs last moved on
        self.stop = threading.Event()
        self.thread = None

    def start(self):
        if self.thread is None:
            self.thread = threading.Thread(target=self._run, name="sse-ticker", daemon=True)
            self.thread.start()

    def shutdown(self):
        self.stop.set()
        with self.lock:
            for s in self.streams:
                s.closed = True
                s.push("_close", None)

    def cut(self):
        """Every open stream ends, as at a restart; new ones are taken."""
        with self.lock:
            for s in self.streams:
                s.closed = True
                s.push("_close", None)

    def subscribe(self, session):
        s = Stream(session)
        with self.lock:
            self.streams.append(s)
        return s

    def unsubscribe(self, s):
        with self.lock:
            if s in self.streams:
                self.streams.remove(s)

    def next_id(self):
        with self.lock:
            self.seq += 1
            return self.seq

    def publish(self, event, data, car=None, account_id=None, admins_only=False, every_car=False):
        st = self.app.store
        with self.lock:
            targets = list(self.streams)
        for s in targets:
            acc = s.session["account"]
            if account_id is not None and acc["id"] != account_id:
                continue
            if admins_only and acc.get("role") != "admin":
                continue
            if car is not None and not st.sees(acc, car):
                continue
            if every_car and acc.get("cars") != "all":
                continue
            if event == "job" and acc.get("cars") != "all":
                # an admin of some cars hears none of the jobs' events (as the server): the full rebuild's is every
                # car's run, and when it goes out tells when another car's progress moved; theirs is read again at
                # each look instead (full_look)
                continue
            if event == "health" and acc.get("cars") != "all":
                # (the rebuild speed is the server's whole decoding, any car's: left out, and a car's health that then
                # reads as the last one sent of it is not sent again, so another car's decoding sends nothing)
                shown = dict(data, health=dict(data["health"], rebuild_speed=None))
                s.push_shown(event, shown, topic=f"health:{car}")
                continue
            if event == "connections" and acc.get("cars") != "all":
                # as the server: an admin of some cars gets their own cars' rows and those of no car alone, and only
                # when they read otherwise than the last ones sent (another car's change sends nothing)
                s.push_shown(event, connections_for(lambda c: st.sees(acc, c), data))
                continue
            s.push(event, data)

    def full_look(self):
        """A look at the full rebuild (each look at the jobs, changed or not, as the server's `FullRebuildLook`): each
        admin of some cars gets their status read again, a run of their cars alone, its id the full rebuild's own "",
        only when it reads otherwise than the last one sent. Their frames follow their own view at the looks' pace,
        never another car's progress."""
        from .conventions import Req
        from .resources.fullrebuild import status as full_status
        st = self.app.store
        with self.lock:
            targets = list(self.streams)
        for s in targets:
            acc = s.session["account"]
            if acc.get("role") != "admin" or acc.get("cars") == "all":
                continue
            req = Req(self.app, "GET", "/api/v1/system/full-rebuild", {}, {}, b"", {}, {"account": acc})
            with st.lock:
                status = full_status(req)
            s.push_shown("job", {"kind": "full_rebuild", "id": "", "status": status})

    def account_cars_changed(self, account, old, new, prefs):
        """An account's car list changed: its streams get a `fleet` event per car added or removed (one
        `{ car: null, change: "list_changed" }` when more than 100 changed) and its preferences again,
        whose order and pins now list other cars. A car taken away starts from a whole `now` if it comes back."""
        ds = self.app.ds

        def ids(v):
            if v != "all":
                return set(v)
            n = ds.total_cars()
            return None if n > 1000 else {f"c{i}" for i in range(0, n + 1) if ds.exists(f"c{i}")}

        a, b = ids(old), ids(new)
        if a is not None and b is not None:
            added, removed = sorted(b - a, key=lambda c: int(c[1:])), sorted(a - b, key=lambda c: int(c[1:]))
            events = [{"car": c, "change": "added", "name": self.app.store.car_meta(c)["name"]} for c in added] + \
                     [{"car": c, "change": "removed", "name": None} for c in removed]
            if len(events) > 100:
                events = [{"car": None, "change": "list_changed", "name": None}]
        else:
            events = [] if old == new else [{"car": None, "change": "list_changed", "name": None}]
        with self.lock:
            targets = [s for s in self.streams if s.session["account"]["id"] == account["id"]]
        for s in targets:
            s.sent_full = {c for c in s.sent_full if self.app.store.sees(account, c)}
            if old != new:
                # the filtered figures last sent are forgotten (as the server): what went out meanwhile is not them
                s.shown.clear()
            for e in events:
                s.push("fleet", e)
            if events:
                s.push("prefs", prefs)

    def end_session(self, token):
        with self.lock:
            targets = [s for s in self.streams if s.session.get("token") == token]
        for s in targets:
            s.closed = True
            s.push("_close", None)

    def _run(self):
        interval = self.app.cfg.sse_interval_ms / 1000
        next_tick = time.monotonic() + 0.3
        while not self.stop.wait(max(0.0, min(LIVE_TICK_S, next_tick - time.monotonic()))):
            if time.monotonic() >= next_tick:
                next_tick = time.monotonic() + interval
                self._safely(self.tick)
            self._safely(self.live_round)

    def _safely(self, fn):
        try:
            fn()
        except Exception as e:  # keep ticking; a dev server should not die from one bad tick
            if self.app.cfg.verbose:
                import traceback
                traceback.print_exception(e)

    # ------------------------------------------------------------------ live figures
    def _get(self, path):
        """The body GET `path` answers now, read as the server (an admin that sees every car)."""
        from .conventions import Req
        from .server import _strip
        route, params = self.app.router.match(path)
        req = Req(self.app, "GET", path, {}, {}, b"", params or {}, {"account": _LIVE_ACCOUNT})
        req.client_ip = None
        return _strip(route.handlers["GET"](req)), req

    def _group_due(self, name, gap, fn):
        """Runs group `name` when due; one that took long is looked at less often."""
        t0 = time.monotonic()
        if t0 < self.due.get(name, 0):
            return []
        try:
            out = fn()
        except Exception as e:  # a state some handler refuses (a fresh server, a move): nothing this round
            if self.app.cfg.verbose:
                import traceback
                traceback.print_exception(e)
            out = []
        t1 = time.monotonic()
        self.due[name] = t1 + max(gap, (t1 - t0) * SHARE)
        return out

    def _compaction(self, advance):
        from .resources import system
        from .conventions import Req
        req = Req(self.app, "GET", "/api/v1/system/storage/detail", {}, {}, b"", {}, {"account": _LIVE_ACCOUNT})
        with self.app.store.lock:
            return system._compaction(req, advance=advance)

    def _can_trim(self, advance):
        from .resources import system
        from .conventions import Req
        req = Req(self.app, "GET", "/api/v1/system/storage/detail", {}, {}, b"", {}, {"account": _LIVE_ACCOUNT})
        with self.app.store.lock:
            return system._can_trim(req, advance=advance)

    def _jobs(self):
        st = self.app.store
        out = []
        fr, _ = self._get("/api/v1/system/full-rebuild")
        out.append(("full_rebuild", "", fr))
        out.append(("compaction", "", self._compaction(False)))
        out.append(("can_trim", "", self._can_trim(False)))
        for eid in list(st.exports):
            try:
                v, _ = self._get(f"/api/v1/system/exports/{eid}")
            except Exception:
                continue  # removed meanwhile
            out.append(("export", eid, v))
        out.append(("missing_scan", "", dict(getattr(st, "missing_scan", None) or MISSING_SCAN_IDLE)))
        for iid in list(st.imports):
            try:
                v, _ = self._get(f"/api/v1/imports/{iid}")
            except Exception:
                continue
            out.append(("import", iid, v))
        return [(("job", kind, jid), "job", None, True, {"kind": kind, "id": jid, "status": v}, JOB_GAP_S)
                for kind, jid, v in out]

    def _invoices(self):
        out = []
        for src in ("tesla", "teslafi"):
            v, _ = self._get(f"/api/v1/integrations/{src}")
            out.append((("job", "invoices", src), "job", None, True,
                        {"kind": "invoices", "id": src, "status": v["invoices"]}, JOB_GAP_S))
        return out

    def _health(self):
        out = []
        for car in self.app.ds.featured:
            v, _ = self._get(f"/api/v1/cars/{car}/health")
            out.append((("health", car), "health", car, False, {"car": car, "health": v}, HEALTH_GAP_S))
        return out

    def _connections(self):
        v, _ = self._get("/api/v1/integrations/overview")
        return [(("connections",), "connections", None, True, v, CONNECTIONS_GAP_S)]

    def _feed(self):
        from .conventions import Req
        from .resources import feeds
        req = Req(self.app, "GET", "/api/v1/events", {}, {}, b"", {}, {"account": _LIVE_ACCOUNT})
        req.client_ip = None
        return [(("feed",), "feed", None, True, feeds.seqs(req), FEED_GAP_S)]

    def _storage(self):
        v, _ = self._get("/api/v1/system/storage")
        v["compaction"] = self._compaction(False)
        return [(("storage",), "storage", None, True, v, STORAGE_GAP_S)]

    def live_round(self):
        """One look at the live figures: what changed (and whose gap passed) is published."""
        app = self.app
        with self.lock:
            streams = list(self.streams)
        if not streams:
            self.throttle.clear()
            self.due.clear()
            self.notch_at = self.trim_notch_at = None
            return
        self._safely(lambda: self.live_nows(streams))
        self._safely(lambda: self.app.thermal.look(streams))
        from . import uploads
        uploads.advance(app, app.clock.now())
        mono = time.monotonic()
        # a compaction pass started from a page moves on by itself while a page watches
        c = app.store.compaction
        if c is not None and c.get("status") == "running":
            if self.notch_at is None:
                self.notch_at = mono
            elif mono - self.notch_at >= COMPACTION_NOTCH_S:
                self.notch_at = mono
                self._compaction(True)
        else:
            self.notch_at = None
        # and so does the trimming of old CAN logs once it is turned on
        from .resources.system import trim_moving
        if trim_moving(app.store):
            if self.trim_notch_at is None:
                self.trim_notch_at = mono
            elif mono - self.trim_notch_at >= COMPACTION_NOTCH_S:
                self.trim_notch_at = mono
                self._can_trim(True)
        else:
            self.trim_notch_at = None
        admins = any(s.session["account"].get("role") == "admin" for s in streams)
        out = []
        looked = False
        if admins:
            before = self.due.get("jobs")
            out += self._group_due("jobs", JOB_GAP_S, self._jobs)
            looked = self.due.get("jobs") != before  # (the jobs were looked at this round)
            out += self._group_due("invoices", JOB_GAP_S * 2, self._invoices)
        out += self._group_due("health", HEALTH_GAP_S, self._health)
        if admins:
            out += self._group_due("connections", CONNECTIONS_GAP_S, self._connections)
            out += self._group_due("storage", STORAGE_GAP_S, self._storage)
            out += self._group_due("feed", FEED_GAP_S, self._feed)
        now = time.monotonic()
        for topic, name, car, admins_only, data, gap in out:
            if self.throttle.offer(topic, data, gap, now):
                # `feed` only for admins who see every car (a ring is about any car); `connections` filtered by publish
                self.publish(name, data, car=car, admins_only=admins_only, every_car=name in ("feed", "storage"))
        if looked:
            self._safely(self.full_look)

    def tick(self):
        app = self.app
        t = app.clock.now()
        with self.lock:
            streams = list(self.streams)
        every = app.cfg.rows_every_s or (1.0 if app.cfg.rebuild_running else 0)
        mono = time.monotonic()
        forced = bool(every) and (self.forced_rows_at is None or mono - self.forced_rows_at >= every - 0.05)
        if forced:
            self.forced_rows_at = mono
        for car_id, h in app.ds.featured.items():
            if forced:
                self.publish("rows", {"car": car_id, "kinds": LOG_ROW_KINDS, "from_ms": t - LOG_ROWS_BACK_MS, "to_ms": t},
                             car=car_id)
            # rows: a piece started or finished since the last tick
            i = h.seg_index_at(t)
            prev = self.last_seg.get(car_id)
            if prev is not None and i is not None and i != prev:
                a = h.segs[min(prev, i)].start
                kinds = sorted({k for j in range(min(prev, i), max(prev, i) + 1) for k in ROW_KINDS[h.segs[j].kind]})
                self.publish("rows", {"car": car_id, "kinds": kinds, "from_ms": a, "to_ms": t}, car=car_id)
            self.last_seg[car_id] = i
            if not streams:
                continue
            self._send_now(car_id, t, streams)

    def _send_now(self, car_id, t, streams, refresh_s=None):
        """The car's Now to each stream that sees it: whole the first time, then what changed (nothing: no event).
        With `refresh_s` (a car whose Overview shows its live stream): a Now whose values are those of the last one
        sent (only their times moved) is held until `refresh_s` after it, as the server's live tick holds it; a stream
        that opens still gets it whole."""
        app = self.app
        obj = now_object(app, car_id, t)
        # (in /now only, never on the stream, as the server)
        obj.pop("wall_connector", None)
        old = self.last.get(car_id)
        mono = time.monotonic()
        held = (refresh_s is not None and old is not None and sans_times(old) == sans_times(obj)
                and mono - self.live_sent.get(car_id, float("-inf")) < refresh_s)
        delta = None
        if not held:
            # (between two refreshes the values that did not change keep the times last sent: only those that
            # changed go)
            if refresh_s is not None and old is not None and \
                    mono - self.live_restamped.get(car_id, float("-inf")) < refresh_s:
                hold_live_times(obj, old)
            elif refresh_s is not None:
                self.live_restamped[car_id] = mono
            else:
                self.live_restamped.pop(car_id, None)
            delta = diff(old, obj) if old is not None else obj
            self.last[car_id] = obj
            if refresh_s is not None:
                self.live_sent[car_id] = mono
        for s in streams:
            if not app.store.sees(s.session["account"], car_id):
                continue
            if car_id not in s.sent_full:
                s.sent_full.add(car_id)
                s.push("now", {"car": car_id, "now": obj})
            elif delta:
                s.push("now", {"car": car_id, "now": delta})

    def live_nows(self, streams):
        """The cars whose Overview shows their live stream: their Now each LIVE_TICK_S (250 ms, the server's
        live_now_every_ms) when its values changed, as the server's live tick sends it while frames change them, and
        LIVE_REFRESH_S after the last when only their times moved; the stopped Now goes the same way, and a car whose
        switch went off gets its Now without `live` at the next look."""
        from .resources import live_links
        t = self.app.clock.now()
        cars = live_links.overview_cars(self.app)
        for car_id in sorted(set(cars) | self.live_cars):
            self._send_now(car_id, t, streams, refresh_s=LIVE_REFRESH_S if car_id in cars else None)
        self.live_cars = set(cars)


def frame(event, data, eid):
    return b"event: " + event.encode() + b"\nid: " + str(eid).encode() + b"\ndata: " + json_bytes(data) + b"\n\n"
