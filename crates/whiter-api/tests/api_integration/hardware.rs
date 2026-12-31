//! VM hardware, provisioning with vault secrets, disk moves, and guest agent endpoints.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use serde_json::Value;
use uuid::Uuid;
use whiter_api::AppState;
use whiter_core::{
    CoreError, CoreResult, DiskMoveProgress, DiskMoveStart, GuestInterface, GuestProvisioning,
    HostPciDevice, HypervisorBackend, HypervisorCapabilities, Records, RescueBootSpec, Share,
    StopMode, StubHypervisorBackend, VmDevice, Workload, WorkloadStatus,
};

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, json_obj, run_async, test_config, text,
    vm_spec,
};

const PROJECT: &str = "prod-core";
const PASSWORD: &str = "correct horse battery";
const AUTH_KEY: &str = "tskey-auth-0123456789";

/// Stub backend that records calls and can be told how to answer.
#[derive(Default)]
struct RecordingHypervisor {
    inner: StubHypervisorBackend,
    calls: Mutex<Vec<String>>,
    /// Error messages by method name.
    failures: Mutex<HashMap<&'static str, String>>,
    /// Status reported instead of the simulated one.
    observed: Mutex<Option<WorkloadStatus>>,
    move_ready: Mutex<bool>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RecordingHypervisor {
    fn record(&self, method: &'static str, detail: impl AsRef<str>) -> CoreResult<()> {
        locked(&self.calls).push(format!("{method} {}", detail.as_ref()));
        match locked(&self.failures).get(method) {
            Some(message) => Err(CoreError::Conflict(message.clone())),
            None => Ok(()),
        }
    }

    fn fail(&self, method: &'static str) {
        locked(&self.failures).insert(method, format!("{method} refused"));
    }

    fn called(&self, call: &str) -> bool {
        locked(&self.calls).iter().any(|seen| seen == call)
    }
}

#[async_trait]
impl HypervisorBackend for RecordingHypervisor {
    fn backend_name(&self) -> &'static str {
        "recording"
    }

    fn capabilities(&self) -> HypervisorCapabilities {
        self.inner.capabilities()
    }

    async fn define_workload(&self, spec: &Workload) -> CoreResult<()> {
        self.inner.define_workload(spec).await
    }

