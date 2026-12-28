// How full the storage is, files for new workloads, and folders that programs and people share.

import { call, get, session, upload } from '../api.js';
import { address } from '../app.js';
import { chart } from '../chart.js';
import { amount, button, h, heading, list, menu, row, segments, state } from '../dom.js';
import { SOON, bytes, forecast } from '../format.js';
import { t } from '../i18n.js';
import { changed, data, load, nodes, scope, workload } from '../store.js';
import { announce, ask, explain, operate } from '../work.js';
import { projectOptions } from './create.js';
import { drop, nothing, removal, tabbed, titled } from './tabbed.js';

// Pools

const RANGES = { week: 'range-week', month: 'range-month', year: 'range-year' };
const GIB = 1024 ** 3;
let range = 'month';
/** What the pools contained, by their names. */
let past = { range: null, pools: {} };

async function loadPast() {
  const mine = { range, pools: past.range === range ? past.pools : {} };
  past = mine;
  const pools = (data.pools ?? []).filter((pool) => pool.online);
  await Promise.all(pools.map(async ({ name }) => {
    const answer = await get(['storage', 'pools', name, 'history'], { range: mine.range }).catch(() => null);
    mine.pools[name] = (answer?.points ?? []).map((point) => ({ at: point.at * 1000, value: point.storage_gib * GIB }));
  }));
  if (mine === past) changed();
}

function poolCard(pool) {
  if (!pool.online) return h('section', { class: 'card' }, heading(pool.name, state(['err', t('node-offline')])));
  const used = pool.total_bytes - pool.available_bytes;
  const [words, tone] = forecast(pool);
  const { full_in_days: days, bytes_per_day: change } = pool.forecast ?? {};
  const isTight = days <= SOON || used / pool.total_bytes > 0.85;
  const line = chart({ label: t('pool-stored'), show: bytes, most: pool.total_bytes, tone: 'disk' });
  const points = past.pools[pool.name];
  line.update(points ?? [], t(points ? 'history-empty' : 'loading'));
  return h('section', { class: 'card', 'aria-label': pool.name },
    h('dl', { class: 'amounts' }, amount(pool.name, `${bytes(used)} / ${bytes(pool.total_bytes)}`, (used / pool.total_bytes) * 100, { tone: isTight ? 'warn' : '' })),
    h('p', { class: `forecast ${tone}` }, words, Number.isFinite(days) && h('span', { class: 'detail' }, t('forecast-rate', { size: bytes(change) }))),
    line.element);
}

function pools() {
  const known = data.pools ?? [];
  const missing = known.some((pool) => pool.online && !past.pools[pool.name]);
  if (past.range !== range || (missing && past.asked !== known)) {
    loadPast();
    past.asked = known;
  }
  const ranges = segments(t('range-month'), Object.entries(RANGES).map(([id, key]) => [id, t(key)]), () => range, (chosen) => {
    range = chosen;
    loadPast();
    changed();
  });
  return [
    heading(t('storage-pools'), ranges),
    h('p', { class: 'note' }, t('pools-note')),
    known.length ? h('div', { class: 'columns' }, known.map(poolCard)) : h('p', { class: 'empty' }, nothing('pools', 'pools-empty')),
  ];
}

// Files

const KINDS = { image: 'file-image', iso: 'source-iso-file', container_template: 'file-template', container_image: 'file-container-image' };

/** Most file names say what they are. */
function kindOf(name) {
  if (/\.iso$/i.test(name)) return 'iso';
  if (/\.(qcow2|img|raw|vmdk|vhdx)$/i.test(name)) return 'image';
  return /\.(tar|tar\.\w+|tgz)$/i.test(name) ? 'container_template' : 'image';
}

function pick(then) {
  const input = h('input', { type: 'file', onchange: () => input.files[0] && then(input.files[0]) });
  input.click();
}

