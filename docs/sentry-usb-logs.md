# The Sentry USB's logs: the Sentry Mate / Sentry USB contract

- **Version:** v1.0.1, 2026-12-20: the answers to the Pi side's questions Q127 to Q132 (section 9). Nothing in the
  messages and no vector changed. Contract string in the vectors: `docs/sentry-usb-logs.md v1.0 2026-12-19`.
- **What it is:** the Sentry USB (the Pi in the car) sends every log it writes to the Sentry Mate it is paired with, by
  itself, whenever it can reach it. Sentry Mate keeps them, and shows them to admins under **Logs**.
- **Builds on** `docs/car-control.md`: its pairing (B.2), its keys (B.1), its signed envelope (D.1) and its strict JSON.
  Nothing of that contract changes except the one new system verb of section 6.
- **Test vectors (normative):** `crates/carlink/vectors/pi-logs.json`. Where the prose and a vector disagree, that is a
  bug of this document: raise it, and don't quietly match one side.

"SM" is Sentry Mate, "the Pi" the Sentry USB. All sizes are bytes, all times Unix milliseconds.

## 1. In short

1. The Pi keeps, for each file, how far SM has confirmed it. Whenever it has a route to SM and something is unsent, it
   sends the unsent bytes, one upload after the other, until it has caught up.
2. An upload is one HTTPS `POST`: a signed list of what is in it, then the bytes, gzip packed.
3. SM answers for each file "confirmed up to N" once those bytes are safely on its disk. The Pi moves its mark on that
   answer alone.
4. Sending something twice does no harm. Bytes SM holds already are not stored again.

## 2. The request

`POST https://<host>:<port>/api/v1/sentry-usb/logs`

- **Host and port** are the ones of the broker URL the Pi was paired with (SM serves its web pages, the broker and
  these uploads on that one port). **TLS** is checked as for that link: the
  pinned SPKI when the Pi has a pin, else the public certificate rules. Never plain HTTP, never a redirect followed.
- **Headers:** `Content-Type: application/x-sentry-usb-logs`, `Content-Length` (required), `X-Sentry-Mate: 1`
  (required). No cookie, no token: the signature says who it is.
- **Body:** the envelope, one line feed (`0x0A`), then the packed parts one after the other in the order of `files`.

The **envelope** is the outer object of D.1 on one line, `{"v":1,"t":"files","kid":…,"p":…,"sig":…}`, with:

- `t` is `files`, and the signature is Ed25519 over `"sentrymate-cmd/v1/files"` ‖ 0x00 ‖ payload bytes, by the Pi's key
  pinned at pairing (the same key as for `res` and `status`; there is no other key or token).
- The whole line is at most **65536** bytes without its line feed. It holds no line feed.
- The payload is strict JSON (D.1: no duplicate keys, integers only, no BOM).

The **payload** (unknown keys are ignored, so either side can add some later):

| Key | Type | Meaning |
|---|---|---|
| `v` | 1 | |
| `car` | text | the car slug of the pairing, e.g. `c1` |
| `sm_kid` | 16 hex | the kid of SM's command key the Pi pinned: an upload is for one Sentry Mate only |
| `n` | integer ≥ 1 | the upload's number, higher than every one the Pi ever sent with this key (section 5) |
| `at_ms` | integer ≥ 0 | the Pi's clock now |
| `synced` | boolean | whether that clock is set from the network (or GPS) |
| `boot` | text | the Pi's boot id now: 32 lowercase hex, `/proc/sys/kernel/random/boot_id` without its dashes |
| `tz_min` | integer −1440..1440 | minutes the Pi's local time is ahead of UTC now (for lines that name no zone) |
| `more` | boolean | whether the Pi has more to send after this one |
| `files` | array, 1..=64 | the parts, below |

A **part**:

| Key | Type | Meaning |
|---|---|---|
| `name` | text | the file's name: `^[a-z0-9][a-z0-9._-]{0,63}$`, no `..`. New names need no change here |
| `kind` | `"log"` or `"state"` | a log that grows, or a small file that is written whole each time (section 4) |
| `gen` | integer ≥ 1 | the file's generation (section 4) |
| `boot` | 32 hex or null | the boot these bytes were written in; null when the Pi can't tell |
| `from`, `to` | integers, 0 ≤ `from` < `to` | the bytes of that generation in this part, `to` not included |
| `lost` | boolean, optional | `true`: the Pi no longer has bytes that came before this part and were not confirmed: of this generation or, when `from` is 0, of generations before it (section 4) |
| `sha256` | 64 hex | of the part's bytes, **unpacked** |
| `packed` | integer ≥ 1 | the length of its gzip stream in the body |

