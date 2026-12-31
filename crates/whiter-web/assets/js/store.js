// What the server has told so far, and who wants to know when it changes.

import { call, get, session, socket } from './api.js';

/** Asks every host that answers. */
async function ofHosts(path) {
  await running.get('cluster');
  const names = nodes().filter((node) => node.online !== false).map((node) => node.name);
  const ask = (node) => get(path, {}, node).then((answer) => ({ node, ...answer }));
  if (names.length < 2) return [await ask(names[0])];
  return Promise.all(names.map((node) => ask(node).catch((error) => ({ node, problem: error.message }))));
}

/** The same for answers that are lists. Every entry says which host it is from. */
async function listsOfHosts(path) {
  await running.get('cluster');
  const names = nodes().filter((node) => node.online !== false).map((node) => node.name);
  // Before the cluster is known, the host that serves this page answers for itself.
  const found = await Promise.all((names.length ? names : [undefined]).map((node) => get(path, {}, node).then((entries) => entries.map((entry) => ({ ...entry, node })))));
  return found.flat();
}

const LOADERS = {
  health: () => get(['health']),
  cluster: () => get(['cluster']),
  workloads: () => get(['workloads']),
  pools: () => get(['storage', 'pools']),
  quotas: () => get(['quotas']),
  networks: () => get(['networks']),
  bridges: () => get(['host', 'bridges']),
  addresses: async () => Object.assign({}, ...(await ofHosts(['workloads', 'addresses'])).map(({ node, problem, ...found }) => found)),
  spareDisks: async () => {
    await running.get('cluster');
    const names = nodes().filter((node) => node.online !== false).map((node) => node.name);
    // Before the cluster is known, the host that serves this page answers for itself.
    const found = await Promise.all((names.length ? names : [undefined]).map((node) => get(['host', 'disks'], {}, node).then((disks) => disks.map((disk) => ({ ...disk, node })))));
    return found.flat();
  },
  webAccess: () => get(['web', 'access']),
  tunnels: () => get(['wireguard']),
  tailnet: () => get(['tailscale']),
  routes: () => get(['proxy', 'routes']),
  tokens: () => get(['auth', 'tokens']),
  approvals: () => get(['jit', 'requests']),
  notices: () => get(['notices']),
  tasks: () => get(['tasks']),
  apps: () => get(['apps']),
  installed: () => get(['apps', 'installed']),
  appUpdates: () => get(['apps', 'updates']),
  library: () => get(['library']),
  catalog: () => get(['catalog']),
  secrets: () => get(['vault']),
  shares: () => get(['shares']),
  shareAccounts: () => get(['share-accounts']),
  users: () => get(['auth', 'users']),
  sso: () => get(['auth', 'sso', 'settings']),
  ssoLinks: () => get(['auth', 'sso', 'links']),
  passkeys: () => get(['auth', 'passkeys']),
  ssoOffer: () => get(['auth', 'sso']),
  alerts: () => get(['alerts']),
  mail: () => get(['notices', 'mail']),
  updates: () => ofHosts(['host', 'update']),
  ups: () => ofHosts(['host', 'ups']),
  energy: () => get(['cluster', 'energy']),
  hostHealth: () => get(['host', 'health']),
  repositories: () => get(['backup', 'repositories']),
  plans: () => get(['backup', 'plans']),
  recoveries: () => get(['backup', 'recoveries']),
  protection: () => get(['backup', 'protection']),
  directory: () => get(['auth', 'directory']),
  syslog: () => get(['syslog']),
  rolling: () => get(['cluster', 'update']),
  checkups: () => ofHosts(['host', 'checkup']),
  hostPools: () => listsOfHosts(['host', 'pools']),
  systemUpdates: () => ofHosts(['host', 'system-updates']),
  // Hosts whose system is not on ZFS have no copies of it.
  bootEnvironments: async () => {
    await running.get('cluster');
    const names = nodes().filter((node) => node.online !== false).map((node) => node.name);
    const found = await Promise.all((names.length ? names : [undefined]).map((node) => get(['host', 'boot-environments'], {}, node).then((copies) => copies.map((copy) => ({ ...copy, node })), () => [])));
    return found.flat();
  },
  netFolders: () => listsOfHosts(['host', 'network-folders']),
  iscsi: () => ofHosts(['host', 'iscsi']),
  uplinks: () => ofHosts(['host', 'uplink']),
  deleted: () => get(['workloads', 'deleted']),
  recoveryPlans: () => get(['replication', 'plans']),
  replicas: () => get(['replication', 'replicas']),
  replicationSites: () => get(['replication', 'sites']),
  replicationSources: () => get(['replication', 'sources']),
  computers: () => get(['computers']),
  computerSettings: () => get(['computers', 'settings']),
};

const POLL = 15000;
const TASK_POLL = 2000;
const LIVE_POINTS = 90;

/** By topic. `undefined` has not been asked for, and `null` is not available to this account. */
export const data = {};
/** By topic, why it could not be loaded. */
export const errors = {};
/** Latest measurements by the number of a workload. */
export const usage = new Map();
/** Measurements since the page was opened: of all hosts, and by the number of a workload. */
export const live = [];
export const liveOf = new Map();
export const link = { state: 'connecting' };
/** Which project all views are about, and what the field at the top looks for. Empty means all of them. */
export const scope = { project: '', search: '' };

const listeners = new Set();
let isScheduled = false;

export function subscribe(listener) {
  listeners.add(listener);
}

/** Tells everyone once, no matter how much has changed at the same time. */
export function changed() {
  if (isScheduled) return;
  isScheduled = true;
  requestAnimationFrame(() => {
    isScheduled = false;
    for (const listener of listeners) listener();
  });
}

