// Tests for state.js: every route round trip, period in the query, carried links, the store, navigation.
import { test, beforeEach } from 'node:test';
import assert from 'node:assert/strict';

import { historyLog, define, htmlEl } from './fake-browser.js';
import * as S from '../state.js';

beforeEach(() => {
  globalThis.localStorage.clear();
  globalThis.sessionStorage.clear();
  historyLog.length = 0;
  S.store.set({ page: null, car: null, drive: null, charge: null, period: null, periodFromUrl: false, query: {}, path: '/' });
});

const BIG = '9007199254740993'; // past 2^53: must stay a string, every digit
const ODD = 'car one/2?x';

test('every page id builds a URL that parses back to the same page and ids', () => {
  const params = { car: 'c1', drive: BIG, charge: '18446744073709551615' };
  for (const r of S.ROUTES) {
    const args = {};
    for (const k of r.keys) args[k] = params[k];
    const href = S.buildUrl(r.page, args);
    const back = S.parseUrl(href);
    assert.equal(back.page, r.page, href);
    for (const k of ['car', 'drive', 'charge']) assert.equal(back[k], args[k] ?? null, `${href} ${k}`);
  }
  assert.ok(S.PAGE_IDS.includes('settings-integrations'));
  assert.ok(S.PAGE_IDS.includes('settings-car-control'));
  assert.ok(S.PAGE_IDS.includes('settings-app-log') && S.CAR_PAGES.includes('settings-app-log'));
  assert.ok(S.PAGE_IDS.includes('thermal') && S.CAR_PAGES.includes('thermal'));
  assert.ok(S.PAGE_IDS.includes('logs') && S.CAR_PAGES.includes('logs'));
  assert.ok(S.PAGE_IDS.includes('pi-logs') && S.CAR_PAGES.includes('pi-logs'));
  assert.equal(S.parseUrl('/cars/c1/logs/sentry-usb?file=archiveloop.log').query.file, 'archiveloop.log');
  assert.equal(S.PAGE_IDS.length, 34, '32 pages plus sign-in and set-up');
});

test('old addresses of moved sections lead to where they are now', () => {
  assert.equal(S.movedUrl('/settings/display#map-tiles'), '/settings/maps#map-tiles');
  assert.equal(S.movedUrl('/settings/display#offline-map'), '/settings/maps#offline-map');
  assert.equal(S.movedUrl('https://sm.example/settings/display?x=1#tiles-labels'), '/settings/maps?x=1#place-names');
  assert.equal(S.movedUrl('/settings/display#release-check'), '/settings/server#release-check');
  assert.equal(S.movedUrl('/settings/display#default-tz'), '/settings/cars#default-tz');
  assert.equal(S.movedUrl('/settings/display#units'), null);
  assert.equal(S.movedUrl('/settings/display'), null);
  assert.equal(S.movedUrl('/settings/maps#map-tiles'), null);
  for (const [from, [page, anchor]] of Object.entries(S.MOVED)) {
    assert.ok(S.PAGE_IDS.includes(from.split('#')[0]) && S.PAGE_IDS.includes(page), from);
    assert.ok(anchor && !S.MOVED[`${page}#${anchor}`], `${from} leads to a section that moved again`);
  }
});

test('ids with any characters are encoded in the path and decoded back', () => {
  const href = S.buildUrl('drive', { car: ODD, drive: BIG });
  assert.equal(href, `/cars/car%20one%2F2%3Fx/drives/${BIG}`);
  assert.deepEqual([S.parseUrl(href).car, S.parseUrl(href).drive], [ODD, BIG]);
  assert.equal(S.parseUrl('/cars/%E0%A4%A/drives').page, 'not-found', 'bad percent-encoding is not a page');
});

