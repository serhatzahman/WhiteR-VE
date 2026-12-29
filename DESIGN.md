---
name: WhiteR VE
description: Black, platinum, silver, and white. A black bar holds the pages, every page opens with a sentence, and charts support the lists.
colors:
  accent: "#E6E9ED"
  accent-light: "#17181A"
  accent-top: "#FFFFFF"
  accent-top-light: "#3A3D42"
  accent-bottom: "#AEB4BD"
  accent-bottom-light: "#000000"
  on-accent: "#050505"
  on-accent-light: "#FFFFFF"
  page: "#000000"
  page-light: "#FFFFFF"
  card: "#0C0C0D"
  card-light: "#FFFFFF"
  tile: "#161617"
  tile-light: "#F1F2F4"
  hover: "#151516"
  hover-light: "#F4F5F6"
  press: "#222224"
  press-light: "#E6E8EB"
  line: "#262627"
  line-light: "#D7DADF"
  line-soft: "#1A1A1B"
  line-soft-light: "#E9EBEE"
  line-field: "#3C3C3E"
  line-field-light: "#B4B8BF"
  track: "#1E1E20"
  track-light: "#E6E8EB"
  float: "#131314"
  float-light: "#FFFFFF"
  float-line: "#303032"
  float-line-light: "#C4C8CE"
  text: "#FAFAFA"
  text-light: "#0A0A0A"
  second-text: "#D0D3D8"
  second-text-light: "#33363B"
  muted: "#9C9FA7"
  muted-light: "#5F636A"
  metal-rest: "#4A4C51"
  metal-rest-light: "#8B9098"
  ok: "#34D399"
  ok-light: "#047857"
  warn: "#FBBF24"
  warn-light: "#A14A07"
  err: "#F87171"
  err-light: "#B91C1C"
  bar: "#000000"
  bar-edge: "#F4F5F7"
typography:
  verdict:
    fontFamily: "Figtree, system-ui, sans-serif"
    fontSize: "2rem"
    fontWeight: 800
    lineHeight: 1.15
    letterSpacing: "-0.015em"
  title:
    fontFamily: "Figtree, system-ui, sans-serif"
    fontSize: "1.0625rem"
    fontWeight: 800
    lineHeight: 1.3
  figure:
    fontFamily: "Figtree, system-ui, sans-serif"
    fontSize: "1.3125rem"
    fontWeight: 800
  body:
    fontFamily: "Figtree, system-ui, sans-serif"
    fontSize: "0.9375rem"
    fontWeight: 400
    lineHeight: 1.45
    fontFeature: "tnum"
  name:
    fontFamily: "Figtree, system-ui, sans-serif"
    fontSize: "0.9375rem"
    fontWeight: 700
  label:
    fontFamily: "Figtree, system-ui, sans-serif"
    fontSize: "0.84375rem"
    fontWeight: 400
    lineHeight: 1.45
  code:
    fontFamily: "ui-monospace, JetBrains Mono, Cascadia Mono, Consolas, monospace"
    fontSize: "0.93em"
rounded:
  control: "9px"
  square: "10px"
  panel: "14px"
  dialog: "16px"
  pill: "99px"
spacing:
  inside: "8px"
  row: "12px"
  panel: "18px"
  section: "28px"
  gutter: "32px"
components:
  button:
    backgroundColor: "transparent"
    textColor: "{colors.text}"
    rounded: "{rounded.control}"
    padding: "10px 16px"
    height: "40px"
  button-hover:
    backgroundColor: "{colors.hover}"
  button-main:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.on-accent}"
    rounded: "{rounded.control}"
    padding: "10px 16px"
    height: "40px"
  field:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.control}"
    padding: "10px 13px"
    height: "40px"
  panel:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.panel}"
  square:
    backgroundColor: "{colors.tile}"
    textColor: "{colors.second-text}"
    rounded: "{rounded.square}"
    size: "38px"
  menu:
    backgroundColor: "{colors.float}"
    textColor: "{colors.text}"
    rounded: "{rounded.square}"
    padding: "5px"
  dialog:
    backgroundColor: "{colors.card}"
    textColor: "{colors.text}"
    rounded: "{rounded.dialog}"
    padding: "22px"
  badge:
    backgroundColor: "{colors.tile}"
    textColor: "{colors.second-text}"
    typography: "{typography.label}"
    rounded: "{rounded.pill}"
    padding: "0 10px"
  memory-block:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.on-accent}"
    height: "34px"
  meter:
    backgroundColor: "{colors.track}"
    height: "7px"
