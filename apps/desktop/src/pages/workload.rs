//! One workload: how it is doing, what it consists of, and everything that can be done with it.

use iced::widget::{column, container, responsive, row, space};
use iced::{Alignment, Color, Length, Padding};
use whiter_client::{ApiRequest, BackupRef, Guarded, Method};
use whiter_core::{
    NicNetwork, ROOT_DISK, Snapshot, SnapshotContent, SnapshotState, Workload, WorkloadKind,
    WorkloadStatus,
};

use super::network::failure;
use crate::app::{self, App, Menu, Page};
use crate::consoles::Target;
use crate::data::Details;
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::shell::{menu_danger, menu_item, menu_line, more, page_head};
use crate::ui::{GAP, Kind, Tone, Ui, View, joined, local_time};
use crate::work::{Call, Operation};
use crate::{past, say, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Summary,
    Snapshots,
    Backups,
    Audit,
}

pub fn kind_icon(kind: WorkloadKind) -> Icon {
    match kind {
        WorkloadKind::KvmVm => Icon::Monitor,
        WorkloadKind::LxcCt => Icon::Container,
        WorkloadKind::OciCompose => Icon::Layers,
    }
}

pub fn kind_name(kind: WorkloadKind) -> &'static str {
    match kind {
        WorkloadKind::KvmVm => "KVM",
        WorkloadKind::LxcCt => "LXC",
        WorkloadKind::OciCompose => "OCI",
    }
}

/// What it does, or that it only is a template.
pub fn status(ui: Ui<'_>, workload: &Workload) -> (Tone, String) {
    if is_template(workload) {
        return (Tone::Neutral, say!(ui, "template"));
    }
    status_name(ui, workload.status)
}

