// Tags, and what can be done with several workloads at once.

import { call, get, guarded, guardOf } from './api.js';
import { t } from './i18n.js';
import { data, finished, load, workload } from './store.js';
import { announce, approvesOwn, ask, explain, operate } from './work.js';
import { canStart, isRunning, isTemplate } from './workload.js';

export const tagsOf = (one) => one.labels?.tags ?? [];

/** All tags in use, in alphabetical order. */
export const knownTags = () => [...new Set((data.workloads ?? []).flatMap(tagsOf))].sort((a, b) => a.localeCompare(b));

/** Tags may contain spaces, so only commas and lines separate them. */
export const readTags = (text) => [...new Set(text.split(/[,\n]/).map((tag) => tag.trim()).filter(Boolean))];

const TAG = /^[\p{L}\p{N}]([\p{L}\p{N} ._-]{0,30}[\p{L}\p{N}])?$/u;

export const tagField = (about = {}) => {
  const known = knownTags().slice(0, 12).join(', ');
  return {
    name: 'tags',
    label: t('tags'),
    hint: known ? t('tags-known', { tags: known }) : t('tags-hint'),
    optional: true,
    check: (text) => (readTags(text).length <= 16 && readTags(text).every((tag) => TAG.test(tag)) ? '' : t('tags-wrong')),
    ...about,
  };
};

const putLabels = (one, labels) => call('PUT', ['workloads', one.vmid, 'labels'], { body: labels });

export function editLabels({ vmid }) {
  const one = workload(vmid);
  if (!one) return;
  const label = t('job-labels', { name: one.name });
  ask({
    title: label,
    submit: t('save'),
    fields: [
      tagField({ value: tagsOf(one).join(', ') }),
      { name: 'notes', type: 'area', label: t('notes'), hint: t('notes-hint'), rows: 6, value: one.labels?.notes, optional: true },
    ],
    run: ({ tags, notes }, dialog) => operate(label, () => putLabels(one, { tags: readTags(tags), notes }), { dialog, topics: ['workloads'] }),
  });
}

function report(label, count, failures, topics) {
  if (failures.length) announce(`${label}: ${t('many-failed', { failed: failures.length, count, reason: failures[0] })}`, { tone: 'err' });
  else announce(`${label}: ${t('many-done', { count })}`);
  load(...topics, 'tasks', 'approvals');
}

/** Does the same to all, one after the other, and goes on after a failure. */
export async function each(label, all, work, topics = []) {
  const failures = [];
  let isStopped = false;
  let done = 0;
  for (const one of all) {
    announce(`${label}: ${t('many-progress', { done: done + 1, count: all.length, name: one.name })}`, { tone: 'warn', stop: () => { isStopped = true; } });
    try {
      const answer = await work(one);
      if (answer?.state === 'running' && answer.id && answer.action) await finished(answer);
    } catch (error) {
      failures.push(`${one.name}: ${explain(error)}`);
    }
    done += 1;
    if (isStopped) break;
  }
  report(label, done, failures, topics);
}

/** Approvals can take long, so nobody waits for that of another one. */
async function stopAll(label, all) {
  const waiting = [];
  const failures = [];
  await Promise.all(all.map((one) => guarded(guardOf(one, 'stop'), 'POST', ['workloads', one.vmid, 'stop'], { force: false }, (ticket, stop) => {
    waiting.push(stop);
    // Each of them needs an approval of its own, which the list of requests offers.
    announce(`${label}: ${t(approvesOwn(ticket) ? 'job-awaits-own-approval' : 'job-awaits-approval')}`, { tone: 'warn', stop: () => waiting.forEach((giveUp) => giveUp()) });
    load('approvals');
  }).catch((error) => failures.push(`${one.name}: ${explain(error)}`))));
  report(label, all.length, failures, ['workloads']);
}

const working = (dialog, label) => {
  dialog.close();
  announce(`${label}: ${t('job-working')}`, { tone: 'warn' });
};

function stop(all) {
  const label = t('many-stop');
  ask({
    title: label,
    note: t('many-stop-note', { names: all.map((one) => one.name).join(', ') }),
    submit: t('stop'),
    danger: true,
    run: (_, dialog) => {
      working(dialog, label);
      stopAll(label, all);
    },
  });
}

function snapshot(all) {
  const label = t('many-snapshot');
  ask({
    title: label,
    note: `${t('snapshot-note')} ${t('many-one-by-one')}`,
    submit: t('web-take-snapshot'),
    fields: [{ name: 'description', label: t('description'), optional: true }],
    run: ({ description }, dialog) => {
      dialog.close();
      each(label, all, (one) => call('POST', ['workloads', one.vmid, 'snapshots'], { body: { name: null, description } }));
    },
  });
}

async function backUp(all) {
  const label = t('many-back-up');
  const repositories = await get(['backup', 'repositories']).catch(() => []);
  ask({
    title: label,
    note: `${t('back-up-note')}. ${t('many-one-by-one')}`,
    submit: t('back-up'),
    fields: [{ name: 'repository', type: 'select', label: t('repository'), options: repositories.map(({ name }) => [name, name]), empty: t('web-no-repository') }],
    run: ({ repository }, dialog) => {
      dialog.close();
      each(label, all, (one) => call('POST', ['workloads', one.vmid, 'backup'], { body: { repository } }));
    },
  });
}

function tag(all) {
  const label = t('many-label');
  const present = [...new Set(all.flatMap(tagsOf))].sort((a, b) => a.localeCompare(b));
  ask({
    title: label,
    submit: t('save'),
    fields: [
      tagField({ label: t('tags-add') }),
      ...(present.length ? [{ name: 'gone', type: 'many', label: t('tags-remove'), options: present.map((name) => [name, name]), optional: true }] : []),
    ],
    run: ({ tags, gone = [] }, dialog) => {
      const added = readTags(tags);
      dialog.close();
      each(label, all, (one) => {
        const kept = tagsOf(one).filter((name) => !gone.includes(name));
        return putLabels(one, { tags: [...new Set([...kept, ...added])], notes: one.labels?.notes ?? '' });
      }, ['workloads']);
    },
  });
}

/** What `chosen` have in common. An action is for those of them that can do it. */
export function manyActions(chosen) {
  const real = chosen.filter((one) => !isTemplate(one));
  const [startable, stoppable] = [real.filter(canStart), real.filter(isRunning)];
  return [
    { label: t('start'), symbol: 'play', of: startable, run: () => each(t('many-start'), startable, (one) => call('POST', ['workloads', one.vmid, 'start']), ['workloads']) },
    { label: t('stop'), symbol: 'power', of: stoppable, run: () => stop(stoppable) },
    { label: t('web-take-snapshot'), symbol: 'camera', of: real, run: () => snapshot(real) },
    { label: t('back-up'), symbol: 'archive', of: real, run: () => backUp(real) },
    { label: t('tags'), symbol: 'tag', of: chosen, run: () => tag(chosen) },
  ];
}