    async fn start_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.start_workload(vmid, id).await
    }

    async fn stop_workload(
        &self,
        vmid: u32,
        id: Uuid,
        mode: StopMode,
        timeout_secs: u64,
    ) -> CoreResult<()> {
        self.inner.stop_workload(vmid, id, mode, timeout_secs).await
    }

    async fn delete_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.record("delete", vmid.to_string())?;
        self.inner.delete_workload(vmid, id).await
    }

    async fn isolate_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.isolate_workload(vmid, id).await
    }

    async fn unisolate_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.unisolate_workload(vmid, id).await
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        let observed = *locked(&self.observed);
        match observed {
            Some(status) => Ok(Some(status)),
            None => self.inner.runtime_state(vmid).await,
        }
    }

    async fn list_running(&self) -> CoreResult<Vec<u32>> {
        self.inner.list_running().await
    }

    async fn provision_workload(
        &self,
        _vmid: u32,
        _id: Uuid,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        for key in provisioning
            .iter()
            .flat_map(|guest| &guest.ssh_authorized_keys)
        {
            self.record("key", key.clone())?;
        }
        let detail = provisioning.map(|guest| {
            format!(
                "{} {} {}",
                guest.admin_user,
                guest.admin_password.as_ref().map_or("-", |p| p.as_str()),
                guest
                    .tailscale
                    .as_ref()
                    .map_or("-", |join| join.auth_key.as_str())
            )
        });
        self.record("provision", detail.unwrap_or_default())
    }

    async fn discard_provisioning(&self, vmid: u32, _id: Uuid) -> CoreResult<()> {
        self.record("discard", vmid.to_string())
    }

    async fn attach_device(&self, _vmid: u32, _id: Uuid, device: &VmDevice) -> CoreResult<()> {
        self.record("attach", device.id())
    }

    async fn detach_device(&self, _vmid: u32, _id: Uuid, device_id: &str) -> CoreResult<()> {
        self.record("detach", device_id)
    }

    async fn resize_memory(&self, _vmid: u32, _id: Uuid, target_mib: u64) -> CoreResult<()> {
        self.record("resize", target_mib.to_string())
    }

    async fn start_rescue(&self, id: Uuid, spec: &RescueBootSpec) -> CoreResult<()> {
        self.record("rescue", &spec.rescue_iso_id)?;
        self.inner.start_workload(spec.vmid, id).await
    }

    async fn begin_disk_move(
        &self,
        _vmid: u32,
        _id: Uuid,
        disk_id: &str,
        target_pool: &str,
    ) -> CoreResult<DiskMoveStart> {
        self.record("move", format!("{disk_id} {target_pool}"))?;
        Ok(DiskMoveStart::Mirroring)
    }

    async fn disk_move_progress(
        &self,
        _vmid: u32,
        _id: Uuid,
        _disk_id: &str,
    ) -> CoreResult<DiskMoveProgress> {
        Ok(DiskMoveProgress {
            done_bytes: 5,
            total_bytes: 10,
            ready: *locked(&self.move_ready),
        })
    }

    async fn finish_disk_move(&self, _vmid: u32, _id: Uuid, disk_id: &str) -> CoreResult<()> {
        self.record("finish", disk_id)
    }

    async fn cancel_disk_move(&self, _vmid: u32, _id: Uuid, disk_id: &str) -> CoreResult<()> {
        self.record("cancel", disk_id)
    }

    async fn freeze_guest(&self, _vmid: u32, _id: Uuid, max_secs: u64) -> CoreResult<u32> {
        self.record("freeze", max_secs.to_string()).map(|()| 2)
    }

    async fn thaw_guest(&self, vmid: u32, _id: Uuid) -> CoreResult<u32> {
        self.record("thaw", vmid.to_string()).map(|()| 2)
    }

    async fn guest_interfaces(&self, _vmid: u32, _id: Uuid) -> CoreResult<Vec<GuestInterface>> {
        Ok(vec![GuestInterface {
            name: "eth0".to_owned(),
            mac: None,
            addresses: vec!["10.0.0.5".to_owned()],
        }])
    }

    async fn host_pci_devices(&self) -> CoreResult<Vec<HostPciDevice>> {
        Ok(vec![HostPciDevice {
            address: "0000:01:00.0".to_owned(),
            vendor_id: "10de".to_owned(),
            device_id: "2204".to_owned(),
            class: "030000".to_owned(),
            driver: None,
            iommu_group: Some(1),
            is_virtual_function: false,
            sriov_total_vfs: 8,
            sriov_active_vfs: 4,
            vgpu_kinds: Vec::new(),
        }])
    }

    async fn set_sriov_vfs(&self, address: &str, count: u16) -> CoreResult<()> {
        self.record("sriov", format!("{address} {count}"))
    }
}

struct Fixture {
    app: TestApp,
    hypervisor: Arc<RecordingHypervisor>,
    operator: String,
}

