// The words of "Ready to drive" (docs/car-control.md, J.10), without the page: what a plan does now, what stood in its
// way, and what is typed checked. Nothing here touches the page or sends anything. Tests: ui/tools/ready_math.test.js.

import { daysText, tempText } from './schedules-math.js';

/** What is asked for in a new one: a usual morning. */
export const FRESH = Object.freeze({ on: true, once: false, days: 62, minute: 420, pct: 90, back_pct: 80, heat: false, heat_to_dc: 250 });
export const KEYS = Object.freeze(Object.keys(FRESH));
export const bodyOf = (p) => Object.fromEntries(KEYS.map((k) => [k, p[k]]));

export const daysOf = (p) => (p.once ? 'Once' : daysText(p.days));

const HELD = {
  not_plugged_in: 'the car is not plugged in', fast_charging: 'the car is at a fast charger', not_in_park: 'the car is not in Park',
  pi_offline: 'the Sentry USB is offline', ble_down: 'the Sentry USB has no Bluetooth link to the car', pi_control_off: 'control is off on the Sentry USB',
  clock_skew: 'the clock of the Sentry USB is wrong', server_clock: 'this server’s clock is not set', gear_unknown: 'the car’s gear could not be read',
  bad_signature: 'a warning on the Controls tab waits for an admin', group_off: 'it is turned off on the Sentry USB', car_refused: 'the car refused it',
  car_off: 'it is turned off for this car', unknown: 'no answer came', expired: 'the car did not answer in time',
};
export const heldText = (why) => HELD[why] || 'the command did not get through';

/** Why nothing would be sent at all ({ text, fix }), or null. what: 'charge' or 'heat'. */
export function offText(why, what = 'charge') {
  if (!why) return null;
  const it = what === 'heat' ? 'The battery is not heated' : 'Nothing is sent';
  const text = {
    set_times_off: `${it}: “Commands at set times” is off for this car.`,
    unpaired: `${it}: this car’s Sentry USB is not paired.`,
    control_off: `${it}: car control is off.`,
    car_off: `${it}: ${what === 'heat' ? 'Climate' : 'Charging'} is off for this car.`,
    account_gone: `${it}: the account that made this was removed. Delete it and add a new one.`,
  }[why] || `${it}: the account that made this may not ${what === 'heat' ? 'heat the battery' : 'charge the car'}.`;
  return { text, fix: ['set_times_off', 'unpaired', 'control_off', 'car_off'].includes(why) };
}

const small = (s) => s.replace(/^(Today|Yesterday|Tomorrow)/, (w) => w.toLowerCase());
/** A moment beside another that was just said: its time alone when it is on the same day. */
const beside = (ms, said, when) => { const a = when(ms), b = when(said), n = a.lastIndexOf(', '); return n > 0 && a.slice(0, n) === b.slice(0, b.lastIndexOf(', ')) ? a.slice(n + 2) : small(a); };

/** What a plan does now: { text, tone }. when(ms): 'Tomorrow, 7:00 AM'; dur(ms): '1 h 5 min'. */
export function nowText(p, { when, now }) {
  const at = p.ready_ms == null ? '' : small(when(p.ready_ms));
  switch (p.phase) {
    case 'off': return { text: 'Off', tone: 'plain' };
    case 'putting_back': return { text: p.why ? `Back to ${p.back_pct}% as soon as it can be: ${heldText(p.why)}.` : `Setting the limit back to ${p.back_pct}%.`, tone: p.why && p.why !== 'not_in_park' ? 'warn' : 'plain' };
    case 'ready': return { text: `Charged for ${at}.`, tone: 'ok' };
    case 'charging': return { text: `Charging to ${p.pct}% for ${at}.`, tone: 'ok' };
    case 'starting': return p.why ? { text: `It should charge now for ${at}, but ${heldText(p.why)}. It is tried again by itself.`, tone: 'warn' }
      : p.heating || now < p.start_ms ? { text: `Charging starts at about ${small(when(p.start_ms))}.`, tone: 'ok' } : { text: `Starting to charge for ${at}.`, tone: 'ok' };
    default: return p.why_not || p.ready_ms == null ? { text: '', tone: 'plain' }
      : { text: `Next: ${at}. Starts to charge at about ${beside(Math.max(p.start_ms, now), p.ready_ms, when)}.`, tone: 'plain' };
  }
}

/** What the battery's heating does: { text, tone }, or null for a plan without it. */
export function heatText(p, { when, unit = 'c' }) {
  if (!p.heat) return null;
  const to = tempText(p.heat_to_dc, unit);
  if (p.heating) return { text: `Heating the battery to ${to} now.`, tone: 'ok' };
  if (p.heat_warm) return { text: `The battery is warm. It is kept at about ${to} until it is time.`, tone: 'ok' };
  if (p.heat_why === 'no_temperature') return { text: 'Heating stopped: the battery’s temperature was not known.', tone: 'warn' };
  if (p.heat_why) return { text: p.heat_why === 'car_refused' ? 'The car refused to heat its battery. Its software may be too old for that.' : `Battery not heated yet: ${heldText(p.heat_why)}.`, tone: 'warn' };
  if (p.phase === 'off' || p.heat_ms == null || p.why_not || p.heat_why_not || ['putting_back', 'ready'].includes(p.phase)) return null;
  return { text: `Heats the battery to ${to} from ${beside(p.heat_ms, p.ready_ms, when)}, while plugged in.`, tone: 'plain' };
}

const END = {
  ready: (l) => (l.soc != null ? `Last time ready at ${Math.round(l.soc)}%` : 'Last time ready'), late: () => 'Last time ready, but late',
  short: (l) => `Last time not full${l.soc != null ? `: ${Math.round(l.soc)}%` : ''}`, left: () => 'Last time you left before it was full',
  missed: (l) => `Last time not charged: ${heldText(l.why)}`, changed: () => 'Last time somebody set another limit',
};
export const lastText = (l, when) => (l && END[l.end] ? `${END[l.end](l)} · ${when(l.ready_ms)}` : null);

/** How long it takes and what that rests on. dur(ms), kw(n): in the reader's way. */
export function takesText(p, { dur, kw }) {
  if (!(p.takes_min >= 1)) return null;
  const from = { here: `at ${kw(p.takes_kw)}, as before at this charger`, elsewhere: `at ${kw(p.takes_kw)}, as at other chargers`, guess: 'a guess until it has charged a few times' }[p.takes_from];
  return `Takes about ${dur(p.takes_min * 60_000)} (${from})`;
}

/** What the battery can be heated to, in tenths of a degree C. */
export const HEAT = Object.freeze({ least: 100, most: 450 });

/** What is typed, checked: { body, errors: { field: text } }. */
export function check(v, unit = 'c') {
  const errors = {}, whole = (n) => Number.isInteger(n) && n >= 50 && n <= 100;
  if (v.minute == null) errors.minute = 'Choose a time.';
  if (!whole(v.pct)) errors.pct = 'A whole number from 50 to 100.';
  if (!whole(v.back_pct)) errors.back_pct = 'A whole number from 50 to 100.';
  else if (whole(v.pct) && v.back_pct >= v.pct) errors.back_pct = 'Must be lower than what it charges to.';
  if (v.heat && !(Number.isInteger(v.heat_to_dc) && v.heat_to_dc >= HEAT.least && v.heat_to_dc <= HEAT.most)) errors.heat_to_dc = `From ${tempText(HEAT.least, unit)} to ${tempText(HEAT.most, unit)}.`;
  if (!v.once && !v.days) errors.days = 'Pick at least one day.';
  return { body: bodyOf(v), errors };
}
