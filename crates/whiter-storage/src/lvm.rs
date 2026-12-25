//! One thin logical volume per disk.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use whiter_core::{CoreError, CoreResult, StorageKind};

use crate::pool::{StorageBackend, VolumeState, remove_with_retries, wait_for_device};
use crate::process::run;
use crate::volume::Volume;

const COMPLETE_TAG: &str = "whiter.complete";
const MISSING: &str = "Failed to find logical volume";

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
        let args = ["--yes", "--quiet", &self.full_name(name)];
        remove_with_retries("lvremove", &args, MISSING).await
    }

    async fn list(&self, prefix: &str) -> CoreResult<Vec<String>> {
        let filter = format!("pool_lv={}", self.thin_pool);
        let args = ["--noheadings", "-o", "lv_name", "-S", &filter];
        let output = lvm("lvs", &[&args[..], &[&self.volume_group]].concat()).await?;
        Ok(output
            .lines()
            .map(str::trim)
            .filter(|name| name.starts_with(prefix))
            .map(str::to_owned)
            .collect())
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
