// How the cluster is doing: what it uses, what waits for someone, every host, and every workload.

import { address, go } from '../app.js';
import { call, get, guardOf, session } from '../api.js';
import { bars, chart, columns, spark } from '../chart.js';
import { button, fill, h, icon, menu, meter, options, rowOf, segments, square, state, sync, tile, tileNote } from '../dom.js';
import { KINDS, KIND_SYMBOLS, SOON, clock, kindOf, mebibytes, mib, number, ofBytes, percent, status, time, weekday } from '../format.js';
import { t } from '../i18n.js';
import { editLabels, knownTags, manyActions, tagsOf } from '../many.js';
import { changed, data, inScope, link, liveOf, need, nodes, scope, usage } from '../store.js';
import { waiting } from '../waiting.js';
import { askGuarded, operate } from '../work.js';
import { addressesOf, canStart, clone, cpuShare, furtherActions, isRunning, isTemplate, memoryShare, start, stop } from '../workload.js';

/** The search is the field at the top of every page. */
const filter = { kind: '', tag: '', state: '' };
/** Numbers of the workloads that something will be done with, or `null` while nobody is choosing. */
let chosen = null;
const order = { by: 'number', isDown: false };
let view = null;

/** What every host has measured in the last day, by its name. */
let day = { of: null, at: 0, hosts: new Map() };
/** The last hour of each workload by its number, for the line in its row. */
const hours = new Map();
const hoursAsked = new Set();
let isAsking = false;
/** What the repositories hold, for the nights at the top. `of` names them. */
let kept = { of: null, backups: null };

const share = (part, whole) => (whole ? (part / whole) * 100 : 0);
const sum = (values) => values.reduce((total, value) => total + value, 0);
const takenOf = (pool) => share(pool.total_bytes - pool.available_bytes, pool.total_bytes);
/** From here on, a share is shown as a warning. */
const HIGH = 85;
const MINUTE = 60 * 1000;
const MIB = 1024 * 1024;
const DAY = 24 * 3600 * 1000;
const NIGHTS = 8;
/** Not more than these are asked for their last hour, and not more than a few at once. */
const MOST_LINES = 60;

// What was measured

async function loadDay() {
  const names = nodes().map((node) => node.name);
  const mine = { of: names.join(), at: Date.now(), hosts: day.of === names.join() ? day.hosts : new Map() };
  day = mine;
  await Promise.all(names.map(async (name) => {
    const answer = await get(['host', 'history'], { range: 'day', node: name }).catch(() => null);
    mine.hosts.set(name, (answer?.points ?? []).map((point) => ({ at: point.at * 1000, cpu: point.cpu_pct, memory: point.memory_mib })));
  }));
  if (mine === day) view?.update();
}

/** The hosts together. A time that not every host has measured would make the line fall. */
function clusterDay() {
  const points = new Map();
  for (const known of day.hosts.values()) {
    for (const point of known) {
      const all = points.get(point.at) ?? { at: point.at, cpu: 0, memory: 0, hosts: 0 };
      all.cpu += point.cpu ?? 0;
      all.memory += point.memory ?? 0;
      all.hosts += 1;
      points.set(point.at, all);
    }
  }
  const most = Math.max(0, ...[...points.values()].map((point) => point.hosts));
  return [...points.values()].filter((point) => point.hosts === most).sort((a, b) => a.at - b.at).map((point) => ({ ...point, cpu: point.cpu / point.hosts }));
}

async function loadHours() {
  const wanted = inScope().filter((one) => isRunning(one) && !hoursAsked.has(one.vmid)).slice(0, MOST_LINES - hoursAsked.size);
  if (isAsking || !wanted.length) return;
  isAsking = true;
  for (const one of wanted) hoursAsked.add(one.vmid);
  const work = async () => {
    for (let one = wanted.shift(); one; one = wanted.shift()) {
      const answer = await get(['workloads', one.vmid, 'history'], { range: 'hour' }).catch(() => null);
      hours.set(one.vmid, (answer?.points ?? []).map((point) => ({ at: point.at * 1000, value: point.cpu_pct })));
    }
  };
  await Promise.all([work(), work(), work(), work()]);
  isAsking = false;
  view?.update();
}

