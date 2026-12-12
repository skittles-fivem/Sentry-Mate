// Sentry Mate shared module: carcontrol.js (car control's settings: the words and the rules of its pages).
// Canonical source: ui/shared/carcontrol.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// Pairing a car's Sentry USB, what is on for a car, who may do what and the steps asked first (docs/ui-api.md, "Car
// control: Pairing a Sentry USB" and "Car control: Settings and permissions"; docs/car-control.md B, E and F). Pure data
// and functions (no DOM). The server checks everything again: what is worked out here only words and draws it.
//
//   CC_SETTINGS, CC_OWN, ccCarPath(car, rest), ccAccountPath(id)   the API addresses
//   CC_FLAGS                the switches of a car beside its groups: { key: [name, what it does, [verbs]] }
//   CC_RISK                 what each step that is off leaves open, and what it stops when on ({ password, code, car_code })
//   CC_RISK_THEIRS          the same, asked by an admin of another person or of everyone on a car
//   CC_TRUST                the whole trust statement, as paragraphs
//   CC_LIMITS               what Sentry Mate's roles do not separate
//   CC_KILL                 how to cut the Sentry USB off at the car
//   CC_PI                   where things are on the Sentry USB's own page, by its labels ({ pairing, link, control })
//   ccPiOn(car, what)       whether a switch of the Sentry USB itself is on, as it last said: true, false or null (not told).
//                           what: 'control' | 'car_code' | 'remote_start' | the id of a group
//   ccPiProblems(car)       [{ code, text }]: what is on here and the Sentry USB refuses all the same, as it last said
//   ccTurnOnPi(car)         the line about its own switches in the question that turns a car's control on, or null
//   ccTurnOnRisk(car)       the line about the car code in the same question
//   ccGroup(id)             { name, text } of a group of commands
//   ccVerb(id)              a command in words ("Open the trunk")
//   ccPairing(state)        { text, tone } of a pairing state
//   ccControl(all, car)     { on, text, tone, why } whether commands can go to a car, and why not
//   ccInUse(settings)       whether car control was set up at all (an account page shows nothing of it before)
//   ccSteps(steps)          "Confirm only" | "Password + 2FA code + car code"
//   ccCarPatch(a, b)        the fields of a car's settings that differ, as PUT takes them
//   ccCarAdds(a, b)         whether a car's change allows more or protects less (a two-step code is asked then)
//   ccCarWords(a, b)        the change in words, one line each
//   ccGrant(g)              a grant as the form and PUT have it (no by or at_ms; none: { role: 'none' })
//   ccGrantAdds(a, b)       the same question for an account's grant
//   ccGrantWords(g)         "Driver: Comfort, Charging; risky commands too"
//   CC_BASICS               what "Driver basics" ticks
//   ccMayUse(car, who, group)   { mark: 'all' | 'some' | 'view' | 'none', verbs } what an account may use of a group
//   ccSlotProblem(text)     what is wrong with a car-code slot, or null
//   ccBrokerUrl(host, port) "mqtts://host:port" from a typed host name or address (with or without a port), or null
//   ccErrorText(e)          the words of an error of these routes, or null for another one

export const CC_SETTINGS = 'settings/car-control';
export const CC_OWN = 'account/car-control';
export const ccCarPath = (car, rest = 'pairing') => `cars/${encodeURIComponent(car)}/control/${rest}`;
export const ccAccountPath = (id) => `accounts/${encodeURIComponent(id)}/car-control`;

const GROUPS = {
  security: ['Security', 'Lock, Sentry Mode, guest mode'],
  access: ['Access', 'Unlock, trunk, doors, vent the windows: everything that opens the car'],
  charging: ['Charging', 'Start and stop charging, limit, amps, charge port'],
  comfort: ['Comfort', 'Climate, seats, steering wheel, close the windows'],
  schedules: ['Schedules and battery warm-up', 'The car’s charge and climate schedules, and the Sentry USB’s battery warm-up'],
  alerts: ['Alerts', 'Horn and lights'],
  media: ['Media', 'Play, skip, volume'],
  software: ['Software updates', 'Start or cancel an update (admins only)'],
  admin: ['Car settings', 'Speed limit, valet mode, low power, the car’s name (admins only)'],
};

