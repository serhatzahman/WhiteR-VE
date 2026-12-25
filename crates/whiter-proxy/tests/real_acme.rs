//! Requests certificates from Pebble, the test server of Let's Encrypt.
//!
//! ```text
//! WHITER_TEST_PEBBLE_DIR=/dir/with/pebble/and/pebble-challtestsrv \
//!     cargo test -p whiter-proxy --test real_acme -- --ignored
//! ```

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use uuid::Uuid;
use whiter_core::{RedbStateStore, StateStore, VaultArgon2Params, VaultCipher};
use whiter_proxy::{AcmeConfig, ActiveRoute, CertificateState, Proxy, ProxyConfig};

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

const DOMAIN: &str = "www.example.com";
const REFUSED: &str = "refused.example.com";
const VALIDITY_SECS: u64 = 30;

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Certificate authority that believes that all domains lead to this host.
struct Pebble {
    _processes: [Process; 2],
    _dir: tempfile::TempDir,
    directory: String,
    management: SocketAddr,
    /// Trusted by its clients.
    root: PathBuf,
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

impl Pebble {
    fn start(proxy_port: u16) -> Result<Self, TestError> {
        let programs = std::env::var_os("WHITER_TEST_PEBBLE_DIR");
        let programs = PathBuf::from(programs.ok_or("WHITER_TEST_PEBBLE_DIR is not set")?);
        let dir = tempfile::tempdir()?;
        let (listen, management, names) = (free_port()?, free_port()?, free_port()?);
        let certified = rcgen::generate_simple_self_signed(["localhost".to_owned()])?;
        let (root, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
        std::fs::write(&root, certified.cert.pem())?;
        std::fs::write(&key, certified.key_pair.serialize_pem())?;
        let config = format!(
            r#"{{"pebble": {{"listenAddress": "127.0.0.1:{listen}",
                "managementListenAddress": "127.0.0.1:{management}",
                "certificate": {root:?}, "privateKey": {key:?},
                "httpPort": {proxy_port}, "tlsPort": 1, "domainBlocklist": ["{REFUSED}"],
                "profiles": {{"default": {{"description": "short",
                    "validityPeriod": {VALIDITY_SECS}}}}}}}}}"#
        );
        let config_file = dir.path().join("config.json");
        std::fs::write(&config_file, config)?;
        let start = |program: &str, args: &[&str]| {
            let mut command = Command::new(programs.join(program));
            command.args(args).env("PEBBLE_VA_NOSLEEP", "1");
            command.stdout(Stdio::null()).stderr(Stdio::null());
            command.spawn().map(Process)
        };
        let names = format!("127.0.0.1:{names}");
        let resolver = start(
            "pebble-challtestsrv",
            &[
                "-dnsserver",
                &names,
                "-management",
                "127.0.0.1:0",
                "-defaultIPv6",
                "",
                "-http01",
                "",
                "-https01",
                "",
                "-tlsalpn01",
                "",
                "-doh",
                "",
            ],
        )?;
        let config_file = config_file.to_string_lossy().into_owned();
        let authority = start("pebble", &["-config", &config_file, "-dnsserver", &names])?;
        Ok(Self {
            _processes: [resolver, authority],
            _dir: dir,
            directory: format!("https://localhost:{listen}/dir"),
            management: ([127, 0, 0, 1], management).into(),
            root,
        })
    }

    /// The certificate that everything it issues can be traced back to.
    async fn issuer(&self) -> Result<CertificateDer<'static>, TestError> {
        let trusted = CertificateDer::from_pem_file(&self.root)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match connect(self.management, "localhost", trusted.clone()).await {
                Ok(stream) => break stream,
                Err(err) if Instant::now() > deadline => return Err(err),
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        };
        let request = "GET /roots/0 HTTP/1.0\r\nHost: localhost\r\n\r\n";
        stream.write_all(request.as_bytes()).await?;
        let mut response = Vec::new();
        // The end is not announced properly.
        let _ = stream.read_to_end(&mut response).await;
        Ok(CertificateDer::from_pem_slice(&response)?)
    }
}