impl Fixture {
    async fn new(require_jit: bool) -> Result<Self, TestError> {
        let hypervisor = Arc::new(RecordingHypervisor::default());
        let mut state = AppState::bootstrap_in_memory(&test_config(require_jit), &ADMIN)?;
        state.hypervisor = hypervisor.clone();
        let app = TestApp::with_state(state).await?;
        let operator = app.user("op", "operator", PROJECT).await?;
        Ok(Self {
            app,
            hypervisor,
            operator,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), TestError> {
        let uri = format!("/api/v1{path}");
        self.app.send(method, &uri, &self.operator, body).await
    }

    async fn create(&self, spec: Value) -> Result<(StatusCode, Value), TestError> {
        self.send(Method::POST, "/workloads", Some(spec)).await
    }

    /// Creates VM 300 with one disk, one network card, and dynamic memory.
    async fn create_vm(&self) -> TestResult {
        let (status, body) = self.create(full_spec()).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        Ok(())
    }

    async fn secret(&self, project: &str, kind: &str, value: &str) -> Result<String, TestError> {
        let entry = json_obj([
            ("project_id", Value::from(project)),
            ("name", Value::from(kind)),
            ("kind", Value::from(kind)),
            ("secret_value", Value::from(value)),
        ]);
        let (status, body) = self
            .app
            .send(Method::POST, "/api/v1/vault", &self.app.admin, Some(entry))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        Ok(text(&body, "id"))
    }

    /// Waits until the last move of `disk0` is no longer active and returns its state.
    async fn move_result(&self) -> Result<String, TestError> {
        for _ in 0..100 {
            let (_, body) = self
                .send(Method::GET, "/workloads/300/disks/disk0/move", None)
                .await?;
            let state = text(&body, "state");
            if !["starting", "mirroring"].contains(&state.as_str()) {
                return Ok(state);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the move never ended".into())
    }
}

fn disk(size_gib: u64) -> Value {
    json_obj([
        ("type", Value::from("disk")),
        ("size_gib", Value::from(size_gib)),
        ("pool", Value::from("fast")),
    ])
}

fn nic(vlan: u64) -> Value {
    json_obj([
        ("type", Value::from("nic")),
        (
            "network",
            json_obj([
                ("mode", Value::from("bridge")),
                ("bridge", Value::from("vmbr0")),
                ("vlan", Value::from(vlan)),
            ]),
        ),
    ])
}

fn pci() -> Value {
    json_obj([
        ("type", Value::from("pci")),
        ("address", Value::from("0000:01:00.0")),
    ])
}

fn with(mut spec: Value, key: &str, value: Value) -> Value {
    if let Some(fields) = spec.as_object_mut() {
        fields.insert(key.to_owned(), value);
    }
    spec
}

fn vm_with(devices: Vec<Value>) -> Value {
    let vm = json_obj([("devices", Value::from(devices))]);
    with(vm_spec(300, PROJECT, "app-01"), "vm", vm)
}

fn full_spec() -> Value {
    let memory = json_obj([
        ("max_mib", Value::from(2048u64)),
        ("target_mib", Value::from(512u64)),
    ]);
    let vm = json_obj([
        ("devices", Value::from(vec![disk(10), nic(10)])),
        ("dynamic_memory", memory),
    ]);
    with(vm_spec(300, PROJECT, "app-01"), "vm", vm)
}

#[test]
fn secrets_reach_the_guest_but_neither_store_nor_response() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        let password = fixture.secret(PROJECT, "guest_password", PASSWORD).await?;
        let auth_key = fixture
            .secret(PROJECT, "tailscale_auth_key", AUTH_KEY)
            .await?;
        fixture.app.add_project("other").await?;
        let foreign = fixture.secret("other", "guest_password", PASSWORD).await?;
        let provisioning = |password_id: &str| {
            json_obj([
                ("admin_user", Value::from("ops")),
                ("password_secret_id", Value::from(password_id)),
                (
                    "tailscale",
                    json_obj([("auth_key_secret_id", Value::from(auth_key.as_str()))]),
                ),
            ])
        };

        // Secrets of other projects, of the wrong kind, and missing ones are all refused alike.
        let missing = Uuid::new_v4().to_string();
        for id in [&foreign, &auth_key, &missing] {
            let spec = with(full_spec(), "provisioning", provisioning(id));
            let (status, body) = fixture.create(spec).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(text(&body, "error").contains("not found in project prod-core"));
        }
        assert!(fixture.app.state.store.get_workload(300)?.is_none());

        let spec = with(full_spec(), "provisioning", provisioning(&password));
        let (status, body) = fixture.create(spec).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(
            fixture
                .hypervisor
                .called(&format!("provision ops {PASSWORD} {AUTH_KEY}"))
        );
        let stored = serde_json::to_string(&fixture.app.workload(300)?)?;
        for secret in [PASSWORD, AUTH_KEY] {
            assert!(!body.to_string().contains(secret));
            assert!(!stored.contains(secret));
        }
        assert_eq!(
            body.pointer("/vm/disks/0/id").and_then(Value::as_str),
            Some("disk0")
        );
        let mac = body.pointer("/vm/nics/0/mac").and_then(Value::as_str);
        assert!(mac.is_some_and(|mac| mac.starts_with("02:")));

        let (status, _) = fixture
            .send(Method::DELETE, "/workloads/300/provisioning", None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert!(fixture.hypervisor.called("discard 300"));
        Ok(())
    })
}

#[test]
fn public_keys_can_come_from_the_vault() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        let public = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ7 ops@laptop";
        let keys = fixture
            .secret(PROJECT, "ssh_key", &format!("{public}\n\n"))
            .await?;
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----";
        let private = fixture.secret(PROJECT, "ssh_key", pem).await?;
        let provisioning = |id: &str| {
            json_obj([
                ("admin_user", Value::from("ops")),
                ("ssh_key_secret_ids", Value::from(vec![id])),
            ])
        };
        let spec = with(full_spec(), "provisioning", provisioning(&private));
        let (status, body) = fixture.create(spec).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(text(&body, "error").contains("private key"));

        let spec = with(full_spec(), "provisioning", provisioning(&keys));
        let (status, body) = fixture.create(spec).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(fixture.hypervisor.called(&format!("key {public}")));
        Ok(())
    })
}

