// Thermal: the car's coolant loops and refrigerant circuit, live. Two drawings (thermal-coolant.js,
// thermal-refrigerant.js), each in a panel with the same readings as a plain list under it: with the car's own names and
// the age of an old one, what a screen reader reads, folded on a computer (from the eye alone) and open on a phone. A drawing has a wide
// layout and an upright one; the width of its panel picks it.
// ?screen=coolant|refrigerant|both is the open one; without it, the one picked last on this device (a phone may want one
// where a computer has room for both). The pressure unit (psi or bar) is the person's own for this page
// (preference `thermal_pressure`), temperatures follow their units.
// The refrigerant's has the cabin's air in it: where it blows, the fan and defrost (thermal-cabin.js).
// Under them the motors' oil and the car's fluid bottles (thermal-fluids.js).
// API: GET cars/{car}/thermal: the newest readings, each with its time or null, and whether the car's live view is live;
// then what changes is pushed while the page is in view (thermal-feed.js).

import { h, replace } from '../shared/dom.js';
import { setAttr, setText } from '../shared/live.js';
import { DASH, NBSP, onUnitsChange } from '../shared/units.js';
import { agoEl } from '../core/fmt.js';
import { firstReads, thermalRead } from '../core/first-reads.js';
import { flash } from '../core/flash.js';
import { icon } from '../core/icons.js';
import { kv, pageHead, panel, pill } from '../core/page.js';
import { onPrefs, savePrefs } from '../core/prefs.js';
import { afterScroll, scrolling } from '../core/stage.js';
import { prefetchApi } from '../shared/prefetch.js';
import { coolantScale, coolantSize, drawCoolant } from './thermal-coolant.js';
import { createDrawing, drawingSvg } from './thermal-draw.js';
import { thermalFeed } from './thermal-feed.js';
import { dash, fluidsPanel, oilPanel } from './thermal-fluids.js';
import { drawRefrigerant, refrigerantScale, refrigerantSize } from './thermal-refrigerant.js';
import { OLDER_MS, bottleWords, cabinAirWords, cabinFanWords, defrostWords, flowRate, heatPerDegree, joined, octovalveWords, pressure, pressureUnit, readingsOf, rpm, screenOf, temperature, valveWords } from './thermal-math.js';

export const id = 'thermal';
export const css = true;

const SCREEN_KEY = 'sentry-mate:thermal-screen';
const keptScreen = () => { try { return localStorage.getItem(SCREEN_KEY); } catch { return null; } };
const keepScreen = (s) => { try { localStorage.setItem(SCREEN_KEY, s); } catch { /* storage blocked: the address has it */ } };
const SCREEN_NAMES = [['coolant', 'Coolant'], ['refrigerant', 'Refrigerant'], ['both', 'Both']];
const UNIT_NAMES = [['psi', 'psi'], ['bar', 'bar']];
// looked at again, the page keeps what it last showed this long for a new answer before it says "Not live"
const SEEN_MS = 2000;
// a panel narrower than this has the upright drawing: in the wide one the words would be under 10 px
const WIDE_REM = 54, WIDE_PX = 904;

