// Settings: Integrations, the Tesla account section (#tesla): the Tesla API input. This server can sign in to
// a Tesla account and read its cars from Tesla's Owner API, as a second live input beside SMO. It is off until
// an admin adds an account; before that the server makes no connection to Tesla at all. It only reads: it never
// sends a car a command, wakes a car only for an admin's "Wake and read", and no answer ever holds a Tesla token.
//
// Each matched car the admin sees has "Pull now" (read it now if it is awake: never woken) and "Wake and read"
// (Tesla's wake-up, then a read once it is online, up to about 90 s; it uses a little battery), inline
// (pull-now.js).
//
// Admins only, reading included. Every change except starting a sign-in and saving the car matches asks for the
// admin's own password again (and the two-step code when the admin has two-step sign-in on): askPassword() from
// settings-server-move.js, sent as confirm_password and code. The car matches take the admin's session alone (they
// store and show no token).
//
// An admin of some cars (`ctx.me.cars` a list) sees the accounts with a vehicle matched to a car they see, those
// vehicles only, and none of an account's activity (the server sends it as null). They match their own vehicles but
// change nothing else: no account is added, paused, renamed, re-tokened or removed, and the pace and the invoices
// stay as they are, so no control is offered that the server would answer with 403, and no "new car".
//
// API: GET/PATCH integrations/tesla, GET/POST integrations/tesla/accounts, POST integrations/tesla/sign-in,
// POST integrations/tesla/sign-in/{sign_in}, PATCH/DELETE integrations/tesla/accounts/{id},
// GET/PUT integrations/tesla/accounts/{id}/cars, POST integrations/tesla/accounts/{id}/pull,
// GET integrations/tesla/status. All of them but the changes are read again now and then while the section is on screen
// (refresh(): the page asks for it).

import { h, replace, keepFocus } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { icon } from '../core/icons.js';
import { soldParts, soldOptions } from '../core/carswitch.js';
import { kv, tag, pill, note, metric, figures } from '../core/page.js';
import { field, form } from '../core/form.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { dateTime, ago, num, dur, time, tzName } from '../core/fmt.js';
import { askPassword } from './settings-server-move.js';
import { invoicesBlock, loadUnmatched } from './invoices-block.js';
import { pullBlock, quietly, inUse, redrawFacts, redrawTable } from './pull-now.js';

// "since midnight" as the server counted the requests (`polls_today_zone`): UTC, or the account's own time zone
const sinceWords = (z) => `Since midnight ${!z || z === 'UTC' ? 'UTC' : `in your own time zone (${String(z).replace(/_/g, ' ')})`}, for information: there is no cap on this side.`;

const enc = encodeURIComponent;
const BASE = 'integrations/tesla';
// Account times (added, last error, last good answer) are shown on this computer's clock, with the zone
// named: an account belongs to no car, so the last car's zone would make the same time read differently.
const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const at = (ms) => `${dateTime(ms, LOCAL)} ${tzName(LOCAL)}`;
// Sign-ins started here and not finished: the server has no call that ends one, and at most five are open,
// so a closed dialog's sign-in is used again by the next press (kept while it has two minutes left).
const openSignIns = new Map();

/* ---------------------------------------------------------------------- words */

export const ACCOUNT_STATUS = {
  checking: ['Checking', 'plain', 'Just added: the server is asking Tesla for its cars.'],
  ok: ['Reading', 'live', 'Tesla takes its sign-in; its matched cars are read.'],
  paused: ['Paused', 'plain', 'Its cars are not read until you resume it. Nothing is asked of Tesla meanwhile.'],
  sign_in_needed: ['Sign in again', 'warm', 'Tesla stopped taking its sign-in, so its cars are not read. Sign in at Tesla again, or give it a new refresh token. Nothing is asked of Tesla meanwhile.'],
  error: ['Not read', 'warm', 'Tesla refuses it, or answers with errors. See the last error.'],
};

export const CAR_MODE = {
  off: ['Not read', 'Not matched, left out, or its account is paused.'],
  watching_list: ['Watching the car list', 'Asleep or offline: only the list of cars is read, so the car is never woken.'],
  online_idle: ['Awake, idle', 'Awake with nothing going on: read at the parked pace.'],
  letting_sleep: ['Letting it sleep', 'Awake and quiet for 10 minutes: left alone for 21 minutes so it can fall asleep.'],
  charging: ['Charging', 'Read at the charging pace.'],
  driving: ['Driving', 'Read at the driving pace.'],
  backoff: ['Waiting after errors', 'Tesla answered with errors, or is limiting requests (429): nothing is asked until the next try, as long as Tesla asks. After a server error it waits longer each time, up to 15 minutes; after a refusal (403) an hour.'],
};

const CAR_STATE = { online: 'Online', asleep: 'Asleep', offline: 'Offline', unknown: 'Not known' };
const LOCATION = [
  ['driving_or_charging', 'While driving or charging', 'The usual: the position is asked for only while the car drives or charges.'],
  ['always', 'Always', 'Also while parked and awake. The car shows its location-shared icon whenever the position is asked for.'],
  ['never', 'Never', 'No position from the Tesla API at all: drives from it have no route and charges no place.'],
];
// How often Tesla is asked (`poll`): each read at its default or slower, never faster than its floor.
// [key, label, what is read, the step of its input (s)]
const POLL = [
  ['driving_ms', 'Driving', 'vehicle_data, with Tesla\'s live stream beside it', 0.5],
  ['charging_ms', 'Charging', 'vehicle_data', 1],
  ['idle_ms', 'Awake, idle', 'vehicle_data (then left alone so it can fall asleep)', 1],
  ['list_ms', 'Asleep or offline', 'the list of cars only: it never wakes a car', 1],
];
// the floors (the defaults) and ceilings when the server does not say them (it always does)
const POLL_LIMITS = {
  driving_ms: { min: 2500, default: 2500, max: 600000 }, charging_ms: { min: 5000, default: 5000, max: 1800000 },
  idle_ms: { min: 60000, default: 60000, max: 3600000 }, list_ms: { min: 30000, default: 30000, max: 3600000 },
};
const REGION = [['global', 'Global (tesla.com)'], ['china', 'China (tesla.cn)']];
// what an admin of some cars is told where an admin who sees every car has a control
const EVERY_CAR_ONLY = 'Only an admin who sees every car can change this.';

