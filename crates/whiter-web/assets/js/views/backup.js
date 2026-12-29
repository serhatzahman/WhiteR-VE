// Where backups are kept, when they are made, and what can be restored.

import { call, get, session } from '../api.js';
import { address } from '../app.js';
import { bars, columns, nights } from '../chart.js';
import { button, fill, h, heading, list, menu, rowOf, state, switchOf, sync, tile, tileNote } from '../dom.js';
import { optional } from '../form.js';
import { KIND_SYMBOLS, bytes, clock, kindOf, ofBytes, time, weekday } from '../format.js';
import { t } from '../i18n.js';
import { knownTags } from '../many.js';
import { data, errors, inScope, scope, workload } from '../store.js';
import { ask, askGuarded, operate, request, reveal } from '../work.js';
import { freeNumber } from '../workload.js';
import { counted } from './tabbed.js';

const CALENDARS = [['0 2 * * *', 'calendar-nightly'], ['0 3 * * 0', 'calendar-weekly'], ['0 * * * *', 'calendar-hourly']];
const DAY = 24 * 3600 * 1000;
/** Nights that a row and a tile look back. */
const NIGHTS = 14;
const DAYS = 8;
/** More repositories than this are not asked what they contain. */
const MOST = 6;
/** What each repository contains, by its name. Null while it is not known. */
let stores = {};
let view = null;

async function look(name) {
  const answer = await get(['backup', 'repositories', name, 'backups']).catch(() => []);
  stores = { ...stores, [name]: answer };
  view?.update();
}

function lookAll() {
  const names = (data.repositories ?? []).slice(0, MOST).map((one) => one.name);
  stores = Object.fromEntries(names.map((name) => [name, stores[name] ?? null]));
  names.forEach(look);
}

/** Everything that the repositories have of the chosen project, each with the name of its repository. */
const kept = () => Object.entries(stores).flatMap(([repository, backups]) => (backups ?? []).map((one) => ({ ...one, repository })))
  .filter((one) => (!scope.project || one.project_id === scope.project) && one.points.length);
const isKnown = () => Object.values(stores).every((backups) => backups !== null);
const takenOf = (one) => one.points.map((point) => Date.parse(point.taken_utc)).filter(Number.isFinite);

function when(at) {
  const today = new Date().setHours(0, 0, 0, 0);
  if (at >= today) return t('web-today-at', { time: clock(at) });
  if (at >= today - DAY) return t('web-yesterday-at', { time: clock(at) });
  return t('web-days-ago', { days: Math.round((today - new Date(at).setHours(0, 0, 0, 0)) / DAY) });
}

function placeOf(values) {
  if (values.place === 's3') {
    return {
      remote: { kind: 's3', endpoint: values.endpoint, region: optional(values.region), bucket: values.bucket, prefix: values.prefix },
      access: { access_key: values.access, secret_key: values.secret },
    };
  }
  return {
    remote: { kind: 'sftp', host: values.server, port: values.port, user: values.user, directory: values.directory },
    access: values.login === 'password' ? { password: values.password } : { private_key: `${values.key}\n`, passphrase: optional(values.passphrase) },
  };
}

function putRepository(name, body, dialog) {
  const label = `${t('repository-add')}: ${name}`;
  return operate(label, () => call('PUT', ['backup', 'repositories', name], { body }), {
    dialog,
    topics: ['repositories'],
    done: (answer) => {
      lookAll();
      if (answer?.recovery_key) reveal(t('secret-recovery-key'), answer.recovery_key);
    },
  });
}

