//! Choosing a cluster and logging in to it.

use iced::task::Handle;
use iced::widget::{column, container, row, space};
use iced::{Alignment, Length, Padding};
use whiter_client::{ClientError, ClusterProfile, Profiles, SsoAttempt, fingerprint};
use zeroize::Zeroizing;

use crate::app::{self, App, Preference};
use crate::form::{choice, pick, tick};
use crate::icons::Icon;
use crate::prefs::Preferences;
use crate::session::{self, Browser, Credentials, Session};
use crate::ui::{Kind, Tone, View};
use crate::{logo, say};

#[derive(Debug, Clone)]
pub enum Message {
    /// `None` is for a new one.
    Cluster(Option<String>),
    Name(String),
    Addresses(String),
    Username(String),
    Password(String),
    Code(String),
    Submit,
    /// With another account, in the browser.
    Browse,
    Begun(Box<Browser>),
    /// Does not wait for the browser any more.
    Stop,
    /// The certificate is the right one.
    Trust,
    Distrust,
    Refused(Refusal),
    /// The last login cannot be continued.
    Idle,
}

#[derive(Debug, Clone)]
pub enum Refusal {
    /// Nobody vouches for the certificate of the server.
    UnknownCertificate(String),
    /// It is not the one that was accepted before.
    ChangedCertificate,
    Other(String),
}

pub struct Attempt {
    pub profile: ClusterProfile,
    /// Without them, the login continues in the browser.
    pub credentials: Option<Credentials>,
}

/// The browser asks for the code, which the person has to see here.
pub struct Waiting {
    pub attempt: SsoAttempt,
    /// Ends the waiting together with this.
    pub _task: Handle,
}

#[derive(Default)]
pub struct Login {
    known: Option<ClusterProfile>,
    name: String,
    addresses: String,
    username: String,
    password: Zeroizing<String>,
    code: String,
    pub is_busy: bool,
    pub error: Option<String>,
    is_changed_certificate: bool,
    /// Of the certificate that someone has to look at.
    unknown: Option<String>,
    /// With what the server was asked last.
    asked: Option<ClusterProfile>,
    in_browser: bool,
    pub waiting: Option<Waiting>,
}

pub async fn attempt(
    profile: ClusterProfile,
    credentials: Credentials,
) -> Result<Session, Refusal> {
    match session::login(profile.clone(), credentials).await {
        Ok(session) => Ok(session),
        Err(error) => Err(refusal(&profile, error).await),
    }
}

/// Begins a login that continues in the browser.
pub async fn begin(profile: ClusterProfile) -> Result<Browser, Refusal> {
    match session::begin(profile.clone()).await {
        Ok(browser) => Ok(browser),
        Err(error) => Err(refusal(&profile, error).await),
    }
}

async fn refusal(profile: &ClusterProfile, error: ClientError) -> Refusal {
    match error {
        ClientError::TlsPinMismatch(_) => Refusal::ChangedCertificate,
        ClientError::Network(_) if profile.tls_sha256_pin.is_none() => {
            // The server may only have a certificate that it has made itself.
            for endpoint in profile
                .endpoints
                .iter()
                .filter(|url| url.starts_with("https:"))
            {
                if let Ok(seen) = fingerprint(endpoint, None).await {
                    return Refusal::UnknownCertificate(seen);
                }
            }
            Refusal::Other(error.explain())
        }
        other => Refusal::Other(other.explain()),
    }
}

impl Login {
    pub fn new(profiles: &Profiles, prefs: &Preferences) -> Self {
        let mut login = Self::default();
        login.choose(profiles, prefs, None);
        login
    }

    fn choose(&mut self, profiles: &Profiles, prefs: &Preferences, name: Option<&str>) {
        self.known = profiles.find(name).ok().map(|(profile, _)| profile);
        let user = self
            .known
            .as_ref()
            .and_then(|known| prefs.users.get(&known.name));
        self.username = user.cloned().unwrap_or_default();
    }

