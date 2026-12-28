// Which connections a workload may have.

import { call, session } from '../api.js';
import { button, h, heading, list, menu, row, state } from '../dom.js';
import { parts } from '../form.js';
import { t } from '../i18n.js';
import { ask, operate } from '../work.js';

const VERDICTS = { accept: ['ok', 'flow-accepted'], drop: ['err', 'flow-dropped'] };
const verdictOptions = () => Object.entries(VERDICTS).map(([value, [, label]]) => [value, t(label)]);
const PROTOCOLS = [['any', 'filter-all'], ['tcp', 'TCP'], ['udp', 'UDP'], ['icmp', 'ICMP']];

function put(one, firewall, label, dialog) {
  return operate(label, () => call('PUT', ['workloads', one.vmid, 'firewall'], { body: firewall }), { dialog, topics: ['workloads'] });
}

function editRule(one, firewall, at) {
  const rule = firewall.rules[at];
  const label = `${one.name}: ${t(rule ? 'firewall-rule-edit' : 'firewall-rule-add')}`;
  const hasPorts = (values) => ['tcp', 'udp'].includes(values.protocol);
  ask({
    title: label,
    note: t('firewall-order'),
    submit: t('save'),
    fields: [
      { name: 'direction', type: 'pills', label: t('firewall-direction'), value: rule?.direction, options: [['in', t('flow-in')], ['out', t('flow-out')]] },
      { name: 'action', type: 'pills', label: t('schedule-action'), value: rule?.action, options: verdictOptions() },
      { name: 'protocol', type: 'select', label: t('firewall-protocol'), value: rule?.protocol ?? 'tcp', options: PROTOCOLS.map(([value, text]) => [value, value === 'any' ? t(text) : text]) },
      { name: 'ports', label: t('firewall-ports'), hint: t('firewall-ports-hint'), value: rule?.ports.join(', '), placeholder: '443, 8000-8010', mono: true, optional: true, when: hasPorts },
      { name: 'remotes', label: t('firewall-remotes'), hint: t('firewall-remotes-hint'), value: rule?.remotes.join(', '), placeholder: '10.10.0.0/24', mono: true, optional: true },
      { name: 'comment', label: t('description'), value: rule?.comment, optional: true },
      { name: 'enabled', type: 'toggle', label: t('web-active'), value: rule?.enabled ?? true },
    ],
    run(values, dialog) {
      const changed = { ...values, ports: hasPorts(values) ? parts(values.ports) : [], remotes: parts(values.remotes) };
      const rules = [...firewall.rules];
      rules.splice(at ?? rules.length, 1, changed);
      return put(one, { ...firewall, rules }, label, dialog);
    },
  });
}

function editDefaults(one, firewall) {
  const label = t('firewall-of', { name: one.name });
  ask({
    title: label,
    note: t('firewall-note'),
    submit: t(firewall ? 'save' : 'enable'),
    fields: [
      { name: 'inbound', type: 'pills', label: t('firewall-inbound'), value: firewall?.inbound ?? 'drop', options: verdictOptions() },
      { name: 'outbound', type: 'pills', label: t('firewall-outbound'), value: firewall?.outbound ?? 'accept', options: verdictOptions() },
      { name: 'mac_filter', type: 'toggle', label: t('firewall-mac'), hint: t('firewall-mac-hint'), value: firewall?.mac_filter ?? true },
    ],
    run: (values, dialog) => put(one, { rules: [], ...firewall, ...values }, label, dialog),
  });
}

function turnOff(one) {
  const label = t('firewall-of', { name: one.name });
  ask({ title: label, note: t('firewall-off-note'), submit: t('disable'), danger: true, run: (_, dialog) => operate(label, () => call('DELETE', ['workloads', one.vmid, 'firewall']), { dialog, topics: ['workloads'] }) });
}

function ruleRow(one, firewall, rule, at) {
  const change = (rules) => put(one, { ...firewall, rules }, t('firewall-of', { name: one.name }));
  const swap = (other) => {
    const rules = [...firewall.rules];
    [rules[at], rules[other]] = [rules[other], rules[at]];
    return change(rules);
  };
  const [tone, verdict] = VERDICTS[rule.action];
  const protocol = rule.protocol === 'any' ? '' : rule.protocol.toUpperCase();
  const what = [t(rule.direction === 'in' ? 'flow-in' : 'flow-out'), protocol, rule.ports.join(', ')].filter(Boolean).join(' ');
  const element = row([h('span', null, what), state(rule.enabled ? [tone, t(verdict)] : ['muted', t('web-inactive')])],
    [rule.remotes.join(', ') || t('firewall-everyone'), rule.comment],
    session.canOperate && button(t('edit'), () => editRule(one, firewall, at)),
    session.canOperate && menu(`${t('web-more')}: ${at + 1}`, () => [
      { label: t('firewall-up'), symbol: 'chevron-up', disabled: at === 0, run: () => swap(at - 1) },
      { label: t('firewall-down'), symbol: 'chevron-down', disabled: at === firewall.rules.length - 1, run: () => swap(at + 1) },
      { label: t('remove'), symbol: 'trash-2', danger: true, run: () => change(firewall.rules.filter((_, other) => other !== at)) },
    ]));
  // Its buttons are about this rule at this place.
  element.key = `${at} ${JSON.stringify(rule)}`;
  return element;
}

export default function firewall(one) {
  const { firewall: known } = one.network_policy ?? {};
  if (!known) {
    return h('div', { class: 'empty', key: 'off' }, h('p', null, t('firewall-none')), session.canOperate && button(t('firewall-set-up'), () => editDefaults(one, null), { kind: 'btn btn-main' }));
  }
  const usual = (label, verdict) => row(t(label), null, state([VERDICTS[verdict][0], t(VERDICTS[verdict][1])]));
  return h('div', { class: 'view', key: `on ${JSON.stringify(known)}` },
    h('section', null, heading(t('firewall-rules'), session.canOperate && button(t('add'), () => editRule(one, known), { symbol: 'plus' })),
      h('p', { class: 'note' }, t('firewall-order')),
      list(known.rules.map((rule, at) => ruleRow(one, known, rule, at)), t('firewall-rules-empty'))),
    h('section', null, heading(t('firewall-usual'),
      session.canOperate && button(t('edit'), () => editDefaults(one, known)),
      session.canOperate && button(t('disable'), () => turnOff(one), { kind: 'btn btn-ghost' })),
    h('div', { class: 'line-list' }, usual('firewall-inbound', known.inbound), usual('firewall-outbound', known.outbound))));
}
