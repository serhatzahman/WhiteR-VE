// Lines over time. The value under the pointer, or under the arrow keys, is shown in words.

import { h, s, sync } from './dom.js';
import { clock, time } from './format.js';
import { t } from './i18n.js';

const HEIGHT = 148;
const TOP = 20;
const BOTTOM = HEIGHT - 22;
const DAY = 24 * 3600 * 1000;
// Below this, both ends of the line would show the same minute.
const BRIEF = 10 * 60 * 1000;

const SPARK = { width: 100, height: 44, top: 6, bottom: 34 };

/**
 * A small line without a scale, which only shows the direction. Small changes stay small, because the
 * line covers at least a tenth of the values.
 */
export function spark(points, tone) {
  const known = points.filter((point) => Number.isFinite(point.value));
  const svg = s('svg', { class: `spark of-${tone}`, viewBox: `0 0 ${SPARK.width} ${SPARK.height}`, preserveAspectRatio: 'none', 'aria-hidden': 'true' });
  if (known.length < 2) return svg;
  const values = known.map((point) => point.value);
  const [low, high] = [Math.min(...values), Math.max(...values)];
  const span = Math.max(high - low, high * 0.1, 1);
  const middle = (low + high) / 2;
  const [from, until] = [known[0].at, known[known.length - 1].at];
  const x = (at) => ((at - from) / Math.max(1, until - from)) * SPARK.width;
  const y = (value) => (SPARK.top + SPARK.bottom) / 2 - ((value - middle) / span) * (SPARK.bottom - SPARK.top);
  const path = known.map((point, at) => `${at ? 'L' : 'M'}${x(point.at).toFixed(2)},${y(point.value).toFixed(1)}`).join(' ');
  svg.append(s('path', { class: 'area', d: `${path} V${SPARK.height} H0 Z` }), s('path', { class: 'line', d: path }));
  return svg;
}

/** A round number above `value` for the upper end of the scale. */
function roundUp(value) {
  if (value <= 10) return 10;
  const size = 10 ** Math.floor(Math.log10(value));
  return [1, 2, 5, 10].map((step) => step * size).find((step) => step >= value);
}

/**
 * `show` writes a value, `most` is the end of the scale if it is fixed, and `tone` says what is
 * measured: `cpu`, `memory`, or `disk`. Its
 * `update` gets points with `at` and `value`, and what to say if there are none.
 */
export function chart({ label, show, most, tone }) {
  const now = h('strong');
  const about = h('span', { class: 'detail' });
  const svg = s('svg', { class: `chart of-${tone}`, role: 'img', tabindex: '0' });
  const element = h('figure', { class: 'chart-frame' }, h('figcaption', null, h('span', null, label), now, about), svg);
  let known = [];
  let empty = '';
  let seen = null;
  let chosen = null;

  const text = (x, y, anchor, value) => s('text', { x, y, 'text-anchor': anchor }, value);

  function draw() {
    const width = Math.round(element.clientWidth);
    if (!width) return;
    svg.setAttribute('viewBox', `0 0 ${width} ${HEIGHT}`);
    const parts = [TOP, (TOP + BOTTOM) / 2, BOTTOM].map((y) => s('line', { class: 'grid', x1: 0, x2: width, y1: y, y2: y }));
    const last = known[known.length - 1];
    if (known.length < 2) {
      now.textContent = last ? show(last.value) : '';
      about.textContent = '';
      svg.setAttribute('aria-label', `${label}: ${empty}`);
      sync(svg, parts, text(width / 2, (TOP + BOTTOM) / 2 - 8, 'middle', empty));
      return;
    }
    const peak = known.reduce((highest, point) => Math.max(highest, point.value), 0);
    const limit = most ?? roundUp(peak);
    const [from, until] = [known[0].at, last.at];
    const x = (at) => ((at - from) / Math.max(1, until - from)) * width;
    const y = (value) => BOTTOM - (Math.min(value, limit) / limit) * (BOTTOM - TOP);
    // Gaps in the time stay gaps.
    const usual = known.slice(1).map((point, at) => point.at - known[at].at).sort((a, b) => a - b)[Math.floor((known.length - 1) / 2)];
    const lines = [];
    known.forEach((point, at) => {
      if (at === 0 || point.at - known[at - 1].at > usual * 3) lines.push([]);
      lines[lines.length - 1].push([x(point.at).toFixed(1), y(point.value).toFixed(1)]);
    });
    for (const line of lines) {
      const path = line.map(([px, py], at) => `${at ? 'L' : 'M'}${px},${py}`).join(' ');
      parts.push(s('path', { class: 'area', d: `${path} L${line[line.length - 1][0]},${BOTTOM} L${line[0][0]},${BOTTOM} Z` }), s('path', { class: 'line', d: path }));
    }
    const when = (at) => (until - from > DAY ? time(at) : clock(at, until - from < BRIEF));
    parts.push(text(width, TOP - 6, 'end', show(limit)), text(0, HEIGHT - 6, 'start', when(from)), text(width, HEIGHT - 6, 'end', when(until)));
    const at = chosen === null ? null : known.reduce((best, point) => (Math.abs(point.at - chosen) < Math.abs(best.at - chosen) ? point : best));
    if (at) parts.push(s('line', { class: 'cursor', x1: x(at.at), x2: x(at.at), y1: TOP, y2: BOTTOM }), s('circle', { cx: x(at.at), cy: y(at.value), r: 3.5 }));
    now.textContent = show((at ?? last).value);
    about.textContent = at ? when(at.at) : `${t('chart-peak')} ${show(peak)}`;
    svg.setAttribute('aria-label', `${label}: ${show(last.value)}, ${t('chart-peak')} ${show(peak)}`);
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
    update(points, note) {
      const measured = points.filter((point) => Number.isFinite(point.value));
      const last = measured[measured.length - 1];
      const mark = `${measured.length} ${measured[0]?.at} ${last?.at} ${last?.value} ${note}`;
      if (mark === seen) return;
      seen = mark;
      known = measured;
      empty = note;
      draw();
    },
  };
}