test('the period travels in the query, in either shape', () => {
  const a = S.buildUrl('drives', { car: 'c1', period: { preset: '7d' } });
  assert.equal(a, '/cars/c1/drives?preset=7d');
  assert.deepEqual(S.parseUrl(a).period, { preset: '7d' });
  const b = S.buildUrl('timeline', { car: 'c1', period: { from: 1762000000000, to: 1763300000000 }, query: { kinds: ['drive', 'charge'], q: '' } });
  assert.equal(b, '/cars/c1/timeline?from=1762000000000&to=1763300000000&kinds=drive%2Ccharge');
  const pb = S.parseUrl(b);
  assert.deepEqual(pb.period, { from: 1762000000000, to: 1763300000000 });
  assert.deepEqual(pb.query, { kinds: 'drive,charge' });
  assert.deepEqual(S.parseUrl('/cars/c1/drives?from=200&to=100').period, { from: 100, to: 200 }, 'swapped');
  assert.deepEqual(S.parseUrl('/cars/c1/drives?from=100').period, { from: 100, to: null }, 'open end: until now');
  assert.equal(S.parseUrl('/cars/c1/drives?preset=fortnight').period, null);
  assert.equal(S.parseUrl('/cars/c1/drives?from=yesterday').period, null);
  assert.deepEqual(S.parseUrl('/cars/c1/drives?preset=7d&from=1&to=2').period, { from: 1, to: 2 }, 'explicit dates win');
  assert.deepEqual(S.parseUrl('https://sm.example/cars/c1/battery?preset=year#top'), {
    page: 'battery', car: 'c1', drive: null, charge: null, period: { preset: 'year' }, query: {}, path: '/cars/c1/battery',
  });
  assert.deepEqual(S.periodQuery({ preset: 'custom', from: 1.4, to: 2.6 }), { from: '1', to: '3' });
});

test('pages with and without a car', () => {
  assert.equal(S.buildUrl('charges', { car: 'c1' }), '/cars/c1/charges');
  assert.equal(S.buildUrl('charges', { query: { cars: 'all' } }), '/charges?cars=all');
  assert.deepEqual(S.parseUrl('/charges?cars=all'), { page: 'charges', car: null, drive: null, charge: null, period: null, query: { cars: 'all' }, path: '/charges' });
  assert.equal(S.buildUrl('statistics'), '/statistics');
  assert.equal(S.buildUrl('health', { car: 'c1' }), '/cars/c1/health');
  assert.equal(S.buildUrl('health'), '/system');
  assert.equal(S.buildUrl('fleet', { car: 'c1' }), '/');
  assert.equal(S.parseUrl('/').page, 'fleet');
  assert.equal(S.parseUrl('/cars/c1/').page, 'car');
  assert.equal(S.parseUrl('/nowhere').page, 'not-found');
  assert.throws(() => S.buildUrl('drive', { car: 'c1' }), RangeError);
  assert.throws(() => S.buildUrl('dashboard'), RangeError);
});

test('the store tells subscribers about real changes only', () => {
  const st = S.createStore({ a: 1, p: { preset: '7d' } });
  const seen = [];
  const off = st.subscribe((s, prev) => seen.push([prev.a, s.a]));
  st.set({ a: 1, p: { preset: '7d' } });
  st.set({ a: 2 });
  st.set((s) => ({ a: s.a + 1 }));
  off();
  st.set({ a: 9 });
  assert.deepEqual(seen, [[1, 2], [2, 3]]);
  assert.ok(Object.isFrozen(st.get()));
});

test('navigate changes the address, removes data-ready, and keeps the period for the tab', () => {
  htmlEl().dataset.ready = 'drives';
  const s = S.navigate('/cars/c7/drives?preset=7d&min_distance_km=10');
  assert.equal(htmlEl().dataset.ready, undefined);
  assert.deepEqual(historyLog, [['push', '/cars/c7/drives?preset=7d&min_distance_km=10']]);
  assert.deepEqual([s.page, s.car, s.period, s.periodFromUrl, s.query], ['drives', 'c7', { preset: '7d' }, true, { min_distance_km: '10' }]);
  assert.equal(S.lastCar(), 'c7');
  // a menu link without a period: the tab's last choice still applies
  const t = S.navigate('/cars/c7/timeline', { replace: true });
  assert.deepEqual([t.page, t.period, t.periodFromUrl], ['timeline', { preset: '7d' }, false]);
  assert.deepEqual(historyLog[1], ['replace', '/cars/c7/timeline']);
  assert.deepEqual(S.tabPeriod(), { preset: '7d' });
});

