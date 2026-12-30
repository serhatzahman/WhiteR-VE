# Backups of your computers

[Türkçe](Bilgisayar-Yedekleri.md)

A host can also keep the files of laptops and desktops. `whiterctl`, the same program that controls the cluster, cuts the chosen folders into pieces and sends only the pieces that the host does not have yet. The second backup of the same folder takes seconds if little has changed, and files that several backups have in common are stored once. On the host everything is encrypted.

## The first backup

`whiterctl` runs on Windows and Linux. Every [release](https://github.com/serhatzahman/WhiteR-VE/releases) has it as `whiterctl-…-windows-x64.zip` and `whiterctl-…-linux-x86_64.tar.gz`. Unpack the archive and start the program from a terminal in that folder, or put it into a folder that the terminal searches. Nothing is installed. Windows may warn at the first start, because the program is not signed.

```bash
whiterctl login home --endpoint https://192.168.1.10:8443 -u ayse     # once
whiterctl pc backup "C:\Users\ayse\Documents" "C:\Users\ayse\Pictures"
```

- The computer is known by its own name. `--name laptop-ayse` chooses another one.
- `--exclude "*.tmp" --exclude node_modules` leaves out files and folders by name or by path. `*` stands for anything.
- Files that have the same size and the same time of change as last time are not read again. `--reread` reads everything.
- Files that are locked or may not be read are left out, counted, and named. The rest is still backed up.
- Links are not followed, so nothing is backed up twice.

The account needs the role **operator** or **administrator**. A computer belongs to the account that sent its first backup: other people neither see it nor can they send under its name. Administrators see all computers.

## Getting files back

```bash
whiterctl pc list                                           # computers, backups, sizes
whiterctl pc files laptop-ayse --under Documents/letters    # what is in the newest backup
whiterctl pc restore laptop-ayse --to D:\back               # everything of the newest backup
whiterctl pc restore laptop-ayse --to D:\back --under Documents/letters/2025 --snapshot 20261230T020000Z-1a2b
```

Files that exist already in the target folder are left alone unless you add `--overwrite`. The time of change comes back with each file. A backup of another computer can be restored on any computer that is logged in with the same account.

## Every night by itself

Create a token for the computer, so that no password has to be stored: `whiterctl tokens create laptop --scope operator`. Then let the system run the command.

**Windows** (Task Scheduler, once in a terminal):

```powershell
setx WHITER_TOKEN "the-token"
schtasks /Create /SC DAILY /ST 20:00 /TN "WhiteR backup" /TR "whiterctl pc backup C:\Users\ayse\Documents --cluster home"
```

**Linux** (`crontab -e`):

```bash
0 20 * * * WHITER_TOKEN=the-token whiterctl pc backup /home/ayse --exclude .cache --cluster home
```

## On the host

The web interface shows the computers under **Backup > Computers**, with the time of the newest backup, how much room they take, and how many files could not be read. Backups and whole computers can be deleted there.

- `whiterctl pc settings --keep 30` sets how many backups of each computer stay. Older ones go when a new one has arrived. 30 is the default.
- `whiterctl pc settings --dir /depo/computers` chooses where they are kept. A storage pool with much room is a good place. Without it they are in `computers` below the data directory of the host (`--computer-dir` of `whiterd`).
- `whiterctl pc delete laptop-ayse --snapshot ID` deletes one backup, without `--snapshot` the computer with everything.

## Limits to know

- There is no program for phones. Photos of a phone get to the host through a [shared folder](Shared-Folders.md) or an application such as Nextcloud or Immich from the [app store](Apps.md), and are backed up with the workload.
- It is a backup of files, not of a whole system: Windows itself, installed programs, and open databases are not restored to a working state by it. Files that are open while they are read may be stored half-changed.
- Rights of Windows (ACL), alternate data streams, and links are not kept. On Linux the permission bits are kept, owners are not.
- The backups of computers are in one directory of one host. They do not move with a workload, and they are not part of the backup plans of the cluster. If that directory is lost, they are lost: put it on a pool with a mirror, or copy it elsewhere.
- After a change of the directory, the old backups stay where they were and are not shown until somebody moves them into the new one.
- The key that encrypts them is in the encrypted state of the host. Keep an [archive of the settings of the host](Backups.md) and the passphrase of its vault: without them nobody can read these backups after the host is lost.
- Nothing warns yet when a computer has not sent a backup for a long time, apart from the colour of its line in the web interface after seven days.

```bash
cargo test -p whiter-api --test api_integration computers
cargo test -p whiter-cli the_files_of_a_computer
```
