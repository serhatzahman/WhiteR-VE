//! What people should hear about, in their language.

use whiter_core::{AlertMetric, Notice, NoticeKind, Severity};

use crate::icons::Icon;
use crate::say;
use crate::ui::{Tone, Ui, View, local_time};

/// The other ones are shown for as long as they are true, and where they can be answered.
pub fn is_shown(notice: &Notice) -> bool {
    !matches!(
        notice.what,
        NoticeKind::ApprovalWaiting { .. } | NoticeKind::Attention { .. }
    )
}

pub fn entry<'a>(ui: Ui<'a>, notice: &Notice) -> View<'a> {
    let (icon, tone) = match notice.severity {
        Severity::Good => (Icon::Check, Tone::Ok),
        Severity::Warning => (Icon::Bell, Tone::Warn),
        Severity::Critical => (Icon::TriangleAlert, Tone::Err),
    };
    let time = local_time(&notice.time_utc);
    let (title, reason) = describe(ui, &notice.what);
    let detail = match reason {
        Some(reason) => format!("{time} · {reason}"),
        None => time,
    };
    ui.entry(icon, tone, title, detail, vec![])
}

pub fn measured(ui: Ui<'_>, metric: AlertMetric, value: f32) -> (String, String) {
    match metric {
        AlertMetric::CpuPct => (say!(ui, "metric-cpu"), ui.percent(value)),
        AlertMetric::ZfsCapacityPct => (say!(ui, "metric-storage"), ui.percent(value)),
        AlertMetric::NvmeTempC => (say!(ui, "metric-temperature"), format!("{value:.0} °C")),
    }
}

fn charge(ui: Ui<'_>, percent: Option<u8>) -> Option<String> {
    let value = ui.percent(f32::from(percent?));
    Some(say!(ui, "ups-charged", value = value))
}

/// What has happened, and why if that is known.
fn describe(ui: Ui<'_>, what: &NoticeKind) -> (String, Option<String>) {
    let title = match what {
        NoticeKind::Alert {
            node,
            metric,
            value,
            threshold,
        } => {
            let (name, value) = measured(ui, *metric, *value);
            let (_, limit) = measured(ui, *metric, *threshold);
            let limit = say!(ui, "notice-limit", limit = limit);
            return (format!("{node}: {name} {value}"), Some(limit));
        }
        NoticeKind::AlertOver {
            node,
            metric,
            value,
        } => {
            let (name, value) = measured(ui, *metric, *value);
            say!(
                ui,
                "notice-alert-over",
                host = node.as_str(),
                name = name,
                value = value
            )
        }
        NoticeKind::HostLost { node } => say!(ui, "notice-host-lost", host = node.as_str()),
        NoticeKind::HostBack { node } => say!(ui, "notice-host-back", host = node.as_str()),
        NoticeKind::PowerLost { node, charge_pct } => {
            let title = say!(ui, "notice-power-lost", host = node.as_str());
            return (title, charge(ui, *charge_pct));
        }
        NoticeKind::PowerBack { node } => say!(ui, "notice-power-back", host = node.as_str()),
        NoticeKind::PoweringOff { node, charge_pct } => {
            let title = say!(ui, "notice-powering-off", host = node.as_str());
            return (title, charge(ui, *charge_pct));
        }
        NoticeKind::UpdateAvailable { version } => {
            say!(ui, "update-available", version = version.as_str())
        }
        NoticeKind::DiskFailing {
            node,
            device,
            model,
        } => {
            let title = say!(ui, "notice-disk-failing", host = node.as_str());
            return (title, Some(format!("{device} ({model})")));
        }
        NoticeKind::StorageLost { node, pool } => say!(
            ui,
            "notice-storage-lost",
            host = node.as_str(),
            name = pool.as_str()
        ),
        NoticeKind::StorageBack { node, pool } => say!(
            ui,
            "notice-storage-back",
            host = node.as_str(),
            name = pool.as_str()
        ),
        NoticeKind::StorageFilling { node, pool, days } => say!(
            ui,
            "notice-storage-filling",
            host = node.as_str(),
            name = pool.as_str(),
            days = days
        ),
        NoticeKind::AppUpdate { name, .. } => {
            say!(ui, "notice-app-update", name = name.as_str())
        }
        NoticeKind::UpdateUndone { name, reason, .. } => {
            let title = say!(ui, "notice-update-undone", name = name.as_str());
            return (title, Some(reason.clone()));
        }
        NoticeKind::WorkloadDown { name, .. } => {
            say!(ui, "notice-workload-down", name = name.as_str())
        }
        NoticeKind::BackupFailed { name, reason, .. } => {
            let title = say!(ui, "notice-backup-failed", name = name.as_str());
            return (title, Some(reason.clone()));
        }
        NoticeKind::CopyFailed { name, reason, .. } => {
            let title = say!(ui, "notice-copy-failed", name = name.as_str());
            return (title, Some(reason.clone()));
        }
        NoticeKind::TestFailed { name, reason, .. } => {
            let title = say!(ui, "notice-test-failed", name = name.as_str());
            return (title, Some(reason.clone()));
        }
        // Neither of these is shown here.
        NoticeKind::ApprovalWaiting { .. } | NoticeKind::Attention { .. } | NoticeKind::Unknown => {
            what.to_string()
        }
    };
    (title, None)
}
