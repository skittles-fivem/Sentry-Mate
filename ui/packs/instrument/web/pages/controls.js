// Controls (/cars/{car}/controls): the car's commands, sent through the Sentry USB in it (docs/car-control.md, H).
//
// From the top: the line of status labels and the banners (why buttons are off now), one panel for each group of
// commands the account may use (the ones the Sentry USB does not know, or an admin did not allow, are left out; the
// rarely used ones are under More; what the car surely lacks is not there either), what was sent (GET
// /cars/{car}/commands), the Sentry USB's own log of it (GET .../control/pi-log), and how all of it is protected. Every
// value says where it comes from and how old it is: the Sentry USB's, the Overview's (GET .../now), or the last one in
// the car's logs (GET .../control/last-known, read once the page shows). A value that none of them said is left out, and
// one line under the panels says so.
//
// The rules and the words are shared/carcommands.js; this module draws them and sends. A command goes out with one
// click (tier 0), after a question (tier 1), or after a question with the steps that are on for the account (tier 2).
// Its progress shows in the row it was pressed in: `command` events move it on; while one is under way it is also read
// every few seconds, so a lost event leaves nothing waiting. `carlink` events and a read every 30 seconds keep the
// state; `now` events bring the car's live values. Elements are built once and changed in place: nothing jumps.

import { h, replace, redraw } from '../shared/dom.js';
import { follow, setText } from '../shared/live.js';
import { getUnits } from '../shared/units.js';
import * as state from '../shared/state.js';
import * as cc from '../shared/carcommands.js';
import { inMenu, refreshAccess } from '../core/control-access.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, panelLink, tag, note } from '../core/page.js';
import { emptyState, errorState, statePanel } from '../core/states.js';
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
const ASK_MS = 5000;       // a command under way is asked for this often, beside its events
const LOGGED_MS = 5 * 60000; // what the car's logs said last is read again at most this often, and only after a newer log
const LOGGED_AGAIN_MS = 30000; // and after a read that failed (the server was busy)
const PAGE = 20;           // rows of a history at a time
const DONE_MS = 10 * 60000; // what worked is said under its button for this long; what did not stays, with its time
const fahrenheit = () => getUnits().temperature === 'f';
const words = () => ({ fahrenheit: fahrenheit() });
/** A key for one press of a button: a retry sends the same one (cc.commandSender), so the car never gets it twice. */
const newKey = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (x) => x.toString(16).padStart(2, '0')).join('');

