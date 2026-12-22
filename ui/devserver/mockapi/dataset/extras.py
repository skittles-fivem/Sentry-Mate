"""Seeds for what the owner can change outside the car data: notices, server and MQTT settings,
import jobs and storage figures. The Store copies these in (store.notices, store.server_settings,
store.mqtt, store.imports, store.storage).
"""

from __future__ import annotations

from ..util import DAY, HOUR, MIN


def notices(now):
    return [
        {"code": "certificate_expiring", "level": "warning",
         "message": "The HTTPS certificate expires in 12 days.", "since_ms": now - 18 * DAY,
         "fix_link": "/settings/server", "expires_ms": now + 12 * DAY},
        {"code": "recovery_key_unsaved", "level": "info",
         "message": "Save the vault recovery key file somewhere safe.", "since_ms": now - 30 * DAY,
         "fix_link": "/settings/server"},
    ]


def server_settings(now):
    return {
        "version": 1,
        "units": {"distance": "km", "temperature": "c", "pressure": "bar"},
        "range": "car",
        "car_order": [],
        "geocode": {"mode": "offline", "dataset": "made-up offline set", "url": None, "language": "en",
                    "rounding_m": 10},
        "tiles": {"mode": "online", "online_url": "https://tile.openstreetmap.org/{z}/{x}/{y}.png",
                  "attribution": "© OpenStreetMap contributors", "max_zoom": 19, "offline_file": None,
                  # never picked by an admin: the default preset (the OpenStreetMap street map) applies
                  "preset": None, "labels": True, "styles": ["osm", "satellite"]},
        "release_check": {"enabled": False},
        "outside_links": {"maps": False, "release_notes": False},
        "outbound": {"proxy": None},
        # the reverse proxies whose X-Forwarded-For is believed (the dev server only keeps the list)
        "trusted_proxies": [],
        "host_names": ["sentry-mate.local"],
        # a new certificate leaves the names of the home network out unless this is on
        "cert_private_names": False,
        # the zone new cars start in (set from the first admin's browser at set-up)
        "default_time_zone": "America/Chicago",
        # an import fills what live history lacks (a car's own `import_gap_fill` wins)
        "import_gap_fill": {"enabled": True},
        # a new server version that decodes stored logs differently fully rebuilds the cars made with the old one
        "full_rebuild": {"auto": True},
        # CAN logs older than `days` are trimmed to the messages Sentry Mate can identify: gone for good, so off
        "can_trim": {"enabled": False, "days": 30},
    }


def mqtt(now):
    return {
        "version": 1, "enabled": True, "host": "broker.local", "port": 8883, "username": "sentry-mate",
        "password_set": True, "tls": True, "pin_sha256": None, "namespace": "sentrymate", "publish_location": False,
        "ha_discovery": {"enabled": True, "prefix": "homeassistant", "url": None}, "no_place_text": "away",
        "cars": None,
        "status": {"connected": True, "delivered": 18_442, "waiting": 0, "dropped": 3, "last_error": None,
                   "last_error_ms": None},
    }


