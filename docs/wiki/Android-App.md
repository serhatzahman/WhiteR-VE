# Android app

[Türkçe](Android-Uygulamasi.md)

<table><tr>
<td width="25%" align="center"><img src="images/en/phone-overview.webp" alt="Overview"><br><sub>Overview</sub></td>
<td width="25%" align="center"><img src="images/en/phone-topology.webp" alt="Topology"><br><sub>Topology</sub></td>
<td width="25%" align="center"><img src="images/en/phone-network.webp" alt="Network"><br><sub>Network</sub></td>
<td width="25%" align="center"><img src="images/en/phone-settings.webp" alt="Settings"><br><sub>Settings</sub></td>
</tr></table>

The app in `apps/android` manages a cluster from a phone or tablet with Android 8 or newer. It is written with Jetpack Compose and draws everything itself, so there is no web view. Everything that talks to `whiterd` is the same Rust code as in the desktop client: `whiter-ffi` makes `whiter-client` and `whiter-console` available to Kotlin.

- **Overview**: a sentence that says how many workloads run and how many things wait for you, two small charts for processor and memory, then the list of what waits (approvals, hosts that cannot be reached, workloads that failed, storage that fills up, updates of apps), and every host with a map of its memory and its workloads. The menu beside a workload starts, stops, and backs it up. **Isolate** cuts a guest off from every network at once, after a slider so that it does not happen by accident.
- Tap a [tag](Containers-and-Stacks.md#tags-and-notes) to see only the workloads that have it. The menu beside it starts, stops, or backs up all of them.
- A workload has a page of its own with its tags and notes, graphs, [snapshots](Snapshots-and-Graphs.md), backups, and the audit log. New machines and containers are created with **+** at the top.
- **Apps**: the [app store](Apps.md), and the pages of what is installed.
- **Backup**: repositories, restore points, and instant recovery, how well the backups protect every workload (the 3-2-1 score), and the recycle bin, from where a deleted workload is brought back or removed for good.
- **Topology**: one panel for each network, with the hosts below it and their workloads on a line. Tap a workload, a network, or a host to see its path.
- **Menu > Network**: networks with the addresses they have given out, WireGuard, Tailscale and Headscale, and published services.
- **Menu > Hosts**: maintenance, disks, energy, the [UPS](Power-Failures.md), and [updates](Installation.md#updates), the [checkup](Looking-After-a-Host.md) with its score and what is not in order, and the disks of every pool with the check that reads a pool through, now or every month. **Menu > Shared folders**: [network drives](Shared-Folders.md). **Menu > Users**: [who can log in](Users.md). **Menu > MCP and tokens**: access and approvals of AI assistants.
- **Menu > Settings**: account, clusters, [notifications](Notifications.md#on-the-phone), alert rules, an encrypted copy of the host settings, themes, accent colors, Turkish, and English.
- A widget for the home screen shows the workloads, the load, and the open approvals.
- Logins and tunnels are encrypted with a key of the Android Keystore. With **Lock with fingerprint or face** nobody can read the login before that check. Whatever could do harm asks for the fingerprint, face, or screen lock again.

<table><tr>
<td width="25%" align="center"><img src="images/en/phone-approval.webp" alt="An approval is waiting"><br><sub>An approval is waiting</sub></td>
<td width="25%" align="center"><img src="images/en/phone-workload.webp" alt="A virtual machine"><br><sub>A virtual machine</sub></td>
<td width="25%" align="center"><img src="images/en/phone-light.webp" alt="Light theme"><br><sub>Light theme</sub></td>
<td width="25%" align="center"><img src="images/en/phone-apps.webp" alt="App store"><br><sub>App store</sub></td>
</tr></table>

## Installing it

Download the `.apk` from the [releases](https://github.com/serhatzahman/WhiteR-VE/releases) on the phone and open it. Android asks once whether the browser may install apps. Later versions are installed over it in the same way, and everything stays.

## Consoles

<img src="images/phone-console.webp" alt="Shell of a container" width="270">

Screen, shell, serial console, and remote desktop work like those of the desktop client. A row of keys has what the keyboard of a phone lacks, such as `Ctrl`, `Alt`, `Esc`, `Tab`, and the arrows. The keyboard layout of the guests is chosen in the settings (US or Turkish Q). The sound of a screen is off until you tap the loudspeaker. When something was copied in the guest, a button puts it on the clipboard of the phone ([what the guest needs](Desktop-App.md#sound-and-clipboard)).

## WireGuard without another app

The app has WireGuard built in. It needs no VPN permission, and only the app itself uses the tunnel.

- **Network > WireGuard > Connect this phone** adds the phone to a tunnel of the cluster. The key is made on the phone and stays there. The public UDP port of the tunnel has to lead to the host.
- **Connect through WireGuard** at the login reads a `.conf` file as for `wg-quick`. `DNS` lines in it are ignored.
- Inside the tunnel the API has to listen on the same port, and its certificate has to be one whose fingerprint was accepted, because a certificate for a name does not fit an address in the tunnel.

If the Tailscale app runs on the phone, names in the tailnet work as addresses of the cluster.

## Building and packages

Needed are JDK 17, the Android SDK with its NDK, and `rustup target add aarch64-linux-android x86_64-linux-android`. `ANDROID_HOME` or `apps/android/local.properties` names the SDK.

```bash
cd apps/android && ./gradlew testDebugUnitTest assembleDebug     # for trying it out
scripts/package-android.sh                                       # target/packages: .apk and .aab
```

`scripts\package-android.ps1` does the same on Windows. Packages can be installed only if they are signed. The scripts explain how the key is created and take it from `WHITER_ANDROID_KEYSTORE` and `WHITER_ANDROID_KEYSTORE_PASSWORD`. Keep the key: updates have to be signed with the same one.

## Limits to know

- Stacks from a Compose file of your own are created on the desktop or with `whiterctl`. The app operates the ones that exist.
- A workload that is deleted in the app waits seven days in the recycle bin, unless that is switched off in the question. Another number of days is chosen on the desktop, in the web interface, or with `whiterctl`.
- A second disk for a pool, a new disk in place of a failed one, the support bundle, start order, processor limits, the log server, disaster plans, backups of computers, and the update of all hosts are on the desktop, in the web interface, or in `whiterctl`.
- Backup repositories and backup plans are set up on the desktop. So are the vault, the firewall of a workload, changes to the hardware, and the provider for the sign-in with another account.
- Air-gapped mode is an option of `whiterd` (`--air-gapped`) and cannot be switched from a client.
- Remote desktop connects from the phone itself, so the phone has to reach the guest, directly or through the tunnel.
- The widget is refreshed by Android about every quarter of an hour, or later if the phone saves energy.
- Only 64-bit phones are supported.

The tunnel is tested against the WireGuard of a real kernel. This needs root and a network namespace, as for the other tests of networks:

```bash
ip netns add test && ip netns exec test target/debug/deps/real_network-<hash> --ignored a_phone_reaches
```
