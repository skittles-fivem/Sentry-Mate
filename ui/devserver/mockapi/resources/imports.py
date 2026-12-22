"""Import (docs/ui-api.md, "Import"): a resumable upload of a TeslaMate backup, of TeslaFi's data
download (its monthly CSVs) or of Sentry Six Manager's CAN export (.zip), a check of the whole file,
matching a file's cars to cars here, the import itself and its report.

The kind comes from the file's first bytes, as on the server: a CSV whose header is TeslaFi's raw
data (`data_id,Date,...`: plain, gzipped, or the first .csv of a zip) is TeslaFi's (`kind:
"teslafi"`: one made-up car, "Blue Whale", that no car here has, so it must be matched; its report
counts rows, drives, charges, the units and the time zone); TeslaFi's drives or charges list fails
with `teslafi_summary`. Any other zip ("PK\x03\x04") is a CAN export (`kind: "sentry_manager_can"`:
no cars to match, its report counts logs), anything else a TeslaMate backup (`kind: "teslamate"`).
A zip named with "photos" is not a CAN export; a file the upload calls `compression: "zip"` that
does not start like one fails too. A made-up TeslaFi file to upload: `mockapi/data/TeslaFi32023.csv`.

The dev server keeps no bytes: each chunk is checked (offset, length, SHA-256) and counted. The
check and the import then run on the virtual clock (about 6 s and 12 s), so a page can poll a job
from "checking" through "ready" and "importing" to "done". A file named with "broken" fails its
check. Imported history is not added to the made-up dataset; the report says what would be.

Rows that need a car (docs/ui-api.md, "Moves and rows that need a car"): the seeded TeslaFi import `im2` was checked
again against the matching by whole VINs: a move of a sold car's rows off Comet (c1) to Maple (c2), and a lot of a
second car's rows that waits for a car (`h1`, listed in `/import-holds` and in the import's `needs_car`). POST
`/import-holds/{hold}` gives it a car (the dev server makes no new car for `new`: the lot is marked given to a new
car named as its rows are), leaves it aside or takes it back; the dataset's rows don't change. Two more seeded TeslaFi
imports (`im3`, `im4`) have 47 lots of one day each, "No name", whose odometer fits Maple's history: `/import-holds`
suggests Maple for each (`suggest`), and POST `/import-holds` gives many lots one car in one request (`suggested:
true`: only while each still fits that car). Before them, 30 lots of no import, one a day, that an older pass moved off
Maple (`why: "odometer"`, `from_car: "c2"`): each is weighed alone and most fit Maple; three, a charge alone with no
odometer, fit no car.

Several files make one import (`files: [...]` at create, each sent to its own `files/{index}` address): taken for
TeslaFi only (each the made-up TeslaFi day once, listed in `report.uploads`); several files that are not TeslaFi's
fail the check with `one_file_only`, a non-TeslaFi file among TeslaFi ones with `not_a_teslafi_export`.
"""

from __future__ import annotations

import base64
import binascii
import copy
import hashlib
import re
import struct
import zlib
import zoneinfo

from ..conventions import page
from ..dataset import extras
from ..errors import ApiError, bad_input, conflict, invalid, not_found
from ..util import DAY

CHECK_MS = 6_000
IMPORT_MS = 12_000
MAX_FILE = 64 * 1024 ** 3
COMPRESSIONS = ("plain", "gzip", "xz", "zip")
KIND_TM, KIND_CAN, KIND_TF = "teslamate", "sentry_manager_can", "teslafi"
# columns of TeslaFi's raw data; a header with "Date" and four of these is TeslaFi's
TF_MARKS = ("data_id", "shift_state", "charging_state", "battery_level", "odometer", "latitude", "longitude",
            "state", "carstate", "battery_range", "car_version")
# the words the server takes for the units (`import::teslafi::Distance::from_word`, `Temperature::from_word`)
DISTANCE_WORDS = {"mi": "mi", "miles": "mi", "mile": "mi", "km": "km", "kilometers": "km", "kilometres": "km"}
TEMPERATURE_WORDS = {"c": "c", "celsius": "c", "f": "f", "fahrenheit": "f"}
# zip entries looked at for TeslaFi's months (`import::teslafi::sniff`)
SNIFF_ENTRIES = 16
ZIP_HEADS = (b"PK\x03\x04", b"PK\x05\x06")
# the CAN export's made-up logs: c3's key, and a key no car has yet
CAN_KEYS = (("cbk_c90a7716", 1440, 3), ("smo-new-0001", 60, 0))
MAX_FILES = 500

def _job(req):
    j = req.store.imports.get(req.params["import"])
    if j is not None:
        _advance(req, j)
    if j is None or not import_seen(req, j):
        raise not_found("no_such_import", "There is no such import.")
    return j


def _car(v):
    """A car id, or None for another word (new, leave_out, needs_car) or none."""
    return v if isinstance(v, str) and re.fullmatch(r"c\d+", v) else None


def _report_cars(j):
    return (j.get("report") or {}).get("cars") or []


def _hidden(req, v):
    return _car(v) is not None and not req.store.sees(req.account, v)


def import_seen(req, j):
    """Whether the account may know of an import (as the real server): an admin of some cars knows of their own, and
    of another's only once it names cars they see and no other; any other is one that does not exist."""
    if req.account["cars"] == "all" or j.get("_by") == req.account["id"]:
        return True
    moved = (j.get("moves") or []) + [h for h in req.store.holds.values() if h.get("import") == j["id"]]
    named = [c["match"] for c in j["cars"]] + [_suggest(req, c) for c in j["cars"] if not c.get("needs_car")]
    named += [x.get(k) for x in moved for k in ("from_car", "to_car")]
    named += [c.get(k) for c in _report_cars(j) for k in ("match", "car")]
    cars = {c for c in named if _car(c)}
    placed = all(c["match"] not in (None, "new") and (
        c["match"] != "leave_out" or _suggest(req, c) or not (c["drives"] or c["charges"])) for c in j["cars"])
    keys = j.get("kind") != KIND_CAN or all(_car(c.get("car")) for c in _report_cars(j))
    off_removed = any(x.get("off_removed") for x in moved)
    return bool(cars) and placed and keys and not off_removed and not any(_hidden(req, c) for c in cars)


