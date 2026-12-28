// The hosts, everything that runs on them, and what it has used lately.

import { address, go } from '../app.js';
import { get, session } from '../api.js';
import { button, dot, fill, h, heading, icon, iconButton, menu, meter, segments, state, sync } from '../dom.js';
import { KINDS, bytes, mebibytes, mib, number, percent, status } from '../format.js';
import { chart } from '../chart.js';
import { t } from '../i18n.js';
import { changed, data, inScope, link, live, need, nodes, scope, usage } from '../store.js';
import { addressesOf, canStart, clone, cpuShare, furtherActions, isRunning, isTemplate, memoryShare, start, stop } from '../workload.js';

const filter = { search: '', kind: '' };
const order = { by: 'vmid', isDown: false };
let range = 'live';
let past = {};
let view = null;

const share = (part, whole) => (whole ? (part / whole) * 100 : 0);
const sum = (values) => values.reduce((total, value) => total + value, 0);

// Hosts

/** Who uses the memory of a host, as one strip. The table of workloads says the same in numbers. */
function memoryStrip(node) {
  const own = (data.workloads ?? []).filter((one) => one.node === node.name && isRunning(one) && usage.has(one.vmid))
    .sort((a, b) => usage.get(b.vmid).memory_mib - usage.get(a.vmid).memory_mib);
  const part = (key, name, amount, kind, onclick) => {
    const element = h('span', { key, class: `strip-part ${kind}`, title: `${name}: ${mebibytes(amount)}`, onclick }, h('span', { class: 'strip-name' }, name));
    element.style.width = `${share(amount, node.memory_total_mib)}%`;
    return element;
  };
  const parts = own.map((one) => part(one.vmid, one.name, usage.get(one.vmid).memory_mib, one.status === 'isolated' ? 'isolated' : '', () => go(['workload', one.vmid])));
  const rest = node.memory_used_mib - sum(own.map((one) => usage.get(one.vmid).memory_mib));
  const said = own.map((one) => `${one.name} ${mebibytes(usage.get(one.vmid).memory_mib)}`).join(', ');
  return h('div', { class: 'strip', role: 'img', 'aria-label': `${t('memory')}: ${mebibytes(node.memory_used_mib)} / ${mebibytes(node.memory_total_mib)}. ${said}` },
    parts, rest > 0 && part('own', t('web-host-itself'), rest, 'own', null));
}

function hostRow(node) {
  const own = (data.workloads ?? []).filter((one) => one.node === node.name && !isTemplate(one));
  const isOnline = node.online !== false;
  const about = !isOnline ? ['err', 'node-offline'] : node.maintenance_mode ? ['warn', 'node-maintenance'] : node.standby ? ['muted', 'node-standby'] : ['ok', 'node-online'];
  const health = node.smart_health_pct;
  return h('li', { class: 'host card', key: node.name },
    h('div', { class: 'host-name' }, h('span', { class: 'map-symbol' }, icon('server')), h('div', { class: 'map-words' }, h('h3', null, node.name), h('span', { class: 'detail' }, t('web-running-of', { running: own.filter(isRunning).length, all: own.length }))), state([about[0], t(about[1])])),
    h('div', { class: 'host-memory' }, isOnline && [
      h('div', { class: 'host-label' }, h('span', null, t('memory')), h('span', null, `${mebibytes(node.memory_used_mib)} / ${mebibytes(node.memory_total_mib)}`)),
      memoryStrip(node)]),
    h('div', { class: 'host-value' }, isOnline && [h('div', { class: 'host-label' }, h('span', null, t('kpi-cpu')), h('span', null, percent(node.cpu_usage_pct))), meter(node.cpu_usage_pct, node.cpu_usage_pct > 85 ? 'warn' : '')]),
    h('div', { class: 'host-value' }, isOnline && Number.isFinite(health) && [h('div', { class: 'host-label' }, h('span', null, t('web-disk-health')), h('span', { class: health < 80 ? 'warn-text' : '' }, percent(health))), meter(health, health < 80 ? 'warn' : 'ok')]));
}

// The whole cluster in a few numbers

