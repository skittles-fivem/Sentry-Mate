"""GET /api/v1/integrations/live-links: the live streams that are on, with when each car's newest frame arrived and how
long ago that was by the server's clock (docs/ui-api.md, "Live stream of a car's CAN Bridge"), and the dev server's
`POST /__dev/live-frame` that stands for a frame arriving; and the car's Overview showing its stream (`overview`): the
switch (admin, only while the stream is on, never for a sold car, off with the stream) and the Now's `live` part."""

from __future__ import annotations

import unittest

from .helpers import NOW, ServerCase

BASE = "/api/v1/integrations/live-links"
PASSWORD = {"confirm_password": "sentry-mate-dev"}


class LiveLinks(ServerCase):
    def frame(self, body, expect=200):
        return self.c.json("POST", "/__dev/live-frame", body, expect=expect)

    def test_1_a_stream_with_no_frame_has_no_age(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        s = self.c.get(BASE)["streams"][0]
        self.assertEqual(set(s), {"car", "since_ms", "last_frame_ms", "age_ms", "overview", "overview_applied"})
        # (the Overview's switch on with the stream, and applied)
        self.assertEqual((s["overview"], s["overview_applied"]), (True, True))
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

    def test_5_the_overview_switch_needs_the_stream_and_goes_on_and_off_with_it(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        e = self.c.json("PATCH", f"{BASE}/c1", {"overview": True}, expect=409)["error"]
        self.assertEqual(e["code"], "live_off")
        self.c.json("PATCH", f"{BASE}/c1", {"overview": True, "stream": True}, expect=400)
        s = self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})["streams"]
        self.assertIs(next(x for x in s if x["car"]["id"] == "c1")["overview"], True, "on with the stream")
        self.c.json("PATCH", f"{BASE}/c1", {"overview": "yes"}, expect=400)
        s = self.c.json("PATCH", f"{BASE}/c1", {"overview": False})["streams"]
        self.assertEqual({k: v for k, v in next(x for x in s if x["car"]["id"] == "c1").items()
                          if k in ("overview", "overview_applied")}, {"overview": False, "overview_applied": False})
        s = self.c.json("PATCH", f"{BASE}/c1", {"overview": True})["streams"]
        self.assertIs(next(x for x in s if x["car"]["id"] == "c1")["overview"], True)
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        s = self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})["streams"]
        self.assertIs(next(x for x in s if x["car"]["id"] == "c1")["overview"], True, "on again with the stream")
        actions = [(a["action"], a.get("target")) for a in self.c.get("/api/v1/audit?limit=100")["items"]]
        self.assertIn(("live-overview-enabled", "live-link:c1"), actions)
        self.assertIn(("live-overview-disabled", "live-link:c1"), actions)

    def test_6_the_now_carries_the_stream_while_its_overview_shows_it(self):
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c1", {"overview": False})
        self.frame({"car": "c1", "values": {"speed_kph": 77}})
        # the switch off while the stream sends: `hidden`, nothing of the stream's
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual(n["live"], {"state": "hidden", "last_frame_ms": NOW, "arrived_ms": NOW, "age_s": 0,
                                     "every_ms": 250, "every_s": 1})
        self.assertNotIn("smo_live", str(n))
        self.assertNotEqual((n.get("speed_kph") or {}).get("value"), 77)
        # (a frame older than the window: nothing at all)
        self.frame({"car": "c1", "age_ms": 15_001})
        self.assertIsNone(self.live_of("c1"))
        self.frame({"car": "c1"})
        self.c.json("PATCH", f"{BASE}/c1", {"overview": True})
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertEqual(n["live"], {"state": "live", "last_frame_ms": NOW, "arrived_ms": NOW, "age_s": 0, "every_ms": 250,
                                     "every_s": 1})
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

    def test_7_the_stream_carries_the_doors_modes_cable_tyres_and_odometer_too(self):
        """Not the battery % alone: every CAN value of the Overview (the flags, the cable, the tyres, the odometer) is
        the stream's while it is fresh, and the stored Now's again when it stops."""
        self.c.json("PATCH", f"{BASE}/c1", {"stream": False})
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c1", {"overview": True})
        stored = self.c.get("/api/v1/cars/c1/now")
        self.frame({"car": "c1", "values": {"flags.sentry": True, "flags.doors.fl": True, "flags.trailer": "connected",
                                           "charge.plugged": True, "odometer_km": 12345.6}})
        n = self.c.get("/api/v1/cars/c1/now")
        live = [{"kind": "smo_live", "label": "Live stream from the car"}]
        for x in (n["flags"]["sentry"], n["flags"]["doors"]["fl"], n["flags"]["trailer"], n["charge"]["plugged"],
                  n["odometer_km"]):
            self.assertEqual((x["at_ms"], x["sources"]), (NOW, live), x)
        self.assertEqual((n["flags"]["doors"]["fl"]["value"], n["flags"]["trailer"]["value"]), (True, "connected"))
        for t in n["tyres_kpa"]:
            if t is not None:
                self.assertEqual(t["sources"], live)
        self.assertNotIn("smo_live", str(n.get("location")), "never a position")
        # a name the stream does not carry, or a value of the wrong kind: refused
        for bad in ({"flags.battery_health_test": True}, {"location.lat": 1.0}, {"odometer_km": "far"},
                    {"flags.sentry": [1]}, {"tyre_low": 1}):
            self.frame({"car": "c1", "values": bad}, expect=400)
        # a low tyre, a bool as the server's tyre_low
        self.frame({"car": "c1", "values": {"tyre_low": True}})
        low = self.c.get("/api/v1/cars/c1/now")["tyre_low"]
        self.assertEqual((low["value"], low["sources"]), (True, live))
        # stopped: the stored values, with their own sources
        self.frame({"car": "c1", "age_ms": 20_000})
        n = self.c.get("/api/v1/cars/c1/now")
        self.assertNotIn("smo_live", str({k: v for k, v in n.items() if k != "live"}))
        self.assertEqual(n["flags"], stored["flags"])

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
        # (not sold any more, its stream sending, its switch off: hidden, none of its values)
        self.assertEqual(self.live_of("c3")["state"], "hidden")
        self.assertNotIn("smo_live", str(self.c.get("/api/v1/cars/c3/now")))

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


