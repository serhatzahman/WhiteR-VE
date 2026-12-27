//! Workloads with their details, and how the hosts are doing.

use std::collections::BTreeSet;

use iced::widget::{column, container, mouse_area, responsive, row, space};
use iced::{Alignment, Length, Padding};
use whiter_client::{ApiRequest, BackupRef, Guarded, Method, NodeOverview};
use whiter_core::{
    NicNetwork, Snapshot, SnapshotContent, SnapshotState, Workload, WorkloadKind, WorkloadStatus,
};

use crate::app::{self, App};
use crate::consoles::Target;
use crate::data::{Details, Topic};
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::ui::{Kind, Tone, Ui, View, framed, local_time, mebibytes, share};
use crate::work::{Call, Operation};
use crate::{past, say};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Vms,
    Containers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Hardware,
    Graphs,
    Snapshots,
    Backups,
    Audit,
}

#[derive(Debug, Clone)]
pub enum Message {
    Filter(Filter),
    Search(String),
    Fold(String),
    Tab(Tab),
}

#[derive(Default)]
pub struct Overview {
    filter: Filter,
    search: String,
    folded: BTreeSet<String>,
    tab: Tab,
}

impl Overview {
    pub fn update(&mut self, message: Message) {
        match message {
            Message::Filter(filter) => self.filter = filter,
            Message::Search(search) => self.search = search,
            Message::Fold(project) => {
                if !self.folded.remove(&project) {
                    self.folded.insert(project);
                }
            }
            Message::Tab(tab) => self.tab = tab,
        }
    }

    /// Whether the past of the selected workload is visible.
    pub fn shows_graphs(&self) -> bool {
        self.tab == Tab::Graphs
    }

    fn shows(&self, workload: &Workload) -> bool {
        let is_vm = workload.kind == WorkloadKind::KvmVm;
        let is_kind = match self.filter {
            Filter::All => true,
            Filter::Vms => is_vm,
            Filter::Containers => !is_vm,
        };
        let search = self.search.trim().to_lowercase();
        let is_found = workload.name.to_lowercase().contains(&search)
            || workload.vmid.to_string().starts_with(&search);
        is_kind && is_found
    }
}

pub fn kind_icon(kind: WorkloadKind) -> Icon {
    match kind {
        WorkloadKind::KvmVm => Icon::Monitor,
        WorkloadKind::LxcCt => Icon::Box,
        WorkloadKind::OciCompose => Icon::Boxes,
    }
}

pub fn kind_name(kind: WorkloadKind) -> &'static str {
    match kind {
        WorkloadKind::KvmVm => "KVM",
        WorkloadKind::LxcCt => "LXC",
        WorkloadKind::OciCompose => "OCI",
    }
}

pub fn status(ui: Ui<'_>, status: WorkloadStatus) -> (Tone, String) {
    match status {
        WorkloadStatus::Running => (Tone::Ok, say!(ui, "status-running")),
        WorkloadStatus::Stopped => (Tone::Neutral, say!(ui, "status-stopped")),
        WorkloadStatus::Paused => (Tone::Warn, say!(ui, "status-paused")),
        WorkloadStatus::Migrating => (Tone::Accent, say!(ui, "status-migrating")),
        WorkloadStatus::Isolated => (Tone::Err, say!(ui, "status-isolated")),
        WorkloadStatus::Starting => (Tone::Accent, say!(ui, "status-starting")),
        WorkloadStatus::Stopping => (Tone::Accent, say!(ui, "status-stopping")),
        WorkloadStatus::Error => (Tone::Err, say!(ui, "status-error")),
        WorkloadStatus::Unknown => (Tone::Warn, say!(ui, "status-unknown")),
    }
}

pub fn view(app: &App) -> View<'_> {
    // In a small window the page is scrolled, instead of hiding the details of a workload.
    let least = if app.is_drawer_open { 480.0 } else { 700.0 };
    responsive(move |size| {
        let page = view_page(app);
        if size.height >= least {
            return page;
        }
        let page = container(page)
            .height(least)
            .padding(Padding::ZERO.right(10));
        iced::widget::scrollable(page).into()
    })
    .into()
}

fn view_page(app: &App) -> View<'_> {
    let list = container(view_list(app)).width(Length::FillPortion(5));
    let detail = container(view_detail(app)).width(Length::FillPortion(6));
    let page = column![
        view_numbers(app),
        row![list, detail].spacing(14).height(Length::Fill),
    ]
    .spacing(14);
    // The running tasks take the place of the hosts.
    if app.is_drawer_open {
        return page.into();
    }
    page.push(view_hosts(app)).into()
}

