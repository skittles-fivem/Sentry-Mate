// Settings: Integrations, one connection opened from the Overview (?conn=<id>): its status, then what came in on
// it, live. A CAN Bridge (smo:<car>) shows the car's received logs: the totals, filters by key, check result and
// text, the newest 2,000 with older ones a window at a time, each log's downloads, and the "Download a window" tool
// (raw frames with every CAN id, or decoded signals). Every other connection that keeps one shows its ring of what
// came in (TeslaFi polls, Tesla API requests, local TeslaMate MQTT messages, messages published to the broker, map
// tiles, address lookups): the newest 2,000 items, filtered and searched, with counts and the last minute's pace.
//
// Live: the ring follows `feed` events (each connection's newest seq; a page asks `since` its newest), the logs
// follow the `connections` row of the car (a new log arrived) and `health`; nothing polls while the stream is open.
// New items go on top at once while the list is at its top; scrolled down (or paused), a button says how many came
// and puts them in. Times are this computer's, with the zone named. Admins only, like the Overview.
//
// API: GET integrations/overview (the status), integrations/connections/{id}/feed, cars/{car}/logs,
// cars/{car}/logs/totals, cars/{car}/logs/files/{name}, cars/{car}/logs/window.

import { h, replace } from '../shared/dom.js';
import { formatNumber } from '../shared/i18n.js';
import { format } from '../shared/units.js';
import { zonedToMs, zonedParts } from '../shared/time.js';
import { downloadCsv, csvFilename } from '../shared/csv.js';
import { follow } from '../shared/live.js';
import { icon } from '../core/icons.js';
import { panel, note, tag, csvButton } from '../core/page.js';
import { windowTable } from '../core/table.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { confirmDialog } from '../core/dialog.js';
import { once } from '../core/form.js';
import { dateTime, tzName, DASH } from '../core/fmt.js';
import { STATUS, rel, reasonText } from './conn-overview.js';

// a connection belongs to no car: its times are on this computer's clock, with the zone named
const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
/** Rows a list holds at once: the newest 2,000 (older ones a window at a time). */
export const WINDOW = 2000;
const PAGE = 500;
const WINDOW_MAX_MS = 6 * 3_600_000;
const enc = encodeURIComponent;
const n0 = (v) => (v == null ? DASH : formatNumber(Math.round(v)));
const at = (ms) => (ms == null ? DASH : dateTime(ms, LOCAL, { seconds: true }));
// in a table: without the weekday, so the columns stay narrow
const atShort = (ms) => (ms == null ? DASH : dateTime(ms, LOCAL, { seconds: true, weekday: false }));
const cap = (s) => (s ? s[0].toUpperCase() + s.slice(1) : s);
const words = (s) => cap(String(s || '').replace(/_/g, ' '));
const cell = (main, sub = null, cls = null) => h('span', { class: ['cell-text', cls] }, h('span', { class: 'main' }, main ?? DASH), sub != null ? h('span', { class: 'sub' }, sub) : null);

/** What a connection id is: { kind, car } (`smo:c1` is the CAN Bridge of c1). */
export function connKind(id) {
  const s = String(id || '');
  if (s.startsWith('smo:')) return { kind: 'smo', car: s.slice(4) };
  if (s.startsWith('tesla:')) return { kind: 'tesla', car: null };
  if (s.startsWith('teslafi:')) return { kind: 'teslafi', car: null };
  if (s.startsWith('wall_connector:')) return { kind: 'wall_connector', car: null };
  return { kind: s, car: null };
}
// Connections without a ring of what came in (the server answers 404 no_feed for them); any other kind has one, and
// its columns are COLUMNS[kind] (COLUMNS.other when it has none of its own): a new input only adds its columns there
const NO_FEED = new Set(['teslamate_db', 'release_check']);

// The settings of a connection are read again this often while its page is on screen, and at most this often when the
// connection's state changes
const SETTINGS_MS = 10_000;
const SETTINGS_SOON_MS = 5_000;

/* ---------------------------------------------------------------------- a list held in the page */

// The newest WINDOW rows the filters keep, read from the API PAGE at a time as the table reaches them, for
// windowTable's load(): { items, offset, total } from what is held. `fetch(cursor, params)` -> { items, next }.
function held({ fetch, keyOf }) {
  let rows = [], next, done = false, filters = null, mark = null, reading = null, gen = 0;
  // where the rows start, and whether rows past WINDOW were let go (`next` is then past them, not after the last row)
  let from, cut = false;
  const trim = () => { if (rows.length > WINDOW) { rows.length = WINDOW; cut = true; } };
  // `mark`: what the rows are of (the filters, and for the logs the window too)
  const same = (m) => JSON.stringify(m) === JSON.stringify(mark);
  return {
    reset(params, start = undefined, m = params) { gen++; rows = []; next = from = start; done = cut = false; filters = params; mark = m; reading = null; },
    same,
    async ensure(n) {
      const g = gen;
      while (rows.length < Math.min(n, WINDOW) && !done) {
        reading ||= fetch(next, filters).then((pg) => {
          if (g !== gen) return;
          const seen = new Set(rows.map(keyOf));
          rows.push(...pg.items.filter((r) => !seen.has(keyOf(r))));
          next = pg.next;
          done = !pg.next;
          trim();
        }).finally(() => { reading = null; });
        await reading;
        if (g !== gen) return;
      }
    },
    rows: () => rows,
    done: () => done,
    // the rows held are all there will be (what is older cannot be read any more)
    stop() { gen++; done = true; reading = null; },
    // where the rows after the WINDOWth start, null when there are none: walked again from the window's start when rows
    // were let go, so none is skipped
    async end() {
      await this.ensure(WINDOW);
      if (!cut) return next || null;
      let at = from, n = 0;
      do {
        const pg = await fetch(at, filters);
        n += pg.items.length;
        at = pg.next;
      } while (at && n < WINDOW);
      return at || null;
    },
    // newer rows on top (those already held are not repeated); the oldest past WINDOW go
    prepend(items) {
      const seen = new Set(rows.map(keyOf));
      const add = items.filter((r) => !seen.has(keyOf(r)));
      rows.unshift(...add);
      trim();
      return add.length;
    },
  };
}

/* ---------------------------------------------------------------------- the head */

