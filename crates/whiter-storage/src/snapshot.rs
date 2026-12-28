//! Snapshots of volumes, taken and restored by whatever the pool itself offers for it.
//!
//! Images in directories contain their snapshots, so QEMU has to take them. A running VM does
//! that itself, because nobody else may open its images. Everything else is up to the storage.

use serde_json::Value;
use whiter_core::{CoreError, CoreResult};

use crate::pool::{Pool, VolumeState};
use crate::process::run;
use crate::volume::{KEY_SECRET, Volume, image_options};

/// Keeps them apart from those the storage backends take for themselves.
const PREFIX: &str = "snap-";

/// Name of a snapshot within its pool.
pub fn snapshot_tag(snapshot: &str) -> String {
    format!("{PREFIX}{snapshot}")
}

/// What it takes to open a volume.
#[derive(Clone, Copy)]
pub struct VolumeAccess<'a> {
    pub name: &'a str,
    pub size_gib: u32,
    pub key: Option<&'a str>,
}

impl Pool {
    /// Whether whoever has a volume open has to take its snapshots.
    pub fn keeps_snapshots_in_images(&self) -> bool {
        matches!(self.volume(""), Volume::File(_))
    }

    async fn image_snapshot(
        &self,
        volume: VolumeAccess<'_>,
        action: &str,
        tag: &str,
    ) -> CoreResult<()> {
        self.on_image(volume, &["snapshot", "-q"], &[action, tag])
            .await
            .map(|_| ())
    }

    /// Runs `qemu-img` on an image nobody else has open.
    async fn on_image(
        &self,
        volume: VolumeAccess<'_>,
        command: &[&str],
        options: &[&str],
    ) -> CoreResult<String> {
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let node =
            self.volume(volume.name)
                .blockdev("volume", volume.size_gib, volume.key.is_some())?;
        let node = image_options(&node);
        let mut args = command.to_vec();
        if volume.key.is_some() {
            args.extend(["--object", &secret]);
        }
        args.push("--image-opts");
        args.extend(options);
        args.push(&node);
        run(self.qemu_img(), &args, volume.key).await
    }

    /// Size of an image as its user sees it.
    pub(crate) async fn image_size(&self, volume: VolumeAccess<'_>) -> CoreResult<u64> {
        let info = self
            .on_image(volume, &["info"], &["--output", "json"])
            .await?;
        virtual_size(&info)
    }

    pub(crate) async fn resize_image(
        &self,
        volume: VolumeAccess<'_>,
        size: &str,
    ) -> CoreResult<()> {
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let node =
            self.volume(volume.name)
                .blockdev("volume", volume.size_gib, volume.key.is_some())?;
        let node = image_options(&node);
        let mut args = vec!["resize", "-q"];
        if volume.key.is_some() {
            args.extend(["--object", &secret]);
        }
        args.extend(["--image-opts", &node, size]);
        run(self.qemu_img(), &args, volume.key).await.map(|_| ())
    }

    /// Names of the snapshots of a volume, oldest first.
    pub async fn snapshots(&self, volume: VolumeAccess<'_>) -> CoreResult<Vec<String>> {
        let tags = if self.keeps_snapshots_in_images() {
            let info = self
                .on_image(volume, &["info"], &["--output", "json"])
                .await?;
            image_tags(&info)?
        } else {
            self.backend().snapshots(volume.name).await?
        };
        let names = tags.iter().filter_map(|tag| tag.strip_prefix(PREFIX));
        Ok(names.map(str::to_owned).collect())
    }

    /// Keeps the current content of a volume. Nobody may write to it meanwhile.
    pub async fn take_snapshot(&self, volume: VolumeAccess<'_>, snapshot: &str) -> CoreResult<()> {
        if self.state(volume.name).await? != VolumeState::Complete {
            return Err(CoreError::Conflict(format!(
                "volume {} is not complete",
                volume.name
            )));
        }
        let tag = snapshot_tag(snapshot);
        if self.keeps_snapshots_in_images() {
            // Images can have several with the same name.
            let known = self.snapshots(volume).await?;
            if known.iter().any(|known| known == snapshot) {
                return Err(CoreError::Conflict(format!(
                    "volume {} already has a snapshot {snapshot}",
                    volume.name
                )));
            }
            return self.image_snapshot(volume, "-c", &tag).await;
        }
        self.backend().take_snapshot(volume.name, &tag).await
    }

