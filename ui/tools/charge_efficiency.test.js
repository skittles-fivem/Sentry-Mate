// How a charge's efficiency reads on the Charges list and a charge's page (ui/packs/instrument/web/pages/charge-efficiency.js):
// a DC charge's is shown over the energy used its import kept or the kWh its invoice billed, and says which; with
// either energy missing (or the two not fitting) it stays "unknown (DC)". A charge of no told kind with billed kWh is
// a fast one too. The Charges card says where its grid figures came from. Made-up figures; needs no browser.
// Run: node --test ui/tools/charge_efficiency.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const PAGES = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages');
const load = () => import(pathToFileURL(path.join(PAGES, 'charge-efficiency.js')).href);

test('a DC charge with both energies shows its efficiency and what it is over', async () => {
  const { effWords, effBasis } = await load();
  const imported = { kind: 'dc', energy_added_kwh: 30.5, energy_grid_kwh: 32.4, energy_grid_source: 'imported', efficiency_pct: 94.1, efficiency_basis: 'imported', losses_kwh: 1.9 };
  const w = effWords(imported);
  assert.equal(w.pct, 94.1);
  assert.equal(w.word, 'imported');
  // never said to be the fast charger's own measurement
  assert.doesNotMatch(w.title, /charger measured|measured at the charger/);
  assert.match(w.title, /inlet/);
  assert.match(effBasis(imported).explain, /not the charger’s grid side/);
  const billed = { ...imported, energy_grid_source: 'invoice', efficiency_basis: 'billed' };
  assert.deepEqual(effWords(billed), { pct: 94.1, word: 'billed', title: 'Energy into the pack over the kWh the Supercharger invoice billed' });
  assert.equal(effBasis(billed).explain, 'billed by the invoice');
});

test('kWh billed as entered with the cost are said to be entered, never an invoice or measured', async () => {
  const { effWords, effBasis, gridSummary } = await load();
  const typed = { kind: 'dc', energy_added_kwh: 36, energy_grid_kwh: 40, energy_grid_source: 'typed', efficiency_pct: 90, efficiency_basis: 'typed', losses_kwh: 4 };
  assert.equal(effWords(typed).word, 'entered');
  assert.doesNotMatch(effWords(typed).title, /invoice/);
  assert.match(effBasis(typed).explain, /as entered/);
  assert.equal(gridSummary({ energy_grid_known: 3, energy_grid_typed: 1 }, 5, (k) => `${k} sessions`), '3 sessions of 5: 2 measured, 1 billed, as entered');
});

test('an AC charge shows its efficiency with no label', async () => {
  const { effWords, effBasis } = await load();
  const ac = { kind: 'ac', efficiency_pct: 90.9, efficiency_basis: 'car', losses_kwh: 2 };
  assert.deepEqual(effWords(ac), { pct: 90.9, word: null, title: 'Energy into the pack over energy from the grid' });
  assert.equal(effBasis(ac), null);
});

test('a DC charge with no efficiency stays unknown, with the server\'s reason where it gives one', async () => {
  const { effWords, effBasis, DC_UNKNOWN } = await load();
  const none = { kind: 'dc', energy_added_kwh: 30.5, energy_grid_kwh: null, efficiency_pct: null, efficiency_basis: null, efficiency_note: null };
  assert.deepEqual(effWords(none), { pct: null, text: 'unknown (DC)', title: DC_UNKNOWN });
  assert.equal(effBasis(none), null);
  const note = 'Energy added and from grid do not fit (102%), so no efficiency is shown.';
  assert.deepEqual(effWords({ ...none, energy_grid_kwh: 32.4, efficiency_note: note }), { pct: null, text: 'unknown (DC)', title: note });
  // not DC: a dash
  assert.equal(effWords({ kind: 'ac', efficiency_pct: null }).text, '—');
  assert.equal(effWords({ kind: null, efficiency_pct: null }).text, '—');
});

