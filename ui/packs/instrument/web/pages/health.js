// Data health and storage: two routes.
// - /cars/{car}/health: is this car's data arriving and trusted (last upload, last log check, keys, chain
//   gaps, dropped frames, unknown time, logs waiting, rebuild), the gaps in the period, the car's totals per
//   source, what its data takes on disk (by kind and by day), and every decoded signal of its newest log
//   with a chosen series over the period.
// - /system: the server's storage (by kind, free space, growth, "full in"), the server's own health
//   (uptime, versions, memory, timings, the /health address), the one error shape of the API, and every
//   car's data status in one paged list.
// API: GET cars/{car}/health, cars/{car}/gaps, cars/{car}/totals?source=, cars/{car}/updates (summary),
// cars/{car}/storage, cars/{car}/signals/latest, cars/{car}/signals; POST cars/{car}/rebuild (admin),
// PATCH can-keys/{key} (admin: a key's name, can-key-name.js); GET, POST cars/{car}/full-rebuild and
// DELETE system/full-rebuild (admin, the "Rebuild all data" button: pages/full-rebuild.js); GET cars/{car}/logs/unsigned, POST
// and DELETE cars/{car}/logs/use-unsigned (admin: the logs without a signature, pages/unsigned-logs.js); GET, POST
// cars/{car}/gps-layout/fit and PUT cars/{car}/gps-layout (admin, "Find GPS layout"), GET cars/{car}/gps-layout
// (the GPS layout line, everyone): shared/gpsfit.js;
// GET system/storage, system/health (admin), cars, cars/{car} (the names of the cars the server's work holds now),
// geocode/status, integrations/overview (admin: the counts on the card that leads to the connections overview).
// Live: `health` events of the car change every figure of "Is data arriving?" in place (live events, polling
// only while the live stream is down); `rows` events of the car load the gaps and totals again, in place; on
// /system, `storage` events change the storage figures in place.

import * as state from '../shared/state.js';
import { srcMark, srcText } from '../core/source.js';
import { teslaCarStatus, lastErrorText, teslaAccountHref } from './tesla-account.js';
import { h, replace, cover } from '../shared/dom.js';
import { format, convert } from '../shared/units.js';
import { column, downloadCsv, csvFilename } from '../shared/csv.js';
import { formatDateTime, formatDuration, formatDayKey, dayRange, HOUR, shownZone, zoneOwner } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { icon } from '../core/icons.js';
import { pageHead, pageTabs, panel, metric, figures, pill, tag, kv, csvButton, panelLink } from '../core/page.js';
import { dataTable, windowTable } from '../core/table.js';
import { scrollBox } from '../shared/scrollbox.js';
import { emptyState, errorState, errorWords } from '../core/states.js';
import { isPageFailed } from '../shared/build.js';
import { openCarSwitcher } from '../core/carswitch.js';
import { openPeriodPicker } from '../core/period.js';
import { flash } from '../core/flash.js';
import { isAdmin } from '../core/prefs.js';
import { barChart } from '../core/chart.js';
import { mountScrub } from '../core/scrub.js';
import { allSignals, signalLane, signalKind, unknownSignalLane, laneLoader, dataBounds, MAX_LANES } from '../core/signals.js';
import { q, agoEl, statePill, stateLabel, DASH } from '../core/fmt.js';
import { overviewCard } from './conn-overview.js';
import { deviceText, renameKeyButton } from './can-key-name.js';
import { fullRebuild } from './full-rebuild.js';
import { askPassword } from './settings-server-move.js';
import { gpsLayoutSection, hasCanData } from '../shared/gpsfit.js';
import { confirmDialog } from '../core/dialog.js';
import { follow, carOf, onRows, FALLBACK_POLL_MS } from '../shared/live.js';
import { morph, morphChildren, keepEl } from '../core/morph.js';
import { rowText as frRowText, held as frHeld, cancelling as frCancelling, percent as frPercent, staleText as frStale, speedLine } from '../shared/fullrebuild.js';
import { unsignedLogs } from './unsigned-logs.js';

// every log of the car as the CAN Bridge app is told it now (`sentry-mate log-checks --car` prints the same)
function logChecksText(lc, fmt) {
  if (!lc) return '';
  const why = [['mismatch', lc.mismatch], ['bad signature', lc.bad_signature], ['unsigned', lc.unsigned], ['chain break', lc.chain_break]]
    .filter((x) => x[1]).map((x) => `${x[0]} ${fmt(x[1])}`).join(', ');
  return `All logs as the CAN Bridge app is told: ${fmt(lc.verified)} verified, ${fmt(lc.pending)} pending, ${fmt(lc.failed)} failed${why ? ` (${why})` : ''}.`;
}

export const id = 'health';
export const css = true;
export const title = (ctx) => (ctx.car ? 'Data health and storage' : 'Server and storage');

const enc = encodeURIComponent;
const iso = (ms) => (ms == null ? '' : new Date(ms).toISOString());
const bytes = (v) => format(v, 'bytes');
// the held cars and the pieces of work listed under "Work now", each; only their cars are looked up by name
const WORK_SHOWN = 5;
// the days with unreadable logs named under "Missing on the server"; the rest are counted
const UNREADABLE_SHOWN = 5;
// the period for resources that fall back to a short window without from_ms (health 30 days, signals 1 hour):
// All time sends from_ms 0, so their figures cover the same window as the gaps list
const fullPeriod = (params) => ({ ...params, from_ms: params?.from_ms ?? 0 });
// the figures of /health that cover a period: a `health` event has them for the default 30 days only
const PERIOD_KEYS = ['unknown_ms', 'unknown_spans', 'unknown_spans_total', 'chain_gaps', 'chain_gaps_total', 'dropped_frames', 'dropped_frames_total'];
// "N km are in both" when the two sources overlap and the total counts the overlap once
function overlapText(a, b, total, kind, noun) {
  const both = (a ?? 0) + (b ?? 0) - (total ?? 0);
  if (total == null || !(both > 0.5)) return '';
  const n = kind === 'count' ? `${formatNumber(Math.round(both))} ${noun}` : format(both, kind);
  return ` ${n} ${kind === 'count' && Math.round(both) === 1 ? 'is' : 'are'} in both and counted once in the total.`;
}

/* ------------------------------------------------------------------ words */

const REASONS = {
  upload_silence: {
    title: 'No log has arrived for a while',
    text: 'The CAN Bridge has not sent a log lately. Check that it has power and a network, and that its key below still uploads. Nothing is lost while the car is asleep; logs kept on the bridge come in when it is back.',
    fix: 'Check the keys', page: 'settings-cars',
  },
  trust_failed: {
    title: 'The last log failed its check',
    text: 'Its signature or hash chain did not match, so its data is kept apart and not used. Pair the bridge again if its key changed.',
    fix: 'Pair the bridge again', page: 'settings-cars',
  },
  logs_waiting_trust: {
    title: 'Logs wait for a key to be trusted',
    text: 'They arrived from a key nobody has approved yet. Approve or assign the key and they are read at once.',
    fix: 'Approve the key', page: 'settings-cars',
  },
  gps_inputs_disagree: {
    title: 'Positions from one input are out of step',
    text: 'One input’s GPS positions are far from the other inputs’ positions at the same moments, more than lag or noise explains (often a decoding problem). Its positions are not used there; the other inputs’ positions are. The rest of its data is still used.',
    fix: null, page: null,
  },
  logs_missing: {
    title: 'Logs missing on the server',
    text: 'The server lost some logs it had recorded and asked the car to send them again. They come in by themselves when the CAN Bridge has them; see Missing on the server below.',
    fix: null, page: null,
  },
  logs_unreadable: {
    title: 'Stored logs cannot be read',
    text: 'The file that holds a day’s logs on the server is damaged or did not read. The car is not asked for those logs. Put the file back from a backup; Missing on the server below names the days, and the server’s next look clears this.',
    fix: null, page: null,
  },
  rebuild_pending: {
    title: 'Drives and charges are being rebuilt',
    text: 'They are worked out again from the stored logs. This page follows it as it goes until it is done; nothing needs doing.',
    fix: null, page: null,
  },
};
const TRUST = {
  verified: ['Verified', 'live', 'Signed by a trusted key and in the hash chain.'],
  unsigned: ['Unsigned', 'warm', 'The bridge sent it without a signature; its data is used but cannot be proven.'],
  failed: ['Failed', 'warm', 'Its signature or chain did not match; its data is not used.'],
  could_not_sign: ['Could not sign', 'warm', 'The bridge sent it but could not sign it, and said so.'],
};
/** The words of a check result; one this page does not know is shown as the server says it, never as no log at all. */
const trustWords = (result) => (result ? TRUST[result] || [String(result).replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase()), 'warm', ''] : null);
// an upload silence while logs came within the day, the newest data in them over a day old (whether the bridge has
// more to send is not known here)
const BACKLOG = {
  title: 'Only older data has arrived',
  text: 'Logs came in within the last day, but the newest data in them is more than a day old. The CAN Bridge may still be sending what it kept; this clears by itself once newer data comes. A sleeping car records nothing, so this can be normal. If the car was driven since, check that the CAN Bridge is recording.',
  fix: null, page: null,
};
// an upload silence while the bridge itself was in touch within the day, with no log in it
const IN_TOUCH = {
  title: 'No new data, though the CAN Bridge is in touch',
  text: 'The CAN Bridge reached the server within the last day but has sent no new log. A sleeping car records nothing, and nothing is lost. If the car was driven since, check that the CAN Bridge is recording.',
  fix: null, page: null,
};
const TRUST_REASONS = {
  signature_mismatch: 'the signature does not match the key',
  chain_break: 'it does not follow the log before it',
  unknown_key: 'the key is not known',
  bad_format: 'the file could not be read',
};
// why a stretch of time is unknown, by the server's word (`reason` of an unknown span, `gap_reason` of a gap). A log
// that was left out says which way: failed_check is its signature, hash or chain; unreadable is a stored log that
// could not be decoded; other_vin is a log whose frames name another car
const SPAN_REASONS = {
  no_log: 'no log arrived', arriving: 'a log arrived and is being added', not_recorded: 'recording was paused',
  dropped_frames: 'the bridge dropped frames',
  failed_check: 'the log failed its check', unreadable: 'the log could not be read', other_vin: 'the log names another car’s VIN',
  chain_gap: 'a log is missing from the chain', paused: 'recording was paused',
};
const GAP_CAUSES = {
  no_log: ['No log', 'Nothing arrived for this time.'],
  arriving: ['Arriving', 'A log arrived for this time and is being added.'],
  not_recorded: ['Not recorded', 'The car moved while the bridge was not recording.'],
  chain_gap: ['Chain gap', 'A log in the hash chain is missing.'],
  unknown: ['Unknown', 'The data here could not be used: a log failed its check, could not be read, names another car or lost frames.'],
};
// what each kind of stored data holds, in plain words
const KIND_TEXT = {
  logs: 'The CAN logs as the bridge sent them, compressed and signed. Everything else can be rebuilt from these.',
  series: 'Values over time (1 per second while driving or charging), used by charts.',
  curves: 'Power, volts and amps of every charge, second by second.',
  rows: 'One row per drive, charge, state and visit.',
  imported: 'History brought in from TeslaMate or TeslaFi.',
  tesla_api: 'Values read from the Tesla API.',
  tiles: 'Map tiles kept on this server, so maps work offline.',
  places: 'Places, prices and settings.',
  geocode: 'Addresses already looked up.',
};

// what sets the day cache's limit now (`db.cache_limit_from`), in words
const CACHE_FROM = {
  host: 'about a quarter of the machine’s free memory',
  container: 'about a quarter of what the container’s memory limit leaves free',
  cap: 'its own cap',
  unknown: 'a fixed size',
};

const COORD = new Set(['gps_latitude', 'gps_longitude']);

function signalText(s) {
  if (s.available === false) return 'Not available';
  if (s.value_name) return s.value_name;
  if (s.value == null) return DASH;
  if (COORD.has(s.series)) return `${formatNumber(s.value, { minimumFractionDigits: 5, maximumFractionDigits: 5 })}°`;
  const k = signalKind(s);
  if (k) return format(s.value, k, k === 'pressure' || k === 'voltage' ? {} : undefined);
  return s.unit ? `${formatNumber(s.value, { maximumFractionDigits: 2 })} ${s.unit}` : formatNumber(s.value, { maximumFractionDigits: 2 });
}

