//! Applications that are installed with a few answers.

use iced::widget::{column, container, grid, row, space};
use iced::{Alignment, Length, Padding};
use whiter_client::{ApiRequest, AppOffer, InstalledApp, Method, Words};
use whiter_core::{Workload, WorkloadStatus};

use crate::app::{App, Message};
use crate::data::Topic;
use crate::dialogs::Dialog;
use crate::i18n::Language;
use crate::icons::Icon;
use crate::say;
use crate::shell::page_head;
use crate::ui::{GAP, Kind, Tone, Ui, View, local_time};
use crate::work::{Call, Operation};

const CARD: f32 = 360.0;
const CARD_HEIGHT: f32 = 200.0;

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let mut content = column![].spacing(GAP);
    let project = app.project.as_deref();
    let installed: Vec<View<'_>> = app
        .data
        .installed
        .all()
        .iter()
        .filter(|known| project.is_none_or(|project| known.project_id == project))
        .map(|known| view_installed(app, known))
        .collect();
    // Stacks that somebody has written can have newer images, too.
    let has_app = |vmid| app.data.installed.all().iter().any(|one| one.vmid == vmid);
    let others = stacks(app).filter(|known| !has_app(known.vmid));
    let others = others.filter(|known| {
        let updates = app.data.updates_of(known.vmid);
        updates.is_some_and(|known| !known.images.is_empty())
    });
    let others: Vec<View<'_>> = others.map(|known| view_stack(app, known)).collect();
    if !installed.is_empty() || !others.is_empty() {
        let list = ui.list(installed.into_iter().chain(others).collect());
        let running = stacks(app).filter(|known| known.status == WorkloadStatus::Running);
        let checks: Vec<_> = running.map(check_call).collect();
        let check = (app.can_operate() && !checks.is_empty()).then(|| {
            let operation = Operation::each(say!(ui, "app-check"), checks, false);
            Message::Run(operation.outdates(&[Topic::AppUpdates]))
        });
        let check = ui.button(
            Some(Icon::RefreshCw),
            say!(ui, "app-check"),
            Kind::Secondary,
            check,
        );
        content = content.push(ui.section(say!(ui, "apps-installed"), check, list));
    }
    let slot = &app.data.apps;
    content = content.push(if let Some(error) = &slot.error {
        ui.notice(Icon::TriangleAlert, Tone::Err, error.clone())
    } else {
        let cards = slot.all().iter().map(|offer| view_offer(app, offer));
        grid(cards)
            .fluid(CARD)
            .height(Length::Shrink)
            .spacing(GAP)
            .into()
    });
    let about = ui.body(say!(ui, "apps-about")).color(ui.tokens.muted);
    let count = app.data.installed.all().iter();
    let count = count.filter(|known| project.is_none_or(|project| known.project_id == project));
    let count = count.count();
    let updates = stacks(app).filter(|known| {
        let updates = app.data.updates_of(known.vmid);
        updates.is_some_and(|known| !known.images.is_empty())
    });
    let updates = updates.count();
    let verdict = match (count, updates) {
        (0, 0) => say!(ui, "apps-none"),
        (_, 0) => say!(ui, "apps-verdict", count = count),
        _ => say!(ui, "apps-verdict-updates", count = count, updates = updates),
    };
    let head = page_head(app, verdict, Some(about.into()), Vec::new());
    column![head, ui.page(content)].spacing(16).into()
}

fn stacks(app: &App) -> impl Iterator<Item = &Workload> {
    let all = app.data.workloads.all().iter();
    all.filter(|known| known.stack.is_some() && app.shows(&known.project_id))
}

/// Asks the registries about its images.
fn check_call(workload: &Workload) -> (String, Call) {
    let path = ["workloads", &workload.vmid.to_string(), "update", "check"];
    let request = ApiRequest::new(Method::POST, &path);
    (workload.name.clone(), Call::Plain(request))
}

pub fn check(ui: Ui<'_>, workload: &Workload) -> Message {
    let (name, call) = check_call(workload);
    let operation = Operation::new(format!("{name}: {}", say!(ui, "app-check-one")), call);
    let operation = operation.summed_up(|text, answer| {
        let problem = answer.get("problem").and_then(serde_json::Value::as_str);
        let images = answer.get("images").and_then(serde_json::Value::as_array);
        match (problem, images) {
            (Some(problem), _) => {
                text.with(crate::key!("app-check-failed"), &[("problem", problem)])
            }
            (None, Some(images)) if !images.is_empty() => text.get(crate::key!("app-has-newer")),
            _ => text.get(crate::key!("app-is-current")),
        }
    });
    Message::Run(operation.outdates(&[Topic::AppUpdates]))
}

/// What is known about newer images, and whether there are some.
fn describe_updates(app: &App, vmid: u32) -> Option<(String, bool)> {
    let ui = app.ui();
    let known = app.data.updates_of(vmid)?;
    if !known.images.is_empty() {
        // The registry says nothing to most people.
        let short = |image: &str| {
            let image = image.trim_start_matches("docker.io/");
            image.trim_start_matches("library/").to_owned()
        };
        let images = known.images.iter().map(|one| short(&one.image));
        let images: std::collections::BTreeSet<String> = images.collect();
        let images: Vec<String> = images.into_iter().collect();
        return Some((say!(ui, "app-newer", images = images.join(", ")), true));
    }
    let words = match &known.problem {
        Some(problem) => say!(ui, "app-check-failed", problem = problem),
        None => say!(ui, "app-checked", time = local_time(&known.checked_utc)),
    };
    Some((words, false))
}

