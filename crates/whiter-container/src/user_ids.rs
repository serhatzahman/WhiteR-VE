//! Ranges of host user and group ids for user namespaces.
//!
//! No two workloads share a range, so that even a process that escapes from its container has no
//! rights on the files and processes of another one, let alone on those of the host.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use whiter_core::{CoreError, CoreResult};
use whiter_storage::process::{io_error, write_private};

/// Ids of one container, from its root user up.
pub const RANGE: u32 = 65_536;
/// Above what `useradd` hands out, which ends at 600,100,000.
const FIRST: u32 = 1_000_000_000;
/// Number of containers and stacks a host can have.
pub const SLOTS: u32 = 4096;
const FILE: &str = "slot";
const FILES_OF_SHADOW: [&str; 2] = ["/etc/subuid", "/etc/subgid"];

/// Hands out ranges, remembering them in the state directory of each workload.
#[derive(Debug)]
pub struct UserIds {
    /// Directories with one state directory per workload.
    roots: Vec<PathBuf>,
    gate: Mutex<()>,
}

/// Number of a range, unique among the workloads of this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot(u32);

impl Slot {
    pub fn index(self) -> u32 {
        self.0
    }

    /// Host id of the root user in the container.
    pub fn first_id(self) -> u32 {
        FIRST + self.0 * RANGE
    }

    /// The slot of the workload with this state directory.
    pub fn read(state_dir: &Path) -> CoreResult<Option<Self>> {
        let path = state_dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => other.map_err(io_error("read", &path))?,
        };
        let index = text.trim().parse().ok().filter(|index| *index < SLOTS);
        index.map(|index| Some(Self(index))).ok_or_else(|| {
            CoreError::Hypervisor(format!("{} does not contain a slot", path.display()))
        })
    }
}

impl UserIds {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            gate: Mutex::default(),
        }
    }

    /// Returns the slot of a workload, choosing a free one if it has none yet.
    ///
    /// Stacks keep their slot when they move to another host. Starting from the number of the
    /// workload, which is unique in the cluster, makes it likely to be free there as well.
    pub fn assign(&self, state_dir: &Path, vmid: u32) -> CoreResult<Slot> {
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = Slot::read(state_dir)? {
            return Ok(slot);
        }
        let used = self.used()?;
        let slot = (0..SLOTS)
            .map(|offset| Slot((vmid % SLOTS + offset) % SLOTS))
            .find(|slot| !used.contains(slot))
            .ok_or_else(|| {
                CoreError::Conflict(format!("this host already has {SLOTS} containers"))
            })?;
        write_private(&state_dir.join(FILE), slot.0.to_string().as_bytes())?;
        Ok(slot)
    }

    /// Checks that no other workload has the slot that this one had on another host.
    pub fn keep(&self, state_dir: &Path) -> CoreResult<()> {
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = Slot::read(state_dir)? else {
            return Ok(());
        };
        let owners = self.used()?.into_iter().filter(|used| *used == slot);
        if owners.count() <= 1 {
            return Ok(());
        }
        Err(CoreError::Conflict(
            "the range of user ids of the stack belongs to another workload on this host"
                .to_owned(),
        ))
    }

    fn used(&self) -> CoreResult<Vec<Slot>> {
        let mut used = Vec::new();
        for root in &self.roots {
            let entries = match std::fs::read_dir(root) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                other => other.map_err(io_error("list", root))?,
            };
            for entry in entries {
                let dir = entry.map_err(io_error("list", root))?.path();
                // An unreadable slot must not be given away twice.
                used.extend(Slot::read(&dir)?);
            }
        }
        Ok(used)
    }
}

/// Gives everything below `dir` that belongs to users of one slot to the same users of another.
/// Nobody else may change the directory meanwhile.
pub fn hand_over(dir: &Path, from: Slot, to: Slot) -> CoreResult<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, lchown};

    let translate = |id: u32| {
        let inner = id.checked_sub(from.first_id()).filter(|id| *id < RANGE);
        inner.map(|inner| to.first_id() + inner)
    };
    let mut left = vec![dir.to_owned()];
    while let Some(path) = left.pop() {
        let metadata = std::fs::symlink_metadata(&path).map_err(io_error("inspect", &path))?;
        let (owner, group) = (translate(metadata.uid()), translate(metadata.gid()));
        if owner.is_some() || group.is_some() {
            lchown(&path, owner, group).map_err(io_error("change the owner of", &path))?;
            // Which takes some of the permissions away.
            if !metadata.is_symlink() {
                std::fs::set_permissions(
                    &path,
                    std::fs::Permissions::from_mode(metadata.mode() & 0o7777),
                )
                .map_err(io_error("protect", &path))?;
            }
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(&path).map_err(io_error("list", &path))? {
                left.push(entry.map_err(io_error("list", &path))?.path());
            }
        }
    }
    Ok(())
}

