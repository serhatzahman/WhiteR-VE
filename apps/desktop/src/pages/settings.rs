//! How the application looks, and everything that is set up once for a cluster.

use iced::widget::{button, column, container, row, space};
use iced::{Alignment, Border, Length, Padding};
use whiter_client::{ApiRequest, Method};
use whiter_core::{AccentColor, SecretKind, ThemeMode};

use crate::app::{App, Message, Preference};
use crate::data::{BootEnvironment, CatalogItem, LibraryItem, Topic};
use crate::dialogs::Dialog;
use crate::form::{object, tick};
use crate::i18n::Language;
use crate::icons::Icon;
use crate::say;
use crate::theme::{ACCENTS, accent_color};
use crate::ui::{CONTROL_RADIUS, GAP, Kind, Tone, Ui, View, local_time};
use crate::work::{Call, Operation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Appearance,
    Access,
    Vault,
    Alerts,
    Schedules,
    Images,
    Hosts,
}

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut sections = vec![
        (say!(ui, "appearance"), Section::Appearance),
        (say!(ui, "access"), Section::Access),
        (say!(ui, "vault"), Section::Vault),
        (say!(ui, "alerts-and-energy"), Section::Alerts),
        (say!(ui, "schedules"), Section::Schedules),
        (say!(ui, "images"), Section::Images),
    ];
    if app.is_admin() {
        sections.push((say!(ui, "hosts"), Section::Hosts));
    }
    let sections = sections
        .into_iter()
        .map(|(name, section)| (name, section == app.settings, Message::Settings(section)));
    let content = match app.settings {
        Section::Appearance => view_appearance(app),
        Section::Access => view_access(app),
        Section::Vault => view_vault(app),
        Section::Alerts => view_alerts(app),
        Section::Schedules => view_schedules(app),
        Section::Images => view_images(app),
        Section::Hosts => view_hosts(app),
    };
    column![
        ui.page_head(say!(ui, "tab-settings"), None, Vec::new()),
        ui.tabs(sections.collect()),
        ui.page(content),
    ]
    .spacing(20)
    .into()
}

fn nothing<'a>() -> View<'a> {
    space::horizontal().width(0).into()
}

fn trash<'a>(ui: Ui<'a>, dialog: Dialog) -> View<'a> {
    ui.icon_button(Icon::Trash2, say!(ui, "remove"), Some(Message::Ask(dialog)))
}

fn add<'a>(ui: Ui<'a>, is_allowed: bool, dialog: Dialog) -> View<'a> {
    let message = is_allowed.then_some(Message::Ask(dialog));
    ui.button(Some(Icon::Plus), say!(ui, "add"), Kind::Primary, message)
}

/// Entries, or why there are none.
fn list<'a>(
    ui: Ui<'a>,
    error: Option<&'a String>,
    entries: Vec<View<'a>>,
    empty: (Icon, String),
) -> View<'a> {
    match error {
        Some(error) => ui.notice(Icon::Info, Tone::Neutral, error.clone()),
        None if entries.is_empty() => ui.empty(empty.0, empty.1),
        None => ui.list(entries),
    }
}

fn accent_name(ui: Ui<'_>, accent: AccentColor) -> String {
    match accent {
        AccentColor::Platinum => say!(ui, "accent-platinum"),
        AccentColor::Silver => say!(ui, "accent-silver"),
        AccentColor::IceBlue => say!(ui, "accent-ice-blue"),
        AccentColor::Emerald => say!(ui, "accent-emerald"),
        AccentColor::Violet => say!(ui, "accent-violet"),
        AccentColor::Amber => say!(ui, "accent-amber"),
        AccentColor::Crimson => say!(ui, "accent-crimson"),
    }
}

