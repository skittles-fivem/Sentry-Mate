// The car's live stream on its Overview (/now `live`, docs/ui-api.md "Live stream of a car's CAN Bridge"): the words
// of the pill on the Now and of the note under the Vehicle panel. Pure (no page): ui/tools/live-now.test.js.
//
// `live` is null unless the car's Overview shows its stream (an admin's switch, on with the stream) and a frame came in
// the last 10 minutes, or the stream sends while that switch is off; else { state: live | stopped | hidden,
// last_frame_ms, arrived_ms, age_s, every_ms, every_s } (`hidden`: the stream sends, the Overview does not show it,
// and no value of it is in the Now). The age is worked out from the server's `arrived_ms` and the page's server clock
// (ctx.api.now(), from the server's own time on each answer), so a computer whose clock is off never shows a stream
// that runs as stopped.

import { formatRelative, formatDuration } from '../shared/time.js';

/** A frame this recent (ms) is live, as the server's `live_now_fresh_ms` (engine::LIVE_FRESH_MS: the Stream Deck's
 * window too, so the two screens never disagree; a Rust test checks the two numbers are the same). */
export const LIVE_FRESH_MS = 15_000;

// what the Overview shows when the stream is not: the car's other inputs, in their order on the Now
const OTHER = { tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'local TeslaMate', smo: 'SMO' };

const agoWords = (ms) => {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s} s ago`;
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  return `${Math.round(s / 3600)} h ago`;
};

/** How long ago the newest frame arrived (ms) at the server clock's `nowMs`, or null without one. */
export function liveAge(live, nowMs) {
  if (!live || typeof live !== 'object') return null;
  if (Number.isFinite(live.arrived_ms) && Number.isFinite(nowMs)) return Math.max(0, nowMs - live.arrived_ms);
  return Number.isFinite(live.age_s) ? live.age_s * 1000 : null;
}

/** Whether the car's values are live now: the server says so and the newest frame is still fresh by its clock. */
export function isLive(live, nowMs) {
  const age = liveAge(live, nowMs);
  return live?.state === 'live' && age != null && age <= LIVE_FRESH_MS;
}

/**
 * The pill: { tone: 'live' | 'warm', state, text, age, title, spoken }, or null when the Overview shows no live stream.
 * Live: green "Live · 4 s ago". Stopped (the server said so, or no fresh frame by its clock since): amber "Live stream
 * stopped 1 min ago · showing Tesla API / SMO", naming the car's other inputs from /now `inputs`. `spoken`: what a
 * screen reader is told, one text per state, so it changes only when the stream starts or stops (the pill's text
 * counts each second, and what it says is shown instead changes with the car's inputs).
 */
export function livePill(live, nowMs, inputs) {
  if (!live || typeof live !== 'object') return null;
  if (live.state === 'hidden') return hiddenPill(live, nowMs, inputs);
  const age = liveAge(live, nowMs) ?? 0;
  if (isLive(live, nowMs)) {
    const a = `${Math.round(age / 1000)} s ago`;
    return { tone: 'live', state: 'live', text: `Live · ${a}`, age: a, spoken: 'Live stream on',
      title: `Values from the car's live stream, ${liveRate(live)}; a value it does not carry comes from the logs or another input. Shown, never stored.` };
  }
  const showing = shownInstead(inputs);
  const a = agoWords(age);
  return { tone: 'warm', state: 'stopped', text: `Live stream stopped ${a} · showing ${showing}`, age: a,
    spoken: 'Live stream stopped',
    title: `No frame from the car's live stream for over ${LIVE_FRESH_MS / 1000} s: each value is the newest any input sent, the stream's last ones too, with its own age.` };
}

// what the Overview shows in place of the stream: the car's other inputs from /now `inputs` ("Tesla API / SMO")
function shownInstead(inputs) {
  const others = [...new Set((inputs || []).map((i) => OTHER[i?.kind]).filter(Boolean))];
  return others.length ? others.join(' / ') : 'the stored values';
}

