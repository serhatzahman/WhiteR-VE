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
| Security | Vaultwarden |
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
whiterctl apps update 301
```

- **AI assistants** have `list_apps`, `install_app`, and `update_stack`.

Installed applications start together with the host, for example after a power failure, and you get a [notification](Notifications.md) if one stops and cannot be started again. You can change that under **Behavior**.

The host needs what is needed for stacks, and access to the registries of the images. Passwords go to the vault and into the application as files, not as readable variables.

## Updating

**Update** loads the newest image of the same main version and replaces only what has changed. The data stays. If an image cannot be loaded, everything goes on as before. Make a [backup](Backups.md) first: many applications change their database during an update and cannot go back.

## Own applications

`--apps /etc/whiter/apps.yaml` (`WHITER_APPS`) adds more applications, or replaces built-in ones with the same `id`. The file is a list in the same form as [the built-in ones](https://github.com/serhatzahman/WhiteR-VE/tree/master/crates/whiter-oci/apps). The Compose file inside follows the same rules as that of any stack.

## Limits to know

- The size of the disk cannot be changed later. Films and photos need a lot of space.
- Ports below 1024 cannot be used. That is why software such as Pi-hole or AdGuard Home, which has to answer at port 53, is missing.
- Films and music are uploaded with the built-in file page of Jellyfin and Navidrome. Folders of the host cannot be connected.
- Vaultwarden needs `https`. Give it a name in the [reverse proxy](Networks.md).
- Home Assistant finds no devices by itself, because it is in a network of its own. Devices are added with their address.
- If an application is deleted, its passwords stay in the vault until they are deleted there.