function summary() {
  const own = inScope().filter((one) => !isTemplate(one));
  const running = own.filter(isRunning).length;
  const others = new Map();
  for (const one of own) if (one.status !== 'running') others.set(status(one)[1], (others.get(status(one)[1]) ?? 0) + 1);
  const hosts = nodes().filter((node) => node.online !== false);
  const cpu = hosts.length ? sum(hosts.map((node) => node.cpu_usage_pct)) / hosts.length : null;
  const [used, whole] = [sum(hosts.map((node) => node.memory_used_mib)), sum(hosts.map((node) => node.memory_total_mib))];
  const pools = (data.pools ?? []).filter((pool) => pool.online);
  const [free, size] = [sum(pools.map((pool) => pool.available_bytes)), sum(pools.map((pool) => pool.total_bytes))];
  const cell = (symbol, label, value, most, taken, note, limit = 85) => h('li', { key: symbol }, h('span', { class: 'summary-label' }, icon(symbol), label),
    h('span', { class: 'summary-value' }, value ?? '–', most && h('small', null, ` / ${most}`)), Number.isFinite(taken) && meter(taken, taken > limit ? 'warn' : ''), h('span', { class: 'detail' }, note));
  const peak = live.reduce((most, point) => Math.max(most, point.cpu), 0);
  return [
    cell('boxes', t('workloads'), data.workloads && String(running), data.workloads && String(own.length), own.length ? share(running, own.length) : null, [...others].map(([name, count]) => `${name}: ${count}`).join(' · '), 100),
    cell('cpu', t('kpi-cpu'), cpu === null ? null : percent(cpu), null, cpu, live.length > 1 && `${t('chart-peak')} ${percent(peak)}`),
    cell('memory-stick', t('memory'), whole ? mebibytes(used) : null, whole && mebibytes(whole), whole ? share(used, whole) : null, whole > 0 && t('web-free', { size: mebibytes(whole - used) })),
    cell('hard-drive', t('web-storage'), size ? bytes(size - free) : null, size && bytes(size), size ? share(size - free, size) : null, size > 0 && t('web-free', { size: bytes(free) })),
  ];
}

// Workloads

const COLUMNS = {
  name: ['name', (one) => one.name],
  status: ['state', (one) => status(one)[1]],
  node: ['node', (one) => one.node],
  cpu: ['kpi-cpu', (one) => cpuShare(one) ?? -1],
  memory: ['memory', (one) => (isRunning(one) ? usage.get(one.vmid)?.memory_mib ?? -1 : -1)],
  address: ['address', (one) => addressesOf(one)[0] ?? ''],
};
/** What is only worth comparing from the top. */
const FROM_THE_TOP = ['cpu', 'memory'];

function matches(one) {
  const text = filter.search.toLowerCase();
  return (!filter.kind || one.kind === filter.kind)
    && [one.name, String(one.vmid), one.node, ...addressesOf(one)].some((part) => part.toLowerCase().includes(text));
}

function sorted(all) {
  const read = COLUMNS[order.by]?.[1] ?? ((one) => one.vmid);
  const compare = (a, b) => (typeof a === 'string' ? a.localeCompare(b, undefined, { numeric: true }) : a - b);
  return all.sort((a, b) => (order.isDown ? -1 : 1) * compare(read(a), read(b)) || a.vmid - b.vmid);
}

function tableHead() {
  return h('tr', { role: 'row' }, Object.entries(COLUMNS).map(([id, [label]]) => {
    const isHere = order.by === id;
    return h('th', { key: id, scope: 'col', role: 'columnheader', class: `cell-${id}`, 'aria-sort': isHere ? (order.isDown ? 'descending' : 'ascending') : null },
      h('button', { type: 'button', key: 'sort', onclick: () => {
        if (order.by === id) order.isDown = !order.isDown;
        else Object.assign(order, { by: id, isDown: FROM_THE_TOP.includes(id) });
        view.update();
      } }, t(label), h('span', { class: `sort${isHere ? ' here' : ''}` }, icon(isHere && !order.isDown ? 'chevron-up' : 'chevron-down'))));
  }), h('th', { class: 'cell-actions', scope: 'col', role: 'columnheader' }, h('span', { class: 'sr-only' }, t('web-more'))));
}