def shown(req, j):
    """The import's view as the account reads it: their own, for an admin of some cars, names no car they do not see."""
    out = view(j)
    if req.account["cars"] == "all":
        return out
    for k in ("moves", "needs_car"):
        out[k] = [x for x in out[k] if not x.get("off_removed")
                  and not _hidden(req, x.get("from_car")) and not _hidden(req, x.get("to_car"))]
    for c in _report_cars(out):
        if _hidden(req, c.get("match")):
            c["match"] = None
        if _hidden(req, c.get("car")):
            c.update(car=None, car_name=None, chain=None, chain_gaps=None, chain_forks=None)
    if out["cars_to_match"] is not None:
        out["cars_to_match"] += sum(1 for c in j["cars"] if _hidden(req, c["match"]))
    return out


def valid_time_zone(tz):
    """Any IANA time zone name, as the server takes (`import::teslafi::valid_time_zone`)."""
    if not isinstance(tz, str) or not tz.strip():
        return False
    try:
        zoneinfo.ZoneInfo(tz.strip())
        return True
    except (zoneinfo.ZoneInfoNotFoundError, ValueError, OSError):
        return False


def _header_kind(text):
    line = text.decode("utf-8", "replace").lstrip("\ufeff").lstrip('"').splitlines()
    names = [x.strip().strip('"').lower() for x in (line[0].split(",") if line else [])]
    if "date" in names and sum(1 for m in TF_MARKS if m in names) >= 4:
        return "raw"
    if "start time" in names and "end time" in names and "data_id" not in names:
        return "summary"
    return None


def _skip_entry(name):
    """Folders and the files macOS adds to a zip, passed over as the server passes them."""
    return name.endswith("/") or name.startswith("__MACOSX/") or name.rsplit("/", 1)[-1].startswith(".")


def teslafi_sniff(head):
    """What the start of an upload is: "raw" (TeslaFi's data), "summary" (its drives or charges list) or None. Of a
    zip, its first entries are looked at as the server does: folders, macOS's files and other files passed over, the
    first CSV that is TeslaFi's data telling; a CAN export's logs say at once it is not TeslaFi's."""
    try:
        if head[:2] == b"\x1f\x8b":
            return _header_kind(zlib.decompressobj(16 + zlib.MAX_WBITS).decompress(head, 1 << 16))
        if head[:4] != b"PK\x03\x04":
            return _header_kind(head)
        off, summary = 0, False
        for _ in range(SNIFF_ENTRIES):
            if head[off:off + 4] != b"PK\x03\x04" or len(head) < off + 30:
                break
            flags, method = struct.unpack("<HH", head[off + 6:off + 10])
            csize = struct.unpack("<I", head[off + 18:off + 22])[0]
            nlen, xlen = struct.unpack("<HH", head[off + 26:off + 30])
            name = head[off + 30:off + 30 + nlen].decode("utf-8", "replace")
            body = off + 30 + nlen + xlen
            low = name.lower()
            if not _skip_entry(name):
                if low.endswith((".log.xz", ".log", "manifest.json")):
                    break
                if low.endswith(".csv"):
                    data = head[body:]
                    text = zlib.decompressobj(-15).decompress(data, 1 << 16) if method == 8 else data[:csize or None]
                    kind = _header_kind(text)
                    if kind == "raw":
                        return "raw"
                    summary = summary or kind == "summary"
            if flags & 0x08 and csize == 0:
                break  # its size comes after it: the next entry can't be found from here
            off = body + csize
        return "summary" if summary else None
    except (zlib.error, struct.error):
        return None


def _reading(settings):
    """The time zone and units a TeslaFi import reads in (the mock's cars have no zone: UTC)."""
    return (settings.get("time_zone") or "UTC", settings.get("distance_unit") or "mi",
            settings.get("temperature_unit") or "c")


def _advance(req, j):
    """Move a job along the virtual clock."""
    with req.store.lock:
        now = req.now
        if j.get("_seeded") and j.get("kind") == KIND_CAN and j.get("report") is None:
            j["report"] = can_report(req, imported=j["status"] == "done")
        if j.get("_held"):
            return  # the import under way from the start (--can-import running): it stays where it is
        if j["status"] == "checking" and now >= j["_check_done_ms"] and j.get("_fail"):
            kind, code, message = j["_fail"]
            j.update(kind=kind, status="failed", finished_ms=j["_check_done_ms"],
                     error={"code": code, "message": message})
        elif j["status"] == "checking" and now >= j["_check_done_ms"] and j.get("_tf"):
            _advance_tf(req, j)
        elif j["status"] == "checking" and now >= j["_check_done_ms"] and j.get("_zip") is not None:
            _advance_can(req, j)
        elif j["status"] == "checking" and now >= j["_check_done_ms"]:
            if "broken" in (j.get("name") or ""):
                j["status"] = "failed"
                j["error"] = {"code": "not_a_backup",
                              "message": "This file is not a TeslaMate backup (no drives table)."}
                j["finished_ms"] = j["_check_done_ms"]
            else:
                j["status"] = "ready"
                j["pass"] = 1
                j["bytes_read"] = j["bytes_total"]
                j["checked_ms"] = j["_check_done_ms"]
                j["report"] = _report(req, j, imported=False)
        if j["status"] == "importing" and now >= j["_import_done_ms"]:
            j["status"] = "done"
            j["bytes_read"] = j["bytes_total"]
            j["finished_ms"] = j["_import_done_ms"]
            if j.get("kind") == KIND_CAN:
                j["report"] = can_report(req, imported=True, again=j.get("_again", False))
            elif j.get("kind") == KIND_TF:
                st = j.get("teslafi") or {}
                # read again in another zone or other units: the earlier rows are replaced, every row is used
                reread = j.get("_again", False) and j.get("_read_in") not in (None, _reading(st))
                j["report"] = extras.teslafi_report(j["cars"], True, st, j.get("_again", False) and not reread,
                                                    read_again=reread, read_in=j.get("_read_in"),
                                                    uploads=_uploads(j))
            else:
                j["report"] = _report(req, j, imported=True)
        if j["status"] == "checking":
            f = (now - j["_check_start_ms"]) / CHECK_MS
            j["bytes_read"] = int(j["bytes_total"] * max(0.0, min(1.0, f)))
        if j["status"] == "importing":
            f = (now - j["_import_start_ms"]) / IMPORT_MS
            j["bytes_read"] = int(j["bytes_total"] * max(0.0, min(1.0, f)))
            if j.get("kind") == KIND_CAN:
                _can_run(j, now, f)
        if j["status"] != "importing":
            j.update({k: None for k in RUN_FIELDS})


