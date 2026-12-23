"""Live values and server-sent events."""

from __future__ import annotations

import http.client
import json
import time
import unittest
from types import SimpleNamespace

from mockapi import live
from mockapi.events import diff
from mockapi.util import MIN

from .helpers import NOW, ServerCase

VALUES = ["speed_kph", "power_kw", "soc_pct", "soc_bms_pct", "usable_soc_pct", "range_km", "ideal_range_km",
          "est_range_km", "energy_remaining_kwh", "odometer_km", "outside_c", "cabin_c", "battery_c",
          "battery_inlet_c", "powertrain_inlet_c", "rear_motor_kw", "front_motor_kw", "rear_motor_c",
          "front_motor_c", "rear_magnet_c", "front_magnet_c", "rear_inverter_c", "front_inverter_c", "charge_pin1_c",
          "charge_pin2_c", "charge_pin3_c", "lv_dcdc_a", "lv_dcdc_v", "lv_battery_a", "set_speed_kph", "speed_limit_kph",
          "setpoint_left_c", "setpoint_right_c", "lv_v", "pack_v", "pack_a", "gear"]
FLAGS = ["sentry", "sentry_event_guess", "service_mode", "service_mode_plus", "user_present", "keep_climate", "climate",
         "battery_preconditioning", "keep_warm", "accessory_power", "power_state", "parking_brake", "tow_mode",
         "trailer", "lights", "turn_left", "turn_right", "reduced_range", "trunk", "frunk", "charge_port_open", "display_on"]
CHARGE = ["status", "plugged", "kind", "power_kw", "volts_v", "amps_a", "phases", "pilot_a", "limit_source",
          "added_kwh", "limit_pct", "to_full_kwh", "to_full_min"]
CHARGE_PLAIN = ["finish_ms", "charge_id", "target_pct", "to_full_kwh_basis", "to_full_basis"]


