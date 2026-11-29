// The battery health test card of Battery (/cars/{car}/battery): Tesla's Service-mode test, in which the car,
// plugged in to AC, drains its pack to a low level with its own heaters (about 6 kW while parked), charges on AC to
// 100 %, then shows a health % in Service mode (12 to 48 hours).
// API: GET cars/{car}/battery (health_tests, current_test), GET cars/{car}/now (flags.battery_health_test, and the
// `now` events), PUT cars/{car}/battery/health-tests/{test} (the Service mode's %, admins), GET cars/{car}/series and
// cars/{car}/signals (the timeline of the card). The test shown is in the address (?test=<id>), so a link opens it.

import { h, replace } from '../shared/dom.js';
import { format } from '../shared/units.js';
import { formatDuration, formatTime } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { icon } from '../core/icons.js';
import { panel, metric, kv, note, pill } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { field, form } from '../core/form.js';
import { flash } from '../core/flash.js';
import { mountScrub } from '../core/scrub.js';
import { signalLane, seriesLane, laneLoader, dataBounds } from '../core/signals.js';
import { when, ago, dateTime } from '../core/fmt.js';
import { PHASE, ABORT, outcomeWords } from './health-test-words.js';

const enc = encodeURIComponent;
const MIN = 60000;

// the signals the band lane may read, best first (the DBC's names on a real server, the dev server's own)
const BAND_SIGNALS = [/^BMS_uiChargeStatus$/i, /^bms_state$/i, /^BMS_state$/i, /^charge_status$/i];

const pct1 = (v) => (v == null ? '—' : format(v, 'percent', { digits: 0 }));
const kwh = (v) => format(v, 'energy');

/**
 * The card, for a car whose /battery answer is `bat`. Returns { el, onQuery(query), ready } or null when the car has
 * no test (and none was asked for). `onQuery` takes a change of ?test= in place.
 */
