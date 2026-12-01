"""The days a car's answers are grouped into follow the viewer's own time zone (/me/preferences time_zone), as the
real server: two accounts, the admin in Pacific/Auckland and the watch account in America/Los_Angeles, each see the
same car's statistics days start at their own midnights; the answers say which zone; asked in turn, neither ever
gets the other's (the kept rows are kept per zone); a zone sent with the request changes nothing; the Connections
overview's Today, the Tesla and TeslaFi requests today and the Wall Connector report count from the viewer's own
midnight (a capped connection stays per UTC day); Automatic is the car's own zone again."""

import datetime
import unittest
from zoneinfo import ZoneInfo

from tests.helpers import ServerCase

PW = "sentry-mate-dev"

DAY = 86_400_000
NOW = 1794850200000  # the dev server's held clock: 17:30 UTC on Nov 16, 2026
NZ, LA = "Pacific/Auckland", "America/Los_Angeles"


def is_midnight(ms, zone):
    t = datetime.datetime.fromtimestamp(ms / 1000, ZoneInfo(zone))
    return (t.hour, t.minute, t.second) == (0, 0, 0)


def midnight(ms, zone):
    d = datetime.datetime.fromtimestamp(ms / 1000, ZoneInfo(zone)).date()
    return int(datetime.datetime(d.year, d.month, d.day, tzinfo=ZoneInfo(zone)).timestamp() * 1000)


class ViewerDays(ServerCase):
    def setUp(self):
        self.w = self.server.client()
        self.w.cookie = "sentry-mate=out"
        self.w.json("POST", "/api/v1/session", {"name": "watch", "password": PW})

    def tearDown(self):
        for c in (self.c, self.w):
            c.json("PATCH", "/api/v1/me/preferences", {"time_zone": None})

    def stats(self, c, extra=""):
        d = c.get(f"/api/v1/cars/c1/statistics?period=day&from_ms={NOW - 6 * DAY}&to_ms={NOW}{extra}")
        return d["items"]

    def test_each_viewer_has_their_own_days(self):
        car_zone = self.c.get("/api/v1/cars/c1")["time_zone"]
        self.assertNotEqual(car_zone, NZ)
        self.assertEqual(self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": NZ})["time_zone"], NZ)
        self.assertEqual(self.w.json("PATCH", "/api/v1/me/preferences", {"time_zone": LA})["time_zone"], LA)
        for _ in range(3):  # in turn: never the other's kept rows
            for c, zone in ((self.c, NZ), (self.w, LA)):
                rows = self.stats(c)
                self.assertTrue(rows)
                for r in rows:
                    self.assertEqual(r["time_zone"], zone)
                    # (the first day starts where the period does)
                    start = r["period_start_ms"]
                    self.assertTrue(start == NOW - 6 * DAY or is_midnight(start, zone), (zone, r["label"], start))
                # the days are this zone's: a day's label is its local date
                self.assertTrue(any(is_midnight(r["period_start_ms"], zone) for r in rows))
        # a zone sent with the request is not the viewer's: it changes nothing
        self.assertTrue(all(r["time_zone"] == LA for r in self.stats(self.w, f"&tz={NZ}")))
        # the battery's level by day and the charging hours say the same zone
        lv = self.w.get(f"/api/v1/cars/c1/battery-level?bucket=day&from_ms={NOW - 6 * DAY}&to_ms={NOW}")
        self.assertEqual(lv["time_zone"], LA)
        # Automatic: the car's own days again
        self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": None})
        for r in self.stats(self.c):
            self.assertEqual(r["time_zone"], car_zone)
            self.assertTrue(r["period_start_ms"] == NOW - 6 * DAY or is_midnight(r["period_start_ms"], car_zone))

    def test_a_cursor_over_days_is_refused_in_another_zone(self):
        # as the real server: the days' lists name the viewer's zone in their cursor (400 on after in another)
        period = f"from_ms={NOW - 20 * DAY}&to_ms={NOW}"
        for path in (f"/api/v1/cars/c1/statistics?period=day&{period}", f"/api/v1/cars/c1/mileage?group=day&{period}",
                     f"/api/v1/cars/c1/storage?{period}"):
            self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": NZ})
            nxt = self.c.get(f"{path}&limit=1")["next"]
            self.assertTrue(nxt, path)
            self.c.get(f"{path}&limit=1&after={nxt}")  # the same zone takes it
            self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": LA})
            e = self.c.get(f"{path}&limit=1&after={nxt}", expect=400)["error"]
            self.assertEqual((e["code"], "after" in e["fields"]), ("bad_input", True), path)
            self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": None})
            self.c.get(f"{path}&limit=1&after={nxt}", expect=400)  # Automatic is another zone too
        # a list that is not over days keeps its cursor across zones, as the server's
        self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": NZ})
        nxt = self.c.get(f"/api/v1/cars/c1/drives?{period}&limit=1")["next"]
        self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": LA})
        self.c.get(f"/api/v1/cars/c1/drives?{period}&limit=1&after={nxt}")

    def test_today_counts_from_the_viewers_midnight(self):
        self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": NZ})
        ov = self.c.get("/api/v1/integrations/overview")
        self.assertTrue(ov["connections"])
        for x in ov["connections"]:
            if x["today"]["cap"] is None:
                self.assertEqual((x["today"]["time_zone"], x["today"]["since_ms"]), (NZ, midnight(NOW, NZ)), x["id"])
            else:
                self.assertEqual((x["today"]["time_zone"], x["today"]["since_ms"]), ("UTC", NOW - NOW % DAY), x["id"])
        for path in ("/api/v1/integrations/tesla", "/api/v1/integrations/teslafi"):
            self.assertEqual(self.c.get(path)["polls_today_zone"], NZ, path)
        # the Wall Connector report's bars: the admin's days and the watch account's
        self.w.json("PATCH", "/api/v1/me/preferences", {"time_zone": LA})
        for c, zone in ((self.c, NZ), (self.w, LA)):
            rep = c.get("/api/v1/wall-connector-report")
            self.assertEqual(rep["time_zone"], zone)
            self.assertTrue(rep["buckets"])
            self.assertTrue(all(is_midnight(b["start_ms"], zone) for b in rep["buckets"]), zone)
        # Automatic: since midnight UTC, as before
        self.c.json("PATCH", "/api/v1/me/preferences", {"time_zone": None})
        self.assertEqual(self.c.get("/api/v1/integrations/tesla")["polls_today_zone"], "UTC")


if __name__ == "__main__":
    unittest.main()
