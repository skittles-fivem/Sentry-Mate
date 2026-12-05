"""A car's top-down picture and body colour (docs/ui-api.md, "Fleet and cars"): the placeholder the seeded car has, who may
read and change it, what is accepted and cleaned, the crop rules, the version, the audit entries and the scenes
(--car-pictures). Every picture is made up here: the pixels are not a real image stream (nothing inflates them)."""

from __future__ import annotations

import http.client
import json
import struct
import zlib

from mockapi import picture as P

from .helpers import ServerCase


def chunk(kind, data):
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))


def png(w=390, h=844, text=b"", pixels=b"made-up pixels"):
    out = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    if text:
        out += chunk(b"tEXt", text)
    return out + chunk(b"IDAT", pixels) + chunk(b"IEND", b"")


def jpeg(w=390, h=844, exif=b"Exif\0\0made-up gps"):
    def seg(m, d):
        return bytes((0xFF, m)) + struct.pack(">H", len(d) + 2) + d
    return (b"\xff\xd8" + seg(0xE1, exif) + seg(0xDB, b"\0" * 65)
            + seg(0xC0, bytes([8]) + struct.pack(">HH", h, w) + bytes([1, 1, 0x11, 0])) + seg(0xDA, bytes([1, 1, 0, 0, 63, 0]))
            + b"\x12\xff\x00\x34\xff\xd0\x56\xff\xd9" + b"trailing made-up thumbnail")


def webp(w=390, h=844, exif=b"Exif made-up gps"):
    vp8 = bytes([0x10, 2, 0, 0x9D, 1, 0x2A]) + struct.pack("<HH", w, h) + b"\0" * 8
    body = b"WEBP" + P._riff_chunk(b"VP8 ", vp8) + P._riff_chunk(b"EXIF", exif)
    return b"RIFF" + struct.pack("<I", len(body)) + body


def crop_of(w, h, shape_h=0.8):
    """A crop box of height `shape_h` in the drawing's shape for a picture `w` by `h`."""
    return {"x": 0.1, "y": 0.05, "w": shape_h * (13 / 28) * (h / w), "h": shape_h}


