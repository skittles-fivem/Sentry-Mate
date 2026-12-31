// The Controls tab's rules and words (shared/carcommands.js; docs/car-control.md, H).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import * as cc from '../carcommands.js';

// the registry's own words for every command (crates/carlink), which the pages must agree with
const REGISTRY = JSON.parse(readFileSync(new URL('../../../crates/carlink/vectors/registry.json', import.meta.url), 'utf8')).cases;
const PAGE_ROWS = cc.SECTIONS.flatMap((s) => s.rows.map((r) => [s, r]));

const T = 1_790_000_000_000;
const VERBS = [['wake', 0, 'basic'], ['lock', 0, 'security'], ['sentry-off', 2, 'security'], ['unlock', 2, 'access'], ['climate-on', 0, 'comfort'], ['climate-keeper', 1, 'comfort'], ['sunroof', 2, 'access'], ['tonneau', 2, 'access'],
  ['cabin-overheat', 0, 'comfort'], ['door-open', 2, 'access'], ['set-charge-limit', 0, 'charging']].map(([verb, tier, group]) => ({ verb, tier, group }));
const answer = (over = {}) => ({
  role: 'admin', verbs: VERBS, steps: { password: false, code: false, car_code: false, set_by_admin: [] },
  reachability: { control: 'on', online: true, status_age_ms: 12_000, ble: 'connected', rssi: -58, clock_synced: true, clock_skew_ms: 100, control_on: true, ...over.reach },
  car_state: { gear: { value: 'P', source: 'pi', age_ms: 42_000 }, asleep: { value: false, source: 'pi', age_ms: 60_000 }, locked: { value: true, source: 'pi', age_ms: 9000 }, ...over.state },
  pi: { version: '1', allow: ['security', 'access', 'comfort', 'charging', 'alerts', 'media', 'software', 'admin'], relock_s: 45 }, pending: [], banners: over.banners || [], ...over.top,
});
const read = (over) => cc.readControl(answer(over), T);
const codes = (over, opt) => { const c = read(over); return cc.banners(c, c.state, T, opt).map((b) => b.code); };

test('every state has its banner, and turns off what it should', () => {
  assert.deepEqual(codes({}), []);
  for (const [over, code, blocks] of [
    [{ reach: { control: 'unpaired', status_age_ms: null } }, 'unpaired', 'all'], [{ reach: { control: 'needs_repair' } }, 'needs_repair', 'all'],
    [{ reach: { control: 'car_off' } }, 'control_off', 'all'], [{ reach: { control: 'off' } }, 'control_off', 'all'], [{ reach: { control: 'takeover' } }, 'control_off', 'all'],
    [{ reach: { control_on: false } }, 'pi_control_off', 'all'], [{ reach: { status_age_ms: 75_001 } }, 'pi_offline', 'all'], [{ reach: { status_age_ms: null } }, 'pi_offline', 'all'],
    [{ reach: { ble: 'error' } }, 'ble_down', 'all'], [{ reach: { ble: 'connecting' } }, 'ble_down', 'not-wake'], [{ top: { pi: { version: '1', allow: [] } } }, 'pi_no_groups', 'all'],
    [{ banners: [{ code: 'not_verified' }], reach: { status_age_ms: null } }, 'not_verified', 'all'], [{ banners: [{ code: 'broker_off' }], reach: { status_age_ms: null } }, 'broker_off', 'all'], [{ banners: [{ code: 'no_login' }], reach: { status_age_ms: null } }, 'no_login', 'all'],
    [{ banners: [{ code: 'no_groups' }], top: { verbs: [] } }, 'no_groups', 'all'], [{ banners: [{ code: 'relock_failed', at_ms: T - 5 }] }, 'relock_failed', null], [{ banners: [{ code: 'not_in_history', ids: ['a'] }] }, 'not_in_history', null], [{ state: { gear: { value: 'D', source: 'can', age_ms: 2000 } } }, 'not_in_park', 'not-wake'],
    [{ reach: { clock_synced: false } }, 'clock', 'all'], [{ reach: { clock_skew_ms: -12_000 }, banners: [{ code: 'clock', at_ms: T }] }, 'clock', 'all'], [{ banners: [{ code: 'not_in_park', at_ms: T }], state: { gear: { value: 'P', source: 'pi', age_ms: 9e6 } } }, 'not_in_park', 'not-wake'], [{ reach: { server_clock_ok: false } }, 'server_clock', 'all'],
    [{ reach: { takeover_ms: T - 3_600_000 }, banners: [{ code: 'takeover', at_ms: T - 3_600_000 }] }, 'takeover', null], [{ banners: [{ code: 'bad_signature' }] }, 'bad_signature', 'all'],
  ]) {
    const c = read(over), list = cc.banners(c, c.state, T);
    assert.deepEqual(list.map((b) => [b.code, b.blocks]), [[code, blocks]], code);
    assert.equal(!!cc.blockedBy(list, 'lock'), blocks != null);
    assert.equal(!!cc.blockedBy(list, 'wake'), blocks === 'all');
  }
  assert.deepEqual(codes({ banners: [{ code: 'takeover', at_ms: T - 86_400_001 }] }), [], 'a day later it is over');
  assert.deepEqual(codes({ reach: { takeover_ms: T - 1000 } }), [], 'put away by an admin: the server says it no more');
  const link = (takeover_ms) => { const c = cc.withLink(read({ reach: { takeover_ms: T - 1000 } }), { car: 'c1', status_age_ms: 0, takeover_ms }, T); return cc.banners(c, c.state, T).map((b) => b.code); };
  assert.deepEqual([link(T - 1000), link(T - 10)], [[], ['takeover']], 'and only a newer one is news');
  assert.deepEqual(codes({ reach: { clock_skew_ms: 12_000 } }), [], 'one late status says nothing: the server calls it off after two');
  assert.deepEqual(codes({ banners: [{ code: 'not_in_park', at_ms: T }], state: { gear: { value: 'P', source: 'can', age_ms: 1000 } } }), [], 'a live gear is newer');
  assert.deepEqual(codes({ reach: { ble: 'error' }, state: { gear: { value: 'R', source: 'pi', age_ms: 3000 } } }), ['ble_down', 'not_in_park']);
});

test('why there is no Bluetooth link, and what to do about it', () => {
  const text = (ble, ble_why) => { const c = read({ reach: { ble, ble_why } }); return cc.banners(c, c.state, T).find((b) => b.code === 'ble_down').text; };
  for (const [why, re] of [['telemetry_off', /Turn on “Bluetooth car data”/], ['no_answer_yet', /has not answered.*pair it with the car again/], ['repair_required', /does not accept.*key card/], ['paused', /keep the car awake.*Try again/], ['reconnecting', /connecting again by itself.*Wait/]]) assert.match(text('error', why), re, why);
  for (const why of [null, undefined, 'something_new', 'constructor']) assert.match(text('error', why), /^It connects again by itself/);
  assert.match(text('no_key', null), /key card/);
  // a link event says its reason and what is off; one of an older server has none: the old one is not said of the new state
  const now = cc.withLink(read({ reach: { ble: 'error', ble_why: 'reconnecting' } }), { ble: 'error', ble_why: 'paused', sched_off: 'tz_unknown' }, T);
  assert.deepEqual([now.ble_why, now.sched_off, cc.withLink(now, { sched_off: null, ble: 'connected', ble_why: null }, T).sched_off], ['paused', 'tz_unknown', null]);
  const c = cc.withLink(read({ reach: { ble: 'error', ble_why: 'paused' } }), { ble: 'connecting' }, T);
  assert.equal(c.ble_why, null);
  assert.equal(cc.withLink(read({ reach: { ble: 'error', ble_why: 'paused' } }), { ble: 'error' }, T).ble_why, 'paused');
  assert.match(cc.refusal({ code: 'ble_down', detail: { ble: 'adapter_off' } }), /turned off on the Sentry USB.*Nothing was sent\.$/);
  assert.match(cc.refusal({ code: 'ble_down', detail: { ble: 'error', ble_why: 'paused' } }), /keep the car awake.*Nothing was sent\.$/);
  assert.match(cc.refusal({ code: 'ble_down' }), /no Bluetooth link to the car right now\. Nothing was sent\.$/);
});

test('a Sentry USB without a time zone runs no schedules, and that holds no button here', () => {
  const c = read({ reach: { sched_off: 'tz_unknown' } }), [b] = cc.banners(c, c.state, T);
  assert.deepEqual([b.code, b.blocks, cc.chips(c, c.state, T).find((x) => x.id === 'control').text], ['sched_off', null, 'On']);
  assert.match(b.text, /Set it on its own page/);
  assert.deepEqual(codes({ reach: { sched_off: 'something_new' } }), []);
});

