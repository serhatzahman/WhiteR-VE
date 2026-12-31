//! System containers, Compose stacks, and terminals.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::Notify;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use uuid::Uuid;
use whiter_api::{AppCatalog, AppState};
use whiter_core::{
    CloneSource, ContainerUsage, CoreError, CoreResult, GuestProvisioning, HypervisorBackend,
    HypervisorCapabilities, ServiceStatus, StackConfig, StackSecrets, StopMode,
    StubHypervisorBackend, TakenSnapshot, TerminalRequest, TerminalSession, UsbPassthrough,
    Workload, WorkloadStatus,
};
use whiter_host::SimulatedHost;

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, run_async, test_config, text, vm_spec,
};
use crate::telemetry::serve;

/// Records deployments, and can let one hang until it is interrupted.
#[derive(Default)]
pub struct Containers {
    inner: StubHypervisorBackend,
    hangs: AtomicBool,
    refuses_limits: AtomicBool,
    interrupted: Notify,
    seen: Mutex<Vec<String>>,
}

impl Containers {
    fn record(&self, entry: String) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.push(entry);
    }

    pub fn seen(&self) -> Vec<String> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *seen)
    }
}

#[async_trait]
impl HypervisorBackend for Containers {
    fn backend_name(&self) -> &'static str {
        "containers"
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
        self.inner.delete_workload(vmid, id).await
    }

    async fn isolate_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.isolate_workload(vmid, id).await
    }

    async fn unisolate_workload(&self, vmid: u32, id: Uuid) -> CoreResult<()> {
        self.inner.unisolate_workload(vmid, id).await
    }

    async fn runtime_state(&self, vmid: u32) -> CoreResult<Option<WorkloadStatus>> {
        self.inner.runtime_state(vmid).await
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
        if let Some(guest) = provisioning {
            let has_tailnet = guest.tailscale.is_some();
            self.record(format!("provision {} {has_tailnet}", guest.admin_user));
        }
        Ok(())
    }

    async fn clone_workload(
        &self,
        vmid: u32,
        _id: Uuid,
        source: &CloneSource,
        provisioning: Option<&GuestProvisioning>,
    ) -> CoreResult<()> {
        let (from, snapshot) = (source.vmid, &source.snapshot);
        self.record(format!("clone {from} {snapshot:?} to {vmid}"));
        self.provision_workload(vmid, source.workload_id, provisioning)
            .await
    }

    async fn take_snapshot(&self, vmid: u32, id: Uuid, name: &str) -> CoreResult<TakenSnapshot> {
        self.inner.take_snapshot(vmid, id, name).await
    }

    async fn grow_disk(&self, vmid: u32, _id: Uuid, disk: &str, size: u32) -> CoreResult<()> {
        if self.refuses_limits.load(Ordering::SeqCst) {
            return Err(CoreError::Hypervisor("no space".to_owned()));
        }
        self.record(format!("grow {vmid} {disk} {size}"));
        Ok(())
    }

    async fn deploy_stack(
        &self,
        _vmid: u32,
        _id: Uuid,
        stack: &StackConfig,
        secrets: &StackSecrets,
    ) -> CoreResult<()> {
        if self.hangs.load(Ordering::SeqCst) {
            self.record("hanging".to_owned());
            self.interrupted.notified().await;
            return Err(CoreError::Conflict("interrupted".to_owned()));
        }
        let mut entry = stack.compose.clone();
        for (name, content) in &secrets.secrets {
            entry += &format!(" {name}={}", **content);
        }
        for password in secrets.registry_passwords.values() {
            entry += &format!(" password={}", **password);
        }
        if secrets.refresh_images {
            entry += " with new images";
        }
        for (name, path) in &secrets.folders {
            entry += &format!(" {name} at {}", path.display());
        }
        self.record(entry);
        Ok(())
    }

    async fn interrupt_deployment(&self, _vmid: u32, _id: Uuid) -> CoreResult<()> {
        self.interrupted.notify_waiters();
        Ok(())
    }

    async fn service_status(&self, _vmid: u32, _id: Uuid) -> CoreResult<Vec<ServiceStatus>> {
        let service = ServiceStatus {
            name: "web".to_owned(),
            image: "nginx".to_owned(),
            state: "running".to_owned(),
            health: None,
            exit_code: None,
            restarts: 0,
            error: None,
            ports: Vec::new(),
        };
        Ok(vec![service])
    }

    async fn logs(
        &self,
        _vmid: u32,
        _id: Uuid,
        service: Option<&str>,
        lines: u32,
    ) -> CoreResult<String> {
        Ok(format!("{service:?} {lines}"))
    }

    async fn open_terminal(
        &self,
        vmid: u32,
        id: Uuid,
        request: &TerminalRequest,
    ) -> CoreResult<TerminalSession> {
        self.record(format!("terminal {}x{}", request.cols, request.rows));
        self.inner.open_terminal(vmid, id, request).await
    }

    async fn open_display(&self, vmid: u32, id: Uuid) -> CoreResult<TerminalSession> {
        self.inner.open_display(vmid, id).await
    }

    async fn set_limits(
        &self,
        _vmid: u32,
        _id: Uuid,
        vcpus: u16,
        memory_mib: u64,
    ) -> CoreResult<()> {
        if self.refuses_limits.load(Ordering::SeqCst) {
            return Err(CoreError::Hypervisor("refused".to_owned()));
        }
        self.record(format!("limits {vcpus} {memory_mib}"));
        Ok(())
    }

    async fn set_usb_devices(
        &self,
        _vmid: u32,
        _id: Uuid,
        devices: &[UsbPassthrough],
    ) -> CoreResult<()> {
        let ids = devices
            .iter()
            .map(|usb| format!("{:04x}:{:04x}", usb.vendor_id, usb.product_id));
        self.record(format!("usb {}", ids.collect::<Vec<_>>().join(" ")));
        Ok(())
    }

    async fn workload_usage(&self, _vmid: u32, _id: Uuid) -> CoreResult<ContainerUsage> {
        Ok(ContainerUsage::default())
    }

    async fn tailscale_name(&self, vmid: u32) -> CoreResult<Option<String>> {
        Ok((vmid == 200).then(|| "ct.example.ts.net".to_owned()))
    }
}

