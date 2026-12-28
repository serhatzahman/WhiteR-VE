//! What the tools do.

use serde_json::{Map, Value};
use whiter_client::{
    ApiRequest, ClientError, ConnectionOptions, Consent, Guarded, Method, OpenRequests,
    WhiteRClient,
};
use whiter_core::{HistoryPoint, HistoryRange, HistoryView, Workload, condense};
use whiter_iac::{Context, Document, IacError, Plan};

use crate::Mode;
use crate::tools::{Action, Arguments, Effect, RESOURCES, TOOLS, Tool};

/// Longer answers only push everything else out of the memory of a model.
const MAX_ANSWER: usize = 60_000;
const MAX_TARGET: usize = 200;
const UNAUTHORIZED: u16 = 401;

pub struct Toolbox {
    pub connection: ConnectionOptions,
    pub mode: Mode,
    pub consent: Consent,
    pub open_requests: OpenRequests,
}

/// Why a tool has failed.
struct Failure(String);

impl From<ClientError> for Failure {
    fn from(err: ClientError) -> Self {
        let hint = match &err {
            ClientError::Rejected {
                status: UNAUTHORIZED,
                ..
            } => ". The user has to log in with `whiterctl login`, or give a new token",
            ClientError::NotApproved { .. } => {
                ". Tell the user, and call the tool again once somebody else has approved it"
            }
            _ => "",
        };
        Self(format!("{err}{hint}"))
    }
}

impl From<IacError> for Failure {
    fn from(err: IacError) -> Self {
        match err {
            IacError::Step { what, source } => {
                let Self(reason) = source.into();
                Self(format!("{what}: {reason}"))
            }
            other => Self(other.to_string()),
        }
    }
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self(reason)
    }
}

/// What a call is about, for the audit log.
fn target(arguments: &Map<String, Value>) -> Option<String> {
    let named = |name: &str| {
        let text = match arguments.get(name)? {
            Value::String(text) => text.clone(),
            Value::Null => return None,
            other => other.to_string(),
        };
        Some(format!("{name}:{text}"))
    };
    let names = [
        "app",
        "vmid",
        "vmids",
        "repository",
        "workload",
        "snapshot",
        "plan",
        "node",
        "kind",
        "target",
    ];
    let words: Vec<String> = names.into_iter().filter_map(named).collect();
    let plain = words.join(" ").replace(char::is_control, " ");
    let short: String = plain.chars().take(MAX_TARGET).collect();
    // Bytes count there.
    let end = short.floor_char_boundary(MAX_TARGET);
    Some(short[..end].to_owned()).filter(|text| !text.is_empty())
}

fn shorten(mut text: String) -> String {
    if text.len() > MAX_ANSWER {
        let total = text.len();
        text.truncate(text.floor_char_boundary(MAX_ANSWER));
        text += &format!("\n[cut off here, there are {total} bytes. Ask for less.]");
    }
    text
}

impl Toolbox {
    pub fn tools(&self) -> impl Iterator<Item = &'static Tool> {
        let mode = self.mode;
        TOOLS
            .iter()
            .filter(move |tool| mode == Mode::Operator || tool.effect == Effect::Reads)
    }

    /// Returns what the model gets to read, or why it did not work.
    pub async fn call(
        &self,
        tool: &Tool,
        arguments: &Map<String, Value>,
        notify: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<String, String> {
        let checked = tool.read(arguments)?;
        let result = async {
            // Each time, because the token may be new or another address may be better by now.
            let client = self.connection.clone().connect().await?.via_mcp();
            let client = client.with_open_requests(self.open_requests.clone());
            // Nothing happens that is not in the audit log.
            let mut note = Map::from_iter([("tool".to_owned(), Value::from(tool.name))]);
            if let Some(target) = target(arguments) {
                note.insert("target".to_owned(), Value::from(target));
            }
            let request = ApiRequest::new(Method::POST, &["audit", "tool-calls"]);
            client.call(&request.body(Value::Object(note))).await?;
            let context = Context {
                client: &client,
                consent: self.consent,
                notify,
            };
            run(context, tool.action, checked).await
        };
        match result.await {
            Ok(Value::Null) => Ok("Done.".to_owned()),
            Ok(Value::String(text)) => Ok(shorten(text)),
            Ok(answer) => Ok(shorten(answer.to_string())),
            Err(Failure(reason)) => Err(reason),
        }
    }
}

