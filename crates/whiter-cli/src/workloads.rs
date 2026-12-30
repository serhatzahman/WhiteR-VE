//! Virtual machines, containers, and stacks.

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use serde_json::Value;
use whiter_client::{ApiRequest, Guarded, Method};
use whiter_core::{Workload, WorkloadStatus};

use crate::Session;
use crate::output::{confirm, note, printable, write};

#[derive(Subcommand)]
pub enum WorkloadsCommand {
    /// Show all workloads.
    List {
        /// Only those with this tag.
        #[arg(long)]
        tag: Option<String>,
    },
    /// Show everything about a workload.
    Show { vmid: u32 },
    /// Start workloads.
    Start {
        #[command(flatten)]
        which: Which,
    },
    /// Shut workloads down.
    Stop {
        #[command(flatten)]
        which: Which,
        /// Cut the power instead of asking the guest.
        #[arg(long)]
        force: bool,
    },
    /// Change the tags and notes of a workload.
    Label {
        vmid: u32,
        /// Tag to add. Can be given several times.
        #[arg(long)]
        add: Vec<String>,
        /// Tag to take away. Can be given several times.
        #[arg(long)]
        remove: Vec<String>,
        /// Notes instead of the present ones. Empty to delete them.
        #[arg(long)]
        notes: Option<String>,
    },
    /// Cut a workload off from every network. It keeps running for an investigation.
    Isolate { vmid: u32 },
    /// Lift the isolation. The workload is stopped then.
    Unisolate { vmid: u32 },
    /// Delete a workload with all its disks.
    Delete {
        vmid: u32,
        /// Keep it in the recycle bin for so many days, from where `whiterctl bin restore`
        /// brings it back. Without this, it is gone at once.
        #[arg(long, value_name = "DAYS")]
        keep_days: Option<u8>,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Show or change when a workload starts after its host.
    Policy(crate::care::PolicyArgs),
    /// Show or change how much of the processors a workload may use.
    Cpu(crate::care::CpuArgs),
    /// Give a card or a USB device of the host to a VM.
    Attach(crate::care::AttachArgs),
    /// Take a device away from a workload. A disk loses its content.
    Detach {
        vmid: u32,
        /// Id of the device, as `workloads show` names it.
        device: String,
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
#[group(required = true, multiple = false)]
pub struct Which {
    vmids: Vec<u32>,
    /// All workloads with this tag.
    #[arg(long)]
    tag: Option<String>,
}

impl Which {
    /// Those with the tag that are not yet in the wanted state, or exactly the given ones.
    async fn find(self, session: &Session, done: WorkloadStatus) -> Result<Vec<Workload>> {
        let mut found = Vec::new();
        match self.tag {
            Some(tag) => {
                let all = session.client.list_workloads().await?;
                let mut tagged = all
                    .into_iter()
                    .filter(|workload| workload.labels.tags.contains(&tag))
                    .peekable();
                if tagged.peek().is_none() {
                    bail!("no workload has the tag {tag}");
                }
                // Isolated ones are left alone: whoever has isolated them had a reason.
                found.extend(tagged.filter(|workload| {
                    workload.status != done && workload.status != WorkloadStatus::Isolated
                }));
            }
            None => {
                for vmid in self.vmids {
                    found.push(session.client.workload(vmid).await?);
                }
            }
        }
        Ok(found)
    }
}

/// Goes on after a failure, and says at the end how many there were.
struct Tally {
    answers: Vec<Value>,
    failed: usize,
}

impl Tally {
    fn new() -> Self {
        Self {
            answers: Vec::new(),
            failed: 0,
        }
    }

    fn count(&mut self, workload: &Workload, result: Result<Value>) {
        match result {
            Ok(answer) => self.answers.push(answer),
            Err(err) => {
                note(&format!("{} ({}): {err:#}", workload.name, workload.vmid));
                self.failed += 1;
            }
        }
    }

    fn show(mut self, session: &Session, state: &str) -> Result<()> {
        let count = self.answers.len();
        let sentence = match count {
            1 => format!("1 workload {state}."),
            _ => format!("{count} workloads {state}."),
        };
        let answer = match (count, self.failed) {
            (1, 0) => self.answers.remove(0),
            _ => Value::from(self.answers),
        };
        session.format.done(&sentence, &answer)?;
        if self.failed > 0 {
            bail!("{} did not work", self.failed);
        }
        Ok(())
    }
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
        WorkloadsCommand::List { tag } => {
            let mut answer = session
                .client
                .call(&ApiRequest::get(&["workloads"]))
                .await?;
            if let (Some(tag), Value::Array(rows)) = (tag, &mut answer) {
                rows.retain(|row| {
                    let tags = row.pointer("/labels/tags").and_then(Value::as_array);
                    tags.is_some_and(|tags| tags.contains(&Value::from(tag.as_str())))
                });
            }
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
                ("TAGS", "/labels/tags"),
            ];
            format.list(&columns, &answer)
        }
        WorkloadsCommand::Show { vmid } => {
            format.show(&session.client.call(&on(vmid, Method::GET, &[])).await?)
        }
        WorkloadsCommand::Start { which } => {
            let mut tally = Tally::new();
            for workload in which.find(session, WorkloadStatus::Running).await? {
                let request = on(workload.vmid, Method::POST, &["start"]);
                tally.count(&workload, session.run(&request).await);
            }
            tally.show(session, "started")
        }
        WorkloadsCommand::Label {
            vmid,
            add,
            remove,
            notes,
        } => {
            let mut labels = session.client.workload(vmid).await?.labels;
            labels.tags.retain(|tag| !remove.contains(tag));
            labels.tags.extend(add);
            if let Some(notes) = notes {
                labels.notes = notes;
            }
            session.client.set_labels(vmid, &labels).await?;
            let answer = serde_json::to_value(&labels)?;
            format.done(&format!("Workload {vmid} is labelled."), &answer)
        }
        WorkloadsCommand::Unisolate { vmid } => {
            let answer = session.run(&on(vmid, Method::POST, &["unisolate"])).await?;
            format.done(
                &format!("Workload {vmid} is not isolated any more."),
                &answer,
            )
        }
        WorkloadsCommand::Stop { which, force } => {
            let mut tally = Tally::new();
            for workload in which.find(session, WorkloadStatus::Stopped).await? {
                let guarded = Guarded::stop(&workload, force);
                tally.count(&workload, session.run_guarded(&guarded).await);
            }
            tally.show(session, "stopped")
        }
        WorkloadsCommand::Isolate { vmid } => {
            let workload = session.client.workload(vmid).await?;
            let answer = session.run_guarded(&Guarded::isolate(&workload)).await?;
            format.done(&format!("Workload {vmid} is isolated."), &answer)
        }
        WorkloadsCommand::Delete {
            vmid,
            keep_days,
            yes,
        } => {
            let workload = session.client.workload(vmid).await?;
            let name = &workload.name;
            let (question, done) = match keep_days {
                Some(days) => (
                    format!("Move workload {vmid} ({name}) to the recycle bin for {days} days?"),
                    format!("Workload {vmid} ({name}) is in the recycle bin."),
                ),
                None => (
                    format!("Delete workload {vmid} ({name}) with all its data?"),
                    format!("Workload {vmid} ({name}) is deleted."),
                ),
            };
            confirm(&question, yes)?;
            let mut guarded = Guarded::delete(&workload);
            if let Some(days) = keep_days {
                guarded.request = guarded.request.query("keep_days", days.to_string());
            }
            let answer = session.run_guarded(&guarded).await?;
            format.done(&done, &answer)
        }
        WorkloadsCommand::Policy(args) => crate::care::policy(session, &args).await,
        WorkloadsCommand::Cpu(args) => crate::care::cpu(session, &args).await,
        WorkloadsCommand::Attach(args) => crate::care::attach(session, args).await,
        WorkloadsCommand::Detach { vmid, device, yes } => {
            let workload = session.client.workload(vmid).await?;
            confirm(
                &format!("Take {device} away from workload {vmid}? A disk loses its content."),
                yes,
            )?;
            let guarded = Guarded::detach_disk(&workload, &device);
            let answer = session.run_guarded(&guarded).await?;
            format.done(
                &format!("Workload {vmid} has no {device} any more."),
                &answer,
            )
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
