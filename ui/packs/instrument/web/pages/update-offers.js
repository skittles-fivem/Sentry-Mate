// "Updates offered" on the Software page: every update the car was offered and what came of it, newest first, one
// plain line each (GET /cars/{car}/update-offers; words in update-offer-words.js). The inputs only keep whether an
// update waits now, so one that waited and went would leave no trace without it.

import { h, replace } from '../shared/dom.js';
import { icon } from '../core/icons.js';
import { panel } from '../core/page.js';
import { offerWords } from './update-offer-words.js';

const FIRST = 8;

/** The block: { el, ready, reload }. notesLink(version): the link to its release notes, or null (software.js). */
export function updateOffers(ctx, { notesLink = () => null } = {}) {
  const path = `cars/${encodeURIComponent(ctx.car.id)}/update-offers`;
  const slot = h('div', { class: 'sw-offers-body' });
  const el = panel({ title: 'Updates offered', icon: 'clock', cls: 'sw-offers', id: 'updates-offered' }, slot,
    h('p', { class: 'note' }, 'Every update an input said was waiting, whatever period is chosen. An update is gone once that is sure: the time is from when it was last seen waiting to when it was first seen gone. Tesla gives no reason for it.'));
  let all = false, key = null, items = [];

  function paint() {
    const now = ctx.api.now();
    const shown = all ? items : items.slice(0, FIRST);
    replace(slot, items.length ? h('ul', { class: 'sw-offers-list' }, shown.map((o) => {
      const w = offerWords(o, ctx.tz, now), notes = o.state === 'waiting' ? notesLink(o.version) : null;
      return h('li', { dataset: { state: o.state, offer: o.id } }, h('span', null, w.text, notes ? [' ', notes] : null), w.facts.length ? h('span', { class: 'sub' }, w.facts.join(' ')) : null);
    })) : h('p', { class: 'note' }, 'None yet. One shows here as soon as the Tesla API, TeslaFi or your local TeslaMate says that an update waits.'),
    items.length > shown.length ? h('button', { class: 'btn btn--ghost btn--sm', type: 'button', onclick: () => { all = true; paint(); } }, `Show all ${items.length}`) : null);
  }

  async function reload() {
    let got;
    try { got = await ctx.api.get(path); } catch (e) {
      if (e?.name === 'AbortError' || !ctx.alive()) return;
      if (key == null) replace(slot, h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The updates offered could not be read. Reload the page to try again.'));
      return;
    }
    if (!ctx.alive()) return;
    const k = JSON.stringify(got.items || []);
    if (k === key) return;
    key = k;
    items = got.items || [];
    paint();
  }

  return { el, ready: reload(), reload };
}