# a CAN import's run (null unless one runs)
RUN_FIELDS = ("phase", "progress_ms", "logs_stored", "logs_pending")


def _can_run(j, now, f):
    """A CAN import's run as the server says it (`phase`, `progress_ms`, `logs_stored`, `logs_pending`), `f` of the
    way through: the upload opened, its logs stored, a wait part way for the engine to work through what it has, the
    rest stored, then a wait at the end for the engine to take the last logs it stored."""
    total = ((j.get("report") or {}).get("logs") or {}).get("to_import") or 0
    wait_from = j["_import_start_ms"] + IMPORT_MS // 2
    if f < 0.05:
        phase, part = "starting", 0.0
    elif f < 0.5:
        phase, part = "storing", (f - 0.05) / 0.45 * 0.6
    elif f < 0.6:
        phase, part = "waiting_for_engine", 0.6
    elif f < 0.85:
        phase, part = "storing", 0.6 + (f - 0.6) / 0.25 * 0.4
    else:
        phase, part = "settling", 1.0
    stored = int(total * part)
    j.update(phase=phase, logs_stored=stored,
             progress_ms=wait_from if phase == "waiting_for_engine" else now,
             logs_pending=max(0, int(stored * (1.0 - f) / 0.15)) if phase == "settling" else None)


def _report(req, j, imported):
    return extras.import_report(j["cars"], imported)


def _uploads(j):
    fs = j.get("_files") or []
    return [{"name": f["name"], "compression": f["compression"]} for f in fs] if len(fs) > 1 else None


def _checked_report(req, j):
    """A checked job's report, written again when its cars' matches change (a car left out drops out of it)."""
    if j.get("kind") == KIND_TF:
        return extras.teslafi_report(j["cars"], False, {}, j.get("_again", False), uploads=_uploads(j))
    if j.get("kind") == KIND_CAN:
        return j["report"]
    return _report(req, j, imported=False)


def _advance_tf(req, j):
    """The end of a TeslaFi file's check."""
    done = j["_check_done_ms"]
    j["kind"] = KIND_TF
    if j["_tf"] == "summary":
        j.update(status="failed", finished_ms=done, error={
            "code": "teslafi_summary",
            "message": "this is TeslaFi's list of drives or charges, which has no positions: upload the monthly "
                       "files of Settings > Account > Advanced > Download TeslaFi Data instead"})
        return
    # the server keeps what an import took per car: a done import whose cars were all left out took nothing
    took = [x for x in req.store.imports.values() if x.get("kind") == KIND_TF and x["status"] == "done"
            and not x.get("_seeded") and any(c["match"] != "leave_out" for c in x["cars"])]
    again = bool(took)
    j["_again"] = again
    j["_read_in"] = _reading(took[-1].get("teslafi") or {}) if took else None
    j.update(status="ready", bytes_read=j["bytes_total"], checked_ms=done,
             report=extras.teslafi_report(j["cars"], False, {}, again, uploads=_uploads(j)))
    j["pass"] = 1


def _advance_can(req, j):
    """The end of a zip's check: a CAN export, or a zip that is not one, or no zip at all."""
    done = j["_check_done_ms"]
    if not j["_zip"]:
        j["kind"] = KIND_CAN if j["compression"] == "zip" else KIND_TM
        j.update(status="failed", finished_ms=done, error={
            "code": "unreadable",
            "message": "This file is not a zip. For a TeslaMate backup upload the .sql (or .sql.gz, .sql.xz) itself; "
                       "from Sentry Six Manager, its CAN export bundle (.zip) as it was downloaded."})
        return
    j["kind"] = KIND_CAN
    if "photos" in (j.get("name") or ""):
        j.update(status="failed", finished_ms=done, error={
            "code": "not_a_can_export",
            "message": "this zip is not a Sentry Six Manager CAN export: it has no manifest.json naming a car key and "
                       "no CAN Bridge logs. In Sentry Six Manager use the CAN export bundle; for a TeslaMate backup, "
                       "upload the .sql (or .sql.gz, .sql.xz) itself"})
        return
    # (the seeded CAN imports brought no logs of this made-up zip)
    again = any(x.get("kind") == KIND_CAN and x["status"] == "done" and not x.get("_seeded")
                for x in req.store.imports.values())
    j["_again"] = again
    j.update(status="ready", bytes_read=j["bytes_total"], checked_ms=done,
             report=can_report(req, imported=False, again=again))
    j["pass"] = 1


def can_report(req, imported, again=False):
    """A CAN export's report (the server's `engine::query::can_import` report): its logs per car key, what came
    in, what was here already and what was refused, and why. `again`: the same export a second time."""
    now = req.app.cfg.now_ms
    rows, refused_list = [], []
    tot = {"read": 0, "imported": 0, "to_import": 0, "already_here": 0, "refused": 0}
    for n, (key, logs, bad) in enumerate(CAN_KEYS):
        cid = "c3" if n == 0 and req.ds.exists("c3") else None
        good = logs - bad
        took, had = (0, good) if again else (good, 0)
        first, last = now - 40 * 86_400_000 - n * 3_600_000, now - 39 * 86_400_000
        status = "car" if cid else ("working" if imported else "new_key")
        rows.append({
            "key": key, "logs": logs, "imported": took if imported else 0, "already_here": had, "refused": bad,
            "first_ms": first, "last_ms": last, "car": cid, "car_name": req.store.car_meta(cid)["name"] if cid else None,
            "status": status, "other_signing_keys": [],
            "chain": {"signing_key": f"SHA256:made-up-{n}", "count": good, "first": 0, "last": good - 1,
                      "issues": [{"kind": "gap", "after": 811, "missing": 3}] if bad else [], "restarts": 0},
            "chain_gaps": 1 if bad else 0, "chain_forks": 0})
        for i in range(bad):
            refused_list.append({"name": f"{key}_20260101T0{i}0000Z_{812 + i}.log.xz", "reason": "failed_check",
                                 "message": "its SHA-256 is not the one it was signed with"})
        tot["read"] += logs
        tot["imported" if imported else "to_import"] += took
        tot["already_here"] += had
        tot["refused"] += bad
    rows_bytes = sum(r["logs"] for r in rows) * 410_000
    return {"kind": KIND_CAN, "imported": imported,
            "logs": dict(tot, sidecars_added=0, bytes=rows_bytes),
            "refused": {"failed_check": tot["refused"]} if tot["refused"] else {},
            "refused_logs": refused_list, "cars": rows, "tables": {},
            "span": {"from_ms": min(r["first_ms"] for r in rows), "to_ms": max(r["last_ms"] for r in rows)},
            "manifest": {"vehicle_key": CAN_KEYS[0][0], "from": None, "to": None, "made_at": None,
                         "logs": CAN_KEYS[0][1]},
            "files": {"entries": tot["read"] * 2 + 2, "candump_text": 0, "ids_csv": True,
                      "sidecars_without_log": 0, "other": 0},
            "warnings": []}


