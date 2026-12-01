'use strict';

// Sentry Mate Stats, a Stream Deck plugin run by Stream Deck's own Node.js: each key shows one of a car's live values
// from Sentry Mate (GET /api/v1/deck/now, docs/ui-api.md, "Stream Deck"). The link, the units, the car and how often
// to ask are shared by every key (global settings); each key picks its stat. One live stream for all car keys
// (GET /api/v1/deck/live): an answer each time a value changes, so while the car's live link streams, a key shows a
// value within a tenth of a second of the car sending it. A server without it (older): one request for all keys
// every few seconds, and a key press asks again at once. A key is redrawn only when its picture changes.
//
// Node, not Stream Deck's browser, so it can trust Sentry Mate's own certificate without installing it: the link
// carries a pin (pin=cert:<SHA-256 of the server's certificate>). Every connection's certificate is checked against
// the pin before the token is sent; a connection whose certificate is another is closed with nothing sent. Without a
// pin (a certificate this computer already trusts): Node's usual checks. HTTPS only: plain http is refused before
// any connection, except to this computer itself (127.0.0.1 or ::1).
//
// No packages: Stream Deck's socket is spoken here (a WebSocket client in a few lines), and the requests use
// node:tls and node:https.

const crypto = require('crypto');
const http = require('http');
const https = require('https');
const net = require('net');
const tls = require('tls');
const { StringDecoder } = require('string_decoder');
const { DECK_STATS, DECK_WALL_CONNECTOR_STATS } = require('../stats.js');
const { DECK_PATH, DECK_WALL_CONNECTOR_PATH, DECK_LIVE_PATH, pinOf, serverAllowed } = require('../link.js');

const LABEL = Object.fromEntries(DECK_STATS);
const WC_LABEL = Object.fromEntries(DECK_WALL_CONNECTOR_STATS);
/** The action of a Wall Connector key (manifest.json); the other is a car stat. */
const WC_ACTION = 'com.sentrymate.stats.wallconnector';
const TIMEOUT_MS = 8000;
const arg = (name) => { const i = process.argv.indexOf(`-${name}`); return i >= 0 ? process.argv[i + 1] : null; };

// ---- Stream Deck's socket (ws://127.0.0.1:<port>): a minimal WebSocket client
function streamDeckSocket(port, { onOpen, onMessage, onClose }) {
  const sock = net.connect(Number(port), '127.0.0.1', () => {
    const key = crypto.randomBytes(16).toString('base64');
    sock.write(`GET / HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`);
  });
  let buf = Buffer.alloc(0);
  let open = false;
  let parts = [];
  const frame = (op, data) => {
    const body = Buffer.isBuffer(data) ? data : Buffer.from(String(data), 'utf8');
    const mask = crypto.randomBytes(4);
    let head;
    if (body.length < 126) head = Buffer.from([0x80 | op, 0x80 | body.length]);
    else if (body.length < 65536) { head = Buffer.alloc(4); head[0] = 0x80 | op; head[1] = 0x80 | 126; head.writeUInt16BE(body.length, 2); }
    else { head = Buffer.alloc(10); head[0] = 0x80 | op; head[1] = 0x80 | 127; head.writeBigUInt64BE(BigInt(body.length), 2); }
    const masked = Buffer.from(body);
    for (let k = 0; k < masked.length; k++) masked[k] ^= mask[k & 3];
    sock.write(Buffer.concat([head, mask, masked]));
  };
  sock.on('data', (d) => {
    buf = Buffer.concat([buf, d]);
    if (!open) {
      const end = buf.indexOf('\r\n\r\n');
      if (end < 0) return;
      if (!/^HTTP\/1\.1 101/.test(buf.subarray(0, end).toString('latin1'))) { sock.destroy(); return; }
      buf = buf.subarray(end + 4);
      open = true;
      onOpen();
    }
    for (;;) {
      if (buf.length < 2) return;
      let len = buf[1] & 127;
      let off = 2;
      if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
      else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
      let mask = null;
      if (buf[1] & 128) { if (buf.length < off + 4) return; mask = buf.subarray(off, off + 4); off += 4; }
      if (buf.length < off + len) return;
      const payload = Buffer.from(buf.subarray(off, off + len));
      if (mask) for (let k = 0; k < payload.length; k++) payload[k] ^= mask[k & 3];
      const fin = buf[0] & 128;
      const op = buf[0] & 15;
      buf = buf.subarray(off + len);
      if (op === 8) { sock.end(); return; }
      if (op === 9) { frame(10, payload); continue; }
      if (op === 1 || op === 0) {
        parts.push(payload);
        if (fin) { const text = Buffer.concat(parts).toString('utf8'); parts = []; try { onMessage(JSON.parse(text)); } catch { /* not ours */ } }
      }
    }
  });
  sock.on('close', () => onClose());
  sock.on('error', () => {});
  return { send: (o) => { if (open) frame(1, JSON.stringify(o)); } };
}