---

# Design System: WhiteR VE

One system for three clients: the web interface (`crates/whiter-web/assets/app.css`), the desktop app (`apps/desktop/src/theme.rs`), and the Android app (`apps/android/.../ui/theme/Theme.kt`). A token without an ending belongs to the dark theme, one that ends in `-light` to the light theme. This document replaces the earlier look ("The Instrument Panel") completely.

## Overview

**Creative North Star: "Black and Platinum"**

The logo of WhiteR VE is a rabbit of brushed metal on black. The interface is made of the same two things: a black ground, and the metal of the logo wherever something can be done, wherever one is, and wherever something is in use. Everything else is quiet.

Whoever runs a few servers opens this interface with one question: does something need me? So every page answers in a sentence before it shows anything else: "7 workloads are running", "2 applications are installed, 1 update is waiting", "Last night every backup was made". Below the sentence, a row of figures shows the same in numbers, each with the small chart that explains it. Then come the lists, which stay lists: charts support them and never replace them.

**Key Characteristics:**

- A black bar at the top with the pages as words, in both themes
- A sentence in place of a page title, with one line of facts below it
- Figures below the sentence: a number, its name, and a chart
- Lists for everything that can be acted on, with what waits for a person first
- Metal in three places only: the main button, the mark of where one is, and the filled part of a bar or chart
- The same names, places, and shapes in all three clients

## Colors

A neutral ground, the metal of the accent, and three colors of a state.

### Ground

- **Page, Card, Tile, Hover, Press:** the steps of a surface. The dark page is pure black and a card is one step above it. In the light theme the page and the card are both white, and the line alone makes a panel. Tile is the ground of small things on a card: a square with an icon, a badge, the chosen piece of a choice.
- **Line** for borders of panels, **Line soft** between rows, **Line field** around what can be typed into and around the normal button.
- **Text, Second text, Muted:** what is read first, what explains it, and what is only looked up. Also Muted has a contrast of at least 4.5:1 on every surface.
- **Bar:** the bar at the top is black in the light theme too, because the logo was drawn for a black ground. Below it runs a line of 1px that goes from dark through platinum (`#F4F5F7` in its middle) to dark.

### Accent

The user chooses one of seven. Each is a metal with three stops from top to bottom (0 %, 42 %, 100 %), darker on a light page so that thin lines can still be seen:

| Accent | Dark theme | Light theme |
| --- | --- | --- |
| Platinum (default) | `#FFFFFF`, `#E6E9ED`, `#AEB4BD` | `#3A3D42`, `#17181A`, `#000000` |
| Silver | `#E3E5E8`, `#B9BDC4`, `#868B94` | `#70757E`, `#565A62`, `#3B3E44` |
| Ice Blue | `#9BDFFD`, `#38BDF8`, `#1593CF` | `#1279B5`, `#0369A1`, `#034F7A` |
| Emerald | `#6FE3BC`, `#10B981`, `#0B8F63` | `#07855F`, `#047857`, `#035A41` |
| Violet | `#D0C2FF`, `#A78BFA`, `#8468E0` | `#864FEE`, `#7C3AED`, `#5E24C4` |
| Amber | `#FBC766`, `#F59E0B`, `#C97F05` | `#B8590A`, `#B45309`, `#8C3F06` |
| Crimson | `#FDA4B4`, `#FB7189`, `#EE4D6A` | `#DE2148`, `#D21B45`, `#A91037` |

