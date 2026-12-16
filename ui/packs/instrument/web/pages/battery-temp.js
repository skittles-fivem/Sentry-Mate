// The battery's temperature on the car overview: the range its bar shows, and when the cold-battery snowflake is
// shown. Plain functions on plain values (no page, no units: everything is °C and epoch ms), so the rules can be
// tested on their own and the thresholds tuned in one place from the owner's own logs.

// The Temperatures card's bar: always 0 to 65 °C (32 to 149 °F), so the pack's whole life fits on it: the cold
// range (below the snowflake's COLD.on_c) in blue, the everyday normal range, and the Supercharging band. Tesla
// publishes no figure; owners' logs (Scan My Tesla, TMC) show nickel packs preconditioned to about 46-48 °C (LFP to
// about 42 °C) and peaking at 55-58 °C late in a V3 session, so the band is 40 to 60 °C and the bar ends a little above
// it. While the pack is warmed for Supercharging or fast charging that band is the normal one and only above 60 °C is
// it marked high; otherwise above 40 °C is. A reading above the bar's end stretches the bar (never clipped).
export const BATTERY_RANGE = {
  normal: { max: 65, band: [15, 35], high: 40 },
  hot: { max: 65, band: [40, 60], high: 60 },
};
/** The Supercharging band shown on the battery's bar at all times (°C). */
export const SUPERCHARGE_BAND = [40, 60];

/**
 * The battery bar's range now: { max, band: [lo, hi], high, reason } (°C). hot: DC charging (`dc`), or
 * preconditioning (`preconditioning`) with the pack already above 40 °C; reason is null otherwise. A reading above max stretches max up to
 * the next multiple of 5 °C.
 */
export function batteryRange({ preconditioning = false, dc = false, batteryC = null } = {}) {
  // the car's preconditioning flag is also on while it warms a cold pack (and, from the Tesla API, while it
  // preconditions the cabin): it is the Supercharger's warming only once the pack is above its everyday band
  const warmed = preconditioning && typeof batteryC === 'number' && batteryC > BATTERY_RANGE.normal.high;
  const hot = !!(warmed || dc);
  const r = hot ? BATTERY_RANGE.hot : BATTERY_RANGE.normal;
  let max = r.max;
  if (typeof batteryC === 'number' && Number.isFinite(batteryC) && batteryC > max) max = Math.ceil(batteryC / 5) * 5;
  return { max, band: r.band.slice(), high: r.high, reason: !hot ? null : dc ? 'fast charging' : 'preconditioning for Supercharging' };
}

/** The reading is above its normal range (never while it is inside the warmed pack's band). */
export const batteryHigh = (batteryC, range) => typeof batteryC === 'number' && batteryC > range.high;

// The snowflake: the car shows one while part of the pack's energy is locked by the cold. No signal the server
// reads says so yet, so it is estimated from the pack's temperature, with a gap between on and off so it does not
// flicker: on below COLD.on_c, off again above COLD.off_c. A car that says its range is reduced by the cold
// (`reduced_range`) turns it on as well.
// (seen on one car: taken away at 52 °F as the pack warmed, and not yet shown at 48.2 °F, 9 °C, as it cooled; the exact
// temperature it comes at is not known)
export const COLD = { on_c: 8, off_c: 11 };
// a cold spell is read from the battery's lowest temperature in 15-minute buckets (the server aligns them to UTC,
// so every device finds the same start) over the last 10 days
export const COLD_BUCKET_MS = 900_000;
export const COLD_LOOKBACK_MS = 10 * 86_400_000;

/**
 * The cold spell now, from the battery's lowest temperature per bucket (t_ms, mins: parallel lists, oldest first,
 * nulls skipped) and the reading now: { cold, startMs, estimated }. startMs is the start of the bucket the spell
 * began in (null while it is not cold, or while it is cold only by `reducedRange`); a spell that began before the
 * first bucket starts there.
 */
export function coldSpell({ tMs = [], mins = [], nowC = null, nowMs = null, reducedRange = null } = {}) {
  let cold = false, startMs = null;
  const step = (t, v) => {
    if (typeof v !== 'number' || !Number.isFinite(v)) return;
    if (!cold && v < COLD.on_c) { cold = true; startMs = t; } else if (cold && v > COLD.off_c) { cold = false; startMs = null; }
  };
  for (let i = 0; i < tMs.length; i++) step(tMs[i], mins[i]);
  if (nowMs != null) step(Math.floor(nowMs / COLD_BUCKET_MS) * COLD_BUCKET_MS, nowC);
  if (!cold && reducedRange === true) return { cold: true, startMs: null, estimated: false };
  return { cold, startMs: cold ? startMs : null, estimated: reducedRange !== true };
}

/** FNV-1a, 32 bits: a small hash that is the same in every browser. */
export function hash32(text) {
  let x = 0x811c9dc5;
  for (const ch of String(text)) {
    x ^= ch.codePointAt(0);
    x = Math.imul(x, 0x01000193) >>> 0;
  }
  return x >>> 0;
}

/**
 * The snowflake of a cold spell: 'c' (the eight-arm one) for about one spell in a hundred (a hash of the car and the
 * spell's start), else 'a' and 'd' by turns: the parity of the spell's start in buckets, so the next spell, which
 * starts in another bucket, is as likely as not the other one, and one spell keeps its own on every refresh and
 * device. No start known (cold only by the car's word): 'a'.
 */
export function snowVariant(carId, startMs) {
  if (startMs == null) return 'a';
  if (hash32(`${carId}:${startMs}`) % 100 === 0) return 'c';
  return Math.floor(startMs / COLD_BUCKET_MS) % 2 === 0 ? 'a' : 'd';
}