const VERBS = {
  wake: 'Wake the car', lock: 'Lock', 'auto-secure': 'Close and lock', 'sentry-on': 'Turn Sentry Mode on', 'sentry-off': 'Turn Sentry Mode off',
  'guest-mode': 'Guest mode', 'pin-to-drive': 'PIN to Drive', 'pin-to-drive-reset': 'Reset PIN to Drive',
  unlock: 'Unlock', 'remote-start': 'Remote start', 'frunk-open': 'Open the frunk', 'trunk-open': 'Open the trunk', 'trunk-close': 'Close the trunk', 'trunk-stop': 'Stop the trunk',
  'door-open': 'Open a door', 'door-close': 'Close a door', tonneau: 'Tonneau cover', 'windows-vent': 'Vent the windows', sunroof: 'Sunroof', homelink: 'HomeLink (garage door)',
  'charge-port-open': 'Open the charge port', 'charge-port-close': 'Close the charge port', 'charge-cable-unlatch': 'Release the charge cable', 'charge-start': 'Start charging', 'charge-stop': 'Stop charging',
  'set-charge-limit': 'Set the charge limit', 'set-charging-amps': 'Set the charging amps',
  'climate-on': 'Climate on', 'climate-off': 'Climate off', 'climate-set-temp': 'Set the temperature', 'defrost-max': 'Max defrost', 'battery-precondition': 'Precondition the battery',
  'seat-heater': 'Seat heaters', 'seat-cooler': 'Seat cooling', 'auto-seat-climate': 'Automatic seat climate', 'steering-heater': 'Steering wheel heater', 'climate-keeper': 'Dog or camp mode',
  'bioweapon-mode': 'Bioweapon defense mode', 'cabin-overheat': 'Cabin overheat protection', 'cop-temp': 'Cabin overheat temperature', 'windows-close': 'Close the windows',
  'warmup-test-start': 'Start heating the battery', 'warmup-test-stop': 'Stop heating the battery',
  'sched-add': 'Add a schedule', 'sched-edit': 'Change a schedule', 'sched-delete': 'Delete a schedule', 'warmup-set': 'Battery warm-up settings',
  honk: 'Honk', flash: 'Flash the lights',
  'media-toggle': 'Play or pause', 'media-next': 'Next track', 'media-prev': 'Previous track', 'media-fav-next': 'Next favorite', 'media-fav-prev': 'Previous favorite', volume: 'Volume',
  'sw-update-schedule': 'Start a software update', 'sw-update-cancel': 'Cancel a software update',
  'keep-accessory': 'Keep accessory power on', 'low-power-mode': 'Low power mode', 'speed-limit-set': 'Set the speed limit', 'speed-limit-activate': 'Turn the speed limit on', 'speed-limit-deactivate': 'Turn the speed limit off',
  'speed-limit-clear-pin': 'Clear the speed limit PIN', 'valet-mode': 'Valet mode', 'valet-reset-pin': 'Reset the valet PIN', 'set-vehicle-name': 'Rename the car',
  'key-add': 'Add a car key', 'key-remove': 'Remove a car key', 'key-temporary': 'Give a temporary key',
};

const plain = (id) => { const s = String(id ?? '').replace(/[-_]/g, ' '); return s.charAt(0).toUpperCase() + s.slice(1); };
export const ccGroup = (id) => ({ name: GROUPS[id]?.[0] || plain(id), text: GROUPS[id]?.[1] || '' });
export const ccVerb = (id) => (Object.hasOwn(VERBS, id) ? VERBS[id] : plain(id));

