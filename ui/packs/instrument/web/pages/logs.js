// Every log of a car in one place (/cars/{car}/logs), admins only: the SMO app's own, the CAN logs its CAN Bridge sent,
// the Sentry USB's (commands), and the audit log (who changed what). Each has its newest lines here and a button to the
// whole log, which stays where it always was. A log that can't be read says so in its own panel; the others show.
//
// Everything in an app's line was written out of this server's hands: it is put in as text only (see settings-app-log).

import { h, replace, replaceChanged } from '../shared/dom.js';
import * as state from '../shared/state.js';
import { follow, carOf } from '../shared/live.js';
import { format } from '../shared/units.js';
import { actionLabel } from '../shared/audit.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, tag } from '../core/page.js';
import { emptyState, statePanel, errorWords } from '../core/states.js';
import { inMenu } from '../core/control-access.js';
import { pageInfo } from '../core/pages.js';
import { dateTime, agoEl, tzName } from '../core/fmt.js';

export const id = 'logs';
export const css = true;

const NEWEST = 5;          // lines a panel shows
const AGAIN_MS = 30000;    // the logs with no event of their own are read again this often
const LEVELS = { debug: ['Debug', 'plain'], info: ['Info', 'live'], warn: ['Warning', 'warm'], error: ['Error', 'danger'] };
const RESULTS = { verified: ['Verified', 'live'], failed: ['Failed', 'danger'], unsigned: ['Unsigned', 'warm'], could_not_sign: ['Could not sign', 'warm'], waiting: ['Waiting', 'plain'] };
const pick = (from, k) => (Object.hasOwn(from, k) ? from[k] : [String(k), 'plain']);

