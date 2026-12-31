// Storage of other computers: folders that a host mounts over NFS or SMB, and disks that it
// reaches over iSCSI.

import { call } from '../api.js';
import { button, h, heading, list, rowOf } from '../dom.js';
import { bytes } from '../format.js';
import { t } from '../i18n.js';
import { data, load, nodes } from '../store.js';
import { announce, ask, operate } from '../work.js';
import { counted, drop, nothing, problem, titled } from './tabbed.js';

const TOPICS = ['netFolders', 'iscsi'];
const NAME = /^[a-z][a-z0-9-]{0,15}$/;

/** Hosts that can hold storage. A witness holds none. */
const hosts = () => nodes().filter((node) => node.online !== false && !node.witness).map((node) => node.name);
const hostField = () => (hosts().length > 1 ? [{ name: 'node', type: 'select', label: t('node'), options: hosts().map((name) => [name, name]) }] : []);
const sourceOf = (folder) => (folder.kind === 'nfs' ? `${folder.server}:${folder.path}` : `//${folder.server}/${folder.path}`);
/** The service is away for a few seconds after a new pool, and knows it when it is back. */
const lookAgain = () => [6000, 15000].forEach((wait) => setTimeout(() => load('pools', ...TOPICS), wait));

function addFolder() {
  const isShare = (values) => values.kind === 'smb';
  ask({
    title: t('folder-add-title'),
    note: t('folder-add-note'),
    submit: t('folder-add'),
    fields: [
      ...hostField(),
      { name: 'kind', type: 'select', label: t('folder-kind'), options: [['nfs', t('folder-kind-nfs')], ['smb', t('folder-kind-smb')]] },
      { name: 'server', label: t('folder-server'), placeholder: '192.168.1.20', hint: t('folder-server-hint'), mono: true },
      { name: 'path', label: t('folder-path'), placeholder: '/volume1/machines', hint: t('folder-path-hint'), mono: true, check: (path, values) => (isShare(values) === path.startsWith('/') ? t('folder-path-hint') : '') },
      { name: 'name', label: t('name'), placeholder: 'nas', hint: t('folder-name-hint'), mono: true, check: (name) => (NAME.test(name) ? '' : t('folder-name-hint')) },
      { name: 'username', label: t('username'), hint: t('folder-account-hint'), optional: true, when: isShare },
      { name: 'password', type: 'password', label: t('password'), autocomplete: 'off', when: (values) => isShare(values) && values.username !== '' },
      { name: 'pool', type: 'toggle', label: t('folder-pool'), hint: t('folder-pool-hint') },
      { name: 'shared', type: 'toggle', label: t('folder-shared'), hint: t('folder-shared-hint'), when: (values) => values.pool && hosts().length > 1 },
    ],
    run({ node, kind, server, path, name, username, password, pool, shared }, dialog) {
      const hasAccount = kind === 'smb' && username !== '';
      const body = { name, kind, server, path, username: hasAccount ? username : null, password: hasAccount ? password : null, pool, shared: pool && shared && hosts().length > 1 };
      return operate(t('job-add-folder', { name }), () => call('POST', ['host', 'network-folders'], { body, node }), {
        dialog,
        topics: TOPICS,
        done() {
          if (!pool) return;
          announce(t('pool-added', { name }), { tone: 'warn' });
          lookAgain();
        },
      });
    },
  });
}

function folderRow(folder) {
  const name = [nodes().length > 1 && folder.node, folder.name].filter(Boolean).join(' / ');
  const space = folder.connected && folder.total_bytes > 0 && t('folder-free', { free: bytes(folder.free_bytes), size: bytes(folder.total_bytes) });
  return rowOf('folder', titled(folder.connected ? 'ok' : 'err', name, t(folder.connected ? 'connected' : 'folder-away')), [
    [t(folder.kind === 'nfs' ? 'folder-kind-nfs' : 'folder-kind-smb'), space].filter(Boolean).join(', '),
    h('div', { class: 'detail' }, h('span', { class: 'mono' }, sourceOf(folder)), ' ', t('folder-at'), ' ', h('span', { class: 'mono' }, folder.directory)),
    !folder.connected && problem(t('folder-away-note')),
  ], button(t('remove'), () => drop(folder.name, ['host', 'network-folders', folder.name], TOPICS, t('folder-remove-note'), { node: folder.node }), { kind: 'btn btn-ghost' }));
}

