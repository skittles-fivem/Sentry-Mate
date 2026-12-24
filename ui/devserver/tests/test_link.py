"""How good the SMO app's connection is (docs/ui-api.md, `/cars/{car}/link`): each scene of `--link` with every field, for
everyone who sees the car, and told to the open pages when it changes."""

from __future__ import annotations

from mockapi.config import LINK

from .helpers import NOW, Running, ServerCase

PATH = "/api/v1/cars/c1/link"
LAST = {"run", "seq", "t", "received_ms", "event", "up_s", "net", "rssi_dbm", "level", "internet", "rtt_ms", "can_age_ms",
        "logs_waiting", "last_upload_ms", "upload_error", "temp_c"}
STATES = {"rebooted": "restarted", "live-only": "ok"}


class Link(ServerCase):
    def test_every_scene(self):
        told = []
        publish = self.server.app.events.publish
        self.server.app.events.publish = lambda event, data, **kw: (told.append((event, data, kw)), publish(event, data, **kw))
        self.addCleanup(setattr, self.server.app.events, "publish", publish)
        self.assertEqual(self.c.get(PATH)["state"], "ok")
        for scene in LINK:
            self.c.json("POST", "/__dev/link", {"car": "c1", "scene": scene})
            v = self.c.get(PATH)
            self.assertEqual(v["state"], STATES.get(scene, scene.replace("-", "_")))
            self.assertEqual(v["rebooted"], scene == "rebooted")
            if scene == "none":
                self.assertEqual((v["last"], v["heard_ms"], v["recent"], v["outages"]), (None, None, [], []))
                continue
            self.assertEqual(set(v["last"]), LAST)
            self.assertLessEqual(v["heard_ms"], NOW)
            self.assertLessEqual(len(v["recent"]), 500)
            self.assertEqual([p["t"] for p in v["recent"]], sorted(p["t"] for p in v["recent"]))
            self.assertEqual({o["why"] for o in v["outages"]}, {"signal", "unit", "server"})
        self.assertEqual([x for x in told if x[0] == "link"], [("link", {"car": "c1"}, {"car": "c1"})] * len(LINK))
        self.c.error("POST", "/__dev/link", 400, "bad_input", body={"car": "c1", "scene": "loud"})
        self.c.error("POST", "/__dev/link", 404, "no_such_car", body={"car": "c99", "scene": "ok"})

    def test_who_sees_the_car(self):
        self.assertEqual(self.c.get("/api/v1/cars/c2/link")["state"], "none")
        w = Running(role="watch", link="weak")
        self.addCleanup(w.close)
        self.assertEqual(w.client().get(PATH)["state"], "weak")
        w.client().error("GET", "/api/v1/cars/c2/link", 404, "no_such_car")
