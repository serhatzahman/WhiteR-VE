//! Prometheus text exposition for `/metrics`.

use std::fmt::{Display, Write as _};

use axum::extract::{FromRequestParts, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::response::IntoResponse;
use subtle::ConstantTimeEq;
use whiter_core::WorkloadStatus;

use crate::AppState;
use crate::auth::{AuthContext, extract_bearer_token};
use crate::error::ApiError;

const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const STATUSES: [(WorkloadStatus, &str); 9] = [
    (WorkloadStatus::Running, "running"),
    (WorkloadStatus::Stopped, "stopped"),
    (WorkloadStatus::Paused, "paused"),
    (WorkloadStatus::Migrating, "migrating"),
    (WorkloadStatus::Isolated, "isolated"),
    (WorkloadStatus::Starting, "starting"),
    (WorkloadStatus::Stopping, "stopping"),
    (WorkloadStatus::Error, "error"),
    (WorkloadStatus::Unknown, "unknown"),
];

/// Admits the configured scrape token or an administrator JWT.
pub(crate) struct MetricsAccess;

impl FromRequestParts<AppState> for MetricsAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let presented = extract_bearer_token(&parts.headers)?;
        if let Some(expected) = &state.metrics_bearer_token
            && bool::from(presented.as_bytes().ct_eq(expected.as_bytes()))
        {
            return Ok(Self);
        }
        let auth = AuthContext::from_request_parts(parts, state).await?;
        auth.require_admin()?;
        Ok(Self)
    }
}

/// Collects metric families so that each one is written once, with all of its samples together.
#[derive(Default)]
struct Exposition(String);

impl Exposition {
    fn family<L: Display, V: Display>(
        &mut self,
        name: &str,
        kind: &str,
        help: &str,
        samples: impl IntoIterator<Item = (L, V)>,
    ) {
        // Writing to a String cannot fail.
        let _ = writeln!(self.0, "# HELP {name} {help}");
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
        for (labels, value) in samples {
            let _ = writeln!(self.0, "{name}{labels} {value}");
        }
    }

    fn gauge(&mut self, name: &str, help: &str, value: impl Display) {
        self.family(name, "gauge", help, [("", value)]);
    }

    fn counter(&mut self, name: &str, help: &str, value: impl Display) {
        self.family(name, "counter", help, [("", value)]);
    }
}

pub(crate) async fn prometheus_metrics(
    State(state): State<AppState>,
    _access: MetricsAccess,
) -> Result<impl IntoResponse, ApiError> {
    let workloads = state.store.list_workloads()?;
    let nodes = state.nodes()?;
    let node_label = |name: &str| format!("{{node=\"{}\"}}", escape_label(name));
    let counters = &state.runtime.counters;

    let mut out = Exposition::default();
    out.gauge(
        "whiter_workloads_total",
        "Total managed workloads",
        workloads.len(),
    );
    out.family(
        "whiter_workloads_by_status",
        "gauge",
        "Managed workloads grouped by lifecycle status",
        STATUSES.map(|(status, label)| {
            (
                format!("{{status=\"{label}\"}}"),
                workloads.iter().filter(|w| w.status == status).count(),
            )
        }),
    );
    out.gauge(
        "whiter_nodes_total",
        "Total registered cluster nodes",
        nodes.len(),
    );
    out.family(
        "whiter_node_cpu_usage_pct",
        "gauge",
        "Node CPU utilization percentage",
        nodes
            .iter()
            .map(|node| (node_label(&node.name), format!("{:.2}", node.cpu_usage_pct))),
    );
    out.family(
        "whiter_node_memory_used_bytes",
        "gauge",
        "Node memory used in bytes",
        nodes.iter().map(|node| {
            (
                node_label(&node.name),
                node.memory_used_mib.saturating_mul(1024 * 1024),
            )
        }),
    );
    out.family(
        "whiter_node_memory_total_bytes",
        "gauge",
        "Node memory capacity in bytes",
        nodes.iter().map(|node| {
            (
                node_label(&node.name),
                node.memory_total_mib.saturating_mul(1024 * 1024),
            )
        }),
    );
    out.gauge(
        "whiter_vault_secrets_total",
        "Total encrypted Secrets Vault items",
        state.store.list_secrets(None)?.len(),
    );
    out.gauge(
        "whiter_alert_rules_total",
        "Total configured alert rules",
        state.store.list_alert_rules(None)?.len(),
    );
    out.counter(
        "whiter_audit_records_total",
        "Total immutable Ed25519 audit records",
        state.audit.count()?,
    );
    out.counter(
        "whiter_auth_failures_total",
        "Rejected logins, password checks, and tokens since startup",
        counters.auth_failures(),
    );
    out.counter(
        "whiter_jit_consumptions_total",
        "JIT approval tickets used since startup",
        counters.jit_consumptions(),
    );
    out.counter(
        "whiter_webhook_failures_total",
        "Alert webhook deliveries that failed or were dropped since startup",
        state.webhooks.failure_count(),
    );
    Ok(([(header::CONTENT_TYPE, CONTENT_TYPE)], out.0))
}

fn escape_label(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
