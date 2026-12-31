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
//   CC_RISK_OUTSIDE         the same of the password away from home ({ on, off })
//   CC_TRUST                the whole trust statement, as paragraphs
//   CC_LIMITS               what Sentry Mate's roles do not separate
//   CC_KEYS, CC_KILL        where the keys are on the car's own screen; how to cut the Sentry USB off there
//   CC_PI                   where things are on the Sentry USB's own page, by its labels ({ pairing, link, control })
//   ccPiOn(car, what)       whether a switch of the Sentry USB itself is on, as it last said: true, false or null (not told).
//                           what: 'control' | 'car_code' | 'remote_start' | the id of a group
//   ccPiProblems(car)       [{ code, text }]: what is on here and the Sentry USB refuses all the same, as it last said
//   ccPiNow(status)         [{ code, text }]: why its Bluetooth or its schedules don't work now, with what to do. status: the
//                           `reachability` of GET cars/{car}/control ({ ble, ble_why, sched_off })
//   ccTurnOnPi(car)         the line about its own switches in the question that turns a car's control on, or null
//   ccTurnOnRisk(car)       the line about the car code in the same question
//   ccGroup(id)             { name, text, there } of a group of commands; there: its name on the Sentry USB's own page
//   ccOnControls(group)     the panels of Controls that hold a group's buttons ("Climate, Seats and wheel"), or null when
//                           they are called as the group is
//   ccVerb(id)              a command in words ("Open the trunk"), the same words as on Controls
//   ccPairing(state)        { text, tone } of a pairing state
//   ccControl(all, car, { broker_on })   { on, text, tone, why } whether commands can go to a car, and why not
//   ccSetup(settings, car)  the steps from nothing to the first command, in order: [{ id, title, text, done }]
//   ccInUse(settings)       whether car control was set up at all (an account page shows nothing of it before)
//   ccSteps(steps)          "Confirm only" | "Password + 2FA code + car code"
//   ccCarPatch(a, b)        the fields of a car's settings that differ, as PUT takes them
//   ccCarAdds(a, b)         whether a car's change allows more or protects less (a two-step code is asked then)
//   ccCarWords(a, b)        the change in words, one line each
//   ccCarNeeds(car)         [{ flag, group }]: the switches that are on and do nothing while their group is off
//   ccMerge(a, b, now)      what was changed from a to b, put on the car as it is now
//   ccGrant(g)              a grant as the form and PUT have it (no by or at_ms; none: { role: 'none' })
//   ccGrantAdds(a, b)       the same question for an account's grant
//   ccGrantWords(g, tiers)  "Driver: Comfort, Charging; risky commands too". tiers: { verb: tier }, to mark what is off
//   ccGrantChanges(a, b, { day })   a change of a grant in words, one line each, what is taken away or protected less too
//   ccGrantOver(g, now)     whether a grant's last day is over
//   ccGrantIdle(g, tiers)   the risky commands a driver is allowed by name and can't send, "Risky commands too" being off
//   CC_BASICS               what "Driver basics" ticks
//   ccMayUse(car, who, group)   { mark: 'all' | 'some' | 'view' | 'none', verbs } what an account may use of a group
//   ccSlotProblem(text)     what is wrong with a car-code slot, or null
//   ccErrorText(e)          the words of an error of these routes, or null for another one

import { commandName, SECTIONS, bleText, TZ_UNKNOWN, KEYS_PLACE, KILL_TEXT } from './carcommands.js';

export const CC_SETTINGS = 'settings/car-control';
export const CC_OWN = 'account/car-control';
export const ccCarPath = (car, rest = 'pairing') => `cars/${encodeURIComponent(car)}/control/${rest}`;
export const ccAccountPath = (id) => `accounts/${encodeURIComponent(id)}/car-control`;

