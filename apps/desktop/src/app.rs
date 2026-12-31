//! State of the application, and everything that can happen to it.

use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Duration;

use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, Stream};
use iced::widget::operation;
use iced::{Size, Subscription, Task, Theme, clipboard, keyboard, stream, system, window};
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;
use whiter_client::{ClientError, LiveEvent, Profiles, SsoAttempt, StoredBackups, WhiteRClient};
use whiter_core::{AccentColor, ThemeMode, UserRole};

use crate::consoles::{self, Console, Target};
use crate::data::{Data, Details, Loaded, Topic};
use crate::dialogs::{self, Dialog};
use crate::form::{Edit, Form};
use crate::i18n::{Language, Translator};
use crate::pages::{login, network, overview, settings, topology, workload};
use crate::palette::{self, Palette};
use crate::past::{self, Past, Subject};
use crate::prefs::Preferences;
use crate::session::{self, Browser, Session};
use crate::theme::Tokens;
use crate::ui::{Ui, View};
use crate::work::{self, Operation, Progress, Reveal};
use crate::{say, shell};

/// How long changes are collected before something is loaded again.
const SETTLE: Duration = Duration::from_millis(250);
const REFRESH: Duration = Duration::from_secs(30);
const HOST_REFRESH: Duration = Duration::from_secs(10);
/// The history has a new point every minute.
const PAST_REFRESH: Duration = Duration::from_secs(60);
const TASK_REFRESH: Duration = Duration::from_secs(2);
const RECONNECT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    /// The selected one.
    Workload,
    Topology,
    Consoles,
    Backup,
    Network,
    Apps,
    Settings,
}

impl Page {
    /// Those that are in the rail.
    pub const ALL: [Self; 7] = [
        Self::Overview,
        Self::Topology,
        Self::Apps,
        Self::Consoles,
        Self::Backup,
        Self::Network,
        Self::Settings,
    ];

    /// What it shows.
    fn topics(self) -> &'static [Topic] {
        match self {
            Self::Overview => &[Topic::Pools, Topic::Energy, Topic::Networks],
            Self::Workload => &[Topic::Networks],
            Self::Topology => &[Topic::Networks, Topic::Routes, Topic::Health],
            Self::Consoles => &[],
            Self::Backup => &[
                Topic::Repositories,
                Topic::Plans,
                Topic::Recoveries,
                Topic::Protection,
                Topic::Computers,
                Topic::Deleted,
                Topic::RecoveryPlans,
            ],
            Self::Network => &[
                Topic::Networks,
                Topic::Routes,
                Topic::Tokens,
                Topic::Audit,
                Topic::Approvals,
            ],
            Self::Apps => &[Topic::Apps, Topic::Installed, Topic::AppUpdates],
            Self::Settings => &[
                Topic::Secrets,
                Topic::Alerts,
                Topic::Schedules,
                Topic::Environments,
                Topic::Library,
                Topic::Catalog,
                Topic::Pools,
                Topic::Energy,
                Topic::Shares,
                Topic::ShareAccounts,
                Topic::Users,
                Topic::SsoOffer,
                Topic::Sso,
                Topic::SsoLinks,
                Topic::Mail,
                Topic::Update,
                Topic::Ups,
                Topic::Checkup,
                Topic::HostPools,
                Topic::WebAccess,
                Topic::Syslog,
                Topic::Rolling,
                Topic::SystemUpdates,
                Topic::NetworkFolders,
            ],
        }
    }
}

/// How long a dialog waits for what it offers.
const PREPARATION: Duration = Duration::from_secs(3);

/// Always visible, or needed by several pages.
pub const COMMON: [Topic; 9] = [
    Topic::Cluster,
    Topic::Workloads,
    Topic::Quotas,
    Topic::Approvals,
    Topic::Notices,
    Topic::Tasks,
    Topic::Tailnet,
    Topic::Tunnels,
    Topic::Secrets,
];

/// Where the button of a menu is, if there is more than one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Top,
    Page,
}

/// A small list beside the button that opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Menu {
    Create(Place),
    Alerts,
    Account,
    Workload(u32),
    Host(String),
}

pub enum Overlay {
    Menu(Menu),
    Form(Box<Form>),
    Palette(Palette),
    /// Shown once.
    Secret {
        about: &'static str,
        value: String,
        next: Option<Dialog>,
    },
    /// Another account is being connected in the browser.
    Browser(login::Waiting),
}

/// Something that was started here.
pub struct Job {
    pub id: u64,
    pub title: String,
    pub progress: Progress,
    pub result: Option<String>,
    pub task: Option<Uuid>,
    /// To try again with other values.
    pub form: Option<Box<Form>>,
    outdated: Vec<Topic>,
    reveal: Option<Reveal>,
    summary: Option<work::Summary>,
    ask: Option<work::Ask>,
}

#[derive(Debug, Clone)]
pub enum Preference {
    Theme(ThemeMode),
    Accent(AccentColor),
    Language(Language),
    Zoom(u16),
    Remember(bool),
}

