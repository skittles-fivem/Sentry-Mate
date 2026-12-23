"""Charges no input logged, as the server estimates them (docs/ui-api.md, "Estimated charges"): every row says
`flags.not_logged`, and with --not-logged car c1 has two: one with the cost of its other charges at home, one with its
energy alone. Both count where the document says so, and in nothing that needs a measured charge."""

from __future__ import annotations

from .helpers import DAY, NOW, ServerCase

LIST = "/api/v1/cars/c1/charges"
# what an estimate never has
UNKNOWN = ("charging_ms", "plugged_ms", "fast_charger", "dc_inlet_kwh", "losses_kwh", "efficiency_pct",
           "range_per_hour_km", "power_max_kw", "power_avg_kw", "outside_avg_c", "battery_avg_c", "charger_type")


class Plain(ServerCase):
    def test_every_charge_says_it_was_logged(self):
        page = self.c.get("/api/v1/charges?limit=200")
        self.assertTrue(all(x["flags"]["not_logged"] is False and x["charging_ms"] is not None for x in page["items"]))
        self.assertEqual(self.c.get("/api/v1/charges?not_logged=yes")["items"], [])
        self.assertEqual(self.c.get("/api/v1/charges?not_logged=no&limit=1")["totals"], page["totals"])
        rows = self.c.get("/api/v1/cars/c1/timeline?kinds=charge&limit=50")["items"]
        self.assertTrue(all(x["flags"]["not_logged"] is False for x in rows))


