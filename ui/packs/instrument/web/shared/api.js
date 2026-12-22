// Sentry Mate shared module: api.js (the one client for /api/v1).
// Canonical source: ui/shared/api.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// Pages never call fetch themselves. get() reads JSON; the same GET asked for twice while the first is
// still under way is sent once. list() walks cursor pages; pager() loads one page at a time for a "Show
// more" button. send() changes something and adds the CSRF header. Every call takes { signal }, and
// scope() gives a page its own client whose abort() cancels everything it started. Errors are ApiError
// { status, code, message, fields }; a 401 (but session_only) also tells on('unauthorized') listeners (the frame shows
// sign-in), a 403 two_step_setup tells on('two_step_setup') listeners (the frame shows the set-up page). events() follows /api/v1/events and reconnects with backoff. now() is the server's clock,
// estimated from response headers, for period presets and "5 min ago". Each answer's X-Sentry-Mate-Build goes to
// build.js (a tab open across an update loads its next page in full).
//
// Answers are kept in this tab's memory while it is open (across page changes, not across reloads): every
// JSON GET the server does not mark no-store, up to 200 answers or 4 MB, the oldest used going first. A read
// asks again with the kept answer's tag (If-None-Match); 304 hands the kept answer over without reading it
// again. prefetch() warms it (a link under the pointer); a page about to be shown reads the warm answer at
// once. staleTracker() lets a page's first reads take a kept answer at once and says when the fresh one is in
// (changed or not; the moment a period that ends now was asked for is no change, see sameShown()). The reads
// boot.js sent before the modules were in (window.smEarly) are taken by the first read of each address. Any change
// that succeeds marks every kept answer as to be asked again; signing out
// (DELETE session) and a 401 forget them all (clearApiCache()). The key holds the account's own time zone
// (time.js getAccountZone()): the server's days follow it, so another zone's kept answer is never used.

import { observeBuild, BUILD_HEADER } from './build.js';
import { getAccountZone } from './time.js';
import { forgetAllOrients } from './orientstore.js';

export const API_BASE = '/api/v1';
export const CSRF_HEADER = 'X-Sentry-Mate';
// Headers the server's clock is read from: an exact one if the server sends it, else the standard Date.
export const NOW_HEADER = 'X-Sentry-Mate-Now-Ms';
export const EVENT_TYPES = Object.freeze(['now', 'nows', 'thermal', 'fleet', 'rows', 'prefs', 'notice', 'job', 'health', 'connections', 'storage', 'feed', 'command', 'carlink', 'sched', 'app_log', 'link', 'pi_log']);
// The service worker answers a read with this header at once from its memory, when it has the answer, and
// marks that answer with STALE_HEADER (its age in ms). Without it (or without a worker) the read is fresh.
export const STALE_OK_HEADER = 'X-Sentry-Mate-Stale-Ok';
export const STALE_HEADER = 'X-Sentry-Mate-Stale';
// the address a kept answer of the worker was for, when it stands in for a period that ended a moment later
export const STALE_FOR_HEADER = 'X-Sentry-Mate-Stale-For';
// a 304 to a read sent with a kept answer's tag
const NOT_MODIFIED = Symbol('not modified');
// how long a prefetched (or just checked) answer is taken at once by the page it was for
const WARM_MS = 10000;
// A first read that may take a kept answer waits this long for the fresh one first: on a fast network the page
// is drawn once, with fresh data; on a slow one the kept answer shows at once after it, the fresh one later.
const STALE_GRACE_MS = 100;
// A period that ends now ends a little later each time it is asked for: up to this much later is no change to see
const SAME_END_MS = 60000;
// how long a read boot.js sent is still taken for a page's own
const EARLY_MS = 10000;

/** A short sum of an answer's text: two answers with the same sum are taken as the same. */
function textSum(t) {
  let a = 0x811c9dc5, b = 0;
  for (let i = 0; i < t.length; i++) { a = Math.imul(a ^ t.charCodeAt(i), 0x01000193); b = (b * 31 + t.charCodeAt(i)) | 0; }
  return `${t.length}:${(a >>> 0).toString(36)}:${(b >>> 0).toString(36)}`;
}

/**
 * Whether a page drawn from the answer `a` shows what `b`, the fresh one, says: everything is equal but the ends of
 * the period (each answer's own from_ms, to_ms and as_of_ms, and those asked for: `was` and `asked`, { from, to }),
 * which may lie up to SAME_END_MS apart, wherever they stand (a last segment ends with its period). `except`: names
 * of fields the page does not take from the answer (a car's `now`, say).
 */
function sameShown(a, b, was, asked, except = null) {
  const times = (v, p) => [p?.from, p?.to, v?.from_ms, v?.to_ms, v?.as_of_ms];
  const y = times(b, asked);
  // (times only: a from_ms of 0 is no moment)
  const ends = times(a, was).map((t, i) => [t, y[i]]).filter(([p, q]) => p > 1e11 && q > 1e11 && Math.abs(p - q) <= SAME_END_MS);
  const alike = (p, q) => {
    if (p === q) return true;
    if (typeof p === 'number' && typeof q === 'number') return ends.some(([r, s]) => r === p && s === q);
    if (!p || !q || typeof p !== 'object' || typeof q !== 'object' || Array.isArray(p) !== Array.isArray(q)) return false;
    const keys = Object.keys(p);
    return keys.length === Object.keys(q).length && keys.every((k) => k in q && (except?.includes(k) || alike(p[k], q[k])));
  };
  return alike(a, b);
}

const DEFAULT_MESSAGES = {
  0: 'Could not reach the server. Check the connection and try again.',
  400: 'Some of the request was not valid.',
  401: 'You are signed out. Please sign in again.',
  403: 'Your account may not do this.',
  404: 'Not found. It may have been removed, or your account may not see it.',
  409: 'Someone else changed this in the meantime. Reload and try again.',
  422: 'Some values are not valid.',
  429: 'Too many requests. Wait a moment and try again.',
  500: 'The server had a problem. Try again in a moment.',
};
const DEFAULT_CODES = { 0: 'network', 400: 'bad_request', 401: 'signed_out', 403: 'forbidden', 404: 'not_found', 409: 'conflict', 422: 'invalid', 429: 'too_many_requests', 500: 'server_error' };

/** Every failed call throws this. status 0 means the server could not be reached (code 'network' or 'timeout'). */
export class ApiError extends Error {
  constructor({ status = 0, code = null, message = null, fields = null, retryAfterMs = null, method = 'GET', path = '' } = {}) {
    const group = status >= 500 ? 500 : status;
    super(message || DEFAULT_MESSAGES[group] || `The server answered ${status}.`);
    this.name = 'ApiError';
    this.status = status;
    this.code = code || DEFAULT_CODES[group] || `http_${status}`;
    this.fields = fields || null;
    this.retryAfterMs = retryAfterMs;
    this.method = method;
    this.path = path;
  }
  get notFound() { return this.status === 404; }
  get signedOut() { return this.status === 401; }
}

/** True for the error a cancelled call rejects with. */
export const isAbort = (e) => !!e && (e.name === 'AbortError' || e.code === 20);
function abortError(signal) {
  const r = signal && signal.reason;
  if (r && isAbort(r)) return r;
  try { return new DOMException('The request was cancelled.', 'AbortError'); } catch {
    return Object.assign(new Error('The request was cancelled.'), { name: 'AbortError' });
  }
}

function parseRetryAfter(v, nowMs) {
  if (v == null || v === '') return null;
  if (/^\d+(\.\d+)?$/.test(v.trim())) return Math.round(parseFloat(v) * 1000);
  const at = Date.parse(v);
  return Number.isFinite(at) ? Math.max(0, at - nowMs) : null;
}

function encodeParam(v) {
  if (Array.isArray(v)) return v.map(encodeParam).join(',');
  if (v instanceof Date) return String(v.getTime());
  return String(v);
}

/** `cars/${id}/drives` with every ${value} URL-encoded: apiPath`cars/${car}/drives/${drive}`. */
export function apiPath(strings, ...values) {
  let out = strings[0];
  values.forEach((v, i) => { out += encodeURIComponent(String(v)) + strings[i + 1]; });
  return out;
}

/**
 * The server's clock from response headers. Each response bounds the offset between the server's clock
 * and this browser's: the server stamped it between sending and receiving. Bounds from many responses are
 * combined; the estimate is their middle. A clock jump (bounds that disagree) starts over.
 */