fn on(vmid: u32, method: Method, rest: &[&str]) -> ApiRequest {
    let vmid = vmid.to_string();
    let path = ["workloads", &vmid].into_iter().chain(rest.iter().copied());
    ApiRequest::new(method, &path.collect::<Vec<_>>())
}

fn done(sentence: String) -> Value {
    Value::from(sentence)
}

async fn run(
    context: Context<'_>,
    action: Action,
    arguments: Arguments<'_>,
) -> Result<Value, Failure> {
    let client = context.client;
    let get = |path: &[&str]| ApiRequest::get(path).on(arguments.text("node"));
    let answer = match action {
        Action::ClusterStatus => status(client).await?,
        Action::HostHealth => client.call(&get(&["host", "health"])).await?,
        Action::ListWorkloads => list_workloads(client, arguments).await?,
        Action::GetWorkload => {
            client
                .call(&on(arguments.vmid()?, Method::GET, &[]))
                .await?
        }
        Action::WorkloadUsage => {
            let request = on(arguments.vmid()?, Method::GET, &["usage"]);
            client.call(&request).await?
        }
        Action::History => history(client, arguments).await?,
        Action::ListSnapshots => {
            let request = on(arguments.vmid()?, Method::GET, &["snapshots"]);
            client.call(&request).await?
        }
        Action::ReadLogs => {
            let lines = arguments.number("lines").unwrap_or(100);
            let mut request =
                on(arguments.vmid()?, Method::GET, &["logs"]).query("lines", lines.to_string());
            if let Some(service) = arguments.text("service") {
                request = request.query("service", service);
            }
            let answer = client.call(&request).await?;
            answer.get("log").cloned().unwrap_or_default()
        }
        Action::ListResources => {
            let kind = arguments.need_text("kind")?;
            let known = RESOURCES.iter().find(|(name, _)| *name == kind);
            let (_, path) = known.ok_or_else(|| format!("there are no {kind}"))?;
            client.call(&get(path)).await?
        }
        Action::ListTasks => client.call(&get(&["tasks"])).await?,
        Action::ListApps => list_apps(client, arguments).await?,
        Action::InstallApp => {
            let mut body = Map::new();
            for (name, field) in [
                ("project", "project_id"),
                ("pool", "pool"),
                ("settings", "values"),
                ("vmid", "vmid"),
                ("name", "name"),
                ("disk_gib", "disk_gib"),
            ] {
                if let Some(value) = arguments.get(name) {
                    body.insert(field.to_owned(), value.clone());
                }
            }
            let path = ["apps", arguments.need_text("app")?, "install"];
            let request = ApiRequest::new(Method::POST, &path).body(Value::Object(body));
            let created: Workload = serde_json::from_value(context.run(&request).await?)
                .map_err(|err| Failure(format!("unexpected answer: {err}")))?;
            in_short(&created)
        }
        Action::SetLabels => {
            let vmid = arguments.vmid()?;
            let mut labels = client.workload(vmid).await?.labels;
            if let Some(tags) = arguments.get("tags").and_then(Value::as_array) {
                let tags = tags.iter().filter_map(Value::as_str);
                labels.tags = tags.map(str::to_owned).collect();
            }
            if let Some(notes) = arguments.text("notes") {
                labels.notes = notes.to_owned();
            }
            client.set_labels(vmid, &labels).await?;
            done(format!("Workload {vmid} has new tags and notes."))
        }
        Action::CheckForUpdates => {
            let request = on(arguments.vmid()?, Method::POST, &["update", "check"]);
            client.call(&request).await?
        }
        Action::UpdateStack => {
            let vmid = arguments.vmid()?;
            context.run(&on(vmid, Method::POST, &["update"])).await?;
            done(format!("Workload {vmid} has the newest images."))
        }
        Action::NetworkFlows => {
            let limit = arguments.number("limit").unwrap_or(50);
            let mut request = get(&["network", "flows"]).query("limit", limit.to_string());
            if let Some(vmid) = arguments.number("vmid") {
                request = request.query("vmid", vmid.to_string());
            }
            client.call(&request).await?
        }
        Action::ReadAuditLog => {
            let limit = arguments.number("limit").unwrap_or(50);
            let request = get(&["audit"]).query("limit", limit.to_string());
            client.call(&request).await?
        }
        Action::ListBackups => {
            let name = arguments.need_text("repository")?;
            client
                .call(&get(&["backup", "repositories", name, "backups"]))
                .await?
        }
        Action::ListBackupFiles => {
            let mut request = ApiRequest::get(&backup(client, arguments, "files").await?);
            for name in ["disk", "volume", "path"] {
                if let Some(value) = arguments.text(name) {
                    request = request.query(name, value);
                }
            }
            client.call(&request).await?
        }
        Action::PlanStatus => {
            let plan = arguments.need_text("plan")?;
            client
                .call(&get(&["backup", "plans", plan, "status"]))
                .await?
        }
        Action::ExportDescription => export(client, arguments).await?,
        Action::PlanChanges => {
            let document = Document::parse(arguments.need_text("description")?)?;
            Plan::new(client, &document).await?.summary()
        }
        Action::ApplyChanges => apply(context, arguments).await?,
        Action::StartWorkload => {
            let vmid = arguments.vmid()?;
            context.run(&on(vmid, Method::POST, &["start"])).await?;
            done(format!("Workload {vmid} runs."))
        }
        Action::StopWorkload => {
            let workload = client.workload(arguments.vmid()?).await?;
            let guarded = Guarded::stop(&workload, arguments.is_set("force"));
            context.run_guarded(&guarded).await?;
            done(format!("Workload {} is stopped.", workload.vmid))
        }
        Action::IsolateWorkload => {
            let workload = client.workload(arguments.vmid()?).await?;
            context.run_guarded(&Guarded::isolate(&workload)).await?;
            done(format!("Workload {} is isolated.", workload.vmid))
        }
        Action::UnisolateWorkload => {
            let vmid = arguments.vmid()?;
            context.run(&on(vmid, Method::POST, &["unisolate"])).await?;
            done(format!(
                "Workload {vmid} is not isolated any more, and stopped."
            ))
        }
        Action::DeleteWorkload => {
            let workload = client.workload(arguments.vmid()?).await?;
            let name = arguments.need_text("name")?;
            if workload.name != name {
                let reason = format!("workload {} is called {}", workload.vmid, workload.name);
                return Err(Failure(format!("{reason}, not {name}")));
            }
            context.delete_workload(&workload).await?;
            done(format!("Workload {} ({name}) is deleted.", workload.vmid))
        }
        Action::MigrateWorkload => {
            let (vmid, to) = (arguments.vmid()?, arguments.need_text("to")?);
            let body = Value::from_iter([
                ("to", Value::from(to)),
                (
                    "allow_restart",
                    Value::from(arguments.is_set("allow_restart")),
                ),
            ]);
            let request = on(vmid, Method::POST, &["migrate"]).body(body);
            context.run(&request).await?;
            done(format!("Workload {vmid} is on {to}."))
        }
        Action::SetMaintenance => {
            let (node, enabled) = (arguments.need_text("node")?, arguments.is_set("enabled"));
            client.set_maintenance(node, enabled).await?;
            done(match enabled {
                true => format!("{node} is being emptied. See cluster_status."),
                false => format!("{node} is used again."),
            })
        }
        Action::TakeSnapshot => {
            let body = Value::from_iter([
                ("name", Value::from(arguments.text("snapshot"))),
                (
                    "description",
                    Value::from(arguments.text("about").unwrap_or_default()),
                ),
            ]);
            let request = on(arguments.vmid()?, Method::POST, &["snapshots"]).body(body);
            context.run(&request).await?
        }
        Action::CloneWorkload => {
            let mut body = Map::new();
            for (name, field) in [
                ("new_vmid", "vmid"),
                ("name", "name"),
                ("snapshot", "snapshot"),
                ("start", "auto_start"),
            ] {
                if let Some(value) = arguments.get(name) {
                    body.insert(field.to_owned(), value.clone());
                }
            }
            let request = on(arguments.vmid()?, Method::POST, &["clone"]);
            let created = context.run(&request.body(Value::Object(body))).await?;
            let created: Workload = serde_json::from_value(created)
                .map_err(|err| Failure(format!("unexpected answer: {err}")))?;
            in_short(&created)
        }
        Action::GrowDisk => {
            let vmid = arguments.vmid()?;
            let size = arguments.get("size_gib").cloned().unwrap_or_default();
            let workload = client.workload(vmid).await?;
            let disk = arguments.text("disk").or(workload.sole_disk());
            let disk = disk.ok_or_else(|| {
                "there are several disks, whose ids get_workload shows".to_owned()
            })?;
            let body = Value::from_iter([("size_gib", size.clone())]);
            let request = on(vmid, Method::PUT, &["disks", disk, "size"]).body(body);
            context.run(&request).await?;
            done(format!("{disk} of workload {vmid} has {size} GiB."))
        }
        Action::RestoreSnapshot => {
            let workload = client.workload(arguments.vmid()?).await?;
            let name = arguments.need_text("snapshot")?;
            let guarded = Guarded::restore_snapshot(&workload, name);
            context.run_guarded(&guarded).await?;
            done(format!("Workload {} is back at {name}.", workload.vmid))
        }
        Action::DeleteSnapshot => {
            let workload = client.workload(arguments.vmid()?).await?;
            let name = arguments.need_text("snapshot")?;
            let guarded = Guarded::delete_snapshot(&workload, name);
            context.run_guarded(&guarded).await?;
            done(format!("Snapshot {name} is deleted."))
        }
        Action::BackUpWorkload => {
            let body = Value::from_iter([("repository", arguments.need_text("repository")?)]);
            let request = on(arguments.vmid()?, Method::POST, &["backup"]).body(body);
            context.run(&request).await?
        }
        Action::RunBackupPlan => {
            let plan = arguments.need_text("plan")?;
            let request = ApiRequest::new(Method::POST, &["backup", "plans", plan, "run"]);
            context.run(&request).await?;
            done(format!("{plan} runs. See backup_plan_status."))
        }
        Action::CheckBackup => {
            let path = backup(client, arguments, "check").await?;
            context.run(&ApiRequest::new(Method::POST, &path)).await?;
            done("The backup is complete and undamaged.".to_owned())
        }
        Action::TestBackup => {
            let path = backup(client, arguments, "test").await?;
            let wait = arguments.number("wait_secs").unwrap_or(180);
            let body = Value::from_iter([("wait_secs", wait)]);
            context
                .run(&ApiRequest::new(Method::POST, &path).body(body))
                .await?
        }
        Action::RestoreBackup => {
            let vmid = arguments.vmid()?;
            let path = backup(client, arguments, "restore").await?;
            let mut body = Map::new();
            for (name, field) in [
                ("vmid", "vmid"),
                ("name", "name"),
                ("project", "project_id"),
                ("as_copy", "as_copy"),
                ("start", "start"),
                ("instant", "instant"),
                ("pools", "pools"),
                ("networks", "networks"),
            ] {
                if let Some(value) = arguments.get(name) {
                    body.insert(field.to_owned(), value.clone());
                }
            }
            let request = ApiRequest::new(Method::POST, &path).body(Value::Object(body));
            context.run(&request).await?;
            done(match arguments.is_set("instant") {
                true => format!("Workload {vmid} runs from its backup."),
                false => format!("Workload {vmid} is restored."),
            })
        }
        Action::SettleWorkload => {
            let vmid = arguments.vmid()?;
            context.run(&on(vmid, Method::POST, &["settle"])).await?;
            done(format!(
                "Workload {vmid} does not need its backup any more."
            ))
        }
        Action::Benchmark => {
            let (kind, target) = (arguments.need_text("kind")?, arguments.need_text("target")?);
            let field = if kind == "disk" { "pool" } else { "to" };
            let request = ApiRequest::new(Method::POST, &["host", "benchmarks", kind])
                .on(arguments.text("node"))
                .body(Value::from_iter([(field, target)]));
            context.run(&request).await?
        }
    };
    Ok(answer)
}

