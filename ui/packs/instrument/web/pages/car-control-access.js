// Car control: the dialog that says what one account may do (the "Car control" of an account on Settings: Server and
// access, and "Change" in Controls: Car control's list of who can do what), and the password dialog every change of car
// control goes through.
//
// A watch-only account gets a grant per car: its role (none, viewer, driver), the groups and single commands, the
// schedules, risky commands, the steps an admin asks of it, its car-code slot and an end date. An admin account can use
// everything that is on and gets no grant; on one's own account only one's car-code slots are set here. Nothing is sent
// until Save, and only the cars that were changed are; closing it with something changed asks first. The words and rules
// are in shared/carcontrol.js.
//
// API: GET/PUT accounts/{id}/car-control, GET settings/car-control (the commands there are).

import * as api from '../shared/api.js';
import { h, replace } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { CC_SETTINGS, CC_RISK, CC_RISK_THEIRS, CC_BASICS, ccAccountPath, ccGroup, ccVerb, ccGrant, ccGrantBody, ccSameGrant, ccGrantAdds, ccGrantWords, ccGrantChanges, ccGrantIdle, ccGrantOver, ccSlotProblem, ccErrorText } from '../shared/carcontrol.js';
import { addDays, dayKey, dayStart } from '../shared/time.js';
import { equipmentOf, noAnswer } from '../shared/carcommands.js';
import { icon } from '../core/icons.js';
import { pill, note } from '../core/page.js';
import { field } from '../core/form.js';
import { errorWords } from '../core/states.js';
import { confirmDialog, openDialog } from '../core/dialog.js';
import { flash } from '../core/flash.js';
import { date, clockZone } from '../core/fmt.js';
import { askPassword, STAY } from './settings-server-move.js';

export const ccWords = (e) => ccErrorText(e) || (e?.message && e.status && e.status < 500 ? e.message : errorWords(e).text);

/**
 * A change of car control, with the person's password asked first: askControl(ctx, { title, intro, submit, danger,
 * less, extra, fail, run(cred, values) }) -> what run gave, { failed: error } or null (cancelled). less: the change only
 * takes away or protects more, so no two-step code is asked (one is after all when the server says so). fail(e): true
 * when the dialog shows the error itself (a field of `extra`) and stays; run may return STAY for the same. cred:
 * { confirm_password, code? }.
 */
export function askControl(ctx, { title, intro = null, submit, danger = false, less = false, extra = [], fail = null, run }) {
  return askPassword(ctx, {
    title, submit, danger, extra, noCode: less, intro: intro && h('div', { class: 'cc-access cc-intro' }, typeof intro === 'string' ? h('p', null, intro) : intro),
    run: async (cred, values) => {
      try {
        return (await run({ confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) }, values)) ?? {};
      } catch (e) {
        // (the page was left: what was refused is told in a note already, core/router.js)
        if (e?.name === 'AbortError') throw e;
        if (e.code === 'password_needed') e.code = 'wrong_password';
        if (e.code === 'wrong_code') e.code = 'wrong_two_step';
        if (['wrong_password', 'wrong_two_step'].includes(e.code) || e.status === 429) throw e;
        if (fail?.(e)) return STAY;
        return { failed: e };
      }
    },
  });
}

/** A box to tick with the line that says what it leaves open or stops (CC_RISK), which follows the box. */
export function riskBox({ label, risk, checked, disabled = false, name = null, extra = null, onchange = null }) {
  const line = h('p', { class: 'note cc-risk' });
  const input = h('input', { type: 'checkbox', checked, disabled, name, onchange: (e) => { sync(); onchange?.(e.target.checked); } });
  const sync = () => { line.textContent = input.checked ? risk.on : risk.off; line.classList.toggle('is-on', input.checked); };
  sync();
  return { el: h('div', { class: 'cc-step' }, h('label', { class: 'check' }, input, h('span', null, label)), line, extra), input, sync };
}

export const riskyTag = () => h('span', { class: 'tag tag--warm', title: 'A risky command: it opens the car, or turns a protection off' }, 'Risky');

// a day typed here ends at midnight after it, in the zone the pages show times in
const dayText = (ms, tz) => dayKey(ms - 1, tz);
const dayEnd = (t, tz) => (/^\d{4}-\d{2}-\d{2}$/.test(t) ? dayStart(addDays(t, 1), tz) : null);

const slotField = (name, value, hint) => field({ label: name === 'admin_cc' ? 'Your car-code slot' : 'Car-code slot', name, value: value || '', hint,
  attrs: { placeholder: 'cc-1a2b3c4d', autocomplete: 'off', spellcheck: 'false', maxlength: '11' } });

