//! Templates and clones, the library, the catalog, imports, and the tasks that run them.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;
use whiter_api::AppState;
use whiter_core::{DiskSource, GuestOs, VmConfig};
use whiter_migrate::{Catalog, Library, LibraryDirs, Mirror};

use crate::support::{
    ADMIN, TestApp, TestError, TestResult, has_event, run_async, test_config, text,
};

struct Fixture {
    app: TestApp,
    operator: String,
    root: TempDir,
}

impl Fixture {
    async fn new() -> Result<Self, TestError> {
        Self::with_catalog(|_| Ok(Catalog::open(None, None, true)?)).await
    }

    async fn with_catalog(
        open: impl FnOnce(&Path) -> Result<Catalog, TestError>,
    ) -> Result<Self, TestError> {
        let root = tempfile::tempdir()?;
        let mut state = AppState::bootstrap_in_memory(&test_config(false), &ADMIN)?;
        state.library = Some(Arc::new(Library::open(LibraryDirs::below(root.path()))?));
        state.catalog = Some(Arc::new(open(root.path())?));
        let app = TestApp::with_state(state).await?;
        let operator = app.user("op", "operator", "prod-core").await?;
        Ok(Self {
            app,
            operator,
            root,
        })
    }

    /// Sends a request with a JSON body, or none if it is empty.
    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: &str,
    ) -> Result<(StatusCode, Value), TestError> {
        let body = match body {
            "" => None,
            body => Some(serde_json::from_str(body)?),
        };
        let uri = format!("/api/v1{path}");
        self.app.send(method, &uri, token, body).await
    }

    async fn check(
        &self,
        expected: StatusCode,
        method: Method,
        path: &str,
        body: &str,
    ) -> Result<Value, TestError> {
        let admin = &self.app.admin;
        let (status, answer) = self.call(admin, method, path, body).await?;
        assert_eq!(status, expected, "{path} {body}: {answer}");
        Ok(answer)
    }

    /// Starts a background operation as administrator and returns the finished task.
    async fn run_task(&self, path: &str, body: &str) -> Result<Value, TestError> {
        let accepted = StatusCode::ACCEPTED;
        let task = self.check(accepted, Method::POST, path, body).await?;
        self.finished(&task).await
    }

    async fn finished(&self, task: &Value) -> Result<Value, TestError> {
        let path = format!("/tasks/{}", text(task, "id"));
        for _ in 0..200 {
            let task = self.check(StatusCode::OK, Method::GET, &path, "").await?;
            if text(&task, "state") != "running" {
                assert!(task.get("finished_utc").is_some_and(Value::is_string));
                return Ok(task);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the task never ended".into())
    }

    async fn upload(
        &self,
        token: &str,
        path: &str,
        content: &[u8],
    ) -> Result<(StatusCode, Value), TestError> {
        let request = Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/v1/library/{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(content.to_vec()))?;
        let response = self.app.router.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = String::from_utf8_lossy(&bytes);
        let answer = serde_json::from_str(&body).unwrap_or_else(|_| Value::from(&*body));
        Ok((status, answer))
    }

    fn hardware(&self, vmid: u32) -> Result<VmConfig, TestError> {
        Ok(self.app.workload(vmid)?.vm_config())
    }
}

const VM: &str = r#"{"vmid": 300, "project_id": "prod-core", "name": "golden", "kind": "kvm_vm",
    "vcpus": 2, "memory": {"value": 1, "unit": "GB"},
    "vm": {"firmware": "bios", "install_iso": "setup.iso", "devices": [
        {"type": "disk", "size_gib": 10, "pool": "fast"},
        {"type": "nic", "network": {"mode": "user"}}]}}"#;