fn status_name(ui: Ui<'_>, status: WorkloadStatus) -> (Tone, String) {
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

pub fn is_template(workload: &Workload) -> bool {
    workload.vm.as_ref().is_some_and(|vm| vm.template)
}

/// Whether it uses the processor and the memory of its host.
pub fn is_up(workload: &Workload) -> bool {
    matches!(
        workload.status,
        WorkloadStatus::Running | WorkloadStatus::Isolated | WorkloadStatus::Migrating
    )
}

pub fn is_down(workload: &Workload) -> bool {
    matches!(
        workload.status,
        WorkloadStatus::Stopped | WorkloadStatus::Error
    )
}

/// Between 0 and 1. The server counts every processor on its own.
pub fn cpu_share(app: &App, workload: &Workload) -> Option<f32> {
    let usage = app.data.live.usage.get(&workload.vmid);
    let usage = usage.filter(|_| is_up(workload))?;
    Some(usage.cpu_pct / 100.0 / f32::from(workload.vcpus.max(1)))
}

/// In mebibytes.
pub fn used_memory(app: &App, workload: &Workload) -> Option<u64> {
    let usage = app.data.live.usage.get(&workload.vmid);
    usage
        .filter(|_| is_up(workload))
        .map(|usage| usage.memory_mib)
}

/// The most useful one is the first.
pub fn addresses(app: &App, workload: &Workload) -> Vec<String> {
    let vmid = workload.vmid;
    let details = app.details.iter().filter(|(known, _)| *known == vmid);
    let mut all: Vec<String> = details
        .flat_map(|(_, details)| details.addresses.clone())
        .collect();
    all.extend(workload.ip_address.clone());
    let leases = app.data.networks.all().iter().flat_map(|one| &one.leases);
    let leases = leases.filter(|lease| lease.vmid == vmid);
    all.extend(leases.map(|lease| lease.address.to_string()));
    let mut known = std::collections::HashSet::new();
    all.retain(|address| known.insert(address.clone()));
    all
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

/// There is no single request for it, so that the guest really ends its work in between.
fn reboot(ui: Ui<'_>, workload: &Workload) -> app::Message {
    let title = say!(ui, "job-reboot", name = workload.name);
    let path = ["workloads", &workload.vmid.to_string(), "start"];
    let start = Call::Plain(ApiRequest::new(Method::POST, &path));
    let stop = Call::Guarded(Guarded::stop(workload, false));
    app::Message::Run(Operation::new(title, stop).then(start))
}

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let Some(workload) = app.selected.and_then(|vmid| app.data.workload(vmid)) else {
        // Someone else may have deleted it.
        let hint = if app.data.workloads.value.is_some() {
            say!(ui, "workload-gone")
        } else {
            say!(ui, "loading")
        };
        return ui.empty(Icon::Server, hint);
    };
    let details = app.details.as_ref();
    let details = details.filter(|(vmid, _)| *vmid == workload.vmid);
    let details = details.map(|(_, details)| details);
    let (tone, state) = status(ui, workload);
    let place = match &workload.migration {
        Some(migration) => format!("{} → {}", workload.node, migration.to),
        None => workload.node.clone(),
    };
    let about = joined([
        &workload.vmid.to_string(),
        kind_name(workload.kind),
        &workload.project_id,
        &place,
    ]);
    let about = row![ui.state(tone, state), ui.body(about).color(ui.tokens.muted)]
        .spacing(12)
        .align_y(Alignment::Center);
    let actions = view_actions(app, workload);
    let head = page_head(app, workload.name.clone(), Some(about.into()), actions);
    let tabs = [
        (say!(ui, "detail-summary"), Tab::Summary),
        (say!(ui, "detail-snapshots"), Tab::Snapshots),
        (say!(ui, "detail-backups"), Tab::Backups),
        (say!(ui, "detail-audit"), Tab::Audit),
    ]
    .map(|(name, tab)| (name, tab == app.tab, app::Message::Tab(tab)));
    let content = match app.tab {
        Tab::Summary => view_summary(app, workload, details),
        Tab::Snapshots => in_card(ui, view_snapshots(app, workload, details)),
        Tab::Backups => in_card(ui, view_backups(app, workload, details)),
        Tab::Audit => in_card(ui, view_audit(ui, details)),
    };
    column![head, ui.tabs(tabs.into()), content]
        .spacing(20)
        .into()
}

fn in_card<'a>(ui: Ui<'a>, content: View<'a>) -> View<'a> {
    let inset = Padding::from([4, 16]);
    let content = ui.card(content).padding(inset);
    ui.page(content)
}

/// One of them is the most likely. The menu has the others.
fn view_actions<'a>(app: &'a App, workload: &'a Workload) -> Vec<View<'a>> {
    let ui = app.ui();
    if !app.can_operate() {
        return Vec::new();
    }
    let vmid = workload.vmid;
    let ask = app::Message::Ask;
    let mut actions = Vec::new();
    if is_template(workload) {
        let clone = ask(Dialog::Clone(vmid, None));
        actions.push(ui.primary(Icon::Copy, say!(ui, "clone"), clone));
    } else if workload.status == WorkloadStatus::Isolated {
        let message = unisolate(ui, workload);
        actions.push(ui.primary(Icon::LockOpen, say!(ui, "unisolate"), message));
    } else if is_down(workload) {
        actions.push(ui.primary(Icon::Play, say!(ui, "start"), start(ui, workload)));
    } else {
        let is_running = workload.status == WorkloadStatus::Running;
        let console = is_running.then(|| app::Message::Open(first_console(workload)));
        let name = say!(ui, "console");
        actions.push(ui.button(Some(Icon::Terminal), name, Kind::Primary, console));
        let stop = is_running.then(|| ask(Dialog::Stop(vmid)));
        let name = say!(ui, "stop");
        actions.push(ui.button(Some(Icon::Power), name, Kind::Secondary, stop));
    }
    actions.push(view_menu(app, workload, Kind::Secondary));
    actions
}

fn unisolate(ui: Ui<'_>, workload: &Workload) -> app::Message {
    let title = say!(ui, "job-unisolate", name = workload.name);
    plain(title, workload, "unisolate")
}

/// Everything that is possible right now.
pub fn view_menu<'a>(app: &'a App, workload: &'a Workload, kind: Kind) -> View<'a> {
    more(app, Menu::Workload(workload.vmid), kind, || {
        let mut groups = vec![view_places(app, workload)];
        if app.can_operate() {
            groups.extend([
                view_consoles(app, workload),
                view_changes(app, workload),
                view_dangers(app, workload),
            ]);
        }
        let mut items = Vec::new();
        for group in groups.into_iter().filter(|group| !group.is_empty()) {
            if !items.is_empty() {
                items.push(menu_line(app.ui()));
            }
            items.extend(group);
        }
        items
    })
}

fn view_places<'a>(app: &'a App, workload: &'a Workload) -> Vec<View<'a>> {
    let ui = app.ui();
    if app.page == Page::Workload {
        return Vec::new();
    }
    let show = app::Message::Select(workload.vmid);
    vec![menu_item(ui, Icon::Info, say!(ui, "details"), show)]
}

fn view_consoles<'a>(app: &'a App, workload: &'a Workload) -> Vec<View<'a>> {
    let ui = app.ui();
    let vmid = workload.vmid;
    if workload.status != WorkloadStatus::Running {
        return Vec::new();
    }
    let open = app::Message::Open;
    let shell = open(Target::Terminal(vmid, None));
    if workload.kind == WorkloadKind::KvmVm {
        let all = addresses(app, workload);
        let host = all.into_iter().find(|address| address.contains('.'));
        let desktop = app::Message::Ask(Dialog::Desktop(Some(vmid), host));
        let screen = open(Target::Screen(vmid));
        return vec![
            menu_item(ui, Icon::Monitor, say!(ui, "console-screen"), screen),
            menu_item(ui, Icon::ExternalLink, "IronRDP".to_owned(), desktop),
            menu_item(ui, Icon::Terminal, say!(ui, "console-serial"), shell),
        ];
    }
    let mut items = vec![menu_item(
        ui,
        Icon::Terminal,
        say!(ui, "console-shell"),
        shell,
    )];
    let details = app.details.iter().filter(|(known, _)| *known == vmid);
    let services = details.flat_map(|(_, details)| &details.services);
    let services = services.filter(|service| service.state == "running");
    items.extend(services.take(6).map(|service| {
        let shell = open(Target::Terminal(vmid, Some(service.name.clone())));
        menu_item(ui, Icon::Container, service.name.clone(), shell)
    }));
    items
}

fn view_changes<'a>(app: &'a App, workload: &'a Workload) -> Vec<View<'a>> {
    let ui = app.ui();
    let vmid = workload.vmid;
    let ask = app::Message::Ask;
    let is_running = workload.status == WorkloadStatus::Running;
    let mut items = Vec::new();
    let mut add = |is_possible: bool, icon, name, message| {
        if is_possible {
            items.push(menu_item(ui, icon, name, message));
        }
    };
    if is_template(workload) {
        add(
            true,
            Icon::Copy,
            say!(ui, "clone"),
            ask(Dialog::Clone(vmid, None)),
        );
        return items;
    }
    let is_vm = workload.kind == WorkloadKind::KvmVm;
    let is_stopped = is_down(workload);
    let play = start(ui, workload);
    add(is_stopped, Icon::Play, say!(ui, "start"), play);
    let stop = ask(Dialog::Stop(vmid));
    add(is_running, Icon::Power, say!(ui, "stop"), stop);
    let again = reboot(ui, workload);
    add(is_running, Icon::RotateCcw, say!(ui, "reboot"), again);
    let can_save = workload.status != WorkloadStatus::Isolated;
    let snapshot = ask(Dialog::Snapshot(vmid));
    add(can_save, Icon::Camera, say!(ui, "snapshot"), snapshot);
    let back_up = ask(Dialog::BackUp(vmid));
    add(true, Icon::Archive, say!(ui, "back-up"), back_up);
    let clone = ask(Dialog::Clone(vmid, None));
    add(is_stopped, Icon::Copy, say!(ui, "clone"), clone);
    let update = ask(Dialog::UpdateStack(vmid));
    let has_update = is_running && workload.stack.is_some();
    add(has_update, Icon::RefreshCw, say!(ui, "app-update"), update);
    let check = super::apps::check(ui, workload);
    add(has_update, Icon::Search, say!(ui, "app-check-one"), check);
    let can_move = app.data.nodes().len() > 1 && workload.migration.is_none();
    let migrate = ask(Dialog::Migrate(vmid, None));
    let name = say!(ui, "migrate");
    add(can_move, Icon::ArrowRightLeft, name, migrate);
    let labels = ask(Dialog::Labels(vmid));
    add(true, Icon::Tag, say!(ui, "labels"), labels);
    let policy = ask(Dialog::Policy(vmid));
    add(true, Icon::Settings, say!(ui, "policy"), policy);
    let rescue = ask(Dialog::Rescue(vmid));
    let is_idle = is_vm && is_stopped;
    add(is_idle, Icon::LifeBuoy, say!(ui, "rescue"), rescue);
    let template = ask(Dialog::Template(vmid));
    add(is_idle, Icon::Layers, say!(ui, "to-template"), template);
    items
}

fn view_dangers<'a>(app: &'a App, workload: &'a Workload) -> Vec<View<'a>> {
    let ui = app.ui();
    let vmid = workload.vmid;
    let ask = app::Message::Ask;
    let mut items = Vec::new();
    if workload.status == WorkloadStatus::Isolated {
        let message = unisolate(ui, workload);
        items.push(menu_item(
            ui,
            Icon::LockOpen,
            say!(ui, "unisolate"),
            message,
        ));
    } else if workload.kind == WorkloadKind::KvmVm && workload.status == WorkloadStatus::Running {
        let isolate = ask(Dialog::Isolate(vmid));
        items.push(menu_danger(
            ui,
            Icon::ShieldAlert,
            say!(ui, "isolate"),
            isolate,
        ));
    }
    if is_down(workload) {
        let delete = ask(Dialog::Delete(vmid));
        items.push(menu_danger(ui, Icon::Trash2, say!(ui, "delete"), delete));
    }
    items
}

fn view_summary<'a>(
    app: &'a App,
    workload: &'a Workload,
    details: Option<&'a Details>,
) -> View<'a> {
    let ui = app.ui();
    responsive(move |size| {
        let graphs = past::view_workload(app, workload);
        let values = view_values(app, workload, details);
        let devices = view_devices(app, workload, details);
        let content: View<'_> = if size.width >= 900.0 {
            row![
                column![graphs, devices].spacing(GAP),
                container(values).width(340)
            ]
            .spacing(GAP)
            .into()
        } else {
            column![graphs, values, devices].spacing(GAP).into()
        };
        ui.page(content)
    })
    .into()
}

