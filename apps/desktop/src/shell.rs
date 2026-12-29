//! What surrounds every page: the bar at the top with the pages, the running tasks, and what lies
//! on top.

use std::f32::consts::FRAC_PI_2;

use iced::gradient::Linear;
use iced::widget::{button, column, container, responsive, row, space, stack, text};
use iced::{Alignment, Background, Length, Padding, Size, window};
use iced::{Border, Color};
use whiter_client::{NoApproval, TaskState};
use whiter_core::{ThemeMode, UserRole};

use crate::app::{App, Menu, Message, Overlay, Page, Place, Preference};
use crate::behind::behind;
use crate::dialogs::Dialog;
use crate::form::{choice, pick};
use crate::icons::Icon;
use crate::logo;
use crate::pages::{self, overview, workload};
use crate::popover::popover;
use crate::theme::{self, Tokens};
use crate::ui::{
    BAR, CONTROL_RADIUS, Kind, LINE, Tone, Ui, View, floating, framed, joined, width_of,
};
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

/// The bar at the top.
const TOP: f32 = 60.0;
/// The pages, when they need a line of their own.
const PAGES: f32 = 46.0;
/// Between the edge of the window and what is in it.
const GUTTER: f32 = 28.0;
const PROJECTS: f32 = 184.0;
const SEARCH: f32 = 260.0;
const ACCOUNT_MENU: f32 = 240.0;

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let tokens = ui.tokens;
    let content: View<'_> = if app.session.is_none() {
        pages::login::view(app)
    } else {
        let page = match app.page {
            Page::Overview => overview::view(app),
            Page::Workload => workload::view(app),
            Page::Topology => pages::topology::view(app),
            Page::Consoles => pages::consoles::view(app),
            Page::Backup => pages::backup::view(app),
            Page::Network => pages::network::view(app),
            Page::Apps => pages::apps::view(app),
            Page::Settings => pages::settings::view(app),
        };
        let mut content = column![];
        if !app.data.live.is_connected && app.data.cluster.value.is_some() {
            let note = say!(ui, "connection-lost");
            let note = ui.notice(Icon::TriangleAlert, Tone::Warn, note);
            let sides = Padding::from([0.0, GUTTER]).top(16);
            content = content.push(container(note).padding(sides));
        }
        let page = container(page)
            .padding(Padding::from([24.0, GUTTER]).right(GUTTER - BAR).bottom(0))
            .width(Length::Fill)
            .height(Length::Fill);
        content = content.push(page);
        if app.is_drawer_open {
            content = content.push(ui.line()).push(view_tasks(app));
        }
        // The bar at the top is as wide as the window, and it has to know how much fits.
        let top = responsive(move |size| view_top(app, size.width)).height(Length::Shrink);
        column![top, content.height(Length::Fill)].into()
    };
    let base = container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(tokens.canvas.into()),
            ..container::Style::default()
        });
    let is_covered = !matches!(app.overlay, None | Some(Overlay::Menu(_)));
    view_overlay(app, behind(base.into(), is_covered))
}

// Menus

/// Opens a small list beside `anchor`, which has to send [`Message::Menu`].
pub fn menu<'a>(
    app: &'a App,
    menu: &Menu,
    anchor: impl Into<View<'a>>,
    width: f32,
    content: impl FnOnce() -> Vec<View<'a>>,
) -> View<'a> {
    let is_open = matches!(&app.overlay, Some(Overlay::Menu(open)) if open == menu);
    let tokens = app.tokens;
    let panel = is_open.then(|| {
        container(column(content()))
            .width(width)
            .padding(6)
            .style(move |_| floating(tokens))
            .into()
    });
    popover(anchor, panel, Message::CloseDialog)
}

/// The button for everything that is not needed often.
pub fn more<'a>(
    app: &'a App,
    of: Menu,
    kind: Kind,
    content: impl FnOnce() -> Vec<View<'a>>,
) -> View<'a> {
    let ui = app.ui();
    let open = Some(Message::Menu(of.clone()));
    let anchor = ui.icon_button_of(kind, Icon::Ellipsis, say!(ui, "more"), open);
    menu(app, &of, anchor, 250.0, content)
}

pub fn menu_item<'a>(ui: Ui<'a>, icon: Icon, name: String, message: Message) -> View<'a> {
    item(ui, icon, name, false, message)
}

/// For what cannot be undone.
pub fn menu_danger<'a>(ui: Ui<'a>, icon: Icon, name: String, message: Message) -> View<'a> {
    item(ui, icon, name, true, message)
}