#[test]
fn failed_provisioning_leaves_nothing_behind() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        fixture.hypervisor.fail("provision");
        let (status, _) = fixture.create(full_spec()).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(fixture.hypervisor.called("delete 300"));
        assert!(fixture.app.state.store.get_workload(300)?.is_none());
        Ok(())
    })
}

#[test]
fn hardware_is_limited_by_quota_role_and_validation() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        for (devices, expected) in [
            (vec![disk(4000)], StatusCode::UNPROCESSABLE_ENTITY),
            (vec![nic(99)], StatusCode::UNPROCESSABLE_ENTITY),
            (vec![pci()], StatusCode::FORBIDDEN),
            (vec![disk(0)], StatusCode::BAD_REQUEST),
            (
                vec![with(disk(1), "pool", Value::from("../etc"))],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![with(disk(1), "id", Value::from("disk7"))],
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let label = format!("{devices:?}");
            let (status, body) = fixture.create(vm_with(devices)).await?;
            assert_eq!(status, expected, "{label}: {body}");
        }
        fixture.create_vm().await?;

        let attach = "/workloads/300/devices";
        for (device, expected) in [
            (disk(4000), StatusCode::UNPROCESSABLE_ENTITY),
            (nic(99), StatusCode::UNPROCESSABLE_ENTITY),
            (pci(), StatusCode::FORBIDDEN),
        ] {
            let (status, body) = fixture.send(Method::POST, attach, Some(device)).await?;
            assert_eq!(status, expected, "{body}");
        }
        assert!(!fixture.hypervisor.called("attach disk1"));

        let (status, body) = fixture
            .app
            .send(
                Method::POST,
                &format!("/api/v1{attach}"),
                &fixture.app.admin,
                Some(pci()),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(fixture.hypervisor.called("attach pci0"));
        assert!(has_event(
            &fixture.app.audit_trail().await?,
            "workload.attach",
            "denied"
        ));

        // Workloads of other projects look nonexistent.
        fixture.app.add_project("other").await?;
        let stranger = fixture.app.user("eve", "operator", "other").await?;
        for (method, path, body) in [
            (Method::POST, "devices", Some(disk(1))),
            (Method::DELETE, "devices/disk0", None),
            (Method::GET, "disks/disk0/move", None),
            (Method::GET, "guest/interfaces", None),
            (Method::POST, "guest/freeze", None),
            (Method::POST, "guest/thaw", None),
            (Method::DELETE, "provisioning", None),
        ] {
            let uri = format!("/api/v1/workloads/300/{path}");
            let (status, body) = fixture.app.send(method, &uri, &stranger, body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        }
        Ok(())
    })
}

