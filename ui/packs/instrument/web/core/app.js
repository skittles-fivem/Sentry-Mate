// Sentry Mate · "Instrument" UI pack · the entry module (index.html loads it after boot.js).
// Builds the frame once, then lets the router mount pages. Everything else is in core/ and pages/.

import * as api from '../shared/api.js';
import * as state from '../shared/state.js';
import { initFrame } from './frame.js';
import { initConnection } from './connection.js';
import { watchTables } from './snap.js';
import { markScrolling } from '../shared/dom.js';
import { setLazy } from '../shared/lazy.js';
import { startRouter, reload, firstReady } from './router.js';
import { getMe } from './prefs.js';
import * as session from './session.js';
import { registerServiceWorker } from '../shared/offline.js';
import { flash } from './flash.js';

// a session that ends while a page is open (signed out in another tab, removed by an admin, expired):
// go to sign-in and come back to this page afterwards
function sessionEnded() {
  const s = session.status();
  if (!s?.signedIn) return;
  session.signedOut();
  flash('Your session ended. Sign in again to go on.', { kind: 'info', next: true });
  const here = location.pathname + location.search + location.hash;
  state.navigate(`/sign-in?next=${encodeURIComponent(here)}`, { replace: true });
}
api.on('unauthorized', ({ method, path } = {}) => {
  const p = String(path || '').replace(/^\/?(api\/v1\/)?/, '');
  if (p.startsWith('session') || p.startsWith('setup')) return; // a wrong password is not a lost session
  // A change that asks for the password and two-step code again answers 401 wrong_code for a missing or
  // wrong code, with the session still there: ask the server before going to sign-in.
  if (method && method !== 'GET' && method !== 'HEAD') {
    api.get('me', null, { maxAgeMs: 0 }).then(() => {}, (e) => { if (e?.status === 401) sessionEnded(); });
    return;
  }
  sessionEnded();
});
// The rule asks every account for two-step sign-in and this one has none: the server answers every call but its own
// account's with 403 two_step_setup. Ask who this is again; if it may only set two-step sign-in up, build the page again
// (the router shows the set-up page, at any address).
let askingMe = false;
api.on('two_step_setup', async () => {
  if (askingMe || !session.status()?.signedIn || getMe()?.two_step_setup_only) return;
  askingMe = true;
  try { if (await session.refreshMe()) reload(); } catch { /* the next call asks again */ } finally { askingMe = false; }
});
// Another account signed in to this browser in another tab while this one slept: no call here ever answers 401, so each
// time the live stream comes back the server is asked who this is, beside it (live figures wait for nothing). Another
// account: nothing of the last one stays, and the app starts over. A failed ask says nothing about the account.
async function checkAccount() {
  let changed = false;
  try { changed = await session.accountChanged(); } catch { return; } // (a 401 goes to sign-in, above)
  if (!changed) return;
  session.signedOut();
  api.clearApiCache();
  document.body.replaceChildren();
  // what the last account left unsaved is not asked about: it is not this one's
  window.addEventListener('beforeunload', (e) => e.stopImmediatePropagation(), { capture: true });
  location.replace('/');
}
let firstStream = true; // the page has just asked who this is
api.on('events', (info) => {
  if (info?.state === 'signed_out') sessionEnded();
  else if (info?.state === 'reconnecting') firstStream = false;
  else if (info?.state === 'open') {
    if (firstStream) firstStream = false;
    else checkAccount();
  }
});

// charts and maps below the fold are built when they come near (shared/lazy.js, off by default for now): their boxes
// keep their height from the start, and the jump check (ui/tools/jumps.js) passes with it on
setLazy(true);
initFrame();
initConnection(document.getElementById('notices'));
watchTables();
markScrolling(); // data-scrolling: app.css pauses the endless pulses while the page scrolls
startRouter();
// (after the router: the first page's module and style sheet are asked for before these)
// the faces of the pack's fonts, loading from the start: a weight first used deep in a page (a bold figure) is in
// before that page says it is ready, so text never re-flows under the reader when it swaps in
// (but the light display face and the mono one, which some pages draw with: the router loads them as one is opened)
if (document.fonts?.load) {
  for (const f of ['400 1em "SM Inter"', '500 1em "SM Inter"', '600 1em "SM Inter"', '500 1em "SM Inter Display"', '600 1em "SM Inter Display"']) document.fonts.load(f).catch(() => {});
}

// once the first page is ready (at most FIRST_PAGE_MS): the next load draws from what the service worker keeps.
// Not before: on a first visit the worker fetches the files it keeps, and on a slow line that took the first page's
// bandwidth
const FIRST_PAGE_MS = 10000;
Promise.race([firstReady, new Promise((r) => { setTimeout(r, FIRST_PAGE_MS); })]).then(() => registerServiceWorker());
