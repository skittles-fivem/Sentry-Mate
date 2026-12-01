// The figures behind a car's top-down picture (ui/packs/instrument/web/pages/car-picture-math.js): the crop box fitted to
// the drawing's shape, zoomed and moved, judged by the server's own rules (crates/engine/src/car_picture.rs), and the
// drawing's own parts (GEOM) kept the same as the ones pages/car-vehicle.js draws. Needs no browser.
// Run: node --test ui/tools/car_picture_math.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { pathToFileURL } = require('url');

const PAGES = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages');
const load = () => import(pathToFileURL(path.join(PAGES, 'car-picture-math.js')).href);
const near = (a, b, eps = 1e-9) => assert.ok(Math.abs(a - b) <= eps, `${a} is not ${b}`);
const SIZES = [[390, 844], [2000, 1000], [1000, 1000], [64, 384], [384, 64], [4000, 4000], [1600, 700], [700, 1600]];

test('the whole picture is a box of the drawing\'s shape that the server accepts, for any size it accepts', async () => {
  const { fitCrop, validCrop, ASPECT } = await load();
  for (const [W, H] of SIZES) {
    const c = fitCrop(W, H);
    assert.equal(validCrop(c, W, H), null, `${W}x${H}: ${JSON.stringify(c)}`);
    near((c.w * W) / (c.h * H), ASPECT);
    // it holds the whole picture, centred on it, and touches it on one side's full length
    assert.ok(c.x <= 1e-12 && c.x + c.w >= 1 - 1e-12 && c.y <= 1e-12 && c.y + c.h >= 1 - 1e-12, `${W}x${H}`);
    near(c.x + c.w / 2, 0.5);
    near(c.y + c.h / 2, 0.5);
    assert.ok(c.w === 1 || c.h === 1);
  }
  const square = fitCrop(1000, 1000);
  assert.equal(square.w, 1);
  assert.ok(square.h > 2 && square.y < 0, 'a square picture needs a box twice as tall');
  const phone = fitCrop(390, 844);
  assert.ok(phone.w > 1 && phone.h === 1 && phone.x < 0, 'a phone screenshot is a little wider than the drawing');
});

test('validCrop is the server\'s rule, in the server\'s words', async () => {
  const { validCrop, ASPECT } = await load();
  const [W, H] = [1000, 2000];
  const w1 = ASPECT * 2;
  assert.equal(validCrop({ x: 0.03, y: 0, w: w1, h: 1 }, W, H), null);
  // the shape: 2 % of slack
  assert.equal(validCrop({ x: 0, y: 0, w: w1 * 1.019, h: 1 }, W, H), null);
  assert.equal(validCrop({ x: 0, y: 0, w: w1 * 1.03, h: 1 }, W, H), 'The box must be 13 wide to 28 high, as the drawing is.');
  assert.equal(validCrop({ x: 0, y: 0, w: 0.5, h: 0.5 }, W, H), 'The box must be 13 wide to 28 high, as the drawing is.');
  // the ranges and the overlap
  const at = (x, y) => ({ x, y, w: w1, h: 1 });
  assert.equal(validCrop(at(-0.92, 0), W, H), null);
  assert.equal(validCrop(at(1, 0), W, H), 'The box must cover some of the picture.');
  assert.equal(validCrop(at(-w1, 0), W, H), 'The box must cover some of the picture.');
  assert.equal(validCrop(at(-2, 2), W, H), 'The box must cover some of the picture.');
  assert.equal(validCrop(at(-17, 0), W, H), 'x and y must be from -16 to 16.');
  assert.equal(validCrop(at(NaN, 0), W, H), 'x, y, w and h must be numbers.');
  assert.equal(validCrop({ x: 0, y: 0, w: Infinity, h: 1 }, W, H), 'x, y, w and h must be numbers.');
  assert.equal(validCrop({ x: 0, y: 0, w: 0.01, h: 0.0215 }, W, H), 'w and h must be over 0.02 and at most 16.');
  assert.equal(validCrop({ x: 0, y: 0, w: 17 * w1, h: 17 }, W, H), 'w and h must be over 0.02 and at most 16.');
  assert.equal(validCrop(null, W, H), 'x, y, w and h must be numbers.');
  assert.equal(validCrop({ x: 0, y: 0, w: '1', h: 1 }, W, H), 'x, y, w and h must be numbers.');
});

