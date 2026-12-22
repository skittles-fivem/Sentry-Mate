// The usual time of day of things that happen about once a day (when charging starts at a place, on the Overview).
// Plain functions on minutes of the day (0 to 1439); nothing of the page is needed.

const DAY_MIN = 1440;

/**
 * The middle one of some times of day, in minutes since midnight, or null for none. The day is a circle: the times
 * are put in order from after the longest stretch with none, so 23:58 and 00:02 are neighbours, not the day's ends.
 */
export function usualMinute(mins) {
  const s = [...mins].sort((a, b) => a - b);
  if (!s.length) return null;
  // (the stretch over midnight first: when no other is longer, the day's own order is right)
  let first = 0, longest = s[0] + DAY_MIN - s[s.length - 1];
  for (let i = 1; i < s.length; i++) if (s[i] - s[i - 1] > longest) { longest = s[i] - s[i - 1]; first = i; }
  const around = [...s.slice(first), ...s.slice(0, first).map((m) => m + DAY_MIN)];
  return around[Math.floor(around.length / 2)] % DAY_MIN;
}
