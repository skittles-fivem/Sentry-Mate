"""Time series and signals."""

from __future__ import annotations

from .helpers import NOW, ServerCase

NAMED = {"gear", "sentry_mode", "charge_status", "bms_state"}

STATES = {"driving", "charging", "parked", "asleep", "unknown"}


class Series(ServerCase):
    def test_columns(self):
        d = self.c.get(f"/api/v1/cars/c1/series?fields=soc_pct,speed_kph,lat,lon&from_ms={NOW - 86_400_000}"
                       f"&max_points=500")
        n = len(d["t_ms"])
        self.assertGreater(n, 100)
        self.assertLessEqual(n, 501)
        self.assertEqual(len(d["coverage_pct"]), n)
        self.assertEqual(len(d["state"]), n)
        self.assertTrue(set(d["state"]) <= STATES)
        for k, col in d["values"].items():
            self.assertEqual(len(col), n, k)
        self.assertIn("speed_kph.max", d["values"])  # downsampling keeps the extremes
        self.assertNotIn("lat.max", d["values"])
        steps = {b - a for a, b in zip(d["t_ms"], d["t_ms"][1:])}
        self.assertEqual(steps, {d["bucket_ms"]})
        # nulls where the car slept (no samples), and the state column says so
        asleep_nulls = [i for i, s in enumerate(d["state"]) if s == "asleep" and d["values"]["soc_pct"][i] is None]
        self.assertTrue(asleep_nulls)

    def test_a_drives_own_span(self):
        rows = self.c.get("/api/v1/cars/c1/drives?limit=50")["items"]
        d = next(x for x in rows if x["end_ms"] is not None)
        q = "/api/v1/cars/c1/series?fields=speed_kph,soc_pct&max_points=3600"
        self.assertEqual(self.c.get(f"{q}&drive={d['id']}"),
                         self.c.get(f"{q}&from_ms={d['start_ms']}&to_ms={d['end_ms'] + 1000}"))
        self.c.get(f"{q}&drive=123", expect=404)
        self.c.get(f"{q}&drive={d['id']}&from_ms={d['start_ms']}", expect=400)

    def test_pack_voltage_and_current_are_the_bms_readings_signed_into_the_pack(self):
        d = self.c.get(f"/api/v1/cars/c2/series?fields=pack_v,pack_a,power_kw&from_ms={NOW - 3 * 86_400_000}"
                       f"&max_points=400")
        vals = d["values"]
        self.assertIn("pack_v.min", vals)
        self.assertIn("pack_a.max", vals)
        volts = [x for x in vals["pack_v"] if x is not None]
        self.assertTrue(volts)
        self.assertTrue(all(300 <= x <= 420 for x in volts), volts)
        out = 0
        for a, p in zip(vals["pack_a"], vals["power_kw"]):
            if a is None or p is None:
                continue
            if p > 2:  # power out of the pack (driving): the current is out of it, below 0
                self.assertLess(a, 0)
                out += 1
            elif p < -2:  # power into it (charging): above 0
                self.assertGreater(a, 0)
        self.assertGreater(out, 0)
        self.assertEqual({x["kind"] for x in d["value_sources"]["pack_v"]}, {"smo"})
        # the BMS's readings are on CAN only: imported history has none
        e = self.c.get(f"/api/v1/cars/c3/series?fields=pack_v,pack_a&from_ms={NOW - 700 * 86_400_000}"
                       f"&to_ms={NOW - 600 * 86_400_000}&source=teslamate&max_points=100")
        self.assertTrue(all(v is None for v in e["values"]["pack_v"] + e["values"]["pack_a"]))

    def test_extremes_survive_any_bucket(self):
        drives = self.c.get(f"/api/v1/cars/c1/drives?from_ms={NOW - 10 * 86_400_000}&limit=500")["items"]
        top = max((x for x in drives if x["end_ms"]), key=lambda x: x["speed_max_kph"])
        for mp in (20, 200, 5000):
            d = self.c.get(f"/api/v1/cars/c1/series?fields=speed_kph&from_ms={NOW - 10 * 86_400_000}"
                           f"&max_points={mp}&agg=max")
            best = max(v for v in d["values"]["speed_kph"] if v is not None)
            self.assertAlmostEqual(best, top["speed_max_kph"], delta=0.2, msg=f"max_points={mp}")

    def test_aggs(self):
        d = self.c.get(f"/api/v1/cars/c2/series?fields=power_kw&from_ms={NOW - 3_600_000}&agg=min,mean,max")
        vals = d["values"]
        self.assertEqual(set(vals), {"power_kw", "power_kw.min", "power_kw.mean", "power_kw.max"})
        for lo, mid, hi in zip(vals["power_kw.min"], vals["power_kw.mean"], vals["power_kw.max"]):
            if mid is not None:
                self.assertLessEqual(lo, mid + 1e-9)
                self.assertLessEqual(mid, hi + 1e-9)
        self.c.error("GET", "/api/v1/cars/c1/series?fields=warp_factor", 400, "bad_input")
        self.c.error("GET", "/api/v1/cars/c1/series?agg=median", 400, "bad_input")

    def test_teslamate_source(self):
        d = self.c.get(f"/api/v1/cars/c3/series?fields=soc_pct&from_ms={NOW - 700 * 86_400_000}"
                       f"&to_ms={NOW - 600 * 86_400_000}&source=teslamate&max_points=100")
        self.assertTrue(any(v is not None for v in d["values"]["soc_pct"]))
        e = self.c.get(f"/api/v1/cars/c3/series?fields=soc_pct&from_ms={NOW - 700 * 86_400_000}"
                       f"&to_ms={NOW - 600 * 86_400_000}&source=can&max_points=100")
        self.assertTrue(all(v is None for v in e["values"]["soc_pct"]))

    def test_signals(self):
        d = self.c.get("/api/v1/cars/c1/signals/latest?limit=100")
        names = {x["series"] for x in d["items"]}
        self.assertIn("vehicle_speed", names)
        for x in d["items"]:
            self.assertEqual(set(x), {"series", "message_id", "bus", "value", "unit", "value_name", "comment", "at_ms", "has_series", "available", "kind"})
            self.assertTrue(x["has_series"])
            self.assertIs(x["available"], True)
            self.assertEqual(x["kind"], "named" if x["series"] in NAMED else "number", x["series"])
            self.assertTrue(x["message_id"].startswith("0x"))
        gear = next(x for x in d["items"] if x["series"] == "gear")
        self.assertEqual(gear["value_name"], "D")
        s = self.c.get("/api/v1/cars/c1/signals/latest?search=tpms")
        self.assertEqual(len(s["items"]), 4)
        cols = self.c.get(f"/api/v1/cars/c1/signals?series=vehicle_speed,soc_display&from_ms={NOW - 600_000}")
        self.assertEqual(set(cols["values"]), {"vehicle_speed", "soc_display"})
        self.assertEqual(cols["units"]["vehicle_speed"], "km/h")
        self.assertEqual(len(cols["t_ms"]), len(cols["values"]["vehicle_speed"]))

    def test_signals_come_in_one_large_page(self):
        path = "/api/v1/cars/c1/signals/latest"
        d = self.c.get(path + "?limit=5000")
        self.assertIsNone(d["next"])
        self.assertEqual([x["series"] for x in d["items"]], [x["series"] for x in self.walk(path, limit=7)])
        for p in (path + "?limit=5001", path + "?limit=0", "/api/v1/cars/c1/timeline?limit=501"):
            e, _ = self.c.error("GET", p, 400, "bad_input")
            self.assertIn("limit", e["fields"])

    def test_signals_numbers_have_min_and_max(self):
        d = self.c.get(f"/api/v1/cars/c1/signals?series=pack_power,soc_display&from_ms={NOW - 6 * 3_600_000}&max_points=100")
        self.assertEqual(d["kinds"], {"pack_power": "number", "soc_display": "number"})
        n = len(d["t_ms"])
        self.assertLessEqual(n, 101)
        for s in d["series"]:
            self.assertEqual(len(d["min"][s]), n)
            self.assertEqual(len(d["max"][s]), n)
            for lo, mid, hi in zip(d["min"][s], d["values"][s], d["max"][s]):
                self.assertEqual(mid is None, lo is None)
                if mid is not None:
                    self.assertLessEqual(lo, mid + 1e-6)
                    self.assertLessEqual(mid, hi + 1e-6)
        self.assertEqual(d["changes"], {})
        self.assertEqual(d["value_names"], {})

    def test_signals_named_have_changes(self):
        day = f"from_ms={NOW - 86_400_000}"
        d = self.c.get(f"/api/v1/cars/c1/signals?series=bms_state,pack_power&{day}&max_points=300")
        self.assertEqual(d["kinds"], {"bms_state": "named", "pack_power": "number"})
        self.assertNotIn("bms_state", d["min"])
        self.assertNotIn("pack_power", d["changes"])
        self.assertEqual(d["value_names"]["bms_state"]["3"], "CHARGE")
        self.assertEqual(len(d["value_names"]["bms_state"]), 11)
        ch = d["changes"]["bms_state"]
        self.assertGreater(len(ch), 3)
        self.assertEqual([c["t_ms"] for c in ch], sorted(c["t_ms"] for c in ch))
        for c in ch:
            self.assertEqual(set(c), {"t_ms", "value", "name"})
            self.assertEqual(c["value"] is None, c["name"] is None)
            if c["value"] is not None:
                self.assertEqual(c["name"], d["value_names"]["bms_state"][str(c["value"])])
        self.assertIsNone(ch[-1]["value"])  # what was read ends
        for a, b in zip(ch, ch[1:]):
            self.assertNotEqual(a["value"], b["value"])
        raw = {c["value"] for c in ch if c["value"] is not None}
        self.assertTrue(raw <= {0, 1, 2, 3})
        self.assertEqual(len(d["values"]["bms_state"]), len(d["t_ms"]))
        # a named series is no longer refused
        self.c.get(f"/api/v1/cars/c1/signals?series=gear,sentry_mode,charge_status&{day}")

    def test_signals_named_are_thinned_by_bucket(self):
        day = f"from_ms={NOW - 3 * 86_400_000}"
        fine = self.c.get(f"/api/v1/cars/c2/signals?series=bms_state&{day}&max_points=20000")
        coarse = self.c.get(f"/api/v1/cars/c2/signals?series=bms_state&{day}&max_points=6")
        self.assertFalse(fine["thinned"]["bms_state"])
        self.assertTrue(coarse["thinned"]["bms_state"])
        self.assertLessEqual(len(coarse["changes"]["bms_state"]), len(coarse["t_ms"]))
        self.assertLess(len(coarse["changes"]["bms_state"]), len(fine["changes"]["bms_state"]))

    def test_signals_are_the_same_every_time(self):
        q = f"/api/v1/cars/c1/signals?series=bms_state,charge_status,pack_power&from_ms={NOW - 86_400_000}&max_points=200"
        self.assertEqual(self.c.get(q), self.c.get(q))

    def test_charge_power_is_a_series_field(self):
        charges = self.c.get(f"/api/v1/cars/c1/charges?from_ms={NOW - 10 * 86_400_000}&limit=5")["items"]
        ch = next(x for x in charges if x["end_ms"])
        d = self.c.get(f"/api/v1/cars/c1/series?fields=charge_power_kw,power_kw&from_ms={ch['start_ms']}&to_ms={ch['end_ms']}&max_points=60")
        got = [v for v in d["values"]["charge_power_kw"] if v is not None]
        self.assertTrue(got)
        self.assertGreater(max(got), 1)
        self.assertTrue(all(v >= 0 for v in got))
