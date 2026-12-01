"""A car's live stream (docs/ui-api.md, "Integrations: Live links"): where its CAN Bridge streams the car's values as
each CAN frame is seen. The car's upload token opens it while an admin has the car's live stream on (off by default);
a car's live link, with a token of its own, opens it too (older CAN Bridge apps). One link per car.

As the real server: turning a car's live stream on, and making a link, ask for the admin's own password again (and the
code with two-step sign-in on); a link's token is answered once, in the whole link, and only its SHA-256 is kept; a new
link of a car stops its older one; an admin of some cars sees and changes only their cars' streams and links. The
stream itself (`/api/can/live`) is on the real server's upload port only: the dev server has none, so no car has a
newest frame here (`last_frame_ms` null).
"""

from __future__ import annotations

import hashlib
import secrets

from ..errors import ApiError, bad_input, invalid
from .integrations import bridge_address, cert_sha256
from .tesla import _only, reconfirm

PATH = "/api/can/live"
BASE = "/api/v1/integrations/live-links"


def _state(st):
    if not hasattr(st, "live_links"):
        st.live_links = {}
    return st.live_links


def _streams(st):
    if not hasattr(st, "live_streams"):
        st.live_streams = {}
    return st.live_streams


def _name(st, cid):
    try:
        return st.car_meta(cid).get("name") or None
    except Exception:  # noqa: BLE001 - a car that went: no name
        return None


def _pin(st):
    sha = cert_sha256(st)
    return f"cert:{sha.replace(':', '').lower()}" if sha else None


def _order(items):
    return sorted(items, key=lambda kv: (len(kv[0]), kv[0]))


def view(req):
    st = req.store
    seen = lambda cid: req.ds.exists(cid) and st.sees(req.account, cid)  # noqa: E731
    streams = [{"car": {"id": cid, "name": _name(st, cid)}, "since_ms": on["since_ms"], "last_frame_ms": None}
               for cid, on in _order(_streams(st).items()) if seen(cid)]
    links = [{"car": {"id": cid, "name": _name(st, cid)}, "made_ms": link["made_ms"], "last_frame_ms": None}
             for cid, link in _order(_state(st).items()) if seen(cid)]
    address = bridge_address(req)
    return {"streams": streams, "links": links, "address": address.replace("/api/can/logs", PATH) if address else None,
            "pin": _pin(st)}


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


def _car(req):
    cid = req.params["car"]
    if not req.ds.exists(cid) or not req.store.sees(req.account, cid):
        raise ApiError(404, "no_such_car", "There is no such car, or your account may not see it.")
    return cid


def patch(req):
    cid = _car(req)
    body = req.json()
    _only(body, ("stream", "confirm_password", "code"))
    on = body.get("stream")
    if not isinstance(on, bool):
        raise bad_input({"stream": "Required: true or false."})
    if on:
        reconfirm(req, body)
    st = req.store
    streams = _streams(st)
    if (cid in streams) != on:
        with st.lock:
            if on:
                streams[cid] = {"since_ms": req.now, "by": req.account["name"]}
            else:
                del streams[cid]
            st.rev += 1
        name = _name(st, cid) or f"car {cid}"
        if on:
            st.record(req.account, "live-stream-enabled", f"live-link:{cid}",
                      f"Turned the live stream of {name} on: its upload tokens stream its values.")
        else:
            st.record(req.account, "live-stream-disabled", f"live-link:{cid}", f"Turned the live stream of {name} off.")
    return view(req)


def delete(req):
    cid = _car(req)
    st = req.store
    links = _state(st)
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
    router.add(BASE + "/{car}", PATCH=patch, DELETE=delete, admin=("PATCH", "DELETE"))
