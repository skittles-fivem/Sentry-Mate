// Sentry Mate shared module: wallconnector.js (the Tesla Wall Connector, Gen 3: its words and rules).
// Canonical source: ui/shared/wallconnector.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// The server reads a Wall Connector over its own local HTTP API (four GETs: vitals, lifetime, version, wifi_status),
// for admins only, and shows its figures on the car's Charging now card and on a charge's page. Pure data and
// functions (no DOM): the Settings section, the Charging now block and the charge page share these words, so
// every pack says the same things.
//
//   WC_BASE, WC_SOURCE      the API address, and the label of its data ("Data from the Wall Connector")
//   WC_STATE                { state: [word, tone, what it means] } for status.state
//   WC_ERRORS               { code: words } for the codes of a test and of a last error
//   WC_NOTE                 the plain-HTTP, nothing-is-sent note
//   wcErrorText(e)          the words of an { code, message } error
//   wcHostProblem(text)     what is wrong with a typed address or name, or null (the server checks it too)
//   wcHeadline(items)       [word, tone] for the section's head
//   wcSignal(wifi)          [word, tone] for a Wi-Fi reading, or null
//   wcEvse(code)            the words for vitals.evse_state
//   wcPercent(fraction)     0.91 -> 91 (an efficiency as a number of percent), or null
//   wcPaceText(status)      how often it is read
//   wcCarsText(ids, nameOf) "Atlas", "Atlas and Comet", or "whichever car charges there"

export const WC_BASE = 'integrations/wall-connectors';
export const WC_SOURCE = 'Data from the Wall Connector';

// [word, tone, what it means]
export const WC_STATE = {
  checking: ['Checking', 'plain', 'Just added: the server is asking it for its version.'],
  ok: ['Reading', 'live', 'It answers; its readings are kept.'],
  paused: ['Paused', 'plain', 'An admin paused it: nothing is asked of it until it is resumed. The history already stored stays.'],
  no_api: ['No API', 'warm', 'It answers with 404: a Gen 2 Wall Connector has no API, so it cannot be read. Only a Gen 3 Wall Connector can.'],
  unreachable: ['Not reachable', 'warm', 'It did not answer. Check that it is on, on this network, and its address. The server tries again by itself.'],
  error: ['Not read', 'warm', 'It answers, but not as a Wall Connector should. The server tries again by itself.'],
};

export const WC_ERRORS = {
  no_api: 'It answered with 404: a Gen 2 Wall Connector has no API, so it cannot be read. Only a Gen 3 Wall Connector (the one with its own Wi-Fi and a web page of its own) can.',
  not_local: 'That address is not on your local network. The server reads a Wall Connector on the local network only, never over the internet.',
  timeout: 'It did not answer in time. Check that it is on and on the same network, and the address.',
  connect: 'The connection was refused, or the address cannot be reached. Check that it is on and the address is right.',
  no_host: 'That name did not turn into an address. Try its IP address instead.',
  not_json: 'It answered with something that is not a Wall Connector reading.',
  bad_json: 'It answered with something that is not a Wall Connector reading.',
  redirect: 'It sent the server somewhere else (a redirect), which a Wall Connector does not do. Check the address.',
  too_large: 'It answered with far more than a Wall Connector sends. Check the address.',
  host_taken: 'A Wall Connector at that address is added already.',
  no_such_wall_connector: 'This Wall Connector is not here any more: another admin may have removed it. The page now shows the ones there are.',
  stale: 'Someone else changed this a moment ago, so nothing was saved. The page now shows their change: make yours again if it is still needed.',
  version_conflict: 'Someone else changed this a moment ago, so nothing was saved. The page now shows their change: make yours again if it is still needed.',
};

export const WC_NOTE = 'Read over plain HTTP on your local network only: a Wall Connector speaks no HTTPS, and nothing is ever sent beyond your own network. It has no password and no token, so none is stored and none is sent. The server makes four GET requests (vitals, lifetime, version, wifi_status) and never anything that changes the Wall Connector.';