#[test]
fn templates_are_frozen_and_cloned() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let (post, delete) = (|| Method::POST, || Method::DELETE);
        let conflict = StatusCode::CONFLICT;
        fixture
            .check(StatusCode::CREATED, post(), "/workloads", VM)
            .await?;

        // Only stopped workloads can be copied or turned into templates.
        let clone = r#"{"vmid": 301, "name": "web-1"}"#;
        fixture
            .check(StatusCode::OK, post(), "/workloads/300/start", "")
            .await?;
        for (path, body) in [("template", ""), ("clone", clone)] {
            let path = format!("/workloads/300/{path}");
            fixture.check(conflict, post(), &path, body).await?;
        }
        fixture
            .check(StatusCode::OK, post(), "/workloads/300/stop", "")
            .await?;
        let linked = r#"{"vmid": 301, "name": "web-1", "linked": true}"#;
        fixture
            .check(conflict, post(), "/workloads/300/clone", linked)
            .await?;
        let template = fixture
            .check(StatusCode::OK, post(), "/workloads/300/template", "")
            .await?;
        assert_eq!(
            template.pointer("/vm/template"),
            Some(&Value::Bool(true)),
            "{template}"
        );
        assert_eq!(fixture.app.workload(300)?.resource_usage().vcpus, 0);

        for (method, path, body) in [
            (post(), "start", ""),
            (post(), "template", ""),
            (post(), "rescue", r#"{"iso": "rescue.iso"}"#),
            (post(), "disks/disk0/move", r#"{"target_pool": "slow"}"#),
            (delete(), "devices/net0", ""),
            (Method::PATCH, "devices/net0", r#"{"model": "e1000e"}"#),
            (Method::PUT, "memory", r#"{"target_mib": 512}"#),
        ] {
            let path = format!("/workloads/300/{path}");
            fixture.check(conflict, method, &path, body).await?;
        }

        // Templates are cloned without copying unless something prevents it.
        let task = fixture.run_task("/workloads/300/clone", clone).await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        assert_eq!(task.pointer("/result/vmid"), Some(&Value::from(301)));
        let (original, copy) = (fixture.hardware(300)?, fixture.hardware(301)?);
        let id = fixture.app.workload(300)?.id;
        assert!(copy.disks.iter().all(|disk| disk.is_linked_to(id, None)));
        assert!(!copy.template && copy.install_iso.is_none());
        let macs = |hardware: &VmConfig| -> Vec<String> {
            hardware.nics.iter().map(|nic| nic.mac.clone()).collect()
        };
        assert_ne!(macs(&original), macs(&copy));

        let full = r#"{"vmid": 302, "name": "web-2", "pool": "slow", "encrypt_disks": true,
            "vcpus": 1, "auto_start": true}"#;
        let task = fixture.run_task("/workloads/300/clone", full).await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        assert_eq!(
            task.pointer("/result/status").and_then(Value::as_str),
            Some("running")
        );
        let copy = fixture.hardware(302)?;
        assert!(copy.encrypt_disks);
        for disk in &copy.disks {
            assert_eq!(disk.pool, "slow");
            assert!(matches!(
                &disk.source,
                Some(DiskSource::Clone { pool, linked: false, .. }) if pool == "fast"
            ));
        }
        let elsewhere = r#"{"vmid": 303, "name": "x", "pool": "slow", "linked": true}"#;
        for (body, expected) in [(elsewhere, StatusCode::BAD_REQUEST), (clone, conflict)] {
            fixture
                .check(expected, post(), "/workloads/300/clone", body)
                .await?;
        }

        // The template has to stay as long as a clone shares its blocks.
        let refused = fixture
            .check(conflict, delete(), "/workloads/300", "")
            .await?;
        assert!(text(&refused, "error").starts_with("1 linked clones"));
        for path in ["/workloads/301", "/workloads/300"] {
            fixture.check(StatusCode::OK, delete(), path, "").await?;
        }
        let trail = fixture.app.audit_trail().await?;
        for outcome in ["intent", "succeeded"] {
            assert!(has_event(&trail, "workload.clone", outcome));
        }
        assert!(has_event(&trail, "workload.convert_to_template", "failed"));
        Ok(())
    })
}

