---
name: WhiteR VE
description: An instrument panel for a few servers, in a pure black and a pure white theme. It says first what waits for an answer.
colors:
  accent: "#FFFFFF"
  accent-light: "#0A0A0A"
  on-accent: "#000000"
  on-accent-light: "#FFFFFF"
  page: "#000000"
  page-light: "#FFFFFF"
  card: "#0A0A0A"
  card-light: "#FFFFFF"
  hover: "#141414"
  hover-light: "#F5F5F5"
  press: "#232323"
  press-light: "#E8E8E8"
  line: "#242424"
  line-light: "#E0E0E0"
  line-soft: "#181818"
  line-soft-light: "#EDEDED"
  line-field: "#3D3D3D"
  line-field-light: "#B5B5B5"
  track: "#1C1C1C"
  track-light: "#EBEBEB"
  button: "#1F1F1F"
  button-light: "#FFFFFF"
  button-hover: "#2B2B2B"
  button-hover-light: "#F2F2F2"
  button-line-light: "#D0D0D0"
  float: "#141414"
  float-light: "#FFFFFF"
  float-line: "#2E2E2E"
  float-line-light: "#C8C8C8"
  text: "#FAFAFA"
  text-light: "#0A0A0A"
  second-text: "#C9C9C9"
  second-text-light: "#3A3A3A"
  muted: "#A1A1A1"
  muted-light: "#636363"
  metal: "#E6E6E6"
  metal-light: "#171717"
  on-metal: "#000000"
  on-metal-light: "#FFFFFF"
  metal-rest: "#5C5C5C"
  metal-rest-light: "#8C8C8C"
  on-metal-rest: "#FFFFFF"
  ok: "#10B981"
  ok-light: "#047857"
  warn: "#F59E0B"
  warn-light: "#A14A07"
  err: "#F87171"
  err-light: "#B91C1C"
  of-cpu: "#38BDF8"
  of-cpu-light: "#0284C7"
  of-memory: "#A78BFA"
  of-memory-light: "#7C3AED"
  of-disk: "#2DD4BF"
  of-disk-light: "#0F766E"
  net-0: "#38BDF8"
  net-0-light: "#0369A1"
  net-1: "#A78BFA"
  net-1-light: "#6D28D9"
  net-2: "#F472B6"
  net-2-light: "#BE185D"
  net-3: "#FACC15"
  net-3-light: "#854D0E"
  net-4: "#2DD4BF"
  net-4-light: "#0F766E"
typography:
  verdict:
    fontFamily: "Barlow, system-ui, sans-serif"
    fontSize: "1.625rem"
    fontWeight: 600
    lineHeight: 1.2
  title:
    fontFamily: "Barlow, system-ui, sans-serif"
    fontSize: "1.0625rem"
    fontWeight: 600
    lineHeight: 1.3
  dialog-title:
    fontFamily: "Barlow, system-ui, sans-serif"
    fontSize: "1.125rem"
    fontWeight: 600
    lineHeight: 1.3
  body:
    fontFamily: "Barlow, system-ui, sans-serif"
    fontSize: "0.875rem"
    fontWeight: 400
    lineHeight: 1.45
    fontFeature: "tnum"
  label:
    fontFamily: "Barlow, system-ui, sans-serif"
    fontSize: "0.8125rem"
    fontWeight: 400
    lineHeight: 1.45
  narrow:
    fontFamily: "Barlow Semi Condensed, Barlow, system-ui, sans-serif"
    fontSize: "0.8125rem"
    fontWeight: 500
  narrow-strong:
    fontFamily: "Barlow Semi Condensed, Barlow, system-ui, sans-serif"
    fontSize: "0.8125rem"
    fontWeight: 600
  code:
    fontFamily: "ui-monospace, JetBrains Mono, Cascadia Mono, Consolas, monospace"
    fontSize: "0.93em"
rounded:
  plate: "4px"
  control: "6px"
  menu: "8px"
  panel: "10px"
  dialog: "12px"
spacing:
  inside: "8px"
  row: "12px"
  panel: "16px"
  section: "28px"
  gutter: "32px"
components:
  button:
    backgroundColor: "{colors.button}"
    textColor: "{colors.text}"
    rounded: "{rounded.control}"
    padding: "4px 14px"
    height: "36px"
  button-hover:
    backgroundColor: "{colors.button-hover}"
  button-main:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.on-accent}"
    rounded: "{rounded.control}"
    padding: "4px 14px"
    height: "36px"
  field:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.control}"
    padding: "5px 12px"
    height: "36px"
  panel:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.panel}"
  menu:
    backgroundColor: "{colors.float}"
    textColor: "{colors.text}"
    rounded: "{rounded.menu}"
    padding: "5px"
  dialog:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.dialog}"
    padding: "20px"
  state:
    textColor: "{colors.second-text}"
    typography: "{typography.label}"
  tag:
    typography: "{typography.narrow}"
    rounded: "{rounded.plate}"
    padding: "1px 7px"
  plate:
    typography: "{typography.narrow-strong}"
    rounded: "{rounded.plate}"
    padding: "0 10px"
    height: "36px"
  memory-block:
    backgroundColor: "{colors.metal}"
    textColor: "{colors.on-metal}"
    typography: "{typography.narrow-strong}"
    height: "34px"
  meter:
    backgroundColor: "{colors.track}"
    height: "4px"
