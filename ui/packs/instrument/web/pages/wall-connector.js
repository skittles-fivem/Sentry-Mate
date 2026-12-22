// Settings: Integrations, the Wall Connector section (#wall-connector): the Tesla Wall Connector (Gen 3) read over its
// own local HTTP API. A Wall Connector on the owner's network tells how much energy the supply gave the car (the wall
// side of a charge, which the car cannot measure), its amps and volts, its temperatures and its own counters. The
// server only reads: four GETs (vitals, lifetime, version, wifi_status), never anything that changes the connector,
// over plain HTTP on the local network. It has no password and no token, so none is stored or sent. Off until an admin
// adds one.
//
// Admins only, reading included. Adding, changing, pausing and removing ask for the admin's own password again (and
// the two-step code), like the TeslaFi section: askPassword() from settings-server-move.js, sent as confirm_password
// and code. A test takes the admin's session alone: it stores nothing. The words and rules shared by every pack are in
// shared/wallconnector.js.
//
// API: GET/POST integrations/wall-connectors, POST integrations/wall-connectors/test, GET/PATCH/DELETE
// integrations/wall-connectors/{id}, POST integrations/wall-connectors/{id}/pull ("Pull now", pull-now.js).

import { h, replace, keepFocus } from '../shared/dom.js';
import { WC_BASE, WC_NOTE, WC_STATE, WC_SOURCE, wcErrorText, wcHostProblem, wcHeadline, wcSignal, wcEvse, wcPaceText, wcCarsText, wcBody, wcChanges } from '../shared/wallconnector.js';
import { format } from '../shared/units.js';
import { buildUrl } from '../shared/state.js';
import { icon } from '../core/icons.js';
import { kv, tag, pill, note, metric, figures } from '../core/page.js';
import { field, form } from '../core/form.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { dateTime, ago, num, dur, tzName } from '../core/fmt.js';
import { askPassword } from './settings-server-move.js';
import { pullBlock, quietly, inUse, redrawFacts } from './pull-now.js';