#[test]
fn clones_respect_projects_and_quotas() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let created = StatusCode::CREATED;
        fixture
            .check(created, Method::POST, "/workloads", VM)
            .await?;
        fixture.app.add_project("other").await?;
        let stranger = fixture.app.user("eve", "operator", "other").await?;
        let path = "/workloads/300/clone";
        let into = |project: &str, vcpus: u32| {
            format!(
                r#"{{"vmid": 400, "name": "copy", "project_id": "{project}", "vcpus": {vcpus}}}"#
            )
        };
        for (token, project, expected) in [
            (&stranger, "other", StatusCode::NOT_FOUND),
            (&fixture.operator, "other", StatusCode::FORBIDDEN),
        ] {
            let body = into(project, 1);
            let (status, _) = fixture.call(token, Method::POST, path, &body).await?;
            assert_eq!(status, expected);
        }

        // The quota is checked when the copy begins, so the task reports it.
        let task = fixture.run_task(path, &into("other", 5)).await?;
        assert_eq!(text(&task, "state"), "failed");
        assert!(text(&task, "error").contains("quota"), "{task}");
        let task = fixture.run_task(path, &into("other", 1)).await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");

        // Tasks are visible within their project only.
        let task_path = format!("/tasks/{}", text(&task, "id"));
        for (token, expected, visible) in [
            (&stranger, StatusCode::OK, 2),
            (&fixture.operator, StatusCode::NOT_FOUND, 0),
        ] {
            let (status, _) = fixture.call(token, Method::GET, &task_path, "").await?;
            assert_eq!(status, expected);
            let (_, listed) = fixture.call(token, Method::GET, "/tasks", "").await?;
            assert_eq!(listed.as_array().map(Vec::len), Some(visible));
        }

        // Compromised guests must not spread.
        let isolate = "/workloads/300/isolate";
        let running = "/workloads/300/start";
        for path in [running, isolate] {
            fixture
                .check(StatusCode::OK, Method::POST, path, "")
                .await?;
        }
        fixture
            .check(StatusCode::CONFLICT, Method::POST, path, &into("other", 1))
            .await?;
        Ok(())
    })
}

