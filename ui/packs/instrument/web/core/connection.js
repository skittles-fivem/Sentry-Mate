// The line over the notices while the server does not answer: since when, and that what is shown may be old.
// It follows the requests (the API's `network` events), not the live stream: while only the stream is down the pages
// still read every few seconds, and nothing on them is old. It shows once no request was answered for WAIT_MS and goes
// with the next answer, or when the stream opens. Nobody signed in: there is nothing to be old, so no line.

import * as api from '../shared/api.js';
import { h } from '../shared/dom.js';
import { signedInHint } from '../shared/prefetch.js';
import { shownZone, dayKey, formatTime, formatDateTime } from '../shared/time.js';
import { icon } from './icons.js';
import * as session from './session.js';

const WAIT_MS = 10000;
// a timer this much later than asked for: the device slept meanwhile, and its first requests are only now under way
const LATE_MS = 3000;

let box = null, words = null;
let down = null;   // since no request was answered: { at (this device's clock), ms (the server's), before (one was, on this visit) }
let timer = 0, due = 0;

const signedOut = () => { const s = session.status(); return s ? !s.signedIn : !signedInHint(); };
const browserZone = () => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'; } catch { return 'UTC'; } };

function since() {
  if (!down.before) return '';
  const tz = shownZone(browserZone()), now = api.now();
  return ` since ${dayKey(down.ms, tz) === dayKey(now, tz) ? formatTime(down.ms, tz) : formatDateTime(down.ms, tz, { weekday: false, now })}`;
}
function say() {
  const text = navigator.onLine === false ? `This device has no internet${since()}. What you see may be old.`
    : `No connection to the server${since()}. What you see may be old. It connects again by itself.`;
  if (words.textContent !== text) words.textContent = text; // (read out once, not at every request that fails)
  box.hidden = false;
}
function later(ms) { due = Date.now() + ms; timer = setTimeout(look, ms); }
function look() {
  clearTimeout(timer);
  if (!down || signedOut()) { box.hidden = true; return; }
  if (!box.hidden) { say(); return; }
  const left = down.at + WAIT_MS - Date.now();
  if (left > 0) { later(left); return; }
  const late = Date.now() - due;
  if (due && late > LATE_MS) { later(LATE_MS); return; }
  // (still in that wait: the next request that fails, of the few sent as the device wakes, does not end it)
  if (due && late < 0) { later(-late); return; }
  // (the stream is open: a read that failed is that read's own trouble. A dead stream is found out by api.js, which
  // tells on('events'))
  if (api.eventsState().state !== 'open') say();
}
function answered() { down = null; due = 0; look(); }

/** Once, after the frame is built: the line stands over the notices (`notices`: their element). */
export function initConnection(notices) {
  words = h('span', { class: 'notice-text', role: 'status' });
  box = h('div', { class: 'notices', id: 'connection', hidden: true }, h('div', { class: 'notice', dataset: { level: 'warning' } }, icon('warn'), words));
  notices.before(box);
  api.on('network', (net) => {
    if (net.ok) { answered(); return; }
    down ??= { at: Date.now(), ms: api.now(), before: net.lastOkMs != null };
    look();
  });
  api.on('events', (info) => { if (info?.state === 'open') answered(); else look(); });
  session.onSession(look);
  for (const type of ['online', 'offline']) window.addEventListener(type, look);
}
