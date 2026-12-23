// Settings: Integrations (/settings/integrations): send the cars' live values to other systems, if the
// owner wants to. The MQTT broker (with a test and live status), the topic layout and its rules, every
// value Sentry Mate publishes (previewed for a chosen car, each with its unit, source and status),
// Home Assistant discovery (with a setup checklist and snippets to copy) and the entities it gets, the events
// automations listen to, the read API, the
// Stream Deck link (pages/stream-deck.js),
// every network connection the server makes, and notes on tools that use the published values.
//
// Reading and changing the broker settings, and its test, are for an admin who sees every car (the link publishes
// every car), and so is "Cars published", which chooses the cars that publish (every car, new ones included, or the
// cars ticked; a car taken out is cleared from the broker and Home Assistant); the network list and the broker log
// are for admins; anyone may read the
// status, the preview and the events of the cars they see. Changes: the switches and single fields save
// at once (PUT settings/mqtt with the whole setting and its version); the connection has a Save button,
// because host, port, TLS, pin and password are checked together. A change that publishes more, or to another broker,
// needs the admin's password again: the server says so (403 password_needed), and the page then asks for it.
//
// Admins get two tabs: Overview (every connection the server keeps, pages/conn-overview.js; the default) and
// All settings (?tab=details). A row of the Overview opens that connection's own page in place of the tabs
// (pages/conn-detail.js, ?conn=<id> in the address, and ?key= for a CAN key from Data health): its status and what to
// do about it, then its settings (led by its row of actions: Pause and Remove, a danger button, beside them; Test and
// Save in its form), its cars, folded away what is set for every connection of its kind, and its closed Activity (Clear counters, the counts and what came in,
// live, read only once it is opened). Each
// integration's settings are changed there and only there: a Tesla or TeslaFi account, the local TeslaMate (one page
// for both of its connections), a Wall Connector, the built-in MQTT broker (?conn=mqtt_broker, pages/mqtt-broker.js), and
// MQTT publishing (?conn=mqtt: the broker, the cars published and
// Home Assistant, with what is published folded away). Its back link and Back return to the Overview.
//
// For an admin who sees every car, All settings is a short list: each integration with its state, a link to each
// connection's page and a way to add one (?add=tesla, ?add=teslafi, ?add=wall_connector, ?add=mqtt_broker: the add form on a page of its
// own), then what is no connection (the API, Stream Deck, the network list, tools that work with it). Neither this list
// nor the Overview has Remove on a row: a connection is removed on its own page, in its row of actions (only an admin
// who sees every car: the server answers 403 to anyone else). Old links to a
// section (#tesla, #teslafi-<id>, #teslamate, #wall-connector, #mqtt, #si-values, ... from the server's `link` and
// notices' `fix_link`, and other pages) land on the connection's page (resolveLink), on the list when several
// accounts could be meant (unless it was followed from one connection's row or problem: then its page), or on ?add=
// when there is none. The list they land by is the Overview's live data, read again when a connection is added or
// removed, and before an old link lands when it is more than a few seconds old; when integrations/overview cannot be
// read it is built from each kind's own reads (connsFromKinds: no states, but every page is reached). An admin of some
// cars, and a non-admin, keep the whole section stack under All settings (read only, and their own cars' matches), with its row of links to each section: the Overview gives them no connection
// page of those inputs. (The cars' live stream switches are in each car's CAN Bridge settings, Settings: Cars,
// #live-stream; the Live feed tab that held them, ?tab=live, and a link to #live-links are sent there.)

import { h, replace, keepFocus, builtWith, settled } from '../shared/dom.js';
import { buildUrl, lastCar, preferredCar, rememberCar, isSold } from '../shared/state.js';
import { downloadCsv, csvFilename } from '../shared/csv.js';
import { icon } from '../core/icons.js';
import { soldParts, soldOptions } from '../core/carswitch.js';
import { pageHead, panel, panelLink, kv, tag, pill, note, csvButton, metric, figures } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { scrollBox } from '../shared/scrollbox.js';
import { field, form, showApiError } from '../core/form.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { saveQueue } from '../core/saves.js';
import { confirmDialog } from '../core/dialog.js';
import { askPassword } from './settings-server-move.js';
import { dateTime, ago, num } from '../core/fmt.js';
import { teslaSection } from './tesla-account.js';
import { teslafiSection } from './teslafi-account.js';
import { teslamateSection } from './teslamate-local.js';
import { streamDeckSection } from './stream-deck.js';
import { wallConnectorSection } from './wall-connector.js';
import { brokerSection } from './mqtt-broker.js';
import { MB_BASE } from '../shared/mqttbroker.js';
import { connectionsOverview, STATUS as CONN_STATUS, reasonText } from './conn-overview.js';
import { connectionView } from './conn-detail.js';
import { WC_BASE } from '../shared/wallconnector.js';
import { firstReads, integrationsReads, preferredRead } from '../core/first-reads.js';
import { setText } from '../shared/live.js';

export const id = 'settings-integrations';
export const css = true;
// mount asks for the first reads, then the preview, then the connections again and the Stream Deck link: the router
// sends prefetch()'s reads as it mounts, and the last step takes them warm
export const readsAhead = true;

const enc = encodeURIComponent;
const DAY = 86_400_000;

/* ---------------------------------------------------------------------- what is published, and why */

// status of a value: what a consumer can count on
const STATUS = {
  published: ['Published', 'live', 'Sent now, retained, in the server units.'],
  logged: ['Logged, not yet sent', 'plain', 'Sentry Mate has the value (from the car or worked out); it is not its own topic yet.'],
  signal: ['Needs a new CAN signal', 'warm', 'The car sends it; Sentry Mate does not decode it yet. Nothing is guessed meanwhile.'],
  api: ['From Tesla API / TeslaFi', 'live', 'No CAN message carries it; the Tesla API or TeslaFi’s polls give it, tagged with where it came from, and it goes stale (sent empty) when the input stops.'],
  none: ['Not on the CAN bus', 'plain', 'No message on the car’s buses carries it, and no other input gives it, so it is never published.'],
  never: ['Never published', 'plain', 'Left out on purpose.'],
  device: ['On the device', 'live', 'Sent once as part of the Home Assistant device, not as a topic.'],
};
const STATUS_ORDER = ['published', 'api', 'device', 'logged', 'signal', 'none', 'never'];
// the live inputs other than SMO, as a status word names them
const INPUT_WORD = { smo_live: 'Live stream', tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'TeslaMate' };
// the inputs an `api` row can come from (all of them so far)
const API_INPUTS = ['tesla_api', 'teslafi_api'];
// what the owner's own TeslaMate gives too (one flag for the windows, no window of its own, no sunroof)
const TM_KEYS = new Set(['version', 'update_available', 'update_version', 'locked', 'windows_open', 'scheduled_charge_start', 'route_destination', 'route_distance', 'route_minutes', 'route_traffic_delay']);
const apiInputs = (keys) => ([].concat(keys ?? []).some((k) => TM_KEYS.has(k)) ? [...API_INPUTS, 'teslamate_local'] : API_INPUTS);
const statusWord = (s, inputs = API_INPUTS) => (s === 'api' ? `From ${inputs.map((i) => INPUT_WORD[i] || i).join(' / ')}` : STATUS[s][0]);

// unit kinds in the server's units (payloads are text in the server's units, not each person's)
// an account's name: "Tesla account Home", or just the label when it already names the service (never "Tesla account Tesla account")
const acctName = (what, word, a) => {
  const l = String(a.label ?? '').trim();
  if (!l) return `${what} ${a.id}`;
  const low = l.toLowerCase();
  const names = word === 'tesla' ? low.includes('tesla') && !low.includes('teslafi') : low.includes(word);
  return names ? l : `${what} ${l}`;
};

function unitText(kind, u) {
  const mi = u?.distance === 'mi';
  switch (kind) {
    case 'distance': return mi ? 'mi' : 'km';
    case 'speed': return mi ? 'mph' : 'km/h';
    case 'temperature': return u?.temperature === 'f' ? '°F' : '°C';
    case 'pressure': return u?.pressure === 'psi' ? 'psi' : 'bar';
    case 'elevation': return mi ? 'ft' : 'm';
    default: return kind || '';
  }
}

// [item id, topic key(s), what, unit kind, status, source, note]
const VALUES = [
  ['mqtt.display-name', null, 'Car name', null, 'device', 'Typed in Settings: Cars', 'The Home Assistant device name. Topics use the car id, so a rename never moves them.'],
  ['mqtt.state', 'state', 'State', null, 'published', 'The timeline', 'driving, charging, online, asleep or unknown. Unknown (no log, recording paused) is never called asleep.'],
  ['mqtt.since', 'since', 'State since', 'ISO time, UTC', 'published', 'The start of the timeline span', 'Exact to the CAN frame, not to a poll.'],
  ['mqtt.healthy', 'healthy', 'Logger healthy', 'true / false', 'published', 'The Data health rule', 'False when nothing new came from any input for a day (parked or not), the newest checked log failed its check, logs wait to be checked, are missing or can’t be read, a rebuild is due, or an input’s GPS disagreed in the last 30 days. See Data health.'],
  ['mqtt.version', 'version', 'Software version', null, 'api', 'The version the car reports to the Tesla API / TeslaFi', 'No version text on CAN. A software_changed event also comes when module build ids change.'],
  ['mqtt.update-available', 'update_available', 'Update waiting', 'true / false', 'api', 'The update status the Tesla API / TeslaFi reads', 'Only Tesla’s servers know; not on CAN.'],
  ['mqtt.update-version', 'update_version', 'Waiting update version', null, 'api', 'The waiting update, as the Tesla API / TeslaFi reads it', 'Not sent while none waits; the software_changed event tells you afterwards.'],
  ['mqtt.download-perc', 'update_download', 'Update download %', '%', 'api', 'Download progress from the Tesla API / TeslaFi', 'No progress on CAN.'],
  ['mqtt.install-perc', 'installing', 'Update install %', 'true / false', 'published', 'Update status (0x343), the Tesla API, TeslaFi or local TeslaMate: any that says so', 'No percentage on CAN: an installing true/false flag instead.'],
  ['mqtt.vin', null, 'VIN', null, 'never', 'Only the first 11 characters are ever kept', 'The VIN is never published, so a broker or Home Assistant never holds it.'],
  ['mqtt.model', null, 'Model', null, 'device', 'The VIN prefix', 'Model and year are the Home Assistant device model.'],
  ['mqtt.trim-badging', 'trim', 'Trim', null, 'published', 'The VIN prefix (drive units, battery)', 'Shown in Settings: Cars; the car configuration message can confirm it.'],
  ['mqtt.exterior-color', 'paint', 'Paint', null, 'published', 'Car configuration (0x7FF GTW_exteriorColor)', 'Newer paints come as a bare code; you can type the name.'],
  ['mqtt.wheel-type', 'wheels', 'Wheels', null, 'published', 'Car configuration (0x7FF GTW_wheelType)', ''],
  ['mqtt.spoiler-type', 'spoiler', 'Spoiler', null, 'published', 'Car configuration (0x7FF GTW_spoilerType)', 'None or passive.'],
  ['mqtt.geofence', 'place', 'Place', null, 'published', 'Your saved places', 'The place the car is in; the no-place text (below) when it is in none.'],
  ['mqtt.latitude-longitude-deprecated', ['latitude', 'longitude'], 'Latitude, longitude', '°', 'published', 'The car’s GPS', 'Only with location publishing on; empty topics while it is off.'],
  ['mqtt.location', 'location', 'Position (JSON)', 'JSON', 'published', 'The car’s GPS, with its accuracy', 'Only with location publishing on. Holds latitude, longitude and gps_accuracy in m.'],
  ['mqtt.shift-state', 'gear', 'Gear', null, 'published', 'Drive inverter (0x118 DI_gear)', 'P, R, N or D. Held while parked (the bus is quiet).'],
  ['mqtt.power', 'power', 'Battery power', 'kW', 'published', 'Pack volts x amps (0x132)', 'Positive out of the pack, negative while charging or braking. Always kW.'],
  ['mqtt.speed', 'speed', 'Speed', 'speed', 'published', 'Wheel speed (0x257)', ''],
  ['mqtt.heading', 'heading', 'Heading', '°', 'published', 'GPS heading (0x3D9 UI_gpsVehicleHeading, chassis bus)', 'Only while driving: the chassis bus is quiet when parked. A heading of exactly 0° (or 0.008°, what a car with no GPS heading sends) counts only from a car that sends other headings too.'],
  ['mqtt.elevation', 'elevation', 'Elevation', 'elevation', 'published', 'The car’s GPS height (0x3D8)', 'Logged with every drive; from the car, no map lookup.'],
  ['mqtt.locked', 'locked', 'Locked', 'true / false', 'api', 'The lock state the Tesla API / TeslaFi reads', 'Never from a lock request: CAN only carries the request, which is not the lock state.'],
  ['mqtt.sentry-mode', 'sentry_mode', 'Sentry mode', 'true / false', 'published', 'Vehicle modes (0x284 UIsentryMode284)', ''],
  ['mqtt.windows-open', 'windows_open', 'Any window open', 'true / false', 'api', 'The four windows as the Tesla API / TeslaFi reads them', 'CAN only has switch presses, which cannot tell open from closed. False only when all four read closed.'],
  ['mqtt.window-each', ['window_driver_front', 'window_passenger_front', 'window_driver_rear', 'window_passenger_rear'], 'Each window', 'true / false', 'api', 'The Tesla API / TeslaFi (fd, fp, rd, rp)', 'Named by seat: driver front, passenger front, driver rear, passenger rear.'],
  ['mqtt.doors-open', 'doors_open', 'Any door open', 'true / false', 'published', 'Door latches (0x102, 0x103)', ''],
  ['mqtt.door-each', ['door_front_left', 'door_front_right', 'door_rear_left', 'door_rear_right'], 'Each door', 'true / false', 'published', 'Door latches (0x102 left, 0x103 right)', 'Named by side; right-hand drive comes from the car configuration.'],
  ['mqtt.sun-roof-state', 'sunroof_state', 'Sunroof position', null, 'api', 'The Tesla API / TeslaFi', 'closed, open, vent … as the input says it. Only a car with a sunroof sends it; the roof type is below.'],
  ['mqtt.sun-roof-installed', 'roof', 'Roof type', null, 'published', 'Car configuration (0x7FF GTW_roofType)', 'Metal, fixed glass or panoramic.'],
  ['mqtt.sun-roof-percent-open', 'sunroof_open', 'Sunroof % open', '%', 'api', 'The Tesla API / TeslaFi', 'No roof position on CAN.'],
  ['mqtt.trunk-open', 'trunk_open', 'Trunk open', 'true / false', 'published', 'Trunk latch (0x103), liftgate (0x142)', 'A power liftgate also gives its angle.'],
  ['mqtt.frunk-open', 'frunk_open', 'Frunk open', 'true / false', 'published', 'Frunk latch (0x2E1 VCFRONT_frunkLatchStatus)', ''],
  ['mqtt.is-user-present', 'user_present', 'Someone in the car', 'true / false', 'published', 'Occupancy (0x3B3 UI_userPresent)', 'The user_present event is sent too, when someone is seen.'],
  ['mqtt.is-climate-on', 'climate_on', 'Climate on', 'true / false', 'published', 'HVAC status (0x243 VCRIGHT_hvacPowerState)', ''],
  ['mqtt.inside-temp', 'inside_temp', 'Inside temperature', 'temperature', 'published', 'Cabin estimate (0x243)', ''],
  ['mqtt.outside-temp', 'outside_temp', 'Outside temperature', 'temperature', 'published', 'Ambient sensor (0x2E1, 0x343)', ''],
  ['mqtt.is-preconditioning', ['preconditioning_cabin', 'preconditioning_battery'], 'Preconditioning', 'true / false', 'published', 'HVAC status (0x243), battery heating request (0x082, 0x3B3)', 'Cabin and battery apart, not one flag.'],
  ['mqtt.odometer', 'odometer', 'Odometer', 'distance', 'published', 'The car’s odometer (0x3F3, 0x3B6)', 'Only ever grows.'],
  ['mqtt.est-battery-range-km', 'range_estimated', 'Estimated range', 'distance', 'published', 'Energy left / your recent consumption', 'Sentry Mate’s own estimate, labelled as such.'],
  ['mqtt.rated-battery-range-km', 'range', 'Rated range', 'distance', 'published', 'The car’s range (0x33A UI_Range)', '1 mile steps on the wire.'],
  ['mqtt.ideal-battery-range-km', 'range_ideal', 'Ideal range', 'distance', 'published', 'The car’s ideal range (a Model S/X’s 0x338; an API input’s)', 'A Model 3/Y’s CAN has none: its 0x33A UI_idealRange is a counter, not a range.'],
  ['mqtt.battery-level', 'soc', 'Battery level', '%', 'published', 'State of charge as the screen shows it (0x33A UI_uSOE, else 0x292 SOCUI292; an API’s battery_level once CAN has sent none for 10 minutes)', 'Never worked out from the pack’s energy or the range.'],
  ['mqtt.usable-battery-level', 'soc_usable', 'Usable battery level', '%', 'published', 'Usable state of energy (0x33A UI_uSOE), else worked out from the pack’s energies (0x352)', 'Lower than the plain level when the pack is cold.'],
  ['mqtt.plugged-in', 'plugged_in', 'Plugged in', 'true / false', 'published', 'Charge cable state (0x25D CP_chargeCableState), else an API input', 'A cable is in, charging or not. Charger still says ac or dc.'],
  ['mqtt.charging-state', 'charge_status', 'Charging status', null, 'published', 'Charge status word (0x212 BMS_uiChargeStatus), else an API input', 'One of disconnected, no_power, about_to_charge, charging, complete or stopped.'],
  ['mqtt.charge-energy-added', 'charge_energy_added', 'Energy added', 'kWh', 'published', 'The pack’s lifetime charge counter (0x3D2)', 'The lifetime counter: it only grows. charge_ended carries what each charge added.'],
  ['mqtt.charge-limit-soc', 'charge_limit', 'Charge limit', '%', 'published', 'Charge request (0x333 UI_chargeTerminationPct)', ''],
  ['mqtt.charge-port-door-open', 'charge_port_open', 'Charge port open', 'true / false', 'published', 'Charge port (0x25D CP_chargeDoorOpen)', ''],
  ['mqtt.charger-actual-current', 'charger_current', 'Charger current', 'A', 'published', 'AC line current (0x264), DC charger current (0x29D)', 'Sent while charging; also logged on every charge curve.'],
  ['mqtt.charger-phases', 'charger_phases', 'Phases in use', '1 to 3', 'published', 'Charger phase enables (0x204)', ''],
  ['mqtt.charger-power', 'charge_power', 'Charge power', 'kW', 'published', 'Pack side, volts x amps', 'Always kW.'],
  ['mqtt.charger-voltage', 'charger_voltage', 'Charger voltage', 'V', 'published', 'AC line voltage (0x264), DC charger voltage', 'Sent while charging; also logged on every charge curve.'],
  ['mqtt.charge-current-request', 'charge_current_request', 'Current asked for', 'A', 'published', 'The current set on the screen (0x333)', ''],
  ['mqtt.charge-current-request-max', 'charge_current_limit', 'Current limit', 'A', 'published', 'Charger pilot, cable and car limits (0x21D, 0x13D)', 'Says which of the three limits applies.'],
  ['mqtt.scheduled-charging-start-time', 'scheduled_charge_start', 'Scheduled charge start', 'ISO time, UTC', 'api', 'The charge schedule the Tesla API / TeslaFi reads', 'CAN only has the schedule on/off flags. Not sent while no start is set.'],
  [null, 'scheduled_departure', 'Scheduled departure', 'ISO time, UTC', 'api', 'The departure the Tesla API / TeslaFi reads', 'The time set for off-peak charging and preconditioning to be done by.'],
  ['mqtt.time-to-full-charge', 'time_to_full', 'Time to full', 'min', 'published', 'Time remaining (0x132)', ''],
  ['mqtt.tpms-pressure', ['tire_pressure_fl', 'tire_pressure_fr', 'tire_pressure_rl', 'tire_pressure_rr'], 'Tyre pressures', 'pressure', 'published', 'Tyre sensors (0x219)', 'Front left, front right, rear left, rear right.'],
  ['mqtt.tpms-soft-warning', 'tire_low', 'Tyre pressure low', 'true / false', 'published', 'Pressure against the recommended pressure (0x219 page 4)', ''],
  ['mqtt.active-route', ['route_destination', 'route_distance', 'route_minutes', 'route_traffic_delay'], 'Route (destination, distance, minutes, traffic)', 'distance, min', 'api', 'The active route the Tesla API / TeslaFi reads', 'While navigating: destination, distance left (server units), minutes left and minutes lost to traffic. The destination only with the position published (it says where the car is going). Navigating and the energy at the destination come from CAN.'],
  ['mqtt.active-route-payload-routing', 'energy_at_destination', 'Energy at destination', 'kWh', 'published', 'Trip planning (0x082 UI_energyAtDestination)', 'While navigating; destination and minutes are not on CAN.'],
  ['mqtt.active-route-payload-idle', 'navigating', 'Navigating', 'true / false', 'published', 'Trip planning (0x082), map data (0x238)', 'A plain false with no destination, not an error text.'],
  ['mqtt.center-display-state', 'display_mode', 'Display mode', null, 'published', 'Display on (0x00C), modes (0x284), keep climate (0x2F3)', 'Named modes: off, on, sentry, dog, camp. Not bare numbers.'],
  ['mqtt.service-mode', 'service_mode', 'Service mode', 'true / false', 'published', 'Vehicle modes (0x284 UIserviceMode284), else the Tesla API', ''],
  // what Sentry Mate publishes that the list above has no row for
  [null, 'service_mode_plus', 'Service Mode Plus', 'true / false', 'published', 'Vehicle modes (0x284 bit 36), else the Tesla API', 'A technician’s laptop with Tesla’s Toolbox is or was connected. True only in service mode.'],
  [null, 'driving', 'Driving', 'true / false', 'published', 'The timeline', 'Sentry Mate extra.'],
  [null, 'charging', 'Charging', 'true / false', 'published', 'Charge status (0x212)', 'Sentry Mate extra.'],
  [null, 'charge_kind', 'Charger type', 'ac / dc', 'published', 'Charger type (0x13D)', 'Sentry Mate extra.'],
  [null, 'energy_remaining', 'Energy remaining', 'kWh', 'published', 'The pack (0x352)', 'Sentry Mate extra.'],
  [null, 'battery_temp', 'Battery temperature', 'temperature', 'published', 'Cell temperatures', 'Sentry Mate extra.'],
  [null, 'lv_voltage', '12 V battery', 'V', 'published', 'Low-voltage battery', 'Sentry Mate extra.'],
  [null, 'parking_brake', 'Parking brake', 'true / false', 'published', 'Rear calipers (0x228, 0x288)', 'The electric parking brake itself, apart from the gear (in_park).'],
  [null, 'battery_heating', 'Battery heating', 'true / false', 'published', 'Thermal system (VCFRONT_isActiveHeatingBattery)', 'The car heating its pack: before a charge, a drive or in the cold.'],
  [null, 'energy_to_charge', 'Energy to finish charging', 'kWh', 'published', 'The pack (0x352 BMS_energyToChargeComplete)', 'What the pack still takes to reach the charge limit. Only while charging.'],
  [null, 'battery_capacity', 'Battery capacity', 'kWh', 'published', 'The pack (0x352 page 0)', 'The nominal full pack energy, as the Service mode health test measures it.'],
  [null, ['tire_pressure_front_recommended', 'tire_pressure_rear_recommended'], 'Recommended tyre pressures', 'pressure', 'published', 'Tyre sensors (0x219 page 4)', 'Front and rear axle, cold, as the car recommends them. Unknown while the car sends none (raw 0).'],
  [null, 'speed_limit', 'Speed limit', 'speed', 'published', 'Driver assistance (DAS_fusedSpeedLimit), else the map (UI_mppSpeedLimit)', 'The limit the car knows for the road it is on.'],
  [null, 'updated', 'Last data', 'ISO time, UTC', 'published', 'The newest decoded frame', 'Every value set carries its time: read it before trusting a value.'],
].map(([cid, keys, what, unitKind, status, source, why]) => ({ cid, keys: keys == null ? [] : Array.isArray(keys) ? keys : [keys], what, unitKind, status, source, why, inputs: status === 'api' ? apiInputs(keys) : null }));

