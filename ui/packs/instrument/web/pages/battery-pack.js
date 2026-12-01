// The Pack card of Battery (/cars/{car}/battery): a top-down map of the battery pack with the voltage of every brick.
// A Model 3/Y long range pack has 96 bricks in four modules of 25, 23, 25 and 23, drawn as four tall strips side by
// side, each a single column of tiles in series order (bricks 1-25, 26-48, 49-73, 74-96), with the pack's front and
// rear marked on its outline. Each tile is coloured by its distance from the pack's average (blue below, red above,
// the scale in mV), the lowest and highest brick are outlined, and pointing at, tapping or focusing a brick says its
// number and voltage. From the keyboard the tiles are one tab stop: the arrows, Home and End move along the series
// order, Enter or Space keeps a brick. Any other pack size is a plain numbered sequence, since no layout of it is known.
// What the map says and does not say: the bricks are in series order by number. Which end of a module faces the front
// and the order of the modules across the pack are not known, so the number is on every tile. The car gives no
// temperature per brick, only its coolest and warmest sensor, which the summary shows.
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
import { PACK_STALE_MS, packLayout, brickStats, scaleOf, toneOf, packFresh, mvText } from './battery-pack-math.js';

export * from './battery-pack-math.js';

const IDLE = 'Point at, tap or focus a brick for its voltage.';
const NO_PACK = 'No brick voltages yet: the car sends them on its CAN bus (SMO) while it is awake.';
const NOTE_STRIPS = 'Bricks are in series order by number. Which end of a module faces the front, and the order of the modules across the pack, are not known. The pack reports only its coolest and warmest temperature sensor.';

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
  let hovered = null, focused = null, selected = null, rover = 1, timer = 0;
  let dirty = true, drawnFresh = null, staleKey = null; // what the card drew: again only when the bricks, the state or the age changed
  let built = null; // { count, tiles }: the tiles by brick (index = number - 1)
  let last = null; // { b, stats, scale } as drawn, for the readout

  const side = h('span', { class: 'panel-side' });
  const wait = h('div', { class: 'skel skel--block', 'aria-hidden': 'true' });
  const sum = h('div', { class: 'pk-sum', hidden: true });
  const read = h('p', { class: 'pk-read', 'aria-live': 'polite' }, IDLE);
  const pack = h('div', { class: 'pk-pack', role: 'group' });
  const loText = h('span'), hiText = h('span');
  const key = h('div', { class: 'pk-key' },
    h('span', { class: 'pk-scale' }, loText, h('i', { class: 'pk-ramp', 'aria-hidden': 'true' }), h('span', { class: 'pk-mid' }, '0'), hiText),
    h('span', { class: 'pk-sw' }, h('i', { class: 'pk-swatch is-min' }), 'Lowest'),
    h('span', { class: 'pk-sw' }, h('i', { class: 'pk-swatch is-max' }), 'Highest'),
    h('span', { class: 'pk-sw' }, h('i', { class: 'pk-swatch is-empty' }), 'No reading'));
  const staleEl = h('p', { class: 'note pk-stale', role: 'status', hidden: true });
  const noteEl = h('p', { class: 'note pk-note' }, NOTE_STRIPS);
  const body = h('div', { class: 'pk-body', hidden: true }, read, pack, key, h('div', { class: 'pk-notes' }, staleEl, noteEl));
  const empty = h('p', { class: 'note pk-empty', hidden: true }, NO_PACK);
  const failure = h('div', { class: 'pk-failure', hidden: true });
  const el = panel({ title: 'Pack', icon: 'battery', cls: 'bat-pack', side }, wait, failure, sum, body, empty);

  /* ---------- the tiles: built once per brick count, then only repainted */
  function build(count) {
    const layout = packLayout(count);
    if (!(rover >= 1 && rover <= count)) rover = 1;
    const tiles = new Array(count);
    const tile = (n) => (tiles[n - 1] = h('span', { class: 'pk-b', role: 'button', tabindex: n === rover ? '0' : '-1', 'aria-pressed': 'false', dataset: { n } }, String(n)));
    if (layout.kind === 'strips') {
      const strips = layout.strips.map((ns, i) => h('div', { class: 'pk-strip', role: 'group', 'aria-label': `Module ${i + 1}, bricks ${ns[0]} to ${ns[ns.length - 1]}` }, ns.map(tile)));
      replace(pack, h('span', { class: 'pk-end', 'aria-hidden': 'true' }, 'Front'), h('div', { class: 'pk-strips' }, strips), h('span', { class: 'pk-end', 'aria-hidden': 'true' }, 'Rear'));
      pack.setAttribute('aria-label', `Brick voltages, ${count} bricks in ${layout.strips.length} modules`);
      replace(noteEl, NOTE_STRIPS);
    } else {
      replace(pack, h('div', { class: 'pk-seq' }, Array.from({ length: count }, (_, i) => tile(i + 1))));
      pack.setAttribute('aria-label', `Brick voltages, ${count} bricks`);
      replace(noteEl, `Drawn in series order; this pack’s layout (${count} bricks) is not known. The pack reports only its coolest and warmest temperature sensor.`);
    }
    pack.classList.toggle('is-seq', layout.kind === 'sequence');
    built = { count, tiles };
  }

  const readoutText = () => {
    const n = hovered ?? focused ?? selected;
    if (n == null || !last) return IDLE;
    const x = last.b.v[n - 1];
    if (!hasReading(x)) return `Brick ${n}: no reading`;
    return `Brick ${n}: ${v4(x)} V (${mvText((x - last.stats.avg) * 1000)})`;
  };
  const showReadout = () => { const t = readoutText(); if (read.textContent !== t) read.textContent = t; };

  function paintTiles(b, stats, scale) {
    const spread = stats.readings > 1 && stats.hi.v > stats.lo.v;
    for (let i = 0; i < built.count; i++) {
      const t = built.tiles[i], x = b.v[i], n = i + 1;
      const cls = ['pk-b'];
      let label;
      let k = null;
      if (!hasReading(x)) {
        cls.push('is-empty');
        label = `Brick ${n}: no reading`;
      } else {
        const d = (x - stats.avg) * 1000, tone = toneOf(d, scale), r = Math.round(d);
        if (tone.side) { cls.push(tone.side); k = tone.k.toFixed(3); }
        if (spread && stats.lo.n === n) cls.push('is-min');
        if (spread && stats.hi.n === n) cls.push('is-max');
        label = `Brick ${n}: ${v4(x)} V, ${r === 0 ? 'at the average' : `${Math.abs(r)} mV ${r > 0 ? 'above' : 'below'} average`}`;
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
    const stats = brickStats(b.v), scale = scaleOf(stats);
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
    if (!built || built.count !== b.count) { build(b.count); selected = selected != null && selected <= b.count ? selected : null; }
    paintTiles(b, stats, scale);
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
    hovered = focused = null;
    if (selected != null) mark(selected, true);
    showReadout();
  };
  ctx.on(pack, 'click', (e) => {
    const n = numberOf(tileOf(e));
    if (n != null) keep(n);
  });

  /* ---------- the keyboard: one tab stop, the arrows along the series order */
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
    const count = built?.count || 0;
    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); keep(n); return; }
    const to = { ArrowUp: n - 1, ArrowLeft: n - 1, ArrowDown: n + 1, ArrowRight: n + 1, Home: 1, End: count }[e.key];
    if (to == null) return;
    e.preventDefault();
    if (to >= 1 && to <= count) built.tiles[to - 1].focus();
  });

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
