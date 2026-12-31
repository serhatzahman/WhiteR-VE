//! What needs someone, then every host with what runs on it, and what the cluster has used
//! lately.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use iced::widget::{button, column, container, mouse_area, responsive, row, space, text};
use iced::{Alignment, Border, Color, Font, Length, Padding, mouse};
use whiter_client::{ApiRequest, Method, NodeOverview};
use whiter_core::{ClusterNode, StoragePoolStatus, Workload, WorkloadKind, WorkloadStatus};

use super::workload::{
    addresses, cpu_share, first_console, is_down, is_template, is_up, kind_icon, kind_name, start,
    status, used_memory, view_menu,
};
use crate::app::{self, App, Menu, Page, Place};
use crate::data::Topic;
use crate::dialogs::Dialog;
use crate::form::{choice, pick, tick};
use crate::icons::Icon;
use crate::shell::{approval, create, menu_item, more};
use crate::theme::{self, faded};
use crate::ui::{BAR, GAP, INSET, Kind, LINE, RADIUS, Tone, Ui, View, joined, share};
use crate::work::{Call, Operation};
use crate::{chart, past, say};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    State,
    Number,
    Kind,
    Cpu,
    Memory,
    Address,
}

impl Column {
    /// Where only the highest values are interesting.
    fn is_from_the_top(self) -> bool {
        matches!(self, Self::Cpu | Self::Memory)
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Filter(Option<WorkloadKind>),
    Search(String),
    /// Only those with this tag, or all of them if it is empty.
    Tag(String),
    Clear,
    Sort(Column),
    /// Hides the workloads of a host, or shows them again.
    Fold(String),
    /// Whether several can be selected.
    Choosing(bool),
    /// Selects one, or not any more.
    Pick(u32),
    /// Exactly these.
    Choose(Vec<u32>),
}

#[derive(Default)]
pub struct Overview {
    filter: Option<WorkloadKind>,
    search: String,
    tag: String,
    /// What is selected, while several can be.
    chosen: Option<BTreeSet<u32>>,
    /// With the highest or the last ones first. Without it the numbers decide.
    order: Option<(Column, bool)>,
    folded: BTreeSet<String>,
}

impl Overview {
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Filter(filter) => self.filter = filter,
            Message::Search(search) => self.search = search,
            Message::Tag(tag) => self.tag = tag,
            Message::Clear => {
                self.filter = None;
                self.search.clear();
                self.tag.clear();
            }
            Message::Sort(column) => {
                let is_down = match self.order {
                    Some((known, is_down)) if known == column => !is_down,
                    _ => column.is_from_the_top(),
                };
                self.order = Some((column, is_down));
            }
            Message::Fold(host) => {
                if !self.folded.remove(&host) {
                    self.folded.insert(host);
                }
            }
            Message::Choosing(is_on) => self.chosen = is_on.then(BTreeSet::new),
            Message::Pick(vmid) => {
                if let Some(chosen) = &mut self.chosen
                    && !chosen.remove(&vmid)
                {
                    chosen.insert(vmid);
                }
            }
            Message::Choose(vmids) => self.chosen = Some(vmids.into_iter().collect()),
        }
    }

    pub fn is_folded(&self, host: &str) -> bool {
        self.folded.contains(host)
    }

    fn shows(&self, app: &App, workload: &Workload) -> bool {
        let search = self.search.trim().to_lowercase();
        let has = |text: &str| text.to_lowercase().contains(&search);
        let is_kind = self.filter.is_none_or(|kind| kind == workload.kind);
        let is_found = has(&workload.name)
            || has(&workload.node)
            || has(&workload.vmid.to_string())
            || workload.labels.tags.iter().any(|tag| has(tag))
            || addresses(app, workload).iter().any(|address| has(address));
        let has_tag = self.tag.is_empty() || workload.labels.tags.contains(&self.tag);
        is_kind && is_found && has_tag
    }

    fn sort(&self, app: &App, workloads: &mut [&Workload]) {
        workloads.sort_by_key(|known| known.vmid);
        let Some((column, is_down)) = self.order else {
            return;
        };
        let ui = app.ui();
        let text = |known: &Workload| match column {
            Column::Name => known.name.to_lowercase(),
            Column::State => status(ui, known).1,
            Column::Kind => kind_name(known.kind).to_owned(),
            _ => addresses(app, known).into_iter().next().unwrap_or_default(),
        };
        let compare = |one: &Workload, other: &Workload| match column {
            Column::Cpu => {
                let load = |known| cpu_share(app, known).unwrap_or(-1.0);
                load(one).total_cmp(&load(other))
            }
            Column::Memory => used_memory(app, one).cmp(&used_memory(app, other)),
            Column::Number => one.vmid.cmp(&other.vmid),
            _ => text(one).cmp(&text(other)),
        };
        // Those that are equal stay in the order of their numbers.
        workloads.sort_by(|one, other| match compare(one, other) {
            order if is_down => order.reverse(),
            Ordering::Equal => Ordering::Equal,
            order => order,
        });
    }
}

pub fn view(app: &App) -> View<'_> {
    responsive(move |size| view_page(app, size.width)).into()
}

/// From here on all figures are beside each other.
const IN_ONE_LINE: f32 = 940.0;
const FIGURE: f32 = 178.0;

fn view_page(app: &App, width: f32) -> View<'_> {
    let ui = app.ui();
    let width = width - BAR;
    let waiting = view_waiting(app);
    let head = view_head(app, waiting.len());
    let mut main = column![view_figures(app, width)].spacing(GAP + 8.0);
    if !waiting.is_empty() {
        let title = ui.title(say!(ui, "waiting-title"));
        let list = ui.card(ui.list(waiting));
        let list = list.padding(Padding::from([4.0, INSET]));
        main = main.push(column![title, list].spacing(12));
    }
    let main = main
        .push(column![view_tools(app), view_workloads(app, width)].spacing(GAP))
        .push(past::view_hosts(app));
    column![head, ui.page(main)].spacing(18).into()
}

/// Figures of the same width and height beside each other.
fn beside<'a>(figures: Vec<View<'a>>) -> View<'a> {
    let figures = figures.into_iter();
    let figures = figures.map(|figure| container(figure).width(Length::FillPortion(1)).into());
    row(figures).spacing(GAP).height(FIGURE).into()
}

