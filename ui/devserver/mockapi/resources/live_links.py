"""A car's live link (docs/ui-api.md, "Integrations: Live links"): where its CAN Bridge streams the car's values as
each CAN frame is seen, with a token of its own, separate from the upload tokens. One per car.

As the real server: making one asks for the admin's own password again (and the code with two-step sign-in on); the
token is answered once, in the whole link, and only its SHA-256 is kept; a new link of a car stops its older one; an
admin of some cars sees and changes only their cars' links. The stream itself (`/api/can/live`) is on the real
server's upload port only: the dev server has none.
"""

from __future__ import annotations

import hashlib
import secrets

from ..errors import ApiError, invalid
from .integrations import bridge_address, cert_sha256
from .tesla import _only, reconfirm

PATH = "/api/can/live"
BASE = "/api/v1/integrations/live-links"


def _state(st):
    if not hasattr(st, "live_links"):
        st.live_links = {}
    return st.live_links


def _name(st, cid):
    try:
        return st.car_meta(cid).get("name") or None
    except Exception:  # noqa: BLE001 - a car that went: no name
        return None


def _pin(st):
    sha = cert_sha256(st)
    return f"cert:{sha.replace(':', '').lower()}" if sha else None


def view(req):
    st = req.store
    links = [{"car": {"id": cid, "name": _name(st, cid)}, "made_ms": link["made_ms"]}
             for cid, link in sorted(_state(st).items(), key=lambda kv: (len(kv[0]), kv[0]))
             if req.ds.exists(cid) and st.sees(req.account, cid)]
    address = bridge_address(req)
    return {"links": links, "address": address.replace("/api/can/logs", PATH) if address else None, "pin": _pin(st)}


def get(req):
    return view(req)


def post(req):
    body = req.json()
    _only(body, ("car", "confirm_password", "code"))
    cid = body.get("car")
    if not isinstance(cid, str) or not req.ds.exists(cid) or not req.store.sees(req.account, cid):
        raise invalid({"car": "There is no such car, or your account may not see it."})
    reconfirm(req, body)
    st = req.store
    token = "sml_" + secrets.token_urlsafe(32)
    links = _state(st)
    was = cid in links
    with st.lock:
        links[cid] = {"token_sha256": hashlib.sha256(token.encode()).hexdigest(), "made_ms": req.now,
                      "made_by": req.account["name"]}
        st.rev += 1
    name = _name(st, cid) or f"car {cid}"
    st.record(req.account, "live-link-made", f"live-link:{cid}",
              f"Made a live link for {name}{' (a new token: the older link stops working)' if was else ''}.")
    out = view(req)
    link = f"{out['address']}?token={token}" if out["address"] else ""
    if link and out["pin"]:
        link += f"&pin={out['pin']}"
    out.update({"car": {"id": cid, "name": _name(st, cid)}, "token": token, "link": link, "_created": True})
    return out


def delete(req):
    cid = req.params["car"]
    st = req.store
    links = _state(st)
    if not req.ds.exists(cid) or not st.sees(req.account, cid):
        raise ApiError(404, "no_such_car", "There is no such car, or your account may not see it.")
    if cid not in links:
        raise ApiError(404, "no_link", "This car has no live link.")
    with st.lock:
        del links[cid]
        st.rev += 1
    st.record(req.account, "live-link-off", f"live-link:{cid}",
              f"Turned the live link of {_name(st, cid) or f'car {cid}'} off: its token no longer works.")
    return view(req)


def register(router):
    router.add(BASE, GET=get, POST=post, admin=("GET", "POST"))
    router.add(BASE + "/{car}", DELETE=delete, admin=("DELETE",))
