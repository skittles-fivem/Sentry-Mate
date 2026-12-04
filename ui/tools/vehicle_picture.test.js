// A car's top-down picture and body colour in Chromium on the dev API server:
//   - the Overview's Vehicle view puts the picture in a nested <svg> whose viewBox is the crop box, under the wheels, the
//     motors, the pack and the charge port (which keep the places the drawing gives them: a drift guard against the figures
//     of pages/car-picture-math.js), and the drawn body is gone; a car with none keeps the drawn car painted in its reported
//     paint, or the colour an admin chose; a picture that cannot be loaded leaves the drawn car and says so; the picture is
//     asked for only once the Vehicle view is drawn (never on the fleet page);
//   - Settings: Cars, "Picture and colour": an admin chooses a picture (re-saved in the browser, PUT with its crop), adjusts
//     its fit by keyboard and buttons (PATCH), removes it (DELETE) and sets the body colour (PATCH config); a watch account
//     sees the thumbnail and no controls;
//   - the fit dialog on a 390 by 844 phone keeps its tools and status line in view, and a failed Save says why there; two
//     presses of R on a server picture turn it twice;
//   - no horizontal overflow at 390 and 1440 px, light and dark.
// SHOTS=<folder> also saves screenshots.
// Run: node --test ui/tools/vehicle_picture.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const zlib = require('zlib');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SHOTS = process.env.SHOTS || null;
const skip = !playwright && 'Playwright is not installed';

function devServer(extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) {
        clearTimeout(timer);
        resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) });
      }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

// a made-up, plain PNG (a flat colour, a lighter box in the middle) that a browser can really decode
function crc32(buf) {
  let c, crc = 0xFFFFFFFF;
  for (let n = 0; n < buf.length; n++) {
    c = (crc ^ buf[n]) & 0xFF;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xEDB88320 ^ (c >>> 1) : c >>> 1;
    crc = (crc >>> 8) ^ c;
  }
  return (crc ^ 0xFFFFFFFF) >>> 0;
}
function pngOf(w, h) {
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
    const sum = Buffer.alloc(4); sum.writeUInt32BE(crc32(body));
    return Buffer.concat([len, body, sum]);
  };
  const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2;
  const raw = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++) {
    const o = y * (w * 3 + 1);
    for (let x = 0; x < w; x++) {
      const box = x > w / 4 && x < (3 * w) / 4 && y > h / 8 && y < (7 * h) / 8;
      raw[o + 1 + x * 3] = box ? 70 : 230; raw[o + 2 + x * 3] = box ? 120 : 233; raw[o + 3 + x * 3] = box ? 190 : 236;
    }
  }
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]), chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}

async function open(browser, origin, url, { viewport = { width: 1440, height: 900 }, colorScheme = 'light' } = {}) {
  const context = await browser.newContext({ viewport, colorScheme });
  const page = await context.newPage();
  const seen = { errors: [], requests: [], writes: [] };
  page.on('pageerror', (e) => seen.errors.push(e.message));
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (u.pathname.endsWith('/picture')) seen.requests.push(`${r.method()} ${u.pathname}${u.search}`);
    if (r.method() !== 'GET' && u.pathname.startsWith('/api/')) {
      seen.writes.push({ method: r.method(), path: u.pathname, query: u.search, type: r.headers()['content-type'] || null, body: r.headers()['content-type'] === 'application/json' ? r.postDataJSON() : null });
    }
  });
  await page.goto(`${origin}${url}`);
  return { page, context, seen };
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const shot = async (page, name) => { if (SHOTS) await page.screenshot({ path: path.join(SHOTS, `${name}.png`), animations: 'disabled', caret: 'hide' }); };