test('control that is off on the Sentry USB with its switch on: the key is said', () => {
  const c = read({ reach: { control_on: false } });
  assert.match(cc.banners(c, c.state, T)[0].text, /on there already, its Bluetooth key is missing/);
  assert.match(cc.refusal({ code: 'pi_control_off' }), /Bluetooth key is missing/);
  const of = (msg) => cc.failText({ code: 'control_off', msg });
  assert.match(of('the BLE key is for a different car'), /is for another car\. Set up/);
  assert.match(of('no BLE car key'), /has no Bluetooth key for this car/);
  assert.match(of('control is off'), /^Control is off on the Sentry USB\. If that switch is on there already/);
});

test('the names of the battery\'s heating are those of Schedules', () => {
  const row = cc.SECTIONS.flatMap((s) => s.rows).find((r) => r.id === 'precond');
  assert.deepEqual([row.label, row.hint], ['Battery preconditioning', 'Now, by the car itself']);
  assert.equal(cc.commandName('battery-precondition', { on: true }), 'Turn battery preconditioning on');
  assert.equal(cc.targetText('battery-precondition', { on: false }), 'battery preconditioning off');
  assert.equal(cc.commandName('warmup-set'), 'Change automatic warm-up');
});

test('an address is for admins, and only an admin can acknowledge', () => {
  const c = read({ banners: [{ code: 'takeover', at_ms: T - 1000, address: '192.0.2.44' }, { code: 'bad_signature' }] });
  const text = (admin) => cc.banners(c, c.state, T, { admin, formatTime: () => '14:02' });
  assert.match(text(true).find((b) => b.code === 'takeover').title, /at 14:02 \(from 192\.0\.2\.44\)$/);
  assert.doesNotMatch(text(false).find((b) => b.code === 'takeover').title, /192/);
  assert.deepEqual([true, false].map((a) => text(a).find((b) => b.code === 'bad_signature').ack?.what), ['bad_signature', undefined]);
  // each warning is put away on its own, and its way out comes before that
  const all = read({ banners: ['takeover', 'bad_signature', 'relock_failed', 'not_in_history'].map((code) => ({ code, at_ms: T - 1000 })) });
  const of = (admin) => cc.banners(all, all.state, T, { admin });
  assert.deepEqual(of(true).map((b) => [b.code, b.ack.what]), [['bad_signature', 'bad_signature'], ['relock_failed', 'relock'], ['not_in_history', 'pi_log'], ['takeover', 'takeover']]);
  assert.deepEqual(of(true)[0].links.map((l) => l.to), ['audit', 'car-control']);
  assert.equal(of(true)[1].lock, true);
  assert.ok(of(false).every((b) => !b.ack && !b.links.length));
});

test('a server that can\'t be reached is said as that, not as a Sentry USB that is offline', () => {
  const c = read({}), later = T + 600_000, list = cc.banners(c, c.state, later, { lost_ms: T, formatTime: () => '9:31' });
  assert.deepEqual(list.map((b) => [b.code, b.blocks]), [['server_lost', 'all']]);
  assert.match(list[0].text, /what was known at 9:31/);
  assert.equal(cc.chips(c, c.state, later, { list, lost_ms: T }).find((x) => x.id === 'pi').text, 'Not known now');
});

test('the label of Control does not say On while nothing can be sent', () => {
  const label = (over) => { const c = read(over); return cc.chips(c, c.state, T).find((x) => x.id === 'control').text; };
  assert.deepEqual([label({}), label({ reach: { control: 'off' } }), label({ reach: { control: 'car_off' } }), label({ reach: { status_age_ms: null } }), label({ banners: [{ code: 'bad_signature' }] })],
    ['On', 'Off for every car', 'Off for this car', 'On, waiting for the Sentry USB', 'On, but blocked']);
});

test('a wrong signature is told at once, and gone once an admin looked at it', () => {
  const told = cc.withLink(read({}), { car: 'c1', online: true, status_age_ms: 0, bad_signature_ms: T - 5 }, T);
  assert.deepEqual(told.banners.filter((b) => b.code === 'bad_signature'), [{ code: 'bad_signature', at_ms: T - 5 }]);
  assert.equal(cc.blockedBy(cc.banners(told, told.state, T), 'wake').code, 'bad_signature');
  assert.deepEqual(cc.withLink(told, { car: 'c1', online: true, status_age_ms: 0, bad_signature_ms: null }, T).banners, []);
  assert.deepEqual(cc.withLink(told, { car: 'c1', online: true, status_age_ms: 0 }, T).banners, told.banners, 'not said: as it was');
});

test('the labels: ages count, and only CAN is called live', () => {
  const c = read({});
  const chip = (id, c2 = c, t = T) => cc.chips(c2, c2.state, t).find((x) => x.id === id);
  assert.equal(chip('pi').text, 'Online · 12 s');
  assert.equal(chip('pi', c, T + 5000).text, 'Online · 17 s');
  assert.equal(chip('pi', c, T + 3 * 3_600_000).text, 'Offline · last heard 3 h ago');
  assert.equal(chip('ble').text, 'Connected (−58 dBm)');
  assert.equal(chip('car').text, 'Parked · Sentry USB, Bluetooth, 42 s ago');
  assert.equal(chip('clock'), undefined);
  const d = read({ state: { gear: { value: 'D', source: 'can', age_ms: 2000 } } });
  assert.equal(chip('car', d).text, 'In Drive · Live CAN, 2 s ago');
  const s = read({ state: { asleep: { value: true, source: 'pi', age_ms: 9000 } } });
  assert.match(chip('car', s).text, /^Asleep/);
  assert.equal(cc.sourceText('smo'), 'Car log');
  // a row's age only where it is clearly older than the newest value: the top says the rest
  const at = (ms) => ({ value: true, source: 'can', at_ms: ms }), vals = { locked: at(T - 2000), volume: at(T - 11 * 60_000), p2d_on: at(T - 3 * 3_600_000) };
  assert.deepEqual(Object.values(vals).map((x) => cc.olderText(x, vals, T)), ['', '', '3 h ago']);
  assert.equal(cc.olderText(at(T - 3 * 3_600_000), { a: at(T - 3 * 3_600_000 - 60_000) }, T), '', 'a car asleep for hours: all as old');
  assert.equal(cc.olderText(vals.p2d_on, { p2d_on: vals.p2d_on, asleep: at(T - 1000), gear: at(T - 1000) }, T), '', 'every status says these anew');
  const two = (at_ms, also_ms) => cc.olderText({ at_ms, also_ms }, vals, T), H = 3_600_000;
  assert.deepEqual([two(T, T), two(T, T - 3 * H), two(T - 3 * H, T), two(T - 2 * H, T - 3 * H)], ['', 'doors: 3 h ago', 'lock: 3 h ago', '3 h ago']);
  const un = { ...read({}), control: 'unpaired' };
  assert.deepEqual(cc.chips(un, { locked: at(T - 72 * H), asleep: at(T) }, T).map((x) => x.text), ['Not paired', 'Heard 3 days ago']);
  assert.deepEqual(cc.chips(un, {}, T).map((x) => x.id), ['control']);
  assert.equal(cc.olderText({ value: 1, at_ms: null }, vals, T), '');
  // nobody says the gear now: the last one of a log, as what it is
  const n = read({ reach: { status_age_ms: null }, state: { gear: null, asleep: null } });
  const car = (values) => cc.chips(n, values, T).find((x) => x.id === 'car').text;
  assert.equal(car({ gear_seen: { value: 'P', source: 'smo', at_ms: T - 7_200_000 } }), 'Was parked · Car log, 2 h ago');
  assert.equal(car({}), 'Nothing heard yet');
});

test('what an account may use: rows without a verb go, args decide the tier', () => {
  const verbs = read({}).verbs, rows = (id) => cc.sectionsFor(verbs).find((s) => s.id === id)?.rows.map((r) => r.id);
  assert.deepEqual(cc.sectionsFor(verbs).map((s) => s.id), ['security', 'access', 'climate', 'charging']);
  assert.deepEqual(rows('security'), ['lock', 'sentry']);
  assert.deepEqual(cc.sectionsFor([]), []);
  const tier = (verb, args) => cc.actionOf(verbs, verb, args)?.tier;
  assert.deepEqual([tier('climate-keeper', { mode: 'dog' }), tier('climate-keeper', { mode: 'camp' })], [1, 0]);
  assert.deepEqual([tier('tonneau', { action: 'open' }), tier('tonneau', { action: 'close' }), tier('tonneau', { action: 'stop' })], [2, 1, 0]);
  assert.deepEqual([tier('sunroof', { action: 'close' }), tier('sunroof', { action: 'vent' })], [0, 2]);
  assert.equal(cc.actionOf(verbs, 'honk'), null);
  // a driver with comfort alone gets the sunroof's close only
  const comfort = [{ verb: 'sunroof', tier: 0, group: 'comfort' }];
  assert.equal(cc.actionOf(comfort, 'sunroof', { action: 'open' }), null);
  assert.deepEqual(cc.sectionsFor(comfort).map((s) => [s.id, s.rows.map((r) => r.actions.map((a) => a.label))]), [['access', [['Close']]]]);
  // what the Sentry USB leaves off or does not know is not offered
  const few = read({ top: { pi: { allow: ['security'], verbs: ['wake', 'lock', 'climate-on'] } } });
  assert.deepEqual(few.verbs.map((v) => v.verb), ['wake', 'lock']);
  assert.deepEqual(few.off_groups, ['comfort']);
  // no status yet (a restart): nothing is told, so nothing is hidden
  assert.equal(read({ top: { pi: { allow: [], verbs: [] } } }).verbs.length, VERBS.length);
  // (Wake goes with any other group there, but not with the schedules alone)
  assert.deepEqual(read({ top: { pi: { version: '1', allow: ['schedules'] } } }).verbs, []);
});