fn item<'a>(
    ui: Ui<'a>,
    icon: Icon,
    name: String,
    is_dangerous: bool,
    message: Message,
) -> View<'a> {
    let (mark, color) = if is_dangerous {
        (ui.tokens.err, ui.tokens.err)
    } else {
        (ui.tokens.muted, ui.tokens.text)
    };
    let content = row![ui.icon(icon, 16.0, mark), ui.name(name).color(color)]
        .spacing(11)
        .align_y(Alignment::Center);
    ui.choice(content, false, message)
        .padding(Padding::from([7, 10]))
        .into()
}

pub fn menu_line<'a>(ui: Ui<'a>) -> View<'a> {
    container(ui.line_of(ui.tokens.float_line))
        .padding(Padding::from([5, 0]))
        .into()
}

/// What can be created. The same list is in the bar at the top and on the overview.
pub fn create<'a>(app: &'a App, place: Place, anchor: impl Into<View<'a>>) -> View<'a> {
    use crate::dialogs::New;
    let ui = app.ui();
    menu(app, &Menu::Create(place), anchor, 300.0, || {
        let entries = [
            (
                Icon::Monitor,
                say!(ui, "create-vm"),
                say!(ui, "create-vm-about"),
                New::Vm,
            ),
            (
                Icon::Container,
                say!(ui, "create-ct"),
                say!(ui, "create-ct-about"),
                New::Container,
            ),
            (
                Icon::Layers,
                say!(ui, "create-stack"),
                say!(ui, "create-stack-about"),
                New::Stack,
            ),
        ];
        let entries = entries.into_iter().map(|(icon, name, about, new)| {
            let about = column![ui.name(name), ui.small(about)].spacing(2);
            let content = row![ui.icon(icon, 16.0, ui.tokens.muted), about]
                .spacing(12)
                .align_y(Alignment::Center);
            let create = Message::Ask(Dialog::Create(new));
            ui.choice(content, false, create).into()
        });
        entries.collect()
    })
}

// The bar at the top and the rail

/// The top of a page.
pub fn page_head<'a>(
    app: &'a App,
    name: String,
    about: Option<View<'a>>,
    actions: Vec<View<'a>>,
) -> View<'a> {
    app.ui().page_head(name, about, actions)
}

/// What draws the bar at the top, which is black on a light page too.
fn top_ui(app: &App) -> Ui<'_> {
    Ui {
        tokens: Tokens::dark(app.prefs.accent),
        text: &app.text,
    }
}

/// The pages, which cluster and project, the search, and what waits: the same on every page.
fn view_top(app: &App, width: f32) -> View<'_> {
    let ui = top_ui(app);
    let tokens = ui.tokens;
    let pages = Page::ALL.map(|page| page_name(ui, page).1);
    let pages_width: f32 = pages
        .iter()
        .map(|name| width_of(name, 14.0, theme::MEDIUM) + 26.0)
        .sum();
    let running = view_running(app, ui);
    let user = app.session.as_ref().map(|session| &session.user);
    let name = user.map_or("", |user| user.username.as_str());
    let account_width = width_of(name, 14.0, theme::MEDIUM).max(width_of(
        &role_name(ui, app.role()),
        12.0,
        theme::TEXT,
    )) + 78.0;
    // Symbols with their hints, and the room between everything.
    let rest = logo::width(32.0) + PROJECTS + account_width + running.1 + 3.0 * 38.0 + 110.0;
    let room = width - 2.0 * GUTTER - rest;
    let in_one_line = room >= pages_width + 38.0;
    let has_field = !in_one_line || room >= pages_width + SEARCH;

    let search = Message::Palette(crate::palette::Message::Open);
    let hint = say!(ui, "search-everything");
    let search: View<'_> = if has_field {
        let field = row![
            ui.icon(Icon::Search, 16.0, tokens.muted),
            ui.body(hint)
                .color(tokens.muted)
                .line_height(LINE)
                .wrapping(text::Wrapping::None)
                .width(Length::Fill),
            ui.small("Ctrl+K").size(12),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        button(container(field).clip(true))
            .width(SEARCH)
            .padding(Padding::from([9, 12]))
            .style(move |_, status| {
                let is_hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
                let line = if is_hot { tokens.muted } else { tokens.border };
                button::Style {
                    background: Some(tokens.surface.into()),
                    text_color: tokens.text,
                    border: Border::default()
                        .rounded(CONTROL_RADIUS)
                        .width(1)
                        .color(line),
                    ..button::Style::default()
                }
            })
            .on_press(search)
            .into()
    } else {
        ui.icon_button(Icon::Search, format!("{hint} (Ctrl+K)"), Some(search))
    };

    let mut bar = row![logo::view_on(app, ui.tokens, 32.0)]
        .spacing(10)
        .align_y(Alignment::Center);
    bar = bar.push(space::horizontal().width(8));
    if in_one_line {
        bar = bar.push(view_pages(app, ui, TOP));
    }
    bar = bar.push(space::horizontal());
    bar = bar.push(container(view_projects(app, ui)).width(PROJECTS));
    bar = bar.push(search).push(running.0).push(view_bell(app, ui));
    if app.can_operate() {
        let open = Some(Message::Menu(Menu::Create(Place::Top)));
        let add = ui.icon_button(Icon::Plus, say!(ui, "new-workload"), open);
        bar = bar.push(create(app, Place::Top, add));
    }
    let bar = container(bar.push(view_account(app, ui)))
        .padding(Padding::from([0.0, GUTTER]))
        .height(TOP)
        .width(Length::Fill)
        .align_y(Alignment::Center);
    let mut top = column![bar];
    if !in_one_line {
        let pages = container(view_pages(app, ui, PAGES))
            .padding(Padding::from([0.0, GUTTER - 12.0]))
            .width(Length::Fill);
        top = top.push(ui.line()).push(pages);
    }
    // A thin line of platinum, which is brightest in its middle.
    let edge = [
        (0.0, 0x1E_1E1E),
        (0.22, 0xB9_BEC6),
        (0.5, 0xF4_F5F7),
        (0.78, 0xB9_BEC6),
        (1.0, 0x1E_1E1E),
    ];
    let edge = edge
        .into_iter()
        .fold(Linear::new(FRAC_PI_2), |line, (at, rgb)| {
            let [_, red, green, blue] = u32::to_be_bytes(rgb);
            line.add_stop(at, Color::from_rgb8(red, green, blue))
        });
    let edge = container(space::horizontal())
        .height(1)
        .style(move |_| container::Style {
            background: Some(Background::Gradient(edge.into())),
            ..container::Style::default()
        });
    container(top.push(edge))
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(tokens.canvas.into()),
            ..container::Style::default()
        })
        .into()
}