export const CC_FLAGS = Object.freeze({
  remote_start: ['Remote start', 'Admins can start the car so that it can be driven without a key. Needs Access on.', ['remote-start']],
  key_mgmt: ['Add and remove car keys', 'Admins can add a key to the car, or remove one. Needs Car settings on.', ['key-add', 'key-remove']],
  key_temporary: ['Temporary keys', 'Admins can give a key that ends by itself. Needs Car settings on.', ['key-temporary']],
  schedules: ['Commands at set times', 'Sentry Mate may send commands by itself at times you set. Never a risky one.', []],
});
const FLAG_OF = Object.fromEntries(Object.entries(CC_FLAGS).flatMap(([k, f]) => f[2].map((v) => [v, k])));
/** The switch a command needs beside its group ('remote_start'), or null. */
export const ccFlagOf = (verb) => FLAG_OF[verb] || null;

export const CC_RISK = Object.freeze({
  password: { off: 'Off: anyone at a browser or phone where you are signed in, or with a stolen sign-in, can open the car.', on: 'On: they also need your password.' },
  code: { off: 'Off: anyone with your sign-in (and your password, if it is asked for) can open the car.', on: 'On: they also need your authenticator app.' },
  car_code: { off: 'Off: this server, or anyone who takes it over, can send every command that is on for the car, unlock included.', on: 'On: risky commands also need a code from an authenticator app that the Sentry USB checks itself.' },
});
/** The same steps when an admin asks them of one other person, and of everyone on a car. */
export const CC_RISK_THEIRS = Object.freeze({
  password: { off: 'Off: anyone at a browser or phone where they are signed in, or with their stolen sign-in, can open the car, unless they ask more of themselves.', on: 'On: whoever it is also needs their password.' },
  code: { off: 'Off: anyone with their sign-in (and their password, if it is asked for) can open the car, unless they ask more of themselves.', on: 'On: whoever it is also needs their authenticator app.' },
});
/** The Sentry USB's own page, as it names things (its Pairing card has no "Broker": that is behind a button). */
export const CC_PI = Object.freeze({
  pairing: 'Settings > Sentry Mate control > Pairing', link: 'Settings > Sentry Mate control > Pairing > Change broker password',
  control: 'Pairing leaves its own switches off. On the Sentry USB, under Settings > Sentry Mate control > Control, turn on “Accept commands from Sentry Mate”, then the groups you want. Until then it refuses every command.',
});
/** Said where the car code is on: what Sentry Mate's own switch does not do. */
export const CC_CODE_WARNING = 'Only the switch on the Sentry USB protects against a hacked server. Turn it on there too: Sentry Mate control > Car codes > Require a car code for risky commands.';

export const CC_TRUST = Object.freeze([
  ['', 'By default, car commands need no password and no 2FA code. Anyone signed in with a permission can send a command with one click, or with one confirm for the ones that need care. That includes unlocking and opening the car.'],
  ['Ask for my password', 'Each person’s own choice, off at first. Off: anyone with your signed-in session (an unlocked browser or phone, a stolen session cookie) can open the car. On: they also need your password.'],
  ['Ask for my 2FA code', 'Each person’s own choice, off at first. Off: anyone with your session (and your password, if it is asked for) can open the car. On: they also need your authenticator.'],
  ['Car code', 'For each car, the switch on the Sentry USB, off at first. Off: this server, or anyone who takes it over, can send every command that is on for the car, unlock included, as if it held a car key; the steps above are checked by this server alone and do not stop that. On: risky commands, which include everything that opens the car, also need a code that only the Sentry USB checks, so a hacked server cannot open the car. It can still send the other commands that are on.'],
  ['', 'An admin may ask for more from the people and cars they manage; you can add more, never less.'],
  ['', 'The Sentry USB’s key in the car is a full key: if the Sentry USB is stolen or hacked, remove its key in the car (Controls > Locks > Keys on the car’s screen). The list of commands it allows is a rule, not a lock.'],
]);
export const CC_LIMITS = Object.freeze([
  'Every admin who sees a car can use everything that is on for it. The groups, steps and grants here separate admins from drivers, not admins from each other.',
  'Any admin can change which cars an account sees, their own too. When an admin comes to see a car whose control is on, the audit log says so and the car’s other admins get a notice for 7 days.',
  'With the car code on at the Sentry USB, an admin can open that car only with a slot made on that Sentry USB.',
]);
export const CC_KILL = 'To cut the Sentry USB off completely: on the car’s screen, Controls > Locks, remove the “Sentry USB” key.';

