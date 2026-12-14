// Sentry Mate shared module: reach.js (the address another device reaches this server at).
// Canonical source: ui/shared/reach.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// The CAN Bridge and the Sentry USB are given an address of this server to type in. The server can't know it: it is in
// a container, behind a port mapping or a proxy, and its certificate may name an old address. What is known is where
// the browser opened this page, and whether the request arrived as the browser sent it (GET /network, `reached`). A
// page opened straight at the server proves its address and port. Opened through a proxy, over a VPN or on the server
// itself it proves nothing for another device: then nothing is guessed, and the likely ones are offered to choose
// from. Pure data and functions (no DOM).
//
//   rhLoopback(host)          whether a name or address is this machine itself
//   rhAddress(text, port)     { host, port } of a typed name or address (with or without a port), or null
//   rhUrl(scheme, at, path)   "scheme://host:port/path" of an { host, port } (an IPv6 address in brackets), or null
//   rhGuess(where)            { sure, how, at, mapped, choices }: see below
//   rhHint(host)              what to know about a name some devices can't look up, or null

const LOOP = /^(127\.|0\.0\.0\.0$|::1?$|::ffff:127\.)/;
const bare = (h) => String(h ?? '').trim().toLowerCase().replace(/^\[(.*)\]$/, '$1').replace(/\.$/, '');

export function rhLoopback(host) {
  const h = bare(host);
  return !h || h === 'localhost' || h.endsWith('.localhost') || LOOP.test(h);
}

/** Tailscale's names and addresses: they reach this server only from devices on that network. */
const overVpn = (h) => /\.ts\.net$/.test(h) || /^fd7a:115c:a1e0:/.test(h) || (/^100\.(\d+)\.\d+\.\d+$/.test(h) && (Number(h.split('.')[1]) & 0xc0) === 64);

export function rhAddress(text, port) {
  let host = String(text ?? '').trim().replace(/^[a-z][a-z0-9+.-]*:\/\//i, '').replace(/[/?#].*$/, '');
  let p = Number(port) || null;
  const v6 = /^\[([0-9a-f:.]+)\](?::(\d{1,5}))?$/i.exec(host);
  if (v6) { host = v6[1]; if (v6[2]) p = Number(v6[2]); } else if ((host.match(/:/g) || []).length === 1) {
    const i = host.indexOf(':');
    p = /^\d{1,5}$/.test(host.slice(i + 1)) ? Number(host.slice(i + 1)) : null;
    host = host.slice(0, i);
  }
  if (!p || p > 65535) return null;
  host = bare(host);
  // another device is to use it: a name or address of this machine is no use to it
  if (rhLoopback(host)) return null;
  if (host.includes(':')) return /^[0-9a-f:.]+$/.test(host) ? { host, port: p } : null;
  return host.length <= 253 && /^[a-z0-9_]([a-z0-9_-]*[a-z0-9])?(\.[a-z0-9_]([a-z0-9_-]*[a-z0-9])?)*$/.test(host) ? { host, port: p } : null;
}

export function rhUrl(scheme, at, path = '') {
  if (!at?.host || !at.port) return null;
  return `${scheme}://${at.host.includes(':') ? `[${at.host}]` : at.host}:${at.port}${path}`;
}

/** "host" or "host:port" with the port a browser leaves out put back. */
const whole = (host, dflt) => { const a = rhAddress(host, dflt); return a && `${a.host} ${a.port}`; };

/**
 * Where another device reaches this server. where: { location (hostname, host, port, protocol), network (the answer of
 * GET /network, or null), kind: 'web' (the broker, on the web port) or 'upload' }.
 *   sure     this page was opened straight at the server: `at` is its address and port
 *   how      'direct', 'proxy', 'vpn', 'local' (on the server itself) or 'unknown'
 *   at       { host, port } when sure, else null
 *   port     the port to go with a name typed without one
 *   mapped   (upload) the web port is another one outside than inside: the upload port may be too
 *   choices  when not sure: [{ host, port, why }], the likely ones, to choose from
 */
export function rhGuess({ location: loc, network, kind = 'web' }) {
  const inside = (purpose) => network?.inbound?.find((x) => x.purpose === purpose)?.port || null;
  const dflt = loc?.protocol === 'http:' ? 80 : 443;
  const page = { host: bare(loc?.hostname), port: Number(loc?.port) || dflt };
  const web = inside('web'), upload = inside('upload') || 10100;
  const own = kind === 'upload' ? upload : web || page.port;
  const seen = network?.reached || null;
  const mapped = !!web && page.port !== web;
  let how = 'direct';
  if (rhLoopback(page.host)) how = 'local';
  else if (!seen) how = 'unknown';
  // a proxy says so in its headers, or asks the server by another name than the browser did
  else if (seen.proxied || whole(seen.host, dflt) !== `${page.host} ${page.port}`) how = 'proxy';
  // the port of plain HTTPS in front of another one: a proxy that says nothing, as likely as a port mapping
  else if (mapped && !loc?.port) how = 'unknown';
  else if (overVpn(page.host)) how = 'vpn';
  const at = { host: page.host, port: kind === 'upload' ? upload : page.port };
  if (how === 'direct') return { sure: true, how, at, port: at.port, mapped: kind === 'upload' && mapped, choices: [] };
  const choices = [];
  const add = (host, port, why) => { const a = rhAddress(host.includes(':') ? `[${host}]` : host, port); if (a && !choices.some((c) => c.host === a.host && c.port === a.port)) choices.push({ ...a, why }); };
  for (const n of network?.certificate?.names || []) add(bare(n), own, 'named in this server’s certificate');
  if (how === 'vpn') add(page.host, at.port, 'the VPN address you are using: only for a device on that VPN');
  else if (how !== 'local') {
    if (how === 'unknown') add(page.host, at.port, 'the address you are using');
    add(page.host, own, 'the address you are using, with Sentry Mate’s own port');
  }
  return { sure: false, how, at: null, port: own, mapped: false, choices };
}

export function rhHint(host) {
  const h = bare(host);
  if (!h || h.includes(':')) return null;
  return h.endsWith('.local') || !h.includes('.') ? 'Some devices can’t find a name like this one. If yours doesn’t connect, use this server’s IP address instead.' : null;
}
