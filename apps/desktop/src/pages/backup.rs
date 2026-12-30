//! Repositories, what is in them, plans, and machines that run from a backup.

use iced::widget::{column, container, responsive, row, space};
use iced::{Alignment, Length, Padding};
use serde_json::Value;
use whiter_client::{ApiRequest, BackupPoint, BackupRef, Method, PlanSelection, StoredBackups};

use super::upkeep;
use crate::app::{App, Message};
use crate::data::{Repository, Topic};
use crate::dialogs::Dialog;
use crate::form::object;
use crate::i18n::Translator;
use crate::icons::Icon;
use crate::shell::page_head;
use crate::ui::{GAP, Kind, Tone, View, joined, local_time, share};
use crate::work::{Call, Operation};
use crate::{key, say};

/// Below this width both columns are too narrow for what is in them.
const TWO_COLUMNS: f32 = 960.0;

pub fn view(app: &App) -> View<'_> {
    responsive(move |size| view_page(app, size.width)).into()
}

fn view_page(app: &App, width: f32) -> View<'_> {
    let mut left = column![view_repositories(app), view_plans(app)].spacing(GAP);
    left = left.push(upkeep::view_protection(app));
    left = left.extend(upkeep::view_recovery_plans(app));
    let mut right = column![].spacing(GAP);
    if !app.data.recoveries.all().is_empty() {
        right = right.push(view_recoveries(app));
    }
    right = right.push(view_content(app));
    right = right.extend(upkeep::view_bin(app));
    right = right.push(upkeep::view_computers(app));
    let ui = app.ui();
    let content: View<'_> = if width < TWO_COLUMNS {
        column![left, right].spacing(GAP).into()
    } else {
        row![
            left.width(Length::FillPortion(5)),
            right.width(Length::FillPortion(6)),
        ]
        .spacing(GAP)
        .into()
    };
    let repositories = app.data.repositories.all();
    let lost = repositories.iter();
    let lost = lost.filter(|one| one.available == Some(false)).count();
    let verdict = match (repositories.len(), lost) {
        (0, _) => say!(ui, "backup-verdict-none"),
        (count, 0) => say!(ui, "backup-verdict", count = count),
        (count, lost) => say!(ui, "backup-verdict-lost", count = count, lost = lost),
    };
    let plans = app.data.plans.all().iter();
    let plans = plans.filter(|plan| plan.enabled).count();
    let about = if plans == 0 {
        say!(ui, "backup-plans-none")
    } else {
        say!(ui, "backup-plans-active", count = plans)
    };
    let about = ui.body(about).color(ui.tokens.muted);
    let head = page_head(app, verdict, Some(about.into()), Vec::new());
    column![head, ui.page(content)].spacing(16).into()
}

/// A backup with everything that can be done with it.
pub fn point<'a>(
    app: &'a App,
    backup: BackupRef,
    point: &'a BackupPoint,
    name: &'a str,
    vmid: u32,
) -> View<'a> {
    let ui = app.ui();
    let mut detail = format!("{}, {}", backup.repository, ui.bytes(point.disk_bytes));
    if let Some(until) = &point.protected_until_utc {
        let until = say!(ui, "protected-until", time = local_time(until));
        detail = format!("{detail}, {until}");
    }
    let mut right = Vec::new();
    if app.can_operate() {
        let time = local_time(&point.taken_utc);
        let restore = Dialog::Restore(backup.clone(), vmid, name.to_owned());
        let restore = Some(Message::Ask(restore));
        let label = say!(ui, "restore");
        right.push(ui.button(Some(Icon::ArchiveRestore), label, Kind::Secondary, restore));

        let body = object([("wait_secs", 180.into())]);
        let request = ApiRequest::new(Method::POST, &backup.path("test")).body(body);
        let title = say!(ui, "job-test-backup", name = name, time = time);
        let test = Operation::new(title, Call::Plain(request)).summed_up(describe_test);
        let test = Some(Message::Run(test));
        right.push(ui.icon_button(Icon::Play, say!(ui, "backup-test"), test));

        let request = ApiRequest::new(Method::POST, &backup.path("check"));
        let title = say!(ui, "job-check-backup", name = name, time = time);
        let check = Some(Message::Run(Operation::new(title, Call::Plain(request))));
        right.push(ui.icon_button(Icon::ShieldCheck, say!(ui, "backup-check"), check));
    }
    if app.is_admin() {
        let delete = Dialog::DeleteBackup(backup, name.to_owned());
        right.push(ui.icon_button(Icon::Trash2, say!(ui, "delete"), Some(Message::Ask(delete))));
    }
    let is_protected = point.protected_until_utc.is_some();
    let icon = if is_protected {
        Icon::Lock
    } else {
        Icon::Camera
    };
    ui.entry(
        icon,
        Tone::Accent,
        local_time(&point.taken_utc),
        detail,
        right,
    )
}

/// The server explains what it has seen.
fn describe_test(text: &Translator, answer: &Value) -> String {
    let part = |name: &str| answer.get(name).and_then(Value::as_str).unwrap_or_default();
    let values = [("outcome", part("outcome")), ("detail", part("detail"))];
    text.with(key!("backup-test-result"), &values)
}

