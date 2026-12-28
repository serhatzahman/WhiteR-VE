//! What Terraform does to workloads and settings.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use whiter_client::{ApiRequest, ClientError, WhiteRClient};
use whiter_core::{Workload, WorkloadStatus};

use super::messages::{AttributePath, Diagnostic, PathStep, Selector, Severity};
use super::value::{Attr, Attrs, whole};
use crate::engine::{Context, recovery_key};
use crate::settings::{SettingKind, SettingRef, is_settled};
use crate::workload::{Change, WorkloadSpec};

/// Something to tell the user, about one attribute if possible.
pub(super) struct Problem {
    pub(super) summary: String,
    pub(super) detail: String,
    pub(super) attribute: Option<&'static str>,
}

type Outcome<T> = Result<T, Problem>;

impl From<ClientError> for Problem {
    fn from(err: ClientError) -> Self {
        Self::new(err.to_string())
    }
}

impl Problem {
    pub(super) fn new(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            detail: String::new(),
            attribute: None,
        }
    }

    fn about(attribute: &'static str, summary: impl Into<String>) -> Self {
        Self {
            attribute: Some(attribute),
            ..Self::new(summary)
        }
    }

    pub(super) fn into_diagnostic(self, severity: Severity) -> Diagnostic {
        Diagnostic {
            severity: severity.into(),
            summary: self.summary,
            detail: self.detail,
            attribute: self.attribute.map(path_of),
        }
    }
}

pub(super) fn path_of(attribute: &str) -> AttributePath {
    let selector = Some(Selector::AttributeName(attribute.to_owned()));
    AttributePath {
        steps: vec![PathStep { selector }],
    }
}

/// A planned change.
pub(super) struct Outlook {
    pub(super) state: Attrs,
    /// Attributes that cannot be changed without creating the resource again.
    pub(super) replace: Vec<&'static str>,
    pub(super) warnings: Vec<Problem>,
}

#[derive(Clone, Copy)]
pub(super) enum Resource {
    Workload,
    Setting,
}

impl Resource {
    pub(super) const ALL: [Self; 2] = [Self::Workload, Self::Setting];

