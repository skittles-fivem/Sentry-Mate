// Tests for carcontrol.js: the words and rules of car control's pages.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  ccCarPath, ccAccountPath, ccGroup, ccVerb, CC_FLAGS, ccFlagOf, CC_RISK, CC_RISK_THEIRS, CC_TRUST, CC_CODE_WARNING, CC_PI, ccPiOn, ccPiProblems, ccTurnOnPi, ccTurnOnRisk, ccPairing, ccControl, ccInUse, ccSteps, ccCarPatch, ccCarAdds, ccCarWords,
  ccChanged, CC_BASICS, ccNoGrant, ccGrant, ccGrantBody, ccSameGrant, ccGrantAdds, ccGrantWords, ccMayUse, ccSlotProblem, ccErrorText,
  ccMerge, ccSetup, ccCarNeeds, ccPiCant, ccGrantChanges, ccGrantIdle, ccGrantOver, ccOnControls, ccPiNow,
} from '../carcontrol.js';
import { commandName, SECTIONS } from '../carcommands.js';

const car = (o = {}) => ({ enabled: false, groups: [], verbs_off: [], remote_start: false, key_mgmt: false, key_temporary: false, schedules: false, car_code: false, auto_off: null, pairing: 'verified', ...o, min: { password: false, code: false, ...o.min } });
const pi = (o = {}) => ({ status_age_ms: 4000, online: true, control_on: true, allow: ['access', 'comfort'], car_code_required: false, car_code_slots: 0, remote_start: true, version: '1.0.0', ...o });
const driver = (o = {}) => ({ ...ccNoGrant(), role: 'driver', ...o });

// the server's registry of commands, where the whole repo is there (a pack's own copy of these tests has only ui/)
let registry = null;
try { registry = JSON.parse(readFileSync(new URL('../../../crates/carlink/vectors/registry.json', import.meta.url), 'utf8')); } catch { /* not here */ }

test('every command and group of the server has words of its own', { skip: !registry }, () => {
  const rows = registry.cases.filter((c) => c.op === 'verb' && !c.out.internal && !['basic', 'system'].includes(c.out.group));
  assert.ok(rows.length > 50);
  for (const { in: { verb }, out } of rows) {
    assert.ok(ccGroup(out.group).text, `group ${out.group}`);
    const plain = verb.replace(/-/g, ' ');
    const own = ccVerb(verb);
    assert.ok(own !== verb && !/-[a-z]+-/.test(own), verb);
    // (a command this pack does not know falls back to its id: a new one must be given words)
    if (plain.includes(' ')) assert.notEqual(commandName(verb).toLowerCase(), plain, verb);
  }
  // the words are those of Controls, and a group says under which of its panels it is
  assert.equal(ccVerb('windows-vent'), commandName('windows-vent'));
  const groups = {};
  for (const { in: { verb }, out } of rows) (groups[out.group] ||= []).push({ verb });
  const panels = (g) => ccOnControls({ group: g, verbs: groups[g] });
  const titles = SECTIONS.map((s) => s.title).join(', ');
  for (const g of Object.keys(groups)) for (const name of panels(g) ? [panels(g)] : []) assert.ok(name !== ccGroup(g).name && titles.includes(name.split(', ')[0]), `${g}: ${name}`);
  assert.match(panels('comfort'), /Climate/);
  assert.equal(panels('charging'), null, 'called the same there');
  assert.equal(ccVerb('new-thing'), 'New thing');
  assert.equal(ccVerb('constructor'), 'Constructor');
  for (const f of Object.values(CC_FLAGS)) for (const v of f[2]) assert.ok(rows.some((r) => r.in.verb === v), v);
});

test('each step says what it leaves open and what it stops', () => {
  for (const r of [...Object.values(CC_RISK), ...Object.values(CC_RISK_THEIRS)]) { assert.match(r.off, /^Off: /); assert.match(r.on, /^On: /); }
  assert.match(CC_RISK.car_code.off, /unlock included/);
  assert.match(CC_TRUST[0][1], /no password and no 2FA code/);
  // turning control on: which thing is off is said, and nothing is called off that is on
  assert.match(ccTurnOnRisk({ car_code: false }), /^The car code is off for this car: this server, or anyone/);
  assert.equal(ccTurnOnRisk({ car_code: true }), CC_CODE_WARNING);
});

