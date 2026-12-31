// How everything is connected: the outside, the firewall, the networks, and every host with its workloads.

import { address, go } from '../app.js';
import { get, session } from '../api.js';
import { bars, chart, spark } from '../chart.js';
import { button, h, icon, menu, rowOf, s, segments, square, state, sync } from '../dom.js';
import { KIND_SYMBOLS, kindOf, mebibytes, ofBytes, percent, rate, status } from '../format.js';
import { t } from '../i18n.js';
import { changed, data, inScope, liveOf, need, nodes, scope, usage, workload } from '../store.js';
import { addressesOf, cpuShare, furtherActions, isRunning, isTemplate, migrate, otherHosts } from '../workload.js';

/** More than these on one host are only shown when asked for. */
const MANY = 12;
/** Workloads without a bridge either share the way of the host or have none. */
const HOST = '*host';
const NONE = '*none';
const MIB = 1024 * 1024;
const DAY = 24 * 3600 * 1000;
const FLOWS = 500;

// Where things are in the drawing, in pixels
const TOP = 30;
const OUT = { x: 0, width: 166 };
const GUARD = { x: 204, width: 170 };
const NET = { x: 424, width: 196, height: 80 };
const FRAME = { x: 682, width: 396, head: 56, row: 50, foot: 8, gap: 16 };
const WIDTH = FRAME.x + FRAME.width;

let selected = null;
let searched = '';
let shape = matchMedia('(max-width: 43.75em)').matches ? 'list' : 'map';
const expanded = new Set();
/** The last day of the workload that is selected. */
let past = { vmid: null, points: null };
/** What the firewall has decided lately. */
let flows = { at: 0, all: null };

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
};
const INTERNET = 'o internet';
const FIREWALL = 'f firewall';
const REMOTE = 'v remote';

/** Bytes per second that a workload sends and receives now. */
const trafficOf = (one) => {
  const { net_received: received = 0, net_sent: sent = 0 } = (isRunning(one) && usage.get(one.vmid)?.traffic) || {};
  return received + sent;
};
const sum = (values) => values.reduce((total, value) => total + value, 0);
const isPublished = (one) => (data.routes ?? []).some((route) => route.vmid === one.vmid);

/** Everything that is in the drawing, and what is connected to what. */
function survey() {
  const all = inScope().filter((one) => !isTemplate(one)).sort((a, b) => a.vmid - b.vmid);
  const known = new Map((data.networks ?? []).map((network) => [network.name, network]));
  const names = [...new Set([...known.keys(), ...all.flatMap(networksOf)])].filter((name) => name !== HOST && name !== NONE);
  const lanes = [...names, HOST, NONE].filter((name) => known.has(name) || all.some((one) => networksOf(one).includes(name)));
  const networks = lanes.map((name) => ({ name, about: known.get(name), members: all.filter((one) => networksOf(one).includes(name)) }));
  const own = data.hostHealth?.node ?? (nodes().length === 1 ? nodes()[0].name : null);
  const hosts = [...nodes()].sort((a, b) => (b.name === own) - (a.name === own)).map((node) => {
    // In the order of their networks, so that the lines cross less.
    const here = all.filter((one) => one.node === node.name).sort((a, b) => lanes.indexOf(networksOf(a)[0]) - lanes.indexOf(networksOf(b)[0]) || a.vmid - b.vmid);
    return { node, here };
  });
  const ways = (data.tunnels ?? []).map((tunnel) => ({ name: tunnel.name, kind: 'WireGuard', isActive: tunnel.active, address: tunnel.address, count: tunnel.peers.length, error: tunnel.error }));
  if (data.tailnet) ways.push({ name: 'Tailscale', kind: data.tailnet.tailnet ?? 'VPN', isActive: data.tailnet.state === 'Running', address: data.tailnet.addresses?.[0], count: data.tailnet.peers_total ?? 0 });
  return { all, networks, hosts, ways };
}

