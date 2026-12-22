// Settings: Display and units (/settings/display): how numbers, words and maps look to each person. Their own
// choices (PATCH /api/v1/me/preferences) save at once and apply at once, and Interface size on this device is
// kept in this browser; below them, the server's default units, which an admin changes (PATCH /api/v1/settings).
// Where maps and addresses come from is in Settings: Maps and addresses; the release check in Settings: Server
// and access; the time zone for new cars in Settings: Cars. Old links to those sections lead there (MOVED).

import { h, replace, builtWith, settled } from '../shared/dom.js';
import { getUnits, format, rangeHint } from '../shared/units.js';
import { isSupportedLocale, onLocaleChange } from '../shared/i18n.js';
import { formatDate } from '../shared/time.js';
import { buildUrl, movedUrl, navigate } from '../shared/state.js';
import { soldParts, soldOptions } from '../core/carswitch.js';
import { packChoices } from '../shared/packs.js';
import { icon } from '../core/icons.js';
import { pageHead, pageTabs, panel } from '../core/page.js';
import { getPrefs, savePrefs, isAdmin, onPrefs } from '../core/prefs.js';
import { getInterface, onInterface } from '../core/display.js';
import { sizePicker, followSwitch, sizeNote, devicePicker, deviceNote, themeButtons } from '../core/account.js';
import { flash } from '../core/flash.js';
import { saveQueue } from '../core/saves.js';
import { firstReads, displayReads } from '../core/first-reads.js';
import { MAP_COLORS_CHOICES, MAP_COLORS_TEXT, mapStyles, pickStyle } from '../shared/maptiles.js';

export const id = 'settings-display';
export const css = true;

// used only when the server's list of packs can't be read
const PACKS = [['instrument', 'Instrument']];
const LOCALES = [['auto', "This browser's language"], ['en-US', 'English (United States)'], ['en-GB', 'English (United Kingdom)'], ['de-DE', 'German number and date style'], ['fr-FR', 'French number and date style'], ['nl-NL', 'Dutch number and date style']].filter(([v]) => v === 'auto' || isSupportedLocale(v));


const UNIT_WORDS = { km: 'km', mi: 'miles', c: '°C', f: '°F', bar: 'bar', psi: 'psi', car: 'as the car shows', ideal: 'ideal' };

// a row: the label and its explanation on the left, the control on the right
const setting = (title, text, control, cover = null) => h('div', { class: 'setting', cover }, h('div', null, h('h3', null, title), h('p', null, text)), h('div', { class: 'setting-control' }, control));

// buttons for one choice; onPick(value) saves it and returns false when the save failed, which puts
// the stored value back. seg.set(value) shows another value (a change elsewhere). readOnly: the
// buttons only show the value (disabled, so neither a click nor the keyboard changes them).
function choice(name, options, current, onPick, { readOnly = false } = {}) {
  let shown = String(current);
  const mark = (v) => { for (const b of seg.children) { const on = b.dataset.v === String(v); b.setAttribute('aria-pressed', String(on)); b.setAttribute('aria-checked', String(on)); } shown = String(v); };
  const seg = h('div', { class: 'seg', role: 'radiogroup', 'aria-label': name },
    options.map(([v, l]) => h('button', { class: 'seg-btn', type: 'button', role: 'radio', 'aria-checked': String(String(v) === String(current)), 'aria-pressed': String(String(v) === String(current)), dataset: { v: String(v) }, disabled: readOnly,
      onclick: readOnly ? null : async () => {
        const before = shown;
        if (String(v) === before) return;
        mark(v);
        if ((await onPick(v)) === false && shown === String(v)) mark(before);
      } }, l)));
  if (readOnly) seg.setAttribute('aria-disabled', 'true');
  seg.set = mark;
  return seg;
}

async function savePref(patch, what) {
  try { await savePrefs(patch); flash(`${what} saved.`); return true; } catch (e) { flash(`Could not save ${what.toLowerCase()}: ${e.message}`, { kind: 'error' }); return false; }
}

// The first reads; prefetch() warms them while the session is checked, and when a link here is under the pointer
// (not the map settings: a page with a map takes a warmed answer as fresh, and this page is where they change)
// (core/first-reads.js; the list of packs is read by packChoices, from the address it is warmed at there)
export const prefetch = (ctx) => firstReads('settings-display', ctx);

