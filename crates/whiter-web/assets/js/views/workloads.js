// What runs in the cluster, one workload in detail, and the measurements of the hosts.

import { show } from '../app.js';
import { call, get, guardOf, session } from '../api.js';
import { button, dot, facts, fill, h, heading, list, options, row, s, segments } from '../dom.js';
import { KINDS, bytes, clock, mebibytes, mib, number, percent, status, time } from '../format.js';
import { t } from '../i18n.js';
import { data, live, need, nodes, scope, usage, workload } from '../store.js';
import { ask, askGuarded, operate, request } from '../work.js';
import create from './create.js';

const filter = { search: '', kind: '' };
let selected = null;
let tab = 'hardware';
let range = 'live';
/** About the selected workload. */
let details = null;
let past = {};

const isTemplate = (one) => one.vm?.template === true;
const isRunning = (one) => one.status === 'running' || one.status === 'isolated';
const inScope = () => (data.workloads ?? []).filter((one) => !scope.project || one.project_id === scope.project);

function matches(one) {
  const text = filter.search.toLowerCase();
  return (!filter.kind || one.kind === filter.kind)
    && [one.name, String(one.vmid), one.node, one.ip_address ?? ''].some((part) => part.toLowerCase().includes(text));
}

const memoryShare = (one) => {
  const used = usage.get(one.vmid);
  return used ? Math.min(100, (used.memory_mib / mib(one.memory)) * 100) : null;
};
const cpuShare = (one) => {
  const used = usage.get(one.vmid);
  return used ? Math.min(100, used.cpu_pct / one.vcpus) : null;
};

export function disksOf(one) {
  if (one.vm) return one.vm.disks;
  const root = one.container?.disk ?? one.stack?.disk;
  return root ? [root] : [];
}

/** Loads what is only needed for the selected workload. */
async function loadDetails(one, now) {
  if (!one) return;
  const { vmid } = one;
  const quiet = (promise, fallback) => promise.catch(() => fallback);
  details = details?.vmid === vmid ? details : { vmid, policy: null, snapshots: null, backups: null, audit: null, addresses: [] };
  const mine = details;
  const path = ['workloads', vmid];
  const parts = [
    quiet(get([...path, 'policy']), null).then((policy) => { mine.policy = policy; }),
    quiet(get([...path, 'snapshots']), { snapshots: [] }).then((snapshots) => { mine.snapshots = snapshots; }),
  ];
  if (one.vm && one.status === 'running') {
    parts.push(quiet(get([...path, 'guest', 'interfaces']), []).then((cards) => { mine.addresses = cards.flatMap((card) => card.addresses); }));
  }
  if (!mine.backups || now) {
    parts.push(quiet(get(['backup', 'repositories']), []).then(async (repositories) => {
      const all = await Promise.all(repositories.filter((one) => one.available !== false).map(async ({ name }) => {
        const stored = await quiet(get(['backup', 'repositories', name, 'backups']), []);
        return stored.filter((found) => found.workload_id === one.id).flatMap((found) => found.points.map((point) => ({ ...point, repository: name })));
      }));
      mine.backups = all.flat().sort((a, b) => b.taken_utc.localeCompare(a.taken_utc));
    }));
  }
  parts.push(quiet(get(['audit'], { limit: 1000 }), { records: [] }).then((page) => {
    mine.audit = page.records.filter((record) => record.target.includes(one.id));
  }));
  await Promise.all(parts.map((part) => part.then(() => mine === details && view?.update())));
}

function select(vmid) {
  selected = vmid;
  loadDetails(workload(vmid));
  view.update();
}

const reload = (one) => () => loadDetails(workload(one.vmid) ?? one, true);

// What can be done with a workload

function stop(one) {
  askGuarded({
    label: t('job-stop', { name: one.name }),
    note: t('stop-hint'),
    submit: t('stop'),
    fields: [{ name: 'way', type: 'pills', label: t('stop-way'), options: [['', t('stop-graceful')], ['force', t('stop-force')]] }],
    guard: guardOf(one, 'stop'),
    method: 'POST',
    path: ['workloads', one.vmid, 'stop'],
    body: (values) => ({ force: values.way === 'force' }),
    topics: ['workloads'],
  });
}

