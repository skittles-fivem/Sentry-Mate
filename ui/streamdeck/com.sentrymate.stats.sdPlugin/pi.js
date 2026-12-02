// The key's settings: its stat (a car stat key), or its connector and value (a Wall Connector key), and the server,
// token, pin, units, car and how often to ask (every key: global settings). The link pasted from Sentry Mate gives
// the server, the token and the pin (link.js). The connectors on the link are listed by the plugin (it can trust the
// server's own certificate by the pin; this page cannot): it answers a `connectors` request.
/* global DECK_STATS, DECK_WALL_CONNECTOR_STATS, DECK_LINK */
let ws = null;
let uuid = null;
let action = null;
let global = {};
const $ = (id) => document.getElementById(id);
const send = (o) => { if (ws && ws.readyState === 1) ws.send(JSON.stringify(o)); };

const WC_ACTION = 'com.sentrymate.stats.wallconnector';
let isWc = false;
let saved = { connector: '', value: 'power' };

for (const [id, label] of DECK_STATS) $('stat').add(new Option(label, id));
for (const [id, label] of DECK_WALL_CONNECTOR_STATS) $('value').add(new Option(label, id));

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
function saveKey() {
  send({ event: 'setSettings', context: uuid, payload: isWc ? { connector: $('connector').value, value: $('value').value } : { stat: $('stat').value } });
}
// What to do when the link has no Wall Connector: the server shows one only when every car it charges is a car of the link
// (one that names none: when the link reads every car that is not sold, or every car at all when the link's maker is not
// an admin of every car).
const NO_CONNECTOR ='No Wall Connector is on this link. In Sentry Mate, open Settings → Integrations → Wall Connector, edit the connector and tick the cars it charges under "Cars that charge here": all of them must be cars this link reads. A connector with no car ticked shows here only when this link reads every car in use (a sold car need not be read when an admin who sees every car made the link).';

/** Asks the plugin for the connectors on the link (it answers with sendToPropertyInspector). */
function askConnectors() {
  if (!isWc) return;
  $('connectors').textContent = 'Looking for Wall Connectors…';
  send({ event: 'sendToPlugin', action: action?.action, context: uuid, payload: { request: 'connectors' } });
}
function showConnectors(p) {
  const sel = $('connector');
  const note = $('connectors');
  note.className = '';
  if (p?.error) {
    note.className = 'warn';
    note.textContent = p.error === 'no link' ? 'Paste the link first.' : `Could not list the Wall Connectors (${p.error}).`;
    return;
  }
  const list = Array.isArray(p?.connectors) ? p.connectors : [];
  const want = saved.connector;
  sel.length = 1;
  for (const c of list) sel.add(new Option(c.name || c.id, c.id));
  // a saved connector that is not on the link any more stays visible, so the key's "connector?" has an explanation
  if (want && !list.some((c) => c.id === want)) sel.add(new Option(`${want} (not on the link)`, want));
  sel.value = want;
  note.textContent = list.length ? '' : NO_CONNECTOR;
}
function saveGlobal() {
  const text = $('link').value.trim();
  const got = text ? DECK_LINK.fromLink(text) : null;
  const link = got && !got.error ? { server: got.server, token: got.token, pin: got.pin } : {};
  // a new link replaces the whole old one (its pin with it); a wrong one keeps what was saved
  global = { ...global, ...link, units: $('units').value, every: Math.max(1, Math.min(300, Number($('every').value) || 5)), car: $('car').value.trim() };
  if (!text) { delete global.server; delete global.token; delete global.pin; }
  send({ event: 'setGlobalSettings', context: uuid, payload: global });
  show(got?.error ? REASON[got.error] : '');
  // (the plugin has the new link a moment later)
  setTimeout(askConnectors, 600);
}

// eslint-disable-next-line no-unused-vars
function connectElgatoStreamDeckSocket(port, inUUID, registerEvent, info, actionInfo) {
  uuid = inUUID;
  try { action = JSON.parse(actionInfo); } catch { action = null; }
  isWc = action?.action === WC_ACTION;
  const st = action?.payload?.settings || {};
  $('stat').value = st.stat || 'battery';
  saved = { connector: st.connector || '', value: st.value || 'power' };
  $('value').value = saved.value;
  // (until the plugin lists them, the saved connector stays picked: opening the page must not change the key)
  if (saved.connector) { $('connector').add(new Option(saved.connector, saved.connector)); $('connector').value = saved.connector; }
  $('statRow').hidden = isWc;
  $('wcRows').hidden = !isWc;
  $('unitsRow').hidden = isWc;
  $('carRow').hidden = isWc;
  ws = new WebSocket(`ws://127.0.0.1:${port}`);
  ws.onopen = () => {
    send({ event: registerEvent, uuid });
    send({ event: 'getGlobalSettings', context: uuid });
    // a new key: its stat saved at once, so the key shows it
    saveKey();
    askConnectors();
  };
  ws.onmessage = (e) => {
    let m;
    try { m = JSON.parse(e.data); } catch { return; }
    if (m.event === 'didReceiveGlobalSettings') { global = m.payload?.settings || {}; show(); }
    if (m.event === 'sendToPropertyInspector') showConnectors(m.payload);
  };
}
window.connectElgatoStreamDeckSocket = connectElgatoStreamDeckSocket;

$('stat').addEventListener('change', saveKey);
$('value').addEventListener('change', () => { saved.value = $('value').value; saveKey(); });
$('connector').addEventListener('change', () => { saved.connector = $('connector').value; saveKey(); });
for (const id of ['link', 'units', 'every', 'car']) $(id).addEventListener('change', saveGlobal);
