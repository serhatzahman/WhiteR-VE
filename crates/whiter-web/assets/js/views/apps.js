// Applications that can be installed with a few answers, and those that are.

import { address } from '../app.js';
import { call, session } from '../api.js';
import { button, fill, h, heading, list, options, pageHead, row, state } from '../dom.js';
import { mebibytes, status } from '../format.js';
import { has, t, words } from '../i18n.js';
import { data, errors, nodes, scope, workload } from '../store.js';
import { ask, operate } from '../work.js';
import { nodeOptions, poolOptions, projectOptions } from './create.js';

let category = '';

const nameOfCategory = (id) => (has(`app-${id}`) ? t(`app-${id}`) : t('app-other'));

/** Where an application can be reached. Without a host it is where this page has come from. */
function addressOf(app, link) {
  const host = app.host ?? location.hostname;
  const isPage = ['http', 'https'].includes(link.scheme);
  return { isPage, text: isPage ? `${link.scheme}://${host}:${link.port}${link.path}` : `${host}:${link.port}` };
}

function setting(one) {
  const field = { name: `value-${one.name}`, label: words(one.label), value: one.default ?? '' };
  switch (one.kind) {
    case 'password': return { ...field, type: 'password', value: '', hint: t('app-password-hint') };
    case 'agreement': return { ...field, type: 'toggle', value: false, hint: one.url, check: (accepted) => (accepted ? '' : t('app-must-accept')) };
    case 'choice': return { ...field, type: 'select', options: one.options.map((option) => [option, option]) };
    case 'port': return { ...field, type: 'number', min: 1, max: 65535 };
    case 'timezone': return { ...field, value: Intl.DateTimeFormat().resolvedOptions().timeZone };
    case 'share': return { ...field, type: 'select', hint: t('app-share-hint'), options: [['', t('app-share-none')], ...(data.shares ?? []).map((share) => [share.name, [share.name, share.project_id, nodes().length > 1 && share.node].filter(Boolean).join(', ')])], optional: true };
    case 'address': return { ...field, value: one.default || location.hostname };
    default: return field;
  }
}

function install(app) {
  const label = t('app-install-title', { name: app.name });
  const asked = app.settings.filter((one) => one.label);
  ask({
    title: label,
    note: app.after ? t('app-after', { what: words(app.after) }) : null,
    submit: t('app-install'),
    fields: [
      { name: 'name', label: t('name'), value: app.id },
      { name: 'project', type: 'select', label: t('project'), options: projectOptions(), value: scope.project, empty: t('projects-empty') },
      nodes().length > 1 && { name: 'node', type: 'select', label: t('node'), options: nodeOptions(), optional: true },
      { name: 'pool', type: 'select', label: t('storage-pool'), options: poolOptions(), empty: t('pools-empty') },
      { name: 'disk', type: 'number', label: t('disk-gib'), value: app.disk_gib, min: 1, hint: t('app-disk-hint') },
      ...asked.map(setting),
    ].filter(Boolean),
    run: (answers, dialog) => {
      const values = Object.fromEntries(asked.map((one) => [one.name, String(answers[`value-${one.name}`])]));
      const body = { name: answers.name, project_id: answers.project, node: answers.node || null, pool: answers.pool, disk_gib: answers.disk, values };
      return operate(label, () => call('POST', ['apps', app.id, 'install'], { body }), { dialog, topics: ['workloads', 'installed', 'pools', 'quotas'] });
    },
  });
}

function update(one, app) {
  const label = t('app-update-title', { name: app?.name ?? one.name });
  ask({
    title: label,
    note: t('app-update-note'),
    submit: t('app-update'),
    run: (_, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'update']), { dialog, topics: ['workloads'] }),
  });
}

function build() {
  const installed = h('div');
  const catalog = h('ul', { class: 'catalog' });
  const picker = h('select', { class: 'select', 'aria-label': t('web-kind'), onchange: () => {
    category = picker.value;
    view.update();
  } });
  const element = h('div', { class: 'view' }, pageHead(t('web-tab-apps'), t('web-app-store-hint')), h('section', null, heading(t('apps-installed')), installed), h('section', null, heading(t('web-app-store'), picker), catalog));
  let seen = '';
  const view = {
    element,
    update() {
      const offers = data.apps ?? [];
      const own = (data.installed ?? []).filter((app) => !scope.project || app.project_id === scope.project);
      const now = JSON.stringify([category, scope.project, offers.length, own, own.map((app) => workload(app.vmid)?.status), data.apps === undefined, errors.apps?.message]);
      if (now === seen) return;
      seen = now;
      fill(installed, list(own.map((app) => {
        const one = workload(app.vmid);
        const offer = offers.find((known) => known.id === app.app);
        const condition = one ? status(one) : ['muted', t('status-unknown')];
        const links = app.links.map((link) => {
          const { isPage, text: place } = addressOf(app, link);
          const label = link.name ? `${words(link.name)}: ` : '';
          return h('div', { class: 'detail' }, label, isPage ? h('a', { href: place, target: '_blank', rel: 'noopener noreferrer' }, place) : place);
        });
        return row([one ? h('a', { href: address('workload', app.vmid) }, one.name) : h('span', null, offer?.name ?? app.app), state(condition)], links,
          one && session.canOperate && button(t('app-update'), () => update(one, offer), { disabled: one.status !== 'running' }));
      }), t('web-apps-none')));
      const categories = [...new Set(offers.map((app) => app.category))];
      picker.hidden = categories.length < 2;
      fill(picker, options([['', t('filter-all')], ...categories.map((id) => [id, nameOfCategory(id)])], category));
      fill(catalog, offers.length ? offers.filter((app) => !category || app.category === category).map((app) => h('li', null,
        h('div', { class: 'line-main' }, h('h3', null, app.name), h('span', { class: 'detail' }, nameOfCategory(app.category)), h('p', null, words(app.about))),
        h('div', { class: 'catalog-foot' }, h('span', { class: 'detail' }, `${t('memory')} ${mebibytes(app.memory_mib)} · ${t('web-disk')} ${app.disk_gib} GB`), session.canOperate && h('button', { type: 'button', class: 'btn', 'aria-label': `${t('app-install')}: ${app.name}`, onclick: () => install(app) }, t('app-install')))))
        : h('li', { class: 'empty' }, data.apps === undefined ? t('loading') : t('nothing-found')));
    },
  };
  return view;
}

export default { build, topics: ['apps', 'installed', 'pools', 'shares'] };
