// Settings: Car control (/settings/car-control, ?car=c1), admins only: which cars can be sent commands through their
// Sentry USB, which commands, what is asked first and who may send them (docs/car-control.md B, F and G). Everything is
// off until an admin turns it on, and looking at this page keeps nothing.
//
// Every car: the switch for all of them (any admin turns it off, with the password alone; on needs an admin who sees
// every car). Cars: the cars the admin sees, with their pairing and their control; one is open at a time. Of that one:
// its control and its pairing (pages/car-control-pairing.js), what may be sent (groups, single commands, the switches
// beside them) and what is asked before a risky command, and who can do what (Change: pages/car-control-access.js).
// What is ticked is a draft until Save changes, kept per car while another car is looked at; each step says what it
// leaves open (the risk lines of shared/carcontrol.js). Last, how it is all protected.
//
// The commands that no car of this model and year has the parts for are left out of the lists; what was set for one of them
// stays as it is.
//
// Beside each switch that the Sentry USB has too stands what its last signed status says of its own ("Sentry USB: on");
// what is on here and refused there is said as a warning, and only then. That is read again every few seconds, without
// touching what is ticked.
//
// API: GET/PUT settings/car-control, POST car-control/off, POST cars/{car}/control/off, GET network (the web port).

import { h, replace } from '../shared/dom.js';
import { buildUrl } from '../shared/state.js';
import { CC_SETTINGS, CC_FLAGS, CC_RISK, CC_RISK_THEIRS, CC_CODE_WARNING, CC_TRUST, CC_LIMITS, CC_KILL, ccPiOn, ccPiProblems, ccTurnOnPi, ccTurnOnRisk, ccCarPath, ccGroup, ccVerb, ccFlagOf, ccPairing, ccControl, ccSteps, ccCarPatch, ccChanged, ccCarAdds, ccCarWords, ccGrantWords, ccMayUse } from '../shared/carcontrol.js';
import { ageText, equipmentOf } from '../shared/carcommands.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, note, pill, kv } from '../core/page.js';
import { emptyState, statePanel } from '../core/states.js';
import { dataTable } from '../core/table.js';
import { flash } from '../core/flash.js';
import { readNetwork } from '../core/address.js';
import { date } from '../core/fmt.js';
import { pairingPart } from './car-control-pairing.js';
import { accessDialog, askControl, riskBox, riskyTag, ccWords } from './car-control-access.js';

export const id = 'settings-car-control';
export const css = true;

const LOCAL = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
/** The pairing and what the Sentry USB says of its own switches are read again this often while the page is open. */
const REFRESH_MS = 5000;
/** From this many cars on there is a box to find one. */
const FIND_FROM = 9;
const ROLE = { admin: 'Admin', driver: 'Driver', viewer: 'Viewer' };
const tonePill = (p) => h('span', { class: ['pill', `pill--${p.tone}`] }, h('span', { class: 'dot', 'aria-hidden': 'true' }), p.text);
/** What the Sentry USB's own switch is, beside ours. */
const piTag = (c, what) => {
  const on = ccPiOn(c, what);
  return on == null ? null : h('span', { class: ['tag', on ? 'tag--live' : 'tag--plain'], title: 'The switch on the Sentry USB itself, as it last said' }, `Sentry USB: ${on ? 'on' : 'off'}`);
};
const copy = (c) => ({ ...c, groups: [...c.groups], verbs_off: [...c.verbs_off], min: { ...c.min } });