test('unlock stands apart from lock', () => {
  const at = (verb) => cc.SECTIONS.flatMap((s) => s.rows.map((r) => [s, r])).find(([, r]) => r.actions?.some((a) => a.verb === verb));
  assert.notEqual(at('lock')[0].id, at('unlock')[0].id);
  assert.equal(at('unlock')[1].apart, true);
  assert.equal(at('unlock')[0].rows.at(-1).id, 'unlock');
});

test('each thing of the car stands once, and Unlock never among the everyday rows', () => {
  const ids = PAGE_ROWS.map(([, r]) => r.id), values = PAGE_ROWS.map(([, r]) => r.value).filter(Boolean);
  assert.equal(new Set(ids).size, ids.length);
  assert.deepEqual(values.filter((v, i) => values.indexOf(v) !== i), [], 'a value in two rows');
  // few folds: only what is rarely used, all in one section, whose line names what is in it
  assert.deepEqual([...new Set(PAGE_ROWS.filter(([, r]) => r.more).map(([s]) => s.id))], ['admin']);
  const more = PAGE_ROWS.filter(([, r]) => r.more).map(([, r]) => r);
  assert.equal(cc.foldText(more).text, 'Valet mode, speed limit, low power mode, accessory power, name and car keys');
  assert.equal(cc.foldText(more).on, '');
  assert.equal(cc.foldText(more, { valet_on: { value: true }, low_power: { value: false } }).on, 'On now: Valet mode');
});

test('every button sends what the registry takes', () => {
  const spec = new Map(REGISTRY.filter((x) => x.op === 'verb' && x.out?.args).map((x) => [x.in.verb, x.out.args]));
  assert.ok(spec.size > 40);
  const typed = (f) => f.name === 'pin' ? '1234' : f.options ? f.options[0][0] : 'x';
  const sent = PAGE_ROWS.flatMap(([, r]) => [
    ...(r.actions || []).map((a) => [a.verb, { ...a.args, ...Object.fromEntries((a.fields || []).map((f) => [f.name, typed(f)])) }]),
    ...(r.kind === 'range' ? [[r.verb, cc.argsOf(r, 80)]] : []),
    ...(r.kind === 'choice' ? r.options.map(([v]) => [r.verb, cc.argsOf(r, v)]) : []),
    ...(r.kind === 'seat' ? r.levels.map(([v]) => [r.arg2 ? v : r.verb, cc.argsOf(r, v, r.seats[0][0])]) : []),
  ]);
  for (const [verb, args] of sent) {
    const known = spec.get(verb);
    assert.ok(known, `${verb} is in the registry`);
    for (const a of known) if (a.required && !(verb === 'valet-mode' && a.name === 'pin')) assert.ok(a.name in args, `${verb} needs ${a.name}`);
    for (const k of Object.keys(args)) assert.ok(known.some((a) => a.name === k), `${verb} knows no ${k}`);
  }
});

test('what a command does to a sleeping car is what the registry says', () => {
  const list = REGISTRY.filter((x) => x.op === 'verb' && x.out?.wake);
  assert.ok(list.length > 40);
  for (const { in: { verb }, out: { wake } } of list) {
    if (verb === 'wake' || wake === 'not_applicable') continue;
    const want = /refused/.test(wake) ? 'refused' : /^none/.test(wake) ? 'works' : 'wakes';
    if (cc.rowOf(verb) || PAGE_ROWS.some(([, r]) => r.actions?.some((a) => a.verb === verb))) assert.equal(cc.onSleeping(verb), want, verb);
  }
  const at = (verb) => cc.progress(cc.readCommand({ id: 'a', verb, status: 'accepted' }), T, { asleep: true }).text;
  assert.match(at('climate-on'), /Waking the car first/);
  assert.doesNotMatch(at('lock'), /Waking/);
  const asleep = { asleep: { value: true, source: 'pi', at_ms: T } };
  assert.match(cc.whyOff('volume', asleep, T), /Wake it first/);
  assert.equal(cc.whyOff('volume', asleep, T + 600_000), null, 'that was long ago');
});

test('a slider has the units of the person, and goes there and back', () => {
  const f = cc.rangeOf('temp', { fahrenheit: true }), seen = new Set();
  for (let v = f.min; v <= f.max; v += f.step) { assert.equal(f.from(f.arg(v)), v, `${v} °F`); seen.add(f.show(v)); }
  assert.equal(seen.size, f.max - f.min + 1, 'each step is another number');
  assert.ok(f.arg(f.min) >= 150 && f.arg(f.max) <= 280);
  assert.equal(cc.rangeOf('temp').show(205), '20.5 °C');
  assert.deepEqual([cc.rangeOf('mph', { km: true }).show(85), cc.rangeOf('mph').show(85)], ['137 km/h', '85 mph']);
  assert.equal(cc.commandName('speed-limit-set', { mph: 85 }, { km: true }), 'Set the speed limit to 137 km/h');
  assert.equal(cc.valueText('limit_mph', 85, { km: true }), '137 km/h');
  assert.equal(cc.optionText({ arg: 'level' }, 'low', 'Low', { fahrenheit: true }), 'Low (86 °F)');
});

test('the most the car may charge with: what it says now, else what its logs said', () => {
  const c = (amps) => read({ state: amps == null ? {} : { amps_max: { value: amps, source: 'can', age_ms: 1000 } } });
  assert.deepEqual(cc.ampsMost(c(16), { amps_max: { value: 32 } }), { most: 16, now: true });
  assert.deepEqual(cc.ampsMost(c(null), { amps_max: { value: 32 } }, 16), { most: 32, now: false });
  assert.deepEqual(cc.ampsMost(c(null), {}, 16), { most: 48, now: false });
});

test('the limits: which one holds a button, and until when', () => {
  // an older Sentry USB takes so many a minute
  const c = read({ top: { limits: { car_left: 0, car_next_ms: T + 20_000, steps_locked_until_ms: null } } });
  const of = (verb, tier = 0, args = {}) => cc.limitOf(c, { verb, tier, args }, T)?.kind ?? null;
  assert.deepEqual([of('climate-on'), of('unlock', 2), of('lock'), of('trunk-stop'), of('tonneau', 0, { action: 'stop' })], ['car', 'car', null, null, null], 'a lock and a stop always go');
  assert.equal(cc.limitOf(c, { verb: 'climate-on', tier: 0, args: {} }, T + 20_000), null, 'its time came');
  const locked = read({ top: { limits: { steps_locked_until_ms: T + 5 } } });
  assert.equal(cc.limitOf(locked, { verb: 'unlock', tier: 2, args: {} }, T).kind, 'locked');
  // any other has none, and what an older server said of the openings holds nothing
  for (const limits of [{ car_left: null, car_next_ms: null }, { car_left: 5, car_next_ms: null, opening_left: 0, opening_next_ms: T + 600_000, risky_left: 0, risky_next_ms: null }]) {
    for (const [verb, tier] of [['unlock', 2], ['honk', 1], ['climate-on', 0]]) assert.equal(cc.limitOf(read({ top: { limits } }), { verb, tier, args: {} }, T), null, verb);
  }
  assert.equal(cc.limitOf(read({}), { verb: 'unlock', tier: 2, args: {} }, T), null, 'a server that says no limits');
  assert.match(cc.failText({ status: 'refused', code: 'rate_limited', verb: 'unlock', args: {} }), /in its own settings.*older version/);
});

