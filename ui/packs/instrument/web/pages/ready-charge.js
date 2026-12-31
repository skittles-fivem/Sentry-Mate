// "Ready to drive" on the Schedules page (docs/car-control.md, J.10): the car charged to a % by the time somebody leaves,
// and no sooner, with its battery warm too where the plan says so. Sentry Mate runs these itself, so the panel stands also
// where the Sentry USB shares no schedules of its own.
//
//   const r = readyPanel(ctx, { car, name });
//   await r.load();      reads the plans; r.el stays hidden for an account that may not see them
//   r.load() again on news of a command or of the link
//
// The words are in ready-math.js.

import * as api from '../shared/api.js';
import { noAnswer } from '../shared/carcommands.js';
import { h } from '../shared/dom.js';
import { formatTime } from '../shared/time.js';
import { getUnits } from '../shared/units.js';
import { confirmDialog, dialogBusy, openDialog } from '../core/dialog.js';
import { flash } from '../core/flash.js';
import { dur, qt, when } from '../core/fmt.js';
import { field, form } from '../core/form.js';
import { icon } from '../core/icons.js';
import { morphChildren } from '../core/morph.js';
import { note, panel, tag } from '../core/page.js';
import { commands, daysField, tempField, timeField } from './schedules-dialogs.js';
import * as M from './ready-math.js';

const clock = (min) => formatTime(min * 60_000, 'UTC');

