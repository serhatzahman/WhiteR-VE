//! Folders that are shared, how notices leave the house, and what a host needs from time to time.

use iced::Length;
use iced::widget::{column, row};
use whiter_client::{ApiRequest, Installation, ShareState};
use whiter_core::UpsStatus;

use super::settings::{add, list, trash};
use crate::app::{App, Message};
use crate::data::Topic;
use crate::dialogs::Dialog;
use crate::icons::Icon;
use crate::say;
use crate::ui::{GAP, Kind, Tone, Ui, View, local_time};
use crate::work::{Call, Operation};

pub fn view_shares(app: &App) -> View<'_> {
    let ui = app.ui();
    let is_admin = app.is_admin();
    let slot = &app.data.shares;
    let shown = slot.all().iter();
    let shown = shown.filter(|known| app.shows(&known.share.project_id));
    let entries = shown.map(|known| view_share(app, known));
    let empty = (Icon::FolderOpen, say!(ui, "shares-empty"));
    let shares = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let about = ui.body(say!(ui, "shares-note"));
    let new = add(ui, is_admin, Dialog::Share(None));
    let shares = column![about, shares].spacing(12);
    let shares = ui.section(say!(ui, "shares"), new, shares);

    let slot = &app.data.share_accounts;
    let has_choice = app.data.nodes().len() > 1;
    let entries = slot.all().iter().map(|account| {
        let known = || (account.node.clone(), account.name.clone());
        let mut right = Vec::new();
        if is_admin {
            let password = Message::Ask(Dialog::ShareAccount(Some(known())));
            let hint = say!(ui, "change-password");
            right.push(ui.icon_button(Icon::KeyRound, hint, Some(password)));
            let (node, name) = known();
            right.push(trash(ui, Dialog::RemoveShareAccount(node, name)));
        }
        let node = if has_choice {
            account.node.as_str()
        } else {
            ""
        };
        let name = account.name.clone();
        ui.entry(Icon::User, Tone::Accent, name, node.to_owned(), right)
    });
    let empty = (Icon::Users, say!(ui, "share-accounts-empty"));
    let accounts = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let new = ui.button(
        Some(Icon::Plus),
        say!(ui, "add"),
        Kind::Secondary,
        is_admin.then_some(Message::Ask(Dialog::ShareAccount(None))),
    );
    let about = ui.body(say!(ui, "share-account-note"));
    let accounts = column![about, accounts].spacing(12);
    let accounts = ui.section(say!(ui, "share-accounts"), new, accounts);
    row![
        column![shares].width(Length::FillPortion(3)),
        column![accounts].width(Length::FillPortion(2)),
    ]
    .spacing(GAP)
    .into()
}

/// What the file manager of this computer calls it.
fn drive(host: &str, name: &str) -> String {
    if cfg!(windows) {
        format!(r"\\{host}\{name}")
    } else {
        format!("smb://{host}/{name}")
    }
}

fn view_share<'a>(app: &'a App, known: &'a ShareState) -> View<'a> {
    let ui = app.ui();
    let share = &known.share;
    let mut detail = vec![share.path.display().to_string()];
    let has_choice = app.data.nodes().len() > 1;
    if has_choice {
        detail.push(share.node.clone());
    }
    let users = known.used_by.iter();
    let users = users.filter_map(|vmid| app.data.workload(*vmid));
    let users: Vec<&str> = users.map(|workload| workload.name.as_str()).collect();
    if !users.is_empty() {
        detail.push(format!(
            "{}: {}",
            say!(ui, "share-used-by"),
            users.join(", ")
        ));
    }
    let mut right = Vec::new();
    if share.accounts.is_empty() {
        right.push(ui.badge(say!(ui, "share-internal"), Tone::Neutral));
    } else {
        let people = share.accounts.join(", ");
        detail.push(if share.read_only {
            format!("{people} ({})", say!(ui, "role-read-only"))
        } else {
            people
        });
        right.push(ui.badge(say!(ui, "share-is-drive"), Tone::Ok));
        // With several hosts, each one has drives of its own.
        let endpoint = app.session.as_ref().map(|one| one.client.endpoint());
        let endpoint = endpoint.and_then(host_of);
        let host = endpoint.filter(|_| !has_choice).unwrap_or(&share.node);
        let drive = drive(host, &share.name);
        let hint = say!(ui, "share-copy", drive = drive);
        right.push(ui.icon_button(Icon::Copy, hint, Some(Message::Copy(drive))));
    }
    if app.is_admin() {
        let (node, name) = (share.node.clone(), share.name.clone());
        let edit = Dialog::Share(Some((node.clone(), name.clone())));
        right.push(ui.icon_button(Icon::Pencil, say!(ui, "edit"), Some(Message::Ask(edit))));
        // Applications would lose their files.
        let remove = Message::Ask(Dialog::RemoveShare(node, name));
        let remove = known.used_by.is_empty().then_some(remove);
        right.push(ui.icon_button(Icon::Trash2, say!(ui, "remove"), remove));
    }
    let name = share.name.clone();
    let detail = detail.join(" · ");
    ui.entry(Icon::FolderOpen, Tone::Accent, name, detail, right)
}

