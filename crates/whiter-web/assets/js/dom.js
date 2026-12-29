// Builds elements. Text from the server only ever becomes text, never markup.

import { percent } from './format.js';
import icons from './icons.js';

const SVG = 'http://www.w3.org/2000/svg';

function append(parent, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    parent.append(child instanceof Node ? child : String(child));
  }
  return parent;
}

/**
 * `h('button', { class: 'btn', onclick: … }, 'Text')`. Attributes that are null or false are left out.
 * `key` tells `sync` which element is the same one as before.
 */
export function h(tag, attributes, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes ?? {})) {
    if (value === null || value === undefined || value === false) continue;
    if (name.startsWith('on')) {
      element.addEventListener(name.slice(2), value);
      element.listens = true;
    } else if (name === 'key') element.key = value;
    else if (name === 'value') element.value = value;
    else element.setAttribute(name, value === true ? '' : value);
  }
  return append(element, children);
}

export function s(tag, attributes, ...children) {
  const element = document.createElementNS(SVG, tag);
  for (const [name, value] of Object.entries(attributes ?? {})) element.setAttribute(name, value);
  return append(element, children);
}

export function fill(element, ...children) {
  element.replaceChildren();
  return append(element, children);
}

/** Without a key, an element that listens may do something else than the one before. */
const isSame = (before, after) => before.nodeName === after.nodeName && before.key === after.key
  && (after.key !== undefined || !(before.listens || after.listens));

function adopt(before, after) {
  if (before.nodeType !== Node.ELEMENT_NODE) {
    if (before.data !== after.data) before.data = after.data;
    return;
  }
  for (const { name } of [...before.attributes]) if (!after.hasAttribute(name)) before.removeAttribute(name);
  for (const { name, value } of after.attributes) {
    // The page may not set the attribute, but a script may set the style.
    if (name === 'style') before.style.cssText = after.style.cssText;
    else if (before.getAttribute(name) !== value) before.setAttribute(name, value);
  }
  adoptChildren(before, after);
}

function adoptChildren(before, after) {
  const known = new Map([...before.childNodes].filter((child) => child.key !== undefined).map((child) => [child.key, child]));
  let at = before.firstChild;
  for (const child of [...after.childNodes]) {
    const match = child.key === undefined ? at : known.get(child.key);
    if (match && isSame(match, child)) {
      if (match === at) at = at.nextSibling;
      else before.insertBefore(match, at);
      adopt(match, child);
    } else {
      before.insertBefore(child, at);
    }
  }
  while (at) {
    const next = at.nextSibling;
    at.remove();
    at = next;
  }
}

/**
 * Shows `children` like `fill`, but keeps the elements that are still there. That way nothing is
 * replaced under a pointer or a focus when a measurement arrives.
 */
export function sync(element, ...children) {
  const focused = document.activeElement;
  adoptChildren(element, append(document.createDocumentFragment(), children));
  if (focused && focused !== document.activeElement && element.contains(focused)) focused.focus({ preventScroll: true });
  return element;
}

export function icon(name) {
  const shapes = icons[name].map(([tag, attributes]) => s(tag, attributes));
  return s('svg', { class: 'ic', viewBox: '0 0 24 24', 'aria-hidden': 'true' }, shapes);
}

export function dot(tone) {
  return h('span', { class: `dot ${tone}`, 'aria-hidden': 'true' });
}

export function button(label, onclick, { kind = 'btn', symbol, title, disabled } = {}) {
  return h('button', { type: 'button', key: `${label} ${title ?? ''}`, class: kind, onclick, title, disabled }, symbol && icon(symbol), h('span', null, label));
}

export function iconButton(symbol, label, onclick, { kind = 'btn btn-ghost', disabled } = {}) {
  return h('button', { type: 'button', key: label, class: `${kind} btn-icon`, onclick, title: label, 'aria-label': label, disabled }, icon(symbol));
}

/** A state in words, with a dot. */
export function state([tone, text]) {
  return h('span', { class: `state ${tone}` }, dot(tone), text);
}

