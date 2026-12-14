// Settings: Car control, one car's pairing with the Sentry USB in it (docs/ui-api.md, "Car control: Pairing a Sentry
// USB"). The owner carries two keys between the two by hand and compares their fingerprints; nothing that pairs them
// goes over the broker.
//
//   1. "Pair Sentry USB" asks for the car's VIN (the first time; only its hash is kept) and the password, and gives what
//      the Sentry USB needs, each value with Copy: the broker's address, the pin, the user name and the password (shown
//      this once), the car and Sentry Mate's key. The address is the one this page was opened at when that is proven to
//      reach the server itself, else it is asked for (core/address.js).
//   2. The Sentry USB shows the fingerprint of Sentry Mate's key: it must be the one here.
//   3. "Enter its key" takes the Sentry USB's key, shows its fingerprint to compare, and pins it (with the user name of
//      the pairing on this page and the fingerprint that was compared).
//   4. The Sentry USB's own switches, which pairing leaves off, are turned on there; then control, on this page.
// Before the first step: what the Sentry USB must have ready, and the built-in MQTT broker, which is turned on from here.
// Then: Replace its key, New broker password, Pair again, Unpair (the password alone). While a car is being paired again
// the pairing it has keeps working, and "Cancel the new pairing" leaves it as it is.
//
// A password that is shown once is kept in this window's memory alone (never stored) until it was used: the steps wait
// while another car or page is looked at, and the browser asks before the window is closed or loaded again.
//
// API: GET/POST/PUT/DELETE cars/{car}/control/pairing, POST .../pairing/key, POST .../pairing/password; GET/PUT
// integrations/mqtt-broker (an admin who sees every car).

import * as api from '../shared/api.js';
import { h, replace } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { ccCarPath, ccErrorText, CC_KILL, CC_PI } from '../shared/carcontrol.js';
import { failText } from '../shared/carcommands.js';
import { rhUrl } from '../shared/reach.js';
import { icon } from '../core/icons.js';
import { note, kv } from '../core/page.js';
import { field } from '../core/form.js';

import { pasteRow } from '../core/copy.js';
import { addressPart } from '../core/address.js';
import { flash } from '../core/flash.js';
import { dateTime, tzName } from '../core/fmt.js';
import { onSession } from '../core/session.js';
import { MB_BASE, mbErrorText } from '../shared/mqttbroker.js';
import { STAY } from './settings-server-move.js';
import { askControl, ccWords } from './car-control-access.js';

/** A paired Sentry USB that has not connected for this long is helped along. */
const SLOW_MS = 60_000;

// the passwords shown once and not used yet, by car: { by: the account, password, user, until, renewed }
const secrets = new Map();
window.addEventListener('beforeunload', (e) => { if ([...secrets.values()].some((s) => !(s.until <= api.now()))) { e.preventDefault(); e.returnValue = ''; } });
onSession((s) => { if (!s.signedIn) secrets.clear(); });

/** A fingerprint in its groups of four, big enough to read out; it never breaks inside a group. */
const print = (fp) => h('code', { class: 'mono cc-print' }, String(fp).split('-').map((g, i, all) => [h('span', null, g + (i < all.length - 1 ? '-' : '')), h('wbr')]));
const alertBox = (tone, ...children) => h('div', { class: ['cc-alert', tone === 'bad' && 'cc-alert--bad'], role: tone === 'bad' ? 'alert' : null }, icon('warn'), h('div', null, children));
const btn = (label, run, { kind = '', ic = null } = {}) => h('button', { class: ['btn', 'btn--sm', kind && `btn--${kind}`], type: 'button', onclick: run }, ic ? icon(ic, 'ico--sm') : null, label);

