//! Signing in with an account of somebody else, such as Google, in the browser of the phone.

use std::sync::Arc;

use whiter_client::{SsoAttempt, SsoOffer, WhiteRClient};

use crate::cluster::{Login, Profile, unless_unknown};
use crate::{BridgeError, Cluster};

/// A sign-in that continues in the browser.
#[derive(uniffi::Object)]
pub struct BrowserLogin {
    client: WhiteRClient,
    attempt: SsoAttempt,
}

/// Begins to sign in.
#[uniffi::export(async_runtime = "tokio")]
pub async fn begin_browser_login(profile: Profile) -> Result<Arc<BrowserLogin>, BridgeError> {
    let has_certificate = profile.certificate.is_some();
    let client = profile.connect().await?;
    match client.begin_sso().await {
        Ok(attempt) => Ok(Arc::new(BrowserLogin { client, attempt })),
        Err(err) => Err(unless_unknown(err, &client, has_certificate).await),
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl BrowserLogin {
    /// Where the browser has to go.
    pub fn url(&self) -> String {
        self.attempt.url.clone()
    }

    /// The browser asks for it, so that nobody can be made to finish the sign-in of a stranger.
    pub fn code(&self) -> String {
        self.attempt.code.clone()
    }

    /// Waits until the browser is done. Returns nothing after an account has been connected.
    pub async fn finish(&self) -> Result<Option<Login>, BridgeError> {
        let login = self.client.finish_sso(&self.attempt).await;
        // Nobody was logged in before, so this is not about a login that has ended.
        let login = login.map_err(BridgeError::before_login)?;
        Ok(login.map(|login| Login::new(self.client.clone(), login)))
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// Name of the provider that people can also sign in with, if there is one.
    pub async fn sign_in_provider(&self) -> Result<Option<String>, BridgeError> {
        let offer: SsoOffer = self.read(&["auth", "sso"]).await?;
        Ok(offer.name)
    }

    /// Begins to connect an account of the provider with the user who is logged in.
    pub async fn begin_connection(&self) -> Result<Arc<BrowserLogin>, BridgeError> {
        let client = self.client();
        let attempt = client.begin_sso_link().await?;
        Ok(Arc::new(BrowserLogin { client, attempt }))
    }
}
