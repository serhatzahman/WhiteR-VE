// A page that says in one sentence how things stand, and shows its parts below each other.

import { call, session } from '../api.js';
import { address } from '../app.js';
import { button, fill, h, icon, state, sync } from '../dom.js';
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
/** A title with how many there are of it. */
export const counted = (title, count) => [title, count && h('small', null, count)];

/**
 * `parts` has for each part a `label`, its `topics`, and `show`, which returns its content. `extra`
 * returns what else its content depends on, `isFor` tells whether the account may see it, and
 * `symbol` is its icon in the list at the side.
 *
 * `verdict` returns the sentence at the top and what explains it, `action` what the page is mostly
 * used for, and `top` builds the figures above the parts. With `hasSide` a list at the side leads to
 * the parts. `aliases` are the names that parts had before.
 */
export function tabbed(id, title, parts, { verdict, action, top, hasSide = false, aliases = {} } = {}) {
  const build = () => {
    const known = Object.entries(parts).filter(([, { isFor }]) => !isFor || isFor(session));
    const name = h('h1', { tabindex: '-1' }, t(title));
    const about = h('p', { class: 'page-about', hidden: true });
    const actions = h('div', { class: 'actions' });
    const figures = top?.();
    const sections = Object.fromEntries(known.map(([one, { label }]) => [one, h('section', { class: 'part', id: `${id}-${one}`, 'aria-label': t(label) })]));
    const side = hasSide && h('nav', { class: 'side', 'aria-label': t(title) });
    const body = h('div', { class: 'parts' }, Object.values(sections));
    const seen = {};
    let current = known[0][0];
    return {
      element: h('div', { class: 'view' },
        h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, name, about), actions),
        figures?.element,
        side ? h('div', { class: 'with-side' }, side, body) : body),
      shown([part]) {
        const wanted = aliases[part] ?? part;
        for (const [, { enter }] of known) enter?.();
        if (!sections[wanted]) return;
        current = wanted;
        // An entry that has been left before goes back to where it was.
        if (!history.state?.y) requestAnimationFrame(() => sections[wanted].scrollIntoView({ block: 'start' }));
      },
      update() {
        need(...known.flatMap(([, { topics }]) => topics));
        const [headline, words] = verdict?.() ?? [t(title)];
        if (name.textContent !== headline) name.textContent = headline;
        about.textContent = words ?? '';
        about.hidden = !words;
        sync(actions, action?.());
        figures?.update();
        if (side) sync(side, known.map(([one, { label, symbol }]) => h('a', { key: one, href: address(id, one), 'aria-current': one === current ? 'true' : null }, symbol && icon(symbol), h('span', null, t(label)))));
        for (const [one, { topics, show, extra }] of known) {
          const now = JSON.stringify([scope.project, topics.map((topic) => [data[topic] ?? null, data[topic] === undefined, errors[topic]?.status]), extra?.()]);
          if (now === seen[one]) continue;
          seen[one] = now;
          fill(sections[one], show());
        }
      },
    };
  };
  return { build };
}