def imported_history(h):
    """What c3's imported TeslaMate history holds (the made-up backup's first car is exactly that)."""
    if h is None:
        return None
    tm = [x for x in h.segs + h.shadow if x.source == "teslamate" and getattr(x, "site", None) != "teslafi"]
    if not tm:
        return None
    drives = sum(1 for x in tm if x.kind == "drive")
    return {"drives": drives, "charges": sum(1 for x in tm if x.kind == "charge"),
            "updates": sum(1 for x in tm if x.kind == "update"),
            "positions": sum(max(1, (x.end - x.start) // 1000) for x in tm if x.kind == "drive"),
            "first_ms": min(x.start for x in tm), "last_ms": max(x.end for x in tm)}


def backup_cars(now, h):
    """The cars in the made-up TeslaMate backup: Atlas (c3 here) and an old car that is not here."""
    tm = imported_history(h) or {"drives": 1188, "charges": 224, "updates": 4, "positions": 2_410_000,
                                 "first_ms": now - 900 * DAY, "last_ms": now - 393 * DAY}
    return [
        {"tm_car": 1, "name": "Atlas", "vin_prefix": "5YJSA1E20HF", "drives": tm["drives"], "charges": tm["charges"],
         "updates": tm["updates"], "positions": tm["positions"], "first_ms": tm["first_ms"], "last_ms": tm["last_ms"]},
        {"tm_car": 2, "name": "Old Roadster", "vin_prefix": "5YJRE1A10BF", "drives": 312, "charges": 61, "updates": 3,
         "positions": 640_000, "first_ms": now - 1500 * DAY, "last_ms": now - 1100 * DAY},
    ]


def _car_tables(c):
    """Rows one backup car brings, per table: (read, skipped by reason, cleared values by column)."""
    d, ch = c["drives"], c["charges"]
    return {
        "cars": (1, {}, {}),
        "drives": (d + d // 150, {"duplicate": d // 150}, {}),
        "charging_processes": (ch + ch // 110, {"no_energy": ch // 110}, {"cost": 1 if ch else 0}),
        "positions": (c["positions"] + d // 2, {"no_position": d // 2}, {"elevation": d // 30}),
        "updates": (c["updates"], {}, {}),
    }


def _closed_at_last(c):
    """Open rows TeslaMate never ended that one backup car brings, per table: imported ending at their last
    reading (counted in read and imported, not skipped)."""
    return {"charging_processes": c["charges"] // 100}


def import_report(cars, imported, tables_in_file=("cars", "drives", "charging_processes", "positions", "updates")):
    """The report of an import of `cars`. A car left out is not in it at all (not in `cars`, not in the counts).
    Each table's figures are the sum of its cars'; a table the backup does not have (here `geofences`, which the
    made-up backups lack) has null counts, never 0. Each car carries its own read, imported and skipped counts."""
    use = [c for c in cars if c["match"] != "leave_out"]
    tables = {name: ({"read": 0, "imported": 0, "skipped": {}, "bad_values": {}, "closed_at_last_reading": 0}
                     if name in tables_in_file else {"read": None, "imported": None, "skipped": {}, "bad_values": {}})
              for name in ("cars", "drives", "charging_processes", "positions", "updates", "geofences")}
    per_car = {}
    for c in use:
        own = {"read": 0, "imported": 0, "skipped": {}}
        for name, (read, skipped, bad) in _car_tables(c).items():
            if name not in tables_in_file:
                continue
            t, sk = tables[name], sum(skipped.values())
            t["read"] += read
            t["imported"] += (read - sk) if imported else 0
            own["read"] += read
            own["imported"] += (read - sk) if imported else 0
            for k, v in skipped.items():
                if v:
                    t["skipped"][k] = t["skipped"].get(k, 0) + v
                    own["skipped"][k] = own["skipped"].get(k, 0) + v
            for k, v in bad.items():
                if v:
                    t["bad_values"][k] = t["bad_values"].get(k, 0) + v
            t["closed_at_last_reading"] += _closed_at_last(c).get(name, 0)
        per_car[c["tm_car"]] = own
    firsts = [c["first_ms"] for c in use if c.get("first_ms") is not None]
    lasts = [c["last_ms"] for c in use if c.get("last_ms") is not None]
    return {"tables": tables,
            "span": {"from_ms": min(firsts) if firsts else None, "to_ms": max(lasts) if lasts else None},
            "cars": [dict({"tm_car": c["tm_car"], "name": c["name"], "match": c["match"], "drives": c["drives"],
                           "charges": c["charges"]}, **per_car[c["tm_car"]]) for c in use],
            "imported": imported}


# The made-up TeslaFi file (mockapi/data/TeslaFi32023.csv): one day of a car no car here is, "Blue Whale" (a
# made-up VIN, positions in the open ocean), polled once a minute awake and every 30 minutes asleep.
TESLAFI_DAY = {"rows": 259, "drives": 2, "charges": 2, "states": 3, "updates": 0, "positions": 259,
               "charge_points": 120, "first_ms": 1_677_888_000_000, "last_ms": 1_677_972_600_000}


def teslafi_cars():
    d = TESLAFI_DAY
    return [{"tm_car": 1, "name": "Blue Whale", "vin_prefix": "5YJ3E1EA4PF", "drives": d["drives"],
             "charges": d["charges"], "first_ms": d["first_ms"], "last_ms": d["last_ms"]}]


def teslafi_report(cars, imported, settings, again=False, read_again=False, read_in=None, uploads=None):
    """A TeslaFi file's report as the server writes it (`engine::query::imports::teslafi_report_json`): files, rows
    read, used and skipped with why, what was found (stored once `imported`), the cars, the span, the units and
    the time zone the file was read in. `again`: the same file a second time (every row already imported);
    `read_again`: the same file in another time zone or other units than `read_in` (zone, distance, temperature),
    its earlier rows replaced. `uploads`: the uploaded files (`[{ name, compression }]`) when there were several:
    each is the made-up day once, and `report.uploads` lists them. A car left out is not in the report: not in
    `cars`, and its rows not in the counts."""
    n = len(uploads) if uploads and len(uploads) > 1 else 1
    use = [c for c in cars if c["match"] != "leave_out"]
    d = {k: (v * n if isinstance(v, int) and k not in ("first_ms", "last_ms") else v) for k, v in TESLAFI_DAY.items()}
    read = d["rows"] if use else 0
    used = 0 if again else read
    skipped = {"already_imported": read} if again and read else {}
    found = {k: (0 if used == 0 else d[k]) for k in ("drives", "charges", "states", "updates", "positions",
                                                      "charge_points")}
    found["replaced"] = 0
    found["read_again"] = 1 if read_again and used else 0
    warnings = []
    if found["read_again"]:
        how = f"in {read_in[0]}" if read_in and read_in[0] != (settings.get("time_zone") or "UTC") else "in other units"
        warnings.append(f"months imported before {how} were read again: what they stored was replaced (read the "
                        "months next to them again too, so a drive or charge over their edges is whole)")

    def table(read, n):
        return {"read": read, "imported": n if imported else 0, "found": n, "skipped": skipped if read else {}}
    one = TESLAFI_DAY["rows"] if use else 0
    up = None if n == 1 else [
        {"name": u["name"], "compression": u.get("compression") or "plain", "packed_bytes": 73_610,
         "unpacked_bytes": 73_610, "files": 1, "files_skipped": {}, "rows_read": one,
         "rows_used": 0 if again else one, "rows_skipped": one if again else 0} for u in uploads]

    units = {"distance": settings.get("distance_unit") or "mi",
             "distance_from": "setting" if settings.get("distance_unit") else "detected",
             "temperature": settings.get("temperature_unit") or "c",
             "temperature_from": "setting" if settings.get("temperature_unit") else "detected"}
    tz = settings.get("time_zone")
    return {
        "kind": "teslafi", "imported": imported, "files": n, "files_skipped": {},
        "rows": {"read": read, "used": used, "skipped": skipped, "bad_values": {}, "windows_1252": 0},
        "found": found,
        "tables": {"positions": table(read, found["positions"]), "drives": table(0, found["drives"]),
                   "charging_processes": table(0, found["charges"]), "states": table(0, found["states"]),
                   "updates": table(0, found["updates"])},
        "span": {"from_ms": d["first_ms"] if used else None, "to_ms": d["last_ms"] if used else None},
        "cars": [{"tm_car": str(c["tm_car"]), "name": c["name"], "vin_prefix": c["vin_prefix"], "match": c["match"],
                  "drives": found["drives"], "charges": found["charges"], "first_ms": c["first_ms"],
                  "last_ms": c["last_ms"],
                  "rows": d["rows"],
                  # the car's own figures per table (one made-up car: the report's)
                  "tables": {"positions": table(read, found["positions"]), "drives": table(0, found["drives"]),
                             "charging_processes": table(0, found["charges"]), "states": table(0, found["states"]),
                             "updates": table(0, found["updates"])}} for c in use],
        "cars_count": len(use), "cars_left_out": len(cars) - len(use),
        "units": units,
        "time_zone": {"name": tz or "UTC", "from": "setting" if tz else "default", "asked": True,
                      "dst_repeated_rows": 0},
        "compression": "plain", "packed_bytes": 73_610 * n, "unpacked_bytes": 73_610 * n, "missing_columns": [],
        "unknown_columns": 3, "warnings": warnings,
        **({"uploads": up} if up else {}),
    }


def imports(now, h=None):
    """The import that brought c3's history in (done), with a report that matches what c3 holds."""
    if imported_history(h) is None:  # no c3 (a smaller fleet): nothing was imported
        return {}
    cars = [dict(backup_cars(now, h)[0], match="c3")]
    t0 = cars[0]["last_ms"] + 2 * DAY
    return {
        "im1": {"id": "im1", "name": "teslamate-backup-atlas.sql.xz", "compression": "xz", "kind": "teslamate",
                "status": "done", "pass": 2,
                "bytes_read": 412_000_000, "bytes_total": 412_000_000, "uploaded_bytes": 412_000_000,
                "started_ms": t0, "checked_ms": t0 + 9 * MIN, "finished_ms": t0 + 40 * MIN, "error": None,
                "currency": "USD",
                "cars": cars, "report": import_report(cars, imported=True)},
    }


# the server's own words for a CAN import stopped by its watchdog (`crates/web/src/resources/imports.rs`)
STALLED_MESSAGE = ("The import did not move on for over 20 minutes (it was waiting for engine), so it was stopped. The "
                   "logs it stored are kept: start a new import of the same file to import the rest.")
# and for one it could not start again after a restart (`restart_failed`; the cause made up)
RESUME_FAILED_MESSAGE = ("The server stopped during this import and could not start it again (No space left on device "
                         "(os error 28)). What it stored is kept: start a new import of the same file.")


def _can_job(jid, name, status, t0, took_ms, **more):
    size = 590_000_000
    job = {"id": jid, "name": name, "compression": "zip", "kind": "sentry_manager_can", "status": status, "pass": 2,
           "bytes_read": size, "bytes_total": size, "uploaded_bytes": size, "started_ms": t0,
           "checked_ms": t0 + 2 * MIN, "finished_ms": t0 + took_ms if took_ms else None, "error": None,
           "cars": [], "report": None, "resumes": 0, "_seeded": True}
    job.update(more)
    return job


def can_imports(before_ms):
    """Three CAN exports imported before `before_ms` (their reports are made on the first read): one that a restart cut
    off and that went on by itself to the end (`resumes` 1), one that the watchdog stopped as stuck while it waited
    for the engine (`stalled`), and one a restart cut off that the server could not start again (`resume_failed`: the
    server counts the try in `resumes` before it makes it). Made-up names and figures."""
    t1, t2, t3 = before_ms - 6 * DAY, before_ms - 3 * DAY, before_ms - 1 * DAY
    return {
        "im5": _can_job("im5", "can-export-atlas-2026-08.zip", "done", t1, 95 * MIN, resumes=1),
        "im6": _can_job("im6", "can-export-atlas-2026-09.zip", "failed", t2, 64 * MIN,
                        error={"code": "stalled", "message": STALLED_MESSAGE}),
        "im8": _can_job("im8", "can-export-atlas-2026-10.zip", "failed", t3, 41 * MIN, resumes=1,
                        error={"code": "resume_failed", "message": RESUME_FAILED_MESSAGE}),
    }


def can_import_running(now):
    """A CAN export's import under way (`--can-import running`): a restart cut it off once and it went on by itself;
    it waits now for the engine to work through what it has, 812 logs stored, last moved on 40 s ago. It never ends."""
    t0 = now - 25 * MIN
    job = _can_job("im7", "can-export-atlas-2026-11.zip", "importing", t0, None, resumes=1,
                   phase="waiting_for_engine", progress_ms=now - 40_000, logs_stored=812, logs_pending=None,
                   _held=True)
    job["bytes_read"] = int(job["bytes_total"] * 0.55)
    return {"im7": job}


def teslafi_rehomed(now):
    """A TeslaFi import an older server matched by the old rule (rows without a VIN went to the one car with a VIN):
    older than the TeslaMate import (so the page shows that one first). The check of its kept files moved a sold car's rows off Comet (c1) to Maple (c2), the car of their name whose
    odometer they carry on, and left a second car's rows waiting for a car. Made-up names and figures."""
    t0 = now - 500 * DAY
    cars = [
        {"tm_car": 1, "name": "Comet", "vin_prefix": "7SAYGDEE0SF", "drives": 214, "charges": 61, "first_ms": t0 - 80 * DAY,
         "last_ms": t0 - 2 * DAY, "match": "c1", "needs_car": False, "rows": 48_200, "odometer_km": None},
        {"tm_car": 4, "name": "Grey Seal", "vin_prefix": None, "drives": 4, "charges": 1, "first_ms": t0 - 120 * DAY,
         "last_ms": t0 - 117 * DAY, "match": "needs_car", "needs_car": True, "rows": 620,
         "odometer_km": [145_610, 145_790]},
    ]
    moves = [{"kind": "rehomed", "at_ms": now - 2 * HOUR, "from_car": "c1", "from_name": "Comet", "to_car": "c2",
              "to_name": "Maple", "hold": None, "rows": 1_840, "drives": 11, "charges": 3, "owner_entries": 1,
              "first_ms": t0 - 110 * DAY, "last_ms": t0 - 96 * DAY},
             {"kind": "rehomed", "at_ms": now - 2 * HOUR, "from_car": "c1", "from_name": "Comet", "to_car": None,
              "to_name": None, "hold": "h1", "rows": 620, "drives": 4, "charges": 1, "owner_entries": 0,
              "first_ms": t0 - 120 * DAY, "last_ms": t0 - 117 * DAY}]
    hold = {"hold": "h1", "import": "im2", "tm_car": "4", "name": "Grey Seal", "source": "teslafi", "status": "waiting",
            "why": "no_vin", "from_car": "c1", "to_car": None, "rows": 620, "drives": 4, "charges": 1,
            "first_ms": t0 - 120 * DAY, "last_ms": t0 - 117 * DAY, "odometer_km": [145_610, 145_790]}
    job = {"id": "im2", "name": "TeslaFi-2025.zip", "compression": "zip", "kind": "teslafi", "status": "done",
           "pass": 2, "bytes_read": 21_400_000, "bytes_total": 21_400_000, "uploaded_bytes": 21_400_000,
           "started_ms": t0, "checked_ms": t0 + 3 * MIN, "finished_ms": t0 + 9 * MIN, "error": None,
           "cars": cars, "moves": moves, "_seeded": True,
           "report": {"kind": "teslafi", "imported": True, "files": 4, "files_skipped": {},
                      "rows": {"read": 48_820, "used": 48_820, "skipped": {}, "bad_values": {}, "windows_1252": 0},
                      "found": {"drives": 218, "charges": 62, "states": 410, "updates": 2, "positions": 48_820,
                                "charge_points": 9_100, "replaced": 0, "read_again": 0},
                      "tables": {}, "span": {"from_ms": t0 - 120 * DAY, "to_ms": t0 - 2 * DAY},
                      "cars": [], "cars_count": 2, "cars_left_out": 0,
                      "units": {"distance": "mi", "distance_from": "detected", "temperature": "c",
                                "temperature_from": "detected"},
                      "time_zone": {"name": "UTC", "from": "car", "asked": True, "dst_repeated_rows": 0},
                      "compression": "zip", "packed_bytes": 21_400_000, "unpacked_bytes": 88_000_000,
                      "missing_columns": [], "unknown_columns": 3, "warnings": []}}
    return job, {"h1": hold}


def teslafi_needs_car(before_ms, before_odo_km):
    """Two TeslaFi imports whose rows came without a VIN and carry on from no car of their files: 47 lots of one day
    each (40 in the first file, 7 in the second), "No name", that wait for a car. Their odometer climbs day by day up
    to just under `before_odo_km`, the reading of a car's first own drive at `before_ms` (Maple's), so they fit that
    car's history and the page suggests it. Made-up names and figures."""
    files = [("im3", "TeslaFiData-2025-01-to-2025-07.csv.gz", 40, 844), ("im4", "TeslaFiData-2025-07-to-2025-08.csv.gz", 7, 93)]
    total = sum(f[2] for f in files)
    last_day = before_ms - 2 * DAY
    odo_last = before_odo_km - 60
    odo_first = odo_last - 11_300
    jobs, holds, n = {}, {}, 0
    for jid, name, lots, rows in files:
        per = [rows // lots + (1 if i < rows % lots else 0) for i in range(lots)]
        mine = []
        for i in range(lots):
            k = n + i
            day = last_day - (total - 1 - k) * 5 * DAY + 9 * HOUR
            o0 = odo_first + (odo_last - odo_first) * k / (total - 1)
            span = 4 + (k * 7) % 23
            hid = f"h{k + 2}"
            hold = {"hold": hid, "import": jid, "tm_car": None, "name": None, "source": "teslafi", "status": "waiting",
                    "why": "no_vin", "from_car": None, "to_car": None, "rows": per[i], "drives": 1 + k % 3,
                    "charges": k % 2, "first_ms": day, "last_ms": day + 2 * HOUR + (k % 5) * 20 * MIN,
                    "odometer_km": [round(o0), round(o0 + span)]}
            holds[hid] = hold
            mine.append(hold)
        n += lots
        t0 = last_day + 30 * DAY + n * HOUR
        jobs[jid] = {"id": jid, "name": name, "compression": "gzip", "kind": "teslafi", "status": "done", "pass": 2,
                     "bytes_read": 1_900_000 + rows * 900, "bytes_total": 1_900_000 + rows * 900,
                     "uploaded_bytes": 1_900_000 + rows * 900, "started_ms": t0, "checked_ms": t0 + MIN,
                     "finished_ms": t0 + 3 * MIN, "error": None, "cars": [], "moves": [], "_seeded": True,
                     "report": {"kind": "teslafi", "imported": True, "files": 1, "files_skipped": {},
                                "rows": {"read": rows, "used": rows, "skipped": {}, "bad_values": {}, "windows_1252": 0},
                                "found": {"drives": sum(h["drives"] for h in mine), "charges": sum(h["charges"] for h in mine),
                                          "states": lots, "updates": 0, "positions": rows, "charge_points": 0,
                                          "replaced": 0, "read_again": 0},
                                "tables": {}, "span": {"from_ms": mine[0]["first_ms"], "to_ms": mine[-1]["last_ms"]},
                                "cars": [], "cars_count": 1, "cars_left_out": 0,
                                "units": {"distance": "mi", "distance_from": "detected", "temperature": "c",
                                          "temperature_from": "detected"},
                                "time_zone": {"name": "UTC", "from": "default", "asked": True, "dst_repeated_rows": 0},
                                "compression": "gzip", "packed_bytes": 1_900_000 + rows * 900,
                                "unpacked_bytes": 9_000_000 + rows * 4000, "missing_columns": [], "unknown_columns": 3,
                                "warnings": []}}
    return jobs, holds


STRAY_DAYS = 30
# the days (counted from the first) of rows with only a charge: they carry no odometer, so no car is suggested
STRAY_NO_ODOMETER = (9, 17, 24)


def strays_moved_off(car, before_ms, before_odo_km, first_id):
    """Rows an older server moved off `car` because their odometer reads above the car's own later drives (the
    one-time pass over imported drives): no import, one lot a day for 30 days in a row, each day's odometer carrying
    on from the day before, up to some 3,000 km under `before_odo_km` (read at `before_ms`), so most fit `car`'s history
    one by one. Three days are a charge alone, with no odometer, and fit no car. Made-up figures."""
    last_day = before_ms - 8 * DAY
    odo = before_odo_km - 3000 - sum(25 + (k * 13) % 26 for k in range(STRAY_DAYS))
    holds = {}
    for k in range(STRAY_DAYS):
        hid = f"h{first_id + k}"
        day = last_day - (STRAY_DAYS - 1 - k) * DAY + 7 * HOUR + (k % 4) * 25 * MIN
        km = 25 + (k * 13) % 26
        bare = k in STRAY_NO_ODOMETER
        holds[hid] = {"hold": hid, "import": None, "tm_car": None, "name": None, "source": "teslafi", "status": "waiting",
                      "why": "odometer", "from_car": car, "to_car": None, "rows": 40 if bare else 300 + (k * 37) % 260,
                      "drives": 0 if bare else 2 + k % 3, "charges": 1 if bare else k % 2, "first_ms": day,
                      "last_ms": day + (2 if bare else 9) * HOUR + (k % 3) * 15 * MIN,
                      "odometer_km": None if bare else [round(odo), round(odo + km)]}
        odo += km
    return holds


def storage(now):
    """Server figures that no car gives: offline tiles, free space and uptime (cars' bytes come from
    their own history, see resources/system.py)."""
    gb = 1024 ** 3
    return {"tiles_bytes": int(2.3 * gb), "free_bytes": int(412 * gb), "uptime_ms": 9 * DAY + 4 * HOUR}
