// Values to copy into another app: a Copy button, and a line with its label, the value and the button (a broker's
// address, a key, a pin, a password shown once). Their look is .mb-paste in app.css.

import { h } from '../shared/dom.js';
import { flash } from './flash.js';

/** Selects a value where the page shows it near `btn` (a text or a field): whether it was found. */
function selectNear(btn, value) {
  let box = btn.parentElement;
  for (let up = 0; box && up < 3; up++, box = box.parentElement) {
    const code = [...box.querySelectorAll('code')].find((c) => c.textContent === value);
    if (code) {
      const r = document.createRange();
      r.selectNodeContents(code);
      const s = getSelection();
      s.removeAllRanges();
      s.addRange(r);
      return true;
    }
    const field = [...box.querySelectorAll('input')].find((i) => i.value === value);
    if (field) { field.focus(); field.select(); return true; }
  }
  return false;
}

/** A Copy button for a value (the clipboard on HTTPS, else the value is selected for Ctrl+C, or said when it is shown
 * nowhere near). what: its name, for a screen reader ("Copy Password"). */
export function copyBtn(value, label = 'Copy', what = null) {
  return h('button', {
    class: 'btn btn--sm btn--ghost mb-copy', type: 'button', disabled: !value || undefined, 'aria-label': what ? `${label} ${what}` : null,
    onclick: async (e) => {
      const btn = e.currentTarget;
      try { await navigator.clipboard.writeText(value); flash('Copied.'); } catch {
        flash(selectNear(btn, String(value)) ? 'This browser did not allow copying; the text is selected: press Ctrl+C.'
          : `This browser did not allow copying. The text is: ${value}`, { kind: 'info' });
      }
    },
  }, label);
}

/** One line to paste: its label, the value, Copy, and a hint under them. */
export const pasteRow = (label, value, hint = null) => h('div', { class: 'mb-paste-row' },
  h('span', { class: 'mb-paste-label' }, label),
  value != null ? h('code', { class: 'mb-paste-value' }, String(value)) : h('span', { class: 'faint' }, 'not known yet'),
  value != null ? copyBtn(String(value), 'Copy', label) : null,
  hint ? h('span', { class: 'mb-paste-hint faint' }, hint) : null);
