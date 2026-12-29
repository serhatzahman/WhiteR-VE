// What waits for someone, and every host with what runs on it.

import { address, go } from '../app.js';
import { get, session } from '../api.js';
import { button, dot, fill, h, heading, icon, menu, meter, segments, state, sync } from '../dom.js';
import { KINDS, KIND_SYMBOLS, SOON, bytes, mebibytes, mib, number, ofBytes, percent, status } from '../format.js';
import { chart, spark } from '../chart.js';
import { t } from '../i18n.js';
import { editLabels, knownTags, manyActions, tagsOf } from '../many.js';
import { changed, data, inScope, link, live, need, nodes, scope, usage } from '../store.js';
import { waiting } from '../waiting.js';
import { addressesOf, canStart, clone, cpuShare, furtherActions, isRunning, isTemplate, memoryShare, start, stop } from '../workload.js';

/** The search is the field at the top of every page. */
const filter = { kind: '', tag: '' };
/** Numbers of the workloads that something will be done with, or `null` while nobody is choosing. */
let chosen = null;
/** The workload under the pointer, in the table and in the memory of its host. */
let lit = null;
const order = { by: 'number', isDown: false };
let range = 'live';
let past = {};
/** The hour before the page was opened, for the lines beside the workloads. */
let hour = [];
/** How many hosts `hour` was asked for. After logging in, the page is shown before they are known. */
let hourOf = 0;
let view = null;

const share = (part, whole) => (whole ? (part / whole) * 100 : 0);
const sum = (values) => values.reduce((total, value) => total + value, 0);
const takenOf = (pool) => share(pool.total_bytes - pool.available_bytes, pool.total_bytes);
/** From here on, a share is shown as a warning. */
const HIGH = 85;
const MINUTE = 60 * 1000;
const MIB = 1024 * 1024;

/** The same steps as in the history, so that the last seconds do not become a knot at the end. */
function byMinute(points) {
  const minutes = new Map();
  for (const point of points) {
    const at = Math.floor(point.at / MINUTE) * MINUTE;
    if (!minutes.has(at)) minutes.set(at, []);
    minutes.get(at).push(point);
  }
  if (minutes.size < 2 && !hour.length) return points;
  const mean = (known, field) => sum(known.map((point) => point[field])) / known.length;
  return [...minutes].map(([at, known]) => ({ at, cpu: mean(known, 'cpu'), memory: mean(known, 'memory') }));
}

// Workloads

/** Memory in use, or null while nothing is measured. */
const usedBy = (one) => (isRunning(one) ? usage.get(one.vmid)?.memory_mib ?? null : null);

/** Columns of the table of a host: the key of its name, and what it is sorted by. */
const COLUMNS = {
  name: ['name', (one) => one.name],
  status: ['state', (one) => status(one)[1]],
  number: ['web-number', (one) => one.vmid],
  kind: ['web-kind', (one) => KINDS[one.kind]],
  tags: ['tags', null],
  cpu: ['web-processor', (one) => cpuShare(one) ?? -1],
  memory: ['memory', (one) => usedBy(one) ?? -1],
  address: ['address', (one) => addressesOf(one)[0] ?? ''],
};
/** What is only worth comparing from the top. */
const FROM_THE_TOP = ['cpu', 'memory'];

function matches(one) {
  const text = scope.search.trim().toLowerCase();
  return (!filter.kind || one.kind === filter.kind)
    && (!filter.tag || tagsOf(one).includes(filter.tag))
    && [one.name, String(one.vmid), one.node, ...tagsOf(one), ...addressesOf(one)].some((part) => part.toLowerCase().includes(text));
}

function sorted(all) {
  const read = COLUMNS[order.by]?.[1] ?? ((one) => one.vmid);
  const compare = (a, b) => (typeof a === 'string' ? a.localeCompare(b, undefined, { numeric: true }) : a - b);
  return all.sort((a, b) => (order.isDown ? -1 : 1) * compare(read(a), read(b)) || a.vmid - b.vmid);
}

const cellHead = (id, ...content) => h('th', { key: id, scope: 'col', role: 'columnheader', class: `cell-${id}` }, content);

