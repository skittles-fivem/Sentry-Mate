// "Drives" on a drive's page and "Charges" on a charge's (over the title, in the trail and in the top bar): back to the
// list the page was opened from, with its filters and its rows as they were left.

/**
 * Opened from the list `page` of this car, or of all cars, every link to that list inside `where` (a selector) goes one
 * step back. Any other way here, they stay plain links to the list; so does a click that opens a new tab.
 */
export function backToList(ctx, page, where) {
  const from = ctx.cameFrom;
  if (from?.page !== page || (from.car != null && from.car !== ctx.car.id)) return;
  const list = ctx.link(page);
  ctx.on(document, 'click', (e) => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    // (read again: once a #section was gone to, one step back is this page)
    if (!ctx.cameFrom || e.target.closest?.(where)?.getAttribute('href') !== list) return;
    e.preventDefault();
    history.back();
  }, { capture: true });
}