test('whether commands can go to a car, and why not', () => {
  const on = car({ enabled: true });
  assert.match(ccControl(true, on).why, /no group of commands is on/);
  on.groups = ['comfort'];
  // not heard since the server started: never as if it were ready
  const quiet = ccControl(true, { ...on, pi: null });
  assert.deepEqual([quiet.text, quiet.tone], ['On, not heard yet', 'warm']);
  assert.match(quiet.why, /has not been heard since this server started/);
  on.pi = pi();
  assert.deepEqual(ccControl(true, on), { on: true, text: 'On', tone: 'live', why: null });
  // nothing can come through: said, and only where the server says so
  assert.match(ccControl(true, on, { broker_on: false }).why, /broker is off/);
  assert.match(ccControl(true, { ...on, login_ok: false }, { broker_on: true }).why, /Pair it again/);
  assert.equal(ccControl(true, { ...on, login_ok: true }, { broker_on: true }).on, true);
  // offline: on, but not as if it were ready
  const away = ccControl(true, { ...on, pi: pi({ online: false }) });
  assert.deepEqual([away.on, away.tone], [true, 'warm']);
  assert.match(away.why, /offline now/);
  assert.match(ccControl(true, { ...on, pi: pi({ allow: ['media'] }) }).why, /none of the groups/);
  assert.equal(ccControl(true, car()).text, 'Off');
  assert.match(ccControl(false, on).why, /every car/);
  assert.match(ccControl(true, { ...on, pairing: 'pi_key_mismatch' }).why, /another key/);
  assert.match(ccControl(true, { ...on, pairing: 'pinned' }).why, /has not answered yet/);
  assert.match(ccControl(true, { ...on, pi: pi({ control_on: false }) }).why, /not on the Sentry USB itself/);
  assert.equal(ccControl(true, { ...on, pi: pi() }).on, true);
  // turned itself off: said even with the switch on, and for a reason this pack does not know
  for (const why of ['needs_repair', 'takeover', 'something_new']) assert.equal(ccControl(true, { ...on, auto_off: why }).on, false, why);
  assert.equal(ccPairing('pi_key_mismatch').tone, 'bad');
  assert.equal(ccPairing('some_state').text, 'Some state');
});

test('the Sentry USB\'s own switches: a warning only for what is on here and refused there', () => {
  const codes = (o, p) => ccPiProblems(car({ enabled: true, ...o, pi: p })).map((x) => x.code);
  // not heard yet: nothing is known, so nothing is claimed
  assert.deepEqual(codes({ groups: ['access'], car_code: true }, null), []);
  assert.equal(ccPiOn(car(), 'control'), null);
  assert.equal(ccTurnOnPi(car()), CC_PI.control);
  assert.deepEqual(codes({ groups: ['access', 'comfort'], remote_start: true }, pi()), []);
  assert.equal(ccTurnOnPi(car({ groups: ['access'], pi: pi() })), null);
  assert.deepEqual(codes({ groups: ['access'] }, pi({ control_on: false })), ['control']);
  assert.deepEqual(codes({ groups: ['access', 'media'] }, pi()), ['groups']);
  assert.match(ccPiProblems(car({ groups: ['access', 'media'], pi: pi() }))[0].text, /off on the Sentry USB: Media\. It refuses this /);
  // a group is called as the Sentry USB calls it there too
  assert.match(ccPiProblems(car({ groups: ['admin'], pi: pi() }))[0].text, /Car settings \(there: Admin\)/);
  // "off" there can be its key, not its switch
  assert.match(ccPiProblems(car({ enabled: true, groups: ['access'], pi: pi({ control_on: false }) }))[0].text, /Bluetooth key is missing or is for another car/);
  // what its software can't do: nothing is claimed until it says so
  assert.equal(ccPiCant(car({ pi: pi() }), 'key_mgmt'), null);
  assert.match(ccPiCant(car({ pi: pi({ key_add: false, key_remove: true }) }), 'key_mgmt'), /can remove a key, but can’t add one/);
  assert.deepEqual(codes({ groups: ['admin'], key_temporary: true, key_mgmt: true }, pi({ allow: ['admin'], key_add: false, key_temporary: false })), ['key_temporary', 'key_mgmt']);
  // remote start goes with Access there, and only where its software can do it
  assert.equal(ccPiOn({ pi: pi() }, 'remote_start'), true);
  assert.equal(ccPiOn({ pi: pi({ allow: ['comfort'] }) }, 'remote_start'), false);
  assert.deepEqual(codes({ groups: ['access'], remote_start: true }, pi({ remote_start: false })), ['remote_start']);
  // the car code: on here alone protects nothing; on there with nobody who has one refuses everything risky
  assert.deepEqual(codes({ car_code: true }, pi()), ['car_code']);
  assert.deepEqual(codes({ car_code: true }, pi({ car_code_required: true, car_code_slots: 2 })), []);
  assert.deepEqual(codes({}, pi({ car_code_required: true })), ['no_slots']);
  assert.match(ccTurnOnRisk(car({ pi: pi({ car_code_required: true }) })), /^The Sentry USB asks for a car code/);
  assert.equal(ccTurnOnRisk(car({ car_code: true, pi: pi() })), CC_CODE_WARNING);
});

