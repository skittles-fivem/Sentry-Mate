// The car's live stream on its Overview (/now `live`, docs/ui-api.md "Live stream of a car's CAN Bridge"): the words
// of the pill on the Now and of the note under the Vehicle panel. Pure (no page): ui/tools/live-now.test.js.
//
// `live` is null unless the car's Overview shows its stream (an admin's switch) and a frame came in the last 10
// minutes; else { state: live | stopped, last_frame_ms, arrived_ms, age_s, every_s }. The age is worked out from the
// server's `arrived_ms` and the page's server clock (ctx.api.now(), from the server's own time on each answer), so a
// computer whose clock is off never shows a stream that runs as stopped.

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
  const every = Number.isFinite(live.every_s) && live.every_s > 0 ? live.every_s : 5;
  if (isLive(live, nowMs)) {
    return { tone: 'live', state: 'live', text: `Live · ${Math.round(age / 1000)} s ago`, spoken: 'Live stream on',
      title: `Values from the car's live stream, about every ${every} s; a value it does not carry comes from the logs or another input. Shown, never stored.` };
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
  const every = Number.isFinite(live.every_s) && live.every_s > 0 ? live.every_s : 5;
  return `Live from the car's stream about every ${every} s; a value the stream does not carry comes from the logs or another input and shows its own age. `;
}
