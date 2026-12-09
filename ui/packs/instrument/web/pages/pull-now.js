// "Pull now" for an input's own page: buttons that ask the server to read the input now, with the progress and the
// outcome inline (no dialog, nothing to confirm: a pull only reads). Used by the Tesla account (with "Wake and read"),
// the TeslaFi account, the local TeslaMate and the Wall Connector sections.
//
// The server answers `{ state, at_ms, data_ms, until_ms, car_state, code, message, repeated, pending }`
// (docs/ui-api.md: the `.../pull` routes). A pull that takes longer than the server waits answers `pending: true`;
// the same request again joins it, so the block asks again a few times before it says it is still under way. A pull
// within 15 s of the last gives that one's outcome again (`repeated`), so pressing twice costs nothing.
//
// API: POST integrations/tesla/accounts/{id}/pull, POST integrations/teslafi/accounts/{id}/pull,
// POST integrations/teslamate/pull, POST integrations/wall-connectors/{id}/pull.

import { h, replace } from '../shared/dom.js';
import { icon } from '../core/icons.js';
import { errorWords } from '../core/states.js';
import { ago, time } from '../core/fmt.js';

// how many times a pending pull is asked again (each waits up to 25 s on the server)
const MAX_JOINS = 4;

const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';

const NOT_READING = 'It is not read now: it is paused, or it is not set up to be read. Nothing was asked.';

/** The outcome in words: [tone, text]. `what` names the thing read ("the car", "TeslaFi", ...). */
export function pullWords(o, { what = 'it', fresh = null } = {}) {
  const again = o.repeated ? ' (the outcome of a pull a moment ago: nothing was asked again)' : '';
  const until = o.until_ms ? ` Next try at ${time(o.until_ms, LOCAL)}.` : '';
  switch (o.state) {
    case 'read': {
      const data = o.data_ms ? ` Its data is from ${ago(o.data_ms)}.` : '';
      return ['ok', `Read ${what} just now.${data}${fresh ? ` ${fresh(o)}` : ''}${again}`];
    }
    case 'asleep':
      return ['info', `${o.message || 'The car is asleep or offline: it was not woken.'} Use Wake and read to wake it first.${again}`];
    case 'waking':
      return ['info', `${o.message || 'The wake-up was sent, but the car is not online yet.'}${again}`];
    case 'rate_limited':
      return ['warn', `${o.message || 'The service is limiting requests: nothing was asked.'}${until}${again}`];
    case 'busy':
      return ['warn', `${o.message || 'Another read is under way: try again in a moment.'}${until}${again}`];
    default:
      return ['warn', `${o.message || `Could not read ${what} now.`}${again}`];
  }
}

/**
 * A row of pull buttons and the line that says how it went. `buttons`: [{ label, icon, body, busy, title }] (body the
 * JSON sent); `path` the route (relative to the API, as ctx.api takes it); `what`, `fresh` for pullWords();
 * `note` a line under the buttons (what the pull does and does not do). Returns the element.
 */
export function pullBlock(ctx, { path, buttons, what, fresh = null, note = null }) {
  const out = h('p', { class: 'setting-note pull-out', role: 'status', 'aria-live': 'polite', hidden: true });
  const btns = buttons.map((b) => h('button', { class: 'btn btn--sm', type: 'button', title: b.title || null }, icon(b.icon || 'pulse', 'ico--sm'), b.label));
  const say = (tone, text) => {
    out.hidden = false;
    out.classList.toggle('warn', tone === 'warn');
    replace(out, icon(tone === 'ok' ? 'check' : tone === 'warn' ? 'warn' : 'info', 'ico--sm'), ' ', text);
  };
  btns.forEach((btn, i) => btn.addEventListener('click', async () => {
    const b = buttons[i];
    btns.forEach((x) => { x.disabled = true; });
    say('info', b.busy || 'Reading…');
    try {
      let o = await ctx.api.post(path, b.body || {});
      for (let n = 0; o?.pending && n < MAX_JOINS && ctx.alive(); n++) {
        say('info', `${b.busy || 'Reading…'} Still under way.`);
        o = await ctx.api.post(path, b.body || {});
      }
      if (!ctx.alive()) return;
      if (o?.pending) say('info', 'Still under way: the server goes on with it. Press again later to see how it went.');
      else say(...pullWords(o || {}, { what, fresh }));
    } catch (e) {
      if (e?.name === 'AbortError' || !ctx.alive()) return;
      say('warn', e?.code === 'not_reading' ? NOT_READING : errorWords(e).text);
    } finally {
      btns.forEach((x) => { x.disabled = false; });
    }
  }));
  return h('div', { class: 'pull-now' },
    h('div', { class: 'row cd-actions' }, btns),
    note ? h('p', { class: 'setting-note' }, icon('info', 'ico--sm'), ' ', note) : null,
    out);
}