function head(ctx, id, onBack, { ownSettings = false } = {}) {
  const lt = h('span', { class: 'co-light', 'aria-hidden': 'true', dataset: { status: 'off' } });
  const word = h('span', { class: 'cd-word' });
  const reason = h('span', { class: 'cd-reason' });
  const title = h('h2', { class: 'cd-title' }, id);
  const contact = h('span', { class: 'cd-contact' });
  const settings = h('a', { class: 'btn btn--sm cd-settings', href: '#', hidden: true }, icon('settings', 'ico--sm'), 'Its settings');
  // Clear counters: this connection's tries, errors and hourly counts start again from now (an admin who sees every car:
  // any connection; an admin of some cars: their CAN Bridges, the only ones they can open). Logs and problems stay.
  const clear = h('button', { class: 'btn btn--sm cd-clear', type: 'button', id: 'cd-clear', hidden: true, onclick: once(clearCounters) },
    icon('reset', 'ico--sm'), 'Clear counters');
  const back = h('a', { class: 'back cd-back', href: '#', onclick: (e) => { e.preventDefault(); onBack(); } }, icon('chev-l', 'ico--sm'), 'All connections');
  // a connection whose settings are on this page says its state once, in its Status card, and Clear counters goes with
  // the counts it clears, in Activity (connectionView places it there)
  const el = h('div', { class: 'cd-head' }, back,
    h('div', { class: 'cd-headrow' }, h('div', { class: 'cd-name' }, title, ownSettings ? null : h('span', { class: 'cd-st' }, lt, word, reason), contact),
      ownSettings ? null : h('div', { class: 'cd-acts' }, clear, settings)));
  let c = null;
  async function clearCounters() {
    const name = c?.label || id;
    const sure = await confirmDialog(`Clear the counters of ${name}? Its tries, errors and hourly counts (today, the last 24 hours, the last 7 days) and the kinds of its errors start again from now. Logs, the logs left out and the problems listed stay as they are. The clearing is written to the audit log.`,
      { title: 'Clear the counters?', ok: 'Clear counters', danger: true });
    if (!sure) return;
    try {
      const got = await ctx.api.post(`integrations/overview/${enc(id)}/clear`);
      if (!ctx.alive()) return;
      paint((got?.connections || []).find((x) => x.id === id) || c);
      flash(`The counters of ${name} start again from now.`);
    } catch (e) {
      if (e?.name === 'AbortError') return;
      flash(errorWords(e).text, { kind: 'error' });
    }
  }
  function paint(conn) {
    c = conn;
    clear.hidden = !c;
    if (!c) return;
    title.textContent = titleOf(c.label || id);
    lt.dataset.status = c.status;
    word.textContent = STATUS[c.status]?.[0] || cap(c.status);
    // (in the words of its row in the Overview)
    reason.textContent = c.status_reason ? ` · ${reasonText(c)}` : '';
    // "Its settings" only where they are elsewhere (a CAN Bridge's in Settings: Cars, the release check's); a connection
    // whose settings are on this page has none
    if (c.link && !ownSettings) { settings.hidden = false; settings.href = c.link; }
    tick();
  }
  function tick() {
    if (!c) return;
    const t = ctx.api.now();
    contact.textContent = c.last_ok_ms == null ? 'No good contact kept' : `Last contact ${rel(c.last_ok_ms, t)}`;
    contact.title = c.last_ok_ms == null ? '' : `${at(c.last_ok_ms)} ${tzName(LOCAL)}`;
  }
  return { el, paint, tick, conn: () => c, clear };
}
// a label that names its kind twice ("TeslaFi: TeslaFi", an account named after its kind) is said once
const titleOf = (label) => { const m = /^(.+?): (.+)$/.exec(label); return m && m[1].trim() === m[2].trim() ? m[1] : label; };

/* ---------------------------------------------------------------------- the ring of a connection */

const KIND_WORDS = {
  poll: 'Poll', last_good: 'Last poll awake', vehicle_list: 'Vehicle list', vehicle_data: 'Vehicle data',
  token_refresh: 'Token refresh', message: 'Message', connect: 'Connection', publish: 'Publish', tile: 'Tile',
  lookup: 'Address lookup',
};
const kindWord = (k) => KIND_WORDS[k] || words(k);

function result(i) {
  const st = i.status != null ? `HTTP ${i.status}` : null;
  if (!i.ok) return h('span', { class: 'cell-text' }, h('span', { class: 'main' }, tag(i.code === 'rate_limited' ? 'Asked to slow down' : words(i.code || 'error'), i.code === 'rate_limited' ? 'warm' : 'danger')), h('span', { class: 'sub', title: i.message || '' }, [st, i.message].filter(Boolean).join(' · ') || DASH));
  const sub = [st, i.code === 'same' ? 'nothing new' : i.code === 'unavailable' ? 'asleep or offline' : null].filter(Boolean).join(' · ');
  return cell(tag('OK', 'live'), sub || null);
}
const timeCol = { key: 'at', label: 'Received', render: (i) => cell(atShort(i.at_ms), `#${n0(i.seq)}`), csv: (i) => i.at_ms };
const resultCol = { key: 'result', label: 'Result', render: result, csv: (i) => (i.ok ? 'ok' : i.code || 'error') };
const where = (i) => (i.location_hidden ? 'Position hidden' : i.fields.lat != null ? `${i.fields.lat.toFixed(4)}, ${i.fields.lon.toFixed(4)}` : null);

const COLUMNS = {
  teslafi: [
    timeCol,
    { key: 'date', label: 'TeslaFi’s time', render: (i) => cell(i.fields.date || DASH, i.fields.data_id != null ? `data_id ${i.fields.data_id}` : null), csv: (i) => i.fields.date },
    { key: 'state', label: 'State', render: (i) => cell(i.fields.state || kindWord(i.kind), i.fields.new === false ? 'Seen before' : i.fields.new ? 'New poll' : null), csv: (i) => i.fields.state },
    { key: 'values', label: 'Values', render: (i) => cell(i.fields.soc != null ? format(i.fields.soc, 'percent') : DASH, [i.fields.charging_state, i.fields.odometer_km != null ? format(i.fields.odometer_km, 'odometer') : null].filter(Boolean).join(' · ') || null), csv: (i) => i.fields.soc },
    { key: 'where', label: 'Position', render: (i) => cell(where(i) || DASH), csv: false },
    resultCol,
  ],
  tesla: [
    timeCol,
    { key: 'kind', label: 'Request', render: (i) => cell(kindWord(i.kind), i.car ? `Car ${i.car}` : null), csv: (i) => i.kind },
    { key: 'state', label: 'Car state', render: (i) => cell(words(i.fields.state || (i.fields.states || []).join(', ') || DASH), i.fields.vehicles != null ? `${n0(i.fields.vehicles)} vehicles` : null), csv: (i) => i.fields.state },
    { key: 'values', label: 'Values', render: (i) => cell(i.fields.soc != null ? format(i.fields.soc, 'percent') : DASH, [i.fields.speed_kmh != null ? format(i.fields.speed_kmh, 'speed') : null, i.fields.odometer_km != null ? format(i.fields.odometer_km, 'odometer') : null, where(i)].filter(Boolean).join(' · ') || null), csv: (i) => i.fields.soc },
    resultCol,
  ],
  teslamate_mqtt: [
    timeCol,
    { key: 'topic', label: 'Topic', cls: 'cd-wide', render: (i) => cell(i.fields.topic || kindWord(i.kind), i.kind === 'connect' ? i.message : null), csv: (i) => i.fields.topic },
    { key: 'value', label: 'Value', cls: 'cd-wide', render: (i) => cell(i.location_hidden ? 'Hidden: where the car is' : i.fields.value ?? DASH), csv: (i) => (i.location_hidden ? '' : i.fields.value) },
    resultCol,
  ],
  mqtt: [
    timeCol,
    { key: 'kind', label: 'What', render: (i) => cell(kindWord(i.kind), i.fields.retained ? 'Retained' : null), csv: (i) => i.kind },
    { key: 'topic', label: 'Topic', cls: 'cd-wide', render: (i) => cell(i.fields.topic || DASH, i.fields.bytes != null ? format(i.fields.bytes, 'bytes') : null), csv: (i) => i.fields.topic },
    resultCol,
  ],
  tiles: [
    timeCol,
    { key: 'z', label: 'Zoom', num: true, render: (i) => cell(i.fields.z != null ? String(i.fields.z) : DASH), csv: (i) => i.fields.z },
    resultCol,
  ],
  // a Wall Connector's reads of its own local API: vitals, lifetime, version, Wi-Fi status
  wall_connector: [
    timeCol,
    { key: 'kind', label: 'Read', render: (i) => cell(kindWord(i.kind), i.fields.took_ms != null ? `${n0(i.fields.took_ms)} ms` : null), csv: (i) => i.kind },
    { key: 'fields', label: 'Values', cls: 'cd-wide', render: (i) => cell(Object.entries(i.fields || {}).filter(([k]) => k !== 'took_ms').map(([k, v]) => `${words(k)}: ${v}`).join(' · ') || DASH), csv: (i) => JSON.stringify(i.fields || {}) },
    resultCol,
  ],
  // the built-in MQTT broker: sign-ins, refusals and disconnects (never a password or a payload)
  mqtt_broker: [
    timeCol,
    { key: 'kind', label: 'What', render: (i) => cell(kindWord(i.kind), i.fields.login ? `Login ${i.fields.login}` : null), csv: (i) => i.kind },
    { key: 'client', label: 'Client', cls: 'cd-wide', render: (i) => cell(i.fields.client_id || DASH, [i.fields.ip, i.fields.topic].filter(Boolean).join(' · ') || null), csv: (i) => i.fields.client_id },
    resultCol,
  ],
  // any other connection with a ring (a new input): its kind and its values in one line
  other: [
    timeCol,
    { key: 'kind', label: 'What', render: (i) => cell(kindWord(i.kind), i.car ? `Car ${i.car}` : null), csv: (i) => i.kind },
    { key: 'fields', label: 'Values', cls: 'cd-wide', render: (i) => cell(Object.entries(i.fields || {}).map(([k, v]) => `${words(k)}: ${Array.isArray(v) ? v.join(', ') : v}`).join(' · ') || DASH, i.location_hidden ? 'Position hidden' : null), csv: (i) => JSON.stringify(i.fields || {}) },
    resultCol,
  ],
  geocoding: [
    timeCol,
    { key: 'kind', label: 'What', render: (i) => cell(kindWord(i.kind), i.fields.retry_s != null ? `Next try in ${n0(i.fields.retry_s)} s` : null), csv: (i) => i.kind },
    resultCol,
  ],
};
const UNIT = { teslafi: ['poll', 'polls'], tesla: ['request', 'requests'], teslamate_mqtt: ['message', 'messages'], mqtt: ['message', 'messages'], tiles: ['tile', 'tiles'], geocoding: ['lookup', 'lookups'], wall_connector: ['read', 'reads'], mqtt_broker: ['event', 'events'] };
const unitOf = (kind, n) => (UNIT[kind] || ['item', 'items'])[n === 1 ? 0 : 1];
const SEARCH = {
  teslafi: 'State, data_id, code', tesla: 'Request, state, code', teslamate_mqtt: 'Topic or value', mqtt: 'Topic', tiles: 'Status or zoom', geocoding: 'Status or code', wall_connector: 'Read, value or code', mqtt_broker: 'Client, login or topic',
};

