// The readings of the Thermal page, worked out without a page: what each one says, whether it is current, how the
// octovalve joins the coolant pipes, which valves are open and how fast the fluids move. A reading the car did not
// send stays unknown (null) all the way: a dash, a neutral valve, no flow; never a made-up number.
// Pure: ui/tools/thermal-math.test.js.

import { DASH, NBSP, parts } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';

/** The page follows the car's stream this closely while it is live (ms), and looks this seldom otherwise. */
export const READ_LIVE_MS = 1000;
export const READ_IDLE_MS = 15_000;
/** A live view this old (ms) is not live any more, and a reading this far behind the newest data is not current. */
export const FRESH_MS = 15_000;

/** The names the car's screen gives to how the octovalve joins the pipes. */
export const LOOPS = Object.freeze({ bypass: 'Series Radiator Bypass', series: 'Series', parallel: 'Parallel', ambient: 'Ambient Source' });
/** The octovalve's position (degrees) -> how it joins the pipes. Only positions that are known for certain: any other
 * one is drawn with no joins. A new one is one line here. */
const OCTOVALVE = Object.freeze([[5, 'series'], [65, 'ambient'], [95, 'bypass'], [125, 'parallel']]);
const OCTOVALVE_NEAR = 2;

/** The valves of the refrigerant circuit -> their reading: percent open, or of `sol`, the condenser's shut-off valve,
 * open or not. */
export const VALVES = Object.freeze({ recirc: 'recirc_pct', lcc: 'lcc_pct', sol: 'lcc_solenoid', ccr: 'cabin_right_pct', ccl: 'cabin_left_pct', chill: 'chiller_pct', evap: 'evaporator_pct' });
/** Under this many percent a valve counts as closed. */
export const OPEN_PCT = 1;

/** Coolant: units of the drawing a second for each RPM of its pump. Refrigerant: one speed whenever the compressor
 * runs, whatever its RPM, as on the car's screen. Fans and pump wheels: degrees a second for each RPM. */
const COOLANT_PER_RPM = 0.096, REFRIGERANT_SPEED = 145, WHEEL_PER_RPM = 300 / 3300;

const numberOf = (pair) => (pair && typeof pair.value === 'number' && Number.isFinite(pair.value) ? pair.value : null);
const flagOf = (pair) => (typeof pair?.value === 'boolean' ? pair.value : null);

export function loopOf(deg) {
  if (deg == null) return null;
  return OCTOVALVE.find(([at]) => Math.abs(at - deg) <= OCTOVALVE_NEAR)?.[1] ?? null;
}

/** true open, false closed, null not known; from its percentage, or from a shut-off valve's own true or false. */
export const valveOpen = (v) => (v == null ? null : typeof v === 'boolean' ? v : v >= OPEN_PCT);

/** Whether the car's live view is live: `elapsedMs` is how long ago the answer came in. */
export function isLive(body, elapsedMs = 0) {
  const l = body?.live;
  return l?.state === 'live' && (l.age_ms ?? 0) + Math.max(0, elapsedMs) <= FRESH_MS;
}

/**
 * What the page draws, from the answer of /cars/{car}/thermal (null before there is one):
 *   num(name)  the reading or null           at(name)  its time or null       now(name)  it, only while it is current
 *   flag(name) a reading that is true or false, or null
 *   loop, open { valve: true | false | null }, comp (the compressor runs: true | false | null), mode (words or null)
 *   newest     the time of the newest reading (null: none at all)   live   speed { coolant, powertrain, battery, refrigerant }
 *   spin(name) how fast a wheel with this reading turns (degrees a second; 0 unless it is current)
 */
