"""Reports: statistics add up to the Drives and Charges lists, mileage, totals, gaps, compare,
visits and their groups, tracks, software updates, fleet versions and car events."""

from __future__ import annotations

from .helpers import DAY, NOW, ServerCase


def money(rows):
    out = {}
    for x in rows:
        for c in x:
            out[c["currency"]] = out.get(c["currency"], 0.0) + c["amount"]
    return out


class Statistics(ServerCase):
    def test_months_add_up_to_the_lists(self):
        a, b = NOW - 120 * DAY, NOW - 20 * DAY
        for car in ("c1", "c2", "c3"):
            rows = self.walk(f"/api/v1/cars/{car}/statistics?period=month&from_ms={a}&to_ms={b}", limit=100)
            charges = self.c.get(f"/api/v1/cars/{car}/charges?from_ms={a}&to_ms={b}&limit=1")["totals"]
            drives = self.c.get(f"/api/v1/cars/{car}/drives?from_ms={a}&to_ms={b}&limit=1")["summary"]
            self.assertEqual(sum(x["charges"] for x in rows), charges["count"], car)
            self.assertAlmostEqual(sum(x["energy_added_kwh"] for x in rows), charges["energy_added_kwh"], delta=0.05)
            cost = money(x["cost_by_currency"] for x in rows)
            for c in charges["cost_by_currency"]:
                self.assertAlmostEqual(cost[c["currency"]], c["amount"], delta=0.05, msg=(car, c))
            self.assertEqual(sum(x["drives"] for x in rows), drives["count"], car)
            self.assertAlmostEqual(sum(x["distance_logged_km"] for x in rows), drives["distance_km"], delta=0.05)
            for x in rows:
                self.assertEqual(x["car"], car)
                self.assertGreaterEqual(x["period_start_ms"], a)
                self.assertLessEqual(x["period_end_ms"], b)
        c2 = self.c.get(f"/api/v1/cars/c2/statistics?period=all&from_ms={a}&to_ms={b}")["items"]
        self.assertEqual(len(c2), 1)
        self.assertEqual(c2[0]["label"], "All")

    def test_consumption_is_over_the_drives_with_energy(self):
        for x in self.walk("/api/v1/cars/c1/statistics?period=month", limit=100):
            km = x["distance_with_energy_km"]
            self.assertLessEqual(km, x["distance_logged_km"] + 0.001)
            if km > 100:  # (the rounded figures say little over a few km)
                self.assertAlmostEqual(x["net_wh_per_km"], x["energy_used_kwh"] / km * 1000, delta=0.06)

    def test_estimated_and_total_costs(self):
        def per(lst):
            return {x["currency"]: x["amount"] for x in lst}
        seen = 0
        for car in ("c1", "c2", "c3"):
            for x in self.walk(f"/api/v1/cars/{car}/statistics?period=month", limit=100):
                self.assertLessEqual(x["charges_priced"] + x["charges_estimated"], x["charges"], (car, x["label"]))
                self.assertEqual(x["completeness"]["odometer_dropped"], 0)
                cost, est, tot = per(x["cost_by_currency"]), per(x["cost_estimated_by_currency"]), per(x["cost_total_by_currency"])
                self.assertEqual(set(tot), set(cost) | set(est))
                for k, v in tot.items():
                    self.assertAlmostEqual(v, cost.get(k, 0) + est.get(k, 0), delta=0.011, msg=(car, x["label"], k))
                self.assertEqual(bool(est), x["charges_estimated"] > 0)
                self.assertAlmostEqual(x["days"], (x["period_end_ms"] - x["period_start_ms"]) / DAY, delta=0.0001)
                days = max(1.0, x["days"])
                self.assertEqual(set(per(x["cost_total_per_day"])), set(tot))
                for k, v in per(x["cost_total_per_day"]).items():
                    self.assertAlmostEqual(v, tot[k] / days, delta=0.011)
                if x["distance_logged_km"] > 1:
                    for k, v in per(x["cost_total_per_100km"]).items():
                        self.assertAlmostEqual(v, tot[k] / x["distance_logged_km"] * 100, delta=0.011)
                else:
                    self.assertEqual(x["cost_total_per_100km"], [])
                seen += x["charges_estimated"] if car == "c1" else 0
        self.assertGreater(seen, 0)  # Comet's unpriced hotel charges are estimated at its default price
        # Maple has no default price: its unpriced Toronto hotel charges stay unpriced and not estimated
        c2 = self.c.get("/api/v1/cars/c2/statistics?period=all")["items"][0]
        self.assertEqual(c2["charges_estimated"], 0)
        self.assertLess(c2["charges_priced"], c2["charges"])

    def test_estimates_follow_the_default_price(self):
        path = "/api/v1/cars/c1/settings"
        q = "/api/v1/cars/c1/statistics?period=all"
        before = self.c.get(q)["items"][0]
        self.assertEqual([x["currency"] for x in before["cost_estimated_by_currency"]], ["USD"])
        s = self.c.get(path)
        s = self.c.json("PATCH", path, {"version": s["version"], "default_price_per_kwh": {"value": 0.28, "currency": "USD"}})
        doubled = self.c.get(q)["items"][0]
        self.assertAlmostEqual(doubled["cost_estimated_by_currency"][0]["amount"],
                               2 * before["cost_estimated_by_currency"][0]["amount"], delta=0.05)
        self.assertEqual(doubled["cost_by_currency"], before["cost_by_currency"])  # the real cost is unchanged
        s = self.c.json("PATCH", path, {"version": s["version"], "default_price_per_kwh": None})
        none = self.c.get(q)["items"][0]
        self.assertEqual((none["charges_estimated"], none["cost_estimated_by_currency"]), (0, []))
        self.assertEqual(none["cost_total_by_currency"], none["cost_by_currency"])
        self.c.json("PATCH", path, {"version": s["version"], "default_price_per_kwh": {"value": 0.14, "currency": "USD"}})

    def test_periods_in_the_car_time_zone(self):
        day = self.c.get("/api/v1/cars/c2/statistics?period=day&limit=3")["items"]
        import datetime as dt
        import zoneinfo
        tz = zoneinfo.ZoneInfo("America/Chicago")
        start = dt.datetime.fromtimestamp(day[1]["period_start_ms"] / 1000, tz)
        self.assertEqual((start.hour, start.minute), (0, 0))
        self.assertEqual(day[1]["label"], start.date().isoformat())
        weeks = self.c.get("/api/v1/cars/c1/statistics?period=week&limit=3")["items"]
        self.assertRegex(weeks[0]["label"], r"^\d{4}-W\d{2}$")
        wk = dt.datetime.fromtimestamp(weeks[1]["period_start_ms"] / 1000, zoneinfo.ZoneInfo("America/Los_Angeles"))
        self.assertEqual(wk.weekday(), 0)
        years = self.c.get("/api/v1/statistics?period=year&cars=c1,c2")
        self.assertEqual({x["car"] for x in years["items"]}, {"c1", "c2"})
        self.c.error("GET", "/api/v1/statistics?cars=c1,c99", 404, "no_such_car")
        self.c.error("GET", "/api/v1/statistics?period=decade", 400, "bad_input")
        compl = self.c.get("/api/v1/cars/c3/statistics?period=month&limit=1")["items"][0]["completeness"]
        self.assertLess(compl["recorded_pct"], 100)  # the car went quiet

    def test_completeness_of_past_months(self):
        rows = list(self.walk("/api/v1/cars/c1/statistics?period=month", limit=100))
        self.assertGreater(len(rows), 3)
        for x in rows:
            c = x["completeness"]
            self.assertEqual(c["recorded_pct"] == 100, c["unknown_ms"] == 0, x["label"])  # never 100 with unknown time
        for x in rows[1:]:  # newest first: only the newest month can have a drive or charge that goes on
            self.assertFalse(x["completeness"]["open_drive"] or x["completeness"]["open_charge"], x["label"])

    def test_mileage_totals_gaps(self):
        m = self.c.get("/api/v1/cars/c1/mileage?group=month&limit=100")
        for x in m["items"]:
            self.assertAlmostEqual(x["distance_km"], x["odometer_end_km"] - x["odometer_start_km"], delta=0.2)
        # what the odometer moved between drives, a gap in the month of the drive after it: one figure on every page
        logged, gaps = (sum(x[k] for x in m["items"]) for k in ("logged_km", "not_logged_km"))
        self.assertAlmostEqual(logged + gaps, sum(x["distance_km"] for x in m["items"]), delta=1)
        book = self.c.get("/api/v1/cars/c1/logbook?limit=1")["continuity"]
        self.assertAlmostEqual(gaps, book["missing_km"], delta=0.05)
        self.assertAlmostEqual(self.c.get("/api/v1/cars/c1/totals")["not_logged_km"], book["missing_km"], delta=0.05)
        for x in self.walk("/api/v1/cars/c1/statistics?period=month", limit=100):
            self.assertLessEqual(x["drives_with_energy"], x["drives"])
            self.assertLessEqual(x["charges_with_grid"], x["charges"])
        self.assertGreater(m["projection"]["km_per_year"], 5000)
        t = self.c.get("/api/v1/cars/c1/totals")
        all_drives = self.c.get("/api/v1/cars/c1/drives?limit=1")["summary"]
        self.assertEqual(t["drives"], all_drives["count"])
        self.assertEqual(t["ac"]["charges"] + t["dc"]["charges"], t["charges"])
        self.assertGreater(t["not_logged_km"], 0)  # gaps the car drove through
        tm = self.c.get("/api/v1/cars/c3/totals?source=teslamate")
        can = self.c.get("/api/v1/cars/c3/totals?source=can")
        self.assertGreater(tm["drives"], 0)
        self.assertGreater(can["drives"], 0)
        g = self.walk("/api/v1/cars/c1/gaps", limit=100)
        self.assertTrue({"no_log", "not_recorded", "unknown"} <= {x["cause"] for x in g})
        self.assertTrue(all(x["duration_ms"] >= 600_000 for x in g))  # ten minutes or more, as the real server
        self.assertIn("dropped_frames", {x["gap_reason"] for x in g})
        moved = [x for x in g if x["odometer_jump_km"] > 1]
        self.assertTrue(moved)
        open_gap = self.c.get("/api/v1/cars/c3/gaps?limit=1")["items"][0]
        self.assertIsNone(open_gap["end_ms"])

    def test_compare(self):
        for metric in ("capacity", "full_range", "wh_per_km", "odometer"):
            d = self.c.get(f"/api/v1/compare?cars=c1,c2&metric={metric}&from_ms={NOW - 90 * DAY}")
            self.assertEqual([s["car"] for s in d["series"]], ["c1", "c2"])
            for s in d["series"]:
                self.assertEqual(len(s["t_ms"]), len(s["values"]))
                self.assertTrue(s["values"])
        odo = self.c.get("/api/v1/compare?cars=c1&metric=odometer")["series"][0]["values"]
        self.assertEqual(odo, sorted(odo))