class LiveOverviewEvents(ServerCase):
    """As the server's live tick: a car whose Overview shows its live stream gets its `now` events as the frames
    change its values, up to four a second (not every --sse-interval-ms, 2 s), then the stopped Now (the stored values
    again, nothing of the stream) once no frame came for 15 s, and live again at the next frame."""

    def test_the_overviews_nows_follow_the_frames_then_stop_then_come_again(self):
        import threading
        import time

        from mockapi.resources import live_links

        from .test_live import nows_for, read_events

        app = self.server.app
        self.c.json("PATCH", f"{BASE}/c1", {"stream": True, **PASSWORD})
        self.c.json("PATCH", f"{BASE}/c1", {"overview": True})
        stop = threading.Event()

        def frames():
            # a frame every 100 ms of the virtual clock, which moves as fast as the real one, its speed moving
            n = 0
            while not stop.wait(0.1):
                n += 1
                app.clock.advance(100)
                live_links._frames(app.store)["c1"] = app.clock.now()
                live_links._frame_values(app.store)["c1"] = {"speed_kph": 40 + n}

        t = threading.Thread(target=frames, daemon=True)
        t.start()
        try:
            began = time.time()
            events = read_events(self.server.port, self.c.cookie, lambda ev: time.time() - began > 2.2, seconds=4)
        finally:
            stop.set()
            t.join()
        c1 = nows_for(events, "c1")
        lives = [n for n in c1[1:] if "live" in n]
        self.assertGreaterEqual(len(lives), 5, f"{len(c1)} Nows of c1 in 2 s")
        self.assertTrue(all(n["live"].get("state", "live") == "live" for n in lives), lives)
        self.assertIn("smo_live", str(c1[-1]))
        speeds = [n["speed_kph"] for n in c1[1:] if "speed_kph" in n]
        self.assertGreaterEqual(len(speeds), 5, c1)
        self.assertEqual(speeds[-1]["sources"], [{"kind": "smo_live", "label": "Live stream from the car"}])
        self.assertTrue(all(s["value"] > 40 for s in speeds), speeds)
        # no frame for 15 s: the stopped Now, with nothing of the stream, at the next look
        app.clock.advance(15_500)
        events = read_events(self.server.port, self.c.cookie,
                             lambda ev: any((n.get("live") or {}).get("state") == "stopped" for n in nows_for(ev, "c1")))
        whole = nows_for(events, "c1")[0]
        self.assertEqual(whole["live"]["state"], "stopped")
        self.assertNotIn("smo_live", str(whole))
        # a frame again: live
        self.frame_now(app)
        events = read_events(self.server.port, self.c.cookie,
                             lambda ev: any((n.get("live") or {}).get("state") == "live" for n in nows_for(ev, "c1")))
        self.assertEqual(nows_for(events, "c1")[0]["live"]["state"], "live")
        self.c.json("PATCH", f"{BASE}/c1", {"overview": False})
        live_links._frame_values(app.store).pop("c1", None)

    def frame_now(self, app):
        self.c.json("POST", "/__dev/live-frame", {"car": "c1"})


