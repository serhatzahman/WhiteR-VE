# Desktop app

[Türkçe](Masaustu-Uygulamasi.md)

![Overview of a cluster](images/en/desktop-overview.webp)

`whiter-desktop` manages a cluster from Windows and Linux. It draws everything itself with `iced` and `wgpu`, so there is no web view and nothing to open in a browser. It speaks only to the API of `whiterd`, like `whiterctl`, and uses the same list of clusters (`clusters.json`).

```bash
cargo run --release -p whiter-desktop
```

- **Overview**: a sentence that says how many workloads run and how many things wait for you, a chart each for processor, memory, storage, and power, the list of what waits with the place where it is dealt with, the workloads, and a map of the memory of every host. Workloads are searched and filtered by kind and [tag](Containers-and-Stacks.md#tags-and-notes). The page of a workload shows its load right now or in the last hour, day, week, month, or year. What happens in the cluster is shown at once, without asking for it again and again.
- **Select** starts, stops, backs up, or tags several workloads at once. This happens one after the other, so the program has to stay open until it is done.
- A workload has a page of its own with its devices, [graphs, snapshots](Snapshots-and-Graphs.md), backups, and the audit log. `Ctrl+K` opens it from anywhere.
- **Topology**: one row for each network and one column for each host, with tunnels and network cards at the left. A workload sits where the line of its network crosses its host. Choose something to see only its path. A running VM that is dropped on another host moves there.
- **New workload**: machines from images, installation media, or empty, system containers, and Compose stacks. Memory is entered in `GB` or `MB`. Keys and passwords come from the vault. Images of the catalog are loaded and checked if they are missing.
- **Apps**: the [app store](Apps.md).
- **Backup**, **Network**, and **Settings** cover repositories, plans, restores, bridges, WireGuard, Tailscale, reverse proxy, API tokens, accounts, quotas, alerts, calendar, library, and boot environments.
- **Looking after a host** ([more](Looking-After-a-Host.md)): **Settings > Hosts** has the checkup with its score and the support bundle, the disks of every pool (check now, monthly check, add a mirror disk, replace a disk, take a disk out), the update of all hosts one after the other, how many updates of the operating system wait, and the folders that the host has mounted from a NAS or a file server. **Settings > Projects & access** has the log server and the switch that says from where the web interface answers. **Backup** shows the protection score, the recycle bin, the [backups of computers](Computer-Backups.md), and the disaster plans, which are tried, carried out, and cleaned up there.
- A deleted workload stays in the recycle bin for as many days as the dialog says, `0` deletes it at once. The dialogs of a workload also set its start order, the delay after it, and its processor limit, weight, and cores.
- `Ctrl+K` finds every workload and every command. Two themes, seven accent colors, Turkish, and English can be changed at any time.
- The login is kept in the credential store of the operating system if that is wanted. Preferences are in `desktop.json` next to `clusters.json`, without any secret.
- Whatever needs an approval waits for it in the background. Requests of others and [notices](Notifications.md) are behind the bell.

<table><tr>
<td width="50%" align="center"><img src="images/en/desktop-create-vm.webp" alt="Creating a virtual machine"><br><sub>Creating a virtual machine</sub></td>
<td width="50%" align="center"><img src="images/en/desktop-palette.webp" alt="Ctrl+K finds everything"><br><sub>Ctrl+K finds everything</sub></td>
</tr></table>

<table><tr>
<td width="50%" align="center"><img src="images/en/desktop-settings.webp" alt="Themes, accent colors, and language"><br><sub>Themes, accent colors, and language</sub></td>
<td width="50%" align="center"><img src="images/en/desktop-overview-light.webp" alt="Light theme"><br><sub>Light theme</sub></td>
</tr></table>

## Installing it

The [releases](https://github.com/serhatzahman/WhiteR-VE/releases) have ready packages: `.msi` for Windows 10 and 11, `.deb` for Debian and Ubuntu, and an `.AppImage` that runs without an installation. They are not signed by an authority, so Windows warns before the installation: **More info > Run anyway**.

## Consoles

![Consoles of all running workloads](images/en/desktop-consoles.webp)

Every console is a window of its own, so that several fit on several monitors.

- **Screen** shows what a VM draws, from the firmware on. It needs neither a network nor software in the guest.
- **Terminal** is the serial console of a VM, or a shell in a container or in a service of a stack. A VM shows something there only if its system uses the first serial port (`console=ttyS0` for Linux).
- **Remote desktop** connects directly to an RDP server at an address that the computer can reach. An unknown certificate has to be accepted once.

### Sound and clipboard

Both are switched on and off with the buttons at the top of the window.

- **Sound** of a VM and of a remote desktop is played on this computer.
- **Clipboard**: text that is copied here can be pasted there, and the other way round. A VM needs a small program for it: `spice-vdagent` on Linux (many distributions with a desktop have it already), and the [SPICE guest tools](https://www.spice-space.org/download.html) on Windows. A remote desktop needs nothing.
- VMs that were already running before an update get both after they have been shut down and started again. A restart from within the guest is not enough.

For programs: `POST /workloads/{vmid}/display` needs an approval for `workload.exec` and returns a ticket for one connection to `/api/v1/display?ticket=...`, which carries the RFB protocol in binary frames. The audit log records when a screen was opened and closed.

## Building packages

```bash
scripts/package-desktop-linux.sh       # target/packages: .deb and .AppImage
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-desktop-windows.ps1   # target\packages: .msi
```

Packages for Linux run on systems that are at least as new as the one that builds them. Sign the `.msi` with a certificate of your own if you hand it out.

## Limits to know

- USB devices of the computer cannot be passed on to a VM, and there is no microphone.
- The clipboard only takes text, up to about 1 MB.
- A VM with sound and clipboard cannot move, while it runs, to a host whose version is older than 0.6.0.
- Remote desktop has no drives. Several monitors mean several windows, not one session across all of them.
- **Restart** shuts a VM down and starts it again, so the program has to stay open until then.
- Firewall rules of single workloads are changed with `whiterctl` or a description.
- On Linux the login can be kept only if a service such as GNOME Keyring or KWallet runs.
- Disaster plans are made, and the directory (LDAP), the network cards of a host, and the settings of computer backups are changed, in the [web interface](Web-Interface.md) or with `whiterctl`. The program shows and runs plans but does not create them.

Tests draw every page without a window, and send what the dialogs create to a real API. `WHITER_PICTURES` keeps the pictures:

```bash
WHITER_PICTURES=/tmp/pictures cargo test -p whiter-desktop
```

The remote desktop is tested with a real server. It needs network level authentication and a text field in the middle of its screen:

```bash
WHITER_TEST_RDP=user:password@host:3389 cargo test -p whiter-console --test rdp -- --ignored
```
