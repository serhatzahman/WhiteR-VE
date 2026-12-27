//! Alert rule validation and threshold evaluation engine.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AlertMetric, AlertRule, CoreError, CoreResult};

/// Node telemetry snapshot evaluated against configured `AlertRule` definitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeMetricsSample {
    pub node_name: String,
    pub cpu_pct: f32,
    pub zfs_capacity_pct: f32,
    pub nvme_temp_c: f32,
}

impl NodeMetricsSample {
    pub fn value(&self, metric: AlertMetric) -> f32 {
        match metric {
            AlertMetric::CpuPct => self.cpu_pct,
            AlertMetric::ZfsCapacityPct => self.zfs_capacity_pct,
            AlertMetric::NvmeTempC => self.nvme_temp_c,
        }
    }
}

/// Emitted event when an enabled `AlertRule` threshold is met or exceeded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertEvent {
    pub id: Uuid,
    pub rule_id: Uuid,
    pub project_id: String,
    pub node_name: String,
    pub metric: AlertMetric,
    pub observed_value: f32,
    pub threshold: f32,
    pub triggered_utc: String,
    pub message: String,
}

/// Validates an alert rule before storing it in `redb`.
pub fn validate_alert_rule(rule: &AlertRule) -> CoreResult<()> {
    if rule.project_id.trim().is_empty() {
        return Err(CoreError::Validation(
            "alert rule project_id must not be empty".to_owned(),
        ));
    }
    if !rule.threshold.is_finite() || rule.threshold < 0.0 {
        return Err(CoreError::Validation(
            "alert threshold must be a finite non-negative number".to_owned(),
        ));
    }
    match rule.metric {
        AlertMetric::CpuPct | AlertMetric::ZfsCapacityPct => {
            if rule.threshold > 100.0 {
                return Err(CoreError::Validation(
                    "percentage alert threshold must be between 0 and 100".to_owned(),
                ));
            }
        }
        AlertMetric::NvmeTempC => {
            if rule.threshold > 150.0 {
                return Err(CoreError::Validation(
                    "NVMe temperature alert threshold must be between 0 and 150 C".to_owned(),
                ));
            }
        }
    }
    if rule.duration_secs == 0 {
        return Err(CoreError::Validation(
            "alert duration_secs must be greater than zero".to_owned(),
        ));
    }
    Ok(())
}

/// Evaluates all enabled alert rules against a single node telemetry sample.
pub fn evaluate_alert_rules(rules: &[AlertRule], sample: &NodeMetricsSample) -> Vec<AlertEvent> {
    let now = Utc::now().to_rfc3339();
    let mut events = Vec::new();

    for rule in rules {
        if !rule.enabled {
            continue;
        }
        let observed = sample.value(rule.metric);
        let (label, unit) = match rule.metric {
            AlertMetric::CpuPct => ("CPU usage", "%"),
            AlertMetric::ZfsCapacityPct => ("ZFS capacity", "%"),
            AlertMetric::NvmeTempC => ("NVMe temperature", "C"),
        };
        if observed.is_finite() && observed >= rule.threshold {
            events.push(AlertEvent {
                id: Uuid::new_v4(),
                rule_id: rule.id,
                project_id: rule.project_id.clone(),
                node_name: sample.node_name.clone(),
                metric: rule.metric,
                observed_value: observed,
                threshold: rule.threshold,
                triggered_utc: now.clone(),
                message: format!(
                    "Node {} {label} reached {observed:.1}{unit} (threshold {threshold:.1}{unit})",
                    sample.node_name,
                    threshold = rule.threshold
                ),
            });
        }
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_and_evaluate_alert_rules() -> CoreResult<()> {
        let cpu_rule = AlertRule {
            id: Uuid::new_v4(),
            project_id: "prod-core".to_owned(),
            metric: AlertMetric::CpuPct,
            threshold: 80.0,
            duration_secs: 60,
            enabled: true,
        };
        let disabled_temp = AlertRule {
            id: Uuid::new_v4(),
            project_id: "prod-core".to_owned(),
            metric: AlertMetric::NvmeTempC,
            threshold: 60.0,
            duration_secs: 30,
            enabled: false,
        };
        let zfs_rule = AlertRule {
            id: Uuid::new_v4(),
            project_id: "prod-core".to_owned(),
            metric: AlertMetric::ZfsCapacityPct,
            threshold: 85.0,
            duration_secs: 120,
            enabled: true,
        };

        validate_alert_rule(&cpu_rule)?;
        validate_alert_rule(&disabled_temp)?;
        validate_alert_rule(&zfs_rule)?;

        let invalid_pct = AlertRule {
            threshold: 105.0,
            ..cpu_rule.clone()
        };
        assert!(validate_alert_rule(&invalid_pct).is_err());

        let invalid_duration = AlertRule {
            duration_secs: 0,
            ..cpu_rule.clone()
        };
        assert!(validate_alert_rule(&invalid_duration).is_err());

        let sample = NodeMetricsSample {
            node_name: "pve-01".to_owned(),
            cpu_pct: 91.2,
            zfs_capacity_pct: 70.0,
            nvme_temp_c: 72.0,
        };
        let events = evaluate_alert_rules(&[cpu_rule.clone(), disabled_temp, zfs_rule], &sample);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].rule_id, cpu_rule.id);
        Ok(())
    }
}
