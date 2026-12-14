// Sentry Mate shared module: carcommands.js (the Controls tab's rules and words; docs/car-control.md, H).
// Canonical source: ui/shared/carcommands.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// Pure: no request, no element, no clock of its own (every function that needs the time is given it). What it holds:
//   SECTIONS      every button of the tab, grouped (which verb, which args, what it asks first)
//   readControl() GET /cars/{car}/control in one known form: the one place that knows the answer's field names
//   readCommand() a row of GET /cars/{car}/commands, a `command` event or the 202, in one form
//   banners()     what stands at the top of the tab, in the order of H.2, and which buttons each one turns off
//   chips()       the line of small status labels
//   progress()    where a command is (sent, accepted, done, confirmed, or why it failed), in words
//   refusal()     the words for a command the server did not take (an ApiError); argErrors() which field it was about
//   commandSender()   sends a press with its Idempotency-Key, so one whose answer was lost is not done twice (keyBook())
//   checkArgs()   what is typed for a command, put right and checked as the server will (a PIN, a name, a key)
//   actionOf()    whether an account may use a button, and its tier
//   confirmText() what the question before a command says
//   equipmentOf() what a car surely lacks, by its model, its year and its own configuration: those commands are not shown
//   sectionsFor(), rowOf(), argsOf()   the page's rows for what an account may use, and where a command belongs
// The words are for someone who is not technical: the Pi is "the Sentry USB" in them.

/** A status this much older than now is no longer fresh: the Sentry USB counts as offline (D.7). */
export const FRESH_MS = 75000;
/** No answer from the Sentry USB after this long: say so (H.2). */
export const NO_ANSWER_MS = 3000;
/** No final this long after a command's deadline: unknown (H.2). */
export const UNKNOWN_MS = 10000;
/** An unknown command's verb can be sent again after this (H.2). */
export const UNKNOWN_HOLD_MS = 120000;
/** A live CAN gear is taken as the car's gear now for this long. */
const CAN_GEAR_MS = 30000;
/** Clocks further apart than this stop commands (D.4). */
const SKEW_MS = 3000;

const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);

/* ------------------------------------------------------------------ words for times */

/** '2 s', '4 min', '3 h', '2 days'. */
export function ageText(ms) {
  const s = Math.max(0, Math.round((ms || 0) / 1000));
  if (s < 90) return `${s} s`;
  const m = Math.round(s / 60);
  if (m < 90) return `${m} min`;
  const h = Math.round(m / 60);
  if (h < 36) return `${h} h`;
  return `${Math.round(h / 24)} days`;
}

/* ------------------------------------------------------------------ the buttons */

// a row of a section: { id, label, hint, value (a state key: what it shows now), kind, actions, more }
//   kind      'buttons' (default) | 'range' (a slider and Set) | 'choice' (a list and Set) | 'seat' | 'form'
//   actions   [{ verb, args, label, danger }]; for the other kinds `verb` and what makes the args
//   more      rarely used: folded under "More"
const b = (verb, label, args = {}, opt = {}) => ({ verb, label, args, ...opt });
const onOff = (verb) => [b(verb, 'On', { on: true }), b(verb, 'Off', { on: false })];
export const SEATS = Object.freeze([['fl', 'Front left'], ['fr', 'Front right'], ['rl', 'Rear left'], ['rc', 'Rear middle'], ['rr', 'Rear right'], ['3l', 'Third row left'], ['3r', 'Third row right']]);
const LEVELS = [[0, 'Off'], [1, 'Low'], [2, 'Medium'], [3, 'High']];
const DOORS = [['driver_front', 'Driver front'], ['passenger_front', 'Passenger front'], ['driver_rear', 'Driver rear'], ['passenger_rear', 'Passenger rear']];
const KEY_ROLES = [['driver', 'Driver'], ['charging_manager', 'Charging manager'], ['vehicle_monitor', 'View only']];
const KEY_FORMS = [['ios_device', 'iPhone'], ['android_device', 'Android phone'], ['cloud_key', 'Cloud key']];
const pinField = { name: 'pin', label: 'PIN (4 digits)', type: 'pin' };
const pubField = { name: 'pub', label: 'Public key', type: 'text', hint: 'The text the app or device gives you: 87 letters and digits, the first one a B.' };
const roleField = { name: 'role', label: 'What the key may do', type: 'select', options: KEY_ROLES };
const formField = { name: 'form', label: 'What the key is', type: 'select', options: KEY_FORMS };

/** Every section of the tab, in page order. `col`: which of the two columns of a wide page it stands in. */
export const SECTIONS = Object.freeze([
  { id: 'security', title: 'Lock and Sentry', icon: 'lock', col: 0, rows: [
    { id: 'lock', label: 'Doors', value: 'locked', actions: [b('lock', 'Lock')] },
    { id: 'sentry', label: 'Sentry Mode', value: 'sentry_on', actions: [b('sentry-on', 'Turn on'), b('sentry-off', 'Turn off')] },
    { id: 'auto-secure', label: 'Close everything and lock', hint: 'Closes the powered doors, then locks.', actions: [b('auto-secure', 'Close and lock')], more: true },
    { id: 'guest', label: 'Guest mode', value: 'guest_on', actions: onOff('guest-mode'), more: true },
  ] },
  { id: 'climate', title: 'Climate', icon: 'thermo', col: 0, rows: [
    { id: 'climate', label: 'Climate', value: 'hvac_on', actions: [b('climate-on', 'On'), b('climate-off', 'Off')] },
    { id: 'temp', label: 'Temperature', value: 'set_dc', kind: 'range', verb: 'climate-set-temp', arg: 'driver_dc', unit: 'temp', hint: 'Both front seats.' },
    { id: 'defrost', label: 'Defrost at full power', value: 'defrost_on', actions: onOff('defrost-max') },
    { id: 'precond', label: 'Warm the battery', value: 'precond_on', actions: onOff('battery-precondition') },
    { id: 'windows-close', label: 'Windows', value: 'windows_open', actions: [b('windows-close', 'Close')] },
    { id: 'keeper', label: 'Keep climate on after leaving', value: 'keeper', kind: 'choice', verb: 'climate-keeper', arg: 'mode', options: [['off', 'Off'], ['keep', 'Keep'], ['dog', 'Dog Mode'], ['camp', 'Camp Mode']], more: true },
    { id: 'cop', label: 'Cabin overheat protection', value: 'cop', kind: 'choice', verb: 'cabin-overheat', arg: 'cop', options: [['off', 'Off'], ['on', 'On'], ['fan_only', 'Fan only']], more: true },
    { id: 'cop-temp', label: 'Overheat protection starts at', value: 'cop_level', kind: 'choice', verb: 'cop-temp', arg: 'level', options: [['low', 'Low'], ['medium', 'Medium'], ['high', 'High']], more: true },
    { id: 'bioweapon', label: 'Bioweapon Defense Mode', value: 'bioweapon', actions: onOff('bioweapon-mode'), more: true },
    { id: 'sunroof-close', label: 'Sunroof', value: 'sunroof_pct', actions: [b('sunroof', 'Close', { action: 'close' })], more: true },
  ] },
  { id: 'seats', title: 'Seats and wheel', icon: 'steer', col: 0, rows: [
    { id: 'seat-heat', label: 'Seat heating', kind: 'seat', verb: 'seat-heater', seats: SEATS, levels: LEVELS },
    { id: 'wheel', label: 'Steering wheel heating', value: 'wheel_heat', actions: onOff('steering-heater') },
    { id: 'seat-cool', label: 'Seat cooling', kind: 'seat', verb: 'seat-cooler', seats: SEATS.slice(0, 2), levels: LEVELS, more: true },
    { id: 'seat-auto', label: 'Automatic seat climate', kind: 'seat', verb: 'auto-seat-climate', seats: SEATS.slice(0, 2), levels: [[true, 'On'], [false, 'Off']], more: true },
  ] },
  { id: 'charging', title: 'Charging', icon: 'bolt', col: 1, rows: [
    { id: 'charge', label: 'Charging', value: 'charging', actions: [b('charge-start', 'Start'), b('charge-stop', 'Stop')] },
    { id: 'limit', label: 'Charge limit', value: 'limit_pct', kind: 'range', verb: 'set-charge-limit', arg: 'pct', unit: 'pct' },
    { id: 'amps', label: 'Charging current', value: 'amps', kind: 'range', verb: 'set-charging-amps', arg: 'amps', unit: 'amps' },
    { id: 'port', label: 'Charge port', value: 'charge_port_open', actions: [b('charge-port-open', 'Open'), b('charge-port-close', 'Close')] },
    { id: 'cable', label: 'Charge cable', value: 'cable_latched', actions: [b('charge-cable-unlatch', 'Release')], more: true },
  ] },
  { id: 'alerts', title: 'Find the car', icon: 'pin', col: 1, rows: [
    { id: 'alert', label: 'Horn and lights', actions: [b('flash', 'Flash lights'), b('honk', 'Honk')] },
  ] },
  { id: 'media', title: 'Music', icon: 'signals', col: 1, rows: [
    { id: 'play', label: 'Playback', actions: [b('media-prev', 'Previous'), b('media-toggle', 'Play or pause'), b('media-next', 'Next')] },
    { id: 'volume', label: 'Volume', value: 'volume', actions: [b('volume', 'Quieter', { delta: -1 }), b('volume', 'Louder', { delta: 1 })] },
    { id: 'fav', label: 'Favorites', actions: [b('media-fav-prev', 'Previous'), b('media-fav-next', 'Next')], more: true },
    { id: 'volume-set', label: 'Set the volume', kind: 'range', value: 'volume', verb: 'volume', arg: 'abs_x10', unit: 'volume', more: true },
  ] },
  { id: 'access', title: 'Open the car', icon: 'car', col: 1, rows: [
    { id: 'frunk', label: 'Frunk', value: 'frunk_open', actions: [b('frunk-open', 'Open')] },
    { id: 'trunk', label: 'Trunk', value: 'trunk_open', actions: [b('trunk-open', 'Open'), b('trunk-close', 'Close'), b('trunk-stop', 'Stop')] },
    { id: 'windows', label: 'Windows', value: 'windows_open', actions: [b('windows-vent', 'Open a little')] },
    { id: 'door', label: 'Powered doors', value: 'doors_open', kind: 'seat', arg2: 'door', seats: DOORS, levels: [['door-open', 'Open'], ['door-close', 'Close']], more: true },
    { id: 'sunroof', label: 'Sunroof', value: 'sunroof_pct', actions: [b('sunroof', 'Vent', { action: 'vent' }), b('sunroof', 'Open', { action: 'open' })], more: true },
    { id: 'tonneau', label: 'Bed cover', value: 'tonneau_open', actions: [b('tonneau', 'Open', { action: 'open' }), b('tonneau', 'Close', { action: 'close' }), b('tonneau', 'Stop', { action: 'stop' })], more: true },
    { id: 'homelink', label: 'Garage door (HomeLink)', actions: [b('homelink', 'Press')], more: true },
    { id: 'remote-start', label: 'Driving without a key', value: 'drive_enabled', actions: [b('remote-start', 'Allow')], more: true },
    // the far side of the section, on its own (H.2)
    { id: 'unlock', label: 'Doors', value: 'locked', apart: true, actions: [b('unlock', 'Unlock', {}, { danger: true })] },
  ] },
  { id: 'software', title: 'Software update', icon: 'chip', col: 1, rows: [
    { id: 'update', label: 'Software update', value: 'update_state', actions: [b('sw-update-cancel', 'Cancel'), b('sw-update-schedule', 'Install', {}, { fields: [{ name: 'offset_s', label: 'Start', type: 'select', options: [['0', 'Now'], ['3600', 'In 1 hour'], ['7200', 'In 2 hours'], ['21600', 'In 6 hours'], ['43200', 'In 12 hours'], ['86400', 'In 24 hours']], number: true }] })], more: true },
  ] },
  { id: 'admin', title: 'Car settings', icon: 'settings', col: 0, rows: [
    { id: 'accessory', label: 'Keep accessory power on', value: 'keep_acc', actions: onOff('keep-accessory'), more: true },
    { id: 'low-power', label: 'Low power mode', value: 'low_power', actions: onOff('low-power-mode'), more: true },
    { id: 'speed-limit', label: 'Speed limit', value: 'limit_mph', kind: 'range', verb: 'speed-limit-set', arg: 'mph', unit: 'mph', more: true },
    { id: 'speed-limit-on', label: 'Speed limit mode', value: 'limit_on', actions: [b('speed-limit-activate', 'On', {}, { fields: [pinField] }), b('speed-limit-deactivate', 'Off', {}, { fields: [pinField] }), b('speed-limit-clear-pin', 'Clear its PIN', {}, { fields: [pinField] })], more: true },
    { id: 'valet', label: 'Valet mode', value: 'valet_on', actions: [b('valet-mode', 'On', { on: true }, { fields: [pinField] }), b('valet-mode', 'Off', { on: false }, { fields: [{ ...pinField, label: 'PIN (4 digits), if it has one', optional: true }] }), b('valet-reset-pin', 'Reset its PIN')], more: true },
    { id: 'p2d', label: 'PIN to drive', value: 'p2d_on', actions: [b('pin-to-drive', 'On', { on: true }, { fields: [pinField] }), b('pin-to-drive', 'Off', { on: false }, { fields: [pinField] }), b('pin-to-drive-reset', 'Reset the PIN')], more: true },
    { id: 'rename', label: 'Name in the car', actions: [b('set-vehicle-name', 'Rename', {}, { fields: [{ name: 'name', label: 'New name', type: 'text', max: 20, hint: 'Up to 20 characters. It shows on the car’s screen and in the Tesla app.' }] })], more: true },
    { id: 'keys', label: 'Car keys', actions: [b('key-add', 'Add', {}, { fields: [pubField, roleField, formField] }), b('key-temporary', 'Add for a time', {}, { fields: [pubField, roleField, formField, { name: 'seconds', label: 'For how long', type: 'select', number: true, options: [['3600', '1 hour'], ['14400', '4 hours'], ['86400', '1 day'], ['259200', '3 days'], ['604800', '1 week']] }] }), b('key-remove', 'Remove', {}, { fields: [pubField] })], more: true },
  ] },
]);

