# WhiteR VE — UI Design System (Rust `iced` Desktop, Jetpack Compose Android, Web Interface)

> **Usage:** Shared tokens, layout rules, and behavior of all three clients. The web interface of `whiterd` sets the look, and the native clients follow it. All tokens and the reasons are in `DESIGN.md` at the root, and this file has the rules for daily work. No WebView and no emojis anywhere.

## 1. Brand & Icons

- **Lockup:** rabbit emblem (`assets/brand/whiter-emblem.webp`) and wordmark (`assets/brand/whiter-wordmark.webp`) with the subtitle **`Virtual Environment`** underneath, which is **never wider** than `WhiteR VE`.
- **Icons:** Lucide only, in one color. An icon needs a reason: titles of sections have none. An icon without text beside it has a label for screen readers and, with a mouse, a tooltip.
- **Type:** `Geist` in 400, 500, and 600 for everything, also for numbers (tabular figures) and addresses. A monospaced font only for what is typed or copied: keys, commands, paths. Text `14px`, details `13px`, titles of cards `16px`, title of the page `22px`.
- **Shape:** cards with a line of `1px` and a radius of `14px`, dialogs `16px`, menus `12px`, controls `8px`, plates `6px`, states round. No shadows, no gradients, no glow, no card inside a card.

## 2. Tokens

| Role | Dark | Light |
| :--- | :--- | :--- |
| page | `#000000` | `#F2F5F9` |
| card | `#0A0A0A` | `#FFFFFF` |
| hover | `#141414` | `#F6F8FB` |
| press (chosen) | `#1F1F1F` | `#E8EDF4` |
| line | `#1F1F1F` | `#DDE4ED` |
| line between rows | `#1A1A1A` | `#E8EDF4` |
| line of fields | `#3D3D3D` | `#B4C0D0` |
| track of meters | `#262626` | `#DDE4ED` |
| button | `#1F1F1F` | `#FFFFFF` |
| float (menus) and its line | `#141414` `#2E2E2E` | `#FFFFFF` `#CBD5E1` |
| text | `#FAFAFA` | `#0F172A` |
| second text | `#C9C9C9` | `#334155` |
| muted | `#A1A1A1` | `#526072` |
| ok | `#10B981` | `#047857` |
| warn | `#F59E0B` | `#A14A07` |
| err | `#F87171` | `#B91C1C` |
| CPU, memory, disk in charts | `#38BDF8` `#A78BFA` `#2DD4BF` | `#0284C7` `#7C3AED` `#0F766E` |
| networks | `#38BDF8` `#A78BFA` `#F472B6` `#FACC15` `#2DD4BF` | `#0369A1` `#6D28D9` `#BE185D` `#854D0E` `#0F766E` |

- The dark theme has no blue tint. Text keeps a contrast of 4.5:1 on every surface, also when muted.
- **Accents (settings), dark / light:** Platinum (`#FFFFFF` / `#0F172A`, default), Silver (`#C0C0C0` / `#52525B`), Ice Blue (`#38BDF8` / `#0369A1`), Emerald (`#10B981` / `#047857`), Violet (`#A78BFA` / `#7C3AED`), Amber (`#F59E0B` / `#B45309`), Crimson (`#F43F5E` / `#E11D48`).
- The accent marks actions, the current place, focus, and shares. Measurements and networks keep their own colors, also next to it.

## 3. Rules for Every Page

- **One** filled button per page or dialog. Everything else has a calm surface, and what is seldom needed is in the menu behind the ellipsis.
- A state is a dot **and** a word. Color never says something alone. Badges are neutral.
- Facts in one line are separated by ` · `. Units and decimals follow the language (`%23`, `5,6 GB` in Turkish; `23%`, `5.6 GB` in English).
- The load of a workload is a share of **all** its virtual processors, in lists, meters, and graphs alike. The server counts in percent of one processor (`cpu_pct / vcpus`).
- A page that is empty says why and offers the next step. A problem is told where it happened, with what helps.
- What destroys something asks first. Isolating a guest needs a slider on the phone. Requests of assistants wait in a card with **Deny** and **Approve**.
- Touch targets have at least `48dp` on the phone. Everything on the desktop and the web can be reached with the keyboard, and the focus is visible.
- Nothing is cut off with long names, many workloads, large text, or a narrow window.

## 4. Desktop & Web

- **Sidebar** (`240px`): lockup, project, the pages (*Overview, Topology, Applications, Backup, Network, Settings*, on the web also *Storage*, on the desktop also *IronRDP* with all consoles), the workloads (desktop), running tasks, and the account. On a narrow window, the web interface has a bar at the top and one at the bottom instead.
- **Overview:** requests that wait, four figures (workloads, CPU, memory, storage), hosts with their memory divided among the workloads, a table of the workloads with search and filters, and measurements.
- **Workload:** a page of its own with state, main action, menu, and tabs (*Summary, Snapshots, Backups, Audit log*).
- **Topology:** a map in three columns from outside to inside: tunnels and network cards, networks, hosts with their workloads. Lines run at right angles with round corners and have the color of their network. Choosing something shows its path and explains it in a dock at the bottom. Dropping a workload on another host moves it, and the menu does the same without a mouse.
- `Ctrl+K` finds workloads and commands.

## 5. Android

- **Bar at the top:** emblem, project, bell, and **+**. **Bar at the bottom:** *Overview, Apps, Backup, Network, Menu*. The menu leads to the topology, hosts, assistants, and settings.
- Cards are inset by `16dp` and at most `720dp` wide, in the middle of a tablet or a phone on its side.
- **Topology:** the same map as a list from outside to inside. What was chosen is explained in a panel at the bottom, and everything that does not belong to it steps back.
- Fingerprint, face, or screen lock before anything that could do harm. Consoles have a row of the keys that a phone lacks.
