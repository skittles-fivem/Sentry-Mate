// Settings: Integrations, the Live links section (#live-links): a car's live link is where its CAN Bridge streams the
// car's values as each CAN frame is seen, for the Stream Deck keys. Its own link and token, separate from the upload
// tokens: a bridge that uploads its logs to two servers streams live to this one link. One per car.
//
// Admins only, reading included. Making a link (and a new one) asks for the admin's own password again (and the
// two-step code): askPassword() from settings-server-move.js. The whole link, with its token, is shown once in a
// dialog; the server keeps only the token's SHA-256. Turning one off asks only to be sure. What a link streams is
// kept in memory only, never stored.
//
// API: GET/POST integrations/live-links, DELETE integrations/live-links/{car}.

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
const code = (t) => h('code', { class: 'si-code' }, t);

const STEPS = [
  ['Make the link', 'for a car above (your password again). It is shown once.'],
  ['Paste it into the CAN Bridge app', 'on the Screenmate: Servers, Live stream (Stream Deck), Live link. Then Apply & restart.'],
  ['Watch the keys', 'the Stream Deck keys of that car follow its values as they happen while the link streams, and its Now (about a minute behind) otherwise.'],
];

/** Words for an error of these routes. */
function errorText(e) {
  if (e?.code === 'no_link') return 'That car has no live link any more.';
  if (e?.code === 'no_such_car') return 'There is no such car, or your account may not see it.';
  return errorWords(e).text;
}

/** The Live links section. Returns { el, load() } (load reads and paints; the page awaits it before ready()). */
export function liveLinksSection(ctx, { cars = [] } = {}) {
  const admin = ctx.admin;
  const body = h('div', { class: 'sd-body' });
  const headPill = h('span', { class: 'ta-head-pill' });
  const el = h('section', { class: 'si-section sd', id: 'live-links', 'aria-label': 'Live links' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('monitor'), 'Live links'), headPill),
    h('p', { class: 'note' }, 'A car\'s CAN Bridge streams its values here as each CAN frame is seen (battery volts and amps, power in and out, the coolant inlets, the motors, the 12 V system, speed and more) so its Stream Deck keys follow the car within a fraction of a second. A link of its own, separate from the log uploads. Kept in memory only: never stored, never in the history (the logs still upload as before), and never a position.'),
    body);
  let d = null;

  async function load() {
    if (!admin) {
      replace(headPill, pill('Admins only'));
      replace(body, h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ' Only an admin makes a car\'s live link.')));
      return;
    }
    try {
      d = await ctx.api.get(BASE);
    } catch (e) {
      if (e?.name === 'AbortError') return;
      replace(headPill, pill('Not read', { tone: 'warm' }));
      replace(body, h('div', { class: 'panel panel-pad' }, h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The live links could not be read: ', errorText(e))));
      return;
    }
    if (!ctx.alive()) return;
    paint();
  }

  function paint() {
    const links = d.links || [];
    replace(headPill, links.length ? pill(`${links.length} on`, { tone: 'live', lg: true }) : pill('Off', { lg: true }));
    const has = new Map(links.map((l) => [l.car.id, l]));
    const rows = cars.map((c) => {
      const l = has.get(c.id);
      return h('tr', { 'data-car': c.id },
        h('td', null, h('b', null, c.name || c.id)),
        h('td', null, l
          ? h('span', null, pill('On', { tone: 'live' }), ' ', h('span', { class: 'faint', title: dateTime(l.made_ms, LOCAL) }, `made ${ago(l.made_ms)}`))
          : h('span', { class: 'faint' }, 'No live link')),
        h('td', { class: 'num' }, h('div', { class: 'row sd-actions ll-actions' }, l
          ? [h('button', { class: 'btn btn--sm', type: 'button', onclick: () => make(c, true) }, icon('reset', 'ico--sm'), 'New link'),
            h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => turnOff(c) }, icon('x', 'ico--sm'), 'Turn off')]
          : h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: () => make(c, false) }, icon('plus', 'ico--sm'), 'Make a live link'))));
    });
    const pinShort = d.pin ? d.pin.replace(/^cert:/, '').slice(0, 16) : null;
    replace(body,
      h('div', { class: 'panel panel-pad sd-panel' },
        kv([
          ['Streams to', d.address ? code(d.address) : h('span', { class: 'warn' }, 'not known: the server\'s certificate or upload port is not known here')],
          ['Certificate', pinShort ? h('span', null, code(`${pinShort}…`), ' ', h('span', { class: 'faint' }, 'pinned in the link')) : h('span', { class: 'faint' }, 'not known')],
        ]),
        rows.length
          ? h('div', { class: 'tbl-scroll' }, h('table', { class: 'tbl ll-table', 'aria-label': 'Live links by car' },
            h('thead', null, h('tr', null, h('th', { scope: 'col' }, 'Car'), h('th', { scope: 'col' }, 'Live link'), h('th', { scope: 'col', class: 'num' }, h('span', { class: 'sr-only' }, 'Actions')))),
            h('tbody', null, rows)))
          : h('p', { class: 'faint' }, 'There are no cars yet.'),
        h('ol', { class: 'ta-step-list' }, STEPS.map(([t, x]) => h('li', null, h('b', null, t), ', ', x))),
        h('p', { class: 'setting-note' }, 'A new certificate for this server needs new links (the old pin no longer matches). The CAN Bridge app sends only the values these keys show, never the car\'s position.')));
  }

  async function make(car, again) {
    const made = await askPassword(ctx, {
      title: again ? `Make a new live link for ${car.name || car.id}?` : `Make a live link for ${car.name || car.id}?`,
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
    if (!await confirmDialog(`${car.name || car.id}'s CAN Bridge stops streaming live; its Stream Deck keys show its Now again (about a minute behind). A new link can be made at any time.`, { title: 'Turn the live link off?', ok: 'Turn off', danger: true })) return;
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
