//! Certificates and settings that make a host a member of a cluster.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, date_time_ymd,
};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult, validate_node_name};
use zeroize::Zeroizing;

/// Part of the names in certificates. Never resolved.
const NAME_SUFFIX: &str = "node.whiter.internal";
const SETTINGS_FILE: &str = "node.json";
const CA_FILE: &str = "ca.pem";
const CERTIFICATE_FILE: &str = "node.pem";
const KEY_FILE: &str = "node.key";
const JWT_FILE: &str = "jwt.key";

pub(crate) fn storage_error(context: &str, err: impl fmt::Display) -> CoreError {
    CoreError::Storage(format!("{context}: {err}"))
}

fn crypto_error(context: &str, err: impl fmt::Display) -> CoreError {
    CoreError::Crypto(format!("{context}: {err}"))
}

pub(crate) fn certificate_name(node: &str) -> String {
    format!("{node}.{NAME_SUFFIX}")
}

pub(crate) fn fingerprint(certificate: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(certificate))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub(crate) cluster_id: Uuid,
    pub(crate) node_id: u64,
    pub(crate) name: String,
    pub(crate) address: String,
}

/// Everything a member needs to prove who it is.
pub struct Identity {
    pub(crate) dir: PathBuf,
    pub(crate) settings: Settings,
    pub(crate) ca_pem: String,
    pub(crate) certificate_pem: String,
    pub(crate) key_pem: Zeroizing<String>,
    pub(crate) jwt_secret: Zeroizing<String>,
}

fn write_private(path: &Path, content: &[u8]) -> CoreResult<()> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let failed = |err| storage_error(&format!("failed to write {}", path.display()), err);
    let mut file = options.open(path).map_err(failed)?;
    file.write_all(content).map_err(failed)?;
    file.sync_all().map_err(failed)
}

impl Identity {
    /// `None` if the host is not a member of a cluster.
    pub fn load(dir: &Path) -> CoreResult<Option<Self>> {
        if !dir.join(SETTINGS_FILE).exists() {
            return Ok(None);
        }
        let read = |file: &str| {
            let path = dir.join(file);
            std::fs::read_to_string(&path)
                .map_err(|err| storage_error(&format!("failed to read {}", path.display()), err))
        };
        let settings = serde_json::from_str(&read(SETTINGS_FILE)?)
            .map_err(|err| storage_error("the cluster settings are damaged", err))?;
        Ok(Some(Self {
            dir: dir.to_owned(),
            settings,
            ca_pem: read(CA_FILE)?,
            certificate_pem: read(CERTIFICATE_FILE)?,
            key_pem: read(KEY_FILE)?.into(),
            jwt_secret: read(JWT_FILE)?.into(),
        }))
    }

    /// The settings are written last, because they decide whether the host is a member.
    pub(crate) fn save(&self) -> CoreResult<()> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|err| storage_error("failed to create the cluster directory", err))?;
        write_private(&self.dir.join(CA_FILE), self.ca_pem.as_bytes())?;
        write_private(
            &self.dir.join(CERTIFICATE_FILE),
            self.certificate_pem.as_bytes(),
        )?;
        write_private(&self.dir.join(KEY_FILE), self.key_pem.as_bytes())?;
        write_private(&self.dir.join(JWT_FILE), self.jwt_secret.as_bytes())?;
        self.save_settings()
    }

    pub(crate) fn save_settings(&self) -> CoreResult<()> {
        let settings = serde_json::to_vec_pretty(&self.settings)
            .map_err(|err| storage_error("failed to encode the cluster settings", err))?;
        write_private(&self.dir.join(SETTINGS_FILE), &settings)
    }

    pub fn node_name(&self) -> &str {
        &self.settings.name
    }

    /// `host:port` that the other hosts connect to.
    pub fn address(&self) -> &str {
        &self.settings.address
    }

    /// Key that signs the sessions of users, the same on every host.
    pub fn jwt_secret(&self) -> &Zeroizing<String> {
        &self.jwt_secret
    }

    pub(crate) fn log_path(&self) -> PathBuf {
        self.dir.join("raft.redb")
    }

    fn certificates(&self) -> CoreResult<Vec<CertificateDer<'static>>> {
        certificates(&self.certificate_pem)
    }

    fn key(&self) -> CoreResult<PrivateKeyDer<'static>> {
        PrivateKeyDer::from_pem_slice(self.key_pem.as_bytes())
            .map_err(|err| crypto_error("failed to read the key of this host", err))
    }

    pub(crate) fn fingerprint(&self) -> CoreResult<String> {
        let certificates = self.certificates()?;
        let certificate = certificates
            .first()
            .ok_or_else(|| CoreError::Crypto("this host has no certificate".to_owned()))?;
        Ok(fingerprint(certificate))
    }

    /// Clients without a certificate are let in, because a host that wants to join has none yet.
    /// [`crate::server`] decides what they may do.
    pub(crate) fn server_config(&self) -> CoreResult<ServerConfig> {
        let provider = Arc::new(crypto_provider());
        let roots = Arc::new(roots(&self.ca_pem)?);
        let verifier = WebPkiClientVerifier::builder_with_provider(roots, Arc::clone(&provider))
            .allow_unauthenticated()
            .build()
            .map_err(|err| crypto_error("failed to set up client certificates", err))?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|err| crypto_error("TLS 1.3 is not supported", err))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(self.certificates()?, self.key()?)
            .map_err(|err| crypto_error("the certificate and key do not match", err))?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(config)
    }

    pub(crate) fn client_config(&self) -> CoreResult<ClientConfig> {
        client_config(&self.ca_pem)?
            .with_client_auth_cert(self.certificates()?, self.key()?)
            .map_err(|err| crypto_error("the certificate and key do not match", err))
    }
}

