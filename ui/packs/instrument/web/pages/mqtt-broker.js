// Settings: Integrations, the built-in MQTT broker (?conn=mqtt_broker, ?add=mqtt_broker; old links #mqtt-broker):
// Sentry Mate's own MQTT broker, over TLS on the web port with the web UI's certificate, for the CAN Bridge app and
// Sentry USB when there is no broker of one's own. Off until an admin turns it on; nothing of it is stored before.
//
// Its own page (pages/conn-detail.js) shows: the status (on or off, the clients connected, messages a minute,
// refusals), then its settings, led by the row of actions (Turn off or on, Remove: a danger button); the logins
// (Add login: a name and its access; the password is shown once, in a dialog with Copy; New password; Remove; one
// car control made for a paired Sentry USB is shown without either); the
// settings to paste into the CAN Bridge app and into Sentry USB (address, pin, prefix, user name, each with Copy);
// and Sentry Mate's own CAN topics (on or off, the cars and their prefixes, the topics they get).
//
// Admins who see every car only, reading included. Every change asks for the admin's password again (and the
// two-step code): askPassword() from settings-server-move.js, sent as confirm_password and code. The words and rules
// shared by every pack are in shared/mqttbroker.js.
//
// API: GET/PUT/DELETE integrations/mqtt-broker, POST integrations/mqtt-broker/logins, POST
// integrations/mqtt-broker/logins/{id}/password, DELETE integrations/mqtt-broker/logins/{id}.

import { h, replace, keepFocus } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { MB_BASE, MB_ACCESS, MB_DEFAULT, mbPrefixProblem, mbCarPrefixProblem, mbNewReaders, mbManaged, mbPin, mbPinHex, mbTopics, mbAccessText, mbClientsText, mbErrorText, mbUsbPrefixHint } from '../shared/mqttbroker.js';
import { icon } from '../core/icons.js';
import { pill, note, metric, figures } from '../core/page.js';
import { field } from '../core/form.js';
import { errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { confirmDialog, openDialog } from '../core/dialog.js';
import { copyBtn, pasteRow } from '../core/copy.js';
import { addressPart, readNetwork } from '../core/address.js';
import { rhUrl } from '../shared/reach.js';
import { dateTime, ago, num, tzName, clockZone } from '../core/fmt.js';
import { askPassword, STAY } from './settings-server-move.js';
import { quietly, inUse } from './pull-now.js';

const enc = encodeURIComponent;
const withPw = (cred, body = {}) => ({ ...body, confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) });
const code = (t) => h('code', { class: 'si-code' }, t);
const faint = (t) => h('span', { class: 'faint' }, t);

/** The password of a login, shown this once. */
function passwordDialog(login, password) {
  return openDialog({
    title: `The password of ${login.name}`,
    body: h('div', { class: 'mb-pw' },
      h('p', { class: 'note' }, icon('lock', 'ico--sm'), ' Shown this once: Sentry Mate keeps only a hash of it. Paste it into the app now; if it is lost, give the login a new password.'),
      h('div', { class: 'mb-paste' },
        pasteRow('User name', login.username),
        pasteRow('Password', password))),
    actions: [{ label: 'Done', kind: 'primary', value: true }],
  });
}

/**
 * The built-in MQTT broker's section: brokerSection(ctx, { cars, add, onAdded, onGone }) -> { parts: { status,
 * settings, activity }, load(), refresh(), fix(row), gone(), titles }. With `add`: the page to turn it on
 * (?add=mqtt_broker), `onAdded()` once it is on. `onGone` after Remove. refresh() is called every few seconds while the
 * page is on screen (conn-detail.js).
 */