class Now(ServerCase):
    def check_shape(self, n):
        for k in ("state", "since_ms", "here_since_ms", "received_ms", "smo_received_ms", "delay_s", "buses", "driving", "time_zone", "flags", "charge",
                  "location", "tyres_kpa", "tyres_slots_mapped", "tyre_recommended_kpa", "drive", "awake_reasons",
                  "software", "est_basis"):
            self.assertIn(k, n)
        for k in VALUES:
            self.assertIn(k, n)
            self.assertWrapped(n[k], k)
        for k in FLAGS:
            self.assertWrapped(n["flags"][k], k)
        for k in ("fl", "fr", "rl", "rr"):
            self.assertWrapped(n["flags"]["doors"][k])
        for k in CHARGE:
            self.assertWrapped(n["charge"][k], k)
        for k in CHARGE_PLAIN:
            self.assertIn(k, n["charge"])
        for k in ("lat", "lon", "accuracy_m", "elevation_m", "heading_deg"):
            self.assertWrapped(n["location"][k], k)
        # the tyres' temperatures: four wrapped values in the order of `tyres_kpa`, or null with no sensors
        self.assertIn("tyres_c", n)
        if n["tyres_c"] is not None:
            self.assertEqual(len(n["tyres_c"]), 4)
            for w in n["tyres_c"]:
                self.assertWrapped(w, "tyres_c")
        self.assertEqual(set(n["software"]), {"version", "version_source", "version_since_ms", "changed_since_ms"})
        self.assertEqual([b["bus"] for b in n["buses"]], ["vehicle", "chassis"])

    def test_c1_is_driving(self):
        n = self.c.get("/api/v1/cars/c1/now")
        self.check_shape(n)
        self.assertEqual(n["state"], "driving")
        self.assertTrue(n["driving"])
        self.assertGreater(n["speed_kph"]["value"], 0)
        self.assertEqual(n["gear"]["value"], "D")
        self.assertIsNotNone(n["drive"]["drive_id"])
        self.assertGreater(n["drive"]["distance_km"], 0)
        self.assertLess(NOW - n["at_ms"], 120_000)  # about a minute late
        self.assertGreater(n["delay_s"], 30)
        # the battery's coolant inlet: CAN only, a little under the pack while driving
        self.assertAlmostEqual(n["battery_inlet_c"]["value"], n["battery_c"]["value"] - 1.5, places=1)
        # the drive units, the 12 V system and the speeds (CAN only), as Sentry Six Manager's plugin shows them
        self.assertGreater(n["rear_motor_c"]["value"], n["outside_c"]["value"])
        self.assertEqual((n["set_speed_kph"]["value"], n["speed_limit_kph"]["value"]), (105.0, 100.0))
        # the magnets and the inverters run under the stators; the port's door is closed, so no pin temperatures
        for k in ("rear", "front"):
            self.assertLess(n[f"{k}_magnet_c"]["value"], n[f"{k}_motor_c"]["value"], k)
            self.assertLess(n[f"{k}_inverter_c"]["value"], n[f"{k}_motor_c"]["value"], k)
        self.assertEqual([n[f"charge_pin{i}_c"] for i in (1, 2, 3)], [None, None, None])
        # the tyres' temperatures in wheel order (mapped), the rear ones warmer
        wheels = [w["value"] for w in n["tyres_c"]]
        self.assertEqual(wheels, sorted(wheels))
        self.assertGreater(wheels[0], n["outside_c"]["value"])
        self.assertEqual(len(n["tyres_kpa"]), 4)
        self.assertEqual(n["tyre_recommended_kpa"]["value"], 290)
        d = self.c.get(f"/api/v1/cars/c1/drives/{n['drive']['drive_id']}")
        self.assertTrue(d["flags"]["in_progress"])
        self.assertIsNone(d["end_ms"])

    def test_c2_is_charging(self):
        n = self.c.get("/api/v1/cars/c2/now")
        self.check_shape(n)
        ch = n["charge"]
        self.assertEqual(n["state"], "charging")
        self.assertEqual(ch["status"]["value"], "charging")
        self.assertEqual(ch["kind"]["value"], "ac")
        self.assertGreater(ch["power_kw"]["value"], 3)
        self.assertGreater(ch["to_full_min"]["value"], 10)
        self.assertGreater(ch["finish_ms"], NOW)
        # the figures a charging car shows, each with where it comes from
        self.assertGreater(ch["added_kwh"]["value"], 0)
        self.assertGreater(ch["to_full_kwh"]["value"], 0)
        self.assertEqual(ch["target_pct"], ch["limit_pct"]["value"])
        self.assertIn(ch["to_full_basis"], ("car", "learned", "power"))
        self.assertIn(ch["to_full_kwh_basis"], ("can", "limit"))
        self.assertLess(n["power_kw"]["value"], 0)  # into the pack
        self.assertIn("charging", n["awake_reasons"])
        c = self.c.get(f"/api/v1/cars/c2/charges/{ch['charge_id']}")
        self.assertTrue(c["flags"]["in_progress"])
        # the charge port's pins are sent while it charges; c2's sensors are not mapped, so its tyre temperatures
        # are in the car's slot order (the rear right, the front left, the rear left, the front right)
        self.assertEqual([n[f"charge_pin{i}_c"]["value"] for i in (1, 2, 3)], [24.2, 23.4, 25.1])
        self.assertFalse(n["tyres_slots_mapped"])
        t = [w["value"] for w in n["tyres_c"]]
        self.assertTrue(t[1] <= t[3] <= t[2] <= t[0], t)

    def test_c2_placard_wheel_size(self):
        # the door placard's for a size taken from the factory tyre: a guess, until an admin types the size
        n = self.c.get("/api/v1/cars/c2/now")
        self.assertEqual((n["tyre_recommended_source"], n["tyre_recommended_wheel_in"]), ("placard", 18))
        self.assertEqual((n["tyre_recommended_wheel_from"], n["tyre_recommended_wheel_guess"]), ("can", True))
        car = self.c.get("/api/v1/cars/c2")
        self.c.json("PATCH", "/api/v1/cars/c2", {"version": car["version"], "config": {"wheel_in": 19}})
        n = self.c.get("/api/v1/cars/c2/now")
        self.assertEqual(n["tyre_recommended_wheel_in"], 19)
        self.assertEqual((n["tyre_recommended_wheel_from"], n["tyre_recommended_wheel_guess"]), ("owner", False))
        car = self.c.get("/api/v1/cars/c2")
        self.c.json("PATCH", "/api/v1/cars/c2", {"version": car["version"], "config": {"wheel_in": None}})
        # a car that sends its own: no wheel size
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual((n["tyre_recommended_source"], n["tyre_recommended_wheel_from"], n["tyre_recommended_wheel_guess"]), ("can", None, None))

    def test_c3_is_silent(self):
        n = self.c.get("/api/v1/cars/c3/now")
        # its newest log ended parked: it stays parked (stale), not unknown
        self.assertEqual(n["state"], "parked")
        self.assertTrue(n["stale"])
        self.assertLess(n["at_ms"], NOW - 2 * 86_400_000)  # values keep their own time
        self.assertIsNone(n["tyres_kpa"])  # the old Model S has no mapped tyre sensors
        self.assertIsNone(n["tyres_c"])
        self.assertIsNone(n["setpoint_left_c"])
        # a legacy car sends its motor temperature and nothing of the Model 3/Y's drive units' debug pages
        for k in ("front_motor_c", "rear_magnet_c", "front_magnet_c", "rear_inverter_c", "front_inverter_c", "charge_pin1_c"):
            self.assertIsNone(n[k], k)
        self.assertIsNone(n["bricks"])

    def test_awake_reasons(self):
        d = self.c.get(f"/api/v1/cars/c1/awake-reasons?from_ms={NOW - 60 * 86_400_000}&limit=500")
        self.assertTrue(d["items"])
        seen = set()
        for s in d["items"]:
            self.assertEqual(set(s), {"start_ms", "end_ms", "buses", "reasons", "avg_power_kw", "source", "sources",
                                      "source_label"})
            self.assertLess(s["start_ms"], s["end_ms"])
            seen |= set(s["reasons"])
        self.assertTrue({"sentry", "user_present", "charging"} <= seen, seen)


def read_events(port, cookie, want, seconds=8):
    """Read server-sent events until `want(events)` is true or time runs out."""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=seconds)
    conn.request("GET", "/api/v1/events", headers={"Cookie": cookie})
    r = conn.getresponse()
    assert r.status == 200, r.status
    assert r.getheader("Content-Type").startswith("text/event-stream")
    events, cur = [], {}
    deadline = time.time() + seconds
    try:
        while time.time() < deadline and not want(events):
            line = r.fp.readline().decode().rstrip("\n")
            if line.startswith("event: "):
                cur["event"] = line[7:]
            elif line.startswith("data: "):
                cur["data"] = json.loads(line[6:])
            elif line == "" and cur:
                events.append(cur)
                cur = {}
    except TimeoutError:
        pass
    finally:
        conn.close()
    return events


