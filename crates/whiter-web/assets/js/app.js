// The frame around all pages: a bar at the top with the pages, what needs attention, and what runs in the cluster.

import { session, uploads } from './api.js';
import { button, closeMenu, dot, fill, h, icon, iconButton, menu, options, sync } from './dom.js';
import { bytes, noticeText, time } from './format.js';
import { language, setLanguage, t } from './i18n.js';
import { applyLook, look } from './prefs.js';
import { begin, changed, data, end, link, load, scope, subscribe } from './store.js';
import { resume } from './sso.js';
import { approvalOf, pendingApprovals } from './waiting.js';
import { announce, explain, feedback, hush, open } from './work.js';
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
/** On a phone, what does not fit at the bottom is in the menu. */
const BOTTOM = ['overview', 'topology', 'apps', 'backup'];
/** Pages on which the field at the top finds something. */
const SEARCHED = ['overview', 'topology'];
const IDLE_LIMIT = 15 * 60 * 1000;

let shell = null;

export function brand(size = '') {
  const picture = (name, about, width, height) => h('img', { class: `brand-${name}`, src: new URL(`../img/${name}.webp`, import.meta.url).href, alt: about, width, height });
  return h('span', { class: `brand ${size}` }, picture('emblem', ''), h('span', { class: 'brand-stack' }, picture('wordmark', 'WhiteR VE'), h('span', { class: 'brand-sub' }, 'Virtual Environment')));
}

/** Entries of a menu for the theme and the language. */
const lookEntries = () => [
  ...['dark', 'light', 'system'].map((theme) => ({ label: t(`theme-${theme}`), checked: look.theme === theme, run: () => { applyLook({ theme }); render(); } })),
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
    shell.main.replaceChildren(panel.element);
    shell.element.dataset.view = id;
    load(...(VIEWS[id].topics ?? []));
  }
  panel.shown?.(rest, details);
  panel.update();
  showFrame();
  // An entry that has been left before remembers how far it was scrolled.
  scrollTo(0, history.state?.y ?? 0);
  if (!isFirst && !panel.element.contains(document.activeElement) && document.activeElement !== shell.search) panel.element.querySelector('h1')?.focus({ preventScroll: true });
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

function showApproval() {
  const all = pendingApprovals();
  const [ticket] = all;
  // The overview has all of them in its list.
  shell.urgent.hidden = !ticket || shell.view === 'overview';
  if (shell.urgent.hidden) {
    // Buttons that nobody sees must not stay, because they are about a request of the past.
    sync(shell.urgent);
    return;
  }
  const { title, detail, actions } = approvalOf(ticket);
  const more = all.length > 1 ? ` ${t('web-approvals-more', { count: all.length - 1 })}` : '';
  sync(shell.urgent, h('div', { class: 'urgent-body', key: ticket.id },
    icon('shield-alert'),
    h('div', { class: 'urgent-text' }, h('strong', null, title), h('span', null, detail + more)),
    actions.length > 0 && h('div', { class: 'actions' }, actions)));
}

function showList(title, rows, empty) {
  open(title, (close) => h('div', { class: 'form-stack' },
    h('div', { class: 'line-list scroll', tabindex: '0' }, rows.length ? rows : h('p', { class: 'empty' }, empty)),
    h('div', { class: 'sheet-actions' }, h('button', { type: 'button', class: 'btn', autofocus: true, onclick: close }, t('close')))));
}

const lineOf = (tone, title, about) => h('div', { class: 'line-row' }, dot(tone), h('div', { class: 'line-main' }, h('div', { class: 'line-title' }, title), h('div', { class: 'detail' }, about.filter(Boolean).join(', '))));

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

