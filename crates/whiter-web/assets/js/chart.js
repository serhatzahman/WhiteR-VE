// Charts. Every one of them shows what the server has measured, in one color, and says the same in words.

import { h, icon, s, sync } from './dom.js';
import { clock, dayOf } from './format.js';
import { t } from './i18n.js';

const DAY = 24 * 3600 * 1000;
// Below this, both ends of the line would show the same minute.
const BRIEF = 10 * 60 * 1000;

const SPARK = { width: 84, height: 24, pad: 3 };

/**
 * A small line without a scale, which only shows the direction. `most` is the upper end if it is
 * known. Without it, small changes stay small, because the line covers at least a tenth of the values.
 */
export function spark(points, { most, label } = {}) {
  const known = points.filter((point) => Number.isFinite(point.value));
  const svg = s('svg', { class: 'spark', viewBox: `0 0 ${SPARK.width} ${SPARK.height}`, preserveAspectRatio: 'none', ...(label ? { role: 'img', 'aria-label': label } : { 'aria-hidden': 'true' }) });
  if (known.length < 2) return svg;
  const values = known.map((point) => point.value);
  const [low, high] = [Math.min(...values), Math.max(...values)];
  const [bottom, top] = most ? [0, Math.max(most, high)] : [(low + high) / 2 - Math.max(high - low, high * 0.1, 1) / 2, (low + high) / 2 + Math.max(high - low, high * 0.1, 1) / 2];
  const [from, until] = [known[0].at, known[known.length - 1].at];
  const x = (at) => SPARK.pad + ((at - from) / Math.max(1, until - from)) * (SPARK.width - 2 * SPARK.pad);
  const y = (value) => SPARK.height - SPARK.pad - ((value - bottom) / (top - bottom)) * (SPARK.height - 2 * SPARK.pad);
  svg.append(s('path', { class: 'line', d: known.map((point, at) => `${at ? 'L' : 'M'}${x(point.at).toFixed(1)},${y(point.value).toFixed(1)}`).join(' ') }));
  return svg;
}

/** A round number above `value` for the upper end of the scale. */
function roundUp(value) {
  if (value <= 10) return 10;
  const size = 10 ** Math.floor(Math.log10(value));
  return [1, 2, 5, 10].map((step) => step * size).find((step) => step >= value);
}

/**
 * A line over time. `show` writes a value, `most` is the end of the scale if it is fixed, or what returns it, `about` says
 * which time it covers, and `isTile` makes it one of the figures at the top of a page. Its `update`
 * gets points with `at` and `value`, and what to say if there are none. The value under the pointer,
 * or under the arrow keys, is shown in words.
 */
