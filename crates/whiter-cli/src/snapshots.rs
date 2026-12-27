//! Earlier states of the disks of workloads.

use anyhow::Result;
use clap::Subcommand;
use serde_json::Value;
use whiter_client::{ApiRequest, Guarded, Method};

use crate::Session;
use crate::output::{Format, confirm, note};

#[derive(Subcommand)]
pub enum SnapshotsCommand {
    /// Show the snapshots of a workload.
    List { vmid: u32 },
    /// Remember the disks as they are now. This is no backup: they stay on the same storage.
    Take {
        vmid: u32,
        /// Lowercase letters, digits, and hyphens. The current time if it is left out.
        name: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Take the disks of a stopped workload back. Everything written since then is lost.
    Restore {
        vmid: u32,
        name: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    Delete {
        vmid: u32,
        name: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
}

pub async fn run(session: &Session, command: SnapshotsCommand) -> Result<()> {
    let (client, format) = (&session.client, session.format);
    match command {
        SnapshotsCommand::List { vmid } => {
            let path = ["workloads", &vmid.to_string(), "snapshots"];
            let answer = client.call(&ApiRequest::get(&path)).await?;
            let columns = [
                ("NAME", "/name"),
                ("CREATED (UTC)", "/created_at"),
                ("BY", "/created_by"),
                ("STATE", "/state"),
                ("CONTENT", "/content"),
                ("DESCRIPTION", "/description"),
            ];
            match answer.get("snapshots") {
                Some(snapshots) if format == Format::Text => {
                    if let Some(name) = answer.get("restoring").and_then(Value::as_str) {
                        note(&format!(
                            "Going back to {name} was interrupted. Do it again before you start \
                             the workload."
                        ));
                    }
                    format.list(&columns, snapshots)
                }
                _ => format.show(&answer),
            }
        }
        SnapshotsCommand::Take {
            vmid,
            name,
            description,
        } => {
            let path = ["workloads", &vmid.to_string(), "snapshots"];
            let body = Value::from_iter([
                ("name", Value::from(name)),
                ("description", Value::from(description)),
            ]);
            let request = ApiRequest::new(Method::POST, &path).body(body);
            let answer = session.run(&request).await?;
            let name = answer.get("name").and_then(Value::as_str);
            let name = name.unwrap_or_default();
            format.done(&format!("Snapshot {name} of {vmid} is ready."), &answer)
        }
        SnapshotsCommand::Restore { vmid, name, yes } => {
            let workload = client.workload(vmid).await?;
            confirm(
                &format!(
                    "Take workload {vmid} ({}) back to {name}? Everything written since then is \
                     lost.",
                    workload.name
                ),
                yes,
            )?;
            let guarded = Guarded::restore_snapshot(&workload, &name);
            let answer = session.run_guarded(&guarded).await?;
            format.done(&format!("Workload {vmid} is back at {name}."), &answer)
        }
        SnapshotsCommand::Delete { vmid, name, yes } => {
            let workload = client.workload(vmid).await?;
            confirm(
                &format!("Delete snapshot {name} of {vmid} ({})?", workload.name),
                yes,
            )?;
            let guarded = Guarded::delete_snapshot(&workload, &name);
            let answer = session.run_guarded(&guarded).await?;
            format.done(&format!("Snapshot {name} of {vmid} is deleted."), &answer)
        }
    }
}
