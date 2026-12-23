// Settings: Cars (/settings/cars and /settings/cars/{car}): per-car settings, and how each car's CAN
// Bridge is tied to it. Without a car: every car the account sees (searched and paged by the server),
// keys waiting for a car, and how a car appears. With a car: its name, what it reports about itself,
// its upload tokens and CAN Bridge keys (with the outcome of its uploads; an admin names a key, can-key-name.js), a link
// to the SMO app's own log (settings-app-log.js), its
// Live stream switch (#live-stream: while it is on, the car's CAN Bridge streams its values with the car's upload
// token; off until an admin turns it on with their password; never for a sold car) and, under it, whether the car's
// Overview shows the stream (#live-overview: only while the stream is on, on and off with it), its time zone, battery
// chemistry, reference values, free Supercharging as dated ranges, and its data sources (#data-sources: the
// live inputs' priority order, gap filling from an import, a link to the overlaps). Every change saves at once
// (PATCH with the object's version) and a short note confirms it. Last on it, for an admin who sees every car: "Remove
// this car" (#remove-car, settings-cars-remove.js). The index also holds the time zone a new car
// starts in (#default-tz: the server's default_time_zone).

import { h, replace, keepFocus, builtWith, setTitle as docTitle } from '../shared/dom.js';
import * as state from '../shared/state.js';
import { invalidate } from '../shared/api.js';
import { isValidZone, dayKey, formatDayKey, zoneSourceText } from '../shared/time.js';
import { convert, toMetric, unitLabel, format, getUnits } from '../shared/units.js';
const num = (v) => String(Math.round(v * 10) / 10);
import { icon } from '../core/icons.js';
import { pageHead, panel, panelLink, kv, tag, pill, note } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { field as baseField, showApiError, once } from '../core/form.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { saveQueue } from '../core/saves.js';
import { openDialog, confirmDialog } from '../core/dialog.js';
import { openCarSwitcher, SWITCH_KEYS } from '../core/carswitch.js';
import { carChanged } from '../core/frame.js';
import { dateTime, date, time, ago, agoEl, tzName, carMeta, statePill } from '../core/fmt.js';
import { deviceText, deviceWords, renameKeyButton } from './can-key-name.js';
import { deviceName } from '../shared/devices.js';
import { askPassword } from './settings-server-move.js';
import { askRemove, carWords, followRemoval, leaveRemoved, loadRemovals, mayRemove, removalFailed, removalsPanel, removePanel } from './settings-cars-remove.js';
import { carThumb, pictureUrl } from './car-picture.js';
import { readPicture, openFit, PictureError, cropText } from './car-picture-fit.js';
import { paintOf, paintWords } from './car-paint.js';
import { LIVE_FRESH_MS } from './live-now.js';
import { addressPart, readNetwork } from '../core/address.js';
import { rhUrl } from '../shared/reach.js';

export const id = 'settings-cars';
export const css = true;
export const title = (ctx) => (ctx.car ? 'Car settings' : 'Settings: Cars');

const enc = encodeURIComponent;
const KEEP = Symbol('keep');   // returned by an onFields that shows the server's words on a list it keeps as typed

// the fields of the car page as drawn now, by their API path: after a save that failed the page is drawn again
// from what is saved, and the message a field shows (a 422) is put on the field that takes the place of it
let fieldsNow = new Map();
function field(opts) {
  const f = baseField(opts);
  fieldsNow.set(f.path, f);
  return f;
}
// the field on the page now in the place of `f`: the page may have been drawn again since `f` was sent, and the server's
// words belong on the one that is seen
const seen = (f) => fieldsNow.get(f.path) || f;
const SOURCE = { can: ['From SMO', 'live'], vin: ['From VIN', 'plain'], owner: ['Typed', 'warm'], teslamate: ['From TeslaMate', 'plain'], tesla_api: ['From the Tesla API', 'plain'] };
const CHEM = { auto: 'Automatic', lfp: 'LFP (iron phosphate)', nca_nmc: 'NCA / NMC (nickel)' };
const CONFIG_ROWS = [
  ['trim', 'Trim'], ['drivetrain', 'Drivetrain'], ['performance_package', 'Performance package'], ['pack_kwh_code', 'Pack code'],
  ['wheel', 'Wheels'], ['paint', 'Paint'], ['roof', 'Roof'], ['spoiler', 'Spoiler'], ['right_hand_drive', 'Right-hand drive'],
  ['map_region', 'Map region'], ['supercharging_access', 'Supercharging access'],
];
// the four live inputs, highest priority first, as the server orders them when nothing is chosen
const SOURCE_ORDER = ['smo', 'tesla_api', 'teslafi_api', 'teslamate_local'];
const INPUT_LABEL = { smo: 'SMO', smo_live: 'Live stream', tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'local TeslaMate' };
const yesNo = (v) => (v === true ? 'Yes' : v === false ? 'No' : v);

// a row: the label and its explanation on the left, the control on the right (the app's .setting)
const setting = (titleText, text, control, cv = null) => h('div', { class: 'setting', cover: cv },
  h('div', null, h('h3', null, titleText), text ? h('p', null, text) : null), h('div', { class: 'setting-control' }, control));

// the currency codes this browser knows (ISO 4217), or null where it cannot say: then any three letters go to the server
const KNOWN_CURRENCIES = (() => { try { return new Set(Intl.supportedValuesOf('currency')); } catch { return null; } })();
const soldText = (c) => (c.sold_date ? `Sold on ${formatDayKey(c.sold_date)}` : 'Sold (date not given)');

// the sentence for an error that did not land under a field
const errText = (e) => (e?.fields ? Object.values(e.fields).join(' ') : errorWords(e).text);
// (the page was left: the router's own note says what was refused, core/router.js counted())
const left = (e) => e?.name === 'AbortError';

/** How a car appears: the steps, shown as the empty state and as a note beside the car picker. */
function howCarsAppear(admin) {
  return h('ol', { class: 'sc-steps' },
    h('li', null, h('b', null, 'Install the CAN Bridge app'), ' on the Screenmate One (or another logger, such as a Raspberry Pi) in the car.'),
    admin
      ? h('li', null, h('b', null, 'Make an upload token'), ' with ', h('b', null, 'Make upload token'), ' under Upload tokens for a new car, and enter it in the app. It is shown once, so copy it straight in.')
      : h('li', null, h('b', null, 'Enter an upload token'), ' in the app. An admin makes one on this page.'),
    h('li', null, h('b', null, 'Wait for the first log.'), ' The car shows up here by itself, with its model and year from the VIN prefix. Name it, and set its time zone.'),
    h('li', null, h('b', null, 'Or a Tesla account'), ' (optional): added under Settings: Integrations, its cars are read from the Tesla API once each is matched to a car here or to a new car.'),
    h('li', null, h('b', null, 'A second logger'), ' in the same car (a new Screenmate, a reinstall, a Pi) brings a new key. It waits under Keys waiting until it is tied to the car.'));
}

/**
 * The dialog that shows a new token, once: the three fields of the CAN Bridge app's "Second Sentry Six Manager"
 * section (server address, token, certificate SHA-256), each with its own Copy button.
 */
async function showSecret(ctx, t, titleText, after) {
  const app = t.app || { address: null, token: t.secret, certificate_sha256: null };
  const row = (label, value, explain, secret = false) => {
    const input = h('input', { class: 'input mono sc-secret', readonly: true, value: value || '', 'aria-label': label, onfocus: (e) => e.target.select() });
    const said = h('span', { class: 'faint sc-copied', 'aria-live': 'polite' });
    return h('div', { class: ['sc-app-row', secret && 'sc-app-row--secret'] },
      h('p', { class: 'sc-app-label' }, label, secret ? tag('shown once', 'warm') : null),
      value ? h('div', { class: 'row sc-secret-row' }, input,
        h('button', { class: 'btn btn--sm', type: 'button', onclick: async () => {
          try { await navigator.clipboard.writeText(value); said.textContent = 'Copied.'; } catch { input.select(); said.textContent = 'It is selected: press Ctrl+C (on a phone, tap Copy) to copy it.'; }
        } }, icon('copy', 'ico--sm'), 'Copy'), said) : h('p', { class: 'faint' }, 'Not known to this server: an admin sees it under Settings: Server and access.'),
      h('p', { class: 'form-hint' }, explain));
  };
  // (the token is shown at once: the address follows when the server has said how this page reached it)
  const address = h('div', null, h('p', { class: 'faint' }, 'Looking up the server address…'));
  readNetwork(ctx).then((network) => replace(address, addressPart({ network, kind: 'upload', inside: Number(/:(\d+)\//.exec(app.address || '')?.[1]) || null, who: 'the CAN Bridge',
    draw: (at) => (at ? row('Server address', rhUrl('https', at, '/api/can/logs'), 'Where the app sends its logs: this server\'s upload port, over HTTPS.') : h('p', { class: 'faint' }, 'Choose or enter the address first.')) })));
  await openDialog({
    title: titleText, wide: true,
    body: [
      h('p', null, 'In the CAN Bridge app, open ', h('b', null, 'Second Sentry Six Manager'), ' and fill in these three fields. ', h('b', null, 'The token is shown only now:'), ' the server keeps only a check value, so nobody can read it back later. If it is lost, make a new one and revoke this one.'),
      h('div', { class: 'sc-app' },
        address,
        row('Token', app.token || t.secret, 'Lets the app upload. Keep it like a password.', true),
        row('Certificate SHA-256', app.certificate_sha256, 'The app trusts this server by this fingerprint, so it needs no certificate authority. It stays the same across restarts, updates and moves.')),
      h('p', { class: 'note' }, after),
    ],
    actions: [{ label: 'I have copied them', value: true, kind: 'primary' }],
  });
}

const tokenState = (t) => (t.revoked ? pill('Revoked', { tone: 'plain' }) : t.last_upload_ms ? pill('In use', { tone: 'live' }) : pill('Not used yet', { tone: 'warm' }));
const tokenStateText = (t) => (t.revoked ? 'revoked' : t.last_upload_ms ? 'in use' : 'not used yet');

// when the car's newest CAN Bridge log arrived: null for none, undefined from a server that does not say it (its
// received_ms is the newest data of any input, a Tesla API answer too: never called an upload)
const smoReceived = (c) => (c.now ? c.now.smo_received_ms : null);
function lastUpload(c) {
  const at = smoReceived(c);
  if (at === undefined && c.now.received_ms) return h('span', { class: 'faint', title: 'The newest data of any input, not only an upload.' }, 'Data ', agoEl(c.now.received_ms, c.time_zone));
  return at ? agoEl(at, c.time_zone) : 'Never';
}
const QUIET_MS = 3_600_000;   // no log for this long: the car's logger is quiet

/* ====================================================================== the page */

export async function mount(ctx) {
  if (!ctx.car) return mountIndex(ctx);
  return mountCar(ctx);
}

/* ---------------------------------------------------------------------- /settings/cars */

async function mountIndex(ctx) {
  const admin = ctx.admin;
  let status = null, waiting = null, fresh = null, removals = [];
  try {
    [status, waiting, fresh, removals] = await Promise.all([
      ctx.api.get('setup/status').catch(() => null),
      admin ? ctx.api.get('can-keys', { assigned: 'false', limit: 100 }) : Promise.resolve(null),
      admin ? ctx.api.get('upload-tokens', { limit: 100 }) : Promise.resolve(null),
      loadRemovals(ctx),
    ]);
  } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;

  const noCars = status && status.cars === 0;
  const empty = h('section', { class: 'panel panel-pad sc-empty', cover: 'web.settings.car.empty-state', hidden: !noCars },
    emptyState({ icon: 'car', title: 'No cars yet', text: 'A car appears here when its CAN Bridge (SMO) uploads its first log. No Tesla account is needed; adding one (Settings: Integrations) is an optional second input, and its cars can be matched to new cars here.' }),
    howCarsAppear(admin));

  const table = noCars ? null : dataTable(ctx, {
    title: 'Cars', icon: 'car', path: 'cars', params: { sort: 'custom' }, label: 'Cars and their settings', csvName: 'cars',
    note: 'In your own car order. Search finds a car by name, model or VIN prefix. Open a car to change its settings.',
    side: h('input', { class: 'input sc-search', type: 'search', placeholder: 'Find a car', 'aria-label': 'Find a car',
      oninput: (e) => { clearTimeout(e.target._t); e.target._t = setTimeout(() => table.setParams({ search: e.target.value.trim() || null }), 200); } }),
    columns: [
      { key: 'name', label: 'Car', render: (c) => [h('a', { class: 'link', href: state.buildUrl('settings-cars', { car: c.id }) }, c.name), state.isSold(c) ? [' ', tag('Sold', 'plain')] : null], csv: (c) => c.name },
      { key: 'model', label: 'Model and year', render: (c) => carMeta(c) || '—', csv: (c) => carMeta(c) },
      { key: 'vin_prefix', label: 'VIN prefix', render: (c) => h('span', { class: 'mono' }, c.vin_prefix || '—') },
      { key: 'time_zone', label: 'Time zone', render: (c) => c.time_zone || '—' },
      // (a sold car's last state is not how it is now)
      { key: 'state', label: 'Now', render: (c) => (state.isSold(c) ? h('span', { class: 'faint' }, 'Sold') : statePill(c.now?.state || 'unknown', { stale: c.now?.stale })),
        csv: (c) => (state.isSold(c) ? 'sold' : c.now?.state || 'unknown') },
      { key: 'last', label: 'Last upload', render: lastUpload, csv: (c) => smoReceived(c) ?? '' },
    ],
    rowHref: (c) => state.buildUrl('settings-cars', { car: c.id }),
    empty: () => emptyState({ icon: 'search', title: 'No car matches', text: 'Search looks at the name, the model and the VIN prefix. Clear the search to see every car.' }),
  });

  const waitPanel = admin ? waitingTable(ctx, waiting?.items || [], null, () => ctx.reload(), noCars) : null;
  const newTokens = admin ? newCarTokens(ctx, fresh?.items || [], noCars) : null;
  const zone = defaultZonePanel(ctx, admin);

  replace(ctx.view,
    pageHead({ title: ctx.info.title, purpose: ctx.info.purpose }),
    h('div', { class: 'settings-stack' },
      h('p', { class: 'note saving-note', cover: 'web.settings.car.autosave' }, icon('check', 'ico--sm'),
        admin ? ' Every change on these pages is saved at once, but for the default price of a car, which has a Save button. A short note confirms it.' : ' Car settings are changed by an admin; you can read them here.'),
      mayRemove(ctx) ? removalsPanel(ctx, removals) : null,
      empty,
      noCars ? newTokens : null,
      table ? table.el : null,
      noCars ? null : newTokens,
      waitPanel,
      zone.el,
      noCars ? null : panel({ title: 'How a car appears', icon: 'info' }, howCarsAppear(admin))));
  await zone.ready;
  if (table) await table.ready;
  if (!ctx.alive()) return;
  ctx.ready();
}

/* ---------------------------------------------------------------------- time zone for new cars (index) */

/**
 * The zone a new car starts in (#default-tz; the server's default_time_zone, PATCH /settings with its version).
 * An admin changes it; others read it. Each car keeps its own zone after that.
 */
function defaultZonePanel(ctx, admin) {
  // (it is every car's: the server takes it from an admin who sees every car only)
  const mayEdit = admin && ctx.me?.cars === 'all';
  const el = panel({ title: 'Time zone for new cars', icon: 'clock', id: 'default-tz', side: mayEdit ? null : h('span', { class: 'faint' }, 'Read only') });
  let server = null;
  const browserZone = (() => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone; } catch { return null; } })();
  const ZONES = (() => { try { return Intl.supportedValuesOf('timeZone'); } catch { return []; } })();
  const saves = saveQueue(ctx);
  let shown = null; // the field drawn last: the page may have been drawn again since a save was sent
  const save = (zone) => saves.run(async () => {
    let bad = null;
    try {
      server = await ctx.api.patch('settings', { version: server.version, default_time_zone: zone });
      flash('Time zone for new cars saved.');
    } catch (e) {
      if (left(e)) return;
      if (e.status === 409) { server = await ctx.api.get('settings').catch(() => server); flash('Someone else changed the settings; this page shows theirs now.', { kind: 'info' }); }
      else if (e.fields) bad = Object.values(e.fields).join(' ');
      else flash(`Could not save the time zone for new cars: ${errText(e)}`, { kind: 'error' });
    }
    // (another one waits: it draws the panel once it is answered)
    if (!ctx.alive() || saves.waiting > 1) return;
    keepFocus(el, paint);
    if (bad) shown?.setError(bad);
  });
  function paint() {
    if (!server) { replace(el, el.firstChild, h('p', { class: 'note' }, 'The server settings could not be read.')); return; }
    const z = server.default_time_zone || 'UTC';
    const f = field({ label: 'Time zone for new cars', name: 'sc-default-tz', path: 'default_time_zone', value: z, hint: 'A zone name such as America/Chicago. Type to search the list.', attrs: { list: 'sc-default-zones', disabled: !mayEdit, autocomplete: 'off', spellcheck: 'false' } });
    shown = f;
    f.input.addEventListener('change', () => {
      const v = f.input.value.trim();
      if (!isValidZone(v)) { f.setError('Not a time zone this browser knows: pick one from the list, such as America/Chicago.'); return; }
      save(v);
    });
    const row = setting('The zone a new car starts in', 'Its days, weeks and prices by time of day, until the car\'s position or someone sets its own. Each car keeps its own zone after that: open a car above to change it.',
      [f.el, h('datalist', { id: 'sc-default-zones' }, ZONES.map((x) => h('option', { value: x }))),
        browserZone && browserZone !== z && mayEdit ? [h('button', { class: 'btn btn--sm', type: 'button', 'aria-label': `Use this browser's zone, ${browserZone}`, onclick: () => save(browserZone) }, icon('globe', 'ico--sm'), 'Use this browser’s zone'),
          h('p', { class: 'setting-note' }, `This browser is in ${browserZone}.`)] : null]);
    const head = el.firstChild;
    replace(el, head, row);
  }
  const ready = ctx.api.get('settings').then((x) => { server = x; }).catch(() => null).then(() => { if (ctx.alive()) paint(); });
  return { el, ready };
}

