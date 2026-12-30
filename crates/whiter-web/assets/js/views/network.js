// Networks, the ways into them, published services, and tokens for programs.

import { call, get, session } from '../api.js';
import { address } from '../app.js';
import { bars, chart, columns } from '../chart.js';
import { button, h, heading, list, menu, rowOf, square, sync, tile, tileNote } from '../dom.js';
import { optional, parts } from '../form.js';
import { bytes, rate, time } from '../format.js';
import { t } from '../i18n.js';
import { data, inScope, nodes, scope, usage, workload } from '../store.js';
import { ask, operate, reveal } from '../work.js';
import { isRunning, isTemplate } from '../workload.js';
import { projectOptions } from './create.js';
import { counted, drop, nothing, problem, removal, tabbed, titled as line } from './tabbed.js';

function addNetwork() {
  const is = (...types) => (values) => types.includes(values.type);
  const hasDhcp = (values) => values.dhcp;
  ask({
    title: t('network-add'),
    submit: t('save'),
    fields: [
      { name: 'name', label: t('name'), placeholder: 'vmbr1' },
      { name: 'description', label: t('description'), optional: true },
      { name: 'project', type: 'select', label: t('project'), options: [['', t('all-projects')], ...projectOptions()], optional: true },
      { name: 'type', type: 'pills', label: t('segment'), options: [['internal', t('segment-internal')], ['uplink', t('segment-uplink')], ['vlan', 'VLAN'], ['vxlan', 'VXLAN']] },
      { name: 'interface', label: t('interface'), placeholder: 'eno1', mono: true, when: is('uplink', 'vlan') },
      { name: 'vlan', type: 'number', label: 'VLAN', min: 1, max: 4094, when: is('vlan') },
      { name: 'vni', type: 'number', label: 'VNI', min: 1, max: 16777215, when: is('vxlan') },
      { name: 'local', label: t('vxlan-local'), placeholder: '10.0.0.1', mono: true, when: is('vxlan') },
      { name: 'peers', label: t('vxlan-peers'), placeholder: '10.0.0.2, 10.0.0.3', mono: true, when: is('vxlan') },
      { name: 'address', label: t('host-address'), hint: t('host-address-hint'), placeholder: '10.10.0.1/24', mono: true, optional: true },
      { name: 'nat', type: 'toggle', label: 'NAT', hint: t('nat-hint') },
      { name: 'dhcp', type: 'toggle', label: t('dhcp'), hint: t('dhcp-hint') },
      { name: 'first', label: t('dhcp-first'), hint: t('dhcp-range-hint'), placeholder: '10.10.0.100', mono: true, optional: true, when: hasDhcp },
      { name: 'last', label: t('dhcp-last'), placeholder: '10.10.0.199', mono: true, optional: true, when: hasDhcp },
      { name: 'aware', type: 'toggle', label: t('vlan-aware') },
      { name: 'mtu', type: 'number', label: 'MTU', placeholder: t('automatic'), min: 576, max: 65535, optional: true },
    ],
    run(values, dialog) {
      const { type } = values;
      const segment = {
        internal: { type },
        uplink: { type, interface: values.interface },
        vlan: { type, interface: values.interface, vlan: values.vlan },
        vxlan: { type, vni: values.vni, local: values.local, peers: parts(values.peers) },
      }[type];
      const body = {
        project_id: optional(values.project),
        description: values.description,
        segment,
        vlan_aware: values.aware,
        address: optional(values.address),
        nat: values.nat,
        dhcp: values.dhcp ? { first: optional(values.first), last: optional(values.last) } : null,
        mtu: optional(values.mtu),
      };
      return operate(`${t('network-add')}: ${values.name}`, () => call('PUT', ['networks', values.name], { body }), { dialog, topics: ['networks'] });
    },
  });
}

/** How many workloads of the chosen project are connected to a network. */
function membersOf(name) {
  const bridges = (one) => [...(one.vm?.nics ?? []).map(({ network }) => network.mode === 'bridge' && network.bridge), ...(one.container?.nics ?? []).map((nic) => nic.bridge)];
  return inScope().filter((one) => !isTemplate(one) && bridges(one).includes(name)).length;
}

