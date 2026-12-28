//! Screens and shells, each in a window of its own that can be on any monitor.

mod keys;
mod screen;
mod speaker;
mod terminal;

use std::sync::Arc;
use std::time::Duration;

use iced::futures::SinkExt;
use iced::futures::channel::mpsc::Sender;
use iced::widget::{column, container, row, space, stack};
use iced::{Alignment, Length, Padding, Size, Task, clipboard, stream, task, window};
use tokio::sync::mpsc;
use whiter_client::{ClientError, Consent, Guarded, WhiteRClient};
use whiter_console::{
    ConsoleError, RdpTarget, ScreenInput, ScreenPhase, ScreenSession, Terminal, open_rdp, open_rfb,
};
use whiter_core::{AccentColor, ThemeMode, Workload, WorkloadKind};
use zeroize::Zeroizing;

use self::speaker::Speaker;
use crate::app;
use crate::data::Data;
use crate::i18n::Translator;
use crate::icons::Icon;
use crate::prefs::{Media, Preferences, RemoteDesktop};
use crate::say;
use crate::shell;
use crate::theme::Tokens;
use crate::ui::{Kind, Tone, Ui, View};

const CONSENT: Consent = Consent {
    wait: Duration::from_secs(5 * 60),
    always: false,
};
/// Output is collected this long, because a program can write faster than anybody reads.
const COLLECT: Duration = Duration::from_millis(8);
const COLLECT_BYTES: usize = 256 * 1024;

/// What a window shows.
#[derive(Debug, Clone)]
pub enum Target {
    /// Screen of a VM as the host sees it.
    Screen(u32),
    /// Shell of a container or of one of its services, or the serial console of a VM.
    Terminal(u32, Option<String>),
    Desktop(Desktop),
}

/// A remote desktop that is reached directly.
#[derive(Clone)]
pub struct Desktop {
    /// Id of the workload, for what is remembered about it.
    pub key: String,
    pub title: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub domain: Option<String>,
    pub password: Zeroizing<String>,
    pub size: (u16, u16),
    pub certificate: Option<String>,
}

impl std::fmt::Debug for Desktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Desktop({}@{}:{})", self.username, self.host, self.port)
    }
}

impl Desktop {
    pub fn remember(&self, prefs: &mut Preferences) {
        let known = prefs.desktops.entry(self.key.clone()).or_default();
        *known = RemoteDesktop {
            host: self.host.clone(),
            username: self.username.clone(),
            certificate: self.certificate.clone(),
        };
    }
}

impl Target {
    pub fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Screen(own), Self::Screen(other)) => own == other,
            (Self::Terminal(own, service), Self::Terminal(other, other_service)) => {
                own == other && service == other_service
            }
            (Self::Desktop(own), Self::Desktop(other)) => {
                (&own.host, own.port) == (&other.host, other.port)
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ToServer {
    Data(Vec<u8>),
    Size(u16, u16),
}

/// The session is not shown as text.
#[derive(Clone)]
pub struct Session(pub Arc<ScreenSession>);

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session")
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    AwaitsApproval,
    TerminalReady(mpsc::UnboundedSender<ToServer>),
    ScreenReady(Session),
    Live,
    Output(Vec<u8>),
    UnknownCertificate(String),
    /// With the reason, unless it is the usual end.
    Ended(Option<String>),

    Input(Vec<u8>),
    Resized(u16, u16),
    Scroll(i32),
    Copy(String),
    Paste,
    Pasted(Option<String>),
    ControlAltDelete,
    /// Hear the guest, or not any more.
    Sound,
    /// Share the clipboard with the guest, or not any more.
    Clipboard,
    /// Something may have been copied in another window.
    Focused,
    /// This was copied in the guest.
    Copied(Arc<str>),
    /// This was copied here.
    Shared(Option<String>),
    Fullscreen,
    Reconnect,
    /// The certificate with this fingerprint is the right one.
    Trust(String),
}

enum Phase {
    Connecting,
    AwaitsApproval,
    Live,
    UnknownCertificate(String),
    Ended(Option<String>),
}

enum Content {
    None,
    Terminal {
        terminal: Box<Terminal>,
        input: mpsc::UnboundedSender<ToServer>,
        cache: iced::widget::canvas::Cache,
        /// Nothing has arrived yet.
        is_silent: bool,
    },
    Screen {
        session: Session,
        view: Arc<screen::Shared>,
        /// Present while the sound is on.
        speaker: Option<Speaker>,
        /// The last text that both sides have, which does not have to be sent back.
        exchanged: Option<String>,
    },
}

