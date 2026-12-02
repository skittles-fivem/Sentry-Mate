// Settings: Integrations, the Live feed tab (#live-links): a car's CAN Bridge streams the car's values here as each
// CAN frame is seen, for the Stream Deck keys. Each car's Live stream switch (off until an admin turns it on): while it
// is on, the car's CAN Bridge streams with the car's upload token, which it has already, so there is nothing to paste.
//
// Admins only, reading included; an admin of some cars gets their cars only (the server answers only those). Turning a
// stream on asks for the admin's own password again (and the two-step code): askPassword() from
// settings-server-move.js. Turning a stream off is at once. Each car's state is when its newest live frame arrived (the
// server's live view, memory only). What a car streams is kept in memory only, never stored.
//
// API: GET integrations/live-links, PATCH integrations/live-links/{car}.

import { h, replace } from '../shared/dom.js';
import { icon } from '../core/icons.js';
import { pill, note } from '../core/page.js';
import { errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { dateTime, ago } from '../core/fmt.js';
import { askPassword } from './settings-server-move.js';

const BASE = 'integrations/live-links';
const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
/** A newest frame this recent: the car streams now. */
const NOW_MS = 10_000;
const carName = (c) => c.name || c.id;

/** Words for an error of these routes. */
function errorText(e) {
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
    const more = (d.streams || []).map((x) => x.car).filter((c) => !seen.has(c.id) && seen.add(c.id));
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
    replace(headPill, streams.length ? pill(`${streams.length} on`, { tone: 'live', lg: true }) : pill('Off', { lg: true }));
    const onOf = new Map(streams.map((s) => [s.car.id, s]));
    const all = carRows();
    const streamRows = all.map((c) => {
      const s = onOf.get(c.id);
      const last = s?.last_frame_ms ?? null;
      return h('tr', { 'data-car': c.id },
        h('td', null, h('b', null, carName(c))),
        h('td', null, streamSwitch(c, !!s)),
        h('td', { class: 'll-state' }, stateOf(!!s, last)));
    });
    const table = (label, head, rows) => h('div', { class: 'tbl-scroll' }, h('table', { class: 'tbl ll-table', 'aria-label': label },
      h('thead', null, h('tr', null, head.map((x) => h('th', { scope: 'col' }, x)))),
      h('tbody', null, rows)));
    replace(body,
      h('div', { class: 'panel panel-pad sd-panel ll-streams', id: 'll-streams' },
        h('h3', { class: 'si-h3' }, 'Live stream'),
        h('p', { class: 'note' }, 'While a car\'s live stream is enabled, its CAN Bridge streams with the car\'s upload token, which it already has: nothing to paste. Disabled, the server refuses it. A stream running when it is disabled ends at once.'),
        all.length ? table('Live stream by car', ['Car', 'Live stream', 'State'], streamRows) : h('p', { class: 'faint' }, 'There are no cars yet.'),
        h('p', { class: 'setting-note' }, 'The CAN Bridge app sends only the values these keys show, never the car\'s position.')));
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

  return { el, load };
}
