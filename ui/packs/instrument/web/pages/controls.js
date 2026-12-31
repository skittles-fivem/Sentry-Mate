// Controls (/cars/{car}/controls): the car's commands, sent through the Sentry USB in it (docs/car-control.md, H).
//
// From the top: the line of status labels and the banners (why buttons are off now), one panel for each kind of thing in
// the car (what the Sentry USB does not know, an admin did not allow or the car surely lacks is left out), what was sent
// (GET /cars/{car}/commands), the Sentry USB's own log of it (GET .../control/pi-log), and how all of it is protected.
// Every value says where it comes from and how old it is: the Sentry USB's, the Overview's (GET .../now), or the last one
// in the car's logs (GET .../control/last-known, read once the page shows). A value that none of them said is left out: a
// slider then shows no number and a list no choice until a person picks one, and one line under the panels says so.
//
// The rules and the words are shared/carcommands.js; this module draws them and sends. A command goes out with one
// click (tier 0), after a question (tier 1), or after a question with the steps that are on for the account (tier 2).
// Its progress shows in the row it was pressed in, in place of the small line there: `command` events move it on; while
// one is under way it is also read every few seconds, so a lost event leaves nothing waiting. What is pressed while
// another command runs waits its turn on the server. `carlink` events and a read every 30 seconds keep the state; `now`
// events bring the car's live values. Elements are built once and changed in place: nothing jumps.

import { h, replace, redraw } from '../shared/dom.js';
import { follow, setText } from '../shared/live.js';
import { getUnits } from '../shared/units.js';
import * as state from '../shared/state.js';
import * as cc from '../shared/carcommands.js';
import { inMenu, refreshAccess } from '../core/control-access.js';
import { icon } from '../core/icons.js';
import { pageHead, pageTabs, panel, panelLink, tag, note } from '../core/page.js';
import { emptyState, statePanel } from '../core/states.js';
import { closeLeft, openDialog } from '../core/dialog.js';
import { field, form, showApiError } from '../core/form.js';
import { flash } from '../core/flash.js';
import { dateTime, time } from '../core/fmt.js';
import { loadNotices } from '../core/notices.js';

export const id = 'controls';
export const css = true;

const enc = encodeURIComponent;
const READ_MS = 30000;     // the state is read again this often (the Sentry USB sends a status every 30 seconds)
const LINK_MS = 5000;      // and after a `carlink` event, at most this often
const MORE_READS = 20;     // "Show older" reads on over empty pages this often, then at the next press
const ASK_MS = 5000;       // a command under way is asked for this often, beside its events
const LOGGED_MS = 5 * 60000; // what the car's logs said last is read again at most this often, and only after a newer log
const LOGGED_AGAIN_MS = 30000; // and after a read that failed (the server was busy)
const PAGE = 20;           // rows of a history at a time
const FIRST = 8;           // and how many of them show at first
const LOST_MS = 5000;      // while this server can't be reached it is asked again this often
const EARLY_MS = 350;      // a question takes no yes this soon: it would be the second half of a double press
const DONE_MS = 10 * 60000; // what worked is said under its button for this long; what did not stays, with its time
const fahrenheit = () => getUnits().temperature === 'f';
const words = () => ({ fahrenheit: fahrenheit(), km: getUnits().distance !== 'mi' });
// the column of each section, where there is room for two (on a phone they stand one under the other, the left ones first)
const LEFT = new Set(['security', 'climate', 'seats']);
/** A key for one press of a button: a retry sends the same one (cc.commandSender), so the car never gets it twice. */
const newKey = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (x) => x.toString(16).padStart(2, '0')).join('');

