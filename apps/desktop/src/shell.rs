//! What surrounds every page: the header, the tabs, the running tasks, and what lies on top.

use iced::widget::{
    Column, column, container, mouse_area, opaque, responsive, row, space, stack, text,
};
use iced::{Alignment, Length, Padding, Size, window};
use whiter_client::TaskState;
use whiter_core::{ThemeMode, UserRole};

use crate::app::{App, Menu, Message, Overlay, Page, Preference};
use crate::behind::behind;
use crate::dialogs::Dialog;
use crate::form::{choice, pick};
use crate::icons::Icon;
use crate::logo;
use crate::pages;
use crate::ui::{Kind, Tone, Ui, View, framed};
use crate::work::Progress;
use crate::{key, say};

pub fn window(size: Size, least: Size) -> window::Settings {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut settings = window::Settings {
        size,
        min_size: Some(least),
        icon: logo::window_icon(),
        ..window::Settings::default()
    };
    // Finds the entry of the menu, which has the icon that Wayland shows.
    #[cfg(target_os = "linux")]
    "whiter-desktop".clone_into(&mut settings.platform_specific.application_id);
    settings
}

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let content: View<'_> = if app.session.is_none() {
        pages::login::view(app)
    } else {
        let page = match app.page {
            Page::Overview => pages::overview::view(app),
            Page::Topology => pages::topology::view(app),
            Page::Consoles => pages::consoles::view(app),
            Page::Backup => pages::backup::view(app),
            Page::Network => pages::network::view(app),
            Page::Apps => pages::apps::view(app),
            Page::Settings => pages::settings::view(app),
        };
        let page = container(page)
            .padding(Padding::from([14, 18]))
            .width(Length::Fill)
            .height(Length::Fill);
        let mut content = column![view_header(app), view_tabs(app), ui.line(), page];
        if app.is_drawer_open {
            content = content.push(ui.line()).push(view_tasks(app));
        }
        content.push(ui.line()).push(view_footer(app)).into()
    };
    let base = container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(tokens.canvas.into()),
            ..container::Style::default()
        });
    view_overlay(app, behind(base.into(), app.overlay.is_some()))
}

