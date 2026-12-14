// The Schedules page's rules and words (ui/packs/instrument/web/pages/schedules-math.js), without a browser: the
// temperatures against the contract's own vectors (crates/carlink/vectors/sched.json), the arguments a form gives
// against the vectors of the commands (registry.json: what they accept comes back unchanged, what they refuse is never
// made), day times in their one form, what can be changed in each state, and what became of a command.
//   node --test ui/tools/schedules_math.test.js
'use strict';

const { test, before } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const REPO = path.join(__dirname, '..', '..');
const vectors = (f) => JSON.parse(fs.readFileSync(path.join(REPO, 'crates', 'carlink', 'vectors', f), 'utf8')).cases;
let m;
before(async () => { m = await import(path.join(REPO, 'ui', 'packs', 'instrument', 'web', 'pages', 'schedules-math.js')); });
const clock = (min) => `${String(Math.floor(min / 60)).padStart(2, '0')}:${String(min % 60).padStart(2, '0')}`;

test('temperatures convert as the contract says', () => {
  assert.deepEqual([m.fFromDc(-225), m.dcFromF(-9)], [-9, -228]);
  assert.deepEqual([44, 211, 156, 0, 378, -289, 267].map(m.fFromDc), [40, 70, 60, 32, 100, -20, 80]);
  assert.deepEqual([40, 70, 60, 32, 100, -20, 80].map(m.dcFromF), [44, 211, 156, 0, 378, -289, 267]);
  for (let f = -20; f <= 100; f++) assert.equal(m.fFromDc(m.dcFromF(f)), f, `${f} °F`);
  for (let dc = -289; dc <= 378; dc++) assert.equal(m.fieldToDc(m.dcToField(dc, 'c'), 'c'), dc, `${dc} dc`);
  assert.deepEqual([m.dcToField(44, 'f'), m.dcToField(44, 'c'), m.tempText(156, 'f')], ['40', '4.4', '60 °F']);
  assert.deepEqual([m.fieldToDc('4,4', 'c'), m.fieldToDc('-2.25', 'c'), m.fieldToDc('', 'c')], [44, -23, null]);
  assert.ok(Number.isNaN(m.fieldToDc('warm', 'f')));
});

test('what a form gives is what the commands accept', () => {
  let good = 0, bad = 0;
  for (const c of vectors('registry.json')) {
    const verb = c.in?.verb, a = c.in?.args;
    if (!/^(sched-add|sched-edit|warmup-set)$/.test(verb || '') || !a || typeof a !== 'object') continue;
    const type = verb === 'warmup-set' ? 'warmup' : a.type;
    if (!m.KINDS[type] || (verb !== 'warmup-set' && type === 'warmup')) continue;
    if (c.out.result !== 'ok') { bad++; continue; }
    const { args, errors } = m.argsOf(type, m.draftOf(type, a));
    assert.deepEqual(errors, {}, JSON.stringify(c.in));
    assert.ok(m.sameFields(type, a, args), JSON.stringify(c.in));
    good++;
  }
  assert.ok(good > 5 && bad > 5, `${good} accepted and ${bad} refused cases`);
});

test('mistakes in a form are said in words', () => {
  const errs = (type, over, unit) => m.argsOf(type, { ...m.freshDraft(type, { lat: 1, lon: 2 }), ...over }, unit).errors;
  assert.deepEqual(errs('charge', {}), {});
  assert.deepEqual(Object.keys(errs('charge', { start: null, end: null })), ['start']);
  assert.deepEqual(Object.keys(errs('charge', { start: 60, end: 60 })), ['end']);
  assert.deepEqual(Object.keys(errs('charge', { days: 0 })), ['days']);
  assert.deepEqual(errs('charge', { days: 0, one_time: true }), {});
  assert.deepEqual(Object.keys(errs('precond', { lat: null, precondition_time: null })).sort(), ['lat', 'precondition_time']);
  assert.ok(errs('precond', { name: 'a‮b' }).name);
  assert.ok(errs('precond', { name: 'x'.repeat(41) }).name);
  assert.deepEqual(errs('precond', { name: '\u{1F697}'.repeat(40) }), {});
  assert.ok(errs('battery_heat', { max_minutes: 4 }).max_minutes);
  assert.match(errs('battery_heat', { target_dc: 44, start_below_dc: 100 }, 'f').target_dc, /50 °F/);
  const wu = { on: true, mode: 'range', low_dc: 44, high_dc: 211, target_dc: 156, how: 'manual', start: 300, end: 480, days: 127 };
  assert.deepEqual(m.argsOf('warmup', wu), { args: wu, errors: {} });
  // 5 °F apart is always enough, however the two round
  for (let f = -20; f <= 80; f++) assert.deepEqual(m.argsOf('warmup', { ...wu, low_dc: m.dcFromF(f), high_dc: m.dcFromF(f + 5) }).errors, {}, `${f} °F`);
  assert.match(m.argsOf('warmup', { ...wu, high_dc: m.dcFromF(44) }, 'f').errors.high_dc, /5 °F/);
  assert.ok(m.argsOf('warmup', { ...wu, target_dc: NaN }).errors.target_dc);
});