/// The whole cluster in a few numbers, each with what shows it.
fn view_figures(app: &App, width: f32) -> View<'_> {
    let mut figures = vec![view_processor(app), view_memory_used(app), view_pools(app)];
    figures.extend(view_power(app));
    if width >= IN_ONE_LINE || figures.len() < 3 {
        return beside(figures);
    }
    let mut lines: Vec<View<'_>> = Vec::new();
    let mut figures = figures.into_iter();
    while let Some(first) = figures.next() {
        let pair: Vec<View<'_>> = std::iter::once(first).chain(figures.next()).collect();
        lines.push(beside(pair));
    }
    column(lines).spacing(GAP).into()
}

/// The page says how things are before it shows them.
fn view_head(app: &App, waiting: usize) -> View<'_> {
    let ui = app.ui();
    let all = app.data.workloads.all().iter();
    let own: Vec<_> = all
        .filter(|known| app.shows(&known.project_id) && !is_template(known))
        .collect();
    let running = own.iter();
    let running = running.filter(|known| known.status == WorkloadStatus::Running);
    let running = running.count();
    let verdict = if waiting == 0 {
        say!(ui, "verdict-calm", running = running)
    } else {
        say!(ui, "verdict-waiting", running = running, waiting = waiting)
    };
    let cluster = app.data.cluster.value.as_ref();
    let name = cluster.map_or_else(String::new, |cluster| {
        say!(ui, "cluster-named", name = cluster.name)
    });
    let hosts = cluster.map_or(0, |cluster| cluster.nodes.len());
    let hosts = if hosts > 0 {
        say!(ui, "hosts-count", count = hosts)
    } else {
        String::new()
    };
    let workloads = say!(ui, "workloads-count", count = own.len());
    let about = ui.body(joined([&name, &hosts, &workloads]));
    let words = column![ui.heading(verdict), about.color(ui.tokens.muted)];
    let search = |new| app::Message::Overview(Message::Search(new));
    let mut head = row![
        words.spacing(1).width(Length::Fill),
        ui.search(&app.overview.search, search),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if app.can_operate() {
        let open = app::Message::Menu(Menu::Create(Place::Page));
        let new = ui.primary(Icon::Plus, say!(ui, "new-workload"), open);
        head = head.push(create(app, Place::Page, new));
    }
    head.padding(Padding::ZERO.right(BAR)).into()
}

// What waits for someone

/// Requests to answer, and what becomes a problem if nobody acts. The most urgent come first.
fn view_waiting(app: &App) -> Vec<View<'_>> {
    let ui = app.ui();
    let go = |name: String, page: Page| {
        let go = Some(app::Message::Go(page));
        ui.button(None, name, Kind::Secondary, go)
    };
    let approvals = app.data.open_approvals();
    let mut found: Vec<View<'_>> = approvals.map(|ticket| approval(app, ticket)).collect();
    let cluster = app.data.cluster.value.as_ref();
    let nodes = cluster.map_or(&[][..], |cluster| cluster.nodes.as_slice());
    for node in nodes.iter().filter(|node| !node.online && !node.standby) {
        let title = say!(ui, "wait-host", host = node.node.name);
        let about = say!(ui, "wait-host-about");
        let map = go(say!(ui, "tab-topology"), Page::Topology);
        found.push(ui.entry(Icon::Server, Tone::Err, title, about, vec![map]));
    }
    let all = app.data.workloads.all().iter();
    for one in all.filter(|one| app.shows(&one.project_id) && !is_template(one)) {
        let (title, about) = match one.status {
            WorkloadStatus::Error => (
                say!(ui, "wait-workload-error", name = one.name),
                say!(ui, "wait-workload-error-about"),
            ),
            WorkloadStatus::Isolated => (
                say!(ui, "wait-workload-isolated", name = one.name),
                say!(ui, "wait-workload-isolated-about"),
            ),
            _ => continue,
        };
        let open = Some(app::Message::Select(one.vmid));
        let open = ui.button(None, say!(ui, "details"), Kind::Secondary, open);
        let icon = Icon::TriangleAlert;
        found.push(ui.entry(icon, Tone::Err, title, about, vec![open]));
    }
    for pool in app.data.pools.all() {
        let icon = Icon::HardDrive;
        if !pool.online {
            let title = say!(ui, "wait-pool-lost", name = pool.name);
            let about = say!(ui, "wait-pool-lost-about");
            found.push(ui.entry(icon, Tone::Err, title, about, Vec::new()));
            continue;
        }
        let days = pool.forecast.and_then(|forecast| forecast.full_in_days);
        let Some(days) = days.filter(|days| *days <= SOON) else {
            continue;
        };
        let title = if days == 0 {
            say!(ui, "wait-pool-today", name = pool.name)
        } else {
            say!(ui, "wait-pool-filling", name = pool.name, days = days)
        };
        let used = pool.total_bytes.saturating_sub(pool.available_bytes);
        let amount = format!("{} / {}", ui.bytes(used), ui.bytes(pool.total_bytes));
        let about = say!(ui, "wait-pool-used", amount = amount);
        found.push(ui.entry(icon, Tone::Warn, title, about, Vec::new()));
    }
    let updates = app.data.app_updates.all().iter();
    for known in updates.filter(|known| !known.images.is_empty()) {
        let one = app.data.workload(known.vmid);
        let Some(one) = one.filter(|one| app.shows(&one.project_id)) else {
            continue;
        };
        let title = say!(ui, "notice-app-update", name = one.name);
        let about = say!(ui, "wait-update-about");
        let apps = go(say!(ui, "tab-apps"), Page::Apps);
        let icon = Icon::CircleArrowUp;
        found.push(ui.entry(icon, Tone::Accent, title, about, vec![apps]));
    }
    found
}

// Which workloads are shown

/// More tags than these are chosen from a list.
const MAX_TAG_PICKS: usize = 6;