/// What it has and how it behaves, in one place.
fn view_values<'a>(app: &'a App, workload: &'a Workload, details: Option<&'a Details>) -> View<'a> {
    let ui = app.ui();
    let mut content = column![
        ui.title(say!(ui, "resources")),
        view_resources(app, workload)
    ]
    .spacing(14);
    let parts = [
        (say!(ui, "network"), view_network(app, workload)),
        (
            say!(ui, "behavior"),
            view_behavior(ui, workload.shielded_vtpm, details),
        ),
    ];
    for (name, facts) in parts {
        if facts.is_empty() {
            continue;
        }
        let name = ui.name(name).font(theme::STRONG);
        let facts = column![name, ui.fact_lines(facts)].spacing(4);
        content = content.push(ui.line_of(ui.tokens.hairline)).push(facts);
    }
    if app.can_operate() || !workload.labels.is_empty() {
        let labels = view_labels(app, workload);
        content = content.push(ui.line_of(ui.tokens.hairline)).push(labels);
    }
    ui.card(content).into()
}

/// What people have noted about it.
fn view_labels<'a>(app: &'a App, workload: &'a Workload) -> View<'a> {
    let ui = app.ui();
    let labels = &workload.labels;
    let mut head = row![
        ui.name(say!(ui, "labels")).font(theme::STRONG),
        space::horizontal()
    ]
    .align_y(Alignment::Center);
    if app.can_operate() {
        let edit = Some(app::Message::Ask(Dialog::Labels(workload.vmid)));
        head = head.push(ui.icon_button(Icon::Pencil, say!(ui, "edit"), edit));
    }
    let mut content = column![head].spacing(8);
    if !labels.tags.is_empty() {
        let tags = labels.tags.iter().map(|tag| ui.tag(tag.as_str()));
        content = content.push(row(tags).spacing(5).wrap().vertical_spacing(5));
    }
    if !labels.notes.is_empty() {
        content = content.push(ui.body(labels.notes.as_str()));
    }
    content.into()
}