The middle stop is the accent as one color (focus, the line of a chart, a chosen icon). Text on the metal is `#050505` in the dark theme and white in the light one. With another accent than Platinum, the whole interface takes that color in the same places.

### Meaning

- **OK, Warn, Err:** only for a state, and always with words. A load above 85 % turns a bar to Warn.
- Charts draw with the accent. A second series in the same chart is Second text, and a limit is a dashed line. There is no color per measurement any more: what a chart measures is written beside it.

### Named Rules

**The Metal Rule.** The gradient of the accent appears on the main button, on the mark of the current page or tab, and on the filled part of a meter, a bar, or a memory block. Nowhere else, and never as decoration.

**The Two Signs Rule.** Color never says something alone. A state is a dot and a word, and the dot of something that rests is a hollow ring.

## Typography

**Font:** Figtree in 400, 500, 600, 700, and 800, embedded in all three clients (SIL Open Font License). **Code:** the monospaced font of the system on the web, JetBrains Mono in the native clients.

Digits have one width everywhere, so that a number that changes does not move its neighbors. The web asks the font for them; the files of the native clients have these digits in place of the proportional ones.

### Hierarchy

- **Verdict** (800, 32px, 1.15): the sentence at the top of a page. On the desktop 30px, on the phone 26sp.
- **Title** (800, 17px, 1.3): the name of a panel or a section, and the name of a host.
- **Figure** (800, 21px): the number of a figure at the top of a page.
- **Body** (400, 15px, 1.45): everything else. Names in a list use 700, buttons and tabs 600.
- **Label** (400, 13.5px): details, the name of a figure, and what explains a row.
- **Code** (0.93em): only what is typed or copied as it is, such as keys, commands, and paths. Addresses are ordinary text.

### Named Rules

**The Sentence Rule.** Titles, labels, and buttons are written like sentences. There are no capitals throughout and no small headings above headings.

**The Comma Rule.** Facts in one line are separated by a comma and a space, never by a dot in the middle of the line.

## Layout

A black bar of 64px (60px on the desktop) holds the lockup, the pages as words (*Overview, Topology, Apps, Storage, Backup, Network, Settings*), the search of everything, the project, the running tasks, the bell, and the account. The current page is white with a line of 3px of metal below it. When the window is too narrow for everything in one bar, the pages get a row of their own below it.

The page is one column with a gutter of 32px (28px on the desktop). It opens with the sentence and one line of facts, with the main action at the right. Then comes the row of figures: up to four cards of equal width, each with a name, a number, a note, and a chart at its bottom. Then the lists, each in a panel with its title.

On a phone (the web below 62em, and the Android app) the pages are in a bar at the bottom (*Overview, Topology, Apps, Backup, Menu*), where a thumb reaches them, and the columns of a table become rows with two lines. The figures stand below each other on the web, and the phone app shows two small ones side by side. The bar at the top of the phone app follows the theme, so that the clock and the signs of the phone above it can be read.

Controls are 40px high with a mouse and at least 44px (48dp on Android) with a finger.

## Elevation & Depth

There are no shadows. Depth comes from the surface: page, card, tile. What floats above a page (menus, messages, the details on the map) has the surface `float` and the stronger border `float-line`. Behind a dialog, the page is shaded. The dark page has a faint lighter band at its top, which fades into black within the first screen.

## Shapes

Soft corners: controls 9px, squares 10px, panels 14px, dialogs 16px. Badges, tags, and the names of networks are pills. Borders are 1px. Inside a panel, rows are separated by hairlines. No panel has a colored stripe at one side.

A **square** of 38px with a border stands in front of every row that needs to say what kind of thing it is: the icon of a workload, an application, a storage pool, an entry of the waiting list. A warning or an error colors the icon in it.

## Components

### Buttons

