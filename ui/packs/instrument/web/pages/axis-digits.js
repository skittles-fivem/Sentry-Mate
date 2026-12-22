// The decimals an axis' labels need: those of its own step, so two lines never carry the same rounded number (a small
// range has steps of 0.5 or 0.25). uPlot hands the step to an axis' values() as its fifth argument.

/** Decimals (at most 3) that write every multiple of `step` exactly; never fewer than `least`. */
export function stepDigits(step, least = 0) {
  if (!(step > 0)) return least;
  let d = 0;
  while (d < 3 && Math.abs(step * 10 ** d - Math.round(step * 10 ** d)) > 1e-6) d++;
  return Math.max(d, least);
}