Each part is a gzip stream of its own (one member). The order of `files` is the order they are stored in. The same
`(name, gen)` may come more than once in an upload, its parts in order.

**Sizes:** the body at most **2 MiB** (2097152), a part unpacked at most **1 MiB** (1048576), all parts unpacked together
at most **16 MiB**. The answer's `max_body` has the first one; a lower one there is followed from the next upload on.
`to` − `from` over 1 MiB, or their sum over 16 MiB, is `413 too_large`, from the list alone.

The line, its line feed and the sum of all `packed` make exactly `Content-Length`, else `400 bad_upload`. SM unpacks a
part only up to `to` − `from` bytes: more, fewer, a second gzip member or anything after the member is a `bad_part`, and
the other parts of the upload are still dealt with.

## 3. The answer

**`200`**: SM read the upload and dealt with every part. What it says it holds is on its disk for certain.

```json
{"ok":true,"n":42,"max_body":2097152,
 "files":[{"name":"archiveloop.log","gen":3,"confirmed":180224,"code":"ok"}]}
```

`files` has one entry for each part of the upload, in its order. `confirmed` is the end of the last byte SM has taken of
that generation, counted after the whole upload. A `lost: true` part that was taken closes the hole before it:
`confirmed` is then that part's `to`. The Pi sets its mark to it, **also when it is lower than the mark it had** (SM was
put back from an older backup). "SM holds" means here: has, or has had; what was deleted since, by age, by size or by an
admin, stays confirmed. `code`:

| `code` | Meaning | What the Pi does |
|---|---|---|
| `ok` | stored (the bytes SM held already were left out) | goes on from `confirmed` |
| `duplicate` | SM held all of it | goes on from `confirmed` |
| `gap` | `from` is beyond what SM holds, nothing stored | sends from `confirmed`; if it no longer has those bytes, from its oldest with `lost: true` |
| `bad_part` | the gzip stream, the length or the `sha256` is wrong, nothing stored | reads the file again and sends it again. After 3 tries in a row, a log: the next part starts at the old `to`, with `lost: true`; a state file: that version is skipped |
| `old_gen` | a lower generation than the newest, and none SM knows (section 4); nothing stored | **drops nothing**: every generation of that name that is not confirmed to its end gets a new number above `newest_gen` (which comes with this code), in the same order, and is sent from 0 |

A `200` counts only when its body is this JSON with `ok: true`, the same `n` and as many `files` as parts (a captive
portal answers `200` too).

**Anything else** stored nothing at all. The body is `{"error":{"code":…,"message":…}}`, as everywhere in this API; when it
is not, the Pi goes by the status alone.

| Status, `code` | Why | What the Pi does |
|---|---|---|
| `400 bad_upload` | the envelope or the payload is not as above | logs it, and sends each file in an upload of its own. A file refused alone is left out for 24 hours and the rest goes on; every one refused alone: tries again in an hour |
| `400 bad_input`, `403 csrf`, `415 bad_type` | a header is missing or wrong | tries again in an hour (a bug of one side) |
| `401 not_paired` | the kid, the signature, `car` or `sm_kid` is not of a pairing here (never said which) | tries again in an hour, and at once when the car-control link connects or a correctly signed `req` arrives (the `ping` at pairing is one) |
| `404`, `405` | a Sentry Mate from before this contract | tries again in 6 hours, or at the next connection of the car-control link |
| `408 timeout` | the body came too slowly | smaller batches |
| `409 old_upload` | `n` is not higher than the last one; beside `error` the body has `"last_n"` and `"gens"`, an object of file name → the newest generation SM ever had of it from this Pi key | sets its counter to `last_n` and sends again. A Pi that has lost its marks also begins every file named in `gens` with a generation above the one given there (section 4) |
| `409 moved` | the server's data moved away | tries again in an hour |
| `413 too_large` | over a size of section 2; the body also has `"max_body"` | smaller batches |
| `429` (any code) | too many requests | waits `Retry-After` seconds |
| `503` (any code) | busy, stopping, backing up, or too little room on its disk | waits `Retry-After` seconds (60 without one) |
| anything else, `3xx` too | a proxy, a captive portal, a failure of SM | as for a connection that breaks |

