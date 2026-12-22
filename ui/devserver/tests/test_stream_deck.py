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
        # as a wrong token, counted and slowed down as one: a stranger can't tell whether there is a link
        for _ in range(20):
            anon.error("GET", f"{READ}?token=smd_wrong", 401, "bad_token")
        anon.error("GET", READ, 429, "throttled")
        anon.error("GET", WC, 429, "throttled")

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
            self.assertEqual(set(s), {"label", "value", "unit", "text", "at_ms"})
            # when the car said it: none without a value, and never after the answer's newest value
            if s["value"] is None:
                self.assertIsNone(s["at_ms"])
            elif s["at_ms"] is not None:
                self.assertLessEqual(s["at_ms"], a["at_ms"])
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
        # the range: the car's own (the default), its old name "rated" says the same, and ideal is the other
        self.assertEqual(km["units"]["range"], "car")
        for word in ("car", "rated"):
            self.assertEqual(anon.get(f"{READ}?token={tok}&range={word}")["units"]["range"], "car")
        self.assertEqual(anon.get(f"{READ}?token={tok}&range=ideal")["units"]["range"], "ideal")
        anon.error("GET", f"{READ}?token={tok}&range=far", 400, "bad_input")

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
        anon.error("GET", f"{READ}?token={newer['token']}", 401, "bad_token")
        self.c.error("DELETE", BASE, 404, "no_link")

        acts = [e["action"] for e in self.c.get("/api/v1/audit?limit=200")["items"]]
        for code in ("stream-deck-link-made", "stream-deck-link-off"):
            self.assertIn(code, acts)

    def test_2b_waiting_request(self):
        import time
        tok = self.make(["c1"])["token"]
        at = json.loads(self.read(READ, tok)[1])["at_ms"]
        # newer already: at once
        t = time.monotonic()
        b = json.loads(self.read(f"{READ}?after_ms={at - 1}&wait=5", tok)[1])
        self.assertGreaterEqual(b["at_ms"], at)
        self.assertLess(time.monotonic() - t, 1.0)
        # nothing newer yet: at most the wait (6 s at most), then the values as they are
        t = time.monotonic()
        b = json.loads(self.read(f"{READ}?after_ms={at + 3_600_000}&wait=1", tok)[1])
        self.assertGreaterEqual(time.monotonic() - t, 0.9)
        self.assertLess(time.monotonic() - t, 3.0)
        self.assertEqual(set(b), {"car", "at_ms", "age_s", "stale", "units", "stats"})

    def test_2c_waiting_requests_have_their_own_budget(self):
        from mockapi.resources import stream_deck as sd
        tok = self.make(["c1"])["token"]
        at = json.loads(self.read(READ, tok)[1])["at_ms"]
        # the minute's plain requests used up: a waiting request is still answered (its own budget), newer values
        # no sooner than the gap after it came
        self.server.app.store.stream_deck["used"] = [sd.PER_MINUTE, self.server.app.clock.now()]
        self.read(READ, tok, expect=429)
        import time
        t = time.monotonic()
        b = json.loads(self.read(f"{READ}?after_ms={at - 1}&wait=5", tok)[1])
        self.assertGreaterEqual(b["at_ms"], at)
        self.assertGreaterEqual(time.monotonic() - t, sd.WATCH_GAP_MS / 1000 - 0.05)
        self.assertLess(time.monotonic() - t, 1.0)
        # and its own budget runs out too
        self.server.app.store.stream_deck["watched"] = [sd.WATCH_PER_MINUTE, self.server.app.clock.now()]
        self.read(f"{READ}?after_ms={at - 1}&wait=5", tok, expect=429)
        self.assertEqual(sd.WATCH_GAP_MS, 250)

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

    def test_4b_the_budget_fits_the_plugin_at_its_fastest_and_the_plugin_is_the_new_version(self):
        import re
        from mockapi.resources import stream_deck as sd
        plugin_dir = sd.PLUGIN_DIR
        # the plugin's own least gap between its asks (s): its clamp, the key settings' field and the clamp there agree
        js = (plugin_dir / "bin" / "plugin.js").read_text(encoding="utf-8")
        least = int(re.search(r"const every = \(\) => Math\.max\((\d+),", js).group(1))
        self.assertEqual(least, 1)
        self.assertIn('id="every" type="number" min="1"', (plugin_dir / "pi.html").read_text(encoding="utf-8"))
        self.assertIn("every: Math.max(1, Math.min(300,", (plugin_dir / "pi.js").read_text(encoding="utf-8"))
        # at that pace a car's request and a Wall Connector's each ask once every `least` s: the plain budget is at
        # least twice that, for key presses, retries and the key settings' own asks
        fastest = 2 * 60 // least
        self.assertEqual(fastest, 120)
        self.assertGreaterEqual(sd.PER_MINUTE, 2 * fastest)
        self.assertEqual(sd.PER_MINUTE, 240)
        self.assertEqual(sd.plugin_version(), "1.3.1.0")
        self.assertEqual(self.c.get(BASE)["plugin"]["version"], "1.3.1.0")