#[test]
fn refused_hardware_changes_are_taken_back() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        fixture.create_vm().await?;
        let before = fixture.app.workload(300)?.vm;

        let resize = |mib: u64| Some(json_obj([("target_mib", Value::from(mib))]));
        fixture.hypervisor.fail("attach");
        fixture.hypervisor.fail("resize");
        let (status, _) = fixture
            .send(Method::POST, "/workloads/300/devices", Some(disk(1)))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = fixture
            .send(Method::PUT, "/workloads/300/memory", resize(1024))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(fixture.app.workload(300)?.vm, before);

        locked(&fixture.hypervisor.failures).clear();
        let (status, body) = fixture
            .send(Method::PUT, "/workloads/300/memory", resize(1024))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body.pointer("/vm/dynamic_memory/target_mib"),
            Some(&Value::from(1024u64))
        );
        let (status, _) = fixture
            .send(Method::PUT, "/workloads/300/memory", resize(4096))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Evidence must not change.
        fixture
            .send(Method::POST, "/workloads/300/isolate", None)
            .await?;
        for (method, path, body) in [
            (Method::POST, "devices", Some(disk(1))),
            (Method::DELETE, "devices/disk0", None),
            (Method::PUT, "memory", resize(512)),
        ] {
            let path = format!("/workloads/300/{path}");
            let (status, _) = fixture.send(method, &path, body).await?;
            assert_eq!(status, StatusCode::CONFLICT, "{path}");
        }
        Ok(())
    })
}

#[test]
fn detaching_a_disk_needs_a_ticket_for_exactly_that_disk() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(true).await?;
        fixture.create_vm().await?;
        fixture
            .send(Method::POST, "/workloads/300/devices", Some(disk(1)))
            .await?;
        let id = fixture.app.workload(300)?.id;

        // A network card can be put back, so it needs no ticket.
        let (status, _) = fixture
            .send(Method::DELETE, "/workloads/300/devices/net0", None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = fixture
            .send(Method::DELETE, "/workloads/300/devices/disk1", None)
            .await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);

        let request = |target: String| {
            Some(json_obj([
                ("project_id", Value::from(PROJECT)),
                ("action", Value::from("workload.detach")),
                ("target", Value::from(target)),
            ]))
        };
        for (target, expected) in [
            (format!("workload:{id}"), StatusCode::BAD_REQUEST),
            (format!("workload:{id}/disk9"), StatusCode::NOT_FOUND),
        ] {
            let (status, _) = fixture
                .send(Method::POST, "/jit/requests", request(target))
                .await?;
            assert_eq!(status, expected);
        }
        let (status, ticket) = fixture
            .send(
                Method::POST,
                "/jit/requests",
                request(format!("workload:{id}/disk1")),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{ticket}");
        let ticket = text(&ticket, "id");
        let approve = format!("/api/v1/jit/requests/{ticket}/approve");
        fixture.app.post(&approve, &fixture.app.admin).await?;

        let detach = |disk: &str| format!("/workloads/300/devices/{disk}?jit_approval_id={ticket}");
        let (status, _) = fixture.send(Method::DELETE, &detach("disk0"), None).await?;
        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        let (status, body) = fixture.send(Method::DELETE, &detach("disk1"), None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(fixture.hypervisor.called("detach disk1"));
        assert!(!fixture.hypervisor.called("detach disk0"));
        assert_eq!(fixture.app.workload(300)?.vm_config().disks.len(), 1);
        Ok(())
    })
}