def nows_for(events, car):
    return [e["data"]["now"] for e in events if e["event"] == "now" and e["data"]["car"] == car]


class Events(ServerCase):
    def test_sse_delivers_now_events(self):
        self.c.get("/api/v1/me")
        events = read_events(self.server.port, self.c.cookie, lambda ev: nows_for(ev, "c1") and nows_for(ev, "c2"))
        first = nows_for(events, "c1")[0]
        self.assertEqual(first["state"], "driving")  # the first event for a car carries the whole object
        self.assertIn("location", first)
        self.assertEqual(nows_for(events, "c2")[0]["state"], "charging")

    def test_prefs_event(self):
        import threading
        self.c.get("/api/v1/me")
        t = threading.Timer(0.6, lambda: self.c.json("PATCH", "/api/v1/me/preferences", {"theme": "dark"}))
        t.start()
        events = read_events(self.server.port, self.c.cookie, lambda ev: any(e["event"] == "prefs" for e in ev))
        t.join()
        prefs = [e["data"] for e in events if e["event"] == "prefs"]
        self.assertEqual(prefs[0]["theme"], "dark")


class EventDeltas(ServerCase):
    server_args = {"freeze_clock": False}

    def test_later_events_carry_only_changes(self):
        self.c.get("/api/v1/me")
        events = read_events(self.server.port, self.c.cookie, lambda ev: len(nows_for(ev, "c1")) >= 3)
        c1 = nows_for(events, "c1")
        self.assertGreaterEqual(len(c1), 3)
        later = c1[-1]
        self.assertNotIn("time_zone", later)  # unchanged, so not sent again
        self.assertIn("location", later)  # the car is moving
        self.assertIn("lat", later["location"])


    def test_a_pair_is_always_sent_whole(self):
        self.c.get("/api/v1/me")
        events = read_events(self.server.port, self.c.cookie, lambda ev: len(nows_for(ev, "c1")) >= 4)
        seen = []

        def walk(v, path):
            if isinstance(v, dict):
                if path[:1] in (["bricks"], ["lv_cells"]):
                    # the pack's bricks and the 12 V battery's cells have a shape of their own (the time of the last word, the voltages in one
                    # array, a temperature with its sensor), none of them a value of one input
                    return
                if "at_ms" in v:
                    seen.append(path)
                    self.assertIn("value", v, path)
                    self.assertIn("sources", v, path)
                for k, x in v.items():
                    walk(x, path + [k])

        for n in nows_for(events, "c1")[1:]:
            for k, v in n.items():
                walk(v, [k])
        self.assertTrue(seen)


class ChargeBlock(unittest.TestCase):
    """The charge block as the server works it out, on a made-up charge."""

    def charge(self, data_end):
        # the Tesla API alone saw it: no pack volts and amps in the curve, only the charger's figures
        curve = {"power_kw": 11.0, "volts_v": None, "amps_a": None, "_volts": 238, "_amps": 16.0, "phases": 3, "pilot_a": 16}
        return SimpleNamespace(kind="charge", ckind="ac", id="ch1", target=90, soc0=25.0, usable=75.0,
                               data_end=data_end, curve=lambda t: curve, soc_at=lambda t: 25.0)

    def block(self, cur, tv, t):
        h = SimpleNamespace(car=SimpleNamespace(charge_limit=90))
        return live.charge_now(None, h, cur, cur, tv, tv, t, {})

    def test_the_time_to_full_counts_down_from_the_newest_sample_and_a_passed_end_is_none(self):
        t0 = 1_000 * MIN
        ch = self.charge(data_end=t0 + 10 * MIN)
        # read as it is made: 48.75 kWh at 11 kW, 266 min
        b = self.block(ch, t0, t0)
        self.assertEqual((b["to_full_min"]["value"], b["finish_ms"]), (266, t0 + int(48.75 / 11 * 60 * MIN)))
        # the logs stopped 10 minutes in and it is read 70 minutes later: the end stays, the time goes down
        b = self.block(ch, t0 + 80 * MIN, t0 + 80 * MIN)
        finish = t0 + 10 * MIN + int(48.75 / 11 * 60 * MIN)
        self.assertEqual(b["finish_ms"], finish)
        self.assertEqual(b["to_full_min"], {"value": round((finish - t0 - 80 * MIN) / MIN), "at_ms": t0 + 10 * MIN})
        # read after that end, still at 25 %: no time to full, no end
        b = self.block(ch, t0 + 400 * MIN, t0 + 400 * MIN)
        self.assertIsNone(b["to_full_min"])
        self.assertIsNone(b["finish_ms"])
        self.assertEqual(b["to_full_kwh"]["value"], 48.75)

    def test_a_charge_without_the_packs_figures_still_has_the_chargers_volts_and_amps(self):
        t0 = 1_000 * MIN
        b = self.block(self.charge(data_end=t0 + 10 * MIN), t0, t0)
        self.assertEqual((b["volts_v"]["value"], b["amps_a"]["value"]), (238, 16.0))

    def test_a_car_waiting_or_done_has_no_charge_figures(self):
        for plugged, status in (("before", "about_to_charge"), ("after", "complete")):
            cur = SimpleNamespace(kind="parked", plugged=plugged, charge=self.charge(data_end=0))
            b = self.block(cur, 5 * MIN, 5 * MIN)
            self.assertEqual(b["status"]["value"], status)
            for k in ("added_kwh", "to_full_kwh", "to_full_min", "finish_ms", "target_pct", "to_full_kwh_basis",
                      "to_full_basis"):
                self.assertIsNone(b[k], (status, k))