/* ---------------------------------------------------------------------- upload tokens for a new car (index) */

function newCarTokens(ctx, rows, noCars) {
  const tz = ctx.tz;
  let list = rows;
  async function reloadList(fallback) {
    list = (await ctx.api.get('upload-tokens', { limit: 100 }).catch(() => null))?.items || fallback;
    if (ctx.alive()) t.setRows(list);
  }
  async function make() {
    let tok;
    try { tok = await ctx.api.post('upload-tokens', {}); } catch (e) { if (!left(e)) flash(`Could not make a token: ${errText(e)}`, { kind: 'error' }); return; }
    await showSecret(ctx, tok, 'Upload token for a new car', 'The first log sent with it makes the car here, named after its model and VIN prefix until you name it. The token then moves to that car\'s own page.');
    await reloadList([tok, ...list]);
  }
  async function revoke(x) {
    if (!(await confirmDialog(`Revoke upload token ${x.id}? A logger that has it can no longer bring in a car with it.`, { title: 'Revoke the token?', ok: 'Revoke', danger: true }))) return;
    try {
      const r = await ctx.api.del(`upload-tokens/${enc(x.id)}`);
      flash(`Token ${x.id} revoked.`);
      await reloadList(list.map((y) => (y.id === x.id ? { ...y, ...r } : y)));
    } catch (e) { if (!left(e)) flash(`Could not revoke the token: ${errText(e)}`, { kind: 'error' }); }
  }
  const t = dataTable(ctx, {
    title: 'Upload tokens for a new car', icon: 'lock', rows: list, label: 'Upload tokens for a car that has not uploaded yet', csvName: 'new-car-tokens', cover: 'web.settings.car.empty-state',
    note: noCars
      ? 'Step 2 above: make a token here and enter it in the CAN Bridge app. The car appears on this page with its first log.'
      : 'For a car that is not here yet: its first log makes the car. For a car already here, make the token on its own page instead, so the logs go to that car.',
    side: h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: once(make) }, icon('plus', 'ico--sm'), 'Make upload token'),
    sort: { key: 'created', dir: 'desc' },
    columns: [
      { key: 'id', label: 'Token', render: (x) => h('span', { class: 'mono' }, x.id), sort: true },
      { key: 'created', label: `Made (${tzName(tz)})`, value: (x) => x.created_ms, sort: true, render: (x) => dateTime(x.created_ms, tz), csv: (x) => x.created_ms },
      { key: 'state', label: 'State', value: (x) => (x.revoked ? 1 : 0), sort: true, render: tokenState, csv: tokenStateText },
      { key: 'act', label: '', csv: false, render: (x) => (x.revoked ? null : h('button', { class: 'btn btn--sm btn--danger', type: 'button', onclick: once(() => revoke(x)) }, icon('x', 'ico--sm'), 'Revoke')) },
    ],
    empty: () => emptyState({ icon: 'lock', title: 'No token for a new car', text: noCars ? 'Press Make upload token to get the first car in.' : 'None is waiting for a car. Press Make upload token when a new car joins.' }),
  });
  return t.el;
}

/* ---------------------------------------------------------------------- keys waiting (both routes) */

function waitingTable(ctx, rows, car, after, noCars = false) {
  const tz = ctx.tz;
  const assign = async (k, preferred) => {
    try {
      await ctx.api.patch(`can-keys/${enc(k.key)}`, preferred ? { car: car.id, preferred: true } : { car: car.id });
      flash(`Key ${k.key} is now tied to ${car.name}${preferred ? ' and preferred' : ''}. Its waiting logs are being read.`);
      if (ctx.alive()) after();
    } catch (e) { if (!left(e)) flash(`Could not assign the key: ${errText(e)}`, { kind: 'error' }); }
  };
  return dataTable(ctx, {
    title: 'Keys waiting for a car', icon: 'lock', rows, label: 'CAN Bridge keys waiting to be assigned', csvName: 'keys-waiting',
    note: car
      ? `A CAN Bridge signs every log with its own key. These keys uploaded logs but are not tied to any car yet; their logs wait, unread. Tie one to ${car.name} only if it records this car.`
      : noCars
        ? 'A CAN Bridge signs every log with its own key. These keys uploaded logs but are not tied to any car yet; their logs wait, unread. There is no car to tie them to until the first car appears; then open it and assign the key there.'
        : 'A CAN Bridge signs every log with its own key. These keys uploaded logs but are not tied to any car yet; their logs wait, unread. Open the car it records to assign it.',
    sort: { key: 'first', dir: 'desc' },
    columns: [
      { key: 'key', label: 'Key', render: (k) => h('span', { class: 'mono' }, k.key), sort: true },
      { key: 'device', label: 'Device', value: deviceWords, csv: deviceWords, sort: true,
        render: (k) => h('span', { class: 'row sc-dev' }, deviceText(k), renameKeyButton(ctx, k, ctx.admin, after)) },
      { key: 'first', label: car ? 'First upload' : `First upload (${tzName(tz)})`, value: (k) => k.first_seen_ms, sort: true, render: (k) => dateTime(k.first_seen_ms, tz), csv: (k) => k.first_seen_ms },
      { key: 'last', label: 'Last upload', value: (k) => k.last_upload_ms, sort: true, render: (k) => (k.last_upload_ms ? agoEl(k.last_upload_ms, tz) : 'Never'), csv: (k) => k.last_upload_ms ?? '' },
      { key: 'logs_waiting', label: 'Logs waiting', num: true, sort: true, render: (k) => format(k.logs_waiting ?? 0, 'count') },
      { key: 'act', label: car ? 'Assign' : 'What to do', csv: false, render: (k) => (car
        ? h('div', { class: 'row sc-acts' },
          h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: once(() => assign(k, false)) }, icon('plus', 'ico--sm'), h('span', { class: 'name-cut', title: `Assign to ${car.name}` }, `Assign to ${car.name}`)),
          h('button', { class: 'btn btn--sm', type: 'button', onclick: once(() => assign(k, true)) }, 'Assign and prefer'))
        : h('span', { class: 'faint' }, noCars ? 'No car to tie it to yet. Once a car appears, open it and Assign' : 'Open its car, then Assign')) },
    ],
    empty: () => emptyState({ icon: 'check', title: 'No keys waiting', text: 'Every CAN Bridge that uploaded is tied to a car. A key waits here when a new logger uploads with a key the server has not tied to a car.' }),
  }).el;
}

/* ---------------------------------------------------------------------- /settings/cars/{car} */