pub struct Console {
    pub target: Target,
    pub title: String,
    workload: Option<Workload>,
    phase: Phase,
    content: Content,
    is_fullscreen: bool,
    connection: Option<task::Handle>,
    pub media: Media,
}

impl Console {
    pub fn new(target: Target, data: &Data, media: Media, ui: Ui<'_>) -> (Self, window::Settings) {
        let workload = match &target {
            Target::Screen(vmid) | Target::Terminal(vmid, _) => data.workload(*vmid).cloned(),
            Target::Desktop(_) => None,
        };
        let name = workload
            .as_ref()
            .map(|known| format!("{} {}", known.vmid, known.name));
        let name = name.unwrap_or_default();
        let (title, size) = match &target {
            Target::Screen(_) => (name, Size::new(1040.0, 810.0)),
            Target::Terminal(_, None) => (name, Size::new(980.0, 620.0)),
            Target::Terminal(_, Some(service)) => {
                (format!("{name} / {service}"), Size::new(980.0, 620.0))
            }
            Target::Desktop(desktop) => {
                let (width, height) = desktop.size;
                let size = Size::new(f32::from(width), f32::from(height) + BAR);
                (
                    format!("{} - {}", desktop.title, say!(ui, "remote-desktop")),
                    size,
                )
            }
        };
        let settings = shell::window(size, Size::new(480.0, 320.0));
        let console = Self {
            target,
            title,
            workload,
            phase: Phase::Connecting,
            content: Content::None,
            is_fullscreen: false,
            connection: None,
            media,
        };
        (console, settings)
    }

    /// Ends a connection that is still open.
    pub fn connect(&mut self, client: WhiteRClient) -> Task<Event> {
        self.phase = Phase::Connecting;
        self.content = Content::None;
        let target = self.target.clone();
        let workload = self.workload.clone();
        let events = stream::channel(64, async move |mut output: Sender<Event>| {
            let end = match (target, workload) {
                (Target::Desktop(desktop), _) => show_desktop(desktop, &mut output).await,
                (Target::Screen(_), Some(workload)) => {
                    show_screen(&client, &workload, &mut output).await
                }
                (Target::Terminal(_, service), Some(workload)) => {
                    run_terminal(&client, &workload, service.as_deref(), &mut output).await
                }
                // It was deleted a moment ago.
                (_, None) => Ok(None),
            };
            let reason = end.unwrap_or_else(|err| Some(err.explain()));
            let _ = output.send(Event::Ended(reason)).await;
        });
        let (task, handle) = Task::stream(events).abortable();
        self.connection = Some(handle.abort_on_drop());
        task
    }

    /// Keeps the certificate that someone has accepted.
    pub fn remember(&self, prefs: &mut Preferences, fingerprint: &str) {
        if let Target::Desktop(desktop) = &self.target {
            let known = prefs.desktops.entry(desktop.key.clone()).or_default();
            known.certificate = Some(fingerprint.to_owned());
        }
    }

