// Every log of a car in one place (/cars/{car}/logs), admins only: the SMO app's own, the CAN logs its CAN Bridge sent,
// the Sentry USB's, and the audit log (who changed what). Each has its newest lines here (the Sentry USB its newest files)
// and a button to the whole log, which has a page of its own; the SMO app's says how good its connection is, too.
// A log that can't be read says so in its own panel; the others show.
//
// Everything in an app's line or a Sentry USB's file name was written out of this server's hands: it is put in as text
// only (see settings-app-log).

import { h, replace, replaceChanged } from '../shared/dom.js';
import * as state from '../shared/state.js';
import { follow, carOf } from '../shared/live.js';
import { now } from '../shared/api.js';
import { format } from '../shared/units.js';
import { actionLabel } from '../shared/audit.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, tag } from '../core/page.js';
import { emptyState, statePanel, errorWords } from '../core/states.js';
import { inMenu, refreshAccess } from '../core/control-access.js';
import { pageInfo } from '../core/pages.js';
import { flash } from '../core/flash.js';
import { once } from '../core/form.js';
import { dateTime, agoEl, tzName } from '../core/fmt.js';
import { fileTitle, hasWords, askRefused, readOverview } from './pi-log-files.js';
import { linkNote, lastWords, outageWords, tooOld, CHECKING } from './link-words.js';

export const id = 'logs';
export const css = true;

