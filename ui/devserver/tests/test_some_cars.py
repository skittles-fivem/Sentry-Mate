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
        # a filter applies on top
        only = self.a.get("/api/v1/audit?group=integrations&limit=100")["items"]
        self.assertTrue(all(e["car"] == "c1" for e in only))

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

    def test_5_network(self):
        every = {x["purpose"] for x in self.c.get("/api/v1/network")["outbound"]}
        mine = {x["purpose"] for x in self.a.get("/api/v1/network")["outbound"]}
        hidden = {"tesla", "teslafi", "teslamate_mqtt", "teslamate_db", "wall_connector"}
        self.assertEqual(hidden & every, hidden)
        self.assertEqual(hidden & mine, set())
        self.assertEqual(mine, every - hidden)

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