function networkRow(network) {
  const { segment } = network;
  const kinds = { internal: t('segment-internal'), uplink: `${t('segment-uplink')} ${segment.interface}`, vlan: `VLAN ${segment.vlan}, ${segment.interface}`, vxlan: `VXLAN ${segment.vni}` };
  const about = [network.address ?? t('web-no-address'), kinds[segment.type], network.dhcp && t('dhcp-leases', { count: network.leases?.length ?? 0 }), network.vlan_aware && t('vlan-aware'), network.project_id ?? t('all-projects')].filter(Boolean).join(', ');
  return rowOf(square('network', network.active ? '' : 'err'), line(network.active ? 'ok' : 'err', network.name, !network.active && t('web-inactive')), [about, network.description && h('div', { class: 'detail' }, network.description), problem(network.error)],
    h('span', { class: 'figure fig-count' }, t('web-workloads-count', { count: membersOf(network.name) })),
    h('span', { class: 'figure fig-when' }, t(network.nat ? 'web-network-out' : 'web-network-closed')),
    session.isAdmin && removal(network.name, ['networks', network.name], ['networks']));
}

function putTunnel(name, { address, listen_port: port, mtu = null, peers }, label, dialog) {
  return operate(label, () => call('PUT', ['wireguard', name], { body: { address, listen_port: port, mtu, peers } }), { dialog, topics: ['tunnels'] });
}

/** The first address of the tunnel that no device has. */
function freeAddress(tunnel) {
  const [address, length] = tunnel.address.split('/');
  const start = address.slice(0, address.lastIndexOf('.') + 1);
  if (!start || Number(length) > 24) return '';
  const used = [address, ...tunnel.peers.flatMap((peer) => peer.allowed_ips.map((range) => range.split('/')[0]))];
  for (let last = 2; last < 255; last += 1) if (!used.includes(start + last)) return `${start}${last}/32`;
  return '';
}

const peerFields = (isOptional, address = '') => [
  { name: 'peer', label: t('peer-name'), placeholder: 'phone', optional: isOptional },
  { name: 'key', label: t('peer-key'), hint: isOptional ? t('peer-key-hint') : null, mono: true, optional: isOptional, check: (key, values) => (values.peer && !key ? t('field-required') : '') },
  { name: 'allowed', label: t('peer-networks'), hint: t('web-peer-address'), value: address, placeholder: '10.99.0.2/32', mono: true, optional: isOptional, check: (allowed, values) => (values.peer && !allowed ? t('field-required') : '') },
  { name: 'endpoint', label: t('peer-endpoint'), placeholder: 'vpn.example.com:51820', mono: true, optional: true },
];

const peerOf = (values) => ({ name: values.peer, public_key: values.key, endpoint: optional(values.endpoint), allowed_ips: parts(values.allowed), keepalive_secs: 25 });

function addTunnel() {
  ask({
    title: t('tunnel-add'),
    note: t('tunnel-note'),
    submit: t('save'),
    fields: [
      { name: 'name', label: t('name'), value: 'wg0' },
      { name: 'address', label: t('address'), value: '10.99.0.1/24', mono: true },
      { name: 'port', type: 'number', label: t('port'), value: 51820, min: 1, max: 65535 },
      ...peerFields(true),
    ],
    run: (values, dialog) => putTunnel(values.name, { address: values.address, listen_port: values.port, peers: values.peer ? [peerOf(values)] : [] }, `${t('tunnel-add')}: ${values.name}`, dialog),
  });
}

function addPeer(tunnel) {
  ask({
    title: `${tunnel.name}: ${t('web-peer-add')}`,
    note: t('web-peer-note', { key: tunnel.public_key, port: tunnel.listen_port }),
    submit: t('save'),
    fields: peerFields(false, freeAddress(tunnel)),
    run: (values, dialog) => putTunnel(tunnel.name, { ...tunnel, peers: [...tunnel.peers, peerOf(values)] }, `${t('web-peer-add')}: ${values.peer}`, dialog),
  });
}

