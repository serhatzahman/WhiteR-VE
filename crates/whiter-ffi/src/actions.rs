//! What changes something. Some of it takes long, and some of it needs the approval of someone.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;
use whiter_client::{ApiRequest, BackupRef, ClientError, Consent, Guarded, Method, Task};

use crate::manage::Upkeep;
use crate::models::{Metric, SourceFile, share};
use crate::{BridgeError, Cluster};

/// How long someone else has time to approve something.
pub(crate) const CONSENT: Consent = Consent {
    wait: Duration::from_secs(15 * 60),
    always: false,
};
/// How long a guest may take to start when a backup is tested.
const TEST_WAIT_SECS: u64 = 180;

/// Is told how something is going.
#[uniffi::export(with_foreign)]
pub trait ActionWatcher: Send + Sync {
    /// Between 0 and 1, if it is known.
    fn working(&self, share: Option<f32>);
    /// Nothing happens until another person agrees.
    fn awaits_approval(&self);
}

/// What the disk of a new workload begins with.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum WorkloadSource {
    /// A VM with an installed system.
    Image {
        image: SourceFile,
    },
    /// A VM that starts an installation.
    Iso {
        iso: SourceFile,
    },
    /// A VM without anything.
    Empty,
    Container {
        template: SourceFile,
    },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct NewWorkload {
    pub source: WorkloadSource,
    pub vmid: u32,
    pub name: String,
    pub project: String,
    /// Without it, the cluster chooses one.
    pub host: Option<String>,
    pub vcpus: u16,
    pub memory_mib: u64,
    pub disk_gib: u64,
    pub pool: String,
    /// Without it, the workload has no access to the networks of the host.
    pub bridge: Option<String>,
    pub vlan: Option<u16>,
    pub is_windows: bool,
    pub has_vtpm: bool,
    /// Account in the guest. The default is up to the server.
    pub user: Option<String>,
    /// Entries of the vault.
    pub ssh_keys: Vec<String>,
    pub password: Option<String>,
    pub tailscale_key: Option<String>,
    pub start: bool,
}

/// It has no `Debug` because some of it contains passwords.
#[derive(Clone, uniffi::Enum)]
pub enum Action {
    Start {
        vmid: u32,
    },
    /// `force` cuts the power instead of asking the guest to shut down.
    Stop {
        vmid: u32,
        force: bool,
    },
    Restart {
        vmid: u32,
    },
    /// Cuts the workload off from every network at once.
    Isolate {
        vmid: u32,
    },
    Release {
        vmid: u32,
    },
    /// Into the recycle bin, from where it can come back for some days.
    Delete {
        vmid: u32,
        /// From 1 to 90. Without them, it is gone at once.
        keep_days: Option<u8>,
    },
    /// Removes a workload of the recycle bin for good.
    Purge {
        vmid: u32,
    },
    BackUp {
        vmid: u32,
        repository: String,
        /// Starts the backup afterwards without a network, to see whether it works.
        test: bool,
    },
    /// Remembers the disks as they are, on the same storage. That is no backup.
    Snapshot {
        vmid: u32,
        /// Without it, the server chooses one from the time.
        name: Option<String>,
        description: String,
    },
    /// Everything that was written since then is lost. The workload has to be stopped.
    RestoreSnapshot {
        vmid: u32,
        name: String,
    },
    DeleteSnapshot {
        vmid: u32,
        name: String,
    },
    /// Starts a VM from another system, so that it can be repaired.
    Rescue {
        vmid: u32,
        iso: SourceFile,
    },
    TestBackup {
        repository: String,
        workload_id: String,
        point: String,
    },
    CheckBackup {
        repository: String,
        workload_id: String,
        point: String,
    },
    Restore {
        repository: String,
        workload_id: String,
        point: String,
        vmid: u32,
        name: String,
        /// A second workload next to the first one.
        as_copy: bool,
        /// Runs from the repository at once and is copied meanwhile.
        instant: bool,
        start: bool,
    },
    DeleteBackup {
        repository: String,
        workload_id: String,
        point: String,
    },
    SetMaintenance {
        host: String,
        enabled: bool,
    },
    JoinTailnet {
        host: Option<String>,
        auth_key: Option<String>,
        /// Of Headscale. Without it, this is about Tailscale.
        server: Option<String>,
    },
    LeaveTailnet {
        host: Option<String>,
    },
    AddAlert {
        project: String,
        metric: Metric,
        threshold: f32,
        duration_secs: u32,
    },
    DeleteAlert {
        id: String,
    },
    RevokeToken {
        id: String,
    },
    InstallApp {
        app: String,
        name: String,
        project: String,
        /// Without it, the cluster chooses one.
        host: Option<String>,
        pool: String,
        disk_gib: u32,
        /// Answers to the questions of the application by their names.
        values: HashMap<String, String>,
    },
    /// Starts the services of a stack again with the newest images.
    UpdateStack {
        vmid: u32,
        /// Goes back to the state before if the services do not run afterwards.
        safe: bool,
    },
    /// Replaces the tags and notes of a workload.
    SetLabels {
        vmid: u32,
        tags: Vec<String>,
        notes: String,
    },
    /// Makes another workload with the same content.
    Clone {
        vmid: u32,
        /// Begins with this earlier state instead of the present one.
        snapshot: Option<String>,
        new_vmid: u32,
        name: String,
        project: String,
        /// Shares what does not change with the template. Only templates have a choice.
        linked: Option<bool>,
        /// Of a stack, because two of them cannot answer at the same ports.
        compose: Option<String>,
        start: bool,
    },
    /// Disks never get smaller.
    GrowDisk {
        vmid: u32,
        disk: String,
        size_gib: u32,
    },
    Upkeep {
        what: Upkeep,
    },
}

