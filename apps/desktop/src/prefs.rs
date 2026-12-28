//! What the application remembers for its user. Secrets are never in here, but in the credential
//! store of the operating system.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use whiter_client::Profiles;
use whiter_core::{AccentColor, ThemeMode};

use crate::i18n::Language;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub theme: ThemeMode,
    pub accent: AccentColor,
    pub language: Language,
    /// Size of everything in percent.
    pub zoom: u16,
    /// Whether to stay logged in with the credential store.
    pub remember: bool,
    /// Last user name by cluster.
    pub users: BTreeMap<String, String>,
    /// How to log in to the remote desktop of a workload, by its id.
    pub desktops: BTreeMap<String, RemoteDesktop>,
    pub media: Media,
}

/// What this computer shares with the guests whose screens it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Media {
    pub sound: bool,
    pub clipboard: bool,
}

impl Default for Media {
    fn default() -> Self {
        Self {
            sound: true,
            clipboard: true,
        }
    }
}

/// Without the password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteDesktop {
    pub host: String,
    pub username: String,
    /// Certificate that the user has accepted for the host.
    pub certificate: Option<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: ThemeMode::DarkPureBlack,
            accent: AccentColor::Platinum,
            language: Language::of_system(),
            zoom: 100,
            remember: true,
            users: BTreeMap::new(),
            desktops: BTreeMap::new(),
            media: Media::default(),
        }
    }
}

/// Next to the file with the clusters.
pub fn path() -> anyhow::Result<PathBuf> {
    Ok(Profiles::default_path()?.with_file_name("desktop.json"))
}

impl Preferences {
    /// A file that cannot be read is not worth more than a fresh start.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let content = match std::fs::read(path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
        };
        let mut known: Self = serde_json::from_slice(&content)
            .with_context(|| format!("understand {}", path.display()))?;
        known.zoom = known.zoom.clamp(75, 200);
        Ok(known)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        // The old one stays complete if something goes wrong.
        let draft = path.with_extension("json.new");
        std::fs::write(&draft, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&draft, path).with_context(|| format!("write {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_survive_a_restart_and_newer_fields() -> anyhow::Result<()> {
        let directory = std::env::temp_dir().join(format!("whiter-{}", uuid::Uuid::new_v4()));
        let path = directory.join("desktop.json");
        assert_eq!(Preferences::load(&path)?, Preferences::default());
        let changed = Preferences {
            accent: AccentColor::Violet,
            language: Language::Tr,
            ..Preferences::default()
        };
        changed.save(&path)?;
        changed.save(&path)?;
        assert_eq!(Preferences::load(&path)?, changed);
        std::fs::write(&path, r#"{"zoom": 5, "future": true}"#)?;
        assert_eq!(Preferences::load(&path)?.zoom, 75);
        std::fs::write(&path, "{")?;
        assert!(Preferences::load(&path).is_err());
        std::fs::remove_dir_all(&directory)?;
        Ok(())
    }
}
