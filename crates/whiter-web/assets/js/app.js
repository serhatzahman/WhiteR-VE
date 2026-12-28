// The frame around all pages: where one is, what needs attention, and what runs in the cluster.

import { session, uploads } from './api.js';
import { button, closeMenu, dot, fill, h, icon, iconButton, menu, options, sync } from './dom.js';
import { askedAction, bytes, minutesUntil, noticeText, percent, status, time } from './format.js';
import { language, setLanguage, t } from './i18n.js';
import { applyLook, look } from './prefs.js';
import { begin, data, end, inScope, link, load, nodes, scope, subscribe } from './store.js';
import { resume } from './sso.js';
import { announce, explain, feedback, hush, open, request } from './work.js';
import apps from './views/apps.js';
import backup from './views/backup.js';
import { closeAll } from './views/console.js';
import create from './views/create.js';
import login from './views/login.js';
import network from './views/network.js';
import overview from './views/overview.js';
import settings from './views/settings.js';
import storage from './views/storage.js';
import topology from './views/topology.js';
import workloadPage from './views/workload.js';

const VIEWS = { overview, topology, apps, storage, backup, network, settings, workload: workloadPage, create };
const PAGES = { overview: 'layout-dashboard', topology: 'workflow', apps: 'store', storage: 'hard-drive', backup: 'archive-restore', network: 'network', settings: 'settings' };
/** On a phone, what does not fit is in the menu. */
const BOTTOM = ['overview', 'apps', 'backup', 'network'];
const IDLE_LIMIT = 15 * 60 * 1000;
const MANY_WORKLOADS = 12;

let shell = null;
const filter = { search: '', closed: new Set() };

export function brand(size = '') {
  const picture = (name, about, width, height) => h('img', { class: `brand-${name}`, src: new URL(`../img/${name}.webp`, import.meta.url).href, alt: about, width, height });
  return h('span', { class: `brand ${size}` }, picture('emblem', ''), h('span', { class: 'brand-stack' }, picture('wordmark', 'WhiteR VE'), h('span', { class: 'brand-sub' }, 'Virtual Environment')));
}

/** Entries of a menu for the theme and the language. */
const lookEntries = () => [
  ...['dark', 'light'].map((theme) => ({ label: t(`theme-${theme}`), checked: look.theme === theme, run: () => { applyLook({ theme }); render(); } })),
  '-',
  ...[['tr', 'Türkçe'], ['en', 'English']].map(([id, label]) => ({ label, checked: language === id, run: () => { setLanguage(id); render(); } })),
];

export function lookMenu() {
  return menu(t('web-look'), lookEntries, { kind: 'btn btn-ghost', content: [h('span', null, `${t(`theme-${look.theme}`)}, ${language === 'tr' ? 'Türkçe' : 'English'}`), icon('chevron-down')] });
}

// Which page is shown

/** The address says which page it is: `#/workload/100/console`. */
export const address = (...path) => `#/${path.join('/')}`;

function placeInAddress() {
  const [id, ...rest] = location.hash.slice(2).split('/');
  return Object.hasOwn(VIEWS, id) ? [id, ...rest] : ['overview'];
}

let intent = null;

/** Goes to a page and gives it `details`, which are not part of its address. */
export function go(path, details = null) {
  intent = details;
  if (location.hash === address(...path)) show();
  else location.hash = address(...path);
}

function show() {
  const [id, ...rest] = placeInAddress();
  const isNew = shell.view !== id;
  const isFirst = shell.view === null;
  const details = intent;
  intent = null;
  shell.view = id;
  shell.place = [id, ...rest].join('/');
  closeMenu();
  shell.panels[id] ??= VIEWS[id].build();
  const panel = shell.panels[id];
  if (isNew) {
    shell.main.replaceChildren(shell.bells[0], panel.element);
    load(...(VIEWS[id].topics ?? []));
  }
  panel.shown?.(rest, details);
  panel.update();
  showFrame();
  // An entry that has been left before remembers how far it was scrolled.
  scrollTo(0, history.state?.y ?? 0);
  if (!isFirst && !panel.element.contains(document.activeElement)) panel.element.querySelector('h1')?.focus({ preventScroll: true });
}

let scrolling = null;
history.scrollRestoration = 'manual';
window.addEventListener('scroll', () => {
  scrolling ??= setTimeout(() => {
    scrolling = null;
    if (shell) history.replaceState({ y: scrollY }, '');
  }, 300);
}, { passive: true });
window.addEventListener('hashchange', () => {
  clearTimeout(scrolling);
  scrolling = null;
  if (shell) show();
});