// Home Assistant: what it gets, per group, with the same statuses
const ENTITY_GROUPS = [
  ['ha.entity.location-tracker', 'Device tracker', 'The car on the Home Assistant map, home or away by zone', 'location', 'published', 'Only with location publishing on. About 75 s behind live (one-minute logs and the upload).'],
  ['ha.entity.active-route-tracker', 'Destination tracker', 'Where the car is navigating to', null, 'none', 'The destination’s position is on no input Sentry Mate reads: the route gives its name (Route destination), not where it is.'],
  ['ha.entity.status-sensors', 'Status sensors', 'State, State since, Charging, Display mode, Last data', 'state, since, charging, display_mode, updated', 'published', 'Software version and waiting updates come from the Tesla API, TeslaFi or local TeslaMate (Software sensors).'],
  [null, 'Software sensors', 'Software version, Software update, Update version, Update downloaded', 'version, update_available, update_version, update_download', 'api', 'Not on CAN. The version is the one the Now page shows: an API input’s, else the newest update Sentry Mate logged or imported. Unknown in Home Assistant while the input’s reading is stale.'],
  ['ha.entity.config-sensors', 'Build sensors', 'Paint, wheels, spoiler, roof, trim', 'paint, wheels, spoiler, roof, trim', 'published', 'Model and year are on the device already.'],
  ['ha.entity.motion-sensors', 'Motion sensors', 'Place, Gear, Power, Speed, Speed limit, Heading, Elevation', 'place, gear, power, speed, speed_limit, heading, elevation', 'published', 'Heading only while driving: the chassis bus is quiet when parked.'],
  ['ha.entity.parking-brake', 'In park, Parking brake', 'On while the gear is P; on while the parking brake is set', 'in_park, parking_brake', 'published', 'In park is from the gear; Parking brake is the electric parking brake itself (0x228, 0x288).'],
  ['ha.entity.temperature-sensors', 'Temperature sensors', 'Inside, outside and battery temperature', 'inside_temp, outside_temp, battery_temp', 'published', 'Battery temperature is extra.'],
  ['ha.entity.range-sensors', 'Range sensors', 'Odometer, rated, ideal and estimated range', 'odometer, range, range_ideal, range_estimated', 'published', 'Estimated range is Sentry Mate’s own, labelled as such.'],
  ['ha.entity.charging-sensors', 'Charging sensors', 'Battery, Usable level, Charge status, Limit, Charge power, Charger type, Current, Voltage, Phases, Current asked for, Current limit, Time to full, Energy remaining, Energy to finish charging, Battery capacity', 'soc, soc_usable, charge_status, charge_limit, charge_power, charge_kind, charger_*, charge_current_*, time_to_full, energy_remaining, energy_to_charge, battery_capacity', 'published', 'Current, voltage, phases, time to full and the energy to finish are sent while charging. Battery capacity is a diagnostic.'],
  ['ha.entity.charge-energy-added.counter', 'Energy added counter', 'A running total for Home Assistant’s Energy view', 'charge_energy_added', 'published', 'Sent as the pack’s lifetime counter (total_increasing), which never resets, rather than a per-charge value that does.'],
  ['ha.entity.tpms-sensors', 'Tyre sensors', 'Four tyre pressures, Pressure low, Recommended front and rear', 'tire_pressure_fl … rr, tire_low, tire_pressure_*_recommended', 'published', 'The four pressures by wheel. The recommended ones are per axle, diagnostics.'],
  ['ha.entity.active-route-destination', 'Route destination', 'Destination name', 'route_destination', 'api', 'Not on CAN. Only with the position published: it says where the car is going.'],
  ['ha.entity.active-route-energy', 'Route energy', 'Navigating, Battery expected on arrival', 'navigating, energy_at_destination', 'published', 'Shown as a real 0; unavailable while not navigating.'],
  ['ha.entity.active-route-distance', 'Route distance', 'Distance left', 'route_distance', 'api', 'Not on CAN.'],
  ['ha.entity.active-route-minutes', 'Route minutes', 'Minutes left', 'route_minutes', 'api', 'Not on CAN.'],
  ['ha.entity.active-route-traffic', 'Route traffic', 'Minutes lost to traffic', 'route_traffic_delay', 'api', 'Not on CAN.'],
  ['ha.entity.binary-status', 'Health on/off', 'Logger healthy, Update installing, Service mode, Service Mode Plus', 'healthy, installing, service_mode, service_mode_plus', 'published', 'Update installing is on when CAN or any other input says so; a waiting update is in Software sensors.'],
  ['ha.entity.binary-security', 'Security on/off', 'Doors (any and each), trunk, frunk, Sentry mode, someone in the car', 'doors_open, door_*, trunk_open, frunk_open, sentry_mode, user_present', 'published', 'Lock and windows are their own group, from the Tesla API or TeslaFi.'],
  [null, 'Lock and windows', 'Lock (Home Assistant’s lock class), Windows (any and each), Sunroof, Sunroof open', 'locked, windows_open, window_*, sunroof_state, sunroof_open', 'api', 'Never guessed from a lock request; unknown while the reading is stale.'],
  [null, 'Charge schedule', 'Scheduled charge start, Scheduled departure', 'scheduled_charge_start, scheduled_departure', 'api', 'Timestamps; not on CAN.'],
  ['ha.entity.binary-climate-charge', 'Climate and charging on/off', 'Climate, preconditioning, battery heating, cable, charge port', 'climate_on, preconditioning_*, battery_heating, plugged_in, charge_port_open', 'published', ''],
  ['ha.proximity', 'Distance to home', 'Home Assistant’s own proximity helper, fed by the device tracker', 'location', 'published', 'Needs location publishing on. Arrival is known about 75 s late.'],
].map(([cid, what, gives, topics, status, why]) => ({ cid, what, gives, topics, status, why, inputs: status === 'api' ? apiInputs(topics) : null }));

// the events: one topic, never retained, so a restart never repeats one
const EVENTS = [
  ['drive_started', 'A drive starts', 'drive id, start time and place, battery, range and odometer at the start'],
  ['drive_ended', 'A drive ends', 'the whole drive: distance, duration, energy, efficiency, top speed, power, end place, battery and range at the end, temperatures, climb'],
  ['charge_started', 'A charge starts', 'charge id, kind (ac or dc), place, battery at the start'],
  ['charge_ended', 'A charge ends', 'energy added, battery at the end, battery temperature, cost when the place has a price'],
  ['software_changed', 'New software in the car', 'the update id and, when known, the version you typed or a matching build'],
  ['user_present', 'Someone is seen in the car', 'the time and place'],
  ['update_offered', 'An update waits', 'when it was first seen, its version and the version the car runs'],
  ['update_gone', 'An update that waited is gone', 'its version, when it was last seen waiting and first seen gone, and whether the car was in service mode then'],
];
const EVENT_TYPES = EVENTS.map((e) => e[0]);

// every error code of the broker test and the publisher (crates/mqtt/src/probe.rs): in words, and the first thing to try
const PROBE_HELP = {
  no_host: ['no broker host set', 'Type the broker’s host name or address in Host, and save the connection.'],
  invalid_settings: ['the saved settings do not go together', 'Check the port, the TLS switch and the pin: a pin or a password needs TLS on.'],
  settings_unreadable: ['the saved settings could not be read', 'The server tries again by itself. If it stays, check the data disk.'],
  connection_refused: ['the broker refused the connection', 'Check the host and the port, and that the broker listens there (8883 with TLS, 1883 without).'],
  auth_failed: ['user name or password refused', 'Check the user name and password of Sentry Mate’s broker user (on Mosquitto, the one in its password file). The broker’s ACL never refuses the connection.'],
  tls_failed: ['TLS failed', 'The broker needs TLS 1.3 and a certificate valid for the host; for its own (self-signed) certificate, paste its SHA-256 as the pin.'],
  pin_mismatch: ['the certificate did not match the pin', 'The broker’s certificate changed: paste the new SHA-256 as the pin.'],
  timeout: ['the broker did not answer in time', 'Check that this server reaches the broker (firewall, VPN, the right address), then test again.'],
};

/* ---------------------------------------------------------------------- small pieces */

const statusTag = (s, inputs) => tag(statusWord(s, inputs), STATUS[s][1]);
const code = (t) => h('code', { class: 'si-code' }, t);
// a long topic or id: may break after each / or _, never inside a word
const codeLong = (t) => h('code', { class: 'si-code si-code--long' }, String(t).split(/(?<=[/_])/).flatMap((part, i) => (i ? [h('wbr'), part] : [part])));
const setting = (titleText, text, control, cv = null) => h('div', { class: 'setting', cover: cv },
  h('div', null, h('h3', null, titleText), text ? h('p', null, text) : null), h('div', { class: 'setting-control' }, control));
const errText = (e) => (e?.fields ? Object.values(e.fields).join(' ') : errorWords(e).text);

function copyButton(textFn, label = 'Copy') {
  return h('button', {
    class: 'btn btn--sm', type: 'button',
    onclick: async () => {
      try { await navigator.clipboard.writeText(textFn()); flash('Copied.'); } catch { flash('This browser did not allow copying; select the text instead.', { kind: 'info' }); }
    },
  }, icon('copy', 'ico--sm'), label);
}

function sw(idText, checked, labelText, onChange, disabled = false) {
  // (once onChange is done the switch shows what is saved, not something the reader still has to save)
  const input = h('input', { type: 'checkbox', id: idText, role: 'switch', checked: !!checked, disabled, onchange: async () => { await onChange(input.checked, input); settled(input); } });
  return { el: h('div', { class: 'switch-row si-switch' }, h('span', { class: 'switch' }, input, h('i', { 'aria-hidden': 'true' })), h('label', { for: idText }, labelText)), input };
}

/* ====================================================================== the page */

// (the first reads are in core/first-reads.js)
export const prefetch = (ctx) => firstReads('settings-integrations', ctx);

