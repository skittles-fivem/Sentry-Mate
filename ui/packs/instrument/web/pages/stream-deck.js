// Settings: Integrations, the Stream Deck section (#stream-deck): a read-only link with its own token that shows
// the live values of the cars an admin picks on Stream Deck keys, and the plugin that reads it. Off until an admin
// makes a link.
//
// Admins only, reading included. Making a link (and a new one) asks for the admin's own password again (and the
// two-step code): askPassword() from settings-server-move.js, sent as confirm_password and code. The link, with its
// token, is shown once in a dialog; the server keeps only the token's SHA-256. Turning it off asks only to be sure.
// The plugin downloads with the browser's own GET. The rules and words shared by every pack are in
// shared/streamdeck.js.
//
// API: GET/POST/DELETE integrations/stream-deck, GET integrations/stream-deck/plugin.

import { h, replace } from '../shared/dom.js';
import { DECK_BASE, DECK_PLUGIN_HREF, DECK_STEPS, deckLink, deckCars, deckBody, deckPinShort, deckCarNames, deckErrorText } from '../shared/streamdeck.js';
import { icon } from '../core/icons.js';
import { kv, tag, pill, note } from '../core/page.js';
import { errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { openDialog, confirmDialog } from '../core/dialog.js';
import { dateTime, ago } from '../core/fmt.js';
import { addressPart, readNetwork } from '../core/address.js';
import { rhUrl } from '../shared/reach.js';
import { askPassword, STAY } from './settings-server-move.js';

const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const code = (t) => h('code', { class: 'si-code' }, t);

/** The Stream Deck section. Returns { el, load() } (load reads and paints; the page awaits it before ready()). */
export function streamDeckSection(ctx, { cars = [] } = {}) {
  const admin = ctx.admin;
  const body = h('div', { class: 'sd-body' });
  const headPill = h('span', { class: 'ta-head-pill' });
  const el = h('section', { class: 'si-section sd', id: 'stream-deck', 'aria-label': 'Stream Deck' },
    h('div', { class: 'si-section-head' }, h('h2', { class: 'si-h2' }, icon('monitor'), 'Stream Deck'), headPill),
    h('p', { class: 'note' }, 'Your cars\' live values on Stream Deck keys: the state, battery, range, charging, temperatures, tyres and more, one value a key. A link of its own reads them, without signing in: it can read only these values of the cars you pick, never a position, a drive, a log or a setting, and only over HTTPS.'),
    body);
  let d = null;

  async function load() {
    if (!admin) {
      replace(headPill, pill('Admins only'));
      replace(body, h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ' Only an admin makes the Stream Deck link and downloads its plugin.')));
      return;
    }
    try {
      d = await ctx.api.get(DECK_BASE);
    } catch (e) {
      if (e?.name === 'AbortError') return;
      replace(headPill, pill('Not read', { tone: 'warm' }));
      replace(body, h('div', { class: 'panel panel-pad' }, h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The Stream Deck link could not be read: ', errorWords(e).text)));
      return;
    }
    if (!ctx.alive()) return;
    paint();
  }

  const download = () => h('a', { class: 'btn btn--sm', href: DECK_PLUGIN_HREF, download: d?.plugin?.file || 'Sentry Mate Stats.streamDeckPlugin' }, icon('download', 'ico--sm'), 'Download the plugin');

  function paint() {
    replace(headPill, d.enabled ? pill('On', { tone: 'live', lg: true }) : pill('Off', { lg: true }));
    const pinShort = deckPinShort(d.pin);
    const facts = d.enabled
      ? kv([
        ['Cars', d.cars.length ? deckCarNames(d.cars) : d.changeable === false ? h('span', { class: 'faint' }, 'none of yours') : h('span', { class: 'warn' }, 'none left: make a new link')],
        d.made_ms != null ? ['Made', h('span', { title: dateTime(d.made_ms, LOCAL) }, ago(d.made_ms), d.made_by ? ` by ${d.made_by}` : '')] : null,
        // (it works on without its maker: an admin decides)
        d.maker_gone ? ['Its maker', h('span', { class: 'warn' }, 'may no longer see these cars: make a new link if your deck uses it, or turn it off')] : null,
        ['Certificate', pinShort ? h('span', null, code(pinShort), ' ', h('span', { class: 'faint' }, 'pinned in the link')) : h('span', { class: 'faint' }, 'not pinned: the computer must trust it')],
      ])
      : h('ol', { class: 'ta-step-list' }, DECK_STEPS.map(([t, x]) => h('li', null, h('b', null, t), '. ', x)));
    // (a link that reads a car this admin does not see is changed only by an admin who sees every car)
    const actions = !d.enabled ? null : d.changeable === false
      ? [download()]
      : [h('button', { class: 'btn btn--sm', type: 'button', onclick: () => make(true) }, icon('reset', 'ico--sm'), 'New link'),
        h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: turnOff }, icon('x', 'ico--sm'), 'Turn off'),
        download()];
    const others = d.enabled && d.changeable === false
      ? h('p', { class: 'setting-note' }, icon('lock', 'ico--sm'), ' Only an admin who sees every car makes a new link or turns this one off.')
      : null;
    const offActions = [h('button', { class: 'btn btn--sm btn--primary', type: 'button', onclick: () => make(false) }, icon('plus', 'ico--sm'), 'Make a link'), download()];
    replace(body,
      h('div', { class: 'panel panel-pad sd-panel' },
        facts,
        !pinShort && d.enabled ? h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The server\'s certificate is not known here, so the link carries no pin: only a computer that already trusts this server\'s certificate can use it.') : null,
        others,
        h('div', { class: 'row sd-actions' }, actions || offActions),
        h('p', { class: 'setting-note' }, `${d.stats.length} stats: ${d.stats.map((s) => s.label).join(', ')}. The plugin ${d.plugin?.version ? `${d.plugin.version} ` : ''}is for Stream Deck 6.4 or newer, on Windows and macOS. A new certificate for this server needs a new link (the old pin no longer matches).`)));
  }

  /** The car ticks of the make dialog: every car, the link's own ticked (all when there is none yet). */
  function carPicker() {
    const current = new Set((d.cars || []).map((c) => c.id));
    const boxes = cars.map((c) => {
      const box = h('input', { type: 'checkbox', value: c.id, checked: current.size ? current.has(c.id) : cars.length === 1 });
      return { id: c.id, box, el: h('label', { class: 'sd-car' }, box, ' ', c.name || c.id) };
    });
    const err = h('p', { class: 'form-error', role: 'alert', hidden: true }, icon('warn', 'ico--sm'), ' Pick at least one car.');
    for (const b of boxes) b.box.addEventListener('change', () => { if (b.box.checked) err.hidden = true; });
    const el2 = h('fieldset', { class: 'sd-cars' }, h('legend', null, 'Cars this link may read'),
      boxes.length ? boxes.map((b) => b.el) : h('p', { class: 'faint' }, 'There are no cars yet.'),
      h('p', { class: 'form-hint' }, 'The link never names any other car, not even its id.'), err);
    return {
      el: el2,
      ticked: () => deckCars(boxes.filter((b) => b.box.checked).map((b) => b.id), cars),
      none: () => { err.hidden = false; boxes[0]?.box.focus(); },
    };
  }

  async function make(again) {
    const picker = carPicker();
    const made = await askPassword(ctx, {
      title: again ? 'Make a new Stream Deck link?' : 'Make a Stream Deck link?',
      submit: again ? 'New link' : 'Make the link',
      intro: h('div', null,
        h('p', { class: 'note' }, again ? 'The link in use now stops working at once: paste the new one into Stream Deck.' : 'The link reads the live values of the cars you pick, without signing in. Keep it like a password.'),
        picker.el),
      run: async (cred) => {
        const ids = picker.ticked();
        if (!ids.length) { picker.none(); return STAY; }
        try { return await ctx.api.post(DECK_BASE, deckBody(ids, cred)); } catch (e) {
          if (e?.name === 'AbortError' || e.code === 'wrong_password' || e.code === 'wrong_two_step' || e.status === 429) throw e;
          flash(deckErrorText(e), { kind: 'error' });
          return null;
        }
      },
    });
    if (!made) return;
    d = made;
    paint();
    await showLink(made);
  }

  async function turnOff() {
    if (!await confirmDialog('Every Stream Deck key using the link stops showing values. A new link can be made at any time.', { title: 'Turn the Stream Deck link off?', ok: 'Turn off', danger: true })) return;
    try { d = await ctx.api.del(DECK_BASE); flash('The Stream Deck link is off.'); } catch (e) {
      if (e?.name === 'AbortError') return;
      flash(deckErrorText(e), { kind: 'error' });
      await load();
      return;
    }
    paint();
  }

  /** The new link, shown once, with Copy and the steps. */
  async function showLink(made) {
    let link = '';
    const input = h('input', { class: 'input mono sd-secret', readonly: true, value: link, 'aria-label': 'The Stream Deck link', onfocus: (e) => e.target.select() });
    const said = h('span', { class: 'faint sd-copied', 'aria-live': 'polite' });
    const box = h('div', { class: 'row sd-secret-row' }, input,
      h('button', { class: 'btn btn--sm', type: 'button', onclick: async () => {
        try { await navigator.clipboard.writeText(link); said.textContent = 'Copied.'; } catch { input.select(); said.textContent = 'It is selected: press Ctrl+C (on a phone, tap Copy) to copy it.'; }
      } }, icon('copy', 'ico--sm'), 'Copy'), said);
    // (shown at once, and the link when the server has said how this page reached it)
    const address = h('div', null, h('p', { class: 'faint' }, 'Looking up the server address…'));
    readNetwork(ctx).then((network) => replace(address, addressPart({ network, who: 'the computer with the Stream Deck', here: true, draw: (at) => {
      link = at ? deckLink(rhUrl('https', at), made) : '';
      input.value = link; said.textContent = '';
      return at ? box : h('p', { class: 'faint' }, 'Choose or enter the address first: the link is made with it.');
    } })));
    await openDialog({
      title: 'The Stream Deck link', wide: true,
      body: [
        h('p', null, h('b', null, 'The link is shown only now:'), ' the server keeps only a check value of its token, so nobody can read it back. If it is lost, make a new link.'),
        h('div', { class: 'sd-linkbox' },
          h('p', { class: 'sd-linklabel' }, 'Link for ', deckCarNames(made.cars), ' ', tag('shown once', 'warm')),
          address,
          made.pin ? h('p', { class: 'form-hint' }, 'The link trusts only Sentry Mate’s own certificate, so it does not work at the address of a proxy that has another one.') : null),
        h('ol', { class: 'ta-step-list' }, DECK_STEPS.map(([t, x]) => h('li', null, h('b', null, t), '. ', x))),
        h('div', { class: 'row' }, download()),
      ],
    });
  }

  return { el, load };
}
