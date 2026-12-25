//! The clusters a person works with, and the tokens for them, in a file only that person can read.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{ClientError, ClusterProfile, WhiteRClient};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedCluster {
    pub endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_sha256_pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Zeroizing<String>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Profiles {
    /// Used if none is named.
    pub current: Option<String>,
    #[serde(default)]
    pub clusters: BTreeMap<String, SavedCluster>,
}

fn failed(what: &str, path: &Path, err: &dyn std::fmt::Display) -> ClientError {
    ClientError::Profile(format!("failed to {what} {}: {err}", path.display()))
}

impl Profiles {
    /// `$WHITER_CONFIG`, or the usual place of the operating system.
    pub fn default_path() -> Result<PathBuf, ClientError> {
        let from = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        if let Some(path) = from("WHITER_CONFIG") {
            return Ok(path.into());
        }
        let dir = if cfg!(windows) {
            from("APPDATA").map(|dir| PathBuf::from(dir).join("WhiteR"))
        } else {
            let home = || from("HOME").map(|home| PathBuf::from(home).join(".config"));
            from("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(home)
                .map(|dir| dir.join("whiter"))
        };
        dir.map(|dir| dir.join("clusters.json")).ok_or_else(|| {
            ClientError::Profile("set WHITER_CONFIG to the file with the clusters".to_owned())
        })
    }

    /// Empty if the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self, ClientError> {
        let content = match std::fs::read(path) {
            Ok(content) => Zeroizing::new(content),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(failed("read", path, &err)),
        };
        serde_json::from_slice(&content).map_err(|err| failed("understand", path, &err))
    }

    pub fn save(&self, path: &Path) -> Result<(), ClientError> {
        let content = serde_json::to_vec_pretty(self)
            .map(Zeroizing::new)
            .map_err(|err| failed("encode", path, &err))?;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|err| failed("create", dir, &err))?;
        }
        // The old one stays complete if something goes wrong.
        let draft = path.with_extension("json.new");
        let write = || {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&draft)?;
            file.write_all(&content)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&draft, path)
        };
        let _ = std::fs::remove_file(&draft);
        write().map_err(|err| failed("write", path, &err))
    }

    /// Finds the named cluster, or the current one.
    pub fn find(&self, name: Option<&str>) -> Result<(ClusterProfile, &SavedCluster), ClientError> {
        let name = name.or(self.current.as_deref()).ok_or_else(|| {
            ClientError::Profile("no cluster is known yet, log in to one first".to_owned())
        })?;
        let saved = self.clusters.get(name).ok_or_else(|| {
            let known: Vec<&str> = self.clusters.keys().map(String::as_str).collect();
            ClientError::Profile(format!(
                "there is no cluster '{name}', known ones: {}",
                known.join(", ")
            ))
        })?;
        let profile = ClusterProfile {
            name: name.to_owned(),
            endpoints: saved.endpoints.clone(),
            tls_sha256_pin: saved.tls_sha256_pin.clone(),
        };
        Ok((profile, saved))
    }
}

/// How to find a cluster: by the name it was saved with, or by its address.
#[derive(Debug, Clone, Default)]
pub struct ConnectionOptions {
    pub cluster: Option<String>,
    /// Instead of the saved addresses.
    pub endpoint: Option<String>,
    pub token: Option<Zeroizing<String>>,
    pub tls_sha256_pin: Option<String>,
}

impl ConnectionOptions {
    /// Uses `WHITER_CLUSTER`, `WHITER_ENDPOINT`, `WHITER_TOKEN`, and `WHITER_TLS_SHA256_PIN` for
    /// what is not set.
    #[must_use]
    pub fn or_environment(self) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            cluster: self.cluster.or_else(|| var("WHITER_CLUSTER")),
            endpoint: self.endpoint.or_else(|| var("WHITER_ENDPOINT")),
            token: self
                .token
                .or_else(|| var("WHITER_TOKEN").map(Zeroizing::new)),
            tls_sha256_pin: self.tls_sha256_pin.or_else(|| var("WHITER_TLS_SHA256_PIN")),
        }
    }

    /// Completes the options with what is saved about the cluster.
    pub fn resolve(
        self,
        profiles: &Profiles,
    ) -> Result<(ClusterProfile, Option<Zeroizing<String>>), ClientError> {
        let Some(endpoint) = self.endpoint else {
            let (mut profile, saved) = profiles.find(self.cluster.as_deref())?;
            profile.tls_sha256_pin = self.tls_sha256_pin.or(profile.tls_sha256_pin);
            return Ok((profile, self.token.or_else(|| saved.token.clone())));
        };
        let saved = self
            .cluster
            .as_deref()
            .and_then(|name| profiles.clusters.get(name));
        let saved_pin = saved.and_then(|saved| saved.tls_sha256_pin.clone());
        let pin = self.tls_sha256_pin.or_else(|| saved_pin.clone());
        // A token must not get to whoever is at an address that nobody has saved for it.
        let is_known = saved.is_some_and(|saved| saved.endpoints.contains(&endpoint))
            || (saved_pin.is_some() && pin == saved_pin);
        let saved_token = saved
            .filter(|_| is_known)
            .and_then(|saved| saved.token.clone());
        let profile = ClusterProfile {
            name: self.cluster.unwrap_or_else(|| endpoint.clone()),
            tls_sha256_pin: pin,
            endpoints: vec![endpoint],
        };
        Ok((profile, self.token.or(saved_token)))
    }

    /// Finds the cluster and logs in with the token, if there is one.
    pub async fn connect(self) -> Result<WhiteRClient, ClientError> {
        let profiles = match Profiles::default_path() {
            Ok(path) => Profiles::load(&path)?,
            // Services often have no home directory.
            Err(_) if self.endpoint.is_some() => Profiles::default(),
            Err(err) => return Err(err),
        };
        let (profile, token) = self.resolve(&profiles)?;
        let client = WhiteRClient::connect(&profile).await?;
        Ok(match token {
            Some(token) => client.with_bearer_token(token.as_str()),
            None => client,
        })
    }
}

/// Addresses as people write them, separated by spaces or commas.
pub fn parse_addresses(text: &str) -> Vec<String> {
    let parts = text.split([',', ' ', '\n']).map(str::trim);
    let parts = parts.filter(|part| !part.is_empty());
    let full = parts.map(|part| {
        let part = part.trim_end_matches('/');
        if part.contains("://") {
            part.to_owned()
        } else {
            format!("https://{part}")
        }
    });
    full.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_completed() {
        assert_eq!(
            parse_addresses(" 10.0.0.1:8006/, http://a,pve.tail1234.ts.net:8006"),
            [
                "https://10.0.0.1:8006",
                "http://a",
                "https://pve.tail1234.ts.net:8006"
            ]
        );
        assert!(parse_addresses(" , ").is_empty());
    }
}
