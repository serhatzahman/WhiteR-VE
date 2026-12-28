// The hosts, everything that runs on them, and what it has used lately.

import { address, go } from '../app.js';
import { get, session } from '../api.js';
import { amount, button, dot, fill, h, heading, icon, iconButton, menu, meter, options, segments, state, sync } from '../dom.js';
import { KINDS, SOON, bytes, mebibytes, number, percent, status } from '../format.js';
import { chart, spark } from '../chart.js';
import { t } from '../i18n.js';
import { editLabels, knownTags, manyActions, tagsOf } from '../many.js';
import { changed, data, inScope, link, live, need, nodes, scope, usage } from '../store.js';
import { addressesOf, canStart, clone, cpuShare, furtherActions, isRunning, isTemplate, memoryShare, start, stop } from '../workload.js';

const filter = { search: '', kind: '', tag: '' };
/** Numbers of the workloads that something will be done with, or `null` while nobody is choosing. */
let chosen = null;
const order = { by: 'vmid', isDown: false };
let range = 'live';
let past = {};
/** The hour before the page was opened, for the lines at the top. */
let hour = [];
/** How many hosts `hour` was asked for. After logging in, the page is shown before they are known. */
let hourOf = 0;
let view = null;

const share = (part, whole) => (whole ? (part / whole) * 100 : 0);
const sum = (values) => values.reduce((total, value) => total + value, 0);
const takenOf = (pool) => share(pool.total_bytes - pool.available_bytes, pool.total_bytes);
/** From here on, a share is shown as a warning. */
const HIGH = 85;
const MANY_PARTS = 24;
const MINUTE = 60 * 1000;

// The cluster in four figures

/** `picture` is at the bottom of the card: a line over time, or what the number consists of. */
/** Keeps each fact in one piece, so that a narrow card breaks its line only between two of them. */
const whole = (words) => (words ? `\u200B${words}`.replaceAll(' ', '\u00A0').replaceAll('\u00A0·\u00A0', '\u00A0· ') : null);
const figure = (name, value, words, picture, isHigh = false) => h('div', { class: 'figure', key: name }, h('dt', null, name), h('dd', null, h('strong', { class: isHigh ? 'warn-text' : null }, value), h('span', null, whole(words))), picture);

/** One part for each workload, or for each state if there are too many of them. */
function stateParts(own) {
  const order = ['ok', 'warn', 'err', 'muted'];
  const tones = own.map((one) => status(one)[0]).sort((a, b) => order.indexOf(a) - order.indexOf(b));
  const parts = tones.length > MANY_PARTS ? order.map((tone) => [tone, tones.filter((one) => one === tone).length]).filter(([, count]) => count) : tones.map((tone) => [tone, 1]);
  return h('div', { class: 'parts', 'aria-hidden': 'true' }, parts.map(([tone, count]) => {
    const part = h('span', { class: `part ${tone}` });
    part.style.flexGrow = count;
    return part;
  }));
}

/** As wide as the pools are large, each filled as far as it is in use. */
function poolParts(pools) {
  return h('div', { class: 'parts', 'aria-hidden': 'true' }, pools.map((pool) => {
    const part = meter(takenOf(pool), takenOf(pool) > HIGH ? 'warn' : '');
    part.style.flexGrow = pool.total_bytes / 1e9;
    return part;
  }));
}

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