fn number<'a>(
    ui: Ui<'a>,
    icon: Icon,
    name: String,
    value: String,
    detail: String,
    bar: View<'a>,
) -> View<'a> {
    let content = column![
        row![ui.icon(icon, 14.0, ui.tokens.accent), ui.small(name)]
            .spacing(7)
            .align_y(Alignment::Center),
        row![
            ui.number(value, 20.0),
            space::horizontal(),
            ui.small(detail)
        ]
        .spacing(8)
        .align_y(Alignment::End),
        bar,
    ]
    .spacing(5);
    ui.card(content)
        .padding(Padding::from([11, 14]))
        .height(82)
        .into()
}

fn view_numbers(app: &App) -> View<'_> {
    let ui = app.ui();
    let shown = || {
        app.data
            .workloads
            .all()
            .iter()
            .filter(|known| app.shows(&known.project_id))
    };
    let running = |is_vm: bool| {
        let of_kind = shown().filter(|known| (known.kind == WorkloadKind::KvmVm) == is_vm);
        of_kind
            .filter(|known| known.status == WorkloadStatus::Running)
            .count()
    };
    let (vms, containers) = (running(true), running(false));
    let running = share((vms + containers) as f64, shown().count() as f64);
    let workloads = number(
        ui,
        Icon::Activity,
        say!(ui, "kpi-workloads"),
        format!("{} / {}", vms + containers, shown().count()),
        format!("{vms} VM, {containers} CT"),
        // Everything runs, which is no reason for a warning.
        ui.bar_of(running, ui.tokens.accent, Length::Fill),
    );
    let nodes = app.data.nodes();
    // The sum of nothing is -0.0, which people would see as such.
    let cpu = nodes.iter().map(|node| node.cpu_usage_pct).sum::<f32>() + 0.0;
    let cpu = cpu / nodes.len().max(1) as f32;
    let cpu = number(
        ui,
        Icon::Cpu,
        say!(ui, "kpi-cpu"),
        format!("{cpu:.0}%"),
        say!(ui, "nodes-count", count = nodes.len()),
        ui.bar(cpu / 100.0, Length::Fill),
    );
    let used: u64 = nodes.iter().map(|node| node.memory_used_mib).sum();
    let total: u64 = nodes.iter().map(|node| node.memory_total_mib).sum();
    let memory = number(
        ui,
        Icon::MemoryStick,
        say!(ui, "kpi-memory"),
        mebibytes(used),
        format!("/ {}", mebibytes(total)),
        ui.bar(share(used as f64, total as f64), Length::Fill),
    );
    let pools = app.data.pools.all();
    let size: u64 = pools.iter().map(|pool| pool.total_bytes).sum();
    let free: u64 = pools.iter().map(|pool| pool.available_bytes).sum();
    let score = nodes.iter().map(|node| node.smart_health_pct).min();
    let score = score.map_or_else(|| "-".to_owned(), |score| format!("{score}%"));
    let storage = number(
        ui,
        Icon::HardDrive,
        say!(ui, "kpi-storage"),
        crate::ui::bytes(size.saturating_sub(free)),
        format!("/ {}   S.M.A.R.T. {score}", crate::ui::bytes(size)),
        ui.bar(
            share(size.saturating_sub(free) as f64, size as f64),
            Length::Fill,
        ),
    );
    row![workloads, cpu, memory, storage].spacing(14).into()
}

fn view_list(app: &App) -> View<'_> {
    let ui = app.ui();
    let state = &app.overview;
    let send = |message| app::Message::Overview(message);
    let filters = [
        (say!(ui, "filter-all"), Filter::All),
        ("VM".to_owned(), Filter::Vms),
        ("CT".to_owned(), Filter::Containers),
    ]
    .map(|(name, filter)| (name, filter == state.filter, send(Message::Filter(filter))));
    let search = ui.input(&say!(ui, "search"), &state.search, move |new| {
        send(Message::Search(new))
    });
    let head = row![
        ui.title(say!(ui, "workloads")),
        space::horizontal(),
        search.width(190),
        ui.pills(filters.into()),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let mut list = column![].spacing(4);
    let mut is_empty = true;
    for (project, workloads) in app.data.projects() {
        if !app.shows(project) {
            continue;
        }
        let shown: Vec<_> = workloads
            .into_iter()
            .filter(|known| state.shows(known))
            .collect();
        if shown.is_empty() {
            continue;
        }
        is_empty = false;
        let is_folded = state.folded.contains(project);
        let running = shown
            .iter()
            .filter(|known| known.status == WorkloadStatus::Running)
            .count();
        let icon = if is_folded {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        };
        let head = row![
            ui.icon(icon, 13.0, ui.tokens.muted),
            ui.icon(Icon::FolderKanban, 14.0, ui.tokens.accent),
            ui.name(project.to_owned()),
            ui.small(format!("{running} / {}", shown.len())),
        ]
        .spacing(7)
        .align_y(Alignment::Center);
        let head = mouse_area(
            container(head)
                .padding(Padding::from([5, 4]))
                .width(Length::Fill),
        )
        .on_press(send(Message::Fold(project.to_owned())))
        .interaction(iced::mouse::Interaction::Pointer);
        list = list.push(head);
        if !is_folded {
            for workload in shown {
                list = list.push(view_line(app, workload));
            }
        }
    }
    let content: View<'_> = if let Some(error) = &app.data.workloads.error {
        ui.notice(Icon::TriangleAlert, Tone::Err, error.clone())
    } else if is_empty && app.data.workloads.value.is_none() {
        ui.empty(Icon::Loader, say!(ui, "loading"))
    } else if is_empty {
        ui.empty(Icon::Server, say!(ui, "workloads-empty"))
    } else {
        ui.scroll(container(list).padding(Padding::ZERO.right(10)))
            .into()
    };
    ui.card(column![head, content].spacing(10))
        .height(Length::Fill)
        .into()
}

