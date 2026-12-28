// A page with tabs, each of which shows lists of what the server knows.

import { call, session } from '../api.js';
import { address } from '../app.js';
import { button, fill, h, pageHead, showTabs, state } from '../dom.js';
import { t } from '../i18n.js';
import { data, errors, need, scope } from '../store.js';
import { ask, operate } from '../work.js';

/** Asks once more, and then deletes something that can be made again. */
export function drop(name, path, topics, note = t('remove-note'), more = {}) {
  const label = t('remove-title', { name });
  ask({ title: label, note, submit: t('remove'), danger: true, run: (_, dialog) => operate(label, () => call('DELETE', path, more), { dialog, topics }) });
}

export const removal = (...about) => button(t('remove'), () => drop(...about), { kind: 'btn btn-ghost' });
export const titled = (tone, name, text) => [h('span', null, name), text && state([tone, text])];
export const nothing = (topic, key) => (errors[topic] ? t(errors[topic].status === 403 ? 'web-not-allowed' : 'web-unavailable') : data[topic] === undefined ? t('loading') : t(key));
export const problem = (text) => text && h('div', { class: 'err-text' }, text);

/**
 * `parts` has for each tab a `label`, its `topics`, and `show`, which returns its content. `extra`
 * returns what else its content depends on, and `isFor` tells whether the account may see it.
 */
export function tabbed(id, title, parts) {
  const build = () => {
    const known = Object.entries(parts).filter(([, { isFor }]) => !isFor || isFor(session));
    const [[first]] = known;
    let part = first;
    let seen = '';
    const tabs = h('nav', { class: 'tabs', 'aria-label': t(title), hidden: known.length < 2 });
    const body = h('div', { class: 'tab-body' });
    return {
      element: h('div', { class: 'view' }, pageHead(t(title)), tabs, body),
      shown([wanted]) {
        part = known.some(([one]) => one === wanted) ? wanted : first;
        parts[part].enter?.();
      },
      update() {
        const { topics, show, extra } = parts[part];
        need(...topics);
        showTabs(tabs, known.map(([one, { label }]) => [one, address(id, ...(one === first ? [] : [one])), t(label)]), part);
        const now = JSON.stringify([part, scope.project, topics.map((topic) => [data[topic] ?? null, data[topic] === undefined, errors[topic]?.status]), extra?.()]);
        if (now === seen) return;
        seen = now;
        fill(body, show());
      },
    };
  };
  return { build };
}