export async function mount(ctx) {
  const admin = ctx.admin;
  let cfg = null, status = null, net = null, cars = null, conns = null;
  try {
    const r = integrationsReads(ctx);
    // (a 403 on the settings: this admin's cars were changed since the app loaded; the read-only view, not an error)
    [cfg, status, net, cars, conns] = await Promise.all([
      r[0].catch((e) => (e.status === 403 ? null : Promise.reject(e))), r[1].catch(() => null), r[2].catch(() => null), r[3], r[4].catch(() => null),
    ]);
  } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;
  // an admin who sees every car: each integration's settings on its connection's page, All settings a short list
  const pages = !!admin && ctx.me?.cars === 'all';
  // the overview could not be read: the connections from each kind's own reads, so every page is still reached
  if (pages && !conns) {
    conns = await connsFromKinds(ctx);
    if (!ctx.alive()) return;
  }
  // when `conns` was last read (Date.now()); 0: stale (a connection was added or removed since)
  let connsAt = Date.now();

  const carList = cars?.items || [];
  // the preview car: the address's, else the preferred car (Main car, else the last opened, else the first
  // in the person's own order)
  const findCar = async (id) => {
    if (!id) return null;
    const known = carList.find((c) => c.id === id);
    if (known) return known;
    try { return await ctx.api.get(`cars/${enc(id)}`); } catch (e) { if (e.name === 'AbortError') throw e; return null; }
  };
  let extraCar = null, carMissing = null;
  try {
    const wanted = ctx.query.car || null;
    extraCar = await findCar(wanted);
    if (wanted && !extraCar) carMissing = wanted;
    if (!extraCar && carList.length) {
      const all = (await preferredRead(ctx).catch(() => null))?.items || carList;
      const id = preferredCar(all);
      extraCar = all.find((c) => c.id === id) || (await findCar(lastCar())) || carList[0];
    }
  } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;
  let carId = extraCar?.id || null;
  if (carMissing) ctx.setQuery({ car: carId });
  // the Live feed tab (?tab=live) and a link to #live-links are gone: a car's Live stream switch is in its CAN Bridge
  // settings (Settings: Cars), so an admin goes to the page of the car of the address, else the preferred car (the switch
  // is the admin's: another account has no such panel there, and stays on this page)
  let wantsLive = ctx.query.tab === 'live';
  try { wantsLive = wantsLive || decodeURIComponent(location.hash.slice(1)) === 'live-links'; } catch { /* no such hash */ }
  if (wantsLive && carId && ctx.admin) {
    ctx.navigate(`${buildUrl('settings-cars', { car: carId })}#live-stream`, { replace: true });
    return;
  }
  let pv = null;
  // the last broker test of this visit (the test answer, with its at_ms), for the setup checklist
  let lastTest = null;
  async function loadPreview() {
    const of = carId;
    let got = null;
    if (of) {
      try { got = await ctx.api.get('settings/mqtt/preview', { car: of }); } catch (e) { if (e.name === 'AbortError') throw e; got = { error: e, messages: [], ha_entities: [] }; }
    }
    if (of === carId) pv = got; // (else another car was picked meanwhile: its own preview is the one)
  }
  // the Overview alone (an admin who sees every car, no connection, tab or section in the address) shows nothing of the
  // preview: the parts drawn from it are on MQTT publishing's own page, and are drawn when that one is first opened
  const overviewOnly = pages && !ctx.query.conn && !ctx.query.add && (ctx.query.tab || 'overview') === 'overview' && location.hash.length <= 1;
  let previewHere = false, publishedOwed = overviewOnly;
  const previewIn = loadPreview().then(() => { previewHere = true; });
  if (overviewOnly) previewIn.catch(() => {}); // (left meanwhile)
  else await previewIn;
  if (!ctx.alive()) return;

  // what the settings say, also for an account that may not read them (from the preview's topics)
  const ns = () => cfg?.namespace || (pv?.messages?.[0]?.topic || 'sentrymate/status').replace(/\/status$/, '');
  const units = () => pv?.units || { distance: 'km', temperature: 'c', pressure: 'bar' };

  /* ---------- saving: PUT the whole setting with its version */
  const body = (patch) => {
    const b = { ...cfg, ...patch, ha_discovery: { ...cfg.ha_discovery, ...(patch.ha_discovery || {}) } };
    delete b.password_set; delete b.password;
    if ('password' in patch) b.password = patch.password;
    return b;
  };
  // the password question was closed: nothing was saved
  const NOT_SAVED = new Error('Not saved.');
  // PUT the change. When the server wants the password for it (more is published, or to another broker), it is asked
  // and the same change sent again with it
  async function putChange(patch) {
    const sent = body(patch);
    try { return await ctx.api.put('settings/mqtt', sent); } catch (e) { if (e.code !== 'password_needed') throw e; }
    let refused = null;
    const r = await askPassword(ctx, {
      title: 'Send the cars’ values to this broker?', submit: 'Save',
      intro: h('p', { class: 'note' }, 'This publishes more than before, or to another broker, and it goes on after you sign out. Type your password to save it.'),
      run: async (cred) => {
        try {
          return await ctx.api.put('settings/mqtt', { ...sent, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
        } catch (e) {
          if (e.code === 'password_needed') e.code = 'wrong_password';
          if (e.code === 'wrong_code') e.code = 'wrong_two_step';
          if (['wrong_password', 'wrong_two_step'].includes(e.code) || e.status === 429) throw e;
          // (not about the password: the question closes, and the setting says it)
          refused = e;
          return {};
        }
      },
    });
    if (refused) throw refused;
    // (the question went with the page: nobody chose not to save it)
    if (!r && !ctx.alive()) flash('Your change of MQTT publishing was not saved: it needs your password, and the page was left.', { kind: 'error' });
    if (!r) throw NOT_SAVED;
    return r;
  }
  // one at a time, also once the page is left (core/saves.js); the page is drawn again once the last one waiting is
  // answered, so a change still on its way stays on screen
  const saves = saveQueue(ctx);
  // drawOwed: the settings changed since the page was drawn; drawConnection: what is typed in the connection form gives
  // way to what is saved now (it was saved); drawForms: all typed text does (someone else changed the settings)
  let drawOwed = false, drawConnection = false, drawForms = false;
  const serial = (fn) => saves.run(async () => {
    try { return await fn(); } finally {
      // (the page left while it is read again: nothing to draw, and the save's own answer stands)
      try { if (drawOwed && saves.waiting === 1 && ctx.alive()) await refreshAll(); } catch (e) { if (e?.name !== 'AbortError') throw e; }
    }
  });
  // a save was refused because the settings changed meanwhile: this page shows the newest
  async function takeTheirs() {
    cfg = await ctx.api.get('settings/mqtt');
    lastTest = null;
    drawOwed = true; drawForms = true;
    flash('Someone else changed these settings; this page shows theirs now.', { kind: 'info' });
  }
  function save(patch, what) {
    return serial(async () => {
      try {
        cfg = await putChange(patch);
        drawOwed = true;
        // a new password is a new connection: the last test no longer says it works
        if ('password' in patch) { lastTest = null; drawConnection = true; }
        flash(`${what} saved.`);
        return null;
      } catch (e) {
        if (e?.name === 'AbortError' || e === NOT_SAVED) return e;
        if (e.status === 409) { await takeTheirs(); return e; }
        flash(`Could not save ${what.toLowerCase()}: ${errText(e)}`, { kind: 'error' });
        return e;
      }
    });
  }
  // the text fields that save by themselves: what is saved of each
  const SAVED_TEXT = { no_place: () => cfg.no_place_text, ha_prefix: () => cfg.ha_discovery.prefix, ha_url: () => cfg.ha_discovery.url };
  // one of them in this part holds text that is not saved (being typed, or refused): the part is not drawn over it
  const typedIn = (slot) => !!cfg && [...slot.querySelectorAll('input[name]')].some((x) => x.name in SAVED_TEXT && x.value.trim() !== (SAVED_TEXT[x.name]() || '').trim());
  async function refreshAll() {
    [status, net] = await Promise.all([
      ctx.api.get('settings/mqtt/status').catch(() => status),
      admin ? ctx.api.get('network').catch(() => net) : Promise.resolve(net),
    ]);
    await loadPreview();
    // (a change made while these were read: its save draws the page)
    if (!ctx.alive() || saves.waiting > 1) return;
    const forms = drawForms, conn = forms || drawConnection;
    drawOwed = false; drawConnection = false; drawForms = false;
    statusSoon();
    paintHead(); paintStatus(); paintCarsPub(); paintValues(); paintSetup(); paintEntities(); paintNetwork(); paintEventTopic(); paintEvents();
    if (conn || !connectionEdited()) paintBroker(); else settled(enabledIn, cfg.enabled);
    if (forms || !typedIn(topicsSlot)) paintTopics();
    if (forms || !typedIn(haSlot)) paintHa();
  }

  /* ---------- the head */
  const headSlot = h('div', { class: 'si-head-status' });
  function paintHead() {
    if (!status) { replace(headSlot, pill('Status not known', { lg: true })); return; }
    replace(headSlot,
      !status.enabled ? pill('Publishing off', { lg: true })
        : status.connected ? pill(status.broker ? h('span', { class: 'name-cut', title: `Connected to ${status.broker}` }, `Connected to ${status.broker}`) : 'Connected', { tone: 'live', lg: true }) : pill('Not connected', { tone: 'warm', lg: true }));
  }
  /* The status follows the broker while it is on screen: read every few seconds, and every second or two for a while
     after a save or a test (the server connects after it has answered the save). Only what changed is painted; the
     Home Assistant steps only when one of theirs did. */
  const STATUS_MS = 10_000, STATUS_SOON_MS = 1500, SOON_FOR_MS = 20_000;
  let soonUntil = 0, statusAt = performance.now(), statusReading = false;
  function statusSoon() { soonUntil = performance.now() + SOON_FOR_MS; }
  const stepsOf = (s) => JSON.stringify(s && [s.enabled, s.connected, s.broker]);
  async function followStatus() {
    const at = performance.now();
    if (statusReading || document.hidden || saves.waiting || (at >= soonUntil && at - statusAt < STATUS_MS)) return;
    if (!headSlot.offsetParent && !statusSlot.offsetParent) return;
    statusReading = true;
    const was = status;
    try {
      const got = await ctx.api.get('settings/mqtt/status', null, { fresh: true });
      // (a save or a press of Refresh meanwhile: its own read is the newer)
      if (!ctx.alive() || saves.waiting || status !== was || JSON.stringify(got) === JSON.stringify(was)) return;
      status = got;
      keepFocus(statusSlot, paintStatus);
      paintHead();
      if (stepsOf(got) !== stepsOf(was)) keepFocus(setupSlot, paintSetup);
    } catch { /* the next one tries again: what is shown stays */ } finally { statusReading = false; statusAt = performance.now(); }
  }
  ctx.every(STATUS_SOON_MS, followStatus);
  // the whole sections: for an admin of some cars and a non-admin (an admin who sees every car has each on its
  // connection's page, made when it is opened)
  const tesla = pages ? null : teslaSection(ctx, { cars: carList });
  const teslafi = pages ? null : teslafiSection(ctx, { cars: carList });
  const teslamate = pages ? null : teslamateSection(ctx, { cars: carList });
  const wallConnector = pages ? null : wallConnectorSection(ctx, { cars: carList });
  const deck = streamDeckSection(ctx, { cars: carList });
  // (on a connection's page its own view keeps its section up to date: conn-detail.js)
  const SECTIONS_MS = 15_000;
  if (!pages) ctx.every(SECTIONS_MS, () => { if (!document.hidden) for (const s of [tesla, teslafi, teslamate, wallConnector]) if (s.el.offsetParent) s.refresh(); });

  /* ---------- MQTT broker */
  const brokerSlot = h('div', { class: 'si-broker-form' });
  // the connection form and the Publishing switch on the page now
  let connection = null, enabledIn = null;
  // the form holds something typed and not saved: another save on this page leaves it as it is
  const connectionEdited = () => !!connection && connection.fields.some(({ input: x }) => (x.type === 'checkbox'
    ? x.checked !== (builtWith(x, 'checked') ?? false) : x.value !== (builtWith(x, 'value') ?? '')));
  function paintBroker() {
    if (!cfg) {
      replace(brokerSlot, note(icon('lock', 'ico--sm'), ' Only an admin who sees every car can change this, because it publishes every car. The status beside this, the preview and the events below are yours to read.'),
        // the items are still what this page offers, read-only for this account
        h('ul', { class: 'si-list', cover: ['docs.env.mqtt.disable-mqtt', 'docs.env.mqtt.mqtt-host', 'docs.env.mqtt.mqtt-port', 'docs.env.mqtt.mqtt-username', 'docs.env.mqtt.mqtt-password', 'docs.env.mqtt.mqtt-tls', 'docs.env.mqtt.mqtt-tls-accept-invalid-certs', 'docs.env.mqtt.mqtt-ipv6', 'docs.env.mqtt.mqtt-namespace'] },
          h('li', null, 'Publishing: ', h('b', null, status?.enabled ? 'on' : 'off')),
          // (the server tells the broker's address only to who may read these settings)
          h('li', null, 'Broker: shown to an admin who sees every car'),
          h('li', null, 'Topics start with ', code(ns()))));
      return;
    }
    const onSw = sw('si-enabled', cfg.enabled, 'Publish to the broker', async (on, input) => {
      if (on && !cfg.host) { input.checked = false; flash('Set the broker host first, and save the connection.', { kind: 'info' }); hostF.input.focus(); return; }
      if (await save({ enabled: on }, on ? 'Publishing on' : 'Publishing off')) input.checked = cfg.enabled;
    });
    const hostF = field({ label: 'Host', name: 'host', value: cfg.host, hint: 'A name such as broker.local. It may resolve to IPv4 or IPv6: the connection follows the address, so there is no IPv6 switch.', attrs: { autocomplete: 'off', spellcheck: 'false', placeholder: 'broker.local' } });
    const portF = field({ label: 'Port', name: 'port', type: 'number', value: cfg.port, hint: '8883 is the usual port for MQTT over TLS, 1883 without.', attrs: { min: '1', max: '65535', step: '1' } });
    const userF = field({ label: 'User name', name: 'username', path: 'username', value: cfg.username || '', hint: 'Empty for a broker without accounts.', attrs: { autocomplete: 'off' } });
    const passF = field({ label: 'Password', name: 'password', type: 'password', hint: cfg.password_set ? 'A password is saved. Leave this empty to keep it; it is never shown again.' : 'No password saved. It is only ever sent over TLS.', attrs: { autocomplete: 'new-password', placeholder: cfg.password_set ? '•••••••• (kept)' : '' } });
    const tlsF = field({ label: 'Encrypt the connection (TLS)', name: 'tls', type: 'checkbox', value: cfg.tls, hint: 'On by default. Without TLS no password is sent, and the server refuses to save one.' });
    const pinF = field({ label: 'Pinned certificate (SHA-256)', name: 'pin', path: 'pin_sha256', value: cfg.pin_sha256 || '', hint: 'For a broker with its own (self-signed) certificate: its SHA-256, 64 hex digits, colons allowed. Only that certificate is accepted; there is no “accept any certificate” switch. Empty: the certificate must be valid for the host.', attrs: { autocomplete: 'off', spellcheck: 'false' } });
    const nsF = field({ label: 'Topic prefix', name: 'namespace', value: cfg.namespace, hint: 'Every topic starts with this. Two servers on one broker use different prefixes. Levels with /, no + or #, not starting with $.', attrs: { autocomplete: 'off', spellcheck: 'false' } });
    const testOut = h('div', { class: 'si-test', 'aria-live': 'polite' });
    const testBtn = h('button', {
      class: 'btn', type: 'button', id: 'si-test-btn', onclick: async () => {
        testBtn.disabled = true;
        replace(testOut, h('p', { class: 'note' }, 'Connecting…'));
        try {
          const r = await ctx.api.untilLeft.post('settings/mqtt/test');
          if (!ctx.alive()) return;
          lastTest = r;
          replace(testOut, h('p', { class: ['si-test-line', r.ok ? 'ok' : 'warn'] }, icon(r.ok ? 'check' : 'warn', 'ico--sm'), ' ', r.message,
            r.ok && r.latency_ms != null ? ` ${num(r.latency_ms)} ms.` : '', r.ok && r.topic ? [' Topic ', code(r.topic), '.'] : '',
            h('span', { class: 'faint' }, ` ${dateTime(r.at_ms, ctx.tz)}`)),
          !r.ok && PROBE_HELP[r.error] ? h('p', { class: 'setting-note si-test-fix' }, PROBE_HELP[r.error][1]) : null);
          status = await ctx.api.get('settings/mqtt/status').catch(() => status);
          paintStatus(); paintHead(); paintLog(); paintSetup();
          statusSoon();
        } catch (e) { if (e.name !== 'AbortError') replace(testOut, h('p', { class: 'si-test-line warn' }, icon('warn', 'ico--sm'), ' ', errText(e))); } finally { testBtn.disabled = false; }
      },
    }, icon('pulse', 'ico--sm'), 'Test the saved settings');
    const removePw = cfg.password_set ? h('button', {
      class: 'btn btn--sm btn--ghost', type: 'button', onclick: async () => {
        if (!(await confirmDialog('The broker password is deleted from Sentry Mate. Publishing then connects without one.', { title: 'Remove the password?', ok: 'Remove', danger: true }))) return;
        await save({ password: null }, 'Password removal');
      },
    }, icon('x', 'ico--sm'), 'Remove the saved password') : null;
    const unsaved = h('p', { class: 'note si-unsaved', role: 'status' });
    const sayUnsaved = () => setText(unsaved, connectionEdited() ? 'Not saved yet. The test uses the saved settings.' : '');
    const f = form({
      fields: [hostF, portF, userF, passF, tlsF, pinF, nsF], submit: 'Save connection', cls: 'si-form',
      extra: unsaved, secondary: testBtn,
      async onSubmit(v) {
        const patch = { host: v.host.trim(), port: v.port == null ? null : Math.round(v.port), username: v.username.trim() || null, tls: !!v.tls, pin_sha256: v.pin.trim() || null, namespace: v.namespace.trim() };
        if (v.password) patch.password = v.password;
        // the same rules the server checks, said here first
        const bad = {};
        if (cfg.enabled && !patch.host) bad.host = 'Publishing is on, so the broker needs a host.';
        if (patch.pin_sha256 && !patch.tls) bad.pin_sha256 = 'A certificate pin needs TLS.';
        if ((v.password || cfg.password_set) && !patch.tls) bad.tls = 'A password is only ever sent over TLS. Keep TLS on, or remove the password.';
        if (/[+#]/.test(patch.namespace) || patch.namespace.startsWith('$') || patch.namespace.split('/').some((p) => !p)) bad.namespace = 'No + or #, not starting with $, and no empty level.';
        if (Object.keys(bad).length) { f.setErrors(bad); return; }
        await serial(async () => {
          try {
            cfg = await putChange(patch);
          } catch (e) {
            // (the question closed: what is typed stays, not saved)
            if (e === NOT_SAVED) return;
            if (e.status === 409) { await takeTheirs(); return; }
            throw e;
          }
          // the last test reached the connection before this save, not this one
          lastTest = null;
          drawOwed = true; drawConnection = true;
          flash('Connection saved. Test it to see the broker answer.');
        });
      },
    });
    connection = f; enabledIn = onSw.input;
    for (const t of ['input', 'change']) f.el.addEventListener(t, sayUnsaved);
    replace(brokerSlot,
      setting('Publishing', 'Off until you turn it on: nothing connects anywhere before that. Off stops every message; the broker keeps what it last got.', onSw.el, 'docs.env.mqtt.disable-mqtt'),
      h('div', { class: 'si-form-wrap' }, f.el, removePw, testOut));
    for (const [fl, cid] of [[hostF, 'docs.env.mqtt.mqtt-host'], [portF, 'docs.env.mqtt.mqtt-port'], [userF, 'docs.env.mqtt.mqtt-username'], [passF, 'docs.env.mqtt.mqtt-password'], [tlsF, 'docs.env.mqtt.mqtt-tls'], [pinF, 'docs.env.mqtt.mqtt-tls-accept-invalid-certs'], [nsF, 'docs.env.mqtt.mqtt-namespace']]) fl.el.setAttribute('data-cover', cid);
    hostF.el.setAttribute('data-cover', 'docs.env.mqtt.mqtt-host docs.env.mqtt.mqtt-ipv6');
  }

  /* ---------- status and the broker log */
  const statusSlot = h('div', { class: 'si-status' });
  function paintStatus() {
    if (!status) { replace(statusSlot, note('The broker status could not be read.')); return; }
    const s = status;
    replace(statusSlot,
      h('div', { class: 'si-status-top' },
        !s.enabled ? pill('Publishing off', { lg: true }) : s.connected ? pill('Connected', { tone: 'live', lg: true }) : pill('Not connected', { tone: 'warm', lg: true }),
        h('span', { class: 'faint' }, s.broker ? [s.broker, s.tls ? ' · TLS' : ' · no TLS'] : cfg ? 'No broker set' : 'Its address is shown to an admin who sees every car'),
        h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: async () => { status = await ctx.api.get('settings/mqtt/status', null, { fresh: true }).catch(() => status); if (ctx.alive()) { paintStatus(); paintHead(); paintSetup(); } } }, icon('reset', 'ico--sm'), 'Refresh')),
      // (the counters and the last error move as any car's values go out: the server gives them only to an account
      // that sees every car, null to another)
      s.delivered == null ? note(icon('lock', 'ico--sm'), ' What was delivered, waits or was dropped, and the last error, are shown to an account that sees every car.') : [
        figures([
          metric('Delivered', s.delivered, 'number', { digits: 0, explain: 'Messages the broker confirmed since the server started.' }),
          metric('Waiting', s.waiting, 'number', { digits: 0, explain: s.enabled ? 'Kept in memory until the broker is back; the newest value of each topic wins.' : 'Nothing waits while publishing is off.' }),
          metric('Dropped', s.dropped, 'number', { digits: 0, explain: 'Older values replaced by a newer one before the broker was back.' }),
        ], 'si-figs'),
        h('p', { class: ['si-last-error', s.last_error ? 'warn' : 'faint'] }, icon(s.last_error ? 'warn' : 'check', 'ico--sm'),
          s.last_error ? [' Last error: ', h('b', null, ERROR_WORDS[s.last_error] || s.last_error), ', ', dateTime(s.last_error_ms, ctx.tz), ` (${ago(s.last_error_ms)}).`] : ' No error since the server started.')]);
  }
  const ERROR_WORDS = Object.fromEntries(Object.entries(PROBE_HELP).map(([k, [words]]) => [k, words]));

  const logSlot = h('div', { class: 'si-log' });
  let logBox = null;   // the broker log's box of the last paint
  ctx.onCleanup(() => logBox?.destroy());
  // the broker log is in the broker's panel of the whole stack (read at once), or in the Activity of MQTT publishing's
  // own page (an admin who sees every car: read once Activity is opened, then after each test)
  let logWanted = !pages;
  async function paintLog() {
    if (!admin) { replace(logSlot, note('The broker log (changes and tests) is shown to admins.')); return; }
    if (!logWanted) return;
    let rows = [];
    try {
      const now = ctx.api.now();
      // the audit list has no target filter: read pages until 8 broker rows are found or the 90 days run out
      const p = ctx.api.pager('audit', { from_ms: now - 90 * DAY, to_ms: now + 60_000 }, { limit: 200 });
      for (let i = 0; i < 50 && rows.length < 8 && !p.done; i++) {
        const got = (await p.more()) || [];
        if (!ctx.alive()) return;
        rows = rows.concat(got.filter((e) => e.target === 'settings:mqtt'));
      }
      rows = rows.slice(0, 8);
    } catch (e) { if (e.name === 'AbortError') return; replace(logSlot, note('The broker log could not be read.')); return; }
    if (!ctx.alive()) return;
    logBox?.destroy(); logBox = null;
    replace(logSlot,
      h('div', { class: 'si-log-head' }, h('h3', null, 'Broker log'), h('span', { class: 'faint' }, 'Changes and tests, last 90 days'),
        rows.length ? csvButton({ onClick: () => downloadCsv(csvFilename('sentry-mate', 'mqtt-log'), rows, [{ label: 'Time (UTC)', value: (r) => new Date(r.at_ms).toISOString() }, { label: 'Account', value: (r) => r.account }, { label: 'Action', value: (r) => r.action }, { label: 'What happened', value: (r) => r.summary }]) }) : null),
      rows.length ? (logBox = scrollBox({ cls: 'si-log-box scroll-box--fit', label: 'Broker log' }, h('ol', { class: 'si-log-list' }, rows.map((r) => h('li', null, h('span', { class: 'faint nowrap' }, dateTime(r.at_ms, ctx.tz)), h('span', null, r.summary), h('span', { class: 'faint' }, r.account || '')))))).el : note('Nothing changed or tested in the last 90 days.'),
      h('a', { class: 'panel-link', href: buildUrl('settings-server') }, 'Whole audit log in Server and access', icon('chev-r', 'ico--sm')));
  }

  const clientNote = h('div', { class: 'si-client', cover: 'nr.setup.mqtt' }, h('h3', null, 'Connect a client'),
    h('p', null, 'Node-RED, Home Assistant or any MQTT client uses this same broker. Subscribe to ', code(`${ns()}/cars/+/#`), ' for every car, or ', code(`${ns()}/cars/<car id>/#`), ' for one. Use TLS as here.'));
  // on the connection's page (?conn=mqtt) the status is in its status card and the broker log in its Activity
  const brokerPanel = pages
    ? panel({ title: 'MQTT broker', icon: 'share', id: 'si-broker', cls: 'si-broker', side: h('span', { class: 'faint' }, 'Admin') }, brokerSlot, clientNote)
    : panel({ title: 'MQTT broker', icon: 'share', id: 'si-broker', cls: 'si-broker', side: h('span', { class: 'faint' }, cfg ? 'Admin' : 'Read only') },
      h('div', { class: 'si-two' }, brokerSlot, h('div', { class: 'si-side' }, statusSlot, logSlot, clientNote)));

  /* ---------- the cars published: every car (new ones included), or the cars ticked (an admin who sees every car) */
  const carsPubSlot = h('div', { class: 'si-cars-pub' });
  // the cars ticked while the list is being changed (a Set; null: nothing changed since the last save)
  let carsDraft = null;
  // cars found by name beyond the first 100 (a server with more), and the words they were found by
  let carsFound = [], carsQuery = '';
  // every car, read in full when "Only the cars ticked" starts from every car on a server with more than the first 100:
  // a list started from the first page alone would take out every car beyond it, unseen
  let carsAll = null;
  function paintCarsPub() {
    if (!cfg) return;
    const saved = Array.isArray(cfg.cars) ? cfg.cars : null;
    const some = carsDraft !== null || saved !== null;
    const ticked = carsDraft || new Set(saved || []);
    // the first 100 by name, those found by a search, and a chosen car neither has (by its id)
    const listed = [...(carsAll || carList)];
    for (const c of carsFound) if (!listed.some((x) => x.id === c.id)) listed.push(c);
    for (const id of saved || []) if (!listed.some((x) => x.id === id)) listed.push({ id, name: id });
    const countSlot = h('p', { class: 'faint', 'data-cars-count': '' });
    const paintCount = () => {
      const n = (carsDraft || ticked).size;
      replace(countSlot, some ? `${n} ${n === 1 ? 'car' : 'cars'} ticked.` : null);
    };
    paintCount();
    const radio = (id, value, label, checked, onChange) => h('label', { class: 'si-cars-mode', for: id },
      h('input', { type: 'radio', name: 'si-cars-mode', id, value, checked, onchange: onChange }), ' ', label);
    const allMode = radio('si-cars-all', 'all', 'All cars, new ones included', !some, async () => {
      // (not saved, as when the password question is closed: the ticks made so far stay)
      const ticks = carsDraft;
      carsDraft = null;
      if (saved !== null && await save({ cars: null }, 'Cars published')) carsDraft = ticks;
      if (ctx.alive()) paintCarsPub();
    });
    const someMode = radio('si-cars-some', 'some', 'Only the cars ticked', some, async () => {
      if (saved === null && cars?.next && !carsAll) {
        try {
          carsAll = await ctx.api.list('cars', { sort: 'name', limit: 500 }).all({ max: 100000 });
        } catch (e) {
          if (e?.name === 'AbortError' || !ctx.alive()) return;
          flash(`Could not read every car: ${errText(e)}`, { kind: 'error' });
          paintCarsPub();
          return;
        }
        if (!ctx.alive()) return;
      }
      carsDraft = new Set(saved || (carsAll || carList).map((c) => c.id));
      paintCarsPub();
    });
    const saveBtn = h('button', { class: 'btn btn--sm btn--primary', type: 'button', id: 'si-cars-save', disabled: carsDraft === null, onclick: async () => {
      saveBtn.disabled = true;
      const e = await save({ cars: [...carsDraft] }, 'Cars published');
      if (!ctx.alive()) return;
      if (!e) carsDraft = null;
      paintCarsPub();
    } }, 'Save the cars');
    const cancelBtn = h('button', { class: 'btn btn--sm btn--ghost', type: 'button', id: 'si-cars-cancel', disabled: carsDraft === null, onclick: () => { carsDraft = null; paintCarsPub(); } }, 'Cancel');
    const box = (c) => {
      const id = `si-car-pub-${c.id}`;
      const input = h('input', { type: 'checkbox', id, value: c.id, checked: ticked.has(c.id), onchange: () => {
        if (carsDraft === null) carsDraft = new Set(ticked);
        if (input.checked) carsDraft.add(c.id); else carsDraft.delete(c.id);
        // (the list stays as it is, scrolled where it was)
        saveBtn.disabled = false; cancelBtn.disabled = false;
        paintCount();
      } });
      return h('label', { class: 'si-car-pub', for: id }, input, ' ', c.name || c.id, ' ', h('span', { class: 'faint' }, c.id));
    };
    const search = cars?.next ? h('input', { class: 'input si-car-search', type: 'search', placeholder: 'Find a car to tick', 'aria-label': 'Find a car to tick by name', value: carsQuery }) : null;
    if (search) {
      let gen = 0;
      search.addEventListener('change', async () => {
        const my = ++gen;
        const q = search.value.trim();
        try {
          const r = q ? await ctx.api.get('cars', { search: q, sort: 'name', limit: 100 }) : { items: [] };
          if (my === gen && ctx.alive()) { carsFound = r.items || []; carsQuery = q; paintCarsPub(); }
        } catch { /* the list stays */ }
      });
    }
    replace(carsPubSlot,
      h('div', { class: 'si-cars-modes', role: 'radiogroup', 'aria-label': 'Which cars publish' }, allMode, someMode),
      h('p', { class: 'setting-note' }, some
        ? 'A car added later is not published until it is ticked here. A car taken off the list is cleared from the broker and from Home Assistant (its values and its device) when the cars are saved, or, while publishing is off, once it is turned on again (a restart of the server in between forgets it: take a car off with publishing on). If the broker can’t be reached then, it is tried again every 5 minutes.'
        : 'Every car on this server publishes, and a car added later too.'),
      countSlot,
      some ? [search, h('div', { class: 'si-cars-list', role: 'group', 'aria-label': 'Cars published' }, listed.map(box)),
        h('div', { class: 'si-cars-actions' }, saveBtn, cancelBtn)] : null);
  }
  const carsPanel = cfg ? panel({ title: 'Cars published', icon: 'fleet', id: 'si-cars', side: h('span', { class: 'faint' }, 'Admin') }, carsPubSlot) : null;

  /* ---------- MQTT topics and rules */
  const topicsSlot = h('div');
  function paintTopics() {
    const n = ns();
    const cid = carId || 'c1';
    const noPlace = field({ label: 'Text when the car is at no saved place', name: 'no_place', path: 'no_place_text', value: cfg?.no_place_text ?? '', hint: 'Published as the place, up to 40 characters. Empty publishes an empty place.', attrs: { maxlength: '40', disabled: !cfg } });
    if (cfg) noPlace.input.addEventListener('change', async () => {
      const text = noPlace.input.value;
      const e = await save({ no_place_text: text.trim() }, 'No-place text');
      if (e?.fields) noPlace.setError(e.fields.no_place_text || null);
      if (!e && noPlace.input.value === text) settled(noPlace.input);
    });
    replace(topicsSlot,
      h('div', { class: 'si-tree', cover: 'mqtt.topic-scheme', role: 'list', 'aria-label': 'Topic layout' },
        treeRow(`${n}/status`, 'online or offline. Retained; the broker sets offline by itself if the server goes away (last will).'),
        treeRow(`${n}/cars/${cid}/<value>`, 'One topic per value (the table below). Retained, QoS 1, text in the server units.'),
        treeRow(`${n}/cars/${cid}/updated`, 'The time of the newest data behind the values (ISO, UTC).'),
        treeRow(`${n}/cars/${cid}/event`, 'One JSON message per event (Events below). Not retained, so a restart or a new subscriber never sees an old event as new.')),
      h('div', { class: 'si-rules' },
        h('div', { class: 'si-rule', cover: 'mqtt.note-car-id' }, h('h3', null, 'Car ids'),
          h('p', null, 'Each car has Sentry Mate’s own id (', code(cid), ' here), never reused. A new CAN Bridge key for the same car joins that car, so topics never move. Ids are listed in ', h('a', { class: 'link', href: buildUrl('settings-cars') }, 'Settings: Cars'), '.')),
        h('div', { class: 'si-rule', cover: 'mqtt.note-empty-values' }, h('h3', null, 'Missing values'),
          h('p', null, 'A value the car did not send is not published: the broker keeps the last one, and ', code('updated'), ' says how old it is. Speed and gear are held while parked; read ', code('state'), ' with them. Position topics are emptied when location publishing is turned off.')),
        h('div', { class: 'si-rule', cover: 'docs.env.core.default-geofence' }, h('h3', null, 'At no saved place'), noPlace.el),
        h('div', { class: 'si-rule' }, h('h3', null, 'Location'),
          cfg ? sw('si-loc', cfg.publish_location, 'Publish the position', async (on, input) => { if (await save({ publish_location: on }, on ? 'Location publishing on' : 'Location publishing off')) input.checked = cfg.publish_location; }).el
            : h('p', null, 'Location publishing is ', h('b', null, pv?.messages?.some((m) => m.topic.endsWith('/location') && m.payload) ? 'on' : 'off'), '.'),
          h('p', { class: 'setting-note' }, 'Off by default. On: latitude, longitude and a JSON position with its accuracy, for maps and arrival automations.'))));
  }
  const treeRow = (t, what) => h('div', { class: 'si-tree-row', role: 'listitem' }, code(t), h('span', null, what));
  const topicsPanel = panel({ title: 'MQTT topics and rules', icon: 'route', id: 'si-topics' }, topicsSlot);

  /* ---------- the car for the preview */
  const carSel = h('select', { class: 'select', 'aria-label': 'Car for the preview', onchange: () => pickCar(carSel.value) });
  const carSearch = h('input', { class: 'input si-car-search', type: 'search', placeholder: 'Find a car', 'aria-label': 'Find a car by name' });
  function fillCars(list) {
    const cur = extraCar && extraCar.id === carId ? extraCar : { id: carId, name: pv?.name || carId };
    const items = list.some((c) => c.id === carId) || !carId ? list : [cur, ...list];
    // sold cars last, in a "Sold cars" group, unless previewed now or searched for
    const { main, sold } = soldParts(items, [carId], { search: !!carSearch.value.trim() });
    const mk = (c) => h('option', { value: c.id, selected: c.id === carId }, c.name || c.id);
    replace(carSel, main.map(mk), soldOptions(sold, mk));
  }
  fillCars(carList);
  let searchGen = 0;
  carSearch.addEventListener('input', async () => {
    const my = ++searchGen;
    const q = carSearch.value.trim();
    try {
      const r = q ? await ctx.api.get('cars', { search: q, sort: 'name', limit: 100 }) : { items: carList };
      if (my === searchGen && ctx.alive()) fillCars(r.items || []);
    } catch { /* the list stays */ }
  });
  async function pickCar(next) {
    if (!next || next === carId) return;
    carId = next;
    extraCar = carList.find((c) => c.id === next) || { id: next, name: carSel.selectedOptions[0]?.textContent || next };
    replace(carNoteSlot);
    rememberCar(next, { sold: isSold(extraCar) }); // picked from the server's list: a car this account sees
    ctx.setQuery({ car: carId });
    await loadPreview();
    if (!ctx.alive()) return;
    paintTopics(); paintValues(); paintSetup(); paintHa(); paintEntities(); paintEventTopic(); paintEvents();
    await eventsTable?.ready;
  }
  const carNoteSlot = h('div', { class: 'si-car-note' }, carMissing ? note(icon('info', 'ico--sm'), ` The car “${carMissing}” in the address does not exist or is not visible to this account, so the preview shows ${extraCar?.name || 'another car'}.`) : null);
  const carPicker = () => h('div', { class: 'si-car' }, h('label', { class: 'faint' }, 'Preview for'), carSel, carList.length >= 100 || (cars?.next) ? carSearch : null, carNoteSlot);

  /* ---------- MQTT published values */
  const valuesSlot = h('div', { class: 'si-values' });
  function valueRows() {
    const byTopic = new Map((pv?.messages || []).map((m) => [m.topic.split('/').pop(), m.payload]));
    const u = units();
    return VALUES.map((v) => {
      const shown = v.keys.map((k) => [k, byTopic.has(k) ? byTopic.get(k) : undefined]);
      return { ...v, shown, unit: v.unitKind ? unitText(v.unitKind, u) : '' };
    });
  }
  // whether the preview car has any input a row's value can come from (null: the preview does not say)
  const hasInput = (r) => (!r.inputs || !Array.isArray(pv?.inputs) ? null : pv.inputs.some((i) => r.inputs.includes(i.kind)));
  // where the value now published came from, for a value an API input gave: its label, and stale when it is
  function sourceLine(r) {
    const seen = new Map();
    for (const k of r.keys) {
      const src = pv?.sources?.[k];
      if (src) seen.set(`${src.label}|${src.stale}`, src);
    }
    if (!seen.size) return null;
    return h('span', { class: 'si-src' }, [...seen.values()].map((src) => h('span', { class: 'si-src-one', title: src.at_ms ? `Read ${ago(src.at_ms)}` : null },
      h('i', { class: `src-m src-m--${src.kind}`, 'aria-hidden': 'true' }), src.label, src.stale ? h('span', { class: 'si-stale' }, 'stale') : null)));
  }
  function payloadCell(r) {
    if (r.status === 'device') {
      const d = pv?.device;
      return h('span', { class: 'mono' }, r.cid === 'mqtt.model' ? d?.model || '—' : d?.name || pv?.name || '—');
    }
    if (!['published', 'api'].includes(r.status) || !r.keys.length) return h('span', { class: 'faint' }, '—');
    const any = r.shown.some(([, p]) => p !== undefined);
    if (!any) return h('span', { class: 'faint' }, r.status === 'api' && hasInput(r) === false ? 'No input gives this now' : 'Not sent by this car yet');
    return h('span', { class: 'si-payloads' }, r.shown.map(([k, p]) => h('span', { class: 'mono' }, r.shown.length > 1 ? h('span', { class: 'faint' }, `${k.replace(/^(window|route)_/, '')} `) : null,
      p === undefined ? '—' : p === '' ? h('span', { class: 'faint' }, '(empty)') : p.length > 60 ? `${p.slice(0, 57)}…` : p)), sourceLine(r));
  }
  const srcCsv = (r) => [...new Set(r.keys.map((k) => pv?.sources?.[k]).filter(Boolean).map((x) => `${x.label}${x.stale ? ' (stale)' : ''}`))].join('; ');
  let valuesTable = null;
  function paintValues() {
    const rows = valueRows();
    const counts = Object.fromEntries(STATUS_ORDER.map((s) => [s, rows.filter((r) => r.status === s).length]));
    if (!pv || pv.error || !carId) {
      replace(valuesSlot, emptyState({ icon: 'car', title: carId ? 'The preview could not be made' : 'No car to preview', text: carId ? errText(pv?.error) : 'A car appears once its CAN Bridge uploads its first log. The list below still says what each value is.' }));
    } else replace(valuesSlot);
    valuesTable = dataTable(ctx, {
      title: 'Every value', icon: 'signals', rows, firstRows: 15, csvName: `mqtt-values-${carId || 'none'}`, label: 'Published values',
      side: h('span', { class: 'faint' }, `${counts.published} published · ${counts.api} from Tesla API / TeslaFi · ${counts.logged} logged · ${counts.signal} need a signal · ${counts.none + counts.never} left out`),
      note: `Payloads are what a broker gets now for ${pv?.name || 'this car'}, as text in the server units (${unitText('distance', units())}, ${unitText('temperature', units())}, ${unitText('pressure', units())}): MQTT has one set of units for everyone. Sort by Status to group them.`,
      sort: { key: 'status', dir: 'asc' },
      columns: [
        { key: 'what', label: 'Value', sort: true, render: (r) => h('span', { class: 'si-what', cover: r.cid || null }, h('b', null, r.what), r.cid ? null : h('span', { class: 'faint' }, ' extra')), csv: (r) => r.what },
        { key: 'topic', label: 'Topic', value: (r) => r.keys[0] || '', sort: true, render: (r) => (r.keys.length ? h('span', { class: 'si-topics-cell' }, r.keys.map((k) => codeLong(k))) : h('span', { class: 'faint' }, 'no topic')), csv: (r) => r.keys.map((k) => `${ns()}/cars/${carId}/${k}`).join(' ') },
        { key: 'payload', label: 'Payload now', render: payloadCell, csv: (r) => (['published', 'api'].includes(r.status) ? [r.shown.map(([, p]) => p ?? '').join(' '), srcCsv(r) ? `(${srcCsv(r)})` : ''].filter(Boolean).join(' ') : r.status === 'device' ? (r.cid === 'mqtt.model' ? pv?.device?.model : pv?.name) || '' : '') },
        { key: 'unit', label: 'Unit', cls: 'nowrap', render: (r) => r.unit || h('span', { class: 'faint' }, 'text'), csv: (r) => r.unit },
        { key: 'status', label: 'Status', sort: true, value: (r) => STATUS_ORDER.indexOf(r.status), render: (r) => statusTag(r.status, r.inputs || undefined), csv: (r) => statusWord(r.status, r.inputs || undefined) },
        { key: 'source', label: 'Comes from', sort: true, cls: 'si-wrap', render: (r) => h('span', null, r.source, r.why ? h('span', { class: 'si-why' }, r.why) : null), csv: (r) => `${r.source}${r.why ? `. ${r.why}` : ''}` },
      ],
    });
    valuesSlot.append(valuesTable.el);
  }
  const valuesPanel = h('section', { class: 'si-section', id: 'si-values', 'aria-label': 'MQTT published values' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('signals'), 'MQTT published values'), carPicker(),
      h('span', { class: 'grow' }), h('a', { class: 'panel-link', href: carId ? buildUrl('car', { car: carId }) : '#', hidden: !carId, onclick: (e) => { e.currentTarget.href = buildUrl('car', { car: carId }); } }, 'Car overview', icon('chev-r', 'ico--sm'))),
    h('p', { class: 'note' }, 'Every value Sentry Mate publishes, before you turn anything on. The VIN is never one of them; the position only when you opt in. What each status means:'),
    h('dl', { class: 'si-legend' }, STATUS_ORDER.map((k) => h('div', null, h('dt', null, statusTag(k)), h('dd', null, STATUS[k][2])))),
    valuesSlot);

  /* ---------- Home Assistant: the node of the previewed car, and the entity id Home Assistant is asked for */
  const nodeOf = () => pv?.device?.identifiers?.[0] || `${ns().replace(/[^A-Za-z0-9_-]/g, '_')}_${carId || 'c1'}`;
  // the preview's own id (the server's default_entity_id); worked out the same way for a preview without it
  const eidOf = (e) => e.entity_id || entityId(haDomainOf(e.config_topic) || 'sensor', nodeOf(), String(e.state_topic || '').split('/').pop());

  /* ---------- setting up Home Assistant: a checklist from what this page already read, and snippets to copy */
  const setupSlot = h('div', { class: 'si-setup', id: 'si-ha-setup' });
  // a step's field: scrolled to and focused
  const goTo = (sel) => () => {
    const el = ctx.view.querySelector(sel);
    if (!el) return;
    // (in "What is published", folded away on the connection's page: opened first)
    for (let d = el.closest('details'); d; d = d.parentElement?.closest('details')) d.open = true;
    scrollToEl(el);
    el.focus?.({ preventScroll: true });
  };
  // the steps, each done, to do, failed (the test) or optional; only an admin who sees every car has the settings
  function setupSteps() {
    const ha = cfg.ha_discovery;
    const t = lastTest;
    return [
      { key: 'broker', title: 'Broker saved', state: cfg.host ? 'done' : 'todo', go: '#si-broker input[name="host"]', field: 'Host',
        text: cfg.host ? ['Host ', code(`${cfg.host}:${cfg.port}`), cfg.tls ? ', over TLS.' : ', without TLS.'] : 'Type the broker’s host and save the connection.' },
      { key: 'test', title: 'Test passed', state: !t ? 'todo' : t.ok ? 'done' : 'fail', go: '#si-test-btn', field: 'Test',
        text: !t ? 'Not tested since this page opened or the connection was saved: one message to the broker, not retained.'
          : t.ok ? `Passed ${dateTime(t.at_ms, ctx.tz)}.` : [`Failed ${dateTime(t.at_ms, ctx.tz)}: `, PROBE_HELP[t.error]?.[1] || t.message] },
      { key: 'connected', title: 'Connected', state: status?.enabled && status?.connected ? 'done' : 'todo', go: '#si-enabled', field: 'Publishing',
        text: !status ? 'The status could not be read.' : !status.enabled ? 'Turn publishing on.'
          : status.connected ? `Publishing to ${status.broker}.` : 'Publishing is on, but the broker is not connected: test the settings to see why.' },
      { key: 'discovery', title: 'Discovery on', state: ha.enabled ? 'done' : 'todo', go: '#si-ha-on', field: 'Discovery',
        text: ha.enabled ? ['Each car’s device goes to ', code(`${ha.prefix}/`), '.'] : 'Turn discovery on: each car then appears in Home Assistant by itself.' },
      { key: 'link', title: 'Device link set', optional: true, state: ha.url ? 'done' : 'optional', go: '#si-ha input[name="ha_url"]', field: 'Device link',
        text: ha.url ? '“Visit” on each device opens its car here.' : 'Optional: this server’s https address, so “Visit” on a device opens its car here.' },
      { key: 'position', title: 'Position published', optional: true, state: cfg.publish_location ? 'done' : 'optional', go: '#si-loc', field: 'Location',
        text: cfg.publish_location ? 'On: anyone who may read the broker or Home Assistant can follow where each car is.'
          : 'Optional and off by default: the map, zones and Distance to home need it. Anyone who may read the broker then sees where each car is.' },
    ];
  }
  const STEP = { done: ['check', 'Done', 'live'], todo: ['warn', 'To do', 'warm'], fail: ['warn', 'Failed', 'warm'], optional: ['info', 'Optional', 'plain'] };
  // a snippet to copy: its title, why, the text (empty: the missing text instead)
  const snippet = (titleText, text, body, missingText, key) => h('div', { class: 'si-card', 'data-snippet': key },
    h('div', { class: 'si-card-head' }, h('h3', null, titleText), body ? copyButton(() => body) : null),
    h('p', { class: 'setting-note' }, text),
    body ? h('pre', { class: 'si-pre' }, body) : h('p', { class: 'si-pre si-pre--empty' }, missingText));
  // one automation on the car's event entity, for a drive that ended
  function automationYaml() {
    const ev = (pv?.ha_entities || []).find((e) => haDomainOf(e.config_topic) === 'event');
    if (!ev) return '';
    const car = pv?.name || 'The car';
    return [
      `alias: ${JSON.stringify(`${car}: drive ended`)}`,
      'triggers:',
      '  - trigger: state',
      `    entity_id: ${eidOf(ev)}`,
      // Home Assistant brings the entity back with its last event after a restart or a lost broker: not a new one
      '    not_from:',
      '      - unavailable',
      '      - unknown',
      'conditions:',
      '  - condition: template',
      '    value_template: "{{ trigger.to_state.attributes.event_type == \'drive_ended\' }}"',
      'actions:',
      '  - action: notify.notify',
      '    data:',
      `      message: ${JSON.stringify(`${car} finished a drive.`)}`,
    ].join('\n');
  }
  const automationCard = () => snippet('Automation: a drive ended', 'For Home Assistant’s automation editor (Edit in YAML). It fires once per event. Home Assistant keeps the entity’s last event and shows it again when the entity comes back after a restart of Sentry Mate, the broker or Home Assistant; not_from skips that, so no old drive is sent twice.',
    automationYaml(), 'Turn discovery on to get the event entity this needs.', 'automation');
  function paintSetup() {
    if (!cfg) {
      replace(setupSlot,
        note(icon('lock', 'ico--sm'), ' An admin who sees every car sets up the link to Home Assistant. The entities, dashboard cards and events of your cars are yours to use.'),
        h('div', { class: 'si-cards' }, automationCard()));
      return;
    }
    const steps = setupSteps();
    const needed = steps.filter((x) => !x.optional);
    const done = needed.filter((x) => x.state === 'done').length;
    const prefix = cfg.ha_discovery.prefix;
    const n = ns();
    const acl = [
      '# Mosquitto acl_file. The user names are examples: use your own.',
      '# Sentry Mate publishes its topics and the discovery messages',
      'user sentry-mate',
      `topic write ${n}/#`,
      `topic write ${prefix}/#`,
      `topic read ${prefix}/status`,
      '',
      '# Home Assistant reads the topics; discovery is its own',
      'user homeassistant',
      `topic read ${n}/#`,
      `topic readwrite ${prefix}/#`,
    ].join('\n');
    const haSteps = [
      '1. In Home Assistant: Settings > Devices and services > Add integration > MQTT.',
      `2. Broker: ${cfg.host || 'broker.example'}, port ${cfg.port}${cfg.tls ? ', with TLS (in the MQTT options)' : ''}. Give Home Assistant its own broker user, not Sentry Mate's.`,
      `3. In the MQTT options keep discovery on, with the prefix ${prefix}.`,
      '4. Here: turn discovery on. Each car then appears in Settings > Devices and services > MQTT, under its name here.',
    ].join('\n');
    replace(setupSlot,
      h('div', { class: 'si-setup-head' }, h('h3', null, 'Set up Home Assistant'),
        h('span', { class: 'faint', 'data-steps-done': `${done}/${needed.length}` }, done === needed.length ? 'Every step done: the cars are in Home Assistant.' : `${done} of ${needed.length} steps done`)),
      h('ol', { class: 'si-steps', 'aria-label': 'Steps to set up Home Assistant' }, steps.map((x) => {
        const [ic, word, tone] = STEP[x.state];
        return h('li', { class: ['si-step', `si-step--${x.state}`], 'data-step': x.key, 'data-state': x.state },
          icon(ic, 'ico--sm'),
          h('div', { class: 'si-step-body' }, h('b', null, x.title), h('span', { class: 'si-step-text' }, x.text)),
          tag(word, tone),
          h('button', { class: 'btn btn--sm btn--ghost', type: 'button', 'aria-label': `Go to ${x.field}`, onclick: goTo(x.go) }, x.field, icon('chev-r', 'ico--sm')));
      })),
      h('details', { class: 'si-fold si-codes-fold' }, h('summary', null, 'When the test fails: every error and its fix'),
        h('dl', { class: 'si-codes' }, Object.entries(PROBE_HELP).map(([k, [words, fix]]) => h('div', { 'data-code': k }, h('dt', null, code(k)), h('dd', null, h('b', null, words), '. ', fix))))),
      h('div', { class: 'si-cards' },
        snippet('Broker ACL', 'For a Mosquitto broker with an ACL file: Sentry Mate’s user writes its topics, Home Assistant’s reads them.', acl, '', 'acl'),
        snippet('Home Assistant’s side', 'The MQTT integration is set up in Home Assistant’s screens, not in YAML.', haSteps, '', 'ha-steps'),
        automationCard()));
  }

  /* ---------- Home Assistant discovery */
  const haSlot = h('div');
  function paintHa() {
    const ha = cfg?.ha_discovery || { enabled: (pv?.ha_entities || []).length > 0, prefix: haPrefixOf(pv?.ha_entities?.[0]?.config_topic) || 'homeassistant', url: null };
    const ro = !cfg;
    const onSw = sw('si-ha-on', ha.enabled, 'Home Assistant discovery', async (on, input) => {
      if (await save({ ha_discovery: { enabled: on } }, on ? 'Discovery on' : 'Discovery off')) input.checked = cfg.ha_discovery.enabled;
    }, ro);
    const prefixF = field({ label: 'Discovery prefix', name: 'ha_prefix', path: 'ha_discovery.prefix', value: ha.prefix, hint: 'Must match Home Assistant’s own MQTT discovery prefix; homeassistant unless you changed it there.', attrs: { disabled: ro, spellcheck: 'false', autocomplete: 'off' } });
    const urlF = field({ label: 'Link on the device page (https)', name: 'ha_url', path: 'ha_discovery.url', value: ha.url || '', hint: 'This server’s address as Home Assistant users reach it. Each car’s device then links to its Car overview. Empty: new devices get no link; Home Assistant keeps the old link on a device it already has until that device is deleted there.', attrs: { disabled: ro, placeholder: `https://${location.host}`, spellcheck: 'false', autocomplete: 'off' } });
    if (!ro) {
      prefixF.input.addEventListener('change', async () => {
        const v = prefixF.input.value.trim();
        if (!v || /[+#]/.test(v) || v.startsWith('$') || v.split('/').some((p) => !p)) { prefixF.setError('No + or #, not starting with $, and no empty level.'); return; }
        const e = await save({ ha_discovery: { prefix: v } }, 'Discovery prefix');
        if (e?.fields) prefixF.setError(e.fields['ha_discovery.prefix'] || null);
        if (!e && prefixF.input.value.trim() === v) settled(prefixF.input);
      });
      urlF.input.addEventListener('change', async () => {
        const v = urlF.input.value.trim();
        if (v && !deviceOriginOk(v)) { urlF.setError('An https:// address of a host name, with a port from 1 to 65535 if any, or empty.'); return; }
        const e = await save({ ha_discovery: { url: v || null } }, 'Device link');
        if (e?.fields) urlF.setError(e.fields['ha_discovery.url'] || null);
        if (!e && urlF.input.value.trim() === v) settled(urlF.input);
      });
    }
    // "Send to Home Assistant again": every car's device and values once more on the running connection (an admin
    // who sees every car only, as the server allows; it answers 409 while publishing is off). Only with discovery on
    // too: without it no device goes to Home Assistant. After a send it stays off for the server's gap (10 s), in
    // which the server refuses another round.
    const canResend = () => !!(cfg?.enabled && cfg?.ha_discovery?.enabled);
    const resendOut = h('div', { class: 'si-test', 'aria-live': 'polite' });
    const resendBtn = ro ? null : h('button', {
      class: 'btn', type: 'button', disabled: !canResend(), onclick: async () => {
        resendBtn.disabled = true;
        let hold = 0;
        try {
          await ctx.api.post('settings/mqtt/rediscover');
          if (!ctx.alive()) return;
          hold = 10_000;
          replace(resendOut, h('p', { class: 'si-test-line ok' }, icon('check', 'ico--sm'), ' Sent: every car’s device and values are on their way to Home Assistant again.'));
        } catch (e) {
          if (e.name !== 'AbortError') replace(resendOut, h('p', { class: 'si-test-line warn' }, icon('warn', 'ico--sm'), ' ', errText(e)));
        } finally {
          if (hold) setTimeout(() => { if (ctx.alive()) resendBtn.disabled = !canResend(); }, hold);
          else resendBtn.disabled = !canResend();
        }
      },
    }, icon('home', 'ico--sm'), 'Send to Home Assistant again');
    const d = pv?.device;
    const ents = pv?.ha_entities || [];
    const node = nodeOf();
    const socId = (() => { const e = ents.find((x) => x.state_topic.endsWith('/soc')); return e ? eidOf(e) : entityId('sensor', node, 'soc'); })();
    const publishedKeys = new Set((pv?.messages || []).filter((m) => m.payload !== '').map((m) => m.topic.split('/').pop()).filter((k) => k !== 'status' && !['latitude', 'longitude'].includes(k)));
    const withEntity = new Set(ents.map((e) => e.state_topic.split('/').pop()));
    const missing = [...publishedKeys].filter((k) => !withEntity.has(k));
    replace(haSlot,
      h('div', { class: 'si-two' },
        h('div', null,
          setting('Discovery', 'On: each car appears in Home Assistant by itself, with every sensor, and no YAML to write. Needs publishing on.', [onSw.el, ro ? h('p', { class: 'setting-note' }, 'An admin who sees every car changes this.') : null], 'ha.discovery.enable'),
          setting('Prefix', 'Where the discovery messages go.', prefixF.el, 'ha.discovery.prefix'),
          setting('Device link', 'Optional.', urlF.el, 'ha.discovery.url'),
          resendBtn ? setting('Send again', 'When Home Assistant lost the devices (a broker that keeps no saved messages restarted, or devices deleted there): every car’s device and values go out again now, with no restart. Needs publishing and discovery on.', [resendBtn, resendOut]) : null,
          h('div', { class: 'si-rules si-rules--one' },
            h('div', { class: 'si-rule', cover: 'ha.discovery.removed-car-cleanup' }, h('h3', null, 'A car deleted or renamed'), h('p', null, 'Deleting a car (or taking it off publishing) removes its device and every entity from Home Assistant at once. A rename re-sends the device at once with the new name; entity ids stay put.')),
            h('div', { class: 'si-rule', cover: 'ha.discovery.disabled-cleanup' }, h('h3', null, 'Discovery turned off'), h('p', null, 'Every car’s device and entities are removed from Home Assistant the moment you save, not at the next restart. The plain topics stay.')),
            h('div', { class: 'si-rule', cover: ['ha.discovery.cleanup-policy', 'ha.discovery.limits-note'] }, h('h3', null, 'How clean-up works'), h('p', null, 'Nothing is remembered: on every such change, and again at each start, removals are sent for whatever should not be there. A clean-up cut short is simply sent again. A changed prefix sends removals under the old prefix first, so nothing is left behind there.')))),
        h('div', null,
          h('div', { class: 'si-device', cover: ['ha.discovery.device-payload', 'ha.device.identity'] },
            h('h3', null, 'The device Home Assistant gets'),
            kv([['Name', d?.name || pv?.name || '—', { icon: 'car' }], ['Maker', 'Tesla', { icon: 'info' }], ['Model', d?.model || '—', { icon: 'chip' }], ['Identifier', code(node), { icon: 'pin' }],
              ['Link', d?.configuration_url ? code(d.configuration_url) : ha.url ? code(`${ha.url.replace(/\/$/, '')}/cars/${carId}`) : h('span', { class: 'faint' }, 'none'), { icon: 'ext' }], ['Entities', `${ents.length}`, { icon: 'signals' }]]),
            h('p', { class: 'setting-note' }, 'One device per car, holding all of its entities. Two servers with different topic prefixes on one broker never share a device.')),
          h('div', { class: 'si-rule', cover: 'ha.entity.id-scheme' }, h('h3', null, 'Entity ids'),
            h('p', null, 'Each entity’s hidden unique id is the identifier and the value: ', code(`${node}_soc`), '. Sentry Mate asks Home Assistant for a visible id made the same way, never from a name: ', code(socId), '. A rename leaves it alone, several cars never clash, and ids stay the same across versions.'),
            h('p', { class: 'setting-note' }, 'Set up before this version? Home Assistant keeps the ids it made then, from the device’s and the entity’s names; find them in Settings > Devices and services > Entities.')),
          h('div', { class: ['si-rule', missing.length ? 'si-rule--warn' : null], cover: 'ha.discovery.coverage-gap' }, h('h3', null, 'An entity for every value'),
            h('p', null, ents.length ? (missing.length ? `${withEntity.size} of the ${publishedKeys.size} values published for this car have an entity; missing: ${missing.join(', ')}.` : `All ${publishedKeys.size} values published for this car have an entity (position values through the device tracker).`) : 'Discovery is off, so Home Assistant gets no entities; the topics are still published.'),
            h('p', { class: 'setting-note' }, 'The rule: every value topic gets an entity. A value is only missing in Home Assistant when it is missing from MQTT too.')))));
  }
  const haPanel = panel({ title: 'Home Assistant discovery', icon: 'home', id: 'si-ha' }, setupSlot, haSlot);

  /* ---------- Home Assistant entities */
  const entSlot = h('div', { class: 'si-ents' });
  function paintEntities() {
    const ents = pv?.ha_entities || [];
    const groups = dataTable(ctx, {
      title: 'What Home Assistant gets', icon: 'home', rows: ENTITY_GROUPS, firstRows: 15, csvName: 'home-assistant-entity-groups', label: 'Home Assistant entity groups',
      note: 'Read-only entities, one per published value. A group needing a new CAN signal shows up as soon as Sentry Mate decodes it.',
      columns: [
        { key: 'what', label: 'Group', sort: true, render: (r) => h('span', { cover: r.cid }, h('b', null, r.what)) },
        { key: 'gives', label: 'Entities', cls: 'si-wrap' },
        { key: 'topics', label: 'From topics', cls: 'si-wrap', render: (r) => (r.topics ? h('span', { class: 'mono' }, r.topics) : h('span', { class: 'faint' }, '—')) },
        { key: 'status', label: 'Status', sort: true, value: (r) => STATUS_ORDER.indexOf(r.status), render: (r) => statusTag(r.status, r.inputs || undefined), csv: (r) => statusWord(r.status, r.inputs || undefined) },
        { key: 'why', label: 'Notes', cls: 'si-wrap' },
      ],
    });
    const list = dataTable(ctx, {
      title: `Entities for ${pv?.name || 'this car'}`, icon: 'signals', rows: ents, firstRows: 15, csvName: `home-assistant-entities-${carId || 'none'}`, label: 'Home Assistant entities',
      empty: () => emptyState({ icon: 'home', title: 'No entities', text: cfg && !cfg.ha_discovery.enabled ? 'Discovery is off. Turn it on above and every entity listed here goes to Home Assistant.' : 'There is no car to preview yet.' }),
      note: 'Exactly what discovery sends now: units are the server units, named to Home Assistant so it never mixes them up.',
      sort: { key: 'name', dir: 'asc' },
      columns: [
        { key: 'name', label: 'Name', sort: true, render: (r) => h('b', null, r.name) },
        { key: 'entity_id', label: 'Entity id', sort: true, value: (r) => eidOf(r), render: (r) => codeLong(eidOf(r)), csv: (r) => eidOf(r) },
        { key: 'id', label: 'Unique id', sort: true, render: (r) => codeLong(r.id) },
        { key: 'unit', label: 'Unit', render: (r) => r.unit || h('span', { class: 'faint' }, '—') },
        { key: 'device_class', label: 'Kind', sort: true, render: (r) => r.device_class || h('span', { class: 'faint' }, '—') },
        { key: 'state_topic', label: 'State topic', render: (r) => codeLong(r.state_topic) },
        { key: 'config_topic', label: 'Discovery topic', render: (r) => codeLong(r.config_topic) },
      ],
    });
    replace(entSlot, groups.el, list.el, cards(ents));
  }
  // the cards use the entity ids Sentry Mate asks Home Assistant for (the preview's), not ids guessed from names
  function cards(ents) {
    const eid = (key) => {
      const e = ents.find((x) => x.state_topic.endsWith(`/${key}`));
      return e ? eidOf(e) : null;
    };
    const glance = ['soc', 'state', 'charging', 'plugged_in', 'gear', 'speed', 'range', 'sentry_mode', 'doors_open', 'inside_temp', 'updated'].map((k) => eid(k)).filter(Boolean);
    const all = ents.filter((e) => !['event', 'device_tracker'].includes(haDomainOf(e.config_topic))).map(eidOf);
    const tracker = ents.find((e) => haDomainOf(e.config_topic) === 'device_tracker');
    const yGlance = ['type: glance', `title: ${pv?.name || 'Car'}`, 'entities:', ...glance.map((x) => `  - ${x}`)].join('\n');
    const yMap = tracker ? ['type: map', 'dark_mode: true', 'hours_to_show: 24', 'entities:', `  - ${eidOf(tracker)}`].join('\n') : '';
    const yList = ['type: entities', `title: ${pv?.name || 'Car'}`, 'entities:', ...all.map((x) => `  - ${x}`), ...(tracker ? ['  - entity: proximity.home', '    name: Distance to home'] : [])].join('\n');
    const card = (titleText, text, yaml, cid, missingText) => h('div', { class: 'si-card', cover: cid },
      h('div', { class: 'si-card-head' }, h('h3', null, titleText), yaml ? copyButton(() => yaml) : null),
      h('p', { class: 'setting-note' }, text),
      yaml ? h('pre', { class: 'si-pre' }, yaml) : h('p', { class: 'si-pre si-pre--empty' }, missingText));
    return h('div', { class: 'si-cards-wrap' },
      h('h3', { class: 'si-h3' }, 'Dashboard cards to paste'),
      h('p', { class: 'note', 'data-ids-hint': '' }, 'Made from the entities above, for a Home Assistant dashboard (Edit dashboard, Add card, Manual), with the exact entity ids Sentry Mate asks Home Assistant for. Set up before this version? Home Assistant kept the ids it made then, from the names: look yours up in Settings > Devices and services > Entities and change them here, as for an entity you renamed there.'),
      h('div', { class: 'si-cards' },
        card('At a glance', 'The facts checked most, including plugged in, Sentry mode and doors; windows and lock are not on CAN.', ents.length ? yGlance : '', 'ha.lovelace.glance', 'Turn discovery on to get this card.'),
        card('Map', 'Where the car is, on Home Assistant’s map.', yMap, 'ha.lovelace.map', 'Needs location publishing on (Topics and rules above).'),
        card('Everything', 'One list of every entity, and the distance to home when the position is published.', ents.length ? yList : '', ['ha.lovelace.entity-list'], 'Turn discovery on to get this card.')),
      h('p', { class: 'note', cover: 'ha.proximity' }, icon('info', 'ico--sm'), ' Distance to home and the direction of travel come from Home Assistant’s own Proximity helper (Settings, Devices and services, Helpers), with the car’s device tracker as the tracked device. It needs location publishing on, and knows of an arrival about 75 s late.'));
  }
  const entitiesPanel = h('section', { class: 'si-section', id: 'si-entities', 'aria-label': 'Home Assistant entities' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('home'), 'Home Assistant entities')), entSlot);

  /* ---------- Events for automations */
  const eventsSlot = h('div', { class: 'si-events-list' });
  let eventsTable = null;
  function paintEvents() {
    if (!carId) { eventsTable = null; replace(eventsSlot, emptyState({ icon: 'clock', title: 'No car yet', text: 'Events appear here once a car has uploaded logs.' })); return; }
    eventsTable = dataTable(ctx, {
      title: 'Recent events', icon: 'clock', path: `cars/${enc(carId)}/events`, params: eventParams(), csvName: `events-${carId}`, label: 'Recent events', limit: 12, box: true, autoMore: true,
      note: 'The last 30 days, newest first, exactly as a subscriber to the event topic got them (positions only with location publishing on).',
      empty: () => emptyState({ icon: 'clock', title: 'No events in the last 30 days', text: 'This car did not drive, charge or change software in that time.' }),
      columns: [
        { key: 'at_ms', label: 'When', render: (r) => h('span', { class: 'nowrap' }, dateTime(r.at_ms, ctx.tz)) },
        { key: 'type', label: 'Event', render: (r) => code(r.type) },
        { key: 'payload', label: 'Payload', cls: 'si-wrap', render: (r) => payloadFold(r.payload), csv: (r) => JSON.stringify(r.payload ?? {}) },
      ],
    });
    replace(eventsSlot, eventsTable.el);
  }
  const eventParams = () => { const now = ctx.api.now(); return { from_ms: now - 30 * DAY, to_ms: now + 60_000, types: EVENT_TYPES.join(',') }; };
  const payloadFold = (p) => {
    const parts = Object.entries(p || {}).filter(([k]) => !['event_type', 'car', 'units'].includes(k))
      .map(([k, v]) => `${k}: ${v == null ? '—' : typeof v === 'object' ? JSON.stringify(v) : v}`);
    if (parts.length <= 4) return h('span', { class: 'mono si-json' }, parts.join(' · '));
    return h('details', { class: 'si-fold' }, h('summary', { class: 'mono si-json' }, parts.slice(0, 4).join(' · '), h('span', { class: 'faint' }, ` +${parts.length - 4} more`)),
      h('span', { class: 'mono si-json' }, parts.slice(4).join(' · ')));
  };

  const recipe = (titleText, cid, uses, text, s) => h('div', { class: 'si-card', cover: cid },
    h('div', { class: 'si-card-head' }, h('h3', null, titleText), statusTag(s)),
    h('p', null, text), h('p', { class: 'setting-note' }, 'Uses ', uses.map((u, i) => [i ? ', ' : '', code(u)]), '.'));
  const eventTopicSlot = h('span');
  const paintEventTopic = () => replace(eventTopicSlot, code(`${ns()}/cars/${carId || 'c1'}/event`));
  paintEventTopic();
  function eventsBody() {
    return [
      h('div', { class: 'si-two' },
        h('div', { cover: 'nr.overview' },
          h('p', null, 'Automations should react to what happened, not to a value changing. Sentry Mate sends one message per event on ', eventTopicSlot, '. It is never retained, so a restart of the server, the broker or Home Assistant never sends an old event again. Home Assistant gets them as one event entity per car, and shows its last event again when the entity comes back; an automation skips that with not_from unavailable, as the one below does.'),
          h('p', { class: 'setting-note' }, 'Any tool that reads MQTT can use them: Home Assistant, Node-RED, a script. Sentry Mate only publishes; it never takes commands, and nothing here can control the car.'),
          h('div', { class: 'tbl-scroll' }, h('table', { class: 'tbl si-evt-types', 'aria-label': 'Event types' },
            h('thead', null, h('tr', null, h('th', { scope: 'col' }, 'Event'), h('th', { scope: 'col' }, 'When'), h('th', { scope: 'col' }, 'Carries'))),
            h('tbody', null, EVENTS.map(([t, w, c2]) => h('tr', null, h('td', null, code(t)), h('td', null, w), h('td', { class: 'si-wrap' }, c2))))))),
        eventsSlot),
      h('h3', { class: 'si-h3' }, 'Ideas that work with these'),
      h('p', { class: 'note' }, icon('clock', 'ico--sm'), ' Values reach Sentry Mate about 75 s after the car sent them (one-minute logs and the upload). Fine for reminders and logging, too late to open a door as the car pulls up.'),
      h('div', { class: 'si-cards' },
        recipe('Garage door', 'ha.automation.garage', ['drive_ended', 'end_place'], 'Close the garage door, or log the arrival, when a drive ends at your home place. Opening it on arrival is better left to the car’s own HomeLink: values here are about 75 s late.', 'published'),
        recipe('Left open', 'ha.automation.left-open', ['doors_open', 'trunk_open', 'frunk_open'], 'Remind after five minutes with a door, the trunk or the frunk open, and every five minutes after. The 75 s delay does not matter at that pace. Windows are not on CAN.', 'published'),
        recipe('Stop the reminder', 'ha.automation.left-open-cancel', ['doors_open', 'trunk_open', 'frunk_open'], 'End the repeat as soon as everything reads closed again.', 'published'),
        recipe('Plug in tonight', 'ha.automation.plug-in-reminder', ['plugged_in', 'soc', 'range'], 'An evening reminder when the car is home and not plugged in, with its battery and range.', 'published'),
        recipe('State changed', 'nr.notify.state-change', ['drive_started', 'drive_ended', 'state'], 'A message when a drive starts or ends; drive_ended carries the whole drive, so the message can say how far and how efficient.', 'published'),
        recipe('Someone got in', 'nr.notify.driver-present', ['user_present'], 'A message when someone is seen in the car. The event and the user_present topic both say so.', 'published'),
        recipe('Time to full', 'nr.notify.time-to-full', ['time_to_full', 'charge_power', 'soc'], 'A progress message while charging.', 'published'),
        recipe('Arrived, left', 'nr.notify.geofence', ['place', 'start_place', 'end_place'], 'A message when the car leaves one saved place or arrives at another: the place topic changes, and drive events name both ends.', 'published')),
    ];
  }
  const eventsPanel = panel({ title: 'Events for automations', icon: 'pulse', id: 'si-events' });

  /* ---------- API access */
  const apiPanel = panel({ title: 'API access', icon: 'server', id: 'si-api' },
    h('div', { class: 'si-rules' },
      h('div', { class: 'si-rule', cover: 'faq.public-api' }, h('h3', null, 'What you can build on'),
        h('p', null, 'Two things are supported and kept stable: the MQTT topics on this page, and the read API under ', code(`${location.origin}/api/v1/`), '. Both interface packs of this app are built on that same API. The storage behind them is sealed and private, so never read it directly.')),
      h('div', { class: 'si-rule', cover: 'projects.teslamateapi' }, h('h3', null, 'A JSON API, built in'),
        h('p', null, 'Cars, live values, drives, charges, positions, places and every report, as JSON or CSV, versioned. For example ', code('GET /api/v1/cars'), ' lists the cars you may see with their live state, and ', code('GET /api/v1/cars/<id>/drives'), ' their drives.')),
      h('div', { class: 'si-rule' }, h('h3', null, 'Who sees what'),
        h('p', null, 'The API signs in like this app and answers for that account only: a watch account sees just its own cars, and a hidden car looks the same as no car. Make an account per app or person in ', h('a', { class: 'link', href: buildUrl('settings-server') }, 'Server and access'), '.')),
      h('div', { class: 'si-rule', cover: 'projects.custom-dashboards' }, h('h3', null, 'More analysis, already here'),
        h('p', null, 'Costs, battery health and range over time, charging by place and kind, and every gap in the record are pages of this app: ', h('a', { class: 'link', href: buildUrl('statistics') }, 'Statistics'), ', ', h('a', { class: 'link', href: carId ? buildUrl('battery', { car: carId }) : buildUrl('fleet') }, 'Battery'), ', ', h('a', { class: 'link', href: buildUrl('charges') }, 'Charges'), '. Each table and chart downloads as CSV for your own.')),
      h('div', { class: 'si-rule', cover: 'projects.matedroid' }, h('h3', null, 'On a phone'),
        h('p', null, 'This app works in a phone’s browser and can be installed to the home screen. A phone app of your own can use the same API.'))));

  /* ---------- Network use */
  const netSlot = h('div');
  const PURPOSE = {
    geocoding: ['Address lookup', 'Only when an admin turns online addresses on; positions are rounded first.', 'settings-maps'],
    tiles: ['Map pictures', 'Asked by each viewer’s browser when online tiles are on: the chosen map (the OpenStreetMap street map by default), its place names and roads, and the maps people may switch to.', 'settings-maps'],
    geonames_download: ['Place-name download', 'Downloaded by itself once a car is added, when missing: the offline town list from GeoNames, through the proxy if one is set.', 'settings-maps'],
    mqtt: ['MQTT broker', 'Only while publishing is on (this page).', null],
    tesla: ['Tesla API', 'Only while a Tesla account is added and not paused: sign-in, the Owner API and its live stream (Tesla account, this page).', null],
    teslafi: ['TeslaFi API', 'Only while a TeslaFi token is added and not paused: reads your cars\' data from TeslaFi', null, 'teslafi', 'TeslaFi'],
    teslamate_mqtt: ['Local TeslaMate (MQTT)', 'Only while a local TeslaMate is added and not paused: subscribes to its topics, never publishes', null, 'teslamate', 'Local TeslaMate'],
    teslamate_db: ['Local TeslaMate (database)', 'Only while its database catch-up is on: reads what MQTT missed', null, 'teslamate', 'Local TeslaMate'],
    wall_connector: ['Wall Connector (local network, plain HTTP)', 'Only while a Wall Connector is added and not paused: four GET reads of its own local API, never anything that changes it', null, 'wall-connector', 'Wall Connector'],
    release_check: ['Release check', 'Asks whether a newer Sentry Mate exists, when turned on.', 'settings-server'],
    upload: ['CAN Bridge uploads', 'The car’s CAN Bridge sends its logs here.', null],
    mqtt_broker: ['Built-in MQTT broker (MQTT over TLS on the web port)', 'Only while an admin turned it on: the CAN Bridge app and Sentry USB sign in with their own logins', null, 'mqtt-broker', 'Built-in MQTT broker'],
    web: ['This app and the API', 'Browsers, apps and the API.', null],
  };
  // where a row's connection is changed: its connection's page (an admin who sees every car), else its section here,
  // or another page of Settings
  const CONN_OF = { mqtt: 'mqtt', mqtt_broker: 'mqtt_broker', teslamate_mqtt: 'teslamate_mqtt', teslamate_db: 'teslamate_db' };
  const SECTION_OF = { tesla: ['tesla', 'Tesla account'], mqtt: ['si-broker', 'MQTT broker'] };
  function changeCell(r) {
    const pp = PURPOSE[r.purpose];
    const here = pp?.[3] ? [pp[3], pp[4]] : SECTION_OF[r.purpose];
    if (pages && CONN_OF[r.purpose]) return h('a', { class: 'link', href: buildUrl('settings-integrations', { query: { conn: CONN_OF[r.purpose] } }) }, pp?.[4] || pp?.[0] || r.purpose);
    if (here) return h('a', { class: 'link', href: `${buildUrl('settings-integrations')}#${here[0]}` }, here[1]);
    return pp?.[2] ? h('a', { class: 'link', href: buildUrl(pp[2]) }, 'Settings') : h('span', { class: 'faint' }, '—');
  }
  // every host of a row: the map pictures name each server (the chosen map, its names and roads, the maps people may switch to)
  const hostsOf = (r) => (Array.isArray(r.hosts) && r.hosts.length ? r.hosts : r.host ? [r.host] : []);
  function paintNetwork() {
    if (!net) { replace(netSlot, note(icon('lock', 'ico--sm'), admin ? ' The connection list could not be read.' : ' The list of connections is shown to admins. By default Sentry Mate makes no outbound connection at all.')); return; }
    const rows = [
      ...net.outbound.map((o) => ({ dir: 'Out', ...o, port: null, tls: null })),
      ...net.inbound.map((i) => ({ dir: 'In', purpose: i.purpose, host: null, enabled: i.enabled ?? true, last_used_ms: null, port: i.port, tls: i.tls })),
    ];
    const t = dataTable(ctx, {
      title: 'Every connection', icon: 'globe', rows, csvName: 'network-connections', label: 'Network connections',
      note: `For a firewall: ${net.outbound.filter((o) => o.enabled).length} of ${net.outbound.length} outbound connections are on now; everything off makes no request. Inbound, only the ports below are open.`,
      columns: [
        { key: 'dir', label: 'Way', sort: true, render: (r) => tag(r.dir === 'In' ? 'Inbound' : 'Outbound', r.dir === 'In' ? 'live' : 'plain'), csv: (r) => r.dir },
        { key: 'purpose', label: 'For', sort: true, render: (r) => h('span', null, h('b', null, PURPOSE[r.purpose]?.[0] || r.purpose), h('span', { class: 'si-why' }, PURPOSE[r.purpose]?.[1] || '')), csv: (r) => PURPOSE[r.purpose]?.[0] || r.purpose },
        { key: 'host', label: 'Host or port', render: (r) => (r.port != null ? code(`port ${r.port}${r.tls ? ', TLS' : ''}`) : hostsOf(r).length ? h('span', { class: 'si-hosts' }, hostsOf(r).map((x) => code(x))) : h('span', { class: 'faint' }, 'not set')), csv: (r) => hostsOf(r).join(' ') || (r.port != null ? `port ${r.port}` : '') },
        { key: 'enabled', label: 'State', sort: true, render: (r) => (r.enabled ? pill(r.dir === 'In' ? 'Open' : 'On', { tone: 'live' }) : pill('Off')), csv: (r) => (r.enabled ? 'on' : 'off') },
        { key: 'last_used_ms', label: 'Last used', num: true, sort: true, render: (r) => (r.last_used_ms ? h('span', { class: 'nowrap', title: dateTime(r.last_used_ms, ctx.tz) }, ago(r.last_used_ms)) : h('span', { class: 'faint' }, r.dir === 'In' ? 'always listening' : 'never')), csv: (r) => (r.last_used_ms ? new Date(r.last_used_ms).toISOString() : '') },
        { key: 'change', label: 'Change it', render: changeCell, csv: false },
      ],
    });
    replace(netSlot, t.el);
  }
  const netPanel = h('section', { class: 'si-section', id: 'si-network', 'aria-label': 'Network use', cover: 'faq.network-flows' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('globe'), 'Network use')),
    h('p', { class: 'note' }, 'Sentry Mate needs no Tesla account and no cloud: the car’s CAN Bridge (SMO) uploads to it, and everything else is off until you turn it on. A Tesla account (above) is an optional second input; without one the server never connects to Tesla.'), netSlot);

  /* ---------- Works with */
  const works = (titleText, cid, text, uses) => h('div', { class: 'si-card', cover: cid }, h('h3', null, titleText), h('p', null, text), h('p', { class: 'setting-note' }, 'Uses ', uses));
  const worksPanel = panel({ title: 'Works with', icon: 'share', id: 'si-works' },
    h('p', { class: 'note', cover: 'projects.disclaimer' }, icon('info', 'ico--sm'), ' Other people’s tools, named so you know what fits. Sentry Mate does not make, check or vouch for them. Anything built on the MQTT topics or the API keeps working; anything that reads the storage directly will break.'),
    h('div', { class: 'si-cards' },
      works('Route planners', 'projects.abrp', 'A planner that takes the live battery level plans with the real charge. Sentry Mate never sends to a planner by itself: a small MQTT bridge of yours forwards soc, position, speed and power, if you want that.', [code('soc'), ', ', code('location'), ', ', code('speed'), ', ', code('power'), '; about 75 s behind live.']),
      works('Home Assistant Tesla add-ons', 'projects.ha-tesla', 'Integrations that can read a car’s values from MQTT instead of asking Tesla’s servers can use these topics directly.', [code(`${ns()}/cars/<id>/#`), '.']),
      works('Desk gauges and lights', 'projects.gaussmeter', 'A light or model on the desk whose colour follows the state and whose level follows the battery.', [code('state'), ' and ', code('soc'), '.']),
      works('Smart mirrors and wall screens', 'projects.magic-mirror', 'A status tile on a mirror or wall display, from MQTT or the API.', [code('soc'), ', ', code('range'), ', ', code('state'), ', ', code('updated'), '.']),
      works('Garage door openers', 'projects.geogdo', 'Openers that act on arrival and departure, for several cars, by zone or saved place. Values are about 75 s late: good for closing behind you, late for opening.', [code('location'), ', ', code('place'), ' and drive events.'])));

  /* ---------- MQTT publishing on its connection's page (?conn=mqtt; an admin who sees every car) */
  // the status in its status card; the broker, the cars published; Home Assistant; what is published folded away
  // (its parts stay in the page, folded or not, so a link to one of them lands on it); the broker log in Activity
  let wantPublished = false;
  const publishedParts = h('div', { class: 'cd-part' });
  function mqttSettings() {
    const drawn = drawPublished();
    publishedParts.append(topicsPanel, valuesPanel, entitiesPanel, eventsPanel);
    const go = (sel, label) => h('button', { class: 'btn btn--sm', type: 'button', onclick: goTo(sel) }, label, icon('chev-r', 'ico--sm'));
    return {
      parts: {
        status: statusSlot,
        settings: h('div', { class: 'cd-part' },
          h('p', { class: 'note saving-note' }, icon('check', 'ico--sm'), ' Switches and single fields save at once and a short note confirms it; the broker connection saves with its button. Nothing leaves the server until publishing is on.'),
          brokerPanel, carsPanel),
        ha: haPanel,
        published: publishedParts,
        activity: logSlot,
      },
      titles: { published: 'What is published: topics, values, Home Assistant entities, events', activity: 'the broker log' },
      load: () => drawn,
      // "What is published" starts open only for the old link that asked for it (#si-values, ...): once, so the next
      // opening of this page (a row, Back) starts with it closed again
      opens: (part) => { if (part !== 'published') return false; const w = wantPublished; wantPublished = false; return w; },
      // the broker log is read when Activity is first opened, not before
      activityOpened: () => { logWanted = true; paintLog(); },
      fix(row) {
        switch (row?.status_reason) {
          case 'turned_off': return go('#si-enabled', 'Go to Publishing');
          case 'auth_failed': return go('#si-broker input[name="username"]', 'Go to User name');
          case 'pin_mismatch': return go('#si-broker input[name="pin"]', 'Go to the pin');
          case 'no_host': return go('#si-broker input[name="host"]', 'Go to Host');
          case 'unreachable': case 'connection_refused': case 'timeout': case 'tls_failed': case 'invalid_settings': return go('#si-test-btn', 'Go to Test');
          default: return null;
        }
      },
    };
  }

  /* ---------- each connection's settings, on its own page (an admin who sees every car) */
  const kindOf = (id) => { const s = String(id || ''); const i = s.indexOf(':'); return i < 0 ? s : s.slice(0, i); };
  // a connection removed on its own page: the list of connections is read again (old links land by it), and the
  // Overview too, so its row is gone at once when the page goes back to it
  const listsAgain = () => { staleConns(); overview?.refresh?.(); };
  const backFromGone = () => { listsAgain(); closeConn(); };
  const SETTINGS = pages ? {
    tesla: (id) => teslaSection(ctx, { cars: carList, account: id.slice('tesla:'.length), onGone: backFromGone }),
    teslafi: (id) => teslafiSection(ctx, { cars: carList, account: id.slice('teslafi:'.length), onGone: backFromGone }),
    // the local TeslaMate removed: its page stays (the steps to add it again), the lists read again (its rows, not set up)
    teslamate_mqtt: () => teslamateSection(ctx, { cars: carList, part: 'mqtt', onRemoved: listsAgain }),
    teslamate_db: () => teslamateSection(ctx, { cars: carList, part: 'database', onRemoved: listsAgain }),
    wall_connector: (id) => wallConnectorSection(ctx, { cars: carList, id: id.slice('wall_connector:'.length), onGone: backFromGone }),
    mqtt_broker: () => brokerSection(ctx, { cars: carList, onGone: backFromGone }),
    mqtt: () => mqttSettings(),
  } : {};
  // adding one, on a page of its own (?add=<kind>): its add form, then its connection's page once it is added
  const ADD = pages ? {
    tesla: ['Add a Tesla account', (o) => teslaSection(ctx, { cars: carList, add: true, ...o })],
    teslafi: ['Add a TeslaFi token', (o) => teslafiSection(ctx, { cars: carList, add: true, ...o })],
    wall_connector: ['Add a Wall Connector', (o) => wallConnectorSection(ctx, { cars: carList, add: true, ...o })],
    mqtt_broker: ['Turn on the built-in MQTT broker', (o) => brokerSection(ctx, { cars: carList, add: true, ...o })],
  } : {};
  function addView(kind) {
    const [title, make] = ADD[kind];
    // (a connection of its kind alone, the built-in MQTT broker, is added with no id: its page is the kind)
    const sec = make({ onAdded: (id) => { staleConns(); openConn(id == null ? kind : `${kind}:${id}`, { push: false }); } });
    const p = sec.parts;
    const el = h('div', { class: 'cd-wrap cd-wrap--own', dataset: { kind: `add-${kind}` } },
      h('div', { class: 'cd-head' },
        h('a', { class: 'back cd-back', href: buildUrl('settings-integrations', { query: { tab: 'details' } }), onclick: (e) => { e.preventDefault(); closeConn('details'); } }, icon('chev-l', 'ico--sm'), 'All settings'),
        h('h2', { class: 'cd-title' }, title)),
      h('section', { class: 'panel panel-pad cd-status', 'aria-label': 'Status' }, p.status),
      h('section', { class: 'cd-config', 'aria-label': 'Settings' }, p.settings),
      p.shared ? h('details', { class: 'cd-fold cd-shared' }, h('summary', null, icon('settings', 'ico--sm'), h('span', null, sec.titles?.shared || 'For every one')), p.shared) : null);
    return { el, load: () => sec.load(), destroy() {} };
  }

  /* ---------- All settings for an admin who sees every car: a short list, then what is no connection */
  const GROUPS = [
    ['tesla', 'Tesla accounts', 'car', (c) => c.kind === 'tesla', 'tesla', 'Add a Tesla account', 'Reads the cars of a Tesla account from Tesla\'s Owner API, as a second live input beside SMO.'],
    ['teslafi', 'TeslaFi accounts', 'globe', (c) => c.kind === 'teslafi', 'teslafi', 'Add a TeslaFi token', 'Reads TeslaFi\'s own polls of a car with your TeslaFi token.'],
    ['si-list-teslamate', 'Local TeslaMate', 'share', (c) => c.kind === 'teslamate_mqtt' || c.kind === 'teslamate_db', null, null, 'Your own TeslaMate on your network: its MQTT topics, and optionally its database to catch up. One page holds both.'],
    ['wall-connector', 'Wall Connectors', 'plug', (c) => c.kind === 'wall_connector', 'wall_connector', 'Add a Wall Connector', 'A Tesla Wall Connector (Gen 3) read over its own local API: the energy from the wall.'],
    ['si-list-mqtt', 'MQTT publishing and Home Assistant', 'share', (c) => c.kind === 'mqtt', null, null, 'Sends the cars\' values to your MQTT broker, and Home Assistant discovery. What is published is on its page.'],
    ['si-list-mqtt-broker', 'Built-in MQTT broker', 'server', (c) => c.kind === 'mqtt_broker', 'mqtt_broker', 'Turn on the built-in MQTT broker', 'An MQTT broker inside Sentry Mate, over TLS on the web port: for the CAN Bridge app and Sentry USB when you have no broker of your own.'],
  ];
  const plainClick = (e) => e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
  // a connection: its link (to its page; Remove is there)
  const listRow = (c) => h('a', {
    class: 'si-list-row', href: buildUrl('settings-integrations', { query: { conn: c.id } }), dataset: { conn: c.id },
    onclick: (e) => { if (plainClick(e)) { e.preventDefault(); openConn(c.id); } },
  }, h('span', { class: 'co-light', 'aria-hidden': 'true', dataset: { status: c.status } }),
  h('span', { class: 'si-list-name' }, h('b', null, c.label), h('span', { class: 'faint' }, rowWords(c))),
  icon('chev-r', 'ico--sm'));
  // (a row built from its kind's own read, the overview unread, has no state)
  const rowWords = (c) => (c.status ? `${CONN_STATUS[c.status]?.[0] || c.status} · ${reasonText(c)}` : 'Its state is on its page');
  const addLink = (kind, label) => h('a', {
    class: 'btn btn--sm', href: buildUrl('settings-integrations', { query: { add: kind } }), dataset: { add: kind },
    onclick: (e) => { if (plainClick(e)) { e.preventDefault(); openAdd(kind); } },
  }, icon('plus', 'ico--sm'), label);
  const listSlot = h('div', { class: 'si-list-rows' });
  // what the list shows: painted again only when it changes (the Overview's live data comes every few seconds)
  let listShown = null;
  function paintList() {
    const rows = conns?.connections || [];
    const shown = !conns ? '' : JSON.stringify([!!conns.fallback, conns.unread || [], rows.map((c) => [c.id, c.label, rowWords(c)])]);
    if (shown === listShown) return;
    listShown = shown;
    const unread = (pick) => (conns?.unread || []).some((kind) => pick({ kind }));
    replace(listSlot, !conns ? note(icon('warn', 'ico--sm'), ' The connections could not be read: the Overview may say more.') : [
      conns.fallback ? note(icon('warn', 'ico--sm'), ' The connections\' states could not be read (the Overview may say more): each one\'s page still opens, with its state.') : null,
      ...GROUPS.map(([gid, title, ic, pick, addKind, addLabel, what]) => {
        const mine = rows.filter(pick);
        return h('div', { class: 'si-list-group', id: gid },
          // (the built-in MQTT broker is one: turned on once, then its row)
          h('div', { class: 'si-list-head' }, h('h3', null, icon(ic, 'ico--sm'), title), addKind && !(addKind === 'mqtt_broker' && mine.length) ? addLink(addKind, addLabel) : null),
          h('p', { class: 'setting-note' }, what),
          mine.length ? h('div', { class: 'si-list-items' }, mine.map(listRow))
            : h('p', { class: 'faint si-list-none' }, unread(pick) ? 'Could not be read: try again in a moment.' : 'None added.'));
      })]);
  }
  const listPanel = pages ? panel({ title: 'Integrations', icon: 'settings', id: 'si-list', cls: 'si-list' },
    h('p', { class: 'note' }, 'Each connection\'s settings are on its own page, with its state: open one to change it, test it, pause it or remove it. The history it already stored stays.'), listSlot) : null;
  // the connections, read again (one read at a time, asked of the server now: never a kept or prefetched answer);
  // when the overview cannot be read, from each kind's own reads
  let connsReading = null;
  // live events taken so far (a read that began before one is older than it), and the newest that came during a read
  let applied = 0, held = null;
  const takeConns = (d, at) => { conns = d; connsAt = at; paintList(); };
  function refreshConns() {
    if (!pages) return Promise.resolve();
    connsReading ||= (async () => {
      const began = applied;
      let d = null;
      try {
        d = await ctx.api.get('integrations/overview', null, { fresh: true }).catch((e) => (e?.name === 'AbortError' ? Promise.reject(e) : null));
        // (a list with its states that the live stream keeps up to date stays when only this read failed)
        const kept = connsAt && conns && !conns.fallback && overview?.live;
        if (!d && !kept && ctx.alive()) d = await connsFromKinds(ctx);
      } finally {
        // a live event that came during the read is newer than the read's start: it is kept, and the read is never
        // put over it (as follow() does); it is taken too when the read failed
        const ev = held;
        held = null;
        if (ctx.alive()) {
          if (began !== applied && ev) takeConns(ev.d, ev.at);
          else if (d) takeConns(d, Date.now());
        }
      }
    })().catch(() => {}).finally(() => { connsReading = null; });
    return connsReading;
  }
  // a connection was added or removed: what was read is stale; read it again now
  function staleConns() { connsAt = 0; refreshConns(); }
  // the Overview's live data (the same read, kept up to date): the list and old links follow it (during a read the
  // newest is held, and taken when the read ends)
  function onOverview(d) {
    if (!pages || !d) return;
    applied++;
    if (connsReading) { held = { d, at: Date.now() }; return; }
    takeConns(d, Date.now());
  }
  function loadList() { return refreshConns(); }

  /* ---------- put it together: for admins, the Overview and All settings tabs */
  const stack = pages
    ? [listPanel, apiPanel, deck.el, netPanel, worksPanel]
    : [h('p', { class: 'note saving-note' }, icon('check', 'ico--sm'), ' Switches and single fields save at once and a short note confirms it; the broker connection saves with its button. Nothing leaves the server until publishing is on.'),
      tesla.el, teslafi.el, teslamate.el, wallConnector.el, brokerPanel, carsPanel, topicsPanel, valuesPanel, haPanel, entitiesPanel, eventsPanel, apiPanel, deck.el, netPanel, worksPanel];
  // the whole stack of sections (an admin of some cars, a non-admin) is long: a row of links to each section over it
  const jumps = [['tesla', 'Tesla account'], ['teslafi', 'TeslaFi'], ['teslamate', 'Local TeslaMate'], ['wall-connector', 'Wall Connector'], ['si-broker', 'Broker'], ...(cfg ? [['si-cars', 'Cars published']] : []), ['si-topics', 'Topics'], ['si-values', 'Values'], ['si-ha', 'Home Assistant'], ['si-events', 'Events'], ['si-api', 'API'], ['stream-deck', 'Stream Deck'], ['si-network', 'Network'], ['si-works', 'Works with']];
  const jumpNav = pages ? null : h('nav', { class: 'si-jump', 'aria-label': 'Sections of this page' },
    jumps.map(([target, label]) => h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => document.getElementById(target)?.scrollIntoView({ behavior: 'smooth', block: 'start' }) }, label)));
  const details = h('div', { class: 'si-tabpanel', id: 'si-details', role: admin ? 'tabpanel' : null, 'aria-labelledby': admin ? 'si-tab-details' : null, tabindex: admin ? '-1' : null },
    jumpNav, h('div', { class: 'si-stack' }, stack));
  const TABS = ['overview', 'details'];
  const tabOfQuery = (q) => (TABS.includes(q) ? q : 'overview');
  // where a link to a section lands: its own id, or the name the API gives it (#mqtt is the broker)
  const ALIAS = { mqtt: 'si-broker', broker: 'si-broker', network: 'si-network', overview: 'si-overview' };
  const targetOf = (hash) => {
    if (!hash) return null;
    return ctx.view.querySelector(`#${CSS.escape(ALIAS[hash] || hash)}`);
  };
  let overview = null, tabs = null, tabBtns = null, overviewPanel = null, tab = 'details';
  // one connection's own page, opened from a row of the Overview (?conn=<id>), or the page to add one (?add=<kind>)
  let conn = null;
  // what came in on a connection is only for an admin who sees every car (it may be about any car); an admin of some
  // cars has the CAN Bridge's own view (its car's logs) of their own cars only (another car's bridge opens no view: the
  // car answers 404 to them, which would fail the whole page)
  const everyCar = admin && ctx.me?.cars === 'all';
  const viewable = (id) => everyCar || (String(id).startsWith('smo:') && Array.isArray(ctx.me?.cars) && ctx.me.cars.includes(String(id).slice(4)));
  const connPanel = admin ? h('div', { class: 'si-tabpanel si-conn', id: 'si-conn', hidden: true }) : null;
  // on a connection's own page the page head says only "Integrations": MQTT publishing's state and the page's purpose
  // would read as that connection's (they are on MQTT publishing's own page, and on the tabs)
  const pageWide = (on) => {
    headSlot.hidden = !on;
    const purpose = ctx.view.querySelector('.page-head .page-purpose');
    if (purpose) purpose.hidden = !on;
  };
  function place(view) {
    replace(connPanel, view.el);
    connPanel.hidden = false;
    tabs.hidden = true;
    overviewPanel.hidden = true;
    details.hidden = true;
    pageWide(false);
  }
  function showConn(id, key = null) {
    if (conn?.id === id) return conn.view.load();
    conn?.view.destroy();
    conn = null;
    if (!admin || !id || !viewable(id)) {
      if (connPanel) { connPanel.hidden = true; replace(connPanel); }
      if (tabs) tabs.hidden = false;
      pageWide(true);
      return null;
    }
    const make = SETTINGS[kindOf(id)];
    const view = connectionView(ctx, id, { key, onBack: () => closeConn(), settings: make ? make(id) : null });
    conn = { id, view };
    place(view);
    return view.load();
  }
  function showAdd(kind) {
    const id = `add:${kind}`;
    if (conn?.id === id) return conn.view.load();
    conn?.view.destroy();
    conn = null;
    if (!ADD[kind]) return showConn(null);
    const view = addView(kind);
    conn = { id, view };
    place(view);
    return view.load();
  }
  function openConn(id, { push = true } = {}) {
    ctx.setQuery({ conn: id, key: null, tab: null, add: null }, { push });
    showConn(id);
    window.scrollTo(0, 0);
  }
  function openAdd(kind) {
    ctx.setQuery({ add: kind, conn: null, key: null, tab: null }, { push: true });
    showAdd(kind);
    window.scrollTo(0, 0);
  }
  function closeConn(to = 'overview') {
    ctx.setQuery({ conn: null, key: null, add: null, tab: to === 'overview' ? null : to }, { push: true });
    showConn(null);
    showTab(to);
    if (to === 'details') loadList();
  }
  ctx.onCleanup(() => conn?.view.destroy());
  function scrollToEl(el) {
    const bar = document.querySelector('.topbar')?.getBoundingClientRect().height || 0;
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
    window.scrollTo(0, Math.max(0, el.getBoundingClientRect().top + window.scrollY - bar - rem));
  }
  function showTab(next) {
    tab = next;
    if (!tabs) return;
    for (const [v, b] of Object.entries(tabBtns)) { b.setAttribute('aria-selected', String(v === next)); b.tabIndex = v === next ? 0 : -1; }
    overviewPanel.hidden = next !== 'overview' || !!conn;
    details.hidden = next !== 'details' || !!conn;
  }
  // the tab that holds an element of the page (none: outside the tabs)
  const tabOf = (el) => (!el || !admin ? null : overviewPanel.contains(el) ? 'overview' : details.contains(el) ? 'details' : null);
  // a tab chosen here: in the address (replace; a row's link pushes, so Back returns to the overview)
  function openTab(next, { push = false, target = null } = {}) {
    if (conn) showConn(null);
    showTab(next);
    ctx.setQuery({ tab: next === 'overview' ? null : next, conn: null, key: null, add: null }, { push });
    if (next === 'details' && pages) loadList();
    if (target) {
      const el = targetOf(target);
      setHash(target);
      if (el) requestAnimationFrame(() => scrollToEl(el));
    }
  }
  const setHash = (target) => { try { history.replaceState(history.state, '', `${location.pathname}${location.search}${target ? `#${encodeURIComponent(target)}` : ''}`); } catch { /* the address stays */ } };
  const hashNow = () => { try { return decodeURIComponent(location.hash.slice(1) || ''); } catch { return ''; } };

  // Old links to a section (the server's `link` and notices' `fix_link`, other pages' links, bookmarks): where each
  // lands for an admin who sees every car. null: a section this page still has as it is (or none).
  const rowsOf = (pred) => (conns?.connections || []).filter(pred);
  // the old links that land by the list of connections: it is read again first when it is older than a few seconds
  // (or a read is under way: a connection was just added or removed)
  const BY_LIST = new Set(['tesla', 'teslafi', 'wall-connector', 'mqtt-broker']);
  const FRESH_MS = 5000;
  const needsRead = (hash) => pages && BY_LIST.has(hash) && (!!connsReading || Date.now() - connsAt > FRESH_MS);
  // `then(res)` with where the link lands: at once when the list is fresh, else once it is read again (and only if the
  // page is still here and the address still carries that link)
  function whenResolved(hash, then) {
    if (!needsRead(hash)) { then(resolveLink(hash)); return; }
    refreshConns().then(() => { if (ctx.alive() && hashNow() === hash) then(resolveLink(hash)); });
  }
  // `from`: the connection the link was followed from (an Overview row's or problem's), when it is known
  function resolveLink(hash, from = null) {
    if (!pages || !hash) return null;
    let m;
    if (hash === 'wall-connector-add') return { add: 'wall_connector' };
    if ((m = /^tesla-(.+)$/.exec(hash))) return { conn: `tesla:${m[1]}` };
    if ((m = /^teslafi-(.+)$/.exec(hash))) return { conn: `teslafi:${m[1]}` };
    if ((m = /^wall-connector-(.+)$/.exec(hash))) return { conn: `wall_connector:${m[1]}` };
    // the connection it was followed from: its page; else one account: its page; none: the page to add one; several:
    // the list, at them
    const one = (kind, add) => {
      const r = rowsOf((c) => c.kind === kind);
      if (from && r.some((c) => c.id === from)) return { conn: from };
      // (that kind could not be read either: the list, at its add link, rather than claim there is none)
      if (!r.length && conns?.unread?.includes(kind)) return { tab: 'details', target: hash };
      return r.length === 1 ? { conn: r[0].id } : r.length ? { tab: 'details', target: hash } : { add };
    };
    switch (hash) {
      case 'tesla': return one('tesla', 'tesla');
      case 'teslafi': return one('teslafi', 'teslafi');
      case 'wall-connector': return one('wall_connector', 'wall_connector');
      case 'mqtt-broker': return one('mqtt_broker', 'mqtt_broker');
      case 'teslamate': case 'teslamate-mqtt': return { conn: 'teslamate_mqtt' };
      case 'teslamate-database': return { conn: 'teslamate_db' };
      case 'mqtt': case 'broker': case 'si-broker': return { conn: 'mqtt' };
      case 'si-cars': case 'si-ha': case 'si-ha-setup': return { conn: 'mqtt', target: hash };
      case 'si-topics': case 'si-values': case 'si-entities': case 'si-events': return { conn: 'mqtt', target: hash, published: true };
      case 'network': return { tab: 'details', target: 'si-network' };
      case 'si-network': case 'si-api': case 'stream-deck': case 'si-works': case 'si-list': case 'si-list-teslamate': case 'si-list-mqtt': case 'si-list-mqtt-broker': return { tab: 'details', target: hash };
      case 'overview': case 'si-overview': return { tab: 'overview' };
      default: return null;
    }
  }
  // go where a resolved link says: `push` a new step of history (a click here), `scroll` to its part now (the router
  // scrolls to it itself on the first draw)
  function goLink(res, { push = true, scroll = true } = {}) {
    if (res.conn) {
      wantPublished = !!res.published;
      if (conn?.id === res.conn && res.published) conn.view.el.querySelector('.cd-published')?.setAttribute('open', '');
      ctx.setQuery({ conn: res.conn, key: null, tab: null, add: null }, { push });
      if (res.target) setHash(res.target);
      showConn(res.conn);
      // (asked for this opening only: a page shown already had it opened above)
      wantPublished = false;
      if (scroll) requestAnimationFrame(() => { const el = res.target && targetOf(res.target); if (el) scrollToEl(el); else window.scrollTo(0, 0); });
      return;
    }
    if (res.add) {
      ctx.setQuery({ add: res.add, conn: null, key: null, tab: null }, { push });
      showAdd(res.add);
      if (scroll) window.scrollTo(0, 0);
      return;
    }
    if (res.tab) {
      if (scroll) { openTab(res.tab, { push, target: res.target || null }); return; }
      if (conn) showConn(null);
      showTab(res.tab);
      ctx.setQuery({ tab: res.tab === 'overview' ? null : res.tab, conn: null, key: null, add: null }, { push });
      if (res.target) setHash(res.target);
    }
  }
  if (admin) {
    const onLocal = (hash, from = null) => {
      const go = (res) => {
        if (res) { goLink(res); return; }
        openTab(hash === 'si-overview' ? 'overview' : tabOf(targetOf(hash)) || 'details', { push: true, target: hash });
      };
      if (!needsRead(hash)) { go(resolveLink(hash, from)); return; }
      refreshConns().then(() => { if (ctx.alive()) go(resolveLink(hash, from)); });
    };
    overview = connectionsOverview(ctx, {
      onLocal, onOpen: (id) => openConn(id), opens: viewable, onData: onOverview,
    });
    overviewPanel = h('div', { class: 'si-tabpanel', id: 'si-overview', role: 'tabpanel', 'aria-labelledby': 'si-tab-overview', tabindex: '-1' }, overview.el);
    const tabBtn = (v, label, ic) => h('button', {
      class: 'seg-btn', type: 'button', role: 'tab', id: `si-tab-${v}`, 'aria-controls': `si-${v}`,
      onclick: () => { if (tab !== v || conn) openTab(v); },
      onkeydown: (e) => {
        if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
        const o = TABS[(TABS.indexOf(v) + (e.key === 'ArrowRight' ? 1 : TABS.length - 1)) % TABS.length];
        openTab(o); tabBtns[o].focus(); e.preventDefault();
      },
    }, icon(ic, 'ico--sm'), label);
    tabBtns = { overview: tabBtn('overview', 'Overview', 'pulse'), details: tabBtn('details', 'All settings', 'settings') };
    tabs = h('div', { class: 'seg si-tabs', role: 'tablist', 'aria-label': 'Integrations' }, tabBtns.overview, tabBtns.details);
  }
  const notAdmin = admin ? null : h('p', { class: 'note si-admin-note', cover: ['conn.overview.rows', 'conn.overview.status', 'conn.overview.sparkline', 'conn.overview.problems'] },
    icon('lock', 'ico--sm'), ' An admin also sees an overview of every connection the server keeps here: is it live, when it last worked, its errors and problems.');
  replace(ctx.view,
    pageHead({ title: ctx.info.title, purpose: ctx.info.purpose, actions: headSlot }),
    tabs, notAdmin, overviewPanel, details, connPanel);
  paintList();
  // what the address asks for: an old link to a section (to its connection's page, for an admin who sees every car),
  // a connection's page or the page to add one, else the tab of a link to a section, else the address's tab
  // (Overview by default)
  const hash = hashNow();
  const resolved = admin && !ctx.query.conn && !ctx.query.add ? resolveLink(hash) : null;
  const hashEl = hash && !resolved ? targetOf(hash) : null;
  let aliasScroll = null;
  if (admin) {
    const fromHash = tabOf(hashEl);
    showTab(fromHash || tabOfQuery(ctx.query.tab));
    if (resolved) goLink(resolved, { push: false, scroll: false });
    else if (ctx.query.add && pages && !fromHash) showAdd(ctx.query.add);
    else if (ctx.query.conn && !fromHash) showConn(ctx.query.conn, ctx.query.key || null);
    if (fromHash && fromHash !== 'overview' && ctx.query.tab !== fromHash) ctx.setQuery({ tab: fromHash });
    if (fromHash && fromHash !== 'overview') setHash(hash);
  }
  // the router scrolls to an element with the hash's id itself; an alias (#mqtt) is scrolled to here
  if (hashEl && hashEl.id !== hash) aliasScroll = hashEl;
  // (a part whose text field holds something typed is left as it is, as refreshAll() does)
  function paintPublished() {
    if (!typedIn(topicsSlot)) paintTopics();
    paintValues(); paintSetup();
    if (!typedIn(haSlot)) paintHa();
    paintEntities();
  }
  // the parts the Overview left out, once: at once when the preview is in (before the page they are on is shown), else
  // as soon as it is
  async function drawPublished() {
    if (!publishedOwed) return;
    if (!previewHere) { try { await previewIn; } catch { return; } } // (left meanwhile)
    if (!publishedOwed || !ctx.alive()) return;
    publishedOwed = false;
    paintPublished();
  }
  paintHead(); paintBroker(); paintStatus(); paintCarsPub();
  if (!overviewOnly) paintPublished();
  eventsPanel.append(...eventsBody());
  paintEvents(); paintNetwork();
  // (the events table is on MQTT publishing's own page for an admin who sees every car: the tabs do not wait for it)
  await Promise.all([valuesTable?.ready, pages && !conn ? null : eventsTable?.ready, logWanted ? paintLog() : null, tesla?.load(), teslafi?.load(), teslamate?.load(), deck.load(), wallConnector?.load(), overview?.load(), conn?.view.load()].filter(Boolean));
  if (!ctx.alive()) return;
  overview?.start();
  ctx.ready();
  if (aliasScroll) requestAnimationFrame(() => { if (ctx.alive()) scrollToEl(aliasScroll); });
  // a link to a section of this page while another part is shown (#tesla typed or followed here): its connection's
  // page, or its tab, landing on it
  ctx.on(window, 'hashchange', () => {
    const hh = hashNow();
    whenResolved(hh, (res) => {
      if (res) { goLink(res, { push: false }); return; }
      const el = targetOf(hh);
      if (!el) return;
      if (admin) { const t = tabOf(el); if (t && (t !== tab || conn)) { if (conn) showConn(null); showTab(t); } }
      requestAnimationFrame(() => { if (ctx.alive()) scrollToEl(el); });
    });
  });

  return {
    // back / forward: another tab, connection or add page is shown in place; another preview car builds the page again
    onQuery(query) {
      if (query.car && query.car !== carId) { ctx.reload(); return; }
      if (!admin) return;
      if (query.add && pages) { showAdd(query.add); return; }
      showConn(query.conn || null, query.key || null);
      showTab(tabOfQuery(query.tab));
      if (query.tab === 'details' && pages) loadList();
      // a link here from another part of this page that carries a section (/settings/integrations#teslafi)
      if (!query.conn) whenResolved(hashNow(), (res) => { if (res) goLink(res, { push: false }); });
    },
  };
}

// The connections an admin who sees every car has pages for, from each kind's own reads, for when
// integrations/overview cannot be read: without their states, but every account's, connector's and add page is still
// reached, and old links still land. The same ids and names as the overview's (crates/web/src/resources/overview.rs);
// the local TeslaMate and MQTT publishing are always there. `unread`: the kinds whose own read failed too.
async function connsFromKinds(ctx) {
  const unread = [];
  const read = (kind, p) => p.catch((e) => { if (e?.name === 'AbortError') throw e; unread.push(kind); return []; });
  let ta, fa, wc, mb;
  try {
    [ta, fa, wc, mb] = await Promise.all([
      read('tesla', ctx.api.list('integrations/tesla/accounts').all()),
      read('teslafi', ctx.api.list('integrations/teslafi/accounts').all()),
      read('wall_connector', ctx.api.get(WC_BASE).then((d) => d?.items || [])),
      // (the built-in MQTT broker: a row once it was turned on)
      read('mqtt_broker', ctx.api.get(MB_BASE).then((d) => (d?.set_up ? [d] : []))),
    ]);
  } catch { return null; }
  const row = (id, kind, label) => ({ id, kind, label, status: null });
  return {
    fallback: true, unread,
    connections: [
      ...ta.map((a) => row(`tesla:${a.id}`, 'tesla', acctName('Tesla account', 'tesla', a))),
      ...fa.map((a) => row(`teslafi:${a.id}`, 'teslafi', acctName('TeslaFi account', 'teslafi', a))),
      row('teslamate_mqtt', 'teslamate_mqtt', 'Local TeslaMate (MQTT)'),
      row('teslamate_db', 'teslamate_db', 'Local TeslaMate (database)'),
      ...wc.map((w) => row(`wall_connector:${w.id}`, 'wall_connector', `Wall Connector ${w.name || w.id}`)),
      row('mqtt', 'mqtt', 'MQTT broker'),
      ...mb.map(() => row('mqtt_broker', 'mqtt_broker', 'Built-in MQTT broker')),
    ],
  };
}

// the server's rule for the device link (device_origin in crates/mqtt/src/render.rs): https, a host name or an
// [IPv6] address, a port from 1 to 65535 if any, then any path; Home Assistant refuses every config with anything else
function deviceOriginOk(v) {
  const m = /^https:\/\/(\[[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*\]|[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*)(?::([0-9]{1,5}))?(?:[/?#]\S*)?$/.exec(v);
  return !!m && (m[2] === undefined || (Number(m[2]) >= 1 && Number(m[2]) <= 65535));
}

// a discovery topic is <prefix>/<domain>/<node>/<key>/config, and the prefix may have several levels
function haDomainOf(topic) { const p = String(topic || '').split('/'); return p.length >= 5 ? p[p.length - 4] : null; }
function haPrefixOf(topic) { const p = String(topic || '').split('/'); return p.length >= 5 ? p.slice(0, -4).join('/') : null; }

// the entity id Sentry Mate asks Home Assistant for (entity_id in crates/mqtt/src/discovery.rs), e.g.
// sensor.sentry_mate_c7_soc: lowercase letters, digits and single underscores, none at either end
function entityId(component, node, key) {
  return `${component}.${`${node}_${key}`.toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '')}`;
}