function tableRow(one) {
  const [tone, text] = status(one);
  const [cpu, memory] = [cpuShare(one), memoryShare(one)];
  const measured = (value, bar, words) => (value === null ? h('span', { class: 'quiet' }, '–') : h('span', { class: 'measure' }, meter(value, bar > 90 ? 'warn' : ''), h('span', null, words)));
  const used = usage.get(one.vmid)?.memory_mib;
  const amount = memory === null ? '' : `${mebibytes(used)} / ${mebibytes(mib(one.memory))}`;
  const quick = () => [
    { label: t('web-details'), symbol: 'chevron-right', run: () => go(['workload', one.vmid]) },
    session.canOperate && isTemplate(one) && { label: t('clone'), symbol: 'copy', run: () => clone(one) },
    session.canOperate && isRunning(one) && { label: t('console'), symbol: 'terminal', run: () => go(['workload', one.vmid, 'console'], { connect: true }) },
    session.canOperate && isRunning(one) && { label: t('stop'), symbol: 'power', run: () => stop(one) },
    session.canOperate && !isTemplate(one) && canStart(one) && { label: t('start'), symbol: 'play', run: () => start(one) },
    session.canOperate && '-',
    ...furtherActions(one),
  ];
  return h('tr', { key: `${one.vmid} ${one.status}`, role: 'row', onclick: (event) => !event.target.closest('a, button') && go(['workload', one.vmid]) },
    h('td', { class: 'cell-name', role: 'cell' }, h('a', { href: address('workload', one.vmid) }, h('span', { class: 'only-phone' }, dot(tone)), one.name), h('span', { class: 'detail' }, [one.vmid, KINDS[one.kind], one.project_id].join(' · '))),
    h('td', { class: 'cell-brief', role: 'cell' }, cpu === null ? h('span', { class: tone === 'muted' ? 'quiet' : `${tone}-text` }, text) : [h('span', null, `${t('kpi-cpu')} ${percent(cpu)}`), h('span', { class: 'detail' }, tone === 'ok' ? mebibytes(used) : h('span', { class: `${tone}-text` }, text))]),
    h('td', { class: 'cell-status', role: 'cell' }, state([tone, text])),
    h('td', { class: 'cell-node', role: 'cell' }, one.node),
    h('td', { class: 'cell-cpu', role: 'cell' }, measured(cpu, cpu, percent(cpu ?? 0))),
    h('td', { class: 'cell-memory', role: 'cell' }, measured(memory, memory, amount)),
    h('td', { class: 'cell-address', role: 'cell' }, h('span', { class: 'mono' }, addressesOf(one)[0] ?? '')),
    h('td', { class: 'cell-actions', role: 'cell' }, h('div', { class: 'actions' },
      session.canOperate && isRunning(one) && h('span', { class: 'only-wide' }, iconButton('terminal', `${t('console')}: ${one.name}`, () => go(['workload', one.vmid, 'console'], { connect: true }))),
      session.canOperate && !isTemplate(one) && canStart(one) && h('span', { class: 'only-wide' }, iconButton('play', `${t('start')}: ${one.name}`, () => start(one))),
      menu(`${t('web-more')}: ${one.name}`, quick))));
}

// Measurements

const RANGES = { '1h': 'hour', '1d': 'day' };

async function loadPast() {
  const wanted = RANGES[range];
  if (!wanted) return;
  const mine = range;
  const hosts = nodes().length ? nodes() : [{ name: undefined }];
  const answers = await Promise.all(hosts.map(({ name }) => get(['host', 'history'], { range: wanted, node: name }).catch(() => null)));
  const points = new Map();
  for (const answer of answers) {
    for (const point of answer?.points ?? []) {
      const known = points.get(point.at) ?? { at: point.at * 1000, cpu: 0, disk: 0, hosts: 0 };
      known.cpu += point.cpu_pct ?? 0;
      known.disk += (point.disk_read ?? 0) + (point.disk_written ?? 0);
      known.hosts += 1;
      points.set(point.at, known);
    }
  }
  past = { range: mine, points: [...points.values()].sort((a, b) => a.at - b.at).map((known) => ({ ...known, cpu: known.cpu / known.hosts })) };
  view.update();
}

function poolRow(pool) {
  const used = pool.total_bytes - pool.available_bytes;
  const taken = share(used, pool.total_bytes);
  return h('li', { class: 'pool', key: pool.name }, h('div', { class: 'host-label' }, h('strong', null, pool.name), pool.online ? h('span', null, `${bytes(used)} / ${bytes(pool.total_bytes)}`) : h('span', { class: 'err-text' }, t('node-offline'))),
    meter(pool.online ? taken : 0, taken > 85 ? 'warn' : ''));
}