A connection that breaks before the answer: the Pi knows nothing, and sends the same bytes again as a **new** upload
(a higher `n`). They come back as `duplicate` when the first one had arrived.

**Waiting between tries:** 5 s, doubled each time up to 10 min, with a random part of up to a fifth. A success, a new
network, or `log-push-now` starts it again at once; `Retry-After` is always
kept to, up to 1 hour: a longer one counts as 1 hour. A new network ends it.

**The longer waits** (the 1 hour and the 6 hours of the table): `log-push-now` ends each of them at once, for one try; the
same answer again starts the wait anew. `log-push-now` never ends a `Retry-After`.

**Rate:** SM takes 600 uploads per 10 minutes from a Pi, and one at a time: a second one while another of the same Pi is
under way gets `503 busy` with `Retry-After: 2`.

**Order of checks**, the first failure answers: the headers and `Content-Length`; the envelope's line, at most 65536 bytes
and within 10 s (no line feed by then: `400 bad_upload`); the outer object (`400`); `kid` and signature (`401`); the
payload (`400`, `413`); `car` and `sm_kid` (`401`); the rate (`429`); one at a time (`503`); `n` (`409`); the length
against the list (`400`). Only then is a byte of the parts read. A request that fails up to the signature counts against
its address alone, never against the Pi. The body of a paired Pi has at least 60 s to arrive.

**An early answer:** SM may answer before it has read the whole body. The Pi reads while it sends, stops sending when an
answer comes, and goes by it. After such an answer SM reads on for a few seconds before it closes, so that the answer
arrives.

## 4. Files and generations

- A **log** grows at its end. `gen` starts at 1 and goes up by 1 each time the file begins anew: it was rotated,
  truncated or deleted, or a new boot begins in it (`kernel.log`, the journal): also where the
  Pi keeps one file over the boots, the generation ends at the line the new boot begins with. A file the Pi rewrites with
  its last lines is a new generation from 0; SM then has those lines twice, and none is missing. Offsets count from the start of the
  generation, not of the file on the disk.
- The Pi **finishes the old generation first** while it still has its bytes (the rotated file). What it no longer has
  is skipped: the part with the next bytes it does have says `lost: true`, and SM shows "some lines are missing here".
  With `lost: true` SM takes any `from` beyond what it holds; at or below it, `lost` changes nothing, and bytes SM has
  are never thrown away. When the end of a generation, or whole generations, are gone unconfirmed, the first part of the
  next one (`from` 0) says `lost: true`. SM shows the same when a log's `gen` is more than 1 above the last it has.
- A higher `gen` may come while the one before is not complete. A lower one than the newest is taken only when SM has a
  mark for that very generation (it took a part of it before, also when those bytes were deleted since); any other lower
  one is `old_gen`. SM keeps the marks of the newest 32 generations of a name.
- A **state** file is sent whole whenever its content changed since the last confirmed one: `gen` one higher, `from` 0,
  `to` its length, all in one part, without `lost`, its `(name, gen)` once in an upload; anything else is
  `400 bad_upload`. At most one version every **5 minutes** for each file (the newest content then); `log-push-now` sends
  what changed at once. Not sent: the same content again, an empty file, one over 1 MiB.
- The **`kind`** of a name never changes: a part of another kind than SM has for that name is a `bad_part`.
- One Pi key has at most **256 names**, ever. A part with one more is a `bad_part`, so names never hold a date, a number
  that counts up or anything else that makes new ones; the generation is what counts up.
- **Order:** `journal.log` first, then changed state files, then the other logs in turn, at most 256 KiB packed of one file
  in an upload while others wait. Within one file always the oldest bytes first.
- **`boot`** belongs to a part: a new boot begins a new part, also in a log that goes on over a restart. SM shows a mark
  between lines where it changes.
- **Lines** end with a line feed. The Pi may cut anywhere; SM joins what was cut. Bytes that are no UTF-8 are kept as
  they are and shown with a replacement character.
- **Redacted on the Pi, before the first byte is counted** (so offsets are those of the redacted text): VIN, BLE keys
  and tokens, Wi-Fi and share passwords, exact positions. Whole lines only: a last line without its line feed waits until it is complete, until
  the generation ends, or until it is longer than 64 KiB, and parts are cut from text already redacted (else half a
  secret would go out at a cut). The Pi keeps with each mark the place in its own file that belongs to it. When it
  can't find the exact place of a `confirmed` (the rules or the secrets changed, the journal was trimmed), it never
  guesses: it begins a new generation from the oldest text it has that may be unconfirmed. **Wi-Fi names (SSIDs), BSSIDs and LAN addresses are kept**: Wi-Fi drop-outs can't be
  told apart without them, they go to the owner's own server alone, and only its admins see them.
