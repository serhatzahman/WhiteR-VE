//! Speed limits and mirroring on the ports of workloads.

use std::collections::HashMap;
use std::path::Path;

use tracing::warn;
use whiter_core::network::PORT_PREFIX;
use whiter_core::{CoreResult, TrafficControl, Workload, WorkloadKind};
use whiter_storage::process::run;

use crate::bridge::{exists, port_name};
use crate::link;

/// Segments arrive in chunks of up to 64 KiB, which have to fit at once.
const MIN_BURST: u64 = 128 * 1024;
/// Outgoing traffic cannot be queued, only dropped, which TCP mistakes for a much slower link if
/// it happens too early.
const MIN_POLICE_BURST: u64 = 1024 * 1024;
/// What may be sent at once, as a fraction of what is allowed per second.
const BURST_DIVISOR: u64 = 100;
/// Largest chunk the limit for outgoing traffic lets through.
const MAX_CHUNK: &str = "131072";

/// What should be configured on one port. Names of interfaces are followed by their index,
/// because another one of the same name starts without configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Plan {
    inbound_mbit: Option<u32>,
    outbound_mbit: Option<u32>,
    mirror_to: Option<(String, u32)>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn burst(mbit: u32, min: u64) -> String {
    let bytes_per_second = u64::from(mbit) * 1_000_000 / 8;
    (bytes_per_second / BURST_DIVISOR)
        .clamp(min, u32::MAX.into())
        .to_string()
}

/// Commands for `tc` that turn a port without configuration into the planned one.
fn commands(port: &str, plan: &Plan) -> Vec<Vec<String>> {
    let words = |text: String| text.split_whitespace().map(str::to_owned).collect();
    let mut commands = Vec::new();
    if let Some(mbit) = plan.inbound_mbit {
        let burst = burst(mbit, MIN_BURST);
        commands.push(words(format!(
            "qdisc add dev {port} root handle 1: tbf rate {mbit}mbit burst {burst} latency 50ms"
        )));
    }
    let mirror = plan
        .mirror_to
        .as_ref()
        .map(|(target, _)| format!("action mirred egress mirror dev {target} pipe"));
    let mirror = mirror.unwrap_or_default();
    let limit = plan.outbound_mbit.map(|mbit| {
        let burst = burst(mbit, MIN_POLICE_BURST);
        format!("action police rate {mbit}mbit burst {burst} mtu {MAX_CHUNK} conform-exceed drop")
    });
    if !mirror.is_empty() || limit.is_some() {
        commands.push(words(format!("qdisc add dev {port} clsact")));
        let limit = limit.unwrap_or_default();
        commands.push(words(format!(
            "filter add dev {port} ingress matchall {mirror} {limit}"
        )));
    }
    if !mirror.is_empty() {
        commands.push(words(format!(
            "filter add dev {port} egress matchall {mirror}"
        )));
    }
    commands
}

async fn tc(args: &[&str]) -> CoreResult<String> {
    run(Path::new("tc"), args, None).await
}

/// Removes everything [`commands`] could have added, now or before a restart.
async fn clear(port: &str) -> CoreResult<()> {
    let present = tc(&["qdisc", "show", "dev", port]).await?;
    if present.contains("qdisc tbf 1: ") {
        tc(&["qdisc", "delete", "dev", port, "root"]).await?;
    }
    if present.contains("qdisc clsact ") {
        tc(&["qdisc", "delete", "dev", port, "clsact"]).await?;
    }
    Ok(())
}

async fn configure(port: &str, plan: &Plan) -> CoreResult<()> {
    clear(port).await?;
    for command in commands(port, plan) {
        let args: Vec<&str> = command.iter().map(String::as_str).collect();
        tc(&args).await?;
    }
    Ok(())
}

/// Ports by name, as they were configured last.
#[derive(Debug, Default)]
pub(crate) struct Traffic {
    configured: HashMap<String, (u32, Plan)>,
}

impl Traffic {
    pub(crate) async fn apply(&mut self, workloads: &[Workload]) -> CoreResult<()> {
        let interfaces = link::all()?;
        self.configured.retain(|port, _| interfaces.contains(port));
        for workload in workloads {
            let kind = match workload.kind {
                WorkloadKind::KvmVm | WorkloadKind::LxcCt => 'n',
                WorkloadKind::OciCompose => 's',
            };
            let prefix = format!("{PORT_PREFIX}{:x}{kind}", workload.vmid);
            let plan = plan(workload, workloads);
            for port in interfaces.iter().filter(|name| name.starts_with(&prefix)) {
                self.apply_to(port, &plan).await;
            }
        }
        Ok(())
    }

    /// The next round tries again after an error, for example with a port that is just going away.
    async fn apply_to(&mut self, port: &str, plan: &Plan) {
        let Some(index) = link::index(port) else {
            return;
        };
        let wanted = (index, plan.clone());
        if self.configured.get(port) == Some(&wanted) {
            return;
        }
        match configure(port, plan).await {
            Ok(()) => {
                self.configured.insert(port.to_owned(), wanted);
            }
            Err(err) => {
                self.configured.remove(port);
                if exists(port) && !plan.is_empty() {
                    warn!(port, error = %err, "failed to apply speed limits or mirroring");
                }
            }
        }
    }
}

fn plan(workload: &Workload, all: &[Workload]) -> Plan {
    let Some(traffic) = &workload.network_policy.traffic else {
        return Plan::default();
    };
    let TrafficControl {
        inbound_mbit,
        outbound_mbit,
        mirror_to,
    } = traffic;
    let target = mirror_to.as_ref().and_then(|target| {
        let receiver = all.iter().find(|other| other.vmid == target.vmid)?;
        // The number may have been given to another workload.
        if Some(receiver.id) != target.workload_id {
            return None;
        }
        let port = port_name(target.vmid, &target.nic);
        let index = link::index(&port)?;
        Some((port, index))
    });
    Plan {
        inbound_mbit: *inbound_mbit,
        outbound_mbit: *outbound_mbit,
        mirror_to: target,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_become_commands() {
        let text = |plan: &Plan| -> Vec<String> {
            commands("wt64n0", plan)
                .iter()
                .map(|command| command.join(" "))
                .collect()
        };
        assert!(text(&Plan::default()).is_empty());
        let limits = Plan {
            inbound_mbit: Some(8),
            outbound_mbit: Some(1000),
            mirror_to: None,
        };
        assert_eq!(
            text(&limits),
            [
                "qdisc add dev wt64n0 root handle 1: tbf rate 8mbit burst 131072 latency 50ms",
                "qdisc add dev wt64n0 clsact",
                "filter add dev wt64n0 ingress matchall action police rate 1000mbit \
                 burst 1250000 mtu 131072 conform-exceed drop",
            ]
        );
        let both = Plan {
            inbound_mbit: None,
            outbound_mbit: Some(1000),
            mirror_to: Some(("wt65n1".to_owned(), 7)),
        };
        assert_eq!(
            text(&both)[1..],
            [
                "filter add dev wt64n0 ingress matchall action mirred egress mirror dev wt65n1 \
                 pipe action police rate 1000mbit burst 1250000 mtu 131072 conform-exceed drop",
                "filter add dev wt64n0 egress matchall action mirred egress mirror dev wt65n1 pipe",
            ]
        );
    }

    #[test]
    fn bursts_have_limits() {
        assert_eq!(burst(1, MIN_BURST), "131072");
        assert_eq!(burst(400_000, MIN_POLICE_BURST), "500000000");
    }
}
