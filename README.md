# WhiteR VE — Virtual Environment

Open-source (Apache-2.0) virtualization platform built with a pure-Rust hypervisor core (`whiterd`), pure-Rust native GPU-accelerated Windows/Linux desktop client (`apps/desktop`, `iced` + `wgpu`), and native Kotlin Jetpack Compose Android client (`apps/android`) — with zero Web UI, zero WebView, and zero Go.

## Quick Start (Antigravity Neon & Opus 5.6)

1. Extract `whiter-ve-monorepo.zip` and open the `whiter-ve/` folder in **Antigravity Neon** (`.agent/rules/whiter-rules.md` and `.agent/workflows/` load automatically).
2. On Ubuntu 24.04 LTS, install hypervisor prerequisites once:
   ```bash
   bash scripts/setup-ubuntu-dev.sh
   ```
3. Run Rust verification gates:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
4. Paste the prompt from `PHASE_1_PROMPT.md` into **Opus 5.6** to begin Phase 1 (server core first).

## Running real VMs (Phase 2)

On Linux `whiterd` uses KVM by default. It needs access to `/dev/kvm`, plus `qemu-system-x86_64`, `qemu-img`, OVMF, and, for shielded VMs, `swtpm`. With `--dev`, or on other systems, it only simulates workloads unless `--hypervisor kvm` is given.

```bash
whiterd --storage-pool fast=/srv/nvme --storage-pool slow=/srv/hdd --bridge vmbr0
```

- Put images for new disks into `<data-dir>/images` and installation or rescue media into `<data-dir>/iso`.
- Bridges must already exist. VLANs need a bridge with `vlan_filtering` turned on. Without it, guests on that bridge can reach every VLAN it carries by tagging their own frames, so do not connect such a bridge to a trunk port.
- Bridges, PCI passthrough, and SR-IOV need root privileges.
- VMs keep running while `whiterd` restarts. A systemd unit must set `KillMode=process`, or systemd ends them together with the daemon.
- Linux guests: run `whiter-guest-agent` as root. Windows guests: install the QEMU guest agent from the virtio-win drivers, which freezes volumes through VSS.

Tests that boot real VMs are ignored by default:

```bash
cargo build --release --target x86_64-unknown-linux-musl -p whiter-guest-agent
export WHITER_TEST_IMAGE=/path/to/cirros-x86_64-disk.img
export WHITER_TEST_AGENT=$PWD/target/x86_64-unknown-linux-musl/release/whiter-guest-agent
cargo test -p whiter-kvm -p whiter-daemon -- --ignored
```

## Storage, templates, and imports (Phase 3)

### Storage pools

`--storage-pool NAME=LOCATION` accepts these locations:

| Location | Storage | Linked clones |
| --- | --- | --- |
| `/srv/nvme` | qcow2 files in a directory, which can be on NFS | backing file |
| `zfs:tank/whiter` | one zvol per disk below an existing dataset | ZFS clone |
| `lvmthin:vg0/thin` | one thin volume per disk in an existing thin pool | thin snapshot |
| `rbd:vms`, `rbd:user@vms` | one RBD image per disk, using `/etc/ceph/ceph.conf` | RBD clone |

Pools must already exist, and all but directories need root privileges and the tools of the storage system. Disks move between pools of any kind while the VM runs (`POST /workloads/{vmid}/disks/{disk}/move`). `GET /storage/pools` shows the capacity, and alert rules on `zfs_capacity_pct` use the fullest pool of any kind.

### Templates and clones

- `POST /workloads/{vmid}/template` turns a stopped VM into a golden image. This cannot be undone, and a template can only be cloned or deleted. Generalize the guest first (`cloud-init clean`, `sysprep`): clones otherwise share its machine id and SSH host keys.
- `POST /workloads/{vmid}/clone` copies a stopped VM in the background. Clones of a template share its blocks unless `linked` is `false`, another `pool` is given, or the clone is encrypted. VMs with encrypted disks or a vTPM cannot be cloned.

Clones, imports, and downloads answer with a task, whose progress and result are at `GET /tasks/{id}`. Tasks are lost when `whiterd` restarts. An interrupted import or clone has to be deleted and started again.

### Library and catalog

Images, ISOs, container templates, image archives for stacks, and imports live in `<data-dir>/images`, `iso`, `templates`, `archives`, and `import`, or wherever `--image-dir`, `--iso-dir`, `--template-dir`, `--archive-dir`, and `--import-dir` point. Administrators can also upload them:

