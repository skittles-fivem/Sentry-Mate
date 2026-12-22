"""Removing a car for good (mockapi/resources/removal.py): who may, what is asked, and that no other car loses anything."""

from __future__ import annotations

import json
import time

from .helpers import ServerCase

PW = "sentry-mate-dev"


class Removal(ServerCase):
    def body(self, car, **more):
        v = self.c.get(f"/api/v1/cars/{car}")
        return {"version": v["version"], "name": v["name"], "confirm_password": PW, **more}

    def until_done(self, seconds=15):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            st, _, raw = self.c.request("GET", "/api/v1/system/car-removals")
            if st == 200 and not json.loads(raw)["items"]:
                return
            time.sleep(0.1)
        self.fail("the removal did not end")


class Asked(Removal):
    def test_who_may(self):
        some = self.limited_admin(cars=("c1",))
        for m, path in (("GET", "/api/v1/cars/c1/removal-preview"), ("GET", "/api/v1/system/car-removals")):
            some.error(m, path, 403, "not_allowed")
        some.error("DELETE", "/api/v1/cars/c1", 403, "not_allowed", body=self.body("c1"))
        some.error("DELETE", "/api/v1/cars/c2", 404, "no_such_car", body=self.body("c2"))
        self.assertEqual(self.c.get("/api/v1/system/car-removals"), {"items": []})

    def test_a_wrong_answer_removes_nothing(self):
        good = self.body("c2")
        for change, status, code in (({"name": "Comet"}, 422, "invalid"), ({"name": good["name"].lower()}, 422, "invalid"),
                                     ({"version": good["version"] + 1}, 409, "stale_version"), ({"name": 2}, 400, "bad_input"),
                                     ({"confirm_password": "wrong"}, 403, "wrong_password"),
                                     ({"confirm_password": None}, 403, "password_needed"), ({"all": True}, 400, "bad_input")):
            self.c.error("DELETE", "/api/v1/cars/c2", status, code, body={**good, **change})
        self.assertEqual(self.c.get("/api/v1/system/car-removals"), {"items": []})
        self.c.get("/api/v1/cars/c2")

    def test_the_preview(self):
        p = self.c.get("/api/v1/cars/c2/removal-preview")
        self.assertEqual(set(p), {"shared_imports", "unclaimed_keys", "other_lots", "connected", "blockers"})
        self.assertEqual(p["unclaimed_keys"], ["cbk_e04d6a58"])
        self.assertEqual(p["connected"], ["can", "tesla", "wall_connector"])
        self.assertEqual(p["blockers"], [])


class Gone(Removal):
    def test_the_car_goes_and_the_others_stay(self):
        self.c.json("POST", "/api/v1/accounts", {"name": "only", "password": "made-up-pass-9", "role": "watch",
                                                 "cars": ["c2"], "confirm_password": PW}, expect=201)
        paths = [f"/api/v1/cars/{c}{p}" for c in ("c1", "c3", "c0") for p in ("", "/settings", "/drives?limit=20", "/charges?limit=20")]
        paths += [f"/api/v1/cars/{c}/upload-tokens" for c in ("c1", "c3")]
        before = {p: self.c.get(p) for p in paths}
        body = self.body("c2")
        self.assertEqual(self.c.json("DELETE", "/api/v1/cars/c2", body, expect=202),
                         {"accepted": True, "restarting": True, "car": "c2"})
        # (asked again, as by a page that lost the answer: the same answer, and nothing twice)
        self.c.json("DELETE", "/api/v1/cars/c2", body, expect=202)
        self.assertEqual(len(self.c.get("/api/v1/system/car-removals")["items"]), 1)
        # no export and no move takes a half removed car along
        for path in ("/api/v1/system/exports", "/api/v1/system/move"):
            self.c.error("POST", path, 409, "car_removing", body={"password": PW})
        x = self.c.get("/api/v1/system/car-removals")["items"][0]
        self.assertEqual((x["car"], x["name"], x["state"], x["error"]), ("c2", body["name"], "asked", None))
        self.until_done()
        self.c.error("GET", "/api/v1/cars/c2", 404, "no_such_car")
        self.assertEqual(sorted(c["id"] for c in self.c.get("/api/v1/cars")["items"]), ["c0", "c1", "c3"])
        for p in paths:
            self.assertEqual(self.c.get(p), before[p], p)
        # an account that saw this car alone sees none now, never every car
        self.assertEqual([a["cars"] for a in self.c.get("/api/v1/accounts")["items"] if a["name"] == "only"], [[]])
        # a Wall Connector of this car alone is paused, not on every car
        wc = self.c.get("/api/v1/integrations/wall-connectors/wc1")
        self.assertEqual((wc["cars"], wc["paused"]), ([], True))
        codes = [a["action"] for a in self.c.get("/api/v1/audit?limit=5")["items"]]
        self.assertEqual(codes[:2], ["car-removed", "car-remove-started"])
        self.assertEqual(codes.count("car-remove-started"), 1)
        # an import's moves name it no more
        for j in self.c.get("/api/v1/imports")["items"]:
            for m in j["moves"]:
                self.assertNotIn("c2", (m["from_car"], m["to_car"]))


class Blocked(Removal):
    server_args = {"full_rebuild": "running"}

    def test_a_full_rebuild_is_in_the_way(self):
        self.assertEqual(self.c.get("/api/v1/cars/c1/removal-preview")["blockers"], ["full_rebuild_running"])
        # (told before the password)
        self.c.error("DELETE", "/api/v1/cars/c1", 409, "full_rebuild_running", body=self.body("c1", confirm_password="wrong"))


class Fails(Removal):
    server_args = {"car_removal": "fail"}

    def test_the_first_try_stops_and_the_next_goes_through(self):
        self.c.json("DELETE", "/api/v1/cars/c3", self.body("c3"), expect=202)
        time.sleep(1.3)
        x = self.c.get("/api/v1/system/car-removals")["items"][0]
        self.assertEqual(x["state"], "waiting")
        self.assertTrue(x["error"])
        n = [n for n in self.c.get("/api/v1/notices")["items"] if n["code"] == "car_removal_waiting"]
        self.assertEqual([(i["detail"], i["fix_link"]) for i in n],
                         [({"car": "c3", "name": x["name"]}, "/settings/cars/c3")])
        self.c.get("/api/v1/cars/c3")
        self.c.json("DELETE", "/api/v1/cars/c3", self.body("c3"), expect=202)
        self.until_done()
        self.c.error("GET", "/api/v1/cars/c3", 404, "no_such_car")


class Restarts(Removal):
    server_args = {"car_removal": "restart"}

    def test_the_server_is_away_for_a_while(self):
        self.c.json("DELETE", "/api/v1/cars/c3", self.body("c3"), expect=202)
        time.sleep(0.8)
        self.assertEqual(self.c.request("GET", "/api/v1/cars")[0], 503)
        self.until_done()
        self.c.error("GET", "/api/v1/cars/c3", 404, "no_such_car")