fn view_line<'a>(app: &'a App, workload: &'a Workload) -> View<'a> {
    let ui = app.ui();
    let (tone, name) = status(ui, workload.status);
    let is_running = workload.status == WorkloadStatus::Running;
    let is_template = workload.vm.as_ref().is_some_and(|vm| vm.template);
    let mut about = row![ui.name(workload.name.as_str())]
        .spacing(7)
        .align_y(Alignment::Center);
    if is_template {
        about = about.push(ui.badge(say!(ui, "template"), Tone::Neutral));
    } else if !matches!(
        workload.status,
        WorkloadStatus::Running | WorkloadStatus::Stopped
    ) {
        about = about.push(ui.badge(name, tone));
    }
    let detail = format!(
        "{} - {} - {}",
        workload.vmid,
        kind_name(workload.kind),
        workload.node
    );
    let usage = app
        .data
        .live
        .usage
        .get(&workload.vmid)
        .filter(|_| is_running);
    let memory = workload.memory.to_mib();
    let bars = |label: &'static str, load: Option<f32>, text: String| {
        row![
            ui.small(label).size(10).width(26),
            ui.bar(load.unwrap_or(0.0), 54),
            ui.mono(text).size(10.5).width(42),
        ]
        .spacing(5)
        .align_y(Alignment::Center)
    };
    let none = || "-".to_owned();
    let cpu = usage.map(|usage| usage.cpu_pct);
    let used = usage.map(|usage| share(usage.memory_mib as f64, memory as f64));
    let bars = column![
        bars(
            "CPU",
            cpu.map(|pct| pct / 100.0),
            cpu.map_or_else(none, |pct| format!("{pct:.0}%"))
        ),
        bars(
            "RAM",
            used,
            used.map_or_else(none, |used| format!("{:.0}%", used * 100.0))
        ),
    ]
    .spacing(3);
    let mut line = row![
        ui.dot(ui.tone(tone)),
        ui.icon(kind_icon(workload.kind), 16.0, ui.tokens.secondary),
        column![about, ui.small(detail)]
            .spacing(2)
            .width(Length::Fill),
        bars,
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    if app.can_operate() && !is_template {
        let console = is_running.then(|| app::Message::Open(first_console(workload)));
        line = line.push(ui.icon_button(Icon::Terminal, say!(ui, "console"), console));
        line = line.push(match workload.status {
            WorkloadStatus::Stopped | WorkloadStatus::Error => {
                ui.icon_button(Icon::Play, say!(ui, "start"), Some(start(ui, workload)))
            }
            WorkloadStatus::Running => {
                let stop = app::Message::Ask(Dialog::Stop(workload.vmid));
                ui.icon_button(Icon::Power, say!(ui, "stop"), Some(stop))
            }
            _ => ui.icon_button(Icon::Power, say!(ui, "stop"), None),
        });
    } else if app.can_operate() {
        // As wide as the two buttons.
        line = line.push(space::horizontal().width(68));
    }
    let is_selected = app.selected == Some(workload.vmid);
    ui.choice(line, is_selected, app::Message::Select(workload.vmid))
        .into()
}

/// A screen for machines, and a shell for containers.
pub fn first_console(workload: &Workload) -> Target {
    match workload.kind {
        WorkloadKind::KvmVm => Target::Screen(workload.vmid),
        _ => Target::Terminal(workload.vmid, None),
    }
}

pub fn start(ui: Ui<'_>, workload: &Workload) -> app::Message {
    let title = say!(ui, "job-start", name = workload.name);
    plain(title, workload, "start")
}

/// A request without values.
fn plain(title: String, workload: &Workload, verb: &str) -> app::Message {
    let path = ["workloads", &workload.vmid.to_string(), verb];
    let request = ApiRequest::new(Method::POST, &path);
    app::Message::Run(Operation::new(title, Call::Plain(request)))
}

