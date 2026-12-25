# Networks, firewall, and reverse proxy

[Türkçe](Aglar.md)

On Linux with KVM or containers, `whiterd` manages networks itself. This needs root and the programs `ip`, `bridge`, `tc`, and `nft`, plus `wg` for tunnels and an installed Tailscale for tailnets. Bridges that others manage still work with `--bridge`.

## Networks

![Networks of the cluster](images/en/desktop-network.webp)

`PUT /networks/{name}` creates or changes a bridge that workloads use by its name. Only administrators can do this.

```json
{"project_id": "web", "address": "10.20.0.1/24", "nat": true}
```

- Only workloads of `project_id` can use the network. Without it, all projects can.
- `address` belongs to the host. Without one, the host does not take part in the network at all. `nat` lets workloads reach the internet with the address of the host. Networks cannot reach each other through the host.
- `segment` connects the network to the outside: `{"type": "uplink", "interface": "eth1"}`, `{"type": "vlan", "interface": "eth0", "vlan": 20}`, or `{"type": "vxlan", "vni": 100, "local": "10.9.0.1", "peers": ["10.9.0.2"]}` for the same network on several hosts.
- `vlan_aware` lets network cards choose a VLAN inside the network.
- A network cannot be deleted while a workload uses it.

## Firewall and flow inspector

![Live traffic with accepted and dropped connections](images/en/desktop-network-traffic.webp)

`PUT /workloads/{vmid}/firewall` protects a VM, a container, or a stack. The same object can be given as `firewall` when creating one, and is then in effect before the first start.

```json
{
  "inbound": "drop", "outbound": "accept", "log": "all",
  "rules": [{"direction": "in", "action": "accept", "protocol": "tcp", "ports": ["22", "8000-8010"], "remotes": ["10.20.0.0/24"]}]
}
```

- All rules of the host are replaced in one step, so there is never a moment without them. `isolate` uses the same way and also ends existing connections.
- For stacks, `ports` of incoming rules are the published ones.
- `GET /network/flows?vmid=100` lists what was dropped, and with `"log": "all"` also what was accepted. `/api/v1/ws?flows=true` sends the same live. Users only see their own projects.
- `PUT /workloads/{vmid}/traffic` limits the speed (`inbound_mbit`, `outbound_mbit`) and copies all traffic to a network card of another workload (`mirror_to`). Only administrators can use it.

## Tunnels and tailnets

![WireGuard and Tailscale](images/en/desktop-network-private.webp)

- `PUT /wireguard/{name}` sets up a WireGuard interface with its peers. The host creates the private key and never shows it. The answer contains the public key for the other hosts. A VXLAN whose addresses belong to a tunnel is encrypted.
- `PUT /tailscale` joins a tailnet with an `auth_key`, which is not stored. `login_server` selects Headscale. `GET` shows the state and `DELETE` leaves the tailnet.

## Reverse proxy

![Published services](images/en/desktop-network-routes.webp)

```bash
whiterd --proxy-http 0.0.0.0:80 --proxy-https 0.0.0.0:443 --acme --acme-contact admin@example.com
```

`POST /proxy/routes` with `{"vmid": 100, "port": 8080, "domain": "www.example.com", "https": true}` makes a workload reachable. The certificate comes from Let's Encrypt, or from the certificate authority in `--acme-directory`, and is renewed after two thirds of its time. The domain must already lead to this host, and port 80 must be reachable from the internet. `"tailnet": {"port": 443}` instead of a domain offers the route to the tailnet only, for which Headscale needs `"https": false`.

The proxy looks for the address of a workload itself and only accepts one that answers with the MAC address of the workload. VMs need the guest agent or a fixed address for this. Only administrators can set a `target_address` or use the tailnet.

## Limits to know

- `whiterd` has no DHCP server. Workloads in managed networks need a fixed address or a DHCP server among them.
- Tightened rules do not end connections that already exist. Only `isolate` does.
- The firewall also applies to the host and so to the proxy. Allow the address of the host in the network, or `127.0.0.0/8` for stacks.
- VMs with a network card in `user` mode cannot have a firewall. Use a bridge.
- A VXLAN outside of a tunnel is neither encrypted nor protected against forged packets.
- A smaller `mtu` is passed on to containers and to virtio network cards, but not to other models.
- NAT and advertised routes turn on IP forwarding for the whole host.
- Leaving a tailnet or changing the network card you are connected through can lock you out.
- In a cluster, all hosts have all networks, but only those with a `segment` connect workloads on different hosts.

Tests that change the network run as root, each in a network namespace of its own. Those for certificates and tailnets need Pebble and a control server. Their files explain the setup:

```bash
cargo test -p whiter-net --no-run
ip netns add test && ip netns exec test target/debug/deps/real_network-<hash> --ignored firewall
WHITER_TEST_PEBBLE_DIR=/root/pebble cargo test -p whiter-proxy --test real_acme -- --ignored
cargo test -p whiter-net --test real_tailnet -- --ignored
```
