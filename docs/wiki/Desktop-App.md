# Desktop app

[Türkçe](Masaustu-Uygulamasi.md)

![Overview of a cluster](images/en/desktop-overview.webp)

`whiter-desktop` manages a cluster from Windows and Linux. It draws everything itself with `iced` and `wgpu`, so there is no web view and nothing to open in a browser. It speaks only to the API of `whiterd`, like `whiterctl`, and uses the same list of clusters (`clusters.json`).

```bash
cargo run --release -p whiter-desktop
```

- **Overview**: load of the cluster, hosts with their memory divided among the workloads, all workloads with search and filters, and the load right now or in the last hour, day, week, month, or year. What happens in the cluster is shown at once, without asking for it again and again.
- A workload has a page of its own with its devices, [graphs, snapshots](Snapshots-and-Graphs.md), backups, and the audit log. The list at the side opens it from anywhere.
- **Topology**: a map from tunnels and network cards over networks to the workloads of every host. Choose something to see only its path. A running VM that is dropped on another host moves there.
- **New workload**: machines from images, installation media, or empty, system containers, and Compose stacks. Memory is entered in `GB` or `MB`. Keys and passwords come from the vault. Images of the catalog are loaded and checked if they are missing.
- **Apps**: the [app store](Apps.md).
- **Backup**, **Network**, and **Settings** cover repositories, plans, restores, bridges, WireGuard, Tailscale, reverse proxy, API tokens, accounts, quotas, alerts, calendar, library, and boot environments.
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

## Consoles

![Consoles of all running workloads](images/en/desktop-consoles.webp)

Every console is a window of its own, so that several fit on several monitors.

- **Screen** shows what a VM draws, from the firmware on. It needs neither a network nor software in the guest.
- **Terminal** is the serial console of a VM, or a shell in a container or in a service of a stack. A VM shows something there only if its system uses the first serial port (`console=ttyS0` for Linux).
- **Remote desktop** connects directly to an RDP server at an address that the computer can reach. An unknown certificate has to be accepted once.

For programs: `POST /workloads/{vmid}/display` needs an approval for `workload.exec` and returns a ticket for one connection to `/api/v1/display?ticket=...`, which carries the RFB protocol in binary frames. The audit log records when a screen was opened and closed.

## Packages

```bash
scripts/package-desktop-linux.sh       # target/packages: .deb and .AppImage
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-desktop-windows.ps1   # target\packages: .msi
```

Packages for Linux run on systems that are at least as new as the one that builds them. They are not signed. Windows therefore warns before the installation, until the `.msi` is signed with a certificate.

## Limits to know

- There is no SPICE. The screen of a VM comes through `whiterd` instead, without sound, shared clipboard, or USB redirection.
- Remote desktop has no sound, shared clipboard, or drives. Several monitors mean several windows, not one session across all of them.
- **Restart** shuts a VM down and starts it again, so the program has to stay open until then.
- The API has no list of accounts, so accounts are disabled by name.
- Firewall rules of single workloads are changed with `whiterctl` or a description.
- On Linux the login can be kept only if a service such as GNOME Keyring or KWallet runs.

Tests draw every page without a window, and send what the dialogs create to a real API. `WHITER_PICTURES` keeps the pictures:

```bash
WHITER_PICTURES=/tmp/pictures cargo test -p whiter-desktop
```

The remote desktop is tested with a real server. It needs network level authentication and a text field in the middle of its screen:

```bash
WHITER_TEST_RDP=user:password@host:3389 cargo test -p whiter-console --test rdp -- --ignored
```
