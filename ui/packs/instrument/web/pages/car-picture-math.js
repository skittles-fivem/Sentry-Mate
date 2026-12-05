// The figures behind a car's top-down picture, with no page code in them: the crop box (which part of the picture the
// car's 260 by 560 top-down drawing shows, the one Settings: Cars fits a picture to), how a picture is fitted, zoomed and moved in it, and the sizes a picture may have.
// The rules are the server's (crates/engine/src/car_picture.rs) and the mock's (ui/devserver/mockapi/picture.py): a
// box is judged the same everywhere.
//
// The model. The picture is `W` by `H` pixels, upright. The crop box `{ x, y, w, h }` is in fractions of it (x, y its
// top left corner; w, h its size, 1 being the picture's own width or height) and has the drawing's shape, 13 wide to 28
// high, in the picture's own pixels: `w * W / (h * H) = 13 / 28`. The drawing's viewBox is `0 0 260 560`, so a
// picture goes in a nested <svg> whose viewBox is the crop box in picture pixels: the box fills the drawing exactly and
// every outline (tyres, motors, pack, charge port) keeps its place over the picture.

/** The drawing's size (its viewBox is `0 0 W H`) and shape. */
export const VIEW = Object.freeze({ w: 260, h: 560 });
export const ASPECT = 13 / 28;
/** How far a box's shape may differ from ASPECT, as a fraction of it. */
export const SLACK = 0.02;

/** What a picture may be (the server's rules). */
export const LIMITS = Object.freeze({
  minSide: 64, maxSide: 4096, maxPixels: 16_000_000, maxRatio: 6,
  bytes: 1 << 20,        // a body of the request: at most 1 MiB
  fileBytes: 25_000_000, // a file the page will try to read at all
  decodeSide: 12000,     // a picture the page will try to decode at all
  longSide: 1600,        // the page saves a picture at most this long (then 1200, then 1000, when it is over `bytes`)
});

/** The crop box's bounds (the server's): x and y within, w and h within. */
export const BOUNDS = Object.freeze({ pos: 16, minSize: 0.02, maxSize: 16 });
/** How far the page zooms, as a multiple of the whole picture in the drawing: out to half, in to eight times. */
export const ZOOM = Object.freeze({ min: 0.5, max: 8 });

/** Where the pack lies on the drawing (viewBox 0 0 260 560): under the glass roof, between the axles. */
export const PACK_BOX = Object.freeze({ x: 60, y: 140, width: 140, height: 256 });

/**
 * Where the drawing's own parts lie (viewBox 0 0 260 560), for the outline the picture is fitted against: the wheels,
 * the axles, the motors, the pack and the charge port.
 */
export const GEOM = Object.freeze({
  wheels: Object.freeze([
    Object.freeze({ key: 'fl', x: 26, y: 70, w: 22, h: 58 }), Object.freeze({ key: 'fr', x: 212, y: 70, w: 22, h: 58 }),
    Object.freeze({ key: 'rl', x: 26, y: 402, w: 22, h: 58 }), Object.freeze({ key: 'rr', x: 212, y: 402, w: 22, h: 58 }),
  ]),
  axles: Object.freeze([[48, 99, 100, 99], [160, 99, 212, 99], [48, 431, 92, 431], [168, 431, 212, 431]]),
  motors: Object.freeze([Object.freeze({ key: 'fm', x: 100, y: 80, w: 60, h: 38 }), Object.freeze({ key: 'rm', x: 92, y: 410, w: 76, h: 44 })]),
  pack: PACK_BOX,
  port: Object.freeze({ x: 46, y: 384, r: 6 }),
});

const finite = (n) => typeof n === 'number' && Number.isFinite(n);
const clamp = (v, a, b) => Math.max(a, Math.min(b, v));

/** The height of a box `w` wide in the drawing's shape, for a picture `W` by `H`. */
export const heightFor = (w, W, H) => (w * W * 28) / (13 * H);

/** The words for a picture's size that the server would refuse, or null. */
export function sizeProblem(W, H) {
  if (!finite(W) || !finite(H) || W < LIMITS.minSide || H < LIMITS.minSide || W > LIMITS.maxSide || H > LIMITS.maxSide || W * H > LIMITS.maxPixels) {
    return 'The picture must be 64 to 4096 pixels on each side, and at most 16 million pixels in all.';
  }
  if (Math.max(W, H) > LIMITS.maxRatio * Math.min(W, H)) return 'The picture must not be more than 6 times longer than it is wide, or the reverse.';
  return null;
}

/** The 13:28 box that holds the whole picture, centred on it. */
export function fitCrop(W, H) {
  const r = W / H;
  if (r >= ASPECT) {
    const h = r / ASPECT;
    return { x: 0, y: (1 - h) / 2, w: 1, h };
  }
  const w = ASPECT / r;
  return { x: (1 - w) / 2, y: 0, w, h: 1 };
}