// error codes, in words (the API's message is kept when there is no better one)
const ERROR_WORDS = {
  tesla_refused: 'Tesla said no to this sign-in or token: it may have run out, been used already, or the Tesla password changed since. Sign in at Tesla again, or paste a new refresh token.',
  tesla_unreachable: 'Tesla could not be reached, or answered with an error. Nothing was kept. Try again in a few minutes.',
  account_exists: 'The cars of this Tesla account are already read through another Tesla account here. Replace that account\'s token instead, or remove it first.',
  other_account: 'This token is of another Tesla account: none of its cars are on this one. Add it as an account of its own, with a new token.',
  car_taken: 'One of these cars is already matched to a vehicle of another Tesla account here. Leave it out there first, or pick another car.',
  too_many_sign_ins: 'Five sign-ins are open already. Finish one, or wait up to ten minutes for them to run out.',
  no_such_sign_in: 'This sign-in ran out (it lasts ten minutes) or was used already. Close this and start a new one.',
  no_such_tesla_account: 'This Tesla account is not here any more: another admin may have removed it. Nothing was changed; the page now shows the accounts there are.',
  version_conflict: 'Someone else changed this a moment ago, so nothing was saved. The page now shows their change: make yours again if it is still needed.',
};
// last_error codes on an account or the whole input
const LAST_ERROR_WORDS = {
  sign_in_needed: 'Tesla stopped taking the sign-in',
  tesla_refused: 'Tesla refused the token',
  tesla_unreachable: 'Tesla could not be reached',
  endpoint_gone: 'Tesla closed the address the server reads; the server stops asking it',
  rate_limited: 'Tesla is limiting requests',
  forbidden: 'Tesla refused the request (403)',
  server_error: 'Tesla answered with a server error',
  timeout: 'Tesla took too long to answer',
};
export const lastErrorText = (e) => (e ? (LAST_ERROR_WORDS[e.code] || e.message || e.code) : null);