test('a command that waits its turn, and why one was cancelled', () => {
  const wait = cc.readCommand({ id: 'A', verb: 'climate-on', args: {}, status: 'queued', waiting: true, sent_ms: T, exec_deadline_ms: T + 30_000 });
  assert.equal(cc.progress(wait, T + 9000).state, 'waiting', 'it is not the Sentry USB that is slow');
  const out = cc.readCommand({ id: 'A', status: 'queued', waiting: false, at_ms: T + 9000, exec_deadline_ms: T + 39_000 }, wait);
  assert.equal(cc.progress(out, T + 9500).state, 'queued');
  const end = (o) => cc.progress(cc.readCommand({ id: 'B', verb: 'unlock', ...o }), T);
  assert.match(end({ status: 'failed', code: 'waited_too_long' }).text, /took too long, so this one was not sent/);
  const restarted = 'This server was restarted, so it was not sent. Press again if you still want it.';
  assert.equal(end({ status: 'failed', code: 'server_restarted', msg: 'x' }).text, restarted);
  assert.equal(end({ status: 'failed', code: 'waited_too_long', msg: 'The server was restarted, so this one was not sent. Press again if you still want it.' }).text, restarted);
  assert.equal(end({ status: 'cancelled', cancel_why: 'permission', cancel_told: true }).text, 'Cancelled: the permission for it was taken away.');
  for (const cancel_why of [undefined, 'superseded']) assert.equal(end({ status: 'cancelled', cancel_why, msg: 'It was not sent: a later press took its place.' }).text, 'Not sent: what you pressed after it took its place.');
  const gone = { status: 'cancelled', msg: 'It was not sent: it may not run any more.' };
  assert.equal(end({ ...gone, cancel_why: 'control_off' }).text, 'Not sent: control was turned off.');
  for (const cancel_why of ['permission', 'no_permission']) assert.equal(end({ ...gone, cancel_why }).text, 'Not sent: the permission for it was taken away.');
  assert.equal(cc.resultWords(cc.readCommand({ id: 'B', verb: 'lock', ...gone, cancel_why: 'control_off' }), T).text, 'Not sent');
  assert.deepEqual([end({ status: 'cancelled', cancel_told: false }).tone, end({ status: 'cancelled' }).tone], ['warm', 'quiet']);
});

test('a `now` event brings one door, and the others stay as they were', () => {
  const p = (value, at_ms) => ({ value, at_ms, sources: [{ kind: 'smo' }] });
  const was = { flags: { doors: { fl: p(false, T), fr: p(false, T), rl: p(false, T), rr: p(false, T) }, trunk: p(false, T) } };
  const now = cc.mergeNow(was, { flags: { doors: { rl: p(true, T + 5000) } } });
  assert.deepEqual(Object.keys(now.flags.doors), ['fl', 'fr', 'rl', 'rr']);
  assert.equal(cc.valueText('doors_open', cc.nowValues(now).doors_open.value), 'Open: rear left');
  // an open door is newer than the "all closed" the Sentry USB said before it
  const v = cc.freshest({ doors_open: { value: 0, source: 'pi', at_ms: T + 1000 } }, cc.nowValues(now));
  assert.equal(cc.rowValue({ value: 'locked', also: 'doors_open' }, { ...v, locked: { value: true, source: 'pi', at_ms: T } }, T + 6000).text, 'Locked, rear left open');
});

test('a command from pressed to confirmed, in words', () => {
  const c = cc.readCommand({ id: 'A', verb: 'lock', args: {}, status: 'queued', sent_ms: T, exec_deadline_ms: T + 30_000 });
  const state = (x, t = T + 1000, o) => cc.progress(x, t, o).state;
  assert.equal(state(c), 'queued');
  assert.equal(state(c, T + 3001), 'no_answer');
  assert.equal(state(c, T + 40_001), 'no_answer', 'the server gives it up later than that');
  assert.equal(state(c, T + 30_001 + cc.UNKNOWN_MS), 'unknown');
  const a = cc.readCommand({ id: 'A', status: 'accepted', code: 'ok', at_ms: T + 300, confirm: null }, c);
  assert.equal(a.verb, 'lock');
  assert.equal(cc.progress(a, T + 400).state, 'accepted');
  const d = cc.readCommand({ id: 'A', status: 'done', code: 'ok', at_ms: T + 1000, confirm: null }, a);
  assert.equal(state(d), 'done');
  assert.equal(cc.progress(cc.readCommand({ id: 'A', confirm: { state: 'confirmed', source: 'can' } }, d), T).text, 'Confirmed by the car: locked.');
  assert.equal(state(cc.readCommand({ id: 'A', confirm: { state: 'unconfirmed' } }, d)), 'unconfirmed');
  // an event that comes late never takes a final back
  assert.equal(cc.readCommand({ id: 'A', status: 'accepted' }, d).status, 'done');
  const end = (status, code, msg = '', verb = 'lock', after) => cc.progress(cc.readCommand({ id: 'B', verb, status, code, msg, after }), T);
  assert.match(end('done', 'already').text, /^No change needed: locked already/);
  const done = (confirm, o = {}) => cc.progress(cc.readCommand({ id: 'C', verb: 'unlock', status: 'done', code: 'ok', after: { locked: false }, confirm: confirm && { state: confirm }, ...o }), T).state;
  assert.deepEqual(['reported', 'in_pi_list', 'waiting', null].map((x) => done(x)), ['reported', 'in_pi_list', 'done', 'done'], 'what is still looked for is not said to be there');
  const late = (o) => cc.resultWords(cc.readCommand({ id: 'D', verb: 'lock', status: 'cancelled', code: 'cancelled', ...o }), T).text;
  assert.deepEqual([late({ late: true, late_status: 'done' }), late({ late: true, late_status: 'refused' }), late({ late: false })], ['Ran after it was cancelled', 'Cancelled', 'Cancelled']);
  assert.equal(end('refused', 'car_refused', 'no_key').text, 'The car said: no_key');
  assert.equal(end('failed', 'internal', 'Pi restarted during the command; it may have happened').state, 'may_have_happened');
  assert.equal(end('failed', 'ble_error', 'no answer; it may have happened').tone, 'warm');
  // whatever the status and code: the words at the end say it (the Sentry USB's own wordings)
  for (const [status, code, msg] of [['refused', 'car_refused', 'vehicle is moving; a send got no usable reply; it may have happened'], ['refused', 'not_in_park', 'no usable reply from the car; it may have happened'],
    ['expired', 'expired', 'no usable reply from the car; it may have happened'], ['cancelled', 'cancelled', 'cancelled after a send with no reply; it may have happened'], ['failed', 'ble_down', 'could not restart the link; a send got no usable reply; it may have happened']]) {
    const p = end(status, code, msg);
    assert.deepEqual([p.state, p.tone], ['may_have_happened', 'warm'], `${status} ${code}`);
    assert.match(p.text, /It may have happened\. Look at the car\.$/);
    assert.doesNotMatch(p.text, /restarted/, 'only the Sentry USB\'s own answer after a restart');
    assert.equal(cc.resultWords(cc.readCommand({ id: 'B', verb: 'lock', status, code, msg }), T).text, 'May have happened');
  }
  assert.match(end('failed', 'internal', 'Pi restarted during the command; it may have happened').text, /restarted during/);
  assert.equal(late({ cancel_why: 'control_off', late: true, late_status: 'failed', msg: 'no usable reply from the car; it may have happened' }), 'May have happened');
  assert.equal(end('done', 'ok', 'it may have happened').state, 'done');
  assert.deepEqual([end('failed', 'internal', 'disk full').text, end('failed', 'internal').text], ['The Sentry USB had a problem: disk full.', 'The Sentry USB had a problem.']);
  assert.match(end('refused', 'gear_unknown', 'could not read the car\'s state').text, /could not read the car, so it did nothing\. Try again/);
  const wake = (attempts, verb = 'wake') => cc.progress(cc.readCommand({ id: 'W', verb, status: 'expired', code: 'expired', attempts }), T).text;
  assert.equal(wake(1), 'The car did not wake up in time.');
  assert.match(wake(0), /it was not sent/);
  assert.match(wake(1, 'lock'), /it was not sent/);
  assert.equal(end('cancelled', 'cancelled').state, 'cancelled');
  assert.match(end('refused', 'other', 'something new').text, /something new/);
  assert.match(cc.failText({ code: 'duplicate_of:01J' }, { carCodeSent: true }), /Wait for a new code/);
  assert.doesNotMatch(cc.failText({ code: 'not_in_park' }, { carCodeSent: true }), /new code/);
});

test('what waits while a command is under way: the buttons of its own row alone', () => {
  const sent = { ...cc.readCommand({ id: 'A', verb: 'climate-on', tier: 0, status: 'queued', sent_ms: T, exec_deadline_ms: T + 30_000 }), group: 'comfort' };
  const held = (c, verb, t, heard, args = {}) => !!cc.heldBy([c], { verb, args }, t, heard);
  assert.equal(held(sent, 'climate-off', T), true);
  assert.equal(held(sent, 'defrost-max', T, null, { on: true }), false, 'another row: it waits its turn on the server');
  assert.equal(held({ ...sent, tier: 2, verb: 'unlock' }, 'lock', T), false);
  const go = (verb, args = {}) => ({ ...sent, verb, args });
  assert.deepEqual([held(go('volume', { delta: 1 }), 'volume', T, null, { delta: 1 }), held(go('media-next'), 'media-next', T), held(go('seat-heater', { seat: 'fl', level: 1 }), 'seat-heater', T, null, { seat: 'fl', level: 2 })], [false, false, false], 'pressed in a row');
  assert.equal(held(go('trunk-open'), 'trunk-stop', T), false, 'a stop is never held');
  const late = T + 30_000 + cc.UNKNOWN_MS + 1;
  assert.equal(held(sent, 'climate-off', late), false, 'only the same verb is held once it is unknown');
  assert.equal(held(sent, 'climate-on', late), true);
  assert.equal(held(sent, 'climate-on', late, late), false, 'a fresh status ends it');
  assert.equal(held(sent, 'climate-on', late + 120_000), false);
});

