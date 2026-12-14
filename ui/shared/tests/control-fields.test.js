// What the Controls and Schedules pages read of the server's answers is in control-fields.json, and no more: the server's
// own test (crates/web/tests/carlink_e2e.rs) and the dev server's (ui/devserver/tests/test_control_fields.py) check that
// each field there comes. The shared readers run here on an answer that notes what is asked of it; the pages themselves
// are looked through for what they ask of the parts they hold.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import * as cc from '../carcommands.js';
import * as M from '../../packs/instrument/web/pages/schedules-math.js';

const FIELDS = JSON.parse(fs.readFileSync(new URL('./control-fields.json', import.meta.url), 'utf8'));
const page = (f) => fs.readFileSync(new URL(`../../packs/instrument/web/${f}`, import.meta.url), 'utf8').replace(/\r/g, '');
const plain = (p) => p.replace(/\?(?=\.|$)/g, '');
/** The paths of some shapes, with the parts that hold them ('a.b' gives 'a' too). */
function known(...shapes) {
  const out = new Set();
  for (const s of shapes) {
    assert.ok(FIELDS[s], `no shape "${s}"`);
    for (const p of FIELDS[s].map(plain)) {
      const parts = p.split('.');
      parts.forEach((x, i) => { const at = parts.slice(0, i + 1).join('.'); out.add(at); out.add(at.replace(/\[\]$/, '')); });
    }
  }
  return out;
}

/** `v`, noting every field asked of it and of what it holds, as paths of control-fields.json. */
function noting(v, asked, at = '') {
  if (!v || typeof v !== 'object') return v;
  const list = Array.isArray(v);
  return new Proxy(v, {
    get(o, k) {
      const x = o[k];
      if (typeof k === 'symbol') return x;
      if (list) return /^\d+$/.test(k) ? noting(x, asked, `${at}[]`) : x;
      if (k === 'toJSON' || k in Object.prototype) return x;
      // (of `*` any key may be asked)
      const path = at === 'car_state' && !known('control').has(`car_state.${k}`) ? 'car_state.*' : at ? `${at}.${k}` : k;
      asked.add(path);
      return noting(x, asked, path.startsWith('car_state.') ? 'car_state.*' : path);
    },
    has(o, k) { if (typeof k === 'string' && !list) asked.add(at ? `${at}.${k}` : k); return k in o; },
  });
}
/** Runs `read` on each answer; what it asked that is not in `shapes`. */
function strange(shapes, answers, read) {
  const asked = new Set(), ok = known(...shapes);
  for (const a of answers) read(noting(a, asked));
  assert.ok(asked.size, 'nothing was read');
  return [...asked].filter((p) => !ok.has(p) && !ok.has(`${p}[]`)).sort();
}

const T = 1_790_000_000_000;
const value = (v) => ({ value: v, source: 'pi', age_ms: 1000 });
const control = {
  role: 'admin', verbs: [{ verb: 'lock', tier: 0, group: 'security' }], steps: { password: true, code: false, car_code: false, car_code_slot: true, set_by_admin: [] },
  limits: { car_left: 3, car_next_ms: null, risky_left: 0, risky_next_ms: T, opening_left: null, opening_next_ms: null, alert_left: 3, alert_next_ms: null, steps_locked_until_ms: null }, driver_right: false,
  reachability: { control: 'on', online: true, status_age_ms: 1000, ble: 'connected', rssi: -50, session: {}, clock_synced: true, clock_skew_ms: 0, server_clock_ok: true, control_on: true, takeover_ms: T },
  car_state: { gear: value('D'), asleep: value(false), amps_max: value(32), locked: value(true) },
  pi: { version: '1', allow: ['security'], clock_synced: true, car_code_required: false, relock_s: 60, verbs: ['lock'] },
  pending: ['a'], banners: [{ code: 'takeover', at_ms: T, address: '192.0.2.1' }, { code: 'bad_signature', at_ms: T }, { code: 'not_in_history', at_ms: T, ids: ['a'] }],
};
const none = { ...control, reachability: { control: null, online: false, status_age_ms: null, control_on: null, clock_synced: null }, pi: { verbs: [], allow: [] }, car_state: {} };

test('GET control: both readers', () => {
  assert.deepEqual(strange(['control'], [control, none], (d) => { const c = cc.readControl(d, T); cc.banners(c, c.state, T, { admin: true }); cc.chips(c, c.state, T); cc.stepsText(c); }), []);
  assert.deepEqual(strange(['control'], [control, none], (d) => M.readControl(d)), []);
});

