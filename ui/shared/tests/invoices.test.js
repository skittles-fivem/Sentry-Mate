// Tests for invoices.js: the cost sources in words, fee words, the applied invoice and the download links.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as I from '../invoices.js';
import { setLocale } from '../i18n.js';

test('every cost source in words', () => {
  setLocale('en-US');
  assert.equal(I.costSourceLabel('tariff'), 'Place price');
  assert.equal(I.costSourceLabel('manual'), 'Entered by an admin');
  assert.equal(I.costSourceLabel('free_supercharging'), 'Free Supercharging');
  assert.equal(I.costSourceLabel('teslamate'), 'From TeslaMate');
  assert.equal(I.costSourceLabel('tesla_invoice'), 'From Tesla invoice');
  assert.equal(I.costSourceLabel('teslafi'), 'From TeslaFi');
  assert.equal(I.costSourceLabel(null), '');
  assert.equal(I.costSourceLabel('toString'), '', 'no inherited keys');
  assert.equal(I.costSourceLabel('something-new'), '');
});

test('invoice sources and their short words', () => {
  assert.ok(I.isInvoiceSource('tesla_invoice'));
  assert.ok(I.isInvoiceSource('teslafi'));
  assert.ok(!I.isInvoiceSource('manual'));
  assert.equal(I.costFromWords('tesla_invoice'), 'from Tesla invoice');
  assert.equal(I.costFromWords('teslafi'), 'from TeslaFi');
  assert.equal(I.costFromWords('tariff'), '');
  assert.equal(I.invoiceSourceLabel('tesla'), 'Tesla invoice');
  assert.equal(I.invoiceSourceLabel('teslafi'), 'TeslaFi');
});

test('fee words', () => {
  assert.equal(I.feeLabel('charging'), 'Charging');
  assert.equal(I.feeLabel('idle'), 'Idle fee');
  assert.equal(I.feeLabel('other'), 'Other fee');
  assert.equal(I.feeLabel(undefined), 'Other fee');
});

test('the applied invoice and the unused ones', () => {
  const a = { id: 'tesla-1', applied: true };
  const b = { id: 'tesla-2', applied: false };
  assert.equal(I.appliedInvoice({ invoices: [b, a] }), a);
  assert.equal(I.appliedInvoice({ invoices: [b] }), null);
  assert.equal(I.appliedInvoice({}), null);
  assert.deepEqual(I.unusedInvoices({ invoices: [a, b] }), [b]);
  assert.deepEqual(I.unusedInvoices(null), []);
});

test('download links', () => {
  assert.equal(I.chargeInvoicePdfUrl('c1', 'ch 3', 'tesla-1000123'), '/api/v1/cars/c1/charges/ch%203/invoices/tesla-1000123/pdf');
  assert.equal(I.invoicePdfUrl('tesla-1000123'), '/api/v1/integrations/invoices/tesla-1000123/pdf');
  assert.equal(I.invoicesZipUrl(), '/api/v1/integrations/invoices/zip?source=tesla');
  assert.equal(I.invoicesZipUrl('tesla', { from_ms: 1, to_ms: 2 }), '/api/v1/integrations/invoices/zip?source=tesla&from_ms=1&to_ms=2');
  assert.equal(I.invoicesCsvUrl('teslafi', { from_ms: 10, to_ms: 20 }), '/api/v1/integrations/invoices?source=teslafi&from_ms=10&to_ms=20&format=csv');
  assert.equal(I.invoicesCsvUrl('tesla'), '/api/v1/integrations/invoices?source=tesla&format=csv');
});

test('backfill words', () => {
  assert.equal(I.backfillLabel('running'), 'Reading older invoices');
  assert.equal(I.backfillLabel('done'), 'Older invoices read');
  assert.equal(I.backfillLabel('off'), 'Older invoices not read');
  assert.equal(I.backfillLabel('done', 'reached'), 'Older invoices read');
  for (const end of ['unsure', 'same_page', 'refused']) assert.equal(I.backfillLabel('done', end), 'Older invoices not all read');
});

