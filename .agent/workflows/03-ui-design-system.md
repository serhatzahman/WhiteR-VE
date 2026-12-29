# WhiteR VE — UI Design System (Rust `iced` Desktop, Jetpack Compose Android, Web Interface)

> **Usage:** Shared tokens, layout rules, and behavior of all three clients. The web interface of `whiterd` sets the look, and the native clients follow it. All tokens and the reasons are in `DESIGN.md` at the root, and this file has the rules for daily work. No WebView and no emojis anywhere.

## 1. Brand & Icons

- **Lockup:** rabbit emblem (`assets/brand/whiter-emblem.webp`) and wordmark (`assets/brand/whiter-wordmark.webp`) with the subtitle **`Virtual Environment`** underneath, which is **never wider** than `WhiteR VE`. It stands on the black bar at the top; on a light page outside the bar its metal is darkened.
- **Icons:** Lucide only, in one color. In front of a row, an icon stands in a square of `38px` with a border. An icon without text beside it has a label for screen readers and, with a mouse, a tooltip.
- **Type:** `Figtree` in 400 to 800 for everything, with digits of one width. The files in `apps/desktop/assets/fonts` have those digits in place of the proportional ones, and the Android app is built with the same files. A monospaced font only for what is typed or copied: keys, commands, paths. Text `15px`, details `13.5px`, titles of panels `17px` in 800, the sentence of a page `32px` in 800 (desktop `30px`, phone `26sp`).
- **Shape:** panels with a line of `1px` and a radius of `14px`, dialogs `16px`, squares `10px`, controls `9px`, badges and tags as pills. No shadows, no glow, no panel inside a panel, no colored stripe at the side of a panel.
- **Metal:** the gradient of the accent (three stops at 0 %, 42 %, 100 %, from top to bottom) is on the main button, on the mark of the current page or tab, and on the filled part of a meter, a bar, or a memory block. Nowhere else.

## 2. Tokens

| Role | Dark | Light |
| :--- | :--- | :--- |
| page | `#000000` | `#FFFFFF` |
| card | `#0C0C0D` | `#FFFFFF` |
| tile (squares, badges, the chosen piece) | `#161617` | `#F1F2F4` |
| hover | `#151516` | `#F4F5F6` |
| press | `#222224` | `#E6E8EB` |
| line | `#262627` | `#D7DADF` |
| line between rows | `#1A1A1B` | `#E9EBEE` |
| line of fields and of the normal button | `#3C3C3E` | `#B4B8BF` |
| track of meters | `#1E1E20` | `#E6E8EB` |
| float (menus) and its line | `#131314` `#303032` | `#FFFFFF` `#C4C8CE` |
| text | `#FAFAFA` | `#0A0A0A` |
| second text | `#D0D3D8` | `#33363B` |
| muted | `#9C9FA7` | `#5F636A` |
| text on the metal | `#050505` | `#FFFFFF` |
| metal rest (memory of the host itself) | `#4A4C51` | `#8B9098` |
| ok | `#34D399` | `#047857` |
| warn | `#FBBF24` | `#A14A07` |
| err | `#F87171` | `#B91C1C` |
| bar at the top and the middle of the line below it | `#000000` `#F4F5F7` | the same |

- Neither theme has a tint. Text keeps a contrast of 4.5:1 on every surface, also when muted.
- **Accents (settings), top, middle, bottom, dark / light:** Platinum (`#FFFFFF` `#E6E9ED` `#AEB4BD` / `#3A3D42` `#17181A` `#000000`, default), Silver (`#E3E5E8` `#B9BDC4` `#868B94` / `#70757E` `#565A62` `#3B3E44`), Ice Blue (`#9BDFFD` `#38BDF8` `#1593CF` / `#1279B5` `#0369A1` `#034F7A`), Emerald (`#6FE3BC` `#10B981` `#0B8F63` / `#07855F` `#047857` `#035A41`), Violet (`#D0C2FF` `#A78BFA` `#8468E0` / `#864FEE` `#7C3AED` `#5E24C4`), Amber (`#FBC766` `#F59E0B` `#C97F05` / `#B8590A` `#B45309` `#8C3F06`), Crimson (`#FDA4B4` `#FB7189` `#EE4D6A` / `#DE2148` `#D21B45` `#A91037`).
- The middle stop is the accent as one color: focus, the line of a chart, a chosen icon. Charts draw with the accent, and what they measure is written beside them. Green, amber, and red are only ever a state.