test('the sizes a picture may have, and what the page saves a big one as', async () => {
  const { sizeProblem, savedSize, LIMITS } = await load();
  for (const [w, h] of [[390, 844], [64, 384], [4096, 700], [4000, 4000], [1600, 1600]]) assert.equal(sizeProblem(w, h), null, `${w}x${h}`);
  for (const [w, h] of [[63, 200], [200, 63], [4097, 100], [100, 4097], [4096, 4096], [0, 100], [NaN, 100]]) {
    assert.equal(sizeProblem(w, h), 'The picture must be 64 to 4096 pixels on each side, and at most 16 million pixels in all.', `${w}x${h}`);
  }
  assert.equal(sizeProblem(64, 385), 'The picture must not be more than 6 times longer than it is wide, or the reverse.');
  assert.equal(sizeProblem(64, 384), null);
  assert.deepEqual(savedSize(3000, 1500), [1600, 800]);
  assert.deepEqual(savedSize(1000, 2000), [800, 1600]);
  assert.deepEqual(savedSize(390, 844), [390, 844], 'a picture is never made bigger');
  assert.deepEqual(savedSize(3000, 1500, 1200), [1200, 600]);
  assert.equal(LIMITS.bytes, 1048576);
});

test('the viewBox of the nested drawing is the crop box in the picture\'s own pixels', async () => {
  const { viewBoxOf, fitCrop } = await load();
  const c = fitCrop(390, 844);
  const [x, y, w, h] = viewBoxOf(c, 390, 844).split(' ').map(Number);
  near(x, c.x * 390, 1e-3);
  near(y, c.y * 844, 1e-3);
  near(w, c.w * 390, 1e-3);
  near(h, c.h * 844, 1e-3);
  assert.equal(viewBoxOf({ x: 0.5, y: 0.25, w: 0.25, h: 0.5 }, 400, 800), '200 200 100 400');
  // the box fills the drawing: 260 by 560 over w by h pixels keeps the 13:28 shape
  near(w / h, 260 / 560, 0.001);
});

test('a picture and its frame go to a crop box and back', async () => {
  const { cropToView, viewToCrop, fitCrop, zoomAt, pan } = await load();
  for (const [W, H] of SIZES) {
    for (const c of [fitCrop(W, H), zoomAt(fitCrop(W, H), 2.5, 0.3, 0.7, W, H), pan(zoomAt(fitCrop(W, H), 1.7, 0.5, 0.5, W, H), 0.2, -0.3)]) {
      const [fw, fh] = [260, 560];
      const v = cropToView(c, fw, fh, W, H);
      // the picture's drawn width is the frame's over the box's width; its height keeps the picture's shape
      near(v.iw, fw / c.w, 1e-9);
      near(v.ih / v.iw, H / W, 1e-12);
      // the frame's left edge is the box's x
      near(-v.ix / v.iw, c.x, 1e-9);
      near(-v.iy / v.ih, c.y, 1e-9);
      const back = viewToCrop(v, fw, fh, W, H);
      for (const k of ['x', 'y', 'w', 'h']) near(back[k], c[k], 1e-9);
    }
  }
});

