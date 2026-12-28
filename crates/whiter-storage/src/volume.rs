//! Descriptions of volumes for QEMU and `qemu-img`.

use std::path::{Path, PathBuf};

use serde_json::Value;
use whiter_core::json::object;
use whiter_core::{CoreError, CoreResult};

/// Id of the QEMU secret that unlocks encrypted volumes.
pub const KEY_SECRET: &str = "key0";
const GIB: u64 = 1024 * 1024 * 1024;

pub fn path_text(path: &Path) -> CoreResult<&str> {
    path.to_str()
        .ok_or_else(|| CoreError::Hypervisor(format!("{} is not valid UTF-8", path.display())))
}

/// Location of one disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Volume {
    /// qcow2 image, encrypted by qcow2 itself.
    File(PathBuf),
    /// Raw block device, encrypted as a whole.
    Block(PathBuf),
    /// Raw Ceph image, encrypted as a whole.
    Rbd {
        user: String,
        pool: String,
        image: String,
        /// Shows the content at a snapshot, which cannot be written to.
        snapshot: Option<String>,
    },
}

impl Volume {
    /// Node description for `-blockdev`, `blockdev-add`, and [`image_options`], showing the guest
    /// exactly `size_gib`.
    pub fn blockdev(&self, node: &str, size_gib: u32, encrypted: bool) -> CoreResult<Value> {
        // The device can be larger, for the LUKS header or because of rounding.
        self.node(node, Some(u64::from(size_gib) * GIB), encrypted)
    }

    /// The same for an unencrypted volume, however large it is.
    pub fn whole(&self, node: &str) -> CoreResult<Value> {
        self.node(node, None, false)
    }

    fn node(&self, node: &str, size: Option<u64>, encrypted: bool) -> CoreResult<Value> {
        let storage = match self {
            Self::File(path) => {
                return Ok(qcow2_node(node, file_node("file", path)?, encrypted));
            }
            Self::Block(path) => file_node("host_device", path)?,
            Self::Rbd {
                user,
                pool,
                image,
                snapshot,
            } => {
                let mut storage = object([
                    ("driver", Value::from("rbd")),
                    ("discard", Value::from("unmap")),
                    ("user", Value::from(user.as_str())),
                    ("pool", Value::from(pool.as_str())),
                    ("image", Value::from(image.as_str())),
                ]);
                if let (Some(snapshot), Some(entries)) = (snapshot, storage.as_object_mut()) {
                    entries.insert("snapshot".to_owned(), Value::from(snapshot.as_str()));
                }
                storage
            }
        };
        let content = if encrypted {
            object([
                ("driver", Value::from("luks")),
                ("discard", Value::from("unmap")),
                ("key-secret", Value::from(KEY_SECRET)),
                ("file", storage),
            ])
        } else {
            storage
        };
        let mut description = object([
            ("driver", Value::from("raw")),
            ("node-name", Value::from(node)),
            ("discard", Value::from("unmap")),
            ("file", content),
        ]);
        if let (Some(size), Some(entries)) = (size, description.as_object_mut()) {
            entries.insert("size".to_owned(), Value::from(size));
        }
        Ok(description)
    }
}

fn file_node(driver: &str, path: &Path) -> CoreResult<Value> {
    Ok(object([
        ("driver", Value::from(driver)),
        ("filename", Value::from(path_text(path)?)),
        ("discard", Value::from("unmap")),
    ]))
}

fn qcow2_node(node: &str, file: Value, encrypted: bool) -> Value {
    let mut description = object([
        ("driver", Value::from("qcow2")),
        ("node-name", Value::from(node)),
        ("discard", Value::from("unmap")),
        ("file", file),
    ]);
    if encrypted && let Some(entries) = description.as_object_mut() {
        let encrypt = object([
            ("format", Value::from("luks")),
            ("key-secret", Value::from(KEY_SECRET)),
        ]);
        entries.insert("encrypt".to_owned(), encrypt);
    }
    description
}

/// Rewrites a node description as the `a.b=c,d=e` syntax of `qemu-img --image-opts`.
pub fn image_options(node: &Value) -> String {
    let mut options = Vec::new();
    flatten("", node, &mut options);
    options.join(",")
}

fn flatten(prefix: &str, value: &Value, options: &mut Vec<String>) {
    let text = match value {
        Value::Object(entries) => {
            for (key, value) in entries {
                let name = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&name, value, options);
            }
            return;
        }
        Value::String(text) => text.replace(',', ",,"),
        Value::Bool(true) => "on".to_owned(),
        Value::Bool(false) => "off".to_owned(),
        other => other.to_string(),
    };
    options.push(format!("{prefix}={text}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_differ_only_by_kind_and_encryption() -> CoreResult<()> {
        let file = Volume::File("/pool/a,b.qcow2".into());
        let options = image_options(&file.blockdev("disk0.fast", 5, true)?);
        for part in [
            "driver=qcow2",
            "encrypt.key-secret=key0",
            "file.filename=/pool/a,,b.qcow2",
        ] {
            assert!(
                options.split(',').count() > 1 && options.contains(part),
                "{part}"
            );
        }

        let block = Volume::Block("/dev/zvol/tank/x".into());
        let plain = image_options(&block.blockdev("n", 1, false)?);
        assert!(plain.contains("file.driver=host_device"), "{plain}");
        assert!(plain.contains("size=1073741824"), "{plain}");
        assert!(!plain.contains("luks"));
        let encrypted = image_options(&block.blockdev("n", 1, true)?);
        assert!(encrypted.contains("file.driver=luks"));
        assert!(encrypted.contains("file.file.filename=/dev/zvol/tank/x"));

        let rbd = Volume::Rbd {
            user: "admin".to_owned(),
            pool: "vms".to_owned(),
            image: "100-disk0".to_owned(),
            snapshot: None,
        };
        assert!(image_options(&rbd.blockdev("n", 1, false)?).contains("file.image=100-disk0"));
        let whole = image_options(&rbd.whole("n")?);
        assert!(
            !whole.contains("size=") && !whole.contains("snapshot"),
            "{whole}"
        );
        Ok(())
    }
}
