// The Wall Connector's figures on the pages of a car: a small block inside the car Overview's "Charging now" card (the
// connector's own amps, volts, phases and the energy it gave the session), and a panel on a charge's page (energy from
// the wall, charging efficiency, losses and the cost of those kWh). Both name their source, "Data from the Wall
// Connector", and are left out (null) when the server sends none: `now.wall_connector` is null unless the car charges at
// a connector now, a charge's `wall_connector` is null unless a connector session overlaps it.
//
// Self-contained: car.js and charge.js each add one call. The words are in shared/wallconnector.js.

import { h } from '../shared/dom.js';
import { format, formatMoney } from '../shared/units.js';
import { icon } from '../core/icons.js';
import { panel, metric, kv } from '../core/page.js';
import { wcPercent, WC_SOURCE } from '../shared/wallconnector.js';

/**
 * How often the block is read while the car is plugged in: as the connector itself is (5 s). Without one, once a minute,
 * but every 10 s in the first three minutes after the car was plugged in or began to charge (`sinceMs`): an idle
 * connector is asked once a minute, so the server has its block only some time after.
 */
export const wallReadMs = (wc, sinceMs = Infinity) => (wc ? 5000 : sinceMs < 180_000 ? 10_000 : 60_000);

/** Whether a block's reading is too old to be shown as now (the server gives none older than two minutes). */
export const wallOld = (wc, nowMs) => !!wc && Number.isFinite(wc.at_ms) && nowMs - wc.at_ms > 150_000;

/** The block for the Charging now card (null when no connector shows this charge). */
export function wallNowBlock(wc) {
  if (!wc) return null;
  const phases = wc.phases;
  return h('div', { class: 'wc-live', dataset: { source: 'wall_connector' }, 'aria-label': `At the Wall Connector ${wc.name}` },
    h('p', { class: 'wc-live-head' }, icon('plug', 'ico--sm'), h('b', null, wc.name || 'Wall Connector'), h('span', { class: 'faint' }, wc.source || WC_SOURCE)),
    h('div', { class: 'wc-live-grid charge-grid' },
      metric('Amps at the wall', wc.current_a, 'current', { size: 'sm', why: 'No reading', explain: phases ? `${phases} ${phases === 1 ? 'phase' : 'phases'}` : null }),
      metric('Volts at the wall', wc.voltage_v, 'voltage', { size: 'sm', why: 'No reading' }),
      metric('Power from the wall', wc.power_kw, 'power', { size: 'sm', why: 'No reading' }),
      metric('Added from the wall', wc.session_energy_kwh, 'energy', { size: 'sm', why: 'No reading', explain: 'the energy the supply gave this charge so far' }),
      wc.handle_temp_c != null ? metric('Handle', wc.handle_temp_c, 'temperature', { size: 'sm' }) : null));
}

/** The panel for a charge's page (null without wall figures). `c` is the charge (its pack energy, for the words). */
export function wallChargePanel(w, c = {}) {
  if (!w) return null;
  const pct = wcPercent(w.efficiency);
  const bad = pct != null && pct > 100;
  const per = w.cost != null && w.energy_kwh ? w.cost / w.energy_kwh : null;
  return panel({ title: 'From the wall', icon: 'plug', cls: 'wc-charge', side: h('span', { class: 'faint' }, w.source || WC_SOURCE) },
    h('div', { class: 'wc-charge-grid' },
      metric('Energy from the wall', w.energy_kwh, 'energy', { why: 'Not known', explain: `${w.name || 'The Wall Connector'}${w.in_progress ? ', so far' : ''}${w.energy_source === 'summed' ? ', summed from its readings' : ''}` }),
      metric('Charging efficiency', pct, 'percent', { digits: 1, why: 'Needs the energy added to the pack', explain: pct == null ? null : `pack energy in ÷ wall energy${bad ? '; above 100 % means a bad reading' : ''}` }),
      metric('Lost on the way', w.losses_kwh, 'energy', { why: 'Needs the energy added to the pack', explain: 'heat in the car\'s charger and the wiring' }),
      metric('Cost of the wall energy', w.cost == null ? null : formatMoney(w.cost, w.currency), null, { why: 'The place has no price', explain: per != null ? `${formatMoney(per, w.currency, { digits: 3 })} per kWh drawn` : null })),
    kv([
      ['Energy into the pack', c.energy_added_kwh != null ? format(c.energy_added_kwh, 'energy') : '—', { icon: 'battery' }],
      ['Current', w.current_peak_a != null ? `up to ${format(w.current_peak_a, 'current')}${w.current_avg_a != null ? `, ${format(w.current_avg_a, 'current')} on average` : ''}` : '—', { icon: 'bolt' }],
      ['Voltage', w.voltage_avg_v != null ? `${format(w.voltage_avg_v, 'voltage')}${w.phases ? `, ${w.phases} ${w.phases === 1 ? 'phase' : 'phases'}` : ''}` : '—', { icon: 'pulse' }],
      ['Hottest', w.handle_temp_max_c != null ? `handle ${format(w.handle_temp_max_c, 'temperature')}${w.pcba_temp_max_c != null ? `, electronics ${format(w.pcba_temp_max_c, 'temperature')}` : ''}` : '—', { icon: 'thermo' }],
    ]),
    h('p', { class: 'note' }, 'The Wall Connector counts what the supply gave the car; the car counts what went into its pack. The difference is the car\'s charger and cable losses. This charge\'s own cost above is unchanged: a cost entered by hand or from the place\'s price stays.'));
}