function dropPeer(tunnel, peer) {
  const label = t('remove-title', { name: peer.name });
  ask({ title: label, note: t('remove-note'), submit: t('remove'), danger: true, run: (_, dialog) => putTunnel(tunnel.name, { ...tunnel, peers: tunnel.peers.filter((one) => one.name !== peer.name) }, label, dialog) });
}

function tunnelRows(tunnel) {
  const copy = () => navigator.clipboard?.writeText(tunnel.public_key).catch(() => {});
  const own = rowOf(square('lock', tunnel.active ? '' : 'err'), line(tunnel.active ? 'ok' : 'err', tunnel.name, t(tunnel.active ? 'web-active' : 'web-inactive')), [`${tunnel.address}, UDP ${tunnel.listen_port}`, h('div', { class: 'mono detail' }, tunnel.public_key), problem(tunnel.error)],
    button(t('web-peer-add'), () => addPeer(tunnel), { symbol: 'plus' }),
    menu(`${t('web-more')}: ${tunnel.name}`, () => [
      window.isSecureContext && { label: t('copy-public-key'), symbol: 'copy', run: copy },
      { label: t('remove'), symbol: 'trash-2', danger: true, run: () => drop(tunnel.name, ['wireguard', tunnel.name], ['tunnels'], t('web-tunnel-remove-note')) },
    ]));
  const peers = tunnel.peers.map((peer) => {
    const known = tunnel.status.find((one) => one.name === peer.name);
    // Seconds since 1970, not milliseconds.
    const seen = known?.last_handshake && known.last_handshake * 1000;
    const isRecent = seen && Date.now() - seen < 180000;
    const about = [peer.allowed_ips.join(', '), seen ? t('web-last-seen', { time: time(seen) }) : t('web-never-seen'), known && seen && `${bytes(known.received_bytes)} / ${bytes(known.sent_bytes)}`].filter(Boolean).join(', ');
    const device = rowOf('monitor', line(isRecent ? 'ok' : 'muted', peer.name, t(isRecent ? 'connected' : 'web-not-connected')), about, button(t('remove'), () => dropPeer(tunnel, peer), { kind: 'btn btn-ghost' }));
    device.classList.add('indent');
    return device;
  });
  return [own, peers];
}

function joinTailnet() {
  ask({
    title: `Tailscale: ${t('tailnet-join')}`,
    note: t('web-tailnet-note'),
    submit: t('save'),
    fields: [
      { name: 'key', type: 'password', label: t('tailscale-key'), placeholder: 'tskey-auth-...', optional: true },
      { name: 'server', label: t('login-server'), hint: t('login-server-hint'), placeholder: 'https://headscale.example.com', optional: true },
      { name: 'hostname', label: t('host-name'), optional: true },
      { name: 'dns', type: 'toggle', label: 'MagicDNS', value: true },
      { name: 'routes', type: 'toggle', label: t('accept-routes') },
      { name: 'advertise', label: t('advertise-routes'), placeholder: '10.0.0.0/24', mono: true, optional: true },
      { name: 'exit', type: 'toggle', label: t('exit-node') },
      { name: 'ssh', type: 'toggle', label: 'Tailscale SSH' },
    ],
    run(values, dialog) {
      const body = {
        auth_key: optional(values.key),
        login_server: optional(values.server),
        hostname: optional(values.hostname),
        accept_dns: values.dns,
        accept_routes: values.routes,
        advertise_routes: parts(values.advertise),
        advertise_exit_node: values.exit,
        ssh: values.ssh,
      };
      return operate(`Tailscale: ${t('tailnet-join')}`, () => call('PUT', ['tailscale'], { body }), { dialog, topics: ['tailnet'] });
    },
  });
}