class Delta(unittest.TestCase):
    """The delta of a `now` event, as the real server's (crates/sentry-mate/src/site.rs)."""

    def test_a_pair_with_sources_goes_whole(self):
        old = {"gear": {"value": "D", "at_ms": 1, "sources": ["can"]}, "state": "driving"}
        new = {"gear": {"value": "D", "at_ms": 2, "sources": ["can"]}, "state": "driving"}
        self.assertEqual(diff(old, new), {"gear": {"value": "D", "at_ms": 2, "sources": ["can"]}})

    def test_only_what_changed_and_a_field_gone_is_null(self):
        old = {"state": "online", "speed_kph": {"value": 10.0, "at_ms": 1}, "flags": {"sentry": False, "trunk": True},
               "gone": 1, "tyres_kpa": [1, 2], "drive": {"drive_id": "7", "distance_km": 1.0}}
        new = {"state": "online", "speed_kph": {"value": 12.0, "at_ms": 2}, "flags": {"sentry": True, "trunk": True},
               "tyres_kpa": [1, 3], "drive": None, "new": {"a": 1}}
        self.assertEqual(diff(old, new), {"speed_kph": {"value": 12.0, "at_ms": 2}, "flags": {"sentry": True},
                                          "gone": None, "tyres_kpa": [1, 3], "drive": None, "new": {"a": 1}})
        self.assertEqual(diff(new, new), {})
        self.assertEqual(diff({"flags": {"doors": {"fl": 1, "fr": 2}}}, {"flags": {"doors": {"fl": 1}}}),
                         {"flags": {"doors": {"fr": None}}})


class LiveClock(ServerCase):
    server_args = {"freeze_clock": True}

    def test_values_change_with_time(self):
        a = self.c.get("/api/v1/cars/c1/now")
        self.server.app.clock.advance(30_000)
        b = self.c.get("/api/v1/cars/c1/now")
        self.assertGreater(b["at_ms"], a["at_ms"])
        self.assertNotEqual(a["location"]["lat"]["value"], b["location"]["lat"]["value"])
        self.assertGreater(b["odometer_km"]["value"], a["odometer_km"]["value"])
        # after the drive ends the car is parked at the destination
        self.server.app.clock.advance(3 * 3_600_000)
        c = self.c.get("/api/v1/cars/c1/now")
        self.assertIn(c["state"], ("charging", "parked", "asleep"))
        self.assertEqual(c["location"]["place"]["name"], "Stanford Shopping Center")


class ForcedRows(ServerCase):
    server_args = {"freeze_clock": False, "rows_every_s": 1}

    def test_rows_events_at_the_set_pace(self):
        self.c.get("/api/v1/me")
        start = time.time()
        events = read_events(self.server.port, self.c.cookie,
                             lambda ev: len([e for e in ev if e["event"] == "rows" and e["data"]["car"] == "c1"]) >= 3)
        took = time.time() - start
        rows = [e["data"] for e in events if e["event"] == "rows" and e["data"]["car"] == "c1"]
        self.assertGreaterEqual(len(rows), 3, events)
        self.assertLess(took, 5)  # one a second, not one per piece of history
        # as after a log on the real server: the four kinds, from hours before it
        self.assertEqual(rows[0]["kinds"], ["drives", "charges", "states", "visits"])
        self.assertGreater(rows[0]["to_ms"] - rows[0]["from_ms"], 3_600_000)
        self.assertIn("c2", {e["data"]["car"] for e in events if e["event"] == "rows"})


class RebuildRunning(ServerCase):
    server_args = {"freeze_clock": False, "rebuild_running": True}

    def test_rebuild_never_ends_and_rows_come_every_second(self):
        h = self.c.get("/api/v1/cars/c1/health")
        self.assertTrue(h["rebuild_pending"])
        self.assertIn("rebuild_pending", h["reasons"])
        self.server.app.clock.advance(60_000)
        self.assertTrue(self.c.get("/api/v1/cars/c1/health")["rebuild_pending"])
        start = time.time()
        events = read_events(self.server.port, self.c.cookie,
                             lambda ev: len([e for e in ev if e["event"] == "rows" and e["data"]["car"] == "c1"]) >= 3)
        self.assertGreaterEqual(len([e for e in events if e["event"] == "rows" and e["data"]["car"] == "c1"]), 3)
        self.assertLess(time.time() - start, 5)


class NoForcedRows(ServerCase):
    server_args = {"freeze_clock": True}

    def test_no_rows_events_without_the_flag(self):
        self.c.get("/api/v1/me")
        events = read_events(self.server.port, self.c.cookie, lambda ev: False, seconds=2)
        self.assertTrue(any(e["event"] == "now" for e in events))
        self.assertFalse(any(e["event"] == "rows" for e in events))


OFF_CAN = ["version", "update_available", "update_version", "update_download_pct", "update_installing", "locked",
           "windows_open", "sunroof_state", "sunroof_pct", "scheduled_charge_start_ms", "scheduled_departure_ms"]
WINDOWS = ["driver_front", "passenger_front", "driver_rear", "passenger_rear"]
ROUTE = ["destination", "km", "minutes", "traffic_min"]