export async function mount(ctx) {
  const { car, tz, admin } = ctx;
  const base = `cars/${enc(car.id)}`;
  const now = () => ctx.api.now();
  const settingsHref = `/settings/car-control?car=${enc(car.id)}`;
  const stepsHref = '/settings/server#car-commands';

  let raw, history, log = null, live = null;
  try {
    [raw, history] = await Promise.all([
      ctx.api.get(`${base}/control`, null, { fresh: true }),
      ctx.api.get(`${base}/commands`, { limit: PAGE }, { fresh: true }),
    ]);
    [log, live] = await Promise.all([
      raw.role === 'viewer' ? null : ctx.api.get(`${base}/control/pi-log`, { limit: PAGE }, { fresh: true }).catch(() => null),
      ctx.api.get(`${base}/now`).catch(() => null),
    ]);
  } catch (e) {
    if (!ctx.alive() || e?.name === 'AbortError') return;
    if (e.status !== 404) throw e;
    replace(ctx.view, pageHead({ eyebrow: car.name, title: 'Controls' }), statePanel(emptyState({
      icon: 'lock', title: 'You can’t control this car', text: admin ? 'This server has no controls for it.' : 'An admin has not given your account permission for this car. Ask them if you need it.',
    })));
    ctx.ready();
    return;
  }
  if (!ctx.alive()) return;

  /* ---------------------------------------------------------------- what the page knows */
  let C = cc.readControl(raw, now());
  let readAt = Date.now();
  const cmds = new Map();      // id -> command (shared/carcommands.js readCommand), of the history and sent here
  const shownIn = new Map();   // row id -> the id of the command whose progress it shows
  const sentHere = new Map();  // command id -> { action, row, code: a car code went with it }
  const path = `${base}/commands`;
  const sender = cc.commandSender({ post: (...a) => ctx.api.post(...a), newKey, now, tries: 3, waitMs: 1000, alive: ctx.alive });
  const missing = new Map();   // row id -> a press that got no answer: { verb, args, at_ms, before: the ids known then, action, row, code }
  const asked = new Map();     // command id -> when it was last read
  let older = !!history?.more;
  // the Sentry USB's log: its entries by segment and number (a new segment at each pairing), and where to read on
  const entries = new Map(), entryKey = (e) => `${e.segment}/${e.n}`;
  let nextLog = log?.next || null, gaps = log?.gaps || [];
  const keepLog = (d) => { for (const e of d?.items || []) entries.set(entryKey(e), e); if (d?.gaps) gaps = d.gaps; };
  keepLog(log);

  let logged = null;           // GET control/last-known: read after the page shows, it may take a moment
  const values = () => cc.freshest(cc.freshest(C.state, cc.nowValues(live)), cc.loggedValues(logged));
  function keep(d) {
    const c = cc.readCommand(d, cmds.get(d.id) || null);
    c.group ??= cc.actionOf(C.verbs, c.verb, c.args)?.group ?? null;
    cmds.set(c.id, c);
    return c;
  }
  /** One under way that was not sent from this page shows in its row too, unless another one is under way there. */
  function place(c) {
    if (!c.verb || !cc.inFlight(c, now())) return;
    const r = cc.rowOf(c.verb, c.args), there = cmds.get(shownIn.get(r));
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
  const problems = new Map();  // row id -> why the server did not take the last press: { text, at_ms }
  for (const d of history?.items || []) { const c = keep(d); if (!shownIn.has(cc.rowOf(c.verb, c.args))) place(c); }

  /* ---------------------------------------------------------------- the top: labels and banners */
  const chipBox = h('div', { class: 'ct-chips', role: 'group', 'aria-label': 'State of the link to the car' });
  // (what is read out loud is said once, when the banners are others: an age that counts up is only looked at)
  const bannerBox = h('div', { class: 'ct-banners' }), bannerSaid = h('p', { class: 'sr-only', role: 'status' });
  const wakeRow = { id: 'wake', label: 'Wake', actions: [{ verb: 'wake', label: 'Wake the car', args: {} }] };
  const wakeSlot = h('div', { class: 'ct-wake' });

  function paintChips(v, t) {
    const list = cc.chips(C, v, t);
    const have = [...chipBox.children];
    if (have.map((x) => x.dataset.chip).join() !== list.map((x) => x.id).join()) {
      replace(chipBox, list.map((x) => h('div', { class: 'ct-chip', dataset: { chip: x.id, tone: x.tone } },
        h('span', { class: 'ct-chip-label' }, x.label), h('span', { class: 'ct-chip-text' }, x.text))));
      return;
    }
    list.forEach((x, i) => { if (have[i].dataset.tone !== x.tone) have[i].dataset.tone = x.tone; setText(have[i].lastChild, x.text); });
  }

  const acknowledge = async (e) => {
    const b = e.currentTarget;
    if (b.getAttribute('aria-disabled') === 'true') return;
    b.setAttribute('aria-disabled', 'true');
    try { await ctx.api.post(`${base}/control/acknowledge`, {}); await Promise.all([reread(), loadNotices()]); } catch (err) { flash(cc.refusal(err), { kind: 'error' }); } finally { b.removeAttribute('aria-disabled'); }
  };
  function paintBanners(list) {
    const have = [...bannerBox.children];
    const key = (x) => `${x.code}|${x.tone}|${x.ack}|${!!x.link}`;
    if (have.map((x) => x.dataset.key).join() !== list.map(key).join()) {
      replace(bannerBox, list.map((x) => h('div', { class: 'ct-banner', dataset: { code: x.code, key: key(x), tone: x.tone } },
        icon(x.tone === 'danger' ? 'warn' : 'info'),
        h('div', { class: 'ct-banner-text' }, h('b', null, x.title), h('span', null, x.text), x.age ? h('span', { class: 'ct-banner-age' }, x.age) : null),
        x.ack ? h('button', { class: 'btn btn--sm', type: 'button', onclick: acknowledge }, 'I have checked it') : null,
        x.link && admin ? h('a', { class: 'btn btn--sm', href: settingsHref }, 'Car control settings') : null)));
      bannerSaid.textContent = list.map((x) => `${x.title}. ${x.text}`).join(' ');
      return;
    }
    list.forEach((x, i) => { const t = have[i].querySelector('.ct-banner-text').children; setText(t[0], x.title); setText(t[1], x.text); if (t[2]) setText(t[2], x.age || ''); });
  }

  /* ---------------------------------------------------------------- the rows */
  // what one row draws: { row, value, source, state, buttons: [{ el, action() }], follow(value): the control takes the car's value }
  let parts = [];
  let drawn = '';
  let bare = false;            // no section: the car's state alone stands there

  /** Draw the sections again: at the start, and when what the account may use, or what the car is known to have, changed. */
  function buildSections() {
    const sections = cc.sectionsFor(C.verbs, cc.equipmentOf(car, logged?.fitted));
    bare = !sections.length;
    const key = JSON.stringify([C.verbs, C.role, C.off_groups, inMenu(SCHEDULES, car.id), bare ? nowRows().map(([k]) => k) : sections.map((s) => s.rows.map((r) => [r.id, r.seats]))]);
    if (key === drawn) return;
    drawn = key;
    const kept = whatIsThere();
    parts = [];
    const wake = cc.actionOf(C.verbs, 'wake');
    replace(wakeSlot, wake ? rowOf(wakeRow) : null);
    const cols = [[], []];
    // the two columns as planned; with few groups, shared out one by one
    const lopsided = sections.length > 1 && [0, 1].some((n) => !sections.some((s) => s.col === n));
    sections.forEach((s, i) => cols[lopsided ? i % 2 : s.col].push(sectionEl(s)));
    replace(grid, sections.length ? cols.filter((c) => c.length).map((c) => h('div', { class: 'ct-col' }, c)) : carNow());
    // without the climate commands the way to the schedules stands on its own under the panels
    replace(schedLine, sections.some((s) => s.id === 'climate') ? null : schedulesLink());
    grid.classList.toggle('is-one', cols.some((c) => !c.length));
    offNote.hidden = !C.off_groups.length;
    offNote.textContent = `Turned off on the Sentry USB, so not shown: ${C.off_groups.map((g) => GROUP_NAMES[g] || g).join(', ')}. Turn them on at the Sentry USB itself.`;
    kept();
  }

  /** What a person did to the sections: what is open, chosen or typed, and where the focus is. Gives back what puts it there again. */
  function whatIsThere() {
    const open = [...grid.querySelectorAll('details.ct-more[open]')].map((d) => d.closest('.ct-panel').id);
    const typed = new Map(parts.map((p) => [p.row.id, p.typed?.()]).filter(([, v]) => v != null));
    const at = [wakeSlot, grid].some((x) => x.contains(document.activeElement)) ? document.activeElement : null;
    const row = at?.closest('[data-row]')?.dataset.row, panelId = at?.closest('.ct-panel')?.id, name = at?.textContent;
    return () => {
      for (const x of open) { const d = document.getElementById(x)?.querySelector('details.ct-more'); if (d) d.open = true; }
      for (const p of parts) if (typed.has(p.row.id)) p.put?.(typed.get(p.row.id));
      if (!at || at.isConnected) return;
      const el = row ? [wakeSlot, grid].flatMap((x) => [...x.querySelectorAll(`[data-row="${row}"] ${at.localName}`)]).find((x) => at.localName !== 'button' || x.textContent === name)
        : at.localName === 'summary' ? document.getElementById(panelId)?.querySelector('summary') : null;
      el?.focus({ preventScroll: true });
    };
  }

  function sectionEl(s) {
    const main = s.rows.filter((r) => !r.more && !r.apart), more = s.rows.filter((r) => r.more), apart = s.rows.filter((r) => r.apart);
    // why its buttons are off now, beside the title: nothing under it moves when it comes and goes
    const why = h('span', { class: 'ct-why', id: `ct-${s.id}-why` });
    const rowEl = (r) => rowOf(r, why);
    return panel({ title: s.title, icon: s.icon, cls: `ct-panel ct-panel--${s.id}`, id: `ct-${s.id}`, side: why },
      main.length ? h('div', { class: 'ct-rows' }, main.map(rowEl)) : null,
      more.length ? h('details', { class: 'ct-more' }, h('summary', null, icon('chev-r', 'ico--sm'), main.length || apart.length ? `More (${more.length})` : `Show ${more.length === 1 ? 'it' : `all ${more.length}`}`),
        h('div', { class: 'ct-rows' }, more.map(rowEl))) : null,
      // what opens the car stands apart, at the far end (H.2)
      apart.length ? h('div', { class: 'ct-rows ct-apart' }, apart.map(rowEl)) : null,
      s.id === 'climate' ? h('div', { class: 'ct-foot' }, schedulesLink()) : null);
  }

  /** The way to the car's schedules, where the menu has it too. */
  const SCHEDULES = { needs: 'schedules' };
  const schedulesLink = () => (!inMenu(SCHEDULES, car.id) ? null : panelLink(state.linkTo('schedules', { car: car.id }), 'Schedules and battery warm-up'));

  /** For a person who may only look, or while nothing can be sent: the car's state alone. */
  const NOW_ROWS = [['locked', 'Locks'], ['doors_open', 'Doors'], ['sentry_on', 'Sentry Mode'], ['hvac_on', 'Climate'], ['windows_open', 'Windows'], ['frunk_open', 'Frunk'], ['trunk_open', 'Trunk'], ['charge_port_open', 'Charge port'], ['charging', 'Charging'], ['limit_pct', 'Charge limit']];
  const nowRows = () => { const v = values(); return NOW_ROWS.filter(([k]) => v[k] && cc.valueText(k, v[k].value, words()) != null); };
  function carNow() {
    const rows = nowRows();
    return h('div', { class: 'ct-col ct-col--wide' }, panel({ title: 'The car now', icon: 'car', cls: 'ct-panel' },
      rows.length ? h('div', { class: 'ct-rows ct-rows--now' }, rows.map(([k, label]) => rowOf({ id: `now-${k}`, label, value: k, actions: [] })))
        : h('p', { class: 'note' }, 'Nothing is known about the car yet. Its state shows here once its logs or the Sentry USB in it have said it.')));
  }

  /** A row. why: where its section says why its buttons are off. */
  function rowOf(row, why = null) {
    // (typed(): what a person chose and did not send yet, or null; put(v): that again, in a row drawn anew)
    const p = { row, buttons: [], follow: null, typed: null, put: null, why };
    p.value = row.value ? h('span', { class: 'ct-val' }) : null;
    p.source = row.value ? h('span', { class: 'ct-src' }) : null;
    p.state = h('p', { class: 'ct-state', role: 'status', hidden: true });
    parts.push(p);
    const control = row.kind === 'range' ? rangeEl(p) : row.kind === 'choice' ? choiceEl(p) : row.kind === 'seat' ? seatEl(p)
      : h('div', { class: 'ct-acts' }, row.actions.map((a) => button(p, a.label, () => a, a)));
    return h('div', { class: ['ct-row', row.kind && `ct-row--${row.kind}`], role: 'group', 'aria-label': row.label, dataset: { row: row.id } },
      h('div', { class: 'ct-text' },
        h('span', { class: 'ct-label' }, row.label), p.value,
        row.hint ? h('span', { class: 'ct-hint' }, row.hint) : null, p.source),
      control, p.state);
  }

  /** A button of a row. `what()`: { verb, args, fields? } as it stands when pressed. */
  function button(p, label, what, { danger = false } = {}) {
    // (off by aria-disabled: a button that is disabled loses the focus, and nobody reads why)
    const el = h('button', { class: ['btn', danger && 'btn--danger ct-danger'], type: 'button', onclick: () => { if (el.getAttribute('aria-disabled') !== 'true') press(p.row, what()); } }, label);
    p.buttons.push({ el, what });
    return el;
  }

  function rangeEl(p) {
    const { row } = p;
    const R = { temp: { min: 150, max: 280, step: 5, at: 210, show: (v) => cc.valueText('set_dc', v, words()) }, pct: { min: 50, max: 100, step: 1, at: 80, show: (v) => `${v}%` },
      amps: { min: 1, max: C.amps_max || 48, step: 1, at: 16, show: (v) => `${v} A` }, mph: { min: 50, max: 120, step: 1, at: 85, show: (v) => `${v} mph` }, volume: { min: 0, max: 110, step: 5, at: 30, show: (v) => (v / 10).toFixed(1) } }[row.unit];
    const input = h('input', { type: 'range', class: 'ct-range', min: R.min, max: R.max, step: R.step, value: R.at, 'aria-label': row.label });
    const out = h('output', { class: 'ct-out' }, R.show(R.at));
    let touched = false;
    const read = () => Number(input.value);
    const show = () => { setText(out, R.show(read())); input.setAttribute('aria-valuetext', R.show(read())); };
    show();
    input.addEventListener('input', () => { touched = true; show(); });
    // the slider stands at the car's own value until a person moves it
    p.typed = () => (touched ? read() : null);
    p.put = (v) => { touched = true; input.value = v; show(); };
    p.follow = (v) => { if (!touched && v != null && Number(v) !== read() && document.activeElement !== input) { input.value = v; show(); } };
    p.sent = () => { touched = false; };
    return h('div', { class: 'ct-acts ct-acts--range' }, input, out, button(p, 'Set', () => ({ verb: row.verb, args: cc.argsOf(row, read()) })));
  }

  function choiceEl(p) {
    const { row } = p;
    const sel = h('select', { class: 'select', 'aria-label': row.label }, row.options.map(([v, l]) => h('option', { value: v }, l)));
    let touched = false;
    sel.addEventListener('change', () => { touched = true; });
    p.typed = () => (touched ? sel.value : null);
    p.put = (v) => { if (row.options.some(([x]) => x === v)) { touched = true; sel.value = v; } };
    p.follow = (v) => { if (!touched && v != null && sel.value !== v && document.activeElement !== sel && row.options.some(([x]) => x === v)) sel.value = v; };
    p.sent = () => { touched = false; };
    return h('div', { class: 'ct-acts' }, sel, button(p, 'Set', () => ({ verb: row.verb, args: cc.argsOf(row, sel.value) })));
  }

  function seatEl(p) {
    const { row } = p;
    const sel = h('select', { class: 'select', 'aria-label': `${row.label}: which one` }, row.seats.map(([v, l]) => h('option', { value: v }, l)));
    const verbOf = (v) => (row.arg2 ? v : row.verb);
    p.typed = () => sel.value;
    p.put = (v) => { if (row.seats.some(([x]) => x === v)) sel.value = v; };
    return h('div', { class: 'ct-acts' }, sel, h('div', { class: 'ct-levels', role: 'group', 'aria-label': row.label },
      row.levels.map(([v, l]) => button(p, l, () => ({ verb: verbOf(v), args: cc.argsOf(row, v, sel.value) })))));
  }

  /* ---------------------------------------------------------------- sending */
  let dialogOpen = false;

  function press(row, what) {
    const action = cc.actionOf(C.verbs, what.verb, what.args);
    if (!action || dialogOpen) return;
    if (action.tier > 0 || what.fields) ask(row, { ...action, fields: what.fields || null });
    else send(row, action).catch((e) => failed(row, action, e));
  }

  /** The question before a command, with the fields it needs and the steps that are on for this account. */
  function ask(row, action, { message = null } = {}) {
    const q = cc.confirmText(action, car.name, C, words());
    const own = (action.fields || []).map((f) => ({ f, el: field({
      label: f.label, name: f.name, type: f.type === 'select' ? 'select' : 'text', hint: f.hint || null, required: !f.optional, options: f.options || null, path: f.name,
      value: cc.fieldStart(f, action.args),
      attrs: f.type === 'pin' ? { inputmode: 'numeric', maxlength: '4', autocomplete: 'off' } : { maxlength: String(f.max || 400), autocomplete: 'off' },
    }) }));
    const by = (k) => (C.steps.by_admin.includes(k) ? ' An admin requires it.' : '');
    const digits = { inputmode: 'numeric', pattern: '[0-9]{6}', maxlength: '6', title: '6 digits' };
    const step = {
      password: field({ label: 'Your password', name: 'password', type: 'password', hint: `The one you sign in to Sentry Mate with.${by('password')}`, attrs: { autocomplete: 'current-password' } }),
      code: field({ label: 'Your 2FA code', name: 'code', type: 'text', hint: `6 digits from your authenticator app.${by('code')}`, attrs: { ...digits, autocomplete: 'one-time-code' } }),
      car_code: field({ label: 'Car code', name: 'car_code', type: 'text', hint: `6 digits from the app you set up with the Sentry USB in this car.${by('car_code')}`, attrs: { ...digits, autocomplete: 'off' } }),
    };
    const show = (on) => { for (const k of Object.keys(step)) { step[k].el.hidden = !on.includes(k); step[k].input.required = on.includes(k); } };
    let asked = action.tier >= 2 ? Object.keys(step).filter((k) => C.steps[k]) : [];
    show(asked);
    const close = () => f.el.closest('dialog')?.close();
    const f = form({
      fields: [...own.map((x) => x.el), ...Object.values(step)], submit: q.ok, cls: 'ct-ask',
      secondary: h('button', { class: 'btn', type: 'button', onclick: close }, 'Cancel'),
      onSubmit: async (v) => {
        const args = { ...action.args };
        for (const { f: x } of own) {
          const t = String(v[x.name] ?? '').trim();
          if (t !== '' || !x.optional) args[x.name] = x.number ? Number(t) : t;
        }
        const { args: right, errors } = cc.checkArgs(args);
        if (Object.keys(errors).length) { f.setErrors(errors); own.find((x) => errors[x.f.name])?.el.input.focus(); return; }
        const extra = {};
        if (asked.includes('password') || asked.includes('code')) extra.confirm = { ...(asked.includes('password') ? { password: v.password } : {}), ...(asked.includes('code') ? { code: v.code.trim() } : {}) };
        if (asked.includes('car_code')) extra.car_code = v.car_code.trim();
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
    if (q.danger) { ok.classList.remove('btn--primary'); ok.classList.add('btn--danger', 'ct-danger'); }
    if (message) f.setMessage(message);
    dialogOpen = true;
    openDialog({ title: q.title, body: [q.text ? h('p', { class: 'ct-ask-text' }, q.text) : null, f.el], actions: [], cls: 'ct-dialog' }).finally(() => { dialogOpen = false; });
    (own[0]?.el.input || step[asked[0]]?.input || (q.danger ? null : ok))?.focus();
  }

  /** Send a command and show it in its row. Throws what the server refused. */
  async function send(row, action, extra = {}) {
    const local = { ...cc.readCommand({ id: `local-${newKey()}`, verb: action.verb, args: action.args, tier: action.tier, status: 'sending' }), group: action.group };
    const what = { verb: action.verb, args: action.args }, code = !!extra.car_code;
    const press = { ...what, at_ms: now(), before: new Set(cmds.keys()), action, row, code };
    cmds.set(local.id, local);
    shownIn.set(row.id, local.id);
    problems.delete(row.id);
    missing.delete(row.id);
    paint();
    let d;
    try { d = await sender.send({ path, ...what, extra, about: cc.aboutOf(row) }); } catch (e) {
      // it may have arrived: the history is looked at for it
      if (cc.noAnswer(e)) missing.set(row.id, press);
      throw e;
    } finally {
      cmds.delete(local.id);
      if (shownIn.get(row.id) === local.id) shownIn.delete(row.id);
    }
    const known = cmds.get(d.id) || { ...local, id: d.id };
    const c = { ...cc.readCommand({ ...d, status: cmds.has(d.id) ? undefined : d.status }, known), group: action.group, asleep: values().asleep?.value === true };
    if (c.status === 'sending') c.status = 'queued';
    c.sent_ms ??= d.earlier_ms ?? now();
    // nothing was sent for this press: it is the answer of the one before it, which had arrived. Its row tells the rest
    if (d.earlier_ms != null || d.either) { c.again_ms = now(); askFor(c.id); }
    c.either = d.either;
    cmds.set(c.id, c);
    shownIn.set(row.id, c.id);
    sentHere.set(c.id, { action, row, code });
    parts.find((p) => p.row.id === row.id)?.sent?.();
    paint();
    paintHistory();
  }

  function failed(row, action, e) {
    if (e?.name === 'AbortError' || !ctx.alive()) return;
    problems.set(row.id, { text: cc.refusal(e, now()), at_ms: now() });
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
  const unsaidNote = h('p', { class: 'note ct-unsaid', hidden: true }, 'Some rows show no state: neither the car’s logs nor the Sentry USB has said it yet.');
  const schedLine = h('div', { class: 'ct-sched' });

  function paint() {
    if (!ctx.alive()) return;
    if (bare) buildSections();   // (it lists only what is known, and more may be by now)
    const t = now(), v = values();
    const list = cc.banners(C, v, t, { admin, formatTime: (ms) => time(ms, tz) });
    paintChips(v, t);
    paintBanners(list);
    const all = [...cmds.values()], whys = new Map();
    let unsaid = 0;
    for (const p of parts) {
      if (p.why && !whys.has(p.why)) whys.set(p.why, '');
      const { row } = p;
      if (row.value) {
        const x = v[row.value], text = x ? cc.valueText(row.value, x.value, words()) : null;
        setText(p.value, text ?? '');
        if (text == null) unsaid += 1;
        setText(p.source, text == null ? '' : `${cc.sourceText(x.source)} · ${x.at_ms == null ? 'age unknown' : `${cc.ageText(t - x.at_ms)} ago`}`);
        if (text != null) p.follow?.(x.value);
      }
      for (const b of p.buttons) {
        const what = b.what(), action = cc.actionOf(C.verbs, what.verb, what.args);
        const stop = cc.blockedBy(list, what.verb), held = !stop && action ? cc.heldBy(all, action, t, C.heard_ms) : null;
        const off = !!stop || !!held || !action;
        const why = stop ? stop.title : held ? (cc.inFlight(held, t) ? 'Wait until the command before it is done' : 'The last one got no answer: look at the car first') : '';
        if ((b.el.getAttribute('aria-disabled') === 'true') !== off) {
          if (off) b.el.setAttribute('aria-disabled', 'true'); else b.el.removeAttribute('aria-disabled');
          if (off && p.why) b.el.setAttribute('aria-describedby', p.why.id); else b.el.removeAttribute('aria-describedby');
        }
        if (b.el.title !== why) b.el.title = why;
        if (why && p.why && !whys.get(p.why)) whys.set(p.why, why);
      }
      const c = cmds.get(shownIn.get(row.id)), wrong = problems.get(row.id);
      let s = wrong ? { state: 'refused', tone: 'danger', text: wrong.text, busy: false }
        : c ? cc.progress(c, t, { asleep: c.asleep, fahrenheit: fahrenheit(), carCodeSent: !!sentHere.get(c.id)?.code }) : null;
      const ended = wrong ? wrong.at_ms : s && !s.busy ? c.final_ms ?? c.deadline_ms : null;
      if (s && ['ok', 'quiet'].includes(s.tone) && ended != null && t - Math.max(ended, c?.again_ms ?? 0) > DONE_MS) s = null;
      if (s && !wrong && c.either) s = { ...s, text: cc.eitherText(s.text) };
      else if (s && !wrong && c.again_ms != null) s = { ...s, tone: s.tone === 'ok' ? 'warm' : s.tone, text: cc.earlierText(time(c.sent_ms, tz), s.text, !s.busy && s.tone !== 'warm') };
      if (!s) { if (!p.state.hidden) { p.state.hidden = true; p.state.replaceChildren(); delete p.state.dataset.state; } continue; }
      if (p.state.dataset.state !== s.state || p.state.hidden) {
        p.state.hidden = false;
        p.state.dataset.state = s.state;
        p.state.dataset.tone = s.tone;
        replace(p.state, s.busy ? h('span', { class: 'ct-spin', 'aria-hidden': 'true' }) : icon({ ok: 'check', quiet: 'info', warm: 'warn', danger: 'x' }[s.tone] || 'info', 'ico--sm'), h('span', null, s.text), h('time', { class: 'ct-state-at' }));
      } else setText(p.state.children[1], s.text);
      // (a line that stays is of then, not of now)
      setText(p.state.lastChild, ended != null ? time(ended, tz) : '');
    }
    for (const [el, text] of whys) setText(el, text);
    if (unsaidNote.hidden !== !unsaid) unsaidNote.hidden = !unsaid;
  }

  /* ---------------------------------------------------------------- the two histories */
  const histBox = h('ol', { class: 'ct-log' });
  const histMore = h('button', { class: 'btn btn--sm', type: 'button', hidden: !older, onclick: () => more(histMore, async () => {
    const ids = [...cmds.keys()].filter((x) => !x.startsWith('local-')).sort();
    const d = await ctx.api.get(`${base}/commands`, { limit: PAGE, before: ids[0] });
    d.items.forEach(keep);
    older = !!d.more;
    paintHistory();
  }) }, 'Show older');
  const logBox = h('ol', { class: 'ct-log' });
  const logMore = h('button', { class: 'btn btn--sm', type: 'button', hidden: !nextLog, onclick: () => more(logMore, async () => {
    const d = await ctx.api.get(`${base}/control/pi-log`, { limit: PAGE, ...nextLog });
    keepLog(d);
    nextLog = d.next || null;
    paintLog();
  }) }, 'Show older');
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
    redraw(histBox, rows.length ? rows.map((c) => {
      const r = cc.resultWords(c, t);
      const sub = [C.role === 'admin' ? cc.actorText(c) : null, r.how, c.took_ms != null && c.status === 'done' ? `took ${seconds(c.took_ms)}` : null].filter(Boolean).join(' · ');
      return entryEl(c.sent_ms, cc.commandName(c.verb, c.args, words()), sub, r.text, r.tone, [
        C.role === 'admin' && c.in_pi_log === false ? tag('Not in the Sentry USB’s log', 'warm') : null,
        c.conflict ? tag('A second, different answer came', 'warm') : null]);
    }) : h('li', { class: 'ct-none' }, C.role === 'admin' ? 'No command was sent to this car yet.' : 'You have not sent this car a command yet.'));
    histMore.hidden = !older;
    // a car that was never set up has no history to show
    if (logs) logs.hidden = !rows.length && !entries.size && C.control === 'unpaired';
  }
  const FLAGS = { not_in_history: ['Not in Sentry Mate’s history', 'warm'], gap: ['Entries were changed or are missing here', 'warm'], new_log: ['The Sentry USB started a new log here', 'plain'] };
  const strangers = () => C.banners.find((x) => x.code === 'not_in_history') || null;
  function paintLog() {
    if (!logPanel) return;
    const rows = [...entries.values()].sort((a, b) => b.segment - a.segment || b.n - a.n);
    // a gap stands between the entries around it: what it names is mostly not held here, so no entry is marked for it
    const marked = new Set(rows.filter((e) => e.flags?.some((x) => x !== 'not_in_history')).map(entryKey));
    const at = (g) => rows.findIndex((e) => e.segment < g.seg || (e.segment === g.seg && e.n < g.from_n));
    const lines = rows.map((e, i) => ({ i, el: () => {
      // (the log has no args: those of the command in the list beside it, where that was read)
      const r = cc.piLogText({ ...e, args: cmds.get(e.id)?.args }, words());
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
    redraw(logBox, lines.length ? lines.sort((a, b) => a.i - b.i).map((x) => x.el()) : h('li', { class: 'ct-none' }, 'Nothing was read from the Sentry USB’s log yet.'));
    logMore.hidden = !nextLog;
    const s = strangers();
    if (strangeBox.hidden !== !s) strangeBox.hidden = !s;
    if (s) setText(strangeBox.firstChild.nextSibling, `The Sentry USB ran ${(s.ids?.length ?? 1) === 1 ? 'a command' : `${s.ids.length} commands`} that Sentry Mate did not send. If that was not this server before it was restored from a backup, unpair the Sentry USB and pair it again.`);
  }
  const strangeBox = h('div', { class: 'ct-banner', dataset: { tone: 'danger', code: 'not_in_history' }, hidden: true }, icon('warn'), h('div', { class: 'ct-banner-text' }),
    h('button', { class: 'btn btn--sm', type: 'button', onclick: acknowledge }, 'I have checked it'));

  /* ---------------------------------------------------------------- how it is protected */
  const safeBox = h('div', { class: 'ct-safe' });
  function paintSafe() {
    const s = cc.stepsText(C);
    redraw(safeBox, h('p', null, s.line),
      s.risks.length ? h('ul', { class: 'ct-risks' }, s.risks.map((x) => h('li', null, x))) : null,
      h('p', null, admin ? ['Change it for yourself in ', h('a', { class: 'link', href: stepsHref }, 'Car commands'), ', or for everyone in ', h('a', { class: 'link', href: settingsHref }, 'Car control'), '.']
        : ['You can ask for more of yourself in ', h('a', { class: 'link', href: stepsHref }, 'Car commands'), '.']),
      h('p', null, cc.KILL_TEXT));
  }

  /* ---------------------------------------------------------------- the page */
  const viewer = C.role === 'viewer';
  const logPanel = viewer ? null : panel({ title: 'On the Sentry USB', icon: 'chip', cls: 'ct-panel' }, note(admin ? 'What the Sentry USB in the car wrote down itself. Entries that do not match the list beside it are marked.' : 'What the Sentry USB in the car wrote down about your commands.'), strangeBox, logBox, h('div', { class: 'ct-foot' }, logMore));
  let logs = null;
  const root = h('div', { class: 'ct-page' },
    pageHead({ eyebrow: car.name, title: 'Controls', cls: 'ct-head', purpose: viewer ? 'What the car is doing now. Your account may look, but not send commands.' : 'Send a command to the car through the Sentry USB in it. Each button shows what became of it.' }),
    h('div', { class: 'ct-top' }, chipBox, wakeSlot),
    bannerSaid, bannerBox, grid, schedLine, offNote, unsaidNote,
    viewer ? null : logs = h('div', { class: 'ct-grid ct-logs' },
      h('div', { class: 'ct-col' }, panel({ title: 'Recent commands', icon: 'clock', cls: 'ct-panel' }, histBox, h('div', { class: 'ct-foot' }, histMore))),
      h('div', { class: 'ct-col' }, logPanel)),
    viewer ? null : panel({ title: 'How this is protected', icon: 'lock', cls: 'ct-panel' }, safeBox));

  function paintAll() { buildSections(); paint(); paintHistory(); paintLog(); paintSafe(); }
  paintAll();
  replace(ctx.view, root);
  // (what was heard last of the account's rights is drawn already)
  refreshAccess().then((changed) => { if (changed && ctx.alive()) buildSections(), paint(); });

  /* ---------------------------------------------------------------- keeping it right */
  function takeControl(d) {
    if (!d || !ctx.alive()) return;
    C = cc.readControl(d, now());
    readAt = Date.now();
    buildSections(); paint(); paintLog(); paintSafe();
    // one under way that this page never heard of (sent elsewhere, or its answer was lost)
    for (const x of C.pending) if (!cmds.has(x) && !asked.has(x)) askFor(x);
  }
  const askFor = (x) => { asked.set(x, Date.now()); ctx.api.get(`${base}/commands/${enc(x)}`, null, { fresh: true }).then((d) => { if (ctx.alive()) moved(d); }, () => {}); };
  let gone = false;
  const reread = () => ctx.api.get(`${base}/control`, null, { fresh: true }).then(takeControl, (e) => {
    // the permission went while the page was open: say so instead of buttons that no longer work
    if (e?.status === 404 && ctx.alive() && !gone) { gone = true; replace(ctx.view, pageHead({ eyebrow: car.name, title: 'Controls' }), statePanel(errorState(e, { retry: () => ctx.refresh?.() }))); }
  });
  const rereadLists = async () => {
    const [a, b] = await Promise.all([ctx.api.get(`${base}/commands`, { limit: PAGE }, { fresh: true }).catch(() => null),
      viewer ? null : ctx.api.get(`${base}/control/pi-log`, { limit: PAGE }, { fresh: true }).catch(() => null)]);
    if (!ctx.alive()) return;
    for (const x of a?.items || []) place(keep(x));
    claim();
    if (b?.items.length && entries.size && !b.items.some((e) => entries.has(entryKey(e)))) { entries.clear(); nextLog = b.next; }   // (more came than one read holds)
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
    if (!mine || mine.asked || dialogOpen || (c.code !== 'car_code_needed' && c.code !== 'car_code_wrong') || shownIn.get(mine.row.id) !== c.id) return;
    mine.asked = true;
    C.steps.car_code = true;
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
    } else if (d.confirm) readSoon(400, true);
    paint(); paintHistory();
  }
  let opened = false;
  ctx.api.events((ev) => { if (ctx.alive() && ev.type === 'command' && ev.data?.car === car.id && ev.data.id) moved(ev.data); }, { types: ['command'],
    // the events of a gap never come: the lists say what they said
    onStatus: (s) => { if (s.state !== 'open') return; if (opened && ctx.alive()) { reread(); rereadLists(); } opened = true; } });

  follow(ctx.api, {
    type: 'carlink', match: (d) => d?.car === car.id, load: () => ctx.api.get(`${base}/control`, null, { fresh: true }), initial: raw, pollMs: 10000,
    onValue: (d, how) => {
      if (how !== 'event') { takeControl(d); return; }
      C = cc.withLink(C, d, now());
      paint(); paintSafe();
      readSoon(Math.max(300, LINK_MS - (Date.now() - readAt)));
    },
  });
  ctx.events('now', (ev) => {
    if (ev.data?.car !== car.id || !ev.data.now) return;
    live = overlay(live || {}, ev.data.now);
    paint();
  });

  ctx.every(1000, () => {
    paint();
    // (here and not where its end is heard: that can come before the answer to the press, or in a list)
    askCode([...cmds.values()].find((c) => sentHere.has(c.id) && !sentHere.get(c.id).asked && /^car_code_(needed|wrong)$/.test(c.code || '') && shownIn.get(sentHere.get(c.id).row.id) === c.id));
    const t = Date.now();
    if (t - readAt > READ_MS) { readAt = t; reread(); }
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
      logged = d; loggedOf = of;
      buildSections(); paint();
    }, () => { loggedAt += LOGGED_AGAIN_MS - LOGGED_MS; });
  }
  readLogged();
}

/** The values an event carries put over the ones before (a `now` event leaves out what did not change). */
function overlay(a, b) {
  const out = { ...a };
  for (const [k, v] of Object.entries(b)) {
    const wrapped = v && typeof v === 'object' && 'at_ms' in v;
    out[k] = v && typeof v === 'object' && !Array.isArray(v) && !wrapped && a[k] && typeof a[k] === 'object' ? { ...a[k], ...v } : v;
  }
  return out;
}