function feedView(ctx, id, kind, signal) {
  const path = `integrations/connections/${enc(id)}/feed`;
  // `waiting`: newer items held back (paused, or the list scrolled down), shown by "N new · show" or going on
  // `gap`: what is new does not join the rows held (more came than one read gives: `more`, or the server started again
  // and counts from 1), so showing it reads the list again from the top; until then the rows on screen stay
  let last = null, newest = 0, paused = false, pending = 0, loaded = false, waiting = [], gap = false, more = false;
  const nothingNew = () => { waiting = []; pending = 0; gap = more = false; paintNew(); };
  const buf = held({
    keyOf: (i) => i.seq,
    fetch: (before, params) => ctx.api.get(path, { ...params, limit: PAGE, ...(before ? { before } : {}) }, { signal }).then((pg) => { last = pg; paintFigures(); return { items: pg.items, next: pg.next }; }),
  });
  const figs = h('div', { class: 'cd-figs', role: 'list' });
  const fig = (label, cls) => { const v = h('span', { class: 'cd-fig-v' }); const s = h('span', { class: 'cd-fig-s' }); figs.append(h('div', { class: ['cd-fig', cls], role: 'listitem' }, h('span', { class: 'cd-fig-k' }, label), v, s)); return { v, s }; };
  const fKept = fig('Kept'), fMin = fig('Last minute'), fErr = fig('Errors since start'), fRate = fig('Asked to slow down');
  function paintFigures() {
    if (!last) return;
    const t = last.totals || {};
    fKept.v.textContent = `${n0(last.kept)} of ${n0(last.capacity)}`;
    fKept.s.textContent = last.kept ? `${unitOf(kind, 2)} kept here, newest first` : `no ${unitOf(kind, 2)} since the server started`;
    fMin.v.textContent = `${n0(t.last_minute)} ${unitOf(kind, t.last_minute)}`;
    fMin.s.textContent = t.last_minute_errors ? `${n0(t.last_minute_errors)} failed` : 'per minute, none failed';
    fErr.v.textContent = n0(t.errors);
    fErr.s.textContent = `of ${n0(t.count)} since ${t.since_ms ? at(t.since_ms) : 'the start'}`;
    fRate.v.textContent = n0(t.rate_limited);
    fRate.s.textContent = 'answers 429 (wait as asked)';
    paintKinds(t.kinds || []);
  }
  // the kinds kept, as a filter
  const kindSel = h('select', { class: 'select cd-sel cd-kind', 'aria-label': 'Kind', onchange: () => apply() });
  let kindsKey = '';
  function paintKinds(kinds) {
    const key = kinds.map((k) => k.kind).join('|');
    if (key === kindsKey) return;
    kindsKey = key;
    const v = kindSel.value;
    replace(kindSel, h('option', { value: '' }, 'Every kind'), kinds.map((k) => h('option', { value: k.kind }, kindWord(k.kind))));
    kindSel.value = kinds.some((k) => k.kind === v) ? v : '';
    kindSel.hidden = kinds.length < 2;
  }
  const errBtn = h('button', { class: 'seg-btn', type: 'button', 'aria-pressed': 'false', onclick: () => { errBtn.setAttribute('aria-pressed', String(errBtn.getAttribute('aria-pressed') !== 'true')); apply(); } }, 'Errors only');
  const pauseBtn = h('button', { class: 'seg-btn', type: 'button', 'aria-pressed': 'false', title: 'Hold the list still; new items wait until you go on', onclick: () => { paused = !paused; pauseBtn.setAttribute('aria-pressed', String(paused)); paintNew(); if (!paused && (!gap || atTop())) flush().then(() => catchUp()); } }, 'Pause');
  const newBtn = h('button', { class: 'btn btn--sm btn--primary cd-new', type: 'button', hidden: true, onclick: () => putIn() });
  const liveDot = h('span', { class: 'cd-live', title: '' }, h('span', { class: 'dot', 'aria-hidden': 'true' }), h('span', { class: 'cd-live-w' }, 'Live'));
  const side = h('span', { class: 'cd-side' }, kindSel, h('span', { class: 'seg' }, errBtn, pauseBtn), newBtn, liveDot);
  const csv = csvButton({ label: 'Download CSV', onClick: () => downloadCsv(csvFilename('sentry-mate', id, 'feed'), buf.rows(), (COLUMNS[kind] || COLUMNS.other).filter((c) => c.csv !== false).map((c) => ({ label: c.label, value: c.csv || ((r) => r[c.key]) }))) });
  side.append(csv);
  const filters = () => ({ ...(kindSel.value ? { kind: kindSel.value } : {}), ...(errBtn.getAttribute('aria-pressed') === 'true' ? { errors: 'true' } : {}) });
  const table = windowTable(ctx, {
    title: `What came in`, icon: 'pulse', cls: 'cd-table', columns: COLUMNS[kind] || COLUMNS.other, limit: 100, side,
    search: { label: `Search the ${unitOf(kind, 2)}`, placeholder: SEARCH[kind] || 'Search' },
    boxLabel: `The newest ${unitOf(kind, 2)}`,
    load: async (p) => {
      const params = { ...filters(), ...(p.q ? { q: p.q } : {}) };
      if (!buf.same(params)) { buf.reset(params); nothingNew(); }
      await buf.ensure(p.offset + p.limit);
      const rows = buf.rows();
      if (rows[0]) newest = Math.max(newest, rows[0].seq);
      loaded = true;
      goOn();
      // (all read, or no older row can be read: what is held is all of it, whatever came since)
      const total = buf.done() ? rows.length : Math.min(WINDOW, last?.matching ?? rows.length);
      return { items: rows.slice(p.offset, p.offset + p.limit), next: null, offset: p.offset, total: Math.max(total, rows.length) };
    },
    empty: () => emptyState({ title: `No ${unitOf(kind, 2)} kept`, text: last?.kept ? 'None of the kept items match the search or filters: clear them to see every item.' : 'Nothing came in on this connection since the server started (the list is kept in memory, the newest 2,000), or it is off.' }),
    onError: (e) => fail(e),
    note: `The newest 2,000 ${unitOf(kind, 2)} this connection had since the server started, newest first, kept in memory only. Nothing secret is kept; a car’s position only for whoever may see the car. Times on this computer’s clock (${tzName(LOCAL)}).`,
  });
  const errLine = h('p', { class: 'note warn cd-err', hidden: true });
  function fail(e) { errLine.hidden = false; errLine.textContent = errorWords(e).text; }
  const apply = () => { buf.reset(null); nothingNew(); table.setParams({ _f: JSON.stringify(filters()) }).catch(fail); };
  const box = () => table.el.querySelector('.vl-box');
  const atTop = () => (box()?.scrollTop || 0) < 4;
  function paintNew() {
    newBtn.hidden = !pending && !gap;
    newBtn.textContent = pending ? `${n0(pending)}${more ? '+' : ''} new · show` : gap ? 'Started again · show' : '';
  }
  // the items held back go on top, and the list is read again from what it holds (its rows' places move)
  async function flush() {
    const items = waiting, again = gap;
    nothingNew();
    if (again) await fromTop();
    else if (items.length) { buf.prepend(items); await table.refresh(); }
  }
  // the list read again, the newest first
  async function fromTop() {
    buf.reset(null); nothingNew(); newest = 0;
    await table.refresh();
  }
  async function putIn() {
    // (from the top on: what comes while it is read goes on top too)
    if (gap) box()?.scrollTo?.({ top: 0 });
    await flush();
    await catchUp(true);
    box()?.scrollTo?.({ top: 0 });
  }
  let catching = null, told = null; // `told`: the seq the stream gave last, until a read follows it
  // (one told while a read is under way, or while the list loads, may be newer than that answer: read once more then)
  function goOn() {
    if (!loaded || catching || told == null) return;
    const seq = told;
    told = null;
    if (seq !== newest) catchUp();
  }
  async function catchUp(force = false) {
    // (once the first read is done, even of an empty list, or a filter that keeps nothing: since its newest, 0 for none)
    if (catching || !loaded) return catching;
    catching = (async () => {
      try {
        const params = { ...filters(), ...(table.params().q ? { q: table.params().q } : {}) };
        const since = newest;
        const pg = await ctx.api.get(path, { ...params, since, limit: PAGE }, { signal });
        last = pg; paintFigures();
        const hold = !force && (paused || !atTop());
        if (pg.seq != null && pg.seq < since) {
          // the server started again: its list is a new one, counted from 1
          if (!hold) { await fromTop(); errLine.hidden = true; return; }
          buf.stop();
          nothingNew();
          gap = true; pending = Math.min(WINDOW, pg.matching ?? pg.kept ?? 0); newest = pg.seq;
          paintNew();
          return;
        }
        if (!pg.items.length) return;
        if (pg.next && !hold) { await fromTop(); errLine.hidden = true; return; }
        if (hold && (pg.next || gap)) {
          if (pg.next) more = true;
          gap = true; waiting = []; pending += pg.items.length;
          newest = Math.max(newest, pg.items[0].seq);
          paintNew();
          return;
        }
        if (hold) {
          // held back, not in the list yet: the rows on screen stay where they are
          waiting = [...pg.items, ...waiting].slice(0, WINDOW);
          pending = waiting.length; paintNew();
          newest = Math.max(newest, pg.items[0].seq);
          return;
        }
        buf.prepend(pg.items);
        newest = Math.max(newest, pg.items[0].seq);
        await table.refresh();
        errLine.hidden = true;
      } catch (e) { if (e?.name !== 'AbortError') fail(e); } finally { catching = null; goOn(); }
    })();
    return catching;
  }
  // a held update (scrolled down) goes in when the list is back at its top
  box()?.addEventListener('scroll', () => { if ((pending || gap) && !paused && atTop()) putIn(); }, { passive: true, signal });
  follow(ctx.api, {
    type: 'feed', signal, pollMs: 5000,
    pick: (d) => d?.seqs?.[id] ?? null,
    load: () => ctx.api.get(path, { limit: 1 }, { signal }).then((pg) => pg.seq),
    // (a lower one: the server may have started again, the read tells)
    onValue: (seq) => { if (seq != null) { told = seq; goOn(); } },
    onLive: (up) => { liveDot.classList.toggle('is-down', !up); liveDot.title = up ? 'New items come in as they arrive.' : 'The live stream is down: read every few seconds meanwhile.'; },
  });
  const el = h('div', { class: 'cd-body' },
    panel({ title: 'Counts', icon: 'stats', cls: 'cd-counts' }, figs),
    errLine, table.el);
  return { el, ready: table.ready };
}