pub struct Lab {
    pub app: TestApp,
    pub backend: Arc<Containers>,
    pub machine: Arc<SimulatedHost>,
}

impl Lab {
    pub async fn new(require_jit: bool) -> Result<Self, TestError> {
        let backend = Arc::new(Containers::default());
        let mut state = AppState::bootstrap_in_memory(&test_config(require_jit), &ADMIN)?;
        state.hypervisor = backend.clone();
        let machine = Arc::new(SimulatedHost::default());
        state.host = Some(machine.clone());
        state.apps = Some(Arc::new(AppCatalog::open(None)?));
        let app = TestApp::with_state(state).await?;
        Ok(Self {
            app,
            backend,
            machine,
        })
    }

    /// Sends JSON text as the administrator.
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: &str,
    ) -> Result<(StatusCode, Value), TestError> {
        let admin = self.app.admin.clone();
        self.call_as(&admin, method, path, body).await
    }

    pub async fn call_as(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: &str,
    ) -> Result<(StatusCode, Value), TestError> {
        let body = match body {
            "" => None,
            text => Some(serde_json::from_str(text)?),
        };
        let path = format!("/api/v1{path}");
        self.app.send(method, &path, token, body).await
    }

    /// Waits for a task and returns its state together with its error or result.
    pub async fn finish(&self, task: &Value) -> Result<(String, Value), TestError> {
        let path = format!("/tasks/{}", text(task, "id"));
        // Updates are watched for ten seconds.
        for _ in 0..1500 {
            let (_, task) = self.call(Method::GET, &path, "").await?;
            let state = text(&task, "state");
            if state != "running" {
                let key = if state == "failed" { "error" } else { "result" };
                return Ok((state, task.get(key).cloned().unwrap_or_default()));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("the task does not end".into())
    }

    async fn secret(&self, project: &str, kind: &str, value: &str) -> Result<String, TestError> {
        let body = format!(
            r#"{{"project_id": "{project}", "name": "s", "kind": "{kind}", "secret_value": "{value}"}}"#
        );
        let (status, entry) = self.call(Method::POST, "/vault", &body).await?;
        assert!(status.is_success(), "{entry}");
        Ok(text(&entry, "id"))
    }

    async fn create_stack(&self, vmid: u32, extra: &str) -> Result<(String, Value), TestError> {
        let body = stack(vmid, extra);
        let (status, task) = self.call(Method::POST, "/workloads", &body).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        self.finish(&task).await
    }
}

const CONTAINER: &str = r#"{
    "vmid": 200, "project_id": "prod-core", "name": "ct", "kind": "lxc_ct", "vcpus": 1,
    "memory": {"value": 256, "unit": "MB"}, "auto_start": true,
    "container": {
        "template": "debian.tar.zst", "disk": {"size_gib": 8, "pool": "local"},
        "nics": [{"bridge": "vmbr0", "vlan": 10}, {"bridge": "vmbr1"}]
    }
}"#;