    pub(super) fn type_name(self) -> &'static str {
        match self {
            Self::Workload => "whiter_workload",
            Self::Setting => "whiter_setting",
        }
    }

    pub(super) fn check(self, config: &Attrs) -> Outcome<()> {
        // What is not known yet is checked once it is.
        if config.has_unknown() {
            return Ok(());
        }
        match self {
            Self::Workload => read_spec(config).map(|_| ()),
            Self::Setting => read_setting(config).map(|_| ()),
        }
    }

    /// The current state, or `None` if it does not exist any more.
    pub(super) async fn refresh(
        self,
        client: &WhiteRClient,
        state: &Attrs,
    ) -> Outcome<Option<Attrs>> {
        match self {
            Self::Workload => {
                let current = find_workload(client, state).await?;
                Ok(current.map(|current| describe(&current, state, false)))
            }
            Self::Setting => {
                let (setting, wanted) = read_setting(state)?;
                let Some(current) = setting.read(client).await? else {
                    return Ok(None);
                };
                let mut state = state.clone();
                if !is_settled(&wanted, &current) {
                    let names = wanted.as_object().into_iter().flat_map(|w| w.keys());
                    let now: Value = names
                        .map(|name| (name.clone(), current.get(name).cloned().unwrap_or_default()))
                        .collect();
                    state.set("settings", Attr::text(now.to_string()));
                }
                Ok(Some(state))
            }
        }
    }

    pub(super) async fn plan(
        self,
        client: Option<&WhiteRClient>,
        prior: Option<&Attrs>,
        proposed: Attrs,
    ) -> Outcome<Outlook> {
        let mut plan = Outlook {
            state: proposed,
            replace: Vec::new(),
            warnings: Vec::new(),
        };
        let Some(prior) = prior else {
            plan.state.set("id", Attr::Unknown);
            match self {
                Self::Workload if *plan.state.get("node") == Attr::Null => {
                    plan.state.set("node", Attr::Unknown);
                }
                Self::Setting => {
                    let kind = plan.state.text("kind");
                    let is_repository = kind == Some(SettingKind::BackupRepository.as_str());
                    if is_repository {
                        plan.state.set("recovery_key", Attr::Unknown);
                    }
                }
                Self::Workload => {}
            }
            return Ok(plan);
        };

        let fixed: &[&str] = match self {
            Self::Workload => &["vmid", "project_id", "kind", "name"],
            Self::Setting => &["kind", "name"],
        };
        let changed = |state: &Attrs, name: &str| state.get(name) != prior.get(name);
        let fixed = fixed.iter().filter(|name| changed(&plan.state, name));
        plan.replace = fixed.copied().collect();
        for name in [
            "vm",
            "container",
            "stack",
            "firewall",
            "labels",
            "provisioning",
            "settings",
        ] {
            // Only the notation differs, for example the order of fields.
            if is_same_json(prior.text(name), plan.state.text(name)) {
                plan.state.set(name, prior.get(name).clone());
            }
        }
        let (Self::Workload, Some(client)) = (self, client) else {
            return Ok(plan);
        };
        if !plan.replace.is_empty() || plan.state.has_unknown() {
            return Ok(plan);
        }
        let spec = read_spec(&plan.state)?;
        let Some(current) = find_workload(client, prior).await? else {
            return Ok(plan);
        };
        for change in spec.changes(&current) {
            match change {
                Change::Replace(_) => {
                    const CAUSES: [&str; 8] = [
                        "vcpus",
                        "memory_mib",
                        "ip_address",
                        "tailscale_dns",
                        "shielded_vtpm",
                        "vm",
                        "container",
                        "stack",
                    ];
                    let causes = CAUSES.into_iter().filter(|name| changed(&plan.state, name));
                    plan.replace = causes.collect();
                }
                change if change.is_destructive() => {
                    let what = format!("{} ({})", current.vmid, current.name);
                    plan.warnings.push(Problem::about(
                        "vm",
                        format!("Data will be lost: workload {what}: {}", change.describe()),
                    ));
                }
                _ => {}
            }
        }
        Ok(plan)
    }

    /// Creates or changes something. The state is as planned afterwards, which Terraform insists
    /// on. If the server has done something else, the next refresh shows it.
    pub(super) async fn put(
        self,
        context: Context<'_>,
        prior: Option<&Attrs>,
        mut planned: Attrs,
    ) -> Outcome<Attrs> {
        match self {
            Self::Workload => {
                let spec = read_spec(&planned)?;
                let done = match prior {
                    None => context.create_workload(&spec).await?,
                    Some(prior) => {
                        let current = find_workload(context.client, prior).await?;
                        let current = current.ok_or_else(|| {
                            Problem::new(format!("workload {} does not exist any more", spec.vmid))
                        })?;
                        let changes = spec.changes(&current);
                        if matches!(changes.first(), Some(Change::Replace(_))) {
                            return Err(Problem::new(format!(
                                "workload {} has changed since the plan was made, plan again",
                                spec.vmid
                            )));
                        }
                        context.change_workload(&spec, &current, &changes).await?
                    }
                };
                planned.set("id", Attr::text(done.id.to_string()));
                if *planned.get("node") == Attr::Unknown {
                    planned.set("node", Attr::text(done.node));
                }
            }
            Self::Setting => {
                let (setting, value) = read_setting(&planned)?;
                let answer = setting.put(context.client, &value).await?;
                planned.set("id", Attr::text(setting.to_string()));
                if *planned.get("recovery_key") == Attr::Unknown {
                    let key = recovery_key(&answer).map_or(Attr::Null, Attr::Text);
                    planned.set("recovery_key", key);
                }
            }
        }
        Ok(planned)
    }

    pub(super) async fn delete(self, context: Context<'_>, state: &Attrs) -> Outcome<()> {
        match self {
            Self::Workload => {
                if let Some(current) = find_workload(context.client, state).await? {
                    context.delete_workload(&current).await?;
                }
            }
            Self::Setting => {
                let (setting, _) = read_setting(state)?;
                if setting.read(context.client).await?.is_some() {
                    context.delete_setting(&setting).await?;
                }
            }
        }
        Ok(())
    }

    /// `id` is the number of a workload, or `kind/name` of a setting.
    pub(super) async fn import(self, client: &WhiteRClient, id: &str) -> Outcome<Attrs> {
        match self {
            Self::Workload => {
                let vmid = id
                    .parse()
                    .map_err(|_| Problem::new("the id of a workload to import is its number"))?;
                let current = client.workload(vmid).await?;
                Ok(describe(&current, &Attrs::default(), true))
            }
            Self::Setting => {
                let setting = id.split_once('/').and_then(|(kind, name)| {
                    let (kind, name) = (SettingKind::parse(kind)?, name.to_owned());
                    Some(SettingRef { kind, name })
                });
                let setting = setting.ok_or_else(|| {
                    Problem::new("the id of a setting to import is like networks/lab")
                })?;
                let current = setting.read(client).await?;
                let current =
                    current.ok_or_else(|| Problem::new(format!("{setting} does not exist")))?;
                let mut state = Attrs::default();
                state.set("id", Attr::text(id));
                state.set("kind", Attr::text(setting.kind.as_str()));
                let settings = setting.kind.settable(&current);
                state.set("settings", Attr::text(settings.to_string()));
                state.set("name", Attr::text(setting.name));
                Ok(state)
            }
        }
    }
}