    pub fn update(
        &mut self,
        id: window::Id,
        event: Event,
        client: Option<WhiteRClient>,
        text: &Translator,
    ) -> Task<Event> {
        match event {
            Event::AwaitsApproval => self.phase = Phase::AwaitsApproval,
            Event::TerminalReady(input) => {
                self.phase = Phase::Live;
                self.content = Content::Terminal {
                    terminal: Box::new(Terminal::new(120, 32)),
                    input,
                    cache: iced::widget::canvas::Cache::new(),
                    is_silent: true,
                };
            }
            Event::ScreenReady(session) => {
                self.content = Content::Screen {
                    session,
                    view: Arc::new(screen::Shared::default()),
                    speaker: None,
                    exchanged: None,
                };
                self.play();
            }
            Event::Live => {
                self.phase = Phase::Live;
                return self.look_at_clipboard();
            }
            Event::Sound => {
                self.media.sound = !self.media.sound;
                self.play();
            }
            Event::Clipboard => {
                self.media.clipboard = !self.media.clipboard;
                return self.look_at_clipboard();
            }
            Event::Focused => return self.look_at_clipboard(),
            Event::Copied(content) => {
                if let Content::Screen { exchanged, .. } = &mut self.content
                    && self.media.clipboard
                    && exchanged.as_deref() != Some(&*content)
                {
                    *exchanged = Some(content.as_ref().to_owned());
                    return clipboard::write(content.as_ref().to_owned());
                }
            }
            Event::Shared(content) => {
                if let Content::Screen {
                    session, exchanged, ..
                } = &mut self.content
                    && let Some(content) = content.map(|content| content.replace("\r\n", "\n"))
                    && exchanged.as_ref() != Some(&content)
                {
                    *exchanged = Some(content.clone());
                    session.0.send(ScreenInput::Clipboard(content));
                }
            }
            Event::UnknownCertificate(seen) => self.phase = Phase::UnknownCertificate(seen),
            Event::Ended(reason) => {
                // What was asked before is still open.
                if !matches!(self.phase, Phase::UnknownCertificate(_)) {
                    self.phase = Phase::Ended(reason);
                }
            }
            Event::Output(output) => {
                if let Content::Terminal {
                    terminal,
                    input,
                    cache,
                    is_silent,
                } = &mut self.content
                {
                    *is_silent = false;
                    let answer = terminal.feed(&output);
                    if !answer.is_empty() {
                        let _ = input.send(ToServer::Data(answer));
                    }
                    cache.clear();
                }
            }
            Event::Input(bytes) => {
                if let Content::Terminal {
                    terminal,
                    input,
                    cache,
                    ..
                } = &mut self.content
                {
                    terminal.scroll_to_end();
                    cache.clear();
                    let _ = input.send(ToServer::Data(bytes));
                }
            }
            Event::Resized(cols, rows) => {
                if let Content::Terminal {
                    terminal,
                    input,
                    cache,
                    ..
                } = &mut self.content
                {
                    terminal.resize(cols, rows);
                    cache.clear();
                    let _ = input.send(ToServer::Size(cols, rows));
                }
            }
            Event::Scroll(lines) => {
                if let Content::Terminal {
                    terminal, cache, ..
                } = &mut self.content
                {
                    terminal.scroll(lines);
                    cache.clear();
                }
            }
            Event::Copy(content) => return clipboard::write(content),
            Event::Paste => return clipboard::read().map(Event::Pasted),
            Event::Pasted(content) => {
                if let Content::Terminal {
                    terminal, input, ..
                } = &mut self.content
                    && let Some(content) = content
                {
                    let _ = input.send(ToServer::Data(terminal.encode_paste(&content)));
                }
            }
            Event::ControlAltDelete => {
                if let Content::Screen { session, .. } = &self.content {
                    session.0.press(&keys::CONTROL_ALT_DELETE);
                }
            }
            Event::Fullscreen => {
                self.is_fullscreen = !self.is_fullscreen;
                let mode = if self.is_fullscreen {
                    window::Mode::Fullscreen
                } else {
                    window::Mode::Windowed
                };
                return window::set_mode(id, mode);
            }
            Event::Trust(fingerprint) => {
                if let Target::Desktop(desktop) = &mut self.target {
                    desktop.certificate = Some(fingerprint);
                }
                return self.reconnect(client, text);
            }
            Event::Reconnect => return self.reconnect(client, text),
        }
        Task::none()
    }

    /// Turns the sound on or off, as the user wants it.
    fn play(&mut self) {
        if let Content::Screen {
            session, speaker, ..
        } = &mut self.content
        {
            session.0.send(ScreenInput::Sound(self.media.sound));
            *speaker = self
                .media
                .sound
                .then(|| Speaker::start(Arc::clone(&session.0.screen)));
        }
    }

    fn look_at_clipboard(&self) -> Task<Event> {
        match self.content {
            Content::Screen { .. } if self.media.clipboard => clipboard::read().map(Event::Shared),
            _ => Task::none(),
        }
    }

    fn reconnect(&mut self, client: Option<WhiteRClient>, text: &Translator) -> Task<Event> {
        match client {
            Some(client) => self.connect(client),
            None => {
                self.phase = Phase::Ended(Some(text.get(crate::key!("login-lost"))));
                Task::none()
            }
        }
    }

    /// The guest decides whether something appears on the serial port of a VM.
    fn is_serial(&self) -> bool {
        let kind = self.workload.as_ref().map(|known| known.kind);
        matches!(self.target, Target::Terminal(..)) && kind == Some(WorkloadKind::KvmVm)
    }

