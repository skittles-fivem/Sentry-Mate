// Settings: Cars, "Top-down picture": reading a picture in the browser, saving it again, and the dialog that fits it to the drawing.
//
// Every picture is read here (`readPicture`: the browser decodes it, turns it upright by its EXIF orientation, and scales it down to
// at most 1600 pixels on its long side) and saved again (`encodePicture`: WebP, else JPEG or a small PNG, under the server's 1 MiB),
// which leaves every tag of the file behind (its location, its camera, its software). The server checks and cleans the file again
// and never relies on this. A file over 25 MB or over 12000 pixels on a side is not even tried.
//
// The fit dialog (`openFit`) shows the picture in a frame of the drawing's shape (13 wide to 28 high) with the drawing's own parts
// outlined over it (the wheels, the axles, the motors, the pack's box, the charge port), and the person moves and zooms the picture
// until the car in it lies under them: drag it, the mouse wheel or a pinch zooms at the pointer, the arrow keys move it, + and -
// zoom, R turns it a quarter, 0 starts again. What is saved is the crop box (pages/car-picture-math.js): the part of the picture
// the drawing shows. Everything the dialog does is also a visible button.

import { h } from '../shared/dom.js';
import { openDialog } from '../core/dialog.js';
import { outlineLayer } from './car-picture.js';
import { fitCrop, validCrop, zoomAt, zoomTo, zoomOf, zoomRange, pan, cropToView, savedSize, sizeProblem, SAVE_TRIES, LIMITS, VIEW } from './car-picture-math.js';

/** An error with words for the person. */
export class PictureError extends Error {
  constructor(words) { super(words); this.words = words; }
}

const canvasOf = (w, hh) => { const c = document.createElement('canvas'); c.width = w; c.height = hh; return c; };
const toBlob = (c, type, q) => new Promise((res) => c.toBlob(res, type, q));

/**
 * A file the person chose as a canvas: upright, at most `LIMITS.longSide` on its long side. Throws a PictureError for a file
 * that is too big, that the browser cannot read, or that the server would refuse by its size.
 */
export async function readPicture(file) {
  if (file.size > LIMITS.fileBytes) throw new PictureError('That file is over 25 MB. Use a screenshot or a smaller picture.');
  let bmp;
  try {
    bmp = await createImageBitmap(file, { imageOrientation: 'from-image' });
  } catch {
    try { bmp = await createImageBitmap(file); } catch { throw new PictureError('This browser cannot read that file as a picture. Use a PNG, JPEG or WebP file.'); }
  }
  try {
    if (bmp.width > LIMITS.decodeSide || bmp.height > LIMITS.decodeSide) throw new PictureError('That picture is over 12000 pixels on a side. Use a screenshot or a smaller picture.');
    const [w, hh] = savedSize(bmp.width, bmp.height);
    const why = sizeProblem(w, hh);
    if (why) throw new PictureError(why);
    const c = canvasOf(w, hh);
    c.getContext('2d').drawImage(bmp, 0, 0, w, hh);
    return c;
  } finally { bmp.close?.(); }
}

/** A canvas as it is, or scaled to at most `long` on its long side. */
function scaled(c, long) {
  const [w, hh] = savedSize(c.width, c.height, long);
  if (w === c.width && hh === c.height) return c;
  const out = canvasOf(w, hh);
  out.getContext('2d').drawImage(c, 0, 0, w, hh);
  return out;
}

/** A canvas on white (JPEG has no transparency). */
function opaque(c) {
  const out = canvasOf(c.width, c.height);
  const g = out.getContext('2d');
  g.fillStyle = '#fff';
  g.fillRect(0, 0, out.width, out.height);
  g.drawImage(c, 0, 0);
  return out;
}

/**
 * The picture to send: `{ blob, width, height }`, WebP at 0.85 under the server's 1 MiB, else smaller and lower (SAVE_TRIES). A
 * browser that cannot write WebP (it gives a PNG instead) sends that PNG when it is small enough (it keeps transparency), else a
 * JPEG on white. Throws a PictureError when nothing fits.
 */
export async function encodePicture(canvas) {
  for (const [q, long] of SAVE_TRIES) {
    const c = scaled(canvas, long);
    let blob = await toBlob(c, 'image/webp', q);
    if (blob && blob.type !== 'image/webp') {
      if (blob.type === 'image/png' && blob.size <= LIMITS.bytes) return { blob, width: c.width, height: c.height };
      blob = await toBlob(opaque(c), 'image/jpeg', q);
    }
    if (blob && blob.size <= LIMITS.bytes) return { blob, width: c.width, height: c.height };
  }
  throw new PictureError('The picture is too large to save, even made smaller. Try a simpler one.');
}

/** A quarter turn clockwise. */
function turned(c) {
  const out = canvasOf(c.height, c.width);
  const g = out.getContext('2d');
  g.translate(out.width, 0);
  g.rotate(Math.PI / 2);
  g.drawImage(c, 0, 0);
  return out;
}