/* ---------------------------------------------------------------------- a CAN Bridge: the car's logs */

const RESULT_WORDS = { verified: ['Verified', 'live'], failed: ['Failed', 'danger'], unsigned: ['Unsigned', 'warm'], could_not_sign: ['Could not sign', 'warm'], waiting: ['Waiting', 'plain'] };
// an old log cut down to the messages Sentry Mate can identify: its check and its size are the original's
const trimmedTag = (r) => {
  const t = tag('Trimmed', 'plain');
  t.title = `Trimmed ${dateTime(r.trimmed.ms, LOCAL)}: ${n0(r.trimmed.frames_after)} of ${n0(r.trimmed.frames_before)} frames kept, the messages Sentry Mate can identify. The check is of the original; what is left is not the signed original.`;
  return t;
};
const seqOf = (name) => { const m = /_(\d+)\.log\.xz$/.exec(name || ''); return m ? m[1] : null; };

function dlLinks(ctx, car, r) {
  const base = `cars/${enc(car)}/logs/files/${enc(r.name)}`;
  const a = (as, text, title) => h('a', { class: 'cd-dl', href: ctx.api.url(base, as === 'log' ? {} : { as }), download: '', rel: 'nofollow', title }, text);
  // (a trimmed log is never offered as the original)
  const cut = r.trimmed ? 'Trimmed: not the signed original' : null;
  return h('span', { class: 'cd-dls' }, a('log', '.log.xz', cut || 'The log exactly as uploaded'), a('candump', 'candump', cut ? `${cut}. What is left of its frames as candump text` : 'Its frames as candump text'), a('sidecar', '.json', cut ? 'The sidecar of the original' : 'Its sidecar'));
}

