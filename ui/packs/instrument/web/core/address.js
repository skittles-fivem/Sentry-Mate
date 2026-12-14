// The address of this server to enter on another device (the Sentry USB, the CAN Bridge): the one this page was opened
// at when that is proven to reach the server itself, else a question with the likely ones to choose from
// (shared/reach.js). It can always be changed by hand, and what was chosen is kept for every such place until the page
// is loaded again.

import { h, replace } from '../shared/dom.js';
import { rhAddress, rhGuess, rhHint } from '../shared/reach.js';
import { field } from './form.js';

let chosen = null;   // { host, ports: { web, upload } }: what was typed or picked here

const WHY = {
  proxy: 'You opened Sentry Mate through a proxy, and other devices may need another address.',
  vpn: 'You opened Sentry Mate over a VPN, and other devices may need another address.',
  local: 'You opened Sentry Mate on the server itself, at an address no other device can use.',
  unknown: 'Sentry Mate can’t tell whether other devices reach it at the address you opened it at.',
};
const show = (a, port) => `${a.host.includes(':') ? `[${a.host}]` : a.host}${a.port === port ? '' : `:${a.port}`}`;

/**
 * What GET /network says, for addressPart: null when it can't be read (then the address is asked for).
 */
export const readNetwork = (ctx) => ctx.api.get('network', null, { maxAgeMs: 0 }).catch(() => null);

/**
 * The address's part of a page or dialog. network: readNetwork()'s answer; kind: 'web' (the broker) or 'upload'; who:
 * the device, in words; draw(at): the lines with the address, at { host, port } or null while none is chosen.
 */
export function addressPart({ network, kind = 'web', who, draw }) {
  const guess = rhGuess({ location: globalThis.location, network, kind });
  const kept = chosen && { host: chosen.host, port: chosen.ports[kind] || guess.port };
  let at = kept || guess.at, open = !guess.sure || !!kept;
  const lines = h('div'), side = h('div', { class: 'addr-side' });
  const f = field({ label: `Address ${who} reaches this server at`, name: `address_${kind}`, value: at ? show(at, guess.port) : '',
    hint: `The server’s IP address or name on your network. Port ${guess.port} unless you add another one.`,
    attrs: { autocomplete: 'off', spellcheck: 'false', maxlength: '270' } });
  const take = (text) => {
    at = rhAddress(text, guess.port);
    chosen = at ? { host: at.host, ports: { ...(chosen?.host === at.host ? chosen.ports : {}), [kind]: at.port === guess.port ? null : at.port } } : null;
    f.setError(text.trim() && !at ? 'That is not a name or address another device can reach.' : null);
    paint();
  };
  f.input.addEventListener('input', () => take(f.input.value));
  const pick = (c) => { f.input.value = show(c, guess.port); take(f.input.value); };
  const more = h('div', { class: 'addr-pick' },
    guess.sure ? null : h('p', { class: 'note' }, WHY[guess.how]),
    guess.choices.length ? h('div', { class: 'addr-choices', role: 'group', 'aria-label': 'Likely addresses' }, guess.choices.map((c) => h('button', {
      class: 'btn btn--sm', type: 'button', onclick: () => pick(c) }, h('span', { class: 'mono' }, show(c, guess.port)), h('span', { class: 'faint' }, c.why)))) : null,
    f.el);
  function paint() {
    replace(lines, draw(at));
    const hint = at && rhHint(at.host);
    replace(side,
      hint ? h('p', { class: 'note' }, hint) : null,
      guess.mapped && at ? h('p', { class: 'note' }, `This page’s port is mapped to another one inside the server. If port ${guess.port} is mapped too, enter the outside port here.`) : null,
      open ? null : h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => { open = true; paint(); f.input.focus(); } }, 'Use another address'));
    more.hidden = !open;
  }
  paint();
  return h('div', { class: 'addr' }, more, lines, side);
}
