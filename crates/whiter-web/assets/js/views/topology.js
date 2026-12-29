// A map of the cluster: one lane for each network, and one column for each host.

import { address, go } from '../app.js';
import { session } from '../api.js';
import { button, dot, h, icon, iconButton, menu, meter, state, sync } from '../dom.js';
import { KINDS, KIND_SYMBOLS, mebibytes, mib, percent, status } from '../format.js';
import { t } from '../i18n.js';
import { changed, data, inScope, need, nodes, scope, usage, workload } from '../store.js';
import { addressesOf, cpuShare, furtherActions, isRunning, isTemplate, memoryShare } from '../workload.js';

/** More than these in one place are only shown when asked for. */
const MANY = 18;
const FEW_MORE = 4;
const COLORS = 5;
const GAP = 14;

/** Workloads without a bridge either share the way of the host or have none. */
const HOST = '*host';
const NONE = '*none';
/** The lane of what leads to the hosts themselves. */
const WAYS = '*ways';

let selected = null;
let searched = '';
const expanded = new Set();

function networksOf(one) {
  const found = [
    ...(one.vm?.nics ?? []).map(({ network }) => ({ bridge: network.bridge, user: HOST, isolated: NONE })[network.mode]),
    ...(one.container?.nics ?? []).map((nic) => nic.bridge),
    // Applications publish their ports on the host.
    one.stack && HOST,
  ].filter(Boolean);
  const bridges = [...new Set(found)].filter((name) => name !== HOST && name !== NONE);
  return bridges.length ? bridges : [found.includes(HOST) ? HOST : NONE];
}

const keyOf = {
  workload: (vmid) => `w ${vmid}`,
  network: (name) => `n ${name}`,
  host: (name) => `h ${name}`,
  lane: (host, name) => `l ${host} ${name}`,
  card: (name) => `c ${name}`,
  way: (name) => `v ${name}`,
};

/** Everything that is on the map, and what is connected to what. */
function survey() {
  const all = inScope().sort((a, b) => a.vmid - b.vmid);
  const known = new Map((data.networks ?? []).map((network) => [network.name, network]));
  const names = [...new Set([...known.keys(), ...all.flatMap(networksOf)])].filter((name) => name !== HOST && name !== NONE);
  const networks = names.map((name, at) => ({ name, about: known.get(name), color: at < COLORS ? `net-${at}` : '' }));
  const own = data.hostHealth?.node ?? (nodes().length === 1 ? nodes()[0].name : null);
  const hosts = [...nodes()].sort((a, b) => (b.name === own) - (a.name === own)).map((node) => {
    const here = all.filter((one) => one.node === node.name);
    const lanes = [...names, HOST, NONE].map((name) => ({ name, all: here.filter((one) => networksOf(one)[0] === name) })).filter((lane) => lane.all.length);
    return { node, here, lanes };
  });
  const cards = [];
  for (const { name, about } of networks) {
    const segment = about?.segment;
    const id = segment?.interface ?? (segment?.type === 'vxlan' ? 'VXLAN' : null);
    if (!id) continue;
    const card = cards.find((one) => one.name === id);
    if (card) card.networks.push(name);
    else cards.push({ name: id, isTunnel: segment.type === 'vxlan', networks: [name] });
  }
  const ways = (data.tunnels ?? []).map((tunnel) => ({ name: tunnel.name, kind: 'WireGuard', tone: tunnel.active ? 'ok' : 'err', address: tunnel.address, count: tunnel.peers.length, error: tunnel.error }));
  if (data.tailnet) ways.push({ name: 'Tailscale', kind: data.tailnet.tailnet ?? 'VPN', tone: data.tailnet.state === 'Running' ? 'ok' : 'warn', address: data.tailnet.addresses?.[0], count: data.tailnet.peers_total ?? 0 });
  return { all, networks, hosts, cards, ways: ways.map((way) => ({ ...way, host: own })) };
}

