# WhiteR VE — UI Design System (Rust `iced` Desktop, Jetpack Compose Android, Web Interface)

> **Usage:** Shared tokens, layout rules, and behavior of all three clients. The web interface of `whiterd` sets the look, and the native clients follow it. All tokens and the reasons are in `DESIGN.md` at the root, and this file has the rules for daily work. No WebView and no emojis anywhere.

## 1. Brand & Icons

- **Lockup:** rabbit emblem (`assets/brand/whiter-emblem.webp`) and wordmark (`assets/brand/whiter-wordmark.webp`) with the subtitle **`Virtual Environment`** underneath, which is **never wider** than `WhiteR VE`.
- **Icons:** Lucide only, in one color. An icon needs a reason: titles of sections have none. An icon without text beside it has a label for screen readers and, with a mouse, a tooltip.
- **Type:** `Barlow` in 400, 500, and 600 for everything, also for numbers (digits of one width) and addresses. `Barlow Semi Condensed` in 500 and 600 where words must fit: heads of tables, tags, the rail, the bar at the bottom of the phone, and the blocks of a memory map. A monospaced font only for what is typed or copied: keys, commands, paths. Text `14px`, details `13px`, titles of panels `17px`, title of the page `26px`.
- **Shape:** panels with a line of `1px` and a radius of `10px`, dialogs `12px`, menus `8px`, controls `6px`, plates and tags `4px`. No shadows, no gradients, no glow, no panel inside a panel, no colored stripe at the side of a panel.

## 2. Tokens

| Role | Dark | Light |
| :--- | :--- | :--- |
| page | `#000000` | `#FFFFFF` |
| card | `#0A0A0A` | `#FFFFFF` |
| hover | `#141414` | `#F5F5F5` |
| press (chosen) | `#232323` | `#E8E8E8` |
| line | `#242424` | `#E0E0E0` |
| line between rows | `#181818` | `#EDEDED` |
| line of fields | `#3D3D3D` | `#B5B5B5` |
| track of meters | `#1C1C1C` | `#EBEBEB` |
| button, under the pointer, its line | `#1F1F1F` `#2B2B2B` none | `#FFFFFF` `#F2F2F2` `#D0D0D0` |
| float (menus) and its line | `#141414` `#2E2E2E` | `#FFFFFF` `#C8C8C8` |
| text | `#FAFAFA` | `#0A0A0A` |
| second text | `#C9C9C9` | `#3A3A3A` |
| muted | `#A1A1A1` | `#636363` |
| metal (memory of workloads) and text on it | `#E6E6E6` `#000000` | `#171717` `#FFFFFF` |
| metal rest (memory of the host itself) | `#5C5C5C` | `#8C8C8C` |
| ok | `#10B981` | `#047857` |
| warn | `#F59E0B` | `#A14A07` |
| err | `#F87171` | `#B91C1C` |
| CPU, memory, disk in charts | `#38BDF8` `#A78BFA` `#2DD4BF` | `#0284C7` `#7C3AED` `#0F766E` |
| networks | `#38BDF8` `#A78BFA` `#F472B6` `#FACC15` `#2DD4BF` | `#0369A1` `#6D28D9` `#BE185D` `#854D0E` `#0F766E` |

- Neither theme has a tint. Text keeps a contrast of 4.5:1 on every surface, also when muted.
- **Accents (settings), dark / light:** Platinum (`#FFFFFF` / `#0A0A0A`, default), Silver (`#C0C0C0` / `#52525B`), Ice Blue (`#38BDF8` / `#0369A1`), Emerald (`#10B981` / `#047857`), Violet (`#A78BFA` / `#7C3AED`), Amber (`#F59E0B` / `#B45309`), Crimson (`#F43F5E` / `#E11D48`).
- The accent marks actions, the current place, and focus. Measurements and networks keep their own colors, also next to it.

## 3. Rules for Every Page

- **One** filled button per page or dialog. Everything else has a calm surface, and what is seldom needed is in the menu behind the ellipsis.
- A state is a dot **and** a word, without a pill around them. The dot of what rests is a hollow ring. Color never says something alone.
- Facts in one line are separated by a comma, never by a dot in the middle of the line. Units and decimals follow the language (`%23`, `5,6 GB` in Turkish; `23%`, `5.6 GB` in English).
- Titles and labels are written like sentences. Nothing is written in capitals.
- The load of a workload is a share of **all** its virtual processors, in lists, meters, and graphs alike. The server counts in percent of one processor (`cpu_pct / vcpus`).
- A page that is empty says why and offers the next step. A problem is told where it happened, with what helps.
- What destroys something asks first. Isolating a guest needs a slider on the phone. Requests of assistants wait at the top of the overview with **Deny** and **Approve**.
- Touch targets have at least `48dp` on the phone. Everything on the desktop and the web can be reached with the keyboard, and the focus is visible.
- Nothing is cut off with long names, many workloads, large text, or a narrow window.

## 4. Desktop & Web

- **Bar at the top** (`56px`): lockup, project, the search of everything, running tasks, bell, the button for something new, and the account.
- **Rail** (`84px`): the pages as an icon above its name (*Overview, Topology, Applications, Backup, Network, Settings*, on the web also *Storage*, on the desktop also *IronRDP* with all consoles). The current page has a bar of `3px` in the accent. On a narrow window, the web interface has a bar at the bottom instead.
- **Overview:** a sentence that says how many workloads run and how many things wait; the list of what waits (approvals, hosts that cannot be reached, workloads that failed or were isolated, pools that fill up, updates of applications); the kinds with their counts and the tags; one panel per host with its state, its figures, a map of its memory, and the table of its workloads; at the right the cluster with two trends and the storage pools.
- **Workload:** a page of its own with state, main action, menu, and tabs (*Summary, Snapshots, Backups, Audit log*).
- **Topology:** lanes. One row per network with a line in its color, one column per host, and before them what leads outside and the name of the network. Workloads hang as chips where the line of their network crosses the column of their host. Choosing something shows its path and explains it in a dock at the bottom. Dropping a workload on another host moves it, and the menu does the same without a mouse.
- `Ctrl+K` finds workloads and commands.

## 5. Android

- **Bar at the top:** lockup or emblem with the project, bell, and **+**. **Bar at the bottom:** *Overview, Topology, Apps, Backup, Menu*. The menu leads to the network, hosts, shares, users, assistants, and settings.
- Panels are inset by `16dp` and at most `720dp` wide, in the middle of a tablet or a phone on its side.
- **Overview:** the same sentence, the same list of what waits, and one panel per host with a memory map and one row of two lines per workload.
- **Topology:** every lane is a panel: the plate of the network, what leads outside, and below it every host with its workloads as chips on a line in the color of the network. What was chosen is explained in a panel at the bottom, and everything that does not belong to it steps back.
- Fingerprint, face, or screen lock before anything that could do harm. Consoles have a row of the keys that a phone lacks.
