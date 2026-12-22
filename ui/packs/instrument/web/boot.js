// Sentry Mate · "Instrument" UI pack · runs in <head>, before the first paint.
//
// Sets the root font size, so the first frame already has the right size and theme (no jump on load):
//
//     root size = browser default (100%) x Auto x Interface size
//
// - Auto follows the screen, not the window. It is worked out from the screen's size in CSS pixels
//   (screen.width x screen.height): 1 up to about 1440 x 810, rising smoothly to 1.45 at 3840 x 2160 and
//   capped there. Both the long and the short side count, so a portrait 4K screen grows and a
//   3840 x 1080 ultrawide does not grow more than a 1920 x 1080 one. Chromium and WebKit report the screen
//   in device-independent pixels that page zoom does not change, so browser zoom works fully on top.
//   Firefox reports the screen scaled by page zoom; there Auto is 1. core/display.js works Auto out again
//   when the window moves to another screen.
// - "Follow screen size" (the person's follow_screen preference, on by default) turns Auto on; off, Auto is 1.
// - Interface size: the person's interface_size preference, 75 to 200 (%), default 100.
//
// Both preferences live on the server (/api/v1/me/preferences); this browser keeps a copy in localStorage
// only so the first paint uses them.
// - Interface size on this device ('sentrymate.device-size', the same key in every pack; ui/shared/devicesize.js):
//   80, 90, 100, 110 or 125 (%) kept in this browser only. When set it wins here: the root is that percent of
//   the standard size, with no Auto and no account size on top. Absent (Automatic, the default), the account's
//   values above apply. The theme copy works the same way. core/display.js owns these values
// after start-up (window.uiRoot is its only link to this file).
//
// It also sends the first reads of a browser that was signed in at its last page, before the modules are in, says what of
// the bars index.html draws is to be seen, and asks for the first page's own files once the core's are (at the end of this
// file).
(function () {
  var root = document.documentElement;
  var KEY = 'sentrymate.interface';
  var THEME_KEY = 'sentrymate.theme';
  var MIN = 75, MAX = 200;
  var DEVICE_KEY = 'sentrymate.device-size';
  var DEVICE_SIZES = [80, 90, 100, 110, 125];
  var GECKO_ZOOMED_SCREEN = /\bFirefox\//.test(navigator.userAgent || '');

  function clampSize(v) {
    v = Math.round(Number(v));
    if (!isFinite(v)) return 100;
    return Math.max(MIN, Math.min(MAX, v));
  }

  // 1 up to 1440 x 810, then linear to 1.45 at 3840 x 2160 (long and short side), capped there.
  function autoFactor() {
    if (GECKO_ZOOMED_SCREEN) return 1;
    var w = screen.width || 0, h = screen.height || 0;
    var long = Math.max(w, h), short = Math.min(w, h);
    var t = Math.min((long - 1440) / 2400, (short - 810) / 1350);
    t = Math.max(0, Math.min(1, t));
    return Math.round((1 + 0.45 * t) * 1000) / 1000;
  }

  // this browser's own size (a step of DEVICE_SIZES) or null (Automatic); storage blocked: null
  function deviceSize(v) {
    if (arguments.length === 0) { try { v = JSON.parse(localStorage.getItem(DEVICE_KEY)); } catch (e) { v = null; } }
    v = Math.round(Number(v));
    return DEVICE_SIZES.indexOf(v) >= 0 ? v : null;
  }
  var device = deviceSize();

  // { size: 75..200, follow: true | false } (the account's), and the device size now. Returns what was
  // applied: the account's size and follow, auto (the account's factor on this screen), device (null for
  // Automatic) and shown (the percent of the standard size drawn now).
  function apply(s) {
    s = s || {};
    var size = clampSize(s.size == null ? 100 : s.size);
    var follow = s.follow !== false;
    var auto = follow ? autoFactor() : 1;
    root.style.setProperty('--ui-auto', String(device ? 1 : auto));
    root.style.setProperty('--ui-scale', String((device || size) / 100));
    root.setAttribute('data-ui-size', String(size));
    root.setAttribute('data-ui-follow', follow ? 'on' : 'off');
    if (device) root.setAttribute('data-ui-device', String(device)); else root.removeAttribute('data-ui-device');
    layout();
    return { size: size, follow: follow, auto: auto, device: device, shown: device || Math.round(auto * size) };
  }
  // keep (or forget, with null) this browser's own size; the caller applies again
  function setDevice(v) {
    device = deviceSize(v);
    try { if (device) localStorage.setItem(DEVICE_KEY, JSON.stringify(device)); else localStorage.removeItem(DEVICE_KEY); } catch (e) { /* storage blocked: this page only */ }
    return device;
  }

  // The phone layout (a tab bar at the bottom instead of the sidebar), set on <html data-phone>:
  //   "tall"  a window up to 48rem wide (a phone held upright, a small tablet, a laptop at 200 % zoom)
  //   "short" a window up to 30rem high and 60rem wide (a phone on its side): the period stays in the top bar
  // In rem of the root size, like the tiers in app.css, so a larger Interface size reaches it sooner.
  // It follows the window, not the screen; app.css and core/frame.js read the attribute.
  function phoneLayout() {
    var rem = 16 * (parseFloat(root.style.getPropertyValue('--ui-auto')) || 1) * (parseFloat(root.style.getPropertyValue('--ui-scale')) || 1);
    var w = window.innerWidth || root.clientWidth || 0, hgt = window.innerHeight || root.clientHeight || 0;
    if (!w) return '';
    if (w <= 48 * rem) return 'tall';
    if (hgt <= 30 * rem && w <= 60 * rem) return 'short';
    return '';
  }
  function layout() {
    var v = phoneLayout();
    if ((root.getAttribute('data-phone') || '') === v) return v;
    if (v) root.setAttribute('data-phone', v); else root.removeAttribute('data-phone');
    try { window.dispatchEvent(new CustomEvent('phonelayout', { detail: v })); } catch (e) { /* old browser */ }
    return v;
  }
  window.addEventListener('resize', layout);

  // 'light' | 'dark' | 'device' -> the theme drawn now
  function effectiveTheme(choice) {
    if (choice === 'light' || choice === 'dark') return choice;
    try { return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark'; } catch (e) { return 'dark'; }
  }
  function applyTheme(choice) {
    var eff = effectiveTheme(choice);
    root.setAttribute('data-theme', eff);
    root.setAttribute('data-theme-choice', choice === 'light' || choice === 'dark' ? choice : 'device');
    return eff;
  }

  var saved = null, theme = 'device';
  try { saved = JSON.parse(localStorage.getItem(KEY)); } catch (e) { /* storage blocked: defaults */ }
  try { theme = JSON.parse(localStorage.getItem(THEME_KEY)) || 'device'; } catch (e) { /* storage blocked */ }
  apply(saved);
  applyTheme(theme);

  window.uiRoot = {
    MIN: MIN, MAX: MAX, KEY: KEY, THEME_KEY: THEME_KEY,
    DEVICE_KEY: DEVICE_KEY, DEVICE_SIZES: DEVICE_SIZES, deviceSize: function () { return device; }, setDevice: setDevice,
    readDevice: function () { device = deviceSize(); return device; },
    autoFactor: autoFactor, apply: apply, clampSize: clampSize, layout: layout,
    phone: function () { return root.getAttribute('data-phone') || ''; },
    effectiveTheme: effectiveTheme, applyTheme: applyTheme,
    saved: function () { return saved; },
  };
})();

// The reads every first page waits for: who is signed in, the notices, and the car of the address with its map
// settings; for All cars its counts and the cars that need a look (core/first-reads.js fleetTopReads; not the list,
// whose order goes by the preferences). The modules would ask for them only once they are all loaded and run; sent here
// they are on their way meanwhile. shared/api.js takes each of them once, in place of a request of its own
// (window.smEarly), so nothing is shown sooner than the session check allows. Only with the note of a browser that was
// signed in (shared/prefetch.js SIGNED_IN_KEY): a signed-out one asks nothing here. A browser that lost its storage but
// kept the session's cookie has no note: the server says "signed-in" beside the page it sends to a valid session
// (Server-Timing). Not when a service worker answered: its kept page still carries the headers of the day it was kept.
// A browser not known to be signed in likely goes on to the sign-in page: it sees none of what index.html draws in the
// phone's bars (<html data-frame="empty">, first.css); the bars themselves stay, so nothing moves when it was signed in
// after all and core/frame.js fills them.
(function () {
  function signedIn() {
    if (localStorage.getItem('sentrymate.signed-in') === '1') return true;
    var sw = navigator.serviceWorker, perf = window.performance;
    if ((sw && sw.controller) || !perf || !perf.getEntriesByType) return false;
    var nav = perf.getEntriesByType('navigation')[0];
    var told = nav && nav.type !== 'back_forward' && nav.serverTiming || [];
    for (var i = 0; i < told.length; i++) {
      if (told[i].name === 'signed-in') { localStorage.setItem('sentrymate.signed-in', '1'); return true; }
    }
    return false;
  }
  var known = false;
  try { known = signedIn(); } catch (e) { /* storage blocked: not known */ }
  if (!known) document.documentElement.setAttribute('data-frame', 'empty');
  try {
    if (!window.fetch || !window.AbortController || !known) return;
    var paths = ['setup', 'me', 'me/preferences', 'notices'];
    var car = /^\/cars\/([^/]+)/.exec(location.pathname);
    if (car) paths.push('cars/' + encodeURIComponent(decodeURIComponent(car[1])), 'maps/config');
    if (location.pathname === '/') paths.push('fleet/summary', 'fleet/attention?limit=8');
    var early = {};
    paths.forEach(function (p) {
      var stop = new AbortController();
      var res = fetch('/api/v1/' + p, { headers: { Accept: 'application/json' }, credentials: 'same-origin', cache: 'no-cache', signal: stop.signal });
      var e = early['/api/v1/' + p] = { at: Date.now(), got: 0, res: res, stop: stop };
      res.then(function () { e.got = Date.now(); }, function () { /* the read that takes it says so */ });
    });
    window.smEarly = early;
  } catch (e) { /* the modules ask themselves */ }
})();

// The first page's own files: its module, the chunks it imports and its style sheet. The router (core/router.js) asks for
// them as it starts, once the core's modules are loaded and run; here they are asked for as soon as the core's bytes are
// in, so they take little of the line from the first paint. The router's own requests then join these.
// The core is in when each of its preloads (<link rel="modulepreload">) has loaded or failed; the server writes them, and
// after them the chunks of each page (<meta name="sentry-mate-page-files">, see pageParts in shared/prefetch.js). Not at
// the load of app.css: scripts wait for that sheet, so it may be told only once they have run. Where there are no
// preloads (the dev server, a browser without them) that load is what there is (never first.css's, which is in long before).
// Not when a service worker controls the page: the files are in this browser then.
// The address also says two things the first paint needs, in every browser: whether its page has a period (the phone's dock
// is higher then) and whether it is a screen without the frame. The router says both again as it opens the page.
(function () {
  // the address -> its page, as shared/state.js ROUTES says (ui/tools/boot-files.test.js looks); an id is a *. The pages
  // of a signed-out browser (sign-in, setup) are left to the router
  var PAGES = {
    '': 'fleet', 'cars/*': 'car', 'cars/*/thermal': 'thermal', 'cars/*/controls': 'controls', 'cars/*/timeline': 'timeline',
    'cars/*/schedules': 'schedules', 'cars/*/signals-chart': 'signals-chart', 'cars/*/logs/sentry-usb': 'pi-logs',
    'cars/*/logs': 'logs', 'cars/*/drives': 'drives', 'cars/*/drives/*': 'drive', 'cars/*/trip': 'trip',
    'cars/*/logbook': 'logbook', 'cars/*/charges': 'charges', 'charges': 'charges', 'cars/*/charges/*': 'charge',
    'cars/*/battery': 'battery', 'cars/*/efficiency': 'efficiency', 'cars/*/statistics': 'statistics',
    'statistics': 'statistics', 'travel': 'travel', 'reports/wall-connector': 'wall-connector-report',
    'cars/*/software': 'software', 'places': 'places', 'settings/cars/*': 'settings-cars',
    'settings/cars/*/app-log': 'settings-app-log', 'settings/cars': 'settings-cars', 'settings/display': 'settings-display',
    'settings/maps': 'settings-maps', 'settings/integrations': 'settings-integrations',
    'settings/car-control': 'settings-car-control', 'settings/server': 'settings-server', 'settings/import': 'import',
    'cars/*/health': 'health', 'system': 'health', 'help': 'help',
  };
  // the pages with a period, as core/pages.js has them, and the addresses without the frame (the same test looks)
  var PERIOD = ['car', 'timeline', 'drives', 'drive', 'trip', 'logbook', 'charges', 'charge', 'battery', 'efficiency', 'statistics',
    'travel', 'wall-connector-report', 'software', 'health'];
  var BARE = ['sign-in', 'setup'];
  function pageAt(path) {
    var s = path.split('/').filter(Boolean);
    var car = s[0] === 'cars' ? 1 : s[0] === 'settings' && s[1] === 'cars' ? 2 : 0;
    var ids = car ? [car] : [];
    if (car === 1 && (s[2] === 'drives' || s[2] === 'charges')) ids.push(3);
    ids.forEach(function (i) { if (s.length > i) { decodeURIComponent(s[i]); s[i] = '*'; } }); // (one that cannot be read is no address)
    var key = s.join('/');
    return Object.prototype.hasOwnProperty.call(PAGES, key) ? PAGES[key] : null;
  }
  // app.css, by its address (under the server's /_v/<version>/ too)
  function isApp(l) { return l.rel === 'stylesheet' && /\/app\.css(?:[?#]|$)/.test(l.href); }
  try {
    var script = document.currentScript, sw = navigator.serviceWorker, root = document.documentElement, id = pageAt(location.pathname);
    // (the health page of the whole server, /system, has none: core/pages.js showsPeriod)
    if (PERIOD.indexOf(id) >= 0 && !/^\/system\/?$/.test(location.pathname)) root.setAttribute('data-has-period', '');
    if (BARE.indexOf(location.pathname.split('/').filter(Boolean).join('/')) >= 0) root.setAttribute('data-screen', 'bare');
    if (!script || !id || (sw && sw.controller)) return;
    var base = script.src.slice(0, script.src.lastIndexOf('/') + 1);
    var can = document.createElement('link').relList;
    var preloads = !!(can && can.supports && can.supports('modulepreload'));
    var done = [], sheetIn = false, app = null;
    var stop = function () { document.removeEventListener('load', seen, true); document.removeEventListener('error', seen, true); };
    var link = function (rel, href) {
      var l = document.createElement('link');
      l.rel = rel;
      if (rel === 'stylesheet') {
        // the very link pageSheet() (shared/prefetch.js) makes, so it finds this one: off until the page is mounted,
        // and gone when it failed, so it is asked for again
        l.media = 'not all';
        l.setAttribute('data-page-css', id);
        l.addEventListener('load', function () { l.setAttribute('data-loaded', ''); });
        l.addEventListener('error', function () { l.setAttribute('data-loaded', ''); l.remove(); });
      }
      l.href = href;
      // (a page's sheet goes behind app.css, as pageSheet() puts it: its rules win over the shared ones)
      if (rel === 'stylesheet' && app.parentNode !== document.head) app.parentNode.insertBefore(l, app.nextSibling);
      else document.head.appendChild(l);
    };
    var ask = function (files) {
      link('modulepreload', base + 'pages/' + id + '.js');
      link('stylesheet', base + 'pages/' + id + '.css');
      var pages = files.split(';'), chunks = pages[0].split(' ');
      pages.slice(1).forEach(function (p) {
        var w = p.split(' ');
        if (w[0] === id) w.slice(1).forEach(function (i) { if (/^[\w-]+$/.test(chunks[i] || '')) link('modulepreload', base + 'core/c-' + chunks[i] + '.js'); });
      });
    };
    // (a link's load and error do not bubble: heard on their way down)
    var seen = function (e) {
      try {
        if (document.querySelector('link[data-page-css]')) { stop(); return; } // (the router was first)
        if (e.target.rel === 'modulepreload') done.push(e.target);
        else if (e.type === 'load' && isApp(e.target)) sheetIn = true;
        var core = preloads ? document.querySelectorAll('link[rel="modulepreload"]') : [];
        var meta = document.querySelector('meta[name="sentry-mate-page-files"]');
        if (core.length ? !meta : !sheetIn) return;
        for (var i = 0; i < core.length; i++) if (done.indexOf(core[i]) < 0) return;
        // (app.css stands at the end of the page: not read yet, its own load asks again)
        var sheets = document.querySelectorAll('link[rel="stylesheet"]');
        for (var j = 0; j < sheets.length; j++) if (isApp(sheets[j])) app = sheets[j];
        if (!app) return;
        stop();
        ask(meta ? meta.content : '');
      } catch (err) { stop(); /* the router asks */ }
    };
    document.addEventListener('load', seen, true);
    document.addEventListener('error', seen, true);
  } catch (e) { /* the router asks */ }
})();