export function readyPanel(ctx, { car, name }) {
  const path = api.apiPath`cars/${car}/control/ready`;
  const el = h('div', { class: 'rd-box', hidden: true });
  const unit = getUnits().temperature === 'f' ? 'f' : 'c';
  let d = null, busy = false;
  const plan = (id) => d.items.find((p) => p.id === id) || null;

  async function load() {
    try { d = await ctx.api.get(path, null, { fresh: true }); } catch (e) { if (e?.status === 404) d = null; }
    if (ctx.alive()) paint();
  }

  /** One change at a time; what goes wrong is said, and the panel shows what is saved. */
  async function doing(f, done = null) {
    if (busy) return;
    busy = true;
    try { await f(); if (done) flash(done); } catch (e) {
      if (e?.name !== 'AbortError') flash(noAnswer(e) ? 'No answer came. Look at what is shown now, then try again.' : e.message, { kind: 'error' });
    } finally { busy = false; await load(); }
  }
  const put = (p, change) => api.put(api.apiPath`cars/${car}/control/ready/${p.id}`, { ...M.bodyOf(p), ...change });

  async function edit(p = null) {
    const v = p || M.FRESH;
    const minute = timeField({ name: 'minute', label: 'Ready at', value: v.minute, hint: 'In the car’s own time.' });
    const pct = (n, label, hint) => field({ name: n, label, type: 'number', value: v[n], hint, attrs: { min: 50, max: 100, step: 1 } });
    const once = field({ name: 'once', label: 'Only once', type: 'checkbox', value: v.once, hint: 'The next time it is that late, then it turns itself off.' });
    const days = daysField({ value: v.days });
    const heat = field({ name: 'heat', label: 'Heat the battery too', type: 'checkbox', value: v.heat, hint: d.may_heat ? 'In the last 45 minutes, while plugged in, so it is warm when you leave.' : 'Your account may not use this car’s climate, so it can’t be turned on here.' });
    heat.input.disabled = !d.may_heat && !v.heat;
    const to = tempField({ name: 'heat_to_dc', label: 'Heat to', value: v.heat_to_dc, unit, hint: `Heating stops about here, and starts again when the battery is ${unit === 'f' ? '5 °F' : '3 °C'} cooler, until the time above or you unplug. ${unit === 'f' ? '77 °F' : '25 °C'} is plenty for driving. The car itself goes to about ${unit === 'f' ? '120 °F' : '50 °C'} for fast charging, which is more than a daily drive needs.` });
    const again = () => { days.el.hidden = once.input.checked; to.el.hidden = !heat.input.checked; };
    for (const x of [once, heat]) x.input.addEventListener('change', again);
    again();
    const f = form({
      fields: [minute, pct('pct', 'Charge to (%)'), pct('back_pct', 'Everyday limit (%)', 'The car waits at this, and goes back to it after.'), once, days, heat, to], submit: p ? 'Save' : 'Add', cls: 'sc-form',
      onSubmit: async (values) => {
        // (a temperature that is not used is not looked at)
        const { body, errors } = M.check({ ...values, heat_to_dc: values.heat ? values.heat_to_dc : v.heat_to_dc, on: p ? p.on : true }, unit);
        if (Object.keys(errors).length) { f.setErrors(errors); f.fields.find((x) => errors[x.name])?.input.focus(); return; }
        await (p ? put(p, body) : api.post(path, body));
        dialogBusy(f.el, false);
        f.el.closest('dialog')?.close();
        if (ctx.alive()) await load();
      },
    });
    f.el.querySelector('.form-actions').prepend(h('button', { class: 'btn', type: 'button', onclick: () => f.el.closest('dialog').close() }, 'Cancel'));
    await openDialog({ title: p ? 'Change when it is ready' : 'Ready to drive', body: f.el, actions: [], cls: 'sc-dialog' });
  }

  async function remove(p) {
    if (await confirmDialog(`Delete “${title(p)}” on ${name}?`, { title: 'Delete it?', ok: 'Delete', danger: true }) && ctx.alive()) doing(() => api.del(api.apiPath`cars/${car}/control/ready/${p.id}`));
  }

  /** The car's limit is above the everyday one: it would charge past it long before. */
  const lower = (pct) => doing(() => commands.send({ path: api.apiPath`cars/${car}/commands`, verb: 'set-charge-limit', args: { pct }, about: `${path} limit` }), `Sent: charge limit ${pct}%.`);

  const title = (p) => `${p.pct}%${p.heat ? ' and warm' : ''} by ${clock(p.minute)}`;
  const at = (ms) => when(ms, d.time_zone);
  const line = (x, ic = null) => (x?.text ? h('p', { class: ['rd-now', `rd-now--${x.tone}`] }, ic || x.tone === 'warn' ? icon(x.tone === 'warn' ? 'warn' : ic, 'ico--sm') : null, h('span', null, x.text)) : null);
  const setUp = () => (ctx.admin ? h('a', { class: 'link', href: `/settings/car-control?car=${encodeURIComponent(car)}` }, 'Open Car control') : null);
  const off = (x) => (x ? h('div', { class: 'sc-job sc-job--warn' }, icon('warn', 'ico--sm'), h('span', { class: 'sc-job-text' }, x.text), x.fix ? setUp() : null) : null);

  function row(p) {
    const t = title(p), says = { when: at, now: api.now(), unit };
    const again = () => plan(p.id);
    const heatOff = !p.heat && !d.may_heat;
    return h('li', { class: ['sc-item rd-item', !p.on && p.phase === 'off' && 'is-off'], dataset: { ready: p.id } },
      h('div', { class: 'sc-item-main' },
        h('div', { class: 'sc-item-head' }, h('h3', null, t), p.may_edit ? null : tag(p.on ? 'On' : 'Off', p.on ? 'live' : 'plain')),
        h('p', { class: 'sc-when' }, M.daysOf(p)),
        line(M.nowText(p, says), 'bolt'), line(M.heatText(p, says), 'thermo'),
        h('p', { class: 'sc-facts' }, [`Everyday limit ${p.back_pct}%`, p.phase === 'waiting' ? M.takesText(p, { dur, kw: (n) => qt(n, 'power') }) : null].filter(Boolean).map((x) => h('span', null, x))),
        h('p', { class: 'sc-origin' }, [p.by && !p.you ? `By ${p.by}` : null, M.lastText(p.last, at)].filter(Boolean).join(' · '))),
      p.may_edit ? h('div', { class: 'sc-item-side' },
        h('button', { class: ['btn btn--sm rd-heat', p.heat && 'is-on'], type: 'button', 'aria-pressed': String(p.heat), 'aria-disabled': heatOff ? 'true' : null, title: heatOff ? 'Your account may not use this car’s climate.' : 'Heat the battery too, so it is warm when you leave', 'aria-label': `${t}: heat the battery too`,
          onclick: () => { const x = again(); if (heatOff) flash('Your account may not use this car’s climate.', { kind: 'info' }); else if (x) doing(() => put(x, { heat: !x.heat })); } }, icon('thermo', 'ico--sm'), 'Heat battery'),
        h('span', { class: 'switch' }, h('input', { type: 'checkbox', 'aria-label': `${t}: turned on`, dataset: { readyOn: p.id }, onchange: (e) => { const x = again(), to = e.currentTarget.checked; if (x) doing(() => put(x, { on: to })); } }), h('i')),
        h('button', { class: 'btn btn--sm', type: 'button', 'aria-label': `Edit ${t}`, onclick: () => again() && edit(again()) }, 'Edit'),
        h('button', { class: 'btn btn--ghost btn--icon btn--sm sc-del', type: 'button', title: 'Delete', 'aria-label': `Delete ${t}`, onclick: () => again() && remove(again()) }, icon('x'))) : null,
      p.why_not !== d.why_not ? off(M.offText(p.why_not)) : null,
      p.heat && !p.why_not ? off(M.offText(p.heat_why_not, 'heat')) : null);
  }

  function paint() {
    el.hidden = !d;
    if (!d) return;
    const edits = d.level === 'edit', full = d.items.length >= d.most;
    const on = d.items.filter((p) => p.on && p.may_edit), limit = d.car.limit_pct;
    // (while one of them holds the limit up, it belongs there)
    const held = d.items.some((p) => !['waiting', 'off'].includes(p.phase));
    const back = on.length ? Math.min(...on.map((p) => p.back_pct)) : null;
    morphChildren(el, [panel({ title: 'Ready to drive', icon: 'bolt', cls: 'sc-section rd-panel', side: edits ? h('button', { class: 'btn btn--sm', type: 'button', 'aria-label': 'Add a time to be ready', 'aria-disabled': full ? 'true' : null, onclick: () => (full ? flash(`A car has at most ${d.most} of these.`, { kind: 'info' }) : edit()) }, icon('plus', 'ico--sm'), 'Add') : null },
      note('Charged, and warm if you like, right when you leave. Until then the car waits at its everyday limit, so it doesn’t sit full. Sentry Mate starts it, so this server and the Sentry USB must be on then.'),
      d.items.length ? off(M.offText(d.why_not)) : null,
      !d.why_not && !held && back != null && limit > back ? h('div', { class: 'sc-job sc-job--warn', dataset: { limit: '' } }, icon('warn', 'ico--sm'), h('span', { class: 'sc-job-text' }, `The car’s limit is ${limit}% now, so it charges past ${back}% as soon as it is plugged in.`),
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => lower(back) }, `Set it to ${back}%`)) : null,
      d.items.length ? h('ul', { class: 'sc-list' }, d.items.map(row)) : h('p', { class: 'sc-none' }, 'None'))]);
    for (const i of el.querySelectorAll('input[data-ready-on]')) i.checked = !!plan(i.dataset.readyOn)?.on;
  }

  return { el, load, seen: () => !!d };
}
