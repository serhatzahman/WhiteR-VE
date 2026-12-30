// Runs what someone has asked for, and says what became of it.

import { ApiError, call, guarded, session } from './api.js';
import { button, dot, fill, h, iconButton } from './dom.js';
import { Form } from './form.js';
import { t } from './i18n.js';
import { finished, load } from './store.js';

const bar = h('div', { class: 'toast', role: 'status', 'aria-live': 'polite', hidden: true });
export const feedback = bar;

/** Good news needs no answer. */
const GOOD_NEWS = 6000;
let quiet = null;

export function hush() {
  clearTimeout(quiet);
  bar.hidden = true;
  fill(bar);
}

export function announce(text, { tone = 'ok', stop, act } = {}) {
  clearTimeout(quiet);
  if (tone === 'ok') quiet = setTimeout(hush, GOOD_NEWS);
  const giveUp = stop && button(t('cancel'), () => {
    stop();
    hush();
  });
  fill(bar, dot(tone), h('span', { class: 'toast-text' }, text), act, giveUp, iconButton('x', t('close'), hush));
  bar.hidden = false;
}

/** Whether the person at this page may approve what they asked for themselves. */
export const approvesOwn = (ticket) => ticket.self_approval === true && session.isAdmin && ticket.requested_by === session.current?.user.username;

/**
 * Says who has to approve something. On a cluster with one administrator that is the person who
 * asked, who can do it right here.
 */
export function awaitApproval(label, ticket, stop) {
  const isOwn = approvesOwn(ticket);
  const approve = isOwn && button(t('approve'), () => {
    approve.disabled = true;
    call('POST', ['jit', 'requests', ticket.id, 'approve']).catch((error) => announce(`${label}: ${explain(error)}`, { tone: 'err' }));
  }, { kind: 'btn btn-main' });
  announce(`${label}: ${t(isOwn ? 'job-awaits-own-approval' : 'job-awaits-approval')}`, { tone: 'warn', stop, act: approve });
  load('approvals');
}

export function explain(error) {
  const known = {
    unreachable: 'web-unreachable',
    denied: 'web-denied',
    consumed: 'web-already-approved',
    password_wrong: 'web-password-wrong',
    expired: 'web-expired',
    given_up: 'web-given-up',
    stopped: 'web-stopped',
    too_many_requests: 'web-too-many',
  };
  if (known[error.code]) return t(known[error.code]);
  if (error instanceof ApiError || error instanceof Error) return error.message || t('status-error');
  return String(error);
}

/**
 * `send` gets a function for `guarded`. If the answer is a long task, it is followed to its end.
 * Errors before that are thrown if there is a dialog that can show them.
 */
export async function operate(label, send, { topics = [], dialog, done } = {}) {
  let answer;
  const asked = (ticket, stop) => {
    dialog?.close();
    dialog = null;
    awaitApproval(label, ticket, stop);
  };
  try {
    answer = await send(asked);
  } catch (error) {
    if (dialog) throw error;
    announce(`${label}: ${explain(error)}`, { tone: 'err' });
    load('approvals');
    return;
  }
  dialog?.close();
  try {
    if (answer?.state === 'running' && answer.id && answer.action) {
      announce(`${label}: ${t('job-working')}`, { tone: 'warn' });
      load('tasks');
      answer = await finished(answer);
    }
    announce(`${label}: ${t('job-done')}`);
    done?.(answer);
  } catch (error) {
    announce(`${label}: ${explain(error)}`, { tone: 'err' });
  }
  load(...topics, 'tasks', 'approvals');
}

/** A plain request without a dialog. */
export function request(label, method, path, body, more) {
  return operate(label, () => call(method, path, { body, node: more?.node }), more);
}

/** Shows a dialog. `build` gets a function that closes it and returns its content. */
export function open(title, build, { onclose } = {}) {
  const dialog = h('dialog', { class: 'sheet', 'aria-label': title });
  const close = () => dialog.close();
  dialog.addEventListener('close', () => {
    dialog.remove();
    onclose?.();
  });
  // A click beside it, but not one that began in a field.
  let began = null;
  dialog.addEventListener('pointerdown', (event) => { began = event.target; });
  dialog.addEventListener('click', (event) => event.target === dialog && began === dialog && close());
  append(dialog, h('div', { class: 'sheet-body' }, h('h2', null, title), build(close)));
  document.body.append(dialog);
  dialog.showModal();
  return { close, element: dialog };
}

const append = (parent, child) => parent.append(child);

/**
 * Asks for the values of `fields`, then calls `run` with them and with the options for `operate`.
 * Without fields it asks for a confirmation.
 */
export function ask({ title, note, fields = [], submit, danger = false, run }) {
  const form = new Form(fields);
  const problem = h('div', { class: 'form-error', role: 'alert', hidden: true });
  const go = h('button', { type: 'submit', class: danger ? 'btn btn-danger' : 'btn btn-main' }, submit);
  let dialog = null;
  const send = async (event) => {
    event.preventDefault();
    const values = form.check();
    if (!values) return;
    go.disabled = true;
    problem.hidden = true;
    try {
      await run(values, { close: () => dialog.close() });
    } catch (error) {
      problem.textContent = explain(error);
      problem.hidden = false;
    }
    go.disabled = false;
  };
  dialog = open(title, (close) => h('form', { class: 'form-stack', novalidate: true, onsubmit: send },
    note && h('p', { class: 'note' }, note),
    problem,
    form.element,
    h('div', { class: 'sheet-actions' }, go, h('button', { type: 'button', class: 'btn', onclick: close }, t('cancel')))));
  const first = form.element.querySelector('input, select, textarea');
  (first ?? go).focus();
}

/** Confirms something that may need the approval of another person. */
export function askGuarded({ guard, method, path, body, query, label, topics, done, ...about }) {
  ask({
    ...about,
    title: about.title ?? label,
    danger: true,
    run: (values, dialog) => operate(label, (asked) => guarded(guard, method, path, body?.(values), asked, query?.(values)), { topics, dialog, done }),
  });
}

/** What the server only shows once. `next` is called when it has been closed. */
export function reveal(note, value, next) {
  const field = h('textarea', { class: 'field mono secret', readonly: true, rows: Math.min(8, Math.ceil(value.length / 44)), value, 'aria-label': t('secret-title') });
  const copy = async () => {
    field.select();
    try {
      await navigator.clipboard.writeText(value);
    } catch {
      // The text is selected, so that it can be copied by hand.
    }
  };
  open(t('secret-title'), (close) => h('div', { class: 'form-stack' }, h('p', { class: 'note' }, note), field,
    h('div', { class: 'sheet-actions' }, button(t('secret-kept'), close, { kind: 'btn btn-main' }), button(t('web-copy'), copy, { symbol: 'copy' }))), { onclose: next });
}