/// An amount of which nobody knows how much is used.
fn view_amount<'a>(ui: Ui<'a>, name: String, about: String, amount: String) -> View<'a> {
    let about = ui.small(about).width(Length::Fill);
    row![ui.name(name), about, ui.body(amount).color(ui.tokens.text)]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
}

fn view_resources<'a>(app: &'a App, workload: &'a Workload) -> View<'a> {
    let ui = app.ui();
    let whole = workload.memory.to_mib();
    let count = format!("{} vCPU", workload.vcpus);
    let (processor, memory) = (say!(ui, "processor"), say!(ui, "memory"));
    let mut content = column![].spacing(14);
    match (cpu_share(app, workload), used_memory(app, workload)) {
        (Some(cpu), Some(used)) => {
            let amount = format!("{} / {}", ui.mebibytes(used), ui.mebibytes(whole));
            let taken = crate::ui::share(used as f64, whole as f64);
            content = content
                .push(ui.meter(processor, count, cpu))
                .push(ui.meter(memory, amount, taken));
        }
        _ => {
            content = content
                .push(view_amount(ui, processor, String::new(), count))
                .push(view_amount(ui, memory, String::new(), ui.mebibytes(whole)));
        }
    }
    let disks = workload.vm.iter().flat_map(|vm| &vm.disks);
    let disks = disks.map(|disk| (disk.size_gib, disk.pool.as_str()));
    let own = workload.container.iter().map(|container| &container.disk);
    let own = own.map(|disk| (disk.size_gib, disk.pool.as_str()));
    for (size, pool) in disks.chain(own) {
        let size = format!("{size} GB");
        content = content.push(view_amount(
            ui,
            say!(ui, "device-disk"),
            pool.to_owned(),
            size,
        ));
    }
    content.into()
}