fn view_header(app: &App) -> View<'_> {
    let ui = app.ui();
    let live = &app.data.live;
    let cluster = app.data.cluster.value.as_ref();
    let name = cluster.map_or("", |cluster| cluster.name.as_str());
    let has_problems = cluster.is_some_and(|cluster| !cluster.problems.is_empty());
    let tone = match (live.is_connected, has_problems) {
        (false, _) => Tone::Err,
        (true, true) => Tone::Warn,
        (true, false) => Tone::Ok,
    };
    let state = match tone {
        Tone::Err => say!(ui, "state-disconnected"),
        Tone::Warn => say!(ui, "state-attention"),
        _ => say!(ui, "state-healthy"),
    };
    let badge = container(
        row![
            ui.dot(ui.tone(tone)),
            ui.name(name),
            ui.small(say!(ui, "nodes-count", count = app.data.nodes().len())),
            ui.small(state).color(ui.tone(tone)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding(Padding::from([6, 12]))
    .style(move |_| framed(ui.tokens.surface, ui.tokens.border, 8.0));

    let mut projects = vec![choice("", say!(ui, "all-projects"))];
    let mut names = app.data.project_names();
    for name in &names {
        let quota = app
            .data
            .quotas
            .all()
            .iter()
            .find(|quota| quota.project_id == *name);
        let label = quota.map_or(name.as_str(), |quota| quota.display_name.as_str());
        let label = if label.is_empty() { name } else { label };
        projects.push(choice(name.clone(), label));
    }
    names.insert(0, String::new());
    let current = app.project.clone().unwrap_or_default();
    let selected = projects
        .iter()
        .find(|project| project.value == current)
        .cloned();
    let projects = pick(ui, &projects, selected, move |index| {
        let name = names.get(index).filter(|name| !name.is_empty());
        Message::Project(name.cloned())
    });

    let alerts = live.unheard + app.data.open_approvals().count();
    let bell = ui.icon_button(
        Icon::Bell,
        say!(ui, "alerts"),
        Some(Message::Menu(Menu::Alerts)),
    );
    let bell: View<'_> = if alerts > 0 || has_problems {
        let count = ui
            .small(alerts.max(1).to_string())
            .size(10)
            .color(ui.tokens.err);
        row![bell, count].align_y(Alignment::Start).into()
    } else {
        bell
    };
    let (icon, theme) = if ui.tokens.is_dark {
        (Icon::Sun, ThemeMode::LightPureWhite)
    } else {
        (Icon::Moon, ThemeMode::DarkPureBlack)
    };
    let language = ui.text.language();
    let languages = crate::i18n::Language::ALL.map(|one| {
        let change = Message::Change(Preference::Language(one));
        (one.code().to_owned(), one == language, change)
    });

    let mut line = row![
        logo::view(app, 44.0),
        badge,
        container(projects).width(200),
        space::horizontal(),
    ]
    .spacing(14)
    .align_y(Alignment::Center);
    if app.can_operate() {
        line = line.push(ui.primary(Icon::Plus, say!(ui, "create"), Message::Menu(Menu::Create)));
    }
    let search = Message::Palette(crate::palette::Message::Open);
    let right = row![
        ui.button(
            Some(Icon::Search),
            "Ctrl+K".to_owned(),
            Kind::Secondary,
            Some(search)
        ),
        bell,
        ui.pills(languages.into()),
        ui.icon_button(
            icon,
            say!(ui, "change-theme"),
            Some(Message::Change(Preference::Theme(theme))),
        ),
        ui.icon_button(
            Icon::Settings,
            say!(ui, "tab-settings"),
            Some(Message::Go(Page::Settings)),
        ),
        ui.icon_button(
            Icon::User,
            say!(ui, "account"),
            Some(Message::Menu(Menu::Account))
        ),
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    container(line.push(right))
        .padding(Padding::from([10, 18]))
        .into()
}

pub fn page_name(ui: Ui<'_>, page: Page) -> (Icon, String) {
    match page {
        Page::Overview => (Icon::LayoutDashboard, say!(ui, "tab-overview")),
        Page::Topology => (Icon::Waypoints, say!(ui, "tab-topology")),
        Page::Consoles => (Icon::Monitor, "IronRDP".to_owned()),
        Page::Backup => (Icon::ArchiveRestore, say!(ui, "tab-backup")),
        Page::Network => (Icon::Network, say!(ui, "tab-network")),
        Page::Apps => (Icon::Store, say!(ui, "tab-apps")),
        Page::Settings => (Icon::Settings, say!(ui, "tab-settings")),
    }
}

fn view_tabs(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut line = row![].spacing(2).align_y(Alignment::End);
    for page in Page::ALL {
        let is_active = page == app.page;
        let color = if is_active {
            ui.tokens.text
        } else {
            ui.tokens.muted
        };
        let (icon, name) = page_name(ui, page);
        let name = row![ui.icon(icon, 14.0, color), ui.name(name).color(color)]
            .spacing(7)
            .align_y(Alignment::Center);
        let mark = if is_active {
            ui.tokens.accent
        } else {
            ui.tokens.canvas
        };
        let mark = container(space::horizontal())
            .height(2)
            .style(move |_| container::Style {
                background: Some(mark.into()),
                ..container::Style::default()
            });
        let tab = column![container(name).padding(Padding::from([8, 14])), mark];
        let tab = mouse_area(container(tab).width(Length::Shrink))
            .on_press(Message::Go(page))
            .interaction(iced::mouse::Interaction::Pointer);
        line = line.push(tab);
    }

    let mut badges = Vec::new();
    let tunnels = app.data.tunnels.all();
    if let Some(first) = tunnels.first() {
        let is_active = tunnels.iter().all(|tunnel| tunnel.active);
        let tone = if is_active { Tone::Ok } else { Tone::Err };
        let label = format!("WireGuard {}", first.tunnel.name);
        badges.push((Icon::Shield, label, tone));
    }
    if let Some(tailnet) = &app.data.tailnet.value
        && tailnet.state != "NoState"
    {
        let is_running = tailnet.state == "Running";
        let tone = if is_running { Tone::Ok } else { Tone::Neutral };
        let label = match &tailnet.dns_name {
            Some(name) if is_running => format!("Tailscale {}", name.trim_end_matches('.')),
            _ => format!("Tailscale {}", tailnet.state),
        };
        badges.push((Icon::Waypoints, label, tone));
    }
    if let Some(cluster) = &app.data.cluster.value {
        let asleep = cluster.nodes.iter().filter(|node| node.standby).count();
        let watts: f32 = cluster.nodes.iter().filter_map(|node| node.watts).sum();
        let mut label = say!(ui, "green-cluster");
        if watts > 0.0 {
            label.push_str(&format!(" {watts:.0} W"));
        }
        if asleep > 0 {
            label.push(' ');
            label.push_str(&say!(ui, "nodes-asleep", count = asleep));
        }
        badges.push((Icon::Leaf, label, Tone::Ok));
    }
    // A small window shows only those that fit.
    let badges = responsive(move |size| {
        let mut left = size.width;
        let mut shown = row![space::horizontal()]
            .spacing(8)
            .align_y(Alignment::Center);
        for (icon, label, tone) in &badges {
            // All characters of this font have the same width.
            let width = 48.0 + label.chars().map(|_| 6.95).sum::<f32>();
            if width <= left {
                left -= width;
                shown = shown.push(ui.status(*icon, label.clone(), *tone));
            }
        }
        shown.into()
    });
    line = line.push(
        container(badges)
            .height(31)
            .padding(Padding::ZERO.bottom(7)),
    );
    container(line).padding(Padding::from([0, 18])).into()
}

fn view_footer(app: &App) -> View<'_> {
    let ui = app.ui();
    let running = app
        .jobs
        .iter()
        .filter(|job| !job.progress.is_final())
        .count();
    let foreign = foreign_tasks(app)
        .filter(|task| task.state == TaskState::Running)
        .count();
    let count = running + foreign;
    let (label, tone) = if count > 0 {
        (say!(ui, "tasks-running", count = count), Tone::Accent)
    } else {
        (say!(ui, "tasks-none"), Tone::Neutral)
    };
    let icon = if app.is_drawer_open {
        Icon::ChevronDown
    } else {
        Icon::ChevronUp
    };
    let endpoint = app
        .session
        .as_ref()
        .map_or("", |session| session.client.endpoint());
    let user = app.session.as_ref().map(|session| &session.user);
    let line = row![
        ui.icon(Icon::ListChecks, 14.0, ui.tone(tone)),
        ui.name(say!(ui, "live-tasks")),
        ui.small(label),
        ui.icon(icon, 14.0, ui.tokens.muted),
        space::horizontal(),
        ui.mono(endpoint).size(11).color(ui.tokens.muted),
        ui.small(user.map_or("", |user| user.username.as_str())),
        ui.badge(role_name(ui, app.role()), Tone::Neutral),
    ]
    .spacing(9)
    .align_y(Alignment::Center);
    mouse_area(container(line).padding(Padding::from([6, 18])))
        .on_press(Message::Drawer)
        .interaction(iced::mouse::Interaction::Pointer)
        .into()
}

pub fn role_name(ui: Ui<'_>, role: UserRole) -> String {
    match role {
        UserRole::Admin => say!(ui, "role-admin"),
        UserRole::Operator => say!(ui, "role-operator"),
        UserRole::ReadOnly => say!(ui, "role-read-only"),
    }
}

/// Tasks on the server that nobody has started here.
fn foreign_tasks(app: &App) -> impl Iterator<Item = &crate::data::ServerTask> {
    let is_own = |id| app.jobs.iter().any(|job| job.task == Some(id));
    let all = app.data.tasks.all().iter();
    all.filter(move |task| !is_own(task.id))
}

fn view_tasks(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut entries = Vec::new();
    for job in &app.jobs {
        let (icon, tone, detail) = match &job.progress {
            Progress::Working(..) => (Icon::Loader, Tone::Accent, String::new()),
            Progress::AwaitsApproval => (Icon::Clock, Tone::Warn, say!(ui, "job-awaits-approval")),
            Progress::Done(_) => {
                let result = job.result.clone().unwrap_or_else(|| say!(ui, "job-done"));
                (Icon::CircleCheck, Tone::Ok, result)
            }
            Progress::Failed(reason) => (Icon::CircleX, Tone::Err, reason.clone()),
            Progress::LoggedOut => (Icon::CircleX, Tone::Err, say!(ui, "login-lost")),
        };
        let mut right = Vec::new();
        if let Progress::Working(share, _) = job.progress {
            right.extend(progress(ui, share));
        }
        if job.form.is_some() && matches!(job.progress, Progress::Failed(_)) {
            right.push(ui.secondary(Icon::Pencil, say!(ui, "edit-again"), Message::Retry(job.id)));
        }
        if job.progress.is_final() {
            let dismiss = Some(Message::Dismiss(job.id));
            right.push(ui.icon_button(Icon::X, say!(ui, "dismiss"), dismiss));
        }
        entries.push(ui.entry(icon, tone, job.title.clone(), detail, right));
    }
    for task in foreign_tasks(app).take(20) {
        let name = format!("{} - {}", task.action, app.describe_target(&task.target));
        let started = crate::ui::local_time(&task.created_utc);
        let (icon, tone, detail) = match task.state {
            TaskState::Running => (Icon::Loader, Tone::Accent, started),
            TaskState::Completed => (Icon::CircleCheck, Tone::Ok, started),
            TaskState::Failed => (
                Icon::CircleX,
                Tone::Err,
                task.error.clone().unwrap_or(started),
            ),
        };
        let mut right = vec![ui.badge(task.node.as_str(), Tone::Neutral)];
        if task.state == TaskState::Running {
            let share = (task.total_bytes > 0)
                .then(|| crate::ui::share(task.done_bytes as f64, task.total_bytes as f64));
            right.extend(progress(ui, share));
        }
        entries.push(ui.entry(icon, tone, name, detail, right));
    }
    let content = if entries.is_empty() {
        ui.empty(Icon::ListChecks, say!(ui, "tasks-empty"))
    } else {
        ui.list(entries)
    };
    let tokens = ui.tokens;
    container(ui.scroll(container(content).padding(Padding::from([6, 18]))))
        .width(Length::Fill)
        .height(190)
        .style(move |_| container::Style {
            background: Some(tokens.surface.into()),
            ..container::Style::default()
        })
        .into()
}

fn progress<'a>(ui: Ui<'a>, share: Option<f32>) -> Vec<View<'a>> {
    match share {
        Some(share) => vec![
            ui.bar_of(share, ui.tokens.accent, 180),
            ui.mono(format!("{:.0}%", share * 100.0)).width(42).into(),
        ],
        None => vec![ui.small(say!(ui, "job-working")).into()],
    }
}

