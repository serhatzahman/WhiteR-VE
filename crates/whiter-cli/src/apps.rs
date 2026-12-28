//! Applications that become stacks with a few answers.

use std::io::IsTerminal;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Map, Value};
use whiter_client::{ApiRequest, AppOffer, AppSettingKind, InstalledApp, Method};

use crate::Session;
use crate::connect::read_password;
use crate::output::{Format, confirm, note, say};

#[derive(Subcommand)]
pub enum AppsCommand {
    /// Show what can be installed.
    List,
    /// Show the settings of an application.
    Show { app: String },
    /// Show what is installed, and where to open it.
    Installed,
    /// Install an application. Passwords are asked for.
    Install(InstallArgs),
    /// Show for which applications and other stacks there are newer images.
    Updates,
    /// Ask now whether there are newer images for a stack, instead of once a day.
    Check { vmid: u32 },
    /// Get the newest version of an installed application, or of any other stack. If it does not
    /// run afterwards, it goes back to a snapshot from before the update.
    Update {
        vmid: u32,
        /// Do without the snapshot, which also means that nothing is taken back.
        #[arg(long)]
        no_snapshot: bool,
    },
}

#[derive(Args)]
pub struct InstallArgs {
    app: String,
    #[arg(long)]
    project: String,
    /// Storage pool for its data.
    #[arg(long)]
    pool: String,
    /// The next free number if it is left out.
    #[arg(long)]
    vmid: Option<u32>,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    node: Option<String>,
    #[arg(long)]
    vcpus: Option<u16>,
    #[arg(long)]
    memory_mib: Option<u64>,
    /// Size of the disk, which cannot be changed later.
    #[arg(long)]
    disk_gib: Option<u32>,
    #[arg(long)]
    encrypted: bool,
    /// Another setting than the usual one, such as PORT=9000. Can be given several times.
    #[arg(long = "set", value_parser = setting)]
    settings: Vec<(String, String)>,
    /// Read the passwords from the standard input, one per line in the order of `apps show`.
    #[arg(long)]
    passwords_stdin: bool,
    /// Accept the licence that the application asks for.
    #[arg(long)]
    accept: bool,
}

fn setting(text: &str) -> Result<(String, String), String> {
    let (name, value) = text.split_once('=').ok_or("expected NAME=VALUE")?;
    Ok((name.to_owned(), value.to_owned()))
}

async fn offer(session: &Session, id: &str) -> Result<AppOffer> {
    let offers: Vec<AppOffer> = session.client.get(&["apps"]).await?;
    let found = offers.into_iter().find(|offer| offer.id == id);
    found.with_context(|| format!("there is no application {id}, see `whiterctl apps list`"))
}

async fn addresses(session: &Session, vmid: u64) -> Result<Vec<String>> {
    let installed: Vec<InstalledApp> = session.client.get(&["apps", "installed"]).await?;
    let found = installed.iter().find(|app| u64::from(app.vmid) == vmid);
    let links = found.into_iter().flat_map(|app| {
        let links = app.links.iter();
        links.map(|link| {
            let address = app.address(link, session.client.endpoint());
            match &link.name {
                Some(name) => format!("{} ({})", address, name.en),
                None => address,
            }
        })
    });
    Ok(links.collect())
}

async fn install(session: &Session, args: InstallArgs) -> Result<()> {
    let offer = offer(session, &args.app).await?;
    let mut values = Map::new();
    for (name, value) in args.settings {
        values.insert(name, Value::from(value));
    }
    for setting in &offer.settings {
        if values.contains_key(&setting.name) {
            continue;
        }
        let label = setting.label.as_ref().map_or("", |label| &label.en);
        match setting.kind {
            AppSettingKind::Password => {
                let password = read_password(&format!("{label}: "), args.passwords_stdin)?;
                values.insert(setting.name.clone(), Value::from(password.as_str()));
            }
            AppSettingKind::Agreement => {
                let url = setting.url.as_deref().unwrap_or_default();
                let question = format!("{label} ({url})?");
                if !args.accept && !std::io::stdin().is_terminal() {
                    bail!("{question} Add --accept if you do.");
                }
                confirm(&question, args.accept)?;
                values.insert(setting.name.clone(), Value::from("true"));
            }
            _ => {}
        }
    }
    let body = Value::from_iter([
        ("project_id", Value::from(args.project)),
        ("pool", Value::from(args.pool)),
        ("vmid", Value::from(args.vmid)),
        ("name", Value::from(args.name)),
        ("node", Value::from(args.node)),
        ("vcpus", Value::from(args.vcpus)),
        ("memory_mib", Value::from(args.memory_mib)),
        ("disk_gib", Value::from(args.disk_gib)),
        ("encrypted", Value::from(args.encrypted)),
        ("values", Value::Object(values)),
    ]);
    note(&format!(
        "{} is being downloaded. This can take several minutes.",
        offer.name
    ));
    let request = ApiRequest::new(Method::POST, &["apps", &offer.id, "install"]).body(body);
    let created = session.run(&request).await?;
    let Some(vmid) = created.get("vmid").and_then(Value::as_u64) else {
        bail!("the server did not say which number the application has");
    };
    let sentence = format!("{} runs as workload {vmid}.", offer.name);
    session.format.done(&sentence, &created)?;
    for address in addresses(session, vmid).await? {
        note(&address);
    }
    if let Some(after) = &offer.after {
        note(&after.en);
    }
    Ok(())
}