/** `car.pi`: what the Sentry USB's last signed status says of its own switches; null while it has not been heard. */
export function ccPiOn(car, what) {
  const pi = car?.pi;
  if (!pi) return null;
  if (what === 'control') return !!pi.control_on;
  if (what === 'car_code') return !!pi.car_code_required;
  // (it has no switch of its own for remote start: it goes with Access, once its software can do it)
  if (what === 'remote_start') return !!pi.remote_start && (pi.allow || []).includes('access');
  return (pi.allow || []).includes(what);
}
const PI_OFF = 'The Sentry USB’s own switch is off, so it refuses every command. Turn on “Accept commands from Sentry Mate” there: Settings > Sentry Mate control > Control.';
export function ccPiProblems(car) {
  const pi = car?.pi, out = [];
  if (!pi) return out;
  if (!ccPiOn(car, 'control')) out.push({ code: 'control', text: PI_OFF });
  const off = (car.groups || []).filter((g) => !ccPiOn(car, g));
  if (off.length) out.push({ code: 'groups', text: `On here, but off on the Sentry USB: ${off.map((g) => ccGroup(g).name).join(', ')}. It refuses ${off.length > 1 ? 'these' : 'this'} until you turn ${off.length > 1 ? 'them' : 'it'} on there too: Settings > Sentry Mate control > Control.` });
  if (car.remote_start && ccPiOn(car, 'access') && !ccPiOn(car, 'remote_start')) out.push({ code: 'remote_start', text: 'Remote start is on here, but the software on the Sentry USB can’t do it. Update the Sentry USB.' });
  if (car.car_code && !ccPiOn(car, 'car_code')) out.push({ code: 'car_code', text: CC_CODE_WARNING });
  if (ccPiOn(car, 'car_code') && !pi.car_code_slots) out.push({ code: 'no_slots', text: 'The Sentry USB asks for a car code, but nobody has one there yet, so it refuses every risky command. Add people there: Sentry Mate control > Car codes.' });
  return out;
}
export const ccTurnOnPi = (car) => (car?.pi ? ccPiProblems(car).filter((p) => ['control', 'groups'].includes(p.code)).map((p) => p.text).join(' ') || null : CC_PI.control);
export const ccTurnOnRisk = (car) => (ccPiOn(car, 'car_code') ? 'The Sentry USB asks for a car code before every risky command and checks it itself.'
  : car.car_code ? CC_CODE_WARNING : `The car code is off for this car: ${CC_RISK.car_code.off.replace(/^Off: /, '')}`);

const PAIRING = {
  unpaired: ['Not paired', 'plain'],
  awaiting_pi_key: ['Pairing not finished', 'warm'],
  pinned: ['Waiting for the Sentry USB to answer', 'warm'],
  verified: ['Paired and verified', 'live'],
  pi_key_mismatch: ['Its key is not the one you entered', 'bad'],
  needs_repair: ['Pair again', 'bad'],
};
export const ccPairing = (state) => { const p = PAIRING[state] || [plain(state), 'plain']; return { text: p[0], tone: p[1] }; };

