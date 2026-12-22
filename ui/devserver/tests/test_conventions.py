"""Conventions every endpoint shares: paging, errors, access, CSRF, CSV, headers, static files."""

from __future__ import annotations

import csv
import datetime
import io
import json
import os
import time
import unittest

from .helpers import NOW, PACK, ServerCase
from mockapi.conventions import readable  # noqa: E402  (helpers puts the devserver on the path)

# a page loaded signed in, and every other answer
CSP_START = ("default-src 'self'; img-src 'self' data: blob: https://tile.openstreetmap.org "
             "https://server.arcgisonline.com")
CSP_PLAIN = "default-src 'self'; img-src 'self' data: blob:; "


class Paging(ServerCase):
    def test_walk_drives_has_no_duplicates_or_holes(self):
        a = NOW - 30 * 86_400_000
        path = f"/api/v1/cars/c1/drives?from_ms={a}"
        whole = self.c.get(path + "&limit=500")
        self.assertIsNone(whole["next"])
        walked = self.walk(path, limit=7)
        self.assertEqual([d["id"] for d in walked], [d["id"] for d in whole["items"]])
        self.assertEqual(len(walked), whole["summary"]["count"])
        starts = [d["start_ms"] for d in walked]
        self.assertEqual(starts, sorted(starts, reverse=True))

    def test_list_shape_and_limits(self):
        d = self.c.get("/api/v1/cars/c1/timeline?limit=3")
        self.assertEqual(set(d) >= {"items", "next", "car", "time_zone"}, True)
        self.assertEqual(len(d["items"]), 3)
        self.assertIsInstance(d["next"], str)
        self.assertEqual(len(self.c.get("/api/v1/cars/c1/timeline")["items"]), 50)  # default limit
        e, _ = self.c.error("GET", "/api/v1/cars/c1/timeline?limit=501", 400, "bad_input")
        self.assertIn("limit", e["fields"])
        e, _ = self.c.error("GET", "/api/v1/cars/c1/timeline?limit=x", 400, "bad_input")
        self.assertIn("limit", e["fields"])

    def test_numbers_in_the_query_are_read_as_strictly_as_the_real_server_does(self):
        base = "/api/v1/cars/c1/timeline?"
        for q in ("limit=1_0", "limit=%20%205", "limit=%2B5", "limit=007", "limit=%D9%A5", "limit=-1", "limit=1.5",
                  "from_ms=007", "from_ms=1_000", "from_ms=%2B5", "to_ms=%EF%BC%95", "limit=99999999999999999999999"):
            e, _ = self.c.error("GET", base + q, 400, "bad_input")
            self.assertIn(q.split("=")[0], e["fields"], q)
        e, _ = self.c.error("GET", base + "limit=1_0", 400, "bad_input")
        self.assertEqual(e["fields"]["limit"], "Must be a whole number.")
        self.assertEqual(len(self.c.get(base + "limit=5&from_ms=0")["items"]), 5)
        self.assertEqual(len(self.c.get(base + "limit=")["items"]), 50)  # an empty value is absent

    def test_the_query_itself_is_checked_as_the_real_server_does(self):
        base = "/api/v1/cars/c1/timeline?"
        e, _ = self.c.error("GET", base + "limit=%FF", 400, "bad_input")
        self.assertEqual(e["fields"], {"query": "The query is not valid UTF-8."})
        e, _ = self.c.error("GET", base + "%E0%A4%A=1", 400, "bad_input")
        self.assertEqual(e["fields"], {"query": "The query is not valid UTF-8."})
        e, _ = self.c.error("GET", base + "&".join(f"p{i}=1" for i in range(201)), 400, "bad_input")
        self.assertEqual(e["fields"], {"query": "Too many parameters."})
        self.c.get(base + "&".join(f"p{i}=1" for i in range(200)) + "&")  # 200 are allowed

    def test_cursor_is_tied_to_its_filters(self):
        d = self.c.get("/api/v1/cars/c1/drives?limit=2&sort=distance")
        e, _ = self.c.error("GET", f"/api/v1/cars/c1/drives?limit=2&sort=duration&after={d['next']}", 400,
                            "bad_input")
        self.assertIn("after", e["fields"])
        self.c.error("GET", "/api/v1/cars/c1/drives?after=not-a-cursor", 400, "bad_input")

    def test_period_filter(self):
        a, b = NOW - 3 * 86_400_000, NOW - 86_400_000
        d = self.c.get(f"/api/v1/cars/c1/timeline?from_ms={a}&to_ms={b}&limit=500")
        self.assertTrue(d["items"])
        self.assertTrue(all(a <= x["start_ms"] < b for x in d["items"]))
        e, _ = self.c.error("GET", f"/api/v1/cars/c1/timeline?from_ms={b}&to_ms={a}", 400, "bad_input")
        self.assertIn("to_ms", e["fields"])

    def test_ids_are_strings_and_pass_2_53(self):
        d = self.c.get("/api/v1/cars/c1/drives?limit=5")
        for x in d["items"]:
            self.assertIsInstance(x["id"], str)
            self.assertGreater(int(x["id"]), 2 ** 53)
            self.assertIsInstance(x["car"], str)
        ch = self.c.get("/api/v1/charges?limit=5")["items"]
        self.assertTrue(all(isinstance(x["id"], str) and int(x["id"]) > 2 ** 53 for x in ch))


