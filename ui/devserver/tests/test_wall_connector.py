"""The Wall Connector input (docs/ui-api.md, "Integrations: Wall Connector"): admin only, the password asked again,
the made-up connectors (one charging, one idle, one Gen 2 with no API), the test with its error codes, add / change /
pause / remove, readings and sessions, the car's `now` and a charge's `wall_connector`, the overview and network rows,
the notices and the audit entries. Every address is in 192.0.2.x and every serial number is made up."""

from __future__ import annotations

import json

from .helpers import ServerCase

PW = "sentry-mate-dev"
BASE = "/api/v1/integrations/wall-connectors"


class WallConnector(ServerCase):
    def audit(self):
        return self.c.get("/api/v1/audit?limit=500")["items"]

    def test_1_list_and_shapes(self):
        d = self.c.get(BASE)
        self.assertEqual((d["max"], d["pace"]), (16, {"active_s": 5, "idle_s": 60}))
        self.assertEqual(d["reads"], ["/api/1/vitals", "/api/1/lifetime", "/api/1/version", "/api/1/wifi_status"])
        by = {c["id"]: c for c in d["items"]}
        self.assertEqual(set(by), {"wc1", "wc2", "wc3"})
        wc1 = by["wc1"]
        self.assertEqual((wc1["status"]["state"], wc1["cars"], wc1["place"], wc1["status"]["pace_s"]), ("ok", ["c2"], "p31", 5))
        self.assertTrue(wc1["host"].startswith("192.0.2."))
        self.assertTrue(wc1["serial_number"].startswith("WC-TEST-"))
        v = wc1["vitals"]
        self.assertTrue(v["contactor_closed"] and v["vehicle_connected"])
        self.assertGreater(v["current_a"], 0)
        self.assertGreater(v["session_energy_kwh"], 0)
        self.assertEqual(wc1["session"]["end_ms"], None)
        self.assertEqual(wc1["lifetime"]["thermal_foldbacks"], 0)
        self.assertEqual(wc1["alerts"], [])
        self.assertFalse(by["wc2"]["vitals"]["contactor_closed"])
        wc3 = by["wc3"]
        self.assertEqual((wc3["status"]["state"], wc3["status"]["last_error"]["code"]), ("no_api", "no_api"))
        self.assertIsNone(wc3["vitals"])
        self.assertIsNone(wc3["status"]["last_contact_ms"], "it never answered")
        self.assertIsNotNone(wc1["status"]["last_contact_ms"])
        self.assertEqual(self.c.get(BASE + "/wc1")["id"], "wc1")
        self.c.error("GET", BASE + "/wc9", 404, "no_such_wall_connector")

    def test_2_admin_only(self):
        watch = self.server.client()
        watch.json("POST", "/api/v1/session", {"name": "watch", "password": PW}, expect=200)
        for m, p in (("GET", BASE), ("GET", BASE + "/wc1"), ("GET", BASE + "/wc1/readings"), ("GET", BASE + "/wc1/sessions")):
            watch.error(m, p, 403, "not_allowed")
        watch.error("POST", BASE + "/test", 403, "not_allowed", body={"host": "192.0.2.5"})

    def test_3_test_codes(self):
        t = self.c.json("POST", BASE + "/test", {"host": "192.0.2.77"})
        self.assertTrue(t["ok"])
        self.assertTrue(t["serial_number"].startswith("WC-TEST-"))
        self.assertEqual((t["host"], t["part_number"]), ("192.0.2.77", "1529455-02-D"))
        for host, code in (("192.0.2.99", "no_api"), ("192.0.2.98", "timeout"), ("192.0.2.97", "connect"),
                           ("8.8.8.8", "not_local"), ("nowhere.invalid", "no_host")):
            r = self.c.json("POST", BASE + "/test", {"host": host})
            self.assertFalse(r["ok"], host)
            self.assertEqual((r["error"]["code"], r["host"]), (code, host))
            self.assertTrue(r["error"]["message"])
        self.assertIn("Gen 2", self.c.json("POST", BASE + "/test", {"host": "192.0.2.99"})["error"]["message"])
        for bad in ("http://192.0.2.5", "192.0.2.5/x", "a b", ""):
            self.c.error("POST", BASE + "/test", 422, "invalid", body={"host": bad})
        self.assertIn("wall-connector-tested", {e["action"] for e in self.audit()})

    def test_4_add_change_pause_remove(self):
        self.c.error("POST", BASE, 403, "password_needed", body={"name": "Shed", "host": "192.0.2.60"})
        self.c.error("POST", BASE, 422, "invalid", body={"name": "Shed", "host": "http://x", "confirm_password": PW})
        self.c.error("POST", BASE, 422, "invalid", body={"name": "Shed", "host": "192.0.2.60", "cars": ["zz"], "confirm_password": PW})
        self.c.error("POST", BASE, 409, "host_taken", body={"name": "Shed", "host": "192.0.2.50", "confirm_password": PW})
        a = self.c.json("POST", BASE, {"name": "Shed", "host": "192.0.2.60", "cars": [], "place": None, "confirm_password": PW}, expect=201)
        self.assertEqual((a["name"], a["cars"], a["place"], a["status"]["state"]), ("Shed", [], None, "ok"))
        self.assertNotIn("password", json.dumps(a))
        wid = a["id"]
        self.c.error("PATCH", f"{BASE}/{wid}", 403, "password_needed", body={"version": a["version"], "paused": True})
        p = self.c.json("PATCH", f"{BASE}/{wid}", {"version": a["version"], "paused": True, "name": "Shed 2", "cars": ["c1"], "place": "p1", "confirm_password": PW})
        self.assertEqual((p["paused"], p["status"]["state"], p["name"], p["cars"], p["place"]), (True, "paused", "Shed 2", ["c1"], "p1"))
        self.c.error("PATCH", f"{BASE}/{wid}", 409, "stale_version", body={"version": a["version"], "paused": False, "confirm_password": PW})
        r = self.c.json("PATCH", f"{BASE}/{wid}", {"version": p["version"], "paused": False, "host": "192.0.2.99", "confirm_password": PW})
        self.assertEqual(r["status"]["state"], "no_api")
        net = [x for x in self.c.get("/api/v1/network")["outbound"] if x["purpose"] == "wall_connector"]
        self.assertIn("192.0.2.99", [x["host"] for x in net])
        d = self.c.json("DELETE", f"{BASE}/{wid}", {"version": r["version"], "confirm_password": PW})
        self.assertEqual(d, {"deleted": True})
        self.c.error("GET", f"{BASE}/{wid}", 404, "no_such_wall_connector")
        actions = {e["action"] for e in self.audit()}
        for want in ("wall-connector-added", "wall-connector-changed", "wall-connector-paused", "wall-connector-removed"):
            self.assertIn(want, actions)

    def test_5_readings_and_sessions(self):
        r = self.c.get(BASE + "/wc1/readings")
        self.assertEqual(r["max"], 120)
        self.assertEqual(len(r["items"]), 120)
        ts = [x["t_ms"] for x in r["items"]]
        self.assertEqual(ts, sorted(ts))
        self.assertEqual({x["read"] for x in r["items"]}, {"vitals", "lifetime", "version", "wifi_status"} & {x["read"] for x in r["items"]})
        self.assertTrue(all(x["ok"] and x["took_ms"] > 0 for x in r["items"]))
        bad = self.c.get(BASE + "/wc3/readings")["items"]
        self.assertTrue(bad and all(not x["ok"] and x["error"]["code"] == "no_api" for x in bad))
        s = self.c.get(BASE + "/wc2/sessions?limit=3")
        self.assertEqual(len(s["items"]), 3)
        self.assertGreater(s["total"], 3)
        self.assertTrue(s["items"][0]["start_ms"] > s["items"][1]["start_ms"])
        self.assertIsNotNone(s["items"][0]["end_ms"])
        one = self.c.get(f"{BASE}/wc2/sessions/{s['items'][0]['id']}")
        self.assertEqual(one["id"], s["items"][0]["id"])
        self.assertTrue(0 < len(one["points"]) <= 400)
        self.assertEqual(set(one["points"][0]), {"t_ms", "current_a", "voltage_v", "power_kw", "energy_wh", "handle_temp_c"})
        self.c.error("GET", f"{BASE}/wc2/sessions/nope", 404, "no_such_session")

    def test_6_now_and_charge(self):
        n = self.c.get("/api/v1/cars/c2/now")["wall_connector"]
        self.assertEqual((n["connector"], n["name"], n["source"]), ("wc1", "Garage", "Data from the Wall Connector"))
        self.assertGreater(n["current_a"], 0)
        self.assertGreater(n["session_energy_kwh"], 0)
        self.assertIsNone(self.c.get("/api/v1/cars/c1/now")["wall_connector"])
        cid = self.c.get("/api/v1/cars/c2/now")["charge"]["charge_id"]
        w = self.c.get(f"/api/v1/cars/c2/charges/{cid}")["wall_connector"]
        self.assertTrue(w["in_progress"])
        self.assertTrue(0.5 < w["efficiency"] < 1.0)
        self.assertAlmostEqual(w["energy_kwh"] - w["losses_kwh"], w["energy_kwh"] * w["efficiency"], delta=0.01)
        home = [x for x in self.c.get("/api/v1/cars/c1/charges?limit=20")["items"] if x["kind"] == "ac" and (x["place"] or {}).get("id") == "p1"]
        d = self.c.get(f"/api/v1/cars/c1/charges/{home[0]['id']}")["wall_connector"]
        self.assertEqual((d["connector"], d["currency"], d["in_progress"]), ("wc2", "USD", False))
        self.assertIsNotNone(d["cost"])
        dc = [x for x in self.c.get("/api/v1/cars/c1/charges?limit=20")["items"] if x["kind"] == "dc"]
        self.assertIsNone(self.c.get(f"/api/v1/cars/c1/charges/{dc[0]['id']}")["wall_connector"])

    def test_7_overview_rows(self):
        rows = {c["id"]: c for c in self.c.get("/api/v1/integrations/overview")["connections"] if c["kind"] == "wall_connector"}
        self.assertEqual(set(rows), {"wall_connector:wc1", "wall_connector:wc2", "wall_connector:wc3"})
        a = rows["wall_connector:wc1"]
        self.assertEqual((a["label"], a["unit"], a["status"], a["status_reason"], a["link"]),
                         ("Wall Connector Garage", "requests", "live", "charging", "/settings/integrations#wall-connector"))
        self.assertGreater(a["week"]["count"], 0)
        self.assertEqual((rows["wall_connector:wc2"]["status"], rows["wall_connector:wc2"]["status_reason"]), ("live", None))
        self.assertEqual((rows["wall_connector:wc3"]["status"], rows["wall_connector:wc3"]["status_reason"]), ("problem", "no_api"))

    def test_8_notices(self):
        from mockapi.resources import wall_connector as wc
        st = self.server.app.store
        now = self.server.app.clock.now()
        codes = lambda: {n["code"]: n for n in self.c.get("/api/v1/notices")["items"] if n["code"].startswith("wall_connector")}
        self.assertEqual(set(codes()), {"wall_connector_no_api"})
        wc.trouble(st, "wc1", "foldback", now, 2)
        wc.trouble(st, "wc1", "hot", now, 61.0)
        wc.trouble(st, "wc2", "alert", now, "Wi-Fi connection lost")
        wc.trouble(st, "wc2", "unreachable", now)
        try:
            got = codes()
            self.assertGreaterEqual(set(got), {"wall_connector_thermal_foldback", "wall_connector_handle_hot", "wall_connector_unreachable"})
            for n in got.values():
                self.assertEqual((n["level"], n["fix_link"]), ("warning", "/settings/integrations#wall-connector"))
                self.assertEqual(set(n["detail"]), {"connector", "kind", "value"})
            self.assertEqual(got["wall_connector_thermal_foldback"]["detail"]["connector"], "wc1")
        finally:
            wc.clear(st, "wc1")
            wc.clear(st, "wc2")
        wc.trouble(st, "wc2", "alert", now, "Wi-Fi connection lost")
        self.assertIn("wall_connector_alert", codes())
        wc.clear(st, "wc2")
        self.assertEqual(set(codes()), {"wall_connector_no_api"})

    def test_9_network_rows(self):
        net = [x for x in self.c.get("/api/v1/network")["outbound"] if x["purpose"] == "wall_connector"]
        self.assertEqual(sorted(x["host"] for x in net), ["192.0.2.50", "192.0.2.51", "192.0.2.52"])
        self.assertTrue(all(x["enabled"] for x in net))