fn view_tools(app: &App) -> View<'_> {
    let ui = app.ui();
    let state = &app.overview;
    let send = |message| app::Message::Overview(message);
    let all = app.data.workloads.all().iter();
    let own: Vec<&Workload> = all.filter(|one| app.shows(&one.project_id)).collect();
    let count = |kind: Option<WorkloadKind>| {
        let of_kind = own
            .iter()
            .filter(|one| kind.is_none_or(|kind| one.kind == kind));
        of_kind.count()
    };
    let kinds = [
        (say!(ui, "filter-all"), None),
        ("KVM".to_owned(), Some(WorkloadKind::KvmVm)),
        ("LXC".to_owned(), Some(WorkloadKind::LxcCt)),
        ("OCI".to_owned(), Some(WorkloadKind::OciCompose)),
    ]
    .map(|(name, kind)| {
        let name = format!("{name}  {}", count(kind));
        (name, kind == state.filter, send(Message::Filter(kind)))
    });
    let mut tools = row![ui.title(say!(ui, "workloads")), ui.pills(kinds.into())]
        .spacing(14)
        .align_y(Alignment::Center);
    let known = app.data.tags();
    if known.len() > MAX_TAG_PICKS {
        let mut tags = vec![choice("", say!(ui, "tags-all"))];
        tags.extend(known.into_iter().map(|tag| choice(tag.clone(), tag)));
        let current = tags.iter().find(|one| one.value == state.tag).cloned();
        let known = tags.clone();
        let list = pick(ui, &tags, current, move |at| {
            let tag = known.get(at).map(|one| one.value.clone());
            app::Message::Overview(Message::Tag(tag.unwrap_or_default()))
        });
        tools = tools.push(container(list).width(150));
    } else if !known.is_empty() {
        let mut tags = row![ui.icon(Icon::Tag, 15.0, ui.tokens.muted)]
            .spacing(6)
            .align_y(Alignment::Center);
        for tag in known {
            tags = tags.push(view_tag_pick(ui, tag, &state.tag));
        }
        tools = tools.push(tags);
    }
    tools = tools.push(space::horizontal());
    if app.can_operate() {
        let is_choosing = state.chosen.is_some();
        let (icon, label) = if is_choosing {
            (Icon::X, say!(ui, "close"))
        } else {
            (Icon::ListChecks, say!(ui, "select-many"))
        };
        let choose = send(Message::Choosing(!is_choosing));
        tools = tools.push(ui.secondary(icon, label, choose));
    }
    tools.into()
}

/// A tag that shows only what has it. Pressed again, it shows everything.
fn view_tag_pick<'a>(ui: Ui<'a>, tag: String, current: &str) -> View<'a> {
    let tokens = ui.tokens;
    let is_active = tag == current;
    let color = if is_active {
        tokens.text
    } else {
        tokens.secondary
    };
    let name = text(shortened(&tag)).size(12.5).font(theme::NARROW);
    let name = name.color(color).line_height(LINE);
    let next = if is_active { String::new() } else { tag };
    button(name.wrapping(text::Wrapping::None))
        .padding(Padding::from([4, 9]))
        .style(move |_, status| {
            let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let (fill, line) = match (is_active, is_hot) {
                (true, _) => (tokens.pressed, tokens.muted),
                (false, true) => (tokens.elevated, tokens.border),
                (false, false) => (Color::TRANSPARENT, tokens.border),
            };
            button::Style {
                background: Some(fill.into()),
                border: Border::default().rounded(4).width(1).color(line),
                ..button::Style::default()
            }
        })
        .on_press(app::Message::Overview(Message::Tag(next)))
        .into()
}

// Hosts

/// Every host with what runs on it. A host without anything that is looked for is left out.
fn view_workloads(app: &App, room: f32) -> View<'_> {
    let ui = app.ui();
    let state = &app.overview;
    let send = |message| app::Message::Overview(message);
    let all = app.data.workloads.all().iter();
    let mut shown: Vec<&Workload> = all
        .filter(|known| app.shows(&known.project_id) && state.shows(app, known))
        .collect();
    state.sort(app, &mut shown);
    let is_filtered = state.filter.is_some() || !state.search.is_empty() || !state.tag.is_empty();
    let mut parts = column![].spacing(GAP);
    if let Some(error) = &app.data.workloads.error {
        parts = parts.push(ui.notice(Icon::TriangleAlert, Tone::Err, error.clone()));
    }
    if let Some(chosen) = &state.chosen {
        parts = parts.push(ui.card(view_choice(app, chosen, &shown)).padding(1));
    }
    let cluster = app.data.cluster.value.as_ref();
    let nodes = cluster.map_or(&[][..], |cluster| cluster.nodes.as_slice());
    let mut names: Vec<&str> = nodes.iter().map(|node| node.node.name.as_str()).collect();
    // Before the cluster has answered, the workloads tell where they are.
    for one in &shown {
        if !names.contains(&one.node.as_str()) {
            names.push(&one.node);
        }
    }
    let mut hosts = 0;
    for name in names {
        let here = shown.iter().copied().filter(|one| one.node == name);
        let here: Vec<&Workload> = here.collect();
        if here.is_empty() && is_filtered {
            continue;
        }
        hosts += 1;
        let node = nodes.iter().find(|node| node.node.name == name);
        parts = parts.push(view_host(app, name, node, here, room));
    }
    if hosts > 0 {
        return parts.into();
    }
    let is_known = app.data.workloads.value.is_some();
    let nothing: View<'_> = match (is_known, is_filtered) {
        (false, _) => ui.empty(Icon::Loader, say!(ui, "loading")),
        (true, false) => ui.empty(Icon::Server, say!(ui, "workloads-empty")),
        (true, true) => {
            let clear = say!(ui, "clear-filter");
            let clear = ui.secondary(Icon::X, clear, send(Message::Clear));
            let clear = container(clear).center_x(Length::Fill);
            let hint = ui.empty(Icon::Search, say!(ui, "nothing-found"));
            column![hint, clear.padding(Padding::ZERO.bottom(36))].into()
        }
    };
    parts.push(ui.card(nothing).padding(1)).into()
}

/// A number with its name in the head of a host.
fn view_fact<'a>(ui: Ui<'a>, name: String, value: String, is_high: bool) -> View<'a> {
    let color = if is_high {
        ui.tokens.warn
    } else {
        ui.tokens.text
    };
    let value = ui.name(value).color(color);
    row![ui.small(name), value.wrapping(text::Wrapping::None)]
        .spacing(7)
        .align_y(Alignment::Center)
        .into()
}