    pub fn view<'a>(&'a self, ui: Ui<'a>, id: window::Id) -> View<'a> {
        let send = move |event| app::Message::Console(id, event);
        // Programs choose their colors for a dark background.
        let shell = if ui.tokens.is_dark {
            ui
        } else {
            let tokens = Tokens::new(ThemeMode::DarkPureBlack, true, AccentColor::Platinum);
            Ui { tokens, ..ui }
        };
        let is_shell = matches!(self.content, Content::Terminal { .. });
        let canvas = match self.phase {
            Phase::Live if is_shell => shell.tokens.canvas,
            _ => ui.tokens.canvas,
        };
        let content: View<'a> = match (&self.phase, &self.content) {
            (
                Phase::Live,
                Content::Terminal {
                    terminal,
                    cache,
                    is_silent,
                    ..
                },
            ) => {
                let cells = terminal::view(shell, terminal, cache, id);
                if *is_silent && self.is_serial() {
                    let hint = container(shell.small(say!(ui, "console-silent")));
                    stack![cells, hint.align_bottom(Length::Fill).padding(12)].into()
                } else {
                    cells
                }
            }
            (Phase::Live, Content::Screen { session, view, .. }) => {
                let draws_pointer = matches!(self.target, Target::Desktop(_));
                screen::View::new(session.clone(), Arc::clone(view), id, draws_pointer).into()
            }
            (Phase::Connecting | Phase::Live, _) => {
                centered(ui.empty(Icon::Plug, say!(ui, "console-connecting")))
            }
            (Phase::AwaitsApproval, _) => {
                centered(ui.empty(Icon::ShieldAlert, say!(ui, "console-awaits-approval")))
            }
            (Phase::UnknownCertificate(seen), _) => {
                let trust = send(Event::Trust(seen.clone()));
                let content = column![
                    ui.notice(
                        Icon::ShieldAlert,
                        Tone::Warn,
                        say!(ui, "certificate-unknown")
                    ),
                    ui.small(say!(ui, "certificate-compare-guest")),
                    ui.mono(crate::pages::login::spaced(seen)),
                    ui.primary(Icon::ShieldCheck, say!(ui, "certificate-trust"), trust),
                ];
                centered(ui.card(content.spacing(12)).max_width(520).into())
            }
            (Phase::Ended(reason), _) => {
                let again = send(Event::Reconnect);
                let mut content = column![].spacing(12).align_x(Alignment::Center);
                content = content.push(ui.empty(Icon::Link2Off, say!(ui, "console-ended")));
                if let Some(reason) = reason {
                    content = content.push(ui.notice(Icon::Info, Tone::Err, reason.clone()));
                }
                content = content.push(ui.primary(Icon::RefreshCw, say!(ui, "reconnect"), again));
                centered(container(content).max_width(520).into())
            }
        };
        let tokens = ui.tokens;
        let content = container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(canvas.into()),
                ..container::Style::default()
            });
        if self.is_fullscreen {
            return content.into();
        }
        let (icon, about) = match &self.target {
            Target::Screen(_) => (Icon::Monitor, say!(ui, "console-screen")),
            Target::Terminal(..) if self.is_serial() => {
                (Icon::Terminal, say!(ui, "console-serial"))
            }
            Target::Terminal(..) => (Icon::Terminal, say!(ui, "console-shell")),
            Target::Desktop(_) => (Icon::ExternalLink, "IronRDP".to_owned()),
        };
        let mut bar = row![
            ui.icon(icon, 15.0, tokens.accent),
            ui.name(self.title.as_str()),
            ui.small(about),
            space::horizontal(),
        ]
        .spacing(9)
        .align_y(Alignment::Center);
        let is_live = matches!(self.phase, Phase::Live);
        if matches!(self.content, Content::Screen { .. }) {
            let keys = is_live.then(|| send(Event::ControlAltDelete));
            let label = "Ctrl+Alt+Del".to_owned();
            bar = bar.push(ui.button(Some(Icon::Keyboard), label, Kind::Secondary, keys));
            let (icon, hint) = if self.media.sound {
                (Icon::Volume2, say!(ui, "screen-sound-off"))
            } else {
                (Icon::VolumeX, say!(ui, "screen-sound-on"))
            };
            bar = bar.push(ui.icon_button(icon, hint, Some(send(Event::Sound))));
            let (icon, hint) = if self.media.clipboard {
                (Icon::ClipboardCheck, say!(ui, "screen-clipboard-off"))
            } else {
                (Icon::ClipboardX, say!(ui, "screen-clipboard-on"))
            };
            bar = bar.push(ui.icon_button(icon, hint, Some(send(Event::Clipboard))));
        }
        bar = bar.push(ui.icon_button(
            Icon::Maximize,
            say!(ui, "fullscreen-hint"),
            Some(send(Event::Fullscreen)),
        ));
        let bar = container(bar)
            .padding(Padding::from([0, 12]))
            .center_y(BAR - 1.0)
            .style(move |_| container::Style {
                background: Some(tokens.surface.into()),
                ..container::Style::default()
            });
        column![bar, ui.line(), content].into()
    }
}

