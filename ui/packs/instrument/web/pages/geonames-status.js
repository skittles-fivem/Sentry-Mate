// How the Maps and addresses page words the offline place names while they are missing: the server fetches the
// chosen town list by itself once a car is added (`/geocode/status` `offline_data.download`), so the line says
// whether that is under way, will be tried again (and why it failed), or not started. Pure: no DOM; `ago` is the
// page's "in 5 min" / "5 min ago" wording. Tested by ui/tools/geonames_status.test.js.

/** The line for offline place names that are not installed, from the download's state (or none). */
export function offlineMissing(download, ago = (ms) => String(ms)) {
  const d = download || {};
  switch (d.state) {
    case 'running':
      return 'Offline place names: downloading…';
    case 'failed': {
      const why = d.last_error ? ` (${String(d.last_error).replace(/[.\s]+$/, '')})` : '';
      const when = d.next_try_ms != null ? `; will retry ${ago(d.next_try_ms)}` : '';
      return `Offline place names: the download failed${why}${when}.`;
    }
    default:
      return 'Offline place names: not installed.';
  }
}
