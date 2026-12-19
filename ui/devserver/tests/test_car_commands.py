"""Car control: the Controls tab's routes (docs/ui-api.md, "Car control: Commands")."""

from __future__ import annotations

import itertools
import json
import os
import threading
import time
import unittest
import unittest.mock

from mockapi import config
from mockapi.resources import car_commands

from .helpers import Running, ServerCase
from .test_live import read_events

B = "/api/v1/cars/c1"
KEYS = itertools.count(1)
REPO = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../..")


class Case(ServerCase):
    def scenario(self, name):
        self.c.json("POST", "/__dev/control", {"scenario": name})

    def post(self, verb, args=None, expect=202, key=None, c=None, **more):
        key = key or f"test-key-{next(KEYS):012d}"
        return (c or self.c).json("POST", B + "/commands", {"verb": verb, "args": args or {}, **more}, expect=expect,
                                  headers={"Idempotency-Key": key})

    def refused(self, status, code, verb, args=None, c=None, **more):
        e, _ = (c or self.c).error("POST", B + "/commands", status, code, body={"verb": verb, "args": args or {}, **more},
                                   headers={"Idempotency-Key": f"test-key-{next(KEYS):012d}"})
        return e

    def end(self, cid, c=None):
        """The command once it is final and what confirms it came."""
        for _ in range(80):
            d = (c or self.c).get(f"{B}/commands/{cid}")
            if d["status"] not in ("queued", "accepted") and (d["status"] != "done" or d["confirm"]):
                return d
            time.sleep(0.05)
        self.fail(f"no final: {d}")


class Off(ServerCase):
    def test_a_server_nobody_set_up(self):
        d = self.c.get(B + "/control")
        self.assertEqual((d["role"], d["verbs"], d["reachability"]["control"]), ("admin", [], "unpaired"))
        self.assertEqual((d["car_state"], d["pending"], d["banners"]), ({}, [], [{"code": "unpaired", "at_ms": None}]))
        self.assertEqual(self.c.get(B + "/commands")["items"], [])
        self.assertEqual(self.c.get(B + "/control/pi-log"), {"items": [], "more": False, "next": None, "gaps": []})
        self.assertEqual(self.c.get("/api/v1/cars/c2/control/last-known"),
                         {"state": {}, "amps_max": None, "fitted": {"homelink": None, "rear_seat_heat": None}})
        e, _ = self.c.error("POST", B + "/commands", 403, "not_allowed", body={"verb": "lock", "args": {}},
                            headers={"Idempotency-Key": "0123456789abcdef"})
        self.assertEqual(e["reason"], "control_off")
        self.c.error("POST", "/__dev/control", 409, "control_flag_needed", body={"scenario": "ok"})


