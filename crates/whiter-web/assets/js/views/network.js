// Networks, the ways into them, published services, and tokens for programs.

import { call, session } from '../api.js';
import { address as pageAddress } from '../app.js';
import { button, fill, h, heading, list, menu, pageHead, row, showTabs, state } from '../dom.js';
import { optional, parts } from '../form.js';
import { bytes, time } from '../format.js';
import { t } from '../i18n.js';
import { data, errors, need, nodes, scope, workload } from '../store.js';
import { ask, operate, reveal } from '../work.js';
import { projectOptions } from './create.js';

let part = 'networks';
let view = null;

/** Asks once more, and then deletes something that can be made again. */
function drop(name, path, topics, note = t('remove-note')) {
  const label = t('remove-title', { name });
  ask({ title: label, note, submit: t('remove'), danger: true, run: (_, dialog) => operate(label, () => call('DELETE', path), { dialog, topics }) });
}

const removal = (...about) => button(t('remove'), () => drop(...about), { kind: 'btn btn-ghost' });
const line = (tone, name, text) => [h('span', null, name), text && state([tone, text])];
const nothing = (topic, key) => (errors[topic] ? t(errors[topic].status === 403 ? 'web-not-allowed' : 'web-unavailable') : data[topic] === undefined ? t('loading') : t(key));
const problem = (text) => text && h('div', { class: 'err-text' }, text);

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

function networkRow(network) {
  const { segment } = network;
  const kinds = { internal: t('segment-internal'), uplink: `${t('segment-uplink')} ${segment.interface}`, vlan: `VLAN ${segment.vlan}, ${segment.interface}`, vxlan: `VXLAN ${segment.vni}` };
  const about = [network.address ?? t('web-no-address'), network.nat && 'NAT', network.dhcp && t('dhcp-leases', { count: network.leases?.length ?? 0 }), network.vlan_aware && t('vlan-aware'), network.project_id ?? t('all-projects')].filter(Boolean).join(' · ');
  return row(line(network.active ? 'ok' : 'err', network.name, t(network.active ? 'web-active' : 'web-inactive')), [`${kinds[segment.type]} · ${about}`, network.description && h('div', { class: 'detail' }, network.description), problem(network.error)],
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
  const own = row(line(tunnel.active ? 'ok' : 'err', tunnel.name, t(tunnel.active ? 'web-active' : 'web-inactive')), [`${tunnel.address} · UDP ${tunnel.listen_port}`, h('div', { class: 'mono detail' }, tunnel.public_key), problem(tunnel.error)],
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
    const about = [peer.allowed_ips.join(', '), seen ? t('web-last-seen', { time: time(seen) }) : t('web-never-seen'), known && seen && `${bytes(known.received_bytes)} / ${bytes(known.sent_bytes)}`].filter(Boolean).join(' · ');
    return h('div', { class: 'indent' }, row(line(isRecent ? 'ok' : 'muted', peer.name, isRecent && t('connected')), about, button(t('remove'), () => dropPeer(tunnel, peer), { kind: 'btn btn-ghost' })));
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
  const isRunning = status.state === 'Running';
  const about = [status.dns_name, ...(status.addresses ?? []), status.tailnet].filter(Boolean).join(' · ');
  return row(line(isRunning ? 'ok' : 'warn', data.health?.node ?? nodes()[0]?.name ?? location.hostname, isRunning ? t('connected') : status.state === 'NeedsLogin' ? t('web-tailnet-login') : status.state),
    [about, isRunning && `${t('peers-online')}: ${status.peers_online} / ${status.peers_total}`, ...(status.warnings ?? []).map(problem)],
    session.isAdmin && button(t('tailnet-join'), joinTailnet, { symbol: 'settings' }),
    session.isAdmin && isRunning && button(t('tailnet-leave'), () => drop('Tailscale', ['tailscale'], ['tailnet'], t('web-tailnet-leave-note')), { kind: 'btn btn-ghost' }));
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
  return row(line(route.upstream ? secured[0] : 'muted', places || String(route.port), secured[1]), [`${known ? `${known.name} (${route.vmid})` : route.vmid} · ${route.upstream ?? t('web-route-waiting', { port: route.port })}`, problem(certificate?.error), problem(route.tailnet_error)],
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
  const about = [token.username, t(scopes[token.scope]), token.projects.length ? token.projects.join(', ') : t('all-projects'), t('valid-until', { time: time(token.expires_utc) })].join(' · ');
  return row(token.name, [about, token.mcp && t('token-mcp')], removal(token.name, ['auth', 'tokens', token.id], ['tokens']));
}

const PARTS = {
  networks: {
    label: 'web-networks',
    topics: ['networks'],
    show: () => {
      const own = (data.networks ?? []).filter((one) => !scope.project || !one.project_id || one.project_id === scope.project);
      return [heading(t('networks'), session.isAdmin && button(t('add'), addNetwork, { symbol: 'plus' })), list(own.map(networkRow), nothing('networks', 'networks-empty'))];
    },
  },
  vpn: {
    label: 'web-vpn',
    topics: ['tunnels', 'tailnet'],
    show: () => [
      h('p', { class: 'note' }, t('web-vpn-note')),
      heading('WireGuard', session.isAdmin && button(t('add'), addTunnel, { symbol: 'plus' })),
      list((data.tunnels ?? []).map(tunnelRows), nothing('tunnels', 'tunnels-empty')),
      heading('Tailscale', session.isAdmin && !data.tailnet && button(t('tailnet-join'), joinTailnet)),
      list(data.tailnet ? [tailnetRow(data.tailnet)] : [], nothing('tailnet', 'web-unavailable')),
    ],
  },
  routes: {
    label: 'routes',
    topics: ['routes'],
    show: () => [heading(t('routes'), session.canOperate && button(t('add'), addRoute, { symbol: 'plus' })), list((data.routes ?? []).filter((route) => !scope.project || workload(route.vmid)?.project_id === scope.project).map(routeRow), nothing('routes', 'routes-empty'))],
  },
  tokens: {
    label: 'web-tokens',
    topics: ['tokens'],
    show: () => [h('p', { class: 'note' }, t('mcp-note')), heading(t('tokens'), button(t('add'), addToken, { symbol: 'plus' })), list((data.tokens ?? []).map(tokenRow), nothing('tokens', 'tokens-empty'))],
  },
};

function build() {
  const tabs = h('nav', { class: 'tabs', 'aria-label': t('web-tab-network') });
  const body = h('div', { class: 'tab-body' });
  let seen = '';
  view = {
    element: h('div', { class: 'view' }, pageHead(t('web-tab-network')), tabs, body),
    shown([id]) {
      part = Object.hasOwn(PARTS, id) ? id : 'networks';
    },
    update() {
      const { topics, show } = PARTS[part];
      need(...topics);
      showTabs(tabs, Object.entries(PARTS).map(([id, { label }]) => [id, pageAddress('network', ...(id === 'networks' ? [] : [id])), t(label)]), part);
      const now = JSON.stringify([part, scope.project, topics.map((topic) => [data[topic] ?? null, data[topic] === undefined, errors[topic]?.status]), part === 'routes' && data.workloads?.length]);
      if (now === seen) return;
      seen = now;
      fill(body, show());
    },
  };
  return view;
}

export default { build, topics: ['networks', 'tunnels', 'tailnet', 'routes', 'tokens'] };
