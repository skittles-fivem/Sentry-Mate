"""A car's top-down picture (docs/ui-api.md, "Fleet and cars"): /api/v1/cars/{car}/picture.

GET gives the bytes to every account that sees the car (the router has checked it); PUT, PATCH and DELETE are an
admin's, each carrying the car's `version` (the picture is part of it), writing its own audit entry and answering the
car as PATCH /cars/{car} does. The type is read from the first bytes, the upload is cleaned and checked as the real
server does (mockapi/picture.py), and `--car-pictures broken` makes the seeded picture unreadable (a 500).
"""

from __future__ import annotations

from ..conventions import Response
from ..errors import ApiError, bad_input, invalid, not_found, stale_version
from .. import picture as P
from .fleet import car_detail


def _version(req):
    v = req.int_param("version")
    if v is None:
        raise bad_input({"version": "Required: the version you loaded."})
    return v


def _named(req, etag):
    """Whether the request's If-None-Match names the tag (quoted, weak or a star)."""
    inm = req.headers.get("If-None-Match") or ""
    return any(t.strip() == "*" or t.strip().removeprefix("W/").strip('"') == etag for t in inm.split(","))


def get_picture(req):
    p = req.store.car_pictures.get(req.car)
    if not p:
        raise not_found("no_picture", "This car has no picture.")
    if p.get("broken"):
        raise ApiError(500, "server_error", "The server had a problem with this request. Try again in a moment.")
    headers = {"ETag": f'"{p["etag"]}"', "Cache-Control": "private, no-cache"}
    if _named(req, p["etag"]):
        return Response(304, b"", None, headers)
    headers["Content-Disposition"] = f'inline; filename="car.{P.EXT[p["kind"]]}"'
    data = p["bytes"] if p["bytes"] is not None else P.placeholder_png()
    return Response(200, data, P.MIME[p["kind"]], headers)


def _changed(req, meta, words, code):
    req.store.record(req.account, code, f"car:{req.car}", f"{words} {meta['name']}'s picture.")
    return car_detail(req)


def put_picture(req):
    st, cid = req.store, req.car
    version = _version(req)
    text = req.q("crop")
    crop = None
    if text is not None:
        crop = P.parse_crop(text)
        if crop is None:
            raise invalid({"crop": "Send x,y,w,h as four numbers."})
    kind, w, h, data = P.clean(req.body)
    crop = crop or P.fit_crop(w, h)
    problem = P.crop_problem(crop, w, h)
    if problem:
        raise invalid({"crop": problem})
    meta = st.car_meta(cid)
    if version != meta["version"]:
        raise stale_version(meta["version"])
    with st.lock:
        st.car_pictures[cid] = {"kind": kind, "etag": P.etag_of(data), "width": w, "height": h, "crop": crop,
                                "updated_ms": req.now, "bytes": data, "broken": False}
        st.car_over.setdefault(cid, {})["version"] = meta["version"] + 1
    return _changed(req, meta, "Changed", "car-picture-changed")


def patch_picture(req):
    st, cid = req.store, req.car
    body = req.json()
    unknown = {k: "Unknown field." for k in body if k not in ("version", "crop")}
    if unknown:
        raise bad_input(unknown)
    meta = st.car_meta(cid)
    req.version_check(meta["version"])
    crop = P.crop_from_json(body.get("crop"))
    if crop is None:
        raise bad_input({"crop": 'Send { "x", "y", "w", "h" } as numbers.'})
    p = st.car_pictures.get(cid)
    if not p:
        raise not_found("no_picture", "This car has no picture.")
    problem = P.crop_problem(crop, p["width"], p["height"])
    if problem:
        raise invalid({"crop": problem})
    with st.lock:
        p["crop"], p["updated_ms"] = crop, req.now
        st.car_over.setdefault(cid, {})["version"] = meta["version"] + 1
    return _changed(req, meta, "Changed", "car-picture-changed")


def delete_picture(req):
    st, cid = req.store, req.car
    version = _version(req)
    meta = st.car_meta(cid)
    if version != meta["version"]:
        raise stale_version(meta["version"])
    if cid not in st.car_pictures:
        raise not_found("no_picture", "This car has no picture.")
    with st.lock:
        del st.car_pictures[cid]
        st.car_over.setdefault(cid, {})["version"] = meta["version"] + 1
    return _changed(req, meta, "Removed", "car-picture-removed")


def register(router):
    router.add("/api/v1/cars/{car}/picture", GET=get_picture, PUT=put_picture, PATCH=patch_picture,
               DELETE=delete_picture, admin=("PUT", "PATCH", "DELETE"))