export async function mount(ctx) {
  // an old link to a section that moved (/settings/display#map-tiles): open it where it is now
  const moved = movedUrl(location.href);
  if (moved) { navigate(moved, { replace: true }); return; }
  const admin = isAdmin();
  let about = null, server = null, maps = null, packList = null, cars = null;
  const packsP = packChoices(ctx.api, { fallback: PACKS, current: (ctx.prefs || getPrefs())?.ui_pack || 'instrument' });
  [about, server, maps, cars, packList] = await Promise.all([...displayReads(ctx), packsP].map((p) => p.catch(() => null)));
  if (!ctx.alive()) return;
  const p = getPrefs() || {};
  const u = getUnits();

  /* ---------- your units */
  const segDist = choice('Distance', [['km', 'km and km/h'], ['mi', 'miles and mph']], u.distance, (v) => savePref({ units: { distance: v } }, 'Distance unit'));
  const segTemp = choice('Temperature', [['c', '°C'], ['f', '°F']], u.temperature, (v) => savePref({ units: { temperature: v } }, 'Temperature unit'));
  const segPres = choice('Pressure', [['bar', 'bar'], ['psi', 'psi']], u.pressure, (v) => savePref({ units: { pressure: v } }, 'Pressure unit'));
  const segRange = choice('Range', [['car', 'As the car shows'], ['ideal', 'Ideal']], u.range, (v) => savePref({ range: v }, 'Range'));
  // the server default under each choice, so a person sees what they override
  const defNote = () => h('p', { class: 'setting-note' });
  const defs = { distance: defNote(), temperature: defNote(), pressure: defNote(), range: defNote() };
  const paintDefaults = () => {
    for (const k of Object.keys(defs)) {
      const d = k === 'range' ? server?.range : server?.units?.[k];
      replace(defs[k], d ? ['Server default: ', h('b', null, UNIT_WORDS[d] || d), '. Your choice wins.'] : 'Server default not known.');
    }
  };
  const example = h('p', { class: 'setting-note example-line' });
  const paintExample = () => replace(example, icon('info', 'ico--sm'), ' Shown now as: ',
    h('b', null, format(100, 'distance')), ' · ', h('b', null, format(100, 'speed')), ' · ', h('b', null, format(20, 'temperature')), ' · ', h('b', null, format(290, 'pressure')),
    '. The server always sends metric values (100 km, 20 °C, 2.90 bar); only how you see them changes.');
  paintDefaults(); paintExample();
  ctx.onCleanup(onPrefs(() => {
    const n = getUnits();
    segDist.set(n.distance); segTemp.set(n.temperature); segPres.set(n.pressure); segRange.set(n.range);
    paintExample();
  }));

  const units = panel({ title: 'Units and range', icon: 'odo', side: h('span', { class: 'faint' }, 'Yours; saved at once') },
    setting('Distance and speed', 'Kilometres or miles, everywhere: drives, range, speed, efficiency, place radius.', [segDist, defs.distance], 'web.settings.general.unit-length'),
    setting('Temperature', 'Outside, cabin and battery temperatures.', [segTemp, defs.temperature], 'web.settings.general.unit-temperature'),
    setting('Tyre pressure', 'All four tyres and the recommended pressure.', [segPres, defs.pressure], 'web.settings.general.unit-pressure'),
    setting('Range', `${rangeHint()} Ideal range is the higher figure. Consumption is measured from the pack either way, so this only changes which range figure you see.`,
      [segRange, defs.range], 'web.settings.general.preferred-range'),
    example);

  /* ---------- your look */
  const dev = devicePicker('set-device');
  const devNoteEl = h('p', { class: 'setting-note', id: 'set-device-note' }, deviceNote());
  const size = sizePicker('set-size');
  const follow = followSwitch('set-follow');
  const pctIn = h('input', { class: 'input input--sm', id: 'set-size-pct', type: 'number', min: '75', max: '200', step: '1', value: String(getInterface().size), 'aria-label': 'Interface size in percent' });
  const sizeErr = h('p', { class: 'form-error', hidden: true });
  pctIn.addEventListener('change', async () => {
    const v = Math.round(Number(pctIn.value));
    if (!(v >= 75 && v <= 200)) { sizeErr.hidden = false; replace(sizeErr, icon('warn'), 'A size from 75 to 200%.'); return; }
    sizeErr.hidden = true;
    await savePref({ interface_size: v }, 'Interface size');
  });
  // the size saved, unless another one is being typed, or was refused
  const showPct = (saved) => {
    const typed = pctIn.value !== builtWith(pctIn, 'value') && Number(pctIn.value) !== saved;
    if (!typed || (document.activeElement !== pctIn && sizeErr.hidden)) settled(pctIn, String(saved));
  };
  const noteEl = h('p', { class: 'setting-note' }, sizeNote());
  ctx.onCleanup(onInterface((i) => { dev.sync(i); devNoteEl.textContent = deviceNote(); size.sync(i); follow.sync(i); showPct(i.size); noteEl.textContent = sizeNote(); }));
  const theme = themeButtons();
  const segMapColors = choice('Map colours', MAP_COLORS_CHOICES, p.map_colors || 'dimmed', (v) => savePref({ map_colors: v }, 'Map colours'));
  // the person's map style: Map, Satellite, ... among the maps an admin lets people switch to
  const styles = mapStyles(maps);
  const segMapStyle = styles.length > 1 ? choice('Map style', styles.map((x) => [x.id, x.short || x.name]), pickStyle(maps, p)?.id, (v) => savePref({ map_style: v }, 'Map style')) : null;
  const mapStyleNote = h('p', { class: 'setting-note' }, styles.length > 1 ? 'The switch on a map page changes it too.'
    : !maps ? 'The map settings could not be read.'
      : maps.tiles?.mode === 'online' ? 'This server offers one map, so there is nothing to pick.'
        // (offline without a map file: no map to speak of)
        : maps.tiles?.offline_present === false
          ? ['This server has no map yet: routes and places are drawn on a plain background. ', h('a', { class: 'link', href: '/settings/maps' }, 'Settings: Maps and addresses')]
          : 'Maps come from this server’s offline map, so there is one map to show.');
  ctx.onCleanup(onPrefs((pp) => {
    theme.sync(pp);
    segMapColors.set(pp?.map_colors || 'dimmed');
    segMapStyle?.set(pickStyle(maps, pp)?.id);
    settled(lang, pp?.language === 'en' ? 'en-US' : (pp?.language || 'auto'));
    settled(packSel, pp?.ui_pack || 'instrument');
    paintPackNote();
    paintMainCar(pp?.main_car ?? null);
    paintSwitch();
    paintLangExample();
    paintZone(pp);
  }));
  ctx.onCleanup(onLocaleChange(() => { paintExample(); paintLangExample(); }));
  const browserLang = (navigator.languages && navigator.languages[0]) || navigator.language || 'unknown';
  // the account's own time zone: Automatic (each car's own, as before) or one zone for everything shown
  const browserZone = (() => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || ''; } catch { return ''; } })();
  const allZones = (() => { try { return Intl.supportedValuesOf('timeZone'); } catch { return []; } })();
  const zoneSel = h('select', { class: 'select', id: 'set-zone', 'aria-label': 'Time zone',
    onchange: (e) => savePref({ time_zone: e.target.value || null }, 'Time zone') });
  const zoneExample = h('p', { class: 'setting-note' });
  const paintZone = (pp) => {
    const cur = pp?.time_zone || '';
    const list = [...new Set([...(cur ? [cur] : []), ...(browserZone ? [browserZone] : []), 'UTC', ...allZones])];
    replace(zoneSel, h('option', { value: '', selected: !cur }, 'Automatic: each car\'s own zone'),
      list.map((z) => h('option', { value: z, selected: z === cur }, z === browserZone ? `${z.replace(/_/g, ' ')} (this browser)` : z.replace(/_/g, ' '))));
    replace(zoneExample, icon('info', 'ico--sm'), ' ', cur
      ? ['Every time and date is shown in ', h('b', null, cur.replace(/_/g, ' ')), ': drives, charges, build dates, and the days, weeks and hours of day the statistics, charging, battery and trip pages count by. Prices stay the charging place\'s own days.']
      : 'Times are shown in the zone of the car they belong to, and pages without a car in the main car\'s.');
  };
  paintZone(p);
  const lang = h('select', { class: 'select', 'aria-label': 'Language and number style', onchange: (e) => savePref({ language: e.target.value }, 'Language') },
    LOCALES.map(([v, l]) => h('option', { value: v, selected: (p.language || 'auto') === v || (v === 'en-US' && p.language === 'en') }, v === 'auto' ? `${l} (${browserLang})` : l)));
  // every pack the server offers (GET /ui-packs); the one running now is the served pack
  const packHere = about?.ui_pack?.id || 'instrument';
  const packSel = h('select', { class: 'select', id: 'set-pack', 'aria-label': 'UI pack', onchange: async (e) => { const ok = await savePref({ ui_pack: e.target.value }, 'UI pack'); paintPackNote(); if (ok) paintSwitch(); } },
    packList.items.map((k) => h('option', { value: k.id, selected: (p.ui_pack || 'instrument') === k.id }, k.name)));
  // what the chosen pack is, in full under the picker (in the picker a phone cut it off)
  const packNote = h('p', { class: 'setting-note', id: 'set-pack-note' });
  function paintPackNote() { const t = packList.items.find((k) => k.id === packSel.value)?.blurb || ''; packNote.textContent = t ? `${t}.`.replace(/…\.$/, '…') : ''; packNote.hidden = !t; }
  paintPackNote();
  const switchBtn = h('button', { class: 'btn btn--sm', type: 'button', hidden: true, onclick: () => location.reload() }, 'Switch now');
  const switchNote = h('p', { class: 'setting-note', hidden: true }, 'The new pack is used the next time the app loads.');
  function paintSwitch() { const other = packSel.value !== packHere; switchBtn.hidden = !other; switchNote.hidden = !other; }
  paintSwitch();
  // Main car: the car pages without one in the address show (Fleet's sidebar, Travel's days, links); none
  // means the car looked at last. Sold cars wait in their own group unless one is the Main car.
  const mainCarSel = h('select', { class: 'select', id: 'set-main-car', 'aria-label': 'Main car', disabled: !cars,
    onchange: (e) => savePref({ main_car: e.target.value || null }, 'Main car') });
  function paintMainCar(chosen) {
    const opt = (c) => h('option', { value: c.id, selected: c.id === chosen }, c.name || c.id);
    const { main, sold } = soldParts(cars || [], chosen ? [chosen] : []);
    const missing = chosen && !(cars || []).some((c) => c.id === chosen);
    replace(mainCarSel,
      h('option', { value: '', selected: !chosen }, 'None (the car you looked at last)'),
      main.map(opt), soldOptions(sold, opt),
      missing ? h('option', { value: chosen, selected: true }, chosen) : null);
  }
  paintMainCar(p.main_car ?? null);
  // written with the app's own formatters, so it shows what the saved language really does
  const langExample = h('p', { class: 'setting-note' });
  const paintLangExample = () => replace(langExample, 'Example: ', h('b', null, format(1234.5, 'distance')), ', ', h('b', null, formatDate(ctx.api.now(), ctx.tz, { weekday: false, year: true })), '.');
  paintLangExample();
  const look = panel({ title: 'Look and language', icon: 'monitor', side: h('span', { class: 'faint' }, 'Yours; follows you to every screen') },
    setting('Theme', 'Light, dark, or follow this device. It is saved with your account, so every browser you sign in on uses it, and it is set before the page is drawn, so there is no flash.',
      [theme.el, h('p', { class: 'setting-note' }, 'Every page, chart and map has both a light and a dark look; screenshots in the help show either.')], ['shell.theme', 'web.settings.general.theme', 'shots.theme-note']),
    setting('Map colours', `${MAP_COLORS_TEXT} It does not apply to satellite pictures: photos always show as taken, never dimmed.`, segMapColors),
    setting('Map style', 'The map you see on map pages, among the ones an admin offers on this server.', [segMapStyle, mapStyleNote], null),
    setting('Interface size on this device', 'Only this browser on this device: kept here, not with your account, so a laptop with large display scaling and a desktop monitor can each have their own size. Automatic uses your account\'s Interface size below. A fixed size draws everything at that percent of the standard size, with nothing added for large screens.',
      [dev.el, devNoteEl]),
    setting('Interface size', 'Your account\'s size, on every device left at Automatic. Makes text, controls, tables, charts and maps bigger or smaller together. With Follow screen size on, a very large screen (a native 4K monitor) adds its own step on top. Browser zoom works on top of both.',
      [size.el, h('div', { class: 'row' }, h('label', { class: 'faint', for: 'set-size-pct' }, 'Any size:'), pctIn, h('span', { class: 'faint' }, '%')), sizeErr,
        h('div', { class: 'switch-row switch-row--inline' }, follow.el, h('label', { for: 'set-follow' }, 'Follow screen size')), noteEl]),
    setting('Language', 'The text is in English for now. This sets how numbers and dates are written. "This browser\'s language" follows the language your browser asks for; the app tells the browser which language the page is in.',
      [lang, langExample],
      ['shell.locale', 'web.settings.general.ui-language', 'web.shell.locale-negotiation']),
    setting('Time zone', 'The zone you see every time and date in, on every device you sign in on. Automatic shows each car\'s times in its own zone.',
      [zoneSel, zoneExample]),
    setting('UI pack', `The design of the whole app. ${about?.ui_pack?.name ? `This page is the ${about.ui_pack.name} pack ${about.ui_pack.version || ''}.` : ''} Your choice is used the next time the app loads where the server offers that pack.`,
      [h('div', { class: 'row pack-row' }, packSel, switchBtn), packNote, switchNote]),
    setting('Main car', 'The car shown on pages without one in their address: the sidebar on All cars, the days on Travel, and links to car pages. With none, the car you looked at last is shown.',
      [mainCarSel, cars ? null : h('p', { class: 'setting-note' }, 'The cars could not be read.')]));

  /* ---------- the server's defaults, which a person's own choice above wins over */
  const serverPanel = h('div', { class: 'settings-server' });
  // saved one at a time, also once the page is left (core/saves.js), and drawn again once the last one waiting is
  // answered, so a change still on its way stays on screen
  let owed = false;
  const saves = saveQueue(ctx, () => {
    if (!owed || saves.waiting || !ctx.alive()) return;
    owed = false;
    paintServer(); paintDefaults();
  });
  function patch(body, what) {
    return saves.run(async () => {
      try {
        server = await ctx.api.patch('settings', { version: server.version, ...body });
        owed = true;
        flash(`${what} saved.`);
        return true;
      } catch (e) {
        if (e?.name === 'AbortError') return false;
        if (e.status === 409) { server = await ctx.api.get('settings').catch(() => server); owed = true; flash('Someone else changed the settings; this page shows theirs now.', { kind: 'info' }); return false; }
        flash(`Could not save: ${e.message}`, { kind: 'error' });
        return false;
      }
    });
  }
  function paintServer() {
    if (!server) { replace(serverPanel, panel({ title: 'Server defaults', icon: 'server' }, h('p', { class: 'note' }, 'The server settings could not be loaded. Your own choices above still work.'))); return; }
    const ro = !admin;
    // a server choice: read-only (buttons disabled) for anyone but an admin
    const sChoice = (name, options, current, onPick) => choice(name, options, current, onPick, { readOnly: ro });
    replace(serverPanel,
      h('div', { class: 'settings-divider', role: 'separator', cover: 'web.settings.general.divider' }, h('span', null, 'Server defaults'), h('span', { class: 'faint' }, admin ? 'For everyone; you change them as an admin. A person’s own choice above wins over these.' : 'Set by an admin; shown here to read. Your own choices above win over these.')),
      panel({ title: 'Defaults for everyone', icon: 'server', side: ro ? h('span', { class: 'faint' }, 'Read only') : null },
        setting('Units', 'What an account sees until it picks its own units. Changing these updates everyone who has not chosen. A fresh server starts from the distance unit set on the car’s own screen, once its CAN Bridge has sent it.',
          h('div', { class: 'row' },
            sChoice('Default distance', [['km', 'km'], ['mi', 'mi']], server.units?.distance, (v) => patch({ units: { distance: v } }, 'Default distance unit')),
            sChoice('Default temperature', [['c', '°C'], ['f', '°F']], server.units?.temperature, (v) => patch({ units: { temperature: v } }, 'Default temperature unit')),
            sChoice('Default pressure', [['bar', 'bar'], ['psi', 'psi']], server.units?.pressure, (v) => patch({ units: { pressure: v } }, 'Default pressure unit')))),
        setting('Range', `As the car shows, or ideal, for accounts that have not chosen. ${rangeHint()}`, sChoice('Default range', [['car', 'As the car shows'], ['ideal', 'Ideal']], server.range, (v) => patch({ range: v }, 'Default range')))));
  }
  paintServer();

  replace(ctx.view,
    pageHead({ title: ctx.info.title, purpose: ctx.info.purpose }),
    pageTabs('Display and maps', [{ label: 'Display and units', href: '/settings/display', on: true }, { label: 'Maps and addresses', href: '/settings/maps' }]),
    h('div', { class: 'settings-stack' },
      h('p', { class: 'note saving-note', cover: 'web.settings.general.autosave' }, icon('check', 'ico--sm'), ' Every change here is saved at once; there is no Save button. A short note confirms it, and your choices follow you to every browser you sign in on.'),
      h('div', { class: 'settings-pair' }, units, look), serverPanel));
  ctx.ready();
}
