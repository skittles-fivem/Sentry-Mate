// Thermal: the car's coolant loops and refrigerant circuit, live, drawn as the car's own Service Mode screens are.
// Two drawings (thermal-coolant.js, thermal-refrigerant.js) and the same figures as plain lists, which are what a
// screen reader reads and what a phone shows first. ?screen=coolant|refrigerant|both is the open one; the pressure
// unit (psi or bar) is the person's own for this page (preference `thermal_pressure`), temperatures follow their units.
// API: GET cars/{car}/thermal: the newest readings, each with its time or null, and whether the car's live view is
// live. Read about once a second while it is and the page is in view, every 15 s otherwise.

import { h, replace } from '../shared/dom.js';
import { setText } from '../shared/live.js';
import { DASH, NBSP, onUnitsChange } from '../shared/units.js';
import { agoEl } from '../core/fmt.js';
import { flash } from '../core/flash.js';
import { kv, note, pageHead, panel, pill } from '../core/page.js';
import { onPrefs, savePrefs } from '../core/prefs.js';
import { afterScroll, scrolling } from '../core/stage.js';
import { drawCoolant } from './thermal-coolant.js';
import { drawRefrigerant } from './thermal-refrigerant.js';
import { createDrawing, screenSvg } from './thermal-draw.js';
import { READ_IDLE_MS, READ_LIVE_MS, compressorWords, flowRate, joined, octovalveWords, pressure, pressureUnit, readingsOf, rpm, screenOf, shutOffWords, temperature, valveWords } from './thermal-math.js';

export const id = 'thermal';
export const css = true;

const pathOf = (cid) => `cars/${encodeURIComponent(cid)}/thermal`;
const SCREEN_NAMES = [['coolant', 'Coolant'], ['refrigerant', 'Refrigerant'], ['both', 'Both']];
const UNIT_NAMES = [['psi', 'psi'], ['bar', 'bar']];
// a reading this much older than the newest one says its own age in the list
const OLDER_MS = 60_000;

// the lists: [label, reading, its words from its value (a number) and all readings]
const temp = (v) => joined(temperature(v)), turns = (v) => joined(rpm(v), NBSP), litres = (v) => joined(flowRate(v, 1), NBSP);
const COOLANT = [
  ['Outside air', 'outside_c', temp], ['Radiator fan', 'fan_rpm', turns], ['Octovalve', 'octovalve_deg', octovalveWords],
  ['Powertrain pump', 'powertrain_pump_rpm', turns], ['Powertrain loop inlet', 'powertrain_inlet_c', temp], ['Powertrain loop flow', 'powertrain_flow_lpm', litres],
  ['Battery pump', 'battery_pump_rpm', turns], ['Battery loop inlet', 'battery_inlet_c', temp], ['Battery loop flow', 'battery_flow_lpm', litres],
  ['DC-DC converter', 'dcdc_c', temp], ['Charger', 'charger_c', temp], ['Rear drive inverter', 'rear_inverter_c', temp], ['Front drive inverter', 'front_inverter_c', temp],
  ['Autopilot computer', 'autopilot_c', temp], ['Infotainment computer', 'infotainment_c', temp], ['Battery, warmest', 'battery_max_c', temp], ['Battery, coolest', 'battery_min_c', temp],
];
const refrigerantRows = (unit) => {
  const press = (v) => joined(pressure(v, unit(), unit() === 'bar' ? 1 : 0), NBSP);
  return [
    ['Suction pressure', 'suction_kpa', press], ['Suction temperature', 'suction_c', temp],
    ['Discharge pressure', 'discharge_kpa', press], ['Discharge temperature', 'discharge_c', temp],
    ['Liquid pressure', 'liquid_kpa', press], ['Liquid temperature', 'liquid_c', temp],
    ['Compressor', 'compressor_on', (_, r) => compressorWords(r)], ['Heat pump mode', 'heat_pump_mode', (_, r) => r.mode ?? DASH],
    ['Chiller valve', 'chiller_pct', valveWords], ['Recirculation valve', 'recirc_pct', valveWords], ['Liquid cooled condenser valve', 'lcc_pct', valveWords], ['Liquid cooled condenser shut-off valve', 'lcc_solenoid', (_, r) => shutOffWords(r.flag('lcc_solenoid'))],
    ['Left cabin condenser valve', 'cabin_left_pct', valveWords], ['Right cabin condenser valve', 'cabin_right_pct', valveWords], ['Evaporator valve', 'evaporator_pct', valveWords],
  ];
};

