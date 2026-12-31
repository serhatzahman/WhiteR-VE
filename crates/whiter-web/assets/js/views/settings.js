// How this page looks, how it is protected, and one's own account.

import { applyLook, ACCENTS, look, metalOf } from '../prefs.js';
import { render } from '../app.js';
import { ApiError, call, session } from '../api.js';
import { button, h, heading, icon, list, rowOf, segments, state } from '../dom.js';
import { mebibytes, time } from '../format.js';
import { language, setLanguage, t } from '../i18n.js';
import { add as makePasskey, isGivenUp, offered } from '../passkey.js';
import { data, load } from '../store.js';
import { begin } from '../sso.js';
import { announce, ask, explain, operate, reveal } from '../work.js';
import notices from './alerts.js';
import checkup from './checkup.js';
import server from './machine.js';
import users from './people.js';
import { counted, drop, removal, tabbed } from './tabbed.js';
import vault from './vault.js';

const ACCESS = document.querySelector('meta[name="whiter-access"]')?.content ?? 'vpn';
const ACCESS_TONE = { vpn: 'ok', lan: 'warn', off: 'muted' };

/** One thing that can be set: what it is, what it does, and the control. */
const setting = (name, about, control) => h('div', { class: 'setting' }, h('div', { class: 'line-main' }, h('div', { class: 'line-title' }, name), about && h('div', { class: 'detail' }, about)), control);

function appearance() {
  const themes = segments(t('theme'), ['dark', 'light', 'system'].map((theme) => [theme, t(`theme-${theme}`)]), () => look.theme, (theme) => {
    applyLook({ theme });
    render();
  });
  const accents = h('div', { class: 'swatches', role: 'group', 'aria-label': t('accent') }, Object.entries(ACCENTS).map(([accent, colors]) => {
    const isChosen = look.accent === accent;
    const sample = h('span', null, isChosen && icon('check'));
    sample.style.background = metalOf(colors[look.shown]);
    sample.style.color = look.shown === 'dark' ? colors.onDark : colors.onLight;
    return h('button', { type: 'button', class: 'swatch', 'aria-pressed': String(isChosen), onclick: () => {
      applyLook({ accent });
      render();
    } }, sample, h('span', null, t(`accent-${accent}`)));
  }));
  const tongue = h('select', { class: 'select', 'aria-label': t('language'), onchange: () => {
    setLanguage(tongue.value);
    render();
  } }, [['tr', 'Türkçe'], ['en', 'English']].map(([id, text]) => h('option', { value: id, selected: language === id }, text)));
  return [heading(t('web-look')), h('div', { class: 'line-list' },
    setting(t('theme'), t('web-theme-about'), themes),
    setting(t('accent'), t('web-accent-about'), accents),
    setting(t('language'), t('web-language-about'), tongue))];
}

/** Opens the pages for the network of the host, or for its VPNs only. */
function changeAccess(current) {
  ask({
    title: t('web-access-change'),
    note: t('web-access-change-note'),
    submit: t('save'),
    fields: [{ name: 'access', type: 'pills', label: t('web-access'), options: ['vpn', 'lan'].map((access) => [access, t(`web-access-${access}`)]), value: current }],
    run: ({ access }, dialog) => operate(`${t('web-access')}: ${t(`web-access-${access}`)}`, () => call('PUT', ['web', 'access'], { body: { access } }), { dialog, topics: ['webAccess'] }),
  });
}

function protection() {
  const line = (symbol, title, about, value, tone, ...controls) => rowOf(symbol, title, about, tone ? state([tone, value]) : h('span', { class: 'figure' }, value), ...controls);
  const isEncrypted = location.protocol === 'https:';
  // The page was built with what applied when it was opened.
  const access = data.webAccess?.access ?? ACCESS;
  const mayChange = session.isAdmin && data.webAccess && !data.webAccess.fixed;
  return [heading(t('web-policy')), h('p', { class: 'note' }, t('web-policy-note')),
    h('div', { class: 'line-list' },
      line('waypoints', t('web-access'), t('web-access-note'), t(`web-access-${access}`), ACCESS_TONE[access], mayChange && button(t('edit'), () => changeAccess(access))),
      line('lock', t('web-connection'), location.host, t(isEncrypted ? 'web-encrypted' : 'web-not-encrypted'), isEncrypted ? 'ok' : 'warn'),
      line('clipboard-check', t('web-jit'), t('web-jit-note'), t('web-always'), 'ok'),
      line('clock', t('web-lock'), t('web-lock-note'), t('web-minutes', { count: 15 })),
      line('info', t('web-version'), 'whiterd', data.health?.version ?? ''))];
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
  return rowOf('key-round', name ?? t('sso'), link ? [t('connected'), link.email].filter(Boolean).join(', ') : t('sso-connect-note'),
    link ? button(t('sso-disconnect'), () => drop(name ?? link.email ?? username, ['auth', 'sso', 'links', link.id], ['ssoLinks'], t('sso-disconnect-note'))) : button(t('sso-connect'), connect));
}