fn view_appearance(app: &App) -> View<'_> {
    let ui = app.ui();
    let prefs = &app.prefs;
    let change = Message::Change;
    let themes = [
        (say!(ui, "theme-dark"), ThemeMode::DarkPureBlack),
        (say!(ui, "theme-light"), ThemeMode::LightPureWhite),
        (say!(ui, "theme-system"), ThemeMode::System),
    ]
    .map(|(name, theme)| (name, theme == prefs.theme, change(Preference::Theme(theme))));
    let accents = ACCENTS.map(|accent| {
        let color = accent_color(accent, ui.tokens.is_dark);
        let is_active = accent == prefs.accent;
        let name = accent_name(ui, accent);
        let swatch = container(space::horizontal())
            .width(14)
            .height(14)
            .style(move |_| container::Style {
                background: Some(color.into()),
                border: Border::default().rounded(4),
                ..container::Style::default()
            });
        let line = row![swatch, ui.body(name).size(13)]
            .spacing(8)
            .align_y(Alignment::Center);
        let tokens = ui.tokens;
        button(line)
            .padding(Padding::from([6, 11]))
            .style(move |_, status| {
                let is_hot = matches!(status, button::Status::Hovered);
                let line = match (is_active, is_hot) {
                    (true, _) => tokens.accent,
                    (false, true) => tokens.muted,
                    (false, false) => tokens.platinum,
                };
                button::Style {
                    background: Some(tokens.surface.into()),
                    border: Border::default()
                        .rounded(CONTROL_RADIUS)
                        .width(1)
                        .color(line),
                    ..button::Style::default()
                }
            })
            .on_press(change(Preference::Accent(accent)))
            .into()
    });
    let languages = Language::ALL.map(|language| {
        let name = match language {
            Language::Tr => "Türkçe",
            Language::En => "English",
        };
        let is_active = language == prefs.language;
        (
            name.to_owned(),
            is_active,
            change(Preference::Language(language)),
        )
    });
    let sizes = [90, 100, 110, 125, 150].map(|zoom| {
        (
            ui.percent(f32::from(zoom)),
            zoom == prefs.zoom,
            change(Preference::Zoom(zoom)),
        )
    });
    let looks = column![
        view_line(ui, say!(ui, "theme"), ui.pills(themes.into())),
        view_line(
            ui,
            say!(ui, "accent"),
            row(accents).spacing(8).wrap().into()
        ),
        view_line(ui, say!(ui, "language"), ui.pills(languages.into())),
        view_line(ui, say!(ui, "zoom"), ui.pills(sizes.into())),
    ]
    .spacing(16);
    let looks = ui.section(say!(ui, "appearance"), nothing(), looks);

    let mut session = column![tick(
        ui,
        say!(ui, "remember-login"),
        prefs.remember,
        move |is_on| { change(Preference::Remember(is_on)) }
    )]
    .spacing(12);
    session = session.push(ui.small(say!(ui, "remember-login-hint")));
    let clusters = app.profiles.clusters.keys().map(|name| {
        let current = app
            .session
            .as_ref()
            .is_some_and(|session| session.client.name() == name);
        let right = if current {
            vec![ui.badge(say!(ui, "connected"), Tone::Ok)]
        } else {
            let forget = Some(Message::ForgetCluster(name.clone()));
            vec![ui.icon_button(Icon::Trash2, say!(ui, "remove"), forget)]
        };
        ui.entry(
            Icon::Server,
            Tone::Neutral,
            name.clone(),
            String::new(),
            right,
        )
    });
    session = session.push(ui.list(clusters.collect()));
    let session = ui.section(say!(ui, "saved-clusters"), nothing(), session);
    column![looks, session].spacing(GAP).max_width(920).into()
}

fn view_line<'a>(ui: Ui<'a>, name: String, content: View<'a>) -> View<'a> {
    row![ui.body(name).width(170), content]
        .spacing(GAP)
        .align_y(Alignment::Center)
        .into()
}