/** One list: rows built once, then only the words that changed are written. */
function readingsList(title, icon, rows) {
  const none = h('p', { class: 'note th-none', hidden: true }, 'This car has not sent any of these readings yet.');
  const lines = rows.map(([label, key, words]) => ({ key, words, label, out: h('span', { class: 'th-v', dataset: { reading: key } }), age: h('span', { class: 'th-age faint' }) }));
  const el = panel({ title, icon, cls: 'th-list' }, none, kv(lines.map((l) => [l.label, [l.out, l.age]])));
  return {
    el,
    update(r, tz) {
      let any = false;
      for (const l of lines) {
        const text = l.words(r.num(l.key), r), at = r.at(l.key), missing = text === DASH;
        if (!missing) any = true;
        // (a dash alone says nothing when it is read out)
        if (l.missing !== missing) { l.missing = missing; l.text = null; replace(l.out, missing ? [h('span', { 'aria-hidden': 'true' }, DASH), h('span', { class: 'sr-only' }, 'No reading')] : ''); }
        if (!missing && l.text !== text) { l.text = text; setText(l.out, text); }
        const old = at != null && r.newest - at > OLDER_MS ? at : null;
        if (l.old !== old) { l.old = old; replace(l.age, old == null ? '' : agoEl(old, tz)); }
      }
      none.hidden = any;
    },
  };
}

/** Buttons of which one is chosen. */
function choice(label, options, pick) {
  const buttons = options.map(([value, text]) => h('button', { class: 'seg-btn', type: 'button', dataset: { pick: value }, 'aria-pressed': 'false', onclick: () => pick(value) }, text));
  return { el: h('div', { class: 'seg', role: 'group', 'aria-label': label }, buttons), set(value) { for (const b of buttons) b.setAttribute('aria-pressed', String(b.dataset.pick === value)); } };
}

export async function prefetch(ctx) { await ctx.api.get(pathOf(ctx.carId)); }

