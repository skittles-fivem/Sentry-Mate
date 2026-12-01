"""The full rebuild (docs/ui-api.md: /cars/{car}/full-rebuild, /system/full-rebuild): made up, as the real server's
crates/engine/src/full.rs and crates/web/src/resources/full_rebuild.rs answer it.

A job started here runs on the virtual clock: each car's copying, decoding (its logs and bytes made up from its
history's length), days and switch take a set share of FULL_MS; it ends done. `--full-rebuild running` starts the
server with one of every car under way (a long one, a third through: screenshots), `--full-rebuild failed` with one
that failed on c2 (the old history kept), `--full-rebuild offered` with c1's history made with an older decoding and
the automatic run off (the notice offers it), `--full-rebuild planned` with a new version's run of every car waiting
its grace, `--full-rebuild paused` with a run paused part way after an earlier one was cancelled, `--full-rebuild
switch-waiting` / `switch-copying` / `switch-stopped` / `switch-failed` with one held at its first car's switch (waiting
for the car's lock, copying the inputs' series, its worker gone after a panic with the switch tried again soon, failed
with the car half switched). The POST asks for the admin's password again (as tesla.reconfirm); one while another runs joins it
(`joined: true`). PATCH `{ when }` starts the one under way now, puts it off until tonight or pauses it: a held run
does not move on the virtual clock. Each status says why it runs (`causes`) and has the last rebuilds (`history`).

An admin of some cars is shown a run of their cars alone (the server's engine::full_view): each car of a run keeps
its part (when and why it was taken in, `parts`), and their status, history, `joined`, the live `job` event and the
audit entries of their cars are made of their cars' parts alone, each car at its own turn (`slots`): queued while
another car's turn runs, done when theirs is.
"""

from __future__ import annotations

from ..conventions import Response, json_bytes
from ..errors import ApiError, bad_input, invalid
from ..errors import not_allowed
from .tesla import every_car, reconfirm

DAY = 86_400_000
MIN = 60_000
# how long one car takes here (the real one: minutes to hours)
FULL_MS = 3 * MIN
# the shares of a car's time: copying, decoding, days, switching
SHARES = (("copying", 0.05), ("decoding", 0.80), ("days", 0.13), ("switching", 0.02))
SERVER_VERSION = "decode-3.rules-3.dbc-614c9494"
OLD_VERSION = "decode-3.rules-1.dbc-614c9494"
DOCS = "https://github.com/skittles-fivem/Sentry-Mate/blob/main/docs/rebuilds.md"
# a new version's grace before it starts by itself
GRACE_MS = 10 * MIN
POSITIONS = {"code": "server_update", "text": "Server updated: positions are worked out differently: fixes that "
             "cannot be real are left out", "link": f"{DOCS}#rules-2"}
EFFICIENCY = {"code": "server_update", "text": "Server updated: charging efficiency is worked out differently: the "
              "energies are compared over one span", "link": f"{DOCS}#rules-3"}
HISTORY_SHOWN = 5


def _owner(name):
    return {"code": "owner", "text": f"Asked for by {name}" if name else "Asked for by an admin", "link": None}


def _seed_history(now, cars):
    """Three made-up rebuilds from before the start, newest first (for Data health's list)."""
    c1 = cars[0] if cars else "c1"
    c2 = cars[1] if len(cars) > 1 else c1
    return [
        {"kind": "positions", "scope": "car", "cars": [c1], "state": "done", "logs": 214,
         "causes": [{"code": "gps_layout", "text": "The car's GPS layout changed: its positions are read again", "link": None}],
         "started_ms": now - 2 * DAY - 4 * MIN, "finished_ms": now - 2 * DAY},
        {"kind": "inputs", "scope": "car", "cars": [c2], "state": "done", "logs": 0,
         "causes": [{"code": "source_order", "text": "The car's source order changed: its inputs are joined again", "link": None}],
         "started_ms": now - 5 * DAY - 2 * MIN, "finished_ms": now - 5 * DAY},
        {"kind": "full", "scope": "all", "cars": list(cars), "state": "done", "logs": 41_280,
         "causes": [POSITIONS], "started_ms": now - 9 * DAY - 130 * MIN, "finished_ms": now - 9 * DAY},
    ]


def _cars(req):
    return [c for c in req.store.ds.featured]