---

# Design System: WhiteR VE

One system for three clients: the web interface (`crates/whiter-web/assets/app.css`), the desktop app (`apps/desktop/src/theme.rs`), and the Android app (`apps/android/.../ui/theme/Theme.kt`). A token without an ending belongs to the dark theme, one that ends in `-light` to the light theme. This document replaces the earlier look ("The Familiar Console") completely.

## Overview

**Creative North Star: "The Instrument Panel"**

Whoever runs a few servers opens this interface for a few seconds, several times a day, with one question: does something need me? So the overview answers in a sentence before it shows anything else, lists what waits with the place where it is dealt with, and then shows every host as one panel with a map of its memory and a table of what runs on it. The frame stays out of the way: a bar at the top, a narrow rail of pages at the left.

The page is pure black or pure white, without any tint. Panels have one thin line. The type is Barlow, a face made from road and machine signs, with its narrower cut wherever words must fit: heads of tables, tags, the rail, and the blocks of the memory map. Color has a job wherever it appears.

**Key Characteristics:**

- A sentence in place of a page title on the overview, with the facts in a line below it
- What waits for a person comes before every figure
- One panel per host: its state, its figures, a memory map, and its workloads
- The topology as lanes: one row per network, one column per host
- Flat surfaces, one line, small corners, no shadows
- The same names, places, and shapes in all three clients

## Colors

A neutral ground without blue in either theme, and a few colors that each mean one thing.

### Primary

- **Accent** (`accent`, chosen by the user): the filled button, the bar beside the current page, its icon, the line under the current tab, focus, and the count at the bell. Platinum (`#FFFFFF` / `#0A0A0A`) is the default. The others are Silver (`#C0C0C0` / `#52525B`), Ice Blue (`#38BDF8` / `#0369A1`), Emerald (`#10B981` / `#047857`), Violet (`#A78BFA` / `#7C3AED`), Amber (`#F59E0B` / `#B45309`), and Crimson (`#F43F5E` / `#E11D48`). Text on it is black in the dark theme and white in the light one.

### Neutral

- **Page, Card, Hover, Press:** the steps of a surface, from the ground to what is chosen. In the light theme the page and the card are both white, and the line alone makes a panel.
- **Line** for borders of panels, **Line soft** between rows, **Line field** around what can be typed into.
- **Text, Second text, Muted:** what is read first, what explains it, and what is only looked up. Also Muted has a contrast of 4.5:1 on every surface.
- **Metal** and **Metal rest:** the blocks of the memory map. Metal is what the workloads hold, Metal rest what the host needs itself, and Track what is free.

### Meaning

- **OK, Warn, Err:** only for a state. A load above 85 % turns to Warn.
- **Of CPU, Of memory, Of disk:** what a chart measures, on every page and in every client.
- **Net 0 to Net 4:** the networks, in the order in which the server lists them. Those after the fifth are neutral.

### Named Rules

**The Job Rule.** A color without a meaning is removed. Decoration is never a reason.

**The Two Signs Rule.** Color never says something alone. A state is a dot and a word, and the dot of something that rests is a hollow ring. A line on the map has a name.

## Typography

**Font:** Barlow in 400, 500, and 600, and Barlow Semi Condensed in 500 and 600, embedded in all three clients (SIL Open Font License). **Code:** the monospaced font of the system, JetBrains Mono in the native clients.

The digits of the embedded files all have one width, so that a number that changes does not move its neighbors.

### Hierarchy

- **Verdict** (600, 26px, 1.2): the sentence at the top of the overview, and the name of every other page. On the phone 24px.
- **Title** (600, 17px, 1.3): the name of a panel or a section, and the name of a host.
- **Body** (400, 14px, 1.45): everything else. Buttons, tabs, and names use 500. On the phone 15sp.
- **Label** (400, 13px, 1.45): details and the words of a state.
- **Narrow** (Semi Condensed 500, 13px): heads of tables, tags, the names in the rail and in the bar at the bottom of the phone, and the words in a memory block. The name in a block and on a plate uses 600.
- The titles of dialogs have 18px.
- **Code** (0.93em): only what is typed or copied as it is, such as keys, commands, and paths. Addresses are ordinary text.

### Named Rules

**The Sentence Rule.** Titles, labels, and buttons are written like sentences. There are no capitals throughout and no small headings above headings.

**The Comma Rule.** Facts in one line are separated by a comma and a space, never by a dot in the middle of the line.

## Layout

A bar of 56px at the top holds the lockup, the project, the search of everything, the running tasks, the bell, the button for something new, and the account. A rail of 84px at the left holds the pages, each as an icon above its name. The current page has a bar of 3px in the accent at its edge, its icon in the accent, and its name in the color of text. The page beside it has a gutter of 32px.