function tableHead() {
  return h('tr', { role: 'row' }, chosen && cellHead('pick', h('span', { class: 'sr-only' }, t('select-many'))), Object.entries(COLUMNS).map(([id, [text, read]]) => {
    if (!read) return cellHead(id, t(text));
    const isHere = order.by === id;
    const head = cellHead(id, h('button', { type: 'button', key: 'sort', onclick: () => {
      if (order.by === id) order.isDown = !order.isDown;
      else Object.assign(order, { by: id, isDown: FROM_THE_TOP.includes(id) });
      view.update();
    } }, t(text), h('span', { class: `sort${isHere ? ' here' : ''}` }, icon(isHere && !order.isDown ? 'chevron-up' : 'chevron-down'))));
    if (isHere) head.setAttribute('aria-sort', order.isDown ? 'descending' : 'ascending');
    return head;
  }), cellHead('actions', h('span', { class: 'sr-only' }, t('web-more'))));
}

const none = () => h('span', { class: 'quiet' }, '–');
const cell = (kind, ...content) => h('td', { class: `cell-${kind}`, role: 'cell' }, content);
/** A share as a bar, with `text` beside it. */
const gauge = (taken, text) => (taken === null ? none() : h('div', { class: 'gauge' }, meter(taken, taken > HIGH ? 'warn' : ''), h('span', { class: taken > HIGH ? 'warn-text' : null }, text)));

function pick(vmid, isChosen = !chosen.has(vmid)) {
  if (isChosen) chosen.add(vmid);
  else chosen.delete(vmid);
  view.update();
}

/** A click anywhere in a row opens it, or chooses it while someone is choosing. */
function press(event, one) {
  if (!chosen) {
    if (!event.target.closest('a, button')) go(['workload', one.vmid]);
  } else if (!event.target.closest('button, label')) {
    event.preventDefault();
    pick(one.vmid);
  }
}

const pickBox = (one) => cell('pick', h('label', { class: 'check' }, h('input', { type: 'checkbox', key: 'pick', value: String(one.vmid), 'aria-label': t('select-one', { name: one.name }), onchange: (event) => pick(one.vmid, event.target.checked) })));

/** `isMixed` says that the rows are of several projects, so that each one names its own. */
function tableRow(one, isMixed) {
  const [tone, text] = status(one);
  const [cpu, memory, used] = [cpuShare(one), memoryShare(one), usedBy(one)];
  const quick = () => [
    { label: t('web-details'), symbol: 'chevron-right', run: () => go(['workload', one.vmid]) },
    session.canOperate && isTemplate(one) && { label: t('clone'), symbol: 'copy', run: () => clone(one) },
    session.canOperate && isRunning(one) && { label: t('console'), symbol: 'terminal', run: () => go(['workload', one.vmid, 'console'], { connect: true }) },
    session.canOperate && isRunning(one) && { label: t('stop'), symbol: 'power', run: () => stop(one) },
    session.canOperate && !isTemplate(one) && canStart(one) && { label: t('start'), symbol: 'play', run: () => start(one) },
    session.canOperate && '-',
    ...furtherActions(one, editLabels),
  ];
  return h('tr', { key: `${one.vmid} ${one.status}`, class: `workload${chosen?.has(one.vmid) ? ' chosen' : ''}${lit === one.vmid ? ' lit' : ''}`, 'data-vmid': one.vmid, role: 'row', onclick: (event) => press(event, one) },
    chosen && pickBox(one),
    cell('name', h('div', { class: 'name-line' }, h('span', { class: 'only-phone' }, dot(tone)), icon(KIND_SYMBOLS[one.kind]), h('a', { href: address('workload', one.vmid) }, one.name), isMixed && h('span', { class: 'detail' }, one.project_id)),
      h('span', { class: 'detail only-phone' }, `${one.vmid}, ${KINDS[one.kind]}`)),
    cell('brief', cpu === null ? h('span', { class: tone === 'muted' ? 'quiet' : `${tone}-text` }, text) : [h('span', { class: cpu > HIGH ? 'warn-text' : null }, `${t('kpi-cpu')} ${percent(cpu)}`), h('span', { class: 'detail' }, tone === 'ok' ? mebibytes(used) : h('span', { class: `${tone}-text` }, text))]),
    cell('status', state([tone, text])),
    cell('number', one.vmid),
    cell('kind', KINDS[one.kind]),
    cell('tags', h('div', { class: 'tags' }, tagsOf(one).map((name) => h('span', { class: 'tag' }, name)))),
    cell('cpu', gauge(cpu, percent(cpu ?? 0))),
    cell('memory', gauge(memory, ofBytes((used ?? 0) * MIB, mib(one.memory) * MIB))),
    cell('address', addressesOf(one)[0] ?? none()),
    cell('actions', menu(`${t('web-more')}: ${one.name}`, quick)));
}

