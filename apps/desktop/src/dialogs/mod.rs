//! Everything that is asked before something changes.

pub mod apps;
mod backup;
mod create;
mod hosts;
mod labels;
mod network;
pub mod people;
mod settings;
mod upkeep;
mod workload;

use serde_json::Value;
use uuid::Uuid;
use whiter_client::{ApiRequest, BackupRef, Method};
use whiter_core::{SecretKind, Workload};

use crate::app::{App, Message};
use crate::data::Topic;
use crate::form::{Choice, Field, Form, Messages, Mistake, choice};
use crate::icons::Icon;
use crate::say;
use crate::ui::{Tone, Ui};
use crate::work::{Call, Operation};

/// What can be created with the wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum New {
    Vm,
    Container,
    Stack,
}

#[derive(Debug, Clone)]
pub enum Dialog {
    Create(New),
    /// By the id of the application.
    InstallApp(String),
    UpdateStack(u32),
    Stop(u32),
    Isolate(u32),
    Rescue(u32),
    Template(u32),
    /// As it is, or as it was at the time of a snapshot.
    Clone(u32, Option<String>),
    /// To a certain host, if it was dropped there.
    Migrate(u32, Option<String>),
    Policy(u32),
    Delete(u32),
    Attach(u32),
    /// Device, and whether it is a disk whose content is lost.
    Detach(u32, String, bool),
    MoveDisk(u32, String),
    GrowDisk(u32, String),
    Memory(u32),
    Limits(u32),
    /// Its tags and notes.
    Labels(u32),
    BackUp(u32),
    Snapshot(u32),
    RestoreSnapshot(u32, String),
    DeleteSnapshot(u32, String),
    /// Remote desktop of a workload, at an address that is already known.
    Desktop(Option<u32>, Option<String>),

    StopMany(Vec<u32>),
    SnapshotMany(Vec<u32>),
    BackUpMany(Vec<u32>),
    LabelMany(Vec<u32>),

    Maintenance(String),
    Benchmark(String),
    Password,
    SecondFactor,
    ConfirmSecondFactor,

    Repository,
    /// Name and settings of a repository on an SSH server, and the key of the server.
    TrustHost(String, Value, String),
    ForgetRepository(String),
    CopyRepository(String),
    Plan,
    DeletePlan(String),
    /// With the number and the name of what was backed up.
    Restore(BackupRef, u32, String),
    DeleteBackup(BackupRef, String),

    Network,
    DeleteNetwork(String),
    Tunnel,
    DeleteTunnel(String),
    Tailnet,
    LeaveTailnet,
    Route,
    DeleteRoute(Uuid, String),
    Token,
    DeleteToken(Uuid, String),

    User,
    EditUser(String),
    ResetUser(String),
    DisableUser(String),
    Sso,
    RemoveSso(String),
    /// With the name of the account.
    Disconnect(String, String),
    /// Of a project, or of a new one.
    Quota(Option<String>),
    Secret,
    DeleteSecret(Uuid, String),
    Alert,
    DeleteAlert(Uuid),
    Schedule,
    DeleteSchedule(Uuid, String),
    EnergyPrice,
    ConfigBackup,
    BootEnvironment,
    DeleteBootEnvironment(String),
    Upload,
    DeleteFile(String, String),

    /// The one of a host with a name, or a new one.
    Share(Option<(String, String)>),
    RemoveShare(String, String),
    ShareAccount(Option<(String, String)>),
    RemoveShareAccount(String, String),
    Mail,
    RemoveMail,
    Ups,
    RemoveUps,
    InstallUpdate(String),

    SupportBundle,
    /// A second disk for a pool of the chosen host.
    PoolMirror(String),
    /// Pool, and the disk that leaves it.
    PoolReplace(String, String),
    PoolDetach(String, String),
    /// A workload of the recycle bin, for good.
    PurgeDeleted(u32),
    DeleteComputer(String),
    RunRecovery(Uuid, String),
    DeleteRecovery(Uuid, String),
    /// For the local network too, or for the VPNs only.
    WebAccess(bool),
    Syslog,
    RemoveSyslog,
    UpdateAll,
}

