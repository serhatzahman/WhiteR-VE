//! One thin logical volume per disk.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use whiter_core::{CoreError, CoreResult, StorageKind};

use crate::pool::{StorageBackend, VolumeState, remove_with_retries, wait_for_device};
use crate::process::run;
use crate::volume::Volume;

const COMPLETE_TAG: &str = "whiter.complete";
const MISSING: &str = "Failed to find logical volume";

/// Separates the name of a volume from that of its snapshot, which is a volume of its own.
const SNAPSHOT_SEPARATOR: char = '.';
/// Stands in for the name of a snapshot while a volume is being replaced.
const RESTORED: &str = "restored";

pub(crate) struct LvmThin {
    volume_group: String,
    thin_pool: String,
}

impl LvmThin {
    pub(crate) fn new(volume_group: &str, thin_pool: &str) -> Self {
        Self {
            volume_group: volume_group.to_owned(),
            thin_pool: thin_pool.to_owned(),
        }
    }

    fn full_name(&self, name: &str) -> String {
        format!("{}/{name}", self.volume_group)
    }

    fn device(&self, name: &str) -> PathBuf {
        Path::new("/dev").join(&self.volume_group).join(name)
    }

    /// Name of a volume that belongs to another one.
    fn companion(name: &str, suffix: &str) -> String {
        format!("{name}{SNAPSHOT_SEPARATOR}{suffix}")
    }

    /// Names of all volumes, oldest first.
    async fn names(&self) -> CoreResult<Vec<String>> {
        let filter = format!("pool_lv={}", self.thin_pool);
        let args = ["--noheadings", "-o", "lv_name", "-O", "lv_time", "-S"];
        let args = [&args[..], &[&filter, &self.volume_group]].concat();
        let output = lvm("lvs", &args).await?;
        Ok(output.lines().map(|line| line.trim().to_owned()).collect())
    }

    async fn remove(&self, name: &str) -> CoreResult<()> {
        let args = ["--yes", "--quiet", &self.full_name(name)];
        remove_with_retries("lvremove", &args, Some(MISSING)).await
    }

    /// Fields of one volume.
    async fn report(&self, fields: &str, name: &str) -> CoreResult<Vec<String>> {
        let args = [
            "--noheadings",
            "--units",
            "b",
            "--nosuffix",
            "--separator",
            "|",
        ];
        let full_name = self.full_name(name);
        let output = lvm("lvs", &[&args[..], &["-o", fields, &full_name]].concat()).await?;
        Ok(output
            .trim()
            .split('|')
            .map(|field| field.trim().to_owned())
            .collect())
    }
}

async fn lvm(program: &str, args: &[&str]) -> CoreResult<String> {
    run(Path::new(program), args, None).await
}

#[async_trait]
impl StorageBackend for LvmThin {
    fn kind(&self) -> StorageKind {
        StorageKind::LvmThin
    }

    fn volume(&self, name: &str) -> Volume {
        Volume::Block(self.device(name))
    }

    async fn check(&self) -> CoreResult<()> {
        let fields = self.report("lv_layout,zero", &self.thin_pool).await?;
        match fields.as_slice() {
            [layout, _] if !layout.contains("pool") => Err(CoreError::Validation(format!(
                "{} is not a thin pool",
                self.full_name(&self.thin_pool)
            ))),
            [_, zero] if zero == "zero" => Ok(()),
            // Otherwise a new disk shows what a deleted one of another project contained.
            _ => Err(CoreError::Validation(format!(
                "{} does not zero new blocks, run lvchange --zero y",
                self.full_name(&self.thin_pool)
            ))),
        }
    }

    async fn state(&self, name: &str) -> CoreResult<VolumeState> {
        match self.report("lv_tags", name).await {
            Ok(tags)
                if tags
                    .iter()
                    .any(|tags| tags.split(',').any(|t| t == COMPLETE_TAG)) =>
            {
                Ok(VolumeState::Complete)
            }
            Ok(_) => Ok(VolumeState::Incomplete),
            Err(CoreError::Hypervisor(reason)) if reason.contains(MISSING) => {
                Ok(VolumeState::Missing)
            }
            Err(err) => Err(err),
        }
    }

    async fn set_complete(&self, name: &str, complete: bool) -> CoreResult<()> {
        let option = if complete { "--addtag" } else { "--deltag" };
        lvm("lvchange", &[option, COMPLETE_TAG, &self.full_name(name)])
            .await
            .map(|_| ())
    }

    async fn allocate(&self, name: &str, bytes: u64) -> CoreResult<()> {
        let size = format!("{bytes}b");
        let pool = self.full_name(&self.thin_pool);
        let args = ["--yes", "--quiet", "--thin", "-V", &size, "-n", name, &pool];
        lvm("lvcreate", &args).await?;
        wait_for_device(&self.device(name)).await
    }

    async fn delete(&self, name: &str) -> CoreResult<()> {
        let prefix = Self::companion(name, "");
        for companion in self.names().await? {
            if companion.starts_with(&prefix) {
                self.remove(&companion).await?;
            }
        }
        self.remove(name).await
    }

