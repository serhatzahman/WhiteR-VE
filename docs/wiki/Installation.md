# Installing from the ISO

[Türkçe](Kurulum.md)

The ISO turns an empty computer into a WhiteR VE host with Debian 13. It contains everything, so that the installation needs no internet.

## What is needed

- A 64-bit computer with UEFI and a processor with VT-x or AMD-V, 4 GB of memory (8 or more are better), and at least one disk with 16 GB
- Hardware virtualization switched on in the BIOS setup (Intel Virtualization Technology, VT-x, or SVM Mode). Many computers are sold with it switched off. The host also runs without it, but then only containers and applications, and it says so in a notice
- A wired network card
- **Secure Boot has to be off**, because it does not let Debian load ZFS
- A USB stick with 2 GB

[Download the ISO](https://github.com/serhatzahman/WhiteR-VE/releases) and write it to the stick with [Rufus](https://rufus.ie) (choose **DD image** when it asks), balenaEtcher, or on Linux with `dd if=whiter-ve-0.10.0-amd64.iso of=/dev/sdX bs=4M status=progress`. Then start the computer from it.

## The questions

1. Language, keyboard, and time zone.
2. **System disks.** Everything on the chosen disks is erased. Several disks can be a mirror, RAID 10, RAID-Z1, or RAID-Z2. The host then also starts after the failure of a disk. A mirror is only as fast and as large as its slowest and smallest disk, so a hard disk and an SSD together work like two hard disks. If a disk is missing in the list, see [below](#if-something-goes-wrong).
3. Name of the host, network card, and address. A fixed address is better, because the apps look for the host there. What the router has given to the card for now is suggested. Make sure that the router gives it to nobody else.
4. Password of `root`, and whether it is good for SSH.
5. Whether you are the only administrator. If not, another administrator has to approve whatever stops or deletes something.
6. Passphrase of the vault, if the host should join an existing cluster.
7. An auth key of Tailscale, if you use it.
8. From where the [web interface](Web-Interface.md) may be opened: from the network that the host is in, or only through Tailscale or WireGuard. This can be changed later.

Before anything is erased, a summary has to be confirmed. The last screen shows the address, the first password of `admin`, the passphrase of the vault, and the fingerprint of the certificate. `root` also finds them in `/root/whiter-first-login.txt`.

## The first login

Open the [desktop app](Desktop-App.md) or the [Android app](Android-App.md), enter `https://<address>:8443` and `admin`, and compare the fingerprint. The first password has to be changed. The [web interface](Web-Interface.md) works without an app. With the command line:

```bash
whiterctl login home --endpoint https://192.168.1.10:8443 -u admin
whiterctl password
```

Keep the passphrase of the vault somewhere else as well. Nobody can read the stored secrets without it.

The screen of the host itself shows the address and a login of Linux. That login is only for repairs: it takes `root` with the password of `root` from the installation. The account `admin` belongs to the apps and does not work there.

A host that was set up for real begins with one project, `default`, which has room for everything. More projects with their own limits are made under **Settings > Projects**.

## What is where

| | |
| --- | --- |
| `rpool/ROOT/initial` | The system, which is the first [boot environment](Cluster.md#host-updates-and-profiles) |
| `rpool/data` | `/var/lib/whiter`: database, images, and backups of settings |
| `rpool/log` | `/var/log`, with the journal of the host, which is kept across restarts |
| `rpool/disks` | Disks of the workloads, as the storage pool `local` |
| `vmbr0` | Bridge with the network card. Workloads can use every VLAN that arrives there |
| `/etc/whiter/whiterd.env` | Options of `whiterd` |

## Switching the host off

The power button of the apps, the power button of the computer, `systemctl poweroff`, and `systemctl reboot` all stop the workloads in good order first, which may take up to five minutes. What was running is started again when the host is back.

## Updates

The apps say when there is a new version. **Install** under **Settings > Hosts** (in the web interface **Settings > Server**, on the phone **Menu > Hosts**) or `whiterctl update --install` downloads and installs it. The daemon restarts, and **all workloads keep running**. Only backups, moves, and other long operations that are running at that moment are interrupted.

Only packages with the signature of the project are installed. The host asks GitHub once a day whether there is a new version, and sends nothing about itself. `WHITER_NO_UPDATE_CHECK=true` in `/etc/whiter/whiterd.env` turns that off.

Versions before 0.6.0 do not know this yet. The first time, and wherever a host has no internet, copy the package `whiter-ve` to the host and install it there:

```bash
apt install ./whiter-ve_0.10.0_amd64.deb
```

- In a cluster, update one host after the other, and wait until `whiterctl status` shows the last one as online.
- Hosts that were installed with version 0.1.0 are updated in the same way. The package replaces the programs in `/usr/local/bin`, and settings and workloads stay as they are.
- With a package source of your own, `apt update && apt upgrade` updates WhiteR VE together with Debian. [Below](#a-package-source-of-your-own) is how to make one.
- Updates of Debian, with a new kernel for example, are best installed in a copy of the system, which the host tries once: **Settings > Hosts > Boot environments** in the desktop app. If it does not work, the old one comes back. The copy gets everything from the package sources of the host. `apt upgrade` works as well, but changes the running system.

Removing the package leaves the workloads in `/var/lib/whiter` and the settings in `/etc/whiter` where they are.

## Without questions

A drive with the label `WHITERSETUP` and a file `answers.toml` on it answers everything. **The installation then starts by itself after 15 seconds and erases the disks**, so use such a drive for nothing else.

```toml
language = "en"
keyboard = "us"
timezone = "Europe/Berlin"
hostname = "node-1"
root_password = "..."
only_administrator = false
ssh_keys = ["ssh-ed25519 ..."]
# Optional: admin_password, vault_passphrase, tailscale_auth_key, ssh_password_login
web_on_lan = true               # the web interface also opens in the network of the host
finish = "reboot"               # or "poweroff"

[disks]
devices = ["/dev/nvme0n1", "/dev/nvme1n1"]
layout = "mirror"               # single, mirror, raid10, raidz1, raidz2

[network]
interface = "eno1"              # or its hardware address

[network.fixed]                 # DHCP without this part
address = "10.0.0.11/24"
gateway = "10.0.0.1"
dns = ["10.0.0.1"]
```

`whiter-installer --answers answers.toml --check` says whether a file is complete.

## Replacing a system disk

`zpool status` shows which disk has failed. With the new disk as `/dev/sdb` and a healthy one as `/dev/sda`:

```bash
sgdisk --replicate=/dev/sdb /dev/sda && sgdisk --randomize-guids /dev/sdb
zpool replace rpool <name of the old one> /dev/disk/by-id/<new disk>-part2
mkfs.vfat -F 32 -n EFI /dev/sdb1
blkid /dev/sdb1                 # its UUID
```

Put this UUID into the line of the old disk in `/etc/fstab`. That is `/boot/efi` for the first disk and `/boot/efi-2` for the second one. If it was the second one:

```bash
systemctl daemon-reload
mount /boot/efi-2
cp -r /boot/efi/. /boot/efi-2/
efibootmgr --create --disk /dev/sdb --part 1 --label "WhiteR VE (2)" --loader '\EFI\systemd\systemd-bootx64.efi'
```

Until then the host runs and gets updates with the remaining disks.

## Building the ISO

This needs Debian or Ubuntu with root, the internet, and about 12 GB. The programs must not need a newer glibc than Debian 13, so build them on Ubuntu 24.04 or Debian 13.

```bash
sudo apt install debootstrap debian-archive-keyring curl binutils dpkg-dev
scripts/package-server.sh                 # target/packages: whiter-ve_<version>_amd64.deb
sudo scripts/build-whiter-iso.sh          # target/packages: .iso and .sha256
```

The ISO contains ZFS as a finished kernel module. The licenses of ZFS (CDDL) and Linux (GPL) are often read as not allowing to pass on both together, so get advice before you publish an ISO. Building one for your own computers is no problem.

## A package source of your own

`scripts/package-repository.sh` puts packages into a directory that `apt` understands, and signs their list with a key of yours. Any web server can offer the directory.

```bash
gpg --quick-generate-key "WhiteR VE packages" ed25519 sign 3y
WHITER_APT_KEY="WhiteR VE packages" WHITER_APT_URL=https://packages.example.com \
    scripts/package-repository.sh ~/packages target/packages/whiter-ve_*.deb
```

Every host needs the two files that it names, once. `WHITER_APT_DIR=~/packages` puts them into a new ISO. **Whoever has the private key can install anything on these hosts**, so keep it away from them.

## If something goes wrong

- Alt+F2 opens a shell during the installation. `/run/whiter-installer.log` says what happened.
- **Shell for repairs** in the menu of the ISO starts a system with ZFS. `zpool import -R /mnt rpool` and `zfs mount rpool/ROOT/initial` open an installed one. Run `zpool export rpool` before the restart, or the installed system refuses the pool.
- **Install with simple graphics** helps if the screen stays black.
- **A disk is not offered.** Then the firmware hides it. In the BIOS setup, choose AHCI instead of RAID or Intel RST as the SATA mode, switch VMD off, and make sure that the M.2 slot is switched on.
- **Virtual machines do not start, and a notice says that hardware virtualization is switched off.** Switch on Intel Virtualization Technology (VT-x) or SVM Mode in the BIOS setup, often under Advanced > CPU Configuration, and restart.
- **The web interface says that it only opens through a VPN.** That is the default. `whiterctl web access lan` on the host opens it for the network that the host is in.

## Limits to know

- There is no installation for the old BIOS mode and none with Secure Boot.
- Disks of the system are not encrypted. Disks of workloads can be.
- Wi-Fi is not supported.
- The host mounts NFS version 4. `rpcbind`, which version 3 needs for locks, is turned off because it would be reachable from the network.
- There is no swap space. Leave some memory for the host.
