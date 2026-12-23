// Supercharger invoices (docs/ui-api.md, "Charges" and "Integrations: Supercharger invoices"): what every pack's
// Charges list, charge page and Settings: Integrations share. The words of a charge's cost source, of an invoice's
// fees, the invoice an applied cost came from, and the links of the downloads (one PDF, the zip, a period's CSV).
//
// Pure functions, no DOM: each pack draws its own cells and blocks and calls these.

import { t, tn } from './i18n.js';
import { startOf, addPeriod, bucketKey, dateFormat } from './time.js';

export const INVOICES_BASE = 'integrations/invoices';

/** The cost sources the server sends (`Charge.cost.source`), in words (the Charges list's cost cell title). */
export const COST_SOURCE_LABELS = Object.freeze({
  tariff: 'Place price',
  manual: 'Entered by an admin',
  free_supercharging: 'Free Supercharging',
  teslamate: 'From TeslaMate',
  tesla_invoice: 'From Tesla invoice',
  teslafi: 'From TeslaFi',
});

/** The cost source in words ("From Tesla invoice"); '' for none or an unknown source. */
export function costSourceLabel(source) {
  const s = String(source ?? '');
  return Object.prototype.hasOwnProperty.call(COST_SOURCE_LABELS, s) ? t(COST_SOURCE_LABELS[s]) : '';
}

/** True for a cost that came from an invoice (Tesla's, or a cost TeslaFi gave). */
export const isInvoiceSource = (source) => source === 'tesla_invoice' || source === 'teslafi';

/** The short words after a cost taken from an invoice: "from Tesla invoice", "from TeslaFi"; '' otherwise. */
export function costFromWords(source) {
  if (source === 'tesla_invoice') return t('from Tesla invoice');
  if (source === 'teslafi') return t('from TeslaFi');
  return '';
}

/** An invoice's source in words: "Tesla invoice", "TeslaFi". */
export const invoiceSourceLabel = (source) => (source === 'teslafi' ? t('TeslaFi') : t('Tesla invoice'));

const FEE_LABELS = { charging: 'Charging', idle: 'Idle fee', other: 'Other fee' };
/** A fee's kind in words: "Charging", "Idle fee", "Other fee". */
export const feeLabel = (kind) => t(FEE_LABELS[kind] || FEE_LABELS.other);

/** Why an invoice's cost is before tax (`cost.tax_note`, an invoice's `tax_note`): its tax is read from its PDF. */
const TAX_NOTES = Object.freeze({
  no_pdf: 'the invoice PDF is not downloaded yet',
  not_read: 'the invoice PDF is not read yet',
  unreadable: 'the invoice PDF could not be read',
});

/** A tax note in words ("the invoice PDF could not be read"); '' for none, an unknown one as unreadable. */
export function taxNoteWords(note) {
  if (!note) return '';
  const s = String(note);
  return t(Object.prototype.hasOwnProperty.call(TAX_NOTES, s) ? TAX_NOTES[s] : TAX_NOTES.unreadable);
}

/**
 * What a cost or an invoice says of its tax: `{ included: true, tax, before_tax }` when the invoice's PDF gave it (the
 * amount is with it), `{ included: false, why }` when it is the charging history's figure before tax, else null.
 */
export function taxOf(x) {
  if (!x) return null;
  if (x.tax != null) return { included: true, tax: x.tax, before_tax: x.before_tax ?? null };
  if (x.tax_note) return { included: false, why: taxNoteWords(x.tax_note) };
  return null;
}

/** The invoice whose total is the charge's cost (`applied`), else null. */
export function appliedInvoice(charge) {
  const list = Array.isArray(charge?.invoices) ? charge.invoices : [];
  return list.find((i) => i && i.applied) || null;
}

/** The invoices kept but not used because an entered cost wins (`applied: false`). */
export function unusedInvoices(charge) {
  const list = Array.isArray(charge?.invoices) ? charge.invoices : [];
  return list.filter((i) => i && !i.applied);
}