class Travel(ServerCase):
    def test_visits(self):
        v = self.c.get("/api/v1/visits?cars=c2&limit=5")["items"]
        self.assertIsNone(v[0]["left_ms"])  # charging at work now
        self.assertTrue(v[0]["charges"])
        for a, b in zip(v[1:], v[2:]):
            self.assertGreaterEqual(a["arrived_ms"], b["arrived_ms"])
        ca = self.walk("/api/v1/visits?country=CA", limit=100)
        self.assertTrue(ca and all(x["address"]["country_code"] == "CA" for x in ca))
        q = self.c.get("/api/v1/visits?q=costco&limit=10")["items"]
        self.assertTrue(q and all(x["place"]["name"] == "Costco" for x in q))
        one = self.c.get("/api/v1/visits?place=p1&limit=10")["items"]
        self.assertTrue(all(x["place"]["id"] == "p1" for x in one))

    def test_summary_and_groups(self):
        s = self.c.get("/api/v1/visits/summary")
        self.assertEqual(s["countries"], 2)
        self.assertGreater(s["cities"], 10)
        self.assertGreater(s["unnamed_stops"], 0)
        countries = self.c.get("/api/v1/visits/countries")["items"]
        self.assertEqual(sum(x["visits"] for x in countries), s["visits"])
        cities = self.walk("/api/v1/visits/cities", limit=100)
        self.assertEqual(len(cities), s["cities"])
        toronto = next(x for x in cities if x["label"] == "Toronto")
        days = self.walk(f"/api/v1/visits/days?city={toronto['key']}", limit=100)
        self.assertEqual(len(days), toronto["days"])
        self.assertTrue(any(d["charges"] for d in days))
        reg = self.c.get("/api/v1/visits/regions?country=US")["items"]
        self.assertTrue(all(x["country_code"] == "US" for x in reg))
        pl = self.c.get("/api/v1/visits/places?sort=dwell&limit=3")["items"]
        self.assertEqual(pl[0]["place"]["name"], "Home")

    def test_days_stop_at_the_periods_end(self):
        a, b = NOW - 40 * DAY, NOW - 20 * DAY
        per = f"from_ms={a}&to_ms={b}"
        open_at_end = [x for x in self.walk(f"/api/v1/visits?{per}", limit=100) if (x["left_ms"] or NOW) > b]
        self.assertTrue(open_at_end)  # a car is parked somewhere at the period's end
        for x in self.walk(f"/api/v1/visits/days?{per}", limit=100):
            self.assertLessEqual(x["last_ms"], b, x)
        for x in self.walk(f"/api/v1/visits/cities?{per}", limit=100):
            self.assertLessEqual(x["days"], 21 * len(x["cars"]), x)

    def test_tracks(self):
        d = self.c.get(f"/api/v1/tracks?cars=c1&from_ms={NOW - 2 * DAY}&max_points=400")
        self.assertTrue(d["drives"])
        self.assertLessEqual(d["points"], 450)
        for x in d["drives"]:
            self.assertEqual(len(x["t_ms"]), len(x["lat"]))
            self.assertEqual(len(x["lon"]), len(x["accuracy_m"]))
        self.c.error("GET", "/api/v1/tracks?max_points=4", 400, "bad_input")