async fn history(client: &WhiteRClient, arguments: Arguments<'_>) -> Result<Value, Failure> {
    let wanted = arguments.text("range").unwrap_or("day");
    let mut ranges = HistoryRange::ALL.into_iter();
    let range = ranges.find(|range| range.as_str() == wanted);
    let range = range.ok_or_else(|| format!("there is no range {wanted}"))?;
    let view = match arguments.number("vmid") {
        Some(_) => client.workload_history(arguments.vmid()?, range).await?,
        None => {
            let node = arguments.text("node");
            if let Some(pool) = arguments.text("pool") {
                let view = client.pool_history(node, pool, range).await?;
                return Ok(Value::from(stored_in_lines(view)));
            }
            client.host_history(node, range).await?
        }
    };
    Ok(Value::from(in_lines(view)))
}

/// Points for about every fiftieth of the time, which is enough to see what has happened.
fn thin_out(view: HistoryView) -> Vec<HistoryPoint> {
    /// Between these, a time is easy to read.
    const STEPS: [u64; 6] = [120, 1800, 14_400, 43_200, 604_800, u64::MAX];
    let least = view.until.saturating_sub(view.since) / 60;
    let mut steps = STEPS.into_iter();
    let step = steps.find(|step| *step >= least).unwrap_or(least);
    condense(view.points, step.max(view.step_secs))
}

