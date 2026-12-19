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

/** How much older than the newest value of the car's CAN bus a value shown only while driving may be (the set speed, the
 * speed limit, the drive units' power), ms: as LIVE_MS of the Stream Deck's stats
 * (crates/web/src/resources/stream_deck/stats.rs). */
export const LIVE_MS = 5000;

/**
 * The rule for a figure shown only while driving: `(pair) => its value`, or null while the car does not drive or the
 * car stopped sending it (the Now keeps the last one, which is not now's). Measured against the newest value of the
 * car's CAN bus, its logs' (`inputs` kind `smo`) or its live stream's (`smo_live`), whichever is newer: with the stream
 * on, a set speed of the last log is old though the logs have nothing newer yet. Not against the Now's newest sample,
 * which an API input moves on every few seconds while the logs come about once a minute.
 */
export function whileDriving(n) {
  const driving = n?.state === 'driving' || !!n?.driving;
  const ends = (n?.inputs || []).filter((i) => i?.kind === 'smo' || i?.kind === 'smo_live').map((i) => i.last_ms).filter(Number.isFinite);
  const newest = ends.length ? Math.max(...ends) : null;
  return (pair) => (driving && newest != null && pair?.at_ms != null && newest - pair.at_ms <= LIVE_MS ? val(pair) : null);
}

/**
 * The % the charge's figures (still to add, time to full, done at) are worked out to: the server's `target_pct` (100 in
 * a battery health test's charge, or past the limit), else the limit set on the car; null when neither is known.
 */
export function chargeTarget(charge) {
  return charge?.target_pct ?? num(charge?.limit_pct);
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
