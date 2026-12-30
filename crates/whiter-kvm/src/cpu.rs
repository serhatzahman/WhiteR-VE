//! Processor limits of virtual machines: every QEMU process sits in a cgroup of its own, next to
//! those of the containers, so that weights compare across all workloads of the host.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use whiter_core::{CoreError, CoreResult, CpuControl};

const MOUNT: &str = "/sys/fs/cgroup";
const PARENT: &str = "whiter";

#[derive(Debug, Clone)]
pub struct CpuGroup {
    root: PathBuf,
    vmid: u32,
}

impl CpuGroup {
    pub fn new(vmid: u32) -> Self {
        Self::below(Path::new(MOUNT), vmid)
    }

    /// A group below another hierarchy than that of the host, for tests.
    pub fn below(root: &Path, vmid: u32) -> Self {
        Self {
            root: root.to_owned(),
            vmid,
        }
    }

    fn path(&self) -> PathBuf {
        self.root.join(PARENT).join(format!("vm-{}", self.vmid))
    }

    /// Moves the process with all its threads into the group and applies the limits.
    pub fn adopt(&self, pid: u32, control: &CpuControl) -> CoreResult<()> {
        let parent = self.root.join(PARENT);
        create_dir(&parent)?;
        for dir in [self.root.as_path(), parent.as_path()] {
            write(&dir.join("cgroup.subtree_control"), "+cpu")?;
            // Not every kernel has it, and only pinning needs it.
            let _ = std::fs::write(dir.join("cgroup.subtree_control"), "+cpuset");
        }
        create_dir(&self.path())?;
        self.set(control)?;
        write(&self.path().join("cgroup.procs"), &pid.to_string())
    }

    /// Applies new limits to a group that exists.
    pub fn set(&self, control: &CpuControl) -> CoreResult<()> {
        let path = self.path();
        // The threads of a VM already limit it to its virtual processors.
        write(&path.join("cpu.max"), &control.max(None))?;
        write(&path.join("cpu.weight"), &control.weight())?;
        let cores = path.join("cpuset.cpus");
        if cores.exists() {
            write(&cores, &control.cpuset_line(&path))
        } else if control.cores.is_empty() {
            Ok(())
        } else {
            Err(CoreError::Hypervisor(
                "this host cannot keep workloads on chosen cores".to_owned(),
            ))
        }
    }

    pub fn exists(&self) -> bool {
        self.path().exists()
    }

    /// Removes the group of a VM that has ended. One that is still in use stays.
    pub fn remove(&self) {
        let _ = std::fs::remove_dir(self.path());
    }
}

fn create_dir(path: &Path) -> CoreResult<()> {
    match std::fs::create_dir(path) {
        Err(err) if err.kind() != ErrorKind::AlreadyExists => Err(failed("create", path, err)),
        _ => Ok(()),
    }
}

fn write(path: &Path, value: &str) -> CoreResult<()> {
    std::fs::write(path, value).map_err(|err| failed("write", path, err))
}

fn failed(action: &str, path: &Path, err: std::io::Error) -> CoreError {
    CoreError::Hypervisor(format!("failed to {action} {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn a_vm_gets_its_own_group_with_its_limits() -> CoreResult<()> {
        let dir = tempfile::tempdir().map_err(|err| CoreError::Hypervisor(err.to_string()))?;
        let group = CpuGroup::below(dir.path(), 104);
        let control = CpuControl {
            limit_percent: Some(250),
            weight: Some(50),
            cores: Vec::new(),
        };
        group.adopt(4242, &control)?;
        let path = dir.path().join("whiter").join("vm-104");
        assert_eq!(read(path.join("cpu.max")), "250000 100000");
        assert_eq!(read(path.join("cpu.weight")), "50");
        assert_eq!(read(path.join("cgroup.procs")), "4242");
        assert!(!path.join("cpuset.cpus").exists());

        group.set(&CpuControl::default())?;
        assert_eq!(read(path.join("cpu.max")), "max 100000");
        assert_eq!(read(path.join("cpu.weight")), "100");
        Ok(())
    }

    #[test]
    fn cores_need_a_kernel_that_can_pin() -> CoreResult<()> {
        let dir = tempfile::tempdir().map_err(|err| CoreError::Hypervisor(err.to_string()))?;
        let group = CpuGroup::below(dir.path(), 105);
        let pinned = CpuControl {
            cores: vec![0, 1, 4],
            ..CpuControl::default()
        };
        assert!(group.adopt(1, &pinned).is_err());

        // The kernel offers this file once the controller is on.
        let cores = dir.path().join("whiter").join("vm-105").join("cpuset.cpus");
        write(&cores, "")?;
        group.adopt(1, &pinned)?;
        assert_eq!(read(cores.clone()), "0-1,4\n");
        group.set(&CpuControl::default())?;
        assert_eq!(read(cores.clone()), "\n");

        // A running VM cannot be left without cores: it gets all of the host back by name.
        let above = dir.path().join("whiter").join("cpuset.cpus.effective");
        write(&above, "0-7\n")?;
        group.set(&pinned)?;
        group.set(&CpuControl::default())?;
        assert_eq!(read(cores), "0-7\n");
        Ok(())
    }
}
