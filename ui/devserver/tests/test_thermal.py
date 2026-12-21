"""The Thermal page's readings (`GET /api/v1/cars/{car}/thermal`)."""

from __future__ import annotations

import json
import os
import time
import unittest

from mockapi.live import THERMAL_KEYS

from .helpers import ServerCase
from .test_live import read_events

# the names the real server answers with, held to by its own tests too (crates/web/tests/thermal_live.rs, crates/engine)
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "thermal_shape.json"), encoding="utf-8") as f:
    SHAPE = json.load(f)
KINDS = {"number": (int, float), "switch": (bool,), "word": (str,)}


class Thermal(ServerCase):
    def read(self, car):
        b = self.c.get(f"/api/v1/cars/{car}/thermal")
        self.assertEqual(set(b), set(SHAPE["thermal"]))
        self.assertIsNone(b["seq"], "only watch=1 has a number")
        self.assertEqual(set(b["live"]), set(SHAPE["live"]))
        self.assertIn(b["live"]["state"], ("live", "stopped", "hidden"))
        self.assertEqual(set(b["values"]), set(SHAPE["values"]))
        for k, w in b["values"].items():
            if w is not None:
                self.assertEqual(set(w), set(SHAPE["reading"]), k)
                self.assertIn(type(w["value"]), KINDS[SHAPE["values"][k]], k)
                self.assertIs(w["live"], b["live"]["state"] == "live", k)
        return b

    def test_a_driving_car(self):
        b = self.read("c1")
        v = b["values"]
        self.assertEqual((v["octovalve_deg"]["value"], v["heat_pump_mode"]["value"]), (95, "cabin_heat"))
        self.assertGreater(v["discharge_kpa"]["value"], v["suction_kpa"]["value"])
        self.assertEqual(len(v), 47)
        self.assertTrue(all(v.values()), v)
        self.assertTrue(v["rear_oil_sure"]["value"] and v["front_oil_sure"]["value"] and v["washer_fluid_ok"]["value"])
        self.assertIs(v["compressor_on"]["value"], True)
        # cabin heat: both cabin condensers and the chiller, nothing else
        self.assertEqual([k for k in THERMAL_KEYS if k.endswith("_pct") and v[k]["value"] > 0], ["chiller_pct", "cabin_left_pct", "cabin_right_pct"])
        self.assertGreater(v["fan_rpm"]["value"], 0)
        self.assertIs(v["lcc_solenoid"]["value"], False)
        self.assertIs(v["coolant_ok"]["value"], True)
        self.assertGreater(v["autopilot_c"]["value"], v["infotainment_c"]["value"])
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual(v["powertrain_inlet_c"]["value"], n["powertrain_inlet_c"]["value"])
        self.assertEqual(b["live"], {"state": "stopped", "age_ms": None, "asleep": []})

    def test_a_car_that_sends_none(self):
        self.assertEqual([k for k in ("compressor_rpm", "octovalve_deg", "suction_kpa") if self.read("c3")["values"][k]], [])

    def test_one_motor_its_oil_not_sure_yet_and_low_washer_fluid(self):
        v = self.read("c2")["values"]
        self.assertEqual([k for k in THERMAL_KEYS if k.startswith("front_oil") and v[k]], [])
        self.assertIs(v["rear_oil_sure"]["value"], False)
        self.assertEqual([v[k]["value"] for k in ("coolant_ok", "brake_fluid_ok", "washer_fluid_ok")], [True, True, False])

    def test_the_cabins_air(self):
        keys = ("climate_on", "cabin_air", "cabin_fan_level", "defrost")
        of = lambda car: [self.read(car)["values"][k] for k in keys]
        self.assertEqual([w["value"] for w in of("c1")], [True, "vents_floor", 4, "off"])
        self.assertEqual([w["value"] for w in of("c2")], [False, "none", 0, "off"], "the climate is off")
        self.assertEqual(of("c3"), [None] * 4)

    def test_the_cells_of_a_lithium_12_v_battery(self):
        n = self.c.get("/api/v1/cars/c1/now")
        c = n["lv_cells"]
        self.assertEqual(set(c), set(SHAPE["lv_cells"]))
        self.assertEqual(len(c["v"]), 4)
        self.assertAlmostEqual(sum(c["v"]), n["lv_v"]["value"], delta=0.1)
        self.assertEqual([self.c.get(f"/api/v1/cars/{x}/now")["lv_cells"] for x in ("c2", "c3")], [None, None])

    def test_unknown_car(self):
        self.c.error("GET", "/api/v1/cars/c1/thermal?watch=2", 400, "bad_input")
        self.c.error("GET", "/api/v1/cars/c99/thermal", 404, "no_such_car")