#[derive(Debug)]
enum Call {
    Plain(ApiRequest),
    Guarded(Guarded),
    /// Gets a file into the library, unless it is already there.
    Fetch(ApiRequest),
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::from_iter(fields)
}

fn on_workload(vmid: u32, method: Method, verb: &str) -> ApiRequest {
    ApiRequest::new(method, &["workloads", &vmid.to_string(), verb])
}

fn point(repository: String, workload: &str, point: &str) -> Result<BackupRef, BridgeError> {
    let id = |text: &str| Uuid::parse_str(text).map_err(BridgeError::failed);
    Ok(BackupRef {
        repository,
        workload: id(workload)?,
        point: id(point)?,
    })
}

/// Name of the file, after it was loaded from the catalog if necessary.
fn fetch(file: SourceFile, host: Option<&str>, calls: &mut Vec<Call>) -> Value {
    if let Some(id) = &file.catalog_id {
        let request = ApiRequest::new(Method::POST, &["catalog", id, "download"]);
        calls.push(Call::Fetch(request.on(host)));
    }
    file.file.into()
}

fn create(new: NewWorkload) -> Vec<Call> {
    let mut calls = Vec::new();
    let host = new.host.as_deref();
    let is_container = matches!(new.source, WorkloadSource::Container { .. });
    let (mut image, mut iso, mut template) = (Value::Null, Value::Null, Value::Null);
    let is_empty = matches!(new.source, WorkloadSource::Empty);
    let has_setup = match new.source {
        WorkloadSource::Image { image: file } => {
            image = fetch(file, host, &mut calls);
            true
        }
        WorkloadSource::Iso { iso: file } => {
            iso = fetch(file, host, &mut calls);
            new.is_windows
        }
        WorkloadSource::Empty => false,
        WorkloadSource::Container { template: file } => {
            template = fetch(file, host, &mut calls);
            true
        }
    };
    let has_tailscale = new.tailscale_key.is_some();
    // Without a way to log in, there is nothing to set up in a VM.
    let is_reachable = is_container || new.password.is_some() || !new.ssh_keys.is_empty();
    let setup = if has_setup && !is_empty && is_reachable {
        let user = if is_container { None } else { new.user };
        let tailscale = new
            .tailscale_key
            .map(|key| object([("auth_key_secret_id", key.into())]));
        object([
            ("admin_user", user.into()),
            ("password_secret_id", new.password.into()),
            ("ssh_key_secret_ids", new.ssh_keys.into()),
            ("tailscale", tailscale.into()),
        ])
    } else {
        Value::Null
    };
    let (kind, part, content) = if is_container {
        let nic = new.bridge.map(|bridge| {
            object([
                ("bridge", bridge.into()),
                ("vlan", new.vlan.map(u64::from).into()),
            ])
        });
        let disk = object([
            ("size_gib", new.disk_gib.into()),
            ("pool", new.pool.into()),
            ("encrypted", false.into()),
        ]);
        let container = object([
            ("template", template),
            ("disk", disk),
            ("nics", nic.into_iter().collect::<Vec<_>>().into()),
            ("nesting", false.into()),
            ("tun", has_tailscale.into()),
        ]);
        ("lxc_ct", "container", container)
    } else {
        let network = match new.bridge {
            Some(bridge) => object([
                ("mode", "bridge".into()),
                ("bridge", bridge.into()),
                ("vlan", new.vlan.map(u64::from).into()),
            ]),
            None => object([("mode", "isolated".into())]),
        };
        let boot = object([
            ("type", "disk".into()),
            ("size_gib", new.disk_gib.into()),
            ("pool", new.pool.into()),
            ("source_image", image),
        ]);
        let nic = object([("type", "nic".into()), ("network", network)]);
        let guest = if new.is_windows { "windows" } else { "linux" };
        let vm = object([
            ("guest_os", guest.into()),
            ("devices", vec![boot, nic].into()),
            ("install_iso", iso),
        ]);
        ("kvm_vm", "vm", vm)
    };
    let memory = object([("value", new.memory_mib.into()), ("unit", "MB".into())]);
    let body = object([
        ("vmid", new.vmid.into()),
        ("project_id", new.project.into()),
        ("name", new.name.into()),
        ("kind", kind.into()),
        ("node", new.host.into()),
        ("vcpus", new.vcpus.into()),
        ("memory", memory),
        ("shielded_vtpm", new.has_vtpm.into()),
        ("auto_start", new.start.into()),
        (part, content),
        ("provisioning", setup),
    ]);
    calls.push(Call::Plain(
        ApiRequest::new(Method::POST, &["workloads"]).body(body),
    ));
    calls
}

