// How this page looks, how it is protected, and one's own account.

import { applyLook, ACCENTS, look } from '../prefs.js';
import { render } from '../app.js';
import { call, session } from '../api.js';
import { button, h, heading, list, row, state } from '../dom.js';
import { mebibytes } from '../format.js';
import { language, setLanguage, t } from '../i18n.js';
import { data, load } from '../store.js';
import { begin } from '../sso.js';
import { announce, ask, explain, operate, reveal } from '../work.js';
import notices from './alerts.js';
import server from './machine.js';
import users from './people.js';
import { drop, tabbed } from './tabbed.js';
import vault from './vault.js';

const ACCESS = document.querySelector('meta[name="whiter-access"]')?.content ?? 'vpn';
const ACCESS_TONE = { vpn: 'ok', lan: 'warn', off: 'muted' };

function choices(label, entries) {
  return h('div', { class: 'form-group' }, h('span', { class: 'choice-label' }, label), h('div', { class: 'choices', role: 'group', 'aria-label': label }, entries.map(({ text, isActive, choose, color }) => {
    const sample = color && h('span', { class: 'choice-sample' });
    if (sample) sample.style.background = color;
    return h('button', { type: 'button', class: 'choice', 'aria-pressed': String(isActive), onclick: () => {
      choose();
      render();
    } }, sample, text);
  })));
}

function appearance() {
  return h('section', null, heading(t('web-look')), h('div', { class: 'card form-stack' },
    choices(t('theme'), [['dark', '#000000'], ['light', '#F2F5F9']].map(([theme, color]) => ({ text: t(`theme-${theme}`), color, isActive: look.theme === theme, choose: () => applyLook({ theme }) }))),
    choices(t('accent'), Object.entries(ACCENTS).map(([accent, colors]) => ({ text: t(`accent-${accent}`), color: colors[look.theme], isActive: look.accent === accent, choose: () => applyLook({ accent }) }))),
    choices(t('language'), [['tr', 'Türkçe'], ['en', 'English']].map(([id, text]) => ({ text, isActive: language === id, choose: () => setLanguage(id) })))));
}

function protection() {
  const line = (title, about, value, tone) => row(title, about, tone ? state([tone, value]) : h('span', null, value));
  const isEncrypted = location.protocol === 'https:';
  return h('section', null, heading(t('web-policy')), h('p', { class: 'note' }, t('web-policy-note')),
    h('div', { class: 'line-list' },
      line(t('web-access'), t('web-access-note'), t(`web-access-${ACCESS}`), ACCESS_TONE[ACCESS]),
      line(t('web-connection'), location.host, t(isEncrypted ? 'web-encrypted' : 'web-not-encrypted'), isEncrypted ? 'ok' : 'warn'),
      line(t('web-jit'), t('web-jit-note'), t('web-always'), 'ok'),
      line(t('web-lock'), t('web-lock-note'), t('web-minutes', { count: 15 })),
      line(t('web-version'), 'whiterd', data.health?.version ?? '')));
}

function changePassword() {
  ask({
    title: t('change-password'),
    note: t('password-note'),
    submit: t('change-password'),
    fields: [
      { name: 'old', type: 'password', label: t('password-old'), autocomplete: 'current-password' },
      { name: 'password', type: 'password', label: t('password-new'), hint: t('password-hint') },
      { name: 'again', type: 'password', label: t('password-again'), check: (again, values) => (again === values.password ? '' : t('password-differs')) },
    ],
    async run(values) {
      await call('POST', ['auth', 'password'], { body: { current_password: values.old, new_password: values.password } });
      session.end('web-password-changed');
    },
  });
}

function setUpSecondFactor() {
  ask({
    title: t('second-factor'),
    note: t('second-factor-note'),
    submit: t('web-continue'),
    fields: [{ name: 'password', type: 'password', label: t('password-old'), hint: t('web-second-factor-password'), autocomplete: 'current-password', optional: true }],
    async run(values, dialog) {
      const { secret_base32: secret } = await call('POST', ['auth', 'totp', 'enroll'], { body: values.password ? { current_password: values.password } : {} });
      dialog.close();
      reveal(t('secret-totp'), secret, () => ask({
        title: t('second-factor-confirm'),
        note: t('second-factor-note'),
        submit: t('second-factor-confirm'),
        fields: [{ name: 'code', label: t('login-code'), inputmode: 'numeric', mono: true, autocomplete: 'one-time-code' }],
        async run({ code }) {
          await call('POST', ['auth', 'totp', 'confirm'], { body: { code: code.replace(/\s/g, '') } });
          session.end('login-lost');
        },
      }));
    },
  });
}

