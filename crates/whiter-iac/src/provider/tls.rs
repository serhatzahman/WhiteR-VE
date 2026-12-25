//! TLS between Terraform and this process. Both make a certificate for a single run and tell the
//! other one in the environment and on the standard output.

use std::sync::Arc;

use p521::ecdsa::signature::Verifier;
use p521::ecdsa::{Signature, VerifyingKey};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::IacError;

/// Accepts exactly the certificate that Terraform has announced.
#[derive(Debug)]
struct Announced {
    certificate: CertificateDer<'static>,
    provider: Arc<CryptoProvider>,
}

fn bad_signature() -> rustls::Error {
    CertificateError::BadSignature.into()
}

/// Terraform uses P-521, which `ring` does not know.
fn verify_p521(
    message: &[u8],
    certificate: &CertificateDer<'_>,
    signature: &[u8],
) -> Result<(), rustls::Error> {
    let encoding = |_| rustls::Error::from(CertificateError::BadEncoding);
    let (_, parsed) = X509Certificate::from_der(certificate).map_err(encoding)?;
    let key = &parsed.public_key().subject_public_key.data;
    let key = VerifyingKey::from_sec1_bytes(key).map_err(|_| bad_signature())?;
    let signature = Signature::from_der(signature).map_err(|_| bad_signature())?;
    key.verify(message, &signature).map_err(|_| bad_signature())
}

impl ClientCertVerifier for Announced {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        if *end_entity == self.certificate {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // Only TLS 1.3 is offered.
        Err(bad_signature())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        if dss.scheme == SignatureScheme::ECDSA_NISTP521_SHA512 {
            verify_p521(message, cert, dss.signature())?;
            return Ok(HandshakeSignatureValid::assertion());
        }
        let known = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, known)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        let known = &self.provider.signature_verification_algorithms;
        let mut schemes = known.supported_schemes();
        schemes.push(SignatureScheme::ECDSA_NISTP521_SHA512);
        schemes
    }
}

/// Returns the configuration for this run and the certificate to announce.
pub(super) fn configure(
    client_pem: &str,
) -> Result<(ServerConfig, CertificateDer<'static>), IacError> {
    let failed = |err: String| IacError::Provider(format!("failed to set up TLS: {err}"));
    #[allow(deprecated, reason = "ring is the workspace's only TLS provider")]
    let provider = Arc::new(ring::default_provider());
    let announced = Announced {
        certificate: CertificateDer::from_pem_slice(client_pem.as_bytes())
            .map_err(|err| failed(err.to_string()))?,
        provider: Arc::clone(&provider),
    };
    let own = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .map_err(|err| failed(err.to_string()))?;
    let certificate = own.cert.der().clone();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(own.key_pair.serialize_der()));
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|err| failed(err.to_string()))?
        .with_client_cert_verifier(Arc::new(announced))
        .with_single_cert(vec![certificate.clone()], key)
        .map_err(|err| failed(err.to_string()))?;
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok((config, certificate))
}
