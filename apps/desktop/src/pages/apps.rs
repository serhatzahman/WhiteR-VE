//! Applications that are installed with a few answers.

use iced::widget::{column, grid, row, space};
use iced::{Alignment, Length, Padding};
use whiter_client::{AppOffer, InstalledApp, Words};
use whiter_core::WorkloadStatus;

use crate::app::{App, Message};
use crate::dialogs::Dialog;
use crate::i18n::Language;
use crate::icons::Icon;
use crate::say;
use crate::ui::{Kind, Tone, Ui, View, mebibytes};

const CARD: f32 = 360.0;
const CARD_HEIGHT: f32 = 164.0;

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    // The scroll bar has a place of its own.
    let mut content = column![].spacing(14).padding(Padding::ZERO.right(12.0));
    let project = app.project.as_deref();
    let installed: Vec<View<'_>> = app
        .data
        .installed
        .all()
        .iter()
        .filter(|known| project.is_none_or(|project| known.project_id == project))
        .map(|known| view_installed(app, known))
        .collect();
    if !installed.is_empty() {
        let list = ui.list(installed);
        content = content.push(ui.section(
            Icon::CircleCheck,
            say!(ui, "apps-installed"),
            space::horizontal().width(0),
            list,
        ));
    }
    let slot = &app.data.apps;
    content = content.push(if let Some(error) = &slot.error {
        ui.notice(Icon::TriangleAlert, Tone::Err, error.clone())
    } else {
        let cards = slot.all().iter().map(|offer| view_offer(app, offer));
        grid(cards)
            .fluid(CARD)
            .height(Length::Shrink)
            .spacing(14)
            .into()
    });
    ui.scroll(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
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
        memory = mebibytes(offer.memory_mib),
        disk = offer.disk_gib
    );
    let head = row![
        ui.icon(icon, 26.0, ui.tokens.accent),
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
        ui.button(
            Some(Icon::Download),
            say!(ui, "app-install"),
            Kind::Primary,
            install
        ),
    ]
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
        let update = Message::Ask(Dialog::UpdateStack(known.vmid));
        right.push(ui.icon_button(Icon::RefreshCw, say!(ui, "app-update"), Some(update)));
    }
    let show = Message::Show(known.vmid);
    right.push(ui.icon_button(Icon::Boxes, say!(ui, "app-show"), Some(show)));
    ui.entry(icon, tone, name.to_owned(), detail.join(" - "), right)
}
