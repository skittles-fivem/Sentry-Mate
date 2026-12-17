"""The SMO app's own log (docs/ui-api.md, `/cars/{car}/app-logs`): newest first with the app's starts and silences, the
filters, the summary, the file, deleting it (audited, and told to the open pages); admins who see the car only."""

from __future__ import annotations

import json

from mockapi.resources import app_logs

from .helpers import NOW, Running, ServerCase

BASE = "/api/v1/cars/c1/app-logs"
HOUR = 3_600_000


NONE = {"items": [], "next": None, "newer": {"run_start": False, "gap_ms": None}}


class AppLogs(ServerCase):
    def test_newest_first_with_starts_and_silences(self):
        rows = self.walk(BASE, limit=20)
        s = self.c.get(BASE + "/summary")
        self.assertEqual(len(rows), s["lines"])
        self.assertEqual(len({(r["run"], r["seq"]) for r in rows}), len(rows))
        self.assertEqual([r["t"] for r in rows], sorted((r["t"] for r in rows), reverse=True))
        starts = [r for r in rows if r["run_start"]]
        self.assertEqual([r["run"] for r in starts], [x["run"] for x in s["runs"]])
        self.assertTrue(all(r["seq"] == 1 and r["msg"] == "SMO started" for r in starts))
        gaps = [r for r in rows if r["gap_ms"] is not None]
        self.assertEqual([r["gap_ms"] for r in gaps], [13 * HOUR + 4 * 60_000])
        for r in rows:
            self.assertEqual(set(r) - {"build", "data"},
                             {"run", "seq", "t", "received", "level", "tag", "msg", "run_start", "gap_ms"})

    def test_a_filter_never_hides_a_freeze_or_a_start(self):
        rows = self.walk(BASE + "?level=error")
        self.assertEqual([r["tag"] for r in rows], ["upload", "crash"])
        self.assertTrue(rows[0]["run_start"])
        self.assertEqual(rows[1]["gap_ms"], 13 * HOUR + 4 * 60_000)
        self.assertEqual(self.c.get(BASE + "?q=queue:%202")["newer"], {"run_start": True, "gap_ms": None},
                         "the start after the newest line shown")

    def test_filters(self):
        self.assertEqual({r["level"] for r in self.walk(BASE + "?level=warn,error")}, {"warn", "error"})
        self.assertEqual({r["tag"] for r in self.walk(BASE + "?tag=crash,stall")}, {"crash", "stall"})
        run = app_logs.RUNS[2]
        self.assertEqual({r["run"] for r in self.walk(f"{BASE}?run={run}")}, {run})
        self.assertEqual(len(self.walk(BASE + "?q=ENODEV")), 1)
        self.assertEqual(len(self.walk(BASE + "?q=after%20a%20crash")), 1, "the data is searched too")
        self.assertEqual(self.c.get(BASE + "?q=nothing-says-this")["items"], [])
        for bad in ("level=loud", "run=xyz", "q=" + "a" * 201, "limit=501", "after=nope"):
            self.c.error("GET", f"{BASE}?{bad}", 400, "bad_input")
        nxt = self.c.get(BASE + "?limit=5")["next"]
        self.c.error("GET", f"{BASE}?limit=5&level=info&after={nxt}", 400, "bad_input")

    def test_summary(self):
        s = self.c.get(BASE + "/summary")
        self.assertEqual((s["build"], s["errors_24h"], s["keep_days"], s["max_bytes"]), (415, 2, 30, 52_428_800))
        self.assertEqual([x["run"] for x in s["runs"]], list(reversed(app_logs.RUNS)))
        self.assertEqual(sum(x["lines"] for x in s["runs"]), s["lines"])
        self.assertIn("zorblax", s["tags"])
        self.assertLessEqual(s["last_received_ms"], NOW)
        none = self.c.get("/api/v1/cars/c2/app-logs/summary")
        self.assertEqual((none["lines"], none["last_received_ms"], none["build"], none["runs"], none["tags"]),
                         (0, None, None, [], []))
        self.assertEqual(self.c.get("/api/v1/cars/c2/app-logs"), NONE)

    def test_csv_and_file_hold_every_line(self):
        lines = self.c.get(BASE + "/summary")["lines"]
        st, hd, raw = self.c.request("GET", BASE + "?format=csv&level=error")
        self.assertEqual((st, hd["content-type"]), (200, "text/csv; charset=utf-8"))
        self.assertIn("ENODEV", raw.decode())
        st, hd, raw = self.c.request("GET", BASE + "/file")
        self.assertEqual((st, hd["content-type"]), (200, "application/x-ndjson"))
        self.assertEqual(hd["content-disposition"], 'attachment; filename="smo-app-log-c1-2026-11-16.ndjson"')
        rows = [json.loads(x) for x in raw.decode().split("\n") if x]
        self.assertEqual(len(rows), lines)
        self.assertEqual([r["t"] for r in rows], sorted(r["t"] for r in rows))
        self.assertFalse(any("run_start" in r or "gap_ms" in r for r in rows), "the stored fields only")
        _, _, raw = self.c.request("GET", BASE + "/file?tag=crash")
        self.assertEqual(raw.decode().count("\n"), 1, "a stack trace stays one line of the file")
        self.assertEqual(self.c.get("/api/v1/audit?limit=1")["items"][0]["action"], "app-log-downloaded")

    def test_admins_who_see_the_car_only(self):
        w = Running(role="watch")
        self.addCleanup(w.close)
        mine = self.limited_admin(cars=("c2",))
        for m, path in (("GET", ""), ("GET", "/summary"), ("GET", "/file"), ("DELETE", "")):
            w.client().error(m, BASE + path, 403, "not_allowed")
            mine.error(m, BASE + path, 404, "no_such_car")
            self.c.error(m, "/api/v1/cars/c99/app-logs" + path, 404, "no_such_car")


class DeleteAppLogs(ServerCase):
    def test_deleted_audited_and_told(self):
        told = []
        publish = self.server.app.events.publish
        self.server.app.events.publish = lambda event, data, **kw: (told.append((event, data, kw)), publish(event, data, **kw))
        n = self.c.get(BASE + "/summary")["lines"]
        self.assertEqual(self.c.json("DELETE", BASE), {"deleted": n})
        self.assertIn(("app_log", {"car": "c1"}, {"car": "c1", "admins_only": True}), told)
        self.assertEqual(self.c.get(BASE), NONE)
        self.assertEqual(self.c.get(BASE + "/summary")["lines"], 0)
        row = self.c.get("/api/v1/audit?limit=1")["items"][0]
        self.assertEqual((row["action"], row["target"], row["car"]), ("app-log-deleted", "car:c1", "c1"))
        # nothing there: nothing done, nothing audited
        self.assertEqual(self.c.json("DELETE", BASE), {"deleted": 0})
        rows = self.c.get("/api/v1/audit?limit=2")["items"]
        self.assertNotEqual(rows[1]["action"], "app-log-deleted")

    def test_the_dev_servers_line_comes_in(self):
        self.c.json("POST", "/__dev/app-log", {"car": "c3", "msg": "One more", "level": "warn"})
        rows = self.c.get("/api/v1/cars/c3/app-logs")["items"]
        self.assertEqual([(r["msg"], r["level"], r["seq"], r["run_start"]) for r in rows], [("One more", "warn", 1, True)])
        self.c.error("POST", "/__dev/app-log", 400, "bad_input", body={"car": "c3"})