/** How much of something is in use. The text beside it says the same. */
export function meter(share, tone = '') {
  const bar = h('span', { class: `meter-fill ${tone}` });
  bar.style.width = `${Math.max(0, Math.min(100, share || 0))}%`;
  return h('span', { class: 'meter', 'aria-hidden': 'true' }, bar);
}

/** What it is, how much, and its share as a number and a bar. */
export function amount(name, words, share, { tone = '', text } = {}) {
  const hasShare = Number.isFinite(share);
  return h('div', { class: 'amount', key: name }, h('dt', null, h('strong', null, name), words && h('span', null, words)),
    h('dd', { class: tone ? `${tone}-text` : null }, text ?? (hasShare ? percent(share) : '')), hasShare && meter(share, tone));
}

/** A card with the values of one thing, beside what the page is about. */
export function values(title, ...parts) {
  return h('aside', { class: 'card values', 'aria-label': title }, h('h2', null, title), parts);
}

/** The top of a page. Its actions concern the whole page. */
export function pageHead(title, about, ...actions) {
  return h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, h('h1', { tabindex: '-1' }, title), about && h('p', { class: 'page-about' }, about)), h('div', { class: 'actions' }, actions));
}

/** One row of a list: a title, what is worth knowing about it, and what can be done. */
export function row(title, details, ...right) {
  const lines = [details].flat().filter(Boolean).map((line) => (line instanceof Node ? line : h('div', { class: 'detail' }, line)));
  return h('div', { class: 'line-row' }, h('div', { class: 'line-main' }, h('div', { class: 'line-title' }, title), lines), h('div', { class: 'actions' }, right));
}

/** The square in front of a row that says what kind of thing it is. */
export function square(symbol, tone = '') {
  return h('span', { class: `sq ${tone}`, 'aria-hidden': 'true' }, icon(symbol));
}

/** A row that begins with the square of its kind. */
export function rowOf(symbol, title, details, ...right) {
  const one = row(title, details, ...right);
  one.prepend(symbol instanceof Node ? symbol : square(symbol));
  return one;
}

/** Something that is on or off. `label` says what, for those who do not see where it stands. */
export function switchOf(label, isOn, change, { disabled } = {}) {
  return h('button', { type: 'button', key: `switch ${label}`, class: 'switch', role: 'switch', 'aria-checked': String(isOn), 'aria-label': label, title: label, disabled, onclick: () => change(!isOn) });
}

/** One of the figures at the top of a page: what it is, which time it covers, its value, and what explains it. */
export function tile(label, about, value, ...body) {
  return h('div', { class: 'tile', key: label }, h('div', { class: 'tile-head' }, h('span', null, label), about && h('span', null, about)), h('strong', { class: 'tile-value' }, value), body);
}

/** A line below the value of a tile. With a tone it has an icon, so that the color is not alone. */
export function tileNote(words, tone = '') {
  const symbol = { ok: 'circle-check', warn: 'triangle-alert', err: 'triangle-alert' }[tone];
  return h('p', { class: `tile-note ${tone}` }, symbol && icon(symbol), h('span', null, words));
}

export function list(rows, empty) {
  return h('div', { class: 'line-list' }, rows.length ? rows : h('p', { class: 'empty' }, empty));
}

export function facts(entries) {
  return h('dl', { class: 'facts' }, entries.filter(Boolean).map(([name, value, tone]) => h('div', null, h('dt', null, name), h('dd', { class: tone }, value))));
}

export function heading(title, ...right) {
  return h('div', { class: 'section-head' }, h('h2', null, title), h('div', { class: 'actions' }, right));
}

/** Choice between a few things of which exactly one is active. */
export function segments(label, choices, current, choose) {
  const buttons = choices.map(([value, text]) => h('button', { type: 'button', 'aria-pressed': String(value === current()), onclick: () => { choose(value); refresh(); } }, text));
  const refresh = () => choices.forEach(([value], at) => buttons[at].setAttribute('aria-pressed', String(value === current())));
  return h('div', { class: 'segments', role: 'group', 'aria-label': label }, buttons);
}