fn view_detail(app: &App) -> View<'_> {
    let ui = app.ui();
    let Some(workload) = app.selected.and_then(|vmid| app.data.workload(vmid)) else {
        let hint = ui.empty(Icon::MousePointer2, say!(ui, "select-workload"));
        return ui
            .card(container(hint).center_y(Length::Fill))
            .height(Length::Fill)
            .into();
    };
    let details = app
        .details
        .as_ref()
        .filter(|(vmid, _)| *vmid == workload.vmid);
    let details = details.map(|(_, details)| details);
    let (tone, status) = status(ui, workload.status);
    let mut head = row![
        ui.icon(kind_icon(workload.kind), 20.0, ui.tokens.accent),
        column![
            ui.title(workload.name.as_str()).size(17),
            ui.small(format!(
                "{} - {} - {} - {}",
                workload.vmid,
                kind_name(workload.kind),
                workload.project_id,
                workload.node
            )),
        ]
        .spacing(2),
        space::horizontal(),
        ui.badge(status, tone),
    ]
    .spacing(11)
    .align_y(Alignment::Center);
    if let Some(migration) = &workload.migration {
        head = head.push(ui.badge(format!("-> {}", migration.to), Tone::Accent));
    }
    let tabs = [
        (say!(ui, "detail-hardware"), Tab::Hardware),
        (say!(ui, "detail-graphs"), Tab::Graphs),
        (say!(ui, "detail-snapshots"), Tab::Snapshots),
        (say!(ui, "detail-backups"), Tab::Backups),
        (say!(ui, "detail-audit"), Tab::Audit),
    ]
    .map(|(name, tab)| {
        let message = app::Message::Overview(Message::Tab(tab));
        (name, tab == app.overview.tab, message)
    });
    let content = match app.overview.tab {
        Tab::Hardware => view_hardware(app, workload, details),
        Tab::Graphs => past::view_workload(app, workload.vmid),
        Tab::Snapshots => view_snapshots(app, workload, details),
        Tab::Backups => view_backups(app, workload, details),
        Tab::Audit => view_audit(ui, details),
    };
    let mut body = column![head].spacing(12);
    if app.can_operate() {
        body = body.push(view_actions(app, workload, details));
    }
    body = body
        .push(ui.pills(tabs.into()))
        .push(ui.scroll(container(content).padding(Padding::ZERO.right(10))));
    ui.card(body).height(Length::Fill).into()
}

