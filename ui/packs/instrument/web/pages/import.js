// Import (/settings/import): bring history in from TeslaMate's own backup file, TeslaFi's data download (its
// monthly CSVs, alone or in a .zip), or the CAN Bridge logs Sentry Six Manager already has (its CAN export
// bundle, a .zip). TeslaFi writes local times without a zone and its own units, so before a TeslaFi import starts
// the owner confirms the time zone and the units (sent with Start). An admin
// chooses the file; it goes up in chunks over HTTPS (each with its SHA-256, so it can stop and go on
// from the last chunk the server has), the server checks the whole file before it stores anything,
// the imported cars are matched to cars here (by VIN prefix, a new car, or left out), and then the
// import runs. The report counts rows per table and says why each skipped row was skipped (counts
// only, never row values or positions). Where imported and CAN history cover the same time, the
// overlap is listed with the side that is shown and a switch. Rows that need a car are one line per import and likely
// car (the car their odometer fits, chosen already, never given without Apply), given a car with one request
// (POST /import-holds); the lots one by one open under the line, in a box of fixed height. A CAN export has no cars to match (its
// logs name their car key); its report counts logs: imported, already here, and refused with why.
//
// Progress: the job shown follows `job` events of kind import with its id (live events, polling only while the
// live stream is down: then, while it is being checked or imported, or uploaded from another tab, the page reads
// that one job again every few seconds, and stops as soon as it is ready, done or failed). Its figures change in
// place; the rest of the page is drawn again only when the job's state changes. A CAN import under way says what it
// does now (`phase`), the logs it stored and when it last moved on; one that went on by itself after a restart says
// so (`resumes`), and one that ended early says how in one line (stopped for no progress, too many restarts, gave
// way to the server's own work).

import { h, replace, setVars, settled } from '../shared/dom.js';
import { saveQueue } from '../core/saves.js';
import { buildUrl, preferredCar } from '../shared/state.js';
import { isValidZone, toIsoZoned } from '../shared/time.js';
import { format } from '../shared/units.js';
import { icon } from '../core/icons.js';
import { tip } from '../core/tip.js';
import { soldParts, soldOptions } from '../core/carswitch.js';
import { pageHead, pageTabs, panel, metric, figures, kv, tag, pill, note, csvButton } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { confirmDialog } from '../core/dialog.js';
import { dateTime, wrapAtTime, date, time, dur, num, agoEl, DASH } from '../core/fmt.js';
import { moveSummary, waiting, HOLD_ACTIONS, holdSaid, holdGroups, holdRuns, lotsOf, stillPicked, stillOpen, suggestedByCar, lotTotals, chunks, groupSaid, counted as nOf } from '../shared/rehome.js';
import { downloadCsv, csvFilename } from '../shared/csv.js';
import { srcMark } from '../core/source.js';
import { follow } from '../shared/live.js';
import { morphChildren } from '../core/morph.js';

export const id = 'import';
export const css = true;
export const title = () => 'Import';

const enc = encodeURIComponent;
const bytes = (n) => (n == null ? DASH : format(n, 'bytes'));
const UNFINISHED = ['uploading', 'checking', 'ready', 'importing'];
const CAN = 'sentry_manager_can';
const isCan = (j) => j?.kind === CAN || j?.report?.kind === CAN;
const TF = 'teslafi';
const isTf = (j) => j?.kind === TF || j?.report?.kind === TF;
const isTm = (j) => !!j && !isCan(j) && !isTf(j) && (j.kind === 'teslamate' || !!j.report?.tables);
const KIND_WORDS = { teslamate: 'TeslaMate backup', teslafi: 'TeslaFi data download', [CAN]: 'Sentry Six Manager CAN export' };
// IANA zones this browser knows (for the TeslaFi time zone box); the server takes any IANA name
const ZONES = (() => { try { return Intl.supportedValuesOf('timeZone'); } catch { return []; } })();
const FROM_WORDS = { detected: 'found in the file', default: 'the usual when the file does not tell', setting: 'your choice', car: 'the matched car\'s zone', position: 'where the car was in the file', repair: 'corrected by the server: an older version read it as UTC' };

const STATUS = {
  uploading: { label: 'Uploading', tone: 'live', text: 'The file is going up to the server in chunks.' },
  checking: { label: 'Checking', tone: 'live', text: 'Pass 1: the server reads the whole file and checks every row. Nothing is stored yet.' },
  ready: { label: 'Checked, waiting', tone: 'warm', text: 'The whole file was checked. Match the cars below, then start the import.' },
  importing: { label: 'Importing', tone: 'live', text: 'Pass 2: the rows are being stored.' },
  done: { label: 'Done', tone: 'ok', text: 'The history is in. It shows on every page, marked as imported.' },
  failed: { label: 'Failed', tone: 'danger', text: 'The import stopped. Nothing from this file was stored.' },
};
// the same states of a CAN export, where they differ
const CAN_STATUS = {
  checking: 'Pass 1: the server reads every log of the zip and checks its signature, as it checks an upload. Nothing is stored yet.',
  ready: 'The whole zip was checked. Its logs go to the car their car key belongs to; start the import when the report below looks right.',
  importing: 'Pass 2: each log is stored and checked as if the CAN Bridge had uploaded it, then decoded into drives and charges.',
  done: 'The logs are in, as the car\'s own CAN data. Drives, charges and the timeline are built from them as from any upload.',
  failed: 'The import stopped. Logs stored before it stopped stay (they are checked and signed); running the zip again skips them.',
};
// what a checked import that failed may have left: pass 2 stores in batches and keeps them whatever ends it
const STORED_STAYS = 'Anything it stored before stays (running the same file again replaces it, not doubles it).';
// the same of a CAN export left unfinished (`abandoned`): the server abandons one only while `ready`, so most never
// stored a log; one a restart put back to `ready` may have
const CAN_LEFT_STAYS = 'Any logs it stored before stay, checked and signed (a new import of the same zip skips them).';
// a finished CAN import: the uploaded zip is kept beside the logs it brought in. How big it is, and what only it has:
// the refused logs (one the CAN Bridge was uploading itself then is told apart: that upload may have brought it in)
const zipSize = (j) => (j.bytes_total == null ? '' : ` (${bytes(j.bytes_total)})`);
function onlyInZip(j) {
  const r = j.report;
  if (r?.logs?.refused == null) return 'Logs it refused are only in that file.';
  const up = r.refused?.being_uploaded || 0, n = r.logs.refused - up;
  return [
    n === 1 ? 'The log it refused is only in that file.' : n > 1 ? `The ${num(n)} logs it refused are only in that file.` : '',
    up ? `It left out ${up === 1 ? 'a log' : `${num(up)} logs`} the CAN Bridge was uploading then: only in that file too if that upload did not finish.` : '',
  ].filter(Boolean).join(' ');
}
const zipKept = (j) => ['The uploaded file', zipSize(j), ' is kept too, though its logs are stored in the history, until this import is removed from the list. ', onlyInZip(j)].join('').trim();
const zipGoes = (j) => ['The uploaded file', zipSize(j), ' is deleted. Its logs are stored in the history and stay. ', onlyInZip(j)].join('').trim();
// a failed check (no `checked_ms`, a CAN export's too) stored nothing; a failed import may have stored rows, for any code
function statusText(j) {
  if (j.status === 'failed') {
    if (!j.checked_ms) return STATUS.failed.text;
    if (j.error?.code === 'abandoned') return `It was left unfinished. ${isCan(j) ? CAN_LEFT_STAYS : STORED_STAYS}`;
    return isCan(j) ? CAN_STATUS.failed : `The import stopped. ${STORED_STAYS}`;
  }
  if (isCan(j) && j.status === 'done') return `${CAN_STATUS.done} ${zipKept(j)}`;
  return (isCan(j) && CAN_STATUS[j.status]) || STATUS[j.status]?.text || '';
}

// why a log of a CAN export was refused, in words
const CAN_REASONS = {
  unsigned: ['Not signed', 'The log has no valid CAN Bridge signature, so nothing shows it came from the car. It is not stored.'],
  failed_check: ['Changed since it was signed', 'Its bytes, name or length are not the ones the CAN Bridge signed: it was changed or damaged.'],
  signed_by_another_key: ['Another signing key', 'Signed by a key that is not the one this car key is paired with. Trust that key on Settings → Cars first if it is the car\'s new one.'],
  needs_every_car_admin: ['Needs an admin of every car', 'The first signed log of a car key decides which CAN Bridge is trusted for its car, and this key\'s car is not one the account sees. An admin who sees every car can import the same file.'],
  no_sidecar: ['No sidecar', 'The zip has the log without its .log.xz.json beside it, which holds the signature.'],
  bad_sidecar: ['Sidecar unreadable', 'Its sidecar is not JSON, or over 1 MB.'],
  different_file_here: ['Another log of that name', 'A different log with the same name is already here; the one here is kept.'],
  being_uploaded: ['Being uploaded', 'The CAN Bridge is uploading this log now; that upload brings it.'],
  too_large: ['Too large', 'A log can be at most 1 GB.'],
  car_full: ['Car full', 'The car already holds the most logs a car can keep.'],
};
const canReason = (code) => CAN_REASONS[code] || [String(code).replace(/[_-]/g, ' '), 'The server\'s own reason.'];
const KEY_STATUS = {
  car: ['Goes to its car', 'live'],
  new_car: ['A new car', 'warm'],
  only_car: ['The one car here', 'live'],
  new_key: ['New car key', 'warm'],
  waiting: ['Waiting for an admin', 'warm'],
  working: ['Being decoded', 'live'],
};

// TeslaMate's table names, in words
const TABLES = {
  cars: ['Cars', 'One row per car in the backup.'],
  car_settings: ['Car settings', 'Per car: an LFP pack and free Supercharging. TeslaMate\'s polling settings are not kept.'],
  charges: ['Charge points', 'Readings taken while a car charged (power, energy, range).'],
  drives: ['Drives', 'Trips from start to stop.'],
  charging_processes: ['Charges', 'Charging sessions with their energy and cost.'],
  positions: ['Track points', 'Positions recorded along the drives.'],
  updates: ['Software updates', 'Versions the car installed.'],
  geofences: ['Places', 'Named areas; they become places here when no place covers them yet.'],
  addresses: ['Addresses', 'Street addresses of the places the car stopped.'],
  states: ['Car states', 'Online, asleep and offline spells.'],
};
// TeslaFi's report: what the polls become
const TF_TABLES = {
  positions: ['Positions', 'Polls with a place or a battery figure.'],
  drives: ['Drives', 'From the gear: D or R, or moving, until P, ten minutes standing, a charge or 15 minutes without a poll.'],
  charging_processes: ['Charges', 'While TeslaFi says Charging; AC or DC from its fast-charger columns.'],
  states: ['Car states', 'Online and asleep from TeslaFi\'s state; offline is unknown, never sleep.'],
  updates: ['Software updates', 'Where the version TeslaFi recorded changes.'],
};
const tableName = (t) => TABLES[t]?.[0] || t.replace(/_/g, ' ');

// why a row was skipped, in words, with what it means for the history
const REASONS = {
  'already-imported': ['Already imported', 'An earlier import stored this row (or left it out for good); it is not stored twice.'],
  open: ['Still going', 'The drive, charge or spell had no end when the backup was made; a later backup brings it.'],
  'unknown-car': ['Car not in the backup', 'The row names a car the backup\'s cars table does not have.'],
  'car-left-out': ['For a car left out', 'The row belongs to an imported car you chose to leave out.'],
  'unknown-charge': ['Charge not in the backup', 'A charge point whose charge is not in the backup, or was not kept.'],
  'bad-value': ['A value cannot be read', 'A value the row needs is missing or unreadable; Values cleared names the column.'],
  'wrong-field-count': ['Wrong number of fields', 'The row has not as many fields as the table has columns.'],
  'too-long': ['Line too long', 'The row is longer than the server reads in one line.'],
  duplicate: ['Already in the file', 'The same row (same TeslaMate id) appears twice; the first copy is kept.'],
  no_energy: ['No energy figures', 'A charge that recorded no energy added; it would show as 0 kWh, so it is left out.'],
  no_position: ['No coordinates', 'A track point without a latitude or longitude; the drive keeps its other points.'],
  bad_time: ['Time cannot be read', 'The row\'s time is missing or not a valid date.'],
  other_car: ['For a car left out', 'The row belongs to an imported car you chose to leave out.'],
  bad_values: ['Values out of range', 'Every value of the row failed its check (for example a negative distance).'],
  already_imported: ['Already imported', 'An earlier import of TeslaFi\'s data covers this time; it is not stored twice.'],
  out_of_order: ['Out of order', 'A poll earlier than the one before it in the same file.'],
  dst_gap: ['Clock skipped', 'A wall time that does not exist in the chosen zone (the hour the clocks go forward).'],
  car_left_out: ['For a car left out', 'The poll belongs to a car you chose to leave out.'],
  too_many_cars: ['Too many cars', 'Past 64 cars in one upload.'],
  wrong_field_count: ['Wrong number of fields', 'The line has not as many fields as the header.'],
  too_long: ['Line too long', 'A line over 1 MB.'],
};
const reasonWords = (code) => REASONS[code] || [code.replace(/[_-]/g, ' '), 'Not one of the usual reasons; the code is the server\'s own.'];

// why a check or an import failed, in words, and what to do
const FAILURES = {
  not_a_backup: 'The file is not a TeslaMate backup. Make one with TeslaMate\'s database backup (a pg_dump of its database), plain or compressed with gzip or xz, and upload that file.',
  mixed_cars: 'The file holds rows that point at cars the file does not describe. Make a fresh, complete backup and try again.',
  no_car: 'The file holds no car. A backup made before TeslaMate saw a car has nothing to import.',
  truncated: 'The file ends part-way through. It was cut short when it was copied; copy it again.',
  one_file_only: 'A TeslaMate backup / CAN export is imported on its own: upload it alone. Several files at once are for TeslaFi\'s CSVs only: if the others are TeslaFi\'s, upload them again without the file the server names below.',
  not_all_teslafi: 'Several files go up as one TeslaFi import, and one of them is not a TeslaFi export (the server names it below). Remove this import from the list and upload only TeslaFi\'s CSVs (.csv, .csv.gz or a .zip of them), or that other file on its own.',
  not_a_can_export: 'This zip is not a Sentry Six Manager CAN export. In Sentry Six Manager, download the CAN export bundle (Nerd panel, Logs + ids.csv, the car\'s key, From before its first log to now) and upload that .zip as it is. A TeslaMate backup is uploaded as the .sql file itself (or .sql.gz, .sql.xz), not zipped.',
  unreadable: 'The file cannot be read as a zip (it is damaged, cut short, encrypted or packed with a method other than deflate). Download it again and upload it as it is.',
  read_failed: 'The server could not read the uploaded file back. Upload it again.',
  store_failed: 'The server could not store what it read (for example the disk is full). What it stored before stays; free some space and start again.',
  not_a_teslafi_export: 'No TeslaFi data is in this upload. In TeslaFi, Settings, Account, Advanced, "Download TeslaFi Data" gives one CSV per month: upload one, or several in a .zip.',
  teslafi_summary: 'This is TeslaFi\'s list of drives or charges (one row per drive, no positions), which cannot rebuild the history. Upload the monthly data download instead (Settings, Account, Advanced, "Download TeslaFi Data").',
  stopped: 'The import was stopped. Logs stored before it stopped stay; start it again to import the rest.',
  stalled: 'The server stops a CAN import that makes no progress for that long (no log read, stored or taken in), so it never holds the one import slot for good.',
  too_many_interruptions: 'The server restarted during this import again and again. It goes on by itself after a restart up to 3 times; after that it stops, so a file that keeps the server from running is not tried for ever.',
  engine_busy: 'It gave way to the server\'s own work: the server had too much waiting to be decoded for too long, so the import stopped to let it catch up.',
  writes_paused: 'It gave way: the data folder\'s writes stayed paused (compaction, a backup or a move) for too long.',
  resume_failed: 'The server could not start it again after a restart (for example its record could not be saved: the disk may be full).',
  abandoned: 'It was left unfinished for 2 hours, so a new import took its place. Its upload is kept until you remove it from the list.',
};
// a CAN import's end in one line, where it is more than "failed" (the header of the box that says why)
function endHead(j) {
  const code = j.error?.code;
  const mins = Number(/over (\d+) minutes/.exec(j.error?.message || '')?.[1]) || 20;
  switch (code) {
    case 'stalled': return `Stopped: no progress for ${mins} minutes`;
    case 'too_many_interruptions': return j.resumes > 1 ? `Stopped: the server restarted ${num(j.resumes)} times during it` : 'Stopped: the server restarted during it too often';
    case 'engine_busy': return 'Gave way: the server was too busy';
    case 'writes_paused': return 'Gave way: writes were paused too long';
    case 'resume_failed': return 'Could not go on after a restart';
    case 'abandoned': return 'Left unfinished';
    default: return null;
  }
}
// ends the file did not cause (the server stopped, gave way, was restarted, the import was left, or the server could
// not read, store or finish its own work): the same file is imported again, never "upload a good file"
const NOT_THE_FILE = new Set(['stalled', 'too_many_interruptions', 'engine_busy', 'writes_paused', 'resume_failed', 'abandoned']);
const SAME_FILE = new Set([...NOT_THE_FILE, 'read_failed', 'store_failed', 'internal_error']);
// rows that need a car: the lines shown before "Show N more", and the most lots one request takes (POST /import-holds)
const LINES_SHOWN = 10;
const MOST_LOTS = 1000;
// the last line of the box that says why an import failed: what was stored (by `checked_ms`: a check stores nothing,
// an import may have stored rows whatever its code) and what to do now (by the code)
function failTail(j) {
  const code = j.error?.code;
  // (a CAN export left unfinished goes on below: a new import holds the slot, so it waits for that one to finish)
  if (isCan(j) && j.checked_ms && code !== 'abandoned') return 'Logs stored before it stopped stay, checked and signed. Start a new import of the same zip to bring the rest: what is here is skipped.';
  const kept = !j.checked_ms ? 'Nothing from this file was stored.' : isCan(j) ? CAN_LEFT_STAYS : STORED_STAYS;
  if (SAME_FILE.has(code)) {
    // abandoned: a new import took the slot, and the server takes one import at a time
    const when = code === 'abandoned' ? ', once the import that took its place has finished' : '';
    return `This was not caused by the file. ${kept} Upload the same file again to start a new import${when}.`;
  }
  return `${kept} Remove it from the list, then upload a good file.`;
}
// the same, short, for the list of imports
const END_SHORT = { stalled: 'Stopped: no progress', too_many_interruptions: 'Stopped: restarts', engine_busy: 'Gave way', writes_paused: 'Gave way', resume_failed: 'Could not go on', abandoned: 'Left unfinished' };
// what a CAN import under way does now (`phase`), in words
const PHASES = {
  starting: ['Starting', 'Opening the uploaded zip.'],
  storing: ['Storing logs', 'Each log is stored and checked as if the CAN Bridge had uploaded it.'],
  waiting_for_engine: ['Waiting for the server', 'The server has many logs to decode, so the import waits for it to catch up before it stores more. It goes on by itself.'],
  waiting_for_gate: ['Waiting: writes paused', 'The data folder\'s writes are paused for a moment (compaction, a backup or a move). It goes on by itself once they are back.'],
  settling: ['Finishing', 'Every log is stored; the server is taking in the last of them.'],
  ended: ['Finishing', 'Every log is stored.'],
};
// "Resumed after a restart", "Resumed after 2 restarts"
const resumedText = (n) => (n === 1 ? 'Resumed after a restart' : `Resumed after ${num(n)} restarts`);
// the line under an import's state in the list: how a CAN import ended, or the restarts it went on after
function stateSub(j) {
  if (j.status === 'failed' && END_SHORT[j.error?.code]) return END_SHORT[j.error.code];
  if (isCan(j) && j.resumes > 0 && j.status !== 'failed') return j.resumes === 1 ? 'Resumed once' : `Resumed ${num(j.resumes)} times`;
  return null;
}