/// The pages. A line of metal is below the one that is open.
fn view_pages<'a>(app: &'a App, ui: Ui<'a>, height: f32) -> View<'a> {
    let tokens = ui.tokens;
    let pages = Page::ALL.map(|page| {
        let (_, name) = page_name(ui, page);
        let is_here = page == app.page;
        let name = text(name)
            .size(14)
            .font(theme::MEDIUM)
            .line_height(LINE)
            .wrapping(text::Wrapping::None);
        let mark = container(space::horizontal())
            .height(3)
            .style(move |_| container::Style {
                background: is_here.then(|| tokens.metal_fill(1.0)),
                border: Border::default().rounded(iced::border::top(3)),
                ..container::Style::default()
            });
        let name = container(name)
            .center_y(Length::Fill)
            .padding(Padding::from([0, 2]).top(3));
        let content = column![name, mark].align_x(Alignment::Center);
        button(container(content).width(Length::Shrink))
            .height(height)
            .padding(Padding::from([0, 11]))
            .style(move |_, status| button::Style {
                text_color: match status {
                    _ if is_here => Color::WHITE,
                    button::Status::Hovered | button::Status::Pressed => tokens.text,
                    _ => tokens.muted,
                },
                ..button::Style::default()
            })
            .on_press(Message::Go(page))
            .into()
    });
    row(pages).spacing(2).height(height).into()
}

fn view_projects<'a>(app: &'a App, ui: Ui<'a>) -> View<'a> {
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
    pick(ui, &projects, selected, move |index| {
        let name = names.get(index).filter(|name| !name.is_empty());
        Message::Project(name.cloned())
    })
}

fn view_bell<'a>(app: &'a App, ui: Ui<'a>) -> View<'a> {
    let cluster = app.data.cluster.value.as_ref();
    let problems = cluster.map_or(0, |cluster| cluster.problems.len());
    let count = app.data.live.unheard + app.data.open_approvals().count() + problems;
    let open = Some(Message::Menu(Menu::Alerts));
    let bell = ui.icon_button_of(Kind::Secondary, Icon::Bell, say!(ui, "alerts"), open);
    let bell: View<'_> = if count > 0 {
        let count = ui.small(count.min(99).to_string()).size(11);
        let count = container(count.color(ui.tokens.on_accent).font(theme::HEAVY))
            .padding(Padding::from([1, 5]))
            .style(move |_| container::Style {
                background: Some(ui.tokens.metal_fill(1.0)),
                border: Border::default().rounded(9),
                ..container::Style::default()
            });
        let count = container(count).width(Length::Fill).align_x(Alignment::End);
        stack![bell, count].into()
    } else {
        bell
    };
    menu(app, &Menu::Alerts, bell, 460.0, || vec![view_alerts(app)])
}

