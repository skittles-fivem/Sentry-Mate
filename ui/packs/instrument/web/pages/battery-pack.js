// The Pack card of Battery (/cars/{car}/battery): a top-down map of the battery pack with the voltage of every brick.
// The pack is drawn as the real layout the car's brick count picks (battery-pack-math.js: 96 the Model 3/Y 2170 pack in
// four modules of 23, 25, 25 and 23, 106 and 108 the Model 3 LFP packs, 110 the Model S/X pack with five modules lying
// across the car, 92 the 4680 pack; any other count a plain numbered grid that says no layout is published). Each module
// is a column of bricks, each brick a band of cells with its number, with the pack's front and rear marked on its
// outline. Each tile is coloured by its distance from the pack's average (blue below, red above, the scale in mV), the
// lowest and highest brick are outlined, and pointing at, tapping or focusing a brick says its number and voltage. From
// the keyboard the tiles are one tab stop: the arrows, Home and End move along the series order, Enter or Space keeps a
// brick.
// What the map says and does not say: Tesla does not publish which module is number 1 or which end of a module is brick
// 1, so the card has two choices per car ("Brick 1 at", "Modules numbered"), kept in this browser (pack-orient.js), and
// the number on every tile is always the car's own. The car gives no temperature per brick, only its coolest and warmest
// sensor, which the summary shows.
// API: GET cars/{car}/now (`bricks`: { at_ms, count, v, coolest_c, warmest_c }; v in V, brick 1 first, null for a brick
// with no reading) and the `now` events of the car (the deltas are merged as the Overview does). The car sends a brick
// about once per uploaded log, so the map is as live as a log: it says Live while current, and Last known, dimmed,
// when the car is asleep or has not sent it for 5 minutes (the rule of the other CAN-only readings).

import { h, replace, setVars } from '../shared/dom.js';
import { formatDateTime } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { panel, metric } from '../core/page.js';
import { errorState } from '../core/states.js';
import { agoEl } from '../core/fmt.js';
import { PACK_STALE_MS, packLayout, brickTones, packFresh, mvText, orientWords, packNote, drawnOrder, arrowTarget } from './battery-pack-math.js';
import { loadOrient, saveOrient } from './pack-orient.js';

export * from './battery-pack-math.js';

const IDLE = 'Point at, tap or focus a brick for its voltage.';
// the brick kept by a tap or click, per car: a live refresh builds the page again, and the brick stays kept
const KEPT = new Map();
const NO_PACK = 'No brick voltages yet: the car sends them on its CAN bus (SMO) while it is awake.';

const v4 = (v) => formatNumber(v, { minimumFractionDigits: 4, maximumFractionDigits: 4 });
const hasReading = (x) => typeof x === 'number' && Number.isFinite(x) && x > 0;
const mvEl = (mv) => h('span', { class: 'q' }, h('span', { class: 'q-v' }, formatNumber(mv, { maximumFractionDigits: 0 })), ' ', h('span', { class: 'q-u' }, 'mV'));

// merge a `now` event (a delta) into the object we hold: { value, at_ms } pairs and arrays come whole
function merge(into, delta) {
  for (const [k, v] of Object.entries(delta || {})) {
    if (v && typeof v === 'object' && !Array.isArray(v) && !('value' in v) && into[k] && typeof into[k] === 'object' && !Array.isArray(into[k])) merge(into[k], v);
    else into[k] = v;
  }
  return into;
}

/**
 * The card for the car of `ctx`; `nowP` is the read of GET cars/{car}/now. Returns { el, ready }: `ready` settles when
 * the card has drawn what the read gave (or its error).
 */
