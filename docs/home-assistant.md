# Home Assistant

[← Back to the README](../README.md)

Sentry Mate can publish every car to an MQTT broker. Home Assistant reads it from there. With discovery on, each car
turns up in Home Assistant as its own device, with over ninety read-only entities. You write no YAML. This guide
takes you from an empty Home Assistant to working devices.

The link only reports. Home Assistant can read the cars, but it can't lock them, wake them or change any setting
through Sentry Mate ([Never commands](#never-commands)).

Sentry Mate also has a broker of its own, for the CAN Bridge app and Sentry USB
([sentry-usb-and-can-bridge.md](sentry-usb-and-can-bridge.md)). It is not for Home Assistant yet: the publishing below
goes to a broker you run (Mosquitto, Home Assistant's add-on), not to the built-in one.

The host names, addresses and car below are made up: `broker.example`, `https://sm.example` (the Sentry Mate server),
`192.0.2.10` and "Car 1" (`c1`). Use your own.

- [What you get](#what-you-get)
- [Set it up](#set-it-up)
- [The broker's ACL](#the-brokers-acl)
- [TLS and the pinned certificate](#tls-and-the-pinned-certificate)
- [Location publishing](#location-publishing)
- [Events and automations](#events-and-automations)
- [How fresh the values are](#how-fresh-the-values-are)
- [Unavailable and unknown](#unavailable-and-unknown)
- [When Home Assistant restarts](#when-home-assistant-restarts)
- [Choosing the cars, and removing a device](#choosing-the-cars-and-removing-a-device)
- [Changing units](#changing-units)
- [Troubleshooting](#troubleshooting)
- [Never commands](#never-commands)
- [Every entity](#every-entity)

## What you get

- **One device per car**, named as the car is in Sentry Mate ("Car 1" when it has no name). The maker is Tesla and
  the model comes from the VIN, which itself is never published. Two Sentry Mate servers with different topic
  prefixes on one broker never share a device.
- **Read-only entities on the device**: sensors, on/off sensors, a device tracker (only with location publishing on)
  and an event entity for drives and charges. The full list with every entity id is at the end:
  [Every entity](#every-entity).
- **Entity ids that don't depend on names.** Sentry Mate asks Home Assistant for an id made from the topic prefix,
  the car and the value, such as `sensor.sentry_mate_c1_soc`. Renaming the car leaves it alone, and two cars never
  clash. Home Assistant keeps the ids of entities it made before. If you set up before this version, yours may
  have come from the names: look them up in Settings > Devices and services > Entities. A Home Assistant release too
  old to read the requested id names new entities from the device and entity names instead.
- **"Visit" on the device page** opens that car's overview in Sentry Mate, once you set the device link
  ([Set it up](#set-it-up), step 6).
- **The plain topics**, for Node-RED, scripts or any other MQTT client, with or without Home Assistant. Each value
  has a retained topic, as text in the server's units: `sentry-mate/cars/c1/soc`, `sentry-mate/cars/c1/gear`
  and so on. Subscribe to `sentry-mate/cars/+/#` for every car. `sentry-mate` is the default topic prefix.

Values go out only when they change. A value the car did not send is not published, so the broker keeps the last
one it had. A value that stops being known is published empty, and with discovery on it first gets the text `None`
(not retained) on the same topic, so a flow should skip `None` and empty messages ([Unavailable and unknown](#unavailable-and-unknown)).

## Set it up

You need a broker that Home Assistant and Sentry Mate both reach. Mosquitto works well, for example Home Assistant's
own Mosquitto add-on or a container next to it. Give each side its own broker user.

On the Sentry Mate side, every step is on **Settings → Integrations**. Only an admin who sees every car can change it,
because it publishes every car (an admin of some cars sees a read-only view). A "Set up Home Assistant" checklist at
the top of the Home Assistant panel shows how far you are, with a button to each field. A change that publishes more
than before (publishing turned on, the position, another car) or to another broker asks for your password again, and
the two-step code if you use one; what is set up already goes on without asking.

1. **The broker.** In the **MQTT broker** panel, type the broker's **Host** (`broker.example`) and **Port** (8883 with
   TLS, 1883 without), then the **User name** and **Password** of Sentry Mate's broker user. Leave **Encrypt the
   connection (TLS)** on. Without TLS the server never sends or saves a password. For a broker with its own
   (self-signed) certificate, paste its SHA-256 into **Pinned certificate**
   ([TLS and the pinned certificate](#tls-and-the-pinned-certificate)). Leave **Topic prefix** at `sentry-mate`
   unless two servers share the broker. Press **Save connection**.
2. **Test.** Press **Test the saved settings**. It connects with exactly what publishing would use and sends one
   message, not retained, to `sentry-mate/test`. A failure gives one of seven codes:
   [Troubleshooting](#troubleshooting).
3. **Publish.** Turn on **Publish to the broker**. The checklist's "Connected" step turns done once the broker
   accepts the connection.
4. **Home Assistant's MQTT integration.** In Home Assistant go to Settings > Devices and services > Add integration >
   MQTT. Give it the same broker (`broker.example`, port 8883, TLS in the advanced options) with Home Assistant's own
   broker user, not Sentry Mate's. In the MQTT options keep **discovery** on with the prefix `homeassistant`, and
   keep the **birth message** on ([When Home Assistant restarts](#when-home-assistant-restarts)). This is all done
   in Home Assistant's screens, not in YAML.
5. **Discovery.** Back in Sentry Mate, turn on **Home Assistant discovery** in the Home Assistant discovery panel.
   Its **Discovery prefix** must match Home Assistant's (`homeassistant` unless you changed it there). Each car now
   appears in Home Assistant under Settings > Devices and services > MQTT, under its name.
6. **The device link (optional).** Set **Link on the device page** to this server's https address as Home Assistant
   users reach it, such as `https://sm.example` or `https://192.0.2.10:8443`. The links use only its scheme, host and
   port: a path is left out of them, so a Sentry Mate behind a reverse proxy under a path (`https://sm.example/sentry`)
   gets links that miss it. An address with a user name or a password is refused. Each car's device then links to
   `https://sm.example/cars/c1`.
7. **The position (optional, off by default).** Turn on **Publish the position** only if you want the map, zones and
   distance to home: [Location publishing](#location-publishing).

The same page shows what is published for a car you pick, the entity list with every entity id, dashboard cards to
paste (Edit dashboard, Add card, Manual) and an automation to copy, all with the exact ids.

## The broker's ACL

For a Mosquitto broker with an `acl_file`, the checklist gives this to copy, filled in with your prefixes. The user
names are examples:

```
# Sentry Mate publishes its topics and the discovery messages
user sentry-mate
topic write sentry-mate/#
topic write homeassistant/#
topic read homeassistant/status

# Home Assistant reads the topics; discovery is its own
user homeassistant
topic read sentry-mate/#
topic readwrite homeassistant/#
```

- Sentry Mate writes its own topics (`<prefix>/#`) and the discovery configs (`<discovery prefix>/#`). It reads one
  topic only, `homeassistant/status`, to follow Home Assistant's restarts. Without that read it still publishes. It
  just doesn't follow the restarts, and the MQTT connection's log says so once (`subscribe_refused`).
- Home Assistant reads Sentry Mate's topics, and writes its own birth message and its own changes to discovery (a
  device deleted there).

## TLS and the pinned certificate

- The link uses TLS unless you untick it. It uses TLS 1.3 only, through rustls.
- A broker with a public certificate (one that chains to a public CA and matches the host name) needs nothing more.
- A broker with its own, self-signed certificate is trusted by its **pinned SHA-256** alone: the certificate's
  fingerprint, 64 hex digits, colons allowed (openssl's `sha256 Fingerprint=` line works too). There is no "accept
  any certificate" switch. When the broker gets a new certificate, the test answers `pin_mismatch`: paste the new
  fingerprint.
- Without TLS (on a trusted local network only) no password is ever sent, and the server refuses to save one.
- Home Assistant's side is separate: for a self-signed broker, give its MQTT integration the broker's CA in the
  advanced options.

## Location publishing

The position is a separate opt-in, off by default: **Publish the position** under the topics' rules.

- **Off:** the topics `latitude`, `longitude` and `location`, and `route_destination` (it says where the car is going),
  are published empty. That clears any value published earlier. The device tracker's config is sent empty, so Home
  Assistant removes a tracker made while it was on. Events leave out positions and addresses.
- **On:** the device tracker `device_tracker.sentry_mate_c1_location` puts the car on Home Assistant's map, home or
  away by zone. Home Assistant's own Proximity helper (Settings > Devices and services > Helpers) gives the distance
  to home from it. `route_destination` is published, and events carry their positions and addresses.
- Anyone who may read the broker, or Home Assistant, can then follow where each car is. `place` (the saved place's
  name), `heading` and `elevation` are published either way.

## Events and automations

Each car has one event entity, `event.sentry_mate_c1_event`, with the event types `drive_started`, `drive_ended`,
`charge_started`, `charge_ended`, `software_changed`, `user_present`, `update_offered` and `update_gone`. The events go to
`sentry-mate/cars/c1/event`, not retained, once each as the
server records them. A drive's end goes out once the car's data goes on past it. Each one is JSON with
`event_type`, `car` (the number, `1`), the id as text in `drive` (a drive's) or `charge` (a charge's), times in ISO 8601 UTC, its summary in the
server's units (named in `units`) and `null` for anything not known. Home Assistant shows these fields as the
entity's attributes:

- `drive_started`: `start`, `start_place`, `start_soc`, `start_range`, `start_odometer`.
- `drive_ended` adds `end`, `end_place`, `duration_min`, `distance`, `energy_used_kwh`, `efficiency`, `speed_max`,
  `power_max_kw`, `power_min_kw`, `end_soc`, `end_range`, `end_odometer`, `outside_temp_avg`, `inside_temp_avg`,
  `ascent` and `descent`.
- `charge_started`: `start`, `place`, `kind` (`ac` or `dc`), `start_soc`, `start_range`.
- `charge_ended` adds `end`, `duration_min`, `energy_added_kwh`, `energy_used_kwh`, `power_max_kw`, `end_soc`,
  `end_range`, `battery_temp_avg`, `outside_temp_avg` and `cost` (in the place's currency).
- `software_changed`: `update` (its id), `at`, `version` and `version_source`.
- `user_present`: `at` and `place`, when someone is in the car and nobody was before.
- `update_offered`: `at`, `version` and `installed_version` (the one the car runs), when an update waits to be installed.
- `update_gone`: `at`, `version`, `installed_version`, `last_waiting`, `first_gone` and `service_mode`, when an update
  that waited is gone and the car runs the version it ran before. It is sent once that is sure, some minutes after it
  went. `service_mode` is `true` when the car said it was in service mode in that time; why it went is not known.
- With location publishing on, those of a drive, a charge and `user_present` also carry `latitude`, `longitude` and
  `address` (with `start_` and `end_` for a drive).

A `drive_ended` gives the energy the drive's page shows, one worked out from the range used for an imported drive
without its own. A `charge_ended` gives the `energy_added_kwh` and `kind` the charge's page shows, put right or worked
out where the recorded ones are not the charge's; its `charge_started` tells what was known then.

An automation for a drive that ended, for Home Assistant's automation editor (Edit in YAML):

```yaml
alias: "Car 1: drive ended"
triggers:
  - trigger: state
    entity_id: event.sentry_mate_c1_event
    not_from:
      - unavailable
      - unknown
conditions:
  - condition: template
    value_template: "{{ trigger.to_state.attributes.event_type == 'drive_ended' }}"
actions:
  - action: notify.notify
    data:
      message: "Car 1 finished a drive."
```

Home Assistant keeps the entity's last event. When the entity comes back after a restart of Sentry Mate, the broker
or Home Assistant, it shows that event again. The `not_from` skips it, so no old drive fires twice.

For a reminder that a door was left open, trigger on `binary_sensor.sentry_mate_c1_doors_open` (or `trunk_open`,
`frunk_open`) being on for five minutes.

## How fresh the values are

Values reach Sentry Mate about **75 s** after the car sent them: the car logs a minute at a time, then uploads it.
That is fine for reminders, logs and dashboards, and too late to open a garage door as the car pulls up. Leave that to
the car's own HomeLink. The values that come from the Tesla API, TeslaFi or local TeslaMate (the lock, the windows,
the schedule, the route, the software) arrive at that input's own pace. `updated` says when the values were recorded
on the car.

## Unavailable and unknown

**Unavailable is the connection, not the car.** Every entity's availability is the connection's own topic,
`sentry-mate/status`. It is `online` while Sentry Mate is connected and `offline` when it stops or the link drops
(the broker's last will). So every entity of every car turns unavailable together when Sentry Mate or the broker is
away. This is on purpose: a car asleep in the garage keeps its last values and stays available, instead of turning
grey every night. To see whether a car's data is fresh, use `state` (`asleep`), `updated` and `healthy`.

**Unknown is a value that stopped being known.** A value Sentry Mate published and no longer knows (the energy at the
destination once the route ended, the while-charging values once the car stops sending them, an API value gone
stale) is published empty, which clears the broker's copy. Home Assistant would not show that as unknown: a number
or an on/off sensor ignores an empty message and keeps the last value, a choice refuses it, a time logs it as
invalid, and a text sensor takes it as an empty text. So with discovery on, the value first gets `None` (not
retained), which Home Assistant shows as **unknown** on any sensor, and every text, choice or time sensor reads an
empty message as `None` too (its `value_template`), so the empty message right after, or a retained one Home
Assistant reads after a restart, leaves it unknown (a number or an on/off sensor needs no template: it ignores the
empty message). The place is the one exception: empty there means at no saved place, a value of its own. Home
Assistant trims what a template gives, so a text on such a sensor loses any spaces at either end. A value that went
unknown while the link was down, or just before it dropped, is cleared once Sentry Mate is connected again. One that
went unknown while Sentry Mate itself was stopped stays until the car sends it again, but for the energy at the
destination and the while-charging values (charge power, charger type and phases, current limit, time to full, energy
to finish): those are cleared on each connection while unknown. An API value that goes stale is cleared then, even if
its input stopped answering.

## When Home Assistant restarts

The discovery configs are retained, so a Home Assistant restart on a broker that keeps them finds every device again
by itself. For a broker that lost them (a Mosquitto without persistence, a new broker container) Sentry Mate follows
Home Assistant's **birth message**:

- With discovery on, it subscribes to exactly `homeassistant/status` (QoS 0, no wildcard), the one topic it reads.
- When Home Assistant says `online` there, as it starts, Sentry Mate waits a random moment of up to 5 s and sends
  every car's discovery and values again on the running connection. It does so at most once per minute
  (`limits.rediscover_gap_s`, 60 s). A retained copy of `online`, `offline` and any other payload are ignored (a
  packet larger than 1 KiB is not: see `incoming_too_big` below). Nothing received is kept, logged or handed on.
- **Keep Home Assistant's birth message on** (MQTT options, topic `homeassistant/status`, payload `online`). That is
  Home Assistant's default.
- Home Assistant says `online` on `homeassistant/status` whatever its discovery prefix. With another discovery prefix,
  set its birth message topic to `<prefix>/status` as well, because that is the topic Sentry Mate subscribes to.
- A broker that sends a packet larger than 1 KiB on that topic ends the connection. The next connections then don't
  subscribe for an hour. The log says `incoming_too_big`, and publishing goes on meanwhile.

You can also do it by hand: **Send to Home Assistant again** in the Home Assistant discovery panel sends every car's
device and values again now, with no restart. It needs publishing and discovery on, and works once per 10 s. Events
are not sent again.

## Choosing the cars, and removing a device

- **Cars published** (Settings → Integrations) chooses which cars publish: **All cars, new ones included** (the
  default) or a list you tick. A list does not take in a car added later until you tick it.
- A car taken off the list is cleared from the broker before the new settings publish: each of its value topics
  gets an empty retained message, and with discovery on its configs do too, so Home Assistant removes its device.
  The other cars, and the shared `sentry-mate/status`, are left alone. While publishing is off, the clearing waits
  until it is turned on again on the same broker, but a restart of the server in between forgets it, so take a car
  off with publishing on. A clearing that fails (the broker away) shows in the status and is tried again every 5
  minutes while publishing, and at the next save; a restart forgets that too.
- **Deleting a device in Home Assistant** only lasts until Sentry Mate sends discovery again (a reconnect, a restart,
  Home Assistant's birth message or **Send to Home Assistant again**). To keep a car out of Home Assistant, take it
  off **Cars published**.
- **Turning discovery off**, or changing the topic prefix or the discovery prefix, first removes every device from
  Home Assistant under the old layout, at the save. A new topic prefix also clears the old retained values.
- A rename sends the device again at once with the new name. The entity ids stay as they are.

## Changing units

MQTT uses the server's units (Settings → Display and units, the server defaults): km or mi (with km/h or mph, and m
or ft for elevation), °C or °F, bar or psi. When they change, the publisher starts again and sends every config with
the new unit, and the values in it. For a sensor whose long-term statistics
were in the old unit, it may list an issue under Developer tools > Statistics, where you choose what to do with the
old history.

## Troubleshooting

The test, and the running publisher's `last_error` in the MQTT status, give one of these codes:

| Code | What it means | What to do |
|---|---|---|
| `no_host` | No broker host is set. | Type the broker's host name or address in **Host**, and save the connection. |
| `invalid_settings` | The saved settings don't go together. | Check the port, the TLS switch and the pin: a pin or a password needs TLS on. |
| `settings_unreadable` | The saved settings could not be read. | The server tries again by itself. If it stays, check the data disk. |
| `connection_refused` | The broker refused the connection, or nothing listens there. | Check the host and the port, and that the broker listens there (8883 with TLS, 1883 without). |
| `auth_failed` | The user name or password was refused. | Check Sentry Mate's broker user and its password (on Mosquitto, the user in its password file). An ACL never refuses the connection: a missing write there fails silently, see below. |
| `tls_failed` | TLS failed. | The broker needs TLS 1.3 and a certificate valid for the host. For its own (self-signed) certificate, paste its SHA-256 as the pin. |
| `pin_mismatch` | The certificate didn't match the pin. | The broker's certificate changed: paste the new SHA-256 as the pin. |
| `timeout` | The broker didn't answer in time. | Check that this server reaches the broker (firewall, VPN, the right address), then test again. |

Two more show only in the MQTT connection's log, while publishing goes on:

- `subscribe_refused`: the broker would not let Sentry Mate read `homeassistant/status`. Add the read to its ACL, or
  live without following Home Assistant's restarts.
- `incoming_too_big`: something larger than 1 KiB is on that topic, often a retained message. Clear it on the broker.

Other things to check:

- **The test passes but no device appears.** Discovery must be on in both places, with the same prefix. Sentry
  Mate's broker user needs write access to `sentry-mate/#` and `homeassistant/#`, and Home Assistant's read access
  to them ([The broker's ACL](#the-brokers-acl)): a broker drops a publish its ACL refuses without a word, so the
  test still passes. Then press **Send to Home Assistant again**.
- **Every entity is unavailable.** Sentry Mate is not connected (see its status), or Home Assistant is on another
  broker.
- **An entity is missing.** A value only gets an entity when it is published. Tyre pressures are unknown until the car
  has sent them once. The while-charging and while-navigating values come and go with those. The page's
  "An entity for every value" line names any value published without an entity.
- **Ids differ from this guide.** Entities made before this version kept their name-based ids (see
  [What you get](#what-you-get)).

## Never commands

The link reports and does nothing else. None of these exist, and none are planned:

- **Car commands.** No lock or unlock, climate, charge start or stop, charge limit or current, Sentry mode, honk or
  flash, trunk, windows, wake or software update. The Tesla API access Sentry Mate asks for can't send commands, and
  it never wakes a car ([security](security.md#security)).
- **Wall Connector control.** Sentry Mate only reads the Wall Connector.
- **Sentry Mate settings from Home Assistant.** No switch for the location opt-in and no "refresh now" button. These
  change only from Sentry Mate's own pages, by an admin, and are audited.
- **Buttons, switches, locks, numbers or selects** in Home Assistant. Every entity is a sensor, an on/off sensor, a
  device tracker or an event, and no config has a command topic. A test keeps it that way.
- **Keeping what it receives.** The one message it reads, Home Assistant's `online`, is compared and dropped.

Per-car availability and `expire_after` are left out on purpose too
([Unavailable and unknown](#unavailable-and-unknown)).

## Every entity

Every entity a car gets, with the id Sentry Mate asks Home Assistant for, here for car `c1` with the default topic
prefix `sentry-mate`. For another car, change `c1`. For another prefix, change `sentry_mate` to the prefix in
lowercase, with each run of other characters as one `_`. The state topic is `sentry-mate/cars/c1/` plus the part
after `sentry_mate_c1_`, such as `sentry-mate/cars/c1/soc`. Where two units are listed, the first is the default and
the second follows the server's unit choice ([Changing units](#changing-units)). Diagnostic entities sit under
Diagnostic on the device page.

Besides these, `latitude` and `longitude` are plain topics without an entity of their own (the device tracker covers
the position), and `location` is the tracker's JSON.

### State and driving

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `sensor.sentry_mate_c1_state` | State | choice: `driving`, `charging`, `online`, `asleep`, `unknown` |  | Driving, then charging, then what the car itself says. |
| `binary_sensor.sentry_mate_c1_driving` | Driving | on/off (moving) |  |  |
| `binary_sensor.sentry_mate_c1_in_park` | In park | on/off |  | The gear is P. |
| `sensor.sentry_mate_c1_gear` | Gear | choice: `P`, `R`, `N`, `D` |  |  |
| `sensor.sentry_mate_c1_speed` | Speed | number (speed) | km/h or mph |  |
| `sensor.sentry_mate_c1_speed_limit` | Speed limit | number (speed) | km/h or mph | The speed limit the car knows for the road it is on. |
| `sensor.sentry_mate_c1_power` | Power | number (power) | kW | Battery power: positive out of the pack, negative when charging or regenerating. |
| `binary_sensor.sentry_mate_c1_parking_brake` | Parking brake | on/off |  | The electric parking brake (the rear calipers), apart from the gear. |
| `sensor.sentry_mate_c1_odometer` | Odometer | number (distance) | km or mi | A total that only grows, so Home Assistant can keep its statistics. |
| `sensor.sentry_mate_c1_heading` | Heading | number | ° | GPS heading in degrees, while driving. A heading of 0° or 0.0078° (raw 0 or 1) counts only from a car that has sent another heading within ten minutes in the same log (some cars send nothing but raw 0 and 1 there): unknown otherwise, and a held one goes unknown at the car's next data without a heading, where any other heading (0.3° or 359.6° too) is held. A heading of 0 an older build left retained on the broker is cleared once on each connection while the heading is unknown. Not a position: published with location publishing off too. |
| `sensor.sentry_mate_c1_elevation` | Elevation | number (distance) | m or ft |  |
| `sensor.sentry_mate_c1_place` | Place | text |  | The saved place the car is at, else the "no place" text set in Sentry Mate. |
| `sensor.sentry_mate_c1_since` | State since | time |  | When the car went into its current state. |
| `sensor.sentry_mate_c1_updated` | Last data | time |  | When these values were recorded on the car: about a minute behind live. Diagnostic. |
| `binary_sensor.sentry_mate_c1_healthy` | Data healthy | on/off |  | Sentry Mate's Data health verdict for the car. Diagnostic. |

### Battery and range

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `sensor.sentry_mate_c1_soc` | Battery | number (battery) | % |  |
| `sensor.sentry_mate_c1_soc_usable` | Usable battery | number (battery) | % |  |
| `sensor.sentry_mate_c1_range` | Range | number (distance) | km or mi |  |
| `sensor.sentry_mate_c1_range_ideal` | Ideal range | number (distance) | km or mi | A legacy Model S/X's (0x338), else an API input's; unknown for a Model 3/Y with no API input (its 0x33A `UI_idealRange` is a counter, not a range); a value an older build left retained from that counter is cleared once on each connection while it is unknown. |
| `sensor.sentry_mate_c1_range_estimated` | Estimated range | number (distance) | km or mi | Sentry Mate's own estimate: the energy left at the recent consumption. |
| `sensor.sentry_mate_c1_energy_remaining` | Energy remaining | number (energy_storage) | kWh |  |
| `sensor.sentry_mate_c1_battery_capacity` | Battery capacity | number (energy_storage) | kWh | The pack's nominal full energy, as the Service mode's health test measures it. Diagnostic. |
| `sensor.sentry_mate_c1_battery_temp` | Battery temperature | number (temperature) | °C or °F |  |
| `sensor.sentry_mate_c1_battery_inlet_temp` | Battery inlet temperature | number (temperature) | °C or °F | The coolant at the battery inlet. CAN only. |
| `binary_sensor.sentry_mate_c1_battery_heating` | Battery heating | on/off |  | The car heating its battery. |
| `binary_sensor.sentry_mate_c1_preconditioning_battery` | Preconditioning battery | on/off |  |  |
| `sensor.sentry_mate_c1_lv_voltage` | 12 V battery | number (voltage) | V | The 12 V system. Diagnostic. |

### Charging

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `binary_sensor.sentry_mate_c1_charging` | Charging | on/off (battery_charging) |  |  |
| `binary_sensor.sentry_mate_c1_plugged_in` | Plugged in | on/off (plug) |  |  |
| `binary_sensor.sentry_mate_c1_charge_port_open` | Charge port | on/off (opening) |  |  |
| `sensor.sentry_mate_c1_charge_status` | Charge status | choice: `disconnected`, `no_power`, `about_to_charge`, `charging`, `complete`, `stopped` |  |  |
| `sensor.sentry_mate_c1_charge_kind` | Charger type | choice: `ac`, `dc` |  |  |
| `sensor.sentry_mate_c1_charge_power` | Charge power | number (power) | kW |  |
| `sensor.sentry_mate_c1_charge_limit` | Charge limit | number | % |  |
| `sensor.sentry_mate_c1_charger_current` | Charger current | number (current) | A | While charging; 0 once the charge ends and the cable is out (on purpose: not the last current kept). |
| `sensor.sentry_mate_c1_charger_voltage` | Charger voltage | number (voltage) | V | While charging; 0 once the charge ends and the cable is out (on purpose: not the last voltage kept). |
| `sensor.sentry_mate_c1_charger_phases` | Charger phases | number |  | Only while charging. No unit. |
| `sensor.sentry_mate_c1_charge_current_request` | Charge current requested | number (current) | A | The AC current set on the screen. Only while charging. |
| `sensor.sentry_mate_c1_charge_current_limit` | Charge current limit | number (current) | A | The AC current the car may draw. Only while charging. |
| `sensor.sentry_mate_c1_time_to_full` | Time to full | number (duration) | min | Only while charging. |
| `sensor.sentry_mate_c1_energy_to_charge` | Energy to finish charging | number (energy_storage) | kWh | The energy the pack still takes to reach the charge limit. Only while charging. |
| `sensor.sentry_mate_c1_charge_energy_added` | Energy charged (lifetime) | number (energy) | kWh | The pack's lifetime charge counter: it never resets, so Home Assistant's Energy dashboard can use it. |
| `sensor.sentry_mate_c1_scheduled_charge_start` | Scheduled charge start | time |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_scheduled_departure` | Scheduled departure | time |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |

### Temperatures and climate

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `sensor.sentry_mate_c1_outside_temp` | Outside temperature | number (temperature) | °C or °F |  |
| `sensor.sentry_mate_c1_inside_temp` | Inside temperature | number (temperature) | °C or °F |  |
| `sensor.sentry_mate_c1_powertrain_inlet_temp` | Powertrain inlet temperature | number (temperature) | °C or °F | The coolant at the powertrain inlet. CAN only. |
| `sensor.sentry_mate_c1_rear_motor_temp` | Rear motor temperature | number (temperature) | °C or °F | The rear drive unit's stator end windings. CAN only. |
| `sensor.sentry_mate_c1_front_motor_temp` | Front motor temperature | number (temperature) | °C or °F | The front drive unit's stator end windings. CAN only. |
| `binary_sensor.sentry_mate_c1_climate_on` | Climate | on/off |  |  |
| `binary_sensor.sentry_mate_c1_preconditioning_cabin` | Preconditioning cabin | on/off |  |  |

### Tyres

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `sensor.sentry_mate_c1_tire_pressure_fl` | Tire pressure front left | number (pressure) | bar or psi | Unknown until the car has sent its tyre pressures. |
| `sensor.sentry_mate_c1_tire_pressure_fr` | Tire pressure front right | number (pressure) | bar or psi | As front left. |
| `sensor.sentry_mate_c1_tire_pressure_rl` | Tire pressure rear left | number (pressure) | bar or psi | As front left. |
| `sensor.sentry_mate_c1_tire_pressure_rr` | Tire pressure rear right | number (pressure) | bar or psi | As front left. |
| `binary_sensor.sentry_mate_c1_tire_low` | Tire pressure low | on/off (problem) |  | The car's own low pressure warning. |
| `sensor.sentry_mate_c1_tire_pressure_front_recommended` | Recommended front tire pressure | number (pressure) | bar or psi | The car's recommended cold pressure, front axle (0x219 page 4); unknown while the car sends none (raw 0, which is never 0 bar). Diagnostic. |
| `sensor.sentry_mate_c1_tire_pressure_rear_recommended` | Recommended rear tire pressure | number (pressure) | bar or psi | The car's recommended cold pressure, rear axle (0x219 page 4); unknown while the car sends none (raw 0, which is never 0 bar). Diagnostic. |

### Doors, windows and lock

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `binary_sensor.sentry_mate_c1_doors_open` | Doors | on/off (door) |  | Any of the four doors open. |
| `binary_sensor.sentry_mate_c1_door_front_left` | Door front left | on/off (door) |  |  |
| `binary_sensor.sentry_mate_c1_door_front_right` | Door front right | on/off (door) |  |  |
| `binary_sensor.sentry_mate_c1_door_rear_left` | Door rear left | on/off (door) |  |  |
| `binary_sensor.sentry_mate_c1_door_rear_right` | Door rear right | on/off (door) |  |  |
| `binary_sensor.sentry_mate_c1_trunk_open` | Trunk | on/off (opening) |  |  |
| `binary_sensor.sentry_mate_c1_frunk_open` | Frunk | on/off (opening) |  |  |
| `binary_sensor.sentry_mate_c1_locked` | Lock | on/off (lock) |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. Home Assistant's lock class: on means unlocked. |
| `binary_sensor.sentry_mate_c1_windows_open` | Windows | on/off (window) |  | Any window open. From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `binary_sensor.sentry_mate_c1_window_driver_front` | Window driver front | on/off (window) |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `binary_sensor.sentry_mate_c1_window_passenger_front` | Window passenger front | on/off (window) |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `binary_sensor.sentry_mate_c1_window_driver_rear` | Window driver rear | on/off (window) |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `binary_sensor.sentry_mate_c1_window_passenger_rear` | Window passenger rear | on/off (window) |  | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_sunroof_state` | Sunroof | text |  | The sunroof's position word (closed, open, vent ...). From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_sunroof_open` | Sunroof open | number | % | How far the sunroof is open. From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |

### Sentry mode and the cabin

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `binary_sensor.sentry_mate_c1_sentry_mode` | Sentry mode | on/off |  |  |
| `sensor.sentry_mate_c1_display_mode` | Display mode | choice: `off`, `sentry`, `dog`, `camp`, `on` |  | What the screen shows. |
| `binary_sensor.sentry_mate_c1_user_present` | User present | on/off (occupancy) |  |  |
| `binary_sensor.sentry_mate_c1_service_mode` | Service mode | on/off |  | Diagnostic. |
| `binary_sensor.sentry_mate_c1_service_mode_plus` | Service Mode Plus | on/off |  | On while a technician's laptop with Tesla's Toolbox is or was connected to the car in service mode. Diagnostic. |

### Navigation

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `binary_sensor.sentry_mate_c1_navigating` | Navigating | on/off |  |  |
| `sensor.sentry_mate_c1_route_destination` | Route destination | text |  | Where the car is going. Only with location publishing on. From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_route_distance` | Route distance | number (distance) | km or mi | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_route_minutes` | Route time left | number (duration) | min | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_route_traffic_delay` | Route traffic delay | number (duration) | min | From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_energy_at_destination` | Energy at destination | number (energy_storage) | kWh | Energy left on arrival. Only while navigating. |

### Software

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `sensor.sentry_mate_c1_version` | Software version | text |  | The version the Now page shows: from an API input (the Tesla API, TeslaFi or local TeslaMate), else the newest software update Sentry Mate logged or imported. Unknown while the API input's reading is stale (the Now page still shows it). Not on CAN. Diagnostic. |
| `binary_sensor.sentry_mate_c1_update_available` | Software update | on/off (update) |  | An update is waiting (available, scheduled, downloading or installing). From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `sensor.sentry_mate_c1_update_version` | Update version | text |  | The waiting update's version. From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. Diagnostic. |
| `sensor.sentry_mate_c1_update_download` | Update downloaded | number | % | How much of the waiting update is downloaded. From an API input (the Tesla API, TeslaFi or local TeslaMate): not on CAN. |
| `binary_sensor.sentry_mate_c1_installing` | Software installing | on/off (update) |  | On while CAN or any API input says an update installs. The car may be silent meanwhile: the last word stands until a newer one, the car's own word on CAN going from on to off, a drive, the new version, or 2 h. |

### The build

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `sensor.sentry_mate_c1_paint` | Paint | text |  | As the car names it. Diagnostic. |
| `sensor.sentry_mate_c1_wheels` | Wheels | text |  | As the car names it. Diagnostic. |
| `sensor.sentry_mate_c1_spoiler` | Spoiler | text |  | As the car names it. Diagnostic. |
| `sensor.sentry_mate_c1_roof` | Roof | text |  | As the car names it. Diagnostic. |
| `sensor.sentry_mate_c1_trim` | Trim | text |  | The trim, as Car settings shows it. Diagnostic. |

### Map and events

| Entity id (car `c1`) | Name | Kind | Unit | Notes |
|---|---|---|---|---|
| `device_tracker.sentry_mate_c1_location` | Location | device tracker |  | Only with location publishing on: latitude, longitude and accuracy as attributes, for the map and zones. |
| `event.sentry_mate_c1_event` | Events | event |  | Drive and charge events, see [Events and automations](#events-and-automations). |