class Pictures(ServerCase):
    def raw(self, method, path, body=None, headers=None, client=None):
        c = client or self.c
        return c.request(method, path, body, headers=headers)

    def put(self, car, version, data, crop=None, headers=None, client=None):
        q = f"?version={version}" + (f"&crop={crop}" if crop else "")
        return self.raw("PUT", f"/api/v1/cars/{car}/picture{q}", data,
                        headers=headers or {"Content-Type": "image/png"}, client=client)

    def version(self, car):
        return self.c.get(f"/api/v1/cars/{car}")["version"]

    def watch_of(self, name, cars):
        pw = "made-up-pass-9"
        self.c.json("POST", "/api/v1/accounts", {"name": name, "password": pw, "role": "watch", "cars": cars,
                                                 "confirm_password": "sentry-mate-dev"}, expect=201)
        w = self.server.client()
        w.cookie = "sentry-mate=out"
        w.json("POST", "/api/v1/session", {"name": name, "password": pw})
        return w

    # ---------------------------------------------------------------- the seeded scene
    def test_placeholder_png_with_etag_and_304(self):
        d = self.c.get("/api/v1/cars/c2")
        p = d["picture"]
        self.assertEqual((p["width"], p["height"], p["etag"]), (390, 844, P.PLACEHOLDER_ETAG))
        self.assertEqual(p["crop"], P.fit_crop(390, 844))
        self.assertEqual(P.crop_problem(p["crop"], 390, 844), None)
        st, hd, raw = self.raw("GET", "/api/v1/cars/c2/picture")
        self.assertEqual(st, 200)
        self.assertEqual(hd["content-type"], "image/png")
        self.assertTrue(raw.startswith(b"\x89PNG\r\n\x1a\n"))
        self.assertEqual(hd["etag"], f'"{p["etag"]}"')
        self.assertEqual(hd["cache-control"], "private, no-cache")
        self.assertEqual(hd["x-content-type-options"], "nosniff")
        self.assertEqual(hd["content-disposition"], 'inline; filename="car.png"')
        for inm in (f'"{p["etag"]}"', f'W/"{p["etag"]}"', "*", f'"zzz", "{p["etag"]}"'):
            st, hd, raw = self.raw("GET", "/api/v1/cars/c2/picture", headers={"If-None-Match": inm})
            self.assertEqual((st, raw), (304, b""), inm)
            self.assertEqual(hd["etag"], f'"{p["etag"]}"')
        st, hd, raw = self.raw("GET", "/api/v1/cars/c2/picture", headers={"If-None-Match": '"p0000000000000000"'})
        self.assertEqual(st, 200)
        # the made-up picture is a valid, clean file of its own size
        self.assertEqual(P.clean(raw)[:3], ("png", 390, 844))

    def test_the_cars_without_one(self):
        self.assertIsNone(self.c.get("/api/v1/cars/c1")["picture"])
        self.c.error("GET", "/api/v1/cars/c1/picture", 404, "no_picture")
        # the lists do not carry it
        for item in self.c.get("/api/v1/cars")["items"]:
            self.assertNotIn("picture", item)

    def test_paint_color_shows_in_the_config(self):
        c1 = self.c.get("/api/v1/cars/c1")["config"]
        self.assertEqual(c1["paint"]["value"], "Stealth Grey")
        self.assertEqual(c1["paint_color"], {"value": None, "source": None, "sources": []})
        c3 = self.c.get("/api/v1/cars/c3")["config"]
        self.assertEqual(c3["paint"]["value"], "Midnight Silver")
        self.assertEqual(c3["paint_color"], {"value": P.OWNER_COLOUR, "source": "owner", "sources": []})

    def test_paint_color_must_be_hex(self):
        v = self.version("c1")
        for bad in ("green", "#12345", "#1234567", "123456", "#12345g", ""):
            e, _ = self.c.error("PATCH", "/api/v1/cars/c1", 422, "invalid",
                                {"version": v, "config": {"paint_color": bad}})
            self.assertEqual(e["fields"]["config.paint_color"], "A colour as #rrggbb, or null.", bad)
        self.c.error("PATCH", "/api/v1/cars/c1", 400, "bad_input", {"version": v, "config": {"paint_color": 5}})
        d = self.c.json("PATCH", "/api/v1/cars/c1", {"version": v, "config": {"paint_color": "#A0b1C2"}})
        self.assertEqual(d["config"]["paint_color"], {"value": "#a0b1c2", "source": "owner", "sources": []})
        d = self.c.json("PATCH", "/api/v1/cars/c1", {"version": v + 1, "config": {"paint_color": None}})
        self.assertEqual(d["config"]["paint_color"], {"value": None, "source": None, "sources": []})

    # ---------------------------------------------------------------- who may do what
    def test_watch_hidden_car_404(self):
        w = self.watch_of("watch-one", ["c1"])
        hidden = w.error("GET", "/api/v1/cars/c2/picture", 404, "no_such_car")[0]
        unknown = w.error("GET", "/api/v1/cars/c99/picture", 404, "no_such_car")[0]
        self.assertEqual(hidden, unknown)
        w.error("GET", "/api/v1/cars/c1/picture", 404, "no_picture")

    def test_watch_cannot_put(self):
        w = self.watch_of("watch-two", ["c1", "c3"])
        v = self.version("c3")
        st, hd, raw = self.put("c3", v, png(), client=w)
        self.assertEqual((st, json.loads(raw)["error"]["code"]), (403, "not_allowed"))
        e, _ = w.error("PATCH", "/api/v1/cars/c3/picture", 403, "not_allowed",
                       {"version": v, "crop": {"x": 0, "y": 0, "w": 1, "h": 1}})
        w.error("DELETE", f"/api/v1/cars/c3/picture?version={v}", 403, "not_allowed")
        self.assertEqual(self.version("c3"), v)

    def test_admin_of_some_cars_cannot_touch_another_car(self):
        a = self.limited_admin("some", ["c1"])
        for method, body in (("PUT", png()), ("PATCH", {"version": 1, "crop": {"x": 0, "y": 0, "w": 1, "h": 1}}),
                             ("DELETE", None)):
            st, hd, raw = a.request(method, "/api/v1/cars/c2/picture?version=1", body,
                                    headers={"Content-Type": "image/png"} if method == "PUT" else None)
            self.assertEqual((st, json.loads(raw)["error"]["code"]), (404, "no_such_car"), method)
        self.assertEqual(a.request("GET", "/api/v1/cars/c2/picture")[0], 404)

    def test_csrf_header_is_needed(self):
        st, hd, raw = self.c.request("PUT", "/api/v1/cars/c1/picture?version=1", png(), csrf=False,
                                     headers={"Content-Type": "image/png"})
        self.assertEqual((st, json.loads(raw)["error"]["code"]), (403, "csrf"))

    # ---------------------------------------------------------------- what is accepted and kept
    def test_bad_type_415(self):
        v = self.version("c1")
        for what, data in (("html", b"<html></html>"), ("svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
                           ("gif", b"GIF89a\x01\x00\x01\x00"), ("pdf", b"%PDF-1.4"), ("empty", b"")):
            st, hd, raw = self.put("c1", v, data)
            self.assertEqual((st, json.loads(raw)["error"]["code"]), (415, "picture_type"), what)
        # a picture that is damaged, animated, too small or too thin is another answer
        whole = png()
        animated = png(text=b"")[:33] + chunk(b"acTL", b"\0\0\0\2\0\0\0\0") + png(text=b"")[33:]
        for what, data in (("cut", whole[:-9]), ("tiny", png(10, 10)), ("thin", png(64, 4000)), ("animated", animated),
                           ("bad checksum", whole[:40] + bytes([whole[40] ^ 0xFF]) + whole[41:])):
            st, hd, raw = self.put("c1", v, data)
            e = json.loads(raw)["error"]
            self.assertEqual((st, e["code"]), (422, "picture_invalid"), what)
            self.assertIsInstance(e["fields"]["body"], str, what)
        self.assertEqual(self.version("c1"), v, "nothing was kept")

    def test_a_jpeg_with_a_second_frame_header_is_refused(self):
        v = self.version("c1")

        def seg(m, d):
            return bytes((0xFF, m)) + struct.pack(">H", len(d) + 2) + d

        def sof(w, h):
            return seg(0xC0, bytes([8]) + struct.pack(">HH", h, w) + bytes([1, 1, 0x11, 0]))
        scan = seg(0xDA, bytes([1, 1, 0, 0, 63, 0])) + b"\x12\x34"
        tables = b"\xff\xd8" + seg(0xDB, b"\0" * 65)
        for what, data in (("after a scan", tables + sof(65000, 65000) + scan + sof(1000, 2000) + scan + b"\xff\xd9"),
                           ("before the scan", tables + sof(65000, 65000) + sof(1000, 2000) + scan + b"\xff\xd9")):
            st, hd, raw = self.put("c1", v, data)
            self.assertEqual((st, json.loads(raw)["error"]["code"]), (422, "picture_invalid"), what)
        self.assertEqual(self.version("c1"), v, "nothing was kept")
        st, hd, raw = self.put("c1", v, tables + sof(1000, 2000) + scan + b"\xff\xd9")
        self.assertEqual(st, 200)
        # clean up: c1 has no picture again, as the other tests of this class expect
        self.addCleanup(lambda: self.c.json("DELETE", f"/api/v1/cars/c1/picture?version={self.version('c1')}"))

    def test_over_one_mib_413(self):
        # (a body of 1 MiB and a byte is refused by its Content-Length alone, before any of it is read)
        v = self.version("c1")
        conn = http.client.HTTPConnection("127.0.0.1", self.server.port, timeout=30)
        conn.putrequest("PUT", f"/api/v1/cars/c1/picture?version={v}")
        for k, val in (("Content-Length", str((1 << 20) + 1)), ("X-Sentry-Mate", "1"), ("Cookie", self.c.cookie or ""),
                       ("Content-Type", "image/png")):
            conn.putheader(k, val)
        conn.endheaders()
        r = conn.getresponse()
        err = json.loads(r.read())["error"]
        conn.close()
        self.assertEqual((r.status, err["code"]), (413, "too_large"))
        # just under it is read (and found to be no picture)
        st, hd, raw = self.put("c1", v, b"\x89PNG\r\n\x1a\n" + b"\0" * ((1 << 20) - 100))
        self.assertEqual((st, json.loads(raw)["error"]["code"]), (422, "picture_invalid"))

    def test_the_type_is_the_files_own_and_its_metadata_is_dropped(self):
        a = self.limited_admin("pics", ["c1"])
        # the version of c1 as this class's other tests left it
        gps = b"made-up gps"
        for data, mime in ((png(text=b"Exif\0made-up gps"), "image/png"), (jpeg(), "image/jpeg"), (webp(), "image/webp")):
            for said in ("text/html", "application/json", "image/gif"):
                v = a.get("/api/v1/cars/c1")["version"]
                st, hd, raw = self.put("c1", v, data, headers={"Content-Type": said}, client=a)
                self.assertEqual(st, 200, (mime, said, raw[:200]))
                st, hd, raw = self.raw("GET", "/api/v1/cars/c1/picture", client=a)
                self.assertEqual(hd["content-type"], mime)
                self.assertNotIn(gps, raw)
                self.assertNotIn(b"Exif", raw)
                self.assertNotIn(b"trailing", raw)
        # clean up: c1 has no picture again, as the other tests of this class expect
        v = a.get("/api/v1/cars/c1")["version"]
        a.json("DELETE", f"/api/v1/cars/c1/picture?version={v}")

    def test_the_kept_jfif_adobe_and_vp8x_parts_keep_their_fixed_bytes_only(self):
        def seg(m, d):
            return bytes((0xFF, m)) + struct.pack(">H", len(d) + 2) + d
        jfif = b"JFIF\0\x01\x02\x01\0\x48\0\x48\x04\x04" + b"made-up thumbnail pixels"
        adobe = b"Adobe\0\x64\0\0\0\0\x01" + b"made-up trailing bytes"
        body = (seg(0xDB, b"\0" * 65) + seg(0xC0, bytes([8]) + struct.pack(">HH", 844, 390) + bytes([1, 1, 0x11, 0]))
                + seg(0xDA, bytes([1, 1, 0, 0, 63, 0])) + b"\x12\x34\xff\xd9")
        kind, w, h, out = P.clean(b"\xff\xd8" + seg(0xE0, jfif) + seg(0xEE, adobe) + body)
        self.assertEqual((kind, w, h), ("jpeg", 390, 844))
        self.assertNotIn(b"made-up", out)
        # (the kept JFIF segment is 18 bytes: its marker, length 16 and the fixed 14 with no thumbnail)
        self.assertEqual(out[2:20], b"\xff\xe0\x00\x10JFIF\0\x01\x02\x01\0\x48\0\x48\0\0")
        self.assertEqual(out[20:36], b"\xff\xee\x00\x0eAdobe\0\x64\0\0\0\0\x01")
        self.assertEqual(P.clean(out)[3], out, "cleaning a clean file changes nothing")
        # a JFIF segment too short for its fixed part, and an Adobe one too short for its twelve, are dropped
        kind, w, h, out = P.clean(b"\xff\xd8" + seg(0xE0, jfif[:12]) + seg(0xEE, adobe[:8]) + body)
        self.assertNotIn(b"JFIF", out)
        self.assertNotIn(b"Adobe", out)
        # a VP8X chunk with bytes after its ten
        vp8x = bytes([0x10, 0, 0, 0]) + (389).to_bytes(3, "little") + (843).to_bytes(3, "little") + b"made-up tail"
        vp8 = bytes([0x10, 2, 0, 0x9D, 1, 0x2A]) + struct.pack("<HH", 390, 844) + b"\0" * 8
        riff_body = b"WEBP" + P._riff_chunk(b"VP8X", vp8x) + P._riff_chunk(b"VP8 ", vp8)
        kind, w, h, out = P.clean(b"RIFF" + struct.pack("<I", len(riff_body)) + riff_body)
        self.assertEqual((kind, w, h), ("webp", 390, 844))
        self.assertNotIn(b"made-up", out)
        at = out.index(b"VP8X")
        self.assertEqual(struct.unpack("<I", out[at + 4:at + 8])[0], 10)
        self.assertEqual(P.clean(out)[3], out)

    def test_put_get_patch_delete_with_versions_and_audit(self):
        v = self.version("c3")
        data = png(text=b"Comment\0made up")
        # a stale version changes nothing
        e, _ = self.c.error("PUT", f"/api/v1/cars/c3/picture?version={v + 5}", 409, "stale_version", data,
                            headers={"Content-Type": "image/png"})
        self.assertEqual(e["version"], v)
        self.assertIsNone(self.c.get("/api/v1/cars/c3")["picture"])
        self.c.error("PUT", "/api/v1/cars/c3/picture", 400, "bad_input", data, headers={"Content-Type": "image/png"})
        # put: the whole picture
        st, hd, raw = self.put("c3", v, data)
        self.assertEqual(st, 200, raw[:200])
        d = json.loads(raw)
        self.assertEqual((d["version"], d["picture"]["width"], d["picture"]["crop"]), (v + 1, 390, P.fit_crop(390, 844)))
        etag = d["picture"]["etag"]
        self.assertEqual(etag, P.etag_of(P.clean(data)[3]))
        self.assertNotIn(b"Comment", self.raw("GET", "/api/v1/cars/c3/picture")[2])
        # patch: the crop moves, the etag stays
        crop = crop_of(390, 844)
        d = self.c.json("PATCH", "/api/v1/cars/c3/picture", {"version": v + 1, "crop": crop})
        self.assertEqual((d["version"], d["picture"]["etag"], d["picture"]["crop"]), (v + 2, etag, crop))
        self.c.error("PATCH", "/api/v1/cars/c3/picture", 409, "stale_version", {"version": v + 1, "crop": crop})
        self.c.error("PATCH", "/api/v1/cars/c3/picture", 400, "bad_input", {"version": v + 2, "crop": crop, "more": 1})
        self.c.error("PATCH", "/api/v1/cars/c3/picture", 400, "bad_input", {"version": v + 2, "crop": {"x": 0, "y": 0}})
        # a new file with its crop
        st, hd, raw = self.put("c3", v + 2, png(pixels=b"other made-up pixels"), crop=",".join(str(crop[k]) for k in "xywh"))
        self.assertEqual(st, 200, raw[:200])
        d = json.loads(raw)
        self.assertNotEqual(d["picture"]["etag"], etag)
        self.assertEqual(d["picture"]["crop"], crop)
        # delete
        self.c.error("DELETE", "/api/v1/cars/c3/picture", 400, "bad_input")
        self.c.error("DELETE", f"/api/v1/cars/c3/picture?version={v + 2}", 409, "stale_version")
        d = self.c.json("DELETE", f"/api/v1/cars/c3/picture?version={v + 3}")
        self.assertEqual((d["picture"], d["version"]), (None, v + 4))
        self.c.error("GET", "/api/v1/cars/c3/picture", 404, "no_picture")
        self.c.error("DELETE", f"/api/v1/cars/c3/picture?version={v + 4}", 404, "no_picture")
        self.c.error("PATCH", "/api/v1/cars/c3/picture", 404, "no_picture", {"version": v + 4, "crop": crop})
        # every change is in the audit log, in words
        rows = [r for r in self.c.get("/api/v1/audit?limit=200")["items"] if r["car"] == "c3"
                and r["action"].startswith("car-picture")]
        said = sorted((r["action"], r["target"], r["summary"]) for r in rows)
        self.assertEqual(said, [("car-picture-changed", "car:c3", "Changed Atlas's picture."),
                                ("car-picture-changed", "car:c3", "Changed Atlas's picture."),
                                ("car-picture-changed", "car:c3", "Changed Atlas's picture."),
                                ("car-picture-removed", "car:c3", "Removed Atlas's picture.")])

    def test_crop_rules(self):
        data = png()
        v = self.version("c1")
        # 13:28 to 2 % in the picture's own pixels, and some of the picture covered
        for bad in ("0,0,1,0.5", "1,2,3", "a,b,c,d", "0,0,1,NaN", "-17,0,0.8,0.8", "0,0,0.01,0.02", "5,0,0.8038,0.8"):
            st, hd, raw = self.put("c1", v, data, crop=bad)
            self.assertEqual((st, json.loads(raw)["error"]["code"]), (422, "invalid"), bad)
            self.assertIn("crop", json.loads(raw)["error"]["fields"], bad)
        self.assertIsNone(self.c.get("/api/v1/cars/c1")["picture"])
        w = 0.8 * (13 / 28) * (844 / 390)
        st, hd, raw = self.put("c1", v, data, crop=f"0.1,0.05,{w},0.8")
        self.assertEqual(st, 200, raw[:200])
        # too far off the drawing's shape, just inside the 2 % slack
        crop = {"x": 0, "y": 0, "w": w * 1.019, "h": 0.8}
        self.c.json("PATCH", "/api/v1/cars/c1/picture", {"version": v + 1, "crop": crop})
        crop["w"] = w * 1.03
        self.c.error("PATCH", "/api/v1/cars/c1/picture", 422, "invalid", {"version": v + 2, "crop": crop})
        self.c.json("DELETE", f"/api/v1/cars/c1/picture?version={v + 2}")
        # the rules as functions: the whole picture of any size is a valid box
        for pw, ph in ((390, 844), (2000, 1000), (1000, 1000), (64, 384), (384, 64), (4000, 4000)):
            self.assertIsNone(P.crop_problem(P.fit_crop(pw, ph), pw, ph), (pw, ph))
        self.assertEqual(P.parse_crop("0.1, 0.2,0.3,0.4"), {"x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4})
        for bad in ("", "1,2,3", "1,2,3,4,5", "a,b,c,d", "1,2,3,nan", "1,2,3,inf"):
            self.assertIsNone(P.parse_crop(bad), bad)


class NoPictures(ServerCase):
    server_args = {"car_pictures": "none"}

    def test_scene_none(self):
        for car in ("c1", "c2", "c3"):
            d = self.c.get(f"/api/v1/cars/{car}")
            self.assertIsNone(d["picture"])
            self.assertEqual(d["config"]["paint_color"], {"value": None, "source": None, "sources": []})
            self.c.error("GET", f"/api/v1/cars/{car}/picture", 404, "no_picture")


class BrokenPicture(ServerCase):
    server_args = {"car_pictures": "broken"}

    def test_scene_broken(self):
        d = self.c.get("/api/v1/cars/c2")
        self.assertEqual(d["picture"]["etag"], P.PLACEHOLDER_ETAG, "the car says it has one")
        self.c.error("GET", "/api/v1/cars/c2/picture", 500, "server_error")
        self.assertEqual(self.c.get("/api/v1/cars/c3")["config"]["paint_color"]["value"], P.OWNER_COLOUR)
