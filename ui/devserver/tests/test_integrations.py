"""Integrations: MQTT settings (checks, version, write-only password), status, the preview of what a
broker would get (units, places, location only when turned on, Home Assistant entities), the
connection test and the list of outside connections."""

from __future__ import annotations

from .helpers import ServerCase


def topics(preview):
    return {m["topic"]: m["payload"] for m in preview["messages"]}


class Mqtt(ServerCase):
    def put(self, **change):
        cur = self.c.get("/api/v1/settings/mqtt")
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        body.update(change)
        return self.c.json("PUT", "/api/v1/settings/mqtt", body)

    def test_1_read(self):
        m = self.c.get("/api/v1/settings/mqtt")
        self.assertIsNone(m["password"])  # write-only
        self.assertTrue(m["password_set"])
        self.assertEqual((m["host"], m["port"], m["tls"]), ("broker.local", 8883, True))
        s = self.c.get("/api/v1/settings/mqtt/status")
        self.assertTrue(s["connected"])
        for k in ("delivered", "waiting", "dropped", "last_error", "last_error_ms"):
            self.assertIn(k, s)

    def test_2_checks(self):
        cur = self.c.get("/api/v1/settings/mqtt")
        e, _ = self.c.error("PUT", "/api/v1/settings/mqtt", 400, "bad_input",
                            body={"version": cur["version"], "enabled": "yes", "colour": 1})
        for f in ("enabled", "colour", "host", "namespace"):
            self.assertIn(f, e["fields"])
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        e, _ = self.c.error("PUT", "/api/v1/settings/mqtt", 409, "stale_version", body=dict(body, version=99))
        self.assertEqual(e["version"], cur["version"])
        e, _ = self.c.error("PUT", "/api/v1/settings/mqtt", 422, "invalid",
                            body=dict(body, tls=False, namespace="cars/#", port=70000, pin_sha256="12ab",
                                      ha_discovery={"enabled": True, "prefix": "/ha", "url": "http://ha.local"}))
        for f in ("tls", "namespace", "port", "pin_sha256", "ha_discovery.prefix", "ha_discovery.url"):
            self.assertIn(f, e["fields"])
        # a password is only sent over TLS
        e, _ = self.c.error("PUT", "/api/v1/settings/mqtt", 422, "invalid", body=dict(body, tls=False))
        self.assertIn("tls", e["fields"])
        self.assertEqual(self.c.get("/api/v1/settings/mqtt")["version"], cur["version"])  # nothing saved

    def test_3_save_and_preview(self):
        before = topics(self.c.get("/api/v1/settings/mqtt/preview?car=c1"))
        self.assertEqual(before["sentrymate/status"], "online")
        self.assertEqual(before["sentrymate/cars/c1/state"], "driving")
        self.assertEqual(before["sentrymate/cars/c1/latitude"], "")  # location is off
        # the CAN-only temperatures the real server publishes (crates/mqtt/src/render.rs), each a sensor in HA
        temps = ("battery_inlet_temp", "powertrain_inlet_temp", "rear_motor_temp", "front_motor_temp")
        for k in temps:
            self.assertRegex(before[f"sentrymate/cars/c1/{k}"], r"^-?\d+\.\d$", k)
        d = self.put(namespace="garage/tesla", publish_location=True)
        self.assertEqual(d["version"], 2)
        self.assertTrue(d["password_set"])  # left out: kept
        after = topics(self.c.get("/api/v1/settings/mqtt/preview?car=c1"))
        self.assertTrue(all(t.startswith("garage/tesla/") for t in after))
        self.assertNotEqual(after["garage/tesla/cars/c1/latitude"], "")
        self.assertIn('"latitude":', after["garage/tesla/cars/c1/location"])
        p = self.c.get("/api/v1/settings/mqtt/preview?car=c1")
        ids = {x["id"] for x in p["ha_entities"]}
        self.assertIn("garage_tesla_c1_location", ids)
        for k in temps:
            self.assertIn(f"garage_tesla_c1_{k}", ids)
        self.assertTrue(all(x["config_topic"].startswith("homeassistant/") for x in p["ha_entities"]))
        # values come in the server's units
        km = float(after["garage/tesla/cars/c1/range"])
        self.c.json("PATCH", "/api/v1/settings", {"version": self.c.get("/api/v1/settings")["version"],
                                                  "units": {"distance": "mi"}})
        mi = float(topics(self.c.get("/api/v1/settings/mqtt/preview?car=c1"))["garage/tesla/cars/c1/range"])
        self.assertAlmostEqual(mi, km / 1.609344, delta=1.0)
        unit = next(x["unit"] for x in self.c.get("/api/v1/settings/mqtt/preview?car=c1")["ha_entities"]
                    if x["id"].endswith("_range"))
        self.assertEqual(unit, "mi")
        # the place of a charging car, and its charge figures
        c2 = topics(self.c.get("/api/v1/settings/mqtt/preview?car=c2"))
        self.assertEqual(c2["garage/tesla/cars/c2/place"], "Work garage")
        self.assertEqual(c2["garage/tesla/cars/c2/charging"], "true")
        self.assertEqual(c2["garage/tesla/cars/c2/charge_status"], "charging")
        self.assertEqual(c2["garage/tesla/cars/c2/plugged_in"], "true")
        self.assertIn("garage/tesla/cars/c2/charger_current", c2)
        self.assertNotIn("garage/tesla/cars/c2/energy_at_destination", c2)  # only while navigating
        ents = {x["id"]: x for x in self.c.get("/api/v1/settings/mqtt/preview?car=c2")["ha_entities"]}
        self.assertTrue(ents["garage_tesla_c2_doors_open"]["config_topic"].startswith("homeassistant/binary_sensor/"))
        self.assertEqual(ents["garage_tesla_c2_charge_energy_added"]["unit"], "kWh")
        # a password set to null is removed
        d = self.put(password=None)
        self.assertFalse(d["password_set"])
        audit = [a["action"] for a in self.c.get("/api/v1/audit?limit=10")["items"]]
        self.assertIn("mqtt-changed", audit)
        self.assertIn("settings-changed", audit)

    def test_4_test_and_status(self):
        ok = self.c.json("POST", "/api/v1/settings/mqtt/test")
        self.assertTrue(ok["ok"])
        self.assertIsNotNone(ok["latency_ms"])
        self.c.error("POST", "/api/v1/settings/mqtt/test", 400, "bad_input", body={"host": "other"})
        self.put(host="fail.example")
        bad = self.c.json("POST", "/api/v1/settings/mqtt/test")
        self.assertEqual((bad["ok"], bad["error"]), (False, "connection_refused"))
        s = self.c.get("/api/v1/settings/mqtt/status")
        self.assertFalse(s["connected"])
        self.assertEqual(s["last_error"], "connection_refused")
        self.assertIsNotNone(s["last_error_ms"])
        self.put(enabled=False, host="broker.local")
        s = self.c.get("/api/v1/settings/mqtt/status")
        self.assertEqual((s["enabled"], s["connected"], s["waiting"]), (False, False, 0))
        net = {x["purpose"]: x for x in self.c.get("/api/v1/network")["outbound"]}
        self.assertFalse(net["mqtt"]["enabled"])
        self.assertIsNone(net["mqtt"]["last_used_ms"])

    def test_4b_rediscover(self):
        """Send to Home Assistant again: ok and recorded while publishing; 409 mqtt_off while off; no body."""
        was = self.c.get("/api/v1/settings/mqtt")["enabled"]
        self.put(enabled=False)
        self.c.error("POST", "/api/v1/settings/mqtt/rediscover", 409, "mqtt_off")
        self.put(enabled=True)
        self.c.error("POST", "/api/v1/settings/mqtt/rediscover", 400, "bad_input", body={"car": "c1"})
        r = self.c.json("POST", "/api/v1/settings/mqtt/rediscover")
        self.assertTrue(r["ok"])
        self.assertIsInstance(r["at_ms"], int)
        audit = self.c.get("/api/v1/audit?limit=10")["items"]
        self.assertEqual(audit[0]["action"], "mqtt-rediscovered")
        self.assertEqual(audit[0]["target"], "settings:mqtt")
        # one more at once: refused with a wait, not recorded
        self.c.error("POST", "/api/v1/settings/mqtt/rediscover", 429, "throttled")
        again = self.c.get("/api/v1/audit?limit=10")["items"]
        self.assertEqual(sum(a["action"] == "mqtt-rediscovered" for a in again),
                         sum(a["action"] == "mqtt-rediscovered" for a in audit))
        self.put(enabled=was)

    def test_5_network(self):
        net = self.c.get("/api/v1/network")
        out = {x["purpose"]: x for x in net["outbound"]}
        self.assertEqual(set(out), {"geocoding", "tiles", "geonames_download", "mqtt", "release_check", "tesla",
                                    "teslafi", "teslamate_mqtt", "teslamate_db", "wall_connector"})
        self.assertFalse(out["geocoding"]["enabled"])  # offline address lookup: nothing leaves
        # the offline town list: downloaded by the server itself once a car exists
        self.assertTrue(out["geonames_download"]["enabled"])
        self.assertEqual(out["geonames_download"]["host"], "download.geonames.org")
        self.assertEqual(out["tiles"]["host"], "tile.openstreetmap.org")
        self.assertEqual(out["tiles"]["hosts"], ["tile.openstreetmap.org", "server.arcgisonline.com"])
        self.assertEqual({x["purpose"] for x in net["inbound"]}, {"web", "upload"})
        v = self.c.get("/api/v1/settings")["version"]
        self.c.json("PATCH", "/api/v1/settings", {"version": v, "release_check": {"enabled": True},
                                                  "geocode": {"mode": "online", "url": "https://geo.example/rev"}})
        out = {x["purpose"]: x for x in self.c.get("/api/v1/network")["outbound"]}
        self.assertTrue(out["release_check"]["enabled"])
        self.assertEqual((out["geocoding"]["host"], out["geocoding"]["enabled"]), ("geo.example", True))


