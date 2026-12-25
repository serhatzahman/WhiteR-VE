//! Backups: making, checking, restoring, and looking into them.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;
use whiter_client::{ApiRequest, BackupRef, Guarded, Method};

use crate::Session;
use crate::output::{confirm, size, table, write};

/// Which backup is meant.
#[derive(Args)]
pub struct Which {
    repository: String,
    /// Number, name, or id of the workload.
    workload: String,
    /// Beginning of the id of the backup. The newest one if this is left out.
    #[arg(long)]
    point: Option<String>,
}

#[derive(Args)]
pub struct RestoreArgs {
    #[command(flatten)]
    which: Which,
    /// Number of the restored workload.
    #[arg(long)]
    vmid: u32,
    /// Project, if not that of the original.
    #[arg(long)]
    project: Option<String>,
    /// Another storage pool than that of the original, as old=new.
    #[arg(long = "pool", value_parser = pair)]
    pools: Vec<(String, String)>,
    /// Another bridge than that of the original, as old=new.
    #[arg(long = "network", value_parser = pair)]
    networks: Vec<(String, String)>,
    /// Give it a new identity, so that the original can go on.
    #[arg(long)]
    as_copy: bool,
    /// Name of a copy.
    #[arg(long, requires = "as_copy")]
    name: Option<String>,
    #[arg(long)]
    start: bool,
    /// Start a VM at once and copy its disks while it runs.
    #[arg(long)]
    instant: bool,
    /// With --instant: only copy the disks after `whiterctl backup settle`.
    #[arg(long, requires = "instant")]
    no_settle: bool,
}