function addRepository() {
  const at = (...places) => (values) => places.includes(values.place);
  const by = (login) => (values) => values.place === 'sftp' && values.login === login;
  ask({
    title: t('repository-add'),
    submit: t('save'),
    fields: [
      { name: 'name', label: t('name'), placeholder: 'nas' },
      { name: 'place', type: 'pills', label: t('repository-place'), options: [['folder', t('repository-path')], ['s3', t('repository-s3')], ['sftp', t('repository-sftp')]] },
      { name: 'path', label: t('repository-path'), hint: t('repository-path-hint'), placeholder: '/mnt/nas/whiter', mono: true, when: at('folder') },
      { name: 'shared', type: 'toggle', label: t('repository-shared'), when: at('folder') },
      { name: 'immutable', type: 'toggle', label: t('immutable'), hint: t('immutable-hint'), when: at('folder') },
      { name: 'endpoint', label: t('s3-endpoint'), hint: t('s3-endpoint-hint'), placeholder: 'https://', when: at('s3') },
      { name: 'bucket', label: t('s3-bucket'), hint: t('s3-bucket-hint'), when: at('s3') },
      { name: 'prefix', label: t('s3-prefix'), optional: true, when: at('s3') },
      { name: 'region', label: t('s3-region'), hint: t('s3-region-hint'), optional: true, when: at('s3') },
      { name: 'access', wide: false, label: t('s3-access'), when: at('s3') },
      { name: 'secret', type: 'password', wide: false, label: t('s3-secret'), when: at('s3') },
      { name: 'server', label: t('server'), when: at('sftp') },
      { name: 'port', type: 'number', label: t('port'), value: 22, min: 1, max: 65535, when: at('sftp') },
      { name: 'user', label: t('username'), when: at('sftp') },
      { name: 'directory', label: t('repository-path'), hint: t('sftp-directory-hint'), when: at('sftp') },
      { name: 'login', type: 'pills', label: t('sftp-login'), options: [['password', t('password')], ['key', t('private-key')]], when: at('sftp') },
      { name: 'password', type: 'password', label: t('password'), when: by('password') },
      { name: 'key', type: 'area', label: t('private-key'), when: by('key') },
      { name: 'passphrase', type: 'password', label: t('key-passphrase'), optional: true, when: by('key') },
      { name: 'last', type: 'number', wide: false, label: t('keep-last'), value: 3, min: 0, max: 65535 },
      { name: 'daily', type: 'number', wide: false, label: t('keep-daily'), value: 7, min: 0, max: 65535 },
      { name: 'weekly', type: 'number', wide: false, label: t('keep-weekly'), value: 4, min: 0, max: 65535 },
      { name: 'monthly', type: 'number', wide: false, label: t('keep-monthly'), value: 6, min: 0, max: 65535 },
      { name: 'protect', type: 'number', label: t('protect-days'), hint: t('protect-days-hint'), value: 0, min: 0, max: 65535 },
      { name: 'recovery', type: 'password', label: t('recovery-key'), hint: t('recovery-key-hint'), optional: true },
    ],
    async run(values, dialog) {
      const isFolder = values.place === 'folder';
      const body = {
        path: isFolder ? values.path : null,
        ...(isFolder ? {} : placeOf(values)),
        shared: isFolder && values.shared,
        retention: { last: values.last, daily: values.daily, weekly: values.weekly, monthly: values.monthly },
        protect_days: values.protect,
        immutable: isFolder && values.immutable,
        recovery_key: optional(values.recovery),
      };
      if (values.place !== 'sftp') return putRepository(values.name, body, dialog);
      // Nothing is sent to a server before a person has compared its key.
      const { host, port } = body.remote;
      const { host_key: key } = await call('POST', ['backup', 'host-key'], { body: { host, port } });
      dialog.close();
      return ask({
        title: t('sftp-trust', { host }),
        note: t('sftp-trust-note', { key }),
        submit: t('certificate-trust'),
        run: (_, next) => putRepository(values.name, { ...body, remote: { ...body.remote, host_key: key } }, next),
      });
    },
  });
}

function addPlan() {
  const repositories = (data.repositories ?? []).map(({ name }) => [name, name]);
  const projects = (data.quotas ?? []).map((quota) => [quota.project_id, quota.project_id]);
  const tags = knownTags().map((name) => [name, name]);
  const workloads = (data.workloads ?? []).map((one) => [one.vmid, `${one.name} (${one.vmid})`]);
  ask({
    title: t('plan-add'),
    submit: t('save'),
    fields: [
      { name: 'name', label: t('name'), value: 'nightly' },
      { name: 'repository', type: 'select', label: t('repository'), options: repositories, empty: t('web-no-repository') },
      { name: 'when', type: 'select', label: t('calendar'), options: [...CALENDARS.map(([cron, key]) => [cron, t(key)]), ['', t('custom')]] , optional: true },
      { name: 'cron', label: t('calendar-cron'), hint: t('calendar-cron-hint'), value: '0 2 * * *', mono: true, when: (values) => values.when === '' },
      { name: 'which', type: 'pills', label: t('plan-which'), options: [['all', t('plan-all')], ['projects', t('plan-projects')], ...(tags.length ? [['tags', t('plan-tags')]] : []), ['vmids', t('plan-workloads')]] },
      { name: 'projects', type: 'many', label: t('projects'), options: projects, when: (values) => values.which === 'projects' },
      { name: 'tags', type: 'many', label: t('tags'), options: tags, when: (values) => values.which === 'tags' },
      { name: 'vmids', type: 'many', label: t('workloads'), options: workloads, when: (values) => values.which === 'vmids' },
      { name: 'copy', type: 'select', label: t('copy-to'), hint: t('plan-copy-hint'), options: [['', t('none')], ...repositories], optional: true, check: (copy, values) => (copy && copy === values.repository ? t('plan-copy-hint') : '') },
      { name: 'test', type: 'toggle', label: t('backup-test'), hint: t('backup-test-hint') },
      { name: 'config', type: 'toggle', label: t('plan-config'), value: true },
    ],
    run(values, dialog) {
      const select = { all: { all: true }, projects: { projects: values.projects }, tags: { tags: values.tags }, vmids: { vmids: values.vmids.map(Number) } }[values.which];
      const body = {
        repository: values.repository,
        calendar: values.when || values.cron,
        timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
        select,
        copy_to: optional(values.copy),
        test: values.test ? { wait_secs: 180 } : null,
        host_config: values.config,
        enabled: true,
      };
      return operate(`${t('plan-add')}: ${values.name}`, () => call('PUT', ['backup', 'plans', values.name], { body }), { dialog, topics: ['plans'] });
    },
  });
}