/**
 * pairingPart(ctx, { car, name, keep, network(), tz, piOn(), onChange(), onRead() }) -> { el, load(), refresh(), repaint(), facts() }. keep: what is
 * open of this car's pairing on this visit, kept by the page while another car is shown. network():
 * what GET /network says, or null. tz: the zone of the times. piOn(): whether the Sentry USB's own switch for commands is on (null: it
 * has not said). onChange(): the pairing is another one now. repaint(): piOn() gives something else now.
 * facts(): { broker_on, login_ok } as last read, {} before; onRead(): they were read.
 */
export function pairingPart(ctx, { car, name, keep, network, tz, piOn, onChange, onRead }) {
  const at = (ms) => `${dateTime(ms, tz)} ${tzName(tz)}`;
  const el = h('div', { class: 'cc-pairing' });
  const path = ccCarPath(car);
  let p = null;

  async function load() {
    try { p = await ctx.api.get(path, null, { maxAgeMs: 0 }); } catch (e) {
      if (e?.name === 'AbortError') return;
      replace(el, h('p', { class: 'warn cc-line' }, icon('warn', 'ico--sm'), `The pairing could not be read: ${ccWords(e)}`), h('div', { class: 'cc-acts' }, btn('Try again', load)));
      return;
    }
    if (ctx.alive()) { paint(); onRead?.(); }
  }
  /** The password of this car that was shown once, for the login it belongs to, or null. */
  const secret = (login) => { const s = secrets.get(car); return s && s.by === ctx.me?.id && s.user === login?.username ? s : null; };
  /** Read again; drawn only when something changed, and never under an open dialog. */
  async function refresh() {
    const busy = () => !p || !!document.querySelector('dialog[open]');
    if (busy()) return;
    let now;
    try { now = await ctx.api.get(path, null, { maxAgeMs: 0 }); } catch { return; }
    if (!ctx.alive() || busy()) return;
    // (the minutes that are left, and the help once it takes too long, move by themselves; the rest keeps its focus)
    if (JSON.stringify(now) === JSON.stringify(p)) { tick(); if (slow() !== helped) paint(); return; }
    const was = p.state, before = p.started;
    p = now;
    // a pairing that was going on and is not any more: it ran out, or someone finished or cancelled it elsewhere
    if (before && !p.started) keep.over = p.pi && p.pi.pinned_ms >= before.expires_ms - 30 * 60_000 ? null : api.now() >= before.expires_ms ? 'late' : 'gone';
    if (before && !p.started) secrets.delete(car);
    paint();
    onRead?.();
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
  const forget = (r) => { if (r && !r.failed) secrets.delete(car); };

  /** The built-in MQTT broker turned on from here, so that the set-up stays on one page. */
  async function brokerOn() {
    const r = await askControl(ctx, {
      title: 'Turn the built-in MQTT broker on?', submit: 'Turn on',
      intro: 'The Sentry USB connects to this server through it, over TLS on the web port. No other port is opened. You need to add no login: pairing makes the one it uses.',
      run: async (cred) => { const b = await ctx.api.get(MB_BASE, null, { maxAgeMs: 0 }); return b.enabled ? b : ctx.api.put(MB_BASE, { version: b.version ?? 0, enabled: true, ...cred }); },
    });
    if (r?.failed) { flash(ccErrorText(r.failed) || mbErrorText(r.failed), { kind: 'error' }); await load(); return; }
    await done(r, p?.pi || p?.started ? 'The built-in MQTT broker is on.' : 'The built-in MQTT broker is on. Now pair the Sentry USB.');
  }
  const brokerBtn = (kind = '') => (ctx.admin && ctx.me?.cars === 'all' ? btn('Turn the broker on', brokerOn, { kind, ic: 'live' })
    : h('p', { class: 'note' }, 'Only an admin who sees every car can turn it on: ask one to do it here or on Settings: Integrations.'));

  async function start(again) {
    keep.over = null;
    // typed again while the car is not paired: one mistyped before shows only once the Sentry USB's car check differs
    const known = !!p.vin_h && !p.started, optional = !!p.pi;
    const vin = field({ label: 'VIN', name: 'vin', required: !optional, hint: `All 17 characters (on the car’s screen: Controls › Software). Only a short hash of it is kept.${optional ? ' Empty: the one from before.' : ''}`, attrs: { autocomplete: 'off', spellcheck: 'false', maxlength: '17' } });
    const r = await askControl(ctx, {
      title: again ? `Pair ${name} again?` : `Pair the Sentry USB in ${name}`, submit: 'Start pairing', extra: known ? [] : [vin],
      intro: h('p', null, p.pi && p.state !== 'needs_repair' ? 'You get a new user name and password for the Sentry USB. The pairing there is now works until you save the new one on the Sentry USB. That turns its switches off and removes its car codes: turn them on and add the people again afterwards.'
        : 'You get what the Sentry USB needs to connect. Keep its own page open beside this one. Pairing turns nothing on.'),
      fail: (e) => { if (known || !e.fields?.vin) return false; vin.setError(e.fields.vin); vin.input.focus(); return true; },
      run: (cred, v) => ctx.api.post(path, { ...(!known && v.vin.trim() ? { vin: v.vin.trim() } : {}), ...cred }),
    });
    if (r && !r.failed) secrets.set(car, { by: ctx.me?.id, password: r.password, user: r.started?.login?.username, until: r.started?.expires_ms ?? Infinity });
    await done(r);
  }

  async function pin(swap) {
    const login = (swap ? p.login : p.started?.login)?.username;
    let seen = null; // { text, fingerprint }: the key that was read last
    let timer = null, asked = 0;
    const key = field({ label: 'The Sentry USB’s key', name: 'pi_key', type: 'textarea', required: true, hint: 'It starts with spk1: and is on the Sentry USB’s pairing page.', attrs: { rows: '2', autocomplete: 'off', spellcheck: 'false' } });
    key.input.classList.add('mono', 'cc-key');
    // (a key copied from a narrow screen brings its line breaks along)
    const keyText = () => key.input.value.replace(/\s+/g, '');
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
      const text = keyText(), my = ++asked;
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
        if (seen?.text !== keyText()) { await readKey(); if (!seen) return STAY; }
        if (!tick.checked) { tickError('Compare the two fingerprints, then tick this.'); tick.focus(); return STAY; }
        return ctx.api.put(path, { pi_key: seen.text, fingerprint: seen.fingerprint, fingerprint_matches: true, login, ...(swap ? { replace: true } : {}), ...cred });
      },
    });
    clearTimeout(timer);
    if (!swap) forget(r);
    await done(r, swap ? 'The Sentry USB’s key is replaced.' : `${name} is paired. Next: tick what may be sent, below, and turn the same on at the Sentry USB.`);
  }

  async function newPassword() {
    const r = await askControl(ctx, {
      title: 'New broker password?', submit: 'New password',
      intro: 'The Sentry USB is disconnected now, until you type the new password on it. The keys stay as they are.',
      run: (cred) => ctx.api.post(`${path}/password`, cred),
    });
    // (until it is said to be typed in, it stays on this page: a dialog closed by mistake does not lose it)
    if (r && !r.failed) secrets.set(car, { by: ctx.me?.id, password: r.password, user: r.username, renewed: true });
    if (await done(r) && ctx.alive()) el.querySelector('.cc-newpw')?.scrollIntoView({ block: 'nearest' });
  }
  const typedIn = () => { secrets.delete(car); paint(); };
  /** A new broker password, until it is on the Sentry USB. */
  const renewed = () => {
    const s = secret(p.login);
    return !s?.renewed ? null : h('div', { class: 'cc-alert cc-newpw', role: 'group', 'aria-label': 'The new broker password' }, icon('lock'), h('div', null,
      h('p', null, 'The new broker password. It is shown only until you press the button below or close this window. Type it on the Sentry USB now: ', CC_PI.link, '.'),
      h('div', { class: 'mb-paste' }, pasteRow('User name', s.user), pasteRow('Password', s.password)),
      h('div', { class: 'cc-acts' }, btn('I have typed it in', typedIn, { kind: 'primary' }))));
  };

  async function unpair() {
    const r = await askControl(ctx, {
      title: `Unpair ${name}?`, submit: 'Unpair', danger: true, less: true,
      intro: h('div', { class: 'cc-access' }, h('p', null, 'The Sentry USB is disconnected now and no command can reach the car. To use car control again, pair it again: its control then starts off.'),
        h('p', { class: 'note' }, 'On the Sentry USB press “Unpair” too, on its page ', CC_PI.pairing, ': it goes on trying to connect until then.'), h('p', { class: 'note' }, 'It keeps its Bluetooth key in the car. ', CC_KILL)),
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
  // the broker's address, as this page was opened or as it is chosen here: one part, so a repaint keeps what is typed
  let brokerPart = null;
  const brokerRow = () => (brokerPart ||= addressPart({ network: network(), who: 'the Sentry USB', car: true, draw: (at) => pasteRow('Broker URL', rhUrl('mqtts', at), at ? null : 'Choose or enter the address first.') }));
  // what the Sentry USB is given. password: what to show in its place, or nothing
  // (in the order and with the names of the Sentry USB's own form)
  const values = (login, password = null) => h('div', { class: 'mb-paste' }, brokerRow(),
    pasteRow('User name', login?.username ?? null), password,
    pasteRow('Car', p.car), p.sentry_mate ? pasteRow('Sentry Mate key', p.sentry_mate.key) : null,
    pasteRow('Certificate pin', p.broker.tls_pin, 'For car control. The Sentry USB calls it optional: fill it in, unless this server has a publicly trusted certificate. The pin on the MQTT broker’s page and the CAN Bridge’s SHA-256 are other values and don’t work here.'));

  /** How long is left to finish the pairing that is going on, kept up in place. */
  const clock = h('p', { class: 'note' });
  function tick() {
    const s = p?.started;
    if (!s) return;
    const left = Math.max(0, Math.ceil((s.expires_ms - api.now()) / 60_000));
    clock.className = left <= 5 ? 'warn' : 'note';
    clock.textContent = left ? `${left} ${left === 1 ? 'minute' : 'minutes'} left: finish step 3 by ${at(s.expires_ms)}. After that ${p.pi ? 'the new pairing is removed by itself' : 'it is removed and you start again'}.` : 'The time is up. Start again for new values.';
  }
  // not connected, or not checked, a minute after its key was entered; and whether the help for it is drawn
  const slow = () => p.state === 'pinned' && !p.login?.connected && api.now() - p.pi.pinned_ms > SLOW_MS;
  let helped = false;

  function steps() {
    const s = p.started, kept = secret(s.login);
    tick();
    const password = kept
      ? pasteRow('Password', kept.password, 'Shown only until this pairing is finished or this window is closed.')
      : h('div', { class: 'mb-paste-row' }, h('span', { class: 'mb-paste-label' }, 'Password'), h('span', { class: 'cc-lost' }, 'It was shown once. Start again for a new one.'));
    const step = (title, text, ...rest) => h('li', null, h('h3', null, title), h('p', { class: 'note' }, text), rest);
    return [
      h('ol', { class: 'cc-steps' },
        step('Enter these on the Sentry USB', `On its own page, at home or on its own Wi-Fi: ${CC_PI.pairing}. If it was paired before, press “Pair again” there, and tick “Replace the Sentry Mate this Pi trusts”.`, values(s.login, password)),
        step('Compare the fingerprint, then save there', 'The Sentry USB shows the fingerprint of the Sentry Mate key and a line “Car”. Both must be these. If the fingerprint differs, paste the key again. If “Car” differs, the VIN was mistyped: start again and type it again. When both match, tick “This matches the fingerprint Sentry Mate shows” there and press Save.',
          p.sentry_mate ? print(p.sentry_mate.fingerprint) : null, p.vin_h ? h('p', { class: 'cc-vin' }, 'Car: ', h('code', { class: 'mono' }, p.vin_h)) : null),
        step('Enter its key here', 'Once you saved there, the Sentry USB shows “This Pi’s key” with a Copy button.', h('div', { class: 'cc-acts' }, btn('Enter its key', () => pin(false), { kind: 'primary' }))),
        step('Turn its switches on', CC_PI.control),
        step('Turn control on here', 'Tick what may be sent, save, and turn control on for this car: both are further down this page once the car is paired.')),
      h('div', { class: 'cc-line' }, icon('clock', 'ico--sm'), clock),
      h('div', { class: 'cc-acts' }, btn('Start again', () => start(true), { ic: 'reset' }), btn(p.pi ? 'Cancel the new pairing' : 'Cancel this pairing', cancel, { kind: 'ghost' }), p.pi ? btn('Unpair', unpair, { ic: 'x', kind: 'danger' }) : null)];
  }

  function paint() {
    const typing = brokerPart?.contains(document.activeElement) ? document.activeElement : null;
    const caret = typing?.selectionStart ?? null;
    draw();
    if (!typing?.isConnected) return;
    typing.focus({ preventScroll: true });
    if (caret != null) typing.setSelectionRange(caret, caret);
  }
  function draw() {
    helped = slow();
    const paired = !!p.pi, repair = p.state === 'needs_repair', noLogin = paired && !repair && !p.login;
    const alerts = [];
    if (!p.broker.enabled && (paired || p.started)) alerts.push(alertBox('warn', h('p', null, 'The built-in MQTT broker is off: the Sentry USB can’t connect until it is on.'), h('div', { class: 'cc-acts' }, brokerBtn(), brokerLink())));
    if (keep.over && !p.started) alerts.push(h('div', { class: 'cc-alert', role: 'status' }, icon('clock'), h('div', null, h('p', null, keep.over === 'late' ? 'The pairing was not finished within its 30 minutes, so its user name and password were removed. Start again for new ones.' : 'The pairing was cancelled or finished somewhere else. Start again if you still need it.'))));
    if (repair) alerts.push(alertBox('warn', h('p', null, 'This server has no command key for this car (restored or moved). Pair again, here and on the Sentry USB; until then commands are off.')));
    if (p.state === 'pi_key_mismatch') alerts.push(alertBox('bad', h('p', null, 'The Sentry USB that connects signs with another key than the one you entered, so it gets no commands. If it made itself a new key, press Replace its key and enter the new one. If not, something else may be using its login: unpair it and look at the audit log.')));
    if (noLogin) alerts.push(alertBox('warn', h('p', null, 'The Sentry USB’s login went when the built-in MQTT broker was removed. Pair again.')));
    if (!paired && !p.started) {
      replace(el,
        alerts,
        h('p', null, 'The Sentry USB in the car sends the commands over Bluetooth. To pair it, you carry a key each way and compare two fingerprints, with its own page open beside this one. It takes about ten minutes.'),
        h('h3', { class: 'cc-sub' }, 'On the Sentry USB first'),
        h('ul', { class: 'cc-plain cc-first' },
          h('li', null, 'It runs the latest version. Without a page called “Sentry Mate control” under Settings, update it.'),
          h('li', null, 'Its own web login is on (Settings › Security & Privacy). Without one, it lets nobody pair.'),
          h('li', null, 'It is paired with the car over Bluetooth, which you do sitting in the car with a key card.'),
          h('li', null, 'You have the car’s VIN: on the car’s screen, Controls › Software.')),
        p.broker.enabled ? h('div', { class: 'cc-acts' }, h('button', { class: 'btn btn--primary', type: 'button', onclick: () => start(false) }, icon('lock'), 'Pair Sentry USB'))
          : h('div', { class: 'cc-alert' }, icon('info'), h('div', null, h('p', null, 'The Sentry USB connects through the built-in MQTT broker, which is off. Turn it on here, then pair.'), h('div', { class: 'cc-acts' }, brokerBtn('primary')))));
      return;
    }
    const help = helped ? h('div', { class: 'cc-alert cc-slow' }, icon('info'), h('div', null,
      h('p', null, 'It has not connected yet. Look at these on its page, ', CC_PI.pairing, ':'),
      h('ul', { class: 'cc-plain' },
        h('li', null, 'You pressed Save there. “Connection” says what is wrong.'),
        h('li', null, 'The Broker URL is one the Sentry USB can reach from where it is now. An address of your home network works only at home.'),
        h('li', null, 'The Certificate pin is the one under “What the Sentry USB has from here”, below.'),
        h('li', null, 'The user name and password are the last ones made here. If you are not sure, press New broker password.'),
        h('li', null, 'It has power from the car and a connection to the internet or your home Wi-Fi.')))) : null;
    const again = btn('Pair again', () => start(true), { ic: 'reset', kind: repair || noLogin ? 'primary' : '' });
    replace(el, alerts,
      paired ? [
        p.started || repair || noLogin ? null : renewed(),
        kv([
          ['Sentry USB', repair || noLogin ? 'Can’t connect' : p.login.connected ? h('span', { class: 'ok' }, 'Connected') : 'Not connected now'],
          p.state === 'verified' && p.verified_ms ? ['Verified', at(p.verified_ms)] : ['Key entered', at(p.pi.pinned_ms)],
        ]),
        h('div', { class: 'cc-prints' },
          p.sentry_mate ? h('div', null, h('p', { class: 'form-label' }, 'Sentry Mate’s fingerprint'), print(p.sentry_mate.fingerprint)) : null,
          h('div', null, h('p', { class: 'form-label' }, 'The Sentry USB’s fingerprint'), print(p.pi.fingerprint))),
        p.started || repair || noLogin ? null : [
          p.ping_refused ? alertBox('warn', h('p', null, `The Sentry USB answered, but refused the check of its key: ${failText({ code: p.ping_refused })} It is asked again by itself.`)) : help || (p.state === 'pinned' ? note(p.login.connected ? 'It is connected. Its key is being checked: this takes a few seconds.' : 'Its key is checked by itself as soon as it connects. It needs power from the car and internet (a phone hotspot or its own connection).') : null),
          piOn() ? null : note(CC_PI.control)],
        p.started ? h('h3', { class: 'cc-sub' }, 'The new pairing') : [
          repair || noLogin ? null : h('details', { class: 'cc-more', open: !!keep.open, ontoggle: (e) => { keep.open = e.currentTarget.open; } }, h('summary', null, 'What the Sentry USB has from here'),
            note('When this server’s address or certificate changes, enter the new broker address or pin on the Sentry USB: ', CC_PI.link, '.'), values(p.login)),
          h('div', { class: 'cc-acts' }, again, repair || noLogin ? null : [btn('Replace its key', () => pin(true)), btn('New broker password', newPassword)], btn('Unpair', unpair, { ic: 'x', kind: 'danger' }))],
      ] : null,
      p.started ? steps() : null);
  }
  const brokerLink = () => (ctx.admin && ctx.me?.cars === 'all' ? h('a', { class: 'btn btn--sm', href: buildUrl('settings-integrations', { query: { add: 'mqtt_broker' } }) }, 'Open the broker’s settings') : null);

  const facts = () => (p ? { broker_on: !!p.broker?.enabled, login_ok: !p.pi || !!p.login } : {});
  return { el, load, refresh, facts, repaint: () => { if (p && !document.querySelector('dialog[open]')) paint(); } };
}
