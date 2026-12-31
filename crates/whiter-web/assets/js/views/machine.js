// The hosts themselves: new versions of the server, and what happens when the power fails.

import { call, get } from '../api.js';
import { button, h, heading, menu, rowOf } from '../dom.js';
import { optional } from '../form.js';
import { number, percent, time } from '../format.js';
import { t } from '../i18n.js';
import { data, load } from '../store.js';
import { announce, ask, operate } from '../work.js';
import { TOPICS as SYSTEM, system } from './system.js';
import { drop, nothing, problem, titled } from './tabbed.js';

const RESTART_POLL = 3000;
const RESTART_WAIT = 5 * 60 * 1000;
const DRIVERS = ['usbhid-ups', 'nutdrv_qx', 'blazer_usb', 'bcmxcp_usb', 'richcomm_usb', 'riello_usb', 'tripplite_usb', 'nutdrv_atcl_usb'];

/** The server goes away for a moment and returns with another version. */
async function awaitVersion(node, version) {
  const label = t('update-of', { host: node });
  announce(`${label}: ${t('update-restarting')}`, { tone: 'warn' });
  const before = data.health?.version;
  const end = Date.now() + RESTART_WAIT;
  while (Date.now() < end) {
    await new Promise((resolve) => setTimeout(resolve, RESTART_POLL));
    const now = await get(['host', 'update'], {}, node).catch(() => null);
    if (now?.current === version) {
      // This page belongs to the server that has just been replaced.
      const { version: served } = await get(['health']).catch(() => ({ version: before }));
      if (served !== before) location.reload();
      else announce(`${label}: ${t('job-done')}`);
      load('updates');
      return;
    }
    if (now?.installation?.state === 'failed') {
      announce(`${label}: ${now.installation.reason}`, { tone: 'err' });
      load('updates');
      return;
    }
  }
  announce(`${label}: ${t('update-slow')}`, { tone: 'err' });
}

function install({ node, latest }) {
  const label = t('update-of', { host: node });
  ask({
    title: `${label}: ${latest}`,
    note: t('update-note'),
    submit: t('update-install'),
    run: (_, dialog) => operate(label, () => call('POST', ['host', 'update'], { body: { version: latest }, node }), { dialog, topics: ['updates'], done: () => awaitVersion(node, latest) }),
  });
}

function updateRow(host) {
  const { node, current, latest, installation } = host;
  const isRunning = installation?.state === 'running';
  const [tone, state] = isRunning ? ['warn', t('job-working')] : latest ? ['warn', t('update-available', { version: latest })] : current ? ['ok', t('update-current')] : ['err', t('status-unknown')];
  const checked = host.checked_utc && t('update-checked', { time: time(host.checked_utc) });
  return rowOf('server', titled(tone, node, state), [
    [current && `whiterd ${current}`, checked].filter(Boolean).join(', '),
    host.page && h('a', { class: 'detail', href: host.page, target: '_blank', rel: 'noopener noreferrer' }, t('update-news')),
    problem(host.problem ?? installation?.reason),
    latest && !host.can_install && h('div', { class: 'detail' }, t('update-by-hand')),
  ], latest && host.can_install && button(t('update-install'), () => install(host), { disabled: isRunning }));
}

/** Asks GitHub now, instead of waiting for the daily look. */
const check = () => operate(t('update-check'), () => Promise.all((data.updates ?? []).map(({ node }) => get(['host', 'update'], { refresh: true }, node))), { topics: ['updates'] });

const STEPS = { waiting: ['muted', 'rolling-waiting'], emptying: ['warn', 'rolling-emptying'], installing: ['warn', 'rolling-installing'], done: ['ok', 'job-done'], failed: ['err', 'status-error'] };

/** Updates one host after the other, so that the cluster never stops as a whole. */
function updateAll() {
  const { latest } = data.rolling;
  const label = t('rolling-title', { version: latest });
  ask({
    title: label,
    note: t('rolling-note'),
    submit: t('rolling-start'),
    fields: [{ name: 'empty_first', type: 'toggle', label: t('rolling-empty'), hint: t('rolling-empty-hint'), value: true }],
    run: ({ empty_first }, dialog) => operate(label, () => call('POST', ['cluster', 'update'], { body: { version: latest, empty_first } }), { dialog, topics: ['rolling'] }),
  });
}

