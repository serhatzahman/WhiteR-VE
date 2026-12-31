// A new virtual machine, container, or stack, with a look at what the project still has.

import { call } from '../api.js';
import { go } from '../app.js';
import { amount, facts, h, pageHead, sync, values } from '../dom.js';
import { Form, optional } from '../form.js';
import { bytes, mebibytes, mib } from '../format.js';
import { t } from '../i18n.js';
import { readTags, tagField } from '../many.js';
import { data, finished, load, need, nodes, scope } from '../store.js';
import { announce, explain, hush, operate } from '../work.js';
import { disksOf, freeNumber } from '../workload.js';

const EXAMPLE = `services:
  web:
    image: docker.io/library/nginx:stable
    restart: unless-stopped
    ports:
      - "8080:80"
`;

/** A bridge that someone has set up without WhiteR VE. */
const OTHER = '+other';

/** Files of one kind in the library, and those that can be downloaded first. */
function files(kind) {
  const stored = (data.library ?? []).filter((file) => file.kind === kind).map((file) => [file.name, file.name]);
  const offered = (data.catalog ?? []).filter((entry) => entry.kind === kind && !stored.some(([name]) => name === entry.file_name));
  return [...stored, ...offered.map((entry) => [`catalog:${entry.id}`, t('catalog-download', { name: entry.name, version: entry.version, size: bytes(entry.size_bytes) })])];
}

export function networkOptions(isVm) {
  const networks = (data.networks ?? []).map((network) => [network.name, network.description ? `${network.name} (${network.description})` : network.name]);
  // The bridges that the host has come first: on most hosts that is the network guests belong in.
  const own = (data.bridges ?? []).filter((name) => !networks.some(([known]) => known === name)).map((name) => [name, t('network-host-bridge', { name })]);
  const bridges = [...own, ...networks];
  const other = [OTHER, t('network-other')];
  return isVm ? [...bridges, ['*user', t('network-user')], ['*isolated', t('network-isolated')], other] : [...bridges, ['', t('network-isolated')], other];
}

export const poolOptions = () => (data.pools ?? []).filter((pool) => pool.online).map((pool) => [pool.name, t('pool-free', { name: pool.name, free: bytes(pool.available_bytes) })]);
export const projectOptions = () => (data.quotas ?? []).map((quota) => [quota.project_id, quota.display_name && quota.display_name !== quota.project_id ? `${quota.project_id} (${quota.display_name})` : quota.project_id]);
export const nodeOptions = () => [['', t('node-automatic')], ...nodes().filter((node) => node.online !== false && !node.maintenance_mode && !node.witness).map((node) => [node.name, node.name])];