/// Checks that the superuser may use all ranges, which `newuidmap` insists on.
pub fn check_host() -> CoreResult<()> {
    for file in FILES_OF_SHADOW {
        let path = Path::new(file);
        let text = std::fs::read_to_string(path).map_err(io_error("read", path))?;
        if !text.lines().any(covers_all_slots) {
            return Err(CoreError::Validation(format!(
                "{file} needs the line root:{FIRST}:{}",
                SLOTS * RANGE
            )));
        }
    }
    Ok(())
}

fn covers_all_slots(line: &str) -> bool {
    let mut fields = line.trim().split(':');
    let owner = fields.next();
    let mut number = || fields.next().and_then(|field| field.parse::<u64>().ok());
    let (Some(first), Some(count)) = (number(), number()) else {
        return false;
    };
    let last = u64::from(FIRST) + u64::from(SLOTS) * u64::from(RANGE);
    matches!(owner, Some("root" | "0")) && first <= u64::from(FIRST) && first + count >= last
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn slots_are_unique_and_reused() -> TestResult {
        let dir = tempfile::tempdir()?;
        let roots = [dir.path().join("a"), dir.path().join("b")];
        let state = |root: usize, name: &str| -> std::io::Result<PathBuf> {
            let root = roots.get(root).ok_or(std::io::ErrorKind::NotFound)?;
            let path = root.join(name);
            std::fs::create_dir_all(&path)?;
            Ok(path)
        };
        let ids = UserIds::new(vec![dir.path().join("a"), dir.path().join("b")]);
        let first = state(0, "1")?;
        assert_eq!(ids.assign(&first, 100)?, Slot(100));
        assert_eq!(ids.assign(&first, 7)?, Slot(100));
        assert_eq!(ids.assign(&state(1, "2")?, 101)?, Slot(101));
        let third = ids.assign(&state(0, "3")?, 100 + SLOTS)?;
        assert_eq!(third.first_id(), FIRST + 102 * RANGE);
        assert_eq!(ids.assign(&state(1, "4")?, SLOTS - 1)?, Slot(SLOTS - 1));
        assert_eq!(ids.assign(&state(1, "5")?, SLOTS - 1)?, Slot(0));

        let arrived = state(1, "6")?;
        ids.keep(&arrived)?;
        std::fs::write(arrived.join(FILE), "200")?;
        ids.keep(&arrived)?;
        std::fs::write(arrived.join(FILE), "100")?;
        assert!(ids.keep(&arrived).is_err());
        std::fs::remove_dir_all(&first)?;
        ids.keep(&arrived)?;

        let broken = state(0, "7")?;
        std::fs::write(broken.join(FILE), "x")?;
        assert!(ids.assign(&state(0, "8")?, 1).is_err());
        Ok(())
    }

    #[test]
    fn only_ids_of_the_slot_are_handed_over() -> TestResult {
        use std::os::unix::fs::{MetadataExt, symlink};

        // Tests have no right to change owners, so nothing here may need it.
        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("a"))?;
        std::fs::write(dir.path().join("a/file"), "x")?;
        symlink("/nowhere", dir.path().join("a/link"))?;
        let before = dir.path().join("a/file").metadata()?;
        hand_over(dir.path(), Slot(1), Slot(2))?;
        let after = dir.path().join("a/file").metadata()?;
        assert_eq!((before.uid(), before.mode()), (after.uid(), after.mode()));
        assert!(hand_over(&dir.path().join("b"), Slot(1), Slot(2)).is_err());
        Ok(())
    }

    #[test]
    fn subordinate_ids_must_cover_every_slot() {
        assert!(covers_all_slots("root:1000000000:268435456"));
        assert!(covers_all_slots("0:100000:4000000000"));
        assert!(!covers_all_slots("root:100000:65536"));
        assert!(!covers_all_slots("user:1000000000:268435456"));
        assert!(!covers_all_slots("root:1000000001:268435456"));
        assert!(!covers_all_slots(""));
    }
}