const enc = encodeURIComponent;
const qs = (params) => {
  const q = Object.entries(params).filter(([, v]) => v !== null && v !== undefined && v !== '')
    .map(([k, v]) => `${enc(k)}=${enc(String(v))}`).join('&');
  return q ? `?${q}` : '';
};

/** The link of one invoice's PDF on the charge page (same origin, `<a href download>`). */
export const chargeInvoicePdfUrl = (car, charge, invoice) =>
  `/api/v1/cars/${enc(car)}/charges/${enc(charge)}/invoices/${enc(invoice)}/pdf`;

/** The link of one invoice's PDF from the list (admins). */
export const invoicePdfUrl = (invoice) => `/api/v1/${INVOICES_BASE}/${enc(invoice)}/pdf`;

/** The link of the zip of every kept PDF ("Download all invoices"); from_ms/to_ms optional. */
export const invoicesZipUrl = (source = 'tesla', { from_ms, to_ms } = {}) =>
  `/api/v1/${INVOICES_BASE}/zip${qs({ source, from_ms, to_ms })}`;

/** The link of a period's CSV of invoices. */
export const invoicesCsvUrl = (source, { from_ms, to_ms } = {}) =>
  `/api/v1/${INVOICES_BASE}${qs({ source, from_ms, to_ms, format: 'csv' })}`;

/** The invoices block's backfill state in words; end: how Tesla's history ended (none for TeslaFi). */
export function backfillLabel(state, end) {
  if (state === 'running') return t('Reading older invoices');
  if (state === 'done') return !end || end === 'reached' ? t('Older invoices read') : t('Older invoices not all read');
  return t('Older invoices not read');
}

/** Why bills may be missing, by how the read of Tesla's history ended (`end`). */
const HISTORY_ENDS = Object.freeze({
  reached: 'That is all Tesla has.',
  unsure: 'Tesla gave no more, but there may be older ones it did not give.',
  same_page: 'Tesla kept giving the same page, so some bills may be missing.',
  refused: 'Tesla refused to give more or could not be reached, so some bills may be missing. It is asked again once a day.',
});

/**
 * How far Tesla's charging history is read, in plain words: "12 bills read, the oldest from 3 May 2025. That is all
 * Tesla has." inv: the InvoicesBlock; date: writes a time (ms) as a day. '' while invoices are off.
 */
export function historyWords(inv, date) {
  if (!inv?.enabled || !inv.available || inv.backfill === 'off') return '';
  const n = inv.sessions || 0;
  if (!n && inv.end === 'reached') return t('No bills: Tesla has none.');
  const read = !n ? t('No bills read yet.')
    : inv.oldest_ms == null ? tn(n, '{n} bill read.', '{n} bills read.')
      : tn(n, '{n} bill read, from {date}.', '{n} bills read, the oldest from {date}.', { date: date(inv.oldest_ms) });
  let why = '';
  if (Object.prototype.hasOwnProperty.call(HISTORY_ENDS, String(inv.end))) why = t(HISTORY_ENDS[inv.end]);
  else if (inv.backfill === 'running') why = t('Still reading older ones.');
  return why ? `${read} ${why}` : read;
}

/**
 * The months for a per-period CSV picker, newest first: [{ key: '2026-11', label: 'November 2026', from_ms, to_ms }],
 * `n` months ending with the month `nowMs` is in, in the zone `tz`. The current month ends at its end (not now).
 */
export function invoiceMonths(nowMs, tz, n = 12) {
  const out = [];
  let start = startOf(nowMs, 'month', tz);
  const fmt = dateFormat(tz, { month: 'long', year: 'numeric' });
  for (let i = 0; i < n; i++) {
    const end = addPeriod(start, 'month', 1, tz);
    out.push({ key: bucketKey(start, 'month', tz), label: fmt.format(start), from_ms: start, to_ms: end });
    start = addPeriod(start, 'month', -1, tz);
  }
  return out;
}
