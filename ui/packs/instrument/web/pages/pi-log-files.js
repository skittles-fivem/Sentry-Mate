// The words for the Sentry USB's files (docs/sentry-usb-logs.md, "What to send"), for the Logs page and the page of the
// Sentry USB's logs. A file nobody has words for is shown by its own name.

const WORDS = {
  'archiveloop.log': 'Saving the footage',
  'shutdown.log': 'Shutting down',
  'kernel.log': 'System (kernel)',
  'journal.log': 'All services',
  'sentryusb-update.log': 'Updates',
  'sentryusb-recovery.log': 'Recovery',
  'sentryusb-ble.log': 'Bluetooth to the car',
  'sentryusb-ble-disconnects.log': 'Bluetooth drop-outs',
  'keep-accessory.log': 'Keeping the power on',
  'sentryusb-manager-link.log': 'Link to Sentry Mate',
  'wifi-health-latest.txt': 'Wi-Fi health',
  'storage_health.json': 'Storage health',
  'disk_health.json': 'Disk health',
  'sentryusb-ble-health.json': 'Bluetooth health',
  'sentryusb-ble-status.txt': 'Bluetooth status',
  'archive_in_progress.json': 'Footage being saved',
  'sentryusb-winter-precondition.json': 'Battery warm-up',
  'sentryusb-battery-heat.json': 'Battery heat',
  'sentry-mate-control-notes.txt': 'Car control notes',
  'diagnostics.txt': 'Full report',
};

/** Whether there are words for a file (its own name then stands under them). */
export const hasWords = (name) => Object.hasOwn(WORDS, name);

/** What a file is called on the page. */
export const fileTitle = (name) => (hasWords(name) ? WORDS[name] : name);

// why "Get the logs now" was not done, by the answer's code
const REFUSED = {
  not_paired: 'No Sentry USB is paired with this car, or it must be paired again.',
  pi_offline: 'The Sentry USB is not connected right now. It sends its logs by itself whenever it can reach this server.',
  not_supported: 'The Sentry USB needs an update before it can be asked. Update it, then try again.',
};
/** The words for a refusal of "Get the logs now", or null for any other error. */
export const askRefused = (err) => (err?.code && Object.hasOwn(REFUSED, err.code) ? REFUSED[err.code] : null);

/** What there is of a car's logs (GET /cars/{car}/pi-logs), with `repair`: its Sentry USB must be paired again. The
 *  overview says `paired: false` for that as for a car that has none, but the logs still come in then, so only the
 *  pairing itself can tell the two apart. When that can't be read, `repair` is false. */
export async function readOverview(api, car, opts) {
  const base = `cars/${encodeURIComponent(car)}`;
  const o = await api.get(`${base}/pi-logs`, null, opts);
  if (o.paired) return { ...o, repair: false };
  const p = await api.get(`${base}/control/pairing`, null, opts).catch(() => null);
  return { ...o, repair: p?.state === 'needs_repair' };
}
