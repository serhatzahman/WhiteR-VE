//! Descriptions against a real API with a simulated hypervisor.

use std::sync::Mutex;
use std::time::Duration;

use crate::common::{Server, TestError, TestResult, approve_everything, run};
use whiter_client::{Consent, WhiteRClient};
use whiter_core::WorkloadStatus;
use whiter_iac::{Context, Document, IacError, Plan, StepAction, apply};

const DESCRIPTION: &str = r#"
project: web
workloads:
  - vmid: 210
    name: shop
    kind: lxc_ct
    vcpus: 2
    memory_mib: 1024
    labels: { tags: [home] }
    container:
      template: debian-12.tar.zst
      disk: { size_gib: 8, pool: local }
      nics: [{ bridge: vmbr0 }]
  - vmid: 211
    name: database
    kind: kvm_vm
    vcpus: 2
    memory_mib: 2048
    state: stopped
    vm:
      devices:
        - { type: disk, size_gib: 20, pool: local }
        - { type: disk, size_gib: 50, pool: local }
        - { type: nic, network: { mode: bridge, bridge: vmbr0 } }
    firewall:
      inbound: drop
      outbound: accept
      rules:
        - { direction: in, action: accept, protocol: tcp, ports: ["5432"] }
settings:
  quotas:
    shared: { display_name: Shared, max_vcpus: 2, max_memory_mib: 2048, max_storage_gib: 10, allowed_vlans: [] }
"#;

const CONSENT: Consent = Consent {
    wait: Duration::from_secs(20),
    always: false,
};

async fn plan(client: &WhiteRClient, text: &str) -> Result<Plan, IacError> {
    Plan::new(client, &Document::parse(text)?).await
}

/// Actions with what they are about.
fn outline(plan: &Plan) -> Vec<(StepAction, &str)> {
    let steps = plan.steps.iter();
    steps
        .map(|step| (step.action, step.what.as_str()))
        .collect()
}

async fn make(client: &WhiteRClient, text: &str, allow: bool) -> Result<Vec<String>, IacError> {
    let messages = Mutex::new(Vec::new());
    let notify = |message: &str| {
        if let Ok(mut messages) = messages.lock() {
            messages.push(message.to_owned());
        }
    };
    let context = Context {
        client,
        consent: CONSENT,
        notify: &notify,
    };
    apply(context, &plan(client, text).await?, allow, |_, _| {}).await?;
    Ok(messages.into_inner().unwrap_or_default())
}

#[test]
fn a_description_is_met_and_then_left_alone() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let client = &server.client;
        let first = plan(client, DESCRIPTION).await?;
        assert_eq!(
            outline(&first),
            [
                (StepAction::Create, "quotas/shared"),
                (StepAction::Create, "workload 210 (shop)"),
                (StepAction::Create, "workload 211 (database)"),
            ]
        );
        make(client, DESCRIPTION, false).await?;
        let shop = client.workload(210).await?;
        assert_eq!(shop.status, WorkloadStatus::Running);
        let database = client.workload(211).await?;
        assert_eq!(database.status, WorkloadStatus::Stopped);
        let again = plan(client, DESCRIPTION).await?;
        assert_eq!((again.steps.len(), again.unchanged), (0, 3));

        // Everything here can be changed without creating anything again.
        let changed = DESCRIPTION
            .replace("memory_mib: 1024", "memory_mib: 1536")
            .replace("tags: [home]", "tags: [work, home], notes: Sells things")
            .replace(
                "{ mode: bridge, bridge: vmbr0 }",
                "{ mode: bridge, bridge: vmbr0, vlan: 100 }",
            )
            .replace("ports: [\"5432\"]", "ports: []")
            .replace("size_gib: 8", "size_gib: 12")
            .replace("size_gib: 50", "size_gib: 60")
            .replace("max_vcpus: 2", "max_vcpus: 3");
        let next = plan(client, &changed).await?;
        assert_eq!(
            outline(&next),
            [
                (StepAction::Update, "quotas/shared"),
                (StepAction::Update, "workload 210 (shop)"),
                (StepAction::Update, "workload 211 (database)"),
            ]
        );
        make(client, &changed, false).await?;
        assert!(plan(client, &changed).await?.steps.is_empty());
        let same = client.workload(210).await?;
        assert_eq!((same.id, same.memory.to_mib()), (shop.id, 1536));
        assert_eq!(same.root_disk().map(|disk| disk.size_gib), Some(12));
        assert_eq!(
            (same.labels.tags.len(), &*same.labels.notes),
            (2, "Sells things")
        );
        assert_eq!(same.status, WorkloadStatus::Running);
        assert_eq!(client.workload(211).await?.id, database.id);
        Ok(())
    })
}

