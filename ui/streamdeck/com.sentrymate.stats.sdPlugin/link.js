// The link an admin makes in Sentry Mate (Settings: Integrations, Stream Deck), read by the key settings (pi.js, in
// Stream Deck's browser) and the plugin (bin/plugin.js, Node): https://<server>/api/v1/deck/now?token=…&pin=cert:…
//
// HTTPS only: the token never goes over plain HTTP. The one exception is this computer itself (http://127.0.0.1 or
// http://[::1]), where nothing crosses a network. The pin is the SHA-256 of the server's own certificate
// (pin=cert:<64 hex>); a link without one is for a certificate this computer already trusts.

var DECK_PATH = '/api/v1/deck/now';
// The Wall Connector readings of the same link (the same token, the same server).
var DECK_WALL_CONNECTOR_PATH = '/api/v1/deck/wall-connector';
// The car's values as a stream: an answer each time a value changes (while the car's live link streams, as each CAN
// frame comes). The same token.
var DECK_LIVE_PATH = '/api/v1/deck/live';

/** Whether a URL's host is this computer by its address (127.0.0.1 or ::1; not a name that may resolve elsewhere). */
function isLoopback(hostname) {
  var host = String(hostname || '').replace(/^\[|\]$/g, '').toLowerCase();
  return host === '127.0.0.1' || host === '::1';
}

/** { kind: 'cert', fp } of a pin (cert:<SHA-256 hex>, colons allowed), or null when it is not one. */
function pinOf(text) {
  var m = /^cert:((?:[0-9a-f]{2}:?){31}[0-9a-f]{2})$/i.exec(String(text || '').trim());
  return m ? { kind: 'cert', fp: m[1].replace(/:/g, '').toLowerCase() } : null;
}

/**
 * A pasted link as { server, token, pin }, or { error } with a short reason (shown in the key settings and on the
 * keys): 'not a link', 'https only', 'no token', 'bad pin'.
 */
function fromLink(text) {
  var u;
  try { u = new URL(String(text || '').trim()); } catch (e) { return { error: 'not a link' }; }
  if (u.protocol !== 'https:' && !(u.protocol === 'http:' && isLoopback(u.hostname))) {
    return { error: u.protocol === 'http:' ? 'https only' : 'not a link' };
  }
  var token = (u.searchParams.get('token') || '').trim();
  if (!token) return { error: 'no token' };
  var pinText = (u.searchParams.get('pin') || '').trim();
  var pin = pinText ? pinOf(pinText) : null;
  if (pinText && !pin) return { error: 'bad pin' };
  return { server: u.origin, token: token, pin: pin ? 'cert:' + pin.fp : '' };
}

/** Whether a saved server address may be sent the token: https, or http to this computer only. */
function serverAllowed(server) {
  var u;
  try { u = new URL(String(server || '').trim()); } catch (e) { return false; }
  return u.protocol === 'https:' || (u.protocol === 'http:' && isLoopback(u.hostname));
}

/** The link again, from saved settings (the key settings show it). */
function toLink(cfg) {
  if (!cfg || !cfg.server || !cfg.token) return '';
  return cfg.server + DECK_PATH + '?token=' + encodeURIComponent(cfg.token) + (cfg.pin ? '&pin=' + cfg.pin : '');
}

var DECK_LINK = { DECK_PATH: DECK_PATH, DECK_WALL_CONNECTOR_PATH: DECK_WALL_CONNECTOR_PATH, DECK_LIVE_PATH: DECK_LIVE_PATH, isLoopback: isLoopback, pinOf: pinOf, fromLink: fromLink, serverAllowed: serverAllowed, toLink: toLink };
if (typeof window !== 'undefined') window.DECK_LINK = DECK_LINK;
if (typeof module !== 'undefined' && module.exports) module.exports = DECK_LINK;
