//! Certificate pinning against a local TLS server with a self-signed certificate.

use std::fmt::Write as _;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use whiter_client::{ClientError, ClusterProfile, WhiteRClient};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn profile(endpoint: String, pin: Option<String>) -> ClusterProfile {
    ClusterProfile {
        name: "pin-test".to_owned(),
        endpoints: vec![endpoint],
        tls_sha256_pin: pin,
    }
}

fn hex_digest(certificate: &CertificateDer<'_>) -> String {
    Sha256::digest(certificate)
        .iter()
        .fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Answers every HTTP request on every connection with an empty JSON list.
async fn serve_empty_lists(listener: TcpListener, acceptor: TlsAcceptor) {
    while let Ok((stream, _)) = listener.accept().await {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            // Fails for clients that reject the certificate.
            let Ok(mut tls) = acceptor.accept(stream).await else {
                return;
            };
            let mut request = [0u8; 4096];
            if matches!(tls.read(&mut request).await, Ok(read) if read > 0) {
                let _ = tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                          content-length: 2\r\nconnection: close\r\n\r\n[]",
                    )
                    .await;
                let _ = tls.shutdown().await;
            }
        });
    }
}

#[test]
fn only_the_pinned_certificate_is_accepted() -> TestResult {
    #[allow(deprecated, reason = "ring is the workspace's only TLS provider")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])?;
        let certificate = generated.cert.der().clone();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));
        let pin = hex_digest(&certificate);
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("https://{}", listener.local_addr()?);
        tokio::spawn(serve_empty_lists(
            listener,
            TlsAcceptor::from(Arc::new(config)),
        ));

        let pinned = WhiteRClient::new(&profile(endpoint.clone(), Some(pin.clone())))?;
        assert!(pinned.list_nodes().await?.is_empty());

        // The first digit differs, everything else matches.
        let flipped = if pin.starts_with('0') { "1" } else { "0" };
        let wrong_pin = format!("{flipped}{}", pin.get(1..).unwrap_or_default());
        let mismatched = WhiteRClient::new(&profile(endpoint.clone(), Some(wrong_pin)))?;
        assert!(matches!(
            mismatched.list_nodes().await,
            Err(ClientError::TlsPinMismatch(reported)) if reported == endpoint
        ));

        // Without a pin the usual checks apply and reject a self-signed certificate.
        let unpinned = WhiteRClient::new(&profile(endpoint, None))?;
        assert!(matches!(
            unpinned.list_nodes().await,
            Err(ClientError::Network(_))
        ));
        Ok(())
    })
}

#[test]
fn unusable_pins_fail_when_the_client_is_created() {
    let https = || "https://127.0.0.1:8443".to_owned();
    assert!(matches!(
        WhiteRClient::new(&profile(https(), Some("not-a-fingerprint".to_owned()))),
        Err(ClientError::InvalidTlsPin(_))
    ));
    assert!(matches!(
        WhiteRClient::new(&profile(
            "http://127.0.0.1:8443".to_owned(),
            Some("ab".repeat(32))
        )),
        Err(ClientError::InvalidEndpoint(_))
    ));
}
