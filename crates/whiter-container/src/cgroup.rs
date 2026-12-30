//! One cgroup per workload, which limits everything below it. Containers cannot see or change it.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use whiter_core::{ContainerUsage, CoreError, CoreResult, CpuControl, Traffic};
use whiter_storage::process::io_error;

const MOUNT: &str = "/sys/fs/cgroup";
const PARENT: &str = "whiter";
const CONTROLLERS: &str = "+cpu +memory +pids";
/// Enough for large services, while a fork bomb cannot use up the process ids of the host.
const MAX_PROCESSES: u32 = 16_384;
const REMOVE_ATTEMPTS: u32 = 50;
const REMOVE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub vcpus: u16,
    pub memory_mib: u64,
    pub cpu: CpuControl,
}

#[derive(Debug, Clone)]
pub struct Cgroup {
    /// Relative to the root of the hierarchy.
    name: String,
}

/// Checks that the host uses cgroups v2 only.
pub fn check_host() -> CoreResult<()> {
    if Path::new(MOUNT).join("cgroup.controllers").exists() {
        return Ok(());
    }
    Err(CoreError::Validation(format!(
        "containers need cgroups v2 mounted at {MOUNT}"
    )))
}

impl Cgroup {
    pub fn new(vmid: u32) -> Self {
        Self {
            name: format!("{PARENT}/{vmid}"),
        }
    }

    /// Path relative to the root of the hierarchy, without a leading slash.
    pub fn name(&self) -> &str {
        &self.name
    }

    fn path(&self) -> PathBuf {
        Path::new(MOUNT).join(&self.name)
    }

    /// Creates the group, or adjusts the limits of an existing one.
    pub fn create(&self, limits: Limits) -> CoreResult<()> {
        let parent = Path::new(MOUNT).join(PARENT);
        for dir in [Path::new(MOUNT), &parent] {
            create_dir(dir)?;
            let file = dir.join("cgroup.subtree_control");
            std::fs::write(&file, CONTROLLERS).map_err(io_error("write", &file))?;
            // Not every kernel has it, and only pinning needs it.
            let _ = std::fs::write(&file, "+cpuset");
        }
        create_dir(&self.path())?;
        self.set(limits)?;
        self.write("pids.max", &MAX_PROCESSES.to_string())
    }

    /// Applies new limits to whatever is running.
    pub fn set(&self, limits: Limits) -> CoreResult<()> {
        let bytes = limits.memory_mib.saturating_mul(1024 * 1024);
        // Shrinking below this would make the kernel kill processes.
        let in_use = self.memory_stat("anon").unwrap_or(0);
        if in_use > bytes {
            return Err(CoreError::Conflict(format!(
                "the workload is using {} MiB of memory",
                in_use.div_ceil(1024 * 1024)
            )));
        }
        self.write("cpu.max", &limits.cpu.max(Some(limits.vcpus)))?;
        self.write("cpu.weight", &limits.cpu.weight())?;
        if self.path().join("cpuset.cpus").exists() {
            let cores = limits.cpu.cpuset_line(&self.path());
            self.write("cpuset.cpus", &cores)?;
        } else if !limits.cpu.cores.is_empty() {
            return Err(CoreError::Hypervisor(
                "this host cannot keep workloads on chosen cores".to_owned(),
            ));
        }
        self.write("memory.max", &bytes.to_string())?;
        // Swapping would let a workload use more than its project has.
        if self.path().join("memory.swap.max").exists() {
            self.write("memory.swap.max", "0")?;
        }
        Ok(())
    }

    pub fn exists(&self) -> bool {
        self.path().exists()
    }

    pub fn usage(&self) -> CoreResult<ContainerUsage> {
        if !self.exists() {
            return Ok(ContainerUsage::default());
        }
        let number = |text: &str| text.trim().parse().unwrap_or(0);
        Ok(ContainerUsage {
            cpu_usec: field(&self.read("cpu.stat")?, "usage_usec").unwrap_or(0),
            memory_bytes: number(&self.read("memory.current")?),
            processes: number(&self.read("pids.current")?),
            traffic: Traffic::default(),
        })
    }

    fn memory_stat(&self, name: &str) -> Option<u64> {
        field(&self.read("memory.stat").ok()?, name)
    }

    /// Kills every process in the group.
    pub fn kill(&self) -> CoreResult<()> {
        if self.exists() {
            self.write("cgroup.kill", "1")?;
        }
        Ok(())
    }

    /// Removes the group with its descendants, once the last process has ended.
    pub async fn remove(&self) -> CoreResult<()> {
        let path = self.path();
        for _ in 0..REMOVE_ATTEMPTS {
            match remove_tree(&path) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == ErrorKind::ResourceBusy => {
                    tokio::time::sleep(REMOVE_INTERVAL).await;
                }
                Err(err) => return Err(io_error("remove", &path)(err)),
            }
        }
        Err(CoreError::Hypervisor(format!(
            "processes in {} do not end",
            path.display()
        )))
    }

    fn read(&self, file: &str) -> CoreResult<String> {
        let path = self.path().join(file);
        std::fs::read_to_string(&path).map_err(io_error("read", &path))
    }

    fn write(&self, file: &str, value: &str) -> CoreResult<()> {
        let path = self.path().join(file);
        std::fs::write(&path, value).map_err(io_error("write", &path))
    }
}

fn create_dir(path: &Path) -> CoreResult<()> {
    match std::fs::create_dir(path) {
        Err(err) if err.kind() != ErrorKind::AlreadyExists => Err(io_error("create", path)(err)),
        _ => Ok(()),
    }
}

/// The files of a cgroup cannot be deleted, only empty groups as a whole.
fn remove_tree(path: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_tree(&entry.path())?;
        }
    }
    match std::fs::remove_dir(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Value from a file with one `name value` pair per line.
fn field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.trim().parse().ok())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics_are_read_by_exact_name() {
        let text = "usage_usec 12\nanon_thp 5\nanon 7\n";
        assert_eq!(field(text, "anon"), Some(7));
        assert_eq!(field(text, "usage_usec"), Some(12));
        assert_eq!(field(text, "usec"), None);
    }
}
