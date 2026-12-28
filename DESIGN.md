---
name: WhiteR VE
description: The server console people already know, made carefully, in a pure black and a white theme.
colors:
  accent: "#FFFFFF"
  accent-light: "#0F172A"
  on-accent: "#000000"
  on-accent-light: "#FFFFFF"
  page: "#000000"
  page-light: "#F2F5F9"
  card: "#0A0A0A"
  card-light: "#FFFFFF"
  hover: "#141414"
  hover-light: "#F6F8FB"
  press: "#1F1F1F"
  press-light: "#E8EDF4"
  line: "#1F1F1F"
  line-light: "#DDE4ED"
  line-soft: "#1A1A1A"
  line-soft-light: "#E8EDF4"
  line-field: "#3D3D3D"
  line-field-light: "#B4C0D0"
  track: "#262626"
  track-light: "#DDE4ED"
  button: "#1F1F1F"
  button-light: "#FFFFFF"
  button-hover: "#2B2B2B"
  button-hover-light: "#EEF2F7"
  float: "#141414"
  float-light: "#FFFFFF"
  float-line: "#2E2E2E"
  float-line-light: "#CBD5E1"
  segment: "#383838"
  segment-light: "#FFFFFF"
  text: "#FAFAFA"
  text-light: "#0F172A"
  second-text: "#C9C9C9"
  second-text-light: "#334155"
  muted: "#A1A1A1"
  muted-light: "#526072"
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
  display:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "1.75rem"
    fontWeight: 600
    lineHeight: 1.3
    letterSpacing: "-0.03em"
  display-small:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "1.5rem"
    fontWeight: 600
    lineHeight: 1.3
  headline:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "1.375rem"
    fontWeight: 600
    lineHeight: 1.3
    letterSpacing: "-0.02em"
  dialog-title:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "1.125rem"
    fontWeight: 600
    lineHeight: 1.3
  title:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "1rem"
    fontWeight: 600
    lineHeight: 1.3
    letterSpacing: "-0.01em"
  body:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "0.875rem"
    fontWeight: 400
    lineHeight: 1.45
    fontFeature: "tnum"
  label:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "0.8125rem"
    fontWeight: 400
    lineHeight: 1.45
  small:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "0.75rem"
    fontWeight: 400
  smallest:
    fontFamily: "Geist, system-ui, sans-serif"
    fontSize: "0.6875rem"
    fontWeight: 400
  code:
    fontFamily: "ui-monospace, JetBrains Mono, Cascadia Mono, Consolas, monospace"
    fontSize: "0.93em"
rounded:
  plate: "6px"
  control: "8px"
  menu: "12px"
  card: "14px"
  dialog: "16px"
  pill: "99px"
spacing:
  inside: "8px"
  row: "12px"
  card: "16px"
  section: "28px"
  gutter: "28px"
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
  card:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.card}"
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
    rounded: "{rounded.pill}"
    padding: "2px 10px 2px 8px"
  plate:
    typography: "{typography.label}"
    rounded: "{rounded.plate}"
    padding: "2px 8px"
  meter:
    backgroundColor: "{colors.track}"
    rounded: "{rounded.pill}"
    height: "5px"
---

# Design System: WhiteR VE

One system for three clients: the web interface (`crates/whiter-web/assets/app.css`), the desktop app (`apps/desktop/src/theme.rs`), and the Android app (`apps/android/.../ui/theme/Theme.kt`). A token without an ending belongs to the dark theme, one that ends in `-light` to the light theme.

## Overview

**Creative North Star: "The Familiar Console"**

People look at this interface for a few seconds, several times a day. So the frame is the one that they already know from other consoles: pages at the left, figures at the top, a table below. Nothing about it has to be learned, and nothing asks for attention but the state of the servers. The quality is in the execution: exact alignment, calm surfaces, and numbers that do not move.

The page is pure black or a cool white. Cards lie on it with one thin border. Color has a job wherever it appears: the accent marks what can be done and where one is, a measurement keeps its color in every chart, and a network keeps its color wherever it is named.

**Key Characteristics:**

- Flat cards with one border and generous corners, never one inside another
- One filled button per page
- Tables and rows with hairlines instead of boxes
- Colors that name a measurement, a network, or a problem, and nothing else
- The same names, places, and shapes in all three clients

## Colors

A neutral page without any blue in the dark theme, a cool white in the light one, and a few colors that each mean one thing.

### Primary

- **Accent** (`accent`, chosen by the user): the filled button, the line under the current tab, the icon of the current page, shares in a meter, focus, and the count at the bell. Platinum (`#FFFFFF` / `#0F172A`) is the default. The others are Silver (`#C0C0C0` / `#52525B`), Ice Blue (`#38BDF8` / `#0369A1`), Emerald (`#10B981` / `#047857`), Violet (`#A78BFA` / `#7C3AED`), Amber (`#F59E0B` / `#B45309`), and Crimson (`#F43F5E` / `#E11D48`). Text on it is black in the dark theme and white in the light one.

### Neutral

