// Schedules (docs/car-control.md, S.6): everything the car and its Sentry USB do by the clock, as the Sentry USB sent it
// last: charging and preconditioning (kept in the car), battery heat and the battery warm-up (kept on the Pi), and what
// changed lately. The list here is a copy of the Pi's, never the source: a change is sent to the Pi as a command and the
// list moves only when the Pi's new one arrives, so
//   - nothing the page draws sends anything: only a press does, each with a key of its own (no echo);
//   - a switch shows what the list says, or what is on its way to it;
//   - a change the Pi refuses because the schedule is another one by now comes back with both beside each other.
// Two things are read: GET /cars/{car}/schedules, and for the gear, the clock and the banners GET /cars/{car}/control
// (may be missing: the server then refuses what can't be done). Both again on each `sched` event and on a command's end.
//
// The rules and words are in schedules-math.js, the fields and dialogs in schedules-dialogs.js.

import * as api from '../shared/api.js';
import { argErrors, earlierText, eitherText, noAnswer } from '../shared/carcommands.js';
import { h, replace } from '../shared/dom.js';
import { formatTime, getAccountZone, zoneName, zoneOffset } from '../shared/time.js';
import { getUnits } from '../shared/units.js';
import { refreshAccess, schedLevel } from '../core/control-access.js';
import { confirmDialog } from '../core/dialog.js';
import { flash } from '../core/flash.js';
import { agoEl, ago, when } from '../core/fmt.js';
import { field, form, showApiError } from '../core/form.js';
import { icon } from '../core/icons.js';
import { keepEl, morphChildren } from '../core/morph.js';
import { note, pageHead, panel, pill, tag } from '../core/page.js';
import { emptyState, statePanel } from '../core/states.js';
import * as state from '../shared/state.js';
import { choiceField, commands, conflictDialog, daysField, itemDialog, tempField, timeField } from './schedules-dialogs.js';
import * as M from './schedules-math.js';

export const id = 'schedules';
export const css = true;

const SLOW_MS = 3000, UNKNOWN_MS = 10_000, SAVED_MS = 12_000;

/** '5:00 AM' of minutes after midnight, the way the person reads times. */
const clock = (min) => formatTime(min * 60_000, 'UTC');
/** 'today, 7:17 AM' inside a sentence. */
const asOf = (ms, tz) => when(ms, tz).replace(/^(Today|Yesterday)/, (w) => w.toLowerCase());
const browserZone = () => getAccountZone() || Intl.DateTimeFormat().resolvedOptions().timeZone;

