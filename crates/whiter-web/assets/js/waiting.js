// What waits for someone: requests to answer, and what becomes a problem if nobody acts.

import { address } from './app.js';
import { session } from './api.js';
import { button, h } from './dom.js';
import { SOON, askedAction, minutesUntil, ofBytes } from './format.js';
import { t } from './i18n.js';
import { data, inScope, nodes, workload } from './store.js';
import { request } from './work.js';

/** Targets contain ids, which tell nothing to people. */
function describeTarget(target) {
  const id = target.match(/^workload:([0-9a-f-]+)(?:\/(.*))?$/);
  const known = id && (data.workloads ?? []).find((one) => one.id === id[1]);
  if (!known) return target;
  return `${known.name} (${known.vmid})${id[2] ? `, ${id[2]}` : ''}`;
}

const answer = (ticket, verb) => request(`${t(verb)}: ${askedAction(ticket.action)}`, 'POST', ['jit', 'requests', ticket.id, verb], undefined, { topics: ['approvals'] });

export const pendingApprovals = () => (data.approvals ?? []).filter((ticket) => ticket.status === 'pending' && minutesUntil(ticket.expires_utc) > 0);

/** What a request says, and how it can be answered. Its buttons are about this request only. */
export function approvalOf(ticket) {
  const isOwn = ticket.requested_by === session.current.user.username;
  // Older servers do not say whether people may approve what they asked for.
  const own = { true: 'web-approval-own', false: 'web-approval-other' }[ticket.self_approval] ?? 'web-approval-unknown';
  const mayApprove = !isOwn || ticket.self_approval !== false;
  return {
    key: `approval ${ticket.id}`,
    tone: 'warn',
    symbol: 'shield-alert',
    title: t('web-approval', { who: ticket.requested_by, what: askedAction(ticket.action), target: describeTarget(ticket.target) }),
    detail: t(isOwn ? own : 'web-approval-cost', { minutes: minutesUntil(ticket.expires_utc) }),
    actions: session.isAdmin ? [button(t('deny'), () => answer(ticket, 'deny')), mayApprove && button(t('approve'), () => answer(ticket, 'approve'), { kind: 'btn btn-main' })] : [],
  };
}

const linkTo = (text, ...path) => h('a', { class: 'btn', key: path.join('/'), href: address(...path) }, text);

/** Everything that waits, the most urgent first. */
export function waiting() {
  const found = pendingApprovals().map(approvalOf);
  for (const node of nodes()) {
    if (node.online === false) found.push({ key: `host ${node.name}`, tone: 'err', symbol: 'server', title: t('wait-host', { host: node.name }), detail: t('wait-host-about'), actions: [linkTo(t('web-tab-topology'), 'topology')] });
  }
  for (const one of inScope()) {
    if (one.status !== 'error' && one.status !== 'isolated') continue;
    found.push({ key: `workload ${one.vmid}`, tone: 'err', symbol: 'triangle-alert', title: t(`wait-workload-${one.status}`, { name: one.name }), detail: t(`wait-workload-${one.status}-about`), actions: [linkTo(t('web-details'), 'workload', one.vmid)] });
  }
  for (const pool of data.pools ?? []) {
    const days = pool.forecast?.full_in_days;
    const storage = [linkTo(t('web-tab-storage'), 'storage')];
    if (!pool.online) found.push({ key: `pool ${pool.name}`, tone: 'err', symbol: 'hard-drive', title: t('wait-pool-lost', { name: pool.name }), detail: t('wait-pool-lost-about'), actions: storage });
    else if (Number.isFinite(days) && days <= SOON) found.push({ key: `pool ${pool.name}`, tone: 'warn', symbol: 'hard-drive', title: t(days < 1 ? 'wait-pool-today' : 'wait-pool-filling', { name: pool.name, days: Math.max(1, Math.round(days)) }), detail: t('wait-pool-used', { amount: ofBytes(pool.total_bytes - pool.available_bytes, pool.total_bytes) }), actions: storage });
  }
  for (const known of data.appUpdates ?? []) {
    const one = workload(known.vmid);
    if (!one || !known.images?.length || !inScope().includes(one)) continue;
    found.push({ key: `update ${known.vmid}`, tone: '', symbol: 'circle-arrow-up', title: t('notice-app-update', { name: one.name }), detail: t('wait-update-about'), actions: [linkTo(t('web-tab-apps'), 'apps')] });
  }
  return found;
}