class StreamDeckWallConnector(ServerCase):
    """The Wall Connector readings of the link: a connector that names cars, all of them the link's, or one that names
    none when the link's cars are every car that exists (a sold one too, unless the link's maker is now an admin who
    sees every car). The mock's connectors: wc1
    "Garage" names c2, wc2 "Driveway" names c1, wc3 "Old garage" names no car."""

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
        # two of the three cars: still not the one that names none (c3 exists, and could be the one it charges)
        both = self.make(["c1", "c2"])
        self.assertEqual(self.ids(both), ["wc1", "wc2"])
        st, _, raw = anon.request("GET", f"{WC}/wc3", headers={"Authorization": f"Bearer {both}"})
        self.assertEqual((st, raw), (404, nothing))
        # car c2 alone: its connector only
        only = self.make(["c2"])
        self.assertEqual(self.ids(only), ["wc1"])
        st, _, raw = anon.request("GET", f"{WC}/wc2", headers={"Authorization": f"Bearer {only}"})
        self.assertEqual((st, raw), (404, nothing))

    def test_5_a_connector_that_names_no_car_is_on_a_link_of_every_car_in_use(self):
        # the mock's cars: c1, c2 and c3, and c0 (Ember, sold). The link is made by the admin of every car, who sees the
        # sold car too: it need not be read, any other car must be
        every = self.make(["c0", "c1", "c2", "c3"])
        self.assertEqual(self.ids(every), ["wc1", "wc2", "wc3"])
        _, raw = self.read(f"{WC}/wc3", every)
        self.assertEqual(json.loads(raw)["connector"], {"id": "wc3", "name": "Old garage"})
        _, raw = self.read(f"{WC}/OLD%20GARAGE", every)
        self.assertEqual(json.loads(raw)["connector"]["id"], "wc3", "by name, any case")
        in_use = self.make(["c1", "c2", "c3"])
        self.assertEqual(self.ids(in_use), ["wc1", "wc2", "wc3"], "every car that is not sold")
        for cars in (["c1"], ["c1", "c2"], ["c1", "c3"], ["c2", "c3"], ["c0", "c1", "c2"], ["c0"]):
            tok = self.make(cars)
            self.assertNotIn("wc3", self.ids(tok), cars)
            self.read(f"{WC}/wc3", tok, expect=404)

    def second_admin(self, name):
        """A client signed in as a new admin of every car (made by the first), and its account id."""
        pw = "made-up-pass-9"
        made = self.c.json("POST", "/api/v1/accounts", {"name": name, "password": pw, "role": "admin", "cars": "all",
                                                         "confirm_password": PW}, expect=201)
        a = self.server.client()
        a.cookie = "sentry-mate=out"
        a.json("POST", "/api/v1/session", {"name": name, "password": pw})
        return a, made["id"], pw

    def test_6_a_link_made_by_an_admin_of_some_cars_still_reads_a_sold_car(self):
        self.make(["c1", "c2", "c3"])  # a link of cars they see: theirs to replace
        a = self.limited_admin("someone", ("c1", "c2", "c3"))
        tok =a.json("POST", BASE, {"cars": ["c1", "c2", "c3"], "confirm_password": "made-up-pass-9"},
                     expect=201)["token"]
        self.assertEqual(self.ids(tok), ["wc1", "wc2"], "c0 is sold and not theirs, and still a car it could be")
        self.read(f"{WC}/wc3", tok, expect=404)

    def test_7_a_maker_who_is_demoted_limited_or_removed_takes_the_connector_off_the_link(self):
        a, acc, pw = self.second_admin("maker")
        tok = a.json("POST", BASE, {"cars": ["c1", "c2", "c3"], "confirm_password": pw}, expect=201)["token"]
        self.assertEqual(self.ids(tok), ["wc1", "wc2", "wc3"])
        version = self.c.get(f"/api/v1/accounts/{acc}")["version"]
        # limited to some cars: the sold car counts again, the same link
        limited = self.c.json("PATCH", f"/api/v1/accounts/{acc}",
                              {"version": version, "cars": ["c1", "c2", "c3"], "confirm_password": PW})
        self.assertEqual(self.ids(tok), ["wc1", "wc2"])
        self.read(f"{WC}/wc3", tok, expect=404)
        # every car again: back
        every = self.c.json("PATCH", f"/api/v1/accounts/{acc}",
                            {"version": limited["version"], "cars": "all", "confirm_password": PW})
        self.assertEqual(self.ids(tok), ["wc1", "wc2", "wc3"])
        # a watcher: not an admin
        watch = self.c.json("PATCH", f"/api/v1/accounts/{acc}",
                            {"version": every["version"], "role": "watch", "confirm_password": PW})
        self.assertEqual(self.ids(tok), ["wc1", "wc2"])
        self.c.json("PATCH", f"/api/v1/accounts/{acc}",
                    {"version": watch["version"], "role": "admin", "confirm_password": PW})
        self.assertEqual(self.ids(tok), ["wc1", "wc2", "wc3"], "an admin of every car again")
        # removed: gone
        self.c.json("DELETE", f"/api/v1/accounts/{acc}", {"confirm_password": PW})
        self.assertEqual(self.ids(tok), ["wc1", "wc2"])
        self.read(f"{WC}/wc3", tok, expect=404)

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

    C = {"distance": "km", "temperature": "c", "pressure": "bar", "range": "car"}

    def now(self, **over):
        n = {"state": "charging", "at_ms": 5_000_000, "time_zone": "UTC", "tyres_slots_mapped": True,
             "inputs": [{"kind": "smo", "label": "SMO", "last_ms": 5_000_000, "received_ms": None}],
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

    def test_the_charge_power_still_to_add_and_time_to_full_are_0_when_the_car_is_known_not_to_charge(self):
        from mockapi.resources.stream_deck import stats_of
        charge = {"power_kw": {"value": 11.0, "at_ms": 4_000_000}, "to_full_kwh": {"value": 20.0, "at_ms": 4_000_000},
                  "to_full_min": {"value": 30, "at_ms": 1_000_000}, "finish_ms": None}
        # charging: the Now's values
        s = stats_of(self.now(charge=charge), self.C, 5_000_000)
        self.assertEqual((s["chargePower"]["text"], s["toAdd"]["text"], s["timeToFull"]["text"]),
                         ("11.0 kW", "20.0 kWh", "30 min"))
        self.assertEqual((s["chargePower"]["at_ms"], s["toAdd"]["at_ms"]), (4_000_000, 4_000_000))
        # charging, a value missing: none
        s = stats_of(self.now(charge={"finish_ms": None}), self.C, 5_000_000)
        for k in ("chargePower", "toAdd", "timeToFull"):
            self.assertEqual((s[k]["value"], s[k]["text"], s[k]["at_ms"]), (None, "—", None), k)
        # known not to charge: 0, whatever the Now still holds, as of the Now's newest sample; no time it is done
        for state in ("parked", "driving", "asleep"):
            s = stats_of(self.now(state=state, charge=charge), self.C, 5_000_000)
            self.assertEqual((s["chargePower"]["value"], s["chargePower"]["text"]), (0, "0.0 kW"), state)
            self.assertEqual((s["toAdd"]["value"], s["toAdd"]["text"]), (0, "0.0 kWh"), state)
            self.assertEqual((s["timeToFull"]["value"], s["timeToFull"]["text"], s["timeToFull"]["unit"]),
                             (0, "0 min", "min"), state)
            for k in ("chargePower", "toAdd", "timeToFull"):
                self.assertEqual(s[k]["at_ms"], 5_000_000, f"{state} {k}")
            self.assertEqual((s["doneAt"]["value"], s["doneAt"]["text"]), (None, "—"), state)
        # no state yet: none
        for state in ("unknown", None):
            s = stats_of(self.now(state=state, charge=charge, at_ms=None), self.C, 5_000_000)
            for k in ("chargePower", "toAdd", "timeToFull", "doneAt"):
                self.assertEqual((s[k]["value"], s[k]["text"], s[k]["at_ms"]), (None, "—", None), f"{state} {k}")

    def test_the_battery_inlet_in_the_units_asked_for_and_a_dash_when_never_sent(self):
        from mockapi.resources.stream_deck import stats_of
        n = self.now(battery_inlet_c={"value": 19.4, "at_ms": 1})
        self.assertEqual(stats_of(n, self.C, 5_000_000)["batteryInletTemp"]["text"], "19.4 °C")
        self.assertEqual(stats_of(n, dict(self.C, temperature="f"), 5_000_000)["batteryInletTemp"]["text"], "66.9 °F")
        # the battery's own temperature to a tenth too; the others whole degrees
        n2 = self.now(battery_c={"value": 21.04, "at_ms": 1}, cabin_c={"value": 21.04, "at_ms": 1},
                      powertrain_inlet_c={"value": 31.5, "at_ms": 1})
        s2 = stats_of(n2, self.C, 5_000_000)
        self.assertEqual([s2[k]["text"] for k in ("batteryTemp", "insideTemp", "powertrainInletTemp")],
                         ["21.0 °C", "21 °C", "32 °C"])
        s = stats_of(self.now(), self.C, 5_000_000)["batteryInletTemp"]
        self.assertEqual((s["label"], s["value"], s["text"]), ("Battery inlet", None, "—"))

    def test_the_stats_sentry_six_manager_shows_too(self):
        from mockapi.resources.stream_deck import stats_of
        w = lambda v: {"value": v, "at_ms": 1}
        cur = lambda v: {"value": v, "at_ms": 5_000_000 - 1_000}  # a second before the newest sample
        n = self.now(state="driving", driving=True, pack_v=w(398.0), pack_a=w(-12.0), lv_dcdc_a=w(21.5),
                     lv_dcdc_v=w(14.0), lv_battery_a=w(-3.0), rear_motor_kw=cur(42.5),
                     speed_limit_kph=cur(104.60736), rear_motor_c=w(61.0))
        s = stats_of(n, self.C, 5_000_000)
        self.assertEqual([s[k]["text"] for k in ("batteryVoltage", "batteryCurrent", "lv12Current", "lv12Power",
                                                 "lv12State", "rearMotorPower", "speedLimit", "rearMotorTemp")],
                         ["398.0 V", "12.0 A", "21.5 A", "301 W", "Discharging", "42.5 kW", "105 km/h", "61 °C"])
        mi = stats_of(n, dict(self.C, distance="mi", temperature="f"), 5_000_000)
        self.assertEqual((mi["speedLimit"]["text"], mi["rearMotorTemp"]["text"]), ("65 mph", "142 °F"))
        self.assertEqual(stats_of(self.now(lv_battery_a=w(0.1)), self.C, 5_000_000)["lv12State"]["text"], "Resting")
        held = self.now(lv_battery_a=w(0.1), lv_dcdc_a=w(9.5))
        self.assertEqual(stats_of(held, self.C, 5_000_000)["lv12State"]["text"], "Kept charged")
        # 12 V power: whole watts under 1000 W, from 1 kW up kilowatts to one place (value and unit with the text)
        for volts, amps, want in ((14.0, 71.0, ("994 W", 994.0, "W")), (14.0, 71.5, ("1.0 kW", 1.0, "kW")),
                                  (14.0, 104.6, ("1.5 kW", 1.5, "kW")), (14.0, -104.6, ("-1.5 kW", -1.5, "kW"))):
            p = stats_of(self.now(lv_dcdc_v=w(volts), lv_dcdc_a=w(amps)), self.C, 5_000_000)["lv12Power"]
            self.assertEqual((p["text"], p["value"], p["unit"]), want)
        for k in ("setSpeed", "frontMotorTemp", "powertrainInletTemp"):
            self.assertEqual(s[k]["text"], "—", k)
        # the set speed, the limit and the motors' power only while driving and current (the Now keeps the last
        # drive's): parked, or older than SMO's newest value by more than LIVE_MS, none
        parked = stats_of(dict(n, state="parked", driving=False), self.C, 5_000_000)
        old = stats_of(dict(n, rear_motor_kw=w(42.5), speed_limit_kph=w(104.60736)), self.C, 5_000_000)
        for s2 in (parked, old):
            self.assertEqual([s2[k]["text"] for k in ("speedLimit", "rearMotorPower", "rearMotorTemp")],
                             ["—", "—", "61 °C"])

    def test_live_values_are_measured_against_smos_newest_not_an_apis(self):
        from mockapi.resources.stream_deck import LIVE_MS, stats_of
        smo = 5_000_000
        cur = lambda v: {"value": v, "at_ms": smo - 1_000}
        api = smo + 50_000  # the Tesla API polled well after SMO's newest log: the Now's newest sample is its
        inputs = [{"kind": "smo", "label": "SMO", "last_ms": smo, "received_ms": None},
                  {"kind": "tesla_api", "label": "Tesla API", "last_ms": api, "received_ms": api + 1_000}]
        n = self.now(state="driving", driving=True, at_ms=api, inputs=inputs, rear_motor_kw=cur(42.5),
                     set_speed_kph=cur(96.56064), speed_limit_kph=cur(104.60736), rear_motor_c=cur(61.0))
        s = stats_of(n, self.C, api)
        self.assertGreater(api - (smo - 1_000), LIVE_MS)
        self.assertEqual([s[k]["text"] for k in ("setSpeed", "speedLimit", "rearMotorPower")],
                         ["97 km/h", "105 km/h", "42.5 kW"], "driving: shown though an API's sample is newer")
        # parked with Sentry: the vehicle bus's logs go on (SMO's newest moves) without the chassis frames, so the
        # last drive's values are old against it, and parked anyway: none
        sentry = [dict(inputs[0], last_ms=smo + 600_000), inputs[1]]
        for over in (dict(state="parked", driving=False), dict(state="parked", driving=False, inputs=sentry),
                     dict(inputs=sentry)):
            s2 = stats_of(dict(n, **over), self.C, api)
            self.assertEqual([s2[k]["text"] for k in ("setSpeed", "speedLimit", "rearMotorPower", "rearMotorTemp")],
                             ["—", "—", "—", "61 °C"], over)

    def test_each_stat_says_when_its_value_was_said(self):
        from mockapi.resources.stream_deck import stats_of
        n = self.now(battery_c={"value": 21.0, "at_ms": 4_000_000}, lv_dcdc_v={"value": 14.0, "at_ms": 4_900_000},
                     lv_dcdc_a={"value": 20.0, "at_ms": 4_800_000}, software={"version": "2026.44.1"})
        s = stats_of(n, self.C, 5_000_000)
        self.assertEqual(s["batteryTemp"]["at_ms"], 4_000_000)
        self.assertEqual(s["battery"]["at_ms"], 1)
        self.assertEqual(s["state"]["at_ms"], 5_000_000, "the state: the Now's newest value")
        self.assertEqual(s["lv12Power"]["at_ms"], 4_800_000, "of two values, the older")
        # the time to full is counted down to now by the Now (the car's minutes at 1_000_000): as current as its newest
        self.assertEqual((s["timeToFull"]["at_ms"], s["doneAt"]["at_ms"]), (5_000_000, 5_000_000))
        self.assertIsNone(s["software"]["at_ms"], "a version is no reading")
        self.assertIsNone(s["speed"]["at_ms"], "no value")

    def test_tyres_only_while_the_slots_are_the_wheels(self):
        from mockapi.resources.stream_deck import stats_of
        self.assertEqual(stats_of(self.now(), self.C, 5_000_000)["tyreFL"]["text"], "2.9 bar")
        s = stats_of(self.now(tyres_slots_mapped=False), self.C, 5_000_000)
        for t in ("tyreFL", "tyreFR", "tyreRL", "tyreRR"):
            self.assertEqual((s[t]["value"], s[t]["text"]), (None, "—"))
