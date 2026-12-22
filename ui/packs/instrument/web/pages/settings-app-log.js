// The SMO app's own log of a car (/settings/cars/{car}/app-log), admins only: what the app on the car's Screenmate says
// about itself (errors, freezes, restarts, status). No CAN log, and kept apart from them.
//
// On top: the last line received, the app's build, the errors of the last day and how much is kept. Under it the lines,
// newest first, by level, tag, app run and text. Under a line stands what lies between it and the next older one: the
// app's start, and a silence of more than 10 minutes (what a freeze looks like). A line opens in place to its whole
// message, its data and its numbers. New lines (the `app_log` event) go on top by themselves while the top of the list
// is in view, else behind an "N new" button; rows on screen are never drawn again, so an opened one stays open.
//
// Everything in a line was written by an app out of this server's hands: it is put in as text only (no link, no class,
// no attribute made from it; a level has its class from LEVELS), and each cell keeps its own writing direction.

import { h, replace, replaceChanged } from '../shared/dom.js';
import * as state from '../shared/state.js';
import { follow, carOf } from '../shared/live.js';
import { format } from '../shared/units.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, metric, figures, tag, csvButton } from '../core/page.js';
import { emptyState, statePanel, errorWords } from '../core/states.js';
import { confirmDialog } from '../core/dialog.js';
import { flash } from '../core/flash.js';
import { once } from '../core/form.js';
import { dateTime, dur, agoEl, tzName, DASH } from '../core/fmt.js';

export const id = 'settings-app-log';
export const css = true;

const PAGE = 50;    // lines a page
const LOOK = 100;   // lines read when new ones came
const MOST = 500;   // lines the server gives at most
const SKEW_MS = 2 * 60_000;
const LEVELS = new Map([['debug', ['Debug', 'plain']], ['info', ['Info', 'live']], ['warn', ['Warning', 'warm']], ['error', ['Error', 'danger']]]);
const LEVEL_PICKS = [['', 'Every level'], ['error', 'Errors only'], ['warn,error', 'Warnings and errors'], ['info,warn,error', 'All but debug']];

const keyOf = (r) => `${r.run}:${r.seq}`;
const isAbort = (e) => e?.name === 'AbortError';

