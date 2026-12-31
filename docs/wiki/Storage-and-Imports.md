# Storage, templates, and imports

[Türkçe](Depolama-ve-Aktarma.md)

## Storage pools

![Disks, storage pools, and boot environments of a host](images/en/desktop-hosts.webp)

`--storage-pool NAME=LOCATION` accepts these locations:

| Location | Storage | Linked clones |
| --- | --- | --- |
| `/srv/nvme` | qcow2 files in a directory, which can be on NFS | backing file |
| `zfs:tank/whiter` | one zvol per disk below an existing dataset | ZFS clone |
| `lvmthin:vg0/thin` | one thin volume per disk in an existing thin pool | thin snapshot |
| `rbd:vms`, `rbd:user@vms` | one RBD image per disk, using `/etc/ceph/ceph.conf` | RBD clone |
| `shared:/mnt/shared` | a directory that all hosts of a cluster have mounted | backing file |

These pools must already exist, and all but directories need root privileges and the tools of the storage system. Disks move between pools of any kind while the VM runs (`POST /workloads/{vmid}/disks/{disk}/move`). `GET /storage/pools` shows the capacity, and alert rules on `zfs_capacity_pct` use the fullest pool of any kind.

### A new pool from a spare disk

A whole disk that nothing uses becomes a ZFS pool without any work on the host:

- In the web interface: **Storage > Add a disk**.
- On the command line: `whiterctl disks` lists the free disks, and `whiterctl disks use sdb --name tank` makes the pool `tank` out of one. A disk that is not empty also needs `--erase`, and everything on it is lost.

Only disks that are not mounted, belong to no pool, and have at least 8 GB are offered. The service of the host starts again afterwards to use the pool, which takes a few seconds. Workloads keep running, and the apps reconnect by themselves. Nothing is started while a backup or another long task runs.

If such a disk is missing when the host starts, the host starts without that pool and says so in a notice and in the [checkup](Looking-After-a-Host.md#checkup). The desktop and Android apps cannot add disks yet.

### Storage of a NAS or another server

A host mounts a folder that another computer offers over **NFS** or **SMB**, now and after every restart, and can keep the disks of workloads in it:

- In the web interface: **Storage > Network storage > Add folder**. The desktop app lists the folders of a host and whether their server answers, under **Settings > Hosts**.
- On the command line:

```bash
whiterctl folders                                             # what is mounted, and whether the server answers
whiterctl folders add nas --kind nfs --address 10.0.0.9 --path /volume1/machines --pool
whiterctl folders add media --kind smb --address 10.0.0.9 --path media --username whiter
whiterctl folders remove nas
```

The folder is mounted at `/mnt/whiter/NAME`. With `--pool` it also becomes a storage pool of that name, and with `--shared` a pool that all hosts of a cluster use, so that workloads move between them without their disks being copied. Add the same folder on every host for that. The password of an SMB account is kept in a file that only root can read.

A disk that a server offers over **iSCSI** joins the free disks of the host and becomes a pool like a disk inside it:

- In the web interface: **Storage > Network storage > Connect to a server**.
- On the command line:

```bash
whiterctl iscsi                                               # the name of this host, and where it is logged in
whiterctl iscsi discover 10.0.0.9
whiterctl iscsi login 10.0.0.9 iqn.2004-04.com.nas:machines   # --username for a server that asks (CHAP)
whiterctl disks use sdc --name san
```

Hosts from the ISO of version 0.10.0 or later have what this needs. On others: `apt install nfs-common cifs-utils open-iscsi`. If the server is away when the host starts, the host starts without that pool and the checkup reports it. Once the server answers again, restart the service of the host (`systemctl restart whiterd`, workloads keep running) to get the pool back. If the server goes away while the host runs, its folder is shown as away and its pool as offline, and both come back by themselves when the server answers again. The desktop and Android apps cannot add them yet.

### When will it be full?

Once there are records of at least three days, every pool has an estimate such as **Full in about 12 days at this rate**. A [notice](Notifications.md) tells you when 14 days or less are left. `whiterctl storage` shows the same on the command line, and the page **Storage** of the web interface also has a graph of the past (`GET /storage/pools/{name}/history?range=month`).

The estimate follows the growth of the last days. A single large copy or deletion hardly changes it, but it cannot know what you will do tomorrow.

## Templates and clones

- `POST /workloads/{vmid}/template` turns a stopped VM into a golden image. This cannot be undone, and a template can only be cloned or deleted. Generalize the guest first (`cloud-init clean`, `sysprep`): clones otherwise share its machine id and SSH host keys.
- `POST /workloads/{vmid}/clone` copies a stopped VM in the background. Clones of a template share its blocks unless `linked` is `false`, another `pool` is given, or the clone is encrypted. VMs with encrypted disks or a vTPM cannot be cloned.
- `"snapshot": "<name>"` copies a [snapshot](Snapshots-and-Graphs.md) instead, for which the VM may run. Containers and stacks are [cloned](Containers-and-Stacks.md#operating-both) in the same way.

## Enlarging disks

**Enlarge disk** in the apps, `whiterctl workloads grow 120 --disk disk0 --size 80`, or `PUT /workloads/{vmid}/disks/{disk}/size` with `{"size_gib": 80}`. A VM can go on running. Afterwards, extend the partition and the file system within the guest: images of the catalog do it by themselves at the next start, and Windows has **Disk Management** for it. Disks never get smaller. Encrypted disks on ZFS, LVM, or Ceph need the VM to be stopped.

Clones, imports, and downloads answer with a task, whose progress and result are at `GET /tasks/{id}`. Tasks are lost when `whiterd` restarts. An interrupted import or clone has to be deleted and started again.

## Library and catalog

![Library and verified catalog](images/en/desktop-images.webp)

Images, ISOs, container templates, image archives for stacks, and imports live in `<data-dir>/images`, `iso`, `templates`, `archives`, and `import`, or wherever `--image-dir`, `--iso-dir`, `--template-dir`, `--archive-dir`, and `--import-dir` point. Administrators can also upload them:

```bash
curl -T debian.iso -H "Authorization: Bearer $TOKEN" \
  "https://host:8443/api/v1/library/iso/debian.iso?sha256=<checksum>"
```

`POST /catalog/{id}/download` fetches one of the known files in `GET /catalog`. Every download has to match its SHA-256 checksum before it appears in the library. `--catalog` adds own entries from a JSON file. `--catalog-mirror` takes a directory or HTTP address that holds the files under their `file_name`, and `--air-gapped` rules out any other source.

## Importing from other hypervisors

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