export function packCard(ctx, nowP) {
  const cid = ctx.car.id, tz = ctx.tz;
  const clock = () => ctx.api.now();
  let now = null; // what the card holds of the car's Now: { state, stale, at_ms, bricks }
  let loaded = false;
  let pending = []; // `now` events that came before the read
  let failed = false; // the read failed and nothing has asked again: the events are not kept
  let hovered = null, focused = null, selected = KEPT.get(cid) ?? null, rover = 1, timer = 0;
  let dirty = true, drawnFresh = null, staleKey = null; // what the card drew: again only when the bricks, the state or the age changed
  let orient = loadOrient(cid); // how this car's bricks are numbered (this browser's choice)
  let built = null; // { count, key, tiles, order }: the tiles by brick (index = number - 1) and the bricks in the order drawn
  let last = null; // { b, stats, scale } as drawn, for the readout

  const side = h('span', { class: 'panel-side' });
  const wait = h('div', { class: 'skel skel--block', 'aria-hidden': 'true' });
  const sum = h('div', { class: 'pk-sum', hidden: true });
  const read = h('p', { class: 'pk-read', 'aria-live': 'polite' }, IDLE);
  const pack = h('div', { class: 'pk-pack', role: 'group' });
  const loText = h('span'), hiText = h('span');
  const key = h('div', { class: 'pk-key' },
    h('span', { class: 'pk-scale' }, loText, h('i', { class: 'pk-ramp', 'aria-hidden': 'true' }), hiText),
    h('span', { class: 'pk-sw' }, h('i', { class: 'pk-swatch is-min' }), 'Lowest'),
    h('span', { class: 'pk-sw' }, h('i', { class: 'pk-swatch is-max' }), 'Highest'),
    h('span', { class: 'pk-sw' }, h('i', { class: 'pk-swatch is-empty' }), 'No reading'));
  const staleEl = h('p', { class: 'note pk-stale', role: 'status', hidden: true });
  const noteEl = h('p', { class: 'note pk-note' });
  // the two choices of how the bricks are numbered; only for a layout that is known
  const choice = (name, options) => {
    const labelText = h('span', { class: 'pk-choice-name' });
    const sel = h('select', { class: 'select pk-sel', dataset: { orient: name } }, options.map((o) => h('option', { value: o }, o)));
    return { el: h('label', { class: 'pk-choice' }, labelText, sel), labelText, sel };
  };
  const startChoice = choice('start', ['front', 'rear']), orderChoice = choice('order', ['ltr', 'rtl']);
  const orientEl = h('div', { class: 'pk-orient', hidden: true }, startChoice.el, orderChoice.el);
  const body = h('div', { class: 'pk-body', hidden: true }, pack, h('div', { class: 'pk-side' }, read, key, orientEl, h('div', { class: 'pk-notes' }, staleEl, noteEl)));
  const empty = h('p', { class: 'note pk-empty', hidden: true }, NO_PACK);
  const failure = h('div', { class: 'pk-failure', hidden: true });
  const el = panel({ title: 'Pack', icon: 'battery', cls: 'bat-pack', side }, wait, failure, sum, body, empty);

  /* ---------- the tiles: built once per brick count, then only repainted */
  const layoutKey = (count) => `${count} ${orient.start} ${orient.order}`;
  function build(count) {
    const layout = packLayout(count, orient);
    if (!(rover >= 1 && rover <= count)) rover = 1;
    const tiles = new Array(count);
    const tile = (n) => (tiles[n - 1] = h('span', { class: 'pk-b', role: 'button', tabindex: n === rover ? '0' : '-1', 'aria-pressed': 'false', dataset: { n } }, String(n)));
    if (layout.kind === 'modules') {
      const strips = layout.modules.map((m) => {
        const lo = Math.min(...m.bricks), hi = Math.max(...m.bricks);
        const cap = h('span', { class: 'pk-cap', 'aria-hidden': 'true' }, layout.across ? `Module ${m.number} · ${m.n} bricks` : `${m.n} bricks`);
        return h('div', { class: 'pk-strip', role: 'group', 'aria-label': `Module ${m.number}, bricks ${lo} to ${hi}`, dataset: { module: m.number } }, layout.across ? cap : null, m.bricks.map(tile), layout.across ? null : cap);
      });
      replace(pack, h('span', { class: 'pk-end', 'aria-hidden': 'true' }, 'Front'), h('div', { class: 'pk-strips', style: { '--mods': layout.modules.length } }, strips), h('span', { class: 'pk-end', 'aria-hidden': 'true' }, 'Rear'),
        layout.mark ? h('span', { class: 'pk-flag' }, `${layout.mark[0].toUpperCase()}${layout.mark.slice(1)} layout`) : null);
      pack.setAttribute('aria-label', `Brick voltages, ${count} bricks in ${layout.modules.length} modules${layout.mark ? ` (${layout.mark} layout)` : ''}`);
      const w = orientWords(layout);
      startChoice.labelText.textContent = w.start.label;
      orderChoice.labelText.textContent = w.order.label;
      [...startChoice.sel.options].forEach((o) => { o.textContent = w.start[o.value]; });
      [...orderChoice.sel.options].forEach((o) => { o.textContent = w.order[o.value]; });
      startChoice.sel.value = orient.start;
      orderChoice.sel.value = orient.order;
    } else {
      replace(pack, h('div', { class: 'pk-seq' }, Array.from({ length: count }, (_, i) => tile(i + 1))));
      pack.setAttribute('aria-label', `Brick voltages, ${count} bricks`);
    }
    replace(noteEl, packNote(layout));
    orientEl.hidden = layout.kind !== 'modules';
    pack.classList.toggle('is-seq', layout.kind === 'sequence');
    pack.classList.toggle('is-across', layout.kind === 'modules' && layout.across);
    if (layout.kind === 'modules') { pack.dataset.layout = layout.id; pack.dataset.cells = layout.cells; } else { delete pack.dataset.layout; delete pack.dataset.cells; }
    built = { count, key: layoutKey(count), tiles, order: drawnOrder(layout) };
  }

  const readoutText = () => {
    const n = hovered ?? focused ?? selected;
    if (n == null || !last) return IDLE;
    const x = last.b.v[n - 1];
    if (!hasReading(x)) return `Brick ${n}: no reading`;
    return `Brick ${n}: ${v4(x)} V (${mvText((x - last.stats.avg) * 1000)})`;
  };
  const showReadout = () => { const t = readoutText(); if (read.textContent !== t) read.textContent = t; };

  // (what each tile is drawn as comes from brickTones)
  function paintTiles(tones) {
    for (const tile of tones.tiles) {
      const t = built.tiles[tile.n - 1], n = tile.n;
      if (!t) continue;
      const cls = ['pk-b'];
      let label;
      let k = null;
      if (tile.empty) {
        cls.push('is-empty');
        label = `Brick ${n}: no reading`;
      } else {
        const r = Math.round(tile.dMv);
        if (tile.side) { cls.push(tile.side); k = tile.k.toFixed(3); }
        if (tile.min) cls.push('is-min');
        if (tile.max) cls.push('is-max');
        label = `Brick ${n}: ${v4(tile.x)} V, ${r === 0 ? 'at the average' : `${Math.abs(r)} mV ${r > 0 ? 'above' : 'below'} average`}`;
      }
      if (selected === n) cls.push('is-on');
      const pressed = selected === n ? 'true' : 'false';
      if (t.getAttribute('aria-pressed') !== pressed) t.setAttribute('aria-pressed', pressed);
      const c = cls.join(' ');
      if (t.className !== c) t.className = c;
      if (t.getAttribute('aria-label') !== label) t.setAttribute('aria-label', label);
      setVars(t, { '--k': k });
    }
  }

  function paint() {
    clearTimeout(timer);
    if (!loaded) return;
    const b = now?.bricks || null;
    const nowMs = clock();
    const fresh = packFresh(now, nowMs);
    // current for 5 minutes after the last word: then it dims by itself, with no event to say so
    const rearm = () => { if (fresh && b) timer = setTimeout(paint, Math.max(1000, b.at_ms + PACK_STALE_MS - nowMs + 500)); };
    // nothing the card shows has changed (a delta of the speed or the position, say): nothing is built again, so a
    // reader's tooltip stays and the status line is not read out again
    if (!dirty && fresh === drawnFresh) { rearm(); return; }
    dirty = false;
    drawnFresh = fresh;
    wait.hidden = true;
    if (!b || !(b.count > 0)) {
      last = null;
      sum.hidden = body.hidden = true;
      empty.hidden = false;
      replace(side);
      return;
    }
    empty.hidden = true;
    sum.hidden = body.hidden = false;
    const tones = brickTones(b), { stats, scale } = tones;
    last = { b, stats, scale };
    replace(side, fresh ? h('span', { class: 'faint', title: formatDateTime(b.at_ms, tz, { now: nowMs }) }, 'Live') : h('span', { class: 'faint' }, 'Last known · ', agoEl(b.at_ms, tz)));
    const why = 'No reading';
    const cool = b.coolest_c, warm = b.warmest_c;
    const sensor = (t) => (t?.sensor != null ? `Sensor ${t.sensor}` : null);
    replace(sum,
      metric('Average', stats.avg, 'voltage', { size: 'sm', digits: 4, why, explain: stats.readings ? `of ${stats.readings} bricks` : null }),
      metric('Spread', stats.spreadMv == null ? null : mvEl(stats.spreadMv), null, { size: 'sm', why, explain: 'Highest minus lowest brick.' }),
      metric('Lowest', stats.lo?.v ?? null, 'voltage', { size: 'sm', digits: 4, why, explain: stats.lo ? `Brick ${stats.lo.n}` : null }),
      metric('Highest', stats.hi?.v ?? null, 'voltage', { size: 'sm', digits: 4, why, explain: stats.hi ? `Brick ${stats.hi.n}` : null }),
      metric('Coolest', cool?.value ?? null, 'temperature', { size: 'sm', digits: 1, why, explain: sensor(cool) }),
      metric('Warmest', warm?.value ?? null, 'temperature', { size: 'sm', digits: 1, why, explain: sensor(warm) }));
    if (!built || built.key !== layoutKey(b.count)) { build(b.count); selected = selected != null && selected <= b.count ? selected : null; }
    paintTiles(tones);
    loText.textContent = `−${scale} mV`;
    hiText.textContent = `+${scale} mV`;
    pack.classList.toggle('is-stale', !fresh);
    // what makes it not live, said (the live region is written only when its words change)
    const say = (key, ...parts) => {
      staleEl.hidden = false;
      if (staleKey === key) return;
      staleKey = key;
      replace(staleEl, ...parts);
    };
    if (!stats.readings) say(`none ${b.at_ms}`, 'No current readings: last sent ', agoEl(b.at_ms, tz), '.');
    else if (!fresh) {
      const asleep = now.state === 'asleep';
      say(`${asleep ? 'asleep' : 'old'} ${b.at_ms}`, asleep ? 'The car is asleep: these are the voltages it sent last, ' : 'Not live: the car sent these ', agoEl(b.at_ms, tz), '.');
    } else {
      staleEl.hidden = true;
      staleKey = null;
    }
    showReadout();
    rearm();
  }
  ctx.onCleanup(() => clearTimeout(timer));

  /* ---------- live: the car's Now */
  function apply(d) {
    if (!now) return;
    for (const k of ['state', 'stale', 'at_ms']) {
      if (!(k in d) || now[k] === d[k]) continue;
      now[k] = d[k];
      if (k !== 'at_ms') dirty = true; // (the Now's own time is not on the card)
    }
    if (!('bricks' in d)) return;
    const nb = d.bricks, held = now.bricks;
    if (nb === null) { if (held) dirty = true; now.bricks = null; }
    else if (nb && typeof nb === 'object') {
      // (older than what the read gave: the read came after it was sent)
      if (held && nb.at_ms != null && held.at_ms != null && nb.at_ms < held.at_ms) return;
      now.bricks = held ? merge(held, nb) : nb;
      dirty = true;
    }
  }
  ctx.events('now', (ev) => {
    if (ev.data?.car !== cid || !ev.data.now) return;
    if (!loaded) { if (!failed) pending.push(ev.data.now); return; }
    if (!now) return;
    apply(ev.data.now);
    paint(); // (does nothing when apply changed nothing the card shows)
  });

  /* ---------- the pointer: the brick under it, a tap or click keeps one */
  const tileOf = (e) => e.target?.closest?.('.pk-b') || null;
  const numberOf = (t) => (t ? Number(t.dataset.n) : null);
  ctx.on(pack, 'pointerover', (e) => {
    const n = numberOf(tileOf(e));
    if (n == null || n === hovered) return;
    hovered = n;
    showReadout();
  });
  ctx.on(pack, 'pointerleave', () => { hovered = null; showReadout(); });
  // a tap, a click, Enter or Space keeps a brick (the same again lets it go)
  const keep = (n) => {
    const mark = (k, on) => {
      const t = built?.tiles[k - 1];
      if (!t) return;
      t.classList.toggle('is-on', on);
      t.setAttribute('aria-pressed', on ? 'true' : 'false');
    };
    if (selected != null) mark(selected, false);
    selected = selected === n ? null : n;
    if (selected == null) KEPT.delete(cid); else KEPT.set(cid, selected);
    hovered = focused = null;
    if (selected != null) mark(selected, true);
    showReadout();
  };
  ctx.on(pack, 'click', (e) => {
    const n = numberOf(tileOf(e));
    if (n != null) keep(n);
  });

  /* ---------- the keyboard: one tab stop, the arrows along the drawn order (the series order for the default numbering) */
  const rove = (n) => {
    if (n === rover) return;
    built?.tiles[rover - 1]?.setAttribute('tabindex', '-1');
    rover = n;
    built?.tiles[n - 1]?.setAttribute('tabindex', '0');
  };
  ctx.on(pack, 'focusin', (e) => {
    const n = numberOf(tileOf(e));
    if (n == null) return;
    rove(n);
    focused = n;
    showReadout();
  });
  ctx.on(pack, 'focusout', (e) => {
    if (!tileOf(e)) return;
    focused = null;
    showReadout();
  });
  ctx.on(pack, 'keydown', (e) => {
    const n = numberOf(tileOf(e));
    if (n == null || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); keep(n); return; }
    if (!['ArrowUp', 'ArrowLeft', 'ArrowDown', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
    e.preventDefault();
    // along the drawn order, so the arrows go the way the map does for each numbering choice
    const to = arrowTarget(built?.order || [], n, e.key);
    if (to != null) built.tiles[to - 1].focus();
  });

  /* ---------- the choice of numbering: kept for this car in this browser, drawn again at once */
  const chose = () => {
    orient = saveOrient(cid, { start: startChoice.sel.value, order: orderChoice.sel.value });
    hovered = focused = null;
    dirty = true;
    paint();
  };
  ctx.on(startChoice.sel, 'change', chose);
  ctx.on(orderChoice.sel, 'change', chose);

  /* ---------- the first draw */
  const draw = async (p) => {
    try {
      const n = await p;
      if (!ctx.alive()) return;
      now = { state: n?.state ?? null, stale: n?.stale === true, at_ms: n?.at_ms ?? null, bricks: n?.bricks ?? null };
      loaded = true;
      failed = false;
      failure.hidden = true;
      for (const d of pending) apply(d);
      pending = [];
      dirty = true;
      paint();
    } catch (e) {
      if (e?.name === 'AbortError' || !ctx.alive()) return;
      // (the card says it could not be loaded; the rest of the page goes on)
      // (the events that come while it shows the error are not kept: the read it asks for next is newer than them)
      failed = true;
      pending = [];
      wait.hidden = sum.hidden = body.hidden = empty.hidden = true;
      failure.hidden = false;
      replace(failure, errorState(e, { compact: true, home: false, retry: () => { failed = false; failure.hidden = true; wait.hidden = false; draw(ctx.api.get(`cars/${encodeURIComponent(cid)}/now`)); } }));
    }
  };
  return { el, ready: draw(nowP) };
}