```bash
curl -T debian.iso -H "Authorization: Bearer $TOKEN" \
  "https://host:8443/api/v1/library/iso/debian.iso?sha256=<checksum>"
```

`POST /catalog/{id}/download` fetches one of the known files in `GET /catalog`. Every download has to match its SHA-256 checksum before it appears in the library. `--catalog` adds own entries from a JSON file. `--catalog-mirror` takes a directory or HTTP address that holds the files under their `file_name`, and `--air-gapped` rules out any other source.

### Importing from other hypervisors

Copy or upload the files into a directory below the import directory. `POST /imports/inspect` shows what was found, and `POST /imports` converts it. Both are for administrators.

| Source | Files |
| --- | --- |
| VMware | `.ova`, `.ovf`, or `.vmx`, with the `.vmdk` disks next to the last two |
| Proxmox VE | a `vzdump` backup (`.vma`, `.vma.zst`, `.vma.gz`), or the `.conf` with its disks as `.raw` or `.qcow2` |
| Hyper-V and others | a single `.vhdx`, `.vhd`, `.vdi`, `.qcow2`, or `.raw` disk. CPU, memory, and firmware have to be given |

`POST /imports/esxi` copies a VM straight from an ESXi host or vCenter. The password comes from a vault entry of the kind `hypervisor_password`, and `certificate_sha256` pins the usual self-signed certificate.

- VMs have to be shut down and without snapshots at the source.
- Guests that did not use virtio get SATA disks and Intel network cards, so that they boot unchanged. Once the virtio drivers are installed, for example from the `virtio-win` ISO given as `driver_iso`, `PATCH /workloads/{vmid}/devices/{device}` switches to `{"bus": "virtio_scsi"}` and `{"model": "virtio"}`.
- UEFI variables and vTPM contents are not taken over. A guest that only boots through its own UEFI entry needs its fallback loader, and BitLocker asks for the recovery key.
- Encrypted or split Hyper-V disks (differencing disks) and LZO-compressed backups are refused.

The pool tests also run against block storage when `WHITER_TEST_POOLS` lists disposable pools, such as `zfs:tank/test,lvmthin:vg0/thin`.

## Containers and Compose stacks (Phase 4)

Both need `whiterd` to run as root on a host with cgroups v2, set up by `scripts/setup-ubuntu-dev.sh`. If something is missing, `whiterd` starts anyway, says what in its log, and refuses only workloads of that kind. `--hypervisor containers` starts without KVM, for hosts that cannot run virtual machines.

Every container and every stack has its own disk in one of the storage pools, optionally encrypted, its own range of 65,536 unprivileged user ids, and its own limits for CPU and memory. No container ever runs with ids of the host. They keep running while `whiterd` restarts, given `KillMode=process` as above.

### System containers

```json
{
  "vmid": 200, "project_id": "prod-core", "name": "web", "kind": "lxc_ct",
  "vcpus": 2, "memory": {"value": 1, "unit": "GB"}, "auto_start": true,
  "container": {
    "template": "debian-13-standard_13.6-1_amd64.tar.zst",
    "disk": {"size_gib": 8, "pool": "local", "encrypted": true},
    "nics": [{"bridge": "vmbr0", "vlan": 20, "address": {"address": "10.0.20.5", "prefix_len": 24, "gateway": "10.0.20.1"}}]
  },
  "provisioning": {
    "ssh_authorized_keys": ["ssh-ed25519 ..."],
    "tailscale": {"auth_key_secret_id": "<vault entry>"}
  }
}
```

- `GET /catalog` has templates for Debian, Ubuntu, and Alpine. Others work if they contain a complete system with `/sbin/init`. Images for application containers do not.
- Without `address`, the container asks a DHCP server.
- `tailscale` joins the tailnet on the first start. Unless the template already has Tailscale, the container installs it with the installer from tailscale.com, so it needs internet access. The MagicDNS name then appears as `tailscale_dns`.
- `nesting` is on by default, because current distributions sandbox their own services with it. `tun` provides `/dev/net/tun` for VPN software.

### Stacks

A stack takes a Compose file and runs it with Podman. Creating and changing stacks answers with a task.

```json
{
  "vmid": 300, "project_id": "prod-core", "name": "shop", "kind": "oci_compose",
  "vcpus": 4, "memory": {"value": 4, "unit": "GB"}, "auto_start": true,
  "stack": {
    "compose": "services: ...",
    "variables": {"TAG": "1.4"},
    "secrets": {"db_password": "<vault entry of the kind stack_secret>"},
    "registry_logins": [{"registry": "ghcr.io", "username": "me", "password_secret_id": "<registry_password>"}],
    "disk": {"size_gib": 40, "pool": "local"}
  }
}
```

