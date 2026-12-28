//! One RBD image per disk. QEMU talks to the cluster directly, so nothing is mapped on the host.

use std::path::Path;

use async_trait::async_trait;
use serde_json::Value;
use whiter_core::{CoreError, CoreResult, StorageKind};

use crate::pool::{GOLDEN_SNAPSHOT, StorageBackend, VolumeState, remove_with_retries};
use crate::process::run;
use crate::volume::Volume;

const STATE_KEY: &str = "whiter.state";
const MISSING: &str = "No such file or directory";

pub(crate) struct Ceph {
    user: String,
    pool: String,
}

impl Ceph {
    pub(crate) fn new(user: &str, pool: &str) -> Self {
        Self {
            user: user.to_owned(),
            pool: pool.to_owned(),
        }
    }

    fn image(&self, name: &str) -> String {
        format!("{}/{name}", self.pool)
    }

    async fn rbd(&self, args: &[&str]) -> CoreResult<String> {
        let user = ["--id", self.user.as_str()];
        run(Path::new("rbd"), &[&user[..], args].concat(), None).await
    }

    async fn has_golden_snapshot(&self, name: &str) -> CoreResult<bool> {
        let snapshots = self.snapshots(name).await?;
        Ok(snapshots.iter().any(|snapshot| snapshot == GOLDEN_SNAPSHOT))
    }

    async fn remove_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{snapshot}", self.image(name));
        let args = ["--id", &self.user, "snap", "rm", "--no-progress", &snapshot];
        remove_with_retries("rbd", &args, Some(MISSING)).await
    }
}

#[async_trait]
impl StorageBackend for Ceph {
    fn kind(&self) -> StorageKind {
        StorageKind::CephRbd
    }

    fn is_shared(&self) -> bool {
        true
    }

    fn volume(&self, name: &str) -> Volume {
        Volume::Rbd {
            user: self.user.clone(),
            pool: self.pool.clone(),
            image: name.to_owned(),
            snapshot: None,
        }
    }

    async fn check(&self) -> CoreResult<()> {
        self.rbd(&["ls", &self.pool]).await.map(|_| ())
    }

    async fn state(&self, name: &str) -> CoreResult<VolumeState> {
        let image = self.image(name);
        match self.rbd(&["image-meta", "get", &image, STATE_KEY]).await {
            Ok(value) if value.trim() == "complete" => return Ok(VolumeState::Complete),
            Ok(_) => return Ok(VolumeState::Incomplete),
            Err(CoreError::Hypervisor(reason)) if reason.contains(MISSING) => {}
            Err(err) => return Err(err),
        }
        // The message is the same for a missing image and a missing key.
        match self.rbd(&["info", &image]).await {
            Ok(_) => Ok(VolumeState::Incomplete),
            Err(CoreError::Hypervisor(reason)) if reason.contains(MISSING) => {
                Ok(VolumeState::Missing)
            }
            Err(err) => Err(err),
        }
    }

    async fn set_complete(&self, name: &str, complete: bool) -> CoreResult<()> {
        let value = if complete { "complete" } else { "incomplete" };
        self.rbd(&["image-meta", "set", &self.image(name), STATE_KEY, value])
            .await
            .map(|_| ())
    }

    async fn allocate(&self, name: &str, bytes: u64) -> CoreResult<()> {
        let size = format!("{bytes}B");
        self.rbd(&["create", "--size", &size, &self.image(name)])
            .await
            .map(|_| ())
    }

    async fn delete(&self, name: &str) -> CoreResult<()> {
        let image = self.image(name);
        if self.state(name).await? == VolumeState::Missing {
            return Ok(());
        }
        for snapshot in self.snapshots(name).await? {
            if snapshot == GOLDEN_SNAPSHOT {
                // Fails if there are clones of it.
                let golden = format!("{image}@{GOLDEN_SNAPSHOT}");
                match self.rbd(&["snap", "unprotect", &golden]).await {
                    Err(err) if !err.to_string().contains("not protected") => return Err(err),
                    _ => {}
                }
            }
            self.remove_snapshot(name, &snapshot).await?;
        }
        let args = ["--id", &self.user, "rm", "--no-progress", &image];
        remove_with_retries("rbd", &args, Some(MISSING)).await
    }

    async fn list(&self, prefix: &str) -> CoreResult<Vec<String>> {
        let output = self.rbd(&["ls", &self.pool]).await?;
        Ok(output
            .lines()
            .filter(|name| name.starts_with(prefix))
            .map(str::to_owned)
            .collect())
    }