fn view_actions<'a>(
    app: &'a App,
    workload: &'a Workload,
    details: Option<&'a Details>,
) -> View<'a> {
    let ui = app.ui();
    let vmid = workload.vmid;
    let is_vm = workload.kind == WorkloadKind::KvmVm;
    let is_running = workload.status == WorkloadStatus::Running;
    let is_stopped = matches!(
        workload.status,
        WorkloadStatus::Stopped | WorkloadStatus::Error
    );
    let is_template = workload.vm.as_ref().is_some_and(|vm| vm.template);
    let ask = |dialog| app::Message::Ask(dialog);
    let button = |icon, label, is_possible: bool, message| {
        ui.button(
            Some(icon),
            label,
            Kind::Secondary,
            is_possible.then_some(message),
        )
    };
    let mut consoles = row![].spacing(7);
    if is_vm {
        let addresses = details
            .map(|details| details.addresses.as_slice())
            .unwrap_or_default();
        let host = addresses
            .iter()
            .find(|address| address.contains('.'))
            .cloned();
        let host = host.or_else(|| workload.ip_address.clone());
        let desktop = ask(Dialog::Desktop(Some(vmid), host));
        let screen = app::Message::Open(Target::Screen(vmid));
        let serial = app::Message::Open(Target::Terminal(vmid, None));
        consoles = consoles
            .push(button(
                Icon::Monitor,
                say!(ui, "console-screen"),
                is_running,
                screen,
            ))
            .push(button(
                Icon::ExternalLink,
                "IronRDP".to_owned(),
                is_running,
                desktop,
            ))
            .push(button(
                Icon::Terminal,
                say!(ui, "console-serial"),
                is_running,
                serial,
            ));
    } else {
        let shell = app::Message::Open(Target::Terminal(vmid, None));
        consoles = consoles.push(button(
            Icon::Terminal,
            say!(ui, "console-shell"),
            is_running,
            shell,
        ));
        let services = details
            .map(|details| details.services.as_slice())
            .unwrap_or_default();
        for service in services.iter().take(4) {
            let target = Target::Terminal(vmid, Some(service.name.clone()));
            let is_up = service.state == "running";
            let message = app::Message::Open(target);
            consoles = consoles.push(button(
                Icon::Container,
                service.name.clone(),
                is_up,
                message,
            ));
        }
    }
    let mut first = row![].spacing(7);
    if is_template {
        let clone = ask(Dialog::Clone(vmid));
        first = first.push(ui.primary(Icon::Copy, say!(ui, "clone"), clone));
    } else {
        first = first.push(if is_running {
            button(Icon::Power, say!(ui, "stop"), true, ask(Dialog::Stop(vmid)))
        } else {
            button(
                Icon::Play,
                say!(ui, "start"),
                is_stopped,
                start(ui, workload),
            )
        });
        first = first
            .push(button(
                Icon::RotateCcw,
                say!(ui, "reboot"),
                is_running,
                reboot(ui, workload),
            ))
            .push(button(
                Icon::Camera,
                say!(ui, "snapshot"),
                workload.status != WorkloadStatus::Isolated,
                ask(Dialog::Snapshot(vmid)),
            ))
            .push(button(
                Icon::Archive,
                say!(ui, "back-up"),
                true,
                ask(Dialog::BackUp(vmid)),
            ));
    }
    if workload.stack.is_some() {
        let update = ask(Dialog::UpdateStack(vmid));
        first = first.push(button(
            Icon::RefreshCw,
            say!(ui, "app-update"),
            is_running,
            update,
        ));
    }
    if is_vm && !is_template {
        let is_isolated = workload.status == WorkloadStatus::Isolated;
        first = first.push(if is_isolated {
            let title = say!(ui, "job-unisolate", name = workload.name);
            let message = plain(title, workload, "unisolate");
            button(Icon::LockOpen, say!(ui, "unisolate"), true, message)
        } else {
            let isolate = is_running.then(|| ask(Dialog::Isolate(vmid)));
            ui.button(
                Some(Icon::ShieldAlert),
                say!(ui, "isolate"),
                Kind::Danger,
                isolate,
            )
        });
    }
    let mut second = row![].spacing(7);
    if is_vm && !is_template {
        second = second
            .push(button(
                Icon::LifeBuoy,
                say!(ui, "rescue"),
                is_stopped,
                ask(Dialog::Rescue(vmid)),
            ))
            .push(button(
                Icon::Layers,
                say!(ui, "to-template"),
                is_stopped,
                ask(Dialog::Template(vmid)),
            ));
    }
    if !is_template {
        let migrate = ask(Dialog::Migrate(vmid, None));
        let can_move = app.data.nodes().len() > 1 && workload.migration.is_none();
        second = second
            .push(button(
                Icon::ArrowRightLeft,
                say!(ui, "migrate"),
                can_move,
                migrate,
            ))
            .push(button(
                Icon::Settings,
                say!(ui, "policy"),
                true,
                ask(Dialog::Policy(vmid)),
            ));
    }
    let delete = is_stopped.then(|| ask(Dialog::Delete(vmid)));
    second = second.push(ui.button(Some(Icon::Trash2), say!(ui, "delete"), Kind::Danger, delete));
    column![consoles.wrap(), first.wrap(), second.wrap()]
        .spacing(7)
        .into()
}

/// There is no single request for it, so that the guest really ends its work in between.
fn reboot(ui: Ui<'_>, workload: &Workload) -> app::Message {
    let title = say!(ui, "job-reboot", name = workload.name);
    let path = ["workloads", &workload.vmid.to_string(), "start"];
    let start = Call::Plain(ApiRequest::new(Method::POST, &path));
    let stop = Call::Guarded(Guarded::stop(workload, false));
    app::Message::Run(Operation::new(title, stop).then(start))
}