def _file_views(j):
    fs = j.get("_files") or [{"index": 0, "name": j["name"], "bytes_total": j["bytes_total"],
                              "uploaded_bytes": j["uploaded_bytes"]}]
    return [{"index": f["index"], "name": f["name"], "bytes_total": f["bytes_total"],
             "uploaded_bytes": f["uploaded_bytes"], "upload_url": f"/api/v1/imports/{j['id']}/files/{f['index']}"}
            for f in fs]


def view(j):
    out = {k: copy.deepcopy(v) for k, v in j.items() if not k.startswith("_") and k != "cars"}
    out.setdefault("kind", None)
    out.setdefault("resumes", 0)
    out.setdefault("currency", None)
    for k in RUN_FIELDS:
        out.setdefault(k, None)
    out["files"] = _file_views(j)
    out["moves"] = copy.deepcopy(j.get("moves") or [])
    out["needs_car"] = [copy.deepcopy(h) for h in (j.get("_holds") or {}).values() if h.get("import") == j["id"]]
    if j.get("kind") == KIND_CAN:
        out["cars_to_match"] = 0 if j["status"] not in ("uploading", "checking") else None
    else:
        out["cars_to_match"] = sum(1 for c in j["cars"] if c["match"] is None) if j["cars"] else None
    return out


RUNNING = ("uploading", "checking", "ready", "importing")


def running_import(req):
    """The import that is not finished yet (uploading, checked or importing), or None."""
    for j in req.store.imports.values():
        _advance(req, j)
        if j["status"] in RUNNING:
            return j
    return None


def list_imports(req):
    rows = []
    for j in req.store.imports.values():
        _advance(req, j)
        if import_seen(req, j):
            rows.append(shown(req, j))
    items, nxt = page(req, rows, key=lambda x: (x.get("started_ms") or 0, x["id"]), reverse=True)
    return {"items": items, "next": nxt}


def create_import(req):
    st = req.store
    body = req.json(required=False)
    if "files" in body:
        return _create_many(req, body)
    bad = {k: "Unknown field." for k in body if k not in ("name", "bytes_total", "compression")}
    length = req.headers.get("Upload-Length")
    total = body.get("bytes_total", int(length) if length and length.isdigit() else None)
    if total is None:
        bad["bytes_total"] = "Required: the size of the whole file in bytes (or the Upload-Length header)."
    elif not isinstance(total, int) or isinstance(total, bool):
        bad["bytes_total"] = "Must be a whole number."
    if "name" in body and not isinstance(body["name"], str):
        bad["name"] = "Must be text."
    if bad:
        raise bad_input(bad)
    rule = {}
    if not 1 <= total <= MAX_FILE:
        rule["bytes_total"] = "Between 1 byte and 64 GB."
    comp = body.get("compression")
    name = (body.get("name") or "teslamate-backup.sql").strip()[:200]
    if comp is None:
        comp = _compression(name)
    if comp not in COMPRESSIONS:
        rule["compression"] = "Must be plain, gzip, xz or zip."
    if rule:
        raise invalid(rule)
    return _new_job(req, [{"name": name, "bytes_total": total, "compression": comp}])


def _compression(name):
    return ("zip" if name.lower().endswith(".zip") else "xz" if name.endswith(".xz")
            else "gzip" if name.endswith(".gz") else "plain")


def _create_many(req, body):
    """`{ files: [{ name, bytes_total }] }`: 1 to 500 files, one import."""
    bad = {k: "Unknown field." for k in body if k != "files"}
    fs = body["files"]
    if not isinstance(fs, list) or not fs:
        bad["files"] = "A list of { name, bytes_total }, at least one."
    else:
        for i, f in enumerate(fs):
            if not isinstance(f, dict) or set(f) - {"name", "bytes_total"}:
                bad[f"files.{i}"] = "Only name and bytes_total."
            elif not isinstance(f.get("name"), str) or not f["name"].strip():
                bad[f"files.{i}.name"] = "Required: the file's name."
            elif not isinstance(f.get("bytes_total"), int) or isinstance(f["bytes_total"], bool):
                bad[f"files.{i}.bytes_total"] = "Required: the file's size in bytes, a whole number."
    if bad:
        raise bad_input(bad)
    rule = {f"files.{i}.bytes_total": "Between 1 byte and 64 GB." for i, f in enumerate(fs)
            if not 1 <= f["bytes_total"] <= MAX_FILE}
    if len(fs) > MAX_FILES:
        rule["files"] = f"At most {MAX_FILES} files."
    if rule:
        raise invalid(rule)
    return _new_job(req, [{"name": f["name"].strip()[:200], "bytes_total": f["bytes_total"],
                           "compression": _compression(f["name"].strip())} for f in fs])


def _new_job(req, files):
    st = req.store
    if running_import(req):
        raise conflict("import_running", "Another import is running. Wait for it or discard it first.")
    jid = st.new_id("im")
    name = files[0]["name"]
    if len(files) > 1:
        name += f" and {len(files) - 1} more file{'s' if len(files) > 2 else ''}"
    total = sum(f["bytes_total"] for f in files)
    fs = [dict(f, index=i, uploaded_bytes=0) for i, f in enumerate(files)]
    j = {"id": jid, "name": name, "compression": files[0]["compression"], "kind": None, "status": "uploading",
         "pass": 0, "bytes_read": 0, "bytes_total": total, "uploaded_bytes": 0, "started_ms": req.now,
         "finished_ms": None, "error": None, "cars": [], "report": None, "_files": fs,
         "_by": req.account["id"]}
    with st.lock:
        st.imports[jid] = j
    st.record(req.account, "import-created", f"import:{jid}", f"Started uploading {name} ({total} bytes).")
    out = view(j)
    out["upload_url"] = out["files"][0]["upload_url"]
    out["chunk_max_bytes"] = 1024 * 1024 - 1024
    out["_created"] = True
    return out


