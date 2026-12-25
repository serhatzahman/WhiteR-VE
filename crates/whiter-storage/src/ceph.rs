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
        let output = self
            .rbd(&["snap", "ls", "--format", "json", &self.image(name)])
            .await?;
        let snapshots: Value = serde_json::from_str(&output)
            .map_err(|_| CoreError::Hypervisor("unexpected output of rbd".to_owned()))?;
        Ok(snapshots
            .as_array()
            .into_iter()
            .flatten()
            .any(|snapshot| snapshot.get("name").and_then(Value::as_str) == Some(GOLDEN_SNAPSHOT)))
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
        if self.has_golden_snapshot(name).await? {
            // Fails if there are clones of it.
            let snapshot = format!("{image}@{GOLDEN_SNAPSHOT}");
            match self.rbd(&["snap", "unprotect", &snapshot]).await {
                Err(err) if !err.to_string().contains("not protected") => return Err(err),
                _ => {}
            }
            self.rbd(&["snap", "rm", "--no-progress", &snapshot])
                .await?;
        }
        let args = ["--id", &self.user, "rm", "--no-progress", &image];
        remove_with_retries("rbd", &args, MISSING).await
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

    async fn usage(&self) -> CoreResult<(u64, u64)> {
        let args = ["--id", &self.user, "df", "--format", "json"];
        let output = run(Path::new("ceph"), &args, None).await?;
        pool_usage(&output, &self.pool)
            .ok_or_else(|| CoreError::Hypervisor("unexpected output of ceph df".to_owned()))
    }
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
    fn usage_is_read_from_the_right_pool() {
        let report = r#"{"stats": {}, "pools": [
            {"name": "a", "stats": {"stored": 1, "max_avail": 2}},
            {"name": "vms", "stats": {"stored": 30, "max_avail": 70}}]}"#;
        assert_eq!(pool_usage(report, "vms"), Some((100, 70)));
        assert_eq!(pool_usage(report, "b"), None);
        assert_eq!(pool_usage("x", "vms"), None);
    }
}
