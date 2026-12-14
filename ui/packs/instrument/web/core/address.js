// The address of this server to enter on another device (the Sentry USB, the CAN Bridge, a Stream Deck's computer): the
// one this page was opened at when that is proven to reach the server itself, else a question with the likely ones to
// choose from (shared/reach.js). It can always be changed by hand, and what was chosen is kept for every such place
// until the page is loaded again.

import { h, replace } from '../shared/dom.js';
import { rhAddress, rhGuess, rhHint, rhLoopback } from '../shared/reach.js';
import { field } from './form.js';

let chosen = null;          // the host typed or picked here
const ports = new Map();    // host -> { web, upload }: the ports typed or picked with it

const WHY = {
  proxy: () => 'You opened Sentry Mate through a proxy, and other devices may need another address.',
  vpn: () => 'You opened Sentry Mate over a VPN, and other devices may need another address.',
  local: () => 'You opened Sentry Mate on the server itself, at an address no other device can use.',
  unknown: () => 'Sentry Mate can’t tell whether other devices reach it at the address you opened it at.',
  mapped: (g) => `This page’s port is mapped to another one inside the server, so the upload port (${g.inside} inside) probably is too. Enter the outside one: it is in your compose file or your app’s port settings.`,
};
const name = (host) => (host.includes(':') ? `[${host}]` : host);
const show = (a, port) => `${name(a.host)}${a.port === port ? '' : `:${a.port}`}`;

/** What GET /network says, for addressPart: null when it can't be read (then the address is asked for). */
export const readNetwork = (ctx) => ctx.api.get('network', null, { maxAgeMs: 0 }).catch(() => null);

/**
 * The address's part of a page or dialog. network: readNetwork()'s answer; kind: 'web' (the broker, the pages) or
 * 'upload'; inside: the kind's port when the network answer is missing; who: the device, in words; here: also offer this
 * computer itself (a program on it); car: the device is in a car, so it is said where an address stops working;
 * draw(at): the lines with the address, at { host, port } or null while none is chosen.
 */
export function addressPart({ network, kind = 'web', inside = null, who, here = false, car = false, draw }) {
  const guess = rhGuess({ location: globalThis.location, network, kind, inside });
  const opts = { loopback: here };
  const pagePort = Number(globalThis.location.port) || (globalThis.location.protocol === 'http:' ? 80 : 443);
  if (here && guess.how === 'local') {
    const own = rhAddress(globalThis.location.host, 443, opts);
    if (own) guess.choices.unshift({ ...own, why: 'this computer itself' });
  }
  const kept = chosen && { host: chosen, port: ports.get(chosen)?.[kind] || guess.port };
  let at = kept ? (kept.port ? kept : null) : guess.at;
  // (a port that is only assumed is shown with its field, to be checked; the other addresses wait until they are asked for)
  let open = !guess.sure || !!kept;
  const first = kept || guess.at;
  const lines = h('div'), side = h('div', { class: 'addr-side' });
  const f = field({ label: `Address ${who} reaches this server at`, name: `address_${kind}`,
    value: first ? (first.port ? show(first, guess.assumed && !kept ? null : guess.port) : name(first.host)) : '',
    hint: guess.port ? `The server’s IP address or name on your network. Port ${guess.port} unless you add another one.`
      : `The server’s IP address or name on your network, with the port as it is outside, such as 192.0.2.20:${kind === 'upload' ? 10200 : globalThis.location.port || 443}.`,
    attrs: { autocomplete: 'off', spellcheck: 'false', maxlength: '270' } });
  /** The typed text as an address. A pasted address of these pages names the web port, not the upload one: that port is
   * replaced. Any other port that was typed stays. */
  const read = (text) => {
    const url = /^([a-z]+):\/\/([^/?#]*)(.*)$/i.exec(text.trim());
    if (!url) return rhAddress(text, guess.port, opts);
    const dflt = url[1].toLowerCase() === 'https' ? 443 : guess.port;
    if (kind === 'web' || url[3].startsWith('/api/can')) return rhAddress(url[2], dflt, opts);
    const a = rhAddress(url[2], 443, opts);
    const typed = /:\d+$/.test(url[2]);
    if (!a || (typed && ['', '/'].includes(url[3]) && a.port !== pagePort && a.port !== guess.web)) return a;
    return guess.port ? { ...a, port: guess.port } : null;
  };
  const take = (text) => {
    at = read(text);
    if (at) {
      // (this computer itself is of use to a program on it alone: never kept for another device)
      if (!rhLoopback(at.host)) {
        chosen = at.host;
        ports.set(at.host, { ...ports.get(at.host), [kind]: at.port });
      }
    } else if (!text.trim()) chosen = null;
    paint();
  };
  f.input.addEventListener('input', () => take(f.input.value));
  // (what is wrong is said once the typing is done; nothing is drawn again then, as the next press may be on a Copy)
  f.input.addEventListener('change', () => {
    const text = f.input.value.trim();
    f.setError(!text || at ? null : !guess.port && rhAddress(text, 1, opts) ? 'Add the port, as it is outside.' : 'That is not a name or address another device can reach.');
  });
  const pick = (c) => { f.setError(null); f.input.value = show(c, guess.port); take(f.input.value); };
  const likely = guess.choices.length ? h('div', { class: 'addr-choices', role: 'group', 'aria-label': 'Likely addresses' }, guess.choices.map((c) => h('button', {
      class: 'btn btn--sm', type: 'button', onclick: () => pick(c) }, h('span', { class: 'mono' }, show(c, guess.port)), h('span', { class: 'faint' }, c.why)))) : null;
  const more = h('div', { class: 'addr-pick' }, guess.sure ? null : h('p', { class: 'note' }, WHY[guess.how](guess)), likely, f.el);
  // the page proves only the port it was opened at itself, and not through a proxy, which may listen on the same number
  const portProven = (a) => kind === 'web' && a.port === pagePort && !['proxy', 'unknown'].includes(guess.how);
  function paint() {
    replace(lines, draw(at));
    const hint = at && rhHint(at.host, { car });
    replace(side,
      hint ? h('p', { class: 'note' }, hint) : null,
      at && at.port === guess.inside && !portProven(at) ? h('p', { class: 'note' }, `Port ${at.port} is the ${kind} port inside the server, and this page can’t check it from outside. If your compose file, app or router uses another one for it, change it above.`) : null,
      open ? null : h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => { open = true; paint(); f.input.focus(); } }, 'Use another address'));
    more.hidden = !open && !guess.assumed;
    if (likely) likely.hidden = !open;
  }
  paint();
  return h('div', { class: 'addr' }, more, lines, side);
}