fn view_access(app: &App) -> View<'_> {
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
            "{vcpus} / {} vCPU · {} / {} RAM · {} GB",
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
    let add = add(ui, is_admin, Dialog::Quota(None));
    let projects = ui.section(say!(ui, "projects"), add, projects);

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
            (say!(ui, "projects"), user.allowed_projects.join(", ")),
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
    let own = ui.section(say!(ui, "account"), nothing(), own);
    let mut right = column![own].spacing(GAP).width(Length::FillPortion(1));
    if is_admin {
        let people = column![
            ui.body(say!(ui, "users-note")),
            row![
                ui.secondary(Icon::Plus, say!(ui, "user-add"), Message::Ask(Dialog::User)),
                ui.danger(
                    Icon::Ban,
                    say!(ui, "user-disable"),
                    Message::Ask(Dialog::DisableUser)
                ),
            ]
            .spacing(8),
        ]
        .spacing(12);
        right = right.push(ui.section(say!(ui, "users"), nothing(), people));
    }
    row![column![projects].width(Length::FillPortion(1)), right]
        .spacing(GAP)
        .into()
}

fn secret_name(ui: Ui<'_>, kind: SecretKind) -> String {
    match kind {
        SecretKind::SshKey => say!(ui, "secret-ssh-key"),
        SecretKind::TailscaleAuthKey => say!(ui, "tailscale-key"),
        SecretKind::S3Credential => "S3".to_owned(),
        SecretKind::WebhookToken => "Webhook".to_owned(),
        SecretKind::GuestPassword => say!(ui, "secret-guest-password"),
        SecretKind::HypervisorPassword => say!(ui, "secret-hypervisor"),
        SecretKind::RegistryPassword => say!(ui, "secret-registry"),
        SecretKind::StackSecret => say!(ui, "secret-stack"),
    }
}

fn view_vault(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.secrets;
    let shown = slot
        .all()
        .iter()
        .filter(|secret| app.shows(&secret.project_id));
    let entries = shown.map(|secret| {
        let detail = format!(
            "{} · {}",
            secret.project_id,
            local_time(&secret.created_utc)
        );
        let mut right = vec![ui.badge(secret_name(ui, secret.kind), Tone::Neutral)];
        if app.can_operate() {
            right.push(trash(
                ui,
                Dialog::DeleteSecret(secret.id, secret.name.clone()),
            ));
        }
        ui.entry(
            Icon::FileKey,
            Tone::Accent,
            secret.name.clone(),
            detail,
            right,
        )
    });
    let empty = (Icon::FileKey, say!(ui, "secrets-empty"));
    let content = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let note = ui.notice(Icon::Lock, Tone::Neutral, say!(ui, "vault-note"));
    let add = add(ui, app.can_operate(), Dialog::Secret);
    ui.section(say!(ui, "vault"), add, column![note, content].spacing(8))
        .into()
}

fn view_alerts(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.alerts;
    let entries = slot.all().iter().map(|rule| {
        let (name, limit) = crate::notices::measured(ui, rule.metric, rule.threshold);
        let seconds = say!(ui, "for-seconds", count = rule.duration_secs);
        let detail = format!("{seconds} · {}", rule.project_id);
        let mut right = Vec::new();
        if !rule.enabled {
            right.push(ui.badge(say!(ui, "disabled"), Tone::Warn));
        }
        if app.can_operate() {
            right.push(trash(ui, Dialog::DeleteAlert(rule.id)));
        }
        let name = format!("{name} > {limit}");
        ui.entry(Icon::Bell, Tone::Accent, name, detail, right)
    });
    let empty = (Icon::Bell, say!(ui, "alert-rules-empty"));
    let rules = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let add = add(ui, app.can_operate(), Dialog::Alert);
    let rules = ui.section(say!(ui, "alert-rules"), add, rules);

    let energy = &app.data.energy;
    let content = if let Some(known) = &energy.value {
        let watts = known
            .watts
            .map_or_else(|| "–".to_owned(), |watts| format!("{watts:.0} W"));
        let mut facts = vec![
            (say!(ui, "power-now"), watts),
            (
                say!(ui, "energy-used"),
                format!("{} kWh", ui.decimal(known.kwh, 1)),
            ),
            (
                say!(ui, "since"),
                known.since.format("%d.%m.%Y").to_string(),
            ),
        ];
        if let Some(price) = &known.price {
            let cost = known.cost.unwrap_or(0.0);
            facts.push((
                say!(ui, "energy-cost"),
                format!("{} {}", ui.decimal(cost, 2), price.currency),
            ));
            let price = format!("{} {} / kWh", ui.decimal(price.per_kwh, 2), price.currency);
            facts.push((say!(ui, "energy-price"), price));
        }
        ui.facts(facts)
    } else {
        list(
            ui,
            energy.error.as_ref(),
            Vec::new(),
            (Icon::Zap, say!(ui, "loading")),
        )
    };
    let price = app.is_admin().then_some(Message::Ask(Dialog::EnergyPrice));
    let price = ui.button(
        Some(Icon::Pencil),
        say!(ui, "energy-price"),
        Kind::Secondary,
        price,
    );
    let energy = ui.section(say!(ui, "energy"), price, content);
    row![
        column![rules].width(Length::FillPortion(3)),
        column![energy].width(Length::FillPortion(2)),
    ]
    .spacing(GAP)
    .into()
}

