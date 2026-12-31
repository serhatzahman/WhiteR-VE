# Web interface

[Türkçe](Web-Arayuzu.md)

![Overview of a cluster in the browser](images/en/web-overview.webp)

`whiterd` has a small web interface built in, for a computer or a phone without the app. Nothing has to be installed for it, and it loads nothing from other servers. The [desktop](Desktop-App.md) and [Android](Android-App.md) apps can do more and remain the usual way.

## Connecting

Unless you choose otherwise, the web interface opens **only through Tailscale or WireGuard, or on the host itself**. In the local network and on the internet it answers with a page that says so. The address is then `https://<address in the VPN>:8443`.

At home, the network that the host is in is often enough. The installation asks for it, and afterwards an administrator opens the pages for that network with `whiterctl web access lan` on any computer that is logged in, or in the web interface itself under **Settings > Security**. The address is then `https://<address of the host>:8443`. `whiterctl web access vpn` closes them again. The change applies at once and to all hosts of a cluster.

The VPN is set up once, in the desktop app under **Network** or on the host.

### Tailscale

1. Install Tailscale on the computer or phone that you want to use, and log in.
2. Create an auth key in the [admin console](https://login.tailscale.com/admin/settings/keys) of Tailscale.
3. In the desktop app, choose **Network > Tailscale > Set up** and paste the key. Hosts from the ISO already have the program. On others, install it first: `curl -fsSL https://tailscale.com/install.sh | sh`
4. Open `https://<name or 100.x address of the host>:8443`.

### WireGuard

1. In the desktop app, choose **Network > WireGuard > New tunnel**. `wg0`, `10.99.0.1/24`, and port `51820` can stay as they are.
2. In the [WireGuard app](https://www.wireguard.com/install/), create an empty tunnel. It makes up its own keys. Enter its public key as the other side, with the network `10.99.0.2/32`.
3. Complete the tunnel in the app, with the public key that WhiteR VE shows:

```ini
[Interface]
PrivateKey = (made up by the app)
Address = 10.99.0.2/32

[Peer]
PublicKey = (key of the host)
Endpoint = 192.168.1.10:51820
AllowedIPs = 10.99.0.1/32
PersistentKeepalive = 25
```

4. Turn the tunnel on and open `https://10.99.0.1:8443`.

`Endpoint` is the address of the host. From outside of your home it is your public address or a dynamic DNS name, and the router has to pass UDP port 51820 on to the host. Do not pass on port 8443.

More devices are added later in the web interface itself: **Network > WireGuard and Tailscale > Add device**.

### Without a VPN

An SSH tunnel counts as the host itself, which also helps if the VPN is not set up yet:

```bash
ssh -L 8443:127.0.0.1:8443 root@192.168.1.10
```

Then open `https://127.0.0.1:8443`.

### The warning about the certificate

A new host has a certificate that it has made itself, so the browser warns the first time. Compare the SHA-256 fingerprint that the browser shows with the one on the host before you go on:

```bash
openssl x509 -in /etc/whiter/tls.crt -noout -fingerprint -sha256
```

The warning goes away with a certificate that the browser knows, set with `WHITER_TLS_CERT` and `WHITER_TLS_KEY`. `tailscale cert` creates one for the name of the host in the tailnet.

## What it can do

- **Overview**: a sentence that says how things are, charts of processor, memory, storage, and power, what waits for you, every host with a map of its memory, workloads, starting and stopping, snapshots, backups, cloning, isolating, audit log, the [recycle bin](Looking-After-a-Host.md#recycle-bin), and creating machines, containers, and stacks. A workload also has its [order of starting](Looking-After-a-Host.md#order-of-starting), its [limits for the processor](Looking-After-a-Host.md#limits-for-the-processor), and the [cards and USB devices](Looking-After-a-Host.md#cards-and-usb-devices-for-a-vm) of the host that it gets. Workloads are filtered by [tag](Containers-and-Stacks.md#tags-and-notes), and **Select** starts, stops, backs up, or tags several at once.
- **Console**: shell of containers and stacks, serial console and screen of virtual machines, [with sound and a shared clipboard](Desktop-App.md#sound-and-clipboard).
- **Topology**: a drawing from left to right with the outside, the firewall, the networks, and every host with its workloads in it, the traffic of the networks and the load of the workloads, the same as a list below it, and moving a workload to another host.
- **Applications**: installing and updating from the [app store](Apps.md).
- **Storage**: pools, how full they were and [when they will be](Storage-and-Imports.md#when-will-it-be-full), the [disks of a pool](Looking-After-a-Host.md#disks-of-a-pool) with mirroring, replacing, and the monthly check, [storage of a NAS or another server](Storage-and-Imports.md#storage-of-a-nas-or-another-server), uploading images and ISOs, the catalog, and [shared folders](Shared-Folders.md).
- **Backup**: repositories, plans, checking, testing, and restoring, [how well everything is protected](Backups.md#how-well-is-everything-protected), [copies at another site](Cluster.md#copies-at-another-site), [plans for a disaster](Cluster.md#plans-for-a-disaster), and the [backups of your computers](Computer-Backups.md).
- **Network**: bridges, WireGuard, Tailscale, published services, access tokens, and the [network cards of the host](Looking-After-a-Host.md#two-network-cards-as-one).
- **Firewall** of a workload, in its own tab.
- **Settings**: look, language, password, second factor, [passkeys](Users.md#passkeys), projects, [users and sign-in](Users.md), notices, [e-mail](Notifications.md#by-e-mail), alert rules, the vault, the [UPS](Power-Failures.md), [updates of the operating system](Looking-After-a-Host.md#updates-of-the-operating-system), [updates](Installation.md#updates) of one host or of [all hosts](Cluster.md#updating-all-hosts), the [checkup](Looking-After-a-Host.md#checkup) with the support bundle, and the [log server](Notifications.md).

![Topology in the browser](images/en/web-topology.webp)

<table><tr>
<td width="40%" align="center"><img src="images/en/web-create.webp" alt="Creating a workload"><br><sub>Creating a workload</sub></td>
<td width="40%" align="center"><img src="images/en/web-console.webp" alt="Serial console of a virtual machine"><br><sub>Serial console of a virtual machine</sub></td>
<td width="20%" align="center"><img src="images/en/web-phone.webp" alt="On a phone"><br><sub>On a phone</sub></td>
</tr></table>

## Security

- `WHITER_WEB_ACCESS` in `/etc/whiter/whiterd.env` says what a host begins with: `vpn` is the default, and `lan` opens the page for the local network too. What an administrator has chosen with `whiterctl web access` or under **Settings > Security** comes before both. `off` switches the page off for good, and nothing but this file changes that. Restart the service after a change of the file: `systemctl restart whiterd`
- `lan` opens it for everyone who can reach port 8443. Never use it on a host that is reachable from the internet.
- The setting is about the page. The API of the apps stays reachable as before and always needs a login.
- Dangerous actions need the same approval as in the apps, and everything is in the audit log.
- The login is kept for the open tab only. It ends after an hour, or after 15 minutes without use.
- The browser only runs scripts that come from `whiterd`.

## Limits to know

- Most changes to the hardware and the remote desktop of Windows (RDP) are in the desktop app only.
- [Copies at another site](Cluster.md#copies-at-another-site) are set up through the API. The page shows the plans that use them.
- Browsers ask before a page may read the clipboard. Firefox and Safari do not allow it all the time, so a small window for the text opens there.
- [Passkeys](Users.md#passkeys) and security keys (FIDO2) only work when the interface is opened under a name with a certificate that the browser trusts, not under an IP address. Password and second factor work everywhere.
- Tailscale and WireGuard are set up for the host that you are connected to.
- Removing the tunnel that you are using ends your connection.
- A reverse proxy in front of `whiterd` on the same host counts as the host itself, and opens the page for everyone who can reach the proxy.