#[derive(Debug, Clone)]
pub enum Link {
    Up,
    Down,
    Event(Box<LiveEvent>),
}

#[derive(Debug, Clone)]
pub enum Message {
    Nothing,
    WindowClosed(window::Id),
    SystemTheme(bool),
    /// A window is on a display with this number of pixels per unit of length.
    Rescaled(window::Id, f32),
    Key(window::Id, keyboard::Key, keyboard::Modifiers),

    Login(login::Message),
    Entered(Box<Session>),
    LogOut,
    /// The server does not accept the login of this session any more.
    LoginLost(u32),
    ForgetCluster(String),
    /// The user with an account of somebody else.
    Connect,
    Connecting(u32, Result<SsoAttempt, String>),
    Connected(u32, Result<(), String>),

    Link(u32, Link),
    Loaded(u32, Box<Loaded>),
    DetailsLoaded(u32, u32, Box<Details>),
    BackupsLoaded(u32, String, Result<Vec<StoredBackups>, String>),
    Reload,
    Refresh(&'static [Topic]),

    Go(Page),
    /// A page of the internet, or of an application.
    Visit(String),
    Project(Option<String>),
    /// Shows a workload.
    Select(u32),
    Tab(workload::Tab),
    Overview(overview::Message),
    Past(past::Message),
    Topology(topology::Message),
    Network(network::Section),
    Settings(settings::Section),
    Repository(String),
    Host(String),

    Menu(Menu),
    Ask(Dialog),
    /// With the lists that the dialog offers.
    Prepared(u32, Dialog, Vec<Loaded>),
    Form(Edit),
    /// Chooses the file of a field, or where it is written.
    Browse(usize, Option<String>),
    CloseDialog,
    Palette(palette::Message),

    Run(Operation),
    Progress(u64, Progress),
    Dismiss(u64),
    Retry(u64),
    Drawer,

    Change(Preference),
    Copy(String),
    Open(Target),
    Console(window::Id, consoles::Event),
}

pub struct Paths {
    pub preferences: PathBuf,
    pub clusters: PathBuf,
}

/// What a repository holds, or why that cannot be told.
type RepositoryContents = Result<Vec<StoredBackups>, String>;

pub struct App {
    pub text: Translator,
    pub tokens: Tokens,
    pub prefs: Preferences,
    pub paths: Paths,
    pub profiles: Profiles,
    system_is_dark: bool,
    /// Pixels of the display per unit of length, before the zoom of the preferences.
    pixels: f32,
    main: Option<window::Id>,
    pub consoles: BTreeMap<window::Id, Console>,

    pub login: login::Login,
    pub session: Option<Session>,
    /// Changes with every login, so that late answers are recognized.
    epoch: u32,
    pub data: Data,
    outdated: HashSet<Topic>,

    pub page: Page,
    /// Only what belongs to this project is shown.
    pub project: Option<String>,
    pub selected: Option<u32>,
    pub details: Option<(u32, Details)>,
    pub overview: overview::Overview,
    pub tab: workload::Tab,
    pub past: Past,
    pub topology: topology::Topology,
    pub network: network::Section,
    pub settings: settings::Section,
    /// Opened repository, with its content as soon as it is known.
    pub repository: Option<(String, Option<RepositoryContents>)>,
    /// Host that answers about itself in the settings.
    pub host: Option<String>,

    pub overlay: Option<Overlay>,
    pub jobs: Vec<Job>,
    next_job: u64,
    pub is_drawer_open: bool,
}

impl App {
    /// Without a window.
    pub fn new(prefs: Preferences, paths: Paths, profiles: Profiles) -> Self {
        let login = login::Login::new(&profiles, &prefs);
        Self {
            text: Translator::new(prefs.language),
            tokens: Tokens::new(prefs.theme, true, prefs.accent),
            prefs,
            paths,
            profiles,
            system_is_dark: true,
            pixels: 1.0,
            main: None,
            consoles: BTreeMap::new(),
            login,
            session: None,
            epoch: 0,
            data: Data::default(),
            outdated: HashSet::new(),
            page: Page::Overview,
            project: None,
            selected: None,
            details: None,
            overview: overview::Overview::default(),
            tab: workload::Tab::default(),
            past: Past::default(),
            topology: topology::Topology::default(),
            network: network::Section::Networks,
            settings: settings::Section::Appearance,
            repository: None,
            host: None,
            overlay: None,
            jobs: Vec::new(),
            next_job: 0,
            is_drawer_open: false,
        }
    }

