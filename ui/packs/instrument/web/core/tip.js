// Toggletips: a short explanation behind a small "i" button, for text that would otherwise be only a hover title
// (which a keyboard or a finger never reaches). The button is focusable and says what it explains; Enter, Space or a
// tap shows the text under it, Escape or another press hides it. The text is also the button's hover title. On a
// phone the text shows inline and the button is not drawn (app.css: .tip).
//
//   tip(text, about)   text: words or an element; about: what it explains, for the button's name ("About Rebuild automatically")

import { h } from '../shared/dom.js';
import { icon } from './icons.js';

let n = 0;

export function tip(text, about = 'this') {
  const id = `tip-${++n}`;
  const body = h('span', { class: 'tip-text', id, role: 'note' }, text);
  const words = typeof text === 'string' ? text : text?.textContent || '';
  const btn = h('button', { class: 'tip-btn', type: 'button', title: words, 'aria-label': `About ${about}`, 'aria-expanded': 'false', 'aria-controls': id }, icon('info', 'ico--sm'));
  const el = h('span', { class: 'tip' }, btn, body);
  const set = (open) => { el.classList.toggle('is-open', open); btn.setAttribute('aria-expanded', String(open)); };
  btn.addEventListener('click', (e) => { e.preventDefault(); e.stopPropagation(); set(!el.classList.contains('is-open')); });
  btn.addEventListener('keydown', (e) => { if (e.key === 'Escape' && el.classList.contains('is-open')) { e.stopPropagation(); set(false); } });
  return el;
}
