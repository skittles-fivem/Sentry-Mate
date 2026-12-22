// The Overview's pack voltage and current and its 12 V battery (pages/car.js, the Battery panel): the battery
// management system's own readings on the CAN bus, which the car sends to 0.01 V and 0.1 A and the server's Now keeps to one decimal
// (`pack_v`, `pack_a`; no API input gives them). Shown with that decimal, as the 12 V battery is: "397.4 V", "12.3 A".
// The charging page's line volts and amps and the charts keep the units' whole numbers. Pure: ui/tools/pack-now.test.js.

import { format } from '../shared/units.js';

/** The decimals the pack's voltage and current are shown with. */
export const PACK_DIGITS = 1;

/** The pack's voltage in words: "397.4 V"; "—" without a reading. */
export const packVolts = (v) => format(v, 'voltage', { digits: PACK_DIGITS });

/** The size of the pack's current in words, whichever way it flows: "12.3 A"; "—" without a reading. */
export const packAmps = (a) => format(Number.isFinite(a) ? Math.abs(a) : a, 'current', { digits: PACK_DIGITS });

// The 12 V (low-voltage) battery, in the Battery panel beside the pack and in the Car status row alike: its voltage
// to 0.1 V and its state by its own current (`lv_battery_a`, positive charging it), as Sentry Six Manager words it.

/** The 12 V battery's voltage in words: "15.7 V"; "—" without a reading. */
export const lvVolts = (v) => format(v, 'voltage', { digits: PACK_DIGITS });

/** The voltage of one of its cells, or how far they are apart: "3.94 V"; "—" without a reading. */
export const lvCell = (v) => format(v, 'voltage', { digits: 2 });

/** The DC-DC converter feeds the 12 V system from this output (A) on. */
const DCDC_ON_A = 1;

/** The 12 V battery's state by its own current (A, positive charging it): charging or discharging, and with next to
 * none, what holds it: the car, while its DC-DC converter gives current (`dcdcA`, A), or nothing (resting); null
 * without a current. */
export function lvState(a, dcdcA = null) {
  if (!Number.isFinite(a)) return null;
  if (Math.abs(a) >= 0.2) return a > 0 ? 'charging' : 'discharging';
  return Number.isFinite(dcdcA) && dcdcA >= DCDC_ON_A ? 'kept charged by the car' : 'resting';
}

/** The 12 V battery in words: "15.7 V · resting" (the state left out without a current); null without a voltage. */
export function lvWords(v, a, dcdcA = null) {
  if (!Number.isFinite(v)) return null;
  const s = lvState(a, dcdcA);
  return s ? `${lvVolts(v)} · ${s}` : lvVolts(v);
}