fn view_host<'a>(
    app: &'a App,
    name: &'a str,
    node: Option<&'a NodeOverview>,
    here: Vec<&'a Workload>,
    room: f32,
) -> View<'a> {
    let ui = app.ui();
    let tokens = ui.tokens;
    // The latest numbers arrive faster than the overview.
    let live = app.data.nodes().iter().find(|live| live.name == name);
    let live = live.or(node.map(|node| &node.node));
    let live = live.filter(|_| node.is_none_or(|node| node.online));
    let is_folded = app.overview.is_folded(name);
    let (icon, hint) = if is_folded {
        (Icon::ChevronRight, say!(ui, "unfold"))
    } else {
        (Icon::ChevronDown, say!(ui, "fold"))
    };
    let fold = app::Message::Overview(Message::Fold(name.to_owned()));
    let fold = ui.icon_button(icon, hint, Some(fold));
    let mut head = row![
        row![fold, ui.title(name)]
            .spacing(4)
            .align_y(Alignment::Center)
    ]
    .spacing(14)
    .align_y(Alignment::Center);
    if let Some(node) = node {
        let (tone, state) = condition(ui, node);
        head = head.push(ui.state(tone, state));
        let power = power(app, node);
        if !power.is_empty() {
            head = head.push(ui.small(power).wrapping(text::Wrapping::None));
        }
    }
    head = head.push(space::horizontal());
    if let Some(live) = live {
        let cpu = ui.percent(live.cpu_usage_pct);
        let is_high = tokens.is_high(live.cpu_usage_pct / 100.0);
        head = head.push(view_fact(ui, say!(ui, "processor"), cpu, is_high));
        let (used, whole) = (live.memory_used_mib, live.memory_total_mib);
        let is_high = tokens.is_high(share(used as f64, whole as f64));
        let memory = of_mebibytes(ui, used, whole);
        head = head.push(view_fact(ui, say!(ui, "memory"), memory, is_high));
        if live.smart_health_pct < 80 {
            let health = ui.percent(f32::from(live.smart_health_pct));
            head = head.push(view_fact(ui, say!(ui, "disk-health"), health, true));
        }
    }
    if let Some(node) = node.filter(|_| app.is_admin()) {
        head = head.push(view_host_menu(app, node));
    }
    let head = container(head).padding(Padding::from([8.0, 11.0]).left(7));
    let mut panel = column![head];
    if let Some(live) = live {
        let map = view_memory(app, live, room - 2.0 * INSET);
        let sides = Padding::from([0.0, INSET - 1.0]).top(2).bottom(INSET - 2.0);
        panel = panel.push(container(map).padding(sides));
    }
    if is_folded {
        return ui.card(panel).padding(1).into();
    }
    if here.is_empty() {
        let nothing = container(ui.small(say!(ui, "host-empty")));
        let nothing = nothing.padding(Padding::from([14.0, INSET - 1.0]));
        return ui
            .card(panel.push(ui.line()).push(nothing))
            .padding(1)
            .into();
    }
    let fit = Fit::new(app, room);
    panel = panel.push(view_columns(app, fit));
    let last = here.len().saturating_sub(1);
    for (index, known) in here.into_iter().enumerate() {
        if index > 0 {
            panel = panel.push(ui.line_of(tokens.hairline));
        }
        panel = panel.push(view_line(app, known, fit, index == last));
    }
    ui.card(panel).padding(1).into()
}

/// `5,6 / 8,0 GB`: the unit is said once if both have the same.
fn of_mebibytes(ui: Ui<'_>, used: u64, whole: u64) -> String {
    let (used, whole) = (ui.mebibytes(used), ui.mebibytes(whole));
    let unit = |amount: &str| amount.rsplit(' ').next().map(str::to_owned);
    match used.rsplit_once(' ') {
        Some((number, _)) if unit(&used) == unit(&whole) => format!("{number} / {whole}"),
        _ => format!("{used} / {whole}"),
    }
}

// The memory of a host as a map

const BLOCK: f32 = 30.0;
/// Between the edge of a block and its words.
const BLOCK_INSET: f32 = 8.0;
const BLOCK_SIZE: f32 = 12.5;

/// One part of the memory, as wide as its share. Words that do not fit are left out.
fn view_block<'a>(
    ui: Ui<'a>,
    words: &[(String, Font, Color)],
    fill: Color,
    amount: u64,
    whole: u64,
    room: f32,
) -> View<'a> {
    let width = room * amount as f32 / whole.max(1) as f32 - 2.0 * BLOCK_INSET;
    let mut line = row![].spacing(6).align_y(Alignment::Center);
    let mut taken = 0.0;
    for (content, font, color) in words {
        taken += crate::ui::width_of(content, BLOCK_SIZE, *font) + 6.0;
        if taken - 6.0 > width {
            break;
        }
        let word = text(content.clone()).size(BLOCK_SIZE).font(*font);
        line = line.push(word.color(*color).wrapping(text::Wrapping::None));
    }
    let part = (amount as f64 / whole.max(1) as f64 * 1000.0).round();
    let part = part.clamp(1.0, 1000.0) as u16;
    let _ = ui;
    container(line)
        .width(Length::FillPortion(part))
        .height(BLOCK)
        .padding(Padding::from([0.0, BLOCK_INSET]))
        .align_y(Alignment::Center)
        .clip(true)
        .style(move |_| container::Style {
            background: Some(fill.into()),
            border: Border::default().rounded(3),
            ..container::Style::default()
        })
        .into()
}