// ---- the request, with the pin
const norm = (fp) => String(fp || '').replace(/[^0-9a-f]/gi, '').toLowerCase();
const fail = (short, message = short) => Object.assign(new Error(message), { short });

/** Whether a certificate (DER bytes) is the pinned one: its SHA-256 is the pin's. */
function pinMatches(der, pin) {
  if (!der || !der.length || !pin) return false;
  const fp = crypto.createHash('sha256').update(der).digest('hex');
  const want = norm(pin.fp);
  return want.length === 64 && crypto.timingSafeEqual(Buffer.from(fp), Buffer.from(want));
}

/** A TLS socket to the server whose certificate is the pinned one; else an error, with nothing sent. */
function pinnedSocket(u, pin) {
  return new Promise((resolve, reject) => {
    const host = u.hostname.replace(/^\[|\]$/g, '');
    // (not checked by Node's list of authorities: the pin is the check, before a byte of the request goes out)
    const s = tls.connect({ host, port: Number(u.port) || 443, servername: net.isIP(host) ? undefined : host, rejectUnauthorized: false, ALPNProtocols: ['http/1.1'] });
    s.setTimeout(TIMEOUT_MS, () => s.destroy(new Error('timeout')));
    s.once('secureConnect', () => {
      const raw = s.getPeerCertificate()?.raw;
      if (!pinMatches(raw, pin)) { s.destroy(); reject(fail('cert changed', 'not the pinned certificate')); return; }
      resolve(s);
    });
    s.once('error', reject);
  });
}

/** GET over an already open (and checked) connection: { status, body }. Written by hand: Node's clients would check
 * the certificate again by the computer's own list, and refuse the server's own. */
function getOver(u, path, socket, headers) {
  return new Promise((resolve, reject) => {
    let buf = Buffer.alloc(0);
    const done = () => {
      const end = buf.indexOf('\r\n\r\n');
      if (end < 0) { reject(new Error('no answer')); return; }
      const head = buf.subarray(0, end).toString('latin1');
      const status = Number((/^HTTP\/1\.[01] (\d{3})/.exec(head) || [])[1]);
      let body = buf.subarray(end + 4);
      if (/\r\ntransfer-encoding:\s*chunked/i.test(head)) {
        const parts = [];
        let i = 0;
        for (;;) {
          const nl = body.indexOf('\r\n', i);
          if (nl < 0) break;
          const n = parseInt(body.subarray(i, nl).toString('latin1'), 16);
          if (!n) break;
          parts.push(body.subarray(nl + 2, nl + 2 + n));
          i = nl + 2 + n + 2;
        }
        body = Buffer.concat(parts);
      }
      resolve({ status, body: body.toString('utf8') });
    };
    socket.setTimeout(TIMEOUT_MS, () => socket.destroy(new Error('timeout')));
    socket.on('data', (d) => { buf = Buffer.concat([buf, d]); if (buf.length > 2_000_000) socket.destroy(new Error('too big')); });
    socket.on('end', done);
    socket.on('error', reject);
    const extra = Object.entries(headers).map(([k, v]) => `${k}: ${v}\r\n`).join('');
    socket.write(`GET ${path} HTTP/1.1\r\nHost: ${u.host}\r\nAccept: application/json\r\nConnection: close\r\n${extra}\r\n`);
  });
}

/** GET with Node's own checks (a certificate this computer trusts; http to this computer only). */
function getPlain(u, path, headers) {
  return new Promise((resolve, reject) => {
    const lib = u.protocol === 'http:' ? http : https;
    const req = lib.request(new URL(path, u.origin), { method: 'GET', headers: { Accept: 'application/json', ...headers } }, (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { body += c; });
      res.on('end', () => resolve({ status: res.statusCode, body }));
    });
    req.setTimeout(TIMEOUT_MS, () => req.destroy(new Error('timeout')));
    req.on('error', reject);
    req.end();
  });
}

