//! Looking after a host and what it keeps: its health, the disks of its pools, what was deleted,
//! how well workloads are protected, the backups of computers, and where the logs go.

use iced::widget::column;
use serde_json::Value;
use whiter_client::{
    ApiRequest, Finding, Method, NetworkFolder, PoolDisk, PoolGroup, Protected, RecoveryRun,
    RollingPlan,
};
use whiter_core::WebAccess;

use super::settings::{list, nothing, trash};
use crate::app::{App, Message};
use crate::data::{Computer, DeletedWorkload, DiskPool, RecoveryPlan, Topic};
use crate::dialogs::Dialog;
use crate::form::object;
use crate::icons::Icon;
use crate::say;
use crate::ui::{Kind, Tone, Ui, View, local_time};
use crate::work::{Call, Operation};

/// More than these, and the list hides what matters.
const SHOWN: usize = 12;

/// The name of a finding, and what to do about it.
fn finding_texts(ui: Ui<'_>, name: &str) -> (String, String) {
    let advice = |about: String, advice: String| (about, advice);
    match name {
        "pool_state" => advice(
            say!(ui, "checkup-pool-state"),
            say!(ui, "checkup-pool-state-advice"),
        ),
        "pool_redundancy" => advice(
            say!(ui, "checkup-pool-redundancy"),
            say!(ui, "checkup-pool-redundancy-advice"),
        ),
        "pool_monthly_check" => advice(
            say!(ui, "checkup-pool-monthly-check"),
            say!(ui, "checkup-pool-monthly-check-advice"),
        ),
        "pool_checked" => advice(
            say!(ui, "checkup-pool-checked"),
            say!(ui, "checkup-pool-checked-advice"),
        ),
        "disk_health" => advice(
            say!(ui, "checkup-disk-health"),
            say!(ui, "checkup-disk-health-advice"),
        ),
        "disk_temperature" => advice(
            say!(ui, "checkup-disk-temperature"),
            say!(ui, "checkup-disk-temperature-advice"),
        ),
        "first_password" => advice(
            say!(ui, "checkup-first-password"),
            say!(ui, "checkup-first-password-advice"),
        ),
        "second_factor" => advice(
            say!(ui, "checkup-second-factor"),
            say!(ui, "checkup-second-factor-advice"),
        ),
        "backup_plan" => advice(
            say!(ui, "checkup-backup-plan"),
            say!(ui, "checkup-backup-plan-advice"),
        ),
        "backup_coverage" => advice(
            say!(ui, "checkup-backup-coverage"),
            say!(ui, "checkup-backup-coverage-advice"),
        ),
        "backup_elsewhere" => advice(
            say!(ui, "checkup-backup-elsewhere"),
            say!(ui, "checkup-backup-elsewhere-advice"),
        ),
        "backup_recent" => advice(
            say!(ui, "checkup-backup-recent"),
            say!(ui, "checkup-backup-recent-advice"),
        ),
        "storage_online" => advice(
            say!(ui, "checkup-storage-online"),
            say!(ui, "checkup-storage-online-advice"),
        ),
        "storage_space" => advice(
            say!(ui, "checkup-storage-space"),
            say!(ui, "checkup-storage-space-advice"),
        ),
        "system_updates" => advice(
            say!(ui, "checkup-system-updates"),
            say!(ui, "checkup-system-updates-advice"),
        ),
        "mail" => advice(say!(ui, "checkup-mail"), say!(ui, "checkup-mail-advice")),
        "ups" => advice(say!(ui, "checkup-ups"), say!(ui, "checkup-ups-advice")),
        "web_access" => advice(
            say!(ui, "checkup-web-access"),
            say!(ui, "checkup-web-access-advice"),
        ),
        "update" => advice(
            say!(ui, "checkup-update"),
            say!(ui, "checkup-update-advice"),
        ),
        "virtualization" => advice(
            say!(ui, "checkup-virtualization"),
            say!(ui, "checkup-virtualization-advice"),
        ),
        // A newer server knows more than this application.
        other => (other.replace('_', " "), String::new()),
    }
}

