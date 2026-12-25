//! Textual pool definitions, as given on the command line.

use std::path::PathBuf;
use std::str::FromStr;

use whiter_core::{CoreError, CoreResult};

/// Location of a storage pool.
///
/// Parsed from `zfs:tank/whiter`, `lvmthin:vg0/thinpool`, `rbd:vms`, `rbd:user@vms`, or the path
/// of a directory. `shared:/mnt/disks` is a directory on NFS, CephFS, or another file system that
/// all hosts of the cluster have mounted at a place of their choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolSpec {
    Directory(PathBuf),
    SharedDirectory(PathBuf),
    /// Dataset that holds one zvol per disk.
    Zfs {
        dataset: String,
    },
    LvmThin {
        volume_group: String,
        thin_pool: String,
    },
    /// Pool of the cluster described by `/etc/ceph/ceph.conf`.
    CephRbd {
        user: String,
        pool: String,
    },
}

/// The names become command arguments, so they must not look like options or contain separators.
fn is_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
}

impl FromStr for PoolSpec {
    type Err = CoreError;

    fn from_str(text: &str) -> CoreResult<Self> {
        let invalid = |expected: &str| {
            Err(CoreError::Validation(format!(
                "invalid storage location '{text}', expected {expected}"
            )))
        };
        if let Some(dataset) = text.strip_prefix("zfs:") {
            if !dataset.split('/').all(is_name) {
                return invalid("zfs:<pool>/<dataset>");
            }
            return Ok(Self::Zfs {
                dataset: dataset.to_owned(),
            });
        }
        if let Some(names) = text.strip_prefix("lvmthin:") {
            return match names.split_once('/') {
                Some((group, pool)) if is_name(group) && is_name(pool) => Ok(Self::LvmThin {
                    volume_group: group.to_owned(),
                    thin_pool: pool.to_owned(),
                }),
                _ => invalid("lvmthin:<volume group>/<thin pool>"),
            };
        }
        if let Some(names) = text.strip_prefix("rbd:") {
            let (user, pool) = names.split_once('@').unwrap_or(("admin", names));
            if !is_name(user) || !is_name(pool) {
                return invalid("rbd:<pool> or rbd:<user>@<pool>");
            }
            return Ok(Self::CephRbd {
                user: user.to_owned(),
                pool: pool.to_owned(),
            });
        }
        if let Some(path) = text.strip_prefix("shared:") {
            if !path.starts_with('/') {
                return invalid("shared:/<mounted directory>");
            }
            return Ok(Self::SharedDirectory(PathBuf::from(path)));
        }
        if text.is_empty() {
            return invalid("a path");
        }
        Ok(Self::Directory(PathBuf::from(text)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_are_parsed_and_checked() -> CoreResult<()> {
        assert_eq!(
            "zfs:tank/vm/disks".parse::<PoolSpec>()?,
            PoolSpec::Zfs {
                dataset: "tank/vm/disks".to_owned()
            }
        );
        assert_eq!(
            "lvmthin:vg0/thin".parse::<PoolSpec>()?,
            PoolSpec::LvmThin {
                volume_group: "vg0".to_owned(),
                thin_pool: "thin".to_owned()
            }
        );
        assert_eq!(
            "rbd:whiter@vms".parse::<PoolSpec>()?,
            PoolSpec::CephRbd {
                user: "whiter".to_owned(),
                pool: "vms".to_owned()
            }
        );
        assert_eq!(
            "/srv/disks".parse::<PoolSpec>()?,
            PoolSpec::Directory("/srv/disks".into())
        );
        assert_eq!(
            "shared:/mnt/disks".parse::<PoolSpec>()?,
            PoolSpec::SharedDirectory("/mnt/disks".into())
        );
        for invalid in [
            "",
            "shared:",
            "shared:disks",
            "zfs:",
            "zfs:-f",
            "zfs:tank//x",
            "zfs:tank/x@snap",
            "lvmthin:vg0",
            "lvmthin:vg0/a/b",
            "rbd:--help",
            "rbd:a b",
        ] {
            assert!(invalid.parse::<PoolSpec>().is_err(), "{invalid}");
        }
        Ok(())
    }
}