export async function mount(ctx) {
  const cid = ctx.car.id, tz = ctx.tz;
  if (!ctx.admin) {
    replace(ctx.view, pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose }),
      statePanel(emptyState({ icon: 'lock', title: 'For admins', text: 'Only an admin can see the logs.' })));
    ctx.ready();
    return;
  }
  const base = `cars/${encodeURIComponent(cid)}`;
  const n0 = (v) => format(v ?? 0, 'count');
  const at = (ms) => dateTime(ms, tz, { weekday: false });

  const line = (ms, mark, main, sub = null) => h('li', { class: 'lg-row' },
    h('span', { class: 'lg-time' }, at(ms)), mark ? h('span', { class: 'lg-mark' }, mark) : null,
    h('span', { class: 'lg-text' }, h('span', { class: 'lg-main' }, main), sub ? h('span', { class: 'lg-sub' }, sub) : null));

  /** A log's panel: what it is, how much there is, its newest lines, and the way to all of it. */
  function log({ key, title, ic, about, href, open, extra = null, read }) {
    const sum = h('p', { class: 'lg-sum' });
    const list = h('ol', { class: 'lg-list', 'aria-label': `${title}: the newest` });
    const el = panel({ title, icon: ic, cls: ['lg-log', `lg-log--${key}`] },
      h('p', { class: 'note lg-about' }, about), read ? [sum, list] : null,
      h('div', { class: 'lg-foot' }, h('a', { class: 'btn btn--primary', href }, icon(ic, 'ico--sm'), open), extra));
    let had = false;
    const load = async (opts) => {
      if (!read) return;
      try {
        const r = await read(opts);
        if (!ctx.alive()) return;
        had = true;
        replaceChanged(sum, r.sum);
        sum.classList.remove('warn');
        replaceChanged(list, r.lines);
        list.hidden = !r.lines.length;
      } catch (e) {
        if (!ctx.alive() || e?.name === 'AbortError') return;
        sum.classList.add('warn');
        replaceChanged(sum, `This log could not be read${had ? ' again' : ''}: ${errorWords(e).text}`);
        if (!had) list.hidden = true;
      }
    };
    return { el, load };
  }

  const download = h('a', { class: 'btn', download: '', rel: 'nofollow', hidden: true, href: ctx.api.url(`${base}/app-logs/file`) }, icon('download', 'ico--sm'), 'Download');
  const app = log({
    key: 'app', title: 'SMO app log', ic: 'chip', about: 'What the SMO app says about itself: errors, freezes and restarts.',
    href: state.buildUrl('settings-app-log', { car: cid }), open: 'Open the app log', extra: download,
    read: async (opts) => {
      const [s, pg] = await Promise.all([ctx.api.get(`${base}/app-logs/summary`, null, opts), ctx.api.get(`${base}/app-logs`, { limit: NEWEST }, opts)]);
      download.hidden = !s.lines;
      return {
        sum: !s.lines ? 'Nothing has come yet. SMO sends this log from a newer build on.'
          : [h('span', null, `${n0(s.lines)} ${s.lines === 1 ? 'line' : 'lines'}, the last `, agoEl(s.last_received_ms, tz)), s.errors_24h ? tag(`${n0(s.errors_24h)} ${s.errors_24h === 1 ? 'error' : 'errors'} in 24 hours`, 'danger') : null],
        lines: pg.items.map((r) => line(r.t, tag(...pick(LEVELS, r.level)), r.msg || '(no message)', r.tag)),
      };
    },
  });
  const can = log({
    key: 'can', title: 'CAN logs', ic: 'logs', about: 'What the CAN Bridge recorded in the car and sent here, with each log’s check and downloads.',
    href: state.buildUrl('settings-integrations', { query: { conn: `smo:${cid}` } }), open: 'Open the CAN logs',
    read: async (opts) => {
      const [t, pg] = await Promise.all([ctx.api.get(`${base}/logs/totals`, null, opts), ctx.api.get(`${base}/logs`, { limit: NEWEST }, opts)]);
      return {
        sum: !t.count ? 'This car’s CAN Bridge has sent no log yet.'
          : [h('span', null, `${n0(t.count)} ${t.count === 1 ? 'log' : 'logs'}, ${format(t.bytes, 'bytes')}`), t.failed ? tag(`${n0(t.failed)} failed the check`, 'danger') : null],
        lines: pg.items.map((r) => line(r.start_ms, tag(...pick(RESULTS, r.result)), r.name, r.size_bytes == null ? null : format(r.size_bytes, 'bytes'))),
      };
    },
  });
  const usb = inMenu(pageInfo('controls'), cid) ? log({
    key: 'usb', title: 'Sentry USB log', ic: 'steer', about: 'The commands sent to the car and what became of them, and the Sentry USB’s own signed log of them.',
    href: state.buildUrl('controls', { car: cid }), open: 'Open Controls',
  }) : null;
  const audit = log({
    key: 'audit', title: 'Audit log', ic: 'book', about: 'Who signed in and who changed what, on the whole server.',
    href: `${state.buildUrl('settings-server')}#audit`, open: 'Open the audit log',
    read: async (opts) => {
      const pg = await ctx.api.get('audit', { limit: NEWEST }, opts);
      return {
        sum: pg.items.length ? 'The newest entries:' : 'Nothing is in it yet.',
        lines: pg.items.map((e) => line(e.at_ms, null, e.summary || actionLabel(e.action), e.account)),
      };
    },
  });

  const logs = [app, can, usb, audit].filter(Boolean);
  await Promise.all(logs.map((l) => l.load()));
  if (!ctx.alive()) return;
  replace(ctx.view,
    pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose, sub: [`Times in ${tzName(tz)}`] }),
    h('div', { class: 'lg' }, logs.map((l) => l.el)));

  const fresh = { fresh: true };
  follow(ctx.api, {
    type: 'app_log', match: carOf(cid), pollMs: 15000, initial: null,
    load: () => ctx.api.get(`${base}/app-logs/summary`, null, fresh), overtaken: (read) => read,
    onValue: () => app.load(fresh),
  });
  ctx.every(AGAIN_MS, () => { can.load(fresh); audit.load(fresh); });
  ctx.ready();
}