/// Name or address in the address of a server.
fn host_of(endpoint: &str) -> Option<&str> {
    let (_, rest) = endpoint.split_once("://")?;
    let rest = rest.split('/').next()?;
    match rest.strip_prefix('[') {
        Some(rest) => rest.split(']').next(),
        None => rest.split(':').next(),
    }
}

pub fn view_mail(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.mail;
    let known = slot.value.as_ref().and_then(|mail| mail.settings.as_ref());
    let label = if known.is_some() {
        say!(ui, "edit")
    } else {
        say!(ui, "set-up")
    };
    let set_up = ui.secondary(Icon::Mail, label, Message::Ask(Dialog::Mail));
    let problem = slot.value.as_ref().and_then(|mail| mail.problem.as_ref());
    let content: View<'_> = match known {
        Some(mail) => {
            let mut detail = format!("{}:{}", mail.server, mail.port);
            if mail.critical_only {
                detail = format!("{detail} · {}", say!(ui, "mail-critical"));
            }
            let tone = if problem.is_some() {
                Tone::Err
            } else {
                Tone::Ok
            };
            let request =
                ApiRequest::new(whiter_client::Method::POST, &["notices", "mail", "test"]);
            let test = Operation::new(say!(ui, "mail-test"), Call::Plain(request));
            let test = Message::Run(test.outdates(&[Topic::Mail]));
            let right = vec![
                ui.secondary(Icon::Mail, say!(ui, "mail-test"), test),
                trash(ui, Dialog::RemoveMail),
            ];
            let entry = ui.entry(Icon::Mail, tone, mail.to.join(", "), detail, right);
            let mut content = column![ui.list(vec![entry])].spacing(8);
            if let Some(problem) = problem {
                content = content.push(ui.notice(Icon::TriangleAlert, Tone::Err, problem.clone()));
            }
            content.into()
        }
        None => match &slot.error {
            Some(error) => ui.notice(Icon::Info, Tone::Neutral, error.clone()),
            None => ui.body(say!(ui, "mail-about")).into(),
        },
    };
    ui.section(say!(ui, "mail"), set_up, content).into()
}

