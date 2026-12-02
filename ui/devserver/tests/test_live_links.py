"""GET /api/v1/integrations/live-links: the live streams that are on, with when each car's newest frame arrived and how
long ago that was by the server's clock (docs/ui-api.md, "Live stream of a car's CAN Bridge"), and the dev server's
`POST /__dev/live-frame` that stands for a frame arriving."""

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
        self.assertEqual(set(s), {"car", "since_ms", "last_frame_ms", "age_ms"})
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