fn view_schedules(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.schedules;
    let entries = slot.all().iter().map(|schedule| {
        let what = schedule
            .action
            .get("do")
            .and_then(serde_json::Value::as_str);
        let what = match what.unwrap_or_default() {
            "start_workloads" => say!(ui, "do-start-workloads"),
            "stop_workloads" => say!(ui, "do-stop-workloads"),
            "enter_maintenance" => say!(ui, "maintenance-enter"),
            "leave_maintenance" => say!(ui, "maintenance-leave"),
            "power_off_node" => say!(ui, "do-power-off"),
            "power_on_node" => say!(ui, "do-power-on"),
            other => other.to_owned(),
        };
        let mut detail = format!("{what} · {}", schedule.calendar);
        if let Some(next) = &schedule.next_run_local {
            let next = say!(ui, "next-run", time = local_time(next));
            detail = format!("{detail} · {next}");
        }
        let mut tone = Tone::Accent;
        if let Some(error) = &schedule.last_error {
            detail = format!("{detail} · {error}");
            tone = Tone::Err;
        }
        let mut right = Vec::new();
        if app.can_operate() {
            let path = ["cluster", "schedules", &schedule.id.to_string()];
            let verb = if schedule.enabled {
                say!(ui, "disable")
            } else {
                say!(ui, "enable")
            };
            let body = object([("enabled", (!schedule.enabled).into())]);
            let request = ApiRequest::new(Method::PUT, &path).body(body);
            let switch = Operation::new(format!("{verb}: {}", schedule.name), Call::Plain(request));
            let switch = Message::Run(switch.outdates(&[Topic::Schedules]));
            let label = String::new();
            right.push(ui.toggle(label, schedule.enabled, Some(move |_| switch.clone())));
            right.push(trash(
                ui,
                Dialog::DeleteSchedule(schedule.id, schedule.name.clone()),
            ));
        }
        ui.entry(Icon::Calendar, tone, schedule.name.clone(), detail, right)
    });
    let empty = (Icon::Calendar, say!(ui, "schedules-empty"));
    let content = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let add = add(ui, app.can_operate(), Dialog::Schedule);
    ui.section(say!(ui, "schedules"), add, content).into()
}

/// Which host the lists below are about.
fn view_host_choice(app: &App) -> View<'_> {
    let ui = app.ui();
    // Without a choice it is the one that is connected, which tells its name.
    let own = app
        .data
        .health
        .value
        .as_ref()
        .map(|health| health.node.as_str());
    let current = app.host.as_deref().or(own);
    let hosts = app.data.nodes().iter().map(|node| {
        let is_active = current == Some(node.name.as_str());
        (
            node.name.clone(),
            is_active,
            Message::Host(node.name.clone()),
        )
    });
    row![ui.small(say!(ui, "host")), ui.pills(hosts.collect())]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
}

