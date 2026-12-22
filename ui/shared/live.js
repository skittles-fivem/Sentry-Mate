// Sentry Mate shared module: live.js (figures that change while a page is open).
// Canonical source: ui/shared/live.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// The server sends what changes on the live stream (docs/ui-api.md, "Events"):
//   job          { kind, id, status }   a job's progress, `status` exactly as its status endpoint gives it:
//                                       full_rebuild, compaction, can_trim, export, missing_scan, import, invoices (admins)
//   health       { car, health }        a car's /cars/{car}/health
//   connections  the /integrations/overview body (admins)
//   storage      the /system/storage body plus `compaction` (admins)
//   feed         { seqs: { connection: seq } }: each connection's newest item of what came in (admins)
//   app_log      { car }: lines of the car's SMO app log were stored or deleted (admins)
//   link         { car }: readings of how good the car's SMO app's connection is came in (whoever sees the car)
//   pi_log       { car }: logs of the car's Sentry USB were stored or deleted (admins)
//   rows         { car, kinds, from_ms, to_ms }: lists, totals and statistics of the car changed
//
// follow() keeps one figure up to date: it reads the status endpoint once at the start and once after every
// reconnect of the stream (what changed while it was down), then takes each matching event as it comes. Only while
// the stream is down (connecting, reconnecting, signed out, no EventSource) does it read the endpoint every
// pollMs, the fallback; never while the stream is open, but for a read that failed: that one is made again (after 5 s,
// 10 s ... a minute) until it is answered. A page paints what it is given into the elements it built
// once, changing only the text that changed (setText, setNumber), so nothing on the page moves. While the stream is
// `paused` (a tab nobody looks at, api.js) nothing is read; the read after it opens again brings what was missed.
//
//   const f = follow(ctx.api, { type: 'job', match: jobOf('full_rebuild'), pick: (d) => d.status,
//     load: () => ctx.api.get('system/full-rebuild'), onValue: paint,
//     pollMs: (s) => (s?.state === 'running' ? 2000 : 30000) });
//   ...  f.refresh() after a change of the page's own (a button), f.stop() is done by the page's scope.

/** The live figures' event names (besides the older now, fleet, rows, prefs, notice). */
export const LIVE_TYPES = Object.freeze(['job', 'health', 'connections', 'storage', 'feed']);

/** How often a figure is read while the stream is down, by default. */
export const FALLBACK_POLL_MS = 5000;

/** A read that failed while the stream is open is made again this long after, then twice as long, up to a minute. */
export const RETRY_MS = 5000;
const RETRY_MAX_MS = 60000;
// an answer that stays as it is: signed out, not allowed, not there
const isFinal = (e) => [401, 403, 404].includes(e?.status);

/** How long follow() waits for its `settle` event after the stream opened before it reads anyway, by default. */
export const SETTLE_MS = 10000;

/** A matcher of `job` events of a kind (and of one id of it when given). */
export const jobOf = (kind, id = null) => (d) => !!d && d.kind === kind && (id == null || d.id === id);

/** A matcher of `health` and `rows` events of a car. */
export const carOf = (car) => (d) => !!d && d.car === car;

/**
 * Follows one live figure. api: a page scope or client with get-like `load` and `events(onEvent, { types, signal,
 * onStatus })`. Options:
 *   type     the event's name ('job', 'health', 'connections', 'storage', 'rows', ...)
 *   match    (data) -> whether this event is the figure's (default: every one)
 *   pick     (data) -> the value given to onValue (default: the data)
 *   load     () -> Promise of the value, read from its endpoint (optional: an event-only figure)
 *   onValue  (value, how) -> paints it; how is 'load' or 'event'
 *   onError  (err) -> a read failed (the last value stays)
 *   overtaken (read, eventValue) -> the value to show when an event came in while a read was under way (default: the
 *            read is dropped, the event is the newer word); for a figure whose events carry less than its endpoint
 *   pollMs   ms, or (lastValue) -> ms | null (null: no fallback read for now), while the stream is down
 *   onLive   (live: boolean) -> the stream went up or down (a page can show it)
 *   initial  the value as the page has just read it (with load): no read at the start, only the later ones
 *   settle   the name of the event the stream sends once it has sent what it sends as it opens (`nows`: each car's
 *            newest `now`): the read after the stream opens waits for it, and is left out when a matching event
 *            came on the new stream before it (that one is the newer word). Not heard within settleMs (default
 *            SETTLE_MS) of the stream opening, the read goes as without it
 *   settleRead (value) -> whether to read once `settle` came even though a matching event came before it (the
 *            endpoint carries more than the event: the car page's Wall Connector block while the car is plugged in)
 *   signal   stops following when aborted (a page scope's own is used by default)
 *   timers   { setTimeout, clearTimeout } (tests)
 * Returns { refresh(), stop(), live, value }.
 */