/** The password dialog's own codes, and our words for Tesla's. Mutates and returns the error. */
function words(e) {
  if (!e || e.name === 'AbortError') return e;
  if (e.code === 'password_needed') e.code = 'wrong_password';
  if (e.code === 'wrong_code') e.code = 'wrong_two_step';
  if (e.status === 409 && !ERROR_WORDS[e.code]) e.message = ERROR_WORDS.version_conflict;
  else if (ERROR_WORDS[e.code]) e.message = ERROR_WORDS[e.code];
  else if (e.code === 'invalid' && e.fields?.pasted_url) { /* the field shows the server's words */ }
  // the password goes in the dialog's own field
  if (e.fields) { delete e.fields.confirm_password; delete e.fields.code; if (!Object.keys(e.fields).length) e.fields = null; }
  return e;
}
// the account changed or went away since the page read it: the dialog closes and the page reads it again
const isStale = (e) => e && (e.code === 'no_such_tesla_account' || (e.status === 409 && !ERROR_WORDS[e.code]) || e.code === 'version_conflict');
/** run() for askPassword: our words for the error; a stale page closes the dialog with { stale: words }. */
const guarded = (fn) => async (...a) => {
  try { return await fn(...a); } catch (e) { words(e); if (isStale(e)) return { stale: e.message }; throw e; }
};
const withPw = (cred, body = {}) => ({ ...body, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
const code = (t) => h('code', { class: 'si-code' }, t);
const secs = (s) => (s == null ? '—' : s >= 120 && s % 60 === 0 ? `${num(s / 60)} min` : `${num(s, Number.isInteger(s) ? 0 : 1)} s`);
const msWords = (ms) => secs(ms / 1000);
/** "Tesla is limiting requests, next try at 14:05": Tesla answered 429 and nothing is asked before `until`. */
export const limitedText = (until, tz) => `Tesla is limiting requests, next try at ${dateTime(until, tz)}.`;
const limitedNote = (until, tz, cls = 'setting-note') => h('p', { class: [cls, 'warn', 'ta-limited'], role: 'status' }, icon('warn', 'ico--sm'),
  h('span', null, h('b', null, limitedText(until, tz)), ' This server sets no limit of its own: Tesla does the limiting, and the server waits as long as Tesla asks (at least a minute).'));

/* ---------------------------------------------------------------------- the section */

/**
 * The Tesla account section. ctx: the page's; cars: Sentry Mate's cars ({ id, name, ... }) for the match picker.
 * Returns { el, load(), refresh() } (load reads everything and paints; the page awaits it before ready(). refresh reads
 * it again quietly: the states, notes and figures are put in new, a form or a match being changed never).
 */
// With `account` (an id): that account's own page (?conn=tesla:<id>, pages/conn-detail.js), { parts: { status, settings,
// cars, shared, activity }, load(), fix(row) }: what its status card does not say already, Replace
// token, Pause and Remove in its row of actions, its name in a form of its own (Save asks the password), when its
// position is asked for; its cars; folded away, what is set for every Tesla account (how often Tesla is asked, the hosts,
// the invoices); and its facts (region, requests today, hosts) in Activity. The whole section (`el`) is for an admin of some cars and a non-admin
// only, so it has no control that changes an account. With `add`: the page to add one (?add=tesla),
// `onAdded(id)` once one is added. `onGone` is called after a Remove.
export function teslaSection(ctx, { cars = [], account: scope = null, add = false, onAdded = null, onGone = null } = {}) {
  const admin = ctx.admin;
  // an admin of some cars only reads, and matches their own cars (the server answers 403 to the rest)
  const every = admin && ctx.me?.cars === 'all';
  const parts = scope || add ? { status: h('div', { class: 'cd-part' }), settings: h('div', { class: 'cd-part' }), cars: h('div', { class: 'cd-part' }), shared: h('div', { class: 'cd-part' }), activity: h('div', { class: 'cd-part' }) } : null;
  let gone = false;
  const body = h('div', { class: 'ta-body' });
  const headPill = h('span', { class: 'ta-head-pill' });
  const el = h('section', { class: 'si-section ta', id: 'tesla', 'aria-label': 'Tesla account' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('car'), 'Tesla account'), headPill),
    h('p', { class: 'note' }, 'A second live input beside SMO: this server can sign in to a Tesla account and read its cars from Tesla\'s Owner API (the one Tesla\'s own app uses). It only reads: it never sends a car a command, and wakes a car only when an admin presses Wake and read. Off until an admin adds an account; before that the server makes no connection to Tesla at all. Pages then say for every row whether its data came from SMO, the Tesla API, or both.'),
    body);

  let ov = null, accounts = [], status = [], carRows = {}, unmatched = [];
  const carName = (id) => cars.find((c) => c.id === id)?.name || id;

  // everything the section shows. The accounts that cannot be read fail it (never "there is none"); a status or an
  // account's cars that cannot be read are as they were read before
  // `again`: read again quietly, the invoices not matched only when their counts moved (their block follows by itself)
  const invCounts = (o) => JSON.stringify([o?.invoices?.sessions, o?.invoices?.matched, o?.invoices?.unmatched]);
  async function read(again = false) {
    const quiet = (p, was) => p.catch((e) => { if (e?.name === 'AbortError') throw e; return was; });
    const [o, list, st, first] = await Promise.all([
      ctx.api.get(BASE),
      ctx.api.list(`${BASE}/accounts`).all(),
      quiet(ctx.api.list(`${BASE}/status`).all(), status),
      again ? null : loadUnmatched(ctx, 'tesla'),
    ]);
    const none = first || (invCounts(o) === invCounts(ov) ? unmatched : await loadUnmatched(ctx, 'tesla'));
    const rows = await Promise.all(list.map((a) => quiet(ctx.api.get(`${BASE}/accounts/${enc(a.id)}/cars`), carRows[a.id] || null)));
    return { o, list, st, none, rows: Object.fromEntries(list.map((a, i) => [a.id, rows[i] || { items: a.cars || [], version: a.version }])) };
  }
  const take = (r) => { ov = r.o; accounts = r.list; status = r.st; unmatched = r.none; carRows = r.rows; };
  // loads begun, whether the last one failed, and what the settings and matches drawn now were drawn from
  let loads = 0, failed = false, drawn = '';
  const settingsOf = () => JSON.stringify([ov.version, ov.enabled, ov.poll, ov.hosts,
    accounts.map((a) => [a.id, a.version, a.label, a.region, a.paused, a.location, a.status === 'sign_in_needed', carRows[a.id]?.version, (carRows[a.id]?.items || []).map((c) => [c.vehicle, c.match, c.suggested])])]);

  async function load() {
    if (!admin) {
      replace(headPill, pill('Admins only'));
      replace(body, h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ' Only an admin sees and changes the Tesla account: its status, its cars and how often Tesla is asked. Every page still says where its data came from (SMO, the Tesla API or an import).')), h('div', { hidden: true, cover: 'inv.settings.tesla' }));
      return;
    }
    loads++;
    let got;
    try { got = await read(); } catch (e) {
      if (e?.name === 'AbortError' || !ctx.alive()) return;
      // (what was read before stays on the page)
      if (ov) { flash(`The Tesla account could not be read again: ${errorWords(e).text}`, { kind: 'error' }); return; }
      failed = true;
      replace(headPill, pill('Not read', { tone: 'warm' }));
      const why = [h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The Tesla account could not be read: ', errorWords(e).text),
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => load() }, icon('reset', 'ico--sm'), 'Try again')];
      if (parts) { replace(parts.status, why); return; }
      replace(body, h('div', { class: 'panel panel-pad' }, why));
      return;
    }
    if (!ctx.alive()) return;
    failed = false;
    take(got);
    paint();
  }
  const refresh = quietly(async () => {
    if (!admin || add || !ctx.alive()) return;
    if (!ov) { if (failed) await load(); return; }
    const began = loads;
    const got = await read(true);
    // (a change saved meanwhile read the page itself)
    if (!ctx.alive() || began !== loads) return;
    take(got);
    if (settingsOf() !== drawn && !inUse(...(parts ? Object.values(parts) : [body]))) keepFocus(document.body, paint); else paintNow();
  });
  const reload = async (msg) => { if (msg) flash(msg); await load(); };
  /** After a dialog: nothing on cancel; the page read again with the right words when it was stale. */
  const after = async (r, msg) => {
    if (!r) return false;
    if (r.stale) { flash(r.stale, { kind: 'info' }); await load(); return false; }
    await reload(typeof msg === 'function' ? msg(r) : msg);
    return true;
  };

  // matched: cars matched to a car here or a new one; read: those the server reads now (not paused, mode not off)
  function carCounts() {
    let matched = 0, read = 0;
    for (const a of accounts) {
      for (const c of carRows[a.id]?.items || []) {
        if (c.match == null || c.match === 'leave_out') continue;
        matched++;
        if (!a.paused && c.mode && c.mode !== 'off') read++;
      }
    }
    return { matched, read };
  }
  const cars_ = (n) => `${num(n)} ${n === 1 ? 'car' : 'cars'}`;

  function paintHead() {
    const { matched, read } = carCounts();
    replace(headPill, !ov.enabled ? pill(every ? 'Off until an account is added' : 'No account reads a car you see', { lg: true })
      : read ? pill(`Reading ${cars_(read)}`, { tone: 'live', lg: true })
        : matched && accounts.every((a) => a.paused) ? pill('Paused: no car is read', { lg: true })
          : matched ? pill('No car is read now', { tone: 'warm', lg: true }) : pill('No car matched yet', { tone: 'warm', lg: true }));
  }
  function paint() {
    drawn = settingsOf();
    paintHead();
    if (parts) { paintParts(); return; }
    // (the whole section is only built for an admin of some cars, or a non-admin: no account is added from it)
    replace(body,
      h('div', { class: 'ta-grid' }, statusPanel()),
      invoicesBlock(ctx, { source: 'tesla', ov, base: BASE, unmatched, guarded, withPw, after }),
      accounts.length ? accounts.map(accountPanel) : null);
  }

  // the states, notes and figures put in new, in place; the matches too unless one is being changed. The forms, the
  // buttons and a pull's outcome stay as they are
  function paintNow() {
    paintHead();
    const panelNow = (parts ? parts.shared : body).querySelector('.ta-status .si-figs')?.closest('.ta-status');
    if (panelNow) {
      const next = statusPanel();
      const top = (p) => p.querySelector(':scope > .ta-hosts');
      redrawFacts(panelNow, [...next.children].slice(0, [...next.children].indexOf(top(next))), top(panelNow));
    }
    for (const a of accounts) {
      if (scope && a.id !== scope) continue;
      const box = (parts ? parts.cars : body).querySelector(`#${CSS.escape(`tesla-${a.id}`)}`);
      if (parts) {
        redrawFacts(parts.status, accountNotes(a));
        redrawFacts(parts.activity, h('div', { class: 'cd-facts' }, accountKv(a, { page: true })));
      } else if (box) redrawFacts(box, accountFacts(a), box.querySelector(':scope > .ta-loc'));
      const table = box?.lastElementChild;
      if (table && !inUse(table)) redrawTable(table, carsTable(a), settingsOf() !== drawn);
    }
  }

  /* ---------- the input as a whole: state, hosts, how often */
  const limits = () => ({ ...POLL_LIMITS, ...(ov.poll_limits || {}) });
  const pollNow = () => ({ ...Object.fromEntries(Object.entries(POLL_LIMITS).map(([k, v]) => [k, v.default])), ...(ov.poll || {}) });
  function statusPanel() {
    const p = pollNow(), lim = limits();
    const { matched, read } = carCounts();
    const paused = accounts.filter((a) => a.paused).length;
    const slower = (k) => p[k] !== lim[k].default;
    return h('div', { class: 'panel panel-pad ta-status' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('pulse'), parts ? 'Every Tesla account' : 'Status')),
      parts ? h('p', { class: 'setting-note' }, 'What is set here is for every Tesla account, not this one only.') : null,
      ov.rate_limited_until_ms ? limitedNote(ov.rate_limited_until_ms, LOCAL) : null,
      figures([
        metric('State', ov.enabled ? 'On' : 'Off', null, { size: 'sm', explain: ov.enabled ? `${num(ov.accounts)} ${ov.accounts === 1 ? 'account' : 'accounts'}${paused ? ` (${num(paused)} paused)` : ''}, ${read ? `${cars_(read)} read` : 'no car read now'}${matched > read ? `, ${num(matched)} matched` : ''}.` : 'Off until an account is added: no connection to Tesla is made.' }),
        // the input's activity is of every car: null for an admin of some cars
        every ? metric('Requests today', ov.polls_today, 'number', { size: 'sm', digits: 0, explain: ov.enabled ? sinceWords(ov.polls_today_zone) : 'None: there is no account.' }) : null,
        every ? metric('Connections set up', ov.clients_built, 'number', { size: 'sm', digits: 0, explain: 'To Tesla, since the server started.' }) : null,
      ].filter(Boolean), 'si-figs'),
      !every ? null : ov.last_error ? h('p', { class: 'si-last-error warn' }, icon('warn', 'ico--sm'), ' Last error: ', h('b', null, lastErrorText(ov.last_error)),
        ov.last_error.at_ms ? `, ${at(ov.last_error.at_ms)} (${ago(ov.last_error.at_ms)})` : '', '.') : h('p', { class: 'si-last-error faint' }, icon('check', 'ico--sm'), ' No error.'),
      h('div', { class: 'ta-hosts' }, h('span', { class: 'metric-label' }, 'Tesla hosts it talks to'),
        ov.hosts?.length ? h('ul', { class: 'ta-host-list' }, ov.hosts.map((x) => h('li', null, code(x))))
          : h('p', { class: 'faint' }, 'None while there is no account. Once one is added: Tesla\'s sign-in host, its Owner API and (outside China) its live stream, all over HTTPS.')),
      h('div', { class: 'ta-pace' },
        h('div', { class: 'ta-pace-head' }, h('span', { class: 'metric-label' }, 'How often Tesla is asked'),
          every ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => setPoll() }, icon('settings', 'ico--sm'), 'Change') : null),
        h('dl', { class: 'ta-poll-list' },
          POLL.map(([k, l, what]) => h('div', null,
            h('dt', null, h('span', { class: 'ta-poll-mode' }, l), h('span', { class: 'ta-poll-what faint' }, what)),
            h('dd', null, h('b', null, `every ${msWords(p[k])}`),
              h('span', { class: 'faint' }, slower(k) ? `slower than the default ${msWords(lim[k].default)}` : 'the default, the fastest allowed'))))),
        h('p', { class: 'setting-note' }, 'An asleep car is never woken on this schedule (only an admin\'s Wake and read wakes one), and an awake car with nothing going on is left alone after 10 minutes for 21 so it can fall asleep. Requests go one at a time per account. There is no daily cap on this side: Tesla does the limiting, and when it answers 429 (too many requests) the server waits as long as Tesla asks and says so here, on Data health and in the notices.'),
        every ? null : h('p', { class: 'setting-note ta-every-only' }, icon('lock', 'ico--sm'), ' ', EVERY_CAR_ONLY)));
  }
  async function setPoll() {
    // (the version of what the dialog shows: a change made elsewhere while it is open is never written over unseen)
    const p = pollNow(), lim = limits(), version = ov.version;
    const fields = POLL.map(([k, l, what, step]) => field({
      label: `${l}: every … seconds`, name: k, path: `poll.${k}`, type: 'number', value: p[k] / 1000, required: true,
      hint: `Reads ${what}. The default and fastest: ${msWords(lim[k].min)}; at most ${msWords(lim[k].max)}.`,
      attrs: { min: String(lim[k].min / 1000), max: String(lim[k].max / 1000), step: String(step), inputmode: 'decimal' },
    }));
    const r = await askPassword(ctx, {
      title: 'How often Tesla is asked',
      intro: h('p', { class: 'note ta-poll-note' }, 'Each read can be made slower than its default, never faster. Faster reads give finer drives and charges from the API. Tesla does the limiting: if it answers 429, the server waits as long as Tesla asks and tells you.'),
      submit: 'Save', extra: fields,
      run: guarded((cred) => {
        const v = Object.fromEntries(POLL.map(([k], i) => [k, Math.round(Number(fields[i].input.value) * 1000)]));
        const poll = Object.fromEntries(Object.entries(v).filter(([k, x]) => x !== p[k]));
        return ctx.api.patch(BASE, withPw(cred, { version, poll }));
      }),
    });
    await after(r, 'How often Tesla is asked: saved.');
  }

  /* ---------- adding an account */
  function addPanel() {
    const regionSel = h('select', { class: 'select', 'aria-label': 'Tesla region' }, REGION.map(([v, l]) => h('option', { value: v }, l)));
    const voidBox = h('input', { type: 'checkbox', id: 'ta-void' });
    return h('div', { class: 'panel panel-pad ta-add' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('plus'), accounts.length ? 'Add another account' : 'Add a Tesla account')),
      h('label', { class: 'ta-field' }, h('span', { class: 'metric-label' }, 'Region'), regionSel),
      h('div', { class: 'ta-ways' },
        h('div', { class: 'si-rule' },
          h('h3', null, 'Sign in at Tesla'),
          h('p', null, 'Opens Tesla\'s own sign-in page in a new tab. Tesla\'s page asks for the Tesla password, the two-step code and any captcha: this server never sees them. Then you paste the address Tesla ends on.'),
          h('label', { class: 'check ta-void', for: 'ta-void' }, voidBox, h('span', null, 'End on Tesla\'s ', code('/void/callback'), ' page instead (for a browser that refuses ', code('tesla://'), ' addresses)')),
          h('button', { class: 'btn btn--primary', type: 'button', onclick: (e) => signIn(e.currentTarget, regionSel.value, voidBox.checked ? 'void' : 'app') }, icon('ext', 'ico--sm'), 'Sign in at Tesla')),
        h('div', { class: 'si-rule' },
          h('h3', null, 'Paste a refresh token'),
          h('p', null, 'A Tesla refresh token from another tool. The server checks it with Tesla (one token refresh, one car list) before anything is kept, and never shows it again.'),
          h('button', { class: 'btn', type: 'button', onclick: () => addByToken(regionSel.value) }, icon('lock', 'ico--sm'), 'Paste a refresh token'))),
      h('p', { class: 'setting-note' }, 'A new account\'s cars are not read until you match each one to a car here, to a new car, or leave it out.'));
  }

  // again: the account whose sign-in Tesla stopped taking. It signs in once more under the name it has; its cars stay matched
  async function signIn(btn, region, redirect, again = null) {
    const key = `${region}|${redirect}`;
    let s = openSignIns.get(key);
    if (s && s.expires_ms - ctx.api.now() < 120_000) { openSignIns.delete(key); s = null; }
    if (!s) {
      btn.disabled = true;
      try { s = await ctx.api.post(`${BASE}/sign-in`, { region, redirect }); } catch (e) {
        if (e?.name !== 'AbortError') flash(`Could not start the sign-in: ${words(e).message}`, { kind: 'error' });
        return;
      } finally { btn.disabled = false; }
      openSignIns.set(key, s);
    }
    if (!ctx.alive()) return;
    const endsOn = redirect === 'void' ? `https://auth.tesla.${region === 'china' ? 'cn' : 'com'}/void/callback?code=…` : 'tesla://auth/callback?code=…';
    const label = field({ label: 'Name for this account', name: 'label', required: true, value: 'Tesla account', hint: 'Your own name for it, shown on this page. Not the account\'s e-mail.', attrs: { maxlength: '64', autocomplete: 'off' } });
    const pasted = field({ label: 'The address Tesla ended on', name: 'pasted_url', path: 'pasted_url', type: 'textarea', required: true,
      hint: `The whole address from the address bar, starting ${endsOn.split('?')[0]}`, attrs: { spellcheck: 'false', autocomplete: 'off', rows: '3', placeholder: endsOn } });
    const openBtn = h('a', { class: 'btn btn--primary', href: s.url, target: '_blank', rel: 'noopener noreferrer external' }, icon('ext', 'ico--sm'), 'Open Tesla\'s sign-in page');
    const intro = h('div', { class: 'ta-steps' },
      h('ol', { class: 'ta-step-list' },
        h('li', null, h('b', null, 'Open Tesla\'s page'), ' and sign in there. Tesla\'s own page asks for your Tesla password and code; this server never sees them. ', openBtn),
        h('li', null, h('b', null, 'The last page will not load.'), ' That is expected: Tesla ends on an address that starts ', code(endsOn.split('?')[0]), ', which a browser cannot open. The browser may show an error, or seem to do nothing; the address is still in its address bar.'),
        h('li', null, h('b', null, 'Copy that whole address'), ' from the address bar and paste it below, with your own Sentry Mate password.')),
      h('p', { class: 'note ta-expiry' }, icon('clock', 'ico--sm'), ` This sign-in lasts ten minutes, until ${time(s.expires_ms, LOCAL)} on this computer's clock, and works once.`));
    const r = await askPassword(ctx, {
      title: again ? `Sign in at Tesla again: ${again.label}` : 'Sign in at Tesla', intro, submit: again ? 'Sign in again' : 'Add the account', extra: again ? [pasted] : [label, pasted],
      run: async (cred, v) => {
        try {
          const a = await ctx.api.post(`${BASE}/sign-in/${enc(s.sign_in)}`, withPw(cred, { pasted_url: v.pasted_url.trim(), label: again ? again.label : v.label.trim() }));
          openSignIns.delete(key);
          return a;
        } catch (e) { if (e?.code === 'no_such_sign_in') openSignIns.delete(key); throw words(e); }
      },
    });
    if (again && r?.id === again.id) { await after(r, `${again.label} is signed in again.`); return; }
    // (signed in as somebody else: Tesla lists other cars, so it came in as an account of its own)
    if (await after(r, `${r?.label} added${again ? ' as another account: its cars are not the ones of the account that needed a sign-in' : ''}. Match its cars below to start reading them.`) && r.id) onAdded?.(r.id);
  }

  async function addByToken(region) {
    const label = field({ label: 'Name for this account', name: 'label', required: true, value: 'Tesla account', hint: 'Your own name for it. Not the account\'s e-mail.', attrs: { maxlength: '64', autocomplete: 'off' } });
    const reg = field({ label: 'Region', name: 'region', type: 'select', value: region, options: REGION });
    const tok = field({ label: 'Refresh token', name: 'refresh_token', path: 'refresh_token', type: 'textarea', required: true, hint: 'Checked with Tesla before it is kept. It is sealed on the server and never shown again.', attrs: { spellcheck: 'false', autocomplete: 'off', rows: '3' } });
    const r = await askPassword(ctx, {
      title: 'Add a Tesla account by refresh token', submit: 'Check with Tesla and add', extra: [label, reg, tok],
      intro: h('p', { class: 'note' }, 'Only paste a token of your own Tesla account. Anyone with it can read the account\'s cars, so it never leaves this server and no page shows it.'),
      run: guarded((cred, v) => ctx.api.post(`${BASE}/accounts`, withPw(cred, { label: v.label.trim(), region: v.region, refresh_token: v.refresh_token.trim() }))),
    });
    if (await after(r, `${r?.label} added. Match its cars below to start reading them.`) && r.id) onAdded?.(r.id);
  }

  /* ---------- one account's own page (?conn=tesla:<id>) */
  function paintParts() {
    const lock = h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ' ', EVERY_CAR_ONLY));
    replace(parts.shared, every ? [statusPanel(), invoicesBlock(ctx, { source: 'tesla', ov, base: BASE, unmatched, guarded, withPw, after })] : null);
    if (add) {
      replace(parts.status, h('p', { class: 'note' }, accounts.length ? `${num(accounts.length)} Tesla ${accounts.length === 1 ? 'account is' : 'accounts are'} added already: each has its own page in the Overview.` : 'No Tesla account is added yet: the server makes no connection to Tesla.'));
      replace(parts.settings, every ? addPanel() : lock);
      replace(parts.cars); replace(parts.activity);
      return;
    }
    const a = accounts.find((x) => x.id === scope);
    gone = !a;
    if (!a) {
      replace(parts.status, note(icon('info', 'ico--sm'), ' This Tesla account is not here any more: it was removed.'));
      replace(parts.settings); replace(parts.cars); replace(parts.activity);
      return;
    }
    const c = controls(a);
    // the status card says the state, the last error and what to do: here only what it does not (Tesla limiting); the
    // counts and facts are in Activity
    replace(parts.status, accountNotes(a));
    // one look for the row of actions (each a bordered button, as on a phone where each takes the whole width)
    c.tokenBtn.classList.remove('btn--ghost');
    replace(parts.settings, every ? [
      // Remove at the end of the row of actions, where it is seen at once (its confirm says the history stays)
      h('div', { class: 'row cd-actions' }, c.signInBtn, c.tokenBtn, c.pauseBtn, c.removeBtn),
      renameForm(a),
      h('div', { class: 'panel panel-pad' }, locBlock(a, c)),
    ] : lock);
    replace(parts.cars, h('div', { class: 'panel panel-pad ta-account', id: `tesla-${a.id}` }, pullPanel(a), carsTable(a)));
    replace(parts.activity, h('div', { class: 'cd-facts' }, accountKv(a, { page: true })));
  }
  // on its own page: what the status card does not say already
  function accountNotes(a) {
    const st = ACCOUNT_STATUS[a.status] || [a.status, 'plain', ''];
    // (a sign-in Tesla stopped taking, and a pause, have their words in "What to do")
    const say = a.status === 'checking' || a.status === 'error';
    return [
      say && st[2] ? h('p', { class: ['setting-note', a.status === 'error' && 'warn'] }, st[2]) : null,
      a.rate_limited_until_ms ? limitedNote(a.rate_limited_until_ms, LOCAL) : null,
    ];
  }
  // its name, in a form of its own; Save asks the password, its errors go under the field
  function renameForm(a) {
    const n = field({ label: 'Name', name: 'label', path: 'label', required: true, value: a.label, hint: 'Your own name for it, shown on these pages. Not the account\'s e-mail.', attrs: { maxlength: '64', autocomplete: 'off' } });
    const f = form({
      fields: [n], submit: 'Save', cls: 'si-form ta-name-form',
      async onSubmit(v) {
        const label = v.label.trim();
        if (!label) { f.setErrors({ label: 'Give it a name.' }); return; }
        const r = await askPassword(ctx, {
          title: `Rename ${a.label}`, submit: 'Rename', intro: null,
          run: async (cred) => {
            try { return await guarded(() => ctx.api.patch(`${BASE}/accounts/${enc(a.id)}`, withPw(cred, { version: a.version, label })))(); } catch (e) {
              if (e?.fields?.label) { f.setErrors(e.fields); return { fieldErr: true }; }
              throw e;
            }
          },
        });
        if (r?.fieldErr) return;
        await after(r, 'Renamed.');
      },
    });
    return h('div', { class: 'panel panel-pad ta-name' }, h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('settings'), 'Name')), f.el);
  }
  // the button that goes with the account's trouble (the overview row's reason)
  function fix(row) {
    if (!every || !accounts.some((x) => x.id === scope)) return null;
    // a button that presses the account's own control as it is when pressed (its version may have moved since)
    const press = (label, ic, which, primary = false) => h('button', { class: ['btn btn--sm', primary && 'btn--primary'], type: 'button', onclick: () => {
      const a = accounts.find((x) => x.id === scope);
      if (a) controls(a)[which].click();
    } }, icon(ic, 'ico--sm'), label);
    // (the row may tell it before the accounts are read again; its word for it is token_refused)
    if (accounts.find((x) => x.id === scope).status === 'sign_in_needed' || ['sign_in_needed', 'token_refused'].includes(row?.status_reason)) {
      return h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: (e) => {
        const a = accounts.find((x) => x.id === scope);
        if (a) signIn(e.currentTarget, a.region, a.redirect || 'app', a);
      } }, icon('ext', 'ico--sm'), 'Sign in at Tesla again');
    }
    switch (row?.status_reason) {
      case 'tesla_refused': return press('Replace token', 'lock', 'tokenBtn', true);
      case 'paused': return press('Resume', 'live', 'pauseBtn');
      default: return null;
    }
  }

  /* ---------- one account (the whole section: an admin of some cars, or a non-admin; its controls are on its own page) */
  function accountPanel(a) {
    const c = controls(a);
    return h('div', { class: 'panel panel-pad ta-account', id: `tesla-${a.id}` },
      accountFacts(a),
      locBlock(a, c),
      pullPanel(a),
      carsTable(a));
  }
  // "Pull now" and "Wake and read" for each car of the account that is matched to a car here (the admin sees only
  // those that are theirs); nothing while the account is not read
  function pullPanel(a) {
    const items = (carRows[a.id]?.items || []).filter((c) => c.match && c.match !== 'new' && c.match !== 'leave_out');
    if (!items.length) return null;
    if (a.paused || a.status === 'sign_in_needed') {
      return h('p', { class: 'setting-note ta-pull-off' }, icon('info', 'ico--sm'), ' Pull now: not while the account is ', a.paused ? 'paused.' : 'waiting for a new sign-in.');
    }
    return h('div', { class: 'ta-pull' },
      h('span', { class: 'metric-label' }, 'Read now'),
      items.map((c) => h('div', { class: 'ta-pull-car' },
        h('b', null, carName(c.match), c.display_name && c.display_name !== carName(c.match) ? h('span', { class: 'faint' }, ` (${c.display_name} at Tesla)`) : null),
        pullBlock(ctx, {
          path: `${BASE}/accounts/${enc(a.id)}/pull`,
          what: 'the car',
          buttons: [
            { label: 'Pull now', icon: 'pulse', body: { car: c.match, wake: false }, busy: 'Asking Tesla…', title: 'Reads the car now if it is awake. An asleep car is not woken.' },
            { label: 'Wake and read', icon: 'live', body: { car: c.match, wake: true }, busy: 'Waking the car (up to about 90 s)…', title: 'Wakes the car, then reads it. Waking uses a little battery.' },
          ],
          onDone: () => refresh(),
          note: 'Pull now never wakes the car: an asleep car is left asleep and the answer says so. Wake and read wakes it first (it uses a little battery, and the car may take up to about 90 s to come online). Tesla\'s limits still hold: a car is read at most every 15 s, and nothing is asked while Tesla asks the server to wait.',
        }))));
  }
  // its state, its notes and its facts
  function accountFacts(a) {
    const st = ACCOUNT_STATUS[a.status] || [a.status, 'plain', ''];
    const tl = [pill(st[0], { tone: st[1] }), h('span', { class: 'faint' }, a.region === 'china' ? 'China' : 'Global')];
    return [
      h('div', { class: 'ta-acc-head' }, h('div', { class: 'ta-acc-title' }, h('h3', null, a.label), tl)),
      st[2] ? h('p', { class: ['setting-note', a.status === 'sign_in_needed' || a.status === 'error' ? 'warn' : null] }, st[2]) : null,
      a.rate_limited_until_ms ? limitedNote(a.rate_limited_until_ms, LOCAL) : null,
      accountKv(a),
    ];
  }
  // its facts; on its own page (in Activity) with its region and without the last error, which the status card says
  function accountKv(a, { page = false } = {}) {
    const err = a.last_error;
    return kv([
      ['Added', at(a.added_ms), { icon: 'calendar' }],
      page ? ['Region', a.region === 'china' ? 'China (tesla.cn)' : 'Global (tesla.com)', { icon: 'globe' }] : null,
      // an account's activity is of every car it reads: null for an admin of some cars
      every ? ['Last good answer', a.last_ok_ms ? h('span', { title: at(a.last_ok_ms) }, ago(a.last_ok_ms)) : h('span', { class: 'faint' }, 'none yet'), { icon: 'check' }] : null,
      every && !page ? ['Last error', err ? h('span', { class: 'warn' }, lastErrorText(err), err.message && LAST_ERROR_WORDS[err.code] ? h('span', { class: 'faint' }, ` (${err.message})`) : null, err.at_ms ? h('span', { title: at(err.at_ms) }, `, ${ago(err.at_ms)}`) : '') : h('span', { class: 'faint' }, 'none'), { icon: 'warn' }] : null,
      a.polls_today != null ? ['Requests today', num(a.polls_today), { icon: 'pulse', title: sinceWords(a.polls_today_zone) }] : null,
      ['Hosts', h('span', { class: 'ta-inline-hosts' }, (a.hosts || []).map((x) => code(x))), { icon: 'globe' }],
    ]);
  }
  // when its cars' position is asked for
  function locBlock(a, c) {
    return h('div', { class: 'ta-loc' },
      h('div', { class: 'ta-pace-head' }, h('span', { class: 'metric-label' }, 'Ask for the cars\' position'),
        every ? c.locSeg : h('b', null, LOCATION.find((x) => x[0] === a.location)?.[1] || a.location)),
      every ? null : h('p', { class: 'setting-note ta-every-only' }, icon('lock', 'ico--sm'), ' ', EVERY_CAR_ONLY),
      h('p', { class: 'setting-note' }, icon('info', 'ico--sm'), ' While the position is asked for, the car shows an icon on its screen that its location is shared. ', LOCATION.find((x) => x[0] === a.location)?.[2] || ''));
  }
  // an account's controls: Pause or Resume, Rename (a dialog), Replace token, Remove, the position choice
  function controls(a) {
    const patch = (title, intro, submit, bodyOf, extra = [], msg = 'Saved.', danger = false) => async () => {
      const r = await askPassword(ctx, {
        title, intro: intro ? h('p', { class: 'note' }, intro) : null, submit, extra, danger,
        run: guarded((cred, v) => ctx.api.patch(`${BASE}/accounts/${enc(a.id)}`, withPw(cred, { version: a.version, ...bodyOf(v) }))),
      });
      await after(r, msg);
    };
    const pauseBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: patch(a.paused ? `Resume ${a.label}?` : `Pause ${a.label}?`,
      a.paused ? 'Its matched cars are read again from now on.' : 'Its cars are not read until you resume it. Nothing is asked of Tesla meanwhile; the history already stored stays.',
      a.paused ? 'Resume' : 'Pause', () => ({ paused: !a.paused }), [], a.paused ? `${a.label} resumed.` : `${a.label} paused.`) }, icon(a.paused ? 'live' : 'moon', 'ico--sm'), a.paused ? 'Resume' : 'Pause');
    // (first in the row, and only while Tesla does not take its sign-in)
    const signInBtn = a.status === 'sign_in_needed' ? h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: (e) => signIn(e.currentTarget, a.region, a.redirect || 'app', a) }, icon('ext', 'ico--sm'), 'Sign in at Tesla again') : null;
    const tokenBtn = h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => {
      const f = field({ label: 'New refresh token', name: 'refresh_token', path: 'refresh_token', type: 'textarea', required: true, hint: 'Checked with Tesla before it replaces the old one.', attrs: { spellcheck: 'false', autocomplete: 'off', rows: '3' } });
      return patch(`New token for ${a.label}`, 'For an account Tesla stopped taking (sign in again), or a token you renewed elsewhere. The old token is deleted.', 'Check with Tesla and replace', (v) => ({ refresh_token: v.refresh_token.trim() }), [f], 'Token replaced and checked with Tesla.')();
    } }, icon('lock', 'ico--sm'), 'Replace token');
    // Remove, in the row of actions (the only Remove: a list of connections has none): the password asked, saying the
    // history stays; once removed, onGone (the page goes back to the Overview)
    const removeIt = async () => {
      const r = await askPassword(ctx, {
        title: `Remove ${a.label}?`, danger: true, submit: 'Remove the account',
        intro: h('p', { class: 'note' }, 'Reading stops at once and the sealed file with its tokens is deleted. The history already stored from it stays, marked as data from the Tesla API.'),
        run: guarded((cred) => ctx.api.send('DELETE', `${BASE}/accounts/${enc(a.id)}`, withPw(cred))),
      });
      const done = await after(r, `${a.label} removed. Its history stays.`);
      if (done && scope) onGone?.();
      return done;
    };
    const removeBtn = h('button', { class: 'btn btn--sm btn--danger ta-remove', type: 'button', onclick: () => removeIt() }, icon('x', 'ico--sm'), 'Remove');

    const locSeg = h('div', { class: 'seg', role: 'group', 'aria-label': `When ${a.label}'s car positions are asked for` },
      LOCATION.map(([v, l, why]) => h('button', { class: 'seg-btn', type: 'button', title: why, 'aria-pressed': String(a.location === v),
        onclick: () => (a.location === v ? null : patch(`Position: ${l.toLowerCase()}?`, why, 'Save', () => ({ location: v }), [], 'When the position is asked for: saved.')()) }, l)));
    return { signInBtn, pauseBtn, tokenBtn, removeBtn, locSeg };
  }

  /* ---------- an account's cars: match each one, and what the server does for it now */
  function carsTable(a) {
    const data = carRows[a.id] || { items: a.cars || [], version: a.version };
    const items = data.items || [];
    if (!items.length) return emptyState({ icon: 'car', title: 'No cars on this account', text: 'Tesla lists no car for this account. A car added to it at Tesla shows here within a few minutes.' });
    // cars here another Tesla account already reads: the server refuses them (car_taken), so they are not offered
    const takenBy = new Map();
    for (const o of accounts) {
      if (o.id === a.id) continue;
      for (const c of carRows[o.id]?.items || []) if (c.match && c.match !== 'new' && c.match !== 'leave_out') takenBy.set(c.match, o.label);
    }
    const soldIds = new Set(cars.filter((x) => x.sold).map((x) => x.id));
    const opts = [['', 'Not decided (not read)'], ...cars.map((c) => [c.id, takenBy.has(c.id) ? `${c.name} (read through ${takenBy.get(c.id)})` : c.name, takenBy.has(c.id)]), ...(every ? [['new', 'A new car']] : []), ['leave_out', 'Leave out (not read)']];
    const sels = new Map();
    const saveBtn = h('button', { class: 'btn btn--primary btn--sm', type: 'button', hidden: true }, icon('check', 'ico--sm'), 'Save matches');
    const problem = h('p', { class: 'warn ta-match-warn', role: 'alert', hidden: true });
    const changed = () => items.filter((c) => (sels.get(c.vehicle).value || null) !== (c.match ?? null));
    // one car here takes one Tesla vehicle: two vehicles of this account on one car would both feed it
    const doubled = () => {
      const seen = new Map();
      for (const c of items) {
        const v = sels.get(c.vehicle).value;
        if (!v || v === 'new' || v === 'leave_out') continue;
        seen.set(v, [...(seen.get(v) || []), c]);
      }
      return [...seen].filter(([, list]) => list.length > 1);
    };
    const sync = () => {
      const dup = doubled();
      const bad = new Set(dup.flatMap(([, list]) => list.map((c) => c.vehicle)));
      for (const [veh, sel] of sels) { sel.classList.toggle('is-invalid', bad.has(veh)); sel.setAttribute('aria-invalid', String(bad.has(veh))); }
      replace(problem, dup.length ? [icon('warn', 'ico--sm'), ' ', dup.map(([car, list]) => `${list.map((c) => c.display_name || c.vehicle).join(' and ')} are both matched to ${carName(car)}.`).join(' '), ` One car here takes one Tesla car: pick another car, ${every ? 'A new car, ' : ''}or Leave out.`] : null);
      problem.hidden = !dup.length;
      saveBtn.hidden = !changed().length;
      saveBtn.disabled = !!dup.length;
    };
    saveBtn.addEventListener('click', async () => {
      const ch = changed();
      if (!ch.length || doubled().length) return;
      // the admin's session alone: no password asked again (a match stores and shows no token)
      saveBtn.disabled = true;
      saveBtn.setAttribute('aria-busy', 'true');
      let r = null;
      try { r = await guarded(() => ctx.api.put(`${BASE}/accounts/${enc(a.id)}/cars`, { version: data.version ?? a.version, items: ch.map((c) => ({ vehicle: c.vehicle, match: sels.get(c.vehicle).value || null })) }))(); } catch (e) { if (e?.name !== 'AbortError') flash(errorWords(e).text, { kind: 'error' }); } finally { saveBtn.disabled = false; saveBtn.removeAttribute('aria-busy'); sync(); }
      await after(r, 'Matches saved.');
    });
    const rows = items.map((c) => {
      const sv = status.find((s) => s.account === a.id && s.vehicle === c.vehicle) || {};
      const pre = c.match ?? c.suggested ?? '';
      const known = opts.some(([v]) => v === pre) ? opts : [...opts, [pre, carName(pre)]];
      // a suggestion another account already reads is not taken over: the picker starts at Not decided
      const start = c.match == null && takenBy.has(pre) ? '' : pre;
      const sel = h('select', { class: 'select', 'aria-label': `Sentry Mate car for ${c.display_name || c.vehicle}` },
        (() => { // sold cars last, in a "Sold cars" group, unless matched or suggested
          const mk = ([v, l, taken]) => h('option', { value: v, selected: v === start, disabled: taken && v !== c.match ? true : null }, l);
          const { main, sold } = soldParts(known, [start, c.match, pre], { id: ([v]) => v, isSold: ([v]) => soldIds.has(v) });
          return [main.map(mk), soldOptions(sold, mk)];
        })());
      sel.addEventListener('change', sync);
      sels.set(c.vehicle, sel);
      const mode = CAR_MODE[c.mode] || [c.mode, ''];
      const next = sv.next_poll_ms ?? null;
      const tz = cars.find((x) => x.id === c.match)?.time_zone || ctx.tz;
      return h('tr', null,
        h('td', null, h('span', { class: 'cell-text' }, h('b', null, c.display_name || 'No name at Tesla'), h('span', { class: 'sub' }, [c.year, c.model].filter(Boolean).join(' '), ' · ', h('span', { class: 'mono' }, c.vin_prefix || '—')))),
        h('td', null, h('div', { class: 'ta-match' }, sel, c.match == null && c.suggested && !takenBy.has(c.suggested) ? tag('Suggested: same VIN prefix', 'live') : null)),
        h('td', null, h('span', { class: 'ta-cell-label' }, 'Tesla says: '), CAR_STATE[c.state] || c.state || '—'),
        h('td', null, h('span', { class: 'cell-text', title: mode[1] }, h('span', null, mode[0], sv.streaming ? ' · live stream' : ''),
          c.mode === 'backoff' && next ? h('span', { class: 'sub warn' }, `Next try ${time(next, tz)} (in ${dur(Math.max(0, next - ctx.api.now()))})`)
            : next && c.mode !== 'off' ? h('span', { class: 'sub' }, `Next read ${time(next, tz)}`) : h('span', { class: 'sub' }, mode[1]))),
        h('td', { class: 'num' }, sv.last_data_ms ? h('span', { title: dateTime(sv.last_data_ms, tz) }, h('span', { class: 'ta-cell-label' }, 'Last data '), ago(sv.last_data_ms)) : h('span', null, h('span', { class: 'ta-cell-label' }, 'Last data '), h('span', { class: 'faint' }, 'none yet'))));
    });
    // a waiting suggestion is already picked: it can be saved as it is
    sync();
    return h('div', { class: 'ta-cars' },
      h('div', { class: 'ta-cars-head' }, parts ? h('h3', { class: 'panel-title' }, icon('car'), items.length === 1 ? 'Its car' : `Its cars (${items.length})`)
        : h('span', { class: 'metric-label' }, `Its cars (${items.length})`), saveBtn),
      problem,
      h('div', { class: 'tbl-scroll' }, h('table', { class: 'tbl ta-tbl' },
        h('thead', null, h('tr', null, ['Car at Tesla', 'Sentry Mate car', 'Tesla says', 'What the server does', 'Last data'].map((t, i) => h('th', { class: i === 4 ? 'num' : null, scope: 'col' }, t)))),
        h('tbody', null, rows))),
      h('p', { class: 'setting-note' }, `A car is read only once it is matched to a car here${every ? ' or to a new car' : ''}. A new vehicle whose whole VIN is that of exactly one car here (known from an import of its history, or from a Tesla or TeslaFi car already matched to it), a car no other Tesla vehicle is matched to or left out, is matched automatically by VIN and read at once. A suggestion only has the same VIN prefix as a car here; it is not saved until you press Save matches.`));
  }

  return parts ? { parts, load, refresh, fix, gone: () => gone, titles: { shared: 'For every Tesla account: how often Tesla is asked, the hosts, the invoices', activity: 'Its requests today' } } : { el, load, refresh };
}