pub fn page_name(ui: Ui<'_>, page: Page) -> (Icon, String) {
    match page {
        Page::Overview => (Icon::LayoutDashboard, say!(ui, "tab-overview")),
        Page::Workload => (Icon::Boxes, say!(ui, "workloads")),
        Page::Topology => (Icon::Waypoints, say!(ui, "tab-topology")),
        Page::Consoles => (Icon::Monitor, "IronRDP".to_owned()),
        Page::Backup => (Icon::ArchiveRestore, say!(ui, "tab-backup")),
        Page::Network => (Icon::Network, say!(ui, "tab-network")),
        Page::Apps => (Icon::Store, say!(ui, "tab-apps")),
        Page::Settings => (Icon::Settings, say!(ui, "tab-settings")),
    }
}

/// With the room that it takes beside its symbol.
fn view_running<'a>(app: &'a App, ui: Ui<'a>) -> (View<'a>, f32) {
    let own = app.jobs.iter().filter(|job| !job.progress.is_final());
    let foreign = foreign_tasks(app).filter(|task| task.state == TaskState::Running);
    let count = own.count() + foreign.count();
    let (label, color) = if count > 0 {
        (say!(ui, "tasks-running", count = count), ui.tokens.warn)
    } else {
        (say!(ui, "tasks-none"), ui.tokens.muted)
    };
    let mut line = row![ui.icon(Icon::ListChecks, 16.0, color)]
        .spacing(9)
        .align_y(Alignment::Center);
    let mut room = 0.0;
    if count > 0 {
        room = width_of(&label, 14.0, theme::TEXT) + 9.0;
        let words = ui.body(label.clone()).line_height(LINE);
        line = line.push(words.wrapping(text::Wrapping::None));
    }
    let open = ui
        .choice(line, app.is_drawer_open, Message::Drawer)
        .width(Length::Shrink)
        .padding(Padding::from([10, 11]));
    (ui.with_hint(open, label), room)
}

fn view_account<'a>(app: &'a App, top: Ui<'a>) -> View<'a> {
    let user = app.session.as_ref().map(|session| &session.user);
    let name = user.map_or("", |user| user.username.as_str());
    let tokens = top.tokens;
    let initial: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
    let initial = top.narrow(initial).font(theme::NARROW_STRONG);
    let avatar = container(initial.color(tokens.text))
        .center(28)
        .style(move |_| framed(tokens.segment, tokens.border, 14.0));
    let about = column![
        top.name(name)
            .line_height(1.2)
            .wrapping(text::Wrapping::None),
        top.small(role_name(top, app.role()))
            .size(12)
            .line_height(1.2)
            .wrapping(text::Wrapping::None),
    ];
    let line = row![
        avatar,
        about,
        top.icon(Icon::ChevronDown, 14.0, tokens.muted)
    ]
    .spacing(9)
    .align_y(Alignment::Center);
    let anchor = top
        .choice(line, false, Message::Menu(Menu::Account))
        .width(Length::Shrink)
        .padding(Padding::from([5, 8]));
    // The list lies on the page, so it has the colors of the page.
    let ui = app.ui();
    menu(app, &Menu::Account, anchor, ACCOUNT_MENU, || {
        let themes = [
            (Icon::Moon, say!(ui, "theme-dark"), ThemeMode::DarkPureBlack),
            (
                Icon::Sun,
                say!(ui, "theme-light"),
                ThemeMode::LightPureWhite,
            ),
        ]
        .map(|(icon, name, theme)| {
            let is_active = ui.tokens.is_dark == (theme == ThemeMode::DarkPureBlack);
            let change = Message::Change(Preference::Theme(theme));
            small_choice(ui, Some(icon), name, is_active, change)
        });
        let languages = crate::i18n::Language::ALL.map(|one| {
            let is_active = one == ui.text.language();
            let change = Message::Change(Preference::Language(one));
            small_choice(ui, None, one.code().to_owned(), is_active, change)
        });
        let endpoint = app.session.as_ref();
        let endpoint = endpoint.map_or("", |session| session.client.endpoint());
        let endpoint = ui.mono(endpoint).size(12).color(ui.tokens.muted);
        vec![
            container(endpoint).padding(Padding::from([6, 10])).into(),
            menu_line(ui),
            menu_item(
                ui,
                Icon::KeyRound,
                say!(ui, "change-password"),
                Message::Ask(Dialog::Password),
            ),
            menu_item(
                ui,
                Icon::ShieldCheck,
                say!(ui, "second-factor"),
                Message::Ask(Dialog::SecondFactor),
            ),
            menu_line(ui),
            row(themes).spacing(4).padding(Padding::from([2, 4])).into(),
            row(languages)
                .spacing(4)
                .padding(Padding::from([2, 4]))
                .into(),
            menu_line(ui),
            menu_item(ui, Icon::LogOut, say!(ui, "log-out"), Message::LogOut),
        ]
    })
}