// the drawing of the Overview's Vehicle view: what is in it, and where
function drawing() {
  const root = document.querySelector('.panel.veh svg.veh-car');
  if (!root) return null;
  const box = (el) => (el ? ['x', 'y', 'width', 'height'].map((k) => Number(el.getAttribute(k))) : null);
  const rects = (sel) => [...root.querySelectorAll(sel)].map(box);
  const pic = root.querySelector('svg.veh-pic');
  const first = root.firstElementChild;
  return {
    classes: root.getAttribute('class'),
    paint: root.style.getPropertyValue('--veh-paint'),
    ink: root.style.getPropertyValue('--veh-ink'),
    hasBody: !!root.querySelector('.veh-body'),
    glass: root.querySelectorAll('.veh-glass').length,
    ends: [...root.querySelectorAll('.veh-end')].map((t) => t.textContent),
    pic: pic ? { viewBox: pic.getAttribute('viewBox'), par: pic.getAttribute('preserveAspectRatio'), box: box(pic), href: pic.querySelector('image')?.getAttribute('href'), image: box(pic.querySelector('image')), first: first === pic } : null,
    wheels: [...root.querySelectorAll('.veh-wheel')].map((r) => [...box(r), r.parentElement === root]),
    floor: box(root.querySelector('.veh-floor')),
    port: root.querySelector('.veh-port') ? ['cx', 'cy', 'r'].map((k) => Number(root.querySelector('.veh-port').getAttribute(k))) : null,
    motors: rects('.veh-motor'),
    note: document.querySelector('.panel.veh .veh-picnote')?.textContent.replace(/\s+/g, ' ').trim() ?? null,
    overflow: document.documentElement.scrollWidth > window.innerWidth + 1,
  };
}