test('the question names the car and what happens', () => {
  const c = read({});
  const q = (verb, args = {}) => cc.confirmText(cc.actionOf([{ verb, tier: 2 }], verb, args), 'Comet', c);
  assert.equal(q('unlock').title, 'Unlock Comet?');
  assert.match(q('unlock').text, /within 45 seconds/);
  assert.equal(q('charge-port-close').title, 'Close the charge port on Comet?');
  assert.equal(q('sentry-off').title, 'Turn Sentry Mode off for Comet?');
  assert.match(q('climate-keeper', { mode: 'dog' }).text, /temperature alerts depend on the car/);
  assert.match(q('frunk-open').text, /can’t be closed from here/);
  // the two ways of one switch are two sentences
  for (const verb of ['valet-mode', 'pin-to-drive', 'low-power-mode', 'keep-accessory', 'guest-mode']) assert.notEqual(q(verb, { on: true }).text, q(verb, { on: false }).text, verb);
  assert.deepEqual([q('sw-update-cancel').no, q('unlock').no], ['Keep the update', 'Cancel']);
  assert.match(q('sw-update-cancel').text, /stays available/);
});

test('what is typed for a command is put right and checked', () => {
  const bad = (a) => Object.keys(cc.checkArgs(a).errors);
  assert.deepEqual([bad({ pin: '0123' }), bad({ pin: '123' }), bad({ pin: '12a4' }), bad({ on: false })], [[], ['pin'], ['pin'], []]);
  assert.deepEqual(cc.checkArgs({ name: '  Cafe\u0301 ' }), { args: { name: 'Café' }, errors: {} });
  assert.deepEqual([bad({ name: ' ' }), bad({ name: 'x'.repeat(21) }), bad({ name: '😀'.repeat(20) }), bad({ name: 'a\u200bb' })], [['name'], ['name'], [], ['name']]);
  const key = `B${'Ab-_'.repeat(21)}xy`;
  assert.equal(cc.checkArgs({ pub: ` ${key.slice(0, 40).replace(/-/g, '+').replace(/_/g, '/')}\n${key.slice(40)}= ` }).args.pub, key);
  assert.deepEqual([bad({ pub: key }), bad({ pub: key.slice(1) }), bad({ pub: `A${key.slice(1)}` })], [[], ['pub'], ['pub']]);
});

test('a value the server does not take is said under its field', () => {
  const e = (detail, fields) => cc.argErrors({ code: 'bad_args', detail, fields });
  assert.deepEqual(e({ field: 'amps', why: 'at most 32 in this car now' }, { amps: 'at most 32 in this car now' }), { amps: 'At most 32 in this car now.' });
  assert.deepEqual(e({ field: 'days', why: 'out_of_range' }), { days: 'This is outside what is allowed.' }, 'the schedules\' route has no `fields`');
  assert.equal(e({}), null);
  for (const why of ['some_new_word', 'unknown_field', null]) assert.deepEqual(e({ field: 'x', why }), { x: 'This value can’t be sent.' });
});

test('refusals and steps in plain words', () => {
  assert.match(cc.refusal({ code: 't2_locked', detail: { until_ms: T + 20 * 60_000 } }, T), /for another 20 min\.$/);
  assert.match(cc.refusal({ code: 't2_locked' }), /for 1 hour\.$/);
  assert.match(cc.refusal({ code: 'busy', detail: { verb: 'lock' } }), /“Lock”/);
  assert.match(cc.refusal({ code: 'not_in_park', detail: { gear: 'R' } }), /in Reverse/);
  assert.match(cc.refusal({ code: 'clock_skew', detail: { skew_ms: -12_000 } }), /off by 12 s/);
  assert.equal(cc.refusal({ code: 'bad_args', detail: { field: 'amps', why: 'at most 32 in this car now' } }), 'At most 32 in this car now. Nothing was sent.');
  assert.match(cc.refusal({ code: 'not_allowed', detail: { reason: 't2_not_granted' } }), /open the car/);
  assert.match(cc.refusal({ code: 'step_failed', detail: { left: 1 } }, T), /One more wrong try/);
  assert.match(cc.refusal({ code: 'step_failed', detail: { left: 0, until_ms: T + 3_600_000 } }, T), /last try.*60 min/);
  assert.match(cc.refusal({ code: 'bad_args', detail: { field: 'fan_only', why: 'missing' } }), /Reload the page/);
  assert.match(cc.refusal({ code: 'rate_limited', detail: { retry_after_s: 120 } }), /in 2 min/);
  assert.match(cc.refusal({ code: 'pi_offline' }), /offline. Nothing was sent/);
  assert.match(cc.stepsText(read({})).line, /confirmation only/);
  const on = cc.stepsText(read({ top: { steps: { password: true, code: false, car_code: true } } }));
  assert.match(on.line, /your password and the car code/);
  assert.equal(on.risks.length, 1);
  const home = cc.stepsText(read({ top: { steps: { password: false, outside_password: true, outside: false } } }));
  assert.match(home.risks[0], /on your home network.*Away from home it is always asked/);
  // nobody opens the car with an account that can't: no risk is told, and nothing to ask more for
  const driver = (tier) => cc.stepsText(read({ top: { role: 'driver', verbs: [{ verb: 'climate-on', tier: 0, group: 'comfort' }, { verb: 'unlock', tier, group: 'access' }] } }));
  assert.deepEqual(driver(1), { line: 'Your account can’t send commands that open the car.', risks: [], none: true });
  assert.deepEqual([driver(2).none, driver(2).risks.length], [false, 3]);
  // (one that the Sentry USB has off now may be on again in a minute)
  assert.equal(cc.stepsText(read({ top: { role: 'driver', pi: { version: '1', allow: ['comfort'] } } })).none, false);
  assert.equal(cc.stepsText(read({ top: { verbs: [] } })).none, false, 'an admin');
  assert.match(cc.KILL_TEXT, /Controls › Locks › Keys/);
});

test('the log of the Sentry USB: every kind, and what cannot be read', () => {
  const r = (e) => cc.piLogText(e);
  assert.deepEqual(r({ kind: 'relock', status: 'failed', dropped: 'restart' }), { what: 'Lock the car again by itself', result: 'Dropped. The car may be unlocked.', tone: 'danger' });
  assert.equal(r({ kind: 'cmd', verb: 'lock', status: 'done' }).what, 'Lock');
  assert.equal(r({ kind: 'cmd', status: 'what' }).result, 'Unreadable entry');
  assert.equal(r({ kind: 'new' }).what, 'Unreadable entry');
  // (the log has no words for it, so a failure that may have done it all the same is not called a failure)
  assert.deepEqual([r({ kind: 'cmd', verb: 'unlock', status: 'failed', code: 'timeout' }).result, r({ kind: 'cmd', verb: 'unlock', status: 'failed', code: 'car_refused' }).result.startsWith('Failed')], ['May have happened', true]);
  const maybe = (status, msg) => r2({ kind: 'cmd', verb: 'unlock', status, code: 'car_refused' }, { id: 'x', verb: 'unlock', status, code: 'car_refused', msg });
  const r2 = (e, k) => cc.piLogText(e, undefined, cc.readCommand(k)).result;
  for (const status of ['refused', 'failed', 'expired', 'cancelled']) assert.equal(maybe(status, 'no usable reply from the car; it may have happened'), 'May have happened', status);
  assert.notEqual(maybe('refused', 'no'), 'May have happened');
  for (const kind of ['dropped', 'kill', 'pair', 'rotate', 'car_code', 'boot', 'sched']) assert.notEqual(r({ kind }).what, 'Unreadable entry', kind);
});

test('every row sends args the registry takes, and a command finds its row again', () => {
  const row = (id) => cc.SECTIONS.flatMap((s) => s.rows).find((r) => r.id === id);
  assert.deepEqual(cc.argsOf(row('temp'), 210), { driver_dc: 210, passenger_dc: 210 });
  assert.deepEqual(['off', 'on', 'fan_only'].map((v) => cc.argsOf(row('cop'), v)), [{ on: false, fan_only: false }, { on: true, fan_only: false }, { on: true, fan_only: true }]);
  assert.deepEqual(cc.argsOf(row('seat-heat'), 2, 'fl'), { seat: 'fl', level: 2 });
  assert.deepEqual(cc.argsOf(row('door'), 'door-open', 'driver_rear'), { door: 'driver_rear' });
  assert.equal(cc.rowOf('steering-heater', { on: true }), 'wheel');
  assert.equal(cc.rowOf('door-close', { door: 'driver_rear' }), 'door');
  assert.equal(cc.rowOf('sunroof', { action: 'vent' }), 'sunroof');
  assert.equal(cc.rowOf('ping'), null);
});