class HomeAssistantSetup(ServerCase):
    """The setup checklist's data: the exact entity id of each entity (as the server's default_entity_id), the
    device link for an admin who sees every car only, every test error code the page explains, and an admin of
    some cars seeing their own car's ids alone."""

    def put(self, **change):
        cur = self.c.get("/api/v1/settings/mqtt")
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        body.update(change)
        return self.c.json("PUT", "/api/v1/settings/mqtt", body)

    def test_1_entity_ids(self):
        ents = self.c.get("/api/v1/settings/mqtt/preview?car=c1")["ha_entities"]
        self.assertTrue(ents, "discovery is on in the dev data")
        ids = {e["state_topic"].rsplit("/", 1)[1]: e["entity_id"] for e in ents}
        self.assertEqual(ids["soc"], "sensor.sentrymate_c1_soc")
        self.assertEqual(ids["doors_open"], "binary_sensor.sentrymate_c1_doors_open")
        self.assertEqual(ids["event"], "event.sentrymate_c1_event")
        for e in ents:
            self.assertRegex(e["entity_id"], r"^[a-z_]+\.[a-z0-9_]+$", e)
            self.assertEqual(e["entity_id"].split(".")[0], e["config_topic"].split("/")[-4], e)
        # a prefix with capitals, a dash and levels folds into the id; the unique id keeps it
        cur = self.c.get("/api/v1/settings/mqtt")
        self.put(namespace="Garage-Tesla/one", publish_location=True)
        try:
            ents = {e["state_topic"].rsplit("/", 1)[1]: e for e in self.c.get("/api/v1/settings/mqtt/preview?car=c1")["ha_entities"]}
            self.assertEqual(ents["soc"]["id"], "Garage-Tesla_one_c1_soc")
            self.assertEqual(ents["soc"]["entity_id"], "sensor.garage_tesla_one_c1_soc")
            self.assertEqual(ents["location"]["entity_id"], "device_tracker.garage_tesla_one_c1_location")
        finally:
            self.put(namespace=cur["namespace"], publish_location=cur["publish_location"])

    def test_2_device_link(self):
        cur = self.c.get("/api/v1/settings/mqtt")
        self.assertNotIn("configuration_url", self.c.get("/api/v1/settings/mqtt/preview?car=c1")["device"])
        self.put(ha_discovery=dict(cur["ha_discovery"], url="https://HA.example:8123/some/path"))
        try:
            d = self.c.get("/api/v1/settings/mqtt/preview?car=c1")["device"]
            self.assertEqual(d["configuration_url"], "https://ha.example:8123/cars/c1")
            some = self.limited_admin(name="ha-link", cars=("c1",))
            self.assertNotIn("configuration_url", some.get("/api/v1/settings/mqtt/preview?car=c1")["device"])
        finally:
            self.put(ha_discovery=cur["ha_discovery"])

    def test_3_test_error_codes(self):
        cur = self.c.get("/api/v1/settings/mqtt")
        try:
            for host, code in (("fail.example", "connection_refused"), ("auth.example", "auth_failed"),
                               ("slow.example", "timeout")):
                self.put(host=host)
                r = self.c.json("POST", "/api/v1/settings/mqtt/test")
                self.assertEqual((r["ok"], r["error"]), (False, code))
                self.assertIsInstance(r["at_ms"], int)
                self.assertEqual(self.c.get("/api/v1/settings/mqtt/status")["last_error"], code)
            self.put(host="broker.local")
            r = self.c.json("POST", "/api/v1/settings/mqtt/test")
            self.assertTrue(r["ok"])
            self.assertIsInstance(r["at_ms"], int)
        finally:
            self.put(host=cur["host"])

    def test_4_some_cars_admin(self):
        some = self.limited_admin(name="ha-fleet", cars=("c1",))
        p = some.get("/api/v1/settings/mqtt/preview")
        self.assertEqual(p["car"], "c1")
        self.assertTrue(all("_c1_" in e["entity_id"] for e in p["ha_entities"]), p["ha_entities"])
        some.error("GET", "/api/v1/settings/mqtt/preview?car=c2", 404, "no_such_car")
        some.error("POST", "/api/v1/settings/mqtt/test", 403, "not_allowed")


