// The Overview's Vehicle view: a top-down drawing of the car with what the car says of each part beside it (the tyres,
// the motors, the battery, the charge port, the cabin, the coolant), each coloured cold, normal, warm or hot, and a
// list of the same readings under it. The battery's bricks are drawn in the drawing as the real layout of the pack the
// brick count picks (the same layout, numbering and colours as the Battery page's Pack card: `packLayout`, the car's
// choice of numbering from pack-orient.js, `brickTones`). A part the car never sent a reading of is not shown, and
// nothing is ever a bare dash or "No reading". A value older than 10 minutes against the car's newest says its age and
// its part is dimmed; the pack is dimmed as last known when the car is asleep or sent no brick for 5 minutes.
// The figures (the parts, their bands, the list, the pack) are in car-vehicle-math.js; this draws them. Called by
// car.js's paintLive() on every live draw, so nothing here keeps state or listens to anything.
// Brakes: the car sends no brake temperature (0x3FE is blanked in override.dbc), so none is shown; the legend says so.
// The tyre temperatures are drawn only as far as the car sends them (their place in 0x219 is not yet confirmed on current firmware).

import { h, svg, quantity } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { parts as unitParts, format } from '../shared/units.js';
import { icon } from '../core/icons.js';
import { panel, panelLink } from '../core/page.js';
import { agoEl } from '../core/fmt.js';
import { snowVariant } from './battery-temp.js';
import { packFresh } from './battery-pack-math.js';
import { loadOrient } from './pack-orient.js';
import { pins, listGroups, packView, ringRect, outlineWidth, withUnits, BAND_WORDS } from './car-vehicle-math.js';
import { pictureLayer, drawnMirrors, drawnBody } from './car-picture.js';
import { paintOf } from './car-paint.js';

const PART = { fl: 'tyre-fl', fr: 'tyre-fr', rl: 'tyre-rl', rr: 'tyre-rr', fm: 'front-motor', rm: 'rear-motor', bat: 'battery', port: 'charge-port', cab: 'cabin', cool: 'coolant' };
const MOTORS = new Set(['fm', 'rm']);
const COVER_TYRE = 'summary.flag.tire_pressure_warning';
const COVER_ROW = {
  outside: ['summary.stat.outside_temp', 'overview.stat.outside_temp'],
  cabin: ['summary.stat.inside_temp', 'overview.stat.inside_temp'],
};
const UNSENT_WORD = { cabin: 'cabin', outside: 'outside' };
const v4 = (v) => v.toFixed(4);

// an item of a line as text: "stator 58", "pins 24 / 23 / 25 °C", "coolest 29.5 °C (sensor 3)", "2.90 bar", "LO"
function itemText(it) {
  if (it.text != null) return it.text;
  let last = null;
  const values = it.values.map((x) => {
    if (typeof x !== 'number') return String(x);
    last = unitParts(x, it.kind, { digits: it.digits });
    return last.number;
  });
  const unit = it.unit && last ? `${last.sep ?? ' '}${last.unit}` : '';
  return [it.label, values.join(' / ') + unit, it.note].filter(Boolean).join(' ');
}
const lineText = (items) => withUnits(items).map(itemText).join(' · ');

/**
 * The panel for the car's Now `n`. `o`: `car`, `cid`, `tz`, `newest` (the Now's newest time), `aged(pair, content, newest)`
 * and `live(pair)` of the Overview, `cold` (its cold battery spell) and `br` (the battery's range now), `link(page)`,
 * `nowMs` (the page's clock), `tyre` (shared/tyres.js tyreView of the Now), `tyreTitle` (its note on tyres whose
 * wheels are not known), `climateLine` (the set points line, an element or null), `picture` (the car's own picture
 * once it has loaded, car-picture.js's pictureFor: null while it loads, when it failed and when the car has none),
 * `pictureState` (`none`, `loading`, `ready` or `failed`) and `paint` (car-paint.js's paintOf of the car, worked out here when not given).
 */