export function readingsOf(body, elapsedMs = 0) {
  const values = body?.values || {};
  const num = (k) => numberOf(values[k]), flag = (k) => flagOf(values[k]);
  const at = (k) => (values[k]?.value == null ? null : values[k].at_ms ?? null);
  const live = isLive(body, elapsedMs);
  const times = Object.keys(values).map(at).filter((x) => x != null);
  const newest = times.length ? Math.max(...times) : null;
  const current = (k) => live && at(k) != null && at(k) >= (body.at_ms ?? newest) - FRESH_MS;
  const now = (k) => (current(k) ? num(k) : null);
  const comp = flag('compressor_on');
  const open = {};
  for (const [v, k] of Object.entries(VALVES)) open[v] = valveOpen(num(k) ?? flag(k));
  const pump = now('powertrain_pump_rpm'), battery = now('battery_pump_rpm');
  return {
    num, flag, at, now, live, newest, open, comp,
    loop: loopOf(num('octovalve_deg')),
    mode: modeWords(values.heat_pump_mode?.value),
    speed: {
      // (the loop the powertrain's pump drives, in series both: the battery's pump alone moves it too; and the loop
      // that only the battery's pump drives)
      coolant: (pump || battery || 0) * COOLANT_PER_RPM,
      powertrain: (pump || 0) * COOLANT_PER_RPM,
      battery: (battery || 0) * COOLANT_PER_RPM,
      refrigerant: comp && current('compressor_on') ? REFRIGERANT_SPEED : 0,
    },
    spin: (k) => (now(k) || 0) * WHEEL_PER_RPM,
  };
}

/** The heat pump's mode in words ('cabin_heat' -> 'Cabin heat'), or null. */
export function modeWords(mode) {
  if (typeof mode !== 'string' || !mode.trim()) return null;
  const s = mode.trim().replace('cabin_battery', 'cabin_and_battery').replace(/_/g, ' ');
  return s[0].toUpperCase() + s.slice(1);
}

/* ---- words and units: { number, unit }, the dash and no unit when there is no reading */
const NONE = Object.freeze({ number: DASH, unit: '' });
const whole = (v) => formatNumber(v, { maximumFractionDigits: 0, useGrouping: false, signDisplay: 'negative' });
const of = (v, kind, opts) => { if (v == null) return NONE; const p = parts(v, kind, opts); return { number: p.number, unit: p.unit }; };

/** A temperature in the person's unit, whole as on the car's screen. */
export const temperature = (c) => of(c, 'temperature', { digits: 0 });
/** A pressure in the page's own unit (psi or bar). */
export const pressure = (kpa, unit, digits = 0) => of(kpa, 'pressure', { units: { pressure: unit }, digits });
export const rpm = (v) => (v == null ? NONE : { number: whole(v), unit: 'RPM' });
export const flowRate = (v, digits = 0) => (v == null ? NONE : { number: formatNumber(v, { minimumFractionDigits: digits, maximumFractionDigits: digits }), unit: 'LPM' });
/** The two pieces as one text, a temperature's unit close up as on the car's screen. */
export const joined = (p, sep = '') => (p.unit ? p.number + sep + p.unit : p.number);
/** The octovalve in words: its name, its position when that has no name yet, or the dash. */
export function octovalveWords(deg) {
  if (deg == null) return DASH;
  const loop = loopOf(deg);
  return loop ? LOOPS[loop] : `Unknown position (${whole(deg)}°)`;
}
/** A valve in words. */
export function valveWords(pct) {
  if (pct == null) return DASH;
  return valveOpen(pct) ? `${whole(pct)} % open` : 'Closed';
}
/** A shut-off valve in words. */
export const shutOffWords = (open) => (open == null ? DASH : open ? 'Open' : 'Closed');
/** The compressor in words: its speed while it runs. */
export function compressorWords(r) {
  if (r.comp == null) return DASH;
  const speed = r.num('compressor_rpm');
  return !r.comp ? 'Off' : speed == null ? 'Running' : joined(rpm(speed), NBSP);
}
/** The page's pressure unit from the person's preference: psi unless they chose bar. */
export const pressureUnit = (prefs) => (prefs?.thermal_pressure === 'bar' ? 'bar' : 'psi');
/** The screens the page can show, and the one an address asks for. */
export const SCREENS = Object.freeze(['coolant', 'refrigerant', 'both']);
export const screenOf = (query) => (SCREENS.includes(query?.screen) ? query.screen : 'coolant');
