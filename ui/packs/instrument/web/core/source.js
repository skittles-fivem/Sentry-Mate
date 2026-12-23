// Where data came from: SMO (the Screenmate CAN Bridge's signed logs), the Tesla API (the Tesla Owner API this
// server reads), TeslaFi (its polls, read with the owner's TeslaFi token) or an import (TeslaMate's or TeslaFi's
// history). Every row of the API carries `sources` (a list of
// { kind: smo | tesla_api | teslafi_api | teslamate_local | import, site?, label }; a value on the Overview may also be
// smo_live, the car's live stream, shown and never stored) and `source_label` (one line for all of them). Pages show
// that line, never the old `source` word, which the server drops in a later release (read here only as a
// fallback for an answer without `sources`).
//
//   srcMark(row)           a small chip: a mark per input and the server's line ("Data from SMO and the Tesla API")
//   srcMark(row, { short: true })   the same with short words ("SMO + Tesla API"), the full line as its title
//   srcText(row)           the line as text (for CSV and titles)
//   srcShort(row)          the short words as text
//   srcTitle(row)          a list row's hover title (the line, and when its energy is estimated)
//   estimated(row)         true when the row's energy is an estimate (Tesla API data alone: energy_basis estimated)
//   SOURCE_FILTER          the options of a source filter: every source, SMO, Tesla API, TeslaFi, imported (each site)

import { h, steady } from '../shared/dom.js';

export const SOURCE_FILTER = [['', 'Every source'], ['smo', 'SMO'], ['tesla_api', 'Tesla API'], ['teslafi_api', 'TeslaFi (live)'], ['teslamate_local', 'Local TeslaMate (live)'], ['import', 'Imported'], ['import:teslamate', 'Imported from TeslaMate'], ['import:teslafi', 'Imported from TeslaFi']];
// the old filter words, read as the new ones (it stands with the pages' first reads, which are made with it)
export { filterWord } from './first-reads.js';
export const FILTER_WORDS = { smo: 'SMO data only', tesla_api: 'Tesla API data only', teslafi_api: 'data from TeslaFi only', teslamate_local: 'data from local TeslaMate only', import: 'imported history only', 'import:teslamate': 'history imported from TeslaMate only', 'import:teslafi': 'history imported from TeslaFi only' };
/** The options of a source select, with the value in use always among them (so the select never hides a filter). */
export function sourceOptions(v) {
  if (!v || SOURCE_FILTER.some(([x]) => x === v)) return SOURCE_FILTER;
  const site = /^import:(.+)$/.exec(v)?.[1];
  return [...SOURCE_FILTER, [v, site ? `Imported from ${SITE[site] || site}` : v]];
}

const SHORT = { smo: 'SMO', smo_live: 'Live stream', tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'Local TeslaMate', import: 'Imported' };
const LABEL = { smo: 'Data from SMO', smo_live: 'Live stream from the car', tesla_api: 'Data from the Tesla API', teslafi_api: 'Data from TeslaFi', teslamate_local: 'Data from local TeslaMate', import: 'Imported' };
const SITE = { teslamate: 'TeslaMate', teslafi: 'TeslaFi' };
// the old single word, for an answer that has no sources yet
const LEGACY = { can: [{ kind: 'smo', label: 'Data from SMO' }], teslamate: [{ kind: 'import', site: 'teslamate', label: 'Imported from TeslaMate' }],
  tesla_api: [{ kind: 'tesla_api', label: 'Data from the Tesla API' }], teslafi: [{ kind: 'import', site: 'teslafi', label: 'Imported from TeslaFi' }],
  teslafi_api: [{ kind: 'teslafi_api', label: 'Data from TeslaFi' }],
  teslamate_local: [{ kind: 'teslamate_local', label: 'Data from local TeslaMate' }] };

/** The row's sources as a list (never null). */
export function sourcesOf(row) {
  if (Array.isArray(row?.sources) && row.sources.length) return row.sources;
  return LEGACY[row?.source] || [];
}
export const kindsOf = (row) => [...new Set(sourcesOf(row).map((s) => s.kind))];
export const hasKind = (row, kind) => sourcesOf(row).some((s) => s.kind === kind);
export const isImported = (row) => hasKind(row, 'import');
export const apiOnly = (row) => { const k = kindsOf(row); return k.length === 1 && k[0] === 'tesla_api'; };

