// How full the storage is, files for new workloads, and folders that programs and people share.

import { call, get, session, upload } from '../api.js';
import { address } from '../app.js';
import { bars, chart } from '../chart.js';
import { button, h, heading, icon, list, menu, meter, rowOf, segments, state } from '../dom.js';
import { SOON, bytes, forecast } from '../format.js';
import { t } from '../i18n.js';
import { changed, data, inScope, load, nodes, scope, workload } from '../store.js';
import { announce, ask, explain, operate } from '../work.js';
import { projectOptions } from './create.js';
import { disksOf } from '../workload.js';
import { counted, drop, nothing, removal, tabbed, titled } from './tabbed.js';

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
  const head = h('div', { class: 'pool-head' }, h('h3', null, pool.name), !pool.online && state(['err', t('node-offline')]), h('span', { class: 'detail' }, pool.kind));
  if (!pool.online) return h('section', { class: 'pool', 'aria-label': pool.name }, head);
  const used = pool.total_bytes - pool.available_bytes;
  const share = (used / pool.total_bytes) * 100;
  const [words] = forecast(pool);
  const { full_in_days: days, bytes_per_day: change } = pool.forecast ?? {};
  const isSoon = Number.isFinite(days) && days <= SOON;
  const line = chart({ label: t('pool-stored'), show: bytes, most: pool.total_bytes, about: t(RANGES[range]) });
  const points = past.pools[pool.name];
  line.update(points ?? [], t(points ? 'history-empty' : 'loading'));
  const [amount, unit] = bytes(used).split(' ');
  const said = [words, Number.isFinite(days) && change > 0 && t('forecast-rate', { size: bytes(change) })].filter(Boolean).join('. ');
  return h('section', { class: 'pool', 'aria-label': pool.name }, head,
    h('p', { class: 'pool-size' }, amount, ' ', h('small', null, t('web-pool-of', { unit, total: bytes(pool.total_bytes) }))),
    meter(share, isSoon || share > 85 ? 'warn' : ''),
    line.element,
    h('p', { class: `pool-foot ${isSoon ? 'warn' : pool.forecast ? 'ok' : ''}` }, icon(isSoon ? 'triangle-alert' : pool.forecast ? 'circle-check' : 'info'), h('span', null, said)));
}

/** What a disk is, so that the right one gets chosen. */
const describeDisk = (disk) => [nodes().length > 1 && disk.node, `${disk.name}: ${disk.model || t(disk.rotational ? 'disk-rotational' : 'disk-solid')}`, bytes(disk.size_bytes), disk.content || t('disk-blank')].filter(Boolean).join(', ');

/** Makes a storage pool out of a whole disk that nothing uses. */
async function addDisk() {
  await load('spareDisks');
  const disks = data.spareDisks ?? [];
  const chosen = (at) => disks[Number(at)];
  ask({
    title: t('pool-add-title'),
    note: t('pool-add-note'),
    submit: t('pool-add'),
    danger: true,
    fields: [
      { name: 'disk', type: 'select', label: t('web-disk'), options: disks.map((disk, at) => [String(at), describeDisk(disk)]), empty: t('disks-none'), check: (at, values) => (chosen(at)?.content && !values.erase ? t('disk-erase-needed') : '') },
      { name: 'name', label: t('name'), placeholder: 'tank', hint: t('pool-name-hint'), mono: true, check: (name) => (/^[a-z][a-z0-9-]*$/.test(name) ? '' : t('pool-name-hint')) },
      { name: 'erase', type: 'toggle', label: t('disk-erase'), hint: t('disk-erase-hint'), when: (values) => Boolean(chosen(values.disk)?.content) },
    ],
    run({ disk, name, erase }, dialog) {
      const { id, node } = chosen(disk);
      return operate(t('job-add-pool', { name }), () => call('POST', ['host', 'pools'], { body: { name, disk: id, erase }, node }), {
        dialog,
        done() {
          announce(t('pool-added', { name }), { tone: 'warn' });
          // The service is away for a few seconds, and knows the pool when it is back.
          for (const wait of [6000, 15000]) setTimeout(() => load('pools', 'spareDisks'), wait);
        },
      });
    },
  });
}