test('zooming keeps the point under the pointer in place, within the zoom limits', async () => {
  const { zoomAt, zoomOf, zoomTo, zoomRange, fitCrop, ZOOM, validCrop } = await load();
  for (const [W, H] of SIZES) {
    const start = fitCrop(W, H);
    near(zoomOf(start, W, H), 1);
    for (const [fx, fy] of [[0.5, 0.5], [0.1, 0.9], [0.8, 0.2], [0, 0], [1, 1]]) {
      const c = zoomAt(start, 2, fx, fy, W, H);
      near(zoomOf(c, W, H), 2, 1e-9);
      // the picture's own point under the frame's (fx, fy) is the same before and after
      near(c.x + fx * c.w, start.x + fx * start.w, 1e-9);
      near(c.y + fy * c.h, start.y + fy * start.h, 1e-9);
      assert.equal(validCrop(c, W, H), null, `${W}x${H} ${fx},${fy}: ${JSON.stringify(c)}`);
      // and back out again
      const out = zoomAt(c, 0.5, fx, fy, W, H);
      for (const k of ['x', 'y', 'w', 'h']) near(out[k], start[k], 1e-9);
    }
    // the limits: far in is the most, far out is the least (a very long picture can't be shown as far out)
    const [lo, hi] = zoomRange(W, H);
    near(hi, ZOOM.max);
    assert.ok(lo >= ZOOM.min - 1e-12);
    const far = zoomAt(start, 1e6, 0.5, 0.5, W, H);
    const near0 = zoomAt(start, 1e-6, 0.5, 0.5, W, H);
    near(zoomOf(far, W, H), hi, 1e-9);
    near(zoomOf(near0, W, H), lo, 1e-9);
    assert.equal(validCrop(far, W, H), null);
    assert.equal(validCrop(near0, W, H), null, `${W}x${H}: ${JSON.stringify(near0)}`);
    near(zoomOf(zoomTo(start, 3, W, H), W, H), 3, 1e-9);
  }
});

test('moving the picture keeps some of it in the frame, and every move is a box the server accepts', async () => {
  const { pan, zoomAt, fitCrop, validCrop, clampCrop } = await load();
  for (const [W, H] of SIZES) {
    let c = zoomAt(fitCrop(W, H), 3, 0.5, 0.5, W, H);
    for (const [dx, dy] of [[5, 0], [0, 5], [-9, -9], [0.01, 0.01], [3, -3], [-0.5, 0.5]]) {
      c = pan(c, dx, dy);
      assert.equal(validCrop(c, W, H), null, `${W}x${H} after ${dx},${dy}: ${JSON.stringify(c)}`);
      assert.ok(c.x < 1 && c.x + c.w > 0 && c.y < 1 && c.y + c.h > 0);
    }
    // a tenth of the box (of the picture, for a box bigger than it) stays over the picture at the edges
    const edge = pan(fitCrop(W, H), 100, 100);
    near(edge.x, 1 - Math.min(0.1 * edge.w, 0.1));
    near(edge.y, 1 - Math.min(0.1 * edge.h, 0.1));
    const other = pan(fitCrop(W, H), -100, -100);
    near(other.x + other.w, Math.min(0.1 * other.w, 0.1));
  }
  assert.deepEqual(clampCrop({ x: 0.1, y: 0.1, w: 0.5, h: 0.5 }), { x: 0.1, y: 0.1, w: 0.5, h: 0.5 });
});

test('the drawing\'s parts are the ones the Vehicle view draws', async () => {
  const { GEOM, VIEW } = await load();
  const src = fs.readFileSync(path.join(PAGES, 'car-vehicle.js'), 'utf8');
  assert.equal(VIEW.w, 260);
  assert.equal(VIEW.h, 560);
  assert.ok(src.includes("viewBox: '0 0 260 560'"), 'the drawing is 260 by 560');
  const rect = (g) => `x: ${g.x}, y: ${g.y}, width: ${g.w ?? g.width}, height: ${g.h ?? g.height}`;
  for (const w of GEOM.wheels) assert.ok(src.includes(`shape('rect', '${w.key}', { ${rect(w)}, rx: 7, class: 'veh-wheel' })`), `wheel ${w.key}`);
  for (const m of GEOM.motors) assert.ok(src.includes(`shape('rect', '${m.key}', { ${rect(m)},`), `motor ${m.key}`);
  for (const [x1, y1, x2, y2] of GEOM.axles) assert.ok(src.includes(`x1: ${x1}, y1: ${y1}, x2: ${x2}, y2: ${y2}`), `axle ${x1},${y1}`);
  assert.ok(src.includes(`shape('rect', 'bat', { ${rect(GEOM.pack)},`), 'the pack\'s floor');
  assert.ok(src.includes(`cx: ${GEOM.port.x}, cy: ${GEOM.port.y}, r: ${GEOM.port.r}`), 'the charge port');
  // the picture's layer is the first thing in the drawing, under every part
  const at = (s) => src.indexOf(s);
  assert.ok(at('pictureLayer(pic)') > 0 && at('pictureLayer(pic)') < at("shape('rect', 'fl'"), 'the picture goes in under the wheels');
});
