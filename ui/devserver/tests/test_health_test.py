"""The battery health test of `--health-test ongoing`: /battery, the Now flag, the timeline, the capacity and the PUT."""

from __future__ import annotations

import unittest

from .helpers import ServerCase


class HealthTest(ServerCase):
    server_args = {"health_test": "ongoing"}

    def test_going_on_with_can_silent(self):
        b = self.c.get("/api/v1/cars/c1/battery")
        t = b["current_test"]
        self.assertEqual((t["phase"], t["outcome"]), ("discharge", "ongoing"))
        self.assertIsNotNone(t["can_silent_since_ms"])
        flag = self.c.get("/api/v1/cars/c1/now")["flags"]["battery_health_test"]
        self.assertEqual(flag["value"]["phase"], "discharge")
        self.assertIsNone(flag["value"]["load_kw"])  # CAN is silent: no live load
        self.assertEqual(flag["value"]["can_silent_since_ms"], t["can_silent_since_ms"])

    def test_past_test_timeline_capacity_and_put(self):
        tests = self.c.get("/api/v1/cars/c2/battery")["health_tests"]
        self.assertEqual(len(tests), 2)
        t = tests[0]
        self.assertEqual(t["outcome"], "done")
        self.assertLess(t["nfp_after_kwh"], t["nfp_before_kwh"])
        rows = self.walk("/api/v1/cars/c2/timeline?kinds=health_test,charge")
        row = next(r for r in rows if r["id"] == f"health_test:{t['start_ms']}")
        self.assertEqual([s["kind"] for s in row["flags"]["segments"]], ["discharge", "charge"])
        self.assertTrue(any((r.get("flags") or {}).get("health_test") == t["id"] for r in rows if r["kind"] == "charge"))
        cap = self.c.get("/api/v1/cars/c2/battery/capacity?limit=500")["items"]
        self.assertTrue(any(x["method"] == "health_test" and x["charge"] == t["id"] for x in cap))
        got = self.c.json("PUT", f"/api/v1/cars/c2/battery/health-tests/{t['id']}", {"service_health_pct": 90.44})
        self.assertEqual(got["service_health_pct"], 90.4)
        self.c.error("PUT", f"/api/v1/cars/c2/battery/health-tests/{t['id']}", 422, "invalid", {"service_health_pct": 101})
        self.c.error("PUT", "/api/v1/cars/c2/battery/health-tests/1", 404, "no_such_health_test", {"service_health_pct": 90})

    def test_series_fields(self):
        t = self.c.get("/api/v1/cars/c2/battery")["health_tests"][0]
        s = self.c.get(f"/api/v1/cars/c2/series?fields=bms_state,full_pack_kwh,ptc_kw&from_ms={t['start_ms']}&to_ms={t['end_ms']}&max_points=40")
        self.assertIn(2, s["values"]["bms_state"])
        self.assertIn(3, s["values"]["bms_state"])


if __name__ == "__main__":
    unittest.main()
