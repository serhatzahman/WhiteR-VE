# App store

[Türkçe](Uygulamalar.md)

![Applications that can be installed](images/en/desktop-apps.webp)

Well-known software such as Nextcloud or Jellyfin is installed with a few answers instead of a Compose file. Every application becomes a [stack](Containers-and-Stacks.md#stacks) with its own disk, user ids, and limits, so everything else about stacks applies to it as well: logs, backups, isolation, and high availability.

| | |
| --- | --- |
| Files and photos | Nextcloud, Syncthing, Immich |
| Films, music, books | Jellyfin, Navidrome, Audiobookshelf |
| Documents | Paperless-ngx, Stirling PDF |
| Home and automation | Home Assistant, n8n |
| Security | Vaultwarden, Pi-hole, AdGuard Home |
| Development and websites | Gitea, WordPress |
| Monitoring and news | Uptime Kuma, Grafana, FreshRSS |
| Games | Minecraft (Java Edition) |

## Installing

- **Desktop app**: **Apps** shows what is installed and what can be installed. Port, storage, and size are already filled in, and passwords can be made up. Afterwards **Open** shows the application in the browser.
- **Android app**: the same under **Apps**.
- **Command line**:

```bash
whiterctl apps list
whiterctl apps show nextcloud                                    # its settings
whiterctl apps install nextcloud --project web --pool tank --set PORT=9000
whiterctl apps installed                                         # and the addresses
whiterctl apps updates                                           # which ones have a newer version
whiterctl apps update 301
```

- **AI assistants** have `list_apps`, `install_app`, and `update_stack`.

Installed applications start together with the host, for example after a power failure, and you get a [notification](Notifications.md) if one stops and cannot be started again. You can change that under **Behavior**.

The host needs what is needed for stacks, and access to the registries of the images. Passwords go to the vault and into the application as files, not as readable variables.

## Films, music, and photos

Choose a [shared folder](Shared-Folders.md) during the installation, and the application uses the same files that you copy to the network drive. Without one, it keeps them on its own disk.

## Pi-hole and AdGuard Home

Both answer questions about names at port 53 and block advertisements for the whole house. Enter the address of the host as DNS server in your router afterwards. Only one of them can use an address of the host, because the port exists once there.

## Updating

Once a day the cluster asks the registries whether there are newer images for the stacks that run. If so, **New version** is shown at the application, and a [notice](Notifications.md) tells you. **Look for updates** asks at once.

**Update** does this:

1. A [snapshot](Snapshots-and-Graphs.md) of the disk of the stack is taken. In directory pools the stack stops for a moment for it.
2. The newest images of the same main version are loaded, and only the services that have changed are replaced. The data stays.
3. If the services do not run within three minutes, everything goes back by itself to how it was, and you are told why. If they run, the snapshot is deleted.

To update without the snapshot, switch off **Go back by itself if it does not work**, or use `whiterctl apps update 301 --no-snapshot`. Only you can see whether an application that starts also does what it should. Make a [backup](Backups.md) first if the data matters: many applications change their database during an update and cannot go back later.

For programs: `GET /apps/updates`, `POST /workloads/{vmid}/update/check`, and `POST /workloads/{vmid}/update` with `{"safe": true}`.

## Own applications

`--apps /etc/whiter/apps.yaml` (`WHITER_APPS`) adds more applications, or replaces built-in ones with the same `id`. The file is a list in the same form as [the built-in ones](https://github.com/serhatzahman/WhiteR-VE/tree/master/crates/whiter-oci/apps). The Compose file inside follows the same rules as that of any stack.

## Limits to know

- Only newer images under the same tag are found. For `nextcloud:33` these are the corrections of 33, but not 34. Images that are pinned by their digest (`@sha256:…`) are not checked.
- If an update is taken back, what was written during those minutes is lost.
- In directory pools a snapshot cannot be deleted while the stack runs. It then stays as `before-update`, and can be deleted after the stack has been stopped.
- The disk can be [enlarged](Containers-and-Stacks.md#operating-both) later, but never gets smaller.
- The folder of an application is chosen during the installation. To change it later, edit the Compose file.
- If the host with Pi-hole or AdGuard Home is off, names are no longer found in the whole house. Enter a second DNS server in the router if that matters.
- Vaultwarden needs `https`. Give it a name in the [reverse proxy](Networks.md).
- Home Assistant finds no devices by itself, because it is in a network of its own. Devices are added with their address.
- If an application is deleted, its passwords stay in the vault until they are deleted there.