const API_ERRORS = [
  [400, 'bad_input', 'A value has the wrong type, a field is unknown or a filter is not valid. fields names each one.'],
  [401, 'not_signed_in', 'No session, or it ended. Sign in again.'],
  [403, 'csrf', 'A change came without the X-Sentry-Mate header, so it may not be from this app.'],
  [403, 'not_allowed', 'The account may read this but not change it (a watch account), or it is for admins only.'],
  [404, 'no_such_car', 'There is no such car, or this account may not see it. Both answer the same, so a hidden car cannot be found by trying ids.'],
  [404, 'not_found', 'No such address, or a drive, charge, place or other row that is not there (each has its own no_such_… code).'],
  [405, 'method_not_allowed', 'This address does not take that method. The Allow header lists the ones it does.'],
  [409, 'stale_version', 'Someone changed it first. The answer carries the current version; load and try again.'],
  [409, 'import_running', 'Another import is not finished yet.'],
  [413, 'too_large', 'The body is over 1 MB.'],
  [422, 'invalid', 'Well formed but against a rule (an unknown time zone, an empty password). fields names each one.'],
  [429, 'throttled', 'Too many tries. Retry-After says how many seconds to wait.'],
  [500, 'server_error', 'Something broke on the server. Nothing was changed.'],
];

/* ------------------------------------------------------------------ mount */

export async function mount(ctx) {
  return ctx.car ? mountCar(ctx) : mountSystem(ctx);
}

const kvRow = (label, value, ic, opts = {}) => [label, value, { icon: ic, ...opts }];
const when = (ctx, ms) => (ms == null ? DASH : formatDateTime(ms, ctx.tz, { now: ctx.api.now() }));
// the inputs as the line of the readings left out names them
const LEFT_OUT_FROM = { smo: 'SMO', tesla_api: 'the Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'local TeslaMate' };
/** Data health and Import are two tabs (an admin's: nobody else can import). */
const healthTabs = (ctx, here) => (ctx.admin ? pageTabs('Data', [{ label: 'Data health', href: here, on: true }, { label: 'Import', href: state.buildUrl('import') }]) : null);
const timelineAt = (car, from, to) => state.buildUrl('timeline', { car, period: { from: from - HOUR, to: to + HOUR } });

/** True on a phone, where a table's rows are cards and there is no heading to click. */
const onPhone = () => !!document.documentElement.dataset.phone;
/** Where a long list stands: a box that scrolls inside on a computer; on a phone the first ten, with "Show more" (a box in a scrolling page is hard to use by thumb). */
const longList = (label) => (onPhone() ? { limit: 10 } : { box: label, autoMore: true });

/**
 * The first read of one part of a page: when it fails, that part says so (show(its error, with Try again)) and the rest
 * of the page stands. A fault that passes (no answer, too many requests, a server that starts) is tried again by itself.
 * Resolves to null, or to the first error. A page file that could not be loaded is the whole page's.
 */
function readPart(ctx, load, show) {
  let timer = null, tries = 0;
  ctx.onCleanup(() => clearTimeout(timer));
  const passes = (e) => e?.status === 0 || e?.status === 429 || e?.status >= 500;
  const failed = (e) => { if (ctx.alive()) ctx.fail(e); };
  // after 5, 10, 20 ... at most 60 s; a tab nobody looks at waits
  const later = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      if (!ctx.alive()) return;
      if (document.hidden) later(); else run(false).catch(failed);
    }, Math.min(60000, 5000 * 2 ** tries++));
  };
  // say: show the error (a try by itself that fails too leaves the words, and the button, as they are)
  const run = (say) => {
    clearTimeout(timer);
    return load().then(() => null, (e) => {
      if (isPageFailed(e)) throw e;
      if (!ctx.alive()) return e;
      if (say) {
        show(errorState(e, { home: false, compact: true, retry: (ev) => {
          const btn = ev.currentTarget;
          btn.disabled = true;
          run(true).catch(failed).finally(() => { btn.disabled = false; });
        } }));
      }
      if (passes(e)) later();
      return e;
    });
  };
  return run(true);
}

function reloadButton(onclick, coverId = null) {
  return h('button', {
    class: 'btn', type: 'button', cover: coverId, onclick,
    title: 'Read every figure on this page again now. Health, gaps and totals also change by themselves when the car’s data changes.',
  }, icon('reset', 'ico--sm'), 'Reload');
}

function kindsTable(ctx, kinds, total, { title, csvName, coverIds }) {
  const rowsOf = (ks, all) => (ks || []).map((k) => ({ ...k, share: all ? (k.bytes / all) * 100 : null }));
  const rows = rowsOf(kinds, total);
  const t = dataTable(ctx, {
    title, icon: 'server', rows, cls: 'hl-kinds', csvName, cover: coverIds,
    sort: { key: 'bytes', dir: 'desc' },
    note: `Sizes as stored on disk: compressed, and encrypted at rest. Largest first${onPhone() ? '' : '; click a heading to sort'}.`,
    columns: [
      {
        key: 'label', label: 'What', sort: true, cover: 'dbinfo.sizes.table', value: (r) => r.label,
        render: (r) => h('span', { class: 'cell-text' }, h('span', { class: 'main' }, r.label), h('span', { class: 'sub hl-wrap' }, KIND_TEXT[r.kind] || '')),
        csv: { label: 'What', value: (r) => r.label },
      },
      {
        key: 'bytes', label: 'On disk', num: true, sort: true, cover: 'dbinfo.sizes.data', value: (r) => r.bytes,
        render: (r) => h('span', { class: 'cell-text' }, bytes(r.bytes), h('span', { class: 'bar hl-bar', vars: { '--w': `${r.bytes ? Math.max(1, r.share || 0) : 0}%` } }, h('i'))),
        csv: { label: 'On disk (bytes)', value: (r) => r.bytes },
      },
      {
        key: 'share', label: 'Share', num: true, sort: true, value: (r) => r.share,
        render: (r) => format(r.share, 'percent', { digits: 1 }),
        csv: column('Share', 'share', 'percent', { digits: 2 }),
      },
    ],
    empty: () => emptyState({ icon: 'server', title: 'Nothing stored yet', text: 'Storage grows once the first log arrives.' }),
  });
  const totalVal = h('span', { class: 'hl-total-val' }, bytes(total));
  const totalEl = h('div', { class: 'hl-total', cover: 'dbinfo.sizes.total' },
    h('span', { class: 'metric-label' }, 'All kinds together'), totalVal);
  t.el.append(totalEl);
  // new sizes of the same kinds: the rows and the total, in the table already there
  let last = JSON.stringify([kinds, total]);
  t.update = (ks, all) => {
    const now = JSON.stringify([ks, all]);
    if (now === last) return;
    last = now;
    t.setRows(rowsOf(ks, all));
    if (totalVal.textContent !== bytes(all)) totalVal.textContent = bytes(all);
  };
  return t;
}

/* ================================================================== car */

// the signals on the chart of a page being built again for another day (see ctx.onDay): { car, at, chosen, view }
let keptPlot = null;
const MIN_FROM_END_MS = 60_000;