// verb -> what it is called in a sentence: "<do> *<car>*?" (the question's title) and in the lists
const NAMES = {
  wake: 'Wake the car', lock: 'Lock', unlock: 'Unlock', 'auto-secure': 'Close and lock',
  'remote-start': 'Allow driving without a key', 'frunk-open': 'Open the frunk', 'trunk-open': 'Open the trunk', 'trunk-close': 'Close the trunk', 'trunk-stop': 'Stop the trunk',
  'door-open': 'Open a door', 'door-close': 'Close a door', 'windows-vent': 'Open the windows a little', 'windows-close': 'Close the windows', homelink: 'Press the garage door button',
  'charge-port-open': 'Open the charge port', 'charge-port-close': 'Close the charge port', 'charge-cable-unlatch': 'Release the charge cable', 'charge-start': 'Start charging', 'charge-stop': 'Stop charging',
  'set-charge-limit': 'Set the charge limit', 'set-charging-amps': 'Set the charging current',
  'climate-on': 'Turn climate on', 'climate-off': 'Turn climate off', 'climate-set-temp': 'Set the temperature',
  'sentry-on': 'Turn Sentry Mode on', 'sentry-off': 'Turn Sentry Mode off', honk: 'Honk the horn', flash: 'Flash the lights',
  'media-toggle': 'Play or pause', 'media-next': 'Next track', 'media-prev': 'Previous track', 'media-fav-next': 'Next favorite', 'media-fav-prev': 'Previous favorite', volume: 'Change the volume',
  'speed-limit-set': 'Set the speed limit', 'speed-limit-activate': 'Turn speed limit mode on', 'speed-limit-deactivate': 'Turn speed limit mode off', 'speed-limit-clear-pin': 'Clear the speed limit PIN',
  'valet-reset-pin': 'Reset the valet PIN', 'pin-to-drive-reset': 'Reset PIN to drive', 'sw-update-schedule': 'Install the software update', 'sw-update-cancel': 'Cancel the software update',
  'set-vehicle-name': 'Rename', 'key-add': 'Add a car key', 'key-remove': 'Remove a car key', 'key-temporary': 'Add a car key for a time',
  'sched-add': 'Add a schedule', 'sched-edit': 'Change a schedule', 'sched-delete': 'Delete a schedule', 'warmup-set': 'Change battery warm-up', 'warmup-test-start': 'Start heating the battery', 'warmup-test-stop': 'Stop heating the battery',
  ping: 'Check the link', cancel: 'Cancel commands', 'log-sync': 'Read the Sentry USB’s log', 'rotate-key': 'Change the command key',
};
const ON_OFF = {
  'defrost-max': 'defrost', 'battery-precondition': 'battery warming', 'steering-heater': 'steering wheel heating', 'bioweapon-mode': 'Bioweapon Defense Mode',
  'guest-mode': 'guest mode', 'keep-accessory': 'accessory power', 'low-power-mode': 'low power mode', 'valet-mode': 'valet mode', 'pin-to-drive': 'PIN to drive',
};
// what is said of a command whose args are not known, where its name alone would say something wrong
const BARE = {
  'seat-heater': 'Change seat heating', 'seat-cooler': 'Change seat cooling', 'auto-seat-climate': 'Change automatic seat climate',
  'climate-keeper': 'Change keeping climate on', 'cabin-overheat': 'Change cabin overheat protection', 'cop-temp': 'Change the cabin overheat temperature',
};
const nameOf = (list, k) => (list.find(([v]) => String(v) === String(k)) || [null, String(k ?? '')])[1];
const deg = (dc, fahrenheit) => (fahrenheit ? `${Math.round((dc / 10) * 1.8 + 32)} °F` : `${(dc / 10).toFixed(1)} °C`);

/** What a command does, in a few words: commandName('set-charge-limit', { pct: 80 }) -> 'Set the charge limit to 80%'. */
export function commandName(verb, args = {}, { fahrenheit = false } = {}) {
  const a = isObj(args) ? args : {};
  if (ON_OFF[verb]) return typeof a.on === 'boolean' ? `Turn ${ON_OFF[verb]} ${a.on ? 'on' : 'off'}` : `Change ${ON_OFF[verb]}`;
  // (the Sentry USB's own log has no args)
  if (!Object.keys(a).length && BARE[verb]) return BARE[verb];
  const seat = () => nameOf(SEATS, a.seat).toLowerCase();
  switch (verb) {
    case 'set-charge-limit': return num(a.pct) != null ? `Set the charge limit to ${a.pct}%` : NAMES[verb];
    case 'set-charging-amps': return num(a.amps) != null ? `Set the charging current to ${a.amps} A` : NAMES[verb];
    case 'climate-set-temp': return num(a.driver_dc) != null ? `Set the temperature to ${deg(a.driver_dc, fahrenheit)}` : NAMES[verb];
    case 'speed-limit-set': return num(a.mph) != null ? `Set the speed limit to ${a.mph} mph` : NAMES[verb];
    case 'seat-heater': return `${seat()} seat heating: ${nameOf(LEVELS, a.level).toLowerCase()}`.replace(/^./, (c) => c.toUpperCase());
    case 'seat-cooler': return `${seat()} seat cooling: ${nameOf(LEVELS, a.level).toLowerCase()}`.replace(/^./, (c) => c.toUpperCase());
    case 'auto-seat-climate': return `${seat()} seat: automatic climate ${a.on === false ? 'off' : 'on'}`.replace(/^./, (c) => c.toUpperCase());
    case 'climate-keeper': return { off: 'Turn off keeping climate on', keep: 'Keep climate on', dog: 'Turn Dog Mode on', camp: 'Turn Camp Mode on' }[a.mode] || 'Keep climate on after leaving';
    case 'cabin-overheat': return a.on === false ? 'Turn cabin overheat protection off' : a.fan_only ? 'Turn cabin overheat protection on (fan only)' : 'Turn cabin overheat protection on';
    case 'cop-temp': return `Cabin overheat protection: ${a.level || 'temperature'}`;
    case 'door-open': case 'door-close': return a.door ? `${verb === 'door-open' ? 'Open' : 'Close'} the ${nameOf(DOORS, a.door).toLowerCase()} door` : NAMES[verb];
    case 'tonneau': return { open: 'Open the bed cover', close: 'Close the bed cover', stop: 'Stop the bed cover' }[a.action] || 'Move the bed cover';
    case 'sunroof': return { vent: 'Vent the sunroof', open: 'Open the sunroof', close: 'Close the sunroof' }[a.action] || 'Move the sunroof';
    case 'volume': return a.delta === 1 ? 'Turn the volume up' : a.delta === -1 ? 'Turn the volume down' : num(a.abs_x10) != null ? `Set the volume to ${(a.abs_x10 / 10).toFixed(1)}` : NAMES[verb];
    default: return NAMES[verb] || String(verb || 'A command').replace(/-/g, ' ');
  }
}

