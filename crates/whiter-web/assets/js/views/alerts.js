// What people are told about, and where.

import { call, session } from '../api.js';
import { button, h, heading, list, menu, rowOf } from '../dom.js';
import { optional, parts } from '../form.js';
import { number, percent } from '../format.js';
import { t } from '../i18n.js';
import { data, scope } from '../store.js';
import { ask, operate } from '../work.js';
import { projectOptions } from './create.js';
import { drop, nothing, problem, removal, titled } from './tabbed.js';

const METRICS = { cpu_pct: 'metric-cpu', zfs_capacity_pct: 'metric-storage', nvme_temp_c: 'metric-temperature' };
const PORTS = { tls: 465, start_tls: 587, none: 25 };

function addRule() {
  ask({
    title: t('alert-add'),
    submit: t('create'),
    fields: [
      { name: 'metric', type: 'select', label: t('metric'), options: Object.entries(METRICS).map(([id, label]) => [id, t(label)]) },
      { name: 'threshold', type: 'number', label: t('threshold'), hint: t('web-threshold-hint'), value: 90, min: 1, max: 150 },
      { name: 'duration_secs', type: 'number', label: t('alert-duration'), value: 300, min: 0, max: 86400 },
      { name: 'project_id', type: 'select', label: t('project'), options: projectOptions(), value: scope.project, empty: t('projects-empty') },
    ],
    run: (values, dialog) => operate(t('alert-add'), () => call('POST', ['alerts'], { body: values }), { dialog, topics: ['alerts'] }),
  });
}

function ruleRow(rule) {
  const limit = rule.metric === 'nvme_temp_c' ? `${number(rule.threshold)} °C` : percent(rule.threshold);
  const name = `${t(METRICS[rule.metric])}, ${limit}`;
  return rowOf('bell', name, [rule.project_id, rule.duration_secs > 0 && t('for-seconds', { count: rule.duration_secs })].filter(Boolean).join(', '), session.canOperate && removal(name, ['alerts', rule.id], ['alerts']));
}

function setUpMail() {
  const known = data.mail?.settings;
  ask({
    title: t('mail'),
    note: t('mail-note'),
    submit: t('save'),
    fields: [
      { name: 'server', label: t('mail-server'), value: known?.server, placeholder: 'smtp.example.com', mono: true },
      { name: 'security', type: 'pills', label: t('mail-security'), value: known?.security ?? 'tls', options: [['tls', 'TLS'], ['start_tls', 'STARTTLS'], ['none', t('mail-unprotected')]] },
      { name: 'port', type: 'number', label: t('port'), hint: t('mail-port-hint'), value: known?.port, placeholder: '465', min: 1, max: 65535, optional: true },
      { name: 'username', label: t('username'), hint: t('mail-user-hint'), value: known?.username, optional: true, when: (values) => values.security !== 'none' },
      { name: 'password', type: 'password', label: t('password'), hint: known?.username ? t('secret-keep-hint') : t('mail-password-hint'), optional: true, when: (values) => values.security !== 'none' && values.username !== '' },
      { name: 'from', label: t('mail-from'), value: known?.from, placeholder: 'whiter@example.com' },
      { name: 'to', label: t('mail-to'), hint: t('quota-vlans-hint'), value: known?.to.join(', '), placeholder: 'you@example.com' },
      { name: 'critical_only', type: 'toggle', label: t('mail-critical'), value: known?.critical_only },
    ],
    run(values, dialog) {
      const hasUser = values.security !== 'none' && values.username !== '';
      const body = {
        server: values.server,
        port: optional(values.port) ?? PORTS[values.security],
        security: values.security,
        username: hasUser ? values.username : null,
        from: values.from,
        to: parts(values.to),
        critical_only: values.critical_only,
      };
      if (hasUser && values.password) body.password = values.password;
      return operate(t('mail'), () => call('PUT', ['notices', 'mail'], { body }), { dialog, topics: ['mail'] });
    },
  });
}