function logsView(ctx, car, { key: wantKey = null } = {}, signal) {
  const path = `cars/${enc(car)}/logs`;
  let totals = null, windowAt = 0, cursors = [undefined], keys = [], carName = car;
  const named = ctx.api.get(`cars/${enc(car)}`, null, { signal }).then((c) => { carName = c?.name || car; }).catch(() => {});
  const buf = held({ keyOf: (r) => r.name, fetch: (after, params) => ctx.api.get(path, { ...params, limit: PAGE, ...(after ? { after } : {}) }, { signal }) });

  // the line over everything: how many, how big, kept as recorded
  // the sentence is there from the start, the count joins it when read: the panel keeps its height as it loads
  const headCount = h('span', { class: 'cd-lede-n' }, '\u00a0');
  const headLine = h('p', { class: 'cd-lede' }, headCount, 'Kept exactly as recorded: a log is checked (its signature, hash and chain) and never changed, unless old logs are trimmed (Settings: Server and access, Storage); a download is the file as the CAN Bridge sent it, or named trimmed. There is no Pull now here: the CAN Bridge sends its stream live, so the car\'s Now page is already as fresh as it gets.');
  const figs = h('div', { class: 'cd-figs', role: 'list' });
  const fig = (label, tone) => { const v = h('span', { class: 'cd-fig-v' }); const s = h('span', { class: 'cd-fig-s' }); figs.append(h('div', { class: ['cd-fig', tone && `cd-fig--${tone}`], role: 'listitem' }, h('span', { class: 'cd-fig-k' }, label), v, s)); return { v, s }; };
  const fV = fig('Verified', 'live'), fF = fig('Failed', 'danger'), fU = fig('Unsigned', 'warm'), fW = fig('Waiting');
  const keySel = h('select', { class: 'select cd-sel cd-key', 'aria-label': 'Car key', onchange: () => apply() }, h('option', { value: '' }, 'Every key'));
  // a link to one key's logs (Data health) reads that key's from the first read on
  if (wantKey) { keySel.append(h('option', { value: wantKey }, wantKey)); keySel.value = wantKey; }
  const resSel = h('select', { class: 'select cd-sel cd-result', 'aria-label': 'Check result', onchange: () => apply() },
    h('option', { value: '' }, 'Every result'), Object.entries(RESULT_WORDS).map(([v, [w]]) => h('option', { value: v }, w)));
  const filters = () => ({ ...(keySel.value ? { key: keySel.value } : {}), ...(resSel.value ? { result: resSel.value } : {}) });
  const shown = h('span', { class: 'cd-shown' });
  const older = h('button', { class: 'btn btn--sm', type: 'button', onclick: () => move(1) }, 'Older 2,000', icon('chev-r', 'ico--sm'));
  const newer = h('button', { class: 'btn btn--sm', type: 'button', onclick: () => move(-1) }, icon('chev-l', 'ico--sm'), 'Newer');
  const liveDot = h('span', { class: 'cd-live' }, h('span', { class: 'dot', 'aria-hidden': 'true' }), h('span', { class: 'cd-live-w' }, 'Live'));

  let table = null;
  // the totals of the filters as they are (`_for` says which); true when the wanted key is not one of the car's: it
  // is let go (every key), and the caller reads again
  async function readTotals(q = table?.params().q) {
    const params = { ...filters(), ...(q ? { q } : {}) };
    const t = await ctx.api.get(`${path}/totals`, params, { signal });
    t._for = JSON.stringify(params);
    totals = t;
    let again = false;
    if (!keys.length && totals.keys?.length) {
      keys = totals.keys;
      const v = keySel.value;
      replace(keySel, h('option', { value: '' }, 'Every key'), keys.map((k) => h('option', { value: k }, k)));
      keySel.hidden = keys.length < 2 && !wantKey;
      // the wanted key kept (it is the filter the rows were read with); one the car does not have reads as every key
      if (v && keys.includes(v)) keySel.value = v;
      else if (v) { keySel.value = ''; again = true; }
    }
    paintTotals();
    return again;
  }
  function paintTotals() {
    if (!totals) return;
    const t = totals;
    headCount.textContent = `${n0(t.count)} ${t.count === 1 ? 'log' : 'logs'}, ${format(t.bytes, 'bytes')} in all. `;
    fV.v.textContent = n0(t.verified); fV.s.textContent = `${n0(t.used)} used in the history`;
    fF.v.textContent = n0(t.failed + (t.could_not_sign || 0)); fF.s.textContent = t.could_not_sign ? `${n0(t.could_not_sign)} could not be signed` : 'their data is not used';
    fU.v.textContent = n0(t.unsigned); fU.s.textContent = 'without a signature';
    fW.v.textContent = n0(t.waiting); fW.s.textContent = 'for their sidecar';
    paintShown();
  }
  function paintShown() {
    const n = totals?.count ?? 0;
    const a = windowAt * WINDOW;
    const inWin = Math.max(0, Math.min(WINDOW, n - a));
    shown.textContent = n ? `${n0(inWin)} of ${n0(n)} (${windowAt ? `${n0(a + 1)} to ${n0(a + inWin)}, older` : `the newest ${n0(inWin)}`})` : '';
    older.disabled = a + WINDOW >= n;
    newer.disabled = windowAt === 0;
    newer.hidden = windowAt === 0 && older.disabled;
    older.hidden = older.disabled && windowAt === 0;
  }
  async function move(step) {
    if (step > 0) {
      // the next window starts where this one's 2,000th row ends
      const after = await buf.end();
      if (!after) return;
      cursors[windowAt + 1] = after;
    }
    windowAt = Math.max(0, windowAt + step);
    buf.reset(null);
    paintShown();
    await table.setParams({ _w: String(windowAt) });
    table.el.querySelector('.vl-box')?.scrollTo?.({ top: 0 });
    if (missed && windowAt === 0) newLogs();
  }
  const columns = [
    { key: 'start', label: 'Started', render: (r) => cell(atShort(r.start_ms), seqOf(r.name) ? `#${seqOf(r.name)}` : null), csv: (r) => r.start_ms },
    { key: 'car', label: 'Car', cls: 'cd-key-cell', render: (r) => cell(carName, r.key, 'cd-mono-sub'), csv: (r) => r.key },
    { key: 'check', label: 'Check', render: (r) => { const [w, tone] = RESULT_WORDS[r.result] || [words(r.result), 'plain']; return h('span', { class: 'cell-text' }, h('span', { class: 'main' }, tag(w, tone), r.trimmed ? [' ', trimmedTag(r)] : null), h('span', { class: 'sub', title: r.reason || '' }, r.reason || (r.unsigned_kind ? words(r.unsigned_kind) : r.result === 'verified' ? 'Signature, hash and chain good' : DASH))); }, csv: (r) => r.result },
    { key: 'used', label: 'Used', render: (r) => cell(r.used ? (r.override_use ? 'Yes, on an admin’s word' : 'Yes') : 'No', r.decoded === 'decoded' ? `${n0(r.samples)} samples` : r.decoded === 'left_out' ? 'Left out' : 'Not worked on yet'), csv: (r) => r.used },
    { key: 'size', label: 'Size', num: true, render: (r) => cell(r.size_bytes != null ? format(r.size_bytes, 'bytes') : DASH, r.trimmed ? `now ${format(r.trimmed.bytes, 'bytes')}` : null), csv: (r) => r.size_bytes },
    { key: 'format', label: 'Format', render: (r) => cell(r.format ? cap(r.format) : DASH, [r.closed_because ? `closed: ${r.closed_because}` : null, r.app_version ? `app ${r.app_version}` : null].filter(Boolean).join(' · ') || null), csv: (r) => r.format },
    { key: 'arrived', label: 'Arrived', render: (r) => cell(atShort(r.arrived_ms), r.decoded_ms ? `worked on ${rel(r.decoded_ms, ctx.api.now())}` : null), csv: (r) => r.arrived_ms },
    { key: 'dl', label: 'Download', render: (r) => dlLinks(ctx, car, r), csv: false },
  ];
  const side = h('span', { class: 'cd-side' }, keySel, resSel, liveDot);
  table = windowTable(ctx, {
    title: 'Logs', icon: 'logs', cls: 'cd-table cd-logs', columns, limit: 100, side,
    search: { label: 'Search the logs', placeholder: 'Log name or key' },
    boxLabel: 'The car’s logs, newest first',
    // the CSV is of what the list shows: its key and result filters and its search
    csv: (p) => ctx.api.csvUrl(path, { ...filters(), ...(p.q ? { q: p.q } : {}) }),
    load: async (p) => {
      // the filters as the API reads them; the window is where the cursor starts, not a filter
      let params = { ...filters(), ...(p.q ? { q: p.q } : {}) };
      if (!totals || totals._for !== JSON.stringify(params)) {
        // a wanted key the car does not have: the same read goes on with every key
        if (await readTotals(p.q || null)) {
          params = { ...filters(), ...(p.q ? { q: p.q } : {}) };
          await readTotals(p.q || null);
        }
      }
      const mark = { ...params, w: windowAt };
      if (!buf.same(mark)) buf.reset(params, cursors[windowAt], mark);
      await buf.ensure(p.offset + p.limit);
      errLine.hidden = true;
      const rows = buf.rows();
      const n = totals?.count ?? rows.length;
      const total = Math.max(rows.length, Math.min(WINDOW, n - windowAt * WINDOW));
      return { items: rows.slice(p.offset, p.offset + p.limit), next: null, offset: p.offset, total };
    },
    empty: () => emptyState({ title: 'No logs', text: totals?.count === 0 && !Object.keys(filters()).length ? 'This car’s CAN Bridge has sent no log yet.' : 'No log matches these filters: choose every key and every result, or clear the search.' }),
    onError: (e) => { errLine.hidden = false; errLine.textContent = errorWords(e).text; },
  });
  const errLine = h('p', { class: 'note warn cd-err', hidden: true });
  const apply = () => { windowAt = 0; cursors = [undefined]; buf.reset(null); totals = null; table.setParams({ _f: JSON.stringify(filters()) }).catch(() => {}); };
  const atTop = () => (table.el.querySelector('.vl-box')?.scrollTop || 0) < 4;

  // a new log: the newest page again, its new rows on top (only in the newest window)
  // one that came while the list was scrolled down or on an older window comes in once back at the top of the newest
  // (and one that came while the list loads, once it is in)
  let lastSeen = null, missed = false, loaded = false;
  async function newLogs() {
    if (!loaded || windowAt !== 0 || !atTop()) { missed = true; return; }
    missed = false;
    try {
      const q = table.params().q;
      const pg = await ctx.api.get(path, { ...filters(), ...(q ? { q } : {}), limit: 100 }, { signal });
      // every row of the page new: more may have come than a page holds, so the list is read again from the top
      const whole = pg.items.length && !pg.items.some((r) => buf.rows().some((x) => x.name === r.name));
      if (whole) buf.reset(null);
      const added = whole ? 1 : buf.prepend(pg.items);
      if (await readTotals(q)) { apply(); return; }
      errLine.hidden = true;
      if (added) await table.refresh();
    } catch (e) { if (e?.name !== 'AbortError') { errLine.hidden = false; errLine.textContent = errorWords(e).text; } }
  }
  table.el.querySelector('.vl-box')?.addEventListener('scroll', () => { if (missed && atTop()) newLogs(); }, { passive: true, signal });
  follow(ctx.api, {
    type: 'connections', signal, pollMs: 15000,
    pick: (d) => (d?.connections || []).find((c) => c.id === `smo:${car}`) || null,
    // the first word counts too: it may be the one of a log that came after the list was read
    onValue: (c) => {
      if (!c) return;
      const mark = `${c.newest_log_ms}|${c.day?.count}`;
      if (mark !== lastSeen) newLogs();
      lastSeen = mark;
    },
    onLive: (up) => liveDot.classList.toggle('is-down', !up),
  });

  table.ready.catch(() => {}).then(() => { loaded = true; if (missed) newLogs(); });

  const win = windowTool(ctx, car, () => keys, () => keySel.value || keys[0] || null);
  const el = h('div', { class: 'cd-body' },
    panel({ title: 'Received logs', icon: 'logs', cls: 'cd-counts', side: h('span', { class: 'cd-pager' }, shown, newer, older) }, headLine, figs),
    // the window tool above the list: the list's height is known only once its rows are read
    errLine, win.el, table.el);
  return { el, ready: Promise.all([named, table.ready]).then(() => win.paint()) };
}