/* ------------------------------------------------------------------ tier, group and permission */

/** The tier of a verb with these args, from the highest the verb can have (the registry's `tier(verb, args)`, E.3). */
export function tierOf(verb, args, top) {
  if (verb === 'tonneau') return { open: 2, close: 1, stop: 0 }[args?.action] ?? 2;
  if (verb === 'sunroof') return args?.action === 'close' ? 0 : 2;
  if (verb === 'climate-keeper') return args?.mode === 'dog' ? 1 : 0;
  return top ?? 0;
}
/** The group of a verb with these args (only the sunroof's depends on them). */
export const groupOf = (verb, args, given) => (verb === 'sunroof' ? (args?.action === 'close' ? 'comfort' : 'access') : given);

/**
 * Whether the account may use this action, and with what tier: { verb, args, tier, group }, or null. `verbs` is the
 * control answer's list. A verb whose tier and group depend on its args is listed once with the most it can need, or
 * once for each group; a lower entry gives only what needs no more than it.
 */
export function actionOf(verbs, verb, args = {}) {
  const rows = (verbs || []).filter((v) => v.verb === verb);
  if (!rows.length) return null;
  const tier = tierOf(verb, args, Math.max(...rows.map((r) => r.tier ?? 0)));
  const group = groupOf(verb, args, rows[0].group);
  // the sunroof listed once, with its access row, says nothing of its comfort case: the server answers for that
  const fits = rows.some((r) => (r.tier ?? 0) >= tier && (r.group == null || r.group === group || rows.length === 1));
  return fits ? { verb, args, tier, group } : null;
}

/* ------------------------------------------------------------------ reading the API's answers */

const SOURCES = {
  can: 'Live CAN', smo_live: 'Live CAN', pi: 'Sentry USB, Bluetooth', bcs: 'Sentry USB, Bluetooth', gvd: 'Sentry USB, Bluetooth', ble: 'Sentry USB, Bluetooth', smo: 'Car log',
  tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'TeslaMate',
};
/** Where a value comes from, in words. Only a CAN value is ever called live. */
export const sourceText = (s) => SOURCES[s] || (s ? String(s).replace(/_/g, ' ') : 'Source unknown');

/** { value, source, at_ms } of one value of `car_state`; an age counts back from `nowMs`. null when there is none. */
function pair(x, nowMs) {
  if (!isObj(x) || !('value' in x) || x.value == null) return null;
  const at = num(x.age_ms) != null ? nowMs - x.age_ms : null;
  return { value: x.value, source: x.source || null, at_ms: at };
}

/**
 * GET /cars/{car}/control, in the form the page uses. `nowMs`: the server's clock when it answered (ages count from
 * there). The field names are those of docs/ui-api.md, "Car control: Commands" (CarControl), and are read here alone.
 */
export function readControl(d, nowMs) {
  const r = isObj(d?.reachability) ? d.reachability : {};
  const pi = isObj(d?.pi) ? d.pi : {};
  const steps = isObj(d?.steps) ? d.steps : {};
  const state = {};
  if (isObj(d?.car_state)) for (const [k, v] of Object.entries(d.car_state)) { const p = pair(v, nowMs); if (p) state[k] = p; }
  const heard = num(r.status_age_ms) != null ? nowMs - r.status_age_ms : null;
  // (empty while no status came: not told, so nothing is hidden)
  const piVerbs = Array.isArray(pi.verbs) && pi.verbs.length ? new Set(pi.verbs) : null;
  // the groups its own switches leave on; 'basic' (wake) goes with any other (E.4). Empty: not told, so nothing is hidden
  const allow = new Set(Array.isArray(pi.allow) ? pi.allow : []);
  const listed = (Array.isArray(d?.verbs) ? d.verbs : []).filter((v) => isObj(v) && typeof v.verb === 'string' && (!piVerbs || piVerbs.has(v.verb)));
  const offThere = (v) => allow.size > 0 && v.group != null && v.group !== 'basic' && !allow.has(v.group);
  return {
    role: d?.role || 'viewer',
    // what the account may use, less what this Sentry USB's version does not know (J.8)
    verbs: listed.filter((v) => !offThere(v)),
    // groups the account may use that are switched off on the Sentry USB itself
    off_groups: [...new Set(listed.filter(offThere).map((v) => v.group))],
    steps: { password: !!steps.password, code: !!steps.code, car_code: !!steps.car_code, by_admin: Array.isArray(steps.set_by_admin) ? steps.set_by_admin : [] },
    heard_ms: heard,
    online: r.online !== false && heard != null,
    ble: r.ble ?? null,
    rssi: num(r.rssi),
    session: isObj(r.session) ? r.session : null,
    clock_synced: r.clock_synced ?? pi.clock_synced ?? null,
    clock_skew_ms: num(r.clock_skew_ms),
    server_clock_ok: r.server_clock_ok !== false,
    control: typeof r.control === 'string' ? r.control : null,
    pi_on: r.control_on !== false,
    takeover_ms: num(r.takeover_ms),
    state,
    amps_max: num(d?.car_state?.amps_max?.value),
    pi: { version: pi.version || null, allow: Array.isArray(pi.allow) ? pi.allow : [], car_code: !!pi.car_code_required, relock_s: num(pi.relock_s) ?? 60 },
    pending: Array.isArray(d?.pending) ? d.pending.map((p) => (isObj(p) ? p.id : p)).filter(Boolean) : [],
    banners: (Array.isArray(d?.banners) ? d.banners : []).map((x) => (typeof x === 'string' ? { code: x } : x)).filter((x) => isObj(x) && x.code),
  };
}

/** A `carlink` event put over what the page knows (it carries less than the route). */
export function withLink(c, ev, nowMs) {
  const out = { ...c };
  if (num(ev.status_age_ms) != null) out.heard_ms = nowMs - ev.status_age_ms;
  if ('online' in ev) out.online = !!ev.online && out.heard_ms != null;
  for (const k of ['ble', 'session', 'clock_synced']) if (k in ev) out[k] = ev[k];
  if ('control_on' in ev) out.pi_on = ev.control_on !== false;
  if ('car_code_required' in ev) out.pi = { ...c.pi, car_code: !!ev.car_code_required };
  if (num(ev.takeover_ms) != null) out.takeover_ms = ev.takeover_ms;
  if ('bad_signature_ms' in ev) {
    const at = num(ev.bad_signature_ms), rest = c.banners.filter((x) => x.code !== 'bad_signature');
    out.banners = at == null ? rest : [...rest, { code: 'bad_signature', at_ms: at }];
  }
  return out;
}

/**
 * The values of the Overview's Now a control can show beside its button, as { key: { value, source, at_ms } } with the
 * keys of `car_state`: live CAN frames, the car's logs or the Tesla API, whichever the Now has.
 */
export function nowValues(now) {
  const out = {};
  if (!isObj(now)) return out;
  const put = (k, p, f = (v) => v) => {
    if (!isObj(p) || p.value == null || num(p.at_ms) == null) return;
    const v = f(p.value);
    if (v != null) out[k] = { value: v, source: p.sources?.[0]?.kind || 'smo', at_ms: p.at_ms };
  };
  const f = now.flags || {}, c = now.charge || {}, bool = (v) => (typeof v === 'boolean' ? v : null);
  // the gear only from live CAN: an older one of a log would hide the Sentry USB's own
  if (now.gear?.sources?.[0]?.kind === 'smo_live') put('gear', now.gear);
  put('sentry_on', f.sentry, bool);
  put('hvac_on', f.climate, (v) => ({ on: true, precondition: true, off: false }[v] ?? null));
  put('keeper', f.keep_climate, (v) => ({ off: 'off', on: 'keep', dog: 'dog', camp: 'camp' }[v] ?? null));
  put('keep_acc', f.accessory_power, bool);
  // (the Tesla API's is the cabin's, so only a message of the car itself)
  if (['smo', 'smo_live'].includes(f.battery_preconditioning?.sources?.[0]?.kind)) put('precond_on', f.battery_preconditioning, bool);
  put('trunk_open', f.trunk, bool);
  put('frunk_open', f.frunk, bool);
  put('charge_port_open', f.charge_port_open, bool);
  // (an open one is left to the Sentry USB: which side is the driver's is not said here)
  const doors = ['fl', 'fr', 'rl', 'rr'].map((k) => f.doors?.[k]);
  if (doors.every((d) => d?.value === false && num(d.at_ms) != null)) put('doors_open', doors.reduce((x, d) => (d.at_ms < x.at_ms ? d : x)), () => 0);
  put('limit_pct', c.limit_pct, (v) => Math.round(v));
  put('charging', c.status, (v) => (typeof v === 'string' ? v === 'charging' : null));
  put('set_dc', now.setpoint_left_c, (v) => Math.round(v * 10));
  // what no CAN message carries, from the Tesla account or TeslaFi
  const o = now.off_can || {};
  put('locked', o.locked, bool);
  put('windows_open', o.windows_open, bool);
  put('sunroof_pct', o.sunroof_pct, (v) => Math.round(v));
  put('update_state', o.update_available, (v) => (v === true ? 'waiting' : v === false ? 'none' : null));
  if (o.update_installing?.value === true) put('update_state', o.update_installing, () => 'installing');
  // the last gear any log said, for the line at the top alone: never for what may be sent
  put('gear_seen', now.gear);
  return out;
}

/**
 * GET /cars/{car}/control/last-known, as values: what the car's newest logs said last. Never the gear, or that the car
 * sleeps: both say what may be sent now.
 */
export function loggedValues(d) {
  const out = {};
  for (const [k, v] of Object.entries(isObj(d?.state) ? d.state : {})) if (!['gear', 'asleep', 'amps_max'].includes(k) && isObj(v) && v.value != null && num(v.at_ms) != null) out[k] = { value: v.value, source: v.source || 'smo', at_ms: v.at_ms };
  return out;
}

