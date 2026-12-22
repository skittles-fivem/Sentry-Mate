// A page's own queue of saves: one at a time, so each sends the version the one before it got back, and two quick
// changes never clash. The page is not built again before the last one waiting is answered, and a page that is left
// still saves what waits: ctx.api sends what a page saves though the page is gone, and says what was refused
// (core/router.js, counted()).
//
//   const saves = saveQueue(ctx, () => { if (!saves.waiting) paint(); });
//   saves.run(async () => { settings = await ctx.api.patch('settings', { version: settings.version, ...change }); });

/** after() runs as each one ends. run(fn) gives what fn gives; waiting: how many are not answered yet. */
export function saveQueue(ctx, after = null) {
  let last = Promise.resolve(), waiting = 0;
  return {
    get waiting() { return waiting; },
    run(fn) {
      waiting++;
      const p = last.then(fn).finally(() => { waiting--; after?.(); });
      last = p.catch(() => {});
      ctx.api.saving(p);
      return p;
    },
  };
}