// Hosts

const conditionOf = (node) => (node.online === false ? ['err', 'node-offline'] : node.maintenance_mode ? ['warn', 'node-maintenance'] : node.standby ? ['muted', 'node-standby'] : ['ok', 'node-online']);

/**
 * The memory of a host as one bar. Each running workload has a part as wide as what it uses, then
 * comes what the host itself and everything else use, and the rest is free.
 */
function memoryMap(node, here) {
  const whole = node.memory_total_mib;
  if (!whole) return null;
  const parts = here.map((one) => [one, usedBy(one) ?? 0]).filter(([, used]) => used > 0);
  const known = sum(parts.map(([, used]) => used));
  const rest = Math.max(0, node.memory_used_mib - known);
  const free = Math.max(0, whole - Math.max(node.memory_used_mib, known));
  const wide = (part, used) => {
    part.style.flexBasis = `${share(used, whole).toFixed(2)}%`;
    return part;
  };
  const words = (name, used) => h('span', null, h('b', null, name), h('i', null, mebibytes(used)));
  return h('div', { class: `memory${parts.some(([one]) => one.vmid === lit) ? ' lit' : ''}`, role: 'group', 'aria-label': t('web-memory-of', { host: node.name }) },
    parts.map(([one, used]) => wide(h('a', { class: `block${lit === one.vmid ? ' lit' : ''}`, key: one.vmid, 'data-vmid': one.vmid, href: address('workload', one.vmid), title: `${one.name}: ${mebibytes(used)}` }, words(one.name, used)), used)),
    rest > 0 && wide(h('span', { class: 'block rest', key: 'rest', title: `${t(scope.project ? 'web-memory-others' : 'web-memory-system')}: ${mebibytes(rest)}` }, words(t(scope.project ? 'web-memory-others' : 'web-memory-system'), rest)), rest),
    h('span', { class: 'memory-free', key: 'free' }, h('span', null, t('web-memory-free', { size: mebibytes(free) }))));
}

/** A host and its workloads. `rows` are those that fit the filters, out of `here`. */
function hostPanel(name, node, here, rows, isMixed) {
  const isOnline = node && node.online !== false;
  const figure = (label, value, isHigh) => h('span', { class: 'host-fig' }, label, h('strong', { class: isHigh ? 'warn-text' : null }, value));
  const [tone, about] = node ? conditionOf(node) : ['muted', 'status-unknown'];
  const health = node?.smart_health_pct;
  return h('section', { class: 'host', key: name, 'aria-label': name },
    h('div', { class: 'host-head' }, h('h3', null, name), state([tone, t(about)]), h('span', { class: 'grow' }),
      isOnline && figure(t('web-processor'), percent(node.cpu_usage_pct), node.cpu_usage_pct > HIGH),
      isOnline && figure(t('memory'), ofBytes(node.memory_used_mib * MIB, node.memory_total_mib * MIB), share(node.memory_used_mib, node.memory_total_mib) > HIGH),
      isOnline && Number.isFinite(health) && health < 80 && figure(t('web-disk-health'), percent(health), true)),
    isOnline && memoryMap(node, here.filter(isRunning)),
    rows.length
      ? h('table', { class: 'table', key: 'table', role: 'table', 'aria-label': t('web-workloads-on', { host: name }) }, h('thead', { key: 'head', role: 'rowgroup' }, tableHead()), h('tbody', { key: 'body', role: 'rowgroup' }, rows.map((one) => tableRow(one, isMixed))))
      : h('p', { class: 'empty', key: 'empty' }, t('web-host-empty')));
}

