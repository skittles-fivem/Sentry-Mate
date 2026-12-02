# The Stream Deck plugin

`com.sentrymate.stats.sdPlugin/` is the Sentry Mate Stats plugin for Stream Deck (SDK 2, Stream Deck 6.4 or newer,
its own Node.js 20; no npm packages). The server builds it into the program and serves it zipped as
`Sentry Mate Stats.streamDeckPlugin` (Settings → Integrations → Stream Deck; `crates/web/src/resources/stream_deck/
plugin.rs`, the same bytes every time). Its UUID (`com.sentrymate.stats`) and category (Sentry Mate) are its own, so
it installs beside Sentry Six Manager's.

Two actions: **Car stat** (one of the car's live values, `GET /api/v1/deck/now`) and **Wall Connector** (one
connector's power in kW, the default, or its current, voltage or session energy, `GET /api/v1/deck/wall-connector`;
the same link and token). A Wall Connector is on the link when it names cars and all of them are the link's
cars, or when it names none and the link's cars are every car that exists (a sold car need not be one of them when the
admin who made the link sees every car); any other (one that names a car outside the link, or none on a link of some
cars) is not offered and its key says `connector?`
(`docs/ui-api.md`, "Wall Connectors on the link").

- `stats.js`: the one list of stats (`[id, label]`, `DECK_STATS`) and the Wall Connector's four values
  (`DECK_WALL_CONNECTOR_STATS`). The server's tables, `docs/ui-api.md` and the key picker follow them; tests on both
  sides keep them the same.
- `link.js`: reads the link (`https://<server>/api/v1/deck/now?token=…&pin=cert:<SHA-256>`); HTTPS only, plain
  `http://` only to `127.0.0.1` or `::1`.
- `bin/plugin.js`: Stream Deck's socket, one live stream for every car key (`GET /api/v1/deck/live`: an answer each
  time a stat's text or its age's words change (the server looks again every 5 s while it is not live, so a value that stops coming dims), at most twenty a second, so while the car's live feed streams a key follows each CAN frame;
  opened again when the server ends it, after a growing pause when it fails), one request for every car key against a
  server without it, one for every Wall Connector key, the pinned TLS check before the token is sent, and the keys'
  pictures (a key is redrawn only when its picture changes; a live key says LIVE with a steady dot and
  full border, which do not change with the values, so a key updated ten times a second does not blink). It also lists the connectors on the link for
  the key settings (the settings page cannot trust the server's own certificate; the plugin can, by the pin).
- `pi.html`, `pi.js`: a key's settings (a car key's stat; a Wall Connector key's connector and value; the link,
  units, car and how often for every key: every 1 to 300 s, 5 by default).
- `images/`: drawn by `tools/icons.js` (Playwright) from the Instrument pack's mark (the Wall Connector action has
  its own `wallconnector-action` and `wallconnector-key`).

Tests: `node --test ui/streamdeck/tests` (the link, the pin against a local TLS server with a throwaway certificate
when `openssl` is there, the keys and the error states). `cargo test -p web --test stream_deck` also runs the real
plugin against the test server when `node` is installed. The routes: `docs/ui-api.md`, "Integrations: Stream Deck".
