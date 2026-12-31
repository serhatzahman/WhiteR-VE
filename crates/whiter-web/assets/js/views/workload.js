// One workload: what it uses, its console, its snapshots, its backups, and who did what to it.

import { address, go } from '../app.js';
import { call, get, guardOf, session } from '../api.js';
import { amount, button, dot, facts, h, list, menu, pageHead, row, segments, showTabs, state, sync, values } from '../dom.js';
import { KINDS, mebibytes, mib, percent, status, time } from '../format.js';
import { chart } from '../chart.js';
import { t } from '../i18n.js';
import { editLabels, tagsOf } from '../many.js';
import { data, liveOf, need, usage, workload } from '../store.js';
import { askGuarded } from '../work.js';
import { addressesOf, canStart, clone, cpuShare, describeCpu, devicesOf, disksOf, foldersOf, furtherActions, isRunning, isTemplate, memoryShare, networkTone, snapshot, start, stop } from '../workload.js';
import { restore } from './backup.js';
import { buildConsole } from './console.js';
import firewall from './firewall.js';

const TABS = { summary: 'web-tab-summary', console: 'console', snapshots: 'detail-snapshots', backups: 'detail-backups', firewall: 'firewall', audit: 'detail-audit' };

let shown = null;
let tab = 'summary';
let range = 'live';
let past = {};
/** What is only loaded for the shown workload. */
let details = null;
let view = null;

const current = () => workload(shown);

async function loadDetails(isAgain) {
  const one = current();
  if (!one) return;
  const { vmid } = one;
  const quiet = (promise, fallback) => promise.catch(() => fallback);
  details = details?.vmid === vmid ? details : { vmid, policy: null, snapshots: null, backups: null, audit: null, addresses: [] };
  const mine = details;
  const path = ['workloads', vmid];
  const parts = [
    quiet(get([...path, 'policy']), null).then((policy) => { mine.policy = policy; }),
    quiet(get([...path, 'snapshots']), { snapshots: [] }).then((snapshots) => { mine.snapshots = snapshots; }),
    quiet(get(['audit'], { limit: 1000 }), { records: [] }).then((page) => { mine.audit = page.records.filter((record) => record.target.includes(one.id)); }),
  ];
  if (one.vm && one.status === 'running') {
    parts.push(quiet(get([...path, 'guest', 'interfaces']), []).then((cards) => { mine.addresses = cards.flatMap((card) => card.addresses); }));
  }
  if (!mine.backups || isAgain) {
    parts.push(quiet(get(['backup', 'repositories']), []).then(async (repositories) => {
      const all = await Promise.all(repositories.filter((known) => known.available !== false).map(async ({ name }) => {
        const stored = await quiet(get(['backup', 'repositories', name, 'backups']), []);
        return stored.filter((found) => found.workload_id === one.id).flatMap((backup) => backup.points.map((point) => ({ point, backup, repository: name })));
      }));
      mine.backups = all.flat().sort((a, b) => b.point.taken_utc.localeCompare(a.point.taken_utc));
    }));
  }
  await Promise.all(parts.map((part) => part.then(() => mine === details && view.update())));
}

const reload = () => loadDetails(true);

const RANGES = { '1h': 'hour', '1d': 'day' };

async function loadPast() {
  if (!RANGES[range]) return;
  const mine = `${shown} ${range}`;
  const answer = await get(['workloads', shown, 'history'], { range: RANGES[range] }).catch(() => null);
  past = { mine, points: (answer?.points ?? []).map((point) => ({ at: point.at * 1000, cpu: point.cpu_pct, memory: point.memory_mib })) };
  view.update();
}

// What the tabs show

