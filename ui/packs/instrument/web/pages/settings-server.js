// Settings: Server and access (/settings/server): who can sign in, what each account may see, and how
// the server is reached. Every visitor gets: Server updates (this build and the release check's last answer:
// GET /about, GET /release; Check now and the release check's switch for an admin, POST /release/check, PATCH /settings release_check), the check of the address in this browser against the
// server's host names and port, and their own sessions (sign out one, all others, or here) beside the audit log
// for an admin, in one panel (each scrolling in its own box; the rules of access are the hover title of its "?").
// An account that can send a car commands gets Car commands: what its own risky ones ask for first (GET/PUT
// /account/car-control; car control: shared/carcontrol.js), with what each step that is off leaves open.
// Admins also get the accounts (roles, car lists, two-step sign-in; once car control is set up also Car control, what
// the account may do with each car: pages/car-control-access.js), the audit log (each entry
// links to the item it changed), where the certificate (its names: Change names), the recovery key and
// backups stand, the move to another server (a move code or an export file:
// pages/settings-server-move.js) with Storage beside it: the space on disk by kind and what compaction saved
// (GET /system/storage/detail), with "Compact now" (POST /system/storage/compact; a pass's progress follows
// `job` events of kind compaction and `storage` events: live events, polling only while the live stream is
// down) and the trimming of old CAN logs (off by default; PATCH /settings can_trim with the password asked again,
// its state from the detail and `job` events of kind can_trim), and the full rebuild of every car with its automatic run on a new server
// version (pages/full-rebuild.js); every section is open (none folded), each kept dense. Explanations are behind an
// "i" or a hover title. Changes are saved through the API with the object's version; a short note
// confirms each one.

import { h, replace, setVars, settled } from '../shared/dom.js';
import { compactionProgress, laterCompaction } from '../shared/compaction.js';
import { TRIM_LABEL, TRIM_ABOUT, TRIM_MIN_DAYS, TRIM_DAYS_WRONG, trimLine, trimWhole, trimDays, trimRemovesMore, trimAsk } from '../shared/cantrim.js';
import * as state from '../shared/state.js';
import { shownZone, getAccountZone } from '../shared/time.js';
import { format } from '../shared/units.js';
import { rhUrl, rhLoopback } from '../shared/reach.js';
import { addressPart } from '../core/address.js';
import { icon } from '../core/icons.js';
import { tip } from '../core/tip.js';
import { soldParts, soldToggle } from '../core/carswitch.js';
import { pageHead, panel, kv, tag, pill, csvButton } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { field, form, once } from '../core/form.js';
import { codeAttrs, codeValue, CODE_HINT } from '../core/code.js';
import { copyBtn } from '../core/copy.js';
import { cancelBtn as twoCancelBtn, ownPassword as twoOwnPassword, ownCode, ownWrong, recoveryDialog, confirmTwoStep } from './two-step-turn-on.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { saveQueue } from '../core/saves.js';
import { openDialog, confirmDialog, passwordOk } from '../core/dialog.js';
import { signOut } from '../core/session.js';
import { dateTime, wrapAtTime, date, agoEl, tzName, DASH } from '../core/fmt.js';
import { timeColumn, downloadCsv, csvFilename } from '../shared/csv.js';
import { storageGroups, shortName, shareText, groupWord } from '../shared/storage.js';
import { AUDIT_GROUPS, actionLabel, auditItem } from '../shared/audit.js';
import { serverUpdates, changeLines, RELEASE_OFF_TEXT } from '../shared/release.js';
import { cover } from '../shared/dom.js';
import { movePanel, showRecoveryKey, newRecoveryKey, markKeySaved, askPassword } from './settings-server-move.js';
import { fullRebuild } from './full-rebuild.js';
import { follow, jobOf, setText, setAttr } from '../shared/live.js';
import { morphChildren } from '../core/morph.js';
import { CC_SETTINGS, CC_OWN, CC_RISK, CC_PI, ccAccountPath, ccInUse } from '../shared/carcontrol.js';
import { pageInfo } from '../core/pages.js';
import { inMenu } from '../core/control-access.js';
import { accessDialog, askControl, riskBox, ccWords } from './car-control-access.js';

export const id = 'settings-server';
export const css = true;

const enc = encodeURIComponent;
const ROLE = { admin: 'Admin', watch: 'Watch-only' };
const ROLE_TEXT = {
  admin: 'Sees every car and every setting, and can change everything: accounts, cars, places, integrations, imports. Can send every command that is on for its cars, unlock included.',
  watch: 'Sees only the cars on its list and can change only its own preferences and sessions. Can send car commands only where an admin allows it (Car control).',
};
const errText = (e) => (e?.fields ? Object.values(e.fields).join(' ') : errorWords(e).text);
// (the page was left: the router's own note says what was refused, core/router.js counted())
const isLeft = (e) => e?.name === 'AbortError';
const THEIRS = 'Someone else changed the server settings meanwhile; this page shows theirs now. Try again.';
const bytes = (v) => format(v, 'bytes');

// a row: the label and its explanation on the left, the control on the right (the app's .setting)
const setting = (titleText, text, control, cv = null) => h('div', { class: 'setting', cover: cv },
  h('div', null, h('h3', null, titleText), text ? h('p', null, text) : null), h('div', { class: 'setting-control' }, control));

// one line of a check: ok, warn or info, and a headline. A warning keeps its explanation under the headline; an ok
// or info line is one line, its explanation behind an "i" beside the headline (a toggletip: hover, keyboard, a tap;
// inline on a phone)
function checkRow(tone, head, text, action = null) {
  const quiet = tone !== 'warn';
  return h('li', { class: ['ss-check', `ss-check--${tone}`, quiet && 'ss-check--quiet'] },
    h('span', { class: 'ss-check-ic' }, icon(tone === 'ok' ? 'check' : tone === 'warn' ? 'warn' : 'info')),
    h('div', null, h('p', { class: 'ss-check-head' }, head, quiet && text ? tip(text, typeof head === 'string' ? head : 'this check') : null),
      quiet ? null : h('p', { class: 'ss-check-text' }, text), action));
}

const mono = (t) => h('code', { class: 'mono ss-code' }, t);

/** Whether a name in the certificate tells a stranger something of the home network: the server's own rule
 * (private_name in crates/ingest/src/server.rs), which leaves such names out of the certificates it makes. */
function homeName(name) {
  const n = String(name).trim().toLowerCase().replace(/^\[(.*)\]$/, '$1').replace(/^::ffff:(?=[\d.]+$)/, '');
  if (n.includes(':')) return n === '::' || n === '::1' || /^f([cd]|e[89a-f])[0-9a-f]{2}:/.test(n);
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(n)) {
    const [a, b] = n.split('.').map(Number);
    return n === '0.0.0.0' || a === 10 || a === 127 || (a === 172 && b >= 16 && b < 32) || (a === 192 && b === 168) || (a === 169 && b === 254) || (a === 100 && b >= 64 && b < 128);
  }
  if (!n.includes('.')) return n !== 'localhost';
  return /\.(local|lan|home|internal|localdomain|localhost|intranet|corp|private|arpa|\d+)$/.test(n);
}

// a SHA-256 in colon hex, in groups of four pairs that never break inside, so it wraps cleanly on a phone
const shaGroups = (sha) => h('code', { class: 'mono ss-value ss-sha', 'aria-label': `SHA-256 ${sha}` },
  (String(sha).match(/([0-9A-Fa-f]{2}:?){1,4}/g) || [String(sha)]).map((g) => h('span', { class: 'ss-sha-group' }, g)));
// an address that may break only after a slash or a colon (each part kept whole: a browser would otherwise also
// break after the hyphen in a host name)
const addressEl = (text) => h('code', { class: 'mono ss-value ss-address' },
  String(text).split(/(?<=[/:])/).map((part, i) => [i ? h('wbr') : null, h('span', { class: 'ss-address-part' }, part)]));

/** A Copy button for a value: the clipboard on HTTPS, else the value selected for Ctrl+C or the phone's Copy. */
function copyValue(text, valueEl, label = 'Copy') {
  const said = h('span', { class: 'ss-copied', 'aria-live': 'polite' });
  return h('span', { class: 'ss-copy' },
    h('button', { class: 'btn btn--sm', type: 'button', onclick: async () => {
      try {
        if (!globalThis.isSecureContext || !navigator.clipboard) throw new Error('no clipboard');
        await navigator.clipboard.writeText(text);
        said.textContent = 'Copied.';
      } catch {
        const sel = globalThis.getSelection?.();
        if (sel && valueEl) { sel.removeAllRanges(); const r = document.createRange(); r.selectNodeContents(valueEl); sel.addRange(r); }
        said.textContent = 'Selected: press Ctrl+C (on a phone, tap Copy) to copy it.';
      }
    } }, icon('copy', 'ico--sm'), label), said);
}

/* ====================================================================== the page */

/** The audit log is read again this long after a change made on the page (several at once: one read). */
const AUDIT_SOON_MS = 400;

