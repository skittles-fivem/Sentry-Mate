// The browser's clock set to the dev server's for a test. The dev server's made-up data ends at a fixed time
// (DEFAULT_NOW_MS), and a page counts with the browser's clock until the first answer told it the server's: a test
// machine whose own clock is weeks later asks for a period after the data's end first, and draws twice.
//   await atServerTime(context, server.origin);   // before the first page is opened
'use strict';

const http = require('node:http');

/** The server's time now, from the header every API answer carries. */
function serverTime(origin) {
  return new Promise((resolve, reject) => {
    http.get(`${origin}/api/v1/cars?limit=1`, (res) => {
      res.resume();
      const ms = Number(res.headers['x-sentry-mate-now-ms']);
      if (Number.isFinite(ms) && ms > 0) resolve(ms); else reject(new Error(`${origin} did not say its time`));
    }).on('error', reject);
  });
}

async function atServerTime(context, origin) {
  const skew = await serverTime(origin) - Date.now();
  await context.addInitScript((ms) => {
    const Real = Date;
    const now = () => Real.now() + ms;
    // (a Date of nothing is now; every other use is the browser's own)
    window.Date = new Proxy(Real, {
      construct: (D, args, to) => Reflect.construct(D, args.length ? args : [now()], to),
      apply: () => new Real(now()).toString(),
      get: (D, k) => (k === 'now' ? now : Reflect.get(D, k)),
    });
  }, skew);
}

module.exports = { atServerTime, serverTime };