test('why its Bluetooth or its schedules don\'t work now, each with what to do', () => {
  const says = (s) => ccPiNow(s).map((x) => x.text);
  for (const s of [null, undefined, {}, { ble: null }, { ble: 'connected', ble_why: null, sched_off: null }, { ble: 'connecting' }, { ble: 'connected', ble_why: 'paused' }, { sched_off: 'something_new' }]) assert.deepEqual(says(s), [], JSON.stringify(s));
  const why = ['telemetry_off', 'no_answer_yet', 'repair_required', 'paused', 'reconnecting', null, 'something_new', 'toString'].map((ble_why) => says({ ble: 'error', ble_why }));
  for (const t of why) assert.equal(t.length, 1);
  assert.equal(new Set(why.slice(0, 6).map(([t]) => t)).size, 6, 'each has words of its own');
  assert.deepEqual([why[6], why[7]], [why[5], why[5]]);
  assert.match(why[0][0], /Bluetooth car data/);
  assert.match(why[2][0], /Pair it with the car again/);
  assert.match(says({ ble: 'no_key' })[0], /key card/);
  assert.match(says({ ble: 'adapter_off' })[0], /turned off/);
  assert.deepEqual(ccPiNow({ ble: 'error', sched_off: 'tz_unknown' }).map((x) => x.code), ['ble', 'sched_off']);
});

test('a server nobody set up has nothing of it on the other pages', () => {
  const c = { ...car(), pairing: 'unpaired', who: [{ role: 'admin', grant: null }] };
  assert.equal(ccInUse(null), false);
  assert.equal(ccInUse({ enabled: false, cars: [c] }), false);
  assert.equal(ccInUse({ enabled: true, cars: [c] }), true);
  for (const more of [{ pairing: 'awaiting_pi_key' }, { groups: ['comfort'] }, { who: [{ role: null, grant: { role: 'driver' } }] }]) assert.equal(ccInUse({ enabled: false, cars: [{ ...c, ...more }] }), true);
});