    /// The cluster that was just logged in to, if it is new or has changed.
    pub fn accepted(&mut self) -> Option<ClusterProfile> {
        self.asked.take()
    }

    pub fn update(
        &mut self,
        message: Message,
        profiles: &Profiles,
        prefs: &Preferences,
    ) -> Option<Attempt> {
        match message {
            Message::Cluster(name) => {
                self.error = None;
                self.is_changed_certificate = false;
                match name {
                    Some(name) => self.choose(profiles, prefs, Some(&name)),
                    None => {
                        self.known = None;
                        self.username.clear();
                    }
                }
            }
            Message::Name(name) => self.name = name,
            Message::Addresses(addresses) => self.addresses = addresses,
            Message::Username(username) => self.username = username,
            Message::Password(password) => self.password = Zeroizing::new(password),
            Message::Code(code) => self.code = code,
            Message::Submit => {
                self.in_browser = false;
                return self.submit(None);
            }
            Message::Browse => {
                self.in_browser = true;
                return self.submit(None);
            }
            Message::Trust => {
                let pin = self.unknown.take();
                return self.submit(pin);
            }
            // The application waits for the browser.
            Message::Begun(_) => {}
            Message::Stop => {
                self.waiting = None;
                self.is_busy = false;
            }
            Message::Distrust => {
                self.unknown = None;
                self.asked = None;
            }
            Message::Refused(refusal) => {
                self.is_busy = false;
                self.waiting = None;
                match refusal {
                    Refusal::UnknownCertificate(seen) => self.unknown = Some(seen),
                    Refusal::ChangedCertificate => self.is_changed_certificate = true,
                    Refusal::Other(reason) => self.error = Some(reason),
                }
            }
            Message::Idle => self.is_busy = false,
        }
        None
    }

    fn submit(&mut self, pin: Option<String>) -> Option<Attempt> {
        if self.is_busy {
            return None;
        }
        let mut profile = match &self.known {
            Some(known) => known.clone(),
            None => {
                let endpoints = whiter_client::parse_addresses(&self.addresses);
                let name = match (self.name.trim(), endpoints.first()) {
                    (_, None) => return None,
                    ("", Some(first)) => first
                        .split("://")
                        .last()
                        .unwrap_or(first.as_str())
                        .to_owned(),
                    (name, _) => name.to_owned(),
                };
                ClusterProfile {
                    name,
                    endpoints,
                    tls_sha256_pin: None,
                }
            }
        };
        profile.tls_sha256_pin = pin.or(profile.tls_sha256_pin);
        let is_complete = !self.username.trim().is_empty() && !self.password.is_empty();
        if !is_complete && !self.in_browser {
            return None;
        }
        self.is_busy = true;
        self.error = None;
        self.is_changed_certificate = false;
        self.asked = Some(profile.clone());
        let code = self.code.trim();
        let credentials = (!self.in_browser).then(|| Credentials {
            username: self.username.trim().to_owned(),
            password: self.password.clone(),
            code: (!code.is_empty()).then(|| code.to_owned()),
            remember: false,
        });
        Some(Attempt {
            profile,
            credentials,
        })
    }
}

fn send(message: Message) -> app::Message {
    app::Message::Login(message)
}