class OffCan(ServerCase):
    """Values no CAN message carries, from the Tesla API or TeslaFi, each with its input and a stale mark."""

    def values(self, o):
        out = {k: o[k] for k in OFF_CAN}
        out.update({f"window_{k}": o["windows"][k] for k in WINDOWS})
        out.update({f"route_{k}": o["route"][k] for k in ROUTE})
        return out

    def check(self, o):
        self.assertEqual(set(o), set(OFF_CAN) | {"windows", "route", "update_gone"})
        self.assertEqual(set(o["windows"]), set(WINDOWS))
        self.assertEqual(set(o["route"]), set(ROUTE))
        for k, v in self.values(o).items():
            if v is None:
                continue
            self.assertEqual(set(v), {"value", "at_ms", "sources", "stale"}, k)
            self.assertIsInstance(v["at_ms"], int, k)
            self.assertIsInstance(v["stale"], bool, k)
            self.assertEqual(len(v["sources"]), 1, k)
            self.assertIn(v["sources"][0]["kind"], ("tesla_api", "teslafi_api"), k)

    def test_tesla_api_car(self):
        n = self.c.get("/api/v1/cars/c1/now")
        o = n["off_can"]
        self.check(o)
        self.assertEqual(o["locked"]["sources"][0], {"kind": "tesla_api", "label": "Data from the Tesla API"})
        self.assertTrue(o["update_available"]["value"])
        self.assertEqual(o["update_version"]["value"], "2026.38.4")
        self.assertEqual(o["update_download_pct"]["value"], 64)
        self.assertIsNone(o["sunroof_state"])  # Comet has no sunroof
        self.assertGreater(o["scheduled_charge_start_ms"]["value"], NOW - 86_400_000)
        # Comet is driving: a route, fresh
        self.assertTrue(n["driving"])
        self.assertIsInstance(o["route"]["destination"]["value"], str)
        self.assertGreater(o["route"]["km"]["value"], 0)
        self.assertFalse(o["route"]["km"]["stale"])
        self.assertFalse(o["locked"]["value"])  # someone is in it

    def test_sunroof_and_a_stale_value(self):
        o = self.c.get("/api/v1/cars/c2/now")["off_can"]
        self.check(o)
        self.assertTrue(o["locked"]["value"])
        self.assertIn(o["sunroof_state"]["value"], ("vent", "closed"))
        self.assertIsNone(o["update_version"])  # nothing waiting
        self.assertFalse(o["update_available"]["value"])
        self.assertTrue(o["scheduled_departure_ms"]["stale"])
        self.assertFalse(o["scheduled_charge_start_ms"]["stale"])
        self.assertEqual(o["windows_open"]["value"], any(o["windows"][k]["value"] for k in WINDOWS))
        self.assertIsNone(o["route"]["destination"])  # not driving

    def test_teslafi_car(self):
        n = self.c.get("/api/v1/cars/c3/now")
        o = n["off_can"]
        self.check(o)
        self.assertIn("teslafi_api", [i["kind"] for i in n["inputs"]])
        for k in WINDOWS:
            self.assertEqual(o["windows"][k]["sources"][0], {"kind": "teslafi_api", "label": "Data from TeslaFi"})
            self.assertFalse(o["windows"][k]["stale"])
        self.assertIsNone(o["scheduled_charge_start_ms"])  # TeslaFi's polls of Atlas carry no schedule

    def test_smo_only_cars_have_nothing(self):
        for car in ("c0", "c4"):
            st, _, _ = self.c.request("GET", f"/api/v1/cars/{car}/now")
            if st != 200:
                continue
            o = self.c.get(f"/api/v1/cars/{car}/now")["off_can"]
            self.check(o)
            self.assertTrue(all(v is None for v in self.values(o).values()), car)


