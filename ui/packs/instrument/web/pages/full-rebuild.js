// The full rebuild block (admin only; used by pages/settings-server.js for every car, and by pages/health.js for one
// car as its buttons alone, `bare`): what it does and does not touch, the button
// (Full rebuild, or Cancel while one runs) and a progress
// panel of fixed size: the bar, the eight lines of shared/fullrebuild.js (the last says why it runs, with a link to
// the change while release-notes links are allowed), three lines for problems and the recent rebuilds; beside the
// button, Start now, Tonight and Pause while one runs (Start again when its worker is gone). Built once and changed in place on every value (only the
// texts that changed are written), so nothing on the page moves while one runs. While there is no run to tell of, the
// State line and the recent rebuilds are all there is: a list of labels with nothing beside them says nothing.
// API: GET cars/{car}/full-rebuild or system/full-rebuild, then `job` events of kind full_rebuild (live events,
// polling only while the live stream is down: every POLL_MS while one runs, IDLE_POLL_MS otherwise); POST the
// same with the password asked again, PATCH system/full-rebuild { when } to start it now, put it off or pause it,
// DELETE system/full-rebuild to cancel; GET settings once (whether links to release notes are allowed).
// The run as a whole (cancelling it, Start now, Tonight, Pause, a rebuild of every car) is for an admin who sees every
// car (`ctx.me.cars` "all"); an admin of some cars starts their own car's alone, and while a run is under way is told
// why there is no button (the server would answer 403).

import { h, replace, setVars } from '../shared/dom.js';
import * as fr from '../shared/fullrebuild.js';
import { follow, jobOf, setText, setAttr } from '../shared/live.js';
import { icon } from '../core/icons.js';
import { flash } from '../core/flash.js';
import { confirmDialog } from '../core/dialog.js';
import { errorWords } from '../core/states.js';
import { tip } from '../core/tip.js';
import { askPassword } from './settings-server-move.js';

const enc = encodeURIComponent;
const ERRORS_SHOWN = 3;
// what the page says once a cancel was answered: a run asked to stop during a car's switch ends after it, and the cars
// switched before keep their new history
const cancelWords = (s) => (fr.cancelling(s)
  ? s.phase === 'switching' ? 'Cancelling the full rebuild: it stops once the car under way is switched. That car keeps its new history.'
    : 'Cancelling the full rebuild. Cars not switched yet keep their old history.'
  : s?.state === 'cancelled' && !(s.cars_done > 0) ? 'Full rebuild cancelled. The old history was kept.'
    : 'Full rebuild stopped. Cars already switched keep their new history; the others keep their old one.');
const TONE_BAR = { warn: 'bar--warm', error: 'bar--low', off: 'bar--muted' };

/**
 * fullRebuild(ctx, { car, carName, label, onStatus, onEnded }) -> { el, ready, status(), repaint() }.
 * car: the car ({ id, name }) for one car, null for every car. carName(id): a car's name in the lines.
 * label: the button's words while none runs (BUTTON or BUTTON_ALL by default).
 * onStatus(status) after every read; onEnded(status) once when a run seen running has ended.
 * brief: the explanation in one line with its two paragraphs behind an "i" (a page short of room), and the problems
 * and recent rebuilds a line each, an empty one taking no room (fr--brief).
 * bare: the buttons alone (the page says how far a run is in a line of its own).
 */
