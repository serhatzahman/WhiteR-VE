# Containers and Compose stacks

[Türkçe](Konteynerler-ve-Stackler.md)

Both need `whiterd` to run as root on a host with cgroups v2, set up by [`scripts/setup-ubuntu-dev.sh`](https://github.com/serhatzahman/WhiteR-VE/blob/master/scripts/setup-ubuntu-dev.sh). If something is missing, `whiterd` starts anyway, says what in its log, and refuses only workloads of that kind. `--hypervisor containers` starts without KVM, for hosts that cannot run virtual machines.

Every container and every stack has its own disk in one of the storage pools, optionally encrypted, its own range of 65,536 unprivileged user ids, and its own limits for CPU and memory. No container ever runs with ids of the host. They keep running while `whiterd` restarts, given `KillMode=process` in the [service](Getting-Started.md#installing-the-daemon-as-a-service).

## System containers

![Creating a system container](images/en/desktop-create-ct.webp)

```json
{
  "vmid": 200, "project_id": "default", "name": "web", "kind": "lxc_ct",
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
- Without `address`, the container asks a DHCP server, such as that of `whiterd` in a network with [automatic addresses](Networks.md#automatic-addresses-and-names).
- `tailscale` joins the tailnet on the first start. Unless the template already has Tailscale, the container installs it with the installer from tailscale.com, so it needs internet access. The MagicDNS name then appears as `tailscale_dns`.
- `nesting` is on by default, because current distributions sandbox their own services with it. `tun` provides `/dev/net/tun` for VPN software.

### USB devices of the host

A system container can use USB devices that are plugged into its host, for example a Zigbee stick for a smart home or a printer. Stop the container and choose **USB devices of the host** in its menu, or send `PUT /workloads/{vmid}/usb-devices` with `{"devices": [{"vendor_id": 4292, "product_id": 60000}]}`. `lsusb` on the host shows both numbers in hexadecimal, and the API takes them as decimal ones: 4292 and 60000 are `10c4:ea60`.

- The container gets the device files (`/dev/ttyUSB0`, `/dev/ttyACM0`, `/dev/hidraw0`, `/dev/bus/usb/...`, cameras, printers). USB disks are not handed over.
- The device has to be plugged in when the container starts, and a device that was plugged in again needs a restart of the container.
- Only administrators may give devices, up to four per container, and such a container cannot move to another host.

## Stacks

![Creating a stack from a Compose file](images/en/desktop-create-stack.webp)

Well-known software does not need a file: it is in the [app store](Apps.md).

A stack takes a Compose file and runs it with Podman. Creating and changing stacks answers with a task.

```json
{
  "vmid": 300, "project_id": "default", "name": "shop", "kind": "oci_compose",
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
- The file may use images, commands, environment, ports, named volumes, `tmpfs`, networks, health checks, dependencies with conditions, restart policies, limits, and external secrets. [Shared folders](Shared-Folders.md#in-applications) are external volumes. Everything else is refused with the reason instead of being ignored. That includes whatever would reach the host: bind mounts, `privileged`, host namespaces, and devices. `build` is refused too, so images have to be built elsewhere.
- Every stack has private networks from `--stack-network` (default `10.128.0.0/12`), and stacks cannot reach each other except through published ports. `whiterd` ensures this with its own nftables table `whiter_stacks`, which is restored whenever a stack starts. Ports below 1024 cannot be published, except those in `--stack-service-port` (by default 53 and 853 for DNS), and neither can the port of `whiterd` and `--reserved-port`. Such a port has to name an address of the host (`"192.168.1.10:53:53/udp"`), because `whiterd` answers at port 53 of its own networks.
- Images come only from the registries in `--registry`. Archives made with `podman save` or `docker save` can be uploaded to the library as `container_image` and named in `image_archives`. With `--air-gapped` they are the only source.
- `GET .../services` shows the state and health of every service.

## Operating both

- `PUT /workloads/{vmid}/limits` changes CPU and memory immediately.
- **Enlarge disk**, or `whiterctl workloads grow 300 --size 80`, makes the disk larger while the container or stack is stopped. The space can be used at the next start.
- **Clone** copies a stopped container or stack, or one of its [snapshots](Snapshots-and-Graphs.md) while it runs: `whiterctl workloads clone 300 310 shop-test`. Applications of the [store](Apps.md) get free ports. For other stacks, change the ports in the Compose file that is shown.
- `GET .../logs?service=web&lines=200` and `GET .../usage` show logs and usage.
- `POST /workloads/{vmid}/terminal` opens a shell as the root user of the container, of the stack or of one service of it, and for a VM its serial console. It needs an approved JIT ticket for `workload.exec` and returns a ticket for one connection to `/api/v1/terminal?ticket=...`. Binary frames carry the terminal, and `{"cols": 120, "rows": 40}` as text changes its size. The audit log records when it was opened and closed, but not what was typed.
- `isolate` disconnects the network at once, even while a deployment is running. The processes keep running for an investigation, and services of an isolated stack are not started again.

## Tags and notes

Every workload, virtual machines too, can have tags such as `home`, `work`, or `test`, and free text. Tags filter the lists, choose what a [backup plan](Backups.md) covers, and let one command act on several workloads:

```bash
whiterctl workloads label 120 --add home --notes "Photos of the family"
whiterctl workloads list --tag home
whiterctl workloads stop --tag home
```

For programs it is `PUT /workloads/{vmid}/labels` with `{"tags": ["home"], "notes": ""}`, and `labels` in descriptions and in Terraform. There can be 16 tags. Notes are not encrypted, and everybody who can see the project can read them, so keep passwords in the vault.

## Limits to know

- Programs that ask the kernel instead of `/proc` see all CPUs and the memory of the host. The limits apply nevertheless.
- Services are restarted and checked only while `whiterd` runs.
- Podman keeps the secrets of a stack readable on the disk of the stack. Use `encrypted` where that matters. Values in `variables` and in the Compose file can be read by everybody who can see the workload.
- Changing the networks of a stack replaces all its containers.
- When a storage pool runs full, containers on it get I/O errors. Watch it with an alert rule on `zfs_capacity_pct`.
- Containers cannot be moved to another pool yet. In pools that are a directory, they have to be stopped for a [snapshot](Snapshots-and-Graphs.md).
- Disks never get smaller again. Encrypted ones cannot be cloned.
- The copy of a stack downloads its images again, and reads the same shared folders as the original.
- A stack that uses a [shared folder](Shared-Folders.md) cannot move to another host.
- The join to a real tailnet has only been tested with a stand-in for Tailscale.

The tests with real containers run as root on a disposable machine, since they create disks, bridges, and firewall rules. The archives are `alpine.tar.xz`, `debian.tar.zst`, and `ubuntu.tar.xz` as templates, and `alpine.tar` (`alpine:3.20`) and `nginx.tar` (`nginx:alpine`) as images:

```bash
export WHITER_TEST_TEMPLATES=/root/templates WHITER_TEST_BRIDGE=lxcbr0
export WHITER_TEST_ARCHIVES=/root/archives WHITER_TEST_CONTAINER_DIR=/root/files
cargo test -p whiter-lxc -p whiter-oci -- --ignored
cargo test -p whiter-daemon --test whiterd_process -- --ignored containers::
```