function buildSummary() {
  const cpu = chart({ label: t('kpi-cpu'), show: (value) => percent(value), most: 100, tone: 'cpu' });
  let size = 0;
  let memory = null;
  const charts = h('div', { class: 'charts tall' }, cpu.element);
  const ranges = segments(t('web-telemetry'), [['live', t('range-live')], ['1h', t('range-hour')], ['1d', t('range-day')]], () => range, (chosen) => {
    range = chosen;
    loadPast();
    view.update();
  });
  const measured = h('section', { class: 'card' }, h('div', { class: 'section-head' }, h('h2', null, t('web-telemetry')), ranges), charts);
  const groups = h('div');
  const group = (title, entries) => [h('h3', null, title), facts(entries)];
  const element = h('div', { class: 'columns wide-first' }, measured, values(t('web-workload-label'), groups));
  return {
    element,
    update(one) {
      const most = mib(one.memory);
      if (size !== most) {
        // The scale ends at what the workload has.
        size = most;
        memory?.element.remove();
        memory = chart({ label: t('memory'), show: mebibytes, most, tone: 'memory' });
        charts.append(memory.element);
      }
      measured.hidden = isTemplate(one);
      element.classList.toggle('alone', isTemplate(one));
      const isPast = past.mine === `${one.vmid} ${range}`;
      const points = range !== 'live' ? (isPast ? past.points : []) : isRunning(one) ? liveOf.get(one.vmid) ?? [] : [];
      const note = range !== 'live' ? t(isPast ? 'history-empty' : 'loading') : t(isRunning(one) ? 'web-measuring' : 'web-not-running');
      cpu.update(points.map((point) => ({ at: point.at, value: point.cpu / one.vcpus })), note);
      memory.update(points.map((point) => ({ at: point.at, value: point.memory })), note);

      const yes = (value) => t(value ? 'yes' : 'no');
      const used = isRunning(one) && usage.get(one.vmid);
      const addresses = details?.addresses.length ? details.addresses : addressesOf(one);
      const bridge = (nic) => h('span', { class: `plate ${networkTone(nic.bridge)}` }, `${nic.bridge}${nic.vlan ? `, VLAN ${nic.vlan}` : ''}`);
      const cards = [
        ...(one.vm?.nics ?? []).map(({ network }) => (network.mode === 'bridge' ? bridge(network) : t(network.mode === 'user' ? 'network-user' : 'network-isolated'))),
        ...(one.container?.nics ?? []).map(bridge),
      ];
      const { policy, backups } = details?.vmid === one.vmid ? details : {};
      const [backup] = backups ?? [];
      sync(groups,
        h('dl', { class: 'amounts' },
          amount(t('web-processor'), `${one.vcpus} vCPU`, cpuShare(one)),
          amount(t('memory'), used ? `${mebibytes(used.memory_mib)} / ${mebibytes(most)}` : mebibytes(most), memoryShare(one), { tone: memoryShare(one) > 90 ? 'warn' : '' }),
          disksOf(one).map((disk, at) => amount(at ? `${t('web-disk')} ${at + 1}` : t('web-disk'), disk.pool, null, { text: `${disk.size_gib} GB` }))),
        group(t('network'), [
          [t('address'), addresses.slice(0, 4).join(', ') || t('none'), addresses.length ? 'mono' : ''],
          cards.length > 0 && [t('bridge'), h('span', { class: 'plates' }, cards)],
          one.tailscale_dns && ['Tailscale', one.tailscale_dns, 'mono'],
        ]),
        group(t('policy'), [
          policy && [t('autostart'), yes(policy.autostart)],
          policy && [t('high-availability'), yes(policy.high_availability)],
          policy && [t('priority'), t(`priority-${policy.priority}`)],
          policy?.autostart && (policy.start_order > 0 || policy.start_delay_secs > 0) && [t('start-order'), t('start-order-value', { order: policy.start_order, wait: policy.start_delay_secs })],
          one.cpu_control && describeCpu(one.cpu_control) && [t('cpu-control'), describeCpu(one.cpu_control)],
          one.vm && [t('vtpm'), yes(one.shielded_vtpm)],
          [t('web-last-backup'), backups ? (backup ? `${time(backup.point.taken_utc)}, ${backup.repository}` : t('none')) : t('loading')],
        ]),
        devicesOf(one).length > 0 && group(t('devices'), devicesOf(one).map(([id, about]) => [id, about, 'mono'])),
        foldersOf(one).length > 0 && group(t('vm-folders'), foldersOf(one).map((folder) => [folder.share, `${t(folder.read_only ? 'share-read-only' : 'vm-folder-writable')}, mount -t virtiofs ${folder.share} /mnt/${folder.share}`, 'mono'])),
        h('h3', null, t('labels')),
        tagsOf(one).length > 0 && h('div', { class: 'tags' }, tagsOf(one).map((name) => h('span', { class: 'tag' }, name))),
        one.labels?.notes && h('p', { class: 'notes' }, one.labels.notes),
        !tagsOf(one).length && !one.labels?.notes && h('p', { class: 'quiet' }, t('none')),
        session.canOperate && h('div', { class: 'actions' }, button(t('edit'), () => editLabels(current()))));
    },
  };
}

function snapshots(one) {
  const known = details?.snapshots;
  if (!known) return h('p', { class: 'empty' }, t('loading'));
  const guard = (action, name, about) => askGuarded({
    guard: guardOf(one, action, name),
    path: ['workloads', one.vmid, 'snapshots', name, ...(action === 'restore_snapshot' ? ['restore'] : [])],
    done: reload,
    topics: ['workloads'],
    ...about,
  });
  const contents = { stopped: 'snapshot-stopped', file_systems: 'snapshot-files', power_loss: 'snapshot-power-loss' };
  const rows = [...known.snapshots].reverse().map(({ name, description, created_at: at, created_by: by, state: progress, content }) => {
    const bringBack = button(t('snapshot-restore'), () => guard('restore_snapshot', name, { method: 'POST', label: t('job-restore-snapshot', { name: one.name, snapshot: name }), note: t('snapshot-restore-note'), submit: t('snapshot-restore') }), { disabled: isRunning(one) || progress !== 'ready', title: isRunning(one) ? t('snapshot-restore-stopped') : null });
    const drop = button(t('delete'), () => guard('delete_snapshot', name, { method: 'DELETE', label: t('job-delete-snapshot', { name: one.name, snapshot: name }), note: t('snapshot-delete-note'), submit: t('delete') }), { kind: 'btn btn-ghost' });
    const copy = button(t('snapshot-clone'), () => clone(one, name), { disabled: progress !== 'ready' });
    const element = row(name, [[time(at), progress === 'ready' ? contents[content] && t(contents[content]) : t('snapshot-incomplete'), by].filter(Boolean).join(', '), description], ...(session.canOperate ? [copy, bringBack, drop] : []));
    element.key = name;
    return element;
  });
  const take = session.canOperate && !isTemplate(one) && h('div', { class: 'actions' }, button(t('web-take-snapshot'), () => snapshot(one, reload), { symbol: 'camera' }));
  return [take, known.restoring && h('p', { class: 'form-error' }, t('snapshot-restoring', { name: known.restoring })), list(rows, t('snapshots-empty'))];
}

