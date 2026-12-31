# Shared folders

[Türkçe](Paylasilan-Klasorler.md)

A shared folder is a folder of a host with several uses at the same time: Windows, macOS, Linux, and phones open it as a network drive, and applications such as Jellyfin get it as a volume. Films that are copied to the drive are in Jellyfin right away.

![Shared folders and accounts of the network drives](images/en/desktop-shares.webp)

## Making one

Under **Settings > Shared folders** in the desktop app, **Storage > Shared folders** in the web interface, **Menu > Shared folders** on the phone, or with the command line:

```bash
whiterctl shares set-account anna                          # asks for a password
whiterctl shares save films --project home --open --account anna
whiterctl shares save photos --project home --path /mnt/disk2/photos --account anna --read-only
whiterctl shares list
```

- Without a path the host makes a new folder in `/srv/whiter`. Existing folders can be anywhere below `/srv`, `/mnt`, or `/media`, so mount a disk of your own there.
- **Let everybody write in it** (`--open`) changes the permissions of the folder. Most applications need it, because they run with user ids of their own.
- Accounts for network drives exist only for that. They cannot log in to WhiteR VE.

## Opening it as a network drive

| | |
| --- | --- |
| Windows | Type `\\192.168.1.10\films` into the address bar of the Explorer, or choose **Map network drive** |
| macOS | **Finder > Go > Connect to Server**, `smb://192.168.1.10/films` |
| Linux | `smb://192.168.1.10/films` in the file manager |
| Phones | Any file manager that knows SMB |

The drive uses port 445 of the host. Computers have to reach it, also in the firewall of the host if there is one. Never open this port to the internet. From outside, use WireGuard or Tailscale.

## In applications

Jellyfin, Navidrome, Audiobookshelf, and others in the [app store](Apps.md) ask for a shared folder. A Compose file of your own names it as an external volume:

```yaml
services:
  player:
    image: docker.io/jellyfin/jellyfin:10
    volumes: ["films:/media:ro"]
volumes:
  films: { external: true, name: films }
```

A stack can only use folders of its own project.

## In a virtual machine

A VM gets a shared folder of its project as a disk-less file system (virtiofs), which is much faster than a network drive and needs no network. Stop the VM, choose **Give a shared folder** in its menu, and start it. Up to four folders, each read-only if you like. In the guest:

```bash
mount -t virtiofs films /mnt/films          # the name of the folder is the tag
```

Windows guests need WinFsp and the virtio drivers (`virtio-win`), whose service **VirtIO-FS** shows the folder as a drive.

- The folder is on the host of the VM, so such a VM cannot move to another host and cannot become a template.
- Not together with dynamic memory.
- Root in the guest writes files as root of the host inside the folder. Give a folder only to guests you trust with its content.
- Backups and exports of the VM do not contain the folder.

## What a host needs

Hosts from the ISO of version 0.6.0 or later have everything, and those of 0.10.0 or later also what folders in virtual machines need (`apt install virtiofsd` on others). On others, `apt install samba` is needed for network drives. Debian then starts a file server of its own, which has to make room: `systemctl disable --now smbd nmbd`. `--share-dir` (`WHITER_SHARE_DIR`) and `--share-root` (`WHITER_SHARE_ROOTS`) choose other places for the folders.

## Limits to know

- **Backups of workloads do not contain what is in shared folders.** Nothing else copies them either.
- A folder belongs to one host. Stacks that use one cannot move to another host.
- Folders are not found by themselves in the network view of Windows. Type the address.
- Links that lead out of the folder are not followed, and SMB 1 of very old devices is not supported.
- Deleting a shared folder keeps its files on the host.
