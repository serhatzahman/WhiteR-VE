//! The whole application without a window: what is drawn, and what a click does.

use iced::{Settings, Size, window};
use iced_test::Simulator;
use whiter_core::{HistoryRange, ThemeMode};

use crate::app::{App, Menu, Message, Overlay, Page, Place, Preference};
use crate::dialogs::{Dialog, New};
use crate::i18n::Language;
use crate::pages::{network, overview, settings, topology, workload};
use crate::{palette, past, sample, theme};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn show(app: &App) -> Simulator<'_, Message> {
    show_in(app, Size::new(1440.0, 900.0))
}

fn show_in(app: &App, size: Size) -> Simulator<'_, Message> {
    let settings = Settings {
        fonts: theme::FONTS.map(Into::into).into(),
        default_font: theme::TEXT,
        ..Settings::default()
    };
    Simulator::with_size(settings, size, app.view(window::Id::unique()))
}

/// What happens after a click on a text. The window is high, so that less has to be scrolled to.
fn click(app: &App, text: &str) -> Result<Vec<Message>, iced_test::Error> {
    let mut shown = show_in(app, Size::new(1440.0, 1500.0));
    shown.click(text)?;
    Ok(shown.into_messages().collect())
}

/// A click and everything that follows from it, apart from answers of a server.
fn press(app: &mut App, text: &str) -> TestResult {
    let messages = click(app, text).map_err(|err| format!("{text}: {err}"))?;
    if messages.is_empty() {
        return Err(format!("nothing happens after a click on '{text}'").into());
    }
    for message in messages {
        let _ = app.update(message);
    }
    Ok(())
}

/// Draws a view, and keeps it as a picture for people if they ask for that.
fn picture(app: &App, name: &str) -> TestResult {
    keep(app, show(app), name)
}

fn keep(app: &App, mut shown: Simulator<'_, Message>, name: &str) -> TestResult {
    let theme = app.tokens.theme();
    let picture = shown.snapshot(&theme)?;
    if let Some(directory) = std::env::var_os("WHITER_PICTURES") {
        picture.matches_image(std::path::Path::new(&directory).join(name))?;
    }
    Ok(())
}

/// A dialog after what it offers has been loaded. The sample is the first session.
fn opened(dialog: Dialog) -> Message {
    Message::Prepared(1, dialog, Vec::new())
}

/// Goes through some states of the application and draws each one.
fn draw(app: &mut App, steps: Vec<(&str, Message)>) -> TestResult {
    for (name, message) in steps {
        let _ = app.update(message);
        picture(app, name)?;
    }
    Ok(())
}

#[test]
fn every_page_is_drawn_in_the_dark() -> TestResult {
    let names = [
        "dark-1-overview",
        "dark-2-topology",
        "dark-apps",
        "dark-3-consoles",
        "dark-4-backup",
        "dark-5-network",
        "dark-6-settings",
    ];
    let pages = names.into_iter().zip(Page::ALL.map(Message::Go));
    draw(&mut sample::app(), pages.collect())
}

#[test]
fn every_page_is_drawn_in_the_light_and_in_english() -> TestResult {
    let mut app = sample::app();
    let _ = app.update(Message::Change(Preference::Theme(
        ThemeMode::LightPureWhite,
    )));
    let _ = app.update(Message::Change(Preference::Language(Language::En)));
    let names = [
        "light-1-overview",
        "light-2-topology",
        "light-apps",
        "light-3-consoles",
        "light-4-backup",
        "light-5-network",
        "light-6-settings",
    ];
    let pages = names.into_iter().zip(Page::ALL.map(Message::Go));
    draw(&mut app, pages.collect())
}

#[test]
fn every_section_is_drawn() -> TestResult {
    let mut app = sample::app();
    let _ = app.update(Message::Go(Page::Network));
    let sections = [
        ("dark-5b-private", network::Section::Private),
        ("dark-5c-routes", network::Section::Routes),
        ("dark-5d-traffic", network::Section::Traffic),
        ("dark-5e-assistants", network::Section::Assistants),
    ];
    draw(
        &mut app,
        sections
            .map(|(name, section)| (name, Message::Network(section)))
            .into(),
    )?;
    let _ = app.update(Message::Go(Page::Settings));
    let sections = [
        ("dark-6b-access", settings::Section::Access),
        ("dark-6c-vault", settings::Section::Vault),
        ("dark-6d-alerts", settings::Section::Alerts),
        ("dark-6e-schedules", settings::Section::Schedules),
        ("dark-6f-images", settings::Section::Images),
        ("dark-6h-shares", settings::Section::Shares),
        ("dark-6g-hosts", settings::Section::Hosts),
    ];
    draw(
        &mut app,
        sections
            .map(|(name, section)| (name, Message::Settings(section)))
            .into(),
    )
}

