"""A car's top-down picture in the dev server: what is accepted and how it is cleaned (the real server's
crates/engine/src/car_picture.rs, in Python), the crop box rules (shared with ui/packs/instrument/web/pages/
car-picture-math.js), the made-up placeholder picture the seeded car has, and the seeding of the scenes
(--car-pictures).

The placeholder is drawn here, pixel row by pixel row, with the standard library alone: a made-up blue car seen from
above on a light background with a made-up phone's status bar over it. Nothing of any maker's artwork is in it. Its
wheels, glass and body lie where the drawn car of Settings: Cars puts its own under the crop box the seeded car has, so
the outlines of its fit dialog line up.
"""

from __future__ import annotations

import functools
import hashlib
import math
import struct
import zlib

from .errors import ApiError
from .util import DAY

MIN_SIDE, MAX_SIDE, MAX_PIXELS, MAX_RATIO = 64, 4096, 16_000_000, 6
ASPECT = 13 / 28
SLACK = 0.02
MIME = {"png": "image/png", "jpeg": "image/jpeg", "webp": "image/webp"}
EXT = {"png": "png", "jpeg": "jpg", "webp": "webp"}

CUT = "The file is cut short or damaged."
SIZE = "The picture must be 64 to 4096 pixels on each side, and at most 16 million pixels in all."
RATIO = "The picture must not be more than 6 times longer than it is wide, or the reverse."
ANIMATED = "An animated picture is not accepted: send a still one."


def refused(message):
    """422 picture_invalid, the words in `fields.body`."""
    return ApiError(422, "picture_invalid", message, fields={"body": message})


def not_a_picture():
    return ApiError(415, "picture_type", "The picture must be a PNG, JPEG or WebP file.")


def etag_of(data):
    return "p" + hashlib.sha256(data).hexdigest()[:16]


def kind_of(b):
    """png, jpeg or webp from the first bytes alone (never what a client called it); None for any other file."""
    if b.startswith(b"\x89PNG\r\n\x1a\n"):
        return "png"
    if b.startswith(b"\xff\xd8\xff"):
        return "jpeg"
    if len(b) >= 12 and b[:4] == b"RIFF" and b[8:12] == b"WEBP":
        return "webp"
    return None


# ------------------------------------------------------------------ the three walkers


def _png(b):
    out = bytearray(b[:8])
    at, dims, data_seen, ended = 8, None, False, False
    while at < len(b):
        if len(b) - at < 12:
            raise refused(CUT)
        n = struct.unpack(">I", b[at:at + 4])[0]
        kind = b[at + 4:at + 8]
        end = at + 12 + n
        if end > len(b):
            raise refused(CUT)
        if zlib.crc32(b[at + 4:at + 8 + n]) != struct.unpack(">I", b[at + 8 + n:end])[0]:
            raise refused(CUT)
        if (dims is None) != (kind == b"IHDR"):
            raise refused(CUT)
        if kind == b"IHDR":
            if n != 13:
                raise refused(CUT)
            dims = struct.unpack(">II", b[at + 8:at + 16])
            out += b[at:end]
        elif kind in (b"acTL", b"fcTL", b"fdAT"):
            raise refused(ANIMATED)
        elif kind in (b"PLTE", b"tRNS", b"gAMA", b"cHRM", b"sRGB"):
            out += b[at:end]
        elif kind == b"IDAT":
            data_seen = True
            out += b[at:end]
        elif kind == b"IEND":
            out += b[at:end]
            ended = True
            break
        at = end
    if dims is None or not ended or not data_seen:
        raise refused(CUT)
    return dims[0], dims[1], bytes(out)


