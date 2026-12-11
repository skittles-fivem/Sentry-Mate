# Sentry Mate

A self-hosted Tesla logger, like TeslaMate, fed by the **Screenmate CAN Bridge** (SMO): the car's own CAN data, so
nothing ever wakes the car. One Rust program in one small Docker image: no database or dashboard containers.

Optional extra inputs: a **Tesla account** (the Owner API, off until you add one) and **imports** from TeslaMate, TeslaFi or
Sentry Six Manager. Every drive, charge and value says where it came from.

A **Tesla Wall Connector (Gen 3)** on your network can be added too: its local API is read (four `GET`s, never anything
that changes it; plain HTTP on the local network only, as the connector has no other, and nothing secret is sent) for
each charge's energy from the wall, the charging efficiency, and live amps, volts and phases on the "Charging now" card.
Gen 2 Wall Connectors have no API: the server says so. See [security](docs/security.md#the-wall-connector-input).

The Tesla account is read without ever waking a car: while it drives every 2.5 s (with Tesla's live stream beside
it), while it charges every 5 s, awake and idle every 60 s (then left alone so it can fall asleep), and asleep only
the list of cars every 30 s. An admin can make each slower, never faster. Sentry Mate sets no cap of its own: Tesla
does the limiting, and when it answers 429 the server waits as long as Tesla asks and says so (a notice with the
next try, and an audit entry).

**Status: early.** [Progress](docs/status.md) · [To do](docs/todo.md)

## Install

- **TrueNAS SCALE:** a custom app from [`truenas/sentry-mate.yaml`](truenas/sentry-mate.yaml):
  [steps](docs/install.md#truenas-scale).
- **Docker Compose:** [`docker-compose.yml`](docker-compose.yml): [steps](docs/install.md#docker-compose).

Then open `https://<server>:10101/`, type the set-up code from the log, and make the first admin. Point the CAN
Bridge app at `https://<server>:10100/api/can/logs` with a token from **Settings → Cars**
([The CAN Bridge app](docs/cars-and-bridge.md#the-can-bridge-app)).

## Stream Deck

Your cars' live values on Stream Deck keys: state, battery, range, charging (power, energy added, still to add, time
to full, done at, limit), temperatures, tyres, 12 V, odometer, speed, gear, power and software, one value a key. An
admin makes a read-only link in **Settings → Integrations → Stream Deck** for the cars they pick (the password asked
again; the token shown once and kept only as its SHA-256), and downloads the plugin there (`Sentry Mate
Stats.streamDeckPlugin`, source in [`ui/streamdeck`](ui/streamdeck)). Open the file to install it, drag **Car stat**
onto a key, paste the link and pick the stat. The link never reads a position or any other car, works only over
HTTPS, and carries the SHA-256 of the server's own certificate, which the plugin checks before it sends the token:
nothing to install on the computer. It installs beside Sentry Six Manager's plugin. Routes:
[`docs/ui-api.md`](docs/ui-api.md#integrations-stream-deck).

**Live, as the car sends it:** the logs come about once a minute, so for keys that follow the car (battery volts and
amps, power in and out, the coolant inlets, the motors, 12 V, speed) turn the car's **live stream** on in **Settings
→ Cars → the car → Uploads, tokens and keys → Live stream**. The CAN Bridge app then streams those CAN frames as it sees them, with the car's upload
token, and the keys update within a fraction of a
second. Kept in memory only, never stored: [`docs/cars-and-bridge.md`](docs/cars-and-bridge.md#the-live-stream).
Its **Show on the Overview** switch, under it (on with the stream; turn it off to keep the Overview on the stored
values), puts those values on the car's Overview too, as they change (up to four times a second), with a green
**Live** pill: shown, never stored. Fifteen seconds after the last frame (the Stream Deck's window too) the Overview
shows the car's other inputs again by itself and says so ("showing Tesla API / SMO"); the charts and history still come
from the logs.

## Guides

| | |
|---|---|
| [Install](docs/install.md) | Compose, TrueNAS, updates, backups, restore, Tesla account, ports, when it won't start |
| [Cars and the bridge](docs/cars-and-bridge.md) | Supported cars, the CAN Bridge app, imports from Sentry Six Manager |
| [Moving](docs/moving.md) | Another server in one step: a move code or an export file |
| [Home Assistant](docs/home-assistant.md) | Every car in Home Assistant over MQTT: setup, the broker's ACL, every entity, troubleshooting |
| [Sentry USB and the CAN Bridge](docs/sentry-usb-and-can-bridge.md) | Sentry Mate's own MQTT broker for the CAN Bridge app and Sentry USB, and the car's CAN signals on it |
| [Commands](docs/commands.md) | Every command, setting, port, limit and file |
| [Security](docs/security.md) | Encryption at rest, accounts, what leaves the server |
| [Rebuilds](docs/rebuilds.md) | What makes the server work its history out again, and why it never does so twice |
| [UI packs](ui/README.md) | The built-in design, Instrument (the others are archived: [ui/archived](ui/archived/README.md)) |
| [Development](docs/development.md) | Building, tests, CI, the crates |

## Licence

None chosen yet. Bundled third-party files keep their own licences
([DBC files](crates/dbc/files/README.md), [UI packs](ui/README.md); the time zone boundaries built into the
server, from the `tzf-dist` crate, are timezone-boundary-builder's data from © OpenStreetMap contributors, ODbL). Written from scratch; not affiliated with
TeslaMate, Tesla or Screenmate.