/** Asks for the account only if the server wants one, which it says by refusing. */
function logIn(node, portal, targets) {
  const label = t('iscsi-login-title');
  ask({
    title: label,
    note: t('iscsi-login-note'),
    submit: t('iscsi-login'),
    fields: [
      { name: 'target', type: 'select', label: t('iscsi-target'), options: targets.map((one) => [one.target, one.target]), empty: t('iscsi-none-offered') },
      { name: 'username', label: t('username'), hint: t('iscsi-account-hint'), optional: true },
      { name: 'password', type: 'password', label: t('password'), autocomplete: 'off', hint: t('iscsi-password-hint'), when: (values) => values.username !== '' },
    ],
    run({ target, username, password }, dialog) {
      const body = { portal, target, username: username || null, password: username ? password : null };
      return operate(label, () => call('POST', ['host', 'iscsi', 'sessions'], { body, node }), {
        dialog,
        topics: [...TOPICS, 'spareDisks'],
        done: (session) => announce(t(session?.disks?.length ? 'iscsi-arrived' : 'iscsi-no-disk'), { tone: session?.disks?.length ? 'ok' : 'warn' }),
      });
    },
  });
}

function connect() {
  ask({
    title: t('iscsi-add-title'),
    note: t('iscsi-add-note'),
    submit: t('iscsi-search'),
    fields: [
      ...hostField(),
      { name: 'portal', label: t('folder-server'), placeholder: '192.168.1.20', hint: t('iscsi-portal-hint'), mono: true },
    ],
    async run({ node, portal }, dialog) {
      // An error stays in this dialog, so that the address can be corrected.
      const targets = await call('POST', ['host', 'iscsi', 'discover'], { body: { portal }, node });
      dialog.close();
      logIn(node, portal, targets);
    },
  });
}

function logOut(host, session) {
  const label = t('iscsi-logout-title', { name: session.target });
  ask({
    title: label,
    note: t('iscsi-logout-note'),
    submit: t('iscsi-logout'),
    danger: true,
    run: (_, dialog) => operate(label, () => call('DELETE', ['host', 'iscsi', 'sessions'], { query: { portal: session.portal, target: session.target }, node: host.node }), { dialog, topics: [...TOPICS, 'spareDisks'] }),
  });
}

const sessionRow = (host, session) => rowOf('hard-drive', titled(session.disks.length ? 'ok' : 'warn', session.target, t(session.disks.length ? 'connected' : 'iscsi-no-disk-short')), [
  [nodes().length > 1 && host.node, session.portal].filter(Boolean).join(', '),
  session.disks.length > 0 && h('div', { class: 'detail mono' }, session.disks.join(', ')),
], button(t('iscsi-logout'), () => logOut(host, session), { kind: 'btn btn-ghost' }));

/** What the server has to allow before it shows its disks. */
const initiatorLine = (host) => host.initiator && h('p', { class: 'note' }, [nodes().length > 1 && `${host.node}: `, t('iscsi-initiator'), ' ', h('span', { class: 'mono' }, host.initiator)]);

export default {
  label: 'netstore',
  topics: TOPICS,
  isFor: ({ isAdmin }) => isAdmin,
  enter: () => load(...TOPICS),
  extra: () => [nodes().length],
  show: () => {
    const folders = data.netFolders ?? [];
    const reached = (data.iscsi ?? []).filter((host) => !host.problem);
    const sessions = reached.flatMap((host) => (host.sessions ?? []).map((session) => sessionRow(host, session)));
    return [
      heading(counted(t('netstore-folders'), folders.length > 0 && t('netstore-folders-count', { count: folders.length })), button(t('folder-add'), addFolder, { symbol: 'plus' })),
      h('p', { class: 'note' }, t('netstore-folders-note')),
      list(folders.map(folderRow), nothing('netFolders', 'netstore-folders-empty')),
      heading(counted(t('netstore-iscsi'), sessions.length > 0 && t('netstore-iscsi-count', { count: sessions.length })), button(t('iscsi-add'), connect, { symbol: 'plus' })),
      h('p', { class: 'note' }, t('netstore-iscsi-note')),
      reached.map(initiatorLine),
      (data.iscsi ?? []).filter((host) => host.problem).map((host) => problem(`${host.node}: ${host.problem}`)),
      list(sessions, nothing('iscsi', 'netstore-iscsi-empty')),
    ];
  },
};