const pathOf = (repository, one, point, ...rest) => ['backup', 'repositories', repository, 'backups', one.workload_id, point.id, ...rest];

/** Asks how to restore `one`, which is what a repository has of a workload. */
export function restore(repository, one, point) {
  const isThere = (data.workloads ?? []).some((known) => known.id === one.workload_id || known.vmid === one.vmid);
  const label = t('job-restore', { name: one.name });
  ask({
    title: label,
    note: t('restore-note'),
    submit: t('restore'),
    fields: [
      { name: 'point', type: 'select', label: t('web-restore-point'), value: point.id, options: [...one.points].reverse().map((known) => [known.id, time(known.taken_utc)]) },
      { name: 'vmid', type: 'number', label: t('vmid'), value: isThere ? freeNumber() : one.vmid, min: 1 },
      { name: 'copy', type: 'toggle', label: t('restore-copy'), hint: t('restore-copy-hint'), value: isThere },
      { name: 'name', label: t('name'), value: isThere ? `${one.name}-copy` : one.name, when: (values) => values.copy },
      { name: 'instant', type: 'toggle', label: t('restore-instant'), hint: t('restore-instant-hint') },
      { name: 'start', type: 'toggle', label: t('start-now') },
    ],
    run(values, dialog) {
      const body = { vmid: values.vmid, name: values.copy ? values.name : null, as_copy: values.copy, instant: values.instant, start: values.instant || values.start, settle: values.instant };
      return operate(label, () => call('POST', pathOf(repository, one, { id: values.point }, 'restore'), { body }), { dialog, topics: ['workloads', 'recoveries', 'pools'] });
    },
  });
}

function test(repository, one, point) {
  const label = t('job-test-backup', { name: one.name, time: time(point.taken_utc) });
  ask({
    title: label,
    note: t('backup-test-hint'),
    submit: t('backup-test'),
    run: (_, dialog) => operate(label, () => call('POST', pathOf(repository, one, point, 'test'), { body: { wait_secs: 180 } }), { dialog }),
  });
}

function remove(repository, one, point) {
  askGuarded({
    label: t('job-delete-backup', { name: one.name }),
    note: t('delete-backup-note'),
    submit: t('delete'),
    fields: [],
    guard: { project: '*', action: 'backup.delete', target: `backup:${repository}/${one.workload_id}/${point.id}` },
    method: 'DELETE',
    path: pathOf(repository, one, point),
    done: () => look(repository),
  });
}

function repositoryRow(one) {
  const condition = one.available === null ? ['muted', one.node] : one.available ? ['ok', t('repository-available')] : ['err', t('repository-missing')];
  const space = one.total_bytes ? ofBytes(one.total_bytes - (one.free_bytes ?? 0), one.total_bytes) : null;
  const about = [one.path, one.node, one.immutable && t('immutable'), one.protect_days ? t('protected-days', { count: one.protect_days }) : null].filter(Boolean).join(', ');
  const act = (verb, key) => button(t(key), () => request(`${t(key)}: ${one.name}`, 'POST', ['backup', 'repositories', one.name, verb], undefined, { topics: ['repositories'] }));
  const forget = () => askGuarded({
    label: t('repository-forget', { name: one.name }),
    note: t('repository-forget-note'),
    submit: t('remove'),
    guard: { project: '*', action: 'backup.forget_repository', target: `repository:${one.name}` },
    method: 'DELETE',
    path: ['backup', 'repositories', one.name],
    topics: ['repositories'],
  });
  return rowOf(one.remote ? 'server' : 'hard-drive', [h('span', null, one.name), state(condition)], about,
    space && h('span', { class: 'figure' }, space),
    session.isAdmin && one.removable && (one.available ? act('eject', 'repository-eject') : act('connect', 'repository-connect')),
    session.isAdmin && menu(`${t('web-more')}: ${one.name}`, () => [{ label: t('remove'), symbol: 'trash-2', danger: true, run: forget }]));
}

