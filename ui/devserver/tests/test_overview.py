"""GET /api/v1/integrations/overview: every connection on one page (docs/ui-api.md, "Integrations: Overview")."""

from __future__ import annotations

import json
import unittest

from .helpers import NOW, Running, ServerCase

HOUR = 3_600_000
DAY = 86_400_000
PATH = "/api/v1/integrations/overview"
KINDS = ("smo", "tesla", "teslafi", "teslamate_mqtt", "teslamate_db", "wall_connector", "mqtt", "release_check")
STATUSES = ("live", "idle", "paused", "off", "problem")
CONN_KEYS = {"id", "kind", "label", "car", "account", "status", "status_reason", "last_ok_ms", "next_ms", "pace",
             "pace_s", "unit", "today", "day", "week", "uptime", "last_error", "hourly", "missing_logs",
             "newest_log_ms", "link"}
PROBLEM_KEYS = {"id", "connection", "kind", "label", "start_ms", "end_ms", "duration_ms", "resolved", "code",
                "message"}


class Overview(ServerCase):
    def test_shape(self):
        d = self.c.get(PATH)
        self.assertEqual(set(d), {"read_ms", "connections", "problems", "totals"})
        self.assertEqual(d["read_ms"], NOW)
        ids = [c["id"] for c in d["connections"]]
        self.assertEqual(ids, ["smo:c1", "smo:c2", "smo:c3", "tesla:ta1", "teslafi:fa1",
                               "wall_connector:wc1", "wall_connector:wc2", "wall_connector:wc3", "teslamate_mqtt",
                               "teslamate_db", "mqtt", "release_check"])
        # the online map tiles and the address lookup work as before, but are no rows of this list
        self.assertFalse({"tiles", "geocoding"} & set(ids))
        self.assertIsNone(next(c for c in d["connections"] if c["id"] == "teslamate_mqtt")["next_ms"])  # as they come
        for c in d["connections"]:
            self.assertEqual(set(c), CONN_KEYS, c["id"])
            self.assertIn(c["kind"], KINDS)
            self.assertIn(c["status"], STATUSES)
            self.assertIn(c["unit"], ("uploads", "requests", "messages"))
            for p in ("day", "week"):
                x = c[p]
                self.assertEqual(x["count"], x["ok"] + x["errors"], c["id"])
                if x["count"]:
                    self.assertAlmostEqual(x["success_pct"], 100 * x["ok"] / x["count"], places=0)
                else:
                    self.assertIsNone(x["success_pct"])
            self.assertEqual(c["day"]["count"], sum(h["count"] for h in c["hourly"]))
            self.assertEqual(c["day"]["errors"], sum(h["errors"] for h in c["hourly"]))
            self.assertLessEqual(c["today"]["count"], c["day"]["count"])
            self.assertLessEqual(c["day"]["count"], c["week"]["count"])
            if c["status"] == "off":
                self.assertIsNone(c["uptime"]["day_pct"])
            else:
                self.assertTrue(0 <= c["uptime"]["day_pct"] <= 100 and 0 <= c["uptime"]["week_pct"] <= 100)
            if c["kind"] == "smo":
                self.assertEqual(c["id"], "smo:" + c["car"])
                # the row opens the car's CAN Bridge settings (its Live stream switch, tokens and keys)
                self.assertEqual(c["link"], f"/settings/cars/{c['car']}#live-stream")
            if c["kind"] in ("tesla", "teslafi"):
                self.assertEqual(c["id"], f"{c['kind']}:{c['account']}")
            # where each is changed, as the real server names it (crates/web/src/resources/overview.rs)
            where = {"release_check": "/settings/display#release"}
            if c["kind"] in where:
                self.assertEqual(c["link"], where[c["kind"]])
        by = {c["id"]: c for c in d["connections"]}
        self.assertEqual(by["smo:c1"]["status"], "live")  # driving
        self.assertEqual(by["smo:c3"]["status"], "problem")  # quiet for 55 hours
        self.assertEqual(by["smo:c3"]["uptime"]["day_pct"], 0.0)
        self.assertEqual(by["teslafi:fa1"]["status"], "idle")
        self.assertEqual(by["teslamate_db"]["status"], "off")
        self.assertIsNone(by["tesla:ta1"]["today"]["cap"])  # no cap of its own: Tesla does the limiting
        self.assertIsNone(by["teslafi:fa1"]["today"]["cap"])  # nor TeslaFi: it does the limiting
        totals = {s: sum(1 for c in d["connections"] if c["status"] == s) for s in STATUSES}
        self.assertEqual(d["totals"], totals)
        self.assertGreater(sum(c["day"]["errors"] + c["week"]["errors"] for c in d["connections"]), 0)

    def test_errors_of_a_can_bridge_are_named(self):
        """A CAN Bridge row says what its errors were (logs left out, by why, with the page that shows them); logs
        asked of the car again are counted apart and are in neither the tries nor the errors; other rows name none."""
        d = self.c.get(PATH)
        known = {"could_not_sign", "not_signed", "failed_check", "other_vin", "unreadable", "unknown"}
        named = 0
        for c in d["connections"]:
            for p in ("day", "week"):
                x = c[p]
                self.assertEqual(set(x), {"count", "ok", "errors", "success_pct", "expected", "by_kind"}, c["id"])
                self.assertIsInstance(x["expected"], int)
                if c["kind"] != "smo":
                    self.assertEqual((x["expected"], x["by_kind"]), (0, []), c["id"])
                    continue
                self.assertEqual(sum(k["count"] for k in x["by_kind"]), x["errors"], c["id"])
                counts = [k["count"] for k in x["by_kind"]]
                self.assertEqual(counts, sorted(counts, reverse=True), "the most first")
                for k in x["by_kind"]:
                    self.assertIn(k["kind"], known)
                    # (what was left out is shown on the car's Data health)
                    self.assertTrue(k["link"].startswith(f"/cars/{c['car']}/health"), k)
                    named += 1
                    if k["kind"] in ("could_not_sign", "not_signed"):
                        self.assertEqual(k["link"], f"/cars/{c['car']}/health#unsigned-logs")
        self.assertGreater(named, 0, "some CAN Bridge row has errors by kind")
        by = {c["id"]: c for c in d["connections"]}
        self.assertGreaterEqual(by["smo:c1"]["week"]["expected"], by["smo:c1"]["day"]["expected"])

    def test_errors_and_the_last_error_agree(self):
        """A row with errors keeps a last error, no older than the newest hour with one; a row that is tried and fails
        counts its tries."""
        d = self.c.get(PATH)
        for c in d["connections"]:
            if c["week"]["errors"]:
                self.assertIsNotNone(c["last_error"], c["id"])
            bad = [h["hour_ms"] for h in c["hourly"] if h["errors"]]
            if bad:
                self.assertGreaterEqual(c["last_error"]["at_ms"], bad[-1] - 60_000, c["id"])
                self.assertLessEqual(c["last_error"]["at_ms"], NOW, c["id"])
        wc3 = next(c for c in d["connections"] if c["id"] == "wall_connector:wc3")
        self.assertGreater(wc3["day"]["count"], 1000)  # a try a minute, none of them good
        self.assertEqual((wc3["day"]["ok"], wc3["last_error"]["code"]), (0, "no_api"))

    def test_the_pages_of_an_input_count_the_same_requests_today(self):
        rows = {c["id"]: c["today"]["count"] for c in self.c.get(PATH)["connections"]}
        self.assertGreater(rows["tesla:ta1"], 0)
        self.assertEqual(self.c.get("/api/v1/integrations/tesla")["polls_today"], rows["tesla:ta1"])
        self.assertEqual(self.c.get("/api/v1/integrations/teslafi")["polls_today"], rows["teslafi:fa1"])

    def test_hourly(self):
        d = self.c.get(PATH)
        cur = NOW - NOW % HOUR
        for c in d["connections"]:
            hs = c["hourly"]
            self.assertEqual(len(hs), 24, c["id"])
            self.assertEqual(hs[-1]["hour_ms"], cur)
            self.assertEqual([h["hour_ms"] for h in hs], [cur - (23 - k) * HOUR for k in range(24)])
            for h in hs:
                self.assertLessEqual(h["errors"], h["count"])
        by = {c["id"]: c for c in d["connections"]}
        # nothing comes from a CAN Bridge while its car sleeps or stays quiet
        self.assertEqual(sum(h["count"] for h in by["smo:c3"]["hourly"]), 0)
        self.assertIn(0, [h["count"] for h in by["smo:c1"]["hourly"]])
        # the MQTT broker follows the day
        self.assertGreater(max(h["count"] for h in by["mqtt"]["hourly"]), 100)

    def test_a_sold_car_has_no_can_bridge_row(self):
        """A car marked sold is not in the Connections table (and not in its counts or problems); not sold, it is."""
        ids = lambda d: [c["id"] for c in d["connections"]]
        before = self.c.get(PATH)
        self.assertIn("smo:c3", ids(before))
        self.assertTrue([p for p in before["problems"] if p["connection"] == "smo:c3"], "quiet for 55 hours")
        v = self.c.get("/api/v1/cars/c3")["version"]
        r = self.c.json("PATCH", "/api/v1/cars/c3", {"version": v, "sold": True, "sold_date": "2026-10-01"})
        d = self.c.get(PATH)
        self.assertNotIn("smo:c3", ids(d))
        self.assertIn("smo:c1", ids(d))
        self.assertFalse([p for p in d["problems"] if p["connection"] == "smo:c3"])
        self.assertEqual(sum(d["totals"].values()), len(d["connections"]))
        self.assertEqual(d["totals"]["problem"], before["totals"]["problem"] - 1)
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": r["version"], "sold": False})
        self.assertIn("smo:c3", ids(self.c.get(PATH)))

    def test_problems(self):
        d = self.c.get(PATH)
        ps = d["problems"]
        self.assertTrue(4 <= len(ps) <= 7, len(ps))
        ids = {c["id"] for c in d["connections"]}
        for p in ps:
            self.assertEqual(set(p), PROBLEM_KEYS)
            self.assertIn(p["connection"], ids)
            self.assertGreater(p["start_ms"], NOW - 7 * DAY - 7 * DAY)
            self.assertTrue(p["end_ms"] is None or p["end_ms"] > NOW - 7 * DAY)
            self.assertEqual(p["resolved"], p["end_ms"] is not None)
            self.assertEqual(p["duration_ms"], (p["end_ms"] or NOW) - p["start_ms"])
        starts = [p["start_ms"] for p in ps]
        self.assertEqual(starts, sorted(starts, reverse=True))
        open_ = [p for p in ps if not p["resolved"]]
        # the CAN Bridge of c3 is quiet; the Gen 2 Wall Connector (wc3) answers 404 (no_api)
        self.assertEqual(sorted(p["connection"] for p in open_), ["smo:c3", "wall_connector:wc3"])
        durs = [p["duration_ms"] for p in ps if p["resolved"]]
        self.assertLess(min(durs), HOUR)
        self.assertGreater(max(durs), HOUR)
        # a connection is in `problem` exactly while it has an open problem
        st = {c["id"]: c["status"] for c in d["connections"]}
        self.assertEqual({p["connection"] for p in open_}, {k for k, v in st.items() if v == "problem"})
        # the uptime is the share of the week outside its problems
        by = {c["id"]: c for c in d["connections"]}
        c1 = [p for p in ps if p["connection"] == "smo:c1"][0]
        self.assertAlmostEqual(by["smo:c1"]["uptime"]["week_pct"], 100 * (1 - c1["duration_ms"] / (7 * DAY)), 1)

    def test_live_moves_in_place(self):
        a = self.c.get(PATH)
        self.server.app.clock.advance(5 * 60_000)
        b = self.c.get(PATH)
        try:
            self.assertEqual([c["id"] for c in a["connections"]], [c["id"] for c in b["connections"]])
            ab = {c["id"]: c for c in a["connections"]}
            for c in b["connections"]:
                o = ab[c["id"]]
                self.assertEqual(c["status"], o["status"], c["id"])
                if o["last_ok_ms"] is not None and c["status"] == "live":
                    self.assertGreaterEqual(c["last_ok_ms"], o["last_ok_ms"], c["id"])
                self.assertEqual(c["hourly"][-1]["hour_ms"], o["hourly"][-1]["hour_ms"])
                self.assertGreaterEqual(c["hourly"][-1]["count"], o["hourly"][-1]["count"], c["id"])
                self.assertEqual(c["hourly"][:-1], o["hourly"][:-1], c["id"])
            self.assertGreater(b["connections"][0]["last_ok_ms"], a["connections"][0]["last_ok_ms"])
            open_a = [p for p in a["problems"] if not p["resolved"]][0]
            open_b = [p for p in b["problems"] if not p["resolved"]][0]
            self.assertEqual(open_b["duration_ms"] - open_a["duration_ms"], 5 * 60_000)
        finally:
            self.server.app.clock.advance(-5 * 60_000)