/** The last hour of a workload as shares of what it has been given, with what came in since. */
function hourOf(one) {
  const past = hours.get(one.vmid) ?? [];
  const since = past.length ? past[past.length - 1].at + MINUTE : 0;
  const minutes = new Map();
  for (const point of liveOf.get(one.vmid) ?? []) if (point.at >= since) minutes.set(Math.floor(point.at / MINUTE), point.cpu);
  return [...past, ...[...minutes].map(([at, value]) => ({ at: at * MINUTE, value }))].map((point) => ({ at: point.at, value: Math.min(100, point.value / one.vcpus) }));
}

async function loadKept() {
  const names = (data.repositories ?? []).map((one) => one.name).slice(0, 4);
  const mine = { of: names.join(), backups: kept.of === names.join() ? kept.backups : null };
  kept = mine;
  const answers = await Promise.all(names.map((name) => get(['backup', 'repositories', name, 'backups']).catch(() => [])));
  mine.backups = answers.flat();
  if (mine === kept) view?.update();
}

// The figures at the top

function poolTile() {
  const pools = (data.pools ?? []).filter((pool) => pool.online);
  if (!data.pools?.length) return null;
  const [used, whole] = [sum(pools.map((pool) => pool.total_bytes - pool.available_bytes)), sum(pools.map((pool) => pool.total_bytes))];
  const lost = data.pools.filter((pool) => !pool.online);
  return tile(t('storage'), t('web-pools-count', { count: data.pools.length }), whole ? ofBytes(used, whole) : '–',
    bars(t('storage-pools'), [
      ...pools.map((pool) => {
        const days = pool.forecast?.full_in_days;
        const isTight = takenOf(pool) > HIGH || (Number.isFinite(days) && days <= SOON);
        const about = [ofBytes(pool.total_bytes - pool.available_bytes, pool.total_bytes), Number.isFinite(days) && days <= 2 * SOON && t('forecast-full-short', { days: Math.max(1, Math.round(days)) })].filter(Boolean).join(', ');
        return { name: pool.name, href: address('storage'), share: takenOf(pool), value: percent(takenOf(pool)), note: about, tone: isTight ? 'warn' : '' };
      }),
      ...lost.map((pool) => ({ name: pool.name, href: address('storage'), share: 0, value: '', note: t('node-offline'), tone: 'warn' })),
    ]));
}

/** How many backups were made in each of the last nights. */
function backupTile() {
  // Without the right to see them, there is nothing to say.
  if (!data.repositories) return null;
  const label = t('web-backups');
  if (!data.repositories.length) return tile(label, '', t('web-backups-none'), tileNote(t('web-backups-none-about'), 'warn'), h('a', { class: 'btn', href: address('backup') }, t('web-tab-backup')));
  if (!kept.backups) return tile(label, '', '–', tileNote(t('loading')));
  const taken = kept.backups.filter((one) => !scope.project || one.project_id === scope.project).flatMap((one) => one.points.map((point) => Date.parse(point.taken_utc))).filter(Number.isFinite);
  if (!taken.length) return tile(label, '', t('web-backups-none'), tileNote(t('web-backups-none-about'), 'warn'));
  const today = new Date().setHours(0, 0, 0, 0);
  const days = Array.from({ length: NIGHTS }, (_, at) => today - (NIGHTS - 1 - at) * DAY);
  const latest = Math.max(...taken);
  const when = latest >= today ? t('web-today-at', { time: clock(latest) }) : latest >= today - DAY ? t('web-yesterday-at', { time: clock(latest) }) : t('web-days-ago', { days: Math.round((today - new Date(latest).setHours(0, 0, 0, 0)) / DAY) });
  return tile(label, t('web-backups-nightly'), when, columns(t('web-backups-nightly'), days.map((from, at) => {
    const count = taken.filter((one) => one >= from && one < from + DAY).length;
    return { name: at === NIGHTS - 1 ? t('web-today') : weekday(from), value: count, words: count ? t('web-points', { count }) : t('web-backups-missed'), isShown: at === NIGHTS - 1 || count !== taken.filter((one) => one >= from - DAY && one < from).length };
  })));
}

/** How well the hosts are set up and kept, which leads to what can be done about it. */
function checkupLink() {
  const hosts = (data.checkups ?? []).filter((host) => host.findings);
  if (!hosts.length) return null;
  const score = Math.min(...hosts.map((host) => host.score));
  return h('a', { key: 'checkup', href: address('settings', 'checkup') }, t('checkup-short', { score }));
}

