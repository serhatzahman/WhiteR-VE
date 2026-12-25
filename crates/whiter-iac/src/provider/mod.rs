//! Provider for Terraform and OpenTofu, which start it as a process and talk to it over gRPC
//! (`tfplugin6`) on a local socket.

mod messages;
mod resources;
mod schema;
mod server;
mod tls;
mod value;

use std::io::Write;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsAcceptor;

use crate::IacError;
use crate::provider::server::Service;

/// Terraform sets this to show that it is the one who starts the process.
const COOKIE: (&str, &str) = (
    "TF_PLUGIN_MAGIC_COOKIE",
    "d602bf8f470bc67ca7faa0386276bbdd4330efaf76d1a219cb4d6991ca9872b2",
);
const CORE_PROTOCOL: u8 = 1;
const PROTOCOL: u8 = 6;

fn failed(what: &str, err: &dyn std::fmt::Display) -> IacError {
    IacError::Provider(format!("failed to {what}: {err}"))
}

/// Serves Terraform until it is done.
pub async fn serve() -> Result<(), IacError> {
    if std::env::var(COOKIE.0).as_deref() != Ok(COOKIE.1) {
        return Err(IacError::Provider(
            "this program is started by Terraform or OpenTofu, not by people".to_owned(),
        ));
    }
    let versions = std::env::var("PLUGIN_PROTOCOL_VERSIONS").unwrap_or_default();
    let mut versions = versions.split(',').filter(|version| !version.is_empty());
    let speaks_ours = versions.clone().next().is_none()
        || versions.any(|version| version.trim().parse() == Ok(PROTOCOL));
    if !speaks_ours {
        return Err(IacError::Provider(format!(
            "Terraform 1.0 or newer is needed, which speaks version {PROTOCOL} of the protocol"
        )));
    }
    let (acceptor, certificate) = match std::env::var("PLUGIN_CLIENT_CERT") {
        Ok(pem) if !pem.is_empty() => {
            let (config, certificate) = tls::configure(&pem)?;
            let certificate = STANDARD_NO_PAD.encode(&certificate);
            (Some(TlsAcceptor::from(Arc::new(config))), certificate)
        }
        _ => (None, String::new()),
    };
    // Terraform gets the signal as well and says what has to happen.
    tokio::spawn(async { while tokio::signal::ctrl_c().await.is_ok() {} });

    let service = Service::default();
    listen(&service, acceptor, &certificate).await
}

/// Tells Terraform where to connect.
fn announce(network: &str, address: &str, certificate: &str) -> Result<(), IacError> {
    let mut stdout = std::io::stdout().lock();
    writeln!(
        stdout,
        "{CORE_PROTOCOL}|{PROTOCOL}|{network}|{address}|grpc|{certificate}"
    )
    .and_then(|()| stdout.flush())
    .map_err(|err| failed("announce the socket", &err))
}

#[cfg(unix)]
async fn listen(
    service: &Service,
    acceptor: Option<TlsAcceptor>,
    certificate: &str,
) -> Result<(), IacError> {
    use std::os::unix::fs::DirBuilderExt;

    let base = std::env::var_os("PLUGIN_UNIX_SOCKET_DIR").filter(|dir| !dir.is_empty());
    let base = base.map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    // Only this user can connect, even if there is no TLS.
    let dir = base.join(format!("whiter-{}", uuid::Uuid::new_v4().simple()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|err| failed("create a directory for the socket", &err))?;
    let path = dir.join("plugin.sock");
    let result = async {
        let listener =
            tokio::net::UnixListener::bind(&path).map_err(|err| failed("open the socket", &err))?;
        announce("unix", &path.to_string_lossy(), certificate)?;
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted.map_err(|err| failed("accept Terraform", &err))?;
                    greet(service, acceptor.clone(), stream);
                }
                () = service.finished() => return Ok(()),
            }
        }
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(not(unix))]
async fn listen(
    service: &Service,
    acceptor: Option<TlsAcceptor>,
    certificate: &str,
) -> Result<(), IacError> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|err| failed("open the socket", &err))?;
    let address = listener
        .local_addr()
        .map_err(|err| failed("open the socket", &err))?;
    announce("tcp", &address.to_string(), certificate)?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted.map_err(|err| failed("accept Terraform", &err))?;
                greet(service, acceptor.clone(), stream);
            }
            () = service.finished() => return Ok(()),
        }
    }
}

fn greet<S>(service: &Service, acceptor: Option<TlsAcceptor>, stream: S)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service.clone();
    tokio::spawn(async move {
        let result = match acceptor {
            Some(acceptor) => match acceptor.accept(stream).await {
                Ok(stream) => service.speak(stream).await,
                Err(err) => Err(err.to_string()),
            },
            None => service.speak(stream).await,
        };
        if let Err(err) = result {
            eprintln!("a connection of Terraform ended: {err}");
        }
    });
}
