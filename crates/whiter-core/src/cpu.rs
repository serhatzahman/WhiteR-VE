//! How much processor time a workload gets, beyond its number of virtual processors.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult};

/// Microseconds. The kernel default.
pub const CPU_PERIOD: u64 = 100_000;
/// What the kernel gives a group that says nothing.
pub const DEFAULT_WEIGHT: u32 = 100;
const WEIGHTS: std::ops::RangeInclusive<u32> = 1..=10_000;
/// One percent of a core is the least that still lets a workload start.
const MIN_LIMIT_PERCENT: u32 = 1;
/// Core numbers of the largest hosts the kernel is built for.
const MAX_CORE: u16 = 8191;
const MAX_CORES: usize = 1024;

/// Limits and preferences on top of the virtual processors of a workload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuControl {
    /// Percent of one host core: 150 is one core and a half. Without it the virtual processors
    /// are the only limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_percent: Option<u32>,
    /// Share of processor time while the host is busy, from 1 to 10000. Others have 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
    /// Host cores the workload may run on. Empty means all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cores: Vec<u16>,
}

impl CpuControl {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self, vcpus: u16) -> CoreResult<()> {
        let invalid = |message: String| Err(CoreError::Validation(message));
        if let Some(limit) = self.limit_percent {
            let most = u32::from(vcpus) * 100;
            if !(MIN_LIMIT_PERCENT..=most).contains(&limit) {
                return invalid(format!(
                    "the processor limit must be between {MIN_LIMIT_PERCENT} and {most} percent"
                ));
            }
        }
        if let Some(weight) = self.weight
            && !WEIGHTS.contains(&weight)
        {
            return invalid(format!(
                "the processor weight must be between {} and {}",
                WEIGHTS.start(),
                WEIGHTS.end()
            ));
        }
        if self.cores.len() > MAX_CORES {
            return invalid(format!("at most {MAX_CORES} cores can be named"));
        }
        if self.cores.iter().any(|core| *core > MAX_CORE) {
            return invalid(format!("core numbers end at {MAX_CORE}"));
        }
        if !self.cores.windows(2).all(|pair| pair[0] < pair[1]) {
            return invalid("cores must be in rising order, each only once".to_owned());
        }
        Ok(())
    }

    /// Refuses cores that the host does not have.
    pub fn ensure_fits(&self, host_cores: usize) -> CoreResult<()> {
        match self.cores.last() {
            Some(last) if usize::from(*last) >= host_cores => Err(CoreError::Validation(format!(
                "this host has the cores 0 to {}",
                host_cores.saturating_sub(1)
            ))),
            _ => Ok(()),
        }
    }

    /// Content of `cpu.max`. Containers are limited to their virtual processors even without a
    /// limit of their own, virtual machines are limited by the number of their threads.
    pub fn max(&self, vcpus: Option<u16>) -> String {
        let whole = vcpus.map(|vcpus| u64::from(vcpus) * CPU_PERIOD);
        let own = self
            .limit_percent
            .map(|percent| u64::from(percent) * CPU_PERIOD / 100);
        match own.or(whole) {
            Some(quota) => format!("{quota} {CPU_PERIOD}"),
            None => format!("max {CPU_PERIOD}"),
        }
    }

    /// Content of `cpu.weight`.
    pub fn weight(&self) -> String {
        self.weight.unwrap_or(DEFAULT_WEIGHT).to_string()
    }

    /// Content of `cpuset.cpus`, such as `0-3,8`. Empty gives back all cores.
    pub fn cpuset(&self) -> String {
        let mut ranges: Vec<(u16, u16)> = Vec::new();
        for core in &self.cores {
            match ranges.last_mut() {
                Some((_, last)) if *last + 1 == *core => *last = *core,
                _ => ranges.push((*core, *core)),
            }
        }
        let text = |(first, last): &(u16, u16)| match first == last {
            true => first.to_string(),
            false => format!("{first}-{last}"),
        };
        ranges.iter().map(text).collect::<Vec<_>>().join(",")
    }

    /// Line to write into `cpuset.cpus` of the group at `group`.
    ///
    /// A kernel refuses to empty the cores of a group that has processes. So a workload
    /// without chosen cores gets every core the group above it may use.
    pub fn cpuset_line(&self, group: &Path) -> String {
        let mut cores = self.cpuset();
        if cores.is_empty() {
            let above = group.parent().map(|dir| dir.join("cpuset.cpus.effective"));
            let all = above.and_then(|file| std::fs::read_to_string(file).ok());
            cores = all.unwrap_or_default().trim().to_owned();
        }
        format!("{cores}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(limit: Option<u32>, weight: Option<u32>, cores: &[u16]) -> CpuControl {
        CpuControl {
            limit_percent: limit,
            weight,
            cores: cores.to_vec(),
        }
    }

    #[test]
    fn limits_become_kernel_settings() {
        let none = CpuControl::default();
        assert_eq!(none.max(Some(2)), "200000 100000");
        assert_eq!(none.max(None), "max 100000");
        assert_eq!(none.weight(), "100");
        assert_eq!(none.cpuset(), "");

        let some = control(Some(150), Some(400), &[0, 1, 2, 3, 8, 10, 11]);
        assert_eq!(some.max(Some(2)), "150000 100000");
        assert_eq!(some.max(None), "150000 100000");
        assert_eq!(some.weight(), "400");
        assert_eq!(some.cpuset(), "0-3,8,10-11");
    }

    #[test]
    fn a_workload_without_chosen_cores_gets_all_of_the_group_above() -> CoreResult<()> {
        let failed = |err: std::io::Error| CoreError::Hypervisor(err.to_string());
        let dir = tempfile::tempdir().map_err(failed)?;
        let group = dir.path().join("vm-7");
        let none = CpuControl::default();
        let some = control(None, None, &[2, 3]);

        // A kernel without the controller: nothing to name.
        assert_eq!(none.cpuset_line(&group), "\n");
        std::fs::write(dir.path().join("cpuset.cpus.effective"), "0-5\n").map_err(failed)?;
        assert_eq!(none.cpuset_line(&group), "0-5\n");
        assert_eq!(some.cpuset_line(&group), "2-3\n");
        Ok(())
    }

    #[test]
    fn only_sensible_values_are_accepted() {
        assert!(control(Some(200), Some(1), &[0, 5]).validate(2).is_ok());
        assert!(control(Some(201), None, &[]).validate(2).is_err());
        assert!(control(Some(0), None, &[]).validate(2).is_err());
        assert!(control(None, Some(0), &[]).validate(2).is_err());
        assert!(control(None, Some(10_001), &[]).validate(2).is_err());
        assert!(control(None, None, &[3, 3]).validate(2).is_err());
        assert!(control(None, None, &[4, 2]).validate(2).is_err());
        assert!(control(None, None, &[9000]).validate(2).is_err());

        assert!(control(None, None, &[0, 5]).ensure_fits(6).is_ok());
        assert!(control(None, None, &[0, 6]).ensure_fits(6).is_err());
    }

    #[test]
    fn workloads_without_settings_stay_as_they_were_stored() {
        let text = serde_json::to_string(&CpuControl::default()).unwrap_or_default();
        assert_eq!(text, "{}");
    }
}
