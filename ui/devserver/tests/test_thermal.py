"""The Thermal page's readings (`GET /api/v1/cars/{car}/thermal`)."""

from __future__ import annotations

import unittest

from mockapi.live import THERMAL_KEYS

from .helpers import ServerCase


class Thermal(ServerCase):
    def read(self, car):
        b = self.c.get(f"/api/v1/cars/{car}/thermal")
        self.assertEqual(set(b), {"at_ms", "live", "values"})
        self.assertEqual(set(b["live"]), {"state", "age_ms"})
        self.assertIn(b["live"]["state"], ("live", "stopped", "hidden"))
        self.assertEqual(set(b["values"]), set(THERMAL_KEYS))
        for k, w in b["values"].items():
            if w is not None:
                self.assertEqual(set(w), {"value", "at_ms"}, k)
        return b

    def test_a_driving_car(self):
        b = self.read("c1")
        v = b["values"]
        self.assertEqual((v["octovalve_deg"]["value"], v["heat_pump_mode"]["value"]), (95, "cabin_heat"))
        self.assertGreater(v["discharge_kpa"]["value"], v["suction_kpa"]["value"])
        self.assertTrue(all(v.values()), v)
        self.assertIs(v["compressor_on"]["value"], True)
        # cabin heat: both cabin condensers and the chiller, nothing else
        self.assertEqual([k for k in THERMAL_KEYS if k.endswith("_pct") and v[k]["value"] > 0], ["chiller_pct", "cabin_left_pct", "cabin_right_pct"])
        self.assertGreater(v["fan_rpm"]["value"], 0)
        self.assertIs(v["lcc_solenoid"]["value"], False)
        self.assertIs(v["coolant_ok"]["value"], True)
        self.assertGreater(v["autopilot_c"]["value"], v["infotainment_c"]["value"])
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual(v["powertrain_inlet_c"]["value"], n["powertrain_inlet_c"]["value"])
        self.assertEqual(b["live"], {"state": "stopped", "age_ms": None})

    def test_a_car_that_sends_none(self):
        self.assertEqual([k for k in ("compressor_rpm", "octovalve_deg", "suction_kpa") if self.read("c3")["values"][k]], [])

    def test_unknown_car(self):
        self.c.error("GET", "/api/v1/cars/c99/thermal", 404, "no_such_car")


class Live(ServerCase):
    server_args = {"live_now": "live"}

    def test_the_live_view(self):
        b = self.c.get("/api/v1/cars/c1/thermal")
        self.assertEqual(b["live"]["state"], "live")
        self.assertLess(b["live"]["age_ms"], 1000)


class Asleep(ServerCase):
    server_args = {"now_scene": "asleep"}

    def test_old_readings_are_none(self):
        v = self.c.get("/api/v1/cars/c1/thermal")["values"]
        self.assertIsNone(v["compressor_rpm"])
        self.assertIsNone(v["rear_inverter_c"])


if __name__ == "__main__":
    unittest.main()