async function mountCar(ctx) {
  const admin = ctx.admin;
  const cid = ctx.car.id;
  const S = { car: null, settings: null, tokens: [], keys: [], waiting: [], health: null, battery: null, cars: null, currency: null, live: null };

  // first: the page's first load reuses the car the router read a moment ago; later loads ask again
  async function load(first = false) {
    const [car, settings, tokens, keys, waiting, health, battery, cars, live] = await Promise.all([
      ctx.api.get(`cars/${enc(cid)}`, null, first ? { maxAgeMs: 5000 } : undefined),
      ctx.api.get(`cars/${enc(cid)}/settings`),
      admin ? ctx.api.get(`cars/${enc(cid)}/upload-tokens`, { limit: 100 }) : null,
      admin ? ctx.api.get('can-keys', { car: cid, limit: 100 }) : null,
      admin ? ctx.api.get('can-keys', { assigned: 'false', limit: 100 }) : null,
      ctx.api.get(`cars/${enc(cid)}/health`).catch(() => null),
      ctx.api.get(`cars/${enc(cid)}/battery`).catch(() => null),
      ctx.api.page('cars', { sort: 'custom', limit: 8 }).catch(() => null),
      // the live stream switches of the cars the admin sees (this car's is read from them)
      admin ? ctx.api.get('integrations/live-links').catch(() => null) : null,
    ]);
    Object.assign(S, { car, settings, tokens: tokens?.items || [], keys: keys?.items || [], waiting: waiting?.items || [], health, battery, cars, live });
    // the currency for an empty default price: the one the car's charges cost most in
    if (!S.currency) S.currency = settings.default_price_per_kwh?.currency || topCurrency(await ctx.api.get(`cars/${enc(cid)}/charges`, { limit: 1 }).catch(() => null));
  }
  let removal = null; // this car's own removal, not done yet
  let following = false; // it is being removed: the page shows that alone
  try {
    [, removal] = await Promise.all([load(true), loadRemovals(ctx).then((xs) => xs.find((x) => x.car === cid) || null)]);
  } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;

  if (removal && !removalFailed(removal)) { followRemoval(ctx, S.car); ctx.ready(); return; }

  const car = () => S.car;
  const tz = () => S.car.time_zone || ctx.tz;
  const ro = !admin;
  const dis = (el) => { if (ro) el.setAttribute('disabled', ''); return el; };

  /* ---- saving: the car (name, time zone) and its settings, each with its version and its own queue: one save at a
     time, and those that wait go on when the page is left (core/saves.js). */
  const saves = { car: saveQueue(ctx), settings: saveQueue(ctx) };
  // repaint once the last waiting save of an object is answered, so a repaint never drops a change still on its way
  const settle = (kind) => { if (saves[kind].waiting <= 1) paintAll(); };

  /* Text typed and not saved (a price waiting for its Save button, a value that was refused) stays when the page is
     drawn again after another save. `answered`: the text of the fields a save was answered for since the last drawing;
     those show what is saved. */
  const answered = new Map();
  // the fields `body` saves, with their text now (path 'config.x' is the body's config: { x })
  const sending = (body) => [...fieldsNow].filter(([path]) => {
    const [a, b] = path.split('.');
    return a in body && (a !== 'config' || b in body.config);
  }).map(([path, f]) => [path, f.input.value]);
  const answer = (sent) => { for (const [path, text] of sent) answered.set(path, text); };
  const onPage = (f) => Object.values(slots).some((x) => x.contains(f.input));
  const unsaved = (path, f) => onPage(f) && !f.input.disabled && f.input.value !== (builtWith(f.input, 'value') ?? '') && answered.get(path) !== f.input.value;
  function typedText() {
    const kept = [];
    for (const [path, f] of fieldsNow) {
      const error = f.error();
      if (unsaved(path, f)) kept.push({ path, text: f.input.value, error });
      else if (error && onPage(f)) kept.push({ path, text: null, error }); // (refused, and back to what is saved)
    }
    answered.clear();
    return kept;
  }
  function putText(kept) {
    for (const { path, text, error } of kept) {
      const f = fieldsNow.get(path);
      if (!f || f.input.disabled) continue;
      if (text !== null) f.input.value = text;
      f.setError(error);
    }
  }
  // a word half typed or a press half done: the drawing waits until it is over, so it swallows neither
  let pressed = false, drawOwed = false;
  const busy = () => pressed || [...fieldsNow].some(([path, f]) => f.input === document.activeElement && unsaved(path, f));
  const drawSoon = () => setTimeout(() => { if (drawOwed) paintAll(); }, 0);

  function patchCar(body, what, f = null) {
    const sent = sending(body);
    return saves.car.run(async () => {
      try {
        S.car = await ctx.api.patch(`cars/${enc(cid)}`, { version: S.car.version, ...body }).finally(() => answer(sent));
        invalidate('cars');
        if (ctx.car) Object.assign(ctx.car, { name: S.car.name, time_zone: S.car.time_zone, time_zone_source: S.car.time_zone_source });
        carChanged(S.car);
        if (f) seen(f).setError(null);
        flash(`${what} saved.`);
        // a sale turns the car's live stream on its Overview off on the server: the switches are read again with it
        if ('sold' in body && admin) S.live = await ctx.api.get('integrations/live-links').catch(() => S.live);
        settle('car');
      } catch (e) {
        if (left(e)) return;
        if (e.status === 409) { await refresh(); flash('Someone else changed this car; the page shows their change now. Try again.', { kind: 'info' }); return; }
        failed('car', () => {
          if (f && e.fields) showApiError({ fields: [seen(f)], setMessage: (t) => t && flash(t, { kind: 'error' }) }, e);
          else flash(`Could not save ${what.toLowerCase()}: ${errText(e)}`, { kind: 'error' });
        });
      }
    });
  }
  // onAnswer: runs once the server answered, before the page is drawn again
  function patchSettings(body, what, onFields = null, onAnswer = null) {
    const sent = sending(body);
    return saves.settings.run(async () => {
      try {
        S.settings = await ctx.api.patch(`cars/${enc(cid)}/settings`, { version: S.settings.version, ...body }).finally(() => { answer(sent); onAnswer?.(); });
        // (the reason of an earlier try, refused while this one waited, goes with the save)
        for (const [path, text] of sent) { const f = fieldsNow.get(path); if (f?.input.value === text) f.setError(null); }
        flash(`${what} saved.`);
        settle('settings');
        return true;
      } catch (e) {
        if (left(e)) return false;
        if (e.status === 409) { await refresh(); flash('Someone else changed these settings; the page shows theirs now. Try again.', { kind: 'info' }); return false; }
        let keep = false;
        failed('settings', () => {
          if (onFields && e.fields) keep = onFields(e.fields) === KEEP;
          else flash(`Could not save ${what.toLowerCase()}: ${errText(e)}`, { kind: 'error' });
        }, () => keep);
        return false;
      }
    });
  }
  async function refresh() {
    if (following) return;
    try { await load(); } catch (e) { if (!left(e)) flash(`Could not load the car again: ${errText(e)}`, { kind: 'error' }); return; }
    if (ctx.alive()) paintAll();
  }

  /* ---- slots, painted again after each change */
  const slots = { car: h('div'), look: h('div'), uploads: h('div', { class: 'settings-stack' }), tz: h('div'), battery: h('div'), refs: h('div'), charging: h('div'), sources: h('div'), remove: h('div') };
  for (const x of Object.values(slots)) {
    ctx.on(x, 'pointerdown', (e) => { pressed = e.button === 0; });
    ctx.on(x, 'focusout', drawSoon);
  }
  // (after the click the press brings)
  for (const t of ['pointerup', 'pointercancel']) ctx.on(window, t, () => { pressed = false; drawSoon(); });

  function paintAll() {
    if (!ctx.alive() || following) return;
    drawOwed = busy();
    if (drawOwed) return;
    const kept = typedText();
    fieldsNow = new Map();
    // the keyboard focus stays where it was (a field tabbed out of, a button) when its panel is drawn again
    const root = slots.car.parentElement?.parentElement || ctx.view;
    const was = document.activeElement;
    const sig = was && was !== root && root.contains(was) ? signature(was) : null;
    const slot = sig && Object.values(slots).find((x) => x.contains(was));
    keepFocus(root, () => {
      paintHead(); paintCar(); paintLook(); paintUploads(); paintSources(); paintTz(); paintBattery(); paintRefs(); paintCharging(); paintRemove();
      putText(kept);
      // the same control by its name or its words (a panel that gained or lost a line moved it); if it is gone, the
      // first control of its panel
      if (sig && !was.isConnected && (!document.activeElement || document.activeElement === document.body)) {
        const to = [...root.querySelectorAll(FOCUSABLE)].find((x) => !x.disabled && signature(x) === sig) || (slot && slot.querySelector(FOCUSABLE));
        to?.focus({ preventScroll: true });
      }
    });
  }
  const FOCUSABLE = 'a[href], button, input, select, textarea, [tabindex]';
  const signature = (el) => (el.name ? `${el.localName}[${el.name}]` : `${el.localName} ${el.getAttribute('aria-label') || el.textContent.trim()}`);

  // After a save that failed: the page is drawn again from what is saved, so no field keeps a value that is not.
  // `show()` puts the server's words on the fields; the ones it set are shown again on the fields drawn anew.
  // A later save waiting will draw the page when it is answered; keep() true leaves the page as it is (a list the
  // person is still editing, its errors shown on its rows).
  function failed(kind, show, keep = () => false) {
    const said = () => new Map([...fieldsNow].map(([p, f]) => [p, f.error()]).filter(([, t]) => t));
    const before = said();
    show();
    if (saves[kind].waiting > 1 || keep()) return;
    const carry = [...said()].filter(([p, t]) => before.get(p) !== t);
    paintAll();
    if (drawOwed) return; // (the words stay on the fields until then, and go with them: typedText)
    for (const [p, t] of carry) fieldsNow.get(p)?.setError(t);
    const first = carry.map(([p]) => fieldsNow.get(p)).find((f) => f && !f.input.disabled);
    first?.input.focus();
  }

  /* ---- the head, the breadcrumb and the tab title: they carry the name and the time zone */
  let head = null;
  function paintHead() {
    const next = pageHead({
      eyebrow: S.car.name, title: ctx.info.title, purpose: ctx.info.purpose,
      back: { href: state.buildUrl('settings-cars'), label: 'All cars' },
      sub: [S.car.sold ? soldText(S.car) : null, carMeta(S.car) || null, S.car.vin_prefix ? `VIN ${S.car.vin_prefix}…` : null, `Times in ${tzName(tz())}`],
      actions: [h('a', { class: 'btn btn--sm', href: state.buildUrl('car', { car: cid }) }, icon('gauge', 'ico--sm'), 'Car overview')],
    });
    next.querySelector('.back')?.setAttribute('data-cover', 'web.settings.car.breadcrumb');
    next.querySelector('.back')?.setAttribute('aria-label', 'Back to Settings: Cars, every car');
    if (head?.isConnected) head.replaceWith(next);
    head = next;
    ctx.setCrumbs([{ label: 'Set-up' }, { label: 'Cars', href: state.buildUrl('settings-cars') }, { label: S.car.name }]);
    docTitle('Car settings', S.car.name);
  }

  /* ---- Car and switcher */
  function paintCar() {
    const c = car();
    const list = (S.cars?.items || []).map((x) => (x.id === cid ? { ...x, name: c.name } : x)); // a rename shows here at once
    const unsold = list.filter((x) => x.id === cid || !state.isSold(x)); // sold cars only through the switcher
    const shown = unsold.some((x) => x.id === cid) ? unsold : [c, ...unsold.slice(0, 7)];
    const picker = h('div', { class: 'sc-picker', cover: 'web.settings.car.car-switcher' },
      h('div', { class: 'seg sc-cars', role: 'group', 'aria-label': 'Whose settings' },
        shown.map((x) => h('a', { class: 'seg-btn', href: state.buildUrl('settings-cars', { car: x.id }), 'aria-pressed': String(x.id === cid), 'aria-current': x.id === cid ? 'page' : null }, h('span', { class: 'name-cut' }, x.name)))),
      h('div', { class: 'row' },
        h('button', { class: 'btn btn--sm', type: 'button', onclick: openCarSwitcher }, icon('search', 'ico--sm'), S.cars?.next || (S.cars?.total ?? 0) > shown.length ? `Find another car (${S.cars?.total ?? 'more'})` : 'Find a car'),
        document.documentElement.dataset.phone ? null : h('span', { class: 'faint' }, 'or press ', SWITCH_KEYS.map((k) => h('span', { class: 'kbd' }, k)), ' anywhere. The switcher keeps this page.')));

    const name = field({ label: 'Name', name: 'sc-name', path: 'name', value: c.name, hint: 'Shown in every list, the sidebar and the tab title. 1 to 64 characters.', attrs: { maxlength: '64', disabled: ro, autocomplete: 'off' } });
    name.input.addEventListener('change', () => {
      const v = name.input.value.trim();
      if (!v) { name.setError('A car needs a name.'); return; }
      if (v !== car().name) patchCar({ name: v }, 'Name', name);
    });

    const cfg = c.config || {};
    const rows = [
      ['Model and year', [carMeta(c) || '—', ' ', tag('From VIN', 'plain')]],
      ['VIN prefix', h('span', { class: 'mono' }, c.vin_prefix || '—')],
      ...CONFIG_ROWS.filter(([k]) => cfg[k]?.value != null).map(([k, label]) => [label, [String(yesNo(cfg[k].value)), ' ', SOURCE[cfg[k].source] ? tag(...SOURCE[cfg[k].source]) : null]]),
    ];
    const missing = CONFIG_ROWS.filter(([k]) => cfg[k]?.value == null).map(([, l]) => l.toLowerCase());

    replace(slots.car, panel({ title: 'Car', icon: 'car', side: h('span', { class: 'faint' }, `${carMeta(c)}${c.profile ? ` · CAN profile ${c.profile}` : ''}`) },
      setting('Whose settings', 'Pick the car to change. Each car has its own settings; nothing here changes another car.',
        [picker, h('p', { class: 'setting-note', cover: 'web.settings.car.empty-state' }, icon('info', 'ico--sm'), ' A new car appears here by itself once its CAN Bridge has uploaded its first log, or when a Tesla account\'s car is matched to a new car. ',
          h('a', { class: 'link', href: state.buildUrl('settings-cars') }, 'How a car appears'), '.')]),
      setting('Name', 'Sentry Mate never reads a name from Tesla: you name the car. Until then it shows its model and VIN prefix.', name.el),
      setting('Sold', 'A sold car keeps all its history, browsable as before. It leaves the fleet cards and car pickers (behind "Sold cars"), raises no attention items, and no input reads it any more.', soldControl(c)),
      setting('What the car reports', `Read from the car's build message on the vehicle bus (SMO), with model and year from the VIN prefix; a value only the Tesla API gave says so. ${missing.length ? `Not reported: ${missing.join(', ')}.` : ''}`,
        kv(rows))));
  }

  /* ---- Sold: the state, and for admins mark sold (optional date) or not sold */
  function soldControl(c) {
    const state_ = h('p', { class: ['sc-sold-state', c.sold && 'is-sold'] }, icon(c.sold ? 'flag' : 'car', 'ico--sm'), ' ', c.sold ? h('b', null, soldText(c)) : 'Not sold. The car shows everywhere.');
    if (ro) return state_;
    // today where the car is, worked out again at each save (the page may stay open past midnight)
    const today = () => dayKey(ctx.api.now(), tz());
    const day = field({ label: c.sold ? 'Sold date' : 'Sold date (optional)', name: 'sc-sold-date', type: 'date', path: 'sold_date', value: c.sold_date || '', hint: c.sold ? 'Change it, or clear it if not known.' : 'Leave empty if not known.', attrs: { max: today() } });
    // the picker stops at today; a date typed past it is said under the field and not sent
    const late = () => {
      if (!day.input.value || day.input.value <= today()) return false;
      day.setError('A day up to today: a car is not sold on a day still to come.');
      day.input.focus();
      return true;
    };
    if (c.sold) {
      day.input.addEventListener('change', () => {
        const v = day.input.value || null;
        if (late()) return;
        if (v !== (car().sold_date || null)) patchCar({ sold: true, sold_date: v }, 'Sold date', day);
      });
      return h('div', { class: 'sc-sold' }, state_, day.el,
        h('div', { class: 'row' }, h('button', { class: 'btn btn--sm', type: 'button', onclick: once(() => patchCar({ sold: false, sold_date: null }, 'Not sold')) }, icon('reset', 'ico--sm'), 'Mark as not sold')));
    }
    return h('div', { class: 'sc-sold' }, state_, day.el,
      h('div', { class: 'row' }, h('button', { class: 'btn btn--sm', type: 'button', onclick: once(async () => { if (!late()) await patchCar({ sold: true, sold_date: day.input.value || null }, 'Sold', day); }) }, icon('flag', 'ico--sm'), 'Mark as sold')));
  }

  /* ---- Picture and colour: the car's own top-down picture and the drawn car's colour, kept with the car (the Overview's Vehicle
     view that showed them was taken off, so they show here only). A change of the picture is a change of the car (its version),
     so it goes through the same queue. */
  function patchPicture(call, done) {
    return saves.car.run(async () => {
      try {
        S.car = await call(S.car.version);
        invalidate('cars');
        if (ctx.car) Object.assign(ctx.car, { picture: S.car.picture, config: S.car.config });
        carChanged(S.car);
        flash(done);
        settle('car');
        return { ok: true };
      } catch (e) {
        if (left(e)) return { ok: false, left: true };
        if (e.status === 409) {
          await refresh();
          flash('Someone else changed this car; the page shows their change now. Try again.', { kind: 'info' });
          return { ok: false, words: 'Someone else changed this car just now, and the page shows their change. Close this and try again.' };
        }
        return { ok: false, words: errText(e) };
      }
    });
  }
  const pictureOf = (c) => (c.picture ? { url: pictureUrl(cid, c.picture.etag), W: c.picture.width, H: c.picture.height, crop: c.picture.crop } : null);

  async function choosePicture(file) {
    let canvas;
    try { canvas = await readPicture(file); } catch (e) { flash(e instanceof PictureError ? e.words : 'That file could not be read as a picture.', { kind: 'error' }); return; }
    await openFit({
      canvas, title: 'Fit the new picture to the car',
      save: ({ blob, crop }) => patchPicture((version) => ctx.api.put(`cars/${enc(cid)}/picture`, blob, { params: { version, crop: cropText(crop) }, headers: { 'Content-Type': blob.type } }), 'Picture saved.'),
    });
  }

  async function adjustPicture() {
    const p = car().picture;
    if (!p) return;
    await openFit({
      url: pictureUrl(cid, p.etag), width: p.width, height: p.height, crop: p.crop, title: 'Fit the picture to the car',
      save: ({ blob, crop }) => (blob
        ? patchPicture((version) => ctx.api.put(`cars/${enc(cid)}/picture`, blob, { params: { version, crop: cropText(crop) }, headers: { 'Content-Type': blob.type } }), 'Picture saved.')
        : patchPicture((version) => ctx.api.patch(`cars/${enc(cid)}/picture`, { version, crop }), 'Picture position saved.')),
    });
  }

  async function removePicture() {
    if (!(await confirmDialog('The drawn car is shown here again. The picture is deleted from the server.', { title: 'Remove the picture?', ok: 'Remove', danger: true }))) return;
    const r = await patchPicture((version) => ctx.api.del(`cars/${enc(cid)}/picture`, { params: { version } }), 'Picture removed.');
    if (!r.ok && !r.left) flash(`Could not remove the picture: ${r.words}`, { kind: 'error' });
  }

  function pictureControl(c) {
    const pic = c.picture;
    const thumb = carThumb({ picture: pictureOf(c), paint: paintOf(c), outline: !!pic, width: 104, label: pic ? 'The car’s picture, with the outlines of the drawing over it' : 'The drawn car' });
    if (ro) {
      return h('div', { class: 'pic-row' }, thumb, h('div', { class: 'pic-side' }, h('p', { class: 'pic-state' }, pic ? `A picture of ${pic.width} by ${pic.height} pixels, set ${ago(pic.updated_ms)}.` : 'No picture: the drawn car is shown.')));
    }
    const file = h('input', { class: 'pic-file', type: 'file', accept: 'image/png,image/jpeg,image/webp', hidden: true, tabindex: '-1', 'aria-hidden': 'true' });
    file.addEventListener('change', async () => { const f = file.files?.[0]; file.value = ''; if (f) await choosePicture(f); });
    return h('div', { class: 'pic-row' }, thumb,
      h('div', { class: 'pic-side' },
        h('p', { class: 'pic-state' }, pic ? `A picture of ${pic.width} by ${pic.height} pixels, set ${ago(pic.updated_ms)}.` : 'No picture: the drawn car is shown, painted in the car’s colour.'),
        h('div', { class: 'row pic-buttons' }, file,
          h('button', { class: 'btn btn--sm', type: 'button', onclick: () => file.click() }, icon('upload', 'ico--sm'), pic ? 'Choose another picture…' : 'Choose picture…'),
          pic ? h('button', { class: 'btn btn--sm', type: 'button', onclick: once(adjustPicture) }, 'Adjust fit…') : null,
          pic ? h('button', { class: 'btn btn--sm', type: 'button', onclick: once(removePicture) }, icon('x', 'ico--sm'), 'Remove') : null),
        h('p', { class: 'form-hint' }, 'A screenshot of the car from the phone app works well, with the front at the top. It is saved again in this browser without its location and other details, and only accounts that see this car can view it.')));
  }

  function colourControl(c) {
    const p = paintOf(c);
    const typed = c.config?.paint_color?.value || null;
    const input = h('input', { class: 'pic-color', type: 'color', value: p.hex, name: 'sc-paint-color', 'aria-label': 'Body colour of the drawn car', disabled: ro });
    input.addEventListener('change', () => { const v = input.value.toLowerCase(); if (v !== typed) patchCar({ config: { paint_color: v } }, 'Body colour'); });
    return h('div', { class: 'pic-colour' },
      h('div', { class: 'row' }, input, h('span', null, paintWords(c))),
      typed && !ro ? h('div', { class: 'row' }, h('button', { class: 'btn btn--sm', type: 'button', onclick: once(() => patchCar({ config: { paint_color: null } }, 'Body colour')) }, icon('reset', 'ico--sm'), 'Use the reported paint')) : null);
  }

  function paintLook() {
    const c = car();
    replace(slots.look, panel({ title: 'Picture and colour', icon: 'car', side: h('span', { class: 'faint' }, 'Kept with the car') },
      setting('Top-down picture', 'A picture of the car from above, fitted to the drawing’s outlines: the tyres, the motors, the pack and the charge port. The Overview no longer draws the car, so it shows here only.', pictureControl(c)),
      setting('Body colour', 'The colour of the drawn car, for a car with no picture. Until you choose one it follows the paint the car reports, else it is silver.', colourControl(c))));
  }

  /* ---- Uploads: outcome, tokens, keys, waiting keys */
  function outcome() {
    const hl = S.health, c = car();
    // when the newest log arrived, and only that: an answer of the Tesla API or a ping of the CAN Bridge is no log
    const last = hl?.newest_log_ms ?? smoReceived(c) ?? null;
    const trust = hl?.last_log_trust?.result || null;
    const used = S.tokens.some((t) => t.last_upload_ms);
    const active = S.tokens.filter((t) => !t.revoked);
    const pref = S.keys.find((k) => k.preferred) || null;
    let tone = 'ok', ic = 'check', head, detail;
    if (!last && !hl && smoReceived(c) === undefined) {
      tone = 'warn'; ic = 'warn';
      head = 'When the last log arrived could not be read.';
      detail = 'Reload the page to try again. ';
    } else if (!last) {
      tone = 'warn'; ic = 'warn';
      head = 'No log has arrived for this car yet.';
      detail = active.length ? `${active.length === 1 ? 'An upload token exists' : `${active.length} upload tokens exist`} but ${used ? 'none uploaded lately' : 'none has been used'}. Check that the CAN Bridge app has the token and can reach this server.` : 'Make an upload token below and enter it in the CAN Bridge app.';
    } else if (ctx.api.now() - last > QUIET_MS) {
      tone = 'warn'; ic = 'warn';
      head = `Quiet: the last log arrived ${ago(last)} (${dateTime(last, tz())}).`;
      detail = trust === 'failed' ? `That log failed its check${hl.last_log_trust.reason ? ` (${hl.last_log_trust.reason.replaceAll('_', ' ')})` : ''}, so it was not used. ` : 'A car that is parked with its logger off sends nothing; a logger that lost its network catches up when it is back. ';
    } else {
      head = `Uploading: the last log arrived ${ago(last)}.`;
      detail = '';
    }
    if (trust && tone === 'ok') detail += trust === 'verified' ? 'Its signature was checked and matches a key tied to this car. ' : trust === 'unsigned' ? 'It carried no signature, so it is kept but marked unsigned. ' : 'It failed its check and was not used. ';
    if (pref) detail += `Preferred key: ${pref.key}${deviceName(pref).named ? ` (${deviceName(pref).text})` : ''}. `;
    if (S.waiting.length) detail += `${S.waiting.length === 1 ? 'One key is' : `${S.waiting.length} keys are`} waiting for a car below. `;
    if (hl?.logs_waiting) detail += `${hl.logs_waiting === 1 ? '1 log waits' : `${format(hl.logs_waiting, 'count')} logs wait`} to be checked. `;
    return h('div', { class: ['sc-outcome', `sc-outcome--${tone}`], role: 'status', cover: 'faq.car-missing.outcomes' },
      h('span', { class: 'sc-outcome-ic' }, icon(ic)),
      h('div', null, h('p', { class: 'sc-outcome-head' }, head), detail ? h('p', { class: 'sc-outcome-text' }, detail.trim()) : null),
      panelLink(state.buildUrl('health', { car: cid }), 'Upload status in Data health'));
  }

  async function makeToken() {
    let t;
    try { t = await ctx.api.post(`cars/${enc(cid)}/upload-tokens`, {}); } catch (e) { if (!left(e)) flash(`Could not make a token: ${errText(e)}`, { kind: 'error' }); return; }
    await showSecret(ctx, t, `Upload token for ${car().name}`, 'The first log sent with it ties the CAN Bridge key to this car.');
    S.tokens = (await ctx.api.get(`cars/${enc(cid)}/upload-tokens`, { limit: 100 }).catch(() => null))?.items || [t, ...S.tokens];
    // the panel is drawn again with the new token: the button that made it keeps the focus the dialog gave back
    if (ctx.alive()) keepFocus(slots.uploads, paintUploads);
  }

  async function revokeToken(t) {
    if (!(await confirmDialog(`Revoke upload token ${t.id}? Logs sent with it are refused from now on. Logs already received stay.`, { title: 'Revoke the token?', ok: 'Revoke', danger: true }))) return;
    try {
      const r = await ctx.api.del(`cars/${enc(cid)}/upload-tokens/${enc(t.id)}`);
      S.tokens = S.tokens.map((x) => (x.id === t.id ? { ...x, ...r } : x));
      flash(`Token ${t.id} revoked.`);
      paintUploads();
    } catch (e) { if (!left(e)) flash(`Could not revoke the token: ${errText(e)}`, { kind: 'error' }); }
  }

  async function keyChange(k, body, done) {
    try {
      await ctx.api.patch(`can-keys/${enc(k.key)}`, body);
      flash(done);
      await refresh();
    } catch (e) { if (!left(e)) flash(`Could not change the key: ${errText(e)}`, { kind: 'error' }); }
  }

  function paintUploads() {
    const z = tz();
    if (ro) {
      replace(slots.uploads, panel({ title: 'Uploads, tokens and keys', icon: 'upload' }, outcome(),
        note('Upload tokens and CAN Bridge keys are shown to admins only, because a token lets a logger send data for this car; so is the Live stream switch, which only an admin turns on.')));
      return;
    }
    const tokens = dataTable(ctx, {
      title: 'Upload tokens', icon: 'lock', rows: S.tokens, label: 'Upload tokens of this car', csvName: 'upload-tokens',
      note: 'A token lets a CAN Bridge upload logs for this car. Each is shown once, when made. Revoking one refuses its uploads from then on; past logs stay.',
      side: h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: once(makeToken) }, icon('plus', 'ico--sm'), 'Make upload token'),
      sort: { key: 'created', dir: 'desc' },
      columns: [
        { key: 'id', label: 'Token', render: (t) => h('span', { class: 'mono' }, t.id), sort: true },
        { key: 'created', label: 'Made', value: (t) => t.created_ms, sort: true, render: (t) => dateTime(t.created_ms, z), csv: (t) => t.created_ms },
        { key: 'state', label: 'State', value: (t) => (t.revoked ? 2 : t.last_upload_ms ? 0 : 1), sort: true,
          render: tokenState, csv: tokenStateText },
        { key: 'key', label: 'Key it brought', render: (t) => (t.key ? [h('span', { class: 'mono' }, t.key), ' ', deviceText(t)] : h('span', { class: 'faint' }, t.revoked ? '—' : 'None yet')) },
        { key: 'last', label: 'Last upload', value: (t) => t.last_upload_ms, sort: true, render: (t) => (t.last_upload_ms ? agoEl(t.last_upload_ms, z) : 'Never'), csv: (t) => t.last_upload_ms ?? '' },
        { key: 'act', label: '', csv: false, render: (t) => (t.revoked ? null : h('button', { class: 'btn btn--sm btn--danger', type: 'button', onclick: once(() => revokeToken(t)) }, icon('x', 'ico--sm'), 'Revoke')) },
      ],
      empty: () => emptyState({ icon: 'lock', title: 'No upload tokens', text: 'Without a token no CAN Bridge can upload for this car. Make one and enter it in the CAN Bridge app.' }),
    });
    const keys = dataTable(ctx, {
      title: 'CAN Bridge keys', icon: 'chip', rows: S.keys, label: 'CAN Bridge keys tied to this car', csvName: 'can-keys',
      note: 'Each logger signs its logs with its own key: a Screenmate, a reinstall of the app or a Raspberry Pi each bring one. When two record the same time, the preferred key\'s log is used and the other is kept.',
      sort: { key: 'last', dir: 'desc' },
      columns: [
        { key: 'key', label: 'Key', render: (k) => h('span', { class: 'mono' }, k.key), sort: true },
        { key: 'device', label: 'Device', value: deviceWords, csv: deviceWords, sort: true,
          render: (k) => h('span', { class: 'row sc-dev' }, deviceText(k), renameKeyButton(ctx, k, admin, () => refresh())) },
        { key: 'first', label: 'First upload', value: (k) => k.first_seen_ms, sort: true, render: (k) => dateTime(k.first_seen_ms, z), csv: (k) => k.first_seen_ms },
        { key: 'last', label: 'Last upload', value: (k) => k.last_upload_ms, sort: true, render: (k) => (k.last_upload_ms ? agoEl(k.last_upload_ms, z) : 'Never'), csv: (k) => k.last_upload_ms ?? '' },
        { key: 'logs_waiting', label: 'Logs waiting', num: true, sort: true, render: (k) => format(k.logs_waiting ?? 0, 'count') },
        { key: 'preferred', label: 'Preferred', value: (k) => (k.preferred ? 0 : 1), sort: true, csv: (k) => (k.preferred ? 'yes' : 'no'),
          render: (k) => (k.preferred ? pill('Preferred', { tone: 'live', ic: 'check' })
            : h('button', { class: 'btn btn--sm', type: 'button', onclick: once(() => keyChange(k, { preferred: true }, `Key ${k.key} is now preferred for ${car().name}.`)) }, 'Prefer this key')) },
        { key: 'act', label: '', csv: false, render: (k) => h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: once(async () => {
          if (await confirmDialog(`Untie key ${k.key} from ${car().name}? Its new logs will wait under Keys waiting until it is tied to a car again. Logs already read stay.`, { title: 'Untie the key?', ok: 'Untie', danger: true })) await keyChange(k, { car: null }, `Key ${k.key} is no longer tied to ${car().name}.`);
        }) }, 'Untie') },
      ],
      empty: () => emptyState({ icon: 'chip', title: 'No key tied to this car', text: 'The first log sent with this car\'s upload token ties its key here. A key waiting below can be assigned by hand.' }),
    });
    replace(slots.uploads,
      panel({ title: 'Uploads, tokens and keys', icon: 'upload', side: h('span', { class: 'faint' }, 'Admins only') }, outcome(),
        h('div', { class: 'sc-app-log' }, panelLink(state.buildUrl('settings-app-log', { car: cid }), 'SMO app log'),
          h('span', { class: 'faint' }, 'What the SMO app on the car’s Screenmate says about itself: errors, freezes and restarts.'))),
      tokens.el, keys.el, liveSlot, waitingTable(ctx, S.waiting, car(), refresh));
    paintLive();
  }

  /* ---- Live stream: the car's CAN Bridge streams its values here as each CAN frame is seen (for the Stream Deck
     keys). Off until an admin turns it on (with their password); a sold car's is never on. Kept in memory only. */
  const LIVE_NOW_MS = LIVE_FRESH_MS;   // a newest frame this recent: the car streams now (the Overview's and the Stream Deck's window)
  const liveSlot = h('div', { class: 'sc-live' });
  const liveOf = () => S.live?.streams?.find((s) => s.car.id === cid) || null;
  const liveError = (e) => (e?.code === 'no_such_car' ? 'There is no such car, or your account may not see it.'
    : e?.code === 'car_sold' ? 'A sold car is not read, so its live stream stays off.' : errText(e));

  // The state is read from the server's own age of the newest frame (`age_ms`, by its clock), never from this
  // browser's clock: a computer whose clock is off would show a stream that runs as stopped, or the other way round.
  // `s.gone`: the poll found the stream off on the server (turned off elsewhere); `s.quiet`: a frame had come and none
  // has for the 10 minutes the server remembers one (it then tells no age, as it does for a car that never sent one).
  function liveState(on, s) {
    if (s?.gone) return h('span', { class: 'faint' }, 'Turned off elsewhere. Reload the page.');
    const age = s?.age_ms ?? null;
    if (age != null && age <= LIVE_NOW_MS) return pill('Streaming now', { tone: 'live' });
    if (age != null) {
      const last = s.last_frame_ms ?? null;
      return h('span', { class: 'faint', title: last != null ? dateTime(last, tz()) : null }, `Last frame ${ago(ctx.api.now() - age)}`);
    }
    if (on && s?.quiet) return h('span', { class: 'faint' }, 'No frame for over 10 minutes');
    return h('span', { class: 'faint' }, on ? 'Nothing received yet' : 'Off');
  }

  // the state cell alone is repainted as the stream is polled (the switch, its focus and a dialog stay as they are)
  let liveStateEl = null;
  function paintLiveState() {
    if (liveStateEl?.isConnected) replace(liveStateEl, liveState(!!liveOf(), liveOf()));
  }

  function paintLive() {
    liveStateEl = null;
    const sold = !!car().sold;
    const s = liveOf();
    const on = !!s;
    let control;
    if (!S.live) {
      control = h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The live stream could not be read. Reload the page to try again.');
    } else {
      const id = `ll-stream-${cid}`;
      const input = h('input', { type: 'checkbox', id, role: 'switch', checked: on, 'aria-label': `Live stream of ${car().name}`,
        onchange: () => setLive(input.checked, input) });
      // a sold car's switch can only be turned off: the server refuses turning one on (409 car_sold), not turning one off
      if (sold && !on) input.setAttribute('disabled', '');
      control = h('div', { class: 'sc-live-row' },
        h('div', { class: 'switch-row si-switch' }, h('span', { class: 'switch' }, input, h('i', { 'aria-hidden': 'true' })),
          h('label', { for: id }, on ? 'Enabled' : 'Disabled')),
        (liveStateEl = h('span', { class: 'll-state' }, liveState(on, s))));
    }
    // the car's Overview shows the stream's values over its Now (as they change, up to four times a second), only while
    // the stream is on
    let overview = null;
    if (S.live) {
      const oid = `ll-overview-${cid}`;
      const shown = !!s?.overview;
      const ov = h('input', { type: 'checkbox', id: oid, role: 'switch', checked: shown, 'aria-label': `Show the live stream of ${car().name} on its Overview`,
        onchange: () => { const want = ov.checked; overviews.run(() => setOverview(want, ov)); } });
      // (a sold car's is off: selling the car turns it off, and the server refuses it)
      if (!on || (sold && !shown)) ov.setAttribute('disabled', '');
      overview = h('div', { class: 'sc-live-overview', id: 'live-overview' },
        h('div', { class: 'sc-live-row' },
          h('div', { class: 'switch-row si-switch' }, h('span', { class: 'switch' }, ov, h('i', { 'aria-hidden': 'true' })),
            h('label', { for: oid }, 'Show on the Overview (updates as the values change)'))),
        h('p', { class: 'setting-note' }, !on ? 'Turn the live stream on first.'
          : sold ? 'A sold car is not read, so its Overview shows no live stream.'
            : `On with the live stream: the car's Overview shows the stream's values over the stored ones as they change (up to four times a second, the newest value winning), with a green Live pill. After ${LIVE_FRESH_MS / 1000} s without a frame it shows the car's other inputs again by itself (the pill says which: "showing Tesla API / SMO"); when frames come again, so does the pill. Shown, never stored: the charts and history still come from the logs. Every admin and watch account that sees this car sees it. Turned off, the Overview shows the stored values and says the live stream is not shown there.`),
        // (the switch on, but the server's engine does not have the car on: a start still trying to read the switches)
        shown && s?.overview_applied === false ? h('p', { class: 'warn sc-live-applied' }, icon('warn', 'ico--sm'), ' On here, but the server has not applied it yet (it keeps trying by itself). Reload the page in a minute.') : null);
    }
    replace(liveSlot, panel({ title: 'Live stream', icon: 'monitor', id: 'live-stream',
      side: S.live ? (on ? pill('On', { tone: 'live' }) : pill('Off')) : null },
    h('p', { class: 'note' }, 'While this car\'s live stream is enabled, its CAN Bridge streams its values here as each CAN frame is seen (battery volts and amps, power in and out, the coolant inlets, the motors, the 12 V system, speed and more) with this car\'s upload token, which it already has: nothing to paste. The Stream Deck keys then follow the car within a fraction of a second. Kept in memory only: never stored, never in the history (the logs still upload as before), and never a position. Disabled, the server refuses it; a stream running when it is disabled ends at once.'),
    control,
    overview,
    sold ? h('p', { class: 'setting-note' }, icon('lock', 'ico--sm'), on
      ? ' This car is marked sold, and a sold car is not read: turn its live stream off here. It cannot be turned on again while the car is sold.'
      : ' This car is marked sold, and a sold car is not read: its live stream stays off.') : null));
  }

  async function setLive(on, input) {
    const send = (extra = {}) => ctx.api.patch(`integrations/live-links/${enc(cid)}`, { stream: on, ...extra });
    let got = null;
    if (on) {
      got = await askPassword(ctx, {
        title: `Enable the live stream of ${car().name}?`,
        submit: 'Enable',
        intro: h('p', { class: 'note' }, 'The car\'s CAN Bridge then streams its values here with the car\'s upload token, and the car\'s Overview shows them as they change (you can turn that off below).'),
        run: async (cred) => {
          try { return await send({ confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) }); } catch (e) {
            if (left(e) || e.code === 'wrong_password' || e.code === 'wrong_two_step' || e.status === 429) throw e;
            flash(liveError(e), { kind: 'error' });
            return null;
          }
        },
      });
    } else {
      try { got = await send(); } catch (e) {
        if (e?.name === 'AbortError') return;
        flash(liveError(e), { kind: 'error' });
      }
    }
    if (!ctx.alive()) return;
    if (!got) { input.checked = !on; return; }
    S.live = got;
    keepFocus(liveSlot, paintLive);
    flash(on ? `The live stream of ${car().name} is enabled.` : `The live stream of ${car().name} is disabled.`);
    pollLive();
  }

  /* The Overview's switch: no password again (the stream's was asked when it was turned on); 409 live_off while the
     stream is off, 409 car_sold for a sold car. */
  const overviews = saveQueue(ctx); // (on and off again quickly: sent in that order)
  async function setOverview(on, input) {
    let got = null;
    try { got = await ctx.api.patch(`integrations/live-links/${enc(cid)}`, { overview: on }); } catch (e) {
      if (e?.name === 'AbortError') return;
      flash(e?.code === 'live_off' ? 'Turn the car\'s live stream on first.'
        : e?.code === 'car_sold' ? 'A sold car is not read, so its Overview shows no live stream.' : liveError(e), { kind: 'error' });
    }
    if (!ctx.alive()) return;
    if (!got) { input.checked = !on; return; }
    S.live = got;
    keepFocus(liveSlot, paintLive);
    flash(on ? `The Overview of ${car().name} shows its live stream.` : `The Overview of ${car().name} no longer shows its live stream.`);
  }

  /* The state follows the stream by itself: while the page is open (not while the tab is hidden) and the car's
     stream is on, the server is asked every few seconds when its newest frame arrived and how long ago that was.
     Only the state cell is repainted, and only from a stream that is on in this page too (the switch is never moved
     by a poll that crossed a change of the switch). A stream the server no longer lists is off there (turned off
     elsewhere): the state says so and the polling stops; the switch stays as it is until it is used or the page is
     read again. A frame that was there and is not any more (10 minutes without one) is said so, not "Nothing
     received yet". */
  const LIVE_POLL_MS = 3000;
  let polling = false;
  async function pollLive() {
    if (!ctx.alive() || document.hidden || polling || !admin || !liveOf() || liveOf().gone) return;
    polling = true;
    const asked = S.live;
    try {
      const got = await ctx.api.get('integrations/live-links');
      const mine = got?.streams?.find((x) => x.car.id === cid);
      const was = liveOf();
      // (a switch used or a page read again while this was asked: the answer is about the stream before it)
      if (!ctx.alive() || !was || S.live !== asked || !Array.isArray(got?.streams)) return;
      if (!mine) { was.gone = true; paintLiveState(); return; }
      was.quiet = mine.age_ms == null && (was.age_ms != null || was.quiet === true);
      was.last_frame_ms = mine.last_frame_ms ?? null;
      was.age_ms = mine.age_ms ?? null;
      paintLiveState();
    } catch { /* the next poll tries again: the state shown stays */ } finally { polling = false; }
  }
  ctx.every(LIVE_POLL_MS, pollLive);
  const liveSeen = () => { if (!document.hidden) pollLive(); };
  document.addEventListener('visibilitychange', liveSeen);
  ctx.onCleanup(() => document.removeEventListener('visibilitychange', liveSeen));

  /* ---- Time zone */
  const ZONES = (() => { try { return Intl.supportedValuesOf('timeZone'); } catch { return []; } })();
  function paintTz() {
    const z = car().time_zone || '';
    const src = car().time_zone_source;
    const zones = ZONES.includes(z) || !z ? ZONES : [z, ...ZONES];
    const listId = `sc-zones-${cid}`;
    const tzField = field({ label: 'Time zone', name: 'sc-tz', path: 'time_zone', value: z, hint: 'A zone name such as America/Chicago or Europe/Amsterdam. Type to search the list.', attrs: { list: listId, disabled: ro, autocomplete: 'off', spellcheck: 'false' } });
    const dl = h('datalist', { id: listId }, zones.map((x) => h('option', { value: x })));
    tzField.input.addEventListener('change', () => {
      const v = tzField.input.value.trim();
      if (!v || (v === car().time_zone && src === 'owner')) return;
      if (!isValidZone(v)) { tzField.setError('Not a time zone this browser knows. Pick one from the list.'); return; }
      patchCar({ time_zone: v }, 'Time zone', tzField);
    });
    const browserZone = (() => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone; } catch { return null; } })();
    const now = ctx.api.now();
    replace(slots.tz, panel({ title: 'Time zone', icon: 'clock', cover: 'docs.env.core.tz' },
      setting('The car\'s time zone', 'Days, ISO weeks, months, statistics, charging heat maps and prices by time of day all use this zone, wherever the server runs. A change regroups the whole history at once; nothing is lost.',
        [tzField.el, dl,
          zoneSourceText(src) ? h('p', { class: 'setting-note sc-tz-src' }, h('b', null, z), ` (${zoneSourceText(src)})`,
            src === 'owner' ? '.' : '. Type or pick a zone to set it for this car.') : null,
          src === 'owner' && !ro ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => patchCar({ time_zone: null }, 'Time zone', tzField) }, icon('pin', 'ico--sm'), 'Work it out from the car’s position') : null,
          h('p', { class: 'setting-note' }, 'Now in this zone: ', h('b', null, time(now, z || ctx.tz)), `, ${date(now, z || ctx.tz)} (${tzName(z || ctx.tz)}).`),
          browserZone && browserZone !== z && !ro ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => patchCar({ time_zone: browserZone }, 'Time zone', tzField) }, icon('globe', 'ico--sm'), `Use this browser's zone (${browserZone})`) : null])));
  }

  /* ---- Battery chemistry */
  function paintBattery() {
    const bc = S.settings.battery_chemistry || { setting: 'auto' };
    const b = S.battery;
    const chosen = bc.setting;
    const seg = h('div', { class: 'seg', role: 'radiogroup', 'aria-label': 'Battery chemistry' },
      Object.entries(CHEM).map(([v, l]) => dis(h('button', { class: 'seg-btn', type: 'button', role: 'radio', 'aria-checked': String(v === chosen), 'aria-pressed': String(v === chosen),
        onclick: () => { if (v !== chosen) patchSettings({ battery_chemistry: { setting: v } }, 'Battery chemistry'); } }, l))));
    const detected = bc.detected ? CHEM[bc.detected] : null;
    const effective = chosen === 'auto' ? bc.detected : chosen;
    const evidence = h('div', { class: 'sc-evidence' },
      h('p', null, h('b', null, 'Detected: '), detected || 'not yet', detected ? '' : ' (a few charges and some driving are needed)', '.'),
      bc.evidence ? h('p', null, h('b', null, 'Evidence: '), bc.evidence) : null,
      b?.brick_spread_v != null ? h('p', null, h('b', null, 'Brick voltage spread now: '), format(b.brick_spread_v, 'voltage', { digits: 3 }), ' (lowest to highest cell group).') : null,
      b?.capacity?.full_pack_kwh != null ? h('p', null, h('b', null, 'Full pack: '), format(b.capacity.full_pack_kwh, 'energy'), ', from the battery management system.') : null,
      chosen !== 'auto' && bc.detected && bc.detected !== chosen ? h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ` Your choice differs from what the car's data suggests (${detected}).`) : null);
    replace(slots.battery, panel({ title: 'Battery', icon: 'battery', cover: 'web.settings.car.lfp-battery' },
      setting('Chemistry', 'LFP packs like a full charge now and then, and their charge level reads flat in the middle; nickel packs (NCA or NMC) last longer kept lower. Battery and Charges use this for their charge-level advice. Automatic follows the evidence below.',
        [seg, h('p', { class: 'setting-note' }, 'In use now: ', h('b', null, effective ? CHEM[effective] : 'not known yet'), chosen === 'auto' ? ' (automatic).' : ' (set by hand).'), evidence])));
  }

  /* ---- Reference values (Battery, Efficiency and Software link here) */
  function paintRefs() {
    const s = S.settings;
    // the units the fields are drawn in: what is typed is read in them, also once the units were changed in another
    // tab and this page still shows the fields as they were
    const own = { units: getUnits() };
    const disp = (v, kind) => (v == null ? '' : String(Math.round(convert(v, kind, own) * 10) / 10));
    // the limits the server takes (metric), shown and checked in the person's unit
    const lim = (a, b, kind) => (kind ? [Math.ceil(convert(a, kind, own) * 10) / 10, Math.floor(convert(b, kind, own) * 10) / 10] : [a, b]);
    const DEF = { capacity_new_kwh: 'capacity_new_kwh_default', full_range_new_km: 'full_range_new_km_default', efficiency_wh_per_km_override: 'efficiency_wh_per_km_default' };
    const defs = [
      ['capacity_new_kwh', 'Capacity when new', 'Leave empty to take it from the pack\'s first readings.', null, 'kWh', [10, 250], '0.1'],
      ['full_range_new_km', 'Full range when new', 'Leave empty to take it from the first 30 days.', 'distance', unitLabel('distance', own), [100, 1500], '0.1'],
      ['warranty_threshold_pct', 'Warranty threshold', 'The share of the capacity when new that the battery warranty promises.', null, '%', [50, 95], '1'],
      ['efficiency_wh_per_km_override', 'Consumption factor', 'Leave empty to work it out from energy and range.', 'efficiency', unitLabel('efficiency', own), [60, 500], '0.1'],
      ['pack_new_kwh', 'New pack capacity when new', 'The usable capacity of the replacement pack when new.', null, 'kWh', [10, 250], '0.1'],
    ];
    const fields = defs.map(([k, label, hint, kind, u, [a, b], step]) => {
      const [lo, hi] = lim(a, b, kind);
      // what the car's build gives when nothing is typed (the empty input's placeholder)
      const d = s[DEF[k]], dv = d == null ? undefined : kind ? String(Math.round(convert(d, kind, own) * 10) / 10) : String(d);
      const range = `${num(lo)} to ${num(hi)} ${u}`;
      const required = k === 'warranty_threshold_pct';
      const f = field({ label: `${label} (${u})`, name: `sc-${k}`, path: k, type: 'number', value: kind ? disp(s[k], kind) : s[k] ?? '',
        hint: `${range}. ${hint}${dv ? ` The car's build gives ${dv} ${u}.` : ''}`,
        attrs: { min: String(lo), max: String(hi), step, required, disabled: ro, placeholder: dv } });
      const say = required ? `A number from ${range}.` : `A number from ${range}, or empty.`;
      f.input.addEventListener('change', () => {
        // (a number input gives "" for text it cannot read, "1e" or "-.": that is not "empty")
        if (f.input.validity.badInput) { f.setError(say); return; }
        const raw = f.input.value.trim();
        if (raw === '' && required) { f.setError(say); return; }
        const n = raw === '' ? null : Number(raw);
        if (n != null && (!Number.isFinite(n) || n < lo || n > hi)) { f.setError(say); return; }
        f.setError(null);
        const v = n == null ? null : kind ? Math.round(toMetric(n, kind, own) * 10) / 10 : n;
        // the server's limits are in km and Wh/km: a range error is said again in the field's own unit
        patchSettings({ [k]: v }, label, (errs) => { const t = errs[k] || Object.values(errs)[0]; seen(f).setError(/between|at least|at most|range/i.test(t) ? say : t); });
      });
      return f;
    });
    const pk = S.battery?.pack;
    const detected = !s.pack_replaced_date && pk?.source === 'detected' && pk.replaced_ms != null ? dayKey(pk.replaced_ms, tz()) : null;
    const swap = field({ label: 'Pack replaced on', name: 'sc-pack-date', type: 'date', path: 'pack_replaced_date', value: s.pack_replaced_date || '',
      hint: `${detected ? `Detected from the pack's readings: ${formatDayKey(detected)}. ` : ''}The day a new pack went in: from then on the battery figures cover the new pack. Leave empty if it was never replaced.`, attrs: { disabled: ro, placeholder: detected || undefined } });
    swap.input.addEventListener('change', () => patchSettings({ pack_replaced_date: swap.input.value || null }, 'Pack replaced on', (errs) => seen(swap).setError(errs.pack_replaced_date || Object.values(errs)[0])));
    const sw = field({ label: 'Software version, typed', name: 'sc-sw', path: 'software_version_typed', value: s.software_version_typed || '', hint: 'Used only while no connected source (local TeslaMate, TeslaFi, the Tesla API or an import) has named the newest update, and only when it is newer than the last version a source named, such as 2026.38.4. Leave empty to use what the sources report.', attrs: { disabled: ro, autocomplete: 'off' } });
    sw.input.addEventListener('change', () => patchSettings({ software_version_typed: sw.input.value.trim() || null }, 'Software version', (errs) => seen(sw).setError(errs.software_version_typed || Object.values(errs)[0])));
    replace(slots.refs, panel({ title: 'Reference values', icon: 'gauge', side: h('span', { class: 'faint' }, 'Optional; empty means worked out') },
      setting('Battery and range', 'Battery health compares today\'s capacity and range with these. Without them Sentry Mate uses the earliest readings it has, and says so on the Battery page.', [fields[0].el, fields[1].el, fields[2].el, swap.el, fields[4].el]),
      setting('Consumption and software', 'The consumption factor turns range into energy on Efficiency. A typed software version is marked as typed on Software.', [fields[3].el, sw.el]),
      tyreSetting()));
  }

  /* ---- the recommended tyre pressures, typed (config.tyre_pressure_front_kpa / _rear_kpa, kPa) */
  function tyreSetting() {
    const cfg = car().config || {};
    const own = { units: getUnits() }; // (as in paintRefs: typed in the unit the field names)
    const u = unitLabel('pressure', own);
    const r2 = (x) => Math.round(x * 100) / 100;
    const lo = Math.ceil(convert(100, 'pressure', own) * 100) / 100, hi = Math.floor(convert(600, 'pressure', own) * 100) / 100;
    const say = `A number from ${lo} to ${hi} ${u}, or empty.`;
    const one = (k, label, hint) => {
      const cur = cfg[k]?.value;
      const f = field({ label: `${label} (${u})`, name: `sc-${k}`, path: `config.${k}`, type: 'number', value: cur == null ? '' : String(r2(convert(cur, 'pressure', own))),
        hint: `${lo} to ${hi} ${u}. ${hint}`, attrs: { min: String(lo), max: String(hi), step: u === 'psi' ? '1' : '0.05', disabled: ro } });
      f.input.addEventListener('change', () => {
        if (f.input.validity.badInput) { f.setError(say); return; }
        const raw = f.input.value.trim();
        const n = raw === '' ? null : Number(raw);
        if (n != null && (!Number.isFinite(n) || n < lo || n > hi)) { f.setError(say); return; }
        f.setError(null);
        patchCar({ config: { [k]: n == null ? null : Math.round(toMetric(n, 'pressure', own) * 10) / 10 } }, label, f);
      });
      return f;
    };
    return setting('Tyre pressure', 'The cold pressures on the door placard. A typed pressure beats the one the car sends and the placard\'s for its wheel size; a tyre more than 10% under it is flagged on the car page.',
      [one('tyre_pressure_front_kpa', 'Recommended pressure, front', 'Leave empty to use what the car sends.').el,
        one('tyre_pressure_rear_kpa', 'Recommended pressure, rear', 'Leave empty to use the front\'s when that is typed.').el]);
  }

  /* ---- Free Supercharging as dated ranges */
  // the ranges as edited and not saved (a new one, two that share a day), and the server's words on them when it
  // refused them: kept when the page is drawn again (null: as saved)
  let rangesDraft = null, rangesErrs = null;
  function paintCharging() {
    const c = car();
    const access = c.config?.supercharging_access;
    let ranges = (rangesDraft || S.settings.free_supercharging || []).map((r) => ({ ...r }));
    const list = h('div', { class: 'sc-ranges' });
    const msg = h('p', { class: 'form-error', role: 'alert', hidden: true });

    const showErr = (i, which, text) => {
      const fe = list.querySelector(`[data-err="${i}-${which}"]`);
      if (fe) { fe.hidden = false; replace(fe, icon('warn'), text); }
    };
    const clearErrs = () => {
      msg.hidden = true;
      for (const fe of list.querySelectorAll('[data-err]')) fe.hidden = true;
    };
    // the server's words name its fields; the page says the same in its own words
    const ownWords = (which, text) => (/before/i.test(text) ? 'The last day is before the first day.'
      : which === 'from_date' ? 'Give the first free day as a date.' : 'Give the last free day as a date, or leave it empty for no end.');

    // what is wrong with the ranges before they are sent: a missing first day, a last day before the first, or
    // two ranges that share a day (a day can be free in one range only)
    function problems(rows) {
      const out = [];
      rows.forEach((r, i) => {
        if (!r.from_date && !r.to_date) return; // a new, empty row: nothing to say yet
        if (!r.from_date) out.push([i, 'from_date', 'Give the first free day.']);
        else if (r.to_date && r.to_date < r.from_date) out.push([i, 'to_date', 'The last day is before the first day.']);
      });
      if (out.length) return { fields: out, overlap: null };
      const order = rows.map((r, i) => ({ ...r, i })).filter((r) => r.from_date).sort((a, b) => (a.from_date < b.from_date ? -1 : a.from_date > b.from_date ? 1 : 0));
      for (let j = 1; j < order.length; j++) {
        const a = order[j - 1], b = order[j];
        if (!a.to_date || b.from_date <= a.to_date) {
          const [x, y] = [a.i, b.i].sort((p, q) => p - q);
          return { fields: [], overlap: `Ranges ${x + 1} and ${y + 1} share days: ${date(dayMs(b.from_date), 'UTC')} falls in both${a.to_date ? '' : ` (range ${a.i + 1} has no end)`}. A day can be in one range only, so this was not saved. Change or remove one of them.` };
        }
      }
      return null;
    }

    // says what is wrong with the rows, if anything is
    function wrong(rows) {
      clearErrs();
      const bad = problems(rows);
      if (!bad) return false;
      for (const [i, which, text] of bad.fields) showErr(i, which, text);
      if (bad.overlap) { msg.hidden = false; replace(msg, icon('warn'), bad.overlap); }
      return true;
    }
    function showErrs(errs) {
      for (const [path, text] of Object.entries(errs)) {
        const m = /^free_supercharging\.(\d+)\.(from_date|to_date)$/.exec(path);
        if (m && list.querySelector(`[data-err="${m[1]}-${m[2]}"]`)) showErr(m[1], m[2], ownWords(m[2], String(text)));
        else { msg.hidden = false; replace(msg, icon('warn'), /from_date|to_date/.test(String(text)) ? 'A range could not be saved: check that each has a first day, and that its last day is not before it.' : String(text)); }
      }
    }

    async function save(rows, what) {
      rangesDraft = rows; rangesErrs = null;
      if (wrong(rows)) return;
      const clean = rows.filter((r) => r.from_date).map((r) => ({ from_date: r.from_date, to_date: r.to_date || null }));
      await patchSettings({ free_supercharging: clean }, what, (errs) => {
        // (edited again since it was sent: the newer ranges stay, with their own save or reason)
        if (rangesDraft) return KEEP;
        rangesDraft = rows; rangesErrs = errs;
        // (the page was drawn again since: these rows are no longer on it)
        if (!list.isConnected) { paintAll(); return KEEP; }
        paintRows(rows);
        showErrs(errs);
        return KEEP;
      }, () => { if (rangesDraft === rows) rangesDraft = null; });
    }

    // the line beside a range: how long it is, or what is wrong with it
    const sayRange = (r) => (!r.from_date ? 'New range'
      : r.to_date && r.to_date < r.from_date ? 'Last day is before the first day'
        : r.to_date ? `Free for ${days(r.from_date, r.to_date)} day${days(r.from_date, r.to_date) === 1 ? '' : 's'}` : 'Free from then on, no end');

    function paintRows(rows) {
      ranges = rows;
      replace(list, rows.length ? rows.map((r, i) => {
        const from = dis(h('input', { class: 'input', type: 'date', value: r.from_date || '', 'aria-label': `Range ${i + 1}: first day`, required: true }));
        const to = dis(h('input', { class: 'input', type: 'date', value: r.to_date || '', 'aria-label': `Range ${i + 1}: last day (empty: still free)` }));
        const say = h('span', { class: 'sc-range-say faint' });
        const showSay = (x) => { say.textContent = sayRange(x); say.classList.toggle('is-bad', !!(x.from_date && x.to_date && x.to_date < x.from_date)); };
        showSay(r);
        const onChange = () => {
          // the list follows every edit at once, so a second quick change builds on the first
          const row = { from_date: from.value || null, to_date: to.value || null };
          ranges = ranges.map((x, j) => (j === i ? row : x));
          showSay(row);
          save(ranges, 'Free Supercharging');
        };
        from.addEventListener('change', onChange); to.addEventListener('change', onChange);
        return h('div', { class: 'sc-range' },
          h('label', { class: 'sc-range-f' }, h('span', { class: 'form-label' }, 'From'), from, h('span', { class: 'form-error', dataset: { err: `${i}-from_date` }, hidden: true })),
          h('label', { class: 'sc-range-f' }, h('span', { class: 'form-label' }, 'To (included)'), to, h('span', { class: 'form-error', dataset: { err: `${i}-to_date` }, hidden: true })),
          say,
          ro ? null : h('button', { class: 'btn btn--sm btn--ghost', type: 'button', 'aria-label': `Remove range ${i + 1}`, onclick: () => {
            const next = ranges.filter((_, j) => j !== i);
            const had = ranges[i]?.from_date;
            paintRows(next);
            rangesDraft = next; rangesErrs = null;
            if (had) save(next, 'Free Supercharging'); else wrong(next);
          } }, icon('x', 'ico--sm'), 'Remove'));
      }) : h('p', { class: 'faint' }, 'No free ranges: every Supercharger session keeps the price it was billed or priced at.'));
    }
    paintRows(ranges);
    if (rangesDraft && !wrong(ranges) && rangesErrs) showErrs(rangesErrs);

    const hint = access?.value != null
      ? h('p', { class: 'sc-hint' }, icon('info', 'ico--sm'), ' The car reports Supercharging access: ', h('b', null, String(access.value)), SOURCE[access.source] ? [' ', tag(...SOURCE[access.source])] : null,
        '. That says what the car is entitled to now, not since when, so the dates are yours to give.')
      : h('p', { class: 'sc-hint' }, icon('info', 'ico--sm'), ' The car has not reported its Supercharging access yet. The dates are yours to give.');

    replace(slots.charging, panel({ title: 'Charging', icon: 'bolt', cover: 'web.settings.car.free-supercharging' },
      setting('Free Supercharging', 'Tesla Supercharger sessions of this car that start on a free day cost nothing; sessions before or after keep their own cost, so a range never rewrites the rest of the history. Days are the car\'s days, in its time zone.',
        [hint, list, msg, ro ? null : h('button', { class: 'btn btn--sm', type: 'button', onclick: () => { rangesDraft = [...ranges, { from_date: null, to_date: null }]; paintRows(rangesDraft); } }, icon('plus', 'ico--sm'), 'Add a free range')]),
      priceSetting()));
  }

  /* ---- the default price per kWh ({ value, currency } or null): no charge gets a cost from it, an import offers its currency */
  // (one bound for every currency: a kWh costs some 30 yen and over 1,000 rupiah; a server with a lower limit says so
  // under the field)
  const PRICE_MAX = 100000;
  function priceSetting() {
    const p = S.settings.default_price_per_kwh;
    const what = 'Default price per kWh';
    const val = field({ label: 'Price per kWh', name: 'sc-dp-value', path: 'default_price_per_kwh.value', type: 'number', value: p ? String(p.value) : '',
      attrs: { min: '0', max: String(PRICE_MAX), step: 'any', inputmode: 'decimal', placeholder: '0.15', disabled: ro } });
    const cur = field({ label: 'Currency', name: 'sc-dp-currency', path: 'default_price_per_kwh.currency', value: p?.currency || S.currency || '',
      attrs: { maxlength: '3', autocomplete: 'off', spellcheck: 'false', placeholder: 'USD', disabled: ro } });
    const onErrs = (errs) => {
      seen(val).setError(errs['default_price_per_kwh.value'] || null);
      seen(cur).setError(errs['default_price_per_kwh.currency'] || errs.default_price_per_kwh || null);
    };
    const save = () => {
      const raw = val.input.value.trim(), n = Number(raw), c = cur.input.value.trim().toUpperCase();
      const bad = {};
      if (raw === '' || !Number.isFinite(n) || n < 0 || n > PRICE_MAX) bad['default_price_per_kwh.value'] = `A price from 0 to ${format(PRICE_MAX, 'count')}.`;
      if (!/^[A-Z]{3}$/.test(c)) bad['default_price_per_kwh.currency'] = 'Three letters, such as USD or EUR.';
      else if (KNOWN_CURRENCIES && !KNOWN_CURRENCIES.has(c)) bad['default_price_per_kwh.currency'] = `${c} is not a currency. Its three letters, such as USD or EUR.`;
      onErrs(bad);
      if (!Object.keys(bad).length) patchSettings({ default_price_per_kwh: { value: n, currency: c } }, what, onErrs);
    };
    for (const f of [val, cur]) f.input.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); save(); } });
    return setting(what, 'No charge gets a cost from it: a charge without a cost stays without one. Its currency is offered when an import asks for one. To price the charges at a place, give the place a price in Places.',
      [h('div', { class: 'sc-price' }, val.el, cur.el),
        ro ? null : h('div', { class: 'sc-price-acts' },
          h('button', { class: 'btn btn--sm', type: 'button', onclick: save }, 'Save'),
          p ? h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => patchSettings({ default_price_per_kwh: null }, what, onErrs) }, 'Clear') : null)]);
  }

  /* ---- Data sources: the live inputs in their priority order, gap filling from an import, and the overlaps */
  let focusAfter = null; // after a move by button, the same button keeps the focus once the list is drawn again
  let pendingOrder = null; // the order on its way to the server, shown until the answer is in
  const said = h('p', { class: 'sr-only', 'aria-live': 'polite' });
  function paintSources() {
    const s = S.settings;
    const def = Array.isArray(s.source_order_default) && s.source_order_default.length ? s.source_order_default : SOURCE_ORDER;
    const saved = Array.isArray(s.source_order) && s.source_order.length ? s.source_order : def;
    const order = pendingOrder || saved;
    const byKind = Object.fromEntries((s.inputs || []).map((i) => [i.kind, i]));
    const has = (k) => (car().sources || []).some((x) => x.kind === k);
    const info = (k) => byKind[k] || { kind: k, label: INPUT_LABEL[k] || k, on: has(k), last_ms: null };
    const label = (k) => info(k).label || INPUT_LABEL[k] || k;
    async function saveOrder(next, what) {
      if (next.every((k, i) => k === order[i])) return;
      pendingOrder = next;
      paintSources();
      let bad = null;
      await patchSettings({ source_order: next.every((k, i) => k === def[i]) ? null : next }, what,
        (errs) => { bad = String(errs.source_order || Object.values(errs)[0]); });
      if (pendingOrder === next) pendingOrder = null; // (moved again meanwhile: that order stays on screen)
      paintSources();
      focusAfter = null;
      const box = slots.sources.querySelector('.sc-order-msg');
      if (bad && box) { box.hidden = false; replace(box, icon('warn'), ' ', bad); }
    }
    const move = (k, dir) => {
      const i = order.indexOf(k), j = i + dir;
      if (i < 0 || j < 0 || j >= order.length) return;
      const next = [...order];
      [next[i], next[j]] = [next[j], next[i]];
      focusAfter = { kind: k, dir };
      said.textContent = `${label(k)} is now ${j + 1} of ${order.length}.`;
      saveOrder(next, 'Source order');
    };

    // drag by the grip (mouse, pen or touch): the row follows the pointer and the others make room as it passes them
    function drag(e, li) {
      if (ro || (e.pointerType === 'mouse' && e.button !== 0)) return;
      e.preventDefault();
      const list = li.parentElement, grip = e.currentTarget;
      let startY = e.clientY;
      grip.setPointerCapture?.(e.pointerId);
      li.classList.add('is-dragging');
      const onMove = (ev) => {
        const dy = ev.clientY - startY;
        li.style.setProperty('--dy', `${dy}px`);
        const top = li.offsetTop, mid = top + dy + li.offsetHeight / 2;
        const prev = li.previousElementSibling, next = li.nextElementSibling;
        let moved = false;
        if (prev && mid < prev.offsetTop + prev.offsetHeight / 2) { li.after(prev); moved = true; } // the dragged row itself stays put in the DOM, so it keeps the pointer
        else if (next && mid > next.offsetTop + next.offsetHeight / 2) { list.insertBefore(next, li); moved = true; }
        if (moved) { startY += li.offsetTop - top; li.style.setProperty('--dy', `${ev.clientY - startY}px`); }
      };
      const end = (ev) => {
        window.removeEventListener('pointermove', onMove);
        window.removeEventListener('pointerup', end);
        window.removeEventListener('pointercancel', end);
        li.classList.remove('is-dragging');
        li.style.removeProperty('--dy');
        const next = [...list.children].map((x) => x.dataset.kind);
        if (ev.type === 'pointercancel' || next.every((k, i) => k === order[i])) { paintSources(); return; }
        said.textContent = `${label(li.dataset.kind)} is now ${next.indexOf(li.dataset.kind) + 1} of ${next.length}.`;
        saveOrder(next, 'Source order');
      };
      window.addEventListener('pointermove', onMove);
      window.addEventListener('pointerup', end);
      window.addEventListener('pointercancel', end);
    }

    const rows = order.map((k, i) => {
      const x = info(k);
      const li = h('li', { class: ['sc-src', !x.on && 'is-off', ro && 'is-ro'], dataset: { kind: k } },
        h('span', { class: 'sc-src-rank', 'aria-hidden': 'true' }, String(i + 1)),
        ro ? null : h('span', { class: 'sc-grip', title: `Drag to move ${label(k)}`, 'aria-hidden': 'true', onpointerdown: (e) => drag(e, li) }, icon('chev-ud', 'ico--sm')),
        h('div', { class: 'sc-src-main' },
          h('span', { class: 'sc-src-name' }, h('i', { class: `src-m src-m--${k}`, 'aria-hidden': 'true' }), h('b', null, label(k))),
          x.on ? pill('On', { tone: 'live' }) : pill('Off', { tone: 'plain' }),
          // off with data: its connection was removed or its car unmatched; what it sent stays
          h('span', { class: 'sc-src-last faint' }, x.on
            ? (x.last_ms != null ? ['Last data ', agoEl(x.last_ms, tz())] : 'No data yet')
            : (x.last_ms != null ? ['Not set up (history kept) · last data ', agoEl(x.last_ms, tz())] : 'Not feeding this car'))),
        ro ? null : h('div', { class: 'sc-src-acts' },
          h('button', { class: 'btn btn--sm btn--icon sc-up', type: 'button', 'aria-label': `Move ${label(k)} up`, title: `Move ${label(k)} up`, disabled: i === 0, dataset: { move: `${k}:-1` }, onclick: () => move(k, -1) }, icon('chev-d', 'ico--sm')),
          h('button', { class: 'btn btn--sm btn--icon', type: 'button', 'aria-label': `Move ${label(k)} down`, title: `Move ${label(k)} down`, disabled: i === order.length - 1, dataset: { move: `${k}:1` }, onclick: () => move(k, 1) }, icon('chev-d', 'ico--sm'))));
      return li;
    });
    const isDefault = order.every((k, i) => k === def[i]);

    // gap filling: the car's own choice (true or false), or null to follow the server's setting
    const g = s.import_gap_fill ?? null;
    const serverOn = s.import_gap_fill_default ?? null;
    const on = s.import_gap_fill_on ?? (g ?? serverOn ?? false);
    const imports = Array.isArray(s.imports) ? s.imports : null;
    const none = imports != null && !imports.length;
    const onOff = (v) => (v == null ? 'not known' : v ? 'on' : 'off');
    const gapInput = h('input', { type: 'checkbox', id: `sc-gapfill-${cid}`, role: 'switch', checked: !none && !!on, disabled: ro || none,
      onchange: async () => {
        const want = gapInput.checked;
        if (!(await patchSettings({ import_gap_fill: want }, 'Gap filling'))) gapInput.checked = !!on;
      } });
    const used = (imports || []).map((m) => h('li', null, h('i', { class: 'src-m src-m--import', 'aria-hidden': 'true' }), h('b', null, m.label || m.site),
      m.from_ms != null ? h('span', { class: 'faint' }, ` ${date(m.from_ms, tz())} to ${m.to_ms != null ? date(m.to_ms, tz()) : 'now'}`) : null));
    const overlapHref = admin ? `${state.buildUrl('import')}#overlaps` : state.buildUrl('timeline', { car: cid });

    replace(slots.sources, panel({ title: 'Data sources', icon: 'signals', id: 'data-sources', side: h('span', { class: 'faint' }, ro ? 'Changed by an admin' : 'Drag or use the arrows') },
      setting('Priority of the live inputs', 'When two sources cover the same time, the higher one wins, value by value. Imported history always comes after the live inputs.',
        [h('ol', { class: 'sc-order', 'aria-label': `Live inputs of ${car().name}, highest priority first` }, rows), said,
          h('p', { class: 'form-error sc-order-msg', role: 'alert', hidden: true }),
          h('div', { class: 'row sc-order-foot' },
            h('span', { class: 'setting-note' }, isDefault ? 'This is the default order.' : `Default: ${def.map(label).join(', ')}.`),
            !ro && !isDefault ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => { said.textContent = 'Back to the default order.'; saveOrder([...def], 'Default order'); } }, icon('reset', 'ico--sm'), 'Reset to default order') : null)]),
      setting('Gap filling', 'Where no live input has a value at a time, the imported history shown for that span fills it in, such as a position, a charge level or a temperature. Distance, energy and costs are never filled.',
        [h('div', { class: 'switch-row switch-row--inline sc-gap' }, h('span', { class: 'switch' }, gapInput, h('i', { 'aria-hidden': 'true' })),
          h('label', { for: `sc-gapfill-${cid}` }, 'Fill gaps from imported history')),
        none ? h('p', { class: 'setting-note' }, icon('info', 'ico--sm'), ' No imported history: there is nothing to fill gaps from.', admin ? [' ', h('a', { class: 'link', href: state.buildUrl('import') }, 'Import a backup'), '.'] : null)
          : used.length ? h('ul', { class: 'sc-imports', 'aria-label': 'Imported history it uses' }, used) : null,
        h('p', { class: 'setting-note' }, g == null ? ['Follows the server: ', h('b', null, `Server default: ${onOff(serverOn)}`), '.'] : [`Set for this car (${onOff(g)}). `, h('b', null, `Server default: ${onOff(serverOn)}`), '.']),
        g != null && !ro ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => patchSettings({ import_gap_fill: null }, 'Gap filling') }, icon('reset', 'ico--sm'), `Follow the server default (${onOff(serverOn)})`) : null]),
      setting('Overlapping spans', 'Where an import and a live input both recorded the same time, one side is shown for that span and the other is kept.',
        panelLink(overlapHref, admin ? 'Choose per span which source is shown' : 'See per span which source is shown, on the Timeline'))));

    if (focusAfter) {
      const { kind, dir } = focusAfter;
      const b = slots.sources.querySelector(`[data-move="${kind}:${dir}"]`);
      (b && !b.disabled ? b : slots.sources.querySelector(`[data-move="${kind}:${-dir}"]`))?.focus();
    }
  }

  /* ---- Remove this car (settings-cars-remove.js): last on the page, and only for an admin who sees every car */
  function paintRemove() {
    if (mayRemove(ctx)) replace(slots.remove, removePanel(car, removal, remove));
  }
  async function remove() {
    // what was changed here a moment ago is saved first: it counts in the car's version
    await Promise.all([saves.car.run(async () => {}), saves.settings.run(async () => {})]);
    if (!ctx.alive()) return;
    const out = await askRemove(ctx, car);
    if (!out || !ctx.alive()) return;
    if (out === 'gone') { leaveRemoved(ctx, S.car, `${carWords(S.car)} was removed already.`, 'info'); return; }
    if (out === 'changed') { await refresh(); flash('Someone else changed this car; the page shows their change now. Nothing was removed. Try again.', { kind: 'info' }); return; }
    following = true;
    followRemoval(ctx, S.car, { unsure: out === 'unsure' });
  }

  /* ---- the page */
  paintAll();
  replace(ctx.view, head,
    h('div', { class: 'settings-stack' },
      h('p', { class: 'note saving-note', cover: 'web.settings.car.autosave' }, icon('check', 'ico--sm'),
        ro ? ' These settings are changed by an admin; you can read them here.' : ' Every change here is saved at once, but for the default price per kWh, which has a Save button. A short note confirms it.'),
      slots.car, slots.look, slots.uploads, slots.sources, h('div', { class: 'sc-two' }, slots.tz, slots.battery), slots.charging, slots.refs, mayRemove(ctx) ? slots.remove : null));
  ctx.events(['fleet'], (ev) => { if (ev.data?.car === cid && ev.data?.change === 'renamed' && ev.data.name !== S.car.name && !saves.car.waiting) refresh(); });
  ctx.ready();
}

// a calendar day (YYYY-MM-DD) as the ms of its midnight in UTC, to write it with the date formatter in UTC
// the currency a car's charges cost most in (the Charges list's totals), or null
function topCurrency(list) {
  const by = list?.totals?.cost_by_currency || [];
  return by.length ? by.reduce((a, b) => (b.amount > a.amount ? b : a)).currency : null;
}

function dayMs(d) {
  const [y, m, dd] = d.split('-').map(Number);
  return Date.UTC(y, m - 1, dd);
}

// whole days from a to b, both included (dates as YYYY-MM-DD; calendar days, no time zone involved)
function days(a, b) {
  const [y1, m1, d1] = a.split('-').map(Number), [y2, m2, d2] = b.split('-').map(Number);
  return Math.round((Date.UTC(y2, m2 - 1, d2) - Date.UTC(y1, m1 - 1, d1)) / 86400000) + 1;
}
