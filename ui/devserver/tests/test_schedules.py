"""The Schedules tab's mock (docs/car-control.md, S.6): nothing of it without --schedules, the list and its states, who may
look and who may edit, the commands' checks in their order, how an edit ends, and the events."""

from __future__ import annotations

import json
import time

from .helpers import NOW, ServerCase

S = "/api/v1/cars/c1/schedules"
PW = "sentry-mate-dev"


class Off(ServerCase):
    def test_not_there(self):
        self.c.error("GET", S, 404, "no_such_car")
        self.c.error("POST", S + "/commands", 404, "no_such_car", body={"verb": "warmup-test-start"})
        self.c.error("POST", "/__dev/schedules", 422, "invalid", body={"scene": "ready"})


class WithControls(ServerCase):
    """Both options: one Sentry USB for both pages, one GET /cars/{car}/control, one history."""
    server_args = {"control": "ok", "schedules": "ready"}

    def control(self, name):
        self.c.json("POST", "/__dev/control", {"scenario": name})

    def test_one_link_for_both_pages(self):
        self.c.json("POST", "/__dev/schedules", {"step_ms": 20})
        for scenario, pi, code in (("offline", {"online": False}, "pi_offline"), ("ble-down", {"ble": "error"}, "ble_down"),
                                   ("pi-off", {"control_on": False}, "pi_control_off"), ("driving", {}, "not_in_park"),
                                   ("clock", {}, "clock_skew"), ("server-clock", {}, "server_clock")):
            self.control(scenario)
            self.assertLessEqual(pi.items(), self.c.get(S)["pi"].items(), scenario)
            self.c.error("POST", S + "/commands", 409, code, body={"verb": "warmup-test-start"},
                         headers={"Idempotency-Key": f"with-controls-{scenario:_<14}"})
        # a wrong signature stops the edits too, until an admin looked at it
        self.control("bad-signature")
        key = {"Idempotency-Key": "with-controls-signed"}
        self.c.error("POST", S + "/commands", 409, "bad_signature", body={"verb": "warmup-test-start"}, headers=key)
        self.c.json("POST", "/api/v1/cars/c1/control/acknowledge", {})
        self.control("ok")
        a = self.c.json("POST", S + "/commands", {"verb": "warmup-set", "args": {
            "base_version": 412, "on": False, "mode": "range", "low_dc": 44, "high_dc": 211, "target_dc": 156,
            "how": "manual", "start": 300, "end": 480, "days": 127}}, expect=202,
            headers={"Idempotency-Key": "with-controls-00001"})
        for _ in range(200):
            d = self.c.get(f"/api/v1/cars/c1/commands/{a['id']}")
            if (d["confirm"] or {}).get("state") == "in_pi_list":
                break
            time.sleep(0.02)
        self.assertEqual((d["status"], d["group"], d["tier"], d["sched"]), ("done", "schedules", 1, {"ver": 413, "item": "wu"}))
        self.assertEqual(self.c.get("/api/v1/cars/c1/commands?limit=1")["items"][0]["id"], a["id"])
        own = self.c.get("/api/v1/account/car-control")["cars"]
        self.assertEqual({c["car"]: c["sched"] for c in own}["c1"], "edit")