/// One of a few that are next to each other.
fn small_choice<'a>(
    ui: Ui<'a>,
    icon: Option<Icon>,
    name: String,
    is_active: bool,
    message: Message,
) -> View<'a> {
    let tokens = ui.tokens;
    let color = if is_active { tokens.text } else { tokens.muted };
    let mut content = row![].spacing(7).align_y(Alignment::Center);
    if let Some(icon) = icon {
        content = content.push(ui.icon(icon, 14.0, color));
    }
    let content = container(content.push(ui.name(name).size(13).color(color)));
    button(content.center_x(Length::Fill))
        .width(Length::Fill)
        .padding(6)
        .style(move |_, status| {
            let is_hot = matches!(status, button::Status::Hovered);
            let fill = match (is_active, is_hot) {
                (true, _) => crate::theme::faded(tokens.text, 0.13),
                (false, true) => crate::theme::faded(tokens.text, 0.06),
                (false, false) => iced::Color::TRANSPARENT,
            };
            let style = framed(fill, iced::Color::TRANSPARENT, CONTROL_RADIUS);
            button::Style {
                background: style.background,
                border: style.border,
                ..button::Style::default()
            }
        })
        .on_press(message)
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
            Progress::NotApproved(NoApproval::Denied) => {
                (Icon::CircleX, Tone::Err, say!(ui, "job-denied"))
            }
            Progress::NotApproved(NoApproval::Used) => {
                (Icon::Clock, Tone::Warn, say!(ui, "job-already-approved"))
            }
            Progress::NotApproved(NoApproval::Expired) => {
                (Icon::CircleX, Tone::Err, say!(ui, "job-expired"))
            }
            Progress::NotApproved(NoApproval::Unanswered) => {
                (Icon::CircleX, Tone::Err, say!(ui, "job-unanswered"))
            }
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
        let target = app.describe_target(&task.target);
        let name = joined([&task.action, &target]);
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
    container(ui.scroll(container(content).padding(Padding::from([4, 28]))))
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
            ui.small(ui.percent(share * 100.0)).width(42).into(),
        ],
        None => vec![ui.small(say!(ui, "job-working")).into()],
    }
}

fn view_overlay<'a>(app: &'a App, base: View<'a>) -> View<'a> {
    let ui = app.ui();
    match &app.overlay {
        // A menu is beside the button that has opened it.
        None | Some(Overlay::Menu(_)) => stack![base].into(),
        Some(Overlay::Form(form)) => {
            let width = if form.steps.is_empty() { 520.0 } else { 720.0 };
            ui.dialog(base, form.view(ui), width, Message::Nothing)
        }
        Some(Overlay::Palette(palette)) => {
            ui.dialog(base, palette.view(ui), 620.0, Message::CloseDialog)
        }
        Some(Overlay::Browser(waiting)) => {
            let content = column![
                row![
                    ui.icon(Icon::Globe, 18.0, ui.tokens.muted),
                    ui.title(say!(ui, "sso")),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                crate::pages::login::view_code(app, &waiting.attempt, Message::CloseDialog),
            ]
            .spacing(14);
            let content = container(content).padding(20);
            ui.dialog(base, content, 460.0, Message::Nothing)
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
                .style(move |_| framed(ui.tokens.canvas, ui.tokens.border, CONTROL_RADIUS));
            let content = column![
                row![
                    ui.icon(Icon::KeyRound, 18.0, ui.tokens.muted),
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
    }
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
    let detail = joined([
        &app.describe_target(&ticket.target),
        &crate::ui::local_time(&ticket.expires_utc),
    ]);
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
        let deny = say!(ui, "deny");
        let message = answer("deny", format!("{deny}: {action}"));
        right.push(ui.button(None, deny, Kind::Ghost, Some(message)));
        let approve = say!(ui, "approve");
        let message = answer("approve", format!("{approve}: {action}"));
        right.push(ui.button(None, approve, Kind::Primary, Some(message)));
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
