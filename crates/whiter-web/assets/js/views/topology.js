// A map of the cluster: what is outside, the networks, and the hosts with what runs on them.

import { address, go } from '../app.js';
import { session } from '../api.js';
import { button, dot, h, icon, iconButton, menu, meter, s, state, sync } from '../dom.js';
import { KINDS, mebibytes, mib, percent, status } from '../format.js';
import { t } from '../i18n.js';
import { data, inScope, need, nodes, usage, workload } from '../store.js';
import { addressesOf, cpuShare, furtherActions, isRunning, isTemplate, memoryShare } from '../workload.js';

const SYMBOLS = { kvm_vm: 'monitor', lxc_ct: 'container', oci_compose: 'layers' };
/** More than these in one place are only shown when asked for. */
const MANY = 18;
const FEW_MORE = 4;
const COLORS = 5;
const GAP = 14;
/** Radius of the corners of a line, and the distance of lines side by side. */
const CORNER = 12;
const BESIDE = 10;

/** Workloads without a bridge either share the way of the host or have none. */
const HOST = '*host';
const NONE = '*none';

let selected = null;
let search = '';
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
  const text = search.trim().toLowerCase();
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
  const field = h('input', { type: 'search', class: 'field', placeholder: t('web-search'), 'aria-label': t('web-search'), value: search, oninput: () => {
    search = field.value;
    selected = null;
    view.update();
  } });
  const lines = s('svg', { class: 'map-lines', 'aria-hidden': 'true' });
  const outside = h('div', { class: 'map-column', role: 'group', 'aria-label': t('web-map-outside') });
  const middle = h('div', { class: 'map-column', role: 'group', 'aria-label': t('networks') });
  const hosts = h('div', { class: 'map-hosts', role: 'group', 'aria-label': t('hosts') });
  const counts = { networks: h('span', { class: 'map-count' }), hosts: h('span', { class: 'map-count' }) };
  const title = (key) => h('h2', { class: 'map-title' }, t(key), ' ', counts[key]);
  const stage = h('div', { class: 'map-stage' }, lines, title('web-map-outside'), title('networks'), title('hosts'), outside, middle, hosts);
  const dock = h('div', { class: 'map-dock' });
  const element = h('div', { class: 'view wide' },
    h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, h('h1', { tabindex: '-1' }, t('web-tab-topology')), h('p', { class: 'page-about' }, t('web-topology-hint'))), h('div', { class: 'filters' }, field)),
    h('div', { class: 'map' }, stage, dock));
  let map = survey();

  const choose = (key) => {
    selected = selected === key ? null : key;
    view.update();
    const item = selected && find(key);
    if (!item) return;
    // What is known about it is at the bottom of the screen and must not cover it.
    item.style.scrollMarginBottom = `${dock.offsetHeight + parseFloat(getComputedStyle(dock).bottom) + GAP}px`;
    item.scrollIntoView({ block: 'nearest' });
  };
  element.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && selected) choose(selected);
  });
  stage.addEventListener('click', (event) => {
    if (selected && !event.target.closest('button, a')) choose(selected);
  });

  /** Something on the map that can be chosen. */
  const place = (key, kind, about, ...children) => h('button', { type: 'button', key, class: `map-item ${kind}`, 'data-key': key, 'aria-pressed': String(selected === key), title: about, onclick: () => choose(key) }, children);

  const networkItem = ({ name, about, color }) => {
    const isBroken = about && !about.active;
    const marks = [about?.nat && 'NAT', about?.dhcp && 'DHCP', about?.vlan_aware && 'VLAN'].filter(Boolean);
    return place(keyOf.network(name), `map-network ${color}${isBroken ? ' broken' : ''}`, segmentOf(about),
      h('span', { class: 'map-mark' }), h('span', { class: 'map-words' }, h('strong', null, name), h('span', { class: 'detail' }, isBroken ? t('web-inactive') : about?.address ?? segmentOf(about)),
        marks.length > 0 && h('span', { class: 'detail' }, marks.join(' · '))));
  };

  const chip = (one) => {
    const [tone, text] = status(one);
    const share = cpuShare(one);
    const further = networksOf(one).slice(1).map((name) => h('span', { class: `port ${map.networks.find((known) => known.name === name)?.color ?? ''}`, title: name }));
    const isPublished = (data.routes ?? []).some((route) => route.vmid === one.vmid);
    return place(keyOf.workload(one.vmid), `map-chip ${tone}`, `${one.name}: ${KINDS[one.kind]}, ${text}`,
      icon(SYMBOLS[one.kind]), h('span', { class: 'map-name' }, one.name), further, isPublished && icon('globe'),
      h('span', { class: 'map-value' }, tone === 'ok' && share !== null ? percent(share) : text), dot(tone));
  };

  const lane = (node, { name, all }) => {
    const key = keyOf.lane(node.name, name);
    const isShort = all.length > MANY + FEW_MORE && !expanded.has(key) && !search;
    const color = map.networks.find((known) => known.name === name)?.color ?? '';
    return h('section', { key, class: `map-lane ${color}`, 'data-key': key, 'aria-label': `${node.name}, ${nameOfLane(name)}` },
      h('div', { class: 'map-lane-head' }, h('span', { class: `plate ${color}` }, nameOfLane(name), h('span', { class: 'map-count' }, all.length))),
      h('div', { class: 'map-chips' }, (isShort ? all.slice(0, MANY) : all).map(chip),
        isShort && h('button', { type: 'button', key: 'more', class: 'map-item map-rest', onclick: () => {
          expanded.add(key);
          view.update();
        } }, t('web-map-more', { count: all.length - MANY }))));
  };

  const hostItem = ({ node, here, lanes }) => {
    const isOnline = node.online !== false;
    const memory = (node.memory_used_mib / node.memory_total_mib) * 100;
    const measure = (label, value) => h('span', { class: 'map-measure' }, label, h('strong', { class: value > 85 ? 'warn-text' : null }, percent(value)));
    return h('div', { class: 'map-host', key: node.name, 'data-host': node.name },
      place(keyOf.host(node.name), 'map-host-head', node.name, h('span', { class: 'map-host-name' }, node.name), state(conditionOf(node)),
        isOnline && [h('span', { class: 'map-measures' }, measure(t('kpi-cpu'), node.cpu_usage_pct), measure(t('memory'), memory)), meter(memory, memory > 85 ? 'warn' : '')]),
      lanes.map((one) => lane(node, one)), !here.length && h('p', { class: 'empty' }, t('workloads-empty')));
  };

  const outsideItems = () => [
    ...map.ways.map((way) => place(keyOf.way(way.name), 'map-way', way.kind, h('span', { class: 'map-words' }, h('strong', null, way.name), h('span', { class: 'detail' }, t('web-map-devices', { count: way.count }))))),
    ...map.cards.map((card) => place(keyOf.card(card.name), 'map-card', card.name, h('span', { class: 'map-words' }, h('strong', null, card.name), h('span', { class: 'detail' }, t(card.isTunnel ? 'web-map-other-hosts' : 'web-map-card'))))),
  ];

  // Where things are, and the lines between them

  const find = (key) => stage.querySelector(`[data-key="${CSS.escape(key)}"]`);
  /** Where an element is within the stage. */
  const boxOf = (item) => {
    let [x, y] = [0, 0];
    for (let at = item; at && at !== stage; at = at.offsetParent) {
      x += at.offsetLeft;
      y += at.offsetTop;
    }
    return { left: x, right: x + item.offsetWidth, top: y, height: item.offsetHeight, middle: y + item.offsetHeight / 2 };
  };
  const mean = (values) => values.reduce((sum, value) => sum + value, 0) / values.length;

  /**
   * Puts the items of a column beside what they are connected to, without overlaps. All of them end
   * above `until` if there is room, so that a long list of workloads does not hide the networks.
   */
  function settle(column, wishes, from, until = Infinity) {
    const base = boxOf(column).top;
    let next = from;
    const items = wishes.map(([key, wish]) => ({ item: find(key), wish })).filter(({ item }) => item).sort((a, b) => a.wish - b.wish);
    for (const one of items) {
      one.height = one.item.offsetHeight;
      one.top = Math.max(next, Number.isFinite(one.wish) ? one.wish - one.height / 2 : next);
      next = one.top + one.height + GAP;
    }
    let end = Math.max(until, from + items.reduce((sum, { height }) => sum + height + GAP, -GAP));
    for (const one of [...items].reverse()) {
      one.top = Math.min(one.top, end - one.height);
      end = one.top - GAP;
      one.item.style.top = `${Math.round(one.top - base)}px`;
    }
    return items.length ? items[items.length - 1].top + items[items.length - 1].height : from;
  }

  function draw() {
    if (!stage.clientWidth || getComputedStyle(lines).display === 'none') return;
    const laneMiddle = (host, name) => {
      const head = find(keyOf.lane(host, name))?.firstChild;
      return head && boxOf(head).middle;
    };
    /** Lines end at the edge of the host. */
    const edgeOf = (key) => {
      const item = find(key);
      return item && boxOf(item.closest('.map-host')).left;
    };
    // The way through a VPN leads to the name of the host.
    const entryOf = (host) => {
      const head = find(keyOf.host(host));
      return head && { left: edgeOf(keyOf.host(host)), middle: boxOf(head.firstChild).middle };
    };
    const ends = new Map(map.networks.map(({ name }) => [name, map.hosts.map(({ node }) => laneMiddle(node.name, name)).filter(Number.isFinite)]));
    const start = boxOf(middle).top;
    const until = start + innerHeight * 0.62;
    const [way] = map.ways;
    const entry = (way?.host && entryOf(way.host)?.middle) ?? null;
    // The lines of the VPNs pass above the networks.
    const afterWays = settle(outside, map.ways.map((one) => [keyOf.way(one.name), entry ?? start]), start);
    const low = settle(middle, map.networks.map(({ name }) => [keyOf.network(name), ends.get(name).length ? mean(ends.get(name)) : Infinity]), entry === null ? start : Math.max(entry + 2 * GAP, afterWays), until);
    const middles = (card) => mean(card.networks.map((name) => boxOf(find(keyOf.network(name))).middle));
    const last = settle(outside, map.cards.map((card) => [keyOf.card(card.name), middles(card)]), map.ways.length ? afterWays + 2 * GAP : start, until + GAP);
    stage.style.minHeight = `${Math.ceil(Math.max(low, last) + 2 * GAP)}px`;

    const [width, height] = [stage.clientWidth, stage.scrollHeight];
    lines.setAttribute('viewBox', `0 0 ${width} ${height}`);
    lines.style.height = `${height}px`;
    const paths = [];
    /** Lines of one network. Where another one crosses, it passes below. */
    const add = (kind, ways) => paths.push(
      ...ways.map(({ d }) => s('path', { d, class: 'map-line gap' })),
      ...ways.map(({ from, to, d }) => s('path', { d, class: `map-line ${kind}`, 'data-from': from, 'data-to': to })),
      ...ways.flatMap(({ from, to, ends }) => ends.map(([cx, cy]) => s('circle', { cx, cy, r: 4.5, class: `map-port ${kind}`, 'data-from': from, 'data-to': to }))));
    /** To the right, up or down at `turn`, and to the right again, with round corners. */
    const route = (x1, y1, x2, y2, turn) => {
      const round = Math.min(CORNER, Math.abs(y2 - y1) / 2);
      const down = Math.sign(y2 - y1) * round;
      const d = round < 1 ? `M${x1},${y1} L${x2},${y2}` : `M${x1},${y1} H${turn - round} Q${turn},${y1} ${turn},${y1 + down} V${y2 - down} Q${turn},${y2} ${turn + round},${y2} H${x2}`;
      return { d, ends: [[x1, y1], [x2, y2]] };
    };
    const lanes = (from, to, count) => (at) => from + ((to - from) * (at + 1)) / (count + 1);
    const over = boxOf(middle);
    const kindOf = ({ color, about }) => `${color}${about?.active === false ? ' broken' : ''}`;

    for (const one of map.ways) {
      const to = one.host && entryOf(one.host);
      if (!to) continue;
      const from = boxOf(find(keyOf.way(one.name)));
      add('way', [{ from: keyOf.way(one.name), to: keyOf.host(one.host), ...route(from.right, from.middle, to.left, to.middle, (from.right + over.left) / 2) }]);
    }
    const pairs = map.cards.flatMap((card) => {
      const from = boxOf(find(keyOf.card(card.name)));
      const ends = card.networks.map((name) => ({ name, y: boxOf(find(keyOf.network(name))).middle })).sort((one, other) => one.y - other.y);
      const starts = ends.map((end, at) => ({ ...end, card, x: from.right, start: from.middle + (at - (ends.length - 1) / 2) * BESIDE }));
      // Upwards the first one turns first, and downwards the last one. That way none of them cross.
      return [...starts.filter((one) => one.y < one.start), ...starts.filter((one) => one.y >= one.start).reverse()];
    });
    const between = lanes(over.left - (parseFloat(getComputedStyle(stage).columnGap) || 0), over.left, pairs.length);
    pairs.forEach(({ name, y, card, x, start: from }, at) => {
      add(kindOf(map.networks.find((one) => one.name === name)), [{ from: keyOf.card(card.name), to: keyOf.network(name), ...route(x, from, over.left, y, between(at)) }]);
    });
    const reaching = map.networks.map((network) => ({ network, from: boxOf(find(keyOf.network(network.name))) })).sort((one, other) => one.from.middle - other.from.middle);
    const toHosts = lanes(over.right, boxOf(hosts).left, reaching.length);
    reaching.forEach(({ network, from }, at) => {
      add(kindOf(network), map.hosts.map(({ node }) => ({ node, key: keyOf.lane(node.name, network.name) })).filter(({ key }) => find(key))
        .map(({ node, key }) => ({ from: keyOf.network(network.name), to: key, ...route(from.right, from.middle, edgeOf(key), laneMiddle(node.name, network.name), toHosts(at)) })));
    });
    sync(lines, paths);
    light();
  }

  /** Shows what belongs to the selection, and lets the rest step back. */
  function light() {
    const found = selected ? reach(map, selected) : matching(map);
    stage.classList.toggle('focused', Boolean(found));
    for (const item of stage.querySelectorAll('[data-key]')) item.classList.toggle('on', Boolean(found?.has(item.dataset.key)));
    for (const line of lines.children) line.classList.toggle('on', Boolean(found?.has(line.dataset.from) && found.has(line.dataset.to)));
  }

  // What is known about the selection

  const fact = (label, value, kind = '') => value && h('div', { class: 'dock-fact' }, h('dt', null, label), h('dd', { class: kind }, value));
  const used = (label, share, words) => share !== null && h('div', { class: 'dock-fact measured' }, h('dt', null, label), h('dd', null, h('span', null, words), meter(share, share > 90 ? 'warn' : '')));
  const dockOf = (name, about, entries, ...actions) => [
    h('div', { class: 'dock-name' }, h('div', { class: 'map-words' }, h('strong', null, name), h('div', { class: 'dock-about' }, about))),
    h('dl', { class: 'dock-facts' }, entries),
    h('div', { class: 'actions' }, actions, iconButton('x', t('web-map-clear'), () => choose(selected))),
  ];

  function describe() {
    const [kind, ...rest] = (selected ?? '').split(' ');
    const id = rest.join(' ');
    if (kind === 'w') {
      const one = workload(id);
      const [cpu, memory] = [cpuShare(one), memoryShare(one)];
      const route = (data.routes ?? []).find((known) => known.vmid === one.vmid);
      return dockOf(one.name, [state(status(one)), h('span', null, [one.vmid, KINDS[one.kind], one.project_id, one.node].join(' · '))], [
        used(t('kpi-cpu'), cpu, percent(cpu ?? 0)),
        used(t('memory'), memory, `${mebibytes(usage.get(one.vmid)?.memory_mib ?? 0)} / ${mebibytes(mib(one.memory))}`),
        fact(t('network'), networksOf(one).map(nameOfLane).join(', ')),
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

  new ResizeObserver(draw).observe(stage);

  const view = {
    element,
    update() {
      need('networks', 'tunnels', 'tailnet', 'routes', 'hostHealth');
      map = survey();
      const items = outsideItems();
      counts.networks.textContent = map.networks.length || '';
      counts.hosts.textContent = map.hosts.length || '';
      sync(outside, items.length ? items : h('p', { class: 'map-nothing' }, t('none')));
      sync(middle, map.networks.length ? map.networks.map(networkItem) : h('p', { class: 'map-nothing' }, t(data.networks === undefined ? 'loading' : 'networks-empty')));
      sync(hosts, map.hosts.length ? map.hosts.map(hostItem) : h('p', { class: 'map-nothing' }, t('loading')));
      // What was chosen may be gone, or belong to another project.
      if (selected && !find(selected)) {
        const one = selected.startsWith('w ') && map.all.find((known) => keyOf.workload(known.vmid) === selected);
        if (!one) selected = null;
      }
      dock.hidden = !selected;
      sync(dock, selected && h('div', { class: 'dock', key: selected }, describe()));
      draw();
      light();
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'networks', 'tunnels', 'tailnet', 'routes', 'hostHealth'] };
