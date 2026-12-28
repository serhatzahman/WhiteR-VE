//! Signing in with an account of somebody else, such as a company or Google, in the browser.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use whiter_core::UserRole;
use zeroize::Zeroizing;

use crate::{ApiRequest, ClientError, Login, Method, WhiteRClient};

const POLL: Duration = Duration::from_millis(1500);
/// The browser may take its time, but it does not take this long to be lost.
const MAX_LOST: u32 = 5;

/// How people sign in with another account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SsoSettings {
    /// Shown on the button.
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    /// Where browsers reach the server.
    pub address: String,
    /// Empty for all.
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub trust_emails: bool,
    /// Without it, only people who already have a user can sign in.
    pub new_users: Option<NewUsers>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewUsers {
    pub role: UserRole,
    pub allowed_projects: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SsoState {
    pub settings: Option<SsoSettings>,
    /// Has to be entered at the provider.
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SsoOffer {
    pub name: Option<String>,
}

/// Connects somebody at the provider with a user.
#[derive(Debug, Clone, Deserialize)]
pub struct SsoLink {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
}

/// A sign-in that continues in the browser.
#[derive(Clone, Deserialize)]
pub struct SsoAttempt {
    /// Where the browser has to go.
    pub url: String,
    ticket: Zeroizing<String>,
    /// The browser asks for it, so that nobody can be made to finish the sign-in of a stranger.
    pub code: String,
    expires_in_secs: u64,
}

impl std::fmt::Debug for SsoAttempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SsoAttempt")
    }
}

#[derive(Deserialize)]
struct Outcome {
    status: String,
}

impl WhiteRClient {
    /// Begins to sign in.
    pub async fn begin_sso(&self) -> Result<SsoAttempt, ClientError> {
        self.begin(&["auth", "sso", "start"]).await
    }

    /// Begins to connect another account with the user who is signed in.
    pub async fn begin_sso_link(&self) -> Result<SsoAttempt, ClientError> {
        self.begin(&["auth", "sso", "links"]).await
    }

    async fn begin(&self, path: &[&str]) -> Result<SsoAttempt, ClientError> {
        let attempt: SsoAttempt = self.read(&ApiRequest::new(Method::POST, path)).await?;
        // It is given to the browser, which can do more with other addresses.
        let is_page = reqwest::Url::parse(&attempt.url)
            .is_ok_and(|url| matches!(url.scheme(), "https" | "http"));
        if is_page {
            Ok(attempt)
        } else {
            Err(ClientError::UnexpectedAnswer(attempt.url))
        }
    }

    /// Waits until the browser is done. Returns nothing after an account has been connected.
    pub async fn finish_sso(&self, attempt: &SsoAttempt) -> Result<Option<Login>, ClientError> {
        let end = Instant::now() + Duration::from_secs(attempt.expires_in_secs);
        let request = ApiRequest::new(Method::POST, &["auth", "sso", "finish"])
            .query("ticket", attempt.ticket.as_str());
        let mut lost = 0;
        loop {
            match self.call(&request).await {
                Ok(answer) => {
                    lost = 0;
                    if let Some(outcome) = outcome_of(answer)? {
                        return Ok(outcome);
                    }
                }
                Err(ClientError::Network(_)) if lost < MAX_LOST => lost += 1,
                Err(err) => return Err(err),
            }
            if Instant::now() > end {
                let reason = "nobody has signed in within the time".to_owned();
                return Err(ClientError::TaskFailed(reason));
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

/// Nothing while the browser is not done.
fn outcome_of(answer: Value) -> Result<Option<Option<Login>>, ClientError> {
    let unexpected = |err: serde_json::Error| ClientError::UnexpectedAnswer(err.to_string());
    if answer.get("access_token").is_some() {
        return serde_json::from_value(answer)
            .map(|login| Some(Some(login)))
            .map_err(unexpected);
    }
    let outcome: Outcome = serde_json::from_value(answer).map_err(unexpected)?;
    Ok((outcome.status == "connected").then_some(None))
}