function poolLines() {
  const pools = data.pools ?? [];
  if (!pools.length) return h('p', { class: 'empty' }, t(data.pools ? 'pools-empty' : 'loading'));
  return pools.map((pool) => {
    const days = pool.forecast?.full_in_days;
    const tone = !pool.online ? 'err' : takenOf(pool) > HIGH || days <= SOON ? 'warn' : '';
    return h('div', { class: 'pool-line', key: pool.name },
      h('div', null, h('strong', null, pool.name), h('span', { class: 'detail' }, pool.online && ofBytes(pool.total_bytes - pool.available_bytes, pool.total_bytes)), h('span', { class: tone ? `${tone}-text` : null }, pool.online ? percent(takenOf(pool)) : t('node-offline'))),
      pool.online && meter(takenOf(pool), tone),
      pool.online && days <= 2 * SOON && h('p', { class: days <= SOON ? 'warn-text' : 'quiet' }, t('forecast-full', { days: Math.max(1, Math.round(days)) })));
  });
}

/** The cluster as a whole: what it uses now, and how that went in the last hour. */
function clusterLines() {
  const hosts = nodes().filter((node) => node.online !== false);
  const cpu = hosts.length ? sum(hosts.map((node) => node.cpu_usage_pct)) / hosts.length : null;
  const [used, whole] = [sum(hosts.map((node) => node.memory_used_mib)), sum(hosts.map((node) => node.memory_total_mib))];
  const points = [...hour, ...byMinute(live)];
  const line = (field) => spark(points.map((point) => ({ at: point.at, value: point[field] })), field);
  const fact = (label, value, isHigh) => h('p', { class: 'fact-line' }, h('span', null, label), h('strong', { class: isHigh ? 'warn-text' : null }, value));
  const watts = data.energy?.watts;
  return [
    fact(t('web-processor'), cpu === null ? '–' : percent(cpu), cpu > HIGH), line('cpu'),
    fact(t('memory'), whole ? ofBytes(used * MIB, whole * MIB) : '–', share(used, whole) > HIGH), line('memory'),
    Number.isFinite(watts) && fact(t('power'), `${number(watts)} W`),
  ];
}

// Measurements

const RANGES = { '1h': 'hour', '1d': 'day' };

/** What all hosts have measured together. */
async function history(wanted) {
  const hosts = nodes().length ? nodes() : [{ name: undefined }];
  const answers = await Promise.all(hosts.map(({ name }) => get(['host', 'history'], { range: wanted, node: name }).catch(() => null)));
  const points = new Map();
  for (const answer of answers) {
    for (const point of answer?.points ?? []) {
      const known = points.get(point.at) ?? { at: point.at * 1000, cpu: 0, memory: 0, disk: 0, hosts: 0 };
      known.cpu += point.cpu_pct ?? 0;
      known.memory += point.memory_mib ?? 0;
      known.disk += (point.disk_read ?? 0) + (point.disk_written ?? 0);
      known.hosts += 1;
      points.set(point.at, known);
    }
  }
  return [...points.values()].sort((a, b) => a.at - b.at).map((known) => ({ ...known, cpu: known.cpu / known.hosts }));
}

async function loadPast() {
  const wanted = RANGES[range];
  if (!wanted) return;
  const mine = range;
  past = { range: mine, points: await history(wanted) };
  view.update();
}

async function loadHour() {
  const mine = nodes().length;
  hourOf = mine;
  const points = await history('hour');
  if (mine !== hourOf) return;
  // Hosts that did not answer for a minute would make the line fall. The live part follows on its own.
  const most = Math.max(...points.map((point) => point.hosts));
  hour = points.filter((point) => point.hosts === most && !(point.at >= Math.floor(live[0]?.at / MINUTE) * MINUTE));
  view.update();
}