fn time(point: &HistoryPoint) -> String {
    let at = i64::try_from(point.at).unwrap_or_default();
    let at = chrono::DateTime::from_timestamp(at, 0).unwrap_or_default();
    at.format("%Y-%m-%dT%H:%M").to_string()
}

fn stored_in_lines(view: HistoryView) -> String {
    let mut text = "time_utc,used_gib\n".to_owned();
    for point in thin_out(view) {
        let used = point.storage_gib;
        let used = used.map_or_else(String::new, |used| format!("{used:.1}"));
        text += &format!("{},{used}\n", time(&point));
    }
    text
}

fn in_lines(view: HistoryView) -> String {
    let mut text =
        "time_utc,cpu,cpu_peak,memory_mib,disk_read,disk_written,received,sent,watts\n".to_owned();
    for point in thin_out(view) {
        text += &time(&point);
        for value in [
            point.cpu_pct,
            point.cpu_max_pct,
            point.memory_mib,
            point.disk_read,
            point.disk_written,
            point.net_received,
            point.net_sent,
            point.watts,
        ] {
            text.push(',');
            text += &value.map_or_else(String::new, |value| format!("{value:.0}"));
        }
        text.push('\n');
    }
    text
}

/// The applications without their Compose files, which would only take up space.
async fn list_apps(client: &WhiteRClient, arguments: Arguments<'_>) -> Result<Value, Failure> {
    let mut answer = client.call(&ApiRequest::get(&["apps"])).await?;
    if let Some(apps) = answer.as_array_mut() {
        if let Some(wanted) = arguments.text("app") {
            apps.retain(|app| app.get("id").and_then(Value::as_str) == Some(wanted));
        }
        for app in apps.iter_mut().filter_map(Value::as_object_mut) {
            app.remove("compose");
            app.remove("links");
        }
    }
    Ok(answer)
}