The head of a page has its name at the left with one line of facts below it, and its search and main action at the right. On the overview a column of 300px at the right holds the cluster with its two trends and the storage pools. It moves below the workloads when the window is narrow.

Below 62em the web interface has the bar at the top and a bar at the bottom in place of the rail, and the columns of a table become rows with two lines. The phone app has the same two bars (*Overview, Topology, Apps, Backup, Menu*), panels inset by 16dp, and content of at most 720dp.

Controls are 36px high with a mouse and at least 44px (48dp on Android) with a finger. Rows of a table are 44px high.

## Elevation & Depth

There are no shadows. Depth comes from the surface: page, card, float. What floats above a page (menus, messages, the dock of the map) has the surface `float` and the stronger border `float-line`. Behind a dialog, the page is shaded.

## Shapes

Small corners, as on an instrument: plates and tags 4px, controls 6px, menus 8px, panels 10px, dialogs 12px. Only a dot is round. Borders are 1px. Inside a panel, rows touch its edges and are separated by hairlines. No panel has a colored stripe at one side.

## Components

### Buttons

Calm surfaces, and one that is not. **Main** is filled with the accent and exists once per page or dialog. The normal button has the surface `button` and no border in the dark theme, a white surface and a border in the light one. **Ghost** is for icons and what is seldom needed, **Danger** is a tint of Err with text in Err. Under the pointer, the surface gets one step lighter (darker in the light theme). Disabled buttons have an opacity of 45 %.

### States

A dot of 8px and a word, without a surface behind them. The dot is filled while something goes on and a hollow ring when it rests (stopped, a template, a host that sleeps). Only a warning and an error color the word as well.

### Tags and Plates

A tag is a word in the narrow font with a line around it. A plate is the name of a network on the map: its color as text on a tint of it.

### Waiting List

The first thing on the overview after the sentence, between two lines and without a panel: requests for an approval (with **Deny** before **Approve**), hosts that cannot be reached, workloads that failed or were isolated, storage pools that are lost or fill up within 14 days, and applications with an update. Every entry has an icon, a sentence, one line that says what helps, and the way to the place where it is dealt with. If nothing waits, the list is not there and the sentence says so.

### Host Panels

One panel per host. Its head has the name, the state, the power if it is measured, the load of the processors, the memory, and a menu. Below it is the **memory map**: one block for each workload that holds memory, the largest first, then what the host needs itself, then what is free, all in true proportion. A block that is wide enough names its workload and the amount. Below the map is the table of the workloads of this host: name, state, number, kind, tags, processor, memory, address, and the actions. A panel can be folded.

On the phone the same panel has the memory of the host at the right of its head and one row per workload with two lines.

### Meters and Charts

A meter is a flat bar of 4px. A trend has a line of 2px in the color of its measurement over an area with 14 % of it, and the value is written beside it.

### Inputs

Card surface with the border `line-field`. Focus is an outline of 2px in the accent, an error a border in Err with a sentence below the field that says what helps.

### Navigation

Tabs have a line of 2px below them. A choice between a few things is a row of pieces in one frame, the chosen one on the surface `press`. On the overview each kind of workload says how many there are of it.

### Topology

Lanes in place of a drawn graph. The first column holds what leads outside (network cards, tunnels, VPNs), the second the networks, and every host has a column of its own with its name, state, and load at the top. Every network is one row with a line in its color that runs through all columns. Where a host has workloads in that network, a short line drops from it, and the workloads hang on it as chips. Networks that are broken and the ways of a VPN have a dashed line. Workloads that use the address of their host and those without a network have rows of their own, and so has the management of the cluster itself.

Choosing something shows its path, lets the rest step back, and explains it in a dock at the bottom. On the desktop, dropping a workload on another host moves it, and the menu does the same without a mouse. On the phone and in a narrow window of the web interface, every lane is a panel, with the hosts below each other.

## Do's and Don'ts

### Do:

- **Do** say on the overview what goes on, in a sentence, before any number.
- **Do** give a page one filled button and put what is seldom needed in the menu behind the ellipsis.
- **Do** show true proportions, or no picture at all.
- **Do** say on an empty page why it is empty, and offer the next step.
- **Do** darken the metal of the logo in the light theme, and keep `Virtual Environment` no wider than `WhiteR VE`.
- **Do** try every page in Turkish, with long names, and in a narrow window.

### Don't:

- **Don't** use shadows, gradients, glass, or glow.
- **Don't** put a panel into a panel, an icon into a tile, or a colored stripe at the side of a panel.
- **Don't** tint the ground: the dark theme is `#000000`, `#0A0A0A`, `#141414`, and the light one is white.
- **Don't** join facts with a dot in the middle of the line, and do not write in capitals.
- **Don't** put a state into a pill.
- **Don't** use emojis or icons from another set than Lucide.
- **Don't** let a control move when a neighbor changes its text.