- `PUT /workloads/{vmid}/stack` deploys a new version, with the same fields but `disk`. Images are pulled first, so that a failure there changes nothing. Then only services that differ are replaced. Volumes are kept, even those the file no longer mentions.
- The file may use images, commands, environment, ports, named volumes, `tmpfs`, networks, health checks, dependencies with conditions, restart policies, limits, and external secrets. Everything else is refused with the reason instead of being ignored. That includes whatever would reach the host: bind mounts, `privileged`, host namespaces, and devices. `build` is refused too, so images have to be built elsewhere.
- Every stack has private networks from `--stack-network` (default `10.128.0.0/12`), and stacks cannot reach each other except through published ports. `whiterd` ensures this with its own nftables table `whiter_stacks`, which is restored whenever a stack starts. Ports below 1024, the port of `whiterd`, and `--reserved-port` cannot be published.
- Images come only from the registries in `--registry`. Archives made with `podman save` or `docker save` can be uploaded to the library as `container_image` and named in `image_archives`. With `--air-gapped` they are the only source.
- `GET .../services` shows the state and health of every service.

### Operating both

- `PUT /workloads/{vmid}/limits` changes CPU and memory immediately.
- `GET .../logs?service=web&lines=200` and `GET .../usage` show logs and usage.
- `POST /workloads/{vmid}/terminal` opens a shell as the root user of the container, of the stack or of one service of it, and for a VM its serial console. It needs an approved JIT ticket for `workload.exec` and returns a ticket for one connection to `/api/v1/terminal?ticket=...`. Binary frames carry the terminal, and `{"cols": 120, "rows": 40}` as text changes its size. The audit log records when it was opened and closed, but not what was typed.
- `isolate` disconnects the network at once, even while a deployment is running. The processes keep running for an investigation, and services of an isolated stack are not started again.

### Limits to know

- Programs that ask the kernel instead of `/proc` see all CPUs and the memory of the host. The limits apply nevertheless.
- Services are restarted and checked only while `whiterd` runs.
- Podman keeps the secrets of a stack readable on the disk of the stack. Use `encrypted` where that matters. Values in `variables` and in the Compose file can be read by everybody who can see the workload.
- Changing the networks of a stack replaces all its containers.
- When a storage pool runs full, containers on it get I/O errors. Watch it with an alert rule on `zfs_capacity_pct`.
- Containers cannot be cloned, moved to another pool, or resized yet, and there are no snapshots.
- The join to a real tailnet has only been tested with a stand-in for Tailscale.

The tests with real containers run as root on a disposable machine, since they create disks, bridges, and firewall rules. The archives are `alpine.tar.xz`, `debian.tar.zst`, and `ubuntu.tar.xz` as templates, and `alpine.tar` (`alpine:3.20`) and `nginx.tar` (`nginx:alpine`) as images:

```bash
export WHITER_TEST_TEMPLATES=/root/templates WHITER_TEST_BRIDGE=lxcbr0
export WHITER_TEST_ARCHIVES=/root/archives WHITER_TEST_CONTAINER_DIR=/root/files
cargo test -p whiter-lxc -p whiter-oci -- --ignored
cargo test -p whiter-daemon --test whiterd_process -- --ignored containers::
```

## Networks, firewall, and reverse proxy (Phase 5)

On Linux with KVM or containers, `whiterd` manages networks itself. This needs root and the programs `ip`, `bridge`, `tc`, and `nft`, plus `wg` for tunnels and an installed Tailscale for tailnets. Bridges that others manage still work with `--bridge`.

### Networks

`PUT /networks/{name}` creates or changes a bridge that workloads use by its name. Only administrators can do this.

```json
{"project_id": "web", "address": "10.20.0.1/24", "nat": true}
```

- Only workloads of `project_id` can use the network. Without it, all projects can.
- `address` belongs to the host. Without one, the host does not take part in the network at all. `nat` lets workloads reach the internet with the address of the host. Networks cannot reach each other through the host.
- `segment` connects the network to the outside: `{"type": "uplink", "interface": "eth1"}`, `{"type": "vlan", "interface": "eth0", "vlan": 20}`, or `{"type": "vxlan", "vni": 100, "local": "10.9.0.1", "peers": ["10.9.0.2"]}` for the same network on several hosts.
- `vlan_aware` lets network cards choose a VLAN inside the network.
- A network cannot be deleted while a workload uses it.