function showFrame() {
  const projects = [...new Set([...(data.quotas ?? []).map((quota) => quota.project_id), ...(data.workloads ?? []).map((one) => one.project_id)])].sort();
  const seen = projects.join();
  if (shell.projectsSeen !== seen) {
    shell.projectsSeen = seen;
    if (scope.project && !projects.includes(scope.project)) scope.project = '';
    for (const select of shell.projects) {
      fill(select, options([['', t('all-projects')], ...projects.map((id) => [id, id])], scope.project));
      // With one project there is nothing to choose.
      select.hidden = projects.length < 2;
    }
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
  shell.bell.querySelector('.count').textContent = unread || '';
  shell.bell.setAttribute('aria-label', unread ? `${t('web-notices')}: ${unread}` : t('web-notices'));

  const active = (data.tasks ?? []).filter((task) => task.state === 'running');
  const running = active.length ? `${active[0].target}: ${taskProgress(active[0])}${active.length > 1 ? `, +${active.length - 1}` : ''}` : '';
  shell.tasks.classList.toggle('busy', active.length > 0);
  shell.tasks.title = running || t('tasks-none');
  sync(shell.tasks, icon('list-checks'), h('span', { class: 'tasks-text' }, running), h('span', { class: 'sr-only' }, t('live-tasks')));

  if (shell.search.value !== scope.search) shell.search.value = scope.search;
  shell.lost.hidden = link.state !== 'disconnected';
  document.title = [page ? t(`web-tab-${page}`) : shell.main.querySelector('h1')?.textContent, 'WhiteR VE'].filter(Boolean).join(' - ');
  showApproval();
}

function buildShell() {
  shell = { panels: {}, view: null, place: '', projects: [], items: [] };
  const { user } = session.current;
  const role = t({ admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' }[user.role]);

  const project = h('select', { class: 'select', 'aria-label': t('project'), hidden: true, onchange: () => {
    scope.project = project.value;
    changed();
  } });
  shell.projects.push(project);
  const item = (id) => {
    const one = h('a', { class: 'nav-item', href: address(id), 'data-page': id }, icon(PAGES[id]), h('span', null, t(`web-tab-${id}`)));
    shell.items.push(one);
    return one;
  };
  const leave = { label: t('log-out'), symbol: 'log-out', run: () => session.end('') };
  const more = menu(t('web-menu'), () => [
    { label: t('web-tab-storage'), symbol: PAGES.storage, run: () => go(['storage']) },
    { label: t('web-tab-network'), symbol: PAGES.network, run: () => go(['network']) },
    { label: t('web-tab-settings'), symbol: PAGES.settings, run: () => go(['settings']) },
    { label: t('live-tasks'), symbol: 'list-checks', run: showTasks },
  ], { kind: 'nav-item', content: [icon('menu'), h('span', null, t('web-menu'))] });
  more.dataset.page = 'menu';
  shell.items.push(more);

  // It looks for workloads. On a page without them, it leads to the one that lists them.
  shell.search = h('input', { type: 'search', class: 'field top-search only-wide', placeholder: t('web-search'), 'aria-label': t('web-search'), value: scope.search, oninput: () => {
    scope.search = shell.search.value;
    if (SEARCHED.includes(shell.view)) changed();
    else go(['overview']);
  } });
  shell.tasks = h('button', { type: 'button', class: 'btn btn-ghost tasks only-wide', onclick: showTasks });
  shell.bell = h('button', { type: 'button', class: 'btn btn-ghost btn-icon bell', title: t('web-notices'), onclick: showNotices }, icon('bell'), h('span', { class: 'count' }));
  shell.urgent = h('aside', { class: 'urgent', 'aria-label': t('approvals'), hidden: true });
  shell.lost = h('p', { class: 'lost', role: 'status', hidden: true }, dot('err'), t('web-connection-lost'));
  shell.main = h('main', { id: 'main', class: 'main' });
  const account = menu(t('web-account'), () => [...lookEntries(), '-', leave], { kind: 'account', content: [
    h('span', { class: 'avatar', 'aria-hidden': 'true' }, [...user.username][0] ?? ''),
    h('span', { class: 'account-name' }, h('strong', null, user.username), h('span', { class: 'detail' }, role)),
    icon('chevron-down'),
  ] });

  shell.element = h('div', { class: 'shell' },
    h('button', { type: 'button', class: 'btn skip', onclick: () => shell.main.querySelector('h1')?.focus() }, t('web-skip')),
    h('header', { class: 'top' },
      h('a', { class: 'top-home', href: address('overview'), 'aria-label': t('web-tab-overview') }, brand()),
      h('nav', { class: 'top-pages', 'aria-label': t('web-views') }, Object.keys(PAGES).map(item)),
      h('span', { class: 'grow' }), project, shell.search, shell.tasks, shell.bell,
      session.canOperate && h('span', { class: 'only-phone' }, iconButton('plus', t('web-new-workload'), () => go(['create']), { kind: 'btn btn-main' })),
      account),
    h('div', { class: 'page' }, shell.lost, shell.urgent, shell.main),
    h('nav', { class: 'bottom', 'aria-label': t('web-views') }, BOTTOM.map(item), more),
    feedback);
  return shell.element;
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
