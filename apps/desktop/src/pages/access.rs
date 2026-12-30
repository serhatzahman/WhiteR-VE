//! Projects, and who may sign in.

use iced::Length;
use iced::widget::{column, row};
use whiter_client::SsoLink;
use whiter_core::UserPublicView;

use super::settings::{add, list, nothing, trash};
use super::upkeep;
use crate::app::{App, Message};
use crate::dialogs::{Dialog, people};
use crate::icons::Icon;
use crate::say;
use crate::ui::{GAP, Kind, Tone, Ui, View};

pub fn view(app: &App) -> View<'_> {
    let (own, projects) = (view_own(app), view_projects(app));
    let (left, right) = if app.is_admin() {
        let left = vec![view_users(app), projects, upkeep::view_syslog(app)];
        let right = vec![own, view_sso(app), upkeep::view_web_access(app)];
        (half(left), half(right))
    } else {
        (half(vec![projects]), half(vec![own]))
    };
    row![left, right].spacing(GAP).into()
}

fn half(content: Vec<View<'_>>) -> View<'_> {
    let content = column(content).spacing(GAP);
    content.width(Length::FillPortion(1)).into()
}

fn view_projects(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.quotas;
    let is_admin = app.is_admin();
    let entries = slot.all().iter().map(|quota| {
        let used = app.data.workloads.all().iter();
        let used: Vec<_> = used
            .filter(|known| known.project_id == quota.project_id)
            .collect();
        let vcpus: u32 = used.iter().map(|known| u32::from(known.vcpus)).sum();
        let memory: u64 = used.iter().map(|known| known.memory.to_mib()).sum();
        let detail = format!(
            "{vcpus} / {} vCPU, {} / {} RAM, {} GB",
            quota.max_vcpus,
            ui.mebibytes(memory),
            ui.mebibytes(quota.max_memory_mib),
            quota.max_storage_gib,
        );
        let mut right = Vec::new();
        if is_admin {
            let edit = Message::Ask(Dialog::Quota(Some(quota.project_id.clone())));
            right.push(ui.icon_button(Icon::Pencil, say!(ui, "edit"), Some(edit)));
        }
        let name = if quota.display_name.is_empty() || quota.display_name == quota.project_id {
            quota.project_id.clone()
        } else {
            format!("{} ({})", quota.display_name, quota.project_id)
        };
        ui.entry(Icon::FolderKanban, Tone::Accent, name, detail, right)
    });
    let empty = (Icon::FolderKanban, say!(ui, "projects-empty"));
    let projects = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let new = Message::Ask(Dialog::Quota(None));
    let new = ui.button(
        Some(Icon::Plus),
        say!(ui, "add"),
        Kind::Secondary,
        is_admin.then_some(new),
    );
    ui.section(say!(ui, "projects"), new, projects).into()
}

fn view_own(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut own = column![].spacing(12);
    if let Some(session) = &app.session {
        let user = &session.user;
        let on = if user.mfa_enabled {
            say!(ui, "yes")
        } else {
            say!(ui, "no")
        };
        own = own.push(ui.facts(vec![
            (say!(ui, "username"), user.username.clone()),
            (say!(ui, "role"), crate::shell::role_name(ui, user.role)),
            (say!(ui, "projects"), projects_of(ui, user)),
            (say!(ui, "second-factor"), on),
        ]));
    }
    let password = Message::Ask(Dialog::Password);
    let factor = Message::Ask(Dialog::SecondFactor);
    own = own.push(
        row![
            ui.secondary(Icon::KeyRound, say!(ui, "change-password"), password),
            ui.secondary(Icon::ShieldCheck, say!(ui, "second-factor"), factor),
        ]
        .spacing(8),
    );
    own = own.extend(view_connection(app));
    ui.section(say!(ui, "account"), nothing(), own).into()
}

/// The account at another provider with which the user can sign in, too.
fn view_connection(app: &App) -> Option<View<'_>> {
    let ui = app.ui();
    let offer = app.data.sso_offer.value.as_ref()?;
    let provider = offer.name.as_deref()?;
    let own = &app.session.as_ref()?.user.username;
    let mut links = links_of(app, own);
    let (tone, detail, action) = match links.next() {
        Some(link) => (
            Tone::Ok,
            link.email.clone().unwrap_or_default(),
            disconnect(ui, link),
        ),
        None => (
            Tone::Neutral,
            say!(ui, "sso-connect-note"),
            ui.secondary(Icon::Link, say!(ui, "sso-connect"), Message::Connect),
        ),
    };
    let entry = ui.entry(Icon::Globe, tone, provider.to_owned(), detail, vec![action]);
    Some(ui.list(vec![entry]))
}

