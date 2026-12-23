// How a charge's efficiency and grid energy read on the Charges list, a trip's charges and a charge's page: what
// the efficiency is over (the server's `efficiency_basis`), where the grid energy came from (`energy_grid_source`)
// and, without an efficiency, why. A DC charge's efficiency is the energy added over the energy used its import kept
// (TeslaMate works that out from the car's own charger power, the power at the inlet: not the fast charger's grid
// side) or over the kWh its Supercharger invoice billed, so it says which; an AC charge's is over the grid energy
// the car measured. (The lists' Download CSV is the server's, with `energy_grid_source` and `efficiency_basis`.)
// Pure: no DOM.
// Tested by ui/tools/charge_efficiency.test.js.

const BASIS = {
  imported: { word: 'imported', explain: 'over the energy used its import kept (the car’s own reading at the inlet, not the charger’s grid side)', title: 'Energy into the pack over the energy used its import kept (the car’s own reading at the inlet; the fast charger’s grid side is not known)' },
  billed: { word: 'billed', explain: 'billed by the invoice', title: 'Energy into the pack over the kWh the Supercharger invoice billed' },
  estimated: { word: 'estimated', explain: 'over the energy worked out from the charging power the car reported (not the charger’s grid side)', title: 'Energy into the pack over the energy worked out from the charging power the car reported each minute (the fast charger’s grid side is not known)' },
  typed: { word: 'entered', explain: 'over the kWh billed, as entered with the cost', title: 'Energy into the pack over the kWh the charger billed, as entered with the cost' },
  typical: { word: 'typical', explain: 'this car’s usual figure; this charge’s own could not be measured', title: 'This car’s usual charging efficiency: one of this charge’s own two energies was not recorded' },
};
// an AC charge one of whose two energies was worked out (the range gained, or the volts times the amps)
const AC_WORKED = { word: 'estimated', explain: 'worked out from the range added, or the volts and amps the car reported', title: 'Energy into the pack over energy from the grid, one of them worked out: from the range the charge added, or the volts and amps the car reported' };
const TOO_SHORT = 'Too short, or too little energy, to work out an efficiency.';
const PLAIN = 'Energy into the pack over energy from the grid';
export const DC_UNKNOWN = 'From grid not known (a fast charger’s grid side is not measured, and no invoice or entered cost gives the kWh billed), so the efficiency is unknown.';
const NOT_LOGGED = 'No input logged this charge, so its efficiency is unknown.';
const ADDED_UNKNOWN = 'Energy added not known for this charge, so the efficiency is unknown.';
const NOT_COMPARED = 'Energy added and from grid cannot be compared for this charge, so the efficiency is unknown.';

/** What an efficiency is over where that needs saying (`{ word, explain, title }`), or null (measured on AC, or none). */
export function effBasis(c) {
  if (c?.efficiency_pct == null) return null;
  return (c.efficiency_basis === 'estimated' && c.kind !== 'dc' ? AC_WORKED : BASIS[c.efficiency_basis]) || null;
}

/**
 * A fast charge as far as its grid energy and efficiency go: DC as listed, or a charge of no told kind whose grid
 * energy its Supercharger invoice billed (the server matches invoices to fast charges only).
 */
export function isFast(c) {
  return c?.kind === 'dc' || c?.energy_grid_source === 'invoice';
}

/**
 * The Charges list's efficiency cell: `{ pct, word, title }` with an efficiency (`word` the basis's label, else
 * null), else `{ pct: null, text, title }`: "unknown (DC)" for a DC charge, "unknown" for another fast one, "—"
 * otherwise, with the server's `efficiency_note` as the title where it gives one.
 */
export function effWords(c) {
  if (c.efficiency_pct != null) {
    const b = effBasis(c);
    return { pct: c.efficiency_pct, word: b ? b.word : null, title: b ? b.title : PLAIN };
  }
  if (c.flags?.not_logged) return { pct: null, text: '—', title: NOT_LOGGED };
  if (c.efficiency_basis === 'too_short') return { pct: null, text: 'too short', title: c.efficiency_note || TOO_SHORT };
  const fast = isFast(c);
  const text = c.kind === 'dc' ? 'unknown (DC)' : fast ? 'unknown' : '—';
  const title = c.efficiency_note
    || c.energy_grid_note
    || (c.energy_grid_kwh != null ? (c.energy_added_kwh == null ? ADDED_UNKNOWN : NOT_COMPARED)
      : fast ? DC_UNKNOWN : 'No grid meter reading for this charge.');
  return { pct: null, text, title };
}

/**
 * A charge's top power as the lists' titles say it (`format`: the units' own), or null: one worked out from an imported
 * charge's volts and amps is the power at the wall, and says so.
 */
export function peakWord(c, format) {
  if (c?.power_max_kw == null) return null;
  return `Peak ${format(c.power_max_kw, 'power')}${c.power_max_source === 'estimated' ? ' at the wall, estimated from its volts and amps' : ''}`;
}

/**
 * The Charges list's "From the grid" card's words for the list's totals `t` over `n` charges: how many have a grid
 * figure and where those came from, measured (by the car), a DC charge's imported energy used, or billed by an
 * invoice, so the card never calls billed or imported kWh measured. `sess(k)` says "k sessions", `num(k)` a count.
 */
export function gridSummary(t, n, sess, num = String) {
  const known = t.energy_grid_known ?? 0, invoiced = t.energy_grid_invoiced ?? 0, imported = t.energy_grid_imported ?? 0, typed = t.energy_grid_typed ?? 0, worked = t.energy_grid_estimated ?? 0;
  const measured = Math.max(0, known - invoiced - imported - typed - worked);
  const parts = [
    measured ? `${num(measured)} measured` : null,
    imported ? `${num(imported)} DC as imported (the car’s inlet reading)` : null,
    invoiced ? `${num(invoiced)} billed by Supercharger invoices` : null,
    typed ? `${num(typed)} billed, as entered` : null,
    // (an estimated charge has no reading of the car's: with one in the list, only "estimated" is true of them all)
    worked ? `${num(worked)} estimated${t.charges_not_logged ? '' : ' from the car’s charging readings'}` : null,
  ].filter(Boolean);
  return `${sess(known)} of ${num(n)}${parts.length ? `: ${parts.join(', ')}` : ''}`;
}