test('a car\'s change: only what differs, and whether it allows more', () => {
  const a = car({ enabled: true, groups: ['comfort', 'access'], min: { password: true } });
  assert.deepEqual(ccCarPatch(a, car({ ...a, groups: ['access', 'comfort'] })), {}, 'the order is no change');
  const b = car({ ...a, groups: ['access', 'comfort', 'media'], min: { password: true, code: true } });
  assert.deepEqual(ccCarPatch(a, b), { groups: ['access', 'comfort', 'media'], min: { code: true } });
  assert.equal(ccCarAdds(a, b), true);
  for (const [more, adds] of [[{ groups: ['access'] }, false], [{ verbs_off: ['unlock'] }, false], [{ car_code: true }, false], [{ min: { password: true, code: true } }, false], [{ enabled: false }, false],
    [{ min: { password: false } }, true], [{ remote_start: true }, true], [{ schedules: true }, true]]) assert.equal(ccCarAdds(a, car({ ...a, ...more })), adds, JSON.stringify(more));
  assert.equal(ccCarAdds(car({ car_code: true }), car()), true);
  assert.equal(ccCarAdds(car({ verbs_off: ['unlock'] }), car()), true);
  assert.deepEqual(ccCarWords(a, car({ ...a, groups: ['comfort'], verbs_off: ['climate-on'], remote_start: true, min: { password: false } })),
    ['Off: Access', 'Not allowed: Turn climate on', 'On: Driving without a key (remote start)', 'Risky commands no longer ask everyone for their password']);
  // nothing is offered for what is not there; a change of what is stored for it has words all the same
  assert.ok(!('schedules' in CC_FLAGS));
  assert.deepEqual(ccCarWords(car({ schedules: true }), car()), ['Off: Commands at set times']);
  assert.deepEqual(ccCarNeeds(car({ remote_start: true, key_mgmt: true, groups: ['admin'] })), [{ flag: 'remote_start', group: 'access' }]);
});

test('what was ticked goes on top of what someone else changed', () => {
  const from = car({ groups: ['comfort', 'access'], min: { password: true } }), to = car({ ...from, groups: ['comfort', 'access', 'media'], car_code: true });
  // meanwhile another admin took Access off, left a command out and asked for a code
  const now = car({ groups: ['comfort'], verbs_off: ['honk'], min: { password: true, code: true } });
  const d = ccMerge(from, to, now);
  assert.deepEqual([d.groups, d.verbs_off, d.car_code, d.min], [['comfort', 'media'], ['honk'], true, { password: true, code: true }]);
  assert.deepEqual(ccCarPatch(now, d), { groups: ['comfort', 'media'], car_code: true });
  assert.deepEqual(ccCarPatch(now, ccMerge(from, from, now)), {}, 'nothing ticked, nothing to save');
});

test('the set-up: one step after the other, with an end', () => {
  const next = (s, c) => ccSetup(s, c).find((x) => !x.done)?.id ?? null;
  const all = { broker_on: true, enabled: false };
  assert.equal(next({ ...all, broker_on: false }, car({ pairing: 'unpaired' })), 'broker');
  assert.equal(next(all, car({ pairing: 'unpaired' })), 'pair');
  assert.equal(next(all, car({ pairing: 'awaiting_pi_key' })), 'pair');
  assert.equal(next(all, car({ pairing: 'pinned' })), 'answer');
  assert.equal(next(all, car()), 'groups');
  assert.equal(next(all, car({ groups: ['access'] })), 'pi');
  assert.equal(next(all, car({ groups: ['media'], pi: pi() })), 'pi', 'another group is on there');
  assert.equal(next(all, car({ groups: ['access'], pi: pi() })), 'on');
  assert.equal(next(all, car({ groups: ['access'], pi: pi(), enabled: true })), 'on', 'every car is off still');
  assert.equal(next({ ...all, enabled: true }, car({ groups: ['access'], pi: pi(), enabled: true })), null);
  // all on here and not heard yet: its own switches are never taken for on, and it is said that this waits
  const waits = ccSetup({ enabled: true }, car({ groups: ['access'], enabled: true, pi: null }));
  assert.deepEqual(waits.filter((s) => !s.done).map((s) => [s.id, s.waits]), [['pi', true]]);
  assert.match(waits.find((s) => s.id === 'pi').title, /Waiting to hear/);
  // a server that does not say how the broker is
  assert.equal(next({ enabled: true }, car({ groups: ['access'], enabled: true, pi: pi() })), null);
});

