// The logs of the Sentry USB in a car (/cars/{car}/logs/sentry-usb), admins only: what the Pi wrote and sent here by
// itself (docs/sentry-usb-logs.md).
//
// On top: when the last of it came, whether the Sentry USB is connected, and how much is kept. Then its files, and the
// chosen one (?file=): a log as one list over all its generations, newest first, with a search and a time range; a small
// file that is written whole each time as its text, with a picker for its older versions. Under a line stands what lies
// between it and the next older one: a restart, a new file, missing lines, a clock that was not set. New lines (the
// `pi_log` event) go on top by themselves while the top of the list is in view, else behind an "N new" button; rows on
// screen are never drawn again.
//
// Everything in a line or a file was written out of this server's hands: it is put in as text only (no link, no class,
// no attribute made from it; a mark has its words from MARKS), and each cell keeps its own writing direction.

import { h, replace, replaceChanged, keepFocus, dropHold } from '../shared/dom.js';
import * as api from '../shared/api.js';
import * as state from '../shared/state.js';
import { follow, carOf } from '../shared/live.js';
import { format } from '../shared/units.js';
import { zonedToMs } from '../shared/time.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, metric, figures } from '../core/page.js';
import { emptyState, statePanel, errorWords } from '../core/states.js';
import { confirmDialog } from '../core/dialog.js';
import { flash } from '../core/flash.js';
import { once } from '../core/form.js';
import { dateTime, agoEl, tzName, DASH } from '../core/fmt.js';
import { fileTitle, hasWords, askRefused, readOverview } from './pi-log-files.js';

export const id = 'pi-logs';
export const css = true;

const PAGE = 100;        // lines a page
const MOST = 500;        // lines the server gives at most
const LONG = 600;        // characters of a line shown before "Show all of it"
const REST_MS = 1000;    // between two looks while the Sentry USB is catching up (an event for each upload)
const SHOWN = 6;         // files shown at first where they stand above the log (pi-logs.css)
const HOUR = 3_600_000;
const RANGES = [['', 'All times'], ['1', 'Last hour'], ['24', 'Last 24 hours'], ['168', 'Last 7 days'], ['own', 'From and to…']];
// in the order they stand under a line, where several may stand together (a new file after one that never came is both
// "lost" and "new_file"); the clock's last, so a run of them shows one (pi-logs.css)
const MARKS = [
  ['lost', 'warn', 'Some lines are missing here: the Sentry USB no longer had them'],
  ['new_file', 'logs', 'A new file began'],
  ['boot', 'reset', 'The Sentry USB restarted'],
  ['clock', 'clock', 'The Sentry USB’s clock was not set: the times above may be wrong'],
];
const NO_TIME = { before: 'The line names no time: this is the one of the line before it', received: 'The line names no time: this is when it was received' };
const isAbort = (e) => e?.name === 'AbortError';

/** The time a datetime-local field names, in the page's zone; null when it is empty or no time. */
function msOf(input, tz) {
  const m = /^(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d)/.exec(input.value);
  if (!m) return null;
  const [year, month, day, hour, minute] = m.slice(1).map(Number);
  return zonedToMs({ year, month, day, hour, minute }, tz);
}