export function chart({ label, show, most, about = '', isTile = false }) {
  const height = isTile ? 126 : 172;
  const top = isTile ? 8 : 20;
  const bottom = height - 22;
  const now = h('strong');
  const note = h('span', { class: 'detail' });
  const svg = s('svg', { class: 'trend', role: 'img', tabindex: '0', height });
  const element = h('figure', { class: isTile ? 'tile chart-frame' : 'chart-frame' }, h('figcaption', null, h('span', null, label), now, note), svg);
  let known = [];
  let empty = '';
  let seen = null;
  let chosen = null;

  const text = (x, y, anchor, value) => s('text', { x, y, 'text-anchor': anchor }, value);

  function draw() {
    const width = Math.round(svg.clientWidth || element.clientWidth);
    if (!width) return;
    svg.setAttribute('viewBox', `0 0 ${width} ${height}`);
    const parts = [top, (top + bottom) / 2, bottom].map((y) => s('line', { class: 'grid', x1: 0, x2: width, y1: y, y2: y }));
    const last = known[known.length - 1];
    if (known.length < 2) {
      now.textContent = last ? show(last.value) : '–';
      note.textContent = about;
      svg.setAttribute('aria-label', `${label}: ${empty}`);
      sync(svg, parts, text(width / 2, (top + bottom) / 2 - 8, 'middle', empty));
      return;
    }
    const peak = known.reduce((highest, point) => Math.max(highest, point.value), 0);
    const limit = (typeof most === 'function' ? most() : most) ?? roundUp(peak);
    const [from, until] = [known[0].at, last.at];
    // The dot at the end needs room.
    const x = (at) => ((at - from) / Math.max(1, until - from)) * (width - 6);
    const y = (value) => bottom - (Math.min(value, limit) / limit) * (bottom - top);
    // Gaps in the time stay gaps.
    const usual = known.slice(1).map((point, at) => point.at - known[at].at).sort((a, b) => a - b)[Math.floor((known.length - 1) / 2)];
    const lines = [];
    known.forEach((point, at) => {
      if (at === 0 || point.at - known[at - 1].at > usual * 3) lines.push([]);
      lines[lines.length - 1].push([x(point.at).toFixed(1), y(point.value).toFixed(1)]);
    });
    for (const line of lines) {
      const path = line.map(([px, py], at) => `${at ? 'L' : 'M'}${px},${py}`).join(' ');
      parts.push(s('path', { class: 'area', d: `${path} L${line[line.length - 1][0]},${bottom} L${line[0][0]},${bottom} Z` }), s('path', { class: 'line', d: path }));
    }
    const when = (at) => (until - from > DAY * 1.5 ? dayOf(at) : clock(at, until - from < BRIEF));
    const middle = from + (until - from) / 2;
    parts.push(text(0, height - 5, 'start', when(from)), width > 200 && text(width / 2, height - 5, 'middle', when(middle)), text(width, height - 5, 'end', when(until)));
    if (!isTile) parts.push(text(width, top - 6, 'end', show(limit)));
    const at = chosen === null ? null : known.reduce((best, point) => (Math.abs(point.at - chosen) < Math.abs(best.at - chosen) ? point : best));
    if (at) parts.push(s('line', { class: 'cursor', x1: x(at.at), x2: x(at.at), y1: top, y2: bottom }), s('circle', { class: 'at', cx: x(at.at), cy: y(at.value), r: 4 }));
    else parts.push(s('circle', { class: 'end', cx: x(last.at), cy: y(last.value), r: 4 }));
    now.textContent = show((at ?? last).value);
    note.textContent = at ? when(at.at) : about || `${t('chart-peak')} ${show(peak)}`;
    svg.setAttribute('aria-label', `${[label, about].filter(Boolean).join(', ')}: ${show(last.value)}, ${t('chart-peak')} ${show(peak)}`);
    sync(svg, parts);
  }

  const choose = (at) => {
    chosen = at;
    draw();
  };
  svg.addEventListener('pointermove', (event) => {
    if (known.length < 2) return;
    const box = svg.getBoundingClientRect();
    choose(known[0].at + ((event.clientX - box.left) / box.width) * (known[known.length - 1].at - known[0].at));
  });
  svg.addEventListener('pointerleave', () => choose(null));
  svg.addEventListener('blur', () => choose(null));
  svg.addEventListener('keydown', (event) => {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (!step || known.length < 2) return;
    event.preventDefault();
    const at = chosen === null ? known.length - 1 : known.findIndex((point) => point.at >= chosen);
    choose(known[Math.max(0, Math.min(known.length - 1, at + step))].at);
  });
  new ResizeObserver(draw).observe(element);

  return {
    element,
    update(points, words) {
      const measured = points.filter((point) => Number.isFinite(point.value));
      const last = measured[measured.length - 1];
      const mark = `${measured.length} ${measured[0]?.at} ${last?.at} ${last?.value} ${words}`;
      if (mark === seen) return;
      seen = mark;
      known = measured;
      empty = words;
      draw();
    },
  };
}

/**
 * Things compared by one measure. Each entry has a `name`, its `share` of the bar from 0 to 100, the
 * `value` in words, and perhaps an address, a `note` below it, and the tone `warn`.
 */
export function bars(label, entries) {
  return h('div', { class: 'bars', role: 'list', 'aria-label': label }, entries.map(({ name, href, share, value, note, tone = '' }) => {
    const fill = h('span');
    fill.style.width = `${Math.max(0, Math.min(100, share || 0))}%`;
    return h('div', { role: 'listitem', key: name },
      h('span', { class: 'bar-name', title: name }, href ? h('a', { href }, name) : name),
      h('span', { class: `bar ${tone}`, 'aria-hidden': 'true' }, fill),
      h('span', { class: 'bar-value' }, value),
      note && h('span', { class: `bar-note ${tone}` }, tone === 'warn' && icon('triangle-alert'), note));
  }));
}

/** Counts by day or hour. Each entry has the `name` of its time, a `value`, and what it means in `words`. */
export function columns(label, entries) {
  const most = Math.max(1, ...entries.map((entry) => entry.value));
  const said = entries.map(({ name, words }) => `${name}: ${words}`).join(', ');
  return h('div', { class: 'cols', role: 'img', 'aria-label': `${label}. ${said}` },
    h('div', { class: 'cols-plot', 'aria-hidden': 'true' }, entries.map(({ name, value, words, isShown }) => {
      const column = h('i', { class: value ? null : 'none' });
      column.style.height = `${value ? Math.max(4, (value / most) * 78) : 2}%`;
      return h('span', { title: `${name}: ${words}` }, isShown && value > 0 && String(value), column);
    })),
    h('div', { class: 'cols-axis', 'aria-hidden': 'true' }, entries.map(({ name }) => h('span', null, name))));
}

/**
 * The last nights of one workload, the oldest first: `made` when a backup exists, `none` when not,
 * and `before` for the nights before its first one.
 */
export function nights(label, days) {
  return h('span', { class: 'nights', role: 'img', 'aria-label': label, title: label }, days.map((day) => h('i', { class: day === 'made' ? null : day })));
}