export function createServerClock(localNow = () => Date.now()) {
  let lo = -Infinity, hi = Infinity, offset = 0, known = false;
  return {
    /** Feed one response: the stamp (ms), its resolution (1000 for the Date header), local send and receive times. */
    observe(stampMs, resolutionMs, sentMs, receivedMs) {
      if (!Number.isFinite(stampMs)) return;
      const l = stampMs - receivedMs, h = stampMs + resolutionMs - sentMs;
      let nlo = Math.max(lo, l), nhi = Math.min(hi, h);
      if (nlo > nhi) { nlo = l; nhi = h; }
      lo = nlo; hi = nhi;
      offset = Math.round((lo + hi) / 2);
      known = true;
    },
    observeHeaders(headers, sentMs, receivedMs) {
      if (!headers || typeof headers.get !== 'function') return;
      const exact = headers.get(NOW_HEADER);
      if (exact != null && /^\d+$/.test(exact.trim())) { this.observe(+exact, 1, sentMs, receivedMs); return; }
      const date = headers.get('Date');
      const ms = date ? Date.parse(date) : NaN;
      if (Number.isFinite(ms)) this.observe(ms, 1000, sentMs, receivedMs);
    },
    /** The server's time now, in ms. */
    now: () => localNow() + offset,
    get offset() { return offset; },
    get known() { return known; },
    /** Use a fixed offset (tests, or a page told the time some other way). */
    set(serverNowMs) { offset = serverNowMs - localNow(); lo = hi = offset; known = true; },
  };
}

function isRawBody(b) {
  return (typeof Blob !== 'undefined' && b instanceof Blob)
    || (typeof ArrayBuffer !== 'undefined' && (b instanceof ArrayBuffer || ArrayBuffer.isView(b)))
    || (typeof FormData !== 'undefined' && b instanceof FormData)
    || (typeof URLSearchParams !== 'undefined' && b instanceof URLSearchParams)
    || (typeof ReadableStream !== 'undefined' && b instanceof ReadableStream);
}

function anySignal(signals) {
  const list = signals.filter(Boolean);
  if (list.length <= 1) return list[0] || null;
  if (typeof AbortSignal.any === 'function') return AbortSignal.any(list);
  const c = new AbortController();
  for (const s of list) {
    if (s.aborted) { c.abort(s.reason); break; }
    s.addEventListener('abort', () => c.abort(s.reason), { once: true });
  }
  return c.signal;
}

/** The live stream: the server's keep-alive (a `ping` event every 15 s, crates/web/src/events.rs KEEP_ALIVE) and
 * how long a stream may stay silent before it is taken for dead (more than twice that). */
export const EVENTS_KEEP_ALIVE_MS = 15000;
const WATCHDOG_MS = 2 * EVENTS_KEEP_ALIVE_MS + 5000;
/** For this long after the stream dropped, /me is asked every FAST_RETRY_MS to 2x that, each ask given
 * FAST_PROBE_TIMEOUT_MS; then the wait doubles from 2 s up to BACKOFF_MAX_MS. */
const OUTAGE_FAST_MS = 60000;
const FAST_RETRY_MS = 1000;
const FAST_PROBE_TIMEOUT_MS = 5000;
const BACKOFF_MAX_MS = 60000;
/** A Retry-After on /me is waited out in full; this only keeps a wild value from overflowing the timer. */
const RETRY_AFTER_MAX_MS = 60 * 60 * 1000;
// a tab hidden this long lets go of the live stream (`paused`) until it is looked at again
const PAUSE_MS = 120000;
// after an outage what was missed is read again this long after the stream is back, plus up to MISSED_SPREAD_MS at
// random, so many open pages do not all read from a server that is just starting
const MISSED_WAIT_MS = 2000;
const MISSED_SPREAD_MS = 3000;
// a read the server is too busy for (429) is sent this often in all, each time after the wait the server named and up
// to so much more at random (twice as much each time), so the reads refused together do not all come back together
const BUSY_TRIES = 5;
const BUSY_TRIES_AHEAD = 2; // (a read ahead, that nobody waits for)
const BUSY_SPREAD_MS = 500;
// every kind of a car's rows (docs/ui-api.md, "Events")
const ROW_KINDS = ['drives', 'charges', 'states', 'visits', 'updates'];

/** The reads that decode stored logs (they take turns on the server). The battery and efficiency reads use the
 * days' pack values the server works out ahead: they do not take turns (docs/ui-api.md). */
const HEAVY_PATH = /^\/cars\/[^/]+\/signals(\/latest)?$/;

/**
 * A client. The module's own exports use one made with the defaults; tests and special pages can make
 * their own. Options: base ('/api/v1'), fetch, EventSource, timers (setTimeout, clearTimeout), random,
 * window and document (the targets of 'online', 'pageshow' and 'visibilitychange'),
 * localNow, timeoutMs (30000 for reads; writes get twice that), retry429Ms (the longest Retry-After a
 * read waits out by itself, 10000; up to BUSY_TRIES in all, while its time lasts), heavyMax (reads that decode
 * stored logs sent at once, 2).
 */