export async function mount(ctx) {
  const cid = ctx.car.id, tz = ctx.tz;
  const back = { href: state.buildUrl('logs', { car: cid }), label: 'Logs' };
  if (!ctx.admin) {
    replace(ctx.view, pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose, back }),
      statePanel(emptyState({ icon: 'lock', title: 'For admins', text: 'Only an admin can see the logs of the Sentry USB.' })));
    ctx.ready();
    return null;
  }
  const path = `cars/${encodeURIComponent(cid)}/pi-logs`;
  const overview = (opts) => readOverview(ctx.api, cid, opts);
  const n0 = (v) => format(v ?? 0, 'count');
  const at = (ms) => dateTime(ms, tz, { seconds: true, weekday: false });

  let O = null;             // the overview
  let order = [];           // the files' names in the order they are listed (kept, so none moves under the pointer)
  let file = null;          // the chosen one, as the overview has it
  let opened = null;        // the file an address without ?file= shows: it stays that one when another gets newer lines
  let rows = new Map();     // a log's lines in the list, by id: { text, el }
  let oldest = null;        // the id of the last of them
  let next = null;          // where the older ones go on
  let V = null;             // a small file as shown
  let range = {};           // the time range the list was read with ("last hour" does not move while older lines load)
  let gen = 0;              // one more with each other file or set of filters
  let settled = false;      // what is shown is what was asked for (false while that is read, and when it failed)
  let pending = 0;

  /* ---- the head and the figures */
  const askBtn = h('button', { class: 'btn btn--primary', type: 'button', onclick: once(ask) }, icon('reset', 'ico--sm'), 'Get the logs now');
  const zip = h('a', { class: 'btn', download: '', rel: 'nofollow' }, icon('download', 'ico--sm'), 'Download everything');
  const remove = h('button', { class: 'btn btn--danger', type: 'button', onclick: once(deleteAll) }, icon('x', 'ico--sm'), 'Delete all');
  const figs = h('div');
  const figPanel = panel({ title: 'The Sentry USB', icon: 'chip', cls: 'pl-usb' }, figs);

  /* ---- the files */
  const files = h('ul', { class: 'pl-files', 'aria-label': 'The files of the Sentry USB' });
  const allBtn = h('button', { class: 'btn btn--sm pl-all', type: 'button', hidden: true, onclick: () => {
    files.setAttribute('data-all', '');
    allBtn.hidden = true;
    files.querySelectorAll('a')[SHOWN]?.focus({ preventScroll: true });
  } });
  const filesPanel = panel({ title: 'Files', icon: 'logs', cls: 'pl-list' }, files, allBtn);

  /* ---- a log */
  const search = h('input', { class: 'input pl-search', type: 'search', placeholder: 'Search the lines', 'aria-label': 'Search the lines', maxlength: '200' });
  const rangePick = h('select', { class: 'select pl-range', 'aria-label': 'Time' }, RANGES.map(([v, w]) => h('option', { value: v }, w)));
  const from = h('input', { class: 'input', type: 'datetime-local' });
  const to = h('input', { class: 'input', type: 'datetime-local' });
  const fromTo = h('div', { class: 'pl-own', hidden: true }, h('label', null, h('span', null, 'From'), from), h('label', null, h('span', null, 'To'), to));
  const list = h('ol', { class: 'pl-lines', 'aria-label': 'The lines, newest first' });
  const topMark = h('div', { class: 'pl-top', 'aria-hidden': 'true' });
  const newBtn = h('button', { class: 'btn btn--sm btn--primary', type: 'button', hidden: true, onclick: () => showNew() });
  const none = h('div', { hidden: true }, emptyState({ icon: 'search', title: 'Nothing matches', text: 'No line fits this search and time.',
    action: h('button', { class: 'btn btn--sm', type: 'button', onclick: () => clearFilters() }, icon('reset', 'ico--sm'), 'Clear the filters') }));
  const footText = h('span');
  const moreBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: once(loadMore) }, icon('chev-d', 'ico--sm'), 'Load more');
  const logBox = h('div', null,
    h('div', { class: 'pl-filters' }, search, rangePick, fromTo),
    topMark, h('div', { class: 'pl-newbar' }, newBtn), list, none,
    h('div', { class: 'pl-foot' }, footText, moreBtn));

  /* ---- a small file, whole. The picker's value is the place in the list: no version becomes an attribute */
  const versionPick = h('select', { class: 'select pl-version', 'aria-label': 'Version' });
  const stateSub = h('p', { class: 'note' });
  const stateText = h('pre', { class: 'pl-text' });
  const stateBox = h('div', null, h('div', { class: 'pl-filters' }, versionPick), stateSub, stateText);

  const title = h('h2', { class: 'pl-title', tabindex: '-1' });
  const raw = h('p', { class: 'pl-raw mono' });
  const download = h('a', { class: 'btn btn--sm', download: '', rel: 'nofollow' }, icon('download', 'ico--sm'), 'Download this file');
  const errLine = h('p', { class: 'note warn pl-err', role: 'status', hidden: true });
  const view = h('section', { class: 'panel panel-pad pl-view', 'aria-label': 'The chosen file' },
    h('div', { class: 'pl-head' }, h('div', { class: 'pl-names' }, title, raw), download),
    errLine, logBox, stateBox);
  const body = h('div', { class: 'pl-body' }, filesPanel, view);
  const nothing = h('div', { tabindex: '-1' });

  const say = (text) => { errLine.hidden = !text; errLine.textContent = text || ''; };

  const toPairing = () => h('a', { class: 'btn', href: state.buildUrl('settings-car-control', { query: { car: cid } }) }, 'Controls: Car control');
  function paintNothing() {
    replaceChanged(nothing, statePanel(O.paired
      ? emptyState({ icon: 'logs', title: 'Nothing has come yet', text: 'The Sentry USB sends its logs from a newer build on. Update it; there is nothing to set up here.' })
      : emptyState(O.repair ? { icon: 'logs', title: 'Nothing has come yet', text: 'The Sentry USB must be paired with this car again. Its logs come in all the same, once it has a build that sends them.', action: toPairing() }
        : { icon: 'logs', title: 'No Sentry USB is paired with this car', text: 'Once one is, it sends its logs here by itself.', action: toPairing() })));
  }

  /** Shows an overview; false when the file that was chosen is no longer there (another one is chosen then). */
  function paintOverview(o) {
    O = o;
    const byName = new Map(o.files.map((f) => [f.name, f]));
    order = [...order.filter((n) => byName.has(n)), ...o.files.map((f) => f.name).filter((n) => !order.includes(n))];
    const some = order.length > 0;
    const had = file?.name ?? null;
    file = byName.get(had ?? ctx.query.file) || firstFile(o);
    if (file && file.name !== had && !ctx.query.file) opened = file.name;

    askBtn.hidden = !o.paired;
    if (some) { zip.setAttribute('href', ctx.api.url(`${path}/zip`)); zip.removeAttribute('aria-disabled'); } else { zip.removeAttribute('href'); zip.setAttribute('aria-disabled', 'true'); }
    remove.disabled = !some;
    figPanel.hidden = !some;
    body.hidden = !some;
    nothing.hidden = some;
    if (!some) paintNothing();
    replaceChanged(figs, figures([
      metric('Last received', o.last_received_ms == null ? DASH : at(o.last_received_ms), null, { size: 'sm',
        explain: o.last_received_ms == null ? null : [agoEl(o.last_received_ms, tz), o.more ? ', and it has more to send' : null] }),
      metric('Connection', o.repair ? 'Must be paired again' : !o.paired ? 'Not paired' : o.online ? 'Connected' : 'Not connected', null, { size: 'sm',
        explain: o.repair ? 'Its logs come in all the same' : !o.paired ? 'These are the logs it has sent so far' : o.online ? 'It sends new lines by itself' : 'It sends what is new whenever it can reach this server' }),
      o.synced === false ? metric('Its clock', 'Not set', null, { size: 'sm', cls: 'pl-bad', explain: 'The times of its newest lines may be wrong' }) : null,
      metric('Kept', format(o.bytes, 'bytes'), null, { size: 'sm', explain: `The oldest go after ${n0(o.keep_days)} days or over ${n0(Math.round(o.max_bytes / 1048576))} MB, old versions of the small files first.` }),
    ].filter(Boolean), 'pl-figs'));
    keepFocus(files, () => replaceChanged(files, order.map((n) => fileRow(byName.get(n)))));
    if (!files.hasAttribute('data-all')) {
      allBtn.hidden = order.length <= SHOWN;
      allBtn.textContent = `Show all ${n0(order.length)} files`;
    }
    return had == null || file?.name === had;
  }
  /** The file shown when none was chosen: the log with the newest lines. */
  const firstFile = (o) => o.files.find((f) => f.kind === 'log') || o.files[0] || null;
  function fileRow(f) {
    const on = f.name === file?.name;
    return h('li', { class: on ? 'on' : null }, h('a', { class: 'pl-file', href: state.buildUrl(id, { car: cid, query: { file: f.name } }), 'aria-current': on ? 'true' : null },
      h('span', { class: 'pl-file-name' }, fileTitle(f.name)),
      hasWords(f.name) ? h('span', { class: 'pl-file-raw mono' }, f.name) : null,
      h('span', { class: 'pl-file-sub' }, f.last_ms == null ? null : `${dateTime(f.last_ms, tz, { weekday: false })}, `, format(f.bytes, 'bytes'),
        f.kind === 'state' && f.versions > 1 ? `, ${n0(f.versions)} versions` : null, f.parts_lost ? ', some lines missing' : null)));
  }
  function paintHead() {
    if (!file) return;
    title.textContent = fileTitle(file.name);
    raw.textContent = file.name;
    raw.hidden = !hasWords(file.name);
    download.setAttribute('href', ctx.api.url(`${path}/file`, { name: file.name }));
    logBox.hidden = file.kind !== 'log';
    stateBox.hidden = file.kind !== 'state';
  }

  /* ---- a log's lines */
  const filters = () => {
    const f = { name: file.name, ...range }, q = search.value.trim();
    if (q) f.q = q;
    return f;
  };
  const filtered = () => !!search.value.trim() || Object.keys(range).length > 0;
  /** Takes the time range as the fields say now; false when its end is not after its start. */
  function readRange() {
    const v = rangePick.value;
    if (v !== 'own') { range = v ? { from_ms: Math.max(0, Math.round(api.now()) - Number(v) * HOUR) } : {}; return true; }
    const a = msOf(from, tz), b = msOf(to, tz);
    // (the minute named last is in it)
    const start = a == null ? null : Math.max(0, a), end = b == null ? null : b + 60_000;
    if (end != null && end <= (start ?? 0)) return false;
    range = { ...(start == null ? {} : { from_ms: start }), ...(end == null ? {} : { to_ms: end }) };
    return true;
  }

  function putText(el, text) {
    if (text.length <= LONG) { replace(el, text || ' '); return; }
    // (never between the two halves of one character)
    const cut = /[\ud800-\udbff]/.test(text[LONG - 1]) ? LONG - 1 : LONG;
    const rest = h('span', { hidden: true }, text.slice(cut));
    const btn = h('button', { class: 'btn btn--sm pl-rest', type: 'button', 'aria-expanded': 'false', onclick: () => {
      rest.hidden = !rest.hidden;
      btn.setAttribute('aria-expanded', String(!rest.hidden));
      btn.textContent = rest.hidden ? 'Show all of it' : 'Show less';
    } }, 'Show all of it');
    replace(el, text.slice(0, cut), rest, btn);
  }
  /** A line, and under it what lies between it and the next older one. */
  function nodes(r) {
    const marks = r.marks || [], msg = h('div', { class: 'pl-msg' });
    const noTime = Object.hasOwn(NO_TIME, r.at_from) ? NO_TIME[r.at_from] : null;
    putText(msg, r.text);
    rows.set(r.id, { text: r.text, el: msg });
    return [
      h('li', { class: ['pl-row', marks.includes('clock') && 'pl-row--clock'] },
        h('span', { class: ['pl-time', noTime && 'pl-time--near'], title: noTime }, at(r.at_ms),
          r.at_from === 'received' ? h('span', { class: 'pl-when' }, 'received') : null),
        msg),
      ...MARKS.filter(([k]) => marks.includes(k)).map(([k, ic, words]) => h('li', { class: ['pl-mark', `pl-mark--${k}`] }, icon(ic, 'ico--sm'), h('span', null, words))),
    ];
  }
  /** The elements of the lines that are not in the list yet, noted as in it. */
  function take(items) {
    const out = [];
    for (const r of items) if (!rows.has(r.id)) out.push(...nodes(r));
    return out;
  }
  function paintFoot() {
    none.hidden = rows.size > 0;
    list.hidden = !rows.size;
    footText.textContent = rows.size ? `Showing ${n0(rows.size)} ${rows.size === 1 ? 'line' : 'lines'}${next ? '. There are older ones.' : filtered() ? ' that match.' : ', all there are.'}` : '';
    moreBtn.hidden = !next;
  }
  function fill(pg) {
    rows = new Map();
    replace(list, take(pg.items));
    oldest = pg.items[pg.items.length - 1]?.id ?? null;
    next = pg.next;
    paintFoot();
  }
  function setNew(n, orMore = false) {
    pending = n;
    newBtn.hidden = !n;
    newBtn.textContent = n ? `${n0(n)}${orMore ? ' or more' : ''} new` : '';
  }

  /* ---- a small file's text */
  function paintState(v) {
    const versions = v.versions || [];
    V = v;
    replaceChanged(versionPick, versions.map((x, i) => h('option', { value: String(i) }, `${dateTime(x.received_ms, tz, { weekday: false })}${i ? '' : ' (the newest)'}`)));
    versionPick.value = String(Math.max(0, versions.findIndex((x) => x.version === v.version)));
    versionPick.hidden = versions.length < 2;
    stateSub.textContent = `As the Sentry USB had it on ${at(v.at_ms)}, received ${at(v.received_ms)}.`;
    if (stateText.textContent !== v.text) stateText.textContent = v.text;
  }
  const newestShown = () => !V || V.version === V.versions?.[0]?.version;

  /* ---- reading */
  const readFile = (opts) => (file.kind === 'log' ? ctx.api.get(`${path}/lines`, { ...filters(), limit: PAGE }, opts)
    : ctx.api.get(`${path}/state`, { name: file.name }, opts));
  function show(r) {
    if (file.kind === 'log') fill(r); else paintState(r);
    settled = true;
    say('');
  }

  async function load() {
    const my = ++gen;
    settled = false;
    setNew(0);
    view.removeAttribute('aria-busy');
    if (!file) return;
    if (file.kind === 'log' && !readRange()) { say('“From” must be before “To”.'); return; }
    view.setAttribute('aria-busy', 'true');
    try {
      const r = await readFile();
      if (my === gen && ctx.alive()) show(r);
    } catch (e) {
      if (my !== gen || !ctx.alive() || isAbort(e)) return;
      say(errorWords(e).text);
      // (the file went meanwhile: too old, or deleted)
      if (e?.code === 'no_such_log' && !looking) look();
    } finally {
      if (my === gen) view.removeAttribute('aria-busy');
    }
  }

  /** To the top of the log. (Drawing the lines again holds what was on screen in place, a moment later: not now.) */
  function toView() { dropHold(); view.scrollIntoView({ block: 'start' }); }

  /** Another file in this one's place. */
  async function choose(name) {
    const f = O.files.find((x) => x.name === (name || opened)) || firstFile(O);
    if (f && !name) opened = f.name;
    if (!f) return;
    // (where the files stand above the log, it would be out of sight)
    const top = view.getBoundingClientRect().top, out = top < 0 || top > window.innerHeight / 2;
    if (f.name === file?.name) {
      if (name && out) toView(); // the one that is open, asked for again: to it
      return;
    }
    file = f;
    // what stands there is the other file's
    V = null;
    rows = new Map();
    next = null;
    replace(list);
    footText.textContent = '';
    none.hidden = true;
    moreBtn.hidden = true;
    stateText.textContent = '';
    stateSub.textContent = '';
    replace(versionPick);
    paintOverview(O);
    paintHead();
    title.focus({ preventScroll: true });
    await load();
    // (only now: without its lines the page is too short to scroll that far)
    if (out && ctx.alive() && file?.name === f.name) toView();
  }

  async function loadMore() {
    if (!settled) { await load(); return; }
    if (!next) return;
    const my = gen;
    try {
      let pg, items;
      try {
        pg = await ctx.api.get(`${path}/lines`, { ...filters(), limit: PAGE, after: next });
        items = pg.items;
      } catch (e) {
        // the place in the list no longer stands: read from the top, and take what is older
        if (e?.status !== 400) throw e;
        pg = await ctx.api.get(`${path}/lines`, { ...filters(), limit: Math.min(MOST, rows.size + PAGE) });
        if (my !== gen || !ctx.alive()) return;
        const i = oldest == null ? -1 : pg.items.findIndex((r) => r.id === oldest);
        if (i < 0) { fill(pg); say(''); return; }
        items = pg.items.slice(i + 1);
      }
      if (my !== gen || !ctx.alive()) return;
      const had = document.activeElement === moreBtn;
      const added = take(items);
      list.append(...added);
      oldest = items[items.length - 1]?.id ?? oldest;
      next = pg.next;
      paintFoot();
      say('');
      // the button is gone with the last page: the focus goes on with what it brought
      if (had && !next && added[0]) { added[0].tabIndex = -1; added[0].focus({ preventScroll: true }); }
    } catch (e) {
      if (my === gen && ctx.alive() && !isAbort(e)) say(errorWords(e).text);
    }
  }

  // what came since: one read at a time, and one more when something came during it
  let looking = null, again = false, forced = false;
  function look(force = false) {
    forced = forced || force;
    if (looking) { again = true; return looking; }
    looking = (async () => {
      do {
        again = false;
        const f = forced;
        forced = false;
        await lookOnce(f);
        if (again && !forced) await new Promise((r) => { setTimeout(r, REST_MS); });
      } while (again && ctx.alive());
    })().finally(() => { looking = null; });
    return looking;
  }
  async function lookOnce(force) {
    try {
      const o = await overview({ fresh: true });
      if (!ctx.alive()) return;
      const there = paintOverview(o);
      paintHead();
      if (!file) { gen++; settled = false; fill({ items: [], next: null }); V = null; setNew(0); return; }
      if (!there) V = null;
      if (!there || !settled) { await load(); return; }
      const my = gen;
      const r = await readFile({ fresh: true });
      if (my !== gen || !ctx.alive()) return;
      if (file.kind === 'log') merge(r, force);
      // (an older version that is being read stays, until it is deleted here: old ones go when there is too much)
      else paintState(newestShown() || !r.versions.some((x) => x.version === V.version) ? r : { ...V, versions: r.versions });
      say('');
    } catch (e) {
      if (ctx.alive() && !isAbort(e)) say(errorWords(e).text);
    }
  }
  const atTop = () => body.hidden || list.hidden || list.getBoundingClientRect().top >= 0;
  function merge(pg, force) {
    // (a line that was cut where the Sentry USB stopped sending has grown since)
    for (const r of pg.items) {
      const had = rows.get(r.id);
      if (had && had.text !== r.text) { putText(had.el, r.text); had.text = r.text; }
    }
    const i = pg.items.findIndex((r) => rows.has(r.id));
    // nothing of the list is left (deleted), or nothing was in it
    if (!pg.items.length || !rows.size || (i < 0 && !pg.next)) { setNew(0); anew(pg); return; }
    const n = i < 0 ? pg.items.length : i;
    if (n && !force && !atTop()) { setNew(n, i < 0); return; }
    setNew(0);
    if (i < 0) { anew(pg); return; }
    if (n) { list.prepend(...take(pg.items.slice(0, n))); paintFoot(); }
  }
  /** Another list in this one's place: older lines still being read for that one are let go. */
  function anew(pg) { gen++; fill(pg); }
  async function showNew() {
    await look(true);
    if (!ctx.alive()) return;
    toView();
    title.focus({ preventScroll: true });
  }

  function clearFilters() {
    for (const p of [search, rangePick, from, to]) p.value = '';
    fromTo.hidden = true;
    search.focus();
    load();
  }

  /* ---- the buttons */
  async function ask() {
    try {
      await ctx.api.post(`${path}/ask`, {});
      flash('Asked. The new lines come in here by themselves.');
    } catch (e) {
      if (!isAbort(e)) flash(askRefused(e) || `Could not ask: ${errorWords(e).text}`, { kind: 'error' });
    }
  }
  async function deleteAll() {
    const ok = await confirmDialog(`All logs of the Sentry USB of ${ctx.car.name} (${format(O.bytes, 'bytes')}) are deleted from this server for good, and it does not send them again. New lines still come in.`, { title: 'Delete the Sentry USB’s logs?', ok: 'Delete all', danger: true });
    if (!ok || !ctx.alive()) return;
    try {
      const r = await ctx.api.del(path);
      flash(`Deleted ${format(r.deleted_bytes, 'bytes')}.`);
    } catch (e) {
      if (!isAbort(e)) flash(`Could not delete the logs: ${errorWords(e).text}`, { kind: 'error' });
      return;
    }
    await look(true);
    // (the button is off now and can't keep the focus)
    if (ctx.alive() && !nothing.hidden) nothing.focus({ preventScroll: true });
  }

  /* ---- the first read, then the page */
  try {
    const o = await overview();
    if (!ctx.alive()) return null;
    paintOverview(o);
    paintHead();
    if (file) {
      const r = await readFile();
      if (!ctx.alive()) return null;
      show(r);
    }
  } catch (e) {
    if (ctx.alive()) ctx.fail(e);
    return null;
  }
  replace(ctx.view,
    pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose, back, sub: [`Times in ${tzName(tz)}, by the Sentry USB’s clock`], actions: [askBtn, zip, remove] }),
    h('div', { class: 'pl' }, figPanel, body, nothing));

  let typing = null;
  ctx.on(search, 'input', () => { clearTimeout(typing); typing = setTimeout(() => { if (ctx.alive()) load(); }, 300); });
  ctx.on(rangePick, 'change', () => {
    fromTo.hidden = rangePick.value !== 'own';
    if (!fromTo.hidden) from.focus();
    load();
  });
  for (const f of [from, to]) ctx.on(f, 'change', () => load());
  ctx.on(versionPick, 'change', async () => {
    const want = V?.versions?.[+versionPick.value];
    if (!want) return;
    const my = ++gen;
    try {
      const r = await ctx.api.get(`${path}/state`, { name: file.name, version: want.version });
      if (my === gen && ctx.alive()) { paintState(r); say(''); }
    } catch (e) {
      if (my === gen && ctx.alive() && !isAbort(e)) { paintState(V); say(errorWords(e).text); }
    }
  });
  // back at the top: what waited comes in
  const watcher = new IntersectionObserver((es) => { if (pending && ctx.alive() && es.some((e) => e.isIntersecting)) look(); });
  watcher.observe(topMark);
  ctx.onCleanup(() => { watcher.disconnect(); clearTimeout(typing); });
  const mark = (o) => `${o.last_received_ms}|${o.bytes}|${o.more}|${o.paired}|${o.repair}|${o.online}`;
  follow(ctx.api, {
    type: 'pi_log', match: carOf(cid), pollMs: 15000, initial: O,
    load: () => overview({ fresh: true }),
    overtaken: (read) => read,
    onValue: (v, how) => { if (how === 'event' || mark(v) !== mark(O)) look(); },
  });
  // (the Sentry USB came or went: no line of it says so)
  ctx.events('carlink', (ev) => { if (carOf(cid)(ev.data) && typeof ev.data.online === 'boolean' && ev.data.online !== O.online) look(); });
  ctx.ready();
  // another file in the address: a click in the list, or back and forward
  return { onQuery: (q) => choose(q.file) };
}