#[allow(
    deprecated,
    reason = "ring lacks post-quantum key exchange, but is the workspace's only TLS provider"
)]
pub(crate) fn crypto_provider() -> CryptoProvider {
    ring::default_provider()
}

fn certificates(pem: &str) -> CoreResult<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|err| crypto_error("failed to read a certificate", err))
}

fn roots(ca_pem: &str) -> CoreResult<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for certificate in certificates(ca_pem)? {
        roots
            .add(certificate)
            .map_err(|err| crypto_error("the cluster certificate is not usable", err))?;
    }
    Ok(roots)
}

pub(crate) fn client_config(
    ca_pem: &str,
) -> CoreResult<rustls::ConfigBuilder<ClientConfig, rustls::client::WantsClientCert>> {
    Ok(
        ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|err| crypto_error("TLS 1.3 is not supported", err))?
            .with_root_certificates(roots(ca_pem)?),
    )
}

fn named(params: &mut CertificateParams, name: &str) {
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, name);
    params.not_before = date_time_ymd(2025, 1, 1);
    // Membership is what expires: a removed host is refused although its certificate is valid.
    params.not_after = date_time_ymd(2125, 1, 1);
}

fn ca_params(cluster_id: Uuid) -> CoreResult<CertificateParams> {
    let mut params = CertificateParams::new(Vec::new())
        .map_err(|err| crypto_error("failed to prepare the cluster certificate", err))?;
    named(&mut params, &format!("WhiteR VE cluster {cluster_id}"));
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    Ok(params)
}

/// Creates a certificate authority. Returns its certificate and key.
pub(crate) fn create_ca(cluster_id: Uuid) -> CoreResult<(String, Zeroizing<String>)> {
    let key = KeyPair::generate().map_err(|err| crypto_error("failed to create a key", err))?;
    let certificate = ca_params(cluster_id)?
        .self_signed(&key)
        .map_err(|err| crypto_error("failed to create the cluster certificate", err))?;
    Ok((certificate.pem(), Zeroizing::new(key.serialize_pem())))
}

/// Returns a new private key and a request to certify it.
pub(crate) fn create_request() -> CoreResult<(Zeroizing<String>, String)> {
    let key = KeyPair::generate().map_err(|err| crypto_error("failed to create a key", err))?;
    let request = CertificateParams::new(Vec::new())
        .and_then(|params| params.serialize_request(&key))
        .and_then(|request| request.pem())
        .map_err(|err| crypto_error("failed to create a certificate request", err))?;
    Ok((Zeroizing::new(key.serialize_pem()), request))
}

/// Certifies the key in `request` for the host `node`. Nothing else in the request is used.
pub(crate) fn sign_request(
    ca_pem: &str,
    ca_key_pem: &str,
    request: &str,
    node: &str,
) -> CoreResult<String> {
    validate_node_name(node)?;
    let ca_key = KeyPair::from_pem(ca_key_pem)
        .map_err(|err| crypto_error("failed to read the cluster key", err))?;
    let ca = CertificateParams::from_ca_cert_pem(ca_pem)
        .and_then(|params| params.self_signed(&ca_key))
        .map_err(|err| crypto_error("failed to read the cluster certificate", err))?;
    let mut request = CertificateSigningRequestParams::from_pem(request)
        .map_err(|_| CoreError::Validation("the certificate request is not valid".to_owned()))?;
    let name = certificate_name(node);
    let mut params = CertificateParams::new(vec![name.clone()])
        .map_err(|err| crypto_error("failed to prepare a certificate", err))?;
    named(&mut params, &name);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    request.params = params;
    let certificate = request
        .signed_by(&ca, &ca_key)
        .map_err(|err| crypto_error("failed to sign a certificate", err))?;
    Ok(certificate.pem())
}

/// Lets one host join within a limited time. Contains everything it has to know, including the
/// certificate that proves that it is talking to the right cluster.
#[derive(Clone, Serialize, Deserialize)]
pub struct JoinToken {
    pub(crate) secret: Zeroizing<String>,
    pub(crate) ca_pem: String,
    /// Names and addresses of the current members.
    pub(crate) members: Vec<(String, String)>,
}

impl fmt::Display for JoinToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_vec(self).map_err(|_| fmt::Error)?;
        f.write_str(&URL_SAFE_NO_PAD.encode(json))
    }
}

impl FromStr for JoinToken {
    type Err = CoreError;

    fn from_str(text: &str) -> CoreResult<Self> {
        URL_SAFE_NO_PAD
            .decode(text.trim())
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .ok_or_else(|| CoreError::Validation("this is not a join token".to_owned()))
    }
}

pub(crate) fn hash_secret(secret: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(secret.as_bytes()))
}

pub(crate) fn random_secret() -> Zeroizing<String> {
    use rand::RngCore;

    let mut bytes = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(bytes.as_mut());
    Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}