/** The freshest of two sets of values, key by key. */
export function freshest(a, z) {
  const out = { ...a };
  for (const [k, v] of Object.entries(z)) if (!out[k] || (v.at_ms ?? 0) > (out[k].at_ms ?? 0)) out[k] = v;
  return out;
}

/** A row of the history, a `command` event or the 202, in one form; `known` is what the page had of it. */
export function readCommand(d, known = null) {
  const base = known || { id: d.id, verb: null, args: {}, tier: null, status: 'queued', code: null, msg: '', sent_ms: null, deadline_ms: null, accepted_ms: null, final_ms: null, took_ms: null, before: null, after: null, confirm: null, actor: null, actor_kind: null, in_pi_log: null, late: false, late_status: null, conflict: false, group: null };
  const c = { ...base };
  for (const k of ['id', 'verb', 'status', 'code', 'msg', 'before', 'after', 'took_ms', 'in_pi_log', 'late', 'late_status', 'conflict', 'group', 'tier']) if (d[k] !== undefined) c[k] = d[k];
  if (isObj(d.args)) c.args = d.args;
  if (num(d.exec_deadline_ms) != null) c.deadline_ms = d.exec_deadline_ms;
  if (num(d.sent_ms) != null) c.sent_ms = d.sent_ms;
  if (num(d.accepted_ms) != null) c.accepted_ms = d.accepted_ms;
  if (num(d.final_ms) != null) c.final_ms = d.final_ms;
  if (d.status === 'accepted' && c.accepted_ms == null && num(d.at_ms) != null) c.accepted_ms = d.at_ms;
  if (d.status && !LIVE.has(d.status) && c.final_ms == null && num(d.at_ms) != null) c.final_ms = d.at_ms;
  if (d.confirm !== undefined) c.confirm = typeof d.confirm === 'string' ? { state: d.confirm } : d.confirm;
  if (d.actor !== undefined) c.actor = isObj(d.actor) ? d.actor.name || null : d.actor;
  if (isObj(d.actor) && d.actor.kind) c.actor_kind = d.actor.kind;
  if (d.actor !== undefined) c.actor_hidden = isObj(d.actor) && d.actor.hidden === true;
  // a final never goes back to a step before it (an event that came late, or a list read before it)
  if (known && !LIVE.has(known.status) && LIVE.has(c.status)) { c.status = known.status; c.code = known.code; c.msg = known.msg; }
  else if (known && known.status === 'accepted' && c.status === 'queued') c.status = 'accepted';
  return c;
}

const LIVE = new Set(['queued', 'accepted']);

/* ------------------------------------------------------------------ values in words */

const yes = (a, z) => (v) => (v ? a : z);
const VALUE_WORDS = {
  locked: yes('Locked', 'Unlocked'), sentry_on: yes('On', 'Off'), guest_on: yes('On', 'Off'), hvac_on: yes('On', 'Off'), defrost_on: yes('On', 'Off'), precond_on: yes('Warming', 'Off'),
  wheel_heat: yes('On', 'Off'), bioweapon: yes('On', 'Off'), keep_acc: yes('On', 'Off'), low_power: yes('On', 'Off'), valet_on: yes('On', 'Off'), limit_on: yes('On', 'Off'), p2d_on: yes('On', 'Off'),
  auto_seat: yes('Automatic', 'Not automatic'), drive_enabled: yes('Allowed now', 'Not allowed'),
  frunk_open: yes('Open', 'Closed'), trunk_open: yes('Open', 'Closed'), windows_open: yes('Open', 'Closed'), tonneau_open: yes('Open', 'Closed'), charge_port_open: yes('Open', 'Closed'),
  cable_latched: yes('Locked in', 'Not locked in'), charging: yes('Charging', 'Not charging'), asleep: yes('Asleep', 'Awake'),
  limit_pct: (v) => `${v}%`, amps: (v) => `${v} A`, limit_mph: (v) => `${v} mph`, volume: (v) => (v / 10).toFixed(1), sunroof_pct: (v) => (v === 0 ? 'Closed' : `${v}% open`),
  keeper: (v) => ({ off: 'Off', keep: 'Keep', dog: 'Dog Mode', camp: 'Camp Mode' }[v] || null), cop: (v) => ({ off: 'Off', on: 'On', fan_only: 'Fan only' }[v] || null), cop_level: (v) => ({ low: 'Low', medium: 'Medium', high: 'High' }[v] || null),
  seat_level: (v) => nameOf(LEVELS, v), seat_cool: (v) => nameOf(LEVELS, v),
  update_state: (v) => ({ none: 'None waiting', waiting: 'One is waiting', available: 'Ready to install', scheduled: 'Scheduled', wifi_wait: 'Waiting for Wi-Fi', downloading: 'Downloading', installing: 'Installing' }[v] || null),
  doors_open: (v) => {
    if (v === 0) return 'All closed';
    const open = DOORS.filter((_, i) => v & [1, 2, 4, 8][i]).map(([, n]) => n.toLowerCase());
    return `Open: ${open.join(', ')}`;
  },
};
/** A value of a state key in words ('Locked', '80%'), or null when it says nothing. */
export function valueText(key, v, { fahrenheit = false } = {}) {
  if (v == null) return null;
  if (key === 'set_dc') return deg(v, fahrenheit);
  const f = VALUE_WORDS[key];
  return f ? f(v) : null;
}

// the state key a command changes and the value it wants there (D.6 "The target"); [] when it has none
function target(verb, args) {
  const a = args || {};
  switch (verb) {
    case 'wake': return ['asleep', false];
    case 'lock': case 'auto-secure': return ['locked', true];
    case 'unlock': return ['locked', false];
    case 'frunk-open': return ['frunk_open', true];
    case 'trunk-open': return ['trunk_open', true];
    case 'trunk-close': return ['trunk_open', false];
    case 'tonneau': return a.action === 'stop' ? [] : ['tonneau_open', a.action === 'open'];
    case 'charge-port-open': return ['charge_port_open', true];
    case 'charge-port-close': return ['charge_port_open', false];
    case 'charge-cable-unlatch': return ['cable_latched', false];
    case 'charge-start': return ['charging', true];
    case 'charge-stop': return ['charging', false];
    case 'set-charge-limit': return ['limit_pct', a.pct];
    case 'set-charging-amps': return ['amps', a.amps];
    case 'climate-on': return ['hvac_on', true];
    case 'climate-off': return ['hvac_on', false];
    case 'climate-set-temp': return ['set_dc', a.driver_dc];
    case 'defrost-max': return ['defrost_on', a.on];
    case 'battery-precondition': return ['precond_on', a.on];
    case 'seat-heater': return ['seat_level', a.level];
    case 'seat-cooler': return ['seat_cool', a.level];
    case 'auto-seat-climate': return ['auto_seat', a.on];
    case 'steering-heater': return ['wheel_heat', a.on];
    case 'bioweapon-mode': return ['bioweapon', a.on];
    case 'climate-keeper': return ['keeper', a.mode];
    case 'cabin-overheat': return ['cop', a.on === false ? 'off' : a.fan_only ? 'fan_only' : 'on'];
    case 'cop-temp': return ['cop_level', a.level];
    case 'windows-close': return ['windows_open', false];
    case 'windows-vent': return ['windows_open', true];
    case 'sunroof': return a.action === 'close' ? ['sunroof_pct', 0] : [];
    case 'sentry-on': return ['sentry_on', true];
    case 'sentry-off': return ['sentry_on', false];
    case 'volume': return num(a.abs_x10) != null ? ['volume', a.abs_x10] : [];
    case 'guest-mode': return ['guest_on', a.on];
    case 'keep-accessory': return ['keep_acc', a.on];
    case 'low-power-mode': return ['low_power', a.on];
    case 'speed-limit-set': return ['limit_mph', a.mph];
    case 'speed-limit-activate': return ['limit_on', true];
    case 'speed-limit-deactivate': return ['limit_on', false];
    case 'valet-mode': return ['valet_on', a.on];
    case 'pin-to-drive': return ['p2d_on', a.on];
    default: return [];
  }
}
/** What the car should be once the command worked: 'locked', 'the limit 80%'. null when a command has no such state. */
export function targetText(verb, args, opts) {
  const [k, v] = target(verb, args);
  if (!k) return null;
  const t = valueText(k, v, opts);
  if (t == null) return null;
  const named = { sentry_on: 'Sentry Mode ', hvac_on: 'climate ', defrost_on: 'defrost ', precond_on: 'battery warming ', wheel_heat: 'wheel heating ', limit_pct: 'limit ', frunk_open: 'frunk ', trunk_open: 'trunk ', windows_open: 'windows ', charge_port_open: 'charge port ', tonneau_open: 'bed cover ', seat_level: 'heating ', seat_cool: 'cooling ', keeper: 'climate after leaving ', cop: 'overheat protection ' }[k] || '';
  const word = k === 'precond_on' ? (v ? 'on' : 'off') : /^(Dog|Camp) Mode$|°/.test(t) ? t : t.charAt(0).toLowerCase() + t.slice(1);
  return `${named}${word}`;
}

/* ------------------------------------------------------------------ is the car in Park, asleep */

/** The gear now, or null when nothing fresh says: { value, source, at_ms }. */
export function gearNow(values, nowMs) {
  const g = values.gear;
  if (!g || !['P', 'R', 'N', 'D'].includes(g.value) || g.at_ms == null) return null;
  const can = g.source === 'can' || g.source === 'smo_live';
  if (!can && sourceText(g.source) !== SOURCES.pi) return null;
  return nowMs - g.at_ms <= (can ? CAN_GEAR_MS : FRESH_MS) ? g : null;
}

/** Whether the Sentry USB was heard within the last 75 seconds. */
export const isFresh = (c, nowMs) => c.online && c.heard_ms != null && nowMs - c.heard_ms <= FRESH_MS;

/* ------------------------------------------------------------------ the banners and the chips */

const GEARS = { D: 'in Drive', R: 'in Reverse', N: 'in Neutral' };
const GEAR_SEEN = { P: 'Was parked', D: 'Was in Drive', R: 'Was in Reverse', N: 'Was in Neutral' };

/**
 * What stands at the top, the most important first: [{ code, tone: 'danger' | 'warm', title, text, blocks: 'all' |
 * 'not-wake' | null, link: 'car-control' | null, ack, age }]. Every one that applies shows; buttons follow the strictest.
 * `age` counts up, so it stands on its own: nothing that is read out loud holds it.
 */