/// What a finding has measured, with its unit.
fn measured(ui: Ui<'_>, finding: &Finding) -> Option<String> {
    let value = finding.value.as_deref()?;
    Some(match finding.name.as_str() {
        "pool_checked" => say!(ui, "checkup-value-days", value = value),
        "disk_health" => say!(ui, "checkup-value-points", value = value),
        "disk_temperature" => format!("{value} °C"),
        "backup_coverage" | "backup_elsewhere" | "backup_recent" => {
            say!(ui, "checkup-value-workloads", value = value)
        }
        "storage_space" => say!(ui, "checkup-value-full", value = value),
        "system_updates" => say!(ui, "checkup-value-updates", value = value),
        _ => value.to_owned(),
    })
}

fn view_finding<'a>(ui: Ui<'a>, finding: &Finding) -> View<'a> {
    let (about, advice) = finding_texts(ui, &finding.name);
    let name = match &finding.subject {
        Some(subject) => format!("{about}: {subject}"),
        None => about,
    };
    let (icon, tone, state) = match finding.status.as_str() {
        "fail" => (Icon::ShieldAlert, Tone::Err, say!(ui, "checkup-fail")),
        "warn" => (Icon::TriangleAlert, Tone::Warn, say!(ui, "checkup-warn")),
        _ => (Icon::Info, Tone::Neutral, say!(ui, "checkup-hint")),
    };
    let detail: Vec<String> = measured(ui, finding)
        .into_iter()
        .chain(Some(advice).filter(|advice| !advice.is_empty()))
        .collect();
    let right = vec![ui.badge(state, tone)];
    ui.entry(icon, tone, name, detail.join(". "), right)
}

/// Whether the chosen host is set up well, and a file for whoever helps.
pub fn view_checkup(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.checkup;
    let bundle = Message::Ask(Dialog::SupportBundle);
    let bundle = ui.secondary(Icon::Download, say!(ui, "support-bundle"), bundle);
    let Some(known) = &slot.value else {
        let empty = (Icon::Loader, say!(ui, "loading"));
        let content = list(ui, slot.error.as_ref(), Vec::new(), empty);
        return ui.section(say!(ui, "checkup"), bundle, content).into();
    };
    let mut open: Vec<&Finding> = known.findings.iter().filter(|one| one.is_open()).collect();
    open.sort_by_key(|one| one.rank());
    let tone = match known.score {
        90.. => Tone::Ok,
        60.. => Tone::Warn,
        _ => Tone::Err,
    };
    let fine = known.findings.len() - open.len();
    let setup = say!(
        ui,
        "checkup-setup",
        done = known.setup_done,
        total = known.setup_total
    );
    let detail = format!("{setup}. {}", say!(ui, "checkup-fine", count = fine));
    let score = say!(ui, "checkup-points", score = known.score);
    let mut entries = vec![ui.entry(Icon::ClipboardCheck, tone, score, detail, Vec::new())];
    entries.extend(open.into_iter().map(|finding| view_finding(ui, finding)));
    ui.section(say!(ui, "checkup"), bundle, ui.list(entries))
        .into()
}

/// Something that is done to a pool of the chosen host.
fn on_pool(
    app: &App,
    pool: &str,
    method: Method,
    verb: &str,
    body: Value,
    title: String,
) -> Message {
    let request = ApiRequest::new(method, &["host", "pools", pool, verb]).body(body);
    let call = Call::Plain(request.on(app.host.as_deref()));
    let operation = Operation::new(format!("{title}: {pool}"), call);
    Message::Run(operation.outdates(&[Topic::HostPools, Topic::Checkup]))
}