fn links_of<'a>(app: &'a App, username: &'a str) -> impl Iterator<Item = &'a SsoLink> {
    let links = app.data.sso_links.all().iter();
    links.filter(move |link| link.username == username)
}

fn disconnect<'a>(ui: Ui<'a>, link: &SsoLink) -> View<'a> {
    let name = link.email.as_ref().unwrap_or(&link.username);
    let dialog = Dialog::Disconnect(link.id.clone(), name.clone());
    let hint = say!(ui, "sso-disconnect");
    ui.icon_button(Icon::Link2Off, hint, Some(Message::Ask(dialog)))
}

fn projects_of(ui: Ui<'_>, user: &UserPublicView) -> String {
    if user.allowed_projects.iter().any(|project| project == "*") {
        say!(ui, "all-projects")
    } else if user.allowed_projects.is_empty() {
        say!(ui, "none")
    } else {
        user.allowed_projects.join(", ")
    }
}

fn view_users(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.users;
    let entries = slot.all().iter().map(|user| view_user(app, user));
    let empty = (Icon::Users, say!(ui, "loading"));
    let users = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let add = add(ui, true, Dialog::User);
    ui.section(say!(ui, "users"), add, users).into()
}

fn view_user<'a>(app: &'a App, user: &'a UserPublicView) -> View<'a> {
    let ui = app.ui();
    let mut detail = vec![
        crate::shell::role_name(ui, user.role),
        projects_of(ui, user),
    ];
    if user.mfa_enabled {
        detail.push(say!(ui, "user-has-factor"));
    }
    let (tone, state) = if user.disabled {
        (Tone::Neutral, Some(say!(ui, "disabled")))
    } else if user.must_change_password {
        (Tone::Warn, Some(say!(ui, "user-must-change")))
    } else {
        (Tone::Ok, None)
    };
    if let Some(state) = state {
        detail.insert(0, state);
    }
    let mut right: Vec<View<'a>> = Vec::new();
    // Nobody can lock themselves out.
    let own = app.session.as_ref().map(|session| &session.user.username);
    if own != Some(&user.username) {
        right.extend(links_of(app, &user.username).map(|link| disconnect(ui, link)));
        let name = || user.username.clone();
        let mut act = |icon, hint, message| {
            right.push(ui.icon_button(icon, hint, Some(message)));
        };
        let ask = Message::Ask;
        act(
            Icon::Pencil,
            say!(ui, "edit"),
            ask(Dialog::EditUser(name())),
        );
        let reset = ask(Dialog::ResetUser(name()));
        act(Icon::KeyRound, say!(ui, "user-reset"), reset);
        if user.disabled {
            let title = format!("{}: {}", say!(ui, "user-enable"), user.username);
            let enable = Message::Run(people::put_user(user, false, title));
            act(Icon::LockOpen, say!(ui, "user-enable"), enable);
        } else {
            let disable = ask(Dialog::DisableUser(name()));
            act(Icon::Ban, say!(ui, "user-disable"), disable);
        }
    }
    let detail = detail.join(", ");
    ui.entry(Icon::User, tone, user.username.clone(), detail, right)
}

fn view_sso(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.sso;
    let known = slot.value.as_ref().and_then(|sso| sso.settings.as_ref());
    let label = if known.is_some() {
        say!(ui, "edit")
    } else {
        say!(ui, "set-up")
    };
    let set_up = ui.secondary(Icon::Globe, label, Message::Ask(Dialog::Sso));
    let content: View<'_> = match known {
        Some(sso) => {
            let domains = if sso.domains.is_empty() {
                say!(ui, "sso-all-domains")
            } else {
                sso.domains.join(", ")
            };
            let users = if sso.new_users.is_some() {
                say!(ui, "sso-creates")
            } else {
                say!(ui, "sso-only-known")
            };
            let entry = ui.entry(
                Icon::Globe,
                Tone::Ok,
                sso.name.clone(),
                format!("{}, {domains}, {users}", sso.issuer),
                vec![trash(ui, Dialog::RemoveSso(sso.name.clone()))],
            );
            ui.list(vec![entry])
        }
        None => match &slot.error {
            Some(error) => ui.notice(Icon::Info, Tone::Neutral, error.clone()),
            None => ui.body(say!(ui, "sso-about")).into(),
        },
    };
    ui.section(say!(ui, "sso"), set_up, content).into()
}