#[test]
fn stopped_devices_can_change_their_model() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        fixture
            .check(StatusCode::CREATED, Method::POST, "/workloads", VM)
            .await?;
        let disk = "/workloads/300/devices/disk0";
        let nic = "/workloads/300/devices/net0";
        let (ok, bad) = (StatusCode::OK, StatusCode::BAD_REQUEST);
        for (path, body, expected) in [
            (disk, r#"{"bus": "sata"}"#, ok),
            (nic, r#"{"model": "e1000e"}"#, ok),
            (disk, r#"{"model": "e1000e"}"#, bad),
            (nic, r#"{"bus": "sata"}"#, bad),
            (disk, r#"{"size_gib": 1}"#, StatusCode::UNPROCESSABLE_ENTITY),
            (
                nic,
                r#"{"network": {"mode": "bridge", "bridge": "vmbr0", "vlan": 99}}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            ("/workloads/300/devices/disk7", "{}", StatusCode::NOT_FOUND),
        ] {
            fixture.check(expected, Method::PATCH, path, body).await?;
        }
        let stored = serde_json::to_value(fixture.hardware(300)?)?;
        assert_eq!(
            stored.pointer("/disks/0/bus").and_then(Value::as_str),
            Some("sata")
        );
        assert_eq!(
            stored.pointer("/nics/0/model").and_then(Value::as_str),
            Some("e1000e")
        );
        fixture
            .check(ok, Method::POST, "/workloads/300/start", "")
            .await?;
        fixture
            .check(StatusCode::CONFLICT, Method::PATCH, nic, "{}")
            .await?;
        Ok(())
    })
}

#[test]
fn library_files_are_verified_and_protected() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let admin = &fixture.app.admin;
        // Larger than the limit for JSON bodies.
        let content = vec![7u8; 3 * 1024 * 1024];
        let digest = hex::encode(Sha256::digest(&content));
        let good = format!("iso/setup.iso?sha256={digest}");
        let wrong = format!("iso/setup.iso?sha256={}", "0".repeat(64));
        for (token, path, expected) in [
            (&fixture.operator, &*good, StatusCode::FORBIDDEN),
            (admin, &*wrong, StatusCode::BAD_REQUEST),
            (admin, "iso/..%2F..%2Fx.iso", StatusCode::BAD_REQUEST),
            (admin, "etc/setup.iso", StatusCode::BAD_REQUEST),
            (admin, &*good, StatusCode::CREATED),
            (admin, &*good, StatusCode::CONFLICT),
            (admin, "import/old%20vm/disk.raw", StatusCode::CREATED),
        ] {
            let (status, answer) = fixture.upload(token, path, &content).await?;
            assert_eq!(status, expected, "{path}: {answer}");
        }

        let listed = |token: String| {
            let fixture = &fixture;
            async move {
                let (_, body) = fixture.call(&token, Method::GET, "/library", "").await?;
                let files = body.as_array().cloned().unwrap_or_default();
                let names = files.iter().map(|file| text(file, "name"));
                Ok::<_, TestError>(names.collect::<Vec<_>>())
            }
        };
        assert_eq!(listed(fixture.operator.clone()).await?, ["setup.iso"]);
        assert_eq!(
            listed(admin.clone()).await?,
            ["setup.iso", "old vm/disk.raw"]
        );

        // The VM of this specification has the medium connected.
        fixture
            .check(StatusCode::CREATED, Method::POST, "/workloads", VM)
            .await?;
        let iso = "/library/iso/setup.iso";
        fixture
            .check(StatusCode::CONFLICT, Method::DELETE, iso, "")
            .await?;
        fixture
            .check(StatusCode::OK, Method::DELETE, "/workloads/300", "")
            .await?;
        let (status, _) = fixture
            .call(&fixture.operator, Method::DELETE, iso, "")
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for path in [iso, "/library/import/old%20vm"] {
            let gone = StatusCode::NO_CONTENT;
            fixture.check(gone, Method::DELETE, path, "").await?;
        }
        assert!(listed(admin.clone()).await?.is_empty());
        let trail = fixture.app.audit_trail().await?;
        for outcome in ["denied", "failed", "succeeded"] {
            assert!(has_event(&trail, "library.upload", outcome), "{outcome}");
        }

        let pools = fixture
            .check(StatusCode::OK, Method::GET, "/storage/pools", "")
            .await?;
        assert_eq!(pools.pointer("/0/online"), Some(&Value::Bool(true)));
        Ok(())
    })
}

