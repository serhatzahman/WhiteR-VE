// Applications that can be installed with a few answers, and those that are.

import { address } from '../app.js';
import { call, session } from '../api.js';
import { button, fill, h, heading, list, options, rowOf, square, state, sync } from '../dom.js';
import { mebibytes, status, time } from '../format.js';
import { has, t, words } from '../i18n.js';
import { each } from '../many.js';
import { data, errors, inScope, need, nodes, scope, workload } from '../store.js';
import { ask, operate } from '../work.js';
import { checkUpdate, update } from '../workload.js';
import { counted } from './tabbed.js';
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

const updateOf = (vmid) => (data.appUpdates ?? []).find((known) => known.vmid === vmid);

/** The registry says nothing to most people. */
const shortImage = (image) => image.replace(/^docker\.io\/(library\/)?/, '');

function aboutUpdate(vmid) {
  const known = updateOf(vmid);
  if (!known) return null;
  const images = [...new Set(known.images.map(({ image }) => shortImage(image)))].join(', ');
  return [
    images && h('div', { class: 'detail newer' }, t('app-newer', { images })),
    known.problem ? h('div', { class: 'detail' }, t('app-check-failed', { problem: known.problem })) : !images && h('div', { class: 'detail' }, t('app-checked', { time: time(known.checked_utc) })),
  ];
}

const updateButton = (one, name) => session.canOperate && button(t('app-update'), () => update(one, name), { kind: updateOf(one.vmid)?.images.length ? 'btn btn-main' : 'btn', disabled: one.status !== 'running' });
const runningStacks = () => inScope().filter((one) => one.stack && one.status === 'running');

function build() {
  const name = h('h1', { tabindex: '-1' }, t('web-tab-apps'));
  const about = h('p', { class: 'page-about' }, t('web-app-store-hint'));
  const actions = h('div', { class: 'actions' });
  const installed = h('section', { class: 'part' });
  const catalog = h('ul', { class: 'catalog' });
  const picker = h('select', { class: 'select', 'aria-label': t('web-kind'), onchange: () => {
    category = picker.value;
    view.update();
  } });
  const offered = h('h2');
  const check = () => each(t('app-check'), runningStacks(), checkUpdate, ['appUpdates']);
  const element = h('div', { class: 'view' }, h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, name, about), actions),
    h('div', { class: 'parts' }, installed, h('section', { class: 'part' }, h('div', { class: 'section-head' }, offered, h('div', { class: 'actions' }, picker)), catalog)));
  let seen = '';
  const view = {
    element,
    update() {
      need('appUpdates');
      const offers = data.apps ?? [];
      const own = (data.installed ?? []).filter((app) => !scope.project || app.project_id === scope.project);
      const now = JSON.stringify([category, scope.project, offers.length, own, inScope().filter((one) => one.stack).map((one) => [one.vmid, one.name, one.status]), data.appUpdates, data.apps === undefined, data.installed === undefined, errors.apps?.message]);
      if (now === seen) return;
      seen = now;
      const others = inScope().filter((one) => updateOf(one.vmid)?.images.length && !own.some((app) => app.vmid === one.vmid));
      const updates = [...own, ...others].filter((one) => updateOf(one.vmid)?.images.length).length;
      name.textContent = data.installed === undefined ? t('web-tab-apps') : !own.length ? t('web-apps-none') : updates ? t('web-apps-verdict-updates', { count: own.length, updates }) : t('web-apps-verdict', { count: own.length });
      sync(actions, session.canOperate && runningStacks().length > 0 && button(t('app-check'), check, { symbol: 'refresh-cw' }));
      const rows = own.map((app) => {
        const one = workload(app.vmid);
        const offer = offers.find((known) => known.id === app.app);
        const condition = one ? status(one) : ['muted', t('status-unknown')];
        const links = app.links.map((link) => {
          const { isPage, text: place } = addressOf(app, link);
          const label = link.name ? `${words(link.name)}: ` : '';
          return h('div', { class: 'detail' }, label, isPage ? h('a', { href: place, target: '_blank', rel: 'noopener noreferrer' }, place) : place);
        });
        return rowOf('layers', [one ? h('a', { href: address('workload', app.vmid) }, one.name) : h('span', null, offer?.name ?? app.app), state(condition)], [...links, aboutUpdate(app.vmid)].flat(),
          one && updateButton(one, offer?.name));
      });
      fill(installed, heading(counted(t('apps-installed'), own.length > 0 && t('web-apps-count', { count: own.length }))), list(rows, data.installed === undefined ? t('loading') : t('web-apps-none')), others.length > 0 && [
        h('h3', null, t('app-other-stacks')),
        list(others.map((one) => rowOf('layers', [h('a', { href: address('workload', one.vmid) }, one.name), state(status(one))], aboutUpdate(one.vmid), updateButton(one)))),
      ]);
      const categories = [...new Set(offers.map((app) => app.category))];
      picker.hidden = categories.length < 2;
      fill(picker, options([['', t('filter-all')], ...categories.map((id) => [id, nameOfCategory(id)])], category));
      const shown = offers.filter((app) => !category || app.category === category);
      fill(offered, counted(t('web-app-store'), shown.length > 0 && t('web-apps-count', { count: shown.length })));
      fill(catalog, shown.length ? shown.map((app) => h('li', null,
        h('div', { class: 'catalog-head' }, square('boxes'), h('div', { class: 'line-main' }, h('h3', null, app.name), h('span', { class: 'detail' }, nameOfCategory(app.category)))),
        h('p', null, words(app.about)),
        h('div', { class: 'catalog-foot' }, h('span', null, `${t('memory')} ${mebibytes(app.memory_mib)}, ${t('web-disk')} ${app.disk_gib} GB`), session.canOperate && h('button', { type: 'button', class: 'btn', 'aria-label': `${t('app-install')}: ${app.name}`, onclick: () => install(app) }, t('app-install')))))
        : h('li', { class: 'empty' }, data.apps === undefined ? t('loading') : t('nothing-found')));
    },
  };
  return view;
}

export default { build, topics: ['apps', 'installed', 'appUpdates', 'pools', 'shares'] };
