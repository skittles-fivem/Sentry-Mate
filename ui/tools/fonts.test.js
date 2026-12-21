// The pack's fonts and who draws with them (Node only, no browser):
//   - the light display face (weight 300) is loaded by the router for the pages in its LIGHT list alone: every style
//     sheet that asks for that weight is one of theirs, and each of them does;
//   - the OpenType features the style sheets turn on are ones ui/tools/fonts/subset.py keeps in the files.
// Run: node --test ui/tools/fonts.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const WEB = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web');
const read = (...p) => fs.readFileSync(path.join(WEB, ...p), 'utf8');
const sheets = [['app.css', read('app.css')], ...fs.readdirSync(path.join(WEB, 'pages')).filter((f) => f.endsWith('.css')).map((f) => [`pages/${f}`, read('pages', f)])];
const withoutFaces = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '').replace(/@font-face\s*\{[^}]*\}/g, '');

test('the light display face is drawn with only on the pages the router loads it for', () => {
  const m = /const LIGHT = new Set\(\[([^\]]*)\]\)/.exec(read('core', 'router.js'));
  assert.ok(m, 'the router names them');
  const light = [...m[1].matchAll(/'([^']+)'/g)].map((x) => `pages/${x[1]}.css`).sort();
  const uses = sheets.filter(([, css]) => /font-weight:\s*(?:[123]00|lighter)\b|font:\s*[123]00\b/.test(withoutFaces(css))).map(([f]) => f).sort();
  assert.deepEqual(uses, light);
});

test('the features the style sheets use stay in the fonts', () => {
  const keep = /KEEP = \[([^\]]*)\]/.exec(fs.readFileSync(path.join(__dirname, 'fonts', 'subset.py'), 'utf8'));
  assert.ok(keep);
  const kept = new Set([...keep[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]));
  const variants = { 'tabular-nums': 'tnum' };
  const wants = new Set();
  for (const [f, css] of sheets) {
    const rules = withoutFaces(css);
    for (const [, v] of rules.matchAll(/font-feature-settings:([^;}]*)/g)) for (const [, tag] of v.matchAll(/["']([^"']{4})["']/g)) wants.add(tag);
    for (const [, v] of rules.matchAll(/font-variant[a-z-]*:([^;}]*)/g)) {
      for (const word of v.trim().split(/\s+/)) if (word !== 'normal' && word !== 'inherit') { assert.ok(variants[word], `${f}: ${word} is known here`); wants.add(variants[word]); }
    }
  }
  assert.ok(wants.has('tnum'));
  assert.deepEqual([...wants].filter((t) => !kept.has(t)), []);
});
