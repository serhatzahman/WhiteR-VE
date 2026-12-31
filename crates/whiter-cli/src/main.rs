//! `whiterctl` controls WhiteR VE clusters from the command line.

#![forbid(unsafe_code)]

mod apps;
mod backup;
mod care;
mod computer;
mod connect;
mod describe;
mod history;
mod manage;
mod netstore;
mod output;
mod snapshots;
mod status;
mod storage;
mod workloads;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value};
use whiter_client::{
    ApiRequest, ClientError, ConnectionOptions, Consent, Guarded, JitApproval, JitApprovalStatus,
    Method, WhiteRClient,
};
use whiter_core::Severity;
use whiter_iac::{Context, IacError};
use zeroize::Zeroizing;

use crate::output::{Format, confirm, note, say, write};

#[derive(Parser)]
#[command(name = "whiterctl", version, about = "Controls WhiteR VE clusters")]
struct Cli {
    #[command(flatten)]
    options: Options,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Args)]
struct Options {
    /// Name of a cluster from `whiterctl login`. That of the last login if this is left out.
    #[arg(long, global = true, env = "WHITER_CLUSTER")]
    cluster: Option<String>,
    /// Address instead of the saved ones.
    #[arg(
        long = "server",
        global = true,
        env = "WHITER_ENDPOINT",
        value_name = "URL"
    )]
    endpoint: Option<String>,
    /// Access token. Prefer the environment variable, because command-line arguments are visible
    /// to other local users.
    #[arg(long, global = true, env = "WHITER_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// SHA-256 fingerprint of the server certificate, for certificates without an authority.
    #[arg(long, global = true, env = "WHITER_TLS_SHA256_PIN")]
    tls_sha256_pin: Option<String>,
    #[arg(long, short, global = true, value_enum, default_value_t = Format::Text)]
    output: Format,
    /// Minutes to wait until somebody approves the destruction of something. 0 fails right away.
    #[arg(long, global = true, default_value_t = 15)]
    approval_wait: u64,
    /// Approve what this command asks for right away, where the cluster lets administrators
    /// approve their own requests. It is recorded as such.
    #[arg(long, global = true)]
    approve_own: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Log in to a cluster and remember it.
    Login(connect::LoginArgs),
    /// Delete the token of a cluster from this computer.
    Logout,
    /// Clusters that this computer knows.
    #[command(subcommand)]
    Clusters(connect::ClustersCommand),
    /// Change your password.
    Password {
        /// Read the current and the new password from the first two lines of the standard input.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Show the hosts of the cluster and what needs attention.
    Status,
    /// Move all workloads away from a host, or let the cluster use it again.
    Maintenance { node: String, mode: Switch },
    /// Virtual machines, containers, and stacks.
    #[command(subcommand, alias = "vm")]
    Workloads(workloads::WorkloadsCommand),
    /// Ready-made applications such as Nextcloud or Jellyfin.
    #[command(subcommand)]
    Apps(apps::AppsCommand),
    /// Earlier states of the disks of a workload.
    #[command(subcommand)]
    Snapshots(snapshots::SnapshotsCommand),
    /// Show what a workload or a host has used.
    History(history::HistoryArgs),
    /// Show the storage pools of a host, and when they will be full.
    Storage {
        #[arg(long)]
        node: Option<String>,
    },
    /// Show the disks of a host that nothing uses, or make a storage pool out of one.
    Disks {
        #[arg(long, global = true)]
        node: Option<String>,
        #[command(subcommand)]
        command: Option<storage::DisksCommand>,
    },
    /// Show the folders of other computers (NFS, SMB) on a host, add one, or take one away.
    Folders {
        #[arg(long, global = true)]
        node: Option<String>,
        #[command(subcommand)]
        command: Option<netstore::FoldersCommand>,
    },
    /// Show the disks of other computers that a host reaches over iSCSI, or log in to more.
    Iscsi {
        #[arg(long, global = true)]
        node: Option<String>,
        #[command(subcommand)]
        command: Option<netstore::IscsiCommand>,
    },
    /// Who may open the web interface of the cluster.
    #[command(subcommand)]
    Web(storage::WebCommand),
    /// Show the networks, or the addresses they have given to workloads.
    Networks {
        #[arg(long)]
        addresses: bool,
    },
    /// Backups and restores.
    #[command(subcommand)]
    Backup(backup::BackupCommand),
    /// Back the files of this computer up to the cluster, and get them back.
    #[command(subcommand)]
    Pc(computer::PcCommand),
    /// Show what a description in YAML would change.
    Plan(describe::DescriptionArgs),
    /// Make the cluster match a description in YAML.
    Apply(describe::ApplyArgs),
    /// Write a description of existing workloads.
    Export { vmids: Vec<u32> },
    /// Show long operations.
    Tasks {
        #[arg(long)]
        node: Option<String>,
    },
    /// Requests of others that need your approval.
    #[command(subcommand)]
    Approvals(ApprovalsCommand),
    /// Access tokens for programs.
    #[command(subcommand)]
    Tokens(TokensCommand),
    /// Measure a storage pool or the network.
    #[command(subcommand)]
    Benchmark(BenchmarkCommand),
    /// Write an encrypted archive of the settings of a host to a file.
    ConfigBackup {
        out: PathBuf,
        #[arg(long)]
        node: Option<String>,
        /// Read the passphrase from a file instead of asking.
        #[arg(long)]
        passphrase_file: Option<PathBuf>,
    },
    /// People who can log in.
    #[command(subcommand)]
    Users(manage::UsersCommand),
    /// Folders of hosts for applications and network drives.
    #[command(subcommand)]
    Shares(manage::SharesCommand),
    /// Show what a health check of a host finds, worst first.
    Checkup {
        #[arg(long)]
        node: Option<String>,
    },
    /// Write a file for whoever helps with a problem: versions, states, and logs of a host,
    /// without passwords.
    SupportBundle {
        out: PathBuf,
        #[arg(long)]
        node: Option<String>,
    },
    /// Show the pools of a host as their disks see them, or look after their disks.
    Pools {
        #[arg(long, global = true)]
        node: Option<String>,
        #[command(subcommand)]
        command: Option<care::PoolsCommand>,
    },
    /// Deleted workloads that can still come back.
    #[command(subcommand)]
    Bin(care::BinCommand),
    /// Show the cards of a host that a VM can get for itself.
    Devices {
        #[arg(long)]
        node: Option<String>,
    },
    /// Show the network cards that connect a host, or connect it through others.
    Uplink {
        #[arg(long, global = true)]
        node: Option<String>,
        #[command(subcommand)]
        command: Option<care::UplinkCommand>,
    },
    /// Logs for a log server.
    #[command(subcommand)]
    Syslog(care::SyslogCommand),
    /// People of an LDAP directory or of Active Directory.
    #[command(subcommand)]
    Directory(care::DirectoryCommand),
    /// Update all hosts of the cluster, one after the other.
    #[command(subcommand)]
    UpdateAll(care::UpdateAllCommand),
    /// Plans for the day a site is lost.
    #[command(subcommand)]
    Recovery(care::RecoveryCommand),
    /// The battery that a host relies on when the power fails.
    #[command(subcommand)]
    Ups(manage::UpsCommand),
    /// Notices as e-mails.
    #[command(subcommand)]
    Mail(manage::MailCommand),
    /// Show whether there is a new version for a host, and install it.
    Update(manage::UpdateArgs),
    /// Show what people should hear about, such as lost hosts and failed backups.
    Notices {
        /// Only those after this number.
        #[arg(long, default_value_t = 0)]
        after: u64,
        /// Go on and show new ones as they happen.
        #[arg(long)]
        follow: bool,
    },
    /// Show who has done what.
    Audit {
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Send any request, such as `api GET storage/pools`.
    Api {
        method: Verb,
        /// What follows /api/v1/ in the address.
        path: String,
        /// Body as JSON, or @FILE.
        #[arg(long, short)]
        data: Option<String>,
        /// Such as node=host-2.
        #[arg(long, short, value_parser = parameter)]
        query: Vec<(String, String)>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "UPPER")]
enum Verb {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Subcommand)]
enum ApprovalsCommand {
    /// Show the requests.
    List,
    Approve {
        id: String,
    },
    Deny {
        id: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
enum Scope {
    ReadOnly,
    Operator,
    Admin,
    /// Only hear about problems, such as a phone.
    Notices,
}

#[derive(Subcommand)]
enum TokensCommand {
    /// Show your tokens, or those of everybody for administrators.
    List,
    /// Make a token. It is shown only once.
    Create {
        name: String,
        #[arg(long, value_enum)]
        scope: Scope,
        /// Only this project. Can be given several times.
        #[arg(long = "project")]
        projects: Vec<String>,
        /// For a language model: everything it does is marked in the audit log.
        #[arg(long)]
        mcp: bool,
        #[arg(long, default_value_t = 90)]
        days: u16,
    },
    Delete {
        id: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum BenchmarkCommand {
    /// Measure a storage pool. Everything else in it is slower meanwhile.
    Disk {
        pool: String,
        #[arg(long)]
        node: Option<String>,
    },
    /// Measure the network to another host.
    Network {
        to: String,
        #[arg(long)]
        node: Option<String>,
    },
}

fn parameter(text: &str) -> Result<(String, String), String> {
    let (name, value) = text.split_once('=').ok_or("expected name=value")?;
    Ok((name.to_owned(), value.to_owned()))
}

/// A connection to a cluster, and how to show things.
pub struct Session {
    pub client: WhiteRClient,
    pub format: Format,
    consent: Consent,
}

impl Session {
    pub fn context(&self) -> Context<'_> {
        Context {
            client: &self.client,
            consent: self.consent,
            notify: &note,
        }
    }

    /// Sends a request and waits for the end of what it begins.
    pub async fn run(&self, request: &ApiRequest) -> Result<Value> {
        Ok(self.context().run(request).await?)
    }

    pub async fn run_guarded(&self, guarded: &Guarded) -> Result<Value> {
        Ok(self.context().run_guarded(guarded).await?)
    }
}

/// All commands together need more room than the megabyte Windows gives the first thread.
const STACK_BYTES: usize = 8 * 1024 * 1024;

fn main() -> Result<()> {
    let work = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(Box::pin(async_main()))
        })?;
    match work.join() {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

async fn async_main() -> Result<()> {
    let Cli { options, command } = Cli::parse();
    let format = options.output;
    // These do not need a connection yet.
    let command = match command {
        Commands::Login(args) => {
            return connect::login(args, options.tls_sha256_pin, format).await;
        }
        Commands::Logout => return connect::logout(options.cluster.as_deref()),
        Commands::Clusters(command) => return connect::clusters(command, format),
        other => other,
    };
    let connection = ConnectionOptions {
        cluster: options.cluster,
        endpoint: options.endpoint,
        token: options.token.map(Zeroizing::new),
        tls_sha256_pin: options.tls_sha256_pin,
    };
    let session = Session {
        client: connection
            .connect()
            .await?
            .approving_own(options.approve_own),
        format,
        consent: Consent {
            wait: Duration::from_secs(options.approval_wait.saturating_mul(60)),
            always: false,
        },
    };
    match run(&session, command).await {
        Err(err) => Err(match advice(&err) {
            Some(advice) => err.context(advice),
            None => err,
        }),
        Ok(()) => Ok(()),
    }
}

/// What to do about an error that has little to do with the command.
fn advice(err: &anyhow::Error) -> Option<&'static str> {
    let in_description = || match err.downcast_ref()? {
        IacError::Client(err) | IacError::Step { source: err, .. } => Some(err),
        _ => None,
    };
    match err.downcast_ref().or_else(in_description)? {
        ClientError::Rejected { status: 401, .. } => {
            Some("log in again with `whiterctl login`, or check the token")
        }
        ClientError::Rejected {
            status: 403,
            message,
        } if message.starts_with("password change required") => {
            Some("choose a password of your own with `whiterctl password` first")
        }
        _ => None,
    }
}

async fn networks(session: &Session, addresses: bool) -> Result<()> {
    let answer = session.client.call(&ApiRequest::get(&["networks"])).await?;
    if !addresses {
        let columns = [
            ("NAME", "/name"),
            ("PROJECT", "/project_id"),
            ("TYPE", "/segment/type"),
            ("ADDRESS", "/address"),
            ("NAT", "/nat"),
            ("ACTIVE", "/active"),
            ("DESCRIPTION", "/description"),
        ];
        return session.format.list(&columns, &answer);
    }
    let mut leases = Vec::new();
    for network in answer.as_array().into_iter().flatten() {
        let known = network.get("leases").and_then(Value::as_array);
        for lease in known.into_iter().flatten() {
            let mut lease = lease.clone();
            if let (Value::Object(lease), Some(name)) = (&mut lease, network.get("name")) {
                lease.insert("network".to_owned(), name.clone());
            }
            leases.push(lease);
        }
    }
    let columns = [
        ("NETWORK", "/network"),
        ("VMID", "/vmid"),
        ("NAME", "/name"),
        ("ADDRESS", "/address"),
        ("MAC", "/mac"),
    ];
    session.format.list(&columns, &Value::from(leases))
}

async fn run(session: &Session, command: Commands) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    match command {
        // Handled before there was a connection.
        Commands::Login(_) | Commands::Logout | Commands::Clusters(_) => Ok(()),
        Commands::Password { password_stdin } => {
            connect::change_password(session, password_stdin).await
        }
        Commands::Status => show_status(session).await,
        Commands::Maintenance { node, mode } => {
            client.set_maintenance(&node, mode == Switch::On).await?;
            say(&match mode {
                Switch::On => format!("{node} is being emptied. See `whiterctl status`."),
                Switch::Off => format!("{node} is used again."),
            })
        }
        Commands::Workloads(command) => workloads::run(session, command).await,
        Commands::Apps(command) => apps::run(session, command).await,
        Commands::Snapshots(command) => snapshots::run(session, command).await,
        Commands::History(args) => history::run(session, args).await,
        Commands::Storage { node } => storage::run(session, node.as_deref()).await,
        Commands::Disks { node, command } => {
            storage::disks(session, node.as_deref(), command).await
        }
        Commands::Folders { node, command } => {
            netstore::folders(session, node.as_deref(), command).await
        }
        Commands::Iscsi { node, command } => {
            netstore::iscsi(session, node.as_deref(), command).await
        }
        Commands::Web(command) => storage::web(session, command).await,
        Commands::Networks { addresses } => networks(session, addresses).await,
        Commands::Backup(command) => backup::run(session, command).await,
        Commands::Pc(command) => computer::run(session, command).await,
        Commands::Plan(args) => describe::plan(session, &args).await,
        Commands::Apply(args) => describe::apply(session, &args).await,
        Commands::Export { vmids } => describe::export(session, &vmids).await,
        Commands::Tasks { node } => {
            let request = ApiRequest::get(&["tasks"]).on(node.as_deref());
            let columns = [
                ("ID", "/id"),
                ("HOST", "/node"),
                ("ACTION", "/action"),
                ("TARGET", "/target"),
                ("STATE", "/state"),
                ("CREATED (UTC)", "/created_utc"),
                ("ERROR", "/error"),
            ];
            format.list(&columns, &client.call(&request).await?)
        }
        Commands::Approvals(command) => approvals(session, command).await,
        Commands::Users(command) => manage::users(session, command).await,
        Commands::Shares(command) => manage::shares(session, command).await,
        Commands::Checkup { node } => care::checkup(session, node.as_deref()).await,
        Commands::SupportBundle { out, node } => {
            care::support_bundle(session, &out, node.as_deref()).await
        }
        Commands::Pools { node, command } => care::pools(session, node.as_deref(), command).await,
        Commands::Bin(command) => care::bin(session, command).await,
        Commands::Devices { node } => care::devices(session, node.as_deref()).await,
        Commands::Uplink { node, command } => care::uplink(session, node.as_deref(), command).await,
        Commands::Syslog(command) => care::syslog(session, command).await,
        Commands::Directory(command) => care::directory(session, command).await,
        Commands::UpdateAll(command) => care::update_all(session, command).await,
        Commands::Recovery(command) => care::recovery(session, command).await,
        Commands::Ups(command) => manage::ups(session, command).await,
        Commands::Mail(command) => manage::mail(session, command).await,
        Commands::Update(args) => manage::update(session, args).await,
        Commands::Tokens(command) => tokens(session, command).await,
        Commands::Benchmark(command) => {
            let (kind, name, value, node) = match &command {
                BenchmarkCommand::Disk { pool, node } => ("disk", "pool", pool, node),
                BenchmarkCommand::Network { to, node } => ("network", "to", to, node),
            };
            let request = ApiRequest::new(Method::POST, &["host", "benchmarks", kind])
                .on(node.as_deref())
                .body(Value::from_iter([(name, value.as_str())]));
            format.show(&session.run(&request).await?)
        }
        Commands::ConfigBackup {
            out,
            node,
            passphrase_file,
        } => {
            let passphrase = match passphrase_file {
                Some(path) => Zeroizing::new(
                    std::fs::read_to_string(&path)
                        .with_context(|| format!("failed to read {}", path.display()))?,
                ),
                None => {
                    let first = rpassword::prompt_password("Passphrase for the archive: ")?;
                    let first = Zeroizing::new(first);
                    let again = Zeroizing::new(rpassword::prompt_password("Again: ")?);
                    if *first != *again {
                        bail!("the passphrases are different");
                    }
                    first
                }
            };
            let body =
                Value::from_iter([("passphrase", passphrase.trim_end_matches(['\r', '\n']))]);
            let request = ApiRequest::new(Method::POST, &["host", "config-backup"])
                .on(node.as_deref())
                .body(body);
            let bytes = backup::download(session, &request, &out).await?;
            let sentence = format!("Wrote {} to {}.", output::size(bytes), out.display());
            format.done(&sentence, &Value::from_iter([("bytes", bytes)]))
        }
        Commands::Notices { after, follow } => notices(client, format, after, follow).await,
        Commands::Audit { limit } => {
            let request = ApiRequest::get(&["audit"]).query("limit", limit.to_string());
            let answer = client.call(&request).await?;
            let columns = [
                ("TIME (UTC)", "/timestamp_utc"),
                ("ACTOR", "/actor"),
                ("MODEL", "/via_mcp"),
                ("ACTION", "/action"),
                ("TARGET", "/target"),
                ("OUTCOME", "/outcome"),
            ];
            match answer.get("records") {
                Some(records) if format == Format::Text => {
                    format.list(&columns, records)?;
                    let is_valid = answer.pointer("/verification/valid");
                    if is_valid != Some(&Value::Bool(true)) {
                        bail!("the signatures of the audit log are not valid");
                    }
                    Ok(())
                }
                _ => format.show(&answer),
            }
        }
        Commands::Api {
            method,
            path,
            data,
            query,
        } => {
            let method = match method {
                Verb::Get => Method::GET,
                Verb::Post => Method::POST,
                Verb::Put => Method::PUT,
                Verb::Patch => Method::PATCH,
                Verb::Delete => Method::DELETE,
            };
            let path = path.trim_start_matches("/api/v1");
            let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
            let mut request = ApiRequest::new(method, &parts);
            request.query = query;
            request.body = data.as_deref().map(read_data).transpose()?;
            format.show(&client.call(&request).await?)
        }
    }
}

fn read_data(data: &str) -> Result<Value> {
    let content = match data.strip_prefix('@') {
        Some(path) => {
            std::fs::read_to_string(path).with_context(|| format!("failed to read {path}"))?
        }
        None => data.to_owned(),
    };
    serde_json::from_str(&content).context("the body is not JSON")
}

async fn show_status(session: &Session) -> Result<()> {
    let client = &session.client;
    if session.format == Format::Json {
        let answer = client.call(&ApiRequest::get(&["cluster"])).await?;
        return session.format.show(&answer);
    }
    match client.cluster().await {
        Ok(cluster) => output::write(&output::printable(&status::describe(&cluster))),
        // Only administrators see the hosts.
        Err(ClientError::Rejected { status: 403, .. }) => say(&format!(
            "Workloads: {}",
            client.list_workloads().await?.len()
        )),
        Err(err) => Err(err.into()),
    }
}

async fn approvals(session: &Session, command: ApprovalsCommand) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    let (id, decision) = match command {
        ApprovalsCommand::List => {
            let answer = client.call(&ApiRequest::get(&["jit", "requests"])).await?;
            let columns = [
                ("ID", "/id"),
                ("STATUS", "/status"),
                ("BY", "/requested_by"),
                ("ACTION", "/action"),
                ("TARGET", "/target"),
                ("PROJECT", "/project_id"),
                ("UNTIL (UTC)", "/expires_utc"),
            ];
            return format.list(&columns, &answer);
        }
        ApprovalsCommand::Approve { id } => (id, "approve"),
        ApprovalsCommand::Deny { id } => (id, "deny"),
    };
    let known: Vec<JitApproval> = client.get(&["jit", "requests"]).await?;
    let is_open = |ticket: &&JitApproval| ticket.status == JitApprovalStatus::Pending;
    let mut known = known.iter().filter(is_open);
    // The beginning of an id is enough if there is no other.
    let mut meant = known
        .by_ref()
        .filter(|ticket| ticket.id.to_string().starts_with(&id));
    let ticket = meant.next().context("there is no such open request")?;
    if meant.next().is_some() {
        bail!("several requests begin with '{id}'");
    }
    let path = ["jit", "requests", &ticket.id.to_string(), decision];
    let answer = client.call(&ApiRequest::new(Method::POST, &path)).await?;
    let verdict = if decision == "deny" {
        "denied"
    } else {
        "approved"
    };
    let sentence = format!(
        "{} on {} by {} is {verdict}.",
        ticket.action, ticket.target, ticket.requested_by
    );
    format.done(&sentence, &answer)
}

