# WhiteR VE — System Architecture (Pure Rust Server + Pure Rust Desktop + Kotlin Android)

> **Usage:** Reference this architecture specification in **Antigravity Neon** with **Opus 5.6** for all crate boundaries and subsystem designs.

## Mission

Build **WhiteR VE (`Virtual Environment`)**, an open-source (Apache-2.0) Rust virtualization platform combining Proxmox VE, vSphere/ESXi, Veeam, Hyper-V, Zero-Trust networking, and MCP automation — with native clients first, zero WebView, and an optional embedded web interface that is only reachable through Tailscale, WireGuard, or the host itself:

1. **Hypervisor & Server Core (Linux):** Pure Rust (`whiterd`, REST/WebSocket + mTLS gRPC API, embedded `redb` KV store).
2. **Desktop Client (Windows & Linux):** Pure Rust (`iced` + `wgpu` + multi-monitor native `ironrdp`/SPICE/VNC/PTY + drag-and-drop file transfer).
3. **Mobile Client (Android):** Native **Kotlin + Jetpack Compose** (`whiter-ffi` via `uniffi`, Glance Home Widget, `BiometricPrompt` JIT & slide-to-isolate panic control).

## Technology Stack & Full Feature Matrix

| Layer | Crate / App | Technologies & Capabilities |
| :--- | :--- | :--- |
| Core, Quotas & Vault | `whiter-core` | Domain models, `StateStore` (`redb`), `HypervisorBackend` trait (future pure-Rust kernel boundary), `project_id` Multi-Tenancy quotas, `MemorySpec` (`GB`/`MB`), encrypted Secrets Vault (`SecretEntry`), Alert Rules (`AlertRule`), Day-2 models |
| API, Security & Telemetry | `whiter-api` + `whiter-audit` | `axum`, `rustls`, `utoipa`, JWT/Argon2id, FIDO2/Passkey + TOTP, JIT approvals, RDP/SSH Session Recording, Ed25519 immutable Audit Log, Prometheus `/metrics`, Webhooks (Telegram, Discord, Slack, ntfy, Gotify) |
| KVM / QEMU | `whiter-kvm` | QMP JSON-RPC, GPU-P / SR-IOV VFIO, Dynamic Memory (`virtio-mem`), Shielded VMs (`swtpm` vTPM 2.0 + LUKS/ZFS), Storage vMotion, Live USB/PCIe Hot-Plug, Cloud-Init & Windows `unattend.xml`, Golden Image / Linked Clone, One-Click Rescue Boot |
| Migration & Catalog | `whiter-migrate` | ESXi / Proxmox / Hyper-V Live Importer (`.vmdk`/`.vhdx`/`.ova` + VirtIO), SHA-256 verified ISO/VirtIO/LXC/OCI template catalog, Air-Gapped local mirror |
| Guest Agent | `whiter-guest-agent` | Linux & Windows (VSS) App-Aware Freeze/Thaw, IP reporting, clipboard/file transfer bridge |
| LXC & Docker/OCI | `whiter-lxc` + `whiter-oci` | Unprivileged LXC (`cgroups` v2, PTY, Tailscale auto-join) + native Docker/Podman & `docker-compose.yml` stack management |
| Storage | `whiter-storage` | Directory, ZFS, LVM-Thin, NFS, Ceph RBD, Storage vMotion, ZFS Linked Clones, ZFS Boot Environments (A/B atomic rollback), `fio` IOPS benchmark |
| Network, SDN, Proxy & Zero-Trust | `whiter-net` + `whiter-proxy` | `rtnetlink` Bridge/VLAN/VXLAN, atomic `nftables` (Panic Isolate & Live Firewall Flow Inspector), vDS Port Mirroring & QoS, WireGuard Mesh, Tailscale/Headscale (MagicDNS, Subnet Router, Exit Node, SSH), embedded ACME/Let's Encrypt Reverse Proxy, `iperf3` benchmark |
| Cluster, DRS, HA & Power | `whiter-cluster` + `whiter-ha` | `openraft`, mTLS gRPC, WhiteR DRS, One-Click Node Maintenance Mode, vApp boot groups, Declarative Host Profiles (TOML), Clusterless Off-Site Replication, Green Cluster (IPMI/Redfish/WoL), S.M.A.R.T. sensors, Watt/kWh cost tracking, Power/Ops Scheduler |
| Backup & DR | `whiter-backup` | Incremental Zstd/AES-256-GCM backups, Instant VM Recovery (Rust NBD + overlay), SureBackup (isolated SDN verification), Granular File Restore, WORM Immutable backups, encrypted Host Config Backup, Air-Gapped removable media transport |
| IaC & Automation | `whiter-iac` | **Pure-Rust** Terraform / OpenTofu gRPC Provider (`tfplugin6` + `tonic`) and declarative `whiterctl apply` engine (zero Go) |
| AI / IDE Control (MCP) | `whiter-mcp` | Local Rust MCP server (`stdio` + Streamable HTTP/SSE) for Antigravity Neon & Opus 5.6, Read-Only/Operator scopes, JIT destructive guard, Ed25519 audit logging |
| Shared Client & FFI | `whiter-client` + `whiter-ffi` | `reqwest` (`rustls`), `tokio-tungstenite`, embedded WireGuard, Tailscale MagicDNS & Headscale connector, TLS pinning, `uniffi` Kotlin bindings |
| **Desktop (Win & Linux)** | `apps/desktop/` | **Pure Rust `iced` + `wgpu`**, multi-monitor `ironrdp` / SPICE / PTY, `fluent-bundle` (`tr`/`en`), OS `keyring` |
| **Android Client** | `apps/android/` | **Kotlin + Jetpack Compose**, `whiter-ffi`, Android Keystore + `BiometricPrompt`, Glance Widget, Slide-to-Isolate panic control |
| **Bare-Metal ISO** | `scripts/build-whiter-iso.sh` | **Debian 13 (Trixie)** minimal installer ISO (`debootstrap` + `live-build`) with ZFS root, KVM/QEMU, LXC, `nftables`, `whiterd`, and Tailscale |

