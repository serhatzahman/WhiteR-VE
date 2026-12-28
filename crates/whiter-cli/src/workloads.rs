//! Virtual machines, containers, and stacks.

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use serde_json::Value;
use whiter_client::{ApiRequest, Guarded, Method};

use crate::Session;
use crate::output::{confirm, printable, write};

#[derive(Subcommand)]
pub enum WorkloadsCommand {
    /// Show all workloads.
    List,
    /// Show everything about a workload.
    Show {
        vmid: u32,
    },
    Start {
        vmid: u32,
    },
    /// Shut a workload down.
    Stop {
        vmid: u32,
        /// Cut the power instead of asking the guest.
        #[arg(long)]
        force: bool,
    },
    /// Cut a workload off from every network. It keeps running for an investigation.
    Isolate {
        vmid: u32,
    },
    /// Lift the isolation. The workload is stopped then.
    Unisolate {
        vmid: u32,
    },
    /// Delete a workload with all its disks.
    Delete {
        vmid: u32,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Move a workload to another host.
    Migrate {
        vmid: u32,
        node: String,
        /// Shut it down for the move if it cannot move while it runs.
        #[arg(long)]
        allow_restart: bool,
    },
    /// Make a copy, of a stopped workload or of a snapshot.
    Clone(CloneArgs),
    /// Make a disk larger. That of a container or stack, for which it has to be stopped, needs no
    /// name. Disks never become smaller.
    Grow {
        vmid: u32,
        /// New size.
        #[arg(long, value_name = "GIB")]
        size: u32,
        #[arg(long)]
        disk: Option<String>,
    },
    /// Show what a container or a service of a stack has written.
    Logs {
        vmid: u32,
        #[arg(long)]
        service: Option<String>,
        #[arg(long, default_value_t = 200)]
        lines: u32,
    },
}

#[derive(Args)]
pub struct CloneArgs {
    vmid: u32,
    /// Number of the copy.
    new_vmid: u32,
    /// Name of the copy.
    name: String,
    /// Copy this snapshot instead of the present, also while the workload runs.
    #[arg(long)]
    snapshot: Option<String>,
    /// Project of the copy, if not the same.
    #[arg(long)]
    project: Option<String>,
    /// Storage pool of the copy, if not the same.
    #[arg(long)]
    pool: Option<String>,
    /// Encrypt the disks of the copy.
    #[arg(long)]
    encrypt: bool,
    /// Start the copy right away.
    #[arg(long)]
    start: bool,
}

fn on(vmid: u32, method: Method, rest: &[&str]) -> ApiRequest {
    let vmid = vmid.to_string();
    let path = ["workloads", &vmid].into_iter().chain(rest.iter().copied());
    ApiRequest::new(method, &path.collect::<Vec<_>>())
}

pub async fn run(session: &Session, command: WorkloadsCommand) -> Result<()> {
    let format = session.format;
    match command {
        WorkloadsCommand::List => {
            let answer = session
                .client
                .call(&ApiRequest::get(&["workloads"]))
                .await?;
            let columns = [
                ("VMID", "/vmid"),
                ("NAME", "/name"),
                ("KIND", "/kind"),
                ("STATUS", "/status"),
                ("HOST", "/node"),
                ("VCPUS", "/vcpus"),
                ("MEMORY", "/memory/value"),
                ("UNIT", "/memory/unit"),
                ("PROJECT", "/project_id"),
            ];
            format.list(&columns, &answer)
        }
        WorkloadsCommand::Show { vmid } => {
            format.show(&session.client.call(&on(vmid, Method::GET, &[])).await?)
        }
        WorkloadsCommand::Start { vmid } => {
            let answer = session.run(&on(vmid, Method::POST, &["start"])).await?;
            format.done(&format!("Workload {vmid} runs."), &answer)
        }
        WorkloadsCommand::Unisolate { vmid } => {
            let answer = session.run(&on(vmid, Method::POST, &["unisolate"])).await?;
            format.done(
                &format!("Workload {vmid} is not isolated any more."),
                &answer,
            )
        }
        WorkloadsCommand::Stop { vmid, force } => {
            let workload = session.client.workload(vmid).await?;
            let answer = session
                .run_guarded(&Guarded::stop(&workload, force))
                .await?;
            format.done(&format!("Workload {vmid} is stopped."), &answer)
        }
        WorkloadsCommand::Isolate { vmid } => {
            let workload = session.client.workload(vmid).await?;
            let answer = session.run_guarded(&Guarded::isolate(&workload)).await?;
            format.done(&format!("Workload {vmid} is isolated."), &answer)
        }
        WorkloadsCommand::Delete { vmid, yes } => {
            let workload = session.client.workload(vmid).await?;
            let name = &workload.name;
            confirm(
                &format!("Delete workload {vmid} ({name}) with all its data?"),
                yes,
            )?;
            let answer = session.run_guarded(&Guarded::delete(&workload)).await?;
            format.done(&format!("Workload {vmid} ({name}) is deleted."), &answer)
        }
        WorkloadsCommand::Migrate {
            vmid,
            node,
            allow_restart,
        } => {
            let body = Value::from_iter([
                ("to", Value::from(node.as_str())),
                ("allow_restart", Value::from(allow_restart)),
            ]);
            let request = on(vmid, Method::POST, &["migrate"]).body(body);
            let answer = session.run(&request).await?;
            format.done(&format!("Workload {vmid} is on {node}."), &answer)
        }
        WorkloadsCommand::Clone(args) => {
            let (vmid, copy) = (args.vmid, args.new_vmid);
            let body = [
                ("vmid", Value::from(copy)),
                ("name", Value::from(args.name)),
                ("snapshot", Value::from(args.snapshot)),
                ("project_id", Value::from(args.project)),
                ("pool", Value::from(args.pool)),
                ("encrypt_disks", Value::from(args.encrypt)),
                ("auto_start", Value::from(args.start)),
            ];
            let request = on(vmid, Method::POST, &["clone"]).body(Value::from_iter(body));
            let answer = session.run(&request).await?;
            format.done(&format!("Workload {copy} is a copy of {vmid}."), &answer)
        }
        WorkloadsCommand::Grow { vmid, size, disk } => {
            let disk = match disk {
                Some(disk) => disk,
                None => {
                    let workload = session.client.workload(vmid).await?;
                    let disk = workload.sole_disk();
                    disk.context("say which disk with --disk, see `whiterctl workloads show`")?
                        .to_owned()
                }
            };
            let body = Value::from_iter([("size_gib", size)]);
            let request = on(vmid, Method::PUT, &["disks", &disk, "size"]).body(body);
            let answer = session.run(&request).await?;
            format.done(&format!("{disk} of {vmid} has {size} GiB."), &answer)
        }
        WorkloadsCommand::Logs {
            vmid,
            service,
            lines,
        } => {
            let mut request = on(vmid, Method::GET, &["logs"]).query("lines", lines.to_string());
            if let Some(service) = service {
                request = request.query("service", service);
            }
            let answer = session.client.call(&request).await?;
            write(&printable(
                answer
                    .get("log")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ))
        }
    }
}