function build() {
  const name = h('h1', { tabindex: '-1' });
  const about = h('p', { class: 'page-about' });
  const numbers = h('ul', { class: 'summary card', 'aria-label': t('web-tab-overview') });
  const hosts = h('ul', { class: 'hosts' });
  const search = h('input', { type: 'search', class: 'field', placeholder: t('web-search'), 'aria-label': t('web-search'), value: filter.search, oninput: () => {
    filter.search = search.value;
    view.update();
  } });
  const kinds = segments(t('web-kind'), [['', t('filter-all')], ...Object.entries(KINDS)], () => filter.kind, (kind) => {
    filter.kind = kind;
    view.update();
  });
  const head = h('thead', { role: 'rowgroup' });
  const body = h('tbody', { role: 'rowgroup' });
  const table = h('table', { class: 'table', role: 'table', 'aria-label': t('workloads') }, head, body);
  const empty = h('div', { class: 'empty', hidden: true });
  const ranges = segments(t('web-telemetry'), [['live', t('range-live')], ['1h', t('range-hour')], ['1d', t('range-day')]], () => range, (chosen) => {
    range = chosen;
    loadPast();
    view.update();
  });
  const cpu = chart({ label: t('chart-cpu'), show: (value) => percent(value), most: 100 });
  const operations = chart({ label: t('web-chart-operations'), show: (value) => number(value), tone: 'second' });
  const throughput = chart({ label: t('web-chart-disk'), show: (value) => `${bytes(value)}/s`, tone: 'second' });
  const pools = h('ul', { class: 'pools' });
  const creation = session.canOperate && h('span', { class: 'only-wide' }, button(t('web-new-workload'), () => go(['create']), { kind: 'btn btn-main', symbol: 'plus' }));

  view = {
    element: h('div', { class: 'view' },
      h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, name, about), h('div', { class: 'actions' }, creation)),
      numbers,
      h('section', null, h('h2', { class: 'sr-only' }, t('hosts')), hosts),
      h('section', { class: 'card table-card' }, h('div', { class: 'section-head' }, h('h2', null, t('workloads')), h('div', { class: 'filters' }, search, kinds)), table, empty),
      h('div', { class: 'columns wide-first' },
        h('section', { class: 'card' }, heading(t('web-telemetry'), ranges), h('div', { class: 'charts' }, cpu.element, operations.element, throughput.element)),
        h('section', { class: 'card' }, heading(t('storage-pools')), pools))),
    shown: loadPast,
    update() {
      if (session.isAdmin) need('energy');
      need('networks');
      const own = inScope();
      const watts = data.energy?.watts;
      name.textContent = data.cluster?.name ?? data.health?.cluster ?? location.hostname;
      about.textContent = [
        link.state === 'connecting' && !data.workloads ? t('console-connecting') : t('nodes-count', { count: nodes().length || 1 }),
        Number.isFinite(watts) && `${number(watts)} W`,
        scope.project && `${t('project')}: ${scope.project}`,
      ].filter(Boolean).join(' · ');
      sync(numbers, summary());
      sync(hosts, nodes().map(hostRow));

      const rows = sorted(own.filter(matches));
      table.hidden = !rows.length;
      empty.hidden = rows.length > 0;
      sync(head, tableHead());
      sync(body, rows.map(tableRow));
      if (!rows.length) {
        const isFiltered = Boolean(data.workloads?.length);
        const clear = () => {
          Object.assign(filter, { search: '', kind: '' });
          scope.project = '';
          search.value = '';
          kinds.querySelectorAll('button').forEach((one, at) => one.setAttribute('aria-pressed', String(at === 0)));
          changed();
        };
        sync(empty, h('p', null, data.workloads === undefined ? t('loading') : t(isFiltered ? 'nothing-found' : 'workloads-empty')),
          isFiltered ? button(t('web-clear-filters'), clear) : data.workloads && session.canOperate && button(t('web-new-workload'), () => go(['create']), { symbol: 'plus' }));
      }

      const points = range === 'live' ? live : past.range === range ? past.points : [];
      const note = range === 'live' ? t('web-measuring') : past.range === range ? t('history-empty') : t('loading');
      const pick = (field) => points.map((point) => ({ at: point.at, value: point[field] }));
      operations.element.hidden = range !== 'live';
      throughput.element.hidden = range === 'live';
      cpu.update(pick('cpu'), note);
      (range === 'live' ? operations : throughput).update(pick('disk'), note);
      if (data.pools?.length) sync(pools, data.pools.map(poolRow));
      else fill(pools, h('li', { class: 'empty' }, t(data.pools === undefined ? 'loading' : 'pools-empty')));
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'pools', 'networks'] };
