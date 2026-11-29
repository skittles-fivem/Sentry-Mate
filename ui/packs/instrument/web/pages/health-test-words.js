// The words of Tesla's Service mode battery health test, shared by Battery (its card) and the car overview (its banner).

import { format } from '../shared/units.js';
import { formatTime } from '../shared/time.js';
import { val } from '../core/fmt.js';

export const PHASE = { discharge: 'Discharging', charge: 'Charging to 100 %', done: 'Done', aborted: 'Aborted' };
export const ABORT = {
  unplugged: 'the car was unplugged',
  driven: 'the car was driven',
  dc_charge: 'a DC charge began',
  load_stopped: 'the load stopped before the pack was low',
  no_charge_after_floor: 'no charge followed the discharge',
  charge_stopped_below_full: 'the charge stopped below 100 %',
};
/** What a test's outcome says in a list: Ongoing, Done, or why it was aborted. */
export const outcomeWords = (t) => (t.outcome === 'ongoing' ? 'Ongoing' : t.outcome === 'aborted' ? `Aborted: ${ABORT[t.abort_reason] || 'it did not run through'}` : 'Done');

/** The words of the banner of the car overview, from flags.battery_health_test: { lead, text } or null. */
export function bannerWords(flag, tz) {
  const v = val(flag);
  if (!v) return null;
  const silent = v.can_silent_since_ms;
  const lead = v.phase === 'charge' ? 'Battery health test: charging to 100 %.' : 'Battery health test: discharging.';
  if (silent != null) {
    return { lead, text: `The CAN Bridge has had no power since ${formatTime(silent, tz)} (likely the car cut accessory power at low charge), so only the Tesla API reports now${v.phase === 'discharge' ? '; the car is still using its heaters on purpose' : ''}.` };
  }
  if (v.phase === 'charge') return { lead, text: 'The car charges on AC after draining its pack on purpose; the Service mode shows the result when it is done.' };
  return { lead, text: `The car is using ${v.load_kw != null ? `about ${format(v.load_kw, 'power')}` : 'power'} on purpose, with its heaters, to drain the pack.` };
}