const NEWEST = 5;          // lines a panel shows
const OUTAGES = 3;         // and spells the SMO app was offline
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

  // a file's name goes on over two lines at a "_", a "-" or its ending, not in the middle of a number
  const breaks = (name) => String(name ?? '').split(/(?<=[_-])|(?<!\.\w{1,5})(?=\.\w{1,5}(?:\.(?:gz|xz|zst))?$)/).flatMap((part, i) => (i ? [h('wbr'), part] : [part]));
  const line = (ms, mark, main, sub = null) => h('li', { class: 'lg-row' },
    h('span', { class: 'lg-time' }, at(ms)), mark ? h('span', { class: 'lg-mark' }, mark) : null,
    h('span', { class: 'lg-text' }, h('span', { class: 'lg-main' }, main), sub ? h('span', { class: 'lg-sub' }, sub) : null));

  /** A log's panel: what it is, how much there is, its newest lines, and the way to all of it. */
  function log({ key, title, ic, about, href, open, extra = null, top = null, read, what = 'the newest' }) {
    const sum = h('p', { class: 'lg-sum' });
    const list = h('ol', { class: 'lg-list', 'aria-label': `${title}: ${what}` });
    const el = panel({ title, icon: ic, cls: ['lg-log', `lg-log--${key}`] },
      h('p', { class: 'note lg-about' }, about), top, sum, list,
      h('div', { class: 'lg-foot' }, h('a', { class: 'btn btn--primary', href }, icon(ic, 'ico--sm'), open), extra));
    let had = false;
    const load = async (opts) => {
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

  // how good the app's connection is: a line, and when it was offline. Nothing without a reading, or when it can't be read
  // for the first time (the log below stands on its own); one that was read goes on by the clock (link-words.js)
  const linkLine = h('p', { class: 'lg-link', hidden: true });
  const linkList = h('ol', { class: 'lg-list lg-outages', 'aria-label': 'When the SMO app was offline', hidden: true });
  let link = null, linkAt = null;
  function paintLink() {
    const note = link?.last && tooOld(linkAt, now()) ? { tone: 'plain', ...CHECKING } : linkNote(link, now());
    linkLine.hidden = !note;
    replaceChanged(linkLine, note ? [h('span', { title: note.title }, tag(note.text, note.tone)), h('span', null, lastWords(link, now()))] : []);
    const spells = (link?.outages || []).slice(0, OUTAGES);
    linkList.hidden = !spells.length;
    replaceChanged(linkList, spells.map((o) => { const w = outageWords(o); return line(o.start_ms, null, w.text, w.why); }));
  }
  async function loadLink(opts) {
    try {
      const v = await ctx.api.get(`${base}/link`, null, opts);
      if (!ctx.alive()) return;
      link = v;
      linkAt = now();
    } catch (e) {
      if (!ctx.alive() || e?.name === 'AbortError') return;
    }
    paintLink();
  }

  const download = h('a', { class: 'btn', download: '', rel: 'nofollow', hidden: true, href: ctx.api.url(`${base}/app-logs/file`) }, icon('download', 'ico--sm'), 'Download');
  const app = log({
    key: 'app', title: 'SMO app log', ic: 'chip', about: 'What the SMO app says about itself: errors, freezes and restarts.',
    href: state.buildUrl('settings-app-log', { car: cid }), open: 'Open the app log', extra: download, top: h('div', null, linkLine, linkList),
    read: async (opts) => {
      const [s, pg] = await Promise.all([ctx.api.get(`${base}/app-logs/summary`, null, opts), ctx.api.get(`${base}/app-logs`, { limit: NEWEST }, opts)]);
      download.hidden = !s.lines;
      return {
        sum: !s.lines ? 'Nothing has come yet. SMO sends this log from a newer build on.'
          : [h('span', null, `${n0(s.lines)} ${s.lines === 1 ? 'line' : 'lines'}, the last `, agoEl(s.last_received_ms, tz)), s.errors_24h ? h('a', { href: state.buildUrl('settings-app-log', { car: cid, query: { level: 'error' } }), title: 'Show every error' }, tag(`${n0(s.errors_24h)} ${s.errors_24h === 1 ? 'error' : 'errors'} in 24 hours`, 'danger')) : null],
        // (an error's tag opens the log with its errors alone)
        lines: pg.items.map((r) => line(r.t, r.level === 'error' ? h('a', { href: state.buildUrl('settings-app-log', { car: cid, query: { level: 'error' } }), title: 'Show every error' }, tag(...LEVELS.error)) : tag(...pick(LEVELS, r.level)), r.msg || '(no message)', r.tag)),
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
        lines: pg.items.map((r) => line(r.start_ms, tag(...pick(RESULTS, r.result)), h('span', null, breaks(r.name)), r.size_bytes == null ? null : `${format(r.size_bytes, 'bytes')}${r.trimmed ? ', trimmed' : ''}`)),
      };
    },
  });
  const askBtn = h('button', { class: 'btn', type: 'button', hidden: true, onclick: once(async () => {
    try {
      await ctx.api.post(`${base}/pi-logs/ask`, {});
      flash('Asked. The new lines come in here by themselves.');
    } catch (e) {
      if (e?.name !== 'AbortError') flash(askRefused(e) || `Could not ask: ${errorWords(e).text}`, { kind: 'error' });
    }
  }) }, icon('reset', 'ico--sm'), 'Get the logs now');
  // (the commands sent to the car are no log of the Sentry USB: they stay in Controls)
  const hasControls = () => inMenu(pageInfo('controls'), cid);
  const commands = h('a', { class: 'btn', hidden: !hasControls(), href: state.buildUrl('controls', { car: cid }) }, icon('steer', 'ico--sm'), 'Commands sent to the car');
  const usb = log({
    key: 'usb', title: 'Sentry USB logs', ic: 'logs', what: 'the files with the newest lines',
    about: 'What the Sentry USB in the car writes down: saving the footage, its Bluetooth, its Wi-Fi and its restarts.',
    href: state.buildUrl('pi-logs', { car: cid }), open: 'Open the Sentry USB logs',
    extra: [askBtn, commands],
    read: async (opts) => {
      const o = await readOverview(ctx.api, cid, opts);
      askBtn.hidden = !o.can_ask;
      return {
        sum: o.files.length ? [h('span', null, 'Last received ', agoEl(o.last_received_ms, tz)), o.more ? tag('Waiting to send more', 'warm') : null]
          : o.paired ? 'Nothing has come yet. The Sentry USB sends its logs from a newer build on.'
            : h('span', null, o.repair ? 'Nothing has come yet. The Sentry USB must be paired with this car again; its logs come in all the same. ' : 'No Sentry USB is paired with this car. ', h('a', { class: 'link', href: state.buildUrl('settings-car-control', { query: { car: cid } }) }, 'Controls: Car control')),
        lines: o.files.slice(0, NEWEST).map((f) => line(f.last_ms, null, h('a', { class: 'link', href: state.buildUrl('pi-logs', { car: cid, query: { file: f.name } }), title: 'Open this file' }, hasWords(f.name) ? fileTitle(f.name) : breaks(f.name)), [hasWords(f.name) ? `${f.name}, ` : null, format(f.bytes, 'bytes')])),
      };
    },
  });
  const audit = log({
    key: 'audit', title: 'Audit log', ic: 'book', about: 'Who signed in and who changed what, on the whole server.',
    href: `${state.buildUrl('settings-server')}#audit`, open: 'Open the audit log',
    read: async (opts) => {
      const pg = await ctx.api.get('audit', { limit: NEWEST }, opts);
      return {
        sum: pg.items.length ? 'The newest entries:' : 'Nothing is in it yet.',
        lines: pg.items.map((e) => line(e.at_ms, null, e.summary ? String(e.summary).split(' ').flatMap((w, i) => [i ? ' ' : null, w.includes('_') ? breaks(w) : w]) : actionLabel(e.action), e.account)),
      };
    },
  });

  const logs = [app, can, usb, audit];
  // (a browser's first page is built before it is known whether the account has Controls for this car: the frame's read
  // of that is waited for beside the logs, before anything is drawn. It never rejects)
  await Promise.all([hasControls() ? null : refreshAccess(), ...logs.map((l) => l.load()), loadLink()]);
  if (!ctx.alive()) return;
  commands.hidden = !hasControls();
  replace(ctx.view,
    pageHead({ eyebrow: ctx.car.name, title: ctx.info.title, purpose: ctx.info.purpose, sub: [`Times in ${tzName(tz)}`] }),
    h('div', { class: 'lg' }, logs.map((l) => l.el)));

  const fresh = { fresh: true };
  follow(ctx.api, {
    type: 'app_log', match: carOf(cid), pollMs: 15000, initial: null,
    load: () => ctx.api.get(`${base}/app-logs/summary`, null, fresh), overtaken: (read) => read,
    onValue: () => app.load(fresh),
  });
  follow(ctx.api, { type: 'link', match: carOf(cid), onValue: () => loadLink(fresh), onLive: (up) => { if (up) loadLink(fresh); } });
  // (while the live stream is down, the reads below bring it)
  follow(ctx.api, { type: 'pi_log', match: carOf(cid), onValue: () => usb.load(fresh) });
  ctx.every(AGAIN_MS, () => { loadLink(fresh); can.load(fresh); usb.load(fresh); audit.load(fresh); });
  ctx.ready();
}