fn view_network<'a>(app: &'a App, workload: &'a Workload) -> Vec<(String, View<'a>)> {
    let ui = app.ui();
    let mut facts: Vec<(String, View<'a>)> = Vec::new();
    let value = |value: String| {
        let value = ui.body(value).color(ui.tokens.text);
        value.align_x(Alignment::End).into()
    };
    let addresses = addresses(app, workload);
    if !addresses.is_empty() {
        facts.push((say!(ui, "address"), value(addresses.join("\n"))));
    }
    let machine = workload.vm.iter().flat_map(|vm| &vm.nics);
    let machine = machine.map(|nic| {
        let color = match &nic.network {
            NicNetwork::Bridge { bridge, .. } => super::topology::color_of(app, bridge),
            _ => ui.tokens.muted,
        };
        (describe_network(ui, &nic.network), color)
    });
    let container = workload.container.iter().flat_map(|one| &one.nics);
    let container = container.map(|nic| {
        let color = super::topology::color_of(app, &nic.bridge);
        (nic.bridge.clone(), color)
    });
    let mut networks: Vec<(String, Color)> = machine.chain(container).collect();
    if workload.stack.is_some() {
        networks.push((say!(ui, "through-host"), ui.tokens.muted));
    }
    if !networks.is_empty() {
        let networks = networks.into_iter();
        let networks = networks.map(|(name, color)| ui.plate(name, color));
        let networks = column(networks).spacing(4).align_x(Alignment::End);
        facts.push((say!(ui, "bridge"), networks.into()));
    }
    if let Some(name) = &workload.tailscale_dns {
        facts.push(("Tailscale".to_owned(), value(name.clone())));
    }
    let routes = app.data.routes.all().iter().map(|known| &known.route);
    for route in routes.filter(|route| route.vmid == workload.vmid) {
        if let Some(domain) = &route.domain {
            facts.push((say!(ui, "published-as"), value(domain.clone())));
        }
    }
    facts
}

fn view_behavior<'a>(
    ui: Ui<'a>,
    has_tpm: bool,
    details: Option<&'a Details>,
) -> Vec<(String, View<'a>)> {
    let yes_or_no = |is_on: bool| {
        if is_on {
            say!(ui, "yes")
        } else {
            say!(ui, "no")
        }
    };
    let mut facts = Vec::new();
    if has_tpm {
        facts.push(("vTPM 2.0".to_owned(), say!(ui, "yes")));
    }
    if let Some(policy) = details.and_then(|details| details.policy.as_ref()) {
        let is_available = yes_or_no(policy.high_availability);
        facts.push((say!(ui, "autostart"), yes_or_no(policy.autostart)));
        facts.push((say!(ui, "high-availability"), is_available));
    }
    let backups = details.iter().flat_map(|details| &details.backups);
    let points = backups.flat_map(|(repository, stored)| {
        let points = stored.points.iter();
        points.map(move |point| (&point.taken_utc, repository))
    });
    let last = points.max().map_or_else(
        || "–".to_owned(),
        |(taken, repository)| format!("{}, {repository}", local_time(taken)),
    );
    facts.push((say!(ui, "last-backup"), last));
    let facts = facts.into_iter().map(|(name, value)| {
        let value = ui.body(value).color(ui.tokens.text);
        (name, value.align_x(Alignment::End).into())
    });
    facts.collect()
}