export function banners(c, values, nowMs, { admin = false, formatTime = null } = {}) {
  const out = [];
  const given = new Map(c.banners.map((x) => [x.code, x]));
  const add = (x) => { if (!out.some((y) => y.code === x.code)) out.push({ tone: 'warm', blocks: null, link: null, ack: false, ...x }); };
  const heard = c.heard_ms != null ? `Last heard ${ageText(nowMs - c.heard_ms)} ago.` : 'Not heard from yet.';
  if (c.control === 'unpaired' || given.has('unpaired')) {
    add({ code: 'unpaired', title: 'No Sentry USB is paired with this car', text: admin ? 'Pair the Sentry USB in this car: Settings › Car control.' : 'An admin can pair the Sentry USB in this car: Settings › Car control.', blocks: 'all', link: 'car-control' });
    return out;
  }
  if (c.control === 'needs_repair' || given.has('needs_repair')) {
    add({ code: 'needs_repair', title: 'The Sentry USB must be paired again', text: `This server was restored or moved, and its old pairing no longer works. ${admin ? 'Pair it again: Settings › Car control.' : 'An admin can pair it again: Settings › Car control.'}`, blocks: 'all', link: 'car-control' });
    return out;
  }
  if (c.control === 'takeover') add({ code: 'control_off', tone: 'danger', title: 'Control was turned off for safety', text: `Other connections took over the Sentry USB’s link several times. ${admin ? 'Check the Sentry USB, pair it again if in doubt, then turn control back on.' : 'An admin can check it and turn control back on.'}`, blocks: 'all', link: 'car-control' });
  else if (c.control && c.control !== 'on') add({ code: 'control_off', title: 'Control is off on this server', text: admin ? 'Turn it on for this car in Settings › Car control.' : 'An admin turned it off, or has not turned it on yet.', blocks: 'all', link: 'car-control' });
  const fresh = isFresh(c, nowMs);
  if (given.has('bad_signature')) add({ code: 'bad_signature', tone: 'danger', title: 'A message did not come from your Sentry USB', text: `Something sent this server a message with a wrong signature. It was thrown away. New commands are refused until an admin has checked it. ${admin ? 'If you set the Sentry USB up again, or it made itself a new key, pair it again: that ends this too. Otherwise look at the audit log, then press “I have checked it”.' : ''}`.trim(), blocks: 'all', ack: admin });
  if (!fresh) {
    add({ code: 'pi_offline', title: 'The Sentry USB in the car is offline', text: 'It needs power from the car and internet (a phone hotspot or its own connection).', age: heard, blocks: 'all' });
  } else {
    if (!c.pi_on) add({ code: 'pi_control_off', title: 'Control is off on the Sentry USB', text: 'Turn it on at the Sentry USB itself: its page › Settings › Sentry Mate control.', blocks: 'all' });
    const skew = c.clock_skew_ms;
    if (c.clock_synced === false) add({ code: 'clock', title: 'The Sentry USB’s clock is not set yet', text: 'Commands are refused until it is. It sets itself within a few minutes of having internet.', blocks: 'all' });
    // (one late status alone says nothing: the server calls it off after two)
    else if (given.has('clock') && skew != null && Math.abs(skew) > SKEW_MS) add({ code: 'clock', title: `The Sentry USB’s clock is off by ${ageText(Math.abs(skew))}`, text: 'Commands are refused until it is right. It sets itself when it has internet.', blocks: 'all' });
    if (c.ble != null && c.ble !== 'connected') add({ code: 'ble_down', title: 'The Sentry USB has no Bluetooth link to the car right now', text: c.ble === 'no_key' ? 'It has no key to this car yet. Add one at the Sentry USB, with a key card.' : c.ble === 'adapter_off' ? 'Its Bluetooth is turned off.' : 'Only Wake can be tried. It connects again by itself when it can reach the car.', blocks: c.ble === 'no_key' ? 'all' : 'not-wake' });
    const g = gearNow(values, nowMs);
    if (g ? g.value !== 'P' : given.has('not_in_park')) add({ code: 'not_in_park', title: g ? `The car is ${GEARS[g.value]}` : 'The car is not in Park', text: 'Controls work only in Park.', blocks: 'not-wake' });
  }
  if (!c.server_clock_ok || given.has('server_clock')) add({ code: 'server_clock', title: 'This server’s clock is not set', text: 'Commands are refused until the server’s own clock is synced.', blocks: 'all' });
  const took = num(given.get('takeover')?.at_ms) ?? c.takeover_ms;
  if (took != null && nowMs - took < 86400000 && c.control !== 'takeover') {
    const from = admin && given.get('takeover')?.address ? ` (from ${given.get('takeover').address})` : '';
    add({ code: 'takeover', title: `The Sentry USB’s link was replaced by another connection${formatTime ? ` at ${formatTime(took)}` : ''}${from}`, text: 'If that was not the Sentry USB restarting, unpair it and pair it again.', link: 'car-control' });
  }
  return out;
}

/** What turns a button off: null (nothing) or the banner that does. `verb` 'wake' is let through a 'not-wake' one. */
export const blockedBy = (list, verb) => list.find((x) => x.blocks === 'all' || (x.blocks === 'not-wake' && verb !== 'wake')) || null;

const BLE = { connected: 'Connected', connecting: 'Connecting', no_key: 'No key', adapter_off: 'Turned off', error: 'Not connected' };

/** The line of status labels: [{ id, label, text, tone: 'live' | 'warm' | 'plain', title }]. */
export function chips(c, values, nowMs, { asleepKnown = true } = {}) {
  const fresh = isFresh(c, nowMs), out = [];
  if (c.control === 'unpaired' || c.control === 'needs_repair') {
    out.push({ id: 'control', label: 'Control', text: c.control === 'unpaired' ? 'Not paired' : 'Pair again', tone: 'warm' });
    return out;
  }
  const age = c.heard_ms != null ? ageText(nowMs - c.heard_ms) : null;
  out.push({ id: 'pi', label: 'Sentry USB', text: fresh ? `Online · ${age}` : age ? `Offline · last heard ${age} ago` : 'Offline · never heard from', tone: fresh ? 'live' : 'warm' });
  if (fresh) out.push({ id: 'ble', label: 'Bluetooth', text: c.ble === 'connected' && c.rssi != null ? `Connected (${String(c.rssi).replace('-', '−')} dBm)` : BLE[c.ble] || 'Not told yet', tone: c.ble === 'connected' ? 'live' : 'warm' });
  // the gear, else awake or asleep: the freshest of the two
  const g = gearNow(values, nowMs), a = asleepKnown ? values.asleep : null;
  const from = (p) => `${sourceText(p.source)}, ${ageText(nowMs - p.at_ms)} ago`;
  if (g && g.value !== 'P') out.push({ id: 'car', label: 'Car', text: `${GEARS[g.value].replace(/^./, (x) => x.toUpperCase())} · ${from(g)}`, tone: 'warm' });
  else if (a && a.at_ms != null && a.value === true && !(g && g.at_ms > a.at_ms)) out.push({ id: 'car', label: 'Car', text: `Asleep · ${from(a)}`, tone: 'plain' });
  else if (g) out.push({ id: 'car', label: 'Car', text: `Parked · ${from(g)}`, tone: 'live' });
  else if (a && a.at_ms != null) out.push({ id: 'car', label: 'Car', text: `Awake · ${from(a)}`, tone: nowMs - a.at_ms <= FRESH_MS ? 'live' : 'plain' });
  else if (GEAR_SEEN[values.gear_seen?.value]) out.push({ id: 'car', label: 'Car', text: `${GEAR_SEEN[values.gear_seen.value]} · ${from(values.gear_seen)}`, tone: 'plain' });
  else out.push({ id: 'car', label: 'Car', text: 'Nothing heard yet', tone: 'plain' });
  const told = c.banners.some((x) => x.code === 'clock');
  if (fresh && c.clock_synced === false) out.push({ id: 'clock', label: 'Clock', text: 'Sentry USB’s clock not set', tone: 'warm' });
  else if (fresh && told && c.clock_skew_ms != null && Math.abs(c.clock_skew_ms) > SKEW_MS) out.push({ id: 'clock', label: 'Clock', text: `Sentry USB’s clock off by ${ageText(Math.abs(c.clock_skew_ms))}`, tone: 'warm' });
  const off = c.control === 'takeover' ? 'Off: link replaced' : c.control && c.control !== 'on' ? 'Off on this server' : fresh && !c.pi_on ? 'Off on the Sentry USB' : null;
  out.push({ id: 'control', label: 'Control', text: off || 'On', tone: off ? 'warm' : 'live' });
  return out;
}

/* ------------------------------------------------------------------ a command's progress */

/** A final that says the command may have run all the same (D.3, I.5). */
const mayHaveHappened = (c) => /may have happened/i.test(c.msg || '');
/** It was cancelled here, and the Sentry USB had run it already (H.2). */
const ranAfter = (c) => c.status === 'cancelled' && !!c.late && c.late_status === 'done';

/** D.6 `no_session`: no key to the car, or the car did not take the connection. Said the same on every page. */
export const NO_SESSION = 'The Sentry USB could not connect to the car over Bluetooth, or it has no key to the car.';
const FAIL = {
  car_refused: (m) => (m ? `The car said: ${m}` : 'The car refused it.'),
  not_in_park: 'The car is not in Park.',
  gear_unknown: 'The Sentry USB could not tell whether the car is in Park, so it did nothing.',
  precondition: (m) => (m ? `Not possible now: ${m}` : 'Not possible now.'),
  control_off: 'Control is off on the Sentry USB.',
  group_off: 'This kind of command is turned off on the Sentry USB.',
  ble_down: 'The Sentry USB has no Bluetooth link to the car.',
  no_session: NO_SESSION,
  wake_failed: 'The car did not wake up.',
  timeout: 'The car did not answer the Sentry USB in time.',
  ble_error: 'The Bluetooth link to the car failed.',
  internal: 'The Sentry USB had a problem.',
  expired: 'Too late: the time for this command had passed, so it was not sent.',
  car_code_needed: 'The Sentry USB now asks for the car code.',
  car_code_wrong: 'The car code was wrong.',
  car_code_locked: 'Too many wrong car codes. Try again in 15 minutes.',
  rate_limited: 'Too many commands: the Sentry USB’s own limit is reached. Try again later.',
  busy: 'The Sentry USB is busy with another command. Try again in a moment.',
  clock_unsynced: 'The Sentry USB’s clock is not set yet.',
  clock_skew: 'The clocks of this server and the Sentry USB are too far apart.',
  changed_on_pi: 'This changed on the Sentry USB or in the car in the meantime.',
  tier_too_low: 'The Sentry USB refused it. Update Sentry Mate and the Sentry USB.',
  unknown_verb: 'This version of the Sentry USB does not know this command.',
  blocked_verb: 'The Sentry USB never does this.',
  bad_args: 'The Sentry USB could not use this command. Update Sentry Mate and the Sentry USB.',
};
/** The finals after which a car code that was sent is used up (I.3 steps 19 to 21). */
const CODE_USED = /^(rate_limited|busy|duplicate_of)/;