async function mountCar(ctx) {
  const { car, tz, period } = ctx;
  const cid = car.id;
  const admin = isAdmin();
  const base = `cars/${enc(cid)}`;
  let readAt = ctx.api.now();

  const readAtEl = h('span', null);
  const paintReadAt = () => replace(readAtEl, `read ${formatDateTime(readAt, tz, { now: ctx.api.now(), seconds: true })}`);
  paintReadAt();

  const reloadBtn = reloadButton(() => reloadAll(true), 'dbinfo.control.refresh');
  const head = pageHead({
    eyebrow: car.name, title: 'Data health and storage', cls: 'hl-head',
    sub: [period.label, readAtEl, `times in ${tz.replace(/_/g, ' ')}`],
    purpose: 'Whether this car’s data is arriving, complete and trusted, with the fix for anything that is not; what is recorded; and how much room it takes.',
    actions: [
      h('button', { class: 'btn head-car', type: 'button', cover: 'dbinfo.filter.car', onclick: openCarSwitcher,
        title: 'Show another car. Everything on this page is about one car; the server’s storage is on Server and storage.' },
      icon('car', 'ico--sm'), h('span', { class: 'name-cut' }, car.name), icon('chev-d', 'ico--sm')),
      h('button', { class: 'btn head-period', type: 'button', onclick: (e) => openPeriodPicker(e.currentTarget), title: 'The period of the gaps, dropped frames, unknown time and the signal chart. Totals are all-time.' },
        icon('calendar', 'ico--sm'), period.label, icon('chev-d', 'ico--sm')),
      reloadBtn,
      h('a', { class: 'btn btn--ghost', href: state.buildUrl('health') }, icon('server', 'ico--sm'), 'Server and storage'),
    ],
  });

  const root = h('div', { class: 'hl-page', cover: 'shots.database-info' });

  /* ---------- health */
  const healthSlot = h('div', { class: 'hl-health-body' });
  const healthPanel = panel({ title: 'Is data arriving?', icon: 'pulse', cls: 'hl-health', cover: 'faq.stopped-recording',
    side: panelLink(state.buildUrl('settings-cars', { car: cid }), 'Settings: Cars') }, healthSlot);

  // Rebuild all data (admin): everything worked out for this car made again from the stored data. The button (and,
  // while one runs, Cancel, Start now, Tonight and Pause) stands in the row that says how far it is; built once and
  // kept when the card is painted again. The steps, the problems and the recent runs are on Settings: Server and access
  const names = new Map([[cid, car.name]]);
  const full = admin ? fullRebuild(ctx, { car, label: 'Rebuild all data', bare: true, carName: (id) => names.get(id) || id, onStatus: () => paintRebuildRow(), onEnded: () => reloadAll(false) }) : null;
  // the other cars' names, for the step line of a run over every car
  if (admin) ctx.api.list('cars', { limit: 500 }).all({ max: 5000 }).then((cs) => { for (const c of cs) names.set(c.id, c.name); if (ctx.alive()) full.repaint(); }).catch(() => {});
  if (full) full.el.id = 'full-rebuild';
  // GPS layout: the layout this car's Screenmate GPS frames are read with, always shown for a car with SMO data,
  // with Find GPS layout and Reset to standard for admins (read-only for others); built once and kept in place
  // when the card is drawn again (the fit opens under its line once used)
  const gpsLayout = gpsLayoutSection({
    api: ctx.api, car: cid, admin, alive: () => ctx.alive(), flash, when: (ms) => when(ctx, ms),
    confirm: (text, o) => confirmDialog(text, { title: o.title, ok: o.ok }),
    errorText: (e) => errorWords(e).text, onApplied: () => refreshHealth(), password: (o) => askPassword(ctx, o),
    btnClass: 'btn btn--sm', applyClass: 'btn btn--sm btn--primary', resetClass: 'btn btn--sm btn--ghost', barClass: 'bar', icon: (n) => icon(n, 'ico--sm'),
  });
  ctx.onCleanup(() => gpsLayout.stop());
  let gpsRead = false;
  // the logs without a signature, with Use unsigned logs and Stop using (admins only: the answers are admin reads);
  // built once and kept in place, read again with the health figures
  const unsigned = admin ? unsignedLogs(ctx, { car, when, onChanged: () => { refreshHealth(); loadTotals().catch(() => {}); } }) : null;
  // the row's words: the full rebuild's step while one runs for this car, else the period rebuild's state
  const rebuildVal = h('span');
  // and the Rebuild speed row while one runs: logs a second now and the stage that takes most of the time (the full
  // rebuild's `speed` for admins, else the car health's `rebuild_speed`); hidden while none runs
  const speedVal = h('span');
  let lastPending = false;
  let lastSpeed = null;
  function paintRebuildRow() {
    const fs = full?.status();
    let speed = null;
    let runs = lastPending;
    const r = fs?.this_car ? frRowText(fs, ctx.api.now(), (id) => names.get(id) || id) : null;
    if (r) {
      rebuildVal.className = r.tone;
      const pct = frHeld(fs) || frCancelling(fs) ? null : frPercent(fs);
      rebuildVal.textContent = pct == null ? r.text : `${r.text} · ${pct}%`;
      // (a paused, waiting or cancelling run has no speed: the row is hidden then)
      runs = fs.phase === 'decoding' && !frHeld(fs) && !frCancelling(fs);
      speed = fs.speed;
    } else {
      const stale = !lastPending && !!fs?.car_stale;
      rebuildVal.className = lastPending || stale ? 'warn' : '';
      rebuildVal.textContent = lastPending ? 'Running' : stale ? 'Made by an older version' : 'Nothing pending';
      rebuildVal.title = stale ? frStale(fs) : '';
      speed = lastSpeed;
    }
    // (none for an account that does not see every car: the speed is the server's whole decoding, never sent to it)
    const line = speedLine(speed, ctx.me?.cars === 'all');
    speedVal.textContent = line || '';
    const row = speedVal.closest('.kv-row');
    if (row) row.hidden = !runs || line === null;
  }

  // the figures follow the car's `health` events; its endpoint is read at the start, after a reconnect and, only
  // while the live stream is down, every few seconds (every 3 s while a rebuild runs)
  let wasPending = false;
  let teslaRows = null;
  let lastHl = null;
  let eventPeriod = null;
  let periodTimer = null;
  ctx.onCleanup(() => clearTimeout(periodTimer));
  async function readHealth() {
    const [hl, , ts] = await Promise.all([
      ctx.api.get(`${base}/health`, fullPeriod(ctx.params)),
      // the GPS layout line's first reads (so it is drawn whole), then the layout again with every read
      gpsRead ? gpsLayout.load().catch(() => {}) : gpsLayout.ready.then(() => { gpsRead = true; }),
      // the Tesla API input for this car (admins only): what the server does for it now
      admin ? ctx.api.get('integrations/tesla/status').catch(() => null) : Promise.resolve(null),
      unsigned ? unsigned.load() : null,
    ]);
    teslaRows = ts;
    return hl;
  }
  function onHealth(v, how) {
    let hl = v;
    if (how === 'event' && lastHl) {
      // an event's period figures (unknown time, chain gaps, dropped frames) cover the last 30 days: the page's own
      // read keeps them for its period, and is made again (at most every 2 s) when the event's ones changed
      const sig = JSON.stringify(PERIOD_KEYS.map((k) => v[k] ?? null));
      if (sig !== eventPeriod && !periodTimer) periodTimer = setTimeout(() => { periodTimer = null; if (ctx.alive()) healthLive.refresh(); }, 2000);
      eventPeriod = sig;
      hl = { ...v };
      for (const k of PERIOD_KEYS) hl[k] = lastHl[k];
    }
    lastHl = hl;
    paintHealth(hl);
    if (!hl.rebuild_pending && wasPending) {
      // the rebuild finished: the gaps and totals it changed are read again too
      gapsTable.reload();
      loadTotals().catch(() => {});
    }
    wasPending = !!hl.rebuild_pending;
  }
  let healthLive = null;
  const refreshHealth = () => healthLive?.refresh();

  let spanBox = null;   // the unknown spans' box (its observers end when it is drawn anew)
  let spanEl = null;
  let spanSig = null;
  let spanN = 0;
  ctx.onCleanup(() => spanBox?.destroy());
  function paintHealth(hl) {
    const trust = hl.last_log_trust || {};
    const tw = trustWords(trust.result);
    const lately = (ms) => ms != null && ctx.api.now() - ms < 24 * HOUR;
    const spans = hl.unknown_spans || [];
    // the lists hold the newest 500; the totals count the whole period
    const spanCount = hl.unknown_spans_total ?? spans.length;
    const reasons = hl.reasons || [];
    const status = h('div', { class: ['hl-status', hl.healthy ? 'is-ok' : 'is-warn'] },
      h('span', { class: 'hl-status-ic' }, icon(hl.healthy ? 'check' : 'warn')),
      h('div', null,
        h('div', { class: 'hl-status-head' }, hl.healthy ? (car.sold ? 'Sold: no new data is expected' : hl.newest_log_ms == null ? 'No logs are expected' : 'Data is arriving and checks out') : `${reasons.length === 1 ? 'One thing needs' : `${reasons.length} things need`} attention`),
        h('p', { class: 'explain' }, hl.healthy
          ? car.sold ? 'Its history stays, and nothing in it needs attention. The same test sets “healthy” in MQTT.'
            : hl.newest_log_ms == null ? 'No CAN Bridge sends logs for this car: its history comes from elsewhere, and nothing in it needs attention. The same test sets “healthy” in MQTT.'
              : 'Logs arrive, pass their signature and chain checks, and nothing waits. The same test sets “healthy” in MQTT.'
          : 'Each problem is listed with what causes it and how to fix it. The same test sets “healthy” in MQTT.')));
    const fixes = reasons.length ? h('ul', { class: 'hl-fixes' }, reasons.map((code) => {
      const silence = code === 'upload_silence' ? (lately(hl.newest_log_ms) ? BACKLOG : lately(hl.last_upload_ms) ? IN_TOUCH : null) : null;
      const r = silence || REASONS[code] || { title: code, text: '', fix: null };
      // what puts it right is further down this page
      const below = code === 'logs_missing' || code === 'logs_unreadable' ? 'missing' : code === 'gps_inputs_disagree' && hasCanData(car, hl) ? 'gps' : null;
      return h('li', { class: 'hl-fix' },
        h('span', { class: 'hl-fix-ic' }, icon('warn', 'ico--sm')),
        h('div', null, h('div', { class: 'hl-fix-head' }, r.title), h('p', { class: 'hl-fix-text' }, r.text),
          r.fix ? h('a', { class: 'btn btn--sm', href: state.buildUrl(r.page, { car: cid }) }, r.fix, icon('chev-r', 'ico--sm')) : null,
          code === 'gps_inputs_disagree' ? h('p', { class: 'hl-fix-text hl-fix-more' }, 'See GPS layout below: Find GPS layout works out how this car’s Screenmate GPS frames should be read.') : null,
          below ? h('button', { class: 'btn btn--sm', type: 'button', dataset: { below }, onclick: (e) => showBelow(e.currentTarget.dataset.below) }, 'Show it') : null));
    })) : null;

    const figs = figures([
      metric('Last upload', hl.last_upload_ms != null ? agoEl(hl.last_upload_ms, tz) : null, null, {
        why: 'Nothing has come from the CAN Bridge yet.', explain: hl.last_upload_ms != null ? `${when(ctx, hl.last_upload_ms)}: the CAN Bridge's last contact.${hl.newest_log_ms != null ? ` Newest log arrived ${when(ctx, hl.newest_log_ms)}.` : ''} A car that sleeps sends nothing; that is not a fault.` : 'Pair a CAN Bridge on Settings: Cars.',
      }),
      metric('Last log check', tw ? h('span', { class: tw[1] === 'live' ? 'ok' : 'warn' }, tw[0]) : null, null, {
        why: 'No log checked yet.',
        explain: [tw ? `${tw[2]}${trust.reason ? ` Reason: ${TRUST_REASONS[trust.reason] || trust.reason}.` : ''}${trust.log_start_ms != null ? ` Log from ${when(ctx, trust.log_start_ms)}.` : ''}` : '', logChecksText(hl.log_checks, formatNumber)].filter(Boolean).join(' ') || null,
      }),
      metric('Logs waiting', hl.logs_waiting ?? null, 'count', { explain: hl.logs_waiting ? 'Arrived but not read: their key is not trusted yet.' : 'Every log that arrived has been read.' }),
      metric('Unknown time', hl.unknown_ms != null ? formatDuration(hl.unknown_ms) : null, null, {
        why: 'Not known.', explain: `In the period: time with no usable data from any input or import (not asleep, which is known). ${formatNumber(spanCount)} ${spanCount === 1 ? 'span' : 'spans'} of a minute or more; shorter ones count in the total.`,
      }),
      metric('Chain gaps', hl.chain_gaps_total ?? (hl.chain_gaps || []).length, 'count', { explain: 'Logs missing from the hash chain in the period.' }),
      metric('Dropped frames', hl.dropped_frames_total ?? (hl.dropped_frames || []).length, 'count', { explain: 'Times in the period where the bridge could not keep up and lost CAN frames.' }),
    ], 'hl-figs');

    const flags = kv([
      kvRow('Uploads', hl.uploads_enabled ? h('span', { class: 'ok' }, 'Accepted') : h('span', { class: 'warn' }, 'Turned off for this car'), 'upload'),
      full ? kvRow(keepEl(full.el, 'rebuild'), keepEl(rebuildVal, 'rebuild-row'), null) : kvRow('History', keepEl(rebuildVal, 'rebuild-row'), 'reset'),
      kvRow('Speed', keepEl(speedVal, 'rebuild-speed'), 'gauge', { title: 'While a rebuild runs: the logs it works on a second now (the last half minute), and the part of a log’s work that takes the most of that time.' }),
    ]);

    // keys of this car
    const keys = hl.keys || [];
    const keyList = h('div', { class: 'hl-keys' },
      h('h3', { class: 'hl-sub' }, 'CAN Bridge keys'),
      keys.length ? h('ul', { class: 'hl-key-list' }, keys.map((k) => h('li', { class: 'hl-key' },
        icon('lock', 'ico--sm'),
        h('span', { class: 'cell-text' }, h('span', { class: 'main' }, deviceText(k), k.preferred ? tag('Preferred', 'live') : null,
          renameKeyButton(ctx, k, admin, refreshHealth)),
          h('span', { class: 'sub mono' }, k.key)),
        h('span', { class: 'cell-text hl-key-r' }, k.last_upload_ms != null ? agoEl(k.last_upload_ms, tz) : h('span', { class: 'faint' }, 'never uploaded'),
          h('span', { class: ['sub', k.logs_waiting ? 'warn' : null] }, k.logs_waiting ? `${formatNumber(k.logs_waiting)} waiting` : 'none waiting'),
          // admins: the key's received logs, live, with their downloads (Settings: Integrations, the connection's view)
          admin ? h('a', { class: 'panel-link hl-key-logs', href: state.buildUrl('settings-integrations', { query: { conn: `smo:${cid}`, key: k.key } }) }, 'Received logs', icon('chev-r', 'ico--sm')) : null))))
        : h('p', { class: 'note' }, 'No key is tied to this car yet. Pair a CAN Bridge on Settings: Cars.'));

    // unknown spans: the list is made again only when they changed (its scroll box keeps its place otherwise)
    const sig = JSON.stringify([spans, !hl.unknown_ms]);
    if (sig !== spanSig || !spanEl) {
      spanBox?.destroy(); spanBox = null;
      spanSig = sig;
      spanN += 1;
      spanEl = h('div', { class: 'hl-spans' },
        h('h3', { class: 'hl-sub' }, 'Unknown time in the period'),
        spans.length ? (spanBox = scrollBox({ cls: 'hl-span-box scroll-box--fit', label: 'Unknown time in the period' }, h('ul', { class: 'hl-span-list' }, spans.map((s) => h('li', null,
          h('a', { class: 'link', href: timelineAt(cid, s.start_ms, s.end_ms ?? ctx.api.now()), title: 'Open the timeline at this time' }, when(ctx, s.start_ms)),
          h('span', { class: 'faint' }, s.end_ms == null ? ' · still unknown' : ` · ${formatDuration(s.end_ms - s.start_ms)}`),
          h('span', null, ` · ${SPAN_REASONS[s.reason] || s.reason}`)))))).el
          : h('p', { class: 'note' }, hl.unknown_ms ? 'None of a minute or more.' : 'None: every moment of the period is known (driving, charging, parked or asleep).'));
    }
    const spanList = keepEl(spanEl, `spans-${spanN}`);

    lastPending = !!hl.rebuild_pending;
    lastSpeed = hl.rebuild_speed || null;

    // only the texts that changed are written; the full rebuild's buttons stay as they are
    morphChildren(healthSlot, [status, fixes, figs, leftOutLines(hl.left_out), h('div', { class: 'hl-health-cols' }, h('div', null, keyList, flags, teslaBlock()), h('div', null, spanList, missingBlock(hl.missing_logs || {}), unsigned ? keepEl(unsigned.el, 'unsigned') : null)), hasCanData(car, hl) ? keepEl(gpsLayout.el, 'gps-layout') : null]);
    // (after the rows are in place: the speed row is shown or hidden on the one in the page)
    paintRebuildRow();
  }

  // the readings the server held back because they could not be right: a quiet line per input that had any (what is
  // shown is right without them, and nothing is to be done), nothing when there were none
  function leftOutLines(list) {
    const some = (list || []).filter((x) => x.readings > 0);
    if (!some.length) return null;
    return h('div', { class: 'hl-left-out' }, some.map((x) => {
      const one = x.readings === 1;
      const last = x.last_ms == null ? '' : `, last ${formatDateTime(x.last_ms, ctx.tz, { weekday: false, now: ctx.api.now() })}`;
      return h('p', { class: 'note' },
        `${formatNumber(x.readings)} ${one ? 'reading' : 'readings'} from ${LEFT_OUT_FROM[x.input] || x.input} ${one ? 'was left out because it' : 'were left out because they'} could not be right${last}`);
    }));
  }

  // "Show it" at a problem: its part further down (looked up when pressed: a repaint may have put another in its place)
  function showBelow(which) {
    (which === 'gps' ? gpsLayout.el : healthSlot.querySelector('.hl-missing'))?.scrollIntoView({ block: 'start' });
  }

  // logs the server recorded but no longer has: how many, since when, whether the car was asked again, and the
  // ones the car no longer has either (lost for good: unknown time on the timeline), and the days whose stored logs
  // could not be read (not counted: whether one is missing can't be told). Always shown.
  function missingBlock(m) {
    const n = m.count || 0, gone = m.gone || 0, days = m.unreadable_days || [];
    const checked = m.scanned_ms != null ? `Last checked ${when(ctx, m.scanned_ms)}. The server looks at start-up and once a day.` : 'Not checked yet. The server looks at start-up and once a day.';
    const head = h('h3', { class: 'hl-sub' }, 'Missing on the server');
    // (the days are UTC, as the files are named; the first few, as the audit log says them)
    const more = days.length - UNREADABLE_SHOWN;
    const unreadable = days.length ? h('p', { class: 'note hl-missing-line warn' }, icon('warn', 'ico--sm'),
      h('span', null, `The stored logs of ${days.slice(0, UNREADABLE_SHOWN).map((d) => formatDayKey(d, { weekday: false })).join('; ')}${more > 0 ? ` and ${formatNumber(more)} more ${more === 1 ? 'day' : 'days'}` : ''} (UTC) could not be read. Put ${days.length === 1 ? 'that day’s file' : 'those days’ files'} back from a backup.`)) : null;
    const lost = gone ? h('p', { class: 'note hl-missing-line warn' }, icon('warn', 'ico--sm'),
      h('span', null, `The car no longer has ${formatNumber(gone)} ${n ? 'of these' : `${gone === 1 ? 'log' : 'logs'} the server lost`} either: lost for good, shown as unknown time. Oldest ${when(ctx, m.gone_oldest_ms)}.`)) : null;
    if (!n) {
      // (before the server's first look nothing is known of them)
      const looked = m.scanned_ms != null;
      return h('div', { class: 'hl-missing', id: 'missing-logs' },
        head, kv([kvRow('Missing logs', gone ? 'None still asked for' : looked ? 'None' : h('span', { class: 'faint' }, 'Not known yet'), 'logs')]),
        lost,
        unreadable || lost || !looked ? unreadable : h('p', { class: 'note hl-missing-line' }, icon('check', 'ico--sm'), h('span', null, 'Every log the server recorded is here.')),
        h('p', { class: 'note' }, checked));
    }
    return h('div', { class: 'hl-missing', id: 'missing-logs' },
      head,
      kv([
        kvRow('Missing logs', h('span', { class: 'warn' }, `${formatNumber(n)} ${n === 1 ? 'log' : 'logs'}`), 'logs', { title: 'CAN logs (and the files that go with them) the server recorded but no longer has.' }),
        kvRow('Oldest', when(ctx, m.oldest_ms), 'clock'),
        kvRow('Found missing', when(ctx, m.found_ms), 'search'),
      ]),
      m.asked
        ? h('p', { class: 'note hl-missing-line' }, icon('upload', 'ico--sm'), h('span', null, `Asked the car to send them again${m.asked_ms != null ? ` (${when(ctx, m.asked_ms)})` : ''}. They come in by themselves.`))
        : h('p', { class: 'note hl-missing-line' }, icon('clock', 'ico--sm'), h('span', null, 'The car is asked to send them again the next time it connects.')),
      lost,
      unreadable,
      h('p', { class: 'note' }, checked));
  }

  // the Tesla API rows of this car: shown to admins (the status is admin only); others get a plain line
  function teslaBlock() {
    const inputs = car.sources || [];
    const hasApi = inputs.some((x) => x.kind === 'tesla_api');
    const head = h('h3', { class: 'hl-sub' }, 'Tesla API');
    if (!admin) return hasApi ? h('div', { class: 'hl-tesla' }, head, h('p', { class: 'note' }, `${car.name} also has data from the Tesla API. An admin sees what the server asks Tesla for it.`)) : null;
    const item = (teslaRows?.items || []).find((x) => x.car === cid);
    const rows = teslaCarStatus(ctx, teslaRows?.items, cid);
    if (!rows) return h('div', { class: 'hl-tesla' }, head, h('p', { class: 'note' }, hasApi ? 'No Tesla vehicle reads this car now; its older Tesla API data stays.' : 'Not read from the Tesla API. ', h('a', { class: 'link', href: `${state.buildUrl('settings-integrations')}#tesla` }, 'Tesla account')));
    return h('div', { class: 'hl-tesla' }, head, kv(rows),
      item?.last_error ? h('p', { class: 'note warn' }, lastErrorText(item.last_error)) : null,
      h('a', { class: 'link', href: teslaAccountHref(item.account) }, 'Open its Tesla account', icon('chev-r', 'ico--sm')));
  }

  /* ---------- gaps */
  const gapsTable = dataTable(ctx, {
    title: 'Gaps in the period', icon: 'timeline', path: `${base}/gaps`, params: ctx.params, cls: 'hl-gaps', ...longList('Gaps'), csvName: `gaps ${period.preset || ''}`, csv: { all: true },
    reuseRows: true, // reloads on every `rows` event (each second while a rebuild runs): unchanged rows stay as they are
    note: 'Times of 10 minutes or more with no usable data, newest first. A gap in which the odometer moved means a drive was not recorded. Open one on the timeline.',
    columns: [
      { key: 'start', label: 'From', render: (g) => h('a', { class: 'main', href: timelineAt(cid, g.start_ms, g.end_ms ?? ctx.api.now()), title: 'Open the timeline at this gap' }, when(ctx, g.start_ms)), csv: { label: 'From (UTC)', value: (g) => iso(g.start_ms) } },
      { key: 'dur', label: 'Lasted', num: true, render: (g) => (g.end_ms == null ? pill('Still open', { tone: 'warm' }) : formatDuration(g.end_ms - g.start_ms)), csv: { label: 'Lasted (minutes)', value: (g) => (g.end_ms == null ? '' : Math.round((g.end_ms - g.start_ms) / 600) / 100) } },
      { key: 'cause', label: 'Cause', cls: 'card-wide', render: (g) => { const c = GAP_CAUSES[g.cause] || [g.cause, '']; return h('span', { class: 'cell-text', title: c[1] }, h('span', null, c[0]), g.gap_reason && g.gap_reason !== g.cause ? h('span', { class: 'sub hl-cause' }, SPAN_REASONS[g.gap_reason] || g.gap_reason) : null, c[1] ? h('span', { class: 'sub hl-phone-only' }, c[1]) : null); }, csv: { label: 'Cause', value: (g) => [(GAP_CAUSES[g.cause] || [g.cause])[0], g.gap_reason ? SPAN_REASONS[g.gap_reason] || g.gap_reason : null].filter(Boolean).join(': ') } },
      { key: 'jump', label: 'Odometer moved', num: true, render: (g) => q(g.odometer_jump_km, 'distance', { why: 'not known' }), csv: column('Odometer moved', 'odometer_jump_km', 'distance') },
      { key: 'where', label: 'Where', render: (g) => h('span', { class: 'cell-text' }, g.from_place?.name || 'Unknown place', g.to_place && g.to_place.id !== g.from_place?.id ? h('span', { class: 'sub' }, `to ${g.to_place.name}`) : null), csv: { label: 'Where', value: (g) => g.from_place?.name || '' } },
      { key: 'source', label: 'Data from', render: (g) => srcMark(g, { short: true }) || DASH, csv: { label: 'Data from', value: (g) => srcText(g) } },
    ],
    empty: () => emptyState({ icon: 'check', title: 'No gaps of 10 minutes or more', text: 'Shorter times without data, if there are any, count under Unknown time above. Choose a longer period to look further back.' }),
  });

  /* ---------- totals */
  const totalsSlot = h('div');
  const countsSlot = h('div');
  const totalsPanel = panel({ title: 'What is recorded', icon: 'stats', cls: 'hl-totals', side: h('span', { class: 'faint' }, 'All time, not the period') }, totalsSlot);

  let totalsKey = null;
  async function loadTotals() {
    // (an input the car never had data from is not asked for)
    const has = (kind) => (car.sources || []).some((x) => x.kind === kind);
    const none = Promise.resolve(null);
    const [all, can, api, tm, upd, fi, local] = await Promise.all([
      ctx.api.get(`${base}/totals`, { source: 'all' }),
      ctx.api.get(`${base}/totals`, { source: 'smo' }),
      ctx.api.get(`${base}/totals`, { source: 'tesla_api' }),
      ctx.api.get(`${base}/totals`, { source: 'import' }),
      ctx.api.get(`${base}/updates`, { limit: 1 }).catch(() => null),
      has('teslafi_api') ? ctx.api.get(`${base}/totals`, { source: 'teslafi_api' }) : none,
      has('teslamate_local') ? ctx.api.get(`${base}/totals`, { source: 'teslamate_local' }) : none,
    ]);
    if (!ctx.alive()) return;
    // read again on every `rows` event: drawn again only when a figure changed
    const key = JSON.stringify([all, can, api, tm, upd?.summary || null, fi, local]);
    if (key === totalsKey) return;
    totalsKey = key;
    paintTotals(all, can, api, tm, upd?.summary || null, fi, local);
  }

  // by input: a row two live inputs saw counts under each, so the parts can add up to more than the whole
  // imported parts only for a car that has imported history at all
  let hasImport = false;
  function split(field, { all, can, api, tm, fi, local }, kind, noun = '') {
    const extra = [[api, 'Tesla API'], [fi, 'TeslaFi'], [local, 'local TeslaMate']].filter(([t]) => t?.[field]);
    const parts = [`${format(can[field] ?? 0, kind)} with SMO data`, ...extra.map(([t, name]) => `${format(t[field], kind)} with ${name} data`), hasImport ? `${format(tm[field] ?? 0, kind)} imported` : null].filter(Boolean);
    return `${parts.join(', ')}.${extra.length ? ' A row more than one live input saw counts under each.' : hasImport ? overlapText(can[field], tm[field], all[field], kind, noun) : ''}`;
  }

  let counts = null;
  let countsCols = null;
  function paintTotals(all, can, apiT, tm, sm, fi, local) {
    const t = { all, can, api: apiT, tm, fi, local };
    hasImport = ((tm?.drives || 0) + (tm?.charges || 0) + (tm?.updates || 0)) > 0;
    const vSrc = { teslamate: 'imported from TeslaMate', teslafi: 'imported from TeslaFi', teslamate_local: 'read live from local TeslaMate', teslafi_api: 'read live from TeslaFi',
      tesla_api: 'read from the Tesla API', owner: 'typed by the owner', build_match: 'same module builds as a named update' };
    if (totalsSlot.querySelector(':scope > .empty')) replace(totalsSlot); // (the words of a read that failed)
    morphChildren(totalsSlot, figures([
      metric('Logged distance', all.distance_km, 'distance', { size: 'lg', cover: 'dbinfo.stat.logged_distance', explain: `The sum of every recorded drive. ${split('distance_km', t, 'distance')}` }),
      metric('Odometer', all.odometer_last_km, 'odometer', { size: 'lg', cover: 'dbinfo.stat.odometer', why: 'The car has not sent it yet.',
        explain: all.odometer_last_ms != null ? `Last read ${when(ctx, all.odometer_last_ms)}. The car sends it while driving.` : null }),
      metric('Not logged', all.not_logged_km, 'distance', { why: 'Needs two odometer readings.',
        explain: 'Odometer change since the first reading minus the logged distance: driving nobody recorded.' }),
      metric('Drives', all.drives, 'count', { cover: 'dbinfo.stat.drive_count', explain: split('drives', t, 'count', 'drives') }),
      metric('Charges', all.charges, 'count', { cover: 'dbinfo.stat.charge_count', explain: split('charges', t, 'count', 'charges') }),
      metric('Software updates', all.updates, 'count', { cover: 'dbinfo.stat.update_count', explain: `${split('updates', t, 'count', 'updates')} The car’s own updates are seen by its update status and changed module builds.` }),
      metric('Software version', sm?.current_version ? h('a', { class: 'link', href: state.buildUrl('software', { car: cid }) }, sm.current_version) : null, null, {
        cover: 'dbinfo.stat.current_version',
        why: 'Not known yet.',
        explain: sm?.current_version
          ? `${vSrc[sm.current_version_source] ? `${vSrc[sm.current_version_source][0].toUpperCase()}${vSrc[sm.current_version_source].slice(1)}` : 'Known'}${sm.current_version_since_ms != null ? `, since ${when(ctx, sm.current_version_since_ms)}` : ''}.${sm.build_changed_since != null ? ' The software changed after that; the new version has no name yet.' : ''}`
          : 'The car does not send its version text. It is known once a live input (local TeslaMate, TeslaFi, the Tesla API) reports it, once imported, typed on the Software page, or matched by module builds. Never guessed.',
      }),
    ], 'hl-tot-figs'));

    const rows = [
      { kind: 'Drives', what: 'One row per drive', can: can.drives, api: apiT.drives, fi: fi?.drives, local: local?.drives, teslamate: tm.drives, total: all.drives },
      { kind: 'Charges', what: 'One row per charge', can: can.charges, api: apiT.charges, fi: fi?.charges, local: local?.charges, teslamate: tm.charges, total: all.charges },
      { kind: 'Software updates', what: 'One row per update', can: can.updates, api: apiT.updates, fi: fi?.updates, local: local?.updates, teslamate: tm.updates, total: all.updates },
    ];
    // the same columns as before: only the counts change, in the table already there
    const cols = JSON.stringify([hasImport, !!fi, !!local]);
    if (counts && countsCols === cols) { counts.setRows(rows); return; }
    countsCols = cols;
    counts = dataTable(ctx, {
      title: 'Rows kept', icon: 'book', rows, cls: 'hl-counts', csvName: 'rows kept', cover: 'dbinfo.table.row_counts',
      sort: { key: 'total', dir: 'desc' },
      note: `Exact counts, kept up to date as rows change (nothing is counted again on load). A row more than one live input saw counts in each one’s column${hasImport ? '; where imported and live history overlap, both are counted, and Shown is what the other pages list (one side)' : ''}.`,
      columns: [
        { key: 'kind', label: 'Kind', sort: true, cover: 'dbinfo.rows.table_name', value: (r) => r.kind, render: (r) => h('span', { class: 'cell-text' }, h('span', { class: 'main' }, r.kind), h('span', { class: 'sub' }, r.what)), csv: { label: 'Kind', value: (r) => r.kind } },
        { key: 'can', label: 'SMO', num: true, sort: true, render: (r) => formatNumber(r.can ?? 0) },
        { key: 'api', label: 'Tesla API', num: true, sort: true, render: (r) => formatNumber(r.api ?? 0) },
        fi ? { key: 'fi', label: 'TeslaFi', num: true, sort: true, render: (r) => formatNumber(r.fi ?? 0) } : null,
        local ? { key: 'local', label: 'Local TeslaMate', num: true, sort: true, render: (r) => formatNumber(r.local ?? 0) } : null,
        hasImport ? { key: 'teslamate', label: 'Imported', num: true, sort: true, render: (r) => formatNumber(r.teslamate ?? 0) } : null,
        { key: 'total', label: 'Shown', num: true, sort: true, cover: 'dbinfo.rows.row_count', render: (r) => h('b', null, formatNumber(r.total)) },
      ].filter(Boolean),
    });
    replace(countsSlot, counts.el);
  }

  /* ---------- storage of this car */
  const storageSlot = h('div', { class: 'hl-storage' });
  async function loadStorage() {
    const st = await ctx.api.get(`${base}/storage`, { limit: 1 });
    if (!ctx.alive()) return;
    const kt = kindsTable(ctx, st.kinds, st.total_bytes, { title: `What ${car.name}’s data takes`, csvName: 'storage by kind', coverIds: ['dbinfo.table.sizes'] });
    const labels = Object.fromEntries((st.kinds || []).map((k) => [k.kind, k.label]));
    const days = dataTable(ctx, {
      title: 'By day', icon: 'calendar', path: `${base}/storage`, params: {}, limit: 40, cls: 'hl-days', ...longList('Storage by day'), csvName: 'storage by day', csv: { all: true },
      note: 'Newest first, only days with data. Days are UTC days, as the files are kept.',
      columns: [
        { key: 'date', label: 'Day', render: (r) => h('a', { class: 'main', href: state.buildUrl('timeline', { car: cid, period: dayRange(r.date, r.date, 'UTC') }), title: 'Open this day (00:00 to 00:00 UTC) on the timeline' }, formatDayKey(r.date)), csv: { label: 'Day', value: (r) => r.date } },
        { key: 'series', label: 'What', render: (r) => labels[r.series] || r.series, csv: { label: 'What', value: (r) => labels[r.series] || r.series } },
        { key: 'source', label: 'Data from', render: (r) => srcMark(r, { short: true }) || DASH, csv: { label: 'Data from', value: (r) => srcText(r) } },
        { key: 'bytes', label: 'On disk', num: true, render: (r) => bytes(r.bytes), csv: { label: 'On disk (bytes)', value: (r) => r.bytes } },
      ],
      empty: () => emptyState({ icon: 'calendar', title: 'No stored days yet', text: 'A day shows here once a log for it has arrived.' }),
    });
    replace(storageSlot, kt.el, days.el);
    // the days list is part of the first render (the page does not grow under the reader after ready)
    await days.ready;
  }

  /* ---------- signals */
  const sigSearch = h('input', { class: 'input', type: 'search', placeholder: 'Signal, message or value', 'aria-label': 'Find a signal' });
  const sigInfo = h('span', { class: 'faint hl-sig-info' });
  let signals = [];
  let sigFailed = null; // what the table says when the signals could not be read (never "no signals")
  let chosen = []; // the signals on the chart below, in the order they were chosen
  // the signals: a box five rows high that scrolls inside itself under a header that stays (the owner's: a long list
  // need not take a big part of the page), with only the rows in view drawn (shared/vlist.js). The rows all have one
  // height, and pressing Plot marks its button in place: nothing in the box is drawn again or moves.
  let shown = [];
  const sigCols = [
    { key: 'name', label: 'Signal', sort: true, cover: 'nr.dash.state-table.parameter', value: (s) => s.comment || s.series,
      render: (s) => h('span', { class: 'cell-text' }, h('span', { class: 'main' }, s.comment || s.series), h('span', { class: 'sub mono' }, s.series)),
      csv: { label: 'Signal', value: (s) => s.series } },
    // (beside the name: on a phone the table is wider than the screen, and the value is what it is read for)
    { key: 'value', label: 'Value', num: true, sort: true, cover: 'nr.dash.state-table.value', firstDir: 'desc',
      value: (s) => (s.available === false ? null : s.value_name ? s.value_name : s.value == null ? null : (signalKind(s) ? convert(s.value, signalKind(s)) : s.value)),
      render: (s) => h('span', { class: 'cell-text' }, h('span', { class: 'hl-sig-val' }, signalText(s)), s.available === false ? h('span', { class: 'sub' }, s.value_name ? `sent as ${s.value_name}` : 'the car sent no reading') : s.value_name ? h('span', { class: 'sub' }, `code ${s.value}`) : null),
      csv: { label: 'Value (shown)', value: (s) => signalText(s) } },
    { key: 'message', label: 'Message', sort: true, value: (s) => `${s.bus} ${s.message_id}`,
      render: (s) => h('span', { class: 'cell-text' }, h('span', { class: 'mono' }, s.message_id), h('span', { class: 'sub' }, s.bus === 'chassis' ? 'Chassis bus' : s.bus === 'vehicle' ? 'Vehicle bus' : s.bus)),
      csv: { label: 'Message', value: (s) => `${s.bus} ${s.message_id}` } },
    { key: 'raw', label: 'As sent', num: true, title: 'The value in the unit the car sends', render: (s) => h('span', { class: 'faint' }, s.value == null ? DASH : formatNumber(s.value, { maximumFractionDigits: 6 })),
      csv: { label: 'Value (as sent)', value: (s) => s.value } },
    { key: 'unit', label: 'Unit', csv: { label: 'Unit (as sent)', value: (s) => s.unit || '' }, render: (s) => h('span', { class: 'faint' }, s.unit || (s.value_name && s.available !== false ? 'named values' : DASH)) },
    { key: 'at', label: 'Read', num: true, sort: true, value: (s) => s.at_ms, render: (s) => (s.at_ms != null ? agoEl(s.at_ms, tz) : DASH), csv: { label: 'Read (UTC)', value: (s) => iso(s.at_ms) } },
    { key: 'plot', label: '', csv: false,
      render: (s) => h('button', { class: ['btn', 'btn--sm', chosen.includes(s.series) ? 'btn--primary' : 'btn--ghost'], type: 'button', dataset: { plot: s.series }, onclick: () => plot(s), 'aria-pressed': chosen.includes(s.series) ? 'true' : 'false', title: chosen.includes(s.series) ? 'Take this signal off the chart' : 'Show this signal on the chart below, over time' }, icon('stats', 'ico--sm'), 'Plot') },
  ];
  const sortedSignals = (sort) => {
    const col = sort && sigCols.find((c) => c.key === sort.key);
    if (!col) return shown;
    const val = col.value || ((r) => r[col.key]);
    const k = sort.dir === 'asc' ? 1 : -1;
    return [...shown].sort((a, b) => {
      const x = val(a), y = val(b);
      if (x == null && y == null) return 0;
      if (x == null) return 1;
      if (y == null) return -1;
      return (typeof x === 'string' || typeof y === 'string' ? String(x).localeCompare(String(y), undefined, { numeric: true }) : x - y) * k;
    });
  };
  let sigOrder = { key: 'name', dir: 'asc' };
  const sigCsv = csvButton({ onClick: () => downloadCsv(csvFilename(car.name, 'signals'), sortedSignals(sigOrder), sigCols.filter((c) => c.csv).map((c) => c.csv)) });
  const sigTable = windowTable(ctx, {
    title: 'Signals from the newest log', icon: 'signals', cls: 'hl-signals', rows: 5, boxLabel: 'Signals', cover: ['nr.dash.state-table', 'nr.dash.state-table.sort-scroll'],
    side: h('label', { class: 'field field--search' }, icon('search', 'ico--sm'), sigSearch),
    sort: { key: 'name', dir: 'asc' },
    note: 'Every signal decoded from the newest log, with its name, unit and value names. Sort by any heading (numbers sort as numbers); the list scrolls inside. Plot signals to see them over time, on one timeline you can drag and zoom.',
    columns: sigCols,
    load: ({ sort, offset = 0, limit = 50 }) => {
      sigOrder = sort || sigOrder;
      const rows = sortedSignals(sort);
      return { items: rows.slice(offset, offset + limit), offset, total: rows.length, next: null };
    },
    empty: () => sigFailed || emptyState({ icon: 'search', title: signals.length ? 'No signal matches' : 'No signals yet',
      text: signals.length ? `Nothing holds “${sigSearch.value}”. Clear the search to see all ${signals.length}.` : 'Signals show once the first log of this car has been decoded.' }),
  });

  const sigCount = sigTable.el.querySelector('.tbl-count');
  replace(sigTable.el.querySelector('.tbl-csv'), sigCsv); // (at the end of the bar, as on every table)

  function filterSignals() {
    const words = sigSearch.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    shown = !words.length ? signals : signals.filter((s) => {
      const hay = [s.series, s.comment, s.message_id, s.bus, s.unit, s.value_name, signalText(s)].filter(Boolean).join(' ').toLowerCase();
      return words.every((w) => hay.includes(w));
    });
    replace(sigInfo, sigFailed ? null : words.length ? `${shown.length} of ${signals.length}` : `${signals.length} signals`);
    sigCsv.disabled = !!sigFailed;
    // (a count of rows nobody could read would be a false 0)
    return sigTable.setParams({}).then(() => { if (sigFailed) sigCount.textContent = ''; });
  }
  // the chosen signal's Plot button, marked in place (the rows are not drawn again)
  function markChosen() {
    for (const b of sigTable.el.querySelectorAll('button[data-plot]')) {
      const on = chosen.includes(b.dataset.plot);
      b.classList.toggle('btn--primary', on);
      b.classList.toggle('btn--ghost', !on);
      b.setAttribute('aria-pressed', on ? 'true' : 'false');
    }
  }
  let sigTimer = null;
  ctx.on(sigSearch, 'input', () => { clearTimeout(sigTimer); sigTimer = setTimeout(() => ctx.alive() && filterSignals(), 150); });
  ctx.onCleanup(() => clearTimeout(sigTimer));

  async function loadSignals() {
    const read = await allSignals(ctx, base);
    if (!ctx.alive()) return;
    signals = read;
    sigFailed = null;
    await filterSignals();
  }

  // the chosen signals on one timeline (core/scrub.js): drag to move, wheel or pinch to zoom, named ones as bands
  const plotEmpty = emptyState({ icon: 'stats', title: 'Choose a signal to plot', text: 'Press Plot on a signal. It is drawn over time, in your units, with gaps where nothing is known; press Plot on more signals to compare them.' });
  const plotChips = h('div', { class: 'scrub-chips', role: 'list', 'aria-label': 'Signals on the chart' });
  const plotOpen = h('a', { class: 'btn btn--sm btn--ghost', href: '#' }, icon('timeline', 'ico--sm'), 'Open in Signals over time');
  const plotCsv = csvButton({ href: '#', filename: 'signals.csv' });
  const plotBox = h('div', { class: 'hl-scrub' });
  const plotBody = h('div', { class: 'hl-plot-body', hidden: true }, h('div', { class: 'hl-plot-bar' }, plotChips, h('div', { class: 'row' }, plotOpen, plotCsv)), plotBox,
    h('p', { class: 'note' }, 'Each line is the mean of a stretch with its lowest and highest values shaded; the line breaks where nothing is known. Drag to move, scroll or pinch to zoom.'));
  const plotSlot = h('div', { class: 'hl-plot' }, plotEmpty, plotBody);
  const plotPanel = panel({ title: 'Signals over time', icon: 'stats', cls: 'hl-plot-panel', side: sigInfo }, plotSlot);
  let scrub = null, scrubStarting = null, plotLanes = [], firstView = null;

  const lanesOf = () => chosen.map((n, i) => { const row = signals.find((x) => x.series === n); return row ? signalLane(row, i) : unknownSignalLane(n, i); });
  const openLink = () => {
    const v = scrub ? scrub.getView() : null;
    if (v && chosen.length) plotCsv.href = ctx.api.csvUrl(`${base}/signals`, { series: chosen.join(','), from_ms: Math.round(v[0]), to_ms: Math.round(v[1]), max_points: 20000 });
    plotOpen.href = state.buildUrl('signals-chart', { car: cid, query: { series: chosen.join(','), start: v ? Math.round(v[0]) : null, end: v ? Math.round(v[1]) : null } });
  };
  function paintPlotChips() {
    replace(plotChips, ...plotLanes.map((l) => h('span', { class: 'scrub-chip', role: 'listitem' },
      l.type === 'bands' ? h('span', { class: 'scrub-swatch scrub-swatch--bands', 'aria-hidden': 'true' }) : h('i', { class: 'scrub-swatch', style: { '--c': `var(${l.color})` }, 'aria-hidden': 'true' }),
      h('span', { class: 'scrub-chip-name' }, l.label),
      h('button', { class: 'scrub-chip-x', type: 'button', title: `Take ${l.label} off the chart`, 'aria-label': `Take ${l.label} off the chart`, onclick: () => plot(signals.find((x) => x.series === l.id) || { series: l.id }) }, icon('x', 'ico--sm')))));
  }
  async function startScrub() {
    // the chart goes as far back as the period (all time: the first stored value) and shows its last days first
    const now = ctx.api.now();
    const to = ctx.params?.to_ms ?? now;
    const from = ctx.params?.from_ms ?? (await dataBounds(ctx, base, now))[0];
    if (!ctx.alive()) return null;
    const bounds = [Math.min(from, to - HOUR), to];
    const span = Math.min(bounds[1] - bounds[0], 3 * 24 * HOUR);
    return mountScrub(plotBox, ctx, {
      tz, bounds, view: firstView || [bounds[1] - span, bounds[1]], lanes: plotLanes, label: `${car.name}: the chosen signals over time`,
      load: laneLoader(ctx, base, () => plotLanes),
      onView: () => openLink(),
    });
  }

  async function plot(s) {
    const name = s.series;
    chosen = chosen.includes(name) ? chosen.filter((n) => n !== name) : [...chosen, name].slice(-MAX_LANES);
    markChosen();
    plotLanes = lanesOf();
    paintPlotChips();
    plotEmpty.style.display = chosen.length ? 'none' : '';
    plotBody.hidden = !chosen.length;
    if (scrub) { scrub.setLanes(plotLanes); openLink(); return; }
    if (!chosen.length) return;
    scrubStarting ??= startScrub();
    const made = await scrubStarting;
    if (!ctx.alive() || !made) return;
    scrub = made;
    scrub.setLanes(plotLanes); // what was chosen while it started
    openLink();
  }

  /* ---------- page */
  replace(ctx.view, root);
  const connCard = overviewCard(ctx, admin);
  root.append(...[head, healthTabs(ctx, state.buildUrl('health', { car: cid }))].filter(Boolean), connCard.el, healthPanel, gapsTable.el,
    h('div', { class: 'hl-two' }, totalsPanel, countsSlot),
    storageSlot, sigTable.el, plotPanel);

  async function reloadAll(say) {
    reloadBtn.disabled = true;
    try {
      ctx.movePeriod();
      await Promise.all([refreshHealth(), gapsTable.reload(ctx.params), loadTotals(), loadStorage(), loadSignals()]);
      readAt = ctx.api.now(); paintReadAt();
      if (say && ctx.alive()) flash('Read again.', { kind: 'info' });
    } catch (e) {
      if (ctx.alive()) flash(errorWords(e).text, { kind: 'error' });
    } finally { reloadBtn.disabled = false; }
  }

  // built again for another day: the signals put on the chart come along, and its view unless it stood at the newest end
  ctx.onDay(() => {
    const v = scrub?.getView();
    keptPlot = chosen.length ? { car: cid, at: performance.now(), chosen: [...chosen], view: v && v[1] < (ctx.params.to_ms ?? Infinity) - MIN_FROM_END_MS ? v : null } : null;
  });

  // the car's rows changed (a burst of them, once it has passed): its gaps and totals, read again in place
  onRows(ctx.api, { car: cid, waitMs: 1000, run: () => {
    if (!ctx.alive()) return;
    ctx.movePeriod();
    gapsTable.reload(ctx.params);
    loadTotals().catch(() => {});
  } });

  let firstHealth = null;
  const healthReady = new Promise((res, rej) => { firstHealth = { res, rej }; });
  healthLive = follow(ctx.api, {
    type: 'health', match: carOf(cid), pick: (d) => d.health, load: readHealth,
    // (an event before the first read is in is not drawn: its period figures are the last 30 days', not the page's. One
    // that came in while a read was under way is the newer word on everything but those figures)
    onValue: (v, how) => { if (!ctx.alive() || (how === 'event' && !lastHl)) return; onHealth(v, how); firstHealth.res(); },
    overtaken: (read, ev) => ({ ...ev, ...Object.fromEntries(PERIOD_KEYS.map((k) => [k, read[k]])) }),
    onError: (e) => firstHealth.rej(e),
    pollMs: (hl) => (hl?.rebuild_pending ? 3000 : FALLBACK_POLL_MS),
  });

  try {
    // the page is about the car's health; a side read that fails says so in its own place
    await Promise.all([healthReady, gapsTable.ready, connCard.load(), full?.ready,
      readPart(ctx, loadTotals, (el) => replace(totalsSlot, el)),
      readPart(ctx, loadStorage, (el) => replace(storageSlot, panel({ title: `What ${car.name}’s data takes`, icon: 'server' }, el))),
      readPart(ctx, loadSignals, (el) => { sigFailed = el; filterSignals(); })]);
  } catch (e) {
    if (ctx.alive()) ctx.fail(e);
    return;
  }
  if (!ctx.alive()) return;
  const kept = keptPlot;
  keptPlot = null;
  if (kept?.car === cid && performance.now() - kept.at < 60_000) {
    firstView = kept.view;
    try { await Promise.all(kept.chosen.map((n) => plot(signals.find((x) => x.series === n) || { series: n }))); } catch { /* the chart can be put together again by hand */ }
    if (!ctx.alive()) return;
  }
  ctx.ready();
}