function tailnetRow(status) {
  const isJoined = status.state === 'Running';
  const about = [status.dns_name, ...(status.addresses ?? []), status.tailnet].filter(Boolean).join(', ');
  return rowOf('waypoints', line(isJoined ? 'ok' : 'warn', nodes().length === 1 ? nodes()[0].name : location.hostname, isJoined ? t('connected') : status.state === 'NeedsLogin' ? t('web-tailnet-login') : status.state),
    [about, isJoined && `${t('peers-online')}: ${status.peers_online} / ${status.peers_total}`, ...(status.warnings ?? []).map(problem)],
    session.isAdmin && button(t('tailnet-join'), joinTailnet, { symbol: 'settings' }),
    session.isAdmin && isJoined && button(t('tailnet-leave'), () => drop('Tailscale', ['tailscale'], ['tailnet'], t('web-tailnet-leave-note')), { kind: 'btn btn-ghost' }));
}

function addRoute() {
  const known = (data.workloads ?? []).filter((one) => !one.vm?.template && (!scope.project || one.project_id === scope.project));
  ask({
    title: t('route-add'),
    submit: t('save'),
    fields: [
      { name: 'vmid', type: 'select', label: t('workload'), options: known.map((one) => [one.vmid, `${one.vmid} ${one.name}`]), empty: t('workloads-empty') },
      { name: 'port', type: 'number', label: t('route-port'), value: 80, min: 1, max: 65535 },
      { name: 'domain', label: t('public-domain'), placeholder: 'app.example.com', optional: true, check: (domain, values) => (domain || values.tailnet ? '' : t('web-route-where')) },
      { name: 'https', type: 'toggle', label: t('route-https'), value: true, when: (values) => values.domain },
      { name: 'tailnet', type: 'number', label: t('route-tailnet'), hint: t('route-tailnet-hint'), placeholder: '443', min: 1, max: 65535, optional: true },
      { name: 'target', label: t('route-target'), hint: t('route-target-hint'), placeholder: t('automatic'), mono: true, optional: true },
    ],
    run(values, dialog) {
      const body = {
        vmid: Number(values.vmid),
        port: values.port,
        domain: optional(values.domain),
        https: Boolean(values.domain) && values.https,
        tailnet: values.tailnet ? { port: values.tailnet } : null,
        target_address: optional(values.target),
      };
      return operate(t('route-add'), () => call('POST', ['proxy', 'routes'], { body }), { dialog, topics: ['routes'] });
    },
  });
}

function routeRow(route) {
  const { certificate } = route;
  const places = [route.domain && `${route.https ? 'https' : 'http'}://${route.domain}`, route.tailnet && `Tailscale :${route.tailnet.port}`].filter(Boolean).join(', ');
  const secured = { valid: ['ok', certificate?.expires_utc && t('certificate-until', { time: time(certificate.expires_utc) })], pending: ['warn', t('certificate-pending')], failed: ['err', t('certificate-failed')] }[certificate?.state] ?? ['ok', ''];
  const known = workload(route.vmid);
  return rowOf('globe', line(route.upstream ? secured[0] : 'muted', places || String(route.port), secured[1]), [`${known ? `${known.name} (${route.vmid})` : route.vmid}, ${route.upstream ?? t('web-route-waiting', { port: route.port })}`, problem(certificate?.error), problem(route.tailnet_error)],
    session.canOperate && removal(places || String(route.vmid), ['proxy', 'routes', route.id], ['routes']));
}

function addToken() {
  ask({
    title: t('token-add'),
    note: t('mcp-note'),
    submit: t('create'),
    fields: [
      { name: 'name', label: t('name'), placeholder: 'assistant' },
      { name: 'scope', type: 'pills', label: t('token-scope'), options: [['read_only', t('role-read-only')], ['operator', t('role-operator')], ['admin', t('role-admin')], ['notices', t('scope-notices')]] },
      { name: 'projects', type: 'many', label: t('token-projects'), hint: t('token-projects-hint'), options: projectOptions(), optional: true },
      { name: 'mcp', type: 'toggle', label: t('token-mcp'), hint: t('token-mcp-hint'), value: true },
      { name: 'days', type: 'number', label: t('token-days'), value: 90, min: 1, max: 3650 },
    ],
    run: (values, dialog) => operate(`${t('token-add')}: ${values.name}`, () => call('POST', ['auth', 'tokens'], { body: values }), {
      dialog,
      topics: ['tokens'],
      done: (answer) => reveal(t('secret-token'), answer.token),
    }),
  });
}

