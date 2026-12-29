// What this browser remembers. The session is not part of it.

const PREFIX = 'whiter.';

/**
 * The seven accents. Each one is a metal: three colors from the light edge to the dark one, for a dark
 * and for a light page, and the color of what is written on it. The one in the middle stands for the
 * accent where there is no room for a gradient.
 */
export const ACCENTS = {
  platinum: { dark: ['#FFFFFF', '#E6E9ED', '#AEB4BD'], light: ['#3A3D42', '#17181A', '#000000'], onDark: '#050505', onLight: '#FFFFFF' },
  silver: { dark: ['#E3E5E8', '#B9BDC4', '#868B94'], light: ['#70757E', '#565A62', '#3B3E44'], onDark: '#050505', onLight: '#FFFFFF' },
  'ice-blue': { dark: ['#9BDFFD', '#38BDF8', '#1593CF'], light: ['#1279B5', '#0369A1', '#034F7A'], onDark: '#050505', onLight: '#FFFFFF' },
  emerald: { dark: ['#6FE3BC', '#10B981', '#0B8F63'], light: ['#07855F', '#047857', '#035A41'], onDark: '#050505', onLight: '#FFFFFF' },
  violet: { dark: ['#D0C2FF', '#A78BFA', '#8468E0'], light: ['#864FEE', '#7C3AED', '#5E24C4'], onDark: '#050505', onLight: '#FFFFFF' },
  amber: { dark: ['#FBC766', '#F59E0B', '#C97F05'], light: ['#B8590A', '#B45309', '#8C3F06'], onDark: '#050505', onLight: '#FFFFFF' },
  crimson: { dark: ['#FDA4B4', '#FB7189', '#EE4D6A'], light: ['#DE2148', '#D21B45', '#A91037'], onDark: '#050505', onLight: '#FFFFFF' },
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

/** `theme` is what was chosen, which may be `system`, and `shown` is what the page has: `dark` or `light`. */
export const look = {
  theme: remembered('theme', 'dark', ['dark', 'light', 'system']),
  accent: remembered('accent', 'platinum', Object.keys(ACCENTS)),
  shown: 'dark',
};

const device = typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: light)') : null;

/** The metal of a button, lit from above, and that of a bar, which gets lighter to its end. */
export const metalOf = ([top, middle, bottom]) => `linear-gradient(180deg, ${top} 0%, ${middle} 42%, ${bottom} 100%)`;
const flatOf = (from, to) => `linear-gradient(90deg, ${from}, ${to})`;

export function applyLook(change = {}) {
  for (const [name, value] of Object.entries(change)) {
    look[name] = value;
    remember(name, value);
  }
  look.shown = look.theme === 'system' ? (device?.matches ? 'light' : 'dark') : look.theme;
  const root = document.documentElement;
  const accent = ACCENTS[look.accent];
  const isLight = look.shown === 'light';
  const stops = isLight ? accent.light : accent.dark;
  root.dataset.theme = look.shown;
  const set = (name, value) => root.style.setProperty(name, value);
  set('--w-accent', stops[1]);
  set('--w-on-accent', isLight ? accent.onLight : accent.onDark);
  set('--metal', metalOf(stops));
  set('--metal-flat', isLight ? flatOf(stops[0], stops[2]) : flatOf(stops[2], stops[0]));
  // The bar at the top is black in both themes.
  set('--w-accent-dark', accent.dark[1]);
  set('--w-on-accent-dark', accent.onDark);
  set('--metal-dark', metalOf(accent.dark));
}

device?.addEventListener('change', () => {
  if (look.theme === 'system') applyLook();
});
