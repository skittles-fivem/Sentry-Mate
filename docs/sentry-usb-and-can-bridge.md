# Sentry USB and the CAN Bridge app on Sentry Mate's own MQTT broker

Sentry USB's winter preconditioning reads the battery's lowest and highest temperatures from MQTT, the way the CAN
Bridge app publishes them. Without a broker of your own, Sentry Mate can be the broker: it serves MQTT over TLS on its
web port, with the certificate the web UI uses. Nothing changes in docker-compose and no port is added.

Two ways to feed Sentry USB, which can be used together:

1. **The CAN Bridge app publishes** its signals to Sentry Mate's broker under `screenmate/...`, and Sentry USB reads
   them there.
2. **Sentry Mate publishes** a car's CAN signals itself, from the car's live stream, under `sentrymate/<car>/...`, in
   the same shapes, and Sentry USB reads those. The CAN Bridge app then needs no MQTT settings at all, only its live
   stream to Sentry Mate.

## Turn the broker on

1. Settings: Integrations > **Add** > **Turn on the built-in MQTT broker**. Confirm with your password. (Only an admin
   who sees every car can.)
2. On its page, **Add login** twice:
   - **CAN Bridge** with access **Publish and read under its prefix**, prefix `screenmate` (path 1 only);
   - **Sentry USB** with access **Read only**, prefixes `screenmate` and `sentrymate`.

   Each password is shown once: copy it into the app right away. A lost password is replaced with **New password**.
3. The page shows the settings to paste for each:
   - **CAN Bridge app** (MQTT settings): server `ssl://sentrymate.example:8443`, the certificate pin, the prefix and
     the user name.
   - **Sentry USB** (Sentry Mate MQTT): `mqtts://sentrymate.example:8443`, the prefix, the pin (as `AA:BB:...`), the
     user name.

   The host is the name in the server's certificate and the port is the web port, the one in the web UI's address.

## Sentry USB's settings

In Sentry USB's MQTT settings (Sentry Mate MQTT), exactly:

| Setting | Value |
|---|---|
| MQTT URL | `mqtts://<server>:<web port>`: the host in the web UI's address (the name in the server's certificate) and the web port, for example `mqtts://sentrymate.example:8443`. Copy it from the page's **Broker** row. Not `mqtt://` or `tcp://`: plain MQTT is never served. |
| Username | the **Read only** login's user name (the page's **User name** row, for example `sentry-usb`). |
| Password | that login's password, shown once when the login was added (or after **New password**). |
| Topic prefix | the page's **Topic prefix** row: `sentrymate/<car>` for path 2 (for example `sentrymate/red-car`), `screenmate` for path 1. It is always one the read-only login may read; the page warns when there is none. |
| Certificate pin | the page's **Certificate pin** row: the web certificate's SHA-256 as `AA:BB:...` (64 hex digits). A renewed certificate has a new pin: paste it again. |

Sentry USB subscribes to the prefix's topics below and needs nothing else: no port is opened, nothing changes in
docker-compose.

## Path 1: the bridge publishes

In the CAN Bridge app turn MQTT on with the CAN Bridge login and prefix `screenmate`. In Sentry USB use the Sentry USB
login and prefix `screenmate`. The app's status comes every 10 s and its temperatures at most twice a second when they
change; Sentry USB shows "CAN live" once two status messages have come with rising frame counts.

Tip: the bridge can publish every signal it decodes, two messages for each changed signal. The broker takes up to
12,000 messages (and 4 MiB) a second from one client and drops what goes over (the page counts them as Dropped); a
retained message, such as the bridge's status, counts in the bytes only. On a busy bus the bridge's signal filter keeps
the traffic to what is needed (`BMSminPackTemperature` and `BMSmaxPackTemperature` for Sentry USB), so nothing it
needs is ever dropped. The CAN Bridge's retained messages count against its login's own share (1,024 topics, 2 MiB),
so a bridge can never crowd out Sentry Mate's own topics or another login's status.

## Path 2: Sentry Mate publishes

1. Turn the car's live stream on (Settings: Cars > the car > CAN Bridge > Live stream).
2. On the broker's page, under **Sentry Mate's CAN topics**, turn them on and add the car. Its prefix is
   `sentrymate/<the car's name>` (for example `sentrymate/red-car`); it stays the same if the car is renamed.
