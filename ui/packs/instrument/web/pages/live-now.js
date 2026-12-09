// The car's live stream on its Overview (/now `live`, docs/ui-api.md "Live stream of a car's CAN Bridge"): the words
// of the pill on the Now and of the note under the Vehicle panel. Pure (no page): ui/tools/live-now.test.js.
//
// `live` is null unless the car's Overview shows its stream (an admin's switch) and a frame came in the last 10
// minutes; else { state: live | stopped, last_frame_ms, arrived_ms, age_s, every_ms, every_s }. The age is worked out
// from the server's `arrived_ms` and the page's server clock (ctx.api.now(), from the server's own time on each
// answer), so a computer whose clock is off never shows a stream that runs as stopped.

/** A frame this recent (ms) is live, as the server's `live_now_fresh_ms`. */
export const LIVE_FRESH_MS = 10_000;

// what the Overview shows when the stream is not: the car's other inputs, in their order on the Now
const OTHER = { tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'local TeslaMate', smo: 'logs' };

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
 * The pill: { tone: 'live' | 'warm', state, text, title, spoken }, or null when the Overview shows no live stream.
 * Live: green "Live · 4 s ago". Stopped (the server said so, or no fresh frame by its clock since): amber "Live stream
 * stopped 1 min ago · showing Tesla API / logs", naming the car's other inputs from /now `inputs`. `spoken`: what a
 * screen reader is told, one text per state, so it changes only when the stream starts or stops (the pill's text
 * counts each second, and what it says is shown instead changes with the car's inputs).
 */
export function livePill(live, nowMs, inputs) {
  if (!live || typeof live !== 'object') return null;
  const age = liveAge(live, nowMs) ?? 0;
  if (isLive(live, nowMs)) {
    return { tone: 'live', state: 'live', text: `Live · ${Math.round(age / 1000)} s ago`, spoken: 'Live stream on',
      title: `Values from the car's live stream, ${liveRate(live)}; a value it does not carry comes from the logs or another input. Shown, never stored.` };
  }
  const others = [...new Set((inputs || []).map((i) => OTHER[i?.kind]).filter(Boolean))];
  const showing = others.length ? others.join(' / ') : 'the stored values';
  return { tone: 'warm', state: 'stopped', text: `Live stream stopped ${agoWords(age)} · showing ${showing}`,
    spoken: 'Live stream stopped',
    title: `No frame from the car's live stream for over ${LIVE_FRESH_MS / 1000} s: each value comes from the next input again, with its own age.` };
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
  head: ['state', 'stale', 'since_ms'],
  inputs: ['inputs', 'live'],
  banner: ['state', 'stale'],
  healthTest: ['flags'],
  gauge: ['state', 'stale', 'since_ms', 'soc_pct', 'range_km', 'ideal_range_km', 'charge', 'speed_kph', 'gear', 'flags',
    'energy_remaining_kwh', 'pack_v', 'pack_a', 'est_range_km', 'est_basis'],
  place: ['state', 'since_ms', 'location', 'drive', 'charge'],
  marker: ['state', 'location'],
  cold: ['battery_c', 'flags'],
};
const NOT_LIVE_PANELS = new Set(['inputs', 'live', 'at_ms', 'received_ms', 'delay_s']);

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
const TIMES = new Set(['at_ms', 'last_ms', 'received_ms', 'arrived_ms', 'age_s', 'last_frame_ms']);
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