fn view_overlay<'a>(app: &'a App, base: View<'a>) -> View<'a> {
    let ui = app.ui();
    match &app.overlay {
        None => stack![base].into(),
        Some(Overlay::Form(form)) => {
            let width = if form.steps.is_empty() { 520.0 } else { 720.0 };
            ui.dialog(base, form.view(ui), width, Message::Nothing)
        }
        Some(Overlay::Palette(palette)) => {
            ui.dialog(base, palette.view(ui), 620.0, Message::CloseDialog)
        }
        Some(Overlay::Secret { about, value, next }) => {
            let copy = Message::Copy(value.clone());
            let next = match next {
                Some(dialog) => Message::Ask(dialog.clone()),
                None => Message::CloseDialog,
            };
            let value = container(ui.mono(value.as_str()).wrapping(text::Wrapping::Glyph))
                .padding(12)
                .width(Length::Fill)
                .style(move |_| framed(ui.tokens.canvas, ui.tokens.border, 8.0));
            let content = column![
                row![
                    ui.icon(Icon::KeyRound, 18.0, ui.tokens.accent),
                    ui.title(say!(ui, "secret-title")),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                ui.body(ui.text.get(about)),
                value,
                row![
                    ui.secondary(Icon::Copy, say!(ui, "copy"), copy),
                    space::horizontal(),
                    ui.primary(Icon::Check, say!(ui, "secret-kept"), next),
                ],
            ]
            .spacing(14);
            // Not closed by accident.
            ui.dialog(
                base,
                container(content).padding(20),
                520.0,
                Message::Nothing,
            )
        }
        Some(Overlay::Menu(menu)) => {
            let tokens = ui.tokens;
            let content = match menu {
                Menu::Create => view_create(ui),
                Menu::Alerts => view_alerts(app),
                Menu::Account => view_account(app),
            };
            // Below the button that has opened it.
            let (width, right) = match menu {
                Menu::Create => (300, 330.0),
                Menu::Alerts => (460, 110.0),
                Menu::Account => (300, 18.0),
            };
            let panel = container(content)
                .width(width)
                .padding(8)
                .style(move |_| framed(tokens.elevated, tokens.platinum, 12.0));
            let layer = container(opaque(panel))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::End)
                .padding(Padding::ZERO.top(56).right(right));
            stack![
                base,
                opaque(mouse_area(layer).on_press(Message::CloseDialog))
            ]
            .into()
        }
    }
}