const AUTO_OFF = {
  needs_repair: 'It turned itself off: this server has no command key for the car (restored or moved). Pair the car again, then turn it on.',
  takeover: 'It turned itself off: another connection took the Sentry USB’s place. If that was not the Sentry USB starting again, pair the car again before you turn it on.',
};
export function ccControl(all, car) {
  if (car.auto_off) return { on: false, text: 'Turned itself off', tone: 'bad', why: AUTO_OFF[car.auto_off] || 'It turned itself off. Look at the audit log before you turn it on again.' };
  if (!car.enabled) return { on: false, text: 'Off', tone: 'plain', why: null };
  if (!all) return { on: false, text: 'Waiting', tone: 'warm', why: 'On for this car, but car control is off for every car (the switch above).' };
  if (car.pairing === 'pinned') return { on: false, text: 'Waiting', tone: 'warm', why: 'On, but the Sentry USB has not answered yet. It is checked by itself as soon as it connects, and commands work from then on.' };
  if (car.pairing === 'pi_key_mismatch') return { on: false, text: 'Waiting', tone: 'bad', why: 'On, but the Sentry USB signs with another key than the one you entered, so it gets no commands. See Pairing, below.' };
  if (car.pairing !== 'verified') return { on: false, text: 'Waiting', tone: 'warm', why: 'On, but its Sentry USB must be paired first.' };
  if (ccPiOn(car, 'control') === false) return { on: false, text: 'Waiting', tone: 'warm', why: 'On here, but not on the Sentry USB itself.' };
  return { on: true, text: 'On', tone: 'live', why: null };
}

export const ccInUse = (s) => !!s && (!!s.enabled || (s.cars || []).some((c) => (c.pairing && c.pairing !== 'unpaired') || c.enabled || c.groups?.length || c.who?.some((w) => w.grant)));

export function ccSteps(s) {
  const on = [s?.password && 'password', s?.code && '2FA code', s?.car_code && 'car code'].filter(Boolean);
  if (!on.length) return 'Confirm only';
  const t = on.join(' + ');
  return t.charAt(0).toUpperCase() + t.slice(1);
}

/* ------------------------------------------------------------------ a car's change */

const FLAG_KEYS = ['remote_start', 'key_mgmt', 'key_temporary', 'schedules'];
const same = (a, b) => JSON.stringify([...(a || [])].sort()) === JSON.stringify([...(b || [])].sort());
const gone = (a, b) => (a || []).filter((x) => !(b || []).includes(x));
const lower = (a, b) => !!((a?.password && !b?.password) || (a?.code && !b?.code));

export function ccCarPatch(a, b) {
  const out = {};
  for (const k of ['enabled', ...FLAG_KEYS, 'car_code']) if (!!a[k] !== !!b[k]) out[k] = !!b[k];
  for (const k of ['groups', 'verbs_off']) if (!same(a[k], b[k])) out[k] = [...b[k]].sort();
  const min = {};
  for (const k of ['password', 'code']) if (!!a.min?.[k] !== !!b.min?.[k]) min[k] = !!b.min?.[k];
  if (Object.keys(min).length) out.min = min;
  return out;
}

/** Whether what is set is not what it was: changed on another page, or turned off by itself. a, b: GET settings/car-control. */
export const ccChanged = (a, b) => a.version !== b.version || a.enabled !== b.enabled
  || JSON.stringify(a.cars.map((c) => [c.car, c.enabled, c.auto_off])) !== JSON.stringify(b.cars.map((c) => [c.car, c.enabled, c.auto_off]));

export const ccCarAdds = (a, b) => ['enabled', ...FLAG_KEYS].some((k) => b[k] && !a[k]) || (!!a.car_code && !b.car_code)
  || gone(b.groups, a.groups).length > 0 || gone(a.verbs_off, b.verbs_off).length > 0 || lower(a.min, b.min);