/** The short reason a key shows for an answer that is not the values. */
function answerError(status, body) {
  let code = null;
  try { code = JSON.parse(body)?.error?.code || null; } catch { /* not JSON */ }
  if (status === 401) return 'link token?';
  if (status === 404 && code === 'no_link') return 'link off?';
  if (status === 404 && code === 'no_such_car') return 'car?';
  if (status === 404 && code === 'no_such_wall_connector') return 'connector?';
  if (status === 429) return 'busy';
  if (status === 403 && code === 'https_only') return 'https only';
  if (status === 503) return 'not ready';
  return `HTTP ${status}`;
}

/** How long a request waits on the server for newer values (s): below TIMEOUT_MS. */
const WAIT_S = 6;

/** The request's path and query: the car and units, never the token (it goes in a header); with `after` (the last
 * answer's at_ms), the server waits up to WAIT_S for newer values before it answers. */
function nowPath(u, cfg, after) {
  const q = new URLSearchParams();
  if (cfg.units === 'km' || cfg.units === 'mi') q.set('units', cfg.units);
  if (cfg.car) q.set('car', String(cfg.car).trim());
  if (Number.isFinite(after)) { q.set('after_ms', String(after)); q.set('wait', String(WAIT_S)); }
  const qs = q.toString();
  return `${u.pathname.replace(/\/+$/, '')}${DECK_PATH}${qs ? `?${qs}` : ''}`;
}

/** The Wall Connector request's path: the link's connectors, never the token (it goes in a header). */
function wallConnectorPath(u) {
  return `${u.pathname.replace(/\/+$/, '')}${DECK_WALL_CONNECTOR_PATH}`;
}

/** GET the link's JSON at `pathOf(url, cfg)`: { data } or { error: a short reason for the key }. */
async function fetchJson(cfg, pathOf) {
  let u;
  try { u = new URL(String(cfg.server || '').trim()); } catch { return { error: 'bad link' }; }
  // before any connection: the token never goes over plain http, except to this computer
  if (!serverAllowed(u.href)) return { error: 'https only' };
  const pinText = String(cfg.pin || '').trim();
  const pin = pinText ? pinOf(pinText) : null;
  if (pinText && !pin) return { error: 'bad link' };
  const path = pathOf(u, cfg);
  const headers = { Authorization: `Bearer ${cfg.token}` };
  try {
    const r = u.protocol === 'https:' && pin ? await getOver(u, path, await pinnedSocket(u, pin), headers) : await getPlain(u, path, headers);
    if (r.status !== 200) return { error: answerError(r.status, r.body) };
    return { data: JSON.parse(r.body) };
  } catch (err) {
    return { error: err.short || (/certificate|self[- ]signed|CERT|VERIFY|SIGNATURE/i.test(String(err.code || err.message)) ? 'cert?' : 'can\'t reach') };
  }
}

/** The live stream's path: the car and units, never the token. */
function livePath(u, cfg) {
  return nowPath(u, cfg).replace(DECK_PATH, DECK_LIVE_PATH);
}

/** Reads an event stream's text as it comes: calls `on(name, data)` for each event (comment lines skipped). */
function sseReader(on) {
  let text = '';
  return (chunk) => {
    text += chunk;
    if (text.length > 4_000_000) text = '';
    for (;;) {
      const end = text.indexOf('\n\n');
      if (end < 0) return;
      const block = text.slice(0, end);
      text = text.slice(end + 2);
      let name = 'message';
      const data = [];
      for (const line of block.split('\n')) {
        if (line.startsWith(':')) continue;
        if (line.startsWith('event:')) name = line.slice(6).trim();
        else if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''));
      }
      if (data.length) on(name, data.join('\n'));
    }
  };
}