test('links carry the car and the chosen period; the car switcher keeps the page', () => {
  S.navigate('/cars/c1/timeline?preset=30d&kinds=drive');
  assert.equal(S.linkTo('drives'), '/cars/c1/drives?preset=30d');
  assert.equal(S.linkTo('places'), '/places', 'no period on a page without one');
  assert.equal(S.linkTo('settings-cars'), '/settings/cars/c1');
  assert.equal(S.linkTo('charges', { car: null }), '/charges?preset=30d');
  assert.equal(S.linkTo('drive', { drive: BIG }), `/cars/c1/drives/${BIG}?preset=30d`);
  assert.equal(S.linkTo('battery', { period: null }), '/cars/c1/battery');
  assert.equal(S.linkForCar('c2'), '/cars/c2/timeline?preset=30d&kinds=drive');
  S.navigate(`/cars/c1/drives/${BIG}?preset=30d`);
  assert.equal(S.linkForCar('c2'), '/cars/c2/drives?preset=30d', 'a drive belongs to one car: go to the list');
  S.navigate('/places');
  assert.equal(S.linkForCar('c2'), '/cars/c2', 'a page without a car goes to the overview, which has its own period');
  assert.equal(S.linkTo('car'), '/cars/c1', 'the last car is used when the page has none');
  S.forgetCar('c1');
  S.store.set({ car: null });
  assert.equal(S.linkTo('drives'), '/', 'no car known: Fleet');
});

test('with no car picked, a link leads to the only one the account sees; a car picked goes before it', () => {
  S.navigate('/places');
  S.setOnlyCar('c5');
  assert.equal(S.lastCar(), null, 'it is no pick of the person');
  assert.equal(S.linkCar(), 'c5');
  assert.equal(S.linkTo('drives'), '/cars/c5/drives');
  S.navigate('/cars/c7/drives');
  S.navigate('/places');
  assert.equal(S.linkTo('drives'), '/cars/c7/drives');
  S.forgetCar('c7');
  S.store.set({ car: null });
  S.setOnlyCar(null);
  assert.equal(S.linkTo('drives'), '/', 'a choice again: All cars, where the switcher asks');
});

test('the car overview has its own period: none carried in, none remembered, deep links kept', () => {
  // a custom period picked on a list page stays with the tab for the list pages only
  S.navigate('/cars/c1/drives');
  S.setPeriod({ from: 1794097101999, to: 1794108388476 });
  assert.equal(S.linkTo('car'), '/cars/c1', 'no period carried into the overview');
  assert.equal(S.linkTo('car', { car: 'c2' }), '/cars/c2');
  // opening the overview without one: its own default, not the tab's custom period
  const o = S.navigate('/cars/c1');
  assert.deepEqual([o.page, o.period, o.periodFromUrl], ['car', null, false]);
  // links from the overview carry the tab's period, not the overview's
  assert.equal(S.linkTo('charges'), '/cars/c1/charges?from=1794097101999&to=1794108388476');
  assert.equal(S.linkForCar('c2'), '/cars/c2');
  // a period picked on the overview on this visit: in its address, not in the tab's memory
  historyLog.length = 0;
  const p = S.setPeriod('7d');
  assert.deepEqual(historyLog.pop(), ['replace', '/cars/c1?preset=7d']);
  assert.deepEqual([p.period, p.periodFromUrl], [{ preset: '7d' }, true]);
  assert.deepEqual(S.tabPeriod(), { from: 1794097101999, to: 1794108388476 });
  assert.equal(S.linkTo('drives'), '/cars/c1/drives?from=1794097101999&to=1794108388476');
  // an explicit deep link still opens on its period, and is not remembered for the other pages
  const d = S.navigate('/cars/c1?from=1000&to=2000');
  assert.deepEqual([d.period, d.periodFromUrl], [{ from: 1000, to: 2000 }, true]);
  assert.deepEqual(S.tabPeriod(), { from: 1794097101999, to: 1794108388476 });
  const t = S.navigate('/cars/c1/timeline?preset=24h');
  assert.deepEqual(t.period, { preset: '24h' });
  assert.equal(S.navigate('/cars/c1').period, null, 'back on the overview: its own default again');
});