class CarsPublished(ServerCase):
    """`cars` in settings/mqtt: null for every car (new ones included) or a list of the server's cars; an unknown
    car is 400 on `cars` with nothing saved, a PUT without it keeps the choice, and an admin of some cars may not set
    it."""

    def put(self, **change):
        cur = self.c.get("/api/v1/settings/mqtt")
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        body.update(change)
        return self.c.json("PUT", "/api/v1/settings/mqtt", body)

    def test_cars(self):
        cur = self.c.get("/api/v1/settings/mqtt")
        self.assertIsNone(cur["cars"], "every car in the dev data")
        try:
            self.assertEqual(self.put(cars=["c2", "c1", "c2"])["cars"], ["c1", "c2"])
            body = {k: v for k, v in self.c.get("/api/v1/settings/mqtt").items() if k not in ("password", "password_set", "cars")}
            self.assertEqual(self.c.json("PUT", "/api/v1/settings/mqtt", body)["cars"], ["c1", "c2"], "left out: kept")
            before = self.c.get("/api/v1/settings/mqtt")
            for bad in (["c1", "c99999"], ["Car 1"], [1], "c1"):
                e, _ = self.c.error("PUT", "/api/v1/settings/mqtt", 400, "bad_input",
                                    body=dict({k: v for k, v in before.items() if k not in ("password", "password_set")}, cars=bad))
                self.assertIn("cars", e["fields"], bad)
            self.assertEqual(self.c.get("/api/v1/settings/mqtt"), before, "nothing saved")
            self.assertEqual(self.put(cars=[])["cars"], [])
            some = self.limited_admin(name="cars-pub", cars=("c1",))
            body = {k: v for k, v in before.items() if k not in ("password", "password_set")}
            some.error("PUT", "/api/v1/settings/mqtt", 403, "not_allowed", body=dict(body, cars=["c1"]))
            some.error("GET", "/api/v1/settings/mqtt", 403, "not_allowed")
        finally:
            self.put(cars=None)
        self.assertIsNone(self.c.get("/api/v1/settings/mqtt")["cars"])