/** Why a final says no, in one or two sentences. */
export function failText(c, { carCodeSent = false } = {}) {
  const code = String(c.code || '');
  let t;
  if (code.startsWith('duplicate_of')) t = 'The same command was already taken a moment ago.';
  else if (code in FAIL) t = typeof FAIL[code] === 'function' ? FAIL[code](c.msg) : FAIL[code];
  else t = c.msg ? `It did not work: ${c.msg}` : 'It did not work.';
  if (carCodeSent && CODE_USED.test(code)) t += ' Wait for a new code in the app before you try again.';
  return t;
}

// (`waiting` says nothing yet: the command is done, and the car's own messages are looked at for it)
const CONFIRM = { confirmed: 'confirmed', already: 'already', reported: 'reported', unconfirmed: 'unconfirmed', in_pi_list: 'in_pi_list' };

/**
 * Where a command is: { state, tone: 'wait' | 'ok' | 'quiet' | 'warm' | 'danger', text, busy }. `state` is a word of
 * H.2's table: sending, queued, no_answer, accepted, done, already, confirmed, reported, unconfirmed, in_pi_list, failed, unknown,
 * cancelled, may_have_happened. `asleep`: the car was asleep when the command went out (it wakes first).
 */
export function progress(c, nowMs, { asleep = false, fahrenheit = false, carCodeSent = false } = {}) {
  const want = targetText(c.verb, c.args, { fahrenheit });
  const is = (state, tone, text, busy = false) => ({ state, tone, text, busy });
  const over = c.deadline_ms != null && nowMs > c.deadline_ms + UNKNOWN_MS;
  if (c.status === 'sending') return is('sending', 'wait', 'Sending…', true);
  if (c.status === 'unknown' || (LIVE.has(c.status) && over)) return is('unknown', 'warm', 'No answer in time. It may still have happened. Look at the car’s state before you try again.');
  if (c.status === 'queued') {
    if (c.sent_ms != null && nowMs - c.sent_ms > NO_ANSWER_MS) return is('no_answer', 'warm', 'No answer from the Sentry USB yet. Its link may have dropped. Waiting…', true);
    return is('queued', 'wait', 'Sent to the Sentry USB…', true);
  }
  if (c.status === 'accepted') return is('accepted', 'wait', asleep && c.verb !== 'wake' ? 'Waking the car first…' : 'The Sentry USB is sending it to the car…', true);
  if (c.status === 'cancelled') return is('cancelled', 'quiet', ranAfter(c) ? 'Cancelled, but the car had already done it (ran after cancel).' : 'Cancelled: control was turned off.');
  if (c.status === 'done') {
    const how = CONFIRM[c.confirm?.state] || null;
    if (how === 'confirmed') return is('confirmed', 'ok', `Confirmed by the car${want ? `: ${want}` : ''} (Live CAN).`);
    if (how === 'already' || (c.code === 'already' && how !== 'reported')) return is('already', 'quiet', want ? `No change needed: ${want} already.` : 'No change needed: it was like that already.');
    if (how === 'in_pi_list') return is('in_pi_list', 'ok', 'Done. It is in the Sentry USB’s list.');
    if (how === 'reported') return is('reported', 'ok', `Done${want ? `: ${want}` : ''}. Reported by the Sentry USB (Bluetooth).`);
    if (how === 'unconfirmed') return is('unconfirmed', 'warm', 'The car took it, but no live message from the car shows it yet.');
    return is('done', 'ok', 'Done. The car took it.');
  }
  if (['refused', 'failed', 'expired'].includes(c.status)) {
    if (mayHaveHappened(c)) return is('may_have_happened', 'warm', /restart/i.test(c.msg) ? 'The Sentry USB restarted during the command. It may have happened. Look at the car’s state.' : 'No reply from the car. It may have happened. Look at the car’s state.');
    return is('failed', 'danger', failText(c, { carCodeSent }));
  }
  return is('done', 'quiet', String(c.status || ''));
}

/** Whether a command still holds its group's buttons. */
export const inFlight = (c, nowMs) => c.status === 'sending' || (LIVE.has(c.status) && !(c.deadline_ms != null && nowMs > c.deadline_ms + UNKNOWN_MS));

/** What a field of the question before a command starts with: what was given before (it is asked again), else the first choice. */
export const fieldStart = (f, args = null) => {
  const had = args?.[f.name];
  return f.type === 'select' ? String(had ?? f.options[0][0]) : had ?? null;
};

const things = (about) => (about == null ? [] : [about].flat());
/** Whether two presses change the same thing of the car. */
const sameThing = (a, b) => things(a).some((x) => things(b).includes(x));

/**
 * The Idempotency-Keys of one page. A press whose answer never came may have reached the car all the same: the same
 * press again goes out with the same key, so it can't run twice. `what`: what is sent, less the steps of the person.
 *   keyFor(what)        the key to send it with
 *   lost(what, key, x)  no answer came. x: { at_ms: when it was pressed, about: what of the car it changes, before: the
 *                       ids of the commands known then }. about: a word, or a list of them (aboutOf())
 *   waiting(what)       that press { key, at_ms, about, before }, or null
 *   settled(what)       an answer came, or it is in the history: the next press is a new one
 *   answered(key)       the server has answered this key: it is never used again, not even by what replace() gives back
 *   replace(what, about)   another command about the same thing is pressed: a press of the older ones after it is meant,
 *                       not a retry, so their keys are let go. Gives back a function that keeps them after all.
 * The server knows a key for 10 minutes; a little before that it is let go here too.
 */
export function keyBook(newKey, { keepMs = 9 * 60000, now = Date.now } = {}) {
  const lost = new Map(), spent = new Set(), of = (what) => JSON.stringify(what);
  const waiting = (what) => {
    const x = lost.get(of(what));
    if (x && now() - x.at_ms < keepMs) return x;
    lost.delete(of(what));
    return null;
  };
  return {
    waiting,
    keyFor: (what) => waiting(what)?.key ?? newKey(),
    lost(what, key, { at_ms = now(), about = null, before = null } = {}) { if (!spent.has(key) && lost.get(of(what))?.key !== key) lost.set(of(what), { key, at_ms, about, before }); },
    settled(what) { lost.delete(of(what)); },
    answered(key) { spent.add(key); for (const [k, x] of lost) if (x.key === key) lost.delete(k); },
    replace(what, about) {
      const older = [...lost].filter(([k, x]) => sameThing(x.about, about) && k !== of(what));
      for (const [k] of older) lost.delete(k);
      return () => { for (const [k, x] of older) if (!lost.has(k) && !spent.has(x.key)) lost.set(k, x); };
    },
  };
}

/**
 * Whether a failed POST leaves open if it arrived: no answer at all, or a 5xx without the server's own code (a reverse
 * proxy's 502 or 504 page, api.js sentCode).
 */
export const noAnswer = (err) => err?.status === 0 || (err?.status >= 500 && !err.sentCode);

/** How long after a press it may be sent again by itself. */
const RETRY_MS = 15000;

/**
 * Sends the commands of a page, each press with its key (keyBook()). `post(path, body, opts)`: api.post.
 *   send({ path, verb, args, extra, about, before })   the 202; without an answer the same key goes out again, `tries`
 *       times in all and `waitMs` apart. `earlier_ms` in it: nothing was sent for this press, the answer is the one of
 *       the same press then, whose own answer was lost. `either` in it: this press or that one arrived, and it can't be
 *       told which (the first try of this one was lost too). extra: the steps of the person; about, before: keyBook lost().
 *       Nothing is sent again later than RETRY_MS after the press: a door must not move minutes after its button.
 *       Once another press about the same thing is made, the older one is not sent again, and its key is not used again:
 *       it could reach the server after the newer one. Without an answer its error says `superseded` then. What was on
 *       its way already can't be called back: the server takes the two in the order they arrive in.
 *   arrived({ path, verb, args }, { id, deadline_ms })   whether a command of the server's list is what a press without
 *       an answer became; its key is let go then
 *   settled(what)                                      that press was found in the history
 */
export function commandSender({ post, newKey, now = Date.now, tries = 2, waitMs = 0, alive = () => true }) {
  const keys = keyBook(newKey, { now }), going = new Set();   // going: the presses under way { about, over: a newer one was made }
  const whatOf = ({ path, verb, args }) => ({ path, verb, args });
  return {
    async send({ path, verb, args, extra = {}, about = null, before = null }) {
      const what = whatOf({ path, verb, args }), at_ms = now(), undo = keys.replace(what, about);
      const first = keys.waiting(what), key = keys.keyFor(what), me = { about, over: false };
      for (const x of going) if (sameThing(x.about, about)) x.over = true;
      going.add(me);
      try {
        for (let go = 1; ; go++) {
          try {
            const d = await post(path, { verb, args, ...extra }, { headers: { 'Idempotency-Key': key } });
            keys.answered(key);
            const again = d.replayed === true && !!first;
            return { ...d, earlier_ms: again && go === 1 ? first.at_ms : null, either: again && go > 1 };
          } catch (e) {
            if (noAnswer(e) && go < tries && alive() && now() - at_ms < RETRY_MS && !me.over) {
              if (waitMs) await new Promise((r) => setTimeout(r, waitMs));
              if (!me.over) continue;
            }
            // it may have arrived: the same press again goes out with the same key
            if (me.over) { if (noAnswer(e)) e.superseded = true; else if (e?.name !== 'AbortError') keys.answered(key); }
            else if (noAnswer(e) || e?.name === 'AbortError') keys.lost(what, key, { at_ms, about, before });
            else { keys.answered(key); undo(); }
            throw e;
          }
        }
      } finally { going.delete(me); }
    },
    arrived(press, { id, deadline_ms = null }) {
      const x = keys.waiting(whatOf(press));
      if (!x || x.before?.has(id) || (deadline_ms != null && deadline_ms <= x.at_ms)) return false;
      keys.settled(whatOf(press));
      return true;
    },
    settled: (press) => keys.settled(whatOf(press)),
  };
}