export async function mount(ctx) {
  const car = ctx.car.id, name = ctx.car.name;
  const path = api.apiPath`cars/${car}/schedules`, unit = getUnits().temperature === 'f' ? 'f' : 'c';

  await refreshAccess({ fresh: true });
  if (!ctx.alive()) return;
  if (schedLevel(car) === 'none') {
    replace(ctx.view, pageHead({ eyebrow: name, title: 'Schedules' }), statePanel(emptyState({
      icon: 'calendar', title: 'Schedules are not available for this car',
      text: ctx.admin ? 'They come from the car\'s Sentry USB. In Car control, pair it and turn on control for this car. Then tick "Schedules and battery warm-up" under What may be sent, and save.' : 'They come from the car\'s Sentry USB. An admin can pair it and let your account see its schedules.',
      action: ctx.admin ? h('a', { class: 'btn btn--primary', href: `/settings/car-control?car=${encodeURIComponent(car)}` }, 'Open Car control') : h('a', { class: 'btn', href: state.linkTo('car', { car }) }, 'Car overview'),
    })));
    ctx.ready();
    return;
  }

  /* ---------------------------------------------------------------- what the page knows */
  let d = null, c = M.readControl(null), readAt = 0, places = [];
  const jobs = new Map(), gone = new Set();   // what was sent from here (and is still said), and what was put away
  let locals = 0, dialogs = 0, warm = null;

  const read = async () => {
    const [list, control] = await Promise.all([ctx.api.get(path), ctx.api.get(api.apiPath`cars/${car}/control`).catch(() => null)]);
    d = list; c = M.readControl(control); readAt = api.now();
    takePending();
  };
  const placesIn = ctx.api.get('places', { limit: 500 }).then((r) => { places = r.items || []; }, () => {});
  await Promise.all([read(), placesIn]);
  if (!ctx.alive()) return;

  const item = (i) => d.items.find((x) => x.id === i) || null;
  const wu = () => d.warmup?.settings || item('wu');
  const asleep = () => c.asleep === true || d.car_read?.state === 'asleep';
  const heard = () => (d.warmup?.status_age_ms == null ? d.recv_ms : readAt - d.warmup.status_age_ms);
  const mayEdit = () => d.level === 'edit';
  const may = (verb) => d.verbs.some((v) => v.verb === verb);
  const B = () => M.blocks(d, c);
  // the car takes one change of its own schedules at a time (409 busy); those on the Pi wait for nothing
  const carBusy = () => [...jobs.values()].some((j) => j.verb.startsWith('sched-') && M.isCar(j.type || M.typeOfId(j.item)) && ['sending', 'queued', 'accepted'].includes(j.status));
  const openJob = (i) => [...jobs.values()].find((j) => j.item === i && !M.isFailed(j) && !j.outcome) || null;
  const place = (lat, lon) => M.placeAt(places, lat, lon)?.name || 'Other location';
  const piTime = () => (d.tz ? `The Sentry USB's time: ${zoneName(api.now(), d.tz, { style: 'long' })}.` : null);
  /** ' (8:00 AM your time)' for a time of the Pi when the reader's clock differs. */
  function mine(min) {
    if (!d.tz) return null;
    const z = browserZone(), off = Math.round((zoneOffset(api.now(), z) - zoneOffset(api.now(), d.tz)) / 60_000);
    if (!off) return null;
    const t = M.shiftMin(min, off);
    return `${clock(t.min)} your time${t.day ? `, the day ${t.day > 0 ? 'after' : 'before'}` : ''}`;
  }

  /* ---------------------------------------------------------------- commands */

  /** The server's own list of what is under way: from another tab or before a reload too. */
  function takePending() {
    const there = new Set();
    for (const p of d.pending || []) {
      if (!M.isSched(p.verb)) continue;
      // a press of Start or Stop heating without an answer had arrived: the next one is another command. (An edit keeps
      // its key: saving it again from its dialog is the same edit, and its base_version tells a later one apart.)
      const lost = M.isHeat(p.verb) && p.you !== false && commands.arrived({ path: `${path}/commands`, verb: p.verb, args: {} }, p);
      if (lost) for (const o of [...jobs.values()]) if (o.code === 'network' && o.verb === p.verb) drop(o);
      if (gone.has(p.id)) continue;
      there.add(p.id);
      let j = jobs.get(p.id);
      if (!j) {
        if (M.isHeat(p.verb) && p.status === 'done' && !lost) continue; // (the live status says the rest)
        const { base_version, item: i, type, ...args } = p.args || {}; // eslint-disable-line no-unused-vars
        // (what a press without an answer became)
        for (const o of [...jobs.values()]) if (o.code === 'network' && o.verb === p.verb && o.item === (p.item ?? null)) drop(o);
        j = { id: p.id, verb: p.verb, type: type || M.typeOfId(p.item), item: p.item ?? null, args: p.args ? args : undefined, name: args.name, sent_ms: readAt, at_ms: null };
      }
      for (const k of ['item', 'status', 'ver', 'code', 'msg', 'read_back', 'at_ms', 'deadline_ms']) if (p[k] != null) j[k] = p[k];
      jobs.set(p.id, j);
      if (p.outcome && !j.outcome) settle(j, p.outcome);
      fade(j);
    }
    for (const j of jobs.values()) {
      if (j.outcome) continue;
      const o = M.outcome(j, d, readAt);
      if (o) settle(j, o);
      else if (j.id && !there.has(j.id) && (j.status === 'queued' || j.status === 'accepted') && readAt - j.sent_ms > SLOW_MS) ask(j);
    }
  }
  function settle(j, o) {
    j.outcome = o;
    if (o === 'cleared') { drop(j); return; }
    if (o !== 'saved') return;
    // a deleted schedule has no row left to say it in
    if (!item(j.item) && j.verb === 'sched-delete') { drop(j); flash(`${M.jobTitle(j).replace('Delete', 'Deleted')}.`); return; }
    setTimeout(() => { if (ctx.alive()) { drop(j); paint(); } }, SAVED_MS);
  }
  /** A press of Start or Stop heating that is done is said for a while: no list has it. */
  function fade(j) {
    if (j.fading || j.status !== 'done' || !M.isHeat(j.verb)) return;
    j.fading = true;
    setTimeout(() => { if (ctx.alive()) { drop(j); paint(); } }, SAVED_MS);
  }
  function drop(j) { for (const [k, v] of jobs) if (v === j) jobs.delete(k); if (j.id) gone.add(j.id); }

  /** No event told how it ended: its own row does, where the server has one. */
  async function ask(j) {
    if (j.asked && readAt - j.asked < SLOW_MS) return;
    j.asked = readAt;
    const r = await ctx.api.get(api.apiPath`cars/${car}/commands/${j.id}`).catch(() => null);
    if (r?.status && ctx.alive()) take(r);
  }

  /** A command's news: an event, or its row. When it ended by the Pi's clock (j.at_ms) only the list's answer says. */
  function take(ev) {
    const j = jobs.get(ev.id);
    if (!j || M.isFailed(j) || (j.status === 'done' && ev.status !== 'done')) return;
    for (const k of ['status', 'code', 'msg']) if (ev[k] !== undefined) j[k] = ev[k];
    const s = ev.sched || null;
    if (s?.ver != null) { j.ver = s.ver; j.read_back = s.read_back !== false; j.item = s.item ?? j.item; }
    fade(j);
    if (j.status === 'refused' && j.code === 'changed_on_pi') { reload().then(() => { if (!dialogs && j.args) review(j); }); }
    paint();
  }

  /**
   * Sends a command and follows it. Throws the ApiError when the server does not take it. what: { verb, type, item,
   * name, args (its fields), base } (base: the list version the change was made on).
   */
  async function send(what) {
    const { verb, type, item: i = null, args = {}, base = d.ver } = what;
    const j = { ...what, item: i, args, status: 'sending', sent_ms: api.now() };
    const key = `l${++locals}`, before = new Set([...(d.pending || []).map((p) => p.id), ...jobs.keys(), ...gone]);
    jobs.set(key, j);
    paint();
    const body = M.isHeat(verb) ? {} : verb === 'sched-delete' ? { base_version: base, item: i }
      : verb === 'warmup-set' ? { base_version: base, ...args } : { base_version: base, ...(i ? { item: i } : {}), type, ...args };
    let r;
    // (Start and Stop heating are about one thing, and so are two edits of one schedule; a new one is about itself)
    const about = M.isHeat(verb) ? `${path} heat` : i && `${path} ${i}`;
    try { r = await commands.send({ path: `${path}/commands`, verb, args: body, about, before }); } catch (e) {
      // it may have arrived: the list says so
      if (noAnswer(e)) setTimeout(() => { if (ctx.alive()) reload(); }, 0);
      throw e;
    } finally { jobs.delete(key); if (!r) paint(); }
    Object.assign(j, { id: r.id, status: r.status, deadline_ms: r.exec_deadline_ms, sent_ms: r.earlier_ms ?? api.now(), earlier_ms: r.earlier_ms, either: r.either });
    // one sent before it may have replaced what this row last said
    for (const o of [...jobs.values()]) if ((i ? o.item === i : M.isHeat(verb) && M.isHeat(o.verb)) && (M.isFailed(o) || o.outcome)) drop(o);
    gone.delete(r.id);
    jobs.set(r.id, j);
    // nothing was sent for this press: what became of the one before it is in the list, or in its own row
    if (r.earlier_ms != null || r.either) setTimeout(() => { if (ctx.alive()) reload(); }, 0);
    setTimeout(() => { if (ctx.alive() && j.status === 'queued') { j.slow = true; paint(); } }, SLOW_MS);
    paint();
    return j;
  }

  const isConflict = (e) => e?.status === 409 && e.code === 'changed_on_pi' || e?.status === 400 && e.code === 'bad_args' && !!argErrors(e)?.base_version;
  /** The server's no, in words. */
  function refusal(e) {
    if (e.status === 429) {
      const s = e.detail?.retry_after_s ?? (e.retryAfterMs ? e.retryAfterMs / 1000 : null);
      return `Too many changes in a short time.${s ? ` Try again in ${s > 90 ? `${Math.ceil(s / 60)} minutes` : `${Math.ceil(s)} seconds`}.` : ' Wait a little, then try again.'}`;
    }
    if (noAnswer(e)) return M.reasonText('network');
    if (e.code === 'bad_args' && argErrors(e)) return Object.values(argErrors(e)).join(' ');
    if (e.status === 400 || e.status === 401 || e.status >= 500) return e.message;
    return M.reasonText(e.code, { msg: e.message, reason: e.detail?.reason });
  }
  /** The page was left while something was sent, and it went wrong: a note on the next page says so. */
  function sayLeft(what, e) {
    if (e?.status === 401) return;   // (signed out)
    const t = noAnswer(e) ? 'you left the page before an answer came. It may have arrived: look in Schedules.'
      : isConflict(e) ? 'not saved. It changed on the Sentry USB or in the car first. Open Schedules to do it again.'
        : `not ${M.isHeat(what.verb) ? 'done' : 'saved'}. ${refusal(e)}`;
    flash(`${M.jobTitle(what)}: ${t}`, { kind: 'error' });
  }
  /** Sends something that has no dialog of its own open: what goes wrong is said in its row. */
  async function sendFromRow(what) {
    try { await send(what); } catch (e) {
      if (!ctx.alive()) { sayLeft(what, e); return; }
      if (isConflict(e)) { await conflict(what); return; }
      jobs.set(`l${++locals}`, { ...what, item: what.item ?? null, status: 'refused', code: noAnswer(e) ? 'network' : 'server', superseded: e.superseded, msg: refusal(e), sent_ms: api.now(), at_ms: api.now() });
      paint();
      if (e.status === 409 || e.status === 403) reload();
    }
  }

  /* ---------------------------------------------------------------- a change that met another */

  const review = (j) => { drop(j); paint(); return conflict(j); };

  /** The list is read again; what was asked for stands beside what is there now, and can be sent again on that. */
  async function conflict(what) {
    await reload();
    if (!ctx.alive()) return;
    if (what.verb === 'sched-add') { await editDialog({ type: what.type, draft: what.args, isNew: true }); return; }
    const now = item(what.item);
    if (!now && what.verb === 'sched-delete') { flash('It was deleted on the Sentry USB or in the car already.', { kind: 'info' }); return; }
    dialogs++;
    const r = await conflictDialog({ name: now ? M.titleOf(now) : what.name, verb: what.verb, deleted: !now,
      rows: now && what.verb !== 'sched-delete' ? M.differences(now.type, now, what.args, { clock, unit, place }) : [] });
    dialogs--;
    if (!ctx.alive()) return;
    if (what.verb === 'warmup-set' && r !== 'apply') { if (r === 'edit') warm.load(what.args, true); else warm.load(wu(), false); paint(); return; }
    if (r === 'apply') await sendFromRow({ ...what, base: d.ver });
    else if (r === 'edit') await editDialog({ type: now.type, draft: what.args, of: now });
  }

  /* ---------------------------------------------------------------- what a press does */

  const off = (it) => confirmDialog(`Turn off ${it.name ? `"${it.name}"` : `this ${M.KINDS[it.type].one}`} on ${name}? It stays in the list, and you can turn it on again.`, { title: 'Turn it off?', ok: 'Turn off' });

  // (asked each time: the car may have moved since the last dialog)
  async function whereIsIt() {
    const n = await ctx.api.get(api.apiPath`cars/${car}/now`, null, { fresh: true }).catch(() => null);
    const v = (x) => (x && typeof x === 'object' ? x.value : x), l = n?.location;
    const lat = v(l?.lat), lon = v(l?.lon), at = l?.lat?.at_ms;
    return Number.isFinite(lat) && Number.isFinite(lon) ? { lat, lon, name: l.place?.name || null, age_ms: Number.isFinite(at) ? Math.max(0, api.now() - at) : null } : null;
  }

  /** The dialog of a schedule: a new one, one of the list (of), or a change to make once more (draft). */
  async function editDialog({ type, of = null, draft = null, isNew = !of }) {
    if (dialogs) return;
    dialogs++;
    const base = d.ver;
    let met = null;
    try {
      const at = M.isCar(type) ? await whereIsIt() : null;
      const near = at && M.placeAt(places, at.lat * 1e6, at.lon * 1e6);
      const start = draft ? M.draftOf(type, draft) : of ? M.draftOf(type, of) : M.freshDraft(type, near ? { lat: Math.round(near.lat * 1e6), lon: Math.round(near.lon * 1e6) } : at && { lat: Math.round(at.lat * 1e6), lon: Math.round(at.lon * 1e6) });
      if (!ctx.alive()) return;
      await itemDialog({
        ctx, type, isNew, unit, places, here: at, piTime: piTime(),
        // what is turned off already is turned off without being asked about again
        draft: of ? { ...start, enabled: start.enabled } : start,
        confirmOff: () => (of && !of.enabled ? true : off(of || { type })),
        save: async (args) => {
          const what = { verb: isNew ? 'sched-add' : 'sched-edit', type, item: of?.id ?? null, name: args.name ?? (of && !isNew ? of.name : null), args, base };
          try { return await send(what); } catch (e) {
            if (!ctx.alive()) { sayLeft(what, e); return null; }   // (and the dialog closes)
            if (isConflict(e)) { met = what; return null; }
            if (e.code === 'bad_args' && argErrors(e)) throw Object.assign(e, { fields: argErrors(e) });   // under its field
            throw Object.assign(new Error(refusal(e)), { status: e.status });
          }
        },
      });
    } finally { dialogs--; }
    if (met && ctx.alive()) await conflict(met);
  }

  async function remove(i) {
    const it = item(i);
    if (!it || dialogs) return;
    dialogs++;
    const K = M.KINDS[it.type], base = d.ver;
    const ok = await confirmDialog(`Delete ${it.name ? `the ${K.one} "${it.name}"` : `this ${K.one}`} on ${name}? It is removed from ${K.car ? 'the car' : 'the Sentry USB'}.`, { title: 'Delete schedule?', ok: 'Delete', danger: true });
    dialogs--;
    if (ok && ctx.alive()) sendFromRow({ verb: 'sched-delete', type: it.type, item: i, name: it.name ?? null, args: {}, base });
  }

  async function toggle(i, on) {
    const it = item(i);
    syncSwitches();   // (shows the list's value again until something is sent)
    if (!it || it.enabled === on || dialogs || switchOff(it)) return;
    const base = d.ver;
    if (!on) {
      dialogs++;
      const ok = await off(it);
      dialogs--;
      if (!ok || !ctx.alive()) return;
    }
    const { args, errors } = M.argsOf(it.type, { ...M.draftOf(it.type, it), enabled: on }, unit);
    if (Object.keys(errors).length) { editDialog({ type: it.type, of: it }); return; }   // (the car has something a command can't carry)
    sendFromRow({ verb: 'sched-edit', type: it.type, item: i, name: it.name ?? null, args, base });
  }

  const tryAgain = (j) => {
    drop(j); paint();
    if (M.isHeat(j.verb)) { sendFromRow({ verb: j.verb, args: {} }); return; }
    if (j.verb === 'warmup-set') { warm.load(j.args, true); paint(); warm.card.scrollIntoView({ block: 'nearest' }); return; }
    if (j.verb === 'sched-delete') { remove(j.item); return; }
    if (j.verb === 'sched-add') editDialog({ type: j.type, draft: j.args, isNew: true });
    else if (item(j.item)) editDialog({ type: j.type, of: item(j.item), draft: j.args });
    else reload();
  };

  /* ---------------------------------------------------------------- what it looks like */

  const root = h('div', { class: 'sc-page' });
  // (off by aria-disabled: a button that is disabled while it has the focus loses it)
  const btn = (text, onclick, { cls = '', ic = null, why = null, ...attrs } = {}) =>
    h('button', { class: ['btn', cls], type: 'button', 'aria-disabled': why ? 'true' : null, title: why, onclick: (e) => { if (e.currentTarget.getAttribute('aria-disabled') !== 'true') onclick(e); }, ...attrs }, ic ? icon(ic, 'ico--sm') : null, text);

  /** The line under a row about what was sent for it. */
  function jobLine(j, titled = false) {
    const t = M.jobText(j, { asleep: asleep() });
    if (j.code === 'server') t.text = `Not ${M.isHeat(j.verb) ? 'done' : 'saved'}. ${j.msg}`;
    if (j.either) t.text = eitherText(t.text);
    else if (j.earlier_ms != null) t.text = earlierText(formatTime(j.earlier_ms, ctx.tz), t.text, M.isHeat(j.verb) && j.status === 'done');
    const find = () => [...jobs.values()].find((x) => x === j);
    const failed = M.isFailed(j), conflictOf = j.code === 'changed_on_pi' && j.args;
    const key = j.id || `${j.verb}-${j.item}`;
    return h('div', { class: ['sc-job', `sc-job--${t.tone}`], role: 'status', dataset: { job: key } },
      t.tone === 'busy' ? h('span', { class: 'sc-spin', 'aria-hidden': 'true', 'data-nosnap': '' }) : icon(t.tone === 'ok' ? 'check' : 'warn', 'ico--sm'),
      h('span', { class: 'sc-job-text' }, titled ? h('b', null, `${M.jobTitle(j)}: `) : null, t.text),
      failed && conflictOf ? btn('See what changed', () => find() && review(j), { cls: 'btn--sm' }) : null,
      failed && !conflictOf && (j.args || M.isHeat(j.verb)) ? btn('Try again', () => find() && tryAgain(j), { cls: 'btn--sm' }) : null,
      failed || (j.outcome && j.outcome !== 'saved') || j.status === 'unknown' ? h('button', { class: 'btn btn--ghost btn--icon btn--sm', type: 'button', 'aria-label': 'Put this note away', onclick: () => { drop(j); paint(); } }, icon('x')) : null);
  }
  const jobsOf = (i) => [...jobs.values()].filter((j) => j.item === i && !M.isHeat(j.verb));

  function row(it, b) {
    const why = M.blockOf(b, it.type), busy = openJob(it.id), car1 = M.isCar(it.type), legacy = it.type.startsWith('legacy');
    const t = M.titleOf(it), blocked = why?.title || (busy || (car1 && carBusy()) ? 'A change is on its way.' : null);
    const your = it.type === 'battery_heat' ? mine(it.start) : null;
    return h('li', { class: ['sc-item', !it.enabled && 'is-off'], dataset: { item: it.id } },
      h('div', { class: 'sc-item-main' },
        h('div', { class: 'sc-item-head' }, h('h3', null, t), mayEdit() ? null : tag(it.enabled ? 'On' : 'Off', it.enabled ? 'live' : 'plain')),
        h('p', { class: 'sc-when' }, M.whenText(it, clock), your ? h('span', { class: 'sc-your' }, ` (${your})`) : null),
        h('p', { class: 'sc-facts' }, M.factsOf(it, clock, unit).map((x) => h('span', null, x)), car1 && !legacy ? h('span', { class: 'sc-place' }, icon('pin', 'ico--sm'), place(it.lat, it.lon)) : null),
        h('p', { class: 'sc-origin' }, `${M.originText(it.origin)} · ${when(it.at_ms, ctx.tz)}`)),
      mayEdit() ? h('div', { class: 'sc-item-side' },
        h('span', { class: 'switch', title: blocked }, h('input', { type: 'checkbox', 'aria-label': `${t}: turned on`, 'aria-disabled': blocked ? 'true' : null, dataset: { toggle: it.id }, onchange: (e) => toggle(it.id, e.currentTarget.checked) }), h('i')),
        btn('Edit', () => item(it.id) && editDialog({ type: it.type, of: item(it.id) }), { cls: 'btn--sm', why: blocked, 'aria-label': `Edit ${t}` }),
        legacy ? null : btn('', () => remove(it.id), { cls: 'btn--ghost btn--icon btn--sm sc-del', ic: 'x', why: blocked, title: blocked || 'Delete', 'aria-label': `Delete ${t}` })) : null,
      jobsOf(it.id).map((j) => jobLine(j)));
  }

  /** A section of the page: its rows, or None. what: type(s), the note under the title. */
  function section({ key, title, ic, types, text, add = null, b }) {
    const items = d.items.filter((x) => types.includes(x.type));
    const why = add ? M.blockOf(b, add) : null;
    // what was added here and is not in the list yet, and what went wrong for one that is gone from it
    const loose = [...jobs.values()].filter((j) => types.includes(j.type || M.typeOfId(j.item)) && !item(j.item));
    const full = add === 'battery_heat' && items.length + (d.pi_invalid || 0) >= 20;
    return panel({ title, icon: ic, cls: `sc-section sc-${key}`, side: add && mayEdit() ? btn('Add', () => editDialog({ type: add }), { cls: 'btn--sm', ic: 'plus', why: why?.title || (full ? 'The Sentry USB keeps at most 20 of these.' : M.isCar(add) && carBusy() ? 'A change is on its way.' : null), 'aria-label': `Add ${M.KINDS[add].a}` }) : null },
      note(text),
      loose.length ? h('div', { class: 'sc-loose' }, loose.map((j) => jobLine(j, true))) : null,
      items.length ? h('ul', { class: 'sc-list' }, items.map((x) => row(x, b))) : loose.length ? null : h('p', { class: 'sc-none' }, 'None'));
  }

  /** The state of the link and how old the two lists are. */
  function chips() {
    const cr = d.car_read, pi = d.pi || {}, out = [];
    out.push(pi.online === false ? pill('Sentry USB offline', { tone: 'warm' }) : pill('Sentry USB online', { tone: 'live' }));
    if (pi.online !== false) out.push(M.blocks({ ...d, level: 'view', pi: { ble: pi.ble } }).car ? pill('No Bluetooth to the car', { tone: 'warm' }) : pi.ble == null ? null : pill('Bluetooth connected', { tone: 'live' }));
    if (d.updating) out.push(pill('Updating'));
    if (d.shared) {
      out.push(h('span', { class: 'sc-age' }, 'List updated ', agoEl(d.recv_ms, ctx.tz)));
      const at = cr?.as_of_ms ?? cr?.ok_ms;
      if (cr?.state === 'never' || (cr && at == null)) out.push(h('span', { class: 'sc-age' }, 'The car was not read yet'));
      else if (cr) {
        const why = { asleep: 'car asleep', no_ble: 'no Bluetooth', failed: 'the last try failed' }[cr.state];
        const stale = cr.state !== 'ok' || api.now() - at > 30 * 60_000;
        out.push(h('span', { class: 'sc-age' }, stale ? `Car’s schedules as of ${asOf(at, ctx.tz)}${why ? ` (${why})` : ''}` : ['Car read ', agoEl(at, ctx.tz)]));
      }
    }
    return h('div', { class: 'sc-chips' }, out);
  }
  // (age: what counts up, outside of what is read out loud)
  const banner = (ic, title, text, tone = 'warm', age = null) => h('div', { class: ['sc-banner', `sc-banner--${tone}`] }, icon(ic), h('div', null, h('div', { role: 'status' }, title ? h('b', null, title) : null, h('p', null, text)), age ? h('p', null, age) : null));

  function banners(b) {
    const cr = d.car_read || {}, out = [], x = b.all || b.car;
    if (x?.code === 'offline') out.push(banner('warn', x.title, x.text, 'warm', `As of ${asOf(d.recv_ms, ctx.tz)} (last heard ${ago(heard())}).`));
    else if (x) out.push(banner(x.code === 'gear' ? 'steer' : 'warn', x.title, x.text));
    if (!b.all && !b.car && asleep() && mayEdit()) out.push(banner('moon', 'The car is asleep', 'Saving a change to a car schedule, or starting to heat, will wake the car.', 'quiet'));
    if (d.pi_invalid) out.push(banner('warn', null, `${d.pi_invalid} battery heat schedule${d.pi_invalid === 1 ? ' on the Sentry USB needs' : 's on the Sentry USB need'} fixing. Open the Schedules page on the Sentry USB.`));
    if (cr.unaddressable) out.push(banner('info', null, `${cr.unaddressable} schedule${cr.unaddressable === 1 ? '' : 's'} in the car can't be shown here. Change ${cr.unaddressable === 1 ? 'it' : 'them'} in the car or the Tesla app.`, 'quiet'));
    if (cr.truncated) out.push(banner('info', null, 'The car has more schedules than Sentry Mate can show.', 'quiet'));
    if (!mayEdit()) out.push(banner('lock', null, 'You can look at these schedules, not change them.', 'quiet'));
    return out.length ? h('div', { class: 'sc-banners' }, out) : null;
  }

  function recentPanel() {
    const names = new Map(d.items.filter((x) => x.name).map((x) => [x.id, x.name]));
    const from = { pi: 'on the Sentry USB', car: 'in the car or the Tesla app', app: 'in the Tesla app' };
    const rows = (d.recent || []).slice(0, 20);
    if (!rows.length) return null;
    const li = (r) => h('li', null, h('span', { class: 'sc-recent-what' }, M.changeLines(r, new Map([...names, ...Object.entries(r.names || {})])).join('. ')),
      h('span', { class: 'sc-recent-who' }, `${r.origin === 'sm' ? `here${r.you ? ', by you' : r.by?.name ? `, by ${r.by.name}` : r.by?.hidden ? ', by another account' : ''}` : from[r.origin] || ''} · ${when(r.at_ms, ctx.tz)}`));
    return panel({ title: 'Recent changes', icon: 'clock', cls: 'sc-section sc-recent' }, h('ul', null, rows.slice(0, 5).map(li)),
      rows.length > 5 ? h('details', { class: 'sc-fold' }, h('summary', null, `${rows.length - 5} older`), h('ul', null, rows.slice(5).map(li))) : null);
  }

  /* ---------------------------------------------------------------- the warm-up card */

  function makeWarm() {
    let base = d.ver, from = null, touched = false;
    const live = h('div', { class: 'sc-live' }), message = h('div', { class: 'sc-warm-note' });
    const v = wu();
    const on = field({ name: 'on', label: 'Warm the battery', type: 'checkbox', value: v.on });
    on.el = h('div', { class: 'sc-onrow' }, h('label', { for: on.input.id }, h('b', null, 'Warm the battery'), h('span', null, 'While the car is parked and plugged in, in the hours below.')), h('span', { class: 'switch' }, on.input, h('i')));
    const low = tempField({ name: 'low_dc', label: 'Low', value: v.low_dc, unit }), high = tempField({ name: 'high_dc', label: 'High', value: v.high_dc, unit });
    const target = tempField({ name: 'target_dc', label: 'Target', value: v.target_dc, unit, hint: 'Heats once in the hours below, until the coldest part is this warm.' });
    const lowHigh = h('div', { class: 'sc-two' }), fromUntil = h('div', { class: 'sc-two' });
    const range = h('div', { class: 'form-row' }, lowHigh, h('p', { class: 'form-hint' }, 'Heats when the coldest part falls below Low, and stops at High.'));
    const mode = choiceField({ name: 'mode', label: 'What to do', value: v.mode, options: [['range', 'Keep in range'], ['once', 'Warm once']], onChange: () => { showMode(); touch(); } });
    const how = field({ name: 'how', label: 'How to heat', type: 'select', value: v.how, options: M.HOW });
    const start = timeField({ name: 'start', label: 'From', value: v.start }), end = timeField({ name: 'end', label: 'Until', value: v.end });
    const days = daysField({ value: v.days, onChange: () => touch() });
    const zone = h('p', { class: 'form-hint' });
    const showMode = () => { range.hidden = mode.value() !== 'range'; target.el.hidden = mode.value() !== 'once'; };
    const fields = [on, mode, low, high, target, how, start, end, days];
    const hours = h('div', { class: 'form-row' }, fromUntil, zone);
    const values = () => Object.fromEntries(fields.map((f) => [f.name, f.value()]));
    const undo = btn('Undo', () => { load(wu(), false); paint(); }, { cls: 'btn--ghost' });
    const f = form({
      fields, submit: 'Save', cls: 'sc-form sc-warm-form', secondary: undo,
      onSubmit: async () => {
        const { args, errors } = M.argsOf('warmup', values(), unit);
        if (Object.keys(errors).length) {
          if (errors.target_dc && mode.value() === 'range' || (errors.low_dc || errors.high_dc) && mode.value() === 'once') { mode.set(errors.target_dc ? 'once' : 'range'); showMode(); }
          f.setErrors(errors); fields.find((x) => errors[x.name])?.input.focus(); return;
        }
        if (wu().on && !args.on) {
          dialogs++;
          const ok = await confirmDialog(`Turn off the battery warm-up on ${name}? The battery is not warmed by itself any more.`, { title: 'Turn it off?', ok: 'Turn off' });
          dialogs--;
          if (!ok) return;
        }
        const what = { verb: 'warmup-set', type: 'warmup', item: 'wu', args, base };
        try { await send(what); touched = false; from = args; setButtons(); } catch (e) {
          if (!ctx.alive()) { sayLeft(what, e); return; }
          if (isConflict(e)) { setTimeout(() => conflict(what), 0); return; }
          if (e.code === 'bad_args' && argErrors(e)) { showApiError(f, { fields: argErrors(e) }); return; }
          f.setMessage(refusal(e));
        }
      },
    });
    const save = f.el.querySelector('[type=submit]'), actions = f.el.querySelector('.form-actions');
    // the three temperatures stand in the two ways of heating; the hours beside each other
    lowHigh.append(low.el, high.el); fromUntil.append(start.el, end.el);
    f.el.insertBefore(range, how.el); f.el.insertBefore(target.el, how.el); f.el.insertBefore(hours, days.el);
    actions.before(message);
    const touch = () => { touched = !M.sameFields('warmup', from, values()); setButtons(); paintNote(); };
    f.el.addEventListener('input', touch); f.el.addEventListener('change', touch);
    const set = h('fieldset', { class: 'sc-fieldset' }, f.el);
    const readOnly = h('div', { class: 'sc-readonly' });
    const card = panel({ title: 'Battery warm-up', icon: 'thermo', cls: 'sc-section sc-warm' }, live, set, readOnly);

    /** Puts settings into the form: the Pi's (not touched), or a person's once more. */
    function load(v1, theirs) {
      on.input.checked = !!v1.on; mode.set(v1.mode); how.input.value = v1.how;
      for (const x of [low, high, target, start, end, days]) x.set(v1[x.name]);
      f.setErrors(null); f.setMessage(null);
      from = wu(); base = d.ver; touched = !!theirs; showMode(); setButtons(); paintNote();
    }
    function setButtons() {
      const why = M.blockOf(B(), 'warmup');
      save.disabled = !touched || !!why || !!openJob('wu'); save.title = why?.title || '';
      undo.hidden = !touched;
    }
    function paintNote() {
      const moved = touched && from && !M.sameFields('warmup', from, wu());
      morphChildren(message, [
        moved ? h('div', { class: 'sc-job sc-job--warn', role: 'status' }, icon('warn', 'ico--sm'), h('span', { class: 'sc-job-text' }, 'These settings changed on the Sentry USB while you were editing.'),
          btn('Show the new ones', () => { load(wu(), false); paint(); }, { cls: 'btn--sm' })) : null,
        jobsOf('wu').map((j) => jobLine(j)),
      ]);
    }
    function paintAll() {
      const b = B(), edit = mayEdit(), why = M.blockOf(b, 'warmup'), busy = openJob('wu');
      // the form follows the Pi's settings until somebody changes something in it
      if (!touched && !busy && !M.sameFields('warmup', values(), wu())) load(wu(), false);
      else if (!touched && !busy) { from = wu(); base = d.ver; }
      set.hidden = !edit; set.disabled = !!why || !!busy;
      replace(zone, [piTime() || '', mine(start.value() ?? 0) && start.value() != null && end.value() != null ? ` In your own time: ${mine(start.value()).replace(' your time', '')} to ${mine(end.value()).replace(' your time', '')}.` : ''].join(''));
      setButtons(); paintNote();
      morphChildren(live, liveState(b));
      const w = wu();
      morphChildren(readOnly, edit ? [] : [h('p', { class: 'sc-when' }, w.on ? `On from ${clock(w.start)} to ${clock(w.end)}` : 'Off'),
        h('p', { class: 'sc-facts' }, [M.daysText(w.days), w.mode === 'range' ? `Keeps it between ${M.tempText(w.low_dc, unit)} and ${M.tempText(w.high_dc, unit)}` : `Warms it once to ${M.tempText(w.target_dc, unit)}`, M.HOW.find(([k]) => k === w.how)[1]].map((x) => h('span', null, x))),
        note(piTime())]);
    }
    showMode(); from = v; setButtons();
    return { card, load, paint: paintAll };
  }

  /** What the warm-up is doing now, and the two buttons. */
  function liveState(b) {
    const s = d.warmup?.status || null, st = M.heatState(s), offline = d.pi?.online === false;
    const heatJob = [...jobs.values()].filter((j) => M.isHeat(j.verb));
    const going = heatJob.find((j) => !M.isFailed(j) && j.status !== 'done' && j.status !== 'unknown');
    const starting = going?.verb === 'warmup-test-start', why = M.blockOf(b, 'heat');
    const age = s?.age_ms != null ? h('span', { class: 'nowrap' }, 'Measured ', agoEl(heard() - s.age_ms, ctx.tz)) : null;
    const fact = (k, v, sub = null) => h('div', { class: 'sc-fact' }, h('dt', null, k), h('dd', null, v, sub ? h('span', { class: 'sc-fact-sub' }, sub) : null));
    const buttons = may('warmup-test-start') || may('warmup-test-stop') ? h('div', { class: 'sc-heat-btns' },
      may('warmup-test-start') ? btn('Start heating', () => sendFromRow({ verb: 'warmup-test-start', args: {} }), { ic: 'thermo', why: why?.title || (going ? 'A command is on its way.' : st.group === 'heating' ? 'It is heating already.' : null) }) : null,
      may('warmup-test-stop') ? btn('Stop heating', () => sendFromRow({ verb: 'warmup-test-stop', args: {} }), { ic: 'x', why: why?.title || (going && !starting ? 'A command is on its way.' : st.group !== 'heating' && !starting ? 'It is not heating.' : null) }) : null,
      h('p', { class: 'note' }, 'For heating right now, whatever the hours below say.')) : null;
    return [
      h('div', { class: ['sc-state', `sc-state--${st.group}`, offline && 'is-old'] }, icon({ heating: 'thermo', error: 'warn', waiting: 'clock', off: 'moon' }[st.group]),
        h('div', null, h('p', { class: 'sc-state-title' }, h('b', null, st.title), s?.test ? tag('Test', 'warm') : null, offline ? tag('Last known') : null),
          h('p', null, st.text), s?.held ? h('p', null, 'Stopped until the next window') : null)),
      s ? h('dl', { class: 'sc-factlist' },
        fact('Battery, coldest', M.tempText(s.pack_min_dc ?? null, unit)), fact('Battery, warmest', M.tempText(s.pack_max_dc ?? null, unit)),
        fact('In the set hours', s.in_window == null ? 'Unknown' : s.in_window ? 'Yes' : 'No'), fact('Plugged in', s.plugged_in == null ? 'Unknown' : s.plugged_in ? 'Yes' : 'No')) : null,
      s ? h('p', { class: 'note sc-ages' }, age, age ? ' · ' : null, h('span', { class: 'nowrap' }, 'Sent by the Sentry USB ', agoEl(heard(), ctx.tz))) : null,
      buttons,
      heatJob.map((j) => jobLine(j, true)),
    ];
  }

  /* ---------------------------------------------------------------- drawing */

  const switchOff = (it, b = B()) => !!M.blockOf(b, it.type) || !!openJob(it.id) || (M.isCar(it.type) && carBusy());
  /** Each switch shows the list's value, or the one on its way there; it is never pressed by the page. */
  function syncSwitches() {
    const b = B();
    for (const i of root.querySelectorAll('input[data-toggle]')) {
      const it = item(i.dataset.toggle);
      if (!it) continue;
      const j = openJob(it.id), sent = j?.verb === 'sched-edit' && j.status !== 'unknown' ? j.args?.enabled : null;
      i.checked = sent ?? it.enabled;
      if (switchOff(it, b)) i.setAttribute('aria-disabled', 'true'); else i.removeAttribute('aria-disabled');
    }
  }

  function paint() {
    if (!ctx.alive() || !d) return;
    const head = pageHead({ eyebrow: name, title: 'Schedules', purpose: 'When the car charges, warms up and heats its battery by itself. Changes go through the Sentry USB in the car.' });
    if (!d.shared || !wu()) {
      warm = null;
      const never = d.ver == null && d.shared !== false, b = B();
      morphChildren(root, [head, never || b.all ? chips() : null, b.all ? banners(b) : null, statePanel(never || d.shared
        ? emptyState({ icon: 'clock', title: 'Waiting for the Sentry USB\'s schedule list.', text: 'It sends the list by itself once it is connected. This page then fills in without a reload.' })
        : emptyState({ icon: 'lock', title: 'The Sentry USB doesn\'t share its schedules.', text: 'Turn on Schedules on the Sentry USB: Settings › Sentry Mate control.' }))]);
      return;
    }
    warm ??= makeWarm();
    const b = B();
    const has = (t) => d.items.some((x) => x.type === t), legacy = has('legacy_charge') && has('legacy_departure');
    const t = 'Kept in the car; times are in the car\'s own time.';
    const tz = `Kept on the Sentry USB; times are in ${d.tz ? zoneName(api.now(), d.tz, { style: 'long' }) : 'the Sentry USB\'s time'}.`;
    const left = [
      section({ key: 'charge', title: 'Charging', ic: 'bolt', types: ['charge'], text: t, add: 'charge', b }),
      section({ key: 'precond', title: 'Preconditioning', ic: 'snow-a', types: ['precond'], text: `Warms or cools the cabin and the battery before you leave. ${t}`, add: 'precond', b }),
      legacy ? section({ key: 'legacy', title: 'Scheduled charging and departure', ic: 'clock', types: ['legacy_charge', 'legacy_departure'], text: `Only one of the two can be on: turning one on turns the other off. ${t}`, b })
        : h('p', { class: 'note sc-older' }, 'If this car uses the older scheduled charging or departure, it isn\'t shown here. Check the car or the Tesla app.'),
      recentPanel(),
    ];
    const right = [keepEl(warm.card, 'warm'), section({ key: 'heat', title: 'Battery heat', ic: 'battery', types: ['battery_heat'], text: `Heats the battery at set times, for example before fast charging. ${tz}`, add: 'battery_heat', b })];
    morphChildren(root, [head, chips(), h('div', { class: 'sc-top' }, banners(b)),
      h('div', { class: ['sc-cols', d.pi?.online === false && 'is-old'] }, h('div', { class: 'sc-col' }, left), h('div', { class: 'sc-col' }, right))]);
    warm.paint();
    syncSwitches();
  }

  /* ---------------------------------------------------------------- live */

  let reading = null, again = false;
  /** Reads the list again; asked while a read is under way, once more after it. */
  function reload() {
    if (reading) { again = true; return reading; }
    reading = (async () => {
      do { again = false; try { await read(); } catch (e) { if (e?.status === 404 && ctx.alive()) { ctx.reload(); return; } } } while (again && ctx.alive());
      paint();
    })().finally(() => { reading = null; });
    return reading;
  }
  let opened = false;
  ctx.api.events((ev) => {
    const x = ev.data;
    if (!ctx.alive() || x?.car !== car) return;
    if (ev.type === 'sched') { if ((x.ver ?? null) === d.ver && x.shared === d.shared && x.warmup_status !== undefined && d.warmup) { d.warmup.status = x.warmup_status; d.warmup.status_age_ms = 0; readAt = api.now(); paint(); } reload(); }
    else if (ev.type === 'command') {
      if (M.isSched(x.verb)) { if (!jobs.has(x.id) && !gone.has(x.id)) reload(); take(x); if (x.status !== 'accepted') reload(); }
    } else if (ev.type === 'carlink') {
      const pi = { ...d.pi };
      for (const k of ['online', 'ble', 'control_on']) if (k in x) pi[k] = x[k];
      if (x.status_age_ms != null && d.warmup) { d.warmup.status_age_ms = x.status_age_ms; readAt = api.now(); }
      if ('clock_synced' in x) c.clock_synced = x.clock_synced;
      d.pi = pi;
      paint();
      reload();
    }
  }, { types: ['sched', 'command', 'carlink'], onStatus: (s) => { if (s.state === 'open') { if (opened) reload(); opened = true; } } });
  ctx.every(30_000, () => {
    if (!d) return;
    readAt = Math.max(readAt, 0);
    for (const j of jobs.values()) {
      if ((j.status === 'queued' || j.status === 'accepted') && j.deadline_ms && api.now() > j.deadline_ms + UNKNOWN_MS) j.status = 'unknown';
      const o = j.outcome ? null : M.outcome(j, d, api.now());
      if (o) settle(j, o);
    }
    paint();
    // the gear and the clock have no event of their own here: what stopped a change may be over
    ctx.api.get(api.apiPath`cars/${car}/control`, null, { fresh: true }).then((x) => { if (ctx.alive()) { c = M.readControl(x); paint(); } }, () => {});
  });

  replace(ctx.view, root);
  paint();
  ctx.ready();
}
