//! All screens and shells that can be opened, and those that are.

use iced::widget::{column, row, space};
use iced::{Alignment, Length};
use whiter_core::{Workload, WorkloadKind, WorkloadStatus};

use super::workload::{kind_icon, kind_name};
use crate::app::{App, Message};
use crate::consoles::Target;
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::say;
use crate::shell::page_head;
use crate::ui::{GAP, Kind, Tone, View};

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let running =
        app.data.workloads.all().iter().filter(|known| {
            known.status == WorkloadStatus::Running && app.shows(&known.project_id)
        });
    let entries: Vec<_> = running
        .map(|workload| view_workload(app, workload))
        .collect();
    let content = if entries.is_empty() {
        ui.empty(Icon::Monitor, say!(ui, "consoles-empty"))
    } else {
        ui.list(entries)
    };
    let direct = Message::Ask(Dialog::Desktop(None, None));
    let direct = ui.primary(
        Icon::ExternalLink,
        say!(ui, "remote-desktop-connect"),
        direct,
    );
    let available = ui.section(
        say!(ui, "consoles-available"),
        space::horizontal().width(0),
        content,
    );
    let content = row![
        column![available].width(Length::FillPortion(3)),
        column![view_open(app), view_keys(app)]
            .spacing(GAP)
            .width(Length::FillPortion(2)),
    ];
    let (_, name) = crate::shell::page_name(ui, crate::app::Page::Consoles);
    column![
        page_head(app, name, None, vec![direct]),
        ui.page(content.spacing(GAP))
    ]
    .spacing(16)
    .into()
}

fn view_workload<'a>(app: &'a App, workload: &'a Workload) -> View<'a> {
    let ui = app.ui();
    let vmid = workload.vmid;
    let button = |icon, label, message| {
        let message = app.can_operate().then_some(message);
        ui.button(Some(icon), label, Kind::Secondary, message)
    };
    let small = |icon, hint, message| {
        let message = app.can_operate().then_some(message);
        ui.icon_button(icon, hint, message)
    };
    let shell = Message::Open(Target::Terminal(vmid, None));
    let right = if workload.kind == WorkloadKind::KvmVm {
        let screen = Message::Open(Target::Screen(vmid));
        let desktop = Message::Ask(Dialog::Desktop(Some(vmid), workload.ip_address.clone()));
        vec![
            button(Icon::Monitor, say!(ui, "console-screen"), screen),
            small(Icon::ExternalLink, "IronRDP".to_owned(), desktop),
            small(Icon::Terminal, say!(ui, "console-serial"), shell),
        ]
    } else {
        vec![button(Icon::Terminal, say!(ui, "console-shell"), shell)]
    };
    let kind = kind_name(workload.kind);
    let detail = format!(
        "{vmid} · {kind} · {} · {}",
        workload.project_id, workload.node
    );
    ui.entry(
        kind_icon(workload.kind),
        Tone::Ok,
        workload.name.clone(),
        detail,
        right,
    )
}

fn view_open(app: &App) -> View<'_> {
    let ui = app.ui();
    let entries: Vec<_> = app
        .consoles
        .values()
        .map(|console| {
            let icon = match console.target {
                Target::Screen(_) => Icon::Monitor,
                Target::Terminal(..) => Icon::Terminal,
                Target::Desktop(_) => Icon::ExternalLink,
            };
            let show = Message::Open(console.target.clone());
            let show = ui.secondary(Icon::Maximize, say!(ui, "bring-to-front"), show);
            ui.entry(
                icon,
                Tone::Accent,
                console.title.clone(),
                String::new(),
                vec![show],
            )
        })
        .collect();
    let content = if entries.is_empty() {
        ui.empty(Icon::Layers, say!(ui, "windows-empty"))
    } else {
        ui.list(entries)
    };
    let nothing = space::horizontal().width(0);
    ui.section(say!(ui, "windows-open"), nothing, content)
        .into()
}

fn view_keys(app: &App) -> View<'_> {
    let ui = app.ui();
    let keys = [
        ("Ctrl+Alt+Enter", say!(ui, "keys-screen-fullscreen")),
        ("F11", say!(ui, "keys-terminal-fullscreen")),
        ("Ctrl+Shift+C / V", say!(ui, "keys-copy-paste")),
        ("Ctrl+K", say!(ui, "keys-palette")),
        ("Ctrl+1 – 7", say!(ui, "keys-tabs")),
    ];
    let lines = keys.map(|(key, meaning)| {
        row![
            ui.mono(key).width(150),
            ui.body(meaning).width(Length::Fill),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
    });
    let nothing = space::horizontal().width(0);
    let content = column(lines).spacing(9);
    ui.section(say!(ui, "keys"), nothing, content).into()
}
