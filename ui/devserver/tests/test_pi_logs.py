"""The Sentry USB's own logs (docs/ui-api.md, `/cars/{car}/pi-logs`): the overview, a log's lines newest first with what
lies between them, the filters, a small file's versions, the downloads, asking for the logs, deleting them (audited, and
told to the open pages); admins who see the car only."""

from __future__ import annotations

import io
import zipfile

from mockapi.resources import pi_logs

from .helpers import NOW, Running, ServerCase

BASE = "/api/v1/cars/c1/pi-logs"
HOUR = 3_600_000
LINES = BASE + "/lines?name="


class PiLogs(ServerCase):
    def test_overview(self):
        o = self.c.get(BASE)
        self.assertEqual((o["paired"], o["online"], o["can_ask"], o["synced"], o["more"]), (False, False, False, True, False))
        self.assertEqual((o["keep_days"], o["max_bytes"]), (90, 524_288_000))
        self.assertEqual(o["bytes"], sum(f["bytes"] for f in o["files"]))
        came = [f["last_received_ms"] for f in o["files"]]
        self.assertEqual(came, sorted(came, reverse=True))
        self.assertEqual(o["last_received_ms"], came[0])
        self.assertLessEqual(came[0], NOW)
        by = {f["name"]: f for f in o["files"]}
        self.assertEqual({n for n, f in by.items() if f["kind"] == "state"}, {"wifi-health-latest.txt", "diagnostics.txt"})
        self.assertEqual({n for n, f in by.items() if f["parts_lost"]}, {"archiveloop.log", "sentryusb-ble.log"})
        self.assertEqual(by["wifi-health-latest.txt"]["versions"], 3)
        none = self.c.get("/api/v1/cars/c2/pi-logs")
        self.assertEqual((none["files"], none["bytes"], none["last_received_ms"], none["last_pi_ms"], none["synced"],
                          none["more"]), ([], 0, None, None, None, None))

    def test_newest_first_with_what_lies_between(self):
        rows = self.walk(LINES + "journal.log", limit=20)
        self.assertEqual(len({r["id"] for r in rows}), len(rows))
        for r in rows:
            self.assertEqual(set(r), {"id", "at_ms", "at_from", "received_ms", "text", "boot", "marks"})
        between = [i for i, r in enumerate(rows) if "boot" in r["marks"]]
        self.assertEqual(len(between), 1)
        i = between[0]
        self.assertEqual(rows[i]["marks"], ["boot", "new_file", "clock"])
        self.assertEqual((rows[i]["boot"], rows[i + 1]["boot"]), (pi_logs.BOOTS[1], pi_logs.BOOTS[0]))
        self.assertEqual(sum("clock" in r["marks"] for r in rows), 4)

        rows = self.walk(LINES + "archiveloop.log")
        self.assertEqual([r["text"].split(" ", 1)[1] for r in rows if "lost" in r["marks"]], ["Archiving again, 12 clips left"])
        self.assertEqual([r["at_from"] for r in rows].count("before"), 2, "a line without a time has the one before it")
        self.assertTrue(any("<img src=x" in r["text"] for r in rows))
        self.assertEqual([r["marks"] for r in self.walk(LINES + "sentryusb-ble.log") if r["marks"]], [["new_file", "lost"]],
                         "a generation that never came")
        self.assertEqual({r["at_from"] for r in self.walk(LINES + "kernel.log")}, {"received"})

    def test_a_filter_never_hides_what_lies_between(self):
        rows = self.walk(LINES + "archiveloop.log&q=STARTED%20the")
        self.assertEqual([r["marks"] for r in rows], [["boot", "lost"], []])

    def test_filters(self):
        rows = self.walk(LINES + f"journal.log&from_ms={NOW - 2 * HOUR}")
        self.assertTrue(rows)
        self.assertTrue(all(r["at_ms"] >= NOW - 2 * HOUR for r in rows))
        end = rows[0]["at_ms"]
        self.assertLess(self.walk(LINES + f"journal.log&to_ms={end}")[0]["at_ms"], end, "the end is not in it")
        self.assertEqual(self.c.get(LINES + "journal.log&q=nothing-says-this"), {"items": [], "next": None})
        for bad in ("&q=" + "a" * 201, "&limit=501", "&after=nope", "&from_ms=5&to_ms=5"):
            self.c.error("GET", f"{LINES}journal.log{bad}", 400, "bad_input")
        nxt = self.c.get(LINES + "journal.log&limit=5")["next"]
        self.c.error("GET", f"{LINES}journal.log&limit=5&q=a&after={nxt}", 400, "bad_input")
        for bad in ("", "a" * 101):
            self.c.error("GET", LINES + bad, 400, "bad_input")
        for name in ("never-heard-of.log", "Upper.log", "a..b"):
            self.c.error("GET", LINES + name, 404, "no_such_log")
        self.assertEqual(self.c.get(LINES + "diagnostics.txt"), {"items": [], "next": None}, "a small file has no lines")

    def test_a_small_file_and_its_versions(self):
        s = self.c.get(BASE + "/state?name=wifi-health-latest.txt")
        self.assertEqual([v["version"] for v in s["versions"]], [f"{pi_logs.KID}-{n}" for n in (3, 2, 1)])
        self.assertEqual(s["version"], s["versions"][0]["version"])
        self.assertIn("-58 dBm", s["text"])
        old = self.c.get(BASE + "/state?name=wifi-health-latest.txt&version=" + s["versions"][2]["version"])
        self.assertIn("-71 dBm", old["text"])
        self.assertEqual(old["versions"], s["versions"])
        self.c.error("GET", BASE + "/state?name=wifi-health-latest.txt&version=9", 404, "no_such_log")
        self.c.error("GET", BASE + "/state?name=wifi-health-latest.txt&version=" + "9" * 101, 400, "bad_input")
        self.c.error("GET", BASE + "/state?name=journal.log", 404, "no_such_log")

    def test_downloads(self):
        st, hd, raw = self.c.request("GET", BASE + "/file?name=journal.log")
        self.assertEqual((st, hd["content-type"]), (200, "text/plain; charset=utf-8"))
        self.assertRegex(hd["content-disposition"], r'^attachment; filename="sentry-usb-c1-\d{4}-\d\d-\d\d-journal\.log"$')
        rows = self.walk(LINES + "journal.log")
        self.assertEqual(raw.decode().splitlines(), [r["text"] for r in reversed(rows)], "every generation, oldest first")
        st, hd, raw = self.c.request("GET", BASE + "/zip")
        self.assertEqual((st, hd["content-type"]), (200, "application/zip"))
        with zipfile.ZipFile(io.BytesIO(raw)) as z:
            self.assertEqual(set(z.namelist()), {f["name"] for f in self.c.get(BASE)["files"]})
            self.assertIn(b"-58 dBm", z.read("wifi-health-latest.txt"))
        self.assertEqual(self.c.get("/api/v1/audit?limit=1")["items"][0]["action"], "pi-log-downloaded")
        self.c.error("GET", BASE + "/file?name=never-heard-of.log", 404, "no_such_log")

    def test_admins_who_see_the_car_only(self):
        w = Running(role="watch")
        self.addCleanup(w.close)
        mine = self.limited_admin(cars=("c2",))
        for m, path in (("GET", ""), ("GET", "/lines?name=journal.log"), ("GET", "/state?name=diagnostics.txt"),
                        ("GET", "/file?name=journal.log"), ("GET", "/zip"), ("POST", "/ask"), ("DELETE", "")):
            w.client().error(m, BASE + path, 403, "not_allowed")
            mine.error(m, BASE + path, 404, "no_such_car")


