"""The Stream Deck link (docs/ui-api.md, "Stream Deck"), as the dev server mocks it: made by an admin with the password
again, the token answered once and kept as a SHA-256 only, scoped to its cars (another car answers as no car), a new
link stopping the old one, JSON and plain text, units, no position, the plugin's download, and the audit entries."""

from __future__ import annotations

import hashlib
import io
import json
import unittest
import zipfile

from mockapi.resources.stream_deck import wall_connector_stats_list

from .helpers import Client, ServerCase

PW = "sentry-mate-dev"
BASE = "/api/v1/integrations/stream-deck"
READ = "/api/v1/deck/now"
WC = "/api/v1/deck/wall-connector"


class StreamDeck(ServerCase):
    def make(self, cars, expect=201):
        return self.c.json("POST", BASE, {"cars": cars, "confirm_password": PW}, expect=expect)

    def read(self, path, token, expect=200):
        anon = Client(self.server.port)
        st, hd, raw = anon.request("GET", path, headers={"Authorization": f"Bearer {token}"})
        self.assertEqual(st, expect, raw[:300])
        return hd, raw

    def test_1_off_until_made(self):
        d = self.c.get(BASE)
        self.assertFalse(d["enabled"])
        self.assertTrue(d["pin"].startswith("cert:") and len(d["pin"]) == 69)
        self.assertEqual(d["path"], READ)
        self.assertEqual(d["stats"][0], {"id": "state", "label": "State"})
        anon = Client(self.server.port)
        anon.error("GET", READ, 404, "no_link")

    def test_2_lifecycle(self):
        self.c.error("POST", BASE, 403, "password_needed", body={"cars": ["c1"]})
        self.c.error("POST", BASE, 422, "invalid", body={"cars": [], "confirm_password": PW})
        self.c.error("POST", BASE, 422, "invalid", body={"cars": "all", "confirm_password": PW})
        made = self.make(["c1"])
        tok = made["token"]
        self.assertTrue(tok.startswith("smd_"))
        self.assertEqual(made["link_path"], f"{READ}?token={tok}&pin={made['pin']}")
        self.assertEqual([c["id"] for c in made["cars"]], ["c1"])
        # the token is never read back, and only its SHA-256 is kept
        again = self.c.get(BASE)
        self.assertTrue(again["enabled"])
        self.assertNotIn(tok, json.dumps(again))
        kept = self.server.app.store.stream_deck["link"]
        self.assertEqual(kept["token_sha256"], hashlib.sha256(tok.encode()).hexdigest())
        self.assertNotIn(tok, json.dumps(kept))

        _, raw = self.read(READ, tok)
        a = json.loads(raw)
        self.assertEqual(set(a), {"car", "at_ms", "age_s", "stale", "units", "stats"})
        self.assertEqual(a["car"]["id"], "c1")
        self.assertEqual(set(a["stats"]), {s["id"] for s in made["stats"]})
        for s in a["stats"].values():
            self.assertEqual(set(s), {"label", "value", "unit", "text"})
        raw_all = json.dumps(a).lower()
        for word in ("lat", "lon", "address", "place", "elevation", "heading"):
            self.assertNotIn(f'"{word}', raw_all)
        # one stat as plain text, with its unit
        hd, txt = self.read(f"{READ}/battery", tok)
        self.assertTrue(hd["content-type"].startswith("text/plain"))
        self.assertTrue(txt.decode().endswith("%") or txt.decode() == "—", txt)
        self.read(f"{READ}/nope", tok, expect=404)
        # units: km and mi, and the query's token as well as the header
        anon = Client(self.server.port)
        km = anon.get(f"{READ}?token={tok}&units=km")
        mi = anon.get(f"{READ}?token={tok}&units=mi")
        self.assertEqual(km["units"]["distance"], "km")
        self.assertEqual(mi["units"], {"distance": "mi", "temperature": "f", "pressure": "psi", "range": km["units"]["range"]})
        if km["stats"]["odometer"]["value"] is not None:
            self.assertTrue(mi["stats"]["odometer"]["text"].endswith(" mi"))
        anon.error("GET", f"{READ}?token={tok}&units=furlongs", 400, "bad_input")

        # another car, by id or name, is no car at all; the link's own car by its name is
        other = anon.request("GET", f"{READ}?token={tok}&car=c2")
        none = anon.request("GET", f"{READ}?token={tok}&car=c999")
        self.assertEqual((other[0], other[2]), (none[0], none[2]))
        self.assertEqual(other[0], 404)
        name = made["cars"][0]["name"]
        self.assertEqual(anon.get(f"{READ}?token={tok}&car={name.replace(' ', '%20')}")["car"]["id"], "c1")

        # a new link stops the old one
        newer = self.make(["c1", "c2"])
        anon.error("GET", f"{READ}?token={tok}", 401, "bad_token")
        self.assertIn(anon.get(f"{READ}?token={newer['token']}&car=c2")["car"]["id"], "c2")
        # turned off
        self.assertFalse(self.c.json("DELETE", BASE)["enabled"])
        anon.error("GET", f"{READ}?token={newer['token']}", 404, "no_link")
        self.c.error("DELETE", BASE, 404, "no_link")

        acts = [e["action"] for e in self.c.get("/api/v1/audit?limit=200")["items"]]
        for code in ("stream-deck-link-made", "stream-deck-link-off"):
            self.assertIn(code, acts)

    def test_3_wrong_tokens_slow_down(self):
        made = self.make(["c1"])
        anon = Client(self.server.port)
        for _ in range(20):
            anon.error("GET", f"{READ}?token=smd_wrong", 401, "bad_token")
        anon.error("GET", f"{READ}?token=smd_wrong", 429, "throttled")
        # the right token is never refused for wrong ones
        anon.get(f"{READ}?token={made['token']}")

    def test_4_plugin(self):
        st, hd, z = self.c.request("GET", BASE + "/plugin")
        self.assertEqual(st, 200)
        self.assertIn("Sentry Mate Stats.streamDeckPlugin", hd["content-disposition"])
        names = zipfile.ZipFile(io.BytesIO(z)).namelist()
        self.assertIn("com.sentrymate.stats.sdPlugin/manifest.json", names)
        self.assertIn("com.sentrymate.stats.sdPlugin/bin/plugin.js", names)
        self.assertEqual(hashlib.sha256(z).hexdigest(), self.c.get(BASE)["plugin"]["sha256"])
        self.assertEqual(z, self.c.request("GET", BASE + "/plugin")[2])