/** A workload that was deleted and is kept for some days, in case that was a mistake. */
function binRow(one) {
  const label = `${one.name} (${KINDS[one.kind]} ${one.vmid})`;
  const topics = ['deleted', 'workloads', 'pools'];
  const restore = () => operate(t('bin-restore-of', { name: one.name }), () => call('POST', ['workloads', one.vmid, 'restore-deleted']), { topics });
  const forGood = () => askGuarded({
    label: t('job-delete', { name: one.name }),
    note: t('bin-remove-note'),
    submit: t('delete'),
    guard: guardOf({ id: one.workload, project_id: one.project_id }, 'delete'),
    method: 'DELETE',
    path: ['workloads', one.vmid],
    topics,
  });
  const element = rowOf(KIND_SYMBOLS[one.kind], label, t('bin-about', { by: one.deleted_by, deleted: time(one.deleted_utc), purge: time(one.purge_utc) }),
    session.canOperate && button(t('bin-restore'), restore, { symbol: 'archive-restore' }),
    session.canOperate && button(t('bin-remove'), forGood, { kind: 'btn btn-ghost' }));
  element.key = String(one.vmid);
  return element;
}

// Workloads

/** Memory in use, or null while nothing is measured. */
const usedBy = (one) => (isRunning(one) ? usage.get(one.vmid)?.memory_mib ?? null : null);

/** Columns of the table: the key of its name, and what it is sorted by. */
const COLUMNS = {
  name: ['name', (one) => one.name],
  node: ['node', (one) => one.node],
  status: ['state', (one) => status(one)[1]],
  cpu: ['web-cpu-hour', (one) => cpuShare(one) ?? -1],
  memory: ['memory', (one) => usedBy(one) ?? -1],
  address: ['address', (one) => addressesOf(one)[0] ?? ''],
};
/** What is only worth comparing from the top. */
const FROM_THE_TOP = ['cpu', 'memory'];

function matches(one) {
  const text = scope.search.trim().toLowerCase();
  return (!filter.kind || one.kind === filter.kind)
    && (!filter.tag || tagsOf(one).includes(filter.tag))
    && (!filter.state || (filter.state === 'running') === isRunning(one))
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
    const isHere = order.by === id;
    const head = cellHead(id, h('button', { type: 'button', key: 'sort', onclick: () => {
      if (order.by === id) {
        // The third click puts them back in the order of their numbers.
        if (order.isDown !== FROM_THE_TOP.includes(id)) Object.assign(order, { by: 'number', isDown: false });
        else order.isDown = !order.isDown;
      } else Object.assign(order, { by: id, isDown: FROM_THE_TOP.includes(id) });
      view.update();
    } }, t(text), read && h('span', { class: `sort${isHere ? ' here' : ''}` }, icon(isHere && !order.isDown ? 'chevron-up' : 'chevron-down'))));
    if (isHere) head.setAttribute('aria-sort', order.isDown ? 'descending' : 'ascending');
    return head;
  }), cellHead('actions', h('span', { class: 'sr-only' }, t('web-more'))));
}