export function follow(api, opts = {}) {
  const { type, match = () => true, pick = (d) => d, load = null, onValue = () => {}, onError = null, onLive = null } = opts;
  const setT = opts.timers?.setTimeout || globalThis.setTimeout.bind(globalThis);
  const clearT = opts.timers?.clearTimeout || globalThis.clearTimeout.bind(globalThis);
  const signal = opts.signal || api.signal || null;
  const pollOf = typeof opts.pollMs === 'function' ? opts.pollMs : () => (opts.pollMs ?? FALLBACK_POLL_MS);
  // a value the page has just read stands for the first read (the stream already open at the start reads nothing)
  let given = load != null && 'initial' in opts;
  let value = given ? opts.initial : undefined;
  let live = false;
  let paused = false;
  let stopped = false;
  let timer = null;
  let reading = null;
  let again = false;
  let misses = 0; // reads that failed since one was answered
  let applied = 0; // events applied so far: a read that began before one is older than it
  const settle = opts.settle || null;
  let settling = null; // the wait for `settle` after the stream opened (its timer)
  let openedAt = 0; // events applied when the stream opened

  const give = (v, how) => {
    value = v;
    try { onValue(v, how); } catch (e) { console.error(e); }
  };
  function schedule() {
    if (live && misses && timer) return; // (events come all the time: the read planned after a failed one keeps its time)
    if (timer) { clearT(timer); timer = null; }
    if (stopped || paused || !load || (live && !misses)) return;
    const ms = live ? Math.min(RETRY_MAX_MS, RETRY_MS * 2 ** (misses - 1)) : pollOf(value);
    if (ms == null || !Number.isFinite(ms)) return;
    timer = setT(() => { timer = null; read(); }, Math.max(250, ms));
  }
  async function read() {
    if (stopped || !load) return;
    if (reading) { again = true; return reading; }
    reading = (async () => {
      try {
        const began = applied;
        const v = await load();
        misses = 0;
        if (!stopped) {
          if (began === applied) give(v, 'load');
          // an event came in while the read was under way: it is the newer word on what it carries, but it may carry
          // less than the endpoint (a storage detail has its categories only there): with `overtaken` the read is
          // kept, with the event's value put over it
          else if (opts.overtaken) give(opts.overtaken(v, value), 'load');
        }
      } catch (e) {
        if (e?.name !== 'AbortError') {
          misses = isFinal(e) ? 0 : misses + 1;
          if (!stopped) onError?.(e);
        }
      }
    })();
    try { await reading; } finally { reading = null; }
    if (again && !stopped) { again = false; return read(); }
    schedule();
  }
  function unsettle() { if (settling) { clearT(settling); settling = null; } }
  // what the stream sent as it opened is in: read unless the figure's own event came in it (or `settleRead` asks)
  function settled() {
    unsettle();
    if (stopped) return;
    let more = false;
    try { more = applied !== openedAt && !!opts.settleRead?.(value); } catch (e) { console.error(e); }
    if (applied === openedAt || more) read();
  }
  function status(info) {
    const up = info?.state === 'open', was = paused;
    paused = info?.state === 'paused';
    // still down (connecting, then reconnecting, again and again): a fallback read already planned keeps its time
    // (paused: that read goes, and is planned again once the stream is being opened)
    if (up === live) { if (paused !== was || (!up && !timer)) schedule(); return; }
    live = up;
    onLive?.(up);
    unsettle();
    // back up: what changed while it was down, read once (with `settle`, once what the stream sends as it opens
    // is in, and only when that held nothing of the figure); down: the fallback reads start
    if (up) {
      misses = 0;
      if (timer) { clearT(timer); timer = null; }
      if (given) return;
      if (!settle || !load) { read(); return; }
      openedAt = applied;
      settling = setT(settled, Math.max(0, opts.settleMs ?? SETTLE_MS));
    } else schedule();
  }
  const unsubscribe = api.events((ev) => {
    if (stopped) return;
    if (settle && ev?.type === settle) { if (settling) settled(); return; }
    if (ev?.type !== type || !match(ev.data)) return;
    applied++;
    give(pick(ev.data), 'event');
    schedule();
  }, { types: settle ? [type, settle] : [type], signal, onStatus: status });
  function stop() {
    if (stopped) return;
    stopped = true;
    unsettle();
    if (timer) { clearT(timer); timer = null; }
    try { unsubscribe?.(); } catch { /* gone */ }
  }
  signal?.addEventListener?.('abort', stop, { once: true });
  // (the stream already open answered at once above, and that started the first read)
  if (given) { given = false; schedule(); } else if (!reading) read();
  return {
    refresh: read,
    stop,
    get live() { return live; },
    get value() { return value; },
  };
}

/**
 * Calls run() once a burst of `rows` events of a car (and of one of `kinds`, when given) has passed: `waitMs`
 * after the last one. For lists, totals and statistics, which read their rows again (in place) when they change.
 * Returns stop().
 */
