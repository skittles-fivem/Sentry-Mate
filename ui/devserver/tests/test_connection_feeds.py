"""A connection's detail view (docs/ui-api.md, "Integrations: Overview" and "Server, settings and health"): the ring
of what came in on each connection, newest first, paged back and followed `since` its newest, filtered and
searched, a car's position only for whoever sees the car; and a car's CAN logs filtered, added up, downloaded (as
uploaded, candump text, the sidecar) and a key's window, each download in the audit log. Admins only."""

from __future__ import annotations

import json
import lzma

from .helpers import ServerCase

PW = "sentry-mate-dev"
FEED = "/api/v1/integrations/connections/{}/feed"
ITEM_KEYS = {"seq", "at_ms", "kind", "ok", "status", "code", "message", "car", "fields", "location_hidden"}


class Feeds(ServerCase):
    def test_1_each_connection_with_a_ring_reads_newest_first(self):
        for cid in ("tesla:ta1", "teslafi:fa1", "teslamate_mqtt", "mqtt", "tiles", "geocoding", "wall_connector:wc1"):
            f = self.c.get(FEED.format(cid))
            self.assertEqual(f["connection"], cid)
            self.assertEqual(f["capacity"], 2000)
            self.assertTrue(f["items"], cid)
            self.assertLessEqual(f["kept"], 2000)
            seqs = [i["seq"] for i in f["items"]]
            self.assertEqual(seqs, sorted(seqs, reverse=True), cid)
            self.assertEqual(f["seq"], seqs[0])
            for i in f["items"]:
                self.assertEqual(set(i), ITEM_KEYS, cid)
                self.assertLessEqual(i["at_ms"], f["read_ms"])
                # nothing secret: no token, password or position asked of the address server
                text = repr(i).lower()
                self.assertNotIn("token=", text)
                self.assertNotIn("password", text)
            self.assertEqual(sum(k["count"] for k in f["totals"]["kinds"]), f["kept"])

    def test_2_paged_back_and_followed(self):
        p1 = self.c.get(FEED.format("teslamate_mqtt") + "?limit=50")
        self.assertEqual(len(p1["items"]), 50)
        p2 = self.c.get(FEED.format("teslamate_mqtt") + f"?limit=50&before={p1['next']}")
        self.assertLess(p2["items"][0]["seq"], p1["items"][-1]["seq"])
        newest = p1["seq"]
        self.server.app.clock.advance(10_000)
        later = self.c.get(FEED.format("teslamate_mqtt") + f"?since={newest}")
        self.assertTrue(later["items"])
        self.assertTrue(all(i["seq"] > newest for i in later["items"]))

    def test_3_filters_and_search(self):
        topic = self.c.get(FEED.format("teslamate_mqtt") + "?q=battery_level&limit=500")
        self.assertTrue(topic["items"])
        self.assertTrue(all("battery_level" in i["fields"]["topic"] for i in topic["items"]))
        self.assertEqual(topic["matching"], len(topic["items"]) if topic["next"] is None else topic["matching"])
        errs = self.c.get(FEED.format("teslafi:fa1") + "?errors=true&limit=500")
        self.assertTrue(all(not i["ok"] for i in errs["items"]))
        limited = [i for i in errs["items"] if i["status"] == 429]
        self.assertTrue(limited and all(i["code"] == "rate_limited" for i in limited))
        lists = self.c.get(FEED.format("tesla:ta1") + "?kind=vehicle_list")
        self.assertTrue(all(i["kind"] == "vehicle_list" for i in lists["items"]))
        # a position is not searchable
        self.assertEqual(self.c.get(FEED.format("teslamate_mqtt") + "?q=37.76")["items"], [])

    def test_4_positions_and_who_may(self):
        f = self.c.get(FEED.format("teslafi:fa1") + "?limit=500")
        polls = [i for i in f["items"] if i["ok"]]
        self.assertTrue(any("lat" in i["fields"] for i in polls), "the admin sees every car")
        self.c.error("GET", FEED.format("smo:c1"), 404, "no_feed")
        self.c.error("GET", FEED.format("teslamate_db"), 404, "no_feed")
        self.c.error("GET", FEED.format("tiles") + "?limit=0", 400, "bad_input")
        self.c.error("GET", FEED.format("tesla:ta_gone"), 404, "no_feed")
        w = self.server.client()
        w.cookie = "sentry-mate=out"
        w.json("POST", "/api/v1/session", {"name": "watch", "password": PW})
        w.error("GET", FEED.format("tiles"), 403, "not_allowed")
        w.error("GET", "/api/v1/cars/c1/logs/totals", 403, "not_allowed")

    def test_6_a_wall_connectors_reads(self):
        f = self.c.get(FEED.format("wall_connector:wc1") + "?limit=500")
        self.assertEqual(f["kind"], "wall_connector")
        self.assertTrue({"vitals"} <= {i["kind"] for i in f["items"]})
        for i in f["items"]:
            self.assertTrue(all(isinstance(v, (int, float, bool)) for v in i["fields"].values()), i)
        self.c.error("GET", FEED.format("wall_connector:wc_gone"), 404, "no_feed")

    def test_5_an_admin_of_some_cars_has_no_connection_feeds(self):
        self.c.json("POST", "/api/v1/accounts", {"name": "fleet", "password": "made-up-pass-9", "role": "admin",
                                                 "cars": ["c1"], "confirm_password": PW}, expect=201)
        a = self.server.client()
        a.cookie = "sentry-mate=out"
        a.json("POST", "/api/v1/session", {"name": "fleet", "password": "made-up-pass-9"})
        # a ring is about any car: its counts, newest seq and the pace of its events would say when c3 was busy
        for cid in ("teslamate_mqtt", "tiles", "tesla:ta1"):
            st, _, raw = a.request("GET", FEED.format(cid))
            self.assertEqual((st, json.loads(raw)["error"]["code"]), (403, "not_allowed"), cid)
        # their car's CAN logs stay theirs; the admin of every car still reads every ring
        self.assertTrue(a.get("/api/v1/cars/c1/logs?limit=1")["items"])
        self.assertTrue(self.c.get(FEED.format("teslamate_mqtt"))["items"])
        # the live `feed` event: never on their stream, on the admin of every car's
        from .test_live import read_events
        from .test_live_events import Ticking
        with Ticking(self.server.app, 5_000):
            theirs = read_events(self.server.port, a.cookie, lambda ev: any(e["event"] == "connections" for e in ev), seconds=6)
            everyone = read_events(self.server.port, self.c.cookie, lambda ev: any(e["event"] == "feed" for e in ev)
                                   and any(e["event"] == "connections" for e in ev), seconds=6)
        # (the connections overview: theirs holds their own car's CAN Bridge row and the rows of no car alone)
        mine = next(e for e in theirs if e["event"] == "connections")["data"]
        self.assertTrue(all(c["kind"] in ("smo", "tiles", "geocoding", "release_check") for c in mine["connections"]))
        self.assertTrue(all(c["car"] == "c1" for c in mine["connections"] if c["kind"] == "smo"))
        self.assertNotIn("feed", {e["event"] for e in theirs})
        self.assertIn("connections", {e["event"] for e in everyone})
        self.assertIn("teslamate_mqtt", next(e for e in everyone if e["event"] == "feed")["data"]["seqs"])