export function ccCarWords(a, b) {
  const out = [];
  const list = (what, ids, name) => { if (ids.length) out.push(`${what}: ${ids.map(name).join(', ')}`); };
  list('On', gone(b.groups, a.groups), (g) => ccGroup(g).name);
  list('Off', gone(a.groups, b.groups), (g) => ccGroup(g).name);
  list('Allowed again', gone(a.verbs_off, b.verbs_off), ccVerb);
  list('Not allowed', gone(b.verbs_off, a.verbs_off), ccVerb);
  for (const k of FLAG_KEYS) if (!!a[k] !== !!b[k]) out.push(`${b[k] ? 'On' : 'Off'}: ${CC_FLAGS[k][0]}`);
  const step = (on, what) => out.push(`Risky commands ${on ? 'ask everyone for' : 'no longer ask everyone for'} ${what}`);
  if (!!a.min?.password !== !!b.min?.password) step(b.min?.password, 'their password');
  if (!!a.min?.code !== !!b.min?.code) step(b.min?.code, 'their 2FA code');
  if (!!a.car_code !== !!b.car_code) step(b.car_code, 'the car code');
  return out;
}

/* ------------------------------------------------------------------ an account's grant */

export const CC_BASICS = Object.freeze({ groups: ['alerts', 'charging', 'comfort'], allow: ['lock', 'sentry-on'] });
export const ccNoGrant = () => ({ role: 'none', groups: [], allow: [], deny: [], sched: 'none', t2: false, cc_slot: null, min: { password: false, code: false }, expires_ms: null });

/** The grant of the API or of the form, as the form keeps it: every field there, a viewer with nothing to send. */
export function ccGrant(g) {
  if (!g || g.role === 'none') return ccNoGrant();
  const driver = g.role === 'driver';
  return {
    role: g.role, groups: driver ? [...(g.groups || [])].sort() : [], allow: driver ? [...(g.allow || [])].sort() : [], deny: driver ? [...(g.deny || [])].sort() : [],
    sched: !driver && g.sched === 'edit' ? 'view' : g.sched || 'none', t2: driver && !!g.t2, cc_slot: g.cc_slot || null,
    min: { password: !!g.min?.password, code: !!g.min?.code }, expires_ms: g.expires_ms ?? null,
  };
}
/** What PUT takes for it. */
export const ccGrantBody = (g) => (g.role === 'none' ? { role: 'none' } : ccGrant(g));
export const ccSameGrant = (a, b) => JSON.stringify(ccGrantBody(ccGrant(a))) === JSON.stringify(ccGrantBody(ccGrant(b)));

const LEVEL = ['none', 'view', 'edit'];
export function ccGrantAdds(a, b) {
  const x = ccGrant(a), y = ccGrant(b);
  if (y.role === 'none') return false;
  if (x.role === 'none') return true;
  const far = Number.MAX_SAFE_INTEGER;
  return (y.role === 'driver' && x.role !== 'driver') || gone(y.groups, x.groups).length > 0 || gone(y.allow, x.allow).length > 0 || gone(x.deny, y.deny).length > 0
    || LEVEL.indexOf(y.sched) > LEVEL.indexOf(x.sched) || (y.t2 && !x.t2) || (y.cc_slot != null && y.cc_slot !== x.cc_slot) || lower(x.min, y.min)
    || (y.expires_ms ?? far) > (x.expires_ms ?? far);
}

export function ccGrantWords(g) {
  if (!g || g.role === 'none') return 'No access';
  const sched = g.sched === 'edit' ? 'changes the schedules' : g.sched === 'view' ? 'sees the schedules' : null;
  if (g.role === 'viewer') return ['Viewer', sched].filter(Boolean).join(', ');
  const what = [...(g.groups || []).map((x) => ccGroup(x).name), ...(g.allow || []).map(ccVerb)];
  return [`Driver: ${what.join(', ') || 'nothing yet'}`, (g.deny || []).length ? `not ${g.deny.map(ccVerb).join(', ')}` : null, sched, g.t2 ? 'risky commands too' : null].filter(Boolean).join('; ');
}

