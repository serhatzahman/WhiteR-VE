//! The hosts, everything that runs on them, and what it has used lately.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use iced::widget::{button, column, container, mouse_area, responsive, row, space, text};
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
use crate::shell::{create, menu_item, more};
use crate::theme::faded;
use crate::ui::{GAP, INSET, Tone, Ui, View, joined, share};
use crate::work::{Call, Operation};
use crate::{past, say, theme};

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
    let name = cluster.map_or_else(String::new, |cluster| cluster.name.clone());
    let nodes = cluster.map_or(&[][..], |cluster| cluster.nodes.as_slice());
    let watts: f32 = nodes.iter().filter_map(|node| node.watts).sum();
    let watts = if watts > 0.0 {
        format!("{watts:.0} W")
    } else {
        String::new()
    };
    let asleep = nodes.iter().filter(|node| node.standby).count();
    let asleep = if asleep > 0 {
        say!(ui, "nodes-asleep", count = asleep)
    } else {
        String::new()
    };
    let count = say!(ui, "nodes-count", count = nodes.len());
    let about = ui.body(joined([&count, &watts, &asleep]));
    let mut actions = Vec::new();
    if app.can_operate() {
        let open = app::Message::Menu(Menu::Create(Place::Page));
        let new = ui.primary(Icon::Plus, say!(ui, "new-workload"), open);
        actions.push(create(app, Place::Page, new));
    }
    let head = ui.page_head(name, Some(about.color(ui.tokens.muted).into()), actions);

    let hosts = nodes.iter().map(|node| view_host(app, node));
    let hosts = iced::widget::grid(hosts)
        .fluid(560)
        .height(Length::Shrink)
        .spacing(GAP);
    let past = past::view_hosts(app);
    let last: View<'_> = if width >= 900.0 {
        row![past, container(view_pools(app)).width(300)]
            .spacing(GAP)
            .into()
    } else {
        column![past, view_pools(app)].spacing(GAP).into()
    };
    let content = column![view_summary(app), hosts, view_table(app, width), last];
    column![head, ui.page(content.spacing(GAP))]
        .spacing(20)
        .into()
}

// The whole cluster in a few numbers

struct Number {
    icon: Icon,
    name: String,
    value: String,
    most: String,
    share: f32,
    color: Color,
    note: String,
}

fn view_number<'a>(ui: Ui<'a>, number: Number) -> View<'a> {
    let name = row![
        ui.icon(number.icon, 15.0, ui.tokens.muted),
        ui.small(number.name).size(13),
    ];
    let mut value = row![ui.number(number.value, 23.0)].spacing(5);
    if !number.most.is_empty() {
        let most = ui.small(format!("/ {}", number.most)).size(13);
        value = value.push(container(most).padding(Padding::ZERO.bottom(3)));
    }
    let content = column![
        name.spacing(8).align_y(Alignment::Center),
        value.align_y(Alignment::End),
        ui.bar_of(number.share, number.color, Length::Fill),
        ui.small(number.note).wrapping(text::Wrapping::None),
    ]
    .spacing(8);
    container(content)
        .padding(Padding::from([16.0, INSET]))
        .width(Length::Fill)
        .clip(true)
        .into()
}