const running = new Map();

export function load(...topics) {
  return Promise.all(topics.map((topic) => {
    // A request that is under way may miss what has just changed.
    const before = running.get(topic) ?? Promise.resolve();
    const loading = before.then(async () => {
      const owner = session.current;
      if (!owner) return;
      try {
        const answer = await LOADERS[topic]();
        if (session.current !== owner) return;
        data[topic] = answer;
        delete errors[topic];
      } catch (error) {
        if (session.current !== owner) return;
        // What was known is better than nothing while the connection is interrupted.
        if (error.status) data[topic] = null;
        errors[topic] = error;
      }
      changed();
    });
    running.set(topic, loading);
    loading.finally(() => running.get(topic) === loading && running.delete(topic));
    return loading;
  }));
}

/** Loads what nobody has asked for yet. */
export function need(...topics) {
  const missing = topics.filter((topic) => data[topic] === undefined && !running.has(topic) && !errors[topic]);
  if (missing.length) load(...missing);
}

const later = new Map();

function loadSoon(...topics) {
  for (const topic of topics) {
    if (later.has(topic)) continue;
    later.set(topic, setTimeout(() => {
      later.delete(topic);
      load(topic);
    }, 400));
  }
}

export const nodes = () => data.cluster?.nodes ?? [];
/** Those of the project that has been chosen. */
export const inScope = () => (data.workloads ?? []).filter((one) => !scope.project || one.project_id === scope.project);
export const workload = (vmid) => (data.workloads ?? []).find((one) => one.vmid === Number(vmid));

function keep(points, point) {
  points.push(point);
  points.splice(0, Math.max(0, points.length - LIVE_POINTS));
}

function receive(event) {
  switch (event.type) {
    case 'cluster_snapshot': {
      if (data.cluster) {
        const known = new Map(data.cluster.nodes.map((node) => [node.name, node]));
        data.cluster.nodes = event.nodes.map((node) => ({ ...known.get(node.name), ...node }));
      }
      usage.clear();
      const at = Date.parse(event.timestamp_utc);
      for (const one of event.usage ?? []) {
        usage.set(one.vmid, one);
        if (!liveOf.has(one.vmid)) liveOf.set(one.vmid, []);
        keep(liveOf.get(one.vmid), { at, cpu: one.cpu_pct, memory: one.memory_mib });
      }
      const count = Math.max(1, event.nodes.length);
      keep(live, {
        at,
        cpu: event.nodes.reduce((sum, node) => sum + node.cpu_usage_pct, 0) / count,
        memory: event.nodes.reduce((sum, node) => sum + node.memory_used_mib, 0),
        disk: event.nodes.reduce((sum, node) => sum + (node.disk_iops ?? 0), 0),
      });
      changed();
      break;
    }
    case 'workload_state_changed': {
      const known = workload(event.vmid);
      if (known) known.status = event.status;
      changed();
      loadSoon('workloads');
      break;
    }
    case 'workload_created':
    case 'workload_deleted':
      loadSoon('workloads', 'installed', 'quotas');
      break;
    case 'notice_added':
      loadSoon('notices', 'approvals');
      if (data.appUpdates) loadSoon('appUpdates');
      break;
    case 'audit_appended':
      if (event.action.startsWith('jit.')) loadSoon('approvals');
      else loadSoon('tasks');
      break;
    default:
  }
}

let connection = 0;
let websocket = null;

function setLink(state) {
  link.state = state;
  changed();
}

async function follow(own) {
  let wait = 1000;
  while (own === connection && session.current) {
    try {
      const { ticket } = await call('POST', ['ws', 'ticket']);
      if (own !== connection) return;
      websocket = new WebSocket(socket('ws', ticket));
      await new Promise((resolve) => {
        websocket.onopen = () => {
          wait = 1000;
          setLink('connected');
        };
        websocket.onmessage = (message) => receive(JSON.parse(message.data));
        websocket.onclose = resolve;
      });
    } catch {
      // The next attempt shows whether it is over.
    }
    if (own !== connection) return;
    setLink('disconnected');
    await new Promise((resolve) => setTimeout(resolve, wait));
    wait = Math.min(wait * 2, 15000);
    if (own === connection && session.current) load('workloads', 'cluster');
  }
}

const loops = [];

export function begin() {
  end();
  follow(connection);
  load('health', 'cluster', 'workloads', 'quotas', 'pools', 'approvals', 'notices', 'tasks', 'addresses');
  loops.push(setInterval(() => {
    if (!document.hidden) load('approvals', 'tasks', 'addresses');
    // What takes hours and has no task: hosts that are updated in turn, and disks that are read through.
    if (data.rolling?.plan && !data.rolling.plan.finished_utc) load('rolling', 'updates');
    if ((data.hostPools ?? []).some((pool) => pool.scan?.running)) load('hostPools');
  }, POLL));
  loops.push(setInterval(() => {
    if ((data.tasks ?? []).some((task) => task.state === 'running')) load('tasks');
  }, TASK_POLL));
}

/** Forgets everything, so that the next account does not see it. */
export function end() {
  connection += 1;
  websocket?.close();
  websocket = null;
  loops.splice(0).forEach(clearInterval);
  for (const known of [data, errors]) for (const topic of Object.keys(known)) delete known[topic];
  usage.clear();
  live.splice(0);
  liveOf.clear();
  link.state = 'connecting';
  scope.project = '';
}

/** Waits until something long has ended, and fails if it has failed. */
export async function finished(task) {
  while (task.state === 'running') {
    await new Promise((resolve) => setTimeout(resolve, TASK_POLL));
    task = await get(['tasks', task.id]);
  }
  if (task.state === 'failed') throw new Error(task.error ?? '');
  return task;
}
