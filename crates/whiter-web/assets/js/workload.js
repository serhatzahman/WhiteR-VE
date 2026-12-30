// What is known about a workload, and what can be done with it.

import { call, get, guardOf, session } from './api.js';
import { mib } from './format.js';
import { t } from './i18n.js';
import { data, nodes, usage } from './store.js';
import { announce, ask, askGuarded, operate, request } from './work.js';

export const isTemplate = (one) => one.vm?.template === true;
export const isRunning = (one) => one.status === 'running' || one.status === 'isolated';

/** Shares of what the workload has been given, from 0 to 100, or null while nothing is measured. */
export const cpuShare = (one) => {
  const used = isRunning(one) && usage.get(one.vmid);
  return used ? Math.min(100, used.cpu_pct / one.vcpus) : null;
};
export const memoryShare = (one) => {
  const used = isRunning(one) && usage.get(one.vmid);
  return used ? Math.min(100, (used.memory_mib / mib(one.memory)) * 100) : null;
};

export function disksOf(one) {
  if (one.vm) return one.vm.disks;
  const root = one.container?.disk ?? one.stack?.disk;
  // The server gives it no name in what it lists.
  return root ? [{ id: 'rootfs', ...root }] : [];
}

/** What the server knows without asking the guest. */
/** The address that was asked for, those that networks of the cluster have given, and those the workload was seen with. */
export const addressesOf = (one) => [...new Set([one.ip_address, ...(data.networks ?? []).flatMap((network) => network.leases ?? []).filter((lease) => lease.vmid === one.vmid).map((lease) => lease.address), ...(data.addresses?.[one.vmid] ?? [])].filter(Boolean))];

/** A network keeps its color wherever it is named. Those after the fifth have none. */
export function networkTone(name) {
  const at = (data.networks ?? []).findIndex((network) => network.name === name);
  return at >= 0 && at < 5 ? `net-${at}` : '';
}

export const freeNumber = () => {
  const used = new Set((data.workloads ?? []).map((one) => one.vmid));
  let vmid = 100;
  while (used.has(vmid)) vmid += 1;
  return vmid;
};

/** Hosts that a workload could move to. */
export const otherHosts = (one) => nodes().filter((node) => node.name !== one.node && node.online !== false && !node.maintenance_mode);

export const start = (one) => request(t('job-start', { name: one.name }), 'POST', ['workloads', one.vmid, 'start'], undefined, { topics: ['workloads'] });