const none = () => h('span', { class: 'quiet' }, '–');
const cell = (kind, ...content) => h('td', { class: `cell-${kind}`, role: 'cell' }, content);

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
  const hasUpdate = (data.appUpdates ?? []).some((known) => known.vmid === one.vmid && known.images?.length);
  const quick = () => [
    { label: t('web-details'), symbol: 'chevron-right', run: () => go(['workload', one.vmid]) },
    session.canOperate && isTemplate(one) && { label: t('clone'), symbol: 'copy', run: () => clone(one) },
    session.canOperate && isRunning(one) && { label: t('console'), symbol: 'terminal', run: () => go(['workload', one.vmid, 'console'], { connect: true }) },
    session.canOperate && isRunning(one) && { label: t('stop'), symbol: 'power', run: () => stop(one) },
    session.canOperate && !isTemplate(one) && canStart(one) && { label: t('start'), symbol: 'play', run: () => start(one) },
    session.canOperate && '-',
    ...furtherActions(one, editLabels),
  ];
  const canBegin = session.canOperate && !isTemplate(one) && canStart(one);
  const main = canBegin
    ? button(t('start'), () => start(one))
    : h('a', { class: 'btn', key: 'open', href: address('workload', one.vmid), 'aria-label': `${t('web-open')}: ${one.name}` }, t('web-open'));
  return h('tr', { key: `${one.vmid} ${one.status}`, class: `workload${chosen?.has(one.vmid) ? ' chosen' : ''}`, 'data-vmid': one.vmid, role: 'row', onclick: (event) => press(event, one) },
    chosen && pickBox(one),
    cell('name', h('div', { class: 'name-cell' }, square(KIND_SYMBOLS[one.kind]), h('div', { class: 'name-words' },
      h('span', { class: 'name-line' }, h('a', { href: address('workload', one.vmid) }, one.name), hasUpdate && h('span', { title: t('wait-update-about') }, icon('circle-arrow-up'))),
      h('span', { class: 'detail' }, [kindOf(one), isMixed && one.project_id, ...tagsOf(one)].filter(Boolean).join(', '))))),
    cell('brief', cpu === null ? h('span', { class: tone === 'muted' ? 'quiet' : `${tone}-text` }, text) : [h('span', { class: cpu > HIGH ? 'warn-text' : null }, `${t('kpi-cpu')} ${percent(cpu)}`), h('span', { class: 'detail' }, tone === 'ok' ? mebibytes(used) : h('span', { class: `${tone}-text` }, text))]),
    cell('node', one.node),
    cell('status', state([tone, text])),
    cell('cpu', cpu === null ? none() : h('div', { class: 'gauge' }, spark(hourOf(one), { most: 100 }), h('span', { class: cpu > HIGH ? 'warn-text' : null }, percent(cpu)))),
    cell('memory', memory === null ? none() : h('div', { class: 'gauge' }, meter(memory, memory > HIGH ? 'warn' : ''), h('span', { class: memory > HIGH ? 'warn-text' : null }, ofBytes((used ?? 0) * MIB, mib(one.memory) * MIB)))),
    cell('address', addressesOf(one)[0] ?? none()),
    cell('actions', h('div', { class: 'actions' }, main, menu(`${t('web-more')}: ${one.name}`, quick))));
}

// Hosts

const conditionOf = (node) => (node.online === false ? ['err', 'node-offline'] : node.maintenance_mode ? ['warn', 'node-maintenance'] : node.standby ? ['muted', 'node-standby'] : node.witness ? ['ok', 'node-witness'] : ['ok', 'node-online']);

function hostCard(node, here) {
  const isOnline = node.online !== false;
  const past = day.hosts.get(node.name) ?? [];
  const line = (field, most, label) => spark(past.map((point) => ({ at: point.at, value: point[field] })), { most, label });
  const memory = share(node.memory_used_mib, node.memory_total_mib);
  const measure = (label, taken, words, trend) => h('div', { class: 'measure' }, h('span', null, label), meter(taken, taken > HIGH ? 'warn' : ''), h('strong', { class: taken > HIGH ? 'warn-text' : null }, words), trend);
  const own = here.filter((one) => !isTemplate(one));
  const health = node.smart_health_pct;
  const foot = [
    t('web-running-of', { running: own.filter(isRunning).length, all: own.length }),
    Number.isFinite(health) && `${t('web-disk-health')} ${percent(health)}`,
  ].filter(Boolean).join(', ');
  return h('section', { class: 'host', key: node.name, 'aria-label': node.name },
    h('div', { class: 'host-head' }, h('h3', null, node.name), state([conditionOf(node)[0], t(conditionOf(node)[1])]), h('span', { class: 'count-of' }, t('web-workloads-count', { count: own.length }))),
    isOnline && measure(t('web-processor'), node.cpu_usage_pct, percent(node.cpu_usage_pct), line('cpu', 100, t('web-day-of', { name: t('web-processor') }))),
    isOnline && measure(t('memory'), memory, ofBytes(node.memory_used_mib * MIB, node.memory_total_mib * MIB), line('memory', node.memory_total_mib, t('web-day-of', { name: t('memory') }))),
    h('p', { class: `host-foot${Number.isFinite(health) && health < 80 ? ' warn-text' : ''}` }, foot));
}