#[test]
fn every_tab_of_a_workload_is_drawn() -> TestResult {
    let tab = Message::Tab;
    let loaded = |subject| {
        let view = Ok(sample::history());
        Message::Past(past::Message::Loaded(1, subject, HistoryRange::Day, view))
    };
    let hosts = past::Message::HostRange(Some(HistoryRange::Day));
    let metric = past::Message::HostMetric(past::Metric::Network);
    let snapshot = "guncelleme-oncesi".to_owned();
    let mut app = sample::app();
    let _ = app.update(loaded(past::Subject::Workload(100)));
    let _ = app.update(loaded(past::Subject::Hosts));
    // Everything that is below the table of the workloads.
    let tall = Size::new(1440.0, 1500.0);
    for (name, message) in [("dark-1c-hosts", hosts), ("dark-1d-hosts-network", metric)] {
        let _ = app.update(Message::Past(message));
        keep(&app, show_in(&app, tall), name)?;
    }
    let steps = vec![
        ("dark-1b-workload", Message::Select(100)),
        ("dark-1b-menu", Message::Menu(Menu::Workload(100))),
        ("dark-1e-snapshots", tab(workload::Tab::Snapshots)),
        ("dark-1f-backups", tab(workload::Tab::Backups)),
        ("dark-1i-audit", tab(workload::Tab::Audit)),
        ("dark-1g-snapshot", opened(Dialog::Snapshot(100))),
        (
            "dark-1h-restore",
            opened(Dialog::RestoreSnapshot(100, snapshot)),
        ),
    ];
    draw(&mut app, steps)?;
    let _ = app.update(Message::CloseDialog);
    let light = Message::Change(Preference::Theme(ThemeMode::LightPureWhite));
    draw(
        &mut app,
        vec![
            ("light-1b-backups", light),
            ("light-1c-workload", tab(workload::Tab::Summary)),
            ("light-1d-isolated", Message::Select(105)),
            ("light-1e-template", Message::Select(106)),
        ],
    )
}

#[test]
fn everything_on_top_of_a_page_is_drawn() -> TestResult {
    let migrate = Dialog::Migrate(100, Some("pve-02".to_owned()));
    let steps = vec![
        ("dark-7-tasks", Message::Drawer),
        (
            "dark-8a-menu-create",
            Message::Menu(Menu::Create(Place::Page)),
        ),
        (
            "dark-8a-menu-create-top",
            Message::Menu(Menu::Create(Place::Top)),
        ),
        (
            "dark-8a-menu-host",
            Message::Menu(Menu::Host("pve-01".to_owned())),
        ),
        ("dark-8b-menu-alerts", Message::Menu(Menu::Alerts)),
        ("dark-8c-menu-account", Message::Menu(Menu::Account)),
        ("dark-8d-palette", Message::Palette(palette::Message::Open)),
        ("dark-9a-create-vm", opened(Dialog::Create(New::Vm))),
        ("dark-9b-create-ct", opened(Dialog::Create(New::Container))),
        ("dark-9c-create-stack", opened(Dialog::Create(New::Stack))),
        ("dark-9d-migrate", opened(migrate)),
        (
            "dark-9e-install-app",
            opened(Dialog::InstallApp("minecraft".to_owned())),
        ),
    ];
    let mut app = sample::app();
    draw(&mut app, steps)?;
    assert!(matches!(app.overlay, Some(Overlay::Form(_))));
    Ok(())
}

#[test]
fn every_dialog_about_hosts_and_people_is_drawn() -> TestResult {
    let own = |node: &str, name: &str| Some((node.to_owned(), name.to_owned()));
    let snapshot = Some("guncelleme-oncesi".to_owned());
    let steps = [
        ("dialog-user", Dialog::User),
        ("dialog-user-edit", Dialog::EditUser("ayse".to_owned())),
        ("dialog-user-reset", Dialog::ResetUser("ayse".to_owned())),
        ("dialog-sso", Dialog::Sso),
        ("dialog-share", Dialog::Share(None)),
        ("dialog-share-edit", Dialog::Share(own("pve-01", "filmler"))),
        ("dialog-share-account", Dialog::ShareAccount(None)),
        ("dialog-mail", Dialog::Mail),
        ("dialog-ups", Dialog::Ups),
        ("dialog-update", Dialog::InstallUpdate("0.6.0".to_owned())),
        ("dialog-clone", Dialog::Clone(100, snapshot)),
        ("dialog-clone-stack", Dialog::Clone(107, None)),
        ("dialog-grow", Dialog::GrowDisk(100, "disk0".to_owned())),
        (
            "dialog-app-share",
            Dialog::InstallApp("jellyfin".to_owned()),
        ),
        ("dialog-labels", Dialog::Labels(100)),
        ("dialog-update-stack", Dialog::UpdateStack(107)),
        ("dialog-many-labels", Dialog::LabelMany(vec![100, 101])),
        ("dialog-many-backup", Dialog::BackUpMany(vec![100, 103])),
        ("dialog-many-snapshot", Dialog::SnapshotMany(vec![100, 103])),
        ("dialog-many-stop", Dialog::StopMany(vec![100, 101, 103])),
        ("dialog-plan", Dialog::Plan),
    ];
    let mut app = sample::app();
    let _ = app.update(Message::Go(Page::Settings));
    for (name, dialog) in steps {
        let _ = app.update(opened(dialog));
        assert!(matches!(app.overlay, Some(Overlay::Form(_))), "{name}");
        picture(&app, name)?;
    }
    Ok(())
}

