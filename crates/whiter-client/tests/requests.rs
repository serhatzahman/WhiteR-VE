//! What the client sends, and what it makes of refusals.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use whiter_client::{ClientError, ClusterProfile, WhiteRClient};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Answers one request and returns what was asked.
async fn answer(
    listener: &TcpListener,
    status: &str,
    body: &str,
) -> Result<String, std::io::Error> {
    let (mut stream, _) = listener.accept().await?;
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while !request.ends_with(b"}") {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(buffer.get(..read).unwrap_or_default());
    }
    let answer = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(answer.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(String::from_utf8_lossy(&request).into_owned())
}

#[test]
fn maintenance_is_requested_and_refusals_are_explained() -> TestResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let client = WhiteRClient::new(&ClusterProfile {
            name: "test".to_owned(),
            endpoints: vec![format!("http://{}/", listener.local_addr()?)],
            tls_sha256_pin: None,
        })?
        .with_bearer_token("secret");

        let served = tokio::spawn(async move {
            let first = answer(&listener, "200 OK", "{}").await;
            let refusal = r#"{"code":"not_found","error":"there is no host b"}"#;
            let second = answer(&listener, "404 Not Found", refusal).await;
            (first, second)
        });
        client.set_maintenance("a", true).await?;
        let refused = client.set_maintenance("b/../x", false).await;
        assert!(matches!(
            refused,
            Err(ClientError::Rejected { status: 404, message }) if message == "there is no host b"
        ));
        let (first, second) = served.await?;
        let (first, second) = (first?, second?);
        assert!(first.starts_with("PUT /api/v1/cluster/nodes/a/maintenance HTTP/1.1\r\n"));
        assert!(first.contains("authorization: Bearer secret\r\n"));
        assert!(first.ends_with(r#"{"enabled":true}"#));
        assert!(second.starts_with("PUT /api/v1/cluster/nodes/b%2F..%2Fx/maintenance "));
        Ok(())
    })
}

#[test]
fn addresses_where_nobody_answers_are_skipped() -> TestResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (portal, server) = (
            TcpListener::bind("127.0.0.1:0").await?,
            TcpListener::bind("127.0.0.1:0").await?,
        );
        let address = |listener: &TcpListener| {
            let address = listener.local_addr();
            address.map(|address| format!("http://{address}"))
        };
        let profile = ClusterProfile {
            name: "test".to_owned(),
            endpoints: vec![address(&portal)?, address(&server)?],
            tls_sha256_pin: None,
        };
        // It accepts everything, and hangs up.
        let closing = tokio::spawn(async move { while portal.accept().await.is_ok() {} });
        let answering = tokio::spawn(async move {
            drop(server.accept().await?);
            let (mut stream, _) = server.accept().await?;
            let mut request = [0; 1024];
            let read = stream.read(&mut request).await?;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
                .await?;
            Ok::<_, std::io::Error>(read)
        });
        let client = WhiteRClient::connect(&profile).await?;
        assert_eq!(client.endpoint(), profile.endpoints[1]);
        assert!(answering.await?? > 0);

        // Now nobody is left, and the first request says what is wrong.
        let client = WhiteRClient::connect(&profile).await?;
        assert_eq!(client.endpoint(), profile.endpoints[0]);
        assert!(client.list_nodes().await.is_err());
        closing.abort();
        Ok(())
    })
}
