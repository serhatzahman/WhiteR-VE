//! Events and consoles over a real connection.

#[path = "../../whiter-iac/tests/iac/common.rs"]
mod common;

use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use whiter_client::{ApiRequest, ClientError, Consent, Guarded, LiveEvent, Method, WhiteRClient};
use whiter_core::{NoticeKind, Workload};

use common::{Server, TestResult, approve_everything, profile, run};

const NO_CONSENT: Consent = Consent {
    wait: Duration::ZERO,
    always: false,
};

async fn create_vm(server: &Server, vmid: u32) -> Result<Workload, common::TestError> {
    let memory = Value::from_iter([("value", Value::from(1)), ("unit", Value::from("GB"))]);
    let vm = Value::from_iter([
        ("vmid", Value::from(vmid)),
        ("project_id", Value::from("web")),
        ("name", Value::from("console")),
        ("kind", Value::from("kvm_vm")),
        ("vcpus", Value::from(1)),
        ("memory", memory),
    ]);
    let request = ApiRequest::new(Method::POST, &["workloads"]).body(vm);
    let created = server.client.call(&request).await?;
    server.client.finish(created, |_| {}).await?;
    let start = ["workloads", &vmid.to_string(), "start"];
    let started = server
        .client
        .call(&ApiRequest::new(Method::POST, &start))
        .await?;
    server.client.finish(started, |_| {}).await?;
    Ok(server.client.workload(vmid).await?)
}

#[test]
fn events_begin_with_a_snapshot_and_follow_what_happens() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let watcher = WhiteRClient::new(&profile(&server.endpoint))?;
        let watcher = watcher.with_bearer_token(server.token.as_str());
        let mut events = watcher.watch(false).await?;
        assert!(matches!(
            events.next().await?,
            Some(LiveEvent::ClusterSnapshot { .. })
        ));
        create_vm(&server, 100).await?;
        let seen = async {
            loop {
                match events.next().await? {
                    Some(LiveEvent::WorkloadCreated { workload }) => return Ok(workload.vmid),
                    Some(_) => {}
                    None => return Err(ClientError::Connection("ended early".to_owned())),
                }
            }
        };
        let vmid = tokio::time::timeout(Duration::from_secs(20), seen).await??;
        assert_eq!(vmid, 100);

        let stranger = WhiteRClient::new(&profile(&server.endpoint))?;
        let refused = stranger.watch(false).await.err();
        assert!(
            matches!(refused, Some(ClientError::Rejected { status: 401, .. })),
            "{refused:?}"
        );
        Ok(())
    })
}

#[test]
fn consoles_need_an_approval_and_carry_bytes_both_ways() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let vm = create_vm(&server, 100).await?;
        let refused = server
            .client
            .call_guarded(&Guarded::display(&vm), NO_CONSENT, |_| {})
            .await;
        assert!(matches!(
            refused,
            Err(ClientError::Rejected { status: 428, .. })
        ));

        let colleague = server.colleague().await?;
        let approver = tokio::spawn(approve_everything(colleague.clone(), 2));
        let consent = Consent {
            wait: Duration::from_secs(30),
            always: false,
        };
        let permission = server
            .client
            .call_guarded(&Guarded::display(&vm), consent, |_| {})
            .await?;
        // The colleague hears about the request, whoever has asked does not have to.
        let news = colleague.notices(0, Duration::from_secs(20)).await?;
        let kinds: Vec<_> = news.notices.iter().map(|notice| &notice.what).collect();
        assert!(
            matches!(kinds[..], [NoticeKind::ApprovalWaiting { action, .. }] if action == "workload.exec"),
            "{news:?}"
        );
        let own = server.client.notices(0, Duration::ZERO).await?;
        assert!(own.last == news.last && own.notices.is_empty(), "{own:?}");
        // Whoever has the ticket may use it, once.
        let display = server.client.open_display(&permission).await?;
        assert!(server.client.open_display(&permission).await.is_err());
        let mut stream = display.into_stream();
        // More than one message can hold.
        let sent: Vec<u8> = (0..100_000u32).map(|n| n.to_le_bytes()[0]).collect();
        stream.write_all(&sent).await?;
        let mut received = vec![0; sent.len()];
        tokio::time::timeout(Duration::from_secs(20), stream.read_exact(&mut received)).await??;
        assert_eq!(received, sent);

        let serial = Guarded::terminal(&vm, None, 80, 24);
        let permission = server.client.call_guarded(&serial, consent, |_| {}).await?;
        let mut serial = server.client.open_terminal(&permission).await?;
        serial.input.resize(100, 30).await?;
        serial.input.send(b"uname\r").await?;
        let mut shown = Vec::new();
        while !String::from_utf8_lossy(&shown).contains("uname") {
            let next = tokio::time::timeout(Duration::from_secs(20), serial.output.next());
            shown.extend(next.await??.ok_or("the console has ended")?);
        }
        assert_eq!(approver.await??, ["workload.exec", "workload.exec"]);
        Ok(())
    })
}