test('how far the history is read, in words', () => {
  setLocale('en-US');
  const words = (inv) => I.historyWords({ enabled: true, available: true, backfill: 'done', sessions: 12, oldest_ms: 5, end: null, ...inv }, (ms) => `day ${ms}`);
  assert.equal(words({ end: 'reached' }), '12 bills read, the oldest from day 5. That is all Tesla has.');
  assert.equal(words({ end: 'reached', sessions: 1 }), '1 bill read, from day 5. That is all Tesla has.');
  assert.equal(words({ end: 'unsure' }), '12 bills read, the oldest from day 5. Tesla gave no more, but there may be older ones it did not give.');
  assert.equal(words({ end: 'same_page' }), '12 bills read, the oldest from day 5. Tesla kept giving the same page, so some bills may be missing.');
  assert.equal(words({ end: 'refused' }), '12 bills read, the oldest from day 5. Tesla refused to give more or could not be reached, so some bills may be missing. It is asked again once a day.');
  assert.equal(words({ backfill: 'running' }), '12 bills read, the oldest from day 5. Still reading older ones.');
  assert.equal(words({}), '12 bills read, the oldest from day 5.', 'a server that does not say');
  assert.equal(words({ backfill: 'running', end: 'refused', sessions: 0, oldest_ms: null }), 'No bills read yet. Tesla refused to give more or could not be reached, so some bills may be missing. It is asked again once a day.');
  assert.equal(words({ end: 'reached', sessions: 0, oldest_ms: null }), 'No bills: Tesla has none.');
  assert.equal(words({ enabled: false }), '');
  assert.equal(words({ backfill: 'off' }), '');
  assert.equal(I.historyWords(null), '');
});

test('months for the per-period CSV', () => {
  setLocale('en-US');
  const now = Date.UTC(2026, 10, 16, 17, 30); // 2026-11-16 17:30 UTC
  const m = I.invoiceMonths(now, 'America/Los_Angeles', 3);
  assert.deepEqual(m.map((x) => x.key), ['2026-11', '2026-10', '2026-09']);
  assert.equal(m[0].label, 'November 2026');
  assert.equal(m[0].from_ms, Date.UTC(2026, 10, 1, 7));   // midnight Pacific (PST)
  assert.equal(m[0].to_ms, Date.UTC(2026, 11, 1, 8));
  assert.equal(m[1].to_ms, m[0].from_ms);
  assert.equal(m[1].from_ms, Date.UTC(2026, 9, 1, 7));    // PDT
});

test('the audit log names the invoice changes', async () => {
  const A = await import('../audit.js');
  assert.equal(A.actionLabel('tesla-invoices-changed'), 'Turned Tesla invoices on or off');
  assert.equal(A.actionGroup('invoices-downloaded'), 'integrations');
  const it = A.auditItem({ target: 'settings:tesla-invoices' });
  assert.equal(it.text, 'Tesla Supercharger invoices');
  assert.equal(it.hash, '#tesla');
});

test('the month keys are plain YYYY-MM where the language has digits of its own', () => {
  setLocale('ar-EG');
  const m = I.invoiceMonths(Date.parse('2026-11-16T12:00:00Z'), 'America/Chicago', 2);
  setLocale('en-US');
  assert.deepEqual(m.map((x) => x.key), ['2026-11', '2026-10']);
});

test('an invoice cost with its tax, or before tax and why', () => {
  setLocale('en-US');
  assert.deepEqual(I.taxOf({ amount: 12.9, tax: 0.56, before_tax: 12.34 }), { included: true, tax: 0.56, before_tax: 12.34 });
  assert.deepEqual(I.taxOf({ amount: 12.34, tax_note: 'no_pdf' }), { included: false, why: 'the invoice PDF is not downloaded yet' });
  assert.deepEqual(I.taxOf({ amount: 12.34, tax_note: 'not_read' }), { included: false, why: 'the invoice PDF is not read yet' });
  assert.equal(I.taxOf({ amount: 12.34, tax_note: 'something-new' }).why, 'the invoice PDF could not be read');
  assert.equal(I.taxOf({ amount: 5 }), null);
  assert.equal(I.taxOf(null), null);
  assert.equal(I.taxNoteWords(null), '');
  assert.equal(I.taxNoteWords('toString'), 'the invoice PDF could not be read', 'no inherited keys');
});