/** Keys of everything on the way of what is `key`. */
function reach(map, key) {
  const found = new Set([key]);
  const [kind, ...rest] = key.split(' ');
  const id = rest.join(' ');
  const addNetwork = (name) => {
    found.add(keyOf.network(name));
    for (const card of map.cards) if (card.networks.includes(name)) found.add(keyOf.card(card.name));
  };
  const addWorkload = (one) => {
    found.add(keyOf.workload(one.vmid)).add(keyOf.host(one.node));
    const names = networksOf(one);
    found.add(keyOf.lane(one.node, names[0]));
    for (const name of names) {
      addNetwork(name);
      // A second network has its line only where the host has a place for it.
      found.add(keyOf.lane(one.node, name));
    }
  };
  const on = (names) => map.all.filter((one) => networksOf(one).some((name) => names.includes(name)));
  if (kind === 'w') map.all.filter((one) => String(one.vmid) === id).forEach(addWorkload);
  if (kind === 'n') {
    addNetwork(id);
    for (const one of on([id])) found.add(keyOf.workload(one.vmid)).add(keyOf.host(one.node)).add(keyOf.lane(one.node, id)).add(keyOf.lane(one.node, networksOf(one)[0]));
  }
  if (kind === 'c') for (const name of map.cards.find((card) => card.name === id)?.networks ?? []) for (const more of reach(map, keyOf.network(name))) found.add(more);
  if (kind === 'h') {
    map.all.filter((one) => one.node === id).forEach(addWorkload);
    for (const way of map.ways) if (way.host === id) found.add(keyOf.way(way.name));
  }
  if (kind === 'v') found.add(keyOf.host(map.ways.find((way) => way.name === id)?.host));
  return found;
}

function matching(map) {
  const text = scope.search.trim().toLowerCase();
  if (!text) return null;
  const isMatch = (...words) => words.some((word) => String(word ?? '').toLowerCase().includes(text));
  const keys = [
    ...map.all.filter((one) => isMatch(one.name, one.vmid, one.project_id, ...addressesOf(one))).map((one) => keyOf.workload(one.vmid)),
    ...map.networks.filter(({ name, about }) => isMatch(name, about?.address)).map(({ name }) => keyOf.network(name)),
    ...map.hosts.filter(({ node }) => isMatch(node.name)).map(({ node }) => keyOf.host(node.name)),
  ];
  const found = new Set();
  for (const key of keys) for (const more of reach(map, key)) found.add(more);
  return found;
}

const nameOfLane = (name) => (name === HOST ? t('web-map-through-host') : name === NONE ? t('network-isolated') : name);
const conditionOf = (node) => (node.online === false ? ['err', t('node-offline')] : node.maintenance_mode ? ['warn', t('node-maintenance')] : node.standby ? ['muted', t('node-standby')] : ['ok', t('node-online')]);

function segmentOf(about) {
  const { segment } = about ?? {};
  if (!segment) return t('network-other');
  return { internal: t('segment-internal'), uplink: `${t('segment-uplink')}, ${segment.interface}`, vlan: `VLAN ${segment.vlan}, ${segment.interface}`, vxlan: `VXLAN ${segment.vni}` }[segment.type];
}