function editQuota(quota) {
  ask({
    title: t('quota-edit'),
    submit: t('save'),
    fields: [
      { name: 'project_id', label: t('project-id'), value: quota?.project_id, placeholder: 'web' },
      { name: 'display_name', label: t('name'), value: quota?.display_name },
      { name: 'max_vcpus', type: 'number', label: 'vCPU', value: quota?.max_vcpus ?? 16, min: 0 },
      { name: 'memory', type: 'number', label: t('web-memory-mb'), value: quota?.max_memory_mib ?? 32768, min: 0 },
      { name: 'storage', type: 'number', label: t('web-storage-gb'), value: quota?.max_storage_gib ?? 500, min: 0 },
      { name: 'vlans', label: t('quota-vlans'), hint: t('quota-vlans-hint'), value: (quota?.allowed_vlans ?? []).join(', '), mono: true, optional: true, check: (vlans) => (/^[\d\s,]*$/.test(vlans) ? '' : t('field-number')) },
    ],
    run(values, dialog) {
      const body = {
        project_id: values.project_id,
        display_name: values.display_name,
        max_vcpus: values.max_vcpus,
        max_memory_mib: values.memory,
        max_storage_gib: values.storage,
        allowed_vlans: values.vlans.split(/[\s,]+/).filter(Boolean).map(Number),
      };
      return operate(`${t('quota-edit')}: ${values.project_id}`, () => call('POST', ['quotas'], { body }), { dialog, topics: ['quotas'] });
    },
  });
}

/** The account at Google or a company that also opens this one. */
function otherAccount({ username }) {
  const name = data.ssoOffer?.name;
  const link = (data.ssoLinks ?? []).find((one) => one.username === username);
  if (!name && !link) return null;
  const connect = () => begin(['auth', 'sso', 'links'], name, () => load('ssoLinks')).catch((error) => announce(explain(error), { tone: 'err' }));
  return row(name ?? t('sso'), link ? [t('connected'), link.email].filter(Boolean).join(' · ') : t('sso-connect-note'),
    link ? button(t('sso-disconnect'), () => drop(name ?? link.email ?? username, ['auth', 'sso', 'links', link.id], ['ssoLinks'], t('sso-disconnect-note'))) : button(t('sso-connect'), connect));
}

function general() {
  const { user } = session.current;
  const role = { admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' }[user.role];
  const account = h('section', null, heading(t('web-account')),
    h('div', { class: 'line-list' }, row(user.username, t(role), button(t('change-password'), changePassword), button(t('second-factor'), setUpSecondFactor)), otherAccount(user)));
  const projects = h('section', null, heading(t('projects'), session.isAdmin && button(t('add'), () => editQuota(null), { symbol: 'plus' })), list((data.quotas ?? []).map((quota) => row(
    [h('span', null, quota.display_name || quota.project_id), h('span', { class: 'quiet' }, quota.project_id)],
    [`${quota.max_vcpus} vCPU`, mebibytes(quota.max_memory_mib), `${quota.max_storage_gib} GB`, quota.allowed_vlans?.length && `VLAN ${quota.allowed_vlans.join(', ')}`].filter(Boolean).join(' · '),
    session.isAdmin && button(t('edit'), () => editQuota(quota)))), t('projects-empty')));
  return h('div', { class: 'columns' }, h('div', { class: 'view' }, appearance(), account, projects), protection());
}

export default {
  ...tabbed('settings', 'web-tab-settings', { general: { label: 'web-general', topics: ['quotas', 'health', 'ssoOffer', 'ssoLinks'], show: general }, users, notices, vault, server }),
  topics: ['quotas', 'health', 'ssoOffer', 'ssoLinks'],
};
