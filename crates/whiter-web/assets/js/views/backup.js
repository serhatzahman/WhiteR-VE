// Where backups are kept, when they are made, and what can be restored.

import { call, get, session } from '../api.js';
import { button, fill, h, heading, list, menu, options, pageHead, row, state } from '../dom.js';
import { optional } from '../form.js';
import { bytes, time } from '../format.js';
import { t } from '../i18n.js';
import { knownTags } from '../many.js';
import { data, errors, scope, workload } from '../store.js';
import { ask, askGuarded, operate, request, reveal } from '../work.js';
import { freeNumber } from '../workload.js';

let chosen = null;
/** What the chosen repository contains. */
let stored = { name: null, backups: null };
let view = null;

const CALENDARS = [['0 2 * * *', 'calendar-nightly'], ['0 3 * * 0', 'calendar-weekly'], ['0 * * * *', 'calendar-hourly']];

async function look(name) {
  if (stored.name !== name) stored = { name, backups: null };
  const mine = stored;
  mine.backups = await get(['backup', 'repositories', name, 'backups']).catch(() => []);
  if (mine === stored) view?.update();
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
      chosen = name;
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

function test(one, point) {
  const label = t('job-test-backup', { name: one.name, time: time(point.taken_utc) });
  ask({
    title: label,
    note: t('backup-test-hint'),
    submit: t('backup-test'),
    run: (_, dialog) => operate(label, () => call('POST', pathOf(stored.name, one, point, 'test'), { body: { wait_secs: 180 } }), { dialog }),
  });
}

function remove(one, point) {
  askGuarded({
    label: t('job-delete-backup', { name: one.name }),
    note: t('delete-backup-note'),
    submit: t('delete'),
    fields: [],
    guard: { project: '*', action: 'backup.delete', target: `backup:${stored.name}/${one.workload_id}/${point.id}` },
    method: 'DELETE',
    path: pathOf(stored.name, one, point),
    done: () => look(stored.name),
  });
}

function repositoryRow(one) {
  const condition = one.available === null ? ['muted', one.node] : one.available ? ['ok', t('repository-available')] : ['err', t('repository-missing')];
  const space = one.total_bytes ? `${bytes(one.total_bytes - (one.free_bytes ?? 0))} / ${bytes(one.total_bytes)}` : null;
  const about = [one.path, one.node, one.immutable && t('immutable'), one.protect_days ? t('protected-days', { count: one.protect_days }) : null, space].filter(Boolean).join(' · ');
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
  return row([h('span', null, one.name), state(condition)], about,
    session.isAdmin && one.removable && (one.available ? act('eject', 'repository-eject') : act('connect', 'repository-connect')),
    session.isAdmin && button(t('remove'), forget, { kind: 'btn btn-ghost' }));
}

function planRow(plan) {
  const known = CALENDARS.find(([cron]) => cron === plan.calendar);
  const { projects = [], tags = [], vmids = [] } = plan.select ?? {};
  const what = plan.select?.all ? t('plan-all') : [...projects, ...tags, ...vmids.map((vmid) => workload(vmid)?.name ?? vmid)].join(', ');
  const about = [what, known ? t(known[1]) : plan.calendar, plan.timezone, plan.copy_to ? `${plan.repository} → ${plan.copy_to}` : plan.repository, !plan.enabled && t('disabled')].filter(Boolean).join(' · ');
  const run = () => request(t('job-run-plan', { name: plan.name }), 'POST', ['backup', 'plans', plan.name, 'run'], undefined, { topics: ['plans'] });
  const drop = () => ask({
    title: t('remove-title', { name: plan.name }),
    note: t('remove-note'),
    submit: t('remove'),
    danger: true,
    run: (_, dialog) => operate(t('remove-title', { name: plan.name }), () => call('DELETE', ['backup', 'plans', plan.name]), { dialog, topics: ['plans'] }),
  });
  return row(plan.name, about, session.isAdmin && button(t('run-now'), run), session.isAdmin && button(t('remove'), drop, { kind: 'btn btn-ghost' }));
}

function recoveryRow(one) {
  const settle = () => request(t('job-settle', { name: one.name }), 'POST', ['workloads', one.vmid, 'settle'], undefined, { topics: ['recoveries', 'workloads'] });
  return row(`${one.name} (${one.vmid})`, [`${one.repository} · ${t(one.purpose === 'test' ? 'recovery-test' : 'recovery-instant')}`, one.last_error && h('div', { class: 'err-text' }, one.last_error)],
    session.canOperate && one.purpose !== 'test' && button(t('settle'), settle));
}

function build() {
  const repositories = h('div');
  const plans = h('div');
  const recoveries = h('div');
  const recovering = h('section', { hidden: true }, heading(t('recoveries')), recoveries);
  const picker = h('select', { class: 'select', 'aria-label': t('select-repository'), onchange: () => {
    chosen = picker.value;
    view.update();
  } });
  const points = h('div');
  const element = h('div', { class: 'view' }, pageHead(t('web-tab-backup')), recovering,
    h('div', { class: 'columns' },
      h('section', null, heading(t('repositories'), session.isAdmin && button(t('add'), addRepository, { symbol: 'plus' })), repositories),
      h('section', null, heading(t('plans'), session.isAdmin && button(t('add'), addPlan, { symbol: 'plus' })), plans)),
    h('section', null, heading(t('backups'), picker), points));
  let seen = '';
  view = {
    element,
    shown() {
      if (stored.name) look(stored.name);
    },
    update() {
      const known = data.repositories ?? [];
      if (!known.some((one) => one.name === chosen)) chosen = known[0]?.name ?? null;
      if (chosen && stored.name !== chosen) look(chosen);
      const now = JSON.stringify([known, data.plans, data.recoveries, chosen, stored, scope.project, Object.keys(errors), data.repositories === undefined]);
      if (now === seen) return;
      seen = now;
      const nothing = (topic, key) => (data[topic] === undefined ? t('loading') : t(errors[topic]?.status === 403 ? 'web-not-allowed' : key));
      fill(repositories, list(known.map(repositoryRow), nothing('repositories', 'repositories-empty')));
      fill(plans, list((data.plans ?? []).map(planRow), nothing('plans', 'plans-empty')));
      recovering.hidden = !data.recoveries?.length;
      fill(recoveries, list((data.recoveries ?? []).map(recoveryRow), ''));
      picker.hidden = known.length < 2;
      fill(picker, options(known.map((one) => [one.name, one.name]), chosen));
      const own = (stored.backups ?? []).filter((one) => !scope.project || one.project_id === scope.project).filter((one) => one.points.length);
      fill(points, list(own.map((one) => {
        const latest = one.points[one.points.length - 1];
        const guarded = latest.protected_until_utc && new Date(latest.protected_until_utc) > new Date();
        const about = [time(latest.taken_utc), t('web-points', { count: one.points.length }), t('stored-size', { size: bytes(one.stored_bytes) }), guarded && t('protected-until', { time: time(latest.protected_until_utc) })].filter(Boolean).join(' · ');
        const check = () => request(t('job-check-backup', { name: one.name, time: time(latest.taken_utc) }), 'POST', pathOf(stored.name, one, latest, 'check'));
        return row([h('span', null, one.name), h('span', { class: 'quiet' }, `${one.vmid} · ${one.project_id}`)], about,
          session.canOperate && button(t('restore'), () => restore(stored.name, one, latest)),
          session.canOperate && menu(`${t('web-more')}: ${one.name}`, () => [
            { label: t('web-check'), symbol: 'check', run: check },
            { label: t('web-test'), symbol: 'play', run: () => test(one, latest) },
            '-',
            { label: t('delete'), symbol: 'trash-2', danger: true, disabled: Boolean(guarded), title: guarded ? t('protected-until', { time: time(latest.protected_until_utc) }) : null, run: () => remove(one, latest) },
          ]));
      }), chosen ? (stored.backups ? t('backups-empty') : t('loading')) : t('restore-points-empty')));
    },
  };
  return view;
}

export default { build, topics: ['repositories', 'plans', 'recoveries', 'workloads'] };