### Firewall and flow inspector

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

### Tunnels and tailnets

- `PUT /wireguard/{name}` sets up a WireGuard interface with its peers. The host creates the private key and never shows it. The answer contains the public key for the other hosts. A VXLAN whose addresses belong to a tunnel is encrypted.
- `PUT /tailscale` joins a tailnet with an `auth_key`, which is not stored. `login_server` selects Headscale. `GET` shows the state and `DELETE` leaves the tailnet.

### Reverse proxy

```bash
whiterd --proxy-http 0.0.0.0:80 --proxy-https 0.0.0.0:443 --acme --acme-contact admin@example.com
```

`POST /proxy/routes` with `{"vmid": 100, "port": 8080, "domain": "www.example.com", "https": true}` makes a workload reachable. The certificate comes from Let's Encrypt, or from the certificate authority in `--acme-directory`, and is renewed after two thirds of its time. The domain must already lead to this host, and port 80 must be reachable from the internet. `"tailnet": {"port": 443}` instead of a domain offers the route to the tailnet only, for which Headscale needs `"https": false`.

The proxy looks for the address of a workload itself and only accepts one that answers with the MAC address of the workload. VMs need the guest agent or a fixed address for this. Only administrators can set a `target_address` or use the tailnet.

### Limits to know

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

## Cluster, power saving, host updates, and off-site copies (Phase 6)

### Installing the daemon as a service

`scripts/systemd` has units for `whiterd` and for the check of new boot environments. Put the program into `/usr/local/bin`, the units into `/etc/systemd/system`, and the options into `/etc/whiter/whiterd.env`. Enable `whiter-boot-check.timer` only on hosts that use boot environments.

### Building a cluster

All hosts need the same `WHITER_VAULT_PASSPHRASE`, synchronized clocks, and the port 8444 open among each other. Stop the daemon before these commands and start it afterwards:

```bash
# On the first host, which keeps its workloads
whiterd cluster init --address 10.0.0.1:8444
# On every other host, which must not have workloads yet
whiterd cluster join --address 10.0.0.2:8444 --token-file /root/invitation
```

`POST /cluster/invitations` on a member creates the token of the invitation. It contains the fingerprint of the cluster, so nobody can pretend to be it. All traffic between hosts uses TLS with certificates of the cluster on both sides.

- Every host answers the whole API. What concerns a workload goes to the host that runs it, `?node=NAME` selects the host for everything else, and the leader answers `/cluster/...`.
- Changes need the majority of the hosts. Three hosts tolerate the failure of one and five the failure of two. With two hosts, neither can change anything without the other.
- `GET /cluster` or `whiterctl status` shows the hosts, the leader, what is being moved, and what needs attention.
- If the majority is lost forever, `whiterd cluster recover --others-are-gone` turns one host into a cluster of its own. The others must never start again with their old data.
- Networks are created on all hosts. A network that several hosts share needs an `uplink`, `vlan`, or `vxlan` segment. NAT networks with the same name are not connected.

### Moving workloads

`POST /workloads/{vmid}/migrate` with `{"to": "node-2"}` moves a workload together with its disks. `DELETE` stops that.

- VMs keep running. Disks in pools of kind `shared:<directory>` or `rbd` are not copied.
- Containers and stacks have to be restarted for it, which needs `"allow_restart": true`.
- VMs with passed-through devices, paused or isolated VMs, and VMs that run from a rescue medium cannot move while they run. Installation media must exist on both hosts.

### High availability and maintenance

`PUT /workloads/{vmid}/policy` with `{"high_availability": true, "autostart": true, "priority": "high", "pinned": false}` decides what happens to a workload.

- If a host fails, its highly available workloads start on others, in the order of their priority. Their disks must be in shared pools.
- A host that loses the cluster for `--lease-secs` (30) stops these workloads itself. The others wait `--grace-secs` (20) longer. Both must be equal on all hosts.
- A host can also hang without stopping anything. `--watchdog /dev/watchdog` resets it in that case, and with a management controller the cluster switches it off. With neither, a person has to look and use `POST /cluster/nodes/{name}/confirm-down`. A wrong confirmation damages disks, because two hosts would write to them.
- `PUT /cluster/nodes/{name}/maintenance` or `whiterctl maintenance NAME on` empties a host. With `off`, everything that was moved away comes back.

### Balancing and saving energy