fn view_images(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.library;
    let entries = slot.all().iter().map(|item| view_file(app, item));
    let empty = (Icon::Library, say!(ui, "library-empty"));
    let files = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let upload = app.is_admin().then_some(Message::Ask(Dialog::Upload));
    let upload = ui.button(
        Some(Icon::Upload),
        say!(ui, "upload"),
        Kind::Primary,
        upload,
    );
    let files = ui.section(say!(ui, "library"), upload, files);

    let slot = &app.data.catalog;
    let entries = slot.all().iter().map(|item| view_offer(app, item));
    let empty = (Icon::Download, say!(ui, "catalog-empty"));
    let offers = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let offers = ui.section(say!(ui, "catalog"), nothing(), offers);
    column![
        view_host_choice(app),
        row![
            column![files].width(Length::FillPortion(1)),
            column![offers].width(Length::FillPortion(1)),
        ]
        .spacing(GAP),
    ]
    .spacing(GAP)
    .into()
}

fn view_file<'a>(app: &'a App, item: &'a LibraryItem) -> View<'a> {
    let ui = app.ui();
    let (icon, kind) = match item.kind.as_str() {
        "iso" => (Icon::Disc3, "ISO".to_owned()),
        "image" => (Icon::HardDrive, say!(ui, "file-image")),
        "container_template" => (Icon::Container, say!(ui, "file-template")),
        "container_image" => (Icon::Container, say!(ui, "file-container-image")),
        other => (Icon::Library, other.to_owned()),
    };
    let detail = format!("{kind} · {}", ui.bytes(item.size_bytes));
    let mut right = Vec::new();
    if app.is_admin() {
        right.push(trash(
            ui,
            Dialog::DeleteFile(item.kind.clone(), item.name.clone()),
        ));
    }
    ui.entry(icon, Tone::Accent, item.name.clone(), detail, right)
}

fn view_offer<'a>(app: &'a App, item: &'a CatalogItem) -> View<'a> {
    let ui = app.ui();
    let digest = item.sha256.get(..16).unwrap_or(&item.sha256);
    let size = ui.bytes(item.size_bytes);
    let detail = format!("{} · {size} · SHA-256 {digest}", item.arch);
    let right = if item.in_library {
        ui.badge(say!(ui, "in-library"), Tone::Ok)
    } else {
        let title = say!(ui, "job-download", name = item.name);
        let path = ["catalog", &item.id, "download"];
        let request = ApiRequest::new(Method::POST, &path).on(app.host.as_deref());
        let download = Operation::new(title, Call::Plain(request));
        let download = Message::Run(download.outdates(&[Topic::Library, Topic::Catalog]));
        let download = app.is_admin().then_some(download);
        ui.icon_button(Icon::Download, say!(ui, "download"), download)
    };
    let name = format!("{} {}", item.name, item.version);
    let icon = if item.kind == "container_template" {
        Icon::Container
    } else {
        Icon::HardDrive
    };
    ui.entry(icon, Tone::Accent, name, detail, vec![right])
}