class Commands(Case):
    server_args = {"control": "ok", "freeze_clock": False}

    def setUp(self):
        self.scenario("ok")

    def test_the_flag_and_the_scenarios_agree(self):
        self.assertEqual(set(config.CONTROL), set(car_commands.SCENARIOS))
        self.c.error("POST", "/__dev/control", 422, "invalid", body={"scenario": "nonsense"})

    def test_an_admin_of_some_cars_is_not_told_of_the_others_accounts(self):
        a = self.post("lock")
        self.end(a["id"])
        self.assertEqual(self.c.get(f"{B}/commands/{a['id']}")["actor"], {"kind": "account", "name": "admin", "hidden": False})
        some = self.limited_admin()
        self.assertEqual(some.get(f"{B}/commands/{a['id']}")["actor"], {"kind": "account", "name": None, "hidden": True})

    def test_a_command_from_sent_to_confirmed(self):
        a = self.post("sentry-off", expect=202)
        self.assertEqual((a["status"], a["tier"], a["replayed"]), ("queued", 2, False))
        self.assertEqual(self.c.get(B + "/control")["pending"], [a["id"]])
        d = self.end(a["id"])
        self.assertEqual((d["status"], d["code"], d["confirm"]["state"], d["after"]), ("done", "ok", "confirmed", {"sentry_on": False}))
        v = self.c.get(B + "/control")["car_state"]["sentry_on"]
        self.assertEqual((v["value"], v["source"]), (False, "can"))
        row = self.c.get(B + "/commands?limit=1")["items"][0]
        self.assertEqual((row["id"], row["actor"]["kind"]), (a["id"], "account"))
        self.assertEqual(self.c.get(B + "/control/pi-log?limit=1")["items"][0]["id"], a["id"])

    def test_wait_answers_when_the_status_moves(self):
        a = self.post("flash")
        self.assertEqual(self.c.get(f"{B}/commands/{a['id']}?wait=5")["status"], "accepted")
        self.assertEqual(self.c.get(f"{B}/commands/{a['id']}?wait=5")["status"], "done")

    def test_the_args_are_the_registrys(self):
        """What each command needs, and which wake a sleeping car (crates/carlink/vectors/registry.json)."""
        with open(os.path.join(REPO, "crates/carlink/vectors/registry.json"), encoding="utf-8") as f:
            cases = [x for x in json.load(f)["cases"] if x["op"] == "verb" and x["out"] and "args" in x["out"]]
        mine = {v["verb"] for v in self.c.get(B + "/control")["verbs"]}
        self.assertGreater(len(mine & {x["in"]["verb"] for x in cases}), 40)
        for x in cases:
            verb, out = x["in"]["verb"], x["out"]
            if verb not in mine:   # (the schedules' and the link's own)
                continue
            self.assertEqual(car_commands.ARGS.get(verb, {}), {a["name"]: a["required"] for a in out["args"]}, verb)
            self.assertEqual(verb in car_commands.NO_WAKE, out["wake"].startswith("none") and "refused" not in out["wake"], verb)
        for verb, args, field, why in (("cabin-overheat", {"on": True}, "fan_only", "missing"), ("lock", {"pin": "1234"}, "pin", "unknown_field"),
                                       ("seat-heater", {"seat": "zz", "level": 1}, "seat", "not_in_list"), ("cabin-overheat", {"on": 1, "fan_only": False}, "on", "not_a_bool")):
            e = self.refused(400, "bad_args", verb, args)
            self.assertEqual((e["field"], e["why"]), (field, why))

    def test_one_at_a_time_and_the_rest_waits(self):
        """Further commands wait their turn in order, a lock and a stop go first, and only a few may wait."""
        a = self.post("climate-on")
        rest = [self.post(v) for v in ("charge-start", "charge-stop", "flash", "climate-off")]
        self.assertEqual([x["waiting"] for x in (a, *rest)], [False, True, True, True, True])
        lock = self.post("lock")
        self.assertIn("verb", self.refused(409, "busy", "charge-start"))
        done = [self.end(x["id"]) for x in (lock, *rest)]
        self.assertTrue(all(d["status"] == "done" and not d["waiting"] for d in done))
        self.assertEqual([d["id"] for d in sorted(done, key=lambda d: d["final_ms"])], [lock["id"], *(x["id"] for x in rest)])

    def test_a_lock_takes_the_place_of_what_waits_to_open(self):
        self.post("climate-on")
        a = self.post("unlock")
        self.end(self.post("lock")["id"])
        d = self.c.get(f"{B}/commands/{a['id']}")
        self.assertEqual((d["status"], d["accepted_ms"], d["waiting"], d["cancel_why"]), ("cancelled", None, False, "superseded"))
        self.assertIn("not sent", d["msg"])

    def test_what_waits_when_control_goes_or_the_server_restarts(self):
        for scenario, why in (("taken-away", "permission"), ("turned-off", "control_off")):
            self.scenario(scenario)
            a, b = self.post("climate-on"), self.post("charge-start")
            a, b = self.end(a["id"]), self.end(b["id"])
            self.assertEqual([x["cancel_why"] for x in (a, b)], [why, why])
            self.assertTrue(b["msg"].startswith("It was not sent"))
            self.assertIsNone(b["accepted_ms"])
        self.assertEqual(self.c.get(B + "/control")["reachability"]["control"], "car_off")
        self.scenario("server-restarted")
        a, b = self.post("climate-on"), self.post("charge-start")
        b = self.end(b["id"])
        self.assertEqual((b["status"], b["code"], b["accepted_ms"]), ("failed", "server_restarted", None))
        self.assertEqual(self.end(a["id"])["status"], "done")

    def test_the_history_tells_where_to_read_on(self):
        for scenario in ("ok", "sparse-history"):
            self.scenario(scenario)
            every = [c["id"] for c in self.c.get(B + "/commands?limit=100")["items"]] if scenario == "ok" else None
            got, before, empty = [], None, 0
            for _ in range(40):
                d = self.c.get(B + "/commands?limit=2" + (f"&before={before}" if before else ""))
                self.assertEqual(d["more"], d["next"] is not None)
                self.assertNotEqual(d["next"], before)
                got += [c["id"] for c in d["items"]]
                empty += not d["items"]
                before = d["next"]
                if not before:
                    break
            self.assertEqual(len(got), 7)
            self.assertEqual(got, sorted(set(got), reverse=True))
            self.assertEqual(got, every or got)
            self.assertEqual(empty > 0, scenario == "sparse-history")

    def test_why_there_is_no_bluetooth_and_no_schedules(self):
        for scenario, why in car_commands.BLE_WHY.items():
            self.scenario(scenario)
            r = self.c.get(B + "/control")["reachability"]
            self.assertEqual((r["ble"], r["ble_why"], r["sched_off"]), ("error", why, None))
            e = self.refused(409, "ble_down", "lock")
            self.assertEqual((e["ble"], e.get("ble_why")), ("error", why))
        self.scenario("no-zone")
        d = self.c.get(B + "/control")
        self.assertEqual((d["reachability"]["ble_why"], d["reachability"]["sched_off"]), (None, "tz_unknown"))
        self.assertNotIn("schedules", d["pi"]["allow"])
        self.end(self.post("lock")["id"])

    def test_what_may_have_happened(self):
        for scenario, (status, code, msg) in car_commands.MAYBE.items():
            self.scenario(scenario)
            d = self.end(self.post("climate-on")["id"])
            self.assertEqual((d["status"], d["code"]), (status, code))
            self.assertTrue(d["msg"].endswith("it may have happened"))
        self.scenario("maybe-late")
        cid = self.post("climate-on")["id"]
        for _ in range(80):
            d = self.c.get(f"{B}/commands/{cid}")
            if d["late"]:
                break
            time.sleep(0.05)
        self.assertEqual((d["status"], d["late_status"]), ("cancelled", "failed"))
        self.assertTrue(d["msg"].endswith("it may have happened"))

    def test_one_that_waited_too_long_is_not_sent(self):
        self.scenario("silent")
        with unittest.mock.patch.object(car_commands, "WAIT_MS", 300):
            self.post("climate-on")
            b = self.post("lock")
            self.assertTrue(b["waiting"])
            d = self.end(b["id"])
        self.assertEqual((d["status"], d["code"], d["accepted_ms"]), ("failed", "waited_too_long", None))

    def test_the_limits(self):
        none = {"car_left": None, "car_next_ms": None, "steps_locked_until_ms": None}
        self.assertEqual(self.c.get(B + "/control")["limits"], none)
        for _ in range(9):
            self.end(self.post("frunk-open")["id"])
        self.assertEqual(self.c.get(B + "/control")["limits"], none)
        # an older Sentry USB takes so many a minute
        self.scenario("older-usb")
        left = self.c.get(B + "/control")["limits"]["car_left"]
        self.assertEqual(left, 8)
        for _ in range(left):
            self.end(self.post("flash")["id"])
        n = self.c.get(B + "/control")["limits"]
        self.assertEqual(n["car_left"], 0)
        self.assertGreater(n["car_next_ms"], self.server.app.clock.now())
        self.assertLessEqual(self.refused(429, "rate_limited", "unlock")["retry_after_s"], 62)
        # a lock always goes, and counts for nothing
        self.post("lock")

    def test_wrong_tries_lock_the_risky_ones(self):
        self.scenario("steps")
        wrong = {"password": "wrong", "code": "111111"}
        tries = [self.refused(403, "step_failed", "unlock", confirm=wrong, car_code="123456") for _ in range(5)]
        self.assertEqual([e["left"] for e in tries], [4, 3, 2, 1, 0])
        # (only the try that locked the account says until when)
        self.assertEqual([("until_ms" in e) for e in tries], [False, False, False, False, True])
        until = self.refused(403, "t2_locked", "unlock", confirm=wrong, car_code="123456")["until_ms"]
        self.assertEqual(until, tries[-1]["until_ms"])
        self.assertEqual(self.c.get(B + "/control")["limits"]["steps_locked_until_ms"], until)

    def test_a_step_the_account_has_not_set_up(self):
        self.scenario("no-2fa")
        self.refused(403, "two_step_needed", "unlock", confirm={"code": "111111"})
        self.scenario("no-car-code")
        d = self.c.get(B + "/control")["steps"]
        self.assertEqual((d["car_code"], d["car_code_slot"]), (True, False))

    def test_each_warning_is_put_away_on_its_own(self):
        def codes():
            return [b["code"] for b in self.c.get(B + "/control")["banners"]]
        for scenario, what, code in (("takeover", "takeover", "takeover"), ("relock-failed", "relock", "relock_failed"),
                                     ("bad-signature", "bad_signature", "bad_signature")):
            self.scenario(scenario)
            self.assertEqual(set(codes()), {code, "not_in_history"})
            self.c.json("POST", B + "/control/acknowledge", {"what": what})
            self.assertEqual(codes(), ["not_in_history"])
            self.c.json("POST", B + "/control/acknowledge", {"what": "pi_log"})
            self.assertEqual(codes(), [])
        self.c.error("POST", B + "/control/acknowledge", 400, "bad_input", body={"what": "all"})
        # the car was locked since: it is not open any more
        self.scenario("relock-failed")
        self.end(self.post("lock")["id"])
        self.assertNotIn("relock_failed", codes())

    def test_a_car_that_sleeps_plays_no_music(self):
        self.scenario("asleep")
        d = self.end(self.post("media-next")["id"])
        self.assertEqual((d["status"], d["code"]), ("refused", "precondition"))
        self.scenario("charging")
        self.assertEqual(self.c.get(B + "/control")["car_state"]["amps_max"]["value"], 16)
        self.assertIn("Release", self.end(self.post("charge-port-open")["id"])["msg"])

    def test_the_permission_goes_while_a_command_runs(self):
        self.scenario("taken-away")
        d = self.end(self.post("climate-on")["id"])
        self.assertEqual((d["status"], d["cancel_why"], d["cancel_told"]), ("cancelled", "permission", False))

    def test_the_same_key_sends_once(self):
        a = self.post("charge-start", key="the-same-key-0001")
        again = self.post("charge-start", key="the-same-key-0001")
        self.assertEqual((again["id"], again["replayed"]), (a["id"], True))
        self.c.error("POST", B + "/commands", 409, "idempotency_mismatch", body={"verb": "charge-stop", "args": {}},
                     headers={"Idempotency-Key": "the-same-key-0001"})

    def test_what_is_refused_before_it_is_sent(self):
        self.c.error("POST", B + "/commands", 400, "bad_input", body={"verb": "lock", "args": {}})
        self.refused(400, "unknown_verb", "ping")
        self.refused(400, "unknown_verb", "sched-add")
        self.assertIn("pct", self.refused(400, "bad_args", "set-charge-limit", {"pct": 20})["fields"])
        e = self.refused(400, "bad_args", "set-charge-limit", {"pct": 20})
        self.assertEqual((e["field"], e["why"]), ("pct", "out_of_range"))
        self.assertEqual(self.refused(400, "bad_args", "valet-mode", {"on": True, "pin": "12"})["why"], "bad_pin")
        self.assertEqual(self.refused(400, "bad_args", "lock", car_code="123456")["why"], "not_for_this_command")
        self.c.error("GET", B + "/control", 401, "session_only", headers={"Authorization": "Bearer x"})
        self.c.error("GET", "/api/v1/cars/c1/commands/01JF0000000000000000000000", 404, "not_found")
        for scenario, code in (("offline", "pi_offline"), ("pi-off", "pi_control_off"), ("ble-down", "ble_down"),
                               ("driving", "not_in_park"), ("clock", "clock_skew"), ("skew", "clock_skew"),
                               ("server-clock", "server_clock")):
            self.scenario(scenario)
            self.refused(409, code, "lock")
        self.scenario("off")
        self.assertEqual(self.refused(403, "not_allowed", "lock")["reason"], "car_off")
        self.scenario("ble-down")
        self.refused(409, "ble_down", "wake")
        self.scenario("pi-no-groups")
        self.assertEqual(self.c.get(B + "/control")["pi"]["allow"], [])

    def test_the_banners(self):
        """Why buttons are off, in the server's order and with its codes (routes.rs control_view)."""
        for scenario, word, codes in (
                ("ok", "on", []), ("offline", "on", ["pi_offline"]), ("never-heard", "on", ["pi_offline"]),
                ("ble-down", "on", ["ble_down"]), ("driving", "on", ["not_in_park"]), ("clock", "on", ["clock"]),
                ("skew", "on", ["clock"]), ("server-clock", "on", ["server_clock"]), ("pi-off", "on", ["pi_control_off"]),
                ("off", "car_off", ["control_off"]), ("takeover", "on", ["takeover"]),
                ("takeover-off", "takeover", ["control_off", "takeover"]), ("bad-signature", "on", ["bad_signature"]),
                ("needs-repair", "needs_repair", ["needs_repair"]), ("no-groups", "on", ["no_groups"]), ("main-off", "off", ["control_off"]),
                ("not-verified", "on", ["not_verified"]), ("broker-off", "on", ["broker_off"]), ("no-login", "on", ["no_login"]),
                ("relock-failed", "on", ["relock_failed"]), ("unpaired", "unpaired", ["unpaired"])):
            self.scenario(scenario)
            # (the made-up log has a command of nobody here, but where no log came)
            codes = codes if scenario in ("unpaired", "never-heard") else [*codes, "not_in_history"]
            d = self.c.get(B + "/control")
            self.assertEqual((d["reachability"]["control"], [b["code"] for b in d["banners"]]), (word, codes), scenario)

    def test_the_log_goes_back_a_segment(self):
        d = self.c.get(B + "/control/pi-log?limit=4")
        self.assertEqual([e["flags"] for e in d["items"][:2]], [["not_in_history"], []])
        self.assertEqual({g["kind"] for g in d["gaps"]}, {"rotated", "gap"})
        seen, n = list(d["items"]), d["next"]
        while n:
            d = self.c.get(f"{B}/control/pi-log?limit=4&segment={n['segment']}&before_n={n['before_n']}")
            seen += d["items"]
            n = d["next"]
        keys = [(e["segment"], e["n"]) for e in seen]
        self.assertEqual(keys, sorted(set(keys), reverse=True))
        self.assertEqual(keys[-2:], [(1, 2), (1, 1)])

    def test_an_unknown_command_in_the_log_is_acknowledged(self):
        def codes():
            return [n["code"] for n in self.c.get("/api/v1/notices")["items"] if n["code"].startswith("car_")]
        self.assertEqual(codes(), ["car_command_not_in_history"])
        self.assertEqual(self.c.get("/api/v1/notices")["items"][-1]["fix_link"], "/cars/c1/controls")
        self.assertEqual(self.c.get(B + "/control")["banners"][-1]["ids"], ["01JF0000000000000000000000"])
        self.c.json("POST", B + "/control/acknowledge", {})
        self.assertEqual(codes(), [])
        self.assertEqual(self.c.get(B + "/control")["banners"], [])
        self.assertEqual(self.c.get(B + "/control/pi-log?limit=1")["items"][0]["flags"], ["not_in_history"])

    def test_one_that_ran_after_it_was_cancelled(self):
        self.scenario("late")
        a = self.post("climate-on")
        for _ in range(80):
            d = self.c.get(f"{B}/commands/{a['id']}")
            if d["late"]:
                break
            time.sleep(0.05)
        self.assertEqual((d["status"], d["late"], d["late_status"]), ("cancelled", True, "done"))

    def test_what_comes_back(self):
        for scenario, status, code in (("refused", "refused", "car_refused"), ("timeout", "failed", "timeout"),
                                       ("restarted", "failed", "internal"), ("already", "done", "already")):
            self.scenario(scenario)
            d = self.end(self.post("climate-on")["id"])
            self.assertEqual((d["status"], d["code"]), (status, code), scenario)
        self.scenario("unconfirmed")
        self.assertEqual(self.end(self.post("climate-on")["id"])["confirm"]["state"], "unconfirmed")

    def test_no_answer_is_unknown_and_holds_the_verb(self):
        self.scenario("silent")
        a = self.post("lock")
        self.c.json("POST", "/__dev/advance-clock", {"ms": 41_000})
        self.assertEqual(self.c.get(f"{B}/commands/{a['id']}")["status"], "unknown")
        self.refused(409, "pending_unknown", "lock")
        self.c.json("POST", "/__dev/advance-clock", {"ms": 121_000})
        self.post("lock")

    def test_the_steps_of_a_risky_command(self):
        self.scenario("steps")
        d = self.c.get(B + "/control")["steps"]
        self.assertEqual(d, {"password": True, "code": True, "car_code": True, "car_code_slot": True,
                             "outside_password": True, "outside": False, "set_by_admin": ["password", "car_code"]})
        self.assertEqual(self.refused(403, "step_needed", "unlock")["needs"], ["password", "code", "car_code"])
        self.refused(403, "step_failed", "unlock", confirm={"password": "wrong", "code": "111111"}, car_code="123456")
        right = {"password": "sentry-mate-dev", "code": "111111"}
        self.assertEqual(self.end(self.post("unlock", confirm=right, car_code="654321")["id"])["code"], "car_code_wrong")
        self.assertEqual(self.end(self.post("unlock", confirm=right, car_code="123456")["id"])["status"], "done")
        self.post("climate-on")  # a command that is not risky never asks

    def test_the_password_away_from_home(self):
        at, pw = "/api/v1/settings/car-control", {"confirm_password": "sentry-mate-dev"}
        self.scenario("outside")
        d = self.c.get(B + "/control")["steps"]
        self.assertEqual((d["password"], d["outside"], d["set_by_admin"]), (True, True, []))
        self.assertEqual(self.refused(403, "step_needed", "unlock")["needs"], ["password"])
        self.post("unlock", confirm={"password": "sentry-mate-dev"})
        self.post("climate-on")
        s = self.c.get(at)
        self.assertTrue(s["outside_password"])
        s = self.c.json("PUT", at, {"version": s["version"], "outside_password": False, **pw})
        self.assertFalse(s["outside_password"])
        self.assertEqual(self.c.get(B + "/control")["steps"]["password"], False)
        self.c.json("PUT", at, {"version": s["version"], "outside_password": True, **pw})

    def test_a_code_the_sentry_usb_asks_for(self):
        self.scenario("pi-car-code")
        self.assertEqual(self.end(self.post("unlock")["id"])["code"], "car_code_needed")
        self.assertTrue(self.c.get(B + "/control")["steps"]["car_code"])
        self.assertEqual(self.refused(403, "step_needed", "unlock")["needs"], ["car_code"])

    def test_pins_and_keys_are_not_kept(self):
        self.post("valet-mode", {"on": True, "pin": "4821"})
        self.assertNotIn("4821", json.dumps(self.c.get(B + "/commands")))

    def test_the_bad_signature_is_acknowledged(self):
        self.scenario("bad-signature")
        self.assertEqual([b["code"] for b in self.c.get(B + "/control")["banners"]], ["bad_signature", "not_in_history"])
        # nothing new goes out before, and the settings say what the Sentry USB's own switches are all the same
        self.refused(409, "bad_signature", "lock")
        pi = self.c.get("/api/v1/settings/car-control")["cars"][0]["pi"]
        self.assertEqual((pi["control_on"], pi["car_code_required"], pi["remote_start"]), (True, False, True))
        # without a word what it is about (an older page): the first of the two, then the other
        self.c.json("POST", B + "/control/acknowledge", {})
        self.assertEqual([b["code"] for b in self.c.get(B + "/control")["banners"]], ["not_in_history"])
        self.c.json("POST", B + "/control/acknowledge", {})
        self.assertEqual(self.c.get(B + "/control")["banners"], [])
        self.post("lock")

    def test_the_settings_say_the_sentry_usbs_own_switches(self):
        def pi(name):
            self.scenario(name)
            return self.c.get("/api/v1/settings/car-control")["cars"][0]["pi"]
        self.assertIsNone(pi("never-heard"))
        self.assertFalse(pi("pi-off")["control_on"])
        self.assertEqual(pi("few")["allow"], ["security", "comfort"])
        self.assertEqual((pi("steps")["car_code_required"], pi("steps")["car_code_slots"]), (True, 2))
        self.assertFalse(pi("offline")["online"])
        self.assertEqual([pi("ok")[k] for k in ("key_add", "key_remove", "key_temporary")], [True, True, True])

    def test_the_settings_say_what_is_wrong_with_the_link(self):
        def of(name):
            self.scenario(name)
            d = self.c.get("/api/v1/settings/car-control")
            c = d["cars"][0]
            return d["broker_on"], c["pairing"], c["login_ok"], (c["pi"] or {}).get("online")
        self.assertEqual(of("ok"), (True, "verified", True, True))
        self.assertEqual(of("broker-off"), (False, "verified", True, False))
        self.assertEqual(of("no-login"), (True, "verified", False, False))
        self.assertIsNone(self.c.get(B + "/control/pairing")["login"])
        self.assertEqual(of("not-verified"), (True, "pinned", True, None))
        self.assertEqual(of("ok"), (True, "verified", True, True))
        self.assertIsNone(self.c.get("/api/v1/settings/car-control")["cars"][1]["login_ok"])

    def test_the_pairing_and_the_risky_commands_of_an_account(self):
        cars = {c["car"]: c["pairing"] for c in self.c.get("/api/v1/accounts/a2/car-control")["cars"]}
        self.assertEqual(cars["c1"], "verified")
        self.scenario("not-verified")
        self.assertEqual({c["car"]: c["pairing"] for c in self.c.get("/api/v1/accounts/a2/car-control")["cars"]}["c1"], "pinned")
        self.scenario("ok")
        own = {c["car"]: c["risky"] for c in self.c.get("/api/v1/account/car-control")["cars"]}
        self.assertTrue(own["c1"])

    def test_events(self):
        self.scenario("ok")
        def told(events):
            return [(e["data"]["status"], (e["data"]["confirm"] or {}).get("state")) for e in events if e["event"] == "command"]
        threading.Timer(0.4, lambda: self.post("climate-on")).start()
        got = told(read_events(self.server.port, self.c.cookie, lambda es: len(told(es)) >= 3, seconds=6))
        self.assertEqual(got, [("accepted", None), ("done", None), ("done", "confirmed")])