## 3. Rules for Every Page

- A page opens with a **sentence** that says how things are, with one line of facts below it. Below it stand its **figures**: a number, its name, and the chart that explains it. Lists stay lists.
- **One** filled button per page or dialog. Everything else is transparent with a line, and what is seldom needed is in the menu behind the ellipsis.
- A state is a dot **and** a word. The dot of what rests is a hollow ring. Color never says something alone.
- Facts in one line are separated by a comma, never by a dot in the middle of the line. Units and decimals follow the language (`%23`, `5,6 GB` in Turkish; `23%`, `5.6 GB` in English).
- Titles and labels are written like sentences. Nothing is written in capitals.
- The load of a workload is a share of **all** its virtual processors, in lists, meters, and graphs alike. The server counts in percent of one processor (`cpu_pct / vcpus`).
- A page that is empty says why and offers the next step. A problem is told where it happened, with what helps.
- What destroys something asks first. Isolating a guest needs a slider on the phone. Requests of assistants wait on the overview with **Deny** and **Approve**.
- Touch targets have at least `48dp` on the phone. Everything on the desktop and the web can be reached with the keyboard, and the focus is visible.
- Nothing is cut off with long names, many workloads, large text, or a narrow window.

## 4. Desktop & Web

- **Bar at the top** (`64px` on the web, `60px` on the desktop, black in both themes, with a line of platinum below it): lockup, the pages as words, the search of everything, project, running tasks, bell, and the account. The pages are *Overview, Topology, Apps, Backup, Network, Settings*, on the web also *Storage*, on the desktop also *IronRDP* with all consoles. The current page is white with a line of `3px` of metal below it. Without room for everything, the pages get a row of their own below the bar; on a phone, the web interface has them in a bar at the bottom.
- **Overview:** the sentence that says how many workloads run and how many things wait; four figures (processor and memory as trends, storage pools and power as bars); the list of what waits (approvals, hosts that cannot be reached, workloads that failed or were isolated, pools that fill up, updates of applications); the kinds with their counts and the tags; the workloads; every host with a map of its memory.
- **Workload:** a page of its own with state, main action, menu, and tabs (*Summary, Snapshots, Backups, Audit log*).
- **Topology:** on the web a drawing from left to right: the outside, the firewall, the networks, and every host as a frame with its workloads, with the same as a list below it. On the desktop, the networks are lines through the columns of the hosts with the workloads as chips on them, and dropping a workload on another host moves it (the menu does the same without a mouse). Choosing something shows its path and explains it.
- **Settings:** on the web a list of its parts at the left, on the desktop tabs.
- `Ctrl+K` finds workloads and commands.

## 5. Android

- **Bar at the top** (in the colors of the theme, so that the signs of the phone above it can be read): emblem with the project, bell, and **+** as the one button of metal. **Bar at the bottom:** *Overview, Topology, Apps, Backup, Menu*, the current one with a line of the accent above it. The menu leads to the network, hosts, shares, users, assistants, and settings.
- Panels are inset by `16dp` and at most `720dp` wide, in the middle of a tablet or a phone on its side.
- **Overview:** the same sentence, two figures side by side (processor and memory with their trends), the same list of what waits, and one panel per host with a memory map and one row of two lines per workload.
- **Topology:** every network is a panel: its name as a pill, what leads outside, and below it every host with its workloads as chips. What was chosen is explained in a panel at the bottom, and everything that does not belong to it steps back.
- Fingerprint, face, or screen lock before anything that could do harm. Consoles have a row of the keys that a phone lacks.