fn stack(vmid: u32, extra: &str) -> String {
    format!(
        r#"{{"vmid": {vmid}, "project_id": "prod-core", "name": "shop", "kind": "oci_compose",
             "vcpus": 2, "memory": {{"value": 512, "unit": "MB"}}, "auto_start": true,
             "stack": {{"compose": "one", "disk": {{"size_gib": 5, "pool": "local"}}{extra}}}}}"#
    )
}

#[test]
fn containers_are_created_with_safe_settings() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let key = lab
            .secret("prod-core", "tailscale_auth_key", "tskey-auth-k1-x")
            .await?;
        let spec = CONTAINER.replace(
            "\"auto_start\"",
            &format!(
                "\"provisioning\": {{\"tailscale\": {{\"auth_key_secret_id\": \"{key}\"}}}}, \
                 \"auto_start\""
            ),
        );
        let (status, created) = lab.call(Method::POST, "/workloads", &spec).await?;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(text(&created, "status"), "running");
        assert_eq!(lab.backend.seen(), ["provision root true"]);
        let stored = lab.app.workload(200)?;
        let container = stored.container.as_ref().ok_or("no settings")?;
        assert!(container.nesting && container.tun);
        let ids: Vec<&str> = container.nics.iter().map(|nic| nic.id.as_str()).collect();
        assert_eq!(ids, ["net0", "net1"]);
        assert!(!created.to_string().contains("tskey-auth-k1-x"));

        // The name it gets in the tailnet is picked up.
        lab.app.state.refresh_workloads().await?;
        let name = lab.app.workload(200)?.tailscale_dns;
        assert_eq!(name.as_deref(), Some("ct.example.ts.net"));

        for (old, new) in [
            ("\"container\"", "\"stack\""),
            ("\"lxc_ct\"", "\"oci_compose\""),
            ("\"lxc_ct\"", "\"kvm_vm\""),
            ("\"vlan\": 10", "\"vlan\": 999"),
            ("\"size_gib\": 8", "\"size_gib\": 90000"),
            ("debian.tar.zst", "../../etc/shadow"),
            ("\"nics\"", "\"privileged\": true, \"nics\""),
        ] {
            let spec = CONTAINER.replace("200", "201").replace(old, new);
            let (status, body) = lab.call(Method::POST, "/workloads", &spec).await?;
            assert!(status.is_client_error(), "{new}: {status} {body}");
            assert!(lab.app.state.store.get_workload(201)?.is_none());
        }
        let (status, _) = lab
            .call(
                Method::POST,
                "/workloads/200/clone",
                r#"{"vmid": 202, "name": "x"}"#,
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        Ok(())
    })
}

#[test]
fn disks_only_grow() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let (status, _) = lab.call(Method::POST, "/workloads", CONTAINER).await?;
        assert_eq!(status, StatusCode::CREATED);
        let grow = async |disk: &str, size: u32| {
            let path = format!("/workloads/200/disks/{disk}/size");
            let body = format!(r#"{{"size_gib": {size}}}"#);
            lab.call(Method::PUT, &path, &body).await
        };
        let (status, body) = grow("rootfs", 12).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(lab.backend.seen(), ["grow 200 rootfs 12"]);
        for (disk, size, expected) in [
            ("rootfs", 11, StatusCode::BAD_REQUEST),
            ("rootfs", 9_999_999, StatusCode::BAD_REQUEST),
            ("disk0", 20, StatusCode::NOT_FOUND),
        ] {
            let (status, body) = grow(disk, size).await?;
            assert_eq!(status, expected, "{body}");
        }
        lab.backend.refuses_limits.store(true, Ordering::SeqCst);
        assert!(grow("rootfs", 20).await?.0.is_server_error());
        let stored = lab.app.workload(200)?;
        assert_eq!(stored.root_disk().map(|disk| disk.size_gib), Some(12));
        assert!(lab.backend.seen().is_empty());

        let viewer = lab.app.user("viewer", "read_only", "prod-core").await?;
        let path = "/workloads/200/disks/rootfs/size";
        let (status, _) = lab
            .call_as(&viewer, Method::PUT, path, r#"{"size_gib": 20}"#)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        Ok(())
    })
}