fn scan_of(ui: Ui<'_>, pool: &DiskPool) -> String {
    let Some(scan) = &pool.scan else {
        return say!(ui, "pool-scan-never");
    };
    let kind = if scan.kind == "resilver" {
        say!(ui, "pool-scan-copy")
    } else {
        say!(ui, "pool-scan-check")
    };
    if scan.running {
        let done = ui.percent(scan.percent.unwrap_or(0.0));
        return say!(ui, "pool-scan-running", kind = kind, done = done);
    }
    let ended = scan
        .finished
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0));
    let time = ended.map_or_else(String::new, |time| local_time(&time.to_rfc3339()));
    match scan.errors.unwrap_or(0) {
        0 => say!(ui, "pool-scan-done", kind = kind, time = time),
        count => say!(
            ui,
            "pool-scan-errors",
            kind = kind,
            time = time,
            count = count
        ),
    }
}

fn view_disk_pool<'a>(app: &'a App, pool: &'a DiskPool) -> View<'a> {
    let ui = app.ui();
    let (tone, state) = match (pool.is_well(), pool.is_safe()) {
        (false, _) => (Tone::Err, pool.state.clone()),
        (true, true) => (Tone::Ok, say!(ui, "pool-safe")),
        (true, false) => (Tone::Warn, say!(ui, "pool-single")),
    };
    let used = say!(
        ui,
        "pool-used",
        used = ui.bytes(pool.used_bytes),
        size = ui.bytes(pool.size_bytes)
    );
    let monthly = if pool.monthly_check {
        say!(ui, "pool-monthly-on")
    } else {
        say!(ui, "pool-monthly-off")
    };
    let mut detail = vec![used, monthly, scan_of(ui, pool)];
    if pool.system {
        detail.insert(0, say!(ui, "pool-system"));
    }
    if pool.data_errors {
        detail.push(say!(ui, "pool-data-lost"));
    }
    if !pool.problem.is_empty() {
        detail.push(pool.problem.clone());
    }
    let name = pool.name.as_str();
    let is_checking = pool
        .scan
        .as_ref()
        .is_some_and(|scan| scan.running && scan.kind == "scrub");
    let is_busy = pool.scan.as_ref().is_some_and(|scan| scan.running);
    let mut right = vec![ui.badge(state, tone)];
    if is_checking {
        let label = say!(ui, "pool-check-stop");
        let body = object([("stop", true.into())]);
        let stop = on_pool(app, name, Method::POST, "scrub", body, label.clone());
        right.push(ui.icon_button(Icon::X, label, Some(stop)));
    } else {
        let label = say!(ui, "pool-check-now");
        let body = object([("stop", false.into())]);
        let check = on_pool(app, name, Method::POST, "scrub", body, label.clone());
        right.push(ui.icon_button(Icon::Search, label, (!is_busy).then_some(check)));
    }
    let label = if pool.monthly_check {
        say!(ui, "pool-monthly-stop")
    } else {
        say!(ui, "pool-monthly-start")
    };
    let body = object([("monthly", (!pool.monthly_check).into())]);
    let monthly = on_pool(app, name, Method::PUT, "check", body, label.clone());
    right.push(ui.icon_button(Icon::Calendar, label, Some(monthly)));
    if pool.can_grow() {
        let mirror = Message::Ask(Dialog::PoolMirror(name.to_owned()));
        right.push(ui.icon_button(Icon::Plus, say!(ui, "pool-mirror"), Some(mirror)));
    }
    ui.entry(
        Icon::Database,
        tone,
        name.to_owned(),
        detail.join(", "),
        right,
    )
}

