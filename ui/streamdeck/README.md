# The Stream Deck plugin

`com.sentrymate.stats.sdPlugin/` is the Sentry Mate Stats plugin for Stream Deck (SDK 2, Stream Deck 6.4 or newer,
its own Node.js 20; no npm packages). The server builds it into the program and serves it zipped as
`Sentry Mate Stats.streamDeckPlugin` (Settings → Integrations → Stream Deck; `crates/web/src/resources/stream_deck/
plugin.rs`, the same bytes every time). Its UUID (`com.sentrymate.stats`) and category (Sentry Mate) are its own, so
it installs beside Sentry Six Manager's.

- `stats.js`: the one list of stats (`[id, label]`). The server's table, `docs/ui-api.md` and the key picker follow
  it; tests on both sides keep them the same.
- `link.js`: reads the link (`https://<server>/api/v1/deck/now?token=…&pin=cert:<SHA-256>`); HTTPS only, plain
  `http://` only to `127.0.0.1` or `::1`.
- `bin/plugin.js`: Stream Deck's socket, one request for every key, the pinned TLS check before the token is sent,
  and the keys' pictures.
- `pi.html`, `pi.js`: a key's settings (its stat; the link, units, car and how often for every key).
- `images/`: drawn by `tools/icons.js` (Playwright) from the Instrument pack's mark.

Tests: `node --test ui/streamdeck/tests` (the link, the pin against a local TLS server with a throwaway certificate
when `openssl` is there, the keys and the error states). `cargo test -p web --test stream_deck` also runs the real
plugin against the test server when `node` is installed. The routes: `docs/ui-api.md`, "Integrations: Stream Deck".
