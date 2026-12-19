"""The local TeslaMate input (docs/ui-api.md, "Integrations: Local TeslaMate"): admin only, the password asked again,
the made-up broker and cars, the plain text rule, the kept password, tests, matching, pause, removal, audit entries,
the network rows, health, and that no answer ever holds a password. Every host and VIN here is made up."""

from __future__ import annotations

import json

from .helpers import ServerCase

PW = "sentry-mate-dev"
BASE = "/api/v1/integrations/teslamate"
SECRET = "made-up-broker-secret"


class Teslamate(ServerCase):
    def no_password(self, data):
        raw = json.dumps(data)
        self.assertNotIn(SECRET, raw)
        self.assertNotIn('"password"', raw)

    def put(self, mqtt, database=None, expect=200, **kw):
        v = self.c.get(BASE)["version"]
        body = {"version": v, "mqtt": mqtt, "confirm_password": PW}
        if database is not None:
            body["database"] = database
        return self.c.json("PUT", BASE, body, expect=expect)

    def put_error(self, status, code, mqtt, database=None):
        v = self.c.get(BASE)["version"]
        body = {"version": v, "mqtt": mqtt, "confirm_password": PW}
        if database is not None:
            body["database"] = database
        e, _ = self.c.error("PUT", BASE, status, code, body=body)
        return e

    def test_1_seeded(self):
        t = self.c.get(BASE)
        self.assertTrue(t["enabled"])
        self.assertEqual((t["mqtt"]["host"], t["mqtt"]["port"], t["mqtt"]["prefix"], t["mqtt"]["password_set"]),
                         ("192.0.2.10", 1883, "teslamate", False))
        self.assertFalse(t["database"]["enabled"])
        self.assertEqual(t["status"]["mqtt"]["state"], "connected")
        self.assertEqual(t["status"]["database"]["state"], "off")
        self.assertEqual(t["hosts"], ["192.0.2.10:1883"])
        cars = {c["teslamate_car"]: c for c in t["cars"]}
        self.assertEqual((cars["1"]["match"], cars["1"]["suggested"]), (None, "c2"))
        self.assertEqual(cars["2"]["match"], "leave_out")
        net = {x["purpose"]: x for x in self.c.get("/api/v1/network")["outbound"]}
        self.assertEqual((net["teslamate_mqtt"]["host"], net["teslamate_mqtt"]["enabled"]), ("192.0.2.10:1883", True))
        self.assertFalse(net["teslamate_db"]["enabled"])
        h = self.c.get("/api/v1/system/health")["teslamate_local"]
        self.assertEqual((h["enabled"], h["mqtt_state"], h["database_state"]), (True, "connected", "off"))
        self.assertEqual(self.c.get("/api/v1/cars/c1/drives?source=teslamate_local")["items"], [])

    def test_2_rules(self):
        m = {"host": "192.0.2.10", "port": 1883, "tls": False, "prefix": "teslamate"}
        self.c.error("PUT", BASE, 403, "password_needed", body={"version": 4, "mqtt": m})
        # a password over plain TCP needs the tick
        e = self.put_error(422, "plaintext_password", dict(m, password=SECRET))
        self.assertIn("mqtt.password", e["fields"])
        e = self.put_error(422, "plaintext_password", m, {"enabled": True, "host": "192.0.2.10", "password": SECRET})
        self.assertIn("database.password", e["fields"])
        self.put_error(422, "invalid", dict(m, pin_sha256="ab" * 32))  # a pin needs TLS
        for bad in ("tm/+", "tm/#", "$SYS", "tm//x", "/tm"):
            self.put_error(422, "invalid", dict(m, prefix=bad))
        self.put_error(422, "invalid", dict(m, host="mqtt://192.0.2.10"))
        t = self.put(dict(m, password=SECRET, allow_unencrypted=True))
        self.no_password(t)
        self.assertTrue(t["mqtt"]["password_set"])
        # kept with the same host: fine; a new host needs it again
        self.put(dict(m, allow_unencrypted=True))
        e = self.put_error(422, "password_resend", dict(m, host="192.0.2.12", allow_unencrypted=True))
        self.assertIn("mqtt.password", e["fields"])
        # a kept password with the tick off again is refused
        self.put_error(422, "plaintext_password", m)
        # with TLS (and a pin) it is fine
        t = self.put(dict(m, port=8883, tls=True, pin_sha256=":".join(["AB"] * 32), password=SECRET))
        self.assertEqual(t["mqtt"]["pin_sha256"], "ab" * 32)
        # kept with the same pin, however it is written; another one, or none, needs it again (a test too)
        tls = dict(m, port=8883, tls=True)
        self.put(dict(tls, pin_sha256="AB" * 32))
        for pin in ("cd" * 32, None):
            self.put_error(422, "password_resend", dict(tls, pin_sha256=pin))
            self.c.error("POST", BASE + "/test", 422, "password_resend",
                         body={"target": "mqtt", "mqtt": dict(tls, pin_sha256=pin)})
        t = self.put(dict(m, password=None))
        self.assertFalse(t["mqtt"]["password_set"])
        self.no_password(self.c.get("/api/v1/audit?limit=500"))

    def test_3_test_match_pause_remove(self):
        # a test takes the admin's session alone: no password asked again (one sent is an unknown field)
        self.c.error("POST", BASE + "/test", 400, "bad_input", body={"target": "mqtt", "confirm_password": PW})
        r = self.c.json("POST", BASE + "/test", {"target": "mqtt"})
        self.assertTrue(r["ok"])
        self.assertEqual(r["cars_seen"], ["1", "2"])
        r = self.c.json("POST", BASE + "/test", {"target": "mqtt", "mqtt": {"host": "refused.example", "port": 1883}})
        self.assertEqual((r["ok"], r["error"]), (False, "connection_refused"))
        r = self.c.json("POST", BASE + "/test", {"target": "database", "database": {
            "host": "192.0.2.10", "database": "postgres"}})
        self.assertEqual(r["error"], "not_teslamate")
        self.c.error("POST", BASE + "/test", 422, "plaintext_password", body={
            "target": "database", "database": {"host": "192.0.2.10", "password": SECRET}})
        cars = self.c.get(BASE + "/cars")
        self.c.error("PUT", BASE + "/cars", 409, "car_taken", body={
            "version": cars["version"], "items": [{"teslamate_car": "1", "match": "c2"},
                                                  {"teslamate_car": "2", "match": "c2"}]})
        cars = self.c.json("PUT", BASE + "/cars", {"version": cars["version"], "items": [
            {"teslamate_car": "1", "match": "c2"}]})
        self.assertEqual(cars["items"][0]["match"], "c2")
        t = self.c.json("PATCH", BASE, {"version": cars["version"], "paused": True, "confirm_password": PW})
        self.assertEqual((t["paused"], t["status"]["mqtt"]["state"]), (True, "paused"))
        self.c.error("PATCH", BASE, 409, "stale_version", body={"version": 1, "paused": False, "confirm_password": PW})
        self.assertEqual(self.c.json("DELETE", BASE, {"confirm_password": PW}), {"deleted": True})
        t = self.c.get(BASE)
        self.assertEqual((t["enabled"], t["version"], t["status"]["mqtt"]["state"], t["cars"]), (False, 0, "off", []))
        # added again: 201
        t = self.c.json("PUT", BASE, {"version": 0, "mqtt": {"host": "192.0.2.20", "port": 1883},
                                      "confirm_password": PW}, expect=201)
        self.assertTrue(t["enabled"])
        actions = {e["action"] for e in self.c.get("/api/v1/audit?limit=500")["items"]}
        for want in ("teslamate-local-added", "teslamate-local-car-matched", "teslamate-local-paused",
                     "teslamate-local-removed"):
            self.assertIn(want, actions)


    def test_4_password_removed_only_by_null(self):
        """The page's own "Remove the saved password" button sends the saved settings with `password: null`; a Save
        without a password field (or without the part at all) keeps it, so nothing but that button removes one."""
        m = {"host": "192.0.2.10", "port": 1883, "tls": False, "prefix": "teslamate", "allow_unencrypted": True}
        db = {"enabled": True, "host": "192.0.2.10", "port": 5432, "database": "teslamate", "username": "teslamate",
              "tls": False, "allow_unencrypted": True, "interval_s": 300}
        t = self.put(dict(m, password=SECRET), dict(db, password=SECRET))
        self.assertEqual((t["mqtt"]["password_set"], t["database"]["password_set"]), (True, True))
        # the field absent: kept (both parts)
        t = self.put(m, db)
        self.assertEqual((t["mqtt"]["password_set"], t["database"]["password_set"]), (True, True))
        # the part absent: kept
        t = self.put(m)
        self.assertTrue(t["database"]["password_set"])
        # null on the database part alone: that one removed, every other setting as saved, MQTT's kept
        t = self.put(m, dict(db, password=None))
        self.assertFalse(t["database"]["password_set"])
        self.assertTrue(t["mqtt"]["password_set"])
        self.assertEqual((t["database"]["enabled"], t["database"]["host"], t["database"]["interval_s"]),
                         (True, "192.0.2.10", 300))
        # and on MQTT
        t = self.put(dict(m, password=None))
        self.assertFalse(t["mqtt"]["password_set"])
        self.no_password(self.c.get(BASE))