function tokenRow(token) {
  const scopes = { read_only: 'role-read-only', operator: 'role-operator', admin: 'role-admin', notices: 'scope-notices' };
  const about = [token.username, t(scopes[token.scope]), token.projects.length ? token.projects.join(', ') : t('all-projects'), t('valid-until', { time: time(token.expires_utc) })].join(', ');
  return rowOf('key-round', token.name, [about, token.mcp && t('token-mcp')], removal(token.name, ['auth', 'tokens', token.id], ['tokens']));
}

const MINUTE = 60 * 1000;
const HOUR = 60 * MINUTE;
/** As many decisions of the firewall as the server gives at once. */
const FLOWS = 2000;
const sum = (values) => values.reduce((total, value) => total + value, 0);

/** Devices that are connected from elsewhere at the moment. */
function connected() {
  const recent = (data.tunnels ?? []).flatMap((tunnel) => tunnel.status ?? []).filter((peer) => peer.last_handshake && Date.now() - peer.last_handshake * 1000 < 3 * MINUTE).length;
  return recent + (data.tailnet?.state === 'Running' ? data.tailnet.peers_online ?? 0 : 0);
}

const ownRoutes = () => (data.routes ?? []).filter((route) => !scope.project || workload(route.vmid)?.project_id === scope.project);
const ownNetworks = () => (data.networks ?? []).filter((one) => !scope.project || !one.project_id || one.project_id === scope.project);

function verdict() {
  if (!data.networks) return [t('web-tab-network')];
  const hasRemote = (data.tunnels ?? []).length > 0 || data.tailnet?.state === 'Running';
  return [t('web-network-verdict', { networks: ownNetworks().length, services: ownRoutes().length }), hasRemote ? t('web-remote-on', { count: connected() }) : t('web-remote-off')];
}

