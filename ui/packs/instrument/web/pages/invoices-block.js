// Settings: Integrations, the "Supercharger invoices" block of the Tesla section (#tesla) and of the TeslaFi
// section (#teslafi): the opt-in switch (PATCH integrations/tesla or /teslafi `invoices`, the password asked again
// like the pace), what was found (sessions, invoices downloaded, matched and not), the last check, the read of
// older sessions and the last error; for Tesla how many bills its history gave, the oldest one's date and whether
// that is all, "Download all invoices" (a zip) and for both a month's CSV. A short
// list of the sessions not matched to a charge is read with the block (GET integrations/invoices?matched=false).
//
// The block is drawn from the input's overview (`ov.invoices`) by the section's paint(); its sessions list is read
// by load() before the page is ready, so nothing shows up later. Its figures then follow `job` events of kind
// invoices for the input (live events, polling GET integrations/tesla or /teslafi only while the live stream is
// down), changed in place; the sessions list is read again when the counts change, and the month picked for the CSV
// stays.

import { h } from '../shared/dom.js';
import { formatMoney } from '../shared/units.js';
import { formatDate } from '../shared/time.js';
import { backfillLabel, historyWords, invoicesZipUrl, invoicesCsvUrl, invoiceMonths, INVOICES_BASE } from '../shared/invoices.js';
import { icon } from '../core/icons.js';
import { metric, figures } from '../core/page.js';
import { ago, num, time } from '../core/fmt.js';
import { askPassword } from './settings-server-move.js';
import { follow, jobOf } from '../shared/live.js';
import { morph } from '../core/morph.js';

const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const NAME = { tesla: 'Tesla', teslafi: 'TeslaFi' };

/** The sessions of `source` not matched to a charge (at most 5), for the block; [] when they cannot be read. */
const readUnmatched = (ctx, source) => ctx.api.get(INVOICES_BASE, { source, matched: 'false', limit: 5 }).then((pg) => pg?.items || []);
export async function loadUnmatched(ctx, source) {
  try {
    return await readUnmatched(ctx, source);
  } catch (e) {
    if (e?.name === 'AbortError') throw e;
    return [];
  }
}

// one follower per page and input, kept across the section's paints: it changes the block painted last
const followers = new WeakMap();

/**
 * The block. ov: the input's overview; base: 'integrations/tesla' or '/teslafi'; guarded, withPw, after: the
 * section's own helpers for the password dialog (so the words and the stale-page rule are the section's).
 */
export function invoicesBlock(ctx, opts) {
  if (!opts.ov?.invoices) return blockEl(ctx, opts);
  const mine = followers.get(ctx) || {};
  followers.set(ctx, mine);
  const f = (mine[opts.source] ||= { el: null, opts: null, live: null, given: null, month: null });
  // painted again from the overview it was painted from before: what came since stays
  if (f.given === opts.ov.invoices) opts = { ...opts, ov: { ...opts.ov, invoices: f.opts.ov.invoices }, unmatched: f.opts.unmatched };
  else f.given = opts.ov.invoices;
  const el = blockEl(ctx, opts, f);
  f.el = el;
  f.opts = opts;
  const counts = (inv) => `${inv.sessions}/${inv.matched}/${inv.unmatched}`;
  const draw = () => { f.el = morph(f.el, blockEl(ctx, f.opts, f)); };
  f.live ||= follow(ctx.api, {
    type: 'job', match: jobOf('invoices', opts.source), pick: (d) => d.status,
    load: () => ctx.api.get(opts.base).then((o) => o?.invoices || null),
    // the section has just read the overview: the block starts from it (no second read of the same address)
    initial: opts.ov.invoices,
    // while the stream is down: often while older invoices or PDFs are still being fetched, else now and then
    pollMs: (inv) => (inv?.backfill === 'running' || inv?.pdfs_waiting ? 10000 : 60000),
    onValue: (inv) => {
      if (!ctx.alive() || !inv) return;
      const other = counts(inv) !== counts(f.opts.ov.invoices);
      // the section's overview with this input's newest block; only the figures that changed are written
      f.opts = { ...f.opts, ov: { ...f.opts.ov, invoices: inv } };
      draw();
      // a session came or found its charge: the list under the counts goes along (one that cannot be read stays)
      if (other) {
        readUnmatched(ctx, opts.source).then((items) => {
          if (!ctx.alive() || f.opts.ov.invoices !== inv) return; // (a newer block reads its own)
          f.opts = { ...f.opts, unmatched: items };
          draw();
        }).catch(() => {});
      }
    },
  });
  return el;
}

