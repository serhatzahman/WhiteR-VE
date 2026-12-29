# WhiteR VE — Antigravity Neon & Opus 5.6 Workspace Rules

This file serves as `.agent/rules/whiter-rules.md` inside **Antigravity Neon**. **WhiteR VE (`Virtual Environment`)** is an open-source (Apache-2.0), pure-Rust Proxmox VE alternative with native clients first and an optional web interface behind the VPN:

- **Hypervisor / Server Core (Linux):** Pure Rust (`whiterd`, `axum`, `tokio`, `redb`, `openraft`)
- **Desktop Client (Windows & Linux):** Pure Rust (`iced` + `wgpu` GPU-accelerated native GUI — zero WebView/browser)
- **Mobile Client (Android):** Native Kotlin + Jetpack Compose (`whiter-ffi` via `uniffi` — zero WebView)
- **Web Interface (optional):** Hand-written HTML, CSS, and JavaScript modules embedded in `whiterd` (`crates/whiter-web`), reachable only through Tailscale, WireGuard, or the host itself

## 1. Antigravity Neon & Opus 5.6 Role Split

| Responsibility | Antigravity Neon (Orchestration & Workspace) | Opus 5.6 (Reasoning & Code Engine) |
| :--- | :--- | :--- |
| **Task Management** | Breaks milestones into tasks and tracks implementation artifacts. | Designs architectural boundaries, API contracts, and domain models across Rust server, Rust desktop, and Kotlin Android. |
| **Coding & Refactor** | Applies multi-file diffs, manages the monorepo tree, and runs Git workflows. | Writes idiomatic, panic-free Rust (`tokio`, `axum`, `redb`, `iced`, `uniffi`) and modern Kotlin (Jetpack Compose, Coroutines). |
| **Build & Test (Rust)** | Runs `cargo fmt`, `cargo clippy`, `cargo test`, and `whiterd` / `whiter-desktop` binaries. | Fixes borrow-checker, lifetime, async, and GUI state issues at root cause. |
| **Build & Test (Android)** | Runs `./gradlew testDebugUnitTest assembleDebug` inside `apps/android`. | Builds Compose UI, ViewModel, Android Keystore, `BiometricPrompt`, and UniFFI integration. |
| **Security & Audit** | Enforces `cargo audit`, `cargo deny`, and Android Lint gates. | Isolates `unsafe`, prevents command injection, enforces TLS certificate pinning, RBAC, and JIT approvals. |

## 2. Mandatory Engineering Rules

1. **Native Clients First, Zero WebView:** Desktop is pure Rust (`iced` + `wgpu`); Android is native Kotlin + Jetpack Compose. Neither contains a WebView, Electron, or Tauri. HTML, CSS, and JavaScript exist only in `crates/whiter-web`, under these conditions:
   - It is optional (`WHITER_WEB_ACCESS=vpn|lan|off`). The default `vpn` answers only connections through Tailscale or WireGuard and from the host itself.
   - Files are written by hand and embedded in `whiterd`. No Node.js, no build step, no TypeScript, no framework, and nothing loaded from other servers. Third-party code (xterm.js, noVNC) is included unmodified in `assets/vendor` together with its license.
   - It uses only the public API with the rights of the account, including JIT approvals, under a strict Content-Security-Policy. Text from the server is never inserted as HTML.
