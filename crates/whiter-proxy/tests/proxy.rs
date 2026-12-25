//! Sends real requests through the proxy to a small server that repeats what it has received.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use uuid::Uuid;
use whiter_core::{RedbStateStore, StateStore, VaultArgon2Params, VaultCipher};
use whiter_proxy::{AcmeConfig, ActiveRoute, CertificateState, Proxy, ProxyConfig};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const DOMAIN: &str = "www.example.com";

fn block_on(test: impl Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Runtime::new()?.block_on(test)
}

fn store() -> Result<Arc<dyn StateStore>, Box<dyn std::error::Error>> {
    let vault = VaultCipher::with_params("passphrase", VaultArgon2Params::fast_for_tests())?;
    Ok(Arc::new(RedbStateStore::in_memory(vault)?))
}

/// Answers every request with its head. After `Upgrade: echo` it repeats what it receives.
async fn upstream() -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(BufReader::new(stream)));
        }
    });
    Ok(address)
}

async fn answer(mut stream: BufReader<TcpStream>) -> std::io::Result<()> {
    loop {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if stream.read_line(&mut head).await? == 0 {
                return Ok(());
            }
        }
        let head = head.to_lowercase();
        if head.contains("upgrade: echo") {
            let switch = "HTTP/1.1 101 Switching\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n";
            stream.write_all(switch.as_bytes()).await?;
            let (mut reader, mut writer) = tokio::io::split(stream);
            tokio::io::copy(&mut reader, &mut writer).await?;
            return Ok(());
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nX-Private: 1\r\nConnection: x-private\r\nContent-Length: {}\r\n\r\n{head}",
            head.len()
        );
        stream.write_all(response.as_bytes()).await?;
    }
}

fn route(upstream: Option<SocketAddr>) -> ActiveRoute {
    ActiveRoute {
        id: Uuid::new_v4(),
        domain: Some(DOMAIN.to_owned()),
        https: false,
        tailnet: false,
        upstream,
    }
}

/// Sends `request` as it is and returns everything that comes back.
async fn send(address: SocketAddr, request: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    let read = stream.read_to_end(&mut response);
    tokio::time::timeout(Duration::from_secs(10), read).await??;
    Ok(String::from_utf8_lossy(&response).to_lowercase())
}

fn get(host: &str, path: &str, headers: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}\r\n")
}

fn http_only() -> ProxyConfig {
    ProxyConfig {
        http: Some(([127, 0, 0, 1], 0).into()),
        ..ProxyConfig::default()
    }
}

#[test]
fn requests_reach_the_right_workload() -> TestResult {
    block_on(async {
        let proxy = Proxy::start(http_only(), store()?).await?;
        assert!(proxy.has_public_entrance() && !proxy.offers_https());
        let http = proxy.http_address().ok_or("no address")?;
        assert!(send(http, &get(DOMAIN, "/", "")).await?.contains(" 404 "));

        proxy.set_routes(vec![route(None)]);
        assert!(send(http, &get(DOMAIN, "/", "")).await?.contains(" 503 "));

        proxy.set_routes(vec![route(Some(upstream().await?))]);
        let spoofed = "X-Forwarded-For: 1.2.3.4\r\nX-Real-IP: 1.2.3.4\r\n\
                       Tailscale-User-Login: admin\r\nForwarded: for=1.2.3.4\r\n\
                       Connection: x-secret\r\nX-Secret: 1\r\nX-Other: 2\r\n";
        let request = get("WWW.example.com.:8080", "/a%20b?c=d", spoofed);
        let response = send(http, &request).await?;
        assert!(response.starts_with("http/1.1 200 ok"), "{response}");
        for expected in [
            "get /a%20b?c=d http/1.1",
            "host: www.example.com.:8080",
            "x-forwarded-for: 127.0.0.1",
            "x-forwarded-host: www.example.com\r",
            "x-forwarded-proto: http\r",
            "x-other: 2",
        ] {
            assert!(response.contains(expected), "{expected}\n{response}");
        }
        for unexpected in ["1.2.3.4", "tailscale", "x-secret", "x-private"] {
            assert!(!response.contains(unexpected), "{unexpected}\n{response}");
        }

        for (request, status) in [
            (get("other.example.com", "/", ""), " 404 "),
            (
                "GET / HTTP/1.1\r\nConnection: close\r\n\r\n".to_owned(),
                " 400 ",
            ),
            (get("a b", "/", ""), " 400 "),
            (
                "CONNECT x:1 HTTP/1.1\r\nHost: x:1\r\nConnection: close\r\n\r\n".to_owned(),
                " 405 ",
            ),
        ] {
            let response = send(http, &request).await?;
            assert!(response.contains(status), "{request}{response}");
        }

        // Nobody listens there any more.
        let gone = TcpListener::bind("127.0.0.1:0").await?.local_addr()?;
        proxy.set_routes(vec![route(Some(gone))]);
        assert!(send(http, &get(DOMAIN, "/", "")).await?.contains(" 502 "));
        Ok(())
    })
}

#[test]
fn connections_can_switch_to_other_protocols() -> TestResult {
    block_on(async {
        let proxy = Proxy::start(http_only(), store()?).await?;
        proxy.set_routes(vec![route(Some(upstream().await?))]);
        let http = proxy.http_address().ok_or("no address")?;
        let mut stream = BufReader::new(TcpStream::connect(http).await?);
        let request = format!(
            "GET / HTTP/1.1\r\nHost: {DOMAIN}\r\nConnection: keep-alive, Upgrade\r\n\
             Upgrade: echo\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await?;
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(stream.read_line(&mut head).await? > 0, "{head}");
        }
        let head = head.to_lowercase();
        assert!(
            head.contains(" 101 ") && head.contains("upgrade: echo"),
            "{head}"
        );
        for text in ["hello", "again"] {
            stream.write_all(text.as_bytes()).await?;
            let mut echo = [0; 5];
            stream.read_exact(&mut echo).await?;
            assert_eq!(echo, text.as_bytes());
        }
        Ok(())
    })
}

