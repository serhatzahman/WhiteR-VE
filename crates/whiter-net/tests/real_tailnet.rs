//! Lets this host join a tailnet and leave it again. Needs root, a running `tailscaled` without
//! an account, a control server with HTTPS such as Headscale, and another member of its tailnet:
//!
//! ```text
//! export WHITER_TEST_LOGIN_SERVER=https://headscale.lan WHITER_TEST_AUTH_KEY_FILE=/root/key
//! # Fetches a URL as the other member.
//! export WHITER_TEST_PEER_FETCH="ssh peer curl -sf -m 10"
//! cargo test -p whiter-net --test real_tailnet -- --ignored
//! ```

#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use whiter_core::{NetworkBackend, TailnetServe, TailnetService, TailnetSettings};
use whiter_net::{AllowedBridges, LinuxNetworkBackend};

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

fn setting(name: &str) -> Result<String, TestError> {
    std::env::var(name).map_err(|_| format!("{name} is not set").into())
}

/// Answers every request with its first line and the user the client reports.
fn serve() -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let head: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
            let answer = head.first().cloned().unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    Ok(address)
}

fn fetch(url: &str) -> Result<Option<String>, TestError> {
    let command = setting("WHITER_TEST_PEER_FETCH")?;
    let mut words = command.split_whitespace();
    let program = words.next().ok_or("no command")?;
    let output = Command::new(program).args(words).arg(url).output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok(output.status.success().then_some(text))
}

/// The other member hears about changes a moment later.
fn wait_for_answer(url: &str, expected: &str) -> TestResult {
    let started = Instant::now();
    loop {
        match fetch(url)? {
            Some(answer) if answer.contains(expected) => return Ok(()),
            other if started.elapsed() > Duration::from_secs(30) => {
                return Err(format!("{url} answers {other:?}").into());
            }
            _ => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

#[test]
#[ignore = "needs a tailnet"]
fn the_host_joins_serves_and_leaves() -> TestResult {
    tokio::runtime::Runtime::new()?.block_on(async {
        let backend = LinuxNetworkBackend::new(Arc::new(AllowedBridges::default()), vec![]).await?;
        let key = std::fs::read_to_string(setting("WHITER_TEST_AUTH_KEY_FILE")?)?;
        let key = key.trim();
        let mut settings = TailnetSettings {
            login_server: Some(setting("WHITER_TEST_LOGIN_SERVER")?),
            hostname: Some("node1".to_owned()),
            advertise_routes: vec!["10.77.0.0/24".parse()?],
            ..TailnetSettings::default()
        };
        assert_eq!(backend.tailnet_status().await?.state, "NeedsLogin");
        assert!(backend.join_tailnet(&settings, None).await.is_err());
        let wrong = format!("{}0000", &key[..key.len() - 4]);
        let refused = backend.join_tailnet(&settings, Some(&wrong)).await;
        let refused = refused.err().ok_or("a wrong key was accepted")?.to_string();
        assert!(!refused.contains(&wrong), "{refused}");

        backend.join_tailnet(&settings, Some(key)).await?;
        let status = backend.tailnet_status().await?;
        assert_eq!(status.state, "Running", "{status:?}");
        assert!(
            status.peers_online > 0 && !status.addresses.is_empty(),
            "{status:?}"
        );
        let name = status.dns_name.ok_or("no name")?;
        assert!(name.starts_with("node1."), "{name}");

        // Something of the operator, which has to stay.
        let own = serve()?;
        let output = Command::new("tailscale")
            .args([
                "serve",
                "--bg",
                "--yes",
                "--http=90",
                &format!("http://{own}/own"),
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let route = |port: u16, id: &str| TailnetServe {
            service: TailnetService { port, https: false },
            target: format!("http://{own}/_whiter/{id}"),
        };
        backend
            .serve_in_tailnet(&[route(80, "a"), route(81, "b")])
            .await?;
        wait_for_answer(&format!("http://{name}/x?y"), "/_whiter/a/x?y ")?;
        wait_for_answer(&format!("http://{name}:81/"), "/_whiter/b")?;
        // The same port leads somewhere else, and the other one is given up.
        backend.serve_in_tailnet(&[route(80, "c")]).await?;
        wait_for_answer(&format!("http://{name}/"), "/_whiter/c")?;
        assert_eq!(fetch(&format!("http://{name}:81/"))?, None);
        let routes = [route(90, "d"), route(82, "e")];
        assert!(backend.serve_in_tailnet(&routes).await.is_err());
        wait_for_answer(&format!("http://{name}:82/"), "/_whiter/e")?;
        backend.serve_in_tailnet(&[]).await?;
        assert_eq!(fetch(&format!("http://{name}:82/"))?, None);
        wait_for_answer(&format!("http://{name}:90/"), "/own")?;

        // Members do not need a key to change their settings.
        settings.hostname = Some("node2".to_owned());
        backend.join_tailnet(&settings, None).await?;
        backend.leave_tailnet().await?;
        assert_eq!(backend.tailnet_status().await?.state, "NeedsLogin");
        Ok(())
    })
}