function build() {
  const title = h('h1', { tabindex: '-1' }, t('web-tab-overview'));
  const about = h('p', { class: 'page-about' });
  const waits = h('section', { class: 'waiting', 'aria-label': t('web-waiting'), hidden: true });
  // On a phone the field at the top has no room.
  const search = h('input', { type: 'search', class: 'field only-phone', placeholder: t('web-search'), 'aria-label': t('web-search'), value: scope.search, oninput: () => {
    scope.search = search.value;
    changed();
  } });
  const kinds = [['', t('filter-all')], ...Object.entries(KINDS)].map(([kind, text]) => {
    const count = h('span', { class: 'count-of' });
    const one = h('button', { type: 'button', onclick: () => {
      filter.kind = kind;
      view.update();
    } }, text, count);
    return { kind, one, count };
  });
  const tags = h('div', { class: 'tag-picks', role: 'group', 'aria-label': t('tags'), hidden: true });
  let choiceSeen = null;
  const choose = button(t('select-many'), () => {
    chosen = chosen ? null : new Set();
    view.update();
  }, { symbol: 'list-checks' });
  const choice = h('div', { class: 'choice-bar', hidden: true });
  const hosts = h('div', { class: 'hosts' });
  const empty = h('div', { class: 'empty', hidden: true });
  const cluster = h('div');
  const pools = h('div');
  const ranges = segments(t('web-telemetry'), [['live', t('range-live')], ['1h', t('range-hour')], ['1d', t('range-day')]], () => range, (chosen) => {
    range = chosen;
    loadPast();
    view.update();
  });
  const cpu = chart({ label: t('chart-cpu'), show: (value) => percent(value), most: 100, tone: 'cpu' });
  const operations = chart({ label: t('web-chart-operations'), show: (value) => number(value), tone: 'disk' });
  const throughput = chart({ label: t('web-chart-disk'), show: (value) => `${bytes(value)}/s`, tone: 'disk' });
  const creation = session.canOperate && h('span', { class: 'only-wide' }, button(t('web-new-workload'), () => go(['create']), { kind: 'btn btn-main', symbol: 'plus' }));

  /** Shows one workload both in its row and in the memory of its host. */
  const light = (event) => {
    const vmid = Number(event.target.closest?.('[data-vmid]')?.dataset.vmid) || null;
    if (vmid === lit) return;
    lit = vmid;
    for (const one of hosts.querySelectorAll('[data-vmid]')) one.classList.toggle('lit', Number(one.dataset.vmid) === lit);
    for (const map of hosts.querySelectorAll('.memory')) map.classList.toggle('lit', Boolean(map.querySelector('.block.lit')));
  };
  hosts.addEventListener('pointerover', light);
  hosts.addEventListener('pointerleave', light);
  hosts.addEventListener('focusin', light);

  view = {
    element: h('div', { class: 'view overview' },
      h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, title, about), h('div', { class: 'actions' }, creation)),
      h('div', { class: 'cols' },
        h('div', { class: 'cols-main' },
          waits,
          h('section', { class: 'workloads', 'aria-label': t('workloads') },
            h('div', { class: 'tools' }, h('h2', null, t('workloads')), h('div', { class: 'segments', role: 'group', 'aria-label': t('web-kind') }, kinds.map(({ one }) => one)), tags, h('span', { class: 'grow' }), search, session.canOperate && choose),
            choice, hosts, empty),
          h('section', { class: 'card' }, heading(t('web-telemetry'), ranges), h('div', { class: 'charts' }, cpu.element, operations.element, throughput.element))),
        h('aside', { class: 'cols-side', 'aria-label': t('cluster') },
          h('section', { class: 'side-part' }, h('h2', null, t('cluster')), cluster),
          h('section', { class: 'side-part' }, h('h2', null, t('storage-pools')), pools)))),
    shown() {
      loadPast();
      hourOf = 0;
    },
    update() {
      if (hourOf !== nodes().length) loadHour();
      if (session.isAdmin) need('energy');
      need('networks', 'appUpdates', 'approvals');

      const own = inScope().filter((one) => !isTemplate(one));
      const waitingNow = waiting();
      const running = own.filter((one) => one.status === 'running').length;
      title.textContent = !data.workloads ? t('web-tab-overview') : !own.length ? t('workloads-empty') : t(waitingNow.length ? 'web-verdict-waiting' : 'web-verdict-calm', { running, waiting: waitingNow.length });
      sync(about, [
        data.cluster?.name ?? data.health?.cluster ?? location.hostname,
        nodes().length > 0 && t('web-hosts-count', { count: nodes().length }),
        link.state === 'connecting' && !data.workloads && t('console-connecting'),
        scope.project && `${t('project')}: ${scope.project}`,
      ].filter(Boolean).map((words) => h('span', { key: words }, words)));
      waits.hidden = !waitingNow.length;
      sync(waits, waitingNow.map(({ key, tone, symbol, title: name, detail, actions }) => h('div', { class: `wait ${tone}`, key },
        icon(symbol), h('div', { class: 'wait-text' }, h('strong', null, name), detail && h('span', null, detail)), h('div', { class: 'actions' }, actions))));

      for (const { kind, one, count } of kinds) {
        one.setAttribute('aria-pressed', String(filter.kind === kind));
        count.textContent = data.workloads ? inScope().filter((known) => !kind || known.kind === kind).length : '';
      }
      const known = knownTags();
      if (!known.includes(filter.tag)) filter.tag = '';
      tags.hidden = !known.length;
      sync(tags, icon('tag'), known.map((name) => h('button', { type: 'button', key: name, class: 'tag', 'aria-pressed': String(filter.tag === name), onclick: () => {
        filter.tag = filter.tag === name ? '' : name;
        view.update();
      } }, name)));
      if (search.value !== scope.search) search.value = scope.search;

      const fitting = sorted(inScope()).filter(matches);
      // What cannot be seen is not changed either.
      if (chosen) chosen = new Set(fitting.map((one) => one.vmid).filter((vmid) => chosen.has(vmid)));
      const isFiltered = Boolean(filter.kind || filter.tag || scope.search.trim());
      const isMixed = !scope.project && new Set((data.workloads ?? []).map((one) => one.project_id)).size > 1;
      const names = [...new Set([...nodes().map((node) => node.name), ...inScope().map((one) => one.node)])];
      // A filter leaves out the hosts on which nothing fits.
      const panels = names.map((name) => [name, fitting.filter((one) => one.node === name)]).filter(([, rows]) => rows.length || !isFiltered);
      hosts.hidden = !panels.length;
      empty.hidden = panels.length > 0;
      sync(hosts, panels.map(([name, rows]) => hostPanel(name, nodes().find((node) => node.name === name), inScope().filter((one) => one.node === name), rows, isMixed)));
      for (const box of hosts.querySelectorAll('.cell-pick input')) box.checked = chosen?.has(Number(box.value)) ?? false;
      choose.setAttribute('aria-pressed', String(chosen !== null));
      choice.hidden = !chosen || !fitting.length;
      if (chosen) {
        const isAll = chosen.size === fitting.length;
        const actions = manyActions(fitting.filter((one) => chosen.has(one.vmid)));
        // New buttons only when they would do something else, so that a click or the focus is not lost.
        const now = JSON.stringify([isAll, fitting.map((one) => one.vmid), actions.map(({ of }) => of.map((one) => [one.vmid, one.revision]))]);
        if (now !== choiceSeen) {
          choiceSeen = now;
          const all = h('input', { type: 'checkbox', onchange: () => {
            chosen = new Set(isAll ? [] : fitting.map((one) => one.vmid));
            view.update();
          } });
          fill(choice, h('label', { class: 'check' }, all, h('span', null, t('select-all'))), h('strong', { role: 'status' }, t('many-selected', { count: chosen.size })),
            h('div', { class: 'actions' }, actions.map(({ label, symbol, of, run }) => button(of.length && of.length < chosen.size ? `${label} (${of.length})` : label, run, { symbol, disabled: !of.length }))));
          all.checked = isAll;
          all.indeterminate = chosen.size > 0 && !isAll;
        }
      }
      if (!panels.length) {
        const clear = () => {
          Object.assign(filter, { kind: '', tag: '' });
          Object.assign(scope, { project: '', search: '' });
          changed();
        };
        sync(empty, h('p', null, data.workloads === undefined ? t('loading') : t(isFiltered || scope.project ? 'nothing-found' : 'workloads-empty')),
          isFiltered || scope.project ? button(t('web-clear-filters'), clear) : data.workloads && session.canOperate && button(t('web-new-workload'), () => go(['create']), { symbol: 'plus' }));
      }
      sync(cluster, clusterLines());
      sync(pools, poolLines());

      const points = range === 'live' ? live : past.range === range ? past.points : [];
      const note = range === 'live' ? t('web-measuring') : past.range === range ? t('history-empty') : t('loading');
      const pick = (field) => points.map((point) => ({ at: point.at, value: point[field] }));
      operations.element.hidden = range !== 'live';
      throughput.element.hidden = range === 'live';
      cpu.update(pick('cpu'), note);
      (range === 'live' ? operations : throughput).update(pick('disk'), note);
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'pools', 'networks', 'approvals'] };