#[test]
fn the_local_entrance_only_leads_to_routes_for_the_tailnet() -> TestResult {
    block_on(async {
        let proxy = Proxy::start(ProxyConfig::default(), store()?).await?;
        assert!(!proxy.has_public_entrance());
        let upstream = upstream().await?;
        let private = route(Some(upstream));
        let shared = ActiveRoute {
            tailnet: true,
            domain: None,
            ..route(Some(upstream))
        };
        proxy.set_routes(vec![private.clone(), shared.clone()]);
        let target = proxy.local_target(shared.id);
        let (address, path) = target
            .strip_prefix("http://")
            .and_then(|rest| rest.split_once('/'))
            .ok_or("unexpected target")?;
        let address: SocketAddr = address.parse()?;
        assert!(address.ip().is_loopback());

        let identity = "Tailscale-User-Login: me\r\nX-Forwarded-Proto: https\r\n";
        for (rest, seen) in [("/a?b", "/a?b"), ("", "/"), ("?q", "/?q"), ("/", "/")] {
            let request = get("host.ts.net", &format!("/{path}{rest}"), identity);
            let response = send(address, &request).await?;
            for expected in [
                format!("get {seen} http/1.1").as_str(),
                "tailscale-user-login: me",
                "x-forwarded-proto: https",
            ] {
                assert!(response.contains(expected), "{expected}\n{response}");
            }
        }
        for path in [
            format!("/_whiter/{}/", private.id),
            "/_whiter/x".to_owned(),
            "/".to_owned(),
        ] {
            let response = send(address, &get(DOMAIN, &path, "")).await?;
            assert!(response.contains(" 404 "), "{response}");
        }
        Ok(())
    })
}

#[test]
fn https_uses_the_certificate_of_the_domain() -> TestResult {
    block_on(async {
        let store = store()?;
        let certified = rcgen::generate_simple_self_signed([DOMAIN.to_owned()])?;
        let stored = format!(
            "{{\"chain\": {:?}, \"key\": {:?}}}",
            certified.cert.pem(),
            certified.key_pair.serialize_pem()
        );
        store.put_host_secret(&format!("certificate/{DOMAIN}"), stored.as_bytes())?;
        let config = ProxyConfig {
            http: Some(([127, 0, 0, 1], 0).into()),
            https: Some(([127, 0, 0, 1], 0).into()),
            // Never needed, because the certificate is valid for a long time.
            acme: Some(AcmeConfig {
                directory: "https://127.0.0.1:1/directory".to_owned(),
                contact: None,
                root: None,
            }),
        };
        let proxy = Proxy::start(config, store).await?;
        assert!(proxy.offers_https());
        let upstream = upstream().await?;
        let secure = ActiveRoute {
            https: true,
            ..route(Some(upstream))
        };
        let plain = ActiveRoute {
            domain: Some("plain.example.com".to_owned()),
            ..route(Some(upstream))
        };
        let missing = ActiveRoute {
            domain: Some("missing.example.com".to_owned()),
            ..secure.clone()
        };
        proxy.set_routes(vec![secure, plain, missing]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !matches!(
            proxy.certificate("missing.example.com"),
            Some(CertificateState::Failed { .. })
        ) || !matches!(
            proxy.certificate(DOMAIN),
            Some(CertificateState::Valid { .. })
        ) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(proxy.certificate("plain.example.com"), None);

        let (http, https) = (
            proxy.http_address().ok_or("no address")?,
            proxy.https_address().ok_or("no address")?,
        );
        let response = send(http, &get(DOMAIN, "/a?b", "")).await?;
        let location = format!("location: https://{DOMAIN}:{}/a?b\r", https.port());
        assert!(
            response.contains(" 308 ") && response.contains(&location),
            "{response}"
        );

        let mut roots = RootCertStore::empty();
        roots.add(certified.cert.der().clone())?;
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let connector = TlsConnector::from(Arc::new(config));
        let connect = async |name: &'static str| {
            let stream = TcpStream::connect(https).await?;
            connector
                .connect(
                    ServerName::try_from(name).map_err(std::io::Error::other)?,
                    stream,
                )
                .await
        };
        for name in ["missing.example.com", "plain.example.com"] {
            assert!(connect(name).await.is_err(), "{name}");
        }
        let stream = TokioIo::new(connect(DOMAIN).await?);
        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), stream).await?;
        tokio::spawn(connection);
        for (host, status) in [(DOMAIN, 200), ("plain.example.com", 404)] {
            let request = hyper::Request::get(format!("https://{host}/path"))
                .header("cookie", "a=1")
                .header("cookie", "b=2")
                .body(Empty::<Bytes>::new())?;
            let response = sender.send_request(request).await?;
            assert_eq!(response.status().as_u16(), status);
            let body = response.into_body().collect().await?.to_bytes();
            let body = String::from_utf8_lossy(&body);
            if status == 200 {
                for expected in [
                    "get /path http/1.1",
                    "host: www.example.com\r",
                    "x-forwarded-proto: https",
                    "cookie: a=1; b=2\r",
                ] {
                    assert!(body.contains(expected), "{expected}\n{body}");
                }
            }
        }
        Ok(())
    })
}

#[allow(deprecated, reason = "the workspace's only TLS provider")]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}