export function onRows(api, { car = null, kinds = null, waitMs = 1500, run, signal = null, timers = null }) {
  const setT = timers?.setTimeout || globalThis.setTimeout.bind(globalThis);
  const clearT = timers?.clearTimeout || globalThis.clearTimeout.bind(globalThis);
  let t = null;
  const stopEvents = api.events((ev) => {
    const d = ev?.data;
    if (ev?.type !== 'rows' || !d) return;
    if (car && d.car !== car) return;
    if (kinds && !(d.kinds || []).some((k) => kinds.includes(k))) return;
    if (t) clearT(t);
    t = setT(() => { t = null; run(d); }, waitMs);
  }, { types: ['rows'], signal: signal || api.signal || null });
  return () => { if (t) clearT(t); t = null; stopEvents?.(); };
}

// what the server sends after each log, whatever it held (one window of the car built again); a price, an update, an
// import or what api.js makes up for a time without a stream name other kinds
const USUAL_ROWS = ['drives', 'charges', 'states', 'visits'];

/** Whether a `rows` event is the one every log makes: it alone does not say that anything started or ended. */
export function usualRows(d) {
  const k = d?.kinds;
  return Array.isArray(k) && k.length === USUAL_ROWS.length && USUAL_ROWS.every((x) => k.includes(x));
}

/**
 * Several `rows` events of a car as one: { usual, from_ms, to_ms }. usual: every one was (the kinds alone, put
 * together, would lose a price change); the span reaches over all of them, null where one had no such end. held: what
 * this gave for the ones before, or null.
 */
export function mergeRows(held, d) {
  const usual = usualRows(d), from = d?.from_ms ?? null, to = d?.to_ms ?? null;
  if (!held) return { usual, from_ms: from, to_ms: to };
  return {
    usual: held.usual && usual,
    from_ms: held.from_ms == null || from == null ? null : Math.min(held.from_ms, from),
    to_ms: held.to_ms == null || to == null ? null : Math.max(held.to_ms, to),
  };
}

/**
 * What a list of timeline rows says has started or ended: the same for two reads between which nothing did. (Not by
 * the gaps: one that says a log is being added comes and goes with each log.)
 */
export const rowsSignature = (items) => JSON.stringify((items || []).filter((r) => r.kind !== 'gap').map((r) => [r.id, !!r.flags?.in_progress]));

/**
 * When charts of a period are drawn again for `rows` that came: 0 at once, ms to wait, or null for not at all.
 *   rows     mergeRows() of what came
 *   news     something started or ended (rowsSignature() changed), or that is not known
 *   period   { from_ms, to_ms } shown, and `moves`: whether it ends now
 *   stepMs   how often it is drawn for logs alone; sinceMs: how long ago it was drawn last
 */
export function rowsWait({ rows, news, period, moves, stepMs, sinceMs }) {
  if (!moves) {
    if (rows.from_ms != null && period.to_ms != null && rows.from_ms >= period.to_ms) return null;
    if (rows.to_ms != null && period.from_ms != null && rows.to_ms <= period.from_ms) return null;
  }
  return news || !rows.usual ? 0 : Math.max(0, stepMs - sinceMs);
}

/** Sets an element's text only when it changed (no style or layout work for a figure that stayed). */
export function setText(el, text) {
  if (!el) return false;
  const t = text == null ? '' : String(text);
  if (el.textContent === t) return false;
  el.textContent = t;
  return true;
}

/** Sets an attribute only when it changed (null removes it). */
export function setAttr(el, name, value) {
  if (!el) return false;
  const v = value == null ? null : String(value);
  if (el.getAttribute(name) === v) return false;
  if (v == null) el.removeAttribute(name);
  else el.setAttribute(name, v);
  return true;
}

/**
 * Paints `values` ({ key: text }) into the elements under `root` marked `data-live="key"`, changing only the ones
 * whose text changed. Returns how many changed.
 */
export function patchFigures(root, values) {
  if (!root) return 0;
  let n = 0;
  for (const el of root.querySelectorAll('[data-live]')) {
    const k = el.getAttribute('data-live');
    if (Object.prototype.hasOwnProperty.call(values, k) && setText(el, values[k])) n++;
  }
  return n;
}

/** The words of the live stream's state for a "Live" dot: { tone: 'live' | 'wait' | 'off', text }. */
export function liveWords(info) {
  switch (info?.state) {
    case 'open': return { tone: 'live', text: 'Live' };
    case 'connecting': return { tone: 'wait', text: 'Connecting' };
    // (a tab nobody looks at: it connects as it comes into view)
    case 'paused': return { tone: 'wait', text: 'Connecting' };
    case 'reconnecting': return { tone: 'wait', text: 'Reconnecting: figures are read every few seconds' };
    case 'signed_out': return { tone: 'off', text: 'Signed out' };
    case 'unsupported': return { tone: 'off', text: 'Not live: figures are read every few seconds' };
    default: return { tone: 'off', text: 'Not live' };
  }
}