/// Which version the host has, and whether there is a newer one.
pub fn view_update(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.update;
    // The server asks once a day by itself.
    let request = ApiRequest::get(&["host", "update"]).query("refresh", "true");
    let call = Call::Plain(request.on(app.host.as_deref()));
    let check = Operation::new(say!(ui, "update-check"), call).outdates(&[Topic::Update]);
    let check = ui.secondary(
        Icon::RefreshCw,
        say!(ui, "update-check"),
        Message::Run(check),
    );
    let content: View<'_> = match &slot.value {
        Some(known) => {
            let is_running = known.installation == Installation::Running;
            let (tone, state) = match &known.latest {
                _ if is_running => (Tone::Warn, say!(ui, "job-working")),
                Some(latest) => {
                    let latest = latest.as_str();
                    (Tone::Warn, say!(ui, "update-available", version = latest))
                }
                None => (Tone::Ok, say!(ui, "update-current")),
            };
            let mut detail = vec![format!("whiterd {}", known.current)];
            if let Some(checked) = &known.checked_utc {
                let time = local_time(checked);
                detail.push(say!(ui, "update-checked", time = time));
            }
            let mut right = Vec::new();
            if let Some(page) = &known.page {
                let news = Message::Visit(page.clone());
                let hint = say!(ui, "update-news");
                right.push(ui.icon_button(Icon::ExternalLink, hint, Some(news)));
            }
            if let Some(latest) = known.latest.as_ref().filter(|_| known.can_install) {
                let install = Message::Ask(Dialog::InstallUpdate(latest.clone()));
                right.push(ui.button(
                    Some(Icon::Download),
                    say!(ui, "update-install"),
                    Kind::Primary,
                    (!is_running).then_some(install),
                ));
            }
            let entry = ui.entry(Icon::Server, tone, state, detail.join(" · "), right);
            let mut content = column![ui.list(vec![entry])].spacing(8);
            if let Installation::Failed { reason } = &known.installation {
                let notice = ui.notice(Icon::TriangleAlert, Tone::Err, reason.clone());
                content = content.push(notice);
            }
            if let Some(problem) = &known.problem {
                content = content.push(ui.notice(Icon::Info, Tone::Neutral, problem.clone()));
            }
            if known.latest.is_some() && !known.can_install {
                content = content.push(ui.small(say!(ui, "update-by-hand")));
            }
            content.push(ui.small(say!(ui, "update-privacy"))).into()
        }
        None => {
            let empty = (Icon::Loader, say!(ui, "loading"));
            list(ui, slot.error.as_ref(), Vec::new(), empty)
        }
    };
    ui.section(say!(ui, "update"), check, content).into()
}

fn describe_battery(ui: Ui<'_>, status: &UpsStatus) -> String {
    let mut parts = Vec::new();
    parts.extend(status.model.clone());
    if let Some(charge) = status.charge_pct {
        let value = ui.percent(f32::from(charge));
        parts.push(say!(ui, "ups-charged", value = value));
    }
    if let Some(secs) = status.runtime_secs {
        parts.push(say!(ui, "ups-lasts", minutes = secs / 60));
    }
    if let Some(load) = status.load_pct {
        let value = ui.percent(f32::from(load));
        parts.push(say!(ui, "ups-load", value = value));
    }
    parts.join(" · ")
}

pub fn view_ups(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.ups;
    let known = slot.value.as_ref();
    let is_set_up = known.is_some_and(|ups| ups.settings.is_some());
    let label = if is_set_up {
        say!(ui, "edit")
    } else {
        say!(ui, "set-up")
    };
    let set_up = ui.secondary(Icon::Plug, label, Message::Ask(Dialog::Ups));
    let content: View<'_> = match known.filter(|_| is_set_up) {
        Some(ups) => {
            let (tone, state) = match &ups.status {
                None => (Tone::Err, say!(ui, "ups-silent")),
                Some(status) if status.on_battery => (Tone::Err, say!(ui, "ups-battery")),
                Some(status) if status.needs_battery => (Tone::Warn, say!(ui, "ups-replace")),
                Some(_) => (Tone::Ok, say!(ui, "ups-mains")),
            };
            let detail = ups.status.as_ref();
            let detail = detail.map(|status| describe_battery(ui, status));
            let right = vec![trash(ui, Dialog::RemoveUps)];
            let entry = ui.entry(Icon::Zap, tone, state, detail.unwrap_or_default(), right);
            let mut content = column![ui.list(vec![entry])].spacing(8);
            if let Some(problem) = &ups.problem {
                let notice = ui.notice(Icon::TriangleAlert, Tone::Err, problem.clone());
                content = content.push(notice);
            }
            content.into()
        }
        None => match &slot.error {
            Some(error) => ui.notice(Icon::Info, Tone::Neutral, error.clone()),
            None => ui.body(say!(ui, "ups-long")).into(),
        },
    };
    ui.section(say!(ui, "ups"), set_up, content).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_found_in_every_address() {
        assert_eq!(host_of("https://10.0.0.1:8006"), Some("10.0.0.1"));
        assert_eq!(host_of("https://[fd00::1]:8006/x"), Some("fd00::1"));
        assert_eq!(host_of("https://pve-01.lan"), Some("pve-01.lan"));
        assert_eq!(host_of("pve"), None);
    }
}