def _jpeg(b):
    out = bytearray(b"\xff\xd8")
    at, dims, scans = 2, None, 0
    while True:
        if b[at:at + 1] != b"\xff":
            raise refused(CUT)
        while b[at:at + 1] == b"\xff":
            at += 1
        if at >= len(b):
            raise refused(CUT)
        m = b[at]
        at += 1
        if m == 0xD9:
            if dims is None or scans == 0:
                raise refused("The picture has no image in it.")
            out += b"\xff\xd9"
            break
        if m in (0x00, 0x01) or 0xD0 <= m <= 0xD8:
            raise refused(CUT)
        if len(b) < at + 2:
            raise refused(CUT)
        n = struct.unpack(">H", b[at:at + 2])[0]
        if n < 2 or at + n > len(b):
            raise refused(CUT)
        end = at + n
        seg = b[at + 2:end]
        fixed = None
        if m in (0xC0, 0xC1, 0xC2):
            # one frame header only (a decoder sets the image up from the first one, so a second would let the size
            # that was checked differ from the size that is drawn)
            if len(seg) < 6 or dims is not None:
                raise refused(CUT)
            dims = (struct.unpack(">H", seg[3:5])[0], struct.unpack(">H", seg[1:3])[0])
            keep = True
        elif m in (0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF):
            raise refused("This kind of JPEG is not accepted: send a baseline or progressive one.")
        elif m in (0xC4, 0xDB, 0xDD, 0xDA):
            keep = True
        elif m == 0xE0 and len(seg) >= 14 and seg.startswith(b"JFIF\0"):
            # the fixed 14 bytes with no thumbnail: "JFIF\0", version, units, densities, then 0 x 0
            fixed = bytes(seg[:12]) + b"\0\0"
            keep = True
        elif m == 0xEE and len(seg) >= 12 and seg.startswith(b"Adobe"):
            # "Adobe", version, two flags words, the colour transform
            fixed = bytes(seg[:12])
            keep = True
        else:
            keep = False
        if fixed is not None:
            out += bytes((0xFF, m)) + struct.pack(">H", len(fixed) + 2) + fixed
        elif keep:
            out += bytes((0xFF, m)) + b[at:end]
        at = end
        if m == 0xDA:
            if dims is None:
                raise refused("The picture has no frame header.")
            scans += 1
            start = at
            while True:
                i = b.find(b"\xff", at)
                if i < 0 or i + 1 >= len(b):
                    raise refused(CUT)
                at = i
                nxt = b[i + 1]
                if nxt == 0x00 or 0xD0 <= nxt <= 0xD7:
                    at = i + 2
                elif nxt == 0xFF:
                    at = i + 1
                else:
                    break
            out += b[start:at]
    return dims[0], dims[1], bytes(out)


def _riff_chunk(name, data):
    pad = b"\0" if len(data) % 2 else b""
    return name + struct.pack("<I", len(data)) + data + pad


def _webp(b):
    if len(b) < 20:
        raise refused(CUT)
    riff = struct.unpack("<I", b[4:8])[0]
    if riff < 12 or riff + 8 > len(b):
        raise refused(CUT)
    b = b[:riff + 8]
    at, canvas, image, kept = 12, None, None, []
    while at < len(b):
        if len(b) - at < 8:
            raise refused(CUT)
        name = b[at:at + 4]
        size = struct.unpack("<I", b[at + 4:at + 8])[0]
        end = at + 8 + size
        nxt = end + (size & 1)
        if nxt > len(b):
            raise refused(CUT)
        data = b[at + 8:end]
        if name in (b"ANIM", b"ANMF"):
            raise refused(ANIMATED)
        if name == b"VP8X":
            if kept or len(data) < 10:
                raise refused(CUT)
            if data[0] & 0x02:
                raise refused(ANIMATED)
            canvas = (int.from_bytes(data[4:7], "little") + 1, int.from_bytes(data[7:10], "little") + 1)
            # the ten fixed bytes only, with no ICC profile, EXIF or XMP flag
            kept.append((name, bytes([data[0] & ~(0x20 | 0x08 | 0x04) & 0xFF]) + data[1:10]))
        elif name == b"ALPH" and canvas is not None:
            kept.append((name, data))
        elif name == b"VP8 ":
            if image is not None or len(data) < 10 or data[3:6] != b"\x9d\x01\x2a":
                raise refused(CUT)
            image = (struct.unpack("<H", data[6:8])[0] & 0x3FFF, struct.unpack("<H", data[8:10])[0] & 0x3FFF)
            kept.append((name, data))
        elif name == b"VP8L":
            if image is not None or len(data) < 5 or data[0] != 0x2F:
                raise refused(CUT)
            bits = struct.unpack("<I", data[1:5])[0]
            image = ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            kept.append((name, data))
        at = nxt
    if image is None or (canvas is not None and canvas != image):
        raise refused(CUT)
    body = b"WEBP" + b"".join(_riff_chunk(n, d) for n, d in kept)
    return image[0], image[1], b"RIFF" + struct.pack("<I", len(body)) + body