impl Cluster {
    async fn calls(&self, action: Action) -> Result<Vec<Call>, BridgeError> {
        let start = |vmid| Call::Plain(on_workload(vmid, Method::POST, "start"));
        let test = || object([("wait_secs", TEST_WAIT_SECS.into())]);
        let call = match action {
            Action::Start { vmid } => start(vmid),
            Action::Stop { vmid, force } => {
                Call::Guarded(Guarded::stop(&self.client().workload(vmid).await?, force))
            }
            Action::Restart { vmid } => {
                let stop = Guarded::stop(&self.client().workload(vmid).await?, false);
                return Ok(vec![Call::Guarded(stop), start(vmid)]);
            }
            Action::Isolate { vmid } => {
                Call::Guarded(Guarded::isolate(&self.client().workload(vmid).await?))
            }
            Action::Release { vmid } => Call::Plain(on_workload(vmid, Method::POST, "unisolate")),
            Action::Delete { vmid, keep_days } => {
                let mut guarded = Guarded::delete(&self.client().workload(vmid).await?);
                if let Some(days) = keep_days {
                    guarded.request = guarded.request.query("keep_days", days.to_string());
                }
                Call::Guarded(guarded)
            }
            Action::Purge { vmid } => Call::Guarded(self.purge(vmid).await?),
            Action::BackUp {
                vmid,
                repository,
                test: is_tested,
            } => {
                let body = object([
                    ("repository", repository.into()),
                    ("test", is_tested.then(test).into()),
                ]);
                Call::Plain(on_workload(vmid, Method::POST, "backup").body(body))
            }
            Action::Snapshot {
                vmid,
                name,
                description,
            } => {
                let body = object([("name", name.into()), ("description", description.into())]);
                Call::Plain(on_workload(vmid, Method::POST, "snapshots").body(body))
            }
            Action::RestoreSnapshot { vmid, name } => {
                let workload = self.client().workload(vmid).await?;
                Call::Guarded(Guarded::restore_snapshot(&workload, &name))
            }
            Action::DeleteSnapshot { vmid, name } => {
                let workload = self.client().workload(vmid).await?;
                Call::Guarded(Guarded::delete_snapshot(&workload, &name))
            }
            Action::Rescue { vmid, iso } => {
                let mut calls = Vec::new();
                let body = object([("iso", fetch(iso, None, &mut calls))]);
                let rescue = on_workload(vmid, Method::POST, "rescue").body(body);
                calls.push(Call::Plain(rescue));
                return Ok(calls);
            }
            Action::TestBackup {
                repository,
                workload_id,
                point: id,
            } => {
                let path = point(repository, &workload_id, &id)?.path("test");
                Call::Plain(ApiRequest::new(Method::POST, &path).body(test()))
            }
            Action::CheckBackup {
                repository,
                workload_id,
                point: id,
            } => {
                let path = point(repository, &workload_id, &id)?.path("check");
                Call::Plain(ApiRequest::new(Method::POST, &path))
            }
            Action::Restore {
                repository,
                workload_id,
                point: id,
                vmid,
                name,
                as_copy,
                instant,
                start,
            } => {
                let path = point(repository, &workload_id, &id)?.path("restore");
                let body = object([
                    ("vmid", vmid.into()),
                    ("name", name.into()),
                    ("as_copy", as_copy.into()),
                    ("instant", instant.into()),
                    ("start", (instant || start).into()),
                    ("settle", instant.into()),
                ]);
                Call::Plain(ApiRequest::new(Method::POST, &path).body(body))
            }
            Action::DeleteBackup {
                repository,
                workload_id,
                point: id,
            } => {
                let backup = point(repository, &workload_id, &id)?;
                Call::Guarded(Guarded::delete_backup(
                    &backup.repository,
                    backup.workload,
                    backup.point,
                ))
            }
            Action::SetMaintenance { host, enabled } => {
                let path = ["cluster", "nodes", &host, "maintenance"];
                let body = object([("enabled", enabled.into())]);
                Call::Plain(ApiRequest::new(Method::PUT, &path).body(body))
            }
            Action::JoinTailnet {
                host,
                auth_key,
                server,
            } => {
                let body = object([
                    ("auth_key", auth_key.into()),
                    ("login_server", server.into()),
                    ("accept_dns", true.into()),
                ]);
                let request = ApiRequest::new(Method::PUT, &["tailscale"]).on(host.as_deref());
                Call::Plain(request.body(body))
            }
            Action::LeaveTailnet { host } => {
                let request = ApiRequest::new(Method::DELETE, &["tailscale"]);
                Call::Plain(request.on(host.as_deref()))
            }
            Action::AddAlert {
                project,
                metric,
                threshold,
                duration_secs,
            } => {
                let metric = match metric {
                    Metric::Cpu => "cpu_pct",
                    Metric::Storage => "zfs_capacity_pct",
                    Metric::Temperature => "nvme_temp_c",
                };
                let body = object([
                    ("project_id", project.into()),
                    ("metric", metric.into()),
                    ("threshold", threshold.into()),
                    ("duration_secs", duration_secs.into()),
                    ("enabled", true.into()),
                ]);
                Call::Plain(ApiRequest::new(Method::POST, &["alerts"]).body(body))
            }
            Action::DeleteAlert { id } => {
                Call::Plain(ApiRequest::new(Method::DELETE, &["alerts", &id]))
            }
            Action::InstallApp {
                app,
                name,
                project,
                host,
                pool,
                disk_gib,
                values,
            } => {
                let body = object([
                    ("name", name.into()),
                    ("project_id", project.into()),
                    ("node", host.into()),
                    ("pool", pool.into()),
                    ("disk_gib", disk_gib.into()),
                    ("values", Value::from_iter(values)),
                ]);
                Call::Plain(ApiRequest::new(Method::POST, &["apps", &app, "install"]).body(body))
            }
            Action::UpdateStack { vmid, safe } => {
                let body = object([("safe", safe.into())]);
                Call::Plain(on_workload(vmid, Method::POST, "update").body(body))
            }
            Action::SetLabels { vmid, tags, notes } => {
                let body = object([("tags", tags.into()), ("notes", notes.into())]);
                Call::Plain(on_workload(vmid, Method::PUT, "labels").body(body))
            }
            Action::Clone {
                vmid,
                snapshot,
                new_vmid,
                name,
                project,
                linked,
                compose,
                start,
            } => {
                let body = object([
                    ("vmid", new_vmid.into()),
                    ("name", name.into()),
                    ("project_id", project.into()),
                    ("snapshot", snapshot.into()),
                    ("linked", linked.into()),
                    ("compose", compose.into()),
                    ("auto_start", start.into()),
                ]);
                Call::Plain(on_workload(vmid, Method::POST, "clone").body(body))
            }
            Action::GrowDisk {
                vmid,
                disk,
                size_gib,
            } => {
                let path = ["workloads", &vmid.to_string(), "disks", &disk, "size"];
                let body = object([("size_gib", size_gib.into())]);
                Call::Plain(ApiRequest::new(Method::PUT, &path).body(body))
            }
            Action::Upkeep { what } => Call::Plain(what.request()),
            Action::RevokeToken { id } => {
                Call::Plain(ApiRequest::new(Method::DELETE, &["auth", "tokens", &id]))
            }
        };
        Ok(vec![call])
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// Returns when everything is done, which can take as long as a backup does. What the server
    /// has begun goes on even if nobody waits for it any more. The answer is a sentence of the
    /// server, if there is more to say than that it has worked.
    pub async fn run(
        &self,
        action: Action,
        watcher: Arc<dyn ActionWatcher>,
    ) -> Result<Option<String>, BridgeError> {
        let answer = self.perform(self.calls(action).await?, &*watcher).await?;
        Ok(described(&answer))
    }

    pub async fn create(
        &self,
        workload: NewWorkload,
        watcher: Arc<dyn ActionWatcher>,
    ) -> Result<(), BridgeError> {
        self.perform(create(workload), &*watcher).await?;
        Ok(())
    }
}

impl Cluster {
    /// Each call waits for those before it.
    async fn perform(
        &self,
        calls: Vec<Call>,
        watcher: &dyn ActionWatcher,
    ) -> Result<Value, BridgeError> {
        let mut last = Value::Null;
        for call in calls {
            watcher.working(None);
            let answer = match call {
                Call::Plain(request) => self.client().call(&request).await?,
                Call::Fetch(request) => match self.client().call(&request).await {
                    Err(ClientError::Rejected { status: 409, .. }) => Value::Null,
                    answer => answer?,
                },
                Call::Guarded(guarded) => {
                    let ask = |_: &_| watcher.awaits_approval();
                    self.client().call_guarded(&guarded, CONSENT, ask).await?
                }
            };
            let progress = |task: &Task| {
                watcher.working(share(task.done_bytes, task.total_bytes));
            };
            last = self.client().finish(answer, progress).await?;
        }
        Ok(last)
    }
}

/// Tests of backups say how they went.
fn described(answer: &Value) -> Option<String> {
    let part = |name: &str| answer.get(name).and_then(Value::as_str);
    let (outcome, detail) = (part("outcome")?, part("detail").unwrap_or_default());
    Some(
        format!("{outcome}: {detail}")
            .trim_end_matches(": ")
            .to_owned(),
    )
}
