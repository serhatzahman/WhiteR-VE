# Cluster, power saving, host updates, and off-site copies

[Türkçe](Kume.md)

![Hosts, workloads, and networks. A running VM that is dropped on another host moves there](images/en/desktop-topology.webp)

Install the daemon on every host [as a service](Getting-Started.md#installing-the-daemon-as-a-service) first.

## Building a cluster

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

### Two hosts and a witness

With two hosts, neither can change anything while the other one is away. A third machine that runs nothing solves this: a **witness** only counts for the majority, so either of the two hosts may fail. Any small x86_64 computer or virtual machine with Debian 13 is enough, as long as it does not run on one of the two hosts.

```bash
apt install --no-install-recommends ./whiter-ve_0.10.0_amd64.deb
echo WHITER_HYPERVISOR=witness >> /etc/whiter/whiterd.env      # and the same WHITER_VAULT_PASSPHRASE as the others
whiterd cluster join --address 10.0.0.3:8444 --token-file /root/invitation
systemctl enable --now whiterd
```

A witness gets no workloads, is never the target of a move or of balancing, and the checkup does not ask it for virtualization. It is marked as a witness in the list of hosts. There is no package for ARM computers yet.

## Moving workloads

![Moving a workload to another host](images/en/desktop-migrate.webp)

`POST /workloads/{vmid}/migrate` with `{"to": "node-2"}` moves a workload together with its disks. `DELETE` stops that.

- VMs keep running. Disks in pools of kind `shared:<directory>` or `rbd` are not copied.
- Containers and stacks have to be restarted for it, which needs `"allow_restart": true`.
- VMs with passed-through devices, paused or isolated VMs, and VMs that run from a rescue medium cannot move while they run. Installation media must exist on both hosts.

## High availability and maintenance

`PUT /workloads/{vmid}/policy` with `{"high_availability": true, "autostart": true, "priority": "high", "pinned": false}` decides what happens to a workload.

- If a host fails, its highly available workloads start on others, in the order of their priority. Their disks must be in shared pools.
- A host that loses the cluster for `--lease-secs` (30) stops these workloads itself. The others wait `--grace-secs` (20) longer. Both must be equal on all hosts.
- A host can also hang without stopping anything. `--watchdog /dev/watchdog` resets it in that case, and with a management controller the cluster switches it off. With neither, a person has to look and use `POST /cluster/nodes/{name}/confirm-down`. A wrong confirmation damages disks, because two hosts would write to them.
- `PUT /cluster/nodes/{name}/maintenance` or `whiterctl maintenance NAME on` empties a host. With `off`, everything that was moved away comes back.

## Balancing and saving energy

- `PUT /cluster/drs` has the `mode` `off`, `manual` (`GET /cluster/drs/recommendations`, `POST /cluster/drs/apply`), or `automatic`, and a `sensitivity` from 1 to 5.
- `POST /cluster/rules` keeps workloads `together` or `apart`.
- `"save_energy": true` empties hosts that are not needed and switches them off, but never fewer than `min_hosts` stay on. They are woken when memory or processors get scarce. This needs a `bmc` (`ipmi` or `redfish`) or `wake_on_lan` in `PUT /cluster/nodes/{name}/settings`. `always_on` excludes a host.
- `GET /cluster/energy?days=30` shows kWh, and costs after `PUT /cluster/energy/price` with `{"per_kwh": 0.31, "currency": "EUR"}`. The power comes from the management controller or the sensors of the host. Hosts without either are not counted.
- `GET /host/health` lists the S.M.A.R.T. state of the disks, temperatures, and the power in watts.

## Groups and calendar

![Calendar](images/en/desktop-schedules.webp)

`POST /cluster/vapps` combines workloads that start in the order of `order` with pauses of `start_delay_secs` and stop in the opposite order. `POST /cluster/schedules` runs something at certain times:

```json
{
  "project_id": "web", "name": "nights", "calendar": "0 22 * * 1-5", "timezone": "Europe/Istanbul",
  "action": {"do": "stop_workloads", "vmids": [100, 101]}
}
```

Other actions are `start_workloads`, `start_vapp`, `stop_vapp`, `enter_maintenance`, `leave_maintenance`, `power_off_node`, `power_on_node`, and `save_energy`.

## Host updates and profiles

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

## Updating all hosts

**Settings > Server > Update all hosts** in the web interface, or `whiterctl update-all start`, installs a new version on one host after the other. The next host starts only after the one before runs the new version again, and the host that decides for the cluster comes last. Workloads keep running while a host is updated. With **Move the guests away first** each host is put into maintenance and emptied before, which is slower and needs room on the other hosts.

```bash
whiterctl update-all status            # which host runs which version, and how far it is
whiterctl update-all start --no-empty  # the newest version, without moving workloads
whiterctl update-all stop              # do not go on to the next host
```

If a host fails, the others are left alone, and the plan waits until an administrator starts it again or removes it.

## Copies at another site

A host or cluster can send copies of its workloads to another one without being in the same cluster.

1. The receiving host runs with `--replica-dir /srv/replicas`. `POST /replication/sources` with `{"name": "istanbul", "protect_days": 14}` answers with a token, which is shown only once.
2. The sending side stores it: `PUT /replication/sites/ankara` with `url`, `token`, and `certificate_sha256` for a self-signed certificate.
3. `PUT /workloads/{vmid}/replication` with `{"site": "ankara", "every_minutes": 60, "keep": 24}` starts it. `POST` copies at once.
4. If the first site is lost, `POST /replication/replicas/istanbul/{id}/promote` with a `vmid` and a `project_id` makes a stopped workload out of the newest copy, or of `point`. `pools` and `networks` translate names that differ.

The web interface has all of this for administrators: **Backup > Other sites** stores where copies are sent, **Backup > Clusters that send here** lets another cluster send and shows its token once, the copies that have arrived are listed below with **Make a workload of it**, and the menu of a workload has **Copy to another site**.

- All disks are copied as they were at one moment. The guest agent freezes the file systems for it.
- Only blocks that are new to the site are sent. They are encrypted there with a key of the receiving host. Without its data directory and its vault passphrase, the copies cannot be read.
- `protect_days` keeps copies even if the sending side is taken over by an attacker, because it cannot delete them.

## Plans for a disaster

On a host that receives copies, a plan says which copies become workloads when the other site is lost, in which order they start, and how long each one gets before the next one follows. The web interface has them under **Backup > Disaster plans**.

```bash
whiterctl recovery copies                                      # the copies that are here
whiterctl recovery add office --copy db=60 --copy web --copy mail
whiterctl recovery try office                                  # try it out, at any time
whiterctl recovery clean-up office                             # remove what the test has made
whiterctl recovery run office                                  # the real thing
```

A test makes copies with a name and an identity of their own, which reach nobody: network cards of VMs lead nowhere, containers have none, and stacks stay stopped. With `--test-bridge`, the workloads of a test reach each other through that bridge and nothing else, if the bridge has no way out.

## Limits to know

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