function snapshot(one) {
  ask({
    title: t('job-snapshot', { name: one.name }),
    note: t('snapshot-note'),
    submit: t('web-take-snapshot'),
    fields: [
      { name: 'name', label: t('name'), hint: t('snapshot-name-hint'), optional: true },
      { name: 'description', label: t('description'), optional: true },
    ],
    run: ({ name, description }, dialog) => operate(t('job-snapshot', { name: one.name }), () => call('POST', ['workloads', one.vmid, 'snapshots'], { body: { name: name || null, description } }), { dialog, done: reload(one) }),
  });
}

async function backUp(one) {
  const repositories = await get(['backup', 'repositories']).catch(() => []);
  ask({
    title: t('job-back-up', { name: one.name }),
    note: t('back-up-note'),
    submit: t('back-up'),
    fields: [{ name: 'repository', type: 'select', label: t('repository'), options: repositories.map(({ name }) => [name, name]), empty: t('web-no-repository') }],
    run: ({ repository }, dialog) => operate(t('job-back-up', { name: one.name }), () => call('POST', ['workloads', one.vmid, 'backup'], { body: { repository } }), { dialog, done: reload(one) }),
  });
}

function isolate(one) {
  if (one.status === 'isolated') {
    const label = t('job-unisolate', { name: one.name });
    ask({ title: label, note: t('web-unisolate-note'), submit: t('unisolate'), run: (_, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'unisolate']), { dialog, topics: ['workloads'] }) });
    return;
  }
  askGuarded({
    label: t('job-isolate', { name: one.name }),
    note: t('isolate-note'),
    submit: t('isolate'),
    guard: guardOf(one, 'isolate'),
    method: 'POST',
    path: ['workloads', one.vmid, 'isolate'],
    topics: ['workloads'],
  });
}

function remove(one) {
  askGuarded({
    label: t('job-delete', { name: one.name }),
    note: t('delete-note'),
    submit: t('delete'),
    fields: [{ name: 'name', label: t('web-type-name', { name: one.name }), check: (name) => (name === one.name ? '' : t('web-name-differs')) }],
    guard: guardOf(one, 'delete'),
    method: 'DELETE',
    path: ['workloads', one.vmid],
    topics: ['workloads', 'installed', 'pools'],
  });
}

function editPolicy(one) {
  const policy = details?.policy;
  if (!policy) return;
  const label = t('job-policy', { name: one.name });
  ask({
    title: label,
    submit: t('save'),
    fields: [
      { name: 'autostart', type: 'toggle', label: t('autostart'), value: policy.autostart },
      { name: 'high_availability', type: 'toggle', label: t('high-availability'), hint: t('high-availability-hint'), value: policy.high_availability },
      { name: 'pinned', type: 'toggle', label: t('pinned'), hint: t('pinned-hint'), value: policy.pinned },
      { name: 'priority', type: 'select', label: t('priority'), value: policy.priority, options: ['low', 'normal', 'high'].map((one) => [one, t(`priority-${one}`)]) },
    ],
    run: (values, dialog) => operate(label, () => call('PUT', ['workloads', one.vmid, 'policy'], { body: values }), { dialog, done: reload(one) }),
  });
}

export const freeNumber = () => {
  const used = new Set((data.workloads ?? []).map((one) => one.vmid));
  let vmid = 100;
  while (used.has(vmid)) vmid += 1;
  return vmid;
};

function clone(one) {
  const label = t('job-clone', { name: one.name });
  const ways = [[true, t('clone-linked')], [false, t('clone-full')]].filter(([isLinked]) => !isLinked || isTemplate(one));
  ask({
    title: label,
    note: isTemplate(one) ? t('clone-hint') : null,
    submit: t('clone'),
    fields: [
      { name: 'name', label: t('name'), value: `${one.name}-copy` },
      { name: 'vmid', type: 'number', label: t('vmid'), value: freeNumber(), min: 1 },
      { name: 'linked', type: 'pills', label: t('clone-way'), options: ways.map(([value, text]) => [String(value), text]) },
      { name: 'auto_start', type: 'toggle', label: t('start-now') },
    ],
    run: (values, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'clone'], { body: { ...values, linked: values.linked === 'true' } }), { dialog, topics: ['workloads', 'pools'] }),
  });
}

