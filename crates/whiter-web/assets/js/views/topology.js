// Where everything runs, which networks it uses, and moving it to another host.

import { show } from '../app.js';
import { call, session } from '../api.js';
import { button, dot, fill, h, heading, s } from '../dom.js';
import { KINDS, status } from '../format.js';
import { t } from '../i18n.js';
import { data, nodes, scope, workload } from '../store.js';
import { ask, operate } from '../work.js';

let selected = null;

const bridgesOf = (one) => [
  ...(one.vm?.nics ?? []).filter(({ network }) => network.mode === 'bridge').map(({ network }) => network.bridge),
  ...(one.container?.nics ?? []).map((nic) => nic.bridge),
];

function migrate(one) {
  const others = nodes().filter((node) => node.name !== one.node && node.online !== false && !node.maintenance_mode);
  const label = t('job-migrate', { name: one.name });
  ask({
    title: label,
    note: t('migrate-note', { node: one.node }),
    submit: t('migrate'),
    fields: [
      { name: 'to', type: 'select', label: t('migrate-to'), options: others.map((node) => [node.name, node.name]) },
      { name: 'restart', type: 'toggle', label: t('migrate-restart'), hint: t('migrate-restart-hint') },
    ],
    run: ({ to, restart }, dialog) => operate(label, () => call('POST', ['workloads', one.vmid, 'migrate'], { body: { to, allow_restart: restart } }), { dialog, topics: ['workloads', 'cluster'] }),
  });
}

function build() {
  const move = button(t('migrate'), () => migrate(workload(selected)), { kind: 'btn-main small', symbol: 'arrow-right-left' });
  const details = button(t('web-details'), () => show('workloads', { vmid: selected }));
  const hint = h('p', { class: 'form-hint' });
  const grid = h('div', { class: 'topo-grid' });
  const lines = s('svg', { class: 'topo-lines', 'aria-hidden': 'true' });
  const bridges = h('div', { class: 'topo-bridges' });
  const element = h('section', null, heading(t('web-topology'), details, move), hint, grid, lines, bridges);
  let seen = '';

  function draw() {
    const frame = lines.getBoundingClientRect();
    fill(lines);
    if (!frame.width) return;
    lines.setAttribute('viewBox', `0 0 ${frame.width} ${frame.height}`);
    const middle = (item) => {
      const box = item.getBoundingClientRect();
      return box.left + box.width / 2 - frame.left;
    };
    for (const item of grid.querySelectorAll('.topo-item')) {
      for (const name of item.dataset.bridges.split(' ').filter(Boolean)) {
        const bridge = [...bridges.children].find((one) => one.dataset.bridge === name);
        if (!bridge) continue;
        const [from, to, half] = [middle(item), middle(bridge), frame.height / 2];
        const isSelected = Number(item.dataset.vmid) === selected;
        const line = s('path', { d: `M${from},0 C${from},${half} ${to},${half} ${to},${frame.height}`, class: isSelected ? 'selected' : '' });
        if (isSelected) lines.append(line);
        else lines.prepend(line);
      }
    }
  }

  new ResizeObserver(draw).observe(element);

  const view = {
    element,
    update() {
      const all = (data.workloads ?? []).filter((one) => !scope.project || one.project_id === scope.project).sort((a, b) => a.vmid - b.vmid);
      if (!all.some((one) => one.vmid === selected)) selected = all[0]?.vmid ?? null;
      const hosts = nodes();
      const networks = data.networks ?? [];
      const now = JSON.stringify([selected, all.map((one) => [one.vmid, one.name, one.status, one.node, bridgesOf(one)]), hosts.map((node) => [node.name, node.online]), networks.map((network) => [network.name, network.active, network.address])]);
      if (now === seen) return;
      seen = now;
      const one = workload(selected);
      const canMove = Boolean(one) && hosts.length > 1 && session.canOperate && !one.vm?.template;
      move.hidden = !canMove;
      details.hidden = !one;
      hint.textContent = hosts.length > 1 ? t('web-topology-hint') : t('web-topology-single');
      fill(grid, hosts.map((node) => {
        const own = all.filter((known) => known.node === node.name);
        return h('div', { class: 'topo-node' },
          h('div', { class: 'between' }, h('strong', { class: 'with-dot' }, dot(node.online === false ? 'err' : 'ok'), node.name), h('span', { class: 'mono detail' }, t('node-workloads', { count: own.length }))),
          h('div', { class: 'topo-list' }, own.map((known) => {
            const [tone, text] = status(known);
            return h('button', { type: 'button', class: 'topo-item', 'aria-pressed': String(known.vmid === selected), 'data-vmid': known.vmid, 'data-bridges': bridgesOf(known).join(' '), onclick: () => {
              selected = known.vmid;
              view.update();
              grid.querySelector(`[data-vmid="${known.vmid}"]`)?.focus();
            } }, h('span', { class: 'with-dot' }, dot(tone), known.name), h('span', { class: 'mono detail' }, `${known.vmid} · ${KINDS[known.kind]} · ${text}`));
          })));
      }));
      const names = [...new Set([...networks.map((network) => network.name), ...all.flatMap(bridgesOf)])];
      fill(bridges, names.map((name) => {
        const network = networks.find((known) => known.name === name);
        const about = network ? [network.address, network.description, network.nat && 'NAT', network.dhcp && 'DHCP'].filter(Boolean).join(' · ') : t('network-other');
        return h('div', { class: `topo-bridge${network && !network.active ? ' warn' : ''}`, 'data-bridge': name }, h('strong', { class: 'mono' }, name), h('div', { class: 'mono detail' }, network?.error ?? about));
      }));
      bridges.classList.toggle('empty', !names.length);
      if (!names.length) fill(bridges, h('p', { class: 'empty' }, t('networks-empty')));
      requestAnimationFrame(draw);
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'networks'] };