function fields() {
  const is = (...kinds) => (values) => kinds.includes(values.kind);
  const isVmFrom = (...sources) => (values) => values.kind === 'kvm_vm' && sources.includes(values.source);
  const fromImage = isVmFrom('image');
  const hasAccount = (values) => fromImage(values) || values.kind === 'lxc_ct';
  const vlan = { type: 'number', label: 'VLAN', hint: t('vlan-hint'), optional: true, min: 1, max: 4094, wide: false };
  return [
    { name: 'kind', type: 'pills', label: t('web-kind'), options: [['kvm_vm', t('create-vm')], ['lxc_ct', t('create-ct')], ['oci_compose', t('create-stack')]] },
    { name: 'name', label: t('name'), placeholder: 'web-01', hint: t('web-name-hint'), wide: false, check: (name) => (/^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$/.test(name) ? '' : t('web-name-hint')) },
    { name: 'vmid', type: 'number', label: t('vmid'), value: freeNumber(), min: 1, wide: false },
    { name: 'project', type: 'select', label: t('project'), options: projectOptions(), value: scope.project, empty: t('projects-empty'), wide: false },
    { name: 'node', type: 'select', label: t('node'), options: nodeOptions(), optional: true, wide: false },
    { name: 'source', type: 'pills', label: t('source'), options: [['image', t('source-image')], ['iso', t('source-iso')], ['empty', t('source-empty')]], when: is('kvm_vm') },
    { name: 'image', type: 'select', label: t('source-image-file'), hint: t('catalog-hint'), options: files('image'), when: fromImage },
    { name: 'iso', type: 'select', label: t('source-iso-file'), hint: t('catalog-hint'), options: files('iso'), when: isVmFrom('iso') },
    { name: 'guest', type: 'pills', label: t('guest-system'), options: [['linux', 'Linux'], ['windows', 'Windows']], when: is('kvm_vm') },
    { name: 'drivers', type: 'select', label: t('driver-iso'), options: [['', t('none')], ...files('iso')], optional: true, when: (values) => values.kind === 'kvm_vm' && values.guest === 'windows' },
    { name: 'template', type: 'select', label: t('template-system'), hint: t('catalog-hint'), options: files('container_template'), when: is('lxc_ct') },
    { name: 'compose', type: 'area', label: 'Compose', rows: 10, value: EXAMPLE, when: is('oci_compose') },
    { name: 'vcpus', type: 'number', label: t('vcpus'), value: 2, min: 1, max: 1024, wide: false },
    { name: 'memory', type: 'number', label: t('web-memory-mb'), value: 2048, min: 128, wide: false },
    { name: 'disk', type: 'number', label: t('disk-gib'), value: 20, min: 1, wide: false },
    { name: 'pool', type: 'select', label: t('storage-pool'), options: poolOptions(), empty: t('pools-empty'), wide: false },
    { name: 'bridge', type: 'select', label: t('network'), options: networkOptions(true), when: is('kvm_vm'), wide: false },
    { name: 'nic', type: 'select', label: t('network'), options: networkOptions(false), optional: true, when: is('lxc_ct'), wide: false },
    { name: 'other', label: t('bridge'), placeholder: 'br0', mono: true, wide: false, when: (values) => (values.kind === 'kvm_vm' && values.bridge === OTHER) || (values.kind === 'lxc_ct' && values.nic === OTHER) },
    { ...vlan, name: 'vlan', when: (values) => (values.kind === 'kvm_vm' && !values.bridge.startsWith('*')) || (values.kind === 'lxc_ct' && values.nic !== '') },
    { name: 'user', label: t('guest-user'), hint: t('guest-user-hint'), value: 'whiter', when: fromImage, wide: false },
    { name: 'password', type: 'password', label: t('password'), hint: t('app-password-hint'), optional: true, when: hasAccount, wide: false, check: (password, values) => (fromImage(values) && !password && !values.keys ? t('access-missing') : '') },
    { name: 'keys', type: 'area', label: t('ssh-keys'), placeholder: 'ssh-ed25519 AAAA...', hint: t('secret-public-key-hint'), rows: 2, optional: true, when: hasAccount },
    { name: 'vtpm', type: 'toggle', label: t('vtpm'), when: is('kvm_vm') },
    { name: 'nesting', type: 'toggle', label: t('nesting'), value: true, when: is('lxc_ct') },
    { name: 'encrypt', type: 'toggle', label: t('encrypt-disks') },
    tagField(),
    { name: 'start', type: 'toggle', label: t('start-now'), value: true },
  ];
}

/** Name of a file, after downloading it if it is only offered. */
async function fetched(choice) {
  if (!choice.startsWith('catalog:')) return choice;
  const id = choice.slice('catalog:'.length);
  const entry = data.catalog.find((one) => one.id === id);
  announce(`${t('job-download', { name: entry.name })}: ${t('job-working')}`, { tone: 'warn' });
  const task = await call('POST', ['catalog', id, 'download']);
  load('tasks');
  if (task?.id) await finished(task);
  load('library');
  return entry.file_name;
}

async function description(values) {
  const root = { size_gib: values.disk, pool: values.pool, encrypted: values.encrypt };
  const vlan = optional(values.vlan);
  const body = {
    vmid: values.vmid,
    project_id: values.project,
    name: values.name,
    kind: values.kind,
    node: optional(values.node),
    vcpus: values.vcpus,
    memory: { value: values.memory, unit: 'MB' },
    auto_start: values.start,
    labels: { tags: readTags(values.tags) },
  };
  if (values.kind === 'oci_compose') return { ...body, stack: { compose: `${values.compose}\n`, disk: root } };
  const keys = values.keys.split('\n').map((key) => key.trim()).filter(Boolean);
  const setup = {};
  if (values.kind === 'kvm_vm') {
    const { source } = values;
    const bridge = values.bridge === OTHER ? values.other : values.bridge;
    const image = source === 'image' ? await fetched(values.image) : null;
    const iso = source === 'iso' ? await fetched(values.iso) : null;
    const isWindows = values.guest === 'windows';
    const drivers = isWindows && values.drivers ? await fetched(values.drivers) : null;
    const network = bridge.startsWith('*') ? { mode: bridge.slice(1) } : { mode: 'bridge', bridge, vlan };
    body.shielded_vtpm = values.vtpm;
    body.vm = {
      guest_os: values.guest,
      encrypt_disks: values.encrypt,
      devices: [{ type: 'disk', size_gib: values.disk, pool: values.pool, source_image: image }, { type: 'nic', network }],
      install_iso: iso,
      driver_iso: drivers,
    };
    if (source !== 'image') return body;
    setup.admin_user = values.user;
  } else {
    body.container = { template: await fetched(values.template), disk: root, nics: values.nic ? [{ bridge: values.nic === OTHER ? values.other : values.nic, vlan }] : [], nesting: values.nesting };
  }
  if (values.password) {
    // Provisioning only takes passwords that are in the vault.
    const secret = await call('POST', ['vault'], { body: { project_id: values.project, name: `${values.name}-${values.vmid}`, kind: 'guest_password', secret_value: values.password } });
    setup.password_secret_id = secret.id;
  }
  if (keys.length) setup.ssh_authorized_keys = keys;
  if (values.password || keys.length) body.provisioning = setup;
  return body;
}