function actions(one) {
  if (!session.canOperate) return [];
  const start = () => request(t('job-start', { name: one.name }), 'POST', ['workloads', one.vmid, 'start'], undefined, { topics: ['workloads'] });
  if (isTemplate(one)) {
    return [button(t('clone'), () => clone(one), { symbol: 'copy' }), button(t('delete'), () => remove(one), { kind: 'btn btn-sm btn-danger' })];
  }
  return [
    isRunning(one) && button(t('console'), () => show('console', { vmid: one.vmid }), { symbol: 'terminal' }),
    isRunning(one) ? button(t('stop'), () => stop(one), { symbol: 'power' }) : button(t('start'), start, { symbol: 'play', disabled: one.status !== 'stopped' && one.status !== 'error' }),
    button(t('snapshot'), () => snapshot(one), { symbol: 'camera' }),
    button(t('back-up'), () => backUp(one), { symbol: 'archive' }),
    one.vm && one.status === 'stopped' && button(t('clone'), () => clone(one), { symbol: 'copy' }),
    (one.status === 'running' || one.status === 'isolated') && button(one.status === 'isolated' ? t('unisolate') : t('isolate'), () => isolate(one), { kind: 'btn btn-sm btn-danger' }),
    one.status === 'stopped' && button(t('delete'), () => remove(one), { kind: 'btn btn-sm btn-danger' }),
  ];
}

// The inspector

function hardware(one) {
  const used = usage.get(one.vmid);
  const yes = (value) => t(value ? 'yes' : 'no');
  const addresses = details?.addresses.length ? details.addresses : [one.ip_address, ...(data.networks ?? []).flatMap((network) => network.leases ?? []).filter((lease) => lease.vmid === one.vmid).map((lease) => lease.address)].filter(Boolean);
  const cards = (one.vm?.nics ?? []).map(({ network }) => (network.mode === 'bridge' ? `${network.bridge}${network.vlan ? `, VLAN ${network.vlan}` : ''}` : t(network.mode === 'user' ? 'network-user' : 'network-isolated')))
    .concat((one.container?.nics ?? []).map((nic) => `${nic.bridge}${nic.vlan ? `, VLAN ${nic.vlan}` : ''}`));
  const [backup] = details?.backups ?? [];
  const policy = details?.policy;
  return [
    facts([
      [t('web-compute'), `${one.vcpus} vCPU · ${mebibytes(mib(one.memory))}${used ? ` (${mebibytes(used.memory_mib)})` : ''}`, 'mono'],
      [t('web-disks'), disksOf(one).map((disk) => `${disk.size_gib} GB (${disk.pool})`).join(', ') || t('none'), 'mono'],
      [t('address'), addresses.slice(0, 4).join(', ') || t('none'), 'mono'],
      cards.length > 0 && [t('network'), cards.join(', '), 'mono'],
      one.tailscale_dns && ['Tailscale', one.tailscale_dns, 'mono'],
      policy && [t('autostart'), yes(policy.autostart)],
      policy && [t('high-availability'), yes(policy.high_availability)],
      one.vm && [t('vtpm'), yes(one.shielded_vtpm)],
      details?.backups && [t('web-last-backup'), backup ? `${backup.repository} · ${time(backup.taken_utc)}` : t('none'), 'mono'],
    ]),
    policy && session.canOperate && h('div', null, button(t('policy'), () => editPolicy(one), { symbol: 'settings' })),
  ];
}

function snapshots(one) {
  const known = details?.snapshots;
  if (!known) return h('p', { class: 'empty' }, t('loading'));
  const guard = (action, name, about) => askGuarded({
    guard: guardOf(one, action, name),
    path: ['workloads', one.vmid, 'snapshots', name, ...(action === 'restore_snapshot' ? ['restore'] : [])],
    done: reload(one),
    topics: ['workloads'],
    ...about,
  });
  const rows = [...known.snapshots].reverse().map(({ name, description, created_at: at, created_by: by, state, content }) => {
    const contents = { stopped: 'snapshot-stopped', file_systems: 'snapshot-files', power_loss: 'snapshot-power-loss' };
    const restore = button(t('snapshot-restore'), () => guard('restore_snapshot', name, { method: 'POST', label: t('job-restore-snapshot', { name: one.name, snapshot: name }), note: t('snapshot-restore-note'), submit: t('snapshot-restore') }), { disabled: isRunning(one) || state !== 'ready', title: isRunning(one) ? t('snapshot-restore-stopped') : null });
    const drop = button(t('delete'), () => guard('delete_snapshot', name, { method: 'DELETE', label: t('job-delete-snapshot', { name: one.name, snapshot: name }), note: t('snapshot-delete-note'), submit: t('delete') }), { kind: 'btn btn-sm btn-ghost' });
    return row(h('strong', null, name), [[time(at), state === 'ready' ? contents[content] && t(contents[content]) : t('snapshot-incomplete'), by].filter(Boolean).join(' · '), description], ...(session.canOperate ? [restore, drop] : []));
  });
  return [known.restoring && h('p', { class: 'form-error' }, t('snapshot-restoring', { name: known.restoring })), list(rows, t('snapshots-empty'))];
}

