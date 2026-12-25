//! SHA-256 certificate pinning for cluster endpoints, which usually have self-signed certificates.

use std::sync::{Arc, Mutex, PoisonError};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{ClientError, Tunnel};

/// SHA-256 fingerprint of a DER-encoded server certificate.
#[derive(Debug, Clone, Copy)]
struct CertificatePin([u8; 32]);

impl CertificatePin {
    /// Parses 64 hex digits, optionally written as colon-separated bytes like `openssl` prints.
    fn parse(pin: &str) -> Result<Self, ClientError> {
        let invalid = || {
            ClientError::InvalidTlsPin(
                "expected a SHA-256 fingerprint of 64 hexadecimal digits".to_owned(),
            )
        };
        let digits: Vec<u8> = if pin.contains(':') {
            if !pin.split(':').all(|byte| byte.len() == 2) {
                return Err(invalid());
            }
            pin.bytes().filter(|byte| *byte != b':').collect()
        } else {
            pin.bytes().collect()
        };
        if digits.len() != 64 {
            return Err(invalid());
        }
        let mut bytes = [0u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
            *byte = pair
                .iter()
                .try_fold(0u8, |acc, digit| {
                    let value = char::from(*digit).to_digit(16)?;
                    Some((acc << 4) | u8::try_from(value).ok()?)
                })
                .ok_or_else(invalid)?;
        }
        Ok(Self(bytes))
    }
}

/// Accepts exactly the pinned end-entity certificate. The pin replaces chain, host name, and expiry
/// checks; the handshake signature still proves that the server holds the certificate's key.
#[derive(Debug)]
struct PinnedCertVerifier {
    pin: CertificatePin,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fingerprint = Sha256::digest(end_entity);
        if bool::from(fingerprint.as_slice().ct_eq(&self.pin.0)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn provider() -> Arc<CryptoProvider> {
    #[allow(
        deprecated,
        reason = "ring lacks post-quantum key exchange, but is the workspace's only TLS provider"
    )]
    Arc::new(ring::default_provider())
}

/// TLS configuration that accepts only the server certificate with the SHA-256 fingerprint `pin`.
pub fn pinned_tls_config(pin: &str) -> Result<ClientConfig, ClientError> {
    let pin = CertificatePin::parse(pin)?;
    let provider = provider();
    let config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|err| ClientError::TlsConfig(err.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier { pin, provider }))
        .with_no_client_auth();
    Ok(config)
}

/// TLS configuration for certificates of the public authorities, like that of all other requests.
pub(crate) fn public_tls_config() -> Result<ClientConfig, ClientError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| ClientError::TlsConfig(err.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// Remembers the certificate and accepts nothing.
#[derive(Debug)]
pub struct SeenCertificate {
    seen: Mutex<Option<String>>,
    provider: Arc<CryptoProvider>,
}

impl SeenCertificate {
    /// A TLS configuration with which every handshake fails, but not before the certificate of
    /// the server is known.
    pub fn record() -> Result<(ClientConfig, Arc<Self>), ClientError> {
        let provider = provider();
        let recorder = Arc::new(Self {
            seen: Mutex::new(None),
            provider: Arc::clone(&provider),
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| ClientError::TlsConfig(err.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::clone(&recorder) as Arc<dyn ServerCertVerifier>)
            .with_no_client_auth();
        Ok((config, recorder))
    }

    /// Its SHA-256 fingerprint.
    pub fn fingerprint(&self) -> Option<String> {
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.clone()
    }
}

impl ServerCertVerifier for SeenCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest = Sha256::digest(end_entity);
        let text = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
        Err(CertificateError::ApplicationVerificationFailure.into())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(CertificateError::ApplicationVerificationFailure.into())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(CertificateError::ApplicationVerificationFailure.into())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Asks a server for the SHA-256 fingerprint of its certificate. Someone has to compare it with
/// that on the server before it is used as a pin. Nothing is sent to the server.
pub async fn fingerprint(endpoint: &str, tunnel: Option<&Tunnel>) -> Result<String, ClientError> {
    let (config, recorder) = SeenCertificate::record()?;
    let builder = reqwest::Client::builder().use_preconfigured_tls(config);
    let builder = match tunnel {
        Some(tunnel) => builder.proxy(tunnel.proxy()?),
        None => builder,
    };
    let client = builder.build()?;
    let failure = client.get(endpoint).send().await.err();
    match (recorder.fingerprint(), failure) {
        (Some(seen), _) => Ok(seen),
        (None, Some(failure)) => Err(failure.into()),
        (None, None) => Err(ClientError::InvalidEndpoint(format!(
            "{endpoint} does not use TLS"
        ))),
    }
}

/// Whether `err` was caused by a server certificate that does not match the pin.
pub fn is_pin_mismatch(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(err);
    while let Some(err) = current {
        if let Some(tls_error) = err.downcast_ref::<rustls::Error>() {
            return matches!(
                tls_error,
                rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
            );
        }
        // `io::Error::source` skips the error it wraps, which is where rustls errors end up.
        let wrapped = err
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref);
        current = match wrapped {
            Some(inner) => Some(inner),
            None => err.source(),
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_accept_plain_and_colon_separated_hex() -> Result<(), ClientError> {
        let plain = "0aFF".repeat(16);
        let expected = [[0x0a, 0xff]; 16].concat();
        assert_eq!(CertificatePin::parse(&plain)?.0.as_slice(), expected);
        let colons = vec!["0A:FF"; 16].join(":");
        assert_eq!(CertificatePin::parse(&colons)?.0.as_slice(), expected);
        Ok(())
    }

    #[test]
    fn malformed_pins_are_rejected() {
        let long = "a".repeat(66);
        let non_hex = "g".repeat(64);
        let shifted = format!("a:{}", "a".repeat(63));
        let multibyte = "\u{0131}".repeat(32);
        for pin in ["", "abcd", &long, &non_hex, &shifted, &multibyte] {
            assert!(
                matches!(
                    CertificatePin::parse(pin),
                    Err(ClientError::InvalidTlsPin(_))
                ),
                "{pin:?}"
            );
        }
    }
}
