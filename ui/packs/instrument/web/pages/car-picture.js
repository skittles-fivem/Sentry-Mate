// A car's top-down picture on the Overview's Vehicle view (pages/car-vehicle.js) and on Settings: Cars, and the drawn car
// that stands in for it. A picture is an admin's own (GET cars/{car}/picture, kept by the server with its crop box); the
// car's detail says whether there is one (`picture: { etag, width, height, crop }`). The page loads it only once its
// Vehicle view is first drawn (never on the fleet pages), by an address that carries its etag (`?v=`): the browser
// keeps the bytes between visits and asks again each time (`private, no-cache`, a 304 when nothing changed), and a new
// picture has a new address, so it replaces the old one at once. Until it has loaded, and when it cannot (the file is
// gone, the server is not reached), the drawn car is shown, painted in the car's colour (pages/car-paint.js); a
// picture that failed is not asked for again while the page stays open, until its etag changes; opening the page
// again (retryPicture) asks again.
//
// The picture is laid in a nested <svg> whose viewBox is the crop box in the picture's own pixels, over the drawing's
// 0 0 260 560, so the box fills the drawing exactly and everything drawn over it keeps its place (pages/car-picture-math.js).

import { svg } from '../shared/dom.js';
import { url as apiUrl } from '../shared/api.js';
import { VIEW, GEOM, viewBoxOf } from './car-picture-math.js';

/** The address of a car's picture of that etag. */
export const pictureUrl = (cid, etag) => apiUrl(`cars/${encodeURIComponent(cid)}/picture`, { v: etag });

// car id -> { etag, url, state: 'loading' | 'ready' | 'failed', waiting: Set of callbacks }
const kept = new Map();

/**
 * The picture of a car `{ id, picture }` as the drawing needs it, `{ url, W, H, crop, etag }`: null when the car has
 * none, and while it is loading or when it failed (the drawn car stands in). The first call for an etag starts the
 * load; `onReady` is called once when it has loaded or failed (a page passes the same function on every draw: it is kept once).
 */
export function pictureFor(car, onReady = null) {
  const p = car?.picture;
  if (!p?.etag) { if (car?.id != null) kept.delete(car.id); return null; }
  let k = kept.get(car.id);
  if (!k || k.etag !== p.etag) {
    k = { etag: p.etag, url: pictureUrl(car.id, p.etag), state: 'loading', waiting: new Set() };
    kept.set(car.id, k);
    const mine = k;
    const done = (ok) => {
      if (kept.get(car.id) !== mine) return;
      mine.state = ok ? 'ready' : 'failed';
      const waiting = [...mine.waiting];
      mine.waiting.clear();
      // on a failure too: the view is drawn again to say so (its note), and nothing else may come to redraw it
      for (const f of waiting) { try { f(); } catch { /* a page that is gone */ } }
    };
    try {
      const img = new Image();
      img.decoding = 'async';
      img.src = mine.url;
      (typeof img.decode === 'function' ? img.decode() : new Promise((res, rej) => { img.onload = res; img.onerror = rej; })).then(() => done(true), () => done(false));
    } catch { done(false); }
  }
  if (k.state === 'loading' && onReady) k.waiting.add(onReady);
  if (k.state !== 'ready') return null;
  return { url: k.url, W: p.width, H: p.height, crop: p.crop, etag: p.etag };
}

/** `none` (the car has no picture), `loading`, `ready` or `failed`: what the Vehicle view says of it. */
export function pictureState(car) {
  if (!car?.picture?.etag) return 'none';
  const k = kept.get(car.id);
  return k && k.etag === car.picture.etag ? k.state : 'loading';
}

/** Forgets what is kept of a car's picture (after it was changed or removed here). */
export function forgetPicture(cid) { kept.delete(cid); }

/** When a page is opened: a picture that failed before is asked for again (one that is loading or loaded is kept). */
export function retryPicture(cid) { if (kept.get(cid)?.state === 'failed') kept.delete(cid); }

/**
 * The picture in the drawing's frame: a nested <svg> over 0 0 260 560 whose viewBox is the crop box, with the
 * picture's own pixels as its coordinates. `p`: `{ url, W, H, crop }`.
 */
export function pictureLayer(p, attrs = {}) {
  return svg('svg', { class: 'veh-pic', x: 0, y: 0, width: VIEW.w, height: VIEW.h, viewBox: viewBoxOf(p.crop, p.W, p.H), preserveAspectRatio: 'none', ...attrs },
    svg('image', { class: 'veh-pic-img', href: p.url, x: 0, y: 0, width: p.W, height: p.H, preserveAspectRatio: 'none' }));
}

