//! Folders of hosts that several programs and people use at the same time.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult, Record};

/// Leaves room for what is put in front of it for the name of an account of the host.
const MAX_NAME: usize = 24;
const MAX_ACCOUNTS: usize = 64;
const MIN_PASSWORD: usize = 8;
const MAX_PASSWORD: usize = 120;

/// A folder of one host. Stacks of its project can use it under its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub node: String,
    pub name: String,
    pub project_id: String,
    pub path: PathBuf,
    /// Accounts that can open it as a network drive. Nobody can if there are none.
    #[serde(default)]
    pub accounts: Vec<String>,
    /// Whether they can only read. This does not limit stacks.
    #[serde(default)]
    pub read_only: bool,
}

/// Name with a password for the network drives of one host. Only the file server knows the
/// password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareAccount {
    pub node: String,
    pub name: String,
}

impl Record for Share {
    const KIND: &'static str = "share";

    fn key(&self) -> String {
        share_key(&self.node, &self.name)
    }
}

impl Record for ShareAccount {
    const KIND: &'static str = "share_account";

    fn key(&self) -> String {
        share_key(&self.node, &self.name)
    }
}

/// Key of a share or an account.
pub fn share_key(node: &str, name: &str) -> String {
    format!("{node}|{name}")
}

fn invalid<T>(reason: impl Into<String>) -> CoreResult<T> {
    Err(CoreError::Validation(reason.into()))
}

/// Both kinds of names become part of the configuration of the file server.
pub fn validate_share_name(name: &str) -> CoreResult<()> {
    let is_allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b);
    if (1..=MAX_NAME).contains(&name.len())
        && name.bytes().all(is_allowed)
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        // The file server gives these a meaning of their own.
        && !["global", "homes", "printers", "print"].contains(&name)
    {
        return Ok(());
    }
    invalid(format!(
        "names of shares and their accounts have 1 to {MAX_NAME} lowercase letters, digits, \
         hyphens, and underscores, and begin with a letter"
    ))
}

pub fn validate_share_password(password: &str) -> CoreResult<()> {
    if (MIN_PASSWORD..=MAX_PASSWORD).contains(&password.chars().count())
        && !password.contains(char::is_control)
    {
        return Ok(());
    }
    invalid(format!(
        "the password needs {MIN_PASSWORD} to {MAX_PASSWORD} characters"
    ))
}

/// Accepts only absolute paths without detours and without characters that mean something to the
/// programs they are given to.
pub fn validate_folder(path: &Path) -> CoreResult<()> {
    let text = path.to_str().unwrap_or_default();
    let is_plain = |part: Component<'_>| matches!(part, Component::RootDir | Component::Normal(_));
    if text.starts_with('/')
        && text.len() <= 1000
        && path.components().all(is_plain)
        && !text.contains("/./")
        && !text.contains(|c: char| c.is_control() || "%\"\\:;,#".contains(c))
        && text == text.trim()
    {
        return Ok(());
    }
    invalid(
        "the path has to be absolute, without '..' and without any of the characters % \" \\ : ; , #",
    )
}

impl Share {
    pub fn validate(&self) -> CoreResult<()> {
        crate::validate_node_name(&self.node)?;
        validate_share_name(&self.name)?;
        crate::validate_project_id(&self.project_id)?;
        validate_folder(&self.path)?;
        if self.accounts.len() > MAX_ACCOUNTS {
            return invalid(format!("a share can have {MAX_ACCOUNTS} accounts"));
        }
        self.accounts
            .iter()
            .try_for_each(|name| validate_share_name(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_harmless_names_and_paths_are_accepted() {
        for name in ["films", "a", "family-2_x"] {
            assert!(validate_share_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "Films",
            "2x",
            "global",
            "a b",
            "a]",
            "ä",
            &"x".repeat(25),
        ] {
            assert!(validate_share_name(name).is_err(), "{name}");
        }
        for path in ["/srv/films", "/mnt/disk 1/Müzik", "/srv/a.b"] {
            assert!(validate_folder(Path::new(path)).is_ok(), "{path}");
        }
        for path in [
            "srv",
            "/srv/../etc",
            "/srv/%u",
            "/a\nb",
            "/a:b",
            "/a ",
            "",
            "/a,b",
            "/a\"b",
        ] {
            assert!(validate_folder(Path::new(path)).is_err(), "{path}");
        }
        assert!(validate_share_password("long enough").is_ok());
        assert!(validate_share_password("short").is_err());
        assert!(validate_share_password("two\nlines here").is_err());
    }
}