// [the name here, what is in it, its name on the Sentry USB's own page where that is another one]
const GROUPS = {
  security: ['Security', 'Lock, Sentry Mode, guest mode'],
  access: ['Access', 'Unlock, trunk, doors, vent the windows: everything that opens the car'],
  charging: ['Charging', 'Start and stop charging, limit, amps, charge port'],
  comfort: ['Comfort', 'Climate, seats, steering wheel, close the windows'],
  schedules: ['Schedules and battery warm-up', 'The car’s charge and climate schedules, and the Sentry USB’s battery warm-up', 'Schedules'],
  alerts: ['Alerts', 'Horn and lights'],
  media: ['Media', 'Play, skip, volume'],
  software: ['Software updates', 'Start or cancel an update (admins only)', 'Software'],
  admin: ['Car settings', 'Speed limit, valet mode, low power, the car’s name (admins only)', 'Admin'],
};

// the commands whose button on Controls alone would not say what they are in a list
const VERBS = { 'set-vehicle-name': 'Rename the car', tonneau: 'Bed cover (tonneau)', sunroof: 'Sunroof', homelink: 'Garage door (HomeLink)', unlock: 'Unlock the car', lock: 'Lock the car' };
/** The row of Controls with a command of its own, by verb: "Defrost at full power" for what is only turned on and off. */
const ROWS = new Map(SECTIONS.flatMap((s) => s.rows.flatMap((r) => [r.verb, ...(r.actions || []).map((a) => a.verb)].filter(Boolean).map((v) => [v, r.label]))));

const plain = (id) => { const s = String(id ?? '').replace(/[-_]/g, ' '); return s.charAt(0).toUpperCase() + s.slice(1); };
export const ccGroup = (id) => ({ name: GROUPS[id]?.[0] || plain(id), text: GROUPS[id]?.[1] || '', there: GROUPS[id]?.[2] || GROUPS[id]?.[0] || plain(id) });
export function ccVerb(id) {
  if (Object.hasOwn(VERBS, id)) return VERBS[id];
  if (id in {}) return plain(id);
  const said = plain(commandName(id));
  return said.startsWith('Change ') ? ROWS.get(id) || said : said;
}
export function ccOnControls(group) {
  const mine = new Set(group.verbs.map((v) => v.verb));
  const held = SECTIONS.map((s) => [s.title, new Set(s.rows.flatMap((r) => [r.verb, ...(r.actions || []).map((a) => a.verb)]).filter((v) => mine.has(v))).size]).filter(([, n]) => n);
  // (a button of the group that stands alone among others, the closing of the sunroof under Climate, names no panel)
  const main = held.some(([, n]) => n > 1) ? held.filter(([, n]) => n > 1) : held;
  const names = main.map(([t]) => t).join(', ');
  return names && names !== ccGroup(group.group).name ? names : null;
}
/** A group as both sides call it: 'Car settings (there: Admin)'. */
const bothNames = (id) => { const g = ccGroup(id); return g.there === g.name ? g.name : `${g.name} (there: ${g.there})`; };

export const CC_FLAGS = Object.freeze({
  remote_start: ['Driving without a key (remote start)', 'Admins can start the car so that it can be driven without a key. Needs Access on.', ['remote-start']],
  key_mgmt: ['Add and remove car keys', 'Admins can add a key to the car, or remove one. Needs Car settings on.', ['key-add', 'key-remove']],
  key_temporary: ['Temporary keys', 'Admins can give a key that ends by itself. Needs Car settings on.', ['key-temporary']],
  schedules: ['Commands at set times', 'Sentry Mate may send commands by itself: “Ready to drive” on the Schedules page charges the car, and heats its battery, by the time you leave. Needs Charging on, and Climate for the heating. Never a risky command.', []],
});
/** The group each of them needs. */
const FLAG_GROUP = { remote_start: 'access', key_mgmt: 'admin', key_temporary: 'admin', schedules: 'charging' };
const FLAG_OF = Object.fromEntries(Object.entries(CC_FLAGS).flatMap(([k, f]) => f[2].map((v) => [v, k])));
/** The switch a command needs beside its group ('remote_start'), or null. */
export const ccFlagOf = (verb) => FLAG_OF[verb] || null;

