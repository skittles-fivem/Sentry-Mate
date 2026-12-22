// The pack's fonts and who draws with them (Node only, no browser):
//   - the light display face (weight 300) is loaded by the router for the pages in its LIGHT list alone: every style
//     sheet that asks for that weight is one of theirs, and each of them does; the mono face the same way for its MONO
//     list, by the classes and rules a page's modules and style sheet draw with it;
//   - the OpenType features the style sheets turn on are ones ui/tools/fonts/subset.py keeps in the files.
// Run: node --test ui/tools/fonts.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const WEB = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web');
const read = (...p) => fs.readFileSync(path.join(WEB, ...p), 'utf8');
const sheets = [['first.css', read('first.css')], ['app.css', read('app.css')], ...fs.readdirSync(path.join(WEB, 'pages')).filter((f) => f.endsWith('.css')).map((f) => [`pages/${f}`, read('pages', f)])];
const withoutFaces = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '').replace(/@font-face\s*\{[^}]*\}/g, '');

test('the light display face is drawn with only on the pages the router loads it for', () => {
  const m = /const LIGHT = new Set\(\[([^\]]*)\]\)/.exec(read('core', 'router.js'));
  assert.ok(m, 'the router names them');
  const light = [...m[1].matchAll(/'([^']+)'/g)].map((x) => `pages/${x[1]}.css`).sort();
  const uses = sheets.filter(([, css]) => /font-weight:\s*(?:[123]00|lighter)\b|font:\s*[123]00\b/.test(withoutFaces(css))).map(([f]) => f).sort();
  assert.deepEqual(uses, light);
});

// the classes app.css sets in the mono face (a rule added there for another one has to be looked for here too)
const MONO_CLASS = /(?<![\w-])(?:mono|key-chip|mb-paste(?:-\w+)?|empty-code)(?![\w-])(?=[^\n]*['"`])/;
/** Every module a page brings with it (its static imports, all the way down). */
function modulesOf(file, seen = new Set()) {
  // (core/states.js: the code of an error, on any page: it may swap late)
  if (seen.has(file) || file === 'core/states.js') return seen;
  seen.add(file);
  for (const [, to] of code(file).matchAll(/^\s*(?:import|export)\b[^;'"]*?(?:from\s*)?['"](\.[^'"]+\.js)['"]/mg)) modulesOf(path.posix.join(path.posix.dirname(file), to), seen);
  return seen;
}
const kept = new Map();
const code = (file) => {
  if (!kept.has(file)) kept.set(file, read(file).replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[\s;{}(,])\/\/[^\n]*/g, '$1'));
  return kept.get(file);
};

test('the mono face is loaded on the pages that draw with it, and no other', () => {
  const m = /const MONO = new Set\(\[([^\]]*)\]\)/.exec(read('core', 'router.js'));
  assert.ok(m, 'the router names them');
  const pages = fs.readdirSync(path.join(WEB, 'pages')).filter((f) => f.endsWith('.css')).map((f) => f.slice(0, -4)).filter((id) => fs.existsSync(path.join(WEB, 'pages', `${id}.js`)));
  const from = new Set(), uses = [];
  for (const id of pages) {
    const files = [...modulesOf(`pages/${id}.js`)].filter((f) => MONO_CLASS.test(code(f)));
    for (const f of files) from.add(f);
    if (files.length || /var\(--font-mono/.test(withoutFaces(read('pages', `${id}.css`)))) uses.push(id);
  }
  assert.deepEqual(uses.sort(), [...m[1].matchAll(/'([^']+)'/g)].map((x) => x[1]).sort());
  for (const f of ['core/address.js', 'core/copy.js', 'pages/vehicle-info.js', 'pages/can-key-name.js']) assert.ok(from.has(f), `${f} is seen`);
  assert.ok(!/JetBrains/.test(code('core/app.js')), 'the shell does not load it for every page');
  const inApp = [...withoutFaces(read('app.css')).matchAll(/([^{}]+)\{[^{}]*var\(--font-mono/g)].map((x) => x[1].trim());
  assert.deepEqual(inApp.filter((s) => !MONO_CLASS.test(`${s} ''`)), [], 'each rule of app.css is one looked for');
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