async fn notices(client: &WhiteRClient, format: Format, after: u64, follow: bool) -> Result<()> {
    let mut last = after;
    let mut wait = Duration::ZERO;
    loop {
        let news = client.notices(last, wait).await?;
        if news.notices.is_empty() && !follow {
            return format.list(&[], &Value::Array(Vec::new()));
        }
        for notice in &news.notices {
            match format {
                Format::Text => {
                    let severity = match notice.severity {
                        Severity::Good => "ok",
                        Severity::Warning => "warning",
                        Severity::Critical => "critical",
                    };
                    let (id, time) = (notice.id, &notice.time_utc);
                    say(&format!("{id}  {time}  {severity:<8}  {}", notice.what))?;
                }
                // One per line, for programs that read them as they come.
                Format::Json => write(&format!("{}\n", serde_json::to_string(notice)?))?,
            }
        }
        if !follow {
            return Ok(());
        }
        last = news.last;
        wait = Duration::from_secs(60);
    }
}

async fn tokens(session: &Session, command: TokensCommand) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    match command {
        TokensCommand::List => {
            let answer = client.call(&ApiRequest::get(&["auth", "tokens"])).await?;
            let columns = [
                ("ID", "/id"),
                ("NAME", "/name"),
                ("ACCOUNT", "/username"),
                ("SCOPE", "/scope"),
                ("PROJECTS", "/projects"),
                ("MODEL", "/mcp"),
                ("EXPIRES (UTC)", "/expires_utc"),
            ];
            format.list(&columns, &answer)
        }
        TokensCommand::Create {
            name,
            scope,
            projects,
            mcp,
            days,
        } => {
            let scope = scope.to_possible_value().context("unknown scope")?;
            let body = Map::from_iter([
                ("name".to_owned(), Value::from(name)),
                ("scope".to_owned(), Value::from(scope.get_name())),
                ("projects".to_owned(), Value::from(projects)),
                ("mcp".to_owned(), Value::from(mcp)),
                ("days".to_owned(), Value::from(days)),
            ]);
            let request =
                ApiRequest::new(Method::POST, &["auth", "tokens"]).body(Value::Object(body));
            let answer = client.call(&request).await?;
            let token = answer.get("token").and_then(Value::as_str);
            note("This is shown only once:");
            format.done(token.unwrap_or_default(), &answer)
        }
        TokensCommand::Delete { id, yes } => {
            confirm(&format!("Delete the token {id}?"), yes)?;
            let request = ApiRequest::new(Method::DELETE, &["auth", "tokens", &id]);
            let answer = client.call(&request).await?;
            format.done("The token does not work any more.", &answer)
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn arguments_are_understood() {
        Cli::command().debug_assert();
        let cli = Cli::try_parse_from(["whiterctl", "maintenance", "node-1", "on"]);
        let command = cli.map(|cli| cli.command);
        assert!(matches!(
            command,
            Ok(Commands::Maintenance {
                mode: Switch::On,
                ..
            })
        ));
        for wrong in [
            &["whiterctl", "maintenance", "node-1"][..],
            &["whiterctl", "backup", "restore", "vault", "100"],
            &[
                "whiterctl",
                "backup",
                "restore",
                "v",
                "1",
                "--vmid",
                "2",
                "--pool",
                "a",
            ],
            &["whiterctl", "api", "FETCH", "x"],
            &["whiterctl", "tokens", "create", "x"],
            &["whiterctl", "users", "add", "x", "--role", "admin"],
            &["whiterctl", "ups", "set", "--ups-name", "x"],
            &["whiterctl", "update", "--yes"],
            &["whiterctl", "login", "x"],
            &["whiterctl", "workloads", "start"],
            &["whiterctl", "workloads", "stop", "100", "--tag", "home"],
            &["whiterctl", "history", "100", "--pool", "tank"],
            &["whiterctl", "pc", "backup"],
            &["whiterctl", "pc", "restore", "desk"],
            &["whiterctl", "pools", "monthly", "tank", "sometimes"],
            &["whiterctl", "workloads", "attach", "100"],
            &[
                "whiterctl",
                "workloads",
                "attach",
                "100",
                "--vgpu",
                "nvidia-35",
            ],
            &[
                "whiterctl",
                "workloads",
                "cpu",
                "100",
                "--clear",
                "--limit",
                "50",
            ],
            &["whiterctl", "uplink", "set", "--mode", "lacp"],
            &[
                "whiterctl",
                "directory",
                "set",
                "ldaps://dc",
                "--base-dn",
                "dc=x",
                "--project",
                "web",
            ],
            &["whiterctl", "recovery", "add", "site"],
        ] {
            assert!(Cli::try_parse_from(wrong).is_err(), "{wrong:?}");
        }
        let restore = [
            "whiterctl",
            "backup",
            "restore",
            "vault",
            "shop",
            "--vmid",
            "300",
            "--instant",
            "--pool",
            "tank=local",
            "--cluster",
            "home",
            "-o",
            "json",
        ];
        assert!(Cli::try_parse_from(restore).is_ok());
        for right in [
            &["whiterctl", "vm", "start", "100", "101"][..],
            &["whiterctl", "vm", "stop", "--tag", "home", "--force"],
            &["whiterctl", "vm", "label", "100", "--add", "home"],
            &[
                "whiterctl",
                "pc",
                "backup",
                "Documents",
                "--exclude",
                "*.tmp",
            ],
            &[
                "whiterctl",
                "pc",
                "restore",
                "desk",
                "--to",
                "back",
                "--under",
                "Documents",
            ],
            &["whiterctl", "checkup", "--node", "host-2"],
            &["whiterctl", "pools"],
            &[
                "whiterctl",
                "pools",
                "mirror",
                "rpool",
                "ata-disk-1",
                "--node",
                "host-2",
                "-y",
            ],
            &["whiterctl", "pools", "monthly", "tank", "on"],
            &["whiterctl", "bin", "restore", "100"],
            &["whiterctl", "backup", "protection"],
            &[
                "whiterctl",
                "workloads",
                "delete",
                "100",
                "--keep-days",
                "7",
            ],
            &[
                "whiterctl",
                "workloads",
                "policy",
                "100",
                "--autostart",
                "on",
                "--start-order",
                "2",
            ],
            &[
                "whiterctl",
                "workloads",
                "cpu",
                "100",
                "--limit",
                "150",
                "--cores",
                "0,1",
            ],
            &[
                "whiterctl",
                "workloads",
                "attach",
                "100",
                "--pci",
                "0000:01:00.0",
                "--vgpu",
                "nvidia-35",
            ],
            &[
                "whiterctl",
                "workloads",
                "attach",
                "100",
                "--usb",
                "046d:c52b",
            ],
            &[
                "whiterctl",
                "uplink",
                "set",
                "eno1",
                "eno2",
                "--mode",
                "lacp",
            ],
            &[
                "whiterctl",
                "syslog",
                "set",
                "logs.lan",
                "--protocol",
                "tcp",
            ],
            &[
                "whiterctl",
                "directory",
                "set",
                "ldaps://dc",
                "--base-dn",
                "dc=x",
                "--role",
                "operator",
                "--project",
                "web",
            ],
            &["whiterctl", "update-all", "start", "--no-empty"],
            &[
                "whiterctl",
                "recovery",
                "add",
                "site",
                "--copy",
                "db",
                "--copy",
                "web=60",
            ],
        ] {
            assert!(Cli::try_parse_from(right).is_ok(), "{right:?}");
        }
    }
}
