// The Stream Deck link's rules and words, shared by every pack (Settings: Integrations, Stream Deck): a read-only
// link with its own token for the cars an admin picks, and the plugin that shows those cars' values on Stream Deck
// keys. API: GET/POST/DELETE integrations/stream-deck, GET integrations/stream-deck/plugin (docs/ui-api.md,
// "Stream Deck"). The token is answered once, when the link is made; the server keeps only its SHA-256.

export const DECK_BASE = 'integrations/stream-deck';

/** Where the plugin downloads from (the browser's own GET, with its session). */
export const DECK_PLUGIN_HREF = `/api/v1/${DECK_BASE}/plugin`;

/** The whole link to paste into the plugin: this server's address and the answer's path (token and pin). */
export function deckLink(origin, made) {
  if (!made?.link_path) return '';
  return `${String(origin || '').replace(/\/+$/, '')}${made.link_path}`;
}

/** The ids of the cars a new link is for: the ticked ones, in the car list's order. */
export function deckCars(ticked, cars) {
  const want = new Set(ticked || []);
  return (cars || []).map((c) => c.id).filter((id) => want.has(id));
}

/** The body of POST integrations/stream-deck. */
export function deckBody(carIds, cred) {
  return { cars: [...carIds], confirm_password: cred.password, ...(cred.two_step ? { code: cred.two_step } : {}) };
}

/** The pin in short, for the page (`cert:` and the first 16 hex digits, in pairs). */
export function deckPinShort(pin) {
  const m = /^cert:([0-9a-f]{64})$/.exec(String(pin || ''));
  if (!m) return null;
  return `${m[1].slice(0, 16).toUpperCase().match(/../g).join(':')}…`;
}

/** The names of a link's cars, for a sentence (`Model Y, Model 3`). */
export function deckCarNames(cars) {
  return (cars || []).map((c) => c.name || c.id).join(', ');
}

/** What an error of these routes means, in words for the page. */
export function deckErrorText(e) {
  switch (e?.code) {
    case 'no_link': return 'There is no link to turn off: it was turned off already.';
    case 'invalid': return Object.values(e.fields || {}).join(' ') || 'Pick at least one car.';
    case 'admin_only': return 'Only an admin makes or changes the Stream Deck link.';
    default: return e?.message || 'Something went wrong.';
  }
}

/** The steps the link dialog shows, as [title, text]. */
export const DECK_STEPS = [
  ['Download the plugin', 'Download the Stream Deck plugin below and open the file: Stream Deck installs it.'],
  ['Drag a Car stat onto a key', 'It is under Sentry Mate in Stream Deck\'s list of actions.'],
  ['Paste the link', 'Into the key\'s settings, once: every key shares it. Then pick the stat for each key.'],
];