function audit() {
  if (!details?.audit) return h('p', { class: 'empty' }, t('loading'));
  const outcomes = { succeeded: 'ok', failed: 'err', denied: 'err', rejected: 'err' };
  // Everything is announced before it is done, which says nothing new.
  const done = details.audit.filter((record) => record.outcome !== 'intent');
  return list(done.slice(0, 50).map((record) => row(
    h('span', { class: 'with-dot' }, dot(outcomes[record.outcome] ?? 'muted'), h('strong', null, record.action)),
    [[`#${record.sequence}`, time(record.timestamp_utc), record.actor].join(' · ')],
    record.via_mcp && h('span', { class: 'tag' }, 'MCP'),
    record.jit_approved && h('span', { class: 'tag' }, t('web-approved')),
  )), t('audit-empty'));
}

function inspector(one) {
  const [tone, text] = status(one);
  const tabs = [['hardware', 'detail-hardware'], ['snapshots', 'detail-snapshots'], ['audit', 'detail-audit']];
  const body = { hardware, snapshots, audit }[tab];
  return [
    h('div', { class: 'inspector-head' },
      h('div', null, h('h2', { class: 'inspector-name' }, one.name), h('div', { class: 'mono detail' }, `${one.vmid} · ${KINDS[one.kind]} · ${one.project_id} · ${one.node}`)),
      h('span', { class: `with-dot state-text-${tone}` }, dot(tone), text)),
    h('div', { class: 'inspector-actions' }, actions(one)),
    h('div', { class: 'sub-nav', role: 'group' }, tabs.map(([id, label]) => h('button', { type: 'button', 'aria-pressed': String(tab === id), onclick: () => {
      tab = id;
      view.update(true);
    } }, t(label)))),
    body(one),
  ];
}

// Measurements

function metric(label, value, unit, share, tone = '') {
  const bar = h('div', { class: `bar-fill ${tone}` });
  bar.style.width = `${Math.max(0, Math.min(100, share || 0))}%`;
  return h('div', { class: 'metric-cell' }, h('span', { class: 'metric-label' }, label),
    h('div', { class: 'metric-main' }, h('span', { class: 'metric-val mono' }, value), h('span', { class: 'metric-unit' }, unit)),
    h('div', { class: 'bar-track' }, bar));
}

function ledger() {
  const all = inScope().filter((one) => !isTemplate(one));
  const running = all.filter(isRunning);
  const kinds = Object.entries(KINDS).map(([kind, name]) => [running.filter((one) => one.kind === kind).length, name]).filter(([count]) => count);
  const hosts = nodes().filter((node) => node.online !== false);
  const sum = (values) => values.reduce((total, value) => total + value, 0);
  const cpu = hosts.length ? sum(hosts.map((node) => node.cpu_usage_pct)) / hosts.length : 0;
  const used = sum(hosts.map((node) => node.memory_used_mib));
  const total = sum(hosts.map((node) => node.memory_total_mib));
  const pools = (data.pools ?? []).filter((pool) => pool.online);
  const space = sum(pools.map((pool) => pool.total_bytes));
  const taken = space - sum(pools.map((pool) => pool.available_bytes));
  const share = (part, whole) => (whole ? (part / whole) * 100 : 0);
  return [
    metric(t('kpi-workloads'), `${running.length} / ${all.length}`, kinds.map(([count, name]) => `${count} ${name}`).join(', '), share(running.length, all.length)),
    metric(t('kpi-cpu'), percent(cpu), `${sum(running.map((one) => one.vcpus))} vCPU`, cpu, cpu > 85 ? 'warn' : ''),
    metric(t('kpi-memory'), mebibytes(used), `/ ${mebibytes(total)}`, share(used, total), share(used, total) > 90 ? 'warn' : ''),
    metric(t('kpi-storage'), bytes(taken), `/ ${bytes(space)}`, share(taken, space), share(taken, space) > 85 ? 'warn' : 'ok'),
  ];
}

