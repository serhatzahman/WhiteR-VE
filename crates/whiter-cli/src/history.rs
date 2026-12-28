//! What hosts and workloads used in the past.

use anyhow::Result;
use clap::{Args, ValueEnum};
use serde_json::Value;
use whiter_core::{HistoryPoint, HistoryRange, HistoryView, condense};

use crate::Session;
use crate::output::{Format, size};

const MIB: f32 = 1024.0 * 1024.0;

#[derive(Args)]
pub struct HistoryArgs {
    /// Number of the workload. A host if it is left out.
    vmid: Option<u32>,
    /// Name of the host. The one that answers if it is left out.
    #[arg(long, conflicts_with = "vmid")]
    node: Option<String>,
    /// Show how full this storage pool of the host was.
    #[arg(long, conflicts_with = "vmid")]
    pool: Option<String>,
    #[arg(long, value_enum, default_value_t = Range::Day)]
    range: Range,
}

#[derive(Clone, Copy, ValueEnum)]
enum Range {
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Range {
    /// What is asked for, and the seconds that one line covers. JSON has every step.
    fn lines(self) -> (HistoryRange, u64) {
        const HOUR: u64 = 60 * 60;
        match self {
            Self::Hour => (HistoryRange::Hour, 5 * 60),
            Self::Day => (HistoryRange::Day, HOUR),
            Self::Week => (HistoryRange::Week, 6 * HOUR),
            Self::Month => (HistoryRange::Month, 24 * HOUR),
            Self::Year => (HistoryRange::Year, 14 * 24 * HOUR),
        }
    }
}

fn row(point: &HistoryPoint) -> Value {
    let show = |value: Option<f32>, show: fn(f32) -> String| Value::from(value.map(show));
    let percent = |value: f32| format!("{value:.0}%");
    let rate = |value: f32| format!("{}/s", size(value as u64));
    let at = i64::try_from(point.at).unwrap_or_default();
    let at = chrono::DateTime::from_timestamp(at, 0).unwrap_or_default();
    Value::from_iter([
        ("at", Value::from(at.format("%Y-%m-%d %H:%M").to_string())),
        ("cpu", show(point.cpu_pct, percent)),
        ("peak", show(point.cpu_max_pct, percent)),
        (
            "memory",
            show(point.memory_mib, |mib| size((mib * MIB) as u64)),
        ),
        ("read", show(point.disk_read, rate)),
        ("written", show(point.disk_written, rate)),
        ("received", show(point.net_received, rate)),
        ("sent", show(point.net_sent, rate)),
        ("watts", show(point.watts, |watts| format!("{watts:.0}"))),
        (
            "stored",
            show(point.storage_gib, |gib| {
                size((f64::from(gib) * f64::from(1u32 << 30)) as u64)
            }),
        ),
    ])
}

pub async fn run(session: &Session, args: HistoryArgs) -> Result<()> {
    let (range, line) = args.range.lines();
    let client = &session.client;
    let node = args.node.as_deref();
    let view: HistoryView = match (args.vmid, &args.pool) {
        (Some(vmid), _) => client.workload_history(vmid, range).await?,
        (None, Some(pool)) => client.pool_history(node, pool, range).await?,
        (None, None) => client.host_history(node, range).await?,
    };
    if session.format == Format::Json {
        return session.format.show(&serde_json::to_value(&view)?);
    }
    let rows: Vec<Value> = condense(view.points, line).iter().map(row).collect();
    let rows = Value::from(rows);
    if args.pool.is_some() {
        let columns = [("FROM (UTC)", "/at"), ("USED", "/stored")];
        return session.format.list(&columns, &rows);
    }
    let columns = [
        ("FROM (UTC)", "/at"),
        ("CPU", "/cpu"),
        ("PEAK", "/peak"),
        ("MEMORY", "/memory"),
        ("READ", "/read"),
        ("WRITTEN", "/written"),
        ("RECEIVED", "/received"),
        ("SENT", "/sent"),
        ("WATTS", "/watts"),
    ];
    session.format.list(&columns, &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_have_units() {
        let mut point = HistoryPoint::new(1_800_000_000, 12.4, 1536, None, Some(41.6));
        point.net_sent = Some(2048.0);
        let row = row(&point);
        let text = |name: &str| row.get(name).cloned().unwrap_or_default();
        for (name, expected) in [
            ("at", Value::from("2027-01-15 08:00")),
            ("cpu", Value::from("12%")),
            ("memory", Value::from("1.5 GiB")),
            ("read", Value::Null),
            ("sent", Value::from("2.0 KiB/s")),
            ("watts", Value::from("42")),
        ] {
            assert_eq!(text(name), expected, "{name}");
        }
    }
}
