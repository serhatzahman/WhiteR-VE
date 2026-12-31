//! The state of the hosts.

use whiter_client::{ClusterOverview, NodeOverview};

pub fn describe(cluster: &ClusterOverview) -> String {
    let mut text = format!("Cluster {}", cluster.name);
    if let Some(leader) = &cluster.leader {
        let tolerated = cluster.tolerated_failures;
        text += &format!(", led by {leader}, tolerates {tolerated} failed host(s)");
    }
    text += &format!(
        "\n{:<20} {:<12} {:>6} {:>17} {:>10} {:>6}\n",
        "HOST", "STATE", "CPU", "MEMORY (MIB)", "WORKLOADS", "WATTS"
    );
    for host in &cluster.nodes {
        let node = &host.node;
        text += &format!(
            "{:<20} {:<12} {:>5.0}% {:>17} {:>10} {:>6}\n",
            node.name,
            state(host),
            node.cpu_usage_pct,
            format!("{}/{}", node.memory_used_mib, node.memory_total_mib),
            host.workloads,
            host.watts
                .map_or_else(|| "-".to_owned(), |watts| format!("{watts:.0}")),
        );
    }
    if !cluster.moving.is_empty() {
        let moving: Vec<_> = cluster.moving.iter().map(u32::to_string).collect();
        text += &format!("Moving: {}\n", moving.join(", "));
    }
    for problem in &cluster.problems {
        text += &format!("Problem: {problem}\n");
    }
    text
}

fn state(host: &NodeOverview) -> &'static str {
    match (host.online, host.standby, host.node.maintenance_mode) {
        (_, true, _) => "standby",
        (false, false, _) => "offline",
        (true, false, true) => "maintenance",
        // Runs nothing, and only counts for the majority.
        (true, false, false) if host.witness => "witness",
        (true, false, false) => "online",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiter_client::ClusterNode;

    #[test]
    fn status_shows_hosts_and_problems() {
        let node = |name: &str| NodeOverview {
            node: ClusterNode {
                name: name.to_owned(),
                cpu_usage_pct: 12.4,
                memory_used_mib: 1024,
                memory_total_mib: 4096,
                maintenance_mode: name == "b",
                active_zfs_boot_env: String::new(),
                smart_health_pct: 100,
                disk_iops: 0.0,
            },
            online: name != "c",
            standby: false,
            witness: name == "d",
            watts: None,
            workloads: 3,
        };
        let text = describe(&ClusterOverview {
            name: "lab".to_owned(),
            leader: Some("a".to_owned()),
            tolerated_failures: 1,
            nodes: ["a", "b", "c", "d"].map(node).into(),
            moving: vec![100, 101],
            problems: vec!["c does not answer".to_owned()],
        });
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 8, "{text}");
        for (line, words) in [
            (0, ["lab", "led by a"]),
            (2, ["online", "1024/4096"]),
            (3, ["maintenance", "12%"]),
            (4, ["offline", " 3 "]),
            (5, ["witness", "d "]),
            (6, ["Moving", "100, 101"]),
            (7, ["Problem", "c does not answer"]),
        ] {
            let line = lines.get(line).copied().unwrap_or_default();
            assert!(words.iter().all(|word| line.contains(word)), "{line}");
        }
    }
}