test('names and day times are sent in their one form', () => {
  const args = (over) => m.argsOf('battery_heat', { ...m.freshDraft('battery_heat'), ...over }).args;
  assert.equal('name' in args({ name: '   ' }), false);
  assert.equal(args({ name: '  Café ' }).name, 'Café');
  // only the days that are on, and only a time that differs
  assert.deepEqual(args({ days: 62, times: { sat: 420, mon: 300, tue: 360, wed: null } }).times, { tue: 360 });
  assert.equal('times' in args({ times: { mon: 300 } }), false);
  assert.equal('max_minutes' in args({ max_minutes: null }), false);
});

test('a schedule in words', () => {
  assert.deepEqual([127, 62, 65, 2, 34].map(m.daysText), ['Every day', 'Weekdays (Mon to Fri)', 'Weekends (Sat, Sun)', 'Every Monday', 'Mon, Fri']);
  const heat = { type: 'battery_heat', days: 127, start: 300, max_minutes: 30, one_time: false, times: { sun: 480, sat: 420 }, target_dc: 100, start_below_dc: 0 };
  assert.equal(m.whenText(heat, clock), 'Starts 05:00 · heats up to 30 min');
  assert.equal(m.whenText({ ...heat, max_minutes: undefined }, clock), 'Starts 05:00 · until the car finishes (at most 2 h)');
  assert.deepEqual(m.factsOf(heat, clock, 'f'), ['Every day', 'Saturday at 07:00', 'Sunday at 08:00', 'Only below 32 °F', 'Heats to 50 °F']);
  assert.equal(m.whenText({ type: 'charge', end: 360 }, clock), 'Charging ends at 06:00');
  assert.deepEqual([m.shiftMin(60, -120), m.shiftMin(1400, 60)], [{ min: 1380, day: -1 }, { min: 20, day: 1 }]);
  assert.deepEqual(m.changeLines({ added: ['ch-5'], removed: ['bh-2'], changed: ['wu'] }, new Map([['ch-5', 'Home']])),
    ['Added "Home" (charge schedule)', 'Changed the battery warm-up', 'Deleted a battery heat schedule']);
  assert.equal(m.placeAt([{ name: 'Home', lat: 1, lon: 2, radius_m: 60 }], 1000100, 2000000)?.name, 'Home');
  assert.equal(m.placeAt([{ name: 'Home', lat: 1, lon: 2, radius_m: 60 }], 1100000, 2000000), null);
});