function backups() {
  if (!details?.backups) return h('p', { class: 'empty' }, t('loading'));
  const rows = details.backups.map(({ point, backup, repository }) => {
    const guarded = point.protected_until_utc && new Date(point.protected_until_utc) > new Date();
    const element = row(time(point.taken_utc), [[repository, guarded && t('protected-until', { time: time(point.protected_until_utc) })].filter(Boolean).join(', ')],
      session.canOperate && button(t('restore'), () => restore(repository, backup, point)));
    element.key = `${repository} ${point.id}`;
    return element;
  });
  return [list(rows, t('web-backups-none')), h('p', { class: 'hint' }, h('a', { href: address('backup') }, t('web-backup-page')))];
}

function audit() {
  if (!details?.audit) return h('p', { class: 'empty' }, t('loading'));
  const outcomes = { succeeded: 'ok', failed: 'err', denied: 'err', rejected: 'err' };
  // Everything is announced before it is done, which says nothing new.
  const done = details.audit.filter((record) => record.outcome !== 'intent');
  return list(done.slice(0, 50).map((record) => row(
    [dot(outcomes[record.outcome] ?? 'muted'), h('span', null, record.action)],
    [time(record.timestamp_utc), record.actor, `#${record.sequence}`, record.via_mcp && 'MCP', record.jit_approved && t('web-approved')].filter(Boolean).join(', '),
  )), t('audit-empty'));
}

function headOf(one) {
  // What has been deleted has no page to stay on.
  const further = () => furtherActions(one, editLabels, reload, () => go(['overview']));
  const actions = session.canOperate && [
    isTemplate(one) && button(t('clone'), () => clone(one), { kind: 'btn btn-main', symbol: 'copy' }),
    isRunning(one) && button(t('console'), () => go(['workload', one.vmid, 'console'], { connect: true }), { kind: 'btn btn-main', symbol: 'terminal' }),
    isRunning(one) && button(t('stop'), () => stop(one), { symbol: 'power' }),
    !isTemplate(one) && !isRunning(one) && button(t('start'), () => start(one), { kind: 'btn btn-main', symbol: 'play', disabled: !canStart(one) }),
    menu(t('web-more'), further, { kind: 'btn btn-icon' }),
  ];
  const head = pageHead(one.name, [state(status(one)), h('span', null, [one.vmid, KINDS[one.kind], one.project_id, one.node].join(', '))], actions);
  // Its buttons are about this workload in this state.
  head.key = `${one.vmid} ${one.status}`;
  return head;
}

function build() {
  const head = h('div');
  const tabs = h('nav', { class: 'tabs', 'aria-label': t('workload') });
  const body = h('div', { class: 'tab-body' });
  const summary = buildSummary();
  const screen = buildConsole(current);
  const lists = h('div', { class: 'after-tabs' });

  view = {
    element: h('div', { class: 'view' }, head, tabs, body),
    shown([vmid, part = 'summary'], about) {
      const isOther = shown !== Number(vmid);
      shown = Number(vmid);
      tab = Object.hasOwn(TABS, part) ? part : 'summary';
      if (isOther) range = 'live';
      loadDetails(true);
      loadPast();
      if (tab === 'console') {
        if (about?.connect) screen.open(about.service);
        screen.focus();
      }
    },
    update() {
      need('networks');
      const one = current();
      if (!one) {
        const isLoading = data.workloads === undefined;
        sync(head, pageHead(isLoading ? t('loading') : t('web-workload-gone'), isLoading ? null : t('web-workload-gone-note'), isLoading ? null : button(t('web-tab-overview'), () => go(['overview']))));
        tabs.hidden = true;
        body.hidden = true;
        return;
      }
      tabs.hidden = false;
      body.hidden = false;
      if (details?.vmid !== one.vmid) loadDetails();
      sync(head, headOf(one));
      showTabs(tabs, Object.entries(TABS).filter(([id]) => id !== 'console' || !isTemplate(one)).map(([id, label]) => [id, address('workload', one.vmid, ...(id === 'summary' ? [] : [id])), t(label)]), tab);
      const panel = { summary: summary.element, console: screen.element }[tab] ?? lists;
      if (body.firstChild !== panel) body.replaceChildren(panel);
      if (tab === 'summary') summary.update(one);
      else if (tab === 'console') screen.update();
      else sync(lists, h('div', { key: `${tab} ${one.vmid}` }, { snapshots, backups, firewall, audit }[tab](one)));
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'networks'] };