fn is_same_json(one: Option<&str>, other: Option<&str>) -> bool {
    let parse = |text: Option<&str>| serde_json::from_str::<Value>(text?).ok();
    parse(one).is_some_and(|one| parse(other) == Some(one))
}

fn required<'a>(attrs: &'a Attrs, name: &'static str) -> Outcome<&'a str> {
    attrs
        .text(name)
        .ok_or_else(|| Problem::about(name, format!("{name} is missing")))
}

fn number<T: TryFrom<i64>>(attrs: &Attrs, name: &'static str) -> Outcome<T> {
    let value = match attrs.get(name) {
        Attr::Number(value) => whole(*value).and_then(|value| T::try_from(value).ok()),
        _ => None,
    };
    value.ok_or_else(|| Problem::about(name, format!("{name} is not a suitable whole number")))
}

fn truth(attrs: &Attrs, name: &str) -> Option<bool> {
    match attrs.get(name) {
        Attr::Bool(value) => Some(*value),
        _ => None,
    }
}

fn from_json<T: DeserializeOwned>(attrs: &Attrs, name: &'static str) -> Outcome<Option<T>> {
    let parse = |text: &str| {
        let mut json = serde_json::Deserializer::from_str(text);
        serde_path_to_error::deserialize(&mut json).map_err(|err| Problem {
            detail: "Use jsonencode({ ... }) with the fields that the documentation names."
                .to_owned(),
            ..Problem::about(name, format!("{name}: {err}"))
        })
    };
    attrs.text(name).map(parse).transpose()
}

fn read_spec(attrs: &Attrs) -> Outcome<WorkloadSpec> {
    let text = |name| attrs.text(name).map(str::to_owned);
    let kind = Value::from(required(attrs, "kind")?);
    let spec = WorkloadSpec {
        vmid: number(attrs, "vmid")?,
        project_id: required(attrs, "project_id")?.to_owned(),
        name: required(attrs, "name")?.to_owned(),
        kind: serde_json::from_value(kind)
            .map_err(|_| Problem::about("kind", "kind is kvm_vm, lxc_ct, or oci_compose"))?,
        node: text("node"),
        vcpus: number(attrs, "vcpus")?,
        memory_mib: number(attrs, "memory_mib")?,
        ip_address: text("ip_address"),
        tailscale_dns: text("tailscale_dns"),
        shielded_vtpm: truth(attrs, "shielded_vtpm"),
        running: truth(attrs, "running"),
        vm: from_json(attrs, "vm")?,
        container: from_json(attrs, "container")?,
        stack: from_json(attrs, "stack")?,
        firewall: from_json(attrs, "firewall")?,
        labels: from_json(attrs, "labels")?,
        provisioning: from_json(attrs, "provisioning")?,
    };
    spec.validate().map_err(Problem::new)?;
    Ok(spec)
}

fn read_setting(attrs: &Attrs) -> Outcome<(SettingRef, Value)> {
    let kind = SettingKind::parse(required(attrs, "kind")?).ok_or_else(|| {
        let known = SettingKind::ALL.map(SettingKind::as_str).join(", ");
        Problem::about("kind", format!("kind is one of {known}"))
    })?;
    let name = required(attrs, "name")?.to_owned();
    let settings = from_json(attrs, "settings")?.unwrap_or_default();
    kind.validate(&settings)
        .map_err(|err| Problem::about("settings", err))?;
    Ok((SettingRef { kind, name }, settings))
}

