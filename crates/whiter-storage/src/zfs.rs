//! One sparse zvol per disk.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use whiter_core::{CoreError, CoreResult, StorageKind};

use crate::pool::{
    GOLDEN_SNAPSHOT, StorageBackend, VolumeState, remove_with_retries, wait_for_device,
};
use crate::process::run;
use crate::volume::Volume;

/// User property telling whether the content is complete. A clone does not inherit it.
const STATE_PROPERTY: &str = "whiter:state";
const COMPLETE: &str = "whiter:state=complete";
const INCOMPLETE: &str = "whiter:state=incomplete";
const MISSING: &str = "does not exist";
const NO_SNAPSHOT: &str = "could not find any snapshots to destroy";

pub(crate) struct Zfs {
    dataset: String,
}

impl Zfs {
    pub(crate) fn new(dataset: &str) -> Self {
        Self {
            dataset: dataset.to_owned(),
        }
    }

    fn zvol(&self, name: &str) -> String {
        format!("{}/{name}", self.dataset)
    }

    fn device(&self, name: &str) -> PathBuf {
        Path::new("/dev/zvol").join(self.zvol(name))
    }
}

async fn zfs(args: &[&str]) -> CoreResult<String> {
    run(Path::new("zfs"), args, None).await
}

fn parse_number(text: Option<&str>) -> CoreResult<u64> {
    text.and_then(|text| text.trim().parse().ok())
        .ok_or_else(|| CoreError::Hypervisor("unexpected output of zfs".to_owned()))
}

#[async_trait]
impl StorageBackend for Zfs {
    fn kind(&self) -> StorageKind {
        StorageKind::Zfs
    }

    fn volume(&self, name: &str) -> Volume {
        Volume::Block(self.device(name))
    }

    async fn check(&self) -> CoreResult<()> {
        zfs(&[
            "list",
            "-H",
            "-t",
            "filesystem",
            "-o",
            "name",
            &self.dataset,
        ])
        .await
        .map(|_| ())
    }

    async fn state(&self, name: &str) -> CoreResult<VolumeState> {
        let zvol = self.zvol(name);
        match zfs(&["get", "-H", "-o", "value", STATE_PROPERTY, &zvol]).await {
            Ok(value) if value.trim() == "complete" => Ok(VolumeState::Complete),
            Ok(_) => Ok(VolumeState::Incomplete),
            Err(CoreError::Hypervisor(reason)) if reason.contains(MISSING) => {
                Ok(VolumeState::Missing)
            }
            Err(err) => Err(err),
        }
    }

    async fn set_complete(&self, name: &str, complete: bool) -> CoreResult<()> {
        let value = if complete { COMPLETE } else { INCOMPLETE };
        zfs(&["set", value, &self.zvol(name)]).await.map(|_| ())
    }

    async fn allocate(&self, name: &str, bytes: u64) -> CoreResult<()> {
        let size = bytes.to_string();
        let zvol = self.zvol(name);
        zfs(&["create", "-s", "-V", &size, "-o", INCOMPLETE, &zvol]).await?;
        wait_for_device(&self.device(name)).await
    }

    async fn delete(&self, name: &str) -> CoreResult<()> {
        // `-r` includes the golden snapshot, but fails if there are clones of it.
        remove_with_retries("zfs", &["destroy", "-r", &self.zvol(name)], Some(MISSING)).await
    }

    async fn list(&self, prefix: &str) -> CoreResult<Vec<String>> {
        let args = ["list", "-H", "-t", "volume", "-d", "1", "-o", "name"];
        let output = zfs(&[&args[..], &[&self.dataset]].concat()).await?;
        Ok(output
            .lines()
            .filter_map(|line| line.rsplit('/').next())
            .filter(|name| name.starts_with(prefix))
            .map(str::to_owned)
            .collect())
    }

    async fn seal(&self, name: &str) -> CoreResult<()> {
        let zvol = self.zvol(name);
        let snapshot = format!("{zvol}@{GOLDEN_SNAPSHOT}");
        if let Err(err) = zfs(&["snapshot", &snapshot]).await
            && !err.to_string().contains("already exists")
        {
            return Err(err);
        }
        zfs(&["set", "readonly=on", &zvol]).await.map(|_| ())
    }

    async fn clone_linked(&self, base: &str, name: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{GOLDEN_SNAPSHOT}", self.zvol(base));
        zfs(&["clone", "-o", INCOMPLETE, &snapshot, &self.zvol(name)]).await?;
        wait_for_device(&self.device(name)).await
    }

    async fn snapshots(&self, name: &str) -> CoreResult<Vec<String>> {
        let args = ["list", "-H", "-t", "snapshot", "-d", "1", "-s", "createtxg"];
        let output = zfs(&[&args[..], &["-o", "name", &self.zvol(name)]].concat()).await?;
        let names = output
            .lines()
            .filter_map(|line| line.trim().split_once('@'));
        Ok(names.map(|(_, snapshot)| snapshot.to_owned()).collect())
    }

    async fn take_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        zfs(&["snapshot", &format!("{}@{snapshot}", self.zvol(name))])
            .await
            .map(|_| ())
    }

    fn restores_only_newest(&self) -> bool {
        true
    }

    async fn restore_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{snapshot}", self.zvol(name));
        // Nothing is missing here, so no message may count as success.
        remove_with_retries("zfs", &["rollback", &snapshot], None).await?;
        wait_for_device(&self.device(name)).await
    }

    async fn delete_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        let snapshot = format!("{}@{snapshot}", self.zvol(name));
        remove_with_retries("zfs", &["destroy", &snapshot], Some(NO_SNAPSHOT)).await
    }

    async fn open_snapshot(&self, name: &str, snapshot: &str, view: &str) -> CoreResult<Volume> {
        let snapshot = format!("{}@{snapshot}", self.zvol(name));
        zfs(&["clone", "-o", INCOMPLETE, &snapshot, &self.zvol(view)]).await?;
        wait_for_device(&self.device(view)).await?;
        Ok(self.volume(view))
    }

    async fn grow(&self, name: &str, bytes: u64) -> CoreResult<()> {
        let zvol = self.zvol(name);
        let args = ["get", "-H", "-p", "-o", "value", "volsize", &zvol];
        if parse_number(zfs(&args).await?.lines().next())? >= bytes {
            return Ok(());
        }
        zfs(&["set", &format!("volsize={bytes}"), &zvol])
            .await
            .map(|_| ())
    }

    async fn usage(&self) -> CoreResult<(u64, u64)> {
        let args = ["get", "-H", "-p", "-o", "value", "used,available"];
        let output = zfs(&[&args[..], &[&self.dataset]].concat()).await?;
        let mut lines = output.lines();
        let used = parse_number(lines.next())?;
        let available = parse_number(lines.next())?;
        Ok((used.saturating_add(available), available))
    }
}