/// Who has the memory of a host: every workload that runs, the rest that is in use, and what
/// is free. The largest come first.
fn view_memory<'a>(app: &'a App, host: &ClusterNode, room: f32) -> View<'a> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let whole = host.memory_total_mib.max(1);
    let all = app.data.workloads.all().iter();
    let here = all.filter(|one| one.node == host.name && app.shows(&one.project_id));
    let mut blocks: Vec<(&Workload, u64)> = here
        .filter_map(|one| Some((one, used_memory(app, one)?)))
        .filter(|(_, used)| *used > 0)
        .collect();
    blocks.sort_by(|one, other| other.1.cmp(&one.1).then(one.0.vmid.cmp(&other.0.vmid)));
    let named: u64 = blocks.iter().map(|(_, used)| used).sum();
    let used = host.memory_used_mib.max(named).min(whole);
    let rest = used.saturating_sub(named);
    let free = whole.saturating_sub(used);
    let mut parts: Vec<View<'a>> = Vec::new();
    for (one, used) in blocks {
        let amount = ui.mebibytes(used);
        let hint = joined([&one.name, &amount]);
        let words = [
            (one.name.clone(), theme::NARROW_STRONG, tokens.on_metal),
            (amount, theme::NARROW, faded(tokens.on_metal, 0.64)),
        ];
        let block = view_block(ui, &words, tokens.metal, used, whole, room);
        let open = app::Message::Select(one.vmid);
        let block = mouse_area(block)
            .on_press(open)
            .interaction(mouse::Interaction::Pointer);
        parts.push(ui.with_hint(block, hint));
    }
    if rest > 0 {
        let name = if app.project.is_some() {
            say!(ui, "memory-others")
        } else {
            say!(ui, "memory-system")
        };
        let amount = ui.mebibytes(rest);
        let hint = joined([&name, &amount]);
        let words = [(name, theme::NARROW, tokens.on_metal_rest)];
        let block = view_block(ui, &words, tokens.metal_rest, rest, whole, room);
        parts.push(ui.with_hint(block, hint));
    }
    if free > 0 {
        let words = say!(ui, "memory-free", size = ui.mebibytes(free));
        let words = [(words, theme::NARROW, tokens.muted)];
        parts.push(view_block(ui, &words, tokens.track, free, whole, room));
    }
    row(parts).spacing(2).into()
}

// Tables

/// A share as a bar with words beside it.
fn view_gauge<'a>(ui: Ui<'a>, share: f32, words: String, room: f32) -> View<'a> {
    let words = ui.body(words).color(ui.tokens.load_words(share));
    row![
        ui.bar(share, Length::Fill),
        words.width(room).wrapping(text::Wrapping::None),
    ]
    .spacing(11)
    .align_y(Alignment::Center)
    .into()
}

fn in_line<'a>(cells: Vec<(Length, View<'a>)>, height: f32) -> View<'a> {
    let cells = cells.into_iter().map(|(width, cell)| {
        let cell = container(cell).width(width).clip(true);
        cell.into()
    });
    row(cells)
        .spacing(BETWEEN)
        .height(height)
        .align_y(Alignment::Center)
        .padding(Padding::from([0.0, INSET - 1.0]))
        .into()
}

/// The names of the columns between two lines.
fn view_names<'a>(ui: Ui<'a>, cells: Vec<(Length, View<'a>)>) -> View<'a> {
    column![ui.line(), in_line(cells, 36.0), ui.line()].into()
}

pub fn condition(ui: Ui<'_>, node: &NodeOverview) -> (Tone, String) {
    match (node.online, node.standby, node.node.maintenance_mode) {
        (_, true, _) => (Tone::Neutral, say!(ui, "node-standby")),
        (false, ..) => (Tone::Err, say!(ui, "node-offline")),
        (true, _, true) => (Tone::Warn, say!(ui, "node-maintenance")),
        _ if node.witness => (Tone::Ok, say!(ui, "node-witness")),
        _ => (Tone::Ok, say!(ui, "node-online")),
    }
}

/// With what a month would cost if it went on like this.
fn power(app: &App, node: &NodeOverview) -> String {
    let ui = app.ui();
    let Some(watts) = node.watts else {
        return String::new();
    };
    let energy = app.data.energy.value.as_ref();
    let price = energy.and_then(|energy| energy.price.as_ref());
    let cost = price.map_or_else(String::new, |price| {
        let cost = f64::from(watts) * 24.0 * 30.0 / 1000.0 * price.per_kwh;
        let cost = format!("{cost:.0} {}", price.currency);
        say!(ui, "per-month", cost = cost)
    });
    joined([&format!("{watts:.0} W"), &cost])
}

fn view_host_menu<'a>(app: &'a App, node: &'a NodeOverview) -> View<'a> {
    let ui = app.ui();
    let name = &node.node.name;
    more(app, Menu::Host(name.clone()), Kind::Ghost, || {
        let test = app::Message::Ask(Dialog::Benchmark(name.clone()));
        let (label, change) = if node.node.maintenance_mode {
            let leave = maintenance(ui, name, false);
            (say!(ui, "maintenance-leave"), leave)
        } else {
            let enter = app::Message::Ask(Dialog::Maintenance(name.clone()));
            (say!(ui, "maintenance-enter"), enter)
        };
        vec![
            menu_item(ui, Icon::Gauge, say!(ui, "benchmark"), test),
            menu_item(ui, Icon::Wrench, label, change),
        ]
    })
}

// Workloads

const ROW: f32 = 44.0;
const STATE: f32 = 104.0;
const NUMBER: f32 = 44.0;
const KIND: f32 = 40.0;
const ADDRESS: f32 = 104.0;
const ACTIONS: f32 = 76.0;
const TICK: f32 = 18.0;
const MAX_TAG_CHARS: usize = 14;
/// How the room that is left is shared.
const PARTS: [u16; 4] = [6, 5, 4, 6];
const NAME: Length = Length::FillPortion(PARTS[0]);
const TAGS: Length = Length::FillPortion(PARTS[1]);
const CPU: Length = Length::FillPortion(PARTS[2]);
const MEMORY: Length = Length::FillPortion(PARTS[3]);
/// Between two cells of a line.
const BETWEEN: f32 = 16.0;

/// What there is room for. The name, the state and the load are always there.
#[derive(Clone, Copy)]
struct Fit {
    /// How wide the tags may be, if they are shown.
    tags: Option<f32>,
    address: bool,
    kind: bool,
}

impl Fit {
    fn new(app: &App, room: f32) -> Self {
        let (has_tags, address, kind) = (room >= 900.0, room >= 780.0, room >= 680.0);
        let mut fixed = vec![STATE, NUMBER, ACTIONS];
        fixed.extend(kind.then_some(KIND));
        fixed.extend(address.then_some(ADDRESS));
        fixed.extend(app.overview.chosen.is_some().then_some(TICK));
        let cells = fixed.len() + if has_tags { 4 } else { 3 };
        let taken = fixed.iter().sum::<f32>() + (cells - 1) as f32 * BETWEEN + 2.0 * INSET;
        let parts: u16 = PARTS.iter().sum();
        let tags = (room - taken) * f32::from(PARTS[1]) / f32::from(parts);
        Self {
            tags: has_tags.then_some(tags),
            address,
            kind,
        }
    }
}

fn view_columns(app: &App, fit: Fit) -> View<'_> {
    let ui = app.ui();
    let name = |column: Column, name: String| {
        let order = app.overview.order.filter(|(known, _)| *known == column);
        let tokens = ui.tokens;
        let (color, mark) = match order {
            Some((_, false)) => (tokens.text, ui.icon(Icon::ChevronUp, 14.0, tokens.text)),
            Some((_, true)) => (tokens.text, ui.icon(Icon::ChevronDown, 14.0, tokens.text)),
            None => (tokens.muted, space::horizontal().width(14).into()),
        };
        let name = ui.narrow(name).color(color);
        let content = row![name.wrapping(text::Wrapping::None), mark]
            .spacing(3)
            .align_y(Alignment::Center);
        button(content)
            .padding(Padding::from([8, 0]))
            .style(|_, _| button::Style::default())
            .on_press(app::Message::Overview(Message::Sort(column)))
            .into()
    };
    let mut cells = Vec::new();
    if app.overview.chosen.is_some() {
        cells.push((TICK.into(), space::horizontal().into()));
    }
    cells.extend([
        (NAME, name(Column::Name, say!(ui, "name"))),
        (STATE.into(), name(Column::State, say!(ui, "state"))),
        (NUMBER.into(), name(Column::Number, say!(ui, "number"))),
    ]);
    if fit.kind {
        cells.push((KIND.into(), name(Column::Kind, say!(ui, "kind"))));
    }
    if fit.tags.is_some() {
        let tags = ui.narrow(say!(ui, "tags"));
        cells.push((TAGS, tags.wrapping(text::Wrapping::None).into()));
    }
    cells.extend([
        (CPU, name(Column::Cpu, say!(ui, "processor"))),
        (MEMORY, name(Column::Memory, say!(ui, "memory"))),
    ]);
    if fit.address {
        let address = name(Column::Address, say!(ui, "address"));
        cells.push((ADDRESS.into(), address));
    }
    cells.push((ACTIONS.into(), space::horizontal().into()));
    view_names(ui, cells)
}