test('a grant: what is sent, the same one, and whether it gives more', () => {
  assert.deepEqual(ccGrantBody(ccGrant(null)), { role: 'none' });
  const api = { role: 'driver', groups: ['comfort', 'alerts'], allow: ['lock'], deny: [], sched: 'view', t2: false, cc_slot: null, min: { password: false, code: false }, expires_ms: 5, by: 'a1', at_ms: 1 };
  const g = ccGrant(api);
  assert.ok(!('by' in g) && !('at_ms' in g));
  assert.equal(ccSameGrant(api, g), true);
  assert.equal(ccSameGrant(null, ccNoGrant()), true);
  // a viewer sends nothing, whatever the form still has
  assert.deepEqual(ccGrantBody({ ...g, role: 'viewer', sched: 'edit', t2: true }), { ...ccNoGrant(), role: 'viewer', sched: 'view', expires_ms: 5 });
  assert.equal(ccGrantAdds(null, ccNoGrant()), false);
  assert.equal(ccGrantAdds(null, { ...ccNoGrant(), role: 'viewer' }), true);
  for (const [more, adds] of [[{ groups: ['comfort'] }, false], [{ deny: ['honk'] }, false], [{ min: { password: true, code: false } }, false], [{ expires_ms: 4 }, false], [{ role: 'viewer' }, false],
    [{ groups: ['alerts', 'comfort', 'media'] }, true], [{ allow: ['lock', 'unlock'] }, true], [{ t2: true }, true], [{ sched: 'edit' }, true], [{ cc_slot: 'cc-1a2b3c4d' }, true], [{ expires_ms: null }, true], [{ expires_ms: 6 }, true]]) {
    assert.equal(ccGrantAdds(api, { ...g, ...more }), adds, JSON.stringify(more));
  }
  assert.equal(ccGrantWords(null), 'No access');
  assert.equal(ccGrantWords(driver({ ...CC_BASICS, t2: true, sched: 'edit' })), 'Driver: Alerts, Charging, Comfort, Lock the car, Turn Sentry Mode on; changes the schedules; risky commands too');
});

test('a change of a grant in words: what is taken away too', () => {
  const a = driver({ groups: ['comfort', 'alerts'], allow: ['lock'], t2: true, min: { password: true, code: false }, cc_slot: 'cc-1a2b3c4d', expires_ms: 86_400_000 });
  const b = driver({ groups: ['comfort'], allow: ['lock', 'unlock'], t2: false, sched: 'view' });
  assert.deepEqual(ccGrantChanges(a, b, { tiers: { unlock: 2 } }), ['May no longer send: Alerts', 'Allowed by name: Unlock the car', 'No risky commands any more', 'Sees the schedules',
    'Risky commands no longer ask for their password', 'No car-code slot any more', 'No end date any more', 'Stays off until “Risky commands too” is ticked: Unlock the car']);
  assert.match(ccGrantChanges(a, null)[0], /No access any more/);
  assert.deepEqual(ccGrantChanges(null, driver())[0], 'Driver');
  assert.deepEqual(ccGrantChanges(a, a), []);
  // an end that is over and stays: what is changed counts for nothing, and that is said
  const more = { ...a, groups: ['comfort', 'alerts', 'media'] }, over = /ended on 1970-01-01: none of this counts/;
  assert.match(ccGrantChanges(a, more, { now: 86_400_000 }).at(-1), over);
  assert.deepEqual(ccGrantChanges(a, more, { now: 86_399_999 }), ['May send: Media']);
  assert.doesNotMatch(ccGrantChanges(a, { ...more, expires_ms: null }, { now: 9e9 }).join(), over);
  assert.deepEqual([ccGrantOver(a, 9e9), ccGrantOver(b, 9e9), ccGrantOver(null, 9e9), ccGrantOver({ role: 'none', expires_ms: 1 }, 9e9)], [true, false, false, false]);
  // a risky command allowed by name does nothing without "Risky commands too"
  assert.deepEqual(ccGrantIdle(b, { unlock: 2, lock: 1 }), ['unlock']);
  assert.deepEqual(ccGrantIdle({ ...b, t2: true }, { unlock: 2 }), []);
  assert.match(ccGrantWords(b, { unlock: 2 }), /Unlock the car \(off: risky\)/);
});