    async fn seal(&self, name: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{GOLDEN_SNAPSHOT}", self.image(name));
        if !self.has_golden_snapshot(name).await? {
            self.rbd(&["snap", "create", &snapshot]).await?;
        }
        match self.rbd(&["snap", "protect", &snapshot]).await {
            Err(err) if !err.to_string().contains("already protected") => Err(err),
            _ => Ok(()),
        }
    }

    async fn clone_linked(&self, base: &str, name: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{GOLDEN_SNAPSHOT}", self.image(base));
        self.rbd(&["clone", &snapshot, &self.image(name)]).await?;
        // Image metadata, and with it the state, is copied from the snapshot.
        self.set_complete(name, false).await
    }

    async fn snapshots(&self, name: &str) -> CoreResult<Vec<String>> {
        let args = ["snap", "ls", "--format", "json", &self.image(name)];
        snapshot_names(&self.rbd(&args).await?)
            .ok_or_else(|| CoreError::Hypervisor("unexpected output of rbd".to_owned()))
    }

    async fn take_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{snapshot}", self.image(name));
        self.rbd(&["snap", "create", "--no-progress", &snapshot])
            .await
            .map(|_| ())
    }

    async fn restore_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{snapshot}", self.image(name));
        self.rbd(&["snap", "rollback", "--no-progress", &snapshot])
            .await
            .map(|_| ())
    }

    async fn delete_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        self.remove_snapshot(name, snapshot).await
    }

    async fn open_snapshot(&self, name: &str, snapshot: &str, _view: &str) -> CoreResult<Volume> {
        Ok(Volume::Rbd {
            user: self.user.clone(),
            pool: self.pool.clone(),
            image: name.to_owned(),
            snapshot: Some(snapshot.to_owned()),
        })
    }

    async fn grow(&self, name: &str, bytes: u64) -> CoreResult<()> {
        let image = self.image(name);
        let info = self.rbd(&["info", "--format", "json", &image]).await?;
        let size = image_bytes(&info)
            .ok_or_else(|| CoreError::Hypervisor("unexpected output of rbd".to_owned()))?;
        if size >= bytes {
            return Ok(());
        }
        let size = format!("{bytes}B");
        self.rbd(&["resize", "--no-progress", "--size", &size, &image])
            .await
            .map(|_| ())
    }

    async fn usage(&self) -> CoreResult<(u64, u64)> {
        let args = ["--id", &self.user, "df", "--format", "json"];
        let output = run(Path::new("ceph"), &args, None).await?;
        pool_usage(&output, &self.pool)
            .ok_or_else(|| CoreError::Hypervisor("unexpected output of ceph df".to_owned()))
    }
}

/// Names in the order the snapshots were taken in, which is that of their ids.
fn snapshot_names(list: &str) -> Option<Vec<String>> {
    let list: Value = serde_json::from_str(list).ok()?;
    let mut snapshots = Vec::new();
    for snapshot in list.as_array()? {
        let id = snapshot.get("id")?.as_u64()?;
        snapshots.push((id, snapshot.get("name")?.as_str()?.to_owned()));
    }
    snapshots.sort_unstable();
    Some(snapshots.into_iter().map(|(_, name)| name).collect())
}

fn image_bytes(info: &str) -> Option<u64> {
    let info: Value = serde_json::from_str(info).ok()?;
    info.get("size")?.as_u64()
}

/// `max_avail` already accounts for replication.
fn pool_usage(report: &str, name: &str) -> Option<(u64, u64)> {
    let report: Value = serde_json::from_str(report).ok()?;
    let pools = report.get("pools")?.as_array()?;
    let stats = pools
        .iter()
        .find(|pool| pool.get("name").and_then(Value::as_str) == Some(name))?
        .get("stats")?;
    let available = stats.get("max_avail")?.as_u64()?;
    let stored = stats.get("stored")?.as_u64()?;
    Some((stored.saturating_add(available), available))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_in_the_order_they_were_taken_in() {
        let list = r#"[{"id": 12, "name": "b"}, {"id": 4, "name": "golden"}]"#;
        assert_eq!(
            snapshot_names(list),
            Some(vec!["golden".to_owned(), "b".to_owned()])
        );
        assert_eq!(snapshot_names("[]"), Some(Vec::new()));
        assert_eq!(snapshot_names("{}"), None);
    }

    #[test]
    fn usage_is_read_from_the_right_pool() {
        let report = r#"{"stats": {}, "pools": [
            {"name": "a", "stats": {"stored": 1, "max_avail": 2}},
            {"name": "vms", "stats": {"stored": 30, "max_avail": 70}}]}"#;
        assert_eq!(pool_usage(report, "vms"), Some((100, 70)));
        assert_eq!(pool_usage(report, "b"), None);
        assert_eq!(pool_usage("x", "vms"), None);
    }
}
