// Values to copy into another app: a Copy button, and a line with its label, the value and the button (a broker's
// address, a key, a pin, a password shown once). Their look is .mb-paste in app.css.

import { h } from '../shared/dom.js';
import { flash } from './flash.js';

/** A Copy button for a value (the clipboard on HTTPS, else the value is selected for Ctrl+C). what: its name, for a
 * screen reader ("Copy Password"). */
export function copyBtn(value, label = 'Copy', what = null) {
  return h('button', {
    class: 'btn btn--sm btn--ghost mb-copy', type: 'button', disabled: !value || undefined, 'aria-label': what ? `${label} ${what}` : null,
    onclick: async (e) => {
      const row = e.currentTarget.closest('.mb-paste-row');
      try { await navigator.clipboard.writeText(value); flash('Copied.'); } catch {
        const c = row?.querySelector('code');
        if (c) { const r = document.createRange(); r.selectNodeContents(c); const s = getSelection(); s.removeAllRanges(); s.addRange(r); }
        flash('This browser did not allow copying; the text is selected: press Ctrl+C.', { kind: 'info' });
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