function add() {
  pick((file) => ask({
    title: t('upload'),
    note: `${file.name}, ${bytes(file.size)}`,
    submit: t('upload'),
    fields: [
      { name: 'kind', type: 'select', label: t('file-kind'), options: Object.entries(KINDS).map(([kind, label]) => [kind, t(label)]), value: kindOf(file.name) },
      { name: 'name', label: t('name'), value: file.name.replaceAll(' ', '-'), mono: true },
      { name: 'sha256', label: 'SHA-256', hint: t('web-sha-hint'), mono: true, optional: true, check: (sum) => (!sum || /^[0-9a-f]{64}$/i.test(sum) ? '' : t('web-sha-hint')) },
    ],
    async run({ kind, name, sha256 }, dialog) {
      const label = t('web-job-upload', { name });
      const sent = upload(['library', kind, name], file, sha256 && { sha256: sha256.toLowerCase() }, (done) => {
        announce(`${label}: ${bytes(done)} / ${bytes(file.size)}`, { tone: 'warn', stop: sent.stop });
      });
      dialog.close();
      announce(`${label}: ${t('job-working')}`, { tone: 'warn', stop: sent.stop });
      try {
        await sent.finished;
        announce(`${label}: ${t('job-done')}`);
      } catch (error) {
        announce(`${label}: ${explain(error)}`, { tone: 'err' });
      }
      load('library');
    },
  }));
}

function files() {
  const stored = (data.library ?? []).filter((file) => KINDS[file.kind]);
  const names = new Set(stored.map((file) => file.name));
  const offers = (data.catalog ?? []).filter((entry) => !names.has(entry.file_name));
  const download = (entry) => operate(t('job-download', { name: entry.name }), () => call('POST', ['catalog', entry.id, 'download']), { topics: ['library'] });
  return [
    heading(t('in-library'), session.isAdmin && button(t('upload'), add, { symbol: 'upload' })),
    h('p', { class: 'note' }, t('web-files-note')),
    list(stored.map((file) => row(file.name, [[t(KINDS[file.kind]), file.size_bytes && bytes(file.size_bytes)].filter(Boolean).join(' · ')], session.isAdmin && removal(file.name, ['library', file.kind, file.name], ['library']))), nothing('library', 'library-empty')),
    heading(t('catalog')),
    h('p', { class: 'note' }, t('catalog-hint')),
    list(offers.map((entry) => row(`${entry.name} ${entry.version}`, [`${t(KINDS[entry.kind] ?? 'file')} · ${bytes(entry.size_bytes)}`], session.isAdmin && button(t('download'), () => download(entry)))), nothing('catalog', 'web-catalog-done')),
  ];
}

const accountsOf = (node) => (data.shareAccounts ?? []).filter((account) => account.node === node).map((account) => account.name);
const nodeNames = () => nodes().map((node) => node.name);

/** A single host needs no question. */
const nodeField = (name = 'node') => ({ name, type: 'select', label: t('node'), options: nodeNames().map((node) => [node, node]) });

function putShare(share, values, dialog) {
  const body = {
    project_id: values.project ?? share.project_id,
    path: values.path || share?.path || null,
    open: values.open ?? false,
    accounts: values.accounts,
    read_only: values.read_only,
  };
  const label = `${t(share ? 'share-edit' : 'share-add')}: ${values.name ?? share.name}`;
  return operate(label, () => call('PUT', ['shares', values.name ?? share.name], { body, query: { node: values.node ?? share?.node } }), { dialog, topics: ['shares'] });
}

async function addShare() {
  const [node] = nodeNames();
  const folders = await get(['host', 'folders'], {}, node).catch(() => []);
  const accounts = [...new Set((data.shareAccounts ?? []).map((account) => account.name))];
  ask({
    title: t('share-add'),
    note: t('share-note'),
    submit: t('create'),
    fields: [
      { name: 'name', label: t('name'), placeholder: 'films', hint: t('share-name-hint') },
      { name: 'project', type: 'select', label: t('project'), options: projectOptions(), value: scope.project, empty: t('projects-empty') },
      ...(nodeNames().length > 1 ? [nodeField()] : []),
      { name: 'path', label: t('share-path'), placeholder: folders[0] ? `${folders[0]}/films` : '/mnt/films', hint: t('share-path-hint'), mono: true, optional: true },
      { name: 'open', type: 'toggle', label: t('share-open'), hint: t('share-open-hint'), when: (values) => values.path !== '' },
      { name: 'accounts', type: 'many', label: t('share-accounts'), hint: t('share-accounts-hint'), options: accounts.map((name) => [name, name]), optional: true },
      { name: 'read_only', type: 'toggle', label: t('share-read-only') },
    ],
    run: (values, dialog) => putShare(null, values, dialog),
  });
}