class WallConnectorReport(ServerCase):
    REP = "/api/v1/wall-connector-report"

    def last_days(self, n, more=""):
        """The report of the last `n` days."""
        to = self.c.get(self.REP + "?connector=wc3")["to_ms"]
        return self.c.get(f"{self.REP}?from_ms={to - 1 - n * 86_400_000}{more}")

    def test_0_without_a_start_it_is_all_time(self):
        d = self.c.get(self.REP + "?connector=wc2")
        self.assertEqual(d["from_ms"], min(x["start_ms"] for x in d["items"]))
        self.assertGreater(d["to_ms"] - d["from_ms"], 35 * 86_400_000)
        self.assertGreater(len(d["items"]), len(self.last_days(30, "&connector=wc2")["items"]))
        # a connector nothing was ever read from: nothing to begin with
        none = self.c.get(self.REP + "?connector=wc3")
        self.assertEqual((none["from_ms"], none["items"], none["totals"]["cost"]), (none["to_ms"], [], None))

    def test_1_shape_and_totals(self):
        d = self.last_days(30)
        self.assertEqual((d["group"], d["source"]), ("day", "Data from the Wall Connector"))
        self.assertEqual({c["id"] for c in d["connectors"]}, {"wc1", "wc2", "wc3"})
        t = d["totals"]
        self.assertGreater(t["sessions"], 20)
        self.assertEqual(t["sessions"], len(d["items"]))
        self.assertAlmostEqual(t["energy_kwh"], sum(x["energy_kwh"] for x in d["items"]), delta=0.01)
        self.assertAlmostEqual(t["cost"], t["energy_kwh"] * 0.25, delta=0.1)
        self.assertEqual(t["currency"], "USD")
        self.assertEqual(t["cost_by_currency"], [{"currency": "USD", "amount": t["cost"]}])
        self.assertTrue(0.85 < t["efficiency"] < 0.97)
        # three cars and one unknown-car session at the home connector, shares that add up to 100 %
        self.assertGreaterEqual(len(d["cars"]), 3)
        self.assertIsNotNone(d["unknown"])
        self.assertNotIn("other_cars", d)
        share = sum(c["share_pct"] for c in d["cars"]) + d["unknown"]["share_pct"]
        self.assertAlmostEqual(share, 100.0, delta=0.5)
        for c in d["cars"]:
            self.assertEqual(set(c), {"car", "name", "energy_kwh", "sessions", "share_pct", "cost", "currency", "cost_by_currency",
                                      "pack_kwh", "efficiency"})
        # buckets: a bar per day of the period, by car, adding up
        self.assertGreaterEqual(len(d["buckets"]), 30)
        self.assertAlmostEqual(sum(b["energy_kwh"] for b in d["buckets"]), t["energy_kwh"], delta=0.05)
        self.assertTrue(all(sum(b["by_car"].values()) - b["energy_kwh"] < 0.01 for b in d["buckets"]))
        self.assertTrue(any(b["by_car"].get("unknown", 0) > 0 for b in d["buckets"]))
        # an empty bucket has no keys; a key only for a car that drew energy
        self.assertTrue(any(b == {"key": b["key"], "start_ms": b["start_ms"], "by_car": {}, "energy_kwh": 0.0, "power_peak_kw": 0.0,
                                 "handle_temp_max_c": None, "pcba_temp_max_c": None}
                            for b in d["buckets"]))
        self.assertTrue(all(v > 0 for b in d["buckets"] for v in b["by_car"].values()))
        self.assertEqual({"connector", "connector_name", "session", "start_ms", "end_ms", "car", "car_name", "assigned", "guest", "car_by", "unknown_why", "energy_kwh",
                          "pack_kwh", "efficiency", "current_peak_a", "power_peak_kw", "phases", "handle_temp_max_c", "pcba_temp_max_c", "cost",
                          "currency", "charge", "in_progress"}, set(d["items"][0]))
        self.assertTrue(any(x["car"] is None for x in d["items"]))
        self.assertIsNone(next(x for x in d["items"] if x["car"] is None)["car_name"])
        self.assertEqual(d["items"], sorted(d["items"], key=lambda x: -x["start_ms"]))

    def test_1b_the_hottest_of_each_day_and_the_temperatures_now(self):
        d = self.last_days(30)
        for key in ("handle_temp_max_c", "pcba_temp_max_c"):
            days = [b[key] for b in d["buckets"] if b[key] is not None]
            self.assertGreater(len(days), 10)
            self.assertEqual(max(days), max(x[key] for x in d["items"] if x[key] is not None))
        self.assertTrue(any(x["handle_temp_max_c"] is None for x in d["items"]), "a session whose handle was not read")
        live = {c["id"]: c for c in self.c.get(self.REP + "/live")["connectors"]}
        self.assertEqual(set(live), {"wc1", "wc2", "wc3"})
        self.assertEqual(set(live["wc2"]), {"id", "state", "last_contact_ms", "temps"})
        self.assertEqual(set(live["wc2"]["temps"]), {"at_ms", "handle_c", "pcba_c", "mcu_c"})
        self.assertTrue(all(15 < live["wc2"]["temps"][k] < 60 for k in ("handle_c", "pcba_c", "mcu_c")))
        # one that was never read: nothing known
        self.assertEqual(set(live["wc3"]["temps"].values()), {None})
        self.assertIsNone(live["wc3"]["last_contact_ms"])
        self.assertIsNotNone(live["wc2"]["last_contact_ms"])
        self.assertEqual([c["id"] for c in self.c.get(self.REP + "/live?connector=wc2")["connectors"]], ["wc2"])
        self.c.error("GET", self.REP + "/live?connector=wc9", 404, "no_such_wall_connector")
        # a watch account of c1: wc3 names no car, so how warm it is may be another car's charge
        w = self.server.client()
        w.json("POST", "/api/v1/session", {"name": "watch", "password": PW})
        for path in (self.REP, self.REP + "/live"):
            mine = {c["id"]: c["temps"] for c in w.get(path)["connectors"]}
            self.assertEqual((set(mine), mine["wc3"]), ({"wc2", "wc3"}, None))
            self.assertIsNotNone(mine["wc2"]["handle_c"])

    def test_2_filters(self):
        one = self.c.get(self.REP + "?connector=wc2")
        self.assertEqual([c["id"] for c in one["connectors"]], ["wc2"])
        self.assertTrue(all(x["connector"] == "wc2" for x in one["items"]))
        self.c.error("GET", self.REP + "?connector=wc9", 404, "no_such_wall_connector")
        self.c.error("GET", self.REP + "?group=month", 400, "bad_input")
        wk = self.last_days(30, "&group=week&connector=wc2")
        self.assertTrue(4 <= len(wk["buckets"]) <= 6)
        self.assertTrue(all((b["start_ms"] // 86_400_000 + 3) % 7 == 0 for b in wk["buckets"]), "weeks start on Mondays")
        d = self.last_days(30)
        a, b = d["from_ms"], d["to_ms"]
        half = self.c.get(f"{self.REP}?from_ms={(a + b) // 2}&to_ms={b}")
        self.assertLess(half["totals"]["sessions"], d["totals"]["sessions"])
        self.assertTrue(all(x["start_ms"] >= (a + b) // 2 for x in half["items"]))

    def test_2b_a_thousand_bars_at_most_and_nothing_after_now(self):
        d = self.c.get(self.REP)
        b = d["to_ms"]
        self.c.error("GET", f"{self.REP}?from_ms={b - 1001 * 86_400_000}&to_ms={b}", 400, "bad_input")
        self.assertGreater(len(self.c.get(f"{self.REP}?from_ms={b - 1001 * 86_400_000}&to_ms={b}&group=week")["buckets"]), 100)
        ahead = self.c.get(f"{self.REP}?from_ms={b - 86_400_000}&to_ms={b + 9 * 86_400_000}")
        self.assertLessEqual(ahead["to_ms"], b + 1000)
        self.assertLessEqual(len(ahead["buckets"]), 2)

    def test_3_csv(self):
        st, hd, raw = self.c.request("GET", self.REP + "?format=csv&connector=wc2")
        self.assertEqual(st, 200)
        self.assertIn("text/csv", hd["content-type"])
        lines = raw.decode("utf-8-sig").strip().split("\r\n")
        self.assertTrue(lines[0].startswith("connector,connector_name,session,start_ms"))
        self.assertEqual(len(lines) - 1, len(self.c.get(self.REP + "?connector=wc2")["items"]))

    def test_4_assign(self):
        d = self.c.get(self.REP + "?connector=wc2")
        unk = next(x for x in d["items"] if x["car"] is None)
        path = f"{BASE}/wc2/sessions/{unk['session']}/car"
        e = self.c.json("PUT", path, {"car": "c3"})
        self.assertEqual(e, {"session": unk["session"], "car": "c3", "assigned": True})
        d2 = self.c.get(self.REP + "?connector=wc2")
        row = next(x for x in d2["items"] if x["session"] == unk["session"])
        self.assertEqual((row["car"], row["assigned"], row["car_name"]), ("c3", True, "Atlas"))
        self.assertEqual((row["car_by"], row["unknown_why"]), ("admin", None))
        self.assertEqual(d2["unknown"]["sessions"], d["unknown"]["sessions"] - 1)
        self.assertEqual((unk["car_by"], unk["unknown_why"]), ("unknown", "no_charge"))
        self.c.error("PUT", path, 422, "invalid", body={"car": "zz"})
        self.c.error("PUT", path, 400, "bad_input", body={})
        self.c.error("PUT", f"{BASE}/wc2/sessions/nope/car", 404, "no_such_session", body={"car": "c1"})
        back = self.c.json("PUT", path, {"car": None})
        self.assertEqual((back["car"], back["assigned"]), (None, False))
        row = next(x for x in self.c.get(self.REP + "?connector=wc2")["items"] if x["session"] == unk["session"])
        self.assertIsNone(row["car"])
        self.assertIn("wall-connector-session-assigned", {x["action"] for x in self.c.get("/api/v1/audit?limit=500")["items"]})

    def test_4b_a_guest_session(self):
        d = self.c.get(self.REP + "?connector=wc2")
        self.assertTrue(all(x["guest"] is False for x in d["items"]))
        self.assertIsNone(d["guest"])
        unk = next(x for x in d["items"] if x["car"] is None)
        path = f"{BASE}/wc2/sessions/{unk['session']}/car"
        e = self.c.json("PUT", path, {"car": "none"})
        self.assertEqual(e, {"session": unk["session"], "car": "none", "assigned": True})
        d2 = self.c.get(self.REP + "?connector=wc2")
        row = next(x for x in d2["items"] if x["session"] == unk["session"])
        self.assertEqual((row["car"], row["car_name"], row["car_by"], row["guest"], row["assigned"], row["unknown_why"]),
                         (None, None, "admin", True, True, None))
        self.assertEqual(sum(x["guest"] for x in d2["items"]), 1)
        self.assertEqual(d2["unknown"]["sessions"], d["unknown"]["sessions"] - 1)
        self.assertEqual(set(d2["guest"]), set(d2["unknown"]))
        self.assertEqual(d2["guest"]["sessions"], 1)
        self.assertAlmostEqual(d2["guest"]["energy_kwh"], row["energy_kwh"], delta=0.001)
        self.assertEqual(d2["totals"]["sessions"], d["totals"]["sessions"])
        self.assertEqual(sum(b["by_car"].get("guest", 0) for b in d2["buckets"]), row["energy_kwh"])
        # a car with no unknown left is no key
        self.assertTrue(all(b["by_car"].get("unknown", 0) == 0 or d2["unknown"] for b in d2["buckets"]))
        # an admin of some cars does not see it (nor the guest total)
        a = self.limited_admin("fleet-guest")
        sees = a.get(self.REP)
        self.assertIsNone(sees["guest"])
        self.assertTrue(all(x["guest"] is False for x in sees["items"]))
        a.error("PUT", path, 404, "no_such_session", body={"car": "c1"})
        back = self.c.json("PUT", path, {"car": None})
        self.assertEqual((back["car"], back["assigned"]), (None, False))
        row = next(x for x in self.c.get(self.REP + "?connector=wc2")["items"] if x["session"] == unk["session"])
        self.assertEqual((row["guest"], row["car_by"]), (False, "unknown"))
        self.assertIsNone(self.c.get(self.REP + "?connector=wc2")["guest"])

    def test_5_a_watch_account_sees_its_cars_and_a_total(self):
        w = self.server.client()
        w.json("POST", "/api/v1/session", {"name": "watch", "password": PW})
        d = w.get(self.REP + "?connector=wc2")
        self.assertEqual([c["car"] for c in d["cars"]], ["c1"])
        self.assertIsNone(d["unknown"])
        self.assertNotIn("other_cars", d)
        self.assertTrue(all(x["car"] == "c1" for x in d["items"]))
        # the totals are its cars' alone: energy, sessions, share and efficiency
        self.assertEqual(d["totals"]["sessions"], sum(c["sessions"] for c in d["cars"]))
        self.assertAlmostEqual(d["totals"]["energy_kwh"], d["cars"][0]["energy_kwh"], delta=0.01)
        self.assertEqual(d["cars"][0]["share_pct"], 100.0)
        self.assertAlmostEqual(d["totals"]["efficiency"], d["cars"][0]["efficiency"], delta=0.002)
        # a connector's lifetime counters only where it charges this account's cars alone (wc2 names c1; wc3 none)
        self.assertIsNotNone(d["connectors"][0]["lifetime"])
        every = {c["id"]: c for c in w.get(self.REP)["connectors"]}
        self.assertEqual((every["wc3"]["lifetime"], every["wc3"]["thermal_foldbacks_since_added"]), (None, None))
        # the other cars are never in a day's energy, peak or keys
        self.assertEqual({k for b in d["buckets"] for k in b["by_car"]}, {"c1"})
        self.assertAlmostEqual(sum(b["energy_kwh"] for b in d["buckets"]), sum(c["energy_kwh"] for c in d["cars"]), delta=0.01)
        self.assertNotIn('"c2"', json.dumps(d))
        self.assertNotIn("Maple", json.dumps(d))
        w.error("PUT", f"{BASE}/wc2/sessions/{d['items'][0]['session']}/car", 403, "not_allowed", body={"car": "c1"})

    def test_5b_a_narrow_window_around_another_cars_session_shows_nothing_of_it(self):
        full = self.c.get(self.REP + "?connector=wc2")
        theirs = [x for x in full["items"] if x["car"] not in (None, "c1") and x["end_ms"]]
        self.assertTrue(theirs, "the made-up data has another car's session at the home connector")
        w = self.server.client()
        w.json("POST", "/api/v1/session", {"name": "watch", "password": PW})
        for x in theirs[:3]:
            # its start alone, and up to its end: no other session starts in either window
            for a, b in ((x["start_ms"], x["start_ms"] + 1), (x["start_ms"], x["end_ms"])):
                if any(y is not x and a <= y["start_ms"] < b for y in full["items"]):
                    continue
                d = w.get(self.REP + f"?connector=wc2&from_ms={a}&to_ms={b}")
                self.assertEqual((d["totals"]["energy_kwh"], d["totals"]["sessions"], d["totals"]["efficiency"]), (0, 0, None), d)
                self.assertEqual((d["cars"], d["items"], d["unknown"]), ([], [], None))
                self.assertTrue(all(bk["energy_kwh"] == 0 and bk["power_peak_kw"] == 0 and not bk["by_car"] for bk in d["buckets"]), d)
                self.assertNotIn("other_cars", d)

    def test_6_an_account_sees_only_its_connectors_and_their_places_where_it_may(self):
        # an admin: the chosen connector alone, and every one for the picker
        one = self.c.get(self.REP + "?connector=wc2")
        self.assertEqual([c["id"] for c in one["connectors"]], ["wc2"])
        self.assertEqual([c["id"] for c in one["all_connectors"]], ["wc1", "wc2", "wc3"])
        self.assertEqual(set(one["all_connectors"][0]), {"id", "name"})
        # a watch account of c1: never wc1 (it charges c2 alone), its sessions or totals
        w = self.server.client()
        w.json("POST", "/api/v1/session", {"name": "watch", "password": PW})
        d = w.get(self.REP)
        self.assertEqual([c["id"] for c in d["connectors"]], ["wc2", "wc3"])
        self.assertEqual([c["id"] for c in d["all_connectors"]], ["wc2", "wc3"])
        self.assertTrue(all(x["connector"] != "wc1" for x in d["items"]))
        self.assertNotIn("Garage", json.dumps(d))
        w.error("GET", self.REP + "?connector=wc1", 404, "no_such_wall_connector")
        # a place only where the watch account's cars have been: wc2's home is c1's
        self.assertIsNotNone(next(c for c in d["connectors"] if c["id"] == "wc2")["place"])

    def test_7_no_unknown_row_without_its_sessions(self):
        d = self.c.get(self.REP + "?connector=wc2")
        for x in [x for x in d["items"] if x["car"] is None]:
            self.c.json("PUT", f"{BASE}/wc2/sessions/{x['session']}/car", {"car": "c3"})
        d = self.c.get(self.REP + "?connector=wc2")
        self.assertIsNone(d["unknown"])
        for x in [x for x in d["items"] if x["assigned"]]:
            self.c.json("PUT", f"{BASE}/wc2/sessions/{x['session']}/car", {"car": None})
