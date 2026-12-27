// Forms from a description of their fields.

import { h, options } from './dom.js';
import { t } from './i18n.js';

let forms = 0;

/**
 * Each field has a `name`, a `label`, and a `type`: text (the default), number, password, area,
 * select, pills, toggle, or many. `when` gets all values and tells whether the field matters.
 * Fields have to be filled in unless they are `optional`. Those that are not `wide` share a line.
 */
export class Form {
  constructor(fields, onchange = () => {}) {
    forms += 1;
    this.id = `form${forms}`;
    this.onchange = onchange;
    this.fields = fields.map((field) => ({ type: 'text', ...field }));
    this.parts = this.fields.map((field) => this.#part(field));
    const hasColumns = this.fields.some((field) => field.wide === false);
    this.element = h('div', { class: `form-stack${hasColumns ? ' grid' : ''}` }, this.parts.map((part) => part.group));
    this.#arrange();
    this.element.addEventListener('input', (event) => {
      // What was wrong is being corrected.
      const changed = this.parts.find((part) => part.group.contains(event.target));
      changed.problem.textContent = '';
      changed.input.removeAttribute('aria-invalid');
      this.#arrange();
      this.onchange(this.values());
    });
  }

  #part(field) {
    const id = `${this.id}-${field.name}`;
    const hint = field.hint ? h('span', { class: 'form-hint', id: `${id}-hint` }, field.hint) : null;
    const problem = h('span', { class: 'field-error', id: `${id}-error`, role: 'alert' });
    const common = { id, name: field.name, 'aria-describedby': `${hint ? `${id}-hint ` : ''}${id}-error` };
    const label = h('label', { for: id }, field.label);
    const wrap = (input, read, extra = []) => {
      const group = h('div', { class: `form-group${field.wide === false ? ' half' : ''}` }, label, input, extra, hint, problem);
      return { group, input, read, problem };
    };
    switch (field.type) {
      case 'select': {
        const input = h('select', { ...common, class: 'scope-select' }, options(field.options, field.value));
        const empty = field.options.length ? null : h('span', { class: 'form-hint' }, field.empty ?? t('nothing-to-choose'));
        return wrap(input, () => input.value, empty);
      }
      case 'pills': {
        const pills = field.options.map(([value, text], at) => h('label', { class: 'pill' },
          h('input', { type: 'radio', name: `${id}-choice`, value, checked: value === field.value || (field.value === undefined && at === 0) }), h('span', null, text)));
        const group = h('fieldset', { class: 'form-group' }, h('legend', null, field.label), h('div', { class: 'pills' }, pills), hint, problem);
        const read = () => group.querySelector('input:checked')?.value ?? '';
        return { group, input: group, read, problem };
      }
      case 'many': {
        const boxes = field.options.map(([value, text]) => h('label', { class: 'check' }, h('input', { type: 'checkbox', value }), h('span', null, text)));
        const group = h('fieldset', { class: 'form-group' }, h('legend', null, field.label), h('div', { class: 'checks' }, boxes.length ? boxes : h('span', { class: 'form-hint' }, t('nothing-to-choose'))), hint, problem);
        const read = () => [...group.querySelectorAll('input:checked')].map((box) => box.value);
        return { group, input: group, read, problem };
      }
      case 'toggle': {
        const input = h('input', { ...common, type: 'checkbox', checked: field.value === true });
        const group = h('div', { class: 'form-group' }, h('label', { class: 'check', for: id }, input, h('span', null, field.label)), hint, problem);
        return { group, input, read: () => input.checked, problem };
      }
      case 'area': {
        const input = h('textarea', { ...common, class: 'field-input mono', rows: field.rows ?? 4, placeholder: field.placeholder, spellcheck: 'false', value: field.value ?? '' });
        return wrap(input, () => input.value.trim());
      }
      default: {
        const isNumber = field.type === 'number';
        const input = h('input', {
          ...common,
          class: `field-input${isNumber || field.mono ? ' mono' : ''}`,
          type: field.type,
          placeholder: field.placeholder,
          autocomplete: field.autocomplete ?? (field.type === 'password' ? 'new-password' : 'off'),
          autocapitalize: 'none',
          spellcheck: 'false',
          inputmode: field.inputmode,
          min: field.min,
          max: field.max,
          value: field.value ?? '',
        });
        const read = () => {
          if (field.type === 'password') return input.value;
          const text = input.value.trim();
          return isNumber && text ? Number(text) : text;
        };
        return wrap(input, read);
      }
    }
  }

  #applies(field, values) {
    return !field.when || field.when(values);
  }

  #arrange() {
    const values = this.values();
    this.fields.forEach((field, at) => { this.parts[at].group.hidden = !this.#applies(field, values); });
  }

  values() {
    return Object.fromEntries(this.fields.map((field, at) => [field.name, this.parts[at].read()]));
  }

  /** The values, or `null` after showing what is missing. */
  check() {
    const values = this.values();
    let first = null;
    this.fields.forEach((field, at) => {
      const { input, problem } = this.parts[at];
      const value = values[field.name];
      let text = '';
      if (this.#applies(field, values)) {
        const isEmpty = (value === '' && field.type !== 'pills') || (field.type === 'many' && !value.length);
        if (isEmpty && !field.optional && field.type !== 'toggle') text = t('field-required');
        else if (field.type === 'number' && !isEmpty && !(Number.isInteger(value) && input.validity.valid)) text = t('field-number');
        else text = field.check?.(value, values) ?? '';
      }
      problem.textContent = text;
      if (text) {
        first ??= input;
        input.setAttribute('aria-invalid', 'true');
      } else {
        input.removeAttribute('aria-invalid');
      }
    });
    if (first) (first.matches('input, select, textarea') ? first : first.querySelector('input'))?.focus();
    return first ? null : values;
  }
}

/** Splits what people separate with commas, spaces, or lines. */
export const parts = (text) => text.split(/[\s,]+/).filter(Boolean);
export const optional = (value) => (value === '' || value === undefined ? null : value);