export async function mount(ctx) {
  const { car, carId: cid, tz } = ctx;
  let body = null, came = performance.now();
  const take = (v) => { body = v; came = performance.now(); };
  try { take(await ctx.api.get(pathOf(cid), null, { fresh: true })); } catch (e) { ctx.fail(e); return null; }
  if (!ctx.alive()) return null;

  let screen = screenOf(ctx.query), unit = pressureUnit(ctx.prefs), asleep = car.now?.state === 'asleep';
  const reading = () => readingsOf(body, performance.now() - came);

  /* ---------- the drawings */
  const screens = [['coolant', 'Coolant loops', drawCoolant], ['refrigerant', 'Refrigerant circuit', drawRefrigerant]].map(([key, title, fill]) => {
    const svg = screenSvg(), drawing = createDrawing(svg);
    fill(drawing, { pressureUnit: () => unit });
    const el = h('div', { class: 'th-scroll', dataset: { screen: key, nosnap: '' } },
      h('div', { class: 'th-screen', role: 'img', 'aria-label': `${title}, drawn as on the car's screen. The figures are in the list of readings.` }, svg));
    return { key, title, el, drawing, near: true };
  });
  const lists = { coolant: readingsList('Coolant readings', 'thermo', COOLANT), refrigerant: readingsList('Refrigerant readings', 'gauge', refrigerantRows(() => unit)) };

  /* ---------- the head */
  const status = h('span', { class: 'th-status' });
  const unitPick = choice('Pressure unit', UNIT_NAMES, (u) => {
    if (u === unit) return;
    setUnit(u);
    savePrefs({ thermal_pressure: u }).catch((e) => { if (ctx.alive()) { setUnit(u); flash(`Could not save the pressure unit: ${e.message}`, { kind: 'error' }); } });
  });
  const screenPick = choice('Screen', SCREEN_NAMES, (s) => { if (s !== screen) { show(s); ctx.setQuery({ screen: s === 'coolant' ? null : s }); } });
  let said = null;
  function paintStatus(r) {
    const state = r.live ? 'live' : asleep ? 'asleep' : body.live?.state === 'hidden' ? 'hidden' : 'still';
    if (said === `${state}|${state === 'live' ? '' : r.newest}`) return;
    said = `${state}|${state === 'live' ? '' : r.newest}`;
    status.dataset.state = state;
    const words = { live: 'Live', asleep: 'Asleep', hidden: 'Live stream not shown here', still: 'Not live' }[state];
    replace(status, pill(words, { tone: state === 'live' ? 'live' : 'plain' }),
      state === 'live' ? null : h('span', { class: 'faint' }, r.newest == null ? 'No readings yet' : ['Last readings ', agoEl(r.newest, tz)]));
  }

  /* ---------- drawing again */
  let wasLive = null;
  function draw() {
    const r = reading();
    wasLive = r.live;
    for (const s of screens) if (screen === 'both' || s.key === screen) { s.drawing.update(r); lists[s.key].update(r, tz); }
    paintStatus(r);
    wake();
  }
  function show(next) {
    screen = next;
    page.dataset.screen = next;
    screenPick.set(next);
    for (const s of screens) { const off = next !== 'both' && s.key !== next; s.el.hidden = off; lists[s.key].el.hidden = off; }
    draw();
  }
  function setUnit(u) { unit = u; unitPick.set(u); draw(); }

  /* ---------- movement: only while something moves, the drawing is on screen and the person does not ask for less */
  const calm = matchMedia('(prefers-reduced-motion: reduce)');
  let raf = 0, last = 0;
  const turning = () => (calm.matches || document.hidden ? [] : screens.filter((s) => s.near && !s.el.hidden && s.drawing.moving));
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
    pageHead({ eyebrow: car.name, title: 'Thermal', sub: [status], purpose: ctx.info.purpose, actions: [screenPick.el, unitPick.el] }),
    h('div', { class: 'th-body' },
      h('div', { class: 'th-screens' }, screens.map((s) => s.el)),
      h('div', { class: 'th-lists' }, lists.coolant.el, lists.refrigerant.el)),
    note('A dash, a white light or a grey valve means the car has not sent that reading. Pressures are absolute. The buttons and icons inside the drawing are the car’s own and do nothing here.'));
  unitPick.set(unit);
  replace(ctx.view, page);
  show(screen);
  ctx.ready();

  if (globalThis.IntersectionObserver) {
    const seen = new IntersectionObserver((list) => { for (const e of list) screens.find((s) => s.el === e.target).near = e.isIntersecting; wake(); });
    for (const s of screens) seen.observe(s.el);
    ctx.onCleanup(() => seen.disconnect());
  }
  // a drawing wider than its box (a phone) scrolls sideways, from the keyboard too
  if (globalThis.ResizeObserver) {
    const size = new ResizeObserver((list) => {
      for (const { target: el } of list) {
        const wide = el.scrollWidth > el.clientWidth + 1, s = screens.find((x) => x.el === el);
        if (wide === el.hasAttribute('tabindex')) continue;
        if (wide) el.scrollLeft = el.scrollWidth * 0.07; // (past the strip of icons)
        for (const [k, v] of [['tabindex', '0'], ['role', 'group'], ['aria-label', `${s.title}: scrolls sideways`]]) if (wide) el.setAttribute(k, v); else el.removeAttribute(k);
      }
    });
    for (const s of screens) size.observe(s.el);
    ctx.onCleanup(() => size.disconnect());
  }

  /* ---------- reading again */
  let timer = 0, busy = false;
  function plan() {
    clearTimeout(timer);
    if (ctx.alive() && !document.hidden) timer = setTimeout(read, reading().live ? READ_LIVE_MS : READ_IDLE_MS);
  }
  async function read() {
    if (busy) return;
    busy = true;
    try {
      const v = await ctx.api.get(pathOf(cid), null, { fresh: true });
      if (ctx.alive()) { take(v); afterScroll(() => { if (ctx.alive()) draw(); }); }
    } catch { /* the last readings stay, and stop being live by their age */ } finally { busy = false; plan(); }
  }
  ctx.onCleanup(() => clearTimeout(timer));
  ctx.on(document, 'visibilitychange', () => { if (document.hidden) clearTimeout(timer); else { read(); wake(); } });
  plan();
  // the car's Now says sooner than the slow reading that its stream began, or that it fell asleep
  ctx.events('now', (ev) => {
    const n = ev.data?.now;
    if (ev.data?.car !== cid || !n) return;
    if (n.state && (n.state === 'asleep') !== asleep) { asleep = n.state === 'asleep'; paintStatus(reading()); }
    if (n.live?.state === 'live' && !wasLive && !document.hidden && performance.now() - came > READ_LIVE_MS) read();
  });
  // answers that stop coming: the readings stop being live by themselves
  ctx.every(1000, () => { if (wasLive && !reading().live) draw(); });
  ctx.onCleanup(onUnitsChange(draw));
  ctx.onCleanup(onPrefs((p) => { const u = pressureUnit(p); if (u !== unit) setUnit(u); }));
  return { onQuery(query) { const s = screenOf(query); if (s !== screen) show(s); } };
}