/** Undoes HTTP's chunked coding as bytes come: calls `out(bytes)` with each piece of the body. */
function dechunker(out) {
  let buf = Buffer.alloc(0);
  let state = 'size'; // 'size': its line; 'data': `left` bytes of it; 'crlf': the line end after it; 'done'
  let left = 0;
  return (d) => {
    buf = Buffer.concat([buf, d]);
    for (;;) {
      if (state === 'done') return;
      if (state === 'size') {
        const nl = buf.indexOf('\r\n');
        if (nl < 0) return;
        left = parseInt(buf.subarray(0, nl).toString('latin1'), 16);
        buf = buf.subarray(nl + 2);
        if (!Number.isFinite(left) || left < 0) { state = 'done'; return; }
        state = left === 0 ? 'done' : 'data';
      } else if (state === 'data') {
        if (!buf.length) return;
        const n = Math.min(left, buf.length);
        out(Buffer.from(buf.subarray(0, n)));
        buf = buf.subarray(n);
        left -= n;
        if (left === 0) state = 'crlf';
      } else {
        if (buf.length < 2) return;
        buf = buf.subarray(2);
        state = 'size';
      }
    }
  };
}

/**
 * Opens the live stream (GET deck/live, pinned as every request): calls `onNow(data)` with each answer, and once,
 * when it ends, `onEnd({ again })` (the server ended it: open the next), `onEnd({ old: true })` (this server has no
 * live stream: ask on the timer) or `onEnd({ error })` (a short reason for the keys). Returns { close }.
 */
function openLive(cfg, { onNow, onEnd }) {
  let ended = false;
  let failed = false; // an error answer: its body is read to its end before the stream is said to end
  let sock = null;
  const end = (why) => { if (ended) return; ended = true; if (sock) sock.destroy(); onEnd(why); };
  (async () => {
    let u;
    try { u = new URL(String(cfg.server || '').trim()); } catch { end({ error: 'bad link' }); return; }
    if (!serverAllowed(u.href)) { end({ error: 'https only' }); return; }
    const pinText = String(cfg.pin || '').trim();
    const pin = pinText ? pinOf(pinText) : null;
    if (pinText && !pin) { end({ error: 'bad link' }); return; }
    const path = livePath(u, cfg);
    const auth = `Bearer ${cfg.token}`;
    try {
      if (u.protocol === 'https:' && pin) sock = await pinnedSocket(u, pin);
      else {
        const host = u.hostname.replace(/^\[|\]$/g, '');
        const port = Number(u.port) || (u.protocol === 'http:' ? 80 : 443);
        sock = u.protocol === 'http:' ? net.connect({ host, port }) : tls.connect({ host, port, servername: net.isIP(host) ? undefined : host });
        await new Promise((res, rej) => { sock.once(u.protocol === 'http:' ? 'connect' : 'secureConnect', res); sock.once('error', rej); });
      }
    } catch (err) {
      end({ error: err.short || (/certificate|self[- ]signed|CERT|VERIFY|SIGNATURE/i.test(String(err.code || err.message)) ? 'cert?' : 'can\'t reach') });
      return;
    }
    if (ended) { sock.destroy(); return; }
    // quiet for longer than the server's comment lines: gone
    sock.setTimeout(45_000, () => end({ error: 'can\'t reach' }));
    let head = Buffer.alloc(0);
    let body = null;
    const events = sseReader((name, data) => {
      let v = null;
      try { v = JSON.parse(data); } catch { return; }
      if (name === 'now') onNow(v);
      else if (name === 'again') end({ again: true });
      else if (name === 'gone') end({ error: answerError(v?.code === 'no_link' || v?.code === 'no_such_car' ? 404 : 401, JSON.stringify({ error: { code: v?.code } })) });
    });
    sock.on('data', (d) => {
      if (body) { body(d); return; }
      head = Buffer.concat([head, d]);
      const at = head.indexOf('\r\n\r\n');
      if (at < 0) { if (head.length > 65536) end({ error: 'can\'t reach' }); return; }
      const h = head.subarray(0, at).toString('latin1');
      const status = Number((/^HTTP\/1\.[01] (\d{3})/.exec(h) || [])[1]);
      const rest = head.subarray(at + 4);
      if (status !== 200) {
        failed = true;
        // (the error's body, whole, to tell an old server's 404 from a link that is off)
        const tail = [rest];
        sock.on('data', (x) => tail.push(x));
        const finish = () => {
          let b = Buffer.concat(tail);
          if (/\r\ntransfer-encoding:\s*chunked/i.test(h)) { const parts = []; dechunker((t) => parts.push(t))(b); b = Buffer.concat(parts); }
          let code = null;
          try { code = JSON.parse(b.toString('utf8'))?.error?.code || null; } catch { /* not JSON */ }
          if (status === 404 && !['no_link', 'no_such_car'].includes(code)) end({ old: true });
          else end({ error: answerError(status, b.toString('utf8')) });
        };
        sock.once('end', finish);
        sock.once('close', finish);
        return;
      }
      // (a character cut between two pieces is put together before it is read)
      const text = new StringDecoder('utf8');
      body = /\r\ntransfer-encoding:\s*chunked/i.test(h) ? dechunker((t) => events(text.write(t))) : (x) => events(text.write(x));
      if (rest.length) body(rest);
    });
    sock.on('end', () => { if (!failed) end({ error: 'can\'t reach' }); });
    sock.on('close', () => { if (!failed) end({ error: 'can\'t reach' }); });
    sock.on('error', () => end({ error: 'can\'t reach' }));
    sock.write(`GET ${path} HTTP/1.1\r\nHost: ${u.host}\r\nAccept: text/event-stream\r\nAuthorization: ${auth}\r\n\r\n`);
  })();
  return { close: () => { ended = true; if (sock) sock.destroy(); } };
}