#[test]
fn containers_and_stacks_are_cloned() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let (_, original) = lab.call(Method::POST, "/workloads", CONTAINER).await?;
        assert_eq!(text(&original, "status"), "running");
        let clone = async |vmid: u32, body: &str| -> Result<(String, Value), TestError> {
            let path = format!("/workloads/{vmid}/clone");
            let (status, task) = lab.call(Method::POST, &path, body).await?;
            if status != StatusCode::ACCEPTED {
                return Ok((status.as_u16().to_string(), task));
            }
            lab.finish(&task).await
        };
        // A copy of the present needs a stop, one of a snapshot does not.
        let (state, _) = clone(200, r#"{"vmid": 201, "name": "b"}"#).await?;
        assert_eq!(state, "409");
        let path = "/workloads/200/snapshots";
        let (status, taken) = lab.call(Method::POST, path, r#"{"name": "one"}"#).await?;
        assert!(status.is_success(), "{taken}");
        let body = r#"{"vmid": 201, "name": "b", "snapshot": "one", "encrypt_disks": true}"#;
        let (state, copy) = clone(200, body).await?;
        assert_eq!(state, "completed", "{copy}");
        assert_eq!(lab.backend.seen(), ["clone 200 Some(\"one\") to 201"]);
        let stored = lab.app.workload(201)?.container.ok_or("no settings")?;
        assert!(stored.disk.encrypted && stored.disk.size_gib == 8);
        let source = lab.app.workload(200)?.container.ok_or("no settings")?;
        let pairs = stored.nics.iter().zip(&source.nics);
        assert!(pairs.clone().all(|(new, old)| new.bridge == old.bridge));
        assert!(pairs.clone().all(|(new, old)| new.mac != old.mac));

        for (body, expected) in [
            (r#"{"vmid": 202, "name": "c", "snapshot": "two"}"#, "404"),
            (
                r#"{"vmid": 202, "name": "c", "snapshot": "one", "linked": true}"#,
                "400",
            ),
            (
                r#"{"vmid": 202, "name": "c", "snapshot": "one", "compose": "x"}"#,
                "400",
            ),
            (r#"{"vmid": 200, "name": "c", "snapshot": "one"}"#, "409"),
        ] {
            assert_eq!(clone(200, body).await?.0, expected, "{body}");
        }
        // Encrypted disks have a key of their own.
        lab.call(Method::POST, "/workloads/201/stop", "").await?;
        assert_eq!(clone(201, r#"{"vmid": 202, "name": "c"}"#).await?.0, "409");

        lab.app.add_project("team-a").await?;
        let key = lab.secret("prod-core", "stack_secret", "k1").await?;
        let extra = format!(r#", "secrets": {{"key": "{key}"}}"#);
        assert_eq!(lab.create_stack(300, &extra).await?.0, "completed");
        lab.call(Method::POST, "/workloads/300/stop", "").await?;
        lab.backend.seen();
        let body = r#"{"vmid": 301, "name": "d", "compose": "two", "auto_start": true}"#;
        let (state, copy) = clone(300, body).await?;
        assert_eq!(state, "completed", "{copy}");
        assert_eq!(text(&copy, "status"), "running");
        assert_eq!(lab.backend.seen(), ["clone 300 None to 301", "two key=k1"]);
        // Secrets stay in their project.
        let body = r#"{"vmid": 302, "name": "e", "project_id": "team-a"}"#;
        assert_eq!(clone(300, body).await?.0, "400");
        assert!(lab.app.state.store.get_workload(302)?.is_none());
        Ok(())
    })
}

#[test]
fn administrators_give_usb_devices_of_the_host_to_containers() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let operator = lab.app.user("op", "operator", "prod-core").await?;
        let stick = r#"{"vendor_id": 6790, "product_id": 29987}"#;

        // Giving a device away at the creation is for administrators as well.
        let with_stick = format!(r#""usb_devices": [{stick}], "nics":"#);
        let with_stick = CONTAINER.replace(r#""nics":"#, &with_stick);
        let created = lab.call_as(&operator, Method::POST, "/workloads", &with_stick);
        let (status, body) = created.await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, _) = lab.call(Method::POST, "/workloads", CONTAINER).await?;
        assert_eq!(status, StatusCode::CREATED);

        let path = "/workloads/200/usb-devices";
        let one = format!(r#"{{"devices": [{stick}]}}"#);
        let (status, body) = lab.call_as(&operator, Method::PUT, path, &one).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let twice = format!(r#"{{"devices": [{stick}, {stick}]}}"#);
        let (status, body) = lab.call(Method::PUT, path, &twice).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        let (status, body) = lab.call(Method::PUT, path, &one).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let given = body
            .pointer("/container/usb_devices/0")
            .ok_or("no device")?;
        assert_eq!(text(given, "id"), "usb0");
        assert_eq!(given.get("vendor_id"), Some(&Value::from(0x1a86)));
        assert_eq!(lab.backend.seen(), ["usb 1a86:7523"]);
        let trail = lab.app.audit_trail().await?;
        assert!(has_event(&trail, "workload.set_usb_devices", "denied"));
        assert!(has_event(&trail, "workload.set_usb_devices", "succeeded"));

        // Taking all of them away again.
        let (status, body) = lab.call(Method::PUT, path, r#"{"devices": []}"#).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.pointer("/container/usb_devices").is_none(), "{body}");
        // A virtual machine gets them as devices.
        let (status, body) = lab
            .call(Method::PUT, "/workloads/100/usb-devices", &one)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        Ok(())
    })
}

#[test]
fn limits_respect_quotas_and_failures() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let (status, _) = lab.call(Method::POST, "/workloads", CONTAINER).await?;
        assert_eq!(status, StatusCode::CREATED);
        let set = async |vmid: u32, vcpus: u32, mib: u32| {
            let body =
                format!(r#"{{"vcpus": {vcpus}, "memory": {{"value": {mib}, "unit": "MB"}}}}"#);
            let path = format!("/workloads/{vmid}/limits");
            lab.call(Method::PUT, &path, &body).await
        };
        assert_eq!(set(200, 2, 1024).await?.0, StatusCode::OK);
        assert_eq!(lab.backend.seen(), ["limits 2 1024"]);
        for (vmid, vcpus, mib) in [
            (200, 1000, 1024),
            (200, 0, 1024),
            (200, 1, 1),
            (100, 1, 512),
        ] {
            let (status, body) = set(vmid, vcpus, mib).await?;
            assert!(status.is_client_error(), "{vcpus} {mib}: {status} {body}");
        }
        lab.backend.refuses_limits.store(true, Ordering::SeqCst);
        assert!(set(200, 4, 2048).await?.0.is_server_error());
        let stored = lab.app.workload(200)?;
        assert_eq!((stored.vcpus, stored.memory.to_mib()), (2, 1024));
        assert!(lab.backend.seen().is_empty());

        let (status, _) = lab.call(Method::POST, "/workloads/200/isolate", "").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(set(200, 1, 512).await?.0, StatusCode::CONFLICT);
        Ok(())
    })
}

#[test]
fn stacks_are_deployed_with_secrets_of_their_project() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        lab.app.add_project("team-a").await?;
        let key = lab.secret("prod-core", "stack_secret", "k1").await?;
        let password = lab.secret("prod-core", "registry_password", "p1").await?;
        let foreign = lab.secret("team-a", "stack_secret", "theirs").await?;

        // Neither another project nor another kind, and nothing is left behind.
        for id in [&foreign, &password] {
            let extra = format!(r#", "secrets": {{"key": "{id}"}}"#);
            let (state, error) = lab.create_stack(300, &extra).await?;
            assert_eq!(state, "failed");
            assert!(error.to_string().contains("not found"), "{error}");
            assert!(lab.app.state.store.get_workload(300)?.is_none());
        }

        let extra = format!(
            r#", "secrets": {{"key": "{key}"}}, "registry_logins": [{{"registry": "ghcr.io",
                "username": "me", "password_secret_id": "{password}"}}]"#
        );
        let (state, created) = lab.create_stack(300, &extra).await?;
        assert_eq!(state, "completed", "{created}");
        assert_eq!(text(&created, "status"), "running");
        assert_eq!(lab.backend.seen(), ["one key=k1 password=p1"]);
        assert!(!created.to_string().contains("k1"));

        // A new version replaces everything but the disk.
        let deploy = async |body: &str| -> Result<(String, Value), TestError> {
            let path = "/workloads/300/stack";
            let (status, task) = lab.call(Method::PUT, path, body).await?;
            if status != StatusCode::ACCEPTED {
                return Ok((status.to_string(), task));
            }
            lab.finish(&task).await
        };
        let (state, result) = deploy(r#"{"compose": "two"}"#).await?;
        assert_eq!(state, "completed", "{result}");
        assert_eq!(lab.backend.seen(), ["two"]);
        let stored = lab.app.workload(300)?.stack.ok_or("no stack")?;
        assert_eq!((stored.compose.as_str(), stored.disk.size_gib), ("two", 5));
        assert!(stored.secrets.is_empty());
        let disk = r#"{"compose": "x", "disk": {"size_gib": 9, "pool": "local"}}"#;
        assert_eq!(deploy(disk).await?.0, "400 Bad Request");
        assert_eq!(deploy(r#"{"compose": ""}"#).await?.0, "400 Bad Request");

        // Only for the project, and logs only for operators.
        let viewer = lab.app.user("viewer", "read_only", "prod-core").await?;
        let stranger = lab.app.user("other", "operator", "team-a").await?;
        for (token, path, expected) in [
            (&viewer, "services", StatusCode::OK),
            (&viewer, "usage", StatusCode::OK),
            (&viewer, "logs", StatusCode::FORBIDDEN),
            (&stranger, "services", StatusCode::NOT_FOUND),
            (&stranger, "usage", StatusCode::NOT_FOUND),
            (&stranger, "logs", StatusCode::NOT_FOUND),
            (&lab.app.admin, "logs?lines=0", StatusCode::BAD_REQUEST),
        ] {
            let path = format!("/workloads/300/{path}");
            let (status, body) = lab.call_as(token, Method::GET, &path, "").await?;
            assert_eq!(status, expected, "{path}: {body}");
        }
        let body = r#"{"compose": "three"}"#;
        let path = "/workloads/300/stack";
        let (status, _) = lab.call_as(&viewer, Method::PUT, path, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let path = "/workloads/300/logs?service=web&lines=7";
        let (_, body) = lab.call(Method::GET, path, "").await?;
        assert_eq!(text(&body, "log"), "Some(\"web\") 7");
        Ok(())
    })
}

#[test]
fn applications_are_installed_and_updated() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        lab.app.add_project("team-a").await?;
        let viewer = lab.app.user("viewer", "read_only", "prod-core").await?;
        let stranger = lab.app.user("other", "operator", "team-a").await?;
        let install = "/apps/grafana/install";
        let body = r#"{"project_id": "prod-core", "pool": "local", "disk_gib": 7,
            "values": {"admin_password": "correct horse"}}"#;
        for (token, expected) in [
            (&viewer, StatusCode::FORBIDDEN),
            (&stranger, StatusCode::FORBIDDEN),
        ] {
            let (status, _) = lab.call_as(token, Method::POST, install, body).await?;
            assert_eq!(status, expected);
        }
        for (path, body) in [
            (install, r#"{"project_id": "prod-core", "pool": "local"}"#),
            (
                install,
                r#"{"project_id": "prod-core", "pool": "local", "values": {"admin_password": "short"}}"#,
            ),
        ] {
            let (status, answer) = lab.call(Method::POST, path, body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(
                text(&answer, "error").contains("admin_password"),
                "{answer}"
            );
        }
        let (status, _) = lab
            .call(Method::POST, "/apps/nothing/install", body)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let port = async || -> Result<Option<Value>, TestError> {
            let (_, offers) = lab.call_as(&viewer, Method::GET, "/apps", "").await?;
            let offers = offers.as_array().ok_or("no list")?;
            let grafana = offers.iter().find(|app| text(app, "id") == "grafana");
            Ok(grafana.and_then(|app| app.pointer("/settings/0/default").cloned()))
        };
        assert_eq!(port().await?, Some("3000".into()));
        let (status, task) = lab.call(Method::POST, install, body).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{task}");
        let (state, created) = lab.finish(&task).await?;
        assert_eq!(state, "completed", "{created}");
        assert_eq!(text(&created, "status"), "running");
        assert!(!created.to_string().contains("correct horse"));
        let deployed = lab.backend.seen().join("");
        assert!(deployed.ends_with(" admin_password=correct horse"));
        let vmid = created
            .get("vmid")
            .and_then(Value::as_u64)
            .ok_or("no vmid")?;
        let stored = lab.app.workload(u32::try_from(vmid)?)?;
        assert_eq!(stored.name, "grafana");
        let uri = format!("/workloads/{vmid}/policy");
        let (_, policy) = lab.call(Method::GET, &uri, "").await?;
        for expected in ["autostart", "wanted"] {
            assert_eq!(policy.get(expected), Some(&true.into()), "{policy}");
        }
        assert_eq!(stored.stack.map(|stack| stack.disk.size_gib), Some(7));
        assert_eq!(lab.app.state.store.list_secrets(None)?.len(), 1);
        // The next one gets another port.
        assert_eq!(port().await?, Some("3001".into()));

        let (_, installed) = lab.call(Method::GET, "/apps/installed", "").await?;
        assert_eq!(installed.pointer("/0/app"), Some(&"grafana".into()));
        assert_eq!(installed.pointer("/0/links/0/port"), Some(&3000.into()));
        let (_, others) = lab
            .call_as(&stranger, Method::GET, "/apps/installed", "")
            .await?;
        assert_eq!(others.as_array().map(Vec::len), Some(0));

        let update = format!("/workloads/{vmid}/update");
        let (status, _) = lab.call_as(&viewer, Method::POST, &update, "").await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (_, task) = lab.call(Method::POST, &update, "").await?;
        assert_eq!(lab.finish(&task).await?.0, "completed");
        assert!(lab.backend.seen().join("").ends_with(" with new images"));

        // Secrets of a failed installation do not stay in the vault.
        let body = body.replace("\"pool\"", &format!("\"vmid\": {vmid}, \"pool\""));
        let (_, task) = lab.call(Method::POST, install, &body).await?;
        assert_eq!(lab.finish(&task).await?.0, "failed");
        assert_eq!(lab.app.state.store.list_secrets(None)?.len(), 1);

        // Two at once get different numbers.
        let mut tasks = Vec::new();
        for port in ["3100", "3101"] {
            let body = format!(
                r#"{{"project_id": "prod-core", "pool": "local",
                    "values": {{"admin_password": "correct horse", "PORT": "{port}"}}}}"#
            );
            tasks.push(lab.call(Method::POST, install, &body).await?.1);
        }
        for task in &tasks {
            let (state, created) = lab.finish(task).await?;
            assert_eq!(state, "completed", "{created}");
        }
        Ok(())
    })
}

