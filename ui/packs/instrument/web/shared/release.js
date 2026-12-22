// The build this server runs and the release check's answer (docs/ui-api.md: /about `build`, /release), in the
// same words on every pack: "0.1.0 · build 41 · Nov 22", "Up to date", "A newer build is ready: build 42,
// Nov 21, 4 changes", "Could not check: ...". Builds are named by their number (the Image workflow's run); the
// commit is only in a hover title (buildTitle, newestTitle) and the change list. Plus the per-browser dismissal of the release notice, keyed by the
// newer build's commit (a later build shows again). Pure functions apart from the dismissal (localStorage, every
// access wrapped: a private window or blocked storage just never remembers).

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

// { y, m (0..11), d, hh, mm } of a time in a time zone (an IANA name; null or one the browser does not know: UTC)
function civil(ms, tz) {
  if (tz) {
    try {
      const p = Object.fromEntries(new Intl.DateTimeFormat('en-US', { timeZone: tz, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', hourCycle: 'h23' })
        .formatToParts(new Date(ms)).map((x) => [x.type, x.value]));
      return { y: Number(p.year), m: Number(p.month) - 1, d: Number(p.day), hh: Number(p.hour) % 24, mm: Number(p.minute) };
    } catch { /* a zone this browser does not know: UTC */ }
  }
  const d = new Date(ms);
  return { y: d.getUTCFullYear(), m: d.getUTCMonth(), d: d.getUTCDate(), hh: d.getUTCHours(), mm: d.getUTCMinutes() };
}

/**
 * "Nov 22", with the year when it is not `nowMs`'s year ("Nov 22, 2025"), in the time zone `tz` the page shows its
 * times in (a build at 01:14 UTC on Dec 1 is Nov 30 in Chicago); without one, UTC.
 */
export function buildDate(ms, nowMs = Date.now(), tz = null) {
  if (!Number.isFinite(ms)) return '';
  const c = civil(ms, tz);
  const day = `${MONTHS[c.m]} ${c.d}`;
  return c.y === civil(nowMs, tz).y ? day : `${day}, ${c.y}`;
}

/** The time of a build for a hover title: "Nov 30, 2026, 7:14 PM CST" in `tz` (without one, "… UTC"). */
export function buildTime(ms, tz = null) {
  if (!Number.isFinite(ms)) return '';
  const c = civil(ms, tz);
  let zone = 'UTC';
  if (tz) {
    try { zone = new Intl.DateTimeFormat('en-US', { timeZone: tz, timeZoneName: 'short' }).formatToParts(new Date(ms)).find((x) => x.type === 'timeZoneName')?.value || tz; } catch { zone = 'UTC'; }
  }
  const h12 = c.hh % 12 || 12;
  return `${MONTHS[c.m]} ${c.d}, ${c.y}, ${h12}:${String(c.mm).padStart(2, '0')} ${c.hh < 12 ? 'AM' : 'PM'} ${zone}`;
}

const buildNumber = (n) => (Number.isSafeInteger(n) && n >= 0 ? n : null);

/** "0.1.0 · build 41 · Nov 22" (the date in `tz`); a build with no number (a local one): "0.1.0 · dev build"; '' when nothing is known of it. `about` is GET /about. */
export function buildLabel(about, nowMs = Date.now(), tz = null) {
  const b = about?.build;
  const version = b?.version || about?.version || '';
  const n = b && !b.dev ? buildNumber(b.number) : null;
  if (n == null) return version ? `${version} · dev build` : b?.dev ? 'dev build' : '';
  const parts = [version, `build ${n}`];
  if (Number.isFinite(b.built_ms)) parts.push(buildDate(b.built_ms, nowMs, tz));
  return parts.filter(Boolean).join(' · ');
}

const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;

/** "4 changes" / "1 change". */
export const changesText = (n) => plural(Number(n) || 0, 'change', 'changes');

/**
 * The hover title of this build: "commit 2f44a52", and with `tz` its time too ("commit 2f44a52 · built Nov 30, 2026,
 * 7:14 PM CST"); empty for a local build. Put it on the element showing buildLabel.
 */
export function buildTitle(about, tz = undefined) {
  const b = about?.build;
  if (!b || b.dev || !b.short) return '';
  return tz !== undefined && Number.isFinite(b.built_ms) ? `commit ${b.short} · built ${buildTime(b.built_ms, tz)}` : `commit ${b.short}`;
}

/** "build 42, Nov 21, 4 changes" for GET /release's `newest` (no number known: "Nov 21, 4 changes"), the date in `tz`. */
export function newestText(newest, nowMs = Date.now(), tz = null) {
  if (!newest) return '';
  const n = buildNumber(newest.build);
  return [n == null ? '' : `build ${n}`, buildDate(newest.date_ms, nowMs, tz), changesText(newest.changes)].filter(Boolean).join(', ');
}

/** The hover title of a newer build: "commit 9c1e7d3", and with `tz` when it was published ("… · published Nov 30, 2026, 7:14 PM CST"). */
export const newestTitle = (newest, tz = undefined) => {
  if (!newest?.short) return tz !== undefined && Number.isFinite(newest?.date_ms) ? `Published ${buildTime(newest.date_ms, tz)}` : '';
  return tz !== undefined && Number.isFinite(newest.date_ms) ? `commit ${newest.short} · published ${buildTime(newest.date_ms, tz)}` : `commit ${newest.short}`;
};

/**
 * The one-line status of GET /release: { tone: 'off'|'wait'|'ok'|'newer'|'error', text }.
 *   off: "Off" · never: "Not checked yet" · checking: "Checking…" · up_to_date: "Up to date"
 *   newer: "A newer build is ready: build 42, Nov 21, 4 changes" · error: "Could not check: <message>"
 */
export function releaseStatus(r, nowMs = Date.now(), tz = null) {
  switch (r?.status) {
    case 'up_to_date': return { tone: 'ok', text: 'Up to date' };
    case 'newer': return { tone: 'newer', text: `A newer build is ready: ${newestText(r.newest, nowMs, tz)}` };
    case 'error': return { tone: 'error', text: `Could not check: ${r.error?.message || 'no answer'}` };
    case 'checking': return { tone: 'wait', text: 'Checking…' };
    case 'never': return { tone: 'wait', text: 'Not checked yet' };
    default: return { tone: 'off', text: 'Off' };
  }
}

/** "checked 2 h ago" (or "" when never checked). */
export function checkedAgo(r, nowMs = Date.now()) {
  if (!Number.isFinite(r?.checked_ms)) return '';
  const s = Math.max(0, Math.round((nowMs - r.checked_ms) / 1000));
  if (s < 60) return 'checked just now';
  if (s < 3600) return `checked ${Math.round(s / 60)} min ago`;
  if (s < 2 * 86400) return `checked ${Math.round(s / 3600)} h ago`;
  return `checked ${Math.round(s / 86400)} days ago`;
}

/** The titles to list beside a newer build, plus "and 3 more" when the server kept only some. */
export function changeLines(newest) {
  const lines = Array.isArray(newest?.titles) ? newest.titles.map(String) : [];
  if (newest?.more > 0) lines.push(`and ${plural(newest.more, 'more change', 'more changes')}`);
  return lines;
}

const DISMISS_KEY = 'sentry-mate.release-dismissed';

/** Whether this browser dismissed the release notice of that build (`notice.detail.commit`). */
export function releaseDismissed(notice) {
  const c = notice?.detail?.commit || notice?.detail?.version;
  if (!c) return false;
  try { return globalThis.localStorage?.getItem(DISMISS_KEY) === c; } catch { return false; }
}

/** Remembers, in this browser only, that the release notice of that build was dismissed. */
export function dismissRelease(notice) {
  const c = notice?.detail?.commit || notice?.detail?.version;
  if (!c) return;
  try { globalThis.localStorage?.setItem(DISMISS_KEY, c); } catch { /* storage blocked: shown again next time */ }
}

/**
 * What Settings: Server and access shows in its "Server updates" card, in the same words on every pack: GET /about
 * (this build) and GET /release (the release check's last answer), the same answers Help shows. The card also
 * holds the release check's switch (#release-check; `RELEASE_SETTING` names where it is).
 *   { on, tone, rows: [{ key, label, text, title, badge, tone }], how, doc, busy }
 * rows: this (version and build), built (when it was built), newest (the newest published build and whether it is
 * newer), checked (when the check last asked). `release` null: the server did not answer. Dates are in `tz` (the zone
 * the page shows its times in), each row's title the full time.
 */
export function serverUpdates(about, release, nowMs = Date.now(), tz = null) {
  const b = about?.build || {};
  const cur = release?.current || {};
  const version = b.version || about?.version || '';
  const n = b.dev ? null : buildNumber(b.number ?? cur.number);
  const builtMs = Number.isFinite(b.built_ms) ? b.built_ms : cur.built_ms;
  const on = !!release?.enabled;
  const st = release ? releaseStatus(release, nowMs, tz) : { tone: 'error', text: 'Could not read the release check' };
  const rows = [
    // (what the server is was never read: not known, which is not a build with no number)
    { key: 'this', label: 'This server', text: !version && n == null ? 'Not known' : [version, n == null ? 'dev build' : `build ${n}`].filter(Boolean).join(' · '), title: buildTitle(about) },
    { key: 'built', label: 'Built', text: Number.isFinite(builtMs) ? buildDate(builtMs, nowMs, tz) : '—', title: Number.isFinite(builtMs) ? buildTime(builtMs, tz) : '' },
  ];
  const s = release?.status;
  let newest;
  if (s === 'newer') newest = { text: newestText(release.newest, nowMs, tz), title: newestTitle(release.newest, tz), badge: 'Newer', tone: 'newer' };
  else if (s === 'up_to_date') {
    const nn = buildNumber(release.newest?.build);
    newest = { text: [nn == null ? '' : `build ${nn}`, buildDate(release.newest?.date_ms, nowMs, tz)].filter(Boolean).join(', ') || 'This build',
      title: newestTitle(release.newest, tz), badge: 'Up to date', tone: 'ok' };
  } else if (s === 'error') newest = { text: st.text, tone: 'error' };
  else if (s === 'checking' || s === 'never') newest = { text: st.text, tone: 'wait' };
  else if (!release) newest = { text: st.text, tone: 'error' };
  else newest = { text: 'Not asked: the release check is off', tone: 'off' };
  rows.push({ key: 'newest', label: 'Newest published', title: '', badge: '', ...newest });
  const ago = checkedAgo(release, nowMs);
  rows.push({ key: 'checked', label: 'Last checked', text: ago ? ago.replace(/^checked /, '') : on ? 'Not yet' : '—' });
  return { on, tone: st.tone, rows, busy: s === 'checking', how: UPDATE_HOW, doc: updatingDoc(about) };
}

/** The one line on how to update, and where the release check is switched (Settings: Display and units). */
export const UPDATE_HOW = 'To update, pull the new image and redeploy the app.';
export const RELEASE_OFF_TEXT = 'Off by default: the server asks nothing and sends nothing until an admin turns it on.';
export const RELEASE_SETTING = { page: 'settings-server', hash: 'release-check', text: 'Turn it on in Server and access' };

/** The Docker and TrueNAS steps (docs/install.md, Updating): a link when the server names its source, else the path. */
export function updatingDoc(about) {
  const src = about?.links?.source;
  const path = 'docs/install.md#updating';
  return { text: 'docs/install.md: Updating', path, href: /^https?:\/\//i.test(src || '') ? `${String(src).replace(/\/+$/, '')}/blob/main/${path}` : null };
}