function addPasskey() {
  ask({
    title: t('passkey-add'),
    note: t('passkey-add-note'),
    submit: t('web-continue'),
    fields: [
      { name: 'name', label: t('name'), hint: t('passkey-name-hint') },
      { name: 'password', type: 'password', label: t('password-old'), autocomplete: 'current-password' },
    ],
    async run(values, dialog) {
      try {
        await makePasskey(values.name, values.password);
      } catch (error) {
        // Somebody who closes the question of the browser may try again.
        if (isGivenUp(error)) return;
        if (error instanceof ApiError && error.code !== 'passkey_unsupported') throw error;
        throw new Error(t(error.name === 'InvalidStateError' ? 'passkey-exists' : 'passkey-failed'));
      }
      dialog.close();
      announce(t('passkey-added'));
      load('passkeys');
    },
  });
}

/** Ways to log in without the password. They only work under the name they were made for. */
function passkeys() {
  const known = data.passkeys ?? [];
  const canAdd = offered();
  return [heading(t('passkeys'), canAdd && button(t('add'), addPasskey, { symbol: 'plus' })),
    h('p', { class: 'note' }, t(canAdd ? 'passkeys-note' : 'passkeys-unavailable')),
    list(known.map((one) => rowOf('key-round', one.name, [one.host, one.last_used_utc ? t('passkey-used', { when: time(one.last_used_utc) }) : t('passkey-unused')].join(', '),
      removal(one.name, ['auth', 'passkeys', one.id], ['passkeys'], t('passkey-remove-note')))), t('passkeys-empty'))];
}

function account() {
  const { user } = session.current;
  const role = { admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' }[user.role];
  const initial = h('span', { class: 'sq round', 'aria-hidden': 'true' }, user.username.slice(0, 1).toUpperCase());
  return [heading(t('web-account')),
    h('div', { class: 'line-list' }, rowOf(initial, user.username, t(role), button(t('change-password'), changePassword), button(t('second-factor'), setUpSecondFactor)), otherAccount(user)), ...passkeys()];
}

function projects() {
  const known = data.quotas ?? [];
  return [heading(counted(t('projects'), known.length > 0 && t('web-projects-count', { count: known.length })), session.isAdmin && button(t('add'), () => editQuota(null), { symbol: 'plus' })), list(known.map((quota) => rowOf('folder',
    [h('span', null, quota.display_name || quota.project_id), h('span', { class: 'quiet' }, quota.project_id)],
    [`${quota.max_vcpus} vCPU`, mebibytes(quota.max_memory_mib), `${quota.max_storage_gib} GB`, quota.allowed_vlans?.length && `VLAN ${quota.allowed_vlans.join(', ')}`].filter(Boolean).join(', '),
    session.isAdmin && button(t('edit'), () => editQuota(quota)))), t('projects-empty'))];
}

const PARTS = {
  look: { label: 'web-look', symbol: 'monitor', topics: [], extra: () => [look.theme, look.accent, look.shown, language], show: appearance },
  account: { label: 'web-account', symbol: 'user', topics: ['ssoOffer', 'ssoLinks', 'passkeys'], show: account },
  users: { ...users, symbol: 'users' },
  projects: { label: 'projects', symbol: 'folder', topics: ['quotas'], show: projects },
  security: { label: 'web-policy', symbol: 'shield-check', topics: ['health', 'webAccess'], show: protection },
  notices: { ...notices, symbol: 'bell' },
  vault: { ...vault, symbol: 'key-round' },
  server: { ...server, symbol: 'circle-arrow-up' },
  checkup: { ...checkup, symbol: 'clipboard-check' },
};

export default {
  ...tabbed('settings', 'web-tab-settings', PARTS, { hasSide: true, aliases: { general: 'look' } }),
  topics: ['quotas', 'health', 'webAccess', 'ssoOffer', 'ssoLinks', 'passkeys'],
};
