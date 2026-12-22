// What the first paint is drawn from (Node only, no browser): first.css, linked in <head>, and the bars index.html holds.
//   - its copied part is what app.css marks (ui/tools/first-css.js wrote it after the last change);
//   - a font face stands in one of the two sheets, never in both: a face named again would load and swap a second time;
//   - index.html links first.css in <head> and app.css behind everything the first paint shows;
//   - the icons of the bars are the sprite's own shapes, and nothing in the bars can be reached or is read out.
// That the bars look like the real ones, and are painted before app.css is in: first-paint.test.js.
// Run: node --test ui/tools/first-css.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const { WEB, build, marked, lines } = require('./first-css');
const read = (...p) => fs.readFileSync(path.join(WEB, ...p), 'utf8');
const html = read('index.html').replace(/<!--[\s\S]*?-->/g, '');
const facesOf = (css) => [...css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/@font-face\s*\{([^}]*)\}/g)].map(([, f]) => {
  const of = (name) => new RegExp(`${name}:\\s*([^;]+)`).exec(f)[1].trim();
  return `${of('font-family')} ${of('font-weight')} ${of('font-style')}`;
});

test('first.css holds what app.css marks, as it is there now', () => {
  assert.equal(lines(read('first.css')).join('\n'), build(read('first.css'), read('app.css')), 'run node ui/tools/first-css.js');
  assert.throws(() => marked('/* >> first.css */\na {}'), /never closed/);
  assert.throws(() => marked('a {}\n/* << first.css */'), /without its other half/);
  assert.throws(() => marked('a {}'), /no part/);
  assert.deepEqual(marked('x\r\n/* >> first.css */\r\na {}\r\n/* << first.css */\r\ny'), [['a {}']]);
});

test('each font face stands in one sheet', () => {
  const first = facesOf(read('first.css'));
  assert.equal(first.length, 7);
  assert.equal(new Set(first).size, first.length);
  assert.deepEqual(facesOf(read('app.css')), []);
  for (const f of fs.readdirSync(path.join(WEB, 'pages')).filter((x) => x.endsWith('.css'))) assert.deepEqual(facesOf(read('pages', f)), [], f);
});

test('index.html links first.css in its head and app.css last in its body', () => {
  const [head, body] = html.split('</head>');
  const sheets = (part) => [...part.matchAll(/<link rel="stylesheet" href="([^"]+)">/g)].map((m) => m[1]);
  assert.deepEqual(sheets(head), ['/first.css']);
  assert.deepEqual(sheets(body), ['/app.css']);
  assert.match(body, /<link rel="stylesheet" href="\/app\.css">\s*<\/body>/);
  assert.ok(head.indexOf('/boot.js') < head.indexOf('/first.css'), 'the size and the theme are set before the first paint');
});

test('the bars of index.html are drawn with the sprite\'s shapes and are for the eye alone', () => {
  const bars = [/<header[^>]* id="topbar">([\s\S]*?)<\/header>/, /<div class="dock" id="dock">([\s\S]*?)<\/div>/].map((r) => r.exec(html)[1]);
  const symbols = new Set([...html.matchAll(/<symbol id="i-[\w-]+" viewBox="0 0 24 24">([\s\S]*?)<\/symbol>/g)].map((m) => m[1]));
  const icons = bars.flatMap((b) => [...b.matchAll(/<svg class="ico[^"]*" viewBox="0 0 24 24"[^>]*>([\s\S]*?)<\/svg>/g)].map((m) => m[1]));
  assert.equal(icons.length, 7);
  for (const shapes of icons) assert.ok(symbols.has(shapes), shapes);
  for (const b of bars) {
    assert.ok(!/<(?:a|button|input|nav)\b|tabindex/.test(b), 'nothing to tap or to tab to');
    const parts = [...b.matchAll(/<span class="[^"]*frame-first[^"]*"([^>]*)>/g)];
    assert.equal(parts.length, 2);
    for (const [, rest] of parts) assert.match(rest, /aria-hidden="true"/);
  }
});

test('every icon a page asks for by name is in the sprite, and a Copy button has the copy sign, not a tick', () => {
  const names = new Set([...html.matchAll(/<symbol id="i-([\w-]+)"/g)].map((m) => m[1]));
  const missing = [], ticks = [];
  for (const dir of ['pages', 'core']) {
    for (const f of fs.readdirSync(path.join(WEB, dir)).filter((x) => x.endsWith('.js'))) {
      const src = read(dir, f);
      for (const [, id] of src.matchAll(/\bicon\('([a-z0-9-]+)'/g)) if (!names.has(id)) missing.push(`${f}: ${id}`);
      // (a tick says it is copied before anything was)
      if (/clipboard\.writeText[\s\S]{0,700}?icon\('check'/.test(src)) ticks.push(f);
    }
  }
  assert.deepEqual(missing, []);
  assert.deepEqual(ticks, []);
});
