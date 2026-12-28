//! The hosts, everything that runs on them, and what it has used lately.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use iced::widget::{button, column, container, responsive, row, space, text};
use iced::{Alignment, Border, Color, Length, Padding};
use whiter_client::{ApiRequest, Method, NodeOverview};
use whiter_core::{Workload, WorkloadKind, WorkloadStatus};

use super::workload::{
    addresses, cpu_share, first_console, is_down, is_template, kind_name, start, status,
    used_memory, view_menu,
};
use crate::app::{self, App, Menu, Place};
use crate::data::Topic;
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::shell::{create, menu_item, more, page_head};
use crate::ui::{GAP, INSET, Kind, RADIUS, Tone, Ui, View, joined, share};
use crate::work::{Call, Operation};
use crate::{chart, past, say};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    State,
    Node,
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
    Clear,
    Sort(Column),
    /// Hides what is below a host in the sidebar, or shows it again.
    Fold(String),
}

#[derive(Default)]
pub struct Overview {
    filter: Option<WorkloadKind>,
    search: String,
    /// With the highest or the last ones first. Without it the numbers decide.
    order: Option<(Column, bool)>,
    folded: BTreeSet<String>,
}

impl Overview {
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Filter(filter) => self.filter = filter,
            Message::Search(search) => self.search = search,
            Message::Clear => {
                self.filter = None;
                self.search.clear();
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
            || addresses(app, workload).iter().any(|address| has(address));
        is_kind && is_found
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
            Column::Node => known.node.clone(),
            _ => addresses(app, known).into_iter().next().unwrap_or_default(),
        };
        let compare = |one: &Workload, other: &Workload| match column {
            Column::Cpu => {
                let load = |known| cpu_share(app, known).unwrap_or(-1.0);
                load(one).total_cmp(&load(other))
            }
            Column::Memory => used_memory(app, one).cmp(&used_memory(app, other)),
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

fn view_page(app: &App, width: f32) -> View<'_> {
    let ui = app.ui();
    let cluster = app.data.cluster.value.as_ref();
    let name = cluster.map_or("", |cluster| cluster.name.as_str());
    let nodes = cluster.map_or(&[][..], |cluster| cluster.nodes.as_slice());
    let watts: f32 = nodes.iter().filter_map(|node| node.watts).sum();
    let watts = if watts > 0.0 {
        format!("{watts:.0} W")
    } else {
        String::new()
    };
    let about = ui.body(joined([name, &watts])).color(ui.tokens.muted);
    let search = |new| app::Message::Overview(Message::Search(new));
    let mut actions = vec![ui.search(&app.overview.search, search)];
    if app.can_operate() {
        let open = app::Message::Menu(Menu::Create(Place::Page));
        let new = ui.primary(Icon::Plus, say!(ui, "new-workload"), open);
        actions.push(create(app, Place::Page, new));
    }
    let head = page_head(app, say!(ui, "tab-overview"), Some(about.into()), actions);
    let below = row![
        view_hosts(app, nodes),
        container(view_pools(app)).width(if width >= 900.0 { 320 } else { 250 }),
    ]
    .spacing(GAP);
    let content = column![
        view_figures(app),
        view_table(app, width),
        below,
        past::view_hosts(app),
    ];
    column![head, ui.page(content.spacing(GAP))]
        .spacing(16)
        .into()
}

// The whole cluster in four figures

const FIGURE: f32 = 124.0;
/// More workloads than these are shown by their state.
const MANY_PARTS: usize = 24;

struct Figure<'a> {
    name: String,
    value: String,
    about: String,
    is_high: bool,
    /// At the bottom: a line over time, or what the number consists of.
    picture: View<'a>,
}

fn view_figure<'a>(ui: Ui<'a>, figure: Figure<'a>) -> View<'a> {
    let value = ui.number(figure.value, 28.0).line_height(1.2);
    let value = if figure.is_high {
        value.color(ui.tokens.warn)
    } else {
        value
    };
    let about = ui.small(figure.about).wrapping(text::Wrapping::None);
    let about = container(about).padding(Padding::ZERO.bottom(4));
    let words = column![
        ui.body(figure.name).color(ui.tokens.muted),
        row![value, about].spacing(8).align_y(Alignment::End),
    ];
    let words = container(words.spacing(1)).padding(Padding::from([13.0, INSET - 1.0]).bottom(0));
    let content = column![
        words.width(Length::Fill).clip(true),
        space::vertical(),
        figure.picture
    ];
    ui.card(content).padding(1).height(FIGURE).into()
}

