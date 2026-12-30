// The disks that the pools of the hosts are made of: a second disk that holds the same data, a new
// one for a disk that has failed, and reading everything through to find what went wrong unseen.

import { call } from '../api.js';
import { button, h, heading, menu, rowOf } from '../dom.js';
import { bytes, number, percent, time } from '../format.js';
import { t } from '../i18n.js';
import { data, load, nodes } from '../store.js';
import { ask, operate } from '../work.js';
import { nothing, problem, titled } from './tabbed.js';

const TOPICS = ['hostPools', 'spareDisks', 'checkups'];
const LAYOUTS = { disk: 'pool-layout-disk', mirror: 'pool-layout-mirror' };

/** What a disk is, so that the right one gets chosen. */
export const describeDisk = (disk) => [nodes().length > 1 && disk.node, `${disk.name}: ${disk.model || t(disk.rotational ? 'disk-rotational' : 'disk-solid')}`, bytes(disk.size_bytes), disk.content || t('disk-blank')].filter(Boolean).join(', ');

const pathOf = (pool, ...more) => ['host', 'pools', pool.name, ...more];
const errorsOf = (disk) => disk.read_errors + disk.write_errors + disk.checksum_errors;
const isWell = (disk) => disk.state === 'ONLINE' && !errorsOf(disk);
const memberName = (disk) => [disk.device, disk.model, disk.size_bytes > 0 && bytes(disk.size_bytes)].filter(Boolean).join(', ');
const dataGroups = (pool) => pool.groups.filter((group) => group.role === 'data');
/** A disk can join a single disk or a mirror, but not the other layouts. */
const canGrow = (pool) => dataGroups(pool).some((group) => LAYOUTS[group.layout]);

/** The free disks of the host of a pool, and the two fields that choose one of them. */
async function spareFor(pool) {
  await load('spareDisks');
  const disks = (data.spareDisks ?? []).filter((disk) => disk.node === pool.node);
  const chosen = (at) => disks[Number(at)];
  return {
    chosen,
    fields: [
      { name: 'disk', type: 'select', label: t('pool-new-disk'), options: disks.map((disk, at) => [String(at), describeDisk(disk)]), empty: t('disks-none'), check: (at, values) => (chosen(at)?.content && !values.erase ? t('disk-erase-needed') : '') },
      { name: 'erase', type: 'toggle', label: t('disk-erase'), hint: t('disk-erase-hint'), when: (values) => Boolean(chosen(values.disk)?.content) },
    ],
  };
}

/** Copying to a new disk goes on for hours, so the page looks again by itself. */
const send = (label, pool, method, path, more, dialog) => operate(label, () => call(method, pathOf(pool, ...path), { ...more, node: pool.node }), { dialog, topics: TOPICS });

async function addMirror(pool) {
  const { chosen, fields } = await spareFor(pool);
  const members = dataGroups(pool).filter((group) => LAYOUTS[group.layout]).flatMap((group) => group.disks);
  const label = t('pool-mirror-title', { name: pool.name });
  ask({
    title: label,
    note: t(pool.system ? 'pool-mirror-system-note' : 'pool-mirror-note'),
    submit: t('pool-mirror'),
    danger: true,
    fields: [
      ...(members.length > 1 ? [{ name: 'beside', type: 'select', label: t('pool-beside'), hint: t('pool-beside-hint'), options: members.map((disk) => [disk.device, memberName(disk)]) }] : []),
      ...fields,
    ],
    run: ({ disk, beside, erase }, dialog) => send(label, pool, 'POST', ['disks'], { body: { disk: chosen(disk).id, beside: beside || null, erase } }, dialog),
  });
}

async function replace(pool, old) {
  const { chosen, fields } = await spareFor(pool);
  const label = t('pool-replace-title', { name: old.device });
  ask({
    title: label,
    note: t('pool-replace-note'),
    submit: t('pool-replace'),
    danger: true,
    fields,
    run: ({ disk, erase }, dialog) => send(label, pool, 'POST', ['replace'], { body: { device: old.device, disk: chosen(disk).id, erase } }, dialog),
  });
}

function detach(pool, disk) {
  const label = t('pool-detach-title', { name: disk.device });
  ask({ title: label, note: t('pool-detach-note'), submit: t('pool-detach'), danger: true, run: (_, dialog) => send(label, pool, 'DELETE', ['disks'], { query: { device: disk.device } }, dialog) });
}