test('a charge of no told kind with billed kWh is a fast one, and its title never says there is no grid figure', async () => {
  const { effWords, isFast } = await load();
  const billed = { kind: null, energy_added_kwh: 3, energy_grid_kwh: 3.5, energy_grid_source: 'invoice', efficiency_pct: 85.7, efficiency_basis: 'billed', losses_kwh: 0.5 };
  assert.equal(isFast(billed), true);
  assert.equal(effWords(billed).word, 'billed');
  // billed kWh but no energy added: unknown, and the title says why (not "no grid meter reading")
  const noAdded = { ...billed, energy_added_kwh: null, efficiency_pct: null, efficiency_basis: null, efficiency_note: null };
  const w = effWords(noAdded);
  assert.equal(w.text, 'unknown');
  assert.doesNotMatch(w.title, /No grid meter reading/);
  assert.match(w.title, /Energy added not known/);
  assert.equal(isFast({ kind: null, energy_grid_source: null }), false);
  assert.equal(isFast({ kind: 'ac', energy_grid_source: 'measured' }), false);
});

test('the From the grid card counts measured, imported and billed figures apart', async () => {
  const { gridSummary } = await load();
  const sess = (k) => `${k} ${k === 1 ? 'session' : 'sessions'}`;
  // 3 AC measured, 2 DC with an imported energy used, 1 billed, of 10
  const t = { energy_grid_known: 6, energy_grid_invoiced: 1, energy_grid_imported: 2 };
  assert.equal(gridSummary(t, 10, sess), '6 sessions of 10: 3 measured, 2 DC as imported (the car’s inlet reading), 1 billed by Supercharger invoices');
  // billed only: never "measured on 0"
  assert.equal(gridSummary({ energy_grid_known: 4, energy_grid_invoiced: 4, energy_grid_imported: 0 }, 10, sess), '4 sessions of 10: 4 billed by Supercharger invoices');
  // an older server without the counts: all measured
  assert.equal(gridSummary({ energy_grid_known: 2 }, 5, sess), '2 sessions of 5: 2 measured');
});

test('a charge no input logged has no efficiency to show, and the grid card does not say the car reported it', async () => {
  const { effWords, gridSummary } = await load();
  const w = effWords({ kind: 'dc', energy_added_kwh: 12, energy_grid_kwh: 13, energy_grid_source: 'estimated', efficiency_pct: null, flags: { not_logged: true } });
  assert.deepEqual([w.pct, w.text], [null, '—']);
  assert.match(w.title, /No input logged this charge/);
  assert.equal(gridSummary({ energy_grid_known: 1, energy_grid_estimated: 1, charges_not_logged: 1 }, 2, (k) => `${k} session`), '1 session of 2: 1 estimated');
});

test('an efficiency worked out or typical says so, and one too short to tell says that', async () => {
  const { effWords, effBasis } = await load();
  const worked = { kind: 'ac', energy_added_kwh: 9, energy_grid_kwh: 10, energy_grid_source: 'estimated', efficiency_pct: 90, efficiency_basis: 'estimated', losses_kwh: 1 };
  assert.equal(effWords(worked).word, 'estimated');
  assert.match(effWords(worked).title, /volts and amps/);
  assert.doesNotMatch(effWords(worked).title, /fast charger/);
  assert.match(effBasis({ ...worked, kind: 'dc' }).title, /fast charger/);
  const typical = { kind: 'dc', energy_added_kwh: 9, energy_grid_kwh: null, efficiency_pct: 95, efficiency_basis: 'typical', losses_kwh: null };
  assert.deepEqual([effWords(typical).pct, effWords(typical).word], [95, 'typical']);
  const short = effWords({ kind: 'ac', energy_added_kwh: 0, energy_grid_kwh: 0.01, efficiency_pct: null, efficiency_basis: 'too_short', efficiency_note: null });
  assert.deepEqual([short.pct, short.text], [null, 'too short']);
});

test('a grid energy left out says why, and a top power worked out says it is at the wall', async () => {
  const { effWords, peakWord } = await load();
  const gone = { kind: 'dc', energy_added_kwh: 21, energy_grid_kwh: null, energy_grid_source: null, energy_grid_note: 'Far more than it can have taken.', efficiency_pct: null, efficiency_note: null };
  assert.equal(effWords(gone).title, 'Far more than it can have taken.');
  assert.match(effWords({ ...gone, energy_grid_note: null }).title, /not measured/);
  const kw = (v) => `${v} kW`;
  assert.equal(peakWord({ power_max_kw: 7, power_max_source: 'reported' }, kw), 'Peak 7 kW');
  assert.equal(peakWord({ power_max_kw: 7, power_max_source: 'estimated' }, kw), 'Peak 7 kW at the wall, estimated from its volts and amps');
  assert.equal(peakWord({ power_max_kw: null, power_max_source: null }, kw), null);
});