/**
 * The pill of a stream that sends while the car's Overview does not show it (`live.state` `hidden`): neutral, "Live
 * stream not shown here · showing Tesla API / SMO" (what is shown instead, as the stopped pill says), while its newest
 * frame is still fresh by the server's clock (the server sends such a Now again every third of the window while frames
 * come); null after (the stream is not known to send any more: the status says what is shown, as without a stream).
 * The page links it to the car's switch (Settings: Cars, #live-overview) for an admin. None of the stream's values are
 * in such a Now.
 */
export function hiddenPill(live, nowMs, inputs) {
  const age = liveAge(live, nowMs);
  if (live?.state !== 'hidden' || age == null || age > LIVE_FRESH_MS) return null;
  return { tone: 'plain', state: 'hidden', text: `Live stream not shown here · showing ${shownInstead(inputs)}`, age: null, spoken: 'Live stream not shown here',
    title: "The car's live stream is on and sending, but its \"Show on the Overview\" switch is off, so this page shows the stored values. An admin turns it on under Settings: Cars, the car's Live stream." };
}

/**
 * How often the Overview reads /now while its push stream is down (ms; follow()'s pollMs): every LIVE_FRESH_MS while
 * the Now has a live part (the stream's values, or its state, move by the second), else never (null: the Now waits for
 * the stream to open again, which reads it then).
 */
export function livePollMs(live) {
  return live && typeof live === 'object' ? LIVE_FRESH_MS : null;
}

/**
 * An input whose newest data arrived this recently (ms, by the server's clock) and was recorded at most this long
 * before it arrived makes the Now near-live: the logs (or an API's readings) come in quickly.
 */
export const NEAR_LIVE_MS = 60_000;
/** Once near-live, the status holds it this long (ms) before it says not live: uploads a little over a minute apart do
 * not turn it green, grey and green again (each turn told to a screen reader). */
export const NEAR_HOLD_MS = 90_000;
// a value recorded up to this long (ms) after it arrived is still taken as on time (a car's clock a little ahead);
// more and its time is not to be trusted (the car's clock, or TeslaFi's times read in the wrong zone)
const AHEAD_MS = 2_000;
const FUTURE_MS = 60_000;

/**
 * When an input's newest data arrived by the server's clock: its own `received_ms` (SMO's newest log, an API's newest
 * reading); for SMO from an older server that sends none, the Now's `received_ms` (its logs' or an API's, the later).
 */
function arrivedOf(i, n) {
  if (Number.isFinite(i?.received_ms)) return i.received_ms;
  return i?.kind === 'smo' && Number.isFinite(n?.received_ms) ? n.received_ms : null;
}

/**
 * How long (s) the car's logs take to arrive after the car records them: when SMO's newest log arrived (the server's
 * clock) less SMO's newest value's time, else the Now's `delay_s`; null without one, or when the two clocks disagree
 * (a negative delay, the car's clock ahead). The note under the Vehicle panel and its "Newest value" both say this.
 */
export function logLagS(n) {
  const smo = (n?.inputs || []).find((i) => i?.kind === 'smo');
  const at = arrivedOf(smo, null);
  if (Number.isFinite(at) && Number.isFinite(smo?.last_ms)) {
    const lag = at - smo.last_ms;
    return lag >= -AHEAD_MS ? Math.max(0, lag) / 1000 : null;
  }
  return Number.isFinite(n?.delay_s) && n.delay_s >= 0 ? n.delay_s : null;
}

/** How far behind the car the logs are, in words ("11 s", "2 min", from two hours on "3 h 20 min"), from `logLagS`;
 *  null without one. */
export function behindWords(delayS) {
  if (!Number.isFinite(delayS) || delayS < 0) return null;
  const s = Math.round(delayS);
  if (s >= 7200) return formatDuration(s * 1000);
  return s < 120 ? `${s} s` : `${Math.round(s / 60)} min`;
}

