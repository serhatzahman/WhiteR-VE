// The frame around all views: who is signed in, what needs attention, and which view is shown.

import { session } from './api.js';
import { button, dot, fill, h, icon, options } from './dom.js';
import { askedAction, bytes, minutesUntil, noticeText, number, time } from './format.js';
import { language, setLanguage, t } from './i18n.js';
import { applyLook, look } from './prefs.js';
import { begin, data, end, link, load, nodes, scope, subscribe } from './store.js';
import { feedback, hush, open, request } from './work.js';
import apps from './views/apps.js';
import backup from './views/backup.js';
import * as consoles from './views/console.js';
import login from './views/login.js';
import network from './views/network.js';
import settings from './views/settings.js';
import topology from './views/topology.js';
import workloads from './views/workloads.js';

const VIEWS = { workloads, console: consoles.default, topology, apps, backup, network, settings };
const TABS = Object.keys(VIEWS);
const IDLE_LIMIT = 15 * 60 * 1000;

let shell = null;

export function brand(size = '') {
  const picture = (name, about) => h('img', { class: `brand-${name}`, src: new URL(`../img/${name}.webp`, import.meta.url).href, alt: about });
  return h('span', { class: `brand-lockup ${size}` }, picture('emblem', ''), h('span', { class: 'brand-stack' }, picture('wordmark', 'WhiteR VE'), h('span', { class: 'brand-sub' }, 'Virtual Environment')));
}

export function lookButtons() {
  const theme = look.theme === 'dark' ? 'light' : 'dark';
  const other = language === 'tr' ? 'en' : 'tr';
  return h('div', { class: 'scope-toggles' },
    button(h('span', null, t(`theme-${theme}`)), () => {
      applyLook({ theme });
      render();
    }, { kind: 'btn btn-sm theme', symbol: theme === 'dark' ? 'moon' : 'sun', title: `${t('theme')}: ${t(`theme-${theme}`)}` }),
    button(other.toUpperCase(), () => {
      setLanguage(other);
      render();
    }, { title: t('language') }));
}

const viewInAddress = () => (TABS.includes(location.hash.slice(2)) ? location.hash.slice(2) : 'workloads');

/** Shows one of the views, which gets `details`. */
export function show(id, details) {
  const isNew = shell.view !== id;
  shell.view = id;
  if (viewInAddress() !== id) history.replaceState(null, '', `#/${id}`);
  for (const [name, tab] of Object.entries(shell.tabs)) {
    tab.setAttribute('aria-selected', String(name === id));
    tab.tabIndex = name === id ? 0 : -1;
  }
  // On a phone not all tabs fit.
  const [tab, tabs] = [shell.tabs[id], shell.tabs[id].parentElement];
  tabs.scrollLeft = tab.offsetLeft - tabs.offsetLeft - (tabs.clientWidth - tab.offsetWidth) / 2;
  shell.panels[id] ??= addPanel(id);
  for (const [name, panel] of Object.entries(shell.panels)) panel.element.hidden = name !== id;
  if (isNew) {
    load(...(VIEWS[id].topics ?? []));
    hush();
  }
  shell.panels[id].shown?.(details);
  shell.panels[id].update();
}

function addPanel(id) {
  const panel = VIEWS[id].build();
  panel.element.id = `panel-${id}`;
  panel.element.setAttribute('role', 'tabpanel');
  panel.element.setAttribute('aria-labelledby', `tab-${id}`);
  shell.work.insertBefore(panel.element, shell.footer);
  return panel;
}

