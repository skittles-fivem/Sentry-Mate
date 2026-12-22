#!/usr/bin/env node
// Writes the copied part of the Instrument pack's first.css, what the first paint needs of app.css:
//
//   node ui/tools/first-css.js            write it
//   node ui/tools/first-css.js --check    change nothing; exit 1 if it is out of date
//
// app.css marks the parts with a line "/* >> first.css */" before and "/* << first.css */" after; they are copied as they
// are, in their order, under the line that starts with FROM in first.css. What stands above that line (the fonts, the
// rule for the bars of index.html) is written by hand and stays. first-css.test.js runs the check. Plain Node, no packages.
'use strict';

const fs = require('fs');
const path = require('path');

const WEB = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web');
const OPEN = '/* >> first.css */', CLOSE = '/* << first.css */';
const FROM = /^\/\* -+ from app\.css, written by ui\/tools\/first-css\.js/;
const lines = (text) => text.replace(/\r\n/g, '\n').split('\n');

/** The marked parts of app.css, each as its lines. Throws when a mark has no other half. */
function marked(app) {
  const parts = [];
  let part = null;
  lines(app).forEach((line, i) => {
    if (line === OPEN || line === CLOSE) {
      if ((line === OPEN) !== (part === null)) throw new Error(`app.css line ${i + 1}: ${line} without its other half`);
      if (part) { parts.push(part); part = null; } else part = [];
    } else if (part) part.push(line);
  });
  if (part) throw new Error(`app.css: the last ${OPEN} is never closed`);
  if (!parts.length) throw new Error('app.css: no part is marked');
  return parts;
}

/** first.css as it should be, from the one there is and app.css (line ends as \n). */
function build(first, app) {
  const own = lines(first);
  const at = own.findIndex((l) => FROM.test(l));
  if (at < 0) throw new Error('first.css: the line where the copy starts is gone');
  return `${[...own.slice(0, at + 1), marked(app).map((p) => p.join('\n')).join('\n\n')].join('\n')}\n`;
}

function main(argv) {
  const file = path.join(WEB, 'first.css');
  const was = fs.readFileSync(file, 'utf8');
  const now = build(was, fs.readFileSync(path.join(WEB, 'app.css'), 'utf8'));
  if (lines(was).join('\n') === now) { console.log('first.css: up to date'); return 0; }
  if (argv.includes('--check')) { console.error('first.css is out of date; run node ui/tools/first-css.js'); return 1; }
  fs.writeFileSync(file, was.includes('\r\n') ? now.replace(/\n/g, '\r\n') : now);
  console.log('first.css: written');
  return 0;
}

module.exports = { WEB, marked, build, lines };
if (require.main === module) process.exitCode = main(process.argv.slice(2));