class Live(ServerCase):
    server_args = {"live_now": "live"}

    def test_the_live_view(self):
        b = self.c.get("/api/v1/cars/c1/thermal")
        self.assertEqual(b["live"]["state"], "live")
        self.assertLess(b["live"]["age_ms"], 1000)

    def dev(self, **body):
        self.c.json("POST", "/__dev/thermal", {"car": "c1", **body}, csrf=False)

    def events(self, seconds, during=None):
        """The `thermal` events of a stream open for so long; `during` runs a little after it opened."""
        import threading
        t = threading.Timer(0.7, during) if during else None
        if t:
            t.start()
        out = read_events(self.server.port, self.c.cookie, lambda ev: False, seconds=seconds)
        if t:
            t.join()
        return [e["data"] for e in out if e["event"] == "thermal"]

    def test_changes_are_pushed_to_a_session_that_watches(self):
        self.c.get("/api/v1/me")
        self.dev(forget=True)
        self.assertEqual(self.events(1.5, lambda: self.dev(values={"fan_rpm": 900})), [], "nobody watches")
        first = self.c.get("/api/v1/cars/c1/thermal?watch=1")
        got = self.events(2.5, lambda: self.dev(values={"fan_rpm": 1500, "dcdc_c": None}))
        self.assertTrue(got)
        seq, state = first["seq"], dict(first["values"])
        for d in got:
            self.assertEqual(set(d), set(SHAPE["event"]))
            self.assertEqual(set(d["live"]), set(SHAPE["live"]))
            self.assertLessEqual(set(d["values"]), set(SHAPE["values"]))
            self.assertEqual((d["car"], d["prev"]), ("c1", seq))
            self.assertGreater(d["seq"], seq)
            seq = d["seq"]
            state.update(d["values"])
        self.assertEqual((state["fan_rpm"]["value"], state["dcdc_c"]), (1500, None))
        # (the clock stands still here: the next read is the same state)
        now = self.c.get("/api/v1/cars/c1/thermal?watch=1")
        self.assertEqual((now["seq"], now["values"]), (seq, state))
        # an event that gets lost leaves a hole in the numbers
        self.dev(values={"fan_rpm": 1600}, drop=1)
        time.sleep(0.1)
        self.assertEqual(self.c.get("/api/v1/cars/c1/thermal?watch=1")["values"]["fan_rpm"]["value"], 1600)
        self.assertEqual(now["live"]["asleep"], [])
        self.dev(values={"autopilot_c": None})
        self.assertEqual(self.c.get("/api/v1/cars/c1/thermal")["live"]["asleep"], ["autopilot_c"])
        self.dev(live="stopped")
        b = self.c.get("/api/v1/cars/c1/thermal")
        self.assertEqual(b["live"], {"state": "stopped", "age_ms": None, "asleep": []})
        self.assertFalse(any(w["live"] for w in b["values"].values() if w))
        self.dev(live="live")


class Asleep(ServerCase):
    server_args = {"now_scene": "asleep"}

    def test_old_readings_are_none(self):
        v = self.c.get("/api/v1/cars/c1/thermal")["values"]
        self.assertIsNone(v["compressor_rpm"])
        self.assertIsNone(v["rear_inverter_c"])


if __name__ == "__main__":
    unittest.main()