fn view_pool_disk<'a>(
    app: &'a App,
    pool: &'a DiskPool,
    group: &'a PoolGroup,
    disk: &'a PoolDisk,
) -> View<'a> {
    let ui = app.ui();
    let (tone, state) = if disk.is_well() {
        (Tone::Ok, say!(ui, "pool-disk-well"))
    } else if disk.state == "ONLINE" {
        (Tone::Warn, disk.state.clone())
    } else {
        (Tone::Err, disk.state.clone())
    };
    let model = if disk.model.is_empty() {
        say!(ui, "pool-disk-missing")
    } else {
        disk.model.clone()
    };
    let layout = match group.layout.as_str() {
        "disk" => say!(ui, "pool-layout-disk"),
        "mirror" => say!(ui, "pool-layout-mirror"),
        other => other.to_owned(),
    };
    let mut detail = vec![model];
    if disk.size_bytes > 0 {
        detail.push(ui.bytes(disk.size_bytes));
    }
    detail.push(layout);
    if group.role != "data" {
        detail.push(group.role.clone());
    }
    if disk.errors() > 0 {
        detail.push(say!(
            ui,
            "pool-disk-errors",
            read = disk.read_errors,
            write = disk.write_errors,
            checksum = disk.checksum_errors
        ));
    }
    if !disk.note.is_empty() {
        detail.push(disk.note.clone());
    }
    let ask = |dialog| Some(Message::Ask(dialog));
    let (pool, device) = (pool.name.clone(), disk.device.clone());
    let replace = ask(Dialog::PoolReplace(pool.clone(), device.clone()));
    let mut right = vec![
        ui.badge(state, tone),
        ui.icon_button(Icon::RefreshCw, say!(ui, "pool-replace"), replace),
    ];
    if group.layout == "mirror" && group.disks.len() > 1 {
        let detach = ask(Dialog::PoolDetach(pool, device));
        right.push(ui.icon_button(Icon::Trash2, say!(ui, "pool-detach"), detach));
    }
    let name = format!("  {}", disk.device);
    ui.entry(Icon::HardDrive, tone, name, detail.join(", "), right)
}

/// The disks that the pools of the chosen host are made of.
pub fn view_pool_disks(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.host_pools;
    let mut entries = Vec::new();
    for pool in slot.all() {
        entries.push(view_disk_pool(app, pool));
        for group in &pool.groups {
            let disks = group.disks.iter();
            entries.extend(disks.map(|disk| view_pool_disk(app, pool, group, disk)));
        }
    }
    let empty = (Icon::Database, say!(ui, "pool-disks-empty"));
    let content = list(ui, slot.error.as_ref(), entries, empty);
    let note = ui.small(say!(ui, "pool-disks-note"));
    let content = column![note, content].spacing(8);
    ui.section(say!(ui, "pool-disks"), nothing(), content)
        .into()
}

fn view_deleted<'a>(app: &'a App, deleted: &'a DeletedWorkload) -> View<'a> {
    let ui = app.ui();
    let detail = say!(
        ui,
        "bin-about",
        by = deleted.deleted_by,
        deleted = local_time(&deleted.deleted_utc),
        purge = local_time(&deleted.purge_utc)
    );
    let mut right = Vec::new();
    if app.can_operate() {
        let path = ["workloads", &deleted.vmid.to_string(), "restore-deleted"];
        let title = say!(ui, "bin-restore-of", name = deleted.name);
        let call = Call::Plain(ApiRequest::new(Method::POST, &path));
        let restore = Operation::new(title, call).outdates(&[Topic::Deleted, Topic::Quotas]);
        let restore = Message::Run(restore);
        right.push(ui.secondary(Icon::RotateCcw, say!(ui, "bin-restore"), restore));
        right.push(trash(ui, Dialog::PurgeDeleted(deleted.vmid)));
    }
    let name = format!("{} {}", deleted.vmid, deleted.name);
    ui.entry(Icon::Trash2, Tone::Neutral, name, detail, right)
}

/// Workloads that were deleted and can still come back. `None` if there are none.
pub fn view_bin(app: &App) -> Option<View<'_>> {
    let ui = app.ui();
    let all = app.data.deleted.all().iter();
    let entries: Vec<_> = all
        .filter(|deleted| app.shows(&deleted.project_id))
        .map(|deleted| view_deleted(app, deleted))
        .collect();
    if entries.is_empty() {
        return None;
    }
    let note = ui.small(say!(ui, "bin-note"));
    let content = column![note, ui.list(entries)].spacing(8);
    Some(ui.section(say!(ui, "bin"), nothing(), content).into())
}

fn gap_text(ui: Ui<'_>, gap: &str) -> String {
    match gap {
        "no_backup" => say!(ui, "gap-no-backup"),
        "stale" => say!(ui, "gap-stale"),
        "last_failed" => say!(ui, "gap-last-failed"),
        "same_host" => say!(ui, "gap-same-host"),
        "single_copy" => say!(ui, "gap-single-copy"),
        "no_offsite" => say!(ui, "gap-no-offsite"),
        "not_locked" => say!(ui, "gap-not-locked"),
        "not_tested" => say!(ui, "gap-not-tested"),
        other => other.replace('_', " "),
    }
}

