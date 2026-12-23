"""Charges: lists, detail, curve, costs and stats."""

from __future__ import annotations

from .helpers import NOW, ServerCase

CHARGE = {"id", "car", "start_ms", "end_ms", "charging_ms", "plugged_ms", "kind", "fast_charger", "place", "address",
          "position", "odometer_km", "energy_added_kwh", "energy_grid_kwh", "energy_grid_source", "energy_grid_note", "dc_inlet_kwh", "losses_kwh",
          "charger_type", "charger_type_set", "efficiency_pct", "efficiency_basis", "efficiency_note", "cost", "price_per_kwh", "start_soc_pct", "end_soc_pct", "start_range_km", "end_range_km",
          "range_added_km", "range_per_hour_km", "power_max_kw", "power_max_source", "power_avg_kw", "outside_avg_c", "battery_avg_c",
          "source", "has_gaps"}


class Charges(ServerCase):
    def test_all_cars(self):
        d = self.c.get("/api/v1/charges?limit=500")
        cars = {x["car"] for x in d["items"]}
        self.assertEqual(cars, {"c1", "c2", "c3", "c0"})  # the sold car's history counts in "all cars"
        for x in d["items"]:
            self.assertTrue(CHARGE <= set(x), CHARGE - set(x))
        t = d["totals"]
        self.assertEqual(set(t), {"count", "energy_added_kwh", "energy_grid_kwh", "energy_grid_known",
                                  "energy_grid_invoiced", "energy_grid_imported", "energy_grid_typed", "energy_grid_estimated",
                                  "dc_inlet_kwh", "cost_by_currency",
                                  "unpriced", "avg_duration_ms", "charges_not_logged",
                                  "cost_not_logged_by_currency"})
        self.assertEqual((t["charges_not_logged"], t["cost_not_logged_by_currency"]), (0, []))
        self.assertGreater(t["count"], 500)
        currencies = {c["currency"] for c in t["cost_by_currency"]}
        self.assertEqual(currencies, {"USD", "CAD"})
        self.assertGreater(t["unpriced"], 0)
        two = self.c.get("/api/v1/charges?cars=c1,c2&limit=500")
        self.assertEqual({x["car"] for x in two["items"]}, {"c1", "c2"})

    def test_kinds_and_costs(self):
        d = self.c.get("/api/v1/cars/c1/charges?limit=500")
        kinds = {x["kind"] for x in d["items"]}
        self.assertEqual(kinds, {"ac", "dc"})
        dc = next(x for x in d["items"] if x["kind"] == "dc")
        # a fast charger's grid side is not measured: none, or the kWh its Supercharger invoice billed
        if dc["energy_grid_source"] == "invoice":
            self.assertGreater(dc["energy_grid_kwh"], 0)
            # its efficiency is over the billed kWh when the two fit, labelled so
            if dc["efficiency_pct"] is not None:
                self.assertEqual(dc["efficiency_basis"], "billed")
                self.assertTrue(50 <= dc["efficiency_pct"] <= 100, dc)
            else:
                self.assertIsNone(dc["efficiency_basis"])
        else:
            self.assertEqual((dc["energy_grid_kwh"], dc["energy_grid_source"]), (None, None))
            self.assertEqual((dc["efficiency_pct"], dc["efficiency_basis"]), (None, None))
        self.assertGreater(dc["dc_inlet_kwh"], dc["energy_added_kwh"])
        self.assertEqual(dc["fast_charger"]["type"], "supercharger")
        ac = next(x for x in d["items"] if x["kind"] == "ac" and x["cost"])
        self.assertGreater(ac["energy_grid_kwh"], ac["energy_added_kwh"])
        self.assertAlmostEqual(ac["losses_kwh"], ac["energy_grid_kwh"] - ac["energy_added_kwh"], delta=0.01)
        free = self.c.get("/api/v1/cars/c3/charges?kind=dc&limit=500")["items"]
        self.assertTrue(any(x["cost"] and x["cost"]["source"] == "free_supercharging" for x in free))
        dcs = self.c.get("/api/v1/cars/c1/charges?kind=dc&limit=500")["items"]
        self.assertTrue(all(x["kind"] == "dc" for x in dcs))
        home = self.c.get("/api/v1/cars/c1/charges?place_kind=home&limit=500")["items"]
        self.assertTrue(home and all(x["place"]["kind"] == "home" for x in home))
        priced = self.c.get("/api/v1/cars/c1/charges?min_cost=5&limit=500")["items"]
        self.assertTrue(all(x["cost"]["amount"] >= 5 for x in priced))
        total = self.c.get("/api/v1/cars/c1/charges?limit=1")["totals"]
        yes = self.c.get("/api/v1/cars/c1/charges?priced=yes&limit=1")["totals"]
        no = self.c.get("/api/v1/cars/c1/charges?priced=no&limit=1")["totals"]
        self.assertEqual((yes["unpriced"], no["unpriced"]), (0, total["unpriced"]))
        self.assertEqual(yes["count"] + no["count"], total["count"])

    def test_phases(self):
        c1 = self.c.get("/api/v1/cars/c1/charges?place_kind=home&limit=1")["items"][0]
        c2 = self.c.get("/api/v1/cars/c2/charges?place_kind=home&limit=1")["items"][0]
        p1 = self.c.get(f"/api/v1/cars/c1/charges/{c1['id']}/curve?fields=phases&max_points=50")
        p2 = self.c.get(f"/api/v1/cars/c2/charges/{c2['id']}/curve?fields=phases&max_points=50")
        self.assertEqual({v for v in p1["values"]["phases"] if v}, {1})
        self.assertEqual({v for v in p2["values"]["phases"] if v}, {3})

    def test_curve_pack_volts_and_amps_are_the_logs_own_and_none_for_an_import(self):
        # a logged charge: the pack's volts and amps at every point with power, current positive into the pack
        for kind, lo_v, hi_a in (("dc", 330, 900), ("ac", 330, 60)):
            x = self.c.get(f"/api/v1/cars/c1/charges?kind={kind}&limit=20")
            x = next(i for i in x["items"] if any(s["kind"] == "smo" for s in i["sources"]))
            cv = self.c.get(f"/api/v1/cars/c1/charges/{x['id']}/curve?fields=power_kw,volts_v,amps_a&max_points=500")
            rows = [(p, v, a) for p, v, a in zip(*(cv["values"][f] for f in ("power_kw", "volts_v", "amps_a"))) if p]
            self.assertTrue(rows, kind)
            for p, v, a in rows:
                self.assertTrue(lo_v < v < 500, (kind, v))
                self.assertTrue(0 <= a < hi_a, (kind, a))
                self.assertAlmostEqual(v * a / 1000, p, delta=max(0.2, p * 0.02))
        # an imported charge: the charger's figures only, so the pack's columns are null all the way
        imported = None
        for car in ("c1", "c2", "c3", "c0"):
            items = self.c.get(f"/api/v1/cars/{car}/charges?limit=500")["items"]
            imported = next((i for i in items if i["source"] == "teslamate"), None)
            if imported:
                break
        self.assertIsNotNone(imported, "no imported charge in the made-up data")
        cv = self.c.get(f"/api/v1/cars/{imported['car']}/charges/{imported['id']}/curve?fields=power_kw,volts_v,amps_a")
        self.assertTrue(any(cv["values"]["power_kw"]))
        self.assertEqual({*cv["values"]["volts_v"], *cv["values"]["amps_a"]}, {None})
        # a charge the Tesla API alone saw: no battery controller readings either, so null columns too
        items = self.c.get("/api/v1/cars/c1/charges?limit=500")["items"]
        api = next(i for i in items if i["end_ms"] and [s["kind"] for s in i["sources"]] == ["tesla_api"])
        cv = self.c.get(f"/api/v1/cars/c1/charges/{api['id']}/curve?fields=power_kw,volts_v,amps_a")
        self.assertTrue(any(cv["values"]["power_kw"]))
        self.assertEqual({*cv["values"]["volts_v"], *cv["values"]["amps_a"]}, {None})

    def test_detail_curve_and_manual_cost(self):
        x = self.c.get("/api/v1/cars/c1/charges?kind=dc&limit=3")["items"][1]
        d = self.c.get(f"/api/v1/cars/c1/charges/{x['id']}")
        self.assertEqual(set(d["cost_breakdown"]), {"parts", "session_fee", "total", "gap_ms", "mode", "cycle"})
        self.assertTrue(d["prev"])
        cv = self.c.get(f"/api/v1/cars/c1/charges/{x['id']}/curve")
        self.assertEqual(cv["step_ms"], 1000)  # 1 Hz
        self.assertEqual(len(cv["t_ms"]), len(cv["values"]["power_kw"]))
        self.assertAlmostEqual(len(cv["t_ms"]), x["charging_ms"] / 1000, delta=3)
        self.assertGreater(max(v for v in cv["values"]["power_kw"] if v), 30)
        up = self.c.json("PUT", f"/api/v1/cars/c1/charges/{x['id']}/cost",
                         {"mode": "total", "amount": 12.5, "currency": "USD"})
        self.assertEqual(up["cost"], {"amount": 12.5, "currency": "USD", "source": "manual"})
        self.c.error("PUT", f"/api/v1/cars/c1/charges/{x['id']}/cost", 422, "invalid",
                     body={"mode": "total", "amount": 5, "currency": "XYZ"})
        self.assertEqual([i["applied"] for i in up["invoices"]], [False] * len(up["invoices"]))  # an entered cost wins
        back = self.c.json("DELETE", f"/api/v1/cars/c1/charges/{x['id']}/cost")
        # back to the Tesla invoice matched to the charge, else the place price
        self.assertEqual(back["cost"]["source"], "tesla_invoice" if d["invoices"] else "tariff")

    def test_a_charge_brings_its_drives_and_its_place_price(self):
        rows = self.c.get("/api/v1/cars/c1/charges?limit=200")["items"]
        done = [x for x in rows if x["end_ms"]]
        picked = [next(x for x in done if x["place"]), *[x for x in done if not x["place"]][:1], done[0], done[-1]]
        for x in picked:
            d = self.c.get(f"/api/v1/cars/c1/charges/{x['id']}")
            line = "/api/v1/cars/c1/timeline?kinds=drive"
            before = self.c.get(f"{line}&limit=1&to_ms={x['start_ms']}")["items"]
            self.assertEqual(d["drive_before"], before[0]["ref"]["drive"] if before else None)
            after = [i["ref"]["drive"] for i in self.walk(f"{line}&from_ms={x['end_ms']}", limit=500)]
            self.assertEqual(d["drive_after"], after[-1] if after else None)  # (newest first)
            if x["place"]:
                p = self.c.get(f"/api/v1/places/{x['place']['id']}")
                self.assertEqual((d["place_price"], d["place_time_zone"]), (p["price"], p["time_zone"]))
            else:
                self.assertNotIn("place_price", d)

    def test_the_curves_of_a_period_in_one_answer(self):
        rows = [x for x in self.c.get("/api/v1/cars/c1/charges?limit=200")["items"] if x["end_ms"]]
        first = rows[6]
        # from the middle of a charge on: that one reaches into the period
        a = (first["start_ms"] + first["end_ms"]) // 2
        q = f"from_ms={a}&to_ms={rows[2]['start_ms']}"
        ask = "fields=power_kw,volts_v&max_points=40"
        got = self.c.get(f"/api/v1/cars/c1/charging-stats/curves?{q}&{ask}")
        self.assertEqual([i["charge"] for i in got["items"]], [x["id"] for x in rows[3:7]])
        for i in got["items"]:
            one = self.c.get(f"/api/v1/cars/c1/charges/{i['charge']}/curve?{ask}")
            self.assertEqual({"car": "c1", "time_zone": got["time_zone"], **i["curve"]}, one)
        two = self.c.get(f"/api/v1/cars/c1/charging-stats/curves?{q}&{ask}&last=2")
        self.assertEqual(two["items"], got["items"][:2])
        self.c.error("GET", "/api/v1/cars/c1/charging-stats/curves?last=0", 400, "bad_input")

    def test_the_kind_of_charger(self):
        rows = self.c.get("/api/v1/cars/c1/charges?limit=500")["items"]
        self.assertTrue({"home", "supercharger"} <= {x["charger_type"] for x in rows})
        self.assertFalse(any(x["charger_type_set"] for x in rows))
        x = next(i for i in rows if i["end_ms"] and i["charger_type"] == "supercharger")
        path = f"/api/v1/cars/c1/charges/{x['id']}/charger-type"
        up = self.c.json("PUT", path, {"type": "service_center"})
        self.assertEqual((up["charger_type"], up["charger_type_set"]), ("service_center", True))
        self.c.error("PUT", path, 422, "invalid", body={"type": "moon"})
        up = self.c.json("PUT", path, {"type": None})
        self.assertEqual((up["charger_type"], up["charger_type_set"]), ("supercharger", False))

    def test_the_kwh_billed_entered_with_a_cost(self):
        rows = self.c.get("/api/v1/cars/c1/charges?kind=dc&limit=500")["items"]
        # a typed figure goes before an invoice's or an import's, which comes back without it
        x = next(i for i in rows if i["end_ms"] and i["energy_added_kwh"])
        path = f"/api/v1/cars/c1/charges/{x['id']}"
        paid = round(x["energy_added_kwh"] / 0.9, 3)
        up = self.c.json("PUT", path + "/cost", {"mode": "total", "amount": 12.5, "currency": "USD", "kwh_billed": paid})
        self.assertEqual((up["energy_grid_kwh"], up["energy_grid_source"], up["efficiency_basis"]), (paid, "typed", "typed"))
        self.assertAlmostEqual(up["efficiency_pct"], 90.0, delta=0.1)
        self.assertEqual(up["price_per_kwh"], {"value": round(12.5 / paid, 4), "basis": "billed_total"})
        self.assertEqual(up["manual_cost"]["kwh_billed"], paid)
        self.assertEqual(self.c.get("/api/v1/cars/c1/charges?kind=dc&limit=500")["totals"]["energy_grid_typed"], 1)
        # every page that divides a cost by its kWh takes it
        self.assertTrue(self.c.get("/api/v1/cars/c1/charging-stats")["price_per_kwh"])
        self.assertTrue(self.c.get("/api/v1/charging-stats/places")["items"])
        self.assertTrue(self.c.get("/api/v1/cars/c1/statistics?period=all"))
        up = self.c.json("PUT", path + "/cost", {"mode": "per_kwh", "amount": 0.5, "currency": "USD", "kwh_billed": paid})
        self.assertEqual(up["cost"]["amount"], round(0.5 * paid, 2))
        self.assertEqual(up["price_per_kwh"], {"value": 0.5, "basis": "billed"})
        for bad, field in (({"kwh_billed": 0}, "kwh_billed"), ({"kwh_billed": 1001}, "kwh_billed"),
                           ({"kwh_billed": paid, "energy_basis": "pack"}, "energy_basis")):
            e, _ = self.c.error("PUT", path + "/cost", 422, "invalid",
                                body={"mode": "per_kwh", "amount": 0.5, "currency": "USD", **bad})
            self.assertEqual(list(e["fields"]), [field])
        back = self.c.json("DELETE", path + "/cost")
        for k in ("energy_grid_kwh", "energy_grid_source", "efficiency_pct", "efficiency_basis"):
            self.assertEqual(back[k], x[k], k)

    def test_a_rate_per_kwh_needs_an_energy(self):
        from unittest import mock

        from mockapi.resources import charges as res

        x = self.c.get("/api/v1/cars/c1/charges?kind=ac&limit=3")["items"][1]
        path = f"/api/v1/cars/c1/charges/{x['id']}/cost"
        body = {"mode": "per_kwh", "amount": 0.45, "currency": "USD"}
        # a charge with no energy known (none in the made-up data): per kWh is refused on `mode`, nothing is kept
        for bare in ({"energy_added_kwh": None, "energy_grid_kwh": None}, {"energy_added_kwh": 0, "energy_grid_kwh": None}):
            with mock.patch.object(res, "get_charge", return_value=bare):
                e, _ = self.c.error("PUT", path, 422, "invalid", body=body)
                self.assertEqual(list(e["fields"]), ["mode"])
                # the pack's energy asked for, the grid's alone known: none to price either
                with mock.patch.object(res, "get_charge", return_value={"energy_added_kwh": None, "energy_grid_kwh": 9.0}):
                    self.c.error("PUT", path, 422, "invalid", body={**body, "energy_basis": "pack"})
        self.assertNotEqual(self.c.get(path[:-5])["cost"]["source"], "manual")
        # with its energy it is the rate times the energy
        up = self.c.json("PUT", path, body)
        self.assertEqual(up["cost"]["source"], "manual")
        self.assertEqual(up["price_per_kwh"]["value"], 0.45)
        self.c.json("DELETE", path)

    def test_stopped_mid_charge(self):
        g = self.c.get("/api/v1/cars/c1/charges?flags=gap&limit=500")["items"]
        self.assertTrue(g)
        cut = [x for x in g if x["flags"]["gap_ms"] > 3_600_000]
        self.assertTrue(cut)

    def test_stats(self):
        s = self.c.get("/api/v1/charging-stats")
        for k in ("count", "energy_added_kwh", "by_kind", "cost_by_currency", "price_per_kwh", "supercharger_cost",
                  "cost_per_100km", "start_bands", "end_bands", "heatmap", "runs", "share_above_80_pct",
                  "share_below_20_pct"):
            self.assertIn(k, s)
        self.assertEqual(len(s["heatmap"]["start"]), 7)
        self.assertEqual(len(s["heatmap"]["start"][0]), 24)
        self.assertEqual(sum(b["count"] for b in s["start_bands"]), s["count"])
        # the bands above 80 % hold what ended above it, not what stopped at it
        above = sum(b["count"] for b in s["end_bands"] if b["band"] in ("80-90", "90-100"))
        self.assertAlmostEqual(100 * above / s["count"], s["share_above_80_pct"], delta=0.06)
        self.assertTrue(s["runs"])
        one = self.c.get("/api/v1/cars/c2/charging-stats")
        self.assertEqual(one["cars"], ["c2"])
        pl = self.c.get("/api/v1/charging-stats/places?cars=c1&limit=5")
        self.assertEqual(pl["items"][0]["label"], "Home")
        for x in pl["items"]:
            self.assertTrue({"place", "label", "lat", "lon", "sessions", "energy_added_kwh", "cost_by_currency",
                             "price_per_kwh"} <= set(x))
            self.assertEqual((x["charges_not_logged"], x["cost_not_logged_by_currency"]), (0, []))
        dc = self.c.get("/api/v1/cars/c1/charging-stats/dc-curve")
        self.assertTrue(dc["sessions"])
        socs = [p["soc_pct"] for p in dc["median"]]
        self.assertEqual(socs, sorted(socs))
        self.assertTrue(all(p["power_kw"] > 0.05 for x in [dc["median"]] + [s["points"] for s in dc["sessions"]] for p in x))
        # no edges: all of the car's history, oldest first, with how many and since when
        self.assertEqual(dc["total"], len(dc["sessions"]))
        self.assertEqual(dc["since_ms"], dc["sessions"][0]["start_ms"])
        starts = [s["start_ms"] for s in dc["sessions"]]
        self.assertEqual(starts, sorted(starts))
        week = self.c.get(f"/api/v1/cars/c1/charging-stats/dc-curve?from_ms={NOW - 7 * 86_400_000}&to_ms={NOW}")
        self.assertLess(week["total"], dc["total"])
        self.assertTrue(all(s["start_ms"] >= NOW - 7 * 86_400_000 for s in week["sessions"]))
        # all time with the page's period as a mark: the same sessions and median, and how many start in the mark
        self.assertIsNone(dc["in_period_total"])
        mark = self.c.get(f"/api/v1/cars/c1/charging-stats/dc-curve?mark_from_ms={NOW - 7 * 86_400_000}&mark_to_ms={NOW}")
        self.assertEqual(mark["in_period_total"], week["total"])
        self.assertEqual((mark["median"], mark["total"]), (dc["median"], dc["total"]))
        self.c.get("/api/v1/cars/c1/charging-stats/dc-curve?mark_from_ms=9&mark_to_ms=9", expect=400)

    def test_in_progress(self):
        live = self.c.get("/api/v1/charges?flags=in_progress")["items"]
        self.assertEqual([x["car"] for x in live], ["c2"])
        self.assertIsNone(live[0]["end_ms"])
        self.assertLessEqual(live[0]["start_ms"], NOW)