/// The page of the workload has the whole tag.
fn shortened(tag: &str) -> String {
    if tag.chars().count() <= MAX_TAG_CHARS {
        return tag.to_owned();
    }
    let start: String = tag.chars().take(MAX_TAG_CHARS - 1).collect();
    format!("{}…", start.trim_end())
}

fn view_line<'a>(app: &'a App, workload: &'a Workload, fit: Fit, is_last: bool) -> View<'a> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let (tone, state) = status(ui, workload);
    let mut name = row![
        ui.icon(kind_icon(workload.kind), 16.0, tokens.muted),
        ui.name(workload.name.as_str())
            .wrapping(text::Wrapping::None)
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    if app
        .data
        .updates_of(workload.vmid)
        .is_some_and(|known| !known.images.is_empty())
    {
        name = name.push(ui.icon(Icon::CircleArrowUp, 15.0, tokens.secondary));
    }
    let nothing = || ui.small("–").into();
    let cpu = cpu_share(app, workload).map_or_else(nothing, |cpu| {
        view_gauge(ui, cpu, ui.percent(cpu * 100.0), 36.0)
    });
    let memory = used_memory(app, workload).map_or_else(nothing, |used| {
        let whole = workload.memory.to_mib();
        let taken = share(used as f64, whole as f64);
        view_gauge(ui, taken, of_mebibytes(ui, used, whole), 84.0)
    });
    let mut actions = row![space::horizontal()];
    if app.can_operate() && !is_template(workload) {
        if workload.status == WorkloadStatus::Running {
            let open = Some(app::Message::Open(first_console(workload)));
            actions = actions.push(ui.icon_button(Icon::Terminal, say!(ui, "console"), open));
        } else if is_down(workload) {
            let start = Some(start(ui, workload));
            actions = actions.push(ui.icon_button(Icon::Play, say!(ui, "start"), start));
        }
    }
    let actions = actions.push(view_menu(app, workload, Kind::Ghost));
    let vmid = workload.vmid;
    let chosen = app.overview.chosen.as_ref();
    let is_chosen = chosen.is_some_and(|chosen| chosen.contains(&vmid));
    let pick = move || app::Message::Overview(Message::Pick(vmid));
    let mut cells = Vec::new();
    if chosen.is_some() {
        let tick = tick(ui, String::new(), is_chosen, move |_| pick());
        cells.push((TICK.into(), tick));
    }
    cells.extend([
        (NAME, name.into()),
        (STATE.into(), ui.state(tone, state)),
        (NUMBER.into(), ui.body(vmid.to_string()).into()),
    ]);
    if fit.kind {
        let kind = ui.body(kind_name(workload.kind)).color(tokens.muted);
        cells.push((KIND.into(), kind.into()));
    }
    if let Some(room) = fit.tags {
        let all = &workload.labels.tags;
        let mut tags = row![].spacing(5).align_y(Alignment::Center);
        // As many as fit. The page of the workload has all of them.
        let (mut taken, mut shown) = (0.0, 0);
        for tag in all {
            let tag = shortened(tag);
            let rest = if shown + 1 < all.len() { 24.0 } else { 0.0 };
            taken += crate::ui::width_of(&tag, 12.5, theme::NARROW) + 16.0 + 5.0;
            if taken + rest > room && shown > 0 {
                break;
            }
            tags = tags.push(ui.tag(tag));
            shown += 1;
        }
        if all.len() > shown {
            tags = tags.push(ui.small(format!("+{}", all.len() - shown)));
        }
        cells.push((TAGS, tags.into()));
    }
    cells.extend([(CPU, cpu), (MEMORY, memory)]);
    if fit.address {
        let address = addresses(app, workload).into_iter().next();
        let address = address.map_or_else(nothing, |address| ui.body(address).into());
        cells.push((ADDRESS.into(), address));
    }
    cells.push((ACTIONS.into(), actions.into()));
    // The corners of the last line must not cover those of the card.
    let corners = if is_last { RADIUS - 1.0 } else { 0.0 };
    button(in_line(cells, ROW))
        .padding(0)
        .width(Length::Fill)
        .style(move |_, status| {
            let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let fill = if is_chosen {
                tokens.pressed
            } else if is_hot {
                tokens.elevated
            } else {
                Color::TRANSPARENT
            };
            button::Style {
                background: Some(fill.into()),
                border: Border::default().rounded(iced::border::bottom(corners)),
                ..button::Style::default()
            }
        })
        .on_press(if chosen.is_some() {
            pick()
        } else {
            app::Message::Select(vmid)
        })
        .into()
}