- `PUT /cluster/drs` has the `mode` `off`, `manual` (`GET /cluster/drs/recommendations`, `POST /cluster/drs/apply`), or `automatic`, and a `sensitivity` from 1 to 5.
- `POST /cluster/rules` keeps workloads `together` or `apart`.
- `"save_energy": true` empties hosts that are not needed and switches them off, but never fewer than `min_hosts` stay on. They are woken when memory or processors get scarce. This needs a `bmc` (`ipmi` or `redfish`) or `wake_on_lan` in `PUT /cluster/nodes/{name}/settings`. `always_on` excludes a host.
- `GET /cluster/energy?days=30` shows kWh, and costs after `PUT /cluster/energy/price` with `{"per_kwh": 0.31, "currency": "EUR"}`. The power comes from the management controller or the sensors of the host. Hosts without either are not counted.
- `GET /host/health` lists the S.M.A.R.T. state of the disks, temperatures, and the power in watts.

### Groups and calendar

`POST /cluster/vapps` combines workloads that start in the order of `order` with pauses of `start_delay_secs` and stop in the opposite order. `POST /cluster/schedules` runs something at certain times:

```json
{
  "project_id": "web", "name": "nights", "calendar": "0 22 * * 1-5", "timezone": "Europe/Istanbul",
  "action": {"do": "stop_workloads", "vmids": [100, 101]}
}
```

Other actions are `start_workloads`, `start_vapp`, `stop_vapp`, `enter_maintenance`, `leave_maintenance`, `power_off_node`, `power_on_node`, and `save_energy`.

### Host updates and profiles

- `POST /host/boot-environments` with `{"name": "2027-01", "update": true}` copies the running system and installs all updates in the copy only. `POST .../2027-01/try` and a restart (`POST /host/power`) use it once. After two minutes with all storage pools and contact to the cluster, the daemon keeps it. Otherwise `whiter-boot-check` restarts the host after ten minutes, and the old system runs again, even if the new one has a broken daemon. The same happens after a kernel panic.
- This needs a root file system on ZFS and `systemd-boot`. On other hosts, these requests are refused.
- `PUT /cluster/host-profiles/{name}` stores how hosts should be set up. `GET /host/profiles/{name}` lists the differences of a host, and `POST` applies the profile.

```toml
timezone = "Europe/Istanbul"
[packages]
installed = ["chrony"]
[services]
enabled = ["chrony.service"]
[sysctl]
"vm.swappiness" = "10"
```

### Copies at another site

A host or cluster can send copies of its workloads to another one without being in the same cluster.

1. The receiving host runs with `--replica-dir /srv/replicas`. `POST /replication/sources` with `{"name": "istanbul", "protect_days": 14}` answers with a token, which is shown only once.
2. The sending side stores it: `PUT /replication/sites/ankara` with `url`, `token`, and `certificate_sha256` for a self-signed certificate.
3. `PUT /workloads/{vmid}/replication` with `{"site": "ankara", "every_minutes": 60, "keep": 24}` starts it. `POST` copies at once.
4. If the first site is lost, `POST /replication/replicas/istanbul/{id}/promote` with a `vmid` and a `project_id` makes a stopped workload out of the newest copy, or of `point`. `pools` and `networks` translate names that differ.

- All disks are copied as they were at one moment. The guest agent freezes the file systems for it.
- Only blocks that are new to the site are sent. They are encrypted there with a key of the receiving host. Without its data directory and its vault passphrase, the copies cannot be read.
- `protect_days` keeps copies even if the sending side is taken over by an attacker, because it cannot delete them.

### Limits to know

- The audit log is kept by every host for itself. A host without contact to the cluster may still accept a token that was revoked in the meantime.
- Routes of the reverse proxy are served by the host that runs the workload, so their domains have to lead there.
- A host needs free space for the full size of all disks it receives. Logs of containers do not move.
- Stacks need the same directories on both hosts. A VM that was shut down from the inside is started again if it is highly available.
- Off-site copies read all disks completely every time and are not compressed. VMs need space for changed blocks in the data directory while a copy is made. Containers and stacks must be stopped, and VMs with passed-through devices are refused. Vault secrets of stacks are not part of the copy.
- Promoting does not stop the original, which may still run at the first site with the same MAC addresses.

The tests for clusters start real daemons on one machine. Moving real VMs needs KVM:

```bash
cargo test -p whiter-daemon --test whiterd_process cluster
cargo test -p whiter-kvm --test real_vm -- --ignored moves
```

## Backups, command line, descriptions, and language models (Phase 7)

### Backups

A repository is a directory on a disk, a network share, or a removable disk. Backups in it are encrypted, compressed, and contain only what the ones before do not have yet.