/** One car's part of a watch-only account's dialog. */
function grantForm({ row, name, groups, twoStep, has, tz }) {
  const tiers = Object.fromEntries(groups.flatMap((x) => x.verbs.map((v) => [v.verb, v.tier])));
  const unpaired = ['unpaired', 'awaiting_pi_key'].includes(row.pairing);
  const first = ccGrant(row.grant);
  const g = ccGrant(row.grant);
  // (a command the car has no parts for is not listed; what was set for it stays)
  const given = groups.filter((x) => !x.admin_only && x.group !== 'schedules').map((x) => ({ ...x, verbs: x.verbs.filter((v) => has(v.verb)) }));
  const said = h('span', { class: 'faint cc-said' });
  const more = h('div', { class: 'cc-grant' });
  const err = h('p', { class: 'form-error', role: 'alert', hidden: true });
  const idle = h('div', { class: 'cc-idle', role: 'status' });
  const toggle = (list, x, on) => { const i = list.indexOf(x); if (on && i < 0) list.push(x); if (!on && i >= 0) list.splice(i, 1); };
  let singles = false, slot = null, end = null;
  const pick = (label, options, value, set, cls = null) => {
    const s = h('select', { class: ['select', cls], 'aria-label': label, onchange: () => { set(s.value); say(); } }, options.map(([v, t]) => h('option', { value: v, selected: v === value }, t)));
    return s;
  };
  const role = pick(`What ${name} is to this account`, [['none', 'No access'], ['viewer', 'Viewer: sees the car’s controls, sends nothing'], ['driver', 'Driver: sends what is ticked here']],
    first.role, (v) => { g.role = v; draw(); });

  const verbRow = (v) => h('li', { class: 'cc-verb' }, h('span', null, ccVerb(v.verb), ' ', v.tier === 2 ? riskyTag() : null),
    pick(ccVerb(v.verb), [['', 'As its group'], ['allow', 'Allowed'], ['deny', 'Not allowed']], g.deny.includes(v.verb) ? 'deny' : g.allow.includes(v.verb) ? 'allow' : '',
      (k) => { toggle(g.allow, v.verb, k === 'allow'); toggle(g.deny, v.verb, k === 'deny'); }, 'cc-verb-pick'));

  function maySend() {
    const onCar = (x) => row.groups.includes(x);
    return h('div', { class: 'cc-part' },
      h('div', { class: 'cc-part-head' }, h('h4', null, 'May send'),
        h('button', { class: 'btn btn--sm', type: 'button', title: 'Comfort, charging and alerts, lock the car and turn Sentry Mode on', onclick: () => { g.groups = [...CC_BASICS.groups]; g.allow = [...CC_BASICS.allow]; g.deny = []; draw(); } }, 'Driver basics')),
      h('div', { class: 'cc-groups' }, given.map((x) => h('div', { class: 'cc-group' },
        h('label', { class: 'check' }, h('input', { type: 'checkbox', name: `group-${x.group}`, checked: g.groups.includes(x.group), onchange: (e) => { toggle(g.groups, x.group, e.target.checked); say(); } }), h('span', null, ccGroup(x.group).name)),
        h('p', { class: 'note' }, ccGroup(x.group).text, onCar(x.group) ? null : h('b', null, ' (off for this car now)'))))),
      h('div', { class: 'cc-group' },
        h('label', { class: 'check' }, h('input', { type: 'checkbox', name: 't2', checked: g.t2, onchange: (e) => { g.t2 = e.target.checked; say(); } }), h('span', null, 'Risky commands too')),
        h('p', { class: 'note' }, 'What opens the car, or turns Sentry Mode off. Without this, every risky command stays off for them, also one that is allowed by name.')),
      idle,
      h('details', { class: 'cc-more', open: singles, ontoggle: (e) => { singles = e.currentTarget.open; } }, h('summary', null, 'Single commands'),
        given.map((x) => [h('h5', null, ccGroup(x.group).name), h('ul', { class: 'cc-verbs' }, x.verbs.filter((v) => !v.admin_only).map(verbRow))])));
  }
  function before() {
    slot = slotField('cc_slot', g.cc_slot, `Made on the Sentry USB: Car codes › Add person. ${row.car_code ? 'This car asks for the car code: without a slot they can’t send risky commands.' : 'Only needed while the car asks for the car code.'}`);
    slot.input.addEventListener('input', () => { g.cc_slot = slot.input.value.trim().toLowerCase() || null; say(); });
    return h('div', { class: 'cc-part' }, h('h4', null, 'Before a risky command'),
      [['password', 'Ask for their password'], ['code', 'Ask for their 2FA code']].map(([k, label]) => riskBox({
        label, risk: CC_RISK_THEIRS[k], checked: g.min[k], name: `min-${k}`, onchange: (on) => { g.min[k] = on; say(); },
        extra: k === 'code' && !twoStep ? h('p', { class: 'note warn' }, 'They have no two-step sign-in: with this on they can’t send risky commands until they set it up.') : null,
      }).el),
      // (there are no car codes before there is a Sentry USB to make them on)
      unpaired && !g.cc_slot ? h('details', { class: 'cc-more' }, h('summary', null, 'Car-code slot'), slot.el) : slot.el);
  }

  function draw() {
    const driver = g.role === 'driver';
    if (!driver && g.sched === 'edit') g.sched = 'view';
    slot = null; end = null;
    if (g.role === 'none') { replace(more); say(); return; }
    end = field({ label: 'Last day', name: 'expires', type: 'date', value: g.expires_ms == null ? '' : dayText(g.expires_ms, tz), attrs: { min: dayKey(api.now(), tz) }, hint: 'Their access ends after this day. Empty: no end.' });
    // (an end that is no whole day here, set elsewhere, stays as it is until the day is changed)
    end.input.addEventListener('input', () => { g.expires_ms = end.input.value ? dayEnd(end.input.value, tz) : null; say(); });
    replace(more,
      row.grant?.expires_ms != null && row.role == null ? h('p', { class: 'warn cc-line' }, icon('warn', 'ico--sm'), 'This access has ended. Give it a later day, or none, to bring it back.') : null,
      driver ? maySend() : null,
      h('div', { class: 'cc-part' }, h('h4', null, 'Schedules and battery warm-up'),
        pick('Schedules and battery warm-up', [['none', 'Not shown'], ['view', 'Sees them'], ...(driver ? [['edit', 'Changes them']] : [])], g.sched, (v) => { g.sched = v; }),
        row.groups.includes('schedules') ? null : h('p', { class: 'note' }, h('b', null, 'Off for this car now.'))),
      driver ? before() : null,
      h('div', { class: 'cc-part' }, h('h4', null, 'Until when'), end.el));
    say();
  }
  const ended = () => ccGrantOver(g, api.now());
  function say() {
    said.textContent = ended() ? `Ended on ${date(g.expires_ms - 1, tz)}. It was: ${ccGrantWords(g, tiers)}` : ccGrantWords(g, tiers);
    err.hidden = true;
    const off = ccGrantIdle(g, tiers);
    replace(idle, off.length ? h('div', { class: 'cc-alert' }, icon('warn'), h('div', null,
      h('p', null, `Allowed by name, but risky, so still off: ${off.map(ccVerb).join(', ')}.`),
      h('div', { class: 'cc-acts' }, h('button', { class: 'btn btn--sm', type: 'button', onclick: () => { g.t2 = true; draw(); more.querySelector('[name="t2"]')?.focus(); } }, 'Allow risky commands')))) : null);
  }
  draw();
  return {
    el: h('div', { class: 'cc-car-form' },
      unpaired ? note('No Sentry USB is paired with this car yet, so nothing can be sent. What you give here waits for it.') : row.on === false ? note('Control is off for this car now. What you give here works once it is on.') : null,
      h('label', { class: 'cc-role' }, h('span', { class: 'form-label' }, 'Role'), role), more, err), said, car: row.car,
    changed: () => !ccSameGrant(first, g), adds: () => ccGrantAdds(first, g), body: () => ccGrantBody(g), words: () => ccGrantChanges(first, g, { day: (ms) => date(ms - 1, tz), tiers, now: api.now() }),
    // (changed, and it counts for nothing all the same: said again once it is saved)
    over: () => (ended() ? `Their access to ${name} ended on ${date(g.expires_ms - 1, tz)}, so none of this counts until you give a later day or none.` : null),
    fault(t) { replace(err, icon('warn'), t); err.hidden = false; },
    check() {
      if (slot && g.cc_slot && ccSlotProblem(g.cc_slot)) { slot.setError(ccSlotProblem(g.cc_slot)); slot.input.focus(); return false; }
      const bad = !end ? null : end.input.validity?.badInput ? 'That is not a whole date.' : ended() && g.expires_ms !== first.expires_ms ? 'That day is over. Pick today or a later day, or leave it empty.' : null;
      if (bad) { end.setError(bad); end.input.scrollIntoView({ block: 'center' }); end.input.focus(); return false; }
      return true;
    },
  };
}