- The Pi keeps its marks (`name`, `gen`, the position in the file, `confirmed`) and `n` in one file, written whole
  (temporary file, fsync, rename) after an answer, so they are lost together. **A Pi without them starts with `n` = 1.**
  If SM has had anything from this key, that gets `409 old_upload` with `gens`, and the Pi goes on with higher
  generations, from the start of what it has. SM then has some lines twice, and none is missing. A Pi that lost its marks
  never sends an `n` above 1 before such an answer or a `200`.

**What to send.** The names SM has words for (any other name is shown as it is):

| `name` | `kind` |
|---|---|
| `archiveloop.log`, `shutdown.log`, `kernel.log`, `journal.log`, `sentryusb-update.log`, `sentryusb-recovery.log`, `sentryusb-ble.log`, `sentryusb-ble-disconnects.log`, `keep-accessory.log`, `sentryusb-manager-link.log` | `log` |
| `wifi-health-latest.txt`, `storage_health.json`, `disk_health.json`, `sentryusb-ble-health.json`, `sentryusb-ble-status.txt`, `archive_in_progress.json`, `sentryusb-winter-precondition.json`, `sentryusb-battery-heat.json`, `sentry-mate-control-notes.txt`, `diagnostics.txt` | `state` |

- `sentryusb-manager-link.log.1` is no file of its own: it is the generation before of `sentryusb-manager-link.log`.
- `journal.log` is the systemd journal of the Sentry USB's services, as text, one generation a boot, written with
  `journalctl -o short-iso-precise` (its times then name their zone). It is in memory on the Pi, so it goes first. While it
  can't be sent, the Pi writes its unsent text (redacted) to its disk at least every 60 s and at shutdown, at most
  8 MiB, the oldest dropped first (`lost: true`), and sends it after the restart as the generation of the boot it is
  from. Before a planned restart it tries one upload, for at most 5 s, and never holds the restart up for longer.
- `diagnostics.txt` is the web UI's diagnostics report. It is made and sent on `log-push-now`, and at most once a day
  otherwise.
- The car-command log stays with `log-sync` (D.8) and is not sent here.

**Times.** SM reads the time at the start of each line: ISO 8601 (`2026-12-19T18:29:04.123456-0600`, `…Z`, a space in
place of the `T`), `date`'s own (`Sat Dec 19 18:29:04 CST 2026`, `Sat 19 Dec 18:29:04 CST 2026`), and syslog's
(`Dec 19 18:29:04`). A line whose time names no zone, or one by letters other than `UTC`/`GMT`/`Z`, is read with
`tz_min`. A line without a time has the one of the line before it. **The Pi writes ISO 8601 with a zone in the
logs it begins anew**; one that has always had `date`'s own format (`archiveloop.log`) keeps it. Only lines written
around a change to or from summer time can then be an hour off.

## 5. Numbers and replays

- `n` goes up with each upload, also after one that failed. SM takes `n` in the same durable write as the parts: only a
  `200` uses it up. It keeps the highest it accepted from that Pi key and refuses the rest (`409 old_upload`). An upload recorded on the way can so never be played again, also after the owner deleted
  the logs. `n` need not be without holes.
- `at_ms` is **not** checked against SM's clock: a clock that is wrong is one of the things the logs are for. SM shows
  when a part was received, and marks parts of a Pi whose clock was not set.
- A Pi with a new key (New Pi key) starts again at 1, once the new key is pinned.
- **Whose marks:** they belong to one Pi key, one `sm_kid` and one `car`. Unpairing keeps `n` and the generation
  numbers. When one of the three is another at the next pairing, the Pi keeps its generation numbers but sets `confirmed`
  of every generation it still has to 0, and sends them all from the oldest. What SM holds already comes back as
  `duplicate`, which costs one part for each generation. With the same three, the marks stay. SM keeps `n` and its marks
  for each car and Pi key for good: over an unpair, a delete of the logs, and the 90 days.
- **When SM takes uploads:** whenever the car has a pinned Pi key that verifies and `sm_kid` is the one in its pairing,
  whatever else is so: the link or the broker down, car control off, the pairing `pi_key_mismatch` or `needs_repair`.
  While a car is being paired again, its old pairing counts until the new key is pinned. One Pi key may be pinned for
  more than one car: `car` says which.