function rolling() {
  const known = data.rolling;
  // One host is updated with its own button.
  if (!known || (known.nodes.length < 2 && !known.plan)) return null;
  const { plan, latest } = known;
  const isRunning = plan && !plan.finished_utc;
  const hasFailed = plan?.steps.some((step) => step.state === 'failed');
  const stop = () => operate(t('rolling-stop'), () => call('DELETE', ['cluster', 'update']), { topics: ['rolling'] });
  return [
    heading(t('rolling'), isRunning ? button(t('rolling-stop'), stop) : latest && button(t(hasFailed ? 'rolling-again' : 'rolling-start'), updateAll, { symbol: 'circle-arrow-up' })),
    h('p', { class: 'note' }, t('rolling-about')),
    plan && h('div', { class: 'line-list' }, plan.steps.map((step) => {
      const [tone, words] = STEPS[step.state] ?? STEPS.waiting;
      return rowOf('server', titled(tone, step.node, t(words)), [
        [`whiterd ${plan.version}`, step.since && time(step.since), step.emptied && t('rolling-emptied')].filter(Boolean).join(', '),
        problem(step.problem),
      ]);
    })),
  ];
}

function setUpUps({ node, settings }) {
  const source = settings?.source;
  const isUsb = (values) => values.kind === 'usb';
  const label = `${t('ups')}: ${node}`;
  ask({
    title: label,
    note: t('ups-note'),
    submit: t('save'),
    fields: [
      { name: 'kind', type: 'pills', label: t('ups-where'), value: source?.kind ?? 'usb', options: [['usb', t('ups-usb')], ['server', t('ups-server')]] },
      { name: 'driver', type: 'select', label: t('ups-driver'), hint: t('ups-driver-hint'), value: source?.driver ?? DRIVERS[0], options: DRIVERS.map((driver) => [driver, driver]), when: isUsb },
      { name: 'address', label: t('ups-address'), hint: t('ups-address-hint'), value: source?.address, placeholder: '192.168.1.5', mono: true, when: (values) => !isUsb(values) },
      { name: 'name', label: t('ups-name'), hint: t('ups-name-hint'), value: source?.name ?? 'ups', mono: true, when: (values) => !isUsb(values) },
      { name: 'charge', type: 'number', label: t('ups-charge'), hint: t('ups-charge-hint'), value: settings?.min_charge_pct ?? 30, min: 0, max: 95 },
      { name: 'minutes', type: 'number', label: t('ups-minutes'), hint: t('ups-minutes-hint'), value: settings?.after_secs ? Math.round(settings.after_secs / 60) : '', min: 1, max: 240, optional: true },
      { name: 'cut_outlets', type: 'toggle', label: t('ups-cut'), hint: t('ups-cut-hint'), value: settings?.cut_outlets, when: isUsb },
    ],
    run(values, dialog) {
      const minutes = optional(values.minutes);
      const body = {
        source: isUsb(values) ? { kind: 'usb', driver: values.driver } : { kind: 'server', address: values.address, name: values.name },
        after_secs: minutes && minutes * 60,
        min_charge_pct: values.charge,
        cut_outlets: isUsb(values) && values.cut_outlets,
      };
      return operate(label, () => call('PUT', ['host', 'ups'], { body, node }), { dialog, topics: ['ups'] });
    },
  });
}

function upsRow(host) {
  const { node, settings, status } = host;
  const [tone, state] = !settings ? ['muted', t('ups-about')] : !status ? ['err', t('ups-silent')] : status.on_battery ? ['err', t('ups-battery')] : status.needs_battery ? ['warn', t('ups-replace')] : ['ok', t('ups-mains')];
  const measured = status && [
    status.model,
    status.charge_pct !== null && status.charge_pct !== undefined && t('ups-charged', { value: percent(status.charge_pct) }),
    status.runtime_secs && t('ups-lasts', { minutes: number(Math.floor(status.runtime_secs / 60)) }),
    status.load_pct !== null && status.load_pct !== undefined && t('ups-load', { value: percent(status.load_pct) }),
  ].filter(Boolean).join(', ');
  return rowOf('plug', titled(tone, node, state), [measured, problem(host.problem)],
    button(t(settings ? 'edit' : 'tailnet-join'), () => setUpUps(host)),
    settings && menu(`${t('web-more')}: ${t('ups')} ${node}`, () => [{ label: t('remove'), symbol: 'trash-2', danger: true, run: () => drop(t('ups'), ['host', 'ups'], ['ups'], t('ups-remove-note'), { node }) }]));
}

const rows = (topic, show) => (data[topic]?.length ? data[topic].map(show) : h('p', { class: 'empty' }, nothing(topic, 'web-unavailable')));

export default {
  label: 'server',
  topics: ['updates', 'ups', 'rolling', ...SYSTEM],
  isFor: ({ isAdmin }) => isAdmin,
  enter: () => load('ups', 'rolling', ...SYSTEM),
  show: () => [
    heading(t('update'), button(t('update-check'), check, { symbol: 'refresh-cw' })),
    h('p', { class: 'note' }, t('update-privacy')),
    h('div', { class: 'line-list' }, rows('updates', updateRow)),
    rolling(),
    system(),
    heading(t('ups')),
    h('p', { class: 'note' }, t('ups-long')),
    h('div', { class: 'line-list' }, rows('ups', upsRow)),
  ],
};
