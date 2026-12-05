"""GET /api/v1/integrations/live-links: the live streams that are on, with when each car's newest frame arrived and how
long ago that was by the server's clock (docs/ui-api.md, "Live stream of a car's CAN Bridge"), and the dev server's
`POST /__dev/live-frame` that stands for a frame arriving; and the car's Overview showing its stream (`overview`): the
switch (admin, only while the stream is on, never for a sold car, off with the stream) and the Now's `live` part."""

from __future__ import annotations

from .helpers import NOW, ServerCase

BASE = "/api/v1/integrations/live-links"
PASSWORD = {"confirm_password": "sentry-mate-dev"}


class LiveLinks(ServerCase):
    def frame(self, body, expect=200):
        return self.c.json("POST", "/__dev/live-frame", body, expect=expect)

    def test_1_a_stream_with_no_frame_has_no_age(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        s = self.c.get(BASE)["streams"][0]
        self.assertEqual(set(s), {"car", "since_ms", "last_frame_ms", "age_ms", "overview"})
        self.assertIs(s["overview"], False)
        self.assertEqual((s["car"]["id"], s["last_frame_ms"], s["age_ms"]), ("c1", None, None))

    def test_2_a_frame_gives_the_time_it_arrived_and_its_age_by_the_servers_clock(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.frame({"car": "c1"})
        s = self.c.get(BASE)["streams"][0]
        self.assertEqual((s["last_frame_ms"], s["age_ms"]), (NOW, 0))
        self.frame({"car": "c1", "age_ms": 42_000})
        s = self.c.get(BASE)["streams"][0]
        self.assertEqual((s["last_frame_ms"], s["age_ms"]), (NOW - 42_000, 42_000))
        # none after 10 minutes without a frame, as the real live view lets go of the car
        self.frame({"car": "c1", "age_ms": 600_001})
        s = self.c.get(BASE)["streams"][0]
        self.assertEqual((s["last_frame_ms"], s["age_ms"]), (None, None))

    def test_3_a_frame_needs_the_stream_on_and_a_car(self):
        self.c.json("PATCH", f"{BASE}/c2", {"stream": False})
        e = self.c.json("POST", "/__dev/live-frame", {"car": "c2"}, expect=409)["error"]
        self.assertEqual(e["code"], "live_off")
        e = self.c.json("POST", "/__dev/live-frame", {"car": "c99"}, expect=404)["error"]
        self.assertEqual(e["code"], "no_such_car")
        self.c.json("POST", "/__dev/live-frame", {"car": "c1", "age_ms": -1}, expect=400)
        self.assertEqual(self.c.request("GET", "/__dev/live-frame")[0], 405)

    def test_4_turned_off_the_frames_are_forgotten(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.frame({"car": "c1"})
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        s = self.c.get(BASE)["streams"][0]
        self.assertEqual((s["last_frame_ms"], s["age_ms"]), (None, None))

    def live_of(self, car):
        return self.c.get(f"/api/v1/cars/{car}/now")["live"]

    def test_5_the_overview_switch_needs_the_stream_and_goes_off_with_it(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        e = self.c.json("PATCH", f"{BASE}/c1", {"overview": True}, expect=409)["error"]
        self.assertEqual(e["code"], "live_off")
        self.c.json("PATCH", f"{BASE}/c1", {"overview": True, "stream": True}, expect=400)
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c1", {"overview": "yes"}, expect=400)
        s = self.c.json("PATCH", f"{BASE}/c1", {"overview": True})["streams"]
        self.assertIs(next(x for x in s if x["car"]["id"] == "c1")["overview"], True)
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        s = self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})["streams"]
        self.assertIs(next(x for x in s if x["car"]["id"] == "c1")["overview"], False, "off with the stream")
        actions = [(a["action"], a.get("target")) for a in self.c.get("/api/v1/audit?limit=100")["items"]]
        self.assertIn(("live-overview-enabled", "live-link:c1"), actions)
        self.assertIn(("live-overview-disabled", "live-link:c1"), actions)

    def test_6_the_now_carries_the_stream_while_its_overview_shows_it(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.frame({"car": "c1"})
        self.assertIsNone(self.live_of("c1"), "not shown until the switch is on")
        self.c.json("PATCH", f"{BASE}/c1", {"overview": True})
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual(n["live"], {"state": "live", "last_frame_ms": NOW, "arrived_ms": NOW, "age_s": 0, "every_s": 5})
        self.assertEqual(n["inputs"][0]["kind"], "smo_live")
        self.assertEqual(n["soc_pct"]["sources"], [{"kind": "smo_live", "label": "Live stream from the car"}])
        self.assertFalse(n["stale"])
        self.assertIsNone(self.live_of("c2"), "another car's Now has none")
        # 20 s without a frame: stopped, the stored values with their own sources
        self.frame({"car": "c1", "age_ms": 20_000})
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual((n["live"]["state"], n["live"]["age_s"]), ("stopped", 20))
        self.assertNotIn("smo_live", str(n))
        self.c.json("PATCH", f"{BASE}/c1", {"overview": False})
        self.assertIsNone(self.live_of("c1"))

    def test_9_a_sold_cars_overview_shows_no_stream(self):
        self.c.json("PATCH", f"{BASE}/c3", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c3", {"overview": True})
        car = self.c.get("/api/v1/cars/c3")
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": True, "sold_date": "2026-03-14"})
        s = next(x for x in self.c.get(BASE)["streams"] if x["car"]["id"] == "c3")
        self.assertIs(s["overview"], False)
        self.frame({"car": "c3"})
        self.assertIsNone(self.live_of("c3"))
        e = self.c.json("PATCH", f"{BASE}/c3", {"overview": True}, expect=409)["error"]
        self.assertEqual(e["code"], "car_sold")
        # as the real server: the switch went off for good, and that was audited; not sold again, it stays off
        actions = [(a["action"], a.get("target")) for a in self.c.get("/api/v1/audit?limit=100")["items"]]
        self.assertIn(("live-overview-disabled", "live-link:c3"), actions)
        car = self.c.get("/api/v1/cars/c3")
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": False})
        s = next(x for x in self.c.get(BASE)["streams"] if x["car"]["id"] == "c3")
        self.assertIs(s["overview"], False)
        self.frame({"car": "c3"})
        self.assertIsNone(self.live_of("c3"))

    def test_10_a_sold_car_is_not_marked_not_sold_while_the_switches_cannot_be_read(self):
        self.c.json("PATCH", f"{BASE}/c3", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c3", {"overview": True})
        self.c.json("POST", "/__dev/live-streams-file", {"readable": False})
        car = self.c.get("/api/v1/cars/c3")
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": True, "sold_date": "2026-03-14"})
        car = self.c.get("/api/v1/cars/c3")
        st, hd, raw = self.c.request("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": False})
        self.assertEqual(st, 503, raw)
        self.assertIn("streams_unreadable", raw.decode())
        self.assertIn("retry-after", hd)
        self.assertIs(self.c.get("/api/v1/cars/c3")["sold"], True)
        # readable again: the sold car's switch goes off (audited once), and the same change marks it not sold
        self.c.json("POST", "/__dev/live-streams-file", {"readable": True})
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": False})
        self.assertIs(self.c.get("/api/v1/cars/c3")["sold"], False)
        s = next(x for x in self.c.get(BASE)["streams"] if x["car"]["id"] == "c3")
        self.assertIs(s["overview"], False)
        items = self.c.get("/api/v1/audit?limit=100")["items"]
        off = [a for a in items if (a["action"], a.get("target")) == ("live-overview-disabled", "live-link:c3")]
        self.assertEqual(len(off), 1, off)

    def test_11_the_unreadable_file_is_answered_before_the_change_is_checked(self):
        self.c.json("PATCH", f"{BASE}/c3", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c3", {"overview": True})
        self.c.json("POST", "/__dev/live-streams-file", {"readable": False})
        car = self.c.get("/api/v1/cars/c3")
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": True, "sold_date": "2026-03-14"})
        # a stale version and an invalid name: the real server answers 503 first (the switch must be known off)
        st, _, raw = self.c.request("PATCH", "/api/v1/cars/c3", {"version": 1, "sold": False, "name": ""})
        self.assertEqual(st, 503, raw)
        self.assertIn("streams_unreadable", raw.decode())
        # readable: the change is checked after, and a failing one leaves the car sold
        self.c.json("POST", "/__dev/live-streams-file", {"readable": True})
        e = self.c.json("PATCH", "/api/v1/cars/c3", {"version": 1, "sold": False}, expect=409)["error"]
        self.assertEqual(e["code"], "stale_version")
        self.assertIs(self.c.get("/api/v1/cars/c3")["sold"], True)
        # (the car is left not sold, as the others find it)
        car = self.c.get("/api/v1/cars/c3")
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "sold": False})