/// `parts` are colors with their widths.
fn view_parts<'a>(parts: impl IntoIterator<Item = (Color, u16)>) -> View<'a> {
    let parts = parts.into_iter().map(|(color, width)| {
        let part = container(space::horizontal())
            .height(6)
            .width(Length::FillPortion(width.max(1)));
        let part = part.style(move |_| container::Style {
            background: Some(color.into()),
            border: Border::default().rounded(3),
            ..container::Style::default()
        });
        part.into()
    });
    in_figure(row(parts).spacing(3))
}

fn in_figure<'a>(content: impl Into<View<'a>>) -> View<'a> {
    container(content)
        .padding(Padding::from([0.0, INSET - 1.0]).bottom(17))
        .into()
}

fn view_figures(app: &App) -> View<'_> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let all = app.data.workloads.all().iter();
    let own: Vec<_> = all
        .filter(|known| app.shows(&known.project_id) && !is_template(known))
        .collect();
    let is_running = |known: &&&Workload| known.status == WorkloadStatus::Running;
    let running = own.iter().filter(is_running).count();
    // What does not simply run.
    let mut others: Vec<(String, usize)> = Vec::new();
    for known in own.iter().filter(|known| !is_running(known)) {
        let (_, name) = status(ui, known);
        match others.iter_mut().find(|(known, _)| *known == name) {
            Some((_, count)) => *count += 1,
            None => others.push((name, 1)),
        }
    }
    let mut about = vec![format!("/ {}", own.len())];
    about.extend(
        others
            .iter()
            .map(|(name, count)| format!("{name}: {count}")),
    );
    let order = [Tone::Ok, Tone::Accent, Tone::Warn, Tone::Err, Tone::Neutral];
    let color = |tone| match tone {
        Tone::Neutral => tokens.track,
        other => ui.tone(other),
    };
    let count = |tone: &Tone| own.iter().filter(|one| status(ui, one).0 == *tone).count();
    let counts = order.iter().map(|tone| (color(*tone), count(tone)));
    let parts: Vec<(Color, u16)> = if own.len() > MANY_PARTS {
        let parts = counts.filter(|(_, count)| *count > 0);
        parts
            .map(|(color, count)| (color, u16::try_from(count).unwrap_or(u16::MAX)))
            .collect()
    } else {
        counts
            .flat_map(|(color, count)| std::iter::repeat_n((color, 1), count))
            .collect()
    };
    let workloads = Figure {
        name: say!(ui, "running-workloads"),
        value: running.to_string(),
        about: about.join(" · "),
        is_high: false,
        picture: view_parts(parts),
    };

    let nodes = app.data.nodes();
    let history = || app.data.live.history.iter();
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
    let cpu = Figure {
        name: say!(ui, "processor"),
        value: ui.percent(cpu),
        about: joined([&say!(ui, "nodes-count", count = hosts.len()), &asleep]),
        is_high: tokens.is_high(cpu / 100.0),
        picture: chart::spark(tokens.cpu, history().map(|sample| sample.cpu_pct).collect()),
    };

    let used: u64 = nodes.iter().map(|node| node.memory_used_mib).sum();
    let whole: u64 = nodes.iter().map(|node| node.memory_total_mib).sum();
    let taken = share(used as f64, whole as f64);
    let memory = Figure {
        name: say!(ui, "memory"),
        value: ui.percent(taken * 100.0),
        about: format!("{} / {}", ui.mebibytes(used), ui.mebibytes(whole)),
        is_high: tokens.is_high(taken),
        picture: chart::spark(
            tokens.memory,
            history().map(|sample| sample.memory_pct).collect(),
        ),
    };

    let pools = || app.data.pools.all().iter().filter(|pool| pool.online);
    let whole: u64 = pools().map(|pool| pool.total_bytes).sum();
    let free: u64 = pools().map(|pool| pool.available_bytes).sum();
    let used = whole.saturating_sub(free);
    let taken = share(used as f64, whole as f64);
    // As wide as the pools are large, each filled as far as it is in use.
    let parts = pools().map(|pool| {
        let used = pool.total_bytes.saturating_sub(pool.available_bytes);
        let part = share(pool.total_bytes as f64, whole as f64) * 1000.0;
        let taken = share(used as f64, pool.total_bytes as f64);
        ui.bar(taken, Length::FillPortion((part as u16).max(60)))
    });
    let storage = Figure {
        name: say!(ui, "storage"),
        value: ui.percent(taken * 100.0),
        about: format!("{} / {}", ui.bytes(used), ui.bytes(whole)),
        is_high: tokens.is_high(taken),
        picture: in_figure(row(parts).spacing(3)),
    };
    let figures = [workloads, cpu, memory, storage].map(|figure| view_figure(ui, figure));
    row(figures).spacing(14).into()
}