/* ---------------------------------------------------------------------- Download a window */

function localValue(ms) {
  const p = zonedParts(ms, LOCAL);
  const z = (n, w = 2) => String(n).padStart(w, '0');
  return `${z(p.year, 4)}-${z(p.month)}-${z(p.day)}T${z(p.hour)}:${z(p.minute)}`;
}
function fromLocal(v) {
  const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})/.exec(v || '');
  if (!m) return null;
  return zonedToMs({ year: +m[1], month: +m[2], day: +m[3], hour: +m[4], minute: +m[5] }, LOCAL);
}

function windowTool(ctx, car, keysOf, keyNow) {
  const keySel = h('select', { class: 'select', id: 'cd-w-key', onchange: () => paint() });
  const from = h('input', { class: 'input', type: 'datetime-local', id: 'cd-w-from', oninput: () => paint() });
  const to = h('input', { class: 'input', type: 'datetime-local', id: 'cd-w-to', oninput: () => paint() });
  const raw = h('a', { class: 'btn btn--primary', href: '#', download: '' }, icon('download', 'ico--sm'), 'Raw frames (candump)');
  const sig = h('a', { class: 'btn', href: '#', download: '' }, icon('download', 'ico--sm'), 'Decoded signals (CSV)');
  const msg = h('p', { class: 'note cd-w-msg', role: 'status' });
  const now = ctx.api.now();
  from.value = localValue(now - 10 * 60_000);
  to.value = localValue(now);
  let keysKey = '';
  function paint() {
    const keys = keysOf();
    if (keys.join('|') !== keysKey) {
      keysKey = keys.join('|');
      const v = keySel.value || keyNow();
      replace(keySel, keys.map((k) => h('option', { value: k }, k)));
      if (v && keys.includes(v)) keySel.value = v;
    }
    const a = fromLocal(from.value), b = fromLocal(to.value);
    let why = null;
    if (!keySel.value) why = 'This car has no CAN key yet.';
    else if (a == null || b == null) why = 'Give a start and an end.';
    else if (b <= a) why = 'The end must be after the start.';
    else if (b - a > WINDOW_MAX_MS) why = 'A window is at most 6 hours long.';
    for (const [el, as] of [[raw, 'raw'], [sig, 'signals']]) {
      el.classList.toggle('is-disabled', !!why);
      el.setAttribute('aria-disabled', String(!!why));
      el.href = why ? '#' : ctx.api.url(`cars/${enc(car)}/logs/window`, { key: keySel.value, from_ms: a, to_ms: b, as });
      el.tabIndex = why ? -1 : 0;
    }
    msg.classList.toggle('warn', !!why);
    msg.textContent = why || `From ${at(a)} to ${at(b)} ${tzName(LOCAL)}: every frame the stored logs hold, every CAN id (of a trimmed log only the messages Sentry Mate can identify); ids the car’s DBC does not know are marked UNKNOWN. Or the decoded signals, a row each time a value changes. Each download is in the audit log.`;
  }
  const block = (e) => { if (e.currentTarget.getAttribute('aria-disabled') === 'true') e.preventDefault(); };
  raw.addEventListener('click', block); sig.addEventListener('click', block);
  const lab = (forId, text, input) => h('label', { class: 'cd-w-field', for: forId }, h('span', { class: 'form-label' }, text), input);
  const el = panel({ title: 'Download a window', icon: 'download', cls: 'cd-window', id: 'cd-window' },
    h('p', { class: 'note' }, 'To look into a CAN update: pick a key and a window of up to 6 hours, in this computer’s time (', tzName(LOCAL), '), and download what the CAN Bridge recorded in it.'),
    h('div', { class: 'cd-w-row' }, lab('cd-w-key', 'Car key', keySel), lab('cd-w-from', 'From', from), lab('cd-w-to', 'To', to)),
    h('div', { class: 'cd-w-acts' }, raw, sig), msg);
  return { el, paint };
}