const runPlan = (plan) => request(t('job-run-plan', { name: plan.name }), 'POST', ['backup', 'plans', plan.name, 'run'], undefined, { topics: ['plans'] });

/** A plan is switched on and off by sending all of it again. */
function setEnabled(plan, isOn) {
  const { repository, calendar, timezone, select, copy_to, test: tested, host_config } = plan;
  const body = { repository, calendar, timezone, select, copy_to, test: tested, host_config, enabled: isOn };
  return request(`${t(isOn ? 'enable' : 'disable')}: ${plan.name}`, 'PUT', ['backup', 'plans', plan.name], body, { topics: ['plans'] });
}

function planRow(plan) {
  const known = CALENDARS.find(([cron]) => cron === plan.calendar);
  const { projects = [], tags = [], vmids = [] } = plan.select ?? {};
  const what = plan.select?.all ? t('plan-all') : [...projects, ...tags, ...vmids.map((vmid) => workload(vmid)?.name ?? vmid)].join(', ');
  const about = [what, known ? t(known[1]) : plan.calendar, plan.timezone, plan.copy_to ? `${plan.repository} → ${plan.copy_to}` : plan.repository].filter(Boolean).join(', ');
  const drop = () => ask({
    title: t('remove-title', { name: plan.name }),
    note: t('remove-note'),
    submit: t('remove'),
    danger: true,
    run: (_, dialog) => operate(t('remove-title', { name: plan.name }), () => call('DELETE', ['backup', 'plans', plan.name]), { dialog, topics: ['plans'] }),
  });
  return rowOf('calendar', [h('span', null, plan.name), !plan.enabled && state(['muted', t('disabled')])], about,
    session.isAdmin && switchOf(t('web-plan-enabled', { name: plan.name }), plan.enabled, (isOn) => setEnabled(plan, isOn)),
    session.isAdmin && button(t('run-now'), () => runPlan(plan), { disabled: !plan.enabled }),
    session.isAdmin && menu(`${t('web-more')}: ${plan.name}`, () => [{ label: t('remove'), symbol: 'trash-2', danger: true, run: drop }]));
}

function recoveryRow(one) {
  const settle = () => request(t('job-settle', { name: one.name }), 'POST', ['workloads', one.vmid, 'settle'], undefined, { topics: ['recoveries', 'workloads'] });
  return rowOf('archive-restore', `${one.name} (${one.vmid})`, [`${one.repository}, ${t(one.purpose === 'test' ? 'recovery-test' : 'recovery-instant')}`, one.last_error && h('div', { class: 'err-text' }, one.last_error)],
    session.canOperate && one.purpose !== 'test' && button(t('settle'), settle));
}

/** The last nights of what a repository has of one workload, the oldest first. */
function nightsOf(one) {
  const taken = takenOf(one);
  const today = new Date().setHours(0, 0, 0, 0);
  const first = new Date(Math.min(...taken)).setHours(0, 0, 0, 0);
  const days = Array.from({ length: NIGHTS }, (_, at) => {
    const from = today - (NIGHTS - 1 - at) * DAY;
    if (taken.some((point) => point >= from && point < from + DAY)) return 'made';
    // Today's backup may still come.
    return from < first || from === today ? 'before' : 'none';
  });
  const made = days.filter((day) => day === 'made').length;
  return nights(t('web-nights-made', { made, all: NIGHTS }), days);
}