/** The workloads whose disks are the largest. */
function largest() {
  const sized = inScope().filter((one) => !one.vm?.template)
    .map((one) => [one, disksOf(one).reduce((sum, disk) => sum + (disk.size_gib ?? 0), 0)])
    .filter(([, size]) => size > 0).sort((a, b) => b[1] - a[1]).slice(0, 6);
  if (!sized.length) return null;
  const [[, most]] = sized;
  const entries = sized.map(([one, size]) => ({ name: one.name, href: address('workload', one.vmid), share: (size / most) * 100, value: bytes(size * GIB) }));
  return [heading(counted(t('web-largest'), t('web-largest-about'))), h('div', { class: 'card pad' }, bars(t('web-largest'), entries))];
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
    heading(counted(t('storage-pools'), known.length > 0 && t('web-pools-count', { count: known.length })), session.isAdmin && button(t('pool-add'), addDisk, { symbol: 'plus' }), ranges),
    known.length ? h('div', { class: 'columns' }, known.map(poolCard)) : h('div', { class: 'line-list' }, h('p', { class: 'empty' }, nothing('pools', 'pools-empty'))),
    largest(),
  ];
}

function verdict() {
  const known = (data.pools ?? []).filter((pool) => pool.online);
  if (!known.length) return [t('web-tab-storage')];
  const total = known.reduce((sum, pool) => sum + pool.total_bytes, 0);
  const free = known.reduce((sum, pool) => sum + pool.available_bytes, 0);
  const lost = (data.pools ?? []).filter((pool) => !pool.online).map((pool) => pool.name);
  const [soon] = known.filter((pool) => Number.isFinite(pool.forecast?.full_in_days) && pool.forecast.full_in_days <= SOON).sort((a, b) => a.forecast.full_in_days - b.forecast.full_in_days);
  const about = lost.length ? t('web-pools-lost', { names: lost.join(', ') }) : soon ? t('web-pool-fills', { name: soon.name, days: Math.max(1, soon.forecast.full_in_days) }) : t('web-pools-fine');
  return [t('web-storage-verdict', { used: bytes(total - free), total: bytes(total) }), about];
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

const FILE_SYMBOLS = { image: 'hard-drive', iso: 'download', container_template: 'container', container_image: 'layers' };

function files() {
  const stored = (data.library ?? []).filter((file) => KINDS[file.kind]);
  const names = new Set(stored.map((file) => file.name));
  const offers = (data.catalog ?? []).filter((entry) => !names.has(entry.file_name));
  const download = (entry) => operate(t('job-download', { name: entry.name }), () => call('POST', ['catalog', entry.id, 'download']), { topics: ['library'] });
  const size = (value) => value > 0 && h('span', { class: 'figure' }, bytes(value));
  return [
    heading(counted(t('web-files'), stored.length > 0 && t('web-files-count', { count: stored.length })), session.isAdmin && button(t('upload'), add, { symbol: 'upload' })),
    h('p', { class: 'note' }, t('web-files-note')),
    list(stored.map((file) => rowOf(FILE_SYMBOLS[file.kind], file.name, t(KINDS[file.kind]), size(file.size_bytes), session.isAdmin && removal(file.name, ['library', file.kind, file.name], ['library']))), nothing('library', 'library-empty')),
    offers.length > 0 && [
      heading(t('catalog')),
      h('p', { class: 'note' }, t('catalog-hint')),
      list(offers.map((entry) => rowOf('download', `${entry.name} ${entry.version}`, t(KINDS[entry.kind] ?? 'file'), size(entry.size_bytes), session.isAdmin && button(t('download'), () => download(entry)))), ''),
    ],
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
  return rowOf('folder', titled(share.accounts.length ? 'ok' : 'muted', share.name, t(share.accounts.length ? 'share-is-drive' : 'share-internal')), [
    [share.path, share.project_id, nodes().length > 1 && share.node].filter(Boolean).join(', '),
    share.accounts.length > 0 && h('div', { class: 'detail' }, h('span', { class: 'mono' }, driveOf(share)), `, ${people}`),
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

const accountRow = (account) => rowOf('users', account.name, nodes().length > 1 ? account.node : null,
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
    extra: () => [range, past.range, Object.values(past.pools).map((points) => [points.length, points.at(-1)?.at]), inScope().map((one) => [one.vmid, one.name, disksOf(one).map((disk) => disk.size_gib)])],
    show: pools,
  },
  files: { label: 'web-files', topics: ['library', 'catalog'], show: files },
  shares: {
    label: 'shares',
    topics: ['shares', 'shareAccounts'],
    extra: () => [data.workloads?.length, nodes().length],
    show: () => {
      const own = (data.shares ?? []).filter((share) => !scope.project || share.project_id === scope.project);
      return [
        heading(counted(t('shares'), own.length > 0 && t('web-shares-count', { count: own.length })), session.isAdmin && button(t('share-add'), addShare, { symbol: 'plus' })),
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

export default { ...tabbed('storage', 'web-tab-storage', PARTS, { verdict }), topics: ['pools', 'library', 'catalog', 'shares', 'shareAccounts'] };