export function createClient(options = {}) {
  const base = (options.base ?? API_BASE).replace(/\/+$/, '');
  const doFetch = options.fetch || ((...a) => globalThis.fetch(...a));
  const EventSourceImpl = options.EventSource || globalThis.EventSource;
  const setT = options.setTimeout || ((f, ms) => globalThis.setTimeout(f, ms));
  const clearT = options.clearTimeout || ((h) => globalThis.clearTimeout(h));
  const random = options.random || Math.random;
  // where 'online' and 'pageshow' (window) and 'visibilitychange' (document) come from; none in Node
  const winTarget = options.window ?? globalThis;
  const docTarget = options.document ?? globalThis.document;
  const localNow = options.localNow || (() => Date.now());
  const readTimeoutMs = options.timeoutMs ?? 30000;
  const retry429Ms = options.retry429Ms ?? 10000;
  const clock = createServerClock(localNow);
  // The reads a pack's boot.js sent before the modules were in: address -> { at, got (when its answer came in), res (a
  // promise), stop (its AbortController) }. Each is taken once, by the first plain read of its address; a change or a
  // sign-out drops them.
  const early = options.early ?? (options.fetch ? null : globalThis.smEarly) ?? {};
  function takeEarly(href, headers) {
    const e = early[href];
    if (!e) return null;
    delete early[href];
    return localNow() - e.at <= EARLY_MS && Object.keys(headers).length === 1 && headers.Accept === 'application/json' ? e : null;
  }
  function dropEarly() { for (const k of Object.keys(early)) delete early[k]; }
  // Whether those reads showed a slow network already (none answered within STALE_GRACE_MS): the first page's own reads
  // then need not wait that long to find it out again.
  const sent = Object.values(early);
  function earlySlow() {
    const t = localNow(), late = (e) => (e.got || t) - e.at > STALE_GRACE_MS;
    return sent.length > 0 && sent.every((e) => t - e.at <= EARLY_MS && late(e));
  }
  // Reads that decode stored logs take turns on the server: at most 4 per account running or waiting, one
  // more is 429 at once (docs/ui-api.md, "Answers that decode stored logs take turns"). A page that asks for
  // several at once (a chart per car) sends at most heavyMax of them, so two open pages fit.
  const heavyMax = options.heavyMax ?? 2;
  const heavy = { running: 0, waiting: [] };
  function heavyTurn(signal) {
    if (heavy.running < heavyMax) { heavy.running++; return Promise.resolve(); }
    return new Promise((resolve, reject) => {
      const w = { resolve, reject, signal, onAbort: null };
      w.onAbort = () => { heavy.waiting.splice(heavy.waiting.indexOf(w), 1); reject(abortError(signal)); };
      signal?.addEventListener('abort', w.onAbort, { once: true });
      heavy.waiting.push(w);
    });
  }
  function heavyDone() {
    const w = heavy.waiting.shift();
    if (!w) { heavy.running--; return; }
    w.signal?.removeEventListener('abort', w.onAbort);
    w.resolve();
  }

  const listeners = new Map(); // type -> Set(fn)
  function on(type, fn) {
    if (!listeners.has(type)) listeners.set(type, new Set());
    listeners.get(type).add(fn);
    return () => listeners.get(type)?.delete(fn);
  }
  function emit(type, detail) {
    for (const fn of [...(listeners.get(type) || [])]) { try { fn(detail); } catch (e) { console.error(e); } }
  }

  // Whether the server answers at all, for the frame's freshness note and its no-connection line. Any HTTP answer
  // counts; a kept answer of the service worker is none.
  const net = { ok: true, lastOkMs: null, lastFailMs: null };
  function markNet(ok) {
    const was = net.ok;
    net.ok = ok;
    if (ok) net.lastOkMs = localNow(); else net.lastFailMs = localNow();
    if (was !== ok || ok === false) emit('network', { ...net });
  }

  /** The full URL path for an API path and query: url('cars', { search: 'y' }) -> '/api/v1/cars?search=y'. */
  function url(path, params) {
    let p = String(path || '');
    if (!p.startsWith(base + '/') && p !== base) p = base + '/' + p.replace(/^\/+/, '');
    const q = new URLSearchParams();
    if (params) {
      for (const k of Object.keys(params).sort()) {
        const v = params[k];
        if (v == null || v === '' || (Array.isArray(v) && !v.length)) continue;
        q.append(k, encodeParam(v));
      }
    }
    const s = q.toString();
    return s ? `${p}${p.includes('?') ? '&' : '?'}${s}` : p;
  }

  async function toError(res, method, path) {
    let body = null;
    try { body = await res.json(); } catch { /* not JSON */ }
    const e = body && typeof body === 'object' && body.error && typeof body.error === 'object' ? body.error : {};
    const err = new ApiError({
      status: res.status, code: e.code || null, message: e.message || null, fields: e.fields || null,
      retryAfterMs: parseRetryAfter(res.headers?.get?.('Retry-After'), clock.now()), method, path,
    });
    // the code the answer itself carried (null for a proxy's bare 502 page): err.code falls back to a default
    err.sentCode = e.code || null;
    // the whole error object, for what a code carries beside its words (a car command's reason, needs, retry_after_s)
    err.detail = e;
    return err;
  }

  const timeoutError = (method, path) => new ApiError({ status: 0, code: 'timeout', message: 'The server took too long to answer. Try again.', method, path });

  function sleep(ms, signal) {
    return new Promise((resolve, reject) => {
      if (signal?.aborted) { reject(abortError(signal)); return; }
      const h = setT(() => { signal?.removeEventListener('abort', onAbort); resolve(); }, ms);
      function onAbort() { clearT(h); reject(abortError(signal)); }
      signal?.addEventListener('abort', onAbort, { once: true });
    });
  }

  // One HTTP exchange; signal is the request's own (shared requests have one per group of callers).
  async function exchange(method, path, opts) {
    if (method !== 'GET' || !HEAVY_PATH.test(url(path).slice(base.length))) return exchangeNow(method, path, opts);
    if (opts.signal?.aborted) throw abortError(opts.signal);
    await heavyTurn(opts.signal);
    try { return await exchangeNow(method, path, opts); } finally { heavyDone(); }
  }
  // meta (reads only) gets what the kept answers need: etag, noStore, staleMs (the worker's age of a stale
  // answer), staleFor (the address that one was for, when it is another), sum. etag sends If-None-Match: a 304
  // resolves to NOT_MODIFIED. retry429 false hands a read's 429 straight to the caller instead of waiting out a short
  // Retry-After here. mayEarly: a read boot.js sent will do.
  async function exchangeNow(method, path, { params, body, headers = {}, signal, accept = 'json', timeoutMs, etag = null, staleOk = false, priority = null, meta = null, retry429 = true, mayEarly = false }) {
    const href = url(path, params);
    const h = { ...headers };
    if (etag) h['If-None-Match'] = etag;
    if (staleOk) h[STALE_OK_HEADER] = '1';
    if (accept === 'json' && !('Accept' in h)) h.Accept = 'application/json';
    if (accept === 'csv' && !('Accept' in h)) h.Accept = 'text/csv';
    let payload;
    if (method !== 'GET' && method !== 'HEAD') {
      h[CSRF_HEADER] = '1';
      if (body !== undefined) {
        if (isRawBody(body)) payload = body;
        else { payload = JSON.stringify(body); if (!('Content-Type' in h)) h['Content-Type'] = 'application/json'; }
      }
    }
    // the timeout aborts the request, and tells "too slow" apart from "cancelled"
    const ctl = new AbortController();
    let timedOut = false;
    const onAbort = () => ctl.abort(signal.reason);
    if (signal) { if (signal.aborted) throw abortError(signal); signal.addEventListener('abort', onAbort, { once: true }); }
    const timer = timeoutMs > 0 ? setT(() => { timedOut = true; ctl.abort(); }, timeoutMs) : null;
    const until = timeoutMs > 0 ? localNow() + timeoutMs : Infinity;

    // a read is always asked again, but with the tag of the answer the browser kept: an unchanged answer comes
    // back as 304 with no body (the browser hands the kept one over); a change is never kept
    const began = mayEarly && method === 'GET' ? takeEarly(href, h) : null;
    if (began) ctl.signal.addEventListener('abort', () => began.stop.abort(), { once: true });
    for (let attempt = 0; ; attempt++) {
      const sent = began && attempt === 0 ? began.at : localNow();
      let res;
      try {
        // (with our own tag the browser's cache stays out of it, so the 304 reaches this code)
        const init = { method, headers: h, body: payload, signal: ctl.signal, credentials: 'same-origin', cache: method === 'GET' && !etag ? 'no-cache' : 'no-store' };
        if (priority) init.priority = priority;
        res = await (began && attempt === 0 ? began.res : doFetch(href, init));
      } catch (err) {
        clearT(timer);
        signal?.removeEventListener('abort', onAbort);
        if (timedOut) { markNet(false); throw timeoutError(method, path); }
        if (signal?.aborted || isAbort(err)) throw abortError(signal);
        markNet(false);
        askStream();
        throw new ApiError({ status: 0, code: 'network', method, path });
      }
      // (a kept answer of the service worker tells the server's time too, a little less exactly: only for the first)
      // (an answer that waited for the modules came in when boot.js got it, not now)
      const kept = res.headers?.get?.(STALE_HEADER) != null;
      if (!clock.known || !kept) clock.observeHeaders(res.headers, sent, (began && attempt === 0 && began.got) || localNow());
      observeBuild(res.headers?.get?.(BUILD_HEADER));
      // (a kept answer nobody asked for: the network failed under the worker; one asked for says nothing of it)
      if (!kept) markNet(true);
      else if (!staleOk) markNet(false);
      if (res.status === 429 && method === 'GET' && retry429 && attempt + 1 < (priority === 'low' ? BUSY_TRIES_AHEAD : BUSY_TRIES)) {
        const asked = parseRetryAfter(res.headers?.get?.('Retry-After'), clock.now());
        const wait = asked == null ? null : asked + Math.round(random() * BUSY_SPREAD_MS * 2 ** attempt);
        // (a wait past the end of the read's time: the 429 is what the caller hears, not "took too long")
        if (wait != null && asked <= retry429Ms && localNow() + wait < until) {
          try { await sleep(wait, ctl.signal); } catch { /* aborted or timed out: handled below */ }
          if (!ctl.signal.aborted) continue;
          clearT(timer);
          signal?.removeEventListener('abort', onAbort);
          if (timedOut) throw timeoutError(method, path);
          throw abortError(signal);
        }
      }
      try {
        if (res.status === 401) {
          const err = await toError(res, method, path);
          // car control refuses a request with an Authorization header (a reverse proxy's own): no session ended
          if (err.code === 'session_only') throw err;
          clearCache();
          // the routers' note that this browser is signed in (prefetch.js signedInHint) is no longer true
          try { globalThis.localStorage?.removeItem('sentrymate.signed-in'); } catch { /* storage off */ }
          forgetAllOrients(); // and the pack numbering kept under each car's id
          emit('unauthorized', { method, path });
          throw err;
        }
        if (res.status === 304 && etag) return NOT_MODIFIED;
        if (!res.ok) {
          const err = await toError(res, method, path);
          // the rule asks every account for two-step sign-in and this one has none: all it may do is set it up
          if (res.status === 403 && err.code === 'two_step_setup') emit('two_step_setup', { method, path });
          throw err;
        }
        if (meta) {
          const hd = (k) => res.headers?.get?.(k) ?? null;
          meta.etag = hd('ETag');
          meta.noStore = /\bno-store\b/i.test(hd('Cache-Control') || '');
          const age = hd(STALE_HEADER);
          meta.staleMs = age != null && /^\d+$/.test(age.trim()) ? +age : null;
          meta.staleFor = hd(STALE_FOR_HEADER);
        }
        if (res.status === 204 || method === 'HEAD') return null;
        if (accept === 'json') {
          const text = await res.text();
          if (meta) { meta.sum = textSum(text); meta.bytes = text.length; }
          if (!text) return null;
          try { return JSON.parse(text); } catch { throw new ApiError({ status: res.status, code: 'bad_response', message: 'The server sent an answer the page could not read.', method, path }); }
        }
        if (accept === 'blob') return await res.blob();
        return await res.text();
      } catch (err) {
        if (err instanceof ApiError) throw err;
        if (timedOut) throw timeoutError(method, path);
        if (signal?.aborted || isAbort(err)) throw abortError(signal);
        throw new ApiError({ status: 0, code: 'network', method, path });
      } finally {
        clearT(timer);
        signal?.removeEventListener('abort', onAbort);
      }
    }
  }

  // GETs in flight, shared by every caller asking for the same URL. Each caller can cancel its own
  // wait; the request itself is cancelled only when every caller has.
  const inflight = new Map();
  // writes counts the changes, so an answer that was under way during one is kept only to lend its tag;
  // epoch counts the times everything was forgotten (sign-out, 401), so such an answer is not kept at all.
  let writes = 0, epoch = 0;

  // The kept answers, the last used at the end: key -> { value, etag, sum, bytes, at, keep, dirty, warmAt }.
  // keep: asked for with maxAgeMs or keep (only those are reused by maxAgeMs). dirty: a change came after it,
  // so it is only asked again with its tag. warmAt: prefetched or just checked; taken at once for WARM_MS.
  const memMax = options.cacheEntries ?? 200;
  const memMaxBytes = options.cacheBytes ?? 4 * 1024 * 1024;
  const mem = new Map();
  let memBytes = 0;
  // A period that ends now (to_ms = the time it was asked) gives every read a new address. The last kept answer
  // of the same read without the period's ends: periodKey -> key (see similar()).
  const byPeriod = new Map();
  function memDrop(key) {
    const e = mem.get(key);
    if (!e) return;
    memBytes -= e.bytes;
    mem.delete(key);
    if (e.pk && byPeriod.get(e.pk) === key) byPeriod.delete(e.pk);
  }
  function memPut(key, e) {
    memDrop(key);
    if (e.bytes > memMaxBytes) return;
    e.pk = periodKey(key)?.pk || null;
    if (e.pk) byPeriod.set(e.pk, key);
    mem.set(key, e);
    memBytes += e.bytes;
    for (const k of mem.keys()) {
      if (mem.size <= memMax && memBytes <= memMaxBytes) break;
      memDrop(k);
    }
  }
  function memUse(key) {
    const e = mem.get(key);
    if (e) { mem.delete(key); mem.set(key, e); }
    return e;
  }
  /** Forget every kept answer, and let no read under way join or fill it (sign-out, a 401). */
  function clearCache() {
    mem.clear();
    byPeriod.clear();
    memBytes = 0;
    inflight.clear();
    dropEarly();
    epoch++;
  }
  function markAllDirty() { for (const e of mem.values()) { e.dirty = true; e.warmAt = 0; } }

  function join(entry, signal, key) {
    entry.refs++;
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      if (--entry.refs === 0 && !entry.settled) {
        entry.controller.abort();
        if (inflight.get(key) === entry) inflight.delete(key);
      }
    };
    if (!signal) return entry.promise.finally(release);
    if (signal.aborted) { release(); return Promise.reject(abortError(signal)); }
    return new Promise((resolve, reject) => {
      const onAbort = () => { release(); reject(abortError(signal)); };
      signal.addEventListener('abort', onAbort, { once: true });
      entry.promise.then(
        (v) => { signal.removeEventListener('abort', onAbort); release(); resolve(v); },
        (e) => { signal.removeEventListener('abort', onAbort); release(); reject(e); },
      );
    });
  }

  // the request headers that change the answer, in one order: names in lower case, sorted
  function headerKey(headers) {
    if (!headers) return '';
    const e = Object.entries(headers).map(([k, v]) => [String(k).toLowerCase(), String(v)]).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
    return e.length ? ' ' + JSON.stringify(e) : '';
  }
  // the account's own time zone is part of the key: the server groups days in it, so an answer kept under one zone
  // is never handed over (not even for a moment) once another is chosen
  const keyOf = (href, opts) => 'GET ' + href + ' ' + (opts.accept || 'json') + headerKey(opts.headers) + zoneKey();
  const zoneKey = () => { const z = getAccountZone(); return z ? ` tz:${z}` : ''; };

  // key -> { pk: the key without from_ms and to_ms, from, to }, for a read with a to_ms
  function periodKey(key) {
    const m = /^GET ([^? ]*)\?([^ ]*)( .*)$/.exec(key);
    if (!m || !/(^|&)to_ms=/.test(m[2])) return null;
    const q = new URLSearchParams(m[2]);
    const from = q.has('from_ms') ? +q.get('from_ms') : null, to = +q.get('to_ms');
    q.delete('from_ms');
    q.delete('to_ms');
    return { pk: `GET ${m[1]}?${q}${m[3]}`, from, to };
  }
  // A kept answer of the same read for a period that ended earlier: the asked period ends now (within 2 min)
  // and has the same start, or the same length (24 h). Only a stand-in: it is shown stale (or, warm, as a
  // prefetch made a moment ago), and its tag goes with the fresh read (the same body answers 304).
  function similar(key) {
    const a = periodKey(key);
    if (!a || !Number.isFinite(a.to) || Math.abs(clock.now() - a.to) > 120000) return null;
    const k = byPeriod.get(a.pk);
    const e = k && k !== key ? mem.get(k) : null;
    if (!e) return null;
    // a page of a list with more to come carries a cursor made for its own period's end: asked with another one the
    // server answers 400, so such a page is never a stand-in
    if (e.value && typeof e.value === 'object' && e.value.next != null) return null;
    const b = periodKey(k);
    if (!(b.to <= a.to) || !(b.from === a.from || (a.from != null && b.from != null && a.to - a.from === b.to - b.from))) return null;
    return { key: k, entry: e };
  }

  // One read, shared by everyone asking for key while it is under way (each caller joins it). A JSON answer is
  // kept unless the server says no-store; a kept answer's tag goes with it. extra: warm (prefetched, or a check
  // of a stale answer: the page takes it at once), priority, staleOk (the worker may answer from its memory).
  // entry.info is { etag, sum } of the answer once it is in; entry.stale says the worker answered from memory.
  function shared(key, path, params, opts, extra = {}) {
    // (extra.own: a read of its own, never one under way that began earlier; later callers join this one)
    let entry = inflight.get(key);
    if (entry && extra.own) { entry.superseded = true; entry = null; }
    if (entry) { if (extra.warm) entry.warm = true; return entry; }
    const controller = new AbortController();
    entry = { controller, refs: 0, settled: false, promise: null, warm: !!extra.warm, info: null, stale: false, staleFor: null };
    const e = entry, w = writes, ep = epoch;
    const accept = opts.accept || 'json';
    // the answer whose tag goes with the read: this read's kept one, or a similar one (extra.base)
    const kept = accept === 'json' && !extra.staleOk ? (mem.get(key) || extra.base || null) : null;
    const meta = accept === 'json' ? {} : null;
    e.promise = exchange('GET', path, {
      params, signal: controller.signal, headers: opts.headers, accept, timeoutMs: opts.timeoutMs ?? readTimeoutMs,
      etag: kept?.etag || null, staleOk: !!extra.staleOk, priority: extra.priority || null, meta,
      mayEarly: !kept?.etag && !extra.staleOk && !extra.own,
    }).then((value) => {
      if (e.superseded) {
        // a read of its own began after this one: only that one's answer is kept (this older one never over it)
        if (value === NOT_MODIFIED) { e.info = { etag: kept.etag, sum: kept.sum }; return kept.value; }
        if (meta) e.info = { etag: meta.etag || null, sum: meta.sum || null };
        return value;
      }
      const t = localNow();
      const keep = opts.maxAgeMs > 0 || !!opts.keep;
      if (value === NOT_MODIFIED) {
        e.info = { etag: kept.etag, sum: kept.sum };
        if (ep === epoch && mem.get(key) === kept) {
          memUse(key);
          kept.at = t;
          kept.keep ||= keep;
          if (w === writes) kept.dirty = false;
          if (e.warm && !kept.dirty) kept.warmAt = t;
        } else if (ep === epoch) {
          // the similar answer is this one's too
          const dirty = w !== writes;
          memPut(key, { value: kept.value, etag: kept.etag, sum: kept.sum, bytes: kept.bytes, at: t, keep, dirty, warmAt: e.warm && !dirty ? t : 0 });
        }
        return kept.value;
      }
      if (meta) {
        e.info = { etag: meta.etag || null, sum: meta.sum || null };
        e.stale = meta.staleMs != null;
        e.staleFor = meta.staleFor || null;
        if (meta.noStore) {
          // a no-store answer (the session's /me) is kept only for a caller that asked to keep it, and only for
          // reads with maxAgeMs: never revalidated, warmed or shown stale
          memDrop(key.replace(/ stale-ok$/, ''));
          if (keep && !e.stale && ep === epoch && value != null && w === writes) {
            memPut(key, { value, etag: null, sum: null, bytes: meta.bytes || 0, at: t, keep: true, dirty: false, warmAt: 0, noStore: true });
          }
        }
        // (a stale answer never goes over a newer one that came in meanwhile)
        else if (ep === epoch && value != null && !(e.stale && (mem.get(key.replace(/ stale-ok$/, ''))?.at ?? -Infinity) > t - meta.staleMs)) {
          const dirty = w !== writes;
          memPut(key.replace(/ stale-ok$/, ''), {
            value, etag: e.info.etag, sum: e.info.sum, bytes: meta.bytes || 0,
            // a stale answer from the worker is as old as it says, and never reused by maxAgeMs
            at: e.stale ? t - meta.staleMs : t, keep: keep && !e.stale, dirty, warmAt: e.warm && !dirty && !e.stale ? t : 0,
          });
        }
      }
      return value;
    }, (err) => {
      // a page that is not there any more (or may not be seen) is not kept
      if (err instanceof ApiError && err.status >= 400 && err.status < 500 && err.status !== 429) memDrop(key);
      throw err;
    }).finally(() => { e.settled = true; if (inflight.get(key) === e) inflight.delete(key); });
    e.promise.catch(() => {}); // a caller that left must not leave an unhandled rejection behind
    inflight.set(key, entry);
    return entry;
  }

  // the answer a page showed (stale) against the fresh one: true when they are the same
  const same = (a, b) => !!a && !!b && (a.etag && b.etag ? a.etag === b.etag : !!a.sum && a.sum === b.sum);

  // { v } when p resolves within STALE_GRACE_MS, else (or when it fails) null. The wait tells a fast network from a slow
  // one, so a page waits it out once: when it ran out before any of the page's reads was answered in time, the page's
  // next reads take what is kept at once (each step of a chain of reads would wait again for nothing).
  async function grace(p, tracker) {
    p.catch(() => {}); // (its failure is the business of whoever watches it)
    if (tracker.slow) return null;
    let late = false;
    const r = await Promise.race([p.then((v) => ({ v }), () => null), new Promise((done) => setTimeout(() => { late = true; done(null); }, STALE_GRACE_MS))]);
    if (r) tracker.quick = true;
    else if (late && !tracker.quick) tracker.slow = true;
    return r;
  }

  /**
   * GET an API path; resolves to the parsed JSON (treat it as read-only: callers asking at the same time
   * share it, and it may be the kept answer). Identical reads in flight (same URL, same accept, same headers)
   * are sent once and every caller gets the one answer; only GETs are shared, never a change or the event stream.
   * opts: signal, maxAgeMs (reuse a kept result this young), keep (keep this answer for callers that pass
   * maxAgeMs, without reusing an older one: the frame's own reads, which a page loaded at the same time asks
   * for again), timeoutMs, headers, stale (a staleTracker(): a kept answer comes at once while the fresh one
   * is asked for; see staleTracker), except (with stale: names of fields the page does not take from this answer; a
   * fresh answer that differs in nothing else is no change), fresh (asked now: no kept answer is taken, not even a
   * warm one, and no read under way that began earlier is joined; its answer is kept as any other).
   */
  function get(path, params, opts = {}) {
    const href = url(path, params);
    const key = keyOf(href, opts);
    if (opts.fresh) return join(shared(key, path, params, opts, { own: true }), opts.signal, key);
    const json = (opts.accept || 'json') === 'json';
    const own = json ? mem.get(key) : null;
    const near = json && !own ? similar(key) : null;
    const kept = own || near?.entry || null;
    const tracker = json && opts.stale && opts.stale.open ? opts.stale : null;
    if (own?.noStore) {
      if (opts.maxAgeMs > 0 && localNow() - own.at <= opts.maxAgeMs) { memUse(key); return Promise.resolve(own.value); }
      return join(shared(key, path, params, opts), opts.signal, key);
    }
    if (kept && !kept.dirty) {
      const t = localNow();
      if ((own && opts.maxAgeMs > 0 && kept.keep && t - kept.at <= opts.maxAgeMs) || (kept.warmAt && t - kept.warmAt <= WARM_MS)) {
        memUse(near ? near.key : key);
        return Promise.resolve(kept.value);
      }
      if (tracker) {
        // the fresh answer if it is in within STALE_GRACE_MS (a fast network: drawn once), else the kept one now
        // and the fresh one after it
        memUse(near ? near.key : key);
        const e = shared(key, path, params, opts, { warm: true, base: near?.entry });
        const fresh = join(e, null, key);
        const was = kept.value;
        return grace(fresh, tracker).then((r) => {
          if (r) return r.v;
          tracker.watch(fresh.then((v) => same(kept, e.info) || sameShown(was, v, periodKey(near ? near.key : key), periodKey(key), opts.except)));
          return was;
        });
      }
    }
    if (near) return join(shared(key, path, params, opts, { base: near.entry }), opts.signal, key);
    if (!kept && tracker?.worker) {
      // the first page after a reload: the worker may have the answer in its memory
      // (asked for only when the network's answer is not in within STALE_GRACE_MS). The network's answer is warm:
      // the page built again because it differs from the worker's takes it at once, not with another request
      const e = shared(key, path, params, opts, { warm: true });
      const fresh = join(e, opts.signal, key);
      return grace(fresh, tracker).then((r) => {
        if (r) return r.v;
        if (!tracker.open) return fresh;
        const w = shared(key + ' stale-ok', path, params, opts, { staleOk: true });
        return join(w, opts.signal, key + ' stale-ok').then((value) => {
          if (w.stale) {
            const asked = periodKey(key);
            const was = w.staleFor ? periodKey(`GET ${w.staleFor} json`) : asked;
            tracker.watch(fresh.then((v) => same(w.info, e.info) || sameShown(value, v, was, asked, opts.except)));
          }
          return value;
        }, () => fresh);
      });
    }
    return join(shared(key, path, params, opts), opts.signal, key);
  }

  /**
   * Warm the kept answer of a read a page is about to make (the same path, params and opts it will use), at a
   * low priority; joins the same read under way. Resolves to the answer, or null when it failed. The page then
   * takes it at once (for 10 s; a change or a 'rows' event ends that). A read the page makes with maxAgeMs is not
   * asked for while its kept answer is that young. opts also: signal (a caller that leaves cancels the read, as get()'s
   * does), priority (instead of the low one).
   */
  function prefetch(path, params, opts = {}) {
    const key = keyOf(url(path, params), opts);
    const near = mem.has(key) ? null : similar(key);
    const kept = mem.get(key) || near?.entry;
    const t = localNow();
    if (kept && !kept.dirty && ((kept.warmAt && t - kept.warmAt <= WARM_MS) || (!near && opts.maxAgeMs > 0 && kept.keep && t - kept.at <= opts.maxAgeMs))) return Promise.resolve(kept.value);
    return join(shared(key, path, params, { ...opts, accept: 'json' }, { warm: true, priority: opts.priority || 'low', base: near?.entry }), opts.signal, key).catch(() => null);
  }

  /**
   * For a page's first reads: get(..., { stale: tracker }) takes a kept answer at once (or, with worker, the
   * service worker's, the first page after a reload) and asks for the fresh one at the same time.
   * onStale() when the first stale answer goes out; onFresh({ changed, failed }) once every stale answer
   * shown has its fresh one (changed: one of them differs; failed: one could not be asked for). close() takes no
   * more stale answers (the page is drawn); stop() ends it (the page was left).
   */
  function staleTracker({ worker = false, onStale = null, onFresh = null } = {}) {
    let pending = 0, changed = false, failed = false, open = true, done = false;
    const call = (f, a) => { try { f?.(a); } catch (e) { console.error(e); } };
    return {
      worker,
      // what grace() found of the network: an answer came in time, or none did (the reads boot.js sent may have said so)
      quick: false, slow: worker && earlySlow(),
      get open() { return open && !done; },
      get stale() { return pending > 0; },
      watch(p) {
        if (done) { p.catch(() => {}); return; }
        if (pending++ === 0) call(onStale);
        p.then((s) => { if (!s) changed = true; }, (e) => { if (!isAbort(e)) failed = true; }).finally(() => {
          if (--pending > 0 || done) return;
          const r = { changed, failed };
          changed = failed = false;
          call(onFresh, r);
        });
      },
      close() { open = false; },
      stop() { done = true; open = false; },
    };
  }

  /** Drop kept results (all, or those whose path starts with prefix). */
  function invalidate(prefix = '') {
    const p = prefix ? url(prefix) : '';
    for (const k of [...mem.keys()]) if (!p || k.startsWith('GET ' + p)) memDrop(k);
  }

  /**
   * Change something: send('PATCH', 'me/preferences', { theme: 'dark' }). Adds the CSRF header and a JSON
   * body (a Blob, ArrayBuffer or FormData body is sent as it is). Resolves to the JSON answer or null.
   * Every kept answer is asked again afterwards (a change may change any read); signing out forgets them.
   * opts: signal, headers, timeoutMs, params, only (the one path whose answer the change alters, 'me/preferences' say:
   * every other kept answer, and every other read under way, stays good).
   */
  async function send(method, path, body, opts = {}) {
    const m = String(method).toUpperCase();
    if (m === 'GET') return get(path, opts.params, opts);
    // a GET started before this change must not answer a caller who asks after it
    const only = opts.only ? url(opts.only) : null;
    const outdate = () => {
      if (!only) { markAllDirty(); return; }
      const hit = (key) => key.slice(4).split(/[ ?]/, 1)[0] === only; // ('GET ' + address + ' ' + ...)
      for (const [k, e] of mem) if (hit(k)) { e.dirty = true; e.warmAt = 0; }
      // (one under way answers those who wait for it and is not kept)
      for (const [k, e] of [...inflight]) if (hit(k)) { e.superseded = true; inflight.delete(k); }
    };
    if (only) delete early[only];
    else { inflight.clear(); dropEarly(); writes++; }
    outdate();
    try {
      const r = await exchange(m, path, { params: opts.params, body, headers: opts.headers, signal: opts.signal, accept: opts.accept || 'json', timeoutMs: opts.timeoutMs ?? readTimeoutMs * 2 });
      if (m === 'DELETE' && url(path, opts.params) === url('session')) clearCache();
      return r;
    } finally {
      outdate();
    }
  }

  /** One page of a list: { items, next, ... }. opts.after and opts.limit, or the same keys in params. */
  function page(path, params = {}, opts = {}) {
    const q = { ...params };
    if (opts.after !== undefined) q.after = opts.after;
    if (opts.limit !== undefined) q.limit = opts.limit;
    return get(path, q, opts);
  }

  /**
   * Every item of a cursor-paged list, fetched page by page as you read:
   *   for await (const d of api.list(apiPath`cars/${car}/drives`, { from_ms })) ...
   * The result also has pages() (each page as it comes) and all({ max }) (an array).
   * opts: signal, limit (page size), max (stop after this many items).
   */
  function list(path, params = {}, opts = {}) {
    const max = opts.max ?? Infinity;
    async function* pages() {
      let after = params.after ?? null;
      const seen = new Set();
      for (;;) {
        const pg = await page(path, params, { ...opts, after, limit: opts.limit ?? params.limit });
        yield pg;
        const next = pg && pg.next;
        if (!next || seen.has(next)) return; // a cursor seen before would loop forever
        seen.add(next);
        after = next;
      }
    }
    async function* items() {
      let n = 0;
      if (n >= max) return;
      for await (const pg of pages()) {
        for (const item of (pg && pg.items) || []) {
          yield item;
          if (++n >= max) return;
        }
      }
    }
    return {
      [Symbol.asyncIterator]: items,
      pages,
      async all({ max: m } = {}) {
        const out = [];
        for await (const x of items()) { out.push(x); if (m != null && out.length >= m) break; }
        return out;
      },
    };
  }

  /**
   * Page-at-a-time loading for a table with a "Show more" button:
   *   const p = api.pager(apiPath`cars/${car}/charges`, { from_ms }, { limit: 50 });
   *   await p.more(); p.items; p.done; p.last (the last page, with its summary or totals)
   * opts.first: the limit of the first page alone (a list that comes back as long as it was left); the pages after it have
   * opts.limit. more() while a page is loading returns the same promise. reset(params) starts again.
   */
  function pager(path, params = {}, opts = {}) {
    let q = { ...params }, after = null, done = false, busy = null, gen = 0, last = null;
    let items = [];
    return {
      get items() { return items; },
      get done() { return done; },
      get loading() { return !!busy; },
      get last() { return last; },
      more() {
        if (done) return Promise.resolve([]);
        if (busy) return busy;
        const g = gen;
        busy = page(path, q, { ...opts, after: after ?? undefined, limit: after == null ? opts.first ?? opts.limit : opts.limit })
          .then((pg) => {
            if (g !== gen) return [];
            last = pg;
            const got = (pg && pg.items) || [];
            items = items.concat(got);
            done = !(pg && pg.next) || pg.next === after;
            after = pg && pg.next;
            return got;
          })
          .finally(() => { if (g === gen) busy = null; });
        return busy;
      },
      reset(newParams) {
        gen++;
        if (newParams) q = { ...newParams };
        after = null; done = false; busy = null; last = null; items = [];
      },
    };
  }

  /** A link for a Download CSV button: the list's path and filters with format=csv. */
  function csvUrl(path, params = {}) {
    const q = { ...params, format: 'csv' };
    delete q.after;
    delete q.limit;
    return url(path, q);
  }

  /* ---------------------------------------------------------------- server-sent events */

  // How the stream comes back after it drops. While an outage is young (the first OUTAGE_FAST_MS, a server
  // restart) the page asks /me every 1-2 s and connects the moment it answers, so it is live again within about
  // 2 s of the server. Only an outage longer than that, or a server that answers /me with 5xx or 429, backs off
  // (2 s, 4 s ... up to BACKOFF_MAX_MS), and never sooner than a Retry-After it sent (notBefore). The browser
  // coming online, the tab coming back into view and a page shown again from the back-forward cache connect at
  // once, unless the server asked for that wait. The server sends a `ping` event with every
  // keep-alive (every 15 s, crates/web/src/events.rs KEEP_ALIVE): a stream silent for WATCHDOG_MS is taken for
  // a half-dead socket (a frozen host, a dropped NAT entry) and opened again.
  // A tab nobody looks at for PAUSE_MS (hidden, or opened in the background and never shown) closes its stream and
  // asks for nothing: its state is 'paused' until it comes into view. A `rows` event is sent once, so those of the
  // time without a stream are lost: once the next one is open and has sent its cars' Nows (`nows`), every car heard
  // of gets one made-up `rows` event over all its kinds and all time, and each page reads what it shows again.
  const hub = {
    subs: new Set(), es: null, timer: null, failures: 0, state: 'closed', retryInMs: null,
    outageAt: null, backoff: 0, slow: false, notBefore: 0, lastByteAt: 0, watchdog: null,
    pauseT: null,       // the timer of a hidden tab's pause
    cars: new Set(),    // every car heard in a `now` since the page started
    here: new Set(),    // and those heard on this very stream
    missed: null,       // rows may have been missed: 'now' (tell as the stream is back) or 'later' (spread, an outage)
    missedT: null,
  };
  const hidden = () => docTarget?.visibilityState === 'hidden';
  function setEventState(state, retryInMs = null) {
    hub.state = state;
    hub.retryInMs = retryInMs;
    const info = { state, retryInMs, failures: hub.failures };
    for (const s of [...hub.subs]) { try { s.onStatus?.(info); } catch (e) { console.error(e); } }
    emit('events', info);
  }
  function deliver(type, ev) {
    let data = null;
    try { data = ev.data ? JSON.parse(ev.data) : null; } catch { data = ev.data; }
    const t = type === 'message' && data && typeof data.type === 'string' ? data.type : type;
    const msg = { type: t, data, id: ev.lastEventId || null };
    // a drive or charge changed: a prefetched answer is asked for again, one still on its way too
    if (t === 'rows') {
      for (const e of mem.values()) e.warmAt = 0;
      for (const e of inflight.values()) e.warm = false;
    }
    if (t === 'now' && data?.car) { hub.cars.add(data.car); hub.here.add(data.car); }
    if (t === 'fleet' && data?.change === 'removed') { hub.cars.delete(data.car); hub.here.delete(data.car); }
    for (const s of [...hub.subs]) {
      if (s.types && !s.types.includes(t)) continue;
      try { s.onEvent(msg); } catch (e) { console.error(e); }
    }
    if (t === 'nows') {
      // (every car's Now was in it: a car not among them is not this account's any more)
      if (data?.complete === true) hub.cars = new Set(hub.here);
      if (hub.missed === 'now') tellMissed();
      else if (hub.missed && !hub.missedT) hub.missedT = setT(tellMissed, Math.round(MISSED_WAIT_MS + random() * MISSED_SPREAD_MS));
    }
  }
  function forgetMissedTimer() { if (hub.missedT) { clearT(hub.missedT); hub.missedT = null; } }
  /** The made-up `rows` event of every car, for what the server sent while there was no stream. */
  function tellMissed() {
    forgetMissedTimer();
    hub.missed = null;
    for (const car of [...hub.cars]) {
      deliver('rows', { data: JSON.stringify({ car, kinds: ROW_KINDS, from_ms: 0, to_ms: Number.MAX_SAFE_INTEGER }) });
    }
  }
  function heard() { hub.lastByteAt = localNow(); }
  function stopWatchdog() { if (hub.watchdog) { clearT(hub.watchdog); hub.watchdog = null; } }
  function armWatchdog(ms = WATCHDOG_MS) {
    stopWatchdog();
    hub.watchdog = setT(() => {
      hub.watchdog = null;
      if (!hub.es) return;
      const silent = localNow() - hub.lastByteAt;
      if (silent >= WATCHDOG_MS) streamLost(true);
      else armWatchdog(WATCHDOG_MS - silent);
    }, ms);
  }
  /** The stream is gone (an error, or the watchdog heard nothing): close it and come back (at once when `now`). */
  function streamLost(now = false) {
    stopWatchdog();
    forgetMissedTimer();
    if (hub.es) { hub.es.close(); hub.es = null; }
    hub.missed = 'later';
    if (hub.outageAt == null) hub.outageAt = localNow();
    if (now) connect();
    else scheduleReconnect();
  }
  /**
   * A read got no answer while the stream still says it is open: a network that went away leaves the socket as it was,
   * silent, until the watchdog's 35 s are over, and the page would say "Connected" beside its error. /me is asked once;
   * no answer to that either, and nothing heard on the stream meanwhile: the stream is lost now.
   */
  let asking = false;
  async function askStream() {
    const es = hub.es;
    if (asking || !es || hub.state !== 'open') return;
    asking = true;
    const from = localNow(), meta = {};
    let there = true;
    try {
      await exchange('GET', 'me', { timeoutMs: FAST_PROBE_TIMEOUT_MS, meta, retry429: false });
      there = meta.staleMs == null; // (the service worker's kept copy is no answer)
    } catch (e) { there = !(e instanceof ApiError && e.status === 0); } finally { asking = false; }
    if (!there && hub.es === es && hub.state === 'open' && hub.lastByteAt <= from) streamLost();
  }
  function stopPauseTimer() { if (hub.pauseT) { clearT(hub.pauseT); hub.pauseT = null; } }
  /** Hidden: pause in PAUSE_MS, unless the tab is looked at before that. */
  function pauseSoon() {
    if (hub.pauseT || !hidden() || !hub.subs.size || hub.state === 'paused') return;
    hub.pauseT = setT(() => { hub.pauseT = null; if (hidden()) pause(); }, PAUSE_MS);
  }
  /** Let go of the stream and of every timer of it until wake(). A wait the server asked for (notBefore) still counts. */
  function pause() {
    if (!hub.subs.size || hub.state === 'signed_out' || hub.state === 'unsupported') return;
    stopPauseTimer();
    stopWatchdog();
    forgetMissedTimer();
    if (hub.timer) { clearT(hub.timer); hub.timer = null; }
    if (hub.es) { hub.es.close(); hub.es = null; }
    hub.missed = 'now';
    setEventState('paused');
  }
  function connect() {
    if (hub.timer) { clearT(hub.timer); hub.timer = null; }
    if (!hub.subs.size) return;
    if (typeof EventSourceImpl !== 'function') { setEventState('unsupported'); return; }
    pauseSoon(); // (a tab opened in the background never says it is hidden)
    setEventState('connecting');
    let es;
    try { es = new EventSourceImpl(url('events')); } catch { if (hub.outageAt == null) hub.outageAt = localNow(); scheduleReconnect(); return; }
    hub.es = es;
    hub.here = new Set();
    heard();
    armWatchdog(); // also a connection that never opens
    for (const type of [...EVENT_TYPES, 'message']) es.addEventListener(type, (ev) => { heard(); deliver(type, ev); });
    es.addEventListener('ping', heard);
    es.addEventListener('open', () => {
      if (hub.es !== es) return;
      hub.failures = 0; hub.backoff = 0; hub.slow = false; hub.notBefore = 0; hub.outageAt = null;
      heard();
      setEventState('open');
      armWatchdog();
    });
    es.addEventListener('error', () => {
      if (hub.es !== es) return;
      // closed by hand: the browser's own retry (the server's `retry: 3000`) would not ask whether the
      // session is still there
      streamLost();
    });
  }
  function scheduleReconnect() {
    if (!hub.subs.size || hub.timer || hub.state === 'paused') return;
    let delay;
    const young = hub.outageAt != null && localNow() - hub.outageAt < OUTAGE_FAST_MS;
    if (young && !hub.slow) {
      // a restart: ask again every 1-2 s, at a random point so many tabs do not come back at once
      delay = Math.round(FAST_RETRY_MS + random() * FAST_RETRY_MS);
    } else {
      // 2 s, 4 s ... up to BACKOFF_MAX_MS, each between half and all of that
      const ceiling = Math.min(BACKOFF_MAX_MS, 2000 * 2 ** hub.backoff);
      delay = Math.round(ceiling / 2 + random() * (ceiling / 2));
      hub.backoff++;
    }
    hub.failures++;
    setEventState('reconnecting', delay);
    hub.timer = setT(() => { hub.timer = null; return attempt(); }, delay);
  }
  /** Ask /me whether the server is back (an EventSource cannot see a 401 or a 503), then connect. */
  async function attempt() {
    if (!hub.subs.size || hub.es || hub.state === 'paused') return;
    const young = hub.outageAt != null && localNow() - hub.outageAt < OUTAGE_FAST_MS;
    const meta = {};
    try {
      // a 429 comes straight back (not waited out under the short timeout and turned into "no answer"): its
      // Retry-After is honoured below
      await exchange('GET', 'me', { timeoutMs: young ? FAST_PROBE_TIMEOUT_MS : 15000, meta, retry429: false });
      // the service worker's kept copy (the network failed under it) is no answer: the server is still away
      if (meta.staleMs != null) throw new ApiError({ status: 0, code: 'network', method: 'GET', path: 'me' });
    } catch (e) {
      if (!hub.subs.size || hub.es || hub.timer || hub.state === 'paused') return; // stopped, paused, or connected meanwhile
      if (e instanceof ApiError && e.status === 401) { setEventState('signed_out'); return; }
      // early in an outage a reverse proxy answers 502 or 504 (or another bare 5xx) for the restarting
      // server at once: that is no answer from the server, so the 1-2 s asks go on. Only a 5xx the server
      // sent itself, a 429 or a Retry-After backs off.
      const proxied = young && e instanceof ApiError && e.status >= 500 && !(e.retryAfterMs > 0)
        && (e.status === 502 || e.status === 504 || e.sentCode == null);
      if (proxied) { scheduleReconnect(); return; }
      if (e instanceof ApiError && (e.status === 429 || e.status >= 500)) {
        // the server is up but busy or failing: back off, at least as long as it asks. Nothing (a wake-up
        // included) asks again before that.
        hub.slow = true;
        scheduleReconnect();
        const asked = Math.min(e.retryAfterMs > 0 ? e.retryAfterMs : 0, RETRY_AFTER_MAX_MS);
        if (asked > (hub.retryInMs ?? 0) && hub.timer) {
          clearT(hub.timer);
          setEventState('reconnecting', asked);
          hub.timer = setT(() => { hub.timer = null; return attempt(); }, asked);
        }
        if (hub.timer) hub.notBefore = localNow() + (hub.retryInMs ?? 0);
        return;
      }
      if (e instanceof ApiError && e.status === 0) { scheduleReconnect(); return; } // no answer: still away
      // any other answer means the server is there: connect
    }
    if (!hub.subs.size || hub.es || hub.state === 'signed_out' || hub.state === 'paused') return;
    hub.failures = 0;
    hub.slow = false;
    hub.notBefore = 0;
    connect();
  }
  /** The browser came online, the tab came into view, or the page was shown again: do not wait for a timer. */
  function wake() {
    if (!hub.subs.size || hub.state === 'signed_out' || hub.state === 'unsupported') return;
    // (the browser came online, heard by a tab nobody looks at)
    if (hub.state === 'paused' && hidden()) return;
    if (hub.es) {
      // an open stream that went quiet while the tab slept, or one the back-forward cache closed
      if (hub.es.readyState !== 2 && localNow() - hub.lastByteAt < WATCHDOG_MS) return;
      if (hidden()) { streamLost(true); return; }
      // (looked at again: as after a pause, whose timer slept with the computer)
      pause();
    }
    // the server answered 429 or 5xx: the wait it asked for (or the backoff after a failure) stands, so many tabs
    // coming back into view do not all ask a busy server at once
    const left = hub.notBefore - localNow();
    if (left > 0) {
      if (hub.state === 'paused') { // (its timer went with the pause)
        setEventState('reconnecting', left);
        hub.timer = setT(() => { hub.timer = null; return attempt(); }, left);
      }
      return;
    }
    if (hub.timer) { clearT(hub.timer); hub.timer = null; }
    // (what went wrong before the pause says nothing of the server now)
    if (hub.state === 'paused') { hub.outageAt = null; hub.backoff = 0; }
    hub.failures = 0;
    hub.slow = false;
    connect();
  }
  if (typeof winTarget?.addEventListener === 'function') {
    winTarget.addEventListener('online', wake);
    winTarget.addEventListener('pageshow', wake);
    // (no network at all: the open stream is dead, whatever its socket says; /me is asked as after any drop)
    winTarget.addEventListener('offline', () => { if (hub.es && hub.state === 'open') streamLost(); });
  }
  if (typeof docTarget?.addEventListener === 'function') {
    docTarget.addEventListener('visibilitychange', () => { if (hidden()) pauseSoon(); else { stopPauseTimer(); wake(); } });
  }
  /** Nothing of the last stream is owed to the next one (nobody listened, or another account signs in). */
  function forgetCars() {
    forgetMissedTimer();
    hub.missed = null;
    hub.cars.clear();
    hub.here.clear();
  }
  function closeHub() {
    if (hub.timer) { clearT(hub.timer); hub.timer = null; }
    stopPauseTimer();
    stopWatchdog();
    forgetCars();
    if (hub.es) { hub.es.close(); hub.es = null; }
    hub.failures = 0; hub.backoff = 0; hub.slow = false; hub.notBefore = 0; hub.outageAt = null;
    setEventState('closed');
  }

  /**
   * Follow /api/v1/events. onEvent({ type, data, id }) for every event (or only opts.types). One connection
   * is shared by every caller and closed when the last one stops. opts: types, signal, onStatus(info) with
   * info.state 'connecting' | 'open' | 'reconnecting' (info.retryInMs) | 'paused' (a tab nobody looks at) |
   * 'signed_out' | 'closed'. A stream that comes back after a pause or an outage brings one `rows` event per car over
   * all its kinds and all time, for the ones missed.
   * Returns stop(). After a sign-in, call reconnectEvents().
   */
  function events(onEvent, opts = {}) {
    const sub = { onEvent, types: opts.types ? [...opts.types] : null, onStatus: opts.onStatus || null };
    if (opts.signal?.aborted) return () => {};
    hub.subs.add(sub);
    if (!hub.es && !hub.timer && hub.state !== 'signed_out' && hub.state !== 'paused') connect();
    else sub.onStatus?.({ state: hub.state, retryInMs: hub.retryInMs, failures: hub.failures });
    let stopped = false;
    const stop = () => {
      if (stopped) return;
      stopped = true;
      hub.subs.delete(sub);
      opts.signal?.removeEventListener('abort', stop);
      if (!hub.subs.size) closeHub();
    };
    opts.signal?.addEventListener('abort', stop, { once: true });
    return stop;
  }
  /** Connect again now (after signing in, or a "Reconnect" button). */
  function reconnectEvents() {
    if (hub.timer) { clearT(hub.timer); hub.timer = null; }
    stopWatchdog();
    forgetCars();
    if (hub.es) { hub.es.close(); hub.es = null; }
    hub.failures = 0; hub.backoff = 0; hub.slow = false; hub.notBefore = 0;
    hub.state = 'closed';
    if (hub.subs.size) connect();
  }

  /* ---------------------------------------------------------------- scopes */

  /**
   * A client for one page: every call made through it is cancelled by abort() (call it when the page is
   * left). Pass a parent signal to tie it to something larger.
   */
  function scope(parentSignal = null) {
    const ctl = new AbortController();
    if (parentSignal) {
      if (parentSignal.aborted) ctl.abort(parentSignal.reason);
      else parentSignal.addEventListener('abort', () => ctl.abort(parentSignal.reason), { once: true });
    }
    const s = ctl.signal;
    const o = (opts = {}) => ({ ...opts, signal: anySignal([opts.signal, s]) });
    return {
      signal: s,
      get aborted() { return s.aborted; },
      abort: (reason) => ctl.abort(reason),
      get: (path, params, opts) => get(path, params, o(opts)),
      prefetch,
      page: (path, params, opts) => page(path, params, o(opts)),
      list: (path, params, opts) => list(path, params, o(opts)),
      pager: (path, params, opts) => pager(path, params, o(opts)),
      send: (method, path, body, opts) => send(method, path, body, o(opts)),
      post: (path, body, opts) => send('POST', path, body, o(opts)),
      put: (path, body, opts) => send('PUT', path, body, o(opts)),
      patch: (path, body, opts) => send('PATCH', path, body, o(opts)),
      del: (path, opts) => send('DELETE', path, undefined, o(opts)),
      events: (onEvent, opts) => events(onEvent, o(opts)),
      csvUrl, url, now: clock.now, on,
    };
  }

  return {
    get, page, list, pager, send,
    post: (path, body, opts) => send('POST', path, body, opts),
    put: (path, body, opts) => send('PUT', path, body, opts),
    patch: (path, body, opts) => send('PATCH', path, body, opts),
    del: (path, opts) => send('DELETE', path, undefined, opts),
    csvUrl, url, invalidate, events, reconnectEvents, scope, on, prefetch, staleTracker,
    /** Forget every kept answer (signing out does it by itself). */
    clearApiCache: clearCache,
    /** How many answers are kept, and their size: { entries, bytes }. */
    cacheSize: () => ({ entries: mem.size, bytes: memBytes }),
    /** The server's time now, in ms (falls back to this browser's clock until a response has arrived). */
    now: clock.now,
    clock,
    /** { ok, lastOkMs, lastFailMs }: whether the last call reached the server. */
    network: () => ({ ...net }),
    /** The live-events connection: { state, retryInMs, failures }. */
    eventsState: () => ({ state: hub.state, retryInMs: hub.retryInMs, failures: hub.failures }),
  };
}

const client = createClient();
/** The page's client; the named exports below are its methods. */
export default client;
export const {
  get, page, list, pager, send, post, put, patch, del, csvUrl, url, invalidate,
  events, reconnectEvents, scope, on, now, clock, network, eventsState,
  prefetch, staleTracker, clearApiCache, cacheSize,
} = client;