// What needs attention

/** Targets contain ids, which tell nothing to people. */
function describeTarget(target) {
  const id = target.match(/^workload:([0-9a-f-]+)(?:\/(.*))?$/);
  const known = id && (data.workloads ?? []).find((one) => one.id === id[1]);
  if (!known) return target;
  return `${known.name} (${known.vmid})${id[2] ? `, ${id[2]}` : ''}`;
}

function showApproval() {
  const waiting = (data.approvals ?? []).filter((ticket) => ticket.status === 'pending' && minutesUntil(ticket.expires_utc) > 0);
  const [ticket] = waiting;
  shell.urgent.hidden = !ticket;
  if (!ticket) return;
  const isOwn = ticket.requested_by === session.current.user.username;
  const answer = (verb) => request(`${t(verb)}: ${askedAction(ticket.action)}`, 'POST', ['jit', 'requests', ticket.id, verb], undefined, { topics: ['approvals'] });
  const more = waiting.length > 1 ? ` ${t('web-approvals-more', { count: waiting.length - 1 })}` : '';
  // Its buttons are about this request only.
  sync(shell.urgent, h('div', { class: 'urgent-body', key: ticket.id },
    icon('shield-alert'),
    h('div', { class: 'urgent-text' },
      h('strong', null, t('web-approval', { who: ticket.requested_by, what: askedAction(ticket.action), target: describeTarget(ticket.target) })),
      h('span', null, t(isOwn ? 'web-approval-own' : 'web-approval-cost', { minutes: minutesUntil(ticket.expires_utc) }) + more)),
    session.isAdmin && h('div', { class: 'actions' }, button(t('deny'), () => answer('deny')), button(t('approve'), () => answer('approve'), { kind: 'btn btn-main' }))));
}

function showList(title, rows, empty) {
  open(title, (close) => h('div', { class: 'form-stack' },
    h('div', { class: 'line-list scroll', tabindex: '0' }, rows.length ? rows : h('p', { class: 'empty' }, empty)),
    h('div', { class: 'sheet-actions' }, h('button', { type: 'button', class: 'btn', autofocus: true, onclick: close }, t('close')))));
}

const lineOf = (tone, title, about) => h('div', { class: 'line-row' }, dot(tone), h('div', { class: 'line-main' }, h('div', { class: 'line-title' }, title), h('div', { class: 'detail' }, about.filter(Boolean).join(' · '))));

function showNotices() {
  shell.seenNotice = data.notices?.last ?? null;
  showFrame();
  const tones = { good: 'ok', info: 'muted', warning: 'warn', critical: 'err' };
  const rows = [...(data.notices?.notices ?? [])].reverse().slice(0, 100).map((notice) => {
    const [title, detail] = noticeText(notice);
    return lineOf(tones[notice.severity] ?? 'muted', title, [time(notice.time_utc), detail]);
  });
  showList(t('web-notices'), rows, t('alerts-none'));
}

const taskProgress = (task) => {
  if (task.state === 'failed') return task.error;
  if (task.state !== 'running') return t('job-done');
  return task.total_bytes ? `${bytes(task.done_bytes)} / ${bytes(task.total_bytes)}` : t('job-working');
};

function showTasks() {
  const tones = { running: 'warn', completed: 'ok', failed: 'err' };
  const rows = (data.tasks ?? []).map((task) => lineOf(tones[task.state] ?? 'muted', `${task.action}: ${task.target}`, [time(task.created_utc), task.node, taskProgress(task)]));
  showList(t('live-tasks'), rows, t('tasks-empty'));
}

// The frame