test('values of the Overview are used when they are fresher', () => {
  const p = (value, at_ms, kind) => ({ value, at_ms, sources: [{ kind }] });
  const now = cc.nowValues({ gear: p('D', T, 'smo'), flags: { sentry: p(true, T, 'smo_live') }, charge: { limit_pct: p(79.6, T - 99_000, 'smo') } });
  assert.equal(now.gear, undefined, 'a gear of a log is no gear now');
  const v = cc.freshest({ sentry_on: { value: false, source: 'pi', at_ms: T - 5 }, limit_pct: { value: 80, source: 'pi', at_ms: T - 5 } }, now);
  assert.deepEqual([v.sentry_on.value, cc.sourceText(v.sentry_on.source), v.limit_pct.source], [true, 'Live CAN', 'pi']);
});

test('what the Overview says of each row, in the words of this page', () => {
  const p = (value, kind = 'smo', at_ms = T) => ({ value, at_ms, sources: [{ kind }] }), shut = { fl: p(false), fr: p(false, 'smo', T - 9), rl: p(false), rr: p(false) };
  const of = (o) => Object.fromEntries(Object.entries(cc.nowValues(o)).map(([k, v]) => [k, v.value]));
  assert.deepEqual(['on', 'precondition', 'off', 'new'].map((w) => of({ flags: { climate: p(w, 'tesla_api') } }).hvac_on), [true, true, false, undefined]);
  assert.equal(of({ flags: { climate: p('on') } }).hvac_on, undefined, 'the car\'s own messages say the same of cabin overheat protection');
  assert.deepEqual(['off', 'on', 'dog', 'camp', 'new'].map((w) => of({ flags: { keep_climate: p(w) } }).keeper), ['off', 'keep', 'dog', 'camp', undefined]);
  assert.deepEqual(of({ flags: { accessory_power: p(false), trunk: p(true), frunk: p(false), charge_port_open: p(true), doors: shut }, charge: { limit_pct: p(80.2), status: p('complete') }, setpoint_left_c: p(20.5) }),
    { keep_acc: false, trunk_open: true, frunk_open: false, charge_port_open: true, doors_open: 0, limit_pct: 80, charging: false, set_dc: 205 });
  assert.equal(cc.nowValues({ flags: { doors: shut } }).doors_open.at_ms, T - 9);
  assert.equal(of({ flags: { doors: { ...shut, rl: p(true) } } }).doors_open.join(), 'Rear left');
  const sides = (right, o = { setpoint_left_c: p(20), setpoint_right_c: p(22) }) => cc.nowValues(o, { driverRight: right }).set_dc?.value;
  assert.deepEqual([sides(false), sides(true), sides(null), sides(null, { setpoint_left_c: p(20), setpoint_right_c: p(20) })], [200, 220, undefined, 200], 'the driver\'s side, and no guess which one that is');
  assert.deepEqual(['smo', 'tesla_api'].map((k) => of({ flags: { battery_preconditioning: p(true, k) } }).precond_on), [true, undefined], 'the Tesla API\'s is the cabin\'s');
  const off = (o) => of({ off_can: o });
  assert.deepEqual(off({ locked: p(true, 'tesla_api'), windows_open: p(false, 'tesla_api'), sunroof_pct: p(15, 'teslafi_api'), update_available: null }), { locked: true, windows_open: false, sunroof_pct: 15 });
  const update = (available, installing) => cc.valueText('update_state', off({ update_available: p(available), update_installing: p(installing) }).update_state);
  assert.deepEqual([update(false, false), update(true, false), update(true, true)], ['None waiting', 'One is waiting', 'Installing']);
});

test('the charge port goes with the cable, steadily, as on the Overview', () => {
  const x = (value, ago = 0, source = 'pi') => ({ value, source, at_ms: T - ago }), p = (value, ago = 0) => ({ value, at_ms: T - ago, sources: [{ kind: 'smo' }] });
  const of = (state, charge = {}, at = T) => cc.carValues({ state, live: cc.nowValues({ charge }) }, at);
  // the port's own message says closed all the while a cable is in
  const inside = { charge_port_open: x(false), cable_latched: x(true, 70_000) };
  // (the cable's word comes about once a minute: the buttons stay as they are between two of them)
  for (const ago of [0, 60_000, 80_000, 180_000, 600_000]) {
    const v = of(inside, { plugged: p(true, ago), status: p('complete', ago) });
    assert.equal(cc.valueText('charge_port_open', v.charge_port_open), 'Open', `${ago}`);
    assert.match(cc.whyOff('charge-port-open', v, T), /Use Release below/, `${ago}`);
    assert.match(cc.whyOff('charge-port-close', v, T), /plugged in/, `${ago}`);
    assert.equal(cc.whyOff('charge-cable-unlatch', v, T), null);
  }
  // no cable: the latch may be shut all the same, and holds no button
  const out = of(inside, { plugged: p(false), status: p('disconnected') });
  assert.deepEqual([out.charge_port_open.value, out.cable_latched.value], [false, false]);
  assert.equal(cc.whyOff('charge-port-open', out, T), null);
  assert.match(cc.whyOff('charge-cable-unlatch', out, T), /No cable/);
  // not known, or long ago: what is said is shown, and the Sentry USB decides
  for (const v of [of(inside), of(inside, { plugged: p(true, 16 * 60_000) })]) {
    assert.equal(v.charge_port_open.value, false);
    assert.equal(cc.whyOff('charge-port-open', v, T), null);
  }
});

test('an install nobody spoke of for hours is not one that goes on', () => {
  const H = 3_600_000, u = (value, ago, source = 'pi') => ({ update_state: { value, source, at_ms: T - ago } });
  const said = (state, live = {}) => cc.carValues({ state, live }, T).update_state?.value;
  assert.equal(said(u('installing', 6 * 24 * H)), undefined, 'six days ago');
  assert.equal(said(u('installing', H)), 'installing');
  assert.equal(said(u('downloading', 3 * H)), undefined);
  assert.equal(said(u('available', 6 * 24 * H)), 'available', 'one that waits goes on waiting');
  assert.equal(said(u('installing', 6 * 24 * H), u('none', 7 * 24 * H, 'tesla_api')), 'none', 'what is left is shown');
  const p = (value, stale) => ({ value, stale, at_ms: T, sources: [{ kind: 'tesla_api' }] });
  assert.equal(cc.nowValues({ off_can: { update_available: p(false), update_installing: p(true, true) } }).update_state.value, 'none');
});

test('what the logs said last is shown where nothing newer is, and says nothing of what may be sent', () => {
  const x = (value, ago = 60_000) => ({ value, source: 'smo', at_ms: T - ago });
  const logged = cc.loggedValues({ state: { keeper: x('dog'), gear: x('D', 0), asleep: x(true, 0), amps_max: x(8, 0), valet_on: x(null), p2d_on: { value: true }, limit_mph: x(85) }, fitted: {} });
  assert.deepEqual(Object.keys(logged), ['keeper', 'limit_mph']);
  for (const d of [null, undefined, {}, { state: null }, { state: { a: 1 } }]) assert.deepEqual(cc.loggedValues(d), {});
  const now = cc.nowValues({ gear: { value: 'D', at_ms: T, sources: [{ kind: 'smo' }] } }), c = read({ state: { gear: null } });
  assert.equal(now.gear_seen.value, 'D');
  assert.equal(cc.gearNow(now, T), null);
  assert.deepEqual(cc.banners(c, { ...now, ...logged }, T), [], 'a gear of a log stops no command');
});