class CanLogs(ServerCase):
    def logs(self, q=""):
        return self.walk("/api/v1/cars/c1/logs" + q, limit=500)

    def test_1_a_long_history_with_its_facts(self):
        rows = self.logs()
        self.assertGreater(len(rows), 2000)
        for r in rows[:50]:
            self.assertIn(r["format"], ("candump", "columns"))
            self.assertIn(r["closed_because"], ("quiet", "rotate"))
            self.assertTrue(r["app_version"])
            self.assertGreater(r["size_bytes"], 0)

    def test_2_filters_and_totals(self):
        t = self.c.get("/api/v1/cars/c1/logs/totals")
        rows = self.logs()
        self.assertEqual(t["count"], len(rows))
        self.assertEqual(t["bytes"], sum(r["size_bytes"] for r in rows))
        self.assertEqual(t["verified"] + t["failed"] + t["unsigned"] + t["could_not_sign"] + t["waiting"], t["count"])
        failed = self.logs("?result=failed")
        self.assertEqual(len(failed), t["failed"])
        self.assertTrue(all(r["result"] == "failed" for r in failed))
        self.assertEqual(self.c.get("/api/v1/cars/c1/logs/totals?result=failed")["count"], t["failed"])
        name = rows[5]["name"]
        found = self.c.get("/api/v1/cars/c1/logs?q=" + name[-16:])["items"]
        self.assertEqual([r["name"] for r in found], [name])
        self.assertEqual(self.c.get("/api/v1/cars/c1/logs?key=cbk_nope")["items"], [])
        self.c.error("GET", "/api/v1/cars/c1/logs?result=nope", 400, "bad_input")

    def test_3_downloads_are_audited(self):
        r = self.c.get("/api/v1/cars/c1/logs?limit=1")["items"][0]
        base = f"/api/v1/cars/c1/logs/files/{r['name']}"
        st, hd, raw = self.c.request("GET", base)
        self.assertEqual((st, hd["content-type"]), (200, "application/x-xz"))
        text = lzma.decompress(raw).decode()
        st, hd, raw2 = self.c.request("GET", base + "?as=candump")
        self.assertEqual(raw2.decode(), text)
        self.assertTrue(text.startswith("("))
        st, hd, raw3 = self.c.request("GET", base + "?as=sidecar")
        self.assertIn(b'"closed_because"', raw3)
        self.c.error("GET", "/api/v1/cars/c1/logs/files/cbk_nope_20260101T000000Z_1.log.xz", 404, "no_such_log")
        audit = [a for a in self.walk("/api/v1/audit?group=cars", limit=100) if a["action"] == "can-log-downloaded"]
        self.assertGreaterEqual(len(audit), 3)

    def test_4_a_window(self):
        r = self.c.get("/api/v1/cars/c1/logs?limit=1")["items"][0]
        a, b = r["start_ms"], r["start_ms"] + 5 * 60_000
        w = f"/api/v1/cars/c1/logs/window?key={r['key']}&from_ms={a}&to_ms={b}"
        st, hd, raw = self.c.request("GET", w)
        self.assertEqual(st, 200)
        lines = raw.decode().splitlines()
        self.assertTrue(lines[0].startswith("# Sentry Mate"))
        self.assertTrue(any(l.endswith(" UNKNOWN") for l in lines))
        st, hd, raw = self.c.request("GET", w + "&as=signals")
        self.assertTrue(raw.decode().startswith("timestamp_utc,t_ms,signal,message,value,unit,value_name\n"))
        self.c.error("GET", f"/api/v1/cars/c1/logs/window?key={r['key']}&from_ms={a}&to_ms={a + 7 * 3_600_000}",
                     422, "invalid")
        self.c.error("GET", f"/api/v1/cars/c1/logs/window?key=cbk_nope&from_ms={a}&to_ms={b}", 400, "bad_input")
        audit = [x for x in self.walk("/api/v1/audit?group=cars", limit=100) if x["action"] == "can-window-downloaded"]
        self.assertGreaterEqual(len(audit), 2)