class Clear(ServerCase):
    """POST /api/v1/integrations/overview/{connection}/clear: a connection's counters start again from now."""

    def clear(self, cid, client=None, **kw):
        return (client or self.c).json("POST", f"{PATH}/{cid}/clear", **kw)

    def conn(self, d, cid):
        return next(c for c in d["connections"] if c["id"] == cid)

    def test_1_clearing_a_can_bridge_starts_its_counters_again_and_touches_no_other_row(self):
        before = self.c.get(PATH)
        c1 = self.conn(before, "smo:c1")
        self.assertGreater(c1["week"]["count"], 0)
        self.assertGreater(c1["day"]["count"], 0)
        d = self.clear("smo:c1")
        # the answer is the overview as GET gives it
        self.assertEqual(set(d), {"read_ms", "connections", "problems", "totals"})
        self.assertEqual(d, self.c.get(PATH))
        c1 = self.conn(d, "smo:c1")
        for p in ("day", "week"):
            self.assertEqual((c1[p]["count"], c1[p]["ok"], c1[p]["errors"], c1[p]["success_pct"], c1[p]["by_kind"],
                              c1[p]["expected"]), (0, 0, 0, None, [], 0), p)
        self.assertEqual(c1["today"]["count"], 0)
        self.assertEqual([h["count"] + h["errors"] for h in c1["hourly"]], [0] * 24)
        # nothing else changed: the other rows and the problem log (and so the uptime) are as they were
        for c in before["connections"]:
            if c["id"] != "smo:c1":
                self.assertEqual(self.conn(d, c["id"]), c, c["id"])
        self.assertEqual(d["problems"], before["problems"])
        self.assertEqual((c1["uptime"], c1["status"], c1["last_ok_ms"]),
                         (self.conn(before, "smo:c1")["uptime"], self.conn(before, "smo:c1")["status"],
                          self.conn(before, "smo:c1")["last_ok_ms"]))
        # what comes after the clear is counted: the clock moves on and the bridge sends again
        self.server.app.clock.advance(30 * 60_000)
        try:
            later = self.conn(self.c.get(PATH), "smo:c1")
            self.assertGreater(later["week"]["count"], 0)
            self.assertLess(later["week"]["count"], self.conn(before, "smo:c1")["week"]["count"])
        finally:
            self.server.app.clock.advance(-30 * 60_000)

    def test_2_it_is_audited_against_the_connection_and_its_car(self):
        self.clear("smo:c2")
        items = self.c.get("/api/v1/audit?limit=20&group=integrations")["items"]
        row = next(i for i in items if i["action"] == "connection-counters-cleared" and i["target"] == "connection:smo:c2")
        self.assertEqual(row["car"], "c2")
        self.assertEqual(row["group"], "integrations")
        self.assertIn("Cleared the counters of CAN Bridge: Maple", row["summary"])
        self.clear("tesla:ta1")
        items = self.c.get("/api/v1/audit?limit=20&group=integrations")["items"]
        row = next(i for i in items if i["action"] == "connection-counters-cleared" and i["target"] == "connection:tesla:ta1")
        self.assertIsNone(row["car"])
        self.assertNotIn("token", json.dumps(row).lower())

    def test_3_any_other_row_can_be_cleared_by_an_admin_of_every_car(self):
        self.assertGreater(self.conn(self.c.get(PATH), "mqtt")["week"]["count"], 0)
        d = self.clear("mqtt")
        m = self.conn(d, "mqtt")
        self.assertEqual((m["day"]["count"], m["week"]["count"], m["today"]["count"]), (0, 0, 0))
        self.assertEqual(self.conn(d, "release_check")["week"]["count"],
                         self.conn(self.c.get(PATH), "release_check")["week"]["count"])

    def test_4_unknown_rows_and_bodies_are_refused(self):
        self.c.error("POST", f"{PATH}/nope/clear", 404, "no_such_connection")
        self.c.error("POST", f"{PATH}/smo:c99/clear", 404, "no_such_connection")
        self.c.error("POST", f"{PATH}/smo:c1/clear", 400, "bad_input", {"all": True})
        self.c.error("POST", f"{PATH}/smo:c1/clear", 403, "csrf", csrf=False)
        self.assertEqual(self.c.request("GET", f"{PATH}/smo:c1/clear")[0], 405)

    def test_5_an_admin_of_some_cars_clears_only_their_own_can_bridges(self):
        # (the tests of this class share one server and their clears stay: read the rows as they are now)
        before = self.c.get(PATH)
        a = self.limited_admin("fleet", ("c1",))
        d = self.clear("smo:c1", client=a)
        self.assertEqual({c["id"] for c in d["connections"]}, {"smo:c1", "release_check"})
        self.assertEqual(self.conn(d, "smo:c1")["week"]["count"], 0)
        # another car's bridge, and rows they are not told of, answer as rows that do not exist
        missing = a.error("POST", f"{PATH}/nope/clear", 404, "no_such_connection")[0]
        for cid in ("smo:c2", "tesla:ta1", "mqtt", "wall_connector:wc1"):
            self.assertEqual(a.error("POST", f"{PATH}/{cid}/clear", 404, "no_such_connection")[0], missing, cid)
        # the release check they see, but it is about no car of theirs
        a.error("POST", f"{PATH}/release_check/clear", 403, "not_allowed")
        # and nothing of the other rows changed (smo:c2 and the others are as they were, whatever earlier tests cleared)
        after = self.c.get(PATH)
        for c in before["connections"]:
            if c["id"] != "smo:c1":
                self.assertEqual(self.conn(after, c["id"]), c, c["id"])
        # their own audit view has the entry (it names their car); the other cars' entries are not in it
        mine = [i for i in a.get("/api/v1/audit?limit=100")["items"] if i["action"] == "connection-counters-cleared"]
        self.assertEqual({i["target"] for i in mine}, {"connection:smo:c1"})