fn view_protected<'a>(ui: Ui<'a>, protected: &Protected) -> View<'a> {
    let (tone, level) = match protected.level.as_str() {
        "none" => (Tone::Err, say!(ui, "protection-none")),
        "weak" => (Tone::Warn, say!(ui, "protection-weak")),
        "fair" => (Tone::Accent, say!(ui, "protection-fair")),
        _ => (Tone::Ok, say!(ui, "protection-good")),
    };
    let gaps: Vec<String> = protected.gaps.iter().map(|gap| gap_text(ui, gap)).collect();
    let name = format!("{} {}", protected.vmid, protected.name);
    let right = vec![ui.badge(level, tone)];
    ui.entry(Icon::ShieldCheck, tone, name, gaps.join(". "), right)
}

/// How well the backups protect each workload, by the 3-2-1 rule.
pub fn view_protection(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.protection;
    let Some(known) = &slot.value else {
        let empty = (Icon::Loader, say!(ui, "loading"));
        let content = list(ui, slot.error.as_ref(), Vec::new(), empty);
        return ui
            .section(say!(ui, "protection"), nothing(), content)
            .into();
    };
    let tone = match known.score {
        90.. => Tone::Ok,
        60.. => Tone::Warn,
        _ => Tone::Err,
    };
    let counts = say!(
        ui,
        "protection-counts",
        good = known.good,
        fair = known.fair,
        weak = known.weak,
        none = known.none
    );
    let score = say!(ui, "protection-score", score = known.score);
    let mut entries = vec![ui.entry(Icon::Shield, tone, score, counts, Vec::new())];
    let open = known.workloads.iter().filter(|one| one.level != "good");
    let open = open.filter(|one| app.shows(&one.project_id));
    entries.extend(open.take(SHOWN).map(|one| view_protected(ui, one)));
    let note = ui.small(say!(ui, "protection-note"));
    let content = column![note, ui.list(entries)].spacing(8);
    ui.section(say!(ui, "protection"), nothing(), content)
        .into()
}

fn view_computer<'a>(app: &'a App, computer: &'a Computer) -> View<'a> {
    let ui = app.ui();
    let mut detail = vec![computer.owner.clone()];
    let tone = match computer.snapshots.last() {
        Some(last) => {
            detail.push(local_time(&last.taken_utc));
            detail.push(say!(
                ui,
                "computer-files",
                count = last.files,
                size = ui.bytes(last.bytes)
            ));
            if last.skipped > 0 {
                detail.push(say!(ui, "computer-skipped", count = last.skipped));
                Tone::Warn
            } else {
                Tone::Ok
            }
        }
        None => {
            detail.push(say!(ui, "computer-never"));
            Tone::Neutral
        }
    };
    if let Some(stored) = computer.stored_bytes {
        detail.push(say!(ui, "computer-stored", size = ui.bytes(stored)));
    }
    let count = say!(ui, "computer-backups", count = computer.snapshots.len());
    let right = vec![
        ui.badge(count, Tone::Neutral),
        trash(ui, Dialog::DeleteComputer(computer.name.clone())),
    ];
    ui.entry(
        Icon::Monitor,
        tone,
        computer.name.clone(),
        detail.join(", "),
        right,
    )
}

/// Laptops and desktops whose files are kept on the cluster.
pub fn view_computers(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.computers;
    let entries = slot.all().iter().map(|known| view_computer(app, known));
    let empty = (Icon::Monitor, say!(ui, "computers-empty"));
    let content = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let note = ui.small(say!(ui, "computers-note"));
    let command = ui.mono("whiterctl pc backup <folder>");
    let content = column![note, command, content].spacing(8);
    ui.section(say!(ui, "computers"), nothing(), content).into()
}