#[test]
fn urgent_operations_do_not_wait_for_a_deployment() -> TestResult {
    run_async(async {
        let lab = Lab::new(false).await?;
        let (state, _) = lab.create_stack(300, "").await?;
        assert_eq!(state, "completed");
        lab.backend.seen();
        lab.backend.hangs.store(true, Ordering::SeqCst);
        let deploy = async || {
            let body = r#"{"compose": "two"}"#;
            lab.call(Method::PUT, "/workloads/300/stack", body).await
        };
        let (_, first) = deploy().await?;
        let (_, second) = deploy().await?;
        while lab.backend.seen().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let isolate = lab.call(Method::POST, "/workloads/300/isolate", "");
        let (status, body) = tokio::time::timeout(Duration::from_secs(10), isolate).await??;
        assert_eq!(status, StatusCode::OK, "{body}");
        for task in [first, second] {
            assert_eq!(lab.finish(&task).await?.0, "failed");
        }
        let stored = lab.app.workload(300)?;
        assert_eq!(stored.status, WorkloadStatus::Isolated);
        assert_eq!(stored.stack.map(|stack| stack.compose), Some("one".into()));
        // Evidence is not replaced.
        lab.backend.hangs.store(false, Ordering::SeqCst);
        assert_eq!(lab.finish(&deploy().await?.1).await?.0, "failed");
        assert!(!lab.backend.seen().contains(&"two".to_owned()));
        Ok(())
    })
}