1. `PUT /backup/repositories/vault` with `{"path": "/srv/backup", "retention": {"last": 7, "weekly": 4}, "protect_days": 14}` creates it. The answer contains the **recovery key**. It is shown only once, and without it nobody can read the backups if the cluster is lost.
2. `whiterctl backup run 120 vault` makes a backup now. Running VMs go on, and the guest agent freezes their file systems for a moment. Containers and stacks must be stopped.
3. `PUT /backup/plans/nightly` with `{"repository": "vault", "calendar": "0 2 * * *", "timezone": "Europe/Istanbul", "select": {"all": true}, "test": {}, "host_config": true}` does it every night.

- **Going on at once**: `whiterctl backup restore vault shop --vmid 300 --as-copy --instant --start` starts a VM directly from the backup and copies its disks while it runs. Its pools have to be directories.
- **Tested backups**: `whiterctl backup test vault shop`, or `test` in a plan, starts the backup without any connection to the outside, waits for the guest agent or for signs of booting, and deletes the copy again.
- **Single files**: `whiterctl backup files vault shop --disk disk0 --volume part1 --path /etc` and `backup get` read ext2/3/4, FAT, and NTFS, also in LVM, without starting anything.
- **Protection**: nobody can delete a backup in the first `protect_days`, not even an administrator. `"immutable": true` also has the file system refuse it, if it can.
- **Taking it away**: `"removable": "UUID"` names a disk that is only connected sometimes, `copy_to` in a plan fills it, and `whiterctl backup eject` lets go of it. Where nobody has the old cluster any more, the same `PUT` with `recovery_key` opens the repository.
- **Settings of the host**: `whiterctl config-backup host.wrc` writes an encrypted archive. `whiterd config show --archive host.wrc` shows what is in it, and `whiterd config restore` goes on with it on a new host.
- **Measuring**: `whiterctl benchmark disk local` uses `fio`, and `whiterctl benchmark network node-2` uses `iperf3`.

### `whiterctl`

```bash
whiterctl login home --endpoint https://node-1:8443 --endpoint https://node-1.tailnet.ts.net:8443 -u admin
whiterctl status
whiterctl vm list
whiterctl vm stop 120
whiterctl approvals list            # what others want to do
whiterctl approvals approve 3f2a    # the beginning of the id is enough
whiterctl api GET storage/pools     # everything that has no command of its own
```

The first address that answers is used. If a certificate is not signed by a known authority, its fingerprint is shown once and only this certificate is accepted from then on. `-o json` is for programs. Scripts use `WHITER_ENDPOINT` and `WHITER_TOKEN` with a token of `whiterctl tokens create`.

### Descriptions: `whiterctl apply`

```yaml
project: web
workloads:
  - vmid: 120
    name: shop
    kind: lxc_ct
    vcpus: 2
    memory_mib: 1024
    container:
      template: debian-12.tar.zst
      disk: { size_gib: 8, pool: tank }
      nics: [{ bridge: vmbr0 }]
  - { vmid: 119, state: absent }
settings:
  backup_plans:
    nightly: { repository: vault, calendar: "0 2 * * *", timezone: Europe/Istanbul }
```

`whiterctl plan -f cluster.yaml` shows what would change, and `whiterctl apply` does it. `whiterctl export` describes what exists. What a description leaves out stays as it is, and nothing is deleted only because it is missing. Changes that destroy data need `--allow-data-loss`.

### Terraform and OpenTofu

`terraform-provider-whiter` speaks version 6 of the plugin protocol. It has the resources `whiter_workload` and `whiter_setting` and the data source `whiter_query`. To use it without a registry, name its directory in `~/.terraformrc` or `~/.tofurc`:

```hcl
provider_installation {
  dev_overrides { "whiter/whiter" = "/opt/whiter/bin" }
  direct {}
}
```

```hcl
terraform {
  required_providers { whiter = { source = "whiter/whiter" } }
}

provider "whiter" { cluster = "home" }

resource "whiter_workload" "shop" {
  vmid       = 120
  project_id = "web"
  name       = "shop"
  kind       = "lxc_ct"
  vcpus      = 2
  memory_mib = 1024
  container = {
    template = "debian-12.tar.zst"
    disk     = { size_gib = 8, pool = "tank" }
    nics     = [{ bridge = "vmbr0" }]
  }
}
```

### Language models: `whiter-mcp`

`whiter-mcp` is a server for the Model Context Protocol. `mcp.json` is an example for the settings of a client. It speaks the revision 2026-07-28 and, for clients that begin with `initialize`, 2025-11-25 and 2025-06-18.

