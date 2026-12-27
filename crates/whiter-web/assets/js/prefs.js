// What this browser remembers. The session is not part of it.

const PREFIX = 'whiter.';

export const ACCENTS = {
  platinum: { dark: '#FFFFFF', light: '#0F172A', onDark: '#000000', onLight: '#FFFFFF', second: '#38BDF8', secondLight: '#0284C7' },
  silver: { dark: '#C0C0C0', light: '#52525B', onDark: '#000000', onLight: '#FFFFFF', second: '#38BDF8', secondLight: '#0284C7' },
  'ice-blue': { dark: '#38BDF8', light: '#0284C7', onDark: '#000000', onLight: '#FFFFFF', second: '#F59E0B', secondLight: '#B45309' },
  emerald: { dark: '#10B981', light: '#059669', onDark: '#000000', onLight: '#FFFFFF', second: '#A78BFA', secondLight: '#7C3AED' },
  violet: { dark: '#A78BFA', light: '#7C3AED', onDark: '#000000', onLight: '#FFFFFF', second: '#F59E0B', secondLight: '#B45309' },
  amber: { dark: '#F59E0B', light: '#B45309', onDark: '#000000', onLight: '#FFFFFF', second: '#38BDF8', secondLight: '#0284C7' },
  crimson: { dark: '#F43F5E', light: '#E11D48', onDark: '#000000', onLight: '#FFFFFF', second: '#38BDF8', secondLight: '#0284C7' },
};

export function remember(name, value) {
  try {
    localStorage.setItem(PREFIX + name, value);
  } catch {
    // The browser does not allow it, so it is only valid until the page is closed.
  }
}

export function remembered(name, fallback, allowed) {
  try {
    const value = localStorage.getItem(PREFIX + name);
    return allowed.includes(value) ? value : fallback;
  } catch {
    return fallback;
  }
}

export const look = {
  theme: remembered('theme', 'dark', ['dark', 'light']),
  accent: remembered('accent', 'platinum', Object.keys(ACCENTS)),
};

export function applyLook(change = {}) {
  for (const [name, value] of Object.entries(change)) {
    look[name] = value;
    remember(name, value);
  }
  const root = document.documentElement;
  const accent = ACCENTS[look.accent];
  const isLight = look.theme === 'light';
  root.dataset.theme = look.theme;
  root.style.setProperty('--w-accent', isLight ? accent.light : accent.dark);
  root.style.setProperty('--w-on-accent', isLight ? accent.onLight : accent.onDark);
  root.style.setProperty('--w-second', isLight ? accent.secondLight : accent.second);
}