test('what can be changed in each state', () => {
  const verbs = ['sched-add', 'sched-edit', 'sched-delete', 'warmup-set'].map((verb) => ({ verb }));
  const d = { level: 'edit', verbs, pi: { online: true, ble: 'connected', control_on: true } };
  const codes = (over = {}, c = {}) => { const b = m.blocks({ ...d, ...over }, m.readControl(c)); return ['charge', 'battery_heat', 'heat'].map((t) => m.blockOf(b, t)?.code ?? null); };
  assert.deepEqual(codes(), [null, null, null]);
  assert.deepEqual(codes({ pi: { ...d.pi, online: false } }), ['offline', 'offline', 'offline']);
  assert.deepEqual(codes({ pi: { ...d.pi, ble: 'error' } }), ['ble', null, 'ble']);
  assert.deepEqual(codes({ pi: { ...d.pi, ble: false } }), ['ble', null, 'ble']);
  assert.deepEqual(codes({}, { banners: [{ code: 'not_in_park', at_ms: 5 }] }), ['gear', null, 'gear']);
  assert.deepEqual(codes({}, { car_state: { gear: { value: 'D', source: 'pi', age_ms: 9e8 } } }), [null, null, null], 'a gear of days ago stops nothing');
  assert.deepEqual(codes({}, { banners: [{ code: 'clock' }], reachability: { clock_synced: true, clock_skew_ms: 12_000 } }), ['clock', 'clock', 'clock']);
  assert.deepEqual(codes({}, { banners: [{ code: 'server_clock' }] }), ['server_clock', 'server_clock', 'server_clock']);
  assert.deepEqual(codes({}, { reachability: { clock_synced: false } }), ['clock', 'clock', 'clock']);
  assert.deepEqual(codes({ pi: { ...d.pi, control_on: false } }), ['pi_off', 'pi_off', 'pi_off']);
  assert.deepEqual(codes({ verbs: [] }), ['off', 'off', 'off']);
  assert.deepEqual(codes({ verbs: [], level: 'view' }), [null, null, null]);
  for (const control of ['needs_repair', 'unpaired', 'off', 'car_off', 'takeover']) assert.equal(codes({ verbs: [] }, { reachability: { control } })[0], control);
  assert.deepEqual(codes({}, { reachability: { control: 'on' }, banners: [{ code: 'takeover', at_ms: 5 }] }), [null, null, null], 'a link that was replaced is a warning');
  assert.equal(codes({}, { reachability: { control: 'on' }, banners: [{ code: 'bad_signature' }] })[1], 'bad_signature');
  const asleep = (age_ms) => m.readControl({ car_state: { asleep: { value: true, source: 'pi', age_ms } } }).asleep;
  assert.deepEqual([asleep(9000), asleep(9e6)], [true, null]);
});

test('a command ends when the list shows it, or says that it does not', () => {
  const item = { id: 'ch-5', type: 'charge', name: 'Home', days: 127, start: 0, one_time: false, enabled: true, lat: 5, lon: 6 };
  const args = { name: 'Home', days: 127, start: 0, one_time: false, enabled: true, lat: 15, lon: 6 };
  const job = { verb: 'sched-edit', item: 'ch-5', args, status: 'done', code: 'ok', ver: 7, at_ms: 100, sent_ms: 50, deadline_ms: 80 };
  const list = (ver, items = [item], ok_ms = 0) => ({ ver, items, recv_ms: 90, car_read: { ok_ms } });
  assert.equal(m.outcome(job, list(6), 100), null);
  assert.equal(m.outcome(job, list(7), 100), 'saved');
  assert.equal(m.outcome(job, list(8, [{ ...item, start: 60 }]), 100), 'changed_again');
  assert.equal(m.outcome({ ...job, verb: 'sched-delete', args: null }, list(7, []), 100), 'saved');
  // sent but not read back: only a newer read of the car tells
  const open = { ...job, read_back: false };
  assert.equal(m.outcome(open, list(9, [item], 99), 100), null);
  assert.equal(m.outcome(open, list(9, [item], 101), 100), 'saved');
  assert.equal(m.outcome(open, list(9, [item], 99), 50 + 31 * 60_000), 'not_seen');
  assert.equal(m.outcome({ ...job, status: 'unknown' }, list(1), 100), 'cleared');
  assert.equal(m.outcome({ ...job, status: 'refused' }, list(9), 100), null);
  assert.equal(m.jobText({ ...job, status: 'refused', code: 'not_in_park' }).text, 'Not saved. The car is not in Park.');
  assert.match(m.jobText({ ...job, status: 'refused', code: 'precondition', msg: 'Set up the Sentry Mate connection on the Pi first' }).text, /Set up the Sentry Mate connection on the Pi first\.$/);
  assert.equal(m.jobText({ ...job, outcome: 'saved', seen: 7 }).text, 'Saved. It is in the car.');
  // an answer nobody planned for still makes a sentence
  assert.ok(m.reasonText('some_new_code').length > 10);
});