2. **Zero Go Policy:** The Terraform / OpenTofu provider (`tfplugin6` gRPC via `tonic`) and declarative `whiterctl apply` IaC engine live in `crates/whiter-iac` in **pure Rust**. Only Rust, Kotlin (Android), shell setup/ISO scripts, and the web files of `crates/whiter-web` are permitted.
3. **Zero Panics (Rust):** Production crates strictly forbid `.unwrap()` and `.expect()`. Libraries use `thiserror`; binaries use `anyhow` or typed domain errors.
4. **Isolated `unsafe` Policy:** `unsafe` is allowed only for low-level Linux FFI/ioctl/KVM calls, and every block requires an explicit `// SAFETY: ...` justification comment.
5. **Command Injection Prevention:** Never invoke external binaries (`qemu-system-x86_64`, `zfs`, `zpool`, `lvs`, `ip`, `nft`, `fio`, `iperf3`) via `sh -c`; always use `tokio::process::Command` with explicit argument arrays and strict input validation.
6. **Shared Client Core (`whiter-client` + `whiter-ffi`):** API/WS communication, multi-cluster profiles, TLS pinning, WireGuard, and Tailscale/Headscale MagicDNS resolution live centrally in `whiter-client` and are consumed directly by desktop/CLI/MCP and via `uniffi` by Android.
7. **Brand, Theme & i18n Consistency:** Desktop, Android, and the web interface implement the black and platinum look of `DESIGN.md`: a Dark Theme on pure black (`#000000` page, `#0C0C0D` card, `#161617` tile, zero blue tint), a Light Theme on pure white (`#FFFFFF` page and card, `#F1F2F4` tile), a top bar that stays black in both themes, 7 live Accent Colors as metal gradients of three stops (Platinum by default, Silver, Ice Blue, Emerald, Violet, Amber, Crimson), the embedded `Figtree` typeface, full Turkish (`tr`) and English (`en`) localization, circuit-free rabbit emblem (`assets/brand/whiter-emblem.webp`), and `WhiteR VE` wordmark (`assets/brand/whiter-wordmark.webp`) with a tight `Virtual Environment` subtitle not wider than `WhiteR VE`.
8. **Strict Zero-Emoji Rule:** Never use emojis anywhere in documentation, code comments, Desktop UI, Android UI, or the web interface. Use only crisp vector icons (**Lucide SVG** on Desktop and the web, **Material Symbols / Lucide VectorDrawable** on Android).
9. **MCP Security & Audit (`whiter-mcp`):** The local Rust MCP server for Antigravity Neon and Opus 5.6 runs with scoped tokens (`read-only` / `operator`), guards destructive actions (`stop`, `delete`, `isolate`, `exec`) with optional FIDO2/Android JIT approval, and logs every call to the Ed25519-signed Audit Log.
10. **Multi-Tenancy & Atomic Host Updates:** All workload, storage, and network models carry `project_id` and enforce vCPU/RAM/ZFS/VLAN quotas. Host updates use ZFS Boot Environments (A/B) with automatic rollback.
11. **Ubuntu Dev Target, Embedded `redb`, Open Source & Future Pure-Rust Kernel Boundary:**
    - **Target Dev/Test OS:** Ubuntu 24.04 LTS (`scripts/setup-ubuntu-dev.sh`); Bare-Metal Installer ISO targets **Debian 13 (Trixie)** (`scripts/build-whiter-iso.sh`).
    - **First Vertical Slice:** Server core first (`whiterd` -> `whiter-api` -> `redb` -> `whiter-kvm`/`whiter-lxc`).
    - **State Store:** Pure-Rust embedded ACID key-value store **`redb`** behind the `StateStore` trait (replicated via `openraft` in Phase 6).
    - **License:** Open Source (`Apache-2.0`).
    - **Future Pure-Rust Kernel Readiness:** Keep all hypervisor/OS interactions behind `HypervisorBackend` and `HostOsAdapter` traits so Linux KVM/QEMU can later be swapped for a custom pure-Rust kernel/VMM without rewriting upper layers.
12. **Day-2 Operational Standard, Secrets Vault & Alert Rules:** Support Debian 13 Bare-Metal ISO builder, ZFS Linked Clone / Golden Image pipeline, IPMI/RAPL Watt & kWh cost tracking, Air-Gapped mode, One-Click Rescue Boot, encrypted Host Config Backup, Scheduled Power/Operations Calendar, built-in `fio`/`iperf3` benchmarking, encrypted `redb` Secrets Vault (Argon2id + AES-256-GCM), and threshold-based Alert Rules (CPU, ZFS capacity, NVMe temperature).

## 3. Antigravity Neon Verification Gates

For Rust changes:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For Android (Kotlin) changes:
```bash
cd apps/android && ./gradlew testDebugUnitTest assembleDebug
```
