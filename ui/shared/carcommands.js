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
//   rangeOf()     a slider: its ends, its steps, and the person's units (°F, km/h) to the car's and back
//   rowValue()    what a row says the car is doing now, and where that comes from
//   whyOff()      why one button is off although commands go through; limitOf() which limit is used up, and until when
//   purposeText() the line under the page's title
//   equipmentOf() what a car surely lacks, by its model, its year and its own configuration: those commands are not shown
//   sectionsFor(), rowOf(), argsOf()   the page's rows for what an account may use, and where a command belongs
// The words are for someone who is not technical: the Pi is "the Sentry USB" in them.

/** A status this much older than now is no longer fresh: the Sentry USB counts as offline (D.7). */
export const FRESH_MS = 75000;
/** No answer from the Sentry USB after this long: say so (H.2). */
export const NO_ANSWER_MS = 3000;
/** A final may come this long after a command's deadline: the Sentry USB reads the car's state once more before it. */
export const GRACE_MS = 10000;
/** No final this long after the deadline, and the server has not given it up either: unknown (it waits about a minute). */
export const UNKNOWN_MS = 75000;
/** A command that waits for the one before it and is still there after this: the server said nothing more of it. */
const WAITED_MS = 45000;
/** An unknown command's verb can be sent again after this (H.2). */
export const UNKNOWN_HOLD_MS = 120000;
/** A live CAN gear is taken as the car's gear now for this long. */
const CAN_GEAR_MS = 30000;
/** Clocks further apart than this stop commands (D.4). */
const SKEW_MS = 3000;

const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const capital = (t) => t.replace(/^./, (c) => c.toUpperCase());
/** ['a', 'b', 'c'] -> 'a, b and c'. */
const listed = (x) => (x.length > 1 ? `${x.slice(0, -1).join(', ')} and ${x.at(-1)}` : x[0] || '');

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

// a row of a section: { id, label, hint, tip (said where no value is known), value (a state key: what it shows now), also (one more, shown after it), about (what of the
//                        car it changes, where no value says it), kind, actions, more, short }
//   kind      'buttons' (default) | 'range' (a slider and Set; its actions are buttons beside it) | 'choice' (a list and Set) | 'seat'
//   actions   [{ verb, args, label, danger }]; for the other kinds `verb` and what makes the args
//   more      rarely used: folded, and named in the fold's line by `short`
const b = (verb, label, args = {}, opt = {}) => ({ verb, label, args, ...opt });
const onOff = (verb) => [b(verb, 'On', { on: true }), b(verb, 'Off', { on: false })];
export const SEATS = Object.freeze([['fl', 'Front left'], ['fr', 'Front right'], ['rl', 'Rear left'], ['rc', 'Rear middle'], ['rr', 'Rear right'], ['3l', 'Third row left'], ['3r', 'Third row right']]);
const LEVELS = [[0, 'Off'], [1, 'Low'], [2, 'Medium'], [3, 'High']];
const DOORS = [['driver_front', 'Driver front'], ['passenger_front', 'Passenger front'], ['driver_rear', 'Driver rear'], ['passenger_rear', 'Passenger rear']];
const KEY_ROLES = [['driver', 'Driver'], ['charging_manager', 'Charging manager'], ['vehicle_monitor', 'View only']];
const KEY_FORMS = [['ios_device', 'iPhone'], ['android_device', 'Android phone'], ['cloud_key', 'Cloud key']];
// (a stop goes over the internet and Bluetooth: it is no emergency stop)
const STOP_HINT = 'Stop takes a few seconds. The button at the car is the sure way.';
const pinField = { name: 'pin', label: 'PIN (4 digits)', type: 'pin' };
const pubField = { name: 'pub', label: 'Public key', type: 'text', hint: 'The text the app or device gives you: 87 letters and digits, the first one a B.' };
const roleField = { name: 'role', label: 'What the key may do', type: 'select', options: KEY_ROLES };
const formField = { name: 'form', label: 'What the key is', type: 'select', options: KEY_FORMS };

/**
 * Every section of the tab, in page order. Each thing of the car stands in one row. Unlock is in another section than Lock, and
 * last there (docs/car-control.md, H.2).
 */