function mail() {
  const known = data.mail?.settings;
  const failed = data.mail?.problem;
  const test = () => operate(t('mail-test'), () => call('POST', ['notices', 'mail', 'test']), { topics: ['mail'] });
  return [
    heading(t('mail')),
    h('div', { class: 'line-list' }, rowOf('mail', titled(failed ? 'err' : known ? 'ok' : 'muted', known ? known.to.join(', ') : t('mail-nobody'), t(failed ? 'status-error' : known ? 'web-active' : 'web-inactive')),
      [known ? `${known.server}:${known.port}${known.critical_only ? `, ${t('mail-critical')}` : ''}` : t('mail-about'), problem(failed)],
      button(t(known ? 'edit' : 'tailnet-join'), setUpMail),
      known && menu(`${t('web-more')}: ${t('mail')}`, () => [
        { label: t('mail-test'), symbol: 'bell', run: test },
        { label: t('remove'), symbol: 'trash-2', danger: true, run: () => drop(t('mail'), ['notices', 'mail'], ['mail']) },
      ]))),
    h('p', { class: 'hint' }, t('mail-more')),
  ];
}

/** Sends what happens to the log server of the company. */
function setUpSyslog() {
  const known = data.syslog?.settings;
  ask({
    title: t('syslog'),
    note: t('syslog-note'),
    submit: t('save'),
    fields: [
      { name: 'server', label: t('syslog-server'), value: known?.server, placeholder: 'logs.example.org', mono: true, check: (server) => (/^[A-Za-z0-9.:-]+$/.test(server) ? '' : t('syslog-server-hint')) },
      { name: 'protocol', type: 'pills', label: t('syslog-protocol'), value: known?.protocol ?? 'udp', options: [['udp', 'UDP'], ['tcp', 'TCP']] },
      { name: 'port', type: 'number', label: t('port'), value: known?.port ?? 514, min: 1, max: 65535 },
      { name: 'audit', type: 'toggle', label: t('syslog-audit'), hint: t('syslog-audit-hint'), value: known?.audit ?? true },
      { name: 'notices', type: 'toggle', label: t('syslog-notices'), hint: t('syslog-notices-hint'), value: known?.notices ?? true },
    ],
    run: (body, dialog) => operate(t('syslog'), () => call('PUT', ['syslog'], { body }), { dialog, topics: ['syslog'] }),
  });
}

function syslog() {
  const known = data.syslog?.settings;
  const failed = data.syslog?.problem;
  const test = () => operate(t('syslog-test'), () => call('POST', ['syslog', 'test']), { topics: ['syslog'] });
  const sent = known && [known.audit && t('syslog-audit'), known.notices && t('syslog-notices')].filter(Boolean).join(', ');
  return [
    heading(t('syslog')),
    h('div', { class: 'line-list' }, rowOf('database', titled(failed ? 'err' : known ? 'ok' : 'muted', known ? `${known.server}:${known.port}` : t('syslog-nowhere'), t(failed ? 'status-error' : known ? 'web-active' : 'web-inactive')),
      [known ? `${known.protocol.toUpperCase()}, ${sent || t('none')}` : t('syslog-about'), problem(failed)],
      button(t(known ? 'edit' : 'tailnet-join'), setUpSyslog),
      known && menu(`${t('web-more')}: ${t('syslog')}`, () => [
        { label: t('syslog-test'), symbol: 'bell', run: test },
        { label: t('remove'), symbol: 'trash-2', danger: true, run: () => drop(t('syslog'), ['syslog'], ['syslog']) },
      ]))),
  ];
}

export default {
  label: 'web-notices',
  topics: ['alerts', 'mail', 'syslog'],
  show: () => [
    heading(t('alert-rules'), session.canOperate && button(t('add'), addRule, { symbol: 'plus' })),
    h('p', { class: 'note' }, t('alert-rules-note')),
    list((data.alerts ?? []).filter((rule) => !scope.project || rule.project_id === scope.project).map(ruleRow), nothing('alerts', 'alert-rules-empty')),
    session.isAdmin && mail(),
    session.isAdmin && syslog(),
  ],
};