/// Height of what is above the content.
const BAR: f32 = 42.0;

fn centered(content: View<'_>) -> View<'_> {
    container(content).center(Length::Fill).padding(24).into()
}

type End = Result<Option<String>, ClientError>;

async fn ask(
    client: &WhiteRClient,
    guarded: &Guarded,
    output: &mut Sender<Event>,
) -> Result<serde_json::Value, ClientError> {
    client
        .call_guarded(guarded, CONSENT, |_| {
            let _ = output.try_send(Event::AwaitsApproval);
        })
        .await
}

async fn run_terminal(
    client: &WhiteRClient,
    workload: &Workload,
    service: Option<&str>,
    output: &mut Sender<Event>,
) -> End {
    let guarded = Guarded::terminal(workload, service, 120, 32);
    let permission = ask(client, &guarded, output).await?;
    let mut console = client.open_terminal(&permission).await?;
    let (input, mut inputs) = mpsc::unbounded_channel();
    let _ = output.send(Event::TerminalReady(input)).await;
    loop {
        tokio::select! {
            data = console.output.next() => {
                let Some(mut data) = data? else {
                    return Ok(None);
                };
                let collected = async {
                    while data.len() < COLLECT_BYTES {
                        match console.output.next().await {
                            Ok(Some(more)) => data.extend(more),
                            end => return Some(end),
                        }
                    }
                    None
                };
                let end = tokio::time::timeout(COLLECT, collected).await.ok().flatten();
                let _ = output.send(Event::Output(data)).await;
                if let Some(end) = end {
                    return end.map(|_| None);
                }
            }
            input = inputs.recv() => match input {
                Some(ToServer::Data(data)) => console.input.send(&data).await?,
                Some(ToServer::Size(cols, rows)) => console.input.resize(cols, rows).await?,
                // The window is gone.
                None => {
                    console.input.close().await;
                    return Ok(None);
                }
            },
        }
    }
}

async fn show_screen(
    client: &WhiteRClient,
    workload: &Workload,
    output: &mut Sender<Event>,
) -> End {
    let permission = ask(client, &Guarded::display(workload), output).await?;
    let console = client.open_display(&permission).await?;
    Ok(follow(open_rfb(console.into_stream()), output).await)
}

async fn show_desktop(desktop: Desktop, output: &mut Sender<Event>) -> End {
    let target = RdpTarget {
        host: desktop.host,
        port: desktop.port,
        username: desktop.username,
        password: desktop.password,
        domain: desktop.domain,
        width: desktop.size.0,
        height: desktop.size.1,
        certificate: desktop.certificate,
        tunnel: None,
    };
    match open_rdp(target).await {
        Ok(session) => Ok(follow(session, output).await),
        Err(ConsoleError::UnknownCertificate { fingerprint, .. }) => {
            let _ = output.send(Event::UnknownCertificate(fingerprint)).await;
            Ok(None)
        }
        Err(err) => Ok(Some(err.to_string())),
    }
}

/// The window looks at the picture itself, so that only the beginning and the end are told.
async fn follow(session: ScreenSession, output: &mut Sender<Event>) -> Option<String> {
    let mut state = session.screen.watch();
    let session = Session(Arc::new(session));
    let _ = output.send(Event::ScreenReady(session)).await;
    let mut is_live = false;
    let mut copied = None;
    loop {
        let now = state.borrow_and_update().clone();
        if now.clipboard != copied {
            copied.clone_from(&now.clipboard);
            if let Some(content) = now.clipboard {
                let _ = output.send(Event::Copied(content)).await;
            }
        }
        match now.phase {
            ScreenPhase::Ended(reason) => return reason,
            ScreenPhase::Live if !is_live => {
                is_live = true;
                let _ = output.send(Event::Live).await;
            }
            ScreenPhase::Live | ScreenPhase::Connecting => {}
        }
        if state.changed().await.is_err() {
            return None;
        }
    }
}