function buildTabs() {
  const move = (event, at) => {
    const target = { ArrowRight: at + 1, ArrowLeft: at - 1 + TABS.length, Home: 0, End: TABS.length - 1 }[event.key];
    if (target === undefined) return;
    event.preventDefault();
    const id = TABS[target % TABS.length];
    show(id);
    shell.tabs[id].focus();
  };
  return Object.fromEntries(TABS.map((id, at) => [id, h('button', {
    type: 'button',
    class: 'view-tab',
    role: 'tab',
    id: `tab-${id}`,
    'aria-controls': `panel-${id}`,
    onclick: () => show(id),
    onkeydown: (event) => move(event, at),
  }, t(`web-tab-${id}`))]));
}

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
  // Rebuilding it for every measurement would take the focus away from its buttons.
  const seen = JSON.stringify([ticket?.id, waiting.length, ticket && minutesUntil(ticket.expires_utc), (data.workloads ?? []).length]);
  if (!ticket || shell.urgentSeen === seen) return;
  shell.urgentSeen = seen;
  const isOwn = ticket.requested_by === session.current.user.username;
  const answer = (verb) => request(`${t(verb)}: ${askedAction(ticket.action)}`, 'POST', ['jit', 'requests', ticket.id, verb], undefined, { topics: ['approvals'] });
  const more = waiting.length > 1 ? ` ${t('web-approvals-more', { count: waiting.length - 1 })}` : '';
  fill(shell.urgent,
    h('div', { class: 'urgent-copy' },
      h('div', { class: 'urgent-headline' }, dot('warn'), h('span', null, t('web-approval', { who: ticket.requested_by, what: askedAction(ticket.action), target: describeTarget(ticket.target) }))),
      h('div', { class: 'urgent-cost' }, t(isOwn ? 'web-approval-own' : 'web-approval-cost', { minutes: minutesUntil(ticket.expires_utc) }) + more)),
    session.isAdmin ? h('div', { class: 'urgent-actions' }, button(t('approve'), () => answer('approve'), { kind: 'btn-main small' }), button(t('deny'), () => answer('deny'), { kind: 'btn btn-danger btn-sm' })) : null);
}

function showNotices() {
  const all = [...(data.notices?.notices ?? [])].reverse();
  const tones = { good: 'ok', info: 'muted', warning: 'warn', critical: 'err' };
  open(t('web-notices'), (close) => h('div', { class: 'form-stack' },
    h('div', { class: 'line-list scroll' }, all.length ? all.slice(0, 100).map((notice) => {
      const [title, detail] = noticeText(notice);
      return h('div', { class: 'line-row' }, h('div', { class: 'line-main' }, h('span', { class: 'with-dot' }, dot(tones[notice.severity] ?? 'muted'), title), h('div', { class: 'detail' }, [time(notice.time_utc), detail].filter(Boolean).join(' · '))));
    }) : h('p', { class: 'empty' }, t('alerts-none'))),
    h('div', { class: 'sheet-actions' }, button(t('close'), close, { kind: 'btn' }))));
}

const taskProgress = (task) => {
  if (task.state === 'failed') return task.error;
  if (task.state !== 'running') return t('job-done');
  return task.total_bytes ? `${bytes(task.done_bytes)} / ${bytes(task.total_bytes)}` : t('job-working');
};

function showTasks() {
  const tones = { running: 'warn', completed: 'ok', failed: 'err' };
  open(t('live-tasks'), (close) => h('div', { class: 'form-stack' },
    h('div', { class: 'line-list scroll' }, data.tasks?.length ? data.tasks.map((task) => h('div', { class: 'line-row' }, h('div', { class: 'line-main' }, h('span', { class: 'with-dot' }, dot(tones[task.state] ?? 'muted'), `${task.action} · ${task.target}`), h('div', { class: 'detail' }, [time(task.created_utc), task.node, taskProgress(task)].filter(Boolean).join(' · '))))) : h('p', { class: 'empty' }, t('tasks-empty'))),
    h('div', { class: 'sheet-actions' }, button(t('close'), close, { kind: 'btn' }))));
}

function showFrame() {
  const known = nodes();
  const isHealthy = link.state === 'connected' && known.every((node) => node.online !== false);
  fill(shell.cluster,
    h('span', { class: 'cluster-name' }, dot(link.state === 'connected' ? (isHealthy ? 'ok' : 'warn') : 'err'), data.cluster?.name ?? data.health?.cluster ?? location.hostname),
    h('span', { class: 'cluster-sub' }, link.state === 'connected' ? t('nodes-count', { count: known.length || 1 }) : t(link.state === 'connecting' ? 'console-connecting' : 'state-disconnected')));
  document.title = `${data.cluster?.name ?? 'WhiteR'} - WhiteR VE`;

  const projects = [...new Set([...(data.quotas ?? []).map((quota) => quota.project_id), ...(data.workloads ?? []).map((one) => one.project_id)])].sort();
  const seen = projects.join();
  if (shell.projectsSeen !== seen) {
    shell.projectsSeen = seen;
    if (scope.project && !projects.includes(scope.project)) scope.project = '';
    fill(shell.project, options([['', t('all-projects')], ...projects.map((id) => [id, id])], scope.project));
  }

  const latest = data.notices?.last ?? 0;
  shell.seenNotice ??= latest || null;
  const unread = (data.notices?.notices ?? []).filter((notice) => notice.id > (shell.seenNotice ?? 0)).length;
  shell.bellCount.textContent = unread ? String(unread) : '';
  shell.bellCount.hidden = !unread;

  const watts = data.energy?.watts ?? null;
  fill(shell.meta, h('span', { class: 'meta-item' }, dot(location.protocol === 'https:' ? 'ok' : 'warn'), location.host), watts === null ? null : h('span', { class: 'meta-item' }, `${number(watts)} W`));

  const active = (data.tasks ?? []).filter((task) => task.state === 'running');
  const [task] = active;
  fill(shell.tasks, h('strong', null, `${t('live-tasks')}:`), h('button', { type: 'button', class: 'link mono', onclick: showTasks },
    task ? `${task.action} · ${task.target} · ${taskProgress(task)}${active.length > 1 ? ` (+${active.length - 1})` : ''}` : t('tasks-none')));
  showApproval();
}

