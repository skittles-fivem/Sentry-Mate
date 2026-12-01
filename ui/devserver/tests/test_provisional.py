"""A drive or charge under way that the history has no row of yet, as the server lists it (docs/ui-api.md,
"Provisional"): every row says `flags.provisional`, and with --provisional (the history behind) the drive c1 drives
and the charge c2 charges are provisional rows of the lists sorted by start, left out of their summary and totals and
of lists sorted by anything else, and the Now's drive says so."""

from __future__ import annotations

from urllib.parse import quote

from .helpers import ServerCase

# the fields a provisional row has a value for, besides its id, car and time zone
DRIVE_KNOWN = {"start_ms", "duration_ms", "start_odometer_km", "distance_km"}
CHARGE_KNOWN = {"start_ms", "charging_ms"}


class Plain(ServerCase):
    def test_every_row_says_whether_it_is_provisional(self):
        for path in ("/api/v1/cars/c1/drives?limit=20", "/api/v1/cars/c2/charges?limit=20", "/api/v1/charges?limit=20"):
            items = self.c.get(path)["items"]
            self.assertTrue(items, path)
            self.assertTrue(all(x["flags"]["provisional"] is False for x in items), path)
        self.assertIs(self.c.get("/api/v1/cars/c1/now")["drive"]["provisional"], False)


class Behind(ServerCase):
    server_args = {"provisional": True}

    def test_the_drive_under_way_is_a_provisional_row_of_the_list_by_start(self):
        page = self.c.get("/api/v1/cars/c1/drives?limit=5")
        p = page["items"][0]
        self.assertEqual((p["flags"]["provisional"], p["flags"]["in_progress"], p["end_ms"]), (True, True, None))
        self.assertIsNotNone(p["distance_km"])
        for k in ("energy_kwh", "wh_per_km", "speed_max_kph", "start_soc_pct", "end_soc_pct", "purpose"):
            self.assertIsNone(p[k], k)
        self.assertEqual(p["end"]["label"], "Driving now")
        self.assertTrue(all(not x["flags"]["provisional"] for x in page["items"][1:]))
        # the summary counts the history's rows alone
        self.assertEqual(page["summary"]["count"], len(self.walk("/api/v1/cars/c1/drives", limit=200)) - 1)
        # a list sorted by distance leaves it out
        far = self.walk("/api/v1/cars/c1/drives?sort=distance", limit=200)
        self.assertFalse(any(x["flags"]["provisional"] for x in far))
        # the Now's drive says so, with the same id
        d = self.c.get("/api/v1/cars/c1/now")["drive"]
        self.assertEqual((d["provisional"], d["drive_id"]), (True, p["id"]))

    def test_the_charge_under_way_is_a_provisional_row_with_no_place_or_cost(self):
        page = self.c.get("/api/v1/cars/c2/charges?limit=5")
        p = page["items"][0]
        self.assertEqual((p["flags"]["provisional"], p["flags"]["in_progress"], p["end_ms"]), (True, True, None))
        for k in ("energy_added_kwh", "cost", "place", "kind", "position", "power_max_kw", "start_soc_pct"):
            self.assertIsNone(p[k], k)
        self.assertGreater(p["charging_ms"], 0)
        self.assertEqual(page["totals"]["count"], len(self.walk("/api/v1/cars/c2/charges", limit=200)) - 1)
        long = self.walk("/api/v1/cars/c2/charges?sort=duration", limit=200)
        self.assertFalse(any(x["flags"]["provisional"] for x in long))

    def test_a_filter_by_what_the_charge_under_way_does_not_show_yet_leaves_it_out(self):
        p = self.c.get("/api/v1/cars/c2/charges?limit=1")["items"][0]
        self.assertTrue(p["flags"]["provisional"])
        # what the history will say of it: its place and kind (the detail is the history's row)
        real = self.c.get(f"/api/v1/cars/c2/charges/{p['id']}")
        self.assertIsNotNone(real["place"])
        self.assertIsNotNone(real["kind"])
        for q in (f"place_kind={real['place']['kind']}", f"kind={real['kind']}", f"places={real['place']['id']}",
                  "place_kind=none", f"q={quote(real['place']['name'])}"):
            for path in ("/api/v1/cars/c2/charges", "/api/v1/charges"):
                items = self.walk(f"{path}?{q}", limit=200)
                self.assertFalse(any(x["flags"]["provisional"] for x in items), f"{path}?{q}")
        # its kind is not known yet: kind=unknown keeps it
        items = self.c.get("/api/v1/cars/c2/charges?kind=unknown&limit=5")["items"]
        self.assertEqual([x["id"] for x in items if x["flags"]["provisional"]], [p["id"]])

    def test_a_filter_by_place_leaves_the_drive_under_way_out(self):
        p = self.c.get("/api/v1/cars/c1/drives?limit=1")["items"][0]
        self.assertTrue(p["flags"]["provisional"])
        real = self.c.get(f"/api/v1/cars/c1/drives/{p['id']}")
        pid = (real["start"]["place"] or {}).get("id")
        self.assertIsNotNone(pid)
        items = self.walk(f"/api/v1/cars/c1/drives?places={quote(str(pid))}", limit=200)
        self.assertFalse(any(x["flags"]["provisional"] for x in items))