test('a command: its row, its event and the answer to the one that sent it', () => {
  const row = { id: 'a', verb: 'lock', args: {}, tier: 0, group: 'security', status: 'done', code: 'ok', msg: '', sent_ms: T, accepted_ms: T, final_ms: T, exec_deadline_ms: T, took_ms: 9, before: { locked: false }, after: { locked: true },
    confirm: { state: 'reported', source: 'pi', at_ms: T }, late: true, late_status: 'done', conflict: false, sched: null, in_pi_log: true, waiting: false, cancel_why: 'permission', cancel_told: false, actor: { kind: 'account', name: 'x' } };
  // one reader for the three: each may lack what only another has
  const all = ['command', 'event command', 'sent'];
  const rows = ['queued', 'accepted', 'done', 'refused', 'failed', 'expired', 'cancelled', 'unknown'].map((status) => ({ ...row, status, verb: status === 'expired' ? 'wake' : 'lock' }));
  assert.deepEqual(strange(all, [...rows, {}], (d) => { const c = cc.readCommand(d); cc.progress(c, T); cc.resultWords(c, T); cc.actorText(c); }), []);
});

test('the events of the link', () => {
  const ev = { car: 'c1', online: true, ble: 'connected', session: null, clock_synced: true, control_on: true, car_code_required: false, status_age_ms: 0, takeover_ms: T };
  assert.deepEqual(strange(['event carlink'], [ev, {}], (d) => cc.withLink(cc.readControl(control, T), d, T)), []);
});