/** The words of an error `{ code, message }` (a test's `error`, a connector's `last_error`, an ApiError). */
export function wcErrorText(e) {
  if (!e) return '';
  return WC_ERRORS[e.code] || e.message || String(e.code || '');
}

/** What is wrong with an address or name typed in, or null. The server checks it again. */
export function wcHostProblem(text) {
  const v = String(text ?? '').trim();
  if (!v) return 'Type the Wall Connector\'s IP address or its name on your network.';
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(v)) return 'Type the address only, without http:// (it is always read over plain HTTP).';
  if (/[/?#\s@]/.test(v)) return 'Type the address or name only: no path, spaces or @.';
  if (/^[^[\]]*:\d+$/.test(v) && !/^[0-9a-f:]+$/i.test(v)) return 'Type the address without a port: a Wall Connector answers on port 80.';
  if (v.length > 253) return 'That is too long for an address.';
  return null;
}

/** [word, tone] of the section's head. */
export function wcHeadline(items) {
  const list = items || [];
  if (!list.length) return ['Off until one is added', 'plain'];
  const reading = list.filter((c) => c.status?.state === 'ok').length;
  const bad = list.filter((c) => ['no_api', 'unreachable', 'error'].includes(c.status?.state)).length;
  if (bad && !reading) return [bad === 1 ? 'Problem' : `${bad} problems`, 'warm'];
  if (reading) return [`Reading ${reading === 1 ? 'one' : reading}`, bad ? 'warm' : 'live'];
  if (list.every((c) => c.paused || c.status?.state === 'paused')) return ['Paused', 'plain'];
  return ['Checking', 'plain'];
}

/** [word, tone] of a Wi-Fi reading, or null when there is none. */
export function wcSignal(wifi) {
  if (!wifi) return null;
  if (wifi.connected === false) return ['Not connected', 'warm'];
  const p = wifi.signal_strength_pct;
  if (p == null) return ['Connected', 'plain'];
  return p >= 70 ? ['Strong', 'live'] : p >= 45 ? ['Fair', 'plain'] : ['Weak', 'warm'];
}

const EVSE = { 1: 'Ready', 4: 'Car plugged in, not charging', 11: 'Charging' };
/** The words for `vitals.evse_state`. */
export const wcEvse = (code) => (code == null ? null : EVSE[code] || `State ${code}`);

/** An efficiency the API gives as a fraction (0.91) as a number of percent (91), or null. */
export const wcPercent = (fraction) => (fraction == null || !Number.isFinite(fraction) ? null : Math.round(fraction * 1000) / 10);

/** How often a connector is read: "every 5 s while a car is plugged in", "every minute". */
export function wcPaceText(status) {
  const s = status?.pace_s;
  if (!s) return 'not read now';
  return s < 60 ? `every ${s} s (a car is plugged in)` : s === 60 ? 'every minute (nothing plugged in)' : `every ${Math.round(s / 60)} min`;
}

/** The cars of a connector in words. */
export function wcCarsText(ids, nameOf = (x) => x) {
  const list = (ids || []).map((x) => nameOf(x));
  if (!list.length) return 'Whichever car charges there';
  if (list.length === 1) return list[0];
  return `${list.slice(0, -1).join(', ')} and ${list[list.length - 1]}`;
}

/** The body of a POST/PATCH from a draft `{ name, host, cars, place }` (trimmed; no cars: whichever charges there). */
export function wcBody(d) {
  return { name: String(d.name ?? '').trim(), host: String(d.host ?? '').trim(), cars: [...(d.cars || [])], place: d.place || null };
}

/** The fields of a draft that differ from a saved connector (for a PATCH), by `wcBody`'s names. */
export function wcChanges(c, d) {
  const b = wcBody(d);
  const out = {};
  if (b.name !== c.name) out.name = b.name;
  if (b.host !== c.host) out.host = b.host;
  if ([...b.cars].sort().join(',') !== [...(c.cars || [])].sort().join(',')) out.cars = b.cars;
  if ((b.place || null) !== (c.place || null)) out.place = b.place;
  return out;
}