export function vehicleView(n, o) {
  const { car, cid, tz, newest, aged, live, cold, br, link, nowMs, tyre, tyreTitle, climateLine, picture = null, pictureState = 'none' } = o;
  const paint = o.paint || paintOf(car);
  const pn = pins(n, { br, live, newest, tyre });
  const byKey = Object.fromEntries(pn.all.map((p) => [p.key, p]));
  const pack = packView(n, o.orient || loadOrient(cid));
  const fresh = pack ? packFresh(n, nowMs) : false;

  /* ---------- a part beside the drawing */
  const pinEl = (p) => {
    const word = p.band ? BAND_WORDS[p.band] : null;
    const swatchTitle = word ? (MOTORS.has(p.key) ? `${word}: by the hottest of its stator, magnet and inverter` : word) : null;
    const battery = p.key === 'bat';
    // the snowflake while the battery is cold (only beside its temperature: never on the gauge)
    const snow = battery && cold?.cold ? h('span', { class: `temp-snow temp-snow--${snowVariant(cid, cold.startMs)}`, role: 'img',
      title: cold.estimated ? 'Battery cold (estimated from its temperature): some energy and regen are limited until it warms' : 'Battery cold: some energy and regen are limited until it warms',
      'aria-label': cold.estimated ? 'Battery cold (estimated)' : 'Battery cold' }, icon(`snow-${snowVariant(cid, cold.startMs)}`, 'ico--sm')) : null;
    const main = quantity(p.main, p.kind, { digits: p.digits });
    const el = h('div', { class: ['veh-pin', `veh-pin--${p.side === 'left' ? 'l' : 'r'}`, p.old && 'is-old', p.high && 'is-high', p.low && 'is-low'],
      dataset: { part: PART[p.key], band: p.band || 'none' } },
    h('span', { class: 'veh-pin-name' }, p.label, snow,
      swatchTitle ? h('i', { class: ['veh-sw', `b-${p.band}`], role: 'img', title: swatchTitle, 'aria-label': swatchTitle }) : null),
    h('b', { class: 'veh-pin-main', title: p.high ? `Above the normal range${br?.reason ? ` while ${br.reason}` : ''}` : null }, aged(p.pair, main, newest)),
    p.detail.length || p.low ? h('span', { class: 'veh-pin-detail' }, lineText(p.detail), p.low && p.under != null ? h('span', { class: 'veh-under' }, `${p.detail.length ? ' · ' : ''}${format(p.under, 'pressure')} under`) : null) : null);
    if (['fl', 'fr', 'rl', 'rr'].includes(p.key)) el.dataset.cover = COVER_TYRE;
    return el;
  };

  /* ---------- the drawing: viewBox 0 0 260 560, the same outline for every model */
  const band = (key) => (byKey[key]?.band ? `b-${byKey[key].band}` : 'b-none');
  const old = (key) => !!byKey[key]?.old;
  const shape = (tag, key, attrs, ...kids) => svg(tag, { ...attrs, class: ['veh-part', band(key), old(key) && 'is-old', attrs.class] }, ...kids);
  const degree = (key) => `${unitParts(byKey[key].main, 'temperature', { digits: 0 }).number}°`;
  const motorText = (key, x, y) => (byKey[key] ? svg('text', { class: 'veh-num', x, y, 'text-anchor': 'middle' }, degree(key)) : null);
  // the bricks: a rect each, grouped by module; a module of round cells has one pattern (the rings) laid over each brick that has a reading, not a node per cell
  const cellsOn = pack?.kind === 'modules' && pack.layout.cells === 'round' && !pack.layout.across;
  const patternId = (m) => `veh-cells-${m}`;
  const modules = pack?.kind === 'modules' ? pack.modules.map((m, i) => {
    const g = m.geometry;
    return svg('g', { class: 'veh-module', dataset: { module: m.number } },
      svg('rect', { class: 'veh-mod', x: g.x - 1, y: g.y - 1, width: g.width + 2, height: g.height + 2, rx: 2.5 }),
      m.tiles.map((t) => [svg('rect', { class: ['veh-b', t.side, t.empty && 'is-empty', t.min && 'is-min', t.max && 'is-max'], ...t.rect, rx: g.pitch > 6 ? 1.5 : 0.4, vars: { '--k': t.side ? t.k.toFixed(3) : null } },
        svg('title', null, t.empty ? `Brick ${t.n}: no reading` : `Brick ${t.n}: ${v4(t.x)} V`)),
      // the rings over a brick that has a reading, as on the Pack card: none over an empty brick, nor across a lowest / highest outline
      cellsOn && ringRect(t) ? svg('rect', { class: 'veh-cells', ...ringRect(t), fill: `url(#${patternId(i)})` }) : null]));
  }) : [];
  // the lowest and the highest brick's outline, drawn after every brick so no later brick paints over it (the 110 pack's rows are 0.5 apart)
  const outlines = pack?.kind === 'modules' ? svg('g', { class: 'veh-outlines', 'aria-hidden': 'true' },
    pack.modules.flatMap((m) => m.tiles.filter((t) => (t.min || t.max) && t.rect).map((t) => svg('rect', { class: ['veh-out', t.min && 'is-min', t.max && 'is-max'], ...t.rect, rx: m.geometry.pitch > 6 ? 1.5 : 0.4, 'stroke-width': outlineWidth(t).toFixed(2) })))) : null;
  const patterns = cellsOn ? svg('defs', null, pack.modules.map((m, i) => {
    const g = m.geometry, cw = g.width / 6, r = Math.min(cw, g.pitch / 2) * 0.36;
    return svg('pattern', { id: patternId(i), x: g.x, y: g.y, width: cw, height: g.pitch, patternUnits: 'userSpaceOnUse' },
      [[cw / 2, 0.27], [0, 0.73], [cw, 0.73]].map(([cx, f]) => svg('circle', { class: 'veh-cell', cx, cy: g.pitch * f, r })));
  })) : null;
  // the car's own picture when it has one and it has loaded (laid in under every part below: its crop box fills the
  // 0 0 260 560, so the parts keep their places over it); else the drawn car, painted in the car's colour
  const pic = picture || null;
  const drawing = svg('svg', { class: ['veh-car', pic ? 'has-picture' : 'is-painted'], viewBox: '0 0 260 560', 'aria-hidden': 'true', focusable: 'false', vars: pic ? null : { '--veh-paint': paint.hex, '--veh-ink': paint.ink } },
    pic ? pictureLayer(pic) : drawnMirrors(),
    shape('rect', 'fl', { x: 26, y: 70, width: 22, height: 58, rx: 7, class: 'veh-wheel' }), shape('rect', 'fr', { x: 212, y: 70, width: 22, height: 58, rx: 7, class: 'veh-wheel' }),
    shape('rect', 'rl', { x: 26, y: 402, width: 22, height: 58, rx: 7, class: 'veh-wheel' }), shape('rect', 'rr', { x: 212, y: 402, width: 22, height: 58, rx: 7, class: 'veh-wheel' }),
    pic ? null : drawnBody(),
    shape('rect', 'fm', { x: 100, y: 80, width: 60, height: 38, rx: 9, class: 'veh-motor' }), motorText('fm', 130, 104),
    shape('rect', 'rm', { x: 92, y: 410, width: 76, height: 44, rx: 10, class: 'veh-motor' }), motorText('rm', 130, 437),
    svg('line', { class: 'veh-axle', x1: 48, y1: 99, x2: 100, y2: 99 }), svg('line', { class: 'veh-axle', x1: 160, y1: 99, x2: 212, y2: 99 }),
    svg('line', { class: 'veh-axle', x1: 48, y1: 431, x2: 92, y2: 431 }), svg('line', { class: 'veh-axle', x1: 168, y1: 431, x2: 212, y2: 431 }),
    // the pack: its floor in the battery's band, and its bricks by module (a pack whose layout is not published: the floor alone)
    patterns,
    pack ? svg('g', { class: ['veh-pack', !fresh && 'is-stale'], dataset: { layout: pack.kind === 'modules' ? pack.layout.id : 'none' } }, shape('rect', 'bat', { x: 60, y: 140, width: 140, height: 256, rx: 8, class: 'veh-floor' }), modules, outlines) : null,
    byKey.port ? shape('circle', 'port', { cx: 46, cy: 384, r: 6, class: 'veh-port' }) : null);

  /* ---------- the list: the same readings by name */
  const rowEl = (r) => {
    const el = h('div', { class: ['veh-row', r.low && 'is-low'], dataset: { row: r.key }, title: r.title || (r.key.startsWith('tyre-') && !pn.mapped ? tyreTitle || null : null) },
      h('dt', null, r.label), h('dd', null, aged(r.pair, lineText(r.items), newest), r.low && r.under != null ? h('span', { class: 'veh-under' }, ` · ${format(r.under, 'pressure')} under`) : null));
    const cv = r.key.startsWith('tyre-') ? COVER_TYRE : COVER_ROW[r.key];
    if (cv) el.dataset.cover = [].concat(cv).join(' ');
    return el;
  };
  const groups = listGroups(n, { tyre });
  const list = h('div', { class: 'veh-list' }, groups.map((g) => h('section', { class: 'veh-grp' }, h('h3', { class: 'veh-grp-title' }, g.title), h('dl', null, g.rows.map(rowEl)))));
  // the cabin and outside temperatures the car has not sent: no row (never a dash), one line that says so and keeps
  // their place on the page, as the charge figures' line does
  const listed = new Set(groups.flatMap((g) => g.rows.map((r) => r.key)));
  const unsent = Object.keys(COVER_ROW).filter((k) => !listed.has(k));
  const unsentNote = unsent.length ? h('p', { class: 'note veh-unsent', cover: unsent.flatMap((k) => COVER_ROW[k]) },
    `No ${unsent.map((k) => UNSENT_WORD[k]).join(' or ')} temperature yet: the car has not sent ${unsent.length > 1 ? 'them' : 'one'}.`) : null;

  /* ---------- what the colours mean */
  const lower = (b) => BAND_WORDS[b].toLowerCase();
  const scale = pack?.kind === 'modules' ? pack.tones.scale : null;
  const legend = h('div', { class: 'veh-legend' },
    ['cold', 'normal', 'warm', 'hot'].map((b) => h('span', { class: 'veh-key' }, h('i', { class: ['veh-sw', `b-${b}`], 'aria-hidden': 'true' }), lower(b))),
    scale != null ? h('span', { class: 'veh-key veh-key--pack' }, 'Pack bricks: voltage ', h('i', { class: 'veh-ramp', 'aria-hidden': 'true' }), ` (−${scale} mV · average · +${scale} mV), lowest and highest outlined`) : null);
  const packNote = pack ? h('p', { class: 'note veh-packnote' }, pack.kind === 'modules'
    ? `Pack drawn as the ${pack.layout.title}${pack.layout.mark ? ` (${pack.layout.mark} layout)` : ''}; the bricks are numbered as chosen for this car on the Battery page.`
    : 'Layout not published for this pack: its bricks are not drawn here, only the pack’s outline.') : null;
  // the picture: where it came from, and why the drawn car is shown when it could not be loaded
  const picNote = pic ? h('p', { class: 'note veh-picnote' }, 'The car’s own picture, set on ', h('a', { class: 'link', href: buildUrl('settings-cars', { car: cid }) }, 'Settings: Cars'), ', where it can be moved and zoomed to line up with the readings drawn over it.')
    : pictureState === 'failed' ? h('p', { class: 'note veh-picnote', role: 'status' }, 'The car’s picture could not be loaded, so the drawn car is shown. It is tried again when the page is opened again.') : null;
  const tempNote = br?.reason ? h('p', { class: 'temp-note' }, `While ${br.reason}, ${format(br.band[0], 'temperature', { digits: 0 })} to ${format(br.band[1], 'temperature', { digits: 0 })} is normal for the battery.`) : null;

  const model = [car.model, car.config?.trim?.value].filter(Boolean).join(' ');
  const liveNow = !n.stale && n.state !== 'asleep';
  return panel({ title: 'Vehicle', icon: 'car', cls: 'veh',
    side: h('span', { class: 'row veh-side' },
      h('span', { class: 'faint' }, liveNow ? 'Live' : ['Last known · ', agoEl(newest, tz)], model ? ` · ${model}` : null),
      pack ? panelLink(link('battery'), 'Brick voltages on Battery', { title: 'The Battery page has the Pack card: every brick with its voltage' }) : null) },
  h('div', { class: 'veh-stage' },
    h('div', { class: 'veh-pins veh-pins--l' }, pn.left.map(pinEl)),
    drawing,
    h('div', { class: 'veh-pins veh-pins--r' }, pn.right.map(pinEl))),
  list, unsentNote, tempNote, climateLine, legend, packNote, picNote,
  h('p', { class: 'note veh-brake' }, 'No brake temperature: the car does not send one.'));
}