class Errors(ServerCase):
    def test_error_shape(self):
        e, _ = self.c.error("GET", "/api/v1/cars/c1/drives?sort=nope", 400, "bad_input")
        self.assertEqual(set(e), {"code", "message", "fields"})
        self.assertIn("sort", e["fields"])

    def test_unknown_car_and_route(self):
        self.c.error("GET", "/api/v1/cars/c99/now", 404, "no_such_car")
        self.c.error("GET", "/api/v1/cars/zz/drives", 404, "no_such_car")
        self.c.error("GET", "/api/v1/nothing-here", 404, "not_found")
        self.c.error("GET", "/api/v1/cars/c1/drives/123", 404, "no_such_drive")
        self.c.error("GET", "/api/v1/cars/c1/charges/123", 404, "no_such_charge")

    def test_method_not_allowed(self):
        e, hd = self.c.error("POST", "/api/v1/cars/c1/now", 405, "method_not_allowed")
        self.assertIn("GET", hd["allow"])

    def test_csrf_header_is_required_for_changes(self):
        self.c.error("PATCH", "/api/v1/me/preferences", 403, "csrf", body={"theme": "dark"}, csrf=False)
        st, hd, raw = self.c.request("PATCH", "/api/v1/me/preferences", {"theme": "dark"},
                                     headers={"X-Sentry-Mate": "yes"}, csrf=False)
        self.assertEqual(st, 403)
        self.c.json("PATCH", "/api/v1/me/preferences", {"theme": "light"})

    def test_stale_version_is_409(self):
        car = self.c.get("/api/v1/cars/c2")
        e, _ = self.c.error("PATCH", "/api/v1/cars/c2", 409, "stale_version",
                            body={"version": car["version"] + 5, "name": "Other"})
        self.assertEqual(e["version"], car["version"])

    def test_422_with_fields(self):
        e, _ = self.c.error("PATCH", "/api/v1/me/preferences", 422, "invalid", body={"range": "far"})
        self.assertIn("range", e["fields"])

    def test_bad_json_is_400(self):
        e, _ = self.c.error("PATCH", "/api/v1/me/preferences", 400, "bad_input", body=b"{not json")
        self.assertIn("body", e["fields"])

    def test_every_section_is_built(self):
        self.c.get("/api/v1/cars/c1/battery")
        self.c.get("/api/v1/places")
        self.c.error("GET", "/api/v1/cars/c99/battery", 404, "no_such_car")