function pointRow(one, hasMany) {
  const latest = one.points[one.points.length - 1];
  const known = workload(one.vmid);
  const guarded = latest.protected_until_utc && new Date(latest.protected_until_utc) > new Date();
  const about = [known ? kindOf(known) : `${one.vmid}, ${one.project_id}`, hasMany && one.repository].filter(Boolean).join(', ');
  const check = () => request(t('job-check-backup', { name: one.name, time: time(latest.taken_utc) }), 'POST', pathOf(one.repository, one, latest, 'check'));
  const title = known ? h('a', { href: address('workload', one.vmid) }, one.name) : h('span', null, one.name);
  const row = rowOf(KIND_SYMBOLS[known?.kind] ?? 'archive', title, about,
    h('span', { class: 'figure fig-when' }, when(Date.parse(latest.taken_utc))),
    h('span', { class: 'figure' }, nightsOf(one)),
    h('span', { class: 'figure fig-count' }, t('web-points-short', { count: one.points.length })),
    h('span', { class: 'figure fig-size' }, bytes(one.stored_bytes)),
    session.canOperate && button(t('restore'), () => restore(one.repository, one, latest)),
    session.canOperate && menu(`${t('web-more')}: ${one.name}`, () => [
      { label: t('web-check'), symbol: 'check', run: check },
      { label: t('web-test'), symbol: 'play', run: () => test(one.repository, one, latest) },
      '-',
      { label: t('delete'), symbol: 'trash-2', danger: true, disabled: Boolean(guarded), title: guarded ? t('protected-until', { time: time(latest.protected_until_utc) }) : null, run: () => remove(one.repository, one, latest) },
    ]));
  row.key = `${one.repository} ${one.workload_id}`;
  return row;
}

/** Those that should have a backup, and how many of them got one in the last day. */
function covered(own) {
  const all = inScope().filter((one) => !one.vm?.template);
  const since = Date.now() - DAY;
  const fresh = new Set(own.filter((one) => takenOf(one).some((point) => point >= since)).map((one) => one.vmid));
  return [all.filter((one) => fresh.has(one.vmid)).length, all.length];
}

function verdict(own) {
  const known = data.repositories;
  if (!known || !isKnown()) return [t('web-tab-backup')];
  const active = (data.plans ?? []).filter((plan) => plan.enabled);
  const next = active.map((plan) => CALENDARS.find(([cron]) => cron === plan.calendar)).find(Boolean);
  const about = !known.length ? t('web-backups-none-about') : !active.length ? t('web-plans-none-active') : next ? t('web-plans-next', { count: active.length, when: t(next[1]) }) : t('web-plans-active', { count: active.length });
  if (!known.length) return [t('repositories-empty'), about];
  const [made, all] = covered(own);
  if (!all) return [t('web-tab-backup'), about];
  return [made === all ? t('web-backup-all', { count: all }) : made ? t('web-backup-some', { made, all }) : t('web-backup-none'), about];
}

function figures(own) {
  const known = data.repositories;
  if (!known?.length || !isKnown()) return [];
  const taken = own.flatMap(takenOf);
  const [made, all] = covered(own);
  const stored = own.reduce((sum, one) => sum + one.stored_bytes, 0);
  const count = own.reduce((sum, one) => sum + one.points.length, 0);
  const last = tile(t('web-backup-last'), '', taken.length ? when(Math.max(...taken)) : t('web-backups-none'),
    all > 0 && tileNote(t('web-backup-covered', { made, all }), made === all ? 'ok' : 'warn'),
    count > 0 && tileNote(t('web-backup-kept', { count, size: bytes(stored) })));
  const today = new Date().setHours(0, 0, 0, 0);
  const perDay = Array.from({ length: DAYS }, (_, at) => today - (DAYS - 1 - at) * DAY).map((from) => [from, taken.filter((point) => point >= from && point < from + DAY).length]);
  const daily = tile(t('web-backups'), t('web-backups-nightly'), t('web-points-short', { count: perDay.reduce((sum, [, made]) => sum + made, 0) }),
    columns(t('web-backups-nightly'), perDay.map(([from, made], at) => ({ name: at === DAYS - 1 ? t('web-today') : weekday(from), value: made, words: made ? t('web-points', { count: made }) : t('web-backups-missed'), isShown: at === DAYS - 1 || made !== perDay[at - 1]?.[1] }))));
  const sized = known.filter((one) => one.total_bytes);
  const used = sized.reduce((sum, one) => sum + one.total_bytes - (one.free_bytes ?? 0), 0);
  const total = sized.reduce((sum, one) => sum + one.total_bytes, 0);
  const places = tile(t('repositories'), t('web-repositories-count', { count: known.length }), total ? ofBytes(used, total) : t('web-repositories-count', { count: known.length }),
    bars(t('repositories'), known.slice(0, 4).map((one) => {
      const full = one.total_bytes ? ((one.total_bytes - (one.free_bytes ?? 0)) / one.total_bytes) * 100 : 0;
      const words = one.available === false ? t('repository-missing') : one.total_bytes ? ofBytes(one.total_bytes - (one.free_bytes ?? 0), one.total_bytes) : t('repository-available');
      return { name: one.name, share: full, value: words, note: words, tone: one.available === false || full > 85 ? 'warn' : '' };
    })));
  const heavy = [...own].sort((a, b) => b.stored_bytes - a.stored_bytes).slice(0, 4);
  const most = heavy[0]?.stored_bytes || 1;
  const largest = heavy.length > 0 && tile(t('web-backup-largest'), '', heavy[0].name,
    bars(t('web-backup-largest'), heavy.map((one) => ({ name: one.name, share: (one.stored_bytes / most) * 100, value: bytes(one.stored_bytes), note: bytes(one.stored_bytes) }))));
  return [last, daily, places, largest];
}