async fn status(client: &WhiteRClient) -> Result<Value, Failure> {
    match client.call(&ApiRequest::get(&["cluster"])).await {
        // Only administrators see all of it.
        Err(ClientError::Rejected { status: 403, .. }) => {
            let nodes = client.call(&ApiRequest::get(&["nodes"])).await?;
            Ok(Value::from_iter([("nodes", nodes)]))
        }
        other => Ok(other?),
    }
}

/// What somebody needs to choose one of many.
fn in_short(workload: &Workload) -> Value {
    let Ok(Value::Object(mut fields)) = serde_json::to_value(workload) else {
        return Value::from(workload.vmid);
    };
    let known = [
        "vmid",
        "name",
        "kind",
        "status",
        "node",
        "project_id",
        "vcpus",
        "memory",
        "labels",
    ];
    fields.retain(|name, _| known.contains(&name.as_str()));
    Value::Object(fields)
}

async fn list_workloads(client: &WhiteRClient, arguments: Arguments<'_>) -> Result<Value, Failure> {
    let mut found = Vec::new();
    for workload in client.list_workloads().await? {
        let has = |tag: &str| workload.labels.tags.contains(tag);
        if !arguments.text("tag").is_none_or(has) {
            continue;
        }
        let short = in_short(&workload);
        let fits = |name: &str, wanted: Option<&str>| {
            wanted.is_none_or(|wanted| short.get(name).and_then(Value::as_str) == Some(wanted))
        };
        if fits("project_id", arguments.text("project")) && fits("status", arguments.text("status"))
        {
            found.push(short);
        }
    }
    Ok(Value::from(found))
}

