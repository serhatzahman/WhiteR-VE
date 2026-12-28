# Snapshots and graphs

[Türkçe](Anlik-Goruntu-ve-Grafikler.md)

## Snapshots

![Snapshots of a virtual machine](images/en/desktop-snapshots.webp)

A snapshot remembers the disks of a virtual machine, a container, or a stack as they are, within seconds. Take one before an update or an experiment, and go back if something goes wrong.

```bash
whiterctl snapshots take 120 before-update --description "Before version 5"
whiterctl snapshots list 120
whiterctl workloads stop 120
whiterctl snapshots restore 120 before-update
whiterctl snapshots delete 120 before-update
```

In the desktop app they are in the tab **Snapshots** of a workload, in the Android app on its page. For programs: `GET` and `POST /workloads/{vmid}/snapshots`, `POST /workloads/{vmid}/snapshots/{name}/restore`, `DELETE /workloads/{vmid}/snapshots/{name}`.

- **A snapshot is no backup.** It is on the same disks as the workload and is lost together with them. [Backups](Backups.md) are elsewhere.
- Going back loses everything that was written since then, so it asks first and needs an approval, like deleting. The workload has to be stopped. If going back is interrupted, the workload does not start until it has been done again.
- Snapshots taken while a machine runs are as good as the state after a power failure, which journaling file systems survive. With the QEMU guest agent, the file systems of a VM are written out before. A snapshot of a machine that is switched off is complete in any case. The list says which kind each one is.
- **Clone** next to a snapshot makes a new workload with the state of that time, while the original goes on: `whiterctl workloads clone 120 125 shop-test --snapshot before-update`. That is a way to try something, or to look for a file that was deleted.
- There can be 32 per workload. They cost little at first, and then as much as has changed since.

| Pool | While running | Going back |
| --- | --- | --- |
| ZFS | everything | only to the newest one. Delete newer ones first |
| LVM-Thin, Ceph RBD | everything | to every one |
| Directory (`qcow2`) | virtual machines. Containers and stacks have to be stopped | to every one |

### Limits to know

- Only the disks are remembered, not the memory, and not the hardware, the network cards, or the settings of the firmware. For stacks, the Compose file of that time comes back as well.
- A disk with snapshots cannot be moved to another pool, and a workload with snapshots only moves to another host if both share the storage.

## Graphs

![What a virtual machine has used within a day](images/en/desktop-graphs.webp)

Every host records once a minute what it and its workloads use: processor, memory, disks, network, and the power of the host if it can be measured. The apps show it under **Measurements**, on the page of a workload and in the overview. The CPU of a workload is a share of all its processors. Point at a graph, or touch it, for the values at that moment.

```bash
whiterctl history 120 --range week       # hour, day, week, month, year
whiterctl history --node node-1
whiterctl history 120 --output json      # every step
```

`GET /workloads/{vmid}/history?range=day` is for everybody who can see the workload, `GET /host/history?range=day` for administrators.

| Range | One value for every |
| --- | --- |
| Hour | minute |
| Day | 5 minutes |
| Week | half hour |
| Month | 2 hours |
| Year | day |

Values are averages of their time. For the processor there is also the peak. The records are in `history.redb` in the data directory of each host, stay small, and end after a year. Where a workload was on several hosts, their parts are put together.

### Limits to know

- The apps show the processor of a workload as a share of all its processors. `whiterctl`, the API, and alert rules count one processor as 100 %, so that a machine with four can reach 400 % there.
- The traffic of VM disks on Ceph is not counted, and neither is that of network cards in `user` mode.
- Records are not part of backups, and those of a host are gone together with it. For more than that, there is `/metrics` for Prometheus.