// Tables

/// A share as a bar with words beside it.
fn view_gauge<'a>(ui: Ui<'a>, share: f32, words: String) -> View<'a> {
    let words = ui.body(words).color(ui.tokens.load_words(share));
    row![
        ui.bar(share, Length::Fill),
        words.width(56).wrapping(text::Wrapping::None),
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
        .spacing(16)
        .height(height)
        .align_y(Alignment::Center)
        .padding(Padding::from([0.0, INSET - 1.0]))
        .into()
}

/// The names of the columns between two lines.
fn view_names<'a>(ui: Ui<'a>, cells: Vec<(Length, View<'a>)>) -> View<'a> {
    column![ui.line(), in_line(cells, 38.0), ui.line()].into()
}

// Hosts

const STATE: f32 = 116.0;

fn view_hosts<'a>(app: &'a App, nodes: &'a [NodeOverview]) -> View<'a> {
    let ui = app.ui();
    let name = |name: String| ui.small(name).wrapping(text::Wrapping::None).into();
    let mut names = vec![
        (Length::FillPortion(6), name(say!(ui, "name"))),
        (STATE.into(), name(say!(ui, "state"))),
        (72.into(), name(say!(ui, "workloads"))),
        (Length::FillPortion(4), name(say!(ui, "processor"))),
        (Length::FillPortion(4), name(say!(ui, "memory"))),
        (84.into(), name(say!(ui, "disk-health"))),
    ];
    if app.is_admin() {
        names.push((36.into(), space::horizontal().into()));
    }
    let title = container(ui.title(say!(ui, "hosts"))).padding(Padding::from([14.0, INSET - 1.0]));
    let mut table = column![title, view_names(ui, names)];
    for (index, node) in nodes.iter().enumerate() {
        if index > 0 {
            table = table.push(ui.line_of(ui.tokens.hairline));
        }
        table = table.push(view_host(app, node));
    }
    ui.card(table).padding(1).into()
}

fn view_host<'a>(app: &'a App, node: &'a NodeOverview) -> View<'a> {
    let ui = app.ui();
    let known = &node.node;
    // The latest numbers arrive faster than the overview.
    let live = app.data.nodes().iter().find(|live| live.name == known.name);
    let live = live.unwrap_or(known);
    let (tone, state) = condition(ui, node);
    let here = app.data.workloads.all().iter();
    let here = here.filter(|one| one.node == known.name && !is_template(one));
    let (running, others): (Vec<_>, Vec<_>) =
        here.partition(|one| one.status == WorkloadStatus::Running);
    let running = format!("{} / {}", running.len(), running.len() + others.len());
    let nothing = || ui.small("–").into();
    let measured = |share: f32| view_gauge(ui, share, ui.percent(share * 100.0));
    let (cpu, memory, health) = if node.online {
        let memory = share(live.memory_used_mib as f64, live.memory_total_mib as f64);
        let health = f32::from(live.smart_health_pct);
        let color = if health < 80.0 {
            ui.tokens.warn
        } else {
            ui.tokens.secondary
        };
        let health = ui.body(ui.percent(health)).color(color).into();
        (
            measured(live.cpu_usage_pct / 100.0),
            measured(memory),
            health,
        )
    } else {
        (nothing(), nothing(), nothing())
    };
    let power = power(app, node);
    let mut name = column![ui.name(known.name.as_str())];
    if !power.is_empty() {
        name = name.push(ui.small(power).wrapping(text::Wrapping::None));
    }
    let mut cells = vec![
        (Length::FillPortion(6), name.into()),
        (STATE.into(), ui.state(tone, state)),
        (72.into(), ui.body(running).into()),
        (Length::FillPortion(4), cpu),
        (Length::FillPortion(4), memory),
        (84.into(), health),
    ];
    if app.is_admin() {
        cells.push((36.into(), view_host_menu(app, node)));
    }
    in_line(cells, ROW)
}

pub fn condition(ui: Ui<'_>, node: &NodeOverview) -> (Tone, String) {
    match (node.online, node.standby, node.node.maintenance_mode) {
        (_, true, _) => (Tone::Neutral, say!(ui, "node-standby")),
        (false, ..) => (Tone::Err, say!(ui, "node-offline")),
        (true, _, true) => (Tone::Warn, say!(ui, "node-maintenance")),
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

const ROW: f32 = 49.0;
const NODE: f32 = 92.0;
const ADDRESS: f32 = 116.0;
const ACTIONS: f32 = 76.0;
const NAME: Length = Length::FillPortion(6);
const GAUGE: Length = Length::FillPortion(5);
/// With less room the addresses are left out.
const WITH_ADDRESS: f32 = 960.0;

fn view_table(app: &App, width: f32) -> View<'_> {
    let ui = app.ui();
    let state = &app.overview;
    let send = |message| app::Message::Overview(message);
    let has_address = width >= WITH_ADDRESS;
    let kinds = [
        (say!(ui, "filter-all"), None),
        ("KVM".to_owned(), Some(WorkloadKind::KvmVm)),
        ("LXC".to_owned(), Some(WorkloadKind::LxcCt)),
        ("OCI".to_owned(), Some(WorkloadKind::OciCompose)),
    ]
    .map(|(name, kind)| (name, kind == state.filter, send(Message::Filter(kind))));
    let head = row![
        ui.title(say!(ui, "workloads")),
        space::horizontal(),
        ui.pills(kinds.into()),
    ]
    .align_y(Alignment::Center);

    let all = app.data.workloads.all().iter();
    let mut shown: Vec<&Workload> = all
        .filter(|known| app.shows(&known.project_id) && state.shows(app, known))
        .collect();
    state.sort(app, &mut shown);
    let head = container(head).padding(Padding::from([10.0, INSET - 1.0]).right(11));
    let mut table = column![head];
    if let Some(error) = &app.data.workloads.error {
        let error = ui.notice(Icon::TriangleAlert, Tone::Err, error.clone());
        table = table.push(container(error).padding(Padding::from([0.0, INSET]).bottom(INSET)));
    }
    if shown.is_empty() {
        let is_known = app.data.workloads.value.is_some();
        let is_filtered = state.filter.is_some() || !state.search.is_empty();
        let nothing = match (is_known, is_filtered) {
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
        return ui
            .card(table.push(ui.line()).push(nothing))
            .padding(1)
            .into();
    }
    table = table.push(view_columns(app, has_address));
    let last = shown.len().saturating_sub(1);
    for (index, known) in shown.into_iter().enumerate() {
        if index > 0 {
            table = table.push(ui.line_of(ui.tokens.hairline));
        }
        table = table.push(view_line(app, known, has_address, index == last));
    }
    ui.card(table).padding(1).into()
}

fn view_columns(app: &App, has_address: bool) -> View<'_> {
    let ui = app.ui();
    let name = |column: Column, name: String| {
        let order = app.overview.order.filter(|(known, _)| *known == column);
        let tokens = ui.tokens;
        let (color, mark) = match order {
            Some((_, false)) => (tokens.text, ui.icon(Icon::ChevronUp, 14.0, tokens.text)),
            Some((_, true)) => (tokens.text, ui.icon(Icon::ChevronDown, 14.0, tokens.text)),
            None => (tokens.muted, space::horizontal().width(14).into()),
        };
        let content = row![ui.small(name).color(color), mark]
            .spacing(3)
            .align_y(Alignment::Center);
        button(content)
            .padding(Padding::from([8, 0]))
            .style(|_, _| button::Style::default())
            .on_press(app::Message::Overview(Message::Sort(column)))
            .into()
    };
    let mut cells = vec![
        (NAME, name(Column::Name, say!(ui, "name"))),
        (STATE.into(), name(Column::State, say!(ui, "state"))),
        (NODE.into(), name(Column::Node, say!(ui, "node"))),
        (GAUGE, name(Column::Cpu, say!(ui, "processor"))),
        (GAUGE, name(Column::Memory, say!(ui, "memory"))),
    ];
    if has_address {
        let address = name(Column::Address, say!(ui, "address"));
        cells.push((ADDRESS.into(), address));
    }
    cells.push((ACTIONS.into(), space::horizontal().into()));
    view_names(ui, cells)
}

fn view_line<'a>(
    app: &'a App,
    workload: &'a Workload,
    has_address: bool,
    is_last: bool,
) -> View<'a> {
    let ui = app.ui();
    let (tone, state) = status(ui, workload);
    let about = joined([
        &workload.vmid.to_string(),
        kind_name(workload.kind),
        &workload.project_id,
    ]);
    let about = column![
        ui.name(workload.name.as_str())
            .wrapping(text::Wrapping::None),
        ui.small(about).wrapping(text::Wrapping::None),
    ];
    let nothing = || ui.small("–").into();
    let cpu = cpu_share(app, workload)
        .map_or_else(nothing, |cpu| view_gauge(ui, cpu, ui.percent(cpu * 100.0)));
    let memory = used_memory(app, workload).map_or_else(nothing, |used| {
        let taken = share(used as f64, workload.memory.to_mib() as f64);
        view_gauge(ui, taken, ui.mebibytes(used))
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
    let mut cells = vec![
        (NAME, about.into()),
        (STATE.into(), ui.state(tone, state)),
        (NODE.into(), ui.body(workload.node.as_str()).into()),
        (GAUGE, cpu),
        (GAUGE, memory),
    ];
    if has_address {
        let address = addresses(app, workload).into_iter().next();
        let address = address.map_or_else(nothing, |address| ui.body(address).into());
        cells.push((ADDRESS.into(), address));
    }
    cells.push((ACTIONS.into(), actions.into()));
    let tokens = ui.tokens;
    // The corners of the last line must not cover those of the card.
    let corners = if is_last { RADIUS - 1.0 } else { 0.0 };
    button(in_line(cells, ROW))
        .padding(0)
        .width(Length::Fill)
        .style(move |_, status| {
            let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let fill = if is_hot {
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
        .on_press(app::Message::Select(workload.vmid))
        .into()
}

// Storage

fn view_pools(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.pools;
    let pools = slot.all().iter().map(|pool| {
        if !pool.online {
            let state = ui.state(Tone::Err, say!(ui, "node-offline"));
            return row![ui.name(pool.name.as_str()), space::horizontal(), state].into();
        }
        let used = pool.total_bytes.saturating_sub(pool.available_bytes);
        let taken = share(used as f64, pool.total_bytes as f64);
        let amount = format!("{} / {}", ui.bytes(used), ui.bytes(pool.total_bytes));
        ui.meter(pool.name.clone(), amount, taken)
    });
    let content: View<'_> = match (&slot.error, slot.all().is_empty()) {
        (Some(error), true) => ui.small(error.as_str()).into(),
        (None, true) if slot.value.is_none() => ui.small(say!(ui, "loading")).into(),
        (None, true) => ui.small(say!(ui, "pools-empty")).into(),
        _ => column(pools).spacing(16).into(),
    };
    let nothing = space::horizontal().width(0);
    ui.section(say!(ui, "storage-pools"), nothing, content)
        .into()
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
        state.update(Message::Fold("pve-01".to_owned()));
        assert!(state.is_folded("pve-01"));
    }
}