class NewCertificate(ServerCase):
    """POST /network/certificate: the password again, the saved host names in it, a new SHA-256 in /network,
    refused while a move code waits and with the owner's own certificate, recorded in the audit log."""

    def test_new_certificate(self):
        before = self.c.get("/api/v1/network")
        old = before["certificate"]["sha256"]
        # the real server's certificate always names localhost first, from the first start on
        self.assertEqual(before["certificate"]["names"][0], "localhost")
        self.assertEqual(before["certificate"]["own"], False)
        self.assertEqual(self.c.get("/api/v1/settings")["host_names"], before["certificate"]["names"][1:])
        self.assertRegex(old, r"^([0-9A-F]{2}:){31}[0-9A-F]{2}$")
        self.assertTrue(before["upload_address"].startswith("https://"))
        v = self.c.get("/api/v1/settings")["version"]
        self.c.json("PATCH", "/api/v1/settings", {"version": v, "host_names": ["nas.example", "192.0.2.57"]})
        self.assertEqual(self.c.get("/api/v1/network")["certificate"]["sha256"], old, "saving names changes nothing")
        path = "/api/v1/network/certificate"
        # no password at all: 400, as the real server answers a missing field
        e, _ = self.c.error("POST", path, 400, "bad_input", body={})
        self.assertEqual(e["fields"], {"password": "Required."})
        self.c.error("POST", path, 403, "wrong_password", body={"password": "nope"})
        e, _ = self.c.error("POST", path, 400, "bad_input", body={"password": "sentry-mate-dev", "names": []})
        self.assertIn("names", e["fields"])
        made = self.c.json("POST", path, {"password": "sentry-mate-dev"})
        self.assertEqual(made["names"], ["localhost", "nas.example", "192.0.2.57"])
        self.assertEqual(made["upload_address"], "https://nas.example:10100/api/can/logs")
        self.assertRegex(made["sha256"], r"^([0-9A-F]{2}:){31}[0-9A-F]{2}$")
        self.assertNotEqual(made["sha256"], old)
        net = self.c.get("/api/v1/network")
        self.assertEqual(net["certificate"], {"names": made["names"], "sha256": made["sha256"], "own": False})
        self.assertEqual(net["upload_address"], made["upload_address"])
        again = self.c.json("POST", path, {"password": "sentry-mate-dev"})
        self.assertNotEqual(again["sha256"], made["sha256"], "a new one each time")
        audit = self.c.get("/api/v1/audit?limit=5")["items"]
        self.assertEqual((audit[0]["action"], audit[0]["target"]), ("certificate-made", "server:certificate"))
        # a move code waiting: the new server would pin this certificate
        self.c.json("POST", "/api/v1/system/move", {"password": "sentry-mate-dev"}, expect=201)
        self.c.error("POST", path, 409, "move_under_way", body={"password": "sentry-mate-dev"})
        self.c.json("DELETE", "/api/v1/system/move")
        # the owner's own certificate stays: /network says so, and it is refused before the password is checked
        self.server.app.store.cert_own = True
        try:
            self.assertEqual(self.c.get("/api/v1/network")["certificate"]["own"], True)
            self.c.error("POST", path, 409, "own_certificate", body={"password": "nope"})
            e, _ = self.c.error("POST", path, 409, "own_certificate", body={"password": "sentry-mate-dev"})
            self.assertNotIn("remove those two files", e["message"])
        finally:
            self.server.app.store.cert_own = False
        self.c.json("POST", path, {"password": "sentry-mate-dev"})


class NewCertificatePairedPi(ServerCase):
    """A paired Sentry USB pins the certificate: said first, then made with the new pin in the answer."""

    server_args = {"carlink_login": True}

    def test_said_first(self):
        path, pw = "/api/v1/network/certificate", {"password": "sentry-mate-dev"}
        pin = self.c.get("/api/v1/cars/c1/control/pairing")["broker"]["tls_pin"]
        self.c.error("POST", path, 409, "paired_pis", body={"password": "nope"})
        self.c.error("POST", path, 400, "bad_input", body=dict(pw, paired_pis="yes"))
        made = self.c.json("POST", path, dict(pw, paired_pis=True))
        self.assertNotEqual(made["tls_pin"], pin)
        self.assertEqual(self.c.get("/api/v1/cars/c1/control/pairing")["broker"]["tls_pin"], made["tls_pin"])


class SomeCarsIntegrations(ServerCase):
    """The MQTT link publishes every car: an admin of some cars may not read its settings, change them or test the
    broker; nothing is saved or recorded for them. The status (without the publisher's figures) stays theirs."""

    def test_some_cars_admin(self):
        some = self.limited_admin(name="mqtt-fleet", cars=("c1",))
        before = self.c.get("/api/v1/settings/mqtt")
        audit = [a for a in self.c.get("/api/v1/audit?limit=200")["items"] if a.get("target") == "settings:mqtt"]
        e, _ = some.error("GET", "/api/v1/settings/mqtt", 403, "not_allowed")
        self.assertIn("every car", e["message"])
        body = {k: v for k, v in before.items() if k not in ("password", "password_set")}
        some.error("PUT", "/api/v1/settings/mqtt", 403, "not_allowed", body=dict(body, host="broker2.example"))
        some.error("POST", "/api/v1/settings/mqtt/test", 403, "not_allowed")
        some.error("POST", "/api/v1/settings/mqtt/rediscover", 403, "not_allowed")
        self.assertEqual(self.c.get("/api/v1/settings/mqtt"), before)
        self.assertEqual([a for a in self.c.get("/api/v1/audit?limit=200")["items"]
                          if a.get("target") == "settings:mqtt"], audit)
        s = some.get("/api/v1/settings/mqtt/status")
        self.assertIn("connected", s)
        self.assertIsNone(s["delivered"])
        # the admin of every car still has all three
        self.assertEqual(self.c.get("/api/v1/settings/mqtt")["version"], before["version"])
        self.assertIn("ok", self.c.json("POST", "/api/v1/settings/mqtt/test"))