fn view_hosts(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.health;
    let disks = slot
        .value
        .iter()
        .flat_map(|health| &health.disks)
        .map(|disk| {
            let mut detail = format!("{} · {}", disk.device, ui.bytes(disk.capacity_bytes));
            if let Some(degrees) = disk.temperature_c {
                detail = format!("{detail} · {degrees} °C");
            }
            let (tone, state) = match (disk.failing, disk.remaining_pct) {
                (true, _) => (Tone::Err, say!(ui, "disk-failing")),
                (false, Some(left)) if left < 20 => (Tone::Warn, ui.percent(f32::from(left))),
                (false, Some(left)) => (Tone::Ok, ui.percent(f32::from(left))),
                (false, None) => (Tone::Ok, say!(ui, "disk-healthy")),
            };
            let right = vec![ui.badge(state, tone)];
            ui.entry(Icon::HardDrive, tone, disk.model.clone(), detail, right)
        });
    let empty = (Icon::HardDrive, say!(ui, "disks-empty"));
    let disks = list(ui, slot.error.as_ref(), disks.collect(), empty);
    let state = slot.value.as_ref().map(|health| {
        let watts = health
            .watts
            .map_or_else(String::new, |watts| format!(" · {watts:.0} W"));
        {
            let score = ui.percent(f32::from(health.score));
            ui.small(format!("SMART {score}{watts}")).into()
        }
    });
    let disks = ui.section(say!(ui, "disks"), state.unwrap_or_else(nothing), disks);

    let pools = app.data.pools.all().iter().map(|pool| {
        let used = pool.total_bytes.saturating_sub(pool.available_bytes);
        let detail = format!("{} / {}", ui.bytes(used), ui.bytes(pool.total_bytes));
        let share = crate::ui::share(used as f64, pool.total_bytes as f64);
        let mut right = vec![ui.bar(share, 110)];
        if pool.shared {
            right.push(ui.badge(say!(ui, "shared"), Tone::Neutral));
        }
        let tone = if pool.online { Tone::Ok } else { Tone::Err };
        ui.entry(Icon::Database, tone, pool.name.clone(), detail, right)
    });
    let empty = (Icon::Database, say!(ui, "pools-empty"));
    let pools = list(ui, app.data.pools.error.as_ref(), pools.collect(), empty);
    let pools = ui.section(say!(ui, "storage-pools"), nothing(), pools);

    let slot = &app.data.environments;
    let entries = slot
        .all()
        .iter()
        .map(|environment| view_environment(app, environment));
    let empty = (Icon::History, say!(ui, "boot-environments-empty"));
    let environments = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let add = add(ui, slot.error.is_none(), Dialog::BootEnvironment);
    let title = say!(ui, "boot-environments");
    let environments = ui.section(title, add, environments);

    let backup = Message::Ask(Dialog::ConfigBackup);
    let backup = ui.secondary(Icon::Download, say!(ui, "download"), backup);
    let note = ui.body(say!(ui, "config-backup-about"));
    let config = ui.section(say!(ui, "config-backup"), backup, note);
    column![
        view_host_choice(app),
        row![
            column![disks, pools]
                .spacing(GAP)
                .width(Length::FillPortion(1)),
            column![environments, config]
                .spacing(GAP)
                .width(Length::FillPortion(1)),
        ]
        .spacing(GAP),
    ]
    .spacing(GAP)
    .into()
}

fn view_environment<'a>(app: &'a App, environment: &'a BootEnvironment) -> View<'a> {
    let ui = app.ui();
    let mut right = Vec::new();
    if environment.running {
        right.push(ui.badge(say!(ui, "status-running"), Tone::Ok));
    }
    if environment.default {
        right.push(ui.badge(say!(ui, "boot-default"), Tone::Neutral));
    }
    if environment.next {
        right.push(ui.badge(say!(ui, "boot-next"), Tone::Accent));
    }
    let on_host = |path: &[&str], title: String| {
        let request = ApiRequest::new(Method::POST, path).on(app.host.as_deref());
        let operation = Operation::new(title, Call::Plain(request));
        Message::Run(operation.outdates(&[Topic::Environments]))
    };
    let name = environment.name.as_str();
    if environment.running && !environment.default {
        let label = say!(ui, "boot-keep");
        let keep = on_host(
            &["host", "keep-boot-environment"],
            format!("{label}: {name}"),
        );
        right.push(ui.secondary(Icon::Check, label, keep));
    }
    if !environment.running {
        let label = say!(ui, "boot-try");
        let path = ["host", "boot-environments", name, "try"];
        let attempt = on_host(&path, format!("{label}: {name}"));
        right.push(ui.icon_button(Icon::RotateCcw, label, Some(attempt)));
        if !environment.default {
            right.push(trash(ui, Dialog::DeleteBootEnvironment(name.to_owned())));
        }
    }
    let tone = if environment.running {
        Tone::Ok
    } else {
        Tone::Neutral
    };
    let detail = ui.bytes(environment.used_bytes);
    ui.entry(Icon::History, tone, name.to_owned(), detail, right)
}