fn run_text(ui: Ui<'_>, run: &RecoveryRun) -> String {
    let what = if run.test {
        say!(ui, "recovery-tried")
    } else {
        say!(ui, "recovery-ran")
    };
    let made = say!(ui, "recovery-made", count = run.made.len());
    let mut text = format!("{what} {}, {made}", local_time(&run.started_utc));
    if let Some(problem) = &run.problem {
        text = format!("{text}, {problem}");
    }
    text
}

fn view_recovery_plan<'a>(app: &'a App, plan: &'a RecoveryPlan) -> View<'a> {
    let ui = app.ui();
    let copies = say!(ui, "recovery-copies", count = plan.steps.len());
    let last = plan.last_run.as_ref();
    let ran = last.map_or_else(|| say!(ui, "recovery-never"), |run| run_text(ui, run));
    let tone = match last {
        Some(run) if run.problem.is_some() => Tone::Err,
        Some(_) => Tone::Ok,
        None => Tone::Warn,
    };
    let mut right = Vec::new();
    if app.is_admin() {
        let id = plan.id.to_string();
        let on_plan = |verb: &str, body: Value, title: String| {
            let path = ["replication", "plans", id.as_str(), verb];
            let call = Call::Plain(ApiRequest::new(Method::POST, &path).body(body));
            let topics = [Topic::RecoveryPlans, Topic::Quotas];
            Message::Run(Operation::new(title, call).outdates(&topics))
        };
        let name = plan.name.as_str();
        let test = object([("test", true.into())]);
        let attempt = on_plan("run", test, say!(ui, "recovery-try-of", name = name));
        right.push(ui.icon_button(Icon::Play, say!(ui, "recovery-try"), Some(attempt)));
        let has_test = last.is_some_and(|run| run.test && !run.made.is_empty());
        let title = say!(ui, "recovery-clean-of", name = name);
        let clean = on_plan("clean-up", Value::Null, title);
        let clean = has_test.then_some(clean);
        right.push(ui.icon_button(Icon::X, say!(ui, "recovery-clean"), clean));
        let carry_out = Message::Ask(Dialog::RunRecovery(plan.id, plan.name.clone()));
        right.push(ui.button(
            Some(Icon::LifeBuoy),
            say!(ui, "recovery-run"),
            Kind::Danger,
            Some(carry_out),
        ));
        right.push(trash(
            ui,
            Dialog::DeleteRecovery(plan.id, plan.name.clone()),
        ));
    }
    let detail = format!("{copies}, {ran}");
    ui.entry(Icon::ListChecks, tone, plan.name.clone(), detail, right)
}

/// Plans for the day another site is lost. `None` if there are none: they are made elsewhere.
pub fn view_recovery_plans(app: &App) -> Option<View<'_>> {
    let ui = app.ui();
    let plans = app.data.recovery_plans.all();
    if plans.is_empty() {
        return None;
    }
    let entries = plans.iter().map(|plan| view_recovery_plan(app, plan));
    let note = ui.small(say!(ui, "recovery-plans-note"));
    let content = column![note, ui.list(entries.collect())].spacing(8);
    Some(
        ui.section(say!(ui, "recovery-plans"), nothing(), content)
            .into(),
    )
}

