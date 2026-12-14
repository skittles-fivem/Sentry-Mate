// Settings: Car control, one car's pairing with the Sentry USB in it (docs/ui-api.md, "Car control: Pairing a Sentry
// USB"). The owner carries two keys between the two by hand and compares their fingerprints; nothing that pairs them
// goes over the broker.
//
//   1. "Pair Sentry USB" asks for the car's VIN (the first time; only its hash is kept) and the password, and gives what
//      the Sentry USB needs, each value with Copy: the broker's address, the pin, the user name and the password (shown
//      this once), the car and Sentry Mate's key. The certificate may name no address the Sentry USB can reach: then
//      the page asks for a host name and makes the address with it.
//   2. The Sentry USB shows the fingerprint of Sentry Mate's key: it must be the one here.
//   3. "Enter its key" takes the Sentry USB's key, shows its fingerprint to compare, and pins it (with the user name of
//      the pairing on this page and the fingerprint that was compared).
//   4. The Sentry USB's own switches, which pairing leaves off, are turned on there.
// Then: Replace its key, New broker password, Pair again, Unpair (the password alone). While a car is being paired again
// the pairing it has keeps working, and "Cancel the new pairing" leaves it as it is.
//
// API: GET/POST/PUT/DELETE cars/{car}/control/pairing, POST .../pairing/key, POST .../pairing/password.

import { h, replace } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { ccCarPath, ccBrokerUrl, CC_KILL, CC_PI } from '../shared/carcontrol.js';
import { failText } from '../shared/carcommands.js';
import { mbHereHost, mbAtHere } from '../shared/mqttbroker.js';
import { icon } from '../core/icons.js';
import { note, kv } from '../core/page.js';
import { field } from '../core/form.js';
import { openDialog } from '../core/dialog.js';
import { pasteRow } from '../core/copy.js';
import { flash } from '../core/flash.js';
import { dateTime, tzName } from '../core/fmt.js';
import { STAY } from './settings-server-move.js';
import { askControl, ccWords } from './car-control-access.js';

const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const at = (ms) => `${dateTime(ms, LOCAL)} ${tzName(LOCAL)}`;
/** A fingerprint in its groups of four, big enough to read out; it never breaks inside a group. */
const print = (fp) => h('code', { class: 'mono cc-print' }, String(fp).split('-').map((g, i, all) => [h('span', null, g + (i < all.length - 1 ? '-' : '')), h('wbr')]));
const alertBox = (tone, ...children) => h('div', { class: ['cc-alert', tone === 'bad' && 'cc-alert--bad'], role: tone === 'bad' ? 'alert' : null }, icon('warn'), h('div', null, children));
const btn = (label, run, { kind = '', ic = null } = {}) => h('button', { class: ['btn', 'btn--sm', kind && `btn--${kind}`], type: 'button', onclick: run }, ic ? icon(ic, 'ico--sm') : null, label);

/**
 * pairingPart(ctx, { car, name, keep, webPort(), piOn(), onChange() }) -> { el, load(), refresh(), repaint() }. keep: this car's things of
 * this visit ({ password, user, host, open }), kept by the page while another car is shown and never stored. webPort():
 * the server's web port, for a typed host name. piOn(): whether the Sentry USB's own switch for commands is on (null: it
 * has not said). onChange(): the pairing is another one now. repaint(): piOn() gives something else now.
 */