fn newer_images(updates: &Value) -> Vec<String> {
    let images = updates.get("images").and_then(Value::as_array);
    let images = images.into_iter().flatten();
    let images = images.filter_map(|update| update.get("image")?.as_str());
    images.map(str::to_owned).collect()
}

pub async fn run(session: &Session, command: AppsCommand) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    match command {
        AppsCommand::List => {
            let columns = [
                ("ID", "/id"),
                ("NAME", "/name"),
                ("CATEGORY", "/category"),
                ("MEMORY MIB", "/memory_mib"),
                ("DISK GIB", "/disk_gib"),
                ("ABOUT", "/about/en"),
            ];
            format.list(&columns, &client.call(&ApiRequest::get(&["apps"])).await?)
        }
        AppsCommand::Show { app } => {
            let offer = offer(session, &app).await?;
            say(&format!("{}: {}", offer.name, offer.about.en))?;
            say(&offer.website)?;
            for setting in offer.settings {
                let Some(label) = setting.label else {
                    continue;
                };
                let usual = match (setting.kind, setting.default) {
                    (AppSettingKind::Password, _) => "asked for".to_owned(),
                    (AppSettingKind::Agreement, _) => "has to be accepted".to_owned(),
                    (_, Some(default)) => default,
                    (_, None) => "needed".to_owned(),
                };
                let options = setting.options.join(", ");
                let options = if options.is_empty() {
                    options
                } else {
                    format!(" (one of {options})")
                };
                say(&format!("{}={usual}  {}{options}", setting.name, label.en))?;
            }
            Ok(())
        }
        AppsCommand::Installed => {
            let answer = client
                .call(&ApiRequest::get(&["apps", "installed"]))
                .await?;
            let mut rows = answer.clone();
            let installed: Vec<InstalledApp> = serde_json::from_value(answer)?;
            for (row, app) in rows.as_array_mut().into_iter().flatten().zip(&installed) {
                let links = app.links.iter();
                let links: Vec<String> = links
                    .map(|link| app.address(link, client.endpoint()))
                    .collect();
                if let Some(row) = row.as_object_mut() {
                    row.insert("addresses".to_owned(), Value::from(links.join(" ")));
                }
            }
            let columns = [
                ("VMID", "/vmid"),
                ("APPLICATION", "/app"),
                ("PROJECT", "/project_id"),
                ("ADDRESS", "/addresses"),
            ];
            format.list(&columns, &rows)
        }
        AppsCommand::Install(args) => install(session, args).await,
        AppsCommand::Updates => {
            let columns = [
                ("VMID", "/vmid"),
                ("NAME", "/name"),
                ("NEWER IMAGES", "/newer"),
                ("CHECKED (UTC)", "/checked_utc"),
                ("PROBLEM", "/problem"),
            ];
            let mut rows = client.call(&ApiRequest::get(&["apps", "updates"])).await?;
            if format == Format::Text {
                for row in rows.as_array_mut().into_iter().flatten() {
                    let newer = newer_images(row);
                    if let Some(row) = row.as_object_mut() {
                        row.insert("newer".to_owned(), Value::from(newer));
                    }
                }
            }
            format.list(&columns, &rows)
        }
        AppsCommand::Check { vmid } => {
            let path = ["workloads", &vmid.to_string(), "update", "check"];
            let answer = client.call(&ApiRequest::new(Method::POST, &path)).await?;
            if let Some(problem) = answer.get("problem").and_then(Value::as_str) {
                bail!("{problem}");
            }
            let newer = newer_images(&answer);
            let sentence = if newer.is_empty() {
                format!("Workload {vmid} is up to date.")
            } else {
                format!("There are newer images: {}", newer.join(", "))
            };
            format.done(&sentence, &answer)
        }
        AppsCommand::Update { vmid, no_snapshot } => {
            let path = ["workloads", &vmid.to_string(), "update"];
            let body = Value::from_iter([("safe", !no_snapshot)]);
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.run(&request).await?;
            if let Some(name) = answer.get("kept_snapshot").and_then(Value::as_str) {
                note(&format!(
                    "The snapshot {name} could not be deleted while the stack runs."
                ));
            }
            format.done(&format!("Workload {vmid} is up to date."), &answer)
        }
    }
}