/// Path of something that a backup can do.
async fn backup(
    client: &WhiteRClient,
    arguments: Arguments<'_>,
    rest: &str,
) -> Result<Vec<String>, Failure> {
    let repository = arguments.need_text("repository")?;
    let workload = arguments.need_text("workload")?;
    let found = client.find_backup(repository, workload, arguments.text("point"));
    Ok(found.await?.path(rest))
}

async fn export(client: &WhiteRClient, arguments: Arguments<'_>) -> Result<Value, Failure> {
    let mut workloads = Vec::new();
    let vmids = arguments.get("vmids").and_then(Value::as_array);
    for vmid in vmids.into_iter().flatten().filter_map(Value::as_u64) {
        let vmid = u32::try_from(vmid).map_err(|err| err.to_string())?;
        workloads.push(client.workload(vmid).await?);
    }
    let description = Document::describe(&workloads)?;
    let text = serde_yaml_ng::to_string(&description).map_err(|err| err.to_string())?;
    Ok(Value::from(text))
}

async fn apply(context: Context<'_>, arguments: Arguments<'_>) -> Result<Value, Failure> {
    let document = Document::parse(arguments.need_text("description")?)?;
    let plan = Plan::new(context.client, &document).await?;
    // Whoever has the key can read all backups. It is shown once, and must not end up in the
    // conversation with a model.
    if let Some(step) = plan.steps.iter().find(|step| step.reveals_key()) {
        return Err(Failure(format!(
            "{}: a person has to create it with `whiterctl apply` or in the application, because \
             its recovery key is shown only once. Nothing was changed",
            step.what
        )));
    }
    let allow_data_loss = arguments.is_set("allow_data_loss");
    whiter_iac::apply(context, &plan, allow_data_loss, |_, _| {}).await?;
    Ok(Value::from_iter([("done", plan.summary())]))
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn the_audit_log_gets_a_plain_target() {
        let long = "\u{fc}".repeat(300);
        for (text, expected) in [
            (r#"{"vmid":12,"force":true}"#.to_owned(), Some("vmid:12")),
            (
                r#"{"repository":"a\nb"}"#.to_owned(),
                Some("repository:a b"),
            ),
            (r#"{"description":"x"}"#.to_owned(), None),
            ("{}".to_owned(), None),
        ] {
            let arguments = serde_json::from_str(&text).unwrap_or_default();
            assert_eq!(target(&arguments).as_deref(), expected, "{text}");
        }
        let arguments = Map::from_iter([("plan".to_owned(), Value::from(long))]);
        assert!(target(&arguments).is_some_and(|text| text.len() <= MAX_TARGET));
    }

    #[test]
    fn the_past_is_short() {
        for range in HistoryRange::ALL {
            let (step, until) = (range.step_secs(), 1_800_000_000);
            let since = until - range.secs();
            let times = (since..until).step_by(usize::try_from(step).unwrap_or(1));
            let points = times.map(|at| HistoryPoint::new(at, 5.0, 100, None, None));
            let view = HistoryView {
                range,
                step_secs: step,
                since,
                until,
                points: points.collect(),
            };
            let text = in_lines(view);
            let lines: Vec<&str> = text.lines().collect();
            assert!((25..=65).contains(&lines.len()), "{}", lines.len());
            let line = lines.get(1).copied().unwrap_or_default();
            assert!(line.ends_with(",5,5,100,,,,,"), "{line}");
        }
    }

    #[test]
    fn long_answers_are_cut() {
        assert_eq!(shorten("short".to_owned()), "short");
        let text = shorten("\u{20ac}".repeat(MAX_ANSWER));
        assert!(text.len() < MAX_ANSWER + 100 && text.ends_with("Ask for less.]"));
    }
}
