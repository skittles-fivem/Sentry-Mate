// Settings: Integrations, the Live feed tab (#live-links): a car's CAN Bridge streams the car's values here as each
// CAN frame is seen, for the Stream Deck keys. First each car's Live stream switch (off until an admin turns it on):
// while it is on, the car's CAN Bridge streams with the car's upload token, which it has already, so there is nothing
// to paste. Below it, the car's live link with a token of its own, for older CAN Bridge apps. One link per car.
//
// Admins only, reading included; an admin of some cars gets their cars only (the server answers only those). Turning a
// stream on, and making a link (and a new one), ask for the admin's own password again (and the two-step code):
// askPassword() from settings-server-move.js. Turning a stream off is at once; turning a link off asks only to be sure.
// The whole link, with its token, is shown once in a dialog; the server keeps only the token's SHA-256. Each car's
// state is when its newest live frame arrived (the server's live view, memory only). What a car streams is kept in
// memory only, never stored.
//
// API: GET/POST integrations/live-links, PATCH/DELETE integrations/live-links/{car}.

import { h, replace } from '../shared/dom.js';
import { icon } from '../core/icons.js';
import { kv, tag, pill, note } from '../core/page.js';
import { errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { openDialog, confirmDialog } from '../core/dialog.js';
import { dateTime, ago } from '../core/fmt.js';
import { askPassword } from './settings-server-move.js';

const BASE = 'integrations/live-links';
const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
/** A newest frame this recent: the car streams now. */
const NOW_MS = 10_000;
const code = (t) => h('code', { class: 'si-code' }, t);
const carName = (c) => c.name || c.id;

const STEPS = [
  ['Make the link', 'for a car below (your password again). It is shown once.'],
  ['Paste it into the CAN Bridge app', 'on the Screenmate: Servers, Live stream (Stream Deck), Live link. Then Apply & restart.'],
  ['Watch the keys', 'the Stream Deck keys of that car follow its values as they happen while the link streams, and its Now (about a minute behind) otherwise.'],
];

/** Words for an error of these routes. */
function errorText(e) {
  if (e?.code === 'no_link') return 'That car has no live link any more.';
  if (e?.code === 'no_such_car') return 'There is no such car, or your account may not see it.';
  return errorWords(e).text;
}

/** What a car's live view says: streaming now, its last frame, waiting, or off. */
function stateOf(on, last) {
  if (last && Date.now() - last <= NOW_MS) return pill('Streaming now', { tone: 'live' });
  if (last) return h('span', { class: 'faint', title: dateTime(last, LOCAL) }, `Last frame ${ago(last)}`);
  return h('span', { class: 'faint' }, on ? 'Nothing received yet' : 'Off');
}

/** The Live feed. Returns { el, load() } (load reads and paints; the page awaits it before ready()). */
export function liveLinksSection(ctx, { cars = [] } = {}) {
  const admin = ctx.admin;
  const body = h('div', { class: 'sd-body' });
  const headPill = h('span', { class: 'ta-head-pill' });
  const el = h('section', { class: 'si-section sd', id: 'live-links', 'aria-label': 'Live feed' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('monitor'), 'Live feed'), headPill),
    h('p', { class: 'note' }, 'A car\'s CAN Bridge streams its values here as each CAN frame is seen (battery volts and amps, power in and out, the coolant inlets, the motors, the 12 V system, speed and more) so its Stream Deck keys follow the car within a fraction of a second. Kept in memory only: never stored, never in the history (the logs still upload as before), and never a position.'),
    body);
  let d = null;

  async function load() {
    if (!admin) {
      replace(headPill, pill('Admins only'));
      replace(body, h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ' Only an admin turns a car\'s live stream on.')));
      return;
    }
    try {
      d = await ctx.api.get(BASE);
    } catch (e) {
      if (e?.name === 'AbortError') return;
      replace(headPill, pill('Not read', { tone: 'warm' }));
      replace(body, h('div', { class: 'panel panel-pad' }, h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The live streams could not be read: ', errorText(e))));
      return;
    }
    if (!ctx.alive()) return;
    paint();
  }

  /** The cars to show: the page's cars, and any the answer names that the page's list lacks. */
  function carRows() {
    const seen = new Set(cars.map((c) => c.id));
    const more = [...(d.streams || []), ...(d.links || [])].map((x) => x.car).filter((c) => !seen.has(c.id) && seen.add(c.id));
    return [...cars, ...more];
  }

  function streamSwitch(c, on) {
    const id = `ll-stream-${c.id}`;
    const input = h('input', { type: 'checkbox', id, role: 'switch', checked: on, 'aria-label': `Live stream of ${carName(c)}`,
      onchange: () => setStream(c, input.checked, input) });
    return h('div', { class: 'switch-row si-switch' }, h('span', { class: 'switch' }, input, h('i', { 'aria-hidden': 'true' })),
      h('label', { for: id }, on ? 'Enabled' : 'Disabled'));
  }

  function paint() {
    const streams = d.streams || [];
    const links = d.links || [];
    replace(headPill, streams.length ? pill(`${streams.length} on`, { tone: 'live', lg: true }) : pill('Off', { lg: true }));
    const onOf = new Map(streams.map((s) => [s.car.id, s]));
    const linkOf = new Map(links.map((l) => [l.car.id, l]));
    const all = carRows();
    const streamRows = all.map((c) => {
      const s = onOf.get(c.id);
      const last = s?.last_frame_ms ?? linkOf.get(c.id)?.last_frame_ms ?? null;
      return h('tr', { 'data-car': c.id },
        h('td', null, h('b', null, carName(c))),
        h('td', null, streamSwitch(c, !!s)),
        h('td', { class: 'll-state' }, stateOf(!!s, last)));
    });
    const linkRows = all.map((c) => {
      const l = linkOf.get(c.id);
      return h('tr', { 'data-car': c.id },
        h('td', null, h('b', null, carName(c))),
        h('td', null, l
          ? h('span', null, pill('On', { tone: 'live' }), ' ', h('span', { class: 'faint', title: dateTime(l.made_ms, LOCAL) }, `made ${ago(l.made_ms)}`))
          : h('span', { class: 'faint' }, 'No live link')),
        h('td', { class: 'num' }, h('div', { class: 'row sd-actions ll-actions' }, l
          ? [h('button', { class: 'btn btn--sm', type: 'button', onclick: () => make(c, true) }, icon('reset', 'ico--sm'), 'New link'),
            h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => turnOff(c) }, icon('x', 'ico--sm'), 'Turn off')]
          : h('button', { class: 'btn btn--sm', type: 'button', onclick: () => make(c, false) }, icon('plus', 'ico--sm'), 'Make a live link'))));
    });
    const pinShort = d.pin ? d.pin.replace(/^cert:/, '').slice(0, 16) : null;
    const table = (label, head, rows, { numLast = false } = {}) => h('div', { class: 'tbl-scroll' }, h('table', { class: 'tbl ll-table', 'aria-label': label },
      h('thead', null, h('tr', null, head.map((x, i) => h('th', { scope: 'col', class: numLast && i === head.length - 1 ? 'num' : null }, x)))),
      h('tbody', null, rows)));
    replace(body,
      h('div', { class: 'panel panel-pad sd-panel ll-streams', id: 'll-streams' },
        h('h3', { class: 'si-h3' }, 'Live stream'),
        h('p', { class: 'note' }, 'While a car\'s live stream is enabled, its CAN Bridge streams with the car\'s upload token, which it already has: nothing to paste. Disabled, the server refuses it. A stream running when it is disabled ends at once.'),
        all.length ? table('Live stream by car', ['Car', 'Live stream', 'State'], streamRows) : h('p', { class: 'faint' }, 'There are no cars yet.')),
      h('div', { class: 'panel panel-pad sd-panel ll-older', id: 'll-older' },
        h('h3', { class: 'si-h3' }, 'Live link for older CAN Bridge apps'),
        h('p', { class: 'note' }, 'An older CAN Bridge app streams to a link of its own instead, with its own token, separate from the log uploads: it works whether the car\'s live stream is enabled or not.'),
        kv([
          ['Streams to', d.address ? code(d.address) : h('span', { class: 'warn' }, 'not known: the server\'s certificate or upload port is not known here')],
          ['Certificate', pinShort ? h('span', null, code(`${pinShort}…`), ' ', h('span', { class: 'faint' }, 'pinned in the link')) : h('span', { class: 'faint' }, 'not known')],
        ]),
        all.length ? table('Live links by car', ['Car', 'Live link', h('span', { class: 'sr-only' }, 'Actions')], linkRows, { numLast: true }) : null,
        h('ol', { class: 'ta-step-list' }, STEPS.map(([t, x]) => h('li', null, h('b', null, t), ', ', x))),
        h('p', { class: 'setting-note' }, 'A new certificate for this server needs new links (the old pin no longer matches). The CAN Bridge app sends only the values these keys show, never the car\'s position.')));
  }

  async function setStream(car, on, input) {
    const send = (extra = {}) => ctx.api.patch(`${BASE}/${encodeURIComponent(car.id)}`, { stream: on, ...extra });
    let got = null;
    if (on) {
      got = await askPassword(ctx, {
        title: `Enable the live stream of ${carName(car)}?`,
        submit: 'Enable',
        intro: h('p', { class: 'note' }, 'The car\'s CAN Bridge then streams its values here with the car\'s upload token.'),
        run: async (cred) => {
          try { return await send({ confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) }); } catch (e) {
            if (e.code === 'wrong_password' || e.code === 'wrong_two_step' || e.status === 429) throw e;
            flash(errorText(e), { kind: 'error' });
            return null;
          }
        },
      });
    } else {
      try { got = await send(); } catch (e) {
        if (e?.name === 'AbortError') return;
        flash(errorText(e), { kind: 'error' });
      }
    }
    if (!ctx.alive()) return;
    if (!got) { input.checked = !on; return; }
    d = got;
    paint();
    flash(on ? `The live stream of ${carName(car)} is enabled.` : `The live stream of ${carName(car)} is disabled.`);
  }

  async function make(car, again) {
    const made = await askPassword(ctx, {
      title: again ? `Make a new live link for ${carName(car)}?` : `Make a live link for ${carName(car)}?`,
      submit: again ? 'New link' : 'Make the link',
      intro: h('p', { class: 'note' }, again ? 'The link in use now stops working at once: paste the new one into the CAN Bridge app.' : 'The link lets the car\'s CAN Bridge stream its values here. Keep it like a password.'),
      run: async (cred) => {
        try { return await ctx.api.post(BASE, { car: car.id, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) }); } catch (e) {
          if (e.code === 'wrong_password' || e.code === 'wrong_two_step' || e.status === 429) throw e;
          flash(errorText(e), { kind: 'error' });
          return null;
        }
      },
    });
    if (!made) return;
    d = made;
    paint();
    await showLink(made);
  }

  async function turnOff(car) {
    if (!await confirmDialog(`${carName(car)}'s older CAN Bridge app stops streaming to its link. A new link can be made at any time; the car's live stream switch is not changed.`, { title: 'Turn the live link off?', ok: 'Turn off', danger: true })) return;
    try { d = await ctx.api.del(`${BASE}/${encodeURIComponent(car.id)}`); flash('The live link is off.'); } catch (e) {
      if (e?.name === 'AbortError') return;
      flash(errorText(e), { kind: 'error' });
      await load();
      return;
    }
    paint();
  }

  /** The new link, shown once, with Copy. */
  async function showLink(made) {
    const link = made.link || '';
    const input = h('input', { class: 'input mono sd-secret', readonly: true, value: link, 'aria-label': 'The live link', onfocus: (e) => e.target.select() });
    const said = h('span', { class: 'faint sd-copied', 'aria-live': 'polite' });
    await openDialog({
      title: 'The live link', wide: true,
      body: [
        h('p', null, h('b', null, 'The link is shown only now:'), ' the server keeps only a check value of its token, so nobody can read it back. If it is lost, make a new link.'),
        link ? null : h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' This server\'s address is not known here: the token alone is below. Put it after ', code('https://<this server>:<upload port>/api/can/live?token='), '.'),
        h('div', { class: 'sd-linkbox' },
          h('p', { class: 'sd-linklabel' }, 'Live link for ', made.car?.name || made.car?.id || 'the car', ' ', tag('shown once', 'warm')),
          h('div', { class: 'row sd-secret-row' }, link ? input : h('input', { class: 'input mono sd-secret', readonly: true, value: made.token, 'aria-label': 'The live link\'s token' }),
            h('button', { class: 'btn btn--sm', type: 'button', onclick: async () => {
              try { await navigator.clipboard.writeText(link || made.token); said.textContent = 'Copied.'; } catch { input.select(); said.textContent = 'Select and copy it by hand (Ctrl+C).'; }
            } }, icon('check', 'ico--sm'), 'Copy'), said)),
        h('ol', { class: 'ta-step-list' }, STEPS.slice(1).map(([t, x]) => h('li', null, h('b', null, t), ', ', x))),
      ],
    });
  }

  return { el, load };
}