function buildShell() {
  shell = { panels: {}, view: null };
  shell.tabs = buildTabs();
  shell.cluster = h('span', { class: 'cluster-heading' });
  shell.project = h('select', { class: 'scope-select', onchange: () => {
    scope.project = shell.project.value;
    shell.panels[shell.view].update();
  } });
  shell.bellCount = h('span', { class: 'count', hidden: true });
  const bell = h('button', { type: 'button', class: 'btn btn-sm', title: t('web-notices'), 'aria-label': t('web-notices'), onclick: () => {
    shell.seenNotice = data.notices?.last ?? null;
    showFrame();
    showNotices();
  } }, icon('bell'), shell.bellCount);
  shell.meta = h('div', { class: 'tools-meta mono' });
  shell.urgent = h('aside', { class: 'urgent-bar', 'aria-label': t('approvals'), hidden: true });
  shell.tasks = h('div', { class: 'footer-part' });
  const { user } = session.current;
  const role = { admin: 'role-admin', operator: 'role-operator', read_only: 'role-read-only' }[user.role];
  shell.footer = h('footer', { class: 'task-footer' }, shell.tasks,
    h('div', { class: 'footer-part' }, h('span', { class: 'mono' }, `${user.username} · ${t(role)}`), button(t('log-out'), () => session.end(''), { kind: 'btn btn-ghost btn-sm', symbol: 'log-out' })));
  shell.work = h('div', { class: 'work' }, shell.urgent, feedback, shell.footer);
  return h('main', { class: 'shell' },
    h('h1', { class: 'title' }, brand(), h('span', { class: 'cluster-divider', 'aria-hidden': 'true' }), shell.cluster),
    h('div', { class: 'scope' },
      h('label', { class: 'scope-field' }, h('span', { class: 'scope-label-text' }, t('project')), shell.project),
      lookButtons(), bell,
      session.canOperate && h('button', { type: 'button', class: 'btn-main', title: t('web-new-workload'), 'aria-label': t('web-new-workload'), onclick: () => show('workloads', { create: true }) }, icon('plus'), h('span', null, t('web-new-workload')))),
    h('div', { class: 'tools' }, h('div', { class: 'view-tabs', role: 'tablist', 'aria-label': t('web-views') }, TABS.map((id) => shell.tabs[id])), shell.meta),
    shell.work);
}

/** Builds everything again, for example in another language. */
export function render(reason) {
  const before = shell?.view;
  document.querySelectorAll('dialog').forEach((dialog) => dialog.close());
  hush();
  if (!session.current || session.current.user.must_change_password) {
    shell = null;
    document.title = 'WhiteR VE';
    document.body.replaceChildren(login(reason));
    document.querySelector('input:placeholder-shown, input')?.focus();
    return;
  }
  document.body.replaceChildren(buildShell());
  showFrame();
  show(before ?? viewInAddress());
}

/** After a login. */
export function enter() {
  begin();
  if (session.isAdmin) load('energy');
  render();
}

session.onend = (reason) => {
  consoles.closeAll();
  end();
  render(reason);
};

subscribe(() => {
  if (!shell) return;
  showFrame();
  shell.panels[shell.view]?.update();
});

window.addEventListener('hashchange', () => shell && shell.view !== viewInAddress() && show(viewInAddress()));

let lastActive = Date.now();
for (const kind of ['pointerdown', 'keydown', 'wheel', 'touchstart']) {
  window.addEventListener(kind, () => { lastActive = Date.now(); }, { passive: true, capture: true });
}
setInterval(() => {
  if (!session.current) return;
  if (Date.now() > session.current.until) session.end('login-lost');
  else if (Date.now() - lastActive > IDLE_LIMIT) session.end('web-idle');
}, 5000);

applyLook();
setLanguage(language);
if (session.restore()) enter();
else render();
