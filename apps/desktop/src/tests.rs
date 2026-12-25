//! The whole application without a window: what is drawn, and what a click does.

use iced::{Settings, Size, window};
use iced_test::Simulator;
use whiter_core::ThemeMode;

use crate::app::{App, Menu, Message, Overlay, Page, Preference};
use crate::dialogs::{Dialog, New};
use crate::i18n::Language;
use crate::pages::{network, settings};
use crate::{palette, sample, theme};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn show(app: &App) -> Simulator<'_, Message> {
    let settings = Settings {
        fonts: theme::FONTS.map(Into::into).into(),
        default_font: theme::TEXT,
        ..Settings::default()
    };
    Simulator::with_size(
        settings,
        Size::new(1440.0, 900.0),
        app.view(window::Id::unique()),
    )
}

/// What happens after a click on a text.
fn click(app: &App, text: &str) -> Result<Vec<Message>, iced_test::Error> {
    let mut shown = show(app);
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
    let mut shown = show(app);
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
fn everything_on_top_of_a_page_is_drawn() -> TestResult {
    let migrate = Dialog::Migrate(100, Some("pve-02".to_owned()));
    let steps = vec![
        ("dark-7-tasks", Message::Drawer),
        ("dark-8a-menu-create", Message::Menu(Menu::Create)),
        ("dark-8b-menu-alerts", Message::Menu(Menu::Alerts)),
        ("dark-8c-menu-account", Message::Menu(Menu::Account)),
        ("dark-8d-palette", Message::Palette(palette::Message::Open)),
        ("dark-9a-create-vm", opened(Dialog::Create(New::Vm))),
        ("dark-9b-create-ct", opened(Dialog::Create(New::Container))),
        ("dark-9c-create-stack", opened(Dialog::Create(New::Stack))),
        ("dark-9d-migrate", opened(migrate)),
    ];
    let mut app = sample::app();
    draw(&mut app, steps)?;
    assert!(matches!(app.overlay, Some(Overlay::Form(_))));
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
    press(&mut app, "Genel Bakış")?;
    press(&mut app, "dns-01")?;
    assert_eq!(app.selected, Some(103));
    press(&mut app, "EN")?;
    assert_eq!(app.prefs.language, Language::En);
    press(&mut app, "Overview")?;
    Ok(())
}