// a refused Start, in words
function startWords(e) {
  switch (e?.code) {
    case 'not_ready': return 'The file is not checked yet. Start becomes possible once the check is done.';
    case 'cars_unmatched': return 'Some imported cars have no match yet. Choose a car, "Add as a new car" or "Leave out" for each.';
    case 'import_running': return 'Another import is already running (perhaps from another browser tab). Wait for it to end or discard it.';
    case 'no_such_import': return 'This import was discarded, perhaps from another browser tab. Reload the page.';
    default: return errorWords(e).text;
  }
}

const hex = (buf) => [...new Uint8Array(buf)].map((b) => b.toString(16).padStart(2, '0')).join('');
// a count the file does not have is null: a gap (the faint dash), never 0; a sum adds only the numbers present
const sumOf = (list) => { const v = list.filter((x) => x != null); return v.length ? v.reduce((a, b) => a + b, 0) : null; };
const rowsOf = (o) => (o == null ? null : sumOf(Object.values(o)) ?? 0);
const less = (a, b) => (a == null ? null : a - (b ?? 0));
const gap = () => h('span', { class: 'faint', title: 'Not in the file' }, DASH);
const cnt = (n) => (n == null ? gap() : num(n));
const figNum = (n) => (n == null ? null : num(n)); // a metric shows null as its own gap
const counted = (cars) => (cars || []).filter((c) => c.match !== 'leave_out');
const PARALLEL = 3; // files sent at the same time; each file's chunks one after another
const pct = (a, b) => (b > 0 ? Math.max(0, Math.min(100, (a / b) * 100)) : 0);

/* ====================================================================== the page */