class StreamDeckWallConnector(ServerCase):
    """The Wall Connector readings of the link: only a connector that names cars, all of them the link's. The mock's
    connectors: wc1 "Garage" names c2, wc2 "Driveway" names c1, wc3 "Old garage" names no car."""

    def make(self, cars):
        return self.c.json("POST", BASE, {"cars": cars, "confirm_password": PW}, expect=201)["token"]

    def read(self, path, token, expect=200):
        st, hd, raw = Client(self.server.port).request("GET", path, headers={"Authorization": f"Bearer {token}"})
        self.assertEqual(st, expect, raw[:300])
        return hd, raw

    def ids(self, token):
        _, raw = self.read(WC, token)
        return [i["connector"]["id"] for i in json.loads(raw)["items"]]

    def test_1_a_link_sees_only_the_connectors_of_its_own_cars(self):
        tok = self.make(["c1"])
        self.assertEqual(self.ids(tok), ["wc2"])
        _, raw = self.read(f"{WC}/wc2", tok)
        a = json.loads(raw)
        self.assertEqual(set(a), {"connector", "at_ms", "age_s", "stale", "charging", "stats"})
        self.assertEqual(a["connector"], {"id": "wc2", "name": "Driveway"})
        self.assertEqual(set(a["stats"]), {i for i, _ in wall_connector_stats_list()})
        for s in a["stats"].values():
            self.assertEqual(set(s), {"label", "value", "unit", "text"})
        self.assertEqual([a["stats"][k]["unit"] for k in ("power", "amps", "volts", "sessionEnergy")],
                         ["kW", "A", "V", "kWh"])
        self.assertEqual(json.loads(self.read(f"{WC}/DRIVEWAY", tok)[1]), a, "by name, any case")
        # nothing names a car, a serial number, an address or a place
        everything = json.dumps(json.loads(self.read(WC, tok)[1]))
        for word in ('"c1"', '"c2"', "192.0.2", "WC-TEST", "place", "serial", "host", '"cars"'):
            self.assertNotIn(word, everything)
        # one stat as plain text
        hd, txt = self.read(f"{WC}/wc2/amps", tok)
        self.assertTrue(hd["content-type"].startswith("text/plain"))
        self.assertTrue(txt.decode().endswith(" A"), txt)
        self.read(f"{WC}/wc2/nope", tok, expect=404)

    def test_2_another_cars_or_two_cars_or_no_cars_connector_is_not_on_the_link(self):
        tok = self.make(["c1"])
        anon = Client(self.server.port)
        auth = {"Authorization": f"Bearer {tok}"}
        st, _, nothing = anon.request("GET", f"{WC}/wc99", headers=auth)
        self.assertEqual(st, 404)
        self.assertEqual(json.loads(nothing)["error"]["code"], "no_such_wall_connector")
        for hidden in ("wc1", "wc3", "Garage", "old%20garage"):  # another car's, and one that names none
            st, _, raw = anon.request("GET", f"{WC}/{hidden}", headers=auth)
            self.assertEqual((st, raw), (404, nothing), hidden)
            st, _, raw = anon.request("GET", f"{WC}/{hidden}/power", headers=auth)
            self.assertEqual(st, 404, hidden)
            self.assertEqual(json.loads(raw)["error"]["code"], "no_such_wall_connector", hidden)
        # both cars: still not the one that names none
        both = self.make(["c1", "c2"])
        self.assertEqual(self.ids(both), ["wc1", "wc2"])
        st, _, raw = anon.request("GET", f"{WC}/wc3", headers={"Authorization": f"Bearer {both}"})
        self.assertEqual((st, raw), (404, nothing))
        # car c2 alone: its connector only
        only = self.make(["c2"])
        self.assertEqual(self.ids(only), ["wc1"])
        st, _, raw = anon.request("GET", f"{WC}/wc2", headers={"Authorization": f"Bearer {only}"})
        self.assertEqual((st, raw), (404, nothing))

    def test_4_an_open_session_said_to_be_another_cars_takes_the_connector_off_the_link(self):
        rep = self.c.get("/api/v1/wall-connector-report")
        going = [x for x in rep["items"] if x["in_progress"] and x["connector"] in ("wc1", "wc2")]
        if not going:
            self.skipTest("no session goes on at the mock's connectors now")
        x = going[0]
        car = {"wc1": "c2", "wc2": "c1"}[x["connector"]]
        other = "c1" if car == "c2" else "c2"
        tok = self.make([car])
        self.assertEqual(self.ids(tok), [x["connector"]])
        path = f"/api/v1/integrations/wall-connectors/{x['connector']}/sessions/{x['session']}/car"
        self.c.json("PUT", path, {"car": other})
        self.assertEqual(self.ids(tok), [], "said to be a car off the link")
        self.read(f"{WC}/{x['connector']}", tok, expect=404)
        self.c.json("PUT", path, {"car": car})
        self.assertEqual(self.ids(tok), [x["connector"]], "said to be the link's car")
        self.c.json("PUT", path, {"car": None})

    def test_3_wrong_tokens_and_a_session_read_none_of_it(self):
        self.make(["c1"])
        anon = Client(self.server.port)
        anon.error("GET", f"{WC}?token=smd_wrong", 401, "bad_token")
        anon.error("GET", f"{WC}/wc2?token=smd_wrong", 401, "bad_token")
        anon.error("GET", f"{WC}/wc1/power?token=smd_wrong", 401, "bad_token")
        # a session reads none of them (the token is needed), nor learns which connectors exist
        self.c.error("GET", WC, 401, "bad_token")
        self.c.error("GET", f"{WC}/wc1", 401, "bad_token")