class Throttle(ServerCase):
    server_args = {"signed_out": True}

    def test_429_after_wrong_passwords(self):
        c = self.server.client()
        for _ in range(5):
            c.error("POST", "/api/v1/session", 401, "wrong_credentials", body={"name": "watch", "password": "nope"})
        e, hd = c.error("POST", "/api/v1/session", 429, "throttled", body={"name": "watch", "password": "nope"})
        # the first wait is 30 s, as on the real server
        self.assertTrue(28 <= int(hd["retry-after"]) <= 30, hd["retry-after"])
        # the address is counted too, whatever the name: the right password of another account waits as well
        c.error("POST", "/api/v1/session", 429, "throttled", body={"name": "nobody", "password": "x" * 12})
        c.error("POST", "/api/v1/session", 429, "throttled", body={"name": "admin", "password": "sentry-mate-dev"})
        self.server.app.store.throttle.clear()

    def test_an_unknown_name_is_a_wrong_password_and_a_right_one_clears_the_count(self):
        c = self.server.client()
        self.server.app.store.throttle.clear()
        for _ in range(4):
            c.error("POST", "/api/v1/session", 401, "wrong_credentials", body={"name": "nobody", "password": "x" * 12})
        st, _, _ = c.request("POST", "/api/v1/session", {"name": "admin", "password": "sentry-mate-dev"})
        self.assertEqual(st, 200)
        c2 = self.server.client()
        for _ in range(4):
            c2.error("POST", "/api/v1/session", 401, "wrong_credentials", body={"name": "watch", "password": "nope"})
        self.server.app.store.throttle.clear()

    def test_the_wait_doubles_with_each_further_wrong_try(self):
        from mockapi.resources import auth
        store = self.server.app.store
        store.throttle.clear()
        keys = ("sign-in-name:someone", "sign-in-address:192.0.2.7")
        waits = []
        for _ in range(12):
            auth._strike(store, keys)
            waits.append(max(0, round(store.throttle[keys[0]]["until"] - time.monotonic())))
        self.assertEqual(waits, [0, 0, 0, 0, 30, 60, 120, 240, 480, 900, 900, 900])
        store.throttle.clear()

    def test_signed_out_is_401(self):
        c = self.server.client()
        c.error("GET", "/api/v1/me", 401, "not_signed_in")
        c.error("GET", "/api/v1/cars", 401, "not_signed_in")
        self.assertEqual(c.get("/api/v1/setup")["needs_setup"], False)


class WatchRole(ServerCase):
    server_args = {"role": "watch"}

    def test_hidden_car_looks_unknown(self):
        hidden, _ = self.c.error("GET", "/api/v1/cars/c2/now", 404, "no_such_car")
        unknown, _ = self.c.error("GET", "/api/v1/cars/c77/now", 404, "no_such_car")
        self.assertEqual(hidden, unknown)
        self.c.error("GET", "/api/v1/cars/c2/drives", 404, "no_such_car")
        self.c.error("GET", "/api/v1/charges?cars=c1,c2", 404, "no_such_car")

    def test_sees_only_its_cars(self):
        cars = self.c.get("/api/v1/cars")
        self.assertEqual([x["id"] for x in cars["items"]], ["c1"])
        self.assertEqual(self.c.get("/api/v1/fleet/summary")["cars"], 1)
        ch = self.c.get("/api/v1/charges?limit=500")
        self.assertTrue(all(x["car"] == "c1" for x in ch["items"]))

    def test_admin_only_is_403(self):
        car = self.c.get("/api/v1/cars/c1")
        self.c.error("PATCH", "/api/v1/cars/c1", 403, "not_allowed", body={"version": car["version"], "name": "x"})
        self.c.error("GET", "/api/v1/accounts", 403, "not_allowed")
        self.c.error("GET", "/api/v1/audit", 403, "not_allowed")
        # own preferences are allowed
        p = self.c.get("/api/v1/me/preferences")
        self.assertEqual(p["units"]["distance"], "mi")
        self.c.json("PATCH", "/api/v1/me/preferences", {"interface_size": 125})