    /// Opens the main window, and continues with the last login.
    pub fn boot(mut self) -> (Self, Task<Message>) {
        let (id, opened) = window::open(shell::window(
            Size::new(1440.0, 900.0),
            Size::new(1120.0, 700.0),
        ));
        self.main = Some(id);
        let mut tasks = vec![
            opened.discard(),
            window::scale_factor(id).map(move |pixels| Message::Rescaled(id, pixels)),
            system::theme().map(|mode| Message::SystemTheme(mode != iced::theme::Mode::Light)),
        ];
        if self.prefs.remember
            && let Ok((profile, _)) = self.profiles.find(None)
        {
            self.login.is_busy = true;
            tasks.push(Task::perform(
                session::resume(profile),
                |session| match session {
                    Some(session) => Message::Entered(Box::new(session)),
                    None => Message::Login(login::Message::Idle),
                },
            ));
        }
        (self, Task::batch(tasks))
    }

    pub fn ui(&self) -> Ui<'_> {
        Ui {
            tokens: self.tokens,
            text: &self.text,
        }
    }

    pub fn role(&self) -> UserRole {
        let user = self.session.as_ref().map(|session| session.user.role);
        user.unwrap_or(UserRole::ReadOnly)
    }

    pub fn is_admin(&self) -> bool {
        self.role() == UserRole::Admin
    }

    pub fn can_operate(&self) -> bool {
        self.role() != UserRole::ReadOnly
    }

    /// Whether something of a project is shown.
    pub fn shows(&self, project: &str) -> bool {
        self.project.as_deref().is_none_or(|only| only == project)
    }

    pub fn title(&self, id: window::Id) -> String {
        match (self.consoles.get(&id), &self.session) {
            (Some(console), _) => format!("{} - WhiteR VE", console.title),
            (None, Some(session)) => format!("{} - WhiteR VE", session.client.name()),
            (None, None) => "WhiteR VE".to_owned(),
        }
    }

    pub fn theme(&self, _: window::Id) -> Option<Theme> {
        Some(self.tokens.theme())
    }

    pub fn scale(&self, id: window::Id) -> f32 {
        // Pixels of a remote screen are not enlarged.
        if self.consoles.contains_key(&id) {
            1.0
        } else {
            f32::from(self.prefs.zoom) / 100.0
        }
    }

    /// Pixels per unit of length in the main window.
    pub fn density(&self) -> f32 {
        self.pixels * f32::from(self.prefs.zoom) / 100.0
    }