class StreamDeckWatch(ServerCase):
    server_args = {"role": "watch"}

    def test_admin_only(self):
        for m, path in (("GET", BASE), ("POST", BASE), ("DELETE", BASE), ("GET", BASE + "/plugin")):
            self.c.error(m, path, 403, "not_allowed", body={} if m != "GET" else None)


class StreamDeckStats(unittest.TestCase):
    """The mock's stats follow the real server's rules (crates/web/src/resources/stream_deck/stats.rs)."""

    C = {"distance": "km", "temperature": "c", "pressure": "bar", "range": "rated"}

    def now(self, **over):
        n = {"state": "charging", "at_ms": 5_000_000, "time_zone": "UTC", "tyres_slots_mapped": True,
             "tyres_kpa": [{"value": 290.0, "at_ms": 1}] * 4, "soc_pct": {"value": 64.5, "at_ms": 1},
             "charge": {"to_full_min": {"value": 30, "at_ms": 1_000_000}, "finish_ms": None}}
        n.update(over)
        return n

    def test_rounding_is_half_away_from_zero(self):
        from mockapi.resources.stream_deck import _round, stats_of
        self.assertEqual(_round(2.5, 0), (3.0, "3"))
        self.assertEqual(_round(-2.5, 0), (-3.0, "-3"))
        self.assertEqual(_round(0.25, 1), (0.3, "0.3"))
        self.assertEqual(stats_of(self.now(), self.C, 5_000_000)["battery"]["text"], "65%")

    def test_done_at_counts_from_the_minutes_own_time(self):
        from mockapi.resources.stream_deck import stats_of
        s = stats_of(self.now(), self.C, 5_000_000)
        self.assertEqual(s["doneAt"]["value"], 1_000_000 + 30 * 60_000)
        self.assertIsNone(stats_of(self.now(state="parked"), self.C, 5_000_000)["doneAt"]["value"])

    def test_tyres_only_while_the_slots_are_the_wheels(self):
        from mockapi.resources.stream_deck import stats_of
        self.assertEqual(stats_of(self.now(), self.C, 5_000_000)["tyreFL"]["text"], "2.9 bar")
        s = stats_of(self.now(tyres_slots_mapped=False), self.C, 5_000_000)
        for t in ("tyreFL", "tyreFR", "tyreRL", "tyreRR"):
            self.assertEqual((s[t]["value"], s[t]["text"]), (None, "—"))
