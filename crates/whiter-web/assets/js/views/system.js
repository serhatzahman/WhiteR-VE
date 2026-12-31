// The operating system of the hosts: updates that wait, and the copies of the system that they
// are installed into, so that a host goes back by itself if a new one does not work.

import { call } from '../api.js';
import { button, h, heading, menu, rowOf } from '../dom.js';
import { bytes, time } from '../format.js';
import { t } from '../i18n.js';
import { data, load, nodes } from '../store.js';
import { announce, ask, askGuarded, explain, operate } from '../work.js';
import { problem, titled } from './tabbed.js';

export const TOPICS = ['systemUpdates', 'bootEnvironments'];
const COPY_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,59}$/;
const SHOWN = 8;

const copiesOf = (node) => (data.bootEnvironments ?? []).filter((copy) => copy.node === node);
const pathOf = (...more) => ['host', 'boot-environments', ...more];
const today = () => new Date().toISOString().slice(0, 10);

/** Asks the archives now, instead of waiting for the daily look. */
const check = () => operate(t('update-check'), () => Promise.all((data.systemUpdates ?? []).map(({ node }) => call('GET', ['host', 'system-updates'], { query: { refresh: true }, node }))), { topics: TOPICS });

/** The updates go into a copy, which is used at the next start once. */
function install(host) {
  const { node } = host;
  const label = t('system-install-title', { host: node });
  const taken = copiesOf(node).map((copy) => copy.name);
  let suggested = today();
  for (let at = 2; taken.includes(suggested); at += 1) suggested = `${today()}-${at}`;
  ask({
    title: label,
    note: t('system-install-note'),
    submit: t('update-install'),
    fields: [{ name: 'name', label: t('system-copy-name'), value: suggested, mono: true, check: (name) => (taken.includes(name) ? t('system-copy-taken') : COPY_NAME.test(name) ? '' : t('system-copy-name-hint')) }],
    run: ({ name }, dialog) => operate(label, () => call('POST', pathOf(), { body: { name, update: true }, node }), {
      dialog,
      topics: TOPICS,
      async done() {
        try {
          await call('POST', pathOf(name, 'try'), { node });
          announce(t('system-installed', { host: node }), { tone: 'warn' });
        } catch (error) {
          announce(`${label}: ${explain(error)}`, { tone: 'err' });
        }
        load(...TOPICS);
      },
    }),
  });
}

function restart(node) {
  askGuarded({
    label: t('system-restart-title', { host: node }),
    note: t('system-restart-note'),
    submit: t('system-restart'),
    fields: [],
    guard: { project: '*', action: 'node.power_off', target: `node:${node}` },
    method: 'POST',
    path: ['host', 'power'],
    body: () => ({ action: 'reboot' }),
    query: () => ({ node }),
  });
}

const useNext = (copy) => operate(t('system-copy-try', { name: copy.name }), () => call('POST', pathOf(copy.name, 'try'), { node: copy.node }), { topics: TOPICS });

function remove(copy) {
  const label = t('remove-title', { name: copy.name });
  ask({ title: label, note: t('system-copy-remove-note'), submit: t('remove'), danger: true, run: (_, dialog) => operate(label, () => call('DELETE', pathOf(copy.name), { node: copy.node }), { dialog, topics: TOPICS }) });
}

function copyRow(copy) {
  const [tone, state] = copy.running ? ['ok', 'system-copy-running'] : copy.next ? ['warn', 'system-copy-next'] : ['muted', 'system-copy-kept'];
  return rowOf('copy', titled(tone, copy.name, t(state)), [
    [time(copy.created * 1000), bytes(copy.used_bytes), copy.default && !copy.running && t('system-copy-default')].filter(Boolean).join(', '),
  ], !copy.running && menu(`${t('web-more')}: ${copy.name}`, () => [
    !copy.next && { label: t('system-copy-use'), symbol: 'rotate-cw', run: () => useNext(copy) },
    { label: t('remove'), symbol: 'trash-2', danger: true, run: () => remove(copy) },
  ].filter(Boolean)));
}

function hostRows(host) {
  const { node, pending, security, packages = [] } = host;
  const copies = copiesOf(node);
  const waits = copies.some((copy) => copy.next && !copy.running);
  // A host that cannot count them says why.
  if (pending === undefined) return [rowOf('server', titled('muted', node, t('status-unknown')), host.problem)];
  const [tone, state] = waits ? ['warn', t('system-waits-restart')] : security > 0 ? ['warn', t('system-security', { count: security })] : pending > 0 ? ['muted', t('system-pending', { count: pending })] : ['ok', t('system-current')];
  const names = packages.slice(0, SHOWN).map((one) => one.name).join(', ');
  const rest = pending - Math.min(SHOWN, packages.length);
  return [
    rowOf('server', titled(tone, nodes().length > 1 ? node : t('system-debian'), state), [
      pending > 0 && [names, rest > 0 && t('system-more', { count: rest })].filter(Boolean).join(' '),
      host.lists_from && h('div', { class: 'detail' }, t('update-checked', { time: time(host.lists_from * 1000) })),
      pending > 0 && !copies.length && h('div', { class: 'detail' }, t('system-by-hand')),
      problem(host.problem),
    ], waits ? button(t('system-restart'), () => restart(node), { symbol: 'rotate-cw' }) : pending > 0 && copies.length > 0 && button(t('update-install'), () => install(host))),
    ...copies.map(copyRow),
  ];
}

export function system() {
  const hosts = data.systemUpdates ?? [];
  if (!hosts.length) return null;
  return [
    heading(t('system'), button(t('update-check'), check, { symbol: 'refresh-cw' })),
    h('p', { class: 'note' }, t('system-about')),
    h('div', { class: 'line-list' }, hosts.flatMap(hostRows)),
  ];
}
