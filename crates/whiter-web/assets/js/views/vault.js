// Passwords and keys that the server uses for people. Nobody can read them here.

import { call, session } from '../api.js';
import { button, h, heading, list, rowOf } from '../dom.js';
import { time } from '../format.js';
import { t } from '../i18n.js';
import { data, scope } from '../store.js';
import { ask, operate } from '../work.js';
import { projectOptions } from './create.js';
import { nothing, removal } from './tabbed.js';

const KINDS = {
  guest_password: 'secret-guest-password',
  stack_secret: 'secret-stack',
  registry_password: 'secret-registry',
  hypervisor_password: 'secret-hypervisor',
  ssh_key: 'secret-ssh-key',
  tailscale_auth_key: 'tailscale-key',
  s3_credential: 's3-secret',
  webhook_token: 'secret-webhook',
};
/** Those that people add themselves. The others come with what needs them. */
const OFFERED = ['guest_password', 'stack_secret', 'registry_password', 'hypervisor_password', 'ssh_key', 'tailscale_auth_key'];

function add() {
  ask({
    title: t('secret-add'),
    note: t('vault-note'),
    submit: t('save'),
    fields: [
      { name: 'name', label: t('name') },
      { name: 'kind', type: 'select', label: t('secret-kind'), options: OFFERED.map((kind) => [kind, t(KINDS[kind])]) },
      { name: 'project_id', type: 'select', label: t('project'), options: projectOptions(), value: scope.project, empty: t('projects-empty') },
      { name: 'line', type: 'password', label: t('secret-value'), when: (values) => values.kind !== 'ssh_key' },
      { name: 'lines', type: 'area', label: t('secret-value'), hint: t('secret-ssh-hint'), rows: 5, when: (values) => values.kind === 'ssh_key' },
    ],
    run({ line, lines, ...values }, dialog) {
      const body = { ...values, secret_value: values.kind === 'ssh_key' ? `${lines}\n` : line };
      return operate(`${t('secret-add')}: ${values.name}`, () => call('POST', ['vault'], { body }), { dialog, topics: ['secrets'] });
    },
  });
}

export default {
  label: 'vault',
  topics: ['secrets'],
  isFor: ({ canOperate }) => canOperate,
  show: () => [
    heading(t('vault'), session.canOperate && button(t('add'), add, { symbol: 'plus' })),
    h('p', { class: 'note' }, t('vault-note')),
    list((data.secrets ?? []).filter((secret) => !scope.project || secret.project_id === scope.project).map((secret) => rowOf('lock', secret.name,
      [t(KINDS[secret.kind] ?? 'secret-kind'), secret.project_id, time(secret.created_utc)].join(', '),
      removal(secret.name, ['vault', secret.id], ['secrets'], t('secret-remove-note')))), nothing('secrets', 'secrets-empty')),
  ],
};