/** One's own car-code slot on a car. */
function slotForm({ row, name }) {
  const f = slotField('admin_cc', row.admin_cc, `Made on the Sentry USB of ${name}: Car codes › Add person. ${row.car_code ? 'This car asks for the car code: without a slot you can’t send risky commands.' : 'Only needed while the car asks for the car code.'}`);
  const now = () => f.input.value.trim().toLowerCase() || null;
  return {
    el: h('div', { class: 'cc-car-form' }, f.el), said: h('span', { class: 'faint cc-said' }, row.admin_cc ? 'Has a slot' : row.car_code ? 'No slot yet' : 'No slot'), car: row.car,
    changed: () => now() !== (row.admin_cc || null), adds: () => now() != null, body: now, words: () => [now() ? `Your car-code slot: ${now()}` : 'No car-code slot any more'], fault: (t) => f.setError(t),
    check() { const bad = now() && ccSlotProblem(now()); if (bad) { f.setError(bad); f.input.focus(); } return !bad; },
  };
}

/** Holds the dialog around `inside` open while dirty() and the person did not say that the changes may go: Escape, the
 * close button, Cancel, a link in it, and the browser when the page is closed. -> off() */
function guard(inside, dirty, cancelBtn) {
  const dlg = inside.closest('dialog');
  let sure = false, asking = false;
  const ask = async (then) => {
    if (asking) return;
    asking = true;
    const yes = await confirmDialog('What you changed here is not saved.', { title: 'Leave without saving?', ok: 'Leave without saving', danger: true });
    asking = false;
    if (yes) { sure = true; then(); }
  };
  const held = () => !sure && !dlg.hasAttribute('data-busy') && dirty();
  const close = () => dlg.close();
  dlg.addEventListener('keydown', (e) => { if (e.key === 'Escape' && held()) { e.preventDefault(); e.stopPropagation(); ask(close); } }, true);
  dlg.addEventListener('cancel', (e) => { if (e.target === dlg && held()) { e.preventDefault(); e.stopImmediatePropagation(); ask(close); } }, true);
  dlg.addEventListener('click', (e) => {
    const b = e.target.closest?.('button, a[href]');
    if (!b || !(b.matches('.dialog-head button, a[href]') || cancelBtn(b)) || !held()) return;
    e.preventDefault(); e.stopPropagation();
    ask(() => b.click());
  }, true);
  const leave = (e) => { if (dlg.isConnected && dirty()) { e.preventDefault(); e.returnValue = ''; } };
  window.addEventListener('beforeunload', leave);
  return () => window.removeEventListener('beforeunload', leave);
}

