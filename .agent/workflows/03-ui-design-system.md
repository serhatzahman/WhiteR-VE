# WhiteR VE — Native UI Design System (Pure Rust `iced` Desktop & Kotlin Jetpack Compose Android)

> **Usage:** Shared visual design tokens, layout rules, typography, and UX specifications for both native clients and the embedded web interface (zero WebView, zero emojis).

## 1. Brand Identity & Icon Standard

- **Dual-Asset Logo Lockup:**
  - **Emblem (Circuit-free, textless transparent WebP):** `assets/brand/whiter-emblem.webp` (`40-44px/dp`).
  - **Wordmark (`WhiteR VE`, transparent WebP) + Subtitle:** `assets/brand/whiter-wordmark.webp` paired with a subtle silver **`Virtual Environment`** subtitle directly underneath, sized and tracked so its horizontal width **never exceeds** the width of `WhiteR VE` (`6.5px` desktop / `5.5px` Android).
- **Strict Zero-Emoji Rule:** Zero emojis anywhere in UI, alerts, or labels. Use exclusively minimalist monochrome vector icons (**Lucide SVG** on Desktop, **Material Symbols / Lucide VectorDrawable** on Android).
- **Geometry:** Asymmetric Bento cards (`12px/12dp` radius), sharp `1px/1dp` neutral silver-gray borders, tabular monospace metrics (`JetBrains Mono`), UI copy in `Inter` / `Space Grotesk`.

## 2. Shared Color Tokens (Pure Neutral Black Dark & Pure White Light)

| Token Role | Dark Theme (Pure Black — Zero Blue Tint) | Light Theme (Pure White) |
| :--- | :--- | :--- |
| `bg_canvas` | `#000000` | `#F2F5F9` |
| `bg_surface` | `#0A0A0A` | `#FFFFFF` |
| `bg_elevated` | `#141414` | `#EEF2F7` |
| `border_subtle` | `#222222` | `#DCE3EC` |
| `border_platinum` | `#3A3A3A` | `#B6C3D4` |
| `text_primary` | `#FAFAFA` | `#0B1220` |
| `text_secondary` | `#D4D4D4` | `#334155` |
| `text_muted` | `#8A8A8A` | `#64748B` |
| `status_ok` | `#10B981` | `#059669` |
| `status_warn` | `#F59E0B` | `#D97706` |
| `status_err` | `#EF4444` | `#DC2626` |

- **7 Live Accent Palettes (Settings):** Platinum (`#FFFFFF` / `#0F172A`, default), Silver (`#C0C0C0` / `#52525B`), Ice Blue (`#38BDF8`), Emerald (`#10B981`), Violet (`#A78BFA`), Amber (`#F59E0B`), Crimson (`#F43F5E`).

## 3. Windows & Linux Desktop Layout (`apps/desktop` — Pure Rust `iced` + `wgpu`)

- **Overflow-Proof 2-Row Workstation Header:**
  - Row 1: Rabbit emblem + `WhiteR VE` / `Virtual Environment` lockup, cluster badge (`whiter-prod-01`), project selector (`prod-core`); right side: `+ Create` dropdown (`KVM VM`, `LXC CT`, `Docker/OCI Compose`), `Ctrl+K` command palette, alert bell, `TR/EN` (`fluent-bundle`), theme toggle, Settings icon.
  - Row 2: Navigation tabs (*Overview, Topology, IronRDP, Backup, Network & MCP, Settings*) + right-aligned WireGuard (`wg0`), Tailscale/Headscale (`ts0 MagicDNS`), and Green Cluster badges.
- **Overview (Master-Detail):**
  - Top 4-KPI strip (Active VM/CT, Cluster CPU, Memory, ZFS/S.M.A.R.T.).
  - Left column: `All | VM | CT` filter pills + collapsible **project/tag groups** (`prod-core`, `staging`) with thin inline **CPU/RAM mini progress bars** and 1-click Console/Power actions.
  - Right column: Selected workload detail card (`IronRDP / SPICE / PTY` — never mention noVNC/web), quick actions (Console, Snapshot, Reboot, Panic Isolate, Rescue Boot, Convert to Template / ZFS Linked Clone), and tabs (*Hardware Hot-Plug, Snapshots, Audit*).
  - Bottom strip: Live `wgpu` CPU/IOPS telemetry graph + node cards (`pve-01`, `pve-02`) with Maintenance Mode toggle, Watt/kWh cost readout, and `fio`/`iperf3` benchmark trigger.
  - Window footer: Slim collapsible **Live Tasks (Task Drawer)** bar showing active migration/backup/snapshot/ISO progress percentages.
- **`+ Create` Wizard:** SHA-256 verified multi-OS/version catalog (Debian 13/12/11, Ubuntu, Windows Server/Desktop, Rocky, Fedora, Arch, Alpine, OCI), **Preset vs. Custom** modes, **`GB / MB` RAM unit selector**, and 1-click **Secrets Vault** SSH/Tailscale key picker.

## 4. Android App Layout (`apps/android` — Native Kotlin + Jetpack Compose)

- **TopAppBar:** Emblem + `WhiteR VE` / tight `Virtual Environment` subtitle, live `ts0` badge, and 1-tap `+ VM/CT` button.
- **4-Tab Bottom NavigationBar:**
  1. **Overview:** Biometric JIT banner, crimson **Slide-to-Isolate + Biometric** Panic Isolation slider (prevents accidental taps), 2x2 Pure Black KPI Bento grid, Glance Home Widget parity, and quick console rows.
  2. **VM / CT:** `All | VM | CT` filters, workload cards, and embedded mobile **IronRDP / PTY Console** with horizontal keyboard shortcut strip (`Ctrl+Alt+Del`, `Win+R`, `Tab`, `Esc`, `Alt+Tab`).
  3. **Net & DR:** Tailscale/Headscale controls, MCP destructive JIT guard, ZFS/S.M.A.R.T./Watt cards, SureBackup trigger, and Rescue Boot.
  4. **Settings:** Pure Black / Pure White theme switch, **7 live accent color swatches (including Silver)**, instant `TR / EN` switch (`AppCompatDelegate`), Android Keystore biometric lock, Alert Rules, Air-Gapped toggle, and Host Config Backup.