export function pairingPart(ctx, { car, name, keep, webPort, piOn, onChange }) {
  const el = h('div', { class: 'cc-pairing' });
  const path = ccCarPath(car);
  let p = null;

  async function load() {
    try { p = await ctx.api.get(path, null, { maxAgeMs: 0 }); } catch (e) {
      if (e?.name === 'AbortError') return;
      replace(el, h('p', { class: 'warn cc-line' }, icon('warn', 'ico--sm'), `The pairing could not be read: ${ccWords(e)}`), h('div', { class: 'cc-acts' }, btn('Try again', load)));
      return;
    }
    if (ctx.alive()) paint();
  }
  /** Read again; drawn only when something changed, and never under an open dialog. */
  async function refresh() {
    const busy = () => !p || !!document.querySelector('dialog[open]');
    if (busy()) return;
    let now;
    try { now = await ctx.api.get(path, null, { maxAgeMs: 0 }); } catch { return; }
    if (!ctx.alive() || busy() || JSON.stringify(now) === JSON.stringify(p)) return;
    const was = p.state;
    p = now;
    paint();
    if (p.state !== was) onChange();
  }
  /** After a change: what went wrong is said, and the page shows what there is now. */
  async function done(r, words = null) {
    if (!r) return false;
    if (r.failed) flash(ccWords(r.failed), { kind: 'error' }); else if (words) flash(words);
    await load();
    if (ctx.alive()) onChange();
    return !r.failed;
  }
  const forget = (r) => { if (r && !r.failed) { keep.password = null; keep.user = null; } };

  async function start(again) {
    // typed again while the car is not paired: one mistyped before shows only once the Sentry USB's car check differs
    const known = !!p.vin_h && !p.started, optional = !!p.pi;
    const vin = field({ label: 'VIN', name: 'vin', required: !optional, hint: `All 17 characters (on the car’s screen: Controls > Software). Only a short hash of it is kept.${optional ? ' Empty: the one from before.' : ''}`, attrs: { autocomplete: 'off', spellcheck: 'false', maxlength: '17' } });
    const r = await askControl(ctx, {
      title: again ? `Pair ${name} again?` : `Pair the Sentry USB in ${name}`, submit: 'Start pairing', extra: known ? [] : [vin],
      intro: h('p', null, p.pi && p.state !== 'needs_repair' ? 'You get a new user name and password for the Sentry USB. The pairing there is now works until you save the new one on the Sentry USB. That turns its switches off and removes its car codes: turn them on and add the people again afterwards.'
        : 'You get what the Sentry USB needs to connect. Keep its own page open beside this one. Pairing turns nothing on.'),
      fail: (e) => { if (known || !e.fields?.vin) return false; vin.setError(e.fields.vin); vin.input.focus(); return true; },
      run: (cred, v) => ctx.api.post(path, { ...(!known && v.vin.trim() ? { vin: v.vin.trim() } : {}), ...cred }),
    });
    if (r && !r.failed) { keep.password = r.password; keep.user = r.started?.login?.username; }
    await done(r);
  }

  async function pin(swap) {
    const login = (swap ? p.login : p.started?.login)?.username;
    let seen = null; // { text, fingerprint }: the key that was read last
    let timer = null, asked = 0;
    const key = field({ label: 'The Sentry USB’s key', name: 'pi_key', type: 'textarea', required: true, hint: 'It starts with spk1: and is on the Sentry USB’s pairing page.', attrs: { rows: '2', autocomplete: 'off', spellcheck: 'false' } });
    key.input.classList.add('mono', 'cc-key');
    const tick = h('input', { type: 'checkbox', name: 'compared', disabled: true, onchange: () => tickError(null) });
    const tickErr = h('p', { class: 'form-error', role: 'alert', hidden: true });
    const tickError = (t) => { tickErr.hidden = !t; if (t) replace(tickErr, icon('warn'), t); };
    const out = h('div', { class: 'cc-compare', 'aria-live': 'polite' });
    const show = () => {
      tick.checked = false; tick.disabled = !seen; tickError(null);
      replace(out, h('p', { class: 'form-label' }, 'Its fingerprint'), seen ? print(seen.fingerprint) : h('p', { class: 'note' }, 'Shown here once the key is in.'));
    };
    const readKey = async () => {
      clearTimeout(timer);
      const text = key.input.value.trim(), my = ++asked;
      if (!text) return;
      let now = null;
      try { now = { text, fingerprint: (await ctx.api.post(`${path}/key`, { pi_key: text })).fingerprint }; } catch (e) { if (my === asked) key.setError(ccWords(e)); }
      if (my !== asked) return;
      seen = now;
      if (seen) key.setError(null);
      show();
    };
    key.input.addEventListener('input', () => { asked++; seen = null; show(); clearTimeout(timer); timer = setTimeout(readKey, 300); });
    show();
    const compare = { name: 'compared', input: tick, value: () => tick.checked, setError: tickError,
      el: h('div', { class: 'form-row' }, out, h('label', { class: 'check' }, tick, h('span', null, 'This matches the fingerprint the Sentry USB shows')), tickErr) };
    const r = await askControl(ctx, {
      title: swap ? `Replace the key of the Sentry USB in ${name}` : `The key of the Sentry USB in ${name}`, submit: swap ? 'Replace its key' : 'Finish pairing', extra: [key, compare],
      intro: swap ? 'For a Sentry USB that made itself a new key (New Pi key on its page). The old key stops working now.' : 'Copy the key from the Sentry USB, then compare the two fingerprints.',
      fail: (e) => {
        if (e.fields?.pi_key) { key.setError(e.fields.pi_key); return true; }
        if (e.fields?.fingerprint || e.fields?.fingerprint_matches) { seen = null; show(); readKey().then(() => tickError('Compare the two fingerprints again, then tick this.')); return true; }
        return false;
      },
      run: async (cred) => {
        if (seen?.text !== key.input.value.trim()) { await readKey(); if (!seen) return STAY; }
        if (!tick.checked) { tickError('Compare the two fingerprints, then tick this.'); tick.focus(); return STAY; }
        return ctx.api.put(path, { pi_key: seen.text, fingerprint: seen.fingerprint, fingerprint_matches: true, login, ...(swap ? { replace: true } : {}), ...cred });
      },
    });
    clearTimeout(timer);
    if (!swap) forget(r);
    await done(r, swap ? 'The Sentry USB’s key is replaced.' : `${name} is paired. Now turn the switches on at the Sentry USB (below).`);
  }

  async function newPassword() {
    const r = await askControl(ctx, {
      title: 'New broker password?', submit: 'New password',
      intro: 'The Sentry USB is disconnected now, until you type the new password on it. The keys stay as they are.',
      run: (cred) => ctx.api.post(`${path}/password`, cred),
    });
    if (!await done(r)) return;
    await openDialog({
      title: 'The new broker password', body: h('div', { class: 'cc-access' },
        h('p', { class: 'note cc-line' }, icon('lock', 'ico--sm'), 'Shown this once. Type it on the Sentry USB now: ', CC_PI.link, '.'),
        h('div', { class: 'mb-paste' }, pasteRow('User name', r.username), pasteRow('Password', r.password))),
      actions: [{ label: 'Done', kind: 'primary', value: true }],
    });
  }

  async function unpair() {
    const r = await askControl(ctx, {
      title: `Unpair ${name}?`, submit: 'Unpair', danger: true, less: true,
      intro: h('div', { class: 'cc-access' }, h('p', null, 'The Sentry USB is disconnected now and no command can reach the car. To use car control again, pair it again: its control then starts off.'), h('p', { class: 'note' }, 'It keeps its Bluetooth key in the car. ', CC_KILL)),
      run: (cred) => ctx.api.send('DELETE', path, { confirm_password: cred.confirm_password }),
    });
    forget(r);
    await done(r, `${name} is unpaired.`);
  }
  async function cancel() {
    const r = await askControl(ctx, {
      title: p.pi ? 'Cancel the new pairing?' : 'Cancel this pairing?', submit: 'Cancel the pairing', danger: true, less: true,
      intro: `The user name and password that were made for it are removed.${p.pi ? ' The pairing this car has stays as it is. If you saved the new one on the Sentry USB already, finish it instead: the Sentry USB has dropped the old one.' : ''}`,
      run: (cred) => ctx.api.send('DELETE', path, { started: true, confirm_password: cred.confirm_password }),
    });
    forget(r);
    await done(r, p?.pi ? 'The new pairing was cancelled. The car keeps the one it has.' : 'The pairing was cancelled.');
  }

  /* ---------- drawing */
  // the broker's address, at the host this page was opened at (what reaches the server now: the server's own is its
  // certificate's first name, which can be an old address), or made with a host name typed here
  function brokerRow() {
    const here = ccBrokerUrl(mbHereHost(globalThis.location?.hostname), webPort());
    const url = mbAtHere(p.broker.url, globalThis.location?.hostname) || here;
    if (url) return pasteRow('Broker', url, here ? 'The address you opened Sentry Mate at. The Sentry USB must reach it too.' : null);
    if (keep.host === undefined) keep.host = mbHereHost(globalThis.location?.hostname) || '';
    const f = field({ label: 'Host name of this server', name: 'broker_host', value: keep.host, hint: 'This server’s certificate names no address another machine can reach. Type the name or address the Sentry USB reaches this server at (with :port, if it is another port).', attrs: { autocomplete: 'off', spellcheck: 'false', placeholder: 'sentry-mate.example' } });
    const line = h('div');
    const draw = () => {
      const url = ccBrokerUrl(keep.host, webPort());
      replace(line, pasteRow('Broker', url));
      f.setError(keep.host && !url ? 'That is not a name or address another machine can reach.' : null);
    };
    f.input.addEventListener('input', () => { keep.host = f.input.value.trim(); draw(); });
    draw();
    return h('div', { class: 'cc-host' }, f.el, line);
  }
  // what the Sentry USB is given. password: what to show in its place, or nothing
  const values = (login, password = null) => h('div', { class: 'mb-paste' }, brokerRow(),
    pasteRow('Certificate pin', p.broker.tls_pin, 'Needed unless this server has a publicly trusted certificate. It is not the SHA-256 the CAN Bridge uses.'),
    pasteRow('User name', login?.username ?? null), password,
    pasteRow('Car', p.car), p.sentry_mate ? pasteRow('Sentry Mate’s key', p.sentry_mate.key) : null);

  function steps() {
    const s = p.started;
    const password = keep.password && keep.user === s.login?.username
      ? pasteRow('Password', keep.password, 'Shown this once: it is gone when you leave this page.')
      : h('div', { class: 'mb-paste-row' }, h('span', { class: 'mb-paste-label' }, 'Password'), h('span', { class: 'cc-lost' }, 'It was shown once. Start again for a new one.'));
    const step = (title, text, ...rest) => h('li', null, h('h3', null, title), h('p', { class: 'note' }, text), rest);
    return [
      h('ol', { class: 'cc-steps' },
        step('Enter these on the Sentry USB', `On its own page, at home or on its own Wi-Fi: ${CC_PI.pairing}. If it was paired before, press “Pair again” there, and tick “Replace the Sentry Mate this Pi trusts”.`, values(s.login, password)),
        step('Compare the fingerprint', 'The Sentry USB shows the fingerprint of Sentry Mate’s key. It must be this one, and the car check it shows must match too. If the fingerprint differs, paste the key again. If the car check differs, the VIN was mistyped: start again and type it again.',
          p.sentry_mate ? print(p.sentry_mate.fingerprint) : null, p.vin_h ? h('p', { class: 'cc-vin' }, 'Car check: ', h('code', { class: 'mono' }, p.vin_h)) : null),
        step('Enter its key here', 'Once you save there, the Sentry USB shows a key of its own.', h('div', { class: 'cc-acts' }, btn('Enter its key', () => pin(false), { kind: 'primary' }))),
        step('Turn its switches on', CC_PI.control)),
      h('p', { class: 'note cc-line' }, icon('clock', 'ico--sm'), p.pi ? `Finish by ${at(s.expires_ms)}. After that the new pairing is removed by itself.` : `Finish by ${at(s.expires_ms)}. After that it is removed and you start again.`),
      h('div', { class: 'cc-acts' }, btn('Start again', () => start(true), { ic: 'reset' }), btn(p.pi ? 'Cancel the new pairing' : 'Cancel this pairing', cancel, { kind: 'ghost' }), p.pi ? btn('Unpair', unpair, { ic: 'x', kind: 'danger' }) : null)];
  }

  function paint() {
    const paired = !!p.pi, repair = p.state === 'needs_repair', noLogin = paired && !repair && !p.login;
    const alerts = [];
    if (!p.broker.enabled && (paired || p.started)) alerts.push(alertBox('warn', h('p', null, 'The built-in MQTT broker is off: the Sentry USB can’t connect until it is on.'), brokerLink()));
    if (repair) alerts.push(alertBox('warn', h('p', null, 'This server has no command key for this car (restored or moved). Pair again, here and on the Sentry USB; until then commands are off.')));
    if (p.state === 'pi_key_mismatch') alerts.push(alertBox('bad', h('p', null, 'The Sentry USB that connects signs with another key than the one you entered, so it gets no commands. If it made itself a new key, press Replace its key and enter the new one. If not, something else may be using its login: unpair it and look at the audit log.')));
    if (noLogin) alerts.push(alertBox('warn', h('p', null, 'The Sentry USB’s login went when the built-in MQTT broker was removed. Pair again.')));
    if (!paired && !p.started) {
      replace(el,
        h('p', null, 'The Sentry USB in the car sends the commands over Bluetooth. To pair it, you carry a key each way and compare two fingerprints, with its own page open beside this one.'),
        p.broker.enabled ? h('div', { class: 'cc-acts' }, h('button', { class: 'btn btn--primary', type: 'button', onclick: () => start(false) }, icon('lock'), 'Pair Sentry USB'))
          : alertBox('warn', h('p', null, 'The Sentry USB connects to the built-in MQTT broker. Turn it on first.'), brokerLink()));
      return;
    }
    const again = btn('Pair again', () => start(true), { ic: 'reset', kind: repair || noLogin ? 'primary' : '' });
    replace(el, alerts,
      paired ? [
        kv([
          ['Sentry USB', repair || noLogin ? 'Can’t connect' : p.login.connected ? h('span', { class: 'ok' }, 'Connected') : 'Not connected now'],
          p.state === 'verified' && p.verified_ms ? ['Verified', at(p.verified_ms)] : ['Key entered', at(p.pi.pinned_ms)],
        ]),
        h('div', { class: 'cc-prints' },
          p.sentry_mate ? h('div', null, h('p', { class: 'form-label' }, 'Sentry Mate’s fingerprint'), print(p.sentry_mate.fingerprint)) : null,
          h('div', null, h('p', { class: 'form-label' }, 'The Sentry USB’s fingerprint'), print(p.pi.fingerprint))),
        p.started || repair || noLogin ? null : [
          p.ping_refused ? alertBox('warn', h('p', null, `The Sentry USB answered, but refused the check of its key: ${failText({ code: p.ping_refused })} It is asked again by itself.`)) : p.state === 'pinned' ? note(p.login.connected ? 'It is connected. Its key is being checked: this takes a few seconds.' : 'Its key is checked by itself as soon as it connects. It needs power from the car and internet (a phone hotspot or its own connection).') : null,
          piOn() ? null : note(CC_PI.control)],
        p.started ? h('h3', { class: 'cc-sub' }, 'The new pairing') : [
          repair || noLogin ? null : h('details', { class: 'cc-more', open: !!keep.open, ontoggle: (e) => { keep.open = e.currentTarget.open; } }, h('summary', null, 'What the Sentry USB has from here'),
            note('When this server’s address or certificate changes, enter the new broker address or pin on the Sentry USB: ', CC_PI.link, '.'), values(p.login)),
          h('div', { class: 'cc-acts' }, again, repair || noLogin ? null : [btn('Replace its key', () => pin(true)), btn('New broker password', newPassword)], btn('Unpair', unpair, { ic: 'x', kind: 'danger' }))],
      ] : null,
      p.started ? steps() : null);
  }
  const brokerLink = () => h('a', { class: 'btn btn--sm', href: buildUrl('settings-integrations', { query: { add: 'mqtt_broker' } }) }, 'Open the broker’s settings');

  return { el, load, refresh, repaint: () => { if (p && !document.querySelector('dialog[open]')) paint(); } };
}