function editShare(share) {
  ask({
    title: `${t('share-edit')}: ${share.name}`,
    submit: t('save'),
    fields: [
      { name: 'accounts', type: 'many', label: t('share-accounts'), hint: t('share-accounts-hint'), options: accountsOf(share.node).map((name) => [name, name]), value: share.accounts, optional: true },
      { name: 'read_only', type: 'toggle', label: t('share-read-only'), value: share.read_only },
    ],
    run: (values, dialog) => putShare(share, values, dialog),
  });
}

/** What people type into the explorer of Windows. */
function driveOf(share) {
  const host = nodes().length > 1 ? share.node : location.hostname;
  return `\\\\${host}\\${share.name}`;
}

function shareRow(share) {
  const users = share.used_by.map((vmid) => workload(vmid)).filter(Boolean);
  const links = users.flatMap((one, at) => [at > 0 && ', ', h('a', { href: address('workload', one.vmid) }, one.name)]);
  const people = share.accounts.length ? `${share.accounts.join(', ')}${share.read_only ? ` (${t('role-read-only')})` : ''}` : t('share-no-accounts');
  return row(titled(share.accounts.length ? 'ok' : 'muted', share.name, t(share.accounts.length ? 'share-is-drive' : 'share-internal')), [
    [share.path, share.project_id, nodes().length > 1 && share.node].filter(Boolean).join(' · '),
    share.accounts.length > 0 && h('div', { class: 'detail' }, h('span', { class: 'mono' }, driveOf(share)), ` · ${people}`),
    links.length > 0 && h('div', { class: 'detail' }, `${t('share-used-by')}: `, links),
  ], session.isAdmin && button(t('edit'), () => editShare(share)),
  session.isAdmin && menu(`${t('web-more')}: ${share.name}`, () => [
    { label: t('remove'), symbol: 'trash-2', danger: true, disabled: share.used_by.length > 0, run: () => drop(share.name, ['shares', share.name], ['shares'], t('share-remove-note'), { query: { node: share.node } }) },
  ]));
}

function setAccount(known) {
  ask({
    title: known ? `${t('change-password')}: ${known.name}` : t('share-account-add'),
    note: t('share-account-note'),
    submit: t('save'),
    fields: [
      ...(known ? [] : [{ name: 'name', label: t('username'), placeholder: 'ayse' }]),
      ...(!known && nodeNames().length > 1 ? [nodeField()] : []),
      { name: 'password', type: 'password', label: t('password'), hint: t('password-hint') },
    ],
    run({ name = known?.name, node = known?.node, password }, dialog) {
      return operate(`${t('share-account-add')}: ${name}`, () => call('PUT', ['share-accounts', name], { body: { password }, query: { node } }), { dialog, topics: ['shareAccounts'] });
    },
  });
}

const accountRow = (account) => row(account.name, nodes().length > 1 ? account.node : null,
  button(t('change-password'), () => setAccount(account)),
  removal(account.name, ['share-accounts', account.name], ['shareAccounts', 'shares'], t('share-account-remove-note'), { query: { node: account.node } }));

const PARTS = {
  pools: {
    label: 'storage-pools',
    topics: ['pools'],
    enter: () => {
      load('pools');
      loadPast();
    },
    extra: () => [range, past.range, Object.values(past.pools).map((points) => [points.length, points.at(-1)?.at])],
    show: pools,
  },
  files: { label: 'library', topics: ['library', 'catalog'], show: files },
  shares: {
    label: 'shares',
    topics: ['shares', 'shareAccounts'],
    extra: () => [data.workloads?.length, nodes().length],
    show: () => {
      const own = (data.shares ?? []).filter((share) => !scope.project || share.project_id === scope.project);
      return [
        heading(t('shares'), session.isAdmin && button(t('add'), addShare, { symbol: 'plus' })),
        h('p', { class: 'note' }, t('shares-note')),
        list(own.map(shareRow), nothing('shares', 'shares-empty')),
        session.isAdmin && [
          heading(t('share-accounts'), button(t('add'), () => setAccount(null), { symbol: 'plus' })),
          list((data.shareAccounts ?? []).map(accountRow), nothing('shareAccounts', 'share-accounts-empty')),
        ],
      ];
    },
  },
};

export default { ...tabbed('storage', 'web-tab-storage', PARTS), topics: ['pools', 'library', 'catalog', 'shares', 'shareAccounts'] };
