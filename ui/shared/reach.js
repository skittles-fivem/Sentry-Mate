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
//   rhAddress(text, port)     { host, port } of a typed name or address (with or without a port), or null ({ loopback:
//                             true }: this machine itself too)
//   rhUrl(scheme, at, path)   "scheme://host:port/path" of an { host, port } (an IPv6 address in brackets), or null
//   rhGuess(where)            { sure, assumed, how, at, inside, web, port, choices }: see below
//   rhHint(host, { car })     what to know about a name or address given to another device, or null (car: the device is
//                             in a car, which drives away)

const LOOP = /^(127\.|0\.0\.0\.0$|::1?$|::ffff:(127\.|7f[0-9a-f]{2}:))/;
const bare = (h) => String(h ?? '').trim().toLowerCase().replace(/^\[(.*)\]$/, '$1').replace(/\.$/, '');

export function rhLoopback(host) {
  const h = bare(host);
  // (docker.internal: the names Docker gives the machine its containers run on, for the containers alone)
  return !h || h === 'localhost' || h === 'localhost.localdomain' || /\.(localhost|docker\.internal)$/.test(h) || LOOP.test(h);
}

/** The names and addresses of Tailscale and NetBird: they reach this server only from devices on that network. */
const overVpn = (h) => /\.(ts\.net|netbird\.(cloud|selfhosted))$/.test(h) || /^fd7a:115c:a1e0:/.test(h) || (/^100\.(\d+)\.\d+\.\d+$/.test(h) && (Number(h.split('.')[1]) & 0xc0) === 64);

export function rhAddress(text, port, { loopback = false } = {}) {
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
  // another device is to use it: a name or address of this machine is no use to it (but to a program on it: loopback)
  if (!host || (rhLoopback(host) && !loopback)) return null;
  if (host.includes(':')) return /^[0-9a-f:.]+$/.test(host) ? { host, port: p } : null;
  // (all digits at the end: an IPv4 address, whole, not one half typed)
  if (/(^|\.)\d+$/.test(host)) return /^\d{1,3}(\.\d{1,3}){3}$/.test(host) && host.split('.').every((n) => n <= 255) ? { host, port: p } : null;
  return host.length <= 253 && /^[a-z0-9_]([a-z0-9_-]*[a-z0-9])?(\.[a-z0-9_]([a-z0-9_-]*[a-z0-9])?)*$/.test(host) ? { host, port: p } : null;
}

export function rhUrl(scheme, at, path = '') {
  if (!at?.host || !at.port) return null;
  return `${scheme}://${at.host.includes(':') ? `[${at.host}]` : at.host}:${at.port}${path}`;
}

/** "host" or "host:port" with the port a browser leaves out put back. */
const whole = (host, dflt) => { const a = rhAddress(host, dflt); return a && `${a.host} ${a.port}`; };

/**
 * Where another device reaches this server. where: { location (hostname, port, protocol), network (the answer of GET
 * /network, or null), kind: 'web' (the broker and the pages, on the web port) or 'upload', inside: the port of the kind
 * inside the server when `network` can't say it }.
 *   how      'direct' (opened straight at the server), 'proxy', 'vpn', 'local' (on the server itself), 'mapped' (the
 *            upload port, with the web port known to be another one outside: this one probably is too) or 'unknown'
 *   sure     only for 'direct': `at` is the address, and for 'web' its port too
 *   assumed  sure of the address alone: the port of `at` is the one inside the server, and nothing here proves that it
 *            is the same outside ('upload'). The page shows it and asks
 *   at       { host, port } when sure, else null
 *   inside   the kind's port inside the server
 *   web      the web port inside the server, or null when it is not known
 *   port     the port to go with a name typed without one, or null: it must be typed too
 *   choices  the other likely ones: [{ host, port, why }]
 */
export function rhGuess({ location: loc, network, kind = 'web', inside: told = null }) {
  const inPort = (purpose) => network?.inbound?.find((x) => x.purpose === purpose)?.port || null;
  const dflt = loc?.protocol === 'http:' ? 80 : 443;
  const page = { host: bare(loc?.hostname), port: Number(loc?.port) || dflt };
  const web = inPort('web'), up = kind === 'upload';
  const inside = inPort(kind) || told || (up ? 10100 : page.port);
  const seen = network?.reached || null;
  const remapped = !!web && page.port !== web;
  let how = 'direct';
  if (rhLoopback(page.host)) how = 'local';
  else if (!seen) how = 'unknown';
  // a proxy says so in its headers, or asks the server by another name than the browser did
  else if (seen.proxied || whole(seen.host, dflt) !== `${page.host} ${page.port}`) how = 'proxy';
  else if (overVpn(page.host)) how = 'vpn';
  // a browser straight at the server speaks HTTP/2; a proxy that says nothing speaks HTTP/1.1 to it. And the port of
  // plain HTTPS in front of another one is as likely a silent proxy as a port mapping
  else if (!seen.http2 || (remapped && !loc?.port)) how = 'unknown';
  else if (up && remapped) how = 'mapped';
  const sure = how === 'direct';
  const at = sure ? { host: page.host, port: up ? inside : page.port } : null;
  const choices = [];
  const add = (host, port, why) => {
    const a = rhAddress(host.includes(':') ? `[${host}]` : host, port);
    if (a && !(at && a.host === at.host && a.port === at.port) && !choices.some((c) => c.host === a.host && c.port === a.port)) choices.push({ ...a, why });
  };
  // the ports this kind may have outside: the page's own, when nothing stands in front of the server, and the inside one
  const ports = !up && remapped && how !== 'proxy' ? [page.port, inside] : [inside];
  if (!sure && how !== 'local') {
    const why = { proxy: 'the proxy’s address: works only if it runs on the same machine', vpn: 'the VPN address you are using: only for a device on that VPN',
      mapped: 'if the upload port is not mapped', unknown: 'the address you are using' }[how];
    for (const p of how === 'vpn' && !up ? [page.port] : ports) add(page.host, p, why);
  }
  for (const n of network?.certificate?.names || []) for (const p of sure && !up ? [page.port] : ports) add(bare(n), p, 'named in this server’s certificate: may be an old address');
  // (a port known to be another one outside is never filled in: the inside one can be another server there)
  return { sure, assumed: sure && up, how, at, inside, web, port: sure ? at.port : remapped && how !== 'proxy' ? null : inside, choices };
}

const PRIVATE = /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|169\.254\.|f[cd][0-9a-f]{2}:|fe[89ab][0-9a-f]:)/;

/** What a person should know about a name or address they give another device, or null. car: the device is in a car, so
 * an address that works at home alone means no commands anywhere else. */
export function rhHint(host, { car = false } = {}) {
  const h = bare(host);
  if (!h) return null;
  if (overVpn(h)) return 'Works only for devices on the same VPN.';
  const home = h.endsWith('.local') || !/[.:]/.test(h), near = home || PRIVATE.test(h);
  const said = home ? 'Works on your home network only, and some devices can’t find a name like this one. If yours doesn’t connect, use this server’s IP address.'
    : near ? 'Works for devices on the same network. If you are connected over a VPN now, use this server’s address on your home network instead.'
      : !h.includes(':') && /[a-z]/.test(h) ? 'This is a name, so the other device must be able to find it. If it doesn’t connect, use this server’s IP address.' : null;
  if (!car || !near) return said;
  return `With this address commands work only while the car is on your home network. To send them when the car is away, put the Sentry USB on a VPN that reaches this server, or use an address that reaches it from the internet. ${home ? 'Some devices can’t find a name like this one: if it doesn’t connect, use this server’s IP address.' : ''}`.trim();
}
