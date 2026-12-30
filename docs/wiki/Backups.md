# Backups

[Türkçe](Yedekleme.md)

![Repositories, plans, and restore points](images/en/desktop-backup.webp)

A repository is a directory on a disk, a network share, a removable disk, a bucket in the cloud, or a folder on any server with SSH. Backups in it are encrypted, compressed, and contain only what the ones before do not have yet.

1. `PUT /backup/repositories/vault` with `{"path": "/srv/backup", "retention": {"last": 7, "weekly": 4}, "protect_days": 14}` creates it. The answer contains the **recovery key**. It is shown only once, and without it nobody can read the backups if the cluster is lost.
2. `whiterctl backup run 120 vault` makes a backup now. Running VMs go on, and the guest agent freezes their file systems for a moment. Containers and stacks must be stopped.
3. `PUT /backup/plans/nightly` with `{"repository": "vault", "calendar": "0 2 * * *", "timezone": "Europe/Istanbul", "select": {"all": true}, "test": {}, "host_config": true}` does it every night.

- **Fast backups**: of a running VM, only the parts that have changed since the last backup are read. [Below](#limits-to-know) is when the whole disk is read anyway.
- **Plans by tag**: `"select": {"tags": ["home"]}` covers every workload with that [tag](Containers-and-Stacks.md#tags-and-notes), also those that get it later. `all`, `projects`, and `vmids` work as before.
- **Going on at once**: `whiterctl backup restore vault shop --vmid 300 --as-copy --instant --start` starts a VM directly from the backup and copies its disks while it runs. Its pools have to be directories.
- **Tested backups**: `whiterctl backup test vault shop`, or `test` in a plan, starts the backup without any connection to the outside, waits for the guest agent or for signs of booting, and deletes the copy again.
- **Single files**: `whiterctl backup files vault shop --disk disk0 --volume part1 --path /etc` and `backup get` read ext2/3/4, FAT, and NTFS, also in LVM, without starting anything.
- **Protection**: nobody can delete a backup in the first `protect_days`, not even an administrator. `"immutable": true` also has the file system refuse it, if it can.
- **Taking it away**: `"removable": "UUID"` names a disk that is only connected sometimes, `copy_to` in a plan fills it, and `whiterctl backup eject` lets go of it. Where nobody has the old cluster any more, the same `PUT` with `recovery_key` opens the repository.
- **Settings of the host**: `whiterctl config-backup host.wrc` writes an encrypted archive. `whiterd config show --archive host.wrc` shows what is in it, and `whiterd config restore` goes on with it on a new host.
- **Measuring**: `whiterctl benchmark disk local` uses `fio`, and `whiterctl benchmark network node-2` uses `iperf3`.

## In the cloud or on another server

Everything is encrypted on the host before it leaves, so the provider only sees names of files without a meaning, their sizes, and when they come. The desktop app has a form for it. The same with `whiterctl`:

```bash
# Amazon S3, Backblaze B2, Cloudflare R2, Wasabi, Hetzner Object Storage, MinIO, ...
whiterctl backup add cloud --s3 https://s3.eu-central-003.backblazeb2.com --bucket my-backups \
  --access-key 003abc --last 7 --weekly 4        # asks for the secret key

# A NAS, a Hetzner Storage Box, or any other server with SSH
whiterctl backup add box --sftp u123@u123.your-storagebox.de:whiter --port 23 --key-file ~/.ssh/backup
```

- With SFTP the key of the server is shown first, and you compare it with what the provider names. It is remembered, and a server with another key is refused.
- Keep a repository at home and let a plan bring the backups out: `"repository": "vault", "copy_to": "cloud"`. Restoring at home stays fast, and a fire does not take both.
- All hosts of the cluster use the repository with the login stored in the vault of the cluster. Give that login access to this bucket or this folder only.
- If the bucket keeps old versions, as B2 does without being asked, set its lifecycle rule to "keep only the last version", or deleted backups go on costing money. Object Lock works too: what is deleted then only disappears when its lock has run out.
- Starting a VM directly from a far repository works, but every block comes through your internet connection. Restore it normally if the machine is large.
- After a disaster, a new cluster opens the repository with `whiterctl backup add` and `--recovery-key-file`.

## How well is everything protected?

**Backup > Protection (3-2-1)** in the web interface, or `whiterctl backup protection`, measures every workload against the old rule of three copies on two kinds of storage with one of them somewhere else, and gives the cluster a score out of 100. Only what happens regularly counts: backup plans and [copies at another site](Cluster.md#copies-at-another-site). A backup that someone made once by hand protects nothing next month.

| Level | What it means |
| --- | --- |
| None | No backup at all |
| Weak | The only backups are on the host of the workload itself, or the newest one is old |
| Fair | A backup is away from the host, but there is only one place, none far away, or the last run failed |
| Good | Two places, one of them somewhere else, and the last run worked |

It also says when no backup is locked against deleting, and when none has been [tested](#backups).

**Unusual backups**: when much of a disk has changed since the backup before, and nearly all of what changed looks like noise, the backup is marked and a [notification](Notifications.md) is sent. That is what a disk looks like after ransomware has encrypted its files. Keep the older backups until it is clear what happened. Encrypting a disk on purpose, or filling it with compressed files, looks the same.

The files of laptops and desktops have a page of their own: [Backups of your computers](Computer-Backups.md).

## Limits to know

- Only new blocks are ever stored. **Reading** only what has changed works for running VMs: QEMU remembers it in a dirty bitmap. The whole disk is read after the VM has been started again, has moved to another host or pool, or after a backup that has failed, and at least every 30 days. It is always read of VMs that are switched off, of containers and stacks, and for copies to another cluster. Only blocks of the same workload are recognized. The host of the workload has to reach the repository.
- Single files cannot be taken from XFS, Btrfs, ZFS, or encrypted volumes, nor from an ext file system of an old Linux (without `metadata_csum`) that was in use without a guest agent. Such backups have to be restored as a whole.
- The tests start VMs only. Of containers and stacks they check that everything can be read.
- `protect_days` cannot stop someone who is root on the host from deleting files. Only `immutable`, a share that does not allow it, or a disk in a drawer can.
- The archive of a host does not contain the passphrase of the vault, which is needed to go on with it. Keep it elsewhere.

```bash
cargo test -p whiter-api --test api_integration backup
```