#[test]
fn disk_moves_finish_in_the_background_and_can_be_cancelled() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        fixture.create_vm().await?;
        let path = "/workloads/300/disks/disk0/move";
        let request = || Some(json_obj([("target_pool", Value::from("slow"))]));
        let pool = || -> Result<Option<String>, TestError> {
            let hardware = fixture.app.workload(300)?.vm_config();
            Ok(hardware.disks.first().map(|disk| disk.pool.clone()))
        };
        assert_eq!(
            fixture.send(Method::GET, path, None).await?.0,
            StatusCode::NOT_FOUND
        );

        let (status, body) = fixture.send(Method::POST, path, request()).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(text(&body, "state"), "mirroring");
        let (status, _) = fixture.send(Method::POST, path, request()).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = fixture
            .send(Method::DELETE, "/workloads/300/devices/disk0", None)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, body) = fixture.send(Method::DELETE, path, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&body, "state"), "cancelled");
        assert!(fixture.hypervisor.called("cancel disk0"));
        assert_eq!(pool()?.as_deref(), Some("fast"));

        *locked(&fixture.hypervisor.move_ready) = true;
        fixture.send(Method::POST, path, request()).await?;
        assert_eq!(fixture.move_result().await?, "completed");
        assert_eq!(pool()?.as_deref(), Some("slow"));

        // A failure after the copy is complete also has to clean up.
        locked(&fixture.hypervisor.calls).clear();
        fixture.hypervisor.fail("finish");
        fixture.send(Method::POST, path, request()).await?;
        assert_eq!(fixture.move_result().await?, "failed");
        assert!(fixture.hypervisor.called("cancel disk0"));

        // Errors at the beginning are reported right away.
        fixture.hypervisor.fail("move");
        let (status, body) = fixture.send(Method::POST, path, request()).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(text(&body, "error"), "move refused");

        // The cancelled move, the failed ones, and the successful one are all on record.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let trail = fixture.app.audit_trail().await?;
        let count = |outcome: &str| {
            trail
                .iter()
                .filter(|(action, seen)| action == "workload.move_disk" && seen == outcome)
                .count()
        };
        assert_eq!(count("succeeded"), 1);
        assert_eq!(count("intent"), count("succeeded") + count("failed"));
        Ok(())
    })
}

#[test]
fn deleting_a_workload_ends_its_disk_move() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        fixture.create_vm().await?;
        let request = json_obj([("target_pool", Value::from("slow"))]);
        fixture
            .send(
                Method::POST,
                "/workloads/300/disks/disk0/move",
                Some(request),
            )
            .await?;
        let (status, _) = fixture.send(Method::DELETE, "/workloads/300", None).await?;
        assert_eq!(status, StatusCode::OK);
        *locked(&fixture.hypervisor.move_ready) = true;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!fixture.hypervisor.called("finish disk0"));
        assert!(fixture.app.state.store.get_workload(300)?.is_none());
        Ok(())
    })
}