fn on_repository(app: &App, name: &str, verb: &str, title: String) -> Message {
    let node = app
        .data
        .repositories
        .all()
        .iter()
        .find(|known| known.name == name);
    let node = node.and_then(|known| known.node.as_deref());
    let request = ApiRequest::new(Method::POST, &["backup", "repositories", name, verb]).on(node);
    let operation = Operation::new(format!("{title}: {name}"), Call::Plain(request));
    Message::Run(operation.outdates(&[Topic::Repositories]))
}

fn view_repositories(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.repositories;
    let entries: Vec<_> = slot
        .all()
        .iter()
        .map(|known| view_repository(app, known))
        .collect();
    let content = if let Some(error) = &slot.error {
        ui.notice(Icon::TriangleAlert, Tone::Err, error.clone())
    } else if entries.is_empty() {
        ui.empty(Icon::Database, say!(ui, "repositories-empty"))
    } else {
        ui.list(entries)
    };
    let add: View<'_> = if app.is_admin() {
        ui.primary(
            Icon::Plus,
            say!(ui, "add"),
            Message::Ask(Dialog::Repository),
        )
    } else {
        space::horizontal().width(0).into()
    };
    ui.section(say!(ui, "repositories"), add, content).into()
}

fn view_repository<'a>(app: &'a App, known: &'a Repository) -> View<'a> {
    let ui = app.ui();
    let name = known.name.as_str();
    let (tone, state) = match known.available {
        Some(true) => (Tone::Ok, say!(ui, "repository-available")),
        Some(false) => (Tone::Err, say!(ui, "repository-missing")),
        None => (Tone::Neutral, say!(ui, "status-unknown")),
    };
    let mut badges = row![ui.name(name), ui.badge(state, tone)].spacing(7);
    if let Some(remote) = &known.remote {
        let kind = match remote.kind.as_str() {
            "sftp" => say!(ui, "repository-sftp"),
            _ => say!(ui, "repository-s3"),
        };
        badges = badges.push(ui.badge(kind, Tone::Neutral));
    }
    if known.immutable {
        badges = badges.push(ui.badge(say!(ui, "immutable"), Tone::Neutral));
    }
    if known.protect_days > 0 {
        let days = say!(ui, "protected-days", count = known.protect_days);
        badges = badges.push(ui.badge(days, Tone::Neutral));
    }
    let place = match &known.node {
        Some(node) => format!("{node}:{}", known.path),
        None => known.path.clone(),
    };
    let mut about = column![badges.align_y(Alignment::Center).wrap(), ui.small(place)].spacing(5);
    if let (Some(total), Some(free)) = (known.total_bytes, known.free_bytes) {
        let used = total.saturating_sub(free);
        let label = format!("{} / {}", ui.bytes(used), ui.bytes(total));
        let bar = row![
            ui.bar(share(used as f64, total as f64), Length::Fill),
            ui.small(label),
        ];
        about = about.push(bar.spacing(9).align_y(Alignment::Center));
    }
    let is_open = app
        .repository
        .as_ref()
        .is_some_and(|(open, _)| open == name);
    let line = ui.choice(about, is_open, Message::Repository(name.to_owned()));
    let mut actions = row![line].spacing(2).align_y(Alignment::Center);
    if app.is_admin() {
        let ask = |dialog| Some(Message::Ask(dialog));
        // Only a disk can be taken away.
        if known.removable.is_some() {
            let (icon, hint, verb) = if known.available == Some(true) {
                (Icon::Link2Off, say!(ui, "repository-eject"), "eject")
            } else {
                (Icon::Plug, say!(ui, "repository-connect"), "connect")
            };
            let change = on_repository(app, name, verb, hint.clone());
            actions = actions.push(ui.icon_button(icon, hint, Some(change)));
        }
        let can_copy = app.data.repositories.all().len() > 1;
        let copy = ask(Dialog::CopyRepository(name.to_owned())).filter(|_| can_copy);
        let forget = ask(Dialog::ForgetRepository(name.to_owned()));
        actions = actions
            .push(ui.icon_button(Icon::Copy, say!(ui, "copy"), copy))
            .push(ui.icon_button(Icon::Trash2, say!(ui, "remove"), forget));
    }
    actions.into()
}

/// What a plan is about. Workloads that are gone keep their number.
fn describe_selection(app: &App, select: &PlanSelection) -> String {
    if select.all {
        return say!(app.ui(), "plan-all");
    }
    let vmids = select.vmids.iter().map(|vmid| {
        let known = app.data.workload(*vmid);
        known.map_or_else(|| vmid.to_string(), |known| known.name.clone())
    });
    let named = select.projects.iter().chain(&select.tags).cloned();
    named.chain(vmids).collect::<Vec<_>>().join(", ")
}