/// How many are selected, and what can be done with them. What cannot be seen is not changed.
fn view_choice<'a>(app: &'a App, chosen: &BTreeSet<u32>, shown: &[&Workload]) -> View<'a> {
    let ui = app.ui();
    let picked = shown.iter().filter(|one| chosen.contains(&one.vmid));
    let picked: Vec<&&Workload> = picked.collect();
    let is_all = picked.len() == shown.len();
    let all: Vec<u32> = if is_all {
        Vec::new()
    } else {
        shown.iter().map(|one| one.vmid).collect()
    };
    let tick = tick(ui, say!(ui, "select-all"), is_all, move |_| {
        app::Message::Overview(Message::Choose(all.clone()))
    });
    let count = say!(ui, "many-selected", count = picked.len());
    let count = ui.name(count).wrapping(text::Wrapping::None);
    let mut line = row![tick, count, space::horizontal()]
        .spacing(8)
        .align_y(Alignment::Center);

    type Fits = fn(&Workload) -> bool;
    type Ask = fn(Vec<u32>) -> Dialog;
    let fits = |fits: Fits| {
        let fitting = picked.iter().filter(|one| fits(one));
        fitting.map(|one| one.vmid).collect::<Vec<u32>>()
    };
    let label = |name: String, count: usize| {
        if count == 0 || count == picked.len() {
            name
        } else {
            format!("{name} ({count})")
        }
    };
    let startable = picked.iter().filter(|one| can_start(one));
    let startable: Vec<_> = startable
        .map(|one| (one.name.clone(), start_call(one)))
        .collect();
    let name = label(say!(ui, "start"), startable.len());
    let start = (!startable.is_empty()).then(|| {
        let operation = Operation::each(say!(ui, "many-start"), startable, false);
        app::Message::Run(operation)
    });
    line = line.push(ui.button(Some(Icon::Play), name, Kind::Secondary, start));
    let actions: [(Icon, String, Fits, Ask); 4] = [
        (Icon::Power, say!(ui, "stop"), can_stop, Dialog::StopMany),
        (
            Icon::Camera,
            say!(ui, "snapshot"),
            is_real,
            Dialog::SnapshotMany,
        ),
        (
            Icon::Archive,
            say!(ui, "back-up"),
            is_real,
            Dialog::BackUpMany,
        ),
        (Icon::Tag, say!(ui, "tags"), |_| true, Dialog::LabelMany),
    ];
    for (icon, name, can, ask) in actions {
        let vmids = fits(can);
        let name = label(name, vmids.len());
        let message = (!vmids.is_empty()).then(|| app::Message::Ask(ask(vmids)));
        line = line.push(ui.button(Some(icon), name, Kind::Secondary, message));
    }
    let inset = Padding::from([10.0, INSET - 1.0]).right(11);
    container(line).padding(inset).into()
}

fn is_real(workload: &Workload) -> bool {
    !is_template(workload)
}

fn can_start(workload: &Workload) -> bool {
    is_real(workload) && is_down(workload)
}

fn can_stop(workload: &Workload) -> bool {
    is_real(workload) && is_up(workload) && workload.status != WorkloadStatus::Migrating
}

fn start_call(workload: &Workload) -> Call {
    let path = ["workloads", &workload.vmid.to_string(), "start"];
    Call::Plain(ApiRequest::new(Method::POST, &path))
}

// Storage

/// From here on people get a notice.
const SOON: u32 = 14;

/// When it will be full if it goes on like this, and whether that is soon. Nothing if there are
/// more important things to know.
fn forecast(ui: Ui<'_>, pool: &StoragePoolStatus) -> Option<(String, bool)> {
    let forecast = pool.forecast?;
    let Some(days) = forecast.full_in_days else {
        // Less than that is only noise.
        let is_growing = forecast.bytes_per_day > i64::try_from(pool.total_bytes / 100_000).ok()?;
        let size = ui.bytes(forecast.bytes_per_day.unsigned_abs());
        return is_growing.then(|| (say!(ui, "forecast-growing", size = size), false));
    };
    let words = if days == 0 {
        say!(ui, "forecast-today")
    } else {
        say!(ui, "forecast-full", days = days)
    };
    Some((words, days <= SOON))
}

/// How busy the hosts are, and how that has changed lately.
fn view_processor(app: &App) -> View<'_> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let nodes = app.data.nodes();
    let cpu = nodes.iter().map(|node| node.cpu_usage_pct).sum::<f32>();
    let cpu = cpu / nodes.len().max(1) as f32;
    let hosts = app.data.cluster.value.as_ref();
    let hosts = hosts.map_or(&[][..], |cluster| cluster.nodes.as_slice());
    let asleep = hosts.iter().filter(|node| node.standby).count();
    let asleep = if asleep > 0 {
        say!(ui, "nodes-asleep", count = asleep)
    } else {
        String::new()
    };
    let about = joined([&say!(ui, "nodes-count", count = hosts.len()), &asleep]);
    let history = app.data.live.history.iter();
    let trend = chart::trend(tokens.cpu, history.map(|sample| sample.cpu_pct).collect());
    let is_high = tokens.is_high(cpu / 100.0);
    let name = say!(ui, "processor");
    ui.figure(name, about, ui.percent(cpu), is_high, trend)
        .into()
}

fn view_memory_used(app: &App) -> View<'_> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let nodes = app.data.nodes();
    let used: u64 = nodes.iter().map(|node| node.memory_used_mib).sum();
    let whole: u64 = nodes.iter().map(|node| node.memory_total_mib).sum();
    let taken = share(used as f64, whole as f64);
    let amount = of_mebibytes(ui, used, whole);
    let about = ui.percent(taken * 100.0);
    let history = app.data.live.history.iter();
    let history = history.map(|sample| sample.memory_pct).collect();
    let trend = chart::trend(tokens.memory, history);
    let is_high = tokens.is_high(taken);
    ui.figure(say!(ui, "memory"), about, amount, is_high, trend)
        .into()
}

/// The most that fit below the number.
const MAX_BARS: usize = 3;

