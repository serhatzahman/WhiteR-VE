# Getting started

[Türkçe](Baslangic.md)

## Trying it out

This needs nothing but [Rust](https://rustup.rs) and works on Windows and Linux. The machines are only simulated.

```bash
git clone https://github.com/serhatzahman/WhiteR-VE.git
cd WhiteR-VE
cargo run --release -p whiter-daemon --bin whiterd -- --dev
```

The daemon listens on `http://127.0.0.1:8443`, creates the user `admin`, and writes the password to `data/whiterd/dev-admin-password.key`. Then start the desktop app in a second window and log in there:

```bash
cargo run --release -p whiter-desktop
```

![Login of the desktop app](images/en/desktop-login.webp)

Or use the command line:

```bash
cargo run --release -p whiter-cli --bin whiterctl -- login test --endpoint http://127.0.0.1:8443 -u admin
cargo run --release -p whiter-cli --bin whiterctl -- status
```

## Preparing a host

The [installation ISO](Installation.md) does all of this by itself on an empty computer. The rest of this page is for a Linux that is already installed.

Real workloads need Linux with cgroups v2 and a processor with VT-x or AMD-V. The script is written for Ubuntu 24.04 LTS and installs QEMU, LXC, Podman, ZFS, and the other programs that `whiterd` uses:

```bash
bash scripts/setup-ubuntu-dev.sh
cargo build --release
```

## Running real virtual machines

On Linux `whiterd` uses KVM by default. It needs access to `/dev/kvm`, plus `qemu-system-x86_64`, `qemu-img`, OVMF, and, for shielded VMs, `swtpm`. With `--dev`, or on other systems, it only simulates workloads unless `--hypervisor kvm` is given.

```bash
whiterd --storage-pool fast=/srv/nvme --storage-pool slow=/srv/hdd --bridge vmbr0
```

- Put images for new disks into `<data-dir>/images` and installation or rescue media into `<data-dir>/iso`.
- Bridges must already exist. VLANs need a bridge with `vlan_filtering` turned on. Without it, guests on that bridge can reach every VLAN it carries by tagging their own frames, so do not connect such a bridge to a trunk port.
- Bridges, PCI passthrough, and SR-IOV need root privileges.
- VMs keep running while `whiterd` restarts. A systemd unit must set `KillMode=process`, or systemd ends them together with the daemon.
- Virtual machines that are made from a cloud image install the QEMU guest agent at their first start, if they reach the package sources of their system. Their addresses then show in the lists of the web interface.
- Linux guests: run `whiter-guest-agent` as root. Windows guests: install the QEMU guest agent from the virtio-win drivers, which freezes volumes through VSS.

## Installing the daemon as a service

[`scripts/systemd`](https://github.com/serhatzahman/WhiteR-VE/tree/master/scripts/systemd) has the services, which the package `whiter-ve` contains together with the programs. `scripts/package-server.sh` builds it, and `apt install ./whiter-ve_<version>_amd64.deb` installs it on Debian and Ubuntu. Put the options into `/etc/whiter/whiterd.env` and run `systemctl enable --now whiterd`. Enable `whiter-boot-check.timer` only on hosts that use boot environments. [Updates](Installation.md#updates) work in the same way.

A first `/etc/whiter/whiterd.env`:

```ini
WHITER_BIND=10.0.0.1:8443
WHITER_TLS_CERT=/etc/whiter/tls.crt
WHITER_TLS_KEY=/etc/whiter/tls.key
WHITER_VAULT_PASSPHRASE_FILE=/etc/whiter/vault-passphrase
WHITER_ADMIN_PASSWORD_FILE=/etc/whiter/first-password
WHITER_STORAGE_POOLS=fast=/srv/nvme
```

- Any address but the loopback one needs a certificate. It may be self-signed: the clients show its fingerprint once and accept only this certificate from then on.
- The password in `first-password` is good for the first login only and has to be changed there.
- Keep the passphrase of the vault in a safe place as well. Without it, nobody can read the stored secrets.
- Stopping, isolating, and deleting need the approval of a second administrator. For a single administrator there is `WHITER_ALLOW_SELF_APPROVE_BREAKGLASS=true`, which the installation sets when you say that you are the only one. You then approve your own requests: with the **Approve** button that the web interface shows next to the request, with `whiterctl approvals approve`, or at once with `whiterctl --approve-own`. Every such use is in the audit log.
- `whiterd --help` lists all options.

## Going on

[Storage](Storage-and-Imports.md), [networks](Networks.md), [containers and stacks](Containers-and-Stacks.md), [backups](Backups.md), and [several hosts](Cluster.md).
