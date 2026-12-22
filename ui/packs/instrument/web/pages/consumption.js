// When a drive has no consumption of its own to show, said alike on every page that lists or shows drives: the server
// gives none (`wh_per_km`, `efficiency_pct` null) under 0.5 km, where the counter's steps make it noise (docs/ui-api.md).
import { format } from '../shared/units.js';

/** The shortest drive (km) with a consumption of its own, as on the server. */
export const CONSUMPTION_MIN_KM = 0.5;

/** Whether a drive is too short for a consumption of its own (false when its distance is not known). */
export const tooShort = (d) => d?.distance_km != null && d.distance_km < CONSUMPTION_MIN_KM;

/** Why a drive shows no consumption or efficiency, in words for a title. */
export const noConsumptionWhy = (d) => (tooShort(d) ? `Too short to be reliable: under ${format(CONSUMPTION_MIN_KM, 'distance')}`
  : d?.energy_kwh == null ? 'The energy of this drive is not known' : 'Not known for this drive');