export const SECTIONS = Object.freeze([
  { id: 'security', title: 'Lock and Sentry', icon: 'lock', rows: [
    { id: 'lock', label: 'Lock the car', value: 'locked', also: 'doors_open', actions: [b('lock', 'Lock')] },
    { id: 'sentry', label: 'Sentry Mode', value: 'sentry_on', actions: [b('sentry-on', 'On'), b('sentry-off', 'Off')] },
    { id: 'auto-secure', label: 'Close everything and lock', tip: 'Closes the powered doors, then locks', actions: [b('auto-secure', 'Close and lock')] },
    { id: 'guest', label: 'Guest mode', tip: 'Hides your personal data on the car’s screen', value: 'guest_on', actions: onOff('guest-mode') },
    { id: 'p2d', label: 'PIN to drive', tip: 'A PIN before anybody can drive', value: 'p2d_on', actions: [b('pin-to-drive', 'On', { on: true }, { fields: [pinField] }), b('pin-to-drive', 'Off', { on: false }, { fields: [pinField] }), b('pin-to-drive-reset', 'Remove the PIN')] },
  ] },
  { id: 'access', title: 'Doors, trunk and windows', icon: 'car', rows: [
    { id: 'frunk', label: 'Frunk', value: 'frunk_open', actions: [b('frunk-open', 'Open')] },
    { id: 'trunk', label: 'Trunk', hint: STOP_HINT, value: 'trunk_open', actions: [b('trunk-open', 'Open'), b('trunk-close', 'Close'), b('trunk-stop', 'Stop')] },
    { id: 'windows', label: 'Windows', value: 'windows_open', actions: [b('windows-vent', 'Open a little'), b('windows-close', 'Close')] },
    { id: 'door', label: 'Powered doors', value: 'doors_open', kind: 'seat', arg2: 'door', seats: DOORS, levels: [['door-open', 'Open'], ['door-close', 'Close']] },
    { id: 'sunroof', label: 'Sunroof', value: 'sunroof_pct', actions: [b('sunroof', 'Vent', { action: 'vent' }), b('sunroof', 'Open', { action: 'open' }), b('sunroof', 'Close', { action: 'close' })] },
    { id: 'tonneau', label: 'Bed cover', hint: STOP_HINT, value: 'tonneau_open', actions: [b('tonneau', 'Open', { action: 'open' }), b('tonneau', 'Close', { action: 'close' }), b('tonneau', 'Stop', { action: 'stop' })] },
    { id: 'homelink', label: 'Garage door (HomeLink)', tip: 'Presses the car’s own garage door button', actions: [b('homelink', 'Press')] },
    { id: 'remote-start', label: 'Driving without a key', tip: 'For someone who has no key or phone with them', value: 'drive_enabled', actions: [b('remote-start', 'Allow')] },
    // the far end of the section, on its own (H.2)
    { id: 'unlock', label: 'Unlock the car', tip: 'Locks again by itself if no door opens', about: 'locked', apart: true, actions: [b('unlock', 'Unlock', {}, { danger: true })] },
  ] },
  { id: 'climate', title: 'Climate', icon: 'thermo', rows: [
    { id: 'climate', label: 'Climate', value: 'hvac_on', actions: [b('climate-on', 'On'), b('climate-off', 'Off')] },
    { id: 'temp', label: 'Temperature', value: 'set_dc', kind: 'range', verb: 'climate-set-temp', arg: 'driver_dc', unit: 'temp', hint: 'Both front seats' },
    { id: 'defrost', label: 'Defrost at full power', value: 'defrost_on', actions: onOff('defrost-max') },
    // (the car's own; the warm-up of the Sentry USB is on Schedules)
    { id: 'precond', label: 'Battery preconditioning', hint: 'Now, by the car itself', value: 'precond_on', actions: onOff('battery-precondition') },
    { id: 'keeper', label: 'Keep climate on after leaving', tip: 'Also for a dog or a night in the car', value: 'keeper', kind: 'choice', verb: 'climate-keeper', arg: 'mode', options: [['off', 'Off'], ['keep', 'Keep'], ['dog', 'Dog Mode'], ['camp', 'Camp Mode']] },
    { id: 'cop', label: 'Cabin overheat protection', tip: 'Keeps a parked car from getting too hot', value: 'cop', kind: 'choice', verb: 'cabin-overheat', arg: 'cop', options: [['off', 'Off'], ['on', 'On'], ['fan_only', 'Fan only']] },
    { id: 'cop-temp', label: 'Overheat protection starts at', tip: 'How warm the parked car may get', value: 'cop_level', kind: 'choice', verb: 'cop-temp', arg: 'level', options: [['low', 'Low'], ['medium', 'Medium'], ['high', 'High']] },
    { id: 'bioweapon', label: 'Bioweapon Defense Mode', tip: 'Cleans the air with the fan at full power', value: 'bioweapon', actions: onOff('bioweapon-mode') },
  ] },
  { id: 'charging', title: 'Charging', icon: 'bolt', rows: [
    { id: 'charge', label: 'Charging', value: 'charging', actions: [b('charge-start', 'Start'), b('charge-stop', 'Stop')] },
    { id: 'limit', label: 'Charge limit', value: 'limit_pct', kind: 'range', verb: 'set-charge-limit', arg: 'pct', unit: 'pct' },
    { id: 'amps', label: 'Charging current', value: 'amps', kind: 'range', verb: 'set-charging-amps', arg: 'amps', unit: 'amps' },
    { id: 'port', label: 'Charge port', value: 'charge_port_open', actions: [b('charge-port-open', 'Open'), b('charge-port-close', 'Close')] },
    { id: 'cable', label: 'Charge cable', value: 'cable_latched', actions: [b('charge-cable-unlatch', 'Release')] },
  ] },
  { id: 'seats', title: 'Seats and wheel', icon: 'steer', rows: [
    { id: 'seat-heat', label: 'Seat heating', tip: 'Choose a seat, then how warm', kind: 'seat', verb: 'seat-heater', seats: SEATS, levels: LEVELS },
    { id: 'wheel', label: 'Steering wheel heating', tip: 'Warms the steering wheel', value: 'wheel_heat', actions: onOff('steering-heater') },
    { id: 'seat-cool', label: 'Seat cooling', tip: 'Choose a seat, then how cool', kind: 'seat', verb: 'seat-cooler', seats: SEATS.slice(0, 2), levels: LEVELS },
    { id: 'seat-auto', label: 'Automatic seat climate', tip: 'The car chooses heating and cooling itself', kind: 'seat', verb: 'auto-seat-climate', seats: SEATS.slice(0, 2), levels: [[true, 'On'], [false, 'Off']] },
  ] },
  { id: 'media', title: 'Horn, lights and music', icon: 'signals', rows: [
    { id: 'alert', label: 'Find the car', tip: 'Where the car stands, it blinks or beeps', actions: [b('flash', 'Flash lights'), b('honk', 'Honk')] },
    { id: 'play', label: 'Playback', tip: 'The music in the car', actions: [b('media-prev', 'Previous'), b('media-toggle', 'Play or pause'), b('media-next', 'Next')] },
    { id: 'volume', label: 'Volume', tip: 'The music in the car', value: 'volume', kind: 'range', verb: 'volume', arg: 'abs_x10', unit: 'volume', actions: [b('volume', 'Quieter', { delta: -1 }), b('volume', 'Louder', { delta: 1 })] },
    { id: 'fav', label: 'Favorites', tip: 'The favorites of the car’s player', actions: [b('media-fav-prev', 'Previous'), b('media-fav-next', 'Next')] },
  ] },
  { id: 'admin', title: 'Software and car settings', icon: 'settings', rows: [
    { id: 'update', label: 'Software update', value: 'update_state', actions: [b('sw-update-schedule', 'Install', {}, { fields: [{ name: 'offset_s', label: 'Start', type: 'select', choose: 'Choose a time', options: [['0', 'Now'], ['3600', 'In 1 hour'], ['7200', 'In 2 hours'], ['21600', 'In 6 hours'], ['43200', 'In 12 hours'], ['86400', 'In 24 hours']], number: true }] }), b('sw-update-cancel', 'Cancel the update')] },
    { id: 'valet', label: 'Valet mode', tip: 'Slower, with the frunk and glovebox locked', short: 'valet mode', value: 'valet_on', actions: [b('valet-mode', 'On', { on: true }, { fields: [pinField] }), b('valet-mode', 'Off', { on: false }, { fields: [{ ...pinField, label: 'PIN (4 digits), if it has one', optional: true }] }), b('valet-reset-pin', 'Remove its PIN')], more: true },
    { id: 'speed-limit-on', label: 'Speed limit mode', tip: 'The car drives no faster than the limit below', value: 'limit_on', actions: [b('speed-limit-activate', 'On', {}, { fields: [pinField] }), b('speed-limit-deactivate', 'Off', {}, { fields: [pinField] }), b('speed-limit-clear-pin', 'Remove its PIN', {}, { fields: [pinField] })], more: true },
    { id: 'speed-limit', label: 'Speed limit', tip: 'For speed limit mode', short: 'speed limit', value: 'limit_mph', kind: 'range', verb: 'speed-limit-set', arg: 'mph', unit: 'mph', more: true },
    { id: 'low-power', label: 'Low power mode', tip: 'Saves battery while parked', short: 'low power mode', value: 'low_power', actions: onOff('low-power-mode'), more: true },
    { id: 'accessory', label: 'Keep accessory power on', tip: 'Power in the sockets while parked', short: 'accessory power', value: 'keep_acc', actions: onOff('keep-accessory'), more: true },
    { id: 'rename', label: 'Name in the car', tip: 'As it shows on its screen and in the Tesla app', short: 'name', actions: [b('set-vehicle-name', 'Rename', {}, { fields: [{ name: 'name', label: 'New name', type: 'text', max: 20, hint: 'Up to 20 characters. It shows on the car’s screen and in the Tesla app.' }] })], more: true },
    { id: 'keys', label: 'Car keys', tip: 'Add or remove a key of the car', short: 'car keys', actions: [b('key-add', 'Add', {}, { fields: [pubField, roleField, formField] }), b('key-temporary', 'Add for a time', {}, { fields: [pubField, roleField, formField, { name: 'seconds', label: 'For how long', type: 'select', number: true, options: [['3600', '1 hour'], ['14400', '4 hours'], ['86400', '1 day'], ['259200', '3 days'], ['604800', '1 week']] }] }), b('key-remove', 'Remove', {}, { fields: [pubField] })], more: true },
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
  'speed-limit-set': 'Set the speed limit', 'speed-limit-activate': 'Turn speed limit mode on', 'speed-limit-deactivate': 'Turn speed limit mode off', 'speed-limit-clear-pin': 'Remove the speed limit PIN',
  'valet-reset-pin': 'Remove the valet PIN', 'pin-to-drive-reset': 'Remove the PIN to drive', 'sw-update-schedule': 'Install the software update', 'sw-update-cancel': 'Cancel the software update',
  'set-vehicle-name': 'Rename', 'key-add': 'Add a car key', 'key-remove': 'Remove a car key', 'key-temporary': 'Add a car key for a time',
  'sched-add': 'Add a schedule', 'sched-edit': 'Change a schedule', 'sched-delete': 'Delete a schedule', 'warmup-set': 'Change automatic warm-up', 'warmup-test-start': 'Start heating the battery', 'warmup-test-stop': 'Stop heating the battery',
  ping: 'Check the link', cancel: 'Cancel commands', 'log-sync': 'Read the Sentry USB’s log', 'log-push-now': 'Get the Sentry USB’s logs', 'rotate-key': 'Change the command key',
};
const ON_OFF = {
  'defrost-max': 'defrost', 'battery-precondition': 'battery preconditioning', 'steering-heater': 'steering wheel heating', 'bioweapon-mode': 'Bioweapon Defense Mode',
  'guest-mode': 'guest mode', 'keep-accessory': 'accessory power', 'low-power-mode': 'low power mode', 'valet-mode': 'valet mode', 'pin-to-drive': 'PIN to drive',
};
// what is said of a command whose args are not known, where its name alone would say something wrong
const BARE = {
  'seat-heater': 'Change seat heating', 'seat-cooler': 'Change seat cooling', 'auto-seat-climate': 'Change automatic seat climate',
  'climate-keeper': 'Change keeping climate on', 'cabin-overheat': 'Change cabin overheat protection', 'cop-temp': 'Change the cabin overheat temperature',
};
const nameOf = (list, k) => (list.find(([v]) => String(v) === String(k)) || [null, String(k ?? '')])[1];
const deg = (dc, fahrenheit) => (fahrenheit ? `${Math.round((dc / 10) * 1.8 + 32)} °F` : `${(dc / 10).toFixed(1)} °C`);
// (the car takes whole miles an hour: the number is what one of them is)
const speed = (mph, km) => (km ? `${Math.round(mph * 1.609344)} km/h` : `${mph} mph`);
/** Where cabin overheat protection starts, in °C: the car's three steps. */
const COP_C = { low: 30, medium: 35, high: 40 };
const copText = (v, fahrenheit) => (COP_C[v] ? `${capital(v)} (${fahrenheit ? `${COP_C[v] * 1.8 + 32} °F` : `${COP_C[v]} °C`})` : null);

/** What a command does, in a few words: commandName('set-charge-limit', { pct: 80 }) -> 'Set the charge limit to 80%'. */
export function commandName(verb, args = {}, { fahrenheit = false, km = false } = {}) {
  const a = isObj(args) ? args : {};
  if (ON_OFF[verb]) return typeof a.on === 'boolean' ? `Turn ${ON_OFF[verb]} ${a.on ? 'on' : 'off'}` : `Change ${ON_OFF[verb]}`;
  // (the Sentry USB's own log has no args)
  if (!Object.keys(a).length && BARE[verb]) return BARE[verb];
  const seat = () => nameOf(SEATS, a.seat).toLowerCase();
  switch (verb) {
    case 'set-charge-limit': return num(a.pct) != null ? `Set the charge limit to ${a.pct}%` : NAMES[verb];
    case 'set-charging-amps': return num(a.amps) != null ? `Set the charging current to ${a.amps} A` : NAMES[verb];
    case 'climate-set-temp': return num(a.driver_dc) != null ? `Set the temperature to ${deg(a.driver_dc, fahrenheit)}` : NAMES[verb];
    case 'speed-limit-set': return num(a.mph) != null ? `Set the speed limit to ${speed(a.mph, km)}` : NAMES[verb];
    case 'seat-heater': return `${seat()} seat heating: ${nameOf(LEVELS, a.level).toLowerCase()}`.replace(/^./, (c) => c.toUpperCase());
    case 'seat-cooler': return `${seat()} seat cooling: ${nameOf(LEVELS, a.level).toLowerCase()}`.replace(/^./, (c) => c.toUpperCase());
    case 'auto-seat-climate': return `${seat()} seat: automatic climate ${a.on === false ? 'off' : 'on'}`.replace(/^./, (c) => c.toUpperCase());
    case 'climate-keeper': return { off: 'Turn off keeping climate on', keep: 'Keep climate on', dog: 'Turn Dog Mode on', camp: 'Turn Camp Mode on' }[a.mode] || 'Keep climate on after leaving';
    case 'cabin-overheat': return a.on === false ? 'Turn cabin overheat protection off' : a.fan_only ? 'Turn cabin overheat protection on (fan only)' : 'Turn cabin overheat protection on';
    case 'cop-temp': return a.level ? `Start cabin overheat protection at ${(copText(a.level, fahrenheit) || a.level).replace(/^./, (c) => c.toLowerCase())}` : BARE[verb];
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
// the commands that work on a sleeping car as it is, and those the car refuses then; every other one wakes it first (the registry's
// wake rule; tests/carcommands.test.js holds the two together)
const NO_WAKE = new Set(['lock', 'unlock', 'auto-secure', 'remote-start', 'frunk-open', 'trunk-open', 'trunk-close', 'trunk-stop', 'door-open', 'door-close', 'tonneau', 'sentry-off', 'key-add', 'key-remove', 'key-temporary']);
const NOT_ASLEEP = new Set(['media-toggle', 'media-next', 'media-prev', 'media-fav-next', 'media-fav-prev', 'volume']);
/** What a command does to a sleeping car: 'wakes' it first, is 'refused', or 'works' as it is. */
export const onSleeping = (verb) => (NOT_ASLEEP.has(verb) ? 'refused' : NO_WAKE.has(verb) ? 'works' : 'wakes');
const isStop = (verb, args) => verb === 'trunk-stop' || (verb === 'tonneau' && args?.action === 'stop');
/** Lock and the stops go before everything that waits, and no limit of the car holds them. */
const goesFirst = (verb, args) => verb === 'lock' || isStop(verb, args);
/** What is pressed several times in a row: each press is a command of its own. */
const INROW = /^(volume$|media-|seat-|auto-seat-)/;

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
  // the groups its own switches leave on; 'basic' (wake) goes with any other but the schedules (E.4). Without a status nothing
  // is told, so nothing is hidden; with none of them on (as right after pairing) a banner says so, and nothing is hidden either
  const told = Array.isArray(pi.allow) && (pi.version != null || !!piVerbs || pi.allow.length > 0);
  const allow = new Set(told ? pi.allow : []);
  const rows = (Array.isArray(d?.verbs) ? d.verbs : []).filter((v) => isObj(v) && typeof v.verb === 'string' && (!piVerbs || piVerbs.has(v.verb)));
  const offThere = (v) => allow.size > 0 && v.group != null && (v.group === 'basic' ? ![...allow].some((g) => g !== 'schedules') : !allow.has(v.group));
  const most = isObj(d?.limits) ? d.limits : {};
  const left = (n, next) => (num(n) == null ? null : { left: n, next_ms: num(next) });
  return {
    role: d?.role || 'viewer',
    // what the account may use, less what this Sentry USB's version does not know (J.8)
    verbs: rows.filter((v) => !offThere(v)),
    // groups the account may use that are switched off on the Sentry USB itself
    off_groups: [...new Set(rows.filter(offThere).map((v) => v.group))].filter((g) => g !== 'basic'),
    // heard, and none of its groups is on
    pi_none: told && !allow.size,
    // one of what it may use opens the car or turns Sentry off (also where the Sentry USB's own switch is off now); null: no list came
    has_risky: Array.isArray(d?.verbs) ? d.verbs.some((v) => (v?.tier ?? 0) >= 2) : null,
    // how many may go now, and when the next one may: only where the Sentry USB is of an older version, which takes so many a minute (else null)
    limits: { car: left(most.car_left, most.car_next_ms) },
    locked_until_ms: num(most.steps_locked_until_ms),
    driver_right: typeof d?.driver_right === 'boolean' ? d.driver_right : null,
    steps: { password: !!steps.password, code: !!steps.code, car_code: !!steps.car_code, slot: steps.car_code_slot !== false, by_admin: Array.isArray(steps.set_by_admin) ? steps.set_by_admin : [], outside: steps.outside === true, outside_password: steps.outside_password === true },
    heard_ms: heard,
    online: r.online !== false && heard != null,
    ble: r.ble ?? null,
    // (why there is no link, and why it runs no schedules, where the Sentry USB says it)
    ble_why: r.ble_why ?? null,
    sched_off: r.sched_off ?? null,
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
  // (an older server's event has no reason: the old one was of the link as it was)
  if ('ble_why' in ev) out.ble_why = ev.ble_why; else if (out.ble !== c.ble) out.ble_why = null;
  if ('sched_off' in ev) out.sched_off = ev.sched_off;
  if ('control_on' in ev) out.pi_on = ev.control_on !== false;
  if ('car_code_required' in ev) out.pi = { ...c.pi, car_code: !!ev.car_code_required };
  // (one that this page knows may be put away already: only a newer one is news)
  if (num(ev.takeover_ms) != null && !(ev.takeover_ms <= c.takeover_ms)) {
    out.takeover_ms = ev.takeover_ms;
    out.banners = [...c.banners.filter((x) => x.code !== 'takeover'), { code: 'takeover', at_ms: ev.takeover_ms }];
  }
  if ('bad_signature_ms' in ev) {
    const at = num(ev.bad_signature_ms), rest = out.banners.filter((x) => x.code !== 'bad_signature');
    out.banners = at == null ? rest : [...rest, { code: 'bad_signature', at_ms: at }];
  }
  return out;
}

/**
 * The values of the Overview's Now a control can show beside its button, as { key: { value, source, at_ms } } with the
 * keys of `car_state`: live CAN frames, the car's logs or the Tesla API, whichever the Now has.
 */
export function nowValues(now, { driverRight = null } = {}) {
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
  // (the car's own messages also say "on" while only cabin overheat protection runs: the control answer and the logs tell the two
  // apart, so from here only another input's word)
  if (!['smo', 'smo_live'].includes(f.climate?.sources?.[0]?.kind)) put('hvac_on', f.climate, (v) => ({ on: true, precondition: true, off: false }[v] ?? null));
  put('keeper', f.keep_climate, (v) => ({ off: 'off', on: 'keep', dog: 'dog', camp: 'camp' }[v] ?? null));
  put('keep_acc', f.accessory_power, bool);
  // (the Tesla API's is the cabin's, so only a message of the car itself)
  if (['smo', 'smo_live'].includes(f.battery_preconditioning?.sources?.[0]?.kind)) put('precond_on', f.battery_preconditioning, bool);
  put('trunk_open', f.trunk, bool);
  put('frunk_open', f.frunk, bool);
  put('charge_port_open', f.charge_port_open, bool);
  // an open one is said as soon as one is, with the newest time; "all closed" only once each of the four says so, with the oldest
  const doors = [['fl', 'Front left'], ['fr', 'Front right'], ['rl', 'Rear left'], ['rr', 'Rear right']].map(([k, name]) => ({ name, ...f.doors?.[k] }));
  const open = doors.filter((d) => d.value === true && num(d.at_ms) != null), by = (list, newest) => list.reduce((x, d) => ((newest ? d.at_ms > x.at_ms : d.at_ms < x.at_ms) ? d : x));
  if (open.length) put('doors_open', by(open, true), () => open.map((d) => d.name));
  else if (doors.every((d) => d.value === false && num(d.at_ms) != null)) put('doors_open', by(doors, false), () => 0);
  put('limit_pct', c.limit_pct, (v) => Math.round(v));
  // (whether a cable is in: the car's own word of it, which the latch is not)
  put('plugged', c.plugged, bool);
  put('charging', c.status, (v) => (typeof v === 'string' ? v === 'charging' : null));
  // the driver's side; where nobody says which that is, only a temperature that both sides have
  const left = now.setpoint_left_c, right = now.setpoint_right_c;
  if (driverRight != null || left?.value === right?.value || right?.value == null) put('set_dc', driverRight === true ? right : left, (v) => Math.round(v * 10));
  // what no CAN message carries, from the Tesla account or TeslaFi
  const o = now.off_can || {};
  put('locked', o.locked, bool);
  put('windows_open', o.windows_open, bool);
  put('sunroof_pct', o.sunroof_pct, (v) => Math.round(v));
  put('update_state', o.update_available, (v) => (v === true ? 'waiting' : v === false ? 'none' : null));
  if (o.update_installing?.value === true && !o.update_installing.stale) put('update_state', o.update_installing, () => 'installing');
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

/**
 * A `now` event put over the Overview's Now: it carries what changed, however deep (one door of the four). A value itself
 * ({ value, at_ms, ... }) is taken whole.
 */
export function mergeNow(a, b) {
  if (!isObj(a) || !isObj(b) || 'at_ms' in b || 'value' in b) return b;
  const out = { ...a };
  for (const [k, v] of Object.entries(b)) out[k] = mergeNow(a[k], v);
  return out;
}

/** The freshest of two sets of values, key by key. */
export function freshest(a, z) {
  const out = { ...a };
  for (const [k, v] of Object.entries(z)) if (!out[k] || (v.at_ms ?? 0) > (out[k].at_ms ?? 0)) out[k] = v;
  return out;
}

const UPDATE_MS = 15 * 60000;   // (an update's state, and a cable that is in, are taken as the ones now for this long)
const INSTALL_MS = 2 * 3600000;   // (as the server's rule: no install or download takes longer without another word)
const PASSING = new Set(['installing', 'downloading', 'wifi_wait']);

/**
 * What the page shows of the car: the freshest of what the Sentry USB and the live frames say (`state`), the Overview's Now
 * (nowValues()) and the logs (loggedValues()), made to agree as the Overview does:
 *   - a cable that is in holds the port open: the port's own message says closed all the while;
 *   - with no cable in, nothing is locked in: the latch says how the lock stands, not that something is there;
 *   - an install or a download nobody said anything of for two hours is over: it is not known then.
 */
export function carValues({ state = {}, live = {}, logged = {} }, nowMs) {
  const over = ({ update_state: u, ...rest }) => (u && !(PASSING.has(u.value) && nowMs - (u.at_ms ?? 0) > INSTALL_MS) ? { ...rest, update_state: u } : rest);
  const out = freshest(freshest(over(state), over(live)), over(logged)), cable = out.plugged;
  if (cable?.at_ms == null || nowMs - cable.at_ms > UPDATE_MS) return out;
  if (cable.value && out.charge_port_open?.value === false) out.charge_port_open = { ...cable, value: true };
  if (!cable.value && out.cable_latched?.value === true) out.cable_latched = { ...cable, value: false };
  return out;
}

/** A row of the history, a `command` event or the 202, in one form; `known` is what the page had of it. */
export function readCommand(d, known = null) {
  const base = known || { id: d.id, verb: null, args: {}, tier: null, status: 'queued', code: null, msg: '', sent_ms: null, deadline_ms: null, accepted_ms: null, final_ms: null, took_ms: null, before: null, after: null, confirm: null, waiting: false, cancel_why: null, cancel_told: null, actor: null, actor_kind: null, in_pi_log: null, late: false, late_status: null, conflict: false, group: null };
  const c = { ...base };
  for (const k of ['id', 'verb', 'status', 'code', 'msg', 'before', 'after', 'took_ms', 'in_pi_log', 'late', 'late_status', 'conflict', 'group', 'tier', 'waiting', 'attempts', 'cancel_why', 'cancel_told']) if (d[k] !== undefined) c[k] = d[k];
  if (isObj(d.args)) c.args = d.args;
  if (num(d.exec_deadline_ms) != null) c.deadline_ms = d.exec_deadline_ms;
  if (num(d.answer_by_ms) != null) c.answer_by_ms = d.answer_by_ms;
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
  if (c.status !== 'queued') c.waiting = false;
  // (its time with the Sentry USB begins once the one before it is over)
  else if (known?.waiting && !c.waiting) c.out_ms = num(d.at_ms) ?? c.out_ms;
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
  limit_pct: (v) => `${v}%`, amps: (v) => `${v} A`, limit_mph: (v, o) => speed(v, o.km), volume: (v) => (v / 10).toFixed(1), sunroof_pct: (v) => (v === 0 ? 'Closed' : `${v}% open`),
  keeper: (v) => ({ off: 'Off', keep: 'Keep', dog: 'Dog Mode', camp: 'Camp Mode' }[v] || null), cop: (v) => ({ off: 'Off', on: 'On', fan_only: 'Fan only' }[v] || null), cop_level: (v, o) => copText(v, o.fahrenheit),
  seat_level: (v) => nameOf(LEVELS, v), seat_cool: (v) => nameOf(LEVELS, v),
  update_state: (v) => ({ none: 'None waiting', waiting: 'One is waiting', available: 'Ready to install', scheduled: 'Scheduled', wifi_wait: 'Waiting for Wi-Fi', downloading: 'Downloading', installing: 'Installing' }[v] || null),
  doors_open: (v) => {
    if (v === 0) return 'All closed';
    if (Array.isArray(v)) return `Open: ${listed(v.map((n) => n.toLowerCase()))}`;   // (the sides, where nobody says which is the driver's)
    const open = DOORS.filter((_, i) => v & [1, 2, 4, 8][i]).map(([, n]) => n.toLowerCase());
    return open.length ? `Open: ${listed(open)}` : null;
  },
};
/** A value of a state key in words ('Locked', '80%'), or null when it says nothing. */
export function valueText(key, v, { fahrenheit = false, km = false } = {}) {
  if (v == null) return null;
  if (key === 'set_dc') return deg(v, fahrenheit);
  const f = VALUE_WORDS[key];
  return f ? f(v, { fahrenheit, km }) : null;
}

/** The choices of a list as they are shown: an overheat level with its temperature. */
export const optionText = (row, value, label, opts) => (row.arg === 'level' && valueText('cop_level', value, opts)) || label;

/**
 * What a row says the car is doing now: { text, source, at_ms, also_ms }, or null when nobody said it. source: where it comes from and
 * how old it is; at_ms: when it was so, and also_ms its second part (the doors) where it says two. The lock says an open door too, and where that is from when it is another word than the lock's.
 */
export function rowValue(row, values, nowMs, opts = {}) {
  const x = row.value ? values[row.value] : null, text = x ? valueText(row.value, x.value, opts) : null;
  const from = (v) => `${sourceText(v.source)} · ${v.at_ms == null ? 'age unknown' : `${ageText(nowMs - v.at_ms)} ago`}`;
  const y = row.also ? values[row.also] : null, more = y ? valueText(row.also, y.value, opts) : null;
  if (more == null) return text == null ? null : { text, source: from(x), at_ms: x.at_ms };
  const doors = row.also === 'doors_open' ? (y.value === 0 ? 'all doors closed' : `${more.replace(/^Open: /, '')} open`) : more;
  if (text == null) return { text: capital(doors), source: from(y), at_ms: y.at_ms };
  const same = sourceText(x.source) === sourceText(y.source) && Math.abs((x.at_ms ?? 0) - (y.at_ms ?? 0)) < 60000;
  return { text: `${text}, ${doors}`, source: same ? from(x) : `${from(x)}; doors: ${from(y)}`, at_ms: x.at_ms, also_ms: y.at_ms };
}

const OLDER_MS = 15 * 60000;
// (said anew with every status of the Sentry USB, also while the car sleeps: they say nothing of how old the rest is)
const ALWAYS_NEW = new Set(['asleep', 'user_present', 'gear', 'gear_seen']);
const newestMs = (values) => Math.max(...Object.entries(values).map(([k, v]) => (ALWAYS_NEW.has(k) ? null : v?.at_ms) ?? -Infinity));
/**
 * How old a row's value is ("3 h ago"), only where it is clearly older than the newest thing the car said: the page's top says how
 * fresh the rest is. Where only the lock or only the doors are, it says which. '' otherwise.
 */
export function olderText(x, values, nowMs) {
  if (!x) return '';
  const newest = newestMs(values), old = (ms) => ms != null && newest - ms > OLDER_MS, ago = (ms) => `${ageText(nowMs - ms)} ago`;
  if (x.also_ms == null) return old(x.at_ms) ? ago(x.at_ms) : '';
  if (old(x.at_ms) && old(x.also_ms)) return ago(Math.min(x.at_ms, x.also_ms));
  return old(x.also_ms) ? `doors: ${ago(x.also_ms)}` : old(x.at_ms) ? `lock: ${ago(x.at_ms)}` : '';
}

/** The most the car may charge with: what it says now, else what its logs said last (`logged`: the answer of control/last-known; a higher current it had itself counts too), else 48. */
export function ampsMost(c, logged, amps = null) {
  if (c.amps_max) return { most: c.amps_max, now: true };
  const was = num(logged?.amps_max?.value);
  return { most: was >= 1 ? Math.min(48, Math.max(was, num(amps) ?? 0)) : 48, now: false };
}

/**
 * A slider: { min, max, step, arg(v), from(x), show(v) }. v is where it stands, in the person's unit; arg() gives what is
 * sent for it, from() where a value of the car stands.
 */
export function rangeOf(unit, { fahrenheit = false, km = false, most = 48 } = {}) {
  const plain = { arg: (v) => v, from: (x) => Math.round(x) };
  switch (unit) {
    // (in °F whole degrees: steps of half a °C would show one number twice)
    case 'temp': return fahrenheit ? { min: 59, max: 82, step: 1, arg: (v) => Math.min(280, Math.max(150, Math.round(((v - 32) / 1.8) * 10))), from: (x) => Math.round((x / 10) * 1.8 + 32), show: (v) => `${v} °F` }
      : { ...plain, min: 150, max: 280, step: 5, show: (v) => deg(v, false) };
    case 'pct': return { ...plain, min: 50, max: 100, step: 1, show: (v) => `${v}%` };
    case 'amps': return { ...plain, min: 1, max: most, step: 1, show: (v) => `${v} A` };
    case 'mph': return { ...plain, min: 50, max: 120, step: 1, show: (v) => speed(v, km) };
    case 'volume': return { ...plain, min: 0, max: 110, step: 5, show: (v) => (v / 10).toFixed(1) };
    default: return null;
  }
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
/** What the car should be once the command worked: 'locked', 'limit 80%', 'rear left seat heating high'. null when a command has no such state. */
export function targetText(verb, args, opts) {
  const [k, v] = target(verb, args);
  if (!k) return null;
  const seat = k.startsWith('seat_') || k === 'auto_seat' ? nameOf(SEATS, args?.seat).toLowerCase() : null;
  if (k === 'auto_seat') return `${seat} seat climate ${v ? 'automatic' : 'not automatic'}`;
  const t = valueText(k, v, opts);
  if (t == null) return null;
  const named = { sentry_on: 'Sentry Mode ', hvac_on: 'climate ', defrost_on: 'defrost ', precond_on: 'battery preconditioning ', wheel_heat: 'wheel heating ', limit_pct: 'limit ', frunk_open: 'frunk ', trunk_open: 'trunk ', windows_open: 'windows ', charge_port_open: 'charge port ', tonneau_open: 'bed cover ', seat_level: `${seat} seat heating `, seat_cool: `${seat} seat cooling `, cop_level: 'overheat protection from ', set_dc: 'temperature ', volume: 'volume ', amps: 'current ', limit_mph: 'speed limit ', keeper: 'climate after leaving ', cop: 'overheat protection ' }[k] || '';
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

/** Said where control is off on the Sentry USB: it says so too while its switch is on and its Bluetooth key is missing. */
const PI_KEY = 'If that switch is on there already, its Bluetooth key is missing or is for another car: the same page says which.';
/** ... and where it says which of the two it is (its words -> ours). */
const KEY_WHY = [
  [/different car/i, 'The Bluetooth key on the Sentry USB is for another car. Set up the key for this car there, then pair it again in Controls › Car control.'],
  [/no BLE car key/i, 'The Sentry USB has no Bluetooth key for this car. Set one up on the Sentry USB.'],
];
/** Why the Sentry USB takes no command although its switch may be on, from its own words, or null. */
export const keyText = (msg) => KEY_WHY.find(([re]) => re.test(msg || ''))?.[1] || null;
const BLE_NOW = {
  no_key: 'The Sentry USB has no Bluetooth key to this car yet. Pair it with the car on its own page (Settings › Car), sitting in the car with a key card.',
  adapter_off: 'Bluetooth is turned off on the Sentry USB. Restart the Sentry USB. If that does not help, look at its own page.',
  connecting: 'The Sentry USB is connecting to the car now.',
};
const BLE_WHY = {
  telemetry_off: 'Bluetooth to the car is turned off on the Sentry USB. Turn on “Bluetooth car data” there: Settings › Car.',
  no_answer_yet: 'The car has not answered the Sentry USB over Bluetooth yet. It goes on trying by itself. If this stays while it is in the car, pair it with the car again on its own page: Settings › Car.',
  repair_required: 'The car does not accept the Sentry USB’s Bluetooth key any more. Pair it with the car again on its own page (Settings › Car), sitting in the car with a key card.',
  paused: 'The Sentry USB is using its Bluetooth to keep the car awake, so commands can’t go out now. Try again when it is done.',
  reconnecting: 'The Sentry USB lost the Bluetooth link to the car and is connecting again by itself. Wait a moment, then try again.',
};
/** Why there is no Bluetooth link to the car and what to do, or null where nothing more is told (`ble`, `ble_why` of the status). */
export const bleText = (ble, why = null) => (Object.hasOwn(BLE_NOW, ble ?? '') ? BLE_NOW[ble] : Object.hasOwn(BLE_WHY, why ?? '') ? BLE_WHY[why] : null);
/** The Sentry USB runs no schedules, for it does not know its time zone (`sched_off`). */
export const TZ_UNKNOWN = { title: 'The Sentry USB does not know its time zone', text: 'Schedules and the automatic warm-up don’t work until it does. Set it on its own page: Settings › Display & Units › Time zone.' };

const GEARS = { D: 'in Drive', R: 'in Reverse', N: 'in Neutral' };
const GEAR_SEEN = { P: 'Was parked', D: 'Was in Drive', R: 'Was in Reverse', N: 'Was in Neutral' };

/**
 * What stands at the top, the most important first: [{ code, tone: 'danger' | 'warm', title, text, todo, blocks: 'all' |
 * 'not-wake' | null, links: [{ to: 'car-control' | 'audit' | 'broker', label, primary }], ack: { what, label } | null, lock, age }].
 * Every one that applies shows; buttons follow the strictest. todo: what an admin does now, a sentence of its own. ack: what
 * the admin's button puts away. lock: a Lock button stands in it. `age` counts up, so it stands on its own: nothing that is
 * read out loud holds it. lost_ms: this server can't be reached since then, so nothing here is news.
 */
export function banners(c, values, nowMs, { admin = false, formatTime = null, lost_ms = null } = {}) {
  const out = [];
  const given = new Map(c.banners.map((x) => [x.code, x]));
  const add = (x) => { if (!out.some((y) => y.code === x.code)) out.push({ tone: 'warm', blocks: null, links: [], ack: null, ...x }); };
  const settings = (label = 'Car control settings') => (admin ? [{ to: 'car-control', label }] : []);
  const at = (ms) => (ms != null && formatTime ? ` at ${formatTime(ms)}` : '');
  const heard = c.heard_ms != null ? `Last heard ${ageText(nowMs - c.heard_ms)} ago.` : 'Not heard from yet.';
  // (heard nothing: the page knows no more of the Sentry USB than of the car)
  if (lost_ms != null) add({ code: 'server_lost', title: 'Sentry Mate can’t be reached', text: `This page shows what was known${at(lost_ms) || ' before'}. It goes on by itself when the connection is back.`, blocks: 'all' });
  if (c.control === 'unpaired' || given.has('unpaired')) {
    add({ code: 'unpaired', title: 'No Sentry USB is paired with this car', text: admin ? 'Commands go through a Sentry USB in the car. Pair it with Sentry Mate first.' : 'Commands go through a Sentry USB in the car. An admin can pair it: Controls › Car control.', blocks: 'all', links: admin ? [{ to: 'car-control', label: 'Pair the Sentry USB', primary: true }] : [] });
    return out;
  }
  if (c.control === 'needs_repair' || given.has('needs_repair')) {
    add({ code: 'needs_repair', title: 'The Sentry USB must be paired again', text: `This server was restored or moved, and its old pairing no longer works. ${admin ? 'Pair it again in Car control.' : 'An admin can pair it again: Controls › Car control.'}`, blocks: 'all', links: admin ? [{ to: 'car-control', label: 'Pair it again', primary: true }] : [] });
    return out;
  }
  if (given.has('bad_signature')) {
    add({ code: 'bad_signature', tone: 'danger', title: 'A message did not come from your Sentry USB', text: 'It was thrown away. No command is sent until an admin has checked it.',
      todo: admin ? 'Did you set the Sentry USB up again? Then pair it again. If not, look in the audit log for what happened, then press “I have checked it”.' : null, blocks: 'all',
      links: admin ? [{ to: 'audit', label: 'Open the audit log' }, { to: 'car-control', label: 'Pair it again' }] : [], ack: admin ? { what: 'bad_signature', label: 'I have checked it' } : null });
  }
  const relock = given.get('relock_failed');
  if (relock) add({ code: 'relock_failed', tone: 'danger', title: 'The car was not locked again by itself', text: `The Sentry USB could not do it${at(num(relock.at_ms))}. The car may be unlocked: lock it, or look at it.`, lock: true, ack: admin ? { what: 'relock', label: 'I have checked it' } : null });
  if (c.control === 'takeover') add({ code: 'control_off', tone: 'danger', title: 'Control was turned off for safety', text: `Other connections took over the Sentry USB’s link several times. ${admin ? 'Check the Sentry USB, pair it again if in doubt, then turn control back on.' : 'An admin can check it and turn control back on.'}`, blocks: 'all', links: settings() });
  else if (c.control === 'off') add({ code: 'control_off', title: 'Control is off for every car', text: admin ? 'Turn on the main switch in Car control first.' : 'Only an admin can turn it on.', blocks: 'all', links: settings() });
  else if (c.control && c.control !== 'on' && !['not_verified', 'broker_off', 'no_login', 'no_groups'].some((k) => given.has(k))) add({ code: 'control_off', title: 'Control is off for this car', text: admin ? 'Turn it on for this car in Car control.' : 'Only an admin can turn it on.', blocks: 'all', links: settings() });
  const fresh = isFresh(c, nowMs), fix = 'An admin must fix the link to the Sentry USB.';
  if (given.has('broker_off')) add({ code: 'broker_off', title: 'The link to the Sentry USB is turned off', text: admin ? 'The built-in MQTT broker carries it, and it is off or was removed. Turn it on again.' : fix, blocks: 'all', links: admin ? [{ to: 'broker', label: 'Open the MQTT broker' }] : [] });
  else if (given.has('no_login')) add({ code: 'no_login', title: 'The Sentry USB can no longer sign in to this server', text: admin ? 'Its login was removed. Pair it again to make a new one.' : fix, blocks: 'all', links: settings('Pair it again') });
  else if (given.has('not_verified')) add({ code: 'not_verified', title: 'Waiting for the first answer of the Sentry USB', text: `It is paired, and its first signed answer has not come yet. With power and internet that takes about a minute.${admin ? ' If nothing comes, check the pairing.' : ''}`, blocks: 'all', links: settings('Open the pairing') });
  else if (lost_ms != null) { /* (nothing heard here says nothing of the car) */ }
  else if (!fresh) {
    add({ code: 'pi_offline', title: 'The Sentry USB in the car is offline', text: 'It needs power from the car and internet (a phone hotspot or its own connection).', age: heard, blocks: 'all' });
  } else {
    if (!c.pi_on) add({ code: 'pi_control_off', title: 'Control is off on the Sentry USB', text: `Turn it on at the Sentry USB itself: its page › Settings › Sentry Mate control. ${PI_KEY}`, blocks: 'all' });
    else if (c.pi_none) add({ code: 'pi_no_groups', title: 'No kind of command is turned on at the Sentry USB', text: 'Turn on the ones you want at the Sentry USB itself: its page › Settings › Sentry Mate control › Control.', blocks: 'all' });
    const skew = c.clock_skew_ms;
    if (c.clock_synced === false) add({ code: 'clock', title: 'The Sentry USB’s clock is not set yet', text: 'Commands are refused until it is. It sets itself within a few minutes of having internet.', blocks: 'all' });
    // (one late status alone says nothing: the server calls it off after two)
    else if (given.has('clock') && skew != null && Math.abs(skew) > SKEW_MS) add({ code: 'clock', title: `The Sentry USB’s clock is off by ${ageText(Math.abs(skew))}`, text: 'Commands are refused until it is right. It sets itself when it has internet.', blocks: 'all' });
    // (while it connects, Wake can be tried; without a link the Sentry USB refuses it too)
    if (c.ble != null && c.ble !== 'connected') add({ code: 'ble_down', title: 'The Sentry USB has no Bluetooth link to the car right now', text: bleText(c.ble, c.ble_why) || 'It connects again by itself when it can reach the car. If this stays, restart the Sentry USB.', blocks: c.ble === 'connecting' ? 'not-wake' : 'all' });
    if (c.sched_off === 'tz_unknown') add({ code: 'sched_off', ...TZ_UNKNOWN });
    const g = gearNow(values, nowMs);
    if (g ? g.value !== 'P' : given.has('not_in_park')) add({ code: 'not_in_park', title: g ? `The car is ${GEARS[g.value]}` : 'The car is not in Park', text: 'Controls work only in Park.', blocks: 'not-wake' });
  }
  if (!c.server_clock_ok || given.has('server_clock')) add({ code: 'server_clock', title: 'This server’s clock is not set', text: 'Commands are refused until the server’s own clock is right.', blocks: 'all' });
  const mine = c.verbs.some((v) => v.verb !== 'wake');
  if (given.has('no_groups') || (admin && c.control === 'on' && !mine && !c.off_groups.length && !out.some((x) => x.blocks === 'all'))) add({ code: 'no_groups', title: 'No commands are turned on for this car yet', text: admin ? 'Choose what may be sent to it.' : 'An admin can turn them on: Controls › Car control.', blocks: 'all', links: admin ? [{ to: 'car-control', label: 'Choose what may be sent', primary: true }] : [] });
  else if (c.role === 'driver' && !mine && c.control === 'on' && !c.off_groups.length && !out.some((x) => x.blocks === 'all')) add({ code: 'nothing_allowed', title: 'You may not send a command to this car now', text: 'An admin can change that: Controls › Car control.' });
  const strange = given.get('not_in_history');
  if (strange) {
    const n = strange.ids?.length ?? 1;
    add({ code: 'not_in_history', tone: 'danger', title: n === 1 ? 'The Sentry USB ran a command that Sentry Mate did not send' : `The Sentry USB ran ${n} commands that Sentry Mate did not send`, text: `${n === 1 ? 'It is' : 'They are'} marked in the log at the bottom of this page.`,
      todo: admin ? 'Was this server restored from a backup since? Then it may have sent that itself. If not, unpair the Sentry USB and pair it again.' : null, links: settings(), ack: admin ? { what: 'pi_log', label: 'I have checked it' } : null });
  }
  // (put away by an admin, the server no longer says it)
  const took = given.has('takeover') ? num(given.get('takeover').at_ms) ?? c.takeover_ms : null;
  if (took != null && nowMs - took < 86400000 && c.control !== 'takeover') {
    const from = admin && given.get('takeover')?.address ? ` (from ${given.get('takeover').address})` : '';
    add({ code: 'takeover', title: `The Sentry USB’s link was replaced by another connection${at(took)}${from}`, text: `That also happens when the Sentry USB starts again. ${admin ? 'If it did not, unpair it and pair it again.' : 'If it did not, tell an admin.'}`, links: settings(), ack: admin ? { what: 'takeover', label: 'It was my Sentry USB' } : null });
  }
  return out;
}

/** What turns a button off: null (nothing) or the banner that does. `verb` 'wake' is let through a 'not-wake' one. */
export const blockedBy = (list, verb) => list.find((x) => x.blocks === 'all' || (x.blocks === 'not-wake' && verb !== 'wake')) || null;

const BLE = { connected: 'Connected', connecting: 'Connecting', no_key: 'No key', adapter_off: 'Turned off', error: 'Not connected' };

/** The line of status labels: [{ id, label, text, tone: 'live' | 'warm' | 'plain', title }]. */
export function chips(c, values, nowMs, { asleepKnown = true, list = null, lost_ms = null } = {}) {
  const fresh = isFresh(c, nowMs), out = [];
  if (c.control === 'unpaired' || c.control === 'needs_repair') {
    out.push({ id: 'control', label: 'Control', text: c.control === 'unpaired' ? 'Not paired' : 'Pair again', tone: 'warm' });
    // (its values are shown all the same: how old the newest is)
    const newest = newestMs(values);
    if (newest > 0) out.push({ id: 'car', label: 'Car', text: `Heard ${ageText(nowMs - newest)} ago`, tone: 'plain' });
    return out;
  }
  const age = c.heard_ms != null ? ageText(nowMs - c.heard_ms) : null, lost = lost_ms != null;
  if (lost) out.push({ id: 'pi', label: 'Sentry USB', text: 'Not known now', tone: 'plain' });
  else if (c.banners.some((x) => x.code === 'not_verified')) out.push({ id: 'pi', label: 'Sentry USB', text: 'Paired · no answer yet', tone: 'warm' });
  else out.push({ id: 'pi', label: 'Sentry USB', text: fresh ? `Online · ${age}` : age ? `Offline · last heard ${age} ago` : 'Offline · never heard from', tone: fresh ? 'live' : 'warm' });
  if (fresh && !lost) out.push({ id: 'ble', label: 'Bluetooth', text: c.ble === 'connected' && c.rssi != null ? `Connected (${String(c.rssi).replace('-', '−')} dBm)` : BLE[c.ble] || 'Not told yet', tone: c.ble === 'connected' ? 'live' : 'warm' });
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
  if (lost) { /* (its clock is not known either) */ } else if (fresh && c.clock_synced === false) out.push({ id: 'clock', label: 'Clock', text: 'Sentry USB’s clock not set', tone: 'warm' });
  else if (fresh && told && c.clock_skew_ms != null && Math.abs(c.clock_skew_ms) > SKEW_MS) out.push({ id: 'clock', label: 'Clock', text: `Sentry USB’s clock off by ${ageText(Math.abs(c.clock_skew_ms))}`, tone: 'warm' });
  const off = c.control === 'takeover' ? 'Off: link replaced' : c.control === 'off' ? 'Off for every car' : c.control && c.control !== 'on' ? 'Off for this car' : fresh && !c.pi_on ? 'Off on the Sentry USB' : null;
  // on, and still nothing can be sent: the label says so too
  const stop = (list || banners(c, values, nowMs, { lost_ms })).find((x) => x.blocks);
  const held = !stop ? null : { server_lost: 'Not known now', pi_offline: 'On, waiting for the Sentry USB', not_verified: 'On, waiting for the Sentry USB', ble_down: 'On, waiting for Bluetooth', not_in_park: 'On, but only in Park', no_groups: 'On, no commands yet', pi_no_groups: 'On, no commands yet' }[stop.code] || 'On, but blocked';
  out.push({ id: 'control', label: 'Control', text: off || held || 'On', tone: off || held ? 'warm' : 'live' });
  return out;
}

/* ------------------------------------------------------------------ a command's progress */

/** A final that says the command may have run all the same (D.3, I.5): on every status but done, with the code it has. */
export const mayHaveHappened = (c) => c.status !== 'done' && /it may have happened/i.test(c.msg || '');
/** The Sentry USB's answer after a restart of its own. (The car's words may stand first in a msg: they are not looked at.) */
export const piRestarted = (msg) => /^Pi restarted/i.test(msg || '');
/** It was cancelled here, and the Sentry USB had run it already (H.2). */
const ranAfter = (c) => c.status === 'cancelled' && !!c.late && c.late_status === 'done';

/** D.6 `no_session`: no key to the car, or the car did not take the connection. Said the same on every page. */
export const NO_SESSION = 'The Sentry USB could not connect to the car over Bluetooth, or it has no key to the car.';
const FAIL = {
  car_refused: (m) => (m ? `The car said: ${m}` : 'The car refused it.'),
  not_in_park: 'The car is not in Park.',
  gear_unknown: (m) => (m ? 'The Sentry USB could not read the car, so it did nothing. Try again.' : 'The Sentry USB could not tell whether the car is in Park, so it did nothing.'),
  precondition: (m) => (/use release cable/i.test(m || '') ? 'A charge cable is plugged in. Press Release beside Charge cable first.' : /asleep/i.test(m || '') ? 'The car is asleep. Press “Wake the car” first.' : m ? `Not possible now: ${m}` : 'Not possible now.'),
  control_off: (m) => keyText(m) || `Control is off on the Sentry USB. ${PI_KEY.replace('the same page', 'its page › Settings › Sentry Mate control')}`,
  group_off: 'This kind of command is turned off on the Sentry USB.',
  ble_down: 'The Sentry USB has no Bluetooth link to the car.',
  no_session: NO_SESSION,
  wake_failed: 'The car did not wake up.',
  timeout: 'The car did not answer the Sentry USB in time.',
  ble_error: 'The Bluetooth link to the car failed.',
  internal: (m) => (m ? `The Sentry USB had a problem: ${m}${/[.!?]$/.test(m) ? '' : '.'}` : 'The Sentry USB had a problem.'),
  // (a wake that went out, and the car still slept when its time was over)
  expired: (m, c) => (c?.verb === 'wake' && c.attempts > 0 ? 'The car did not wake up in time.' : 'Too late: the time for this command had passed, so it was not sent.'),
  car_code_needed: 'The Sentry USB now asks for the car code.',
  car_code_wrong: 'The car code was wrong.',
  car_code_locked: 'Too many wrong car codes. Try again in 15 minutes.',
  rate_limited: 'The Sentry USB has a limit for this, and it is used up. The limits are in its own settings. An older version has fixed ones: update it to be rid of them.',
  // (an older server has one code for the two)
  waited_too_long: (m) => (/server was restarted/i.test(m || '') ? SERVER_RESTARTED : 'The commands before it took too long, so this one was not sent. Press again if you still want it.'),
  server_restarted: () => SERVER_RESTARTED,
  busy: 'The Sentry USB is busy with another command. Try again in a moment.',
  clock_unsynced: 'The Sentry USB’s clock is not set yet.',
  clock_skew: 'The clocks of this server and the Sentry USB are too far apart.',
  changed_on_pi: 'This changed on the Sentry USB or in the car in the meantime.',
  tier_too_low: 'The Sentry USB refused it. Update Sentry Mate and the Sentry USB.',
  unknown_verb: 'This version of the Sentry USB does not know this command.',
  blocked_verb: 'The Sentry USB never does this.',
  bad_args: 'The Sentry USB could not use this command. Update Sentry Mate and the Sentry USB.',
};
/** What waited on this server when it was restarted. */
export const SERVER_RESTARTED = 'This server was restarted, so it was not sent. Press again if you still want it.';
/** The finals after which a car code that was sent is used up (I.3 steps 19 to 21). */
const CODE_USED = /^(rate_limited|busy|duplicate_of)/;

/** Why a final says no, in one or two sentences. */
export function failText(c, { carCodeSent = false } = {}) {
  const code = String(c.code || '');
  let t;
  if (code.startsWith('duplicate_of')) t = 'The same command was already taken a moment ago.';
  else if (code in FAIL) t = typeof FAIL[code] === 'function' ? FAIL[code](c.msg, c) : FAIL[code];
  else t = c.msg ? `It did not work: ${c.msg}` : 'It did not work.';
  if (carCodeSent && CODE_USED.test(code)) t += ' Wait for a new code in the app before you try again.';
  return t;
}

// (`waiting` says nothing yet: the command is done, and the car's own messages are looked at for it)
const CONFIRM = { confirmed: 'confirmed', already: 'already', reported: 'reported', unconfirmed: 'unconfirmed', in_pi_list: 'in_pi_list', changed_again: 'changed_again' };
/** One that still waited on this server when it was cancelled. */
const neverSent = (c) => c.status === 'cancelled' && /^It was not sent/.test(c.msg || '');
/** ... because a later press made it pointless (a Lock after an Unlock). An older server says it in the msg alone. */
export const tookItsPlace = (c) => c.status === 'cancelled' && (c.cancel_why === 'superseded' || (c.cancel_why == null && neverSent(c)));
/** Why a command was cancelled, where the server says it. */
const GONE = 'the permission for it was taken away';
const CANCELLED = { control_off: 'control was turned off', permission: GONE, no_permission: GONE, pairing: 'the pairing was ended' };

/**
 * Where a command is: { state, tone: 'wait' | 'ok' | 'quiet' | 'warm' | 'danger', text, busy }. `state` is a word of
 * H.2's table: sending, waiting, queued, no_answer, accepted, done, already, confirmed, reported, unconfirmed, in_pi_list, failed,
 * unknown, cancelled, may_have_happened. `asleep`: the car was asleep when the command went out (it may wake first).
 */
export function progress(c, nowMs, { asleep = false, fahrenheit = false, km = false, carCodeSent = false } = {}) {
  const want = targetText(c.verb, c.args, { fahrenheit, km });
  const is = (state, tone, text, busy = false) => ({ state, tone, text, busy });
  // (what was chosen is named while it is under way; of a plain button its own label says it)
  const what = want && Object.values(c.args || {}).some((v) => typeof v !== 'boolean') ? `: ${want}` : '';
  if (c.status === 'sending') return is('sending', 'wait', `Sending${what}…`, true);
  if (c.status === 'unknown' || (LIVE.has(c.status) && !inFlight(c, nowMs))) return is('unknown', 'warm', 'No answer in time. It may still have happened. Look at the car before you try again.');
  if (c.status === 'queued' && c.waiting) return is('waiting', 'wait', `Waiting for the command before it${what}…`, true);
  if (LIVE.has(c.status) && c.deadline_ms != null && nowMs > c.deadline_ms + GRACE_MS) return is('no_answer', 'warm', 'Still waiting for the Sentry USB…', true);
  if (c.status === 'queued') {
    const from = c.out_ms ?? c.sent_ms;
    if (from != null && nowMs - from > NO_ANSWER_MS) return is('no_answer', 'warm', 'No answer from the Sentry USB yet. Waiting…', true);
    return is('queued', 'wait', `Sent to the Sentry USB${what}…`, true);
  }
  if (c.status === 'accepted') return is('accepted', 'wait', asleep && c.verb !== 'wake' && onSleeping(c.verb) === 'wakes' ? 'Waking the car first…' : `The Sentry USB is telling the car${what}…`, true);
  if (c.status === 'cancelled') {
    if (ranAfter(c)) return is('cancelled', 'warm', 'Cancelled, but the car had already done it.');
    // (a late answer counts too: it came after the cancel)
    if (mayHaveHappened(c)) return is('may_have_happened', 'warm', 'Cancelled after it was sent, and the car did not reply. It may have happened. Look at the car.');
    if (tookItsPlace(c)) return is('cancelled', 'quiet', 'Not sent: what you pressed after it took its place.');
    const why = CANCELLED[c.cancel_why];
    if (neverSent(c)) return is('cancelled', 'quiet', why ? `Not sent: ${why}.` : 'Not sent: it was cancelled.');
    if (c.cancel_told === false) return is('cancelled', 'warm', `Cancelled${why ? `: ${why}` : ''}. The Sentry USB could not be told yet, so it may still happen. Look at the car.`);
    return is('cancelled', 'quiet', why ? `Cancelled: ${why}.` : 'Cancelled.');
  }
  if (c.status === 'done') {
    const how = CONFIRM[c.confirm?.state] || null;
    if (how === 'confirmed') return is('confirmed', 'ok', `Confirmed by the car${want ? `: ${want}` : ''}.`);
    if (how === 'already' || (c.code === 'already' && how !== 'reported')) return is('already', 'quiet', want ? `No change needed: ${want} already.` : 'No change needed: it was like that already.');
    if (how === 'in_pi_list') return is('in_pi_list', 'ok', 'Done. It is in the Sentry USB’s list.');
    if (how === 'changed_again') return is('changed_again', 'quiet', 'Saved, and changed again since.');
    if (how === 'reported') return is('reported', 'ok', `Done${want ? `: ${want}` : ''}. Reported by the Sentry USB.`);
    if (how === 'unconfirmed') return is('unconfirmed', 'warm', 'The car took it, but has not shown it yet.');
    return is('done', 'ok', 'Done. The car took it.');
  }
  if (['refused', 'failed', 'expired'].includes(c.status)) {
    if (mayHaveHappened(c)) return is('may_have_happened', 'warm', piRestarted(c.msg) ? 'The Sentry USB restarted during the command. It may have happened. Look at the car.' : 'No reply from the car. It may have happened. Look at the car.');
    return is('failed', 'danger', failText(c, { carCodeSent }));
  }
  return is('done', 'quiet', String(c.status || ''));
}

/** Whether a command is still under way (the server says when it gives one up; this is for when it says nothing). */
export function inFlight(c, nowMs) {
  if (c.status === 'sending') return true;
  if (!LIVE.has(c.status)) return false;
  if (c.waiting && c.sent_ms != null) return nowMs <= c.sent_ms + WAITED_MS;
  // (a little later than the server gives it up at the latest, where it says when)
  return !(c.deadline_ms != null && nowMs > Math.max(c.deadline_ms + UNKNOWN_MS, (c.answer_by_ms ?? 0) + 5000));
}

/** What a field of the question before a command starts with: what was given before (it is asked again), else the first choice, or none where the choice is the person's to make. */
export const fieldStart = (f, args = null) => {
  const had = args?.[f.name];
  return f.type === 'select' ? String(had ?? (f.choose ? '' : f.options[0][0])) : had ?? null;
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
export const aboutOf = (row) => (row.id === 'auto-secure' ? ['locked', 'doors_open'] : row.about || row.value || row.id);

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
 * the newest status came (a fresh status ends the hold of an unknown command). A command holds the buttons of its own row alone:
 * what is pressed elsewhere waits its turn on the server. Music, volume and seats may be pressed in a row, and a stop always.
 */
export function heldBy(cmds, action, nowMs, heardMs = null) {
  const row = rowOf(action.verb, action.args);
  for (const c of cmds) {
    if (inFlight(c, nowMs)) {
      if (row != null && rowOf(c.verb, c.args) === row && !INROW.test(action.verb) && !(isStop(action.verb, action.args) && !isStop(c.verb, c.args))) return c;
    } else if (c.verb === action.verb) {
      const since = c.final_ms ?? (c.deadline_ms != null ? c.deadline_ms + GRACE_MS : null);
      if (progress(c, nowMs).state === 'unknown' && since != null && nowMs - since < UNKNOWN_HOLD_MS && !(heardMs != null && heardMs > since)) return c;
    }
  }
  return null;
}

/**
 * The limit that holds a command now: { kind: 'locked' | 'opening' | 'risky' | 'alert' | 'car', until_ms }, or null. until_ms is the server's
 * time of the next one (null: none may go at all).
 */
export function limitOf(c, action, nowMs) {
  if (action.tier >= 2 && c.locked_until_ms != null && c.locked_until_ms > nowMs) return { kind: 'locked', until_ms: c.locked_until_ms };
  const used = (kind) => { const x = c.limits[kind]; return x && x.left <= 0 && !(x.next_ms != null && x.next_ms <= nowMs) ? { kind, until_ms: x.next_ms } : null; };
  if (goesFirst(action.verb, action.args)) return null;
  return used('car');
}
/** That limit in words. formatTime: a time of day. */
export function limitText(x, nowMs, formatTime) {
  const at = x.until_ms == null ? null : formatTime(x.until_ms), left = x.until_ms == null ? null : ageText(x.until_ms - nowMs);
  switch (x.kind) {
    case 'locked': return `Locked until ${at} after too many wrong tries.`;
    default: return `Too many commands. The next one ${left ? `in ${left}` : 'in a moment'}.`;
  }
}

/** Why a button is off although commands go through, from what is freshly known of the car; null when nothing is. */
export function whyOff(verb, values, nowMs) {
  const now = (k, ms = FRESH_MS) => { const x = values[k]; return x && x.at_ms != null && nowMs - x.at_ms <= ms ? x.value : null; };
  if (onSleeping(verb) === 'refused' && now('asleep') === true) return 'The car is asleep. Wake it first.';
  // (a cable stays in until something says it is out: held to the few seconds of the rest, the button would come and go
  // between two readings)
  const cable = now('charging', UPDATE_MS) === true ? true : now('plugged', UPDATE_MS);
  if (verb === 'charge-port-open' && cable === true) return 'A cable is plugged in. Use Release below.';
  if (verb === 'charge-port-close' && cable === true) return 'A cable is plugged in.';
  if (verb === 'charge-cable-unlatch' && cable === false) return 'No cable is plugged in.';
  const update = now('update_state', UPDATE_MS);
  if (verb === 'sw-update-schedule') return update === 'none' ? 'There is no update to install.' : update === 'installing' ? 'It is installing now.' : null;
  // (the Tesla API only says that one waits, not whether it was given a time)
  if (verb === 'sw-update-cancel') return update === 'none' ? 'There is no update to cancel.' : update === 'available' ? 'No start time is set.' : update === 'installing' ? 'It is installing now.' : null;
  return null;
}

/* ------------------------------------------------------------------ what the server said no to */

const NOT_ALLOWED = {
  control_off: 'Control is off for every car.', car_off: 'Control, or this command, is off for this car.', unpaired: 'No Sentry USB is paired with this car.',
  group_not_granted: 'Your account may not use this command. An admin can allow it.', admin_only: 'Only an admin may do this.',
  t2_not_granted: 'Your account may not use commands that open the car. An admin can allow it.', expired_grant: 'Your permission for this car has ended. An admin can renew it.',
};
const REFUSED = {
  pi_offline: 'The Sentry USB in the car is offline. Nothing was sent.',
  pi_control_off: `Control is off on the Sentry USB. Nothing was sent. ${PI_KEY.replace('the same page', 'its page › Settings › Sentry Mate control')}`,
  bad_signature: 'Nothing was sent: a message came that your Sentry USB did not sign. An admin must check it on this page first.',
  server_clock: 'This server’s clock is not set. Nothing was sent.',
  not_in_park: 'The car is not in Park. Nothing was sent.',
  busy: 'Too many commands are waiting already. Try again when they are done.',
  pending_unknown: 'The last try got no answer and may still have happened. Look at the car’s state, then try again in 2 minutes.',
  two_step_needed: 'This asks for a 2FA code, and your account has no authenticator app yet. Set it up in Settings › Server and access.',
  no_car_code_slot: 'This car asks for a car code, and your account has none. An admin can add one: Controls › Car control.',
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
  if (err?.code === 'step_failed') {
    if (num(d.until_ms) != null && nowMs != null) return `The password or the code was wrong. That was the last try: commands that open the car are locked for your account for ${ageText(Math.max(60000, d.until_ms - nowMs))}. Nothing was sent.`;
    if (num(d.left) != null && d.left <= 2) return `The password or the code was wrong. Nothing was sent. ${d.left === 1 ? 'One more wrong try locks' : `${d.left} more wrong tries lock`} these commands for an hour.`;
  }
  if (err?.code === 'clock_skew') return `${num(d.skew_ms) != null ? `The Sentry USB’s clock is off by ${ageText(Math.abs(d.skew_ms))}.` : 'The Sentry USB’s clock is not set yet.'} Nothing was sent.`;
  if (err?.code === 't2_locked') {
    const left = num(d.until_ms) != null && nowMs != null ? Math.max(60000, d.until_ms - nowMs) : null;
    return `Too many wrong tries. Commands that open the car are locked for your account${left ? ` for another ${ageText(left)}` : ' for 1 hour'}.`;
  }
  if (err?.code === 'ble_down') return `${bleText(d.ble, d.ble_why) || 'The Sentry USB has no Bluetooth link to the car right now.'} Nothing was sent.`;
  if (err?.code === 'busy' && d.verb) return `Another command is still going on: “${commandName(d.verb)}”. Try again when it is done.`;
  if (err?.code === 'not_in_park' && GEARS[d.gear]) return `The car is ${GEARS[d.gear]}. Nothing was sent.`;
  // (a field that no form shows: the page is older or newer than the server)
  if (err?.code === 'bad_args' && ['missing', 'unknown_field'].includes(d.why)) return 'This page and the server do not match. Reload the page. Nothing was sent.';
  if (err?.code === 'bad_args') { const e = argErrors(err); if (e) return `${Object.values(e).join(' ')} Nothing was sent.`; }
  if (err?.status >= 500 && noAnswer(err)) return REFUSED.no_answer;
  return REFUSED[err?.code] || err?.message || 'It did not work. Try again.';
}

/** When the server lets the next one through, for an answer that says so: { until_ms }, or null. */
export function refusedUntil(err, nowMs) {
  const d = err?.detail || {};
  if (err?.code === 'rate_limited') { const s = num(d.retry_after_s) ?? (num(err.retryAfterMs) != null ? Math.ceil(err.retryAfterMs / 1000) : null); return s == null ? null : { until_ms: nowMs + s * 1000 }; }
  return (err?.code === 't2_locked' || err?.code === 'step_failed') && num(d.until_ms) != null ? { until_ms: d.until_ms } : null;
}

/** What is said when "I have checked it" did not get through: no command was sent here. */
export const ackFailed = (err) => (noAnswer(err) ? 'This server could not be reached. Press the button again if the warning is still there.' : err?.message || 'It did not work. Press the button again.');

/** What is said of a press without an answer, once the server's list was read after it and does not have it. */
export const NOT_IN_LIST = 'No answer came, and it is not in this server’s list, so it was most likely not sent. You can press again.';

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
  'sw-update-cancel': () => 'It is not installed at the set time. The update stays available.',
  'low-power-mode': (c, a) => (a.on ? 'Some features of the car stay off while it is on, to save battery.' : 'All features of the car work again.'),
  'keep-accessory': (c, a) => (a.on ? 'The sockets in the car keep their power while it is parked. This uses battery.' : 'The sockets in the car lose their power while it is parked.'),
  'guest-mode': (c, a) => (a.on ? 'Your personal data is hidden on the car’s screen while it is on.' : 'Your personal data shows on the car’s screen again.'),
  'valet-mode': (c, a) => (a.on ? 'The car drives slower, and the frunk and the glovebox stay locked. The first time, this PIN becomes the valet PIN. After that, type the same one.' : 'The car drives as usual again. Type the valet PIN if it has one.'),
  'valet-reset-pin': () => 'The valet PIN is removed. You choose a new one the next time you turn valet mode on.',
  'pin-to-drive': (c, a) => (a.on ? 'Nobody can drive the car without this PIN. If the car already has a PIN to drive, type that one. Write it down first.' : 'The car can then be driven without a PIN. Type the PIN that is set now.'),
  'pin-to-drive-reset': () => 'The PIN is removed. The car can then be driven without one.',
  'speed-limit-set': () => 'The car keeps to it only while speed limit mode is on.',
  'speed-limit-activate': () => 'The car then goes no faster than the speed limit set here. The first time, this PIN becomes its PIN. After that, type the same one.',
  'speed-limit-deactivate': () => 'The car has no speed limit any more. Type the PIN that turned it on.',
  'speed-limit-clear-pin': () => 'Speed limit mode goes off and its PIN is removed. Type the PIN that is set now.',
  'set-vehicle-name': () => null,
};
// what moves by itself at the press: the question does not start on its yes
const MOVES = new Set(['trunk-close', 'door-close', 'auto-secure', 'charge-port-close', 'tonneau']);
/** The question's words: { title, text, ok, no, danger, moves }. no: its other button. moves: something of the car closes by itself. */
export function confirmText(action, carName, c, opts = {}) {
  const name = commandName(action.verb, action.args, opts);
  const bare = ['lock', 'unlock', 'set-vehicle-name'].includes(action.verb); // "Unlock Comet?", "Open the trunk of Comet?"
  const title = action.verb === 'wake' ? `Wake ${carName}?` : bare ? `${name} ${carName}?` : / (on|off)( \(fan only\))?$/.test(name) ? `${name} for ${carName}?` : `${name} on ${carName}?`;
  let text = EFFECT[action.verb]?.(c, action.args || {}) || null;
  if (action.verb === 'tonneau' || action.verb === 'sunroof') text = action.args.action === 'close' ? 'Make sure nothing is in the way.' : 'It stays open until you close it.';
  if (action.verb === 'climate-keeper' && action.args.mode === 'dog') text = 'Climate stays on for an animal in the car. Cabin temperature alerts depend on the car: check on it yourself.';
  return { title, text, ok: name, no: action.verb === 'sw-update-cancel' ? 'Keep the update' : 'Cancel', danger: action.tier >= 2, moves: MOVES.has(action.verb) };
}

/* ------------------------------------------------------------------ the page's own line, and the footer */

/** What the page is for, as it stands now. */
export function purposeText(c) {
  if (c.role === 'viewer') return 'What the car is doing now. Your account may look, but not send commands.';
  if (c.control === 'unpaired') return 'Lock, warm up and open the car from here once a Sentry USB in it is paired.';
  if (!c.verbs.length) return 'What the car is doing now.';
  return 'Press a button and the Sentry USB in the car does it. Each row then says what became of it.';
}

/** Where the car keeps its keys, on its own screen. */
export const KEYS_PLACE = 'Controls › Locks › Keys';
/** B.7, in words. */
export const KILL_TEXT = `To cut the Sentry USB off completely: on the car’s screen, ${KEYS_PLACE}, remove the “Sentry USB” key.`;

/** What risky commands ask for now, and what each step that is off leaves open: { line, risks: [text], none } (B.6). none: the account has no such command. */
export function stepsText(c) {
  if (c.role !== 'admin' && c.has_risky === false) return { line: 'Your account can’t send commands that open the car.', risks: [], none: true };
  const on = [c.steps.password && 'your password', c.steps.code && 'your 2FA code', c.steps.car_code && 'the car code'].filter(Boolean);
  const list = listed(on);
  const risks = [];
  if (!c.steps.password) risks.push(c.steps.outside_password ? 'Password not asked on your home network: anyone there at a browser or phone where you are signed in can open the car. Away from home it is always asked.'
    : 'Password not asked: anyone at a browser or phone where you are signed in, or with a stolen sign-in, can open the car.');
  if (!c.steps.code) risks.push('2FA code not asked: anyone with your sign-in (and your password, if it is asked for) can open the car.');
  if (!c.steps.car_code) risks.push('Car code not asked: this server, or anyone who takes it over, can send every command that is on for the car, unlock included.');
  return { line: on.length ? `Commands that open the car, or turn Sentry off, ask for a confirmation and ${list}.` : 'Commands that open the car, or turn Sentry off, ask for a confirmation only.', risks, none: false };
}

/* ------------------------------------------------------------------ the Sentry USB's own log */

// (the log has no words for it: with these codes the car may have done it all the same)
const MAYBE = new Set(['internal', 'timeout', 'ble_error']);
/** An entry of the Sentry USB's log in words: { what, result, tone }. known: that command in the history, which knows more of it. */
export function piLogText(e, opts, known = null) {
  const s = { done: ['Done', 'ok'], refused: ['Refused', 'warm'], failed: ['Failed', 'warm'], expired: ['Too late', 'warm'], cancelled: ['Cancelled', 'quiet'] }[e.status];
  switch (e.kind) {
    case 'cmd':
      if (known ? e.status !== 'done' && mayHaveHappened(known) : e.status === 'failed' && MAYBE.has(e.code)) return { what: commandName(e.verb, e.args, opts), result: 'May have happened', tone: 'warm' };
      return { what: commandName(e.verb, e.args, opts), result: s ? s[0] + (e.status !== 'done' && FAIL[e.code] ? `: ${failText(e)}` : '') : 'Unreadable entry', tone: s ? s[1] : 'warm' };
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
  if (row.arg === 'cop') return { on: value !== 'off', fan_only: value === 'fan_only' };   // (the car's command needs both)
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
    if (r.actions && !r.kind) { const actions = r.actions.filter((a) => actionOf(verbs, a.verb, a.args)); return actions.length ? { ...r, actions } : null; }
    if (r.arg2) { const levels = r.levels.filter(([v]) => has(v)); return levels.length ? { ...r, levels } : null; }
    if (r.kind === 'choice') { const options = r.options.filter(([v]) => actionOf(verbs, r.verb, argsOf(r, v))); return options.length ? { ...r, options } : null; }
    return has(r.verb) ? r : null;
  }).filter(Boolean) })).filter((s) => s.rows.length);
}

/**
 * The line of a fold: what is in it, and what of it is on now. rows: its rows; values: the car's.
 */
export function foldText(rows, values = {}) {
  const names = rows.map((r) => r.short).filter(Boolean);
  const on = rows.filter((r) => ['valet_on', 'limit_on', 'low_power', 'keep_acc'].includes(r.value) && values[r.value]?.value === true).map((r) => (r.value === 'keep_acc' ? 'Accessory power' : r.label));
  return { text: capital(listed(names.length ? names : rows.map((r) => r.label.toLowerCase()))), on: on.length ? `On now: ${listed(on.map((x, i) => (i ? x.toLowerCase() : x)))}` : '' };
}

/** Where a command's progress shows: its row, and of a row for several seats or doors the one it was for. */
export const slotOf = (verb, args = {}) => { const r = rowOf(verb, args), one = args?.seat ?? args?.door; return r && one != null ? `${r}/${one}` : r; };

/** The row of the page a command belongs to (its id), or null. Wake has its own, beside the labels at the top. */
export function rowOf(verb, args = {}) {
  if (verb === 'wake') return 'wake';
  for (const s of SECTIONS) for (const r of s.rows) {
    if (r.actions?.some((a) => a.verb === verb && Object.entries(a.args).every(([k, v]) => args?.[k] === v))) return r.id;
    if (r.arg2 ? r.levels.some(([v]) => v === verb) : r.verb === verb) return r.id;
  }
  return null;
}

/** How a command of the history ended, in a few words: { text, tone, how }; `how`: what confirmed it, or null. */
export function resultWords(c, nowMs) {
  const p = progress(c, nowMs);
  const how = { confirmed: 'Confirmed by the car', reported: 'Reported by the Sentry USB', unconfirmed: 'The car has not shown it', in_pi_list: 'In the Sentry USB’s list', changed_again: 'Changed again since' }[p.state] || null;
  const text = { confirmed: 'Done', reported: 'Done', unconfirmed: 'Done', in_pi_list: 'Done', changed_again: 'Saved', done: 'Done', already: 'No change needed', cancelled: ranAfter(c) ? 'Ran after it was cancelled' : neverSent(c) || tookItsPlace(c) ? 'Not sent' : c.cancel_told === false ? 'Cancelled. It may still happen.' : 'Cancelled', unknown: 'No answer. It may have happened.', may_have_happened: 'May have happened', waiting: 'Waiting its turn', queued: 'Sent', no_answer: 'Sent, no answer yet', accepted: 'On its way to the car', sending: 'Sending' }[p.state];
  return { text: text || (p.state === 'failed' ? failText(c) : p.text), tone: p.tone, how };
}
/** 'Daniel', 'Schedule: Warm the cabin', or null when the server does not say who. */
export const actorText = (c) => (c.actor_kind === 'sched' ? `Schedule: ${c.actor || 'removed'}` : c.actor || (c.actor_hidden ? 'Another account' : c.actor_kind ? 'A removed account' : null));
