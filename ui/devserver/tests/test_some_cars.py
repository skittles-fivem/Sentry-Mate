"""An admin of some cars (not every car) reads less of the server: the audit log, the connections overview, the
health, the network and the Wall Connector report, next to an admin who sees every car."""

from __future__ import annotations

from .helpers import ServerCase
from .test_live import read_events

BASE = "/api/v1/integrations/wall-connectors"
REP = "/api/v1/wall-connector-report"
NO_CAR_GROUPS = {"sign-ins", "accounts", "settings"}


class SomeCars(ServerCase):
    a = None

    def setUp(self):
        if self.a is None:
            type(self).a = self.limited_admin()  # an admin of Comet (c1) only

    def test_1_audit(self):
        every = self.walk("/api/v1/audit", limit=100)
        mine = []
        nxt = None
        while True:
            d = self.a.get("/api/v1/audit?limit=100" + (f"&after={nxt}" if nxt else ""))
            mine += d["items"]
            nxt = d["next"]
            if not nxt:
                break
        self.assertGreater(len(mine), 5)
        self.assertLess(len(mine), len(every))
        by_car = [e for e in mine if e["car"]]
        self.assertTrue(by_car)
        self.assertEqual({e["car"] for e in by_car}, {"c1"})
        for e in mine:
            if e["car"] is None:
                self.assertIn(e["group"], NO_CAR_GROUPS, e)
        self.assertTrue(any(e["car"] is None and e["group"] == "sign-ins" for e in mine))
        # the admin of every car reads the other cars' and the other groups' entries
        self.assertTrue(any(e["car"] in ("c2", "c3") for e in every))
        self.assertTrue(any(e["car"] is None and e["group"] == "integrations" for e in every))
        self.assertFalse(any(e["car"] is None and e["group"] == "integrations" for e in mine))
        # an account's entry reads as its code's own sentence alone (the stored one may name or count cars)
        from mockapi.audit import said_of
        acc_mine = [e for e in mine if e["group"] == "accounts"]
        self.assertTrue(acc_mine)
        for e in acc_mine:
            self.assertEqual(e["summary"], said_of(e["action"]), e)
        self.assertTrue(any(e["summary"] != said_of(e["action"]) for e in every if e["group"] == "accounts"))
        self.assertTrue(any(e["summary"] for e in mine if e["group"] != "accounts"))
        # a filter applies on top
        only = self.a.get("/api/v1/audit?group=integrations&limit=100")["items"]
        self.assertTrue(all(e["car"] == "c1" for e in only))

    def test_1b_audit_accounts_not_told_of(self):
        pw = "made-up-pass-9"
        mk = lambda n, cars, role="watch": self.c.json("POST", "/api/v1/accounts", {  # noqa: E731
            "name": n, "password": pw, "role": role, "cars": cars, "confirm_password": "sentry-mate-dev"}, expect=201)
        inside = mk("aud-inside", ["c1"])
        outside = mk("aud-outside", ["c2"])
        st = self.server.app.store
        outer = st.account_by_name("aud-outside")
        st.record(outer, "sign-in", "session:s9", "Signed in.")
        st.record(outer, "certificate-made", "settings:server", "A made-up change.")
        st.record(None, "certificate-made", "settings:server", "By the server.")
        self.assertTrue(inside["id"] and outside["id"])
        mine = self.a.get("/api/v1/audit?limit=200")["items"]
        every = self.c.get("/api/v1/audit?limit=200")["items"]
        self.assertTrue(any(e["target"] == "account:" + outside["id"] for e in every))
        self.assertFalse(any(e["target"] == "account:" + outside["id"] for e in mine))
        self.assertTrue(any(e["target"] == "account:" + inside["id"] for e in mine))
        self.assertFalse(any(e["group"] == "sign-ins" and e["account"] == "aud-outside" for e in mine))
        self.assertTrue(any(e["group"] == "sign-ins" and e["account"] == "aud-outside" for e in every))
        # another entry of an account not told of: neither who nor where; no actor stays as it is
        theirs = [e for e in mine if e["summary"] == "A made-up change."]
        self.assertEqual(len(theirs), 1)
        self.assertEqual((theirs[0]["account"], theirs[0]["address"]), (None, None))
        self.assertEqual(len([e for e in mine if e["summary"] == "By the server."]), 1)
        # the entries of an account they are told of (and their own) name it
        self.assertTrue(any(e["account"] == "fleet" for e in mine))
        self.assertFalse(any(e["account"] == "aud-outside" for e in mine))

    def test_2_overview(self):
        every = self.c.get("/api/v1/integrations/overview")
        mine = self.a.get("/api/v1/integrations/overview")
        kinds_every = {c["kind"] for c in every["connections"]}
        self.assertTrue({"tesla", "teslafi", "wall_connector", "teslamate_mqtt", "teslamate_db", "mqtt"} & kinds_every)
        self.assertGreater(len([c for c in every["connections"] if c["kind"] == "smo"]), 1)
        self.assertEqual({c["kind"] for c in mine["connections"]} - {"smo"}, {"tiles", "geocoding", "release_check"})
        self.assertEqual([c["car"] for c in mine["connections"] if c["kind"] == "smo"], ["c1"])
        ids = {c["id"] for c in mine["connections"]}
        self.assertTrue(all(p["connection"] in ids for p in mine["problems"]))
        counts = {}
        for c in mine["connections"]:
            counts[c["status"]] = counts.get(c["status"], 0) + 1
        self.assertEqual({k: v for k, v in mine["totals"].items() if v}, counts)
        self.assertEqual(sum(mine["totals"].values()), len(mine["connections"]))
        self.assertGreater(sum(every["totals"].values()), sum(mine["totals"].values()))

    def test_3_live_connections_event_filtered_for_some_cars(self):
        def heard(ev):
            return any(e["event"] == "connections" for e in ev)
        from .test_live_events import Ticking
        with Ticking(self.server.app, 5_000):
            # an admin of some cars hears it too, with their car's CAN Bridge row and the rows of no car alone
            theirs = read_events(self.server.port, self.a.cookie, heard, seconds=8)
            ev = read_events(self.server.port, self.c.cookie, heard, seconds=8)
        self.assertTrue(heard(ev))
        every = next(e for e in ev if e["event"] == "connections")["data"]
        self.assertTrue(any(c["kind"] == "tesla" for c in every["connections"]))
        mine = next(e for e in theirs if e["event"] == "connections")["data"]
        self.assertEqual({c["kind"] for c in mine["connections"]} - {"smo"}, {"tiles", "geocoding", "release_check"})
        self.assertEqual([c["car"] for c in mine["connections"] if c["kind"] == "smo"], ["c1"])
        self.assertEqual(sum(mine["totals"].values()), len(mine["connections"]))

    def test_4_health(self):
        every = self.c.get("/api/v1/system/health")
        mine = self.a.get("/api/v1/system/health")
        for k in ("tesla", "teslafi", "teslamate_local"):
            self.assertIsNotNone(every[k], k)
            self.assertIsNone(mine[k], k)
        self.assertIn("db", mine)
        # the data's counts, the engine's work, the timings and the cached cars are of every car
        for k in ("db", "timings_ms"):
            self.assertIsNotNone(every[k], k)
            self.assertIsNone(mine[k], k)
        self.assertIsNotNone(every["ingest"]["cached_cars"])
        self.assertIsNone(mine["ingest"]["cached_cars"])
        self.assertTrue(every["engine"] and every["engine"]["queued"] is not None)
        self.assertTrue(mine["engine"] and all(v is None for v in mine["engine"].values()))
        self.assertIsNotNone(mine["versions"]["server"])

    def test_5_network(self):
        every = {x["purpose"] for x in self.c.get("/api/v1/network")["outbound"]}
        mine = {x["purpose"] for x in self.a.get("/api/v1/network")["outbound"]}
        hidden = {"tesla", "teslafi", "teslamate_mqtt", "teslamate_db", "wall_connector"}
        self.assertEqual(hidden & every, hidden)
        self.assertEqual(hidden & mine, set())
        self.assertEqual(mine, every - hidden)
        mqtt = lambda c: next(x for x in c.get("/api/v1/network")["outbound"] if x["purpose"] == "mqtt")  # noqa: E731
        self.assertIsNone(mqtt(self.a)["last_used_ms"])
        self.assertEqual(mqtt(self.a)["enabled"], mqtt(self.c)["enabled"])
        if mqtt(self.c)["enabled"]:
            self.assertIsNotNone(mqtt(self.c)["last_used_ms"])

    def test_5b_mqtt_status(self):
        """The MQTT publisher's counters and its last error move as any car's values go out: null for an admin of some
        cars, as the server."""
        every = self.c.get("/api/v1/settings/mqtt/status")
        mine = self.a.get("/api/v1/settings/mqtt/status")
        for k in ("delivered", "waiting", "dropped"):
            self.assertIsInstance(every[k], int, k)
        for k in ("delivered", "waiting", "dropped", "last_error", "last_error_message", "last_error_ms"):
            self.assertIsNone(mine[k], k)
        self.assertEqual((mine["enabled"], mine["connected"]), (every["enabled"], every["connected"]))

    def test_6_wall_connector_report(self):
        every = self.c.get(REP)
        self.assertEqual({x["id"] for x in every["all_connectors"]}, {"wc1", "wc2", "wc3"})
        self.assertIsNotNone(every["unknown"])
        mine = self.a.get(REP)
        self.assertEqual({x["id"] for x in mine["all_connectors"]}, {"wc2", "wc3"})  # wc1 charges Maple only
        self.assertEqual({x["id"] for x in mine["connectors"]}, {"wc2", "wc3"})
        self.assertIsNone(mine["unknown"])
        self.assertTrue(all(x["car"] == "c1" for x in mine["items"]))
        self.assertTrue(mine["items"])
        self.assertEqual([c["car"] for c in mine["cars"]], ["c1"])
        self.assertTrue(all("unknown" not in b["by_car"] for b in mine["buckets"]))
        self.assertEqual(mine["totals"]["sessions"], len(mine["items"]))
        self.assertGreater(every["totals"]["sessions"], mine["totals"]["sessions"])
        self.assertEqual(len(self.a.get(REP + "?connector=wc2")["items"]), len(mine["items"]))
        self.a.error("GET", REP + "?connector=wc1", 404, "no_such_wall_connector")
        self.assertEqual(self.c.get(REP + "?connector=wc1")["connector"], "wc1")

    def test_7_assign_session_car(self):
        items = self.c.get(REP + "?connector=wc2")["items"]
        own = next(x for x in items if x["car"] == "c1")
        other = next(x for x in items if x["car"] == "c2")
        unk = next(x for x in items if x["car"] is None)
        path = lambda x, wc="wc2": f"{BASE}/{wc}/sessions/{x['session']}/car"  # noqa: E731
        # a connector they cannot see, a session of another car, a session of no known car
        self.a.error("PUT", f"{BASE}/wc1/sessions/s/car", 404, "no_such_wall_connector", body={"car": "c1"})
        self.a.error("PUT", path(other), 404, "no_such_session", body={"car": "c1"})
        self.a.error("PUT", path(unk), 404, "no_such_session", body={"car": "c1"})
        self.a.error("PUT", f"{BASE}/wc2/sessions/nope/car", 404, "no_such_session", body={"car": "c1"})
        # their own car's session: allowed
        d = self.a.json("PUT", path(own), {"car": "c1"})
        self.assertEqual((d["car"], d["assigned"]), ("c1", True))
        # once given to another car it is no longer theirs to change; the admin of every car can still
        self.c.json("PUT", path(own), {"car": "c2"})
        self.a.error("PUT", path(own), 404, "no_such_session", body={"car": "c1"})
        self.c.json("PUT", path(own), {"car": None})
        # the admin of every car sees every connector and session
        self.c.json("PUT", path(unk), {"car": "c3"})
        self.c.json("PUT", path(unk), {"car": None})

    def test_7b_notices_of_other_cars(self):
        every = {n["code"]: n for n in self.c.get("/api/v1/notices")["items"]}
        mine = self.a.get("/api/v1/notices")["items"]
        for n in mine:
            self.assertFalse(n["code"].startswith("full_rebuild_"), n)
            d = n.get("detail") or {}
            for c in [d.get("car")] + [f.get("car") for f in d.get("files", [])]:
                self.assertIn(c, (None, "c1"), n)
        # (the mock's damaged-drives notice is of Comet, c1: theirs)
        if "data_repaired" in every:
            self.assertEqual(every["data_repaired"]["detail"].get("car") == "c1",
                             any(n["code"] == "data_repaired" for n in mine))

    def test_8_full_rebuild(self):
        from mockapi.resources.fullrebuild import shown_for
        pw = {"confirm_password": "sentry-mate-dev"}
        sys = "/api/v1/system/full-rebuild"
        # idle: nothing to hide but the counts
        idle = self.a.get(sys)
        self.assertIsNone(idle["cars_done"])
        self.assertIsNone(idle["cars_total"])
        # a run of every car: an admin of some cars reads their car alone, with no count
        self.c.json("POST", sys, pw, expect=202)
        try:
            every = self.c.get(sys)
            self.assertGreater(len(every["cars"]), 1)
            self.assertIsNotNone(every["cars_total"])
            for path in (sys, "/api/v1/cars/c1/full-rebuild"):
                mine = self.a.get(path)
                self.assertEqual(mine["cars"], ["c1"])
                self.assertEqual(mine["state"], "running")
                self.assertIsNone(mine["cars_done"])
                self.assertIsNone(mine["cars_total"])
                self.assertTrue(all(h["cars"] == [c for c in h["cars"] if c == "c1"] for h in mine["history"]))
                self.assertTrue(set(mine["version"]["stale_cars"]) <= {"c1"})
            self.assertTrue(any(len(h["cars"]) > 1 for h in every["history"]))
            # the run as a whole is not theirs to start, put off or cancel; a car's is
            self.a.error("POST", sys, 403, "not_allowed", body={"confirm_password": "made-up-pass-9"})
            self.a.error("PATCH", sys, 403, "not_allowed", body={"when": "pause"})
            self.a.error("DELETE", sys, 403, "not_allowed", body={})
            self.assertEqual(self.c.get(sys)["state"], "running")
            own = {"confirm_password": "made-up-pass-9"}
            self.a.error("POST", "/api/v1/cars/c2/full-rebuild", 404, "no_such_car", body=own)
            self.assertEqual(self.a.json("POST", "/api/v1/cars/c1/full-rebuild", own, expect=202)["cars"], ["c1"])
        finally:
            self.c.json("DELETE", sys, {})
        # the filter itself
        own = {"logs": {"done": 3, "total": 10, "failed": 0}, "days": {"done": 0, "total": 4},
               "bytes": {"done": 30, "total": 100, "copied": 0}, "percent": 30}
        v = {"cars": ["c1", "c2"], "car": "c2", "cars_done": 1, "cars_total": 2,
             "errors": [{"car": "c2", "message": "x"}, {"car": "c1", "message": "y"}, {"car": None, "message": "z"}],
             "version": {"stale_cars": ["c2", "c1"]}, "history": [{"cars": ["c1", "c2"]}], "percent": 40,
             "logs": {"done": 13, "total": 30, "failed": 0}, "days": {"done": 1, "total": 9},
             "bytes": {"done": 130, "total": 300, "copied": 5}, "rate_logs_per_s": 2.0, "eta_ms": 9, "speed": {"x": 1},
             "waiting_for": "the car", "switch": {"step": "records"}, "worker_alive": True, "switch_unfinished": True,
             "car_progress": dict(own, percent=55)}
        sees = lambda c: c == "c1"  # noqa: E731
        # the car under way is hidden: nothing of its live work, no counts
        s = shown_for(sees, v)
        self.assertEqual((s["cars"], s["car"], s["cars_done"], s["cars_total"]), (["c1"], None, None, None))
        self.assertEqual(s["errors"], [{"car": "c1", "message": "y"}])
        self.assertEqual(s["version"]["stale_cars"], ["c1"])
        self.assertEqual(s["history"][0]["cars"], ["c1"])
        self.assertEqual((s["waiting_for"], s["switch"], s["worker_alive"], s["switch_unfinished"], s["car_progress"]),
                         (None, None, None, False, None))
        self.assertEqual((s["percent"], s["rate_logs_per_s"], s["eta_ms"], s["speed"]), (None, None, None, None))
        self.assertEqual((s["logs"], s["days"]), ({"done": 0, "total": 0, "failed": 0}, {"done": 0, "total": 0}))
        # their car is under way, another is on the run: its own progress stands for the run's
        w = shown_for(sees, dict(v, car="c1"))
        self.assertEqual((w["logs"], w["days"], w["bytes"], w["percent"]), (own["logs"], own["days"], own["bytes"], 55))
        self.assertEqual(w["car_progress"]["percent"], 55)
        self.assertEqual((w["rate_logs_per_s"], w["eta_ms"], w["speed"]), (2.0, 9, {"x": 1}))
        self.assertEqual((w["waiting_for"], w["worker_alive"], w["switch_unfinished"]), ("the car", True, True))
        # every car of the run is theirs: the run as it is
        z = shown_for(sees, dict(v, cars=["c1"], car="c1"))
        self.assertEqual((z["percent"], z["logs"]["total"], z["car_progress"]["percent"]), (40, 30, 55))
        # a run of none of their cars
        n = shown_for(lambda c: False, v)
        self.assertEqual((n["state"] if "state" in n else "idle", n["car_progress"], n["waiting_for"], n["switch"],
                          n["worker_alive"], n["switch_unfinished"]), ("idle", None, None, None, None, False))
        self.assertEqual(shown_for(lambda c: True, v)["car"], "c2")
        self.assertEqual(shown_for(lambda c: True, v)["car_progress"]["percent"], 55)

    def test_8a_live_step_and_past_run_with_another_car(self):
        from mockapi.resources.fullrebuild import shown_for
        base = {"cars": ["c1", "c2"], "car": "c2", "cars_done": 1, "cars_total": 2, "errors": [],
                "version": {"stale_cars": []}, "percent": 40, "phase": "windows", "last_progress_ms": 5000,
                "stalled": True, "logs": {"done": 1, "total": 3, "failed": 0}, "days": {"done": 0, "total": 1},
                "bytes": {"done": 0, "total": 1, "copied": 0}, "car_progress": None,
                "history": [{"cars": ["c1", "c2"], "logs": {"done": 3}, "took_ms": 90, "started_ms": 10, "finished_ms": 99},
                            {"cars": ["c1"], "logs": {"done": 1}, "took_ms": 40, "started_ms": 20, "finished_ms": 60},
                            {"cars": ["c2"], "logs": {"done": 2}, "took_ms": 30, "started_ms": 30, "finished_ms": 70}]}
        sees = lambda c: c == "c1"  # noqa: E731
        s = shown_for(sees, base)
        self.assertEqual((s["phase"], s["last_progress_ms"], s["stalled"]), (None, None, False))
        self.assertEqual(len(s["history"]), 2)
        mixed, own = s["history"]
        self.assertEqual(mixed["cars"], ["c1"])
        self.assertEqual((mixed["logs"], mixed["took_ms"], mixed["started_ms"]), (None, None, None))
        self.assertEqual(mixed["finished_ms"], 99)
        self.assertEqual((own["logs"], own["took_ms"], own["started_ms"]), ({"done": 1}, 40, 20))
        # their own car under way: its step stands
        w = shown_for(sees, dict(base, car="c1"))
        self.assertEqual((w["phase"], w["last_progress_ms"], w["stalled"]), ("windows", 5000, True))

    def test_8c_no_starter(self):
        """Who started a full rebuild is an account an admin of some cars may not be told of: no `by`."""
        from mockapi.resources.fullrebuild import shown_for
        base = {"cars": ["c1", "c2"], "car": "c1", "cars_done": 0, "cars_total": 2, "errors": [], "by": "dev",
                "version": {"stale_cars": []}, "history": [], "logs": {"done": 1, "total": 2, "failed": 0},
                "days": {"done": 0, "total": 0}, "bytes": {"done": 0, "total": 0, "copied": 0}, "car_progress": None}
        for cars, car in ((["c1", "c2"], "c1"), (["c1"], "c1"), (["c2"], "c2")):
            self.assertIsNone(shown_for(lambda c: c == "c1", dict(base, cars=cars, car=car))["by"], cars)

    def test_8d_causes_name_no_one_and_no_other_cars_ask(self):
        """Nor do the causes name who asked (another admin's ask reads "Asked for by an admin"), in the run or its
        history; a run, or a past one, with a car they do not see has none (another car's ask)."""
        from mockapi.resources.fullrebuild import shown_for
        owner = lambda who: {"code": "owner", "text": f"Asked for by {who}", "link": None}  # noqa: E731
        neutral = {"code": "owner", "text": "Asked for by an admin", "link": None}
        gps = {"code": "gps_layout", "text": "The car's GPS layout changed: its positions are read again", "link": None}
        update = {"code": "server_update", "text": "Server updated: made up", "link": "https://example.com/x"}
        base = {"cars": ["c1"], "car": "c1", "cars_done": 0, "cars_total": 1, "errors": [], "by": "alice",
                "version": {"stale_cars": []}, "logs": {"done": 1, "total": 2, "failed": 0},
                "days": {"done": 0, "total": 0}, "bytes": {"done": 0, "total": 0, "copied": 0}, "car_progress": None,
                "causes": [owner("alice"), owner("bob"), gps],
                "history": [{"cars": ["c1"], "causes": [owner("alice"), gps], "started_ms": 1, "finished_ms": 2},
                            {"cars": ["c1", "c2"], "causes": [update, gps, owner("bob")], "started_ms": 1,
                             "finished_ms": 2}]}
        sees = lambda c: c == "c1"  # noqa: E731
        v = shown_for(sees, base)
        self.assertEqual(v["causes"], [neutral, gps])
        self.assertEqual(v["history"][0]["causes"], [neutral, gps])
        self.assertEqual(v["history"][1]["causes"], [])
        for name in ("alice", "bob", "Server updated"):
            self.assertNotIn(name, repr(v), name)
        mixed = shown_for(sees, dict(base, cars=["c1", "c2"]))
        self.assertEqual(mixed["causes"], [])
        self.assertNotIn("alice", repr(mixed))

    def test_8e_joining_a_run_of_another_car_says_nothing_of_it(self):
        """Their car's ask while a run of a car they do not see is under way joins it, but tells them nothing of that
        run: not that it joined one, nor when it began, why, or who asked."""
        sys = "/api/v1/system/full-rebuild"
        self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
        try:
            self.assertEqual(self.a.get(sys)["state"], "idle")
            mine = self.a.json("POST", "/api/v1/cars/c1/full-rebuild", {"confirm_password": "made-up-pass-9"},
                               expect=202)
            self.assertEqual(self.c.get(sys)["cars"], ["c2", "c1"])
            self.assertFalse(mine["joined"])
            self.assertEqual((mine["cars"], mine["started_ms"], mine["reason"], mine["causes"], mine["by"]),
                             (["c1"], None, None, [], None))
            again = self.a.get(sys)
            self.assertEqual((again["started_ms"], again["reason"], again["causes"]), (None, None, []))
        finally:
            self.c.json("DELETE", sys, {})

    def test_8f_a_run_of_another_car_refuses_no_rebuild_of_theirs(self):
        """A full rebuild of a car they do not see refuses no rebuild of their car (a 409 would tell them when that run
        starts and ends); the admin who sees every car is refused as before."""
        sys = "/api/v1/system/full-rebuild"
        self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
        try:
            self.c.error("POST", "/api/v1/cars/c1/rebuild", 409, "full_rebuild_running", body={})
            self.assertEqual(self.a.json("POST", "/api/v1/cars/c1/rebuild", {})["status"], "done")
        finally:
            self.c.json("DELETE", sys, {})

    def test_8b_car_progress_of_a_running_run(self):
        sys = "/api/v1/system/full-rebuild"
        self.assertIsNone(self.c.get(sys)["car_progress"])
        self.c.json("POST", sys, {"confirm_password": "sentry-mate-dev"}, expect=202)
        try:
            every = self.c.get(sys)
            cp = every["car_progress"]
            self.assertEqual(set(cp), {"logs", "days", "bytes", "percent"})
            self.assertLessEqual(cp["logs"]["done"], cp["logs"]["total"])
            mine = self.a.get(sys)
            if every["car"] == "c1":
                self.assertEqual(mine["car_progress"], cp)
            else:
                self.assertIsNone(mine["car_progress"])
                self.assertIsNone(mine["percent"])
        finally:
            self.c.json("DELETE", sys, {})

    def test_9_live_job_event(self):
        from .test_live_events import Ticking

        def heard(ev):
            return any(e["event"] == "job" and e["data"]["kind"] == "full_rebuild" for e in ev) and any(e["event"] == "storage" for e in ev)

        def kinds(ev):
            return {e["data"]["kind"] for e in ev if e["event"] == "job"}

        self.c.json("POST", "/api/v1/system/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
        try:
            with Ticking(self.server.app, 5_000):
                theirs = read_events(self.server.port, self.a.cookie, heard, seconds=8)
                every = read_events(self.server.port, self.c.cookie, heard, seconds=8)
        finally:
            self.c.json("DELETE", "/api/v1/system/full-rebuild", {})
        self.assertIn("full_rebuild", kinds(theirs))
        self.assertEqual(kinds(theirs), {"full_rebuild"})
        st = next(e for e in theirs if e["event"] == "job")["data"]["status"]
        self.assertEqual(st["cars"], ["c1"])
        self.assertIsNone(st["cars_total"])
        full = next(e for e in every if e["event"] == "job" and e["data"]["kind"] == "full_rebuild")["data"]["status"]
        self.assertGreater(len(full["cars"]), 1)

    def test_9b_another_cars_live_figures_send_no_frame(self):
        """A change of another car's alone sends an admin of some cars no new `job` or `connections` frame (one for
        each would tell them when that car is busy), and a run of none of their cars has no id in the event."""
        st, hub = self.server.app.store, self.server.app.events
        acc = st.account_by_name("fleet")
        s = hub.subscribe({"account": acc, "token": "test-shown"})
        try:
            for done in (10, 20, 30):
                status = {"state": "running", "id": "9137", "scope": "car", "cars": ["c2"], "car": "c2",
                          "cars_done": 0, "cars_total": 1, "reason": "owner", "phase": "decoding",
                          "logs": {"done": done, "total": 100, "failed": 0}, "days": {"done": 0, "total": 0},
                          "bytes": {"done": done, "total": 100, "copied": 0}, "percent": done,
                          "rate_bytes_per_s": None, "rate_logs_per_s": None, "rate_days_per_s": None, "eta_ms": None,
                          "speed": None, "started_ms": 1, "finished_ms": None, "last_progress_ms": done,
                          "stalled": False, "errors": [], "error": None, "by": "dev", "causes": [], "hold": None,
                          "cancelling": False, "switch": None, "waiting_for": None, "worker_alive": True,
                          "switch_unfinished": False, "car_progress": None, "history": [],
                          "version": {"server": "x", "stale_cars": [], "auto": True}}
                hub.publish("job", {"kind": "full_rebuild", "id": "9137", "status": status}, admins_only=True)
                hub.publish("connections", {"read_ms": done, "problems": [], "totals": {"ok": 1},
                                            "connections": [{"kind": "tesla", "id": "tesla:1", "status": "ok",
                                                             "count": done}]}, admins_only=True)
            got = []
            while not s.q.empty():
                got.append(s.q.get_nowait())
        finally:
            hub.unsubscribe(s)
        self.assertEqual([e for e, _ in got].count("job"), 1, got)
        self.assertEqual([e for e, _ in got].count("connections"), 1, got)
        self.assertNotIn("9137", repr(got))
        job = next(d for e, d in got if e == "job")
        self.assertEqual((job["id"], job["status"]["state"]), ("", "idle"))
        self.assertNotIn("tesla:1", repr(got))


    def test_9c_a_change_of_their_cars_sends_their_filtered_figures_again(self):
        """The filtered figures last sent are forgotten when their cars change (as the server): after a while with
        every car (unfiltered frames), back to their car, the next one goes out although it reads as the one before."""
        st, hub = self.server.app.store, self.server.app.events
        acc = st.account_by_name("fleet")
        s = hub.subscribe({"account": acc, "token": "test-shown-cars"})

        def conns(n):
            hub.publish("connections", {"read_ms": n, "problems": [], "totals": {"ok": 1},
                                        "connections": [{"kind": "tesla", "id": "tesla:1", "status": "ok"}]},
                        admins_only=True)

        def cars(v):
            a = self.c.get(f"/api/v1/accounts/{acc['id']}")
            self.c.json("PATCH", f"/api/v1/accounts/{acc['id']}",
                        {"version": a["version"], "cars": v, "confirm_password": "sentry-mate-dev"})
        try:
            conns(1)
            cars("all")
            conns(2)
            cars(["c1"])
            conns(3)
            got = []
            while not s.q.empty():
                got.append(s.q.get_nowait())
        finally:
            hub.unsubscribe(s)
            if acc["cars"] != ["c1"]:
                cars(["c1"])
        # their own (no row), every car's, and their own again
        self.assertEqual([e for e, _ in got].count("connections"), 3, got)


class SomeCarsAccounts(ServerCase):
    """An admin of some cars is told only of accounts whose cars are a list of cars they all see."""

    a = None
    PW = "made-up-pass-9"

    def setUp(self):
        if self.a is None:
            type(self).a = self.limited_admin("fleet-acc")

    def make(self, name, cars, role="watch"):
        return self.c.json("POST", "/api/v1/accounts", {"name": name, "password": self.PW, "role": role, "cars": cars,
                                                        "confirm_password": "sentry-mate-dev"}, expect=201)

    def test_1_list_and_one(self):
        inside = self.make("wow-inside", ["c1"])
        other = self.make("wow-other", ["c2"])
        mixed = self.make("wow-mixed", ["c1", "c2"])
        everyone = self.make("wow-every", "all")
        d = self.a.get("/api/v1/accounts?limit=100")
        ids = {x["id"] for x in d["items"]}
        self.assertIsNone(d["total"])
        self.assertIn(inside["id"], ids)
        self.assertTrue(ids.isdisjoint({other["id"], mixed["id"], everyone["id"]}))
        self.assertTrue(all(x["cars"] != "all" and set(x["cars"]) <= {"c1"} for x in d["items"]))
        self.assertIn(next(x["id"] for x in d["items"] if x["name"] == "fleet-acc"), ids)  # their own
        self.assertIsNotNone(self.c.get("/api/v1/accounts?limit=100")["total"])
        self.a.get(f"/api/v1/accounts/{inside['id']}")
        for hidden in (other, mixed, everyone):
            self.a.error("GET", f"/api/v1/accounts/{hidden['id']}", 404, "no_such_account")
            self.a.error("PATCH", f"/api/v1/accounts/{hidden['id']}", 404, "no_such_account",
                         body={"version": hidden["version"], "name": "zz"})
            self.a.error("DELETE", f"/api/v1/accounts/{hidden['id']}", 404, "no_such_account",
                         body={"confirm_password": self.PW})
            self.a.error("DELETE", f"/api/v1/accounts/{hidden['id']}/two-step", 404, "no_such_account",
                         body={"confirm_password": self.PW})
        gone = self.a.error("GET", "/api/v1/accounts/a999999", 404, "no_such_account")[0]
        self.assertEqual(gone, self.a.error("GET", f"/api/v1/accounts/{other['id']}", 404, "no_such_account")[0])

    def test_2_cars_they_give(self):
        for body in ({}, {"cars": "all"}, {"cars": ["c2"]}, {"cars": ["c1", "c2"]}):
            e, _ = self.a.error("POST", "/api/v1/accounts", 422, "invalid", body={
                "name": "wow-new", "password": self.PW, "role": "watch", "confirm_password": self.PW, **body})
            self.assertEqual(e["fields"]["cars"], "Pick cars you see: an admin of some cars gives an account only those.")
        made = self.a.json("POST", "/api/v1/accounts", {"name": "wow-new", "password": self.PW, "role": "watch",
                                                        "cars": ["c1"], "confirm_password": self.PW}, expect=201)
        self.assertEqual(made["cars"], ["c1"])
        for cars in ("all", ["c2"]):
            self.a.error("PATCH", f"/api/v1/accounts/{made['id']}", 422, "invalid",
                         body={"version": made["version"], "cars": cars, "confirm_password": self.PW})
        me = next(x for x in self.a.get("/api/v1/accounts?limit=100")["items"] if x["name"] == "fleet-acc")
        self.a.error("PATCH", f"/api/v1/accounts/{me['id']}", 422, "invalid",
                     body={"version": me["version"], "cars": "all", "confirm_password": self.PW})
        ok = self.a.json("PATCH", f"/api/v1/accounts/{made['id']}", {"version": made["version"], "name": "wow-renamed",
                                                                      "confirm_password": self.PW})
        self.assertEqual(ok["name"], "wow-renamed")
        self.a.json("DELETE", f"/api/v1/accounts/{made['id']}", {"confirm_password": self.PW})

    def test_2b_a_hidden_car_answers_as_a_missing_one(self):
        """A car they do not see, given to an account they make or change, answers as one that does not exist (as the
        server: a different answer would tell them which ids are cars)."""
        def made(cars):
            return self.a.error("POST", "/api/v1/accounts", 422, "invalid", body={
                "name": "wow-cars", "password": self.PW, "role": "watch", "cars": cars, "confirm_password": self.PW})[0]
        self.assertEqual(made(["c2"]), made(["c99"]))
        acc = self.a.json("POST", "/api/v1/accounts", {"name": "wow-cars", "password": self.PW, "role": "watch",
                                                       "cars": ["c1"], "confirm_password": self.PW}, expect=201)
        try:
            def changed(cars):
                return self.a.error("PATCH", f"/api/v1/accounts/{acc['id']}", 422, "invalid", body={
                    "version": acc["version"], "cars": cars, "confirm_password": self.PW})[0]
            self.assertEqual(changed(["c1", "c2"]), changed(["c1", "c99"]))
        finally:
            self.a.json("DELETE", f"/api/v1/accounts/{acc['id']}", {"confirm_password": self.PW})

    def test_2c_a_name_in_use_says_nothing_of_whose(self):
        """A name is one per server, also of an account they are not told of: refused (409 name_taken) with the same
        words whoever has it, saying nothing of an account or whose it is (as the server)."""
        from mockapi.resources.auth import NAME_IN_USE
        self.make("wow-hidden-name", ["c2"])
        self.assertEqual(NAME_IN_USE, "That name can't be used here: pick another.")
        errs = []
        for name in ("wow-hidden-name", "fleet-acc"):
            e = self.a.error("POST", "/api/v1/accounts", 409, "name_taken", body={
                "name": name, "password": self.PW, "role": "watch", "cars": ["c1"], "confirm_password": self.PW})[0]
            self.assertEqual(e["message"], NAME_IN_USE)
            self.assertNotIn(name, e["message"])
            errs.append(e)
        self.assertEqual(errs[0], errs[1])

    def test_3_storage_is_for_every_car(self):
        for m, p in (("GET", "/api/v1/system/storage"), ("GET", "/api/v1/system/storage/detail"),
                     ("POST", "/api/v1/system/storage/compact")):
            self.a.error(m, p, 403, "not_allowed", body={} if m == "POST" else None)
            self.c.request(m, p, {} if m == "POST" else None)
        self.c.get("/api/v1/system/storage")
        self.c.get("/api/v1/system/storage/detail")

    def test_4_storage_event_only_for_every_car(self):
        from .test_live_events import Ticking
        with Ticking(self.server.app, 5_000):
            theirs = read_events(self.server.port, self.a.cookie, lambda ev: any(e["event"] == "job" for e in ev), seconds=8)
            every = read_events(self.server.port, self.c.cookie, lambda ev: any(e["event"] == "storage" for e in ev), seconds=8)
        self.assertFalse(any(e["event"] == "storage" for e in theirs))
        self.assertTrue(any(e["event"] == "storage" for e in every))


class SomeCarsWallConnectors(ServerCase):
    """An admin of some cars reads only the Wall Connectors that name cars, all of them theirs, and changes none."""

    BASE = "/api/v1/integrations/wall-connectors"
    a = None

    def setUp(self):
        if self.a is None:
            type(self).a = self.limited_admin("fleet-wc")

    def test_1_reads_only_their_own_cars_connectors(self):
        every = {w["id"]: w for w in self.c.get(self.BASE)["items"]}
        mine = {w["id"] for w in self.a.get(self.BASE)["items"]}
        want = {i for i, w in every.items() if w["cars"] and all(c == "c1" for c in w["cars"])}
        self.assertEqual(mine, want)
        hidden = [i for i in every if i not in mine]
        self.assertTrue(hidden)
        for i in hidden:
            for path in (f"{self.BASE}/{i}", f"{self.BASE}/{i}/readings", f"{self.BASE}/{i}/sessions"):
                self.a.error("GET", path, 404, "no_such_wall_connector")
        for n in self.a.get("/api/v1/notices")["items"]:
            self.assertFalse(n["code"].startswith("wall_connector_"), n)

    def test_2_changes_none(self):
        mine = [w["id"] for w in self.a.get(self.BASE)["items"]]
        self.a.error("POST", self.BASE, 403, "not_allowed", body={"name": "X", "host": "192.0.2.77", "confirm_password": "x"})
        self.a.error("POST", self.BASE + "/test", 403, "not_allowed", body={"host": "192.0.2.77"})
        for i in mine:
            self.a.error("PATCH", f"{self.BASE}/{i}", 403, "not_allowed", body={"version": 1, "paused": True})

class SomeCarsStreamDeck(ServerCase):
    """The server's one Stream Deck link: an admin of some cars sees only its cars they see, and while it reads
    another car not when it was made, and may neither make a new link nor turn it off (as the server)."""

    BASE = "/api/v1/integrations/stream-deck"
    PW = "made-up-pass-9"

    def test_1_a_link_of_another_car(self):
        a = self.limited_admin("fleet-deck")
        self.c.json("POST", self.BASE, {"cars": ["c1", "c2"], "confirm_password": "sentry-mate-dev"}, expect=201)
        try:
            mine = a.get(self.BASE)
            self.assertTrue(mine["enabled"])
            self.assertEqual([c["id"] for c in mine["cars"]], ["c1"])
            self.assertEqual((mine["made_ms"], mine["changeable"]), (None, False))
            a.error("POST", self.BASE, 403, "not_allowed", body={"cars": ["c1"], "confirm_password": self.PW})
            a.error("DELETE", self.BASE, 403, "not_allowed", body={})
            every = self.c.get(self.BASE)
            self.assertEqual([c["id"] for c in every["cars"]], ["c1", "c2"])
            self.assertTrue(every["changeable"])
            # a link of their car alone: theirs
            self.c.json("POST", self.BASE, {"cars": ["c1"], "confirm_password": "sentry-mate-dev"}, expect=201)
            mine = a.get(self.BASE)
            self.assertTrue(mine["changeable"])
            self.assertIsNotNone(mine["made_ms"])
            a.json("DELETE", self.BASE, {})
            a.json("POST", self.BASE, {"cars": ["c1"], "confirm_password": self.PW}, expect=201)
        finally:
            if self.c.get(self.BASE)["enabled"]:
                self.c.json("DELETE", self.BASE, {})