def get_import(req):
    return shown(req, _job(req))


def _sha_header(v):
    v = (v or "").strip()
    if re.fullmatch(r"[0-9a-fA-F]{64}", v):
        return bytes.fromhex(v)
    try:
        raw = base64.b64decode(v, validate=True)
        return raw if len(raw) == 32 else None
    except (binascii.Error, ValueError):
        return None


def patch_import(req):
    """The old one-file address: file 0."""
    return _patch_file(req, _job(req), 0)


def patch_file(req):
    j = _job(req)
    ix = req.params["index"]
    fs = j.get("_files") or []
    if not ix.isdigit() or int(ix) >= len(fs):
        raise not_found("no_such_file", "This import has no such file.")
    return _patch_file(req, j, int(ix))


def _patch_file(req, j, ix):
    st = req.store
    if j["status"] != "uploading":
        raise conflict("not_uploading", f"This import is {j['status']}; it takes no more chunks.")
    f = j["_files"][ix]
    hd = req.headers
    off, ln = hd.get("Upload-Offset"), hd.get("Upload-Length")
    bad = {}
    if off is None or not off.isdigit():
        bad["Upload-Offset"] = "Required: where this chunk starts, in bytes."
    if ln is not None and not ln.isdigit():
        bad["Upload-Length"] = "The whole file size in bytes."
    want = _sha_header(hd.get("Upload-SHA256"))
    if want is None:
        bad["Upload-SHA256"] = "Required: the chunk's SHA-256 (hex or base64)."
    if not req.body:
        bad["body"] = "Send the chunk's bytes."
    if bad:
        raise bad_input(bad)
    if ln is not None and int(ln) != f["bytes_total"]:
        raise invalid({"Upload-Length": f"This file is {f['bytes_total']} bytes."})
    if int(off) != f["uploaded_bytes"]:
        raise ApiError(409, "wrong_offset", f"The upload is at byte {f['uploaded_bytes']}; send from there.",
                       headers={"Upload-Offset": str(f["uploaded_bytes"])}, extra={"offset": f["uploaded_bytes"]})
    if hashlib.sha256(req.body).digest() != want:
        raise ApiError(422, "checksum_mismatch", "The chunk does not match its SHA-256. Send it again.",
                       fields={"Upload-SHA256": "Does not match the bytes sent."})
    if f["uploaded_bytes"] + len(req.body) > f["bytes_total"]:
        raise invalid({"body": "More bytes than the upload's length."})
    with st.lock:
        if f["uploaded_bytes"] == 0:
            zip_ = req.body[:4] in ZIP_HEADS
            f["_tf"] = teslafi_sniff(req.body)
            f["_zip"] = zip_ if (zip_ or f["compression"] == "zip") and not f["_tf"] else None
        f["uploaded_bytes"] += len(req.body)
        j["uploaded_bytes"] = sum(x["uploaded_bytes"] for x in j["_files"])
        j["bytes_read"] = j["uploaded_bytes"]
        if all(x["uploaded_bytes"] == x["bytes_total"] for x in j["_files"]):
            _sort_out(j)
            j["status"] = "checking"
            j["pass"] = 1
            j["bytes_read"] = 0
            j["_check_start_ms"] = req.now
            j["_check_done_ms"] = req.now + CHECK_MS
            if j.get("_fail"):
                pass
            elif j.get("_tf") == "raw":
                j["cars"] = [dict(c, match=_first_match(req, c)) for c in extras.teslafi_cars()]
            elif j.get("_zip") is None and not j.get("_tf"):
                j["cars"] = [dict(c, match=_first_match(req, c))
                             for c in extras.backup_cars(req.app.cfg.now_ms, req.ds.history("c3"))]
            st.rev += 1
    if j["status"] == "checking":
        st.record(req.account, "import-uploaded", f"import:{j['id']}", "Uploaded every file; checking it.")
    out = view(j)
    out["offset"] = f["uploaded_bytes"]
    return out


def _sort_out(j):
    """What the uploaded files are, together: one file is what it is; several must all be TeslaFi's."""
    fs = j["_files"]
    if len(fs) == 1:
        j["_tf"] = fs[0].get("_tf")
        if fs[0].get("_zip") is not None:
            j["_zip"] = fs[0]["_zip"]
        return
    tf = [f for f in fs if f.get("_tf")]
    if not tf:
        kind = KIND_CAN if fs[0].get("_zip") else KIND_TM
        j["_fail"] = (kind, "one_file_only",
                      "A TeslaMate backup / CAN export is imported on its own: upload it alone.")
        return
    other = next((f for f in fs if f.get("_tf") != "raw"), None)
    if other is None:
        j["_tf"] = "raw"
    elif other.get("_tf") == "summary":
        j["_tf"] = "summary"
    else:
        j["_fail"] = (KIND_TF, "not_a_teslafi_export",
                      f"{other['name']} is not TeslaFi's data: several files are taken for TeslaFi only, each a "
                      "TeslaFi CSV (.csv, .csv.gz, or a .zip of them)")


def _first_match(req, c):
    """A car with no drives and no charges starts left out; else the car suggested, if any."""
    if not c.get("drives") and not c.get("charges"):
        return "leave_out"
    return _suggest(req, c)


def _suggest(req, c):
    for cid in req.ds.car_ids_featured():
        if req.store.car_meta(cid)["vin_prefix"] == c["vin_prefix"]:
            return cid
    return None


def delete_import(req):
    st = req.store
    j = _job(req)
    with st.lock:
        st.imports.pop(j["id"], None)
    st.record(req.account, "import-discarded", f"import:{j['id']}",
              f"Discarded the import {j['name']} ({j['status']}). History already imported stays.")
    return {"deleted": True, "id": j["id"], "status": j["status"]}


