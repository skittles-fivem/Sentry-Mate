"""The full rebuild (docs/ui-api.md: /cars/{car}/full-rebuild, /system/full-rebuild): the password asked again, one
at a time, its progress on the virtual clock to the end, the audit entries, the notices, cancel, and the servers
that start with one running (--full-rebuild running), one that failed (failed) and one offered (offered)."""

from __future__ import annotations

from .helpers import ServerCase

PW = "sentry-mate-dev"
MIN = 60_000
KEYS = ("state", "id", "scope", "cars", "car", "cars_done", "cars_total", "reason", "phase", "logs", "days", "bytes",
        "percent", "rate_bytes_per_s", "rate_logs_per_s", "rate_days_per_s", "eta_ms", "speed", "started_ms", "finished_ms", "last_progress_ms", "stalled", "errors", "error",
        "by", "version", "causes", "hold", "cancelling", "history", "switch", "waiting_for", "worker_alive", "switch_unfinished", "car_progress")


class FullRebuild(ServerCase):
    def test_a_car_runs_to_the_end_once_at_a_time_with_the_password(self):
        idle = self.c.get("/api/v1/cars/c1/full-rebuild")
        for k in KEYS + ("this_car", "car_stale"):
            self.assertIn(k, idle)
        self.assertEqual(idle["state"], "idle")
        self.c.error("POST", "/api/v1/cars/c1/full-rebuild", 403, "password_needed", body={})
        self.c.error("POST", "/api/v1/cars/c1/full-rebuild", 403, "wrong_password", body={"confirm_password": "no"})
        s = self.c.json("POST", "/api/v1/cars/c1/full-rebuild", {"confirm_password": PW}, expect=202)
        self.assertEqual((s["state"], s["phase"], s["this_car"]), ("running", "copying", True))
        # a second ask joins it: one run
        j = self.c.json("POST", "/api/v1/system/full-rebuild", {"confirm_password": PW}, expect=202)
        self.assertEqual((j["joined"], j["id"], j["scope"]), (True, s["id"], "all"))
        self.assertEqual([c["code"] for c in j["causes"]], ["owner"])
        self.c.error("POST", "/api/v1/cars/c1/rebuild", 409, "full_rebuild_running", body={})
        notices = [n["code"] for n in self.c.get("/api/v1/notices")["items"]]
        self.assertIn("full_rebuild_running", notices)
        self.server.app.clock.advance(MIN)
        mid = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual(mid["phase"], "decoding")
        self.assertTrue(0 < mid["logs"]["done"] < mid["logs"]["total"], mid["logs"])
        self.assertGreater(mid["rate_bytes_per_s"], 0)
        self.assertGreater(mid["eta_ms"], 0)
        # every car now (the second ask joined): about three minutes a car
        self.server.app.clock.advance(3 * MIN * len(j["cars"]) + MIN)
        done = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual(done["state"], "done")
        self.assertEqual(done["logs"]["done"], done["logs"]["total"])
        self.assertIsNone(done["phase"])
        actions = [e for e in self.c.get("/api/v1/audit?limit=100")["items"]
                   if e["action"] == "car-full-rebuild" and e["at_ms"] >= s["started_ms"]]
        # the car's ask and every car's (on no car), each car's end on the car, the run's on no car
        self.assertEqual(len(actions), 2 + len(done["cars"]) + 1, actions)
        self.assertEqual(sum(1 for e in actions if e["target"] == "car:c1"), 2, actions)
        self.assertEqual(done["history"][0]["kind"], "full")
        self.assertEqual(done["history"][0]["state"], "done")
        self.c.error("DELETE", "/api/v1/system/full-rebuild", 409, "full_rebuild_not_running", body={})

    def test_the_days_count_up_while_the_logs_are_decoded(self):
        self.c.json("POST", "/api/v1/cars/c1/full-rebuild", {"confirm_password": PW}, expect=202)
        seen = []
        for _ in range(12):
            self.server.app.clock.advance(10_000)
            s = self.c.get("/api/v1/system/full-rebuild")
            if s["phase"] == "decoding":
                seen.append((s["logs"]["done"], s["days"]["done"], s["days"]["total"], s["car_progress"]["days"]["done"]))
        self.assertTrue(seen, "a look while decoding")
        self.assertEqual([x[1] for x in seen], sorted(x[1] for x in seen), "never back")
        late = seen[-1]
        self.assertTrue(0 < late[1] < late[2], seen)
        self.assertEqual(late[1], late[3], "the car's own days the same (one car)")

    def test_settings_turn_the_automatic_run_off(self):
        s = self.c.get("/api/v1/settings")
        self.assertTrue(s["full_rebuild"]["auto"])
        t = self.c.json("PATCH", "/api/v1/settings", {"version": s["version"], "full_rebuild": {"auto": False}})
        self.assertFalse(t["full_rebuild"]["auto"])
        self.assertFalse(self.c.get("/api/v1/system/full-rebuild")["version"]["auto"])
        self.c.json("PATCH", "/api/v1/settings", {"version": t["version"], "full_rebuild": {"auto": True}})


