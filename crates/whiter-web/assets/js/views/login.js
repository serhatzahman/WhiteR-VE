// Signing in, and choosing a password of one's own the first time.

import { brand, enter, lookMenu, render } from '../app.js';
import { call, session } from '../api.js';
import { h, state } from '../dom.js';
import { Form } from '../form.js';
import { t } from '../i18n.js';
import { explain } from '../work.js';

let lastUser = '';

function card(note, fields, submit, send) {
  const form = new Form(fields);
  const problem = h('div', { class: 'form-info', role: 'alert', hidden: !note }, note);
  const go = h('button', { type: 'submit', class: 'btn btn-main' }, submit);
  const onsubmit = async (event) => {
    event.preventDefault();
    const values = form.check();
    if (!values) return;
    go.disabled = true;
    go.textContent = t('login-busy');
    try {
      await send(values);
    } catch (error) {
      problem.className = 'form-error';
      problem.textContent = error.status === 401 && !error.code.startsWith('password') ? t('web-login-wrong') : explain(error);
      problem.hidden = false;
    }
    go.disabled = false;
    go.textContent = submit;
  };
  const isEncrypted = location.protocol === 'https:';
  return h('main', { class: 'login-page' },
    h('form', { class: 'login-wrap', novalidate: true, onsubmit },
      h('h1', null, brand('large')),
      problem, form.element, go,
      h('div', { class: 'login-foot' }, h('span', null, location.host), state([isEncrypted ? 'ok' : 'warn', t(isEncrypted ? 'web-encrypted' : 'web-not-encrypted')]))),
    lookMenu());
}

function newPassword() {
  const { user } = session.current;
  return card(t('web-password-choose'), [
    { name: 'old', type: 'password', label: t('password-old'), autocomplete: 'current-password' },
    { name: 'password', type: 'password', label: t('password-new'), hint: t('password-hint') },
    { name: 'again', type: 'password', label: t('password-again'), check: (again, values) => (again === values.password ? '' : t('password-differs')) },
  ], t('change-password'), async (values) => {
    await call('POST', ['auth', 'password'], { body: { current_password: values.old, new_password: values.password } });
    // All sessions have ended with the old password.
    session.current = null;
    session.open(await call('POST', ['auth', 'login'], { body: { username: user.username, password: values.password } }));
    enter();
  });
}

export default function login(reason) {
  if (session.current) return newPassword();
  return card(reason ? t(reason) : '', [
    { name: 'user', label: t('username'), value: lastUser, autocomplete: 'username' },
    { name: 'password', type: 'password', label: t('password'), autocomplete: 'current-password' },
    { name: 'code', label: t('login-code'), hint: t('login-code-hint'), mono: true, optional: true, autocomplete: 'one-time-code', inputmode: 'numeric' },
  ], t('log-in'), async (values) => {
    lastUser = values.user;
    const body = { username: values.user, password: values.password };
    if (values.code) body.totp_code = values.code.replace(/\s/g, '');
    session.open(await call('POST', ['auth', 'login'], { body }));
    if (session.current.user.must_change_password) render();
    else enter();
  });
}