class CanExtras(unittest.TestCase):
    """The mock's CAN-only drive values follow the server: a parked car's Now has the last drive's set speed and limit
    with their own time while they are within 5 minutes of its newest CAN data, then null."""

    def test_parked_keeps_the_last_drives_set_speed_and_limit_for_five_minutes(self):
        x = live._can_extras(True, False, {}, 9_000_000, 8_800_000)
        self.assertEqual((x["set_speed_kph"], x["speed_limit_kph"]),
                         ({"value": 105.0, "at_ms": 8_800_000}, {"value": 100.0, "at_ms": 8_800_000}))
        x = live._can_extras(True, False, {}, 9_000_000, 5_000_000)
        self.assertEqual((x["set_speed_kph"], x["speed_limit_kph"]), (None, None), "over 5 minutes older")
        self.assertEqual(x["powertrain_inlet_c"]["at_ms"], 9_000_000)
        d = live._can_extras(True, True, {"power_kw": 40.0}, 9_000_000, 5_000_000)
        self.assertEqual(d["set_speed_kph"], {"value": 105.0, "at_ms": 9_000_000})
        self.assertIsNone(live._can_extras(False, True, {}, 9_000_000, 5_000_000)["set_speed_kph"], "CAN only")

    def test_a_reading_more_than_five_minutes_older_than_the_newest_can_data_is_null(self):
        o = {"battery_inlet_c": {"value": 22.0, "at_ms": 1_000_000}, "rear_motor_c": {"value": 40.0, "at_ms": 1_300_000},
             "battery_c": {"value": 12.0, "at_ms": 900_000}, "lv_dcdc_a": None,
             "rear_magnet_c": {"value": 33.0, "at_ms": 1_000_000}, "charge_pin2_c": {"value": 20.0, "at_ms": 1_300_000},
             "setpoint_left_c": {"value": 21.0, "at_ms": 999_000}}
        live.drop_stale_can(o, 1_300_001)
        self.assertIsNone(o["battery_inlet_c"])
        self.assertEqual(o["rear_motor_c"]["value"], 40.0)
        self.assertEqual(o["battery_c"]["value"], 12.0, "not a CAN-only reading")
        # the Temperatures card's drive unit readings follow the same rule
        self.assertIsNone(o["rear_magnet_c"])
        self.assertIsNone(o["setpoint_left_c"])
        self.assertEqual(o["charge_pin2_c"]["value"], 20.0)

    def test_the_vehicle_views_readings_follow_the_car(self):
        # driving: the magnet and the inverter a little under the stator; no pins with the port's door closed
        d = live._can_extras(True, True, {"outside_c": 10.0, "power_kw": 40.0}, 9_000_000, None)
        self.assertEqual((d["rear_motor_c"]["value"], d["rear_magnet_c"]["value"], d["rear_inverter_c"]["value"]), (56, 48, 21))
        self.assertEqual((d["front_motor_c"]["value"], d["front_magnet_c"]["value"], d["front_inverter_c"]["value"]), (44, 37, 30))
        self.assertIsNone(d["charge_pin1_c"])
        # the port's door open: the pins, warmer while it charges
        p = live._can_extras(True, False, {}, 9_000_000, None, port_open=True, charging=True)
        self.assertEqual([p[f"charge_pin{i}_c"]["value"] for i in (1, 2, 3)], [24.2, 23.4, 25.1])
        p = live._can_extras(True, False, {}, 9_000_000, None, port_open=True)
        self.assertEqual([p[f"charge_pin{i}_c"]["value"] for i in (1, 2, 3)], [19.6, 19.1, 20.0])
        # a legacy car sends none of them; a car with no CAN none at all
        old = live._can_extras(True, True, {"power_kw": 10.0}, 9_000_000, None, legacy=True, port_open=True)
        self.assertEqual([old[k] for k in ("front_motor_c", "rear_magnet_c", "front_inverter_c", "charge_pin1_c")], [None] * 4)
        self.assertIsNotNone(old["rear_motor_c"])
        self.assertIsNone(live._can_extras(False, True, {}, 9_000_000, None)["rear_magnet_c"])

    def test_the_tyre_temperatures_follow_the_pressures_order(self):
        mapped = live.tyre_temps_now(True, True, False, 10.0, 5_000)
        self.assertEqual([w["value"] for w in mapped], [12.0, 15.0, 18.0, 20.0], "front left, front right, rear left, rear right")
        self.assertTrue(all(w["at_ms"] == 5_000 for w in mapped))
        slots = live.tyre_temps_now(True, False, False, 10.0, 5_000)
        self.assertEqual([w["value"] for w in slots], [20.0, 12.0, 18.0, 15.0], "the car's slots: RR, FL, RL, FR")
        self.assertIsNone(live.tyre_temps_now(False, True, False, 10.0, 5_000), "no sensors, or no CAN")


class Bricks(ServerCase):
    """The Now's `bricks`: made-up voltages of every brick of the pack in series order (0x401), with the coolest and
    warmest temperature sensor (0x332). CAN only, and the pack gives no temperature per brick."""

    # the default three cars all have CAN history: more cars bring the light API-only ones the null test needs
    server_args = {"cars": 8}

    def test_c1_sends_96_bricks_in_series_order(self):
        n = self.c.get("/api/v1/cars/c1/now")
        b = n["bricks"]
        self.assertEqual(set(b), {"at_ms", "count", "v", "coolest_c", "warmest_c"})
        self.assertEqual((b["count"], len(b["v"])), (96, 96))
        self.assertEqual(b["at_ms"], n["at_ms"])
        self.assertTrue(all(isinstance(x, float) and 3.3 < x < 4.3 and x == round(x, 4) for x in b["v"]), b["v"][:5])
        self.assertGreater(max(b["v"]) - min(b["v"]), 0.002, "bricks differ from each other")
        self.assertLess(max(b["v"]) - min(b["v"]), 0.04)
        # a brick keeps its place between reads (series order is the car's, never sorted)
        self.assertEqual(self.c.get("/api/v1/cars/c1/now")["bricks"]["v"], b["v"])
        self.assertIsNotNone(n["battery_c"])
        cool, warm = b["coolest_c"], b["warmest_c"]
        self.assertEqual(set(cool), {"value", "at_ms", "sensor"})
        self.assertLess(cool["value"], warm["value"])
        self.assertEqual((cool["at_ms"], warm["at_ms"]), (b["at_ms"], b["at_ms"]))
        for s in (cool["sensor"], warm["sensor"]):
            self.assertIn(s, range(16))
        self.assertNotEqual(cool["sensor"], warm["sensor"])

    def test_c2_lfp_pack_sends_106(self):
        # the made-up LFP car's prismatic pack: 4 modules of 25, 28, 28 and 25 (the Model 3 LFP layout)
        b = self.c.get("/api/v1/cars/c2/now")["bricks"]
        self.assertEqual((b["count"], len(b["v"])), (106, 106))
        self.assertTrue(all(3.1 < x < 3.5 for x in b["v"]), b["v"][:5])

    def test_legacy_and_api_only_cars_have_null_bricks(self):
        self.assertIsNone(self.c.get("/api/v1/cars/c3/now")["bricks"], "the legacy S/X set has no 0x401")
        seen = 0
        for car in self.c.get("/api/v1/cars?limit=100")["items"]:
            if self.server.app.ds.history(car["id"]) is None:
                self.assertIsNone(self.c.get(f"/api/v1/cars/{car['id']}/now")["bricks"], car["id"])
                seen += 1
        self.assertGreater(seen, 0, "a car with no CAN data to test")

    def test_bricks_are_not_marked_as_pairs(self):
        # the pack's bricks are not one input's value: no `sources` anywhere in them, unlike `battery_c`
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertIn("sources", n["battery_c"])
        b = n["bricks"]
        self.assertNotIn("sources", b)
        self.assertNotIn("sources", b["coolest_c"])
        self.assertNotIn("sources", b["warmest_c"])

    def test_drop_stale_bricks_nulls_values_and_keeps_the_time(self):
        def made():
            return {"at_ms": 1_000_000, "count": 3, "v": [3.9, 3.91, 3.92],
                    "coolest_c": {"value": 20.0, "at_ms": 1_000_000, "sensor": 2},
                    "warmest_c": {"value": 22.0, "at_ms": 1_000_000, "sensor": 5}}
        b = live.drop_stale_bricks(made(), 1_000_000 + live.CAN_READING_STALE_MS)
        self.assertEqual(b, made(), "exactly five minutes older is still current")
        b = live.drop_stale_bricks(made(), 1_000_001 + live.CAN_READING_STALE_MS)
        self.assertEqual((b["at_ms"], b["count"]), (1_000_000, 3))
        self.assertEqual(b["v"], [None, None, None])
        self.assertEqual((b["coolest_c"], b["warmest_c"]), (None, None))
        self.assertIsNone(live.drop_stale_bricks(None, 5))