function build() {
  const back = () => go(['overview']);
  const problem = h('div', { class: 'form-error', role: 'alert', hidden: true });
  const holder = h('div');
  const preview = h('div');
  const submit = h('button', { type: 'submit', class: 'btn btn-main' }, t('create'));
  let form = null;
  let isEmpty = true;
  let seen = '';

  function look() {
    if (!form) return;
    const values = form.values();
    const quota = (data.quotas ?? []).find((one) => one.project_id === values.project);
    const own = (data.workloads ?? []).filter((one) => one.project_id === values.project);
    const sum = (pick) => own.reduce((total, one) => total + pick(one), 0);
    const line = (name, used, most, show) => amount(name, `${show(used)} / ${show(most)}`, most ? (used / most) * 100 : 0, { tone: used > most ? 'err' : '' });
    sync(preview, quota && [
      h('dl', { class: 'amounts' },
        line('vCPU', sum((one) => one.vcpus) + (values.vcpus || 0), quota.max_vcpus, String),
        line(t('memory'), sum((one) => mib(one.memory)) + (values.memory || 0), quota.max_memory_mib, mebibytes),
        line(t('disk-gib'), sum((one) => disksOf(one).reduce((total, disk) => total + disk.size_gib, 0)) + (values.disk || 0), quota.max_storage_gib, String)),
      h('h3', null, t('network')),
      facts([[t('quota-vlans'), quota.allowed_vlans.join(', ') || t('none')]]),
    ]);
  }

  const reset = () => {
    form = new Form(fields(), () => {
      isEmpty = false;
      look();
    });
    holder.replaceChildren(form.element);
    look();
  };

  const onsubmit = async (event) => {
    event.preventDefault();
    const values = form.check();
    if (!values) return;
    submit.disabled = true;
    problem.hidden = true;
    const label = `${t('create')}: ${values.name}`;
    let body = null;
    // Getting files and asking the server can take a while, and the form says nothing meanwhile.
    announce(`${label}: ${t('job-working')}`, { tone: 'warn' });
    try {
      body = await description(values);
      await operate(label, () => call('POST', ['workloads'], { body }), {
        topics: ['workloads', 'pools', 'quotas'],
        // The form stays until the server has accepted it.
        dialog: { close: () => {
          isEmpty = true;
          back();
        } },
      });
    } catch (error) {
      hush();
      problem.textContent = explain(error);
      problem.hidden = false;
      problem.scrollIntoView({ block: 'center' });
    }
    // The server has read the password by now, and nothing else needs this copy of it.
    const copy = body?.provisioning?.password_secret_id;
    if (copy) call('DELETE', ['vault', copy]).catch(() => {});
    submit.disabled = false;
  };

  const element = h('div', { class: 'view' }, pageHead(t('web-new-workload')),
    h('div', { class: 'columns wide-first' },
      h('form', { class: 'card form-stack', novalidate: true, onsubmit }, problem, holder, h('div', { class: 'sheet-actions' }, submit, h('button', { type: 'button', class: 'btn', onclick: back }, t('cancel')))),
      values(t('web-quota-preview'), preview, h('p', { class: 'hint' }, t('web-quota-note')))));

  return {
    element,
    shown() {
      load('library', 'catalog', 'networks', 'bridges', 'pools', 'quotas');
      if (isEmpty) reset();
    },
    update() {
      need('library', 'catalog', 'networks', 'bridges');
      // What can be chosen may only be known now. A form that someone has begun stays as it is.
      const known = JSON.stringify([files('image'), files('iso'), files('container_template'), networkOptions(true), projectOptions(), poolOptions().map(([name]) => name), nodeOptions()]);
      if (isEmpty && known !== seen) {
        seen = known;
        reset();
      }
      look();
    },
  };
}

export default { build };
