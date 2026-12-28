//! What an administrator looks after: people, shared folders, e-mails, batteries, and versions.

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use whiter_client::{ApiRequest, HostUpdate, Installation, Method, UserPublicView};
use zeroize::Zeroizing;

use crate::Session;
use crate::connect::read_password;
use crate::output::{Format, confirm, note, say};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum Role {
    ReadOnly,
    Operator,
    Admin,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Operator => "operator",
            Self::Admin => "admin",
        }
    }
}

#[derive(Subcommand)]
pub enum UsersCommand {
    /// Show everybody who can log in.
    List,
    /// Add somebody. They choose a password of their own at the first login.
    Add {
        username: String,
        #[arg(long, value_enum)]
        role: Role,
        /// Project that they see, or * for all of them. Can be given several times.
        #[arg(long = "project", required_unless_present_any = ["all_projects"])]
        projects: Vec<String>,
        #[arg(long, conflicts_with = "projects")]
        all_projects: bool,
        /// Read the first password from the first line of the standard input.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Change what somebody may do. What is left out stays.
    Set {
        username: String,
        #[arg(long, value_enum)]
        role: Option<Role>,
        #[arg(long = "project")]
        projects: Vec<String>,
        /// `true` logs them out and keeps them out.
        #[arg(long)]
        disabled: Option<bool>,
    },
    /// Give somebody a new password, which they change at the next login.
    Reset {
        username: String,
        /// For somebody who has lost their phone.
        #[arg(long)]
        forget_second_factor: bool,
        #[arg(long)]
        password_stdin: bool,
    },
}

fn new_password(username: &str, from_stdin: bool) -> Result<Zeroizing<String>> {
    let password = read_password(&format!("New password of {username}: "), from_stdin)?;
    if !from_stdin && *read_password("New password again: ", false)? != *password {
        bail!("the passwords are different");
    }
    Ok(password)
}

pub async fn users(session: &Session, command: UsersCommand) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    match command {
        UsersCommand::List => {
            let answer = client.call(&ApiRequest::get(&["auth", "users"])).await?;
            let columns = [
                ("NAME", "/username"),
                ("ROLE", "/role"),
                ("PROJECTS", "/allowed_projects"),
                ("SECOND FACTOR", "/mfa_enabled"),
                ("DISABLED", "/disabled"),
            ];
            format.list(&columns, &answer)
        }
        UsersCommand::Add {
            username,
            role,
            projects,
            all_projects,
            password_stdin,
        } => {
            let projects = if all_projects {
                vec!["*".to_owned()]
            } else {
                projects
            };
            let password = new_password(&username, password_stdin)?;
            let body = Value::from_iter([
                ("username", Value::from(username.as_str())),
                ("password", password.as_str().into()),
                ("role", role.name().into()),
                ("allowed_projects", projects.into()),
                ("must_change_password", true.into()),
            ]);
            let request = ApiRequest::new(Method::POST, &["auth", "users"]).body(body);
            let answer = session.run(&request).await?;
            format.done(&format!("{username} can log in."), &answer)
        }
        UsersCommand::Set {
            username,
            role,
            projects,
            disabled,
        } => {
            let everybody: Vec<UserPublicView> =
                client.read(&ApiRequest::get(&["auth", "users"])).await?;
            let known = everybody.into_iter().find(|user| user.username == username);
            let known = known.with_context(|| format!("there is no user {username}"))?;
            let role = match role {
                Some(role) => role.name().into(),
                None => serde_json::to_value(known.role)?,
            };
            let projects = if projects.is_empty() {
                known.allowed_projects
            } else {
                projects
            };
            let body = Value::from_iter([
                ("role", role),
                ("allowed_projects", projects.into()),
                ("disabled", disabled.unwrap_or(known.disabled).into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["auth", "users", &username]).body(body);
            let answer = session.run(&request).await?;
            format.done(&format!("{username} is changed."), &answer)
        }
        UsersCommand::Reset {
            username,
            forget_second_factor,
            password_stdin,
        } => {
            let password = new_password(&username, password_stdin)?;
            let body = Value::from_iter([
                ("password", Value::from(password.as_str())),
                ("forget_second_factor", forget_second_factor.into()),
            ]);
            let path = ["auth", "users", &username, "reset"];
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.run(&request).await?;
            format.done(&format!("{username} has a new password."), &answer)
        }
    }
}

#[derive(Subcommand)]
pub enum SharesCommand {
    /// Show the shared folders.
    List,
    /// Share a folder of a host, or change how it is shared.
    Save {
        name: String,
        #[arg(long)]
        project: String,
        /// Existing folder on the host. The host makes a new one if this is left out.
        #[arg(long)]
        path: Option<String>,
        /// Let everybody on the host write in it, which most applications need.
        #[arg(long)]
        open: bool,
        /// Account that may open it as a network drive. Can be given several times.
        #[arg(long = "account")]
        accounts: Vec<String>,
        /// Network drives can only read.
        #[arg(long)]
        read_only: bool,
        #[arg(long)]
        node: Option<String>,
    },
    /// Stop sharing a folder. Its files stay.
    Delete {
        name: String,
        #[arg(long)]
        node: Option<String>,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Show the accounts for network drives.
    Accounts,
    /// Add an account for network drives, or give it a new password.
    SetAccount {
        name: String,
        #[arg(long)]
        password_stdin: bool,
        #[arg(long)]
        node: Option<String>,
    },
    DeleteAccount {
        name: String,
        #[arg(long)]
        node: Option<String>,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
}

pub async fn shares(session: &Session, command: SharesCommand) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    match command {
        SharesCommand::List => {
            let answer = client.call(&ApiRequest::get(&["shares"])).await?;
            let columns = [
                ("NAME", "/name"),
                ("HOST", "/node"),
                ("PROJECT", "/project_id"),
                ("FOLDER", "/path"),
                ("ACCOUNTS", "/accounts"),
                ("READ ONLY", "/read_only"),
                ("USED BY", "/used_by"),
            ];
            format.list(&columns, &answer)
        }
        SharesCommand::Save {
            name,
            project,
            path,
            open,
            accounts,
            read_only,
            node,
        } => {
            let body = Value::from_iter([
                ("project_id", Value::from(project)),
                ("path", path.into()),
                ("open", open.into()),
                ("accounts", accounts.into()),
                ("read_only", read_only.into()),
            ]);
            let request = ApiRequest::new(Method::PUT, &["shares", &name]).body(body);
            let answer = session.run(&request.on(node.as_deref())).await?;
            format.done(&format!("{name} is shared."), &answer)
        }
        SharesCommand::Delete { name, node, yes } => {
            confirm(&format!("Stop sharing {name}? Its files stay."), yes)?;
            let request = ApiRequest::new(Method::DELETE, &["shares", &name]);
            let answer = session.run(&request.on(node.as_deref())).await?;
            format.done(&format!("{name} is no longer shared."), &answer)
        }
        SharesCommand::Accounts => {
            let answer = client.call(&ApiRequest::get(&["share-accounts"])).await?;
            format.list(&[("NAME", "/name"), ("HOST", "/node")], &answer)
        }
        SharesCommand::SetAccount {
            name,
            password_stdin,
            node,
        } => {
            let password = new_password(&name, password_stdin)?;
            let body = Value::from_iter([("password", password.as_str())]);
            let request = ApiRequest::new(Method::PUT, &["share-accounts", &name]).body(body);
            let answer = session.run(&request.on(node.as_deref())).await?;
            format.done(&format!("{name} can open network drives."), &answer)
        }
        SharesCommand::DeleteAccount { name, node, yes } => {
            confirm(&format!("Delete the account {name}?"), yes)?;
            let request = ApiRequest::new(Method::DELETE, &["share-accounts", &name]);
            let answer = session.run(&request.on(node.as_deref())).await?;
            format.done(&format!("{name} is deleted."), &answer)
        }
    }
}

#[derive(Args)]
pub struct UpsRules {
    /// Driver of Network UPS Tools for a device that is connected to the host.
    #[arg(long, default_value = "usbhid-ups", conflicts_with_all = ["server", "ups_name"])]
    driver: String,
    /// Address of another computer that watches the device with Network UPS Tools.
    #[arg(long = "host")]
    server: Option<String>,
    /// What the device is called there.
    #[arg(long, default_value = "ups", requires = "server")]
    ups_name: String,
    /// Switch off after this many minutes without power, even if the battery would last longer.
    #[arg(long)]
    after_minutes: Option<u32>,
    /// Switch off when the battery has less than this left, in percent.
    #[arg(long, default_value_t = 30)]
    min_charge: u8,
    /// Let the device cut its outlets at the end, so that the host starts when the power is back.
    #[arg(long)]
    cut_outlets: bool,
}

impl UpsRules {
    fn body(self) -> Value {
        let source = match self.server {
            Some(address) => Value::from_iter([
                ("kind", "server".to_owned()),
                ("address", address),
                ("name", self.ups_name),
            ]),
            None => Value::from_iter([("kind", "usb".to_owned()), ("driver", self.driver)]),
        };
        let after = self.after_minutes.map(|minutes| minutes.saturating_mul(60));
        Value::from_iter([
            ("source", source),
            ("after_secs", after.into()),
            ("min_charge_pct", self.min_charge.into()),
            ("cut_outlets", self.cut_outlets.into()),
        ])
    }
}

#[derive(Subcommand)]
pub enum UpsCommand {
    /// Show the battery of a host.
    Show {
        #[arg(long)]
        node: Option<String>,
    },
    /// Shut a host down cleanly before its battery is empty.
    Set {
        #[command(flatten)]
        rules: UpsRules,
        #[arg(long)]
        node: Option<String>,
    },
    /// Do not watch the battery any more.
    Off {
        #[arg(long)]
        node: Option<String>,
    },
}

pub async fn ups(session: &Session, command: UpsCommand) -> Result<()> {
    let format = session.format;
    let path = ["host", "ups"];
    match command {
        UpsCommand::Show { node } => {
            let request = ApiRequest::get(&path).on(node.as_deref());
            format.show(&session.client.call(&request).await?)
        }
        UpsCommand::Set { rules, node } => {
            let request = ApiRequest::new(Method::PUT, &path).body(rules.body());
            let answer = session.run(&request.on(node.as_deref())).await?;
            format.done("The host watches the battery.", &answer)
        }
        UpsCommand::Off { node } => {
            let request = ApiRequest::new(Method::DELETE, &path).on(node.as_deref());
            let answer = session.run(&request).await?;
            format.done("The host does not watch a battery any more.", &answer)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum MailSecurity {
    /// Encrypted from the beginning, usually port 465.
    Tls,
    /// Encrypted after a greeting, usually port 587.
    StartTls,
    /// Everybody on the way can read it.
    None,
}

impl MailSecurity {
    fn parts(self) -> (&'static str, u16) {
        match self {
            Self::Tls => ("tls", 465),
            Self::StartTls => ("start_tls", 587),
            Self::None => ("none", 25),
        }
    }
}

#[derive(Subcommand)]
pub enum MailCommand {
    /// Show how notices are sent.
    Show,
    /// Send notices as e-mails.
    Set {
        #[arg(long = "host")]
        server: String,
        /// That of the kind of encryption if this is left out.
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, value_enum, default_value = "tls")]
        security: MailSecurity,
        /// The password is asked for, unless the present one should stay.
        #[arg(long)]
        username: Option<String>,
        #[arg(long)]
        from: String,
        /// Can be given several times.
        #[arg(long, required = true)]
        to: Vec<String>,
        /// Only about what cannot wait, such as a lost host.
        #[arg(long)]
        critical_only: bool,
        /// Keep the present password.
        #[arg(long, requires = "username", conflicts_with = "password_stdin")]
        keep_password: bool,
        #[arg(long)]
        password_stdin: bool,
    },
    /// Send an e-mail to try the settings.
    Test,
    /// Send no e-mails any more.
    Off,
}

pub async fn mail(session: &Session, command: MailCommand) -> Result<()> {
    let format = session.format;
    let path = ["notices", "mail"];
    match command {
        MailCommand::Show => format.show(&session.client.call(&ApiRequest::get(&path)).await?),
        MailCommand::Set {
            server,
            port,
            security,
            username,
            from,
            to,
            critical_only,
            keep_password,
            password_stdin,
        } => {
            let (security, usual_port) = security.parts();
            let mut body = vec![
                ("server", Value::from(server)),
                ("port", port.unwrap_or(usual_port).into()),
                ("security", security.into()),
                ("from", from.into()),
                ("to", to.into()),
                ("critical_only", critical_only.into()),
            ];
            if let Some(username) = username {
                if !keep_password {
                    let prompt = format!("Password of {username}: ");
                    let password = read_password(&prompt, password_stdin)?;
                    body.push(("password", password.as_str().into()));
                }
                body.push(("username", username.into()));
            }
            let request = ApiRequest::new(Method::PUT, &path).body(Value::from_iter(body));
            let answer = session.run(&request).await?;
            format.done(
                "Notices are sent as e-mails. Try it with `whiterctl mail test`.",
                &answer,
            )
        }
        MailCommand::Test => {
            let request = ApiRequest::new(Method::POST, &["notices", "mail", "test"]);
            let answer = session.run(&request).await?;
            format.done("The server has taken the e-mail.", &answer)
        }
        MailCommand::Off => {
            let answer = session.run(&ApiRequest::new(Method::DELETE, &path)).await?;
            format.done("No e-mails are sent any more.", &answer)
        }
    }
}

#[derive(Args)]
pub struct UpdateArgs {
    /// Install the new version. Workloads go on meanwhile.
    #[arg(long)]
    install: bool,
    /// The host that `whiterctl` is connected to if this is left out.
    #[arg(long)]
    node: Option<String>,
    /// Do not ask.
    #[arg(long, requires = "install")]
    yes: bool,
}

pub async fn update(session: &Session, args: UpdateArgs) -> Result<()> {
    let path = ["host", "update"];
    let request = ApiRequest::get(&path).query("refresh", "true");
    let answer = session
        .client
        .call(&request.on(args.node.as_deref()))
        .await?;
    let known: HostUpdate = serde_json::from_value(answer.clone())?;
    if !args.install {
        if session.format == Format::Json {
            return session.format.show(&answer);
        }
        return tell(&known);
    }
    if known.installation == Installation::Running {
        bail!("a new version is being installed already");
    }
    let Some(latest) = known.latest else {
        if let Some(problem) = known.problem {
            bail!("nothing is known about new versions: {problem}");
        }
        return say(&format!("{} is the newest version.", known.current));
    };
    if !known.can_install {
        bail!(
            "this host cannot install {latest} by itself, because it was not set up as a package"
        );
    }
    confirm(
        &format!(
            "Install {latest} in place of {}? The server starts again. Workloads go on.",
            known.current
        ),
        args.yes,
    )?;
    let body = Value::from_iter([("version", latest.as_str())]);
    let request = ApiRequest::new(Method::POST, &path).body(body);
    let answer = session.run(&request.on(args.node.as_deref())).await?;
    let sentence =
        format!("{latest} is being installed. `whiterctl update` shows whether it is there.");
    session.format.done(&sentence, &answer)
}

fn tell(known: &HostUpdate) -> Result<()> {
    match &known.installation {
        Installation::Running => note("A new version is being installed."),
        Installation::Failed { reason } => note(&format!("The last installation failed: {reason}")),
        Installation::Idle => {}
    }
    match (&known.latest, &known.problem) {
        (Some(latest), _) => {
            say(&format!(
                "{latest} is available. This host has {}.",
                known.current
            ))?;
            if let Some(page) = &known.page {
                say(&format!("What is new: {page}"))?;
            }
            if known.can_install {
                say("Install it with `whiterctl update --install`.")?;
            }
            Ok(())
        }
        (None, Some(problem)) => {
            say(&format!("This host has {}.", known.current))?;
            bail!("nothing is known about new versions: {problem}")
        }
        (None, None) => say(&format!("{} is the newest version.", known.current)),
    }
}