export function healthTestCard(ctx, bat) {
  const car = ctx.car, cid = car.id, tz = ctx.tz, base = `cars/${enc(cid)}`;
  let tests = [...(bat.health_tests || [])];
  const current = bat.current_test || null;
  if (current && !tests.some((t) => t.id === current.id)) tests = [current, ...tests];
  if (!tests.length) return null;
  const now = () => ctx.api.now();
  const byId = (id) => tests.find((t) => t.id === id) || null;
  let selected = byId(ctx.query.test) || current || tests[0];
  let liveFlag = null; // flags.battery_health_test of /now: { value, at_ms }
  let scrub = null, lanes = [], bounds = null;

  const body = h('div', { class: 'ht-body' });
  const side = h('span', { class: 'panel-side' });
  const timeline = h('div', { class: 'ht-timeline' });
  const scrubBox = h('div', { class: 'sc-box ht-scrub' });
  const history = h('div', { class: 'ht-history' });
  const el = panel({ title: 'Battery health test', icon: 'battery', cls: 'bat-ht', id: 'health-test', side },
    h('p', { class: 'note ht-intro' }, 'Tesla’s Service mode test: the car, plugged in to AC, drains its pack to a low level with its own heaters (about 6 kW while parked), charges on AC to 100 %, then shows a health % in Service mode. It takes 12 to 48 hours.'),
    body, timeline, history);

  const isLive = (t) => t.outcome === 'ongoing' && liveFlag?.value && String(liveFlag.value.start_ms) === t.id;

  /* ---------- the test shown */
  const tlNote = h('p', { class: 'note ht-tl-note' });
  function paint() {
    const t = selected;
    const ongoing = t.outcome === 'ongoing';
    const f = isLive(t) ? liveFlag : null;
    const silent = t.can_silent_since_ms ?? (f?.value?.can_silent_since_ms ?? null);
    replace(tlNote, 'Drag to move, scroll or pinch to zoom.' + (silent != null
      ? ' Pack power, battery temperature and full pack energy come from CAN, so they stop where the CAN Bridge lost power; the battery % goes on from the Tesla API.'
      : ' Pack power, battery temperature and full pack energy come from CAN; the battery % comes from the Tesla API.'));
    const phase = t.phase;
    const soc = ongoing ? (f?.value?.soc_pct ?? t.soc_end_pct) : t.soc_end_pct;
    const socAt = ongoing ? (f?.at_ms ?? t.last_ms) : (t.end_ms ?? t.last_ms);
    const stale = ongoing && socAt != null && now() - socAt > 5 * MIN;
    const pillTone = t.outcome === 'aborted' ? 'warm' : ongoing ? (phase === 'charge' ? 'live' : 'warm') : 'plain';
    replace(side, current && t.id !== current.id ? h('a', { class: 'panel-link ht-latest', href: ctx.link('battery'), title: 'Show the test going on' }, 'Test going on', icon('chev-r', 'ico--sm')) : null,
      pill(t.outcome === 'aborted' ? 'Aborted' : PHASE[phase] || phase, { tone: pillTone, ic: ongoing ? 'live' : t.outcome === 'done' ? 'check' : 'warn', lg: true }));

    const parts = [];
    // what the test shows by its end: a new full pack energy and the % of the Service mode
    if (silent != null) {
      parts.push(h('p', { class: 'note warn ht-silent', role: 'status' }, icon('warn', 'ico--sm'), ' ',
        h('b', null, 'CAN Bridge unpowered: '), `no CAN data since ${formatTime(silent, tz)}${sameDay(silent) ? '' : ` on ${when(silent, tz)}`} (likely the car cut accessory power at low charge). `,
        `Battery % and charging come from the Tesla API${socAt != null ? `, as of ${ago(socAt)}` : ''}; the pack load and the pack’s own readings are not read until the CAN Bridge has power again.`));
    }
    if (t.outcome === 'aborted') {
      parts.push(h('p', { class: 'note warn ht-aborted', role: 'status' }, icon('warn', 'ico--sm'), ` The test was aborted: ${ABORT[t.abort_reason] || 'it did not run through'}.`));
    }

    // the live figures
    const load = ongoing && phase === 'discharge' && silent == null ? f?.value?.load_kw ?? null : null;
    const loadWhy = silent != null ? 'No CAN data: the pack load is read from CAN' : phase === 'charge' ? 'The pack is charging' : 'Not read yet';
    const age = ongoing ? ` as of ${ago(socAt)}` : '';
    const socEl = h('div', { class: 'bat-soc ht-soc' },
      h('span', { class: 'metric-label' }, ongoing ? 'Battery now' : 'Battery at the end'),
      h('span', { class: 'bat-soc-val' }, soc == null ? '—' : formatNumber(soc, { maximumFractionDigits: 0 }), h('small', null, '%')),
      h('span', { class: ['explain', stale && 'is-stale'] }, soc == null ? 'No reading yet.' : ongoing ? `${silent != null ? 'From the Tesla API, ' : ''}${age.trim()}` : 'The battery % the car showed when the test ended.'));
    parts.push(h('div', { class: 'ht-top' },
      socEl,
      h('div', { class: 'bat-now-side ht-now-side' },
        ongoing ? metric('Pack load', load, 'power', { size: 'sm', explain: silent != null ? null : phase === 'discharge' ? 'What the pack gives now, by the car’s heaters.' : 'No load while the pack charges.', why: loadWhy }) : null,
        metric('Started', h('span', { class: 'q' }, h('span', { class: 'q-v ht-when' }, dateTime(t.start_ms, tz))), null, { size: 'sm', explain: ongoing ? `${formatDuration(Math.max(0, now() - t.start_ms))} ago` : 'In the car’s zone.' }),
        ongoing ? metric('Full pack energy before', t.nfp_before_kwh, 'energy', { size: 'sm', explain: 'The car’s own nominal figure, which the test recalculates.', why: 'Not read' }) : null)));
    parts.push(progress(t, soc, ongoing, phase));
    parts.push(steps(t, ongoing, phase));

    // the load's source and the figures of the discharge
    const rows = [
      ['Load', phase === 'discharge' || t.discharged_kwh != null ? 'The car’s heaters (battery and cabin), on purpose' : '—', { icon: 'thermo', title: 'In the discharge the car runs its heaters to use the pack up' }],
      ['Average load', t.mean_load_kw == null ? '—' : `${format(t.mean_load_kw, 'power')}${t.peak_load_kw != null ? ` (peak ${format(t.peak_load_kw, 'power')})` : ''}`, { icon: 'gauge' }],
      ['Battery at the start', pct1(t.soc_start_pct), { icon: 'battery' }],
      ['Lowest battery', pct1(t.soc_floor_pct), { icon: 'battery', title: ongoing && phase === 'discharge' ? 'The lowest so far' : 'Where the discharge ended' }],
      ['Out of the pack, discharge', t.discharged_kwh == null ? '—' : kwh(t.discharged_kwh), { icon: 'bolt', title: 'Integrated from the pack’s power' }],
      t.charge_start_ms != null || t.charged_kwh != null ? ['Into the pack, lowest to 100 %', t.charged_kwh == null ? '—' : kwh(t.charged_kwh), { icon: 'plug', title: 'Measured at the pack, from the lowest point to the end of the charge' }] : null,
    ];
    parts.push(kv(rows));

    // afterwards
    if (!ongoing && t.outcome === 'done') parts.push(result(t));
    replace(body, ...parts);
  }

  const sameDay = (ms) => new Date(ms).toLocaleDateString('en-CA', { timeZone: tz }) === new Date(now()).toLocaleDateString('en-CA', { timeZone: tz });

  // the SOC from start to the lowest point, then the lowest point to 100 %
  function progress(t, soc, ongoing, phase) {
    const start = t.soc_start_pct ?? 0, low = ongoing && phase === 'discharge' ? (soc ?? start) : (t.soc_floor_pct ?? soc ?? start);
    const nowAt = soc ?? low;
    const charging = t.charge_start_ms != null || phase === 'charge' || t.outcome === 'done';
    const label = `Battery ${pct1(start)} at the start, ${ongoing && phase === 'discharge' ? 'now' : 'lowest'} ${pct1(low)}${charging ? `, then ${ongoing && phase !== 'done' ? `now ${pct1(nowAt)}` : 'charged to ' + pct1(t.soc_end_pct)}` : ''}`;
    return h('div', { class: 'ht-progress' },
      h('div', { class: ['ht-track', charging && 'is-two'], role: 'img', 'aria-label': label,
        vars: { '--start': `${clampPct(start)}%`, '--low': `${clampPct(low)}%`, '--now': `${clampPct(charging ? nowAt : low)}%` } },
      h('i', { class: 'ht-dis' }), charging ? h('i', { class: 'ht-chg' }) : null, h('i', { class: 'ht-mark', title: `Now ${pct1(nowAt)}` })),
      h('div', { class: 'ht-scale', 'aria-hidden': 'true', vars: { '--start': `${clampPct(start)}%`, '--low': `${clampPct(low)}%` } },
        h('span', { class: 's0' }, '0'), start < 75 && start > 15 ? h('span', { class: 'sst' }, pct1(start)) : null, Math.abs(start - low) > 6 && low > 10 ? h('span', { class: 'slo' }, pct1(low)) : null, h('span', { class: 's100' }, '100 %')),
      h('p', { class: 'ht-key' },
        h('span', null, h('i', { class: 'k-dis' }), `Discharge ${pct1(start)} to ${pct1(low)}`),
        charging ? h('span', null, h('i', { class: 'k-chg' }), `Charge ${pct1(low)} to ${ongoing && phase !== 'done' ? pct1(nowAt) + ' so far' : pct1(t.soc_end_pct)}`) : h('span', { class: 'faint' }, 'The charge to 100 % follows')));
  }
  const clampPct = (v) => Math.max(0, Math.min(100, v ?? 0));

  function steps(t, ongoing, phase) {
    const at = t.outcome === 'done' ? 3 : phase === 'charge' ? 2 : 1;
    const st = (n, text, sub) => h('li', { class: ['ht-step', n < at && 'is-done', n === at && ongoing && 'is-now', n === at && !ongoing && 'is-done'], 'aria-current': n === at && ongoing ? 'step' : null },
      h('span', { class: 'ht-step-n' }, n < at || (n === at && !ongoing && t.outcome === 'done') ? icon('check', 'ico--sm') : String(n)), h('span', null, text, sub ? h('span', { class: 'faint' }, ` ${sub}`) : null));
    return h('ol', { class: 'ht-steps', 'aria-label': 'The steps of the test' },
      st(1, 'Discharge', t.discharge_end_ms != null ? formatDuration(t.discharge_end_ms - t.start_ms) : ongoing && phase === 'discharge' ? `${formatDuration(Math.max(0, now() - t.start_ms))} so far` : ''),
      st(2, 'Charge to 100 %', t.charge_start_ms != null ? (t.end_ms != null ? formatDuration(t.end_ms - t.charge_start_ms) : `${formatDuration(Math.max(0, now() - t.charge_start_ms))} so far`) : ''),
      st(3, 'Service mode shows the result', t.service_health_pct != null ? `${formatNumber(t.service_health_pct, { maximumFractionDigits: 1 })} %` : ''));
  }

  // after a test that ran through: the new full pack energy and the percentage read in the car
  function result(t) {
    const change = t.nfp_change_kwh;
    const can = !!ctx.admin;
    const f = field({
      label: 'Health % shown in Service mode', name: 'service_health_pct', type: 'number', value: t.service_health_pct, path: 'service_health_pct',
      hint: 'Read it in the car, in Service mode, after the test. A number from 0 to 100; leave it empty to take it off.',
      attrs: { step: 0.1, inputmode: 'decimal', disabled: !can },
    });
    const fm = form({
      fields: [f], submit: 'Save',
      async onSubmit(v) {
        if (!can) return;
        const r = await ctx.api.put(`${base}/battery/health-tests/${enc(t.id)}`, { service_health_pct: v.service_health_pct });
        const i = tests.findIndex((x) => x.id === t.id);
        if (i >= 0) tests[i] = { ...tests[i], ...r };
        if (selected.id === t.id) selected = tests[i];
        flash(v.service_health_pct == null ? 'The Service mode percentage was taken off.' : 'The Service mode percentage was saved.', { next: true });
        paint(); paintHistory();
      },
    });
    if (!can) fm.el.querySelector('button[type="submit"]')?.setAttribute('disabled', '');
    return h('div', { class: 'ht-result' },
      h('h3', { class: 'life-h' }, icon('check', 'ico--sm'), 'What the test measured'),
      h('div', { class: 'figures ht-figures' },
        metric('Full pack energy', t.nfp_after_kwh == null ? null : h('span', { class: 'q' }, h('span', { class: 'q-v' }, `${kwh(t.nfp_before_kwh)} → ${kwh(t.nfp_after_kwh)}`)), null,
          { explain: change == null ? 'The car’s figure before and after the test.' : `${format(change, 'energy', { sign: true })} over the test. The car’s own nominal figure, read after the charge was complete.`, why: 'Not read after the charge' }),
        metric('Into the pack', t.charged_kwh, 'energy', { explain: 'Measured, from the lowest point to 100 %.', why: 'Not measured' }),
        metric('Duration', t.end_ms != null ? t.end_ms - t.start_ms : null, 'duration', { explain: `From ${formatTime(t.start_ms, tz)} to ${t.end_ms != null ? formatTime(t.end_ms, tz) : '—'}.` })),
      can ? fm.el : kv([['Health % shown in Service mode', t.service_health_pct == null ? 'Not entered' : `${formatNumber(t.service_health_pct, { maximumFractionDigits: 1 })} %`, { icon: 'lock' }]]),
      !can ? note(icon('lock', 'ico--sm'), ' Only an admin can enter it.') : null);
  }

  /* ---------- the timeline of the test */
  const viewOf = (t) => {
    const end = t.end_ms ?? Math.max(t.last_ms ?? t.start_ms, now());
    const margin = Math.max(30 * MIN, (end - t.start_ms) * 0.06);
    return [t.start_ms - margin, end + margin];
  };
  async function init() {
    const [bnd, signals, nowObj] = await Promise.all([
      dataBounds(ctx, base, now()),
      ctx.api.get(`${base}/signals/latest`, { search: 'bms', limit: 200 }).then((r) => r.items || []).catch(() => []),
      ctx.api.get(`${base}/now`).catch(() => null),
    ]);
    if (!ctx.alive()) return;
    bounds = bnd;
    liveFlag = nowObj?.flags?.battery_health_test || null;
    const row = BAND_SIGNALS.map((rx) => signals.find((s) => rx.test(s.series))).find(Boolean);
    lanes = [
      ...(row ? [signalLane({ ...row, kind: 'named' }, 0)] : []),
      seriesLane('soc_pct', 1), seriesLane('power_kw', 0), seriesLane('battery_c', 3), seriesLane('full_pack_kwh', 4, { label: 'Full pack energy' }), seriesLane('charge_power_kw', 5),
    ];
    paint();
    paintHistory();
    replace(timeline, h('h3', { class: 'life-h' }, icon('timeline', 'ico--sm'), 'Timeline of the test'), scrubBox,
      tlNote);
    scrub = mountScrub(scrubBox, ctx, {
      tz, bounds, view: viewOf(selected), lanes, maxSpanMs: 6 * 86400000,
      label: `${car.name}: battery health test`,
      load: laneLoader(ctx, base, () => lanes),
    });
    await scrub.ready;
    ctx.events('now', (ev) => {
      if (ev.data?.car !== cid) return;
      const flag = ev.data.now?.flags?.battery_health_test;
      if (flag === undefined) return;
      liveFlag = flag;
      if (isLive(selected) || selected.outcome === 'ongoing') paint();
    });
  }

  /* ---------- the tests so far */
  function paintHistory() {
    if (tests.length < 2) { replace(history); return; }
    const table = dataTable(ctx, {
      title: 'Battery health tests', icon: 'battery', label: 'Battery health tests', rows: tests, cls: 'ht-table',
      columns: [
        { key: 'start_ms', label: 'Started', sort: true, render: (r) => h('span', { class: 'cell-text' }, dateTime(r.start_ms, tz), r.id === selected.id ? h('span', { class: 'sub' }, 'shown above') : null), csv: { label: 'Started', value: (r) => new Date(r.start_ms).toISOString() } },
        { key: 'outcome', label: 'Outcome', sort: true, value: (r) => r.outcome, render: (r) => h('span', { class: 'cell-text' }, outcomeWords(r)), csv: { label: 'Outcome', value: (r) => outcomeWords(r) } },
        { key: 'nfp', label: 'Full pack energy', num: true, value: (r) => r.nfp_after_kwh ?? r.nfp_before_kwh ?? 0, render: (r) => h('span', { class: 'cell-text cell-num' }, `${r.nfp_before_kwh == null ? '—' : kwh(r.nfp_before_kwh)} → ${r.nfp_after_kwh == null ? '—' : kwh(r.nfp_after_kwh)}`),
          csv: [{ label: 'Full pack before (kWh)', value: (r) => r.nfp_before_kwh }, { label: 'Full pack after (kWh)', value: (r) => r.nfp_after_kwh }] },
        { key: 'service', label: 'Service mode %', num: true, value: (r) => r.service_health_pct ?? -1, render: (r) => h('span', { class: 'cell-text cell-num' }, r.service_health_pct == null ? '—' : `${formatNumber(r.service_health_pct, { maximumFractionDigits: 1 })} %`), csv: { label: 'Service mode %', value: (r) => r.service_health_pct } },
      ],
      sort: { key: 'start_ms', dir: 'desc' }, keepSort: false,
      rowHref: (r) => ctx.link('battery', { query: { test: r.id } }),
      rowClass: (r) => (r.id === selected.id ? 'is-current' : null),
      csv: { filename: 'battery-health-tests', columns: [{ label: 'Started', value: (r) => new Date(r.start_ms).toISOString() }, { label: 'Outcome', value: (r) => outcomeWords(r) }, { label: 'Full pack before (kWh)', value: (r) => r.nfp_before_kwh }, { label: 'Full pack after (kWh)', value: (r) => r.nfp_after_kwh }, { label: 'Service mode %', value: (r) => r.service_health_pct }] },
      note: 'Each row opens that test here.',
    });
    replace(history, table.el);
  }

  /* ---------- the address */
  function onQuery(query) {
    const next = byId(query.test) || current || tests[0];
    if (next.id === selected.id) return;
    selected = next;
    paint(); paintHistory();
    scrub?.setView(...viewOf(selected));
  }

  return { el, onQuery, ready: init(), select: (id) => { const t = byId(id); if (t) { ctx.setQuery({ test: t.id === current?.id ? null : t.id }); onQuery({ test: t.id }); } } };
}
