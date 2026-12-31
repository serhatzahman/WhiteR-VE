// What is known about a workload, and what can be done with it.

import { call, get, guardOf, session } from './api.js';
import { optional, parts } from './form.js';
import { mib, percent } from './format.js';
import { t } from './i18n.js';
import { data, nodes, usage, workload } from './store.js';
import { copyElsewhere } from './views/sites.js';
import { announce, ask, askGuarded, explain, operate, request } from './work.js';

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
export const otherHosts = (one) => nodes().filter((node) => node.name !== one.node && node.online !== false && !node.maintenance_mode && !node.witness);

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
    // A template has no way back, because other machines may share blocks with it.
    note: t(isTemplate(one) ? 'bin-remove-note' : 'delete-note'),
    submit: t('delete'),
    fields: [
      ...(isTemplate(one) ? [] : [{ name: 'keep', type: 'number', label: t('bin-keep'), hint: t('bin-keep-hint'), value: 7, min: 0, max: 90 }]),
      { name: 'name', label: t('web-type-name', { name: one.name }), check: (name) => (name === one.name ? '' : t('web-name-differs')) },
    ],
    guard: guardOf(one, 'delete'),
    method: 'DELETE',
    path: ['workloads', one.vmid],
    query: ({ keep }) => (keep > 0 ? { keep_days: keep } : {}),
    topics: ['workloads', 'installed', 'pools', 'deleted'],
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
      { name: 'start_order', type: 'number', label: t('start-order'), hint: t('start-order-hint'), value: policy.start_order ?? 0, min: 0, max: 65535, when: (values) => values.autostart },
      { name: 'start_delay_secs', type: 'number', label: t('start-delay'), hint: t('start-delay-hint'), value: policy.start_delay_secs ?? 0, min: 0, max: 3600, when: (values) => values.autostart },
    ],
    run: (values, dialog) => operate(label, () => call('PUT', ['workloads', one.vmid, 'policy'], { body: values }), { dialog, done }),
  });
}

/** `0-3, 6` names the cores 0, 1, 2, 3 and 6. Null for what is not a list of cores. */
function coresOf(text) {
  const cores = new Set();
  for (const part of parts(text)) {
    const [, from, to = from] = /^(\d+)(?:-(\d+))?$/.exec(part) ?? [];
    if (from === undefined || Number(to) < Number(from) || Number(to) > 8191) return null;
    for (let core = Number(from); core <= Number(to); core += 1) cores.add(core);
  }
  return [...cores].sort((a, b) => a - b);
}

/** The shortest way to write a list of cores. */
function coresText(cores) {
  const runs = [];
  for (const core of cores) {
    const last = runs.at(-1);
    if (last && last[1] === core - 1) last[1] = core;
    else runs.push([core, core]);
  }
  return runs.map(([from, to]) => (from === to ? String(from) : `${from}-${to}`)).join(', ');
}

/** What limits the processor time of a workload beside its virtual processors. */
export function describeCpu({ limit_percent: limit, weight, cores = [] }) {
  return [
    limit && t('cpu-limit-value', { value: percent(limit) }),
    weight && t('cpu-weight-value', { value: weight }),
    cores.length > 0 && t('cpu-cores-value', { cores: coresText(cores) }),
  ].filter(Boolean).join(', ');
}

function editCpu(one, done) {
  const known = one.cpu_control ?? {};
  const label = t('job-cpu', { name: one.name });
  const most = one.vcpus * 100;
  ask({
    title: label,
    note: t('cpu-control-note'),
    submit: t('save'),
    fields: [
      { name: 'limit', type: 'number', label: t('cpu-limit'), hint: t('cpu-limit-hint', { most }), value: known.limit_percent ?? '', min: 1, max: most, optional: true },
      // The other two take from the workloads of others, which is for administrators to decide.
      ...(session.isAdmin ? [
        { name: 'weight', type: 'number', label: t('cpu-weight'), hint: t('cpu-weight-hint'), value: known.weight ?? '', min: 1, max: 10000, optional: true },
        { name: 'cores', label: t('cpu-cores'), hint: t('cpu-cores-hint'), value: coresText(known.cores ?? []), placeholder: '0-3', mono: true, optional: true, check: (text) => (coresOf(text) ? '' : t('cpu-cores-hint')) },
      ] : []),
    ],
    run: ({ limit, weight, cores }, dialog) => {
      const body = { limit_percent: optional(limit), weight: session.isAdmin ? optional(weight) : known.weight ?? null, cores: session.isAdmin ? coresOf(cores) : known.cores ?? [] };
      return operate(label, () => call('PUT', ['workloads', one.vmid, 'cpu'], { body }), { dialog, done, topics: ['workloads'] });
    },
  });
}