function build() {
  // On a phone the field at the top has no room.
  const field = h('input', { type: 'search', class: 'field only-phone', placeholder: t('web-search'), 'aria-label': t('web-search'), value: scope.search, oninput: () => {
    scope.search = field.value;
    changed();
  } });
  const lanes = h('div', { class: 'lanes' });
  const dock = h('div', { class: 'map-dock' });
  const element = h('div', { class: 'view wide' },
    h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, h('h1', { tabindex: '-1' }, t('web-tab-topology')), h('p', { class: 'page-about' }, t('web-topology-hint'))), h('div', { class: 'filters' }, field)),
    h('div', { class: 'map' }, lanes, dock));
  let map = survey();

  const find = (key) => lanes.querySelector(`[data-key="${CSS.escape(key)}"]`);
  const choose = (key) => {
    selected = selected === key ? null : key;
    view.update();
    const item = selected && find(key);
    if (!item) return;
    // What is known about it is at the bottom of the screen and must not cover it.
    item.style.scrollMarginBottom = `${dock.offsetHeight + parseFloat(getComputedStyle(dock).bottom) + GAP}px`;
    item.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  };
  element.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && selected) choose(selected);
  });
  lanes.addEventListener('click', (event) => {
    if (selected && !event.target.closest('button, a')) choose(selected);
  });

  /** Something on the map that can be chosen. */
  const place = (key, kind, about, ...children) => h('button', { type: 'button', key, class: `map-item ${kind}`, 'data-key': key, 'aria-pressed': String(selected === key), title: about, onclick: () => choose(key) }, children);
  /** In which column or row of the map something is. */
  const at = (item, name, value) => {
    item.style.setProperty(name, value);
    return item;
  };
  const colorOf = (name) => map.networks.find((known) => known.name === name)?.color ?? '';

  const chip = (one) => {
    const [tone, text] = status(one);
    const further = networksOf(one).slice(1).map((name) => h('span', { class: `port ${colorOf(name)}`, title: name }));
    const isPublished = (data.routes ?? []).some((route) => route.vmid === one.vmid);
    return place(keyOf.workload(one.vmid), `map-chip ${tone}`, `${one.name}: ${KINDS[one.kind]}, ${text}`,
      icon(KIND_SYMBOLS[one.kind]), h('span', { class: 'map-name' }, one.name), further, isPublished && icon('globe'),
      tone !== 'ok' && h('span', { class: 'map-value' }, text), dot(tone));
  };

  /** The workloads of one host on one network, hanging from its line. */
  const drop = (node, { name, all }) => {
    const key = keyOf.lane(node.name, name);
    const isShort = all.length > MANY + FEW_MORE && !expanded.has(key) && !scope.search;
    return h('div', { key, class: 'drop', 'data-key': key },
      h('span', { class: 'lane-host-name' }, node.name),
      (isShort ? all.slice(0, MANY) : all).map(chip),
      isShort && h('button', { type: 'button', key: 'more', class: 'map-item map-rest', onclick: () => {
        expanded.add(key);
        view.update();
      } }, t('web-map-more', { count: all.length - MANY })));
  };

  const hostHead = ({ node }, column) => {
    const isOnline = node.online !== false;
    const memory = (node.memory_used_mib / node.memory_total_mib) * 100;
    const measure = (label, value) => h('span', { class: 'map-measure' }, label, h('strong', { class: value > 85 ? 'warn-text' : null }, percent(value)));
    return at(h('div', { class: 'lanes-head of-host', key: `head ${node.name}` },
      place(keyOf.host(node.name), 'map-host-head', node.name, h('span', { class: 'map-host-name' }, node.name), state(conditionOf(node)),
        isOnline && h('span', { class: 'map-measures' }, measure(t('kpi-cpu'), node.cpu_usage_pct), measure(t('memory'), memory)))), '--col', column + 3);
  };

  /** What a lane is called where it is not a network of its own. */
  const plain = (name, about) => h('div', { class: 'map-item lane-name' }, h('strong', null, name), h('span', { class: 'detail' }, about));

  const networkName = ({ name, about, color }) => {
    const isBroken = about && !about.active;
    const marks = [about?.nat && 'NAT', about?.dhcp && 'DHCP', about?.vlan_aware && 'VLAN'].filter(Boolean);
    return place(keyOf.network(name), `lane-name${isBroken ? ' broken' : ''}`, segmentOf(about),
      h('span', { class: `plate ${color}` }, name), h('span', { class: 'detail' }, [about?.address ?? segmentOf(about), ...marks].join(', ')),
      isBroken && h('span', { class: 'detail' }, t('web-inactive')));
  };

  const uplink = (card) => place(keyOf.card(card.name), 'lane-up', t(card.isTunnel ? 'web-map-other-hosts' : 'web-map-card'), icon(card.isTunnel ? 'arrow-right-left' : 'plug'), h('span', { class: 'map-name' }, card.name));
  const wayIn = (way) => place(keyOf.way(way.name), 'lane-up', way.kind, icon('lock'), h('span', { class: 'map-name' }, way.name), h('span', { class: 'detail' }, t('web-map-devices', { count: way.count })), dot(way.tone));

  /** One lane: its line, what it is, where it leads outside, and what hangs from it on each host. */
  const lane = (id, row) => {
    const network = map.networks.find((known) => known.name === id);
    const cards = map.cards.filter((card) => card.networks.includes(id));
    const outside = id === WAYS ? map.ways.map(wayIn) : cards.map(uplink);
    // A line that leads nowhere outside begins at its name.
    const kinds = [id === WAYS || id === HOST ? 'way' : '', network?.about && !network.about.active ? 'broken' : '', outside.length ? '' : 'inner'].filter(Boolean).join(' ');
    const name = network ? networkName(network)
      : id === WAYS ? plain(t('web-map-management'), t('web-map-management-about'))
        : id === HOST ? plain(t('web-map-through-host'), t('web-map-shared-about'))
          : plain(t('network-isolated'), t('web-map-isolated-about'));
    return at(h('div', { class: `lane ${network?.color ?? ''}`, key: `lane ${id}`, role: 'group', 'aria-label': network ? id : name.firstChild.textContent },
      id !== NONE && h('span', { class: `wire ${kinds}`, key: 'wire', 'data-lane': id, 'aria-hidden': 'true' }),
      h('div', { class: 'lane-cell net', key: 'net' }, name),
      h('div', { class: 'lane-cell out', key: 'out' }, outside),
      map.hosts.map(({ node, lanes: own }, column) => {
        const here = own.find((one) => one.name === id);
        const isEntry = id === WAYS && map.ways.some((way) => way.host === node.name);
        return at(h('div', { class: 'lane-cell of-host', key: `host ${node.name}` },
          here && drop(node, here),
          isEntry && h('div', { class: 'drop', key: 'entry', 'data-key': keyOf.lane(node.name, WAYS) }, h('span', { class: 'lane-host-name' }, node.name), h('span', { class: 'lane-note' }, t('web-map-web-ui')))), '--col', column + 3);
      })), '--row', row + 2);
  };

  /** Shows what belongs to the selection, and lets the rest step back. */
  function light() {
    const found = selected ? reach(map, selected) : matching(map);
    const keys = found ? [...found] : [];
    const hasWay = keys.some((key) => key.startsWith('v '));
    lanes.classList.toggle('focused', Boolean(found));
    for (const item of lanes.querySelectorAll('[data-key]')) item.classList.toggle('on', Boolean(found?.has(item.dataset.key)) || (hasWay && item.dataset.key.endsWith(` ${WAYS}`)));
    for (const wire of lanes.querySelectorAll('.wire')) {
      const id = wire.dataset.lane;
      wire.classList.toggle('on', id === WAYS ? hasWay : Boolean(found?.has(keyOf.network(id))) || keys.some((key) => key.startsWith('l ') && key.endsWith(` ${id}`)));
    }
  }

  // What is known about the selection

  const fact = (label, value, kind = '') => value && h('div', { class: 'dock-fact' }, h('dt', null, label), h('dd', { class: kind }, value));
  const used = (label, share, words) => share !== null && h('div', { class: 'dock-fact measured' }, h('dt', null, label), h('dd', null, h('span', null, words), meter(share, share > 90 ? 'warn' : '')));
  const dockOf = (name, about, entries, ...actions) => [
    h('div', { class: 'dock-name' }, h('div', { class: 'map-words' }, h('strong', null, name), h('div', { class: 'dock-about' }, about))),
    h('dl', { class: 'dock-facts' }, entries),
    h('div', { class: 'actions' }, actions, iconButton('x', t('web-map-clear'), () => choose(selected))),
  ];

  /** From a workload to the outside, one step after the other. */
  const wayOf = (one) => {
    const [first] = networksOf(one);
    const card = map.cards.find((known) => known.networks.includes(first));
    const steps = [one.name, nameOfLane(first), card?.name, (card || first === HOST) && t('web-map-outside')].filter(Boolean);
    return h('span', { class: 'dock-way' }, steps.map((step, at) => [at > 0 && icon('chevron-right'), h('span', null, step)]));
  };

  function describe() {
    const [kind, ...rest] = (selected ?? '').split(' ');
    const id = rest.join(' ');
    if (kind === 'w') {
      const one = workload(id);
      const [cpu, memory] = [cpuShare(one), memoryShare(one)];
      const route = (data.routes ?? []).find((known) => known.vmid === one.vmid);
      return dockOf(one.name, [state(status(one)), h('span', null, [one.vmid, KINDS[one.kind], one.project_id, one.node].join(', '))], [
        used(t('kpi-cpu'), cpu, percent(cpu ?? 0)),
        used(t('memory'), memory, `${mebibytes(usage.get(one.vmid)?.memory_mib ?? 0)} / ${mebibytes(mib(one.memory))}`),
        fact(t('web-map-way'), wayOf(one)),
        fact(t('address'), addressesOf(one)[0], 'mono'),
        fact(t('web-map-published'), route && (route.domain ?? `Tailscale :${route.tailnet?.port}`)),
      ],
      button(t('web-details'), () => go(['workload', one.vmid])),
      session.canOperate && isRunning(one) && iconButton('terminal', `${t('console')}: ${one.name}`, () => go(['workload', one.vmid, 'console'], { connect: true })),
      session.canOperate && menu(`${t('web-more')}: ${one.name}`, () => furtherActions(one)));
    }
    if (kind === 'n') {
      const { about } = map.networks.find((one) => one.name === id);
      return dockOf(id, [about && state([about.active ? 'ok' : 'err', t(about.active ? 'web-active' : 'web-inactive')]), about?.description && h('span', null, about.description)], [
        fact(t('segment'), segmentOf(about)),
        fact(t('address'), about?.address ?? t('web-no-address'), about?.address ? 'mono' : ''),
        fact('DHCP', about?.dhcp && String(about.leases?.length ?? 0)),
        fact('NAT', about?.nat && t('yes')),
        fact(t('workloads'), String(map.all.filter((one) => networksOf(one).includes(id)).length)),
        fact(t('web-map-problem'), about?.error, 'err-text'),
      ], h('a', { class: 'btn', key: 'page', href: address('network') }, t('networks')));
    }
    if (kind === 'h') {
      const { node, here } = map.hosts.find((one) => one.node.name === id);
      const isOnline = node.online !== false;
      return dockOf(id, [state(conditionOf(node))], [
        isOnline && used(t('kpi-cpu'), node.cpu_usage_pct, percent(node.cpu_usage_pct)),
        isOnline && used(t('memory'), (node.memory_used_mib / node.memory_total_mib) * 100, `${mebibytes(node.memory_used_mib)} / ${mebibytes(node.memory_total_mib)}`),
        Number.isFinite(node.smart_health_pct) && fact(t('web-disk-health'), percent(node.smart_health_pct)),
        fact(t('workloads'), t('web-running-of', { running: here.filter((one) => !isTemplate(one) && isRunning(one)).length, all: here.filter((one) => !isTemplate(one)).length })),
      ]);
    }
    if (kind === 'c') {
      const card = map.cards.find((one) => one.name === id);
      return dockOf(id, h('span', null, t(card.isTunnel ? 'web-map-other-hosts' : 'web-map-card')), [fact(t('networks'), card.networks.join(', '))]);
    }
    if (kind === 'v') {
      const way = map.ways.find((one) => one.name === id);
      return dockOf(id, [state([way.tone, t(way.tone === 'ok' ? 'web-active' : 'web-inactive')]), h('span', null, way.kind)], [
        fact(t('address'), way.address, 'mono'), fact(t('node'), way.host), fact(t('web-map-problem'), way.error, 'err-text'), fact(t('web-map-peers'), String(way.count)),
      ], h('a', { class: 'btn', key: 'page', href: address('network', 'vpn') }, t('web-vpn')));
    }
    return null;
  }

  const view = {
    element,
    update() {
      need('networks', 'tunnels', 'tailnet', 'routes', 'hostHealth');
      map = survey();
      if (field.value !== scope.search) field.value = scope.search;
      // What is looked for takes the place of what was chosen.
      if (searched !== scope.search) {
        searched = scope.search;
        if (searched) selected = null;
      }
      const has = (name) => map.hosts.some(({ lanes: own }) => own.some((one) => one.name === name));
      const ids = [...map.networks.map(({ name }) => name), has(HOST) && HOST, has(NONE) && NONE, map.ways.length > 0 && WAYS].filter(Boolean);
      lanes.style.setProperty('--hosts', Math.max(1, map.hosts.length));
      lanes.style.setProperty('--rows', Math.max(1, ids.length));
      const title = (key, text, column) => at(h('h2', { class: 'lanes-head', key }, text), '--col', column);
      sync(lanes,
        map.hosts.map(({ node }, column) => at(h('div', { class: 'lanes-band', key: `band ${node.name}`, 'aria-hidden': 'true' }), '--col', column + 3)),
        title('outside', t('web-map-outside'), 1), title('networks', t('networks'), 2),
        map.hosts.map(hostHead),
        ids.map(lane),
        !map.hosts.length && h('p', { class: 'map-nothing', key: 'nothing' }, t('loading')),
        map.hosts.length > 0 && !ids.length && h('p', { class: 'map-nothing', key: 'nothing' }, t(data.networks === undefined ? 'loading' : 'networks-empty')));
      // What was chosen may be gone, or belong to another project.
      if (selected && !find(selected)) {
        const one = selected.startsWith('w ') && map.all.find((known) => keyOf.workload(known.vmid) === selected);
        if (!one) selected = null;
      }
      dock.hidden = !selected;
      sync(dock, selected && h('div', { class: 'dock', key: selected }, describe()));
      light();
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'networks', 'tunnels', 'tailnet', 'routes', 'hostHealth'] };