/**
 * The words for a box the server would refuse for a picture `W` by `H` (the same rules, the same words), or null.
 */
export function validCrop(c, W, H) {
  if (!c || ![c.x, c.y, c.w, c.h].every(finite)) return 'x, y, w and h must be numbers.';
  if (Math.abs(c.x) > BOUNDS.pos || Math.abs(c.y) > BOUNDS.pos) return 'x and y must be from -16 to 16.';
  if (!(c.w > BOUNDS.minSize && c.w <= BOUNDS.maxSize && c.h > BOUNDS.minSize && c.h <= BOUNDS.maxSize)) return 'w and h must be over 0.02 and at most 16.';
  const shape = (c.w * W) / (c.h * H);
  if (Math.abs(shape / ASPECT - 1) > SLACK) return 'The box must be 13 wide to 28 high, as the drawing is.';
  if (!(c.x < 1 && c.x + c.w > 0 && c.y < 1 && c.y + c.h > 0)) return 'The box must cover some of the picture.';
  return null;
}

/** The box in the picture's own pixels: the nested <svg>'s viewBox text. */
export const viewBoxOf = (c, W, H) => `${+(c.x * W).toFixed(3)} ${+(c.y * H).toFixed(3)} ${+(c.w * W).toFixed(3)} ${+(c.h * H).toFixed(3)}`;

/** How far a box is zoomed: 1 holds the whole picture, 2 shows half its width. */
export function zoomOf(c, W, H) {
  return fitCrop(W, H).w / c.w;
}

/**
 * The box with the point `(fx, fy)` of the frame (0 to 1 across and down it) held in place while the box is `factor`
 * times closer (more than 1: closer; less: farther), the zoom kept within ZOOM. The picture's own point under that
 * place of the frame stays under it.
 */
export function zoomAt(c, factor, fx, fy, W, H) {
  const z = zoomOf(c, W, H);
  const [lo, hi] = zoomRange(W, H);
  const next = clamp(z * factor, lo, hi);
  const w = fitCrop(W, H).w / next;
  const h = heightFor(w, W, H);
  const px = c.x + fx * c.w, py = c.y + fy * c.h;
  return clampCrop({ x: px - fx * w, y: py - fy * h, w, h });
}

/** The zoom the page allows for a picture: ZOOM, and never a box over the server's size limit (a very long picture). */
export function zoomRange(W, H) {
  const fit = fitCrop(W, H);
  // (a thousandth over, so the size is never rounded up past the limit)
  return [Math.max(ZOOM.min, (fit.w / BOUNDS.maxSize) * 1.001, (fit.h / BOUNDS.maxSize) * 1.001), ZOOM.max];
}

/** The box set to a zoom (1: the whole picture) about the frame's middle. */
export function zoomTo(c, z, W, H) {
  return zoomAt(c, z / zoomOf(c, W, H), 0.5, 0.5, W, H);
}

/** The box moved by `dx`, `dy` frames (1 is a whole box's width or height). */
export function pan(c, dx, dy) {
  return clampCrop({ ...c, x: c.x + dx * c.w, y: c.y + dy * c.h });
}

/**
 * The box kept over the picture: at least a tenth of the box overlaps the picture across and down (a box bigger than
 * the picture, at least a tenth of the picture), so there is always some of the picture to take hold of.
 */
export function clampCrop(c) {
  const keep = (s) => Math.min(0.1 * s, 0.1);
  return { ...c, x: clamp(c.x, -c.w + keep(c.w), 1 - keep(c.w)), y: clamp(c.y, -c.h + keep(c.h), 1 - keep(c.h)) };
}

/**
 * The picture's place in a frame `fw` by `fh` pixels that shows the box: the picture's drawn size and where its top left
 * corner is. `viewToCrop` is the way back (a picture's size and place to a box).
 */
export function cropToView(c, fw, fh, W, H) {
  const iw = fw / c.w;
  return { iw, ih: (iw * H) / W, ix: -c.x * iw, iy: -c.y * (fh / c.h) };
}

export function viewToCrop(v, fw, fh, W, H) {
  const w = fw / v.iw;
  return { x: -v.ix / v.iw, y: -v.iy / ((v.iw * H) / W), w, h: heightFor(w, W, H) };
}

/**
 * The size a picture is saved at: its own, or the longest side `long` (a picture is never made bigger). `[width,
 * height]` in whole pixels.
 */
export function savedSize(W, H, long = LIMITS.longSide) {
  const s = Math.min(1, long / Math.max(W, H));
  return [Math.max(1, Math.round(W * s)), Math.max(1, Math.round(H * s))];
}

/** The sizes to try, in turn, to get a picture under the body limit: `[quality, long side]`. */
export const SAVE_TRIES = Object.freeze([[0.85, LIMITS.longSide], [0.7, LIMITS.longSide], [0.7, 1200], [0.6, 1000]]);