class Estimates(ServerCase):
    server_args = {"not_logged": True}

    def estimates(self):
        """(the one alone in its energy, the one at home), oldest first."""
        items = self.c.get(f"{LIST}?not_logged=yes&dir=asc&limit=50")["items"]
        self.assertEqual(len(items), 2)
        return items

    def test_the_rows(self):
        few, home = self.estimates()
        for x in (few, home):
            self.assertEqual(x["flags"], {"in_progress": False, "gap_ms": 0, "provisional": False, "not_logged": True})
            self.assertEqual([x[k] for k in UNKNOWN], [None] * len(UNKNOWN))
            self.assertIs(x["charger_type_set"], False)
            self.assertGreater(x["energy_added_kwh"], 0)
            self.assertGreater(x["end_soc_pct"], x["start_soc_pct"])
            self.assertTrue(x["energy_note"])
            # the window: from the end of the drive before to the start of the drive after
            before = self.c.get(f"/api/v1/cars/c1/drives?to_ms={x['start_ms']}&limit=1")["items"][0]
            after = self.c.get(f"/api/v1/cars/c1/drives?from_ms={x['end_ms']}&dir=asc&limit=1")["items"][0]
            self.assertEqual((before["end_ms"], after["start_ms"]), (x["start_ms"], x["end_ms"]))
        self.assertEqual((few["kind"], few["energy_grid_kwh"], few["energy_grid_source"], few["cost"]), (None,) * 4)
        self.assertEqual((home["kind"], home["place"]["kind"], home["energy_grid_source"]), ("ac", "home", "estimated"))
        self.assertEqual(home["cost"]["source"], "estimated")
        self.assertGreater(home["energy_grid_kwh"], home["energy_added_kwh"])
        self.c.error("GET", f"{LIST}?not_logged=maybe", 400, "bad_input")

    def test_the_lists_and_totals(self):
        _, home = self.estimates()
        every = self.c.get(f"{LIST}?limit=1")["totals"]
        logged = self.c.get(f"{LIST}?not_logged=no&limit=1")["totals"]
        self.assertEqual((every["charges_not_logged"], logged["charges_not_logged"]), (2, 0))
        self.assertEqual(every["count"], logged["count"] + 2)
        self.assertGreater(every["energy_added_kwh"], logged["energy_added_kwh"])
        self.assertEqual(every["avg_duration_ms"], logged["avg_duration_ms"])
        self.assertEqual(every["cost_not_logged_by_currency"],
                         [{"currency": home["cost"]["currency"], "amount": home["cost"]["amount"]}])
        # no time, so no shortest time keeps one, and sorted by it they come last
        self.assertEqual(self.c.get(f"{LIST}?not_logged=yes&min_duration_min=1")["items"], [])
        for way in ("asc", "desc"):
            rows = self.walk(f"{LIST}?sort=duration&dir={way}", limit=200)
            self.assertEqual([x["flags"]["not_logged"] for x in rows[-3:]], [False, True, True], way)
        stats = "/api/v1/cars/c1/charging-stats"
        a, b = self.c.get(stats), self.c.get(f"{stats}?not_logged=no")
        self.assertEqual((a["count"], a["charges_not_logged"]), (b["count"] + 2, 2))
        for k in ("price_per_kwh", "heatmap", "start_bands", "end_bands", "runs", "share_above_80_pct"):
            self.assertEqual(a[k], b[k], k)
        self.assertEqual([v["ms"] for v in a["by_kind"].values()], [v["ms"] for v in b["by_kind"].values()])

    def test_the_places(self):
        few, home = self.estimates()
        path = "/api/v1/charging-stats/places?cars=c1&limit=200"
        every = {(x["place"], x["label"]): x for x in self.c.get(path)["items"]}
        logged = {(x["place"], x["label"]): x for x in self.c.get(f"{path}&not_logged=no")["items"]}
        self.assertEqual(sum(x["charges_not_logged"] for x in every.values()), 2)
        self.assertFalse(any(x["charges_not_logged"] or x["cost_not_logged_by_currency"] for x in logged.values()))
        for key, x in every.items():
            before = logged.get(key)
            self.assertEqual(x["sessions"] - x["charges_not_logged"], before["sessions"] if before else 0, key)
            self.assertEqual(x["price_per_kwh"], before["price_per_kwh"] if before else None, key)
        at_home = next(x for x in every.values() if x["place"] == home["place"]["id"])
        self.assertGreater(at_home["charges_not_logged"], 0)
        self.assertEqual(at_home["cost_not_logged_by_currency"],
                         [{"currency": home["cost"]["currency"], "amount": home["cost"]["amount"]}])
        _, _, csv = self.c.request("GET", f"{path}&format=csv")
        self.assertIn("charges_not_logged", csv.decode().splitlines()[0])
        # the saved places' counts, of every car and of this one
        for more in ("", "&car=c1"):
            rows = self.walk(f"/api/v1/places?sort=name{more}", limit=100)
            want = {}
            for x in (few, home):
                if x["place"]:
                    want[x["place"]["id"]] = want.get(x["place"]["id"], 0) + 1
            got = {p["id"]: p["counts"]["charges_not_logged"] for p in rows if p["counts"]["charges_not_logged"]}
            self.assertEqual(got, want, more)
        one = self.c.get(f"/api/v1/places/{home['place']['id']}")["counts"]
        self.assertGreater(one["charges"], one["charges_not_logged"])

    def test_the_page_and_its_curve(self):
        _, home = self.estimates()
        d = self.c.get(f"{LIST}/{home['id']}")
        self.assertEqual({k: d[k] for k in home}, home)
        self.assertEqual((d["wall_connector"], d["invoices"], d["gaps"]), (None, [], []))
        self.assertEqual(self.c.get(f"{LIST}/{d['prev']}")["next"], home["id"])
        self.assertEqual(self.c.get(f"{LIST}/{d['next']}")["prev"], home["id"])
        curve = self.c.get(f"{LIST}/{home['id']}/curve?fields=power_kw,soc_pct")
        self.assertEqual((curve["t_ms"], curve["values"]), ([], {"power_kw": [], "soc_pct": []}))
        self.c.error("PUT", f"{LIST}/{home['id']}/charger-type", 404, "no_such_charge", body={"type": "home"})

    def test_a_typed_cost(self):
        few, _ = self.estimates()
        to = f"{LIST}/{few['id']}/cost"
        e, _ = self.c.error("PUT", to, 422, "invalid", body={"mode": "per_minute", "amount": 0.1, "currency": "USD"})
        self.assertIn("mode", e["fields"])
        got = self.c.json("PUT", to, {"mode": "total", "amount": 7.5, "currency": "USD"})
        self.assertEqual(got["cost"], {"amount": 7.5, "currency": "USD", "source": "manual"})
        self.assertEqual(self.estimates()[0]["cost"], got["cost"])
        # typed by the owner, so it is a cost of the period and no estimate
        st = self.c.get(f"/api/v1/cars/c1/statistics?period=all&from_ms={few['start_ms']}&to_ms={few['end_ms']}")
        self.assertEqual((st["items"][0]["charges_priced"], st["items"][0]["charges_estimated"]), (1, 0))
        self.assertIsNone(self.c.json("DELETE", to)["cost"])

    def test_the_kwh_billed_typed_with_a_cost(self):
        # its grid energy, over the estimated one or where there is none; the one it keeps stays as it was
        few, home = self.estimates()
        totals = f"{LIST}?not_logged=yes&limit=1"
        for x in (few, home):
            page = f"{LIST}/{x['id']}"
            self.assertEqual(self.c.get(page)["energy_grid_kept_kwh"], x["energy_grid_kwh"])
            got = self.c.json("PUT", f"{page}/cost", {"mode": "per_kwh", "amount": 0.2, "currency": "USD",
                                                      "kwh_billed": 60})
            self.assertEqual((got["energy_grid_kwh"], got["energy_grid_source"]), (60, "typed"))
            self.assertEqual((got["energy_grid_kept_kwh"], got["efficiency_pct"]), (x["energy_grid_kwh"], None))
            self.assertEqual((got["cost"]["amount"], got["price_per_kwh"]["basis"]), (12.0, "billed"))
            t = self.c.get(totals)["totals"]
            self.assertEqual((t["energy_grid_typed"], t["energy_grid_estimated"]), (1, int(x is few)))
            back = self.c.json("DELETE", f"{page}/cost")
            self.assertEqual((back["energy_grid_kwh"], back["energy_grid_source"]),
                             (x["energy_grid_kwh"], x["energy_grid_source"]))

    def test_the_timeline_and_the_stay(self):
        for x in self.estimates():
            span = f"from_ms={x['start_ms']}&to_ms={x['end_ms']}"
            rows = self.c.get(f"/api/v1/cars/c1/timeline?{span}&limit=50")["items"]
            row = next(r for r in rows if r["kind"] == "charge")
            self.assertEqual((row["ref"], row["duration_ms"]), ({"charge": x["id"]}, None))
            self.assertTrue(row["flags"]["not_logged"])
            self.assertLessEqual({"charge", "parked", "gap"}, {r["kind"] for r in rows})
            stays = self.c.get(f"/api/v1/cars/c1/parked?{span}")["items"]
            self.assertEqual([(s.get("charge_not_logged"), s["energy_kwh"], s["range_lost_km"]) for s in stays],
                             [(x["id"], None, None)])
        stays = self.c.get(f"/api/v1/cars/c1/parked?from_ms={NOW - 2 * DAY}&limit=50")["items"]
        self.assertFalse(any("charge_not_logged" in s for s in stays))

    def test_the_reports(self):
        _, x = self.estimates()
        span = f"from_ms={x['start_ms']}&to_ms={x['end_ms']}"
        money = [{"currency": x["cost"]["currency"], "amount": x["cost"]["amount"]}]
        s = self.c.get(f"/api/v1/cars/c1/statistics?period=all&{span}")["items"][0]
        self.assertEqual([s[k] for k in ("charges", "charges_not_logged", "charges_priced", "charges_estimated")],
                         [1, 1, 0, 1])
        self.assertEqual((s["cost_by_currency"], s["cost_estimated_by_currency"], s["cost_total_by_currency"]),
                         ([], money, money))
        for path in (f"/api/v1/cars/c1/trip?{span}", f"/api/v1/visits/summary?cars=c1&{span}"):
            t = self.c.get(path)
            self.assertEqual((t["charges_not_logged"], t["cost_not_logged_by_currency"]), (1, money), path)
        t = self.c.get("/api/v1/cars/c1/totals")
        self.assertEqual((t["charges_not_logged"], t["charges"]), (2, self.c.get(f"{LIST}?limit=1")["totals"]["count"]))
        # nothing that shows a curve has one of them
        ids = {e["id"] for e in self.estimates()}
        curves = self.c.get(f"/api/v1/cars/c1/charging-stats/curves?{span}&last=20")["items"]
        self.assertFalse(ids & {c["charge"] for c in curves})
