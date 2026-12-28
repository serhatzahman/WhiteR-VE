# WhiteR VE — UI Design System (Rust `iced` Desktop, Jetpack Compose Android, Web Interface)

> **Usage:** Shared tokens, layout rules, and behavior of all three clients. The web interface of `whiterd` sets the look, and the native clients follow it. No WebView and no emojis anywhere.

## 1. Brand & Icons

- **Lockup:** rabbit emblem (`assets/brand/whiter-emblem.webp`) and wordmark (`assets/brand/whiter-wordmark.webp`) with the subtitle **`Virtual Environment`** underneath, which is **never wider** than `WhiteR VE`.
- **Icons:** Lucide only, in one color. An icon needs a reason: titles of sections have none. An icon without text beside it has a label for screen readers and, with a mouse, a tooltip.
- **Type:** `Public Sans` for everything, also for numbers (tabular figures). `JetBrains Mono` only for what is typed or copied: addresses, keys, commands.
- **Shape:** cards with a line of `1px` and a radius of `10px`. No shadows on cards, no gradients, no glow.

## 2. Tokens

| Role | Dark | Light |
| :--- | :--- | :--- |
| canvas | `#000000` | `#F2F5F9` |
| surface | `#0A0A0A` | `#FFFFFF` |
| elevated | `#141414` | `#EEF2F7` |
| border | `#222222` | `#D6DFEB` |
| platinum (borders of controls) | `#3A3A3A` | `#A8B8CC` |
| text | `#FAFAFA` | `#0B1220` |
| secondary | `#D4D4D4` | `#334155` |
| muted | `#9E9E9E` | `#52637A` |
| ok | `#10B981` | `#047857` |
| warn | `#F59E0B` | `#B45309` |
| err | `#F87171` | `#B91C1C` |
| networks on the map | `#38BDF8` `#A78BFA` `#F472B6` `#FACC15` `#2DD4BF` | `#0369A1` `#6D28D9` `#BE185D` `#A16207` `#0F766E` |

- The dark theme has no blue tint. Text keeps a contrast of 4.5:1 on every surface, also when muted.
- **Accents (settings):** Platinum (`#FFFFFF` / `#0F172A`, default), Silver (`#C0C0C0` / `#52525B`), Ice Blue (`#38BDF8`), Emerald (`#10B981`), Violet (`#A78BFA`), Amber (`#F59E0B`), Crimson (`#F43F5E`). Where the accent is text or a line, the light theme uses a darker shade.

## 3. Rules for Every Page

- **One** filled button per page or dialog. Everything else is outlined, and what is seldom needed is in the menu behind the ellipsis.
- A state is a dot **and** a word. Color never says something alone. Badges are neutral.
- Facts in one line are separated by ` · `. Units and decimals follow the language (`%23`, `5,6 GB` in Turkish; `23%`, `5.6 GB` in English).
- The load of a workload is a share of **all** its virtual processors, in lists, meters, and graphs alike. The server counts in percent of one processor (`cpu_pct / vcpus`).
- A page that is empty says why and offers the next step. A problem is told where it happened, with what helps.
- What destroys something asks first. Isolating a guest needs a slider on the phone. Requests of assistants wait in a card with **Deny** and **Approve**.
- Touch targets have at least `48dp` on the phone. Everything on the desktop and the web can be reached with the keyboard, and the focus is visible.
- Nothing is cut off with long names, many workloads, large text, or a narrow window.

## 4. Desktop & Web

- **Sidebar** (`256px`): lockup, project, the pages (*Overview, Topology, Applications, Backup, Network, Settings*, on the desktop also *IronRDP* with all consoles), the workloads (desktop), running tasks, and the account. On a narrow window, the web interface has a bar at the top and one at the bottom instead.
- **Overview:** requests that wait, four figures (workloads, CPU, memory, storage), hosts with their memory divided among the workloads, a table of the workloads with search and filters, and measurements.
- **Workload:** a page of its own with state, main action, menu, and tabs (*Summary, Snapshots, Backups, Audit log*).
- **Topology:** a map in columns from outside to inside: tunnels and network cards, networks, hosts with their workloads. Lines have the color of their network. Choosing something shows only its path and explains it at the side. Dropping a workload on another host moves it, and the menu does the same without a mouse.
- `Ctrl+K` finds workloads and commands.

## 5. Android

- **Bar at the top:** emblem, project, bell, and **+**. **Bar at the bottom:** *Overview, Apps, Backup, Network, Menu*. The menu leads to the topology, hosts, assistants, and settings.
- Cards are inset by `16dp` and at most `720dp` wide, in the middle of a tablet or a phone on its side.
- **Topology:** the same map as a list from outside to inside. What was chosen is explained in a panel at the bottom, and everything that does not belong to it steps back.
- Fingerprint, face, or screen lock before anything that could do harm. Consoles have a row of the keys that a phone lacks.