class Software(ServerCase):
    def test_updates_and_versions(self):
        u = self.c.get("/api/v1/cars/c2/updates")
        self.assertEqual(u["summary"]["count"], 2)
        newest = u["items"][0]
        # named from the owner's local TeslaMate (the first new version it reported after the update)
        self.assertEqual((newest["version"], newest["version_source"], newest["named_by"]),
                         ("2026.44.1", "teslamate_local", "auto"))
        self.assertEqual(newest["detected_by"], "fingerprint")
        self.assertEqual((u["summary"]["current_version"], u["summary"]["current_version_source"]),
                         ("2026.44.1", "teslamate_local"))
        self.assertIsNone(u["summary"]["build_changed_since"])
        self.c.error("PATCH", f"/api/v1/cars/c2/updates/{newest['id']}", 422, "invalid", body={"version": "soon"})
        d = self.c.json("PATCH", f"/api/v1/cars/c2/updates/{newest['id']}", {"version": "2026.38.4"})
        self.assertEqual((d["version"], d["version_source"], d["named_by"]), ("2026.38.4", "owner", "owner"))
        u = self.c.get("/api/v1/cars/c2/updates")
        self.assertEqual((u["summary"]["current_version"], u["summary"]["current_version_source"]),
                         ("2026.38.4", "owner"))
        self.assertEqual((u["summary"]["last_update"]["version"], u["summary"]["last_update"]["version_source"]),
                         ("2026.38.4", "owner"))
        now = self.c.get("/api/v1/cars/c2/now")
        self.assertEqual(now["software"]["version"], "2026.38.4")
        fv = self.c.get("/api/v1/fleet/versions")["items"]
        self.assertEqual(next(x for x in fv if x["car"] == "c2")["version"], "2026.38.4")
        self.assertTrue(all(x["time_zone"] for x in fv))
        self.assertEqual(self.c.get("/api/v1/fleet/versions?search=2025.45")["items"][0]["car"], "c3")
        tm = self.c.get("/api/v1/cars/c3/updates")["items"]
        self.assertTrue(any(x["version_source"] == "teslamate" for x in tm))
        # a cleared name stays cleared: the input does not name it again
        d = self.c.json("PATCH", f"/api/v1/cars/c2/updates/{newest['id']}", {"version": None})
        self.assertEqual((d["version"], d["version_source"], d["named_by"]), (None, None, None))
        u = self.c.get("/api/v1/cars/c2/updates")
        # local TeslaMate is not read for Maple yet: the last named version, and the build changed since
        self.assertEqual((u["summary"]["current_version"], u["summary"]["current_version_source"]),
                         ("2025.44.25", "owner"))
        self.assertIsNotNone(u["summary"]["build_changed_since"])

    def test_firmware_and_fingerprint_updates(self):
        fw = self.c.get("/api/v1/cars/c2/firmware")
        self.assertEqual([m["id"] for m in fw["modules"]], ["vcfront", "bms", "dir", "dif"])
        self.assertEqual(fw["modules"][1]["can_id"], 0x300)
        self.assertEqual(fw["modules"][3]["fields"], [], "c2 is rear drive only")
        self.assertEqual(fw["updates"], 2)
        bms = next(f for f in fw["modules"][1]["fields"] if f["field"] == "BMS_appCrc")
        self.assertRegex(bms["hex"], r"^[0-9a-f]{8}$")
        self.assertEqual(len(bms["history"]), 3, "two updates changed it")
        self.assertEqual(bms["history"][-1]["hex"], bms["hex"])
        h = next(f for f in fw["modules"][2]["fields"] if f["field"] == "DIR_subcomponentGitHash")
        self.assertRegex(h["hex"], r"^[0-9a-f]{14}$")
        self.assertIsNotNone(fw["updated_ms"])
        ups = sorted(self.c.get("/api/v1/cars/c2/updates")["items"], key=lambda u: u["start_ms"])
        named, unnamed = ups
        for u in ups:
            self.assertEqual(u["detected_by"], "fingerprint")
            self.assertEqual(u["between_ms"], [u["start_ms"], u["end_ms"]])
            self.assertIn("bms", u["changed_modules"])
            self.assertEqual(sorted({c["module"] for c in u["changes"]}), sorted(u["changed_modules"]))
            # the change's new value is the one seen from the end of the update on
            c = next(c for c in u["changes"] if c["field"] == "BMS_appCrc")
            run = next(x for x in bms["history"] if x["first_seen_ms"] == u["end_ms"])
            self.assertEqual(run["hex"], c["new"])
            self.assertNotEqual(c["old"], c["new"])
        # local TeslaMate also reported 2025.44.25 after the first one, but the typed name wins
        self.assertEqual((named["version"], named["version_source"], named["named_by"]), ("2025.44.25", "owner", "owner"))
        self.assertEqual((unnamed["version"], unnamed["version_source"], unnamed["named_by"]),
                         ("2026.44.1", "teslamate_local", "auto"))
        hist = self.walk("/api/v1/cars/c2/firmware/history", limit=500)
        marked = [x for x in hist if x["update"] and x["update"]["id"] == unnamed["id"]]
        self.assertTrue(marked)
        self.assertTrue(all(x["update"]["version_source"] == "teslamate_local" for x in marked))
        tl = self.c.get(f"/api/v1/cars/c2/timeline?kinds=update&from_ms={named['start_ms']}&limit=10")["items"]
        self.assertTrue(tl and all(r["detected_by"] == "fingerprint" and r["changed_modules"] for r in tl))
        self.assertEqual(self.c.get("/api/v1/cars/c1/firmware")["modules"][3]["fields"][0]["field"],
                         "DIF_applicationCrc")

    def test_comet_shows_each_kind_of_name(self):
        # Comet's three fingerprint updates: typed by the owner, named from TeslaFi's own history of the install
        # (it changed every module: on the car its fingerprints flapped for minutes after the install, which the
        # server keeps as ONE update with the final set), and named from TeslaFi's live version
        ups = sorted(self.c.get("/api/v1/cars/c1/updates?from_ms=0")["items"], key=lambda u: u["start_ms"])
        self.assertEqual([u["detected_by"] for u in ups], ["fingerprint"] * 3)
        typed, flapped, named = ups
        self.assertEqual((typed["version"], typed["version_source"], typed["named_by"]), ("2026.2.6", "owner", "owner"))
        self.assertEqual((flapped["version"], flapped["version_source"], flapped["named_by"]),
                         ("2026.14.3", "teslafi", "auto"))
        self.assertNotIn("version_others", flapped)
        self.assertEqual(sorted(flapped["changed_modules"]), ["bms", "dif", "dir", "vcfront"])
        self.assertGreater(len(flapped["changes"]), len(flapped["changed_modules"]))
        self.assertEqual(sorted({c["module"] for c in flapped["changes"]}), sorted(flapped["changed_modules"]))
        self.assertEqual((named["version"], named["version_source"], named["named_by"]), ("2026.32.5", "teslafi_api", "auto"))
        # the final set is what the car runs from then on: each new value is the one first seen at its end
        fw = {f["field"]: f for m in self.c.get("/api/v1/cars/c1/firmware")["modules"] for f in m["fields"]}
        for c in flapped["changes"]:
            run = next(x for x in fw[c["field"]]["history"] if x["first_seen_ms"] == flapped["end_ms"])
            self.assertEqual(run["hex"], c["new"])

    def test_no_repeated_fingerprint_updates(self):
        # one install is one update: never several fingerprint updates of one car minutes apart, nor two in a
        # row with the same version (what a flapping fingerprint made before the server kept the final set)
        for car in ("c1", "c2", "c3"):
            ups = sorted((u for u in self.c.get(f"/api/v1/cars/{car}/updates?from_ms=0&limit=100")["items"]
                          if u["detected_by"] == "fingerprint"), key=lambda u: u["start_ms"])
            for a, b in zip(ups, ups[1:]):
                self.assertGreater(b["start_ms"] - a["end_ms"], DAY, (car, a["id"], b["id"]))
                if a["version"] is not None:
                    self.assertNotEqual(a["version"], b["version"], (car, a["id"], b["id"]))
            for u in ups:
                fields = [c["field"] for c in u["changes"]]
                self.assertEqual(len(fields), len(set(fields)), (car, u["id"]))  # each field changed once
                self.assertTrue(all(c["old"] != c["new"] for c in u["changes"]), (car, u["id"]))

    def test_fingerprint_update_never_in_progress(self):
        # like the real server: between_ms and end_ms are set even while "now" is inside the update's window
        from types import SimpleNamespace
        from mockapi.resources.software import update_rows
        app = self.server.app
        h = app.ds.history("c2")
        u = next(u for u in h.updates if u.source == "can" and u.detected_by == "fingerprint")
        self.assertLess(u.start + 1, u.end)
        rows = update_rows(SimpleNamespace(app=app, now=u.start + 1), h)
        row = next(x for x in rows if x["id"] == u.id)
        self.assertEqual(row["between_ms"], [u.start, u.end])
        self.assertEqual((row["end_ms"], row["duration_ms"]), (u.end, u.end - u.start))
        self.c.error("GET", "/api/v1/cars/c999/firmware", 404, "no_such_car")

    def test_events(self):
        d = self.c.get("/api/v1/cars/c1/events?limit=20")
        types = {x["type"] for x in d["items"]}
        self.assertIn("drive_started", types)
        ended = next(x for x in d["items"] if x["type"] == "drive_ended")["payload"]
        for k in ("event_type", "car", "drive", "start", "end", "distance", "energy_used_kwh", "units"):
            self.assertIn(k, ended)
        self.assertNotIn("start_latitude", ended)  # positions only when the owner turns location publishing on
        # the payload is MQTT's: the car is its number there; the drive or charge is its id as text, as the API has it
        # (an imported row's id is over 2^53: a JSON number would lose digits)
        row = next(x for x in d["items"] if x["type"] == "drive_ended")
        self.assertEqual((ended["car"], ended["drive"]), (1, row["id"].split(":")[1]))
        ch = self.c.get("/api/v1/cars/c2/events?types=charge_ended&limit=1")["items"][0]
        self.assertEqual((ch["payload"]["car"], ch["payload"]["charge"]), (2, ch["id"].split(":")[1]))
        self.assertTrue(all(x["topic"] == "sentrymate/cars/c1/event" for x in d["items"]))
        sw = self.c.get("/api/v1/cars/c1/events?types=software_changed")["items"]
        self.assertEqual(len(sw), 3)  # one per software update of c1
        ch = self.c.get("/api/v1/cars/c2/events?types=charge_started&limit=1")["items"][0]
        self.assertEqual(ch["payload"]["place"], "Work garage")
        self.c.error("GET", "/api/v1/cars/c1/events?types=wake_up", 400, "bad_input")