    /// Checks that a snapshot can be restored, before anything changes.
    pub async fn check_restore(&self, volume: VolumeAccess<'_>, snapshot: &str) -> CoreResult<()> {
        if !self.keeps_snapshots_in_images() {
            // An earlier attempt may have been interrupted.
            self.backend().finish_restore(volume.name).await?;
        }
        let known = self.snapshots(volume).await?;
        let Some(index) = known.iter().position(|known| known == snapshot) else {
            return Err(CoreError::NotFound(format!(
                "volume {} has no snapshot {snapshot}",
                volume.name
            )));
        };
        let newer = known.get(index + 1..).unwrap_or_default();
        if self.backend().restores_only_newest() && !newer.is_empty() {
            return Err(CoreError::Conflict(format!(
                "this storage pool only goes back to the newest snapshot, delete {} first",
                newer.join(", ")
            )));
        }
        Ok(())
    }

    /// Gives a volume the content it had, but not a smaller size. The snapshot stays. Can be
    /// repeated if it was interrupted.
    pub async fn restore_snapshot(
        &self,
        volume: VolumeAccess<'_>,
        snapshot: &str,
    ) -> CoreResult<()> {
        let tag = snapshot_tag(snapshot);
        if self.keeps_snapshots_in_images() {
            self.image_snapshot(volume, "-a", &tag).await?;
        } else {
            self.backend().restore_snapshot(volume.name, &tag).await?;
        }
        // The snapshot can be from before the volume has grown.
        self.grow(volume).await
    }

    /// Succeeds if there is no such snapshot.
    pub async fn delete_snapshot(
        &self,
        volume: VolumeAccess<'_>,
        snapshot: &str,
    ) -> CoreResult<()> {
        let tag = snapshot_tag(snapshot);
        if !self.keeps_snapshots_in_images() {
            return self.backend().delete_snapshot(volume.name, &tag).await;
        }
        if self
            .snapshots(volume)
            .await?
            .iter()
            .any(|known| known == snapshot)
        {
            return self.image_snapshot(volume, "-d", &tag).await;
        }
        Ok(())
    }
}

fn virtual_size(info: &str) -> CoreResult<u64> {
    serde_json::from_str::<Value>(info)
        .ok()
        .and_then(|info| info.get("virtual-size")?.as_u64())
        .ok_or_else(|| CoreError::Hypervisor("unexpected output of qemu-img".to_owned()))
}

/// Reads the answer of `qemu-img info`, which lists them in the order they were taken in.
fn image_tags(info: &str) -> CoreResult<Vec<String>> {
    let info: Value = serde_json::from_str(info)
        .map_err(|_| CoreError::Hypervisor("unexpected output of qemu-img".to_owned()))?;
    let snapshots = info.get("snapshots").and_then(Value::as_array);
    Ok(snapshots
        .into_iter()
        .flatten()
        .filter_map(|snapshot| Some(snapshot.get("name")?.as_str()?.to_owned()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_read_from_the_description_of_an_image() -> CoreResult<()> {
        let info = r#"{"format": "qcow2", "snapshots": [
            {"id": "1", "name": "snap-first", "vm-state-size": 0},
            {"id": "2", "name": "golden", "vm-state-size": 0}]}"#;
        assert_eq!(image_tags(info)?, ["snap-first", "golden"]);
        assert!(image_tags(r#"{"format": "qcow2"}"#)?.is_empty());
        assert!(image_tags("x").is_err());
        assert_eq!(virtual_size(r#"{"virtual-size": 1073741824}"#)?, 1 << 30);
        assert!(virtual_size(info).is_err());
        Ok(())
    }
}
