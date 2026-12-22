// The signed-in person and their preferences (/api/v1/me, /api/v1/me/preferences).
//
// loadSession() reads both once at start; applyPrefs() puts units, range, theme, language and the
// Interface size into effect (shared/units.js, shared/i18n.js, core/display.js). savePrefs(patch) applies at
// once, then saves; a `prefs` event from another device or a server default changing applies too.

import * as api from '../shared/api.js';
import { setUnits, unitsFrom, sameUnits, getUnits } from '../shared/units.js';
import { setLocale } from '../shared/i18n.js';
import { setAccountZone } from '../shared/time.js';
import { applyInterface, applyTheme } from './display.js';
import { setCarPrefs } from '../shared/state.js';

let me = null;
let prefs = null;
let told = null;      // the preferences as the server last said them: prefs is this with the changes under way over it
const pending = [];   // the changes under way, oldest first: { patch, done }
const subs = new Set();

/** The signed-in account ({ id, name, role: 'admin' | 'watch', cars }) or null. */
export const getMe = () => me;
/** True when the account is an admin (may change settings and car data). */
export const isAdmin = () => me?.role === 'admin';
/** The preferences now (the /me/preferences object) or null before they loaded. */
export const getPrefs = () => prefs;

/** f(prefs) after the preferences changed (here, on another device, or a server default). Returns off(). */
export function onPrefs(f) { subs.add(f); return () => subs.delete(f); }

/** Put preferences into effect: units, range, theme, language, Interface size and Follow screen size. */
export function applyPrefs(p) {
  if (!p) return;
  told = p;
  put();
}
const over = (p, patch) => ({ ...p, ...patch, units: { ...(p.units || {}), ...(patch.units || {}) } });

// The units and the account's time zone, when they were chosen in another tab or on another device. What is typed on a
// page is read in the units of now, so they never change under it: while the router says that something is typed (or a
// dialog is open) this tab goes on with the ones it shows, and takes the new ones as soon as nothing is, or as the page
// is left (unitsNow). Once taken, the router builds the page again. Chosen in this tab they are in effect at once: the
// page that saves them draws itself.
const LOOK_MS = 1000;
let page = null;   // the router's { typing(): bool, change(): f or null; f() once the new ones are in effect }
let zone = null;   // the account's time zone in effect, as the preferences name it
let lookT = 0;
/** The router's word on the page that is open, see above. */
export function followUnits(p) { page = p; }
/** The page is left: units and a time zone that waited for it are in effect now. */
export function unitsNow() { if (lookT && putUnits(prefs, true)) tell(); }
const ownUnits = (patch) => 'units' in patch || 'range' in patch || 'time_zone' in patch;
/** True when others are in effect now. */
function putUnits(p, own) {
  clearTimeout(lookT);
  lookT = 0;
  const next = p.time_zone || null;
  if (sameUnits(unitsFrom(p), getUnits()) && next === zone) return false;
  if (!own && page?.typing()) { lookT = setTimeout(() => { if (putUnits(prefs, false)) tell(); }, LOOK_MS); return false; }
  const done = own ? null : page?.change();
  setUnits(p);
  zone = next;
  setAccountZone(next); // the account's own time zone, or Automatic (each car's)
  done?.();
  return true;
}
function tell() { for (const f of [...subs]) { try { f(prefs); } catch (e) { console.error(e); } } }

function put(own = false) {
  if (!told) return;
  const p = pending.reduce((q, x) => over(q, x.patch), told);
  prefs = p;
  setCarPrefs(p); // main_car / last_car: the car pages without one in the address show
  putUnits(p, own);
  setLocale(p.language || 'auto'); // also sets <html lang>: en-GB, or the language the text is really in
  if (p.theme) applyTheme(p.theme);
  if (p.interface_size != null || p.follow_screen != null) {
    applyInterface({ size: p.interface_size ?? undefined, follow: p.follow_screen ?? undefined });
  }
  tell();
}

/**
 * Read the account and its preferences. Resolves { me, prefs }; rejects with the ApiError (401 when
 * nobody is signed in).
 */
export async function loadSession() {
  // /me is kept: the map's tile settings (shared/maptiles.js) read it too
  const [m, p] = await Promise.all([api.get('me', null, { keep: true }), api.get('me/preferences', null, { maxAgeMs: 0 })]);
  me = m;
  applyPrefs(p);
  return { me, prefs };
}

/** Forget the session (after signing out or a 401). */
export function clearSession() {
  me = null;
  if (pending.splice(0).length) put();
}

/**
 * Change preferences: applied at once, then saved with PATCH /me/preferences. On failure what it changed goes back to
 * what is saved and the error is thrown (the caller shows it). Several may be under way at once: each one's answer
 * leaves the others' changes as they are, in whatever order the answers come.
 */
export async function savePrefs(patch) {
  const mine = { patch, done: false }, own = ownUnits(patch);
  told ??= {};
  pending.push(mine);
  put(own);
  try {
    const saved = await api.patch('me/preferences', patch);
    const at = pending.indexOf(mine);
    if (at < 0) return saved; // (signed out meanwhile)
    // a later change that is saved already may be missing in this answer: it stays over it until every earlier one is in
    mine.done = true;
    told = saved;
    while (pending[0]?.done) {
      const x = pending.shift();
      if (x !== mine) told = over(told, x.patch);
    }
    put(own);
    return saved;
  } catch (e) {
    const at = pending.indexOf(mine);
    if (at >= 0) {
      pending.splice(at, 1);
      while (pending[0]?.done) told = over(told, pending.shift().patch);
      put(own);
    }
    throw e;
  }
}
