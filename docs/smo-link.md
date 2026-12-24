# How good the SMO's connection is

The contract between the SMO app (the CAN Bridge on the car's Screenmate) and this server for one question: when the app
goes quiet, why? It lost its signal, it stopped or restarted, the unit sleeps or is off, or it is connected and the car's
CAN is quiet. It is separate from the CAN logs, the live stream and the app's own log, and never slows or blocks them.

## What the app sends

- Only to a server whose `GET /api/can/logs/ping` answers `"link": {"version": 1, "maxBody": 65536}`.
- `POST /api/can/link` on the upload port, JSON, at most `maxBody` bytes, with the uploads' address, certificate pin and
  `Authorization: Bearer <upload token>`.
- A reading every 15 s while the live stream runs, else every 60 s; at once when the network changes or comes back, or
  the unit is about to sleep or shut down. Without a connection the app keeps taking one every 15 s (the newest 500) and
  sends them all, with their own times, once it is back.

```
{ "run": "9f2c4e10a7b3d852",
  "readings": [
    { "seq": 412, "t": 1797530400123, "up_s": 8120, "event": "tick",
      "net": "wifi", "rssi_dbm": -71, "level": 2, "internet": true, "rtt_ms": 84,
      "can_age_ms": 40, "logs_waiting": 3, "last_upload_ms": 1797530100000, "upload_error": "timeout",
      "temp_c": 41.5 } ] }
```

| Field | What |
|---|---|
| `run` | 16 hex digits, new at each start of the app (the app log's `run`). |
| `seq` | Counts up from 1 within a run. The run and this number tell a reading of a car from all others. |
| `t` | The app's clock, Unix ms. |
| `up_s` | Seconds since the unit itself started. |
| `event` | `start`, `tick`, `net_lost`, `net_back`, `net_changed`, `sleep` or `shutdown`. |
| `net` | `wifi`, `cellular`, `ethernet`, `other` or `none`. |
| `rssi_dbm` | The Wi-Fi RSSI, or the mobile signal in dBm (RSRP on LTE and 5G). |
| `level` | 0 to 4, as Android rates the signal. |
| `internet` | Whether Android says the network has working internet. |
| `rtt_ms` | How long the last request to this server took. |
| `can_age_ms` | The time since the last CAN frame of any kind. |
| `logs_waiting` | Finished logs not yet uploaded to this server. |
| `last_upload_ms` | When a log last finished uploading, by the app's clock. |
| `upload_error` | Why the newest log upload failed: `timeout`, `dns`, `unreachable`, `refused`, `tls`, `cut` or `http_<status>`. |
| `temp_c` | How warm the unit itself is, in °C: its processor's sensor. |

`seq` and `t` must be there; any other field may be left out when it is not known. Fields the server does not know are
ignored, an event it does not know is a `tick`, a network it does not know is `other`, an upload error is `other`. A signal
that can't be real (0 or above, below -160, -127 or below on Wi-Fi) , a level over 4 and a temperature below -40 or above 125 °C are left out, the reading is kept.
Never in a reading: the network's name, an address, a phone number, a position.

## What the server answers

| Answer | When |
|---|---|
| `200 {"ok":true,"saved":n,"duplicates":n,"bad":n}` | The readings are on the disk: the app drops them all. `duplicates` were there already, `bad` can't be read (all of them when `run` is not 16 hex digits). |
| `400 bad_request` | The body is no such JSON, or was cut short on its way. |
| `401 bad_token` | The token is not in use. |
| `409 no_car` | The token has no car yet, or the car is gone. |
| `413 too_large` | Over `maxBody`: send fewer at a time. |
| `429 slow_down` | With `Retry-After`: over 120 requests of the token in 10 minutes (counted apart from the uploads', the live stream's and the app log's), or another request of the car is being answered. |
| `503` | With `Retry-After`: `no_space` (less than 4.25 GiB free: it stops before the uploads do), `not_stored`, `moving`, `moved`. |

Kept sealed in `data/link/<car key>/` for 7 days or 5 MB, the oldest deleted first. They go along in an export, a restore
and a move. Before the first reading nothing is written.

## What the server makes of it

`GET /api/v1/cars/{car}/link` ([ui-api.md](ui-api.md)), for everyone who sees the car. The newest reading is the one
that came in last (of one request, the one with the latest `t`): the app sends them oldest first, so a unit whose clock
went back is not taken for one that still sleeps. A `t` after the server got the reading, or over 7 days before, is not believed: the time it came in counts.

| `state` | When |
|---|---|
| `none` | The app never sent a reading, or none that is still kept. |
| `asleep`, `off` | The newest reading said `sleep` or `shutdown`. |
| `lost` | Nothing came in for 3 minutes (by the server's clock), with no goodbye. Why is known only once the app is back. |
| `restarted` | A new run began within the last 2 minutes. `rebooted`: by `up_s` the unit started after the last reading of the run before. |
| `no_internet` | `internet` is false, or there is no network. |
| `uploads_stuck` | `logs_waiting` over 0, and `upload_error` is set or `last_upload_ms` is over 5 minutes old (then the logs must have waited a minute too: one just finished is no trouble). |
| `weak` | Wi-Fi at -80 dBm or less, a mobile network at -115 dBm or less, or `level` 0. |
| `can_quiet` | `can_age_ms` over 60 seconds. |
| `ok` | None of these. |

The car's live stream counts too. The app sends both, so while its frames came in within the last 3 minutes the app is
never `lost`, `asleep` or `off`: it is `ok`, without a `state_since_ms`, and `heard_ms` still says when a reading last
came in (`live_ms`: the newest frame). Frames up to 45 seconds after the last reading are the last ones of a unit that goes.

The first that fits, in this order. `reasons` names each of `no_internet`, `uploads_stuck`, `weak` and `can_quiet` that
the last reading shows, also when the app is lost.

A spell of over 3 minutes in which nothing came in is an outage once it is over, unless it began with a goodbye. One said
offline (its reading comes in later) ends the spell there: the unit slept or was off from then on. `why` says what it was:

| `why` | When |
|---|---|
| `signal` | Readings from within it came afterwards and say there was no network. |
| `no_internet` | They say there was a network without internet. |
| `server` | They say there was internet: the app could not reach this server. |
| `unit` | None came, and the unit itself started within it. |
| `app` | None came, and a new run of the app began. |
| `paused` | None came, and it is the same run: the unit held the app still. |