class TeslamateLimitedAdmin(ServerCase):
    """An admin of some cars (c1) knows of the local TeslaMate only when one of its cars is matched to a car they see:
    until then it is as if none were added; then only those cars, and none of what came in for every car."""

    a = None

    def setUp(self):
        from mockapi.resources import teslamate
        st = self.server.app.store
        teslamate.seed(st, self.server.app.clock.now())
        if self.a is None:
            type(self).a = self.limited_admin()

    def match(self, car, to):
        self.c.json("PUT", BASE + "/cars", {"version": self.c.get(BASE)["version"],
                                            "items": [{"teslamate_car": car, "match": to}]})

    def test_1_not_added_until_a_car_of_theirs_is_matched(self):
        for m, path, body in (("GET", "/cars", None), ("PUT", "/cars", {"version": 4, "items": []}),
                              ("PATCH", "", {"version": 4, "paused": True, "confirm_password": PW}),
                              ("DELETE", "", {"confirm_password": PW})):
            self.a.error(m, BASE + path, 404, "teslamate_not_added", body=body)
        v = self.a.get(BASE)
        self.assertEqual((v["enabled"], v["cars"], v["hosts"], v["version"]), (False, [], [], 0))
        self.assertEqual(v["status"]["mqtt"]["state"], "off")
        self.assertTrue(self.c.get(BASE)["enabled"])
        self.match("1", "c2")  # a car they do not see
        self.assertFalse(self.a.get(BASE)["enabled"])
        self.a.error("GET", BASE + "/cars", 404, "teslamate_not_added")

    def test_2_then_only_their_cars_and_nothing_that_came_in(self):
        self.match("1", "c1")
        v = self.a.get(BASE)
        self.assertEqual((v["enabled"], [c["teslamate_car"] for c in v["cars"]], v["hosts"]),
                         (True, ["1"], ["192.0.2.10:1883"]))
        self.assertEqual(v["mqtt"]["host"], "192.0.2.10")
        for k in ("last_message_ms", "messages_today", "last_error"):
            self.assertIsNone(v["status"]["mqtt"][k], k)
        for k in ("drives", "charges", "positions", "last_error"):
            self.assertIsNone(v["status"]["database"][k], k)
        self.assertEqual(v["status"]["mqtt"]["state"], "connected")
        every = self.c.get(BASE)
        self.assertEqual(len(every["cars"]), 2)
        self.assertTrue(every["status"]["mqtt"]["messages_today"] > 0)
        self.assertEqual([c["teslamate_car"] for c in self.a.get(BASE + "/cars")["items"]], ["1"])
        self.assertEqual(self.a.get(BASE + "/cars")["version"], every["version"])
        self.assertNotIn("sealed", json.dumps(v))
        # changing it is the admin of every car's
        for m, path, body in (("PUT", "", {"version": 4, "mqtt": {"host": "192.0.2.11"}, "confirm_password": PW}),
                              ("PATCH", "", {"version": 4, "paused": True, "confirm_password": PW}),
                              ("DELETE", "", {"confirm_password": PW}),
                              ("POST", "/test", {"target": "mqtt"})):
            self.a.error(m, BASE + path, 403, "not_allowed", body=body)
        self.assertFalse(self.c.get(BASE)["paused"])

    def test_3_matching_their_cars(self):
        self.match("1", "c1")
        path = BASE + "/cars"
        for car in ("2", "9"):
            e, _ = self.a.error("PUT", path, 422, "invalid", body={"version": 5, "items": [
                {"teslamate_car": car, "match": "c1"}]})
            self.assertEqual(e["fields"], {"items.0.teslamate_car": "TeslaMate has no such car here."})
        e, _ = self.a.error("PUT", path, 422, "invalid", body={"version": 5, "items": [
            {"teslamate_car": "1", "match": "new"}]})
        self.assertEqual(e["fields"], {"items.0.match": "Only an admin who sees every car can make a new car."})
        e, _ = self.a.error("PUT", path, 422, "invalid", body={"version": 5, "items": [
            {"teslamate_car": "1", "match": "c2"}]})
        self.assertEqual(e["fields"], {"items.0.match": "No such car."})
        v = self.a.get(path)["version"]
        r = self.a.json("PUT", path, {"version": v, "items": [{"teslamate_car": "1", "match": None}]})
        self.assertEqual(r["items"], [])
        self.assertFalse(self.a.get(BASE)["enabled"])

    def test_4_a_removed_one_answers_the_same(self):
        self.c.json("DELETE", BASE, {"confirm_password": PW})
        self.assertEqual(self.a.get(BASE), self.c.get(BASE))
        self.a.error("GET", BASE + "/cars", 404, "teslamate_not_added")

    def test_5_notices_are_for_the_admin_of_every_car(self):
        from mockapi.resources.teslamate import fail
        self.match("1", "c1")
        fail(self.server.app.store, "mqtt", "auth_failed", self.server.app.clock.now())
        want = lambda c: [n["code"] for n in c.get("/api/v1/notices")["items"] if n["code"].startswith("teslamate_")]  # noqa: E731
        self.assertEqual(want(self.c), ["teslamate_auth_failed"])
        self.assertEqual(want(self.a), [])