/* ------------------------------------------------------------------ who may do what */

/** What an account (`who` of the settings' car) may use of one group, once control is on: the server's rule, without
 * what depends on a command's values (a sunroof that closes is Comfort). */
export function ccMayUse(car, who, group) {
  const none = { mark: 'none', verbs: [] };
  if (!who.role || !car.groups.includes(group.group)) return none;
  const on = group.verbs.filter((v) => !car.verbs_off.includes(v.verb) && (!ccFlagOf(v.verb) || car[ccFlagOf(v.verb)]));
  const g = who.grant;
  let mine = on;
  if (who.role !== 'admin') {
    if (group.group === 'schedules' && g?.sched === 'view') return { mark: 'view', verbs: [] };
    if (who.role !== 'driver' || !g || group.admin_only) return none;
    mine = on.filter((v) => !v.admin_only && !g.deny.includes(v.verb) && (group.group === 'schedules' ? g.sched === 'edit' : g.groups.includes(group.group) || g.allow.includes(v.verb)) && (v.tier < 2 || g.t2));
  }
  if (!mine.length) return none;
  return { mark: mine.length === on.length ? 'all' : 'some', verbs: mine.map((v) => v.verb) };
}

/* ------------------------------------------------------------------ typed text */

export const ccSlotProblem = (t) => (/^cc-[0-9a-f]{8}$/.test(String(t ?? '')) ? null : 'A slot is cc- and 8 characters (0-9, a-f), as the Sentry USB shows it.');

export function ccBrokerUrl(text, port) {
  let host = String(text ?? '').trim().replace(/^[a-z]+:\/\//i, '').replace(/\/.*$/, '');
  let p = Number(port) || null;
  const v6 = /^\[([0-9a-f:.]+)\](?::(\d{1,5}))?$/i.exec(host);
  if (v6) { host = v6[1]; if (v6[2]) p = Number(v6[2]); } else if ((host.match(/:/g) || []).length === 1) { const i = host.indexOf(':'); p = /^\d{1,5}$/.test(host.slice(i + 1)) ? Number(host.slice(i + 1)) : null; host = host.slice(0, i); }
  if (!p || p > 65535) return null;
  host = host.toLowerCase();
  // the Pi is another machine: a name or address of this one is no use to it
  if (host === 'localhost' || host.endsWith('.localhost') || /^127\./.test(host) || host === '::1') return null;
  if (host.includes(':')) return /^[0-9a-f:.]+$/.test(host) ? `mqtts://[${host}]:${p}` : null;
  return host.length <= 253 && /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/.test(host) ? `mqtts://${host}:${p}` : null;
}

const ERRORS = {
  mqtt_broker_off: 'Turn the built-in MQTT broker on first: the Sentry USB connects to it.',
  too_many_logins: 'The built-in MQTT broker has 16 logins already. Remove one first.',
  pairing_not_started: 'This pairing was not finished within 30 minutes and is gone. Start again.',
  pairing_changed: 'This pairing was started again in another window. The page shows that one now.',
  not_paired: 'Pair the car with its Sentry USB first.',
  needs_repair: 'This server has no command key for the car (restored or moved). Pair it again first.',
  login_removed: 'The Sentry USB’s login went when the built-in MQTT broker was removed. Pair the car again.',
  changed_meanwhile: 'Someone else changed the same settings meanwhile. Check them and try again.',
  stale_version: 'Someone else changed these settings meanwhile. Check them and try again.',
  session_only: 'Car control works only with your own sign-in, and this request came with another one (an Authorization header). A reverse proxy that asks for a password of its own adds that: let it leave Sentry Mate out, or open Sentry Mate without it.',
};
export function ccErrorText(e) {
  if (e?.code && Object.hasOwn(ERRORS, e.code)) return ERRORS[e.code];
  if (e?.fields) return Object.values(e.fields).join(' ');
  return null;
}