def clean(data):
    """(kind, width, height, cleaned bytes) of an upload, or the error the real server answers with."""
    kind = kind_of(data)
    if kind is None:
        raise not_a_picture()
    w, h, out = {"png": _png, "jpeg": _jpeg, "webp": _webp}[kind](data)
    if not (MIN_SIDE <= w <= MAX_SIDE and MIN_SIDE <= h <= MAX_SIDE) or w * h > MAX_PIXELS:
        raise refused(SIZE)
    if max(w, h) > MAX_RATIO * min(w, h):
        raise refused(RATIO)
    return kind, w, h, out


# ------------------------------------------------------------------ the crop box


def fit_crop(w, h):
    """The 13:28 box that holds the whole picture, centred on it."""
    r = w / h
    if r >= ASPECT:
        ch = r / ASPECT
        return {"x": 0.0, "y": (1 - ch) / 2, "w": 1.0, "h": ch}
    cw = ASPECT / r
    return {"x": (1 - cw) / 2, "y": 0.0, "w": cw, "h": 1.0}


def parse_crop(text):
    """`x,y,w,h` as four finite numbers, else None."""
    parts = text.split(",")
    if len(parts) != 4:
        return None
    try:
        n = [float(p.strip()) for p in parts]
    except ValueError:
        return None
    if not all(math.isfinite(v) for v in n):
        return None
    return dict(zip("xywh", n))


def crop_from_json(v):
    """A crop box of a JSON body ({ x, y, w, h }, numbers), else None."""
    if not isinstance(v, dict) or not all(isinstance(v.get(k), (int, float)) and not isinstance(v.get(k), bool) for k in "xywh"):
        return None
    c = {k: float(v[k]) for k in "xywh"}
    return c if all(math.isfinite(x) for x in c.values()) else None


def crop_problem(c, width, height):
    """The words for a box the server refuses for a picture `width` by `height`, or None (the server's rules)."""
    if abs(c["x"]) > 16 or abs(c["y"]) > 16:
        return "x and y must be from -16 to 16."
    if not (0.02 < c["w"] <= 16 and 0.02 < c["h"] <= 16):
        return "w and h must be over 0.02 and at most 16."
    shape = (c["w"] * width) / (c["h"] * height)
    if abs(shape / ASPECT - 1) > SLACK:
        return "The box must be 13 wide to 28 high, as the drawing is."
    if not (c["x"] < 1 and c["x"] + c["w"] > 0 and c["y"] < 1 and c["y"] + c["h"] > 0):
        return "The box must cover some of the picture."
    return None


def info(p):
    """`picture` of the car's detail: null, or the facts of the kept picture."""
    if not p:
        return None
    return {"etag": p["etag"], "width": p["width"], "height": p["height"], "crop": dict(p["crop"]),
            "updated_ms": p["updated_ms"]}


# ------------------------------------------------------------------ the made-up placeholder

PW, PH = 390, 844
PLACEHOLDER_ETAG = "p" + hashlib.sha256(b"sentry-mate dev server placeholder picture 1").hexdigest()[:16]
_BG, _BAR, _INK = (233, 236, 239), (207, 212, 218), (80, 86, 94)
_BODY, _EDGE, _GLASS, _ROOF = (59, 106, 168), (40, 78, 128), (168, 196, 228), (120, 156, 200)
_WHEEL, _MIRROR, _LIGHT, _HOME = (28, 30, 34), (46, 86, 140), (240, 240, 200), (138, 144, 151)
_WHEELS = ((26, 70), (212, 70), (26, 402), (212, 402))  # the drawing's wheels (car-picture-math.js GEOM): x, y; 22 wide, 58 high


