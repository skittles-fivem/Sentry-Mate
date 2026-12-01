// A drive or charge under way that the history has no row of yet (docs/ui-api.md: a list's first page shows it with
// `flags.provisional`, the car's Now's `drive.provisional`). It has an id, but no page, curve or track to read yet:
// GET /drives/{id}, /drives/{id}/track, /charges/{id} and /charges/{id}/curve answer 404 for it until the car's
// work writes its row. These keep the pages from asking for them.

/** The rows a list answered that the history has (a provisional one left out). */
export const historyRows = (items) => (items || []).filter((r) => !r?.flags?.provisional);

/** The id of the drive whose track the Overview reads for a car's Now: its drive under way once the history has
 * its row (null while driving with none, or not driving). */
export const trailDriveId = (n) => (n?.state === 'driving' && n.drive?.drive_id && !n.drive.provisional ? n.drive.drive_id : null);