/* ---------------------------------------------------------------------- the view */

/* ---------------------------------------------------------------------- what to do about it */

// a connection's trouble (the overview row's reason) in plain words, with what to do; the button beside them is the
// settings' own (`settings.fix(row)`: to the field to change, Replace token, Resume)
const TESLA_SIGN_IN = 'Tesla stopped taking its sign-in, so its cars are not read. Sign in at Tesla again, or give it a new refresh token.';
const FIX = {
  token_refused: 'TeslaFi does not take the token any more (a wrong token, or the subscription ended). Give it a new one with Replace token.',
  sign_in_needed: TESLA_SIGN_IN,
  tesla_refused: 'Tesla refused the token. Give it a new one with Replace token.',
  tesla_unreachable: 'Tesla did not answer. The server tries again by itself; nothing to do unless it lasts.',
  rate_limited: 'Asked to slow down. The server waits as long as it was asked, then goes on by itself: nothing to do.',
  auth_failed: 'The user name or password was refused. Check them below and save.',
  pin_mismatch: 'The certificate no longer has the pinned fingerprint. Paste the new SHA-256 below, or empty the pin.',
  connection_refused: 'The host refused the connection. Check the host and port below, then press Test.',
  unreachable: 'It could not be reached. Check the address below, and that this server reaches it, then press Test.',
  timeout: 'No answer from the host. Check the host below, and that this server can reach it, then press Test.',
  tls_failed: 'The TLS handshake failed: the host may not offer TLS on this port. Check TLS and the port below.',
  quiet: 'It is connected, but nothing came when something should have. Check the topic prefix below, and that TeslaMate publishes to this broker.',
  query_failed: 'The last database catch-up failed. Check the catch-up settings below and press Test; it is tried again at the next interval.',
  not_teslamate: 'The database has no TeslaMate tables. Check the database name below.',
  no_api: 'That address answers, but has no Wall Connector API (a Gen 2, or another device). Check the address below and press Test.',
  error: 'It could not be read. Check the address below and press Test.',
  no_car: 'No car of it is matched yet, so nothing is read. Match its car below.',
  not_added: 'Not set up yet. Fill in the settings below, press Test, then Save.',
  paused: 'Paused by an admin: nothing is asked meanwhile. Resume it to read it again.',
};
const FIX_KIND = {
  tesla: { token_refused: TESLA_SIGN_IN },
  mqtt: { turned_off: 'Publishing is off: nothing goes to the broker. Turn it on with Publishing below.', unreachable: 'The broker could not be reached. Check the host, the port and TLS below, then press Test.' },
  teslamate_db: { turned_off: 'The database catch-up is off: only MQTT is read. Tick it below to turn it on (optional).' },
  mqtt_broker: { turned_off: 'The built-in broker is off: the web port serves no MQTT. Turn it on below.', no_clients: 'On, and no client is connected. Paste the settings below into the CAN Bridge app or Sentry USB. For car control, pair the Sentry USB under Controls › Car control instead.' },
};
const fixWords = (row, kind) => (row ? FIX_KIND[kind]?.[row.status_reason] || FIX[row.status_reason] || (row.status === 'paused' ? FIX.paused : null) : null);

// Connections that are there even while nothing is added (their page then shows how to add it)
const ALWAYS = new Set(['teslamate_mqtt', 'teslamate_db', 'mqtt']);

/**
 * One connection's view: connectionView(ctx, id, { key, onBack, settings }) -> { el, load() (the first read),
 * destroy() }. `key`: a CAN key to start the logs on (from Data health).
 *
 * `settings`: the connection's own settings, when they are on this page (pages/settings-integrations.js makes them):
 * { parts: { status, settings, cars, ha, shared, published, activity }, titles: { shared, published, activity },
 * load(), fix(row), gone(), opens(part), activityOpened() }. The view then shows, in this order: the status (the state,
 * last contact, the last error in words and what to do about it, with its button), the settings (which lead with their
 * row of actions: Pause, Remove, ...), the cars, then folded away what is set for every connection of its kind and,
 * last, Activity: Clear counters, the counts
 * and what came in (with the settings' own readings, such as a Wall Connector's lifetime or the broker log). Activity
 * is built when it is first opened (and `activityOpened()` called then), so nothing follows a feed while it is closed;
 * it starts open where there are no settings here (a CAN Bridge's logs, the map tiles) and for a link to one key's
 * logs.
 */
