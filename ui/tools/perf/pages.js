// The pages measure.js opens (--pages), by name: (car, drive, charge) => address. Every pack shares the ROUTES of
// ui/shared/state.js. "settings" is Settings: Display and units; "fleet" is All cars, where the installed app starts;
// "system" is Health for the whole server.
'use strict';

const PATHS = {
  fleet: () => '/',
  car: (c) => `/cars/${c}`,
  drives: (c) => `/cars/${c}/drives`,
  charges: (c) => `/cars/${c}/charges`,
  battery: (c) => `/cars/${c}/battery`,
  drive: (c, d) => `/cars/${c}/drives/${d}`,
  charge: (c, d, ch) => `/cars/${c}/charges/${ch}`,
  thermal: (c) => `/cars/${c}/thermal`,
  timeline: (c) => `/cars/${c}/timeline`,
  statistics: (c) => `/cars/${c}/statistics`,
  logbook: (c) => `/cars/${c}/logbook`,
  trip: (c) => `/cars/${c}/trip`,
  software: (c) => `/cars/${c}/software`,
  health: (c) => `/cars/${c}/health`,
  'signals-chart': (c) => `/cars/${c}/signals-chart`,
  efficiency: (c) => `/cars/${c}/efficiency`,
  logs: (c) => `/cars/${c}/logs`,
  travel: () => '/travel',
  places: () => '/places',
  'wall-connector-report': () => '/reports/wall-connector',
  settings: () => '/settings/display',
  'settings-integrations': () => '/settings/integrations',
  'settings-cars': () => '/settings/cars',
  'settings-server': () => '/settings/server',
  'settings-maps': () => '/settings/maps',
  import: () => '/settings/import',
  system: () => '/system',
};

module.exports = { PATHS };
