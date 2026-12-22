"""The updates a car was offered: the list, the Now's word of one that went, the timeline's rows and the events."""

from __future__ import annotations

import unittest

from .helpers import ServerCase

DAY = 86_400_000


class UpdateOffers(ServerCase):
    def test_the_list(self):
        d = self.c.get("/api/v1/cars/c2/update-offers")
        self.assertEqual([x["state"] for x in d["items"]], ["gone", "installed"])
        o = d["items"][0]
        self.assertEqual((o["version"], o["download_pct"]), ("2026.44.5", 100))
        self.assertLess(o["ended_from_ms"], o["ended_to_ms"])
        self.assertEqual([s["kind"] for s in o["steps"]], ["offered", "downloading", "downloaded"])
        self.assertEqual(self.c.get("/api/v1/cars/c1/update-offers")["items"][0]["state"], "waiting")
        self.assertEqual(self.c.get("/api/v1/cars/c3/update-offers")["items"], [])

    def test_the_now_tells_of_one_that_went(self):
        o = self.c.get("/api/v1/cars/c2/update-offers")["items"][0]
        n = self.c.get("/api/v1/cars/c2/now")["off_can"]
        self.assertFalse(n["update_available"]["value"])
        self.assertEqual((n["update_gone"]["from_ms"], n["update_gone"]["to_ms"]), (o["ended_from_ms"], o["ended_to_ms"]))
        self.assertIsNone(self.c.get("/api/v1/cars/c1/now")["off_can"]["update_gone"])

    def test_the_timeline_and_the_events(self):
        o = self.c.get("/api/v1/cars/c2/update-offers")["items"][0]
        rows = self.c.get("/api/v1/cars/c2/timeline?kinds=update_offered,update_gone&limit=50")["items"]
        self.assertEqual([x["kind"] for x in rows], ["update_gone", "update_offered", "update_offered"])
        self.assertEqual((rows[0]["start_ms"], rows[0]["ref"]), (o["ended_from_ms"], {"update_offer": o["id"]}))
        found = self.c.get("/api/v1/cars/c2/timeline?q=gone+without+installing&limit=50")["items"]
        self.assertEqual([x["kind"] for x in found], ["update_gone"])
        ev = self.c.get("/api/v1/cars/c2/events?types=update_gone")["items"]
        self.assertEqual([x["payload"]["version"] for x in ev], ["2026.44.5"])
        self.assertIs(ev[0]["payload"]["service_mode"], False)


if __name__ == "__main__":
    unittest.main()
