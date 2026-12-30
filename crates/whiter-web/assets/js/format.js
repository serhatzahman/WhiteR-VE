// Numbers and times as people read them.

import { language, t, has } from './i18n.js';

/** Days ahead at which the server tells people about a pool. */
export const SOON = 14;

const locale = () => (language === 'tr' ? 'tr-TR' : 'en-GB');

export function number(value, digits = 0) {
  return new Intl.NumberFormat(locale(), { minimumFractionDigits: digits, maximumFractionDigits: digits }).format(value);
}

export function percent(value, digits = 0) {
  return language === 'tr' ? `%${number(value, digits)}` : `${number(value, digits)}%`;
}

export function bytes(value) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
  let at = 0;
  while (value >= 1024 && at < units.length - 1) {
    value /= 1024;
    at += 1;
  }
  return `${number(value, value < 10 && at > 1 ? 1 : 0)} ${units[at]}`;
}

/** When a storage pool will be full, as words and their tone. */
export function forecast(pool) {
  const known = pool.forecast;
  if (!known) return [t('forecast-unknown'), 'quiet'];
  const { full_in_days: days, bytes_per_day: change } = known;
  if (Number.isFinite(days)) return [days < 1 ? t('forecast-today') : t('forecast-full', { days }), days <= SOON ? 'warn-text' : ''];
  // Less than that is only noise.
  if (Math.abs(change) < pool.total_bytes / 1e5) return [t('forecast-steady'), 'quiet'];
  return [t(change > 0 ? 'forecast-growing' : 'forecast-shrinking', { size: bytes(Math.abs(change)) }), 'quiet'];
}

export const mebibytes = (value) => bytes(value * 1024 * 1024);

/** Bytes per second. */
export const rate = (value) => t('web-per-second', { size: bytes(Math.round(value)) });

/** A part of a whole: `5,6 / 8 GB`, with the unit once where both have the same. */
export function ofBytes(part, whole) {
  const [amount, unit] = bytes(part).split(' ');
  const all = bytes(whole);
  return all.endsWith(` ${unit}`) ? `${amount} / ${all}` : `${amount} ${unit} / ${all}`;
}

export function mib(memory) {
  return memory.unit === 'GB' ? memory.value * 1024 : memory.value;
}

export function time(value) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleString(locale(), { dateStyle: 'short', timeStyle: 'short' });
}

export function clock(value, seconds = false) {
  return new Date(value).toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit', second: seconds ? '2-digit' : undefined });
}

/** The short name of a day of the week. */
export function weekday(value) {
  return new Date(value).toLocaleDateString(locale(), { weekday: 'short' });
}

/** A day and a month, without the year. */
export function dayOf(value) {
  return new Date(value).toLocaleDateString(locale(), { day: 'numeric', month: 'short' });
}

/** The clocks of the server and of this device may differ by some seconds. */
const CLOCK_SLACK = 15000;

export function minutesUntil(value) {
  return Math.max(0, Math.ceil((new Date(value) - Date.now() - CLOCK_SLACK) / 60000));
}

export const KINDS = { kvm_vm: 'KVM', lxc_ct: 'LXC', oci_compose: 'OCI' };
/** What a workload is in plain words, with its number: `Virtual machine 101`. */
export const kindOf = (one) => `${t(`kind-${one.kind}`)} ${one.vmid}`;
/** The icon of each kind of workload. */
export const KIND_SYMBOLS = { kvm_vm: 'monitor', lxc_ct: 'container', oci_compose: 'layers' };

/** Tone and text of a workload's state. */
export function status(workload) {
  if (workload.vm?.template) return ['muted', t('template')];
  const tones = { running: 'ok', isolated: 'err', error: 'err', stopped: 'muted', unknown: 'muted' };
  return [tones[workload.status] ?? 'warn', t(`status-${workload.status}`)];
}

/** What someone wants to do, such as `workload.stop`. */
export function askedAction(action) {
  const names = {
    'workload.stop': 'asks-workload-stop',
    'workload.delete': 'asks-workload-delete',
    'workload.isolate': 'asks-workload-isolate',
    'workload.exec': 'asks-workload-exec',
    'workload.detach': 'asks-workload-detach',
    'workload.restore_snapshot': 'asks-workload-restore',
    'workload.delete_snapshot': 'asks-snapshot-delete',
    'vapp.stop': 'asks-vapp-stop',
    'schedule.create': 'asks-schedule-create',
    'node.power_off': 'asks-node-power-off',
    'node.remove': 'asks-node-remove',
    'node.confirm_down': 'asks-node-confirm-down',
    'replica.delete': 'asks-replica-delete',
    'backup.delete': 'asks-backup-delete',
    'backup.forget_repository': 'asks-backup-forget',
  };
  const key = names[action];
  return key && has(key) ? t(key) : action;
}

export function noticeText(notice) {
  const { kind, node: host, name, pool, reason, value, threshold, metric } = notice;
  const metrics = { cpu_pct: 'metric-cpu', zfs_capacity_pct: 'metric-storage', nvme_temp_c: 'metric-temperature' };
  const measured = metrics[metric] ? t(metrics[metric]) : metric;
  const amount = (amount) => (metric === 'nvme_temp_c' ? `${number(amount)} °C` : percent(amount));
  switch (kind) {
    case 'alert': return [`${host}: ${measured} ${amount(value)}`, t('notice-limit', { limit: amount(threshold) })];
    case 'alert_over': return [t('notice-alert-over', { host, name: measured, value: amount(value) })];
    case 'host_lost': return [t('notice-host-lost', { host })];
    case 'host_back': return [t('notice-host-back', { host })];
    case 'disk_failing': return [t('notice-disk-failing', { host }), `${notice.device} ${notice.model}`];
    case 'storage_lost': return [t('notice-storage-lost', { host, name: pool })];
    case 'storage_back': return [t('notice-storage-back', { host, name: pool })];
    case 'workload_down': return [t('notice-workload-down', { name })];
    case 'backup_failed': return [t('notice-backup-failed', { name }), reason];
    case 'copy_failed': return [t('notice-copy-failed', { name }), reason];
    case 'test_failed': return [t('notice-test-failed', { name }), reason];
    case 'approval_waiting': return [`${notice.requested_by}: ${askedAction(notice.action)}`, notice.target];
    case 'power_lost': return [t('notice-power-lost', { host }), notice.charge_pct !== null && notice.charge_pct !== undefined ? t('ups-charged', { value: percent(notice.charge_pct) }) : ''];
    case 'power_back': return [t('notice-power-back', { host })];
    case 'powering_off': return [t('notice-powering-off', { host })];
    case 'update_available': return [t('update-available', { version: notice.version })];
    case 'storage_filling': return [t('notice-storage-filling', { host, name: pool, days: notice.days })];
    case 'app_update': return [t('notice-app-update', { name })];
    case 'update_undone': return [t('notice-update-undone', { name }), reason];
    case 'attention': return [notice.problem];
    default: return [kind];
  }
}