export function brokerSection(ctx, { cars = [], add = false, onAdded = null, onGone = null } = {}) {
  const parts = { status: h('div', { class: 'cd-part mb-status' }), settings: h('div', { class: 'cd-part mb-settings' }), activity: h('div', { class: 'cd-part' }) };
  const every = ctx.admin && ctx.me?.cars === 'all';
  let b = null, network = null;
  let gone = false;
  let busy = false;
  // loads begun, and what the settings drawn now were drawn from (all but the figures, who is connected and what streams)
  let loads = 0, failed = false, drawn = '';
  const settingsOf = (x) => JSON.stringify([x.version, x.enabled, x.logins, x.topics, x.paste, x.certificate, x.limits], (k, v) => (['connected', 'live', 'stream_on'].includes(k) ? undefined : v));
  const carName = (id) => cars.find((c) => c.id === id)?.name || id;
  const tz = clockZone(cars, ctx.tz);
  const at = (ms) => `${dateTime(ms, tz)} ${tzName(tz)}`;
  const when = (ms) => (ms ? h('span', { title: at(ms) }, ago(ms)) : faint('never'));
  /** The cars whose Sentry USB is paired through this broker, by name (car control's own logins). */
  const pairedCars = () => [...new Set((b?.logins || []).filter(mbManaged).map((l) => carName(l.car)))];
  const pairedWarning = (text) => {
    const names = pairedCars();
    return names.length ? h('p', { class: 'warn mb-paired' }, icon('warn', 'ico--sm'), ' ', text(names.join(', '), names.length > 1)) : null;
  };

  async function load() {
    if (!every) {
      replace(parts.settings, h('div', { class: 'panel panel-pad' }, note(icon('lock', 'ico--sm'), ' Only an admin who sees every car can read or change the built-in MQTT broker: its logins read every car\'s topics.')));
      return;
    }
    loads++;
    try {
      [b, network] = await Promise.all([ctx.api.get(MB_BASE), readNetwork(ctx)]);
    } catch (e) {
      if (e?.name === 'AbortError') return;
      failed = true;
      replace(parts.status, h('p', { class: 'warn' }, icon('warn', 'ico--sm'), ' The built-in MQTT broker could not be read: ', errorWords(e).text));
      return;
    }
    if (!ctx.alive()) return;
    // (an old link to turn it on, and it is there already: its own page has everything)
    if (add && b.set_up && onAdded) { onAdded(); return; }
    gone = !add && !b.set_up;
    paint();
  }

  /** Read again: the figures, the clients, which logins are connected and which cars stream, in place. What was changed
   * elsewhere is drawn too, but not over a prefix being typed, a pick or an open dialog. */
  const refresh = quietly(async () => {
    // (the first read failed: tried again)
    if (!add && !b && failed) { await load(); return; }
    if (add || !b?.set_up || busy) return;
    const began = loads;
    const fresh = await ctx.api.get(MB_BASE);
    if (!ctx.alive() || !b?.set_up || busy || began !== loads || !fresh?.set_up) return;
    if (settingsOf(fresh) !== drawn && !inUse(parts.settings)) { b = fresh; keepFocus(document.body, paint); return; }
    // (the version stays the one of what is drawn: a change made elsewhere is never written over unseen)
    b = { ...b, status: fresh.status };
    paintStatus();
    const put = (key, id, el) => {
      const now = [...parts.settings.querySelectorAll(`[data-${key}]`)].find((x) => x.dataset[key] === id)?.querySelector('.mb-now');
      if (now && !now.isEqualNode(el)) now.replaceWith(el);
    };
    for (const l of fresh.logins || []) put('login', l.id, loginNow(l));
    for (const c of fresh.topics?.cars || []) put('car', c.car, carNow(c));
  });
  // whether a login is connected and whether a car streams, now
  const marked = (el) => { el.classList.add('mb-now'); return el; };
  const loginNow = (l) => marked(l.connected ? pill(mbClientsText(l.connected), { tone: 'live' }) : faint('not connected'));
  const carNow = (c) => marked(c.live ? pill('Publishing', { tone: 'live' }) : c.stream_on ? faint('waiting for frames') : faint('its live stream is off (Settings: Cars, CAN Bridge)'));

  /** A change with the password asked; the answer (the broker, or a login and its password) or null if cancelled. */
  async function change({ title, intro, submit, danger = false, run }) {
    busy = true;
    try { return await ask({ title, intro, submit, danger, run }); } finally { busy = false; }
  }

  function ask({ title, intro, submit, danger, run }) {
    return askPassword(ctx, {
      title, submit, danger, intro: typeof intro === 'string' ? h('p', { class: 'note' }, intro) : intro,
      run: async (cred) => {
        try { return await run(cred); } catch (e) {
          if (e.code === 'password_needed') e.code = 'wrong_password';
          if (e.code === 'wrong_code') e.code = 'wrong_two_step';
          if (e?.name === 'AbortError' || ['wrong_password', 'wrong_two_step'].includes(e.code) || e.status === 429) throw e;
          flash(mbErrorText(e), { kind: 'error' });
          return { failed: e };
        }
      },
    });
  }
  const again = async (r, msg) => {
    if (!r) return false;
    if (r.failed) { await load(); return false; }
    if (msg) flash(msg);
    await load();
    return true;
  };

  async function turn(on) {
    const r = await change({
      title: on ? 'Turn the built-in MQTT broker on?' : 'Turn the built-in MQTT broker off?',
      intro: on ? 'MQTT over TLS is then served on the web port, with the web UI\'s certificate, to the logins you add. Plain MQTT never is.'
        : h('div', null, h('p', { class: 'note' }, 'Its clients are disconnected now, and the web port serves no MQTT until it is on again. The logins stay.'),
          pairedWarning((names, many) => `Car control stops working for ${names}: ${many ? 'their Sentry USBs are' : 'its Sentry USB is'} paired through this broker. No command reaches the ${many ? 'cars' : 'car'} until the broker is on again; ${many ? 'the pairings stay' : 'the pairing stays'}.`)),
      submit: on ? 'Turn on' : 'Turn off', danger: !on,
      run: (cred) => ctx.api.put(MB_BASE, withPw(cred, { version: b?.version ?? 0, enabled: on })),
    });
    const ok = await again(r, on ? 'The built-in MQTT broker is on.' : 'The built-in MQTT broker is off.');
    if (ok && on && add) onAdded?.();
    return ok;
  }

  async function removeAll() {
    const names = pairedCars();
    const r = await change({
      title: 'Remove the built-in MQTT broker?', danger: true, submit: 'Remove',
      intro: h('div', null, h('p', { class: 'note' }, 'It is turned off, its clients are disconnected, and every login and setting of it is deleted. To use it again, turn it on and add the logins again (with new passwords).'),
        pairedWarning((list, many) => `Car control ends for ${list}: the ${many ? 'logins' : 'login'} of ${many ? 'their Sentry USBs go' : 'its Sentry USB goes'} too, and ${many ? 'each has' : 'it has'} to be paired again from the start. To only stop it for a while, press Cancel and use Turn off.`)),
      run: async (cred) => {
        try { return await ctx.api.send('DELETE', MB_BASE, withPw(cred)); } catch (e) {
          // (the server asks again while a car is paired: the person read it above, or is asked now)
          if (e.code !== 'paired_pis') throw e;
          if (!names.length && !await confirmDialog(e.message || 'A car is paired with its Sentry USB through this broker. It has to be paired again afterwards.', { title: 'A car is paired through this broker', ok: 'Remove anyway', danger: true })) return STAY;
          return ctx.api.send('DELETE', MB_BASE, withPw(cred, { paired_pis: true }));
        }
      },
    });
    if (await again(r, 'The built-in MQTT broker is removed.')) { gone = true; onGone?.(); }
  }

  async function addLogin() {
    const name = field({ label: 'Name', name: 'name', required: true, hint: 'What the login is for, such as CAN Bridge or Sentry USB. The user name is made from it.', attrs: { autocomplete: 'off', maxlength: '64' } });
    const access = field({ label: 'Access', name: 'access', type: 'select', value: 'read', options: Object.entries(MB_ACCESS).map(([v, [label]]) => [v, label]), hint: `${MB_ACCESS.bridge[1]} ${MB_ACCESS.read[1]}` });
    const prefix = field({ label: 'Topic prefix', name: 'prefix', value: MB_DEFAULT.read.join(', '), hint: 'A reader (Sentry USB): the prefixes it may read, separated by commas, and nothing else: to keep cars apart, give each reader only its own car\'s prefix (shown under Sentry Mate\'s CAN topics); sentrymate reads every car whose prefix is under it. A bridge: the one prefix it publishes under, outside every car\'s.', attrs: { autocomplete: 'off', spellcheck: 'false' } });
    access.input.addEventListener('change', () => {
      prefix.input.value = access.input.value === 'read' ? MB_DEFAULT.read.join(', ') : MB_DEFAULT.bridge;
    });
    const r = await askPassword(ctx, {
      title: 'Add a login', submit: 'Add login', extra: [name, access, prefix],
      run: async (cred, v) => {
        const list = String(v.prefix || '').split(',').map((s) => s.trim()).filter(Boolean);
        const bad = list.length ? list.map(mbPrefixProblem).find(Boolean) : mbPrefixProblem('');
        if (bad) { prefix.setError(bad); return STAY; }
        const body = { name: String(v.name || '').trim(), access: v.access };
        if (v.access === 'bridge') body.prefix = list[0]; else body.read = list;
        try {
          return await ctx.api.post(`${MB_BASE}/logins`, withPw(cred, body));
        } catch (e) {
          if (e.fields?.prefix || e.fields?.read) { prefix.setError(e.fields.prefix || e.fields.read); return STAY; }
          if (e.fields?.name) { name.setError(e.fields.name); return STAY; }
          throw e;
        }
      },
    });
    if (!r) return;
    await passwordDialog(r.login, r.password);
    await load();
  }

  async function resetLogin(l) {
    const r = await change({
      title: `A new password for ${l.name}?`, submit: 'New password',
      intro: 'The old password stops working now and its clients are disconnected. The new one is shown once.',
      run: (cred) => ctx.api.post(`${MB_BASE}/logins/${enc(l.id)}/password`, withPw(cred)),
    });
    if (!r || r.failed) { await again(r); return; }
    await passwordDialog(r.login, r.password);
    await load();
  }

  async function removeLogin(l) {
    const r = await change({
      title: `Remove ${l.name}?`, danger: true, submit: 'Remove',
      intro: 'Its clients are disconnected now and it can no longer sign in.',
      run: (cred) => ctx.api.send('DELETE', `${MB_BASE}/logins/${enc(l.id)}`, withPw(cred)),
    });
    await again(r, `${l.name} removed.`);
  }

  async function setTopics(topics, msg, intro = null) {
    const r = await change({
      title: 'Change Sentry Mate\'s CAN topics?', submit: 'Save',
      intro: intro || 'Sentry Mate publishes the chosen cars\' CAN signals from their live stream under their prefixes, in the CAN Bridge app\'s layout.',
      run: (cred) => ctx.api.put(MB_BASE, withPw(cred, { version: b.version, topics })),
    });
    return again(r, msg);
  }

  /* ---------- painting */
  function paintStatus() {
    const s = b.status || {};
    replace(parts.status,
      figures([
        metric('Clients', s.clients?.length ?? 0, 'count', { size: 'sm', explain: mbClientsText(s.clients?.length ?? 0) }),
        metric('Messages a minute', s.messages_per_min ?? 0, 'count', { size: 'sm' }),
        metric('Retained', s.retained ?? 0, 'count', { size: 'sm' }),
        metric('Refused', s.refused ?? 0, 'count', { size: 'sm', explain: 'publishes and subscriptions outside a login\'s topics' }),
        metric('Failed sign-ins', s.auth_failures ?? 0, 'count', { size: 'sm' }),
        metric('Dropped', s.dropped ?? 0, 'count', { size: 'sm', explain: 'over a client\'s rate or queue' }),
      ], 'si-figs'),
      (s.clients || []).length ? h('div', { class: 'mb-scroll', tabindex: '0', role: 'region', 'aria-label': 'Connected clients' }, h('table', { class: 'table mb-clients' },
        h('thead', null, h('tr', null, h('th', null, 'Client'), h('th', null, 'Login'), h('th', null, 'From'), h('th', null, 'Since'), h('th', { class: 'num' }, 'Subscriptions'))),
        h('tbody', null, s.clients.map((c) => h('tr', null,
          h('td', null, code(c.client_id)), h('td', null, c.username), h('td', null, c.ip), h('td', null, when(c.since_ms)), h('td', { class: 'num' }, num(c.subscriptions))))))) : null);
  }

  function actionsRow() {
    const onBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: () => turn(!b.enabled) }, icon(b.enabled ? 'moon' : 'live', 'ico--sm'), b.enabled ? 'Turn off' : 'Turn on');
    const removeBtn = h('button', { class: 'btn btn--sm btn--danger ta-remove', type: 'button', onclick: () => removeAll() }, icon('x', 'ico--sm'), 'Remove');
    return h('div', { class: 'cd-actions mb-actions' }, pill(b.enabled ? 'On' : 'Off', { tone: b.enabled ? 'live' : 'plain' }), onBtn, removeBtn);
  }

  function loginsPanel() {
    const rows = b.logins || [];
    return h('div', { class: 'panel panel-pad mb-logins', id: 'mqtt-broker-logins' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('lock'), 'Logins'),
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => addLogin(), disabled: rows.length >= (b.limits?.logins ?? 16) || undefined }, icon('plus', 'ico--sm'), 'Add login')),
      rows.length ? h('ul', { class: 'mb-login-list' }, rows.map((l) => h('li', { class: 'mb-login', dataset: { login: l.id } },
        h('div', { class: 'mb-login-name' }, h('b', null, l.name), ' ', code(l.username), ' ', loginNow(l)),
        h('div', { class: 'faint' }, mbAccessText(l, l.car ? carName(l.car) : null), ` · added ${at(l.created_ms)}`, l.made_by ? ` · made by ${l.made_by}` : ''),
        l.maker_gone ? h('div', { class: 'warn' }, `${l.made_by} is no longer an admin who sees every car. The login still works: give it a new password if you use it, or remove it.`) : null,
        // (car control's own login: made and removed where the Sentry USB is paired)
        mbManaged(l) ? h('div', { class: 'faint mb-login-managed' }, icon('lock', 'ico--sm'), ' Made by ', h('a', { class: 'link', href: buildUrl('settings-car-control', { query: { car: l.car } }) }, 'Car control')) : h('div', { class: 'mb-login-actions' },
          h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => resetLogin(l) }, icon('reset', 'ico--sm'), 'New password'),
          h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => removeLogin(l) }, icon('x', 'ico--sm'), 'Remove')))))
        : note('No login yet. Add one for Sentry USB (read only, under sentrymate; or under one car\'s prefix, to keep it to that car).'),
      note('For car control you add no login here: pairing a Sentry USB makes its own. ', h('a', { class: 'link', href: buildUrl('settings-car-control') }, 'Controls: Car control')));
  }

  function pastePanel() {
    const p = b.paste || {};
    const none = 'Choose or enter the address first.';
    return h('div', { class: 'panel panel-pad mb-paste-panel', id: 'mqtt-broker-paste' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('share'), 'Settings to paste')),
      note('The broker is on the web UI\'s port: no other port is opened. The pin is the web certificate\'s SHA-256; a renewed certificate has a new one, and the apps need it again.'),
      addressPart({ network, who: 'your other devices', draw: (at) => [
        h('h4', { class: 'mb-h4' }, 'CAN Bridge app'),
        h('div', { class: 'mb-paste' },
          pasteRow('Server', rhUrl('ssl', at), at ? null : none),
          pasteRow('Certificate pin (SHA-256)', mbPinHex(b.certificate?.sha256)),
          pasteRow('Topic prefix', p.can_bridge?.prefix || MB_DEFAULT.bridge),
          pasteRow('User name', p.can_bridge?.username ?? null, p.can_bridge?.username ? null : 'Add a login with publish and read access first')),
        h('h4', { class: 'mb-h4' }, 'Sentry USB: battery temperatures from this broker'),
        note('Not for car control: that has its own user name and its own certificate pin, shown where you pair the Sentry USB. ', h('a', { class: 'link', href: buildUrl('settings-car-control') }, 'Controls: Car control')),
        h('div', { class: 'mb-paste' },
          pasteRow('Broker', rhUrl('mqtts', at), at ? null : none),
          pasteRow('Topic prefix', p.sentry_usb?.prefix || 'sentrymate/<car>', mbUsbPrefixHint(p.sentry_usb)),
          pasteRow('Certificate pin', mbPin(b.certificate?.sha256)),
          pasteRow('User name', p.sentry_usb?.username ?? null, p.sentry_usb?.username ? null : 'Add a read-only login first')),
      ] }));
  }

  function topicsPanel() {
    const t = b.topics || { enabled: false, cars: [] };
    const chosen = new Set(t.cars.map((c) => c.car));
    const free = cars.filter((c) => !chosen.has(c.id) && !c.sold);
    const pick = h('select', { class: 'select mb-car-pick', 'aria-label': 'A car to publish' }, free.map((c) => h('option', { value: c.id }, c.name)));
    const keep = () => t.cars.map((c) => ({ car: c.car, prefix: c.prefix }));
    const bridges = (b.logins || []).filter((l) => l.access === 'bridge').map((l) => l.prefix || MB_DEFAULT.bridge);
    // a car's own prefix, edited in place: any prefix, none overlapping another car's or a bridge's
    const prefixEdit = (c) => {
      const input = h('input', { class: 'input mb-car-prefix', type: 'text', value: c.prefix, maxlength: '64', spellcheck: 'false', autocomplete: 'off', 'aria-label': `${carName(c.car)}'s topic prefix` });
      const err = h('span', { class: 'mb-car-error form-error', role: 'alert' });
      const save = h('button', { class: 'btn btn--sm', type: 'button', disabled: true, onclick: () => {
        const p = input.value.trim();
        const bad = mbCarPrefixProblem(p, { cars: t.cars.filter((x) => x.car !== c.car).map((x) => x.prefix), bridges });
        if (bad) { err.textContent = bad; input.setAttribute('aria-invalid', 'true'); return; }
        // the read-only logins that could not read the car before and can under the new prefix: named, so a car is
        // never handed to another person's reader unnoticed
        const gain = mbNewReaders(b.logins, p, c.prefix);
        const warn = gain.length ? ` The read-only login${gain.length > 1 ? 's' : ''} ${gain.join(', ')} can read it there, and could not before.` : '';
        setTopics({ cars: keep().map((x) => (x.car === c.car ? { ...x, prefix: p } : x)) },
          `${carName(c.car)} publishes under ${p} now.`,
          `${carName(c.car)} then publishes under ${p}. What it left under ${c.prefix} is cleared (its status "offline", then emptied): readers of the old prefix get nothing more, so give them the new one.${warn}`);
      } }, 'Save');
      input.addEventListener('input', () => {
        err.textContent = '';
        input.removeAttribute('aria-invalid');
        save.disabled = input.value.trim() === c.prefix;
      });
      input.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !save.disabled) save.click(); });
      return [input, save, err];
    };
    return h('div', { class: 'panel panel-pad mb-topics', id: 'mqtt-broker-topics' },
      h('div', { class: 'panel-head' }, h('h3', { class: 'panel-title' }, icon('signals'), 'Sentry Mate\'s CAN topics'),
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => setTopics({ enabled: !t.enabled }, t.enabled ? 'Sentry Mate\'s CAN topics are off.' : 'Sentry Mate\'s CAN topics are on.') },
          icon(t.enabled ? 'moon' : 'live', 'ico--sm'), t.enabled ? 'Turn off' : 'Turn on')),
      note('While a chosen car\'s live stream is on, Sentry Mate publishes its CAN signals here in the CAN Bridge app\'s layout: each signal when it changes (at most twice a second) and again every 30 s, and a status every 10 s ("offline" once the stream stops, and as the broker or the server stops). The pack\'s lowest and highest temperatures (BMSminPackTemperature, BMSmaxPackTemperature), the gear (DI_gear) and the charge cable (CP_chargeCablePresent, CP_chargeCableState) are among them, for Sentry USB. Only CAN values, never a position.'),
      t.cars.length ? h('ul', { class: 'mb-car-list' }, t.cars.map((c) => h('li', { class: 'mb-car', dataset: { car: c.car } },
        h('b', null, carName(c.car)), ' ', ...prefixEdit(c), ' ',
        carNow(c), ' ', copyBtn(c.prefix, 'Copy prefix'),
        h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => setTopics({ cars: keep().filter((x) => x.car !== c.car) }, `${carName(c.car)} no longer publishes.`) }, icon('x', 'ico--sm'), 'Take out'))))
        : note('No car chosen yet.'),
      free.length ? h('div', { class: 'mb-car-add' }, pick,
        h('button', { class: 'btn btn--sm', type: 'button', onclick: () => {
          const car = pick.value;
          if (!car) return;
          setTopics({ cars: [...keep(), { car }] }, `${carName(car)} publishes under its prefix while its live stream is on.`);
        } }, icon('plus', 'ico--sm'), 'Add car')) : null,
      h('details', { class: 'mb-tree' }, h('summary', null, 'The topics a car gets'),
        h('ul', { class: 'mb-topic-list' }, mbTopics(t.cars[0]?.prefix || 'sentrymate/<car>').map(([topic, what]) => h('li', null, code(topic), ' ', faint(what))))));
  }

  function paint() {
    drawn = settingsOf(b);
    if (add || !b.set_up) {
      replace(parts.status, b.set_up ? pill(b.enabled ? 'On' : 'Off') : pill('Not turned on'));
      replace(parts.settings, h('div', { class: 'panel panel-pad mb-add' },
        note('An MQTT broker inside Sentry Mate, for the CAN Bridge app and Sentry USB when there is no broker of your own. It is served over TLS on the web port, with the web UI\'s certificate: nothing changes in docker-compose and no port is opened. Plain MQTT never is. After turning it on, add a login for each app and paste the settings it shows.'),
        h('button', { class: 'btn btn--primary', type: 'button', onclick: () => turn(true) }, icon('live', 'ico--sm'), 'Turn the built-in MQTT broker on')));
      return;
    }
    paintStatus();
    replace(parts.settings, actionsRow(), loginsPanel(), pastePanel(), topicsPanel());
  }

  // the status card's button: Turn on when it is off
  const fix = (row) => (b && b.set_up && !b.enabled && row?.status_reason === 'turned_off'
    ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => turn(true) }, icon('live', 'ico--sm'), 'Turn on') : null);

  return { parts, load, refresh, fix, gone: () => gone, titles: { activity: 'Sign-ins' } };
}