/**
 * The dialog: accessDialog(ctx, { account: { id, name }, carName(id), car }) -> true once something was saved. car: the
 * car whose part is open first (else the first one).
 */
export async function accessDialog(ctx, { account, carName, car = null }) {
  let a, groups, cars;
  try {
    [a, groups, cars] = await Promise.all([ctx.api.get(ccAccountPath(account.id), null, { maxAgeMs: 0 }), ctx.api.get(CC_SETTINGS, null, { maxAgeMs: 0 }).then((s) => s.groups),
      ctx.api.list('cars', { sort: 'custom', limit: 500 }).all({ max: 5000 }).catch(() => [])]);
  } catch (e) { flash(`Could not read what ${account.name} may do: ${ccWords(e)}`, { kind: 'error' }); return false; }
  if (!ctx.alive()) return false;
  const title = `Car control: ${a.name}`;
  if (!a.cars.length) {
    await openDialog({ title, body: h('p', null, `You and ${a.name} see no car in common. Give the account a car first (Edit, in the list of accounts).`) });
    return false;
  }
  if (a.admin && !a.own) {
    await openDialog({ title, body: h('div', { class: 'cc-access' },
      h('p', null, 'Admin: every command that is on for the cars they see. There is nothing to give them here.'),
      a.cars.some((r) => r.car_code) ? h('p', null, `A car here asks for the car code. Only ${a.name} can set their own car-code slot: they open Settings: Server and access and press Car control beside their name.`) : null,
      h('ul', { class: 'cc-plain' }, a.cars.map((r) => h('li', null, h('b', null, carName(r.car)), ' ', pill(r.on ? 'Control on' : 'Control off', { tone: r.on ? 'live' : 'plain' })))),
      note('To choose what they may do, make the account watch-only first (Edit, in the list of accounts).')) });
    return false;
  }
  const tz = clockZone(cars, ctx.tz);
  const forms = a.cars.map((row) => (a.admin ? slotForm({ row, name: carName(row.car) }) : grantForm({ row, name: carName(row.car), groups, tz, twoStep: a.two_step, has: equipmentOf(cars.find((c) => c.id === row.car)).has })));
  const one = forms.length === 1;
  const open = car && forms.some((f) => f.car === car) ? car : forms[0].car;
  const message = h('p', { class: 'form-message', role: 'alert', hidden: true });
  const say = (t) => { message.hidden = !t; message.textContent = t || ''; if (t) message.scrollIntoView({ block: 'nearest' }); };
  const unfold = (f) => { const d = f.el.closest('details.cc-car'); if (d) d.open = true; };
  let saved = false, told = false, saving = null;
  async function save() {
    say(null);
    const changed = forms.filter((f) => f.changed());
    if (!changed.length) { say('Nothing was changed.'); return false; }
    for (const f of changed) { unfold(f); if (!f.check()) return false; }
    const r = await askControl(ctx, {
      title: a.own ? 'Save your car-code slots?' : `Change what ${a.name} may do?`, submit: 'Save', less: !changed.some((f) => f.adds()),
      intro: h('div', { class: 'cc-access' }, changed.map((f) => h('div', null, h('p', null, h('b', null, carName(f.car))), h('ul', { class: 'cc-plain' }, f.words().map((t) => h('li', null, t)))))),
      // (it ends with the page, and says so below)
      run: (cred) => ctx.api.untilLeft.put(ccAccountPath(a.account), { version: a.version, [a.admin ? 'admin_cc' : 'cars']: Object.fromEntries(changed.map((f) => [f.car, f.body()])), ...cred })
        .catch((e) => { if (e?.name === 'AbortError') return { failed: e }; throw e; }),
    });
    if (!r) return false;
    if (r.failed) {
      const e = r.failed;
      if (!ctx.alive()) {
        // (the page was left while it was saved, and this dialog goes with it)
        told = true;
        flash(`Car control of ${a.name}: ${noAnswer(e) || e?.name === 'AbortError' ? 'you left the page before the answer came. The change may have been saved: open it again to look.' : ccWords(e)}`, { kind: 'error' });
        return false;
      }
      const hit = Object.entries(e.fields || {}).map(([k, t]) => [changed.find((f) => k.split('.')[1] === f.car), t]).find(([f]) => f);
      if (hit) { unfold(hit[0]); hit[0].fault(hit[1]); } else if (['stale_version', 'changed_meanwhile'].includes(e.code)) say('Someone else changed this meanwhile. Close this, look at their change, and try again.');
      else say(ccWords(e));
      return false;
    }
    saved = true;
    const over = changed.map((f) => f.over?.()).filter(Boolean);
    flash([a.own ? 'Saved your car-code slots.' : `Saved what ${a.name} may do.`, ...over].join(' '), over.length ? { kind: 'info' } : undefined);
    return true;
  }
  const dirty = () => !saved && forms.some((f) => f.changed());
  const shown = openDialog({
    title, wide: true, cls: 'cc-dialog',
    body: h('div', { class: 'cc-access' },
      a.own ? h('p', null, 'Admin: you can use every command that is on for your cars. Only your car-code slots are set here, and only by you.')
        : h('p', null, `What ${a.name} may do with each car. Only what is also on for the car works (`, h('a', { class: 'link', href: buildUrl('settings-car-control', { query: { car: open } }), onclick: (e) => e.target.closest('dialog')?.close() }, 'Controls: Car control'), ').'),
      forms.map((f) => (one ? h('section', null, h('h3', { class: 'cc-car-name' }, carName(f.car)), f.el)
        : h('details', { class: 'cc-car', open: f.car === open }, h('summary', null, h('b', null, carName(f.car)), f.said), f.el))),
      message),
    actions: [{ label: 'Cancel', value: false }, { label: 'Save', kind: 'primary', value: true, onClick: () => (saving = save()) }],
  });
  const off = guard(message, dirty, (b) => b === b.closest('.dialog-actions')?.firstElementChild);
  await shown;
  off();
  await saving; // (this dialog goes with its page, before what was being saved has ended)
  if (dirty() && !ctx.alive() && !told) flash(`Car control of ${a.name}: the page was left, so your changes were not saved.`, { kind: 'info' });
  return saved;
}