/** A loaded image as a canvas (a picture the server holds, to turn it). */
async function canvasFromImage(img) {
  await img.decode?.().catch(() => {});
  if (!img.naturalWidth || !img.naturalHeight) throw new Error('the picture did not load');
  const c = canvasOf(img.naturalWidth, img.naturalHeight);
  c.getContext('2d').drawImage(img, 0, 0);
  return c;
}

const num = (n) => (+n.toFixed(6)).toString();
export const cropText = (c) => `${num(c.x)},${num(c.y)},${num(c.w)},${num(c.h)}`;

/**
 * The fit dialog. `canvas`: a picture just chosen (then saving sends it), or null to adjust the one the server holds
 * (`url`, `width`, `height`, `crop`; saving moves the crop box, unless the picture was turned). `save({ blob, width,
 * height, crop })` or `save({ crop })` answers `{ ok: true }` or `{ ok: false, words }` (the dialog stays open with the
 * words). Resolves true when saved.
 */
export function openFit({ canvas = null, url = null, width = null, height = null, crop = null, save, title = 'Fit the picture to the car' }) {
  let work = canvas;                 // the picture as a canvas, once there is one (always for a chosen file)
  let W = canvas ? canvas.width : width, H = canvas ? canvas.height : height;
  let view = crop && !canvas ? crop : fitCrop(W, H);
  let changed = !!canvas;            // a new file, or turned: saving sends the picture
  let blobUrl = null;
  const img = h('img', { class: 'pic-fit-img', alt: '' });
  const overSvg = (() => {
    const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    s.setAttribute('class', 'pic-fit-over');
    s.setAttribute('viewBox', `0 0 ${VIEW.w} ${VIEW.h}`);
    s.setAttribute('aria-hidden', 'true');
    s.append(outlineLayer());
    return s;
  })();
  const status = h('p', { class: 'pic-status', role: 'status', 'aria-live': 'polite' });
  // a message in the status line, brought into view (on a phone the dialog's body scrolls and the line may be below the fold)
  const warn = (words) => { status.textContent = words; status.scrollIntoView?.({ block: 'nearest' }); };
  const frame = h('div', { class: 'pic-frame', tabindex: '0', role: 'group',
    'aria-label': 'The picture in the car’s frame. Arrow keys move it, plus and minus zoom, R turns it, 0 starts again.' }, img, overSvg);
  const zoom = h('input', { class: 'pic-zoom', type: 'range', min: '0', max: '1', step: '0.01', 'aria-label': 'Zoom', value: '0' });
  const overlays = h('input', { type: 'checkbox', checked: true, 'aria-label': 'Show the car’s parts over the picture' });

  const setImage = (src) => { img.src = src; img.decode?.().then(() => apply(), () => { warn('The picture could not be shown.'); }); };
  if (canvas) showCanvas(canvas); else setImage(url);
  function showCanvas(c) {
    c.toBlob((b) => {
      if (!b || (work && c !== work)) return; // (turned again meanwhile: the pictures may be made in any order)
      if (blobUrl) URL.revokeObjectURL(blobUrl);
      blobUrl = URL.createObjectURL(b);
      setImage(blobUrl);
    }, 'image/png');
  }

  function range() { return zoomRange(W, H); }
  const toSlider = (z) => { const [lo, hi] = range(); return (Math.log(z) - Math.log(lo)) / (Math.log(hi) - Math.log(lo)); };
  const fromSlider = (s) => { const [lo, hi] = range(); return Math.exp(Math.log(lo) + s * (Math.log(hi) - Math.log(lo))); };

  /** Puts the picture in the frame as the crop box says. */
  function apply() {
    const fw = frame.clientWidth, fh = frame.clientHeight;
    if (!fw || !fh) return;
    const v = cropToView(view, fw, fh, W, H);
    img.style.setProperty('width', `${v.iw}px`);
    img.style.setProperty('height', `${v.ih}px`);
    img.style.setProperty('transform', `translate(${v.ix}px, ${v.iy}px)`);
    const z = zoomOf(view, W, H);
    zoom.value = String(Math.min(1, Math.max(0, toSlider(z))));
    status.textContent = `Zoom ${z.toFixed(2)}×`;
  }
  const set = (next) => { view = next; apply(); };
  const reset = () => set(fitCrop(W, H));

  /* ---- the pointer: one finger or the mouse drags, two fingers pinch, the wheel zooms at the pointer */
  const down = new Map();
  let drag = null;
  const frac = (e) => { const r = frame.getBoundingClientRect(); return [(e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height]; };
  frame.addEventListener('pointerdown', (e) => {
    if (e.button > 0) return;
    frame.setPointerCapture?.(e.pointerId);
    down.set(e.pointerId, { x: e.clientX, y: e.clientY });
    drag = { start: view, pts: new Map(down) };
    frame.focus({ preventScroll: true });
  });
  frame.addEventListener('pointermove', (e) => {
    if (!down.has(e.pointerId) || !drag) return;
    down.set(e.pointerId, { x: e.clientX, y: e.clientY });
    const r = frame.getBoundingClientRect();
    if (down.size === 1) {
      const p0 = drag.pts.get(e.pointerId);
      if (!p0) return;
      set(pan(drag.start, -(e.clientX - p0.x) / r.width, -(e.clientY - p0.y) / r.height));
    } else if (down.size === 2) {
      const [a, b] = [...down.values()], [a0, b0] = [...drag.pts.values()];
      const d0 = Math.hypot(a0.x - b0.x, a0.y - b0.y), d1 = Math.hypot(a.x - b.x, a.y - b.y);
      if (d0 < 8) return;
      const mid = [((a.x + b.x) / 2 - r.left) / r.width, ((a.y + b.y) / 2 - r.top) / r.height];
      set(zoomAt(drag.start, d1 / d0, mid[0], mid[1], W, H));
    }
  });
  const up = (e) => {
    down.delete(e.pointerId);
    drag = down.size ? { start: view, pts: new Map(down) } : null;
  };
  frame.addEventListener('pointerup', up);
  frame.addEventListener('pointercancel', up);
  frame.addEventListener('wheel', (e) => {
    e.preventDefault();
    const [fx, fy] = frac(e);
    set(zoomAt(view, Math.exp(-e.deltaY * (e.deltaMode === 1 ? 0.05 : 0.0015)), fx, fy, W, H));
  }, { passive: false });

  /* ---- the keyboard */
  // one turn at a time: a second press while the first is still reading the picture waits for it, so two presses turn it twice
  let turning = Promise.resolve();
  const turn = () => (turning = turning.then(turnNow));
  async function turnNow() {
    try {
      work ||= await canvasFromImage(img);
    } catch { warn('This picture cannot be turned here.'); return; }
    work = turned(work);
    [W, H] = [work.width, work.height];
    changed = true;
    showCanvas(work);
    view = fitCrop(W, H);
    apply();
  }
  frame.addEventListener('keydown', (e) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const step = e.shiftKey ? 0.1 : 0.01;
    const moves = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] };
    if (moves[e.key]) { e.preventDefault(); set(pan(view, ...moves[e.key])); return; }
    if (e.key === '+' || e.key === '=') { e.preventDefault(); set(zoomAt(view, 1.1, 0.5, 0.5, W, H)); } else if (e.key === '-' || e.key === '_') { e.preventDefault(); set(zoomAt(view, 1 / 1.1, 0.5, 0.5, W, H)); } else if (e.key === 'r' || e.key === 'R') { e.preventDefault(); turn(); } else if (e.key === '0') { e.preventDefault(); reset(); }
  });
  zoom.addEventListener('input', () => set(zoomTo(view, fromSlider(+zoom.value), W, H)));
  overlays.addEventListener('change', () => overSvg.classList.toggle('is-off', !overlays.checked));
  const ro = typeof ResizeObserver === 'function' ? new ResizeObserver(() => apply()) : null;
  ro?.observe(frame);

  const btn = (label, fn, extra = {}) => h('button', { class: 'btn btn--sm', type: 'button', onclick: fn, ...extra }, label);
  const body = h('div', { class: 'pic-fit' },
    h('p', { class: 'form-hint' }, 'Move and zoom the picture until the car in it lies under the outlines of its wheels and battery. The readings of the Overview are drawn there. Front is at the top.'),
    frame,
    h('div', { class: 'pic-tools' },
      btn('−', () => set(zoomAt(view, 1 / 1.25, 0.5, 0.5, W, H)), { 'aria-label': 'Zoom out' }), zoom,
      btn('+', () => set(zoomAt(view, 1.25, 0.5, 0.5, W, H)), { 'aria-label': 'Zoom in' }),
      btn('Turn 90°', () => turn()), btn('Start again', () => reset()),
      h('label', { class: 'pic-check' }, overlays, ' Outlines')),
    status);

  return new Promise((resolve) => {
    openDialog({
      title, body, wide: true,
      actions: [
        { label: 'Cancel', value: false },
        { label: 'Save', value: true, kind: 'primary', onClick: async () => {
          const why = validCrop(view, W, H);
          if (why) { warn(why); return false; }
          let res;
          try {
            if (changed) {
              const e = await encodePicture(work);
              res = await save({ blob: e.blob, width: e.width, height: e.height, crop: view });
            } else {
              res = await save({ crop: view });
            }
          } catch (err) {
            res = { ok: false, words: err instanceof PictureError ? err.words : 'The picture could not be saved.' };
          }
          if (!res?.ok) { warn(res?.words || 'The picture could not be saved.'); return false; }
          return true;
        } },
      ],
    }).then((v) => {
      ro?.disconnect();
      if (blobUrl) URL.revokeObjectURL(blobUrl);
      resolve(v === true);
    });
    // the dialog's own size is known once it is open
    requestAnimationFrame(() => apply());
    setTimeout(apply, 60);
  });
}