#[test]
fn catalog_downloads_come_from_the_mirror_and_are_verified() -> TestResult {
    run_async(async {
        let content = b"installation medium";
        let digest = hex::encode(Sha256::digest(content));
        let fixture = Fixture::with_catalog(|root| {
            let entry = |id: &str, sha256: &str| {
                format!(
                    r#"{{"id": "{id}", "name": "Own", "kind": "iso", "os_family": "linux",
                        "version": "1", "arch": "x86_64", "file_name": "{id}.iso",
                        "url": "https://192.0.2.1/{id}.iso", "sha256": "{sha256}",
                        "size_bytes": {}}}"#,
                    content.len()
                )
            };
            let entries = [entry("good", &digest), entry("changed", &"0".repeat(64))];
            std::fs::write(
                root.join("catalog.json"),
                format!("[{}]", entries.join(",")),
            )?;
            for name in ["good.iso", "changed.iso"] {
                std::fs::write(root.join(name), content)?;
            }
            let mirror = Mirror::Directory(root.to_owned());
            let file = root.join("catalog.json");
            Ok(Catalog::open(Some(&file), Some(mirror), true)?)
        })
        .await?;
        let good = "/catalog/good/download";
        let (status, _) = fixture
            .call(&fixture.operator, Method::POST, good, "")
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let task = fixture.run_task(good, "").await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        assert_eq!(
            task.pointer("/result/sha256").and_then(Value::as_str),
            Some(&*digest)
        );
        assert_eq!(task.get("done_bytes"), task.get("total_bytes"));
        fixture
            .check(StatusCode::CONFLICT, Method::POST, good, "")
            .await?;
        let task = fixture.run_task("/catalog/changed/download", "").await?;
        assert_eq!(text(&task, "state"), "failed");
        assert!(text(&task, "error").contains("checksum"), "{task}");
        fixture
            .check(
                StatusCode::NOT_FOUND,
                Method::POST,
                "/catalog/none/download",
                "",
            )
            .await?;

        let (_, catalog) = fixture
            .call(&fixture.operator, Method::GET, "/catalog", "")
            .await?;
        let entries = catalog.as_array().cloned().unwrap_or_default();
        let present: Vec<String> = entries
            .iter()
            .filter(|entry| entry.get("in_library") == Some(&Value::Bool(true)))
            .map(|entry| text(entry, "id"))
            .collect();
        assert_eq!(present, ["good"]);
        assert!(entries.len() > 2, "the built-in entries are missing");

        // Without a mirror, an air-gapped host refuses right away.
        let isolated = Fixture::new().await?;
        let path = "/catalog/debian-13-cloud/download";
        isolated
            .check(StatusCode::CONFLICT, Method::POST, path, "")
            .await?;
        Ok(())
    })
}

const PROXMOX_CONFIG: &str = "name: Shop Server\nmemory: 2048\ncores: 2\nostype: win11\n\
    sata0: local-lvm:vm-100-disk-0,size=1G\nnet0: e1000=BC:24:11:00:00:01,bridge=vmbr0\n\
    net1: e1000=BC:24:11:00:00:02,bridge=vmbr1\n";