impl Dialog {
    /// What it offers, apart from what is always loaded.
    pub fn topics(&self) -> &'static [Topic] {
        match self {
            Self::Create(_) => &[
                Topic::Library,
                Topic::Catalog,
                Topic::Pools,
                Topic::Networks,
                Topic::Bridges,
            ],
            Self::InstallApp(_) => &[Topic::Apps, Topic::Pools, Topic::Shares],
            Self::Clone(..) => &[Topic::Installed],
            Self::Rescue(_) => &[Topic::Library, Topic::Catalog],
            Self::Attach(_) => &[Topic::Pools, Topic::Networks, Topic::Bridges],
            Self::MoveDisk(..) | Self::Benchmark(_) => &[Topic::Pools],
            Self::BackUp(_) | Self::BackUpMany(_) | Self::CopyRepository(_) | Self::Plan => {
                &[Topic::Repositories]
            }
            Self::EnergyPrice => &[Topic::Energy],
            Self::User | Self::Sso => &[Topic::Sso],
            Self::EditUser(_) | Self::ResetUser(_) | Self::DisableUser(_) => &[Topic::Users],
            Self::Share(_) => &[Topic::Shares, Topic::ShareAccounts],
            Self::Mail => &[Topic::Mail],
            Self::Ups => &[Topic::Ups],
            Self::PoolMirror(_) | Self::PoolReplace(..) => &[Topic::HostPools, Topic::SpareDisks],
            Self::PurgeDeleted(_) => &[Topic::Deleted],
            Self::Syslog => &[Topic::Syslog],
            Self::UpdateAll => &[Topic::Rolling],
            _ => &[],
        }
    }
}