fn view_plans(app: &App) -> View<'_> {
    let ui = app.ui();
    let entries: Vec<_> = app
        .data
        .plans
        .all()
        .iter()
        .map(|plan| {
            let time = format!("{} {}", plan.calendar, plan.timezone);
            let mut detail = joined([&describe_selection(app, &plan.select), &time]);
            detail = joined([&detail, &plan.repository]);
            if let Some(copy) = &plan.copy_to {
                detail = format!("{detail} → {copy}");
            }
            let mut right = Vec::new();
            if !plan.enabled {
                right.push(ui.badge(say!(ui, "disabled"), Tone::Warn));
            }
            if app.is_admin() {
                let name = plan.name.as_str();
                let request = ApiRequest::new(Method::POST, &["backup", "plans", name, "run"]);
                let title = say!(ui, "job-run-plan", name = name);
                let run = Operation::new(title, Call::Plain(request));
                let run = Some(Message::Run(run.outdates(&[Topic::Repositories])));
                right.push(ui.icon_button(Icon::Play, say!(ui, "run-now"), run));
                let delete = Some(Message::Ask(Dialog::DeletePlan(plan.name.clone())));
                right.push(ui.icon_button(Icon::Trash2, say!(ui, "delete"), delete));
            }
            ui.entry(
                Icon::Calendar,
                Tone::Accent,
                plan.name.clone(),
                detail,
                right,
            )
        })
        .collect();
    let content = if let Some(error) = &app.data.plans.error {
        ui.notice(Icon::TriangleAlert, Tone::Err, error.clone())
    } else if entries.is_empty() {
        ui.empty(Icon::Calendar, say!(ui, "plans-empty"))
    } else {
        ui.list(entries)
    };
    let can_add = app.is_admin() && !app.data.repositories.all().is_empty();
    let add = can_add.then_some(Message::Ask(Dialog::Plan));
    let add = ui.button(Some(Icon::Plus), say!(ui, "add"), Kind::Secondary, add);
    ui.section(say!(ui, "plans"), add, content).into()
}

fn view_recoveries(app: &App) -> View<'_> {
    let ui = app.ui();
    let entries = app.data.recoveries.all().iter().map(|recovery| {
        let is_test = recovery.purpose == "test";
        let state = if is_test {
            say!(ui, "recovery-test")
        } else {
            say!(ui, "recovery-instant")
        };
        let detail = match &recovery.last_error {
            Some(error) => error.clone(),
            None => format!("{state}, {}", recovery.repository),
        };
        let tone = if recovery.last_error.is_some() {
            Tone::Err
        } else {
            Tone::Warn
        };
        let mut right = Vec::new();
        if app.can_operate() && !is_test {
            let path = ["workloads", &recovery.vmid.to_string(), "settle"];
            let title = say!(ui, "job-settle", name = recovery.name);
            let request = ApiRequest::new(Method::POST, &path);
            let settle = Operation::new(title, Call::Plain(request));
            let settle = Message::Run(settle.outdates(&[Topic::Recoveries]));
            right.push(ui.secondary(Icon::Save, say!(ui, "settle"), settle));
        }
        let name = format!("{} {}", recovery.vmid, recovery.name);
        ui.entry(Icon::LifeBuoy, tone, name, detail, right)
    });
    let nothing = space::horizontal().width(0);
    let content = ui.list(entries.collect());
    ui.section(say!(ui, "recoveries"), nothing, content).into()
}

fn view_content(app: &App) -> View<'_> {
    let ui = app.ui();
    let nothing = || space::horizontal().width(0);
    let Some((name, content)) = &app.repository else {
        let hint = ui.empty(Icon::MousePointer2, say!(ui, "select-repository"));
        return ui.section(say!(ui, "backups"), nothing(), hint).into();
    };
    let title = say!(ui, "backups-in", name = name);
    let content = match content {
        None => ui.empty(Icon::Loader, say!(ui, "loading")),
        Some(Err(error)) => ui.notice(Icon::TriangleAlert, Tone::Err, error.clone()),
        Some(Ok(stored)) if stored.is_empty() => {
            ui.empty(Icon::ArchiveRestore, say!(ui, "backups-empty"))
        }
        Some(Ok(stored)) => {
            let shown = stored.iter().filter(|stored| app.shows(&stored.project_id));
            let groups = shown.map(|stored| view_stored(app, name, stored));
            column(groups).spacing(GAP).into()
        }
    };
    ui.section(title, nothing(), content).into()
}

fn view_stored<'a>(app: &'a App, repository: &'a str, stored: &'a StoredBackups) -> View<'a> {
    let ui = app.ui();
    let size = say!(ui, "stored-size", size = ui.bytes(stored.stored_bytes));
    let head = row![
        ui.name(format!("{} {}", stored.vmid, stored.name)),
        ui.badge(stored.project_id.as_str(), Tone::Neutral),
        space::horizontal(),
        ui.small(size),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    // The latest ones are what people look for.
    let points = stored.points.iter().rev().take(20).map(|one| {
        let backup = BackupRef {
            repository: repository.to_owned(),
            workload: stored.workload_id,
            point: one.id,
        };
        point(app, backup, one, &stored.name, stored.vmid)
    });
    let points = container(ui.list(points.collect())).padding(Padding::ZERO.left(8));
    column![head, points].spacing(4).into()
}