export function stop(one) {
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

export function snapshot(one, done) {
  ask({
    title: t('job-snapshot', { name: one.name }),
    note: t('snapshot-note'),
    submit: t('web-take-snapshot'),
    fields: [
      { name: 'name', label: t('name'), hint: t('snapshot-name-hint'), optional: true },
      { name: 'description', label: t('description'), optional: true },
    ],
    run: ({ name, description }, dialog) => operate(t('job-snapshot', { name: one.name }), () => call('POST', ['workloads', one.vmid, 'snapshots'], { body: { name: name || null, description } }), { dialog, done }),
  });
}

async function backUp(one, done) {
  const repositories = await get(['backup', 'repositories']).catch(() => []);
  ask({
    title: t('job-back-up', { name: one.name }),
    note: t('back-up-note'),
    submit: t('back-up'),
    fields: [{ name: 'repository', type: 'select', label: t('repository'), options: repositories.map(({ name }) => [name, name]), empty: t('web-no-repository') }],
    run: ({ repository }, dialog) => operate(t('job-back-up', { name: one.name }), () => call('POST', ['workloads', one.vmid, 'backup'], { body: { repository } }), { dialog, done }),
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

function remove(one, done) {
  askGuarded({
    done,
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

async function editPolicy(one, done) {
  const policy = await get(['workloads', one.vmid, 'policy']).catch(() => null);
  if (!policy) return;
  const label = t('job-policy', { name: one.name });
  ask({
    title: label,
    submit: t('save'),
    fields: [
      { name: 'autostart', type: 'toggle', label: t('autostart'), value: policy.autostart },
      { name: 'high_availability', type: 'toggle', label: t('high-availability'), hint: t('high-availability-hint'), value: policy.high_availability },
      { name: 'pinned', type: 'toggle', label: t('pinned'), hint: t('pinned-hint'), value: policy.pinned },
      { name: 'priority', type: 'select', label: t('priority'), value: policy.priority, options: ['low', 'normal', 'high'].map((level) => [level, t(`priority-${level}`)]) },
    ],
    run: (values, dialog) => operate(label, () => call('PUT', ['workloads', one.vmid, 'policy'], { body: values }), { dialog, done }),
  });
}

/** With the name of a snapshot, the copy begins with what the original was then. */
export function clone(one, snapshot = null) {
  const label = t('job-clone', { name: one.name });
  const { compose } = one.stack ?? {};
  const isApp = Boolean((data.installed ?? []).find((app) => app.vmid === one.vmid));
  const ways = [[true, t('clone-linked')], [false, t('clone-full')]].filter(([isLinked]) => !isLinked || isTemplate(one));
  ask({
    title: label,
    note: isTemplate(one) ? t('clone-hint') : snapshot ? t('clone-snapshot', { snapshot }) : one.stack ? t(isApp ? 'clone-app' : 'clone-stack') : null,
    submit: t('clone'),
    fields: [
      { name: 'name', label: t('name'), value: `${one.name}-copy` },
      { name: 'vmid', type: 'number', label: t('vmid'), value: freeNumber(), min: 1 },
      { name: 'linked', type: 'pills', label: t('clone-way'), options: ways.map(([value, text]) => [String(value), text]), when: () => isTemplate(one) },
      // Two stacks cannot answer at the same ports.
      ...(compose && !isApp ? [{ name: 'compose', type: 'area', label: 'Compose', rows: 8, value: compose }] : []),
      { name: 'auto_start', type: 'toggle', label: t('start-now') },
    ],
    run: ({ linked, ...values }, dialog) => {
      const body = { ...values, snapshot };
      if (isTemplate(one)) body.linked = linked === 'true';
      if (body.compose) body.compose += '\n';
      return operate(label, () => call('POST', ['workloads', one.vmid, 'clone'], { body }), { dialog, topics: ['workloads', 'installed', 'pools', 'quotas'] });
    },
  });
}

export function migrate(one) {
  const label = t('job-migrate', { name: one.name });
  ask({
    title: label,
    note: t('migrate-note', { node: one.node }),
    submit: t('migrate'),
    fields: [
      { name: 'to', type: 'select', label: t('migrate-to'), options: otherHosts(one).map((node) => [node.name, node.name]) },
      { name: 'restart', type: 'toggle', label: t('migrate-restart'), hint: t('migrate-restart-hint') },
    ],
    run: ({ to, restart }, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'migrate'], { body: { to, allow_restart: restart } }), { dialog, topics: ['workloads', 'cluster'] }),
  });
}

/** Disks only ever get larger. */
function grow(one) {
  const disks = disksOf(one);
  const label = t('job-grow', { name: one.name });
  const sizeOf = (id) => disks.find((disk) => disk.id === id)?.size_gib ?? 0;
  ask({
    title: label,
    note: t(one.vm ? 'grow-note-vm' : 'grow-note'),
    submit: t('grow'),
    fields: [
      { name: 'disk', type: 'select', label: t('web-disk'), options: disks.map((disk) => [disk.id, `${disk.id}: ${disk.size_gib} GB, ${disk.pool}`]) },
      { name: 'size', type: 'number', label: t('grow-size'), value: sizeOf(disks[0]?.id) + 10, min: 1, check: (size, values) => (size > sizeOf(values.disk) ? '' : t('grow-larger', { size: sizeOf(values.disk) })) },
    ],
    run: ({ disk, size }, dialog) => operate(label, () => call('PUT', ['workloads', one.vmid, 'disks', disk, 'size'], { body: { size_gib: size } }), { dialog, topics: ['workloads', 'pools', 'quotas'] }),
  });
}

/** Gets the newest images of a stack. */
export function update(one, name = one.name) {
  const label = t('app-update-title', { name });
  ask({
    title: label,
    note: t('app-update-note'),
    submit: t('app-update'),
    fields: [{ name: 'safe', type: 'toggle', label: t('app-update-safe'), hint: t('app-update-safe-hint'), value: true }],
    run: ({ safe }, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'update'], { body: { safe } }), {
      dialog,
      topics: ['workloads', 'appUpdates'],
      done: (task) => task?.result?.kept_snapshot && announce(t('app-snapshot-kept'), { tone: 'warn' }),
    }),
  });
}

/** Asks the registries now. What is wrong with the answer is an error, like everywhere else. */
export async function checkUpdate(one) {
  const { problem } = await call('POST', ['workloads', one.vmid, 'update', 'check']);
  if (problem) throw new Error(t('app-check-failed', { problem }));
}

export const canStart = (one) => one.status === 'stopped' || one.status === 'error';

/** The file systems of containers and stacks belong to the host, which cannot enlarge them in use. */
const needsStop = (one) => (one.vm || one.status === 'stopped' ? {} : { disabled: true, title: t('grow-stopped') });

/**
 * Entries of a menu for everything but the most usual. `done` is called when its details have
 * changed, and `label` edits its tags and notes.
 */
export function furtherActions(one, label, done, gone) {
  if (!session.canOperate) return [];
  const drop = { label: t('delete'), symbol: 'trash-2', danger: true, run: () => remove(one, gone) };
  const labels = { label: t('labels'), symbol: 'tag', run: () => label(one) };
  if (isTemplate(one)) return [labels, drop];
  return [
    labels,
    { label: t('web-take-snapshot'), symbol: 'camera', run: () => snapshot(one, done) },
    { label: t('back-up'), symbol: 'archive', run: () => backUp(one, done) },
    disksOf(one).length > 0 && { label: t('grow'), symbol: 'hard-drive', ...needsStop(one), run: () => grow(one) },
    one.status === 'stopped' && { label: t('clone'), symbol: 'copy', run: () => clone(one) },
    one.stack && one.status === 'running' && { label: t('app-update'), symbol: 'refresh-cw', run: () => update(one) },
    nodes().length > 1 && { label: t('migrate'), symbol: 'arrow-right-left', disabled: !otherHosts(one).length, run: () => migrate(one) },
    { label: t('policy'), symbol: 'settings', run: () => editPolicy(one, done) },
    (isRunning(one) || one.status === 'stopped') && '-',
    isRunning(one) && { label: t(one.status === 'isolated' ? 'unisolate' : 'isolate'), symbol: 'shield-alert', danger: one.status !== 'isolated', run: () => isolate(one) },
    one.status === 'stopped' && drop,
  ];
}