const hex = (value) => value.toString(16).padStart(4, '0');
export const devicesOf = (one) => [
  ...(one.vm?.pci_devices ?? []).map((device) => [device.id, [device.address, device.vgpu].filter(Boolean).join(', ')]),
  ...(one.vm?.usb_devices ?? one.container?.usb_devices ?? []).map((device) => [device.id, `USB ${hex(device.vendor_id)}:${hex(device.product_id)}`]),
];

/** Says which USB devices of the host a container gets when it starts. */
function setUsb(one, done) {
  const label = t('job-ct-usb', { name: one.name });
  const known = (one.container?.usb_devices ?? []).map((device) => `${hex(device.vendor_id)}:${hex(device.product_id)}`);
  const named = (text) => text.split(/[\s,]+/).filter(Boolean);
  const check = (text) => (named(text).every((id) => /^[0-9a-fA-F]{1,4}:[0-9a-fA-F]{1,4}$/.test(id)) ? '' : t('ct-usb-hint'));
  ask({
    title: label,
    note: t('ct-usb-note'),
    submit: t('save'),
    fields: [{ name: 'devices', label: t('ct-usb'), hint: t('ct-usb-hint'), value: known.join(', '), placeholder: '1a86:7523', mono: true, optional: true, check }],
    run: ({ devices }, dialog) => {
      const numbers = (id) => id.split(':').map((part) => parseInt(part, 16));
      const body = { devices: named(devices).map(numbers).map(([vendor_id, product_id]) => ({ vendor_id, product_id })) };
      return operate(label, () => call('PUT', ['workloads', one.vmid, 'usb-devices'], { body }), { dialog, done, topics: ['workloads'] });
    },
  });
}

/** Hands a card of the host, a slice of a shared graphics card, or a USB device to a machine. */
async function attachDevice(one, done) {
  const cards = await get(['host', 'pci-devices'], {}, one.node).catch(() => []);
  const describe = (card) => [card.address, card.class, `${card.vendor_id}:${card.device_id}`, card.driver].filter(Boolean).join(', ');
  // A card that guests share is offered once for each kind of slice.
  const offers = cards.flatMap((card) => (card.vgpu_kinds?.length
    ? card.vgpu_kinds.map((kind) => [`${card.address} ${kind.id}`, t('device-slice', { card: describe(card), kind: kind.name || kind.id, free: kind.available })])
    : [[card.address, describe(card)]]));
  const isUsb = (values) => values.type === 'usb';
  const number = (text) => (/^[0-9a-fA-F]{1,4}$/.test(text) ? '' : t('device-usb-hint'));
  const label = t('job-device', { name: one.name });
  ask({
    title: label,
    note: t('device-note'),
    submit: t('device-attach'),
    fields: [
      { name: 'type', type: 'pills', label: t('device-kind'), value: 'pci', options: [['pci', t('device-pci')], ['usb', 'USB']] },
      { name: 'card', type: 'select', label: t('device'), options: offers, empty: t('device-none'), when: (values) => !isUsb(values) },
      { name: 'vendor', label: t('device-usb-vendor'), placeholder: '046d', mono: true, check: number, when: isUsb },
      { name: 'product', label: t('device-usb-product'), hint: t('device-usb-hint'), placeholder: 'c52b', mono: true, check: number, when: isUsb },
    ],
    run(values, dialog) {
      const [address, vgpu = null] = values.card.split(' ');
      const body = isUsb(values) ? { type: 'usb', vendor_id: parseInt(values.vendor, 16), product_id: parseInt(values.product, 16) } : { type: 'pci', address, vgpu };
      return operate(label, () => call('POST', ['workloads', one.vmid, 'devices'], { body }), { dialog, done, topics: ['workloads'] });
    },
  });
}