/** Starts the plans without waiting for their time. */
function runNow() {
  const active = (data.plans ?? []).filter((plan) => plan.enabled);
  if (active.length === 1) return runPlan(active[0]);
  return ask({
    title: t('run-now'),
    submit: t('run-now'),
    fields: [{ name: 'plan', type: 'select', label: t('plans'), options: active.map((plan) => [plan.name, plan.name]) }],
    run: ({ plan }, dialog) => {
      dialog.close();
      return runPlan(active.find((one) => one.name === plan));
    },
  });
}

function build() {
  const name = h('h1', { tabindex: '-1' }, t('web-tab-backup'));
  const about = h('p', { class: 'page-about', hidden: true });
  const actions = h('div', { class: 'actions' });
  const tiles = h('div', { class: 'tiles' });
  const parts = Object.fromEntries(['recoveries', 'plans', 'points', 'repositories'].map((part) => [part, h('section', { class: 'part' })]));
  const element = h('div', { class: 'view' }, h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, name, about), actions), tiles, h('div', { class: 'parts' }, Object.values(parts)));
  let seen = '';
  let asked = '';
  view = {
    element,
    shown: lookAll,
    update() {
      const known = data.repositories ?? [];
      const names = known.map((one) => one.name).join(' ');
      if (names !== asked) {
        asked = names;
        lookAll();
      }
      const now = JSON.stringify([known, data.plans, data.recoveries, stores, scope.project, Object.keys(errors), data.repositories === undefined, inScope().map((one) => [one.vmid, one.name, one.kind])]);
      if (now === seen) return;
      seen = now;
      const own = kept();
      const [headline, words] = verdict(own);
      name.textContent = headline;
      about.textContent = words ?? '';
      about.hidden = !words;
      const canRun = session.isAdmin && (data.plans ?? []).some((plan) => plan.enabled);
      sync(actions, canRun && button(t('web-backup-now'), runNow, { kind: 'btn btn-main', symbol: 'archive' }));
      sync(tiles, figures(own));
      const nothing = (topic, key) => (data[topic] === undefined ? t('loading') : t(errors[topic]?.status === 403 ? 'web-not-allowed' : key));
      parts.recoveries.hidden = !data.recoveries?.length;
      fill(parts.recoveries, heading(t('recoveries')), list((data.recoveries ?? []).map(recoveryRow), ''));
      const plans = data.plans ?? [];
      fill(parts.plans, heading(counted(t('plans'), plans.length > 0 && t('web-plans-count', { count: plans.length })), session.isAdmin && button(t('plan-add'), addPlan, { symbol: 'plus' })),
        list(plans.map(planRow), nothing('plans', 'plans-empty')));
      const workloads = new Set(own.map((one) => one.vmid)).size;
      fill(parts.points, heading(counted(t('backups'), workloads > 0 && t('web-workloads-count', { count: workloads }))),
        list([...own].sort((a, b) => a.name.localeCompare(b.name)).map((one) => pointRow(one, known.length > 1)), !known.length ? t('restore-points-empty') : isKnown() ? t('backups-empty') : t('loading')));
      fill(parts.repositories, heading(counted(t('repositories'), known.length > 0 && t('web-repositories-count', { count: known.length })), session.isAdmin && button(t('repository-add'), addRepository, { symbol: 'plus' })),
        list(known.map(repositoryRow), nothing('repositories', 'repositories-empty')));
    },
  };
  return view;
}

export default { build, topics: ['repositories', 'plans', 'recoveries', 'workloads'] };