/// A line below another one, which stands out if there is something to do.
fn with_updates<'a>(app: &'a App, vmid: u32, entry: View<'a>) -> View<'a> {
    let ui = app.ui();
    let Some((words, is_newer)) = describe_updates(app, vmid) else {
        return entry;
    };
    let words = ui.small(words);
    let words = if is_newer {
        words.color(ui.tokens.text)
    } else {
        words
    };
    // Below the name, and not below the icon.
    let inset = Padding::ZERO.left(28).bottom(10);
    column![entry, container(words).padding(inset)].into()
}

fn update_button<'a>(app: &'a App, vmid: u32, is_running: bool) -> View<'a> {
    let ui = app.ui();
    let updates = app.data.updates_of(vmid);
    let kind = if updates.is_some_and(|known| !known.images.is_empty()) {
        Kind::Primary
    } else {
        Kind::Secondary
    };
    let update = is_running.then_some(Message::Ask(Dialog::UpdateStack(vmid)));
    ui.button(Some(Icon::RefreshCw), say!(ui, "app-update"), kind, update)
}

fn view_stack<'a>(app: &'a App, workload: &'a Workload) -> View<'a> {
    let ui = app.ui();
    let is_running = workload.status == WorkloadStatus::Running;
    let tone = if is_running { Tone::Ok } else { Tone::Neutral };
    let mut right = Vec::new();
    if app.can_operate() {
        right.push(update_button(app, workload.vmid, is_running));
    }
    let show = Message::Select(workload.vmid);
    right.push(ui.icon_button(Icon::Info, say!(ui, "details"), Some(show)));
    let entry = ui.entry(
        Icon::Layers,
        tone,
        workload.name.clone(),
        "Compose".to_owned(),
        right,
    );
    with_updates(app, workload.vmid, entry)
}

/// In the language of the reader.
pub fn words<'a>(ui: Ui<'_>, words: &'a Words) -> &'a str {
    match ui.text.language() {
        Language::Tr => &words.tr,
        Language::En => &words.en,
    }
}

/// Icons of what they are about, because the logos belong to others.
fn category(ui: Ui<'_>, name: &str) -> (Icon, String) {
    match name {
        "files" => (Icon::Cloud, say!(ui, "app-files")),
        "photos" => (Icon::Images, say!(ui, "app-photos")),
        "media" => (Icon::Clapperboard, say!(ui, "app-media")),
        "home" => (Icon::House, say!(ui, "app-home")),
        "security" => (Icon::KeyRound, say!(ui, "app-security")),
        "documents" => (Icon::FileText, say!(ui, "app-documents")),
        "news" => (Icon::Newspaper, say!(ui, "app-news")),
        "websites" => (Icon::Globe, say!(ui, "app-websites")),
        "development" => (Icon::GitBranch, say!(ui, "app-development")),
        "monitoring" => (Icon::ChartLine, say!(ui, "app-monitoring")),
        "automation" => (Icon::Workflow, say!(ui, "app-automation")),
        "games" => (Icon::Gamepad2, say!(ui, "app-games")),
        _ => (Icon::Boxes, say!(ui, "app-other")),
    }
}

fn view_offer<'a>(app: &'a App, offer: &'a AppOffer) -> View<'a> {
    let ui = app.ui();
    let (icon, kind) = category(ui, &offer.category);
    let size = say!(
        ui,
        "app-size",
        memory = ui.mebibytes(offer.memory_mib),
        disk = offer.disk_gib
    );
    let head = row![
        ui.tile(icon, ui.tokens.secondary),
        column![ui.name(offer.name.as_str()), ui.small(kind)].spacing(2),
        space::horizontal(),
        ui.icon_button(
            Icon::ExternalLink,
            say!(ui, "app-website"),
            Some(Message::Visit(offer.website.clone())),
        ),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let install = app
        .can_operate()
        .then(|| Message::Ask(Dialog::InstallApp(offer.id.clone())));
    let foot = row![
        ui.small(size),
        space::horizontal(),
        ui.button(None, say!(ui, "app-install"), Kind::Secondary, install),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let about = ui.body(words(ui, &offer.about)).color(ui.tokens.muted);
    let content = column![head, about, space::vertical(), foot].spacing(12);
    ui.card(content).height(CARD_HEIGHT).into()
}

fn view_installed<'a>(app: &'a App, known: &'a InstalledApp) -> View<'a> {
    let ui = app.ui();
    let offers = app.data.apps.all();
    let offer = offers.iter().find(|offer| offer.id == known.app);
    let workload = app.data.workload(known.vmid);
    let name = workload.map_or(known.app.as_str(), |workload| &workload.name);
    let icon = offer.map_or(Icon::Boxes, |offer| category(ui, &offer.category).0);
    let is_running = workload.is_some_and(|known| known.status == WorkloadStatus::Running);
    let tone = if is_running { Tone::Ok } else { Tone::Neutral };
    let endpoint = app
        .session
        .as_ref()
        .map_or("", |session| session.client.endpoint());

    let mut detail = vec![offer.map_or(known.app.clone(), |offer| offer.name.clone())];
    let mut right = Vec::new();
    for link in &known.links {
        let address = known.address(link, endpoint);
        detail.push(address.clone());
        if link.is_page() {
            let label = match &link.name {
                Some(name) => words(ui, name).to_owned(),
                None => say!(ui, "app-open"),
            };
            let open = is_running.then_some(Message::Visit(address));
            right.push(ui.button(Some(Icon::ExternalLink), label, Kind::Secondary, open));
        }
    }
    if app.can_operate() {
        right.push(update_button(app, known.vmid, is_running));
    }
    let show = Message::Select(known.vmid);
    right.push(ui.icon_button(Icon::Info, say!(ui, "details"), Some(show)));
    let entry = ui.entry(icon, tone, name.to_owned(), detail.join(", "), right);
    with_updates(app, known.vmid, entry)
}