class PackBricks(unittest.TestCase):
    """--pack-bricks: car c1 reports another brick count, so the other pack layouts (and the unknown one) can be seen."""

    def bricks(self, **kw):
        from .helpers import Running
        srv = Running(**kw)
        try:
            c = srv.client()
            return c.get("/api/v1/cars/c1/now")["bricks"], c.get("/api/v1/cars/c2/now")["bricks"]
        finally:
            srv.close()

    def test_the_usual_counts_without_the_option(self):
        c1, c2 = self.bricks()
        self.assertEqual((c1["count"], c2["count"]), (96, 106))

    def test_c1_reports_the_count_asked_for_and_c2_keeps_its_own(self):
        for n in (110, 108, 92, 64):
            c1, c2 = self.bricks(pack_bricks=n)
            self.assertEqual((c1["count"], len(c1["v"])), (n, n), n)
            self.assertEqual(c2["count"], 106, "only c1 is changed")
            self.assertTrue(all(isinstance(x, float) and 3.3 < x < 4.3 for x in c1["v"]), n)

    def test_the_count_is_checked(self):
        import contextlib
        import io
        from mockapi.config import parse_args
        from .helpers import PACK
        self.assertEqual(parse_args(["--pack", PACK, "--pack-bricks", "110"]).pack_bricks, 110)
        for bad in ("-1", "401"):
            with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                parse_args(["--pack", PACK, "--pack-bricks", bad])


class BrickScenes(unittest.TestCase):
    """--now-scene: what each scene does to c1's bricks."""

    def now(self, scene):
        from .helpers import Running
        srv = Running(now_scene=scene)
        try:
            return srv.client().get("/api/v1/cars/c1/now")
        finally:
            srv.close()

    def test_parked_sentry_has_current_bricks(self):
        n = self.now("parked-sentry")
        self.assertEqual(n["state"], "parked")
        self.assertEqual(n["bricks"]["at_ms"], n["at_ms"])
        self.assertTrue(all(x is not None for x in n["bricks"]["v"]))

    def test_asleep_keeps_the_bricks_of_the_batterys_last_log(self):
        n = self.now("asleep")
        self.assertEqual(n["state"], "asleep")
        self.assertEqual(n["bricks"]["at_ms"], n["at_ms"])
        self.assertEqual(n["bricks"]["count"], 96)
        self.assertTrue(all(x is not None for x in n["bricks"]["v"]))

    def test_never_seen_has_none(self):
        n = self.now("never-seen")
        self.assertEqual(n["state"], "parked")
        self.assertIsNone(n["bricks"])