const WIDTH = 520;
const HEIGHT = 150;

/** Draws `points` with `at` and `value`. Gaps in the time stay gaps. */
function chart(label, points, most, show, tone) {
  const known = points.filter((point) => point.value !== null && point.value !== undefined);
  const peak = known.reduce((highest, point) => Math.max(highest, point.value), 0);
  const limit = most ?? nice(peak);
  const top = 24;
  const bottom = HEIGHT - 22;
  const svg = s('svg', { class: 'chart-svg', viewBox: `0 0 ${WIDTH} ${HEIGHT}`, role: 'img', 'aria-label': `${label}: ${known.length ? show(known[known.length - 1].value) : t('history-empty')}` });
  for (const y of [top, (top + bottom) / 2, bottom]) svg.append(s('line', { x1: 0, x2: WIDTH, y1: y, y2: y, class: 'grid' }));
  const last = known[known.length - 1];
  const frame = (about) => h('div', { class: 'chart-frame' }, h('div', { class: 'chart-head' }, h('span', null, label), h('strong', { class: 'mono' }, about)), svg);
  if (known.length < 2) {
    const note = s('text', { x: WIDTH / 2, y: (top + bottom) / 2 - 8, class: 'chart-note', 'text-anchor': 'middle' });
    note.append(known.length || range === 'live' ? t('web-measuring') : t('history-empty'));
    svg.append(note);
    return frame(last ? show(last.value) : '');
  }
  const from = points[0].at;
  const until = points[points.length - 1].at;
  const x = (at) => ((at - from) / Math.max(1, until - from)) * WIDTH;
  const y = (value) => bottom - (Math.min(value, limit) / limit) * (bottom - top);
  const usual = known.slice(1).map((point, at) => point.at - known[at].at).sort((a, b) => a - b)[Math.floor((known.length - 1) / 2)];
  const lines = [];
  known.forEach((point, at) => {
    if (at === 0 || point.at - known[at - 1].at > usual * 3) lines.push([]);
    lines[lines.length - 1].push([x(point.at).toFixed(1), y(point.value).toFixed(1)]);
  });
  for (const line of lines) {
    const path = line.map(([px, py], at) => `${at ? 'L' : 'M'}${px},${py}`).join(' ');
    svg.append(s('path', { d: `${path} L${line[line.length - 1][0]},${bottom} L${line[0][0]},${bottom} Z`, class: `area ${tone}` }), s('path', { d: path, class: `line ${tone}` }));
  }
  const text = (px, py, value, anchor) => {
    const element = s('text', { x: px, y: py, class: 'chart-note', 'text-anchor': anchor });
    element.append(value);
    svg.append(element);
  };
  text(WIDTH, top - 7, show(limit), 'end');
  text(0, HEIGHT - 5, range === '1d' || range === 'live' || range === '1h' ? clock(from) : time(from), 'start');
  text(WIDTH, HEIGHT - 5, clock(until), 'end');
  return frame(`${show(last.value)} (${t('chart-peak')} ${show(peak)})`);
}

function nice(value) {
  if (value <= 10) return 10;
  const size = 10 ** Math.floor(Math.log10(value));
  return [1, 2, 5, 10].map((step) => step * size).find((step) => step >= value);
}

const RANGES = { '1h': 'hour', '1d': 'day' };

