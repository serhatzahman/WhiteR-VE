//! Certificates for the domains of routes, requested from a certificate authority with ACME.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use instant_acme::{
    Account, AccountBuilder, AccountCredentials, AuthorizationStatus, ChallengeType, Identifier,
    NewAccount, NewOrder, OrderStatus, RetryPolicy,
};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::crypto::ring;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde::{Deserialize, Serialize};
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};
use whiter_core::{CoreError, CoreResult, StateStore};
use zeroize::Zeroizing;

use crate::routes::Routes;

pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
const ACCOUNT_SECRET: &str = "acme/account";
const CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Lets a route that has just been created be stored, and others arrive together with it.
const SETTLE_TIME: Duration = Duration::from_secs(1);
/// Certificate authorities stop answering for a while after a few failures per hour.
const FIRST_RETRY: Duration = Duration::from_secs(15 * 60);
const LAST_RETRY: Duration = Duration::from_secs(12 * 3600);
const ORDER_POLICY: RetryPolicy = RetryPolicy::new()
    .initial_delay(Duration::from_millis(500))
    .timeout(Duration::from_secs(90));
/// Nothing takes this long unless the other side has stopped answering.
const ORDER_TIMEOUT: Duration = Duration::from_secs(300);

/// Certificate authority that is asked for certificates.
#[derive(Debug, Clone)]
pub struct AcmeConfig {
    /// Address of its directory.
    pub directory: String,
    /// Mail address it can send warnings to.
    pub contact: Option<String>,
    /// PEM file with its root certificate, if the system does not trust it.
    pub root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CertificateState {
    /// Has been requested for the first time.
    Pending,
    Valid {
        expires_utc: String,
    },
    Failed {
        error: String,
        retry_utc: String,
    },
}

/// How a certificate is stored.
#[derive(Serialize, Deserialize)]
struct Stored {
    /// Certificate and intermediate ones in PEM format.
    chain: String,
    key: Zeroizing<String>,
}

struct Certificate {
    key: Arc<CertifiedKey>,
    not_before: DateTime<Utc>,
    not_after: DateTime<Utc>,
}

impl Certificate {
    fn renewal_time(&self) -> DateTime<Utc> {
        self.not_before + (self.not_after - self.not_before) * 2 / 3
    }
}

struct Failure {
    error: String,
    retry_at: DateTime<Utc>,
    delay: Duration,
}

#[derive(Default)]
struct Domain {
    is_loaded: bool,
    certificate: Option<Certificate>,
    failure: Option<Failure>,
}

#[derive(Default)]
struct State {
    domains: HashMap<String, Domain>,
    /// Expected answers by token.
    challenges: HashMap<String, String>,
}

pub(crate) struct Certificates {
    acme: Option<AcmeConfig>,
    store: Arc<dyn StateStore>,
    provider: Arc<CryptoProvider>,
    state: Mutex<State>,
}

impl fmt::Debug for Certificates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Certificates").finish_non_exhaustive()
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?.trim_end_matches('.');
        let state = self.lock();
        let domain = state.domains.get(&name.to_ascii_lowercase())?;
        domain
            .certificate
            .as_ref()
            .map(|certificate| Arc::clone(&certificate.key))
    }
}

fn failed(action: &str) -> impl FnOnce(instant_acme::Error) -> CoreError {
    move |err| CoreError::Hypervisor(format!("failed to {action}: {err}"))
}

fn utc(timestamp: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(timestamp, 0).unwrap_or_default()
}

fn secret_name(domain: &str) -> String {
    format!("certificate/{domain}")
}