    async fn list(&self, prefix: &str) -> CoreResult<Vec<String>> {
        let mut names: Vec<String> = Vec::new();
        for name in self.names().await? {
            // The volume itself can be missing after an interrupted attempt to restore it.
            let (volume, _) = name.split_once(SNAPSHOT_SEPARATOR).unwrap_or((&name, ""));
            if volume.starts_with(prefix) {
                names.push(volume.to_owned());
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    async fn seal(&self, name: &str) -> CoreResult<()> {
        let fields = self.report("lv_permissions", name).await?;
        // Repeating the change is an error for LVM.
        if fields.iter().any(|permissions| permissions == "read-only") {
            return Ok(());
        }
        lvm("lvchange", &["-pr", &self.full_name(name)])
            .await
            .map(|_| ())
    }

    async fn clone_linked(&self, base: &str, name: &str) -> CoreResult<()> {
        // Thin snapshots are not activated by default.
        let args = ["--yes", "--quiet", "-kn", "-ay", "-prw", "-n", name, "-s"];
        lvm("lvcreate", &[&args[..], &[&self.full_name(base)]].concat()).await?;
        wait_for_device(&self.device(name)).await
    }

    async fn snapshots(&self, name: &str) -> CoreResult<Vec<String>> {
        let prefix = Self::companion(name, "");
        let names = self.names().await?;
        Ok(names
            .iter()
            .filter_map(|name| name.strip_prefix(&prefix))
            .filter(|snapshot| *snapshot != RESTORED)
            .map(str::to_owned)
            .collect())
    }

    async fn take_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        // It is never used directly, so it does not have to become a device.
        let snapshot = Self::companion(name, snapshot);
        let args = ["--yes", "--quiet", "-ky", "-an", "-pr", "-n", &snapshot];
        let origin = self.full_name(name);
        lvm("lvcreate", &[&args[..], &["-s", &origin]].concat())
            .await
            .map(|_| ())
    }

    /// The old volume only goes once there is another one to take its place.
    async fn restore_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        let restored = Self::companion(name, RESTORED);
        self.remove(&restored).await?;
        let source = self.full_name(&Self::companion(name, snapshot));
        let args = ["--yes", "--quiet", "-kn", "-ay", "-prw", "--addtag"];
        let names = [COMPLETE_TAG, "-n", &restored, "-s", &source];
        lvm("lvcreate", &[&args[..], &names].concat()).await?;
        self.remove(name).await?;
        self.finish_restore(name).await
    }

    async fn finish_restore(&self, name: &str) -> CoreResult<()> {
        if self.state(name).await? != VolumeState::Missing {
            return Ok(());
        }
        let restored = self.full_name(&Self::companion(name, RESTORED));
        lvm("lvrename", &[&restored, &self.full_name(name)]).await?;
        wait_for_device(&self.device(name)).await
    }

    async fn delete_snapshot(&self, name: &str, snapshot: &str) -> CoreResult<()> {
        self.remove(&Self::companion(name, snapshot)).await
    }

    async fn open_snapshot(&self, name: &str, snapshot: &str, view: &str) -> CoreResult<Volume> {
        self.clone_linked(&Self::companion(name, snapshot), view)
            .await?;
        Ok(self.volume(view))
    }

    async fn grow(&self, name: &str, bytes: u64) -> CoreResult<()> {
        let fields = self.report("lv_size", name).await?;
        let size = fields.first().and_then(|size| size.parse::<u64>().ok());
        let size =
            size.ok_or_else(|| CoreError::Hypervisor("unexpected output of lvs".to_owned()))?;
        if size >= bytes {
            return Ok(());
        }
        let (size, full_name) = (format!("{bytes}b"), self.full_name(name));
        lvm("lvextend", &["--yes", "--quiet", "-L", &size, &full_name])
            .await
            .map(|_| ())
    }

    async fn usage(&self) -> CoreResult<(u64, u64)> {
        let fields = self.report("lv_size,data_percent", &self.thin_pool).await?;
        let [size, used_percent] = fields.as_slice() else {
            return Err(CoreError::Hypervisor("unexpected output of lvs".to_owned()));
        };
        let total: u64 = size
            .parse()
            .map_err(|_| CoreError::Hypervisor(format!("unexpected size of a pool: {size}")))?;
        Ok((total, available(total, used_percent)))
    }
}

/// `used_percent` has two decimals and depends on no locale.
fn available(total: u64, used_percent: &str) -> u64 {
    let (whole, fraction) = used_percent.split_once('.').unwrap_or((used_percent, "0"));
    let whole: u64 = whole.parse().unwrap_or(0);
    let fraction: u64 = format!("{fraction:0<2}")
        .get(..2)
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0);
    let used = u128::from(total) * u128::from(whole * 100 + fraction) / 10_000;
    total.saturating_sub(u64::try_from(used).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_space_follows_from_the_used_percentage() {
        assert_eq!(available(10_000, "0.00"), 10_000);
        assert_eq!(available(10_000, "12.34"), 8_766);
        assert_eq!(available(10_000, "7.5"), 9_250);
        assert_eq!(available(10_000, "100.00"), 0);
        assert_eq!(available(10_000, ""), 10_000);
    }
}