function figures() {
  const own = inScope().filter((one) => !isTemplate(one));
  const running = own.filter((one) => one.status === 'running').length;
  const others = new Map();
  for (const one of own) if (one.status !== 'running') others.set(status(one)[1], (others.get(status(one)[1]) ?? 0) + 1);
  const hosts = nodes().filter((node) => node.online !== false);
  const cpu = hosts.length ? sum(hosts.map((node) => node.cpu_usage_pct)) / hosts.length : null;
  const [used, whole] = [sum(hosts.map((node) => node.memory_used_mib)), sum(hosts.map((node) => node.memory_total_mib))];
  const pools = (data.pools ?? []).filter((pool) => pool.online);
  const [free, size] = [sum(pools.map((pool) => pool.available_bytes)), sum(pools.map((pool) => pool.total_bytes))];
  const points = [...hour, ...byMinute(live)];
  const line = (field, tone) => spark(points.map((point) => ({ at: point.at, value: point[field] })), tone);
  return [
    figure(t('web-running'), data.workloads ? number(running) : '–', data.workloads && [`/ ${own.length}`, ...[...others].map(([name, count]) => `${name}: ${count}`)].join(' · '), stateParts(own)),
    figure(t('web-processor'), cpu === null ? '–' : percent(cpu), t('nodes-count', { count: nodes().length || 1 }), line('cpu', 'cpu'), cpu > HIGH),
    figure(t('memory'), whole ? percent(share(used, whole)) : '–', whole > 0 && `${mebibytes(used)} / ${mebibytes(whole)}`, line('memory', 'memory'), share(used, whole) > HIGH),
    figure(t('web-storage'), size ? percent(share(size - free, size)) : '–', size > 0 && `${bytes(size - free)} / ${bytes(size)}`, poolParts(pools), share(size - free, size) > HIGH),
  ];
}

// Workloads

const COLUMNS = {
  name: ['name', (one) => one.name],
  status: ['state', (one) => status(one)[1]],
  node: ['node', (one) => one.node],
  cpu: ['web-processor', (one) => cpuShare(one) ?? -1],
  memory: ['memory', (one) => usedBy(one) ?? -1],
  address: ['address', (one) => addressesOf(one)[0] ?? ''],
};
/** What is only worth comparing from the top. */
const FROM_THE_TOP = ['cpu', 'memory'];

/** Memory in use, or null while nothing is measured. */
const usedBy = (one) => (isRunning(one) ? usage.get(one.vmid)?.memory_mib ?? null : null);