export async function mount(ctx) {
  const cid = ctx.car.id, tz = ctx.tz;
  const back = { href: state.buildUrl('logs', { car: cid }), label: 'Logs' };
  if (!ctx.admin) {
    replace(ctx.view, pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose, back }),
      statePanel(emptyState({ icon: 'lock', title: 'For admins', text: 'Only an admin can see the SMO app’s log.' })));
    ctx.ready();
    return;
  }
  const path = `cars/${encodeURIComponent(cid)}/app-logs`;
  const n0 = (v) => format(v ?? 0, 'count');
  const at = (ms) => dateTime(ms, tz, { seconds: true, weekday: false });

  let S = null;             // the summary
  let rows = new Map();     // the lines in the list, by run and number
  let oldest = null;        // the last of them
  let next = null;          // where the older ones go on
  let gen = 0;              // one more with each new set of filters
  let tags = [], runs = []; // what the two pickers offer
  let pending = 0;
  let settled = false;      // the list is what the filters say (false while that is read, and when it failed)

  /* ---- the filters. A picker's value is the place in its list: no tag or run becomes an attribute */
  const levelPick = h('select', { class: 'select al-pick', 'aria-label': 'Level' }, LEVEL_PICKS.map(([v, w]) => h('option', { value: v }, w)));
  // (a link names the level: ?level=error, as the picker has it; any other word is no filter)
  if (LEVEL_PICKS.some(([v]) => v === ctx.query.level)) levelPick.value = ctx.query.level;
  const tagPick = h('select', { class: 'select al-pick', 'aria-label': 'Tag' });
  const runPick = h('select', { class: 'select al-pick al-pick--run', 'aria-label': 'App run' });
  const search = h('input', { class: 'input al-search', type: 'search', placeholder: 'Search the lines', 'aria-label': 'Search the lines', maxlength: '200' });
  const filters = () => {
    const f = {}, q = search.value.trim();
    if (levelPick.value) f.level = levelPick.value;
    if (tagPick.value) f.tag = tags[+tagPick.value];
    if (runPick.value) f.run = runs[+runPick.value].run;
    if (q) f.q = q;
    return f;
  };
  const filtered = () => Object.keys(filters()).length > 0;

  /** New options for a picker, the chosen one kept; false when that one is gone. */
  function offer(pick, all, list, words, same) {
    const was = pick.value ? list.old[+pick.value] : null;
    replaceChanged(pick, h('option', { value: '' }, all), list.now.map((x, i) => h('option', { value: String(i) }, words(x))));
    const i = was == null ? -1 : list.now.findIndex((x) => same(x, was));
    pick.value = i < 0 ? '' : String(i);
    return was == null || i >= 0;
  }

  /* ---- the figures */
  const figs = h('div');
  const figPanel = panel({ title: 'The app', icon: 'chip', cls: 'al-app' }, figs);
  const download = h('a', { class: 'btn', download: '', rel: 'nofollow' }, icon('download', 'ico--sm'), 'Download');
  const remove = h('button', { class: 'btn btn--danger', type: 'button', onclick: once(deleteAll) }, icon('x', 'ico--sm'), 'Delete all');

  /** Shows a summary; false when the tag or run that was chosen is no longer there (that filter is off then). */
  function paintSummary(s) {
    S = s;
    const some = s.lines > 0;
    replaceChanged(figs, figures([
      metric('Last line received', s.last_received_ms == null ? DASH : at(s.last_received_ms), null, { size: 'sm', explain: s.last_received_ms == null ? null : agoEl(s.last_received_ms, tz) }),
      metric('App build', s.build == null ? DASH : String(s.build), null, { size: 'sm', explain: 'As the newest line says' }),
      metric('Errors in the last 24 hours', n0(s.errors_24h), null, { size: 'sm', cls: s.errors_24h > 0 ? 'al-bad' : null }),
      metric('Kept', `${n0(s.lines)} ${s.lines === 1 ? 'line' : 'lines'}`, null, { size: 'sm', explain: `${format(s.bytes, 'bytes')}. The oldest go after ${n0(s.keep_days)} days or over ${n0(Math.round(s.max_bytes / 1048576))} MB.` }),
    ], 'al-figs'));
    if (some) { download.setAttribute('href', ctx.api.url(`${path}/file`)); download.removeAttribute('aria-disabled'); } else { download.removeAttribute('href'); download.setAttribute('aria-disabled', 'true'); }
    remove.disabled = !some;
    figPanel.hidden = !some;
    listPanel.hidden = !some;
    nothing.hidden = some;
    const oldTags = tags, oldRuns = runs;
    tags = s.tags || []; runs = s.runs || [];
    const tagThere = offer(tagPick, 'Every tag', { old: oldTags, now: tags }, (t) => t, (a, b) => a === b);
    const runThere = offer(runPick, 'Every app run', { old: oldRuns, now: runs }, (r) => `${dateTime(r.first_ms, tz, { weekday: false })}${r.build == null ? '' : `, build ${r.build}`}`, (a, b) => a.run === b.run);
    return tagThere && runThere;
  }

  /* ---- the list */
  const list = h('ol', { class: 'al-list', 'aria-label': 'The app’s lines, newest first' });
  const topMark = h('div', { class: 'al-top', 'aria-hidden': 'true' });
  const newBtn = h('button', { class: 'btn btn--sm btn--primary', type: 'button', hidden: true, onclick: () => showNew() });
  // what the filters hide that is newer than the first line
  const newerMarks = h('ul', { class: 'al-newer', hidden: true });
  const none = h('div', { hidden: true }, emptyState({ icon: 'search', title: 'Nothing matches', text: 'No line fits these filters.',
    action: h('button', { class: 'btn btn--sm', type: 'button', onclick: () => clearFilters() }, icon('reset', 'ico--sm'), 'Clear the filters') }));
  const errLine = h('p', { class: 'note warn al-err', role: 'status', hidden: true });
  const footText = h('span');
  const moreBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: once(loadMore) }, icon('chev-d', 'ico--sm'), 'Load more');
  const csv = h('span');
  const listPanel = panel({ title: 'Lines', icon: 'logs', cls: 'al-lines', side: csv },
    h('div', { class: 'al-filters' }, levelPick, tagPick, runPick, search),
    errLine, topMark, h('div', { class: 'al-newbar' }, newBtn), newerMarks, list, none,
    h('div', { class: 'al-foot' }, footText, moreBtn));
  const nothing = statePanel(emptyState({ icon: 'logs', title: 'Nothing has come yet',
    text: 'SMO sends its own log from a newer build on. Update SMO on the car’s Screenmate; nothing to set up here.' }));
  nothing.tabIndex = -1;

  const say = (text) => { errLine.hidden = !text; errLine.textContent = text || ''; };

  function details(r) {
    const fact = (k, v, mono = false) => h('div', null, h('dt', null, k), h('dd', { class: mono ? 'mono' : null }, v));
    return [
      h('pre', { class: 'al-full' }, r.msg),
      h('dl', { class: 'al-facts' },
        Math.abs(r.received - r.t) > SKEW_MS ? fact('Received by the server', at(r.received)) : null,
        r.build == null ? null : fact('Build', String(r.build)),
        fact('App run', r.run, true), fact('Line of the run', n0(r.seq))),
      r.data == null ? null : h('pre', { class: 'al-full al-data' }, JSON.stringify(r.data, null, 2)),
    ];
  }

  /** A line, and under it what lies between it and the next older one. */
  function nodes(r) {
    const [word, tone] = LEVELS.get(r.level) || [String(r.level), 'plain'];
    const body = h('div', { class: 'al-body', hidden: true });
    const head = h('button', { class: 'al-head', type: 'button', 'aria-expanded': 'false', onclick: () => {
      const open = body.hidden;
      if (open && !body.firstChild) body.append(...details(r).filter(Boolean));
      body.hidden = !open;
      head.setAttribute('aria-expanded', String(open));
    } },
    icon('chev-r', 'ico--sm al-chev'),
    h('span', { class: 'al-time' }, at(r.t)),
    h('span', { class: 'al-level' }, tag(word, tone)),
    h('span', { class: 'al-tag' }, r.tag),
    h('span', { class: 'al-msg' }, r.msg || '(no message)'));
    return [
      h('li', { class: 'al-row' }, head, body),
      ...marks(r, r.build),
    ];
  }
  /** The app's start and the silence a line (or what is hidden before the first) tells of. */
  function marks(r, build) {
    return [
      r.run_start ? h('li', { class: 'al-mark' }, icon('flag', 'ico--sm'), h('span', null, `App started${build == null ? '' : ` (build ${build})`}`)) : null,
      r.gap_ms == null ? null : h('li', { class: 'al-mark al-mark--gap' }, icon('clock', 'ico--sm'), h('span', null, `No lines for ${dur(r.gap_ms)}`)),
    ].filter(Boolean);
  }
  function paintNewer(v) {
    const m = v && rows.size ? marks(v, null) : [];
    newerMarks.hidden = !m.length;
    replaceChanged(newerMarks, m);
  }
  /** The elements of the lines that are not in the list yet, noted as in it. */
  function take(items) {
    const out = [];
    for (const r of items) {
      if (rows.has(keyOf(r))) continue;
      rows.set(keyOf(r), r);
      out.push(...nodes(r));
    }
    return out;
  }
  function paintFoot() {
    none.hidden = rows.size > 0;
    list.hidden = !rows.size;
    footText.textContent = rows.size ? `Showing ${n0(rows.size)} ${rows.size === 1 ? 'line' : 'lines'}${next ? '. There are older ones.' : filtered() ? ' that match.' : ', all there are.'}` : '';
    moreBtn.hidden = !next;
    replaceChanged(csv, csvButton({ href: ctx.api.csvUrl(path, filters()) }));
  }
  function fill(pg) {
    rows = new Map();
    replace(list, take(pg.items));
    oldest = pg.items[pg.items.length - 1] || null;
    next = pg.next;
    paintNewer(pg.newer);
    paintFoot();
  }
  function setNew(n, orMore = false) {
    pending = n;
    newBtn.hidden = !n;
    newBtn.textContent = n ? `${n0(n)}${orMore ? ' or more' : ''} new` : '';
  }

  /* ---- reading */
  async function load() {
    const my = ++gen;
    settled = false;
    setNew(0);
    list.setAttribute('aria-busy', 'true');
    try {
      const pg = await ctx.api.get(path, { ...filters(), limit: PAGE });
      if (my !== gen || !ctx.alive()) return;
      fill(pg);
      settled = true;
      say('');
    } catch (e) {
      if (my === gen && ctx.alive() && !isAbort(e)) say(errorWords(e).text);
    } finally {
      if (my === gen) list.removeAttribute('aria-busy');
    }
  }

  async function loadMore() {
    if (!settled) { await load(); return; }
    if (!next) return;
    const my = gen;
    try {
      let pg, items;
      try {
        pg = await ctx.api.get(path, { ...filters(), limit: PAGE, after: next });
        items = pg.items;
      } catch (e) {
        // the place in the list is from before the server started again: read from the top, and take what is older
        if (e?.status !== 400) throw e;
        pg = await ctx.api.get(path, { ...filters(), limit: Math.min(MOST, rows.size + PAGE) });
        const i = oldest ? pg.items.findIndex((r) => keyOf(r) === keyOf(oldest)) : -1;
        if (my !== gen || !ctx.alive()) return;
        if (i < 0) { fill(pg); say(''); return; }
        items = pg.items.slice(i + 1);
      }
      if (my !== gen || !ctx.alive()) return;
      const had = document.activeElement === moreBtn;
      const added = take(items);
      list.append(...added);
      oldest = items[items.length - 1] || oldest;
      next = pg.next;
      paintFoot();
      say('');
      // the button is gone with the last page: the focus goes on with what it brought
      if (had && !next) added[0]?.querySelector('button')?.focus({ preventScroll: true });
    } catch (e) {
      if (my === gen && ctx.alive() && !isAbort(e)) say(errorWords(e).text);
    }
  }

  // what came since: one read at a time, and one more when something came during it
  let looking = null, again = false, show = false;
  function look(force = false) {
    show = show || force;
    if (looking) { again = true; return looking; }
    looking = (async () => {
      do {
        again = false;
        const f = show;
        show = false;
        await lookOnce(f);
      } while (again && ctx.alive());
    })().finally(() => { looking = null; });
    return looking;
  }
  async function lookOnce(force) {
    const my = gen;
    try {
      const [s, pg] = await Promise.all([ctx.api.get(`${path}/summary`, null, { fresh: true }), ctx.api.get(path, { ...filters(), limit: LOOK }, { fresh: true })]);
      if (!ctx.alive()) return;
      const there = paintSummary(s);
      if (!there || !settled) { await load(); return; }
      if (my !== gen) return;
      merge(pg, force);
      say('');
    } catch (e) {
      if (ctx.alive() && !isAbort(e)) say(errorWords(e).text);
    }
  }
  const atTop = () => listPanel.hidden || list.hidden || list.getBoundingClientRect().top >= 0;
  function merge(pg, force) {
    const i = pg.items.findIndex((r) => rows.has(keyOf(r)));
    // nothing of the list is left (deleted), or nothing was in it
    if (!pg.items.length || !rows.size || (i < 0 && !pg.next)) { setNew(0); anew(pg); return; }
    const n = i < 0 ? pg.items.length : i;
    if (n && !force && !atTop()) { setNew(n, i < 0); return; }
    setNew(0);
    if (i < 0) { anew(pg); return; }
    if (n) { list.prepend(...take(pg.items.slice(0, n))); paintFoot(); }
    paintNewer(pg.newer);
  }
  /** Another list in this one's place: older lines still being read for that one are let go. */
  function anew(pg) { gen++; fill(pg); }
  async function showNew() {
    await look(true);
    if (!ctx.alive()) return;
    listPanel.scrollIntoView({ block: 'start' });
    list.querySelector('button')?.focus({ preventScroll: true });
  }

  function clearFilters() {
    for (const p of [levelPick, tagPick, runPick, search]) p.value = '';
    ctx.setQuery({ level: null });
    search.focus();
    load();
  }

  async function deleteAll() {
    const ok = await confirmDialog(`All ${n0(S.lines)} lines of the SMO app’s log of ${ctx.car.name} are deleted from this server for good. The CAN logs and the car’s history stay, and new lines still come in.`, { title: 'Delete the app’s log?', ok: 'Delete all', danger: true });
    if (!ok || !ctx.alive()) return;
    try {
      const r = await ctx.api.del(path);
      flash(`Deleted ${n0(r.deleted)} ${r.deleted === 1 ? 'line' : 'lines'}.`);
    } catch (e) {
      if (!isAbort(e)) flash(`Could not delete the log: ${errorWords(e).text}`, { kind: 'error' });
      return;
    }
    await look(true);
    // (the button is off now and can't keep the focus)
    if (ctx.alive() && !nothing.hidden) nothing.focus({ preventScroll: true });
  }

  /* ---- the first read, then the page */
  let first;
  try {
    const [s, pg] = await Promise.all([ctx.api.get(`${path}/summary`), ctx.api.get(path, { ...filters(), limit: PAGE })]);
    first = pg;
    S = s;
  } catch (e) {
    if (ctx.alive()) ctx.fail(e);
    return;
  }
  if (!ctx.alive()) return;
  paintSummary(S);
  fill(first);
  settled = true;
  replace(ctx.view,
    pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose, back, sub: [`Times in ${tzName(tz)}, by the app’s clock`], actions: [download, remove] }),
    h('div', { class: 'al' }, figPanel, listPanel, nothing));

  for (const p of [levelPick, tagPick, runPick]) ctx.on(p, 'change', () => { ctx.setQuery({ level: levelPick.value || null }); load(); });
  let typing = null;
  ctx.on(search, 'input', () => { clearTimeout(typing); typing = setTimeout(() => { if (ctx.alive()) load(); }, 300); });
  // back at the top: what waited comes in
  const watcher = new IntersectionObserver((es) => { if (pending && ctx.alive() && es.some((e) => e.isIntersecting)) look(); });
  watcher.observe(topMark);
  ctx.onCleanup(() => { watcher.disconnect(); clearTimeout(typing); });
  const mark = (s) => `${s.last_received_ms}|${s.lines}`;
  follow(ctx.api, {
    type: 'app_log', match: carOf(cid), pollMs: 15000, initial: S,
    load: () => ctx.api.get(`${path}/summary`, null, { fresh: true }),
    overtaken: (read) => read,
    onValue: (v, how) => { if (how === 'event' || mark(v) !== mark(S)) look(); },
  });
  ctx.ready();
}