export const CC_RISK = Object.freeze({
  password: { off: 'Off: anyone at a browser or phone where you are signed in, or with a stolen sign-in, can open the car. Away from home it is asked for all the same, unless an admin turned that off.', on: 'On: they also need your password.' },
  code: { off: 'Off: anyone with your sign-in (and your password, if it is asked for) can open the car.', on: 'On: they also need your authenticator app.' },
  car_code: { off: 'Off: this server, or anyone who takes it over, can send every command that is on for the car, unlock included.', on: 'On: risky commands also need a code from an authenticator app that the Sentry USB checks itself.' },
});
/** The password away from home, for every car and everyone: one switch, on until an admin turns it off. */
export const CC_RISK_OUTSIDE = Object.freeze({
  off: 'Off: away from home, anyone at a browser or phone where you are signed in, or with a stolen sign-in, can open the car, unless that car or person asks for the password every time.',
  on: 'On: a command that opens the car, or turns Sentry off, asks for the password when it does not come from your home network.',
});
/** The same steps when an admin asks them of one other person, and of everyone on a car. */
export const CC_RISK_THEIRS = Object.freeze({
  password: { off: 'Off: anyone at a browser or phone where they are signed in, or with their stolen sign-in, can open the car, unless they ask more of themselves. Away from home it is asked for all the same, unless an admin turned that off.', on: 'On: whoever it is also needs their password.' },
  code: { off: 'Off: anyone with their sign-in (and their password, if it is asked for) can open the car, unless they ask more of themselves.', on: 'On: whoever it is also needs their authenticator app.' },
});
/** The Sentry USB's own page, as it names things (its Pairing card has no "Broker": that is behind a button). */
export const CC_PI = Object.freeze({
  pairing: 'Settings › Sentry Mate control › Pairing', link: 'Settings › Sentry Mate control › Pairing › Change broker password',
  control: 'Pairing leaves its own switches off. On the Sentry USB, under Settings › Sentry Mate control › Control, turn on “Accept commands from Sentry Mate”, then the groups you want. Until then it refuses every command.',
});
/** Said where the car code is on: what Sentry Mate's own switch does not do. */
export const CC_CODE_WARNING = 'Only the switch on the Sentry USB protects against a hacked server. Turn it on there too: Sentry Mate control › Car codes › Require a car code for risky commands.';
/** Where the car keeps its keys, on its own screen. */
export const CC_KEYS = KEYS_PLACE;