export function fullRebuild(ctx, { car = null, carName = (id) => id, label = null, onStatus = null, onEnded = null, brief = false, bare = false } = {}) {
  const start = label || (car ? fr.BUTTON : fr.BUTTON_ALL);
  const path = car ? `cars/${enc(car.id)}/full-rebuild` : 'system/full-rebuild';
  const every = ctx.me?.cars === 'all';
  let S = null;

  // the button: its words and icon change in place
  const btn = h('button', { class: bare ? 'btn btn--sm' : 'btn', type: 'button', onclick: () => press() });
  const stale = h('p', { class: 'fr-stale', hidden: true });
  const limited = h('p', { class: 'fr-limited faint', hidden: true }, icon('lock', 'ico--sm'), ' ', fr.EVERY_CAR_ONLY);

  // the panel: every row is made at the start; during a run and after it an empty one keeps its room
  const bar = h('div', { class: 'bar fr-bar', role: 'progressbar', 'aria-valuemin': '0', 'aria-valuemax': '100', 'aria-label': 'Full rebuild progress' }, h('i'));
  const pct = h('span', { class: 'fr-pct' });
  // the why line: its words, and the change explained (a link, only while release-notes links are allowed)
  const whyText = h('span', { class: 'fr-why' });
  const whyA = h('a', { class: 'link fr-why-link', target: '_blank', rel: 'noopener noreferrer', hidden: true }, fr.WHY_LINK);
  let linksOn = false;
  const rows = fr.lines(null).map((l) => {
    const dt = h('dt', null, l.label);
    const dd = l.key === 'why' ? h('dd', null, whyText, ' ', whyA) : h('dd', null);
    return { key: l.key, dt, dd, el: h('div', { class: 'fr-line', 'data-key': l.key }, dt, dd) };
  });
  const whenBtns = fr.WHEN.map((w) => h('button', { class: 'btn btn--sm', type: 'button', hidden: true, title: w.title, onclick: () => defer(w.when) }, w.label));
  const hist = Array.from({ length: fr.HISTORY_ROWS }, () => h('li', null));
  const errs = Array.from({ length: ERRORS_SHOWN }, () => h('li', null));
  const barRow = h('div', { class: 'fr-bar-row' }, bar, pct);
  const errBox = h('div', { class: 'fr-errors-box' },
    h('p', { class: 'fr-errors-head' }, 'Problems'),
    h('ul', { class: 'fr-errors' }, errs));
  // what only a run fills: hidden while there is none
  const ofRun = [barRow, errBox, ...rows.filter((r) => r.key !== 'state').map((r) => r.el)];
  const panelEl = h('div', { class: 'fr-panel', 'aria-live': 'polite' },
    barRow,
    h('dl', { class: 'fr-lines' }, rows.map((r) => r.el)),
    errBox,
    h('div', { class: 'fr-errors-box fr-history-box' },
      h('p', { class: 'fr-errors-head' }, fr.HISTORY_TITLE),
      h('ul', { class: 'fr-history' }, hist)));

  const el = bare ? h('div', { class: 'row fr-acts fr-acts--bare' }, btn, whenBtns, limited) : h('div', { class: ['fr', brief && 'fr--brief'] },
    h('div', { class: 'fr-about' },
      brief ? h('p', { class: 'fr-explain' }, fr.EXPLAIN_BRIEF, tip(fr.EXPLAIN.join(' '), 'the full rebuild'))
        : fr.EXPLAIN.map((t) => h('p', { class: 'fr-explain' }, t)),
      stale,
      h('div', { class: 'row fr-acts' }, btn, whenBtns),
      limited),
    panelEl);

  // only what changed is written (a job event can come twice a second): the button only when it flips
  let btnOn = null;
  function paint() {
    const now = ctx.api.now();
    const on = fr.running(S);
    const stopping = fr.cancelling(S);
    if (`${on}${stopping}` !== btnOn) {
      btnOn = `${on}${stopping}`;
      replace(btn, icon(on ? 'x' : 'reset', 'ico--sm'), stopping ? 'Cancelling…' : on ? fr.CANCEL : start);
      btn.disabled = stopping;
      btn.classList.toggle('btn--danger', on);
      setAttr(btn, 'title', on ? 'Stop the full rebuild: cars not switched yet keep their old history' : bare ? fr.EXPLAIN.join(' ') : null);
    }
    // cancelling the run (or any rebuild of every car) is every car's: an admin of some cars starts their car's alone
    const mayAct = every || (!!car && !on);
    if (btn.hidden !== !mayAct) btn.hidden = !mayAct;
    if (limited.hidden !== mayAct) limited.hidden = mayAct;
    const st = car ? fr.staleText(S) : '';
    setText(stale, st);
    if (stale.hidden !== !st) stale.hidden = !st;

    // the bar's fill is the same percent as the figure beside it and the lines' counts
    const p = fr.percent(S);
    const w = `${(fr.fraction(S) * 100).toFixed(1)}%`;
    if (bar.style.getPropertyValue('--w') !== w) setVars(bar, { '--w': w });
    setAttr(bar, 'aria-valuenow', String(p ?? 0));
    const tone = fr.tone(S, now);
    const tb = TONE_BAR[tone];
    for (const c of Object.values(TONE_BAR)) if (c !== tb && bar.classList.contains(c)) bar.classList.remove(c);
    if (tb && !bar.classList.contains(tb)) bar.classList.add(tb);
    setText(pct, p == null ? '' : `${p}%`);

    fr.WHEN.forEach((w, i) => {
      const show = every && fr.whenShown(S, w.when);
      if (whenBtns[i].hidden !== !show) whenBtns[i].hidden = !show;
      setText(whenBtns[i], fr.whenLabel(S, w.when));
    });
    const none = !fr.hasRun(S);
    for (const x of ofRun) if (x.hidden !== none) x.hidden = none;
    const ls = fr.lines(S, now, carName);
    ls.forEach((l, i) => {
      const r = rows[i];
      setText(r.dt, l.label);
      if (l.key === 'why') {
        setText(whyText, l.text);
        const href = linksOn ? l.link : '';
        setAttr(whyA, 'href', href || null);
        if (whyA.hidden !== !href) whyA.hidden = !href;
      } else setText(r.dd, l.text);
      setAttr(r.dd, 'title', l.text || null);
      setAttr(r.el, 'data-tone', l.key === 'state' ? tone : '');
    });
    fr.historyLines(S, now, carName).forEach((l, i) => { setText(hist[i], l.text); setAttr(hist[i], 'title', l.title || null); });

    const n = Array.isArray(S?.errors) ? S.errors.length : 0;
    const el3 = fr.errorLines(S, n > ERRORS_SHOWN ? ERRORS_SHOWN - 1 : ERRORS_SHOWN, carName);
    if (!n && S && S.state !== 'idle') el3[0] = 'None so far.';
    errs.forEach((li, i) => { setText(li, el3[i] || ''); setAttr(li, 'title', el3[i] || null); });
    setAttr(panelEl, 'data-tone', tone);
  }

  function set(s) {
    const was = fr.running(S);
    S = s;
    paint();
    onStatus?.(s);
    if (was && !fr.running(s)) onEnded?.(s);
  }

  /* ---------------------------------------------------------------- following */
  // `job` events of kind full_rebuild carry the status of GET system/full-rebuild; a car's own read adds this_car
  // and car_stale, which an event does not change: they stay from the last read
  const fromEvent = (s) => (car && s ? { ...s, this_car: S?.this_car ?? false, car_stale: S?.car_stale ?? false } : s);
  let first = null;
  const firstRead = new Promise((res) => { first = res; });
  // the answer to a press here is newer than what the server read before it and sends after it: a read begun before the
  // answer is dropped, and for a moment after it an event has the status read again instead of being shown
  const PRESS_MS = 3000;
  let presses = 0, pressedAt = -Infinity;
  const answered = (s) => { presses++; pressedAt = performance.now(); set(s); };
  const live = follow(ctx.api, {
    type: 'job', match: jobOf('full_rebuild'), pick: (d) => d.status,
    load: async () => { const began = presses; const s = await ctx.api.get(path, null, { fresh: presses > 0 }); return began === presses ? s : S; },
    pollMs: (s) => (fr.running(s) ? fr.POLL_MS : fr.IDLE_POLL_MS),
    onValue: (s, how) => {
      if (!ctx.alive()) return;
      if (how === 'event' && performance.now() - pressedAt < PRESS_MS) { live.refresh(); return; }
      const before = S;
      set(how === 'event' ? fromEvent(s) : s);
      first();
      // a run that started or ended changes this car's part in it: the car's own status is read once
      if (car && how === 'event' && (s?.id !== before?.id || fr.running(s) !== fr.running(before))) live.refresh();
    },
    // a failed read keeps the last status; the next one tries again
    onError: () => first(),
  });
  const refresh = () => live.refresh();
  // the time since the last progress (and the stall warning) follow the clock between events, with no read
  ctx.every(10000, () => { if (fr.running(S)) paint(); });

  // whether the why line may link to the change (the owner's choice about outside links; off when unknown)
  ctx.api.get('settings', null, { maxAgeMs: 300000 }).then((x) => {
    linksOn = !!x?.outside_links?.release_notes;
    if (ctx.alive()) paint();
  }).catch(() => {});

  /* ---------------------------------------------------------------- the button */
  async function press() {
    if (fr.running(S)) return cancel();
    const r = await askPassword(ctx, {
      title: fr.CONFIRM_TITLE,
      intro: h('p', { class: 'fr-intro' }, fr.confirmText(car?.name || null)),
      submit: start, danger: true,
      run: async (cred) => {
        try {
          return await ctx.api.post(path, fr.body(cred.password, cred.two_step));
        } catch (e) {
          if (!e || e.name === 'AbortError') throw e;
          // the dialog's own words for the password and the code; ours for anything else
          if (e.code === 'password_needed') e.code = 'wrong_password';
          else if (e.code === 'wrong_code') e.code = 'wrong_two_step';
          else e.message = fr.errorText(e);
          if (e.fields) { delete e.fields.confirm_password; delete e.fields.code; if (!Object.keys(e.fields).length) e.fields = null; }
          throw e;
        }
      },
    });
    if (!ctx.alive()) return;
    if (r) { answered(r); flash('Full rebuild started. Pages show the old history until the new one is ready.'); }
    refresh();
  }

  async function cancel() {
    const ok = await confirmDialog('Stop the full rebuild? Cars already switched keep their new history; the car under way and the ones after it keep their old one.',
      { title: 'Cancel the full rebuild?', ok: fr.CANCEL, danger: true });
    if (!ok || !ctx.alive()) return;
    btn.disabled = true;
    try {
      const s = await ctx.api.send('DELETE', 'system/full-rebuild', {});
      answered(s);
      flash(cancelWords(s), { kind: 'info' });
    } catch (e) {
      if (ctx.alive()) flash(e?.code ? fr.errorText(e) : errorWords(e).text, { kind: 'error' });
    } finally { btnOn = null; paint(); } // (off still while the run is stopping)
    if (ctx.alive()) refresh();
  }

  // start now, put off until tonight, pause (the one under way, whatever started it)
  async function defer(when) {
    whenBtns.forEach((b) => { b.disabled = true; });
    try {
      answered(fromEvent(await ctx.api.send('PATCH', 'system/full-rebuild', fr.whenBody(when))));
      flash(fr.whenDone(when), { kind: 'info' });
    } catch (e) {
      if (ctx.alive()) flash(e?.code ? fr.errorText(e) : errorWords(e).text, { kind: 'error' });
    } finally { whenBtns.forEach((b) => { b.disabled = false; }); }
    if (ctx.alive()) refresh();
  }

  paint();
  const ready = firstRead;
  return { el, ready, status: () => S, repaint: paint };
}
