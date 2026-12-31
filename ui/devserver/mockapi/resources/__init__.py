"""One module per resource group of docs/ui-api.md. Each has `register(router)`.

To add a resource: write a module here with `register(router)` (copy drives.py for the pattern)
and add it to MODULES below. Every route of docs/ui-api.md is built; tests/test_contract.py
checks that against the document.
"""

from __future__ import annotations

from . import (app_logs, auth, battery, canlogs, car_commands, car_control, car_control_settings, car_picture, charges, drives, feeds, firmware, fleet, fullrebuild, imports, integrations, invoices, link, live,
               live_links, mqtt_broker,
               moving, overview, pi_logs, places, ready, removal, reports, repair, schedules, series, software, stream_deck, system, tesla, teslafi, teslamate,
               timeline, travel, wall_connector)


def SSE(req):  # noqa: N802 - a marker: the HTTP layer streams /api/v1/events itself
    raise RuntimeError("streamed by the HTTP layer")


MODULES = [auth, fleet, car_picture, live, series, timeline, drives, charges, battery, reports, travel, software, firmware,
           places, integrations, tesla, teslafi, invoices, teslamate, overview, feeds, system, canlogs, app_logs, link, pi_logs, fullrebuild, imports, repair,
           moving, stream_deck, live_links, wall_connector, mqtt_broker, car_control, car_control_settings, car_commands,
           schedules, ready, removal]


def register_all(router):
    for m in MODULES:
        m.register(router)
    router.add("/api/v1/events", GET=SSE)