class WatchIntegrations(ServerCase):
    server_args = {"role": "watch"}

    def test_watch(self):
        self.c.error("GET", "/api/v1/settings/mqtt", 403, "not_allowed")
        self.c.error("PUT", "/api/v1/settings/mqtt", 403, "not_allowed", body={})
        self.c.error("POST", "/api/v1/settings/mqtt/test", 403, "not_allowed")
        self.c.error("POST", "/api/v1/settings/mqtt/rediscover", 403, "not_allowed")
        self.c.error("GET", "/api/v1/network", 403, "not_allowed")
        self.c.error("POST", "/api/v1/network/certificate", 403, "not_allowed", body={"password": "sentry-mate-dev"})
        self.assertIn("connected", self.c.get("/api/v1/settings/mqtt/status"))
        p = self.c.get("/api/v1/settings/mqtt/preview")
        self.assertEqual(p["car"], "c1")
        self.c.error("GET", "/api/v1/settings/mqtt/preview?car=c2", 404, "no_such_car")


API_TOPICS = ["version", "update_available", "update_version", "update_download", "locked", "windows_open",
              "window_driver_front", "window_passenger_front", "window_driver_rear", "window_passenger_rear",
              "sunroof_state", "sunroof_open", "scheduled_charge_start", "scheduled_departure", "route_destination",
              "route_distance", "route_minutes", "route_traffic_delay"]