fn view_summary(app: &App) -> View<'_> {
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
    let others = others
        .iter()
        .map(|(name, count)| format!("{name}: {count}"));
    let others: Vec<String> = others.collect();
    let workloads = Number {
        icon: Icon::Boxes,
        name: say!(ui, "workloads"),
        value: running.to_string(),
        most: own.len().to_string(),
        share: share(running as f64, own.len() as f64),
        // Everything runs, which is no reason for a warning.
        color: tokens.accent,
        note: others.join(" · "),
    };

    let nodes = app.data.nodes();
    let cpu = nodes.iter().map(|node| node.cpu_usage_pct).sum::<f32>();
    let cpu = cpu / nodes.len().max(1) as f32;
    let history = app.data.live.history.iter();
    let peak = history.map(|sample| sample.cpu_pct).fold(cpu, f32::max);
    let cpu = Number {
        icon: Icon::Cpu,
        name: "CPU".to_owned(),
        value: ui.percent(cpu),
        most: String::new(),
        share: cpu / 100.0,
        color: tokens.load(cpu / 100.0),
        note: format!("{} {}", say!(ui, "chart-peak"), ui.percent(peak)),
    };

    let used: u64 = nodes.iter().map(|node| node.memory_used_mib).sum();
    let whole: u64 = nodes.iter().map(|node| node.memory_total_mib).sum();
    let free = ui.mebibytes(whole.saturating_sub(used));
    let taken = share(used as f64, whole as f64);
    let memory = Number {
        icon: Icon::MemoryStick,
        name: say!(ui, "memory"),
        value: ui.mebibytes(used),
        most: ui.mebibytes(whole),
        share: taken,
        color: tokens.load(taken),
        note: say!(ui, "free", size = free),
    };

    let pools = || app.data.pools.all().iter().filter(|pool| pool.online);
    let whole: u64 = pools().map(|pool| pool.total_bytes).sum();
    let free: u64 = pools().map(|pool| pool.available_bytes).sum();
    let used = whole.saturating_sub(free);
    let taken = share(used as f64, whole as f64);
    let storage = Number {
        icon: Icon::HardDrive,
        name: say!(ui, "storage"),
        value: ui.bytes(used),
        most: ui.bytes(whole),
        share: taken,
        color: tokens.load(taken),
        note: say!(ui, "free", size = ui.bytes(free)),
    };
    let edge = || {
        iced::widget::rule::vertical(1).style(move |_| iced::widget::rule::Style {
            color: tokens.border,
            radius: 0.0.into(),
            fill_mode: iced::widget::rule::FillMode::Full,
            snap: true,
        })
    };
    let numbers = row![
        view_number(ui, workloads),
        edge(),
        view_number(ui, cpu),
        edge(),
        view_number(ui, memory),
        edge(),
        view_number(ui, storage),
    ];
    ui.card(numbers.height(126)).padding(1).into()
}

// Hosts

