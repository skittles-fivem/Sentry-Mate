"""The mock of "Ready to drive" (docs/ui-api.md, "Car control: ready by a time"): who may see and change the plans, what is
checked, and what a plan shows. That its fields are the server's: crates/web/tests/car_ready.rs has the same list."""

from __future__ import annotations

from .helpers import ServerCase

R = "/api/v1/cars/c1/control/ready"
PLAN = {"minute": 420, "pct": 90, "back_pct": 80, "days": 62}
FIELDS = """at_ms back_pct by days heat heat_ms heat_to_dc heat_warm heat_why heat_why_not heating id last may_edit minute on once pct phase ready_ms start_ms
takes_from takes_kw takes_min why why_not you""".split()


class Ready(ServerCase):
    server_args = {"control": "ok", "schedules": "ready"}

    def setUp(self):
        self.c.json("POST", "/__dev/ready", {"clear": True, "set_times": True})

    def test_a_plan_from_start_to_end(self):
        self.assertEqual(self.c.get(R)["items"], [])
        i = self.c.json("POST", R, {**PLAN, "heat": True}, expect=201)["id"]
        d = self.c.get(R)
        p = d["items"][0]
        self.assertEqual(sorted(p), FIELDS)
        self.assertEqual((d["level"], d["why_not"], d["may_heat"], p["phase"], p["you"]), ("edit", None, True, "waiting", True))
        self.assertLess(p["start_ms"], p["ready_ms"])
        self.assertEqual(p["ready_ms"] - p["heat_ms"], 45 * 60_000)
        self.c.json("PUT", f"{R}/{i}", {**PLAN, "on": False})
        self.assertEqual((self.c.get(R)["items"][0]["phase"], self.c.get(R)["items"][0]["heat"]), ("off", False))
        self.c.json("POST", "/__dev/ready", {"set_times": False})
        self.assertEqual(self.c.get(R)["why_not"], "set_times_off")
        self.assertEqual(self.c.json("DELETE", f"{R}/{i}"), {"id": i, "removed": True})
        self.c.error("DELETE", f"{R}/{i}", 404, "not_found")

    def test_what_is_checked(self):
        for status, code, b in ((400, "bad_input", {**PLAN, "pct": 49}), (400, "bad_input", {**PLAN, "more": 1}),
                                (400, "bad_input", {"pct": 90, "back_pct": 80}), (400, "bad_input", {**PLAN, "heat_to_dc": 490}), (422, "invalid", {**PLAN, "days": 0}),
                                (422, "invalid", {**PLAN, "back_pct": 90})):
            self.c.error("POST", R, status, code, body=b)
        self.c.error("GET", "/api/v1/cars/c999/control/ready", 404, "no_such_car")
