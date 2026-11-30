// The key's settings: its stat (this key), and the server, token, pin, units, car and how often to ask (every key:
// global settings). The link pasted from Sentry Mate gives the server, the token and the pin (link.js).
/* global DECK_STATS, DECK_LINK */
let ws = null;
let uuid = null;
let action = null;
let global = {};
const $ = (id) => document.getElementById(id);
const send = (o) => { if (ws && ws.readyState === 1) ws.send(JSON.stringify(o)); };

for (const [id, label] of DECK_STATS) $('stat').add(new Option(label, id));

const REASON = {
  'not a link': 'That is not a link: copy the whole link from Sentry Mate.',
  'https only': 'That link is plain http: the token goes only over HTTPS (or to this computer, 127.0.0.1).',
  'no token': 'That link has no token: copy the whole link from Sentry Mate (it is shown once when made).',
  'bad pin': 'That link\'s pin is not a certificate SHA-256: copy the whole link again.'
};

function show(said) {
  $('units').value = global.units === 'km' || global.units === 'mi' ? global.units : '';
  $('every').value = global.every || 5;
  $('car').value = global.car || '';
  if (global.server && global.token && !$('link').value) $('link').value = DECK_LINK.toLink(global);
  const p = $('saved');
  p.className = said ? 'warn' : '';
  p.textContent = said || (global.server && global.token ? `Connected to ${global.server}.` : 'Not set up yet: paste the link.');
}
function saveGlobal() {
  const text = $('link').value.trim();
  const got = text ? DECK_LINK.fromLink(text) : null;
  const link = got && !got.error ? { server: got.server, token: got.token, pin: got.pin } : {};
  // a new link replaces the whole old one (its pin with it); a wrong one keeps what was saved
  global = { ...global, ...link, units: $('units').value, every: Math.max(2, Math.min(300, Number($('every').value) || 5)), car: $('car').value.trim() };
  if (!text) { delete global.server; delete global.token; delete global.pin; }
  send({ event: 'setGlobalSettings', context: uuid, payload: global });
  show(got?.error ? REASON[got.error] : '');
}

// eslint-disable-next-line no-unused-vars
function connectElgatoStreamDeckSocket(port, inUUID, registerEvent, info, actionInfo) {
  uuid = inUUID;
  try { action = JSON.parse(actionInfo); } catch { action = null; }
  $('stat').value = action?.payload?.settings?.stat || 'battery';
  ws = new WebSocket(`ws://127.0.0.1:${port}`);
  ws.onopen = () => {
    send({ event: registerEvent, uuid });
    send({ event: 'getGlobalSettings', context: uuid });
    // a new key: its stat saved at once, so the key shows it
    send({ event: 'setSettings', context: uuid, payload: { stat: $('stat').value } });
  };
  ws.onmessage = (e) => {
    let m;
    try { m = JSON.parse(e.data); } catch { return; }
    if (m.event === 'didReceiveGlobalSettings') { global = m.payload?.settings || {}; show(); }
  };
}
window.connectElgatoStreamDeckSocket = connectElgatoStreamDeckSocket;

$('stat').addEventListener('change', () => send({ event: 'setSettings', context: uuid, payload: { stat: $('stat').value } }));
for (const id of ['link', 'units', 'every', 'car']) $(id).addEventListener('change', saveGlobal);