```bash
whiterctl tokens create assistant --scope operator --project web --mcp   # goes to WHITER_TOKEN
whiter-mcp --cluster home --mode operator                                # standard streams
WHITER_MCP_TOKEN=... whiter-mcp --http 127.0.0.1:8765                    # http://127.0.0.1:8765/mcp
```

- It uses what `whiterctl login` has saved about the cluster. That login ends after an hour, so give it a token of its own in `WHITER_TOKEN`, in the settings of the client and not in a file that others see.
- It only has tools that change nothing unless it runs with `--mode operator`. The rights of the token count as well.
- Stopping, isolating, and deleting waits until another person approves it with `whiterctl approvals`, even if the cluster does not ask for it. If the model gives up waiting and tries again, the same request is used. `--require-jit-destructive=false` leaves it to the cluster.
- Every call is written to the signed audit log before anything happens, marked as done by a model. If that is not possible, nothing happens.
- A model can neither run commands in a workload, nor approve something, nor create a repository, because it would see the recovery key.

### Limits to know

- All disks are read completely for every backup, although only new blocks are stored, and only blocks of the same workload are recognized. The host of the workload has to reach the repository.
- Single files cannot be taken from XFS, Btrfs, ZFS, or encrypted volumes, nor from an ext file system of an old Linux (without `metadata_csum`) that was in use without a guest agent. Such backups have to be restored as a whole.
- The tests start VMs only. Of containers and stacks they check that everything can be read.
- `protect_days` cannot stop someone who is root on the host from deleting files. Only `immutable`, a share that does not allow it, or a disk in a drawer can.
- The archive of a host does not contain the passphrase of the vault, which is needed to go on with it. Keep it elsewhere.
- Quotas can be changed with a description, but not deleted.
- The Terraform provider can only say in the log that it waits for an approval.

```bash
cargo test -p whiter-api --test api_integration backup
cargo test -p whiter-cli -p whiter-mcp -p whiter-iac
WHITER_TEST_TOFU=/usr/bin/tofu cargo test -p whiter-iac opentofu
```

## Desktop client (Phase 8)

`whiter-desktop` manages a cluster from Windows and Linux. It draws everything itself with `iced` and `wgpu`, so there is no web view and nothing to open in a browser. It speaks only to the API of `whiterd`, like `whiterctl`, and uses the same list of clusters (`clusters.json`).

```bash
cargo run --release -p whiter-desktop
```

- **Overview**: load of all hosts, workloads by project with their CPU and memory, everything about the one that is selected, and what is running below in **Live Tasks**. What happens in the cluster is shown at once, without asking for it again and again.
- **Topology**: hosts, networks, and workloads. A running VM that is dropped on another host moves there.
- **Create**: machines from images, installation media, or empty, system containers, and Compose stacks. Memory is entered in `GB` or `MB`. Keys and passwords come from the vault. Images of the catalog are loaded and checked if they are missing.
- **Backup**, **Network**, and **Settings** cover repositories, plans, restores, bridges, WireGuard, Tailscale, reverse proxy, API tokens, accounts, quotas, alerts, calendar, library, and boot environments.
- `Ctrl+K` finds every workload and every command. Two themes, seven accent colors, Turkish, and English can be changed at any time.
- The login is kept in the credential store of the operating system if that is wanted. Preferences are in `desktop.json` next to `clusters.json`, without any secret.
- Whatever needs an approval waits for it in the background. Requests of others are behind the bell.

### Consoles

Every console is a window of its own, so that several fit on several monitors.

- **Screen** shows what a VM draws, from the firmware on. It needs neither a network nor software in the guest.
- **Terminal** is the serial console of a VM, or a shell in a container or in a service of a stack. A VM shows something there only if its system uses the first serial port (`console=ttyS0` for Linux).
- **Remote desktop** connects directly to an RDP server at an address that the computer can reach. An unknown certificate has to be accepted once.

For programs: `POST /workloads/{vmid}/display` needs an approval for `workload.exec` and returns a ticket for one connection to `/api/v1/display?ticket=...`, which carries the RFB protocol in binary frames. The audit log records when a screen was opened and closed.

### Packages

```bash
scripts/package-desktop-linux.sh       # target/packages: .deb and .AppImage
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-desktop-windows.ps1   # target\packages: .msi
```

Packages for Linux run on systems that are at least as new as the one that builds them. They are not signed. Windows therefore warns before the installation, until the `.msi` is signed with a certificate.

### Limits to know