async function loadPast() {
  const wanted = RANGES[range];
  if (!wanted) return;
  const hosts = nodes().length ? nodes() : [{ name: undefined }];
  const answers = await Promise.all(hosts.map(({ name }) => get(['host', 'history'], { range: wanted, node: name }).catch(() => null)));
  const points = new Map();
  for (const answer of answers) {
    for (const point of answer?.points ?? []) {
      const sum = points.get(point.at) ?? { at: point.at * 1000, cpu: 0, disk: 0, hosts: 0 };
      sum.cpu += point.cpu_pct ?? 0;
      sum.disk += (point.disk_read ?? 0) + (point.disk_written ?? 0);
      sum.hosts += 1;
      points.set(point.at, sum);
    }
  }
  past = { range, points: [...points.values()].sort((a, b) => a.at - b.at).map((sum) => ({ ...sum, cpu: sum.cpu / sum.hosts })) };
  view.update();
}

function charts() {
  const points = range === 'live' ? live : past.range === range ? past.points : [];
  const pick = (field) => points.map((point) => ({ at: point.at, value: point[field] }));
  return [
    chart(t('chart-cpu'), pick('cpu'), 100, (value) => percent(value), 'first'),
    range === 'live'
      ? chart(t('chart-iops'), pick('disk'), null, (value) => number(value), 'second')
      : chart(t('web-chart-disk'), pick('disk'), null, (value) => `${bytes(value)}/s`, 'second'),
  ];
}

function hosts() {
  const meter = (label, share) => {
    const bar = h('div', { class: `bar-fill${share > 90 ? ' warn' : ''}` });
    bar.style.width = `${Math.min(100, share)}%`;
    return h('div', { class: 'host-meter' }, h('span', { class: 'quiet' }, label), h('div', { class: 'bar-track' }, bar), h('span', { class: 'mono' }, percent(share)));
  };
  return nodes().map((node) => {
    const own = (data.workloads ?? []).filter((one) => one.node === node.name && !isTemplate(one));
    const isOnline = node.online !== false;
    const state = !isOnline ? ['err', 'node-offline'] : node.maintenance_mode ? ['warn', 'node-maintenance'] : node.standby ? ['muted', 'node-standby'] : ['ok', 'node-online'];
    return h('div', { class: 'host-row' },
      h('div', { class: 'between' }, h('strong', { class: 'with-dot' }, dot(state[0]), node.name), h('span', { class: 'detail' }, `${t(state[1])} · ${t('web-running-of', { running: own.filter(isRunning).length, all: own.length })}`)),
      isOnline && [meter('CPU', node.cpu_usage_pct), meter('RAM', node.memory_total_mib ? (node.memory_used_mib / node.memory_total_mib) * 100 : 0)],
      h('div', { class: 'between host-foot mono' }, h('span', null, `${mebibytes(node.memory_used_mib)} / ${mebibytes(node.memory_total_mib)}`), h('span', null, `S.M.A.R.T. ${percent(node.smart_health_pct)}`)));
  });
}

function table(rows) {
  const share = (one) => (isRunning(one) && usage.has(one.vmid) ? `${percent(cpuShare(one))} · ${percent(memoryShare(one))}` : '–');
  return rows.map((one) => {
    const [tone, text] = status(one);
    return h('tr', { class: 'wl-row', 'aria-selected': String(one.vmid === selected), onclick: () => select(one.vmid) },
      h('td', { class: 'mono' }, one.vmid),
      h('td', null, h('button', { type: 'button', class: 'wl-select-btn', 'data-vmid': one.vmid }, dot(tone), h('span', null, one.name), h('span', { class: 'mono kind' }, KINDS[one.kind]))),
      h('td', { class: 'mono' }, one.node),
      h('td', { class: `state-text-${tone}` }, text),
      h('td', { class: 'mono' }, share(one)));
  });
}

let view = null;