#[derive(Subcommand)]
pub enum BackupCommand {
    /// Show the repositories.
    Repositories,
    /// Show the backups in a repository.
    List { repository: String },
    /// Back a workload up now.
    Run {
        vmid: u32,
        repository: String,
        /// Start the backup in a closed environment afterwards to see whether it works.
        #[arg(long)]
        test: bool,
    },
    /// Make a workload out of a backup.
    Restore(RestoreArgs),
    /// Start a backup in a closed environment to see whether it works.
    Test {
        #[command(flatten)]
        which: Which,
        /// Seconds until the guest agent has to answer.
        #[arg(long, default_value_t = 180)]
        wait: u32,
    },
    /// Read a backup completely and compare all checksums.
    Check {
        #[command(flatten)]
        which: Which,
    },
    Delete {
        #[command(flatten)]
        which: Which,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Show the disks in a backup, or a directory on one of them.
    Files {
        #[command(flatten)]
        which: Which,
        #[arg(long)]
        disk: Option<String>,
        /// Such as part1 or lvm/vg0/root.
        #[arg(long, requires = "disk")]
        volume: Option<String>,
        #[arg(long, requires = "disk")]
        path: Option<String>,
    },
    /// Copy a single file out of a backup.
    Get {
        #[command(flatten)]
        which: Which,
        #[arg(long)]
        disk: String,
        #[arg(long)]
        volume: Option<String>,
        path: String,
        /// Where to write it.
        #[arg(long)]
        out: PathBuf,
    },
    /// Show VMs that run from their backup.
    Recoveries,
    /// Copy the disks of a VM that runs from its backup.
    Settle { vmid: u32 },
    /// Copy everything that is missing to another repository.
    Copy { repository: String, to: String },
    /// Connect the disk of a repository that is usually unplugged.
    Connect { repository: String },
    /// Make sure that the disk of a repository can be unplugged.
    Eject { repository: String },
    /// Forget a repository and its key. The backups in it stay, but need the recovery key.
    Forget {
        repository: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Show the plans.
    Plans,
    /// Run a plan now.
    RunPlan { plan: String },
    /// Show when a plan runs next and what became of the last run.
    PlanStatus { plan: String },
}

fn pair(text: &str) -> Result<(String, String), String> {
    let (old, new) = text.split_once('=').ok_or("expected old=new")?;
    Ok((old.to_owned(), new.to_owned()))
}

fn map(pairs: Vec<(String, String)>) -> Value {
    pairs.into_iter().collect()
}

impl Which {
    async fn find(&self, session: &Session) -> Result<BackupRef> {
        let point = self.point.as_deref();
        let client = &session.client;
        Ok(client
            .find_backup(&self.repository, &self.workload, point)
            .await?)
    }
}

fn repository(name: &str, method: Method, rest: &[&str]) -> ApiRequest {
    let start = ["backup", "repositories", name].into_iter();
    ApiRequest::new(
        method,
        &start.chain(rest.iter().copied()).collect::<Vec<_>>(),
    )
}

pub async fn run(session: &Session, command: BackupCommand) -> Result<()> {
    let format = session.format;
    match command {
        BackupCommand::Repositories => {
            let request = ApiRequest::get(&["backup", "repositories"]);
            let columns = [
                ("NAME", "/name"),
                ("HOST", "/node"),
                ("AVAILABLE", "/available"),
                ("KEEP LAST", "/retention/last"),
                ("PROTECT DAYS", "/protect_days"),
                ("IMMUTABLE", "/immutable"),
                ("FREE BYTES", "/free_bytes"),
                ("PATH", "/path"),
            ];
            format.list(&columns, &session.client.call(&request).await?)
        }
        BackupCommand::List { repository: name } => list(session, &name).await,
        BackupCommand::Run {
            vmid,
            repository,
            test,
        } => {
            let mut body = Map::from_iter([("repository".to_owned(), Value::from(repository))]);
            if test {
                body.insert("test".to_owned(), Value::Object(Map::new()));
            }
            let path = ["workloads", &vmid.to_string(), "backup"];
            let request = ApiRequest::new(Method::POST, &path).body(Value::Object(body));
            let answer = session.run(&request).await?;
            format.done(&format!("Workload {vmid} is backed up."), &answer)
        }
        BackupCommand::Restore(args) => restore(session, args).await,
        BackupCommand::Test { which, wait } => {
            let path = which.find(session).await?.path("test");
            let body = Value::from_iter([("wait_secs", wait)]);
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.run(&request).await?;
            let part = |name| answer.get(name).and_then(Value::as_str).unwrap_or("-");
            let (outcome, detail) = (part("outcome"), part("detail"));
            format.done(&format!("Result: {outcome}. {detail}"), &answer)?;
            if outcome == "failed" {
                bail!("the backup has failed its test");
            }
            Ok(())
        }
        BackupCommand::Check { which } => {
            let path = which.find(session).await?.path("check");
            let answer = session.run(&ApiRequest::new(Method::POST, &path)).await?;
            format.done("The backup is complete and undamaged.", &answer)
        }
        BackupCommand::Delete { which, yes } => {
            let found = which.find(session).await?;
            let what = format!("backup {} of '{}'", found.point, which.workload);
            confirm(&format!("Delete {what}?"), yes)?;
            let guarded = Guarded::delete_backup(&found.repository, found.workload, found.point);
            let answer = session.run_guarded(&guarded).await?;
            format.done(&format!("Deleted {what}."), &answer)
        }
        BackupCommand::Files {
            which,
            disk,
            volume,
            path,
        } => files(session, &which, [disk, volume, path]).await,
        BackupCommand::Get {
            which,
            disk,
            volume,
            path,
            out,
        } => {
            let found = which.find(session).await?.path("file");
            let mut request = ApiRequest::get(&found)
                .query("disk", disk)
                .query("path", path);
            if let Some(volume) = volume {
                request = request.query("volume", volume);
            }
            let bytes = download(session, &request, &out).await?;
            let answer = Value::from_iter([("bytes", bytes)]);
            let sentence = format!("Wrote {} to {}.", size(bytes), out.display());
            format.done(&sentence, &answer)
        }
        BackupCommand::Recoveries => {
            let request = ApiRequest::get(&["backup", "recoveries"]);
            let columns = [
                ("VMID", "/vmid"),
                ("NAME", "/name"),
                ("REPOSITORY", "/repository"),
                ("PURPOSE", "/purpose"),
                ("SETTLES", "/settles_on_its_own"),
                ("LAST ERROR", "/last_error"),
            ];
            format.list(&columns, &session.client.call(&request).await?)
        }
        BackupCommand::Settle { vmid } => {
            let path = ["workloads", &vmid.to_string(), "settle"];
            let answer = session.run(&ApiRequest::new(Method::POST, &path)).await?;
            format.done(
                &format!("Workload {vmid} does not need its backup any more."),
                &answer,
            )
        }
        BackupCommand::Copy {
            repository: from,
            to,
        } => {
            let body = Value::from_iter([("to", to.as_str())]);
            let request = repository(&from, Method::POST, &["copy"]).body(body);
            let answer = session.run(&request).await?;
            format.done(&format!("Everything in {from} is also in {to}."), &answer)
        }
        BackupCommand::Connect { repository: name } => {
            let request = repository(&name, Method::POST, &["connect"]);
            let answer = session.client.call(&request).await?;
            format.done(&format!("{name} is connected."), &answer)
        }
        BackupCommand::Eject { repository: name } => {
            let request = repository(&name, Method::POST, &["eject"]);
            let answer = session.client.call(&request).await?;
            format.done(&format!("The disk of {name} can be unplugged."), &answer)
        }
        BackupCommand::Forget {
            repository: name,
            yes,
        } => {
            let question = format!("Forget {name}? Only its recovery key can open it afterwards.");
            confirm(&question, yes)?;
            let answer = session
                .run_guarded(&Guarded::forget_repository(&name))
                .await?;
            format.done(&format!("{name} is forgotten."), &answer)
        }
        BackupCommand::Plans => {
            let request = ApiRequest::get(&["backup", "plans"]);
            let columns = [
                ("NAME", "/name"),
                ("ENABLED", "/enabled"),
                ("REPOSITORY", "/repository"),
                ("CALENDAR", "/calendar"),
                ("TIMEZONE", "/timezone"),
                ("COPY TO", "/copy_to"),
            ];
            format.list(&columns, &session.client.call(&request).await?)
        }
        BackupCommand::RunPlan { plan } => {
            let request = ApiRequest::new(Method::POST, &["backup", "plans", &plan, "run"]);
            let answer = session.run(&request).await?;
            format.done(&format!("{plan} runs, see its status."), &answer)
        }
        BackupCommand::PlanStatus { plan } => {
            let request = ApiRequest::get(&["backup", "plans", &plan, "status"]);
            format.show(&session.client.call(&request).await?)
        }
    }
}

async fn list(session: &Session, name: &str) -> Result<()> {
    if session.format == crate::output::Format::Json {
        let answer = session
            .client
            .call(&repository(name, Method::GET, &["backups"]))
            .await?;
        return session.format.show(&answer);
    }
    let mut rows = Vec::new();
    for stored in session.client.list_backups(name).await? {
        for point in stored.points.iter().rev() {
            // The first part is enough to name it.
            let id = point.id.to_string();
            rows.push(Value::from_iter([
                ("vmid", Value::from(stored.vmid)),
                ("name", Value::from(stored.name.as_str())),
                ("point", Value::from(id.split('-').next().unwrap_or(&id))),
                ("taken", Value::from(point.taken_utc.as_str())),
                ("size", Value::from(size(point.disk_bytes))),
                (
                    "protected",
                    Value::from(point.protected_until_utc.as_deref()),
                ),
            ]));
        }
    }
    let columns = [
        ("VMID", "/vmid"),
        ("NAME", "/name"),
        ("POINT", "/point"),
        ("TAKEN (UTC)", "/taken"),
        ("DISKS", "/size"),
        ("PROTECTED UNTIL", "/protected"),
    ];
    write(&table(&columns, &rows))
}

async fn restore(session: &Session, args: RestoreArgs) -> Result<()> {
    let path = args.which.find(session).await?.path("restore");
    let mut body = Map::new();
    let mut set = |name: &str, value: Value| body.insert(name.to_owned(), value);
    set("vmid", Value::from(args.vmid));
    set("pools", map(args.pools));
    set("networks", map(args.networks));
    set("as_copy", Value::from(args.as_copy));
    set("start", Value::from(args.start));
    set("instant", Value::from(args.instant));
    set("settle", Value::from(!args.no_settle));
    set("project_id", Value::from(args.project));
    set("name", Value::from(args.name));
    let request = ApiRequest::new(Method::POST, &path).body(Value::Object(body));
    let answer = session.run(&request).await?;
    let sentence = match args.instant {
        true => format!("Workload {} runs from its backup.", args.vmid),
        false => format!("Workload {} is restored.", args.vmid),
    };
    session.format.done(&sentence, &answer)
}

async fn files(session: &Session, which: &Which, query: [Option<String>; 3]) -> Result<()> {
    let format = session.format;
    let found = which.find(session).await?.path("files");
    let mut request = ApiRequest::get(&found);
    for (name, value) in ["disk", "volume", "path"].into_iter().zip(query) {
        if let Some(value) = value {
            request = request.query(name, value);
        }
    }
    let answer = session.client.call(&request).await?;
    if let (Some(files), true) = (answer.get("files"), format == crate::output::Format::Text) {
        let columns = [
            ("KIND", "/kind"),
            ("BYTES", "/bytes"),
            ("MODIFIED (UTC)", "/modified_utc"),
            ("NAME", "/name"),
            ("LINK", "/link"),
        ];
        return format.list(&columns, files);
    }
    let Some(Value::Array(disks)) = answer.get("disks") else {
        return format.show(&answer);
    };
    let of_disk = |disk: &Value| {
        let id = disk.get("disk").cloned().unwrap_or_default();
        let volumes = disk.get("volumes").and_then(Value::as_array);
        let rows = volumes.into_iter().flatten().map(move |volume| {
            Value::from_iter([("disk", id.clone()), ("volume", volume.clone())])
        });
        rows.collect::<Vec<_>>()
    };
    let columns = [
        ("DISK", "/disk"),
        ("VOLUME", "/volume/id"),
        ("FILE SYSTEM", "/volume/file_system"),
        ("BYTES", "/volume/bytes"),
        ("READABLE", "/volume/readable"),
    ];
    format.list(&columns, &disks.iter().flat_map(of_disk).collect())
}

/// Writes an answer to a new file. An existing one is never replaced.
pub async fn download(session: &Session, request: &ApiRequest, out: &Path) -> Result<u64> {
    let mut response = session.client.download(request).await?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .await
        .with_context(|| format!("failed to create {}", out.display()))?;
    let copy = async {
        let mut bytes = 0;
        while let Some(part) = response.chunk().await? {
            file.write_all(&part).await?;
            bytes += part.len() as u64;
        }
        file.sync_all().await?;
        anyhow::Ok(bytes)
    };
    let result = copy.await;
    if result.is_err() {
        // Half a file could be mistaken for a whole one.
        let _ = tokio::fs::remove_file(out).await;
    }
    result
}