/** Status rows for Data health: what the server does for one car (null when no Tesla vehicle reads it). */
export function teslaCarStatus(ctx, statusItems, carId) {
  const sv = (statusItems || []).filter((s) => s.car === carId);
  if (!sv.length) return null;
  return sv.map((s) => {
    const mode = s.rate_limited_until_ms ? ['Waiting for Tesla', 'Tesla is limiting requests (429): nothing is asked until its wait ends.'] : CAR_MODE[s.mode] || [s.mode, ''];
    return [
      ['What the server does', h('span', null, h('b', null, mode[0]), s.streaming ? ' · live stream' : '', h('span', { class: 'faint' }, ` (Tesla says ${(CAR_STATE[s.car_state] || s.car_state || 'not known').toLowerCase()})`)), { icon: 'globe', title: mode[1] }],
      ['Last Tesla data', s.last_data_ms ? h('span', { title: dateTime(s.last_data_ms, ctx.tz) }, ago(s.last_data_ms)) : h('span', { class: 'faint' }, 'none yet'), { icon: 'clock' }],
      s.rate_limited_until_ms ? ['Tesla', h('span', { class: 'warn ta-limited-kv' }, h('b', null, limitedText(s.rate_limited_until_ms, ctx.tz))), { icon: 'warn' }] : null,
      [s.mode === 'backoff' ? 'Next try' : 'Next read', s.next_poll_ms ? `${time(s.next_poll_ms, ctx.tz)}${s.rate_limited_until_ms ? ' (when Tesla\'s wait ends)' : s.mode === 'backoff' ? ' (waiting after errors)' : ''}` : h('span', { class: 'faint' }, 'not planned'), { icon: 'calendar' }],
      s.polls_today != null ? ['Tesla requests today', num(s.polls_today), { icon: 'pulse', title: sinceWords(s.polls_today_zone) }] : null,
      s.last_error && !s.rate_limited_until_ms ? ['Tesla error', h('span', { class: 'warn' }, lastErrorText(s.last_error)), { icon: 'warn' }] : null,
    ];
  })[0];
}

export const teslaAccountHref = (id) => `${buildUrl('settings-integrations')}#tesla-${id}`;