export async function mount(ctx) {
  const { car, tz, admin } = ctx;
  const base = `cars/${enc(car.id)}`;
  const now = () => ctx.api.now();
  const settingsHref = `/settings/car-control?car=${enc(car.id)}`;
  const stepsHref = '/settings/server#car-commands';
  const HREFS = { 'car-control': settingsHref, audit: '/settings/server#audit', broker: state.buildUrl('settings-integrations', { query: { add: 'mqtt_broker' } }) };
  const head = (purpose = null) => [pageHead({ eyebrow: car.name, title: 'Controls', cls: 'ct-head', ...(purpose == null ? {} : { purpose }) }),
    admin ? pageTabs('Controls', [{ label: 'Commands', href: state.buildUrl('controls', { car: car.id }), on: true }, { label: 'Car control', href: settingsHref }]) : null];
  /** Instead of the page for an account without a permission for the car. ended: it had one while the page was open. */
  const noPermission = (ended = false) => replace(ctx.view, head(), statePanel(emptyState({
    icon: 'lock', title: 'You can’t control this car',
    text: admin ? 'This server has no controls for it.' : ended ? 'Your permission for this car was taken away or has ended. Ask an admin if you still need it.' : 'You have no permission for this car now. It was never given, was taken away, or has ended. Ask an admin if you need it.',
  })));

  // The stream sends a change once, and it may be open already: what it says of this car is kept from before the first read on, and
  // taken once the page stands (below, "keeping it right"). gap: some of it may have gone unheard, the stream was not open all the time
  const early = [];
  let opened = false, gap = false;
  let hear = (type, d) => { early.push({ type, d, at_ms: now() }); };
  let streamSaid = (s) => { if (s.state === 'open') opened = true; else gap = true; };
  const stopHearing = ctx.api.events((ev) => { if (ctx.alive() && ev.data?.car === car.id) hear(ev.type, ev.data); },
    { types: ['now', 'command', 'carlink'], onStatus: (s) => streamSaid(s) });

  // (the histories are no reason to show no buttons: one that could not be read says so in its own panel)
  let raw, history, log = null, live = null;
  try {
    [raw, history] = await Promise.all([
      ctx.api.get(`${base}/control`, null, { fresh: true }),
      ctx.api.get(`${base}/commands`, { limit: PAGE }, { fresh: true }).catch(() => null),
    ]);
    [log, live] = await Promise.all([
      raw.role === 'viewer' ? null : ctx.api.get(`${base}/control/pi-log`, { limit: PAGE }, { fresh: true }).catch(() => null),
      // (asked now: one read ahead for the Overview may say a lock that is no longer so)
      ctx.api.get(`${base}/now`, null, { fresh: true }).catch(() => null),
    ]);
  } catch (e) {
    stopHearing();
    if (!ctx.alive() || e?.name === 'AbortError') return;
    if (e.status !== 404) throw e;
    noPermission();
    ctx.ready();
    return;
  }
  if (!ctx.alive()) return;

  /* ---------------------------------------------------------------- what the page knows */
  let C = cc.readControl(raw, now());
  let readAt = Date.now();
  let goodAt = now(), lost = null;   // when this server answered last, and that time again while it can't be reached
  const heardFrom = () => { goodAt = now(); lost = null; };
  const notHeard = (e) => { if (cc.noAnswer(e) || e?.status >= 500) lost ??= goodAt; };
  let twoStep = ctx.me?.two_step !== false;   // whether the account has an authenticator app
  const cmds = new Map();      // id -> command (shared/carcommands.js readCommand), of the history and sent here
  const shownIn = new Map();   // slot (cc.slotOf: a row, or one seat or door of it) -> the id of the command whose progress it shows
  const sentHere = new Map();  // command id -> { action, row, code: a car code went with it }
  const slotFor = (row, action) => cc.slotOf(action.verb, action.args) ?? row.id;
  const path = `${base}/commands`;
  // (a command ends with the page: it is never sent by a page that was left)
  const sender = cc.commandSender({ post: (...a) => ctx.api.untilLeft.post(...a), newKey, now, tries: 3, waitMs: 1000, alive: ctx.alive });
  const missing = new Map();   // slot -> a press that got no answer: { verb, args, at_ms, before: the ids known then, action, row, code }
  const asked = new Map();     // command id -> when it was last read
  // (the server says where to read on: a read may come back short or empty, with more behind it)
  let nextCmds = history?.next || null, histRead = !!history, logRead = !!log;   // (read at least once)
  let histShown = FIRST, logShown = FIRST;
  // the Sentry USB's log: its entries by segment and number (a new segment at each pairing), and where to read on
  const entries = new Map(), entryKey = (e) => `${e.segment}/${e.n}`;
  let nextLog = log?.next || null, gaps = log?.gaps || [];
  const keepLog = (d) => { for (const e of d?.items || []) entries.set(entryKey(e), e); if (d?.gaps) gaps = d.gaps; };
  keepLog(log);

  let logged = null;           // GET control/last-known: read after the page shows, it may take a moment
  const values = () => cc.carValues({ state: C.state, live: cc.nowValues(live, { driverRight: C.driver_right }), logged: cc.loggedValues(logged) }, now());
  function keep(d) {
    const c = cc.readCommand(d, cmds.get(d.id) || null);
    c.group ??= cc.actionOf(C.verbs, c.verb, c.args)?.group ?? null;
    cmds.set(c.id, c);
    return c;
  }
  /** One under way that was not sent from this page shows in its row too, unless another one is under way there. */
  function place(c) {
    if (!c.verb || !cc.inFlight(c, now())) return;
    const r = cc.slotOf(c.verb, c.args), there = cmds.get(shownIn.get(r));
    if (r && !(there && cc.inFlight(there, now()))) { shownIn.set(r, c.id); problems.delete(r); }
  }
  /** A press without an answer had arrived after all: its row goes on with the command it became. */
  function claim() {
    for (const [r, m] of missing) {
      const c = cc.arrived(m, [...cmds.values()], (x) => m.before.has(x) || x.startsWith('local-'));
      if (!c) continue;
      missing.delete(r); problems.delete(r); sender.settled({ path, verb: m.verb, args: m.args });
      shownIn.set(r, c.id);
      sentHere.set(c.id, { action: m.action, row: m.row, code: m.code });
    }
  }
  const problems = new Map();  // slot -> why the server did not take the last press: { text, at_ms, tone, until_ms: when it may be pressed again, err }
  for (const d of history?.items || []) { const c = keep(d); if (!shownIn.has(cc.slotOf(c.verb, c.args))) place(c); }

  /* ---------------------------------------------------------------- the top: labels and banners */
  const chipBox = h('div', { class: 'ct-chips', role: 'group', 'aria-label': 'State of the link to the car' });
  // (what is read out loud is said once, when the banners are others: an age that counts up is only looked at)
  const bannerBox = h('div', { class: 'ct-banners' }), bannerSaid = h('p', { class: 'sr-only', role: 'status' });
  const wakeRow = { id: 'wake', label: 'Wake', actions: [{ verb: 'wake', label: 'Wake the car', args: {} }] };
  const wakeSlot = h('div', { class: 'ct-wake' });

  function paintChips(v, t, stops) {
    const list = cc.chips(C, v, t, { list: stops, lost_ms: lost });
    const have = [...chipBox.children];
    if (have.map((x) => x.dataset.chip).join() !== list.map((x) => x.id).join()) {
      replace(chipBox, list.map((x) => h('div', { class: 'ct-chip', dataset: { chip: x.id, tone: x.tone } },
        h('span', { class: 'ct-chip-label' }, x.label), h('span', { class: 'ct-chip-text' }, x.text))));
      return;
    }
    list.forEach((x, i) => { if (have[i].dataset.tone !== x.tone) have[i].dataset.tone = x.tone; setText(have[i].lastChild, x.text); });
  }

  /** A warning was looked at: that one goes, and no other. */
  const acknowledge = async (b, what) => {
    if (b.getAttribute('aria-disabled') === 'true') return;
    b.setAttribute('aria-disabled', 'true');
    try { await ctx.api.post(`${base}/control/acknowledge`, { what }); } catch (err) { if (err?.name !== 'AbortError') flash(cc.ackFailed(err), { kind: 'error' }); }
    // (an answer can get lost after it was done: what is still there says so)
    if (ctx.alive()) await Promise.all([reread(), Promise.resolve(loadNotices()).catch(() => {})]);
    b.removeAttribute('aria-disabled');
  };
  const LOCK = { id: 'lock' };
  // why a grey button is off, as a note for whoever presses it: its title is never seen on a phone
  let lastTold = null, toldAt = 0;
  const tell = (text) => {
    if (!text || (text === lastTold && Date.now() - toldAt < 4000)) return;
    lastTold = text; toldAt = Date.now();
    flash(text, { kind: 'info' });
  };
  const isOff = (b) => b.getAttribute('aria-disabled') === 'true';
  function paintBanners(list) {
    const have = [...bannerBox.children], canLock = !!cc.actionOf(C.verbs, 'lock');
    const key = (x) => `${x.code}|${x.tone}|${x.ack?.what}|${x.links.map((l) => l.label)}|${!!x.todo}|${!!x.age}|${!!x.lock && canLock}`;
    if (have.map((x) => x.dataset.key).join() !== list.map(key).join()) {
      replace(bannerBox, list.map((x) => h('div', { class: 'ct-banner', dataset: { code: x.code, key: key(x), tone: x.tone } },
        icon(x.tone === 'danger' ? 'warn' : 'info'),
        h('div', { class: 'ct-banner-text' }, h('b', null, x.title), h('span', { class: 'ct-banner-say' }, x.text), x.todo ? h('span', { class: 'ct-banner-todo' }, x.todo) : null, x.age ? h('span', { class: 'ct-banner-age' }, x.age) : null),
        x.links.length || x.ack || (x.lock && canLock) ? h('div', { class: 'ct-banner-acts' },
          x.lock && canLock ? h('button', { class: 'btn btn--sm btn--primary', type: 'button', dataset: { act: 'lock' }, onclick: (e) => { if (isOff(e.currentTarget)) tell(e.currentTarget.title); else press(LOCK, { verb: 'lock', args: {} }); } }, 'Lock the car') : null,
          x.links.map((l) => h('a', { class: ['btn btn--sm', l.primary && 'btn--primary'], href: HREFS[l.to] }, l.label)),
          x.ack ? h('button', { class: 'btn btn--sm', type: 'button', onclick: (e) => acknowledge(e.currentTarget, x.ack.what) }, x.ack.label) : null) : null)));
      bannerSaid.textContent = list.map((x) => [`${x.title}.`, x.text, x.todo].filter(Boolean).join(' ')).join(' ');
      return;
    }
    list.forEach((x, i) => {
      const at = (c) => have[i].querySelector(c);
      setText(at('b'), x.title); setText(at('.ct-banner-say'), x.text);
      if (x.todo) setText(at('.ct-banner-todo'), x.todo);
      if (x.age) setText(at('.ct-banner-age'), x.age);
    });
  }

  /* ---------------------------------------------------------------- the rows */
  // what one row draws: { row, value, source, state, buttons: [{ el, what(), off() }], slot(): whose progress it shows,
  // follow(x): the control takes the car's value, most(n): the end of its slider }
  let parts = [];
  let folds = [];              // { rows, box, text, on }: the line of each fold
  let drawn = '';
  let bare = false;            // no section: the car's state alone stands there

  /** Draw the sections again: at the start, and when what the account may use, or what the car is known to have, changed. */
  function buildSections() {
    const sections = C.control === 'unpaired' ? [] : cc.sectionsFor(C.verbs, cc.equipmentOf(car, logged?.fitted));
    bare = !sections.length;
    const key = JSON.stringify([words(), C.verbs, C.role, C.off_groups, inMenu(SCHEDULES, car.id), bare ? nowRows().map(([k]) => k) : sections.map((s) => s.rows.map((r) => [r.id, r.seats]))]);
    if (key === drawn) return;
    drawn = key;
    const kept = whatIsThere();
    parts = []; folds = [];
    const wake = !bare && cc.actionOf(C.verbs, 'wake');
    replace(wakeSlot, wake ? rowOf(wakeRow) : null);
    const cols = [[], []];
    // the two columns as planned; with few groups, shared out one by one
    const lopsided = sections.length > 1 && [true, false].some((left) => !sections.some((s) => LEFT.has(s.id) === left));
    sections.forEach((s, i) => cols[lopsided ? i % 2 : LEFT.has(s.id) ? 0 : 1].push(sectionEl(s)));
    replace(grid, sections.length ? cols.filter((c) => c.length).map((c) => h('div', { class: 'ct-col' }, c)) : carNow());
    // without the climate commands the way to the schedules stands on its own under the panels
    replace(schedLine, bare || sections.some((s) => s.id === 'climate') ? null : schedulesLink());
    grid.classList.toggle('is-one', cols.some((c) => !c.length));
    offNote.hidden = !C.off_groups.length;
    offNote.textContent = `Turned off on the Sentry USB, so not shown: ${C.off_groups.map((g) => GROUP_NAMES[g] || g).join(', ')}. Turn them on at the Sentry USB itself.`;
    kept();
  }

  /** What a person did to the sections: what is open, chosen or typed, and where the focus is. Gives back what puts it there again. */
  function whatIsThere() {
    const open = [...grid.querySelectorAll('details.ct-more[open]')].map((d) => d.closest('.ct-panel').id);
    const typed = new Map(parts.map((p) => [p.row.id, p.typed?.()]).filter(([, v]) => v != null));
    const at = [wakeSlot, grid, schedLine].some((x) => x.contains(document.activeElement)) ? document.activeElement : null;
    const row = at?.closest('[data-row]')?.dataset.row, panelId = at?.closest('.ct-panel')?.id, name = at?.textContent, href = at?.getAttribute('href');
    return () => {
      for (const x of open) { const d = document.getElementById(x)?.querySelector('details.ct-more'); if (d) d.open = true; }
      for (const p of parts) if (typed.has(p.row.id)) p.put?.(typed.get(p.row.id));
      if (!at || at.isConnected) return;
      const el = row ? [wakeSlot, grid].flatMap((x) => [...x.querySelectorAll(`[data-row="${row}"] ${at.localName}`)]).find((x) => at.localName !== 'button' || x.textContent === name)
        : at.localName === 'summary' ? document.getElementById(panelId)?.querySelector('summary')
          : href ? [grid, schedLine].flatMap((x) => [...x.querySelectorAll('a')]).find((x) => x.getAttribute('href') === href) : null;
      el?.focus({ preventScroll: true });
    };
  }

  function sectionEl(s) {
    const main = s.rows.filter((r) => !r.more && !r.apart), more = s.rows.filter((r) => r.more), apart = s.rows.filter((r) => r.apart);
    // why its buttons are off now, beside the title: nothing under it moves when it comes and goes
    const why = h('span', { class: 'ct-why', id: `ct-${s.id}-why` });
    const rowEl = (r) => rowOf(r, why);
    const line = more.length ? { rows: more, text: h('span', null), on: h('span', { class: 'ct-more-on' }) } : null;
    if (line) folds.push(line);
    return panel({ title: s.title, icon: s.icon, cls: `ct-panel ct-panel--${s.id}`, id: `ct-${s.id}`, side: why },
      main.length ? h('div', { class: 'ct-rows' }, main.map(rowEl)) : null,
      // (its line says what is in it, and what of that is on)
      more.length ? h('details', { class: 'ct-more' }, h('summary', null, icon('chev-r', 'ico--sm'), line.text, line.on),
        h('div', { class: 'ct-rows' }, more.map(rowEl))) : null,
      // what opens the car stands apart, at the far end (H.2)
      apart.length ? h('div', { class: 'ct-rows ct-apart' }, apart.map(rowEl)) : null,
      s.id === 'climate' ? h('div', { class: 'ct-foot' }, schedulesLink()) : null);
  }

  /** The way to the car's schedules, where the menu has it too. */
  const SCHEDULES = { needs: 'schedules' };
  const schedulesLink = () => (!inMenu(SCHEDULES, car.id) ? null : panelLink(state.linkTo('schedules', { car: car.id }), 'Schedules and battery warm-up'));

  /** For a person who may only look, or while nothing can be sent: the car's state alone. */
  const NOW_ROWS = [['locked', 'Locks', 'doors_open'], ['sentry_on', 'Sentry Mode'], ['hvac_on', 'Climate'], ['windows_open', 'Windows'], ['frunk_open', 'Frunk'], ['trunk_open', 'Trunk'], ['charge_port_open', 'Charge port'], ['charging', 'Charging'], ['limit_pct', 'Charge limit']];
  const nowRows = () => { const v = values(); return NOW_ROWS.filter(([k, , also]) => cc.rowValue({ value: k, also }, v, now(), words()) != null); };
  function carNow() {
    const rows = nowRows();
    return h('div', { class: 'ct-col ct-col--wide' }, panel({ title: 'The car now', icon: 'car', cls: 'ct-panel' },
      rows.length ? h('div', { class: 'ct-rows ct-rows--now' }, rows.map(([k, label, also]) => rowOf({ id: `now-${k}`, label, value: k, also, actions: [] })))
        : h('p', { class: 'note' }, 'Nothing is known about the car yet. Its state shows here once its logs or the Sentry USB in it have said it.')));
  }

  /** A row. why: where its section says why its buttons are off. */
  function rowOf(row, why = null) {
    // (typed(): what a person chose and did not send yet, or null; put(v): that again, in a row drawn anew)
    const p = { row, buttons: [], follow: null, typed: null, put: null, most: null, why, slot: () => row.id };
    p.value = row.value ? h('span', { class: 'ct-val' }) : null;
    // the small line: what the row is for, how old a value older than the others is, or why a button is off; while a command is under way, how far it is
    p.source = h('span', { class: 'ct-src' });
    p.state = h('p', { class: 'ct-state', role: 'status', hidden: true });
    parts.push(p);
    const control = row.kind === 'range' ? rangeEl(p) : row.kind === 'choice' ? choiceEl(p) : row.kind === 'seat' ? seatEl(p)
      : h('div', { class: 'ct-acts' }, row.actions.map((a) => button(p, a.label, () => a, a)));
    return h('div', { class: ['ct-row', row.kind && `ct-row--${row.kind}`], role: 'group', 'aria-label': row.label, dataset: { row: row.id } },
      h('div', { class: 'ct-text' },
        h('span', { class: 'ct-label' }, row.label), p.value,
        h('div', { class: 'ct-line' }, p.source, p.state)),
      control);
  }

  /** A button of a row. `what()`: { verb, args, fields? } as it stands when pressed; `off()`: why its row can't send it yet. */
  function button(p, label, what, { danger = false, off = null } = {}) {
    // (off by aria-disabled: a button that is disabled loses the focus, and nobody reads why; pressed, it says why)
    const el = h('button', { class: ['btn', danger && 'btn--danger ct-danger'], type: 'button', 'aria-label': `${p.row.id === 'wake' ? '' : `${p.row.label}: `}${label}`, onclick: () => { if (isOff(el)) tell(el.title); else press(p.row, what()); } }, label);
    p.buttons.push({ el, what, off });
    return el;
  }

  /**
   * What a slider or a list stands at: the car's own value until a person moves it, then theirs. Theirs stays while it is sent and
   * after it failed; it goes back to following the car once the car took it and says its value after that.
   */
  function chosen(p, show) {
    const at = { value: null, touched: false, sent: null };   // value: null while nobody said one
    p.typed = () => (at.touched ? { value: at.value, sent: at.sent } : null);
    p.put = (v) => { Object.assign(at, v, { touched: true }); show(); };
    p.move = (v) => { Object.assign(at, { value: v, touched: true, sent: null }); show(); paint(); };
    p.sent = (id) => { if (at.touched) at.sent = { id, value: at.value }; };
    p.take = (v, at_ms) => {
      if (at.touched) {
        const c = at.sent && cmds.get(at.sent.id);
        if (c?.status !== 'done' || at.value !== at.sent.value || at_ms == null || at_ms < (c.final_ms ?? c.sent_ms) - 1500) return;
        at.touched = false; at.sent = null;
      }
      if (v != null && v !== at.value) { at.value = v; show(); }
    };
    return at;
  }

  function rangeEl(p) {
    const { row } = p;
    let R = cc.rangeOf(row.unit, words());
    const middle = () => R.min + Math.round((R.max - R.min) / 2 / R.step) * R.step;
    const input = h('input', { type: 'range', class: 'ct-range', min: R.min, max: R.max, step: R.step, 'aria-label': row.label });
    const out = h('output', { class: 'ct-out' });
    const at = chosen(p, show);
    // (no number until somebody said one: not a made-up one)
    function show() {
      const text = at.value == null ? '–' : R.show(at.value);
      input.value = at.value ?? middle();
      input.classList.toggle('is-unset', at.value == null);
      setText(out, text);
      input.setAttribute('aria-valuetext', at.value == null ? 'Not known. Move it to choose.' : text);
    }
    show();
    input.addEventListener('input', () => p.move(Number(input.value)));
    // (a person who presses the slider where it stands has chosen that)
    input.addEventListener('change', () => { if (at.value == null) p.move(Number(input.value)); });
    input.addEventListener('click', () => { if (at.value == null) p.move(Number(input.value)); });
    p.follow = (x) => { if (document.activeElement !== input || at.value == null || at.sent) p.take(R.from(x.value), x.at_ms); };
    p.most = (most) => { if (most === R.max) return; R = cc.rangeOf(row.unit, { ...words(), most }); input.max = most; show(); };
    const off = () => (at.value == null ? 'Choose a value first.' : at.value > R.max ? 'Move the slider first.' : null);
    const extra = (row.actions || []).filter((a) => cc.actionOf(C.verbs, a.verb, a.args));
    return h('div', { class: 'ct-acts ct-acts--range' }, input, out, button(p, 'Set', () => ({ verb: row.verb, args: cc.argsOf(row, at.value == null ? R.min : R.arg(at.value)) }), { off }),
      extra.length ? h('div', { class: 'ct-levels' }, extra.map((a) => button(p, a.label, () => a, a))) : null);
  }

  function choiceEl(p) {
    const { row } = p;
    const none = h('option', { value: '' }, 'Choose…');
    const sel = h('select', { class: 'select', 'aria-label': row.label }, none, row.options.map(([v, l]) => h('option', { value: v }, cc.optionText(row, v, l, words()))));
    const at = chosen(p, show);
    function show() { sel.value = at.value ?? ''; if (at.value != null) none.remove(); }
    show();
    sel.addEventListener('change', () => p.move(sel.value || null));
    p.follow = (x) => { if (document.activeElement !== sel && row.options.some(([v]) => v === x.value)) p.take(x.value, x.at_ms); };
    return h('div', { class: 'ct-acts' }, sel, button(p, 'Set', () => ({ verb: row.verb, args: cc.argsOf(row, at.value ?? row.options[0][0]) }), { off: () => (at.value == null ? 'Choose a value first.' : null) }));
  }

  function seatEl(p) {
    const { row } = p;
    const sel = h('select', { class: 'select', 'aria-label': `${row.label}: which one` }, row.seats.map(([v, l]) => h('option', { value: v }, l)));
    const verbOf = (v) => (row.arg2 ? v : row.verb);
    p.typed = () => sel.value;
    p.put = (v) => { if (row.seats.some(([x]) => x === v)) sel.value = v; };
    // (each seat has its own progress: the line is that of the one chosen here)
    p.slot = () => `${row.id}/${sel.value}`;
    const name = () => { for (const b of p.buttons) b.el.setAttribute('aria-label', `${row.label}, ${sel.selectedOptions[0]?.textContent.toLowerCase()}: ${b.el.textContent}`); };
    sel.addEventListener('change', () => { name(); paint(); });
    const el = h('div', { class: 'ct-acts' }, sel, h('div', { class: 'ct-levels', role: 'group', 'aria-label': row.label },
      row.levels.map(([v, l]) => button(p, l, () => ({ verb: verbOf(v), args: cc.argsOf(row, v, sel.value) })))));
    name();
    return el;
  }

  /* ---------------------------------------------------------------- sending */
  let dialogOpen = false;

  function press(row, what) {
    const action = cc.actionOf(C.verbs, what.verb, what.args);
    if (!action || dialogOpen) return;
    if (action.tier > 0 || what.fields) question(row, { ...action, fields: what.fields || null });
    else send(row, action).catch((e) => failed(row, action, e));
  }

  /** The question, or why this account can't answer it: a step is asked for that it has not set up. */
  let opening = false;
  async function question(row, action) {
    if (action.tier >= 2 && C.steps.code && !twoStep && !opening) {
      // (it may have been set up a moment ago, in another window)
      opening = true;
      try { twoStep = (await ctx.api.get('me', null, { fresh: true }))?.two_step !== false; } catch { twoStep = true; } finally { opening = false; }
      if (!ctx.alive() || dialogOpen) return;
      if (!twoStep) { notSetUp(action, C.steps.by_admin.includes('code') ? 'An admin asks for a 2FA code before a command like this, and your account has no authenticator app yet. Set it up first, then press the button again.' : 'You ask for a 2FA code before a command like this, and your account has no authenticator app any more. Set it up again, or turn the step off under Car commands.', '/settings/server#two-step', 'Set up the 2FA code'); return; }
    }
    if (opening) return;
    if (action.tier >= 2 && C.steps.car_code && !C.steps.slot) {
      notSetUp(action, admin ? 'The Sentry USB asks for a car code, and you have none yet. Make one for yourself under People in Car control, then press the button again.' : 'The Sentry USB asks for a car code, and you have none yet. Ask an admin to give you one: Controls › Car control.', admin ? settingsHref : null, 'Open Car control');
      return;
    }
    ask(row, action);
  }
  function notSetUp(action, text, href, label) {
    dialogOpen = true;
    openDialog({ title: cc.commandName(action.verb, action.args, words()), cls: 'ct-dialog',
      body: [h('p', { class: 'ct-ask-text' }, text), href ? h('p', null, h('a', { class: 'btn btn--primary', href }, label)) : null] }).finally(() => { dialogOpen = false; });
  }

  /** The question before a command, with the fields it needs and the steps that are on for this account. */
  function ask(row, action, { message = null } = {}) {
    const q = cc.confirmText(action, car.name, C, words());
    const own = (action.fields || []).map((f) => ({ f, el: field({
      label: f.label, name: f.name, type: f.type === 'select' ? 'select' : 'text', hint: f.hint || null, required: !f.optional, options: f.choose ? [['', f.choose], ...f.options] : f.options || null, path: f.name,
      value: cc.fieldStart(f, action.args),
      attrs: f.type === 'pin' ? { inputmode: 'numeric', maxlength: '4', autocomplete: 'off', spellcheck: 'false', class: 'input ct-pin' } : { ...(f.type === 'text' ? { maxlength: String(f.max || 400), autocomplete: 'off' } : {}) },
    }) }));
    // (a PIN is not for who looks over the shoulder; not a password field: the browser would offer to keep it)
    for (const { f, el } of own) {
      if (f.type !== 'pin') continue;
      const eye = h('button', { class: 'btn btn--sm ct-eye', type: 'button', 'aria-pressed': 'false', onclick: () => { const on = !el.input.classList.contains('is-shown'); el.input.classList.toggle('is-shown', on); eye.setAttribute('aria-pressed', String(on)); eye.textContent = on ? 'Hide' : 'Show'; } }, 'Show');
      const both = h('div', { class: 'ct-pinrow' });
      el.input.replaceWith(both);
      both.append(el.input, eye);
    }
    const by = (k) => (C.steps.by_admin.includes(k) ? ' An admin requires it.' : '');
    const digits = { inputmode: 'numeric', spellcheck: 'false' };   // (spaces and dashes may stand in it, as the app shows it)
    const six = (v) => String(v ?? '').replace(/[\s-]/g, '');
    const step = {
      password: field({ label: 'Your password', name: 'password', type: 'password', hint: `The one you sign in to Sentry Mate with.${by('password') || (C.steps.outside ? ' It is asked for because you are not on your home network.' : '')}`, attrs: { autocomplete: 'current-password' } }),
      code: field({ label: 'Your 2FA code', name: 'code', type: 'text', hint: `6 digits from your authenticator app.${by('code')}`, attrs: { ...digits, autocomplete: 'one-time-code' } }),
      car_code: field({ label: 'Car code', name: 'car_code', type: 'text', hint: `6 digits from the app you set up with the Sentry USB in this car.${by('car_code')}`, attrs: { ...digits, autocomplete: 'off' } }),
    };
    const show = (on) => { for (const k of Object.keys(step)) { step[k].el.hidden = !on.includes(k); step[k].input.required = on.includes(k); } };
    let asked = action.tier >= 2 ? Object.keys(step).filter((k) => C.steps[k]) : [];
    show(asked);
    const close = () => f.el.closest('dialog')?.close();
    const f = form({
      fields: [...own.map((x) => x.el), ...Object.values(step)], submit: q.ok, cls: 'ct-ask',
      onSubmit: async (v) => {
        const args = { ...action.args };
        for (const { f: x } of own) {
          const t = String(v[x.name] ?? '').trim();
          if (t !== '' || !x.optional) args[x.name] = x.number ? Number(t) : t;
        }
        const unsaid = own.find(({ f: x }) => x.choose && String(v[x.name] ?? '') === '');
        if (unsaid) { f.setErrors({ [unsaid.f.name]: 'Choose one first.' }); unsaid.el.input.focus(); return; }
        const { args: right, errors } = cc.checkArgs(args);
        if (Object.keys(errors).length) { f.setErrors(errors); own.find((x) => errors[x.f.name])?.el.input.focus(); return; }
        const short = ['code', 'car_code'].find((k) => asked.includes(k) && !/^[0-9]{6}$/.test(six(v[k])));
        if (short) { f.setErrors({ [short]: 'Type the 6 digits.' }); step[short].input.focus(); return; }
        const extra = {};
        if (asked.includes('password') || asked.includes('code')) extra.confirm = { ...(asked.includes('password') ? { password: v.password } : {}), ...(asked.includes('code') ? { code: six(v.code) } : {}) };
        if (asked.includes('car_code')) extra.car_code = six(v.car_code);
        try {
          await send(row, { ...action, args: right }, extra);
          close();
        } catch (e) {
          if (!ctx.alive()) {
            // (the page was left while it was sent: its request ended with the page, and the question goes too)
            closeLeft(f.el);
            const name = cc.commandName(action.verb, right, words());
            if (cc.noAnswer(e) || e?.name === 'AbortError') flash(`${name}: you left the page before the answer came. The command may have been sent: look at Recent commands in Controls.`, { kind: 'error' });
            else flash(`${name}: ${cc.refusal(e, now())}`, { kind: 'error' });
            return;
          }
          if (e.code === 'step_needed') {
            // a step was turned on since the page read them: show its field, and ask again
            asked = Object.keys(step).filter((k) => e.detail?.needs?.includes(k));
            for (const k of asked) C.steps[k] = true;
            show(asked);
            f.setMessage('This also needs what is asked for below.');
            step[asked[0]]?.input.focus();
          } else if (e.code === 'step_failed' && cc.refusedUntil(e, now())) {
            // (that was the last try)
            close(); failed(row, action, e);
          } else if (e.code === 'step_failed') {
            for (const k of ['password', 'code']) step[k].input.value = '';
            f.setMessage(cc.refusal(e, now()));
            step[asked[0]]?.input.focus();
          } else if (cc.argErrors(e) && [...own.map((x) => x.el), ...Object.values(step)].some((x) => cc.argErrors(e)[x.name])) {
            showApiError(f, { fields: cc.argErrors(e) });
          }
          else { close(); failed(row, action, e); }
        }
      },
    });
    const ok = f.el.querySelector('button[type="submit"]');
    // the no stands first, for the Tab key too, as in every question (Enter in a field still sends)
    ok.before(h('button', { class: 'btn', type: 'button', onclick: close }, q.no));
    if (q.danger) { ok.classList.remove('btn--primary'); ok.classList.add('btn--danger', 'ct-danger'); }
    if (message) f.setMessage(message);
    dialogOpen = true;
    // the second half of a double press, or a key that is held down, is no yes
    const opened = performance.now(), box = h('div', null, q.text ? h('p', { class: 'ct-ask-text' }, q.text) : null, f.el);
    box.addEventListener('submit', (e) => { if (performance.now() - opened < EARLY_MS) { e.preventDefault(); e.stopPropagation(); } }, true);
    box.addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.repeat) e.preventDefault(); }, true);
    openDialog({ title: q.title, body: box, actions: [], cls: 'ct-dialog' }).finally(() => { dialogOpen = false; });
    (own[0]?.el.input || step[asked[0]]?.input || (q.danger || q.moves ? f.el.querySelector('.form-actions button[type="button"]') : ok))?.focus();
  }

  /** Send a command and show it in its row. Throws what the server refused. */
  async function send(row, action, extra = {}) {
    const local = { ...cc.readCommand({ id: `local-${newKey()}`, verb: action.verb, args: action.args, tier: action.tier, status: 'sending' }), group: action.group };
    const what = { verb: action.verb, args: action.args }, code = !!extra.car_code;
    const press = { ...what, at_ms: now(), before: new Set(cmds.keys()), action, row, code };
    const slot = slotFor(row, action);
    cmds.set(local.id, local);
    shownIn.set(slot, local.id);
    problems.delete(slot);
    missing.delete(slot);
    paint();
    let d;
    try { d = await sender.send({ path, ...what, extra, about: cc.aboutOf(row) }); } catch (e) {
      // it may have arrived: the history is looked at for it
      if (cc.noAnswer(e)) missing.set(slot, press);
      throw e;
    } finally {
      cmds.delete(local.id);
      if (shownIn.get(slot) === local.id) shownIn.delete(slot);
    }
    const known = cmds.get(d.id) || { ...local, id: d.id, status: 'queued' };
    const c = { ...cc.readCommand({ ...d, status: cmds.has(d.id) ? undefined : d.status }, known), group: action.group, asleep: values().asleep?.value === true };
    c.sent_ms ??= d.earlier_ms ?? now();
    // nothing was sent for this press: it is the answer of the one before it, which had arrived. Its row tells the rest
    if (d.earlier_ms != null || d.either) { c.again_ms = now(); askFor(c.id); }
    c.either = d.either;
    cmds.set(c.id, c);
    shownIn.set(slot, c.id);
    sentHere.set(c.id, { action, row, code });
    if (action.args && Object.keys(action.args).length) parts.find((p) => p.row.id === row.id)?.sent?.(c.id);
    paint();
    paintHistory();
  }

  function failed(row, action, e) {
    if (e?.name === 'AbortError' || !ctx.alive()) return;
    const until = cc.refusedUntil(e, now())?.until_ms ?? null;
    problems.set(slotFor(row, action), { text: cc.refusal(e, now()), at_ms: now(), tone: 'danger', until_ms: until, err: until == null ? null : e });
    claim();
    paint(); paintHistory();
    if (cc.noAnswer(e) || e.code === 'idempotency_mismatch') { rereadLists(); reread(); return; }
    // what it says about the car or the permission is newer than what the page has
    if (e.status === 403 || e.status === 404 || e.status === 409) reread();
  }

  /* ---------------------------------------------------------------- painting what changes */
  const GROUP_NAMES = { security: 'lock and Sentry', access: 'opening the car', charging: 'charging', comfort: 'climate and seats', alerts: 'horn and lights', media: 'music', software: 'software updates', admin: 'car settings', schedules: 'schedules' };
  const grid = h('div', { class: 'ct-grid' });
  const offNote = h('p', { class: 'note ct-off', hidden: true });
  const unsaidNote = h('p', { class: 'note ct-unsaid', hidden: true }, 'Some rows show no value: neither the car’s logs nor the Sentry USB has said it yet.');
  const schedLine = h('div', { class: 'ct-sched' });

  function paint() {
    if (!ctx.alive()) return;
    if (bare) buildSections();   // (it lists only what is known, and more may be by now)
    const t = now(), v = values(), clock = (ms) => time(ms, tz);
    const list = cc.banners(C, v, t, { admin, formatTime: clock, lost_ms: lost });
    paintChips(v, t, list);
    paintBanners(list);
    const lockStop = cc.blockedBy(list, 'lock'), lockHeld = !lockStop && cc.actionOf(C.verbs, 'lock') ? cc.heldBy([...cmds.values()], cc.actionOf(C.verbs, 'lock'), t, C.heard_ms) : null;
    const lockWhy = lockStop ? lockStop.title : !lockHeld ? '' : cc.inFlight(lockHeld, t) ? 'The last command is still running.' : 'The last one got no answer: look at the car first';
    for (const b of bannerBox.querySelectorAll('[data-act="lock"]')) {
      if (lockStop || lockHeld) b.setAttribute('aria-disabled', 'true'); else b.removeAttribute('aria-disabled');
      if (b.title !== lockWhy) b.title = lockWhy;
    }
    const all = [...cmds.values()], whys = new Map();
    let unsaid = 0;
    for (const p of parts) {
      if (p.why && !whys.has(p.why)) whys.set(p.why, '');
      const { row } = p;
      let from = '', say = '';
      if (row.unit === 'amps') {
        const { most, now: said } = cc.ampsMost(C, logged, v.amps?.value);
        p.most?.(most);
        if (said && most < 48) say = `This charger gives at most ${most} A now.`;
      }
      if (row.value) {
        const x = cc.rowValue(row, v, t, words());
        setText(p.value, x?.text ?? '');
        // (where each value is from and its age: on the value itself, not in a line of every row. The top says how fresh it all is)
        if (x) from = cc.olderText(x, v, t);
        // (only what is in sight: not what is folded away)
        else if (!p.state.closest('details:not([open])')) unsaid += 1;
        const origin = x?.source ?? '';
        if (p.value.title !== origin) p.value.title = origin;
        if (x && v[row.value]) p.follow?.(v[row.value]);
      }
      for (const b of p.buttons) {
        const what = b.what(), action = cc.actionOf(C.verbs, what.verb, what.args);
        const stop = cc.blockedBy(list, what.verb), held = !stop && action ? cc.heldBy(all, action, t, C.heard_ms) : null;
        const limit = !stop && !held && action ? cc.limitOf(C, action, t) : null;
        const not = !stop && !held && !limit ? cc.whyOff(what.verb, v, t) : null, yet = b.off?.() || null;
        const wait = !stop && !held && !limit && problems.get(cc.slotOf(what.verb, what.args) ?? row.id)?.until_ms > t;
        const off = !!stop || !!held || !action || !!limit || !!not || !!yet || wait;
        const why = stop ? stop.title : held ? (cc.inFlight(held, t) ? 'Wait until the command of this row is done.' : 'The last one got no answer: look at the car first') : limit ? cc.limitText(limit, t, clock) : not || yet || '';
        // beside the title what holds the section, in the row what holds one button of it
        const there = (stop || limit) && p.why ? p.why : not || row.id === 'wake' ? p.source : null;
        if (not || (row.id === 'wake' && why)) say = why;
        if ((b.el.getAttribute('aria-disabled') === 'true') !== off) {
          if (off) b.el.setAttribute('aria-disabled', 'true'); else b.el.removeAttribute('aria-disabled');
        }
        if (off && there) { there.id ||= `ct-${row.id}-why`; if (b.el.getAttribute('aria-describedby') !== there.id) b.el.setAttribute('aria-describedby', there.id); } else if (b.el.hasAttribute('aria-describedby')) b.el.removeAttribute('aria-describedby');
        if (b.el.title !== why) b.el.title = why;
        if ((stop || limit) && p.why && !whys.get(p.why)) whys.set(p.why, why);
      }
      const slot = p.slot(), wrong = problems.get(slot);
      // (what was used up is there again: nothing is wrong any more)
      if (wrong?.until_ms != null && wrong.until_ms <= t) problems.delete(slot);
      const c = cmds.get(shownIn.get(slot)), bad = problems.get(slot);
      let s = bad ? { state: 'refused', tone: bad.tone, text: bad.err ? cc.refusal(left(bad, t), t) : bad.text, busy: false }
        : c ? cc.progress(c, t, { asleep: c.asleep, ...words(), carCodeSent: !!sentHere.get(c.id)?.code }) : null;
      const ended = bad ? bad.at_ms : s && !s.busy ? c.final_ms ?? c.deadline_ms : null;
      if (s && ['ok', 'quiet'].includes(s.tone) && ended != null && t - Math.max(ended, c?.again_ms ?? 0) > DONE_MS) s = null;
      if (s && !bad && c.either) s = { ...s, text: cc.eitherText(s.text) };
      else if (s && !bad && c.again_ms != null) s = { ...s, tone: s.tone === 'ok' ? 'warm' : s.tone, text: cc.earlierText(time(c.sent_ms, tz), s.text, !s.busy && s.tone !== 'warm') };
      setText(p.source, say || [row.hint, from].filter(Boolean).join(' · ') || row.tip || '');
      if (p.source.hidden !== !!s) p.source.hidden = !!s;
      if (!s) { if (!p.state.hidden) { p.state.hidden = true; p.state.replaceChildren(); delete p.state.dataset.state; } continue; }
      if (p.state.dataset.state !== s.state || p.state.dataset.tone !== s.tone || p.state.hidden) {
        p.state.hidden = false;
        p.state.dataset.state = s.state;
        p.state.dataset.tone = s.tone;
        replace(p.state, s.busy ? h('span', { class: 'ct-spin', 'aria-hidden': 'true' }) : icon({ ok: 'check', quiet: 'info', warm: 'warn', danger: 'x' }[s.tone] || 'info', 'ico--sm'), h('span', null, s.text), h('time', { class: 'ct-state-at' }));
      } else setText(p.state.children[1], s.text);
      // (a line that stays is of then, not of now)
      setText(p.state.lastChild, ended != null ? time(ended, tz) : '');
    }
    for (const [el, text] of whys) setText(el, text);
    for (const x of folds) { const f = cc.foldText(x.rows, v); setText(x.text, f.text); setText(x.on, f.on); }
    // (not before the logs were asked: they mostly say it)
    const few = !unsaid || !loggedOnce || bare;
    if (unsaidNote.hidden !== few) unsaidNote.hidden = few;
    if (purpose) setText(purpose, cc.purposeText(C));
    // (one that the server gave up, or that nobody heard of again, is over in the list too)
    const going = all.filter((c) => cc.inFlight(c, t)).map((c) => c.id).join();
    if (going !== under) { under = going; if (histBox.childElementCount) paintHistory(); }
  }
  let under = '', loggedOnce = false, purpose = null;
  /** A refusal with the time that is left now. */
  const left = (x, t) => ({ ...x.err, code: x.err.code, message: x.err.message, retryAfterMs: null, detail: { ...x.err.detail, ...(x.err.code === 'rate_limited' ? { retry_after_s: Math.max(1, Math.ceil((x.until_ms - t) / 1000)) } : {}) } });

  /* ---------------------------------------------------------------- the two histories */
  const histBox = h('ol', { class: 'ct-log' });
  const histMore = h('button', { class: 'btn btn--sm', type: 'button', hidden: true, onclick: () => more(histMore, async () => {
    const count = () => [...cmds.keys()].filter((x) => !x.startsWith('local-')).length;
    for (let n = 0; nextCmds && count() < histShown + PAGE && n < MORE_READS; n++) {
      const d = await ctx.api.get(`${base}/commands`, { limit: PAGE, before: nextCmds });
      if (!ctx.alive()) return;
      d.items.forEach(keep);
      nextCmds = d.next || null;
    }
    histShown += PAGE;
    paintHistory();
  }) }, 'Show older');
  const logBox = h('ol', { class: 'ct-log' });
  const logMore = h('button', { class: 'btn btn--sm', type: 'button', hidden: true, onclick: () => more(logMore, async () => {
    if (nextLog && entries.size < logShown + PAGE) {
      const d = await ctx.api.get(`${base}/control/pi-log`, { limit: PAGE, ...nextLog });
      keepLog(d);
      nextLog = d.next || null;
    }
    logShown += PAGE;
    paintLog();
  }) }, 'Show older');
  const notRead = (what) => h('li', { class: 'ct-none' }, `${what} could not be read. `, h('button', { class: 'btn btn--sm', type: 'button', onclick: (e) => more(e.currentTarget, rereadLists) }, 'Try again'));
  async function more(b, load) {
    if (b.getAttribute('aria-disabled') === 'true') return;
    b.setAttribute('aria-disabled', 'true');
    try { await load(); } catch (e) { if (e?.name !== 'AbortError') flash('The older entries could not be read. Try again.', { kind: 'error' }); } finally { b.removeAttribute('aria-disabled'); }
  }

  const seconds = (ms) => (ms == null ? null : `${(ms / 1000).toFixed(1)} s`);
  const entryEl = (ms, what, sub, result, tone, extras) => h('li', { class: 'ct-entry' },
    h('time', { class: 'ct-when' }, dateTime(ms, tz)),
    h('div', { class: 'ct-what' }, h('span', null, what), sub ? h('span', { class: 'ct-sub' }, sub) : null),
    h('div', { class: 'ct-result', dataset: { tone } }, h('span', null, result), extras));

  function paintHistory() {
    const rows = [...cmds.values()].filter((c) => !c.id.startsWith('local-') && c.verb).sort((a, b) => (a.id < b.id ? 1 : -1));
    const t = now();
    redraw(histBox, rows.length ? rows.slice(0, histShown).map((c) => {
      const r = cc.resultWords(c, t);
      const sub = [C.role === 'admin' ? cc.actorText(c) : null, r.how, c.took_ms != null && c.status === 'done' ? `took ${seconds(c.took_ms)}` : null].filter(Boolean).join(' · ');
      return entryEl(c.sent_ms, cc.commandName(c.verb, c.args, words()), sub, r.text, r.tone, [
        C.role === 'admin' && c.in_pi_log === false ? tag('Not in the Sentry USB’s log', 'warm') : null,
        c.conflict ? tag('A second, different answer came', 'warm') : null]);
    }) : !histRead ? notRead('What was sent') : h('li', { class: 'ct-none' }, C.role === 'admin' ? 'No command was sent to this car yet.' : 'You have not sent this car a command yet.'));
    histMore.hidden = !nextCmds && rows.length <= histShown;
    // a car that was never set up has no history to show, and nothing to protect yet
    if (logs) logs.hidden = !rows.length && !entries.size && C.control === 'unpaired';
    if (safePanel) safePanel.hidden = C.control === 'unpaired';
  }
  const FLAGS = { not_in_history: ['Not in Sentry Mate’s history', 'warm'], gap: ['Entries were changed or are missing here', 'warm'], new_log: ['The Sentry USB started a new log here', 'plain'] };
  function paintLog() {
    if (!logPanel) return;
    const rows = [...entries.values()].sort((a, b) => b.segment - a.segment || b.n - a.n);
    // a gap stands between the entries around it: what it names is mostly not held here, so no entry is marked for it
    const marked = new Set(rows.filter((e) => e.flags?.some((x) => x !== 'not_in_history')).map(entryKey));
    const at = (g) => rows.findIndex((e) => e.segment < g.seg || (e.segment === g.seg && e.n < g.from_n));
    const lines = rows.map((e, i) => ({ i, el: () => {
      // (the log has no args: those of the command in the list beside it, where that was read)
      const r = cc.piLogText({ ...e, args: cmds.get(e.id)?.args }, words(), cmds.get(e.id) || null);
      return entryEl(e.at_ms, r.what, null, r.result, r.tone, (e.flags || []).map((x) => tag(...(FLAGS[x] || [x, 'warm']))));
    } }));
    for (const g of gaps) {
      if ([...marked].some((k) => { const [s, n] = k.split('/').map(Number); return s === g.seg && n >= g.from_n && n <= g.to_n; })) continue;
      const i = at(g);
      if (i < 0 && nextLog) continue;   // (further back than what was read)
      const n = g.to_n - g.from_n + 1, some = n === 1 ? 'An entry' : `${n.toLocaleString('en-US')} entries`;
      lines.push({ i: (i < 0 ? rows.length : i) - 0.5, el: () => h('li', { class: 'ct-gap', dataset: { kind: g.kind } }, g.kind === 'rotated' ? `${some} before this ${n === 1 ? 'was' : 'were'} cleared by the Sentry USB to make room.`
        : g.kind === 'new_log' ? 'The Sentry USB started a new log here.' : tag(`${some} ${n === 1 ? 'was' : 'were'} changed or ${n === 1 ? 'is' : 'are'} missing here`, 'warm')) });
    }
    redraw(logBox, lines.length ? lines.sort((a, b) => a.i - b.i).slice(0, logShown).map((x) => x.el()) : !logRead ? notRead('The Sentry USB’s log') : h('li', { class: 'ct-none' }, 'Nothing was read from the Sentry USB’s log yet.'));
    logMore.hidden = !nextLog && lines.length <= logShown;
  }

  /* ---------------------------------------------------------------- how it is protected */
  const safeBox = h('div', { class: 'ct-safe' });
  function paintSafe() {
    const s = cc.stepsText(C);
    redraw(safeBox, h('p', null, s.line),
      s.risks.length ? h('ul', { class: 'ct-risks' }, s.risks.map((x) => h('li', null, x))) : null,
      s.none ? null : h('p', null, admin ? ['Change it for yourself in ', h('a', { class: 'link', href: stepsHref }, 'Car commands'), ', or for everyone in ', h('a', { class: 'link', href: settingsHref }, 'Car control'), '.']
        : ['You can ask for more of yourself in ', h('a', { class: 'link', href: stepsHref }, 'Car commands'), '.']),
      h('p', null, cc.KILL_TEXT));
  }

  /* ---------------------------------------------------------------- the page */
  const viewer = C.role === 'viewer';
  const logPanel = viewer ? null : panel({ title: 'On the Sentry USB', icon: 'chip', cls: 'ct-panel' }, note(admin ? 'What the Sentry USB in the car wrote down itself. Entries that do not match Recent commands are marked.' : 'What the Sentry USB in the car wrote down about your commands.'), logBox, h('div', { class: 'ct-foot' }, logMore));
  const safePanel = viewer ? null : panel({ title: 'How this is protected', icon: 'lock', cls: 'ct-panel' }, safeBox);
  let logs = null;
  const root = h('div', { class: 'ct-page' },
    head(cc.purposeText(C)),
    h('div', { class: 'ct-top' }, chipBox, wakeSlot),
    bannerSaid, bannerBox, grid, schedLine, offNote, unsaidNote,
    viewer ? null : logs = h('div', { class: 'ct-grid ct-logs' },
      h('div', { class: 'ct-col' }, panel({ title: 'Recent commands', icon: 'clock', cls: 'ct-panel' }, histBox, h('div', { class: 'ct-foot' }, histMore))),
      h('div', { class: 'ct-col' }, logPanel)),
    safePanel);
  purpose = [...root.querySelectorAll('.ct-head *')].find((x) => !x.childElementCount && x.textContent === cc.purposeText(C)) || null;

  function paintAll() { buildSections(); paint(); paintHistory(); paintLog(); paintSafe(); }
  paintAll();
  replace(ctx.view, root);
  // (what was heard last of the account's rights is drawn already)
  refreshAccess().then((changed) => { if (changed && ctx.alive()) buildSections(), paint(); });

  /* ---------------------------------------------------------------- keeping it right */
  function takeControl(d) {
    if (!d || !ctx.alive()) return;
    const was = lost;
    heardFrom();
    C = cc.readControl(d, now());
    readAt = Date.now();
    buildSections(); paint(); paintHistory(); paintLog(); paintSafe();
    // (this server is back, or a press is still without an answer: the lists say what became of it)
    if (was != null || [...missing.keys()].some((x) => problems.get(x)?.tone === 'danger')) rereadLists();
    // one under way that this page never heard of (sent elsewhere, or its answer was lost)
    for (const x of C.pending) if (!cmds.has(x) && !asked.has(x)) askFor(x);
  }
  const askFor = (x) => { asked.set(x, Date.now()); ctx.api.get(`${base}/commands/${enc(x)}`, null, { fresh: true }).then((d) => { if (ctx.alive()) moved(d); }, () => {}); };
  let gone = false;
  const reread = () => ctx.api.get(`${base}/control`, null, { fresh: true }).then(takeControl, (e) => {
    if (!ctx.alive() || gone || e?.name === 'AbortError') return;
    // the permission went while the page was open: say so instead of buttons that no longer work, and in the menu too
    if (e?.status === 404) { gone = true; noPermission(true); refreshAccess({ fresh: true }); return; }
    notHeard(e);
    paint();
  });
  const rereadLists = async () => {
    const asOf = now();
    const [a, b] = await Promise.all([ctx.api.get(`${base}/commands`, { limit: PAGE }, { fresh: true }).catch(() => null),
      viewer ? null : ctx.api.get(`${base}/control/pi-log`, { limit: PAGE }, { fresh: true }).catch(() => null)]);
    if (!ctx.alive() || gone) return;
    // (the first, or more came than one read holds)
    if (a && (!histRead || (a.items.length && !a.items.some((x) => cmds.has(x.id))))) nextCmds = a.next || null;
    histRead ||= !!a; logRead ||= !!b;
    for (const x of a?.items || []) place(keep(x));
    claim();
    // a press without an answer that the list does not have: it did not arrive
    if (a) for (const [slot, m] of missing) if (m.at_ms < asOf && problems.get(slot)?.tone === 'danger') problems.set(slot, { text: cc.NOT_IN_LIST, at_ms: m.at_ms, tone: 'warm', until_ms: null, err: null });
    if (b?.items.length && !b.items.some((e) => entries.has(entryKey(e)))) { entries.clear(); nextLog = b.next; }   // (the first, or more came than one read holds)
    keepLog(b);
    paint(); paintHistory(); paintLog();
  };
  // several events at once (a final, its confirmation, the link) make one read
  let soon = 0, wantLists = false;
  function readSoon(ms, lists = false) {
    wantLists ||= lists;
    if (soon) return;
    soon = setTimeout(() => { soon = 0; const l = wantLists; wantLists = false; if (ctx.alive()) { reread(); if (l) rereadLists(); } }, ms);
  }
  ctx.onCleanup(() => clearTimeout(soon));

  /** The Sentry USB wants a car code, or had a wrong one: ask for it again, with the rest as it was. */
  function askCode(c) {
    const mine = sentHere.get(c?.id);
    if (!mine || mine.asked || dialogOpen || (c.code !== 'car_code_needed' && c.code !== 'car_code_wrong') || shownIn.get(slotFor(mine.row, mine.action)) !== c.id) return;
    mine.asked = true;
    C.steps.car_code = true;
    if (!C.steps.slot) { question(mine.row, mine.action); return; }
    ask(mine.row, mine.action, { message: c.code === 'car_code_wrong' ? 'The car code was wrong. Wait for a new one in the app, then type it.' : 'The Sentry USB now asks for the car code as well.' });
  }

  /** A command moved on: an event, or a read of it. */
  function moved(d) {
    const was = cmds.get(d.id)?.status;
    const c = keep(d);
    if (!c.verb) { readSoon(300, true); return; }
    claim();
    if (was === undefined) place(c);
    if (!cc.inFlight(c, now()) && was !== c.status) {
      readSoon(400, true);
    } else if (d.confirm || d.relock_failed) readSoon(400, true);
    paint(); paintHistory();
  }
  /** The link to the Sentry USB, as a `carlink` event said it at `at_ms`. */
  function linked(d, at_ms) {
    heardFrom();
    C = cc.withLink(C, d, at_ms);
    paint(); paintSafe();
  }
  // from here on an event is taken as it comes (the link's by follow() below), after those that came while the page loaded
  hear = (type, d) => {
    if (type === 'command' && d.id) moved(d);
    else if (type === 'now' && d.now) { live = cc.mergeNow(live || {}, d.now); paint(); }
  };
  for (const { type, d, at_ms } of early) { if (type === 'carlink') linked(d, at_ms); else hear(type, d); }
  // the events of a gap never come: the lists say what they said
  streamSaid = (s) => {
    if (!ctx.alive() || gone) return;
    if (s.state === 'reconnecting' && opened) { reread(); return; }   // (it may be this server that is gone)
    if (s.state !== 'open') return;
    if (opened) reread();   // (the first time follow() reads it)
    rereadLists();
    opened = true;
  };
  // (a `carlink` event says less than /control does)
  if ((gap && opened) || early.some((x) => x.type === 'carlink')) reread();
  if (gap && opened) rereadLists();
  early.length = 0;

  follow(ctx.api, {
    type: 'carlink', match: (d) => d?.car === car.id, load: () => ctx.api.get(`${base}/control`, null, { fresh: true }), initial: raw, pollMs: 10000, onError: (e) => { if (ctx.alive() && !gone) { notHeard(e); paint(); } },
    onValue: (d, how) => {
      if (gone) return;
      if (how !== 'event') { takeControl(d); return; }
      linked(d, now());
      readSoon(Math.max(300, LINK_MS - (Date.now() - readAt)));
    },
  });

  ctx.every(1000, () => {
    if (gone) return;
    paint();
    // (here and not where its end is heard: that can come before the answer to the press, or in a list)
    askCode([...cmds.values()].find((c) => sentHere.has(c.id) && !sentHere.get(c.id).asked && /^car_code_(needed|wrong)$/.test(c.code || '') && shownIn.get(slotFor(sentHere.get(c.id).row, sentHere.get(c.id).action)) === c.id));
    const t = Date.now();
    if (t - readAt > (lost == null ? READ_MS : LOST_MS)) { readAt = t; reread(); }
    if (t - loggedAt > LOGGED_MS && live?.received_ms !== loggedOf && document.visibilityState === 'visible') readLogged();
    for (const c of cmds.values()) {
      if (c.id.startsWith('local-') || !cc.inFlight(c, now()) || t - (asked.get(c.id) ?? (asked.set(c.id, t), t)) < ASK_MS) continue;
      askFor(c.id);
    }
  });
  ctx.ready();

  // last, and nothing waits for it: no answer, or a server that can't read the logs now, leaves the rows as they are
  let loggedAt = 0, loggedOf = 0;   // (when it was read, and the newest log the Overview knew then)
  function readLogged() {
    const of = live?.received_ms;
    loggedAt = Date.now();
    ctx.api.get(`${base}/control/last-known`, null, { fresh: true }).then((d) => {
      if (!ctx.alive() || gone) return;
      logged = d; loggedOf = of; loggedOnce = true;
      buildSections(); paint();
    }, () => { loggedAt += LOGGED_AGAIN_MS - LOGGED_MS; });
  }
  readLogged();
}