/** What a row of the Controls tab changes of the car: Lock and Unlock are two rows about one thing. */
export const aboutOf = (row) => (row.id === 'auto-secure' ? ['locked', 'doors_open'] : row.value || row.id);

/** What is said of a press that was not sent, because the same one before it had arrived. at: its time; ended: it is over. */
export const earlierText = (at, text, ended) => `Nothing new was sent: your press of ${at} had arrived. ${text}${ended ? ' Press again to send a new one.' : ''}`;

/** What is said of a press that was tried more than once, when an earlier one was lost too: one of them arrived, once. */
export const eitherText = (text) => `Your press had arrived, and was not done twice. ${text}`;

const MASKED = new Set(['pin', 'pub']);   // (args the history does not say)
/**
 * The command of `list` that a press without an answer became, or null: the same one, sent since then and not known
 * before (`known(id)`). press: { verb, args, at_ms }.
 */
export function arrived(press, list, known) {
  return list.find((c) => c.verb === press.verb && !known(c.id) && c.sent_ms != null && c.sent_ms >= press.at_ms - 2000
    && Object.entries(press.args || {}).every(([k, v]) => MASKED.has(k) || c.args?.[k] === v)) || null;
}

/**
 * Why a button is off because of a command under way, or null. `cmds`: the commands the page knows; `heardMs`: when
 * the newest status came (a fresh status ends the hold of an unknown command).
 */
export function heldBy(cmds, action, nowMs, heardMs = null) {
  for (const c of cmds) {
    if (inFlight(c, nowMs)) {
      if (c.group === action.group || c.tier === 2) return c;
    } else if (c.verb === action.verb) {
      const since = c.final_ms ?? (c.deadline_ms != null ? c.deadline_ms + UNKNOWN_MS : null);
      if (progress(c, nowMs).state === 'unknown' && since != null && nowMs - since < UNKNOWN_HOLD_MS && !(heardMs != null && heardMs > since)) return c;
    }
  }
  return null;
}

/* ------------------------------------------------------------------ what the server said no to */

const NOT_ALLOWED = {
  control_off: 'Control is off on this server.', car_off: 'Control, or this command, is off for this car.', unpaired: 'No Sentry USB is paired with this car.',
  group_not_granted: 'Your account may not use this command. An admin can allow it.', admin_only: 'Only an admin may do this.',
  t2_not_granted: 'Your account may not use commands that open the car. An admin can allow it.', expired_grant: 'Your permission for this car has ended. An admin can renew it.',
};
const REFUSED = {
  pi_offline: 'The Sentry USB in the car is offline. Nothing was sent.',
  pi_control_off: 'Control is off on the Sentry USB. Nothing was sent.',
  bad_signature: 'Nothing was sent: a message came that your Sentry USB did not sign. An admin must check it on this page first.',
  ble_down: 'The Sentry USB has no Bluetooth link to the car right now. Nothing was sent.',
  server_clock: 'This server’s clock is not set. Nothing was sent.',
  not_in_park: 'The car is not in Park. Nothing was sent.',
  busy: 'Another command is still running. Try again when it is done.',
  pending_unknown: 'The last try got no answer and may still have happened. Look at the car’s state, then try again in 2 minutes.',
  two_step_needed: 'Your settings ask for a 2FA code, but this account has no authenticator app set up. Set it up in Settings › Server and access.',
  no_car_code_slot: 'This car asks for a car code, and your account has none. An admin can add one: Settings › Car control.',
  step_failed: 'The password or the code was wrong. Nothing was sent.',
  no_such_car: 'Your account can no longer control this car.',
  session_only: 'Car control works only with your own sign-in, and this request came with another one (an Authorization header). A reverse proxy that asks for a password of its own adds that: let it leave Sentry Mate out, or open Sentry Mate without it.',
  not_paired: 'No Sentry USB is paired with this car.',
  changed_meanwhile: 'Something was changed just now. Nothing was sent. Look at the car’s state, then try again.',
  unknown_verb: 'This server does not know this command. Reload the page.',
  idempotency_mismatch: 'It arrived the first time, so nothing was sent again. Look at Recent commands.',
  network: 'This server could not be reached. The command may have been sent: look at Recent commands before you try again.',
  timeout: 'The server took too long to answer. The command may have been sent: look at Recent commands before you try again.',
  // (a reverse proxy answered for it)
  no_answer: 'This server gave no answer. The command may have been sent: look at Recent commands before you try again.',
};
// `why` of a `bad_args` -> what is wrong with the value of its field
const WHY = {
  missing: 'This is needed.', out_of_range: 'This is outside what is allowed.', not_an_integer: 'Use a whole number.', not_in_list: 'Choose one of the list.',
  bad_pin: 'A PIN is 4 digits.', bad_name: 'This name can’t be used. Use fewer characters, and only letters, digits and signs you can see.',
  bad_pub: 'This is not a public key the car can take. Copy the whole key text again.', newer_than_the_list: 'The list here is older than that. Reload the page.',
};
/**
 * What a `bad_args` (or any answer with `fields`) says about each field, in words: { field: sentence }, or null when it
 * names none. The server gives `field` and `why`: a word of its own, or a few words ("at most 32 in this car now").
 */
export function argErrors(err) {
  const d = err?.detail || {};
  const all = isObj(err?.fields) ? err.fields : typeof d.field === 'string' ? { [d.field]: d.why } : null;
  if (!all) return null;
  const say = (why) => {
    const w = String(why ?? '');
    if (w in WHY) return WHY[w];
    return /\s/.test(w) ? `${w[0].toUpperCase()}${w.slice(1)}${/[.!?]$/.test(w) ? '' : '.'}` : 'This value can’t be sent.';
  };
  return Object.fromEntries(Object.entries(all).map(([k, why]) => [k, say(why)]));
}

/**
 * The typed args of a command, put right (spaces, the usual way to write a key) and checked: { args, errors } with
 * errors { field: sentence } for what the server would not take.
 */
export function checkArgs(given) {
  const args = { ...given }, errors = {};
  if (typeof args.pin === 'string' && !/^[0-9]{4}$/.test(args.pin)) errors.pin = WHY.bad_pin;
  if (typeof args.name === 'string') {
    args.name = args.name.trim().normalize('NFC');
    if (!args.name) errors.name = 'Type a name.';
    else if ([...args.name].length > 20) errors.name = 'Use 20 characters or fewer.';
    else if (/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(args.name)) errors.name = 'The name has a character that can’t be used. Type it again.';
  }
  if (typeof args.pub === 'string') {
    // (an uncompressed P-256 point, 65 bytes, in the URL-safe alphabet without padding)
    args.pub = args.pub.replace(/\s+/g, '').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    if (!/^B[A-Za-z0-9_-]{86}$/.test(args.pub)) errors.pub = 'This is not a public key. It has 87 letters and digits, and the first one is a B.';
  }
  return { args, errors };
}

/** The words for a POST the server refused (an ApiError; `detail` is its error object). `nowMs`: the server's clock. */
export function refusal(err, nowMs = null) {
  const d = err?.detail || {};
  if (err?.superseded) return 'No answer came, and it was not sent again because you pressed another command after it. It may or may not have arrived: look at Recent commands.';
  if (err?.code === 'not_allowed') return NOT_ALLOWED[d.reason] || err.message || 'Your account may not do this.';
  if (err?.code === 'rate_limited') {
    const s = num(d.retry_after_s) ?? (num(err.retryAfterMs) != null ? Math.ceil(err.retryAfterMs / 1000) : null);
    return `Too many commands in a short time. Try again${s ? ` in ${ageText(s * 1000)}` : ' in a moment'}.`;
  }
  if (err?.code === 'clock_skew') return `${num(d.skew_ms) != null ? `The Sentry USB’s clock is off by ${ageText(Math.abs(d.skew_ms))}.` : 'The Sentry USB’s clock is not set yet.'} Nothing was sent.`;
  if (err?.code === 't2_locked') {
    const left = num(d.until_ms) != null && nowMs != null ? Math.max(60000, d.until_ms - nowMs) : null;
    return `Too many wrong tries. Commands that open the car are locked for your account${left ? ` for another ${ageText(left)}` : ' for 1 hour'}.`;
  }
  if (err?.code === 'busy' && d.verb) return `Another command is still running: “${commandName(d.verb)}”. Try again when it is done.`;
  if (err?.code === 'not_in_park' && GEARS[d.gear]) return `The car is ${GEARS[d.gear]}. Nothing was sent.`;
  if (err?.code === 'bad_args') { const e = argErrors(err); if (e) return `${Object.values(e).join(' ')} Nothing was sent.`; }
  if (err?.status >= 500 && noAnswer(err)) return REFUSED.no_answer;
  return REFUSED[err?.code] || err?.message || 'It did not work. Try again.';
}

/* ------------------------------------------------------------------ the question before a command */

