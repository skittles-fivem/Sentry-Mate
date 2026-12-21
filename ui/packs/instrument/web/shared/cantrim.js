// Sentry Mate shared module: cantrim.js (trimming old CAN logs, in words).
// Canonical source: ui/shared/cantrim.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// The setting is `can_trim: { enabled, days }` of GET/PATCH /settings; how it stands is `can_trim` of
// GET /system/storage/detail and of the `job` events of kind can_trim (docs/ui-api.md). What it removes is gone for
// good, so turning it on (or fewer days while it is on) asks for the password: trimRemovesMore() says when, trimAsk()
// what the dialog says.
//
//   trimLine(status, { bytes })   one line: what it saved, what is left, whether it runs or what it waits for
//   trimWhole(status)             the old logs kept whole and why ('' when there are none)
//   trimDays(text)                the typed days as a whole number of 30 to 3650, else null
//   trimRemovesMore(was, want)    whether going from one setting to the other lets more be removed
//   trimAsk(days)                 the dialog's paragraphs: [{ strong, text }]

import { formatNumber } from './i18n.js';

export const TRIM_MIN_DAYS = 30;
export const TRIM_MAX_DAYS = 3650;
export const TRIM_LABEL = 'Trim old CAN logs';
export const TRIM_ABOUT = 'In CAN logs older than this, only the messages Sentry Mate can identify are kept, about half of a log\'s size. '
  + 'Drives, charges and history stay exactly the same. What is removed is gone for good. It works on one log at a time, only while the server has nothing else to do.';
export const TRIM_DAYS_WRONG = `Between ${TRIM_MIN_DAYS} and ${TRIM_MAX_DAYS} days.`;

/** What a pass waits for (`why`), in plain words. */
export const TRIM_WAIT = {
  starting: 'the server is starting', moved: 'this server\'s data moved to another one', rebuild: 'a rebuild runs', repair: 'a repair runs',
  compaction: 'compaction runs', busy: 'logs are coming in or being worked on', import: 'an import runs', export: 'an export file is being made',
  move: 'a move to another server is under way', clock: 'the server\'s clock is not set',
};

/** Why an old log is kept whole (`whole`), in plain words. */
export const TRIM_WHOLE = {
  too_new: 'came in too recently', not_verified: 'did not pass their check, or are still to be checked', not_decoded: 'are not worked into the history yet', no_sidecar: 'have no sidecar',
  profile_unknown: 'are of a car whose messages are not known for certain', bus_unknown: 'hold data of a bus their sidecar does not name',
  not_read: 'could not be read this time and are tried again', not_written: 'could not be stored anew and are tried again',
  unreadable: 'can\'t be read to their end', too_large: 'are too large', not_worth: 'would hardly get smaller',
  not_same: 'would not have given exactly the same history',
};

const count = (n) => formatNumber(Number(n) || 0);
const logs = (n) => `${count(n)} ${n === 1 ? 'log' : 'logs'}`;
const word = (map, key) => (Object.hasOwn(map, key) ? map[key] : String(key).replaceAll('_', ' '));

/** How trimming stands, in one line. */
export function trimLine(t, { bytes = (n) => `${formatNumber(n)} B` } = {}) {
  if (!t) return 'The server did not say how trimming stands.';
  const saved = t.trimmed_logs ? `Saved ${bytes(t.saved_bytes || 0)} in ${logs(t.trimmed_logs)}.` : '';
  if (!t.enabled) return saved ? `Off. Logs already trimmed stay trimmed. ${saved}` : 'Off: every log is kept whole.';
  const out = [saved || 'Nothing trimmed yet.'];
  if (t.left_logs) out.push(`${logs(t.left_logs)} left.`);
  if (t.state === 'running') out.push(t.left_logs == null ? 'Looking for old logs.' : 'Running.');
  else if (t.why) out.push(`Waiting: ${word(TRIM_WAIT, t.why)}.`);
  else if (t.left_logs === 0 && t.finished_ms != null) out.push('Up to date.');
  else out.push('It goes on by itself.');
  if (t.last_error) out.push(`Last problem: ${String(t.last_error).replace(/\.?$/, '.')}`);
  return out.join(' ');
}

/** The old logs kept whole and why, the most first; '' when there are none. */
export function trimWhole(t) {
  const rows = Object.entries(t?.whole || {}).filter(([, n]) => n > 0).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  if (!rows.length) return '';
  return `Kept whole: ${rows.map(([why, n]) => `${logs(n)} that ${n === 1 ? one(word(TRIM_WHOLE, why)) : word(TRIM_WHOLE, why)}`).join('; ')}.`;
}
// ("2 logs that have no sidecar", "1 log that has no sidecar")
const one = (s) => s.replace(/^have /, 'has ').replace(/^are /, 'is ').replace(/^hold /, 'holds ').replace(/, or are /, ', or is ').replace(/ and are /, ' and is ').replace(/\btheir\b/g, 'its');

export function trimDays(text) {
  const s = String(text ?? '').trim();
  if (!/^\d{1,5}$/.test(s)) return null;
  const n = Number(s);
  return n >= TRIM_MIN_DAYS && n <= TRIM_MAX_DAYS ? n : null;
}

export const trimRemovesMore = (was, want) => !!want?.enabled && (!was?.enabled || want.days < was.days);

export function trimAsk(days) {
  return [
    { strong: '', text: `In CAN logs older than ${count(days)} days, only the messages Sentry Mate can identify are kept. Younger logs stay whole. Your drives, charges and history stay exactly the same.` },
    { strong: 'What is removed is gone for good.', text: 'Signals nobody has identified yet can\'t be found in those logs later, also not by a newer version.' },
    { strong: '', text: 'Trimmed logs no longer match their original signatures. Sentry Mate keeps the record that each one was checked before.' },
    { strong: '', text: 'To keep everything, download an export file first ("With an export file" on this page).' },
  ];
}