/** The traffic of the hosts in the last day, who uses most of it now, and what the firewall has stopped. */
function figures() {
  const down = chart({ label: t('web-net-down'), show: rate, about: t('web-last-day'), isTile: true });
  const up = chart({ label: t('web-net-up'), show: rate, about: t('web-last-day'), isTile: true });
  const more = h('div', { class: 'tiles-more' });
  const element = h('div', { class: 'tiles' }, down.element, up.element, more);
  let day = { of: null, at: 0, hosts: new Map() };
  let flows = { at: 0, all: null };
  let self = null;

  async function loadDay() {
    const names = nodes().map((node) => node.name);
    const mine = { of: names.join(), at: Date.now(), hosts: day.of === names.join() ? day.hosts : new Map() };
    day = mine;
    await Promise.all(names.map(async (name) => {
      const answer = await get(['host', 'history'], { range: 'day', node: name }).catch(() => null);
      mine.hosts.set(name, (answer?.points ?? []).map((point) => ({ at: point.at * 1000, down: point.net_received, up: point.net_sent })));
    }));
    if (mine === day) self.update();
  }

  async function loadFlows() {
    flows.at = Date.now();
    const all = await get(['network', 'flows'], { limit: FLOWS }).catch(() => null);
    flows = { at: Date.now(), all };
    self.update();
  }

  /** The hosts together, at the times that all of them have measured. */
  function together() {
    const points = new Map();
    for (const known of day.hosts.values()) {
      for (const point of known) {
        const all = points.get(point.at) ?? { at: point.at, down: 0, up: 0, hosts: 0 };
        all.down += point.down ?? 0;
        all.up += point.up ?? 0;
        all.hosts += 1;
        points.set(point.at, all);
      }
    }
    const most = Math.max(0, ...[...points.values()].map((point) => point.hosts));
    return [...points.values()].filter((point) => point.hosts === most).sort((a, b) => a.at - b.at);
  }

  function users() {
    const label = t('web-net-users');
    const busy = inScope().filter(isRunning).map((one) => [one, sum([usage.get(one.vmid)?.traffic?.net_received ?? 0, usage.get(one.vmid)?.traffic?.net_sent ?? 0])])
      .filter(([, speed]) => speed > 0).sort((a, b) => b[1] - a[1]).slice(0, 4);
    if (!busy.length) return tile(label, t('web-now'), '–', tileNote(t('web-net-quiet')));
    const [[first, most]] = busy;
    return tile(label, t('web-now'), first.name, bars(label, busy.map(([one, speed]) => ({ name: one.name, href: address('workload', one.vmid), share: (speed / most) * 100, value: rate(speed), note: rate(speed) }))));
  }

  function blocked() {
    const label = t('web-net-blocked');
    if (!flows.all) return tile(label, t('web-last-day'), '–', tileNote(t(flows.at && Date.now() - flows.at > MINUTE ? 'web-unavailable' : 'loading')));
    const since = Date.now() - 24 * HOUR;
    const dropped = flows.all.filter((flow) => flow.verdict === 'drop' && (!scope.project || flow.project_id === scope.project)).map((flow) => Date.parse(flow.timestamp_utc)).filter((at) => at >= since);
    // The server keeps only the newest ones, so that a busy day is counted from below.
    const isCut = flows.all.length >= FLOWS && dropped.length > 0;
    const start = Math.floor(Date.now() / (3 * HOUR)) * 3 * HOUR - 21 * HOUR;
    const parts = Array.from({ length: 8 }, (_, at) => start + at * 3 * HOUR).map((from) => [from, dropped.filter((at) => at >= from && at < from + 3 * HOUR).length]);
    return tile(label, t('web-last-day'), `${dropped.length}${isCut ? '+' : ''}`,
      columns(label, parts.map(([from, count], at) => ({ name: String(new Date(from).getHours()).padStart(2, '0'), value: count, words: t('web-map-blocked', { count }), isShown: count > 0 && count === Math.max(...parts.map(([, most]) => most)) || at === 7 }))));
  }

  self = {
    element,
    update() {
      const names = nodes().map((node) => node.name).join();
      if (names && (day.of !== names || Date.now() - day.at > 5 * MINUTE)) loadDay();
      if (Date.now() - flows.at > MINUTE) loadFlows();
      const points = together();
      const words = t(day.hosts.size ? 'history-empty' : 'loading');
      down.update(points.map((point) => ({ at: point.at, value: point.down })), words);
      up.update(points.map((point) => ({ at: point.at, value: point.up })), words);
      sync(more, users(), blocked());
    },
  };
  return self;
}

// The cards that connect the bridge of the workloads with the network

const BONDS = [['active_backup', 'uplink-active-backup'], ['lacp', 'uplink-lacp'], ['balance', 'uplink-balance']];
const speedOf = (card) => (!card.connected ? t('uplink-no-cable') : !card.speed_mbps ? t('uplink-connected') : card.speed_mbps >= 1000 ? `${card.speed_mbps / 1000} Gbit/s` : `${card.speed_mbps} Mbit/s`);

function setUplink(host) {
  const label = [t('uplink'), host.node].filter(Boolean).join(': ');
  ask({
    title: label,
    note: t('uplink-note'),
    submit: t('save'),
    danger: true,
    fields: [
      { name: 'cards', type: 'many', label: t('uplink-cards'), hint: t('uplink-cards-hint'), value: host.cards.filter((card) => card.uplink).map((card) => card.name), options: host.cards.map((card) => [card.name, [card.name, speedOf(card), card.mac].join(', ')]) },
      { name: 'mode', type: 'pills', label: t('uplink-mode'), hint: t('uplink-mode-hint'), value: host.mode ?? 'active_backup', options: BONDS.map(([id, words]) => [id, t(words)]), when: (values) => values.cards.length > 1 },
    ],
    run: ({ cards, mode }, dialog) => operate(label, () => call('PUT', ['host', 'uplink'], { body: { cards, mode: mode || 'active_backup' }, node: host.node }), { dialog, topics: ['uplinks'] }),
  });
}