/** The sentence about it: how long logs take, or, when the newest one came over an hour after its values (a bridge that
 *  caught up later), only what that one log did: it says nothing of how long a log takes. */
export function lagSentence(delayS) {
  const words = behindWords(delayS) ?? '75 s';
  return delayS > 3600 ? `The newest log came ${words} after the car recorded it` : `Logs arrive about ${words} after the car records them`;
}

// the inputs by name, as the inputs line beside the status names them
const NAME = { smo: 'SMO', smo_live: 'live stream', tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'local TeslaMate' };
const nameOf = (i) => NAME[i?.kind] || i?.label || i?.kind || 'an input';

/**
 * The one status beside the car's name that says whether what the Overview shows is live, in every case:
 * { tone: 'live' | 'warm' | 'plain', state, text, age, title, spoken } (`age`: the part of the text that counts, or null). `n`: the Now; `nowMs`: the server's clock;
 * `opts.prev`: the state shown before (near-live holds a little longer once shown).
 *   - live / stopped: the car's live stream (`n.live`), as livePill; hidden: it sends but this Overview does not
 *     show it (hiddenPill);
 *   - near: no live stream shown, but an input's newest data arrived in the last minute (the server's clock) and was
 *     recorded at most a minute before: "Near-live · SMO logs 11 s behind" (SMO first), else "Near-live · Tesla API
 *     just now";
 *   - not: "Not live · newest value from Tesla API, 4 min ago" (the input whose value is newest);
 *   - asleep: "Not live · car asleep, newest value 2 h ago"; offline (the server's `stale`): "Not live · offline,
 *     newest value 2 h ago";
 *   - none: no value yet.
 * Freshness is judged by the server's times only (when each input's data arrived), never by the car's or TeslaFi's
 * own times of the values: a car whose clock runs ahead never stays green with no log coming. The ages are in the
 * words of the inputs line beside it ("just now", "4 min ago"). `spoken`: one text per state, so a screen reader hears
 * it only when the state changes, never as the ages count.
 */
