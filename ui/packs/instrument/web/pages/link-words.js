// The words for how good the SMO app's connection is (GET /cars/{car}/link, docs/smo-link.md): the Logs page's line,
// its last spells offline, and the note beside the Overview's live pill. Words only: no page, no reading.

import { formatRelative, formatDuration } from '../shared/time.js';
import { format } from '../shared/units.js';

/** Nothing heard for longer than this: the app is quiet (as the server judges it). */
export const QUIET_MS = 3 * 60_000;
const RESTARTED_MS = 2 * 60_000;
// states of an app that is heard: one that stops being heard is lost, which no event tells
const HEARD = new Set(['ok', 'weak', 'no_internet', 'uploads_stuck', 'can_quiet', 'restarted']);
const NETS = { wifi: 'Wi-Fi', cellular: 'mobile', ethernet: 'wired', other: 'other network', none: 'no network' };
const ERRORS = { timeout: 'timed out', dns: 'server name not found', unreachable: 'server not reached', refused: 'connection refused',
  tls: 'secure connection failed', cut: 'connection cut off', http_507: 'the server has no room' };
// what helps while it goes on, for the states a person can do something about
const HELP = {
  lost: 'Check that the unit in the car has power and a network. Logs it recorded come in when it is back.',
  no_internet: 'Check the hotspot or the Wi-Fi in the car.',
  uploads_stuck: 'The logs are safe on the unit and are sent again by themselves.',
};
const WHY = {
  signal: 'No network. The app kept running.',
  no_internet: 'On a network without internet. The app kept running.',
  server: 'It had internet but could not reach this server. The app kept running.',
  app: 'The SMO app stopped and started again.',
  unit: 'The unit itself restarted or lost its power.',
  paused: 'The unit held the app still: it took no reading.',
};
const of = (words, k) => (typeof k === 'string' && Object.hasOwn(words, k) ? words[k] : null);

/** A signal: "-86 dBm Wi-Fi", or the network alone; null when nothing is known of it. */
export function signalWords(r) {
  const net = of(NETS, r?.net);
  if (!Number.isFinite(r?.rssi_dbm)) return net;
  return `${r.rssi_dbm} dBm${net ? ` ${net}` : ''}`;
}

/** Whether an answer the page read at `readAt` is too old to say how the connection is at `now` (a phone that slept, no way
 *  to the server): its age is the page's, not the app's. */
export const tooOld = (readAt, now) => readAt != null && now - readAt > QUIET_MS;
export const CHECKING = { text: 'checking the connection', title: 'This page has not heard from the server for a while. It is asking again.' };

/** When a reading last came in. */
const readingMs = (link) => link.heard_ms ?? link.last.received_ms;

/** The state at the server clock's `now` and since when: the answer's own, gone on by the clock since it was read. */
export function linkState(link, now) {
  if (!link?.last) return { state: 'none', since: null };
  // (the live stream's frames are the app's word too: `live_ms`)
  const heard = Math.max(readingMs(link), link.live_ms ?? 0);
  if (HEARD.has(link.state) && now - heard > QUIET_MS) return { state: 'lost', since: heard };
  if (link.state === 'restarted' && now - link.state_since_ms > RESTARTED_MS) return { state: link.reasons?.[0] || 'ok', since: null };
  return { state: link.state, since: link.state_since_ms };
}

/** Why an upload failed: "timed out", "server said 503". */
const errorWords = (e) => of(ERRORS, e) ?? (/^http_\d{3}$/.test(e || '') ? `server said ${e.slice(5)}` : null);

/**
 * The connection in a few words at the server clock's `now`: { text, title, tone: 'live' | 'plain' | 'warm' | 'danger' },
 * or null for a car whose app never sent a reading (or a state this page has no words for).
 */