export async function mount(ctx) {
  const head = () => pageHead({ title: ctx.info.title, purpose: ctx.info.purpose });
  if (!ctx.admin) {
    replace(ctx.view, head(), statePanel(emptyState({ icon: 'lock', title: 'For admins', text: 'Only an admin can see and change car control.' })));
    ctx.ready();
    return undefined;
  }
  let set, network = null;
  const names = new Map();
  try {
    const [s, cars, net] = await Promise.all([
      ctx.api.get(CC_SETTINGS),
      ctx.api.list('cars', { sort: 'custom', limit: 500 }).all({ max: 5000 }).catch(() => []),
      readNetwork(ctx),
    ]);
    set = s;
    for (const c of cars) names.set(c.id, c);
    network = net;
  } catch (e) {
    if (!ctx.alive()) return undefined;
    if (e?.code !== 'session_only') { ctx.fail(e); return undefined; }
    replace(ctx.view, head(), statePanel(emptyState({ icon: 'lock', title: 'Car control can’t be used at this address', text: ccWords(e) })));
    ctx.ready();
    return undefined;
  }
  if (!ctx.alive()) return undefined;
  const carName = (c) => names.get(c)?.name || c;
  /** The groups with the commands a car can have. */
  const groupsOf = (c) => { const car = equipmentOf(names.get(c)); return set.groups.map((g) => ({ ...g, verbs: g.verbs.filter((v) => car.has(v.verb)) })); };
  // the person's own order of cars, the sold ones last
  const order = [...names.keys()];
  const sorted = () => [...set.cars].sort((a, b) => !!names.get(a.car)?.sold - !!names.get(b.car)?.sold || order.indexOf(a.car) - order.indexOf(b.car));

  const keeps = new Map();  // car -> its pairing's things of this visit (a password shown once, a typed host name)
  const drafts = new Map(); // car -> what was ticked and not saved yet
  const find = (c) => set.cars.find((x) => x.car === c);
  const firstCar = () => (find(ctx.query.car) || sorted().find((c) => c.pairing !== 'unpaired') || sorted()[0])?.car || null;
  let car = firstCar();

  const allBox = h('div'), carsBox = h('div'), carBox = h('div', { class: 'cc-one' });
  let pairing = null;

  async function reread() {
    try { set = await ctx.api.get(CC_SETTINGS, null, { maxAgeMs: 0 }); } catch (e) { flash(`Could not read car control again: ${ccWords(e)}`, { kind: 'error' }); return; }
    if (!ctx.alive()) return;
    if (!find(car)) { car = firstCar(); paintCar(); }
    paintAll(); paintCars(); paintParts();
  }
  /** A change sent: what went wrong is said, and the page shows what there is now. */
  async function sent(r, words) {
    if (!r) return false;
    if (r.failed) flash(ccWords(r.failed), { kind: 'error' }); else flash(words);
    await reread();
    return !r.failed;
  }

  /* ---------------------------------------------------------------- every car */
  function paintAll() {
    const on = set.enabled;
    const turn = async () => sent(await askControl(ctx, on
      ? { title: 'Turn car control off for every car?', submit: 'Turn off', danger: true, less: true, intro: 'No command is sent to any car until it is on again. What is set for each car and person stays.', run: (cred) => ctx.api.post('car-control/off', { confirm_password: cred.confirm_password }) }
      : { title: 'Turn car control on?', submit: 'Turn on', intro: 'Commands can then go to the cars whose own control is on, from the people you allow. Each car keeps its own switch.', run: (cred) => ctx.api.put(CC_SETTINGS, { version: set.version, enabled: true, ...cred }) }),
    on ? 'Car control is off for every car.' : 'Car control is on.');
    const can = on || set.can_turn_on;
    replace(allBox, panel({ title: 'Every car', icon: 'lock', cls: 'cc-all' },
      h('div', { class: 'cc-switch' },
        h('p', { class: 'cc-state' }, pill(on ? 'On' : 'Off', { tone: on ? 'live' : 'plain' }), ' ', on ? 'Commands can go to the cars that are on below.' : 'No command is sent to any car.'),
        h('button', { class: ['btn', !on && 'btn--primary', on && 'btn--danger'], type: 'button', disabled: !can, onclick: turn }, on ? 'Turn off for every car' : 'Turn car control on')),
      can ? null : note('Only an admin who sees every car can turn it on. You can turn your own cars on below; they wait for this switch.')));
  }

  /* ---------------------------------------------------------------- the cars */
  let typed = '';
  const carList = h('ul', { class: ['cc-cars', set.cars.length >= FIND_FROM && 'is-long'] });
  const search = h('input', { class: 'input', type: 'search', placeholder: 'Find a car', 'aria-label': 'Find a car', oninput: () => { typed = search.value.trim().toLowerCase(); paintList(); } });
  function paintList() {
    const shown = sorted().filter((c) => !typed || carName(c.car).toLowerCase().includes(typed));
    replace(carList, shown.length ? shown.map((c) => h('li', null, h('a', { class: 'cc-carlink', href: buildUrl('settings-car-control', { query: { car: c.car } }), 'aria-current': c.car === car ? 'true' : null },
      h('b', null, carName(c.car)), names.get(c.car)?.sold ? h('span', { class: 'tag tag--plain' }, 'Sold') : null,
      h('span', { class: 'cc-carlink-state' }, tonePill(ccPairing(c.pairing)), c.pairing === 'unpaired' && !c.enabled && !c.auto_off ? null : tonePill({ ...ccControl(set.enabled, c), text: `Control: ${ccControl(set.enabled, c).text.toLowerCase()}` })))))
      : h('li', { class: 'faint' }, 'No car matches.'));
  }
  function paintCars() {
    if (set.cars.length < 2) { replace(carsBox); return; }
    if (!carsBox.firstChild) replace(carsBox, panel({ title: 'Cars', icon: 'car' }, set.cars.length >= FIND_FROM ? search : null, carList));
    paintList();
  }

  /* ---------------------------------------------------------------- one car */
  const parts = { state: h('div'), settings: h('div'), who: h('div') };
  const piBox = h('div', { class: 'cc-pi' });
  function paintCar() {
    pairing = null;
    if (!car) { replace(carBox, statePanel(emptyState({ icon: 'car', title: 'No cars yet', text: 'A car shows here once it is known to Sentry Mate.' }))); return; }
    const mine = car;
    if (!keeps.has(car)) keeps.set(car, {});
    pairing = pairingPart(ctx, { car, name: carName(car), keep: keeps.get(car), network: () => network, piOn: () => ccPiOn(find(mine), 'control'), onChange: () => { if (car === mine) reread(); } });
    replace(carBox, h('h2', { class: 'cc-title', id: 'cc-car' }, carName(car)), parts.state,
      panel({ title: 'Pairing', icon: 'share' }, pairing.el), parts.settings, parts.who);
  }
  function paintParts() {
    const c = find(car);
    if (!c) { for (const el of Object.values(parts)) replace(el); return; }
    paintState(c); paintSettings(c); paintWho(c);
  }

  function paintState(c) {
    const now = ccControl(set.enabled, c);
    const paired = !['unpaired', 'awaiting_pi_key'].includes(c.pairing);
    if (!paired && !c.enabled && !c.auto_off) { replace(parts.state); return; }
    const on = c.enabled && !c.auto_off;
    const name = carName(c.car);
    const turn = async () => sent(await askControl(ctx, on
      ? { title: `Turn control off for ${name}?`, submit: 'Turn off', danger: true, less: true, intro: 'No command is sent to this car until it is on again. What is set for it stays.', run: (cred) => ctx.api.post(ccCarPath(c.car, 'off'), { confirm_password: cred.confirm_password }) }
      : { title: `Turn control on for ${name}?`, submit: 'Turn on', intro: h('div', { class: 'cc-access' }, h('p', null, c.groups.length ? `The groups that are on can then be sent: ${c.groups.map((g) => ccGroup(g).name).join(', ')}.` : 'No group is on yet, so nothing can be sent until you turn one on below.'), ccTurnOnPi(c) ? h('p', null, ccTurnOnPi(c)) : null, h('p', { class: 'note' }, ccTurnOnRisk(c))),
        run: (cred) => ctx.api.put(CC_SETTINGS, { version: set.version, cars: { [c.car]: { enabled: true, ...(c.auto_off ? { auto_off: null } : {}) } }, ...cred }) }),
    `Control is ${on ? 'off' : 'on'} for ${name}.`);
    const can = on || (paired && c.pairing !== 'needs_repair');
    replace(parts.state, panel({ title: 'Control of this car', icon: 'lock' },
      h('div', { class: 'cc-switch' },
        h('p', { class: 'cc-state' }, tonePill(now), ' ', now.why || (now.on ? 'Commands can be sent to this car, as far as the switches on its Sentry USB allow.' : 'No command is sent to this car.')),
        h('button', { class: ['btn', !on && 'btn--primary', on && 'btn--danger'], type: 'button', disabled: !can, onclick: turn }, on ? 'Turn off for this car' : c.auto_off ? 'Turn on again' : 'Turn on for this car')),
      can || c.auto_off ? null : note(c.pairing === 'needs_repair' ? 'Pair it again first.' : 'Pair its Sentry USB first.'),
      piBox));
    paintPi(c);
  }

  /** The Sentry USB's own switches, as its last signed status said. */
  function paintPi(c) {
    piBox.hidden = ['unpaired', 'awaiting_pi_key', 'needs_repair'].includes(c.pairing);
    const pi = c.pi, title = h('h3', { class: 'cc-sub' }, 'On the Sentry USB itself');
    if (!pi) { replace(piBox, title, note('It has its own switches, which can be changed only on its own page. They show here once it connects.')); return; }
    const groups = set.groups.filter((g) => ccPiOn(c, g.group)).map((g) => ccGroup(g.group).name);
    const slots = pi.car_code_slots || 0;
    replace(piBox, title,
      kv([
        ['Accept commands', pi.control_on ? h('span', { class: 'ok' }, 'On') : 'Off'],
        ['Groups that are on', groups.join(', ') || 'None'],
        ['Remote start', ccPiOn(c, 'remote_start') ? 'Allowed (it goes with Access there)' : pi.remote_start ? 'Off: Access is off there' : 'Its software can’t do it'],
        ['Car code for risky commands', `${pi.car_code_required ? 'On' : 'Off'}${slots ? `, ${slots} ${slots === 1 ? 'person has' : 'people have'} one` : ', nobody has one'}`],
        ['Last heard', `${ageText(pi.status_age_ms)} ago`],
      ]),
      ccPiProblems(c).map((p) => h('p', { class: 'note warn', dataset: { pi: p.code } }, p.text)));
  }
  /** What the Sentry USB says now, put beside the switches. What is ticked and not saved stays as it is. */
  async function refreshPi() {
    if (!car || ['unpaired', 'awaiting_pi_key'].includes(find(car)?.pairing) || document.querySelector('dialog[open]')) return;
    const mine = car;
    let all;
    try { all = await ctx.api.get(CC_SETTINGS, null, { maxAgeMs: 0 }); } catch { return; }
    const now = all.cars.find((x) => x.car === mine), c = find(mine);
    if (!ctx.alive() || car !== mine || !now || !c || document.querySelector('dialog[open]')) return;
    // changed elsewhere, or control turned itself off: all of it is drawn as it is now (what is ticked here stays a draft)
    if (ccChanged(set, all)) { set = all; paintAll(); paintCars(); paintParts(); pairing?.repaint(); return; }
    const was = ccPiOn(c, 'control');
    c.pi = now.pi;
    for (const f of piTags) f(c);
    // (only what the Sentry USB says is drawn again, so that a button keeps the focus)
    if (ccPiOn(c, 'control') === was) paintPi(c); else { paintState(c); pairing?.repaint(); paintList(); }
  }

  let piTags = [];   // of the settings as drawn: each puts what the Sentry USB says of one switch beside it
  const beside = (c, what) => {
    const el = h('span');
    const put = (x) => replace(el, piTag(x, what));
    piTags.push(put); put(c);
    return el;
  };
  function paintSettings(c) {
    piTags = [];
    const paired = !['unpaired', 'awaiting_pi_key'].includes(c.pairing);
    if (!paired && !c.groups.length && !c.enabled) { replace(parts.settings); return; }
    const base = copy(c);
    const d = { ...copy(c), ...(drafts.get(c.car) || {}) };
    d.min = { ...c.min, ...(drafts.get(c.car)?.min || {}) };
    const foot = h('div', { class: 'cc-foot', 'aria-live': 'polite' });
    const boxes = [];
    const changed = () => {
      const patch = ccCarPatch(base, d);
      const any = Object.keys(patch).length > 0;
      if (any) drafts.set(c.car, patch); else drafts.delete(c.car);
      for (const f of boxes) f();
      replace(foot, any ? [h('p', { class: 'cc-unsaved' }, 'Not saved yet: ', ccCarWords(base, d).join('. '), '.'),
        h('div', { class: 'cc-acts' }, h('button', { class: 'btn btn--primary', type: 'button', onclick: save }, 'Save changes'), h('button', { class: 'btn btn--ghost', type: 'button', onclick: () => { drafts.delete(c.car); paintSettings(c); } }, 'Undo changes'))] : null);
    };
    async function save() {
      const r = await askControl(ctx, {
        title: `Save the changes for ${carName(c.car)}?`, submit: 'Save', less: !ccCarAdds(base, d),
        intro: h('ul', { class: 'cc-plain' }, ccCarWords(base, d).map((t) => h('li', null, t))),
        run: (cred) => ctx.api.put(CC_SETTINGS, { version: set.version, cars: { [c.car]: ccCarPatch(base, d) }, ...cred }),
      });
      if (r && !r.failed) drafts.delete(c.car);
      if (r?.failed && ['stale_version', 'changed_meanwhile'].includes(r.failed.code)) {
        flash('Someone else changed car control meanwhile. Your changes are kept on top of theirs: check them and save again.', { kind: 'info' });
        await reread();
        return;
      }
      await sent(r, `Saved for ${carName(c.car)}.`);
    }
    const put = (list, x, on) => (on ? [...new Set([...list, x])] : list.filter((y) => y !== x));

    // a group with its commands: the box turns the group on, the list inside leaves single ones out
    const groupRow = (g) => {
      const { name, text } = ccGroup(g.group);
      // (the ones with a switch of their own are under Extra switches, not here, unless they were left out elsewhere)
      const verbs = g.verbs.filter((v) => !ccFlagOf(v.verb) || d.verbs_off.includes(v.verb));
      const count = h('span');
      const box = h('input', { type: 'checkbox', name: `group-${g.group}`, checked: d.groups.includes(g.group), onchange: () => { d.groups = put(d.groups, g.group, box.checked); changed(); } });
      const ticks = verbs.map((v) => {
        const t = h('input', { type: 'checkbox', checked: !d.verbs_off.includes(v.verb), onchange: () => { d.verbs_off = put(d.verbs_off, v.verb, !t.checked); changed(); } });
        return [t, h('li', null, h('label', { class: 'check' }, t, h('span', null, ccVerb(v.verb))), v.tier === 2 ? riskyTag() : null, v.admin_only && !g.admin_only ? h('span', { class: 'tag tag--plain' }, 'Admins only') : null)];
      });
      const follow = () => {
        const out = verbs.filter((v) => d.verbs_off.includes(v.verb)).length;
        count.textContent = out ? `${verbs.length - out} of ${verbs.length} commands` : `${verbs.length} commands`;
        for (const [t] of ticks) t.disabled = !box.checked;
      };
      boxes.push(follow);
      return h('div', { class: 'cc-group', dataset: { group: g.group } }, h('div', { class: 'row' }, h('label', { class: 'check' }, box, h('span', null, name)), beside(c, g.group)), h('p', { class: 'note' }, text),
        h('details', { class: 'cc-more' }, h('summary', null, count), h('ul', { class: 'cc-verbs cc-verbs--ticks' }, ticks.map(([, li]) => li))));
    };
    const flag = (k) => {
      const t = h('input', { type: 'checkbox', name: k, checked: d[k], onchange: () => { d[k] = t.checked; changed(); } });
      return h('div', { class: 'cc-group' }, h('div', { class: 'row' }, h('label', { class: 'check' }, t, h('span', null, CC_FLAGS[k][0])), k === 'remote_start' ? beside(c, k) : null), h('p', { class: 'note' }, CC_FLAGS[k][1]));
    };
    const lacking = c.who.filter((w) => w.role && w.role !== 'viewer' && !w.two_step).map((w) => w.name);
    const noSlot = c.who.filter((w) => w.role && w.role !== 'viewer' && !w.steps.slot).map((w) => w.name);
    const minBox = (k, label, extra = null) => {
      const more = extra ? h('p', { class: 'note warn' }, extra) : null;
      if (more) boxes.push(() => { more.hidden = !d.min[k]; });
      return riskBox({ label, risk: CC_RISK_THEIRS[k], checked: d.min[k], name: `min-${k}`, extra: more, onchange: (on) => { d.min[k] = on; changed(); } }).el;
    };
    const codeThere = h('p', { class: 'note warn' }, CC_CODE_WARNING), codeNow = h('p', { class: 'note' });
    piTags.push((x) => {
      const on = ccPiOn(x, 'car_code');
      codeThere.hidden = on === true;
      codeNow.textContent = on == null ? 'What the Sentry USB’s own switch says shows here once it connects.' : on ? 'The same switch is on at the Sentry USB, so it checks the code itself.' : 'The switch on the Sentry USB is off now.';
    });
    piTags.at(-1)(c);
    const codeMore = h('div', null, codeNow, codeThere, noSlot.length ? h('p', { class: 'note warn' }, `No car-code slot yet, so no risky commands: ${noSlot.join(', ')}. Give them one with Change, below.`) : null);
    boxes.push(() => { codeMore.hidden = !d.car_code; });
    replace(parts.settings, h('div', { class: 'cc-pair' },
      panel({ title: 'What may be sent', icon: 'check' },
        h('p', { class: 'note' }, 'Off for everyone until you tick it. Admins can use all that is on; drivers only what you give them.'),
        h('div', { class: 'cc-groups' }, groupsOf(c.car).map(groupRow)),
        h('h3', { class: 'cc-sub' }, 'Extra switches'), h('div', { class: 'cc-groups' }, Object.keys(CC_FLAGS).map(flag))),
      panel({ title: 'Before a risky command', icon: 'lock' },
        h('p', { class: 'note' }, 'Risky commands open the car or turn a protection off. They always ask to confirm. These ask everyone on this car for more, admins too. Each person can ask more of themselves, never less.'),
        minBox('password', 'Ask everyone for their password'),
        minBox('code', 'Ask everyone for their 2FA code', lacking.length ? `No two-step sign-in, so no risky commands until they set it up: ${lacking.join(', ')}.` : null),
        riskBox({ label: 'Require the car code', risk: CC_RISK.car_code, checked: d.car_code, name: 'car_code', extra: codeMore, onchange: (on) => { d.car_code = on; changed(); } }).el)),
    foot);
    changed();
  }

  /* ---------------------------------------------------------------- who can do what */
  const MARK = { all: 'All', some: 'Some', view: 'Sees', none: '–' };
  function paintWho(c) {
    if (parts.settings.firstChild == null) { replace(parts.who); return; }
    const on = groupsOf(c.car).filter((g) => c.groups.includes(g.group));
    const change = async (w) => { if (await accessDialog(ctx, { account: { id: w.account, name: w.name }, carName, car: c.car }) && ctx.alive()) await reread(); };
    const use = (w, g) => ccMayUse(c, w, g);
    const risky = (w) => w.role === 'admin' || (w.role === 'driver' && !!w.grant?.t2);
    const blocked = (w) => (w.steps.code && !w.two_step ? 'has no two-step sign-in' : w.steps.car_code && !w.steps.slot ? 'has no car-code slot' : null);
    const groupCol = (g) => ({ key: g.group, label: ccGroup(g.group).name, csv: (w) => MARK[use(w, g).mark], render: (w) => {
      const u = use(w, g);
      return h('span', { class: ['cc-mark', `cc-mark--${u.mark}`], title: u.verbs.map(ccVerb).join(', ') || null }, MARK[u.mark]);
    } });
    const table = dataTable(ctx, {
      title: 'Who can do what', icon: 'user', rows: c.who, label: `Who can do what with ${carName(c.car)}`, csvName: 'car-control', keepSort: false, cls: 'cc-who',
      note: on.length ? 'When control is on. Some: not every command of the group.' : 'No group is on for this car yet, so nobody can send anything.',
      columns: [
        { key: 'name', label: 'Name', render: (w) => h('span', { class: 'row cc-name' }, h('b', null, w.name), w.account === ctx.me?.id ? h('span', { class: 'tag tag--live' }, 'you') : null) },
        { key: 'role', label: 'Role', csv: (w) => ROLE[w.role] || 'Ended', render: (w) => h('span', null, w.role ? ROLE[w.role] : h('span', { class: 'warn' }, 'Ended'), w.role && w.grant?.expires_ms != null ? h('span', { class: 'faint' }, ` until ${date(w.grant.expires_ms - 1, LOCAL)}`) : null) },
        ...on.map(groupCol),
        { key: 'steps', label: 'Risky commands ask for', csv: (w) => (risky(w) ? ccSteps(w.steps) : 'None allowed'), render: (w) => (risky(w) ? h('span', null, ccSteps(w.steps), blocked(w) ? h('span', { class: 'warn cc-block' }, blocked(w)) : null) : h('span', { class: 'faint' }, 'None allowed')) },
        { key: 'act', label: 'Change', csv: false, render: (w) => h('button', { class: 'btn btn--sm', type: 'button', title: ccGrantWords(w.grant), 'aria-label': `Change what ${w.name} may do`, onclick: () => change(w) }, 'Change') },
      ],
    });
    replace(parts.who, table.el,
      c.others ? h('p', { class: 'note cc-whonote cc-others' }, 'Other accounts that you are not shown can use this car too: those that also see a car you don’t. An admin who sees every car can change them; you can turn the car’s control off.') : null,
      h('p', { class: 'note cc-whonote' }, 'To give someone else access, open ', h('a', { class: 'link', href: buildUrl('settings-server') }, 'Settings: Server and access'), ' and press Car control beside their account. They must see the car first.'));
  }

  /* ---------------------------------------------------------------- how it is protected */
  const trust = panel({ title: 'How it is protected', icon: 'info', cls: 'cc-trust' },
    CC_TRUST.map(([title, text]) => h('p', null, title ? h('b', null, `${title}. `) : null, text)),
    h('h3', { class: 'cc-sub' }, 'What it does not do'),
    h('ul', { class: 'cc-plain' }, CC_LIMITS.map((t) => h('li', null, t))),
    h('p', null, h('b', null, CC_KILL)));

  function show(c) {
    car = c;
    paintCar(); paintParts();
    if (set.cars.length > 1) paintList();
    return pairing ? pairing.load() : null;
  }
  paintAll(); paintCars();
  await show(car);
  if (!ctx.alive()) return undefined;
  replace(ctx.view, head(), h('div', { class: 'settings-stack cc' }, allBox, carsBox, carBox, trust));
  ctx.every(REFRESH_MS, async () => { await pairing?.refresh(); if (ctx.alive()) await refreshPi(); });
  ctx.ready();
  return { onQuery: async (q) => {
    const c = find(q.car)?.car || firstCar();
    if (c === car) return;
    await show(c);
    document.getElementById('cc-car')?.scrollIntoView({ block: 'start' });
  } };
}