function showInventory() {
  const all = inScope().sort((a, b) => a.vmid - b.vmid);
  const isMany = all.length > MANY_WORKLOADS;
  shell.search.hidden = !isMany;
  const text = isMany ? filter.search.toLowerCase() : '';
  const found = all.filter((one) => !text || one.name.toLowerCase().includes(text) || String(one.vmid).includes(text));
  const known = nodes();
  const names = [...new Set([...known.map((node) => node.name), ...all.map((one) => one.node)])];
  sync(shell.inventory, names.map((name) => {
    const node = known.find((one) => one.name === name);
    const isClosed = filter.closed.has(name) && !text;
    const own = found.filter((one) => one.node === name);
    return h('li', { key: name },
      h('button', { type: 'button', class: 'tree-host', key: 'host', 'aria-expanded': String(!isClosed), onclick: () => {
        if (!filter.closed.delete(name)) filter.closed.add(name);
        showInventory();
      } }, icon(isClosed ? 'chevron-right' : 'chevron-down'), h('span', { class: 'tree-name' }, name), h('span', { class: 'tree-value' }, node?.online === false ? t('node-offline') : node ? percent(node.cpu_usage_pct) : '')),
      isClosed ? null : h('ul', null, own.map((one) => {
        const [tone, state] = status(one);
        const isHere = shell.place.split('/').slice(0, 2).join('/') === `workload/${one.vmid}`;
        return h('li', { key: one.vmid }, h('a', { class: 'tree-item', href: address('workload', one.vmid), 'aria-current': isHere ? 'page' : null, title: `${one.name}: ${state}` }, dot(tone), h('span', { class: 'tree-name' }, one.name), h('span', { class: 'sr-only' }, state), h('span', { class: 'tree-value' }, one.vmid)));
      })));
  }));
}

function showFrame() {
  const projects = [...new Set([...(data.quotas ?? []).map((quota) => quota.project_id), ...(data.workloads ?? []).map((one) => one.project_id)])].sort();
  const seen = projects.join();
  if (shell.projectsSeen !== seen) {
    shell.projectsSeen = seen;
    if (scope.project && !projects.includes(scope.project)) scope.project = '';
    for (const select of shell.projects) fill(select, options([['', t('all-projects')], ...projects.map((id) => [id, id])], scope.project));
  }
  for (const select of shell.projects) if (select.value !== scope.project) select.value = scope.project;

  const page = shell.view === 'workload' || shell.view === 'create' ? null : shell.view;
  for (const item of shell.items) {
    const isHere = item.dataset.page === page || (item.dataset.page === 'menu' && page && !BOTTOM.includes(page));
    if (isHere) item.setAttribute('aria-current', 'page');
    else item.removeAttribute('aria-current');
  }

  const latest = data.notices?.last ?? 0;
  shell.seenNotice ??= latest || null;
  const unread = (data.notices?.notices ?? []).filter((notice) => notice.id > (shell.seenNotice ?? 0)).length;
  for (const bell of shell.bells) {
    bell.querySelector('.count').textContent = unread || '';
    bell.setAttribute('aria-label', unread ? `${t('web-notices')}: ${unread}` : t('web-notices'));
  }

  const active = (data.tasks ?? []).filter((task) => task.state === 'running');
  shell.tasks.classList.toggle('busy', active.length > 0);
  sync(shell.tasks, icon('list-checks'), h('span', { class: 'tree-name' }, active.length ? `${active[0].target}: ${taskProgress(active[0])}` : t('tasks-none')), active.length > 1 && h('span', { class: 'tree-value' }, `+${active.length - 1}`));

  const isLost = link.state === 'disconnected';
  shell.lost.hidden = !isLost;
  const title = shell.main.querySelector('h1')?.textContent;
  document.title = [title, 'WhiteR VE'].filter(Boolean).join(' - ');
  showInventory();
  showApproval();
}