export function liveStatus(n, nowMs, opts = {}) {
  const pill = livePill(n?.live, nowMs, n?.inputs);
  if (pill) return pill;
  const clock = Number.isFinite(nowMs) ? nowMs : Date.now();
  // (a time ahead of the server's clock is "just now", never "in 5 min")
  const ago = (ms) => formatRelative(Math.min(ms, clock), clock);
  const ins = (n?.inputs || []).filter((i) => i && Number.isFinite(i.last_ms));
  // an input's time far ahead of the server's clock is not to be trusted: never the newest value
  const sane = ins.filter((i) => i.last_ms <= clock + FUTURE_MS);
  const newest = sane.reduce((a, b) => (a && a.last_ms >= b.last_ms ? a : b), null);
  const atMs = newest?.last_ms ?? (Number.isFinite(n?.at_ms) ? Math.min(n.at_ms, clock) : null);
  const noStream = "There is no live stream from the car's CAN Bridge on this Overview (not switched on for the car, or no frame in the last 10 minutes). The top bar's \"Connected\" only says this page is connected to the server.";
  const sources = ins.length ? ` Newest value of each input: ${ins.map((i) => `${nameOf(i)} ${ago(i.last_ms)}`).join(', ')}.` : '';
  if (atMs == null) {
    return { tone: 'plain', state: 'none', text: 'Not live · no data yet', spoken: 'No data yet',
      title: `No value from the car has come in yet. ${noStream}` };
  }
  if (n?.state === 'asleep') {
    return { tone: 'plain', state: 'asleep', spoken: 'Not live, car asleep', text: `Not live · car asleep, newest value ${ago(atMs)}`, age: ago(atMs),
      title: `The car is asleep: the values are the last ones it sent, each with its own age. ${noStream}${sources}` };
  }
  if (n?.stale) {
    return { tone: 'warm', state: 'offline', spoken: 'Not live, car offline', text: `Not live · offline, newest value ${ago(atMs)}`, age: ago(atMs),
      title: `Nothing new has come from the car for a while: the values are the last ones known, each with its own age. ${noStream}${sources}` };
  }
  // near-live: an input whose newest data arrived lately (the server's clock) and was recorded shortly before it came
  const win = opts.prev === 'near' ? NEAR_HOLD_MS : NEAR_LIVE_MS;
  const quick = (i) => {
    const at = arrivedOf(i, n);
    if (!Number.isFinite(at) || clock - at > win) return null;
    const lag = at - i.last_ms;
    return lag >= -AHEAD_MS && lag <= win ? Math.max(0, lag) : null;
  };
  const smo = ins.find((i) => i.kind === 'smo');
  const smoLag = smo ? quick(smo) : null;
  if (smoLag != null) {
    const behind = behindWords(smoLag / 1000);
    return { tone: 'live', state: 'near', spoken: 'Near-live', text: `Near-live · SMO logs ${behind} behind`, age: behind,
      title: `Not a live stream: the values come from the car's SMO logs, which arrive about ${behind} after the car records them, and this page updates by itself as each log comes in. A value from another input shows its own age. ${noStream}${sources}` };
  }
  const api = ins.filter((i) => i.kind !== 'smo' && quick(i) != null)
    .reduce((a, b) => (a && arrivedOf(a, n) >= arrivedOf(b, n) ? a : b), null);
  if (api) {
    return { tone: 'live', state: 'near', spoken: 'Near-live', text: `Near-live · ${nameOf(api)} ${ago(api.last_ms)}`, age: ago(api.last_ms),
      title: `Not a live stream: the newest values were read from ${nameOf(api)} in the last minute, and this page updates by itself as each reading comes in.${smo ? " The car's SMO logs are not coming in quickly now." : ''} Each value shows its own age. ${noStream}${sources}` };
  }
  // not live: the newest value, with its age unless that is under a minute (a time the server's own clock does not
  // bear out: the car's or the service's clock is off). The age is last: as it counts, no word after it moves
  const from = newest ? ` from ${nameOf(newest)}` : '';
  const recent = clock - atMs < NEAR_LIVE_MS;
  return { tone: 'plain', state: 'not', spoken: 'Not live', age: recent ? null : ago(atMs),
    text: recent ? `Not live · newest value${from}` : from ? `Not live · newest value${from}, ${ago(atMs)}` : `Not live · newest value ${ago(atMs)}`,
    title: `${recent ? `The newest value${from} is stamped ${ago(atMs)}, but it did not arrive in the last minute (the car's or the service's clock may be off)` : `The newest value is ${ago(atMs)}`}; each value shows its own age. ${noStream}${sources}` };
}

/** The note under the Vehicle panel while the values are live (instead of how long the logs take), else null. */
export function liveNote(live, nowMs) {
  if (!isLive(live, nowMs)) return null;
  return `Live from the car's stream, ${liveRate(live)}; a value the stream does not carry comes from the logs or another input and shows its own age. `;
}

/**
 * How often the values come while live, in words: "as the values change, up to 4 times a second" (the server's `every_ms`
 * under a second), else "about every 5 s" (an older server's `every_s`).
 */
export function liveRate(live) {
  const ms = Number.isFinite(live?.every_ms) && live.every_ms > 0 ? live.every_ms : null;
  if (ms != null && ms < 1000) return `as the values change, up to ${Math.max(1, Math.round(1000 / ms))} times a second`;
  const s = ms != null ? Math.round(ms / 1000) : Number.isFinite(live?.every_s) && live.every_s > 0 ? live.every_s : 5;
  return `about every ${s} s`;
}

/** Between the Overview's whole draws (once a second), the panels whose values changed are drawn this often (ms)
 * while its values are live: the server sends them up to four times a second. */
export const LIVE_FAST_MS = 250;