/// The smallest window that is possible.
#[test]
fn every_page_has_enough_room() -> TestResult {
    let mut app = sample::app();
    let light = Message::Change(Preference::Theme(ThemeMode::LightPureWhite));
    let _ = app.update(light);
    let least = Size::new(1120.0, 700.0);
    for page in Page::ALL {
        let _ = app.update(Message::Go(page));
        keep(&app, show_in(&app, least), &format!("small-{page:?}"))?;
    }
    let _ = app.update(Message::Go(Page::Network));
    for section in [
        network::Section::Private,
        network::Section::Routes,
        network::Section::Traffic,
        network::Section::Assistants,
    ] {
        let _ = app.update(Message::Network(section));
        keep(&app, show_in(&app, least), &format!("small-{section:?}"))?;
    }
    let _ = app.update(Message::Go(Page::Settings));
    for section in [
        settings::Section::Access,
        settings::Section::Alerts,
        settings::Section::Images,
        settings::Section::Shares,
        settings::Section::Hosts,
    ] {
        let _ = app.update(Message::Settings(section));
        keep(&app, show_in(&app, least), &format!("small-{section:?}"))?;
    }
    let _ = app.update(Message::Select(100));
    keep(&app, show_in(&app, least), "small-Workload")
}

/// Several workloads are picked by their tag, and there is room for it in the smallest window.
#[test]
fn several_are_selected_at_once() -> TestResult {
    let mut app = sample::app();
    let _ = app.update(Message::Overview(overview::Message::Tag("iş".to_owned())));
    picture(&app, "dark-many-tag")?;
    let _ = app.update(Message::Overview(overview::Message::Choosing(true)));
    let _ = app.update(Message::Overview(overview::Message::Pick(100)));
    let _ = app.update(Message::Overview(overview::Message::Pick(102)));
    picture(&app, "dark-many")?;
    keep(&app, show_in(&app, Size::new(1120.0, 700.0)), "small-many")
}

#[test]
fn a_choice_on_the_map_is_explained() -> TestResult {
    let mut app = sample::app();
    let _ = app.update(Message::Go(Page::Topology));
    let choose = |key| Message::Topology(topology::Message::Choose(key));
    let search = topology::Message::Search("vmbr1".to_owned());
    let steps = vec![
        ("map-workload", choose(topology::Key::Workload(100))),
        (
            "map-network",
            choose(topology::Key::Network("vx100".to_owned())),
        ),
        ("map-host", choose(topology::Key::Host("pve-02".to_owned()))),
        ("map-card", choose(topology::Key::Card("eno1".to_owned()))),
        ("map-way", choose(topology::Key::Way("wg0".to_owned()))),
        ("map-search", Message::Topology(search)),
    ];
    draw(&mut app, steps)?;
    let _ = app.update(choose(topology::Key::Workload(100)));
    press(&mut app, "Ayrıntılar")?;
    assert_eq!((app.page, app.selected), (Page::Workload, Some(100)));
    Ok(())
}

#[test]
fn nothing_behind_a_dialog_is_reached() -> TestResult {
    let mut app = sample::app();
    let _ = app.update(opened(Dialog::Quota(None)));
    // What looks for texts and fields, such as the focus, does not see what is behind.
    assert!(show(&app).click("Topoloji").is_err());
    show(&app).click("Vazgeç")?;
    Ok(())
}

#[test]
fn the_login_is_drawn() -> TestResult {
    let mut app = sample::app();
    let _ = app.update(Message::LogOut);
    picture(&app, "dark-0-login")
}

#[test]
fn tabs_and_workloads_react_to_clicks() -> TestResult {
    let mut app = sample::app();
    press(&mut app, "Topoloji")?;
    assert_eq!(app.page, Page::Topology);
    press(&mut app, "Yedekleme")?;
    assert_eq!(app.page, Page::Backup);
    press(&mut app, "Genel bakış")?;
    press(&mut app, "mail-relay")?;
    assert_eq!((app.page, app.selected), (Page::Workload, Some(104)));
    let _ = app.update(Message::Menu(Menu::Account));
    press(&mut app, "EN")?;
    assert_eq!(app.prefs.language, Language::En);
    press(&mut app, "Overview")?;
    Ok(())
}