export async function mount(ctx) {
  const admin = ctx.admin;
  const me = ctx.me || {};
  const query = ctx.query || {};
  const S = { twoStep: null, policy: null, settings: null, network: null, notices: [], accounts: [], cars: [], sessions: [], trips: [], carCommands: null, controlUsed: false, storage: null, storageErr: null, trim: null, about: null, release: null };

  async function loadAccounts() { S.accounts = admin ? await ctx.api.list('accounts', { limit: 500 }).all({ max: 5000 }) : []; }
  async function loadSessions() { S.sessions = await ctx.api.list('me/sessions', { limit: 500 }).all({ max: 5000 }); }

  try {
    const [settings, network, notices, cars] = await Promise.all([
      ctx.api.get('settings'),
      admin ? ctx.api.get('network').catch(() => null) : null,
      ctx.api.get('notices', null, { maxAgeMs: 5000 }).catch(() => null), // the frame's answer of this load
      ctx.api.list('cars', { sort: 'custom', limit: 500 }).all({ max: 5000 }).catch(() => []),
      loadAccounts(),
      loadSessions(),
      admin ? ctx.api.list('trips', { limit: 500 }).all({ max: 5000 }).then((t) => { S.trips = t; }).catch(() => {}) : null,
      ctx.api.get('about').then((a) => { S.about = a; }).catch(() => {}),
      ctx.api.get('release').then((r) => { S.release = r; }).catch(() => {}),
      ctx.api.get('me/two-step').then((t) => { S.twoStep = t; }).catch(() => {}),
      admin ? ctx.api.get('two-step-policy').then((p) => { S.policy = p; }).catch(() => {}) : null,
      ctx.api.get(CC_OWN).then((c) => { S.carCommands = c; }).catch(() => {}),
      admin ? ctx.api.get(CC_SETTINGS).then((c) => { S.controlUsed = ccInUse(c); }).catch(() => {}) : null,
    ]);
    Object.assign(S, { settings, network, notices: notices?.items || null, cars });
  } catch (e) { if (!ctx.alive()) return; ctx.fail(e); return; }
  if (!ctx.alive()) return;

  const carName = new Map(S.cars.map((c) => [c.id, c.name]));
  // the zone the times on this page are in, named with them: the frame clock's (the preferred car's:
  // Main car, else the last one opened), else this browser's
  const clockId = state.preferredCar(S.cars);
  const clockCar = S.cars.find((c) => c.id === clockId) || null;
  const tz = shownZone(clockCar?.time_zone || ctx.tz);
  const zone = tzName(tz);
  const zoneText = getAccountZone() ? `${zone}, your own time zone (Settings: Display and units)`
    : clockCar?.time_zone ? `${zone}, ${clockCar.name}'s time zone` : `${zone}, this browser's time zone`;
  const isoNote = `ISO 8601 with its UTC offset, ${tz}`;

  /* ---------------------------------------------------------------- how this server is reached */
  const loc = globalThis.location;
  const here = { https: loc.protocol === 'https:', host: loc.hostname.toLowerCase(), port: Number(loc.port || (loc.protocol === 'https:' ? 443 : 80)) };
  const webIn = S.network?.inbound?.find((x) => x.purpose === 'web') || null;
  const isLocal = here.host === 'localhost' || here.host === '127.0.0.1' || here.host === '::1' || here.host === '[::1]';

  const hostingBox = h('div');
  // the names in the certificate the server runs with now (admins, from /network); saved host names
  // only go into the next certificate the server makes
  let certNames = null;
  const readCert = () => { certNames = Array.isArray(S.network?.certificate?.names) ? S.network.certificate.names.map((n) => n.toLowerCase()) : null; };
  readCert();
  // the owner's own certificate (put in data/tls): the server never makes a new one in its place
  const certOwn = () => !!S.network?.certificate?.own;
  // a new certificate cuts off the devices of every car: only an admin who sees every car makes one (the server answers
  // 403 to another)
  const certAdmin = admin && ctx.me?.cars === 'all';
  const ownSteps = () => h('span', null, 'Put the new ', mono('cert.pem'), ' and ', mono('key.pem'), ' in ', mono('data/tls'), ' and start the container again; then enter the new SHA-256 in each CAN Bridge.');
  function paintHosting() {
    const saved = (S.settings.host_names || []).map((n) => n.toLowerCase());
    const names = certNames || saved;
    // (the browser writes an IPv6 address in brackets, the certificate and the saved names without)
    const asName = here.host.replace(/^\[(.*)\]$/, '$1');
    const named = names.includes(asName);
    const savedOnly = !named && saved.includes(asName);
    // a name of the home network stays out of the certificates the server makes, unless an admin asked for it
    const leftOut = !named && !certOwn() && homeName(here.host) && !S.settings.cert_private_names;
    const rows = [];
    rows.push(here.https
      ? checkRow('ok', 'HTTPS', 'This page came over an encrypted connection, so the password you sign in with never travels in plain text.')
      : checkRow('warn', 'Plain HTTP', `This page came over plain HTTP. Sentry Mate itself answers only HTTPS (TLS 1.3); plain HTTP means something else serves it${isLocal ? ' (on this machine: a development server)' : ', such as a proxy'}. Never type a password on a plain HTTP page that reaches over a network.`));
    // (an account that is no admin is told neither the certificate's names nor the saved ones)
    rows.push(!names.length
      ? checkRow('info', `Host name ${here.host}`, 'An admin sees which names the certificate in use holds.')
      : named
      ? checkRow('ok', `Host name ${here.host}`, certNames
        ? 'This name is in the certificate the server uses now, so the browser trusts the address without a warning (once it trusts the certificate).'
        : 'This name is on the server\'s list of names for its certificate, so the browser trusts the address without a warning (once it trusts the certificate). An admin sees whether the certificate in use already has it.')
      : leftOut
        ? checkRow('info', `Host name ${here.host} is left out of the certificate`,
          'It is a name or address of your home network, and anyone who can reach this server can read its certificate. The browser asks you to accept the certificate once, as it would with the name in it. Only a browser told to trust the certificate itself needs the name: an admin can put it in with Change names.')
      : savedOnly
        ? (certOwn()
          ? checkRow('info', `Host name ${here.host} is saved, not yet in the certificate`,
            `The name is on the server's list of names, but the certificate the server uses now is your own and names ${names.join(', ') || 'no host'}. Browsers keep warning about ${here.host} until your certificate names it too.`,
            admin ? ownSteps() : null)
          : checkRow('info', `Host name ${here.host} is saved, not yet in the certificate`,
            `The name is on the server's list of names, but the certificate the server uses now names ${names.join(', ') || 'no host'}. Browsers keep warning about ${here.host} until ${certAdmin ? 'you make a new certificate: the button is here and under Certificate, recovery key and backups' : 'an admin who sees every car makes a new certificate'}.`,
            certAdmin ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => makeCertificate() }, icon('reset', 'ico--sm'), 'Make a new certificate') : null))
        : checkRow('warn', `Host name ${here.host} is not on the certificate`,
          `You opened Sentry Mate as ${here.host}, but the certificate names ${names.join(', ') || 'no host'}. Browsers warn about a name that is not on it. The CAN Bridge is not affected: it pins the certificate's SHA-256 and does not check names.`,
          admin ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => addName(here.host) }, icon('plus', 'ico--sm'), h('span', { class: 'name-cut', title: `Add ${here.host} to the names` }, `Add ${here.host} to the names`)) : null));
    const portRow = (el) => cover(el, 'docs.env.web.port');
    if (webIn) {
      rows.push(portRow(here.port === webIn.port
        ? checkRow('ok', `Port ${here.port}`, `The same port the server listens on for the web pages (${webIn.port}).`)
        : checkRow('info', `Port ${here.port}, server port ${webIn.port}`, `Your address uses port ${here.port}; the server listens on ${webIn.port} inside its container. A port mapping such as "${here.port}:${webIn.port}" in the compose file (or a proxy) joins the two. That is fine; it only matters when you write the address into another device.`)));
    } else {
      rows.push(portRow(checkRow('info', `Port ${here.port}`, 'The port in your address. An admin sees the ports the server itself listens on.')));
    }
    // (an example is a name: not localhost, not an address)
    const example = names.find((n) => n !== 'localhost' && !n.includes(':') && /[a-z]/.test(n)) || 'sentry-mate.local';
    rows.push(checkRow('ok', 'At the root of its address', `Sentry Mate always lives at / on its own host name or port, so links never need a path prefix. Behind a shared proxy, give it its own name (such as ${example}) rather than a path.`));
    rows.push(checkRow('ok', 'Works from any address', 'There is no list of allowed origins to keep in step: the session cookie is never sent by other sites (SameSite=Strict) and every change carries a header other sites cannot set, so the page works under each of its names.'));
    replace(hostingBox, h('ul', { class: 'ss-checks' }, rows));
  }

  /* ---------------------------------------------------------------- saving the server's settings */
  // every part of this page that changes them, in one queue: each change sends the version the one before it got back,
  // so two switches pressed one after the other never clash (core/saves.js). Refused as changed meanwhile (409), the
  // settings are read again before the next one goes; e.unread: they could not be
  const saves = saveQueue(ctx);
  async function patchNow(change) {
    try {
      S.settings = await ctx.api.patch('settings', { version: S.settings.version, ...change });
      return S.settings;
    } catch (e) {
      if (e?.status === 409) { try { S.settings = await ctx.api.get('settings'); } catch (e2) { e.unread = e2; } }
      throw e;
    }
  }
  const patchServer = (change) => saves.run(() => patchNow(change));
  /** A switch of them, saved as it is pressed; then it shows what is saved: `isOn()`. */
  async function saveSwitch(input, change, said, isOn) {
    input.disabled = true;
    try {
      await patchServer(change);
      flash(said);
    } catch (e) {
      if (!isLeft(e)) flash(e.status === 409 ? THEIRS : `Could not save: ${errText(e)}`, { kind: e.status === 409 ? 'info' : 'error' });
    } finally { input.disabled = false; }
    settled(input, isOn());
  }

  /* ---------------------------------------------------------------- host names for the certificate (Change names, in a dialog) */
  const namesBox = h('div', { class: 'ss-names' });
  let draft = [...(S.settings.host_names || [])];
  const nameInput = h('input', { class: 'input ss-name-input', type: 'text', placeholder: 'sentry-mate.local', 'aria-label': 'Host name to add', autocomplete: 'off', spellcheck: 'false', disabled: !admin,
    onkeydown: (e) => { if (e.key === 'Enter') { e.preventDefault(); addDraft(); } } });
  const nameErr = h('p', { class: 'form-error', hidden: true });
  const saveNames = h('button', { class: 'btn btn--primary btn--sm', type: 'button', disabled: true, onclick: once(() => putNames()) }, 'Save host names');
  // (the names are changed in a dialog, which may be closed by then, and one is added from the page itself)
  const nameWrong = (text) => {
    if (!namesBox.isConnected) { flash(`Host names: ${text}`, { kind: 'error' }); return; }
    replace(nameErr, icon('warn'), text); nameErr.hidden = false;
  };
  function paintNames() {
    const changed = JSON.stringify(draft) !== JSON.stringify(S.settings.host_names || []);
    saveNames.disabled = !admin || !changed;
    replace(namesBox,
      h('ul', { class: 'ss-name-list', 'aria-label': 'Names of this server' }, draft.map((n, i) => h('li', { class: 'ss-name' },
        h('span', { class: 'mono' }, n),
        n.toLowerCase() === here.host ? tag('this address', 'live') : null,
        homeName(n) && !S.settings.cert_private_names ? tag('not in the certificate') : null,
        admin ? h('button', { class: 'btn btn--ghost btn--icon btn--sm', type: 'button', 'aria-label': `Remove ${n}`,
          onclick: () => { draft = draft.filter((_, j) => j !== i); paintNames(); } }, icon('x', 'ico--sm')) : null))),
      admin ? h('div', { class: 'row ss-name-add' }, nameInput,
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => addDraft() }, icon('plus', 'ico--sm'), 'Add')) : null,
      nameErr,
      admin ? h('div', { class: 'row' }, saveNames, changed ? h('button', { class: 'btn btn--ghost btn--sm', type: 'button', onclick: () => { draft = [...S.settings.host_names]; paintNames(); } }, 'Undo changes') : null,
        changed ? h('span', { class: 'setting-note' }, 'Not saved yet.') : null) : h('p', { class: 'setting-note' }, 'Only an admin can change them.'));
  }
  function addDraft() {
    const v = nameInput.value.trim().toLowerCase();
    nameErr.hidden = true;
    if (!v) return;
    if (!/^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/.test(v) || v.length > 253) {
      replace(nameErr, icon('warn'), 'A host name has letters, digits, hyphens and dots, such as sentry-mate.local or an address such as 192.0.2.20.');
      nameErr.hidden = false;
      return;
    }
    if (!draft.includes(v)) draft.push(v);
    if (draft.length > 10) { draft.pop(); replace(nameErr, icon('warn'), 'The certificate takes up to 10 names.'); nameErr.hidden = false; return; }
    nameInput.value = '';
    paintNames();
  }
  // the person's unsaved edits (names added, names removed) put on top of another list
  function mergeDraft(base, onto) {
    const added = draft.filter((n) => !base.includes(n));
    const removed = base.filter((n) => !draft.includes(n));
    const out = onto.filter((n) => !removed.includes(n));
    added.forEach((n) => { if (!out.includes(n)) out.push(n); });
    return out.slice(0, 10);
  }
  // add: one name on top of the saved list, and the draft keeps its unsaved edits; without it the draft as it is when
  // its turn comes. What was edited while it was sent stays unsaved.
  const putNames = (add = null) => saves.run(async () => {
    const before = [...(S.settings.host_names || [])];
    const list = add ? [...new Set([...before, add])] : [...draft];
    if (JSON.stringify(list) === JSON.stringify(before)) return;
    nameErr.hidden = true;
    try {
      await patchNow({ host_names: list });
      draft = mergeDraft(add ? before : list, S.settings.host_names);
      flash('Host names saved. The public ones go into the next certificate the server makes; the one in use keeps its names until then.');
      paintNames(); paintHosting();
    } catch (e) {
      if (isLeft(e)) return;
      if (isLeft(e.unread)) { flash(THEIRS, { kind: 'info' }); return; }
      if (e.status !== 409) { nameWrong(errText(e)); return; }
      if (e.unread) {
        // (the draft stays: saving again asks again)
        nameWrong(`Someone else changed the server settings meanwhile, and theirs could not be read: ${errText(e.unread)} ${add ? 'Try again.' : 'Your changes are still here: save again.'}`);
        return;
      }
      draft = mergeDraft(before, S.settings.host_names);
      paintNames(); paintHosting();
      flash(add ? THEIRS
        : 'Someone else changed the server settings meanwhile. Your additions and removals are kept on top of their list below: check it and save again.', { kind: 'info' });
    }
  });
  // the button in the check: saves only this name on top of the saved list, never the panel's unsaved edits
  function addName(n) {
    const saved = S.settings.host_names || [];
    if (saved.includes(n)) return;
    if (saved.length >= 10) { flash('The certificate takes up to 10 names. Remove one with Change names under Certificate first.', { kind: 'error' }); return; }
    putNames(n);
  }

  /* ---------------------------------------------------------------- the certificate, the recovery key and backups */
  // how it stands, by the server's notices (null: they could not be read)
  function certRow() {
    if (!S.notices) return checkRow('info', 'The certificate\'s expiry could not be read', 'Reload the page to read it again.');
    const cert = S.notices.find((n) => n.code === 'certificate_expired' || n.code === 'certificate_expiring');
    if (!cert) return checkRow('ok', 'Certificate in order', 'The server reports no problem with its certificate. It keeps the same SHA-256 across restarts, updates and moves, until a new one is made.');
    const { expires_ms: ends, days } = cert.detail || {};
    const over = cert.code === 'certificate_expired';
    const left = over || days == null ? '' : days < 1 ? ' (in less than a day)' : ` (in ${format(days, 'count')} ${days === 1 ? 'day' : 'days'})`;
    return checkRow('warn', over ? `The certificate expired${ends ? ` ${date(ends, tz)}` : ''}` : `The certificate expires ${ends ? date(ends, tz) : 'soon'}${left}`,
      certOwn()
        ? h('span', null, over ? 'Browsers and the CAN Bridges refuse it.' : 'After that browsers and the CAN Bridges refuse the connection.', ' It is your own certificate, so the server cannot make a new one: renew it where you got it, then put the new ', mono('cert.pem'), ' and ', mono('key.pem'), ' in ', mono('data/tls'), ' and start the container again. A new certificate has a new SHA-256: enter it again in each CAN Bridge.')
        : h('span', null, over ? 'Browsers and the CAN Bridges refuse it. ' : '',
          certAdmin ? `Make a new one ${over ? 'now' : 'before then'} with Make a new certificate.` : `An admin who sees every car can make a new one${over ? '' : ' before then'}.`,
          ' A new certificate has a new SHA-256: enter it again in each CAN Bridge.'));
  }
  let keyUnsaved = S.notices ? S.notices.some((n) => n.code === 'recovery_key_unsaved') : null;
  const keyBtn = (label, run, kind = '') => h('button', { class: ['btn', 'btn--sm', kind && `btn--${kind}`], type: 'button', onclick: async () => {
    const r = await run(ctx, { tz });
    if (!r || !ctx.alive()) return;
    keyUnsaved = r === 'unsaved';
    paintKey();
  } }, label);
  // the recovery key: no shell needed to save, show again or replace it (an admin who sees every car: it opens every
  // car's history, and the server answers 403 to another)
  const keyAdmin = admin && ctx.me?.cars === 'all';
  function keyRow() {
    // (only an admin who sees every car is told whether the key is still on the server: no notice says nothing here)
    if (!keyAdmin) {
      return checkRow('info', 'Recovery key', 'An admin who sees every car sees here whether it is saved away from the server, and can show it again or make a new one.');
    }
    if (keyUnsaved == null) return checkRow('info', 'Whether the recovery key is saved could not be read', 'Reload the page to read it again.');
    if (keyUnsaved) {
      return checkRow('warn', 'The recovery key is not marked as saved yet',
        h('span', null, 'Until you say it is saved, the server keeps a copy of it in its keys folder. ',
          'Show it again (your password first), keep it in a password manager or on paper away from the server, then tick "I have saved it": the server deletes its copy.'),
        h('div', { class: 'row ss-keyacts' }, keyBtn('Show the key again', showRecoveryKey, 'primary'), keyBtn('I have saved it already', markKeySaved), keyBtn('Make a new recovery key', newRecoveryKey, 'ghost')));
    }
    return checkRow('ok', 'Recovery key saved',
      h('span', null, 'Saved away from the server; the server keeps no copy. ',
        'Lost it, or someone saw it? Make a new one: the old one stops working at once, and export files and backups made before still need the old one.'),
      keyBtn('Make a new recovery key', newRecoveryKey));
  }
  let keyEl = null;
  function paintKey() { const n = keyRow(); if (keyEl) keyEl.replaceWith(n); keyEl = n; }
  paintKey();
  // the certificate in use: its SHA-256, its names and the CAN Bridge's upload address, each to copy, and a
  // new one made here (no shell, no restart)
  // where a CAN Bridge sends its logs (core/address.js). The CAN Bridge pins the certificate's SHA-256, so it need not be
  // a name in the certificate.
  const uploadTo = () => addressPart({ network: S.network, kind: 'upload', who: 'the CAN Bridge', draw: (at) => {
    if (!at) return h('span', { class: 'faint' }, 'Choose or enter the address first.');
    const address = rhUrl('https', at, '/api/can/logs'), v = addressEl(address);
    return h('span', { class: 'ss-upaddr' }, v, copyValue(address, v));
  } });
  const certBox = h('div', { class: 'ss-cert' });
  const certSide = h('span', { class: 'ss-cert-side' });
  function paintCert() {
    const c = S.network?.certificate || null;
    const rows = [];
    if (c?.sha256) {
      const v = shaGroups(c.sha256);
      rows.push(h('div', { class: 'ss-fact' }, h('dt', null, 'SHA-256', tip('The CAN Bridge app needs this SHA-256 in its upload settings.', 'the SHA-256')),
        h('dd', null, v, copyValue(c.sha256, v))));
    }
    if (c?.names?.length) {
      rows.push(h('div', { class: 'ss-fact', cover: 'docs.env.web.virtual-host' }, h('dt', null, 'Names', tip('Anyone who can reach this server can read these names in its certificate, without signing in.', 'the names in the certificate')),
        h('dd', null, h('ul', { class: 'ss-cert-names' }, c.names.map((n) => h('li', null, h('code', { class: 'mono ss-value' }, n)))),
          admin ? h('button', { class: 'btn btn--ghost btn--sm ss-names-btn', type: 'button', onclick: () => changeNames() }, icon('settings', 'ico--sm'), 'Change names') : null)));
    }
    if (S.network) {
      rows.push(h('div', { class: 'ss-fact ss-fact--upload' }, h('dt', null, 'Upload to', tip('The address the CAN Bridge app uploads its logs to: enter it in its upload settings.', 'the CAN Bridge upload address')),
        h('dd', null, uploadTo())));
    }
    const told = (c?.names || []).filter(homeName);
    const toldNames = told.map((n, i) => [i ? ', ' : '', mono(n)]);
    replace(certBox,
      rows.length ? h('dl', { class: 'ss-facts' }, rows) : h('p', { class: 'note' }, 'The server did not say which certificate it runs with.'),
      c?.sha256 ? h('p', { class: 'ss-cert-pin' }, 'The CAN Bridge pins this SHA-256, so the names in the certificate need not match the host name it uploads to.') : null,
      told.length ? h('p', { class: 'ss-cert-told' }, icon('info', 'ico--sm'), ' Strangers who can reach this server can read these names of your home network in its certificate: ', toldNames, '. ',
        certOwn() ? 'To take them out, use a certificate without them.'
          : S.settings.cert_private_names ? 'They are in it because Change names says so.'
            : 'A new certificate leaves them out, but then each CAN Bridge needs the new SHA-256, each paired Sentry USB the new pin, the Stream Deck a new link, and browsers ask again.') : null,
      certOwn()
        ? h('p', { class: 'ss-cert-own' }, 'This is your own certificate (the ', mono('cert.pem'), ' in ', mono('data/tls'), '), so the server never replaces it. To change it, put the new ', mono('cert.pem'), ' and ', mono('key.pem'), ' there and start the container again. For a certificate the server makes instead, delete ', mono('data/tls/cert.pem'), ' and start it again.')
        : null);
    // (the button keeps its place, and so the focus, when the panel is drawn again)
    if (certOwn() || !certAdmin) certSide.replaceChildren();
    else if (!certSide.firstChild) certSide.append(h('button', { class: 'btn btn--sm', type: 'button', onclick: () => makeCertificate() }, icon('reset', 'ico--sm'), 'Make a new certificate'));
  }
  paintCert();
  // the names the next certificate is made for: localhost and the saved host names, without the ones of the home
  // network unless an admin asked for them (what the server does)
  const stays = (n) => homeName(n) && !S.settings.cert_private_names;
  const nextNames = () => ['localhost', ...(S.settings.host_names || []).filter((n) => n.toLowerCase() !== 'localhost' && !stays(n))];
  async function makeCertificate() {
    const names = nextNames(), out0 = (S.settings.host_names || []).filter(stays);
    // a paired Sentry USB pins the certificate: the server says so first, and goes on once it was read
    let told = false;
    const out = await askPassword(ctx, {
      title: 'Make a new certificate',
      intro: h('div', { class: 'ss-newcert' },
        h('p', null, 'The server makes a new certificate and uses it at once on both ports, without a restart. Before you go on:'),
        h('ul', { class: 'ss-newcert-list' },
          h('li', null, h('b', null, 'The SHA-256 changes. '), 'The CAN Bridge app\'s uploads are refused until you enter the new SHA-256 in its upload settings. A paired Sentry USB needs the new pin, and a Stream Deck a new link.'),
          h('li', null, h('b', null, 'Browsers ask again '), 'to accept the new certificate, on every device that opens these pages.'),
          h('li', null, h('b', null, 'The names in it: '), h('span', { class: 'ss-newcert-names' }, names.map((n, i) => [i ? ', ' : '', h('code', { class: 'mono' }, n)])), '. Change them first with Change names, if one is missing.'),
          out0.length ? h('li', null, h('b', null, 'Left out: '), h('span', { class: 'ss-newcert-names' }, out0.map((n, i) => [i ? ', ' : '', h('code', { class: 'mono' }, n)])), ', so strangers can\'t read them. The addresses shown to you still use them.') : null)),
      submit: 'Make a new certificate', danger: true,
      run: (cred) => ctx.api.post('network/certificate', told ? { ...cred, paired_pis: true } : cred).catch((e) => {
        if (e.code === 'paired_pis') { told = true; e.message += ' To go on, press Make a new certificate again.'; }
        throw e;
      }),
    });
    if (!out || !ctx.alive()) return;
    try { S.network = await ctx.api.get('network'); } catch { S.network = { ...(S.network || {}), certificate: { names: out.names, sha256: out.sha256 }, upload_address: out.upload_address }; }
    if (!ctx.alive()) return;
    readCert(); paintCert(); paintHosting();
    // (what was wrong with the old one is not said of the new one; not waited for: the new SHA-256 shows at once, also
    // where this browser does not take the new certificate yet)
    ctx.api.get('notices', null, { fresh: true }).catch(() => null).then((got) => {
      if (!ctx.alive()) return;
      S.notices = got?.items || null;
      const stands = certRow();
      certLine.replaceWith(stands);
      certLine = stands;
    });
    const v = shaGroups(out.sha256);
    const pin = told && out.tls_pin ? shaGroups(out.tls_pin) : null;
    await openDialog({
      title: 'The new certificate is in use', wide: true,
      body: h('div', { class: 'ss-newcert' },
        h('p', null, 'Enter this SHA-256 in each CAN Bridge app\'s upload settings now: until then it refuses this server.'),
        h('div', { class: 'ss-fact ss-fact--big' }, h('p', { class: 'ss-fact-label' }, 'New SHA-256'), v, copyValue(out.sha256, v)),
        pin ? [h('p', null, 'Enter this pin on each paired Sentry USB (', CC_PI.link, '): until then it cannot connect. It is not the SHA-256 above.'),
          h('div', { class: 'ss-fact ss-fact--big' }, h('p', { class: 'ss-fact-label' }, 'New pin for Sentry USB'), pin, copyValue(out.tls_pin, pin))] : null,
        h('p', { class: 'note' }, 'Reload this page to accept the new certificate in this browser.')),
      actions: [{ label: 'Done', value: true, kind: 'primary', focus: true }],
    });
  }
  // one panel: the certificate's figures on the left, how the certificate, the recovery key and the encryption at rest
  // stand on the right (one line each; a warning keeps its words), one above the other when narrow
  let certLine = certRow();
  const safety = panel({ title: 'Certificate, recovery key and backups', icon: 'lock', pad: true, cls: 'ss-safety', id: 'certificate', side: admin ? certSide : null },
    h('div', { class: 'ss-safety-grid' }, certBox, h('ul', { class: 'ss-checks ss-status' },
      certLine,
      checkRow('ok', 'Everything is encrypted at rest',
        h('span', null, 'Logs, the database, tokens and the certificate\'s key are sealed. A backup is a copy of the data folder: it opens only with the key file (kept apart in ', mono('/keys'), ') or the recovery key, so keep those out of the same backup.')),
      keyEl)));

  /* ---------------------------------------------------------------- who you are, and the rules of access (a hover) */
  // the rules the page used to spell out, now one hover title on the "?" beside Sessions and audit log (and Help)
  const ACCESS_RULES = [
    'Nothing without signing in: every page and API call needs a session.',
    `Two roles. Admin: ${ROLE_TEXT.admin} Watch-only: ${ROLE_TEXT.watch}`,
    'A car not on an account\'s list looks like a car that does not exist.',
    'Passwords travel only over HTTPS; never type one on a plain HTTP page.',
    'Five wrong passwords for one name in a minute, or 30 from one address, and sign-in waits a minute.',
    'A session lasts 30 days in its browser.',
    'Cars never sign in: a CAN Bridge uploads with its car\'s upload token.',
    'Every change is recorded in the audit log.',
  ].join('\n');
  const youLine = h('p', { class: 'ss-you' }, 'Signed in as ', h('b', null, me.name || DASH), ' ', pill(ROLE[me.role] || me.role || DASH, { tone: me.role === 'admin' ? 'warm' : 'plain' }),
    ' ', h('span', { class: 'nowrap' }, me.cars === 'all' ? 'sees every car' : `sees ${format(Array.isArray(me.cars) ? me.cars.length : 0, 'count')} ${Array.isArray(me.cars) && me.cars.length === 1 ? 'car' : 'cars'}`,
    h('a', { class: 'ss-help', href: state.buildUrl('help'), title: ACCESS_RULES, 'aria-label': `How access works: ${ACCESS_RULES}` }, icon('question', 'ico--sm'))));

  /* ---------------------------------------------------------------- accounts (admin) */
  const carsText = (cars) => {
    if (cars === 'all') return 'All cars';
    if (!Array.isArray(cars) || !cars.length) return 'No cars';
    const names = cars.map((c) => carName.get(c) || c);
    return names.length > 3 ? `${names.slice(0, 3).join(', ')} and ${names.length - 3} more` : names.join(', ');
  };
  const focusAccount = query.account || null;
  const accountsTable = admin ? dataTable(ctx, {
    title: 'Accounts', icon: 'user', rows: S.accounts, label: 'Accounts that can sign in', csvName: 'accounts',
    note: 'Edit an account to change its role, its cars or its password.',
    noteMore: 'Everyone who can sign in, with what they may see. Two-step sign-in is turned on by each person for their own account (under Two-step sign-in); an admin can require it for everyone or from outside the home network.',
    side: h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: () => editAccount(null) }, icon('plus', 'ico--sm'), 'Add account'),
    sort: { key: 'name', dir: 'asc' },
    columns: [
      { key: 'name', label: 'Name', sort: true, render: (a) => h('span', { class: 'row ss-acc' }, h('b', null, a.name),
        a.id === me.id ? tag('you', 'live') : null, a.password_needed ? tag('Password needed', 'warm') : null, a.id === focusAccount ? tag('from the audit log', 'warm') : null) },
      { key: 'role', label: 'Role', sort: true, render: (a) => pill(ROLE[a.role] || a.role, { tone: a.role === 'admin' ? 'warm' : 'plain' }), csv: (a) => ROLE[a.role] || a.role },
      { key: 'cars', label: 'Cars it sees', value: (a) => (a.cars === 'all' ? -1 : a.cars.length), sort: true, render: (a) => carsText(a.cars), csv: (a) => (a.cars === 'all' ? 'all' : a.cars.map((c) => carName.get(c) || c).join('; ')) },
      { key: 'two_step', label: 'Two-step sign-in', sort: true, render: (a) => (a.two_step ? h('span', { class: 'ok' }, 'On') : h('span', { class: 'faint' }, 'Password only')), csv: (a) => (a.two_step ? 'on' : 'no') },
      { key: 'created_ms', label: `Made (${zone})`, sort: true, render: (a) => date(a.created_ms, tz), csv: timeColumn(`Made (${isoNote})`, 'created_ms', tz) },
      { key: 'act', label: 'Change', csv: false, render: (a) => h('div', { class: 'row ss-acts' },
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => editAccount(a) }, 'Edit'),
        S.controlUsed ? h('button', { class: 'btn btn--sm', type: 'button', 'aria-label': `Car control of ${a.name}`, title: `What ${a.name} may do with each car`, onclick: () => accessDialog(ctx, { account: a, carName: (c) => carName.get(c) || c }) }, 'Car control') : null,
        h('button', { class: 'btn btn--sm btn--ghost', type: 'button', disabled: a.id === me.id,
          title: a.id === me.id ? 'You cannot remove the account you are signed in with' : null, onclick: () => removeAccount(a) }, 'Remove')) },
    ],
    empty: () => emptyState({ icon: 'user', title: 'No accounts', text: 'There is always at least one admin; this list is empty only while it loads.' }),
  }) : null;
  const goneNote = admin && focusAccount && !S.accounts.some((a) => a.id === focusAccount)
    ? h('p', { class: 'note ss-gone' }, icon('info', 'ico--sm'), ' The account from the audit log entry has been removed since.') : null;

  async function refreshAccounts() {
    await loadAccounts();
    if (!ctx.alive()) return;
    accountsTable.setRows(S.accounts);
  }

  function carPicker(current) {
    const all = field({ label: 'All cars, also cars that appear later', name: 'all_cars', type: 'checkbox', value: current === 'all' });
    const chosen = new Set(current === 'all' ? [] : current || []);
    const first = [...chosen];
    let soldOpen = false;
    const search = h('input', { class: 'input', type: 'search', placeholder: 'Find a car', 'aria-label': 'Find a car' });
    const list = h('div', { class: 'ss-carlist', role: 'group', 'aria-label': 'Cars this account sees' });
    const count = h('p', { class: 'form-hint' });
    const paint = () => {
      const q = search.value.trim().toLowerCase();
      const shown = S.cars.filter((c) => !q || c.name.toLowerCase().includes(q) || (c.model || '').toLowerCase().includes(q));
      // sold cars wait behind "Sold cars (n)" unless this account sees them already or they are searched for
      const { main, sold } = soldParts(shown, [...first, ...chosen], { search: !!q });
      const row = (c) => h('label', { class: 'check' },
        h('input', { type: 'checkbox', checked: chosen.has(c.id), onchange: (e) => { if (e.target.checked) chosen.add(c.id); else chosen.delete(c.id); paintCount(); } }),
        h('span', null, c.name, c.model ? h('span', { class: 'faint' }, ` · ${c.model}`) : null), state.isSold(c) ? h('span', { class: 'tag tag--plain' }, 'Sold') : null);
      replace(list, shown.length ? [main.map(row), soldToggle(sold.length, soldOpen, () => { soldOpen = !soldOpen; paint(); }), soldOpen ? sold.map(row) : null] : h('p', { class: 'faint' }, S.cars.length ? 'No car matches.' : 'No cars yet.'));
    };
    const paintCount = () => { err.hidden = true; count.textContent = all.value() ? 'Sees every car, now and later.' : `${format(chosen.size, 'count')} of ${format(S.cars.length, 'count')} cars chosen.`; };
    const box = h('div', { class: 'ss-carpick' }, search, list);
    const toggle = () => { box.hidden = all.value(); paintCount(); };
    all.input.addEventListener('change', toggle);
    search.addEventListener('input', paint);
    const err = h('p', { class: 'form-error', role: 'alert', hidden: true });
    paint(); toggle();
    return {
      focus: () => all.input.focus(),
      el: h('div', { class: 'form-row' }, h('span', { class: 'form-label' }, 'Cars it sees'), all.el, box, count, err),
      value: () => (all.value() ? 'all' : [...chosen]),
      setError: (t) => { err.hidden = !t; if (t) replace(err, icon('warn'), t); else err.replaceChildren(); },
    };
  }

  const LAST_FULL_ADMIN = 'This is the last admin who sees every car. Give another admin all cars first.';

  // what an account gave out that works on without it (`still_on` in the answer of its change or removal): said once,
  // with where to turn each off
  function sayStillOn(name, list) {
    if (!list?.length) return;
    const at = {
      stream_deck: ['The Stream Deck link', 'settings-integrations', 'Settings: Integrations'],
      mqtt_login: ['MQTT broker login', 'settings-integrations', 'Settings: Integrations'],
      upload_token: ['Upload token for', 'settings-cars', 'Settings: Cars'],
    };
    openDialog({
      title: `Still working: what ${name} made`,
      body: [h('p', null, `These keep working without ${name}, so that nothing in a car or at home stops by itself. Whoever has one can still use it: turn off or make again what ${name} should no longer have.`),
        h('ul', null, list.filter((x) => at[x.kind]).map((x) => {
          const [what, page, label] = at[x.kind];
          return h('li', null, x.kind === 'stream_deck' ? what : `${what} ${x.name || 'a new car'}`, ': ', h('a', { class: 'link', href: state.buildUrl(page), onclick: (e) => e.target.closest('dialog')?.close() }, label));
        }))],
    });
  }

  function editAccount(a) {
    const isNew = !a;
    // where a new account signs in: the address this page was opened at, unless it is the server's own (localhost),
    // which no other device can use
    const signInAt = isNew && !rhLoopback(loc.hostname) ? loc.origin : null;
    let left = null;
    const name = field({ label: 'Name', name: 'name', value: a?.name || '', required: true, hint: 'What they type to sign in. 1 to 64 characters.', attrs: { maxlength: 64, autocomplete: 'off' } });
    const password = field({ label: isNew ? 'Password' : 'New password', name: 'password', type: 'password', required: isNew,
      hint: isNew ? 'Tell it to them in person or over a channel you trust.' : 'Leave empty to keep the current password.',
      attrs: { autocomplete: 'new-password' } });
    const role = field({ label: 'Role', name: 'role', type: 'select', value: a?.role || 'watch',
      options: [['watch', `Watch-only: ${ROLE_TEXT.watch}`], ['admin', `Admin: ${ROLE_TEXT.admin}`]] });
    // the server asks for the acting admin's own password again before every account change (and the code, with
    // two-step sign-in on): sent as confirm_password and code
    const own = field({ label: 'Your password', name: 'confirm_password', type: 'password', required: true,
      hint: `The password you sign in with as ${me.name || 'this account'}: an account change asks for it again.`, attrs: { autocomplete: 'current-password' } });
    const code = field({ label: 'Code from your authenticator app', name: 'code', hint: CODE_HINT,
      attrs: codeAttrs() });
    code.el.hidden = !(me.two_step || me.two_step_required);
    const cars = carPicker(a ? a.cars : []);
    const carsField = { name: 'cars', path: 'cars', input: { checkValidity: () => true, getAttribute: () => null, focus() {} }, setError: cars.setError, value: cars.value, el: cars.el };
    // what the change does to what the account may send: said before it is saved
    const effect = h('div', { class: 'ss-effect', role: 'status', hidden: true });
    const effectField = { name: 'effect', input: carsField.input, setError() {}, value: () => undefined, el: effect };
    let grants = null;
    const sayEffect = () => {
      if (!grants) return;
      const now = cars.value(), sees = (c) => now === 'all' || now.includes(c);
      const names = (list) => list.map((c) => carName.get(c.car) || c.car).join(', ');
      const given = grants.filter((c) => c.grant || c.admin_cc), lost = given.filter((c) => !sees(c.car)), kept = given.filter((c) => sees(c.car) && c.grant);
      const toAdmin = a.role !== 'admin' && role.input.value === 'admin', toWatch = a.role === 'admin' && role.input.value === 'watch';
      const on = grants.filter((c) => c.on && sees(c.car));
      replace(effect,
        lost.length ? h('p', { class: 'note warn' }, `Car control of ${names(lost)} is taken away for good: what you gave ${a.name} there is removed, and does not come back with the car.`) : null,
        toAdmin ? h('p', { class: 'note warn' }, `As an admin, ${a.name} can send every command that is on for their cars, unlock included${on.length ? `: now ${names(on)}` : ''}.`) : null,
        toWatch ? h('p', { class: 'note' }, kept.length ? `Watch-only again, ${a.name} may do what was given before on ${names(kept)}. Look at it with Car control, in the list.` : `Watch-only, ${a.name} can send no command until you allow it with Car control, in the list.`) : null);
      effect.hidden = !effect.firstChild;
    };
    if (a && S.controlUsed) {
      ctx.api.get(ccAccountPath(a.id), null, { maxAgeMs: 0 }).then((r) => { grants = r.cars || []; sayEffect(); }, () => {});
      for (const t of ['change', 'click']) { role.el.addEventListener(t, () => setTimeout(sayEffect)); cars.el.addEventListener(t, () => setTimeout(sayEffect)); }
    }
    const f = form({
      fields: [name, password, role, carsField, effectField, own, code], submit: isNew ? 'Add account' : 'Save changes',
      secondary: h('button', { class: 'btn btn--ghost', type: 'button', onclick: (e) => e.target.closest('dialog')?.close() }, 'Cancel'),
      async onSubmit(v) {
        // (a new account that sees nothing is a slip; one there is may have its cars taken away)
        if (isNew && !v.cars.length && (S.cars.length || me.cars === 'all')) {
          cars.setError(me.cars === 'all' ? 'Choose at least one car, or tick All cars.' : 'Choose at least one car.');
          cars.focus();
          return;
        }
        const body = { name: v.name.trim(), role: v.role, cars: v.cars };
        if (v.password) {
          if (!(await passwordOk(body.name, v.password, password.input))) return;
          body.password = v.password;
        }
        body.confirm_password = v.confirm_password;
        if (!code.el.hidden && v.code) body.code = codeValue(v.code);
        try {
          if (isNew) {
            await ctx.api.post('accounts', body);
            if (!signInAt || !ctx.alive()) flash(`${body.name} can sign in now, as ${ROLE[body.role].toLowerCase()}.`);
          } else {
            left = (await ctx.api.patch(`accounts/${enc(a.id)}`, { version: a.version, ...body }))?.still_on;
            flash(`${body.name} saved.`);
          }
        } catch (e) {
          if (e.status === 409 && e.code === 'stale_version') {
            await refreshAccounts();
            f.setMessage('Someone else changed this account meanwhile. Close this, look at their change, and try again.');
            return;
          }
          if (e.code === 'name_taken') { name.setError('That name is taken.'); return; }
          if (e.code === 'last_admin') { role.setError('This is the last admin. Make another account an admin first.'); return; }
          if (e.code === 'last_full_admin') { (v.role === 'admin' ? cars : role).setError(LAST_FULL_ADMIN); return; }
          if (e.code === 'wrong_password' || e.code === 'password_needed') { own.setError(v.confirm_password ? 'That is not your password. Type the one you sign in with.' : 'Type your password to go on.'); own.input.focus(); own.input.select(); return; }
          if (e.code === 'wrong_two_step' || e.code === 'wrong_code') { code.el.hidden = false; code.setError(v.code ? 'That code is not right. Type the one your authenticator app shows now.' : 'Your account has two-step sign-in: type the code from your authenticator app as well.'); code.input.focus(); return; }
          throw e;
        }
        f.el.closest('dialog')?.close();
        if (signInAt && ctx.alive()) {
          openDialog({ title: `${body.name} can sign in now`,
            body: h('p', { class: 'ss-signin' }, h('span', null, `${body.name} can sign in at `, h('code', { class: 'mono' }, signInAt), ` as ${body.role === 'admin' ? 'an admin' : 'watch-only'}.`), copyBtn(signInAt, 'Copy', 'the address')),
            actions: [{ label: 'Done', value: null, kind: 'primary', focus: true }] });
        }
        if (ctx.alive()) await refreshAccounts();
        sayStillOn(a?.name, left); // (said once, so also when the page was left meanwhile)
      },
    });
    openDialog({ title: isNew ? 'Add an account' : `Edit ${a.name}`, body: f.el, actions: [], wide: true });
    name.input.focus();
  }

  async function removeAccount(a) {
    let left = null;
    const ok = await askPassword(ctx, {
      title: `Remove ${a.name}?`,
      intro: h('p', null, `${a.name} can no longer sign in, and every session of theirs ends now. Their changes stay in the audit log.`),
      submit: 'Remove account', danger: true,
      run: async (cred) => {
        try {
          left = (await ctx.api.send('DELETE', `accounts/${enc(a.id)}`, { confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) }))?.still_on;
        } catch (e) {
          if (isLeft(e) || e.code === 'wrong_password' || e.code === 'wrong_two_step' || e.status === 429) throw e;
          if (e.code === 'wrong_code') { e.code = 'wrong_two_step'; throw e; }
          flash(e.code === 'last_admin' ? 'This is the last admin. Make another account an admin first.' : e.code === 'last_full_admin' ? LAST_FULL_ADMIN : `Could not remove ${a.name}: ${errText(e)}`, { kind: 'error' });
          return false;
        }
        return true;
      },
    });
    if (!ok) return;
    flash(`${a.name} was removed.`);
    if (ctx.alive()) await refreshAccounts();
    sayStillOn(a.name, left);
  }


  /* ---------------------------------------------------------------- two-step sign-in (everyone), and the rule (admin) */
  // One's own two-step sign-in: GET /me/two-step, POST /me/two-step (the secret and its otpauth address),
  // POST /me/two-step/confirm (password and the first code: the recovery codes, shown once), DELETE /me/two-step and
  // POST /me/two-step/recovery-codes (password and a code). The rule (admin): GET and PUT /two-step-policy.
  const tsBody = h('div', { class: 'ss-twostep' });
  const cancelBtn = twoCancelBtn;
  const ownPassword = () => twoOwnPassword(me);
  async function loadTwoStep() {
    try { S.twoStep = await ctx.api.get('me/two-step'); } catch { /* the panel keeps what it had */ }
    if (S.twoStep) me.two_step = !!S.twoStep.enabled;
  }
  async function turnOnTwoStep() {
    const r = await confirmTwoStep(ctx, me);
    if (r?.already) { await loadTwoStep(); paintTwoStep(); return; }
    if (!r) return;
    me.two_step = true;
    if (ctx.alive()) {
      await loadTwoStep();
      paintTwoStep();
      paintCarCommands();
      if (admin) refreshAccounts();
    }
    flash('Two-step sign-in is on.');
    await recoveryDialog(r.codes, 'Your recovery codes'); // (shown once: also when the page was left meanwhile)
  }
  // the password and a code again, then run({ password, code }); the dialog stays open on a wrong one
  function ownAgain({ title, intro, submit, danger = false, run }) {
    const password = ownPassword();
    const code = ownCode('Code from your authenticator app');
    let result = null;
    const f = form({
      fields: [password, code], submit, secondary: cancelBtn(),
      async onSubmit(v) {
        try { result = await run({ password: v.password, code: codeValue(v.code) }); } catch (e) {
          if (ownWrong(e, password, code, v)) return;
          if (e.code === 'two_step_kept') { f.setMessage('The rule asks every account for two-step sign-in, so it cannot be turned off. An admin can change the rule.'); return; }
          throw e;
        }
        f.el.closest('dialog')?.close();
      },
    });
    if (danger) f.el.querySelector('button[type="submit"]')?.classList.replace('btn--primary', 'btn--danger');
    const done = openDialog({ title, body: [intro, f.el], actions: [] });
    password.input.focus({ preventScroll: true });
    return done.then(() => f.running).then(() => result);
  }
  async function newRecoveryCodes() {
    const out = await ownAgain({
      title: 'New recovery codes',
      intro: h('p', null, 'The recovery codes you have now stop working. You get ten new ones, shown once.'),
      submit: 'Make new codes', run: (cred) => ctx.api.post('me/two-step/recovery-codes', cred),
    });
    if (!out) return;
    if (ctx.alive()) { await loadTwoStep(); paintTwoStep(); }
    await recoveryDialog(out.recovery_codes || [], 'Your new recovery codes'); // (as above)
  }
  async function turnOffTwoStep() {
    const out = await ownAgain({
      title: 'Turn off two-step sign-in?',
      intro: h('p', null, 'After this your password alone signs in to your account, and your recovery codes stop working.'),
      submit: 'Turn off', danger: true, run: (cred) => ctx.api.send('DELETE', 'me/two-step', cred),
    });
    if (!out || !ctx.alive()) return;
    me.two_step = false;
    await loadTwoStep();
    paintTwoStep();
    paintCarCommands();
    if (admin) refreshAccounts();
    flash('Two-step sign-in is off.');
  }
  async function saveRule(key, box) {
    const want = box.checked;
    // the switch is drawn again from what the server has when the dialog closes: back as it was if cancelled
    const risky = key === 'everyone' && want && !me.two_step;
    const out = await askPassword(ctx, {
      title: want ? 'Require two-step sign-in?' : 'Stop requiring two-step sign-in?',
      intro: h('div', null,
        h('p', null, key === 'everyone'
          ? (want ? 'Every account will need a code from an authenticator app after its password. An account without it can only set it up until it has.' : 'Accounts that have two-step sign-in on keep it; the others can sign in with a password alone again.')
          : (want ? 'Signing in from outside the home network will need a code from an authenticator app after the password. An account without two-step sign-in cannot sign in from outside.' : 'Signing in from outside the home network needs no code any more, unless the rule for every account is on.')),
        risky ? h('p', { class: 'form-error ss-warn' }, icon('warn'), ' Your own account has no two-step sign-in yet: after this you must set it up next, before you can use anything else.') : null),
      submit: 'Save the rule',
      run: async (cred) => {
        try {
          // only the switch that was changed: the other may have been set elsewhere since this page was opened
          return await ctx.api.put('two-step-policy', { [key]: want, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
        } catch (e) {
          if (e.code === 'wrong_code') e.code = 'wrong_two_step';
          throw e;
        }
      },
    });
    if (out && ctx.alive()) {
      S.policy = { everyone: !!out.everyone, outside: !!out.outside };
      if (S.twoStep) S.twoStep.required = S.policy;
      flash('Saved the two-step rule.');
    }
    if (ctx.alive()) paintTwoStep();
  }
  function paintTwoStep() {
    const t = S.twoStep;
    const on = !!t?.enabled;
    const left = t?.recovery_codes_left;
    const own = !t
      ? h('p', { class: 'note' }, 'This page could not read your two-step sign-in. Reload it to try again.')
      : setting('Your two-step sign-in',
        on
          ? [pill('On', { tone: 'warm' }), left == null ? '' : ` ${format(left, 'count')} recovery ${left === 1 ? 'code' : 'codes'} left.`, tip('After your password, a code from your authenticator app.', 'your two-step sign-in')]
          : [pill('Off', { tone: 'plain' }), ' Password only.', tip('Your password alone signs in. Turn it on to add a six-digit code from an authenticator app.', 'your two-step sign-in')],
        on
          ? h('div', { class: 'row ss-acts' },
            h('button', { class: 'btn btn--sm', type: 'button', onclick: () => newRecoveryCodes() }, 'New recovery codes'),
            h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => turnOffTwoStep() }, 'Turn off'))
          : h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: once(() => turnOnTwoStep()) }, 'Turn on'));
    if (own?.classList) own.classList.add('ss-row');
    const rule = admin && S.policy ? setting(['Where it is required', !me.two_step ? tip('Your own account has no two-step sign-in yet: if you turn on "Require it for every account", you must set it up next.', 'requiring it') : null], null,
      h('div', { class: 'ss-rule' },
        h('label', { class: 'check' }, h('input', { type: 'checkbox', name: 'rule-everyone', checked: !!S.policy.everyone, disabled: !keyAdmin, onchange: (e) => saveRule('everyone', e.target) }), h('span', null, 'Require it for every account')),
        h('label', { class: 'check' }, h('input', { type: 'checkbox', name: 'rule-outside', checked: !!S.policy.outside, disabled: !keyAdmin, onchange: (e) => saveRule('outside', e.target) }), h('span', null, 'Require it from outside the home network')),
        // (the rule is every account's: the server answers 403 to an admin of some cars)
        keyAdmin ? null : h('p', { class: 'note' }, 'Only an admin who sees every car can change this, because it is for every account.'))) : null;
    replace(tsBody, own, rule);
  }
  paintTwoStep();
  const twoPanel = panel({ title: 'Two-step sign-in', icon: 'lock', pad: true, id: 'two-step' }, tsBody);

  /* ---------------------------------------------------------------- car commands (one's own steps before a risky one) */
  // only for who can send a car commands: a driver, and an admin once car control is set up (a viewer sends none)
  const carCmdBox = h('div', { class: 'ss-carcmd-body' });
  // the cars where this account may send a risky command (risky: false where it may not). With none, the steps are shown
  // only while one is set, so that it can be taken off
  const controls = () => {
    const all = (S.carCommands?.cars || []).filter((c) => c.role === 'driver' || (c.role === 'admin' && S.controlUsed));
    const risky = all.filter((c) => c.risky !== false), own = S.carCommands?.steps || {};
    return risky.length || !(own.password || own.code) ? risky : all;
  };
  function paintCarCommands() {
    const mine = controls();
    if (!mine.length) return;
    const c = S.carCommands;
    const two = !!(S.twoStep ? S.twoStep.enabled : c.two_step);
    const names = (list) => list.map((x) => carName.get(x.car) || x.car).join(', ');
    const step = (key, label) => {
      // an admin's minimum on every car of theirs is ticked and can't be taken off here; on some cars it is said
      const asked = mine.filter((x) => x.min[key]);
      const all = asked.length === mine.length;
      const box = riskBox({ label, risk: CC_RISK[key], checked: all || c.steps[key], disabled: all, name: `cc-own-${key}`,
        extra: asked.length ? h('p', { class: 'note' }, all ? 'Required by an admin.' : `Required by an admin on ${names(asked)}.`) : null,
        onchange: (on) => saveOwnStep(key, on) });
      return box.el;
    };
    const needsTwo = mine.filter((x) => x.min.code);
    const coded = mine.filter((x) => x.car_code);
    replace(carCmdBox,
      h('p', { class: 'note' }, 'Before your own risky commands, such as unlock, Sentry Mate always asks you to confirm. It can ask for more. This counts for you, on every car.'),
      c.outside_password ? h('p', { class: 'note' }, 'Away from your home network they always ask for your password.') : null,
      h('div', { class: 'cc-groups' }, step('password', 'Ask for my password'), two || c.steps.code ? step('code', 'Ask for my 2FA code') : null),
      two ? null : c.steps.code
        ? h('p', { class: 'warn cc-line' }, icon('warn', 'ico--sm'), needsTwo.length ? `Your risky commands are refused until you set up two-step sign-in: you ask for a 2FA code, and so does an admin on ${names(needsTwo)}.` : 'Your risky commands are refused until you set up two-step sign-in, or turn this off.')
        : needsTwo.length
        ? h('p', { class: 'warn cc-line' }, icon('warn', 'ico--sm'), `An admin asks for a 2FA code on ${names(needsTwo)}. Turn two-step sign-in on first: until then your risky commands are refused there.`)
        : h('p', { class: 'note' }, 'To be asked for a 2FA code, turn two-step sign-in on first.'),
      coded.length ? h('p', { class: 'note' }, `${names(coded)}: risky commands also ask for the car code, from the slot you were given on its Sentry USB.`) : null);
  }
  async function saveOwnStep(key, on) {
    const what = key === 'password' ? 'your password' : 'a 2FA code';
    const r = await askControl(ctx, {
      title: on ? `Ask for ${what} before risky commands?` : `Stop asking for ${what}?`, submit: on ? 'Turn on' : 'Turn off', less: on,
      intro: on ? CC_RISK[key].on : CC_RISK[key].off,
      run: (cred) => ctx.api.put(CC_OWN, { steps: { [key]: on }, ...cred }),
    });
    if (!ctx.alive()) return;
    if (r && !r.failed) { S.carCommands = r; flash(on ? `Your risky commands now ask for ${what}.` : `Your risky commands no longer ask for ${what}${key === 'password' && r.outside_password ? ' on your home network' : ''}.`); }
    if (r?.failed) flash(ccWords(r.failed), { kind: 'error' });
    paintCarCommands();
  }
  paintCarCommands();
  const carCmdPanel = controls().length ? panel({ title: 'Car commands', icon: 'car', pad: true, cls: 'ss-carcmd', id: 'car-commands' }, carCmdBox) : null;

  /* ---------------------------------------------------------------- your sessions */
  const focusSession = query.session || null;
  const sessionsTable = dataTable(ctx, {
    title: 'Your sessions', icon: 'monitor', rows: S.sessions, label: 'Where you are signed in', csvName: 'sessions',
    cls: 'ss-sessions', box: 'Your sessions', boxFit: false,
    note: `Times in ${zone}. End a session you do not recognise, then change your password.`,
    noteMore: `Every browser where your account is signed in; times are in ${zoneText}. End one you do not recognise, then give your account a new password with Change your password.`,
    side: [h('button', { class: 'btn btn--sm', type: 'button', onclick: () => changePassword() }, icon('lock', 'ico--sm'), 'Change your password'),
      h('button', { class: 'btn btn--sm', type: 'button', onclick: () => endOthers() }, icon('signout', 'ico--sm'), 'Sign out everywhere else')],
    sort: { key: 'last_seen_ms', dir: 'desc' },
    columns: [
      { key: 'device', label: 'Browser', sort: true, render: (s) => h('span', { class: 'row ss-acc' }, s.device || 'Not reported',
        s.this_one ? tag('this browser', 'live') : null, s.id === focusSession ? tag('from the audit log', 'warm') : null) },
      { key: 'created_ms', label: 'Signed in', sort: true, render: (s) => wrapAtTime(dateTime(s.created_ms, tz)), csv: timeColumn(`Signed in (${isoNote})`, 'created_ms', tz) },
      { key: 'last_seen_ms', label: 'Last used', sort: true, render: (s) => (s.this_one ? 'Now' : agoEl(s.last_seen_ms, tz)), csv: timeColumn(`Last used (${isoNote})`, 'last_seen_ms', tz) },
      { key: 'act', label: 'End it', csv: false, render: (s) => h('button', { class: 'btn btn--sm', type: 'button', onclick: once(() => endSession(s)) },
        icon('signout', 'ico--sm'), s.this_one ? 'Sign out here' : 'Sign out') },
    ],
    empty: () => emptyState({ icon: 'check', title: 'No sessions', text: 'Only this browser is signed in.' }),
  });
  sessionsTable.el.id = 'sessions';
  const sessionGone = focusSession && !S.sessions.some((s) => s.id === focusSession)
    ? h('p', { class: 'note ss-gone' }, icon('info', 'ico--sm'), ' The session from the audit log entry has ended since.') : null;

  async function refreshSessions() { await loadSessions(); if (ctx.alive()) sessionsTable.setRows(S.sessions); }
  async function endSession(s) {
    if (s.this_one) {
      try { await signOut(); flash('Signed out.', { next: true }); state.navigate('/sign-in', { replace: true }); } catch (e) { flash(`Could not sign out: ${errText(e)}`, { kind: 'error' }); }
      return;
    }
    try { await ctx.api.del(`me/sessions/${enc(s.id)}`); flash(`Signed out ${s.device || 'that browser'}.`); await refreshSessions(); } catch (e) { if (!isLeft(e)) flash(`Could not end the session: ${errText(e)}`, { kind: 'error' }); }
  }
  // anyone's own password (PUT /me/password): the current one again, the new one, and the code with two-step
  // sign-in on; the account's other sessions end
  function changePassword() {
    const current = field({ label: 'Current password', name: 'password', type: 'password', required: true,
      hint: `The password you sign in with as ${me.name || 'this account'}.`, attrs: { autocomplete: 'current-password' } });
    const next = field({ label: 'New password', name: 'new_password', type: 'password', required: true,
      hint: 'Every other browser where your account is signed in is signed out; this one stays.', attrs: { autocomplete: 'new-password' } });
    const code = field({ label: 'Code from your authenticator app', name: 'code', hint: CODE_HINT,
      attrs: codeAttrs() });
    code.el.hidden = !(me.two_step || me.two_step_required);
    const f = form({
      fields: [current, next, code], submit: 'Change password',
      secondary: h('button', { class: 'btn btn--ghost', type: 'button', onclick: (e) => e.target.closest('dialog')?.close() }, 'Cancel'),
      async onSubmit(v) {
        if (!(await passwordOk(me.name || '', v.new_password, next.input))) return;
        let out;
        try {
          out = await ctx.api.put('me/password', { password: v.password, new_password: v.new_password, ...(!code.el.hidden && v.code ? { code: codeValue(v.code) } : {}) });
        } catch (e) {
          if (e.code === 'wrong_password') { current.setError('That is not your password. Type the one you sign in with.'); current.input.focus(); current.input.select(); return; }
          if (e.code === 'wrong_code' || e.code === 'wrong_two_step') { code.el.hidden = false; code.setError(v.code ? 'That code is not right. Type the one your authenticator app shows now.' : 'Your account has two-step sign-in: type the code from your authenticator app as well.'); code.input.focus(); return; }
          throw e;
        }
        f.el.closest('dialog')?.close();
        const n = out?.signed_out_others || 0;
        flash(n ? `Password changed. ${format(n, 'count')} other ${n === 1 ? 'browser was' : 'browsers were'} signed out.` : 'Password changed.');
        await refreshSessions();
      },
    });
    openDialog({ title: 'Change your password', body: f.el, actions: [] });
    current.input.focus();
  }

  async function endOthers() {
    const others = S.sessions.filter((s) => !s.this_one).length;
    if (!others) { flash('No other browser is signed in.', { kind: 'info' }); return; }
    const ok = await confirmDialog(`${format(others, 'count')} other ${others === 1 ? 'browser is' : 'browsers are'} signed out now. This browser stays signed in.`, { title: 'Sign out everywhere else?', ok: 'Sign out the others' });
    if (!ok) return;
    try { const r = await ctx.api.del('me/sessions'); flash(`Signed out ${format(r?.ended ?? others, 'count')} other ${(r?.ended ?? others) === 1 ? 'session' : 'sessions'}.`); await refreshSessions(); } catch (e) { if (!isLeft(e)) flash(`Could not sign out the others: ${errText(e)}`, { kind: 'error' }); }
  }

  /* ---------------------------------------------------------------- audit log (admin) */
  const accountName = (aid) => S.accounts.find((a) => a.id === aid)?.name;
  // the changed item in words (shared/audit.js), a link where it still exists
  const itemCtx = {
    carName: (cid) => carName.get(cid),
    accountName,
    trip: (tid) => S.trips.find((x) => x.id === tid),
    hasPage: (page, car) => inMenu(pageInfo(page), car),
  };
  function itemEl(e) {
    const it = auditItem(e, itemCtx);
    if (!it) return h('span', { class: 'faint' }, DASH);
    let href = null;
    if (it.route) { try { href = state.buildUrl(it.route[0], it.route[1]) + (it.hash || ''); } catch { href = null; } }
    return href ? h('a', { class: 'link', href }, it.text) : h('span', { class: it.faint ? 'faint' : null }, it.text);
  }
  // the filters: What (a group) and Who (an account, or the server itself); each change loads the first page again
  const SERVER_WHO = '*server';
  const whatPick = h('select', { class: 'select ss-audit-pick', 'aria-label': 'What' },
    h('option', { value: '' }, 'Everything'), AUDIT_GROUPS.map((g) => h('option', { value: g.id }, g.label)));
  const whoPick = h('select', { class: 'select ss-audit-pick', 'aria-label': 'Who' },
    h('option', { value: '' }, 'Everyone'),
    [...S.accounts].sort((x, y) => String(x.name).localeCompare(String(y.name))).map((a) => h('option', { value: a.name }, a.name)),
    h('option', { value: SERVER_WHO }, 'The server'));
  const auditFilters = h('span', { class: 'ss-audit-filters' },
    h('label', { class: 'ss-audit-filter' }, h('span', { class: 'faint' }, 'What'), whatPick),
    h('label', { class: 'ss-audit-filter' }, h('span', { class: 'faint' }, 'Who'), whoPick));
  const filtered = () => !!(whatPick.value || whoPick.value);
  const refilter = () => auditTable?.setParams({ group: whatPick.value || null, who: whoPick.value || null });
  ctx.on(whatPick, 'change', refilter);
  ctx.on(whoPick, 'change', refilter);
  const auditTable = admin ? dataTable(ctx, {
    title: 'Audit log', icon: 'book', path: 'audit', label: 'Who changed what', csvName: 'audit-log',
    limit: 10, autoMore: true, moreLabel: 'Load more', cls: 'ss-audit', side: auditFilters, box: 'Audit log entries',
    note: `Every change and sign-in, newest first. Times in ${zone}.`,
    noteMore: `Every change and every sign-in, newest first; more load as you scroll the list. The item links to what was changed, where it still exists. Times are in ${zoneText}.`,
    columns: [
      { key: 'at_ms', label: `When (${zone})`, cls: 'ss-audit-when', render: (e) => dateTime(e.at_ms, tz) },
      { key: 'account', label: 'Who', render: (e) => (e.account ? h('b', null, e.account) : h('span', { class: 'faint' }, 'The server')) },
      { key: 'action', label: 'Action', render: (e) => h('span', { class: 'ss-action-label', title: e.action }, actionLabel(e.action)) },
      { key: 'target', label: 'Item', render: itemEl },
      { key: 'summary', label: 'What happened', cls: 'ss-audit-summary', render: (e) => e.summary || DASH },
    ],
    empty: () => (filtered()
      ? emptyState({ icon: 'book', title: 'Nothing matches', text: 'No entry fits this What and Who. Choose Everything or Everyone to see more.' })
      : emptyState({ icon: 'book', title: 'Nothing recorded yet', text: 'Each sign-in and each change appears here as it happens.' })),
  }) : null;

  // each change made on this page is an entry of the log: it is read again a moment after one was saved, whichever panel
  // (or dialog) of the page saved it; the rows stay and the new ones come in on top
  let auditSoon = null;
  if (auditTable) {
    for (const verb of ['send', 'post', 'put', 'patch', 'del']) {
      const run = ctx.api[verb];
      ctx.api[verb] = async (...a) => {
        const out = await run(...a);
        clearTimeout(auditSoon);
        auditSoon = setTimeout(() => { if (ctx.alive()) Promise.resolve(auditTable.reload()).catch(() => {}); }, AUDIT_SOON_MS);
        return out;
      };
    }
    ctx.onCleanup(() => clearTimeout(auditSoon));
  }

  /* ---------------------------------------------------------------- storage and compaction (admin) */
  // A compact panel: one row of figures (on disk, free, saved by compaction, the last pass) and Compact now, then
  // the space by kind (shared/storage.js): one row per group with its size, a bar and its share; a group opens to
  // its categories by short name, at most five rows tall (the CSV has every category with the server's own
  // label). "Compact now" starts a pass; while one runs (also one the server started by itself) its progress comes
  // as `job` events of kind compaction (and the free space as `storage` events), changed in place; the detail is
  // read at the start, after a reconnect, when a pass ends (the groups are drawn again and a note says what was
  // freed) and, only while the live stream is down, every 2 s while a pass runs (30 s otherwise).
  const compactBtn = h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: () => compactNow() }, icon('reset', 'ico--sm'), 'Compact now');
  const storFigs = h('dl', { class: 'st-figs' });
  const storList = h('ul', { class: 'st-groups', 'aria-label': 'Space on disk by kind' });
  const storOpen = new Set();
  let storOpenSet = false;
  const storCsv = csvButton({ onClick: () => downloadCsv(csvFilename('sentry-mate', 'storage on disk'), S.storage?.categories || [], [
    { label: 'What', value: (c) => c.label }, { label: 'Kind', value: (c) => groupWord(c.group) }, { label: 'Key', value: (c) => c.key },
    { label: 'Files', value: (c) => c.files }, { label: 'Size (bytes)', value: (c) => c.bytes }, { label: 'On disk (bytes)', value: (c) => c.disk_bytes }]) });
  const LOSSLESS = 'Compaction packs data that is no longer written, losslessly: every value stays readable exactly, and the logs\' signed originals are kept byte for byte (unless you trim old logs).';
  const storTip = h('span', { class: 'st-tip', title: LOSSLESS, 'aria-label': LOSSLESS, role: 'img' }, icon('info', 'ico--sm'));
  // the progress row: one box of fixed size, the same idle or running (nothing below it moves); its parts
  // stay and only their words change
  const prog = {
    lead: h('span', { class: 'ss-prog-lead' }),
    head: h('span', { class: 'ss-prog-text' }),
    bar: h('div', { class: 'bar ss-prog-bar', role: 'progressbar', 'aria-valuemin': '0', 'aria-valuemax': '100', 'aria-label': 'Progress of this step' }, h('i')),
    count: h('span', { class: 'ss-prog-count' }),
    info: h('p', { class: 'ss-prog-info' }),
    err: h('p', { class: 'ss-prog-err warn' }),
  };
  const storLine = h('div', { class: 'ss-prog' },
    h('p', { class: 'ss-prog-head', 'aria-live': 'polite' }, prog.lead, prog.head, storTip),
    h('div', { class: 'ss-prog-barrow' }, prog.bar, prog.count), prog.info, prog.err);
  const say = (el, t) => { const s = t || ''; if (el.textContent !== s) el.textContent = s; el.title = s; };
  let leadKind = null;
  function lead(kind) {
    if (leadKind === kind) return;
    leadKind = kind;
    replace(prog.lead, kind === 'run' ? h('span', { class: 'mv-spin', 'aria-hidden': 'true' }) : icon(kind === 'bad' ? 'warn' : 'info', 'ico--sm'));
  }
  // trimming old CAN logs: the days (sent when it is turned on, or at once while it is on) and the switch, and one line
  // of fixed height with how it stands (shared/cantrim.js); the logs kept whole and why are behind the "i"
  const trimNow = () => S.settings?.can_trim || { enabled: false, days: TRIM_MIN_DAYS };
  const trimDaysIn = h('input', { class: 'input input--sm st-trim-in', type: 'text', inputmode: 'numeric', maxlength: '5', id: 'ss-trim-days', autocomplete: 'off', value: String(trimNow().days), onchange: () => trimDaysTyped() });
  const trimState = h('label', { for: 'ss-trim' });
  const trimInput = h('input', { type: 'checkbox', id: 'ss-trim', role: 'switch', 'aria-label': TRIM_LABEL, checked: trimNow().enabled, onchange: () => trimSwitched() });
  const trimWholeEl = h('span', { class: 'st-trim-whole' });
  const trimTip = tip(h('span', null, TRIM_ABOUT, ' ', trimWholeEl), TRIM_LABEL);
  const trimText = h('p', { class: 'st-trim-line' });
  const trimRow = h('div', { class: 'st-trim', id: 'trim' },
    h('span', { class: 'st-trim-label' }, TRIM_LABEL, trimTip),
    h('span', { class: 'st-trim-set' },
      h('label', { class: 'st-trim-days', for: 'ss-trim-days' }, 'Older than ', trimDaysIn, ' days'),
      h('span', { class: 'switch-row switch-row--inline' }, h('span', { class: 'switch' }, trimInput, h('i', { 'aria-hidden': 'true' })), trimState)),
    trimText);
  // the server's storage is every car's: for an admin who sees every car only (the server answers 403 to another)
  const everyCar = admin && ctx.me?.cars === 'all';
  const storagePanel = everyCar ? panel({ title: 'Storage', icon: 'server', pad: true, cls: 'st', id: 'storage', side: h('span', { class: 'row st-side' }, storCsv, compactBtn) },
    storFigs, storList, storLine, trimRow) : null;
  const fig = (label, value, title = null) => h('div', { class: 'st-fig', title }, h('dt', null, label), h('dd', null, value));
  let groupsSig = null;
  function paintGroups(force = true) {
    // a read of the detail that did not change the categories leaves the list as it is (opened groups, scroll)
    const sig = JSON.stringify(S.storage?.categories || null) + (S.storageErr ? errText(S.storageErr) : '');
    if (!force && sig === groupsSig) return;
    groupsSig = sig;
    const groups = storageGroups(S.storage?.categories);
    if (!storOpenSet && groups.length) { storOpen.add(groups[0].group); storOpenSet = true; }  // the largest, open at first
    if (!groups.length) {
      replace(storList, h('li', { class: 'st-none' }, `The server did not say what takes the space${S.storageErr ? `: ${errText(S.storageErr)}` : '.'}`));
      return;
    }
    // the list is built again: a head or a scrolling list that had the focus gets it back
    const kept = storList.contains(document.activeElement) ? document.activeElement.getAttribute('data-fk') : null;
    replace(storList, groups.map((g) => {
      const open = storOpen.has(g.group);
      const bar = h('span', { class: 'bar st-bar', 'aria-hidden': 'true' }, h('i'));
      setVars(bar, { '--w': `${Math.max(g.share > 0 ? 1 : 0, g.share * 100).toFixed(1)}%` });
      const rows = h('ul', { class: 'st-rows', tabindex: '0', 'data-fk': `rows:${g.group}`, 'aria-label': g.name, hidden: !open },
        g.rows.map((c) => h('li', { class: 'st-row', title: c.label },
          h('span', { class: 'st-row-name' }, shortName(c)), h('span', { class: 'st-row-size num' }, bytes(c.disk_bytes)))));
      const head = h('button', { class: 'st-group-head', type: 'button', 'data-fk': `head:${g.group}`, 'aria-expanded': String(open), onclick: () => {
        if (storOpen.has(g.group)) storOpen.delete(g.group); else storOpen.add(g.group);
        paintGroups();
      } }, icon(open ? 'chev-d' : 'chev-r', 'ico--sm'), h('span', { class: 'st-group-name' }, g.name), bar,
      h('span', { class: 'st-group-size num' }, bytes(g.disk_bytes)), h('span', { class: 'st-group-share num' }, shareText(g.share)));
      return h('li', { class: ['st-group', open && 'is-open'] }, head, rows);
    }));
    if (kept) [...storList.querySelectorAll('[data-fk]')].find((el) => el.getAttribute('data-fk') === kept)?.focus();
  }
  let storPollErr = null;
  function paintStorage() {
    const d = S.storage;
    const c = d?.compaction || null;
    const running = c?.status === 'running';
    compactBtn.disabled = running || !c;
    const last = !c || c.finished_ms == null ? 'Not yet' : c.last_saved_bytes ? `${bytes(c.last_saved_bytes)} freed` : 'Nothing left to pack';
    const num = (v) => (v == null ? DASH : bytes(v));
    morphChildren(storFigs, [
      fig('On disk', num(d?.total_disk_bytes), 'Everything below, in whole disk blocks: small files take more than their size.'),
      fig('Free', num(d?.free_bytes), 'Room left on the disk for new data.'),
      fig('Saved', num(c?.saved_bytes), 'What compaction has freed in all.'),
      fig('Last pass', last, c?.finished_ms != null ? `Finished ${dateTime(c.finished_ms, tz)} (${zone}).` : 'No pass has finished yet.')]);
    const p = compactionProgress(c, { now: ctx.api.now?.() ?? Date.now(), bytes });
    if (storLine.classList.contains('is-running') !== running) storLine.classList.toggle('is-running', running);
    const bad = !running && c?.status === 'failed';
    if (storLine.classList.contains('is-bad') !== bad) storLine.classList.toggle('is-bad', bad);
    if (running) {
      lead('run');
      say(prog.head, [p.stepOf, p.step].filter(Boolean).join(' · ') || 'Packing…');
      if (prog.bar.classList.contains('is-counting') !== !!p.counting) prog.bar.classList.toggle('is-counting', !!p.counting);
      const w = p.pct == null ? '0%' : `${p.pct.toFixed(1)}%`;
      if (prog.bar.style.getPropertyValue('--w') !== w) setVars(prog.bar, { '--w': w });
      const now = p.pct == null ? null : String(Math.round(p.pct));
      if (prog.bar.getAttribute('aria-valuenow') !== now) { if (now == null) prog.bar.removeAttribute('aria-valuenow'); else prog.bar.setAttribute('aria-valuenow', now); }
      say(prog.count, p.count);
      say(prog.info, [p.saved, p.rate, p.stalled ? null : p.eta, p.last].filter(Boolean).join(' · '));
      // the stall warning takes the estimate's place; the units left as they were, and a progress read that
      // failed, go on the warn line (cut with an ellipsis, never growing the row)
      say(prog.err, [p.stall, p.errors, storPollErr ? `Could not read the progress just now: ${errText(storPollErr)}` : null].filter(Boolean).join(' '));
    } else {
      lead(c?.status === 'failed' ? 'bad' : 'idle');
      if (c?.status === 'failed') morphChildren(prog.head, [h('b', null, 'The last pass failed: '), c.error || 'the server gave no reason.']);
      else say(prog.head, !c ? 'The server did not say how compaction stands.'
        : c.automatic ? 'Compaction runs by itself when the server is idle; Compact now starts a pass at once.'
          : 'Compaction does not run by itself on this server; Compact now starts a pass.');
      prog.head.title = prog.head.textContent;
      say(prog.count, ''); say(prog.info, ''); say(prog.err, '');
    }
  }
  // the pass's state: from a read of the detail, a `job` event (its compaction object) or a `storage` event
  let storRunning = false;
  function takeCompaction(c, how) {
    const ended = storRunning && c?.status !== 'running';
    storRunning = c?.status === 'running';
    paintStorage();
    if (!ended) return;
    const endNote = () => {
      if (!ctx.alive()) return;
      if (c?.status === 'failed') flash(`Compaction failed: ${c.error || 'the server gave no reason.'}`, { kind: 'error' });
      else flash(c?.last_saved_bytes ? `Compaction is done: ${bytes(c.last_saved_bytes)} freed on disk.` : 'Compaction is done: nothing was left to pack.');
    };
    // what it freed changed the sizes: the detail is read again for them (not sent on the stream), then the note
    if (how === 'event' && storLive) storLive.refresh().then(endNote, endNote);
    else endNote();
  }
  // the setting as it is saved (not touched while a new value is on its way)
  function paintTrimSet() {
    const { enabled, days } = trimNow();
    settled(trimInput, enabled);
    trimState.textContent = enabled ? 'On' : 'Off';
    settled(trimDaysIn, String(days));
  }
  // how it stands, from the detail or an event: only the texts that changed are written
  function paintTrim() {
    const line = trimLine(S.trim, { bytes });
    setText(trimText, line);
    setAttr(trimText, 'title', line);
    const whole = trimWhole(S.trim);
    if (setText(trimWholeEl, whole)) setAttr(trimTip.querySelector('.tip-btn'), 'title', [TRIM_ABOUT, whole].filter(Boolean).join(' '));
  }
  let trimBusy = false;
  // want: { enabled, days }. More to be removed than now: the server asks for the password, and so does the page, with
  // what is lost in plain words
  async function saveTrim(want) {
    if (trimBusy) return;
    trimBusy = true;
    const send = async (cred) => {
      try {
        return await patchServer({ can_trim: want, ...cred });
      } catch (e) {
        if (e.status !== 409) throw e;
        flash(THEIRS, { kind: 'info' });
        return false;
      }
    };
    let out = null;
    try {
      if (trimRemovesMore(trimNow(), want)) {
        paintTrimSet(); // (as it is saved until the server says otherwise)
        out = await askPassword(ctx, {
          title: `Trim CAN logs older than ${format(want.days, 'count')} days?`,
          intro: h('div', { class: 'st-trim-ask' }, trimAsk(want.days).map((p) => h('p', null, p.strong ? [h('b', null, p.strong), ' '] : null, p.text))),
          submit: 'Trim old logs', danger: true,
          run: async (cred) => {
            try {
              return await send({ confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
            } catch (e) {
              if (e.code === 'password_needed') e.code = 'wrong_password';
              else if (e.code === 'wrong_code') e.code = 'wrong_two_step';
              throw e;
            }
          },
        });
      } else {
        trimInput.disabled = trimDaysIn.disabled = true;
        out = await send({});
      }
    } catch (e) {
      if (ctx.alive()) flash(`Could not save: ${errText(e)}`, { kind: 'error' });
    } finally { trimBusy = false; trimInput.disabled = trimDaysIn.disabled = false; }
    if (!ctx.alive()) return;
    if (out) {
      S.settings = out;
      const { enabled, days } = trimNow();
      // until the server's next word of it
      S.trim = { ...(S.trim || {}), enabled, days, why: null, state: enabled ? 'waiting' : 'off', ...(enabled ? { left_logs: null, left_bytes: null, finished_ms: null } : {}) };
      flash(enabled ? `Trimming CAN logs older than ${format(days, 'count')} days.` : 'Trimming is off. Logs already trimmed stay trimmed.');
      if (storLive && !storLive.live) storLive.refresh();
    }
    paintTrimSet(); paintTrim();
  }
  function trimSwitched() {
    const enabled = trimInput.checked;
    const days = trimDays(trimDaysIn.value) ?? trimNow().days;
    saveTrim(enabled ? { enabled, days } : { enabled });
  }
  function trimDaysTyped() {
    const days = trimDays(trimDaysIn.value);
    if (days == null) {
      settled(trimDaysIn, String(trimNow().days));
      flash(TRIM_DAYS_WRONG, { kind: 'error' });
    } else {
      trimDaysIn.value = String(days);
      if (trimNow().enabled && days !== trimNow().days) saveTrim({ enabled: true, days });
    }
  }
  let trimWords = 0; // `job` events of it so far: a detail read begun before one is older than it
  let storLive = null;
  let storFirst = null;
  const storReady = storagePanel ? new Promise((res) => { storFirst = res; }) : null;
  if (storagePanel) {
    storLive = follow(ctx.api, {
      type: 'job', match: jobOf('compaction'), pick: (d) => laterCompaction(S.storage?.compaction, d.status), // (a failed pass keeps its reason)
      load: async () => {
        const began = trimWords;
        const d = await ctx.api.get('system/storage/detail');
        if (trimWords === began && ctx.alive()) { S.trim = d?.can_trim || null; paintTrim(); }
        return d;
      },
      // (a `job` event that comes in while the detail is read — one comes with the stream's first words — has the pass
      // only, the detail the categories too: the read is kept, the pass as the event says it unless the read has how it failed)
      overtaken: (detail, pass) => ({ ...detail, compaction: laterCompaction(detail.compaction, pass) }),
      pollMs: () => (S.storage?.compaction?.status === 'running' ? 2000 : 30000),
      onValue: (v, how) => {
        if (!ctx.alive()) return;
        if (how === 'load') { S.storage = v; S.storageErr = null; storPollErr = null; paintGroups(false); } else S.storage = { ...(S.storage || {}), compaction: v };
        takeCompaction(S.storage?.compaction, how);
        if (how === 'load') storFirst(); // (the page is ready with the detail read, not with the first word of the stream)
      },
      onError: (e) => {
        if (!ctx.alive()) return;
        if (S.storage) storPollErr = e; else { S.storageErr = e; paintGroups(false); }
        paintStorage(); paintTrim(); storFirst();
      },
    });
    // (no read of its own: the detail has it, read above at the start, after a reconnect and while the stream is down)
    follow(ctx.api, {
      type: 'job', match: jobOf('can_trim'), pick: (d) => d.status,
      onValue: (v) => {
        if (!ctx.alive() || !v) return;
        trimWords++;
        S.trim = v;
        paintTrim();
      },
    });
    // the free space and the pass's state also come with the server's storage figures (no categories)
    follow(ctx.api, {
      type: 'storage',
      onValue: (d) => {
        if (!ctx.alive() || !d) return;
        S.storage = { ...(S.storage || {}), free_bytes: d.free_bytes ?? S.storage?.free_bytes ?? null, compaction: d.compaction ? laterCompaction(S.storage?.compaction, d.compaction) : S.storage?.compaction || null };
        takeCompaction(S.storage.compaction, 'event');
      },
    });
  }
  async function compactNow() {
    compactBtn.disabled = true;
    try {
      const r = await ctx.api.post('system/storage/compact');
      if (!ctx.alive()) return;
      S.storage = { ...(S.storage || {}), compaction: r.compaction };
      storPollErr = null;
    } catch (e) {
      if (isLeft(e) || !ctx.alive()) return;
      flash(`Could not start compaction: ${errText(e)}`, { kind: 'error' });
    }
    takeCompaction(S.storage?.compaction, 'post');
    // with the live stream down, the fallback reads start now (2 s apart while the pass runs)
    if (storLive && !storLive.live) storLive.refresh();
  }
  if (storagePanel) { paintGroups(); paintStorage(); paintTrimSet(); }

  /* ---------------------------------------------------------------- moving to another server (an admin who sees every car) */
  // (a move code or an export file takes every car's history: the server answers 403 to an admin of some cars)
  const move = everyCar ? movePanel(ctx, { tz, zone: zoneText }) : null;

  /* ---------------------------------------------------------------- the full rebuild (an admin who sees every car) */
  // (a rebuild of every car, and starting, putting off, pausing or cancelling the run, are every car's: an admin of
  // some cars rebuilds their own car from its Data health)
  let fullPanel = null, full = null;
  if (everyCar) {
    // the cars whose history was made with another way of decoding (from the status), named
    const staleLine = h('p', { class: 'ss-fr-stale', hidden: true });
    const paintStale = (st) => {
      const ids = st?.version?.stale_cars || [];
      staleLine.textContent = ids.length
        ? `Made with an older way of decoding the logs: ${ids.map((c) => carName.get(c) || c).join(', ')}. A full rebuild makes ${ids.length === 1 ? 'its history' : 'their histories'} again with this server's.`
        : '';
      staleLine.hidden = !ids.length;
    };
    full = fullRebuild(ctx, { carName: (c) => carName.get(c) || c, onStatus: (st) => paintStale(st), brief: true });
    // full_rebuild.auto: saved at once with the settings' version
    const autoOn = () => S.settings.full_rebuild?.auto ?? true;
    const autoState = h('label', { for: 'ss-fr-auto' }, autoOn() ? 'On' : 'Off');
    const autoInput = h('input', { type: 'checkbox', id: 'ss-fr-auto', role: 'switch', checked: autoOn(),
      'aria-label': 'Rebuild automatically when a new server version decodes the stored logs differently',
      onchange: async () => {
        const want = autoInput.checked;
        await saveSwitch(autoInput, { full_rebuild: { auto: want } }, want ? 'Automatic full rebuild on.' : 'Automatic full rebuild off: a notice offers it instead.', autoOn);
        autoState.textContent = autoOn() ? 'On' : 'Off';
      } });
    // the automatic run's switch in the panel's head, the cars made the old way under it, then the block
    const autoRow = h('div', { class: 'ss-fr-autorow' },
      h('span', { class: 'ss-fr-autolabel' }, 'Rebuild automatically', tip('When a new server version decodes the stored logs differently, the cars whose history was made the old way are rebuilt by themselves, once for that version: 10 minutes after the start, unless you start it now, put it off until tonight or pause it. Off, a notice offers it instead.', 'Rebuild automatically')),
      h('div', { class: 'switch-row switch-row--inline' }, h('span', { class: 'switch' }, autoInput, h('i', { 'aria-hidden': 'true' })), autoState));
    fullPanel = panel({ title: 'Full rebuild', icon: 'reset', pad: true, id: 'full-rebuild', cls: 'ss-fr', side: autoRow },
      staleLine, full.el);
  }

  // Change names: the list for the next certificate, saved here; then, if the server makes its own and this admin may
  // have it do so, a new one
  async function changeNames() {
    draft = [...(S.settings.host_names || [])];
    nameInput.value = ''; nameErr.hidden = true;
    paintNames();
    const homeInput = h('input', { type: 'checkbox', name: 'cert-private-names', checked: !!S.settings.cert_private_names, onchange: async () => {
      const want = homeInput.checked;
      homeInput.disabled = true; nameErr.hidden = true;
      await saves.run(async () => {
        const before = [...(S.settings.host_names || [])];
        try {
          await patchNow({ cert_private_names: want });
          flash(want ? 'The next certificate holds your home network names too.' : 'The next certificate leaves your home network names out.');
        } catch (e) {
          if (isLeft(e)) return;
          if (e.status !== 409) { nameWrong(errText(e)); return; }
          draft = mergeDraft(before, S.settings.host_names || []);
          flash(THEIRS, { kind: 'info' });
        }
      });
      homeInput.disabled = false;
      settled(homeInput, !!S.settings.cert_private_names);
      if (!ctx.alive()) return;
      paintNames(); paintCert(); paintHosting();
    } });
    const go = await openDialog({
      title: 'Names for the certificate', wide: true,
      body: h('div', { class: 'ss-names-dlg' },
        h('p', null, 'The names (or addresses) people and devices use to reach this server. The server puts the public ones in the next certificate it makes. Anyone who can reach the server can read the names in its certificate, so the ones of your home network stay out of it.'),
        namesBox,
        admin && !certOwn() ? h('label', { class: 'check' }, homeInput, h('span', null, 'Put home network names in the certificate too, for every stranger to read. Only a browser told to trust the certificate itself needs them.')) : null,
        certOwn() ? h('p', { class: 'note' }, 'The server runs with your own certificate, so these names go only into a certificate it makes, not into yours. To have browsers accept another name, get a certificate that names it, put its ', mono('cert.pem'), ' and ', mono('key.pem'), ' in ', mono('data/tls'), ' and start the container again.') : null),
      actions: certOwn() || !certAdmin ? [{ label: 'Close', value: null }]
        : [{ label: 'Close', value: null }, { label: 'Make a new certificate', value: 'cert', kind: 'primary' }],
    });
    if (go === 'cert' && ctx.alive()) makeCertificate();
  }

  /* ---------------------------------------------------------------- server updates (every visitor; Check now: admins) */
  const updBox = h('div', { class: 'ss-upd' });
  let updChecking = false, updTimer = null;
  ctx.onCleanup(() => clearTimeout(updTimer));
  async function updCheckNow() {
    updChecking = true; paintUpdates();
    try {
      S.release = await ctx.api.post('release/check', {});
      // (the server may be a newer build by now than when the page was opened)
      S.about = await ctx.api.get('about').catch(() => S.about);
      if (S.release?.status === 'error') flash(S.release.error?.message ? `Could not check: ${S.release.error.message}` : 'Could not check.', { kind: 'error' });
    } catch (e) {
      if (!ctx.alive()) return;
      flash(e?.code === 'release_check_off' ? 'Not checked: the release check is off.' : `Not checked: ${errText(e)}`, { kind: 'error' });
      S.release = await ctx.api.get('release').catch(() => S.release);
    }
    updChecking = false;
    if (ctx.alive()) paintUpdates();
  }
  function paintUpdates() {
    const u = serverUpdates(S.about, S.release, ctx.api.now(), tz);
    const busy = updChecking || u.busy;
    const newer = S.release?.status === 'newer', lines = changeLines(S.release?.newest);
    replace(updBox,
      kv(u.rows.map((r) => [r.label, h('span', { class: ['ss-upd-val', `ss-upd-val--${r.tone || 'plain'}`] },
        h('span', { class: r.key === 'this' ? 'mono' : null, title: r.title || null }, r.text),
        r.badge ? pill(r.badge, { tone: r.tone === 'newer' ? 'warm' : 'live', ic: r.tone === 'newer' ? 'upload' : 'check' }) : null)])),
      newer && lines.length ? h('ul', { class: 'ss-upd-new', 'aria-label': 'What the newer build changes' }, lines.map((x) => h('li', null, x))) : null,
      newer && everyCar ? h('p', { class: 'ss-upd-copy' }, 'Want a copy first? ', h('a', { class: 'link', href: `${state.buildUrl('settings-server')}#move` }, 'Make an export file.')) : null,
      h('div', { class: 'ss-upd-check' },
        h('p', { class: 'ss-upd-on' }, 'Release check: ', h('b', null, u.on ? 'On' : 'Off'),
          !u.on ? [' ', admin ? '(the switch above).' : '(an admin can turn it on).'] : null,
          tip(u.on ? 'Once a day the server asks GitHub whether a newer image is published.' : RELEASE_OFF_TEXT, 'the release check')),
        h('p', { class: 'ss-upd-how' }, 'How to update',
          tip(h('span', null, 'See ', u.doc.href ? h('a', { class: 'link', href: u.doc.href, target: '_blank', rel: 'noopener noreferrer external' }, u.doc.text) : mono(u.doc.path), '. ', u.how), 'updating')),
        admin ? h('button', { class: 'btn btn--sm', type: 'button', disabled: !u.on || busy, title: u.on ? null : 'Turn the release check on first', onclick: updCheckNow },
          icon('reset', 'ico--sm'), busy ? 'Checking…' : 'Check now') : null));
    if (S.release?.status === 'checking' && !updChecking) {
      clearTimeout(updTimer);
      updTimer = setTimeout(async () => { S.release = await ctx.api.get('release').catch(() => S.release); if (ctx.alive()) paintUpdates(); }, 4000);
    }
  }
  // the release check's switch (#release-check, PATCH /settings release_check with the settings' version; an
  // admin's, read only for others): it lives here, beside what the check answered
  const relOn = () => !!S.settings?.release_check?.enabled;
  const relState = h('label', { for: 'ss-release' }, relOn() ? 'On' : 'Off');
  const relInput = h('input', { type: 'checkbox', id: 'ss-release', role: 'switch', 'aria-label': 'Check for new releases', checked: relOn(), disabled: !admin || !S.settings,
    onchange: async () => {
      const want = relInput.checked;
      await saveSwitch(relInput, { release_check: { enabled: want } }, want ? 'Release check on.' : 'Release check off.', relOn);
      if (!ctx.alive()) return;
      relState.textContent = relOn() ? 'On' : 'Off';
      S.release = await ctx.api.get('release').catch(() => S.release);
      if (ctx.alive()) paintUpdates();
    } });
  const RELEASE_WHY = 'Once a day the server asks GitHub whether a newer Sentry Mate image is published, and tells admins. Only that question goes out: no token, no car, no account. It never downloads or installs anything.';
  const relRow = setting(['Check for new releases', tip(RELEASE_WHY, 'the release check')], null,
    h('div', { class: 'switch-row switch-row--inline' }, h('span', { class: 'switch' }, relInput, h('i', { 'aria-hidden': 'true' })), relState));
  relRow.id = 'release-check';
  relRow.classList.add('ss-row');
  paintUpdates();
  const updatesPanel = panel({ title: 'Server updates', icon: 'upload', pad: true, id: 'updates' }, relRow, updBox);

  /* ---------------------------------------------------------------- reverse proxies (an admin; PATCH /settings trusted_proxies) */
  const proxyBox = h('div', { class: 'ss-proxies' });
  function paintProxies() {
    const list = S.settings.trusted_proxies;
    // (a server from before the setting doesn't answer it)
    if (!admin || !Array.isArray(list)) { proxyBox.replaceChildren(); return; }
    replace(proxyBox, setting(['Reverse proxies', tip('Only for a server behind a reverse proxy (nginx, Caddy, Traefik): the address each visitor comes from is then taken from the proxy\'s X-Forwarded-For header. Without it all visitors through the proxy share one address, so a stranger\'s wrong passwords make everybody wait. Leave it empty otherwise.', 'reverse proxies')],
      list.length ? list.join(', ') : 'None',
      h('button', { class: 'btn btn--sm', type: 'button', onclick: changeProxies }, 'Change')));
  }
  function changeProxies() {
    const f = field({ label: 'Addresses of your reverse proxies', name: 'trusted_proxies', value: S.settings.trusted_proxies.join(', '),
      hint: 'As this server sees them, for example 192.0.2.5 or 192.0.2.0/24; more than one with a comma between. Empty: none.',
      attrs: { autocomplete: 'off', spellcheck: 'false' } });
    return askControl(ctx, {
      title: 'Reverse proxies', submit: 'Save', extra: [f],
      intro: [h('p', null, 'The server believes what these addresses say about who is asking. List only a proxy of your own that sets X-Forwarded-For, and let nobody reach this server from the same address without passing it: such a visitor could claim to be at home.'),
        h('p', null, 'From a listed address, a request that names no visitor counts as coming from outside your home network. So never enter the range your own devices at home are in.')],
      run: async (cred) => {
        const list = f.value().split(/[\s,]+/).filter(Boolean);
        await patchServer({ trusted_proxies: list, ...cred });
        if (ctx.alive()) { paintProxies(); flash('Reverse proxies saved. They count from now on.'); }
      },
      // (a 409 but for this one says itself what to do: a list that would shut this admin out, a server whose data moved)
      fail: (e) => {
        // (the page was left while it was saved: the dialog goes with it)
        if (e?.name === 'AbortError' || !ctx.alive()) return false;
        if (e.code === 'stale_version') {
          f.setError('Someone else changed the server settings meanwhile. Check the list and save again.');
        } else f.setError(errText(e));
        return true;
      },
    });
  }

  /* ---------------------------------------------------------------- the page */
  paintHosting();
  paintProxies();
  paintNames();
  const hostPanel = panel({ title: 'How this server is reached', icon: 'globe', pad: true, cls: 'ss-host', cover: 'web.shell.hosting' },
    h('p', { class: 'ss-addr' }, 'This page: ', h('span', { class: 'mono' }, `${loc.protocol}//${loc.host}/`)),
    hostingBox, proxyBox);
  // Your sessions and the audit log side by side in one panel (one above the other on a phone), each scrolling in
  // its own box of fixed height
  const duo = panel({ title: admin ? 'Sessions and audit log' : 'Your sessions', icon: 'monitor', pad: true, id: admin ? 'audit' : null, cls: ['ss-duo', !admin && 'ss-duo--one'], cover: 'web.shell.access-model', side: youLine },
    h('div', { class: 'ss-duo-grid' }, h('div', { class: 'ss-duo-side' }, sessionGone, sessionsTable.el), auditTable ? auditTable.el : null));
  // the page is long: a row of buttons, one for each section that is there, in the page's order
  const jumps = [[updatesPanel, 'Updates'], [hostPanel, 'How it is reached'], [twoPanel, 'Two-step sign-in'], [admin ? safety : null, 'Certificate and keys'], [carCmdPanel, 'Car commands'],
    [accountsTable?.el, 'Accounts'], [sessionsTable.el, 'Sessions'], [auditTable?.el, 'Audit log'], [storagePanel, 'Storage'], [fullPanel, 'Full rebuild'], [move?.el, 'Move']].filter(([el]) => el);
  const jumpNav = h('nav', { class: 'ss-jump', 'aria-label': 'Sections of this page' },
    jumps.map(([el, label]) => h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => landOn(el) }, label)));
  replace(ctx.view,
    pageHead({ title: ctx.info.title, purpose: ctx.info.purpose }), jumpNav,
    h('div', { class: 'settings-stack ss' },
      // the short panels and the certificate in as few rows as the width allows (ss-top in settings-server.css)
      h('div', { class: ['ss-top', admin && 'ss-top--admin'] }, updatesPanel, hostPanel, twoPanel, admin ? safety : null, carCmdPanel),
      accountsTable ? [goneNote, accountsTable.el] : null,
      duo,
      // open, each of its own (none folded)
      everyCar ? h('div', { class: 'ss-low' }, storagePanel, fullPanel, move?.el) : null));
  // the move's logs keep to their newest line (drawn before they were on the page)
  const toNewest = () => { for (const l of ctx.view.querySelectorAll('.mlog-list')) l.scrollTop = l.scrollHeight; };
  requestAnimationFrame(() => { if (ctx.alive()) toNewest(); });
  // the address pointing into a section (a link from a notice or the audit log) lands on it, under the bar at the top
  const landOn = (el) => {
    const bar = document.querySelector('.topbar')?.getBoundingClientRect().height || 0;
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
    globalThis.scrollTo(0, Math.max(0, el.getBoundingClientRect().top + globalThis.scrollY - bar - rem));
  };
  const toHash = () => {
    const id = (globalThis.location?.hash || '').slice(1);
    // Change your password in the account menu: its window over the sessions it ends, once (not again at a reload)
    if (id === 'change-password') {
      globalThis.history.replaceState(globalThis.history.state, '', globalThis.location.pathname + globalThis.location.search);
      landOn(sessionsTable.el);
      if (!document.querySelector('dialog[open]')) changePassword();
      return;
    }
    const el = id ? [sessionsTable.el, admin ? safety : null, storagePanel, fullPanel, move?.el, carCmdPanel].find((x) => x && (x.id === id || x.querySelector(`[id="${CSS.escape(id)}"]`))) : null;
    if (el) requestAnimationFrame(() => { if (ctx.alive()) landOn(el); });
  };
  ctx.on(globalThis, 'hashchange', toHash);
  if (auditTable) await auditTable.ready;
  if (move) await move.ready;
  if (full) await full.ready;
  if (storReady) await storReady;
  if (!ctx.alive()) return;
  ctx.ready();
  toNewest();
  toHash(); // an address that points into a section from the start lands on it too
}