/// A name, and a bar that says how much of it is used.
fn view_bars<'a>(ui: Ui<'a>, bars: Vec<(&'a str, f32, String, bool)>) -> View<'a> {
    let names = bars.iter().map(|(name, ..)| name);
    let widest = names.map(|name| crate::ui::width_of(name, 13.0, theme::TEXT));
    let widest = widest.fold(0.0, f32::max).min(96.0);
    let bars = bars.into_iter().map(|(name, taken, amount, is_high)| {
        let color = if is_high {
            ui.tokens.warn
        } else {
            ui.tokens.secondary
        };
        let name = ui.small(name).color(ui.tokens.secondary);
        let name = container(name.wrapping(text::Wrapping::None))
            .width(widest)
            .clip(true);
        let amount = ui.small(amount).color(color);
        row![
            name,
            ui.bar(taken, Length::Fill),
            amount.wrapping(text::Wrapping::None),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
    });
    column(bars).spacing(9).into()
}

fn view_pools(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.pools;
    let online = || slot.all().iter().filter(|pool| pool.online);
    let whole: u64 = online().map(|pool| pool.total_bytes).sum();
    let free: u64 = online().map(|pool| pool.available_bytes).sum();
    let used = whole.saturating_sub(free);
    let mut is_soon = false;
    let bars = slot.all().iter().take(MAX_BARS).map(|pool| {
        if !pool.online {
            is_soon = true;
            return (pool.name.as_str(), 0.0, say!(ui, "node-offline"), true);
        }
        let used = pool.total_bytes.saturating_sub(pool.available_bytes);
        let taken = share(used as f64, pool.total_bytes as f64);
        let soon = forecast(ui, pool).is_some_and(|(_, is_soon)| is_soon);
        is_soon |= soon;
        (pool.name.as_str(), taken, ui.percent(taken * 100.0), soon)
    });
    let bars: Vec<_> = bars.collect();
    let content: View<'_> = match (&slot.error, slot.all().is_empty()) {
        (Some(error), true) => ui.small(error.as_str()).into(),
        (None, true) if slot.value.is_none() => ui.small(say!(ui, "loading")).into(),
        (None, true) => ui.small(say!(ui, "pools-empty")).into(),
        _ => view_bars(ui, bars),
    };
    let amount = if whole > 0 {
        format!("{} / {}", ui.bytes(used), ui.bytes(whole))
    } else {
        "–".to_owned()
    };
    let about = say!(ui, "pools-count", count = slot.all().len());
    let name = say!(ui, "storage");
    ui.figure(name, about, amount, is_soon, content).into()
}

/// What the hosts draw from the wall, if any of them can tell.
fn view_power(app: &App) -> Option<View<'_>> {
    let ui = app.ui();
    let hosts = app.data.cluster.value.as_ref();
    let hosts = hosts.map_or(&[][..], |cluster| cluster.nodes.as_slice());
    let known = || {
        let known = hosts.iter();
        known.filter_map(|node| Some((node.node.name.as_str(), node.watts?)))
    };
    let all: f32 = known().map(|(_, watts)| watts).sum();
    if all <= 0.0 {
        return None;
    }
    let most = known().map(|(_, watts)| watts).fold(0.0, f32::max);
    let bars = known().take(MAX_BARS).map(|(name, watts)| {
        let taken = share(f64::from(watts), f64::from(most));
        // A bar that is full here is not a warning.
        (name, taken * 0.84, format!("{watts:.0} W"), false)
    });
    let content = view_bars(ui, bars.collect());
    let about = say!(ui, "hosts-count", count = known().count());
    let amount = format!("{all:.0} W");
    Some(
        ui.figure(say!(ui, "power"), about, amount, false, content)
            .into(),
    )
}

/// Moves everything away from a host, or lets it take part again.
pub fn maintenance(ui: Ui<'_>, node: &str, enabled: bool) -> app::Message {
    let title = if enabled {
        say!(ui, "job-maintenance-enter", name = node)
    } else {
        say!(ui, "job-maintenance-leave", name = node)
    };
    let request = ApiRequest::new(Method::PUT, &["cluster", "nodes", node, "maintenance"])
        .body(crate::form::object([("enabled", enabled.into())]));
    let operation = Operation::new(title, Call::Plain(request));
    app::Message::Run(operation.outdates(&[Topic::Cluster]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_tags_are_cut() {
        assert_eq!(shortened("veritabanı"), "veritabanı");
        assert_eq!(shortened("muhasebe programı"), "muhasebe prog…");
    }

    #[test]
    fn workloads_are_sorted_and_filtered() {
        let app = crate::sample::app();
        let mut state = Overview::default();
        let names = |state: &Overview| {
            let all = app.data.workloads.all().iter();
            let mut shown: Vec<&Workload> = all.filter(|one| state.shows(&app, one)).collect();
            state.sort(&app, &mut shown);
            let names = shown.iter().map(|one| one.name.clone());
            names.collect::<Vec<_>>()
        };
        assert_eq!(names(&state).first().map(String::as_str), Some("web-01"));
        state.update(Message::Sort(Column::Memory));
        assert_eq!(
            names(&state).first().map(String::as_str),
            Some("db-primary")
        );
        state.update(Message::Sort(Column::Name));
        let up = names(&state);
        state.update(Message::Sort(Column::Name));
        let mut down = names(&state);
        down.reverse();
        assert_eq!(up, down);
        assert!(up.is_sorted());
        state.update(Message::Search("10.10.0.53".to_owned()));
        assert_eq!(names(&state), ["dns-01"]);
        state.update(Message::Filter(Some(WorkloadKind::KvmVm)));
        assert!(names(&state).is_empty());
        state.update(Message::Clear);
        assert_eq!(names(&state).len(), up.len());
        state.update(Message::Tag("iş".to_owned()));
        // They are still sorted by name, the last one first.
        assert_eq!(names(&state), ["win11-desk", "web-01", "db-primary"]);
        state.update(Message::Clear);
        state.update(Message::Search("veritabanı".to_owned()));
        assert_eq!(names(&state), ["db-primary"]);
        state.update(Message::Clear);
        // Nothing is selected before someone wants to select several.
        state.update(Message::Pick(100));
        assert!(state.chosen.is_none());
        state.update(Message::Choosing(true));
        state.update(Message::Choose(vec![100, 101]));
        state.update(Message::Pick(100));
        assert_eq!(state.chosen, Some(BTreeSet::from([101])));
        state.update(Message::Fold("pve-01".to_owned()));
        assert!(state.is_folded("pve-01"));
    }
}
