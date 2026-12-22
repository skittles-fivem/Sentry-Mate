// How the Thermal page keeps its readings current, without the page. Reading /cars/{car}/thermal?watch=1 gives the whole
// state with its number (seq) and has the server push what changes for the next 30 s, as `thermal` events of the app's one
// event stream. Each event names the state it builds on (prev), so a missed one shows: then the state is read again.
//   the event stream open:  read every WATCH_MS to stay watching, and once SILENT_MS after the last word while live
//   the event stream down:  read every second while the car's stream is live, every 15 s otherwise
//   the page hidden:        nothing is asked, so the server stops pushing; seen again, it is read at once
// One read at a time, and never more than one a second unless the event stream or the page has just come back, or the
// page opened with an answer read a while before (recheck): what changed since then was pushed to nobody.
// Pure: ui/tools/thermal-feed.test.js.

import { READ_IDLE_MS, READ_LIVE_MS, isLive } from './thermal-math.js';

export const WATCH_MS = 12_000;
export const SILENT_MS = 7000;
/** Events kept while a read is on its way; with more, one is missing and the state is read again. */
const HELD = 200;

/**
 *   car       the car's id; events of other cars are ignored
 *   first     the answer the page has just read
 *   recheck   true: `first` was read some time before the page was opened, so it is read again at once
 *   read()    a promise of a new answer
 *   events(onEvent(data), onStatus({ state }))   joins the event stream and returns how to leave it
 *   onChange()   the state changed: see body and elapsed()
 * Returns { body, elapsed(), show(visible), stop() }. `body` is never changed in place.
 */
export function thermalFeed({ car, first, read, events, onChange, recheck = false, visible = true, now = () => performance.now(), setTimeout: setT = (f, ms) => globalThis.setTimeout(f, ms), clearTimeout: clearT = (t) => globalThis.clearTimeout(t) }) {
  let body = first, came = now(), asked = came, timer = null;
  let up = false, shown = visible, stopped = false;
  // busy: a read is on its way; since it was asked: the events that came (held), whether one was taken, and whether the
  // event stream was opened anew (its answer then belongs to the stream before)
  let busy = false, held = [], took = false, reopened = false, again = null;
  let joining = true;

  const put = (b) => { body = b; came = now(); onChange(); };
  /** One event by its numbers: 'old', 'taken' or 'missed' (one before it never came). */
  function take(d) {
    if (body.seq != null && d.seq <= body.seq) return 'old';
    if (body.seq == null || d.prev !== body.seq) return 'missed';
    took = true;
    put({ ...body, at_ms: d.at_ms, live: d.live, seq: d.seq, values: { ...body.values, ...d.values } });
    return 'taken';
  }

  function at(time) {
    clearT(timer);
    timer = stopped || !shown ? null : setT(ask, Math.max(0, time - now()));
  }
  function plan() {
    const live = isLive(body, now() - came);
    if (!up) at(asked + (live ? READ_LIVE_MS : READ_IDLE_MS));
    else at(Math.min(asked + WATCH_MS, live ? Math.max(came, asked) + SILENT_MS : Infinity));
  }
  async function ask() {
    if (stopped || !shown) return;
    if (busy) { again = 'now'; return; }
    clearT(timer);
    busy = true; held = []; took = false; reopened = false; again = null; asked = now();
    try {
      const v = await read();
      if (stopped) return;
      if (reopened) again = 'now';
      else {
        if (v && !(took && v.seq != null && body.seq > v.seq)) put(v);
        if (held.some((d) => take(d) === 'missed')) again ??= 'soon';
      }
    } catch { /* what is known stays, and stops being live by its age */ } finally { busy = false; held = []; }
    if (stopped) return;
    if (again === 'now') ask(); else if (again) at(asked + READ_LIVE_MS); else plan();
  }

  const leave = events((d) => {
    if (stopped || !d || d.car !== car) return;
    if (busy) held.push(d);
    if (held.length > HELD) held.shift();
    const r = take(d);
    if (busy) return;
    if (r === 'missed') at(asked + READ_LIVE_MS); else plan();
  }, (info) => {
    if (stopped) return;
    const open = info?.state === 'open', early = joining;
    if (open === up) return;
    up = open;
    if (!up) { if (!busy) plan(); return; }
    // (already open as the page joined it: the first answer is of this very stream)
    if (early) return;
    // a new stream: nothing is sent again, and the server may have started anew and count from the beginning
    body = { ...body, seq: null };
    reopened = true;
    ask();
  });
  joining = false;
  if (recheck && shown) ask(); else plan();
  return {
    get body() { return body; },
    elapsed: () => now() - came,
    show(v) { if (v === shown) return; shown = v; if (v) ask(); else clearT(timer); },
    stop() { if (stopped) return; stopped = true; clearT(timer); leave?.(); },
  };
}