class OffCanTopics(ServerCase):
    """The topics an API input gives: where each value came from, stale ones published empty, the car's inputs,
    and a Home Assistant entity for each."""

    def preview(self, car):
        p = self.c.get(f"/api/v1/settings/mqtt/preview?car={car}")
        ns = self.c.get("/api/v1/settings/mqtt")["namespace"]
        return p, {m["topic"][len(f"{ns}/cars/{car}/"):]: m["payload"] for m in p["messages"]
                   if m["topic"].startswith(f"{ns}/cars/{car}/")}

    def test_tesla_api_car(self):
        p, t = self.preview("c1")
        self.assertEqual([i["kind"] for i in p["inputs"]], ["smo", "tesla_api"])
        self.assertTrue(all(set(i) == {"kind", "label"} for i in p["inputs"]))
        self.assertEqual(t["locked"], "false")
        self.assertEqual(t["update_available"], "true")
        self.assertEqual(t["update_version"], "2026.38.4")
        self.assertEqual(t["update_download"], "64")
        self.assertRegex(t["scheduled_charge_start"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\+00:00$")
        self.assertIn("route_destination", t)
        self.assertNotIn("sunroof_state", t)  # no input gives it: not published
        self.assertNotIn("sunroof_state", p["sources"])
        s = p["sources"]["locked"]
        self.assertEqual(set(s), {"kind", "label", "at_ms", "stale"})
        self.assertEqual((s["kind"], s["label"], s["stale"]), ("tesla_api", "Data from the Tesla API", False))
        self.assertTrue(set(p["sources"]) <= set(API_TOPICS) | {"installing"})
        self.assertIn("since", t)
        self.assertEqual(t["trim"], "Long Range AWD")
        self.assertNotIn("vin", t)

    def test_stale_is_published_empty(self):
        p, t = self.preview("c2")
        self.assertEqual(t["scheduled_departure"], "")
        self.assertTrue(p["sources"]["scheduled_departure"]["stale"])
        self.assertIn(t["sunroof_state"], ("vent", "closed"))
        self.assertNotIn("update_version", t)

    def test_teslafi_car(self):
        p, t = self.preview("c3")
        self.assertIn({"kind": "teslafi_api", "label": "Data from TeslaFi"}, p["inputs"])
        self.assertEqual(p["sources"]["window_driver_rear"]["kind"], "teslafi_api")
        self.assertEqual(t["windows_open"], "false")

    def test_smo_only_car(self):
        p, t = self.preview("c0")
        self.assertEqual([i["kind"] for i in p["inputs"]], ["smo"])
        self.assertEqual(p["sources"], {})
        for k in API_TOPICS:
            if k == "route_destination":
                # where the car is going is location: published empty (cleared) while location publishing is off
                self.assertEqual(t[k], "")
            else:
                self.assertNotIn(k, t)

    def _location_off(self):
        cur = self.c.get("/api/v1/settings/mqtt")
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        body["publish_location"] = False
        self.c.json("PUT", "/api/v1/settings/mqtt", body)

    def test_route_destination_and_tyres(self):
        _, t = self.preview("c1")
        self.assertEqual(t["route_destination"], "", "location publishing is off: cleared")
        cur = self.c.get("/api/v1/settings/mqtt")
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        body["publish_location"] = True
        self.c.json("PUT", "/api/v1/settings/mqtt", body)
        self.addCleanup(self._location_off)
        _, t = self.preview("c1")
        self.assertNotEqual(t["route_destination"], "")
        _, t = self.preview("c0")
        self.assertNotIn("route_destination", t, "no input gives it: not published")
        # c2's tyre sensors are not mapped to the wheels: no corner is published for it
        _, t = self.preview("c2")
        for k in ("tire_pressure_fl", "tire_pressure_fr", "tire_pressure_rl", "tire_pressure_rr"):
            self.assertNotIn(k, t)
        _, t = self.preview("c1")
        self.assertIn("tire_pressure_fl", t)

    def test_home_assistant_entities(self):
        cur = self.c.get("/api/v1/settings/mqtt")
        body = {k: v for k, v in cur.items() if k not in ("password", "password_set")}
        body["ha_discovery"] = dict(cur["ha_discovery"], enabled=True)
        self.c.json("PUT", "/api/v1/settings/mqtt", body)
        p, _ = self.preview("c1")
        ents = {e["state_topic"].rsplit("/", 1)[1]: e for e in p["ha_entities"]}
        for k in API_TOPICS + ["since", "trim"]:
            self.assertIn(k, ents)
        self.assertIn("/binary_sensor/", ents["locked"]["config_topic"])
        self.assertEqual(ents["locked"]["device_class"], "lock")
        self.assertEqual(ents["window_driver_front"]["device_class"], "window")
        self.assertIn("/sensor/", ents["scheduled_departure"]["config_topic"])
        self.assertEqual(ents["scheduled_departure"]["device_class"], "timestamp")
        self.assertEqual(ents["update_download"]["unit"], "%")
        self.assertIn(ents["route_distance"]["unit"], ("km", "mi"))


class BrokerWithCarLink(ServerCase):
    """The login car control made (`--carlink-login`): listed, read-only here, never Sentry USB's reader to paste."""

    B = "/api/v1/integrations/mqtt-broker"
    PW = {"confirm_password": "sentry-mate-dev"}
    server_args = {"carlink_login": True}

    def test_a_car_control_login_is_listed_and_not_changed_here(self):
        b = self.c.get(self.B)
        link = next(l for l in b["logins"] if l["kind"] == "carlink")
        bridge = next(l for l in b["logins"] if l["access"] == "bridge")
        self.assertEqual((link["car"], link["access"], link["prefix"], link["read"]), ("c1", "carlink", None, []))
        self.assertRegex(link["username"], r"^carlink-c1-[0-9a-f]{8}$")
        self.assertEqual((bridge["kind"], bridge["car"]), (None, None))
        self.assertIsNone(b["paste"]["sentry_usb"]["username"])
        self.assertIn(link["id"], [c["login"] for c in b["status"]["clients"]])
        self.c.error("POST", f"{self.B}/logins/{link['id']}/password", 409, "car_control_login", body=self.PW)
        self.c.error("DELETE", f"{self.B}/logins/{link['id']}", 409, "car_control_login", body=self.PW)
        for body in ({"access": "bridge", "prefix": "sentrymate-cmd"}, {"access": "bridge", "prefix": "sentrymate-cmd/c1"},
                     {"access": "read", "read": ["sentrymate", "sentrymate-cmd/c1"]}):
            self.c.error("POST", self.B + "/logins", 422, "invalid", body=dict(self.PW, name="Other", **body))
        self.c.error("PUT", self.B, 422, "invalid", body=dict(
            self.PW, version=b["version"], topics={"cars": [{"car": "c1", "prefix": "sentrymate-cmd/c1"}]}))
        self.assertEqual(self.c.get(self.B)["logins"], b["logins"])


class CarControlPairing(ServerCase):
    """Pairing a car with its Sentry USB: nothing kept before, the steps in order, the password at each change (the
    password alone to unpair), one not finished in 30 minutes gone, and a server without its command key."""

    P = "/api/v1/cars/c2/control/pairing"
    PW = {"confirm_password": "sentry-mate-dev"}
    KEY = "spk1:PUAXw-hDiVqStwqnTRt-vJyYLM8uxJaMwM1V8Sr0Zgw"
    PRINT = "JZGG-N4R5-6OHJ-RESL-KJIS-Y4EW-5KRL-YHMU"
    VIN = "5YJ3E1EA0NF000001"
    server_args = {"carlink_login": True}

    def pin(self, login="x", **more):
        return dict(self.PW, pi_key=self.KEY, fingerprint_matches=True, login=login,
                    fingerprint=self.PRINT, **more)

    def start(self):
        return self.c.json("POST", self.P, dict(self.PW, vin=self.VIN), expect=201)

    def test_pairing(self):
        c1 = self.c.get("/api/v1/cars/c1/control/pairing")
        self.assertEqual((c1["state"], c1["login"]["connected"]), ("verified", True))
        v = self.c.get(self.P)
        self.assertEqual((v["state"], v["sentry_mate"], v["pi"], v["started"]), ("unpaired", None, None, None))
        self.c.error("PUT", self.P, 409, "pairing_not_started", body=self.pin())
        self.c.error("DELETE", self.P, 409, "not_paired", body=self.PW)
        self.c.error("POST", self.P, 422, "invalid", body=self.PW)
        self.c.error("POST", self.P, 422, "invalid", body=dict(self.PW, vin="7SAYGDEE0SF000001"))
        self.c.error("POST", self.P, 403, "password_needed", body={"vin": self.VIN})
        s = self.start()
        self.assertEqual(s["state"], "awaiting_pi_key")
        self.assertRegex(s["started"]["login"]["username"], r"^carlink-c2-[0-9a-f]{8}$")
        self.assertRegex(s["sentry_mate"]["fingerprint"], r"^([A-Z2-7]{4}-){7}[A-Z2-7]{4}$")
        self.assertRegex(s["broker"]["tls_pin"], r"^([0-9A-F]{2}:){31}[0-9A-F]{2}$")
        self.assertNotIn(s["password"], str(self.c.get(self.P)))
        r = self.c.json("POST", self.P + "/key", {"pi_key": self.KEY})
        for bad, reason in (("smk1:AAAA", "is_sm_key"), ("AAAA", "bad_prefix"), ("spk1:AAAA", "bad_length")):
            e, _ = self.c.error("POST", self.P + "/key", 422, "invalid", body={"pi_key": bad})
            self.assertEqual(e["reason"], reason)
        self.assertEqual(r["fingerprint"], self.PRINT)
        mine = s["started"]["login"]["username"]
        self.c.error("PUT", self.P, 422, "invalid", body=dict(self.pin(mine), fingerprint_matches=False))
        self.c.error("PUT", self.P, 422, "invalid", body=dict(self.pin(mine), fingerprint="another"))
        self.c.error("PUT", self.P, 409, "pairing_changed", body=self.pin("carlink-c2-00000000"))
        p = self.c.json("PUT", self.P, self.pin(mine))
        self.assertEqual((p["state"], p["pi"]["fingerprint"], p["started"]), ("pinned", r["fingerprint"], None))
        self.server.app.clock.advance(21_000)
        self.assertEqual(self.c.get(self.P)["state"], "verified")
        n = self.c.json("POST", self.P + "/password", self.PW)
        self.assertEqual(n["username"], p["login"]["username"])
        self.assertNotEqual(n["password"], s["password"])
        # restored without the command key
        from mockapi.resources import car_control
        car_control.needs_repair(self.server.app.store, "c2")
        v = self.c.get(self.P)
        self.assertEqual((v["state"], v["sentry_mate"], v["login"]["disabled"]), ("needs_repair", None, True))
        self.c.error("POST", self.P + "/password", 409, "needs_repair", body=self.PW)
        self.c.error("PUT", self.P, 409, "needs_repair", body=self.pin(replace=True))
        self.assertEqual(self.c.json("DELETE", self.P, self.PW), {"deleted": True})
        self.assertEqual(self.c.get(self.P)["state"], "unpaired")
        # the broker removed after it started: the login it made is gone
        gone = self.start()["started"]["login"]["username"]
        self.server.app.store.mqtt_broker["logins"] = [l for l in self.server.app.store.mqtt_broker["logins"]
                                                       if l["username"] != gone]
        self.c.error("PUT", self.P, 409, "login_removed", body=self.pin(gone))
        # one not finished
        self.start()
        self.server.app.clock.advance(31 * 60_000)
        self.assertEqual(self.c.get(self.P)["state"], "unpaired")
        links = [l for l in self.c.get("/api/v1/integrations/mqtt-broker")["logins"] if l["kind"] == "carlink"]
        self.assertEqual([l["car"] for l in links], ["c1"])


class BuiltInBroker(ServerCase):
    """The built-in MQTT broker: off and not set up at the start (nothing stored), turned on with the password, logins
    with a password shown once (never in a read), the prefix rules, Sentry Mate's CAN topics, the overview row, the
    network row and the audit log; admins who see every car only."""

    B = "/api/v1/integrations/mqtt-broker"
    PW = {"confirm_password": "sentry-mate-dev"}

    def test_1_off_until_turned_on(self):
        b = self.c.get(self.B)
        self.assertEqual((b["enabled"], b["set_up"], b["version"], b["logins"]), (False, False, 0, []))
        ids = [c["id"] for c in self.c.get("/api/v1/integrations/overview")["connections"]]
        self.assertNotIn("mqtt_broker", ids)
        self.assertNotIn("mqtt_broker", [r["purpose"] for r in self.c.get("/api/v1/network")["inbound"]])
        self.c.error("POST", self.B + "/logins", 409, "mqtt_broker_off",
                     body=dict(self.PW, name="CAN Bridge", access="bridge"))
        self.c.error("PUT", self.B, 403, "password_needed", body={"version": 0, "enabled": True})

    def test_2_logins_topics_and_removal(self):
        on = self.c.json("PUT", self.B, dict(self.PW, version=0, enabled=True))
        self.assertTrue(on["enabled"] and on["set_up"])
        self.assertTrue(on["paste"]["sentry_usb"]["url"].startswith("mqtts://"))
        self.assertTrue(on["paste"]["can_bridge"]["url"].startswith("ssl://"))
        # nothing chosen, no login: Sentry USB's prefix is Sentry Mate's own, as the server answers
        self.assertEqual(on["paste"]["sentry_usb"]["prefix"], "sentrymate")
        self.c.error("PUT", self.B, 409, "stale_version", body=dict(self.PW, version=0, enabled=True))
        r = self.c.json("POST", self.B + "/logins", dict(self.PW, name="CAN Bridge", access="bridge"), expect=201)
        pw = r["password"]
        self.assertTrue(pw.startswith("smq_"))
        self.assertEqual((r["login"]["username"], r["login"]["prefix"]), ("can-bridge", "canbridge"))
        e, _ = self.c.error("POST", self.B + "/logins", 422, "invalid",
                            body=dict(self.PW, name="Other", access="bridge", prefix="canbridge/x"))
        self.assertIn("prefix", e["fields"])
        self.c.error("POST", self.B + "/logins", 422, "invalid",
                     body=dict(self.PW, name="Other", access="bridge", prefix="sentrymate"))
        usb = self.c.json("POST", self.B + "/logins", dict(self.PW, name="Sentry USB", access="read"), expect=201)["login"]
        self.assertEqual(usb["read"], ["sentrymate"])
        b = self.c.get(self.B)
        self.assertNotIn(pw, str(b))
        self.assertEqual(b["paste"]["can_bridge"]["username"], "can-bridge")
        self.assertEqual(b["paste"]["sentry_usb"]["username"], "sentry-usb")
        # the CAN topics of a car: its prefix from its name, kept
        t = self.c.json("PUT", self.B, dict(self.PW, version=b["version"],
                                            topics={"enabled": True, "cars": [{"car": "c1"}]}))
        prefix = t["topics"]["cars"][0]["prefix"]
        self.assertTrue(prefix.startswith("sentrymate/"), prefix)
        # any prefix of one's own, none overlapping another car's or a bridge's, never sentrymate itself
        for cars in ([{"car": "c1", "prefix": "sentrymate"}], [{"car": "c1", "prefix": ""}],
                     [{"car": "c1", "prefix": "canbridge/x"}], [{"car": "c1", "prefix": "a//b"}], [{"car": "c1", "prefix": "$SYS/x"}],
                     [{"car": "c1", "prefix": "garage"}, {"car": "c2", "prefix": "garage/blue"}]):
            e, _ = self.c.error("PUT", self.B, 422, "invalid", body=dict(self.PW, version=t["version"],
                                                                          topics={"cars": cars}))
            self.assertIn("topics.cars", e["fields"])
        t = self.c.json("PUT", self.B, dict(self.PW, version=t["version"],
                                            topics={"cars": [{"car": "c1", "prefix": "garage/red"}, {"car": "c2"}]}))
        got = {c["car"]: c["prefix"] for c in t["topics"]["cars"]}
        self.assertEqual(got["c1"], "garage/red")
        self.assertTrue(got["c2"].startswith("sentrymate/"), got)
        for bad in ("garage", "garage/red/x", got["c2"]):
            e, _ = self.c.error("POST", self.B + "/logins", 422, "invalid",
                                body=dict(self.PW, name="Other", access="bridge", prefix=bad))
            self.assertIn("prefix", e["fields"])
        # a reader of one car's prefix only; Sentry USB's paste stays a prefix its reader (the first, of sentrymate) may read
        self.c.json("POST", self.B + "/logins", dict(self.PW, name="Red reader", access="read", read=["garage/red"]),
                    expect=201)
        self.assertEqual(self.c.get(self.B)["paste"]["sentry_usb"]["prefix"], got["c2"])
        # a reader kept to one car's prefix under sentrymate/ is never handed a new car by default: c2 taken out and
        # added again steps around the prefix that reader lists
        self.c.json("POST", self.B + "/logins", dict(self.PW, name="Blue reader", access="read", read=[got["c2"]]),
                    expect=201)
        v = self.c.get(self.B)["version"]
        v = self.c.json("PUT", self.B, dict(self.PW, version=v, topics={"cars": [{"car": "c1"}]}))["version"]
        again = self.c.json("PUT", self.B, dict(self.PW, version=v, topics={"cars": [{"car": "c1"}, {"car": "c2"}]}))
        c2 = next(c["prefix"] for c in again["topics"]["cars"] if c["car"] == "c2")
        self.assertTrue(c2.startswith("sentrymate/") and c2 != got["c2"] and not c2.startswith(got["c2"] + "/"), c2)
        # rows elsewhere
        row = next(c for c in self.c.get("/api/v1/integrations/overview")["connections"] if c["id"] == "mqtt_broker")
        self.assertEqual(row["kind"], "mqtt_broker")
        inbound = [r for r in self.c.get("/api/v1/network")["inbound"] if r["purpose"] == "mqtt_broker"]
        self.assertEqual(inbound, [{"purpose": "mqtt_broker", "port": 443, "tls": True, "enabled": True}])
        feed = self.c.get("/api/v1/integrations/connections/mqtt_broker/feed?limit=5")
        self.assertTrue(feed["items"])
        self.assertNotIn("smq_", str(feed))
        # a new password, a removed login, then everything removed
        r2 = self.c.json("POST", f"{self.B}/logins/{usb['id']}/password", self.PW)
        self.assertNotEqual(r2["password"], pw)
        self.assertEqual(self.c.json("DELETE", f"{self.B}/logins/{usb['id']}", self.PW), {"deleted": True})
        self.c.error("DELETE", f"{self.B}/logins/{usb['id']}", 404, "no_such_login", body=self.PW)
        self.assertEqual(self.c.json("DELETE", self.B, self.PW), {"deleted": True})
        self.assertFalse(self.c.get(self.B)["set_up"])
        actions = [a["action"] for a in self.c.get("/api/v1/audit?limit=200")["items"]]
        for a in ("mqtt-broker-enabled", "mqtt-broker-login-added", "mqtt-broker-changed", "mqtt-broker-login-reset",
                  "mqtt-broker-login-removed", "mqtt-broker-disabled"):
            self.assertIn(a, actions)
        self.assertNotIn(pw, str(self.c.get("/api/v1/audit?limit=200")))

    def test_3_only_an_admin_of_every_car(self):
        some = self.limited_admin(name="broker-fleet", cars=("c1",))
        some.error("GET", self.B, 403, "not_allowed")
        some.error("PUT", self.B, 403, "not_allowed", body=dict(self.PW, version=0, enabled=True))
        self.assertFalse(self.c.get(self.B)["set_up"])