fn view_host<'a>(app: &'a App, node: &'a NodeOverview) -> View<'a> {
    let ui = app.ui();
    let known = &node.node;
    // The latest numbers arrive faster than the overview.
    let live = app.data.nodes().iter();
    let live = live.clone().find(|live| live.name == known.name);
    let live = live.unwrap_or(known);
    let (tone, state) = condition(ui, node);
    let here = app.data.workloads.all().iter();
    let here: Vec<_> = here
        .filter(|one| one.node == known.name && !is_template(one))
        .collect();
    let running = here
        .iter()
        .filter(|one| one.status == WorkloadStatus::Running)
        .count();
    let running = say!(ui, "running-of", running = running, all = here.len());
    let name = column![
        ui.name(known.name.as_str()).font(theme::STRONG),
        ui.small(joined([&running, &power(app, node)])),
    ]
    .spacing(2);
    let mut head = row![
        ui.tile(Icon::Server, ui.tokens.secondary),
        name.width(Length::Fill),
        ui.state(tone, state),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if app.is_admin() {
        head = head.push(view_host_menu(app, node));
    }
    let mut content = column![head].spacing(16);
    if node.online {
        let load = live.cpu_usage_pct / 100.0;
        let health = f32::from(live.smart_health_pct);
        let color = if health < 80.0 {
            ui.tokens.warn
        } else {
            ui.tokens.ok
        };
        let cpu = ui.percent(live.cpu_usage_pct);
        content = content.push(view_memory(app, live, &here)).push(
            row![
                ui.meter("CPU".to_owned(), cpu, load, ui.tokens.load(load)),
                ui.meter(
                    say!(ui, "disk-health"),
                    ui.percent(health),
                    health / 100.0,
                    color
                ),
            ]
            .spacing(24),
        );
    }
    ui.card(content).into()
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
    more(app, Menu::Host(name.clone()), || {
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

/// Who uses the memory of a host, as one strip.
fn view_memory<'a>(
    app: &'a App,
    node: &'a whiter_core::ClusterNode,
    here: &[&'a Workload],
) -> View<'a> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let whole = node.memory_total_mib;
    let mut users: Vec<(&Workload, u64)> = here
        .iter()
        .filter_map(|one| Some((*one, used_memory(app, one)?)))
        .collect();
    users.sort_by_key(|(one, used)| (std::cmp::Reverse(*used), one.vmid));
    let of_workloads: u64 = users.iter().map(|(_, used)| used).sum();
    let parts: Vec<_> = users
        .into_iter()
        .map(|(one, used)| {
            let is_isolated = one.status == WorkloadStatus::Isolated;
            (one, share(used as f64, whole as f64), used, is_isolated)
        })
        .collect();
    let itself = node.memory_used_mib.saturating_sub(of_workloads);
    let strip = responsive(move |size| {
        let mut strip = row![].spacing(1);
        for (one, share, used, is_isolated) in &parts {
            let width = share * size.width;
            if width < 3.0 {
                continue;
            }
            let fill = if *is_isolated {
                faded(tokens.err, 0.35)
            } else {
                tokens.platinum
            };
            // A name that is cut after a letter or two tells nothing.
            let needed = one.name.chars().count() as f32 * 7.4 + 14.0;
            let name = if needed <= width {
                one.name.as_str()
            } else {
                ""
            };
            let name = ui.name(name).size(12).wrapping(text::Wrapping::None);
            let part = container(name)
                .padding(Padding::from([0, 7]))
                .center_y(Length::Fill)
                .width(width - 1.0)
                .clip(true)
                .style(move |_| container::Style {
                    background: Some(fill.into()),
                    ..container::Style::default()
                });
            let part = mouse_area(part)
                .on_press(app::Message::Select(one.vmid))
                .interaction(iced::mouse::Interaction::Pointer);
            let hint = format!("{}: {}", one.name, ui.mebibytes(*used));
            strip = strip.push(ui.with_hint(part, hint));
        }
        let own = crate::ui::share(itself as f64, whole as f64) * size.width;
        if own >= 3.0 {
            let part = container(space::horizontal())
                .width(own)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(faded(tokens.platinum, 0.45).into()),
                    ..container::Style::default()
                });
            let hint = format!("{}: {}", say!(ui, "host-itself"), ui.mebibytes(itself));
            strip = strip.push(ui.with_hint(part, hint));
        }
        container(strip)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
            .style(move |_| container::Style {
                background: Some(tokens.elevated.into()),
                border: Border::default().rounded(4),
                ..container::Style::default()
            })
            .into()
    });
    let used = ui.mebibytes(node.memory_used_mib);
    let amount = format!("{used} / {}", ui.mebibytes(whole));
    column![
        row![
            ui.small(say!(ui, "memory")),
            space::horizontal(),
            ui.name(amount).size(13),
        ],
        container(strip).height(32),
    ]
    .spacing(8)
    .into()
}

// Workloads

/// How wide the parts of a line are. Little room is for the most important ones.
#[derive(Clone, Copy)]
struct Widths {
    has_address: bool,
    memory: f32,
}

const STATE: f32 = 118.0;
const NODE: f32 = 88.0;
const CPU: f32 = 138.0;
const ADDRESS: f32 = 132.0;
const ACTIONS: f32 = 68.0;

fn view_table(app: &App, width: f32) -> View<'_> {
    let ui = app.ui();
    let state = &app.overview;
    let send = |message| app::Message::Overview(message);
    let widths = Widths {
        has_address: width >= 960.0,
        memory: if width >= 900.0 { 214.0 } else { 140.0 },
    };
    let kinds = [
        (say!(ui, "filter-all"), None),
        ("KVM".to_owned(), Some(WorkloadKind::KvmVm)),
        ("LXC".to_owned(), Some(WorkloadKind::LxcCt)),
        ("OCI".to_owned(), Some(WorkloadKind::OciCompose)),
    ]
    .map(|(name, kind)| (name, kind == state.filter, send(Message::Filter(kind))));
    let search = ui.input(&say!(ui, "search-workloads"), &state.search, move |new| {
        send(Message::Search(new))
    });
    let head = row![
        ui.title(say!(ui, "workloads")),
        space::horizontal(),
        search.width(270),
        ui.pills(kinds.into()),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let all = app.data.workloads.all().iter();
    let mut shown: Vec<&Workload> = all
        .filter(|known| app.shows(&known.project_id) && state.shows(app, known))
        .collect();
    state.sort(app, &mut shown);
    let mut table = column![container(head).padding(INSET)];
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
                column![hint, clear.padding(Padding::ZERO.bottom(INSET))].into()
            }
        };
        return ui.card(table.push(nothing)).padding(0).into();
    }
    table = table.push(view_names(app, widths));
    for known in shown {
        table = table.push(ui.line()).push(view_line(app, known, widths));
    }
    // The corners of the last line must not cover those of the card.
    let table = table.push(space::vertical().height(6));
    ui.card(table).padding(1).into()
}

fn in_line<'a>(cells: Vec<(Length, View<'a>)>) -> View<'a> {
    let cells = cells.into_iter().map(|(width, cell)| {
        let cell = container(cell).width(width);
        cell.into()
    });
    row(cells)
        .spacing(16)
        .align_y(Alignment::Center)
        .padding(Padding::from([0.0, INSET - 1.0]))
        .into()
}

