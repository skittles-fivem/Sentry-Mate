// Sentry Mate shared module: mqttbroker.js (the built-in MQTT broker: its words and rules).
// Canonical source: ui/shared/mqttbroker.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// The server's own MQTT broker, over TLS on the web port, for the CAN Bridge app and Sentry USB (docs/ui-api.md,
// "Integrations: Built-in MQTT broker"). Pure data and functions (no DOM).
//
//   MB_BASE                 the API address
//   MB_ACCESS               { access: [label, what it may do] }
//   MB_DEFAULT              the default prefixes: a bridge's, a reader's
//   mbPrefixProblem(text)   what is wrong with a topic prefix (Sentry USB's rule, and never car control's), or null
//   mbOverlap(a, b)         whether two prefixes share topics (one is the other or under it)
//   mbCarPrefixProblem(t, { cars, bridges })   the same for a car's prefix (any prefix, not sentrymate itself, no
//                           overlap with the other cars' or the bridges'), or null
//   mbHereHost(hostname)    the host the page was opened at, unless a loopback one, or null
//   mbAtHere(address, hostname)   an address the server gave with the host the page was opened at in it, where there is one
//   mbUrl(scheme, host, port)   "mqtts://host:port" (an IPv6 address in brackets), or null
//   mbPin(sha256)           the pin as Sentry USB shows it ("AB:CD:..." upper case), or null
//   mbPinHex(sha256)        the pin as 64 hex digits (the CAN Bridge app takes any form), or null
//   mbTopics(prefix)        the topics of a prefix in the CAN Bridge's layout, for a preview
//   mbAccessText(login, carName)   what a login may do, in words (carName: the name of a car-control login's car)
//   mbManaged(login)        whether car control made the login (kind carlink): shown, never changed here
//   mbClientsText(n)        "2 clients connected"
//   mbErrorText(e)          the words of an error of these routes
//   mbUsbPrefixHint(usb)    the line under Sentry USB's prefix: the others it may read, or that it may read none

export const MB_BASE = 'integrations/mqtt-broker';

export const MB_ACCESS = {
  bridge: ['Publish and read under its prefix', 'For the CAN Bridge app: it publishes its signals and status under its prefix, and may read them back.'],
  read: ['Read only', 'For Sentry USB: it reads under its prefixes and publishes nothing.'],
};

export const MB_DEFAULT = { bridge: 'canbridge', read: ['sentrymate'] };

const PREFIX_RE = /^[A-Za-z0-9_\-/]{1,64}$/;

/**
 * Sentry USB's prefix rule: 1 to 64 of A-Z a-z 0-9 _ - /, not starting or ending with /, no empty level; and not
 * sentrymate-cmd or under it (car control's own topics).
 */
export function mbPrefixProblem(text) {
  const p = String(text ?? '').trim();
  if (!p) return 'Type a topic prefix, such as sentrymate/red-car.';
  if (!PREFIX_RE.test(p)) return 'A prefix is at most 64 characters of A-Z a-z 0-9 _ - and /.';
  if (p.startsWith('/') || p.endsWith('/') || p.includes('//')) return 'A prefix does not start or end with /, and has no empty level.';
  if (p.split('/')[0] === 'sentrymate-cmd') return 'sentrymate-cmd is kept for car control: choose another prefix.';
  return null;
}

/** Whether two prefixes share topics: one is the other, or under it. */
export function mbOverlap(a, b) {
  const within = (x, y) => x === y || x.startsWith(`${y}/`);
  return within(String(a), String(b)) || within(String(b), String(a));
}

/**
 * The read-only logins (of `logins`, as the broker lists them) that read under `prefix` but not under `before`: the
 * ones a car moved from `before` to `prefix` is newly handed to. Their names.
 */
export function mbNewReaders(logins, prefix, before = null) {
  const reads = (l, p) => p != null && (l.read || []).some((q) => mbOverlap(p, q));
  return (logins || []).filter((l) => l.access === 'read' && reads(l, prefix) && !reads(l, before)).map((l) => l.name);
}

/** Levels of a car's prefix at most (its topics, <prefix>/json/<signal>, stay within the broker's 16). */
export const MB_CAR_LEVELS = 14;

/**
 * A car's prefix: any prefix by Sentry USB's rule (at most 14 levels), not sentrymate itself, and overlapping
 * (one within the other) none of `others.cars` (the other cars' prefixes) and `others.bridges` (the bridge logins').
 */
export function mbCarPrefixProblem(text, others = {}) {
  const p = String(text ?? '').trim();
  const bad = mbPrefixProblem(p);
  if (bad) return bad;
  if (p.split('/').length > MB_CAR_LEVELS) return `A car's prefix has at most ${MB_CAR_LEVELS} levels.`;
  if (p === 'sentrymate') return 'sentrymate itself holds every car\'s own prefix (sentrymate/<car>): choose another prefix.';
  const car = (others.cars || []).find((q) => mbOverlap(p, q));
  if (car) return `Another car is under ${car}: two cars' prefixes never overlap (one within the other).`;
  const bridge = (others.bridges || []).find((q) => mbOverlap(p, q));
  if (bridge) return `A bridge login publishes under ${bridge}: choose a prefix outside it.`;
  return null;
}