const shortOf = (s) => (s.kind === 'import' && SITE[s.site] ? `${SITE[s.site]} import` : SHORT[s.kind] || s.label || s.kind);
const labelOf = (s) => s.label || (s.kind === 'import' && SITE[s.site] ? `Imported from ${SITE[s.site]}` : LABEL[s.kind] || s.kind);

/** The server's one line ("Data from SMO and the Tesla API"), else one made of the labels. */
export function srcText(row) {
  if (row?.source_label) return row.source_label;
  const list = sourcesOf(row);
  if (!list.length) return '';
  if (list.length === 1) return labelOf(list[0]);
  return list.map(labelOf).join(', ');
}
/** Short words: "SMO", "Tesla API", "SMO + Tesla API", "TeslaMate import". */
export function srcShort(row) {
  const list = sourcesOf(row);
  return [...new Set(list.map(shortOf))].join(' + ');
}

// (not a charge no input logged: its page and its mark say what it is worked out from, which is no power reading)
export const estimated = (row) => row?.energy_basis === 'estimated' && !row.flags?.not_logged;

/**
 * The chip: one mark per input (SMO, Tesla API, import) and the words. Empty sources (an admin typed the
 * value) give `typed` words when given, else nothing.
 *   srcMark(drive)                     marks + "Data from SMO and the Tesla API"
 *   srcMark(drive, { short: true })    marks + "SMO + Tesla API" (title: the full line)
 *   srcMark(drive, { estimated: true }) adds "energy estimated" when the row's energy_basis is estimated
 */
export function srcMark(row, { short = false, estimated: est = false, typed = null, cls = null } = {}) {
  const list = sourcesOf(row);
  if (!list.length) return typed ? h('span', { class: ['src', 'src--typed', cls] }, h('span', { class: 'src-text' }, typed)) : null;
  const kinds = [...new Set(list.map((s) => s.kind))];
  const full = srcText(row);
  const showEst = est && estimated(row);
  return h('span', { class: ['src', cls], dataset: { kinds: kinds.join(' ') }, title: short ? full + (showEst ? '. Energy is estimated from the Tesla API\'s power readings.' : '') : null },
    h('span', { class: 'src-marks', 'aria-hidden': 'true' }, kinds.map((k) => h('i', { class: `src-m src-m--${k}` }))),
    h('span', { class: 'src-text' }, short ? srcShort(row) : full),
    showEst ? h('span', { class: 'src-est' }, short ? 'est.' : 'energy estimated') : null);
}

/** A list row's hover title: where its data came from (and that its energy is estimated), never shown in the row
 * itself; the row's own page shows the sources. Empty when the row has no sources. */
export function srcTitle(row) {
  const line = srcText(row);
  if (!line) return '';
  return `${line}${estimated(row) ? '. Energy is estimated from the Tesla API\'s power readings.' : ''}`;
}

/** "estimated" words for an energy figure of a Tesla-only row, else null. */
export const estNote = (row) => (estimated(row) ? 'Estimated: Tesla API power readings, summed' : null);

/** The live inputs line of a car (/now inputs): "Live inputs: SMO 1 min ago · Tesla API 2 min ago". ago(ms) words a time, now_ms
 * the moment it counts from: each age under an hour stands in a box as wide as any age under an hour, so the line does
 * not wrap anew as it counts. */
export function inputsLine(inputs, ago, now_ms = Date.now()) {
  const list = (inputs || []).filter(Boolean);
  if (!list.length) return null;
  const HOUR = 3600000, young = [59000, HOUR - 60000].map((x) => ago(now_ms - x));
  const age = (ms) => {
    const el = h('span', { class: 'src-age' }, ago(ms));
    return now_ms - ms < HOUR ? steady(el, [ago(ms), ...young]) : el;
  };
  return h('span', { class: 'src-inputs' },
    h('span', { class: 'src-inputs-label' }, list.length > 1 ? 'Live inputs' : 'Live input'),
    list.map((i) => h('span', { class: 'src', dataset: { kinds: i.kind }, title: i.label || null },
      h('span', { class: 'src-marks', 'aria-hidden': 'true' }, h('i', { class: `src-m src-m--${i.kind}` })),
      h('span', { class: 'src-text' }, SHORT[i.kind] || i.label || i.kind),
      i.last_ms != null ? age(i.last_ms) : h('span', { class: 'src-age' }, 'nothing yet'))));
}
