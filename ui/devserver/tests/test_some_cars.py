"""An admin of some cars (not every car) reads less of the server: the audit log, the connections overview, the
health, the network and the Wall Connector report, next to an admin who sees every car."""

from __future__ import annotations

import json

from .helpers import ServerCase
from .test_live import nows_for, read_events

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
        self.assertEqual({c["kind"] for c in mine["connections"]} - {"smo"}, {"release_check"})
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
        self.assertEqual({c["kind"] for c in mine["connections"]} - {"smo"}, {"release_check"})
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
        # where the broker is: for an admin who sees every car
        self.assertIsNotNone(every["broker"])
        self.assertEqual((mine["broker"], mine["tls"]), (None, None))

    def test_5c_key_notices_and_the_two_step_rule(self):
        """Where the vault's keys lie and the two-step rule of every account are an admin's who sees every car."""
        codes = lambda c: {n["code"] for n in c.get("/api/v1/notices")["items"]}  # noqa: E731
        self.assertIn("recovery_key_unsaved", codes(self.c))
        self.assertNotIn("recovery_key_unsaved", codes(self.a))
        rule = self.c.get("/api/v1/two-step-policy")
        self.assertEqual(self.a.get("/api/v1/two-step-policy"), rule)
        self.a.error("PUT", "/api/v1/two-step-policy", 403, "not_allowed",
                     body={"outside": True, "confirm_password": "made-up-pass-9"})
        self.assertEqual(self.c.get("/api/v1/two-step-policy"), rule)

    def test_5d_places(self):
        """The places their car has used and those they made; another is as one that does not exist."""
        ids = lambda c: {p["id"] for p in self.walk_of(c, "/api/v1/places")}  # noqa: E731
        every, mine = ids(self.c), ids(self.a)
        self.assertTrue(mine)
        self.assertLess(mine, every)
        hidden = sorted(every - mine)[0]
        for m, body in (("GET", None), ("PATCH", {"version": 99, "name": "X"}), ("DELETE", None)):
            self.a.error(m, f"/api/v1/places/{hidden}", 404, "no_such_place", body=body)
        own = self.a.json("POST", "/api/v1/places", {"name": "New spot", "kind": "other", "lat": 1.0, "lon": 1.0,
                                                     "radius_m": 200}, expect=201)
        self.assertIn(own["id"], ids(self.a))
        self.a.json("PATCH", f"/api/v1/places/{own['id']}", {"version": own["version"], "name": "Newer spot"})
        self.a.json("DELETE", f"/api/v1/places/{own['id']}")

    def walk_of(self, c, path):
        items, nxt = [], None
        while True:
            d = c.get(path + (f"?after={nxt}" if nxt else ""))
            items += d["items"]
            nxt = d["next"]
            if not nxt:
                return items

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
        pw = {"confirm_password": "sentry-mate-dev"}
        sys = "/api/v1/system/full-rebuild"
        idle = self.a.get(sys)
        self.assertEqual((idle["state"], idle["cars_total"]), ("idle", 0))
        # a run of every car: an admin of some cars reads a run of their car alone
        self.c.json("POST", sys, pw, expect=202)
        try:
            every = self.c.get(sys)
            self.assertGreater(len(every["cars"]), 1)
            self.assertIsNotNone(every["cars_total"])
            for path in (sys, "/api/v1/cars/c1/full-rebuild"):
                mine = self.a.get(path)
                self.assertEqual(mine["cars"], ["c1"])
                self.assertEqual(mine["state"], "running")
                self.assertEqual((mine["cars_done"], mine["cars_total"], mine["scope"]), (0, 1, "car"))
                self.assertTrue(mine["id"].startswith("c1-"), mine["id"])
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
            again = self.a.json("POST", "/api/v1/cars/c1/full-rebuild", own, expect=202)
            self.assertEqual((again["cars"], again["joined"]), (["c1"], True))
        finally:
            self.c.json("DELETE", sys, {})

    def test_8a_a_run_with_other_cars_reads_as_a_run_of_theirs_alone(self):
        """At every moment, a run with cars they do not see (before theirs and after it, or one theirs joined) reads to
        the admin of c1 exactly as a run of c1 alone at the same turn: queued while another car's turn runs, its own
        progress, done when its turn ends, and in their history then (the server's engine::full_view)."""
        from mockapi.conventions import Req
        from mockapi.resources import fullrebuild as fr
        app, st = self.server.app, self.server.app.store
        acc = st.account_by_name("fleet")
        t0, per = app.clock.now(), fr.FULL_MS
        histories = {}

        def seen(name, job, at):
            saved = (st.full_rebuild, getattr(st, "full_history", []))
            st.full_rebuild, st.full_history = job, histories.setdefault(name, [])
            try:
                req = Req(app, "GET", "/api/v1/system/full-rebuild", {}, {}, b"", {}, {"account": acc})
                req.now = at
                return fr.seen_status(req)
            finally:
                st.full_rebuild, st.full_history = saved

        # theirs between two others, all taken in at the start
        mixed = fr._job(["c2", "c1", "c3"], "all", "owner", "dev", t0)
        solo = dict(fr._job(["c1"], "car", "owner", "dev", t0), slots=[t0 + per])
        # theirs joining a run of another car a while after it began
        late = t0 + per // 3
        joined = fr._job(["c2"], "car", "owner", "dev", t0)
        fr._parts(joined).append({"car": "c1", "taken_ms": late, "reason": "owner", "causes": [fr._owner("fleet")],
                                  "audited": False})
        joined["cars"].append("c1")
        alone = dict(fr._job(["c1"], "car", "owner", "fleet", late), slots=[t0 + per])
        ran = set()
        for at in range(late, t0 + 4 * per, per // 9):
            for (a, x), (b, y) in ((("mixed", mixed), ("solo", solo)), (("joined", joined), ("alone", alone))):
                v, w = seen(a, x, at), seen(b, y, at)
                self.assertEqual(v, w, f"{a} at {at - t0} ms")
                self.assertNotIn("c2", repr(v["cars"]) + repr(v["history"]) + repr(v["errors"]))
                ran.add(v["phase"])
        self.assertTrue({"queued", "decoding", None} <= ran, ran)

    def test_8a2_an_ask_for_another_car_never_ends_their_cars_grace(self):
        """A new version's plan of their car and another, waiting its grace: an admin's ask for the other car has that
        car go now, while theirs still reads as their car's plan alone, waiting its own grace (the server's per-car
        grace, engine::full::CarPart::hold)."""
        from mockapi.conventions import Req
        from mockapi.resources import fullrebuild as fr
        app, st = self.server.app, self.server.app.store
        acc = st.account_by_name("fleet")
        t0 = app.clock.now()

        def seen(job, at):
            saved = (st.full_rebuild, getattr(st, "full_history", []))
            st.full_rebuild, st.full_history = job, []
            try:
                req = Req(app, "GET", "/api/v1/system/full-rebuild", {}, {}, b"", {}, {"account": acc})
                req.now = at
                return fr.seen_status(req)
            finally:
                st.full_rebuild, st.full_history = saved

        def planned(cars):
            j = fr._job(cars, "car", "version", None, t0)
            j["hold"] = {"kind": "grace", "until_ms": t0 + fr.GRACE_MS, "since_ms": t0}
            return j

        mixed, solo = planned(["c1", "c2"]), planned(["c1"])
        sys = "/api/v1/system/full-rebuild"
        before = (st.full_rebuild, dict(getattr(st, "full_last", {})))
        st.full_rebuild = mixed
        try:
            self.assertEqual(seen(mixed, t0), seen(solo, t0))
            self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
            every = self.c.get(sys)
            self.assertEqual((every["cars"], every["car"], every["hold"]), (["c2", "c1"], "c2", None))
            for at in range(t0, t0 + fr.GRACE_MS, fr.MIN // 2):
                v, w = seen(mixed, at), seen(solo, at)
                self.assertEqual(v, w, f"at {at - t0} ms")
                self.assertEqual(v["hold"]["kind"], "grace")
        finally:
            # (the runs as they were: the tests after this one start from them)
            st.full_rebuild, st.full_last = before

    def test_8c_a_run_with_another_car_names_no_one_and_says_nothing_of_it(self):
        """Their car's ask joining a run of a car they do not see reads as their own run, begun by their ask: who
        started the other run, its causes and its start are nowhere; an admin's ask reads "Asked for by an admin"."""
        sys = "/api/v1/system/full-rebuild"
        self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
        try:
            self.server.app.clock.advance(20_000)
            mine = self.a.json("POST", "/api/v1/cars/c1/full-rebuild", {"confirm_password": "made-up-pass-9"},
                               expect=202)
            every = self.c.get(sys)
            self.assertEqual(every["cars"], ["c2", "c1"])
            self.assertEqual(mine["causes"], [{"code": "owner", "text": "Asked for by an admin", "link": None}])
            self.assertEqual((mine["by"], mine["reason"], mine["phase"], mine["car"]), (None, "owner", "queued", "c1"))
            self.assertGreaterEqual(mine["started_ms"], every["started_ms"] + 20_000)
        finally:
            self.c.json("DELETE", sys, {})

    def test_8e_joining_a_run_of_another_car_reads_as_their_run_started_then(self):
        """Their car's ask while a run of a car they do not see is under way joins it, which reads as a run of their car
        alone started by their ask (`joined` false: no run of theirs was under way), its audit entry on their car."""
        sys = "/api/v1/system/full-rebuild"
        # (what they read before: idle, or how their car's last run ended when an earlier test ran one)
        before = self.a.get(sys)
        self.assertNotEqual(before["state"], "running")
        self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
        try:
            self.assertEqual(self.a.get(sys), before)
            mine = self.a.json("POST", "/api/v1/cars/c1/full-rebuild", {"confirm_password": "made-up-pass-9"},
                               expect=202)
            self.assertEqual(self.c.get(sys)["cars"], ["c2", "c1"])
            self.assertFalse(mine["joined"])
            self.assertEqual((mine["cars"], mine["cars_total"], mine["state"]), (["c1"], 1, "running"))
            again = self.a.get(sys)
            self.assertEqual({k: v for k, v in mine.items() if k not in ("joined", "this_car", "car_stale")}, again)
            mine_entries = [e for e in self.a.get("/api/v1/audit?limit=100")["items"] if e["action"] == "car-full-rebuild"]
            self.assertTrue(any(e["summary"].startswith("Asked for a full rebuild of ") for e in mine_entries),
                            mine_entries)
            self.assertNotIn("c2", repr(mine_entries))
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
                # (their car waits for its turn: queued, as a run of theirs waits for the server's one worker)
                self.assertEqual((mine["phase"], mine["percent"], mine["car_progress"]["percent"]), ("queued", 0, 0))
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
        self.assertEqual((st["cars"], st["cars_total"]), (["c1"], 1))
        full = next(e for e in every if e["event"] == "job" and e["data"]["kind"] == "full_rebuild")["data"]["status"]
        self.assertGreater(len(full["cars"]), 1)

    def test_9b_another_cars_live_figures_send_no_frame(self):
        """A change of another car's alone sends an admin of some cars no new `job` or `connections` frame (one for
        each would tell them when that car is busy), and a run of none of their cars has no id in the event: the jobs'
        events send them nothing at all, their status is read again at each look at the full rebuild alone (sent once,
        then not again while it reads the same)."""
        st, hub = self.server.app.store, self.server.app.events
        acc = st.account_by_name("fleet")
        s = hub.subscribe({"account": acc, "token": "test-shown"})
        try:
            # the full rebuild's job event alone (every car's run) sends them nothing
            hub.publish("job", {"kind": "full_rebuild", "id": "9137", "status": {"state": "running"}}, admins_only=True)
            self.assertTrue(s.q.empty(), list(s.q.queue))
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
                hub.full_look()
            got = []
            while not s.q.empty():
                got.append(s.q.get_nowait())
        finally:
            hub.unsubscribe(s)
        self.assertEqual([e for e, _ in got].count("job"), 1, got)
        self.assertEqual([e for e, _ in got].count("connections"), 1, got)
        self.assertNotIn("9137", repr(got))
        job = next(d for e, d in got if e == "job")
        # (their status as they read it: idle, or how their car's last run ended when an earlier test ran one)
        self.assertEqual(job["id"], "")
        self.assertNotEqual(job["status"]["state"], "running")
        self.assertEqual(job["status"], self.a.get("/api/v1/system/full-rebuild"))
        self.assertNotIn("tesla:1", repr(got))


    def test_9b2_another_cars_decoding_sends_no_health_frame(self):
        """A car's health whose rebuild speed (the server's whole decoding, any car's) alone moved sends an account
        that does not see every car no new frame (as the server: one for each would tell them when another car is
        busy), each car's own figures compared alone; an admin of every car gets each with its speed."""
        st, hub = self.server.app.store, self.server.app.events
        some = hub.subscribe({"account": st.account_by_name("fleet"), "token": "test-health-some"})
        every = hub.subscribe({"account": st.account_by_name("admin"), "token": "test-health-every"})

        def health(speed):
            hub.publish("health", {"car": "c1", "health": {"rebuild_pending": True,
                                                            "rebuild_speed": {"logs_per_s": speed}}}, car="c1")

        def drain(s):
            out = []
            while not s.q.empty():
                out.append(s.q.get_nowait())
            return [d for e, d in out if e == "health"]
        try:
            for speed in (3.0, 4.5, 6.0):
                health(speed)
            theirs, all_cars = drain(some), drain(every)
        finally:
            hub.unsubscribe(some)
            hub.unsubscribe(every)
        self.assertEqual(len(theirs), 1, theirs)
        self.assertIsNone(theirs[0]["health"]["rebuild_speed"])
        self.assertEqual([d["health"]["rebuild_speed"]["logs_per_s"] for d in all_cars], [3.0, 4.5, 6.0])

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


    def test_9d_another_cars_bricks_send_no_frame(self):
        """The voltages of every brick of another car's pack (the Now's `bricks`): not read (the car answers as one
        that does not exist) and not in a frame of their stream; their own car's are."""
        self.a.error("GET", "/api/v1/cars/c2/now", 404, "no_such_car")
        c2 = self.c.get("/api/v1/cars/c2/now")["bricks"]
        self.assertEqual(c2["count"], 106)
        from .test_live_events import Ticking

        # (read until their own car's second frame: a tick sends each car's first full Now in turn, c1 before c2, so
        # by a later tick any frame of c2 that was let through is in what was read)
        with Ticking(self.server.app, 5_000):
            theirs = read_events(self.server.port, self.a.cookie, lambda ev: len(nows_for(ev, "c1")) >= 2, seconds=12)
        mine = nows_for(theirs, "c1")
        self.assertGreaterEqual(len(mine), 2, "their own car's Now, whole and then changed")
        self.assertEqual(mine[0]["bricks"]["count"], 96)
        self.assertEqual([e["data"]["car"] for e in theirs if e["event"] == "now"], ["c1"] * len(mine))
        self.assertEqual(nows_for(theirs, "c2"), [])
        # (nothing of its pack in any frame: its count, nor a voltage the way the frames write them)
        self.assertNotIn('"count": 106', json.dumps(theirs))
        self.assertNotIn(json.dumps(c2["v"][0]), json.dumps(theirs))
        self.assertNotIn(json.dumps(c2["v"][5]), json.dumps(theirs))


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

    def test_2_a_link_whose_maker_is_gone(self):
        """It works on, and the admins are told: in the answer of the removal, on its page and in a notice."""
        a = self.limited_admin("deck-maker")
        a.json("POST", self.BASE, {"cars": ["c1"], "confirm_password": self.PW}, expect=201)
        try:
            v = self.c.get(self.BASE)
            self.assertEqual((v["made_by"], v["maker_gone"]), ("deck-maker", False))
            acc = next(x for x in self.c.get("/api/v1/accounts")["items"] if x["name"] == "deck-maker")
            gone = self.c.json("DELETE", f"/api/v1/accounts/{acc['id']}", {"confirm_password": "sentry-mate-dev"})
            self.assertEqual([x["kind"] for x in gone["still_on"]], ["stream_deck"])
            v = self.c.get(self.BASE)
            self.assertEqual((v["enabled"], v["made_by"], v["maker_gone"]), (True, "deck-maker", True))
            self.assertIn("stream_deck_maker_gone", [n["code"] for n in self.c.get("/api/v1/notices")["items"]])
        finally:
            self.c.json("DELETE", self.BASE, {})
        self.assertNotIn("stream_deck_maker_gone", [n["code"] for n in self.c.get("/api/v1/notices")["items"]])

    def test_3_an_upload_token_whose_maker_is_gone(self):
        """Told in the answer that ends what its maker may see; not to a later account of the same name, nor once it is
        revoked. The token's row never names its maker."""
        pw = {"confirm_password": "sentry-mate-dev"}
        a = self.limited_admin("token-maker")
        t = a.json("POST", "/api/v1/cars/c1/upload-tokens", {}, expect=201)
        gone = a.json("POST", "/api/v1/cars/c1/upload-tokens", {}, expect=201)
        a.json("DELETE", f"/api/v1/cars/c1/upload-tokens/{gone['id']}")
        self.assertNotIn("made_by", t)
        find = lambda: next(x for x in self.c.get("/api/v1/accounts")["items"] if x["name"] == "token-maker")
        acc = find()
        now = self.c.json("PATCH", f"/api/v1/accounts/{acc['id']}", dict(pw, version=acc["version"], cars=["c2"]))
        left = [{"kind": "upload_token", "id": t["id"], "name": self.c.get("/api/v1/cars/c1")["name"], "car": "c1"}]
        self.assertEqual(now["still_on"], left)
        self.assertEqual(self.c.json("DELETE", f"/api/v1/accounts/{acc['id']}", pw)["still_on"], left)
        self.limited_admin("token-maker")
        st = self.server.app.store
        next(x for x in st.accounts.values() if x["name"] == "token-maker")["created_ms"] += 1
        self.assertNotIn("still_on", self.c.json("DELETE", f"/api/v1/accounts/{find()['id']}", pw))


class SomeCarsPaused(ServerCase):
    """A full rebuild paused or put off by the admin who sees every car, read by an admin of some cars (a server of its
    own: the runs it makes are left to no other test)."""

    a = None

    def setUp(self):
        if self.a is None:
            type(self).a = self.limited_admin()  # an admin of Comet (c1) only

    def test_8a3_a_pause_is_of_the_cars_still_to_do_when_it_was_chosen(self):
        """A run paused by an admin who sees every car: their ask for their car, not in it then, reads as a run of their
        car alone started by that ask, waiting for its turn (queued, never paused: the paused car keeps its turn, and
        that their car waits is all they read of it), then run once the other car's turn is done after it is started
        again; their car in the run when it was paused reads as their car's run alone paused (the server's per-car
        wait, engine::full::CarPart::wait)."""
        from mockapi.conventions import Req
        from mockapi.resources import fullrebuild as fr
        app, st = self.server.app, self.server.app.store
        acc = st.account_by_name("fleet")
        sys = "/api/v1/system/full-rebuild"
        per = fr.FULL_MS

        histories = {}  # id of a run: (the run, its history), the run kept so no later run is given its id

        def seen(job, at):
            saved = (st.full_rebuild, getattr(st, "full_history", []))
            st.full_rebuild, st.full_history = job, histories.setdefault(id(job), (job, []))[1]
            try:
                req = Req(app, "GET", sys, {}, {}, b"", {}, {"account": acc})
                req.now = at
                return fr.seen_status(req)
            finally:
                st.full_rebuild, st.full_history = saved

        before = (st.full_rebuild, dict(getattr(st, "full_last", {})))
        try:
            # their ask joining a paused run of another car (paused while that car is decoded)
            t0 = app.clock.now()
            st.full_rebuild = mixed = fr._job(["c2"], "car", "owner", "dev", t0)
            app.clock.advance(per // 3)
            self.c.json("PATCH", sys, {"when": "pause"})
            app.clock.advance(20_000)
            mine = self.a.json("POST", "/api/v1/cars/c1/full-rebuild", {"confirm_password": "made-up-pass-9"},
                               expect=202)
            self.assertEqual((mine["state"], mine["phase"], mine["hold"], mine["joined"], mine["worker_alive"]),
                             ("running", "queued", None, False, None), mine)
            self.assertNotIn('"c2"', json.dumps(mine))
            asked = next(p["taken_ms"] for p in fr._parts(mixed) if p["car"] == "c1")
            every = self.c.get(sys)
            self.assertEqual((every["car"], every["hold"]["kind"]), ("c2", "paused"), every)
            # while the pause lasts their car waits for its turn, nothing of what they read moving
            first = seen(mixed, asked)
            self.assertEqual((first["phase"], first["hold"], first["percent"]), ("queued", None, 0), first)
            for at in range(asked, asked + 2 * per, per // 6):
                self.assertEqual(seen(mixed, at), first, f"at {at - asked} ms")
            # started again: the other car goes on where it was, then theirs, read as a run of theirs alone that
            # waited for the server's one worker
            app.clock.advance(per)
            self.c.json("PATCH", sys, {"when": "now"})
            turn = fr._slots(mixed)[mixed["cars"].index("c1")]
            solo = dict(fr._job(["c1"], "car", "owner", "fleet", asked), slots=[turn])
            for at in range(asked, turn + 2 * per, per // 6):
                v, w = seen(mixed, at), seen(solo, at)
                self.assertEqual(v, w, f"at {at - asked} ms")
            self.assertEqual(seen(mixed, turn + per)["state"], "done")

            # their car in the run when it was paused
            t0 = app.clock.now()
            st.full_rebuild = mixed = fr._job(["c2", "c1"], "car", "owner", "dev", t0)
            app.clock.advance(per // 3)
            self.c.json("PATCH", sys, {"when": "pause"})
            paused_at = mixed["hold"]["since_ms"]
            solo = dict(fr._job(["c1"], "car", "owner", "dev", t0), slots=[t0 + per])
            solo["hold"] = {"kind": "paused", "until_ms": None, "since_ms": paused_at}
            fr._parts(solo)[0]["wait"] = True
            for at in range(paused_at, paused_at + 3 * per, per // 6):
                v, w = seen(mixed, at), seen(solo, at)
                self.assertEqual(v, w, f"at {at - paused_at} ms")
                self.assertEqual(v["hold"], {"kind": "paused", "until_ms": None})
        finally:
            st.full_rebuild, st.full_last = before

    def test_8a4_another_cars_ask_leaves_their_paused_car_as_it_was(self):
        """Their car paused while it is decoded keeps its turn and its progress when an admin asks for a car they do not
        see: what they read does not move (no turn handed over, nothing of their car made again, which would tell them
        of the other car's ask), and started again their car goes on where it was, the other car after it."""
        from mockapi.resources import fullrebuild as fr
        st = self.server.app.store
        clock = self.server.app.clock
        sys = "/api/v1/system/full-rebuild"
        per = fr.FULL_MS
        before = (st.full_rebuild, dict(getattr(st, "full_last", {})))
        try:
            st.full_rebuild = fr._job(["c1"], "car", "owner", "dev", clock.now())
            clock.advance(per // 3)
            self.c.json("PATCH", sys, {"when": "pause"})
            clock.advance(20_000)
            paused = self.a.get(sys)
            self.assertEqual((paused["phase"], paused["hold"]), ("decoding", {"kind": "paused", "until_ms": None}))
            self.c.json("POST", "/api/v1/cars/c2/full-rebuild", {"confirm_password": "sentry-mate-dev"}, expect=202)
            clock.advance(20_000)
            self.assertEqual(self.a.get(sys), paused)
            every = self.c.get(sys)
            self.assertEqual((every["car"], every["hold"]["kind"], every["cars"]), ("c1", "paused", ["c1", "c2"]))
            self.c.json("PATCH", sys, {"when": "now"})
            again = self.a.get(sys)
            self.assertEqual((again["phase"], again["hold"], again["started_ms"]), ("decoding", None, paused["started_ms"]))
            self.assertGreaterEqual(again["logs"]["done"], paused["logs"]["done"])
            self.assertEqual(self.c.get(sys)["car"], "c1")
        finally:
            st.full_rebuild, st.full_last = before