const scrub = (pool, stop) => send(`${t(stop ? 'pool-check-stop' : 'pool-check-now')}: ${pool.name}`, pool, 'POST', ['scrub'], { body: { stop } });
const setMonthly = (pool, monthly) => send(`${t('pool-monthly')}: ${pool.name}`, pool, 'PUT', ['check'], { body: { monthly } });

function scanOf({ scan }) {
  if (!scan) return t('pool-scan-never');
  const kind = t(scan.kind === 'resilver' ? 'pool-scan-copy' : 'pool-scan-check');
  if (scan.running) return t('pool-scan-running', { kind, done: percent(scan.percent ?? 0, 1) });
  const when = scan.finished ? time(scan.finished * 1000) : '';
  return t(scan.errors ? 'pool-scan-errors' : 'pool-scan-done', { kind, time: when, count: number(scan.errors ?? 0) });
}

function diskRow(pool, group, disk) {
  const failed = errorsOf(disk);
  const tone = isWell(disk) ? 'ok' : disk.state === 'ONLINE' ? 'warn' : 'err';
  const others = group.disks.length > 1;
  return rowOf('hard-drive', titled(tone, disk.device, isWell(disk) ? t('pool-disk-well') : disk.state),
    [
      [disk.model || t('pool-disk-missing'), disk.size_bytes > 0 && bytes(disk.size_bytes), t(LAYOUTS[group.layout] ?? 'pool-layout-other', { layout: group.layout }), group.role !== 'data' && group.role].filter(Boolean).join(', '),
      failed > 0 && h('div', { class: 'err-text' }, t('pool-disk-errors', { read: number(disk.read_errors), write: number(disk.write_errors), checksum: number(disk.checksum_errors) })),
      problem(disk.note),
    ],
    !isWell(disk) && button(t('pool-replace'), () => replace(pool, disk)),
    menu(`${t('web-more')}: ${disk.device}`, () => [
      { label: t('pool-replace'), symbol: 'refresh-cw', run: () => replace(pool, disk) },
      group.layout === 'mirror' && others && { label: t('pool-detach'), symbol: 'trash-2', danger: true, run: () => detach(pool, disk) },
    ].filter(Boolean)));
}

function poolPart(pool) {
  const isBusy = pool.scan?.running;
  const isSafe = dataGroups(pool).every((group) => group.layout !== 'disk');
  const well = pool.state === 'ONLINE' && !pool.data_errors;
  const tone = !well ? 'err' : isSafe ? 'ok' : 'warn';
  const name = [nodes().length > 1 && pool.node, pool.name].filter(Boolean).join(' / ');
  return [
    h('div', { class: 'line-list' },
      rowOf('database', titled(tone, name, !well ? pool.state : t(isSafe ? 'pool-safe' : 'pool-single')),
        [
          [t('pool-used', { used: bytes(pool.used_bytes), size: bytes(pool.size_bytes) }), pool.system && t('pool-system'), t(pool.monthly_check ? 'pool-monthly-on' : 'pool-monthly-off')].filter(Boolean).join(', '),
          h('div', { class: 'detail' }, scanOf(pool)),
          pool.data_errors && h('div', { class: 'err-text' }, t('pool-data-lost')),
          problem(pool.problem),
        ],
        !isSafe && canGrow(pool) && button(t('pool-mirror'), () => addMirror(pool), { symbol: 'plus' }),
        menu(`${t('web-more')}: ${pool.name}`, () => [
          isBusy && pool.scan.kind === 'scrub' ? { label: t('pool-check-stop'), symbol: 'x', run: () => scrub(pool, true) } : !isBusy && { label: t('pool-check-now'), symbol: 'search', run: () => scrub(pool, false) },
          { label: t(pool.monthly_check ? 'pool-monthly-stop' : 'pool-monthly-start'), symbol: 'calendar', run: () => setMonthly(pool, !pool.monthly_check) },
          canGrow(pool) && { label: t('pool-mirror'), symbol: 'plus', run: () => addMirror(pool) },
        ].filter(Boolean))),
      pool.groups.flatMap((group) => group.disks.map((disk) => diskRow(pool, group, disk)))),
  ];
}

export default {
  label: 'pool-disks',
  topics: ['hostPools'],
  isFor: ({ isAdmin }) => isAdmin,
  enter: () => load('hostPools'),
  show: () => {
    const pools = data.hostPools ?? [];
    return [
      heading(t('pool-disks')),
      h('p', { class: 'note' }, t('pool-disks-note')),
      pools.length ? pools.map(poolPart) : h('p', { class: 'empty' }, nothing('hostPools', 'pool-disks-empty')),
    ];
  },
};