test('the Vehicle view lays the picture under the parts, and the drawn car takes the car\'s colour', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    // the fleet page never asks for a picture
    const fleet = await open(browser, server.origin, '/');
    await ready(fleet.page, 'fleet');
    await fleet.page.waitForTimeout(500);
    assert.deepEqual(fleet.seen.requests, [], 'no picture is loaded for a list of cars');
    await fleet.context.close();

    // c2: the picture is in
    const c2 = await open(browser, server.origin, '/cars/c2');
    await ready(c2.page, 'car');
    await c2.page.waitForSelector('.panel.veh svg.veh-car.has-picture svg.veh-pic image', { timeout: 20000 });
    const d = await c2.page.evaluate(drawing);
    assert.equal(d.classes, 'veh-car has-picture');
    assert.equal(d.hasBody, false, 'the drawn body is gone');
    assert.equal(d.glass, 0);
    assert.deepEqual(d.ends, []);
    assert.ok(d.pic.first, 'the picture is the first thing in the drawing, under every part');
    assert.deepEqual(d.pic.box, [0, 0, 260, 560]);
    assert.equal(d.pic.par, 'none');
    // the made-up picture is 390 by 844 with the whole picture as its crop box (the dev server's seeded one)
    const [vx, vy, vw, vh] = d.pic.viewBox.split(' ').map(Number);
    assert.ok(Math.abs(vw / vh - 260 / 560) < 0.001, d.pic.viewBox);
    assert.ok(vx <= 0 && vx + vw >= 390 && Math.abs(vy) < 0.01 && Math.abs(vh - 844) < 0.01, d.pic.viewBox);
    assert.deepEqual(d.pic.image, [0, 0, 390, 844]);
    assert.match(d.pic.href, /^\/api\/v1\/cars\/c2\/picture\?v=p[0-9a-f]{16}$/);
    // the parts keep the places the drawing gives them (the figures of car-picture-math.js's GEOM)
    assert.deepEqual(d.wheels.map((w) => w.slice(0, 4)), [[26, 70, 22, 58], [212, 70, 22, 58], [26, 402, 22, 58], [212, 402, 22, 58]]);
    assert.ok(d.wheels.every((w) => w[4]), 'the wheels are drawn over the picture, in the drawing itself');
    assert.deepEqual(d.floor, [60, 140, 140, 256]);
    assert.deepEqual(d.motors, [[100, 80, 60, 38], [92, 410, 76, 44]]);
    assert.match(d.note, /^The car’s own picture, set on Settings: Cars/);
    assert.equal(d.overflow, false);
    // the image was asked for once, by its etag's address; the live redraws do not ask again
    await c2.page.waitForTimeout(2500);
    const asked = c2.seen.requests.filter((r) => r.startsWith('GET /api/v1/cars/c2/picture'));
    assert.ok(asked.length >= 1 && asked.length <= 2, `a picture asked for ${asked.length} times: ${asked}`);
    assert.ok(asked.every((r) => /\?v=p[0-9a-f]{16}$/.test(r)), asked.join());
    assert.deepEqual(c2.seen.errors, []);
    await shot(c2.page, 'vehicle-picture-desktop');
    await c2.context.close();

    // c1: no picture: the drawn car in its reported paint (Stealth Grey, the car's own word)
    const c1 = await open(browser, server.origin, '/cars/c1');
    await ready(c1.page, 'car');
    await c1.page.waitForSelector('.panel.veh svg.veh-car', { timeout: 20000 });
    const a = await c1.page.evaluate(drawing);
    assert.equal(a.classes, 'veh-car is-painted');
    assert.equal(a.hasBody, true);
    assert.equal(a.glass, 3);
    assert.equal(a.paint, '#4a4d52');
    assert.equal(a.ink, '#f2f3f5');
    assert.equal(a.pic, null);
    assert.equal(a.note, null);
    assert.deepEqual(c1.seen.requests, [], 'a car with no picture asks for none');
    await shot(c1.page, 'vehicle-painted-desktop');
    await c1.context.close();

    // c3: an admin's colour wins over the paint the car reports (Midnight Silver)
    const c3 = await open(browser, server.origin, '/cars/c3');
    await ready(c3.page, 'car');
    await c3.page.waitForSelector('.panel.veh svg.veh-car', { timeout: 20000 });
    const b = await c3.page.evaluate(drawing);
    assert.equal(b.paint, '#2e6b4f');
    assert.equal(b.ink, '#f2f3f5');
    assert.equal(b.classes, 'veh-car is-painted');
    await c3.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('a picture that cannot be loaded leaves the drawn car and says so', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  // live values are pushed only every ten minutes, so the page is not drawn again by anything but the failure itself
  const server = await devServer(['--car-pictures', 'broken', '--sse-interval-ms', '600000']);
  try {
    const c2 = await open(browser, server.origin, '/cars/c2');
    await ready(c2.page, 'car');
    await c2.page.waitForSelector('.panel.veh .veh-picnote', { timeout: 20000 });
    const d = await c2.page.evaluate(drawing);
    assert.equal(d.classes, 'veh-car is-painted');
    assert.equal(d.hasBody, true);
    assert.equal(d.pic, null);
    assert.match(d.note, /^The car’s picture could not be loaded, so the drawn car is shown\./);
    // asked for once and not again until its etag changes
    await c2.page.waitForTimeout(2500);
    assert.equal(c2.seen.requests.filter((r) => r.startsWith('GET')).length, 1, c2.seen.requests.join());
    await shot(c2.page, 'vehicle-picture-failed');
    // one failure is not for the session: leaving the page inside the app and coming back asks again
    await c2.page.locator('a.link[title="Distance over time on Statistics"]').first().click();
    await c2.page.waitForFunction(() => !document.querySelector('.panel.veh'), null, { timeout: 20000 });
    await c2.page.goBack();
    await c2.page.waitForSelector('.panel.veh .veh-picnote', { timeout: 20000 });
    await c2.page.waitForFunction(() => document.querySelector('.panel.veh .veh-picnote')?.textContent.includes('could not be loaded'), null, { timeout: 20000 });
    assert.equal(c2.seen.requests.filter((r) => r.startsWith('GET')).length, 2, c2.seen.requests.join());
    await c2.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('--car-pictures none: no car has a picture or a chosen colour', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--car-pictures', 'none']);
  try {
    const c2 = await open(browser, server.origin, '/cars/c2');
    await ready(c2.page, 'car');
    await c2.page.waitForSelector('.panel.veh svg.veh-car', { timeout: 20000 });
    const d = await c2.page.evaluate(drawing);
    assert.equal(d.classes, 'veh-car is-painted');
    assert.equal(d.paint, '#eceeed', 'Pearl White, as typed for Maple');
    assert.deepEqual(c2.seen.requests, []);
    await c2.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

for (const [width, scheme] of [[1440, 'light'], [390, 'light'], [1440, 'dark'], [390, 'dark']]) {
  test(`${width} px, ${scheme}: the picture and the painted car fit the page`, { skip, timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer();
    try {
      for (const car of ['c2', 'c1']) {
        const o = await open(browser, server.origin, `/cars/${car}`, { viewport: { width, height: width === 390 ? 844 : 900 }, colorScheme: scheme });
        await ready(o.page, 'car');
        await o.page.waitForSelector(car === 'c2' ? '.panel.veh svg.veh-car.has-picture svg.veh-pic image' : '.panel.veh svg.veh-car.is-painted', { timeout: 20000 });
        const d = await o.page.evaluate(drawing);
        assert.equal(d.overflow, false, `${car}: horizontal overflow`);
        const r = await o.page.evaluate(() => { const b = document.querySelector('.panel.veh svg.veh-car').getBoundingClientRect(); return { w: b.width, h: b.height, r: b.right, vw: window.innerWidth }; });
        assert.ok(r.w > 100 && r.r <= r.vw + 1, `${car}: ${JSON.stringify(r)}`);
        near(r.w / r.h, 260 / 560, 0.01);
        await shot(o.page, `vehicle-${car}-${width}-${scheme}`);
        assert.deepEqual(o.seen.errors, []);
        await o.context.close();
      }
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}
function near(a, b, eps) { assert.ok(Math.abs(a - b) <= eps, `${a} is not near ${b}`); }

test('Settings: an admin chooses, adjusts and removes a picture and sets the colour; a watch account sees no controls', { skip, timeout: 300000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    // c1 has no picture: choose one (re-saved by the browser, sent with its crop box)
    const s = await open(browser, server.origin, '/settings/cars/c1');
    await ready(s.page, 'settings-cars');
    const panel = s.page.locator('.panel', { has: s.page.getByRole('heading', { name: 'Picture and colour' }) });
    await panel.waitFor();
    assert.equal(await panel.locator('.pic-thumb.is-painted').count(), 1, 'the drawn car is the thumbnail');
    assert.equal(await panel.getByRole('button', { name: 'Adjust fit…' }).count(), 0);
    await s.page.setInputFiles('.pic-file', { name: 'car.png', mimeType: 'image/png', buffer: pngOf(300, 650) });
    const dlg = s.page.locator('dialog[open]');
    await dlg.waitFor();
    const frame = dlg.locator('.pic-frame');
    await frame.waitFor();
    await s.page.waitForFunction(() => /Zoom 1\.00×/.test(document.querySelector('.pic-status')?.textContent || ''), null, { timeout: 10000 });
    await shot(s.page, 'settings-fit-new');
    // the keyboard: arrows move it, + and - zoom, 0 starts again
    const transform = () => frame.locator('.pic-fit-img').evaluate((i) => i.style.transform);
    await frame.focus();
    const t0 = await transform();
    await s.page.keyboard.press('ArrowLeft');
    assert.notEqual(await transform(), t0, 'an arrow moves the picture');
    await s.page.keyboard.press('+');
    assert.match(await dlg.locator('.pic-status').textContent(), /Zoom 1\.10×/);
    await s.page.keyboard.press('-');
    assert.match(await dlg.locator('.pic-status').textContent(), /Zoom 1\.00×/);
    await s.page.keyboard.press('Shift+ArrowDown');
    await s.page.keyboard.press('0');
    assert.equal(await transform(), t0, '0 starts again');
    // the buttons do the same
    await dlg.getByRole('button', { name: 'Zoom in' }).click();
    assert.match(await dlg.locator('.pic-status').textContent(), /Zoom 1\.25×/);
    await dlg.getByRole('button', { name: 'Start again' }).click();
    assert.match(await dlg.locator('.pic-status').textContent(), /Zoom 1\.00×/);
    // the outlines of the drawing can be switched off
    assert.ok(await dlg.locator('.pic-fit-over').isVisible());
    await dlg.getByLabel('Show the car’s parts over the picture').uncheck();
    assert.ok(await dlg.locator('.pic-fit-over').isHidden());
    await dlg.getByLabel('Show the car’s parts over the picture').check();
    // zoom in once more and save: PUT with the crop in the query
    await frame.focus();
    await s.page.keyboard.press('+');
    await dlg.getByRole('button', { name: 'Save' }).click();
    await s.page.waitForFunction(() => !document.querySelector('dialog[open]'), null, { timeout: 20000 });
    const put = s.seen.writes.find((w) => w.method === 'PUT');
    assert.ok(put, JSON.stringify(s.seen.writes));
    assert.equal(put.path, '/api/v1/cars/c1/picture');
    assert.match(put.type, /^image\/(webp|png|jpeg)$/, 'the browser re-saved it');
    const q = new URLSearchParams(put.query);
    assert.equal(q.get('version'), '1');
    const crop = q.get('crop').split(',').map(Number);
    assert.equal(crop.length, 4);
    assert.ok(crop[2] < 1.0 && crop[3] < 1, `zoomed in: ${crop}`);
    await panel.locator('.pic-thumb.has-picture').waitFor();
    assert.equal(await panel.locator('.pic-thumb.is-painted').count(), 0);
    await shot(s.page, 'settings-picture-saved');

    // adjust: PATCH moves the crop box only
    await panel.getByRole('button', { name: 'Adjust fit…' }).click();
    await dlg.waitFor();
    await dlg.locator('.pic-frame').focus();
    await s.page.keyboard.press('ArrowRight');
    await dlg.getByRole('button', { name: 'Save' }).click();
    await s.page.waitForFunction(() => !document.querySelector('dialog[open]'), null, { timeout: 20000 });
    const patch = s.seen.writes.find((w) => w.method === 'PATCH' && w.path === '/api/v1/cars/c1/picture');
    assert.ok(patch, JSON.stringify(s.seen.writes));
    assert.equal(patch.body.version, 2);
    assert.deepEqual(Object.keys(patch.body.crop).sort(), ['h', 'w', 'x', 'y']);

    // the body colour: PATCH config.paint_color, and back to the reported paint
    await s.page.locator('.pic-color').fill('#336699');
    await s.page.waitForFunction(() => /The colour you chose/.test(document.querySelector('.pic-colour')?.textContent || ''), null, { timeout: 10000 });
    const colour = s.seen.writes.find((w) => w.method === 'PATCH' && w.path === '/api/v1/cars/c1' && w.body?.config);
    assert.deepEqual(colour.body.config, { paint_color: '#336699' });
    await panel.getByRole('button', { name: 'Use the reported paint' }).click();
    await s.page.waitForFunction(() => /Stealth Grey/.test(document.querySelector('.pic-colour')?.textContent || ''), null, { timeout: 10000 });

    // remove: asks first, then DELETE with the version
    await panel.getByRole('button', { name: 'Remove' }).click();
    await dlg.waitFor();
    await dlg.getByRole('button', { name: 'Remove' }).click();
    await panel.locator('.pic-thumb.is-painted').waitFor();
    const del = s.seen.writes.find((w) => w.method === 'DELETE');
    assert.equal(del.path, '/api/v1/cars/c1/picture');
    assert.match(del.query, /^\?version=\d+$/);
    assert.deepEqual(s.seen.errors, []);
    await s.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('a watch account sees the picture and the colour but none of the controls', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--role', 'watch', '--car-pictures', 'every']);
  try {
    // the watch account sees Comet (c1) only: a car it cannot see is a 404 for it
    const o = await open(browser, server.origin, '/settings/cars/c1');
    await ready(o.page, 'settings-cars');
    const panel = o.page.locator('.panel', { has: o.page.getByRole('heading', { name: 'Picture and colour' }) });
    await panel.waitFor();
    assert.equal(await panel.locator('.pic-thumb.has-picture').count(), 1, 'the picture is there to see');
    for (const name of ['Choose another picture…', 'Choose picture…', 'Adjust fit…', 'Remove', 'Use the reported paint']) assert.equal(await panel.getByRole('button', { name }).count(), 0, name);
    assert.equal(await panel.locator('.pic-file').count(), 0);
    assert.ok(await panel.locator('.pic-color').isDisabled());
    assert.match(await panel.textContent(), /A picture of 390 by 844 pixels/);
    assert.deepEqual(o.seen.errors, []);
    await o.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('the fit dialog on a 390 by 844 phone shows its tools and status line, and a failed Save says why where it can be seen', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const s = await open(browser, server.origin, '/settings/cars/c1', { viewport: { width: 390, height: 844 } });
    await ready(s.page, 'settings-cars');
    // the Save fails as the server's 500 would
    await s.page.route((u) => u.pathname === '/api/v1/cars/c1/picture', (route) => (route.request().method() === 'PUT'
      ? route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: { code: 'internal', message: 'Made-up failure.' } }) })
      : route.continue()));
    await s.page.setInputFiles('.pic-file', { name: 'car.png', mimeType: 'image/png', buffer: pngOf(300, 650) });
    const dlg = s.page.locator('dialog[open]');
    await dlg.waitFor();
    await s.page.waitForFunction(() => /Zoom 1\.00×/.test(document.querySelector('.pic-status')?.textContent || ''), null, { timeout: 10000 });
    // what the dialog's body shows: inside the window and inside the body's own box (it scrolls, and clips)
    const inView = (selector) => s.page.evaluate((sel) => {
      const body = document.querySelector('dialog[open] .dialog-body').getBoundingClientRect();
      const r = document.querySelector(`dialog[open] ${sel}`).getBoundingClientRect();
      const top = Math.max(0, body.top), bottom = Math.min(window.innerHeight, body.bottom);
      return { ok: r.height > 0 && r.top >= top - 1 && r.bottom <= bottom + 1 && r.left >= -1 && r.right <= window.innerWidth + 1, r: [r.top, r.bottom], shown: [top, bottom] };
    }, selector);
    for (const sel of ['.pic-frame', '.pic-tools .pic-zoom', '.pic-tools button[aria-label="Zoom in"]', '.pic-status']) {
      const v = await inView(sel);
      assert.ok(v.ok, `${sel} is not in view: ${JSON.stringify(v)}`);
    }
    const save = await dlg.getByRole('button', { name: 'Save' }).boundingBox();
    assert.ok(save && save.y >= 0 && save.y + save.height <= 844, `Save is in the window: ${JSON.stringify(save)}`);
    const over = await s.page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);
    assert.equal(over, false, 'horizontal overflow');
    await shot(s.page, 'settings-fit-phone');
    // a Save that fails leaves the dialog open with its words in view
    await dlg.getByRole('button', { name: 'Save' }).click();
    await s.page.waitForFunction(() => { const t = document.querySelector('dialog[open] .pic-status')?.textContent || ''; return t && !/^Zoom /.test(t); }, null, { timeout: 10000 });
    assert.equal(await dlg.count(), 1, 'the dialog stays open');
    const v = await inView('.pic-status');
    assert.ok(v.ok, `the words are not in view: ${JSON.stringify(v)}`);
    assert.deepEqual(s.seen.errors, []);
    await s.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('the fit dialog turns a server picture twice when R is pressed twice in a row', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    // c2 has a picture: adjust it, and press R twice at once, before the picture is read
    const s = await open(browser, server.origin, '/settings/cars/c2');
    await ready(s.page, 'settings-cars');
    const panel = s.page.locator('.panel', { has: s.page.getByRole('heading', { name: 'Picture and colour' }) });
    await panel.waitFor();
    await panel.getByRole('button', { name: 'Adjust fit…' }).click();
    const dlg = s.page.locator('dialog[open]');
    await dlg.waitFor();
    await s.page.waitForFunction(() => document.querySelector('dialog[open] .pic-fit-img')?.naturalWidth > 0, null, { timeout: 10000 });
    const [w0, h0] = await dlg.locator('.pic-fit-img').evaluate((i) => [i.naturalWidth, i.naturalHeight]);
    assert.notEqual(w0, h0, 'a picture that is not square, so a turn shows');
    await dlg.locator('.pic-frame').focus();
    await s.page.keyboard.press('r');
    await s.page.keyboard.press('r');
    // let both turns finish; two quarter turns are a half turn, so the picture has its own sides again (when the second
    // turn started from the original and not from the first one's result, one quarter turn would be left: the sides swapped)
    await s.page.waitForTimeout(1500);
    const after = await dlg.locator('.pic-fit-img').evaluate((i) => ({ src: i.src.slice(0, 5), size: [i.naturalWidth, i.naturalHeight] }));
    assert.equal(after.src, 'blob:', 'the picture was turned');
    assert.deepEqual(after.size, [w0, h0], 'two turns are a half turn');
    // a third turn is a quarter turn: the sides are swapped
    await s.page.keyboard.press('r');
    await s.page.waitForFunction(([w, h]) => { const i = document.querySelector('dialog[open] .pic-fit-img'); return i && i.naturalWidth === h && i.naturalHeight === w; }, [w0, h0], { timeout: 10000 });
    assert.deepEqual(s.seen.errors, []);
    await s.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});