#[test]
fn data_is_only_lost_on_request_and_with_an_approval() -> TestResult {
    run(async {
        let server = Server::start(true).await?;
        let client = &server.client;
        make(client, DESCRIPTION, false).await?;
        let (shop, database) = (client.workload(210).await?, client.workload(211).await?);

        // Another template needs another container, and the first disk is not wanted any more.
        let changed = DESCRIPTION
            .replace("debian-12", "debian-13")
            .replace("        - { type: disk, size_gib: 20, pool: local }\n", "");
        let refused = make(client, &changed, false).await;
        assert!(matches!(&refused, Err(IacError::NotAllowed(text)) if text.contains("template")));
        assert_eq!(client.workload(210).await?.id, shop.id);

        let approving = tokio::spawn(approve_everything(server.colleague().await?, 2));
        let messages = make(client, &changed, true).await?;
        let mut approved = approving.await??;
        approved.sort();
        assert_eq!(approved, ["workload.delete", "workload.detach"]);
        let waited = messages.iter().filter(|text| text.contains("approves"));
        assert_eq!(waited.count(), 2, "{messages:?}");
        assert_ne!(client.workload(210).await?.id, shop.id);
        let left = client.workload(211).await?;
        assert_eq!(left.id, database.id);
        let disks = left.vm.iter().flat_map(|vm| &vm.disks);
        let disks: Vec<_> = disks
            .map(|disk| (disk.id.as_str(), disk.size_gib))
            .collect();
        assert_eq!(disks, [("disk1", 50)]);
        assert!(plan(client, &changed).await?.steps.is_empty());
        Ok(())
    })
}

#[test]
fn only_what_is_called_absent_is_deleted() -> TestResult {
    run(async {
        let server = Server::start(false).await?;
        let client = &server.client;
        make(client, DESCRIPTION, false).await?;
        assert!(plan(client, "project: web").await?.steps.is_empty());

        // Somebody else may have got the number.
        let other = "workloads: [{ vmid: 210, name: blog, state: absent }]";
        assert!(matches!(
            plan(client, other).await,
            Err(IacError::Description(_))
        ));
        let shop = "workloads: [{ vmid: 210, name: shop, state: absent }]";
        make(client, shop, false).await?;
        assert!(
            client
                .workload(210)
                .await
                .is_err_and(|err| err.is_not_found())
        );
        assert!(plan(client, shop).await?.steps.is_empty());

        let quota = "settings: { quotas: { shared: absent } }";
        assert!(matches!(
            plan(client, quota).await,
            Err(IacError::Description(_))
        ));
        Ok(())
    })
}

#[test]
fn mistakes_are_found_before_anything_happens() -> Result<(), TestError> {
    let workload = |rest: &str| {
        format!("workloads: [{{ vmid: 9, project: a, name: b, vcpus: 1, memory_mib: 64, {rest} }}]")
    };
    for (text, reason) in [
        (workload("kind: lxc_ct"), "needs 'container'"),
        (workload("kind: kvm_vm, disks: 3"), "disks"),
        (workload("kind: kvm_vm, state: paused"), "paused"),
        (
            workload("kind: lxc_ct, container: { template: a, disk: { size_gib: x, pool: b } }"),
            "container.disk.size_gib",
        ),
        (
            "workloads: [{ vmid: 1, state: absent }, { vmid: 1, state: absent }]".into(),
            "twice",
        ),
        ("settings: { bridges: {} }".into(), "bridges"),
        (
            "settings: { backup_plans: { a: { when: now } } }".into(),
            "when",
        ),
        ("services: []".into(), "services"),
    ] {
        let found = Document::parse(&text);
        let is_told = matches!(&found, Err(err) if err.to_string().contains(reason));
        assert!(is_told, "{text}: {found:?}");
    }
    assert!(Document::parse(DESCRIPTION).is_ok());
    Ok(())
}