fn view_devices<'a>(
    app: &'a App,
    workload: &'a Workload,
    details: Option<&'a Details>,
) -> View<'a> {
    let ui = app.ui();
    let vmid = workload.vmid;
    let mut devices = Vec::new();
    let operate = app.can_operate();
    if let Some(vm) = &workload.vm {
        for disk in &vm.disks {
            let detail = format!("{} GB, {}", disk.size_gib, disk.pool);
            let mut right = Vec::new();
            if operate {
                right.push(view_growth(ui, workload, &disk.id));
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
            let detail = joined([&describe_network(ui, &nic.network), &nic.mac]);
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
        for folder in &vm.folders {
            let right = detach(app, vmid, &folder.id);
            let access = if folder.read_only {
                say!(ui, "share-read-only")
            } else {
                say!(ui, "device-folder-writable")
            };
            let mount = format!("mount -t virtiofs {0} /mnt/{0}", folder.share);
            let detail = joined([&access, &mount]);
            let name = folder.share.clone();
            devices.push(ui.entry(Icon::FolderOpen, Tone::Neutral, name, detail, right));
        }
    }
    if let Some(container) = &workload.container {
        let disk = &container.disk;
        let detail = format!("{} GB, {}", disk.size_gib, disk.pool);
        let name = container.template.clone();
        let right = operate.then(|| view_growth(ui, workload, ROOT_DISK));
        let right = right.into_iter().collect();
        devices.push(ui.entry(Icon::HardDrive, Tone::Neutral, name, detail, right));
        for nic in &container.nics {
            let vlan = nic
                .vlan
                .map_or_else(String::new, |vlan| format!(" VLAN {vlan}"));
            let detail = joined([&format!("{}{vlan}", nic.bridge), &nic.mac]);
            devices.push(ui.entry(Icon::Network, Tone::Neutral, nic.id.clone(), detail, vec![]));
        }
    }
    if let Some(stack) = &workload.stack {
        let disk = &stack.disk;
        let detail = format!("{} GB, {}", disk.size_gib, disk.pool);
        let right = operate.then(|| view_growth(ui, workload, ROOT_DISK));
        let right = right.into_iter().collect();
        let name = say!(ui, "device-disk");
        devices.push(ui.entry(Icon::HardDrive, Tone::Neutral, name, detail, right));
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
        let detail = joined([&service.image, &state, &service.ports.join(" ")]);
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
    ui.section(say!(ui, "detail-hardware"), actions, ui.list(devices))
        .into()
}

/// Those of containers are in use as long as they run.
fn view_growth<'a>(ui: Ui<'a>, workload: &Workload, disk: &str) -> View<'a> {
    let is_possible = workload.vm.is_some() || is_down(workload);
    let hint = if is_possible {
        say!(ui, "grow")
    } else {
        say!(ui, "grow-stopped")
    };
    let grow = app::Message::Ask(Dialog::GrowDisk(workload.vmid, disk.to_owned()));
    ui.icon_button(Icon::Maximize, hint, is_possible.then_some(grow))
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
        let name = Some(snapshot.name.clone());
        let clone = app::Message::Ask(Dialog::Clone(workload.vmid, name));
        let hint = say!(ui, "snapshot-clone");
        right.push(ui.icon_button(Icon::Copy, hint, is_ready.then_some(clone)));
        let delete = Some(ask(Dialog::DeleteSnapshot));
        right.push(ui.icon_button(Icon::Trash2, say!(ui, "delete"), delete));
    }
    let taken = local_time(&snapshot.created_at.to_rfc3339());
    let detail = joined([&snapshot.description, &taken, &snapshot.created_by]);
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
            right.push(ui.badge("MCP", Tone::Neutral));
        }
        if record.jit_approved {
            right.push(ui.badge("JIT", Tone::Warn));
        }
        let failure = failure(ui, &record.outcome);
        let tone = failure.as_ref().map_or(Tone::Neutral, |_| Tone::Err);
        right.extend(failure);
        let detail = joined([&record.actor, &local_time(&record.timestamp_utc)]);
        ui.entry(Icon::History, tone, record.action.clone(), detail, right)
    });
    ui.list(entries.collect())
}