#[test]
fn guest_agent_and_rescue_endpoints() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        fixture.create_vm().await?;
        let rescue = |iso: &str| Some(json_obj([("iso", Value::from(iso))]));
        let path = "/workloads/300/rescue";
        let (status, _) = fixture
            .send(Method::POST, path, rescue("../secret.iso"))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = fixture
            .send(Method::POST, path, rescue("systemrescue.iso"))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(text(&body, "status"), "running");
        let (status, _) = fixture
            .send(Method::POST, path, rescue("systemrescue.iso"))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);

        let freeze = "/workloads/300/guest/freeze";
        let limit = |secs: u64| Some(json_obj([("max_secs", Value::from(secs))]));
        let (status, _) = fixture.send(Method::POST, freeze, limit(3600)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, body) = fixture.send(Method::POST, freeze, None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.get("file_systems"), Some(&Value::from(2u64)));
        assert!(fixture.hypervisor.called("freeze 60"));
        let (status, _) = fixture
            .send(Method::POST, "/workloads/300/guest/thaw", None)
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = fixture
            .send(Method::GET, "/workloads/300/guest/interfaces", None)
            .await?;
        assert_eq!(
            body.pointer("/0/addresses/0").and_then(Value::as_str),
            Some("10.0.0.5")
        );
        // What the guest says is looked up for the lists too, without asking for each one.
        let (_, seen) = fixture
            .send(Method::GET, "/workloads/addresses", None)
            .await?;
        assert_eq!(seen.pointer("/300"), None, "{seen}");
        fixture.app.state.observe_addresses().await?;
        let (_, seen) = fixture
            .send(Method::GET, "/workloads/addresses", None)
            .await?;
        assert_eq!(
            seen.pointer("/300/0").and_then(Value::as_str),
            Some("10.0.0.5")
        );
        let trail = fixture.app.audit_trail().await?;
        for action in ["workload.rescue", "workload.freeze", "workload.thaw"] {
            assert!(has_event(&trail, action, "succeeded"), "{action}");
        }
        Ok(())
    })
}

#[test]
fn shared_devices_are_attached_by_the_kind_of_slice() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        fixture.create_vm().await?;
        let attach = "/api/v1/workloads/300/devices";
        let admin = &fixture.app.admin;
        for wrong in ["", "../nvidia-63", "nvidia 63", "a/b"] {
            let device = with(pci(), "vgpu", Value::from(wrong));
            let sent = fixture.app.send(Method::POST, attach, admin, Some(device));
            let (status, body) = sent.await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}: {body}");
        }
        let device = with(pci(), "vgpu", Value::from("nvidia-63"));
        let sent = fixture.app.send(Method::POST, attach, admin, Some(device));
        let (status, body) = sent.await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let workload = fixture.app.workload(300)?;
        let kept = serde_json::to_value(&workload)?;
        let kept = kept["vm"]["pci_devices"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let kinds: Vec<_> = kept.iter().map(|device| text(device, "vgpu")).collect();
        assert!(kinds.contains(&"nvidia-63".to_owned()), "{kept:?}");
        Ok(())
    })
}

#[test]
fn host_devices_are_for_administrators() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        let sriov = "/host/pci-devices/0000:01:00.0/sriov";
        let request = || Some(json_obj([("virtual_functions", Value::from(4u64))]));
        for (method, path, body) in [
            (Method::GET, "/host/pci-devices", None),
            (Method::POST, sriov, request()),
        ] {
            let (status, _) = fixture.send(method.clone(), path, body.clone()).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            let uri = format!("/api/v1{path}");
            let admin = &fixture.app.admin;
            let (status, body) = fixture.app.send(method, &uri, admin, body).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert!(fixture.hypervisor.called("sriov 0000:01:00.0 4"));
        let (status, _) = fixture
            .app
            .send(
                Method::POST,
                "/api/v1/host/pci-devices/..%2F..%2Fx/sriov",
                &fixture.app.admin,
                request(),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(has_event(
            &fixture.app.audit_trail().await?,
            "host.sriov",
            "denied"
        ));
        Ok(())
    })
}

fn shared(name: &str) -> Value {
    json_obj([
        ("type", Value::from("folder")),
        ("share", Value::from(name)),
    ])
}

