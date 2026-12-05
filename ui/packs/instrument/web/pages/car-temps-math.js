// The figures of the Overview's Temperatures card that only the car's CAN bus gives (pages/car.js): each drive unit's
// stator, rotor magnet and inverter, and the charge port's three pins; and the climate set points as the car shows
// them. Plain functions on the car's Now (`GET cars/{car}/now`: values `{ value, at_ms }`, temperatures in °C, powers
// in kW); nothing is converted to the person's units here, and nothing is invented: a reading the car never sent (or
// sent too long ago for the server to give it as current) is not in the answer, so the card leaves its row out.

const val = (p) => (p != null && typeof p === 'object' && 'value' in p ? p.value : p ?? null);
const num = (p) => { const v = val(p); return typeof v === 'number' && Number.isFinite(v) ? v : null; };

/**
 * A climate set point as the car shows it: 15 °C is "LO" and 28 °C is "HI" (the ends of what the car sends), a text
 * (the API's older "LO" and "HI") as it is, a number between them is itself. `{ text }` or `{ value }`; null for none.
 */
export function setpointOf(pair) {
  const v = val(pair);
  if (typeof v === 'string') return v ? { text: v } : null;
  if (typeof v !== 'number' || !Number.isFinite(v)) return null;
  return v <= 15 ? { text: 'LO' } : v >= 28 ? { text: 'HI' } : { value: v };
}

/**
 * The drive units the car sent a stator temperature of, the front one first: `[{ key, label, pair, stator, magnet,
 * inverter, kw }]`, `pair` the stator's `{ value, at_ms }` (the row's age goes by it), `magnet` and `inverter` numbers
 * or null where the car sent none, `kw` the unit's power through `live(pair)` (the Overview's rule for a figure shown
 * only while driving: null otherwise). A unit with no stator reading is left out, whatever else it sent (a legacy
 * Model S/X has its one rear motor).
 */
export function driveUnits(n, live = () => null) {
  const now = n || {};
  return [['front', 'Front motor', now.front_motor_c, now.front_magnet_c, now.front_inverter_c, now.front_motor_kw],
    ['rear', 'Rear motor', now.rear_motor_c, now.rear_magnet_c, now.rear_inverter_c, now.rear_motor_kw]]
    .filter(([, , stator]) => num(stator) != null)
    .map(([key, label, stator, magnet, inverter, kw]) => ({ key, label, pair: stator, stator: num(stator), magnet: num(magnet), inverter: num(inverter), kw: num(live(kw)) }));
}

/**
 * The charge port's pins the car sent (while it charges or its door is open): `{ values, hottest, pair }`, `values`
 * the pins' temperatures in pin order (those sent), `hottest` the highest and `pair` its `{ value, at_ms }` (the row's
 * age goes by it); null when the car sent none.
 */
export function chargePins(n) {
  const pairs = [n?.charge_pin1_c, n?.charge_pin2_c, n?.charge_pin3_c].filter((p) => num(p) != null);
  if (!pairs.length) return null;
  const top = pairs.reduce((m, p) => (num(p) > num(m) ? p : m));
  return { values: pairs.map(num), hottest: num(top), pair: top };
}