test('the Sentry USB\'s log', () => {
  const kinds = ['cmd', 'relock', 'dropped', 'kill', 'pair', 'rotate', 'car_code', 'boot', 'sched', 'x'];
  const lines = kinds.flatMap((kind) => [{ kind, ids: ['a'], status: 'done' }, { kind, status: 'failed', dropped: 'restart' }]);
  // (the page adds the args: the log has none)
  assert.deepEqual(strange(['pi_log'], [{ items: lines }], (d) => { for (const e of d.items) cc.piLogText(e); }), ['items[].args']);
  assert.match(page('pages/controls.js'), /piLogText\(\{ \.\.\.e, args: cmds\.get\(e\.id\)\?\.args \}/);
});

test('refusals', () => {
  const codes = Object.keys(FIELDS).filter((k) => k.startsWith('error ')).map((k) => k.slice(6));
  for (const code of codes) {
    const bodies = [{ code, message: 'x' }, { code, message: 'x', field: 'pct', why: 'out_of_range', gear: 'D', verb: 'lock', skew_ms: 1, until_ms: T, retry_after_s: 1 }];
    assert.deepEqual(strange([`error ${code}`], bodies, (e) => { const err = { code, message: e.message, detail: e, fields: null }; cc.refusal(err, T); cc.argErrors(err); }).filter((k) => !['field', 'why'].includes(k)), [], code);
  }
});

const list = {
  level: 'edit', shared: true, ver: 3, tz: 'UTC', recv_ms: T, car_read: { state: 'ok', ok_ms: T, as_of_ms: T }, updating: false,
  items: [{ id: 'ch-1', type: 'charge', ver: 3, origin: 'pi', at_ms: T, name: 'Home', days: 127, start: 1, end: 2, one_time: false, enabled: true, lat: 1, lon: 1 }],
  warmup: { settings: { on: true }, status: {}, status_age_ms: 1 }, pending: [], verbs: [{ verb: 'sched-edit' }], recent: [{ ver: 3, origin: 'sm', at_ms: T, first: false, added: ['ch-1'], changed: [], removed: [], names: {}, you: true }],
  pi: { online: true, ble: 'connected', control_on: true },
};
test('the schedules: the rules', () => {
  const ITEM = new Set(['name', 'days', 'start', 'end', 'one_time', 'enabled', 'lat', 'lon'].map((k) => `items[].${k}`));   // (an item is the Pi's own, whole: docs/car-control.md, S.1)
  const off = (o) => ({ ...list, pi: { ...list.pi, ...o } });
  const got = strange(['schedules'], [list, off({ online: false }), off({ control_on: false }), off({ ble: 'error' }), { ...list, verbs: [] }], (d) => {
    M.blocks(d, M.readControl(control)); M.blocks(d, {});
    d.recent.forEach((r) => M.changeLines(r));
    for (const verb of ['sched-add', 'sched-edit', 'sched-delete']) for (const status of ['done', 'unknown']) for (const read_back of [true, false]) M.outcome({ verb, item: 'ch-1', status, read_back, ver: 3, at_ms: T - 1, sent_ms: T, deadline_ms: T - 1, args: { name: 'Home' } }, d, T);
  });
  assert.deepEqual(got.filter((p) => !ITEM.has(p)), []);
  const states = ['off', 'not_configured', 'no_data', 'unplugged', 'heating', 'error', 'done'];
  assert.deepEqual(strange(['schedules'], states.map((state) => ({ warmup: { status: { state, how: 'manual', test: true, msg: 'x' } } })), (d) => M.heatState(d.warmup.status)), []);
});

/* ------------------------------------------------------------------ the pages' own text */

/** The part of a source from one text to another (both must be there once). */
function part(src, from, to) {
  const a = src.indexOf(from);
  assert.ok(a >= 0 && src.indexOf(from, a + 1) < 0, `"${from}" is not in the page once`);
  const z = src.indexOf(to, a + from.length);
  assert.ok(z > a, `"${to}" does not follow "${from}"`);
  return src.slice(a, z);
}
/** The fields asked of the variable `name` (a pattern) in a piece of source, each under `at`. */
const askedOf = (src, name, at = '') => [...new Set([...src.matchAll(new RegExp(`(?<![\\w.$])${name}(?:\\?)?\\.([a-z_]\\w*)`, 'g'))].map((m) => `${at}${m[1]}`))];
function inList(shape, got, also = []) {
  const ok = known(shape);
  assert.ok(got.length, `${shape}: nothing is read`);
  assert.deepEqual(got.filter((p) => !ok.has(p) && !ok.has(`${p}[]`) && !also.includes(p)), [], shape);
}

test('the Schedules page', () => {
  const s = page('pages/schedules.js');
  inList('schedules', askedOf(s, 'd'));
  for (const k of ['pi', 'warmup', 'car_read']) inList('schedules', askedOf(s, `d\\.${k}`, `${k}.`));
  inList('schedules', askedOf(s, 'cr', 'car_read.'));
  const recent = part(s, 'function recentPanel()', '\n  }\n');
  inList('schedules', [...askedOf(recent, 'r', 'recent[].'), ...askedOf(recent, 'r\\.by', 'recent[].by.')]);
  const heat = part(s, 'const s = d.warmup?.status', 'heatJob.map');
  const facts = askedOf(heat, 's', 'warmup.status.');
  assert.ok(facts.includes('warmup.status.plugged_in') && facts.includes('warmup.status.pack_min_dc'), String(facts));
  inList('schedules', facts);
  const take = part(s, 'function takePending()', '\n  }\n');
  const keys = /for \(const k of (\[[^\]]+\])\) if \(p\[k\]/.exec(take);
  inList('schedules', [...askedOf(take, 'p', 'pending[].'), ...JSON.parse(keys[1].replace(/'/g, '"')).map((k) => `pending[].${k}`)]);
  // the events and the row of a command
  const took = part(s, 'function take(ev)', '\n  }\n');
  for (const shape of ['event command', 'command']) inList(shape, [...askedOf(took, 'ev'), ...askedOf(took, 's', 'sched.')]);
  const events = part(s, 'ctx.api.events((ev) => {', '}, { types:');
  inList('event sched', askedOf(part(events, "ev.type === 'sched'", 'else if'), 'x'));
  inList('event command', askedOf(part(events, "ev.type === 'command'", 'else if'), 'x'));
  const link = events.slice(events.indexOf("ev.type === 'carlink'"));
  inList('event carlink', [...askedOf(link, 'x'), 'online', 'ble', 'control_on']);
  // (earlier_ms and either are not the server's: shared/carcommands.js commandSender() adds them)
  inList('sent', askedOf(part(s, 'r = await commands.send', 'jobs.set(r.id, j)'), 'r').filter((k) => !['earlier_ms', 'either'].includes(k)));
});

test('the Controls page, the menu and the notices', () => {
  const s = page('pages/controls.js');
  inList('control', askedOf(s, 'raw'));
  const log = part(s, 'function paintLog()', 'logMore.hidden = ');
  inList('pi_log', [...askedOf(log, 'e', 'items[].'), ...askedOf(log, 'g', 'gaps[].')]);
  inList('pi_log', [...askedOf(s, 'log'), ...askedOf(part(s, 'const logMore', 'async function more'), 'd')]);
  inList('commands', [...askedOf(s, 'history'), ...askedOf(part(s, 'const histMore', 'const logBox'), 'd')]);
  inList('error step_needed', askedOf(part(s, "if (e.code === 'step_needed')", 'else if'), 'e\\.detail'));
  inList('own', ['cars', ...askedOf(part(page('core/control-access.js'), '(d?.cars || [])', '\n'), 'c', 'cars[].')]);
  inList('notices', askedOf(part(page('core/notices.js'), 'function render()', 'repairCars(n)'), 'n', 'items[].'));
});