## Development Strategy & Future Pure-Rust Kernel Vision

- **Dev/Test Environment:** Ubuntu 24.04 LTS (`scripts/setup-ubuntu-dev.sh`).
- **Implementation Priority:** Server core vertical slice first (`whiterd`, `redb`, `whiter-api`, `whiter-kvm`/`whiter-lxc`), followed by Desktop and Android clients.
- **State Store:** Pure-Rust embedded ACID KV store **`redb`** behind `StateStore` trait.
- **Pure-Rust Kernel Readiness:** Upper layers interact only with `HypervisorBackend` and `HostOsAdapter` traits, enabling future migration to a custom pure-Rust kernel/VMM.

## Monorepo Layout

```text
whiter-ve/
├── Cargo.toml
├── mcp.json
├── PHASE_1_PROMPT.md
├── scripts/
│   ├── setup-ubuntu-dev.sh
│   └── build-whiter-iso.sh
├── crates/
│   ├── whiter-core/
│   ├── whiter-audit/
│   ├── whiter-client/
│   ├── whiter-ffi/
│   ├── whiter-guest-agent/
│   ├── whiter-kvm/
│   ├── whiter-migrate/
│   ├── whiter-lxc/
│   ├── whiter-oci/
│   ├── whiter-storage/
│   ├── whiter-net/
│   ├── whiter-proxy/
│   ├── whiter-cluster/
│   ├── whiter-ha/
│   ├── whiter-backup/
│   ├── whiter-api/
│   ├── whiter-daemon/
│   ├── whiter-web/
│   ├── whiter-cli/
│   ├── whiter-mcp/
│   └── whiter-iac/
├── apps/
│   ├── desktop/
│   └── android/
└── assets/brand/
```