test('what a car surely lacks is left out, and nothing that is not sure', () => {
  const lacks = (model, year, seen) => { const e = cc.equipmentOf({ model, year }, seen); return ['door-open', 'auto-secure', 'sunroof', 'tonneau', 'seat-cooler', 'bioweapon-mode', 'homelink'].filter((v) => !e.has(v)); };
  const seats = (model, seen) => cc.SEATS.map(([id]) => id).filter((id) => cc.equipmentOf({ model }, seen).seat(id)).join(' ');
  const always = ['door-open', 'auto-secure', 'sunroof', 'tonneau'];
  assert.deepEqual(lacks('Model 3', 2022), [...always, 'seat-cooler', 'bioweapon-mode']);
  for (const [m, y] of [['Model 3', 2023], ['Model 3', 2024], ['Model 3', null], ['Model Y', 2025], ['Model Y', 2026], ['Model Y', undefined]]) assert.deepEqual(lacks(m, y), always, `${m} ${y}`);
  assert.deepEqual(lacks('Model Y', 2024), [...always, 'seat-cooler']);
  assert.deepEqual([lacks('Model S', 2017), lacks('Model S', 2021), lacks('Model S', null)], [['tonneau'], ['sunroof', 'tonneau'], ['tonneau']]);
  assert.deepEqual([lacks('Model X', 2020), lacks('Cybertruck', 2024)], [['sunroof', 'tonneau'], ['sunroof']]);
  for (const m of [null, '', 'Roadster', 'My car']) assert.deepEqual(lacks(m, 2015), [], String(m));
  assert.deepEqual(cc.equipmentOf(undefined).has('sunroof'), true);
  assert.deepEqual(lacks('Model X', 2020, { homelink: false }), ['sunroof', 'tonneau', 'homelink']);
  assert.deepEqual(lacks('Model X', 2020, { homelink: null, rear_seat_heat: null }), ['sunroof', 'tonneau']);
  assert.deepEqual([seats('Model Y'), seats('Model 3', { rear_seat_heat: false }), seats('Model X')], ['fl fr rl rc rr', 'fl fr', 'fl fr rl rc rr 3l 3r']);
  // the rows of the page: without a car as before
  const all = [...new Map(cc.SECTIONS.flatMap((s) => s.rows).flatMap((r) => [r.verb, ...(r.actions || []).map((a) => a.verb), ...(r.arg2 ? r.levels.map(([v]) => v) : [])]).filter(Boolean).map((v) => [v, { verb: v, tier: 2, group: null }])).values()];
  const ids = (car) => cc.sectionsFor(all, car).flatMap((s) => s.rows.map((r) => r.id));
  const gone = ids(null).filter((x) => !ids(cc.equipmentOf({ model: 'Model Y', year: 2023 })).includes(x));
  assert.deepEqual(gone, ['auto-secure', 'door', 'sunroof', 'tonneau', 'seat-cool']);
  const heat = (car) => cc.sectionsFor(all, car).flatMap((s) => s.rows).find((r) => r.id === 'seat-heat').seats.length;
  assert.deepEqual([heat(null), heat(cc.equipmentOf({ model: 'Model Y' })), cc.SEATS.length], [7, 5, 7]);
});

test('an event says how a command ended that ran after it was cancelled', () => {
  const c = cc.readCommand({ car: 'c1', id: 'a', verb: 'climate-on', status: 'cancelled', code: 'cancelled', msg: '', at_ms: T, confirm: null, late: true, late_status: 'done', conflict: false, sched: null });
  assert.equal(c.late_status, 'done');
  assert.equal(cc.resultWords(c, T).text, 'Ran after it was cancelled');
});

test('a command of the log, whose args are not there, is named for what is known of it', () => {
  for (const verb of ['seat-heater', 'seat-cooler', 'auto-seat-climate', 'climate-keeper', 'cabin-overheat', 'cop-temp']) assert.match(cc.commandName(verb), /^Change /, verb);
  assert.equal(cc.commandName('seat-heater', { seat: 'fl', level: 2 }).startsWith('Change'), false);
});

test('a question asked again starts with what was given', () => {
  const fieldsOf = (verb) => cc.SECTIONS.flatMap((s) => s.rows).flatMap((r) => r.actions || []).find((a) => a.verb === verb).fields;
  const start = (verb, args) => Object.fromEntries(fieldsOf(verb).map((f) => [f.name, cc.fieldStart(f, args)]));
  assert.deepEqual(start('key-add', { pub: 'ab', role: 'vehicle_monitor', form: 'cloud' }), { pub: 'ab', role: 'vehicle_monitor', form: 'cloud' });
  assert.equal(start('sw-update-schedule', { offset_s: 43200 }).offset_s, '43200');
  // (nothing given yet: no time is chosen for the person)
  assert.deepEqual([start('sw-update-schedule', {}).offset_s, start('key-add', undefined).pub], ['', null]);
});

test('a press without an answer goes out again with its key, a new press with a new one', () => {
  let n = 0, t = 0;
  const keys = cc.keyBook(() => `key-${++n}`, { now: () => t });
  const on = { verb: 'honk', args: {} }, temp = (v) => ({ verb: 'climate-set-temp', args: { driver_dc: v } });
  assert.equal(keys.keyFor(on), 'key-1');
  keys.lost(on, 'key-1');
  assert.deepEqual([keys.keyFor({ verb: 'honk', args: {} }), keys.keyFor(temp(200))], ['key-1', 'key-2']);
  keys.lost(temp(200), 'key-2');
  assert.deepEqual([keys.keyFor(temp(210)), keys.keyFor(temp(200))], ['key-3', 'key-2']);
  keys.settled(on);
  assert.equal(keys.keyFor(on), 'key-4', 'answered: the next one is another command');
  // the server has forgotten it: lost twice does not make it last longer
  t = 5 * 60000; keys.lost(temp(200), 'key-2');
  t = 9 * 60000;
  assert.equal(keys.keyFor(temp(200)), 'key-5');
  // what it became, in the history read after it
  const press = { verb: 'valet-mode', args: { on: true, pin: '1234' }, at_ms: 1000 };
  const c = (id, args, sent_ms, verb = 'valet-mode') => ({ id, verb, args, sent_ms });
  const list = [c('a', { on: true, pin: '••••' }, 900000, 'honk'), c('b', { on: false, pin: '••••' }, 1500), c('c', { on: true, pin: '••••' }, 1500), c('old', { on: true, pin: '••••' }, -60000)];
  assert.equal(cc.arrived(press, list, () => false)?.id, 'c');
  assert.equal(cc.arrived(press, list, (id) => id === 'c'), null);
});

/** A server that keeps keys as the real one does. `how`: what becomes of each next POST ('ok' | 'lost' | 'down' | an error). */
function keyServer() {
  const ran = [], known = new Map(), keys = [], clock = { ms: 1000 };
  let n = 0, how = 'ok';
  const none = () => Object.assign(new Error('network'), { status: 0, code: 'network' });
  const post = async (path, body, { headers }) => {
    const key = headers['Idempotency-Key'];
    keys.push([body.verb, key]);
    if (typeof how === 'object') throw Object.assign(new Error('x'), how);
    if (how === 'down') throw none();
    const replayed = known.has(key);
    if (!replayed) { known.set(key, `id-${known.size + 1}`); ran.push(body.verb); }
    if (how === 'lost') throw none();
    return { id: known.get(key), status: 'queued', replayed };
  };
  const sender = cc.commandSender({ post, newKey: () => `key-${++n}`, now: () => clock.ms });
  const press = async (verb, answer = 'ok', about = 'heat', more = {}) => {
    how = answer; clock.ms += 1000;
    return sender.send({ path: 'p', verb, args: {}, about, ...more }).catch((e) => e);
  };
  return { ran, sender, press, clock, keysOf: (verb) => [...new Set(keys.filter(([v]) => v === verb).map(([, k]) => k))] };
}

test('a lost Stop, then Start, then Stop: the second Stop is sent', async () => {
  for (const start of ['ok', 'lost']) {
    const s = keyServer();
    await s.press('stop', 'lost');
    await s.press('start', start);
    const d = await s.press('stop');
    assert.deepEqual([d.replayed, d.earlier_ms], [false, null], start);
    assert.equal(s.keysOf('stop').length, 2);
    assert.deepEqual(s.ran, ['stop', 'start', 'stop']);
  }
  // and the other way round
  const s = keyServer();
  for (const [verb, how] of [['start', 'lost'], ['stop', 'ok'], ['start', 'ok']]) await s.press(verb, how);
  assert.deepEqual(s.ran, ['start', 'stop', 'start']);
});

test('the same press again after a lost answer is not sent twice, and is told as the one before', async () => {
  const s = keyServer();
  const at = s.clock.ms + 1000;
  await s.press('homelink', 'lost', 'homelink');
  // (another thing of the car, and a press that the server refused, leave it the same press)
  await s.press('honk', 'ok', 'alert');
  const again = await s.press('homelink', 'ok', 'homelink');
  assert.deepEqual([again.replayed, again.earlier_ms, s.keysOf('homelink').length], [true, at, 1]);
  assert.deepEqual(s.ran, ['homelink', 'honk']);
  assert.equal((await s.press('homelink', 'ok', 'homelink')).earlier_ms, null, 'answered: the next press is a new one');
  assert.deepEqual(s.ran, ['homelink', 'honk', 'homelink']);
  const t = keyServer();
  await t.press('trunk-open', 'lost', 'trunk');
  await t.press('trunk-close', { status: 409, code: 'busy', sentCode: 'busy' }, 'trunk');
  await t.press('trunk-open', 'ok', 'trunk');
  assert.deepEqual([t.ran, t.keysOf('trunk-open').length], [['trunk-open'], 1]);
});