class Driver(Case):
    server_args = {"control": "ok", "role": "watch", "freeze_clock": False}

    def test_whether_a_driver_may_open_the_car(self):
        for scenario, risky in (("comfort-only", False), ("viewer", False), ("ok", True)):
            self.scenario(scenario)
            own = {c["car"]: c["risky"] for c in self.c.get("/api/v1/account/car-control")["cars"]}
            self.assertEqual(own["c1"], risky, scenario)

    def test_a_driver_sees_its_own_commands_only(self):
        self.scenario("ok")
        d = self.c.get(B + "/control")
        self.assertEqual(d["role"], "driver")
        verbs = {v["verb"] for v in d["verbs"]}
        self.assertLessEqual({"lock", "unlock", "climate-on", "flash", "wake"}, verbs)
        self.assertFalse(verbs & {"honk", "remote-start", "valet-mode", "pin-to-drive", "volume"})
        rows = self.c.get(B + "/commands")["items"]
        self.assertEqual([r["verb"] for r in rows], ["trunk-open", "climate-set-temp"])
        self.assertTrue(all(r["actor"] is None for r in rows))
        log = self.c.get(B + "/control/pi-log")["items"]
        self.assertEqual({e["id"] for e in log}, {r["id"] for r in rows})
        self.assertEqual(self.refused(403, "not_allowed", "honk")["reason"], "group_not_granted")
        self.assertEqual(self.refused(403, "not_allowed", "valet-mode", {"on": False})["reason"], "admin_only")
        self.c.error("POST", B + "/control/acknowledge", 403, "not_allowed", body={})

    def test_a_driver_is_not_told_what_another_is_doing(self):
        self.scenario("ok")
        admin = self.server.client()
        admin.json("POST", "/api/v1/session", {"name": "admin", "password": "sentry-mate-dev"})
        a = self.post("sentry-off", c=admin)
        for _ in range(5):
            self.post("charge-start", c=admin)
        self.assertNotIn("verb", self.refused(409, "busy", "climate-on"))
        self.assertEqual(self.refused(409, "busy", "climate-on", c=admin)["verb"], "charge-start")
        self.end(a["id"], c=admin)

    def test_a_viewer_sees_the_car_and_no_commands(self):
        self.scenario("viewer")
        d = self.c.get(B + "/control")
        self.assertEqual((d["role"], d["verbs"]), ("viewer", []))
        self.assertTrue(d["car_state"]["locked"]["value"])
        self.assertEqual(self.c.get(B + "/commands")["items"], [])
        self.assertEqual(self.c.get(B + "/control/pi-log")["items"], [])
        logged = self.c.get(B + "/control/last-known")
        self.assertEqual(logged["fitted"], {"homelink": True, "rear_seat_heat": True})
        self.assertFalse({"gear", "amps_max", "asleep"} & set(logged["state"]))
        self.assertTrue(all(x["source"] == "smo" and x["at_ms"] < self.server.app.clock.now()
                            for x in logged["state"].values()))

    def test_without_a_grant_the_car_is_not_there(self):
        self.scenario("no-permission")
        self.assertEqual(self.c.get("/api/v1/account/car-control")["cars"], [])
        for path in ("/control", "/commands", "/control/pi-log", "/control/last-known"):
            self.c.error("GET", B + path, 404, "no_such_car")
        # (it may see the car, so a command is refused, not hidden: docs/ui-api.md, "Who sees what")
        self.assertEqual(self.refused(403, "not_allowed", "lock")["reason"], "group_not_granted")


if __name__ == "__main__":
    unittest.main()