test('setPeriod and setQuery write the address without a navigation', () => {
  S.navigate('/cars/c1/drives?min_distance_km=5');
  htmlEl().dataset.ready = 'drives';
  historyLog.length = 0;
  S.setPeriod({ from: 1000, to: 2000 });
  assert.deepEqual(historyLog.pop(), ['replace', '/cars/c1/drives?from=1000&to=2000&min_distance_km=5']);
  assert.equal(htmlEl().dataset.ready, 'drives');
  S.setQuery({ min_distance_km: null, q: 'coffee' }, { push: true });
  assert.deepEqual(historyLog.pop(), ['push', '/cars/c1/drives?from=1000&to=2000&q=coffee']);
  S.setPeriod('year');
  assert.deepEqual(historyLog.pop(), ['replace', '/cars/c1/drives?preset=year&q=coffee']);
  S.setPeriod(null);
  assert.deepEqual(historyLog.pop(), ['replace', '/cars/c1/drives?q=coffee']);
  assert.equal(S.current().period, null);
  assert.equal(S.tabPeriod(), null);
  assert.throws(() => S.setPeriod('fortnight'), RangeError);
});

test('storage that throws is only a lost convenience', () => {
  const broken = { getItem() { throw new Error('blocked'); }, setItem() { throw new Error('blocked'); }, removeItem() { throw new Error('blocked'); } };
  const keep = [globalThis.localStorage, globalThis.sessionStorage];
  define('localStorage', broken);
  define('sessionStorage', broken);
  try {
    const s = S.navigate('/cars/c3/battery?preset=all');
    assert.deepEqual([s.car, s.period], ['c3', { preset: 'all' }]);
    assert.equal(S.lastCar(), null);
    assert.equal(S.tabPeriod(), null);
  } finally {
    define('localStorage', keep[0]);
    define('sessionStorage', keep[1]);
  }
});

test('splitSold keeps the order and puts sold cars apart', async () => {
  const { splitSold, isSold } = await import('../state.js');
  const r = splitSold([{ id: 'c1' }, { id: 'c0', sold: true }, { id: 'c2', sold: false }]);
  assert.deepEqual(r.active.map(c => c.id), ['c1', 'c2']);
  assert.deepEqual(r.sold.map(c => c.id), ['c0']);
  assert.equal(isSold(null), false);
});

test('preferredCar: main car, else last car (not sold), else pinned, else the first not sold', () => {
  const cars = [{ id: 'c1', sold: true }, { id: 'c2' }, { id: 'c3' }, { id: 'c4', sold: true }];
  const P = (p) => ({ main_car: null, last_car: null, pinned_cars: [], car_order: [], ...p });
  assert.equal(S.preferredCar(cars, P({ main_car: 'c3', last_car: 'c2' })), 'c3', 'the main car wins');
  assert.equal(S.preferredCar(cars, P({ main_car: 'c4' })), 'c4', 'a main car is kept even when sold');
  assert.equal(S.preferredCar(cars, P({ main_car: 'c9', last_car: 'c3' })), 'c3', 'a main car not seen is passed over');
  assert.equal(S.preferredCar(cars, P({ last_car: 'c1', pinned_cars: ['c4', 'c3'] })), 'c3', 'a sold last car and sold pins are passed over');
  assert.equal(S.preferredCar(cars, P({ last_car: 'c9', car_order: ['c1', 'c3'] })), 'c3', 'then the car order');
  assert.equal(S.preferredCar(cars, P({})), 'c2', 'else the first not sold, never the imported old car');
  assert.equal(S.preferredCar([{ id: 'c1', sold: true }], P({})), 'c1', 'only sold cars: the first');
  assert.equal(S.preferredCar([], P({ main_car: 'c1' })), null);
});