class TeslamateNotices(ServerCase):
    def codes(self):
        return [n["code"] for n in self.c.get("/api/v1/notices")["items"] if n["code"].startswith("teslamate_")]

    def test_troubles_are_notices_with_their_link_and_audit(self):
        from mockapi.resources.teslamate import fail
        st, now = self.server.app.store, self.server.app.clock.now()
        self.assertEqual(self.codes(), [])
        for code, want in (("connection_refused", "teslamate_connection_refused"), ("timeout", "teslamate_connection_refused"),
                           ("auth_failed", "teslamate_auth_failed"), ("pin_mismatch", "teslamate_pin_mismatch"),
                           ("quiet", "teslamate_quiet")):
            fail(st, "mqtt", code, now)
            self.assertEqual(self.codes(), [want], code)
            n = [x for x in self.c.get("/api/v1/notices")["items"] if x["code"] == want][0]
            self.assertEqual((n["level"], n["fix_link"], n["detail"]["part"]),
                             ("warning", "/settings/integrations#teslamate", "mqtt"))
            self.assertEqual(n["detail"]["error"], None if code == "quiet" else code)
        self.assertEqual(self.c.get(BASE)["status"]["mqtt"]["state"], "connected", "quiet: still connected")
        fail(st, "mqtt", None, now)
        self.assertEqual(self.codes(), [])
        # the database catch-up: only while it is on
        fail(st, "database", "query_failed", now)
        self.assertEqual(self.codes(), [])
        t = self.c.get(BASE)
        self.c.json("PUT", BASE, {"version": t["version"], "mqtt": {"host": "192.0.2.10", "port": 1883},
                                  "database": {"enabled": True, "host": "192.0.2.10"}, "confirm_password": PW})
        fail(st, "database", "query_failed", now)
        n = [x for x in self.c.get("/api/v1/notices")["items"] if x["code"] == "teslamate_catchup_failed"]
        self.assertEqual((len(n), n[0]["detail"]), (1, {"part": "database", "error": "query_failed"}))
        actions = {e["action"] for e in self.c.get("/api/v1/audit?limit=500")["items"]}
        for want in ("teslamate-local-connection-refused", "teslamate-local-auth-failed", "teslamate-local-pin-mismatch",
                     "teslamate-local-quiet", "teslamate-local-catchup-failed"):
            self.assertIn(want, actions)


class TeslamateNoticesWatch(ServerCase):
    server_args = {"role": "watch"}

    def test_admins_only(self):
        from mockapi.resources.teslamate import fail
        fail(self.server.app.store, "mqtt", "auth_failed", self.server.app.clock.now())
        self.assertFalse([n for n in self.c.get("/api/v1/notices")["items"] if n["code"].startswith("teslamate_")])


class TeslamateWatch(ServerCase):
    server_args = {"role": "watch"}

    def test_admin_only(self):
        for m, path in (("GET", BASE), ("GET", BASE + "/cars"), ("PUT", BASE), ("POST", BASE + "/test"),
                        ("PUT", BASE + "/cars"), ("DELETE", BASE)):
            self.c.error(m, path, 403, "not_allowed", body={} if m != "GET" else None)