// the lists: [label, reading, its words from its value and all the readings, the car's own name where it is another]
const temp = (v) => joined(temperature(v), NBSP), turns = (v) => joined(rpm(v), NBSP), litres = (v) => joined(flowRate(v), NBSP);
const COOLANT = [
  ['Octovalve', 'octovalve_deg', octovalveWords], ['Coolant bottle', 'coolant_ok', (v, r) => bottleWords(r.is('coolant_ok'))], ['Outside air', 'outside_c', temp, 'Ambient Air'], ['Radiator fan', 'fan_rpm', turns], ['Radiator efficiency', 'radiator_w_per_c', (v) => joined(heatPerDegree(v), NBSP)],
  ['Motor loop pump', 'powertrain_pump_rpm', turns, 'PT Pump'], ['Motor loop inlet', 'powertrain_inlet_c', temp, 'PT Loop Inlet'], ['Motor loop flow', 'powertrain_flow_lpm', litres, 'PT Loop Flow'],
  ['Battery loop pump', 'battery_pump_rpm', turns, 'Battery Pump'], ['Battery loop inlet', 'battery_inlet_c', temp], ['Battery loop flow', 'battery_flow_lpm', litres],
  ['DC-DC converter', 'dcdc_c', temp, 'PCS DCDC'], ['Charger', 'charger_c', temp, 'PCS Charger'], ['Rear inverter', 'rear_inverter_c', temp, 'Rear Drive Inverter'], ['Front inverter', 'front_inverter_c', temp, 'Front Drive Inverter'],
  ['Autopilot computer', 'autopilot_c', (v, r) => (r.sleeps('autopilot_c') ? 'Asleep' : temp(v)), 'Autopilot'], ['Infotainment computer', 'infotainment_c', temp, 'Infotainment'], ['Battery, warmest', 'battery_max_c', temp, 'HV Battery Max'], ['Battery, coolest', 'battery_min_c', temp, 'HV Battery Min'],
];
const refrigerantRows = (unit) => {
  const press = (v) => joined(pressure(v, unit()), NBSP);
  return [
    ['Heat pump mode', 'heat_pump_mode', (v, r) => r.mode ?? DASH], ['Compressor', 'compressor_rpm', (v, r) => (r.comp === false ? 'Off' : v ? turns(v) : r.comp ? 'Running' : DASH)],
    ['Cold gas pressure', 'suction_kpa', press, 'Suction'], ['Cold gas temperature', 'suction_c', temp, 'Suction'],
    ['Hot gas pressure', 'discharge_kpa', press, 'Discharge'], ['Hot gas temperature', 'discharge_c', temp, 'Discharge'],
    ['Liquid pressure', 'liquid_kpa', press], ['Liquid temperature', 'liquid_c', temp],
    ['Left cabin condenser valve', 'cabin_left_pct', valveWords, 'CCL'], ['Right cabin condenser valve', 'cabin_right_pct', valveWords, 'CCR'], ['Liquid-cooled condenser valve', 'lcc_pct', valveWords, 'LCC'], ['Condenser on/off valve', 'lcc_solenoid', (v, r) => (r.open.sol == null ? DASH : r.open.sol ? 'Open' : 'Closed'), 'LCC Solenoid'],
    ['Recirculation valve', 'recirc_pct', valveWords, 'Recirc'], ['Chiller valve', 'chiller_pct', valveWords], ['Evaporator valve', 'evaporator_pct', valveWords],
    ['Climate', 'climate_on', (v, r) => (r.cabin.on == null ? DASH : r.cabin.on ? 'On' : 'Off')], ['Cabin air', 'cabin_air', (v, r) => cabinAirWords(r.cabin)],
    ['Cabin fan', 'cabin_fan_level', (v, r) => cabinFanWords(r.cabin)], ['Defrost', 'defrost', (v, r) => defrostWords(r.cabin)],
  ];
};

/** One list: rows built once, then only the words that changed are written. Show and Hide are for the eye alone. */
function readingsList(title, rows) {
  const lines = rows.map(([label, key, words, car]) => ({ key, words, label: [label, car ? h('span', { class: 'th-car' }, car) : null], out: h('span', { class: 'th-v', dataset: { reading: key } }), age: h('span', { class: 'th-age faint' }) }));
  const body = kv(lines.map((l) => [l.label, [l.out, l.age]])), button = h('button', { class: 'btn btn--ghost btn--sm', type: 'button', onclick: () => fold(!body.classList.contains('sr-only')) });
  const el = h('div', { class: 'th-list' }, h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('signals'), 'All readings'), button), body);
  function fold(shut) {
    body.classList.toggle('sr-only', shut);
    el.classList.toggle('is-folded', shut);
    setText(button, shut ? 'Show' : 'Hide');
    button.setAttribute('aria-label', `${shut ? 'Show' : 'Hide'} all readings: ${title.toLowerCase()}`);
  }
  fold(!document.documentElement.hasAttribute('data-phone'));
  return {
    el,
    update(r, tz) {
      for (const l of lines) {
        const text = l.words(r.num(l.key), r), at = r.at(l.key), missing = text === DASH;
        // (a dash alone says nothing when it is read out)
        if (l.missing !== missing) { l.missing = missing; l.text = null; replace(l.out, missing ? dash() : ''); }
        if (!missing && l.text !== text) { l.text = text; setText(l.out, text); }
        setAttr(l.out, 'data-low', l.key === 'coolant_ok' && r.is(l.key) === false ? '' : null);
        const old = at != null && r.newest - at > OLDER_MS && !r.sleeps(l.key) ? at : null;
        if (l.old !== old) { l.old = old; replace(l.age, old == null ? '' : agoEl(old, tz)); }
      }
    },
  };
}

/** Buttons of which one is chosen. */
function choice(label, options, pick) {
  const buttons = options.map(([value, text]) => h('button', { class: 'seg-btn', type: 'button', dataset: { pick: value }, 'aria-pressed': 'false', onclick: () => pick(value) }, text));
  return { el: h('div', { class: 'seg', role: 'group', 'aria-label': label }, buttons), set(value) { for (const b of buttons) b.setAttribute('aria-pressed', String(b.dataset.pick === value)); } };
}

