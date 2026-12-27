// Builds elements. Text from the server only ever becomes text, never markup.

import icons from './icons.js';

const SVG = 'http://www.w3.org/2000/svg';

function append(parent, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    parent.append(child instanceof Node ? child : String(child));
  }
  return parent;
}

/** `h('button', { class: 'btn', onclick: … }, 'Text')`. Attributes that are null or false are left out. */
export function h(tag, attributes, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes ?? {})) {
    if (value === null || value === undefined || value === false) continue;
    if (name.startsWith('on')) element.addEventListener(name.slice(2), value);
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

export function icon(name) {
  const shapes = icons[name].map(([tag, attributes]) => s(tag, attributes));
  return s('svg', { class: 'ic', viewBox: '0 0 24 24', 'aria-hidden': 'true' }, shapes);
}

export function dot(tone) {
  return h('span', { class: `dot dot-${tone}`, 'aria-hidden': 'true' });
}

export function button(label, onclick, { kind = 'btn btn-sm', symbol, title, disabled } = {}) {
  return h('button', { type: 'button', class: kind, onclick, title, disabled }, symbol && icon(symbol), label);
}

/** One row of a list: a title, what is worth knowing about it, and what can be done. */
export function row(title, details, ...right) {
  const lines = [details].flat().filter(Boolean).map((line) => (line instanceof Node ? line : h('div', { class: 'mono detail' }, line)));
  return h('div', { class: 'line-row' }, h('div', { class: 'line-main' }, title, lines), right.length ? h('div', { class: 'line-actions' }, right) : null);
}

export function list(rows, empty) {
  return h('div', { class: 'line-list' }, rows.length ? rows : h('p', { class: 'empty' }, empty));
}

export function facts(entries) {
  return h('dl', { class: 'facts-dl' }, entries.filter(Boolean).map(([name, value, tone]) => [h('dt', null, name), h('dd', { class: tone }, value)]));
}

export function heading(title, ...right) {
  return h('div', { class: 'section-head' }, h('h2', { class: 'section-title' }, title), right.length ? h('div', { class: 'line-actions' }, right) : null);
}

/** Choice between a few things of which exactly one is active. */
export function segments(label, options, current, choose) {
  const buttons = options.map(([value, text]) => h('button', { type: 'button', 'aria-pressed': String(value === current()), onclick: () => { choose(value); refresh(); } }, text));
  const refresh = () => options.forEach(([value], at) => buttons[at].setAttribute('aria-pressed', String(value === current())));
  return h('div', { class: 'seg', role: 'group', 'aria-label': label }, buttons);
}

export function options(entries, selected) {
  return entries.map(([value, text]) => h('option', { value, selected: String(value) === String(selected) }, text));
}