3. In Sentry USB set the prefix to that, with the Sentry USB login.

While frames arrive, Sentry Mate publishes `status` every 10 s, and every CAN signal of the live stream when it
changes (at most twice a second) and again every 30 s even when it does not (so a reader that checks a value's age
keeps a steady one), under the CAN Bridge's names. All of them are retained, so Sentry USB has the values as soon as
it connects. What Sentry USB reads, under the prefix (`<p>`, for example `sentrymate/red-car`):

| Topic | Payload | For |
|---|---|---|
| `<p>/json/BMSminPackTemperature` | `{"name","message","bus","value","unit","label","ts"}`, `value` in °C (from the pack's coolest sensor, 0x332), `null` when lost | the battery's lowest temperature |
| `<p>/json/BMSmaxPackTemperature` | the same, the pack's warmest sensor | the battery's highest temperature |
| `<p>/status` | `{"source":"sentry-mate live stream",...,"totalFrames":N,...}` every 10 s, `totalFrames` rising with every frame; `offline` when the stream stopped | "CAN live": two statuses with a rising `totalFrames` |
| `<p>/json/CP_chargeCablePresent` | `value` 1 (`label` `CABLE_PRESENT`) or 0 (`CABLE_NOT_PRESENT`), from 0x25D | stop heating when unplugged |
| `<p>/json/CP_chargeCableState` | `value` 2 (`CHARGE_CABLE_CONNECTED`), 1 (`CHARGE_CABLE_NOT_CONNECTED`) or 0 (`CHARGE_CABLE_UNKNOWN_SNA`), from 0x25D | the same, the other way the cable is read |
| `<p>/json/DI_gear` | `value` 1 (`label` `DI_GEAR_P`), 2 R, 3 N, 4 D, 7 SNA, from 0x118 | stop heating out of Park |

Each `json/<Signal>` has a plain twin, `<p>/signal/<Signal>` (the label, else the value). A change of the cable or
the gear goes out within about a second of its frame. Every message is far below 64 KB (a few hundred bytes).

When the stream stops for 15 s, `status` becomes `offline` and the values are cleared: Sentry USB never reads an old
temperature as a current one. Turning the broker off, or stopping the server, sends `offline` to each connected
client first, then closes its connection.

Only CAN values are published, by their DBC names. A value Sentry Mate has from another source (the Tesla API,
TeslaFi, TeslaMate) is not mixed in, even when it is newer: those sources do not report the pack's coolest and warmest
temperatures, and their other values have no CAN signal name to publish under. Sentry Mate's CAN topics also go to the
built-in broker only, not to the broker of MQTT publishing (Home Assistant), which keeps its own layout.

## When it doesn't connect

- **"Not available"** (CONNACK 3): 32 clients are connected, or the login has 4 already. While the broker is off
  nothing answers MQTT at all: the client reports a TLS or connection error (the web port offers no MQTT then).
- **"Wrong user/password"** (CONNACK 4, "bad user name or password", or "not authorized"): check the user name and
  paste the password again, or give the login a new one. The CAN Bridge app (Paho) tries MQTT 3.1.1 and then 3.1; the
  broker takes both and gives both the same answer, so the app shows the real reason.
- **"Not allowed"** (CONNACK 5): too many failed sign-ins from this address in the last minute (wait a minute), or a
  bridge's last-will topic outside its prefix.
- **"Refused the subscription"**: the prefix is not one of the login's. The page's Sentry USB prefix is always one
  its read-only login may read, and it warns when there is none (a bridge prefix such as `screenmate-2` outside the
  reader's prefixes: remove the read-only login and add it again with that prefix).
- **A TLS or pin error**: the certificate was renewed (the pin changed: paste the new one from the page), or the client
  does not do TLS 1.3. Plain MQTT (`mqtt://`, `tcp://`) is not served.

The page's status shows the connected clients, messages a minute, refusals and the last error; the connection's list
in the Overview shows each sign-in, refusal and disconnect. Home Assistant does not use this broker yet: it keeps its
own (see [home-assistant.md](home-assistant.md)). Security: [security.md](security.md#the-built-in-mqtt-broker).
API: [ui-api.md](ui-api.md#integrations-built-in-mqtt-broker).