#[test]
fn foreign_machines_are_imported_with_their_hardware() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let import_dir = fixture.root.path().join("import");
        std::fs::create_dir(import_dir.join("shop"))?;
        std::fs::write(import_dir.join("shop/100.conf"), PROXMOX_CONFIG)?;
        let disk = std::fs::File::create(import_dir.join("shop/vm-100-disk-0.raw"))?;
        disk.set_len((1 << 30) + 512)?;
        std::fs::write(import_dir.join("alone.raw"), [0u8; 4096])?;

        let inspect = r#"{"source": "shop/100.conf"}"#;
        let request = |vmid: u32, more: &str| {
            format!(
                r#"{{"source": "shop/100.conf", "vmid": {vmid}, "project_id": "prod-core",
                    "pool": "fast"{more}}}"#
            )
        };
        for (path, body) in [
            ("/imports/inspect", inspect),
            ("/imports", &*request(500, "")),
        ] {
            let operator = &fixture.operator;
            let (status, _) = fixture.call(operator, Method::POST, path, body).await?;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
        let found = fixture
            .check(StatusCode::OK, Method::POST, "/imports/inspect", inspect)
            .await?;
        assert_eq!(text(&found, "name"), "Shop-Server");
        assert_eq!(found.get("uses_virtio"), Some(&Value::Bool(false)));

        let networks = r#", "networks": {"vmbr1": {"mode": "bridge", "bridge": "br0",
            "vlan": 20}}"#;
        let task = fixture
            .run_task("/imports", &request(500, networks))
            .await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        let hardware = fixture.hardware(500)?;
        assert_eq!(hardware.guest_os, GuestOs::Windows);
        let stored = serde_json::to_value(&hardware)?;
        for (pointer, expected) in [
            ("/disks/0/size_gib", Value::from(2)),
            ("/disks/0/bus", Value::from("sata")),
            ("/disks/0/source/type", Value::from("import")),
            ("/firmware", Value::from("bios")),
            ("/nics/0/model", Value::from("e1000e")),
            ("/nics/0/mac", Value::from("bc:24:11:00:00:01")),
            ("/nics/0/network/mode", Value::from("user")),
            ("/nics/1/network/vlan", Value::from(20)),
        ] {
            assert_eq!(stored.pointer(pointer), Some(&expected), "{pointer}");
        }

        // A second copy cannot have the same addresses.
        let new = r#", "keep_mac": false, "compatibility": false"#;
        fixture
            .check(
                StatusCode::CONFLICT,
                Method::POST,
                "/imports",
                &request(501, ""),
            )
            .await?;
        let task = fixture.run_task("/imports", &request(501, new)).await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        let stored = serde_json::to_value(fixture.hardware(501)?)?;
        assert_eq!(
            stored.pointer("/disks/0/bus").and_then(Value::as_str),
            Some("virtio_scsi")
        );

        // A bare disk says nothing about the machine.
        let alone = |more: &str| {
            format!(
                r#"{{"source": "alone.raw", "vmid": 502, "project_id": "prod-core",
                    "pool": "fast"{more}}}"#
            )
        };
        let answer = fixture
            .check(
                StatusCode::BAD_REQUEST,
                Method::POST,
                "/imports",
                &alone(""),
            )
            .await?;
        assert!(text(&answer, "error").contains("'memory'"), "{answer}");
        let described = r#", "vcpus": 1, "memory": {"value": 512, "unit": "MB"},
            "firmware": "uefi", "name": "alone""#;
        let task = fixture.run_task("/imports", &alone(described)).await?;
        assert_eq!(text(&task, "state"), "completed", "{task}");
        for (source, expected) in [
            ("missing.ova", StatusCode::NOT_FOUND),
            ("../state.redb", StatusCode::BAD_REQUEST),
        ] {
            let body = format!(r#"{{"source": "{source}"}}"#);
            fixture
                .check(expected, Method::POST, "/imports/inspect", &body)
                .await?;
        }
        Ok(())
    })
}

#[test]
fn esxi_passwords_come_from_the_vault() -> TestResult {
    run_async(async {
        let fixture = Fixture::new().await?;
        let mut secrets = Vec::new();
        for kind in ["hypervisor_password", "guest_password"] {
            let body = format!(
                r#"{{"project_id": "prod-core", "name": "esxi", "kind": "{kind}",
                    "secret_value": "vmware-secret"}}"#
            );
            let created = StatusCode::CREATED;
            let entry = fixture
                .check(created, Method::POST, "/vault", &body)
                .await?;
            secrets.push(text(&entry, "id"));
        }
        let request = |secret: &str, vmx: &str| {
            format!(
                r#"{{"host": "127.0.0.1:1", "username": "root", "project_id": "prod-core",
                    "password_secret_id": "{secret}", "datastore": "datastore1",
                    "vmx_path": "{vmx}", "directory": "web"}}"#
            )
        };
        let (Some(secret), Some(other)) = (secrets.first(), secrets.last()) else {
            return Err("missing secrets".into());
        };
        let path = "/imports/esxi";
        let valid = request(secret, "web/web.vmx");
        let (status, _) = fixture
            .call(&fixture.operator, Method::POST, path, &valid)
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for body in [request(other, "web/web.vmx"), request(secret, "../web.vmx")] {
            fixture
                .check(StatusCode::BAD_REQUEST, Method::POST, path, &body)
                .await?;
        }
        let task = fixture.run_task(path, &valid).await?;
        assert_eq!(text(&task, "state"), "failed");
        assert!(text(&task, "error").contains("cannot be reached"), "{task}");
        assert!(!task.to_string().contains("vmware-secret"));
        Ok(())
    })
}
