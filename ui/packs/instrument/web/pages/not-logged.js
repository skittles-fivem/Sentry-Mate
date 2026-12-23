// A charge no input logged, worked out from how far the battery rose while the car stood still (docs/ui-api.md:
// `flags.not_logged` of a charge and of a Timeline row). Its start and end are the window it happened in, not its own
// times, so its charging time, power and efficiency are never known. The words the pages show it with.

import { h } from '../shared/dom.js';
import { formatDate, formatDateTime, formatTime, dayKey } from '../shared/time.js';
import { formatMoneyList } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';

/** Whether a charge or a Timeline row is such an estimate. */
export const notLogged = (r) => !!r?.flags?.not_logged;

export const NOT_LOGGED = 'No input logged this charge. It is worked out from how far the battery rose while the car stood still.';
/** The title of its grid energy, in the lists. */
export const NOT_LOGGED_GRID = 'Estimated from the energy added and the usual efficiency of your other charges here';

/** The mark of such a charge: "Estimated", why in its title. */
export const estimatedTag = (text = 'Estimated') => h('span', { class: 'tag tag--plain', title: NOT_LOGGED }, text);

/** The window's end, with its date where that is not the start's: "12:18 AM", "Wed, Nov 4, 12:18 AM". */
const endText = (r, tz, now) => (dayKey(r.start_ms, tz) === dayKey(r.end_ms, tz) ? formatTime(r.end_ms, tz) : formatDateTime(r.end_ms, tz, { now }));

/** The window under its date, in a list: "some time from 2:00 PM to 5:30 PM". */
export const windowText = (r, tz, now) => `some time from ${formatTime(r.start_ms, tz)} to ${endText(r, tz, now)}`;

/** The window in full: "Some time between Tue, Nov 3, 2:00 PM and 5:30 PM". */
export const windowInFull = (r, tz, now) => `Some time between ${formatDateTime(r.start_ms, tz, { now })} and ${endText(r, tz, now)}`;

/** The start cell of a list of charges: the date (a link to its page) with the mark, the window under it. */
export const windowCell = (r, tz, now, href) => h('span', { class: 'cell-text nl-start' },
  h('span', { class: 'nl-top' }, h('a', { class: 'main', href, title: 'Open this estimated charge' }, formatDate(r.start_ms, tz, { year: 'auto', now })), estimatedTag()),
  h('span', { class: 'sub nl-window' }, windowText(r, tz, now)));

/** Of `n` charges counted in a total, how many are estimates: "2 of them estimated"; null when none is. */
export const countText = (n) => (n > 0 ? `${formatNumber(n)} of them estimated` : null);

/** A place's all-time charges, with how many of them are estimates: "12 charges", "12 charges (1 of them estimated)". */
export function chargesText(counts) {
  const n = counts?.charges || 0, est = countText(counts?.charges_not_logged);
  return `${formatNumber(n)} ${n === 1 ? 'charge' : 'charges'}${est ? ` (${est})` : ''}`;
}

/** The part of a total cost that such charges make: "$4.20 of it for estimated charges"; null when none. */
export const costPart = (list) => {
  const some = (list || []).filter((x) => x.amount);
  return some.length ? `${formatMoneyList(some)} of it for estimated charges` : null;
};