function matches(one) {
  const text = filter.search.toLowerCase();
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
  return h('tr', { role: 'row' }, chosen && cellHead('pick', h('span', { class: 'sr-only' }, t('select-many'))), Object.entries(COLUMNS).map(([id, [text]]) => {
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

function tableRow(one) {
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
  return h('tr', { key: `${one.vmid} ${one.status}`, class: `workload${chosen?.has(one.vmid) ? ' chosen' : ''}`, role: 'row', onclick: (event) => press(event, one) },
    chosen && pickBox(one),
    cell('name', h('div', { class: 'name-line' }, h('a', { href: address('workload', one.vmid) }, h('span', { class: 'only-phone' }, dot(tone)), one.name), tagsOf(one).map((name) => h('span', { class: 'tag' }, name))), h('span', { class: 'detail' }, [one.vmid, KINDS[one.kind], one.project_id].join(' · '))),
    cell('brief', cpu === null ? h('span', { class: tone === 'muted' ? 'quiet' : `${tone}-text` }, text) : [h('span', { class: cpu > HIGH ? 'warn-text' : null }, `${t('kpi-cpu')} ${percent(cpu)}`), h('span', { class: 'detail' }, tone === 'ok' ? mebibytes(used) : h('span', { class: `${tone}-text` }, text))]),
    cell('status', state([tone, text])),
    cell('node', one.node),
    cell('cpu', gauge(cpu, percent(cpu ?? 0))),
    cell('memory', gauge(memory, mebibytes(used ?? 0))),
    cell('address', addressesOf(one)[0] ?? none()),
    cell('actions', h('div', { class: 'actions' },
      session.canOperate && isRunning(one) && h('span', { class: 'only-wide' }, iconButton('terminal', `${t('console')}: ${one.name}`, () => go(['workload', one.vmid, 'console'], { connect: true }))),
      session.canOperate && !isTemplate(one) && canStart(one) && h('span', { class: 'only-wide' }, iconButton('play', `${t('start')}: ${one.name}`, () => start(one))),
      menu(`${t('web-more')}: ${one.name}`, quick))));
}

// Hosts and storage pools

function hostHead() {
  return h('tr', { role: 'row' }, [['name', 'name'], ['status', 'state'], ['plain', 'workloads'], ['cpu', 'web-processor'], ['memory', 'memory'], ['health', 'web-disk-health']].map(([kind, text]) => cellHead(kind, t(text))));
}

function hostRow(node) {
  const isOnline = node.online !== false;
  const about = !isOnline ? ['err', 'node-offline'] : node.maintenance_mode ? ['warn', 'node-maintenance'] : node.standby ? ['muted', 'node-standby'] : ['ok', 'node-online'];
  const counted = inScope().filter((one) => one.node === node.name && !isTemplate(one));
  const health = node.smart_health_pct;
  const taken = isOnline ? share(node.memory_used_mib, node.memory_total_mib) : null;
  return h('tr', { key: node.name, role: 'row' },
    h('th', { class: 'cell-name', scope: 'row', role: 'rowheader' }, h('span', { class: 'only-phone' }, dot(about[0])), node.name),
    cell('brief', isOnline ? [h('span', null, `${t('kpi-cpu')} ${percent(node.cpu_usage_pct)}`), h('span', { class: 'detail' }, `${t('memory')} ${percent(taken)}`)] : h('span', { class: 'err-text' }, t(about[1]))),
    cell('status', state([about[0], t(about[1])])),
    cell('plain', t('web-running-of', { running: counted.filter(isRunning).length, all: counted.length })),
    cell('cpu', gauge(isOnline ? node.cpu_usage_pct : null, percent(node.cpu_usage_pct))),
    cell('memory', gauge(taken, percent(taken ?? 0))),
    cell('health', isOnline && Number.isFinite(health) ? h('span', { class: health < 80 ? 'warn-text' : null }, percent(health)) : none()));
}

function poolLines() {
  const pools = data.pools ?? [];
  if (!pools.length) return h('p', { class: 'empty' }, t(data.pools ? 'pools-empty' : 'loading'));
  return h('dl', { class: 'pools' }, pools.map((pool) => (pool.online
    ? amount(pool.name, [`${bytes(pool.total_bytes - pool.available_bytes)} / ${bytes(pool.total_bytes)}`, pool.forecast?.full_in_days <= 2 * SOON && t('forecast-full-short', { days: Math.max(1, pool.forecast.full_in_days) })].filter(Boolean).join(' · '), takenOf(pool), { tone: takenOf(pool) > HIGH || pool.forecast?.full_in_days <= SOON ? 'warn' : '' })
    : amount(pool.name, null, null, { tone: 'err', text: t('node-offline') }))));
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
  const about = h('p', { class: 'page-about' });
  const summary = h('dl', { class: 'figures' });
  const search = h('input', { type: 'search', class: 'field', placeholder: t('web-search'), 'aria-label': t('web-search'), value: filter.search, oninput: () => {
    filter.search = search.value;
    view.update();
  } });
  const kinds = segments(t('web-kind'), [['', t('filter-all')], ...Object.entries(KINDS)], () => filter.kind, (kind) => {
    filter.kind = kind;
    view.update();
  });
  const tags = h('select', { class: 'select', 'aria-label': t('tags'), onchange: () => {
    filter.tag = tags.value;
    view.update();
  } });
  let tagsSeen = null;
  let choiceSeen = null;
  const choose = button(t('select-many'), () => {
    chosen = chosen ? null : new Set();
    view.update();
  }, { symbol: 'list-checks' });
  const choice = h('div', { class: 'choice-bar', hidden: true });
  const table = h('table', { class: 'table', role: 'table', 'aria-label': t('workloads') });
  const hosts = h('table', { class: 'table hosts', role: 'table', 'aria-label': t('hosts') });
  const pools = h('div');
  const empty = h('div', { class: 'empty', hidden: true });
  const ranges = segments(t('web-telemetry'), [['live', t('range-live')], ['1h', t('range-hour')], ['1d', t('range-day')]], () => range, (chosen) => {
    range = chosen;
    loadPast();
    view.update();
  });
  const cpu = chart({ label: t('chart-cpu'), show: (value) => percent(value), most: 100, tone: 'cpu' });
  const operations = chart({ label: t('web-chart-operations'), show: (value) => number(value), tone: 'disk' });
  const throughput = chart({ label: t('web-chart-disk'), show: (value) => `${bytes(value)}/s`, tone: 'disk' });
  const creation = session.canOperate && h('span', { class: 'only-wide' }, button(t('web-new-workload'), () => go(['create']), { kind: 'btn btn-main', symbol: 'plus' }));

  view = {
    element: h('div', { class: 'view tight' },
      h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, h('h1', { tabindex: '-1' }, t('web-tab-overview')), about), h('div', { class: 'filters' }, search, creation)),
      summary,
      h('section', { class: 'card sheet-of' }, h('div', { class: 'section-head' }, h('h2', null, t('workloads')), h('div', { class: 'filters' }, tags, kinds, session.canOperate && choose)), choice, table, empty),
      h('div', { class: 'columns wide-first' },
        h('section', { class: 'card sheet-of' }, heading(t('hosts')), hosts),
        h('section', { class: 'card' }, h('h2', null, t('storage-pools')), pools)),
      h('section', { class: 'card' }, heading(t('web-telemetry'), ranges), h('div', { class: 'charts' }, cpu.element, operations.element, throughput.element))),
    shown() {
      loadPast();
      hourOf = 0;
    },
    update() {
      if (hourOf !== nodes().length) loadHour();
      if (session.isAdmin) need('energy');
      need('networks');
      const watts = data.energy?.watts;
      about.textContent = [
        data.cluster?.name ?? data.health?.cluster ?? location.hostname,
        link.state === 'connecting' && !data.workloads && t('console-connecting'),
        Number.isFinite(watts) && `${number(watts)} W`,
        scope.project && `${t('project')}: ${scope.project}`,
      ].filter(Boolean).join(' · ');
      sync(summary, figures());

      const known = knownTags();
      if (!known.includes(filter.tag)) filter.tag = '';
      if (tagsSeen !== known.join()) {
        tagsSeen = known.join();
        fill(tags, options([['', t('tags-all')], ...known.map((name) => [name, name])], filter.tag));
      }
      tags.value = filter.tag;
      tags.hidden = !known.length;

      const fitting = sorted(inScope()).filter(matches);
      // What cannot be seen is not changed either.
      if (chosen) chosen = new Set(fitting.map((one) => one.vmid).filter((vmid) => chosen.has(vmid)));
      const rows = fitting.map(tableRow);
      table.hidden = !rows.length;
      empty.hidden = rows.length > 0;
      sync(table, h('thead', { key: 'head', role: 'rowgroup' }, tableHead()), h('tbody', { key: 'body', role: 'rowgroup' }, rows));
      for (const box of table.querySelectorAll('.cell-pick input')) box.checked = chosen?.has(Number(box.value)) ?? false;
      choose.setAttribute('aria-pressed', String(chosen !== null));
      choice.hidden = !chosen || !rows.length;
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
      sync(hosts, h('thead', { key: 'head', role: 'rowgroup' }, hostHead()), h('tbody', { key: 'body', role: 'rowgroup' }, nodes().map(hostRow)));
      sync(pools, poolLines());
      if (!rows.length) {
        const isFiltered = Boolean(data.workloads?.length);
        const clear = () => {
          Object.assign(filter, { search: '', kind: '', tag: '' });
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
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'pools', 'networks'] };
