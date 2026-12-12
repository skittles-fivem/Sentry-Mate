// Tests for carcontrol.js: the words and rules of car control's pages.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  ccCarPath, ccAccountPath, ccGroup, ccVerb, CC_FLAGS, ccFlagOf, CC_RISK, CC_RISK_THEIRS, CC_TRUST, CC_CODE_WARNING, CC_PI, ccPiOn, ccPiProblems, ccTurnOnPi, ccTurnOnRisk, ccPairing, ccControl, ccInUse, ccSteps, ccCarPatch, ccCarAdds, ccCarWords,
  ccChanged, CC_BASICS, ccNoGrant, ccGrant, ccGrantBody, ccSameGrant, ccGrantAdds, ccGrantWords, ccMayUse, ccSlotProblem, ccBrokerUrl, ccErrorText,
} from '../carcontrol.js';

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
    if (plain.includes(' ')) assert.match(readFileSync(new URL('../carcontrol.js', import.meta.url), 'utf8'), new RegExp(`['"]${verb}['"]: '`), verb);
  }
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
  assert.deepEqual(ccControl(true, on), { on: true, text: 'On', tone: 'live', why: null });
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
    ['Off: Access', 'Not allowed: Climate on', 'On: Remote start', 'Risky commands no longer ask everyone for their password']);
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
  assert.equal(ccGrantWords(driver({ ...CC_BASICS, t2: true, sched: 'edit' })), 'Driver: Alerts, Charging, Comfort, Lock, Turn Sentry Mode on; changes the schedules; risky commands too');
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

test('the broker\'s address from a typed host name', () => {
  for (const [t, want] of [['nas.example', 'mqtts://nas.example:8443'], [' NAS ', 'mqtts://nas:8443'], ['https://nas.example/settings', 'mqtts://nas.example:8443'], ['192.0.2.7:443', 'mqtts://192.0.2.7:443'],
    ['2001:db8::7', 'mqtts://[2001:db8::7]:8443'], ['[2001:db8::7]:443', 'mqtts://[2001:db8::7]:443']]) assert.equal(ccBrokerUrl(t, 8443), want, t);
  for (const bad of ['', null, 'localhost', '127.0.0.1', '[::1]', 'a b', 'nas:port', 'nas:99999', '-x', 'user@nas']) assert.equal(ccBrokerUrl(bad, 8443), null, String(bad));
  assert.equal(ccBrokerUrl('nas.example', null), null);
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
