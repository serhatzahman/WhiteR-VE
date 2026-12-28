# WhiteR VE — Phased Implementation Roadmap (Antigravity Neon & Opus 5.6)

> **Usage:** Execute each phase sequentially inside **Antigravity Neon** using **Opus 5.6**.

## Phase 1 (Priority #1 — Ubuntu Server Core): `whiterd`, Embedded `redb`, Security & REST/WS API
- Implement `whiter-core` `StateStore` backed by pure-Rust **`redb`** (ACID, panic-free) and establish `HypervisorBackend` / `HostOsAdapter` trait boundaries.
- Build `whiter-api`, `whiter-audit`, and `whiter-daemon`: Axum REST + OpenAPI + WebSocket telemetry, Argon2id/JWT auth, `project_id` quota enforcement, TOTP + FIDO2/Passkey, JIT approvals, Ed25519 immutable Audit Log, encrypted Secrets Vault (`redb` + AES-256-GCM), Alert Rules engine, Prometheus `/metrics`, and Webhook dispatcher (Telegram/Discord/Slack/ntfy/Gotify).

## Phase 2: KVM / QEMU, Cloud-Init/Unattend, GPU SR-IOV, Hot-Plug, Shielded VMs & Rescue Boot
- Implement QMP JSON-RPC backend behind `HypervisorBackend`, GPU-P/SR-IOV, `virtio-mem`, Shielded VMs (`swtpm` vTPM 2.0 + LUKS/ZFS), Storage vMotion, Live USB/PCIe Hot-Plug, Cloud-Init & Windows `unattend.xml` (with Secrets Vault & Tailscale Auth Key injection), One-Click Rescue Boot, and `whiter-guest-agent` (Linux/Windows VSS freeze/thaw).

## Phase 3: Storage, Migration Importer & Verified Template Catalog
- `DirectoryBackend`, `ZfsBackend` (including ZFS Linked Clones & Golden Image conversion), `LvmThinBackend`, Ceph RBD, and Storage vMotion.
- ESXi / Proxmox / Hyper-V Live Importer (`.vmdk`/`.vhdx`/`.ova` + VirtIO) and SHA-256 verified ISO/VirtIO/LXC/OCI store (with Air-Gapped local mirror mode).

## Phase 4: Unprivileged LXC (`whiter-lxc`) & Native Docker/Podman Compose (`whiter-oci`)
- Unprivileged UID/GID mapping, cgroups v2 quotas, PTY terminal, Tailscale MagicDNS auto-join, and native OCI/Compose stack management.