pub fn view(app: &App) -> View<'_> {
    let ui = app.ui();
    let login = &app.login;
    let mut panel = column![
        container(logo::view(app, 46.0)).center_x(Length::Fill),
        space::vertical().height(6),
    ]
    .spacing(12);
    if let Some(seen) = &login.unknown {
        let content = column![
            ui.notice(
                Icon::ShieldAlert,
                Tone::Warn,
                say!(ui, "certificate-unknown")
            ),
            ui.small(say!(ui, "certificate-compare")),
            ui.mono(spaced(seen)),
            row![
                ui.button(
                    None,
                    say!(ui, "cancel"),
                    Kind::Ghost,
                    Some(send(Message::Distrust))
                ),
                space::horizontal(),
                ui.primary(
                    Icon::ShieldCheck,
                    say!(ui, "certificate-trust"),
                    send(Message::Trust)
                ),
            ],
        ];
        panel = panel.push(content.spacing(12));
    } else if let Some(waiting) = &login.waiting {
        let stop = send(Message::Stop);
        panel = panel.push(view_code(app, &waiting.attempt, stop));
    } else {
        panel = view_fields(app, panel);
    }
    let language = ui.text.language();
    let languages = crate::i18n::Language::ALL.map(|one| {
        let change = app::Message::Change(Preference::Language(one));
        (one.code().to_owned(), one == language, change)
    });
    let foot = row![
        ui.small(format!("WhiteR VE {}", env!("CARGO_PKG_VERSION"))),
        space::horizontal(),
        ui.pills(languages.into()),
    ]
    .align_y(Alignment::Center);
    let panel = ui
        .card(panel)
        .padding(Padding::from([28, 28]))
        .max_width(420);
    let content = column![panel, foot].spacing(12).max_width(420);
    container(content).center(Length::Fill).into()
}

fn view_fields<'a>(
    app: &'a App,
    mut panel: iced::widget::Column<'a, app::Message>,
) -> iced::widget::Column<'a, app::Message> {
    let ui = app.ui();
    let login = &app.login;
    let names: Vec<String> = app.profiles.clusters.keys().cloned().collect();
    if !names.is_empty() {
        let mut choices: Vec<_> = names
            .iter()
            .map(|name| choice(name.clone(), name.clone()))
            .collect();
        choices.push(choice("", say!(ui, "cluster-new")));
        let current = login.known.as_ref().map_or("", |known| known.name.as_str());
        let selected = choices
            .iter()
            .find(|choice| choice.value == current)
            .cloned();
        let list = pick(ui, &choices, selected, move |index| {
            send(Message::Cluster(names.get(index).cloned()))
        });
        let mut line = row![list].spacing(6).align_y(Alignment::Center);
        if let Some(known) = &login.known {
            let forget = app::Message::ForgetCluster(known.name.clone());
            line =
                line.push(ui.icon_button(Icon::Trash2, say!(ui, "cluster-forget"), Some(forget)));
        }
        panel = panel.push(labelled(app, say!(ui, "cluster"), line.into()));
    }
    if login.known.is_none() {
        let addresses = ui
            .input("pve-01.example.com:8006", &login.addresses, |new| {
                send(Message::Addresses(new))
            })
            .on_submit(send(Message::Submit));
        panel = panel.push(labelled(
            app,
            say!(ui, "cluster-addresses"),
            addresses.into(),
        ));
        let name = ui
            .input(&say!(ui, "optional"), &login.name, |new| {
                send(Message::Name(new))
            })
            .on_submit(send(Message::Submit));
        panel = panel.push(labelled(app, say!(ui, "name"), name.into()));
    }
    let username = ui
        .input("", &login.username, |new| send(Message::Username(new)))
        .on_submit(send(Message::Submit));
    let password = ui
        .input("", &login.password, |new| send(Message::Password(new)))
        .secure(true)
        .on_submit(send(Message::Submit));
    let code = ui
        .input(&say!(ui, "login-code-hint"), &login.code, |new| {
            send(Message::Code(new))
        })
        .on_submit(send(Message::Submit));
    panel = panel
        .push(labelled(app, say!(ui, "username"), username.into()))
        .push(labelled(app, say!(ui, "password"), password.into()))
        .push(labelled(app, say!(ui, "login-code"), code.into()))
        .push(tick(
            ui,
            say!(ui, "login-remember"),
            app.prefs.remember,
            |new| app::Message::Change(Preference::Remember(new)),
        ));
    if login.is_changed_certificate {
        let warning = say!(ui, "certificate-changed");
        panel = panel.push(ui.notice(Icon::ShieldAlert, Tone::Err, warning));
    }
    if let Some(error) = &login.error {
        panel = panel.push(ui.notice(Icon::TriangleAlert, Tone::Err, error.clone()));
    }
    let (label, message) = if login.is_busy {
        (say!(ui, "login-busy"), None)
    } else {
        (say!(ui, "log-in"), Some(send(Message::Submit)))
    };
    let submit = ui.button(Some(Icon::LockOpen), label, Kind::Primary, message);
    let browse = (!login.is_busy).then_some(send(Message::Browse));
    let browse = ui.button(None, say!(ui, "sso"), Kind::Ghost, browse);
    panel.push(row![browse, space::horizontal(), submit].align_y(Alignment::Center))
}