test('its own second try is the same press, not an earlier one', async () => {
  let n = 0;
  const sender = cc.commandSender({ newKey: () => `key-${++n}`, post: async () => { if (n++ === 1) throw Object.assign(new Error('x'), { status: 0 }); return { id: 'a', replayed: true }; } });
  assert.equal((await sender.send({ path: 'p', verb: 'honk', args: {} })).earlier_ms, null);
});

/** A sender whose POSTs wait: posts[i] = { verb, key, answer(d), lose() }. */
function heldServer(opts = {}) {
  const posts = [];
  let n = 0;
  const post = (path, body, { headers }) => new Promise((answer, reject) => {
    posts.push({ verb: body.verb, key: headers['Idempotency-Key'], answer, refuse: reject, lose: () => reject(Object.assign(new Error('network'), { status: 0, code: 'network' })) });
  });
  const sender = cc.commandSender({ post, newKey: () => `key-${++n}`, now: () => 1000, ...opts });
  return { posts, send: (verb, about) => sender.send({ path: 'p', verb, args: {}, about }).catch((e) => e), turn: () => new Promise((r) => setTimeout(r, 5)) };
}

test('a press still being sent is never sent again once a newer one about the same thing is made', async () => {
  const row = (id) => cc.aboutOf(cc.SECTIONS.flatMap((s) => s.rows).find((r) => r.id === id));
  for (const [older, newer, a, b] of [['warmup-test-start', 'warmup-test-stop', 'heat', 'heat'], ['lock', 'unlock', row('lock'), row('unlock')],
    ['auto-secure', 'unlock', row('auto-secure'), row('unlock')], ['unlock', 'auto-secure', row('unlock'), row('auto-secure')], ['door-open', 'auto-secure', row('door'), row('auto-secure')]]) {
    for (const how of ['answered', 'under way', 'refused', 'between two tries']) {
      const s = heldServer({ tries: 3, waitMs: how === 'between two tries' ? 20 : 0 }), say = `${older}, ${newer} ${how}`;
      const first = s.send(older, a);
      if (how === 'between two tries') { s.posts[0].lose(); await s.turn(); }
      const second = s.send(newer, b);
      if (how === 'answered') { s.posts[1].answer({ id: '2', replayed: false }); await second; }
      if (how === 'refused') { s.posts[1].refuse(Object.assign(new Error('busy'), { status: 409, code: 'busy', sentCode: 'busy' })); await second; }
      s.posts[0].lose();
      const e = await Promise.race([first, new Promise((r) => setTimeout(r, 200, 'sent again'))]);
      assert.deepEqual([e.superseded, s.posts.map((p) => p.verb)], [true, [older, newer]], say);
      assert.match(cc.refusal(e), /may or may not have arrived/);
      // and the same press again is a new command
      s.send(older, a);
      assert.equal(s.posts[2].verb, older, say);
      assert.notEqual(s.posts[2].key, s.posts[0].key, say);
    }
  }
});

test('a press about another thing leaves the retry as it is', async () => {
  const s = heldServer();
  const first = s.send('lock', 'locked');
  s.send('honk', 'alert');
  s.posts[0].lose();
  await s.turn();
  assert.deepEqual([s.posts.map((p) => p.verb), s.posts[2].key], [['lock', 'honk', 'lock'], s.posts[0].key]);
  s.posts[2].answer({ id: '1', replayed: true });
  const d = await first;
  assert.deepEqual([d.earlier_ms, d.either], [null, false]);
});

test('a press whose own first try arrived is not told as an earlier one', async () => {
  const ran = new Set(), hows = ['down', 'down', 'lost', 'ok'];   // (press 1 never arrives; press 2 does, its answer is lost)
  let n = 0;
  const none = () => Object.assign(new Error('network'), { status: 0, code: 'network' });
  const post = async (path, body, { headers }) => {
    const how = hows.shift(), key = headers['Idempotency-Key'], replayed = ran.has(key);
    if (how === 'down') throw none();
    ran.add(key);
    if (how === 'lost') throw none();
    return { id: key, replayed };
  };
  const sender = cc.commandSender({ post, newKey: () => `key-${++n}`, now: () => 1000 });
  const press = () => sender.send({ path: 'p', verb: 'homelink', args: {}, about: 'homelink' });
  await assert.rejects(press());
  const d = await press();
  assert.deepEqual([d.replayed, d.earlier_ms, d.either, ran.size], [true, null, true, 1]);
  assert.doesNotMatch(cc.eitherText('Done.'), /Nothing new|Press again/);
});

test('a press found in the list lets its key go', async () => {
  const s = keyServer(), what = { path: 'p', verb: 'stop', args: {} };
  await s.press('stop', 'lost', 'heat', { before: new Set(['old']) });
  assert.equal(s.sender.arrived(what, { id: 'old', deadline_ms: 9e9 }), false, 'known before it');
  assert.equal(s.sender.arrived(what, { id: 'x', deadline_ms: 5 }), false, 'of long before it');
  assert.equal(s.sender.arrived({ ...what, verb: 'start' }, { id: 'x', deadline_ms: 9e9 }), false);
  assert.equal(s.sender.arrived(what, { id: 'id-1', deadline_ms: 9e9 }), true);
  assert.equal(s.sender.arrived(what, { id: 'id-1', deadline_ms: 9e9 }), false);
  await s.press('stop');
  assert.deepEqual(s.ran, ['stop', 'stop']);
});

test('a 5xx that is not the server\'s own is no answer', async () => {
  const bare = { status: 502, code: 'server_error', sentCode: null }, own = { status: 503, code: 'starting', sentCode: 'starting' };
  assert.deepEqual([bare, own, { status: 0 }, { status: 409, sentCode: null }, { name: 'AbortError' }, null].map(cc.noAnswer), [true, false, true, false, false, false]);
  for (const [e, n] of [[bare, 1], [own, 2]]) {
    const s = keyServer();
    await s.press('honk', e);
    await s.press('honk');
    assert.equal(s.keysOf('honk').length, n, e.code);
  }
  assert.match(cc.refusal(bare), /may have been sent/);
});

test('lock and unlock are about one thing, and the garage door about itself', () => {
  const row = (id) => cc.SECTIONS.flatMap((s) => s.rows).find((r) => r.id === id);
  assert.deepEqual(['lock', 'unlock', 'auto-secure', 'windows', 'homelink'].map((id) => cc.aboutOf(row(id))), ['locked', 'locked', ['locked', 'doors_open'], 'windows_open', 'homelink']);
  assert.equal(cc.earlierText('7:17 AM', 'Done.', true), 'Nothing new was sent: your press of 7:17 AM had arrived. Done. Press again to send a new one.');
});

test('who sent it is not a removed account when it is only not told', () => {
  const who = (actor) => cc.actorText(cc.readCommand({ id: 'a', verb: 'lock', status: 'done', actor }));
  assert.equal(who({ kind: 'account', name: 'driver-a', hidden: false }), 'driver-a');
  assert.equal(who({ kind: 'account', name: null, hidden: true }), 'Another account');
  assert.equal(who({ kind: 'account', name: null, hidden: false }), 'A removed account');
});

test('what a banner says out loud does not count up', () => {
  const c = cc.readControl({ reachability: { control: 'on', online: false, status_age_ms: 120000 } }, T);
  const said = (t) => { const b = cc.banners(c, {}, t).find((x) => x.code === 'pi_offline'); return [`${b.title} ${b.text}`, b.age]; };
  const [a, b] = [said(T), said(T + 60000)];
  assert.equal(a[0], b[0]);
  assert.deepEqual([a[1], b[1]], ['Last heard 2 min ago.', 'Last heard 3 min ago.']);
});

test('a key the server has answered never comes back, whatever is refused around it', async () => {
  for (const order of ['unlock refused first', 'lock answered first']) {
    const s = heldServer({ tries: 1 });
    const lost = s.send('lock', 'locked');
    s.posts[0].lose();
    await lost;
    const again = s.send('lock', 'locked'), other = s.send('unlock', 'locked');
    assert.equal(s.posts[1].key, s.posts[0].key);
    const refuse = async () => { s.posts[2].refuse(Object.assign(new Error('no'), { status: 403, code: 'step_failed', sentCode: 'step_failed' })); await other; };
    const answer = async () => { s.posts[1].answer({ id: '1', replayed: false }); await again; };
    for (const step of order === 'unlock refused first' ? [refuse, answer] : [answer, refuse]) await step();
    s.send('lock', 'locked');
    assert.notEqual(s.posts[3].key, s.posts[0].key, order);
  }
});

test('a press is not sent again by itself long after it was made', async () => {
  const clock = { ms: 1000 }, s = heldServer({ tries: 3, now: () => clock.ms });
  const first = s.send('homelink', 'homelink');
  clock.ms += 60000;   // the browser gave up on it
  s.posts[0].lose();
  assert.equal((await first).status, 0);
  assert.equal(s.posts.length, 1);
  s.send('homelink', 'homelink');   // the person presses again: the same key, so it can't run twice
  assert.equal(s.posts[1].key, s.posts[0].key);
});