class AskPiLogs(ServerCase):
    server_args = {"control": "ok"}

    def test_asked_audited_and_a_new_report(self):
        o = self.c.get(BASE)
        self.assertEqual((o["paired"], o["online"], o["can_ask"]), (True, True, True))
        self.c.error("POST", BASE + "/ask", 400, "bad_input", body={"now": True})
        self.assertEqual(self.c.json("POST", BASE + "/ask", {}), {"asked": True})
        self.assertEqual(self.c.get("/api/v1/audit?limit=1")["items"][0]["action"], "pi-log-asked")
        self.assertEqual(self.c.get(BASE + "/state?name=diagnostics.txt")["version"], f"{pi_logs.KID}-2")
        self.c.error("POST", "/api/v1/cars/c2/pi-logs/ask", 409, "not_paired", body={})
        for scenario, code in (("offline", "pi_offline"), ("older-usb", "not_supported"), ("unpaired", "not_paired")):
            self.c.json("POST", "/__dev/control", {"scenario": scenario})
            self.assertFalse(self.c.get(BASE)["can_ask"], scenario)
            self.c.error("POST", BASE + "/ask", 409, code, body={})


class DeletePiLogs(ServerCase):
    def test_deleted_audited_and_told(self):
        told = []
        publish = self.server.app.events.publish
        self.server.app.events.publish = lambda event, data, **kw: (told.append((event, data, kw)), publish(event, data, **kw))
        n = self.c.get(BASE)["bytes"]
        self.assertEqual(self.c.json("DELETE", BASE), {"deleted_bytes": n})
        self.assertIn(("pi_log", {"car": "c1"}, {"car": "c1", "admins_only": True}), told)
        self.assertEqual(self.c.get(BASE)["files"], [])
        self.c.error("GET", LINES + "journal.log", 404, "no_such_log")
        self.c.error("GET", BASE + "/zip", 404, "no_such_log")
        row = self.c.get("/api/v1/audit?limit=1")["items"][0]
        self.assertEqual((row["action"], row["target"], row["car"]), ("pi-log-deleted", "car:c1", "c1"))
        # nothing there: nothing done, nothing audited
        self.assertEqual(self.c.json("DELETE", BASE), {"deleted_bytes": 0})
        self.assertNotEqual(self.c.get("/api/v1/audit?limit=2")["items"][1]["action"], "pi-log-deleted")

    def test_the_dev_servers_line_comes_in(self):
        self.c.json("POST", "/__dev/pi-log", {"car": "c3", "text": "One more", "more": True})
        o = self.c.get("/api/v1/cars/c3/pi-logs")
        self.assertEqual(([f["name"] for f in o["files"]], o["more"]), (["archiveloop.log"], True))
        rows = self.c.get("/api/v1/cars/c3/pi-logs/lines?name=archiveloop.log")["items"]
        self.assertEqual([(r["text"], r["marks"]) for r in rows], [("One more", [])])
        self.c.json("POST", "/__dev/pi-log", {"car": "c3", "name": "disk_health.json", "kind": "state", "text": "{}"})
        self.assertEqual(self.c.get("/api/v1/cars/c3/pi-logs/state?name=disk_health.json")["text"], "{}")
        self.c.error("POST", "/__dev/pi-log", 400, "bad_input", body={"car": "c3"})