class Csv(ServerCase):
    def test_format_csv_and_accept_header(self):
        st, hd, raw = self.c.request("GET", "/api/v1/cars/c1/drives?format=csv&from_ms=%d" % (NOW - 7 * 86_400_000))
        self.assertEqual(st, 200)
        self.assertTrue(hd["content-type"].startswith("text/csv"))
        self.assertIn("attachment", hd["content-disposition"])
        text = raw.decode("utf-8-sig")
        lines = text.strip().splitlines()
        self.assertTrue(lines[0].startswith("id,car,time_zone,start_ms"))
        n = self.c.get("/api/v1/cars/c1/drives?from_ms=%d&limit=500" % (NOW - 7 * 86_400_000))["summary"]["count"]
        self.assertEqual(len(lines) - 1, n)  # every matching row, not one page
        st, hd, raw = self.c.request("GET", "/api/v1/cars/c1/timeline?limit=5", headers={"Accept": "text/csv"})
        self.assertTrue(hd["content-type"].startswith("text/csv"))

    def test_a_download_is_named_after_its_car_and_its_days(self):
        days = "from_ms=1735819200000&to_ms=1735992000000"  # noon on 2 January to noon on 4 January 2025
        for path, name in (("cars/c1/drives?format=csv", "drives-c1-all"),
                           (f"cars/c1/drives?format=csv&{days}", "drives-c1-20250102-20250104"),
                           (f"cars/c1/logbook?format=csv&{days}", "logbook-c1-20250102-20250104"),
                           (f"charges?format=csv&cars=c1&{days}", "charges-c1-20250102-20250104"),
                           ("cars?format=csv", "cars")):
            st, hd, raw = self.c.request("GET", f"/api/v1/{path}")
            self.assertEqual((st, hd["content-disposition"]), (200, f'attachment; filename="{name}.csv"'), path)

    def test_columns_as_csv(self):
        st, hd, raw = self.c.request("GET", "/api/v1/cars/c1/series?fields=soc_pct&format=csv")
        self.assertEqual(st, 200)
        head = raw.decode("utf-8-sig").splitlines()[0]
        self.assertTrue(head.startswith("t_ms,soc_pct"))
        self.assertTrue(head.endswith(",t_time"))

    def test_readable_times_come_last(self):
        path = "/api/v1/cars/c2/drives?format=csv&from_ms=%d" % (NOW - 7 * 86_400_000)
        st, hd, raw = self.c.request("GET", path)
        rows = list(csv.DictReader(io.StringIO(raw.decode("utf-8-sig"))))
        heads = list(rows[0])
        first = next(i for i, h in enumerate(heads) if h.endswith("_time"))
        self.assertTrue(all(h.endswith("_time") for h in heads[first:]), heads)
        self.assertNotIn("duration_time", heads)
        for r in rows:
            said = datetime.datetime.strptime(r["start_time"], "%Y-%m-%d %H:%M:%S %z")
            self.assertEqual(int(said.timestamp()), int(r["start_ms"]) // 1000)
            self.assertRegex(r["start_time"], r" -0[56]:00$")  # c2's own zone, Chicago

    def test_a_readable_time(self):
        first = 1_793_514_600_000  # 2026-11-01T06:30:00Z: 1:30 in Chicago, which comes twice
        self.assertEqual(readable(first, "America/Chicago"), "2026-11-01 01:30:00 -05:00")
        self.assertEqual(readable(first + 3_600_000, "America/Chicago"), "2026-11-01 01:30:00 -06:00")
        self.assertEqual(readable(first + 7, "UTC", millis=True), "2026-11-01 06:30:00.007 UTC")
        self.assertEqual(readable("", "UTC"), "")
        self.assertEqual(readable(0, "UTC"), "")

    def test_not_a_list(self):
        e, _ = self.c.error("GET", "/api/v1/cars/c1/now?format=csv", 400, "bad_input")
        self.assertIn("format", e["fields"])


class StaticAndHeaders(ServerCase):
    def test_spa_fallback_and_files(self):
        st, hd, raw = self.c.request("GET", "/cars/c1/drives")
        self.assertEqual(st, 200)
        self.assertIn(b"<html", raw[:200].lower())
        st, hd, raw2 = self.c.request("GET", "/")
        self.assertEqual(raw, raw2)
        js_name = sorted(f for f in os.listdir(os.path.join(PACK, "web")) if f.endswith(".js"))[0]  # boot.js, app.js...
        st, hd, js = self.c.request("GET", "/" + js_name)
        self.assertEqual(st, 200)
        self.assertTrue(hd["content-type"].startswith("text/javascript"))
        self.assertNotEqual(js, raw)  # the file itself, not the index.html fallback
        st, hd, raw3 = self.c.request("GET", "/../../../etc/passwd")
        self.assertEqual((st, raw3), (404, b"Not found"))  # never outside the pack

    def test_a_missing_file_is_404_and_only_a_page_address_is_the_page(self):
        for path in ("/missing.js", "/core/nothing.css", "/a/b.c", "/cars/c1/", "/a%00b", "/a/../b", "/a%5Cb", "/a//b",
                     "/%FF", "/%E0%A4%A", "/mock-api.js", "/x/mock-api.mjs", "/_v/abc/missing.js"):
            st, hd, raw = self.c.request("GET", path)
            self.assertEqual((st, raw), (404, b"Not found"), path)
            self.assertTrue(hd["content-type"].startswith("text/plain"), path)
        st, hd, page = self.c.request("GET", "/")
        for path in ("/cars/c1/drives", "/index.html", "/settings"):
            self.assertEqual(self.c.request("GET", path)[2], page, path)

    def test_security_headers(self):
        for path in ("/", "/api/v1/me", "/api/v1/nothing", "/boot.js"):
            st, hd, _ = self.c.request("GET", path)
            page = path == "/"
            self.assertTrue(hd["content-security-policy"].startswith(CSP_START if page else CSP_PLAIN), path)
            self.assertIn("frame-ancestors 'none'", hd["content-security-policy"])
            self.assertEqual(hd["x-content-type-options"], "nosniff")
            # pages: their origin only, while the dataset's online tiles are on (test_system checks both modes)
            self.assertEqual(hd["referrer-policy"], "strict-origin" if page else "no-referrer")
        # the sign-in page tells a stranger nothing of the tile server
        out = self.server.client()
        out.cookie = "sentry-mate=out"
        st, hd, _ = out.request("GET", "/sign-in")
        self.assertEqual((st, hd["referrer-policy"]), (200, "no-referrer"))
        self.assertTrue(hd["content-security-policy"].startswith(CSP_PLAIN))
        st, hd, _ = self.c.request("GET", "/api/v1/me")
        self.assertEqual(hd["cache-control"], "no-store")
        # the virtual clock, for the pages' "now" (api.js reads it)
        self.assertLess(abs(int(hd["x-sentry-mate-now-ms"]) - self.server.app.clock.now()), 5000)

    def test_tags_and_304_as_the_real_server(self):
        # a JSON GET: a weak tag, private no-cache, and 304 without a body when If-None-Match names it
        st, hd, raw = self.c.request("GET", "/api/v1/cars/c1")
        self.assertEqual(st, 200)
        tag = hd["etag"]
        self.assertTrue(tag.startswith('W/"'), tag)
        self.assertEqual(hd["cache-control"], "private, no-cache")
        st, hd, raw = self.c.request("GET", "/api/v1/cars/c1", headers={"If-None-Match": tag})
        self.assertEqual((st, raw), (304, b""))
        self.assertEqual(hd["etag"], tag)
        st, hd, raw = self.c.request("GET", "/api/v1/cars/c1", headers={"If-None-Match": 'W/"other"'})
        self.assertEqual(st, 200)
        self.assertTrue(raw)
        # a drive's route, a file of GeoJSON, as well (a finished drive's stays the same)
        drives = self.c.get("/api/v1/cars/c1/drives?limit=50")["items"]
        route = f"/api/v1/cars/c1/drives/{next(d['id'] for d in drives if d['end_ms'] is not None)}/track"
        st, hd, raw = self.c.request("GET", route)
        self.assertEqual((st, hd["cache-control"]), (200, "private, no-cache"))
        self.assertTrue(hd["content-type"].startswith("application/geo+json"))
        st, _, raw = self.c.request("GET", route, headers={"If-None-Match": hd["etag"]})
        self.assertEqual((st, raw), (304, b""))
        # a file of another kind, a path that may carry a secret and an error: no-store, untagged
        for method, path in (("GET", f"{route}?format=gpx"), ("GET", "/api/v1/me"), ("GET", "/api/v1/nothing")):
            st, hd, _ = self.c.request(method, path)
            self.assertEqual(hd["cache-control"], "no-store", path)
            self.assertNotIn("etag", hd, path)

    def test_health(self):
        st, hd, raw = self.server.client().request("GET", "/health")
        self.assertEqual((st, raw), (200, b""))

    def test_first_page_load_signs_in(self):
        c = self.server.client()
        st, hd, _ = c.request("GET", "/")
        cookie = hd["set-cookie"]
        self.assertIn("HttpOnly", cookie)
        self.assertIn("SameSite=Strict", cookie)
        self.assertNotIn("Secure", cookie)
        self.assertEqual(c.get("/api/v1/me")["role"], "admin")


class Audit(ServerCase):
    def test_changes_are_audited(self):
        before = self.c.get("/api/v1/audit?limit=500")["items"]
        car = self.c.get("/api/v1/cars/c3")
        self.c.json("PATCH", "/api/v1/cars/c3", {"version": car["version"], "name": "Atlas II"})
        after = self.c.get("/api/v1/audit?limit=500")["items"]
        self.assertEqual(len(after), len(before) + 1)
        top = after[0]
        self.assertEqual((top["account"], top["action"], top["target"]), ("admin", "car-changed", "car:c3"))
        self.assertIn("Atlas II", top["summary"])
        self.assertEqual(set(top), {"at_ms", "account", "action", "group", "target", "car", "summary", "address"})
        self.assertEqual(top["group"], "cars")
        self.assertEqual(top["car"], "c3")

    def test_audit_rows_name_the_car(self):
        d = self.c.get("/api/v1/cars/c1/drives?limit=1")["items"][0]
        self.c.json("PUT", f"/api/v1/cars/c1/drives/{d['id']}/purpose", {"purpose": "business"})
        top = self.c.get("/api/v1/audit?limit=1")["items"][0]
        self.assertEqual((top["target"], top["car"]), (f"drive:c1:{d['id']}", "c1"))
        self.c.json("DELETE", f"/api/v1/cars/c1/drives/{d['id']}/purpose")
        settings_rows = [e for e in self.c.get("/api/v1/audit?limit=500")["items"] if (e["target"] or "").startswith("account:")
                         and not e["action"].startswith("car-control-")]  # (these name the car they are about)
        self.assertTrue(settings_rows and all(e["car"] is None for e in settings_rows))

    def test_certificate_names_follow_the_running_certificate(self):
        before = self.c.get("/api/v1/network")["certificate"]["names"]
        s = self.c.get("/api/v1/settings")
        self.c.json("PATCH", "/api/v1/settings", {"version": s["version"], "host_names": s["host_names"] + ["nas.example"]})
        self.assertEqual(self.c.get("/api/v1/network")["certificate"]["names"], before)
        s = self.c.get("/api/v1/settings")
        self.c.json("PATCH", "/api/v1/settings", {"version": s["version"], "host_names": [n for n in s["host_names"] if n != "nas.example"]})


class ServeScript(unittest.TestCase):
    def test_prints_one_listening_line(self):
        import os
        import subprocess
        import sys
        from .helpers import PACK, ROOT
        p = subprocess.Popen([sys.executable, os.path.join(ROOT, "serve.py"), "--pack", PACK, "--port", "0"],
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            line = p.stdout.readline()
            self.assertRegex(line, r"^listening on http://127\.0\.0\.1:\d+/\n$")
            import http.client
            port = int(line.rsplit(":", 1)[1].strip("/\n"))
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            c.request("GET", "/api/v1/cars/c1/now")
            r = c.getresponse()
            self.assertEqual(r.status, 200)
            self.assertEqual(json.loads(r.read())["car"], "c1")
        finally:
            p.terminate()
            p.wait(10)
            p.stdout.close()
            p.stderr.close()