def _sizes(req, cid):
    """A car's made-up logs and bytes: a log a minute awake, about 180 kB each."""
    h = req.store.ds.featured.get(cid)
    days = max(1, (req.now - (h.first_ms if h else req.now - 30 * DAY)) // DAY) if h else 30
    logs = int(days * 1440 * 0.35)
    return logs, logs * 180_000, int(days)


def seed(store, cfg, now):
    """--full-rebuild: the state the server starts in."""
    store.full_rebuild = None
    store.server_settings.setdefault("full_rebuild", {"auto": True})
    store.full_stale = set()
    mode = getattr(cfg, "full_rebuild", "none")
    cars = list(store.ds.featured)
    store.full_history = _seed_history(now, cars)
    if mode == "running" and cars:
        store.full_rebuild = _job(cars, "all", "owner", "admin", now - 20 * MIN, long=True)
    elif mode == "failed" and cars:
        j = _job(cars, "all", "owner", "admin", now - 2 * 3_600_000)
        j["failed_at"] = {"index": min(1, len(cars) - 1), "share": 0.42}
        j["error"] = "Writing the new history: no space left on the disk (os error 28)"
        store.full_rebuild = j
    elif mode == "offered" and cars:
        store.server_settings["full_rebuild"]["auto"] = False
        store.full_stale = {cars[0]}
    elif mode == "planned" and cars:
        store.full_stale = set(cars)
        j = _job(cars, "all", "version", None, now - MIN, long=True)
        j["causes"] = [POSITIONS, EFFICIENCY]
        j["hold"] = {"kind": "grace", "until_ms": now - MIN + GRACE_MS, "since_ms": now - MIN}
        store.full_rebuild = j
    elif mode == "paused" and cars:
        # one cancelled 73 s ago, and the run started after it paused part way through the decoding
        store.full_history.insert(0, {"kind": "full", "scope": "all", "cars": list(cars), "state": "cancelled", "logs": 3_120,
                                      "causes": [_owner("admin")], "started_ms": now - 9 * MIN, "finished_ms": now - 73_000})
        j = _job(cars, "all", "owner", "admin", now - 50 * MIN, long=True)
        j["id"] = 2
        j["hold"] = {"kind": "paused", "until_ms": None, "since_ms": now - 20_000}
        for p in _parts(j):
            p["wait"] = True
        store.full_rebuild = j
    elif mode.startswith("switch-") and cars:
        # the first car's switch: the run's clock stopped there (the switch's own state says what it is doing)
        j = _job(cars, "all", "owner", "admin", now - int(0.99 * 6 * 3_600_000), long=True)
        sw = {"step": "waiting_for_lock", "waiting_for": None, "bytes_copied": 0, "attempts": 0, "retry_at_ms": None,
              "since_ms": now - 4 * MIN, "alive": True}
        if mode == "switch-waiting":
            sw["waiting_for"] = "rebuild job 7 (positions, 3,120 of 9,804 logs)"
            sw["since_ms"] = now - 3 * MIN
        elif mode == "switch-copying":
            sw.update(step="copying_series", bytes_copied=1_840_000_000, since_ms=now - 1500)
        elif mode == "switch-stopped":
            sw.update(step="records", attempts=1, retry_at_ms=now + 25_000, alive=False, since_ms=now - 5_000)
            j["switch_error"] = ("The switch stopped and is tried again (attempt 2 of 5): the full rebuild's worker "
                                 "panicked at crates/engine/src/full.rs:1717:25: index out of bounds")
        else:
            j["failed_at"] = {"index": 0, "share": 0.995}
            j["started_ms"] = now - 6 * 3_600_000 - 30 * MIN
            j["switch_unfinished"] = True
            j["error"] = ("the switch stopped 5 times, the last: the full rebuild's worker panicked at "
                          "crates/engine/src/full.rs:1717:25: index out of bounds. The car's switch to its new history may "
                          "not be finished: start the full rebuild of the car again to finish it")
        j["switch"] = sw
        store.full_rebuild = j
    if store.full_rebuild and mode in ("running", "failed", "paused"):
        store.full_rebuild["causes"] = [_owner("admin")]


def _job(cars, scope, reason, by, start, long=False):
    return {"id": 1, "cars": list(cars), "scope": scope, "reason": reason, "by": by, "started_ms": start,
            "per_car_ms": 6 * 3_600_000 if long else FULL_MS, "cancelled_ms": None, "failed_at": None,
            "error": None, "audited": False, "causes": [_owner(by)] if by else [], "hold": None}


def _shift(j, since, by):
    """The run's start moved on by the time it waited (`by`, from `since`), and the turns set apart (`slots`) not ended
    by then with it."""
    j["started_ms"] += by
    if j.get("slots"):
        j["slots"] = [s + by if s + j["per_car_ms"] > since else s for s in j["slots"]]


def _unwait(j):
    """No car waits a pause or "tonight" any more."""
    j.pop("hold_next", None)
    for p in j.get("parts") or []:
        p.pop("wait", None)


def _settle_hold(now, j):
    """A hold whose time came: the run goes on (its start moved on by the time it waited)."""
    h = j.get("hold")
    if h and h.get("until_ms") is not None and now >= h["until_ms"]:
        _shift(j, h["since_ms"], h["until_ms"] - h["since_ms"])
        j["hold"] = None
        if h["kind"] == "tonight":
            _unwait(j)
    nxt = j.get("hold_next")
    if nxt and not j.get("hold"):
        if nxt.get("until_ms") is not None and now >= nxt["until_ms"]:
            _unwait(j)
            return
        # (a pause or "tonight" of the cars still to do when it was chosen: the run stops when the first of them
        # has its turn, a car taken in after it having gone first)
        slots = _slots(j)
        first = next((i for i, p in enumerate(_parts(j)) if p.get("wait")), None)
        if first is not None and first < len(slots) and now >= slots[first]:
            j["hold"] = {"kind": nxt["kind"], "until_ms": nxt["until_ms"], "since_ms": slots[first]}
            j.pop("hold_next", None)
            _settle_hold(now, j)


def _hold_apart(now, j):
    """A run put off or paused (the server's per-car wait, engine::full::CarPart::wait: of the cars still to do when it
    was chosen) once an ask took cars in or ended a car's wait: when no car still to do waits, it goes on; else the
    cars that wait nothing go before those that wait (after a car under way that waits nothing; a car under way that
    waits gives its turn and starts again later), and the run stops again when the turn of the first that waits
    comes."""
    h = j.get("hold")
    h = h if h and h["kind"] in ("paused", "tonight") else None
    nxt = j.get("hold_next")
    if not h and not nxt:
        return
    kind, until = (h or nxt)["kind"], (h or nxt)["until_ms"]
    parts = _parts(j)
    per = j["per_car_ms"]
    slots = _slots(j)
    clock = h["since_ms"] if h else now
    index = next((i for i, s in enumerate(slots) if clock < s + per), len(parts))
    left = parts[index:]
    if not any(p.get("wait") for p in left):
        _release(now, j)
        return
    if all(p.get("wait") for p in left):
        return
    keep_head = clock > slots[index] and not left[0].get("wait")
    if h:
        _shift(j, h["since_ms"], max(0, now - h["since_ms"]))
        j["hold"] = None
    slots = list(_slots(j))
    start = index + 1 if keep_head else index
    rest = parts[start:]
    order = [p for p in rest if not p.get("wait")] + [p for p in rest if p.get("wait")]
    j["parts"] = parts[:start] + order
    j["cars"] = [p["car"] for p in j["parts"]]
    first = slots[index] + per if keep_head else now
    j["slots"] = slots[:start] + [first + k * per for k in range(len(order))]
    j["hold_next"] = {"kind": kind, "until_ms": until}


def _release(now, j):
    """Start a held run now (each car's own grace ends too: its turn comes right after the car before it)."""
    h = j.get("hold")
    _unwait(j)
    if h:
        _shift(j, h["since_ms"], max(0, now - h["since_ms"]))
        j["hold"] = None
    graced = [p for p in j.get("parts") or [] if p.get("hold")]
    if graced and j.get("slots"):
        per = j["per_car_ms"]
        for i, p in enumerate(j["parts"]):
            p.pop("hold", None)
            if i and j["slots"][i] > now:
                j["slots"][i] = max(now, j["slots"][i - 1] + per)


def _grace_apart(now, j, cars):
    """An admin's ask for some cars of a run waiting a new version's grace (the server's per-car grace,
    engine::full::CarPart::hold): those cars go now, one after the other; each other car keeps its own grace, its turn
    once that ends and the cars before it are done (an ask for one car never ends another car's grace, nor does a car
    wait behind another's)."""
    h = j["hold"]
    parts = _parts(j)
    asked = [p for p in parts if p["car"] in cars]
    rest = [p for p in parts if p["car"] not in cars]
    per = j["per_car_ms"]
    slots = [now + i * per for i in range(len(asked))]
    at = max(h["until_ms"] if h.get("until_ms") is not None else now, now + len(asked) * per)
    slots += [at + k * per for k in range(len(rest))]
    for p in asked:
        p.pop("hold", None)
    for p in rest:
        p["hold"] = dict(h)
    j["parts"] = asked + rest
    j["cars"] = [p["car"] for p in j["parts"]]
    j["slots"] = slots
    j["hold"] = None


def _parts(j):
    """Each car of the run (the server's FullRecord.parts): when and why it was taken in, its causes."""
    if "parts" not in j:
        j["parts"] = [{"car": c, "taken_ms": j["started_ms"], "reason": j["reason"], "causes": list(j.get("causes") or []),
                       "audited": False} for c in j["cars"]]
    return j["parts"]


def _slots(j):
    """When each car's turn begins (one after the other, each per_car_ms long), unless the job says."""
    return j.get("slots") or [j["started_ms"] + i * j["per_car_ms"] for i in range(len(j["cars"]))]


def _stop(j, slots):
    """When the run stopped short, and the index of the car it failed on (None: cancelled); (None, None): it did not."""
    if j.get("stop"):
        return j["stop"]["at"], j["stop"]["failed"]
    if j.get("failed_at"):
        i = j["failed_at"]["index"]
        return slots[i] + int(j["failed_at"]["share"] * j["per_car_ms"]), i
    if j.get("cancelled_ms") is not None:
        return j["cancelled_ms"], None
    return None, None


def _clock(req, j):
    """The run's now: a held run does not move on (seen as it was when the hold began)."""
    _settle_hold(req.now, j)
    held = j.get("hold")
    return held["since_ms"] if held else req.now


def _view(req, j):
    """The status of job `j` at the virtual now."""
    now = _clock(req, j)
    held = j.get("hold")
    cars = j["cars"]
    per = j["per_car_ms"]
    slots = _slots(j)
    stop, failed_i = _stop(j, slots)
    t = min(now, stop) if stop is not None else now
    state = "running"
    if stop is not None and failed_i is not None and now >= stop:
        state = "failed"
    elif stop is not None and failed_i is None:
        state = "cancelled"
    elif cars and t >= slots[-1] + per:
        state = "done"
    index = next((i for i, s in enumerate(slots) if t < s + per), len(cars))
    if state == "failed":
        index = failed_i
    elif state == "cancelled":
        index = min(index, len(cars) - 1)
    elif state == "done":
        index = len(cars)
    within = (t - slots[index]) / per if index < len(cars) and per else 0
    # (a car whose turn has not come yet waits: queued, as a run waits for the server's one worker)
    behind = within < 0
    within = max(0.0, within)
    logs_done = logs_total = bytes_done = bytes_total = days_done = days_total = 0
    cur = (0, 0, 0)  # the logs, bytes and days of the car under way
    cur_done = (0, 0, 0)  # and how much of them is done
    for i, cid in enumerate(cars[: min(index + 1, len(cars))]):
        n, b, d = _sizes(req, cid)
        logs_total += n
        bytes_total += b
        days_total += d  # known from the start: the car's days (an estimate while decoding)
        if i < index or state == "done":
            logs_done += n
            bytes_done += b
            days_done += d
            continue
        cur = (n, b, d)
        f_dec = min(1.0, max(0.0, (within - 0.05) / 0.80))
        f_days = min(1.0, max(0.0, (within - 0.85) / 0.13))
        logs_done += int(n * f_dec)
        bytes_done += int(b * f_dec)  # moves with the logs
        days_done += int(d * f_days)
        cur_done = (int(n * f_dec), int(b * f_dec), int(d * f_days))
    phase = None
    if state == "running" and (behind or (held and index < len(cars) and t <= slots[index])):
        phase = "queued"
    elif state == "running":
        acc = 0.0
        for name, share in SHARES:
            acc += share
            if within < acc:
                phase = name
                break
        phase = phase or "switching"
    # (the next car waiting its own grace, every car after it too: the run waits, as its grace says)
    own = None
    if not held and phase == "queued" and index < len(cars) and len(j.get("parts") or []) == len(cars):
        ph = j["parts"][index].get("hold")
        if ph and ph.get("until_ms") is not None and now < ph["until_ms"]:
            own = ph
    # (a run of some cars alone, `_seg_job`, says its own cars' pause: none when none of them waits one)
    shown = (j["hold_shown"] if "hold_shown" in j else held) or own
    shares = dict(SHARES)
    rate = rate_logs = rate_days = None
    eta = None
    if held or phase == "queued":
        pass
    elif phase == "decoding":
        secs = per * shares["decoding"] / 1000
        rate, rate_logs = cur[1] / secs, cur[0] / secs
        eta = int((logs_total - logs_done) / rate_logs * 1000) if rate_logs else None
    elif phase == "days":
        rate_days = cur[2] / (per * shares["days"] / 1000)
        eta = int((days_total - days_done) / rate_days * 1000) if rate_days else None
    elif state == "running":
        eta = int(slots[-1] + per - t)
    percent = None
    if state == "done" or phase == "switching":
        percent = 100
    elif phase in ("copying", "queued"):
        percent = 0
    elif phase == "decoding":
        percent = 100 * min(logs_done, logs_total) // logs_total if logs_total else None
    elif phase == "days":
        percent = 100 * min(days_done, days_total) // days_total if days_total else None
    errors = []
    # (the made-up log that could not be decoded is Comet's, c1: once its turn is 5 % through)
    if "c1" in cars:
        k = cars.index("c1")
        if state == "done" or k < index or (k == index and not behind and within > 0.05):
            errors.append({"car": "c1", "log": "feedc0ffee42_20261003T0412Z_88.log.xz", "at_ms": slots[k] + per // 2,
                           "message": "The log feedc0ffee42_20261003T0412Z_88.log.xz could not be decoded: its frames "
                                      "end half way (the file was cut short); it is left out as any failed log is"})
    if state == "failed":
        errors.append({"car": cars[index], "log": None, "at_ms": stop, "message": j["error"]})
    finished = None
    if state == "done":
        finished = slots[-1] + per
    elif state != "running":
        finished = t
    sw = j.get("switch") if state == "running" and not held else None
    if sw:
        # (held at its switch: the run's own clock does not move it on)
        phase, percent, rate, rate_logs, rate_days, eta = "switching", 100, None, None, None, None
        logs_done, bytes_done, days_done = logs_total, bytes_total, days_total
        cur_done = cur
        if j.get("switch_error"):
            errors.append({"car": cars[index], "log": None, "at_ms": sw["since_ms"], "message": j["switch_error"]})
    car_progress = None
    if state == "running":
        # the car under way's own part of the run (as the run's logs, days, bytes and percent, of that car alone)
        cp = None
        if phase == "decoding":
            cp = 100 * cur_done[0] // cur[0] if cur[0] else None
        elif phase == "days":
            cp = 100 * cur_done[2] // cur[2] if cur[2] else None
        elif phase == "switching":
            cp = 100
        elif phase in ("copying", "queued"):
            cp = 0
        car_progress = {"logs": {"done": cur_done[0], "total": cur[0], "failed": 0},
                        "days": {"done": cur_done[2], "total": cur[2]},
                        "bytes": {"done": cur_done[1], "total": cur[1], "copied": int(cur[1] * 0.18)},
                        "percent": cp}
    if phase == "queued":
        # (waiting for its turn: its last progress is the end of the car before it, or the run's start)
        last = slots[index - 1] + per if index > 0 else j["started_ms"]
    elif state == "running":
        last = sw["since_ms"] if sw else now - 1500
    else:
        last = finished
    return {
        "car_progress": car_progress,
        "state": state, "id": str(j["id"]), "scope": j["scope"], "cars": list(cars),
        "car": cars[index] if state == "running" or state == "failed" else None,
        "cars_done": min(index, len(cars)), "cars_total": len(cars), "reason": j["reason"], "phase": phase,
        "logs": {"done": logs_done, "total": logs_total, "failed": 0}, "days": {"done": days_done, "total": days_total},
        "bytes": {"done": bytes_done, "total": bytes_total, "copied": int(bytes_total * 0.18 / max(1, len(cars)))},
        "percent": percent, "rate_bytes_per_s": rate, "rate_logs_per_s": rate_logs, "rate_days_per_s": rate_days,
        "eta_ms": eta, "speed": speed(rate_logs) if phase == "decoding" else None,
        "started_ms": j["started_ms"], "finished_ms": finished,
        "last_progress_ms": last,
        "stalled": bool(sw) and not sw.get("retry_at_ms") and now - sw["since_ms"] > 120_000,
        "errors": errors, "error": j["error"] if state == "failed" else None, "by": j["by"],
        "causes": list(j.get("causes") or []),
        "hold": {"kind": shown["kind"], "until_ms": shown["until_ms"]} if shown and state == "running" else None,
        "cancelling": False,
        "switch": ({k: sw[k] for k in ("step", "waiting_for", "bytes_copied", "attempts", "retry_at_ms")}
                   if sw else ({"step": "records", "waiting_for": None, "bytes_copied": 0, "attempts": 0, "retry_at_ms": None}
                               if phase == "switching" else None)),
        "waiting_for": sw["waiting_for"] if sw else None,
        "worker_alive": (sw["alive"] if sw else True) if state == "running" and not shown else None,
        "switch_unfinished": bool(j.get("switch_unfinished")) and state == "failed",
    }


def speed(logs_per_s):
    """The rebuild speed now (docs/ui-api.md): the logs a second over the last half minute and the stage of a
    log's work that took the most of it, with its share; the mock's rebuild spends most of it on the windows."""
    if not logs_per_s:
        return None
    return {"logs_per_s": logs_per_s, "stage": "windows", "stage_share_pct": 72, "over_ms": 30000}


EVERY_CAR = "Only an admin who sees every car can rebuild every car, or put off, pause or cancel the run."


# --- what an admin of some cars is shown: a run of their cars alone (the server's engine::full_view)

def _ends(req, j):
    """Each car's end in run `j` now: (state, at_ms, logs decoded), or None while it is still to do."""
    v = _view(req, j)
    now = _clock(req, j)
    per = j["per_car_ms"]
    slots = _slots(j)
    stop, failed_i = _stop(j, slots)
    out = []
    for i, cid in enumerate(j["cars"]):
        end = slots[i] + per
        n = _sizes(req, cid)[0]
        if end <= now and (stop is None or end <= stop):
            out.append(("done", end, n))
        elif v["state"] in ("failed", "cancelled"):
            share = min(1.0, max(0.0, ((stop - slots[i]) / per - 0.05) / 0.80)) if stop > slots[i] else 0.0
            out.append(("failed" if i == failed_i else "cancelled", stop, int(n * share)))
        else:
            out.append(None)
    return out


def _segments(parts, ends, sees):
    """The parts `sees` lets through, split into runs of theirs alone: one taken in after the one of theirs before it
    ended starts another."""
    segs = []
    for i, p in enumerate(parts):
        if not sees(p["car"]):
            continue
        if segs:
            prev = ends[segs[-1][-1]]
            if not (prev and p["taken_ms"] > prev[1]):
                segs[-1].append(i)
                continue
        segs.append([i])
    return segs


def _causes_of(parts):
    out = []
    for p in parts:
        for c in p["causes"]:
            if c not in out:
                out.append(c)
    return out


def _seg_job(j, seg, ends, slots):
    """The job of the parts `seg` of `j` alone: their cars at their turns, begun when the first was taken in."""
    parts = [_parts(j)[i] for i in seg]
    first = min(parts, key=lambda p: p["taken_ms"])
    stop = None
    for k, i in enumerate(seg):
        if ends[i] and ends[i][0] != "done":
            stop = {"at": ends[i][1], "failed": k if ends[i][0] == "failed" else None}
            break
    v_index = next((i for i, e in enumerate(ends) if e is None), None)
    extra = {}
    h = j.get("hold") if (j.get("hold") or {}).get("kind") in ("paused", "tonight") else j.get("hold_next")
    if h:
        # (a pause or "tonight" is of the cars still to do when it was chosen: theirs read it only when each of
        # their cars still to do waits it, as a run of them alone would; the run's clock is the run's)
        left = [_parts(j)[i] for i in seg if ends[i] is None]
        waits = bool(left) and all(p.get("wait") for p in left)
        extra["hold_shown"] = {"kind": h["kind"], "until_ms": h["until_ms"]} if waits else None
    return dict(j, **extra, cars=[p["car"] for p in parts], parts=parts, slots=[slots[i] for i in seg],
                started_ms=first["taken_ms"], reason=first["reason"], causes=_causes_of(parts), scope="car", by=None,
                failed_at=None, cancelled_ms=None, stop=stop, id=f"{first['car']}-{first['taken_ms']}",
                switch=j.get("switch") if v_index in seg else None,
                switch_unfinished=bool(j.get("switch_unfinished")) and stop is not None and stop["failed"] is not None)


def _seg_entry(parts, seg, ends):
    """A past run of the parts `seg` alone (all ended), as the history has it."""
    mine = [parts[i] for i in seg]
    es = [ends[i] for i in seg]
    bad = next((e for e in es if e[0] != "done"), None)
    started = min(p["taken_ms"] for p in mine)
    finished = bad[1] if bad else max(e[1] for e in es)
    return {"kind": "full", "scope": "car", "cars": [p["car"] for p in mine], "causes": _causes_of(mine),
            "state": bad[0] if bad else "done", "started_ms": started, "finished_ms": finished,
            "logs": sum(e[2] for e in es), "took_ms": finished - started}


def _entries_seen(h, sees):
    """A past rebuild as an admin of some cars reads it: a full one as each run of their cars alone it held; another
    (of one car) when it is of their car; one kept without its cars' parts only when every car of it is theirs."""
    if h["kind"] == "full" and h.get("parts"):
        ends = [tuple(p["end"]) for p in h["parts"]]
        return [_seg_entry(h["parts"], s, ends) for s in reversed(_segments(h["parts"], ends, sees))]
    if h["cars"] and h.get("scope") != "all" and all(sees(c) for c in h["cars"]):
        return [{k: x for k, x in dict(h, took_ms=h["finished_ms"] - h["started_ms"]).items() if k != "parts"}]
    return []


def _unnamed(causes):
    out = []
    for c in causes or []:
        if c.get("code") == "owner":
            c = _owner(None)
        if c not in out:
            out.append(c)
    return out


def _seen_job(req, sees):
    """The run an admin of some cars is shown (a job of their cars alone), with the runs of theirs that ended in the
    one under way; None: none of their cars was ever in one."""
    st = req.store
    j = st.full_rebuild
    jobs = [j] if j else []
    jobs += sorted((x for c, x in getattr(st, "full_last", {}).items() if sees(c) and x is not j),
                   key=lambda x: -x["id"])
    for x in jobs:
        parts = _parts(x)
        ends = _ends(req, x)
        segs = _segments(parts, ends, sees)
        if not segs:
            continue
        running = x is j and _view(req, x)["state"] == "running"
        ended = [_seg_entry(parts, s, ends) for s in segs if all(ends[i] for i in s)] if running else []
        return _seg_job(x, segs[-1], ends, _slots(x)), list(reversed(ended))
    return None, []


def seen_status(req, car=None):
    """The status as an admin of some cars reads it: a run of their cars alone (docs/ui-api.md)."""
    st = req.store
    sees = lambda c: st.sees(req.account, c)  # noqa: E731
    _audit(req)
    j, ended = _seen_job(req, sees)
    v = _view(req, j) if j else _idle()
    hist = list(ended)
    for h in getattr(st, "full_history", []):
        hist += _entries_seen(h, sees)
    hist.sort(key=lambda h: -h["finished_ms"])
    v["history"] = hist[:HISTORY_SHOWN]
    for h in v["history"]:
        h["causes"] = _unnamed(h.get("causes"))
    v["causes"] = _unnamed(v["causes"])
    v.update(by=None, error=None, speed=None)
    v["version"] = {"server": SERVER_VERSION, "stale_cars": sorted(c for c in st.full_stale if sees(c)), "auto": _auto(st)}
    if car is not None:
        v["this_car"] = bool(j) and car in j["cars"]
        v["car_stale"] = car in st.full_stale
    return v


def _idle():
    return {"state": "idle", "id": None, "scope": None, "cars": [], "car": None, "cars_done": 0, "cars_total": 0,
            "reason": None, "phase": None, "logs": {"done": 0, "total": 0, "failed": 0}, "days": {"done": 0, "total": 0},
            "bytes": {"done": 0, "total": 0, "copied": 0}, "percent": None, "rate_bytes_per_s": None,
            "rate_logs_per_s": None, "rate_days_per_s": None, "eta_ms": None, "speed": None,
            "started_ms": None, "finished_ms": None, "last_progress_ms": None, "stalled": False, "errors": [],
            "error": None, "by": None, "causes": [], "hold": None, "cancelling": False, "switch": None,
            "waiting_for": None, "worker_alive": None, "switch_unfinished": False, "car_progress": None}


def status(req, car=None):
    if not every_car(req):
        return seen_status(req, car)
    return _status(req, car)


def _status(req, car=None):
    st = req.store
    j = st.full_rebuild
    _audit(req)
    v = _view(req, j) if j else _idle()
    if j and v["state"] == "done":
        st.full_stale -= set(j["cars"])
    v["version"] = {"server": SERVER_VERSION, "stale_cars": sorted(st.full_stale), "auto": _auto(st)}
    v["history"] = [{k: x for k, x in dict(r, took_ms=r["finished_ms"] - r["started_ms"]).items() if k != "parts"}
                    for r in getattr(st, "full_history", [])[:HISTORY_SHOWN]]
    if car is not None:
        v["this_car"] = bool(j) and car in j["cars"]
        v["car_stale"] = car in st.full_stale
    return v


def _auto(st):
    return bool((st.server_settings.get("full_rebuild") or {}).get("auto", True))


def _name(req, cid):
    return req.store.car_meta(cid)["name"]


def _many(j):
    return j["scope"] == "all" or len(set(j["cars"])) > 1


def _audit(req):
    """The ends the audit log does not have yet: each car's on the car as it ends, a run's of more than one car on no
    car once it ends (and the run into the history, each car with how it ended)."""
    j = req.store.full_rebuild
    if not j:
        return
    parts = _parts(j)
    ends = _ends(req, j)
    for p, e in zip(parts, ends):
        if e is None or p.get("audited"):
            continue
        p["audited"] = True
        name = _name(req, p["car"])
        if e[0] == "done":
            words = f"Full rebuild of {name} done in {-(-(e[1] - p['taken_ms']) // MIN)} min: {e[2]:,} logs decoded again"
        elif e[0] == "failed":
            words = f"Full rebuild of {name} failed (the old history was kept): {j['error']}"
        else:
            words = f"Full rebuild of {name} cancelled (the car kept its history)"
        req.store.record(None, "car-full-rebuild", f"car:{p['car']}", words + ".")
    v = _view(req, j)
    if v["state"] == "running" or j.get("audited"):
        return
    j["audited"] = True
    if _many(j):
        who = "every car" if j["scope"] == "all" else ", ".join(_name(req, c) for c in j["cars"])
        if v["state"] == "done":
            words = f"Full rebuild of {who} done: {v['logs']['total']:,} logs decoded again"
        elif v["state"] == "failed" and v.get("switch_unfinished"):
            words = f"Full rebuild of {who} failed during a car's switch (start it again to make the car whole): {v['error']}"
        elif v["state"] == "failed":
            words = f"Full rebuild of {who} failed (the old history was kept): {v['error']}"
        else:
            words = f"Full rebuild of {who} cancelled (the cars not switched yet kept their history)"
        req.store.record(None, "car-full-rebuild", None, words + ".")
    hist = getattr(req.store, "full_history", None)
    if hist is not None:
        hist.insert(0, {"kind": "full", "scope": j["scope"], "cars": list(j["cars"]), "causes": list(j.get("causes") or []),
                        "state": v["state"], "started_ms": j["started_ms"], "finished_ms": v["finished_ms"] or req.now,
                        "logs": v["logs"]["done"],
                        "parts": [dict(p, end=list(e)) for p, e in zip(parts, ends)]})
        del hist[10 * max(1, len(req.store.ds.featured)):]


def _seen_running(req):
    """Whether the asking admin is shown a run under way (theirs, for an admin of some cars)."""
    j = req.store.full_rebuild
    if not j:
        return False
    return status(req)["state"] == "running"


def _start(req, cars, scope):
    st = req.store
    body = req.json(required=False)
    bad = {k: "Unknown field." for k in body if k not in ("confirm_password", "code")}
    if bad:
        raise bad_input(bad)
    j = st.full_rebuild
    reconfirm(req, body)
    # (one of theirs under way takes the ask in: `joined`, as the server says it to whoever asked)
    joined = _seen_running(req)
    cause = _owner(req.account["name"])
    if j and _view(req, j)["state"] == "running":
        # one under way takes the ask in: each car not still to do added (one done already is done again), the
        # admin's cause noted on each car, started now if it waited
        index = _view(req, j)["cars_done"]
        parts = _parts(j)
        for c in cars:
            pending = [p for p in parts[index:] if p["car"] == c]
            if pending:
                if cause not in pending[0]["causes"]:
                    pending[0]["causes"].append(cause)
            else:
                if j.get("slots"):
                    # (its turn after the last car's, the turns set apart kept as they were)
                    j["slots"].append(max(_clock(req, j), j["slots"][-1] + j["per_car_ms"]))
                j["cars"].append(c)
                parts.append({"car": c, "taken_ms": req.now, "reason": "owner", "causes": [cause], "audited": False})
        if scope == "all":
            j["scope"] = "all"
        if cause not in j["causes"]:
            j["causes"].append(cause)
        begun = _view(req, j)["cars_done"]  # (a grace whose time came is settled first)
        h = j.get("hold")
        if (h and h["kind"] in ("paused", "tonight")) or j.get("hold_next"):
            # (a pause or "tonight" is each car's still to do when it was chosen: an admin's ask ends that of the cars
            # asked for alone, and a car added waits none of it, as a run of it alone would not)
            for p in parts[index:]:
                if p["car"] in cars:
                    p.pop("wait", None)
            _hold_apart(req.now, j)
        elif h and h["kind"] == "grace" and scope == "car" and not begun:
            # (a new version's grace is each car's own: their car goes now, the others keep theirs)
            _grace_apart(req.now, j, cars)
        else:
            _release(req.now, j)
    else:
        if j:
            # (each car's last run: what an admin of some cars reads when the next holds none of their cars)
            if not hasattr(st, "full_last"):
                st.full_last = {}
            for c in j["cars"]:
                st.full_last[c] = j
        st.full_rebuild = _job(cars, scope, "owner", req.account["name"], req.now)
        st.full_rebuild["id"] = (j["id"] + 1) if j else 1
    if scope == "car":
        st.record(req.account, "car-full-rebuild", f"car:{cars[0]}",
                  f"Asked for a full rebuild of {_name(req, cars[0])}: everything worked out made again from the "
                  "stored data.")
    elif joined:
        st.record(req.account, "car-full-rebuild", None,
                  "Asked for a full rebuild of every car while one ran: it does them in the same run.")
    else:
        st.record(req.account, "car-full-rebuild", None,
                  "Started a full rebuild of every car: everything worked out made again from the stored data.")
    out = status(req, cars[0] if scope == "car" else None)
    out["joined"] = joined
    return Response(202, json_bytes(out))


def car_get(req):
    return status(req, req.car)


def car_post(req):
    return _start(req, [req.car], "car")


def system_get(req):
    return status(req)


def system_post(req):
    if not every_car(req):
        raise not_allowed(EVERY_CAR)
    return _start(req, _cars(req), "all")


def _tonight(now):
    """The next 02:00 UTC after now (the made-up server's time zone)."""
    at = now - now % DAY + 2 * 3_600_000
    return at if at > now else at + DAY


def system_patch(req):
    """PATCH { when: now | tonight | pause }: when the one under way goes on."""
    if not every_car(req):
        raise not_allowed(EVERY_CAR)
    st = req.store
    body = req.json(required=False)
    bad = {k: "Unknown field." for k in body if k != "when"}
    if bad:
        raise bad_input(bad)
    when = body.get("when")
    if when not in ("now", "tonight", "pause"):
        raise invalid({"when": "One of now, tonight, pause."})
    j = st.full_rebuild
    if not j or _view(req, j)["state"] != "running":
        raise ApiError(409, "full_rebuild_not_running", "No full rebuild is under way.")
    since = (j.get("hold") or {}).get("since_ms", req.now)
    if when == "now":
        _release(req.now, j)
        sw = j.get("switch")
        if sw and not sw["alive"]:
            # a worker gone: started again, its switch tried now
            sw.update(alive=True, retry_at_ms=None, since_ms=req.now)
        words = "Started the full rebuild of {} now."
    else:
        if when == "tonight":
            j["hold"] = {"kind": "tonight", "until_ms": _tonight(req.now), "since_ms": since}
            words = "Put the full rebuild of {} off until tonight."
        else:
            j["hold"] = {"kind": "paused", "until_ms": None, "since_ms": since}
            words = "Paused the full rebuild of {} (its progress is kept)."
        # (each car still to do waits it, as a run of it alone would: a car taken in later waits none of it)
        j.pop("hold_next", None)
        for p, e in zip(_parts(j), _ends(req, j)):
            if e is None:
                p["wait"] = True
    # each car still to do on that car (a run of it alone says so to its admins), the run's own on no car
    still = []
    for c, e in zip(j["cars"], _ends(req, j)):
        if e is None and c not in still:
            still.append(c)
    for c in still:
        st.record(req.account, "car-full-rebuild", f"car:{c}", words.format(_name(req, c)))
    if _many(j):
        who = "every car" if j["scope"] == "all" else ", ".join(_name(req, c) for c in j["cars"])
        st.record(req.account, "car-full-rebuild", None, words.format(who))
    return status(req)


def system_delete(req):
    if not every_car(req):
        raise not_allowed(EVERY_CAR)
    st = req.store
    body = req.json(required=False)
    if body:
        raise bad_input({k: "Unknown field." for k in body})
    j = st.full_rebuild
    if not j or _view(req, j)["state"] != "running":
        raise ApiError(409, "full_rebuild_not_running", "No full rebuild is under way.")
    held = j.get("hold")
    # (a held run stops where it was held)
    j["cancelled_ms"] = held["since_ms"] if held else req.now
    j["hold"] = None
    _unwait(j)
    return status(req)

def notices(req):
    """The admins' notices: one under way, one that failed, one offered."""
    if not req.is_admin:
        return []
    st = req.store
    v = _status(req)
    link = "/settings/server#full-rebuild"
    causes = v.get("causes") or []
    why = ""
    if causes:
        first = causes[0]["text"]
        why = f" ({first[0].lower()}{first[1:]}" + (f", and {len(causes) - 1} more)" if len(causes) > 1 else ")")
    what = "every car" if v["scope"] == "all" else (_name(req, v["cars"][0]) if v["cars"] else "")
    if v["state"] == "running" and v.get("hold"):
        h = v["hold"]
        if h["kind"] == "paused":
            when = "It is paused until you start it"
        elif h["kind"] == "tonight":
            when = "It waits for tonight"
        else:
            when = f"It starts in about {max(1, -(-(h['until_ms'] - req.now) // MIN))} min"
        return [{"code": "full_rebuild_planned", "level": "info", "since_ms": v["started_ms"], "fix_link": link,
                 "detail": {"causes": causes},
                 "message": f"A full rebuild of {what} is planned{why}. {when}: start it now, tonight, or pause it."}]
    if v["state"] == "running":
        return [{"code": "full_rebuild_running", "level": "info", "since_ms": v["started_ms"], "fix_link": link,
                 "detail": {"causes": causes},
                 "message": f"A full rebuild of {what} is under way{why}. Pages show the old history until it is done."}]
    if v["state"] == "failed":
        return [{"code": "full_rebuild_failed", "level": "warning", "since_ms": v["finished_ms"], "fix_link": link,
                 "message": (f"The full rebuild failed while a car was switched: start it again to make that car whole. {v['error']}"
                             if v.get("switch_unfinished") else f"The full rebuild failed; the old history was kept. {v['error']}")}]
    if st.full_stale and not _auto(st):
        names = ", ".join(_name(req, c) for c in sorted(st.full_stale))
        return [{"code": "full_rebuild_offered", "level": "warning", "since_ms": req.now - DAY, "fix_link": link,
                 "detail": {"cars": sorted(st.full_stale), "causes": [POSITIONS]},
                 "message": f"This server decodes the stored logs differently from the one that made the history of "
                            f"{names} (server updated: positions are worked out differently): a full rebuild makes it "
                            "again."}]
    return []


def register(router):
    router.add("/api/v1/cars/{car}/full-rebuild", GET=car_get, POST=car_post, admin=("GET", "POST"))
    router.add("/api/v1/system/full-rebuild", GET=system_get, POST=system_post, PATCH=system_patch,
               DELETE=system_delete, admin=("GET", "POST", "PATCH", "DELETE"))