test('who may use what of a group', () => {
  const access = { group: 'access', admin_only: false, verbs: [{ verb: 'unlock', tier: 2 }, { verb: 'trunk-close', tier: 1 }, { verb: 'remote-start', tier: 2, admin_only: true }] };
  const cars = car({ groups: ['access', 'schedules', 'software'] });
  const admin = { role: 'admin' };
  // remote start has a switch of its own
  assert.deepEqual(ccMayUse(cars, admin, access), { mark: 'all', verbs: ['unlock', 'trunk-close'] });
  assert.equal(ccFlagOf('remote-start'), 'remote_start');
  assert.deepEqual(ccMayUse({ ...cars, remote_start: true }, admin, access).verbs, ['unlock', 'trunk-close', 'remote-start']);
  assert.equal(ccMayUse(car(), admin, access).mark, 'none', 'the group is off for the car');
  const who = (g) => ({ role: 'driver', grant: driver(g) });
  assert.deepEqual(ccMayUse(cars, who({ groups: ['access'] }), access), { mark: 'some', verbs: ['trunk-close'] });
  assert.equal(ccMayUse(cars, who({ groups: ['access'], t2: true }), access).mark, 'all');
  assert.equal(ccMayUse(cars, who({ groups: ['access'], deny: ['trunk-close'] }), access).mark, 'none');
  assert.deepEqual(ccMayUse({ ...cars, remote_start: true }, who({ allow: ['remote-start', 'unlock'], t2: true }), access).verbs, ['unlock'], 'never what is for admins only');
  assert.equal(ccMayUse(cars, { role: null, grant: driver({ groups: ['access'] }) }, access).mark, 'none', 'ended');
  const sched = { group: 'schedules', admin_only: false, verbs: [{ verb: 'sched-add', tier: 1 }] };
  assert.equal(ccMayUse(cars, who({ sched: 'view' }), sched).mark, 'view');
  assert.equal(ccMayUse(cars, who({ sched: 'edit' }), sched).mark, 'all');
  assert.equal(ccMayUse(cars, who({ groups: ['software'] }), { group: 'software', admin_only: true, verbs: [{ verb: 'sw-update-cancel', tier: 1 }] }).mark, 'none');
});

test('the steps in words', () => {
  assert.equal(ccSteps({}), 'Confirm only');
  assert.equal(ccSteps({ password: true, code: true, car_code: true }), 'Password + 2FA code + car code');
  assert.equal(ccSteps({ code: true }), '2FA code');
});

test('slots, addresses and errors', () => {
  assert.equal(ccSlotProblem('cc-1a2b3c4d'), null);
  for (const bad of ['', 'cc-1A2B3C4D', 'cc-123', '123456']) assert.ok(ccSlotProblem(bad), bad);
  assert.equal(ccCarPath('c1'), 'cars/c1/control/pairing');
  assert.equal(ccCarPath('c1', 'off'), 'cars/c1/control/off');
  assert.equal(ccAccountPath('a2'), 'accounts/a2/car-control');
  assert.match(ccErrorText({ code: 'pairing_not_started' }), /30 minutes/);
  assert.equal(ccErrorText({ code: 'bad_input', fields: { pi_key: 'Not a key.' } }), 'Not a key.');
  assert.equal(ccErrorText({ code: 'toString' }), null);
});

test('what is drawn is drawn again when it was changed elsewhere', () => {
  const s = (over = {}, car = {}) => ({ version: 'v1', enabled: true, cars: [{ car: 'c1', enabled: true, auto_off: null, pi: {}, ...car }], ...over });
  assert.equal(ccChanged(s(), s({}, { pi: { control_on: true } })), false, 'the Sentry USB’s own switches are drawn beside');
  for (const [o, c] of [[{ enabled: false }], [{ version: 'v2' }], [{}, { enabled: false }], [{}, { auto_off: 'takeover' }], [{ cars: [] }]]) assert.equal(ccChanged(s(), s(o, c)), true, JSON.stringify([o, c]));
});