def _car_row(req, j, c):
    fits = None if c.get("needs_car") else _suggest(req, c)
    return {"tm_car": c["tm_car"], "name": c["name"], "vin_prefix": c["vin_prefix"], "drives": c["drives"],
            "charges": c["charges"], "first_ms": c["first_ms"], "last_ms": c["last_ms"],
            "match": None if _hidden(req, c["match"]) else c["match"],
            "suggested": None if _hidden(req, fits) else fits, "needs_car": bool(c.get("needs_car")),
            "rows": c.get("rows"), "odometer_km": c.get("odometer_km")}


def get_cars(req):
    j = _job(req)
    if j.get("kind") == KIND_CAN:
        return {"import": j["id"], "items": [], "next": None}
    if not j["cars"]:
        raise conflict("not_checked", "The cars are known once the whole file is uploaded.")
    return {"import": j["id"], "items": [_car_row(req, j, c) for c in j["cars"]], "next": None}


def put_cars(req):
    st = req.store
    j = _job(req)
    if j["status"] not in ("checking", "ready"):
        raise conflict("not_matchable", f"This import is {j['status']}; cars can be matched while it is checked "
                                        "or ready.")
    body = req.json()
    rows = body.get("items")
    if not isinstance(rows, list) or not all(isinstance(x, dict) for x in rows) or set(body) - {"items"}:
        raise bad_input({"items": "Send { items: [{ tm_car, match }] }."})
    known = {c["tm_car"]: c for c in j["cars"]}
    bad, rule = {}, {}
    named = {x.get("tm_car") for x in rows}
    # one car here takes at most one imported car (the matches this body leaves alone count too)
    seen = {c["match"]: c["tm_car"] for c in j["cars"]
            if c["tm_car"] not in named and c["match"] not in (None, "new", "leave_out")}
    for i, x in enumerate(rows):
        if set(x) - {"tm_car", "match"}:
            bad[f"items.{i}"] = "Only tm_car and match."
            continue
        if x.get("tm_car") not in known:
            rule[f"items.{i}.tm_car"] = "Not a car in this file."
            continue
        m = x.get("match")
        if m == "needs_car" and not known[x["tm_car"]].get("needs_car"):
            rule[f"items.{i}.match"] = "Only rows without a VIN wait for a car."
            continue
        if m == "needs_car":
            continue
        if m not in ("new", "leave_out") and not (isinstance(m, str) and req.ds.exists(m)
                                                  and st.sees(req.account, m)):
            rule[f"items.{i}.match"] = 'A car id, "new" or "leave_out".'
        elif m not in ("new", "leave_out"):
            if m in seen:
                rule[f"items.{i}.match"] = f"Car {m} is already matched to imported car {seen[m]}."
            seen[m] = x["tm_car"]
    if bad:
        raise bad_input(bad)
    if rule:
        raise invalid(rule)
    with st.lock:
        for x in rows:
            known[x["tm_car"]]["match"] = x["match"]
        if j["status"] == "ready":
            j["report"] = _checked_report(req, j)
    st.record(req.account, "import-cars", f"import:{j['id']}",
              "Matched imported cars: " + ", ".join(f"{x['tm_car']} -> {x['match']}" for x in rows) + ".")
    return get_cars(req)


def _currency_code(cur):
    """A currency as the server keeps it (three letters, in capitals), or None when it is not one."""
    ok = isinstance(cur, str) and re.fullmatch(r"[A-Za-z]{3}", cur.strip())
    return cur.strip().upper() if ok else None


def _start_body(req, j):
    """`{ currency?, time_zone?, distance_unit?, temperature_unit? }` (the last three for TeslaFi only)."""
    body = req.json(required=False) or {}
    bad = {k: "Unknown field." for k in body if k not in ("currency", "time_zone", "distance_unit", "temperature_unit")}
    if bad:
        raise bad_input(bad)
    rule = {}
    cur = body.get("currency")
    if cur is not None and _currency_code(cur) is None:
        rule["currency"] = "A currency code such as EUR."
    tz = body.get("time_zone")
    if isinstance(tz, str):
        tz = tz.strip() or None
    if tz is not None and not valid_time_zone(tz):
        rule["time_zone"] = "An IANA time zone such as Europe/Berlin."
    du = body.get("distance_unit")
    if du is not None:
        du = DISTANCE_WORDS.get(du.strip().lower()) if isinstance(du, str) else None
        if du is None:
            rule["distance_unit"] = "mi or km."
    tu = body.get("temperature_unit")
    if tu is not None:
        tu = TEMPERATURE_WORDS.get(tu.strip().lower()) if isinstance(tu, str) else None
        if tu is None:
            rule["temperature_unit"] = "c or f."
    if j.get("kind") != KIND_TF:
        for k in ("time_zone", "distance_unit", "temperature_unit"):
            if body.get(k) is not None:
                rule[k] = "Only for a TeslaFi import."
    if rule:
        raise invalid(rule)
    return {"time_zone": tz, "distance_unit": du, "temperature_unit": tu}, _currency_code(cur)


def start(req):
    st = req.store
    j = _job(req)
    if j["status"] != "ready":
        raise conflict("not_ready", f"This import is {j['status']}; it can start once the whole file is checked.")
    settings, currency = _start_body(req, j)
    if j.get("kind") == KIND_TF:
        j["teslafi"] = settings
    if j.get("kind") != KIND_CAN and any(c["match"] is None or _hidden(req, c["match"]) for c in j["cars"]):
        raise conflict("cars_unmatched", "Match every imported car first (a car, new, or leave out).")
    with st.lock:
        j["currency"] = currency
        j["status"] = "importing"
        j["pass"] = 2
        j["bytes_read"] = 0
        j["_import_start_ms"] = req.now
        j["_import_done_ms"] = req.now + IMPORT_MS
    st.record(req.account, "import-started", f"import:{j['id']}", f"Started importing {j['name']}.")
    return shown(req, j)


def _takes_currency(j):
    return j["status"] == "done" and j.get("kind") not in (KIND_CAN, KIND_TF)


def _currency_view(j):
    """What a TeslaMate import's costs are in, and how many of its charges have none for want of it (made up: each it
    brought)."""
    charges = 0
    if _takes_currency(j) and not j.get("currency"):
        charges = j["report"]["tables"]["charging_processes"]["imported"] or 0
    return {"import": j["id"], "currency": j.get("currency"), "charges": charges, "working": False}


