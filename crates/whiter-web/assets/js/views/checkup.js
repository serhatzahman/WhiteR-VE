// Whether each host is set up well and in good health, and a file for those who help.

import { download } from '../api.js';
import { address } from '../app.js';
import { button, h, heading, rowOf } from '../dom.js';
import { t } from '../i18n.js';
import { data, load } from '../store.js';
import { announce, explain } from '../work.js';
import { nothing, titled } from './tabbed.js';

const TONES = { ok: 'ok', hint: 'muted', warn: 'warn', fail: 'err' };
const SYMBOLS = { ok: 'circle-check', hint: 'info', warn: 'triangle-alert', fail: 'shield-alert' };
const WORST_FIRST = ['fail', 'warn', 'hint'];
/** What the value of a finding counts. */
const VALUES = {
  pool_checked: 'checkup-value-days',
  disk_health: 'checkup-value-points',
  disk_temperature: 'checkup-value-degrees',
  backup_coverage: 'checkup-value-workloads',
  backup_elsewhere: 'checkup-value-workloads',
  backup_recent: 'checkup-value-workloads',
  storage_space: 'checkup-value-full',
  system_updates: 'checkup-value-updates',
};
/** Findings whose value is the word of a setting, which has a text of its own. */
const WORDS = { web_access: 'web-access-' };
/** Where each finding is put right. */
const PLACES = {
  pool_state: ['storage', 'disks'],
  pool_redundancy: ['storage', 'disks'],
  pool_monthly_check: ['storage', 'disks'],
  pool_checked: ['storage', 'disks'],
  disk_health: ['storage', 'disks'],
  disk_temperature: ['storage', 'disks'],
  first_password: ['settings', 'users'],
  second_factor: ['settings', 'account'],
  backup_plan: ['backup'],
  backup_coverage: ['backup'],
  backup_elsewhere: ['backup'],
  backup_recent: ['backup'],
  storage_online: ['storage'],
  storage_space: ['storage'],
  mail: ['settings', 'notices'],
  ups: ['settings', 'server'],
  web_access: ['settings', 'security'],
  update: ['settings', 'server'],
  system_updates: ['settings', 'server'],
};

/** Names of findings are written with underscores, those of texts with hyphens. */
const textOf = (name, more = '') => t(`checkup-${name.replaceAll('_', '-')}${more}`);
const nameOf = ({ name, subject }) => [textOf(name), subject].filter(Boolean).join(': ');

function findingRow(finding) {
  const { name, status, value } = finding;
  const word = WORDS[name] ? t(`${WORDS[name]}${value}`) : value;
  const measured = value && (VALUES[name] ? t(VALUES[name], { value }) : word);
  const place = PLACES[name];
  return rowOf(SYMBOLS[status], titled(TONES[status], nameOf(finding), t(`checkup-${status}`)),
    [measured, textOf(name, '-advice')].filter(Boolean).join('. '),
    place && h('a', { class: 'btn', href: address(...place) }, t('checkup-open')));
}

function hostPart(checkup, isAlone) {
  // A host that did not answer.
  if (!checkup.findings) return h('div', { class: 'line-list' }, rowOf('clipboard-x', titled('err', checkup.node, t('status-error')), checkup.problem));
  const open = WORST_FIRST.flatMap((status) => checkup.findings.filter((finding) => finding.status === status));
  const fine = checkup.findings.filter((finding) => finding.status === 'ok');
  const tone = checkup.score >= 90 ? 'ok' : checkup.score >= 60 ? 'warn' : 'err';
  return [
    h('div', { class: 'line-list' },
      rowOf('clipboard-check', titled(tone, isAlone || !checkup.node ? t('checkup-score') : checkup.node, t('checkup-points', { score: checkup.score })),
        [t('checkup-setup', { done: checkup.setup_done, total: checkup.setup_total }), t(open.length ? 'checkup-open-count' : 'checkup-none-open', { count: open.length })].join('. ')),
      open.map(findingRow),
      fine.length > 0 && rowOf('circle-check', t('checkup-fine', { count: fine.length }), fine.map(nameOf).join(', '))),
  ];
}

/** Everything that somebody who helps would ask for, without passwords and keys. */
async function bundle(node) {
  const label = `${t('support-bundle')}: ${node}`;
  announce(`${label}: ${t('job-working')}`, { tone: 'warn' });
  try {
    await download('POST', ['host', 'support-bundle'], { node, name: `whiter-support-${node}.tar.gz` });
    announce(`${label}: ${t('job-done')}`);
  } catch (error) {
    announce(`${label}: ${explain(error)}`, { tone: 'err' });
  }
}

export default {
  label: 'checkup',
  topics: ['checkups'],
  isFor: ({ isAdmin }) => isAdmin,
  show: () => {
    const hosts = data.checkups ?? [];
    return [
      heading(t('checkup'), button(t('checkup-again'), () => load('checkups'), { symbol: 'refresh-cw' })),
      h('p', { class: 'note' }, t('checkup-about')),
      hosts.length ? hosts.map((checkup) => hostPart(checkup, hosts.length === 1)) : h('p', { class: 'empty' }, nothing('checkups', 'web-unavailable')),
      heading(t('support-bundle')),
      h('p', { class: 'note' }, t('support-bundle-about')),
      h('div', { class: 'line-list' }, hosts.map(({ node }) => rowOf('archive', node ?? location.hostname, t('support-bundle-holds'), button(t('download'), () => bundle(node), { symbol: 'download' })))),
    ];
  },
};
