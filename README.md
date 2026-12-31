<p align="center"><img src="docs/wiki/images/logo.webp" alt="WhiteR VE" width="520"></p>

<p align="center">Virtual machines, containers, and Compose stacks on your own hosts.<br>Managed with real apps, and in the browser through your own VPN.</p>

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
![Rust 2024](https://img.shields.io/badge/Rust-2024-b7410e.svg)
![Linux](https://img.shields.io/badge/Server-Linux-333333.svg)
![Windows, Linux, Android](https://img.shields.io/badge/Apps-Windows%20%7C%20Linux%20%7C%20Android-555555.svg)

*Türkçe: [README_TR.md](README_TR.md)*

[![Overview of a cluster](docs/wiki/images/en/desktop-overview.webp)](docs/wiki/Desktop-App.md)

WhiteR VE is a virtualization platform like Proxmox VE. The server `whiterd` is written in Rust, the desktop app for Windows and Linux too, and the Android app in Kotlin. `whiterd` also contains a small [web interface](docs/wiki/Web-Interface.md) that opens only through Tailscale or WireGuard.

## Pictures

<table>
<tr>
<td width="50%" align="center"><a href="docs/wiki/images/en/desktop-topology.webp"><img src="docs/wiki/images/en/desktop-topology.webp" alt="Drop a running VM on another host to move it"></a><br><sub>Drop a running VM on another host to move it</sub></td>
<td width="50%" align="center"><a href="docs/wiki/images/en/desktop-backup.webp"><img src="docs/wiki/images/en/desktop-backup.webp" alt="Backups and restore points"></a><br><sub>Backups and restore points</sub></td>
</tr>
<tr>
<td width="50%" align="center"><a href="docs/wiki/images/en/desktop-create-vm.webp"><img src="docs/wiki/images/en/desktop-create-vm.webp" alt="Creating a virtual machine"></a><br><sub>Creating a virtual machine</sub></td>
<td width="50%" align="center"><a href="docs/wiki/images/en/desktop-network-traffic.webp"><img src="docs/wiki/images/en/desktop-network-traffic.webp" alt="Live traffic of the firewall"></a><br><sub>Live traffic of the firewall</sub></td>
</tr>
</table>

<table>
<tr>
<td width="50%" align="center"><a href="docs/wiki/images/en/web-overview.webp"><img src="docs/wiki/images/en/web-overview.webp" alt="Overview in the browser"></a><br><sub>Overview in the browser</sub></td>
<td width="50%" align="center"><a href="docs/wiki/images/en/web-topology.webp"><img src="docs/wiki/images/en/web-topology.webp" alt="Topology in the browser"></a><br><sub>Topology in the browser</sub></td>
</tr>
</table>

<table>
<tr>
<td width="25%" align="center"><a href="docs/wiki/images/en/phone-overview.webp"><img src="docs/wiki/images/en/phone-overview.webp" alt="Overview"></a><br><sub>Overview</sub></td>
<td width="25%" align="center"><a href="docs/wiki/images/en/phone-approval.webp"><img src="docs/wiki/images/en/phone-approval.webp" alt="Approving a request"></a><br><sub>Approving a request</sub></td>
<td width="25%" align="center"><a href="docs/wiki/images/en/phone-workloads.webp"><img src="docs/wiki/images/en/phone-workloads.webp" alt="Workloads"></a><br><sub>Workloads</sub></td>
<td width="25%" align="center"><a href="docs/wiki/images/en/phone-network.webp"><img src="docs/wiki/images/en/phone-network.webp" alt="Networks"></a><br><sub>Networks</sub></td>
</tr>
</table>

The pictures show sample data. More are in the [documentation](docs/wiki/Home.md).

## Features

- **Installation**: an ISO that turns an empty computer into a host with ZFS on one or several disks, with or without questions. New versions are installed with one click, while all workloads keep running.
- **Workloads**: KVM machines with UEFI, vTPM, cloud-init, and PCI passthrough; unprivileged LXC containers, which can use USB devices of the host; Compose stacks with Podman. Tags and notes keep them in order, and one action can cover several. They start in an order of your choice after a restart of the host, take no more processor time than they are given, and wait in a recycle bin for some days when they are deleted.
- **App store**: Nextcloud, Jellyfin, Home Assistant, Immich, Pi-hole, and 14 more with a few answers. It tells you about newer versions, and an update that does not work is taken back by itself.
- **Storage**: directories, ZFS, LVM-thin, and Ceph RBD, as well as folders of a NAS over NFS or SMB and disks over iSCSI, which the host mounts by itself. Disks grow, and move between them while a VM runs. An estimate says when a pool will be full. A second disk turns a pool into a mirror, a failed disk is replaced while everything runs, and pools are read through every month.
- **Shared folders**: network drives for Windows, macOS, and phones, whose films and photos the applications use as well. A virtual machine gets such a folder directly, without the network.
- **Moving in**: imports from VMware, Proxmox VE, and Hyper-V.
- **Networks**: two network cards as one, VLAN, VXLAN, automatic addresses and names, firewall with live traffic, WireGuard, Tailscale and Headscale, reverse proxy with Let's Encrypt.
- **Cluster**: live migration, high availability, a witness that lets a cluster of two hosts lose one of them, balancing, switching off hosts that are not needed, updates of all hosts one after the other, and plans that start the copies at another site in order when a site is lost.
- **Snapshots and graphs**: back to an earlier state within seconds, a new workload from it, and the load of up to a year.
- **Backups**: encrypted, storing only what is new and reading only what has changed in running VMs, with instant restores, automatic test restores, single files, and copies at another site or in a cloud such as Amazon S3 or Backblaze B2. A score says how well every workload is protected, and a backup that suddenly looks encrypted raises a warning. The files of your own computers are backed up into the same repositories.
- **Notifications**: on the phone without any service of Google, in the desktop app, by e-mail, and through Telegram, Discord, Slack, ntfy, or Gotify.
- **Power failures**: a clean shutdown before the battery of the UPS is empty.
- **Security**: signing in with a second factor, a passkey, an account of Google, Microsoft, or your company, or a directory such as Active Directory, a second administrator approves whatever destroys something, every change is in a signed audit log that can also go to a log server, secrets are in an encrypted vault, and projects are separated.
- **Looking after a host**: a checkup with a score that says what is not in order, from disks to backups, updates of the operating system that are taken back by themselves if the host does not start with them, and a support bundle without any secret for whoever helps you.
- **Automation**: `whiterctl`, YAML descriptions, a Terraform and OpenTofu provider, and an MCP server for AI assistants.
- **Apps**: English and Turkish, black and white themes, screen with sound and a shared clipboard, shell, and remote desktop. The phone app has WireGuard built in.
- **Web interface**: workloads, consoles, storage, backups, networks, users, and the app store in the browser, without anything to install.

## How it fits together

```mermaid
flowchart LR
    D["Desktop app"] --> API
    A["Android app"] --> API
    C["whiterctl, Terraform"] --> API
    M["AI assistants (MCP)"] --> API
    subgraph H["Linux host"]
        API["whiterd"] --> V["KVM / QEMU"]
        API --> L["LXC"]
        API --> P["Podman Compose"]
        API --> S["Storage and backups"]
        API --> N["Networks and firewall"]
    end
    API <--> O["Other hosts of the cluster"]
```

## Trying it out

This needs only [Rust](https://rustup.rs) and works on Windows and Linux. The machines are simulated.

```bash
git clone https://github.com/serhatzahman/WhiteR-VE.git
cd WhiteR-VE
cargo run --release -p whiter-daemon --bin whiterd -- --dev
```

The web interface is then at `http://127.0.0.1:8443`. For the desktop app, in a second window:

```bash
cargo run --release -p whiter-desktop
```

Log in at `http://127.0.0.1:8443` as `admin` with the password from `data/whiterd/dev-admin-password.key`. To run real workloads, [download the ISO](https://github.com/serhatzahman/WhiteR-VE/releases) and [install a host from it](docs/wiki/Installation.md), or [prepare a Linux that you already have](docs/wiki/Getting-Started.md).

## Documentation

| | |
| --- | --- |
| [Installing from the ISO](docs/wiki/Installation.md) | [Backups](docs/wiki/Backups.md) |
| [Getting started](docs/wiki/Getting-Started.md) | [Automation](docs/wiki/Automation.md) |
| [Storage and imports](docs/wiki/Storage-and-Imports.md) | [Desktop app](docs/wiki/Desktop-App.md) |
| [App store](docs/wiki/Apps.md) | [Notifications](docs/wiki/Notifications.md) |
| [Containers and stacks](docs/wiki/Containers-and-Stacks.md) | [Android app](docs/wiki/Android-App.md) |
| [Networks](docs/wiki/Networks.md) | [Development](docs/wiki/Development.md) |
| [Cluster](docs/wiki/Cluster.md) | [Home](docs/wiki/Home.md) |
| [Snapshots and graphs](docs/wiki/Snapshots-and-Graphs.md) | [Web interface](docs/wiki/Web-Interface.md) |
| [Shared folders](docs/wiki/Shared-Folders.md) | [Users and sign-in](docs/wiki/Users.md) |
| [Power failures](docs/wiki/Power-Failures.md) | [Looking after a host](docs/wiki/Looking-After-a-Host.md) |
| [Backups of your computers](docs/wiki/Computer-Backups.md) | |

## Status

The server, its web interface, the command line, the desktop app, and the Android app work and are tested, with real virtual machines, containers, and networks as well. The installation ISO based on Debian 13 installs and runs in virtual computers, and so far on one real computer, a desktop PC, where virtual machines, containers, backups, and applications were tried. What 0.9.0 adds for looking after a host (disks of a pool, the recycle bin, processor limits, two network cards as one, login through an LDAP directory) was tried in a virtual computer with real disks, cards, and an OpenLDAP server. On the real computer, the checkup, the regular check of a pool, the recycle bin, processor limits, the order of starting, a USB device for a VM, and the backup of a Windows computer were tried; mirrors, two network cards as one, and a real Active Directory domain were not. Of what 0.10.0 adds, a folder of the host in a VM with a Debian guest, USB devices in a container, the count of waiting updates, and the new pages of the web interface were tried on the real computer. Folders over NFS and SMB and disks over iSCSI were tried against servers inside a virtual computer, not yet with a real NAS, and the witness with three hosts on one computer. Passkeys were tried with a software key in tests, not yet with a browser and a real key. WhiteR VE is young and has not been used in production. The ISO can be [downloaded as a preview](https://github.com/serhatzahman/WhiteR-VE/releases). The same page has the desktop app for Windows and Linux, the Android app, and the command line program `whiterctl` for Windows and Linux as ready packages.

## License

[Apache License 2.0](LICENSE)