def get_currency(req):
    return _currency_view(_job(req))


def set_currency(req):
    """`POST /imports/{import}/currency` `{ currency }`, for a done TeslaMate import that was told none."""
    st = req.store
    body = req.json()
    bad = {k: "Unknown field." for k in body if k != "currency"}
    if body.get("currency") is None:
        bad["currency"] = "A currency code such as EUR."
    if bad:
        raise bad_input(bad)
    cur = _currency_code(body["currency"])
    if cur is None:
        raise invalid({"currency": "A currency code such as EUR."})
    j = _job(req)
    if not _takes_currency(j):
        raise conflict("not_ready", "Only a TeslaMate import that is done takes its currency.")
    if j.get("currency") not in (None, cur):
        raise conflict("not_ready", "This import has its currency already.")
    if any(_hidden(req, c["match"]) for c in j["cars"]):
        raise ApiError(403, "not_allowed", "Only an admin who sees every car of this import can say its currency.")
    with st.lock:
        j["currency"] = cur
    st.record(req.account, "import-currency", f"import:{j['id']}",
              f"Costs and place prices of the import {j['name']} are in {cur}.")
    return _currency_view(j)


HOLD_WORDS = ("new", "ignore", "wait")


# as the real server: a lot's odometer may sit this far below a reading before it (a rounding, a reset trip); between
# the rows and a car's own drive the odometer may climb at most three times the rows' own pace, and never less than
# MIN_PACE_KM a day
ODO_BACK_KM = 2.0
MIN_PACE_KM = 150.0


def _fits(drives, lots):
    """Whether lots of one import and one name (in time order) fit a car's own drives: none of its drives in their
    time, its odometer before them no higher and after them no lower, each reached at a pace the rows could keep, and
    at least one of the two known."""
    a, z = lots[0]["first_ms"], lots[-1]["last_ms"]
    lo, hi = lots[0]["odometer_km"][0], lots[-1]["odometer_km"][1]
    pace = max(MIN_PACE_KM, 3 * (hi - lo) / max(1.0, (z - a) / DAY))
    before = after = None
    for d in drives:
        if d.start <= z and d.data_end >= a:
            return False
        if d.start < a:
            before = d
        elif after is None:
            after = d
    if before is None and after is None:
        return False
    if before is not None:
        b = before.odo0 + getattr(before, "length_m", 0.0) / 1000
        if lo < b - ODO_BACK_KM or lo - b > pace * max(1.0, (a - before.data_end) / DAY):
            return False
    if after is not None:
        n = after.odo0
        if n < hi - ODO_BACK_KM or n - hi > pace * max(1.0, (after.start - z) / DAY):
            return False
    return True


def suggestions(req, holds, every=False):
    """The one car each lot's rows fit, as `{car, why}`, by lot: the lots that still have no car are taken together by
    import and name, so the rows of one file are one stretch of a car's odometer. Every car is weighed, and the one
    that fits is named only to an account that sees it (a hidden car makes a match unsure, never names itself), or with
    `every` (the server's own check)."""
    groups = {}
    for h in holds:
        if h.get("status") != "assigned" and h.get("odometer_km"):
            # a lot of no import (rows moved off a car) stands alone: two such lots may be two cars' rows
            key = (h["import"], h.get("name")) if h.get("import") else (None, h["hold"])
            groups.setdefault(key, []).append(h)
    out = {}
    for lots in groups.values():
        lots.sort(key=lambda h: h["first_ms"])
        fits = [cid for cid, hist in sorted(req.ds.featured.items()) if _fits(hist.drives, lots)]
        if len(fits) == 1 and (every or req.store.sees(req.account, fits[0])):
            for h in lots:
                out[h["hold"]] = {"car": fits[0], "why": "odometer"}
    return out


def none_hidden(req, lots):
    """`403 not_allowed` when an admin of some cars would put on a car rows whose odometer fits only a car it does not
    see (as the real server; no car named)."""
    fits = suggestions(req, list(req.store.holds.values()), every=True)
    if any((fits.get(h["hold"]) or {}).get("car") and not req.store.sees(req.account, fits[h["hold"]]["car"])
           for h in lots):
        raise ApiError(403, "not_allowed", "The odometer of some of these rows fits a car this account does not see. "
                                           "An admin of every car can give them a car.")


def lot_seen(req, h):
    """Whether the account may know of a lot: it came off and went to no car the account does not see. The list shows
    only these; the POSTs answer any other lot as one that does not exist (as the real server)."""
    if h.get("off_removed") and req.account["cars"] != "all":  # (off a car that was removed since)
        return False
    return all(req.store.sees(req.account, c) for c in (h.get("from_car"), h.get("to_car")) if c)


def list_holds(req):
    """`GET /import-holds`: every lot of imported rows that waits for a car (or waited), oldest first, each with the
    car its rows fit (`suggest`)."""
    # an admin limited to some cars gets no lot that came off or went to a car it does not see
    holds = sorted((h for h in req.store.holds.values() if lot_seen(req, h)), key=lambda h: int(h["hold"][1:]))
    sug = suggestions(req, holds)
    return {"items": [dict(copy.deepcopy(h), suggest=sug.get(h["hold"])) for h in holds], "next": None}


MAX_LOTS = 1000


