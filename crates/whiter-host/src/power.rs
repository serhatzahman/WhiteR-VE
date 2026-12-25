//! Switching other hosts on and off.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::net::UdpSocket;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult};
use whiter_ha::{Bmc, BmcProtocol, WakeOnLan};

use crate::command::run_command;
use crate::control::{PowerAction, PowerState};

const WAKE_PORT: u16 = 9;
/// Datagrams can get lost.
const WAKE_REPEATS: u32 = 3;
const TIMEOUT: Duration = Duration::from_secs(20);

fn failed(err: impl std::fmt::Display) -> CoreError {
    CoreError::Unavailable(format!("the management controller does not answer: {err}"))
}

/// Six times 0xff, followed by 16 repetitions of the address.
fn magic_packet(mac: [u8; 6]) -> Vec<u8> {
    let mut packet = vec![0xff; 6];
    packet.extend(mac.repeat(16));
    packet
}

pub(crate) async fn wake(target: &WakeOnLan) -> CoreResult<()> {
    let packet = magic_packet(target.mac_bytes()?);
    let failed =
        |err: std::io::Error| CoreError::Hypervisor(format!("failed to wake a host: {err}"));
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .map_err(failed)?;
    socket.set_broadcast(true).map_err(failed)?;
    let address = SocketAddr::from((target.broadcast, WAKE_PORT));
    for _ in 0..WAKE_REPEATS {
        socket.send_to(&packet, address).await.map_err(failed)?;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

pub(crate) async fn state(bmc: &Bmc, password: &str) -> CoreResult<PowerState> {
    bmc.validate()?;
    match bmc.protocol {
        BmcProtocol::Ipmi => {
            let answer = ipmi(bmc, password, "status").await?;
            parse_ipmi_state(&answer)
                .ok_or_else(|| failed(format_args!("unexpected answer '{}'", answer.trim())))
        }
        BmcProtocol::Redfish => Redfish::new(bmc, password)?.state().await,
    }
}

pub(crate) async fn control(bmc: &Bmc, password: &str, action: PowerAction) -> CoreResult<()> {
    bmc.validate()?;
    match bmc.protocol {
        BmcProtocol::Ipmi => {
            let command = match action {
                PowerAction::On => "on",
                PowerAction::Off => "soft",
                PowerAction::ForceOff => "off",
            };
            ipmi(bmc, password, command).await.map(|_| ())
        }
        BmcProtocol::Redfish => Redfish::new(bmc, password)?.reset(action).await,
    }
}

async fn ipmi(bmc: &Bmc, password: &str, action: &str) -> CoreResult<String> {
    let mut command = Command::new("ipmitool");
    // Arguments are visible to all users of the host, the environment is not.
    command
        .args(["-I", "lanplus", "-H", &bmc.address, "-U", &bmc.username])
        .args(["-E", "chassis", "power", action])
        .env("IPMI_PASSWORD", password);
    match run_command(&mut command, TIMEOUT).await {
        Err(CoreError::Hypervisor(reason)) => Err(failed(reason)),
        other => other,
    }
}

fn parse_ipmi_state(answer: &str) -> Option<PowerState> {
    match answer.trim().rsplit(' ').next()? {
        "on" => Some(PowerState::On),
        "off" => Some(PowerState::Off),
        _ => None,
    }
}

struct Redfish<'a> {
    client: reqwest::Client,
    bmc: &'a Bmc,
    password: &'a str,
}

impl<'a> Redfish<'a> {
    fn new(bmc: &'a Bmc, password: &'a str) -> CoreResult<Self> {
        let builder = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .https_only(true)
            // The password must not follow a redirection to somewhere else.
            .redirect(reqwest::redirect::Policy::none());
        let builder = match &bmc.certificate_sha256 {
            Some(pin) => builder.use_preconfigured_tls(pinned_tls(pin)?),
            None => builder,
        };
        Ok(Self {
            client: builder.build().map_err(failed)?,
            bmc,
            password,
        })
    }

    fn url(&self, path: &str) -> CoreResult<String> {
        // Paths come from the controller itself.
        let is_plain = path.bytes().all(|b| b.is_ascii_graphic()) && !path.contains(['@', '\\']);
        if !path.starts_with("/redfish/v1") || !is_plain || path.contains("..") {
            return Err(failed("it refers to an unexpected address"));
        }
        let address = if self.bmc.address.contains(':') {
            format!("[{}]", self.bmc.address)
        } else {
            self.bmc.address.clone()
        };
        Ok(format!("https://{address}{path}"))
    }

    async fn get(&self, path: &str) -> CoreResult<Value> {
        let request = self
            .client
            .get(self.url(path)?)
            .basic_auth(&self.bmc.username, Some(self.password));
        let answer = request.send().await.map_err(failed)?;
        let answer = answer.error_for_status().map_err(failed)?;
        answer.json().await.map_err(failed)
    }

    /// The only computer in most cases, and the first one of a chassis.
    async fn system(&self) -> CoreResult<(String, Value)> {
        let systems = self.get("/redfish/v1/Systems").await?;
        let path = systems
            .pointer("/Members/0/@odata.id")
            .and_then(Value::as_str)
            .ok_or_else(|| failed("it does not know any computer"))?;
        Ok((path.to_owned(), self.get(path).await?))
    }

    async fn state(&self) -> CoreResult<PowerState> {
        let (_, system) = self.system().await?;
        match system.get("PowerState").and_then(Value::as_str) {
            Some("Off") => Ok(PowerState::Off),
            Some(_) => Ok(PowerState::On),
            None => Err(failed("it does not say whether the host is on")),
        }
    }

    async fn reset(&self, action: PowerAction) -> CoreResult<()> {
        let (path, system) = self.system().await?;
        let target = system
            .pointer("/Actions/#ComputerSystem.Reset/target")
            .and_then(Value::as_str)
            .map_or_else(
                || format!("{path}/Actions/ComputerSystem.Reset"),
                str::to_owned,
            );
        let kind = match action {
            PowerAction::On => "On",
            PowerAction::Off => "GracefulShutdown",
            PowerAction::ForceOff => "ForceOff",
        };
        let mut body = Map::new();
        body.insert("ResetType".to_owned(), Value::from(kind));
        let request = self
            .client
            .post(self.url(&target)?)
            .basic_auth(&self.bmc.username, Some(self.password))
            .json(&Value::Object(body));
        let answer = request.send().await.map_err(failed)?;
        answer.error_for_status().map_err(failed).map(|_| ())
    }
}

/// Accepts exactly one certificate, because controllers usually have one they made themselves.
#[derive(Debug)]
struct Pinned {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

fn pinned_tls(fingerprint: &str) -> CoreResult<rustls::ClientConfig> {
    #[allow(
        deprecated,
        reason = "ring lacks post-quantum key exchange, but is the workspace's only TLS provider"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(Pinned {
        fingerprint: fingerprint.to_ascii_lowercase(),
        provider: Arc::clone(&provider),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(failed)?;
    Ok(config
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth())
}

fn fingerprint(certificate: &[u8]) -> String {
    let digest = Sha256::digest(certificate);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity) == self.fingerprint {
            return Ok(ServerCertVerified::assertion());
        }
        Err(rustls::Error::General(
            "the certificate of the controller is not the expected one".to_owned(),
        ))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn bmc(address: &str) -> Bmc {
        Bmc {
            protocol: BmcProtocol::Redfish,
            address: address.to_owned(),
            username: "admin".to_owned(),
            certificate_sha256: Some("ab".repeat(32)),
        }
    }

    #[test]
    fn wake_packets_repeat_the_address() {
        let packet = magic_packet([1, 2, 3, 4, 5, 6]);
        assert_eq!(packet.len(), 102);
        assert!(packet.starts_with(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 2]));
        assert!(packet.ends_with(&[1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn ipmi_answers_are_understood() {
        assert_eq!(
            parse_ipmi_state("Chassis Power is on\n"),
            Some(PowerState::On)
        );
        assert_eq!(
            parse_ipmi_state("Chassis Power is off\n"),
            Some(PowerState::Off)
        );
        assert_eq!(parse_ipmi_state("Error\n"), None);
    }

    #[test]
    fn controllers_cannot_send_the_password_elsewhere() -> TestResult {
        let bmc = bmc("2001:db8::1");
        let redfish = Redfish::new(&bmc, "secret")?;
        assert_eq!(
            redfish.url("/redfish/v1/Systems/1")?,
            "https://[2001:db8::1]/redfish/v1/Systems/1"
        );
        for path in [
            "https://evil.example/",
            "//evil.example/redfish/v1",
            "/redfish/v1@evil.example",
            "/redfish/v1/../../x",
        ] {
            assert!(redfish.url(path).is_err(), "{path}");
        }
        Ok(())
    }
}