class FullRebuildRunning(ServerCase):
    server_args = {"full_rebuild": "running"}

    def test_one_is_under_way_and_can_be_cancelled(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual((s["state"], s["scope"], s["phase"]), ("running", "all", "decoding"))
        self.assertTrue(s["errors"], "a log it could not decode")
        self.assertFalse(s["stalled"])
        c = self.c.json("DELETE", "/api/v1/system/full-rebuild", {})
        self.assertEqual(c["state"], "cancelled")


class FullRebuildFailed(ServerCase):
    server_args = {"full_rebuild": "failed"}

    def test_it_failed_on_the_second_car_and_says_why(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual((s["state"], s["car"]), ("failed", "c2"))
        self.assertIn("no space left", s["error"])
        self.assertEqual(s["errors"][-1]["message"], s["error"])
        notices = [n["code"] for n in self.c.get("/api/v1/notices")["items"]]
        self.assertIn("full_rebuild_failed", notices)


class FullRebuildOffered(ServerCase):
    server_args = {"full_rebuild": "offered"}

    def test_a_car_made_with_an_older_decoding_is_offered(self):
        s = self.c.get("/api/v1/cars/c1/full-rebuild")
        self.assertEqual((s["state"], s["car_stale"], s["version"]["stale_cars"]), ("idle", True, ["c1"]))
        notices = [n["code"] for n in self.c.get("/api/v1/notices")["items"]]
        self.assertIn("full_rebuild_offered", notices)


class FullRebuildPlanned(ServerCase):
    server_args = {"full_rebuild": "planned"}

    def test_a_new_versions_run_waits_its_grace_and_can_be_put_off_paused_or_started_now(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual((s["state"], s["phase"], s["hold"]["kind"], s["reason"]), ("running", "queued", "grace", "version"))
        self.assertTrue(s["causes"][0]["text"].startswith("Server updated: positions are worked out differently"))
        self.assertTrue(s["causes"][0]["link"].endswith("docs/rebuilds.md#rules-2"))
        self.assertEqual(s["logs"]["done"], 0)
        n = [n for n in self.c.get("/api/v1/notices")["items"] if n["code"] == "full_rebuild_planned"]
        self.assertTrue(n and "start it now, tonight, or pause it" in n[0]["message"], n)
        self.c.error("PATCH", "/api/v1/system/full-rebuild", 422, "invalid", body={"when": "later"})
        p = self.c.json("PATCH", "/api/v1/system/full-rebuild", {"when": "pause"})
        self.assertEqual(p["hold"], {"kind": "paused", "until_ms": None})
        self.server.app.clock.advance(30 * MIN)
        self.assertEqual(self.c.get("/api/v1/system/full-rebuild")["logs"]["done"], 0, "paused: no progress")
        t = self.c.json("PATCH", "/api/v1/system/full-rebuild", {"when": "tonight"})
        self.assertEqual(t["hold"]["kind"], "tonight")
        now = self.c.json("PATCH", "/api/v1/system/full-rebuild", {"when": "now"})
        self.assertIsNone(now["hold"])
        self.server.app.clock.advance(30 * MIN)
        self.assertGreater(self.c.get("/api/v1/system/full-rebuild")["logs"]["done"], 0)
        self.assertEqual(len(s["history"]), 3)
        self.assertEqual([h["kind"] for h in s["history"]], ["positions", "inputs", "full"])
        self.assertTrue(all(h["took_ms"] > 0 and h["causes"] for h in s["history"]))
        self.c.json("DELETE", "/api/v1/system/full-rebuild", {})
        self.c.error("PATCH", "/api/v1/system/full-rebuild", 409, "full_rebuild_not_running", body={"when": "now"})


class FullRebuildPlannedAskedAgain(ServerCase):
    server_args = {"full_rebuild": "planned"}
    # (the planned run's cars take six hours each here)
    PER = 6 * 60 * MIN

    def test_a_car_asked_for_again_after_its_turn_has_a_turn_of_its_own(self):
        """An admin's ask for one car of the plan has it go first (each other car keeps its grace); asked for again
        once done, it is added with a turn of its own after the others: the run reads, and is not done before it."""
        sys = "/api/v1/system/full-rebuild"
        first = self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": PW}, expect=202)
        self.assertEqual(first["car"], "c2")
        self.server.app.clock.advance(self.PER + MIN)
        again = self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": PW}, expect=202)
        n = len(again["cars"])
        self.assertEqual((again["cars"].count("c2"), again["state"]), (2, "running"), again)
        # the cars before it, one turn each, then its own
        self.server.app.clock.advance((n - 2) * self.PER + MIN)
        s = self.c.get(sys)
        self.assertEqual((s["state"], s["car"], s["cars_done"]), ("running", "c2", n - 1), s)
        self.server.app.clock.advance(self.PER)
        self.assertEqual(self.c.get(sys)["state"], "done")


class FullRebuildPaused(ServerCase):
    server_args = {"full_rebuild": "paused"}

    def test_a_paused_run_after_a_cancelled_one_is_one_state(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual((s["state"], s["hold"]["kind"], s["cancelling"], s["id"]), ("running", "paused", False, "2"))
        self.assertEqual(s["history"][0]["state"], "cancelled")
        self.assertEqual(s["history"][0]["kind"], "full")
        # a paused run has no speed and no time left, and does not move
        self.assertEqual((s["eta_ms"], s["rate_logs_per_s"], s["rate_bytes_per_s"]), (None, None, None))
        before = s["logs"]["done"]
        self.server.app.clock.advance(30 * MIN)
        self.assertEqual(self.c.get("/api/v1/system/full-rebuild")["logs"]["done"], before)
        self.assertEqual(self.c.get("/api/v1/cars/c1/full-rebuild")["this_car"], True)


class FullRebuildSwitchWaiting(ServerCase):
    server_args = {"full_rebuild": "switch-waiting"}

    def test_a_switch_waiting_for_the_car_says_what_holds_it(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual((s["state"], s["phase"]), ("running", "switching"))
        self.assertEqual(s["switch"]["step"], "waiting_for_lock")
        self.assertIn("job 7", s["switch"]["waiting_for"])
        self.assertTrue(s["worker_alive"])
        self.assertTrue(s["stalled"])


class FullRebuildSwitchCopying(ServerCase):
    server_args = {"full_rebuild": "switch-copying"}

    def test_a_switch_copying_says_how_much(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual(s["switch"]["step"], "copying_series")
        self.assertGreater(s["switch"]["bytes_copied"], 0)
        self.assertFalse(s["stalled"])


class FullRebuildSwitchStopped(ServerCase):
    server_args = {"full_rebuild": "switch-stopped"}

    def test_a_worker_gone_is_said_and_started_again_now(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertIs(s["worker_alive"], False)
        self.assertEqual(s["switch"]["attempts"], 1)
        self.assertIsNotNone(s["switch"]["retry_at_ms"])
        self.assertFalse(s["stalled"])
        self.assertTrue(any("panicked at" in e["message"] for e in s["errors"]), s["errors"])
        t = self.c.json("PATCH", "/api/v1/system/full-rebuild", {"when": "now"})
        self.assertIs(t["worker_alive"], True)
        self.assertIsNone(t["switch"]["retry_at_ms"])


class FullRebuildSwitchFailed(ServerCase):
    server_args = {"full_rebuild": "switch-failed"}

    def test_a_run_failed_with_a_car_half_switched_says_so(self):
        s = self.c.get("/api/v1/system/full-rebuild")
        self.assertEqual(s["state"], "failed")
        self.assertIs(s["switch_unfinished"], True)