export function options(entries, selected) {
  return entries.map(([value, text]) => h('option', { value, selected: String(value) === String(selected) }, text));
}

/** Links to the parts of a page. `entries` are ids, addresses, and names. */
export function showTabs(bar, entries, current) {
  sync(bar, entries.map(([id, href, text]) => h('a', { key: id, href, 'aria-current': id === current ? 'page' : null }, text)));
  if (bar.shown === current) return;
  bar.shown = current;
  // On a phone not all of them fit.
  const here = bar.querySelector('[aria-current]');
  if (here) bar.scrollLeft = here.offsetLeft - bar.offsetLeft - (bar.clientWidth - here.offsetWidth) / 2;
}

let opened = null;

function place(popover, trigger) {
  // On a phone it is at the bottom of the screen.
  if (matchMedia('(max-width: 43.75em)').matches) return;
  const [box, own, gap] = [trigger.getBoundingClientRect(), popover.getBoundingClientRect(), 4];
  const below = box.bottom + gap + own.height <= innerHeight || box.top < own.height + gap;
  const left = box.left + own.width <= innerWidth - 8 && box.left < innerWidth / 2 ? box.left : box.right - own.width;
  popover.style.left = `${Math.max(8, left)}px`;
  popover.style.top = `${Math.max(8, below ? box.bottom + gap : box.top - gap - own.height)}px`;
}

function openMenu(trigger, label, entries) {
  const items = entries.filter(Boolean).map((entry) => {
    if (entry === '-') return h('div', { class: 'menu-line', role: 'separator' });
    const isChoice = entry.checked !== undefined;
    return h('button', {
      type: 'button',
      class: `menu-item${entry.danger ? ' danger' : ''}`,
      role: isChoice ? 'menuitemradio' : 'menuitem',
      'aria-checked': isChoice ? String(entry.checked) : null,
      disabled: entry.disabled,
      title: entry.title,
      tabindex: '-1',
      onclick: () => {
        popover.hidePopover();
        entry.run();
      },
    }, isChoice ? h('span', { class: 'menu-check' }, entry.checked && icon('check')) : icon(entry.symbol), h('span', null, entry.label));
  });
  const popover = h('div', {
    class: 'menu',
    role: 'menu',
    popover: 'auto',
    'aria-label': label,
    onkeydown: (event) => {
      const active = [...popover.querySelectorAll('button:not(:disabled)')];
      const at = active.indexOf(document.activeElement);
      const to = { ArrowDown: at + 1, ArrowUp: at - 1 + active.length, Home: 0, End: active.length - 1 }[event.key];
      if (event.key === 'Tab') popover.hidePopover();
      if (to === undefined) return;
      event.preventDefault();
      active[to % active.length].focus();
    },
    ontoggle: (event) => {
      if (event.newState !== 'closed') return;
      trigger.setAttribute('aria-expanded', 'false');
      if (opened === popover) opened = null;
      popover.remove();
    },
  }, items);
  document.body.append(popover);
  popover.showPopover();
  place(popover, trigger);
  trigger.setAttribute('aria-expanded', 'true');
  opened = popover;
  popover.querySelector('button:not(:disabled)')?.focus();
}

/**
 * A button that opens a menu. `entries` returns what it contains at that moment: objects with
 * `label`, `symbol`, and `run`, and perhaps `danger`, `disabled`, or `checked`, or '-' for a line.
 */
export function menu(label, entries, { kind = 'btn btn-ghost btn-icon', content = icon('ellipsis') } = {}) {
  let wasOpen = false;
  const trigger = h('button', {
    type: 'button',
    key: `menu ${label}`,
    class: kind,
    title: label,
    'aria-label': label,
    'aria-haspopup': 'menu',
    // It closes by itself before the click arrives.
    onpointerdown: () => { wasOpen = trigger.getAttribute('aria-expanded') === 'true'; },
    onclick: () => {
      if (!wasOpen) openMenu(trigger, label, entries());
      wasOpen = false;
    },
  }, content);
  return trigger;
}

export function closeMenu() {
  opened?.hidePopover();
}