function build() {
  const kpis = h('div', { class: 'telemetry-ledger', 'aria-label': t('cluster') });
  const note = h('div', { class: 'reconcile-note', hidden: true });
  const search = h('input', { type: 'search', class: 'field-input grow', placeholder: t('web-search'), 'aria-label': t('web-search'), value: filter.search, oninput: () => {
    filter.search = search.value;
    view.update();
  } });
  const kinds = segments(t('web-kind'), [['', t('filter-all')], ...Object.entries(KINDS)], () => filter.kind, (kind) => {
    filter.kind = kind;
    view.update();
  });
  const picker = h('select', { class: 'scope-select', 'aria-label': t('select-workload'), onchange: () => select(Number(picker.value)) });
  const body = h('tbody');
  const wrap = h('div', { class: 'ledger-wrap desktop-ledger-wrap' }, h('table', { class: 'ledger' }, h('thead', null, h('tr', null, [t('vmid'), t('web-name-kind'), t('node'), t('state'), 'CPU / RAM'].map((label) => h('th', { scope: 'col' }, label)))), body));
  const empty = h('p', { class: 'empty', hidden: true });
  const side = h('aside', { class: 'inspector', 'aria-label': t('workload') });
  const graphs = h('div', { class: 'charts-grid' });
  const machines = h('div', { class: 'host-rows' });
  const energy = h('span', { class: 'mono detail' });
  const ranges = segments(t('chart-cpu'), [['live', t('range-live')], ['1h', t('range-hour')], ['1d', t('range-day')]], () => range, (chosen) => {
    range = chosen;
    loadPast();
    view.update();
  });
  const overview = h('div', { class: 'stack' }, kpis, note,
    h('div', { class: 'workspace-split' }, h('div', null, h('div', { class: 'filter-bar' }, search, kinds), h('div', { class: 'mobile-wl-picker' }, picker), wrap, empty), side),
    h('div', { class: 'lower-band' }, h('div', null, heading(t('web-telemetry'), ranges), graphs), h('div', null, heading(t('hosts'), energy), machines)));
  const creation = create(() => {
    creation.element.hidden = true;
    overview.hidden = false;
    view.update();
  });
  creation.element.hidden = true;
  const element = h('section', null, overview, creation.element);
  let sideSeen = null;

  const update = (isForced) => {
    if (!creation.element.hidden) {
      creation.update();
      return;
    }
    if (session.isAdmin) need('energy');
    need('networks');
    const all = inScope();
    const rows = all.filter(matches).sort((a, b) => a.vmid - b.vmid);
    if (!rows.some((one) => one.vmid === selected) && rows.length) {
      selected = rows[0].vmid;
      loadDetails(rows[0]);
    }
    fill(kpis, ledger());
    const hidden = (data.workloads ?? []).length - rows.length;
    note.hidden = hidden === 0;
    if (hidden) {
      fill(note, h('span', null, t('web-hidden', { count: hidden })), button(t('web-clear-filters'), () => {
        Object.assign(filter, { search: '', kind: '' });
        scope.project = '';
        search.value = '';
        kinds.querySelectorAll('button').forEach((one, at) => one.setAttribute('aria-pressed', String(at === 0)));
        document.querySelector('.scope-field select').value = '';
        view.update();
      }));
    }
    const focused = document.activeElement?.dataset?.vmid;
    fill(body, table(rows));
    if (focused) body.querySelector(`[data-vmid="${focused}"]`)?.focus();
    picker.hidden = !rows.length;
    if (document.activeElement !== picker) fill(picker, options(rows.map((one) => [one.vmid, `${one.name} (${one.vmid} · ${status(one)[1]})`]), selected));
    empty.hidden = rows.length > 0;
    wrap.hidden = rows.length === 0;
    empty.textContent = data.workloads === undefined ? t('loading') : t(data.workloads?.length ? 'nothing-found' : 'workloads-empty');

    const one = rows.length ? workload(selected) : null;
    side.hidden = !one;
    if (one) {
      const content = inspector(one);
      // Only replaced if something has changed, so that nothing moves under a pointer or a focus.
      const seen = `${one.vmid}|${one.status}|${tab}|${content.map((part) => part.textContent ?? '').join()}|${details?.vmid}`;
      const copy = h('div', null, content);
      if (isForced || sideSeen !== seen + copy.textContent) {
        const position = [...side.querySelectorAll('button')].indexOf(document.activeElement);
        sideSeen = seen + copy.textContent;
        side.replaceChildren(...copy.childNodes);
        if (position >= 0) side.querySelectorAll('button')[position]?.focus();
      }
    }
    fill(graphs, charts());
    fill(machines, hosts());
    const price = data.energy?.price;
    energy.textContent = price ? `${number(price.per_kwh, 2)} ${price.currency}/kWh` : '';
  };

  view = {
    element,
    update,
    shown(about) {
      if (about?.vmid) select(about.vmid);
      if (about?.create) {
        overview.hidden = true;
        creation.element.hidden = false;
        creation.reset();
      } else if (selected) {
        loadDetails(workload(selected), true);
      }
      loadPast();
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'pools', 'networks'] };
