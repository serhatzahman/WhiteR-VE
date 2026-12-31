// Copies of workloads at another site: where they are sent, and who may send them here.

import { call, get, session } from '../api.js';
import { button, h, heading, list, menu, rowOf } from '../dom.js';
import { KIND_SYMBOLS, bytes, kindOf, time } from '../format.js';
import { t } from '../i18n.js';
import { data, errors, load } from '../store.js';
import { ask, askGuarded, operate, reveal } from '../work.js';
import { freeNumber } from '../workload.js';
import { counted, removal } from './tabbed.js';

const MOST_MINUTES = 31 * 24 * 60;

function addSite() {
  ask({
    title: t('site-add'),
    note: t('site-add-note'),
    submit: t('add'),
    fields: [
      { name: 'name', label: t('name'), placeholder: 'branch', mono: true },
      { name: 'url', label: t('address'), placeholder: 'https://whiter.example:8443', mono: true },
      { name: 'token', type: 'password', label: t('site-token'), hint: t('site-token-hint') },
      { name: 'certificate', label: t('site-certificate'), hint: t('site-certificate-hint'), mono: true, optional: true },
    ],
    run(values, dialog) {
      const body = { url: values.url, token: values.token };
      if (values.certificate) body.certificate_sha256 = values.certificate.replace(/[\s:]/g, '').toLowerCase();
      return operate(`${t('site-add')}: ${values.name}`, () => call('PUT', ['replication', 'sites', values.name], { body }), { dialog, topics: ['replicationSites'] });
    },
  });
}

function addSource() {
  ask({
    title: t('source-add'),
    note: t('source-add-note'),
    submit: t('add'),
    fields: [
      { name: 'name', label: t('name'), placeholder: 'main', mono: true },
      { name: 'protect_days', type: 'number', label: t('source-protect'), hint: t('source-protect-hint'), value: 0, min: 0, max: 365 },
    ],
    async run(values, dialog) {
      const { token } = await call('POST', ['replication', 'sources'], { body: values });
      dialog.close();
      load('replicationSources');
      reveal(t('source-token-note'), token);
    },
  });
}

/** Makes a stopped workload out of the newest copy. The copy stays. */
function promote(one) {
  const label = t('replica-promote-of', { name: one.name });
  ask({
    title: label,
    note: t('replica-promote-note'),
    submit: t('replica-promote'),
    fields: [
      { name: 'vmid', type: 'number', label: t('vmid'), value: freeNumber(), min: 1 },
      { name: 'project_id', label: t('project-id'), value: one.project_id },
    ],
    run: (values, dialog) => operate(label, () => call('POST', ['replication', 'replicas', one.source, one.workload_id, 'promote'], { body: values }), { dialog, topics: ['workloads'] }),
  });
}

function forget(one) {
  askGuarded({
    label: t('replica-delete-of', { name: one.name }),
    note: t('replica-delete-note'),
    submit: t('delete'),
    fields: [],
    guard: { project: '*', action: 'replica.delete', target: `replica:${one.source}/${one.workload_id}` },
    method: 'DELETE',
    path: ['replication', 'replicas', one.source, one.workload_id],
    topics: ['replicas'],
  });
}

function replicaRow(one) {
  const newest = one.points[one.points.length - 1];
  const about = [t('replica-from', { source: one.source }), kindOf(one), t('replica-points', { count: one.points.length }), newest && time(newest.taken_utc), bytes(one.stored_bytes)].filter(Boolean).join(', ');
  const row = rowOf(KIND_SYMBOLS[one.kind] ?? 'copy', one.name, about, menu(`${t('web-more')}: ${one.name}`, () => [
    { label: t('replica-promote'), symbol: 'archive-restore', disabled: !newest, run: () => promote(one) },
    '-',
    { label: t('delete'), symbol: 'trash-2', danger: true, run: () => forget(one) },
  ]));
  row.key = `${one.source}/${one.workload_id}`;
  return row;
}

/** The part of the backup page about other sites. Only administrators decide about them. */
export function sites() {
  if (!session.isAdmin) return null;
  const targets = data.replicationSites ?? [];
  const sources = data.replicationSources ?? [];
  const copies = data.replicas ?? [];
  const nothing = (topic, key) => (data[topic] === undefined && !errors[topic] ? t('loading') : t(key));
  return [
    heading(counted(t('sites'), targets.length > 0 && t('sites-count', { count: targets.length })), button(t('site-add'), addSite, { symbol: 'plus' })),
    h('p', { class: 'note' }, t('sites-note')),
    list(targets.map((one) => rowOf('upload', one.name, one.url, removal(one.name, ['replication', 'sites', one.name], ['replicationSites'], t('site-remove-note')))), nothing('replicationSites', 'sites-empty')),
    heading(counted(t('sources'), sources.length > 0 && t('sources-count', { count: sources.length })), button(t('source-add'), addSource, { symbol: 'plus' })),
    h('p', { class: 'note' }, t('sources-note')),
    list(sources.map((one) => rowOf('download', one.name, [one.protect_days ? t('protected-days', { count: one.protect_days }) : null, time(one.created_utc)].filter(Boolean).join(', '),
      removal(one.name, ['replication', 'sources', one.name], ['replicationSources'], t('source-remove-note')))), nothing('replicationSources', 'sources-empty')),
    copies.length > 0 && heading(counted(t('replicas'), t('recovery-copies', { count: copies.length }))),
    copies.length > 0 && list(copies.map(replicaRow), ''),
  ];
}

/** Sends copies of a workload to another site again and again, or stops doing so. */
export async function copyElsewhere(one) {
  const path = ['workloads', one.vmid, 'replication'];
  const known = data.replicationSites ?? await get(['replication', 'sites']);
  const job = await get(path).catch((error) => {
    if (error.status === 404) return null;
    throw error;
  });
  const label = t('site-copy-of', { name: one.name });
  const state = job && [job.last_error ? t('site-copy-failed', { error: job.last_error }) : job.last_success_utc ? t('site-copy-last', { when: time(job.last_success_utc) }) : t('site-copy-never'), job.running && t('site-copy-running')].filter(Boolean).join(' ');
  const isSet = (values) => !job || values.what === 'set';
  ask({
    title: label,
    note: [t('site-copy-note'), state].filter(Boolean).join(' '),
    submit: t('web-continue'),
    fields: [
      job && { name: 'what', type: 'pills', label: t('site-copy-what'), options: [['set', t('site-copy-set')], ['run', t('site-copy-run')], ['stop', t('site-copy-stop')]], value: 'set' },
      { name: 'site', type: 'select', label: t('site'), options: known.map((site) => [site.name, site.name]), value: job?.site, empty: t('sites-empty'), when: isSet },
      { name: 'every_minutes', type: 'number', label: t('site-copy-every'), value: job?.every_minutes ?? 60, min: 5, max: MOST_MINUTES, when: isSet },
      { name: 'keep', type: 'number', label: t('site-copy-keep'), value: job?.keep ?? 7, min: 1, when: isSet },
      { name: 'enabled', type: 'toggle', label: t('site-copy-enabled'), value: job?.enabled ?? true, when: isSet },
    ].filter(Boolean),
    run(values, dialog) {
      const { what = 'set', ...body } = values;
      const send = { set: () => call('PUT', path, { body }), run: () => call('POST', path), stop: () => call('DELETE', path) }[what];
      return operate(label, send, { dialog });
    },
  });
}