function uplinkRow(host) {
  const cards = host.cards ?? [];
  const used = cards.filter((card) => card.uplink);
  const lost = used.filter((card) => !card.connected);
  const [tone, words] = host.problem ? ['err', 'status-error'] : lost.length === used.length ? ['err', 'uplink-no-cable'] : lost.length ? ['warn', 'uplink-one-lost'] : used.length > 1 ? ['ok', 'uplink-bonded'] : ['muted', 'uplink-single'];
  const mode = BONDS.find(([id]) => id === host.mode);
  return rowOf('network', line(tone, host.node ?? location.hostname, t(words)), [
    [used.map((card) => `${card.name} (${speedOf(card)})`).join(' + '), mode && t(mode[1])].filter(Boolean).join(', '),
    cards.length > used.length && h('div', { class: 'detail' }, t('uplink-spare', { cards: cards.filter((card) => !card.uplink).map((card) => `${card.name} (${speedOf(card)})`).join(', ') })),
    problem(host.problem),
  ], cards.length > 0 && button(t('edit'), () => setUplink(host)));
}

const PARTS = {
  networks: {
    label: 'web-networks',
    topics: ['networks'],
    extra: () => inScope().map((one) => [one.vmid, one.vm?.nics, one.container?.nics]),
    show: () => {
      const own = ownNetworks();
      return [heading(counted(t('networks'), own.length > 0 && t('web-networks-count', { count: own.length }))), list(own.map(networkRow), nothing('networks', 'networks-empty'))];
    },
  },
  routes: {
    label: 'routes',
    topics: ['routes'],
    extra: () => data.workloads?.length,
    show: () => {
      const own = ownRoutes();
      return [heading(counted(t('routes'), own.length > 0 && t('web-routes-count', { count: own.length })), session.canOperate && button(t('route-add'), addRoute, { symbol: 'plus' })), list(own.map(routeRow), nothing('routes', 'routes-empty'))];
    },
  },
  vpn: {
    label: 'web-vpn',
    topics: ['tunnels', 'tailnet'],
    show: () => {
      const devices = sum((data.tunnels ?? []).map((tunnel) => tunnel.peers.length));
      return [
        heading(counted(t('web-map-remote'), devices > 0 && t('web-map-devices-known', { count: devices })), session.isAdmin && button(t('tunnel-add'), addTunnel, { symbol: 'plus' }), session.isAdmin && !data.tailnet && button(`Tailscale: ${t('tailnet-join')}`, joinTailnet)),
        h('p', { class: 'note' }, t('web-vpn-note')),
        list([...(data.tunnels ?? []).flatMap(tunnelRows).flat(), ...(data.tailnet ? [tailnetRow(data.tailnet)] : [])], nothing('tunnels', 'tunnels-empty')),
      ];
    },
  },
  uplink: {
    label: 'uplink',
    topics: ['uplinks'],
    isFor: ({ isAdmin }) => isAdmin,
    show: () => [heading(t('uplink')), h('p', { class: 'note' }, t('uplink-about')), list((data.uplinks ?? []).map(uplinkRow), nothing('uplinks', 'web-unavailable'))],
  },
  tokens: {
    label: 'web-tokens',
    topics: ['tokens'],
    show: () => [heading(counted(t('tokens'), data.tokens?.length > 0 && t('web-tokens-count', { count: data.tokens.length })), button(t('token-add'), addToken, { symbol: 'plus' })), h('p', { class: 'note' }, t('mcp-note')), list((data.tokens ?? []).map(tokenRow), nothing('tokens', 'tokens-empty'))],
  },
};

const addMain = () => session.isAdmin && button(t('network-add'), addNetwork, { kind: 'btn btn-main', symbol: 'plus' });

export default { ...tabbed('network', 'web-tab-network', PARTS, { verdict, action: addMain, top: figures }), topics: ['networks', 'tunnels', 'tailnet', 'routes', 'tokens'] };