function build() {
  const title = h('h1', { tabindex: '-1' }, t('web-tab-overview'));
  const about = h('p', { class: 'page-about' });
  const cpu = chart({ label: t('web-processor'), about: t('web-last-day'), show: (value) => percent(value), most: 100, isTile: true });
  const wholeMemory = () => sum(nodes().filter((node) => node.online !== false && !node.witness).map((node) => node.memory_total_mib));
  const memory = chart({ label: t('memory'), about: t('web-last-day'), show: (value) => ofBytes(value * MIB, wholeMemory() * MIB), most: () => wholeMemory() || undefined, isTile: true });
  // What is built again when it changes, beside the two charts that stay.
  const further = h('div', { class: 'tiles-more' });
  const tiles = h('div', { class: 'tiles' }, cpu.element, memory.element, further);
  const waits = h('div', { class: 'line-list' });
  const waitPart = h('section', { 'aria-label': t('web-waiting'), hidden: true }, h('div', { class: 'section-head' }, h('h2', null, t('web-waiting'))), waits);
  const hosts = h('div', { class: 'hosts' });
  const hostPart = h('section', { 'aria-label': t('hosts'), hidden: true }, h('div', { class: 'section-head' }, h('h2', null, t('hosts'))), hosts);
  // On a phone the field at the top has no room.
  const search = h('input', { type: 'search', class: 'field only-phone', placeholder: t('web-search'), 'aria-label': t('web-search'), value: scope.search, oninput: () => {
    scope.search = search.value;
    changed();
  } });
  const count = h('small');
  const states = segments(t('state'), [['', t('filter-all')], ['running', t('web-filter-running')], ['stopped', t('web-filter-stopped')]], () => filter.state, (wanted) => {
    filter.state = wanted;
    view.update();
  });
  const kinds = h('select', { class: 'select', 'aria-label': t('web-kind'), onchange: () => {
    filter.kind = kinds.value;
    view.update();
  } }, options([['', t('web-all-kinds')], ...Object.keys(KINDS).map((kind) => [kind, t(`kind-${kind}`)])], filter.kind));
  const tags = h('div', { class: 'tag-picks', role: 'group', 'aria-label': t('tags'), hidden: true });
  let choiceSeen = null;
  const choose = button(t('select-many'), () => {
    chosen = chosen ? null : new Set();
    view.update();
  }, { symbol: 'list-checks' });
  const choice = h('div', { class: 'choice-bar', hidden: true });
  const table = h('div', { class: 'line-list' });
  const empty = h('div', { class: 'empty', hidden: true });
  const bin = h('div', { class: 'line-list' });
  const binPart = h('section', { 'aria-label': t('bin'), hidden: true }, h('div', { class: 'section-head' }, h('h2', null, t('bin'))), h('p', { class: 'note' }, t('bin-note')), bin);
  const creation = session.canOperate && h('span', { class: 'only-wide' }, button(t('web-new-workload'), () => go(['create']), { kind: 'btn btn-main', symbol: 'plus' }));

  view = {
    element: h('div', { class: 'view overview' },
      h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, title, about), h('div', { class: 'actions' }, creation)),
      tiles, waitPart, hostPart,
      h('section', { class: 'loads-panel', 'aria-label': t('workloads') },
        h('div', { class: 'tools' }, h('h2', null, t('workloads'), count), states, kinds, search, session.canOperate && choose),
        tags, choice, table, empty),
      binPart),
    shown() {
      day.at = 0;
      if (!isAsking) hoursAsked.clear();
      kept.of = null;
    },
    update() {
      need('networks', 'appUpdates', 'approvals', 'repositories', 'deleted');
      if (session.isAdmin) need('energy', 'checkups');
      const names = nodes().map((node) => node.name).join();
      if (data.cluster && (day.of !== names || Date.now() - day.at > 5 * MINUTE)) loadDay();
      if (data.repositories && kept.of !== data.repositories.map((one) => one.name).slice(0, 4).join()) loadKept();
      loadHours();

      const own = inScope().filter((one) => !isTemplate(one));
      const waitingNow = waiting();
      const running = own.filter((one) => one.status === 'running').length;
      title.textContent = !data.workloads ? t('web-tab-overview') : !own.length ? t('workloads-empty') : t(waitingNow.length ? 'web-verdict-waiting' : 'web-verdict-calm', { running, waiting: waitingNow.length });
      const watts = data.energy?.watts;
      sync(about, [
        data.cluster?.name ?? data.health?.cluster ?? location.hostname,
        nodes().length > 0 && t('web-hosts-count', { count: nodes().length }),
        Number.isFinite(watts) && `${t('power')} ${number(watts)} W`,
        link.state === 'connecting' && !data.workloads && t('console-connecting'),
        scope.project && `${t('project')}: ${scope.project}`,
      ].filter(Boolean).map((words) => h('span', { key: words }, words)), checkupLink());

      // The figures: the last day of the cluster, and where it stands now.
      const online = nodes().filter((node) => node.online !== false);
      const past = clusterDay();
      const now = online.length ? [{ at: Date.now(), cpu: sum(online.map((node) => node.cpu_usage_pct)) / online.length, memory: sum(online.map((node) => node.memory_used_mib)) }] : [];
      const points = [...past.filter((point) => point.at < Date.now() - MINUTE), ...now];
      const words = t(day.hosts.size ? 'history-empty' : 'loading');
      cpu.update(points.map((point) => ({ at: point.at, value: point.cpu })), words);
      memory.update(points.map((point) => ({ at: point.at, value: point.memory })), words);
      sync(further, poolTile(), backupTile());

      waitPart.hidden = !waitingNow.length;
      sync(waits, waitingNow.map(({ key, tone, symbol, title: name, detail, actions }) => h('div', { class: 'wait', key },
        square(symbol, tone), h('div', { class: 'wait-text' }, h('strong', null, name), detail && h('span', null, detail)), h('div', { class: 'actions' }, actions))));

      hostPart.hidden = !nodes().length;
      hosts.classList.toggle('single', nodes().length === 1);
      sync(hosts, nodes().map((node) => hostCard(node, inScope().filter((one) => one.node === node.name))));

      const inBin = (data.deleted ?? []).filter((one) => !scope.project || one.project_id === scope.project);
      binPart.hidden = !inBin.length;
      sync(bin, inBin.map(binRow));

      count.textContent = data.workloads ? t('web-workloads-count', { count: inScope().length }) : '';
      if (kinds.value !== filter.kind) kinds.value = filter.kind;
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
      const isFiltered = Boolean(filter.kind || filter.tag || filter.state || scope.search.trim());
      const isMixed = !scope.project && new Set((data.workloads ?? []).map((one) => one.project_id)).size > 1;
      table.hidden = !fitting.length;
      empty.hidden = fitting.length > 0;
      sync(table, fitting.length > 0 && h('table', { class: 'table', key: 'table', role: 'table', 'aria-label': t('workloads') },
        h('thead', { key: 'head', role: 'rowgroup' }, tableHead()), h('tbody', { key: 'body', role: 'rowgroup' }, fitting.map((one) => tableRow(one, isMixed)))));
      for (const box of table.querySelectorAll('.cell-pick input')) box.checked = chosen?.has(Number(box.value)) ?? false;
      choose.setAttribute('aria-pressed', String(chosen !== null));
      choice.hidden = !chosen || !fitting.length;
      if (chosen) {
        const isAll = chosen.size === fitting.length;
        const actions = manyActions(fitting.filter((one) => chosen.has(one.vmid)));
        // New buttons only when they would do something else, so that a click or the focus is not lost.
        const mark = JSON.stringify([isAll, fitting.map((one) => one.vmid), actions.map(({ of }) => of.map((one) => [one.vmid, one.revision]))]);
        if (mark !== choiceSeen) {
          choiceSeen = mark;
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
      if (!fitting.length) {
        const clear = () => {
          Object.assign(filter, { kind: '', tag: '', state: '' });
          Object.assign(scope, { project: '', search: '' });
          states.querySelectorAll('button').forEach((one, at) => one.setAttribute('aria-pressed', String(at === 0)));
          changed();
        };
        sync(empty, h('p', null, data.workloads === undefined ? t('loading') : t(isFiltered || scope.project ? 'nothing-found' : 'workloads-empty')),
          isFiltered || scope.project ? button(t('web-clear-filters'), clear) : data.workloads && session.canOperate && button(t('web-new-workload'), () => go(['create']), { symbol: 'plus' }));
      }
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'pools', 'networks', 'approvals'] };