fn view_hardware<'a>(
    app: &'a App,
    workload: &'a Workload,
    details: Option<&'a Details>,
) -> View<'a> {
    let ui = app.ui();
    let vmid = workload.vmid;
    let is_running = workload.status == WorkloadStatus::Running;
    let memory = mebibytes(workload.memory.to_mib());
    let mut facts = vec![
        (say!(ui, "vcpus"), workload.vcpus.to_string()),
        (say!(ui, "memory"), memory),
    ];
    if let Some(usage) = app.data.live.usage.get(&vmid).filter(|_| is_running) {
        let used = format!("{:.1}% CPU, {}", usage.cpu_pct, mebibytes(usage.memory_mib));
        facts.push((say!(ui, "usage"), used));
    }
    let addresses = details
        .map(|details| details.addresses.join(", "))
        .unwrap_or_default();
    let address = if addresses.is_empty() {
        workload.ip_address.clone().unwrap_or_default()
    } else {
        addresses
    };
    if !address.is_empty() {
        facts.push((say!(ui, "addresses"), address));
    }
    if let Some(name) = &workload.tailscale_dns {
        facts.push(("Tailscale".to_owned(), name.clone()));
    }
    let yes_or_no = |is_on: bool| {
        if is_on {
            say!(ui, "yes")
        } else {
            say!(ui, "no")
        }
    };
    if let Some(policy) = details.and_then(|details| details.policy.as_ref()) {
        facts.push((
            say!(ui, "high-availability"),
            yes_or_no(policy.high_availability),
        ));
        facts.push((say!(ui, "autostart"), yes_or_no(policy.autostart)));
    }
    if workload.shielded_vtpm {
        facts.push(("vTPM 2.0".to_owned(), say!(ui, "yes")));
    }

    let mut devices = Vec::new();
    let operate = app.can_operate();
    if let Some(vm) = &workload.vm {
        for disk in &vm.disks {
            let detail = format!("{} GB - {}", disk.size_gib, disk.pool);
            let mut right = Vec::new();
            if operate {
                let message = app::Message::Ask(Dialog::MoveDisk(vmid, disk.id.clone()));
                right.push(ui.icon_button(
                    Icon::ArrowRightLeft,
                    say!(ui, "move-disk"),
                    Some(message),
                ));
                let message = app::Message::Ask(Dialog::Detach(vmid, disk.id.clone(), true));
                right.push(ui.icon_button(Icon::Trash2, say!(ui, "detach"), Some(message)));
            }
            devices.push(ui.entry(
                Icon::HardDrive,
                Tone::Neutral,
                disk.id.clone(),
                detail,
                right,
            ));
        }
        for nic in &vm.nics {
            let detail = format!("{} - {}", describe_network(ui, &nic.network), nic.mac);
            let right = detach(app, vmid, &nic.id);
            devices.push(ui.entry(Icon::Network, Tone::Neutral, nic.id.clone(), detail, right));
        }
        for pci in &vm.pci_devices {
            let right = detach(app, vmid, &pci.id);
            let detail = format!("PCI {}", pci.address);
            devices.push(ui.entry(
                Icon::CircuitBoard,
                Tone::Neutral,
                pci.id.clone(),
                detail,
                right,
            ));
        }
        for usb in &vm.usb_devices {
            let right = detach(app, vmid, &usb.id);
            let detail = format!("USB {:04x}:{:04x}", usb.vendor_id, usb.product_id);
            devices.push(ui.entry(Icon::Usb, Tone::Neutral, usb.id.clone(), detail, right));
        }
    }
    if let Some(container) = &workload.container {
        let disk = &container.disk;
        let detail = format!("{} GB - {}", disk.size_gib, disk.pool);
        let name = container.template.clone();
        devices.push(ui.entry(Icon::HardDrive, Tone::Neutral, name, detail, vec![]));
        for nic in &container.nics {
            let vlan = nic
                .vlan
                .map_or_else(String::new, |vlan| format!(" VLAN {vlan}"));
            let detail = format!("{}{vlan} - {}", nic.bridge, nic.mac);
            devices.push(ui.entry(Icon::Network, Tone::Neutral, nic.id.clone(), detail, vec![]));
        }
    }
    for service in details
        .map(|details| details.services.as_slice())
        .unwrap_or_default()
    {
        let is_up = service.state == "running";
        let tone = if is_up { Tone::Ok } else { Tone::Warn };
        let state = service
            .error
            .clone()
            .unwrap_or_else(|| service.state.clone());
        let detail = format!("{} - {} {}", service.image, state, service.ports.join(" "));
        devices.push(ui.entry(Icon::Container, tone, service.name.clone(), detail, vec![]));
    }

    let mut actions = row![].spacing(7);
    if operate && workload.vm.is_some() {
        let add = app::Message::Ask(Dialog::Attach(vmid));
        actions = actions.push(ui.secondary(Icon::Plus, say!(ui, "attach"), add));
        let is_dynamic = workload
            .vm
            .as_ref()
            .is_some_and(|vm| vm.dynamic_memory.is_some());
        if is_dynamic {
            let resize = app::Message::Ask(Dialog::Memory(vmid));
            actions =
                actions.push(ui.secondary(Icon::MemoryStick, say!(ui, "resize-memory"), resize));
        }
    } else if operate {
        let limits = app::Message::Ask(Dialog::Limits(vmid));
        actions = actions.push(ui.secondary(Icon::Gauge, say!(ui, "limits"), limits));
    }
    column![ui.facts(facts), actions, ui.list(devices)]
        .spacing(12)
        .into()
}

fn detach<'a>(app: &'a App, vmid: u32, device: &str) -> Vec<View<'a>> {
    let ui = app.ui();
    if !app.can_operate() {
        return Vec::new();
    }
    let message = app::Message::Ask(Dialog::Detach(vmid, device.to_owned(), false));
    vec![ui.icon_button(Icon::Trash2, say!(ui, "detach"), Some(message))]
}

pub fn describe_network(ui: Ui<'_>, network: &NicNetwork) -> String {
    match network {
        NicNetwork::User => say!(ui, "network-user"),
        NicNetwork::Isolated => say!(ui, "network-isolated"),
        NicNetwork::Bridge { bridge, vlan: None } => bridge.clone(),
        NicNetwork::Bridge {
            bridge,
            vlan: Some(vlan),
        } => format!("{bridge} VLAN {vlan}"),
    }
}