/** GET the car's values (every key of a car stat); with `after`, the server waits for newer ones (nowPath). */
const fetchNow = (cfg, after) => fetchJson(cfg, (u, c) => nowPath(u, c, after));
/** GET the Wall Connectors on the link (every key of a Wall Connector): { data: { items } } or { error }. */
const fetchWallConnectors = (cfg) => fetchJson(cfg, wallConnectorPath);

// ---- the keys
const esc = (t) => String(t ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

/** How old the values are, for the key's foot. */
function age(sec) {
  if (sec == null) return '';
  if (sec < 90) return 'now';
  if (sec < 5400) return `${Math.round(sec / 60)} min ago`;
  if (sec < 172800) return `${Math.round(sec / 3600)} h ago`;
  return `${Math.round(sec / 86400)} d ago`;
}

// the Instrument pack's colours
const INK = { bg: '#070B15', bg2: '#0B1120', line: '#1B2740', live: '#3FE0D0', text: '#E8EEF7', text2: '#A7B4C8', text3: '#8592A9', warm: '#F5B54A', danger: '#FF7A85' };
const STATE_INK = { Driving: '#3FE0D0', Charging: '#F5B54A', Parked: '#7FA8FF', Asleep: '#8C90F0' };

/** The big value and the small unit of a stat: { value, unit } ('—' without a value). */
function parts(s) {
  if (!s || s.value == null) return { value: '—', unit: '' };
  const text = String(s.text ?? s.value);
  const unit = String(s.unit || '');
  if (unit && unit !== '%' && text.endsWith(` ${unit}`)) return { value: text.slice(0, text.length - unit.length - 1), unit };
  return { value: text, unit: '' };
}

/**
 * The key's picture: the stat's name, its value big, its unit and age small. A `live` key (its values stream from the
 * car) says LIVE at its foot with a dot, filled or hollow by `pulse`, which flips each time its value changes, and a
 * full border: so a live key is told from one showing the logs' values, and its activity can be seen.
 */
function picture({ title, value, unit, foot, dim, warn, error, ink, live = false, pulse = false }) {
  const v = String(value);
  const size = v.length <= 3 ? 54 : v.length <= 5 ? 42 : v.length <= 7 ? 32 : v.length <= 9 ? 26 : 21;
  const color = error ? INK.danger : warn ? INK.warm : dim ? INK.text3 : ink || INK.text;
  const font = 'Inter, Segoe UI, Helvetica, Arial, sans-serif';
  const tsize = title.length > 13 ? 14 : title.length > 10 ? 16 : 18;
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
    <defs><linearGradient id="b" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${INK.bg2}"/><stop offset="1" stop-color="${INK.bg}"/></linearGradient></defs>
    <rect width="144" height="144" rx="20" fill="url(#b)"/>
    <rect x="2.5" y="2.5" width="139" height="139" rx="18" fill="none" stroke="${error ? INK.danger : warn ? INK.warm : dim ? INK.line : INK.live}" stroke-opacity="${dim || live ? 1 : 0.45}" stroke-width="${live ? 3 : 2}"/>
    <text x="72" y="31" text-anchor="middle" font-family="${font}" font-weight="600" font-size="${tsize}" fill="${dim ? INK.text3 : INK.live}">${esc(title)}</text>
    <text x="72" y="${unit ? 86 : 91}" text-anchor="middle" font-family="${font}" font-weight="600" font-size="${size}" fill="${color}">${esc(v)}</text>
    ${unit ? `<text x="72" y="111" text-anchor="middle" font-family="${font}" font-size="17" fill="${INK.text2}">${esc(unit)}</text>` : ''}
    ${live
    ? `<circle cx="53" cy="128.5" r="4.5" fill="${pulse ? INK.live : 'none'}" stroke="${INK.live}" stroke-width="1.6"/>
    <text x="62" y="133" font-family="${font}" font-weight="700" font-size="13" letter-spacing="1" fill="${INK.live}">LIVE</text>`
    : `<text x="72" y="133" text-anchor="middle" font-family="${font}" font-size="13" fill="${error ? INK.danger : INK.text3}">${esc(foot)}</text>`}
  </svg>`;
  return `data:image/svg+xml;charset=utf8,${encodeURIComponent(svg)}`;
}

/** A connector's name as a key's title: at most 14 characters. */
function fit(name) {
  const t = String(name || '').trim();
  return t.length > 14 ? `${t.slice(0, 13).trimEnd()}…` : t;
}

/** What a Wall Connector key draws, as words (as keyFace): `key` is { connector, value }, `last` the list's answer. */
function wallConnectorFace(cfg, key, last) {
  const value = WC_LABEL[key.value] ? key.value : 'power';
  const title = 'Wall Connector';
  if (!cfg.server || !cfg.token) return { title, value: 'Set up', unit: '', foot: 'open this key', warn: true };
  if (!serverAllowed(cfg.server)) return { title, value: '!', unit: '', foot: 'https only', error: true };
  if (!last) return { title, value: '…', unit: '', foot: '', dim: true };
  if (last.error) return { title, value: '!', unit: '', foot: last.error, error: true };
  const items = Array.isArray(last.data?.items) ? last.data.items : [];
  const want = String(key.connector || '').trim().toLowerCase();
  // no connector picked: the first on the link
  const d = want ? items.find((x) => x?.connector?.id === want || String(x?.connector?.name || '').trim().toLowerCase() === want) : items[0];
  if (!d) return { title, value: '!', unit: '', foot: want ? 'connector?' : 'no connector', error: true };
  const named = fit(d.connector?.name) || title;
  const s = d.stats?.[value];
  if (!s || s.value == null) return { title: named, value: '—', unit: '', foot: d.at_ms ? 'no value' : 'no data yet', dim: true };
  const p = parts(s);
  return { title: named, value: p.value, unit: p.unit, foot: age(d.age_s), dim: !!d.stale, ink: null };
}

/** What a key draws, as words: { title, value, unit, foot, dim, warn, error, ink } (its picture: picture()). */
function keyFace(cfg, stat, last) {
  const title = LABEL[stat] || stat;
  if (!cfg.server || !cfg.token) return { title, value: 'Set up', unit: '', foot: 'open this key', warn: true };
  if (!serverAllowed(cfg.server)) return { title, value: '!', unit: '', foot: 'https only', error: true };
  if (!last) return { title, value: '…', unit: '', foot: '', dim: true };
  if (last.error) return { title, value: '!', unit: '', foot: last.error, error: true };
  const d = last.data || {};
  const s = d.stats?.[stat];
  if (!s || s.value == null) return { title, value: '—', unit: '', foot: d.at_ms ? 'no value' : 'no data yet', dim: true };
  const p = parts(s);
  const live = d.live === true && !d.stale;
  return { title, value: p.value, unit: p.unit, foot: live ? 'LIVE' : age(d.age_s), dim: !!d.stale, ink: stat === 'state' ? STATE_INK[p.value] : null, live };
}

// watch: after each answer, ask again at once with its at_ms, and the server answers as soon as newer values come
// (or after WAIT_S): the keys show new data within a second of the server having it. A server that answers such a
// request at once with nothing newer (one from before waiting requests) is asked on the timer only. The Wall
// Connectors are not waited for: a waiting request asks for them too once the link's every has gone by since the last.
// live: one stream (openLive) for every car key while any is on the deck; its answers replace the requests for the
// car's values. It is opened again at once when the server ends it, after a pause (1 s, doubling to 30 s) when it
// fails, and not again for this link when the server has none (then the requests above, as before).
function createPlugin({ send, fetch = fetchNow, fetchWc = fetchWallConnectors, setTimer = setInterval, clearTimer = clearInterval, watch = false, now = Date.now, live = null, later = setTimeout }) {
  const DEFAULTS = { server: '', token: '', pin: '', units: '', car: '', every: 5 };
  let cfg = { ...DEFAULTS };
  const keys = new Map(); // context -> { wc: false, stat } | { wc: true, connector, value }
  let last = null; // { data } | { error }: the car's values
  let lastWc = null; // { data: { items } } | { error }: the link's Wall Connectors
  let lastWcAt = 0; // when lastWc was asked for
  let timer = null;
  let asking = null;
  let gen = 0; // the settings' version: an answer to older ones is not shown, and asked again
  let stream = null; // the open live stream: { close }
  let streaming = false; // it answered: the car's values come from it, not from requests
  let noLive = false; // this link's server has no live stream
  let pause = 1000; // before the next try after a failed one
  let retry = null;
  const drawn = new Map(); // context -> the picture last sent: a key is redrawn only when it changes
  const beat = new Map(); // context -> { value, pulse }: a live key's dot flips each time its value changes

  const keyOf = (action, settings) => (action === WC_ACTION
    ? { wc: true, connector: String(settings?.connector || ''), value: settings?.value || 'power' }
    : { wc: false, stat: settings?.stat || 'battery' });
  const any = (wc) => [...keys.values()].some((k) => k.wc === wc);

  function draw(context) {
    const k = keys.get(context);
    if (!k) return;
    const face = k.wc ? wallConnectorFace(cfg, k, lastWc) : keyFace(cfg, k.stat || 'battery', last);
    if (face.live) {
      const b = beat.get(context) || { value: null, pulse: false };
      const shown = `${face.value} ${face.unit}`;
      if (shown !== b.value) beat.set(context, { value: shown, pulse: !b.pulse });
      face.pulse = beat.get(context).pulse;
    } else beat.delete(context);
    const image = picture(face);
    if (drawn.get(context) === image) return;
    drawn.set(context, image);
    send({ event: 'setImage', context, payload: { image, target: 0 } });
  }
  function stopLive() {
    if (stream) stream.close();
    stream = null;
    streaming = false;
    if (retry) clearTimeout(retry);
    retry = null;
  }
  function startLive() {
    if (!live || stream || retry || noLive || !cfg.server || !cfg.token || !any(false)) return;
    const mine = gen;
    stream = live(cfg, {
      onNow: (data) => {
        if (mine !== gen) return;
        streaming = true;
        pause = 1000;
        last = { data };
        drawAll();
      },
      onEnd: (why) => {
        if (mine !== gen) return;
        stream = null;
        streaming = false;
        if (why?.old) { noLive = true; ask(); return; }
        if (why?.again) { startLive(); return; }
        if (why?.error) { last = { error: why.error }; drawAll(); }
        retry = later(() => { retry = null; startLive(); }, pause);
        pause = Math.min(30_000, pause * 2);
      }
    });
  }
  const drawAll = () => { for (const c of keys.keys()) draw(c); };
  function ask(waiting) {
    if (asking || !cfg.server || !cfg.token || !keys.size) return asking;
    const mine = gen;
    const after = waiting && Number.isFinite(last?.data?.at_ms) ? last.data.at_ms : undefined;
    const began = now();
    const wcDue = !waiting || !lastWc || began - lastWcAt >= Math.max(2, Math.min(300, Number(cfg.every) || 5)) * 1000;
    // one request for every car key (none while the live stream gives their values), one for every Wall Connector
    // key (none when there is no key of that kind)
    const cars = any(false) && !streaming ? Promise.resolve().then(() => fetch(cfg, after)).catch(() => ({ error: 'can\'t reach' })) : null;
    const wcs = any(true) && wcDue ? Promise.resolve().then(() => fetchWc(cfg)).catch(() => ({ error: 'can\'t reach' })) : null;
    asking = Promise.all([cars, wcs]).then(([r, w]) => {
      asking = null;
      if (mine !== gen) return ask(); // the link changed meanwhile: ask with the new one
      if (r) last = r;
      if (w) { lastWc = w; lastWcAt = began; }
      drawAll();
      // a key of the other kind came while this was asked: its values are asked for now
      if ((any(true) && !lastWc) || (any(false) && !last && !streaming)) return ask();
      // values: wait for the next ones, unless this server answered a waiting request at once with nothing newer
      const newer = after === undefined || (r?.data?.at_ms ?? -Infinity) > after;
      if (watch && !live && r?.data && any(false) && (newer || now() - began >= 1000)) setImmediate(() => ask(true));
      if (watch && live && noLive && r?.data && any(false) && (newer || now() - began >= 1000)) setImmediate(() => ask(true));
      return undefined;
    });
    return asking;
  }
  function schedule() {
    if (timer) clearTimer(timer);
    timer = null;
    if (!keys.size || !any(false)) stopLive();
    if (!keys.size) return;
    timer = setTimer(ask, Math.max(2, Math.min(300, Number(cfg.every) || 5)) * 1000);
    startLive();
    ask();
  }
  /** The key settings ask which connectors are on the link: answered with { connectors: [{ id, name }] } or { error }. */
  async function listConnectors(m) {
    let payload;
    if (!cfg.server || !cfg.token) payload = { error: 'no link' };
    else if (!serverAllowed(cfg.server)) payload = { error: 'https only' };
    else {
      const r = await Promise.resolve().then(() => fetchWc(cfg)).catch(() => ({ error: 'can\'t reach' }));
      payload = r.error ? { error: r.error } : { connectors: (r.data?.items || []).map((x) => ({ id: x?.connector?.id, name: x?.connector?.name })).filter((x) => x.id) };
    }
    send({ event: 'sendToPropertyInspector', action: m.action, context: m.context, payload });
  }
  function onMessage(m) {
    const { event, context, payload, action } = m || {};
    if (event === 'didReceiveGlobalSettings') {
      // (the whole settings each time: what is left out is not kept from before, a pin least of all)
      cfg = { ...DEFAULTS, ...(payload?.settings || {}) };
      gen++;
      stopLive();
      noLive = false;
      pause = 1000;
      last = null;
      lastWc = null;
      drawAll();
      schedule();
    } else if (event === 'willAppear') {
      keys.set(context, keyOf(action, payload?.settings));
      drawn.delete(context);
      draw(context);
      if (keys.size === 1) schedule(); else { startLive(); ask(); }
    } else if (event === 'willDisappear') {
      keys.delete(context);
      drawn.delete(context);
      if (!keys.size || !any(false)) schedule();
    } else if (event === 'didReceiveSettings') {
      keys.set(context, keyOf(action, payload?.settings));
      draw(context);
      startLive();
      // a key that needs values nothing asked for yet (it was set to a Wall Connector, or the other way)
      if (keys.get(context).wc ? !lastWc : !last) ask();
    } else if (event === 'keyDown') {
      // (a press while the stream is down tries it again at once)
      if (retry) { clearTimeout(retry); retry = null; pause = 1000; }
      startLive();
      ask();
    } else if (event === 'sendToPlugin' && payload?.request === 'connectors') {
      listConnectors(m);
    }
  }
  return { onMessage, ask, stop: () => { if (timer) clearTimer(timer); stopLive(); } };
}

if (require.main === module) {
  const port = arg('port');
  const uuid = arg('pluginUUID');
  const registerEvent = arg('registerEvent');
  let plugin = null;
  const sd = streamDeckSocket(port, {
    onOpen: () => {
      sd.send({ event: registerEvent, uuid });
      sd.send({ event: 'getGlobalSettings', context: uuid });
    },
    onMessage: (m) => plugin.onMessage(m),
    onClose: () => process.exit(0)
  });
  plugin = createPlugin({ send: sd.send, watch: true, live: openLive });
}

module.exports = { createPlugin, openLive, livePath, sseReader, dechunker, fetchNow, fetchWallConnectors, nowPath, wallConnectorPath, wallConnectorFace, fit, answerError, pinMatches, parts, keyFace, picture, age, streamDeckSocket };