export function connectionView(ctx, id, { key = null, onBack, settings = null }) {
  const ctl = new AbortController();
  const signal = ctl.signal;
  const { kind, car } = connKind(id);
  const own = !!settings;
  const hd = head(ctx, id, onBack, { ownSettings: own });
  let body = null;
  const makeBody = () => {
    if (body) return body;
    if (kind === 'smo') body = logsView(ctx, car, { key }, signal);
    else if (!NO_FEED.has(kind)) body = feedView(ctx, id, kind, signal);
    else {
      body = { el: h('div', { class: 'cd-body' }, panel({ title: 'What came in', icon: 'pulse' },
        emptyState({ title: 'Nothing kept to show', text: kind === 'teslamate_db' ? 'The local TeslaMate database is read now and then to catch up; its reads are counted in the Overview, not listed one by one.' : 'This connection keeps no list of what came in; its counts are in the Overview.' }))), ready: null };
    }
    return body;
  };

  // the status card: the state in words, the last error, and what to do (with the settings' own button)
  const sumLine = h('p', { class: 'cd-sum' });
  const errLine = h('p', { class: 'si-last-error cd-lasterr', hidden: true });
  const fixLine = h('div', { class: 'cd-fix', role: 'status', hidden: true });
  let fixKey = null, lastRow = null;
  function paintStatus(row) {
    lastRow = row;
    if (!own) return;
    if (!row) { replace(sumLine); errLine.hidden = true; fixLine.hidden = true; return; }
    replace(sumLine, h('span', { class: 'co-light', 'aria-hidden': 'true', dataset: { status: row.status } }),
      h('b', null, STATUS[row.status]?.[0] || row.status), ` · ${reasonText(row)}`);
    const e = row.last_error;
    errLine.hidden = !e;
    // its words without their own full stop, then when (in the zone named, as the settings below say their times)
    if (e) replace(errLine, icon('warn', 'ico--sm'), ' Last error: ', h('b', null, String(e.message || words(e.code)).replace(/[.\s]+$/, '')),
      e.at_ms ? ` (${dateTime(e.at_ms, LOCAL)} ${tzName(LOCAL)}, ${rel(e.at_ms, ctx.api.now())})` : '', '.');
    const text = fixWords(row, kind);
    const k = `${row.status}|${row.status_reason}|${text}`;
    if (k === fixKey) return;
    fixKey = k;
    fixLine.hidden = !text;
    if (text) replace(fixLine, icon(row.status === 'problem' ? 'warn' : 'info', 'ico--sm'), h('span', { class: 'cd-fix-text' }, h('b', null, 'What to do: '), text), settings.fix?.(row) || null);
    fixLine.classList.toggle('is-warn', row.status === 'problem');
  }

  // Activity: built on its first opening (the counts and what came in, live from then on)
  const activityOpen = !own || kind === 'smo' || !!key;
  // (Clear counters clears what Activity counts: on a connection whose settings are here, it is in Activity)
  const actTools = own ? h('div', { class: 'cd-act-tools' }, hd.clear) : null;
  const actBody = h('div', { class: 'cd-act-body' }, actTools);
  let bodyReady = null;
  const buildActivity = () => {
    if (bodyReady) return bodyReady;
    const b = makeBody();
    // what the settings show in Activity is read only now too (the broker log)
    settings?.activityOpened?.();
    replace(actBody, actTools, settings?.parts?.activity || null, b.el);
    // a connection the server has no list of (404: removed, or never there): said so, with the way back
    bodyReady = Promise.resolve(b.ready).catch((e) => { if (e?.status === 404) { showGone(true); return; } throw e; });
    return bodyReady;
  };
  const activity = h('details', { class: 'cd-fold cd-activity', id: 'cd-activity', open: activityOpen || undefined },
    h('summary', null, icon('pulse', 'ico--sm'), h('span', null, kind === 'smo' ? 'Activity: received logs' : 'Activity: counts and what came in'),
      settings?.titles?.activity ? h('span', { class: 'faint' }, ` with ${settings.titles.activity.toLowerCase()}`) : null),
    actBody);
  activity.addEventListener('toggle', () => { if (activity.open) buildActivity(); });

  const fold = (cls, title, part, ic, open = false) => (part ? h('details', { class: ['cd-fold', cls], open: open || undefined },
    h('summary', null, icon(ic, 'ico--sm'), h('span', null, title)), part) : null);
  const p = settings?.parts || {};
  const goneNote = h('div', { class: 'panel panel-pad cd-gone', hidden: true },
    emptyState({ icon: 'info', title: 'This connection is not here any more', text: 'It was removed, or the link is to one that never was here. Every connection there is now is in the Overview.' }),
    h('a', { class: 'btn btn--sm', href: '#', onclick: (e) => { e.preventDefault(); onBack(); } }, icon('chev-l', 'ico--sm'), 'All connections'));
  const mainParts = own ? [
    h('section', { class: 'panel panel-pad cd-status', 'aria-label': 'Status' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('pulse'), 'Status')),
      sumLine, errLine, fixLine, p.status || null),
    p.settings ? h('section', { class: 'cd-config', 'aria-label': 'Settings' }, p.settings) : null,
    p.cars ? h('section', { class: 'cd-cars', 'aria-label': 'Cars' }, p.cars) : null,
    p.ha || null,
    fold('cd-published', settings.titles?.published || 'More', p.published, 'signals', settings.opens?.('published')),
    fold('cd-shared', settings.titles?.shared || 'For every connection of its kind', p.shared, 'settings'),
    // (Remove is in the settings' own row of actions, beside Pause, where it is seen at once)
  ] : [];
  const el = h('div', { class: ['cd-wrap', own && 'cd-wrap--own'], dataset: { kind } }, hd.el, goneNote, mainParts, activity);
  function showGone(isGone) {
    goneNote.hidden = !isGone;
    for (const x of [...mainParts, activity]) if (x) x.hidden = isGone;
  }
  if (activityOpen) buildActivity();

  // the settings' states and figures are read again now and then, and soon after the connection's state or last word
  // changed (never over what is being typed: refresh() sees to that)
  let settingsAt = null, soon = null, wasRow = null;
  async function readSettings() {
    if (settingsAt == null || signal.aborted || document.hidden) return;
    settingsAt = Date.now();
    await settings.refresh();
    if (signal.aborted) return;
    if (settings.gone?.()) showGone(true);
    // what to do had no button and the settings have one now (drawn only then: a screen reader says the line anew)
    else if (!fixLine.hidden && !fixLine.querySelector('button, a') && settings.fix?.(lastRow)) { fixKey = null; paintStatus(lastRow); }
  }
  function rowChanged(row) {
    const now = row ? JSON.stringify([row.status, row.status_reason, row.last_ok_ms, row.last_error?.at_ms]) : null;
    const changed = wasRow != null && now !== wasRow;
    wasRow = now;
    if (!changed || !settings?.refresh || settingsAt == null || soon) return;
    soon = setTimeout(() => { soon = null; readSettings(); }, Math.max(300, settingsAt + SETTINGS_SOON_MS - Date.now()));
  }

  let gotFirst;
  const first = new Promise((r) => { gotFirst = r; });
  let seen = false;
  follow(ctx.api, {
    type: 'connections', signal, pollMs: 10_000,
    load: () => ctx.api.get('integrations/overview', null, { signal }),
    pick: (d) => d,
    onValue: (d) => {
      const row = (d?.connections || []).find((c) => c.id === id) || null;
      hd.paint(row);
      paintStatus(row);
      rowChanged(row);
      // a connection there once and gone now (removed elsewhere), or never there: said so, with the way back
      if (row) seen = true;
      // (only of a connection whose settings are here: the rows of an account or a connector are there while it is)
      if (own && !ALWAYS.has(kind)) showGone(!row && (seen || !!d));
      gotFirst();
    },
    onError: () => gotFirst(),
  });
  const timer = setInterval(() => hd.tick(), 1000);
  const settingsTimer = settings?.refresh ? setInterval(readSettings, SETTINGS_MS) : null;
  return {
    el,
    load: async () => {
      await Promise.all([first, settings?.load?.(), bodyReady].filter(Boolean));
      settingsAt = Date.now();
      if (settings?.gone?.()) showGone(true);
      // the fix's button is the settings': drawn again now they are read
      fixKey = null;
      paintStatus(lastRow);
    },
    destroy() { ctl.abort(); clearInterval(timer); clearInterval(settingsTimer); clearTimeout(soon); },
    // Activity opened (a link to it), and its first read waited for
    openActivity() { activity.open = true; return buildActivity(); },
  };
}

// (exported for tests)
export { held as _held, fromLocal as _fromLocal };