export function linkNote(link, now) {
  const { state, since } = linkState(link, now);
  if (state === 'none') return null;
  const last = link.last, signal = signalWords(last), ago = since == null ? '' : ` ${formatRelative(since, now)}`;
  const and = (text, more) => (more ? `${text} · ${more}` : text);
  switch (state) {
    // (its live stream alone says so: the last signal is an old one)
    case 'ok': if (now - readingMs(link) > QUIET_MS) return { tone: 'live', text: 'Connected', title: 'The SMO app’s live stream comes in. Its readings of the connection stopped, so the signal is not known.' };
      return { tone: 'live', text: and('Connected', signal), title: 'The SMO app is connected to this server.' };
    case 'weak': return { tone: 'warm', text: and('Weak signal', signal), title: 'The SMO app is connected over a weak signal: uploads and live values can stall.' };
    case 'no_internet': return { tone: 'warm', text: and('No internet', signal), title: 'The SMO app’s network has no internet, as Android says. On a phone’s hotspot the phone may have no service.' };
    case 'uploads_stuck': {
      const n = last.logs_waiting;
      return { tone: 'warm', text: and('Uploads stuck', [n ? `${n} ${n === 1 ? 'log' : 'logs'} waiting` : null, errorWords(last.upload_error)].filter(Boolean).join(', ')),
        title: 'The SMO app is connected, but its CAN logs do not go up. They stay on the unit until they do.' };
    }
    case 'can_quiet': return { tone: 'plain', text: and('Connected', since == null ? 'no CAN data' : `no CAN data for ${formatDuration(now - since)}`), title: 'The SMO app is connected, and the car sends it nothing: its CAN is asleep, or the adapter is not plugged in.' };
    case 'restarted': return link.rebooted
      ? { tone: 'warm', text: `Unit restarted${ago}`, title: 'The unit the SMO app runs on started again, and the app with it.' }
      : { tone: 'warm', text: `SMO app restarted${ago}`, title: 'The SMO app started again; the unit it runs on stayed on.' };
    case 'lost': return { tone: 'danger', text: and(`Signal lost${ago}`, signal ? `last ${signal}` : null), title: 'The SMO app stopped sending without saying that it goes to sleep or off. Why is known once it is back.' };
    case 'asleep': return { tone: 'plain', text: `Unit went to sleep${ago}`, title: 'The SMO app said that its unit goes to sleep.' };
    case 'off': return { tone: 'plain', text: `Unit switched off${ago}`, title: 'The SMO app said that its unit shuts down.' };
    default: return null;
  }
}

/** What to do about it, in a line; null: nothing. `logs`: the person can open the Logs page. */
export function linkHelp(link, now, { logs = false } = {}) {
  const { state } = linkState(link, now), text = of(HELP, state);
  return text && state === 'uploads_stuck' && logs ? `${text} If this lasts, open Logs.` : text;
}

/** "12 logs waiting" for a connected app with a queue: null for one or none, and where the note says it (stuck) or it is old. */
export function queueWords(link, now) {
  const n = link?.last?.logs_waiting;
  return n >= 2 && now - readingMs(link) <= QUIET_MS && ['ok', 'weak', 'no_internet', 'can_quiet'].includes(linkState(link, now).state) ? `${n} logs waiting` : null;
}

const degrees = (r) => (Number.isFinite(r?.temp_c) ? format(r.temp_c, 'temperature', { digits: 0 }) : null);

/** How warm the unit is, "107 °F", for an app that is heard: null where it did not say, and where its reading is old. */
export function tempWords(link, now) {
  return link?.last && now - readingMs(link) <= QUIET_MS && HEARD.has(linkState(link, now).state) ? degrees(link.last) : null;
}

/** The newest reading: "Last reading 2 min ago: -71 dBm Wi-Fi, internet, answer in 84 ms, 3 logs waiting, unit at 41 °C"; null: none. */
export function lastWords(link, now) {
  const r = link?.last;
  if (!r) return null;
  const n = r.logs_waiting;
  const facts = [signalWords(r), r.internet == null || r.net === 'none' ? null : r.internet ? 'internet' : 'no internet',
    r.rtt_ms == null ? null : `answer in ${r.rtt_ms} ms`, n ? `${n} ${n === 1 ? 'log' : 'logs'} waiting` : null,
    degrees(r) ? `unit at ${degrees(r)}` : null].filter(Boolean);
  return `Last reading ${formatRelative(link.heard_ms ?? r.received_ms, now)}${facts.length ? `: ${facts.join(', ')}` : ''}`;
}

/** A spell offline: { text: "Offline for 12 min", why }. */
export function outageWords(o) {
  const signal = signalWords(o);
  return { text: `Offline for ${formatDuration(o.end_ms - o.start_ms)}`,
    why: [of(WHY, o.why), signal ? `Before it: ${signal}.` : null].filter(Boolean).join(' ') };
}