/* ================================================================== system */

async function mountSystem(ctx) {
  const admin = isAdmin();
  const tz = ctx.tz;
  let readAt = ctx.api.now();
  const readAtEl = h('span');
  const paintReadAt = () => replace(readAtEl, `read ${formatDateTime(readAt, tz, { now: ctx.api.now(), seconds: true })}`);
  paintReadAt();

  const reloadBtn = reloadButton(() => reloadAll(true), 'dbinfo.control.refresh');
  const head = pageHead({
    eyebrow: 'Sentry Mate', title: 'Server and storage', cls: 'hl-head',
    sub: ['Whole server', readAtEl],
    purpose: 'How much room the data takes and how fast it grows, how the server itself is doing, and every car’s data status in one list. Each car’s own page shows its gaps, totals and signals.',
    actions: [reloadBtn],
  });
  const root = h('div', { class: 'hl-page hl-system' });

  const forbidden = (what, holds, coverId = null) => {
    const el = emptyState({ icon: 'lock', title: 'For admins only', text: `${what} (${holds}) is shown to admins. Your account sees the cars below.` });
    return coverId ? cover(el, coverId) : el;
  };
  const storageLocked = () => forbidden('Server storage', 'total size, free space, growth', 'dbinfo.stat.total_size');
  const serverLocked = () => forbidden('Server health', 'uptime, versions, memory and timings');

  /* ---------- storage */
  const storeSlot = h('div', { class: 'hl-sys-store' });
  const storePanel = panel({ title: 'Storage', icon: 'server', cls: 'hl-store', cover: ['dbinfo.section.database'] }, storeSlot);
  // the figures follow `storage` events, changed in place; the table by kind and the growth chart are drawn
  // again only when their rows changed (live events, the storage read again every 30 s only while the stream is down)
  let storeSig = null;
  let figsEl = null;
  let storeKinds = null;
  let storeLive = null;
  function loadStorage() {
    if (!admin) { replace(storeSlot, storageLocked()); return Promise.resolve(); }
    if (storeLive) return storeLive.refresh();
    return new Promise((res, rej) => {
      let first = true;
      const done = (f) => { if (first) { first = false; f(); } };
      storeLive = follow(ctx.api, {
        type: 'storage', load: () => ctx.api.get('system/storage'), pollMs: 30000,
        onValue: (st) => { if (!ctx.alive() || !st) return; paintStore(st).then(() => done(res), (e) => done(() => rej(e))); },
        onError: (e) => {
          if (e.status === 403) { replace(storeSlot, storageLocked()); done(res); return; }
          done(() => rej(e));
        },
      });
    });
  }
  async function paintStore(st) {
    const growth = st.growth || [];
    const perDay = st.growth_per_day_bytes ?? (growth.length ? growth.reduce((a, g) => a + g.bytes, 0) / growth.length : null);
    const used = st.total_bytes;
    const disk = used != null && st.free_bytes != null ? used + st.free_bytes : null;
    const figs = figures([
      metric('Data takes', bytes(used), null, { size: 'lg', cover: 'dbinfo.stat.total_size', explain: 'Every car’s data, imported history and offline maps together, by the size of the files. Settings: Server and access counts the whole disk blocks they take, which is more.' }),
      metric('Free on the disk', st.free_bytes != null ? bytes(st.free_bytes) : null, null, { size: 'lg', why: 'Not known.',
        explain: disk ? `Sentry Mate’s data takes ${format((used / disk) * 100, 'percent', { digits: 1 })} of the ${bytes(disk)} it could have.` : null }),
      metric('Grows by', perDay != null ? `${bytes(perDay)} a day` : null, null, { size: 'lg', why: 'Needs a few days of history.', explain: perDay != null ? 'The mean of the last full days (at most 30), those without new data included.' : null }),
      metric('Full in', st.full_in_days == null ? null : st.full_in_days > 3650 ? 'Over 10 years' : `${formatNumber(st.full_in_days)} ${st.full_in_days === 1 ? 'day' : 'days'}`, null, { size: 'lg', why: 'Not growing, or not known.',
        explain: st.full_in_days != null ? (st.full_in_days > 3650 ? 'At this rate: nothing to do.' : st.full_in_days < 60 ? 'Soon. Free space on the disk or move the data to a bigger one.' : 'Free space divided by the mean growth.') : null }),
    ], 'hl-tot-figs');
    // the same kinds and days: the figures and the sizes change in place, the chart stays
    const sig = JSON.stringify([(st.kinds || []).map((k) => k.kind), growth]);
    if (figsEl && sig === storeSig) { figsEl = morph(figsEl, figs); storeKinds?.update(st.kinds, st.total_bytes); return; }
    storeSig = sig;
    figsEl = figs;
    const kt = storeKinds = kindsTable(ctx, st.kinds, st.total_bytes, { title: 'By kind', csvName: 'server storage by kind', coverIds: ['dbinfo.table.sizes'] });
    const chartBox = h('div', { class: 'chart hl-growth' });
    const dayHint = document.documentElement.dataset.phone ? 'Slide a finger along the chart for a day.' : 'Point at a day.';
    const readout = h('span', { class: 'val' }, dayHint);
    const growthCsv = csvButton({ onClick: () => downloadCsv(csvFilename('sentry-mate', 'storage growth'), growth, [column('Day', 'date'), column('Added (bytes)', 'bytes')]) });
    replace(storeSlot,
      figs,
      h('div', { class: 'hl-store-cols' },
        kt.el,
        h('section', { class: 'panel panel-pad hl-growth-panel', 'aria-label': 'Added per day' },
          h('div', { class: 'hl-plot-bar' }, h('h2', { class: 'panel-title' }, icon('calendar'), 'Added per day'), growthCsv),
          h('div', { class: 'chart-label' }, h('span', { class: 'chart-unit' }, 'MB per day'), readout),
          growth.length ? chartBox : emptyState({ icon: 'calendar', title: 'No full day yet', text: 'Growth shows after the first full day.' }),
          h('p', { class: 'note' }, 'Bytes added on each of the last full days (UTC days), for all cars together.'))));
    if (growth.length) {
      const t = growth.map((g) => Date.parse(`${g.date}T12:00:00Z`));
      const mb = growth.map((g) => g.bytes / 1e6);
      await barChart(chartBox, ctx, { t_ms: t, values: mb, color: '--live', tz: 'UTC', scale: true, label: 'Data added per day in megabytes, for all cars together, as bars',
        onCursor: (i) => replace(readout, i == null ? dayHint : h('b', null, `${formatDayKey(growth[i].date)}: ${bytes(growth[i].bytes)}`)) });
    }
  }

  /* ---------- server health */
  const srvSlot = h('div', { class: 'hl-srv' });
  const srvPanel = panel({ title: 'Server health', icon: 'pulse', cls: 'hl-srv-panel' }, srvSlot);
  async function loadServer() {
    if (!admin) { replace(srvSlot, serverLocked(), clockNote(), healthAddr()); return; }
    let sh, geo;
    try {
      [sh, geo] = await Promise.all([ctx.api.get('system/health'), ctx.api.get('geocode/status').catch(() => null)]);
    } catch (e) {
      if (e.status === 403) { replace(srvSlot, serverLocked(), clockNote(), healthAddr()); return; }
      throw e;
    }
    if (!ctx.alive()) return;
    // the names of the cars the engine's work shows (none for an account that does not see every car: its `engine`
    // is null, so no other car is ever named here): only those of the held cars and the work listed, and the busy one
    const names = new Map();
    const eng = sh.engine?.holds ? sh.engine : null;
    const named = new Set([...(eng?.holds.cars || []).slice(0, WORK_SHOWN).map((x) => x.car),
      ...(eng?.holds.working || []).slice(0, WORK_SHOWN).map((x) => x.car), eng?.live?.busy?.car].filter(Boolean));
    await Promise.all([...named].map((id) => ctx.api.get(`cars/${enc(id)}`).then((c) => { if (c?.name) names.set(id, c.name); }, () => {})));
    if (!ctx.alive()) return;
    const v = sh.versions || {};
    const mem = sh.ingest?.memory || {};
    const memPct = mem.limit_bytes ? (mem.used_bytes / mem.limit_bytes) * 100 : null;
    const db = sh.db;
    const cachePct = db?.cache_limit_bytes ? (db.cache_bytes / db.cache_limit_bytes) * 100 : null;
    const ms = (x) => (x == null ? DASH : `${formatNumber(x, { maximumFractionDigits: x < 10 ? 1 : 0 })} ms`);
    const t = sh.timings_ms || {};
    replace(srvSlot,
      h('div', { class: 'hl-srv-cols' },
        h('div', null,
          h('h3', { class: 'hl-sub' }, 'Running'),
          kv([
            kvRow('Up for', sh.uptime_ms != null ? formatDuration(sh.uptime_ms) : DASH, 'clock'),
            kvRow('Server version', h('span', { class: 'mono' }, v.server || DASH), 'chip'),
            kvRow('API version', h('span', { class: 'mono' }, v.api ?? DASH), 'chip'),
            kvRow('Storage format', h('span', { class: 'mono' }, v.db_format ?? DASH), 'server', { title: 'Raised when the way data is kept changes; older data is converted at start.' }),
            kvRow('Timeline rules', h('span', { class: 'mono' }, v.timeline_rules ?? DASH), 'timeline', { title: 'When the rules change, drives and states are rebuilt from the logs.' }),
            kvRow('Import mapping', h('span', { class: 'mono' }, v.import_mapping ?? DASH), 'upload'),
            kvRow('Last housekeeping', sh.housekeeping_last_ms != null ? agoEl(sh.housekeeping_last_ms, tz) : 'not yet', 'reset', { title: 'Checks, compaction and the daily storage figure.' }),
          ]),
          // (null for an account that does not see every car: the block counts every car the input reads)
          sh.tesla === null ? null : h('h3', { class: 'hl-sub hl-sub-next' }, 'Tesla API'),
          sh.tesla === null ? null : kv([
            kvRow('Accounts', sh.tesla?.accounts ? h('a', { class: 'link', href: `${state.buildUrl('settings-integrations')}#tesla` }, `${formatNumber(sh.tesla.accounts)} reading ${formatNumber(sh.tesla.cars ?? 0)} ${sh.tesla.cars === 1 ? 'car' : 'cars'}`)
              : h('span', { class: 'faint' }, 'None: no connection to Tesla is made'), 'car'),
            kvRow('Requests today', formatNumber(sh.tesla?.requests_today ?? 0), 'pulse', { title: 'Since midnight UTC, for information: there is no cap on this side.' }),
            kvRow('Last error', sh.tesla?.last_error ? h('span', { class: 'warn' }, lastErrorText(sh.tesla.last_error), sh.tesla.last_error.at_ms ? h('span', { class: 'faint' }, ' · ', agoEl(sh.tesla.last_error.at_ms, tz)) : null) : h('span', { class: 'faint' }, 'none'), 'warn'),
          ])),
        h('div', null,
          h('h3', { class: 'hl-sub' }, 'Memory and caches'),
          h('div', { class: 'hl-mem' },
            h('div', { class: 'hl-mem-row' }, h('span', null, 'Upload memory'), h('span', null, `${bytes(mem.used_bytes)} of ${bytes(mem.limit_bytes)}`)),
            h('span', { class: ['bar', memPct > 85 ? 'bar--warm' : null], vars: { '--w': `${Math.min(100, memPct || 0)}%` } }, h('i')),
            h('p', { class: 'explain' }, 'Logs waiting in memory before they are written; full means new uploads wait a moment.')),
          // the days of the cars' values kept in memory, and what sets their limit (of every car: not for an
          // account that does not see every car)
          cachePct == null ? null : h('div', { class: 'hl-mem hl-cache' },
            h('div', { class: 'hl-mem-row' }, h('span', null, 'Day cache'), h('span', null, `${bytes(db.cache_bytes)} of ${bytes(db.cache_limit_bytes)}`)),
            h('span', { class: ['bar', cachePct > 95 ? 'bar--warm' : null], vars: { '--w': `${Math.min(100, cachePct)}%` } }, h('i')),
            h('p', { class: 'explain' }, cacheText(db))),
          kv([
            // (the open stores and the cars kept in memory count every car: null for an account that does not see
            // every car, and then not shown, never as 0)
            sh.db == null ? null : kvRow('Cars open', `${formatNumber(sh.db.open_cars ?? 0)} of ${formatNumber(sh.db.cars ?? 0)}`, 'car', { title: 'Car stores kept open for quick answers.' }),
            sh.db == null ? null : kvRow('Open stores take', bytes(sh.db.open_bytes), 'server'),
            sh.ingest?.cached_cars == null ? null : kvRow('Cars kept in memory', formatNumber(sh.ingest.cached_cars), 'car'),
            db?.fleet_commits == null ? null : kvRow('Car list saves', `${formatNumber(db.fleet_commits)} in ${formatNumber(db.fleet_syncs ?? 0)} ${db.fleet_syncs === 1 ? 'write' : 'writes'}`, 'server',
              { title: 'Changes to the cars’ records and summaries since the server started, and the writes to disk that carried them.' }),
            db?.fleet_commits == null || !db.fleet_syncs ? null : kvRow('Saves per write', `${formatNumber(db.fleet_commits / db.fleet_syncs, { maximumFractionDigits: 1 })} on average, ${formatNumber(db.fleet_max_batch ?? 0)} at most`, 'stats',
              { title: 'Saves made while one write runs go together in the next, so many saves per write means they were grouped under load.' }),
            kvRow('Address look-ups', [geo ? `${geo.mode === 'online' ? 'Online' : 'Offline'}, ${formatNumber(geo.cache_size ?? 0)} cached` : (sh.geocoder ? `${sh.geocoder.mode}, ${formatNumber(sh.geocoder.cache_size ?? 0)} cached` : DASH),
              // the hit rate is the row's title on a desktop; a phone has no hover, so it is written out there
              sh.geocoder?.hits_pct != null ? h('span', { class: 'hl-phone-only' }, ` · ${formatNumber(sh.geocoder.hits_pct, { maximumFractionDigits: 1 })}% from the cache`) : null], 'globe',
              { title: sh.geocoder?.hits_pct != null ? `${formatNumber(sh.geocoder.hits_pct, { maximumFractionDigits: 1 })}% answered from the cache` : null }),
          ]),
          mallocBlock(sh.malloc)),
        h('div', null,
          h('h3', { class: 'hl-sub' }, 'How fast'),
          kv([
            kvRow('Read one log', ms(t.decode_per_log), 'logs', { title: 'Decoding one uploaded log, on average.' }),
            kvRow('Rebuild a window', ms(t.rebuild_per_window), 'reset'),
            kvRow('Typical answer', ms(t.api_p50), 'gauge', { title: 'Half of the API answers are faster than this.' }),
            kvRow('Slow answer', ms(t.api_p95), 'gauge', { title: '95 of 100 API answers are faster than this.' }),
            kvRow('This reading took', ms(sh.read_ms), 'clock'),
          ]),
          workBlock(eng, names))),
      clockNote(), healthAddr());
  }
  // the day cache's line: how many days it keeps, and what sets its limit
  function cacheText(db) {
    const from = CACHE_FROM[db.cache_limit_from] || 'the memory free now';
    const cap = db.cache_cap_bytes != null ? bytes(db.cache_cap_bytes) : null;
    // unknown: the size it fell back to, then why; no cap (the server says unknown only when the cap is at least that
    // size, and a smaller cap is "cap"), so the cap never bounds it
    const limit = db.cache_limit_from === 'cap' ? `${from} of ${cap}`
      : db.cache_limit_from === 'unknown' ? `${db.cache_limit_bytes != null ? `a fixed ${bytes(db.cache_limit_bytes)}` : from}, as the server can’t read how much memory is free`
        : `${from}${cap ? `, at most ${cap}` : ''}`;
    return `${formatNumber(db.cache_entries ?? 0)} ${db.cache_entries === 1 ? 'day' : 'days'} of the cars’ values kept in memory, so charts open fast. Its limit is ${limit}.`;
  }
  // the memory the server holds and uses (the C allocator's figures): null for an account that does not see every
  // car (left out), and every figure null on a build whose allocator does not give them
  function mallocBlock(m) {
    if (m == null) return null;
    const head = h('h3', { class: 'hl-sub hl-sub-next' }, 'Server memory');
    if (m.allocator !== 'glibc' || m.held_bytes == null) {
      return [head, kv([kvRow('Memory figures', h('span', { class: 'faint' }, 'Not available on this build'), 'chip',
        { title: 'This build of the server has no way to read them (the published image’s, for one).' })])];
    }
    return [head, kv([
      m.in_use_bytes == null ? null : kvRow('In use', bytes(m.in_use_bytes), 'chip', { title: 'What the server has allocated now.' }),
      kvRow('Held from the system', bytes(m.held_bytes), 'server', { title: 'Address space the server’s allocator took from the system, not RAM: it stays the same when freed memory is given back. The RAM it takes is In RAM.' }),
      m.free_bytes == null ? null : kvRow('Freed, kept for reuse', bytes(m.free_bytes), 'server', { title: 'Address space the allocator freed and keeps for reuse, not RAM: it stays the same when freed memory is given back.' }),
      m.resident_bytes == null ? null : kvRow('In RAM', bytes(m.resident_bytes), 'chip', { title: 'The RAM the server’s own memory takes now, freed memory not yet given back included.' }),
      kvRow('Given back', m.last_trim_ms != null ? h('span', null, bytes(m.last_trim_released_bytes), ' · ', agoEl(m.last_trim_ms, tz)) : h('span', { class: 'faint' }, 'not yet'), 'reset',
        { title: `Freed memory still in RAM is given back to the system once there is over 256 MB of it and more than twice what is in use: ${formatNumber(m.trims ?? 0)} ${m.trims === 1 ? 'time' : 'times'} since the server started.` }),
    ]),
    // held and freed count address space, and giving memory back does not lower them: say so where it is read (Freed
    // only where its row is shown)
    h('p', { class: 'setting-note hl-mem-note' }, m.free_bytes == null
      ? 'Held is address space the allocator took, not RAM: it stays the same when memory is given back.'
      : 'Held and Freed are address space the allocator took and freed, not RAM: they stay the same when memory is given back.',
    m.resident_bytes == null ? null : ' In RAM is the RAM the server’s own memory takes, freed memory not yet given back included.')];
  }
  // what holds each car's store now and the work running, the first WORK_SHOWN of each (of every car: null for an
  // account that does not see every car, and then left out)
  function workBlock(e, names) {
    if (!e) return null;
    const now = ctx.api.now();
    const name = (id) => names.get(id) || id;
    const lasted = (since) => formatDuration(Math.max(0, now - since));
    const upFirst = (s) => (s ? `${s[0].toUpperCase()}${s.slice(1)}` : s);
    const cars = e.holds.cars || [];
    const working = e.holds.working || [];
    const live = e.live;
    const none = () => h('span', { class: 'faint' }, 'none'); // (one each: an element stands in one place only)
    const liveText = !live ? null : [live.busy ? `Busy with ${name(live.busy.car)}: ${live.busy.stage === 'send' ? 'sending' : 'merging'} for ${lasted(live.busy.since_ms)}` : 'Keeping up',
      live.waiting ? ` · ${formatNumber(live.waiting)} waiting` : ''].join('');
    const items = [
      ...cars.slice(0, WORK_SHOWN).map((c) => h('li', null, h('b', null, name(c.car)), `: held by ${c.what}`, h('span', { class: 'faint' }, ` · ${lasted(c.since_ms)}`),
        c.live_waiting ? h('span', { class: 'warn' }, ' · its live values wait') : null)),
      // work the server names no car for (`car` null: a log being decoded, the places' prices) says only what it is
      ...working.slice(0, WORK_SHOWN).map((w) => h('li', null, w.car ? [h('b', null, name(w.car)), `: ${w.what}`] : upFirst(w.what), h('span', { class: 'faint' }, ` · running ${lasted(w.since_ms)}`))),
    ];
    return [h('h3', { class: 'hl-sub hl-sub-next' }, 'Work now'),
      kv([
        kvRow('Cars held', cars.length ? formatNumber(cars.length) : none(), 'lock', { title: 'Cars whose stored data a piece of work holds now. While it does, the car’s live values can wait.' }),
        kvRow('Work running', working.length ? formatNumber(working.length) : none(), 'pulse'),
        liveText ? kvRow('Live values', liveText, 'gauge', { title: 'The quick path that sends each car’s newest values to the pages.' }) : null,
      ]),
      items.length ? h('ul', { class: 'hl-holds' }, items) : null];
  }
  function clockNote() {
    return h('p', { class: 'note hl-clock', cover: 'faq.docker-timestamps' }, icon('clock', 'ico--sm'), ' ',
      `Server clock: ${new Date(ctx.api.now()).toISOString().replace('T', ' ').slice(0, 19)} UTC. Times are stored in UTC; every page shows them in ${zoneOwner()} (this page: ${tz.replace(/_/g, ' ')}). The container’s log lines are in UTC unless its TZ variable says otherwise.`);
  }
  function healthAddr() {
    return h('div', { class: 'hl-addr', cover: 'web.health-api.health-check' },
      h('h3', { class: 'hl-sub' }, 'Health address for container checks'),
      h('p', { class: 'note' }, h('span', { class: 'mono hl-code' }, 'GET /health'), ' answers 200 with an empty body while the server is serving. It needs no sign-in and tells nothing about the cars or the data, so a monitor or the container’s health check can call it freely.'),
      h('pre', { class: 'hl-pre mono' }, 'HEALTHCHECK --interval=30s CMD ["/sentry-mate", "health"]\n# or any monitor: GET https://<your server>/health  ->  200'));
  }

  /* ---------- API errors */
  const tryOut = h('div', { class: 'hl-try', 'aria-live': 'polite' });
  const tryBtn = h('button', { class: 'btn btn--sm', type: 'button', cover: 'web.health-api.unknown-car', onclick: () => tryUnknown(),
    title: 'Ask the server for a car that does not exist and show what it answers' }, icon('question', 'ico--sm'), 'Ask for a car that does not exist');
  async function tryUnknown() {
    tryBtn.disabled = true;
    try {
      await ctx.api.get('cars/no-such-car-0');
      replace(tryOut, h('span', { class: 'warn' }, 'The server answered with a car. That should not happen.'));
    } catch (e) {
      if (!ctx.alive()) return;
      replace(tryOut, h('pre', { class: 'hl-pre mono' }, `${e.status} ${JSON.stringify({ error: { code: e.code, message: e.message } }, null, 2)}`),
        h('p', { class: 'note' }, 'A car you may not see gives exactly this answer, so nobody can find out which car ids exist.'));
    } finally { tryBtn.disabled = false; }
  }
  const errRows = API_ERRORS.map(([status, code, text]) => ({ status, code, text }));
  const errTable = dataTable(ctx, {
    title: 'API errors', icon: 'info', rows: errRows, cls: 'hl-errors', csvName: 'api errors', cover: 'web.health-api.errors',
    sort: { key: 'status', dir: 'asc' },
    side: tryBtn,
    note: 'Every /api/v1 call that fails answers with one shape: { "error": { "code", "message", "fields" } }. code is for programs, message for people, fields names each bad input by its path (units.distance).',
    columns: [
      { key: 'status', label: 'Status', num: true, sort: true, render: (r) => h('span', { class: 'mono' }, String(r.status)) },
      { key: 'code', label: 'Code', sort: true, render: (r) => h('span', { class: 'mono' }, r.code) },
      { key: 'text', label: 'When', cls: 'card-wide', render: (r) => h('span', { class: 'hl-wrap' }, r.text) },
    ],
  });
  errTable.el.append(tryOut);

  /* ---------- every car */
  const carSearch = h('input', { class: 'input', type: 'search', placeholder: 'Find a car', 'aria-label': 'Find a car' });
  /** What the list says of a car's data: its problems, or that it arrives (something live came within a day), or neither. */
  function dataState(c) {
    // (logs that still come in with older data in them are not "no log has arrived")
    const logsCome = c.now?.smo_received_ms != null && ctx.api.now() - c.now.smo_received_ms < 24 * HOUR;
    const bad = c.sold ? [] : (c.attention || []).filter((a) => a === 'upload_silence' || a === 'trust_failed')
      .map((a) => (a === 'upload_silence' && logsCome ? BACKLOG : REASONS[a]).title);
    const arriving = !bad.length && !c.sold && c.now?.received_ms != null && ctx.api.now() - c.now.received_ms < 24 * HOUR;
    return { bad, arriving, word: c.sold ? 'Sold' : arriving ? 'Arriving' : 'No uploads expected' };
  }
  const carTable = dataTable(ctx, {
    title: 'Every car', icon: 'fleet', path: 'cars', params: {}, limit: 50, cls: 'hl-cars', csvName: 'cars data status', csv: { all: true }, cover: 'faq.stopped-recording',
    side: h('label', { class: 'field field--search' }, icon('search', 'ico--sm'), carSearch),
    sort: { key: 'name', dir: 'asc' },
    note: 'Each car you may see, paged for any number of cars. Open one for its gaps, keys, totals, storage and signals.',
    columns: [
      { key: 'name', label: 'Car', sort: 'name', render: (c) => h('a', { class: 'cell-text', href: state.buildUrl('health', { car: c.id }), title: 'This car’s data health' },
        h('span', { class: 'main' }, c.name || c.id), h('span', { class: 'sub' }, [c.model, c.year].filter(Boolean).join(' · '))), csv: { label: 'Car', value: (c) => c.name || c.id } },
      { key: 'state', label: 'Now', render: (c) => (state.isSold(c) ? pill('Sold') : statePill(c.now?.state || 'unknown', { stale: c.now?.stale })), csv: { label: 'Now', value: (c) => (state.isSold(c) ? 'Sold' : stateLabel(c.now?.state || 'unknown')) } },
      { key: 'last', label: 'Last upload', num: true, sort: 'last_activity', render: (c) => (c.now?.received_ms != null ? agoEl(c.now.received_ms, shownZone(c.time_zone)) : h('span', { class: 'faint' }, 'none yet')), csv: { label: 'Last upload (UTC)', value: (c) => iso(c.now?.received_ms) } },
      { key: 'status', label: 'Data', render: (c) => {
        const s = dataState(c);
        return s.bad.length ? h('span', { class: 'hl-flags' }, s.bad.map((t) => pill(t, { tone: 'warm', ic: 'warn' })))
          : s.arriving ? h('span', { class: 'ok with-icon' }, icon('check', 'ico--sm'), s.word) : h('span', { class: 'faint' }, s.word);
      }, csv: { label: 'Data', value: (c) => { const s = dataState(c); return s.bad.join('; ') || s.word; } } },
    ],
    empty: () => emptyState({ icon: 'car', title: carSearch.value ? 'No car matches' : 'No car yet', text: carSearch.value ? `No car name holds “${carSearch.value}”.` : 'Add a car on Settings: Cars.' }),
  });
  let carTimer = null;
  ctx.on(carSearch, 'input', () => { clearTimeout(carTimer); carTimer = setTimeout(() => ctx.alive() && carTable.setParams({ search: carSearch.value.trim() || null }), 250); });
  ctx.onCleanup(() => clearTimeout(carTimer));

  replace(ctx.view, root);
  const connCard = overviewCard(ctx, admin);
  root.append(...[head, healthTabs(ctx, state.buildUrl('health'))].filter(Boolean), connCard.el, storePanel, carTable.el, srvPanel, errTable.el,
    h('p', { class: 'note hl-signals-note', cover: ['nr.dash.state-table', 'nr.dash.state-table.parameter', 'nr.dash.state-table.value', 'nr.dash.state-table.sort-scroll'] },
      icon('signals', 'ico--sm'), ' Every decoded signal of a car, with its value and a chart over time, is on that car’s data health page: open a car above.'));

  async function reloadAll(say) {
    reloadBtn.disabled = true;
    try {
      await Promise.all([loadStorage(), loadServer(), carTable.reload()]);
      readAt = ctx.api.now(); paintReadAt();
      if (say && ctx.alive()) flash('Read again.', { kind: 'info' });
    } catch (e) {
      if (ctx.alive()) flash(errorWords(e).text, { kind: 'error' });
    } finally { reloadBtn.disabled = false; }
  }

  try {
    // storage or the server's health alone failing says so in its panel; both failing is the page's
    const [storage, server] = await Promise.all([
      readPart(ctx, loadStorage, (el) => { storeSig = null; figsEl = null; replace(storeSlot, el); }),
      readPart(ctx, loadServer, (el) => replace(srvSlot, el, clockNote(), healthAddr())),
      carTable.ready, connCard.load()]);
    if (storage && server) throw storage;
  } catch (e) {
    if (ctx.alive()) ctx.fail(e);
    return;
  }
  if (!ctx.alive()) return;
  ctx.ready();
}