/// `None` if what it is about does not exist any more.
pub fn build(app: &App, dialog: &Dialog) -> Option<Form> {
    let maker = Maker {
        app,
        ui: app.ui(),
        texts: Messages::new(app.ui()),
    };
    match dialog {
        Dialog::Create(new) => Some(maker.create(*new)),
        Dialog::InstallApp(id) => maker.install_app(id),
        Dialog::UpdateStack(vmid) => maker.update_stack(*vmid),
        Dialog::Stop(vmid) => maker.stop(*vmid),
        Dialog::Isolate(vmid) => maker.isolate(*vmid),
        Dialog::Rescue(vmid) => maker.rescue(*vmid),
        Dialog::Template(vmid) => maker.template(*vmid),
        Dialog::Clone(vmid, snapshot) => maker.clone_workload(*vmid, snapshot.as_deref()),
        Dialog::Migrate(vmid, to) => maker.migrate(*vmid, to.as_deref()),
        Dialog::Policy(vmid) => maker.policy(*vmid),
        Dialog::Delete(vmid) => maker.delete(*vmid),
        Dialog::Attach(vmid) => maker.attach(*vmid),
        Dialog::Detach(vmid, device, is_disk) => maker.detach(*vmid, device, *is_disk),
        Dialog::MoveDisk(vmid, disk) => maker.move_disk(*vmid, disk),
        Dialog::GrowDisk(vmid, disk) => maker.grow_disk(*vmid, disk),
        Dialog::Memory(vmid) => maker.memory(*vmid),
        Dialog::Limits(vmid) => maker.limits(*vmid),
        Dialog::Labels(vmid) => maker.labels(*vmid),
        Dialog::StopMany(vmids) => maker.stop_many(vmids),
        Dialog::SnapshotMany(vmids) => maker.snapshot_many(vmids),
        Dialog::BackUpMany(vmids) => maker.back_up_many(vmids),
        Dialog::LabelMany(vmids) => maker.label_many(vmids),
        Dialog::BackUp(vmid) => maker.back_up(*vmid),
        Dialog::Snapshot(vmid) => maker.snapshot(*vmid),
        Dialog::RestoreSnapshot(vmid, name) => maker.restore_snapshot(*vmid, name),
        Dialog::DeleteSnapshot(vmid, name) => maker.delete_snapshot(*vmid, name),
        Dialog::Desktop(vmid, host) => Some(maker.desktop(*vmid, host.as_deref())),

        Dialog::Maintenance(node) => Some(maker.maintenance(node)),
        Dialog::Benchmark(node) => Some(maker.benchmark(node)),
        Dialog::Password => Some(maker.password()),
        Dialog::SecondFactor => Some(maker.second_factor()),
        Dialog::ConfirmSecondFactor => Some(maker.confirm_second_factor()),

        Dialog::Repository => Some(maker.repository()),
        Dialog::TrustHost(name, settings, key) => Some(maker.trust_host(name, settings, key)),
        Dialog::ForgetRepository(name) => Some(maker.forget_repository(name)),
        Dialog::CopyRepository(name) => Some(maker.copy_repository(name)),
        Dialog::Plan => Some(maker.plan()),
        Dialog::DeletePlan(name) => Some(maker.delete_plan(name)),
        Dialog::Restore(backup, vmid, name) => Some(maker.restore(backup, *vmid, name)),
        Dialog::DeleteBackup(backup, name) => Some(maker.delete_backup(backup, name)),

        Dialog::Network => Some(maker.network()),
        Dialog::DeleteNetwork(name) => {
            Some(maker.remove(&["networks", name], name, Topic::Networks))
        }
        Dialog::Tunnel => Some(maker.tunnel()),
        Dialog::DeleteTunnel(name) => {
            Some(maker.remove(&["wireguard", name], name, Topic::Tunnels))
        }
        Dialog::Tailnet => Some(maker.tailnet()),
        Dialog::LeaveTailnet => Some(maker.remove(&["tailscale"], "Tailscale", Topic::Tailnet)),
        Dialog::Route => Some(maker.route()),
        Dialog::DeleteRoute(id, name) => {
            let path = ["proxy", "routes", &id.to_string()];
            Some(maker.remove(&path, name, Topic::Routes))
        }
        Dialog::Token => Some(maker.token()),
        Dialog::DeleteToken(id, name) => {
            Some(maker.remove(&["auth", "tokens", &id.to_string()], name, Topic::Tokens))
        }

        Dialog::User => Some(maker.user()),
        Dialog::EditUser(name) => maker.edit_user(name),
        Dialog::ResetUser(name) => maker.reset_user(name),
        Dialog::DisableUser(name) => maker.disable_user(name),
        Dialog::Sso => Some(maker.sso()),
        Dialog::RemoveSso(name) => {
            let request = ApiRequest::new(Method::DELETE, &["auth", "sso", "settings"]);
            let note = say!(maker.ui, "sso-remove-note");
            Some(maker.drop(name, note, request, &[Topic::Sso, Topic::SsoOffer]))
        }
        Dialog::Disconnect(id, name) => {
            let request = ApiRequest::new(Method::DELETE, &["auth", "sso", "links", id]);
            let note = say!(maker.ui, "sso-disconnect-note");
            Some(maker.drop(name, note, request, &[Topic::SsoLinks]))
        }
        Dialog::Quota(project) => Some(maker.quota(project.as_deref())),
        Dialog::Secret => Some(maker.secret()),
        Dialog::DeleteSecret(id, name) => {
            Some(maker.remove(&["vault", &id.to_string()], name, Topic::Secrets))
        }
        Dialog::Alert => Some(maker.alert()),
        Dialog::DeleteAlert(id) => {
            let name = say!(maker.ui, "alert-rule");
            Some(maker.remove(&["alerts", &id.to_string()], &name, Topic::Alerts))
        }
        Dialog::Schedule => Some(maker.schedule()),
        Dialog::DeleteSchedule(id, name) => {
            let path = ["cluster", "schedules", &id.to_string()];
            Some(maker.remove(&path, name, Topic::Schedules))
        }
        Dialog::EnergyPrice => Some(maker.energy_price()),
        Dialog::ConfigBackup => Some(maker.config_backup()),
        Dialog::BootEnvironment => Some(maker.boot_environment()),
        Dialog::DeleteBootEnvironment(name) => {
            let path = ["host", "boot-environments", name];
            Some(maker.remove(&path, name, Topic::Environments))
        }
        Dialog::Upload => Some(maker.upload()),
        Dialog::DeleteFile(kind, name) => {
            Some(maker.remove(&["library", kind, name], name, Topic::Library))
        }

        Dialog::Share(known) => maker.share(both(known)),
        Dialog::RemoveShare(node, name) => Some(maker.remove_share(node, name)),
        Dialog::ShareAccount(known) => Some(maker.share_account(both(known))),
        Dialog::RemoveShareAccount(node, name) => Some(maker.remove_share_account(node, name)),
        Dialog::Mail => Some(maker.mail()),
        Dialog::RemoveMail => {
            let name = say!(maker.ui, "mail");
            Some(maker.remove(&["notices", "mail"], &name, Topic::Mail))
        }
        Dialog::Ups => Some(maker.ups()),
        Dialog::RemoveUps => {
            let request = ApiRequest::new(Method::DELETE, &["host", "ups"]);
            let request = request.on(app.host.as_deref());
            let note = say!(maker.ui, "ups-remove-note");
            Some(maker.drop(&say!(maker.ui, "ups"), note, request, &[Topic::Ups]))
        }
        Dialog::InstallUpdate(version) => Some(maker.install_update(version)),

        Dialog::SupportBundle => Some(maker.support_bundle()),
        Dialog::PoolMirror(pool) => maker.pool_mirror(pool),
        Dialog::PoolReplace(pool, device) => Some(maker.pool_replace(pool, device)),
        Dialog::PoolDetach(pool, device) => Some(maker.pool_detach(pool, device)),
        Dialog::PurgeDeleted(vmid) => maker.purge_deleted(*vmid),
        Dialog::DeleteComputer(name) => {
            let request = ApiRequest::new(Method::DELETE, &["computers", name]);
            let note = say!(maker.ui, "computer-drop-note");
            Some(maker.drop(name, note, request, &[Topic::Computers]))
        }
        Dialog::RunRecovery(id, name) => Some(maker.run_recovery(*id, name)),
        Dialog::DeleteRecovery(id, name) => {
            let path = ["replication", "plans", &id.to_string()];
            Some(maker.remove(&path, name, Topic::RecoveryPlans))
        }
        Dialog::WebAccess(is_lan) => Some(maker.web_access(*is_lan)),
        Dialog::Syslog => Some(maker.syslog()),
        Dialog::RemoveSyslog => {
            let name = say!(maker.ui, "syslog");
            Some(maker.remove(&["syslog"], &name, Topic::Syslog))
        }
        Dialog::UpdateAll => maker.update_all(),
    }
}