class Schedules(ServerCase):
    server_args = {"schedules": "ready"}
    n = 0

    def setUp(self):
        self.dev(scene="ready", step_ms=20)

    def dev(self, **kw):
        return self.c.json("POST", "/__dev/schedules", kw)

    def key(self):
        Schedules.n += 1
        return f"test-schedules-{Schedules.n:06d}"

    def send(self, verb, key=None, c=None, **args):
        return (c or self.c).json("POST", S + "/commands", {"verb": verb, "args": args}, expect=202,
                                  headers={"Idempotency-Key": key or self.key()})

    def control(self):
        d = self.c.get("/api/v1/cars/c1/control")
        return d["reachability"]["control"], [b["code"] for b in d["banners"]]

    def refused(self, status, code, verb, c=None, **args):
        return (c or self.c).error("POST", S + "/commands", status, code, body={"verb": verb, "args": args},
                                   headers={"Idempotency-Key": self.key()})[0]

    def until(self, f, what="it"):
        for _ in range(200):
            d = self.c.get(S)
            if f(d):
                return d
            time.sleep(0.02)
        self.fail(f"never saw {what}: {json.dumps(self.c.get(S))[:600]}")

    def row(self, i):
        return next((p for p in self.c.get(S)["pending"] if p["id"] == i), None)

    def ended(self, i, outcome):
        self.until(lambda d: any(p["id"] == i and p["outcome"] == outcome for p in d["pending"]), outcome)

    def item(self, i):
        return next((x for x in self.c.get(S)["items"] if x["id"] == i), None)

    def watch(self):
        w = self.server.client()
        w.json("POST", "/api/v1/session", {"name": "watch", "password": PW}, expect=200)
        return w

    CHARGE = {"type": "charge", "days": 62, "start": 60, "one_time": False, "enabled": True, "lat": 1, "lon": 2}

    def test_the_list(self):
        d = self.c.get(S)
        self.assertEqual((d["level"], d["shared"], d["ver"], d["pending"]), ("edit", True, 412, []))
        self.assertEqual([x["type"] for x in d["items"]], ["charge"] * 2 + ["precond"] * 2 + ["battery_heat"] * 2 + ["warmup"])
        self.assertEqual(d["warmup"]["settings"], d["items"][-1])
        self.assertEqual({v["verb"] for v in d["verbs"]}, {"sched-add", "sched-edit", "sched-delete", "warmup-set",
                                                            "warmup-test-start", "warmup-test-stop"})
        self.assertEqual((d["recent"][0]["ver"], d["recent"][-1]["by"]), (412, {"account": "a1", "name": "admin", "hidden": False}))
        own = self.c.get("/api/v1/account/car-control")["cars"]
        self.assertEqual({c["car"]: c["paired"] for c in own}, {c["car"]: c["car"] == "c1" for c in own})
        self.assertEqual({c["car"]: c["sched"] for c in own}["c1"], "edit")
        self.c.error("GET", "/api/v1/cars/c2/schedules", 404, "no_such_car")
        by = [r["by"] for r in self.limited_admin().get(S)["recent"] if r["by"]]
        self.assertTrue(by and all(x == {"account": None, "name": None, "hidden": True} for x in by), by)

    def test_states(self):
        for scene, check in {
            "waiting": lambda d: d["shared"] is None and d["ver"] is None and d["items"] == [],
            "sharing-off": lambda d: d["shared"] is False and d["items"] == [],
            "no-zone": lambda d: d["shared"] is False and self.c.get("/api/v1/cars/c1/control")["reachability"]["sched_off"] == "tz_unknown",
            "offline": lambda d: not d["pi"]["online"] and d["warmup"]["status_age_ms"] > 7_200_000,
            "no-ble": lambda d: d["pi"]["ble"] == "error" and d["car_read"]["state"] == "no_ble",
            "trouble": lambda d: d["pi_invalid"] == 2 and d["car_read"]["truncated"] and d["car_read"]["unaddressable"] == 1,
            "older": lambda d: {"lc", "ld"} <= {x["id"] for x in d["items"]},
            "control-off": lambda d: d["verbs"] == [] and "pi_invalid" not in d and d["updating"] is False,
        }.items():
            self.dev(scene=scene)
            self.assertTrue(check(self.c.get(S)), scene)
        for scene, code in (("waiting", "sched_sharing_off"), ("sharing-off", "sched_sharing_off"), ("offline", "pi_offline"),
                            ("no-ble", "ble_down"), ("driving", "not_in_park"), ("clock", "clock_skew"), ("pi-off", "pi_control_off")):
            self.dev(scene=scene)
            self.refused(409, code, "sched-add", base_version=0, **self.CHARGE)
        # the same link in GET /cars/{car}/control, which is the Controls tab's
        for scene, said in (("ready", ("on", [])), ("offline", ("on", ["pi_offline"])), ("no-ble", ("on", ["ble_down"])),
                            ("driving", ("on", ["not_in_park"])), ("clock", ("on", ["clock"])),
                            ("pi-off", ("on", ["pi_control_off"])), ("control-off", ("needs_repair", ["needs_repair"]))):
            self.dev(scene=scene)
            self.assertEqual(self.control(), said, scene)
        # the Pi's own schedules need neither the car nor Park
        self.dev(scene="driving")
        self.send("sched-add", base_version=412, type="battery_heat", days=127, start=60, one_time=False, enabled=True)

    def test_who(self):
        w = self.watch()
        d = w.get(S)
        self.assertEqual((d["level"], d["verbs"]), ("view", []))
        self.assertNotIn("by", d["recent"][0])
        self.refused(403, "not_allowed", "sched-delete", c=w, base_version=412, item="ch-1765300000")

    def test_checks(self):
        ok = dict(self.CHARGE, base_version=412)
        self.refused(400, "unknown_verb", "unlock")
        for bad in ({"days": 128}, {"start": 1440}, {"name": ""}, {"name": "x" * 41}, {"enabled": 1}, {"lat": 91_000_000},
                    {"base_version": 413}, {"type": "warmup"}, {"target_dc": 100}):
            self.refused(400, "bad_args", "sched-add", **{**ok, **bad})
        e = self.refused(400, "bad_args", "sched-add", **dict(ok, base_version=413))
        self.assertEqual((e["field"], e["why"], e["fields"]), ("base_version", "newer_than_the_list", {"base_version": "newer_than_the_list"}))
        self.refused(400, "bad_args", "warmup-test-start", minutes=5)
        st, _, _ = self.c.request("POST", S + "/commands", b"x", headers={"Content-Type": "text/plain", "Idempotency-Key": self.key()})
        self.assertEqual(st, 415)
        self.c.error("POST", S + "/commands", 400, "bad_input", body={"verb": "warmup-test-start"})

    def test_add_edit_delete(self):
        self.ended(self.send("sched-add", base_version=412, **self.CHARGE)["id"], "saved")
        d = self.c.get(S)
        new = next(x for x in d["items"] if x["ver"] == 413)
        self.assertEqual({k: new[k] for k in self.CHARGE}, self.CHARGE)
        self.assertEqual((d["recent"][0]["added"], d["recent"][0]["origin"], d["recent"][0]["you"]), ([new["id"]], "sm", True))
        fields = dict(self.CHARGE, enabled=False, name="Nights")
        self.ended(self.send("sched-edit", base_version=413, item=new["id"], **fields)["id"], "saved")
        self.assertEqual(self.item(new["id"])["name"], "Nights")
        self.ended(self.send("sched-delete", base_version=414, item=new["id"])["id"], "saved")
        d = self.c.get(S)
        self.assertIsNone(self.item(new["id"]))
        self.assertEqual(d["recent"][0]["names"], {new["id"]: "Nights"})

    def test_same_key(self):
        key = self.key()
        a = self.send("sched-delete", key=key, base_version=412, item="ch-1765300000")
        b = self.send("sched-delete", key=key, base_version=412, item="ch-1765300000")
        self.assertEqual((a["id"], a["replayed"], b["replayed"]), (b["id"], False, True))
        self.c.error("POST", S + "/commands", 409, "idempotency_mismatch", body={"verb": "warmup-test-stop"},
                     headers={"Idempotency-Key": key})

    def test_changed_on_the_pi(self):
        self.dev(edit={"id": "bh-1765380000", "fields": {"start": 330}})
        e = self.refused(409, "changed_on_pi", "sched-delete", base_version=412, item="bh-1765380000")
        self.assertEqual(e["current_ver"], 413)
        self.send("sched-delete", base_version=412, item="bh-1765380700")  # another item: no conflict
        self.refused(409, "changed_on_pi", "sched-delete", base_version=412, item="bh-1")

    def test_how_it_ends(self):
        self.dev(next=[{"status": "refused", "code": "busy"}, {"status": "silent"}, {"read_back": False}])
        ids = []
        for i in ("ch-1765300000", "ch-1765300200", "pc-1765300500"):
            ids.append(self.send("sched-delete", base_version=412, item=i)["id"])
            self.until(lambda d: self.row(ids[-1])["status"] not in ("queued", "accepted"), "its end")
        self.until(lambda d: [p["status"] for p in d["pending"]] == ["refused", "unknown", "done"], "the three ends")
        self.assertEqual(self.row(ids[0])["code"], "busy")
        self.assertEqual((self.row(ids[2])["read_back"], self.row(ids[2])["outcome"]), (False, None))
        self.assertEqual(self.c.get(S)["ver"], 412)

    def test_one_waits_for_the_other(self):
        self.dev(step_ms=150)
        ids = [self.send("sched-delete", base_version=412, item="ch-1765300000")]
        first = self.send("warmup-test-start")
        self.assertEqual((first["status"], first["waiting"]), ("queued", True))
        ids += [first["id"], *(self.send("warmup-test-start")["id"] for _ in range(4))]
        self.refused(409, "busy", "sched-delete", base_version=412, item="pc-1765300900")
        # what changes only the Sentry USB's own list waits for nothing
        own = self.send("sched-delete", base_version=412, item="bh-1765380700")
        self.assertFalse(own["waiting"])
        # (looked for in the answer checked below: another one is of a later moment)
        d = self.until(lambda d: any(p["id"] == ids[-1] and p["status"] == "done" for p in d["pending"]), "the last one")
        self.assertEqual({p["status"] for p in d["pending"]}, {"done"})
        self.assertFalse(any(p["waiting"] for p in d["pending"]))

    def test_a_start_that_waits_is_not_sent_after_a_stop(self):
        self.dev(step_ms=150)
        self.send("sched-delete", base_version=412, item="ch-1765300000")
        start = self.send("warmup-test-start")["id"]
        stop = self.send("warmup-test-stop")["id"]
        self.until(lambda d: self.row(stop)["status"] == "done", "the stop")
        r = self.row(start)
        self.assertEqual((r["status"], r["cancel_why"], r["waiting"]), ("cancelled", "superseded", False))
        self.assertIn("not sent", r["msg"])

    def test_why_a_command_is_missing(self):
        self.assertEqual(self.c.get(S)["why_not"], {})
        self.dev(verbs_off=["sched-add"], unknown=["sched-delete"])
        d = self.c.get(S)
        self.dev(verbs_off=[])
        self.assertEqual(d["why_not"], {"sched-add": "verb_off", "sched-delete": "not_supported"})
        self.assertEqual([v["verb"] for v in d["verbs"]], ["sched-edit", "warmup-set", "warmup-test-start", "warmup-test-stop"])

    def test_heating(self):
        self.send("warmup-test-start")
        self.until(lambda d: d["warmup"]["status"]["state"] == "heating" and d["warmup"]["status"]["test"], "heating")
        self.send("warmup-test-stop")
        self.until(lambda d: d["warmup"]["status"]["held"], "held")

    def test_no_private_data(self):
        self.assertNotIn("192.168", json.dumps(self.c.get(S)))
        self.assertLessEqual(self.c.get(S)["recv_ms"], NOW)