**Main** is filled with the metal of the accent, its label in 700, and exists once per page or dialog. Under the pointer the metal gets lighter, when pressed darker. The normal button is transparent with the border `line-field`. **Ghost** is for icons and what is seldom needed, **Danger** has text and a border in Err. Disabled buttons have an opacity of 45 %.

### States and Badges

A state is a dot of 8px and a word. The dot is filled while something goes on and a hollow ring when it rests (stopped, a template, a host that sleeps). A badge is a pill on the surface Tile with a border: a count, a kind, a tag.

### Figures

A card with the name of a measure at the top left, a note at the top right, the number below in the heavy weight, and a chart at the bottom: a trend for what changes over time (processor, memory), bars for what is compared (storage pools, power per host, the largest workloads), columns for counts per day (backups). A number that is too high turns to Warn, with the bar it belongs to.

### Waiting List

On the overview, right after the figures, in a panel of its own: hosts that cannot be reached, workloads that failed or were isolated, storage pools that are lost or fill up within 14 days, and applications with an update. Every entry has a square with an icon, a sentence, one line that says what helps, and the way to the place where it is dealt with. If nothing waits, the list is not there and the sentence says so. A request for an approval comes before everything: on the web it stands above every page, in the native clients it is the first entry of the list, always with **Deny** before **Approve**.

### Workloads and Hosts

Workloads are a table: name, state, kind, tags, processor with a small trend, memory, address, and the actions. Every host has a head with its name, state, and load, and a **memory map**: one block of metal for each workload that holds memory, the largest first, then what the host needs itself (Metal rest), then what is free (Track), all in true proportion. A block that is wide enough names its workload.

### Meters and Charts

A meter is a bar of 7px with round ends, filled with the metal from left to right. A trend has a line of 2px in the accent over an area with a tenth of it, a dot at its end, and the value written beside it. Charts on the web have a scale and tell the value under the pointer.

### Inputs

Card surface with the border `line-field`. Focus is an outline of 2px in the accent, an error a border in Err with a sentence below the field that says what helps. A switch that is on has a track of metal.

### Navigation

Tabs have a line of 3px of metal below the open one. A choice between a few things is a row of pieces, the chosen one on the surface Tile with a border. In the settings of the web interface, the parts are a list at the left of the page.

### Topology

On the web, a drawing from left to right: what is outside (the internet, tunnels, VPNs), the firewall, the networks, and every host as a frame with its workloads in it. Lines join what talks to each other, every network shows how much goes through it, and every workload has its state and its load. Choosing something shows its path, lets the rest step back, and explains it beside the drawing. Below it, the same is there as a list.

The desktop app draws the networks as lines that run through the columns of the hosts, with the workloads as chips on them, and can move a workload by dropping it on another host. On the phone, every network is a panel with the hosts below each other.

## Do's and Don'ts

### Do:

- **Do** open every page with a sentence that says what goes on.
- **Do** put a chart beside a number when it explains the number, and keep the list below it.
- **Do** give a page one filled button and put what is seldom needed in the menu behind the ellipsis.
- **Do** show true proportions, or no picture at all.
- **Do** say on an empty page why it is empty, and offer the next step.
- **Do** keep the bar at the top black, darken the metal of the logo on a light page, and keep `Virtual Environment` no wider than `WhiteR VE`.
- **Do** try every page in Turkish, with long names, in the light theme, and in a narrow window.

### Don't:

- **Don't** use shadows, glass, or glow, and no gradient other than the metal of the accent and the line under the bar.
- **Don't** use the metal for decoration: it is the main action, the place one is at, or an amount.
- **Don't** give a measurement a color of its own, and never let a color say something without words.
- **Don't** put a panel into a panel or a colored stripe at the side of a panel.
- **Don't** join facts with a dot in the middle of the line, and do not write in capitals.
- **Don't** use emojis or icons from another set than Lucide.
- **Don't** let a control move when a neighbor changes its text.
