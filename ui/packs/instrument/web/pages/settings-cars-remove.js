// Settings: Cars, "Remove this car" (only for an admin who sees every car): deletes one car and everything recorded for
// it from this server, for good. A part of pages/settings-cars.js.
//   GET cars/{car}/removal-preview   what the dialog must name: { shared_imports: [name], unclaimed_keys: [key],
//                                    other_lots: n, connected: [word], blockers: [code] }
//   DELETE cars/{car}                { version, name, confirm_password, code? } -> 202: the server has noted it and starts
//                                    again; the car is deleted while it starts
//   GET system/car-removals          { items: [{ car, name, state: asked | finishing | waiting, error, asked_ms }] }:
//                                    none left means done
// The page then follows it: a server that does not answer meanwhile is starting again, never a failure. "Removed" is
// said only once no removal is left and the server says that the car is not there.

import { h, replace } from '../shared/dom.js';
import * as state from '../shared/state.js';
import { invalidate } from '../shared/api.js';
import { icon } from '../core/icons.js';
import { pageHead, panel } from '../core/page.js';
import { field, once } from '../core/form.js';
import { errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { openDialog } from '../core/dialog.js';
import { carMeta } from '../core/fmt.js';
import { removalHere } from '../core/frame.js';
import { refreshAccess } from '../core/control-access.js';
import { askPassword, STAY } from './settings-server-move.js';

const enc = encodeURIComponent;
const isLeft = (e) => e?.name === 'AbortError';
const POLL_MS = 1500, LIST_POLL_MS = 5000;
// an error beside `asked` may be the last try's until the server has begun this one
const OLD_ERROR_MS = 60_000;
// a request that got no answer may still be on its way in: "nothing was deleted" is said only after this long
const UNSURE_MS = 12_000;

/** Whether the account may remove a car: an admin who sees every car (the server refuses anyone else). */
export const mayRemove = (ctx) => !!ctx.admin && ctx.me?.cars === 'all';
/** The car in words, as the server calls it: "car c3" for one without a name (typed to remove it, too). */
export const carWords = (c) => String(c?.name ?? '').trim() || `car ${c?.id}`;
/** A removal that stopped: it says why, and waits for a new try. */
export const removalFailed = (x) => !!x && (x.state === 'waiting' || !!x.error);
/** The removals not done yet ([] when they can't be read: the page works without them). */
export const loadRemovals = (ctx) => (mayRemove(ctx)
  ? ctx.api.get('system/car-removals', null, { fresh: true }).then((r) => r?.items || []).catch((e) => { if (isLeft(e)) throw e; return []; })
  : Promise.resolve([]));

/* ---------------------------------------------------------------- words */

const BLOCKED = {
  import_running: 'An import is under way or not finished. Finish or discard it (Settings: Import), then try again.',
  export_preparing: 'An export file is being made. Wait for it, or cancel it, then try again.',
  move_under_way: 'A move to another server is under way, or a move code waits to be used. Wait for the move, or cancel it, then try again.',
  full_rebuild_running: 'A full rebuild is running or planned, of this car or another one. Wait for it, or cancel it, then try again.',
};
const blockedText = (code) => BLOCKED[code] || 'The server is busy with something that needs this car. Wait for it to end, then try again.';
const SOURCES = { can: 'CAN Bridge', sentry_usb: 'Sentry USB', tesla: 'Tesla account', teslafi: 'TeslaFi', teslamate: 'local TeslaMate' };
const listed = (xs) => (xs.length < 2 ? xs.join('') : `${xs.slice(0, -1).join(', ')} and ${xs[xs.length - 1]}`);
const sentence = (t) => { const s = String(t || '').trim(); return !s || /[.!?]$/.test(s) ? s : `${s}.`; };
// a key as the server lists it: its text, or a key row
const keyText = (k) => (k && typeof k === 'object' ? k.key || k.device_label || '' : String(k ?? ''));

// the name as typed against the car's: a phone's curly quotes and a doubled space are the same name
const plainName = (s) => String(s ?? '').normalize('NFC').replace(/[\u2018\u2019]/g, "'").replace(/[\u201c\u201d]/g, '"').replace(/\s+/g, ' ').trim();
export const sameName = (typed, name) => plainName(typed) === plainName(name);

function intro(car, p) {
  const names = (p.shared_imports || []).map(String);
  const keys = (p.unclaimed_keys || []).map(keyText).filter(Boolean);
  const lots = Number(p.other_lots) || 0;
  const on = p.connected || [];
  // (a Wall Connector is not among them: it brings no car back)
  const sources = on.map((x) => SOURCES[x]).filter(Boolean);
  const which = [carMeta(car), car.vin_prefix ? `VIN ${car.vin_prefix}…` : null].filter(Boolean).join(', ');
  const list = (...items) => h('ul', { class: 'dialog-list' }, items.filter(Boolean).map((x) => h('li', null, x)));
  return h('div', { class: 'sc-rm-ask' },
    h('p', { class: 'sc-rm-never' }, icon('warn', 'ico--sm'), h('span', null, h('b', null, 'This cannot be undone.'), ` Everything recorded for ${carWords(car)}${which ? ` (${which})` : ''} is deleted from this server.`)),
    h('h3', null, 'Deleted'),
    list('Every drive, charge, trip, parked time and battery reading',
      'Its CAN logs, app logs and Sentry USB logs, and what was read or imported for it from Tesla, TeslaFi and TeslaMate',
      'Import files that hold this car alone',
      'Its settings, picture, costs, invoices, upload tokens, keys, schedules and car control',
      'Every export file waiting on this server, as it holds this car too. Download it first if you want to keep it'),
    h('h3', null, 'Stays'),
    list('Your other cars, places and accounts',
      'Backups and export files you keep elsewhere: they still hold this car, and restoring one brings it back',
      names.length ? [names.length === 1 ? 'An import file it shares with other cars: ' : 'Import files it shares with other cars: ', h('b', null, listed(names)), '. This car\'s rows stay in the file and are never imported again'] : null,
      lots ? `${lots === 1 ? '1 set of rows' : `${lots} sets of rows`} with no certain car, under Settings: Import. ${lots === 1 ? 'It may be' : 'They may be'} this car's or another's, so look there afterwards` : null,
      keys.length ? [keys.length === 1 ? 'A CAN Bridge key with no car, with its logs: ' : 'CAN Bridge keys with no car, with their logs: ', h('span', { class: 'mono' }, keys.join(', ')), `. ${keys.length === 1 ? 'It waits' : 'They wait'} until you choose a car` ] : null,
      'Lines about it in the audit log, with its name',
      on.includes('wall_connector') ? 'Wall Connector energy figures, without the car. A Wall Connector set to this car alone is paused' : null),
    h('h3', null, 'What happens'),
    h('p', null, 'The server starts again to do this. For every car, pages and uploads pause for a short while.'),
    sources.length ? h('p', null, 'Still connected: ', h('b', null, listed(sources)), '. The server takes no more data for this car from there. The car comes back only if an admin sets it up again.') : null,
    on.includes('sentry_usb') ? h('p', null, 'The Sentry USB in the car may go on running its own schedules. Turn them off on the Sentry USB itself.') : null);
}

/* ---------------------------------------------------------------- asking */

/**
 * The dialog, and the request. car(): the car as the page knows it now. Resolves with what came of it: null (nothing was
 * sent, or it was refused), 'accepted', 'gone' (it was removed already), 'changed' (someone changed the car) or 'unsure'
 * (no answer came: the server may have taken it).
 */
export async function askRemove(ctx, car) {
  let p;
  try {
    p = await ctx.api.get(`cars/${enc(car().id)}/removal-preview`, null, { fresh: true });
  } catch (e) {
    if (isLeft(e) || !ctx.alive()) return null;
    if (e.status === 404 && e.code === 'no_such_car') return 'gone';
    flash(`Could not look up what would be removed: ${errorWords(e).text}`, { kind: 'error' });
    return null;
  }
  if (!ctx.alive()) return null;
  const name = carWords(car());
  if (p?.blockers?.length) {
    await openDialog({ title: `${name} can't be removed right now`, body: h('div', { class: 'sc-rm-ask' }, p.blockers.map((b) => h('p', null, blockedText(b)))) });
    return null;
  }
  const typed = field({ label: `Type the car's name: ${name}`, name: 'car_name', path: 'name', required: true,
    attrs: { autocomplete: 'off', autocapitalize: 'none', autocorrect: 'off', spellcheck: 'false' } });
  const sure = field({ label: 'I have an export file, or I do not need this history', name: 'sure', type: 'checkbox', value: false,
    hint: h('span', null, 'An export is a copy of the whole server. ', h('a', { class: 'link', href: `${state.buildUrl('settings-server')}#move` }, 'Make an export file'), '. It comes back as a whole server, not as one car.') });
  const asked = askPassword(ctx, {
    title: `Remove ${name} for good?`, intro: intro(car(), p || {}), submit: 'Remove for good', danger: true, extra: [typed, sure],
    run: async (cred, v) => {
      const right = sameName(v.car_name, name);
      if (!v.sure) { sure.setError('Tick this first.'); sure.input.focus(); }
      if (!right) { typed.setError(`That is not the car's name. Type ${name}.`); typed.input.focus(); }
      if (!right || !v.sure) return STAY;
      try {
        await ctx.api.send('DELETE', `cars/${enc(car().id)}`, { version: car().version, name, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
        return 'accepted';
      } catch (e) {
        if (!e || isLeft(e)) throw e;
        if (e.code === 'no_such_car') return 'gone';
        if (e.code === 'stale_version') return 'changed';
        // no answer of the server itself: it may have taken the request and be starting again already
        if (!e.status || (e.status >= 500 && !e.sentCode)) return 'unsure';
        // the dialog's own words for the password and the code
        if (e.code === 'password_needed') e.code = 'wrong_password';
        else if (e.code === 'wrong_code') e.code = 'wrong_two_step';
        else if (BLOCKED[e.code]) e.message = blockedText(e.code);
        if (e.fields) { delete e.fields.confirm_password; delete e.fields.code; if (!Object.keys(e.fields).length) e.fields = null; }
        throw e;
      }
    },
  });
  typed.input.focus({ preventScroll: true });
  return asked;
}

/* ---------------------------------------------------------------- the panel, last on the car's page */

/** car(): the car now; last: its removal that stopped, or null; onPress(): the button. */
export function removePanel(car, last, onPress) {
  const c = car();
  return panel({ title: 'Remove this car', icon: 'warn', id: 'remove-car', cls: 'sc-rm' },
    last ? h('p', { class: 'warn sc-rm-last', role: 'status' }, icon('warn', 'ico--sm'),
      h('span', null, `${carWords(c)} could not be removed. Part of its history may be gone already. `, last.error ? `The server says: ${sentence(last.error)} ` : null, 'Try again below. The server also tries again when it next starts.')) : null,
    h('p', null, `Deletes ${carWords(c)} and everything recorded for it from this server. `, h('b', null, 'This cannot be undone.')),
    h('p', { class: 'setting-note' }, state.isSold(c) ? 'This car is marked as sold. Its history stays until you remove it here.'
      : 'Sold it, or no longer drive it? Use "Mark as sold" above instead: that keeps the whole history.'),
    h('div', { class: 'row sc-rm-act' }, h('button', { class: 'btn btn--danger', type: 'button', onclick: once(onPress) }, last ? 'Try again…' : 'Remove this car…')));
}

/* ---------------------------------------------------------------- following it */

/** The car is gone: nothing of it is kept in this browser, and its page is left. */
export function leaveRemoved(ctx, car, words, kind = 'ok') {
  state.forgetCar(car.id);
  invalidate();
  refreshAccess({ fresh: true });
  flash(words, { kind, next: true });
  ctx.navigate(state.buildUrl('settings-cars'), { replace: true });
}

/**
 * Puts the removal in the place of the car's page and follows it until it is done (then the page is left), or stopped
 * (then the car's page is built again and says why). unsure: no answer came to the request, so it may not have begun.
 */
export function followRemoval(ctx, car, { unsure = false } = {}) {
  ctx.onCleanup(removalHere(car.id)); // (the frame does not leave the page of this car by itself meanwhile)
  const who = carWords(car);
  const began = performance.now();
  let away = false, seen = !unsure;
  const head = h('b', null), text = h('p', null);
  // (read out again only when the words change)
  const say = (a, b) => { if (head.textContent !== a) head.textContent = a; if (text.textContent !== b) text.textContent = b; };
  say(unsure ? `Asking whether ${who} is being removed.` : `${who} is being removed.`, unsure ? 'The server gave no answer yet.' : 'The server is about to start again.');
  replace(ctx.view,
    pageHead({ eyebrow: who, title: ctx.info.title, back: { href: state.buildUrl('settings-cars'), label: 'All cars' } }),
    h('div', { class: 'settings-stack' },
      panel({ title: 'Remove this car', icon: 'warn', id: 'remove-car', cls: 'sc-rm' },
        h('div', { class: 'sc-rm-now', role: 'status' }, h('i', { class: 'sc-rm-dot', 'aria-hidden': 'true' }), h('div', null, h('p', null, head), text)),
        h('p', { class: 'setting-note' }, 'You can leave this page: the server goes on by itself. Do not turn it off now. If it stops, it goes on at its next start.'))));

  let timer = 0;
  ctx.onCleanup(() => clearTimeout(timer));
  const again = () => { timer = setTimeout(look, POLL_MS); };
  // whether the server still has the car: true, false, or null when it can't say now
  const here = async () => {
    try { await ctx.api.get(`cars/${enc(car.id)}`, null, { fresh: true }); return true; } catch (e) {
      if (isLeft(e)) throw e;
      return e.status === 404 ? false : null;
    }
  };
  async function look() {
    if (!ctx.alive()) return;
    try { await step(); } catch (e) { if (!isLeft(e)) throw e; }
  }
  async function step() {
    let items;
    try {
      items = (await ctx.api.get('system/car-removals', null, { fresh: true, timeoutMs: 10000 }))?.items || [];
    } catch (e) {
      if (isLeft(e) || !ctx.alive()) return;
      if (e.status === 401) return; // (signed out: the sign-in page takes over)
      if (e.status === 403) { say(`${who} is being removed.`, 'Your account can no longer follow it here.'); return; }
      away = true;
      say(seen ? `${who} is being removed.` : `Asking whether ${who} is being removed.`, 'The server is starting again. This page goes on by itself when it is back.');
      again();
      return;
    }
    if (!ctx.alive()) return;
    const x = items.find((i) => i.car === car.id);
    const stopped = x && removalFailed(x) && (x.state !== 'asked' || away || performance.now() - began > OLD_ERROR_MS);
    if (x) seen = true;
    if (x && !stopped) {
      say(`${who} is being removed.`, x.state === 'finishing' ? 'The car is gone. The server is deleting the last of its files.' : 'The server is about to start again.');
      again();
      return;
    }
    const still = await here();
    if (!ctx.alive()) return;
    if (still === null) { again(); return; }
    if (still && !x && !seen && performance.now() - began < UNSURE_MS) {
      say(`Asking whether ${who} is being removed.`, 'The server has not begun it. Asking again for a moment, in case the request comes in late.');
      again();
      return;
    }
    if (!still) {
      if (x) leaveRemoved(ctx, car, `${who} is gone, but not everything of it is deleted yet. ${sentence(x.error)}`.trim(), 'error');
      else leaveRemoved(ctx, car, `${who} was removed from this server.`);
      return;
    }
    flash(x ? `${who} could not be removed. ${sentence(x.error)}`.trim()
      : seen ? `${who} is still here: the server did not remove it. Try again.`
        : `The server did not take the request: ${who} is still here, and nothing was deleted.`, { kind: 'error' });
    ctx.reload();
  }
  look();
}

/* ---------------------------------------------------------------- the list of cars: what is still being removed */

/** The panel of the removals not done yet, hidden without any; it follows them while the page is open. */
export function removalsPanel(ctx, first) {
  const list = h('ul', { class: 'sc-rm-list' });
  const el = panel({ title: 'Cars being removed', icon: 'warn', id: 'car-removals' }, list);
  let was = null;
  const paint = (items) => {
    const now = JSON.stringify(items);
    if (now === was) return;
    const moved = was !== null;
    was = now;
    el.hidden = !items.length;
    replace(list, items.map((x) => h('li', null, h('b', null, x.name), ' ',
      removalFailed(x) ? h('span', { class: 'warn' }, `Not finished. ${sentence(x.error)} The server tries again by itself, at its next start at the latest.`)
        : x.state === 'finishing' ? 'Gone. The last of its files are being deleted.' : 'Being removed. The server starts again for this.')));
    // (one went on or ended: the lists beside it are read again)
    if (moved) { invalidate(); ctx.refresh(); }
  };
  paint(first);
  if (first.length) {
    ctx.every(LIST_POLL_MS, async () => {
      if (document.hidden || el.hidden) return;
      try { const r = await ctx.api.get('system/car-removals', null, { fresh: true }); if (ctx.alive()) paint(r?.items || []); } catch { /* the server is starting again: at the next look */ }
    });
  }
  return el;
}