export const prefetch = (ctx) => firstReads('thermal', ctx);

export async function mount(ctx) {
  const { car, carId: cid, tz } = ctx;
  // asleep or not: the newest word. Heard from before the load on (the stream sends a change once). `car` may have been
  // read a moment before that, so /now is read as well: its answer counts unless the stream said something meanwhile
  let asleep = car.now?.state === 'asleep', heard = false, repaint = null;
  const setState = (state) => {
    if (!state || (state === 'asleep') === asleep) return;
    asleep = !asleep;
    repaint?.();
  };
  ctx.events('now', (ev) => {
    const state = ev.data?.car === cid ? ev.data.now?.state : null;
    if (state) { heard = true; setState(state); }
  });
  ctx.api.get(`cars/${encodeURIComponent(cid)}/now`, null, { fresh: true }).then((n) => { if (!heard && ctx.alive()) setState(n?.state); }, () => {});
  // (with it the server pushes what changes, for 30 s each time it is asked)
  const read = () => thermalRead(ctx, { fresh: true });
  // the first answer: the one the router asked for beside this module, on its way still or in (at most 10 s old, never
  // the service worker's older one); a warmed one that failed is asked for again, so the page says what is wrong
  let warm = true; // in already: it comes within this task (what comes over the network never does), and is asked for again at once
  const later = setTimeout(() => { warm = false; }, 0);
  let first = await thermalRead({ ...ctx, api: prefetchApi(ctx.api, { signal: ctx.api.signal, priority: 'auto' }) });
  clearTimeout(later);
  if (!first) { try { first = await read(); } catch (e) { ctx.fail(e); return null; } }
  if (!ctx.alive()) return null;

  let screen = screenOf(ctx.query, keptScreen()), unit = pressureUnit(ctx.prefs);
  let feed = { body: first, elapsed: () => 0 };
  const reading = () => readingsOf(feed.body, feed.elapsed());

  /* ---------- the drawings, each with its list */
  const mode = h('b');
  const screens = [
    ['coolant', 'Coolant loops', 'thermo', drawCoolant, coolantSize, coolantScale, COOLANT, null],
    ['refrigerant', 'Refrigerant circuit', 'snow-a', drawRefrigerant, refrigerantSize, refrigerantScale, refrigerantRows(() => unit), h('span', { class: 'th-mode' }, 'Heat pump: ', mode)],
  ].map(([key, title, icon, fill, size, scale, rows, side]) => {
    const box = h('div', { class: 'th-drawing', role: 'img', 'aria-label': `${title}, drawn. The readings are in the list under it.` }), list = readingsList(title, rows);
    const s = { key, box, list, drawing: null, tall: null, near: true, el: panel({ title, icon, side, cls: 'th-panel' }, box, list.el) };
    s.el.dataset.screen = key;
    /** The layout that fits the panel's width; true when it is a new one. */
    s.fit = () => {
      const width = box.clientWidth;
      if (!width && s.drawing) return false;
      const tall = width < Math.max(WIDE_PX, WIDE_REM * parseFloat(getComputedStyle(document.documentElement).fontSize));
      if (tall === s.tall) return false;
      s.tall = tall;
      box.dataset.layout = tall ? 'tall' : 'wide';
      const svg = drawingSvg(size(tall), box.dataset.layout);
      s.drawing = createDrawing(svg, scale(tall));
      fill(s.drawing, { tall, pressureUnit: () => unit });
      replace(box, svg);
      return true;
    };
    return s;
  });

  // (a car with one motor has no front one)
  const more = [oilPanel({ front: car.vehicle?.motors?.value !== 1 }), fluidsPanel()];

  /* ---------- the head */
  const status = h('span', { class: 'th-status' }), doing = h('span', { class: 'th-doing' });
  const unitPick = choice('Pressure unit', UNIT_NAMES, (u) => {
    if (u === unit) return;
    setUnit(u);
    savePrefs({ thermal_pressure: u }).catch((e) => { if (ctx.alive()) { setUnit(u); flash(`Could not save the pressure unit: ${e.message}`, { kind: 'error' }); } });
  });
  const screenPick = choice('Screen', SCREEN_NAMES, (s) => { keepScreen(s); if (s !== screen) { show(s); ctx.setQuery({ screen: s }); } });
  let said = null;
  function paintStatus(r) {
    const state = r.live ? 'live' : asleep ? 'asleep' : feed.body.live?.state === 'hidden' ? 'hidden' : 'still';
    setText(doing, !r.says ? '' : r.live ? r.says : `Last known: ${r.says[0].toLowerCase()}${r.says.slice(1)}`);
    const now = `${state}|${state === 'live' ? '' : r.newest}`;
    if (said === now) return;
    said = now;
    status.dataset.state = state;
    const words = { live: 'Live', asleep: 'Asleep', hidden: 'Live stream not shown here', still: 'Not live' }[state];
    replace(status, pill(words, { tone: state === 'live' ? 'live' : 'plain' }),
      state === 'live' ? null : h('span', { class: 'faint' }, r.newest == null ? 'No readings yet' : [h('span', { class: 'th-last' }, 'Last readings '), agoEl(r.newest, tz)]));
  }

  /* ---------- drawing again */
  let wasLive = null;
  function draw() {
    const r = reading();
    wasLive = r.live;
    for (const s of screens) if (!s.el.hidden) { s.fit(); s.drawing.update(r); s.list.update(r, tz); }
    for (const p of more) p.update(r, tz);
    setText(mode, r.mode ?? DASH);
    paintStatus(r);
    wake();
  }
  function show(next) {
    screen = next;
    page.dataset.screen = next;
    screenPick.set(next);
    for (const s of screens) s.el.hidden = next !== 'both' && s.key !== next;
    // (the coolant screen has no pressure)
    unitPick.el.hidden = next === 'coolant';
    draw();
  }
  function setUnit(u) { unit = u; unitPick.set(u); draw(); }

  /* ---------- movement: only while something moves, the drawing is on screen and the person does not ask for less */
  const calm = matchMedia('(prefers-reduced-motion: reduce)');
  let raf = 0, last = 0;
  const turning = () => (calm.matches || document.hidden ? [] : screens.filter((s) => s.near && !s.el.hidden && s.drawing?.moving));
  function frame(t) {
    raf = 0;
    if (!ctx.alive()) return;
    const due = turning(), dt = last ? Math.min(0.1, (t - last) / 1000) : 0;
    last = t;
    // (while the router still builds the page off screen, and while the page scrolls, nothing is written)
    if (!page.closest('[inert]') && !scrolling()) for (const s of due) s.drawing.tick(dt);
    if (due.length) raf = requestAnimationFrame(frame); else last = 0;
  }
  function wake() { if (!raf && turning().length) raf = requestAnimationFrame(frame); }
  ctx.onCleanup(() => cancelAnimationFrame(raf));
  ctx.on(calm, 'change', wake);

  const page = h('div', { class: 'th-page' },
    pageHead({ eyebrow: car.name, title: 'Thermal', titleExtra: h('span', { class: 'th-sub' }, status, doing), actions: [screenPick.el, unitPick.el] }),
    h('div', { class: 'th-screens' }, screens.map((s) => s.el)),
    h('div', { class: 'th-more' }, more.map((p) => p.el)));
  unitPick.set(unit);
  replace(ctx.view, page);
  show(screen);
  repaint = () => paintStatus(reading());
  ctx.ready();

  if (globalThis.IntersectionObserver) {
    const seen = new IntersectionObserver((list) => { for (const e of list) screens.find((s) => s.box === e.target).near = e.isIntersecting; wake(); });
    for (const s of screens) seen.observe(s.box);
    ctx.onCleanup(() => seen.disconnect());
  }
  // a panel that became narrow or wide: the other layout
  if (globalThis.ResizeObserver) {
    const size = new ResizeObserver(() => { if (ctx.alive() && screens.some((s) => !s.el.hidden && s.fit())) draw(); });
    for (const s of screens) size.observe(s.box);
    ctx.onCleanup(() => size.disconnect());
  }

  /* ---------- new readings: pushed as they change, read while the event stream is down */
  let due = false, seenAt = -Infinity;
  const drawSoon = () => {
    if (due) return;
    due = true;
    afterScroll(() => { due = false; if (ctx.alive()) draw(); });
  };
  feed = thermalFeed({
    car: cid, first, read, recheck: warm, visible: !document.hidden, onChange: drawSoon,
    events: (onEvent, onStatus) => ctx.api.events((ev) => onEvent(ev.data), { types: ['thermal'], onStatus }),
  });
  ctx.onCleanup(() => feed.stop());
  ctx.on(document, 'visibilitychange', () => {
    if (!document.hidden) seenAt = performance.now();
    feed.show(!document.hidden);
    wake();
  });
  // nothing new for too long: the readings stop being live by themselves
  ctx.every(1000, () => { if (wasLive && !document.hidden && performance.now() - seenAt > SEEN_MS && !reading().live) draw(); });
  ctx.onCleanup(onUnitsChange(draw));
  ctx.onCleanup(onPrefs((p) => { const u = pressureUnit(p); if (u !== unit) setUnit(u); }));
  return { onQuery(query) { const s = screenOf(query, keptScreen()); if (s !== screen) show(s); } };
}