/// The number of a workload can belong to another one meanwhile, but its id cannot.
async fn find_workload(client: &WhiteRClient, state: &Attrs) -> Outcome<Option<Workload>> {
    let vmid = number(state, "vmid")?;
    match client.workload(vmid).await {
        Ok(workload) => {
            let id = workload.id.to_string();
            Ok((state.text("id") == Some(id.as_str())).then_some(workload))
        }
        Err(err) if err.is_not_found() => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// State of a workload. What nobody has set is only told if `everything` is asked for.
fn describe(current: &Workload, state: &Attrs, everything: bool) -> Attrs {
    let now = WorkloadSpec::from(current);
    let mut new = state.clone();
    new.set("id", Attr::text(current.id.to_string()));
    new.set("vmid", Attr::number(now.vmid));
    new.set("project_id", Attr::text(now.project_id.as_str()));
    new.set("name", Attr::text(now.name.as_str()));
    new.set("kind", to_attr(&now.kind));
    new.set("node", Attr::text(current.node.as_str()));
    new.set("vcpus", Attr::number(now.vcpus));
    new.set("memory_mib", to_attr(&now.memory_mib));

    let is_set = |name: &str| everything || *state.get(name) != Attr::Null;
    for (name, value) in [
        ("ip_address", to_attr(&now.ip_address)),
        ("tailscale_dns", to_attr(&now.tailscale_dns)),
        ("shielded_vtpm", to_attr(&now.shielded_vtpm)),
        ("running", to_attr(&now.running)),
    ] {
        // An isolated workload should still run as far as Terraform is concerned.
        if is_set(name) && !(name == "running" && current.status == WorkloadStatus::Isolated) {
            new.set(name, value);
        }
    }

    // The text stays as it was written while it still describes what there is.
    let as_written = |change: &dyn Fn(&mut WorkloadSpec) -> Outcome<()>| {
        let mut spec = now.clone();
        change(&mut spec).is_ok() && spec.changes(current).is_empty()
    };
    let sections = [
        (
            "vm",
            as_written(&|spec| from_json(state, "vm").map(|vm| spec.vm = vm)),
            now.vm.as_ref().map(to_json),
        ),
        (
            "container",
            as_written(&|spec| from_json(state, "container").map(|c| spec.container = c)),
            now.container.as_ref().map(to_json),
        ),
        (
            "stack",
            as_written(&|spec| from_json(state, "stack").map(|stack| spec.stack = stack)),
            now.stack.as_ref().map(to_json),
        ),
        (
            "firewall",
            as_written(&|spec| from_json(state, "firewall").map(|f| spec.firewall = f)),
            now.firewall.as_ref().map(to_json),
        ),
        (
            "labels",
            as_written(&|spec| from_json(state, "labels").map(|l| spec.labels = l)),
            now.labels.as_ref().map(to_json),
        ),
    ];
    for (name, is_as_written, value) in sections {
        if everything || (is_set(name) && !is_as_written) {
            new.set(name, value.unwrap_or_default());
        }
    }
    new
}

fn to_attr<T: Serialize>(value: &T) -> Attr {
    match serde_json::to_value(value) {
        Ok(Value::Bool(value)) => Attr::Bool(value),
        Ok(Value::String(value)) => Attr::Text(value),
        Ok(Value::Number(value)) => value.as_f64().map_or(Attr::Null, Attr::Number),
        _ => Attr::Null,
    }
}

fn to_json<T: Serialize>(value: &T) -> Attr {
    serde_json::to_string(value).map_or(Attr::Null, Attr::Text)
}

/// Reads anything the API offers.
pub(super) async fn query(client: &WhiteRClient, config: &Attrs) -> Outcome<Attrs> {
    let path = required(config, "path")?;
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return Err(Problem::about("path", "path is empty"));
    }
    let answer = client
        .call(&ApiRequest::get(&parts).on(config.text("node")))
        .await?;
    let mut state = config.clone();
    state.set("result", Attr::text(answer.to_string()));
    Ok(state)
}
