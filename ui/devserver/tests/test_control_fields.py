"""What the Controls and Schedules pages read (ui/shared/tests/control-fields.json) is in the mock's answers and events
too, as in the server's own (crates/web/tests/carlink_e2e.rs): a page that works on the mock works on the server."""

from __future__ import annotations

import itertools
import json
import threading
import time
from pathlib import Path

from .helpers import ServerCase
from .test_live import read_events

FIELDS = json.loads((Path(__file__).parents[2] / "shared" / "tests" / "control-fields.json").read_text(encoding="utf-8"))
B = "/api/v1/cars/c1"
KEYS = itertools.count(1)


def look(v, path):
    """(whether the field is there, whether what should hold it is there without it)."""
    if not path:
        return True, False
    if not isinstance(v, dict):
        return False, False
    step, rest = path[0], path[1:]
    maybe, step = step.endswith("?"), step.rstrip("?")
    many, name = step.endswith("[]"), step.removesuffix("[]")
    if name == "*":
        found = list(v.values())
    elif name not in v:
        return False, not maybe
    else:
        found = v[name] or [] if many else [v[name]]
    got = [look(x, rest) for x in found]
    return any(s for s, _ in got), any(no for _, no in got)


class Fields(ServerCase):
    server_args = {"control": "ok", "schedules": "ready", "freeze_clock": False}

    def add(self, kind, v):
        self.all.setdefault(kind, []).append(v)
        return v

    def scenario(self, name):
        self.c.json("POST", "/__dev/control", {"scenario": name})

    def pages(self):
        self.add("control", self.c.get(B + "/control"))
        for row in self.add("commands", self.c.get(B + "/commands"))["items"]:
            self.add("command", row)
        for q in ("", "?limit=1"):
            self.add("pi_log", self.c.get(B + "/control/pi-log" + q))
        self.add("schedules", self.c.get(B + "/schedules"))
        self.add("own", self.c.get("/api/v1/account/car-control"))
        self.add("notices", self.c.get("/api/v1/notices"))

    def post(self, verb, args=None, path="/commands", **more):
        body = {"verb": verb, "args": args or {}, **more}
        return self.add("sent", self.c.json("POST", B + path, body, expect=202,
                                            headers={"Idempotency-Key": f"fields-{next(KEYS):012d}"}))["id"]

    def refused(self, status, code, verb, args=None, path="/commands"):
        e, _ = self.c.error("POST", B + path, status, code, body={"verb": verb, "args": args or {}},
                            headers={"Idempotency-Key": f"fields-{next(KEYS):012d}"})
        self.add("error " + code, e)

    def until(self, cid, so):
        for _ in range(200):
            d = self.c.get(f"{B}/commands/{cid}")
            if so(d):
                return
            time.sleep(0.05)
        self.fail(f"not so: {d}")

    def test_every_field_the_pages_read(self):
        self.all, got = {}, []
        self.scenario("ok")
        def late(events):
            return any(e["event"] == "command" and e["data"]["late"] for e in events)
        reader = threading.Thread(target=lambda: got.extend(read_events(self.server.port, self.c.cookie or "", late, seconds=30)),
                                  daemon=True)
        reader.start()
        time.sleep(0.5)
        for scene in ("trouble", "ready"):
            self.c.json("POST", "/__dev/schedules", {"scene": scene, "step_ms": 20})
            self.pages()
        heat = self.post("warmup-test-start", path="/schedules/commands")
        self.until(heat, lambda d: d["status"] == "done")
        self.c.json("POST", "/__dev/schedules", {"next": {"read_back": False}})
        ver = self.c.get(B + "/schedules")["ver"]
        item = next(i for i in self.c.get(B + "/schedules")["items"] if i["type"] == "charge")
        args = {k: v for k, v in item.items() if k not in ("id", "ver", "origin", "at_ms")}
        edit = self.post("sched-edit", {**args, "item": item["id"], "base_version": ver, "start": 45}, "/schedules/commands")
        self.until(edit, lambda d: d["status"] == "done")
        self.refused(400, "bad_args", "sched-edit", {**args, "item": item["id"], "base_version": ver, "start": 5000},
                     "/schedules/commands")
        self.c.json("POST", "/__dev/schedules", {"edit": {"id": item["id"], "fields": {"start": 50}}})
        self.refused(409, "changed_on_pi", "sched-edit", {**args, "item": item["id"], "base_version": ver},
                     "/schedules/commands")
        self.pages()
        self.scenario("takeover")
        self.pages()
        self.refused(400, "bad_args", "set-charge-limit", {"pct": 20})
        for name, code, status in (("off", "not_allowed", 403), ("driving", "not_in_park", 409), ("skew", "clock_skew", 409),
                                   ("steps", "step_needed", 403)):
            self.scenario(name)
            self.refused(status, code, "unlock")
        self.scenario("late")
        late = self.post("climate-on")
        for verb in ("charge-start", "charge-stop", "charge-start", "charge-stop", "charge-start"):
            self.post(verb)
        self.refused(409, "busy", "climate-off")
        self.until(late, lambda d: d["late"])
        self.pages()
        reader.join(31)
        for e in got:
            if e["event"] in ("command", "carlink", "sched"):
                self.add("event " + e["event"], e["data"])

        wrong = []
        for kind, paths in FIELDS.items():
            if kind == "about" or kind in ("error t2_locked", "error rate_limited"):
                continue
            for p in paths:
                found = [look(v, p.split(".")) for v in self.all.get(kind, [])]
                if any(no for _, no in found):
                    wrong.append(f"{kind}: {p} is missing in an answer")
                elif not any(seen for seen, _ in found):
                    wrong.append(f"{kind}: {p} is in no answer")
        self.assertFalse(wrong, "\n".join(wrong))