const enc = encodeURIComponent;
const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const at = (ms) => `${dateTime(ms, LOCAL)} ${tzName(LOCAL)}`;
const withPw = (cred, body = {}) => ({ ...body, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
const code = (t) => h('code', { class: 'si-code' }, t);
const when = (ms, none = 'none yet') => (ms ? h('span', { title: at(ms) }, ago(ms)) : h('span', { class: 'faint' }, none));
const faint = (t) => h('span', { class: 'faint' }, t);

function words(e) {
  if (!e || e.name === 'AbortError') return e;
  if (e.code === 'password_needed') e.code = 'wrong_password';
  if (e.code === 'wrong_code') e.code = 'wrong_two_step';
  if (e.code === 'stale' || e.code === 'stale_version' || (e.status === 409 && e.code !== 'host_taken')) e.message = wcErrorText({ code: 'stale' });
  else if (e.code === 'host_taken' || e.code === 'no_such_wall_connector') e.message = wcErrorText(e);
  if (e.code === 'host_taken') e.fields = { host: e.message };
  if (e.fields) { delete e.fields.confirm_password; delete e.fields.code; if (!Object.keys(e.fields).length) e.fields = null; }
  return e;
}
const isStale = (e) => e && (e.code === 'no_such_wall_connector' || e.code === 'stale' || e.code === 'stale_version' || (e.status === 409 && e.code !== 'host_taken'));
/** A change that may be answered with a stale version (read again), or with errors under fields of a form (`fieldErr`). */
const guarded = (fn, { fields = false } = {}) => async (...a) => {
  try { return await fn(...a); } catch (e) {
    words(e);
    if (isStale(e)) return { stale: e.message };
    if (fields && e.fields) return { fieldErr: e };
    throw e;
  }
};

/** A group of check boxes in a form: the cars that charge at a connector (none: whichever car charges there). */
function carsField(cars, selected = []) {
  const id = `wc-cars-${Math.random().toString(36).slice(2, 8)}`;
  const shown = cars.filter((c) => !c.sold || selected.includes(c.id));
  const boxes = shown.map((c) => ({ id: c.id, input: h('input', { type: 'checkbox', value: c.id, checked: selected.includes(c.id) }), name: c.name }));
  const err = h('p', { class: 'form-error', id: `${id}-err`, hidden: true });
  const input = h('fieldset', { class: 'wc-cars', 'aria-describedby': `${id}-hint ${id}-err` },
    h('legend', { class: 'form-label' }, 'Cars that charge here'),
    boxes.length ? h('div', { class: 'wc-cars-list' }, boxes.map((b) => h('label', { class: 'check' }, b.input, h('span', null, b.name))))
      : h('p', { class: 'faint' }, 'No car yet.'),
    h('p', { class: 'form-hint', id: `${id}-hint` }, 'Leave all unticked for whichever car charges at the place below. Tick the cars that really charge here to keep another car\'s charge somewhere else from being matched to it.'));
  const setError = (text) => {
    err.hidden = !text;
    if (text) { replace(err, icon('warn'), text); input.setAttribute('aria-invalid', 'true'); } else { err.replaceChildren(); input.removeAttribute('aria-invalid'); }
  };
  input.append(err);
  input.addEventListener('change', () => setError(null));
  const value = () => boxes.filter((b) => b.input.checked).map((b) => b.id);
  return { el: h('div', { class: 'form-row' }, input), input, name: 'cars', path: 'cars', setError, error: () => (err.hidden ? null : err.textContent.trim() || null), reset: () => { for (const b of boxes) b.input.checked = selected.includes(b.id); }, value };
}

/**
 * The Wall Connector section. Returns { el, load(), refresh() } (load reads and paints; the page awaits it before
 * ready(). refresh reads it again quietly: its state, readings and counters are put in new, a form being filled never).
 * With `id`: that connector's own page (?conn=wall_connector:<id>, pages/conn-detail.js), { parts: { status, settings,
 * shared, activity }, load(), fix(row) }: its state and readings now; Pause, Open report and Remove
 * in its row of actions; its name, address, cars and place in a form of their own with Test (the address typed) and
 * Save (the password asked); how every connector is read, folded away; its lifetime counters with what came in.
 * The whole section (`el`) is for an admin
 * of some cars and a non-admin only, so it has no control that changes a connector. With `add`: the page to add one
 * (?add=wall_connector), `onAdded(id)` once one is added. `onGone` is called after a Remove.
 */
export function wallConnectorSection(ctx, { cars = [], id: scope = null, add = false, onAdded = null, onGone = null } = {}) {
  const admin = ctx.admin;
  // an admin of some cars reads only the connectors of their own cars, and changes none (a connector may charge any car)
  const every = admin && ctx.me?.cars === 'all';
  const parts = scope || add ? { status: h('div', { class: 'cd-part' }), settings: h('div', { class: 'cd-part' }), shared: h('div', { class: 'cd-part' }), activity: h('div', { class: 'cd-part' }) } : null;
  let gone = false;
  const lockNote = () => h('p', { class: 'note' }, icon('lock', 'ico--sm'), ' Only an admin who sees every car can add, change or remove a Wall Connector.');
  const body = h('div', { class: 'ta-body' });
  const headPill = h('span', { class: 'ta-head-pill' });
  const el = h('section', { class: 'si-section ta wc', id: 'wall-connector', 'aria-label': 'Wall Connector' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('plug'), 'Wall Connector'), headPill,
      h('a', { class: 'btn btn--sm wc-report-link', href: buildUrl('wall-connector-report'), title: 'The energy it gave each car, per day and per session' }, icon('stats', 'ico--sm'), 'Open report')),
    h('p', { class: 'note' }, 'For owners of a Tesla Wall Connector (Gen 3) on their own network: the energy the supply gave the car (the wall side of a charge, which the car cannot measure), its amps, volts and temperatures, and the connector\'s own lifetime counters. A charge then shows the energy from the wall, the charging efficiency and what it cost from those kWh. Off until an admin adds one; before that the server makes no connection. Rows from it say "', WC_SOURCE, '".'),
    body);

  let ov = null, places = [];
  // loads begun, whether the last one failed, and what the settings drawn now were drawn from
  let loads = 0, failed = false, drawn = '';
  const settingsOf = () => JSON.stringify([ov.max, (ov.items || []).map((c) => [c.id, c.version, c.name, c.host, c.paused, c.cars, c.place])]);
  const carName = (id) => cars.find((c) => c.id === id)?.name || id;
  const placeName = (id) => places.find((p) => p.id === id)?.name || id;

  async function load() {
    if (!admin) {
      replace(headPill, pill('Admins only'));
      replace(body, h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ` Only an admin sees and changes the Wall Connector: its address, status and readings. The Charging now card and a charge's page still say where the figures came from, "${WC_SOURCE}" included.`)));
      return;
    }
    loads++;
    let got;
    try {
      got = await Promise.all([
        ctx.api.get(WC_BASE),
        ctx.api.list('places', { sort: 'name' }, { max: 1000 }).all().catch(() => places),
      ]);
    } catch (e) {
      if (e?.name === 'AbortError' || !ctx.alive()) return;
      // (what was read before stays on the page)
      if (ov) { flash(`The Wall Connectors could not be read again: ${errorWords(e).text}`, { kind: 'error' }); return; }
      failed = true;
      replace(headPill, pill('Not read', { tone: 'warm' }));
      const why = [h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The Wall Connectors could not be read: ', errorWords(e).text),
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => load() }, icon('reset', 'ico--sm'), 'Try again')];
      if (parts) { replace(parts.status, why); return; }
      replace(body, h('div', { class: 'panel panel-pad' }, why));
      return;
    }
    if (!ctx.alive()) return;
    failed = false;
    [ov, places] = got;
    paint();
  }
  const refresh = quietly(async () => {
    if (!admin || add || !ctx.alive()) return;
    if (!ov) { if (failed) await load(); return; }
    const began = loads;
    const got = await ctx.api.get(WC_BASE);
    // (a change saved meanwhile read the page itself)
    if (!ctx.alive() || began !== loads) return;
    ov = got;
    if (settingsOf() !== drawn && !inUse(...(parts ? Object.values(parts) : [body]))) keepFocus(document.body, paint); else paintNow();
  });
  const after = async (r, msg) => {
    if (!r) return false;
    if (r.stale) { flash(r.stale, { kind: 'info' }); await load(); return false; }
    if (r.fieldErr) return false;
    flash(typeof msg === 'function' ? msg(r) : msg);
    await load();
    return true;
  };

  function paintHead(items) {
    const [word, tone] = wcHeadline(items);
    replace(headPill, pill(word, { tone, lg: true }));
  }
  // the states, readings and counters put in new, in place: the form, the buttons and a pull's outcome stay as they are
  function paintNow() {
    const items = ov.items || [];
    paintHead(items);
    if (!parts) {
      const now = body.querySelector('.ta-status');
      if (now) redrawFacts(now, [...statusPanel(items).children]);
      for (const c of items) {
        const box = body.querySelector(`#${CSS.escape(`wall-connector-${c.id}`)}`);
        if (!box) continue;
        box.dataset.state = c.paused ? 'paused' : c.status?.state;
        redrawFacts(box, [connectorFacts(c), lifetime(c)]);
      }
      return;
    }
    redrawFacts(parts.shared, statusPanel(items));
    const c = items.find((x) => x.id === scope);
    if (!c) return;
    redrawFacts(parts.status, connectorFacts(c, { title: false }), parts.status.querySelector(':scope > .wc-pull, :scope > .wc-pull-off'));
    redrawFacts(parts.activity, lifetime(c));
  }
  function paint() {
    const items = ov.items || [];
    drawn = settingsOf();
    paintHead(items);
    if (parts) { paintParts(items); return; }
    // (the whole section is only built for an admin of some cars, or a non-admin: nothing is added or changed from it)
    replace(body, h('div', { class: 'ta-grid' }, statusPanel(items), h('div', { class: 'panel panel-pad' }, lockNote())), items.map(connectorPanel));
  }

  /* ---------- one connector's own page (?conn=wall_connector:<id>) */
  function paintParts(items) {
    replace(parts.shared, statusPanel(items));
    if (add) {
      replace(parts.status, h('p', { class: 'note' }, items.length ? `${num(items.length)} Wall ${items.length === 1 ? 'Connector is' : 'Connectors are'} added already: each has its own page in the Overview.` : 'No Wall Connector is added yet: the server makes no connection.'));
      replace(parts.settings, every ? addPanel(items) : h('div', { class: 'panel panel-pad' }, lockNote()));
      replace(parts.activity);
      return;
    }
    const c = items.find((x) => x.id === scope);
    gone = !c;
    if (!c) {
      replace(parts.status, note(icon('info', 'ico--sm'), ' This Wall Connector is not here any more: it was removed.'));
      replace(parts.settings); replace(parts.activity);
      return;
    }
    const k = controls(c);
    replace(parts.status, connectorFacts(c, { title: false }), pullPanel(c));
    replace(parts.settings, every ? [
      // Remove at the end of the row of actions, where it is seen at once (its confirm says the charges stay)
      h('div', { class: 'row cd-actions' }, k.pauseBtn, h('a', { class: 'btn btn--sm', href: buildUrl('wall-connector-report') }, icon('stats', 'ico--sm'), 'Open report'), k.removeBtn),
      editPanel(c),
    ] : h('div', { class: 'panel panel-pad' }, lockNote()));
    replace(parts.activity, lifetime(c));
  }
  // "Pull now": its vitals read now (an admin who may read it; nothing while it is paused)
  function pullPanel(c) {
    if (c.paused) return h('p', { class: 'setting-note wc-pull-off' }, icon('info', 'ico--sm'), ' Pull now: not while it is paused.');
    return h('div', { class: 'wc-pull' },
      pullBlock(ctx, {
        path: `${WC_BASE}/${enc(c.id)}/pull`,
        what: 'the Wall Connector',
        onDone: () => refresh(),
        buttons: [{ label: 'Pull now', icon: 'pulse', body: {}, busy: 'Reading the Wall Connector…', title: 'Reads its vitals now instead of at the next read.' }],
        note: 'Reads its vitals now, with the same GET as always (nothing is changed on it). The values above are then the ones just read.',
      }));
  }
  // its name, address, cars and place, in a form of their own: Test asks the address typed, Save asks the password
  function editPanel(c) {
    const set = fieldSet(c);
    const testOut = h('div', { class: 'si-test', 'aria-live': 'polite' });
    const testBtn = h('button', { class: 'btn', type: 'button' }, icon('pulse', 'ico--sm'), 'Test');
    const f = form({
      fields: set.all, submit: 'Save', cls: 'si-form wc-form', secondary: testBtn,
      async onSubmit(v) {
        if (!checkDraft(f, set)) return;
        const ch = wcChanges(c, draftOf(v));
        if (!Object.keys(ch).length) { f.setMessage('Nothing changed.'); return; }
        const r = await askPassword(ctx, {
          title: `Save ${c.name}`, submit: 'Save',
          intro: h('p', { class: 'note' }, 'Changing the address reads the new one at once. Charges are matched to it by the cars and the place.'),
          run: guarded((cred) => ctx.api.patch(`${WC_BASE}/${enc(c.id)}`, withPw(cred, { version: c.version, ...ch })), { fields: true }),
        });
        if (r?.fieldErr) { f.setErrors(r.fieldErr.fields); f.setMessage(null); return; }
        await after(r, 'Saved.');
      },
    });
    testBtn.addEventListener('click', () => runTest(f, set, testBtn, testOut));
    return h('div', { class: 'panel panel-pad wc-edit', id: `wall-connector-${c.id}` },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('settings'), 'Its settings')),
      f.el, testOut);
  }
  // the button that goes with the connector's trouble (the overview row's reason)
  function fix(row) {
    const c = (ov?.items || []).find((x) => x.id === scope);
    if (!c || !every) return null;
    switch (row?.status_reason) {
      case 'no_api': case 'unreachable': case 'error': return h('button', { class: 'btn btn--sm', type: 'button', onclick: () => {
        const input = parts.settings.querySelector('[name="host"]');
        input?.scrollIntoView({ block: 'center' }); input?.focus({ preventScroll: true });
      } }, 'Go to its address', icon('chev-r', 'ico--sm'));
      default: return row?.status === 'paused' ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => {
        const now = (ov?.items || []).find((x) => x.id === scope);
        if (now) controls(now).pauseBtn.click();
      } }, icon('live', 'ico--sm'), 'Resume') : null;
    }
  }

  /* ---------- how it reads */

  function statusPanel(items) {
    const hosts = [...new Set(items.filter((c) => !c.paused).map((c) => c.host))];
    const errs = items.map((c) => c.status?.last_error && { ...c.status.last_error, name: c.name }).filter(Boolean).sort((a, b) => (b.at_ms || 0) - (a.at_ms || 0));
    const reading = items.filter((c) => c.status?.state === 'ok').length;
    const p = ov.pace || {};
    return h('div', { class: 'panel panel-pad ta-status' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('pulse'), 'How it reads')),
      figures([
        metric('Connectors', `${num(items.length)} of ${num(ov.max)}`, null, { size: 'sm', explain: items.length ? `${num(reading)} read now.` : 'None added yet: no connection is made.' }),
        metric('While a car is plugged in', p.active_s ? `every ${p.active_s} s` : '—', null, { size: 'sm', explain: 'The vitals: amps, volts and the session\'s energy.' }),
        metric('Otherwise', p.idle_s ? `every ${p.idle_s === 60 ? 'minute' : `${p.idle_s} s`}` : '—', null, { size: 'sm', explain: 'Nothing is plugged in: a slow look is enough.' }),
      ], 'si-figs'),
      errs.length ? h('p', { class: 'si-last-error warn' }, icon('warn', 'ico--sm'), h('span', null, 'Last error, ', h('b', null, errs[0].name), ': ', (wcErrorText(errs[0]) || '').replace(/\.$/, ''), errs[0].at_ms ? ` (${ago(errs[0].at_ms)})` : '', '.'))
        : h('p', { class: 'si-last-error faint' }, icon('check', 'ico--sm'), ' No error.'),
      h('div', { class: 'ta-hosts' }, h('span', { class: 'metric-label' }, 'Hosts it talks to'),
        hosts.length ? h('ul', { class: 'ta-host-list' }, hosts.map((x) => h('li', null, code(x)))) : h('p', { class: 'faint' }, 'None while no Wall Connector is added or all are paused.')),
      h('div', { class: 'ta-hosts' }, h('span', { class: 'metric-label' }, 'The only four reads it makes'),
        h('ul', { class: 'ta-host-list' }, (ov.reads || []).map((x) => h('li', null, code(`GET ${x}`))))),
      h('p', { class: 'setting-note wc-plain' }, icon('info', 'ico--sm'), h('span', null, WC_NOTE)));
  }

  /* ---------- add one */

  function fieldSet(c = null) {
    const name = field({ label: 'Name', name: 'name', required: true, value: c?.name ?? '', hint: 'Your own name for it, such as Garage.', attrs: { maxlength: '64', autocomplete: 'off' } });
    const host = field({ label: 'Address or name on your network', name: 'host', path: 'host', required: true, value: c?.host ?? '', hint: 'Its IP address (best: give it a fixed one in your router) or a name such as wall-connector.local. No http:// and no port.', attrs: { autocomplete: 'off', spellcheck: 'false', placeholder: '192.0.2.10', inputmode: 'url' } });
    const cs = carsField(cars, c?.cars || []);
    const place = field({ label: 'Place', name: 'place', path: 'place', type: 'select', value: c?.place ?? '', options: [['', 'No place'], ...places.map((p) => [p.id, p.name])],
      hint: 'The saved place where it hangs. With a place, a car charging somewhere else at the same time is never taken for the one on it; without one, the cars\' charges and power still tell, when they can.' });
    return { name, host, cars: cs, place, all: [name, host, cs, place] };
  }
  const draftOf = (v) => ({ name: v.name, host: v.host, cars: v.cars, place: v.place });
  const checkDraft = (f, set) => {
    const bad = {};
    if (!String(set.name.value()).trim()) bad.name = 'Give it a name.';
    const hp = wcHostProblem(set.host.value());
    if (hp) bad.host = hp;
    if (Object.keys(bad).length) { f.setErrors(bad); return false; }
    return true;
  };

  function addPanel(items) {
    const full = items.length >= (ov.max || 16);
    const set = fieldSet();
    const testOut = h('div', { class: 'si-test', 'aria-live': 'polite' });
    const testBtn = h('button', { class: 'btn', type: 'button' }, icon('pulse', 'ico--sm'), 'Test');
    const f = form({
      fields: set.all, submit: 'Add', cls: 'si-form wc-form', secondary: testBtn,
      async onSubmit(v) {
        if (!checkDraft(f, set)) return;
        const b = wcBody(draftOf(v));
        const r = await askPassword(ctx, {
          title: 'Add the Wall Connector', submit: 'Add',
          intro: h('p', { class: 'note' }, `The server reads ${b.host} over plain HTTP on your local network: four GETs, nothing that changes it. It has no password, so none is stored. Your own Sentry Mate password is asked to make the change.`),
          run: guarded((cred) => ctx.api.post(WC_BASE, withPw(cred, b)), { fields: true }),
        });
        if (r?.fieldErr) { f.setErrors(r.fieldErr.fields); f.setMessage(null); return; }
        if (await after(r, (x) => `${x.name} added. It is read from now on.`) && r.id) onAdded?.(r.id);
      },
    });
    testBtn.addEventListener('click', () => runTest(f, set, testBtn, testOut));
    if (full) f.el.querySelector('button[type="submit"]').disabled = true;
    return h('div', { class: 'panel panel-pad ta-add wc-add', id: 'wall-connector-add' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('plus'), items.length ? 'Add another Wall Connector' : 'Add a Wall Connector')),
      h('ol', { class: 'ta-step-list' },
        h('li', null, 'Find its IP address in your router (or open its Wi-Fi page: the address is on it). Only a ', h('b', null, 'Gen 3'), ' Wall Connector has an API; a Gen 2 does not.'),
        h('li', null, 'Press ', h('b', null, 'Test'), ' to see that it answers, with its firmware and part number, then ', h('b', null, 'Add'), ' with your own Sentry Mate password.')),
      f.el, testOut,
      full ? h('p', { class: 'setting-note warn' }, `There are as many Wall Connectors as can be added (${ov.max}).`) : null);
  }

  // a test of the address typed in a form: one GET of its version, nothing saved (the admin's session alone)
  async function runTest(f, set, testBtn, testOut) {
    f.setErrors(null); f.setMessage(null);
    const hp = wcHostProblem(set.host.value());
    if (hp) { f.setErrors({ host: hp }); replace(testOut); return; }
    const host = set.host.value().trim();
    replace(testOut, h('p', { class: 'setting-note' }, `Testing: asking ${host} for its version once (GET /api/1/version). Nothing is saved.`));
    testBtn.disabled = true;
    testBtn.setAttribute('aria-busy', 'true');
    try {
      const r = await ctx.api.untilLeft.post(`${WC_BASE}/test`, { host });
      replace(testOut, testLine(r));
    } catch (e) {
      words(e);
      if (e?.name === 'AbortError') return;
      if (e.fields?.host) { f.setErrors({ host: e.fields.host }); replace(testOut); } else replace(testOut, h('p', { class: 'si-test-line warn' }, icon('warn', 'ico--sm'), h('span', null, errorWords(e).text)));
    } finally { testBtn.disabled = false; testBtn.removeAttribute('aria-busy'); }
  }

  /** What a test said: the firmware and part number (and the serial, which only an admin sees), or the error. */
  function testLine(r) {
    if (r.ok) {
      return h('p', { class: 'si-test-line wc-test-line ok' }, icon('check', 'ico--sm'), h('span', null,
        `${r.host} is a Gen 3 Wall Connector.`, ' Firmware ', code(r.firmware_version || '—'), ', part number ', code(r.part_number || '—'),
        r.serial_number ? [', serial number ', code(r.serial_number)] : '', '.'));
    }
    const e = r.error || {};
    return h('p', { class: ['si-test-line', 'wc-test-line', 'warn', e.code === 'no_api' && 'wc-test-gen2'] }, icon('warn', 'ico--sm'), h('span', null,
      e.code === 'no_api' ? [h('b', null, `${r.host} has no Wall Connector API. `), wcErrorText(e)] : [h('b', null, `${r.host} did not answer as a Wall Connector. `), wcErrorText(e)]));
  }

  /* ---------- one connector */

  // (the whole section: an admin of some cars, or a non-admin; a connector's controls are on its own page)
  function connectorPanel(c) {
    const state = c.paused ? 'paused' : c.status?.state;
    return h('div', { class: 'panel panel-pad ta-account wc-conn', id: `wall-connector-${c.id}`, dataset: { state } },
      connectorFacts(c),
      lifetime(c));
  }

  // a connector's buttons: Pause or Resume, Remove
  function controls(c) {
    const patch = (title, intro, submit, bodyOf, extra = [], msg = 'Saved.') => async () => {
      const r = await askPassword(ctx, {
        title, intro: intro ? h('p', { class: 'note' }, intro) : null, submit, extra,
        run: guarded((cred, v) => ctx.api.patch(`${WC_BASE}/${enc(c.id)}`, withPw(cred, { version: c.version, ...bodyOf(v) }))),
      });
      await after(r, msg);
    };
    const pauseBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: patch(c.paused ? `Resume ${c.name}?` : `Pause ${c.name}?`,
      c.paused ? 'It is read again from now on.' : 'Nothing is asked of it until you resume it. The sessions already stored stay.',
      c.paused ? 'Resume' : 'Pause', () => ({ paused: !c.paused }), [], c.paused ? `${c.name} resumed.` : `${c.name} paused.`) }, icon(c.paused ? 'live' : 'moon', 'ico--sm'), c.paused ? 'Resume' : 'Pause');
    // Remove, in the row of actions (the only Remove: a list of connections has none): the password asked, saying the
    // charges stay; once removed, onGone (the page goes back to the Overview)
    const removeIt = async () => {
      const r = await askPassword(ctx, {
        title: `Remove ${c.name}?`, danger: true, submit: 'Remove',
        intro: h('p', { class: 'note' }, 'Reading stops at once. Its settings and its session log are deleted here; the charges already stored stay, without the wall figures.'),
        run: guarded((cred) => ctx.api.send('DELETE', `${WC_BASE}/${enc(c.id)}`, withPw(cred, { version: c.version }))),
      });
      const done = await after(r, `${c.name} removed. The charges already stored stay.`);
      if (done && scope) onGone?.();
      return done;
    };
    const removeBtn = h('button', { class: 'btn btn--sm btn--danger ta-remove', type: 'button', onclick: () => removeIt() }, icon('x', 'ico--sm'), 'Remove');
    return { pauseBtn, removeBtn };
  }

  // the lifetime counters, as the connector counts them
  function lifetime(c) {
    const l = c.lifetime;
    return l ? h('div', { class: 'wc-life' }, h('span', { class: 'metric-label' }, 'Lifetime, as the connector counts it'),
      figures([
        metric('Energy', l.energy_kwh, 'energy', { size: 'sm' }),
        metric('Charge starts', l.charge_starts, 'count', { size: 'sm' }),
        metric('Contactor cycles', l.contactor_cycles, 'count', { size: 'sm', explain: l.contactor_cycles_loaded != null ? `${num(l.contactor_cycles_loaded)} under load` : null }),
        metric('Connector cycles', l.connector_cycles, 'count', { size: 'sm', explain: 'plugged in and out' }),
        metric('Thermal foldbacks', l.thermal_foldbacks, 'count', { size: 'sm', cls: l.thermal_foldbacks > 0 ? 'wc-warn' : null, explain: l.thermal_foldbacks > 0 ? 'it slowed charging for heat' : 'none' }),
        metric('Alerts', l.alert_count, 'count', { size: 'sm', explain: 'raised in its life' }),
      ], 'si-figs')) : null;
  }

  // a connector's state, alerts, readings now and facts (its own page: without its name, which is the page's title)
  function connectorFacts(c, { title = true } = {}) {
    const s = c.status || {};
    const state = c.paused ? 'paused' : s.state;
    const st = WC_STATE[state] || [state, 'plain', ''];
    const bad = ['no_api', 'unreachable', 'error'].includes(state);
    const v = c.vitals, w = c.wifi, ss = c.session;
    const sig = wcSignal(w);
    const err = s.last_error;
    const tl = [pill(st[0], { tone: st[1] }), h('span', { class: 'faint' }, code(c.host))];
    return [
      title ? h('div', { class: 'ta-acc-head' }, h('div', { class: 'ta-acc-title' }, h('h3', null, c.name), tl)) : h('div', { class: 'ta-acc-title' }, tl),
      st[2] ? h('p', { class: ['setting-note', bad && 'warn'] }, st[2]) : null,
      (c.alerts || []).length ? h('div', { class: 'wc-alerts' }, c.alerts.map((a) => h('p', { class: 'wc-alert', role: 'alert' }, icon('warn', 'ico--sm'), h('span', null, h('b', null, 'The Wall Connector reports an alert: '), a)))) : null,
      // (paused, or it does not answer: these are its last answer, not now)
      v ? h('div', { class: 'wc-now' }, h('span', { class: 'metric-label' }, c.paused || bad ? `Last read${v.at_ms ? ` ${ago(v.at_ms)}` : ''}` : v.contactor_closed ? 'Charging now' : 'Now'),
        figures([
          metric('State', wcEvse(v.evse_state) || (v.vehicle_connected ? 'Car plugged in' : 'No car plugged in'), null, { size: 'sm', explain: v.at_ms ? at(v.at_ms) : null }),
          metric('Current', v.current_a, 'current', { size: 'sm', explain: v.phases ? `${v.phases} ${v.phases === 1 ? 'phase' : 'phases'}` : null }),
          metric('Voltage', v.voltage_v, 'voltage', { size: 'sm', explain: v.grid_hz ? `${num(v.grid_hz, 1)} Hz` : null }),
          metric('Power', v.power_kw, 'power', { size: 'sm' }),
          metric('This session', v.session_energy_kwh, 'energy', { size: 'sm', why: 'No session', explain: v.session_s != null ? `${dur(v.session_s * 1000)} so far` : null }),
          metric('Handle', v.handle_temp_c, 'temperature', { size: 'sm', explain: v.pcba_temp_c != null ? `electronics ${format(v.pcba_temp_c, 'temperature')}` : null }),
        ], 'si-figs')) : null,
      kv([
        ['Firmware', c.firmware_version ? h('span', null, code(c.firmware_version), c.part_number ? [' · part ', code(c.part_number)] : '') : faint('not read yet'), { icon: 'chip' }],
        ['Serial number', c.serial_number ? code(c.serial_number) : faint('not read yet'), { icon: 'lock', title: 'Shown to admins only.' }],
        ['Wi-Fi', w ? h('span', null, w.ssid ? `${w.ssid} · ` : '', sig ? h('span', { class: sig[1] === 'warm' ? 'warn' : null }, sig[0]) : '', w.signal_strength_pct != null ? ` (${num(w.signal_strength_pct)}%` : '', w.rssi_dbm != null ? `, ${num(w.rssi_dbm)} dBm` : '', w.signal_strength_pct != null ? ')' : '', w.internet === false ? ' · no internet' : '') : faint('not read'), { icon: 'globe' }],
        ['Last contact', s.last_contact_ms ? when(s.last_contact_ms) : faint('none yet'), { icon: 'check' }],
        ['How often', h('span', null, wcPaceText(s), ' · ', `${num(s.reads ?? 0)} reads, ${num(s.errors ?? 0)} failed`), { icon: 'pulse' }],
        // (its own page's status card says the last error already)
        !title ? null : ['Last error', err ? h('span', { class: 'warn' }, wcErrorText(err).replace(/\.$/, ''), err.at_ms ? h('span', { title: at(err.at_ms) }, ` (${ago(err.at_ms)})`) : '') : faint('none'), { icon: 'warn' }],
        ['Cars', wcCarsText(c.cars, carName), { icon: 'car' }],
        ['Place', c.place ? placeName(c.place) : faint('none: its sessions are matched by time and power only'), { icon: 'pin' }],
        ['Last session', ss ? h('span', null, `${format(ss.energy_kwh, 'energy')} from the wall`, ss.end_ms ? faint(` · ended ${ago(ss.end_ms)}`) : faint(' · under way'), ss.energy_source === 'summed' ? faint(' · summed from the readings') : '') : faint('none yet'), { icon: 'bolt' }],
        ['Added', at(c.added_ms), { icon: 'calendar' }],
      ]),
    ];
  }

  return parts ? { parts, load, refresh, fix, gone: () => gone, titles: { shared: 'For every Wall Connector: how it is read', activity: 'Lifetime' } } : { el, load, refresh };
}
