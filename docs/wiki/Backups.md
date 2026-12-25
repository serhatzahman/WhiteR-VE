# Backups

[Türkçe](Yedekleme.md)

![Repositories, plans, and restore points](images/en/desktop-backup.webp)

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

## Limits to know

- All disks are read completely for every backup, although only new blocks are stored, and only blocks of the same workload are recognized. The host of the workload has to reach the repository.
- Single files cannot be taken from XFS, Btrfs, ZFS, or encrypted volumes, nor from an ext file system of an old Linux (without `metadata_csum`) that was in use without a guest agent. Such backups have to be restored as a whole.
- The tests start VMs only. Of containers and stacks they check that everything can be read.
- `protect_days` cannot stop someone who is root on the host from deleting files. Only `immutable`, a share that does not allow it, or a disk in a drawer can.
- The archive of a host does not contain the passphrase of the vault, which is needed to go on with it. Keep it elsewhere.

```bash
cargo test -p whiter-api --test api_integration backup
```
