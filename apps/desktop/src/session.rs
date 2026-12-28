//! Finding a cluster and logging in to it.

use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tracing::debug;
use whiter_client::{
    ClientError, ClusterProfile, Login, Profiles, SavedCluster, SsoAttempt, UserPublicView,
    WhiteRClient,
};
use whiter_core::Workload;
use zeroize::Zeroizing;

const SERVICE: &str = "WhiteR VE";

/// Someone is logged in.
#[derive(Clone)]
pub struct Session {
    pub client: WhiteRClient,
    pub user: UserPublicView,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session({}@{})", self.user.username, self.client.name())
    }
}

#[derive(Clone)]
pub struct Credentials {
    pub username: String,
    pub password: Zeroizing<String>,
    pub code: Option<String>,
    pub remember: bool,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Credentials({})", self.username)
    }
}

/// What is in the credential store.
#[derive(Serialize, Deserialize)]
struct Remembered {
    token: Zeroizing<String>,
    user: UserPublicView,
}

/// The store can ask its user something, or wait for a service, so that it must not be used from
/// where everything else runs.
async fn in_store<T: Send + 'static>(
    cluster: &str,
    work: impl FnOnce(&keyring::Entry) -> keyring::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let cluster = cluster.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new(SERVICE, &cluster)?;
        work(&entry)
    });
    Ok(result.await??)
}

pub async fn login(
    profile: ClusterProfile,
    credentials: Credentials,
) -> Result<Session, ClientError> {
    let client = WhiteRClient::connect(&profile).await?;
    let login = client
        .login(
            &credentials.username,
            &credentials.password,
            credentials.code.as_deref(),
        )
        .await?;
    Ok(enter(client, login, credentials.remember).await)
}

/// A login that continues in the browser.
#[derive(Clone)]
pub struct Browser {
    client: WhiteRClient,
    pub attempt: SsoAttempt,
}

impl std::fmt::Debug for Browser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Browser({})", self.client.name())
    }
}

pub async fn begin(profile: ClusterProfile) -> Result<Browser, ClientError> {
    let client = WhiteRClient::connect(&profile).await?;
    let attempt = client.begin_sso().await?;
    Ok(Browser { client, attempt })
}

/// Waits until the browser is done.
pub async fn finish(browser: Browser, remember: bool) -> Result<Session, ClientError> {
    let Browser { client, attempt } = browser;
    let login = client.finish_sso(&attempt).await?;
    let login = login.ok_or_else(|| ClientError::UnexpectedAnswer("nobody".to_owned()))?;
    Ok(enter(client, login, remember).await)
}

async fn enter(client: WhiteRClient, login: Login, remember: bool) -> Session {
    let session = Session {
        client: client.with_bearer_token(login.access_token.as_str()),
        user: login.user,
    };
    if remember {
        let remembered = Remembered {
            token: login.access_token,
            user: session.user.clone(),
        };
        let content = serde_json::to_string(&remembered).map(Zeroizing::new);
        let stored = match content {
            Ok(content) => {
                let cluster = session.client.name();
                in_store(cluster, move |entry| entry.set_password(&content)).await
            }
            Err(err) => Err(err.into()),
        };
        // Not every Linux desktop has a store. The login only has to be repeated then.
        if let Err(err) = stored {
            debug!(%err, "the login cannot be remembered");
        }
    }
    session
}

/// Continues with the login of the last time, if it is still valid.
pub async fn resume(profile: ClusterProfile) -> Option<Session> {
    let content = in_store(&profile.name, |entry| entry.get_password()).await;
    let content = Zeroizing::new(content.ok()?);
    let remembered: Remembered = serde_json::from_str(&content).ok()?;
    let client = WhiteRClient::connect(&profile).await.ok()?;
    let client = client.with_bearer_token(remembered.token.as_str());
    let works = client.get::<Vec<Workload>>(&["workloads"]).await;
    works.ok().map(|_| Session {
        client,
        user: remembered.user,
    })
}

pub async fn forget(cluster: String) {
    if let Err(err) = in_store(&cluster, |entry| entry.delete_credential()).await {
        debug!(%err, "nothing to forget");
    }
}

/// Adds a cluster, or changes how it is reached, and makes it the current one.
pub fn remember_cluster(path: &Path, profile: &ClusterProfile) -> anyhow::Result<Profiles> {
    let mut profiles = Profiles::load(path)?;
    let token = profiles
        .clusters
        .get(&profile.name)
        .and_then(|known| known.token.clone());
    let saved = SavedCluster {
        endpoints: profile.endpoints.clone(),
        tls_sha256_pin: profile.tls_sha256_pin.clone(),
        token,
    };
    profiles.clusters.insert(profile.name.clone(), saved);
    profiles.current = Some(profile.name.clone());
    profiles.save(path).context("save the clusters")?;
    Ok(profiles)
}

pub fn forget_cluster(path: &Path, name: &str) -> anyhow::Result<Profiles> {
    let mut profiles = Profiles::load(path)?;
    profiles.clusters.remove(name);
    if profiles.current.as_deref() == Some(name) {
        profiles.current = profiles.clusters.keys().next().cloned();
    }
    profiles.save(path).context("save the clusters")?;
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_keep_the_token_of_the_command_line() -> anyhow::Result<()> {
        let directory = std::env::temp_dir().join(format!("whiter-{}", uuid::Uuid::new_v4()));
        let path = directory.join("clusters.json");
        let mut profiles = Profiles::default();
        let saved = SavedCluster {
            endpoints: vec!["https://old".to_owned()],
            tls_sha256_pin: None,
            token: Some(Zeroizing::new("secret".to_owned())),
        };
        profiles.clusters.insert("home".to_owned(), saved);
        profiles.save(&path)?;
        let profile = ClusterProfile {
            name: "home".to_owned(),
            endpoints: vec!["https://new".to_owned()],
            tls_sha256_pin: Some("ab".repeat(32)),
        };
        remember_cluster(&path, &profile)?;
        let known = Profiles::load(&path)?;
        let (found, saved) = known.find(None)?;
        assert_eq!(found, profile);
        assert!(saved.token.is_some());
        assert!(forget_cluster(&path, "home")?.current.is_none());
        std::fs::remove_dir_all(&directory)?;
        Ok(())
    }
}