type Stream = tokio_rustls::client::TlsStream<TcpStream>;

async fn connect(
    address: SocketAddr,
    name: &'static str,
    root: CertificateDer<'static>,
) -> Result<Stream, TestError> {
    #[allow(deprecated, reason = "the workspace's only TLS provider")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(root)?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let stream = TcpStream::connect(address).await?;
    let connector = TlsConnector::from(Arc::new(config));
    Ok(connector
        .connect(ServerName::try_from(name)?, stream)
        .await?)
}

async fn start_proxy(
    pebble: &Pebble,
    http: SocketAddr,
    store: &Arc<dyn StateStore>,
) -> Result<Proxy, TestError> {
    let config = ProxyConfig {
        http: Some(http),
        https: Some(([127, 0, 0, 1], 0).into()),
        acme: Some(AcmeConfig {
            directory: pebble.directory.clone(),
            contact: Some("admin@example.com".to_owned()),
            root: Some(Path::new(&pebble.root).to_owned()),
        }),
    };
    let proxy = Proxy::start(config, Arc::clone(store)).await?;
    let route = |domain: &str| ActiveRoute {
        id: Uuid::new_v4(),
        domain: Some(domain.to_owned()),
        https: true,
        tailnet: false,
        upstream: None,
    };
    proxy.set_routes(vec![route(REFUSED), route(DOMAIN)]);
    Ok(proxy)
}

/// Waits for a certificate other than `known`, and returns the one clients see.
async fn new_certificate(
    proxy: &Proxy,
    issuer: &CertificateDer<'static>,
    known: Option<&CertificateDer<'static>>,
) -> Result<CertificateDer<'static>, TestError> {
    let https = proxy.https_address().ok_or("no address")?;
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Ok(stream) = connect(https, DOMAIN, issuer.clone()).await {
            let chain = stream.get_ref().1.peer_certificates();
            let first = chain.and_then(|chain| chain.first());
            let first = first.ok_or("no certificate")?.clone().into_owned();
            if known != Some(&first) {
                return Ok(first);
            }
        }
        if Instant::now() > deadline {
            return Err(format!("no new certificate: {:?}", proxy.certificate(DOMAIN)).into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[test]
#[ignore = "needs Pebble"]
fn certificates_are_requested_kept_and_renewed() -> TestResult {
    tokio::runtime::Runtime::new()?.block_on(async {
        let vault = VaultCipher::with_params("passphrase", VaultArgon2Params::fast_for_tests())?;
        let store: Arc<dyn StateStore> = Arc::new(RedbStateStore::in_memory(vault)?);
        let http = SocketAddr::from(([127, 0, 0, 1], free_port()?));
        let pebble = Pebble::start(http.port())?;
        let issuer = pebble.issuer().await?;

        let proxy = start_proxy(&pebble, http, &store).await?;
        let first = new_certificate(&proxy, &issuer, None).await?;
        let requested = Instant::now();
        assert!(matches!(
            proxy.certificate(DOMAIN),
            Some(CertificateState::Valid { .. })
        ));
        // Domains are handled one after the other.
        let deadline = Instant::now() + Duration::from_secs(20);
        let error = loop {
            match proxy.certificate(REFUSED) {
                Some(CertificateState::Failed { error, .. }) => break error,
                other if Instant::now() > deadline => return Err(format!("{other:?}").into()),
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        };
        assert!(error.contains(REFUSED), "{error}");
        let account = store.host_secret("acme/account")?.ok_or("no account")?;

        // Used again after a restart, until a third of its time is left.
        drop(proxy);
        let proxy = start_proxy(&pebble, http, &store).await?;
        assert_eq!(new_certificate(&proxy, &issuer, None).await?, first);
        drop(proxy);
        tokio::time::sleep_until(requested + Duration::from_secs(VALIDITY_SECS * 2 / 3 + 1)).await;
        let proxy = start_proxy(&pebble, http, &store).await?;
        new_certificate(&proxy, &issuer, Some(&first)).await?;
        let kept = store.host_secret("acme/account")?.ok_or("no account")?;
        assert!(*account == *kept, "another account was registered");
        Ok(())
    })
}