// which of the Overview's panels draws which of the Now's fields (top level, as a `now` event's change names them);
// the live panels draw nearly all of them, so they are drawn for any field but these
const PANEL_FIELDS = {
  head: ['state', 'stale', 'since_ms', 'flags', 'off_can'],
  inputs: ['inputs', 'live'],
  banner: ['state', 'stale'],
  healthTest: ['flags'],
  gauge: ['state', 'stale', 'since_ms', 'soc_pct', 'usable_soc_pct', 'range_km', 'ideal_range_km', 'charge', 'speed_kph', 'gear', 'flags',
    'energy_remaining_kwh', 'pack_v', 'pack_a', 'est_range_km', 'est_basis', 'battery_c',
    'off_can', 'tyres_kpa', 'tyres_slots_mapped', 'tyre_low', 'tyre_recommended_kpa', 'tyre_recommended_rear_kpa'],
  place: ['state', 'since_ms', 'here_since_ms', 'location', 'drive', 'charge', 'off_can'],
  marker: ['state', 'location'],
  cold: ['battery_c', 'flags'],
};
const NOT_LIVE_PANELS = new Set(['inputs', 'live', 'at_ms', 'received_ms', 'smo_received_ms', 'delay_s']);

/**
 * The panels to draw for a change of these fields of the Now (the keys of a `now` event's change), drawn between the
 * whole draws while the values are live: a set of head, inputs, banner, healthTest, gauge, place, marker, cold and
 * live (the live panels). What only ages (the times beside the values) waits for the next whole draw.
 */
export function panelsFor(keys) {
  const k = new Set(keys || []);
  const out = new Set(Object.entries(PANEL_FIELDS).filter(([, f]) => f.some((x) => k.has(x))).map(([p]) => p));
  if ([...k].some((x) => !NOT_LIVE_PANELS.has(x))) out.add('live');
  return out;
}

// the times beside the values: a live Now stamps every value the stream carries with its newest frame's time, so a
// change of them alone is not a change of what the panels show
const TIMES = new Set(['at_ms', 'last_ms', 'received_ms', 'smo_received_ms', 'arrived_ms', 'age_s', 'last_frame_ms']);
const sameBut = (a, b) => {
  if (a === b) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) return a.length === b.length && a.every((x, i) => sameBut(x, b[i]));
  const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
  for (const k of keys) if (!TIMES.has(k) && !sameBut(a[k], b[k])) return false;
  return true;
};

/**
 * The fields of a `now` event's change (`delta`, top level) whose values differ from the Now held (`held`, before the
 * change is merged), not only their times: what the panels drawn between the whole draws are chosen by (panelsFor).
 * A change of the times alone shows at the next whole draw. `at_ms` (the Now's newest time) is never one.
 */
export function changedKeys(held, delta) {
  return Object.keys(delta || {}).filter((k) => !TIMES.has(k) && !sameBut(held?.[k], mergedLike(held?.[k], delta[k])));
}
// what merging the change gives a field (car.js's merge: an object that is not a { value, at_ms } pair merges by key)
function mergedLike(before, d) {
  if (d && typeof d === 'object' && !Array.isArray(d) && !('value' in d) && before && typeof before === 'object' && !Array.isArray(before)) {
    const out = { ...before };
    for (const [k, v] of Object.entries(d)) out[k] = mergedLike(before[k], v);
    return out;
  }
  return d;
}

/**
 * Whether the page holds a Now the server said is live while, by the server's clock, no frame came for longer than
 * the fresh window and `graceMs` more: the "stopped" Now that should have followed did not come (the page's stream
 * dropped it, or is down), so the page reads /now again rather than keep the stream's last values.
 */
export function liveOverdue(live, nowMs, graceMs = 5000) {
  if (live?.state !== 'live') return false;
  const age = liveAge(live, nowMs);
  return age != null && age > LIVE_FRESH_MS + graceMs;
}