/** The drawn car's mirrors (under its wheels). */
export function drawnMirrors() {
  return [svg('ellipse', { class: 'veh-mirror', cx: 30, cy: 196, rx: 12, ry: 7 }), svg('ellipse', { class: 'veh-mirror', cx: 230, cy: 196, rx: 12, ry: 7 })];
}

/**
 * The drawn car's body, its glass and (when `labels`) its end labels (over its wheels): what a picture takes the place
 * of.
 */
export function drawnBody({ labels = true } = {}) {
  return [
    svg('path', { class: 'veh-body', d: 'M130 16 C178 16 206 28 213 62 L219 118 C222 160 217 205 215 245 L215 400 C219 440 222 474 216 506 C208 536 182 546 130 546 C78 546 52 536 44 506 C38 474 41 440 45 400 L45 245 C43 205 38 160 41 118 L47 62 C54 28 82 16 130 16Z' }),
    svg('path', { class: 'veh-glass', d: 'M62 168 Q130 140 198 168 L192 206 Q130 192 68 206Z' }),
    svg('path', { class: 'veh-glass veh-glass--roof', d: 'M68 206 Q130 192 192 206 L194 392 Q130 404 66 392Z' }),
    svg('path', { class: 'veh-glass', d: 'M70 432 Q130 446 190 432 L196 470 Q130 490 64 470Z' }),
    labels ? svg('text', { class: 'veh-end', x: 130, y: 40, 'text-anchor': 'middle' }, 'FRONT · FRUNK') : null,
    labels ? svg('text', { class: 'veh-end', x: 130, y: 528, 'text-anchor': 'middle' }, 'TRUNK · REAR') : null,
  ];
}

// The end labels' size in the drawing's units (11 viewBox units, as .veh-end sets it), and the least a thumbnail shows
// them at, in px: below that they cannot be read, and the thumbnail leaves them out.
const END_LABEL_UNITS = 11;
const END_LABEL_MIN_PX = 10;

/**
 * A small drawing of the car for Settings: the picture (or the drawn car, painted `paint`) in its frame, the drawing's
 * outline over it when `outline` (the wheels, axles and the pack's box, as the Vehicle view puts them), at `width` px
 * (the drawing's own width: the frame's border is outside it). The end labels only where they come out at least
 * END_LABEL_MIN_PX (a thumbnail 237 px wide or more); a width that is a multiple of 13 (260:560 is 13:28) has a whole
 * height.
 */
export function carThumb({ picture = null, paint, outline = false, width = 104, label = null } = {}) {
  const labels = (width * END_LABEL_UNITS) / VIEW.w >= END_LABEL_MIN_PX;
  return svg('svg', { class: ['pic-thumb', picture ? 'has-picture' : 'is-painted'], viewBox: `0 0 ${VIEW.w} ${VIEW.h}`, width, height: Math.round((width * VIEW.h) / VIEW.w),
    role: label ? 'img' : null, 'aria-label': label, 'aria-hidden': label ? null : 'true', focusable: 'false', vars: paint ? { '--veh-paint': paint.hex, '--veh-ink': paint.ink } : null },
  picture ? pictureLayer(picture) : [drawnMirrors(), drawnBody({ labels })], outline ? outlineLayer() : null);
}

/**
 * The drawing's own parts as an outline over a picture (0 0 260 560): the wheels, the axles, the motors, the pack's box
 * and the charge port, where the Vehicle view puts them, so a picture can be moved until its car lies under them.
 */
export function outlineLayer() {
  const r = (g, cls) => svg('rect', { class: cls, x: g.x, y: g.y, width: g.w ?? g.width, height: g.h ?? g.height, rx: 7 });
  return svg('g', { class: 'pic-outline', 'aria-hidden': 'true' },
    GEOM.axles.map(([x1, y1, x2, y2]) => svg('line', { class: 'pic-ol pic-ol--axle', x1, y1, x2, y2 })),
    GEOM.wheels.map((g) => r(g, 'pic-ol pic-ol--wheel')),
    GEOM.motors.map((g) => r(g, 'pic-ol pic-ol--motor')),
    r(GEOM.pack, 'pic-ol pic-ol--pack'),
    svg('circle', { class: 'pic-ol pic-ol--port', cx: GEOM.port.x, cy: GEOM.port.y, r: GEOM.port.r }),
    svg('text', { class: 'pic-ol-text', x: VIEW.w / 2, y: 30, 'text-anchor': 'middle' }, 'FRONT'),
    svg('path', { class: 'pic-ol pic-ol--arrow', d: 'M130 46 L130 62 M124 54 L130 46 L136 54' }));
}