def _png_bytes(width, height, raw):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


@functools.lru_cache(maxsize=1)
def placeholder_png():
    """The made-up picture: a blue car from above in the phone-screenshot frame (390 by 844)."""
    crop = fit_crop(PW, PH)
    sx, sy = crop["w"] * PW / 260, PH / 560      # picture pixels per drawing unit, across and down
    x0 = crop["x"] * PW

    def col(vx):
        return int(round(vx * sx + x0))

    rows = []
    for j in range(PH):
        vy = (j + 0.5) / sy
        row = bytearray(bytes(_BG) * PW)

        def fill(a, b, color):
            a, b = max(0, a), min(PW, b)
            if b > a:
                row[3 * a:3 * b] = bytes(color) * (b - a)

        if j < 44:                                 # a made-up status bar
            fill(0, PW, _BAR)
            if 14 <= j < 24:
                fill(20, 60, _INK)
                fill(330, 365, _INK)
        else:
            for wx, wy in _WHEELS:                 # the wheels, a little larger than the drawing's rings
                if wy - 2 <= vy <= wy + 60:
                    inset = 3 if (vy < wy + 2 or vy > wy + 56) else 0
                    fill(col(wx - 2 + inset), col(wx + 24 - inset), _WHEEL)
            if abs(vy - 196) <= 7:                 # the mirrors
                dx = 12 * math.sqrt(max(0.0, 1 - ((vy - 196) / 7) ** 2))
                fill(col(30 - dx), col(30 + dx), _MIRROR)
                fill(col(230 - dx), col(230 + dx), _MIRROR)
            if 16 <= vy <= 546:                    # the body, a rounded box with an edge
                hw = 90 * math.sqrt(max(0.0, 1 - ((vy - 281) / 265) ** 6))
                if hw > 0:
                    fill(col(130 - hw), col(130 + hw), _EDGE)
                    fill(col(130 - hw + 3), col(130 + hw - 3), _BODY)
            if 150 <= vy <= 206:                   # the windscreen, the roof glass, the rear window
                fill(col(74), col(186), _GLASS)
            elif 206 < vy <= 392:
                fill(col(72), col(188), _ROOF)
            elif 432 <= vy <= 470:
                fill(col(74), col(186), _GLASS)
            if 24 <= vy <= 31:                     # the lights
                fill(col(70), col(100), _LIGHT)
                fill(col(160), col(190), _LIGHT)
            if 826 <= j < 830:                     # a made-up home bar
                fill(140, 250, _HOME)
        rows.append(b"\x00" + bytes(row))
    return _png_bytes(PW, PH, b"".join(rows))


# ------------------------------------------------------------------ the scenes

SCENES = ("some", "none", "broken")
OWNER_COLOUR = "#2e6b4f"


def seed(store, scene, now):
    """--car-pictures: `some` (the default): c2 has the placeholder with its whole-picture crop, and c3's body colour is
    chosen (it wins over the paint c3 reports); c1 has neither, so its drawn car is painted in the paint the car reports.
    `none`: no car has either. `broken`: as `some`, but c2's picture cannot be read (the answer is a 500).
    `every`: as `some`, and c1 has the same picture too (a watch account sees c1 only, so its picture can be seen)."""
    store.car_pictures = {}
    if scene == "none":
        return
    for car in ("c1", "c2") if scene == "every" else ("c2",):
        if store.ds.exists(car):
            store.car_pictures[car] = {"kind": "png", "etag": PLACEHOLDER_ETAG, "width": PW, "height": PH,
                                       "crop": fit_crop(PW, PH), "updated_ms": now - 3 * DAY, "bytes": None,
                                       "broken": scene == "broken"}
    if store.ds.exists("c3"):
        store.car_over.setdefault("c3", {}).setdefault("config", {})["paint_color"] = OWNER_COLOUR