    pub fn view(&self, id: window::Id) -> View<'_> {
        match self.consoles.get(&id) {
            Some(console) => console.view(self.ui(), id),
            None => shell::view(self),
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut all = vec![
            window::close_events().map(Message::WindowClosed),
            system::theme_changes()
                .map(|mode| Message::SystemTheme(mode != iced::theme::Mode::Light)),
            iced::event::listen_with(|event, _, id| match event {
                iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    let is_shortcut = modifiers.command() || matches!(key, keyboard::Key::Named(_));
                    is_shortcut.then_some(Message::Key(id, key, modifiers))
                }
                iced::Event::Window(window::Event::Rescaled(pixels)) => {
                    Some(Message::Rescaled(id, pixels))
                }
                _ => None,
            }),
        ];
        if let Some(session) = &self.session {
            let link = LiveLink {
                epoch: self.epoch,
                flows: matches!(self.page, Page::Network | Page::Topology),
                client: session.client.clone(),
            };
            all.push(Subscription::run_with(link, LiveLink::run));
            if self.page == Page::Settings && self.is_admin() {
                // An update restarts the server, and the power may fail.
                let ticks = iced::time::every(HOST_REFRESH);
                all.push(ticks.map(|_| Message::Refresh(&[Topic::Update, Topic::Ups])));
            }
            all.push(iced::time::every(REFRESH).map(|_| {
                Message::Refresh(&[
                    Topic::Cluster,
                    Topic::Health,
                    Topic::Tailnet,
                    Topic::Tunnels,
                ])
            }));
            if matches!(self.page, Page::Overview | Page::Workload) {
                let ticks = iced::time::every(PAST_REFRESH);
                all.push(ticks.map(|_| Message::Past(past::Message::Refresh)));
            }
            let has_work = self.jobs.iter().any(|job| !job.progress.is_final());
            if self.is_drawer_open || has_work {
                let ticks = iced::time::every(TASK_REFRESH);
                all.push(ticks.map(|_| Message::Refresh(&[Topic::Tasks])));
            }
        }
        Subscription::batch(all)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        // The map shows a little of everything.
        self.topology.repaint();
        match message {
            Message::Nothing => {}
            Message::WindowClosed(id) if Some(id) == self.main => return iced::exit(),
            Message::WindowClosed(id) => {
                self.consoles.remove(&id);
            }
            Message::SystemTheme(is_dark) => {
                self.system_is_dark = is_dark;
                self.repaint();
            }
            Message::Rescaled(id, pixels) => {
                if Some(id) == self.main {
                    self.pixels = pixels.max(0.5);
                }
            }
            Message::Key(id, key, modifiers) if Some(id) == self.main => {
                return self.press(&key, modifiers);
            }
            Message::Key(..) => {}

            Message::Login(message) => return self.update_login(message),
            Message::Entered(session) => return self.enter(*session),
            Message::LogOut => {
                let name = self.leave();
                return Task::future(session::forget(name)).discard();
            }
            Message::LoginLost(epoch) if epoch == self.epoch && self.session.is_some() => {
                self.leave();
                self.login.error = Some(say!(self.ui(), "login-lost"));
            }
            Message::LoginLost(_) => {}
            Message::Connect => return self.connect(),
            Message::Connecting(epoch, begun) if epoch == self.epoch => match begun {
                Ok(attempt) => return self.await_connection(attempt),
                Err(reason) => self.not_connected(reason),
            },
            Message::Connecting(..) => {}
            Message::Connected(epoch, outcome) if epoch == self.epoch => {
                self.overlay = None;
                match outcome {
                    Ok(()) => return self.load(&[Topic::SsoLinks]),
                    Err(reason) => self.not_connected(reason),
                }
            }
            Message::Connected(..) => {}
            Message::ForgetCluster(name) => {
                match session::forget_cluster(&self.paths.clusters, &name) {
                    Ok(profiles) => self.profiles = profiles,
                    Err(err) => warn!(%err, "a cluster is still saved"),
                }
                self.login = login::Login::new(&self.profiles, &self.prefs);
                return Task::future(session::forget(name)).discard();
            }

            Message::Link(epoch, link) if epoch == self.epoch => return self.follow(link),
            Message::Link(..) => {}
            Message::Loaded(epoch, loaded) if epoch == self.epoch => self.data.put(*loaded),
            Message::Loaded(..) => {}
            Message::DetailsLoaded(epoch, vmid, details) => {
                if epoch == self.epoch && self.selected == Some(vmid) {
                    self.details = Some((vmid, *details));
                }
            }
            Message::BackupsLoaded(epoch, name, result) => {
                if let Some((open, content)) = &mut self.repository
                    && epoch == self.epoch
                    && *open == name
                {
                    *content = Some(result);
                }
            }
            Message::Reload => return self.reload(),
            Message::Refresh(topics) => return self.load(topics),

            Message::Go(page) => {
                self.page = page;
                self.overlay = None;
                return Task::batch([self.load(page.topics()), self.load_past()]);
            }
            Message::Visit(address) => {
                if let Err(err) = crate::browser::open(&address) {
                    warn!(%err, "the browser does not start");
                }
            }
            Message::Project(project) => self.project = project,
            Message::Select(vmid) => return self.select(vmid),
            Message::Tab(tab) => {
                self.tab = tab;
                self.overlay = None;
                return self.load_past();
            }
            Message::Overview(message) => self.overview.update(message),
            Message::Past(past::Message::Loaded(epoch, ..)) if epoch != self.epoch => {}
            Message::Past(message) => {
                let is_answer = matches!(message, past::Message::Loaded(..));
                self.past.update(message);
                if !is_answer {
                    return self.load_past();
                }
            }
            Message::Topology(message) => {
                if let Some(message) = self.topology.update(message) {
                    return self.update(message);
                }
            }
            Message::Network(section) => self.network = section,
            Message::Settings(section) => self.settings = section,
            Message::Repository(name) => {
                self.repository = Some((name, None));
                return self.load_backups();
            }
            Message::Host(name) => {
                self.host = Some(name);
                let of_host = [
                    Topic::Pools,
                    Topic::Health,
                    Topic::Environments,
                    Topic::Library,
                    Topic::Tailnet,
                    Topic::Update,
                    Topic::Ups,
                    Topic::Checkup,
                    Topic::HostPools,
                    Topic::SystemUpdates,
                    Topic::NetworkFolders,
                ];
                return self.load(&of_host);
            }

            Message::Menu(menu) => {
                if menu == Menu::Alerts {
                    self.data.live.unheard = 0;
                }
                self.overlay = match &self.overlay {
                    Some(Overlay::Menu(open)) if *open == menu => None,
                    _ => Some(Overlay::Menu(menu)),
                };
            }
            Message::Ask(dialog) => return self.prepare(dialog),
            Message::Prepared(epoch, dialog, loaded) => {
                if epoch != self.epoch {
                    return Task::none();
                }
                for loaded in loaded {
                    self.data.put(loaded);
                }
                self.overlay = dialogs::build(self, &dialog)
                    .map(Box::new)
                    .map(Overlay::Form);
                return operation::focus_next();
            }
            Message::Form(edit) => {
                if let Some(Overlay::Form(form)) = &mut self.overlay
                    && let Some(message) = form.edit(edit)
                {
                    if !matches!(message, Message::Run(_) | Message::Browse(..)) {
                        self.overlay = None;
                    }
                    return self.update(message);
                }
            }
            Message::Browse(field, name) => return browse(field, name),
            Message::CloseDialog => self.overlay = None,
            Message::Palette(palette::Message::Open) => return self.open_palette(),
            Message::Palette(message) => {
                if let Some(Overlay::Palette(palette)) = &mut self.overlay
                    && let Some(chosen) = palette.update(message)
                {
                    self.overlay = None;
                    return self.update(chosen);
                }
            }

            Message::Run(operation) => return self.run(operation),
            Message::Progress(id, progress) => return self.advance(id, progress),
            Message::Dismiss(id) => self.jobs.retain(|job| job.id != id),
            Message::Retry(id) => {
                let job = self.jobs.iter_mut().find(|job| job.id == id);
                if let Some(form) = job.and_then(|job| job.form.take()) {
                    self.jobs.retain(|job| job.id != id);
                    self.overlay = Some(Overlay::Form(form));
                }
            }
            Message::Drawer => self.is_drawer_open = !self.is_drawer_open,

            Message::Change(preference) => self.change(preference),
            Message::Copy(content) => return clipboard::write(content),
            Message::Open(target) => return self.open(target),
            Message::Console(id, event) => {
                if let Some(console) = self.consoles.get_mut(&id) {
                    let session = self.session.as_ref();
                    let client = session.map(|session| session.client.clone());
                    if let consoles::Event::Trust(fingerprint) = &event {
                        console.remember(&mut self.prefs, fingerprint);
                        save(&self.prefs, &self.paths);
                    }
                    let task = console.update(id, event, client, &self.text);
                    if self.prefs.media != console.media {
                        self.prefs.media = console.media;
                        save(&self.prefs, &self.paths);
                    }
                    return task.map(move |event| Message::Console(id, event));
                }
            }
        }
        Task::none()
    }

    fn repaint(&mut self) {
        self.tokens = Tokens::new(self.prefs.theme, self.system_is_dark, self.prefs.accent);
    }

    fn change(&mut self, preference: Preference) {
        match preference {
            Preference::Theme(theme) => self.prefs.theme = theme,
            Preference::Accent(accent) => self.prefs.accent = accent,
            Preference::Language(language) => {
                self.prefs.language = language;
                self.text = Translator::new(language);
            }
            Preference::Zoom(zoom) => self.prefs.zoom = zoom.clamp(75, 200),
            Preference::Remember(remember) => self.prefs.remember = remember,
        }
        self.repaint();
        save(&self.prefs, &self.paths);
    }

    fn press(&mut self, key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Task<Message> {
        use keyboard::key::{Key, Named};
        if let Some(Overlay::Palette(_)) = &self.overlay {
            let message = match key {
                Key::Named(Named::ArrowDown) => Some(palette::Message::Move(1)),
                Key::Named(Named::ArrowUp) => Some(palette::Message::Move(-1)),
                _ => None,
            };
            if let Some(message) = message {
                return self.update(Message::Palette(message));
            }
        }
        match key {
            Key::Named(Named::Escape) if self.overlay.is_none() => self.topology.clear(),
            Key::Named(Named::Escape) => self.overlay = None,
            Key::Named(Named::Tab) if modifiers.shift() => return operation::focus_previous(),
            Key::Named(Named::Tab) => return operation::focus_next(),
            Key::Named(Named::F5) if self.session.is_some() => return self.load_page(),
            Key::Character(letter) if modifiers.command() && self.session.is_some() => {
                match letter.as_str() {
                    "k" | "K" => return self.open_palette(),
                    number => {
                        let index = number.parse::<usize>().unwrap_or(0).checked_sub(1);
                        if let Some(page) = index.and_then(|index| Page::ALL.get(index)) {
                            return self.update(Message::Go(*page));
                        }
                    }
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn open_palette(&mut self) -> Task<Message> {
        self.overlay = Some(Overlay::Palette(Palette::new(self)));
        operation::focus(palette::INPUT)
    }

    fn update_login(&mut self, message: login::Message) -> Task<Message> {
        if let login::Message::Begun(browser) = message {
            return self.await_browser(*browser);
        }
        let Some(attempt) = self.login.update(message, &self.profiles, &self.prefs) else {
            return Task::none();
        };
        let profile = attempt.profile;
        let Some(mut credentials) = attempt.credentials else {
            return Task::perform(login::begin(profile), |begun| {
                Message::Login(match begun {
                    Ok(browser) => login::Message::Begun(Box::new(browser)),
                    Err(refusal) => login::Message::Refused(refusal),
                })
            });
        };
        credentials.remember = self.prefs.remember;
        Task::perform(
            login::attempt(profile, credentials),
            |outcome| match outcome {
                Ok(session) => Message::Entered(Box::new(session)),
                Err(refusal) => Message::Login(login::Message::Refused(refusal)),
            },
        )
    }

    /// Goes on as soon as the browser is done.
    fn await_browser(&mut self, browser: Browser) -> Task<Message> {
        let attempt = browser.attempt.clone();
        let finish = session::finish(browser, self.prefs.remember);
        let (task, handle) = Task::perform(finish, |outcome| match outcome {
            Ok(session) => Message::Entered(Box::new(session)),
            Err(error) => {
                let refusal = login::Refusal::Other(error.explain());
                Message::Login(login::Message::Refused(refusal))
            }
        })
        .abortable();
        let open = Task::done(Message::Visit(attempt.url.clone()));
        self.login.waiting = Some(login::Waiting {
            attempt,
            _task: handle.abort_on_drop(),
        });
        Task::batch([open, task])
    }

    /// Begins to connect the user with another account.
    fn connect(&self) -> Task<Message> {
        let Some(session) = &self.session else {
            return Task::none();
        };
        let (client, epoch) = (session.client.clone(), self.epoch);
        let begin = async move { client.begin_sso_link().await };
        Task::perform(begin, move |begun| {
            Message::Connecting(epoch, begun.map_err(|err| err.explain()))
        })
    }

    /// Shows the code for the browser until it is done, or the dialog is closed.
    fn await_connection(&mut self, attempt: SsoAttempt) -> Task<Message> {
        let Some(session) = &self.session else {
            return Task::none();
        };
        let (client, epoch, begun) = (session.client.clone(), self.epoch, attempt.clone());
        let finish = async move { client.finish_sso(&begun).await };
        let (task, handle) = Task::perform(finish, move |outcome| {
            let outcome = outcome.map(|_| ()).map_err(|err| err.explain());
            Message::Connected(epoch, outcome)
        })
        .abortable();
        let open = Task::done(Message::Visit(attempt.url.clone()));
        self.overlay = Some(Overlay::Browser(login::Waiting {
            attempt,
            _task: handle.abort_on_drop(),
        }));
        Task::batch([open, task])
    }

    /// Nobody should miss that it did not work.
    fn not_connected(&mut self, reason: String) {
        self.next_job += 1;
        let job = Job {
            id: self.next_job,
            title: say!(self.ui(), "sso-connect"),
            progress: Progress::Failed(reason),
            result: None,
            task: None,
            form: None,
            outdated: Vec::new(),
            reveal: None,
            summary: None,
            ask: None,
        };
        self.jobs.insert(0, job);
        self.is_drawer_open = true;
    }

    fn enter(&mut self, session: Session) -> Task<Message> {
        if let Some(profile) = self.login.accepted() {
            match session::remember_cluster(&self.paths.clusters, &profile) {
                Ok(profiles) => self.profiles = profiles,
                Err(err) => warn!(%err, "the cluster is not saved"),
            }
        }
        let user = session.user.username.clone();
        self.prefs
            .users
            .insert(session.client.name().to_owned(), user);
        save(&self.prefs, &self.paths);
        self.login = login::Login::new(&self.profiles, &self.prefs);
        let must_change_password = session.user.must_change_password;
        self.session = Some(session);
        self.epoch += 1;
        self.data = Data::default();
        self.page = Page::Overview;
        self.overlay = None;
        if must_change_password {
            return self.update(Message::Ask(Dialog::Password));
        }
        self.load_page()
    }

    /// Returns the name of the cluster.
    fn leave(&mut self) -> String {
        let session = self.session.take();
        self.epoch += 1;
        self.data = Data::default();
        self.outdated.clear();
        self.overlay = None;
        self.selected = None;
        self.details = None;
        self.past = Past::default();
        self.repository = None;
        self.project = None;
        self.host = None;
        self.jobs.clear();
        self.login = login::Login::new(&self.profiles, &self.prefs);
        session.map_or_else(String::new, |session| session.client.name().to_owned())
    }

    fn follow(&mut self, link: Link) -> Task<Message> {
        match link {
            Link::Up => {
                let was_connected = std::mem::replace(&mut self.data.live.is_connected, true);
                // Something may have changed in the meantime.
                if was_connected {
                    Task::none()
                } else {
                    self.load_page()
                }
            }
            Link::Down => {
                self.data.live.is_connected = false;
                Task::none()
            }
            Link::Event(event) => {
                let outdated = self.data.note(*event);
                self.expire(outdated)
            }
        }
    }

    /// Loads something again, but not for every single change.
    fn expire(&mut self, topics: &[Topic]) -> Task<Message> {
        let was_waiting = !self.outdated.is_empty();
        self.outdated.extend(topics);
        if was_waiting || topics.is_empty() {
            return Task::none();
        }
        Task::perform(tokio::time::sleep(SETTLE), |()| Message::Reload)
    }

    fn reload(&mut self) -> Task<Message> {
        let topics: Vec<Topic> = self.outdated.drain().collect();
        let mut tasks = vec![self.load(&topics)];
        if topics.contains(&Topic::Workloads) {
            tasks.push(self.load_details());
        }
        if topics.contains(&Topic::Repositories) {
            tasks.push(self.load_backups());
        }
        Task::batch(tasks)
    }

    fn load_page(&mut self) -> Task<Message> {
        self.outdated.extend(COMMON);
        self.outdated.extend(self.page.topics());
        self.reload()
    }

    /// Others may have changed what a dialog offers, so that it is loaded before.
    fn prepare(&mut self, dialog: Dialog) -> Task<Message> {
        let topics = dialog.topics();
        let Some(session) = self.session.as_ref().filter(|_| !topics.is_empty()) else {
            return self.update(Message::Prepared(self.epoch, dialog, Vec::new()));
        };
        self.overlay = None;
        let (client, host, epoch) = (session.client.clone(), self.host.clone(), self.epoch);
        let load = async move {
            let all = topics
                .iter()
                .map(|topic| topic.load(&client, host.as_deref()));
            // What is already known has to do if the server is slow.
            let all = tokio::time::timeout(PREPARATION, futures_util::future::join_all(all)).await;
            all.unwrap_or_default()
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
        };
        Task::perform(load, move |loaded| match loaded {
            Ok(loaded) => Message::Prepared(epoch, dialog.clone(), loaded),
            Err(_) => Message::LoginLost(epoch),
        })
    }

    fn load(&self, topics: &[Topic]) -> Task<Message> {
        let Some(session) = &self.session else {
            return Task::none();
        };
        let epoch = self.epoch;
        Task::batch(topics.iter().map(|topic| {
            let (topic, client, host) = (*topic, session.client.clone(), self.host.clone());
            let load = async move { topic.load(&client, host.as_deref()).await };
            Task::perform(load, move |loaded| match loaded {
                Ok(loaded) => Message::Loaded(epoch, Box::new(loaded)),
                Err(_) => Message::LoginLost(epoch),
            })
        }))
    }

    fn select(&mut self, vmid: u32) -> Task<Message> {
        if self.selected != Some(vmid) {
            self.tab = workload::Tab::default();
        }
        self.selected = Some(vmid);
        self.page = Page::Workload;
        self.overlay = None;
        if self
            .details
            .as_ref()
            .is_some_and(|(known, _)| *known != vmid)
        {
            self.details = None;
        }
        Task::batch([
            self.load(self.page.topics()),
            self.load_details(),
            self.load_past(),
        ])
    }

    /// Loads the graphs that are visible.
    fn load_past(&self) -> Task<Message> {
        let Some(session) = &self.session else {
            return Task::none();
        };
        let mut tasks = Vec::new();
        let mut load = |subject, range| {
            let (client, epoch) = (session.client.clone(), self.epoch);
            let nodes = self.data.cluster.value.iter();
            let nodes = nodes.flat_map(|cluster| &cluster.nodes);
            let nodes = nodes.filter(|node| node.online);
            let nodes: Vec<String> = nodes.map(|node| node.node.name.clone()).collect();
            let load = async move {
                match subject {
                    Subject::Hosts => client.cluster_history(&nodes, range).await,
                    Subject::Workload(vmid) => client.workload_history(vmid, range).await,
                }
            };
            tasks.push(Task::perform(load, move |view| match view {
                Err(err) if err.is_logged_out() => Message::LoginLost(epoch),
                view => {
                    let view = view.map_err(|err| err.explain());
                    Message::Past(past::Message::Loaded(epoch, subject, range, view))
                }
            }));
        };
        let has_graphs = self.page == Page::Workload && self.tab == workload::Tab::Summary;
        if let Some(vmid) = self.selected.filter(|_| has_graphs) {
            load(Subject::Workload(vmid), self.past.range);
        }
        let has_hosts = self.page == Page::Overview && self.is_admin();
        if let Some(range) = self.past.host_range.filter(|_| has_hosts) {
            load(Subject::Hosts, range);
        }
        Task::batch(tasks)
    }

    fn load_details(&self) -> Task<Message> {
        let workload = self.selected.and_then(|vmid| self.data.workload(vmid));
        let (Some(session), Some(workload)) = (&self.session, workload.cloned()) else {
            return Task::none();
        };
        let (client, epoch, vmid) = (session.client.clone(), self.epoch, workload.vmid);
        let load = async move { Details::load(&client, &workload).await };
        Task::perform(load, move |details| {
            Message::DetailsLoaded(epoch, vmid, Box::new(details))
        })
    }

    fn load_backups(&self) -> Task<Message> {
        let (Some(session), Some((name, _))) = (&self.session, &self.repository) else {
            return Task::none();
        };
        let (client, name, epoch) = (session.client.clone(), name.clone(), self.epoch);
        let load = async move {
            let stored = client.list_backups(&name).await;
            (name, stored.map_err(|err| err.explain()))
        };
        Task::perform(load, move |(name, stored)| {
            Message::BackupsLoaded(epoch, name, stored)
        })
    }

    fn run(&mut self, operation: Operation) -> Task<Message> {
        let Some(session) = &self.session else {
            return Task::none();
        };
        let form = match self.overlay.take() {
            Some(Overlay::Form(form)) => Some(form),
            _ => None,
        };
        self.next_job += 1;
        let id = self.next_job;
        self.jobs.insert(
            0,
            Job {
                id,
                title: operation.title,
                progress: Progress::Working(None, None),
                result: None,
                task: None,
                form,
                outdated: operation.outdated,
                reveal: operation.reveal,
                summary: operation.summary,
                ask: operation.ask,
            },
        );
        self.jobs.truncate(50);
        let (client, each) = (session.client.clone(), operation.each);
        work::run(client, operation.calls, each, move |progress| {
            Message::Progress(id, progress)
        })
    }

    fn advance(&mut self, id: u64, progress: Progress) -> Task<Message> {
        let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) else {
            return Task::none();
        };
        if let Progress::Working(_, Some(task)) = &progress {
            job.task = Some(*task);
        }
        let mut question = None;
        match &progress {
            Progress::Done(answer) => {
                // Its secrets are not needed any more.
                job.form = None;
                job.result = job.summary.map(|summary| summary(&self.text, answer));
                if let Some(reveal) = job.reveal.take()
                    && let Some(value) = answer.get(reveal.field).and_then(Value::as_str)
                {
                    self.overlay = Some(Overlay::Secret {
                        about: reveal.about,
                        value: value.to_owned(),
                        next: reveal.next,
                    });
                }
                question = job.ask.take().and_then(|ask| ask(answer));
            }
            // Nobody should miss that something did not work, or waits for a person.
            Progress::Failed(_) | Progress::NotApproved(_) | Progress::AwaitsApproval => {
                self.is_drawer_open = true;
            }
            Progress::LoggedOut => return self.update(Message::LoginLost(self.epoch)),
            Progress::Working(..) => {}
        }
        let is_final = progress.is_final();
        job.progress = progress;
        // The answer would be kept for nothing.
        if let Progress::Done(answer) = &mut job.progress {
            *answer = Value::Null;
        }
        if !is_final {
            return Task::none();
        }
        let outdated = std::mem::take(&mut job.outdated);
        if let Some(dialog) = question {
            self.overlay = dialogs::build(self, &dialog)
                .map(Box::new)
                .map(Overlay::Form);
        }
        self.expire(&outdated)
    }

    fn open(&mut self, target: Target) -> Task<Message> {
        // One window for each is enough.
        let open = self
            .consoles
            .iter()
            .find(|(_, open)| open.target.is_same(&target));
        if let Some((id, _)) = open {
            return window::gain_focus(*id);
        }
        let Some(session) = &self.session else {
            return Task::none();
        };
        if let Target::Desktop(desktop) = &target {
            desktop.remember(&mut self.prefs);
            save(&self.prefs, &self.paths);
        }
        self.overlay = None;
        let (mut console, settings) = Console::new(target, &self.data, self.prefs.media, self.ui());
        let (id, opened) = window::open(settings);
        let connect = console.connect(session.client.clone());
        self.consoles.insert(id, console);
        Task::batch([
            opened.discard(),
            connect.map(move |event| Message::Console(id, event)),
        ])
    }

    /// For pictures of pages without a server.
    #[cfg(test)]
    pub fn enter_for_test(&mut self, session: Session) {
        self.session = Some(session);
        self.epoch += 1;
        // This is what the pictures have.
        self.pixels = 2.0;
    }
}

fn save(prefs: &Preferences, paths: &Paths) {
    if let Err(err) = prefs.save(&paths.preferences) {
        warn!(%err, "the preferences are not saved");
    }
}

fn browse(field: usize, name: Option<String>) -> Task<Message> {
    let choose = async move {
        let dialog = rfd::AsyncFileDialog::new();
        match name {
            Some(name) => dialog.set_file_name(name).save_file().await,
            None => dialog.pick_file().await,
        }
    };
    Task::perform(choose, move |file| match file {
        Some(file) => {
            let path = file.path().display().to_string();
            Message::Form(Edit::Text(field, path))
        }
        None => Message::Nothing,
    })
}

/// The connection on which the cluster tells what happens.
struct LiveLink {
    epoch: u32,
    flows: bool,
    client: WhiteRClient,
}

impl Hash for LiveLink {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.epoch, self.flows).hash(state);
    }
}

impl LiveLink {
    fn run(&self) -> impl Stream<Item = Message> + use<> {
        let (epoch, flows, client) = (self.epoch, self.flows, self.client.clone());
        stream::channel(256, async move |mut output: Sender<Message>| {
            loop {
                let end = follow(&client, flows, epoch, &mut output).await;
                if let Err(ClientError::Rejected { status: 401, .. }) = end {
                    let _ = output.send(Message::LoginLost(epoch)).await;
                    return;
                }
                if output.send(Message::Link(epoch, Link::Down)).await.is_err() {
                    return;
                }
                tokio::time::sleep(RECONNECT).await;
            }
        })
    }
}

async fn follow(
    client: &WhiteRClient,
    flows: bool,
    epoch: u32,
    output: &mut Sender<Message>,
) -> Result<(), ClientError> {
    let mut events = client.watch(flows).await?;
    let _ = output.send(Message::Link(epoch, Link::Up)).await;
    while let Some(event) = events.next().await? {
        let link = Link::Event(Box::new(event));
        let _ = output.send(Message::Link(epoch, link)).await;
    }
    Ok(())
}