/// Stay in the storage pools of the disks.
fn view_snapshots<'a>(
    app: &'a App,
    workload: &'a Workload,
    details: Option<&'a Details>,
) -> View<'a> {
    let ui = app.ui();
    let Some(details) = details else {
        return ui.empty(Icon::Loader, say!(ui, "loading"));
    };
    let mut page = column![].spacing(12);
    let known = details.snapshots.as_ref();
    if let Some(name) = known.and_then(|known| known.restoring.as_ref()) {
        let note = say!(ui, "snapshot-restoring", name = name);
        page = page.push(ui.notice(Icon::TriangleAlert, Tone::Warn, note));
    }
    let entries: Vec<_> = details
        .snapshots()
        .map(|snapshot| view_snapshot(app, workload, snapshot))
        .collect();
    if entries.is_empty() {
        return page
            .push(ui.empty(Icon::Camera, say!(ui, "snapshots-empty")))
            .into();
    }
    page.push(ui.list(entries)).into()
}

fn view_snapshot<'a>(app: &'a App, workload: &Workload, snapshot: &'a Snapshot) -> View<'a> {
    let ui = app.ui();
    let is_ready = snapshot.state == SnapshotState::Ready;
    let (tone, badge, hint) = match snapshot.content {
        _ if !is_ready => (
            Tone::Err,
            say!(ui, "snapshot-incomplete"),
            say!(ui, "snapshot-incomplete-hint"),
        ),
        SnapshotContent::Stopped => (
            Tone::Ok,
            say!(ui, "snapshot-stopped"),
            say!(ui, "snapshot-stopped-hint"),
        ),
        SnapshotContent::FileSystems => (
            Tone::Ok,
            say!(ui, "snapshot-files"),
            say!(ui, "snapshot-files-hint"),
        ),
        SnapshotContent::PowerLoss => (
            Tone::Neutral,
            say!(ui, "snapshot-power-loss"),
            say!(ui, "snapshot-power-loss-hint"),
        ),
    };
    let mut right = vec![ui.with_hint(ui.badge(badge, tone), hint)];
    if app.can_operate() {
        let is_stopped = matches!(
            workload.status,
            WorkloadStatus::Stopped | WorkloadStatus::Error
        );
        let ask = |dialog: fn(u32, String) -> Dialog| {
            app::Message::Ask(dialog(workload.vmid, snapshot.name.clone()))
        };
        let restore = (is_ready && is_stopped).then(|| ask(Dialog::RestoreSnapshot));
        let hint = if is_stopped {
            say!(ui, "snapshot-restore")
        } else {
            say!(ui, "snapshot-restore-stopped")
        };
        right.push(ui.icon_button(Icon::RotateCcw, hint, restore));
        let delete = Some(ask(Dialog::DeleteSnapshot));
        right.push(ui.icon_button(Icon::Trash2, say!(ui, "delete"), delete));
    }
    let taken = local_time(&snapshot.created_at.to_rfc3339());
    let mut detail = format!("{taken} - {}", snapshot.created_by);
    if !snapshot.description.is_empty() {
        detail = format!("{} - {detail}", snapshot.description);
    }
    let name = snapshot.name.clone();
    ui.entry(Icon::Camera, Tone::Neutral, name, detail, right)
}

/// Restore points in the repositories.
fn view_backups<'a>(
    app: &'a App,
    workload: &'a Workload,
    details: Option<&'a Details>,
) -> View<'a> {
    let ui = app.ui();
    let Some(details) = details else {
        return ui.empty(Icon::Loader, say!(ui, "loading"));
    };
    let mut entries = Vec::new();
    for (repository, stored) in &details.backups {
        for point in stored.points.iter().rev() {
            let backup = BackupRef {
                repository: repository.clone(),
                workload: stored.workload_id,
                point: point.id,
            };
            entries.push(super::backup::point(
                app,
                backup,
                point,
                &workload.name,
                workload.vmid,
            ));
        }
    }
    if entries.is_empty() {
        return ui.empty(Icon::Archive, say!(ui, "restore-points-empty"));
    }
    ui.list(entries)
}

fn view_audit<'a>(ui: Ui<'a>, details: Option<&'a Details>) -> View<'a> {
    let Some(details) = details else {
        return ui.empty(Icon::Loader, say!(ui, "loading"));
    };
    if details.audit.is_empty() {
        return ui.empty(Icon::History, say!(ui, "audit-empty"));
    }
    // Every change is also recorded before it begins.
    let finished = details
        .audit
        .iter()
        .filter(|record| record.outcome != "intent");
    let entries = finished.take(100).map(|record| {
        let mut right = Vec::new();
        if record.via_mcp {
            right.push(ui.badge("MCP", Tone::Accent));
        }
        if record.jit_approved {
            right.push(ui.badge("JIT", Tone::Warn));
        }
        let is_ok = record.outcome == "succeeded";
        let tone = if is_ok { Tone::Neutral } else { Tone::Err };
        right.push(ui.badge(record.outcome.as_str(), tone));
        let detail = format!("{} - {}", record.actor, local_time(&record.timestamp_utc));
        ui.entry(Icon::History, tone, record.action.clone(), detail, right)
    });
    ui.list(entries.collect())
}