class VehicleScenes(unittest.TestCase):
    """--now-scene: what each scene does to c1's readings of the Overview's Temperatures and Tyres cards."""

    def now(self, scene):
        from .helpers import Running
        srv = Running(now_scene=scene)
        try:
            return srv.client().get("/api/v1/cars/c1/now")
        finally:
            srv.close()

    def test_parked_sentry_has_fixed_readings(self):
        n = self.now("parked-sentry")
        v = lambda k: n[k]["value"]
        self.assertEqual((v("rear_motor_c"), v("rear_magnet_c"), v("rear_inverter_c")), (22.0, 21.0, 20.0))
        self.assertEqual((v("front_motor_c"), v("front_magnet_c"), v("front_inverter_c")), (20.0, 19.0, 18.0))
        self.assertEqual([w["value"] for w in n["tyres_c"]], [12.0, 12.0, 13.0, 13.0])
        self.assertEqual([w["value"] for w in n["tyres_battery_v"]], [2.98, 2.96, 3.01, 2.93])
        self.assertEqual((v("setpoint_left_c"), v("setpoint_right_c")), (21.0, 21.0))
        self.assertEqual([n[f"charge_pin{i}_c"] for i in (1, 2, 3)], [None] * 3, "the port's door is closed")

    def test_asleep_keeps_what_the_other_inputs_read_two_hours_old_and_drops_the_can_only_readings(self):
        n = self.now("asleep")
        gone = n["at_ms"] - 2 * 3_600_000
        for k in ("battery_c", "cabin_c", "outside_c"):
            self.assertEqual(n[k]["at_ms"], gone, k)
        self.assertTrue(all(w["at_ms"] == gone for w in n["tyres_kpa"]))
        # the tyres' temperatures are CAN only too (0x219): two hours behind the newest CAN data, none, as the server has them
        self.assertEqual(n["tyres_c"], [None] * 4)
        # the CAN-only readings were last sent two hours before the newest CAN data: null, as on the server
        for k in ("rear_motor_c", "rear_magnet_c", "front_inverter_c", "setpoint_left_c"):
            self.assertIsNone(n[k], k)

    def test_never_seen_has_no_inverters_tyre_temperatures_or_set_points(self):
        n = self.now("never-seen")
        for k in ("rear_inverter_c", "front_inverter_c", "setpoint_left_c", "setpoint_right_c", "charge_pin1_c"):
            self.assertIsNone(n[k], k)
        self.assertEqual(n["tyres_c"], [None] * 4)
        self.assertEqual(n["rear_magnet_c"]["value"], 21.0, "the magnets and the stators it did send")
        self.assertEqual(len(n["tyres_kpa"]), 4)



class UpdatingScenes(unittest.TestCase):
    """--now-scene updating, updating-old: c1 installs a software update, in its Now and in the car list."""

    def look(self, scene):
        from .helpers import Running
        srv = Running(now_scene=scene)
        try:
            c = srv.client()
            now = c.get("/api/v1/cars/c1/now")
            return now, {x["id"]: x["now"]["updating"] for x in c.get("/api/v1/cars")["items"]}
        finally:
            srv.close()

    def test_the_install_its_version_and_age(self):
        now, cars = self.look("updating")
        o = now["off_can"]
        self.assertEqual((o["update_installing"]["value"], o["update_installing"]["stale"]), (True, False))
        self.assertEqual(o["update_version"]["value"], cars["c1"]["version"])
        self.assertIn("software_update", now["awake_reasons"])
        self.assertEqual([k for k, v in cars.items() if v], ["c1"], "no other car installs one")
        old, cars = self.look("updating-old")
        self.assertTrue(old["off_can"]["update_installing"]["value"])
        age = old["off_can"]["update_available"]["at_ms"] - old["off_can"]["update_installing"]["at_ms"]
        self.assertGreater(age, 15 * 60_000)
        self.assertIsNotNone(cars["c1"])

    def test_a_downloading_update_is_not_installing(self):
        now, cars = self.look("parked-sentry")
        self.assertIs(now["off_can"]["update_installing"]["value"], False)
        self.assertNotIn("software_update", now["awake_reasons"])
        self.assertIsNone(cars["c1"])


class WakeReasons(unittest.TestCase):
    def test_built_from_the_flags_in_the_servers_order(self):
        # as the server's wake_reasons: an open door and service mode are reasons, read from the flags, in its order
        w = live.W

        def flags(**on):
            f = {k: w(False, 0) for k in ("sentry", "user_present", "accessory_power", "keep_warm", "service_mode",
                                          "battery_preconditioning", "trunk", "frunk")}
            f["keep_climate"] = w("off", 0)
            f["doors"] = {k: w(False, 0) for k in ("fl", "fr", "rl", "rr")}
            for k, v in on.items():
                f[k] = w(v, 0)
            return f
        self.assertEqual(live._wake_reasons([], flags()), [])
        f = flags(service_mode=True, sentry=True, keep_climate="dog")
        f["doors"]["fl"] = w(True, 0)
        self.assertEqual(live._wake_reasons(["user_present"], f),
                         ["sentry", "keep_climate_dog", "user_present", "door_open", "service_mode"])
        self.assertEqual(live._wake_reasons(["charging"], flags(frunk=True)), ["charging", "door_open"])
        # Service Mode Plus in place of service mode, and only while service mode is not off
        self.assertEqual(live._wake_reasons([], flags(service_mode=True, service_mode_plus=True)), ["service_mode_plus"])
        self.assertEqual(live._wake_reasons([], flags(service_mode_plus=True)), [])

    def test_now_scenes_build_the_reasons_from_their_flags(self):
        # the made-up c1's flags before a scene: service mode on and the battery kept warm (made-up values)
        w = live.W
        t = 9_000_000

        def scene(name):
            obj = {"at_ms": t, "charge": {},
                   "flags": {"doors": {k: w(False, t) for k in ("fl", "fr", "rl", "rr")}, "service_mode": w(True, t),
                             "keep_warm": w(True, t)}}
            live.now_scene(obj, name)
            return obj["awake_reasons"]
        reasons = ["sentry", "keep_warm", "service_mode"]
        self.assertEqual(scene("parked-sentry"), reasons, "every reason the flags show, in the server's order")
        self.assertEqual(scene("never-seen"), reasons)
        self.assertEqual(scene("asleep"), [])
        self.assertEqual(scene("flags-only"), [], "the flags and the reasons disagree on purpose")