const EFFECT = {
  unlock: (c) => `Anyone at the car can then open it. The Sentry USB locks it again if no door opens within ${c.pi.relock_s} seconds.`,
  'frunk-open': () => 'The frunk can’t be closed from here: someone must close it by hand.',
  'trunk-open': () => 'Make sure there is room above and behind the car.',
  'trunk-close': () => 'Make sure nobody and nothing is in the way.',
  'door-open': () => 'Make sure there is room beside the car.',
  'door-close': () => 'Make sure nobody and nothing is in the way.',
  'windows-vent': () => 'The windows stay open a little until you close them. Rain and hands can get in.',
  'sentry-off': () => 'Sentry stays off until you turn it on, or the car next leaves Park.',
  'remote-start': () => 'Anyone in the car can then drive it away without a key, for a short time.',
  homelink: () => 'This presses the car’s garage door button, which may open or close the door. Make sure nobody is in the way.',
  'charge-port-close': () => 'If someone is plugging in, it closes on the connector.',
  'charge-cable-unlatch': () => 'Anyone can then take the cable out. Charging stops.',
  'auto-secure': () => 'The powered doors close by themselves. Make sure nobody is in the way.',
  honk: () => 'People near the car will hear it.',
  flash: () => 'The lights flash for a moment.',
  'key-add': () => 'Someone must then tap a key card in the car. The new key can open the car.',
  'key-temporary': () => 'Someone must then tap a key card in the car. The new key can open the car until its time is over.',
  'key-remove': () => 'That key no longer opens the car.',
  'sw-update-schedule': () => 'The car can’t be driven while it installs.',
  'low-power-mode': () => 'Some features of the car stay off while it is on.',
};
/** The question's words: { title, text, ok, danger }. */
export function confirmText(action, carName, c, opts = {}) {
  const name = commandName(action.verb, action.args, opts);
  const bare = ['lock', 'unlock', 'set-vehicle-name'].includes(action.verb); // "Unlock Comet?", "Open the trunk of Comet?"
  const title = action.verb === 'wake' ? `Wake ${carName}?` : bare ? `${name} ${carName}?` : / (on|off)( \(fan only\))?$/.test(name) ? `${name} for ${carName}?` : `${name} on ${carName}?`;
  let text = EFFECT[action.verb]?.(c) || null;
  if (action.verb === 'tonneau' || action.verb === 'sunroof') text = action.args.action === 'close' ? 'Make sure nothing is in the way.' : 'It stays open until you close it.';
  if (action.verb === 'climate-keeper' && action.args.mode === 'dog') text = 'Climate stays on for an animal in the car. Cabin temperature alerts depend on the car: check on it yourself.';
  return { title, text, ok: name, danger: action.tier >= 2 };
}

/* ------------------------------------------------------------------ the footer */

/** B.7, in words. */
export const KILL_TEXT = 'To cut off the Sentry USB completely: on the car’s screen, Controls › Locks, remove the “Sentry USB” key.';

/** What risky commands ask for now, and what each step that is off leaves open: { line, risks: [text] } (B.6). */
export function stepsText(c) {
  const on = [c.steps.password && 'your password', c.steps.code && 'your 2FA code', c.steps.car_code && 'the car code'].filter(Boolean);
  const list = on.length > 1 ? `${on.slice(0, -1).join(', ')} and ${on.at(-1)}` : on[0];
  const risks = [];
  if (!c.steps.password) risks.push('Password not asked: anyone at a browser or phone where you are signed in, or with a stolen sign-in, can open the car.');
  if (!c.steps.code) risks.push('2FA code not asked: anyone with your sign-in (and your password, if it is asked for) can open the car.');
  if (!c.steps.car_code) risks.push('Car code not asked: this server, or anyone who takes it over, can send every command that is on for the car, unlock included.');
  return { line: on.length ? `Commands that open the car, or turn Sentry off, ask for a confirmation and ${list}.` : 'Commands that open the car, or turn Sentry off, ask for a confirmation only.', risks };
}

/* ------------------------------------------------------------------ the Sentry USB's own log */

/** An entry of the Sentry USB's log in words: { what, result, tone }. */
export function piLogText(e, opts) {
  const s = { done: ['Done', 'ok'], refused: ['Refused', 'warm'], failed: ['Failed', 'warm'], expired: ['Too late', 'warm'], cancelled: ['Cancelled', 'quiet'] }[e.status];
  switch (e.kind) {
    case 'cmd': return { what: commandName(e.verb, e.args, opts), result: s ? s[0] + (e.status !== 'done' && FAIL[e.code] && typeof FAIL[e.code] === 'string' ? `: ${FAIL[e.code]}` : '') : 'Unreadable entry', tone: s ? s[1] : 'warm' };
    case 'relock':
      if (e.dropped) return { what: 'Lock the car again by itself', result: 'Dropped. The car may be unlocked.', tone: 'danger' };
      return { what: 'Lock the car again by itself', result: e.status === 'done' ? 'Locked' : 'Failed. The car may be unlocked.', tone: e.status === 'done' ? 'ok' : 'danger' };
    case 'dropped': return { what: 'Messages it did not accept', result: `${num(e.count) ?? 'Some'} ignored`, tone: 'warm' };
    case 'kill': return { what: { master_off: 'Control turned off at the Sentry USB', queue_dropped: 'Waiting changes dropped', cancel: 'Commands cancelled', unpaired: 'Unpaired' }[e.what] || 'Commands stopped', result: Array.isArray(e.ids) && e.ids.length ? `${e.ids.length + (num(e.more) || 0)} stopped` : '', tone: 'quiet' };
    case 'pair': return { what: { paired: 'Paired with this server', unpaired: 'Unpaired', pi_key_new: 'New key made', reset: 'Reset at the Sentry USB' }[e.what] || 'Pairing changed', result: '', tone: 'quiet' };
    case 'rotate': return { what: 'This server’s command key changed', result: '', tone: 'quiet' };
    case 'car_code': return { what: { slot_added: 'A car code was added', slot_removed: 'A car code was removed', locked: 'A car code was locked after wrong tries', switch_on: 'Car code turned on', switch_off: 'Car code turned off' }[e.what] || 'Car codes changed', result: '', tone: e.what === 'locked' ? 'warm' : 'quiet' };
    case 'boot': return { what: 'The Sentry USB started', result: typeof e.version === 'string' ? `Version ${e.version}` : '', tone: 'quiet' };
    case 'sched': return { what: 'Schedules changed', result: { pi: 'On the Sentry USB', car: 'In the car', app: 'In the Tesla app', sm: 'From here' }[e.origin] || '', tone: 'quiet' };
    default: return { what: 'Unreadable entry', result: '', tone: 'warm' };
  }
}

/* ------------------------------------------------------------------ what the page lists */

/** The args of an action of the kinds that are not plain buttons (see SECTIONS). */
export function argsOf(row, value, seat = null) {
  if (row.kind === 'seat') return row.arg2 ? { door: seat } : row.verb === 'auto-seat-climate' ? { seat, on: value } : { seat, level: value };
  if (row.arg === 'driver_dc') return { driver_dc: value, passenger_dc: value };
  if (row.arg === 'cop') return value === 'fan_only' ? { on: true, fan_only: true } : { on: value === 'on' };
  return { [row.arg]: value };
}

/**
 * What the car surely does not have: { has(verb), seat(id) }. car: an item of GET /cars (model, year); seen: what its own
 * configuration says (GET /cars/{car}/control/last-known, `fitted`). Only what no car of the model and year was built
 * with counts: whatever is not certain stays.
 */
export function equipmentOf(car, seen = null) {
  const name = String(car?.model || ''), y = num(car?.year);
  const m = /^Model ([3SXY])\b/i.exec(name)?.[1].toUpperCase() || (/^Cybertruck\b/i.test(name) ? 'C' : null);
  const upTo = (model, year) => m === model && y != null && y <= year;
  const none = new Set();
  if (m === '3' || m === 'Y') for (const v of ['door-open', 'door-close', 'auto-secure']) none.add(v);   // no powered doors
  // (the Model S lost its sunroof before the 2021 one; no other car had one that opens)
  if ((m && m !== 'S') || (m === 'S' && y >= 2021)) none.add('sunroof');
  if (m && m !== 'C') none.add('tonneau');
  // (seat cooling came with the Model 3 that some countries got late in 2023, and with the Model Y of 2025)
  if (upTo('3', 2022) || upTo('Y', 2024)) none.add('seat-cooler');
  if (upTo('3', 2022)) none.add('bioweapon-mode');
  if (seen?.homelink === false) none.add('homelink');
  const third = !(m === '3' || m === 'Y' || m === 'C'), rear = seen?.rear_seat_heat !== false;
  return { has: (verb) => !none.has(verb), seat: (id) => (id.startsWith('3') ? third : id.startsWith('r') ? rear : true) };
}

/**
 * The sections with only what the account may use and the car has (car: equipmentOf()): rows without a usable action go, and
 * sections without a row.
 */
export function sectionsFor(may, car = null) {
  const verbs = (may || []).filter((v) => !car || car.has(v.verb));
  const has = (verb) => verbs.some((v) => v.verb === verb);
  return SECTIONS.map((s) => ({ ...s, rows: s.rows.map((row) => {
    const r = car && row.kind === 'seat' && !row.arg2 ? { ...row, seats: row.seats.filter(([id]) => car.seat(id)) } : row;
    if (r.actions) { const actions = r.actions.filter((a) => actionOf(verbs, a.verb, a.args)); return actions.length ? { ...r, actions } : null; }
    if (r.arg2) { const levels = r.levels.filter(([v]) => has(v)); return levels.length ? { ...r, levels } : null; }
    if (r.kind === 'choice') { const options = r.options.filter(([v]) => actionOf(verbs, r.verb, argsOf(r, v))); return options.length ? { ...r, options } : null; }
    return has(r.verb) ? r : null;
  }).filter(Boolean) })).filter((s) => s.rows.length);
}

/** The row of the page a command belongs to (its id), or null: where its progress is shown. */
export function rowOf(verb, args = {}) {
  for (const s of SECTIONS) for (const r of s.rows) {
    if (r.actions?.some((a) => a.verb === verb && Object.entries(a.args).every(([k, v]) => args?.[k] === v))) return r.id;
    if (r.arg2 ? r.levels.some(([v]) => v === verb) : r.verb === verb) return r.id;
  }
  return null;
}

/** How a command of the history ended, in a few words: { text, tone, how }; `how`: what confirmed it, or null. */
export function resultWords(c, nowMs) {
  const p = progress(c, nowMs);
  const how = { confirmed: 'Confirmed by Live CAN', reported: 'Reported by the Sentry USB', unconfirmed: 'Not seen on Live CAN', in_pi_list: 'In the Sentry USB’s list' }[p.state] || null;
  const text = { confirmed: 'Done', reported: 'Done', unconfirmed: 'Done', in_pi_list: 'Done', done: 'Done', already: 'No change needed', cancelled: ranAfter(c) ? 'Ran after it was cancelled' : 'Cancelled', unknown: 'No answer. It may have happened.', may_have_happened: 'May have happened', queued: 'Sent', no_answer: 'Sent, no answer yet', accepted: 'On its way to the car', sending: 'Sending' }[p.state];
  return { text: text || (p.state === 'failed' ? failText(c) : p.text), tone: p.tone, how };
}
/** 'Daniel', 'Schedule: Warm the cabin', or null when the server does not say who. */
export const actorText = (c) => (c.actor_kind === 'sched' ? `Schedule: ${c.actor || 'removed'}` : c.actor || (c.actor_hidden ? 'Another account' : c.actor_kind ? 'A removed account' : null));