class WatchRefused(ServerCase):
    server_args = {"role": "watch"}

    def test_watch_gets_403(self):
        self.c.error("GET", PATH, 403, "not_allowed")
        self.c.error("GET", "/api/v1/integrations/tesla", 403, "not_allowed")
        self.c.error("POST", f"{PATH}/smo:c1/clear", 403, "not_allowed")


class LargeFleet(ServerCase):
    server_args = {"cars": 500}

    def test_capped_rows_honest_totals(self):
        d = self.c.get(PATH)
        smo = [c for c in d["connections"] if c["kind"] == "smo"]
        self.assertEqual(len(smo), 50)
        self.assertEqual(smo[0]["id"], "smo:c1")
        others = len(d["connections"]) - len(smo)
        # 500 cars with the sold one among them: 499 CAN Bridges
        self.assertEqual(sum(d["totals"].values()), 499 + others)


class Determinism(unittest.TestCase):
    def answer(self, **kw):
        r = Running(**kw)
        try:
            st, _hd, raw = r.client().request("GET", PATH)
            self.assertEqual(st, 200)
            return raw
        finally:
            r.close()

    def test_same_seed_same_answer(self):
        a, b = self.answer(seed=7), self.answer(seed=7)
        self.assertEqual(a, b)
        c = self.answer(seed=8)
        self.assertNotEqual(json.loads(a)["connections"][8]["hourly"], json.loads(c)["connections"][8]["hourly"])


if __name__ == "__main__":
    unittest.main()