#[test]
fn a_virtual_machine_gets_shared_folders_of_its_project() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        let state = &fixture.app.state;
        fixture.app.add_project("other").await?;
        for (name, project) in [("films", PROJECT), ("music", PROJECT), ("papers", "other")] {
            state.store.put_record(&Share {
                node: state.node.clone(),
                name: name.to_owned(),
                project_id: project.to_owned(),
                path: PathBuf::from(format!("/mnt/{name}")),
                accounts: Vec::new(),
                read_only: false,
            })?;
        }

        // Dynamic memory and folders exclude each other.
        let memory = json_obj([
            ("max_mib", Value::from(2048u64)),
            ("target_mib", Value::from(512u64)),
        ]);
        let vm = json_obj([
            ("devices", Value::from(vec![disk(10), shared("films")])),
            ("dynamic_memory", memory),
        ]);
        let growing = with(vm_spec(300, PROJECT, "app-01"), "vm", vm);
        let (status, body) = fixture.create(growing).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // Folders of other projects and unknown ones are not given.
        for name in ["papers", "nothing"] {
            let (status, body) = fixture.create(vm_with(vec![shared(name)])).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
        }

        let (status, body) = fixture
            .create(vm_with(vec![disk(10), shared("films")]))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let folder = body.pointer("/vm/folders/0").ok_or("no folder")?;
        assert_eq!(text(folder, "id"), "fs0");
        // The server knows where the share is. Nobody can name a place.
        assert_eq!(text(folder, "path"), "/mnt/films");
        let devices = "/workloads/300/devices";
        let placed = with(shared("music"), "path", Value::from("/etc"));
        let (status, _) = fixture.send(Method::POST, devices, Some(placed)).await?;
        assert!(status.is_client_error(), "{status}");

        let read_only = with(shared("music"), "read_only", Value::from(true));
        let (status, body) = fixture.send(Method::POST, devices, Some(read_only)).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let folder = body.pointer("/vm/folders/1").ok_or("no second folder")?;
        assert_eq!(text(folder, "path"), "/mnt/music");
        assert_eq!(folder.get("read_only"), Some(&Value::from(true)));
        assert!(fixture.hypervisor.called("attach fs1"));
        for name in ["music", "papers"] {
            let again = Some(shared(name));
            let (status, body) = fixture.send(Method::POST, devices, again).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
        }

        // The share stays as long as the machine has it.
        let admin = fixture.app.admin.clone();
        let (_, shares) = fixture
            .app
            .send(Method::GET, "/api/v1/shares", &admin, None)
            .await?;
        let users = |name: &str| {
            let shares = shares.as_array().into_iter().flatten();
            let share = shares.clone().find(|share| text(share, "name") == name);
            share.and_then(|share| share.get("used_by")).cloned()
        };
        assert_eq!(users("films"), Some(Value::from(vec![300])));
        assert_eq!(users("papers"), Some(Value::from(Vec::<u32>::new())));
        let (status, body) = fixture
            .app
            .send(Method::DELETE, "/api/v1/shares/films", &admin, None)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");

        let (status, body) = fixture
            .send(Method::DELETE, "/workloads/300/devices/fs0", None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let left = body.pointer("/vm/folders").and_then(Value::as_array);
        assert_eq!(left.map(Vec::len), Some(1));
        Ok(())
    })
}

#[test]
fn refresh_adopts_what_the_hypervisor_reports() -> TestResult {
    run_async(async {
        let fixture = Fixture::new(false).await?;
        for observed in [
            WorkloadStatus::Stopped,
            WorkloadStatus::Running,
            WorkloadStatus::Error,
            // Not a direct transition.
            WorkloadStatus::Running,
        ] {
            *locked(&fixture.hypervisor.observed) = Some(observed);
            fixture.app.state.refresh_workloads().await?;
            assert_eq!(fixture.app.workload(100)?.status, observed);
        }

        // Isolation is never lifted by an observation.
        *locked(&fixture.hypervisor.observed) = None;
        fixture
            .send(Method::POST, "/workloads/100/isolate", None)
            .await?;
        *locked(&fixture.hypervisor.observed) = Some(WorkloadStatus::Running);
        fixture.app.state.refresh_workloads().await?;
        assert_eq!(fixture.app.workload(100)?.status, WorkloadStatus::Isolated);
        Ok(())
    })
}
