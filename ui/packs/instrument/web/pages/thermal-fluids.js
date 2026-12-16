// The two panels under the drawings of the Thermal page: the motors' oil (temperature and flow) and the bottles the car
// watches (coolant, brake, washer). Built once; update(readings) writes only what changed. Colours and places: thermal.css.

import { h, replace } from '../shared/dom.js';
import { setAttr } from '../shared/live.js';
import { DASH, NBSP } from '../shared/units.js';
import { agoEl } from '../core/fmt.js';
import { kv, panel } from '../core/page.js';
import { OLDER_MS, bottleWords, flowRate, oilNote, temperature } from './thermal-math.js';

/** Writes `parts` into `el` when `key`, what they say, is another than the last one. */
const write = (el, key, parts) => { if (el.dataset.says !== key) { el.dataset.says = key; replace(el, parts()); } };
/** A dash, with words for who hears the page. */
export const dash = () => [h('span', { 'aria-hidden': 'true' }, DASH), h('span', { class: 'sr-only' }, 'No reading')];
/** The age of a reading much older than the newest one, or nothing. */
function writeAge(el, r, at, tz) {
  const old = at != null && r.newest - at > OLDER_MS;
  write(el, old ? String(at) : '', () => (old ? agoEl(at, tz) : ''));
}

/** "Motor oil": a column for each motor; `front` false leaves the front one out (a car with one motor). */
export function oilPanel({ front = true } = {}) {
  const motors = [front && ['front', 'Front motor'], ['rear', 'Rear motor']].filter(Boolean)
    .map(([key, name]) => ({ key, name, age: h('span', { class: 'th-age faint' }), temp: h('td', { dataset: { oil: `${key}-temperature` } }), flow: h('td', { dataset: { oil: `${key}-flow` } }) }));
  const note = h('p', { class: 'note th-oil-note', hidden: true });
  const row = (name, cell) => h('tr', null, h('th', { scope: 'row' }, name), motors.map(cell));
  const el = panel({ title: 'Motor oil', cls: 'th-oil' },
    h('table', null,
      h('thead', null, h('tr', null, h('td', null), motors.map((m) => h('th', { scope: 'col' }, m.name, m.age)))),
      h('tbody', null, row('Temperature', (m) => m.temp), row('Flow', (m) => m.flow))),
    note);
  const figure = (cell, p, about = false) => write(cell, `${about}|${p.number}|${p.unit}`, () => (p.number === DASH ? dash() : [about ? h('span', { class: 'th-about' }, `about${NBSP}`) : null, h('span', { class: 'th-fig' }, p.number), h('span', { class: 'unit' }, `${NBSP}${p.unit}`)]));
  return {
    el,
    update(r, tz) {
      for (const m of motors) {
        const c = r.num(`${m.key}_oil_c`);
        figure(m.temp, temperature(c), c != null && r.is(`${m.key}_oil_sure`) !== true);
        figure(m.flow, flowRate(r.num(`${m.key}_oil_flow_lpm`), 1));
        writeAge(m.age, r, r.at(`${m.key}_oil_c`), tz);
      }
      const says = oilNote(r, motors.map((m) => m.key));
      write(note, says, () => says);
      note.hidden = !says;
    },
  };
}

/** "Fluids": each one OK, Low or a dash. */
export function fluidsPanel() {
  const rows = [['Coolant bottle', 'coolant_ok'], ['Brake fluid', 'brake_fluid_ok'], ['Washer fluid', 'washer_fluid_ok']]
    .map(([name, key]) => ({ name, key, out: h('span', { class: 'th-fluid-word', dataset: { fluid: key } }), age: h('span', { class: 'th-age faint' }) }));
  return {
    el: panel({ title: 'Fluids', cls: 'th-fluids' }, kv(rows.map((x) => [x.name, [x.out, x.age]]))),
    update(r, tz) {
      for (const x of rows) {
        const ok = r.is(x.key);
        write(x.out, String(ok), () => (ok == null ? dash() : bottleWords(ok)));
        setAttr(x.out, 'data-state', ok == null ? null : ok ? 'ok' : 'low');
        writeAge(x.age, r, r.at(x.key), tz);
      }
    },
  };
}
