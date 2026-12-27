// Applications that can be installed with a few answers, and those that are.

import { show } from '../app.js';
import { call, session } from '../api.js';
import { button, dot, fill, h, heading, list, row, segments } from '../dom.js';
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
  const catalog = h('div', { class: 'catalog-grid' });
  const picker = h('div');
  const element = h('section', { class: 'stack' }, h('div', null, heading(t('apps-installed')), installed), h('div', null, heading(t('web-app-store'), picker), h('p', { class: 'form-hint' }, t('web-app-store-hint'))), catalog);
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
        const [tone, text] = one ? status(one) : ['muted', t('status-unknown')];
        const links = app.links.map((link) => {
          const { isPage, text: address } = addressOf(app, link);
          const label = link.name ? `${words(link.name)}: ` : '';
          return h('div', { class: 'mono detail' }, label, isPage ? h('a', { href: address, target: '_blank', rel: 'noopener noreferrer' }, address) : address);
        });
        return row(h('span', { class: 'with-dot' }, dot(tone), h('strong', null, one?.name ?? offer?.name ?? app.app), h('span', { class: 'quiet' }, `${offer?.name ?? app.app} · ${text}`)), links,
          one && button(t('web-details'), () => show('workloads', { vmid: app.vmid })),
          one && session.canOperate && button(t('app-update'), () => update(one, offer), { symbol: 'refresh-cw', disabled: one.status !== 'running' }));
      }), t('web-apps-none')));
      const categories = [...new Set(offers.map((app) => app.category))];
      fill(picker, categories.length > 1 && segments(t('web-kind'), [['', t('filter-all')], ...categories.map((id) => [id, nameOfCategory(id)])], () => category, (id) => {
        category = id;
        view.update();
      }));
      fill(catalog, offers.length ? offers.filter((app) => !category || app.category === category).map((app) => h('article', { class: 'catalog-item' },
        h('div', null, h('div', { class: 'between' }, h('strong', null, app.name), h('span', { class: 'detail' }, nameOfCategory(app.category))), h('p', { class: 'about' }, words(app.about))),
        h('div', { class: 'between catalog-foot' }, h('span', { class: 'mono detail' }, t('app-size', { memory: mebibytes(app.memory_mib), disk: app.disk_gib })), session.canOperate && button(t('app-install'), () => install(app), { symbol: 'download' }))))
        : h('p', { class: 'empty' }, data.apps === undefined ? t('loading') : t('nothing-found')));
    },
  };
  return view;
}

export default { build, topics: ['apps', 'installed', 'pools'] };