fn view_names(app: &App, widths: Widths) -> View<'_> {
    let ui = app.ui();
    let name = |column: Column, name: String| {
        let order = app.overview.order.filter(|(known, _)| *known == column);
        let tokens = ui.tokens;
        let (color, mark) = match order {
            Some((_, false)) => (tokens.text, ui.icon(Icon::ChevronUp, 13.0, tokens.text)),
            Some((_, true)) => (tokens.text, ui.icon(Icon::ChevronDown, 13.0, tokens.text)),
            None => (tokens.muted, space::horizontal().width(13).into()),
        };
        let content = row![ui.small(name).size(13).color(color), mark]
            .spacing(4)
            .align_y(Alignment::Center);
        button(content)
            .padding(Padding::from([8, 0]))
            .style(|_, _| button::Style::default())
            .on_press(app::Message::Overview(Message::Sort(column)))
            .into()
    };
    let mut cells = vec![
        (Length::Fill, name(Column::Name, say!(ui, "name"))),
        (STATE.into(), name(Column::State, say!(ui, "state"))),
        (NODE.into(), name(Column::Node, say!(ui, "node"))),
        (CPU.into(), name(Column::Cpu, "CPU".to_owned())),
        (
            widths.memory.into(),
            name(Column::Memory, say!(ui, "memory")),
        ),
    ];
    if widths.has_address {
        let address = name(Column::Address, say!(ui, "address"));
        cells.push((ADDRESS.into(), address));
    }
    cells.push((ACTIONS.into(), space::horizontal().into()));
    in_line(cells)
}

fn view_line<'a>(app: &'a App, workload: &'a Workload, widths: Widths) -> View<'a> {
    let ui = app.ui();
    let (tone, state) = status(ui, workload);
    let about = joined([
        &workload.vmid.to_string(),
        kind_name(workload.kind),
        &workload.project_id,
    ]);
    let about = column![
        ui.name(workload.name.as_str())
            .font(theme::STRONG)
            .wrapping(text::Wrapping::None),
        ui.small(about).wrapping(text::Wrapping::None),
    ];
    let nothing = || ui.small("–").into();
    let measured = |share: f32, bar: f32, value: String| {
        row![
            ui.bar(share, bar),
            ui.body(value).size(13).wrapping(text::Wrapping::None),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
    };
    let cpu = cpu_share(app, workload)
        .map_or_else(nothing, |cpu| measured(cpu, 84.0, ui.percent(cpu * 100.0)));
    let memory = used_memory(app, workload).map_or_else(nothing, |used| {
        let whole = workload.memory.to_mib();
        let taken = share(used as f64, whole as f64);
        let amount = format!("{} / {}", ui.mebibytes(used), ui.mebibytes(whole));
        if widths.memory > 200.0 {
            measured(taken, 76.0, amount)
        } else {
            ui.body(amount).size(13).into()
        }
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
    let actions = actions.push(view_menu(app, workload));
    let mut cells = vec![
        (Length::Fill, container(about.spacing(2)).clip(true).into()),
        (STATE.into(), ui.state(tone, state)),
        (NODE.into(), ui.body(workload.node.as_str()).into()),
        (CPU.into(), cpu),
        (widths.memory.into(), memory),
    ];
    if widths.has_address {
        let address = addresses(app, workload).into_iter().next();
        let address = ui.mono(address.unwrap_or_default());
        cells.push((ADDRESS.into(), address.into()));
    }
    cells.push((ACTIONS.into(), actions.into()));
    let tokens = ui.tokens;
    button(in_line(cells))
        .padding(Padding::from([9, 0]))
        .width(Length::Fill)
        .style(move |_, status| {
            let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let fill = if is_hot {
                faded(tokens.elevated, 0.7)
            } else {
                Color::TRANSPARENT
            };
            button::Style {
                background: Some(fill.into()),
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
        let head = row![
            ui.name(pool.name.as_str()),
            space::horizontal(),
            ui.body(amount).size(13),
        ];
        let bar = ui.bar_of(taken, ui.tokens.load(taken), Length::Fill);
        column![head, bar].spacing(8).into()
    });
    let content: View<'_> = match (&slot.error, slot.all().is_empty()) {
        (Some(error), true) => ui.small(error.as_str()).into(),
        (None, true) if slot.value.is_none() => ui.small(say!(ui, "loading")).into(),
        (None, true) => ui.small(say!(ui, "pools-empty")).into(),
        _ => column(pools).spacing(18).into(),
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
