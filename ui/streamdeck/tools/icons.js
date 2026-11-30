// The plugin's icons (com.sentrymate.stats.sdPlugin/images/*.png), drawn from the Instrument pack's mark (its
// favicon.svg: the pulse line on the live-to-blue gradient) and written again by: node ui/streamdeck/tools/icons.js
// Needs Playwright (Chromium). The PNGs are committed; this is only for when the mark changes.
//
// Sizes, as Stream Deck asks for them: the plugin's icon 144 (and @2x 288), the category's and the actions' in the
// list 28 / 20 (and @2x), white on clear, and the keys' default images 72 (and @2x 144). The Wall Connector action
// has its own two (wallconnector-action, wallconnector-key).
'use strict';

const path = require('path');
const fs = require('fs');

const OUT = path.join(__dirname, '..', 'com.sentrymate.stats.sdPlugin', 'images');
const PULSE = 'M7.5 17.5h4.2l2.6-6.3 3.4 9.6 2.4-5.4h4.4';

const plugin = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#5BEAD9"/><stop offset="1" stop-color="#4A7DFF"/></linearGradient></defs><rect x="1" y="1" width="30" height="30" rx="9" fill="url(#g)"/><path d="${PULSE}" fill="none" stroke="#06111C" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/></svg>`;
// list icons: white strokes on clear (Stream Deck tints them)
const mono = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect x="2.5" y="2.5" width="27" height="27" rx="8" fill="none" stroke="#FFFFFF" stroke-width="2.2"/><path d="${PULSE}" fill="none" stroke="#FFFFFF" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/></svg>`;
// the key before it is set up: the mark on the key's dark face
const key = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 144 144"><defs><linearGradient id="b" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#0B1120"/><stop offset="1" stop-color="#070B15"/></linearGradient><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#5BEAD9"/><stop offset="1" stop-color="#4A7DFF"/></linearGradient></defs><rect width="144" height="144" rx="20" fill="url(#b)"/><rect x="2.5" y="2.5" width="139" height="139" rx="18" fill="none" stroke="#3FE0D0" stroke-opacity="0.45" stroke-width="2"/><g transform="translate(36 30) scale(2.25)"><path d="${PULSE}" fill="none" stroke="url(#g)" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/></g><text x="72" y="122" text-anchor="middle" font-family="Inter, Segoe UI, Helvetica, Arial, sans-serif" font-weight="600" font-size="17" fill="#A7B4C8">Sentry Mate</text></svg>`;

// the Wall Connector action: a charger body with a bolt and its cable (the stat keys' mark is the pulse line)
const BODY = 'M10 4.5h12a3 3 0 0 1 3 3V19a3 3 0 0 1-3 3H10a3 3 0 0 1-3-3V7.5a3 3 0 0 1 3-3z';
const BOLT = 'M16.8 8.2l-3.6 5h3.2l-1.2 5 4-5.6h-3.2z';
const CABLE = 'M16 22v2.2c0 2.2 1.8 3.8 4 3.8h2.5';
const wcMono = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="${BODY}" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linejoin="round"/><path d="${BOLT}" fill="#FFFFFF"/><path d="${CABLE}" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round"/></svg>`;
const wcKey = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 144 144"><defs><linearGradient id="b" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#0B1120"/><stop offset="1" stop-color="#070B15"/></linearGradient><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#5BEAD9"/><stop offset="1" stop-color="#4A7DFF"/></linearGradient></defs><rect width="144" height="144" rx="20" fill="url(#b)"/><rect x="2.5" y="2.5" width="139" height="139" rx="18" fill="none" stroke="#3FE0D0" stroke-opacity="0.45" stroke-width="2"/><g transform="translate(36 14) scale(2.25)"><path d="${BODY}" fill="none" stroke="url(#g)" stroke-width="2.2" stroke-linejoin="round"/><path d="${BOLT}" fill="url(#g)"/><path d="${CABLE}" fill="none" stroke="url(#g)" stroke-width="2.2" stroke-linecap="round"/></g><text x="72" y="128" text-anchor="middle" font-family="Inter, Segoe UI, Helvetica, Arial, sans-serif" font-weight="600" font-size="16" fill="#A7B4C8">Wall Connector</text></svg>`;

const ICONS = [
  ['plugin', plugin, 144], ['category', mono, 28], ['action', mono, 20], ['key', key, 72],
  ['wallconnector-action', wcMono, 20], ['wallconnector-key', wcKey, 72],
];

/** Renders an SVG to a PNG of `size` px square (clear around it). */
async function png(page, svg, size) {
  await page.setViewportSize({ width: size, height: size });
  await page.setContent(`<!doctype html><html><body style="margin:0;background:transparent">${svg.replace('<svg ', `<svg width="${size}" height="${size}" `)}</body></html>`);
  return page.screenshot({ omitBackground: true, clip: { x: 0, y: 0, width: size, height: size } });
}

async function main() {
  const { chromium } = require('playwright');
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage();
    fs.mkdirSync(OUT, { recursive: true });
    for (const [name, svg, size] of ICONS) {
      fs.writeFileSync(path.join(OUT, `${name}.png`), await png(page, svg, size));
      fs.writeFileSync(path.join(OUT, `${name}@2x.png`), await png(page, svg, size * 2));
    }
  } finally {
    await browser.close();
  }
}

if (require.main === module) main().catch((e) => { console.error(e); process.exit(1); });
module.exports = { png };
