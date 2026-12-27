// How this page looks, how it is protected, and one's own account.

import { applyLook, ACCENTS, look } from '../prefs.js';
import { render } from '../app.js';
import { call, session } from '../api.js';
import { button, fill, h, heading, list, row } from '../dom.js';
import { mebibytes } from '../format.js';
import { language, setLanguage, t } from '../i18n.js';
import { data } from '../store.js';
import { ask, operate, reveal } from '../work.js';

const ACCESS = document.querySelector('meta[name="whiter-access"]')?.content ?? 'vpn';
const ACCESS_TONE = { vpn: 'ok', lan: 'warn', off: 'muted' };

function choices(label, entries) {
  return h('div', { class: 'form-group' }, h('span', { class: 'choice-label' }, label), h('div', { class: 'choice-grid', role: 'group', 'aria-label': label }, entries.map(({ text, isActive, choose, color }) => {
    const sample = color && h('span', { class: 'choice-sample' });
    if (sample) sample.style.background = color;
    return h('button', { type: 'button', class: 'visual-choice', 'aria-pressed': String(isActive), onclick: () => {
      choose();
      render();
    } }, sample, text);
  })));
}

function appearance() {
  return h('div', { class: 'inspector' }, h('h2', { class: 'section-title' }, t('web-look')),
    choices(t('theme'), [['dark', '#000000'], ['light', '#F2F5F9']].map(([theme, color]) => ({ text: t(`theme-${theme}`), color, isActive: look.theme === theme, choose: () => applyLook({ theme }) }))),
    choices(t('accent'), Object.entries(ACCENTS).map(([accent, colors]) => ({ text: t(`accent-${accent}`), color: colors[look.theme], isActive: look.accent === accent, choose: () => applyLook({ accent }) }))),
    choices(t('language'), [['tr', 'Türkçe'], ['en', 'English']].map(([id, text]) => ({ text, isActive: language === id, choose: () => setLanguage(id) }))));
}

function protection() {
  const line = (title, about, value, tone) => row(h('strong', null, title), h('div', { class: 'detail' }, about), h('span', { class: tone ? `state-text-${tone}` : 'mono' }, value));
  const isEncrypted = location.protocol === 'https:';
  return h('div', { class: 'inspector' }, h('h2', { class: 'section-title' }, t('web-policy')), h('p', { class: 'form-hint' }, t('web-policy-note')),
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

function build() {
  const { user } = session.current;
  const projects = h('div');
  const policy = h('div');
  const role = { admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' }[user.role];
  const account = h('div', { class: 'inspector' }, h('div', { class: 'inspector-head' }, h('h2', { class: 'section-title' }, t('web-account')), h('span', { class: 'mono detail' }, `${user.username} · ${t(role)}`)),
    h('div', { class: 'inspector-actions' }, button(t('change-password'), changePassword, { symbol: 'lock' }), button(t('second-factor'), setUpSecondFactor, { symbol: 'shield-alert' }), button(t('log-out'), () => session.end(''), { symbol: 'log-out' })),
    h('p', { class: 'form-hint' }, t('web-more-in-client')));
  let seen = '';
  return {
    element: h('section', { class: 'workspace-split' }, h('div', { class: 'stack' }, appearance(), account), h('div', { class: 'stack' }, policy, projects)),
    update() {
      const now = JSON.stringify([data.quotas ?? null, data.health?.version]);
      if (now === seen) return;
      seen = now;
      fill(policy, protection());
      fill(projects, heading(t('projects'), session.isAdmin && button(t('add'), () => editQuota(null), { symbol: 'plus' })), list((data.quotas ?? []).map((quota) => row(
        h('span', { class: 'with-dot' }, h('strong', null, quota.display_name || quota.project_id), h('span', { class: 'quiet mono' }, quota.project_id)),
        [`${quota.max_vcpus} vCPU`, mebibytes(quota.max_memory_mib), `${quota.max_storage_gib} GB`, quota.allowed_vlans?.length && `VLAN ${quota.allowed_vlans.join(', ')}`].filter(Boolean).join(' · '),
        session.isAdmin && button(t('edit'), () => editQuota(quota)))), t('projects-empty')));
    },
  };
}

export default { build, topics: ['quotas', 'health'] };