/// Gets an approval for a console, and then the ticket for it.
async fn open_approved(
    lab: &Lab,
    operator: &str,
    vmid: u32,
    kind: &str,
) -> Result<(StatusCode, Value), TestError> {
    let id = lab.app.workload(vmid)?.id;
    let request = format!(
        r#"{{"project_id": "prod-core", "action": "workload.exec", "target": "workload:{id}"}}"#
    );
    let path = "/jit/requests";
    let (_, approval) = lab.call_as(operator, Method::POST, path, &request).await?;
    let approval = text(&approval, "id");
    let approve = format!("/jit/requests/{approval}/approve");
    let (status, _) = lab.call(Method::POST, &approve, "").await?;
    assert_eq!(status, StatusCode::OK);
    let path = format!("/workloads/{vmid}/{kind}?jit_approval_id={approval}");
    lab.call_as(operator, Method::POST, &path, "{}").await
}

#[test]
fn virtual_machines_have_a_screen_and_a_serial_console() -> TestResult {
    run_async(async {
        let lab = Lab::new(true).await?;
        lab.create_stack(300, "").await?;
        let operator = lab.app.user("op", "operator", "prod-core").await?;
        let refused = async |vmid: u32, kind: &str| {
            let path = format!("/workloads/{vmid}/{kind}");
            let answer = lab.call_as(&operator, Method::POST, &path, "{}").await?;
            Ok::<_, TestError>(answer.0)
        };
        // Only machines have one, and only while they run.
        assert_eq!(refused(300, "display").await?, StatusCode::CONFLICT);
        let stopped = vm_spec(101, "prod-core", "stopped").to_string();
        let (status, _) = lab.call(Method::POST, "/workloads", &stopped).await?;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(refused(101, "display").await?, StatusCode::CONFLICT);
        for kind in ["display", "terminal"] {
            let status = refused(100, kind).await?;
            assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
        }
        let service = r#"{"service": "web"}"#;
        let path = "/workloads/100/terminal";
        let (status, _) = lab.call_as(&operator, Method::POST, path, service).await?;
        assert_eq!(status, StatusCode::CONFLICT);

        let address = serve(&lab.app).await?;
        for (kind, action) in [
            ("display", "workload.display"),
            ("terminal", "workload.terminal"),
        ] {
            let (status, issued) = open_approved(&lab, &operator, 100, kind).await?;
            assert_eq!(status, StatusCode::OK, "{issued}");
            let ticket = text(&issued, "ticket");
            let url = format!("ws://{address}/api/v1/{kind}?ticket={ticket}");
            let (mut socket, _) = connect_async(url).await?;
            socket.send(Message::binary("RFB 003.008\n")).await?;
            let answer = socket.next().await.ok_or("closed")??;
            assert_eq!(answer.into_data().as_ref(), b"RFB 003.008\n");
            let trail = lab.app.audit_trail().await?;
            assert!(has_event(&trail, action, "intent"));
            socket.close(None).await?;
        }
        Ok(())
    })
}