/** The host a page was opened at, when another device could reach the server by it (not a loopback name). */
export function mbHereHost(hostname) {
  const h = String(hostname ?? '').trim().toLowerCase();
  if (!h || h === 'localhost' || h.endsWith('.localhost') || h.startsWith('127.') || h === '[::1]' || h === '::1') return null;
  return h;
}

/**
 * An address the server gave for another device to use (`scheme://host:port/path`), with the host this page was opened
 * at in place of the server's: the server takes its own from its certificate, whose first name may be an old address
 * (a server moved since). As given when the page was opened at a loopback address, or with none given.
 */
export function mbAtHere(address, hostname) {
  const here = mbHereHost(hostname);
  const m = /^([a-z][a-z0-9+.-]*:\/\/)(?:\[[^\]]*\]|[^/:?#]*)(.*)$/i.exec(String(address ?? ''));
  if (!here || !m) return address ?? null;
  return `${m[1]}${here.includes(':') && !here.startsWith('[') ? `[${here}]` : here}${m[2]}`;
}

/** An address to paste: `scheme://host:port`, an IPv6 address in brackets; null without a host or port. */
export function mbUrl(scheme, host, port) {
  if (!host || port == null) return null;
  const h = String(host);
  const name = h.includes(':') && !h.startsWith('[') ? `[${h}]` : h;
  return `${scheme}://${name}:${port}`;
}

const hexOf = (sha) => String(sha ?? '').replace(/[^0-9a-fA-F]/g, '').toLowerCase();

/** The pin as colon hex, upper case (as Sentry USB shows it); null unless 64 hex digits. */
export function mbPin(sha256) {
  const x = hexOf(sha256);
  return x.length === 64 ? x.toUpperCase().match(/../g).join(':') : null;
}

/** The pin as 64 hex digits, lower case; null unless 64 hex digits. */
export function mbPinHex(sha256) {
  const x = hexOf(sha256);
  return x.length === 64 ? x : null;
}

/** The topics of a prefix in the CAN Bridge's layout (what Sentry USB reads first). */
export function mbTopics(prefix) {
  const p = String(prefix || 'sentrymate/<car>');
  return [
    [`${p}/status`, 'Retained: the stream\'s counters every 10 s, "offline" once it stops'],
    [`${p}/json/BMSminPackTemperature`, 'The pack\'s lowest temperature: { name, message, bus, value, unit, label, ts }'],
    [`${p}/json/BMSmaxPackTemperature`, 'The pack\'s highest temperature'],
    [`${p}/json/<Signal>`, 'Every other signal, the same shape'],
    [`${p}/signal/<Signal>`, 'The value as text (or its DBC name)'],
  ];
}

/** Whether car control made a login (for a paired Sentry USB): the broker's page shows it and changes nothing of it. */
export const mbManaged = (l) => l?.kind === 'carlink';

/** What a login may do, in words. */
export function mbAccessText(l, carName = null) {
  if (!l) return '';
  if (mbManaged(l)) return `Car control of ${carName || l.car || 'a car'} only: it gets that car's commands and answers them`;
  if (l.access === 'bridge') return `Publish and read under ${l.prefix || MB_DEFAULT.bridge}`;
  const list = (l.read && l.read.length ? l.read : MB_DEFAULT.read).join(', ');
  return `Read only under ${list}`;
}

export const mbClientsText = (n) => (n ? `${n} ${n === 1 ? 'client' : 'clients'} connected` : 'No client connected');

const ERRORS = {
  mqtt_broker_off: 'Turn the built-in MQTT broker on first.',
  no_such_login: 'That login is not there any more: the page was read again.',
  stale_version: 'Someone changed the broker meanwhile: the page was read again. Make your change once more.',
  moved: 'This server\'s data moved to another server: its broker is off here.',
  not_allowed: 'Only an admin who sees every car can read or change the built-in MQTT broker.',
  car_control_login: 'Car control made this login: it is changed and removed there, not here.',
};

/**
 * The hint under Sentry USB's topic prefix (`paste.sentry_usb`): a warning when its read-only login may read none of
 * the prefixes there are (pasted, its subscription would be refused), else the other prefixes it may read; or null.
 */
export function mbUsbPrefixHint(usb) {
  if (!usb) return null;
  if (usb.username && usb.prefix_readable === false) {
    return 'The read-only login may not read this prefix: remove it and add one whose prefixes include it.';
  }
  const others = (usb.prefixes || []).filter((p) => p !== usb.prefix);
  return others.length ? `or ${others.join(', ')}` : null;
}

/** The words of an error of these routes. */
export function mbErrorText(e) {
  if (!e) return '';
  return ERRORS[e.code] || e.message || 'It did not work. Try again.';
}