impl Certificates {
    pub(crate) fn new(acme: Option<AcmeConfig>, store: Arc<dyn StateStore>) -> CoreResult<Self> {
        #[allow(
            deprecated,
            reason = "ring lacks post-quantum key exchange, but is the workspace's only TLS provider"
        )]
        let provider = Arc::new(ring::default_provider());
        Ok(Self {
            acme,
            store,
            provider,
            state: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn tls_acceptor(self: &Arc<Self>) -> CoreResult<TlsAcceptor> {
        let mut config = ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_safe_default_protocol_versions()
            .map_err(|err| CoreError::Crypto(err.to_string()))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::clone(self) as Arc<dyn ResolvesServerCert>);
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(config)))
    }

    /// Answer to a question of the certificate authority.
    pub(crate) fn challenge(&self, token: &str) -> Option<String> {
        self.lock().challenges.get(token).cloned()
    }

    pub(crate) fn state(&self, domain: &str) -> Option<CertificateState> {
        let state = self.lock();
        let domain = state.domains.get(domain)?;
        let text = |time: &DateTime<Utc>| time.to_rfc3339_opts(SecondsFormat::Secs, true);
        Some(match (&domain.certificate, &domain.failure) {
            (Some(certificate), _) if certificate.not_after > Utc::now() => {
                CertificateState::Valid {
                    expires_utc: text(&certificate.not_after),
                }
            }
            (_, Some(failure)) => CertificateState::Failed {
                error: failure.error.clone(),
                retry_utc: text(&failure.retry_at),
            },
            _ => CertificateState::Pending,
        })
    }

    fn read(&self, stored: &Stored) -> CoreResult<Certificate> {
        let crypto =
            |err: &dyn fmt::Display| CoreError::Crypto(format!("invalid certificate: {err}"));
        let chain = CertificateDer::pem_slice_iter(stored.chain.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| crypto(&err))?;
        let key =
            PrivateKeyDer::from_pem_slice(stored.key.as_bytes()).map_err(|err| crypto(&err))?;
        let first = chain.first().ok_or_else(|| crypto(&"it is empty"))?;
        let (_, parsed) = x509_parser::parse_x509_certificate(first).map_err(|err| crypto(&err))?;
        let validity = parsed.validity();
        let (not_before, not_after) = (
            utc(validity.not_before.timestamp()),
            utc(validity.not_after.timestamp()),
        );
        let key = CertifiedKey::from_der(chain, key, &self.provider).map_err(|err| crypto(&err))?;
        Ok(Certificate {
            key: Arc::new(key),
            not_before,
            not_after,
        })
    }

    async fn load_secret(self: &Arc<Self>, name: String) -> CoreResult<Option<Zeroizing<Vec<u8>>>> {
        let store = Arc::clone(&self.store);
        run_blocking(move || store.host_secret(&name)).await
    }

    async fn save_secret(self: &Arc<Self>, name: String, value: &impl Serialize) -> CoreResult<()> {
        let content = Zeroizing::new(
            serde_json::to_vec(value).map_err(|err| CoreError::Crypto(err.to_string()))?,
        );
        let store = Arc::clone(&self.store);
        run_blocking(move || store.put_host_secret(&name, &content)).await
    }

    /// Certificate from an earlier run.
    async fn load(self: &Arc<Self>, domain: &str) -> CoreResult<Option<Certificate>> {
        let Some(content) = self.load_secret(secret_name(domain)).await? else {
            return Ok(None);
        };
        let stored: Stored =
            serde_json::from_slice(&content).map_err(|err| CoreError::Crypto(err.to_string()))?;
        self.read(&stored).map(Some)
    }

    /// Makes sure that there is a certificate for `domain` for some time to come.
    async fn maintain(self: &Arc<Self>, domain: &str) {
        let is_loaded = {
            let mut state = self.lock();
            state
                .domains
                .entry(domain.to_owned())
                .or_default()
                .is_loaded
        };
        if !is_loaded {
            let loaded = self.load(domain).await;
            let mut state = self.lock();
            let entry = state.domains.entry(domain.to_owned()).or_default();
            entry.is_loaded = true;
            match loaded {
                Ok(certificate) => entry.certificate = certificate,
                Err(err) => warn!(domain, error = %err, "failed to load a certificate"),
            }
        }
        let now = Utc::now();
        let (is_due, last_delay) = {
            let state = self.lock();
            let entry = state.domains.get(domain);
            let certificate = entry.and_then(|entry| entry.certificate.as_ref());
            let failure = entry.and_then(|entry| entry.failure.as_ref());
            let is_due = certificate.is_none_or(|c| c.renewal_time() <= now)
                && failure.is_none_or(|failure| failure.retry_at <= now);
            (is_due, failure.map(|failure| failure.delay))
        };
        if !is_due {
            return;
        }
        info!(domain, "requesting a certificate");
        let request = tokio::time::timeout(ORDER_TIMEOUT, self.request(domain));
        let result = request.await.unwrap_or_else(|_| {
            Err(CoreError::Hypervisor(
                "the certificate authority does not answer".to_owned(),
            ))
        });
        self.lock().challenges.clear();
        let mut state = self.lock();
        let entry = state.domains.entry(domain.to_owned()).or_default();
        match result {
            Ok(certificate) => {
                info!(domain, expires = %certificate.not_after, "received a certificate");
                entry.certificate = Some(certificate);
                entry.failure = None;
            }
            Err(err) => {
                let delay = last_delay.map_or(FIRST_RETRY, |delay| (delay * 2).min(LAST_RETRY));
                warn!(domain, error = %err, retry_secs = delay.as_secs(), "failed to get a certificate");
                entry.failure = Some(Failure {
                    error: match err {
                        CoreError::Hypervisor(message) => message,
                        other => other.to_string(),
                    },
                    retry_at: Utc::now() + delay,
                    delay,
                });
            }
        }
    }

    fn client(&self, config: &AcmeConfig) -> CoreResult<AccountBuilder> {
        match &config.root {
            Some(root) => Account::builder_with_root(root),
            None => Account::builder(),
        }
        .map_err(failed(
            "prepare the connection to the certificate authority",
        ))
    }

    /// The same account is used for everything, which certificate authorities ask for.
    async fn account(self: &Arc<Self>, config: &AcmeConfig) -> CoreResult<Account> {
        #[derive(Serialize, Deserialize)]
        struct StoredAccount {
            directory: String,
            credentials: AccountCredentials,
        }
        if let Some(content) = self.load_secret(ACCOUNT_SECRET.to_owned()).await? {
            let stored: StoredAccount = serde_json::from_slice(&content)
                .map_err(|err| CoreError::Crypto(err.to_string()))?;
            if stored.directory == config.directory {
                return self
                    .client(config)?
                    .from_credentials(stored.credentials)
                    .await
                    .map_err(failed("reach the certificate authority"));
            }
        }
        let contact = config.contact.as_ref().map(|mail| format!("mailto:{mail}"));
        let contact: Vec<&str> = contact.iter().map(String::as_str).collect();
        let new_account = NewAccount {
            contact: &contact,
            terms_of_service_agreed: true,
            only_return_existing: false,
        };
        let (account, credentials) = self
            .client(config)?
            .create(&new_account, config.directory.clone(), None)
            .await
            .map_err(failed("register with the certificate authority"))?;
        let stored = StoredAccount {
            directory: config.directory.clone(),
            credentials,
        };
        self.save_secret(ACCOUNT_SECRET.to_owned(), &stored).await?;
        Ok(account)
    }

    async fn request(self: &Arc<Self>, domain: &str) -> CoreResult<Certificate> {
        let config = self
            .acme
            .as_ref()
            .ok_or_else(|| CoreError::Unsupported("certificates are not configured".to_owned()))?;
        let account = self.account(config).await?;
        let names = [Identifier::Dns(domain.to_owned())];
        let mut order = account
            .new_order(&NewOrder::new(&names))
            .await
            .map_err(failed("order a certificate"))?;
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization.map_err(failed("order a certificate"))?;
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            let mut challenge =
                authorization
                    .challenge(ChallengeType::Http01)
                    .ok_or_else(|| {
                        CoreError::Unsupported(
                            "the certificate authority does not support HTTP challenges".to_owned(),
                        )
                    })?;
            let answer = challenge.key_authorization().as_str().to_owned();
            self.lock()
                .challenges
                .insert(challenge.token.clone(), answer);
            challenge
                .set_ready()
                .await
                .map_err(failed("start the check of the domain"))?;
        }
        let status = order
            .poll_ready(&ORDER_POLICY)
            .await
            .map_err(failed("have the domain checked"))?;
        if status != OrderStatus::Ready {
            return Err(refusal(&mut order).await);
        }
        let key = Zeroizing::new(
            order
                .finalize()
                .await
                .map_err(failed("finish the order of a certificate"))?,
        );
        let chain = order
            .poll_certificate(&ORDER_POLICY)
            .await
            .map_err(failed("download the certificate"))?;
        let stored = Stored { chain, key };
        let certificate = self.read(&stored)?;
        self.save_secret(secret_name(domain), &stored).await?;
        Ok(certificate)
    }
}

/// Why the certificate authority does not believe that the domain leads here.
async fn refusal(order: &mut instant_acme::Order) -> CoreError {
    let mut reasons = Vec::new();
    let mut authorizations = order.authorizations();
    while let Some(Ok(mut authorization)) = authorizations.next().await {
        if let Ok(state) = authorization.refresh().await {
            let errors = state.challenges.iter().filter_map(|c| c.error.as_ref());
            reasons.extend(errors.map(ToString::to_string));
        }
    }
    CoreError::Hypervisor(format!(
        "the certificate authority could not verify the domain: {}",
        reasons.join(", ")
    ))
}

async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> CoreResult<T> + Send + 'static,
) -> CoreResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|err| Err(CoreError::Crypto(err.to_string())))
}

/// Requests and renews certificates one after the other.
pub(crate) async fn run(certificates: Arc<Certificates>, routes: Arc<Routes>) {
    loop {
        for domain in routes.https_domains() {
            certificates.maintain(&domain).await;
        }
        tokio::select! {
            () = routes.changed() => tokio::time::sleep(SETTLE_TIME).await,
            () = tokio::time::sleep(CHECK_INTERVAL) => {}
        }
    }
}