/** Keys of everything on the way of what is `key`. */
function reach(map, key) {
  const found = new Set([key]);
  const [kind, ...rest] = key.split(' ');
  const id = rest.join(' ');
  const addWorkload = (one) => {
    found.add(keyOf.workload(one.vmid)).add(keyOf.host(one.node));
    for (const name of networksOf(one)) {
      found.add(keyOf.network(name));
      if (name !== NONE) found.add(FIREWALL).add(INTERNET);
    }
  };
  if (kind === 'w') map.all.filter((one) => String(one.vmid) === id).forEach(addWorkload);
  if (kind === 'n') map.networks.find((one) => one.name === id)?.members.forEach(addWorkload);
  if (kind === 'h') map.all.filter((one) => one.node === id).forEach(addWorkload);
  // From the outside, the way leads to what has been published.
  if (kind === 'o' || kind === 'f') {
    found.add(FIREWALL).add(INTERNET);
    map.all.filter(isPublished).forEach(addWorkload);
  }
  if (kind === 'v') found.add(FIREWALL);
  if (kind === 'n') found.add(keyOf.network(id));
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
const conditionOf = (node) => (node.online === false ? ['err', t('node-offline')] : node.maintenance_mode ? ['warn', t('node-maintenance')] : node.standby ? ['muted', t('node-standby')] : node.witness ? ['ok', t('node-witness')] : ['ok', t('node-online')]);

function segmentOf(about) {
  const { segment } = about ?? {};
  if (!segment) return t('network-other');
  return { internal: t('segment-internal'), uplink: `${t('segment-uplink')}, ${segment.interface}`, vlan: `VLAN ${segment.vlan}, ${segment.interface}`, vxlan: `VXLAN ${segment.vni}` }[segment.type];
}

/** How thick a line is for so many bytes per second. */
const widthOf = (traffic) => (traffic >= 5e6 ? 7 : traffic >= 1e6 ? 4.5 : traffic >= 2e5 ? 3 : traffic >= 2e4 ? 2 : 1.5);
const curve = (x1, y1, x2, y2) => `M${x1} ${y1}C${(x1 + x2) / 2} ${y1} ${(x1 + x2) / 2} ${y2} ${x2} ${y2}`;

/** Decisions of the last day, and whether there were more than the server keeps. */
function blocked() {
  if (!flows.all) return null;
  const since = Date.now() - DAY;
  const count = flows.all.filter((flow) => flow.verdict === 'drop' && Date.parse(flow.timestamp_utc) >= since).length;
  return `${count}${flows.all.length >= FLOWS && count ? '+' : ''}`;
}

function build() {
  // On a phone the field at the top has no room.
  const field = h('input', { type: 'search', class: 'field only-phone', placeholder: t('web-search'), 'aria-label': t('web-search'), value: scope.search, oninput: () => {
    scope.search = field.value;
    changed();
  } });
  const title = h('h1', { tabindex: '-1' }, t('web-tab-topology'));
  const draw = h('div', { class: 'draw' });
  const legend = h('div', { class: 'legend' });
  const drawing = h('div', { class: 'line-list' }, h('div', { class: 'draw-scroll', tabindex: '0', role: 'group', 'aria-label': t('web-map') }, draw), legend);
  const listing = h('div', { class: 'line-list', hidden: true });
  const shapes = segments(t('web-map'), [['map', t('web-map-drawing')], ['list', t('web-map-list')]], () => shape, (wanted) => {
    shape = wanted;
    view.update();
  });
  const chosenName = h('h2');
  const traffic = chart({ label: t('web-traffic'), about: t('web-last-day'), show: rate });
  // The chart stays, and what is around it is built again.
  const chosenTop = h('div');
  const chosenActions = h('div', { class: 'kv-actions' });
  const chosenBody = h('div', { class: 'card' }, chosenTop, traffic.element, chosenActions);
  const networkBars = h('div', { class: 'card' });
  const loads = h('div', { class: 'card' });
  const element = h('div', { class: 'view' },
    h('header', { class: 'page-head' }, h('div', { class: 'page-name' }, title, h('p', { class: 'page-about' }, t('web-topology-hint'))), h('div', { class: 'filters' }, field)),
    h('section', null, h('div', { class: 'section-head' }, h('h2', null, t('web-map')), shapes), drawing, listing),
    h('div', { class: 'picked' },
      h('section', { 'aria-live': 'polite' }, h('div', { class: 'section-head' }, chosenName), chosenBody),
      h('div', null,
        h('section', null, h('div', { class: 'section-head' }, h('h2', null, t('web-map-traffic'), h('small', null, t('web-now')))), networkBars),
        h('section', null, h('div', { class: 'section-head' }, h('h2', null, t('web-map-load'), h('small', null, t('memory')))), loads))));
  let map = survey();

  const choose = (key) => {
    selected = selected === key ? null : key;
    view.update();
  };
  element.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && selected) choose(selected);
  });

  async function loadPast(vmid) {
    const mine = { vmid, points: null };
    past = mine;
    const answer = await get(['workloads', vmid, 'history'], { range: 'day' }).catch(() => null);
    mine.points = (answer?.points ?? []).map((point) => ({ at: point.at * 1000, value: (point.net_received ?? 0) + (point.net_sent ?? 0) }));
    if (mine === past) view.update();
  }

  async function loadFlows() {
    flows.at = Date.now();
    const all = await get(['network', 'flows'], { limit: FLOWS }).catch(() => null);
    flows = { at: Date.now(), all };
    view.update();
  }

  /** Puts something at its place in the drawing. `y` is its middle. */
  const at = (item, x, y, width, height) => {
    Object.assign(item.style, { left: `${x}px`, top: `${y - height / 2}px`, width: `${width}px`, height: `${height}px` });
    return item;
  };

  const node = (key, symbol, name, lines, tone) => h('button', { type: 'button', key, class: 'node', 'data-key': key, 'aria-pressed': String(selected === key), onclick: () => choose(key) },
    h('strong', null, icon(symbol), h('span', null, name)), lines.filter(Boolean).map((line) => h('span', { class: tone === 'err' ? 'err-text' : null }, line)));

  const spot = (one) => {
    const [tone, text] = status(one);
    const cpu = cpuShare(one);
    const key = keyOf.workload(one.vmid);
    const line = (liveOf.get(one.vmid) ?? []).map((point) => ({ at: point.at, value: Math.min(100, point.cpu / one.vcpus) }));
    return h('button', { type: 'button', key, class: 'spot', 'data-key': key, 'aria-pressed': String(selected === key), onclick: () => choose(key) },
      square(KIND_SYMBOLS[one.kind]),
      h('span', { class: 'spot-words' }, h('strong', null, h('span', null, one.name), isPublished(one) && h('span', { title: t('web-map-from-internet') }, icon('globe'))), h('span', null, kindOf(one))),
      h('span', { class: 'spot-use' }, cpu !== null && [spark(line, { most: 100 }), percent(cpu)]),
      state([tone, text]));
  };

  /** The drawing: where everything is, and the lines between them. */
  function plot(found) {
    const rows = new Map();
    const frames = [];
    let y = TOP;
    for (const { node: host, here } of map.hosts) {
      const isShort = here.length > MANY + 2 && !expanded.has(host.name) && !scope.search;
      const shown = isShort ? here.slice(0, MANY) : here;
      const height = FRAME.head + (shown.length + (isShort ? 1 : 0)) * FRAME.row + FRAME.foot;
      shown.forEach((one, row) => rows.set(one.vmid, y + FRAME.head + FRAME.row / 2 - 3 + row * FRAME.row));
      // What is not shown hangs at the row that says so.
      here.slice(shown.length).forEach((one) => rows.set(one.vmid, y + FRAME.head + FRAME.row / 2 - 3 + shown.length * FRAME.row));
      frames.push({ host, shown, rest: here.length - shown.length, y, height });
      y += height + FRAME.gap;
    }
    const lowest = y - FRAME.gap;

    // A network is beside its workloads, and below the one before it.
    const places = map.networks.map((network, order) => {
      const ys = network.members.map((one) => rows.get(one.vmid)).filter(Number.isFinite);
      return { ...network, order, y: ys.length ? sum(ys) / ys.length : Infinity };
    }).sort((a, b) => a.y - b.y || a.order - b.order);
    let free = TOP + NET.height / 2;
    for (const place of places) {
      place.y = Math.round(Math.max(Number.isFinite(place.y) ? place.y : free, free));
      free = place.y + NET.height + 14;
    }
    const open = places.filter((place) => place.name !== NONE);
    const hasWays = map.ways.length > 0;
    const middle = Math.max(open.length ? Math.round(sum(open.map((place) => place.y)) / open.length) : TOP + 60, TOP + (hasWays ? 154 : 44));
    const height = Math.max(lowest, free - 14 - NET.height / 2 + NET.height / 2, middle + 44) + 12;

    const parts = [];
    const links = [];
    const link = (from, to, d, width, isOff = false) => {
      const isOn = Boolean(found?.has(from) && found.has(to));
      links.push(s('path', { class: `link${isOn ? ' on' : ''}${isOff ? ' off' : ''}`, d, 'stroke-width': width }));
    };
    const caption = (key, x) => {
      const one = h('span', { class: 'draw-cap', key: `cap ${key}`, 'aria-hidden': 'true' }, t(key));
      one.style.left = `${x}px`;
      return one;
    };
    parts.push(caption('web-map-outside', OUT.x), caption('web-map-guard', GUARD.x), caption('networks', NET.x), caption('web-map-hosts', FRAME.x));

    const whole = sum(map.all.map(trafficOf));
    const published = new Set((data.routes ?? []).map((route) => route.vmid)).size;
    const down = sum(map.all.map((one) => (isRunning(one) && usage.get(one.vmid)?.traffic?.net_received) || 0));
    const stopped = blocked();
    parts.push(at(node(INTERNET, 'globe', t('web-map-internet'), [t('web-map-down', { size: rate(down) }), t('web-map-up', { size: rate(Math.max(0, whole - down)) })]), OUT.x, middle, OUT.width, 84));
    parts.push(at(node(FIREWALL, 'shield-check', t('firewall'), [t('web-map-published-count', { count: published }), stopped !== null && t('web-map-blocked', { count: stopped })]), GUARD.x, middle, GUARD.width, 84));
    link(INTERNET, FIREWALL, curve(OUT.x + OUT.width, middle, GUARD.x, middle), widthOf(whole) + 1);
    if (hasWays) {
      const devices = sum(map.ways.map((way) => way.count));
      const broken = map.ways.filter((way) => !way.isActive);
      parts.push(at(node(REMOTE, 'lock', t('web-map-remote'), [t('web-map-devices-known', { count: devices }), broken.length ? t('web-map-ways-broken', { names: broken.map((way) => way.name).join(', ') }) : map.ways.map((way) => way.name).join(', ')], broken.length ? 'err' : ''), OUT.x, middle - 112, OUT.width, 80));
      link(REMOTE, FIREWALL, curve(OUT.x + OUT.width, middle - 112, GUARD.x, middle - 22), 2);
    }

    places.forEach((place) => {
      const key = keyOf.network(place.name);
      const used = sum(place.members.map(trafficOf));
      const isBroken = place.about && !place.about.active;
      const about = place.name === HOST ? t('web-map-shared-about') : place.name === NONE ? t('web-map-isolated-about') : place.about?.address ?? segmentOf(place.about);
      const count = t('web-workloads-count', { count: place.members.length });
      parts.push(at(node(key, place.name === NONE ? 'lock' : 'network', nameOfLane(place.name), [about, isBroken ? t('web-inactive') : place.name === NONE ? count : `${count}, ${rate(used)}`], isBroken ? 'err' : ''), NET.x, place.y, NET.width, NET.height));
      if (place.name !== NONE) link(FIREWALL, key, curve(GUARD.x + GUARD.width, middle + (place.y < middle ? -7 : place.y > middle ? 7 : 0), NET.x, place.y), widthOf(used), Boolean(isBroken));
      const spread = Math.min(11, (NET.height - 20) / Math.max(1, place.members.length - 1));
      place.members.forEach((one, order) => {
        const to = rows.get(one.vmid);
        if (!Number.isFinite(to)) return;
        link(key, keyOf.workload(one.vmid), curve(NET.x + NET.width, place.y + (order - (place.members.length - 1) / 2) * spread, FRAME.x + 8, to), isRunning(one) ? widthOf(trafficOf(one)) : 1.5, one.status !== 'running');
      });
    });

    for (const { host, shown, rest, y: top, height: tall } of frames) {
      const key = keyOf.host(host.name);
      const isOnline = host.online !== false;
      const frame = h('div', { class: 'frame', key: `frame ${host.name}` },
        h('button', { type: 'button', key, class: 'frame-head', 'data-key': key, 'aria-pressed': String(selected === key), onclick: () => choose(key) },
          h('strong', null, host.name), state(conditionOf(host)),
          isOnline && h('span', { class: 'frame-fig' }, h('span', null, `${t('web-processor')} `, h('b', null, percent(host.cpu_usage_pct))), h('span', null, `${t('memory')} `, h('b', null, ofBytes(host.memory_used_mib * MIB, host.memory_total_mib * MIB))))),
        shown.map(spot),
        rest > 0 && h('button', { type: 'button', key: 'more', class: 'spot more', onclick: () => {
          expanded.add(host.name);
          view.update();
        } }, t('web-map-more', { count: rest })),
        !shown.length && h('p', { class: 'empty', key: 'empty' }, t('web-host-empty')));
      Object.assign(frame.style, { left: `${FRAME.x}px`, top: `${top}px`, width: `${FRAME.width}px`, height: `${Math.max(tall, FRAME.head + FRAME.row)}px` });
      parts.push(frame);
    }

    draw.style.height = `${height}px`;
    draw.classList.toggle('focused', Boolean(found));
    sync(draw, s('svg', { viewBox: `0 0 ${WIDTH} ${height}`, 'aria-hidden': 'true' }, links), parts);
    for (const item of draw.querySelectorAll('[data-key]')) item.classList.toggle('on', Boolean(found?.has(item.dataset.key)));
  }

  /** The same as a list, for a narrow screen and for those who read it. */
  function listed(found) {
    const members = (all) => h('div', { class: 'net-members' }, all.map((one) => h('a', { class: `chip${found?.has(keyOf.workload(one.vmid)) ? ' here' : ''}`, href: address('workload', one.vmid) }, one.name, isPublished(one) && icon('globe'))));
    return [
      ...map.networks.map((network) => {
        const isBroken = network.about && !network.about.active;
        const about = network.name === HOST ? t('web-map-shared-about') : network.name === NONE ? t('web-map-isolated-about') : [network.about?.address ?? segmentOf(network.about), network.about?.nat && 'NAT', network.about?.dhcp && 'DHCP'].filter(Boolean).join(', ');
        return rowOf(network.name === NONE ? 'lock' : 'network', [h('span', null, nameOfLane(network.name)), isBroken && state(['err', t('web-inactive')])], [about, network.members.length > 0 && members(network.members)],
          h('span', { class: 'figure' }, rate(sum(network.members.map(trafficOf)))));
      }),
      ...map.ways.map((way) => rowOf('lock', [h('span', null, way.name), state([way.isActive ? 'ok' : 'err', t(way.isActive ? 'web-active' : 'web-inactive')])], [[way.kind, way.address, t('web-map-devices', { count: way.count })].filter(Boolean).join(', ')],
        h('a', { class: 'btn', href: address('network', 'vpn') }, t('web-vpn')))),
    ];
  }

  // What is known about the selection

  const fact = (label, value) => value !== null && value !== undefined && value !== false && value !== '' && h('div', null, h('dt', null, label), h('dd', null, value));
  const wayTo = (steps, last) => h('div', { class: 'way' }, steps.filter(Boolean).map((step, order) => [order > 0 && icon('chevron-right'), h('span', { class: `chip${step === last ? ' here' : ''}` }, step)]));
  const fromOutside = [t('web-map-internet'), t('firewall')];

  function describe() {
    const [kind, ...rest] = (selected ?? '').split(' ');
    const id = rest.join(' ');
    traffic.element.hidden = kind !== 'w';
    if (kind === 'w') {
      const one = workload(id);
      const [first] = networksOf(one);
      const route = (data.routes ?? []).find((known) => known.vmid === one.vmid);
      if (past.vmid !== one.vmid) loadPast(one.vmid);
      const now = isRunning(one) ? [{ at: Date.now(), value: trafficOf(one) }] : [];
      traffic.update([...(past.vmid === one.vmid ? past.points ?? [] : []), ...now], t(past.points ? 'history-empty' : 'loading'));
      return [`${t('web-map-chosen')}: ${one.name}`, kindOf(one), [
        wayTo([...(first === NONE ? [] : fromOutside), nameOfLane(first), one.node, one.name], one.name),
        h('dl', { class: 'kv' },
          fact(t('state'), state(status(one))),
          fact(t('address'), addressesOf(one)[0] ?? t('none')),
          fact(t('web-map-published'), route && (route.domain ?? `Tailscale :${route.tailnet?.port}`)),
          fact(t('web-map-port'), route && (route.https ? t('web-map-port-safe', { port: route.port }) : String(route.port))),
          fact(t('web-traffic-now'), isRunning(one) && rate(trafficOf(one)))),
      ], [
        h('a', { class: 'btn btn-main', key: `open ${one.vmid}`, href: address('workload', one.vmid) }, t('web-open')),
        session.canOperate && isRunning(one) && button(t('console'), () => go(['workload', one.vmid, 'console'], { connect: true }), { symbol: 'terminal', title: one.name }),
        session.canOperate && nodes().length > 1 && button(t('web-map-move'), () => migrate(one), { symbol: 'arrow-right-left', title: one.name, disabled: !otherHosts(one).length }),
        session.canOperate && menu(`${t('web-more')}: ${one.name}`, () => furtherActions(one, () => go(['workload', one.vmid])), { kind: 'btn btn-icon' }),
      ]];
    }
    if (kind === 'n') {
      const { about, members } = map.networks.find((one) => one.name === id);
      const plain = id === HOST ? t('web-map-shared-about') : id === NONE ? t('web-map-isolated-about') : about?.description || segmentOf(about);
      return [`${t('web-map-chosen')}: ${nameOfLane(id)}`, plain, [
        wayTo([...(id === NONE ? [] : fromOutside), nameOfLane(id)], nameOfLane(id)),
        h('dl', { class: 'kv' },
          about && fact(t('state'), state([about.active ? 'ok' : 'err', t(about.active ? 'web-active' : 'web-inactive')])),
          about && fact(t('segment'), segmentOf(about)),
          about && fact(t('address'), about.address ?? t('web-no-address')),
          fact('DHCP', about?.dhcp && String(about.leases?.length ?? 0)),
          fact('NAT', about?.nat && t('yes')),
          fact(t('workloads'), String(members.length)),
          fact(t('web-traffic-now'), rate(sum(members.map(trafficOf)))),
          fact(t('web-map-problem'), about?.error && h('span', { class: 'err-text' }, about.error))),
      ], [h('a', { class: 'btn', key: 'networks', href: address('network') }, t('networks'))]];
    }
    if (kind === 'h') {
      const { node: host, here } = map.hosts.find((one) => one.node.name === id);
      const isOnline = host.online !== false;
      return [`${t('web-map-chosen')}: ${id}`, t('node'), [
        h('dl', { class: 'kv' },
          fact(t('state'), state(conditionOf(host))),
          isOnline && fact(t('web-processor'), percent(host.cpu_usage_pct)),
          isOnline && fact(t('memory'), ofBytes(host.memory_used_mib * MIB, host.memory_total_mib * MIB)),
          Number.isFinite(host.smart_health_pct) && fact(t('web-disk-health'), percent(host.smart_health_pct)),
          fact(t('workloads'), t('web-running-of', { running: here.filter(isRunning).length, all: here.length })),
          fact(t('web-traffic-now'), rate(sum(here.map(trafficOf))))),
      ], [h('a', { class: 'btn', key: 'host', href: address('settings', 'server') }, t('web-map-host-page'))]];
    }
    if (kind === 'o' || kind === 'f') {
      const open = (data.routes ?? []).map((route) => [route, workload(route.vmid)]).filter(([, one]) => one && map.all.includes(one));
      return [`${t('web-map-chosen')}: ${t(kind === 'o' ? 'web-map-internet' : 'firewall')}`, t('web-map-outside-about'), [
        h('dl', { class: 'kv' },
          fact(t('web-map-published-services'), String(open.length)),
          fact(t('web-map-blocked-day'), blocked()),
          fact(t('web-traffic-now'), rate(sum(map.all.map(trafficOf))))),
        open.length > 0 && h('div', { class: 'net-members' }, open.map(([route, one]) => h('a', { class: 'chip', href: address('workload', one.vmid) }, icon('globe'), `${route.domain ?? `Tailscale :${route.tailnet?.port}`}, ${one.name}`))),
      ], [h('a', { class: 'btn', key: 'routes', href: address('network', 'routes') }, t('routes'))]];
    }
    if (kind === 'v') {
      return [`${t('web-map-chosen')}: ${t('web-map-remote')}`, t('web-map-management-about'), [
        h('dl', { class: 'kv' }, map.ways.map((way) => fact(way.name, [state([way.isActive ? 'ok' : 'err', t(way.isActive ? 'web-active' : 'web-inactive')]), h('div', { class: 'detail' }, [way.address, t('web-map-devices', { count: way.count })].filter(Boolean).join(', '))]))),
      ], [h('a', { class: 'btn', key: 'vpn', href: address('network', 'vpn') }, t('web-vpn'))]];
    }
    return [t('web-map-none'), '', [h('p', { class: 'hint' }, t('web-topology-hint'))], []];
  }

  /** The memory of a host as one bar. Each running workload has a part as wide as what it uses. */
  function memoryOf({ node: host, here }) {
    const whole = host.memory_total_mib;
    if (!whole || host.online === false) return null;
    const parts = here.filter(isRunning).map((one) => [one, usage.get(one.vmid)?.memory_mib ?? 0]).filter(([, used]) => used > 0).sort((a, b) => b[1] - a[1]);
    const known = sum(parts.map(([, used]) => used));
    const other = Math.max(0, host.memory_used_mib - known);
    const free = Math.max(0, whole - Math.max(host.memory_used_mib, known));
    const wide = (part, used) => {
      part.style.flexBasis = `${((used / whole) * 100).toFixed(2)}%`;
      return part;
    };
    const words = (name, used) => h('span', null, h('b', null, name), h('i', null, mebibytes(used)));
    const others = t(scope.project ? 'web-memory-others' : 'web-memory-system');
    return h('div', { class: 'host-load', key: host.name },
      h('div', { class: 'caption' }, h('span', null, host.name), h('span', null, h('strong', null, mebibytes(Math.max(host.memory_used_mib, known))), ` ${t('web-memory-used')}, `, t('web-memory-free', { size: mebibytes(free) }))),
      h('div', { class: 'memory', role: 'group', 'aria-label': t('web-memory-of', { host: host.name }) },
        parts.map(([one, used]) => wide(h('a', { class: 'block', key: one.vmid, href: address('workload', one.vmid), title: `${one.name}: ${mebibytes(used)}` }, words(one.name, used)), used)),
        other > 0 && wide(h('span', { class: 'block rest', key: 'rest', title: `${others}: ${mebibytes(other)}` }, words(others, other)), other),
        h('span', { class: 'memory-free', key: 'free' })));
  }

  const view = {
    element,
    update() {
      need('networks', 'tunnels', 'tailnet', 'routes', 'hostHealth');
      if (Date.now() - flows.at > 60000) loadFlows();
      map = survey();
      if (field.value !== scope.search) field.value = scope.search;
      // What is looked for takes the place of what was chosen.
      if (searched !== scope.search) {
        searched = scope.search;
        if (searched) selected = null;
      }
      // What was chosen may be gone, or belong to another project.
      const keys = new Set([INTERNET, FIREWALL, map.ways.length > 0 && REMOTE, ...map.all.map((one) => keyOf.workload(one.vmid)), ...map.networks.map((one) => keyOf.network(one.name)), ...map.hosts.map((one) => keyOf.host(one.node.name))]);
      if (selected && !keys.has(selected)) selected = null;
      const found = selected ? reach(map, selected) : matching(map);

      const bridges = map.networks.filter((network) => network.name !== HOST && network.name !== NONE).length;
      title.textContent = data.workloads && data.cluster ? t('web-topology-verdict', { workloads: map.all.length, hosts: map.hosts.length, networks: bridges }) : t('web-tab-topology');
      drawing.hidden = shape !== 'map';
      listing.hidden = shape !== 'list';
      if (shape === 'map') {
        if (map.hosts.length) plot(found);
        else sync(draw, h('p', { class: 'empty', key: 'nothing' }, t('loading')));
        sync(legend,
          h('span', null, h('i', { class: 'chosen thin' }), t('web-map-legend-chosen')),
          h('span', null, h('i', { class: 'thick' }), t('web-map-legend-much')),
          h('span', null, h('i', { class: 'thin' }), t('web-map-legend-little')),
          h('span', null, h('i', { class: 'dotted' }), t('web-map-legend-off')),
          h('span', null, icon('globe'), t('web-map-from-internet')),
          h('span', null, t('web-map-legend-about')));
      } else {
        sync(listing, listed(found), !map.networks.length && !map.ways.length && h('p', { class: 'empty' }, t(data.networks === undefined ? 'loading' : 'networks-empty')));
      }

      const [name, about, body, actions] = describe();
      sync(chosenName, name, about && h('small', null, about));
      sync(chosenTop, body);
      chosenActions.hidden = !actions.some(Boolean);
      sync(chosenActions, actions);
      sync(networkBars, map.networks.length
        ? bars(t('web-map-traffic'), (() => {
          const used = map.networks.map((network) => [network, sum(network.members.map(trafficOf))]).sort((a, b) => b[1] - a[1]);
          const most = Math.max(1, ...used.map(([, traffic]) => traffic));
          return used.map(([network, traffic]) => ({ name: nameOfLane(network.name), share: (traffic / most) * 100, value: rate(traffic) }));
        })())
        : h('p', { class: 'hint' }, t(data.networks === undefined ? 'loading' : 'networks-empty')));
      const maps = map.hosts.map(memoryOf).filter(Boolean);
      sync(loads, maps.length ? maps : h('p', { class: 'hint' }, t('loading')));
    },
  };
  return view;
}

export default { build, topics: ['workloads', 'cluster', 'networks', 'tunnels', 'tailnet', 'routes', 'hostHealth'] };