/// Updates of the operating system that wait on the host. A boot environment installs them.
pub fn view_system_updates(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.system_updates;
    // The host asks once a day by itself.
    let request = ApiRequest::get(&["host", "system-updates"]).query("refresh", "true");
    let call = Call::Plain(request.on(app.host.as_deref()));
    let label = say!(ui, "system-updates-look");
    let look = Operation::new(label.clone(), call).outdates(&[Topic::SystemUpdates]);
    let look = ui.secondary(Icon::RefreshCw, label, Message::Run(look));
    let content: View<'_> = match &slot.value {
        Some(known) => {
            let (tone, state) = match (known.pending, known.security) {
                (0, _) => (Tone::Ok, say!(ui, "system-updates-none")),
                (count, 0) => (
                    Tone::Neutral,
                    say!(ui, "system-updates-waiting", count = count),
                ),
                (count, security) => (
                    Tone::Warn,
                    say!(
                        ui,
                        "system-updates-security",
                        count = count,
                        security = security
                    ),
                ),
            };
            let asked = known
                .lists_from
                .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0));
            let mut detail: Vec<String> = asked
                .map(|time| say!(ui, "update-checked", time = local_time(&time.to_rfc3339())))
                .into_iter()
                .collect();
            detail.extend(known.problem.clone());
            let entry = ui.entry(Icon::Server, tone, state, detail.join(", "), Vec::new());
            let mut content = column![ui.list(vec![entry])].spacing(8);
            if !known.packages.is_empty() {
                let names = known.packages.iter().take(SHOWN);
                let names: Vec<&str> = names.map(|package| package.name.as_str()).collect();
                content = content.push(ui.small(names.join(", ")));
            }
            content
                .push(ui.small(say!(ui, "system-updates-note")))
                .into()
        }
        None => {
            let empty = (Icon::Loader, say!(ui, "loading"));
            list(ui, slot.error.as_ref(), Vec::new(), empty)
        }
    };
    ui.section(say!(ui, "system-updates"), look, content).into()
}

fn view_network_folder<'a>(ui: Ui<'a>, folder: &NetworkFolder) -> View<'a> {
    let from = match folder.kind.as_str() {
        "nfs" => format!("NFS {}:{}", folder.server, folder.path),
        _ => format!("SMB //{}/{}", folder.server, folder.path),
    };
    let (tone, state) = if folder.connected {
        let free = ui.bytes(folder.free_bytes);
        let total = ui.bytes(folder.total_bytes);
        let space = say!(ui, "network-folder-free", free = free, total = total);
        (Tone::Ok, space)
    } else {
        (Tone::Err, say!(ui, "network-folder-away"))
    };
    let detail = format!("{from}, {state}");
    ui.entry(
        Icon::FolderOpen,
        tone,
        folder.name.clone(),
        detail,
        Vec::new(),
    )
}

/// Folders of other computers that the host has mounted, for disks and for backups.
pub fn view_network_folders(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.network_folders;
    let entries = slot
        .all()
        .iter()
        .map(|known| view_network_folder(ui, known));
    let empty = (Icon::FolderOpen, say!(ui, "network-folders-empty"));
    let content = list(ui, slot.error.as_ref(), entries.collect(), empty);
    let note = ui.small(say!(ui, "network-folders-note"));
    let content = column![note, content].spacing(8);
    ui.section(say!(ui, "network-folders"), nothing(), content)
        .into()
}

/// Who reaches the pages of the web interface.
pub fn view_web_access(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.web_access;
    let content: View<'_> = match &slot.value {
        Some(known) if known.fixed => {
            ui.notice(Icon::Info, Tone::Neutral, say!(ui, "web-access-fixed"))
        }
        Some(known) => {
            let choices = [
                (say!(ui, "web-access-vpn"), WebAccess::Vpn),
                (say!(ui, "web-access-lan"), WebAccess::Lan),
            ];
            let choices = choices.map(|(name, access)| {
                let ask = Message::Ask(Dialog::WebAccess(access == WebAccess::Lan));
                (name, known.access == access, ask)
            });
            let note = ui.small(say!(ui, "web-access-note"));
            column![ui.pills(choices.into()), note].spacing(8).into()
        }
        None => {
            let empty = (Icon::Loader, say!(ui, "loading"));
            list(ui, slot.error.as_ref(), Vec::new(), empty)
        }
    };
    ui.section(say!(ui, "web-access"), nothing(), content)
        .into()
}