- **Page, Card, Hover, Press:** the four steps of a surface, from the ground to what is chosen.
- **Line** for borders of cards, **Line soft** between rows, **Line field** around what can be typed into.
- **Text, Second text, Muted:** what is read first, what explains it, and what is only looked up. Also Muted has a contrast of 4.5:1 on every surface.

### Meaning

- **OK, Warn, Err:** only for a state. A load above 85 % turns to Warn.
- **Of CPU, Of memory, Of disk:** what a chart measures, on every page and in every client.
- **Net 0 to Net 4:** the networks, in the order in which the server lists them. Those after the fifth are neutral.

### Named Rules

**The Job Rule.** A color without a meaning is removed. Decoration is never a reason.

**The Two Signs Rule.** Color never says something alone. A dot has a word, and a line on the map has a name.

## Typography

**Body Font:** Geist, embedded in all three clients. **Code:** the monospaced font of the system.

One family in three weights (400, 500, 600). Figures are tabular, so that a number that changes does not move its neighbors.

### Hierarchy

- **Display** (600, 28px, 1.3): the figures at the top of the overview, on the phone 24px.
- **Headline** (600, 22px, 1.3): the name of the page, once.
- **Title** (600, 16px, 1.3): the name of a card or section.
- **Body** (400, 14px, 1.45): everything else. Buttons, tabs, and names use 500.
- **Label** (400, 13px, 1.45): details, states, heads of tables.
- **Small** (12px) for numbers in the tree and below the icons of the bar on the phone, **Smallest** (11px) there on a screen below 352px. The titles of dialogs have 18px.
- **Code** (0.93em): only what is typed or copied as it is, such as keys, commands, and paths. Addresses are ordinary text.

### Named Rules

**The Sentence Rule.** Titles, labels, and buttons are written like sentences. There are no capitals throughout and no small headings above headings.

## Layout

At the left is a rail of 240px with the lockup, the project, the pages, and the tree of hosts and workloads. The page beside it has a gutter of 28px and is at most 1440px wide, tables and the map 1920px. The title of a page is at the left, its search, main action, and bell are at the right, all on one line.

Below 62em, the rail becomes a bar at the top and one at the bottom, and the columns of a table become rows with two lines. The phone app has the same two bars, cards inset by 16dp, and content of at most 720dp.

Controls are 36px high with a mouse and at least 44px (48dp on Android) with a finger.

## Elevation & Depth

There are no shadows. Depth comes from the surface: page, card, float. What floats above a page (menus, messages, the dock of the map) has the surface `float` and the stronger border `float-line`. Behind a dialog, the page is shaded.

## Shapes

The corners follow the size of the thing: plates 6px, controls 8px, menus 12px, cards 14px, dialogs 16px, pills round. Borders are 1px. Inside a card, rows touch its edges and are separated by hairlines.

## Components

### Buttons

Calm surfaces, and one that is not. **Main** is filled with the accent and exists once per page or dialog. The normal button has the surface `button` and no border in the dark theme, a white surface and a border in the light one. **Ghost** is for icons and what is seldom needed, **Danger** is a tint of 14 % of Err with text in Err. Under the pointer, the surface gets one step lighter (darker in the light theme). Disabled buttons have an opacity of 45 %.

### States

A pill with a tint of 9 % of the text, a dot of 7px, and a word. Only a warning and an error color the word as well.

### Plates

The name of a network: its color as text on a tint of 14 % of it.

### Cards and Tables

A card has a title and content, and no card is inside. A table is flat: heads in Label and Muted, rows of 49px with hairlines, numbers at the right, and the whole row leads to the workload. Icons in lists have no tile behind them. Only applications have one, because it stands for their logo.

### Meters and Charts

A meter is a round bar of 5px. A chart has a line of 2px in the color of its measurement over an area with 14 % of it. Values are written beside it.

### Inputs

Card surface with the border `line-field`. Focus is an outline of 2px in the accent, an error a border in Err with a sentence below the field that says what helps.

### Navigation

The current page has the surface `press` and its icon in the accent. Tabs have a line of 2px below them. A choice between a few things is a sunken container with a raised piece in it.

### Topology

A map in three columns from outside to inside: network cards and tunnels, networks, hosts with their workloads. It has no card around it. Lines run at right angles with round corners, in the color of their network. Choosing something shows its path, lets the rest step back to 32 %, and explains it in a dock at the bottom. On the phone the columns are groups below each other.

### Approvals

A request that waits is the first thing on the overview: what is wanted, by whom, and **Deny** before **Approve**.

## Do's and Don'ts

### Do:

- **Do** give a page one filled button and put what is seldom needed in the menu behind the ellipsis.
- **Do** show true proportions, or no picture at all.
- **Do** say on an empty page why it is empty, and offer the next step.
- **Do** darken the metal of the logo in the light theme, and keep `Virtual Environment` no wider than `WhiteR VE`.
- **Do** try every page in Turkish, with long names, and in a narrow window.

### Don't:

- **Don't** use shadows, gradients, glass, or glow.
- **Don't** put a card into a card or an icon into a tile.
- **Don't** add blue to the dark theme (`#000000`, `#0A0A0A`, `#141414`).
- **Don't** use emojis or icons from another set than Lucide.
- **Don't** let a control move when a neighbor changes its text.