def assign_holds(req):
    """`POST /import-holds` `{ holds: [hold], match: car | "new" | "ignore" | "wait", suggested?: bool }`: many lots
    at once, all or none, one audit entry with the count. With `suggested: true`, every lot must fit `match` alone
    now, as the list weighs it (else `409 not_suggested`, naming no car)."""
    st = req.store
    body = req.json()
    ids = body.get("holds")
    if set(body) - {"holds", "match", "suggested"} or not isinstance(body.get("match"), str):
        raise bad_input({"match": 'A car id, "new", "ignore" or "wait".'})
    if not isinstance(body.get("suggested", False), bool):
        raise bad_input({"suggested": "true or false."})
    if body.get("suggested") and body["match"] in HOLD_WORDS:
        raise invalid({"suggested": "Only with a car in match."})
    if not isinstance(ids, list) or not ids or len(ids) > MAX_LOTS or not all(isinstance(x, str) for x in ids) \
            or len(set(ids)) != len(ids):
        raise bad_input({"holds": f"1 to {MAX_LOTS} different lots."})
    m = body["match"]
    if m not in HOLD_WORDS and not (req.ds.exists(m) and st.sees(req.account, m)):
        raise invalid({"match": 'A car id, "new", "ignore" or "wait".'})
    lots = [st.holds.get(x) for x in ids]
    if any(h is None or not lot_seen(req, h) for h in lots):
        raise not_found("no_such_hold", "There is no such lot of rows.")
    if any(h["status"] == "assigned" for h in lots):
        raise conflict("already_assigned", "Some of these rows went to a car already.")
    if body.get("suggested"):
        seen = [h for h in st.holds.values() if lot_seen(req, h)]
        fits = suggestions(req, seen)
        if any((fits.get(h["hold"]) or {}).get("car") != m for h in lots):
            raise conflict("not_suggested",
                           "The odometer of some of these rows no longer fits that car alone. Load the list again.")
    if m not in ("ignore", "wait"):
        none_hidden(req, lots)
    rows = sum(h["rows"] for h in lots)
    drives = sum(h["drives"] for h in lots)
    charges = sum(h["charges"] for h in lots)
    what = f"{rows} rows ({drives} drives, {charges} charges) in {len(lots)} lots"
    move = None
    with st.lock:
        if m in ("ignore", "wait"):
            for h in lots:
                h["status"] = "ignored" if m == "ignore" else "waiting"
        else:
            to_name = (lots[0].get("name") or "Imported car") if m == "new" else st.car_meta(m)["name"]
            for h in lots:
                h.update(status="assigned", to_car=None if m == "new" else m)
                one = {"kind": "assigned", "at_ms": req.now, "from_car": None, "from_name": None,
                       "to_car": h["to_car"], "to_name": to_name, "hold": h["hold"], "rows": h["rows"],
                       "drives": h["drives"], "charges": h["charges"], "owner_entries": 0,
                       "first_ms": h["first_ms"], "last_ms": h["last_ms"]}
                j = st.imports.get(h.get("import") or "")
                if j is not None:
                    j.setdefault("moves", []).append(one)
            move = {"kind": "assigned", "at_ms": req.now, "from_car": None, "from_name": None,
                    "to_car": None if m == "new" else m, "to_name": to_name, "hold": None, "rows": rows,
                    "drives": drives, "charges": charges, "owner_entries": 0,
                    "first_ms": min(h["first_ms"] for h in lots), "last_ms": max(h["last_ms"] for h in lots)}
    if move:
        st.record(req.account, "import-rows-moved", None, f"Gave {what} that waited for a car to {move['to_name']}.")
    elif m == "ignore":  # (the entry names the first lot, as the real server's; its words tell how many)
        st.record(req.account, "import-rows-ignored", f"import-hold:{lots[0]['hold']}",
                  f"Left aside {what} that wait for a car (kept).")
    else:
        st.record(req.account, "import-rows-ignored", f"import-hold:{lots[0]['hold']}",
                  f"Took back {what} to wait for a car.")
    return {"holds": [copy.deepcopy(h) for h in lots], "count": len(lots), "move": move}


def assign_hold(req):
    """`POST /import-holds/{hold}` `{ match: car | "new" | "ignore" | "wait" }`."""
    st = req.store
    h = st.holds.get(req.params["hold"])
    if h is None or not lot_seen(req, h):
        raise not_found("no_such_hold", "There is no such lot of rows.")
    body = req.json()
    if set(body) - {"match"} or not isinstance(body.get("match"), str):
        raise bad_input({"match": 'A car id, "new", "ignore" or "wait".'})
    m = body["match"]
    if m not in HOLD_WORDS and not (req.ds.exists(m) and st.sees(req.account, m)):
        raise invalid({"match": 'A car id, "new", "ignore" or "wait".'})
    if h["status"] == "assigned":
        raise conflict("already_assigned", "These rows went to a car already.")
    if m not in ("ignore", "wait"):
        none_hidden(req, [h])
    move = None
    with st.lock:
        if m in ("ignore", "wait"):
            h["status"] = "ignored" if m == "ignore" else "waiting"
        else:
            to_name = (h.get("name") or "Imported car") if m == "new" else st.car_meta(m)["name"]
            h.update(status="assigned", to_car=None if m == "new" else m)
            move = {"kind": "assigned", "at_ms": req.now, "from_car": None, "from_name": None,
                    "to_car": h["to_car"], "to_name": to_name, "hold": h["hold"], "rows": h["rows"],
                    "drives": h["drives"], "charges": h["charges"], "owner_entries": 0,
                    "first_ms": h["first_ms"], "last_ms": h["last_ms"]}
            j = st.imports.get(h.get("import") or "")
            if j is not None:
                j.setdefault("moves", []).append(move)
    what = f"{h['rows']} rows ({h['drives']} drives, {h['charges']} charges)"
    if move:
        st.record(req.account, "import-rows-moved", None,
                  f"Gave {what} that waited for a car to {move['to_name']}.")
    elif h["status"] == "ignored":
        st.record(req.account, "import-rows-ignored", f"import-hold:{h['hold']}",
                  f"Left aside {what} that wait for a car (kept).")
    else:
        st.record(req.account, "import-rows-ignored", f"import-hold:{h['hold']}",
                  f"Took back {what} to wait for a car.")
    return {"hold": copy.deepcopy(h), "move": move}


def register(router):
    router.add("/api/v1/imports", GET=list_imports, POST=create_import, admin=("GET", "POST"))
    router.add("/api/v1/imports/{import}", GET=get_import, PATCH=patch_import, DELETE=delete_import,
               admin=("GET", "PATCH", "DELETE"))
    router.add("/api/v1/imports/{import}/files/{index}", PATCH=patch_file, admin=("PATCH",))
    router.add("/api/v1/imports/{import}/cars", GET=get_cars, PUT=put_cars, admin=("GET", "PUT"))
    router.add("/api/v1/imports/{import}/start", POST=start, admin=("POST",))
    router.add("/api/v1/imports/{import}/currency", GET=get_currency, POST=set_currency, admin=("GET", "POST"))
    router.add("/api/v1/import-holds", GET=list_holds, POST=assign_holds, admin=("GET", "POST"))
    router.add("/api/v1/import-holds/{hold}", POST=assign_hold, admin=("POST",))
