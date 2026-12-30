// Who may sign in, and how.

import { call, session } from '../api.js';
import { button, h, heading, list, menu, rowOf } from '../dom.js';
import { parts } from '../form.js';
import { t } from '../i18n.js';
import { data, load } from '../store.js';
import { announce, ask, operate } from '../work.js';
import { projectOptions } from './create.js';
import { drop, nothing, problem, titled } from './tabbed.js';

export const ROLES = { admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' };
const EVERY = '*';

/** Fields for what somebody may do. */
const accessFields = (role, projects, roles = Object.keys(ROLES)) => [
  { name: 'role', type: 'pills', label: t('role'), value: role, options: roles.map((id) => [id, t(ROLES[id])]) },
  { name: 'every', type: 'toggle', label: t('all-projects'), value: projects.includes(EVERY), when: (values) => values.role !== 'admin' },
  { name: 'projects', type: 'many', label: t('projects'), options: projectOptions(), value: projects, when: (values) => values.role !== 'admin' && !values.every },
];
const projectsOf = (values) => (values.role === 'admin' || values.every ? [EVERY] : values.projects);

function add() {
  ask({
    title: t('user-add'),
    note: t('users-note'),
    submit: t('create'),
    fields: [
      { name: 'username', label: t('username'), hint: data.sso?.settings ? t('user-name-sso') : null, autocomplete: 'off' },
      { name: 'password', type: 'password', label: t('password'), hint: t('user-password-hint') },
      ...accessFields('operator', []),
    ],
    run(values, dialog) {
      const body = { username: values.username, password: values.password, role: values.role, allowed_projects: projectsOf(values), must_change_password: true };
      return operate(`${t('user-add')}: ${values.username}`, () => call('POST', ['auth', 'users'], { body }), { dialog, topics: ['users'] });
    },
  });
}

function put(user, access, label, dialog) {
  const body = { role: user.role, allowed_projects: user.allowed_projects, disabled: user.disabled, ...access };
  return operate(label, () => call('PUT', ['auth', 'users', user.username], { body }), { dialog, topics: ['users'] });
}

function edit(user) {
  const label = `${t('access')}: ${user.username}`;
  ask({
    title: label,
    note: t('user-change-note'),
    submit: t('save'),
    fields: accessFields(user.role, user.allowed_projects),
    run: (values, dialog) => put(user, { role: values.role, allowed_projects: projectsOf(values) }, label, dialog),
  });
}

function reset(user) {
  const label = `${t('user-reset')}: ${user.username}`;
  ask({
    title: label,
    note: t('user-reset-note'),
    submit: t('user-reset'),
    fields: [
      { name: 'password', type: 'password', label: t('password'), hint: t('user-password-hint') },
      { name: 'forget_second_factor', type: 'toggle', label: t('user-forget-factor'), hint: t('user-forget-factor-hint'), when: () => user.mfa_enabled },
    ],
    run: (values, dialog) => operate(label, () => call('POST', ['auth', 'users', user.username, 'reset'], { body: values }), { dialog, topics: ['users'] }),
  });
}

function setDisabled(user, disabled) {
  const label = `${t(disabled ? 'user-disable' : 'user-enable')}: ${user.username}`;
  if (!disabled) return put(user, { disabled }, label);
  return ask({ title: label, note: t('user-disable-note'), submit: t('disable'), danger: true, run: (_, dialog) => put(user, { disabled }, label, dialog) });
}

function userRow(user) {
  const projects = user.allowed_projects.includes(EVERY) ? t('all-projects') : user.allowed_projects.join(', ') || t('none');
  const [tone, state] = user.disabled ? ['muted', t('disabled')] : user.must_change_password ? ['warn', t('user-must-change')] : ['ok', t('active')];
  const isOwn = user.username === session.current.user.username;
  const links = (data.ssoLinks ?? []).filter((link) => link.username === user.username);
  return rowOf(h('span', { class: 'sq round', 'aria-hidden': 'true' }, user.username.slice(0, 1).toUpperCase()), titled(tone, user.username, state), [
    [t(ROLES[user.role]), projects, user.mfa_enabled && t('user-has-factor'), links.length > 0 && data.sso?.settings?.name].filter(Boolean).join(', '),
  ], !isOwn && button(t('edit'), () => edit(user)),
  !isOwn && menu(`${t('web-more')}: ${user.username}`, () => [
    { label: t('user-reset'), symbol: 'lock', run: () => reset(user) },
    ...links.map((link) => ({ label: t('sso-disconnect'), symbol: 'x', run: () => drop(link.email ?? link.username, ['auth', 'sso', 'links', link.id], ['ssoLinks'], t('sso-disconnect-note')) })),
    '-',
    { label: t(user.disabled ? 'user-enable' : 'user-disable'), symbol: 'power', danger: !user.disabled, run: () => setDisabled(user, !user.disabled) },
  ]));
}

function setUpSso() {
  const known = data.sso?.settings;
  const address = known?.address ?? location.origin;
  ask({
    title: t('sso'),
    note: t('sso-note', { address: `${address}/api/v1/auth/sso/callback` }),
    submit: t('save'),
    fields: [
      { name: 'name', label: t('name'), value: known?.name ?? 'Google', hint: t('sso-name-hint') },
      { name: 'issuer', label: t('sso-issuer'), value: known?.issuer ?? 'https://accounts.google.com', hint: t('sso-issuer-hint'), mono: true },
      { name: 'client_id', label: t('sso-client'), value: known?.client_id, mono: true },
      { name: 'client_secret', type: 'password', label: t('sso-secret'), hint: known ? t('secret-keep-hint') : null, optional: true },
      { name: 'address', label: t('sso-address'), value: address, hint: t('sso-address-hint'), mono: true },
      { name: 'domains', label: t('sso-domains'), value: known?.domains.join(', '), hint: t('sso-domains-hint'), placeholder: 'example.com', mono: true, optional: true },
      { name: 'trust_emails', type: 'toggle', label: t('sso-trust'), hint: t('sso-trust-hint'), value: known?.trust_emails },
      { name: 'create', type: 'toggle', label: t('sso-create'), hint: t('sso-create-hint'), value: Boolean(known?.new_users), when: (values) => values.domains !== '' },
      ...accessFields(known?.new_users?.role ?? 'read_only', known?.new_users?.allowed_projects ?? [], ['read_only', 'operator']).map((field) => ({ ...field, when: (values) => values.create && values.domains !== '' && (!field.when || field.when(values)) })),
    ],
    run(values, dialog) {
      const domains = parts(values.domains);
      const body = {
        name: values.name,
        issuer: values.issuer,
        client_id: values.client_id,
        address: values.address,
        domains,
        trust_emails: values.trust_emails,
        new_users: values.create && domains.length ? { role: values.role, allowed_projects: projectsOf(values) } : null,
      };
      if (values.client_secret) body.client_secret = values.client_secret;
      return operate(t('sso'), () => call('PUT', ['auth', 'sso', 'settings'], { body }), { dialog, topics: ['sso'] });
    },
  });
}

function signIn() {
  const known = data.sso?.settings;
  const about = known && [
    h('div', { class: 'detail mono' }, known.issuer),
    known.domains.length ? `${t('sso-domains')}: ${known.domains.join(', ')}` : t('sso-all-domains'),
    t(known.new_users ? 'sso-creates' : 'sso-only-known'),
  ];
  return [
    heading(t('sso')),
    h('div', { class: 'line-list' }, rowOf('key-round', titled(known ? 'ok' : 'muted', known?.name ?? t('sso-providers'), t(known ? 'web-active' : 'web-inactive')), about ?? t('sso-about'),
      button(t(known ? 'edit' : 'tailnet-join'), setUpSso),
      known && button(t('remove'), () => drop(known.name, ['auth', 'sso', 'settings'], ['sso'], t('sso-remove-note')), { kind: 'btn btn-ghost' }))),
  ];
}

const ATTRIBUTES = [['sAMAccountName', 'Active Directory'], ['uid', 'LDAP (uid)'], ['cn', 'LDAP (cn)']];

/** Lets people sign in with the password that a directory of the company knows. */
function setUpDirectory() {
  const known = data.directory?.settings;
  const attribute = known?.user_attribute ?? ATTRIBUTES[0][0];
  const attributes = ATTRIBUTES.some(([id]) => id === attribute) ? ATTRIBUTES : [...ATTRIBUTES, [attribute, attribute]];
  ask({
    title: t('directory'),
    note: t('directory-note'),
    submit: t('save'),
    fields: [
      { name: 'url', label: t('directory-url'), value: known?.url, placeholder: 'ldaps://dc.example.org', hint: t('directory-url-hint'), mono: true, check: (url) => (/^ldaps?:\/\/\S+$/.test(url) ? '' : t('directory-url-hint')) },
      { name: 'base_dn', label: t('directory-base'), value: known?.base_dn, placeholder: 'dc=example,dc=org', hint: t('directory-base-hint'), mono: true },
      { name: 'user_attribute', type: 'pills', label: t('directory-kind'), value: attribute, options: attributes },
      { name: 'bind_dn', label: t('directory-reader'), value: known?.bind_dn, placeholder: 'cn=reader,dc=example,dc=org', hint: t('directory-reader-hint'), mono: true, optional: true },
      { name: 'bind_password', type: 'password', label: t('directory-reader-password'), hint: known?.bind_dn ? t('secret-keep-hint') : null, optional: true, when: (values) => values.bind_dn !== '' },
      { name: 'admin_group', label: t('directory-admins'), value: known?.admin_group, placeholder: 'CN=VE Admins,OU=Groups,DC=example,DC=org', hint: t('directory-admins-hint'), mono: true, optional: true },
      { name: 'create', type: 'toggle', label: t('directory-everyone'), hint: t('directory-everyone-hint'), value: Boolean(known?.new_users), check: (create, values) => (create || values.admin_group ? '' : t('directory-nobody')) },
      ...accessFields(known?.new_users?.role ?? 'read_only', known?.new_users?.allowed_projects ?? [], ['read_only', 'operator']).map((field) => ({ ...field, when: (values) => values.create && (!field.when || field.when(values)) })),
      { name: 'ca_certificate', type: 'area', label: t('directory-ca'), hint: t('directory-ca-hint'), value: known?.ca_certificate, placeholder: '-----BEGIN CERTIFICATE-----', optional: true },
    ],
    run(values, dialog) {
      const body = {
        url: values.url,
        base_dn: values.base_dn,
        user_attribute: values.user_attribute,
        bind_dn: values.bind_dn || null,
        admin_group: values.admin_group || null,
        new_users: values.create ? { role: values.role, allowed_projects: projectsOf(values) } : null,
        ca_certificate: values.ca_certificate || null,
      };
      if (values.bind_dn && values.bind_password) body.bind_password = values.bind_password;
      return operate(t('directory'), () => call('PUT', ['auth', 'directory'], { body }), { dialog, topics: ['directory'] });
    },
  });
}

/** Looks somebody up, which shows whether the settings work. */
function tryDirectory() {
  ask({
    title: t('directory-test'),
    note: t('directory-test-note'),
    submit: t('directory-test'),
    fields: [{ name: 'username', label: t('username'), autocomplete: 'off' }],
    async run({ username }, dialog) {
      const answer = await call('POST', ['auth', 'directory', 'test'], { body: { username } }).finally(() => load('directory'));
      dialog.close();
      if (!answer.found) announce(t('directory-not-found', { name: username }), { tone: 'warn' });
      else if (!answer.role) announce(t('directory-found-out', { name: username }), { tone: 'warn' });
      else announce(t('directory-found', { name: username, role: t(ROLES[answer.role]) }));
    },
  });
}

function directory() {
  const known = data.directory?.settings;
  const failed = data.directory?.problem;
  const about = known && [
    h('div', { class: 'detail mono' }, known.url),
    known.base_dn,
    t(known.new_users ? 'directory-creates' : 'directory-only-group'),
    problem(failed),
  ];
  return [
    heading(t('directory')),
    h('div', { class: 'line-list' }, rowOf('users', titled(failed ? 'err' : known ? 'ok' : 'muted', t('directory-name'), t(failed ? 'status-error' : known ? 'web-active' : 'web-inactive')), about ?? t('directory-about'),
      button(t(known ? 'edit' : 'tailnet-join'), setUpDirectory),
      known && menu(`${t('web-more')}: ${t('directory')}`, () => [
        { label: t('directory-test'), symbol: 'search', run: tryDirectory },
        { label: t('remove'), symbol: 'trash-2', danger: true, run: () => drop(t('directory-name'), ['auth', 'directory'], ['directory'], t('directory-remove-note')) },
      ]))),
  ];
}

export default {
  label: 'users',
  topics: ['users', 'sso', 'ssoLinks', 'directory'],
  isFor: ({ isAdmin }) => isAdmin,
  show: () => [
    heading(t('users'), button(t('add'), add, { symbol: 'plus' })),
    h('p', { class: 'note' }, t('users-note')),
    list((data.users ?? []).map(userRow), nothing('users', 'nothing-found')),
    signIn(),
    directory(),
  ],
};
