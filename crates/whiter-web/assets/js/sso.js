// Signing in with an account of somebody else, such as a company or Google.

import { call } from './api.js';
import { button, h } from './dom.js';
import { t } from './i18n.js';
import { explain, open } from './work.js';

const TICKET = 'whiter.sso';
const POLL = 1500;

/** Waits until the browser is done at the provider. */
async function outcome(ticket, isWanted = () => true) {
  while (isWanted()) {
    const answer = await call('POST', ['auth', 'sso', 'finish'], { query: { ticket } });
    if (answer.status !== 'waiting') return answer;
    await new Promise((resolve) => setTimeout(resolve, POLL));
  }
  return null;
}

/** What has been begun before this page went to the provider, if anything. */
export function resume() {
  const ticket = sessionStorage.getItem(TICKET);
  sessionStorage.removeItem(TICKET);
  return ticket ? outcome(ticket) : null;
}

/**
 * Goes to the provider. If this page is not at the address that the provider knows, it stays here
 * and shows a code, and `done` gets the answer.
 */
export async function begin(path, name, done) {
  const begun = await call('POST', path, { credentials: 'same-origin' });
  if (!begun.code) {
    sessionStorage.setItem(TICKET, begun.ticket);
    location.assign(begun.url);
    return;
  }
  let isOpen = true;
  const problem = h('div', { class: 'form-error', role: 'alert', hidden: true });
  const dialog = open(t('sso-log-in', { name }), (close) => h('div', { class: 'form-stack' },
    h('p', { class: 'note' }, t('sso-code-note')),
    h('p', { class: 'sso-code' }, begun.code),
    problem,
    h('div', { class: 'sheet-actions' }, h('a', { class: 'btn btn-main', href: begun.url, target: '_blank', rel: 'noopener noreferrer' }, t('sso-open', { name })), button(t('cancel'), close))), { onclose: () => { isOpen = false; } });
  try {
    const answer = await outcome(begun.ticket, () => isOpen);
    dialog.close();
    if (answer) done(answer);
  } catch (error) {
    problem.textContent = explain(error);
    problem.hidden = false;
  }
}