test('what differs between a change and the schedule as it is now', () => {
  const now = { name: 'Home', days: 127, start: 60, one_time: false, enabled: true, lat: 5, lon: 6 };
  const mine = { ...now, start: 0, lat: 900, name: undefined };
  const rows = m.differences('charge', now, mine, { clock, unit: 'c', place: (a) => `at ${a}` });
  assert.deepEqual(rows, [['Name', 'Home', 'Unnamed'], ['Start', '01:00', '00:00'], ['Where', 'at 5', 'at 900']]);
  assert.deepEqual(m.differences('charge', now, { ...now, lon: 20 }, { clock, unit: 'c', place: String }), []);
});

test('the warm-up\'s state in words', () => {
  const g = (s) => { const x = m.heatState(s); return [x.group, x.title]; };
  assert.deepEqual(g({ state: 'heating', test: true, how: 'manual' }), ['heating', 'Heating']);
  assert.match(m.heatState({ state: 'heating', test: true, how: 'manual' }).text, /by hand/);
  assert.deepEqual(g({ state: 'unplugged' }), ['waiting', 'Waiting']);
  assert.deepEqual(g({ state: 'not_configured' }), ['off', 'Not set up']);
  assert.deepEqual([m.heatState({ state: 'error', msg: 'The car said no' }).text, g(null)[1]], ['The car said no', 'No live status']);
});

test('an answer that never came is not called a failure', () => {
  const t = m.jobText({ verb: 'sched-add', type: 'charge', status: 'refused', code: 'network', msg: '' });
  assert.deepEqual([t.tone, t.text], ['warn', 'No answer from the server. It may have been saved: look at the list.']);
  assert.match(m.jobText({ verb: 'warmup-test-start', status: 'refused', code: 'network' }).text, /may have happened/);
  assert.match(m.jobText({ verb: 'sched-add', type: 'charge', status: 'refused', code: 'busy' }).text, /^Not saved/);
});

test('a press that was not sent is not told as carried out now', () => {
  const t = (verb, more) => { const x = m.jobText({ verb, status: 'done', code: 'ok', ...more }); return [x.tone, x.text]; };
  assert.deepEqual(t('warmup-test-stop', { earlier_ms: 5 }), ['warn', 'The car accepted the stop then.']);
  assert.deepEqual(t('warmup-test-start', { earlier_ms: 5 }), ['warn', 'The car accepted it then.']);
  assert.deepEqual(t('warmup-test-stop', { earlier_ms: null }), ['ok', 'The car accepted the stop.']);
  assert.deepEqual(t('warmup-test-start', { either: true }), ['warn', 'The car accepted it then.']);
  assert.match(t('warmup-test-start', { status: 'refused', code: 'network', superseded: true })[1], /not sent again .* may or may not have arrived/);
});

test('where the car is says how old that is', () => {
  assert.equal(m.hereText({ name: 'Home', age_ms: 60_000 }), 'Where the car is now (Home)');
  assert.equal(m.hereText({ name: null, age_ms: 3 * 3_600_000 }), 'Where the car was 3 h ago');
});

test('the same code is said the same on both pages', async () => {
  const cc = await import(path.join(REPO, 'ui', 'shared', 'carcommands.js'));
  assert.equal(m.reasonText('no_session'), cc.failText({ code: 'no_session' }));
});

test('the menu lists control for the cars that were set up for it', async () => {
  const cars = { c1: { sched: 'edit', paired: true }, c2: { sched: 'none', paired: false }, c3: { sched: 'view', paired: false },
    c4: { role: 'admin', sched: 'none', paired: true }, c5: { role: 'driver', sched: 'none', paired: true }, c6: { role: 'admin', sched: 'none', paired: false } };
  const kept = { getItem: () => JSON.stringify(cars), setItem() {}, removeItem() {} }, before = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { value: kept, configurable: true, writable: true });
  try {
    const { inMenu } = await import(path.join(REPO, 'ui', 'packs', 'instrument', 'web', 'core', 'control-access.js'));
    const sees = (needs) => Object.keys(cars).filter((c) => inMenu({ needs }, c));
    // (an admin finds the schedules of a paired car while their group is off too)
    assert.deepEqual([sees('control'), sees('schedules')], [['c1', 'c4', 'c5'], ['c1', 'c4']]);
  } finally { if (before) Object.defineProperty(globalThis, 'localStorage', before); else delete globalThis.localStorage; }
});