class LiveOverviewHold(unittest.TestCase):
    """As the server's live tick: a live car's Now whose values are those of the last one sent (only their times moved)
    is held until events.LIVE_REFRESH_S after it; a changed value goes at the next look; a stream that opens gets it
    whole all the same."""

    def test_the_flags_and_tyres_keep_their_time_last_sent_too(self):
        from mockapi import events
        live = [{"kind": "smo_live"}]
        pair = lambda v, t: {"value": v, "at_ms": t, "sources": live}  # noqa: E731
        old = {"flags": {"sentry": pair(True, 1000), "doors": {"fl": pair(False, 1000)}},
               "tyres_kpa": [pair(290.0, 1000), None, pair(280.0, 1000), pair(282.5, 1000)]}
        new = {"flags": {"sentry": pair(True, 1250), "doors": {"fl": pair(True, 1250)}},
               "tyres_kpa": [pair(290.0, 1250), None, pair(281.0, 1250), pair(282.5, 1250)]}
        events.hold_live_times(new, old)
        self.assertEqual(new["flags"]["sentry"]["at_ms"], 1000, "unchanged: the time last sent")
        self.assertEqual(new["flags"]["doors"]["fl"]["at_ms"], 1250, "changed: its new time")
        self.assertEqual([t and t["at_ms"] for t in new["tyres_kpa"]], [1000, None, 1250, 1000])

    def test_a_now_whose_times_alone_moved_is_held_until_the_refresh(self):
        from unittest import mock

        from mockapi import events

        class Store:
            def sees(self, account, car):
                return True

        class App:
            store = Store()

        class Page:
            def __init__(self):
                self.session = {"account": {"role": "admin"}}
                self.sent_full = set()
                self.got = []

            def push(self, event, data):
                self.got.append(data["now"])

        speed = {"v": 50}

        def now_object(app, car, t):
            return {"at_ms": t, "speed_kph": {"value": speed["v"], "at_ms": t, "sources": [{"kind": "smo_live"}]},
                    "soc_pct": {"value": 80, "at_ms": t, "sources": [{"kind": "smo_live"}]},
                    "outside_c": {"value": 9, "at_ms": t, "sources": [{"kind": "tesla_api"}]},
                    "live": {"state": "live", "last_frame_ms": t, "arrived_ms": t, "age_s": 0, "every_ms": 250},
                    "inputs": [{"kind": "smo_live", "last_ms": t, "received_ms": t}]}

        hub = events.EventHub(App())
        page = Page()
        clock = {"t": 100.0}
        with mock.patch.object(events, "now_object", now_object), \
                mock.patch.object(events.time, "monotonic", lambda: clock["t"]):
            send = lambda t: hub._send_now("c1", t, [page], refresh_s=events.LIVE_REFRESH_S)  # noqa: E731
            send(1000)
            self.assertEqual(len(page.got), 1, "whole at first")
            # newer frames, the same values: held
            for i in range(1, 7):
                clock["t"] += 0.25
                send(1000 + i * 250)
            self.assertEqual(len(page.got), 1)
            # a stream that opens meanwhile: whole, the newest
            late = Page()
            hub._send_now("c1", 2750, [page, late], refresh_s=events.LIVE_REFRESH_S)
            self.assertEqual((len(page.got), late.got[0]["at_ms"]), (1, 2750))
            # past the refresh: the times, held since, go
            clock["t"] = 102.0
            send(3000)
            self.assertEqual(len(page.got), 2)
            self.assertEqual(page.got[1]["speed_kph"]["at_ms"], 3000)
            # a changed value: at the next look
            clock["t"] += 0.25
            speed["v"] = 51
            send(3250)
            self.assertEqual(page.got[2]["speed_kph"], {"value": 51, "at_ms": 3250, "sources": [{"kind": "smo_live"}]})
            # (only the value that changed: the live one that did not keeps the time last sent, so it is not sent;
            # a value of another input is never held)
            self.assertNotIn("soc_pct", page.got[2])
            self.assertEqual(page.got[2]["outside_c"]["at_ms"], 3250)
            self.assertEqual(hub.last["c1"]["soc_pct"]["at_ms"], 3000)
            # without the hold (a stored Now, a car not live): each change of time goes
            clock["t"] += 0.25
            hub._send_now("c1", 3500, [page])
            self.assertEqual(len(page.got), 4)
        self.assertEqual(events.sans_times(now_object(None, "c1", 1)), events.sans_times(now_object(None, "c1", 2)))
