// Texts in Turkish and English. The keys are those of the desktop client where it says the same.

import tr from './i18n/tr.js';
import en from './i18n/en.js';
import { remember, remembered } from './prefs.js';

const LANGUAGES = { tr, en };
const preferred = (navigator.language ?? '').startsWith('tr') ? 'tr' : 'en';
export let language = remembered('language', preferred, Object.keys(LANGUAGES));

export function setLanguage(value) {
  language = value;
  remember('language', value);
  document.documentElement.lang = value;
}

export function has(key) {
  return key in LANGUAGES[language];
}

/** `{days}` is the value itself, `{days|day|days}` the value with the word that fits it. */
export function t(key, values = {}) {
  const text = LANGUAGES[language][key] ?? key;
  return text.replace(/\{(\w+)(?:\|([^|}]+)\|([^}]+))?\}/g, (all, name, one, many) => {
    const value = values[name];
    if (value === undefined || value === null) return all;
    return one ? `${value} ${Number(value) === 1 ? one : many}` : value;
  });
}

/** Text that the server has in both languages. */
export function words(both) {
  return both?.[language] ?? both?.en ?? '';
}