test('rememberCar saves last_car once after quick picks, never a sold car picked implicitly', async () => {
  const sent = [];
  S.configureCarMemory({ delayMs: 10, save: async (id) => { sent.push(id); return { last_car: id, main_car: null, pinned_cars: [], car_order: [] }; } });
  S.setCarPrefs({ main_car: null, last_car: 'c1', pinned_cars: [], car_order: [] });
  S.rememberCar('c1');
  S.rememberCar('c2');
  S.rememberCar('c3');
  S.rememberCar('c4', { sold: true, explicit: false });
  await new Promise((r) => setTimeout(r, 40));
  assert.deepEqual(sent, ['c3'], 'debounced: the newest pick only');
  assert.equal(S.carPrefs().last_car, 'c3');
  assert.equal(S.lastCar(), 'c3');
  S.rememberCar('c3');
  S.rememberCar('c4', { sold: true });
  await S.flushCar();
  assert.deepEqual(sent, ['c3', 'c4'], 'the same car again is not sent; a sold car opened explicitly is');
  // another device chose: the server's word replaces the local copy; a main car wins over it
  S.setCarPrefs({ main_car: 'c2', last_car: 'c1', pinned_cars: [], car_order: [] });
  assert.equal(S.lastCar(), 'c2');
  S.setCarPrefs({ main_car: null, last_car: 'c1', pinned_cars: [], car_order: [] });
  assert.equal(S.lastCar(), 'c1');
  S.configureCarMemory({ save: async () => { throw new Error('offline'); } });
  S.rememberCar('c5');
  await S.flushCar();
  assert.equal(S.lastCar(), 'c5', 'a failed save keeps the local copy');
});

test('a URL that only moves the #hash on the page shown is no new page: data-ready and the store stay', () => {
  S.navigate('/settings/integrations');
  htmlEl().dataset.ready = 'settings-integrations';
  const before = S.current();
  const seen = [];
  const off = S.subscribe((s) => seen.push(s.page));
  assert.equal(S.sameRoute('/settings/integrations#mqtt'), true);
  assert.equal(S.sameRoute('/settings/integrations?tab=setup#mqtt'), false, 'another query is another view');
  assert.equal(S.sameRoute('/settings/cars#data-sources'), false);
  const s = S.navigate('/settings/integrations#teslamate');
  off();
  assert.equal(s, before);
  assert.deepEqual(seen, []);
  assert.equal(htmlEl().dataset.ready, 'settings-integrations');
  assert.deepEqual(historyLog.at(-1), ['push', '/settings/integrations#teslamate']);
  // another page still re-routes
  S.navigate('/settings/cars#data-sources');
  assert.equal(htmlEl().dataset.ready, undefined);
  assert.equal(S.current().page, 'settings-cars');
});

test('on the car overview, which has a period of its own, a #hash is the same route while the tab remembers a period', () => {
  S.syncFromLocation('/cars/c1/drives?preset=7d'); // the tab remembers 7d
  S.syncFromLocation('/cars/c1');
  assert.equal(S.current().period, null);
  assert.equal(S.sameRoute('/cars/c1'), true, 'the URL the store was read from');
  assert.equal(S.sameRoute('/cars/c1#vehicle-info'), true, 'only the hash differs');
  assert.equal(S.sameRoute('/cars/c1?preset=30d#vehicle-info'), false, 'a period in the URL is another view');
  assert.equal(S.sameRoute('/cars/c1/drives'), false);
  let told = 0;
  const off = S.store.subscribe(() => { told++; });
  htmlEl().dataset.ready = 'car';
  S.navigate('/cars/c1#vehicle-info');
  off();
  assert.equal(htmlEl().dataset.ready, 'car', 'the page stays ready');
  assert.equal(told, 0);
});

test('forgetCar forgets the pack numbering kept under that car id and no other car\'s', () => {
  localStorage.setItem('sentrymate.pack-orient.c1', '{"start":"rear","order":"ltr"}');
  localStorage.setItem('sentrymate.pack-orient.c2', '{"start":"rear","order":"rtl"}');
  S.forgetCar('c1');
  assert.equal(localStorage.getItem('sentrymate.pack-orient.c1'), null);
  assert.ok(localStorage.getItem('sentrymate.pack-orient.c2'));
  S.forgetCar(null);
  assert.ok(localStorage.getItem('sentrymate.pack-orient.c2'), 'no car named: no car\'s numbering goes');
});