/// Where the audit log and the notices are sent as well.
pub fn view_syslog(app: &App) -> View<'_> {
    let ui = app.ui();
    let slot = &app.data.syslog;
    let known = slot.value.as_ref();
    let settings = known.and_then(|known| known.settings.as_ref());
    let label = if settings.is_some() {
        say!(ui, "edit")
    } else {
        say!(ui, "set-up")
    };
    let set_up = ui.secondary(Icon::FileText, label, Message::Ask(Dialog::Syslog));
    let content: View<'_> = match settings {
        Some(settings) => {
            let problem = known.and_then(|known| known.problem.as_ref());
            let mut what = Vec::new();
            if settings.audit {
                what.push(say!(ui, "syslog-audit"));
            }
            if settings.notices {
                what.push(say!(ui, "syslog-notices"));
            }
            let mut detail = format!("{}, {}", settings.protocol.to_uppercase(), what.join(", "));
            if let Some(problem) = problem {
                detail = format!("{detail}, {problem}");
            }
            let tone = if problem.is_some() {
                Tone::Err
            } else {
                Tone::Ok
            };
            let label = say!(ui, "syslog-test");
            let call = Call::Plain(ApiRequest::new(Method::POST, &["syslog", "test"]));
            let test = Operation::new(label.clone(), call).outdates(&[Topic::Syslog]);
            let right = vec![
                ui.icon_button(Icon::Play, label, Some(Message::Run(test))),
                trash(ui, Dialog::RemoveSyslog),
            ];
            let name = format!("{}:{}", settings.server, settings.port);
            ui.list(vec![ui.entry(Icon::FileText, tone, name, detail, right)])
        }
        None => match &slot.error {
            Some(error) => ui.notice(Icon::Info, Tone::Neutral, error.clone()),
            None => ui.body(say!(ui, "syslog-about")).into(),
        },
    };
    ui.section(say!(ui, "syslog"), set_up, content).into()
}

fn step_text(ui: Ui<'_>, plan: &RollingPlan, node: &str) -> Option<(Tone, String)> {
    let step = plan.steps.iter().find(|step| step.node == node)?;
    let (tone, state) = match step.state.as_str() {
        "emptying" => (Tone::Warn, say!(ui, "rolling-emptying")),
        "installing" => (Tone::Warn, say!(ui, "rolling-installing")),
        "done" => (Tone::Ok, say!(ui, "update-current")),
        "failed" => (Tone::Err, say!(ui, "status-error")),
        _ => (Tone::Neutral, say!(ui, "rolling-waiting")),
    };
    Some(match &step.problem {
        Some(problem) => (Tone::Err, format!("{state}: {problem}")),
        None => (tone, state),
    })
}

/// Which host runs which version, and updating them one after the other. `None` for a single
/// host, which has its own update.
pub fn view_rolling(app: &App) -> Option<View<'_>> {
    let ui = app.ui();
    let known = app.data.rolling.value.as_ref()?;
    if known.nodes.len() < 2 {
        return None;
    }
    let running = known.plan.as_ref().filter(|plan| plan.is_running());
    let entries = known.nodes.iter().map(|node| {
        let version = node.version.clone().unwrap_or_else(|| "–".to_owned());
        let step = known.plan.as_ref();
        let step = step.and_then(|plan| step_text(ui, plan, &node.node));
        let (tone, state) = match step {
            Some(step) => step,
            None if !node.online => (Tone::Err, say!(ui, "status-unknown")),
            None => (Tone::Neutral, String::new()),
        };
        let right = if state.is_empty() {
            Vec::new()
        } else {
            vec![ui.badge(state, tone)]
        };
        let detail = format!("whiterd {version}");
        ui.entry(Icon::Server, tone, node.node.clone(), detail, right)
    });
    let action = if running.is_some() {
        let label = say!(ui, "rolling-stop");
        let call = Call::Plain(ApiRequest::new(Method::DELETE, &["cluster", "update"]));
        let stop = Operation::new(label.clone(), call).outdates(&[Topic::Rolling]);
        ui.secondary(Icon::X, label, Message::Run(stop))
    } else {
        let start = known
            .latest
            .as_ref()
            .map(|_| Message::Ask(Dialog::UpdateAll));
        ui.button(
            Some(Icon::Download),
            say!(ui, "rolling-start"),
            Kind::Secondary,
            start,
        )
    };
    let note = ui.small(say!(ui, "rolling-about"));
    let content = column![note, ui.list(entries.collect())].spacing(8);
    Some(ui.section(say!(ui, "rolling"), action, content).into())
}