function detachDevice(one, done) {
  const label = t('job-device-detach', { name: one.name });
  ask({
    title: label,
    submit: t('device-detach'),
    danger: true,
    fields: [{ name: 'id', type: 'select', label: t('device'), options: devicesOf(one).map(([id, about]) => [id, `${id}: ${about}`]) }],
    run: ({ id }, dialog) => operate(label, () => call('DELETE', ['workloads', one.vmid, 'devices', id]), { dialog, done, topics: ['workloads'] }),
  });
}

export const foldersOf = (one) => one.vm?.folders ?? [];

/** Gives a shared folder of the project on the host to a machine, which mounts it under its name. */
async function giveFolder(one, done) {
  const shares = await get(['shares']).catch(() => []);
  const given = foldersOf(one).map((folder) => folder.share);
  const offers = shares.filter((share) => share.node === one.node && share.project_id === one.project_id && !given.includes(share.name));
  const label = t('job-vm-folder', { name: one.name });
  ask({
    title: label,
    note: t('vm-folder-note'),
    submit: t('vm-folder-give'),
    fields: [
      { name: 'share', type: 'select', label: t('vm-folder'), options: offers.map((share) => [share.name, `${share.name}: ${share.path}`]), empty: t('vm-folder-none') },
      { name: 'read_only', type: 'toggle', label: t('share-read-only') },
    ],
    run: ({ share, read_only }, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'devices'], { body: { type: 'folder', share, read_only } }), { dialog, done, topics: ['workloads'] }),
  });
}

function takeFolder(one, done) {
  const label = t('job-vm-folder-take', { name: one.name });
  ask({
    title: label,
    note: t('vm-folder-take-note'),
    submit: t('vm-folder-take'),
    danger: true,
    fields: [{ name: 'id', type: 'select', label: t('vm-folder'), options: foldersOf(one).map((folder) => [folder.id, folder.share]) }],
    run: ({ id }, dialog) => operate(label, () => call('DELETE', ['workloads', one.vmid, 'devices', id]), { dialog, done, topics: ['workloads'] }),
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

/** The memory of a machine with folders is of another kind from its start on. */
const whenStopped = (one) => (one.status === 'stopped' ? {} : { disabled: true, title: t('stop-first') });

/** The file systems of containers and stacks belong to the host, which cannot enlarge them in use. */
const needsStop = (one) => (one.vm || one.status === 'stopped' ? {} : { disabled: true, title: t('grow-stopped') });

/**
 * Entries of a menu for everything but the most usual. `done` is called when its details have
 * changed, and `label` edits its tags and notes.
 */
export function furtherActions(drawn, label, done, gone) {
  if (!session.canOperate) return [];
  // A menu opens long after its row was drawn, and a row is only drawn again when the state changes.
  const one = workload(drawn.vmid) ?? drawn;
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
    session.isAdmin && !isTemplate(one) && { label: t('site-copy'), symbol: 'upload', run: () => copyElsewhere(one).catch((error) => announce(explain(error), { tone: 'err' })) },
    { label: t('cpu-control'), symbol: 'cpu', run: () => editCpu(one, done) },
    one.vm && { label: t('vm-folder-give'), symbol: 'folder', ...whenStopped(one), run: () => giveFolder(one, done) },
    foldersOf(one).length > 0 && { label: t('vm-folder-take'), symbol: 'folder', ...whenStopped(one), run: () => takeFolder(one, done) },
    one.vm && session.isAdmin && { label: t('device-attach'), symbol: 'plug', run: () => attachDevice(one, done) },
    one.container && session.isAdmin && { label: t('ct-usb'), symbol: 'plug', ...whenStopped(one), run: () => setUsb(one, done) },
    one.vm && session.isAdmin && devicesOf(one).length > 0 && { label: t('device-detach'), symbol: 'plug', run: () => detachDevice(one, done) },
    (isRunning(one) || one.status === 'stopped') && '-',
    isRunning(one) && { label: t(one.status === 'isolated' ? 'unisolate' : 'isolate'), symbol: 'shield-alert', danger: one.status !== 'isolated', run: () => isolate(one) },
    one.status === 'stopped' && drop,
  ];
}