## Phase 5: SDN, WireGuard Mesh, Tailscale/Headscale, Reverse Proxy & Flow Inspector
- `rtnetlink` Bridge/VLAN/VXLAN, atomic `nftables` (Panic Isolate & Live Firewall Flow Inspector), vDS Port Mirroring/QoS, WireGuard Mesh, Tailscale/Headscale management, and `whiter-proxy` (ACME/Let's Encrypt HTTPS + Tailscale Serve).

## Phase 6: Cluster (`openraft`), DRS, Maintenance Mode, ZFS A/B Updates & Green Cluster
- Replicate `StateStore` via `openraft`, mTLS gRPC, HA fencing, WhiteR DRS, One-Click Node Maintenance Mode, ZFS Boot Environments (A/B atomic host update & rollback), vApp groups, TOML Host Profiles, Clusterless Off-Site Replication, Green Cluster (IPMI/Redfish/WoL), S.M.A.R.T. sensors, Watt/kWh cost tracking, and Scheduled Power/Ops Calendar.

## Phase 7: Veeam-Grade Backup, CLI, Pure-Rust IaC & MCP Server
- Instant VM Recovery (Rust NBD + overlay), SureBackup (isolated SDN test), Granular File Restore, WORM Immutable backups, encrypted Host Config Backup, and built-in `fio`/`iperf3` benchmarks.
- `whiterctl` CLI, **`whiter-iac`** (pure-Rust `tfplugin6` gRPC Terraform/OpenTofu provider + `whiterctl apply`, zero Go), and **`whiter-mcp`** (`stdio` + Streamable HTTP/SSE for Antigravity Neon & Opus 5.6 with JIT destructive protection).

## Phase 8: Windows & Linux Desktop App — Pure Rust (`apps/desktop/`)
- Pure Rust `iced` + `wgpu` (zero WebView, zero emojis, Lucide SVG icons only), Pure Black `#000000` / Pure White themes, 7 live accent colors (including Silver `#C0C0C0`), `fluent-bundle` (`tr`/`en`), OS `keyring`.
- 2-row workstation header, project-grouped Master-Detail workload list with inline CPU/RAM mini-bars, collapsible bottom **Live Tasks** drawer, `+ Create` wizard (`GB`/`MB` RAM selector + Secrets Vault picker), layered interactive Topology Map with drag-and-drop Live Migration, multi-monitor `ironrdp` / SPICE / PTY console, and `.msi`/`.AppImage`/`.deb` packaging.

## Phase 9: Android App — Native Kotlin + Jetpack Compose (`apps/android/`)
- `whiter-ffi` (UniFFI + WireGuard/Tailscale MagicDNS), identical Pure Black / Pure White + 7 accent colors theme, `tr`/`en` localization, Material Symbols vector icons (zero emojis).
- Glance Home Widget, Slide-to-Isolate + `BiometricPrompt` Panic Isolation, 4-tab NavigationBar (`Overview`, `VM / CT`, `Net & DR`, `Settings`), embedded mobile IronRDP/PTY console with shortcut strip, and APK/AAB release pipeline.

## Phase 10: Debian 13 (Trixie) Bare-Metal Installer ISO
- Complete `scripts/build-whiter-iso.sh` (`debootstrap` + `live-build`) producing a minimal **Debian 13 (Trixie)** bare-metal ISO with ZFS root, KVM/QEMU, LXC, `nftables`, `whiterd`, `whiterctl`, and optional Tailscale pre-wired.

## Phase 11: Updates, Snapshots, Automatic Addresses & History
- `whiter-ve` `.deb` (`scripts/package-server.sh`) with a signed APT repository (`scripts/package-repository.sh`), and the ISO built from the same package. Updates restart only the daemon.
- Snapshots of VMs, containers, and stacks on all pools, DHCP + DNS inside `whiterd` for managed networks, and one year of usage history (`redb`, condensed per level) with graphs in both apps, `whiterctl`, and `whiter-mcp`.

## Phase 12: Cloud Backups, App Store & Notifications
- Backup repositories on S3 and SFTP and on removable disks, 17 applications with a few questions (`whiter-core` app store), and notices on the phone, the desktop, and through chat services.

## Phase 13: Embedded Web Interface (`crates/whiter-web`)
- Hand-written HTML, CSS, and JavaScript modules inside `whiterd` without a build step, with xterm.js and noVNC for consoles. Same themes, accent colors, and languages as the native clients.
- Pages are only served through Tailscale, WireGuard, or the host itself (`WHITER_WEB_ACCESS=vpn|lan|off`), with a strict Content Security Policy, sessions per tab, an idle limit, and JIT approvals.

## Phase 14: Everyday Comforts — Updates, Shared Folders, UPS, Sign-In & Ready Packages
- One-click updates of hosts from signed releases (Ed25519), disk growth of VMs, containers, and stacks, clones of containers, stacks, and snapshots, Pi-hole and AdGuard Home on port 53.
- Shared folders as SMB network drives and as volumes of stacks, UPS support through Network UPS Tools with a clean shutdown, notices as e-mails, user management in all clients, and OpenID Connect sign-in (browser and native clients with a compared code).
- Storage, firewall, alerts, users, and vault in the web interface. Sound and shared clipboard for VM screens (RFB audio, `qemu-vdagent`) and RDP. Ready packages of the desktop app (`.msi`, `.deb`, `.AppImage`) and the Android app (`.apk`).

## Phase 15: Fast Backups, Safe App Updates, Storage Forecasts & Tags
- Backups of running VMs read only what QEMU has marked in persistent dirty bitmaps, exported over NBD, with a full read at least every 30 days and whenever the marks cannot be trusted.
- The registries are asked once a day for newer images. An update takes a snapshot, watches the services, and goes back by itself if they do not run.
- Estimates of when a storage pool will be full (median of slopes over the recorded history), with a notice 14 days ahead.
- Tags and notes on every workload, filters, actions on several at once, and backup plans by tag, in all clients, `whiterctl`, descriptions, Terraform, and MCP.