fn view_hosts(app: &App) -> View<'_> {
    let ui = app.ui();
    let graphs = past::view_hosts(app);
    let graphs = ui
        .card(graphs)
        .height(Length::Fill)
        .width(Length::FillPortion(5));

    let nodes = app
        .data
        .cluster
        .value
        .as_ref()
        .map(|cluster| cluster.nodes.as_slice());
    let cards = nodes
        .unwrap_or_default()
        .iter()
        .map(|node| view_node(app, node));
    let cards = iced::widget::scrollable(row(cards).spacing(12).height(Length::Fill))
        .direction(iced::widget::scrollable::Direction::Horizontal(
            iced::widget::scrollable::Scrollbar::new()
                .width(4)
                .scroller_width(4),
        ))
        .height(Length::Fill);
    row![graphs, container(cards).width(Length::FillPortion(6))]
        .spacing(14)
        .height(212)
        .into()
}

fn view_node<'a>(app: &'a App, node: &'a NodeOverview) -> View<'a> {
    let ui = app.ui();
    let known = &node.node;
    // The latest numbers arrive faster than the overview.
    let live = app
        .data
        .nodes()
        .iter()
        .find(|live| live.name == known.name)
        .unwrap_or(known);
    let (tone, state) = match (node.online, node.standby, known.maintenance_mode) {
        (_, true, _) => (Tone::Accent, say!(ui, "node-standby")),
        (false, ..) => (Tone::Err, say!(ui, "node-offline")),
        (true, _, true) => (Tone::Warn, say!(ui, "node-maintenance")),
        _ => (Tone::Ok, say!(ui, "node-online")),
    };
    let head = row![
        ui.dot(ui.tone(tone)),
        ui.name(known.name.as_str()),
        space::horizontal(),
        ui.badge(state, tone),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let load = |name: &'static str, load: f32, text: String| {
        row![
            ui.small(name).width(30),
            ui.bar(load, Length::Fill),
            ui.mono(text).size(11).width(42),
        ]
        .spacing(7)
        .align_y(Alignment::Center)
    };
    let used = share(live.memory_used_mib as f64, live.memory_total_mib as f64);
    let price = app
        .data
        .energy
        .value
        .as_ref()
        .and_then(|energy| energy.price.as_ref());
    let mut power = node.watts.map_or_else(
        || say!(ui, "watts-unknown"),
        |watts| format!("{watts:.0} W"),
    );
    if let (Some(watts), Some(price)) = (node.watts, price) {
        // What a month would cost if it went on like this.
        let cost = f64::from(watts) * 24.0 * 30.0 / 1000.0 * price.per_kwh;
        let month = say!(
            ui,
            "per-month",
            cost = format!("{cost:.0} {}", price.currency)
        );
        power = format!("{power} - {month}");
    }
    let mut foot = row![
        ui.icon(Icon::Zap, 12.0, ui.tokens.muted),
        ui.small(power),
        space::horizontal(),
    ]
    .spacing(5)
    .align_y(Alignment::Center);
    if app.is_admin() {
        let name = known.name.clone();
        let test = app::Message::Ask(Dialog::Benchmark(name.clone()));
        foot = foot.push(ui.icon_button(Icon::Gauge, say!(ui, "benchmark"), Some(test)));
        let enter = !known.maintenance_mode;
        let hint = if enter {
            say!(ui, "maintenance-enter")
        } else {
            say!(ui, "maintenance-leave")
        };
        let message = if enter {
            app::Message::Ask(Dialog::Maintenance(name))
        } else {
            maintenance(ui, &known.name, false)
        };
        foot = foot.push(ui.icon_button(Icon::Wrench, hint, Some(message)));
    }
    let count = say!(ui, "node-workloads", count = node.workloads);
    let content = column![
        head,
        ui.small(format!("{count} - S.M.A.R.T. {}%", live.smart_health_pct)),
        load(
            "CPU",
            live.cpu_usage_pct / 100.0,
            format!("{:.0}%", live.cpu_usage_pct)
        ),
        load("RAM", used, format!("{:.0}%", used * 100.0)),
        space::vertical(),
        foot,
    ]
    .spacing(8);
    container(content)
        .padding(14)
        .width(290)
        .height(Length::Fill)
        .style(move |_| framed(ui.tokens.surface, ui.tokens.border, 12.0))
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