// picked: where the month picked for the CSV is kept ({ month }), so a block drawn again has it still
function blockEl(ctx, { source, ov, base, unmatched = [], guarded, withPw, after }, picked = {}) {
  const inv = ov?.invoices;
  const id = `${source}-invoices`;
  if (!inv) return h('div', { class: 'panel panel-pad inv-block', id, hidden: true, cover: `inv.settings.${source}` });
  const name = NAME[source];
  const input = h('input', { type: 'checkbox', id: `${id}-on`, checked: !!inv.enabled, disabled: !inv.available });
  input.addEventListener('change', async () => {
    const want = input.checked;
    input.checked = !want; // stays as it was until the server says so
    const r = await askPassword(ctx, {
      title: want ? `Turn ${name} invoices on` : `Turn ${name} invoices off`,
      intro: h('p', { class: 'note' }, want
        ? (source === 'tesla' ? 'The server then reads the Supercharger sessions of this account\'s cars from Tesla\'s charging history, keeps each invoice (PDF), and gives each matched charge the cost on its invoice.'
          : 'The server then takes the cost TeslaFi lists for each of its charges, and gives each matched charge that cost.')
        : 'Nothing more is fetched. What was fetched stays, and so do the costs it gave.'),
      submit: want ? 'Turn on' : 'Turn off',
      run: guarded((cred) => ctx.api.patch(base, withPw(cred, { version: ov.version, invoices: want }))),
    });
    await after(r, `${name} Supercharger invoices: ${want ? 'on' : 'off'}.`);
  });
  const months = invoiceMonths(ctx.api.now(), LOCAL, 12);
  const monthSel = h('select', { class: 'select', 'aria-label': 'Month of the CSV' }, months.map((m) => h('option', { value: m.key }, m.label)));
  const monthNow = months.find((m) => m.key === picked.month) || months[0];
  monthSel.value = monthNow.key;
  const csvLink = h('a', { class: 'btn btn--sm', href: invoicesCsvUrl(source, monthNow), download: '' }, icon('download', 'ico--sm'), 'CSV of the month');
  monthSel.addEventListener('change', () => {
    const m = months.find((x) => x.key === monthSel.value) || months[0];
    picked.month = m.key;
    csvLink.setAttribute('href', invoicesCsvUrl(source, m));
  });
  const err = inv.last_error;
  const check = inv.last_check_ms ? `${ago(inv.last_check_ms)}` : 'not yet';
  const history = source === 'tesla' ? historyWords(inv, (ms) => formatDate(ms, LOCAL, { weekday: false, year: true })) : '';
  return h('div', { class: 'panel panel-pad inv-block', id, cover: `inv.settings.${source}` },
    h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('book'), 'Invoices')),
    h('div', { class: 'switch-row switch-row--inline' }, h('span', { class: 'switch' }, input, h('i', { 'aria-hidden': 'true' })),
      h('label', { for: input.id }, 'Supercharger invoices', h('span', { class: 'faint' }, inv.enabled ? ': on' : ': off'))),
    h('p', { class: 'note' }, !inv.available ? `${name} gives no invoices for this account.`
      : inv.note || (source === 'tesla' ? 'Off until you turn it on: nothing is fetched before. Each charge then takes the cost on its invoice, tax included (read from its PDF), unless an admin entered one.' : null)),
    figures([
      metric('Sessions found', inv.sessions, 'number', { size: 'sm', digits: 0, explain: `${num(inv.matched)} matched to a charge, ${num(inv.unmatched)} not.${inv.unmatched_with_car ? ` ${num(inv.unmatched_with_car)} of the car found no charge at their time.` : ''}${inv.matched_hidden ? ` ${num(inv.matched_hidden)} only on a charge row the lists hide.` : ''}` }),
      source === 'tesla' ? metric('Invoices (PDF)', inv.pdfs, 'number', { size: 'sm', digits: 0, explain: `${inv.pdfs_waiting ? `${num(inv.pdfs_waiting)} still to download.` : inv.pdfs_unavailable ? '' : 'All downloaded.'}${inv.pdfs_unavailable ? ` ${num(inv.pdfs_unavailable)} not available: Tesla did not give them, or their account was removed here.` : ''}${inv.pdfs ? ` Tax read from ${num(inv.pdfs_taxed ?? 0)} of ${num(inv.pdfs)}.` : ''}` }) : null,
      metric('Last check', check, null, { size: 'sm', explain: `${inv.next_check_ms ? `Next ${time(inv.next_check_ms, LOCAL)}. ` : ''}${backfillLabel(inv.backfill, inv.end)}. ${num(inv.requests_today)} requests today.` }),
    ].filter(Boolean), 'si-figs'),
    history ? h('p', { class: 'note inv-history' }, history) : null,
    err ? h('p', { class: 'si-last-error warn' }, icon('warn', 'ico--sm'), ' Last error: ', h('b', null, err.message || err.code), err.at_ms ? ` (${ago(err.at_ms)})` : '', '.')
      : h('p', { class: 'si-last-error faint' }, icon('check', 'ico--sm'), ' No error.'),
    h('div', { class: 'inv-downloads' },
      source === 'tesla' ? h('a', { class: 'btn btn--sm', href: invoicesZipUrl('tesla'), download: '' }, icon('download', 'ico--sm'), 'Download all invoices') : null,
      h('span', { class: 'inv-month' }, monthSel, csvLink)),
    unmatched.length ? h('div', { class: 'inv-unmatched' },
      h('span', { class: 'metric-label' }, 'Not matched to a charge'),
      h('ul', { class: 'inv-list' }, unmatched.map((s) => h('li', null,
        h('span', null, s.site), h('span', { class: 'faint' }, formatDate(s.start_ms, LOCAL, { weekday: false, year: true })),
        h('span', { class: 'num' }, formatMoney(s.total, s.currency)))))) : null);
}