export const CC_TRUST = Object.freeze([
  ['', 'On your home network, car commands need no password and no 2FA code by default. Anyone signed in with a permission can send a command with one click, or with one confirm for the ones that need care. That includes unlocking and opening the car.'],
  ['Password away from home', 'For every car and everyone, on at first. On: a command that opens the car, or turns Sentry off, asks for the password when it does not come from your home network. Off: it asks for no more than at home.'],
  ['Ask for my password', 'Each person’s own choice, off at first. Off: on your home network, anyone with your signed-in session (an unlocked browser or phone, a stolen session cookie) can open the car. On: they also need your password.'],
  ['Ask for my 2FA code', 'Each person’s own choice, off at first. Off: anyone with your session (and your password, if it is asked for) can open the car. On: they also need your authenticator.'],
  ['Car code', 'For each car, the switch on the Sentry USB, off at first. Off: this server, or anyone who takes it over, can send every command that is on for the car, unlock included, as if it held a car key; the steps above are checked by this server alone and do not stop that. On: risky commands, which include everything that opens the car, also need a code that only the Sentry USB checks, so a hacked server cannot open the car. It can still send the other commands that are on.'],
  ['', 'An admin may ask for more from the people and cars they manage; you can add more, never less.'],
  ['', `The Sentry USB’s key in the car is a full key: if the Sentry USB is stolen or hacked, remove its key in the car (${CC_KEYS} on the car’s screen). The list of commands it allows is a rule, not a lock.`],
]);
export const CC_LIMITS = Object.freeze([
  'Every admin who sees a car can use everything that is on for it. The groups, steps and grants here separate admins from drivers, not admins from each other.',
  'Any admin can change which cars an account sees, their own too. When an admin comes to see a car whose control is on, the audit log says so and the car’s other admins get a notice for 7 days.',
  'With the car code on at the Sentry USB, an admin can open that car only with a slot made on that Sentry USB.',
]);
export const CC_KILL = KILL_TEXT;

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
// (it says "off" too while its Bluetooth key is missing or is for another car, with its switch on)
const PI_KEY = 'If that switch is on there already, its Bluetooth key is missing or is for another car: the same page says which.';
const PI_OFF = `The Sentry USB takes no commands now. Turn on “Accept commands from Sentry Mate” there: Settings › Sentry Mate control › Control. ${PI_KEY}`;
// what the software of a Sentry USB may not be able to do: [the switch here, what its status says of it, the words]
const PI_CANT = [
  ['remote_start', 'remote_start', 'Remote start is on here, but the software on the Sentry USB can’t do it. Update the Sentry USB.'],
  ['key_temporary', 'key_temporary', 'Temporary keys are on here, but the software on the Sentry USB can’t give them yet. They come with a later update of the Sentry USB.'],
  ['key_mgmt', 'key_add', 'Adding car keys is on here, but the software on the Sentry USB can’t add one yet. That comes with a later update of the Sentry USB.'],
];
/** What the software of the Sentry USB can't do of a switch here, in words beside the switch, or null (or not heard). */
export function ccPiCant(car, flag) {
  const row = PI_CANT.find(([k]) => k === flag);
  if (!row || car?.pi?.[row[1]] !== false) return null;
  if (flag === 'key_mgmt') return car.pi.key_remove === false ? 'The software on the Sentry USB can’t do this yet.' : 'The software on the Sentry USB can remove a key, but can’t add one yet.';
  return 'The software on the Sentry USB can’t do this yet.';
}
export function ccPiProblems(car) {
  const pi = car?.pi, out = [];
  if (!pi) return out;
  if (!ccPiOn(car, 'control')) out.push({ code: 'control', text: PI_OFF });
  const off = (car.groups || []).filter((g) => !ccPiOn(car, g));
  if (off.length) out.push({ code: 'groups', text: `On here, but off on the Sentry USB: ${off.map(bothNames).join(', ')}. It refuses ${off.length > 1 ? 'these' : 'this'} until you turn ${off.length > 1 ? 'them' : 'it'} on there too: Settings › Sentry Mate control › Control.` });
  for (const [flag, said, text] of PI_CANT) if (car[flag] && (car.groups || []).includes(FLAG_GROUP[flag]) && pi[said] === false) out.push({ code: flag, text });
  if (car.car_code && !ccPiOn(car, 'car_code')) out.push({ code: 'car_code', text: CC_CODE_WARNING });
  if (ccPiOn(car, 'car_code') && !pi.car_code_slots) out.push({ code: 'no_slots', text: 'The Sentry USB asks for a car code, but nobody has one there yet, so it refuses every risky command. Add people there: Sentry Mate control › Car codes.' });
  return out;
}
/** A word this pack does not know is said as the plain state; what is not told is not claimed. */
export function ccPiNow(s) {
  const out = [];
  const ble = s?.ble === 'error' || s?.ble === 'no_key' || s?.ble === 'adapter_off' ? bleText(s.ble, s.ble_why) || 'The Sentry USB has no Bluetooth link to the car now. It goes on trying by itself. If this stays, restart the Sentry USB.' : null;
  if (ble) out.push({ code: 'ble', text: ble });
  if (s?.sched_off === 'tz_unknown') out.push({ code: 'sched_off', text: `${TZ_UNKNOWN.title}. ${TZ_UNKNOWN.text}` });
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
const PAIRED = ['pinned', 'verified', 'pi_key_mismatch', 'needs_repair'];
export const ccPaired = (car) => PAIRED.includes(car?.pairing);
/** Why nothing comes through between a paired Sentry USB and this server, or null. `broker_on` and the car's `login_ok`
 * are false only where the server says so. */
const noLink = (car, broker_on) => (broker_on === false ? 'On, but the built-in MQTT broker is off, so the Sentry USB can’t connect. Turn it on under Pairing, below.'
  : car.login_ok === false ? 'On, but the Sentry USB’s login is gone, so it can’t connect. Pair it again, below.' : null);
export function ccControl(all, car, { broker_on = null } = {}) {
  if (car.auto_off) return { on: false, text: 'Turned itself off', tone: 'bad', why: AUTO_OFF[car.auto_off] || 'It turned itself off. Look at the audit log before you turn it on again.' };
  if (!car.enabled) return { on: false, text: 'Off', tone: 'plain', why: null };
  if (!all) return { on: false, text: 'Waiting', tone: 'warm', why: 'On for this car, but car control is off for every car (the switch under Every car).' };
  if (ccPaired(car) && car.pairing !== 'needs_repair' && noLink(car, broker_on)) return { on: false, text: 'Can’t connect', tone: 'warm', why: noLink(car, broker_on) };
  if (car.pairing === 'pinned') return { on: false, text: 'Waiting', tone: 'warm', why: 'On, but the Sentry USB has not answered yet. It is checked by itself as soon as it connects, and commands work from then on.' };
  if (car.pairing === 'pi_key_mismatch') return { on: false, text: 'Waiting', tone: 'bad', why: 'On, but the Sentry USB signs with another key than the one you entered, so it gets no commands. See Pairing, below.' };
  if (car.pairing !== 'verified') return { on: false, text: 'Waiting', tone: 'warm', why: 'On, but its Sentry USB must be paired first.' };
  if (ccPiOn(car, 'control') === false) return { on: false, text: 'Waiting', tone: 'warm', why: 'On here, but not on the Sentry USB itself. See below.' };
  if (!(car.groups || []).length) return { on: false, text: 'Nothing to send yet', tone: 'warm', why: 'On, but no group of commands is on. Tick one under What may be sent, below, and save.' };
  // (its last status is kept in memory alone: after a restart of this server nothing is known until it connects)
  if (!car.pi) return { on: true, text: 'On, not heard yet', tone: 'warm', why: 'On, but the Sentry USB has not been heard since this server started. Commands work once it connects and its own switches are on.' };
  if (!(car.pi.allow || []).some((g) => car.groups.includes(g))) return { on: false, text: 'Nothing to send yet', tone: 'warm', why: 'On here, but none of the groups that are on here is on at the Sentry USB. See below.' };
  if (!car.pi.online) return { on: true, text: 'On, but offline', tone: 'warm', why: 'The Sentry USB is offline now. Commands work once it connects: it needs power from the car and internet.' };
  return { on: true, text: 'On', tone: 'live', why: null };
}

/**
 * The way from nothing to the first command, in the order it is done. `s`: GET settings/car-control. `done` is what
 * the server and the Sentry USB say now, so a step undone later is open again. `waits`: nothing is left to do for it.
 */
export function ccSetup(s, car) {
  const paired = ccPaired(car) && car.pairing !== 'needs_repair', pi = car.pi;
  const shared = (car.groups || []).filter((g) => (pi?.allow || []).includes(g)), on = !!s.enabled && !!car.enabled && !car.auto_off;
  // (its own switches count only once it says them; a car that is all on here and not heard yet waits for that)
  const there = !!pi && ccPiOn(car, 'control') && shared.length > 0, waits = !pi && on && car.pairing === 'verified' && (car.groups || []).length > 0;
  return [
    { id: 'broker', done: s.broker_on === true || (s.broker_on == null && paired), title: 'Turn on the built-in MQTT broker', text: 'The Sentry USB connects to this server through it.' },
    { id: 'pair', done: paired && car.login_ok !== false, title: 'Pair the Sentry USB', text: 'Make the pairing under Pairing, type its values in at the Sentry USB, then enter its key here.' },
    { id: 'answer', done: car.pairing === 'verified', title: 'Let the Sentry USB connect', text: car.pairing === 'pi_key_mismatch' ? 'It connects, but signs with another key than the one you entered. See Pairing.' : 'It is checked by itself as soon as it connects. Nothing to press.' },
    { id: 'groups', done: !!(car.groups || []).length, title: 'Tick what may be sent, here', text: 'Under What may be sent: tick the groups you want, then save.' },
    waits ? { id: 'pi', done: false, waits, title: 'Waiting to hear from the Sentry USB', text: 'It has not been heard since this server started. It connects by itself once it has power and internet. Not done there yet? On its own page, Settings › Sentry Mate control › Control, turn on “Accept commands from Sentry Mate”, then the same groups.' }
      : { id: 'pi', done: there, title: 'Turn the same on at the Sentry USB', text: 'On its own page, Settings › Sentry Mate control › Control: “Accept commands from Sentry Mate”, then the same groups.' },
    { id: 'on', done: on, title: 'Turn control on', text: car.enabled && !car.auto_off ? 'It is on for this car. Car control for every car is still off.' : 'For this car, with the button under Control of this car.' },
  ];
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

/** What was changed from `a` to `b`, put on the car as it is `now`: a draft never brings back what someone else took off. */
export function ccMerge(a, b, now) {
  const out = { ...now, min: { ...now.min } };
  for (const k of ['enabled', ...FLAG_KEYS, 'car_code']) if (!!a[k] !== !!b[k]) out[k] = !!b[k];
  for (const k of ['groups', 'verbs_off']) out[k] = [...new Set([...gone(now[k], gone(a[k], b[k])), ...gone(b[k], a[k])])];
  for (const k of ['password', 'code']) if (!!a.min?.[k] !== !!b.min?.[k]) out.min[k] = !!b.min?.[k];
  return out;
}
export const ccCarNeeds = (car) => Object.entries(FLAG_GROUP).filter(([k, g]) => car[k] && !(car.groups || []).includes(g)).map(([flag, group]) => ({ flag, group }));
export const ccFlagGroup = (flag) => FLAG_GROUP[flag] || null;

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

export const ccGrantOver = (g, now) => !!g && g.role !== 'none' && g.expires_ms != null && g.expires_ms <= now;
export const ccGrantIdle = (g, tiers = {}) => (g?.role === 'driver' && !g.t2 ? (g.allow || []).filter((v) => tiers[v] >= 2) : []);

export function ccGrantWords(g, tiers = {}) {
  if (!g || g.role === 'none') return 'No access';
  const idle = ccGrantIdle(g, tiers);
  const sched = g.sched === 'edit' ? 'changes the schedules' : g.sched === 'view' ? 'sees the schedules' : null;
  if (g.role === 'viewer') return ['Viewer', sched].filter(Boolean).join(', ');
  const what = [...(g.groups || []).map((x) => ccGroup(x).name), ...(g.allow || []).map((v) => `${ccVerb(v)}${idle.includes(v) ? ' (off: risky)' : ''}`)];
  return [`Driver: ${what.join(', ') || 'nothing yet'}`, (g.deny || []).length ? `not ${g.deny.map(ccVerb).join(', ')}` : null, sched, g.t2 ? 'risky commands too' : null].filter(Boolean).join('; ');
}

const ROLE = { none: 'No access', viewer: 'Viewer', driver: 'Driver' };
const SCHED = { none: 'Doesn’t see the schedules', view: 'Sees the schedules', edit: 'Changes the schedules' };
/** `day(ms)`: the last day of an end, in words. `tiers`: { verb: tier }. `now`: to say that the end kept is over. */
export function ccGrantChanges(a, b, { day = (ms) => new Date(ms - 1).toISOString().slice(0, 10), tiers = {}, now = null } = {}) {
  const x = ccGrant(a), y = ccGrant(b);
  if (y.role === 'none') return x.role === 'none' ? [] : ['No access any more: everything given before is taken away'];
  const out = [];
  if (x.role !== y.role) out.push(`${ROLE[y.role]}${x.role === 'none' ? '' : `, before ${ROLE[x.role].toLowerCase()}`}`);
  const list = (what, ids, name) => { if (ids.length) out.push(`${what}: ${ids.map(name).join(', ')}`); };
  const group = (g) => ccGroup(g).name;
  list('May send', gone(y.groups, x.groups), group);
  list('May no longer send', gone(x.groups, y.groups), group);
  list('Allowed by name', gone(y.allow, x.allow), ccVerb);
  list('No longer allowed by name', gone(x.allow, y.allow), ccVerb);
  list('Not allowed', gone(y.deny, x.deny), ccVerb);
  list('No longer ruled out', gone(x.deny, y.deny), ccVerb);
  if (x.t2 !== y.t2) out.push(y.t2 ? 'Risky commands too, such as opening the car' : 'No risky commands any more');
  if (x.sched !== y.sched) out.push(SCHED[y.sched]);
  if (x.min.password !== y.min.password) out.push(`Risky commands ${y.min.password ? 'ask' : 'no longer ask'} for their password`);
  if (x.min.code !== y.min.code) out.push(`Risky commands ${y.min.code ? 'ask' : 'no longer ask'} for their 2FA code`);
  if (x.cc_slot !== y.cc_slot) out.push(y.cc_slot ? `Car-code slot: ${y.cc_slot}${x.cc_slot ? `, before ${x.cc_slot}` : ''}` : 'No car-code slot any more');
  if (x.expires_ms !== y.expires_ms) out.push(y.expires_ms == null ? 'No end date any more' : `Last day: ${day(y.expires_ms)}${x.expires_ms == null ? '' : `, before ${day(x.expires_ms)}`}`);
  const idle = ccGrantIdle(y, tiers);
  if (idle.length) out.push(`Stays off until “Risky commands too” is ticked: ${idle.map(ccVerb).join(', ')}`);
  if (now != null && ccGrantOver(y, now)) out.push(`Their access ended on ${day(y.expires_ms)}: none of this counts until you give a later day or none`);
  return out;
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

const ERRORS = {
  mqtt_broker_off: 'Turn the built-in MQTT broker on first: the Sentry USB connects to it.',
  too_many_logins: 'The built-in MQTT broker has 16 logins already. Remove one first.',
  pairing_not_started: 'This pairing was not finished within 30 minutes and is gone. Start again.',
  pairing_changed: 'This pairing was started again in another window. The page shows that one now.',
  not_paired: 'Pair the car with its Sentry USB first.',
  needs_repair: 'This server has no command key for the car (restored or moved). Pair it again first.',
  login_removed: 'The Sentry USB’s login went when the built-in MQTT broker was removed. Pair the car again.',
  paired_pis: 'A car is paired with its Sentry USB through this broker. Nothing was changed.',
  changed_meanwhile: 'Someone else changed the same settings meanwhile. Check them and try again.',
  stale_version: 'Someone else changed these settings meanwhile. Check them and try again.',
  session_only: 'Car control works only with your own sign-in, and this request came with another one (an Authorization header). A reverse proxy that asks for a password of its own adds that: let it leave Sentry Mate out, or open Sentry Mate without it.',
};
export function ccErrorText(e) {
  if (e?.code && Object.hasOwn(ERRORS, e.code)) return ERRORS[e.code];
  if (e?.fields) return Object.values(e.fields).join(' ');
  return null;
}