export async function mount(ctx) {
  const tz = ctx.tz;
  ctx.setCrumbs([{ label: 'Set-up' }, { label: 'Data health', href: ctx.link('health') }, { label: 'Import' }]);

  const trail = h('nav', { class: 'im-trail', 'aria-label': 'Where this page is', cover: 'web.import.breadcrumb' },
    h('a', { href: ctx.link('health') }, 'Data health'), icon('chev-r', 'ico--sm'),
    h('span', { 'aria-current': 'page' }, 'Import'));
  const head = pageHead({
    eyebrow: trail, title: 'Import history',
    sub: ['Admins only', 'TeslaMate backup (plain, gzip or xz), TeslaFi data download (CSV months, several at once, or a .zip) or Sentry Six Manager CAN export (.zip)', `times in ${tz.replace(/_/g, ' ')}`],
    purpose: 'Brings in the history TeslaMate or TeslaFi recorded before the CAN Bridge, from TeslaMate\'s own backup file or TeslaFi\'s data download, or the CAN Bridge logs Sentry Six Manager already has, from its CAN export bundle. The whole file is checked before anything is stored, and running it again stores nothing twice.',
  });

  if (!ctx.admin) {
    replace(ctx.view, head, panel({ title: 'Import', icon: 'lock' },
      emptyState({ icon: 'lock', title: 'Only an admin can import', text: 'Importing adds history to cars, so it needs an admin account. Ask an admin to upload the TeslaMate backup, TeslaFi\'s data download or the CAN export; the imported history then shows on every page, marked as imported.' })));
    ctx.ready();
    return;
  }

  const S = { jobs: [], cars: [], job: null, match: [], matchErr: null, matching: [], starting: false, overlaps: [], holds: [], holdPick: new Map(), groupPick: new Map(), holdsShown: LINES_SHOWN, allPick: null, sending: false };
  // files: the chosen File of each job file (by its index) still to send; sent: each file's offset while sending
  const up = { files: new Map(), sent: new Map(), active: false, paused: false, stop: false, failed: [], startedAt: 0, sentAt0: 0 };

  async function loadJobs() { S.jobs = await ctx.api.list('imports', { limit: 100 }).all({ max: 1000 }); }
  async function loadHolds() { S.holds = (await ctx.api.get('import-holds'))?.items || []; }
  try {
    const [, cars] = await Promise.all([loadJobs(), ctx.api.list('cars', { limit: 500 }).all({ max: 10000 }), loadHolds()]);
    S.cars = cars;
  } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;
  const carName = (cid) => S.cars.find((c) => c.id === cid)?.name || cid;

  function pick() {
    const want = ctx.query?.import;
    S.job = (want && S.jobs.find((j) => j.id === want)) || S.jobs.find((j) => UNFINISHED.includes(j.status)) || S.jobs[0] || null;
  }
  pick();

  /* ---------------------------------------------------------------- the steps */
  const STEPS = [['choose', 'Choose file'], ['uploading', 'Upload'], ['checking', 'Check'], ['ready', 'Match cars'], ['importing', 'Import'], ['done', 'Done']];
  function stepIndex(j) {
    if (!j) return 0;
    if (j.status === 'failed') return j.checked_ms ? 4 : 2;
    return STEPS.findIndex(([k]) => k === j.status);
  }
  const stepsEl = h('ol', { class: 'im-steps', 'aria-label': 'Steps of an import' });
  function paintSteps() {
    const j = S.job;
    const at = stepIndex(j);
    replace(stepsEl, STEPS.map(([k, l], i) => {
      const st = j?.status === 'done' || i < at ? 'done' : i === at ? (j?.status === 'failed' ? 'failed' : 'now') : 'later';
      return h('li', { class: ['im-step', `im-step--${st}`], 'aria-current': st === 'now' ? 'step' : null },
        h('span', { class: 'im-step-n' }, st === 'done' ? icon('check', 'ico--sm') : st === 'failed' ? icon('x', 'ico--sm') : String(i + 1)),
        h('span', { class: 'im-step-l' }, k === 'ready' && isCan(j) ? 'Review' : l));
    }));
  }

  /* ---------------------------------------------------------------- upload */
  const fileInput = h('input', { class: 'im-file-input', type: 'file', multiple: true, accept: '.sql,.gz,.xz,.zip,.dump,.bak,.txt,.csv,application/sql,application/gzip,application/x-xz,application/zip,text/csv', 'aria-label': 'TeslaMate backup, TeslaFi data download or Sentry Six Manager CAN export',
    onchange: () => { const fs = [...(fileInput.files || [])]; fileInput.value = ''; if (fs.length) chose(fs); } });
  const drop = h('label', { class: 'im-drop' }, fileInput,
    h('span', { class: 'im-drop-ic' }, icon('upload')),
    h('span', { class: 'im-drop-main' }, document.documentElement.dataset.phone ? 'Choose the file or files' : 'Choose the file or files, or drop them here'),
    h('span', { class: 'im-drop-sub' }, 'The .sql file of a TeslaMate database backup, as it is or compressed (.gz, .xz); TeslaFi\'s data download (TeslaFi, Settings, Account, Advanced, "Download TeslaFi Data": one CSV per month, several months at once, or a .zip of them), which become one import; or the .zip of Sentry Six Manager\'s CAN export bundle. A TeslaMate backup or a CAN export goes up on its own. Up to 64 GB a file.'));
  ctx.on(drop, 'dragover', (e) => { e.preventDefault(); drop.classList.add('im-drop--over'); });
  ctx.on(drop, 'dragleave', () => drop.classList.remove('im-drop--over'));
  ctx.on(drop, 'drop', (e) => { e.preventDefault(); drop.classList.remove('im-drop--over'); const fs = [...(e.dataTransfer?.files || [])]; if (fs.length) chose(fs); });

  const upErr = h('p', { class: 'form-error im-err', hidden: true, role: 'alert' });
  function showUpErr(text) { if (text) replace(upErr, icon('warn', 'ico--sm'), text); upErr.hidden = !text; }

  // the files of a job (an older job view without files is its own one file) and where each one's chunks go
  const jobFiles = (j) => (!j ? [] : Array.isArray(j.files) && j.files.length ? j.files
    : [{ index: 0, name: j.name, bytes_total: j.bytes_total, uploaded_bytes: j.uploaded_bytes || 0, upload_url: null }]);
  const fileUrl = (j, f) => f.upload_url || (f.index ? `imports/${enc(j.id)}/files/${f.index}` : `imports/${enc(j.id)}`);
  const sentOf = (f) => (up.sent.has(f.index) ? up.sent.get(f.index) : f.uploaded_bytes || 0);
  const uploadedOf = (j) => (j ? jobFiles(j).reduce((a, f) => a + Math.min(sentOf(f), f.bytes_total || 0), 0) : 0);
  const fileList = (fs) => fs.map((f) => `${f.name} (${bytes(f.bytes_total)})`).join(', ');

  async function chose(files) {
    showUpErr(null);
    const j = S.job;
    if (j && j.status === 'uploading' && !up.active) {
      // go on with an upload that stopped: each chosen file goes to the job file of the same name and size
      const want = jobFiles(j).filter((f) => (f.uploaded_bytes || 0) < f.bytes_total);
      const used = new Set();
      for (const f of want) {
        const m = files.find((x) => !used.has(x) && x.name === f.name && x.size === f.bytes_total);
        if (m) { used.add(m); up.files.set(f.index, m); }
      }
      const missing = want.filter((f) => !up.files.has(f.index));
      if (missing.length === want.length) {
        showUpErr(want.length === 1
          ? `That is not the file this upload was started with (${fileList(want)}). Choose that file to go on, or discard this upload to start with another.`
          : `None of those is a file this upload still needs: ${fileList(want)}. Choose them (all at once is fine) to go on, or discard this upload to start with others.`);
        return;
      }
      if (missing.length) showUpErr(`Still to choose, to finish the upload: ${fileList(missing)}. The others go on now.`);
      upload(j);
      return;
    }
    if (j && UNFINISHED.includes(j.status)) { showUpErr('An import is not finished yet. Wait for it, or discard it, before you upload another file.'); return; }
    try {
      const created = await ctx.api.untilLeft.post('imports', { files: files.map((f) => ({ name: f.name, bytes_total: f.size })) });
      if (!ctx.alive()) return;
      up.files = new Map(); up.sent = new Map();
      jobFiles(created).forEach((f, i) => { if (files[i]) up.files.set(f.index ?? i, files[i]); });
      S.jobs = [created, ...S.jobs.filter((x) => x.id !== created.id)];
      S.job = created;
      ctx.setQuery({ import: created.id });
      paintAll();
      upload(created);
    } catch (e) {
      if (!ctx.alive()) return;
      showUpErr(e?.code === 'import_running' ? 'Another import is not finished yet (perhaps from another browser tab). Wait for it, or discard it first.'
        : e?.fields ? Object.values(e.fields).join(' ') : errorWords(e).text);
    }
  }

  // one file: its chunks one after another, from where the server has it
  async function sendFile(job, f, max) {
    const file = up.files.get(f.index);
    let off = f.uploaded_bytes || 0, tries = 0;
    up.sent.set(f.index, off);
    while (off < file.size && ctx.alive() && !up.paused && !up.stop) {
      try {
        const buf = await file.slice(off, Math.min(file.size, off + max)).arrayBuffer();
        const sum = hex(await crypto.subtle.digest('SHA-256', buf));
        const r = await ctx.api.untilLeft.patch(fileUrl(job, f), buf, { headers: {
          'Content-Type': 'application/offset+octet-stream', 'Upload-Offset': String(off), 'Upload-Length': String(file.size), 'Upload-SHA256': sum } });
        if (!ctx.alive()) return;
        tries = 0;
        off = r.offset ?? r.files?.find((x) => x.index === f.index)?.uploaded_bytes ?? r.uploaded_bytes;
        up.sent.set(f.index, off);
        setJob(r);
        paintUploadProgress();
      } catch (e) {
        if (!ctx.alive()) return;
        if ((e?.code === 'wrong_offset' || e?.code === 'checksum_mismatch' || e?.code === 'network' || e?.code === 'timeout') && tries < 3) {
          tries++;
          try {
            const fresh = await ctx.api.get(`imports/${enc(job.id)}`);
            if (!ctx.alive()) return;
            setJob(fresh);
            if (fresh.status !== 'uploading') { up.stop = true; break; }
            const ff = jobFiles(fresh).find((x) => x.index === f.index);
            if (ff) { off = ff.uploaded_bytes || 0; up.sent.set(f.index, off); }
          } catch { /* try the chunk again */ }
          continue;
        }
        // a discarded import is gone on the server: the upload stops without a word
        if (e?.code === 'not_uploading' || (e?.code === 'no_such_import' && up.discarded)) { up.stop = true; break; }
        up.failed.push({ name: file.name, off, e });
        break;
      }
    }
    if (off >= file.size) up.files.delete(f.index);
  }

  async function upload(job) {
    if (up.active || !up.files.size) return;
    up.active = true; up.paused = false; up.stop = false; up.discarded = false; up.failed = [];
    up.startedAt = Date.now(); up.sentAt0 = uploadedOf(job);
    const max = job.chunk_max_bytes || S.chunkMax || (1024 * 1024 - 1024);
    S.chunkMax = max;
    const queue = jobFiles(job).filter((f) => up.files.has(f.index) && (f.uploaded_bytes || 0) < f.bytes_total);
    // a chosen file the server already has whole needs nothing more
    for (const i of [...up.files.keys()]) if (!queue.some((f) => f.index === i)) up.files.delete(i);
    paintAll();
    const worker = async () => { while (queue.length && ctx.alive() && !up.paused && !up.stop) await sendFile(job, queue.shift(), max); };
    await Promise.all(Array.from({ length: Math.min(PARALLEL, queue.length) }, worker));
    if (!ctx.alive()) return;
    up.active = false;
    up.sent = new Map();
    if (up.failed.length) {
      const f1 = up.failed[0];
      showUpErr(up.failed.length === 1
        ? `The upload of ${f1.name} stopped at ${bytes(f1.off)}: ${errorWords(f1.e).text} Choose the file again to go on from there.`
        : `The upload of ${up.failed.map((x) => `${x.name} (at ${bytes(x.off)})`).join(', ')} stopped: ${errorWords(f1.e).text} Choose the files again to go on from there.`);
    }
    if (up.stop) up.files.clear();
    // the sending ended: the panel offers "Go on" or the file chooser, whatever the read below says (or if it fails)
    paintAll();
    await refreshJob();
  }

  // the files go from this page: asked before it is left while they do, here or by the browser
  let asking = null;
  ctx.beforeLeave(() => !up.active || (asking ||= confirmDialog('The upload stops if you leave. Leave?', { title: 'Leave while uploading?', ok: 'Leave', danger: true })
    .then((ok) => { asking = null; return ok; })));
  ctx.on(window, 'beforeunload', (e) => { if (up.active) { e.preventDefault(); e.returnValue = ''; } });

  const upBox = h('div', { class: 'im-up' });
  const upBar = h('div', { class: 'bar im-bar' }, h('i'));
  const upText = h('p', { class: 'im-bar-text' });
  const upFiles = h('div', { class: 'im-upload-now', 'aria-label': 'Each file', role: 'list' });
  function paintUploadProgress() {
    const j = S.job;
    if (!j) return;
    const done = uploadedOf(j);
    setVars(upBar, { '--w': `${pct(done, j.bytes_total).toFixed(1)}%` });
    const secs = (Date.now() - up.startedAt) / 1000;
    const rate = up.active && secs > 1 ? (done - up.sentAt0) / secs : null;
    morphChildren(upText, [h('b', null, bytes(done)), ` of ${bytes(j.bytes_total)} uploaded (${num(pct(done, j.bytes_total), 0)}%)`,
      rate ? ` · ${bytes(rate)} per second · about ${dur(((j.bytes_total - done) / rate) * 1000)} to go` : null]);
    // a line per file once there are several: name, bytes, percent, done
    const fs = jobFiles(j);
    replace(upFiles, fs.length < 2 ? null : fs.map((f) => {
      const n = Math.min(sentOf(f), f.bytes_total), whole = n >= f.bytes_total;
      return h('p', { class: 'im-bar-text', role: 'listitem' }, h('span', { class: 'mono' }, f.name), ` · ${bytes(n)} of ${bytes(f.bytes_total)} (${num(pct(n, f.bytes_total), 0)}%) `,
        whole ? tag('done', 'live') : up.active && up.files.has(f.index) ? (up.sent.has(f.index) ? tag('sending', 'live') : tag('waiting', 'plain')) : null);
    }));
  }

  // Start and Discard are always in the head of the Upload panel; each says why when it cannot be used
  const startErr = h('p', { class: 'form-error im-err', hidden: true, role: 'alert', cover: 'web.import.start-error' });
  const startBtn = h('button', { class: 'btn btn--primary', type: 'button', cover: 'web.import.start', onclick: () => start() }, icon('arrow-r', 'ico--sm'), 'Start import');
  const startWhy = h('span', { class: 'setting-note im-why' });
  const discardBtn = h('button', { class: 'btn btn--ghost', type: 'button', cover: 'web.import.discard', onclick: () => discard() }, icon('x', 'ico--sm'), 'Discard');

  async function start() {
    const j = S.job;
    replace(startErr); startErr.hidden = true;
    if (!j) return;
    const body = isTf(j) ? tfChoice() : isTm(j) ? curChoice() : {};
    if (body == null) return;
    // until it is answered nothing else is sent for it: not a second start, nor a match (refused once it runs)
    S.starting = true;
    paintUpload(); paintMatch();
    try {
      const r = await ctx.api.post(`imports/${enc(j.id)}/start`, body);
      S.starting = false;
      if (!ctx.alive()) return;
      setJob(r);
      // (what was typed for it is used now)
      for (const x of [tfZone, tfDist, tfTemp, curInput]) settled(x);
      flash('Import started. You can leave this page; it goes on without it.');
    } catch (e) {
      S.starting = false;
      if (!ctx.alive()) return;
      replace(startErr, icon('warn', 'ico--sm'), e?.fields ? Object.entries(e.fields).map(([k, v]) => `${k === 'time_zone' ? 'Time zone' : k === 'distance_unit' ? 'Distance' : k === 'temperature_unit' ? 'Temperature' : k === 'currency' ? 'Currency' : k}: ${v}`).join(' ') : startWords(e));
      startErr.hidden = false;
      paintUpload(); paintMatch();   // a failed start can be tried again (refreshJob below sets it right if the job moved on)
      await refreshJob();
      return;
    }
    paintAll();
  }

  async function discard() {
    const j = S.job;
    if (!j) return;
    const unfinished = UNFINISHED.includes(j.status);
    const ok = await confirmDialog(
      j.status === 'done' && isCan(j) ? `Remove ${j.name} from the list of imports? ${zipGoes(j)}`
        : j.status === 'done' ? `Remove ${j.name} from the list of imports? The history it brought in stays; only this record, its report and the uploaded file${zipSize(j)} go.`
        : j.status === 'failed' ? `Remove ${j.name} from the list of imports? ${!j.checked_ms ? 'Nothing from it was stored.' : isCan(j) ? CAN_LEFT_STAYS : STORED_STAYS} The uploaded file${zipSize(j)} is deleted.`
        : j.status === 'importing' ? `Stop and discard ${j.name}? ${isCan(j) ? 'Logs stored so far stay (running the same file again later skips them)' : 'Rows stored so far stay (running the same file again later replaces them, not doubles them)'}; the rest is not imported.`
        // (cut off by a restart: it had begun to store)
        : j.error?.code === 'interrupted' ? `Discard ${j.name}? ${isCan(j) ? CAN_LEFT_STAYS : STORED_STAYS} The rest is not imported.`
          : `Discard ${j.name}? Nothing from it has been stored, so nothing changes in your history. You can upload it again later.`,
      { title: unfinished ? 'Discard this import?' : 'Remove this import?', ok: unfinished ? 'Discard' : 'Remove', danger: true });
    if (!ok || !ctx.alive()) return;
    up.paused = true; up.discarded = true; up.files.clear();
    try {
      await ctx.api.del(`imports/${enc(j.id)}`);
      if (!ctx.alive()) return;
      flash(unfinished ? 'Import discarded.' : 'Import removed from the list.');
    } catch (e) {
      if (!ctx.alive()) return;
      if (e?.code !== 'no_such_import') { flash(`Could not ${unfinished ? 'discard' : 'remove'} it: ${errorWords(e).text}`, { kind: 'error' }); return; }
      flash(`This import was already ${unfinished ? 'discarded' : 'removed'}.`, { kind: 'info' });
    }
    S.jobs = S.jobs.filter((x) => x.id !== j.id);
    S.job = null; S.match = [];
    ctx.setQuery({ import: null });
    pick();
    await loadMatch();
    paintAll();
  }

  const failBox = h('div', { class: 'im-fail', hidden: true, role: 'alert', cover: 'web.import.run-error' });
  function paintUpload() {
    const j = S.job;
    const unfinished = j && UNFINISHED.includes(j.status);
    const parts = [];
    if (!j || !unfinished) parts.push(drop);
    if (j && j.status === 'uploading') {
      paintUploadProgress();
      parts.push(h('div', { class: 'im-upload-now' },
        h('p', { class: 'im-file' }, icon('logs', 'ico--sm'), h('b', { class: 'mono' }, j.name), ` · ${bytes(j.bytes_total)}`),
        upBar, upText, upFiles,
        up.active
          ? h('div', { class: 'row' }, h('button', { class: 'btn btn--sm', type: 'button', disabled: up.paused, onclick: () => { up.paused = true; paintUpload(); } }, up.paused ? 'Pausing' : 'Pause'),
            h('span', { class: 'setting-note' }, `Sent over HTTPS in chunks of about 1 MB, each with its SHA-256, so a chunk that arrives damaged is sent again${jobFiles(j).length > 1 ? `; up to ${PARALLEL} files at the same time` : ''}.`))
          : h('div', { class: 'im-resume' },
            h('p', null, up.paused ? 'Paused. ' : 'This upload stopped (the page was closed or the connection broke). ',
              jobFiles(j).length > 1 ? `The server has ${bytes(uploadedOf(j))} of these files. Choose the same files again (all at once is fine) to go on from there; each goes on where it stopped.`
                : `The server has the first ${bytes(j.uploaded_bytes)}. Choose the same file again to go on from there.`),
            up.files.size && up.paused ? h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: () => { showUpErr(null); upload(S.job); } }, 'Go on') : drop)));
    }
    parts.push(upErr);
    // what failed, in words
    if (j && j.status === 'failed') {
      // a file that is not TeslaFi's among several, or no TeslaFi data in the one file: the server's code is the same
      const code = j.error?.code === 'not_a_teslafi_export' && jobFiles(j).length > 1 ? 'not_all_teslafi' : j.error?.code;
      replace(failBox, h('p', { class: 'im-fail-head' }, icon('warn', 'ico--sm'), endHead(j) || (j.checked_ms ? 'The import failed' : 'The check found a problem')),
        h('p', null, FAILURES[code] || j.error?.message || 'The server gave no reason.'),
        FAILURES[code] && j.error?.message ? h('p', { class: 'setting-note' }, 'The server says: ', j.error.message) : null,
        h('p', { class: 'setting-note' }, failTail(j)));
      failBox.hidden = false;
    } else if (j && j.status === 'ready' && j.error?.code === 'interrupted') {
      // a TeslaMate or TeslaFi import a restart cut off: back to ready, to be started again by hand
      replace(failBox, h('p', { class: 'im-fail-head' }, icon('warn', 'ico--sm'), 'Cut off by a restart'),
        h('p', null, isCan(j) ? 'The server stopped during the import. Start it again: the logs it stored are skipped, the rest are imported.'
          : 'The server stopped during the import. Start it again: what it stored is replaced, not doubled.'));
      failBox.hidden = false;
    } else { failBox.hidden = true; replace(failBox); }
    parts.push(failBox);
    replace(upBox, parts);

    // Start: possible only when checked and every car has a match
    const unmatched = S.match.filter((c) => c.match == null).length;
    // and the server has answered every choice: a match that came after the start would be refused
    const saving = j?.status === 'ready' && onTheWay().length > 0;
    const canStart = j?.status === 'ready' && !unmatched && !saving && !S.starting;
    startBtn.disabled = !canStart;
    replace(startWhy, !j ? 'Choose a file first.'
      : saving ? 'Saving where the cars go.'
      : j.status === 'ready' ? (isTf(j) && !unmatched ? 'Checked and matched: confirm the time zone and units below, then start.' : isCan(j) ? 'Checked: ready to start. Each log goes to the car of its car key.' : unmatched ? `Match ${unmatched === 1 ? 'the last imported car' : `${unmatched} imported cars`} below first.` : 'Checked and matched: ready to start.')
        : j.status === 'uploading' || j.status === 'checking' ? 'Possible once the whole file is uploaded and checked.'
          : j.status === 'importing' ? 'Running now.' : j.status === 'done' ? 'This import is done. Upload a file to import again.'
            : SAME_FILE.has(j.error?.code) || (isCan(j) && j.checked_ms) ? 'This import ended early; upload the same file again to start a new one.'
              : 'This import failed; remove it from the list and upload a good file.');
    discardBtn.disabled = !j;
    replace(discardBtn, icon('x', 'ico--sm'), j && !UNFINISHED.includes(j.status) ? 'Remove from list' : 'Discard');
    discardBtn.title = j ? null : 'There is no import to discard';
  }

  const uploadPanel = panel({ title: 'Upload', icon: 'upload', cls: 'im-upload' },
    stepsEl, upBox,
    h('div', { class: 'im-actions' }, startBtn, discardBtn, startWhy), startErr);

  /* ---------------------------------------------------------------- progress */
  const progBox = h('div', { cover: 'web.import.files.col-status' });
  function stageRow(name, what, st, detail, bar) {
    const P = { waiting: ['Waiting', 'plain'], now: ['In progress', 'live'], done: ['Done', 'ok'], failed: ['Failed', 'danger'], skipped: ['Not run', 'plain'] }[st];
    return h('li', { class: ['im-stage', `im-stage--${st}`] },
      h('div', { class: 'im-stage-head' }, h('b', null, name), h('span', { class: ['im-st', `im-st--${P[1]}`] }, P[0])),
      h('p', { class: 'im-stage-what' }, what),
      bar != null ? h('div', { class: ['bar', 'im-bar', st === 'done' && 'bar--muted'], vars: { '--w': `${bar.toFixed(1)}%` } }, h('i')) : null,
      detail ? h('p', { class: 'im-stage-detail' }, detail) : null);
  }
  // what a restart or a closed page does to an import: shown before one starts too. Its first words say whether the page
  // is needed: while a file is sent, no more once the server has it; an import that ended has no such words
  const leaveWords = (s) => (!s || s === 'uploading' ? 'Keep this page open until the upload is done. After that it is safe to leave. '
    : s === 'done' || s === 'failed' ? '' : 'Safe to leave: you can close this page or the browser while it runs. ');
  const restartNote = () => h('p', { class: 'note im-restart', cover: 'web.import.restart-note' }, icon('info', 'ico--sm'),
    ` ${leaveWords(S.job?.status)}If the server restarts, an upload goes on from the last chunk it has once you choose the file again; a check starts over (nothing was stored); a CAN export's import goes on by itself and skips the logs it has (by name and SHA-256); a TeslaMate or TeslaFi import waits for you to start it again, and what it had stored is replaced. So nothing is stored twice.`);
  function paintProgress() {
    const j = S.job;
    if (!j) {
      replace(progBox, emptyState({ icon: 'upload', title: 'No import yet', text: 'Choose a TeslaMate backup file, TeslaFi\'s data download or a Sentry Six Manager CAN export under Upload. Its upload, check and import show here as they run.' }), restartNote());
      return;
    }
    const s = j.status, failedAt = s === 'failed' ? (j.checked_ms ? 'import' : 'check') : null;
    const up1 = s === 'uploading' ? 'now' : 'done';
    const ck = s === 'uploading' ? 'waiting' : s === 'checking' ? 'now' : failedAt === 'check' ? 'failed' : 'done';
    const im = ['uploading', 'checking', 'ready'].includes(s) ? 'waiting' : s === 'importing' ? 'now' : s === 'done' ? 'done' : failedAt === 'import' ? 'failed' : 'skipped';
    const read = (st) => (st === 'now' ? `${bytes(j.bytes_read)} of ${bytes(j.bytes_total)} read (${num(pct(j.bytes_read, j.bytes_total))}%)` : null);
    const S1 = STATUS[s] || { label: s, tone: 'plain', text: '' };
    // in place: only the figures that changed are written (an event can come twice a second)
    morphChildren(progBox, [
      h('div', { class: 'im-status' }, pill(S1.label, { tone: S1.tone === 'ok' ? 'live' : S1.tone === 'danger' ? 'warm' : S1.tone, lg: true }), h('p', null, statusText(j))),
      kv([
        ['File', h('span', { class: 'mono im-name' }, j.name)],
        ['Kind', KIND_WORDS[j.kind] || KIND_WORDS[j.report?.kind] || 'known once checked'],
        ['Size', `${bytes(j.bytes_total)}${j.compression && j.compression !== 'plain' ? ` (${j.compression})` : ''}`],
        ['Started', dateTime(j.started_ms, tz)],
        ['Checked', j.checked_ms ? dateTime(j.checked_ms, tz) : DASH],
        ['Finished', j.finished_ms ? h('span', null, dateTime(j.finished_ms, tz), ' · took ', dur(j.finished_ms - j.started_ms)) : DASH],
      ]),
      h('ol', { class: 'im-stages', 'aria-label': 'State of each pass' },
        stageRow('Upload', jobFiles(j).length > 1 ? `The ${num(jobFiles(j).length)} files go to the server in chunks.` : 'The file goes to the server in chunks.', up1, up1 === 'done' ? `${bytes(j.bytes_total)} uploaded` : null, up1 === 'now' ? pct(uploadedOf(j), j.bytes_total) : null),
        stageRow('Check (pass 1)', isCan(j) ? 'Every log is read and its signature checked; nothing is stored.' : 'Every row is read and checked; nothing is stored.', ck, read(ck) || (ck === 'done' ? `Checked ${j.checked_ms ? dateTime(j.checked_ms, tz) : ''}` : null), ck === 'now' ? pct(j.bytes_read, j.bytes_total) : null),
        stageRow('Import (pass 2)', isCan(j) ? 'The logs are stored and checked as uploads are, then decoded into drives and charges.' : 'The rows are stored and the timeline is built again for the matched cars.', im, read(im) || (im === 'done' ? `Done ${dateTime(j.finished_ms, tz)}` : im === 'skipped' ? 'Not run: the check failed.' : null), im === 'now' ? pct(j.bytes_read, j.bytes_total) : null)),
      canRun(j),
      restartNote()]);
  }
  // a CAN import's run: what it does now, the logs it stored, when it last moved on, and the restarts it went on after
  function canRun(j) {
    if (!isCan(j)) return null;
    const running = j.status === 'importing' && j.phase != null;
    // not when it stopped for them, or when the server could not start it again (`resumes` counts the try)
    const resumed = j.resumes > 0 && !['too_many_interruptions', 'resume_failed'].includes(j.error?.code);
    if (!running && !resumed) return null;
    const ph = PHASES[j.phase] || [String(j.phase).replace(/_/g, ' '), ''];
    const quiet = running && j.progress_ms != null ? ctx.api.now() - j.progress_ms : null;
    return h('div', { class: 'im-can-run' },
      running ? kv([
        ['Now', h('span', { class: j.phase.startsWith('waiting') ? 'warn' : null }, ph[0]), { icon: 'pulse' }],
        ['Logs stored', j.logs_stored == null ? DASH : `${num(j.logs_stored)}${j.logs_pending ? ` (${num(j.logs_pending)} not yet taken in)` : ''}`, { icon: 'logs' }],
        ['Last moved on', j.progress_ms != null ? agoEl(j.progress_ms, tz) : DASH, { icon: 'clock' }],
      ]) : null,
      running && ph[1] ? h('p', { class: 'setting-note' }, ph[1]) : null,
      // the watchdog stops one that makes no progress for 20 minutes: said once it has been quiet for 5
      quiet != null && quiet >= 5 * 60_000 ? h('p', { class: 'setting-note warn' }, `No progress for ${dur(quiet)}. The server stops an import after 20 minutes without any.`) : null,
      resumed ? h('p', { class: 'note im-resumed' }, icon('reset', 'ico--sm'),
        h('span', null, h('b', null, `${resumedText(j.resumes)}.`), running ? ' It went on by itself and skips the logs it stored before. It goes on by itself after up to 3 restarts; at the next one it stops.'
          : j.status === 'done' ? ' It went on by itself and finished.' : ' It went on by itself.')) : null);
  }
  const progressPanel = panel({ title: 'Progress', icon: 'pulse', cls: 'im-progress', side: h('span', { class: 'im-age' }) }, progBox);

  /* ---------------------------------------------------------------- matching the cars */
  // The matches are read and sent one at a time, each once the one before it is answered. Side by side, the server
  // could take two in the other order, and an older answer drawn last would show a choice that no longer holds.
  let matchTurn = Promise.resolve();
  const inTurn = (fn) => { const p = matchTurn.then(fn); matchTurn = p.catch(() => {}); ctx.api.saving(p); return p; };
  async function loadMatch() {
    S.matchErr = null;
    const j = S.job;
    if (!j || !['checking', 'ready'].includes(j.status)) { S.match = []; return; }
    await inTurn(async () => {
      let items = [];
      try { items = (await ctx.api.get(`imports/${enc(j.id)}/cars`)).items || []; } catch (e) { if (e?.code !== 'not_checked') S.matchErr = e; }
      if (S.job?.id === j.id) S.match = items;
    });
  }
  // the choices not answered yet for the import shown (one discarded meanwhile may still have some)
  const onTheWay = () => S.matching.filter((x) => x.job === S.job?.id);
  // the cars as chosen here: a choice still on its way shows as chosen, not as the server last said
  function chosenMatch() {
    const way = new Map(onTheWay().map((x) => [x.tm_car, x.match]));
    return way.size ? S.match.map((c) => (way.has(c.tm_car) ? { ...c, match: way.get(c.tm_car) } : c)) : S.match;
  }
  function setMatch(c, value) {
    const id = S.job.id, item = { job: id, tm_car: c.tm_car, match: value };
    S.matching.push(item);
    paintUpload();   // Start waits for the answer
    return inTurn(() => sendMatch(id, item, c, value));
  }
  async function sendMatch(id, item, c, value) {
    const answered = () => { S.matching = S.matching.filter((x) => x !== item); };
    if (S.job?.id !== id) { answered(); return; }   // discarded meanwhile
    try {
      const r = await ctx.api.put(`imports/${enc(id)}/cars`, { items: [{ tm_car: c.tm_car, match: value }] });
      answered();
      if (!ctx.alive() || S.job?.id !== id) return;
      S.match = r.items || S.match;
      flash(value === 'new' ? `${c.name} will be added as a new car.` : value === 'leave_out' ? `${c.name} will be left out.` : `${c.name} goes to ${carName(value)}.`);
    } catch (e) {
      answered();
      if (!ctx.alive() || S.job?.id !== id) return;
      flash(e?.fields ? Object.values(e.fields).join(' ') : errorWords(e).text, { kind: 'error' });
    }
    paintMatch(); paintUpload(); paintReport();
  }
  const matchTable = dataTable(ctx, {
    title: 'Match the imported cars', icon: 'car', rows: [], label: 'Cars in the file and where their history goes', csvName: 'import-cars',
    note: 'Each car in the file goes to a car here, becomes a new car, or is left out. A car here with the same VIN prefix (the first 11 characters, the same for every car of a model and factory year) is chosen at first. One car here takes at most one imported car.',
    columns: [
      { key: 'name', label: 'In the file', sort: true, render: (c) => h('span', { class: 'row im-car' }, h('b', null, c.name), h('span', { class: 'mono faint' }, `#${c.tm_car}`)), csv: (c) => c.name },
      { key: 'vin_prefix', label: 'VIN prefix', sort: true, render: (c) => h('span', { class: 'mono' }, c.vin_prefix) },
      { key: 'drives', label: 'Drives', num: true, sort: true, render: (c) => cnt(c.drives) },
      { key: 'charges', label: 'Charges', num: true, sort: true, render: (c) => cnt(c.charges) },
      { key: 'first_ms', label: 'History', sort: true, render: (c) => `${date(c.first_ms, tz)} – ${date(c.last_ms, tz)}`, csv: false },
      { key: 'match', label: 'Goes to', csv: (c) => c.match ?? 'not chosen', render: (c) => {
        const taken = new Set(chosenMatch().filter((x) => x.tm_car !== c.tm_car && x.match && x.match !== 'new' && x.match !== 'leave_out').map((x) => x.match));
        // sold cars last, in a "Sold cars" group, unless chosen or suggested (same VIN prefix)
        const carOpts = soldParts(S.cars, [c.match, c.suggested]);
        const carOpt = (x) => h('option', { value: x.id, selected: c.match === x.id, disabled: taken.has(x.id) }, `${x.name}${x.id === c.suggested ? ' (same VIN prefix)' : ''}${taken.has(x.id) ? ' (taken)' : ''}`);
        const sel = h('select', { class: 'input select im-select', 'aria-label': `Where ${c.name}'s history goes`, disabled: S.starting || (S.job?.status !== 'ready' && S.job?.status !== 'checking'),
          onchange: () => setMatch(c, sel.value) },
        c.match == null ? h('option', { value: '', selected: true, disabled: true }, 'Choose…') : null,
        carOpts.main.map(carOpt),
        h('option', { value: 'new', selected: c.match === 'new' }, 'Add as a new car'),
        h('option', { value: 'leave_out', selected: c.match === 'leave_out' }, 'Leave out'),
        soldOptions(carOpts.sold, carOpt));
        return h('div', { class: 'row im-goes' }, sel,
          c.match && c.match !== 'new' && c.match !== 'leave_out' ? h('a', { class: 'link', href: buildUrl('settings-cars', { car: c.match }) }, 'Car settings') : null,
          c.suggested && c.match === c.suggested ? tag('VIN match', 'live') : null,
          c.match == null ? tag('not chosen', 'warm') : null);
      } },
    ],
    csv: { columns: [
      { label: 'Car number in the file', value: (c) => c.tm_car },
      { label: 'In the file', value: (c) => c.name },
      { label: 'VIN prefix', value: (c) => c.vin_prefix },
      { label: 'Drives (count)', value: (c) => c.drives },
      { label: 'Charges (count)', value: (c) => c.charges },
      { label: `History from (ISO 8601, ${tz})`, value: (c) => toIsoZoned(c.first_ms, tz) },
      { label: `History to (ISO 8601, ${tz})`, value: (c) => toIsoZoned(c.last_ms, tz) },
      { label: 'Goes to', value: (c) => (c.match === 'new' ? 'a new car' : c.match === 'leave_out' ? 'left out' : c.match ? carName(c.match) : 'not chosen') },
      { label: 'Goes to (car id)', value: (c) => c.match ?? '' },
    ] },
    empty: () => emptyState({ icon: 'car', title: 'No cars to match yet', text: 'The cars in the file are known once the whole file is uploaded.' }),
  });
  const matchWrap = h('div', { class: 'im-match' }, matchTable.el);
  function paintMatch() {
    const show = S.job && ['checking', 'ready'].includes(S.job.status) && !isCan(S.job);
    matchWrap.hidden = !show;
    if (show) matchTable.setRows(chosenMatch());
    paintTfStep();
    paintCurrency();
  }

  /* ---------------------------------------------------------------- TeslaFi: the time zone and units */
  // TeslaFi writes local wall time without a zone and keeps the owner's display units: the check read the file in
  // the zone and units it says (report.time_zone, report.units); the owner confirms or changes them before Start.
  const tfZoneId = 'im-tf-zone';
  const tfZone = h('input', { class: 'input', id: tfZoneId, type: 'text', list: 'im-tf-zones', autocomplete: 'off', spellcheck: 'false', placeholder: 'America/Chicago', 'aria-describedby': 'im-tf-zone-hint im-tf-err' });
  const tfZones = h('datalist', { id: 'im-tf-zones' }, ZONES.map((z) => h('option', { value: z })));
  const tfDist = h('select', { class: 'select', id: 'im-tf-dist' }, h('option', { value: 'mi' }, 'Miles'), h('option', { value: 'km' }, 'Kilometres'));
  const tfTemp = h('select', { class: 'select', id: 'im-tf-temp' }, h('option', { value: 'c' }, '°C'), h('option', { value: 'f' }, '°F'));
  const tfErr = h('p', { class: 'form-error', id: 'im-tf-err', role: 'alert', hidden: true });
  const tfFound = h('div', { class: 'im-tf-found' });
  const tfBox = h('section', { class: 'panel panel-pad im-tf', id: 'teslafi-step', 'aria-label': 'Time zone and units of the TeslaFi data', hidden: true },
    h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon('clock'), 'Time zone and units')),
    h('p', { class: 'note' }, 'TeslaFi writes times without their zone, and some of its columns in the units you chose there. Take both from TeslaFi\'s own settings (Settings, Account) as they were when the data was recorded. A wrong zone moves every drive by hours; importing the files again with the right one replaces what this import stores.'),
    tfFound,
    h('div', { class: 'im-tf-fields' },
      h('div', { class: 'form-row im-tf-zone' }, h('label', { class: 'form-label', for: tfZoneId }, 'Time zone'), tfZone, tfZones,
        h('p', { class: 'form-hint', id: 'im-tf-zone-hint' }, 'An IANA name, such as America/Chicago or Europe/Berlin. Type to find one.')),
      h('div', { class: 'form-row' }, h('label', { class: 'form-label', for: 'im-tf-dist' }, 'Distance in'), tfDist),
      h('div', { class: 'form-row' }, h('label', { class: 'form-label', for: 'im-tf-temp' }, 'Temperature in'), tfTemp)),
    tfErr);
  let tfFor = null;
  tfZone.addEventListener('input', () => { tfErr.hidden = true; tfZone.removeAttribute('aria-invalid'); });
  function paintTfStep() {
    const j = S.job;
    const show = !!j && isTf(j) && j.status === 'ready';
    tfBox.hidden = !show;
    if (!show) return;
    const rep = j.report || {};
    const zone = rep.time_zone || {}, u = rep.units || {};
    // fill the boxes once per job, so a choice typed here is not overwritten by a refresh
    if (tfFor !== j.id) {
      tfFor = j.id;
      const car = S.match.find((c) => c.match && c.match !== 'new' && c.match !== 'leave_out');
      settled(tfZone, zone.from === 'default' && car ? (S.cars.find((c) => c.id === car.match)?.time_zone || zone.name || '') : zone.name || '');
      settled(tfDist, u.distance === 'km' ? 'km' : 'mi');
      settled(tfTemp, u.temperature === 'f' ? 'f' : 'c');
    }
    replace(tfFound, h('p', { class: 'im-tf-said' }, 'The check read it in ', h('b', null, zone.name || 'the server\'s zone'), ` (${FROM_WORDS[zone.from] || zone.from || 'not said'}), distances in `,
      h('b', null, u.distance === 'km' ? 'kilometres' : 'miles'), ` (${FROM_WORDS[u.distance_from] || 'not said'}), temperatures in `, h('b', null, u.temperature === 'f' ? '°F' : '°C'), ` (${FROM_WORDS[u.temperature_from] || 'not said'}).`,
      zone.dst_repeated_rows ? ` ${num(zone.dst_repeated_rows)} rows fall in an hour the clocks went back; they are read in their order.` : ''));
  }
  /** Start's body for a TeslaFi import, or null (and the reason shown) when the zone is not one. */
  function tfChoice() {
    const z = tfZone.value.trim();
    // (the list is the browser's own names only: another name of a zone, such as Asia/Kolkata or Etc/UTC, is one too)
    if (!isValidZone(z)) {
      tfErr.hidden = false; replace(tfErr, icon('warn'), z ? `${z} is not a time zone this browser knows. Pick one from the list, such as America/Chicago.` : 'Choose the time zone TeslaFi shows its times in.');
      tfZone.setAttribute('aria-invalid', 'true'); tfZone.focus();
      return null;
    }
    return { time_zone: z, distance_unit: tfDist.value, temperature_unit: tfTemp.value };
  }

  /* ---------------------------------------------------------------- TeslaMate: the currency of its costs */
  // TeslaMate keeps amounts without a currency: asked before Start, and once more of an import that is done and was
  // started without one (its charges keep the amounts, the kept upload has the prices of its places)
  const curInput = h('input', { class: 'input', id: 'im-cur', type: 'text', maxlength: '3', autocomplete: 'off', autocapitalize: 'characters', spellcheck: 'false', 'aria-describedby': 'im-cur-hint im-cur-err' });
  const curErr = h('p', { class: 'form-error', id: 'im-cur-err', role: 'alert', hidden: true });
  const curNote = h('p', { class: 'note' });
  const curHint = h('p', { class: 'form-hint', id: 'im-cur-hint' });
  const curBtn = h('button', { class: 'btn btn--primary', type: 'button', hidden: true, onclick: () => tellCurrency() }, 'Save the currency');
  const curBox = h('section', { class: 'panel panel-pad im-tf', id: 'teslamate-currency', 'aria-label': 'Currency of TeslaMate\'s costs', hidden: true },
    h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon('bolt'), 'Currency of TeslaMate\'s costs')),
    curNote,
    h('div', { class: 'im-tf-fields' }, h('div', { class: 'form-row' }, h('label', { class: 'form-label', for: 'im-cur' }, 'Currency'), curInput, curHint)),
    curErr, curBtn);
  let curFor = null, curTyped = false, curAsked = null, curCar = null, curWaits = null;
  curInput.addEventListener('input', () => { curTyped = true; curErr.hidden = true; curInput.removeAttribute('aria-invalid'); });
  function paintCurrency() {
    const j = S.job, done = j?.status === 'done';
    if (isTm(j) && done && j.currency === null) askCurrency(j);
    const waits = done && curWaits?.id === j.id ? curWaits : null;
    const show = isTm(j) && (j.status === 'ready' || (!!waits && j.currency === null));
    curBox.hidden = !show;
    if (!show) return;
    if (curFor !== j.id) { curFor = j.id; curTyped = false; curCar = null; settled(curInput, ''); curErr.hidden = true; curInput.removeAttribute('aria-invalid'); }
    curBtn.hidden = !done;
    replace(curNote, done
      ? `TeslaMate keeps its costs without a currency, and this import was not told one. ${waits.charges ? `${nOf(waits.charges, 'charge')} came with a cost that is not shown for want of it. ` : ''}Say it once: the charges get the costs TeslaMate had, and its places their prices. A cost or a price you typed here stays.`
      : 'TeslaMate keeps the costs of your charges and the prices of your places without a currency. Say which one they are in, and they come with the import.');
    replace(curHint, done ? 'Three letters, such as USD or EUR.' : 'Three letters, such as USD or EUR. Left empty, the costs and the place prices are not imported; you can say the currency later.');
    prefillCurrency(j);
  }
  // the currency of the default price of a car the backup goes to, while nothing was typed
  async function prefillCurrency(j) {
    const to = [...S.match, ...(j.report?.cars || [])].map((c) => c.match).find((m) => S.cars.some((c) => c.id === m));
    if (!to || to === curCar || curTyped) return;
    curCar = to;
    const s = await ctx.api.get(`cars/${enc(to)}/settings`).catch(() => null);
    const cur = s?.default_price_per_kwh?.currency;
    if (ctx.alive() && cur && !curTyped && curFor === j.id && curCar === to) settled(curInput, cur);
  }
  /** Asks once per import whether a done one lacks its currency (costs not shown, or places it may have a price for). */
  async function askCurrency(j) {
    if (curAsked === j.id) return;
    curAsked = j.id;
    const r = await ctx.api.get(`imports/${enc(j.id)}/currency`).catch(() => null);
    if (!r || !ctx.alive() || S.job?.id !== j.id) return;
    if (r.charges || (!r.currency && j.report?.tables?.geofences?.read)) { curWaits = { id: j.id, charges: r.charges }; paintCurrency(); }
  }
  /** The currency typed as Start takes it: `{}` when left empty, null (and the reason shown) when it is not one. */
  function curChoice() {
    const c = curInput.value.trim().toUpperCase();
    if (!c) return {};
    if (/^[A-Z]{3}$/.test(c)) return { currency: c };
    curError('A currency has three letters, such as USD or EUR.');
    return null;
  }
  function curError(why) {
    curErr.hidden = false; replace(curErr, icon('warn'), why);
    curInput.setAttribute('aria-invalid', 'true'); curInput.focus();
  }
  async function tellCurrency() {
    const j = S.job, body = curChoice();
    if (!j || !body) return;
    if (!body.currency) { curError('Type the currency, such as USD or EUR.'); return; }
    curBtn.disabled = true;
    try {
      const r = await ctx.api.post(`imports/${enc(j.id)}/currency`, body);
      if (!ctx.alive()) return;
      setJob({ id: j.id, currency: r.currency });
      settled(curInput);
      flash(`Saved. The costs and place prices of ${j.name} go in now, in ${r.currency}.`);
    } catch (e) {
      if (!ctx.alive()) return;
      curError(e?.fields?.currency || errorWords(e).text);
    } finally { curBtn.disabled = false; }
    paintCurrency();
  }

  /* ---------------------------------------------------------------- report */
  const reportBox = h('div', { class: 'im-report' });
  const skipBox = h('div', { class: 'im-skip', role: 'note', cover: 'web.import.rejected-count' });
  // old charges or states TeslaMate never ended, imported ending at their last reading (in read and imported,
  // not skipped): a column only while some table has them
  const closedCol = { key: 'closed', label: 'Closed', num: true, sort: true, title: 'Never ended in TeslaMate: imported ending at their last reading',
    render: (r) => (r.closed == null ? gap() : r.closed ? num(r.closed) : h('span', { class: 'faint' }, '0')) };
  const tableCols = [
    { key: 'order', label: 'Table', sort: true, value: (r) => r.order, render: (r) => { const d = (r.tf ? TF_TABLES[r.name]?.[1] : TABLES[r.name]?.[1]) || null; const n = r.tf ? TF_TABLES[r.name]?.[0] || tableName(r.name) : tableName(r.name); return h('span', { class: 'im-tname' }, h('b', null, n), d ? tip(d, n) : null); }, csv: (r) => r.name },
    { key: 'read', label: 'Read', num: true, sort: true, render: (r) => cnt(r.read) },
    { key: 'imported', label: 'Imported', num: true, sort: true, value: (r) => (S.report?.imported ? r.imported : r.would),
      render: (r) => (S.report?.imported ? cnt(r.imported) : r.would == null ? gap() : h('span', { class: 'faint', title: 'From the check: what the import would store' }, num(r.would), ' to import')), csv: (r) => (S.report?.imported ? r.imported : r.would) },
    closedCol,
    { key: 'skipped', label: 'Skipped', num: true, sort: true, render: (r) => (r.skipped == null ? gap() : r.skipped ? h('span', { class: 'warn' }, num(r.skipped)) : h('span', { class: 'faint' }, '0')) },
    { key: 'bad', label: 'Values cleared', render: (r) => (r.bad.length ? r.bad.map(([col, n]) => h('span', { class: 'im-badval' }, h('span', { class: 'mono' }, col), ` ${num(n)}`)) : h('span', { class: 'faint' }, 'none')),
      csv: (r) => r.bad.map(([c, n]) => `${c}:${n}`).join('; ') },
  ];
  let tablesSort = { key: 'order', dir: 'asc' };
  const tablesTable = dataTable(ctx, {
    title: 'Rows per table', icon: 'book', rows: [], csvName: 'import-report-tables', label: 'Rows read, imported and skipped per table',
    note: 'Counts only: the report never keeps row values or positions.',
    sort: { key: 'order', dir: 'asc' }, keepSort: false,
    columns: tableCols, onSort: (o) => { tablesSort = o; },
    csv: { get columns() {
      const done = !!S.report?.imported;
      return [
        { label: 'Table (TeslaMate name)', value: (r) => r.name },
        { label: 'Table', value: (r) => tableName(r.name) },
        { label: 'Read (rows)', value: (r) => r.read },
        done ? { label: 'Imported (rows)', value: (r) => r.imported } : { label: 'To import (rows, not stored yet)', value: (r) => r.would },
        ...(tableCols.includes(closedCol) ? [{ label: 'Closed at last reading (rows)', value: (r) => r.closed ?? '' }] : []),
        { label: 'Skipped (rows)', value: (r) => r.skipped },
        { label: 'Values cleared (column: rows)', value: (r) => r.bad.map(([c, n]) => `${c}: ${n}`).join('; ') },
      ];
    } },
    empty: () => emptyState({ icon: 'book', title: 'No report yet', text: 'The report appears once the whole file has been checked.' }),
  });
  function setTableRows(rows) {
    const on = rows.some((r) => r.closed), at = tableCols.indexOf(closedCol);
    if (on && at < 0) tableCols.splice(tableCols.findIndex((c) => c.key === 'imported') + 1, 0, closedCol);
    if (!on && at >= 0) tableCols.splice(at, 1);
    if (!on && tablesSort.key === 'closed') tablesSort = { key: 'order', dir: 'asc' };
    tablesTable.setSortKey(tablesSort);
    tablesTable.setRows(rows);
  }
  const reasonsTable = dataTable(ctx, {
    title: 'Why rows were skipped', icon: 'warn', rows: [], csvName: 'import-report-skipped', label: 'Skipped rows by reason',
    cover: 'web.import.rejected.col-reason', sort: { key: 'n', dir: 'desc' },
    columns: [
      { key: 'table', label: 'Table', sort: true, render: (r) => (r.table === 'polls' ? 'TeslaFi polls' : tableName(r.table)), csv: (r) => r.table },
      { key: 'reason', label: 'Reason', cls: 'card-wide', sort: true, render: (r) => h('span', { class: 'im-tname' }, h('b', null, reasonWords(r.reason)[0]), reasonWords(r.reason)[1] ? tip(reasonWords(r.reason)[1], reasonWords(r.reason)[0]) : null), csv: (r) => reasonWords(r.reason)[0] },
      { key: 'code', label: 'Code', render: (r) => h('span', { class: 'mono faint' }, r.reason), csv: (r) => r.reason },
      { key: 'n', label: 'Rows', num: true, sort: true, render: (r) => num(r.n), csv: { label: 'Skipped (rows)', value: (r) => r.n } },
    ],
    empty: () => emptyState({ icon: 'check', title: 'No row was skipped', text: 'Every row of the file passed its checks.' }),
  });
  // per car: rows read, imported (or to import) and skipped over every table, so a skipped count leads to a car
  const goesTo = (m) => (m === 'new' ? 'a new car' : m === 'leave_out' ? 'left out' : m ? carName(m) : 'not matched yet');
  const carsTable = dataTable(ctx, {
    title: 'Rows per car', icon: 'car', rows: [], csvName: 'import-report-cars', label: 'Rows read, imported and skipped per imported car',
    cover: 'web.import.rejected-count',
    note: 'Each car\'s rows over every table. Places (geofences) belong to no car, so they count only in Rows per table.',
    sort: { key: 'tm_car', dir: 'asc' },
    columns: [
      { key: 'tm_car', label: 'In the file', sort: true, render: (c) => h('span', { class: 'row im-car' }, h('b', null, c.name || `Car ${c.tm_car}`), h('span', { class: 'mono faint' }, `#${c.tm_car}`)) },
      { key: 'match', label: 'Went to', sort: true, value: (c) => goesTo(c.match), render: (c) => (c.match && c.match !== 'new'
        ? h('a', { class: 'link', href: buildUrl('car', { car: c.match }) }, carName(c.match))
        : h('span', { class: c.match ? null : 'warn' }, goesTo(c.match))) },
      { key: 'read', label: 'Read', num: true, sort: true, render: (c) => cnt(c.read) },
      { key: 'imported', label: 'Imported', num: true, sort: true, value: (c) => (S.report?.imported ? c.imported : less(c.read, rowsOf(c.skipped))),
        render: (c) => (S.report?.imported ? cnt(c.imported) : c.read == null ? gap() : h('span', { class: 'faint', title: 'From the check: what the import would store' }, num(less(c.read, rowsOf(c.skipped))), ' to import')) },
      { key: 'skipped', label: 'Skipped', num: true, sort: true, value: (c) => rowsOf(c.skipped),
        render: (c) => (c.skipped == null ? gap() : rowsOf(c.skipped) ? h('span', { class: 'warn' }, num(rowsOf(c.skipped))) : h('span', { class: 'faint' }, '0')) },
      { key: 'why', label: 'Why skipped', cls: 'card-wide', render: (c) => {
        const e = Object.entries(c.skipped || {}).filter(([, n]) => n);
        return e.length ? h('span', { class: 'im-whys' }, e.map(([k, n]) => h('span', { class: 'im-badval', title: reasonWords(k)[1] }, reasonWords(k)[0], ` ${num(n)}`))) : c.skipped ? h('span', { class: 'faint' }, 'none') : gap();
      } },
      { key: 'drives', label: 'Drives', num: true, sort: true, render: (c) => cnt(c.drives) },
      { key: 'charges', label: 'Charges', num: true, sort: true, render: (c) => cnt(c.charges) },
    ],
    csv: { get columns() {
      const done = !!S.report?.imported;
      return [
        { label: 'Car number in the file', value: (c) => c.tm_car },
        { label: 'In the file', value: (c) => c.name || '' },
        { label: 'Went to', value: (c) => goesTo(c.match) },
        { label: 'Went to (car id)', value: (c) => (c.match && c.match !== 'new' ? c.match : '') },
        { label: 'Read (rows; empty when the file has none)', value: (c) => c.read },
        done ? { label: 'Imported (rows)', value: (c) => c.imported } : { label: 'To import (rows, not stored yet)', value: (c) => less(c.read, rowsOf(c.skipped)) },
        { label: 'Skipped (rows)', value: (c) => rowsOf(c.skipped) },
        { label: 'Skipped by reason (reason: rows)', value: (c) => Object.entries(c.skipped || {}).map(([k, n]) => `${reasonWords(k)[0]}: ${n}`).join('; ') },
        { label: 'Drives (count)', value: (c) => c.drives },
        { label: 'Charges (count)', value: (c) => c.charges },
      ];
    } },
    empty: () => emptyState({ icon: 'car', title: 'No cars in the report', text: 'The report lists each car of the file once the whole file has been checked.' }),
  });
  // several files in one import (TeslaFi): what each one gave
  const filesTable = dataTable(ctx, {
    title: 'Files', icon: 'logs', rows: [], csvName: 'import-report-files', label: 'Rows read, used and skipped per uploaded file',
    note: 'Each uploaded file, in the order it went up.',
    sort: { key: 'order', dir: 'asc' },
    columns: [
      { key: 'order', label: 'File', sort: true, value: (u) => u.order, render: (u) => h('span', { class: 'mono im-name' }, u.name), csv: { label: 'File', value: (u) => u.name } },
      { key: 'rows_read', label: 'Rows read', num: true, sort: true, render: (u) => cnt(u.rows_read) },
      { key: 'rows_used', label: 'Used', num: true, sort: true, render: (u) => cnt(u.rows_used) },
      { key: 'rows_skipped', label: 'Skipped', num: true, sort: true, render: (u) => (u.rows_skipped == null ? gap() : u.rows_skipped ? h('span', { class: 'warn' }, num(u.rows_skipped)) : h('span', { class: 'faint' }, '0')) },
    ],
    empty: () => emptyState({ icon: 'logs', title: 'One file', text: 'The import was one file; Rows per table counts it.' }),
  });
  // what became of the rows skipped and of the others: after an import, and after a check, which has stored nothing
  const skippedText = (n, one, many, done) => `${num(n)} ${n === 1 ? one : many} ${done ? (n === 1 ? 'was' : 'were') : 'will be'} skipped.`;
  const skipRest = (one, done) => (done ? ` Skipping a ${one} did not stop the import; every other ${one} is in.` : ` Skipping a ${one} does not stop the import; every other ${one} goes in.`);
  function paintReport() {
    const j = S.job, rep = j?.report || null;
    S.report = rep;
    canWrap.hidden = true;
    if (rep && rep.kind === CAN) { paintCanReport(rep); return; }
    if (rep && rep.kind === TF) { paintTfReport(rep); return; }
    if (!rep) {
      replace(reportBox, emptyState({ icon: 'book', title: j ? 'No report yet' : 'No import yet', text: j ? 'The report appears once the whole file has been checked (pass 1).' : 'Each import gets a report: rows read, imported and skipped per table, and why.' }));
      skipBox.hidden = true;
      setTableRows([]); reasonsTable.setRows([]); carsTable.setRows([]); filesTable.setRows([]);
      reportTables.hidden = true; carsWrap.hidden = true; filesWrap.hidden = true;
      return;
    }
    // a car left out is not in the report (the server leaves it out too): no row, not in a count
    const out = new Set(S.match.filter((c) => c.match === 'leave_out').map((c) => String(c.tm_car)));
    const cars = counted(rep.cars).filter((c) => !out.has(String(c.tm_car)));
    const uploads = Array.isArray(rep.uploads) ? rep.uploads : [];
    reportTables.hidden = false; carsWrap.hidden = !cars.length; filesWrap.hidden = !uploads.length;
    const names = Object.keys(rep.tables || {});
    const rows = names.map((name, i) => {
      const t = rep.tables[name] || {};
      const skipped = rowsOf(t.skipped);
      return { name, order: i, read: t.read ?? null, imported: t.imported ?? null, would: less(t.read, skipped), skipped, closed: t.closed_at_last_reading ?? null, bad: Object.entries(t.bad_values || {}).filter(([, n]) => n != null) };
    });
    const closed = rows.filter((r) => r.closed).map((r) => {
      const [one, many] = { charging_processes: ['charge', 'charges'], states: ['state', 'states'] }[r.name] || ['row', 'rows'];
      return `${num(r.closed)} ${r.closed === 1 ? one : many} TeslaMate never ended ${rep.imported ? (r.closed === 1 ? 'was' : 'were') : 'will be'} taken, ending at ${r.closed === 1 ? 'its' : 'their'} last reading.`;
    });
    const reasons = names.flatMap((name) => Object.entries(rep.tables[name]?.skipped || {}).filter(([, n]) => n != null).map(([reason, n]) => ({ table: name, reason, n })));
    const tot = { read: sumOf(rows.map((r) => r.read)), imp: sumOf(rows.map((r) => (rep.imported ? r.imported : r.would))),
      sk: sumOf(rows.map((r) => r.skipped)), bad: sumOf(rows.flatMap((r) => r.bad.map(([, n]) => n))) };
    replace(reportBox,
      h('p', { class: 'im-report-what' }, rep.imported ? 'What the import stored.' : 'From the check: what the import will store. Nothing is stored yet.', ...closed.map((c) => ` ${c}`)),
      figures([
        metric('Rows read', figNum(tot.read), null, { explain: 'Every row of every table the import uses' }),
        metric(rep.imported ? 'Rows imported' : 'Rows to import', figNum(tot.imp), null, { explain: rep.imported ? 'Stored and marked as imported' : 'Read minus skipped' }),
        metric('Rows skipped', figNum(tot.sk), null, { explain: tot.sk ? 'Each with its reason below' : tot.sk == null ? null : 'None: every row passed' }),
        metric('Values cleared', figNum(tot.bad), null, { explain: 'A value out of range was left blank; the row was kept' }),
        metric('History from', rep.span?.from_ms != null ? date(rep.span.from_ms, tz) : null, null, { size: 'sm', why: 'The file holds no dated rows', explain: rep.span?.from_ms != null ? `to ${date(rep.span.to_ms, tz)}: ${dur(rep.span.to_ms - rep.span.from_ms)} of ${rep.kind === 'teslafi' ? 'TeslaFi' : 'TeslaMate'} history` : null }),
      ], 'im-figs'));
    skipBox.hidden = !tot.sk;
    replace(skipBox, icon('warn', 'ico--sm'), h('div', null,
      h('p', null, h('b', null, skippedText(tot.sk, 'row', 'rows', rep.imported)), skipRest('row', rep.imported)),
      h('p', null, 'A drive or charge built around a skipped row can come out a little short (fewer track points, no energy figure). The report keeps only how many rows were skipped and why, never what they held, so it is still here after a restart.')));
    setTableRows(rows);
    reasonsTable.setRows(reasons);
    carsTable.setRows(cars);
    filesTable.setRows(uploads.map((u, i) => ({ ...u, order: i })));
  }
  /* ---------------------------------------------------------------- TeslaFi's report */
  function paintTfReport(rep) {
    reportTables.hidden = false; carsWrap.hidden = !(rep.cars || []).length;
    const uploads = Array.isArray(rep.uploads) ? rep.uploads : [];
    filesWrap.hidden = uploads.length < 2;
    filesTable.setRows(uploads.map((u, i) => ({ ...u, order: i })));
    const rws = rep.rows || {}, f = rep.found || {};
    const sk = rowsOf(rws.skipped);
    const rows = Object.entries(rep.tables || {}).map(([name, t], i) => ({ name, order: i, read: t.read, imported: t.imported, would: t.found ?? (t.read - rowsOf(t.skipped)), skipped: rowsOf(t.skipped), bad: [], tf: true }));
    const reasons = Object.entries(rws.skipped || {}).filter(([, n]) => n).map(([reason, n]) => ({ table: 'polls', reason, n }));
    const u = rep.units || {}, z = rep.time_zone || {};
    replace(reportBox,
      h('p', { class: 'im-report-what' }, rep.imported ? 'What the import stored from TeslaFi\'s polls.' : 'From the check: what the import will store. Nothing is stored yet.'),
      figures([
        metric('Polls read', num(rws.read), null, { explain: `${num(rep.files)} ${rep.files === 1 ? 'file' : 'files'}, ${bytes(rep.unpacked_bytes)}` }),
        metric('Polls used', num(rws.used), null, { explain: sk ? `${num(sk)} skipped, each with its reason below` : 'None skipped' }),
        metric(rep.imported ? 'Drives and charges' : 'Drives and charges found', `${num(f.drives)} ${f.drives === 1 ? 'drive' : 'drives'}, ${num(f.charges)} ${f.charges === 1 ? 'charge' : 'charges'}`, null, { explain: `${num(f.positions)} positions, ${num(f.states)} state spells, ${num(f.updates)} updates` }),
        metric('Read in', z.name || DASH, null, { size: 'sm', explain: `${u.distance === 'km' ? 'km' : 'miles'} and ${u.temperature === 'f' ? '°F' : '°C'}${z.from ? ` · zone ${FROM_WORDS[z.from] || z.from}` : ''}` }),
        metric('History from', rep.span?.from_ms ? date(rep.span.from_ms, tz) : null, null, { size: 'sm', why: 'No poll was used', explain: rep.span?.from_ms ? `to ${date(rep.span.to_ms, tz)}` : null }),
      ], 'im-figs'),
      Object.keys(rep.files_skipped || {}).length ? h('p', { class: 'setting-note' }, 'Files passed over: ', Object.entries(rep.files_skipped).map(([n, why]) => `${n} (${why})`).join('; '), '.') : null,
      (rep.warnings || []).length ? h('ul', { class: 'im-warn-list' }, rep.warnings.map((w) => h('li', { class: 'warn' }, icon('warn', 'ico--sm'), ' ', w))) : null,
      rep.time_zone_corrected ? h('p', { class: 'setting-note' }, `Times corrected from ${rep.time_zone_corrected.from} to ${rep.time_zone_corrected.to} on ${date(rep.time_zone_corrected.at_ms, tz)}: an older version read them as UTC, so they were hours off.`, (rep.time_zone_corrected.gaps || []).length ? ` The month imported before them may lack a few hours at its end (the older version cut them off): import that month again to bring them back.` : ' Nothing needs importing again.') : null,
      f.replaced || f.read_again ? h('p', { class: 'setting-note' }, f.replaced ? `${num(f.replaced)} halves of drives or charges over a month's end were joined. ` : '', f.read_again ? `${num(f.read_again)} stretches imported before were read again and replaced.` : '') : null,
      rep.missing_columns?.length ? h('p', { class: 'setting-note' }, 'Columns not in the files (read as empty): ', rep.missing_columns.join(', '), '.') : null);
    skipBox.hidden = !sk;
    replace(skipBox, icon('warn', 'ico--sm'), h('div', null,
      h('p', null, h('b', null, skippedText(sk, 'poll', 'polls', rep.imported)), skipRest('poll', rep.imported)),
      h('p', null, 'The report keeps only how many polls were skipped and why, never what they held.')));
    setTableRows(rows);
    reasonsTable.setRows(reasons);
    // a car's polls: read, stored and skipped as its own `tables.positions` says (a report without it, with one
    // car: the file's own counts; else not known, never "all imported")
    const one = (rep.cars || []).length === 1 ? { imported: rep.rows?.used ?? null, skipped: rep.rows?.skipped ?? null } : null;
    carsTable.setRows((rep.cars || []).map((c) => {
      const p = c.tables?.positions || one;
      return { ...c, read: c.rows, imported: rep.imported && p ? p.imported ?? null : null, skipped: c.rows == null || !p ? null : p.skipped || {} };
    }));
  }
  /* ---------------------------------------------------------------- a CAN export's report */
  const keyStatus = (k) => KEY_STATUS[k.status] || [k.status, 'plain'];
  const keysTable = dataTable(ctx, {
    title: 'Logs per car key', icon: 'car', rows: [], csvName: 'import-can-keys', label: 'Logs read, imported, already here and refused per car key',
    note: 'A car key is the CAN Bridge\'s install on one car. A key a car has goes to that car; a new key gets a car the way a new key\'s first upload does (Settings → Cars).',
    sort: { key: 'key', dir: 'asc' },
    columns: [
      { key: 'key', label: 'Car key', sort: true, render: (k) => h('span', { class: 'mono' }, k.key) },
      { key: 'car', label: 'Goes to', sort: true, value: (k) => k.car_name || keyStatus(k)[0],
        render: (k) => (k.car ? h('a', { class: 'link', href: buildUrl('car', { car: k.car }) }, k.car_name || k.car) : tag(keyStatus(k)[0], keyStatus(k)[1])),
        csv: (k) => k.car_name || keyStatus(k)[0] },
      { key: 'logs', label: 'Logs', num: true, sort: true, render: (k) => num(k.logs) },
      { key: 'imported', label: 'Imported', num: true, sort: true, value: (k) => (S.report?.imported ? k.imported : k.logs - k.already_here - k.refused),
        render: (k) => (S.report?.imported ? num(k.imported) : h('span', { class: 'faint', title: 'From the check: what the import would store' }, num(k.logs - k.already_here - k.refused), ' to import')) },
      { key: 'already_here', label: 'Already here', num: true, sort: true, render: (k) => num(k.already_here) },
      { key: 'refused', label: 'Refused', num: true, sort: true, render: (k) => (k.refused ? h('span', { class: 'warn' }, num(k.refused)) : h('span', { class: 'faint' }, '0')) },
      { key: 'chain', label: 'Chain', value: (k) => (k.chain_gaps || 0) + (k.chain_forks || 0),
        render: (k) => (k.chain_gaps || k.chain_forks
          ? h('span', { class: 'warn', title: 'Like a live upload: a gap is a log the chain names that is not here; a fork two logs at one place' }, [k.chain_gaps ? `${num(k.chain_gaps)} gap${k.chain_gaps === 1 ? '' : 's'}` : null, k.chain_forks ? `${num(k.chain_forks)} fork${k.chain_forks === 1 ? '' : 's'}` : null].filter(Boolean).join(', '))
          : h('span', { class: 'faint' }, 'whole')),
        csv: (k) => `${k.chain_gaps || 0} gaps, ${k.chain_forks || 0} forks` },
      { key: 'first_ms', label: 'Logs from', sort: true, render: (k) => (k.first_ms ? `${date(k.first_ms, tz)} – ${date(k.last_ms, tz)}` : DASH), csv: false },
    ],
    empty: () => emptyState({ icon: 'car', title: 'No car keys', text: 'The zip holds no CAN Bridge log.' }),
  });
  const refusedTable = dataTable(ctx, {
    title: 'Refused logs', icon: 'warn', rows: [], csvName: 'import-can-refused', label: 'Logs that were refused, with why',
    note: 'A refused log is never stored: only logs signed by the car\'s CAN Bridge and unchanged since are taken. The first 100 are named; all are counted.',
    sort: { key: 'name', dir: 'asc' },
    columns: [
      { key: 'name', label: 'Log', sort: true, render: (r) => h('span', { class: 'mono im-name' }, r.name) },
      { key: 'reason', label: 'Why', cls: 'card-wide', sort: true, render: (r) => h('span', { class: 'im-tname' }, h('b', null, canReason(r.reason)[0]), canReason(r.reason)[1] ? tip(canReason(r.reason)[1], canReason(r.reason)[0]) : null), csv: (r) => canReason(r.reason)[0] },
      { key: 'code', label: 'Code', render: (r) => h('span', { class: 'mono faint' }, r.reason), csv: (r) => r.reason },
    ],
    empty: () => emptyState({ icon: 'check', title: 'No log was refused', text: 'Every log of the zip is signed by its car\'s CAN Bridge and unchanged since.' }),
  });
  const canWrap = h('div', { class: 'im-col im-can', hidden: true }, keysTable.el, refusedTable.el);
  function paintCanReport(rep) {
    const L = rep.logs || {};
    reportTables.hidden = true; carsWrap.hidden = true; filesWrap.hidden = true; canWrap.hidden = false;
    setTableRows([]); reasonsTable.setRows([]); carsTable.setRows([]); filesTable.setRows([]);
    const took = rep.imported ? L.imported : L.to_import;
    replace(reportBox,
      h('p', { class: 'im-report-what' }, rep.imported ? 'What the import stored: the car\'s own signed CAN logs, as if the CAN Bridge had uploaded them.' : 'From the check: what the import will store. Nothing is stored yet.'),
      figures([
        metric('Logs read', num(L.read), null, { explain: `${bytes(L.bytes)} of CAN Bridge logs in the zip` }),
        metric(rep.imported ? 'Logs imported' : 'Logs to import', num(took), null, { explain: 'Signed by the car\'s CAN Bridge and unchanged since' }),
        metric('Already here', num(L.already_here), null, { explain: 'The same log (name and SHA-256) is here already: not stored twice' }),
        metric('Refused', num(L.refused), null, { explain: L.refused ? 'Never stored; each with its reason below' : 'None: every log checked out' }),
        metric('Logs from', rep.span?.from_ms ? date(rep.span.from_ms, tz) : null, null, { size: 'sm', why: 'The zip holds no log', explain: rep.span?.from_ms ? `to ${date(rep.span.to_ms, tz)}` : null }),
      ], 'im-figs'));
    skipBox.hidden = !L.refused;
    const by = Object.entries(rep.refused || {}).filter(([, n]) => n);
    replace(skipBox, icon('warn', 'ico--sm'), h('div', null,
      h('p', null, h('b', null, `${num(L.refused)} log${L.refused === 1 ? '' : 's'} ${rep.imported ? (L.refused === 1 ? 'was' : 'were') : 'will be'} refused`), ': ', by.map(([k, n]) => `${canReason(k)[0]} ${num(n)}`).join(', '), '.'),
      h('p', null, 'A refused log is never stored, so it cannot make up history. Every other log is imported.')));
    keysTable.setRows(rep.cars || []);
    refusedTable.setRows(rep.refused_logs || []);
  }
  const reportTables = h('div', { class: 'im-two' }, tablesTable.el, reasonsTable.el);
  const carsWrap = h('div', { class: 'im-cars' }, carsTable.el);
  const filesWrap = h('div', { class: 'im-cars', hidden: true }, filesTable.el);
  const reportPanel = panel({ title: 'Report', icon: 'book', cls: 'im-report-panel' }, reportBox, skipBox);

  /* ---------------------------------------------------------------- overlap with CAN history */
  async function loadOverlaps() {
    // every car the admin sees (any number): imported history stays when its import record is removed,
    // so the overlaps are read from the cars, never from the import records
    S.overlapErr = null;
    const lists = await Promise.all(S.cars.map(async (c) => {
      try {
        const r = await ctx.api.list(`cars/${enc(c.id)}/overlaps`, { limit: 200 }).all({ max: 5000 });
        return r.map((o) => ({ ...o, car: c.id }));
      } catch (e) { if (e?.name !== 'AbortError') S.overlapErr = e; return []; }
    }));
    S.overlaps = lists.flat().sort((a, b) => b.start_ms - a.start_ms);
  }
  // the side shown: live, or an import (import:teslamate, import:teslafi, or import when both sites are in a live
  // span); the old words can and teslamate still read
  const shownOf = (o) => o.shown_source || (o.shown === 'teslamate' ? 'import:teslamate' : 'live');
  const kindOf = (o) => o.kind || 'live';
  const liveOf = (o) => o.live || o.can;
  const importedOf = (o) => o.imported || o.teslamate;
  const SITE = { teslamate: 'TeslaMate', teslafi: 'TeslaFi' };
  const LIVE_WORD = { smo: 'SMO', smo_live: 'the live stream', tesla_api: 'Tesla API', teslafi_api: 'TeslaFi', teslamate_local: 'local TeslaMate' };
  const liveName = (o) => { const k = [...new Set((o.sources || []).filter((x) => x.kind !== 'import').map((x) => LIVE_WORD[x.kind] || x.kind))]; return k.length ? k.join(' + ') : 'Live'; };
  const sitesOf = (o) => (o.sources || []).filter((x) => x.kind === 'import').map((x) => x.site).filter(Boolean);
  const importName = (o) => { const st = [...new Set(sitesOf(o))]; return st.length ? st.map((x) => SITE[x] || x).join(' + ') : 'Imported'; };
  const shownWord = (o, v = shownOf(o)) => (v === 'live' ? `live (${liveName(o)})` : v === 'import:teslamate' ? 'TeslaMate\'s import' : v === 'import:teslafi' ? 'TeslaFi\'s import' : `the import (${importName(o)})`);
  // the two sides of a span: [value, label, counts]
  function sidesOf(o) {
    if (kindOf(o) === 'imports') return [['import:teslamate', 'TeslaMate', o.sites?.teslamate], ['import:teslafi', 'TeslaFi', o.sites?.teslafi]];
    const imp = shownOf(o).startsWith('import') ? shownOf(o) : 'import';
    return [['live', `Live (${liveName(o)})`, liveOf(o)], [imp, `Imported (${importName(o)})`, importedOf(o)]];
  }
  const isShown = (o, v) => shownOf(o) === v || (v.startsWith('import') && shownOf(o).startsWith('import') && kindOf(o) === 'live');
  const REASON = { more_drives_and_charges: 'it has more drives and charges there', more_samples: 'the same drives and charges, more positions', tie: 'the same, so TeslaMate\'s (the older format)' };
  // (one at a time, each from the list the one before it gave: two quick switches of one car do not clash)
  const flips = saveQueue(ctx);
  const flip = (o, shown) => flips.run(() => flipNow(S.overlaps.find((x) => x.car === o.car && x.id === o.id) || o, shown));
  async function flipNow(o, shown) {
    if (isShown(o, shown)) return;
    try {
      const r = await ctx.api.patch(`cars/${enc(o.car)}/overlaps`, { id: o.id, shown, version: o.version });
      // (also when the page was left: a switch of this car that waits sends the version of this answer)
      const items = (r.items || []).map((x) => ({ ...x, car: o.car }));
      S.overlaps = items.length ? [...S.overlaps.filter((x) => x.car !== o.car), ...items].sort((a, b) => b.start_ms - a.start_ms)
        : S.overlaps.map((x) => (x.car === o.car && x.id === o.id ? { ...x, ...(r.changed || { shown_source: shown }), car: o.car } : x));
      if (!ctx.alive()) return;
      flash(`${carName(o.car)}: ${shownWord(o, shown)} is shown for that span on every page.`);
    } catch (e) {
      if (!ctx.alive()) return;
      if (e?.code === 'stale_version' || e?.code === 'no_such_overlap') {
        await loadOverlaps();
        if (!ctx.alive()) return;
        flash(e.code === 'stale_version' ? 'Someone else switched an overlap of this car a moment ago, so nothing was changed. The list now shows their choice: switch again if it is still needed.'
          : 'That span is not there any more (an import moved it). The list now shows the spans there are.', { kind: 'info' });
      } else flash(`Could not switch: ${errorWords(e).text}`, { kind: 'error' });
    }
    overlapTable.setRows(S.overlaps);
  }
  const stamp = (ms, z) => h('span', { class: 'cell-text im-stamp' }, h('span', null, date(ms, z, { year: true })), h('span', { class: 'sub' }, time(ms, z)));
  const zoneOf = (o) => S.cars.find((c) => c.id === o.car)?.time_zone || tz;
  const side = (x) => (x ? `${nOf(x.drives, 'drive', num)}, ${nOf(x.charges, 'charge', num)}` : DASH);
  // the Timeline is a car page: link a real car's (one with an overlap, else one an import brought history to, else the first)
  const timelineSlot = h('span', { class: 'im-tl' });
  function paintTimelineLink() {
    const done = S.jobs.filter((j) => j.status === 'done').flatMap((j) => counted(j.report?.cars).map((c) => c.match));
    const car = S.cars.find((c) => c.id === S.overlaps[0]?.car) || S.cars.find((c) => done.includes(c.id)) || S.cars.find((c) => c.id === preferredCar(S.cars));
    replace(timelineSlot, car
      ? h('a', { class: 'link', href: buildUrl('timeline', { car: car.id }) }, S.cars.length > 1 ? `Timeline of ${car.name}` : 'Timeline')
      : 'Timeline of each car');
  }
  const seeIt = (o, cls = null) => h('a', { class: ['link', 'nowrap', cls], href: buildUrl('timeline', { car: o.car, period: { from: o.start_ms, to: o.end_ms } }) }, 'Timeline', icon('chev-r', 'ico--sm'));
  const overlapTable = dataTable(ctx, {
    title: 'Spans with two histories', icon: 'timeline', rows: [], csvName: 'import-overlaps', label: 'Spans where two histories overlap',
    note: 'Where an import and a live input (SMO, the Tesla API, TeslaFi) both recorded the same time, only one side is shown on Drives, Charges, Timeline, Statistics and Travel: live at first, since SMO measures. Where TeslaMate\'s and TeslaFi\'s imports both cover a time, one import is shown: at first the one with more there. Neither side is deleted; switch a span to show the other.',
    sort: { key: 'start_ms', dir: 'desc' },
    columns: [
      { key: 'car', label: 'Car', sort: true, value: (o) => carName(o.car), render: (o) => h('b', null, carName(o.car)), csv: (o) => carName(o.car) },
      { key: 'start_ms', label: 'From', sort: true, render: (o) => stamp(o.start_ms, zoneOf(o)), csv: { label: 'From (ISO 8601, car\'s time zone)', value: (o) => toIsoZoned(o.start_ms, zoneOf(o)) } },
      { key: 'end_ms', label: 'To', sort: true, render: (o) => stamp(o.end_ms, zoneOf(o)), csv: { label: 'To (ISO 8601, car\'s time zone)', value: (o) => toIsoZoned(o.end_ms, zoneOf(o)) } },
      { key: 'len', label: 'Length', num: true, sort: true, value: (o) => o.end_ms - o.start_ms, render: (o) => h('span', { class: 'cell-text' }, h('span', null, dur(o.end_ms - o.start_ms)), seeIt(o, 'im-go-in')), csv: { label: 'Length (s)', value: (o) => Math.round((o.end_ms - o.start_ms) / 1000) } },
      { key: 'kind', label: 'Between', sort: true, value: (o) => kindOf(o), render: (o) => h('span', { class: 'cell-text' }, h('span', null, kindOf(o) === 'imports' ? 'Two imports' : 'Live and imported'), h('span', { class: 'sub' }, kindOf(o) === 'imports' ? 'TeslaMate and TeslaFi' : `${liveName(o)} and ${importName(o)}`)),
        csv: { label: 'Between', value: (o) => (kindOf(o) === 'imports' ? 'imports' : 'live') } },
      { key: 'counts', label: 'Each side has', cls: 'im-wide', render: (o) => h('span', { class: 'im-sides' }, sidesOf(o).map(([v, l, n]) => h('span', { class: ['im-side', isShown(o, v) && 'is-shown'] }, h('b', null, l.replace(/ \(.*\)$/, '')), ` ${side(n)}`))),
        csv: { label: 'Each side has (drives, charges)', value: (o) => sidesOf(o).map(([, l, n]) => `${l}: ${side(n)}`).join('; ') } },
      { key: 'shown', label: 'Shown', cls: 'im-wide', sort: true, value: (o) => shownOf(o), csv: { label: 'Shown (live, import, import:teslamate or import:teslafi)', value: (o) => shownOf(o) }, render: (o) => h('div', { class: 'im-shown' },
        ctx.admin ? h('div', { class: 'seg im-seg', role: 'group', 'aria-label': `Which history is shown for ${carName(o.car)} from ${dateTime(o.start_ms, zoneOf(o))}` },
          sidesOf(o).map(([v, l]) => h('button', { class: 'seg-btn', type: 'button', 'aria-pressed': String(isShown(o, v)), onclick: () => flip(o, v) }, l)))
          : h('b', null, shownWord(o)),
        h('span', { class: 'sub' }, o.default_source && !isShown(o, o.default_source) ? `Switched; at first ${shownWord(o, o.default_source)}` : o.default_reason ? `At first: ${REASON[o.default_reason] || o.default_reason}` : 'At first: live, as SMO measures')) },
      { key: 'go', label: 'See it', cls: 'im-go', csv: false, render: (o) => seeIt(o) },
    ],
    empty: () => (S.overlapErr
      ? emptyState({ icon: 'warn', warn: true, title: 'Overlaps could not be read', text: `${errorWords(S.overlapErr).text} Reload the page to try again.` })
      : emptyState({ icon: 'check', title: 'No overlap', text: S.cars.length
        ? `No span of ${S.cars.length === 1 ? 'the car' : `the ${num(S.cars.length)} cars`} has both imported and live history, so every span shows the one history it has. Imported history that ends before SMO or the Tesla API started recording never overlaps.`
        : 'There is no car yet, so there is nothing to overlap.' })),
  });
  const overlapPanel = panel({ title: 'Overlapping histories', icon: 'timeline', cls: 'im-overlap', id: 'overlaps', cover: ['web.import.docs-overlap', 'web.import.docs-backfill', 'faq.no-backfill'] },
    h('ul', { class: 'im-facts' },
      h('li', { cover: 'web.import.docs-overlap' }, icon('timeline', 'ico--sm'), h('div', null, h('b', null, 'Every span is imported, and overlaps are kept. '),
        'History is imported for all of its time, also where SMO, the Tesla API or TeslaFi was recording too, and where two imports cover the same days. Those spans are listed here with what each side has, the side that is shown, and a switch.')),
      h('li', { cover: 'web.import.docs-backfill' }, icon('pin', 'ico--sm'), h('div', null, h('b', null, 'Addresses and elevation come with the backup. '),
        'A TeslaMate backup holds its own addresses and heights, so imported drives have them at once. A stop without an address gets one from the server\'s offline address lookup in the minutes after the import; it shows its coordinates until then.')),
      h('li', { cover: 'faq.no-backfill' }, icon('info', 'ico--sm'), h('div', null, h('b', null, 'Time nobody recorded cannot be fetched later. '),
        'Tesla keeps no history to download. The CAN Bridge keeps its logs and uploads them when it can, so its own gaps fill themselves; time before it, or a spell when nothing recorded, shows as unknown on the ',
        timelineSlot, '. Only an import from another logger, such as TeslaMate or TeslaFi, fills it.'))),
    overlapTable.el);

  /* ---------------------------------------------------------------- every import */
  const historyTable = dataTable(ctx, {
    title: 'Imports', icon: 'logs', rows: [], csvName: 'imports', label: 'Every import, newest first',
    note: 'Choose one to see its progress and report. The history an import brought in stays when its record is removed.',
    sort: { key: 'started_ms', dir: 'desc' },
    rowHref: (j) => buildUrl('import', { query: { import: j.id } }),
    columns: [
      { key: 'name', label: 'File', sort: true, render: (j) => h('div', null, h('span', { class: 'mono im-name' }, j.name), j.id === S.job?.id ? h('div', null, tag('chosen', 'live')) : null), csv: (j) => j.name },
      { key: 'status', label: 'State', sort: true, render: (j) => { const st = h('span', { class: ['im-st', `im-st--${STATUS[j.status]?.tone || 'plain'}`] }, STATUS[j.status]?.label || j.status); return stateSub(j) ? h('span', { class: 'cell-text im-state' }, st, h('span', { class: 'sub' }, stateSub(j))) : st; }, csv: { label: 'State', value: (j) => [STATUS[j.status]?.label || j.status, stateSub(j)].filter(Boolean).join(': ') } },
      { key: 'bytes_total', label: 'Size', num: true, sort: true, render: (j) => bytes(j.bytes_total), csv: { label: 'Size (bytes)', value: (j) => j.bytes_total } },
      { key: 'started_ms', label: 'Started', cls: 'im-date', sort: true, render: (j) => wrapAtTime(dateTime(j.started_ms, tz)), csv: { label: `Started (ISO 8601, ${tz})`, value: (j) => toIsoZoned(j.started_ms, tz) } },
      { key: 'finished_ms', label: 'Finished', cls: 'im-date', sort: true, render: (j) => (j.finished_ms ? agoEl(j.finished_ms, tz) : h('span', { class: 'faint' }, UNFINISHED.includes(j.status) ? 'not yet' : DASH)), csv: { label: `Finished (ISO 8601, ${tz}; empty if not yet)`, value: (j) => toIsoZoned(j.finished_ms, tz) } },
    ],
    empty: () => emptyState({ icon: 'logs', title: 'No imports yet', text: 'Each file you upload is listed here with its state.' }),
  });

  /* ---------------------------------------------------------------- rows that need a car */
  // (focusable, so the keyboard can be taken to it once a send fails)
  const holdErr = h('p', { class: 'form-error im-err', hidden: true, role: 'alert', tabindex: '-1' });
  // a lot's own choice: the one picked, else the car its odometer fits (while it waits), else left aside as it is
  const lotFits = (x) => (x.status === 'waiting' && x.suggest?.car && visibleCar(x.suggest.car) ? x.suggest.car : null);
  const lotPick = (x) => S.holdPick.get(x.hold) || lotFits(x) || (x.status === 'ignored' ? 'ignore' : '');
  async function giveCar(x) {
    const want = lotPick(x) || 'wait';
    if (S.sending) return;
    S.sending = true;
    paintHolds();
    holdErr.hidden = true;
    try {
      const out = await ctx.api.post(`import-holds/${enc(x.hold)}`, { match: want });
      if (!ctx.alive()) return;
      S.holdPick.delete(x.hold);
      await Promise.all([loadHolds(), loadJobs()]);
      if (out?.move) S.cars = await ctx.api.list('cars', { limit: 500 }).all({ max: 10000 });
      if (!ctx.alive()) return;
      pick();
      flash(holdSaid(out, carName, num));
    } catch (e) {
      if (!ctx.alive()) return;
      replace(holdErr, icon('warn', 'ico--sm'), errorWords(e).text); holdErr.hidden = false;
    } finally {
      S.sending = false;
    }
    if (ctx.alive()) paintAll();
  }
  // a lot's rows, one per line, inside its group (each still given its own car here, if need be)
  const lotColumns = [
    { key: 'first_ms', label: 'Rows', sort: true, render: (x) => h('span', { class: 'cell-text' }, h('b', null, x.name ? `Named ${x.name}` : 'No name'), h('span', { class: 'sub' }, x.first_ms != null ? `${date(x.first_ms, tz)} to ${date(x.last_ms, tz)}` : DASH)),
      csv: { label: `From (ISO 8601, ${tz})`, value: (x) => toIsoZoned(x.first_ms, tz) } },
    { key: 'rows', label: 'What', num: true, sort: true, render: (x) => h('span', { class: 'cell-text' }, `${num(x.rows)} rows`, h('span', { class: 'sub' }, x.odometer_km ? `${format(x.odometer_km[0], 'odometer')} to ${format(x.odometer_km[1], 'odometer')}` : `${nOf(x.drives, 'drive', num)}, ${nOf(x.charges, 'charge', num)}`)),
      csv: { label: 'Rows', value: (x) => x.rows } },
    { key: 'go', label: 'Goes to', cls: 'im-wide', csv: { label: 'State', value: (x) => x.status }, render: (x) => {
      // the car its odometer fits is chosen already and says so; nothing moves before Apply
      const cur = lotPick(x);
      const fits = lotFits(x);
      const sel = h('select', { class: 'input select im-select', 'aria-label': `Where the rows${x.name ? ` named ${x.name}` : ''} of ${date(x.first_ms, tz)} go`, onchange: (e) => { S.holdPick.set(x.hold, e.target.value); } },
        h('option', { value: '', selected: !cur, disabled: true }, x.status === 'ignored' ? 'Left aside: choose a car' : 'Choose a car'),
        S.cars.map((c) => h('option', { value: c.id, selected: cur === c.id }, c.id === fits ? `${c.name} (odometer fits)` : c.name)),
        HOLD_ACTIONS.map(([v, l]) => h('option', { value: v, selected: cur === v }, v === 'new' && x.name ? `A new car named ${x.name}` : l)));
      return h('span', { class: 'row im-goes' }, sel, h('button', { class: 'btn btn--sm', type: 'button', disabled: S.sending, onclick: () => giveCar(x) }, 'Apply'));
    } },
  ];
  const lotTables = new Map();
  function lotTable(key) {
    let t = lotTables.get(key);
    if (!t) {
      t = dataTable(ctx, {
        title: null, rows: [], csvName: 'import-rows-need-a-car', label: 'Imported rows of this group', box: 'Rows of this group',
        sort: { key: 'first_ms', dir: 'asc' }, keepSort: false, cls: 'im-lots', columns: lotColumns,
        empty: () => emptyState({ icon: 'check', title: 'Every row of this group has a car', text: '' }),
      });
      lotTables.set(key, t);
    }
    return t;
  }

  // many lots at once: POST /import-holds, at most 1,000 lots a request (one audit entry each), the lots read again
  // after each. The first failed request stops the rest; the requests before it stay done. Gives the answers and the
  // error of the request that failed (a list not read again between requests is no failure: the next one goes).
  async function sendLots(ids, match, extra = {}) {
    const outs = [];
    for (const part of chunks(ids, MOST_LOTS)) {
      try {
        outs.push(await ctx.api.post('import-holds', { holds: part, match, ...extra }));
      } catch (err) {
        return { outs, err };
      }
      // (the page was left: the rest is sent all the same, as the question said)
      if (ids.length > MOST_LOTS && ctx.alive()) await loadHolds().catch(() => {});
    }
    return { outs, err: null };
  }
  // several answers as one, for groupSaid
  function joined(outs) {
    const moved = outs.filter((o) => o?.move);
    return { count: outs.reduce((a, o) => a + (o?.count || 0), 0), holds: outs.flatMap((o) => o?.holds || []),
      move: moved.length ? { ...moved[0].move, rows: moved.reduce((a, o) => a + (o.move.rows || 0), 0) } : null };
  }
  // after lots were sent: the lots, the imports and (when rows moved, or may have) the cars read again; the flash and
  // any error. A request that stopped part way (`partly_moved`) says itself what it gave: its words are shown.
  async function sent(results, err, stopped = '') {
    const outs = results.flatMap((r) => r.outs);
    for (const o of outs) for (const x of o?.holds || []) S.holdPick.delete(x.hold);
    await Promise.all([loadHolds(), loadJobs()]).catch(() => {});
    if (outs.some((o) => o?.move) || err?.code === 'partly_moved') S.cars = await ctx.api.list('cars', { limit: 500 }).all({ max: 10000 }).catch(() => S.cars);
    if (!ctx.alive()) return;
    pick();
    const said = results.filter((r) => r.outs.length).map((r) => groupSaid(joined(r.outs), carName, num));
    if (said.length) flash(said.join(' '));
    holdErr.hidden = !err;
    if (err) {
      const n = joined(outs).count;
      const words = err?.code === 'not_suggested'
        ? 'The odometer of some of these rows no longer fits that car alone, so none of them was given it. The list is read again: check the suggestions and apply them again.'
        : err?.code === 'partly_moved' && err.message ? err.message : errorWords(err).text;
      replace(holdErr, icon('warn', 'ico--sm'), n ? `${nOf(n, 'lot', num)} given in the requests before: ` : '', words, stopped ? ` ${stopped}` : '');
    }
  }
  // one send at a time: while lots are sent, every Apply and both bulk buttons are drawn turned off (the button
  // pressed among them, so the keyboard loses it). After it the keyboard goes back (`back`: the data-fk of the button
  // pressed) to the error if there is one, else to that button once it is on again, else to the line now in the place
  // of its line (the next one), else to the list
  async function sending(fn, back = null) {
    if (S.sending) return;
    const line = back ? holdsBody.querySelector(`[data-fk="${CSS.escape(back)}"]`)?.closest('.im-grp') : null;
    const at = line ? [...groupList.querySelectorAll('.im-grp')].indexOf(line) : 0;
    S.sending = true;
    holdErr.hidden = true;
    paintHolds();
    try {
      await fn();
    } finally {
      S.sending = false;
    }
    if (!ctx.alive()) return;
    paintAll();
    if (back) focusBack(back, at);
  }
  function focusBack(fk, at) {
    if (!holdErr.hidden) { holdErr.focus(); return; }
    const same = holdsBody.querySelector(`[data-fk="${CSS.escape(fk)}"]`);
    if (same && !same.disabled && !same.closest('[hidden]')) { same.focus(); return; }
    const toggles = groupList.querySelectorAll('.im-grp-toggle');
    const next = toggles[Math.min(Math.max(at, 0), toggles.length - 1)];
    if (next) { next.focus(); return; }
    // no line left: the list (its empty state), or the panel's moves when the list is hidden
    const to = !groupList.hidden ? groupList : movedList;
    to.setAttribute('tabindex', '-1');
    to.focus();
  }

  // the lines opened, and (S.groupPick) the cars picked for lines, by the line's lots (lotsOf): never another line's
  const groupOpen = new Set();
  // the whole line at once: one request (POST /import-holds) for up to 1,000 lots, one audit entry with the count
  async function giveGroup(g, want) {
    if (!want) return;
    await sending(async () => {
      const r = await sendLots(g.lots.map((x) => x.hold), want);
      if (!ctx.alive()) return;
      if (r.outs.length) S.groupPick.delete(lotsOf(g));
      await sent([r], r.err);
    }, `apply:${g.key}`);
  }

  // every line at once: only prepared here; each action asks first and says what it gives where
  const visibleCar = (c) => S.cars.some((x) => x.id === c);
  const odoWords = (o) => (o ? `${format(o[0], 'odometer')} to ${format(o[1], 'odometer')}` : null);
  const spanWords = (t) => [nOf(t.lots.length, 'lot', num), `${num(t.rows)} rows`, t.first_ms != null ? `${date(t.first_ms, tz)} to ${date(t.last_ms, tz)}` : null, odoWords(t.odometer_km)].filter(Boolean).join(' · ');
  // lots an older pass moved off a car for their odometer, as a confirm says them: by that car, whether they go back
  // to it (`to`: the car they go to, else each lot's suggested car) and whether their odometer fits it now
  function offNotes(lots, to = null) {
    const by = new Map();
    for (const x of lots) {
      // (a lot with no odometer reading, a charge alone say, is not said to read anything)
      if (x.why !== 'odometer' || !x.from_car || !x.odometer_km) continue;
      const back = (to ?? x.suggest?.car) === x.from_car;
      const k = !back ? 'off' : x.suggest?.car === x.from_car ? 'fits' : 'back';
      const t = by.get(x.from_car) || { fits: 0, back: 0, off: 0 };
      t[k]++;
      by.set(x.from_car, t);
    }
    const one = (n, a, b) => (n === 1 ? a : b);
    const out = [];
    for (const [c, t] of by) {
      const name = carName(c);
      if (t.fits) out.push(`${nOf(t.fits, 'lot', num)} ${one(t.fits, 'goes', 'go')} back to ${name}, which ${one(t.fits, 'it was', 'they were')} moved off once for ${one(t.fits, 'its', 'their')} odometer: it fits ${name}'s own drives now.`);
      if (t.back) out.push(`${nOf(t.back, 'lot', num)} ${one(t.back, 'goes', 'go')} back to ${name}, which ${one(t.back, 'it was', 'they were')} moved off because ${one(t.back, 'its', 'their')} odometer reads above ${name}'s own later drives: given back, it reads above them again.`);
      if (t.off) out.push(`${nOf(t.off, 'lot', num)} ${one(t.off, 'was', 'were')} moved off ${name} because ${one(t.off, 'its', 'their')} odometer reads above ${name}'s own later drives.`);
    }
    return out.map((s) => h('p', null, s));
  }
  const FOR_GOOD = 'A lot given a car stays on it: it can\'t be given another car here afterwards.';
  async function applySuggestions() {
    const by = suggestedByCar(S.holds, visibleCar);
    if (!by.length || S.sending) return;
    const n = by.reduce((a, s) => a + s.lots.length, 0);
    const big = by.some((s) => s.lots.length > MOST_LOTS);
    const body = [
      h('p', null, `Each lot goes to the car its odometer fits, as listed now: ${nOf(n, 'lot', num)} in all. Lots left aside and lots with no car suggested stay as they are.`),
      h('ul', { class: 'im-confirm-list' }, by.map((s) => h('li', null, h('b', null, carName(s.car)), `: ${spanWords(s)}`))),
      ...offNotes(by.flatMap((s) => s.lots)),
      h('p', { class: 'setting-note' }, `The cars are sent one after the other, and the server weighs every lot again first. If one no longer fits its car alone, that car gets none of the lots sent with it and sending stops there: the cars after it get nothing, and what was given before stays given${
        big ? ` (a car with more than ${num(MOST_LOTS)} lots goes in requests of ${num(MOST_LOTS)}, and its requests sent before stay given too)` : ''}. ${FOR_GOOD}`),
    ];
    const ok = await confirmDialog(body, { title: 'Apply every suggestion?', ok: `Give ${nOf(n, 'lot', num)}` });
    if (!ok || !ctx.alive()) return;
    await sending(async () => {
      const results = [];
      let err = null, stopped = '';
      for (const [i, s] of by.entries()) {
        const r = await sendLots(s.lots.map((x) => x.hold), s.car, { suggested: true });
        results.push(r);
        if (r.err) {
          err = r.err;
          // what the confirm said: sending stops at the first failure, the cars after it get nothing
          const rest = by.slice(i + 1).map((x) => carName(x.car));
          stopped = `Sending stopped at ${carName(s.car)}${rest.length ? `: nothing was sent for ${rest.join(', ')}` : ''}.`;
          break;
        }
      }
      await sent(results, err, stopped);
    }, 'bulk:suggest');
  }
  async function giveAll(car) {
    if (!car || !visibleCar(car) || S.sending) return;
    const all = waiting(S.holds);
    const waits = all.filter((x) => x.status === 'waiting');
    const aside = all.filter((x) => x.status !== 'waiting');
    const sum = lotTotals(waits);
    const other = waits.filter((x) => x.suggest?.car && x.suggest.car !== car).length;
    const none = waits.filter((x) => !x.suggest?.car).length;
    const box = aside.length ? h('input', { type: 'checkbox', class: 'check' }) : null;
    const most = waits.length + aside.length;
    const body = [
      waits.length
        ? h('p', null, h('b', null, `${nOf(waits.length, 'lot', num)} go to ${carName(car)}: `),
          [`${num(sum.rows)} rows`, `${nOf(sum.drives, 'drive', num)}, ${nOf(sum.charges, 'charge', num)}`,
            sum.first_ms != null ? `${date(sum.first_ms, tz)} to ${date(sum.last_ms, tz)}` : null, odoWords(sum.odometer_km) && `odometer ${odoWords(sum.odometer_km)}`].filter(Boolean).join(' · '), '.')
        : h('p', null, 'No lot waits now.'),
      other || none ? h('p', null, [other ? `${nOf(other, 'lot', num)} of them ${other === 1 ? 'fits' : 'fit'} another car by ${other === 1 ? 'its' : 'their'} odometer` : null,
        none ? `${nOf(none, 'lot', num)} ${none === 1 ? 'has' : 'have'} no car suggested` : null].filter(Boolean).join('; ') + '. They go too.') : null,
      ...offNotes(waits, car),
      box ? h('label', { class: 'row im-confirm-aside' }, box, `Also give the ${nOf(aside.length, 'lot', num)} left aside`) : null,
      most > MOST_LOTS ? h('p', { class: 'setting-note' }, `More than ${num(MOST_LOTS)} lots go in requests of ${num(MOST_LOTS)}, one after the other: each is its own entry in the audit log, and if one fails, those sent before it stay given.`) : null,
      h('p', { class: 'setting-note' }, `${FOR_GOOD} Check the car before you go on.`),
    ];
    const ok = await confirmDialog(body, { title: `Give every waiting lot to ${carName(car)}?`, ok: 'Give all' });
    if (!ok || !ctx.alive()) return;
    const ids = waits.concat(box?.checked ? aside : []).map((x) => x.hold);
    if (!ids.length) { flash('Nothing was given: no lot waits, and those left aside were not ticked.', { kind: 'info' }); return; }
    await sending(async () => {
      const r = await sendLots(ids, car);
      if (!ctx.alive()) return;
      await sent([r], r.err);
    }, 'bulk:give');
  }
  const bulkBar = h('div', { class: 'im-bulk', role: 'group', 'aria-label': 'Every line at once' });
  function paintBulk(lines) {
    const by = suggestedByCar(S.holds, visibleCar);
    const lots = by.reduce((a, s) => a + s.lots.length, 0);
    const ids = new Set(by.flatMap((s) => s.lots.map((x) => x.hold)));
    const sugIn = lines.map((l) => l.lots.filter((x) => ids.has(x.hold)).length);
    const sugLines = sugIn.filter((k) => k > 0).length;
    // worth a button when it does what no one line's Apply does: lines of two or more, or a line only some lots of
    // which fit (a run of the owner's one car, say: its Apply would give them all)
    const partly = sugIn.some((k, i) => k > 0 && k < lines[i].lots.length);
    const parts = [];
    if (sugLines >= 2 || partly) {
      parts.push(h('button', { class: 'btn btn--sm', type: 'button', 'data-fk': 'bulk:suggest', disabled: S.sending, onclick: () => applySuggestions() },
        icon('check', 'ico--sm'), `Apply every suggestion (${nOf(lots, 'lot', num)} in ${nOf(sugLines, 'line', num)})`));
    }
    const all = waiting(S.holds);
    if (S.cars.length && all.length) {
      const waits = all.filter((x) => x.status === 'waiting').length;
      // chosen already only when there is one car to choose
      const cur = S.allPick && visibleCar(S.allPick) ? S.allPick : S.cars.length === 1 ? S.cars[0].id : '';
      const give = h('button', { class: 'btn btn--sm btn--primary', type: 'button', 'data-fk': 'bulk:give', disabled: S.sending || !cur }, 'Give all');
      const sel = h('select', { class: 'input select im-bulk-car', 'data-fk': 'bulk:car', 'aria-label': 'The car to give every waiting lot',
        onchange: (e) => { S.allPick = e.target.value; give.disabled = S.sending || !e.target.value; } },
        h('option', { value: '', selected: !cur, disabled: true }, 'Choose a car'),
        S.cars.map((c) => h('option', { value: c.id, selected: cur === c.id }, c.name)));
      give.onclick = () => giveAll(sel.value);
      parts.push(h('span', { class: 'row im-bulk-all' }, h('span', { class: 'im-bulk-label' }, `Give every waiting lot (${num(waits)}) to`), sel, give));
    }
    replace(bulkBar, parts);
    bulkBar.hidden = !parts.length;
  }

  const jobName = (id) => S.jobs.find((j) => j.id === id)?.name || null;
  function groupEl(g) {
    const fits = g.suggest?.car && visibleCar(g.suggest.car) ? g.suggest.car : null;
    // the admin's own pick for exactly these lots, else the server's suggestion
    const lk = lotsOf(g);
    const cur = S.groupPick.get(lk) ?? fits ?? '';
    const n = g.lots.length;
    const off = !g.import ? (g.from_car && visibleCar(g.from_car) ? `Rows moved off ${carName(g.from_car)}` : 'Rows moved off a car') : null;
    const what = g.name ? `Named ${g.name}` : g.import ? 'No name' : null;
    // a run whose lots fit one car but not all of them: how many do
    const part = !fits && g.run ? (() => {
      const cars = new Set(g.lots.map((x) => x.suggest?.car).filter((c) => c && visibleCar(c)));
      if (cars.size !== 1) return null;
      const [c] = cars;
      return [c, g.lots.filter((x) => x.suggest?.car === c).length];
    })() : null;
    const apply = h('button', { class: 'btn btn--sm btn--primary', type: 'button', 'data-fk': `apply:${g.key}`, disabled: S.sending || !cur }, 'Apply');
    const sel = h('select', { class: 'input select im-select', 'data-fk': `sel:${g.key}`, 'aria-label': `Where all ${num(n)} lots of ${jobName(g.import) || off || 'this import'} go`,
      onchange: (e) => { S.groupPick.set(lk, e.target.value); apply.disabled = S.sending || !e.target.value; } },
      h('option', { value: '', selected: !cur, disabled: true }, 'Assign all to…'),
      S.cars.map((c) => h('option', { value: c.id, selected: cur === c.id }, c.id === fits ? `${c.name} (odometer fits)` : c.name)),
      HOLD_ACTIONS.map(([v, l]) => h('option', { value: v, selected: cur === v }, v === 'new' ? (g.name ? `A new car named ${g.name}` : 'One new car') : v === 'ignore' ? 'Leave all aside (kept)' : l)));
    apply.onclick = () => giveGroup(g, sel.value);
    const open = groupOpen.has(lk);
    const body = h('div', { class: 'im-grp-body', hidden: !open });
    const toggle = h('button', { class: 'im-grp-toggle', type: 'button', 'data-fk': `toggle:${g.key}`, 'aria-expanded': String(open), title: open ? 'Hide the rows one by one' : 'Show the rows one by one',
      onclick: () => { if (groupOpen.has(lk)) groupOpen.delete(lk); else groupOpen.add(lk); paintHolds(); } },
    icon(open ? 'chev-d' : 'chev-r', 'ico--sm'),
    h('span', { class: 'im-grp-main' },
      h('b', { class: ['im-name', g.import && 'mono'] }, jobName(g.import) || off),
      // every line in one order: name, dates, lots, rows, odometer
      h('span', { class: 'im-grp-sub' }, [what, g.first_ms != null ? `${date(g.first_ms, tz)} to ${date(g.last_ms, tz)}` : null, nOf(n, 'lot', num), `${num(g.rows)} rows`,
        odoWords(g.odometer_km), g.ignored ? `${num(g.ignored)} left aside` : null].filter(Boolean).join('\u00a0· '))));
    if (open) { const t = lotTable(g.key); t.setRows(g.lots); body.append(t.el); }
    return h('li', { class: ['im-grp', g.run && 'im-grp--run', open && 'is-open'], 'data-key': g.key },
      h('div', { class: 'im-grp-head' }, toggle,
        fits ? h('span', { class: 'tag tag--live im-fits has-name' }, icon('check', 'ico--sm'), `Odometer fits ${carName(fits)}`) : null,
        part ? h('span', { class: 'tag tag--plain im-fits has-name' }, `${num(part[1])} of ${num(n)} fit ${carName(part[0])}`) : null,
        // a run has one short tip of its own (on a phone a tip is a paragraph): what the line is, and how many fit now
        g.run ? tip(`Lots moved off ${carName(g.from_car)} one after another, shown as one line.${
          fits ? ` By their odometer they all fit ${carName(fits)} now.` : part ? ` By their odometer ${num(part[1])} of them fit ${carName(part[0])} now: "Apply every suggestion" gives only those.` : ''} Open the line to give each lot its own car.`, 'lots in one line')
          : fits ? tip(`Their odometer carries on from ${carName(fits)}'s own, and no drive of its falls in their time. Nothing moves before Apply.`, `why ${carName(fits)} fits`) : null,
        h('span', { class: 'row im-goes' }, sel, apply)),
      body);
  }
  let groupsSig = null;
  const groupList = h('ul', { class: 'im-grps', 'aria-label': 'Rows that need a car, by import and likely car' });
  const moreBtn = h('button', { class: 'btn btn--sm btn--ghost im-more', type: 'button', 'data-fk': 'more' });
  const holdsBody = h('div', { class: 'im-grps-wrap' }, bulkBar, groupList, moreBtn);
  const holdsCount = h('span', { class: 'tbl-count' });
  const holdsCsv = csvButton({ onClick: () => downloadCsv(csvFilename('sentry-mate', 'import rows need a car'), waiting(S.holds), [
    { label: 'Import', value: (x) => jobName(x.import) || '' }, { label: 'Name', value: (x) => x.name || '' },
    { label: `From (ISO 8601, ${tz})`, value: (x) => toIsoZoned(x.first_ms, tz) }, { label: `To (ISO 8601, ${tz})`, value: (x) => toIsoZoned(x.last_ms, tz) },
    { label: 'Rows', value: (x) => x.rows }, { label: 'Odometer first (km)', value: (x) => x.odometer_km?.[0] ?? '' }, { label: 'Odometer last (km)', value: (x) => x.odometer_km?.[1] ?? '' },
    { label: 'Fits (car)', value: (x) => (x.suggest?.car ? carName(x.suggest.car) : '') }, { label: 'State', value: (x) => x.status }]) });
  const holdsHead = h('div', { class: 'im-grps-head' },
    h('h3', { class: 'panel-title' }, icon('car'), 'Rows that need a car'),
    tip('Rows an import could not put on a car for sure: they came without a VIN and their odometer or time does not carry on from any car of the file, or an older import put them on a car whose odometer says they are not its own. They are kept, in no car, until you choose one. Nothing is deleted.', 'rows that need a car'),
    holdsCount, holdsCsv);
  // each import whose rows moved or wait for a car, in one line
  const movedList = h('ul', { class: 'im-moved-list', 'aria-label': 'Rows each import moved' });
  const holdsPanel = panel({ title: 'Imported rows and their cars', icon: 'car', cls: 'im-holds', id: 'needs-car' }, movedList, holdErr, holdsHead, holdsBody);
  function paintHolds() {
    const said = S.jobs.map((j) => [j, moveSummary(j, carName, num)]).filter(([, w]) => w);
    replace(movedList, said.map(([j, w]) => h('li', null, icon('info', 'ico--sm'), h('span', null, h('b', null, j.name), `: ${w}.`))));
    movedList.hidden = !said.length;
    // one line per import and likely car; lots moved off one car day after day folded into one run
    const lines = holdRuns(holdGroups(S.holds));
    // a pick stays only on the very lots it was made for; a line stays open while its lots were all in a line opened
    // (one of them given a car alone, say), never when another line takes its place
    const opened = stillOpen(lines, groupOpen);
    groupOpen.clear();
    for (const k of opened) groupOpen.add(k);
    S.groupPick = stillPicked(lines, S.groupPick);
    const shown = lines.slice(0, S.holdsShown);
    // drawn again only when what it shows changed (not on every read of a job), so an open choice or the focus stays;
    // when it is drawn again, the control that had the focus gets it back
    const sig = JSON.stringify([lines.map((g) => [g.key, g.lots.map((x) => [x.hold, x.status, x.rows, x.suggest?.car])]), [...groupOpen], S.holdsShown, S.sending,
      S.cars.map((c) => [c.id, c.name]), lines.map((g) => jobName(g.import))]);
    if (sig !== groupsSig) {
      groupsSig = sig;
      const kept = holdsBody.contains(document.activeElement) ? document.activeElement.getAttribute('data-fk') : null;
      paintBulk(lines);
      replace(groupList, lines.length ? shown.map(groupEl)
        : h('li', null, emptyState({ icon: 'check', title: 'Every imported row has a car', text: 'Rows an import could not put on a car for sure would be listed here to choose their car.' })));
      const rest = lines.length - shown.length;
      moreBtn.hidden = rest <= 0;
      replace(moreBtn, icon('chev-d', 'ico--sm'), `Show ${num(rest)} more`);
      moreBtn.onclick = () => {
        const next = shown.length;
        S.holdsShown = lines.length;
        paintHolds();
        // the keyboard goes on at the first line that was not shown
        groupList.querySelectorAll('.im-grp-toggle')[next]?.focus();
      };
      if (kept) [...holdsBody.querySelectorAll('[data-fk]')].find((el) => el.getAttribute('data-fk') === kept)?.focus();
    }
    const lots = lines.reduce((a, g) => a + g.lots.length, 0);
    holdsCount.textContent = `${nOf(lots, 'lot', num)} in ${nOf(lines.length, 'line', num)}`;
    holdsHead.hidden = !lines.length;
    groupList.hidden = !lines.length && !!said.length;
    holdsPanel.hidden = !S.holds.length && !said.length;
  }

  /* ---------------------------------------------------------------- refresh */
  function setJob(j) {
    S.jobs = S.jobs.map((x) => (x.id === j.id ? { ...x, ...j } : x));
    if (S.job?.id === j.id) S.job = { ...S.job, ...j };
  }
  let busy = false, pending = null, lastRead = 0, tick = 0, matchAt = ctx.api.now();
  // a new state of the job shown, from its `job` event or a read: the figures change in place, and the rest of
  // the page is drawn again when its state changed (one at a time; the newest waiting is taken next)
  async function takeJob(fresh) {
    if (!fresh || !S.job || fresh.id !== S.job.id) return;
    if (busy) { pending = fresh; return; }
    busy = true;
    const was = S.job.status;
    let whole = fresh.status !== was;
    try {
      setJob(fresh);
      lastRead = ctx.api.now();
      // the cars to match: again when the state changed, and every 2 s while it is checked or ready
      if (whole || (['checking', 'ready'].includes(fresh.status) && lastRead - matchAt >= 2000)) { matchAt = lastRead; await loadMatch(); whole = true; }
      if (fresh.status === 'done' && was !== 'done') { await Promise.all([loadJobs(), loadHolds()]); S.cars = await ctx.api.list('cars', { limit: 500 }).all({ max: 10000 }); pick(); await loadOverlaps(); flash(isCan(fresh) ? 'Import done. The logs are in; their drives and charges show as they are decoded.' : 'Import done. The history shows on every page, marked as imported.'); }
      if (fresh.status === 'failed' && was !== 'failed') flash('The import failed; see Upload for why.', { kind: 'error' });
    } catch (e) {
      if (!ctx.alive()) return;
    } finally { busy = false; }
    if (!ctx.alive()) return;
    if (whole) paintAll(); else paintLive();
    if (pending) { const p = pending; pending = null; takeJob(p); }
  }
  async function readJob() {
    const j = S.job;
    if (!j) return null;
    try {
      return await ctx.api.get(`imports/${enc(j.id)}`);
    } catch (e) {
      if (!ctx.alive()) return null;
      if (e?.code === 'no_such_import' && S.job?.id === j.id) {
        // removed elsewhere: the next one is shown, with the cars it matches
        S.jobs = S.jobs.filter((x) => x.id !== j.id);
        S.job = null; S.match = [];
        pick();
        await loadMatch();
        if (ctx.alive()) paintAll();
        return null;
      }
      throw e;
    }
  }
  async function refreshJob() {
    const fresh = await readJob().catch(() => null);
    if (fresh && ctx.alive()) await takeJob(fresh);
  }
  // the job shown, as the server sends it (and read once more after a reconnect)
  const jobLive = follow(ctx.api, {
    type: 'job', match: (d) => !!d && d.kind === 'import' && !!S.job && d.id === S.job.id, pick: (d) => d.status,
    load: () => (up.active ? Promise.resolve(null) : readJob()),
    // the fallback below reads only while the stream is down
    pollMs: () => null,
    onValue: (j) => { if (ctx.alive() && j) takeJob(j); },
  });
  // the fallback, only while the live stream is down and a job moves on the server; nothing is read once it is
  // ready, done or failed. A CAN import under way is drawn again each time all the same: one that makes no progress
  // sends no event (nothing in it changes), and "No progress for" and "Last moved on" go by the clock
  ctx.every(2000, () => {
    const j = S.job;
    tick++;
    if (j && isCan(j) && j.status === 'importing') paintProgress();
    // (nor in a tab nobody looks at: its stream is let go of, and the job is read as it opens again)
    if (!j || up.active || jobLive.live || document.hidden) return;
    if (j.status === 'checking' || j.status === 'importing') refreshJob();
    else if (j.status === 'uploading' && tick % 5 === 0) refreshJob(); // perhaps uploading from another tab
  });

  const ageEl = progressPanel.querySelector('.im-age');
  function paintAge() { if (ageEl) morphChildren(ageEl, lastRead ? h('span', { class: 'setting-note' }, 'read ', agoEl(lastRead, tz)) : []); }
  // the figures of the job under way only (its state is the same)
  function paintLive() {
    paintProgress();
    if (S.job?.status === 'uploading' && !up.active) paintUploadProgress();
    paintAge();
  }
  function paintAll() {
    paintSteps(); paintUpload(); paintProgress(); paintMatch(); paintReport();
    historyTable.setRows(S.jobs);
    paintHolds();
    overlapTable.setRows(S.overlaps);
    paintTimelineLink();
    paintAge();
  }

  try { await Promise.all([loadMatch(), loadOverlaps()]); } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;
  lastRead = ctx.api.now();

  const tabs = pageTabs('Data', [{ label: 'Data health', href: ctx.link('health') }, { label: 'Import', href: buildUrl('import'), on: true }]);
  replace(ctx.view, h('div', { class: 'im' }, head, tabs,
    h('div', { class: 'im-top' },
      h('div', { class: 'im-col' }, uploadPanel, historyTable.el),
      h('div', { class: 'im-col' }, progressPanel)),
    matchWrap,
    tfBox,
    curBox,
    reportPanel,
    filesWrap,
    carsWrap,
    reportTables,
    canWrap,
    holdsPanel,
    overlapPanel));
  paintAll();
  ctx.ready();
}