test('forgetCar: a car that is gone is not saved as the last one, nor called the only one', async () => {
  const sent = [];
  S.configureCarMemory({ delayMs: 10, save: async (id) => { sent.push(id); return { last_car: id, main_car: null, pinned_cars: [], car_order: [] }; } });
  S.setCarPrefs({ main_car: null, last_car: 'c1', pinned_cars: [], car_order: [] });
  S.rememberCar('c2');
  S.forgetCar('c2');
  await new Promise((r) => setTimeout(r, 40));
  assert.deepEqual(sent, []);
  assert.notEqual(S.lastCar(), 'c2');
  S.rememberCar('c3');
  S.forgetCar('c2'); // another car's going holds back no save
  await new Promise((r) => setTimeout(r, 40));
  assert.deepEqual(sent, ['c3']);
});

const answered = () => new Promise((r) => { setTimeout(r, 0); });

test('a page with something unsaved is asked before a move to another page, and holds it until the answer is yes', async () => {
  S.navigate('/places?place=p5');
  let asked = 0, answer = null;
  const off = S.setLeaveCheck(() => { asked++; return new Promise((r) => { answer = r; }); });
  htmlEl().dataset.ready = 'places';
  S.navigate('/cars/c1/drives');
  assert.deepEqual([asked, S.current().page, htmlEl().dataset.ready], [1, 'places', 'places']);
  assert.deepEqual(historyLog, [['push', '/places?place=p5']]);
  answer(false);
  await answered();
  assert.equal(S.current().page, 'places', 'a no keeps the page');
  S.navigate('/cars/c1/drives');
  answer(true);
  await answered();
  assert.deepEqual([asked, S.current().page], [2, 'drives']);
  assert.deepEqual(historyLog.at(-1), ['push', '/cars/c1/drives']);
  off();
  // nothing unsaved, a move that replaces the address (a session that ended), and a check taken back
  const free = S.setLeaveCheck(() => true);
  S.navigate('/places?place=p5');
  assert.equal(S.current().page, 'places');
  free();
  const held = S.setLeaveCheck(() => { asked++; return Promise.resolve(false); });
  S.navigate('/sign-in', { replace: true });
  assert.deepEqual([asked, S.current().page], [2, 'sign-in']);
  held();
  S.navigate('/places');
  assert.deepEqual([asked, S.current().page], [2, 'places']);
});

test('back with something unsaved puts the address back, and goes back once the answer is yes', async () => {
  const at = (path) => new URL(path, 'http://127.0.0.1');
  const heard = {};
  const w = { location: at('/places?place=p5'), addEventListener: (t, f) => { heard[t] = f; }, removeEventListener() {} };
  const had = { window: globalThis.window, location: globalThis.location, back: globalThis.history.back };
  let backs = 0, answer = null;
  define('window', w);
  define('location', w.location);
  globalThis.history.back = () => { backs++; };
  try {
    const stop = S.startRouting({ root: { addEventListener() {}, removeEventListener() {} } });
    assert.equal(S.current().page, 'places');
    const off = S.setLeaveCheck(() => new Promise((r) => { answer = r; }));
    const goTo = (path) => { w.location = at(path); define('location', w.location); heard.popstate(); };
    goTo('/places');
    assert.deepEqual(S.current().query, { place: 'p5' }, 'the page stays');
    assert.deepEqual(historyLog.at(-1), ['push', '/places?place=p5']);
    answer(false);
    await answered();
    assert.equal(backs, 0);
    goTo('/places');
    answer(true);
    await answered();
    assert.equal(backs, 1);
    goTo('/places'); // the step the yes made
    assert.deepEqual(S.current().query, {});
    off();
    stop();
  } finally {
    define('window', had.window);
    define('location', had.location);
    globalThis.history.back = had.back;
  }
});