fn menu_entry<'a>(
    ui: Ui<'a>,
    icon: Icon,
    name: String,
    detail: Option<String>,
    message: Message,
) -> View<'a> {
    let mut about = column![ui.name(name)].spacing(2);
    if let Some(detail) = detail {
        about = about.push(ui.small(detail));
    }
    let content = row![ui.icon(icon, 16.0, ui.tokens.accent), about]
        .spacing(11)
        .align_y(Alignment::Center);
    ui.choice(content, false, message).into()
}

fn view_create(ui: Ui<'_>) -> View<'_> {
    use crate::dialogs::New;
    let entries = [
        (
            Icon::Monitor,
            say!(ui, "create-vm"),
            say!(ui, "create-vm-about"),
            New::Vm,
        ),
        (
            Icon::Box,
            say!(ui, "create-ct"),
            say!(ui, "create-ct-about"),
            New::Container,
        ),
        (
            Icon::Boxes,
            say!(ui, "create-stack"),
            say!(ui, "create-stack-about"),
            New::Stack,
        ),
    ];
    let entries = entries.into_iter().map(|(icon, name, about, new)| {
        menu_entry(
            ui,
            icon,
            name,
            Some(about),
            Message::Ask(Dialog::Create(new)),
        )
    });
    Column::with_children(entries).spacing(2).into()
}

fn view_account(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut list = column![].spacing(2);
    if let Some(session) = &app.session {
        let user = &session.user;
        let about = row![
            ui.icon(Icon::User, 18.0, ui.tokens.accent),
            column![
                ui.name(user.username.as_str()),
                ui.small(role_name(ui, user.role)),
            ]
            .spacing(2),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        list = list.push(container(about).padding(10)).push(ui.line());
    }
    let password = Message::Ask(Dialog::Password);
    list = list.push(menu_entry(
        ui,
        Icon::KeyRound,
        say!(ui, "change-password"),
        None,
        password,
    ));
    let second = Message::Ask(Dialog::SecondFactor);
    list = list.push(menu_entry(
        ui,
        Icon::ShieldCheck,
        say!(ui, "second-factor"),
        None,
        second,
    ));
    list.push(menu_entry(
        ui,
        Icon::LogOut,
        say!(ui, "log-out"),
        None,
        Message::LogOut,
    ))
    .into()
}

fn view_alerts(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut entries = Vec::new();
    if let Some(cluster) = &app.data.cluster.value {
        for problem in &cluster.problems {
            let title = say!(ui, "cluster-problem");
            entries.push(ui.entry(
                Icon::TriangleAlert,
                Tone::Warn,
                title,
                problem.clone(),
                vec![],
            ));
        }
    }
    entries.extend(
        app.data
            .open_approvals()
            .map(|ticket| approval(app, ticket)),
    );
    let notices = app.data.notices.value.iter();
    let notices = notices.flat_map(|feed| feed.notices.iter().rev());
    entries.extend(
        notices
            .filter(|notice| crate::notices::is_shown(notice))
            .take(30)
            .map(|notice| crate::notices::entry(ui, notice)),
    );
    if entries.is_empty() {
        return ui.empty(Icon::Bell, say!(ui, "alerts-none"));
    }
    container(ui.scroll(container(ui.list(entries)).padding(8)))
        .max_height(460)
        .into()
}

/// What someone else has to approve. Newer servers may ask for more.
fn asked_action(ui: Ui<'_>, action: &str) -> String {
    match action {
        "workload.delete" => say!(ui, "asks-workload-delete"),
        "workload.stop" => say!(ui, "asks-workload-stop"),
        "workload.isolate" => say!(ui, "asks-workload-isolate"),
        "workload.exec" => say!(ui, "asks-workload-exec"),
        "workload.detach" => say!(ui, "asks-workload-detach"),
        "workload.restore_snapshot" => say!(ui, "asks-workload-restore"),
        "workload.delete_snapshot" => say!(ui, "asks-snapshot-delete"),
        "vapp.stop" => say!(ui, "asks-vapp-stop"),
        "schedule.create" => say!(ui, "asks-schedule-create"),
        "node.power_off" => say!(ui, "asks-node-power-off"),
        "node.remove" => say!(ui, "asks-node-remove"),
        "node.confirm_down" => say!(ui, "asks-node-confirm-down"),
        "replica.delete" => say!(ui, "asks-replica-delete"),
        "backup.delete" => say!(ui, "asks-backup-delete"),
        "backup.forget_repository" => say!(ui, "asks-backup-forget"),
        _ => action.to_owned(),
    }
}

/// Someone wants to do something dangerous.
pub fn approval<'a>(app: &'a App, ticket: &'a whiter_core::JitApproval) -> View<'a> {
    use crate::work::{Call, Operation};
    use whiter_client::{ApiRequest, Method};
    let ui = app.ui();
    let action = asked_action(ui, &ticket.action);
    let title = format!("{}: {action}", ticket.requested_by);
    let detail = format!(
        "{} - {}",
        app.describe_target(&ticket.target),
        crate::ui::local_time(&ticket.expires_utc),
    );
    let id = ticket.id.to_string();
    let answer = |verb: &str, title: String| {
        let request = ApiRequest::new(Method::POST, &["jit", "requests", &id, verb]);
        let operation = Operation::new(title, Call::Plain(request));
        Message::Run(operation.outdates(&[crate::data::Topic::Approvals]))
    };
    let mut right = Vec::new();
    let is_own = app
        .session
        .as_ref()
        .is_some_and(|session| session.user.username == ticket.requested_by);
    if app.is_admin() && !is_own {
        let approve = say!(ui, "approve");
        let message = answer("approve", format!("{approve}: {action}"));
        right.push(ui.primary(Icon::Check, approve, message));
        let deny = say!(ui, "deny");
        let message = answer("deny", format!("{deny}: {action}"));
        right.push(ui.danger(Icon::Ban, deny, message));
    }
    ui.entry(Icon::ShieldAlert, Tone::Warn, title, detail, right)
}

impl App {
    /// Targets of approvals and of the audit log contain ids, which tell nothing to people.
    pub fn describe_target(&self, target: &str) -> String {
        let known = self.data.workloads.all().iter();
        let mut known = known.filter(|workload| target.contains(&workload.id.to_string()));
        match known.next() {
            Some(workload) => format!("{} ({})", workload.name, workload.vmid),
            None => target.to_owned(),
        }
    }
}

/// Texts for [`Overlay::Secret`].
pub const TOKEN: &str = key!("secret-token");
pub const RECOVERY_KEY: &str = key!("secret-recovery-key");
pub const TOTP: &str = key!("secret-totp");