class SoftwareFromInputs(ServerCase):
    """The current version and a fingerprint update's name from a live input (TeslaFi, local TeslaMate), typed
    names winning, the car settings' typed version last, and `summary.last_update` whatever the period."""

    def test_current_version_from_teslafi(self):
        u = self.c.get("/api/v1/cars/c3/updates")
        s = u["summary"]
        self.assertEqual((s["current_version"], s["current_version_source"]), ("2025.45.8", "teslafi_api"))
        newest = u["items"][0]
        # TeslaFi first said 2025.45.8 eight days after the update: too late to name it, the build match stays
        self.assertEqual((newest["version"], newest["version_source"], newest["named_by"]),
                         ("2025.45.8", "build_match", "auto"))
        self.assertEqual(s["current_version_since_ms"], newest["end_ms"])
        sw = self.c.get("/api/v1/cars/c3/now")["software"]
        self.assertEqual((sw["version"], sw["version_source"]), ("2025.45.8", "teslafi_api"))
        fv = {x["car"]: x for x in self.c.get("/api/v1/fleet/versions")["items"]}
        self.assertEqual((fv["c3"]["version"], fv["c3"]["version_source"]), ("2025.45.8", "teslafi_api"))
        self.assertEqual(self.c.get("/api/v1/cars/c3/now")["off_can"]["version"]["sources"][0]["kind"], "teslafi_api")
        # Comet's newest update was named by TeslaFi when it was read for Comet (its API input is the Tesla API now)
        c1 = self.c.get("/api/v1/cars/c1/updates")["summary"]
        self.assertEqual((c1["current_version"], c1["current_version_source"]), ("2026.32.5", "teslafi_api"))

    def test_last_update_with_a_narrow_period(self):
        every = self.c.get("/api/v1/cars/c3/updates?from_ms=0")
        u = self.c.get(f"/api/v1/cars/c3/updates?from_ms={NOW - DAY}&to_ms={NOW}")
        self.assertEqual((u["items"], u["summary"]["count"]), ([], 0))
        top = every["items"][0]
        self.assertEqual(u["summary"]["last_update"], {k: top[k] for k in
                                                       ("id", "start_ms", "end_ms", "changed_ms", "version",
                                                        "version_source")})
        self.assertEqual(u["summary"]["last_update"]["version"], "2025.45.8")
        self.assertEqual(u["summary"]["current_version"], "2025.45.8")  # whatever the period

    def test_maple_from_local_teslamate(self):
        newest = self.c.get("/api/v1/cars/c2/updates")["items"][0]
        self.assertEqual((newest["version_source"], newest["named_by"]), ("teslamate_local", "auto"))
        self.assertNotIn("teslamate_local", [i["kind"] for i in self.c.get("/api/v1/cars/c2/now")["inputs"]])
        # matched in Settings: Integrations: local TeslaMate is read for Maple from now on
        base = "/api/v1/integrations/teslamate"
        cars = self.c.get(base + "/cars")
        self.c.json("PUT", base + "/cars", {"version": cars["version"], "items": [
            {"teslamate_car": "1", "match": "c2"}]})
        n = self.c.get("/api/v1/cars/c2/now")
        self.assertIn("teslamate_local", [i["kind"] for i in n["inputs"]])
        self.assertEqual((n["software"]["version"], n["software"]["version_source"]), ("2026.44.1", "teslamate_local"))
        self.assertEqual(n["off_can"]["version"]["value"], "2026.44.1")
        # typed on the newest update wins over the live input
        self.c.json("PATCH", f"/api/v1/cars/c2/updates/{newest['id']}", {"version": "2026.44.2"})
        s = self.c.get("/api/v1/cars/c2/updates")["summary"]
        self.assertEqual((s["current_version"], s["current_version_source"]), ("2026.44.2", "owner"))
        # cleared: the update stays without a name, the live input's version is the current one
        self.c.json("PATCH", f"/api/v1/cars/c2/updates/{newest['id']}", {"version": None})
        u = self.c.get("/api/v1/cars/c2/updates")
        self.assertIsNone(u["items"][0]["version"])
        self.assertEqual((u["summary"]["current_version"], u["summary"]["current_version_source"]),
                         ("2026.44.1", "teslamate_local"))
        self.assertEqual(u["summary"]["last_update"]["version"], None)
        # not read any more, nothing names the newest update: the car settings' typed version
        cars = self.c.get(base + "/cars")
        self.c.json("PUT", base + "/cars", {"version": cars["version"], "items": [
            {"teslamate_car": "1", "match": None}]})
        # the last named version (the owner's, on the first update), the build changed since
        s = self.c.get("/api/v1/cars/c2/updates")["summary"]
        self.assertEqual((s["current_version"], s["current_version_source"]), ("2025.44.25", "owner"))
        self.assertIsNotNone(s["build_changed_since"])
        # the car settings' typed version, newer than the last named one: the version of the install no source named
        st = self.c.get("/api/v1/cars/c2/settings")
        self.c.json("PATCH", "/api/v1/cars/c2/settings", {"version": st["version"], "software_version_typed": "2026.44.1"})
        s = self.c.get("/api/v1/cars/c2/updates")["summary"]
        self.assertEqual((s["current_version"], s["current_version_source"]), ("2026.44.1", "owner"))
        n = self.c.get("/api/v1/cars/c2/now")["software"]
        self.assertEqual((n["version"], n["version_source"]), ("2026.44.1", "owner"))
        # one older than the last named one is out of date: not used
        st = self.c.get("/api/v1/cars/c2/settings")
        self.c.json("PATCH", "/api/v1/cars/c2/settings", {"version": st["version"], "software_version_typed": "2025.40.1"})
        s = self.c.get("/api/v1/cars/c2/updates")["summary"]
        self.assertEqual((s["current_version"], s["current_version_source"]), ("2025.44.25", "owner"))

    def test_a_typed_name_overrides_and_the_source_that_disagrees_is_listed(self):
        ups = sorted(self.c.get("/api/v1/cars/c1/updates?from_ms=0")["items"], key=lambda u: u["start_ms"])
        flapped = ups[1]
        d = self.c.json("PATCH", f"/api/v1/cars/c1/updates/{flapped['id']}", {"version": "2026.14.4"})
        self.assertEqual((d["version"], d["version_source"], d["named_by"]), ("2026.14.4", "owner", "owner"))
        self.assertEqual(d["version_others"], [{"version": "2026.14.3", "source": "teslafi"}])
        # a hotfix (the same version with one more part) is another version: the source is still listed beside it
        d = self.c.json("PATCH", f"/api/v1/cars/c1/updates/{flapped['id']}", {"version": "2026.14.3.1"})
        self.assertEqual(d["version_others"], [{"version": "2026.14.3", "source": "teslafi"}])
        # a name that agrees lists nothing beside it
        d = self.c.json("PATCH", f"/api/v1/cars/c1/updates/{flapped['id']}", {"version": "2026.14.3"})
        self.assertNotIn("version_others", d)


class WatchReports(ServerCase):
    server_args = {"role": "watch"}

    def test_watch_sees_its_car_only(self):
        self.assertEqual(self.c.get("/api/v1/statistics?period=year")["cars"], ["c1"])
        self.c.error("GET", "/api/v1/statistics?cars=c2", 404, "no_such_car")
        self.assertEqual({x["car"] for x in self.c.get("/api/v1/visits?limit=100")["items"]}, {"c1"})
        self.assertEqual([x["car"] for x in self.c.get("/api/v1/fleet/versions")["items"]], ["c1"])
        up = self.c.get("/api/v1/cars/c1/updates")["items"][0]
        self.c.error("PATCH", f"/api/v1/cars/c1/updates/{up['id']}", 403, "not_allowed", body={"version": "2026.1.1"})
        self.c.error("GET", "/api/v1/cars/c2/battery", 404, "no_such_car")