/// What the browser asks for, so that nobody finishes the sign-in of a stranger.
pub fn view_code<'a>(app: &'a App, attempt: &'a SsoAttempt, stop: app::Message) -> View<'a> {
    let ui = app.ui();
    let again = app::Message::Visit(attempt.url.clone());
    let code = ui.mono(attempt.code.as_str()).size(30);
    column![
        ui.body(say!(ui, "sso-code-note")),
        container(code).center_x(Length::Fill).padding(8),
        row![
            ui.button(None, say!(ui, "cancel"), Kind::Ghost, Some(stop)),
            space::horizontal(),
            ui.secondary(Icon::ExternalLink, say!(ui, "sso-again"), again),
        ],
    ]
    .spacing(12)
    .into()
}

fn labelled<'a>(app: &'a App, label: String, input: View<'a>) -> View<'a> {
    column![app.ui().name(label), input].spacing(6).into()
}

/// A fingerprint that people can compare.
pub fn spaced(fingerprint: &str) -> String {
    let mut result = String::new();
    for (index, letter) in fingerprint.chars().enumerate() {
        if index > 0 && index % 4 == 0 {
            result.push(' ');
        }
        result.push(letter);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_certificate_is_only_used_after_someone_has_agreed() {
        let (profiles, prefs) = (Profiles::default(), Preferences::default());
        let mut login = Login::new(&profiles, &prefs);
        let mut say = |message| login.update(message, &profiles, &prefs);
        assert!(say(Message::Submit).is_none());
        say(Message::Addresses("10.0.0.1:8006".to_owned()));
        say(Message::Username(" admin ".to_owned()));
        assert!(say(Message::Submit).is_none());
        say(Message::Password("secret".to_owned()));
        let first = say(Message::Submit);
        let first = first.map(|attempt| {
            let username = attempt.credentials.map(|known| known.username);
            (attempt.profile, username.unwrap_or_default())
        });
        let expected = ClusterProfile {
            name: "10.0.0.1:8006".to_owned(),
            endpoints: vec!["https://10.0.0.1:8006".to_owned()],
            tls_sha256_pin: None,
        };
        assert_eq!(first, Some((expected.clone(), "admin".to_owned())));
        // Not twice at the same time.
        assert!(say(Message::Submit).is_none());
        say(Message::Refused(Refusal::UnknownCertificate(
            "abcd".to_owned(),
        )));
        let second = say(Message::Trust).map(|attempt| attempt.profile);
        let pinned = ClusterProfile {
            tls_sha256_pin: Some("abcd".to_owned()),
            ..expected
        };
        assert_eq!(second, Some(pinned.clone()));
        assert_eq!(login.accepted(), Some(pinned));
    }

    #[test]
    fn the_browser_needs_no_password() {
        let (profiles, prefs) = (Profiles::default(), Preferences::default());
        let mut login = Login::new(&profiles, &prefs);
        let mut say = |message| login.update(message, &profiles, &prefs);
        assert!(say(Message::Browse).is_none());
        say(Message::Addresses("10.0.0.1:8006".to_owned()));
        let asks = |attempt: Option<Attempt>| attempt.map(|one| one.credentials.is_some());
        assert_eq!(asks(say(Message::Browse)), Some(false));
        let seen = Refusal::UnknownCertificate("abcd".to_owned());
        say(Message::Refused(seen));
        // Continues in the same way after the question.
        assert_eq!(asks(say(Message::Trust)), Some(false));
        say(Message::Stop);
        assert!(!login.is_busy);
    }

    #[test]
    fn fingerprints_are_readable() {
        assert_eq!(spaced("abcdef0123"), "abcd ef01 23");
    }
}
