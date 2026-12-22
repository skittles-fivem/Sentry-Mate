// The words for the updates a car was offered (GET /cars/{car}/update-offers, and `off_can.update_gone` of its Now):
// the Software page's list, the Overview's Software update row and the Timeline's entries. Words only: no page, no
// reading. When one went is a window (last seen waiting, first seen gone); why it went is not known and never said.

import { dayKey, formatDateTime, formatTime } from '../shared/time.js';

const SHORT = { tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'TeslaMate', import: 'TeslaFi import', smo: 'SMO' };
const who = (refs) => [...new Set((refs || []).map((s) => SHORT[s.kind] || s.label))].join(', ');
const full = (ms, tz, now) => formatDateTime(ms, tz, { weekday: false, now });
// a time after `before`: of the same day, the time alone
const after = (ms, before, tz, now) => (dayKey(ms, tz) === dayKey(before, tz) ? formatTime(ms, tz) : full(ms, tz, now));
const at = (ms, before, tz, now) => `${dayKey(ms, tz) === dayKey(before, tz) ? 'at' : 'on'} ${after(ms, before, tz, now)}`;

/** "between 1:40 PM and 2:05 PM"; one time when both read the same. `before`: the time said just before it. */
export function windowWords(from, to, tz, now, before = null) {
  const a = before == null ? full(from, tz, now) : after(from, before, tz, now);
  return full(from, tz, now) === full(to, tz, now) ? `${before != null && dayKey(from, tz) === dayKey(before, tz) ? 'at' : 'on'} ${a}`
    : `between ${a} and ${after(to, from, tz, now)}`;
}

/** What the car said in the window an update went in: a fact beside it, not its cause. */
export const SERVICE_FACT = 'The car said it was in service mode in that time.';

/** One offered update as { text, facts }: the line, and what is said beside it. */
export function offerWords(o, tz, now) {
  const parts = [`${o.version || 'An update'} ${o.first_known ? 'was offered' : 'waited already on'} ${full(o.first_ms, tz, now)}`];
  let last = o.first_ms;
  const said = (ms) => { const w = at(ms, last, tz, now); last = ms; return w; };
  const step = (kind) => (o.steps || []).find((s) => s.kind === kind);
  const pct = (v) => (v == null ? '' : ` ${Math.round(v)}%`);
  const done = step('downloaded'), part = step('downloading');
  if (done) parts.push(`downloaded${pct(done.pct)}${done.first_ms > last ? ` ${said(done.first_ms)}` : ''}`);
  else if (part) parts.push(`downloading${part.pct != null ? `, up to${pct(part.pct)}` : ''}${part.last_ms > last ? ` ${said(part.last_ms)}` : ''}`);
  const set = step('scheduled'), runs = step('installing');
  if (set) parts.push(`its install was scheduled${set.first_ms > last ? ` ${said(set.first_ms)}` : ''}`);
  if (runs) parts.push(`installing${runs.first_ms > last ? ` ${said(runs.first_ms)}` : ''}`);
  const span = o.ended_to_ms == null ? '' : windowWords(o.ended_from_ms ?? o.ended_to_ms, o.ended_to_ms, tz, now, last);
  const end = {
    installed: () => `installed ${span}`,
    gone: () => `gone without installing ${span}`,
    replaced: () => `replaced by ${o.replaced_by || 'another version'} ${span}`,
    waiting: () => 'still waiting',
    not_heard: () => `last seen waiting ${at(o.last_waiting_ms, last, tz, now)}, not seen waiting since`,
  }[o.state];
  if (end) parts.push(end());
  const by = who(o.ended_sources?.length ? o.ended_sources : o.sources);
  const facts = [
    o.service_mode ? SERVICE_FACT : null,
    o.installed_later_ms != null ? `The car ran it later, first seen ${full(o.installed_later_ms, tz, now)}.` : null,
  ].filter(Boolean);
  return { text: `${parts.join(', ')}${by ? ` (${by})` : ''}`, facts };
}

/** The Overview's word of an update that went in the last days: [the word, the rest]. */
export function goneWords(g, tz, now) {
  return ['An update that waited is gone',
    ` · ${g.version ? `${g.version}, ` : ''}${windowWords(g.from_ms, g.to_ms, tz, now)}${g.service_mode ? `. ${SERVICE_FACT}` : ''}`];
}