fn both(known: &Option<(String, String)>) -> Option<(&str, &str)> {
    let known = known.as_ref();
    known.map(|(left, right)| (left.as_str(), right.as_str()))
}

struct Maker<'a> {
    app: &'a App,
    ui: Ui<'a>,
    texts: Messages,
}

type Built = Result<Message, Mistake>;

fn run(operation: Operation) -> Built {
    Ok(Message::Run(operation))
}

impl<'a> Maker<'a> {
    fn workload(&self, vmid: u32) -> Option<&'a Workload> {
        self.app.data.workload(vmid)
    }

    /// Asks once more, without fields.
    fn confirm(
        &self,
        icon: Icon,
        title: String,
        note: String,
        submit: String,
        operation: Operation,
    ) -> Form {
        let build = move |_: &Form| run(operation.clone());
        Form::new(icon, title, submit, Vec::new(), build)
            .note(Tone::Warn, note)
            .dangerous()
    }

    /// Something that can be made again.
    fn remove(&self, path: &[&str], name: &str, topic: Topic) -> Form {
        let mut request = ApiRequest::new(Method::DELETE, path);
        if matches!(topic, Topic::Library | Topic::Environments | Topic::Tailnet) {
            request = request.on(self.app.host.as_deref());
        }
        self.drop(name, say!(self.ui, "remove-note"), request, &[topic])
    }

    /// Something whose loss has other consequences.
    fn drop(&self, name: &str, note: String, request: ApiRequest, topics: &[Topic]) -> Form {
        let title = say!(self.ui, "remove-title", name = name);
        let operation = Operation::new(title.clone(), Call::Plain(request)).outdates(topics);
        let submit = say!(self.ui, "remove");
        self.confirm(Icon::Trash2, title, note, submit, operation)
    }

    fn projects(&self) -> Vec<Choice> {
        let mut names = self.app.data.project_names();
        if names.is_empty() {
            names.push("default".to_owned());
        }
        // The one that is looked at comes first.
        if let Some(current) = &self.app.project {
            names.retain(|name| name != current);
            names.insert(0, current.clone());
        }
        names
            .into_iter()
            .map(|name| choice(name.clone(), name))
            .collect()
    }

    fn nodes(&self) -> Vec<Choice> {
        let nodes = self.app.data.nodes().iter();
        nodes
            .map(|node| choice(node.name.clone(), node.name.clone()))
            .collect()
    }

    fn pools(&self) -> Vec<Choice> {
        let pools = self.app.data.pools.all().iter().filter(|pool| pool.online);
        let pools = pools.map(|pool| {
            let free = self.ui.bytes(pool.available_bytes);
            choice(
                pool.name.clone(),
                say!(self.ui, "pool-free", name = pool.name, free = free),
            )
        });
        pools.collect()
    }

    /// Entries of the vault, after one that stands for none.
    fn secrets(&self, kind: SecretKind) -> Vec<Choice> {
        let mut all = vec![choice("", say!(self.ui, "none"))];
        all.extend(self.keys(kind));
        all
    }

    fn keys(&self, kind: SecretKind) -> Vec<Choice> {
        let secrets = self
            .app
            .data
            .secrets
            .all()
            .iter()
            .filter(|secret| secret.kind == kind);
        let secrets = secrets.map(|secret| {
            let label = format!("{} ({})", secret.name, secret.project_id);
            choice(secret.id.to_string(), label)
        });
        secrets.collect()
    }

    fn repositories(&self) -> Vec<Choice> {
        let all = self.app.data.repositories.all().iter();
        all.map(|known| choice(known.name.clone(), known.name.clone()))
            .collect()
    }

    /// Bridges that are known, those of the host first, before the two ways without one.
    fn networks(&self) -> Vec<Choice> {
        let data = &self.app.data;
        let of_host = data.bridges.all().iter();
        let managed = data.networks.all().iter().map(|known| &known.network.name);
        let mut names: Vec<&String> = Vec::new();
        for name in of_host.chain(managed) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let mut all: Vec<Choice> = names
            .into_iter()
            .map(|name| choice(format!("bridge:{name}"), name.clone()))
            .collect();
        all.push(choice("user", say!(self.ui, "network-user")));
        all.push(choice("isolated", say!(self.ui, "network-isolated")));
        all.push(choice("other", say!(self.ui, "network-other")));
        all
    }

    /// The network and, if it is not in the list, the bridge.
    fn network_fields(&self, step: usize) -> Vec<Field> {
        vec![
            Field::choice("network", say!(self.ui, "network"), self.networks()).on_step(step),
            Field::text("bridge", say!(self.ui, "bridge"), "")
                .placeholder("vmbr0")
                .when("network", &["other"])
                .on_step(step),
            Field::text("vlan", "VLAN".to_owned(), "")
                .hint(say!(self.ui, "vlan-hint"))
                .unless("network", &["user", "isolated"])
                .on_step(step),
        ]
    }

    /// Every kind of interval has the same notation.
    fn calendar_fields(&self) -> Vec<Field> {
        let ui = self.ui;
        let times = vec![
            choice("0 2 * * *", say!(ui, "calendar-nightly")),
            choice("0 * * * *", say!(ui, "calendar-hourly")),
            choice("0 3 * * 7", say!(ui, "calendar-weekly")),
            choice("custom", say!(ui, "custom")),
        ];
        vec![
            Field::choice("times", say!(ui, "calendar"), times),
            Field::text("calendar", say!(ui, "calendar-cron"), "")
                .placeholder("30 1 * * 1-5")
                .hint(say!(ui, "calendar-cron-hint"))
                .when("times", &["custom"]),
        ]
    }
}

fn calendar(form: &Form, texts: &Messages) -> Result<String, Mistake> {
    match form.get("times").as_str() {
        "custom" => form.required("calendar", texts),
        times => Ok(times.to_owned()),
    }
}

fn timezone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_owned())
}

/// Network of a card as the server wants it.
fn network(form: &Form, texts: &Messages) -> Result<serde_json::Value, Mistake> {
    use crate::form::object;
    let chosen = form.get("network");
    let bridge = match chosen.as_str() {
        "user" | "isolated" => return Ok(object([("mode", chosen.into())])),
        "other" => form.required("bridge", texts)?,
        known => known.trim_start_matches("bridge:").to_owned(),
    };
    Ok(object([
        ("mode", "bridge".into()),
        ("bridge", bridge.into()),
        ("vlan", optional_number(form, "vlan", texts)?),
    ]))
}

fn optional_number(
    form: &Form,
    name: &'static str,
    texts: &Messages,
) -> Result<serde_json::Value, Mistake> {
    if form.get(name).is_empty() {
        return Ok(serde_json::Value::Null);
    }
    form.number::<u64>(name, texts).map(Into::into)
}