function buildShell() {
  shell = { panels: {}, view: null, place: '', projects: [], bells: [], items: [] };
  const { user } = session.current;
  const role = t({ admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' }[user.role]);

  const project = () => {
    const select = h('select', { class: 'select', 'aria-label': t('project'), onchange: () => {
      scope.project = select.value;
      showFrame();
      shell.panels[shell.view].update();
    } });
    shell.projects.push(select);
    return select;
  };
  const bell = (kind) => {
    const one = h('button', { type: 'button', class: `${kind} btn-icon bell`, title: t('web-notices'), onclick: showNotices }, icon('bell'), h('span', { class: 'count' }));
    shell.bells.push(one);
    return one;
  };
  const item = (id) => {
    const one = h('a', { class: 'nav-item', href: address(id), 'data-page': id }, icon(PAGES[id]), h('span', null, t(`web-tab-${id}`)));
    shell.items.push(one);
    return one;
  };
  const leave = { label: t('log-out'), symbol: 'log-out', run: () => session.end('') };
  const more = menu(t('web-menu'), () => [
    { label: t('web-tab-topology'), symbol: PAGES.topology, run: () => go(['topology']) },
    { label: t('web-tab-storage'), symbol: PAGES.storage, run: () => go(['storage']) },
    { label: t('web-tab-settings'), symbol: PAGES.settings, run: () => go(['settings']) },
    { label: t('live-tasks'), symbol: 'list-checks', run: showTasks },
    '-', ...lookEntries(), '-', leave,
  ], { kind: 'nav-item', content: [icon('menu'), h('span', null, t('web-menu'))] });
  more.dataset.page = 'menu';
  shell.items.push(more);
  const creation = (kind) => session.canOperate && iconButton('plus', t('web-new-workload'), () => go(['create']), { kind });

  shell.search = h('input', { type: 'search', class: 'field', placeholder: t('web-search'), 'aria-label': t('web-search'), value: filter.search, oninput: () => {
    filter.search = shell.search.value;
    showInventory();
  } });
  shell.inventory = h('ul', { class: 'tree' });
  shell.tasks = h('button', { type: 'button', class: 'tree-item tasks', onclick: showTasks });
  shell.urgent = h('aside', { class: 'urgent', 'aria-label': t('approvals'), hidden: true });
  shell.lost = h('p', { class: 'lost', role: 'status', hidden: true }, dot('err'), t('web-connection-lost'));
  shell.main = h('main', { id: 'main', class: 'main' });
  // It is moved to the head of each page that is shown.
  bell('btn');

  return h('div', { class: 'shell' },
    h('button', { type: 'button', class: 'btn skip', onclick: () => shell.main.querySelector('h1')?.focus() }, t('web-skip')),
    h('header', { class: 'phone-bar' }, h('a', { class: 'phone-home', href: address('overview'), 'aria-label': t('web-tab-overview') }, brand('small')), project(), bell('btn btn-ghost'), creation('btn btn-main')),
    h('div', { class: 'side' },
      h('div', { class: 'side-head' }, h('a', { href: address('overview'), 'aria-label': t('web-tab-overview') }, brand())),
      project(),
      h('nav', { class: 'nav', 'aria-label': t('web-views') }, Object.keys(PAGES).map(item)),
      h('section', { class: 'inventory', 'aria-label': t('workloads') },
        h('div', { class: 'inventory-head' }, h('h2', null, t('workloads')), creation('btn btn-ghost')),
        shell.search, shell.inventory),
      h('div', { class: 'side-foot' }, shell.tasks,
        menu(t('web-account'), () => [...lookEntries(), '-', leave], { kind: 'account', content: [h('span', { class: 'account-name' }, h('strong', null, user.username), h('span', { class: 'detail' }, role)), icon('chevron-up')] }))),
    h('div', { class: 'page' }, shell.lost, shell.urgent, shell.main),
    h('nav', { class: 'bottom', 'aria-label': t('web-views') }, BOTTOM.map(item), more),
    feedback);
}

/** Builds everything again, for example in another language. */
export function render(reason) {
  closeMenu();
  document.querySelectorAll('dialog').forEach((dialog) => dialog.close());
  hush();
  if (!session.current || session.current.user.must_change_password) {
    shell = null;
    document.title = 'WhiteR VE';
    document.body.replaceChildren(login(reason));
    [...document.querySelectorAll('input')].find((input) => !input.value)?.focus();
    return;
  }
  document.body.replaceChildren(buildShell());
  show();
}

/** After a login. */
export function enter() {
  begin();
  if (session.isAdmin) load('energy');
  render();
}

session.onend = (reason) => {
  closeAll();
  end();
  render(reason);
};

subscribe(() => {
  if (!shell) return;
  shell.panels[shell.view]?.update();
  showFrame();
});

let lastActive = Date.now();
for (const kind of ['pointerdown', 'keydown', 'wheel', 'touchstart']) {
  window.addEventListener(kind, () => { lastActive = Date.now(); }, { passive: true, capture: true });
}
setInterval(() => {
  if (!session.current) return;
  if (uploads.count) lastActive = Date.now();
  if (Date.now() > session.current.until) session.end('login-lost');
  else if (Date.now() - lastActive > IDLE_LIMIT) session.end('web-idle');
}, 5000);

applyLook();
setLanguage(language);
const pending = resume();
if (session.restore()) enter();
else render(pending ? 'sso-busy' : '');
pending?.then((answer) => {
  if (answer?.access_token) {
    session.open(answer);
    enter();
  } else if (session.current) {
    announce(t('sso-connected'));
    load('ssoLinks');
  }
}, (error) => {
  if (session.current) announce(explain(error), { tone: 'err' });
  else render(explain(error));
});
