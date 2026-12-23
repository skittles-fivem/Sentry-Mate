# Security and privacy

[← Back to the README](../README.md)

- [Security](#security)
- [The Tesla API input](#the-tesla-api-input)
- [The TeslaFi input](#the-teslafi-input)
- [Supercharger invoices](#supercharger-invoices)
- [The local TeslaMate input](#the-local-teslamate-input)
- [Removing a car](#removing-a-car)
- [No way back without a backup](#no-way-back-without-a-backup)
- [The export without encryption](#the-export-without-encryption)
- [Privacy](#privacy)
- [When a log fails its check](#when-a-log-fails-its-check)
- [Pairing and the owner's word](#pairing-and-the-owners-word)
- [A new signing key](#a-new-signing-key)

## Security

- TLS 1.3 only on the upload port; plain HTTP and older TLS are refused. The certificate is self-signed and made on
  first start, its private key sealed in the vault; the app pins it by SHA-256. An admin who sees every car can make a
  new one from the web pages (Settings → Server and access, with the password again and the two-step code): it is
  written beside the old one and renamed into place, so a power cut never leaves none, and it is never made over the
  owner's own certificate or while a move is under way. Each CAN Bridge then needs the new SHA-256, each paired Sentry
  USB the new pin, and the Stream Deck a new link, whichever car they belong to: an admin of some cars can't make one.
- Anyone who can reach a port can read the certificate, without signing in. One the server makes names `localhost` and
  the public host names only: names and addresses of the home network (a private or link-local address, a name without
  a dot or under `.local`, `.lan`, `.home`, `.internal` and the like) are left out, unless an admin turns on *Put home
  network names in the certificate too* under *Change names*. A certificate made by an older version may still hold
  them. It is never replaced by itself, as devices pin it: *Settings → Server and access* shows the names strangers
  can read in it, and *Make a new certificate* leaves them out. Browsers warn about a self-signed certificate with or
  without the name; only one told to trust the certificate itself needs the name in it.
- The web port speaks TLS 1.3 too, and answers a plain `http://` request (a browser given a bare address) only with
  a redirect to `https://` or a fixed `400` page, told apart by the connection's first byte and never passed to the
  app: no page, file, cookie or API answer is ever sent in the clear, and `/api/...` and every method but `GET` and
  `HEAD` get the `400`, never a redirect. The redirect's address is built only from a `Host` that parses as a name,
  IPv4 address or `[IPv6]` literal with an optional port, and the path only when every character is a URL's
  (otherwise `/`), so nothing sent is written back as it came. Line and headers within 5 s and 8 KiB, or closed with
  nothing sent; the connection takes a slot per address like any other. The upload port has no such answer: the
  CAN Bridge never uses plain HTTP, so a plain connection there gets only a TLS alert and is closed.
- **What a stranger sees on the web port** is the sign-in page's files, whether the server is set up, and nothing
  else: every other address of the API answers `401` without a session, and a test asks every route the source has and
  fails on one that is open and not on its written list. `GET /robots.txt` asks search engines to stay away, and every
  HTTPS answer of the app says `X-Robots-Tag: noindex, nofollow`. What is sent without a session is kept small in
  memory: a JSON body of 16 KB at most, within 10 s (a restore's start 128 KB, read only from the browser that typed
  the set-up code).
- **The Sentry USB's logs come in without a session** (`POST /api/v1/sentry-usb/logs`, `docs/sentry-usb-logs.md`),
  signed by the key of the Pi that was paired with the car. Of a body that is not, only the signed line in front is
  read (64 KiB at most, within 10 s): nothing of it is stored, unpacked or logged, and whatever was wrong (the key, the
  signature, the car, the server it is for) the answer is the same. Which car an upload is for is in what is signed. It
  is taken as long as the car has a pinned key, also while car control is off or the pairing needs a repair: it can only
  add to the logs of that car, and removing the pairing ends it. The uploads are numbered, so a recorded one can't be
  sent again, taken one at a time and 600 in 10 minutes, at most 2 MiB each, and never unpacked to more than the signed
  list says. The logs are kept sealed, 90 days or 500 MB a car, and can hold Wi-Fi names and addresses of the home
  network: only admins who see the car read them, and downloads and deletes are in the audit log.
- **A design (UI pack) runs in everyone's browser**, the sign-in page included, so only an admin who sees every car
  can add one, choose it for everyone or remove it. If an admin of some cars chose the one in use before this was so,
  it stays, as the owner may have wanted it.
- The upload port can't be filled without a token: connections are counted per address (an IPv6 /64 is one), the
  TLS handshake and the headers must come within 10 s each, and a connection that has not shown a valid token is
  closed, oldest first, to make room for a new one, so the CAN Bridge's uploads still get in.
- A log can't unpack to more than it is worth: at most 200 times its packed size (at least 1 MiB), 4 GB of candump
  text, a columns body of 64 MiB and 8 million frames. Real logs unpack to under 10 times their size, so a few
  kilobytes crafted to unpack to gigabytes are cut or refused (a refused log is a hole, never decoded again).
- An import's upload (a TeslaMate backup, TeslaFi's files) is held to the same idea as it is read: past 16 MiB a
  gzipped file or a zip's entry may unpack to 500 times its packed size and an xz'd one to 4000 times (a CAN export
  zip's entries to 100 times), else the import fails as `unreadable`. Rows that hardly differ pack far better than
  logs do (a TeslaFi month in which the car stood asleep: 100 to 200 times, with xz up to some 1,300), so the limits
  sit above that and below what runs of one byte reach (about 1,030 with deflate, 7,000 with xz).
- Pages that decode stored logs while they answer (signals; the battery pages and efficiency only for a day whose pack
  values the server has not worked out ahead in time) take turns: at most 3 run at once for the whole server and 4 run or wait per account (`503 busy`, `429 throttled` beyond), a request
  that goes away stops its decoding, and one answer decodes at most 2 GiB of log lines. A watch account can't keep
  every core busy, or starve uploads and the engine.
- Tokens are write-only: they can upload, ask which uploads arrived and, while the car's live stream is switched on
  (off until an admin turns it on), send its live CAN frames; nothing stored can be read back with one, and no command
  sent. Live frames are not signed, as a paired car's logs are: whoever has the car's token could send made-up ones
  while the switch is on. They are never stored as logs, but the Overview, the Stream Deck and the MQTT broker's CAN
  topics show them, and car control reads them: a made-up gear can make the server refuse a command that needs Park,
  and a made-up state can show a command as confirmed that did not happen. They can't get a command sent (the Sentry
  USB checks Park itself). If a token may have leaked, revoke it and make a new one. Tokens are stored only as their
  SHA-256 and tied to one car key on the first upload. That first upload never takes a car key in use already
  (another token is tied to it, or its logs are here), unless the token was made for that key's car (on the car's
  page, or `token new --key`): car keys are in every log name, so they are not secret, and a token handed out for one
  car could otherwise upload into another car's history, block its log names or pair its own signing key with it. Wrong tokens are rate limited per address; a right
  token is never refused because of wrong ones. The same holds for an imported CAN export: the first signed log of a
  car key, which pairs the key, is taken only from an admin who sees the key's car.
- **The Stream Deck link** (Settings → Integrations, admins only, off until made) reads live values without signing
  in, so it is kept narrow: its token opens `GET /api/v1/deck/now[/<stat>]`, `GET /api/v1/deck/live` and `GET /api/v1/deck/wall-connector[/<connector>[/<stat>]]`
  and nothing else (no session is read there, and no other route reads the token), it answers only the cars the admin picked (another car, by id or name,
  answers `404 no_such_car` exactly as a car that does not exist), and it never answers a position, place or
  address. A Wall Connector is on it only when the connector names cars and all of them are the link's, or names none
  and the link's cars are every car that exists (a sold car counts too, with a car the link does not read there
  is one that could be that car's, unless the account that made the link is, now, an admin who sees every car: it
  sees the sold car anyway, so the link then need not read it; the maker gone, demoted, limited to some cars or not
  known keeps the sold car counting); one that names a car outside the link, or none on a link of some cars, is not
  listed and answers `404 no_such_wall_connector` like one that does not exist,
  as does one whose open session an admin gave to a car outside the link); an answer holds no car, serial number,
  address or place. Making it asks for the admin's password again (and the two-step code) and is audited, as are a new link
  (the old one stops at once), turning it off and downloading the plugin. It goes on working when the admin who made
  it is removed or may no longer see its cars, so that a deck never stops by itself: the admins who may turn it off
  get a notice. The token is 32 random bytes, shown once;
  the server keeps only its SHA-256 (sealed in `web/stream-deck.sealed`) and compares in constant time. The right
  token may ask 240 times a minute; wrong tokens are counted per address (20 in 10 minutes, then `429`) and never
  slow the right one down. Its live streams (`deck/live`: the same values, sent as they change) are at most 16 at once, and one
  whose reader takes nothing for 15 s is ended, so what they ask of the server is bounded too. With no link on, every token is answered as a wrong one, so a stranger can't tell whether
  there is a link. Like every route it answers only over TLS. The link carries `pin=cert:<SHA-256>` of the
  server's certificate: the plugin checks each connection's certificate against it before it sends the token (in
  the `Authorization` header), and refuses a plain `http://` link unless it is `127.0.0.1` or `::1`. A plain export
  leaves the link out: the new server has its own certificate, so an admin makes a new link there.
- Every log's ECDSA P-256 signature is checked against the key the car key is paired with. A log signed by another
  key is kept and marked failed, and not used until the owner trusts that key (`keys trust`, after a `yes`). Only
  a key that signed some of the car key's logs can be trusted. Deleted, swapped or reordered logs show in the
  chain. A log without a signature from a paired car is not used either, unless an admin says so for that log,
  their password asked again, never for a badly signed one ([Pairing and the owner's word](#pairing-and-the-owners-word)).
- **A trimmed log is never called the signed original.** With *trimming old CAN logs* on (off by default; Settings →
  Server and access, an admin who sees every car, their password asked again), a verified log over 30 days old (or the
  days set there) loses the messages Sentry Mate can't identify, for good. The result of its check, the SHA-256 and
  length it was signed with, its sidecar and its place in the chain are kept, so nothing calls it damaged, missing or
  forged later, and the same log sent again is "here already". But its signature can't be checked against what is
  left: the list of logs, every download (`….trimmed.log.xz`, and the first line of its text) and `log export` say that
  it was trimmed. Only the server itself marks a log so: the note is written inside the sealed file, and an upload
  that starts like one is refused (`422 bad_log`).
- **Encryption at rest, in Rust.** One random data key seals the contents of everything stored (logs, sidecars,
  uploads still arriving, trust records, tokens, the TLS key) with XChaCha20-Poly1305, in 64 KiB chunks, each file
  with its own key (HKDF-SHA256) and its path bound in, so a file that is changed, cut short, or moved under another
  name doesn't open. Files that grow (uploads still arriving, journals) give every piece its own random nonce, so a
  piece written again after a crash never reuses one, and bind each piece to the one before it, so pieces can't be
  reordered, dropped from the middle or mixed with those of an older copy of the file (an older copy put back whole,
  or pieces missing at the end, can't be told from a crash). The data key is kept only wrapped: by the key file in
  `/keys` (a separate volume, refused inside the data folder) for restarts with nothing to type, and by the recovery
  key through Argon2id at 1 GiB. Keys are wiped from memory when no longer needed and core dumps are off. This
  protects a stolen or copied disk or backup; it can't protect a server taken over while it runs. File and folder
  names, sizes and times are not sealed (see [Privacy](#privacy)).
- **After a takeover**, or when the data folder was copied together with its key file, the key that signs car commands
  may be known to someone else. Change the passwords, unpair every car (Settings → Car control) and each Sentry USB on
  its own page, make a new certificate (Settings → Server and access), then pair the cars again. The first pairing
  that starts while no car is paired or being paired makes a new command key; with one car still paired (or a pairing
  not finished, which can be cancelled), the old key stays in use.
- Pure Rust where it matters (`unsafe` forbidden in this code, the xz reader included); files from the network are
  read with fixed limits. The image is one static binary on `scratch`.
- **How the image is built.** The workflow that builds and publishes it (`.github/workflows/image.yml`, the only
  one with a token that can push `latest`) runs each GitHub Action at a full commit id, never a tag or branch the
  action's owner could move, and the Dockerfile builds on the Rust image pinned by digest. A taken-over action or
  base image tag upstream can't change what goes into the image. The build folder kept between two builds is only taken
  from this repository's own runs on main. Dependabot proposes new pins as changes to review,
  and a test (`crates/sentry-mate/tests/repo_hygiene.rs`) fails on an unpinned action or image.
- **The container.** The image runs as 1000:1000; the TrueNAS file runs it as TrueNAS's apps user, 568:568. The
  compose and TrueNAS files drop every capability, make the root read-only and set `no-new-privileges`, so it can
  write only to its two mounted folders.
- **Folders it can't keep are refused**, before anything is written: a data or keys folder that is not mounted (it
  would be lost with the container, the key file with it), a keys folder inside the data folder or the same folder
  at both (the key file would be in the data's backups), and a folder it can't write to (most often root's).
- **A new vault is never made over an existing key file.** An empty or wrong data folder next to a key file stops it
  instead, so the key file that opens your data is never replaced.
- Nothing leaves the server unless an admin turns it on, but for one download with nothing about you in it: the
  list of towns. These are all the outgoing connections the server makes, and the switch for each (Settings →
  Integrations lists them, `GET /api/v1/network`):
  - **The list of towns** (GeoNames), the one connection the server makes by itself; no setting turns it off yet. From
    `download.geonames.org` over HTTPS, once the server has an admin and a car, while the list chosen in Settings →
    Maps and addresses is not in the data folder (so after another one is chosen too); a failed try is made again
    later. Charges, drives and stops are then named by the nearest town on the server itself. No place, car or account
    is sent: GeoNames sees the server's address (or the proxy's) and the name of the program. A server nobody set up,
    or whose data moved away, doesn't ask. To have none of it, block that host in the firewall: places with no
    address then show their coordinates.
  - **MQTT**: to the broker an admin who sees every car sets up, while MQTT is on (setting it up for Home Assistant:
    [home-assistant.md](home-assistant.md)). It publishes every car, or only the
    cars that admin ticks in "Cars published" (a car added later then stays off it until ticked; a car taken off is
    cleared from the broker and from Home Assistant, at once or, while publishing is off, when it is turned on again
    on the same broker, unless the server restarts in between; a clearing that fails is tried again every 5 minutes
    while publishing, until a restart). Because it chooses for every car, an admin of some cars may not
    read, change or test its settings. They still see where the broker is (host, port and TLS, in the
    network list and the audit log), not its login; a watch account does not.
    With Home Assistant discovery on, it subscribes to exactly `<discovery_prefix>/status` (QoS 0, no wildcard) and
    acts only on `online` there, sent now (not a retained copy), by sending its own discovery and values again, at
    most once per `limits.rediscover_gap_s` (60 s) after a random wait of up to 5 s. It never takes commands: nothing
    it receives is kept, logged or handed on, and it takes no packet larger than 1 KiB from the broker (a bigger one
    there ends that connection, and the next ones don't subscribe for an hour, noted as `incoming_too_big`). The
    broker account needs read access to that one topic for this; refused, the subscription is noted once in the MQTT
    connection's log and publishing goes on. Home Assistant says `online` on `homeassistant/status` whatever its
    discovery prefix: with another prefix, set its birth message topic (MQTT options) to `<prefix>/status` too.
  - **The Tesla API**: to Tesla's own hosts only, once an admin adds a Tesla account. See
    [The Tesla API input](#the-tesla-api-input).
  - **TeslaFi**: to `www.teslafi.com` only, once an admin adds a TeslaFi token. See
    [The TeslaFi input](#the-teslafi-input).
  - **Supercharger invoices**: to `ownership.tesla.com` and `akamai-apigateway-charging-ownership.tesla.com` (Tesla)
    and TeslaFi's charge log, only once an admin turns them on in Settings → Integrations. See
    [Supercharger invoices](#supercharger-invoices).
  - **Local TeslaMate**: to the owner's own TeslaMate MQTT broker (`teslamate_mqtt`) and, when turned on, its
    database (`teslamate_db`), at the host and port an admin typed, once an admin adds them. See
    [The local TeslaMate input](#the-local-teslamate-input).
  - **Wall Connector**: to each Tesla Wall Connector an admin adds (`wall_connector`), at the address typed, which must
    be on the local network; plain HTTP, four `GET`s only. See [The Wall Connector input](#the-wall-connector-input).
  - **The release check**: to GitHub's API only, once an admin turns it on. See [The release check](#the-release-check).
  - **A move**: a new server, during a move you started, connects to the old server's upload port, and nowhere else.

  With none of these turned on, the list of towns is the only thing Sentry Mate connects out for.
- The viewers' browsers load nothing from outside either. Map tiles are offline until an admin picks online tiles in
  Settings; until then the pages' Content-Security-Policy names no outside host and every map draws the track on a
  plain background. Online tiles send each viewer's browser to that one tile server, which then sees the viewer's
  address and the tiles asked for (where the car drove and parked), so it stays off unless the owner chooses it.
  See [Map tiles](#map-tiles).
- **The move code** ([moving.md](moving.md)) is 125 random bits, works once, for 24 hours, and only from the home
  network unless made with `--anywhere`. Logs name it by a short id. Only the old server shows the code itself,
  when asked (`move code`, or in its log with `SENTRY_MATE_OFFER_MOVE`). The new server proves the code over the TLS
  connection itself, so a fake server or someone in between learns nothing from it. The data key travels last,
  wrapped with a key from the code, inside TLS 1.3. The key file never leaves its folder: the new server writes a
  key file of its own, and the recovery key stays the same. Treat the code like a password until it is used, and
  run `move cancel` on the old server if someone else may have used it. From outside the home network the upload port
  doesn't tell whether a code waits, a move is under way or the data moved: without the right code or the move's own
  session, the answers are the same as on a server with no move (the old server's log notes a wrong code). Wrong
  tries make an address wait, and never end the code. The web UI says that the data moved only to who is signed in.
- **An export file never holds the key file.** It opens only with the recovery key (Argon2id at 1 GiB), so a
  copied export file is useless without it. It still holds everything, sealed as stored: keep it private, and delete
  it once the new server runs. The web side's export waits sealed in `data/.export/` until it is removed or
  expires, a restart included, and opens only with the data key. Its snapshot is made of hard links, so data the owner deletes meanwhile stays on disk until the export is removed or expires (a week at most), across restarts.
- A move or an import goes only into a new server: empty data and keys folders, or only what a first start made
  there. A key file that opens other data is never replaced.
- **The audit log names what changed.** Moving a CAN Bridge key between cars (it decides whose history a car's signed
  logs count for), marking it preferred, and making or revoking an upload token are each recorded with the key or
  token id and the car (both cars for a move), so another admin can see which car's history was redirected. A
  change that is not worded on its own is recorded with the ids of its request. A watch account can't fill the
  log: the places preview writes nothing, and the same preferences change within 10 minutes is one entry.
- A watch account's set-up status speaks only of its own cars: it never shows a CAN Bridge key waiting for a car,
  nor counts the tokens made for a new car.
- **What comes in on a connection is for admins of every car only.** The live lists of what came in on each
  connection (Settings: Integrations, a connection's own view; `GET /integrations/connections/{connection}/feed` and
  the `feed` event) are about any car, and their counts, newest number and the pace of their events would tell an
  admin of some cars when a car they may not see was busy or failing. Such an admin gets `403` and no `feed` event,
  and the page doesn't offer the view; their cars' CAN logs (a CAN Bridge's own view) stay theirs.
- **Signing in to the web UI.** Passwords are argon2id hashes; failed tries wait longer each time, per address and
  per account (home and outside counted apart); right passwords too are limited (20 sign-ins a minute per account,
  one check at a time per account), so a loop of sign-ins can't keep the few password checks busy for everyone else.
  At most 16 sign-ins from outside (and 16 from home) are checked or wait at once, so a flood from many addresses
  can't stall the server; one too many is told to try again. A password or code typed again by someone signed in is
  counted for that session alone and has a check of its own: wrong sign-ins for the owner's name, or that flood, never
  keep the owner from changing the password or switching car control off from a browser that is signed in. (They can
  still make a new sign-in from outside wait; at home it doesn't.)
  A password change signs out every other session, even a sign-in that was still being checked with the old
  password at that moment. With the "two-step from outside" rule, a right password of an account without two-step
  sign-in gets, from outside, the answer a wrong one gets, so the internet can't learn that a guess was right.
- **Signing out** also clears what the browser kept of earlier answers (`Clear-Site-Data: "cache"`), and so does the
  first visit after a session ended in another way, so the next person at a shared computer can't read the car data
  back. A browser that never opens the server again keeps it: clear its cache, or use a private window there.
- **Passwords are the person's choice.** The server refuses only an empty password and one over 1,024 bytes, for
  every account, the first admin included: no length rule, nothing about the account name. The pages check a new
  password first (shorter than 12 characters, close to the account name, one of the most common, repeating itself)
  and, when one of those holds, say why in a pop-up with "Use it anyway" and "Change it". A weak password is still
  hard to use from outside: argon2id makes each guess slow, the throttles above stop a guessing loop after a few
  tries, the web UI is HTTPS only (a password never crosses the network in the clear), and two-step sign-in (or the
  "two-step from outside" rule) puts a code from an app after the password.
- **A missing list of cars or two-step rule gives nobody more.** An account limited to some cars whose list is missing
  sees no car, stays limited, and is told of in a notice until an admin sets its cars again; until then only an admin who
  sees every car is told of that account and can change it (and an admin of some cars their own). When the file of the
  two-step rule is missing, the rule the audit log says was set last is put back, and that is written in the audit log.
  Only where the audit log is gone or damaged too can the rule be lost; damage is then said in the server's log
  ([what to do](install.md#the-list-of-accounts-or-of-signed-in-devices-is-damaged)).
- **Changes ask again.** Every account and two-step change (a new account, a role, a password, a car list, turning
  someone's two-step sign-in off, new recovery codes, the two-step rule), and each server change that can lock a
  device out or hand data on (a move code, an export file, the recovery key, a new certificate, MQTT publishing more
  than before or to another broker, the reverse proxies below), asks for the acting
  account's password and, when it has two-step sign-in on, a code from the app or a recovery code: a browser left
  open plus a known password isn't enough. What the admin may do is looked at again once the password is checked, and for
  a change of the accounts and a design's upload right before it is made: one sent by an admin who was signed out, removed,
  demoted, limited to other cars or given a new password meanwhile is refused. So is a change of one's own password,
  two-step sign-in or recovery codes that was still being checked with the old password when a new one was set.
  When the rule changes, open live streams of accounts it cuts off end at once.
  A change of the reverse proxies that would shut out the admin making it, because the rule then asks them for two-step
  sign-in they don't have, is refused.
- **What counts as the home network** is decided from the connection's address: loopback, the private ranges and
  link-local. Behind Docker's published ports that address is only right for IPv4: a connection to the host's
  **IPv6** address on a network without IPv6 (the compose file's default) is passed on by Docker's proxy from the
  bridge's gateway (for example `172.18.0.1`), so every IPv6 visitor from the internet looks like the home network,
  the "two-step from outside" rule doesn't hold for them, and their failed tries share one address. If the host has a
  public IPv6 address, don't open the ports to it in the firewall, or turn IPv6 on for the compose network
  (`enable_ipv6: true` with an IPv6 subnet) so the real address arrives.
- **Behind a reverse proxy** the server sees only the proxy's address. Name the proxy in Settings → Server and access
  (Reverse proxies; [how to](install.md#behind-a-reverse-proxy)): then the last address in its `X-Forwarded-For`
  that is not itself a listed proxy is who asks, for the home-network rule, the waits after wrong passwords, the request
  limits, the audit log and the list of sessions. What a visitor wrote into the header stands further left and is never
  used. A listed proxy that names nobody counts as outside, and so does a request whose last address in `X-Real-IP` or
  `Forwarded` is neither a home-network address nor a listed proxy: those two never say who asks, they can only take
  trust away. A change of the list counts at once: every open live stream
  ends, and the page opens its next one under the new list. From every other address the header is never believed, with
  one exception that only takes trust away: a request from the home network counts as outside when the last address in
  any of `X-Forwarded-For`, `X-Real-IP` and `Forwarded` is not a home-network address. (Any one is enough: a proxy that
  sets one of them may pass the others on as the visitor wrote them.) So the "two-step from
  outside" rule holds behind most proxies before anything is set; an account without two-step sign-in then signs in at
  home by the server's own address. What stays until the proxy is named: all its visitors share one address, so a
  stranger's wrong passwords make everybody who comes through the proxy wait. A proxy that adds no such header can't be
  told from a device at home, and one behind another proxy on the home network names only that one: list both.
  List only a proxy that sets the header, and let nobody reach the server from a listed address without passing the
  proxy (Docker's gateway stands for every visitor Docker passes on): they could say they are at home.
- **Opening the car from outside:** a car command that opens the car, or turns Sentry off, asks for the account's password
  when it does not come from the home network, so a stolen sign-in alone does not open it. On by default; Settings → Car
  control turns it off. It rests on the same question as above: behind a proxy that can't be told from a device at home,
  set the password as each car's minimum there instead.
- Sealing the key file to the host's TPM is optional, later.

## Map tiles

Online tiles are off by default; Settings → Maps and addresses (an admin's page) turns them on and picks the
source: **OpenStreetMap standard** (`tile.openstreetmap.org`, the default), **Satellite** (Esri World Imagery,
`server.arcgisonline.com`, with Esri's transparent place names, borders and roads layers from the same host on top
unless "Place names and roads" is off), **Satellite, US only** (USGS The National Map imagery,
`basemap.nationalmap.gov`, public domain, zoom 16 at most), **OpenTopoMap** (`tile.opentopomap.org`) or your own
`https://` address with `{z}`, `{x}` and `{y}`. The ready-made sources are free, need no key and allow a web app to
show their tiles with light use and their credit on the map (Esri: "Imagery © Esri, Maxar, Earthstar Geographics, and
the GIS User Community"); each map shows the credit in its corner, never folded away. A server whose admin never
picked a source (including one still on the old OpenStreetMap default) uses OpenStreetMap standard; a source an admin
picked is kept.

- **Viewers can switch Map / Satellite** on a map page, among the sources the admin allows ("Maps people can switch
  to", OpenStreetMap and Satellite by default); each person's pick is remembered for them (`map_style`). Every host
  of the chosen source and of each allowed one is listed in Settings → Integrations → Network ("Every connection",
  the Outbound "Map pictures" row) and allowed in the pages' Content-Security-Policy (`img-src` and `connect-src`),
  and no other. Only the page a signed-in person is sent names them: the sign-in page and every other file name none,
  so a stranger can't read the address of your own tile server there.
- **The browser asks the tile server itself**, as these sources' terms expect. OpenStreetMap's
  [tile usage policy](https://operations.osmfoundation.org/policies/tiles/) asks browsers to send a valid `Referer`
  and blocks tile requests without one ("403 Access blocked"), and it advises against putting a caching proxy in
  front of its servers. So while online tiles are on, a signed-in person's pages say
  `Referrer-Policy: strict-origin`: the tile
  server gets the page's origin (`https://sentry.example:10101`), never a path, a car, a drive or a query. API
  answers still say `no-referrer`, and with online tiles off every page does. The Content-Security-Policy lets the
  pages reach only those tile servers, and links to other sites carry `noreferrer`.
- **A page keeps the policy it was loaded with.** After an admin turns online tiles on or picks another source, a
  page that was already open still blocks the new tile server, and so does one opened before signing in.
  Its maps notice the first blocked tile and load the
  page once more to get the new policy (not again for the same server within two minutes).
- **What the tile server sees**: the viewer's address, the server's origin and the tiles asked for (the area the
  map shows). Nothing else leaves; the server itself downloads no tiles.
- OpenTopoMap's terms are on [opentopomap.org/about](https://opentopomap.org/about) (light use, no bulk
  downloads, the credit "Map data: © OpenStreetMap contributors, SRTM | Map style: © OpenTopoMap (CC-BY-SA)").
- OpenFreeMap is not offered: it serves vector tiles only, and the packs draw raster tiles.
- **A map with no tiles says so.** With offline tiles and no map file (a new server), every map shows "No map tiles
  yet" over its plain background: an admin gets "Use the online map", which turns the default source (OpenStreetMap standard) on
  only after a confirm that says what the tile server then sees (each viewer's IP address, this server's
  address and the map area), and "Add an offline map file"; anyone else is told to ask an admin. Tiles that fail
  (403 blocked, 429, unreachable) show a short note with the cause: maps draw tiles as images, which say nothing
  about why they failed, so a map asks the same server for the same tile once more to read its status.
- **Dark maps are dimmed, not inverted**: in the dark theme raster tiles are drawn darker so streets, labels and
  water stay readable. Each person can pick "original colours" instead (Settings → Display and units, Map colours).
  Satellite pictures are never dimmed (photos would turn to mud); the car, routes and place outlines get a dark
  edge so they stay clear on them.

### Offline map file

An offline map file keeps every tile request on the server: the browsers ask Sentry Mate for tiles
(`/api/v1/maps/tiles/{z}/{x}/{y}`, signed-in accounts only), which reads them out of a
[PMTiles](https://github.com/protomaps/PMTiles) file in the data folder's `maps/` folder. Nothing leaves the server,
and the pages' policy names no outside host.

- **Sentry Mate never downloads a map.** An admin makes the file (for example a Protomaps extract of their area,
  made on their own computer with the `pmtiles` tool: [install.md](install.md#offline-map)) and copies it into
  `data/maps/`. Any `*.pmtiles` there counts; the largest is used unless an admin picks another in Settings →
  Maps and addresses (`tiles.offline_file`, a plain file name: no folders, no `..`).
- The file is only read: its header and directories are checked (version 3, plain or gzip directories, sizes
  bounded) before a tile is served, and a damaged file is named in Settings instead of served.
- A Protomaps (vector) file is drawn in a plain style without names (the server serves no fonts); a raster
  `.pmtiles` shows its pictures as made.

## The Tesla API input

The server can read your cars from Tesla's Owner API (the unofficial API Tesla's own app uses), beside or instead of
SMO. How to add an account is in [install.md](install.md#add-a-tesla-account).

- **Off until an admin adds a Tesla account.** Before that the server starts nothing for it, makes no connection
  and no DNS lookup for any Tesla host. Removing the last account stops it again.
- **Only Tesla's own hosts, over TLS.** The hosts are fixed in the program, never taken from a setting or an answer:
  `auth.tesla.com`, `owner-api.teslamotors.com` and `streaming.vn.teslamotors.com`, or for a China account
  `auth.tesla.cn` and `owner-api.vn.cloud.tesla.cn`. TLS 1.3 with rustls and the public web roots; redirects are
  not followed. Through the owner's HTTP proxy only when one is set in Settings (`outbound.proxy`).
- **What is sent, and nothing else:** the token requests (a refresh of the access token, or the code from your
  sign-in), the list of the account's cars, one car's data, while a car drives a subscription to Tesla's live
  stream for it, and a car's `wake_up` only when an admin presses "Wake and read" for it. The requests carry the
  access token and a plain `SentryMate/<version> (self-hosted)` User-Agent. Nothing about this server, its other
  cars, its accounts or its owner is sent.
- **Read-only.** There is no code that sends a car a command (nor does the MQTT link take one: the only
  thing it reads is Home Assistant's `online`, which makes it send its own discovery again). The one request that
  wakes a car is `wake_up`, sent only for an admin's "Wake and read" of that car (once per press, never on a
  schedule, written to the audit log as `tesla-car-woken`); "Pull now" without it never wakes a car. A car that is
  asleep is left asleep: only the car list is read then, which does not wake it. An awake car with nothing going on
  is left alone for a while so it can fall asleep. Requests go one at a time per account, at the intervals an admin set (never faster than
  driving every 2.5 s); there is no cap of its own: when Tesla answers 429 the server waits as long as Tesla asks,
  and says so.
- **The sign-in is on Tesla's own page,** in your browser: Sentry Mate never sees your Tesla password, your
  two-step code or a captcha. You paste back the address the page ends on; the code in it works once and only for
  that sign-in (it is bound to a secret that never leaves the server).
- **Tokens are sealed in the vault** (`tesla/accounts/<id>.json` in the data folder, encrypted with the vault key
  like everything else), held in memory only while used, and wiped after. No page, API answer, audit entry or log
  line shows a token. A move or an export carries the account to the new server, still sealed.
- **No full VIN is kept:** the VIN prefix, as for SMO, and a keyed hash to tell two cars with the same prefix apart.
  The access token names the account's e-mail inside; the server never reads it, and the e-mail is kept nowhere.
- **Admins only.** Every page and call about Tesla accounts is for admins, and every change writes an audit entry.
  Adding, replacing or removing an account or its token (and the poll pace) asks for the admin's password again (and
  the two-step code when it is on); matching a Tesla vehicle to a car here takes the admin's session alone, as it
  stores and shows no token. When Tesla stops taking an
  account's token, the server stops asking (no retries against Tesla's sign-in), writes an audit entry and shows a
  notice to admins until someone signs in again.
- **Removing an account** stops reading at once and deletes its sealed file. Sign the server out at Tesla too
  (your Tesla account's security page), so the token stops working there as well.
- Data from the Tesla API is not signed like SMO's logs. Every row says where it came from (`tesla_api`), so it is
  never mistaken for checked CAN data.

## The TeslaFi input

For owners who pay for TeslaFi, the server can read TeslaFi's own polls of the car from TeslaFi's API, beside or
instead of SMO and the Tesla API. TeslaFi is a third party: it already polls your car with the Tesla access it was
given; this server only reads what TeslaFi stored. How to add the token is in
[install.md](install.md#add-a-teslafi-token).

- **Off until an admin adds a TeslaFi token.** Before that the server starts nothing for it, makes no connection and
  no DNS lookup for TeslaFi. Removing the last account stops it again (`/network` shows its `teslafi` row off).
- **Only TeslaFi's API host, over TLS.** The host is fixed in the program, never taken from a setting or an
  answer: `www.teslafi.com` on port 443, with rustls and the public web roots. TLS 1.3 whenever TeslaFi's host
  offers it (rustls refuses a downgrade from it); TLS 1.2 is allowed for this one host only, in case TeslaFi's edge
  stops offering 1.3, and the TeslaFi status says which one was used (`tls`). Plain `http://` is never used,
  redirects are never followed. Through the owner's HTTP proxy only when one is set in Settings (`outbound.proxy`).
- **What is sent, and nothing else:** `GET /feed.php` (TeslaFi's latest poll of the car) and
  `GET /feed.php?command=lastGood` (its last poll of the car awake), with the token in the `Authorization` header
  (never in an address, where proxies and logs keep it) and a plain `SentryMate/<version> (self-hosted)`
  User-Agent. These two reads are fixed in the program: no other command can be built, so no wake (`wake_up`,
  `wake`, a `wake=` parameter), no command to the car, no change to TeslaFi's logging is ever sent. They are served
  from TeslaFi's database and do not wake the car.
- **Polite.** One read a minute at most while the car drives or charges (every 15 s with the `often` pace, about as
  often as TeslaFi itself refreshes), less while it is parked or asleep (never less because SMO or the Tesla API is live for it);
  never two requests within 10 s, one at a time; no daily cap of this server's own (TeslaFi does the limiting); waits
  after errors and whatever TeslaFi asks for (429, `Retry-After`: the admins are told by a notice and an audit entry),
  whatever the pace.
- **The token is sealed in the vault** (`teslafi/accounts/<id>.json` in the data folder, encrypted with the vault
  key), held in memory only while used and wiped after. No page, API answer, audit entry, error or log line shows
  it. A move or an export carries the account to the new server, still sealed.
- **No full VIN is kept:** the VIN prefix (11 characters at most) and a keyed hash to tell two cars apart. A car
  TeslaFi names is not read into any car here until an admin confirms which car it is.
- **Admins only.** Every page and call about TeslaFi is for admins, and every change writes an audit entry. Adding,
  replacing or removing an account or its token (and the poll pace) asks for the admin's password again (and the
  two-step code when it is on); matching TeslaFi's car to a car here takes the admin's session alone, as it stores
  and shows no token. When TeslaFi refuses the token (a wrong
  token, or the subscription ended), the server stops asking, writes an audit entry and shows a notice to admins
  until someone gives a new token.
- **Removing an account** stops reading at once and deletes its sealed file. Make a new token on TeslaFi's API page
  too, so the old one stops working there as well.
- Data from TeslaFi is not signed like SMO's logs. Every row and value says where it came from (`teslafi_api`, "Data
  from TeslaFi"), and SMO's and the Tesla API's data win over it where they cover the same time.

## Supercharger invoices

The server can fetch your paid Supercharger sessions, their costs and their invoices (PDF), to price your DC charges
with what Tesla billed. Each input has its own switch (Settings → Integrations, "Supercharger invoices"), **off until
an admin turns it on** (the password asked again, an audit entry written): before that nothing below is fetched.

- **From Tesla**, with the Tesla account's own Owner API tokens (no new sign-in), from two more of Tesla's hosts,
  fixed in the program: `ownership.tesla.com` and `akamai-apigateway-charging-ownership.tesla.com` (the hosts Tesla's
  app reads its charging history from; global accounts only: no public source names one for China, where Tesla's
  charging history is not open yet). Two kinds of read, nothing else:
  - a page of a car's charging history, `GET` from `ownership.tesla.com`: `/mobile-app/charging/history?vin=<the
    car's VIN>&deviceLanguage=en&deviceCountry=US&operationName=getChargingHistoryV2`, the page asked for with
    `pageNo=N&pageSize=25`, or with `pageNumber=N&pageSize=25&sortBy=start_datetime&sortOrder=DESC` (or `ASC`).
    Where none of these reaches the oldest session, the same history by the GraphQL query of Tesla's app: a `POST`
    to `akamai-apigateway-charging-ownership.tesla.com/graphql` (the same language, country and VIN), its body one
    query fixed in the program that only reads (`query getChargingHistoryV2`, no `mutation`), with no VIN in it. The
    VIN goes to Tesla because Tesla asks for it by VIN; it is held in memory only (from the car list) and never kept
    or logged here. A session is the car's its own VIN names; one of a car not known here is listed with no car, one
    of a car left out is not kept;
  - an invoice's PDF, `GET` from `ownership.tesla.com`: `/mobile-app/charging/invoice/<Tesla's id of it>` (with the
    same language, country and VIN).
  The records are the shape Tesla documents for its Fleet API's charging history (`sessionId`, `siteLocationName`,
  start and stop times, `fees` with their currency, rates, amounts billed and owed, `invoices` with `contentId`).
  Tesla does not document this route for Owner API tokens; if Tesla refuses it, the status says so and the cars go
  on being read as before.
- **From TeslaFi**: TeslaFi's documented API (`feed.php`) has no command for charges, costs or invoices, and TeslaFi
  documents no way to download the Supercharger invoices it fetches for its own pages. The server reads TeslaFi's
  charge log, `GET /history.php?command=charges&dateFrom=<date>&dateTo=<date>` (the path made of two dates only,
  the token in the `Authorization` header as for the polls), and takes the cost TeslaFi lists for each charge. No
  PDFs come from TeslaFi. The log is read 90 days at a time from today back to 2012 (some 60 requests), whether or
  not there were charges in them; after that once a day the last two weeks, or everything since the last good check
  when the server, the token or the switch was off for longer. A TeslaFi car matched to another car has its costs
  read again for that car, and a log an older version read only in part is read once more by itself after the update.
  TeslaFi's log does not say which car a charge was of: on an account with several cars, another match reads again only
  the days first read for that car, and the update only reads on where the older version stopped, so the costs kept for
  a car sold stay with it.
- **Paced.** One request at a time, after the car's own reads (never instead of one). In its own pace and
  gap between requests, with no cap of this server's own for either TeslaFi or Tesla (they do the limiting; a 429 is
  waited out as it asks). The first time, the whole history is read page by
  page (resumable: a restart goes on where it was); then once a day, and soon after a DC charge (TeslaFi: a charge)
  ends. An error waits half an hour, doubling up to a day; Tesla's or TeslaFi's `Retry-After` is followed.
  Tesla's history is read to its oldest session; a daily look reads its first pages, up to a session known to lead it
  the last time. Tesla may ignore the page asked for and give its newest 25 sessions again: that is not taken for the
  end, nor is one full page with nothing after it. The next way of asking (above) then goes on, until one reached the
  oldest session; that way is asked first from then on. A page Tesla fails waits like any error, but only that car's
  history: the other cars, the daily looks and the PDFs go on. A page that fails four times in a row (some hours) ends
  that way of asking. When no way reaches the oldest session, each way that gave some pages before it was refused, or
  that failed only in passing (its host down, out of reach or limiting requests), is asked again once a day; one Tesla
  plainly refused from the start is not. Settings → Integrations says how many bills were read, the date of the
  oldest, and whether that is all, Tesla refused more or could not be reached, or it kept giving the same page. The update that brought this reads each car's history once more by
  itself.
- **Kept sealed, once.** Each session (one per Tesla session id or TeslaFi charge id) and each PDF (at most 4 MiB,
  only a file that is a PDF) is kept in the server's database, sealed with the vault like everything else, and moves
  and is backed up with it. It is kept as it came: rebuilding the cars' history never changes it, and a full rebuild
  matches it again. A session Tesla lists later without its invoice keeps the invoice, PDF and tax it had. At most
  50,000 sessions are kept; when there is no room for a new one the status says so (`store_failed`).
- **Who sees it.** A charge's invoice, and its PDF, are shown to whoever may see that car; the list of every session,
  its CSV and the zip of all PDFs are for admins (the zip writes an audit entry).
- **What it changes:** a session is matched to the car's DC charge it overlaps in time (with ten minutes of slack;
  and within 400 m where TeslaFi gives where it was), and that charge then costs what the invoice says. A cost an
  admin typed always wins over it. A session with no charge is listed, never dropped.

## The local TeslaMate input

For owners who run their own TeslaMate, the server can read it on the home network: its MQTT broker for live values,
and optionally its PostgreSQL database to catch up on what MQTT missed.

- **Off until an admin adds it.** Before that the server starts nothing for it and makes no connection. Removing it
  stops reading at once and deletes its sealed settings file; the history already stored stays.
- **Only the two hosts the admin typed**, shown in `/network` as `teslamate_mqtt` and `teslamate_db` (`host:port` as
  saved; the database row only while the catch-up is on). Nothing else is looked up or connected to for it.
- **Read only.** On MQTT the server subscribes to `<prefix>/cars/+/#` at QoS 0 and to nothing else; it never
  publishes (not even a test message), sets no last will and asks for a clean session, so the broker keeps nothing
  of it. The database is read in a `READ ONLY` transaction, only the tables and columns the TeslaMate import reads
  (never `private.*` nor any tokens table), and only the first 11 characters of a VIN.
- **No password in the clear unless the owner says so.** A password (typed now or kept) with TLS off is refused
  (`plaintext_password`) unless the admin ticks "Allow unencrypted (local network only)". Without a password, plain
  TCP is allowed. With TLS, the server is trusted by the public web roots and its name, or by the SHA-256 pin of its
  certificate (for a self-signed one). A kept password goes only to the host it was typed for: changing the host,
  port, TLS or the pinned certificate needs the password again (`password_resend`), for a connection test too.
- **The passwords are sealed in the vault** (`teslamate-local/config.json` in the data folder). No page, API answer
  (it says only `password_set`), audit entry, error or log line shows them. A catch-up's dump (positions, addresses,
  places) is sealed too: it is written next to the settings while it is stored and deleted right after. One that a
  stopped server left, or an older version (which did not seal it), is deleted at the next start.
- **Admins only.** Every page and call about it is for admins (reads included), and every change writes an audit
  entry. Adding, replacing, pausing or removing its settings (which hold the passwords) asks for the admin's password
  again (and the two-step code when it is on); a connection test and matching TeslaMate's cars take the admin's
  session alone, as they store and show no password. A TeslaMate car is read
  into no car here until an admin says which car it is.
- Data from TeslaMate is not signed like SMO's logs. Every value says where it came from (`teslamate_local`, "Data
  from local TeslaMate"); SMO's, the Tesla API's and TeslaFi's data win over it where they cover the same time.

## The Wall Connector input

For owners with a Tesla Wall Connector (Gen 3), the server can read the charger's own measurements on the home
network.

- **Off until an admin adds one.** Before that the server starts nothing for it and makes no connection. Removing a
  connector stops reading it at once and deletes its settings and its session log.
- **Only the four reads.** `GET /api/1/vitals`, `/api/1/lifetime`, `/api/1/version` and `/api/1/wifi_status`, and
  nothing else: there is no code that could send a `POST` or anything that changes the connector. No redirect is
  followed, each read has a connect and a request timeout, and at most 64 KB of an answer is read.
- **Plain HTTP, and why that is acceptable.** The connector serves its API on port 80 without TLS and without a
  sign-in, so the server reads it over plain HTTP. No password, token or cookie exists or is sent: a request carries
  the fixed path and a fixed User-Agent only. What comes back is what the connector shows any device on that network.
- **Only the owner's own network.** The address the admin typed (an IP address or a host name) is looked up, and every
  address it gives must be private, shared, link-local, loopback or IPv6 unique-local; anything on the internet is
  refused (`not_local`) before any connection, so this setting cannot make the server fetch from the internet. The
  connection goes to the address that was checked. Each connector is a `wall_connector` row in `/network`.
- **Admins only.** Every page and call about it is for admins (reads included), and every change writes an audit
  entry. Adding, changing, pausing or removing a connector asks for the admin's password again (and the two-step code
  when it is on); the test (one read of `/api/1/version` before saving) takes the admin's session alone and is
  audited too.
- **The serial number is identity.** It is shown to admins only, never kept in the ring of recent reads, written to
  the audit log or put in a plain export. The settings and session logs are sealed in the vault
  (`wall-connector/` in the data folder), as the sessions say when someone was home.
- Data from the Wall Connector is labelled as its own ("Data from the Wall Connector") and is never mixed into a car's
  history: it is shown beside a charge (its energy from the wall, the charging efficiency) and on the car's "Charging
  now" card.
- **One car's charge is never shown to another car's account.** A session goes to a car only by that car's own AC
  charge (or, while it goes on, its own live values) not at another place than the connector's, by the clear best
  match when several cars fit, or by an admin's word; a DC charge never gets one, and alike cars leave it an unknown
  car's (the reason is told only to an account that sees every car). A connector without a place feeds a car's
  "Charging now" only when its session is found to be that car's. The live block is shown only while the car itself says it is
  plugged in or charging there, and not at all when another car charges there too and the session is not shown to be
  this car's. Reports → Wall Connector shows an account that is not an admin only the connectors that charge one of
  its cars (or name none), their place only where it may see that place, and nothing of other cars' sessions: no
  total, share, efficiency, day or item is made from them (nor from an unknown car's), so no period it asks for, however
  narrow, shows one, and it gets no lifetime counters of a connector that may charge a car it does not see,
  nor its temperatures or when it was last read.

## The built-in MQTT broker

For a CAN Bridge app and a Sentry USB with no broker of their own, the server can be their MQTT broker
([sentry-usb-and-can-bridge.md](sentry-usb-and-can-bridge.md)).

- **Off until an admin turns it on**, and nothing of it is stored before (its setting is made by the first turn on and
  deleted by Remove). While it is off the web port is exactly as without it: it offers no `mqtt` ALPN, reads nothing
  ahead of HTTP and answers no CONNECT (HTTP refuses the bytes), so nothing of it can be probed or noted. Turned on,
  the read that tells MQTT from HTTP/1.1 counts in the request's header wait (20 s in all, as before). Only an admin who sees every car reads or changes it, with the password asked again (and the two-step code)
  for every change, each one in the audit log.
- **TLS only, on the web port.** MQTT is served only inside the web port's TLS 1.3, with its certificate: no new port,
  no plain MQTT (a plain CONNECT is closed unanswered). Clients pin the certificate's SHA-256, which the page shows; a
  renewed certificate has a new pin, and pinned clients need it. Its exposure is the web port's: anyone who can reach
  the web UI can try to sign in to the broker.
- **Generated passwords, kept hashed.** Each login's password is made by the server (256 random bits), shown once, and
  only its SHA-256 is kept (sealed by the database like every setting). Checking it takes the same time for an unknown
  user. A wrong password is answered after 1 s, and more than 10 failed sign-ins a minute from one address (an IPv6
  /64) are refused unchecked. A new password or a removed login disconnects its clients at once, a sign-in checked just
  before included (the login is checked again where the connection is added), and so does turning it off. A login goes
  on working when the admin who made it is removed or no longer sees every car, so that nothing in a car stops by
  itself: the admins who see every car get a notice until it has a new password or is removed.
- **Each login only its topics.** A `bridge` login (the CAN Bridge app) publishes and reads under its own prefix
  only; a `read` login (Sentry USB) reads its prefixes only and publishes nothing. Nobody subscribes to everything
  (`#`), to `$SYS`, or to a filter starting with a wildcard. Sentry Mate's own topics (`sentrymate/...`) only it
  publishes.
- **Limits** on packet size (64 KiB), clients (32), connections per login, subscriptions, retained messages (4,096,
  8 MiB in all; one login's clients 1,024 and 2 MiB, every login's together half, so Sentry Mate's own topics always
  have room), queued messages per client, messages per second per client, and a CONNECT within 10 s of the handshake:
  one client cannot take the server's memory or time. A SUBSCRIBE looks through the retained messages once per
  distinct filter, at most 64 filters a second a client, and the retained messages waiting for a client are at most
  one per topic however often it subscribes. A connection closed at any point (by the web port's own limits too)
  takes its session with it. The broker sits beside the web port's own limits per address.
- **Memory only.** Messages, retained or not, are never written to disk. What Sentry Mate publishes itself is CAN
  values of the cars an admin chose, while their live stream is on: never a position (the live stream carries none),
  never anything from the Tesla API or TeslaFi.
- **A server whose data moved away** serves no MQTT.

## The release check

The server can tell its admins when a newer image is published (Settings → Server and access, Server updates,
"Check for new releases"). It only says so: it never pulls, downloads or installs anything; updating stays `docker compose pull`.

- **Off by default; an admin's switch.** Until it is on, the server makes no connection and no DNS lookup for it.
  Turning it off stops it and drops what it learnt.
- **When:** once at the switch (and at each start while on), then once a day, 24 hours after the last check (later
  when GitHub's rate limit says to wait: no request goes before the time GitHub gave), and when an admin presses
  "Check now".
- **Only GitHub's API host, over TLS.** `api.github.com` on port 443, fixed in the program, with rustls and the
  public web roots (TLS 1.3, or 1.2 if GitHub's edge offers only that); plain `http://` is never used, redirects are
  never followed, answers are read up to 16 MB. Through the owner's HTTP proxy only when one is set in Settings
  (`outbound.proxy`).
- **What is sent, and nothing else:** `GET /repos/skittles-fivem/Sentry-Mate/actions/workflows/image.yml/runs?branch=main&status=success&per_page=1`
  (the newest published image) and, when that is not this build,
  `GET /repos/skittles-fivem/Sentry-Mate/compare/<this build's commit>...<the newest's commit>` (what changed),
  with the headers `User-Agent: sentry-mate`, `Accept: application/vnd.github+json`, `X-GitHub-Api-Version` and
  `If-None-Match` (the ETag of the last answer). No token, no cookie, no body, and no id of the server, a car or an
  account. GitHub sees the server's (or the proxy's) address and this build's commit, which is public. A local build
  (no commit) asks nothing.
- `/network` lists it (`release_check`, `api.github.com`, on or off, last used).

## Removing a car

An admin who sees every car can remove one, for good: Settings → Cars, the car, with its name typed again, your
password, and a code when two-step sign-in is on. An admin of some cars can't: other people's lists of cars change
with it. Nothing brings the car back but a backup made before.

- **The server starts again for it**, and removes the car before anything else of it runs, so nothing writes to the car
  while it goes. The other cars' pages and uploads pause meanwhile. What takes long is done after that in the background.
  A power cut or a full disk half way only delays it: the server goes on at its next start, or says on the pages why it
  can't.
- **What goes:** the car's history, its CAN logs and signing keys here, its upload tokens, its Sentry USB's pairing and
  logs, its picture, its schedules, imports that held only this car, and its place in everyone's lists and preferences.
  Export files waiting on the server are deleted, as each holds the car. With MQTT publishing on, its topics are
  cleared on your broker.
- **Lists never widen.** An account, or MQTT publishing, that had only this car has no car after, never every car.
- **What stays:** the audit log keeps the car's name, with who removed it and when. An import file that holds other
  cars too stays, with this car left out for good. A Wall Connector's energy figures stay, without the car. CAN logs
  under a key that belongs to no car stay, as they may be another's. Files that can't be read stay, and the audit log
  or the notice says so.
- **What the server can't reach:** backups, export files you downloaded and a server you moved from still hold the car.
  Tesla, TeslaFi and TeslaMate keep their own data; the car is not read from them here again until an admin matches it
  again. A CAN Bridge that still has a token of the car is refused. On most file systems and SSDs deleted data can be
  recovered for a while from the raw disk; it was stored encrypted.

## No way back without a backup

This version writes growing files in a newer format (format 2) as soon as it opens them to add to, from its first
start. Older versions can't open that format, so once it has run on a data folder, going back to an older image
needs a backup of the data folder made before the upgrade ([Backups](install.md#backups)).

The same goes for the lists of cars of the accounts: an account that was limited to some cars and is then given every car
keeps its file, which now says "every car". An older version can't read that, and doesn't let that account in.

## The export without encryption

Settings → Server and access can make an export file with nothing encrypted and every secret left out
(`kind: plain_no_secrets`; how and what: [Export without encryption](moving.md#export-without-encryption)). What
keeps it safe:

- **Where the secrets live, and what the file does with each.** The data folder is the only place it reads.
  - `accounts/account-<id>.sealed`: the password hash, the two-step secret and the one being set up, the recovery
    codes' salt and hashes. Left out.
  - `accounts/sessions.journal` (the sessions' token hashes) and `accounts/setup.sealed` (the set-up code's hash).
    Left out.
  - `tls/key.sealed` (the server's TLS private key) and `tls/` with it. Left out.
  - `vault.json` (the data key, wrapped) and `db/kv/names.key` (the key that names the key/value store's files).
    Left out; the key file and the recovery key are in the keys folder, which no export ever reads.
  - `tokens/` and `tokens.json`: the CAN Bridge upload tokens' hashes. Left out.
  - `tesla/accounts/<id>.json` (`tokens.refresh`, `tokens.access`), `teslafi/accounts/<id>.json` (`token.token`) and
    `teslamate-local/config.json` (`mqtt_password`, `db_password`): carried with those fields blank.
  - The database's settings: the MQTT broker's `password`, and the user, password and query of the addresses typed in
    Settings (`geocode.url`, `tiles.online_url`, the MQTT `ha_url`). Carried with those blank. The built-in MQTT
    broker's logins (their password hashes) are left out and the broker comes back off.
  - `.move/`, `.moving/`, `.importing/`, `.export/` (move codes, a move's session, a restore's state, the export
    files themselves): never carried, as for every export.
  - `web/imports/<id>/backup*` (the files uploaded to import, plain or packed): left out. A TeslaMate backup holds
    TeslaMate's own Tesla tokens (sealed only with TeslaMate's encryption key, often a well-known example key, and in
    the clear in backups before TeslaMate 1.20), which can control the car. The imports' jobs and the history they
    brought are carried.
  - The cars' VIN tags (`account.cars[].vin_tag` of the Tesla and TeslaFi accounts, the key/value store's
    `car/<id>/vin_tags`): keyed hashes made with this server's own key. Left out (the new server makes its own).
  - There is no reports-receiver or other inbound API key in the server: the upload tokens are the only one.
- **What is never guessed.** A file of the data folder this version does not know is left out and named, never
  carried, and so is a file of a kept folder that starts like one of the server's own sealed or packed formats
  (`SM` and capitals) without being one the export opens; the list of what is kept is in the code (`moving::plain::rule`), one rule per path, and a test makes a
  server with every integration set up with made-up tokens and passwords, accounts with passwords, two-step sign-in,
  recovery codes and sessions, upload tokens, a TLS key and the database's name key, makes the file, and fails if any
  token, password, hash or key is in it in any form (as it is, hex, base64).
- **The audit log is carried.** Its entries never hold a password, token or code (they say what was done, by whom and
  from which address); the same test checks the file for every secret, the audit's text included.
- **Who can make it.** Only an admin who sees every car, with their password and two-step code again, over HTTPS only
  (the pages and the API are on the HTTPS port alone), as the encrypted export. A watch account or an admin of some
  cars can make neither kind, nor list, download or remove one (an admin whose cars are limited while a file is kept
  can no longer reach it); the move code and the recovery key are kept from them the same way. One file at a
  time, kept a day after it was made or last downloaded, a week at most, and the audit log records `export-made` with
  the kind and each download.
- **It is still private.** It holds the cars' history and places in the clear. `README.txt` inside says so.
- **Its restore.** It needs the set-up code (the claim) like every first-run step, and makes the first admin there.
  Each file is sealed again as it arrives with the new server's own vault: no part of it is written to the disk in
  the clear, and the staging folder goes at the switch. Each file is checked against its SHA-256 and every path
  against the same rule (a file it never holds, an account's password file say, is refused), so a changed file is
  refused rather than restored. The other accounts come across unable to sign in until an admin sets their password;
  the integrations come across paused.

## Privacy

- Logs hold the car's GPS position. Treat the data folder as private, and anything you export from it
  ([Logs](commands.md#logs)).
- Contents are sealed, names are not. A copied disk shows each car key, and each log's UTC start time (it is in the
  log's name), so it shows when each car was recording.
- The certificate (`tls/cert.pem`) is in the clear. It is public anyway: anyone who can reach a port can read it, with
  the names in it ([Security](#security)).
- At the default log level (`info`) the server writes no log line per upload. With `RUST_LOG=debug`, the TLS
  library logs a few lines per connection (no names or addresses).

## When a log fails its check

Every log is kept as uploaded, whatever its check says, unless you turn on trimming old CAN logs, and then only
verified logs over 30 days old are trimmed: one that failed, isn't signed or waits stays whole. Each gets one of these results:

| Result | When |
|---|---|
| verified | Signed by the key the car key is paired with. The first signed log pairs it. A key trusted before keeps the logs that came while it was trusted. |
| unsigned | Not signed, and the car key isn't paired yet, or it was used before the pairing and the same file came back. |
| could not sign | Not signed, from a paired car key, and the bridge said why it couldn't sign. Not used unless the owner says so ([below](#pairing-and-the-owners-word)). |
| failed | A bad signature or sidecar, a changed file, not signed although the car key is paired, or signed by another key. Only the one that failed for being unsigned can be used on the owner's word. |
| waiting | The sidecar hasn't come. After 10 minutes the log is judged without it. |

- `log-checks --car c1` counts every log of a car as the app is told it, per `check_reason`, with when the failed
  runs were, naming no log or key ([Log checks](commands.md#log-checks)); Data health shows the same counts. `chain`
  shows the paired key's failed logs and the gaps ([The chain report](commands.md#the-chain-report)). `log decode`
  says one log's result.
- A log fails for what is wrong with it, never for an earlier log. A changed, cut, unsigned or wrongly signed log
  fails, and so does a log whose chain link contradicts the verified log before it. A log after a failed or missing
  one, whose own file and signature are fine, is verified and starts a new segment of the chain: the break shows
  once, as that log's failure or as a gap in the chain report and on Data health, and a missing log is asked of the
  car again ([Did each log arrive intact](cars-and-bridge.md#did-each-log-arrive-intact)).
- `log decode` decodes only `verified` and `unsigned` logs (and those an admin chose to use, below), unless `--any`.
- Every log without a signature says why (`unsigned_kind` of `GET /cars/{car}/logs`, and Data health): no sidecar
  came (`no_sidecar`), its sidecar has no `integrity` object, as an app from before signing writes
  (`no_integrity`), its sidecar says `signed: false` (`signed_false`), or the bridge tried and could not sign it,
  with its reason (`could_not_sign`). Records judged before the kind was kept get it when their failed logs are
  checked again by the newer rules (once, after the update); an unsigned log of a car not yet paired then that was
  never failed says `unknown`.
- A log signed by another key is marked failed. `keys` lists that key. Check it in the app, then trust it with
  `keys trust` ([A new signing key](#a-new-signing-key)): its logs are verified from then on.
- The app asks which logs arrived intact (`check` of `POST /api/can/logs/status`) and keeps a failed one. Its
  **Resend all** sends it again under its name: that copy takes the failed one's place, the failed copy is kept in
  `quarantine/` until the new one verifies, and the log's time stops being unknown once it does. A verified or
  waiting log is never replaced ([Did each log arrive intact](cars-and-bridge.md#did-each-log-arrive-intact)).
- A reinstalled bridge app or a new Screenmate has a new car key. Its uploads with the old token get
  `403 wrong_car`, so give it a new token. Its logs are kept under the new car key, which is paired by its own first
  signed log. Linking several car keys to one car is planned.

## Pairing and the owner's word

Pairing is what makes a log's data trustworthy: once a car key's first signed log has pinned its signing key, a log
without that key's signature is not used, because anyone with the car's upload token could have made it. Only the
owner can say otherwise, and only for logs that failed **for being unsigned and nothing else**:

| Kind | Sidecar | Result | Can be used on the owner's word |
|---|---|---|---|
| no sidecar | none came (judged without one after 10 minutes) | failed: not signed, but this car is paired | yes |
| no integrity | no `integrity` object (an app from before signing) | failed: not signed, but this car is paired | yes |
| signed false | `integrity.signed` is not `true`, no `error` | failed: not signed, but this car is paired | yes |
| could not sign | `integrity.signed: false` with an `error` | could not sign (the bridge's reason) | yes |
| a bad signature, another key's, another car key's, a changed or cut file, bad chain fields, a wrong name | | failed | **never** |

On Data health an admin's **Use unsigned logs** (`POST /cars/{car}/logs/use-unsigned`) asks the admin's password
(and two-step code) again, says how many logs of which kinds, and sets "use it anyway" on those logs only: a list
of names with any other log among them is refused whole (`422`, naming each and why). **Stop using**
(`DELETE` on the same route) takes it back. Each is an audit entry on the car (`can-logs-unsigned-used`,
`can-logs-unsigned-stopped`) with how many logs of which kinds; the logs are decoded (or left out) again and the
windows they are in rebuilt, so their drives appear (or go). The choice is kept with the log's record: judging it
again keeps it while the log still fails only for being unsigned, and drops it otherwise. A log in use is not
replaced by another copy sent under its name (a copy the owner never saw would take their word). The CAN Bridge app
is still told such a log failed (`check_reason: unsigned`): it is not signed.

**A log's time is no reason to use it by itself.** A log without a signature whose time is before the car key's
first signed log looks like one made before the app signed logs, but that time comes from the log's name, and
whoever holds the car's upload token chooses the name: counting such logs as usable on their own would let a
backdated log through, which is what pairing refuses. So nothing is used without the owner's word; the logs from
before the first signed log are only offered together, preselected, in the dialog ("only the N logs from before
this car's first signed log", `before_first_signed: true`), for an owner who knows their app signed nothing then.

## A new signing key

The CAN Bridge signs every log with a key kept in the Screenmate. The first signed log of a car key pairs it with
that key. A log signed by another key is kept, marked failed, and not used. That happens when the Screenmate's
keystore makes a new key, or when someone else, who has the car's upload token, uploads with it.

See the keys of a car. The car key is the last column of `token list`:

```bash
docker exec sentry-mate /sentry-mate keys <car key>
```

Each key shows as the CAN Bridge app shows it under **Log signing key**, with how many logs it signed, when its
first and last log came, and whether it is trusted. A new key says `not trusted: its logs are kept, not used`.

Then open the CAN Bridge app and look at **Log signing key**:

- **It is the new key.** Trust it. Copy the key from the list:

  ```bash
  docker exec -it sentry-mate /sentry-mate keys trust <car key> <signing key>
  ```

  It shows what will change and asks you to type `yes` and press Enter (`-it` lets you answer; `--yes` skips the
  question). Then the logs that key signed are used, and so are its later logs. The key trusted before stays trusted
  for the logs that came before; its later logs fail. It works with Sentry Mate running. Only a key that signed at
  least one of the car key's logs can be trusted.

- **It is not the new key.** Don't trust it: someone else signed those logs. Revoke the car's token, make a new one
  and put it in the app ([Tokens](commands.md#tokens), [The CAN Bridge app](cars-and-bridge.md#the-can-bridge-app)).