- There is no SPICE. The screen of a VM comes through `whiterd` instead, without sound, shared clipboard, or USB redirection.
- Remote desktop has no sound, shared clipboard, or drives. Several monitors mean several windows, not one session across all of them.
- Restore points come from backups. There are no snapshots without a repository yet.
- **Restart** shuts a VM down and starts it again, so the program has to stay open until then.
- The API has no list of accounts, so accounts are disabled by name.
- Firewall rules of single workloads are changed with `whiterctl` or a description.
- On Linux the login can be kept only if a service such as GNOME Keyring or KWallet runs.

Tests draw every page without a window, and send what the dialogs create to a real API. `WHITER_PICTURES` keeps the pictures:

```bash
WHITER_PICTURES=/tmp/pictures cargo test -p whiter-desktop
```

The remote desktop is tested with a real server. It needs network level authentication and a text field in the middle of its screen:

```bash
WHITER_TEST_RDP=user:password@host:3389 cargo test -p whiter-console --test rdp -- --ignored
```

## Android client (Phase 9)

The app in `apps/android` manages a cluster from a phone or tablet with Android 8 or newer. It is written with Jetpack Compose and draws everything itself, so there is no web view. Everything that talks to `whiterd` is the same Rust code as in the desktop client: `whiter-ffi` makes `whiter-client` and `whiter-console` available to Kotlin.

- **Overview**: load of the cluster, what needs attention, open approvals, consoles, and **Panic isolation**. The slider cuts a guest off from every network at once.
- **VM / CT**: start, stop, snapshots, restore points, audit log, and consoles of every workload. New machines and containers are created with the button next to the tabs.
- **Net & DR**: Tailscale and Headscale, WireGuard, backups, rescue boot, and the approvals of AI assistants.
- **Settings**: hosts, storage, energy, alert rules, an encrypted copy of the host settings, themes, accent colors, Turkish, and English.
- A widget for the home screen shows the workloads, the load, and the open approvals.
- Logins and tunnels are encrypted with a key of the Android Keystore. With **Lock with fingerprint or face** nobody can read the login before that check. Whatever could do harm asks for the fingerprint, face, or screen lock again.

### Consoles

Screen, shell, serial console, and remote desktop work like those of the desktop client. A row of keys has what the keyboard of a phone lacks, such as `Ctrl`, `Alt`, `Esc`, `Tab`, and the arrows. The keyboard layout of the guests is chosen in the settings (US or Turkish Q).

### WireGuard without another app

The app has WireGuard built in. It needs no VPN permission, and only the app itself uses the tunnel.

- **Net & DR > WireGuard > Connect this phone** adds the phone to a tunnel of the cluster. The key is made on the phone and stays there. The public UDP port of the tunnel has to lead to the host.
- **Connect through WireGuard** at the login reads a `.conf` file as for `wg-quick`. `DNS` lines in it are ignored.
- Inside the tunnel the API has to listen on the same port, and its certificate has to be one whose fingerprint was accepted, because a certificate for a name does not fit an address in the tunnel.

If the Tailscale app runs on the phone, names in the tailnet work as addresses of the cluster.

### Building and packages

Needed are JDK 17, the Android SDK with its NDK, and `rustup target add aarch64-linux-android x86_64-linux-android`. `ANDROID_HOME` or `apps/android/local.properties` names the SDK.

```bash
cd apps/android && ./gradlew testDebugUnitTest assembleDebug     # for trying it out
scripts/package-android.sh                                       # target/packages: .apk and .aab
```

`scripts\package-android.ps1` does the same on Windows. Packages can be installed only if they are signed. The scripts explain how the key is created and take it from `WHITER_ANDROID_KEYSTORE` and `WHITER_ANDROID_KEYSTORE_PASSWORD`. Keep the key: updates have to be signed with the same one.

### Limits to know

- Stacks are created on the desktop or with `whiterctl`. The app operates the ones that exist.
- Backup repositories and backup plans are set up on the desktop.
- Air-gapped mode is an option of `whiterd` (`--air-gapped`) and cannot be switched from a client.
- Remote desktop connects from the phone itself, so the phone has to reach the guest, directly or through the tunnel.
- The widget is refreshed by Android about every quarter of an hour, or later if the phone saves energy.
- Only 64-bit phones are supported.

The tunnel is tested against the WireGuard of a real kernel. This needs root and a network namespace, as for the other tests of networks:

```bash
ip netns add test && ip netns exec test target/debug/deps/real_network-<hash> --ignored a_phone_reaches
```