#[test]
fn terminals_need_an_approval_and_a_single_use_ticket() -> TestResult {
    run_async(async {
        let lab = Lab::new(true).await?;
        let (state, _) = lab.create_stack(300, "").await?;
        assert_eq!(state, "completed");
        lab.backend.seen();
        let operator = lab.app.user("op", "operator", "prod-core").await?;
        let open = async |vmid: u32, query: &str, body: &str| {
            let path = format!("/workloads/{vmid}/terminal{query}");
            lab.call_as(&operator, Method::POST, &path, body).await
        };
        let web = r#"{"service": "web", "cols": 100, "rows": 30}"#;
        // Mistakes are found before an approval is used up.
        for (vmid, body, expected) in [
            (300, web, StatusCode::PRECONDITION_REQUIRED),
            (300, r#"{"service": "db"}"#, StatusCode::NOT_FOUND),
            (300, r#"{"cols": 0}"#, StatusCode::BAD_REQUEST),
            (100, r#"{"service": "web"}"#, StatusCode::CONFLICT),
            (999, "{}", StatusCode::NOT_FOUND),
        ] {
            let (status, answer) = open(vmid, "", body).await?;
            assert_eq!(status, expected, "{vmid} {body}: {answer}");
        }

        let id = lab.app.workload(300)?.id;
        let request = format!(
            r#"{{"project_id": "prod-core", "action": "workload.exec", "target": "workload:{id}"}}"#
        );
        let path = "/jit/requests";
        let (_, approval) = lab.call_as(&operator, Method::POST, path, &request).await?;
        let approval = text(&approval, "id");
        let approve = format!("/jit/requests/{approval}/approve");
        assert_eq!(
            lab.call(Method::POST, &approve, "").await?.0,
            StatusCode::OK
        );
        let query = format!("?jit_approval_id={approval}");
        let (status, issued) = open(300, &query, web).await?;
        assert_eq!(status, StatusCode::OK, "{issued}");
        assert!(open(300, &query, web).await?.0.is_client_error());

        let address = serve(&lab.app).await?;
        let connect = async |ticket: &str| {
            connect_async(format!("ws://{address}/api/v1/terminal?ticket={ticket}")).await
        };
        let ticket = text(&issued, "ticket");
        let (mut socket, _) = connect(&ticket).await?;
        for used in [&*ticket, "", &lab.app.admin] {
            let refused = connect(used).await;
            assert!(
                matches!(&refused, Err(WsError::Http(answer)) if answer.status() == 401),
                "{refused:?}"
            );
        }
        assert_eq!(lab.backend.seen(), ["terminal 100x30"]);
        // A ticket for a shell does not open a screen.
        let (_, other) = open_approved(&lab, &operator, 300, "terminal").await?;
        let ticket = text(&other, "ticket");
        let refused = connect_async(format!("ws://{address}/api/v1/display?ticket={ticket}")).await;
        assert!(
            matches!(&refused, Err(WsError::Http(answer)) if answer.status() == 400),
            "{refused:?}"
        );
        let size = r#"{"cols": 90, "rows": 20}"#;
        socket.send(Message::text(size)).await?;
        socket.send(Message::binary("echo hi\n")).await?;
        let answer = socket.next().await.ok_or("closed")??;
        assert_eq!(answer.into_data().as_ref(), b"echo hi\n");

        // The end of the account is the end of its terminals.
        let path = "/auth/users/op/disable";
        assert_eq!(lab.call(Method::POST, path, "").await?.0, StatusCode::OK);
        let closed = tokio::time::timeout(Duration::from_secs(15), socket.next()).await?;
        assert!(matches!(closed, Some(Ok(Message::Close(_)))), "{closed:?}");
        let _ = socket.close(None).await;
        for _ in 0..100 {
            let trail = lab.app.audit_trail().await?;
            assert!(has_event(&trail, "workload.exec", "denied"));
            assert!(has_event(&trail, "workload.exec", "succeeded"));
            assert!(has_event(&trail, "workload.terminal", "intent"));
            if has_event(&trail, "workload.terminal", "succeeded") {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the end of the terminal is not recorded".into())
    })
}