- After the pairing is removed on SM, its Pi gets `401`. The logs stay with the car until they are too old or an admin
  deletes them. The Pi stops for good when the pairing is removed on the Pi.

## 6. `log-push-now`

A new **system verb** of the car-control link (E.3), with the args `{}`: "send everything you have now, with a new
diagnostics report". Group system, tier 0, window 25 s, wake not applicable, actor `sys`. It is treated like `log-sync`
in every rule: never busy, works with the master switch off and in any gear, never touches or wakes the car, refused by
no limit and counted in none, and never accepted on `POST …/commands`. Wherever `docs/car-control.md` names `log-sync`
beside `ping` and `cancel`, `log-push-now` is meant too; `registry.json` and `checks.json` have its cases. Args with any
key are `bad_args`. Like every verb it is refused `clock_unsynced` while the Pi's clock is not set; the Pi's own uploads
do not depend on the clock and go on.

- The Pi answers the final `done`/`ok` **at once, when it is taken**, then sends. What it sends is the uploads of
  section 2, not an answer on the link. A push under way goes on; the verb then only asks for the report.
- SM sends it only to a Pi whose status lists `log-push-now` in `verbs`. A Pi that lists it has this contract.

## 7. Never in the way

Rules of the Pi alone:

- At most one upload at a time, at the lowest CPU and disk priority; parts read in pieces, never a whole log in memory.
- Paused while footage is being archived if it would slow that, but **never longer than 5 minutes**: then one batch of at
  most 256 KiB goes all the same, `journal.log` and `archiveloop.log` first, and again every 5 minutes while the
  archive runs (a stalled archive is one of the things the logs are for). `log-push-now` ends the pause at once.
- **Batches** of about 1 MiB packed. An upload that takes longer than 60 s is given up. After that, a `408`, a `413` or a
  broken connection, the next batch is half as large, down to 32 KiB; after three successes in a row it doubles again, up
  to 1 MiB or `max_body`. A state version that can't be sent three times in a row is skipped until its content changes; only answers about that
  version count: a `bad_part` for it, and `400 bad_upload`, `408` or `413` when it was sent alone. A broken connection,
  `401`, `403`, `404`, `405`, `409`, `415`, `429`, `503` and `400 bad_input` never count.
- A failure is one line in `sentryusb-manager-link.log`, at most one a minute, and never an error anywhere else. A
  successful upload writes nothing into any file or journal that is sent. Lines about uploading never start an upload by
  themselves: they go along with the next one that has something else, or with `log-push-now`.

It is always on once paired, and has no switch (the owner's wish).

## 8. What Sentry Mate does with them

- Kept sealed in the data folder, `pi-logs/<car>/<kid>/`, for **90 days**, at most **500 MB** a car. Over
  that, old versions of state files go first (the newest 200 of each stay), then the oldest parts of the logs. Both count
  from when SM received a part, by SM's clock, never by the Pi's. They are part of a backup and of a move. Nothing of them leaves the server, and nothing they say is written into
  the server's own log.
- Only admins who see the car see them: **Logs → Sentry USB logs**. Each file is one log over all its generations, with
  a search and a time filter, a download of the file, or of everything as a zip, and "Get the logs now"
  (`log-push-now`). Downloads and deletes are in the audit log.
- Deleting them keeps what was confirmed, so the Pi does not send the old lines again.

## 9. Questions and answers

| The Pi side's question | Answer |
|---|---|
| A key or token of its own for uploads? | No: the pairing's key, with a message type of its own (`files`), so nothing signed for one use fits the other. |
| Keep SSIDs and LAN addresses? | Yes, section 4. |
| How long? | 90 days or 500 MB a car, whichever comes first. |
| Batches of 1 to 4 MB? | At most 2 MiB packed; about 1 MiB is best. |
| Q127: does `log-push-now` end the 1-hour and 6-hour waits? | Yes, all of them, for one try; never a `Retry-After` (section 3). |
| Q128: a limit for `Retry-After`? | 1 hour, and a new network ends it (section 3). |
| Q129: is each boot in `kernel.log` a generation? | Yes, as the Pi does it, the rewrite too (section 4). |
| Q130: may `archiveloop.log` keep `date`'s format? | Yes (section 4). |
| Q131: which failures count toward skipping a state file? | The Pi's list (section 7). |
| Q132: which port? | The broker URL's; it is SM's one web port (section 2). |
