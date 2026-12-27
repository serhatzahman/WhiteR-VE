//! Runs real stacks. Needs root, Podman, crun, and image archives:
//!
//! ```text
//! WHITER_TEST_ARCHIVES=/root/archives cargo test -p whiter-oci --test real_stack -- --ignored
//! ```
//!
//! `/root/archives` has to contain `alpine.tar` and `nginx.tar`, made with `podman save` from
//! `docker.io/library/alpine:3.20` and `docker.io/library/nginx:alpine`. The test that pulls
//! images needs access to the internet.

#![cfg(target_os = "linux")]

#[path = "../../whiter-container/testing/mod.rs"]
mod testing;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;
use whiter_container::disk::Disks;
use whiter_container::user_ids::UserIds;
use whiter_core::{
    CoreResult, HypervisorBackend, MemorySpec, MemoryUnit, RootDisk, ServiceStatus, StackConfig,
    StackSecrets, StopMode, Workload, WorkloadKind, WorkloadStatus,
};
use whiter_oci::{OciBackend, OciConfig};
use whiter_storage::PoolSpec;
use zeroize::Zeroizing;

use testing::{Keys, Shell, TestResult, WAIT, run};

struct Host {
    dir: tempfile::TempDir,
    keys: Arc<Keys>,
    archives: PathBuf,
    air_gapped: bool,
    /// Second byte of the addresses, so that tests can run at the same time.
    network: u8,
}

impl Host {
    fn new(network: u8) -> std::io::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("wt")
            .tempdir_in("/var/tmp")?;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o711))?;
        Ok(Self {
            dir,
            keys: Arc::default(),
            archives: std::env::var("WHITER_TEST_ARCHIVES")
                .unwrap_or("/root/archives".to_owned())
                .into(),
            air_gapped: true,
            network,
        })
    }

    /// A daemon that has just been started on this host.
    async fn daemon(&self) -> CoreResult<OciBackend> {
        let pool = match std::env::var("WHITER_TEST_POOL") {
            Ok(pool) => pool.parse()?,
            Err(_) => PoolSpec::Directory(self.dir.path().join("pool")),
        };
        self.daemon_with(pool).await
    }

    async fn daemon_with(&self, pool: PoolSpec) -> CoreResult<OciBackend> {
        let path = |name: &str| self.dir.path().join(name);
        let pools = BTreeMap::from([("fast".to_owned(), pool)]);
        let disks = Disks::open(
            &pools,
            self.keys.clone(),
            Path::new("qemu-img"),
            Path::new("qemu-nbd"),
        );
        let config = OciConfig {
            state_dir: path("state"),
            runtime_dir: path("run"),
            archive_dir: self.archives.clone(),
            registries: vec!["docker.io".to_owned()],
            air_gapped: self.air_gapped,
            network_range: [10, self.network, 0, 0].into(),
            reserved_ports: vec![8006],
        };
        let user_ids = Arc::new(UserIds::new(vec![path("state")]));
        OciBackend::new(config, Arc::new(disks.await?), user_ids).await
    }

    fn stack(&self, vmid: u32, compose: &str) -> Workload {
        Workload {
            id: Uuid::new_v4(),
            vmid,
            project_id: "test".to_owned(),
            name: format!("stack.{vmid}"),
            kind: WorkloadKind::OciCompose,
            status: WorkloadStatus::Stopped,
            node: "node".to_owned(),
            vcpus: 2,
            memory: MemorySpec {
                value: 512,
                unit: MemoryUnit::Mb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: None,
            container: None,
            stack: Some(StackConfig {
                compose: compose.to_owned(),
                variables: BTreeMap::new(),
                secrets: BTreeMap::new(),
                registry_logins: Vec::new(),
                image_archives: if self.air_gapped {
                    vec!["alpine.tar".to_owned(), "nginx.tar".to_owned()]
                } else {
                    Vec::new()
                },
                disk: RootDisk {
                    size_gib: 4,
                    pool: "fast".to_owned(),
                    encrypted: false,
                },
            }),
            network_policy: Default::default(),
            migration: None,
            revision: 1,
        }
    }
}

impl Drop for Host {
    /// Ends what a failed test leaves running.
    fn drop(&mut self) {
        let entries = std::fs::read_dir(self.dir.path().join("run"));
        for entry in entries.into_iter().flatten().flatten() {
            let (name, runtime) = (entry.file_name(), entry.path());
            let name = name.to_string_lossy();
            let vmid = name.split('-').next().unwrap_or_default();
            let _ = std::fs::write(format!("/sys/fs/cgroup/whiter/{vmid}/cgroup.kill"), "1");
            std::thread::sleep(Duration::from_millis(300));
            let mut unmount = Command::new("umount");
            let _ = unmount.arg("-R").arg(runtime.join("disk")).output();
            if let Ok(pid) = std::fs::read_to_string(runtime.join("nbd.pid")) {
                let _ = Command::new("kill").arg(pid.trim()).output();
            }
        }
    }
}

fn config(workload: &Workload) -> Result<StackConfig, &'static str> {
    workload.stack.clone().ok_or("no stack")
}

async fn create(oci: &OciBackend, workload: &Workload, secrets: &StackSecrets) -> TestResult {
    oci.define_workload(workload).await?;
    oci.provision_workload(workload.vmid, workload.id, None)
        .await?;
    oci.deploy_stack(workload.vmid, workload.id, &config(workload)?, secrets)
        .await?;
    Ok(())
}

async fn status(oci: &OciBackend, workload: &Workload, name: &str) -> CoreResult<ServiceStatus> {
    let services = oci.service_status(workload.vmid, workload.id).await?;
    let service = services.into_iter().find(|service| service.name == name);
    service.ok_or_else(|| whiter_core::CoreError::NotFound(name.to_owned()))
}

/// Waits until a service looks as expected.
async fn wait_for(
    oci: &OciBackend,
    workload: &Workload,
    name: &str,
    accept: impl Fn(&ServiceStatus) -> bool,
) -> Result<ServiceStatus, Box<dyn std::error::Error>> {
    let started = Instant::now();
    loop {
        let service = status(oci, workload, name).await?;
        if accept(&service) {
            return Ok(service);
        }
        if started.elapsed() > WAIT {
            let log = oci.logs(workload.vmid, workload.id, Some(name), 20).await?;
            return Err(format!("still {service:?}\n{log}").into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn get(port: u16) -> std::io::Result<String> {
    let request = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        stream
            .write_all(b"GET / HTTP/1.0\r\nHost: test\r\n\r\n")
            .await?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await?;
        Ok(answer)
    };
    tokio::time::timeout(Duration::from_secs(3), request).await?
}

/// Waits until nginx answers, which takes a moment after its container has started.
#[track_caller]
fn wait_for_page(port: u16) -> impl Future<Output = TestResult> {
    let caller = std::panic::Location::caller();
    async move {
        let started = Instant::now();
        loop {
            match get(port).await {
                Ok(page) if page.contains("Welcome to nginx") => return Ok(()),
                answer if started.elapsed() > Duration::from_secs(10) => {
                    return Err(format!("{caller}: no page: {answer:?}").into());
                }
                _ => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    }
}

/// Nothing of a workload may be left on the host.
fn assert_no_traces(host: &Host, vmid: u32) -> TestResult {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
    let needle = format!("{}/run/{vmid}-", host.dir.path().display());
    assert!(!mounts.contains(&needle), "{mounts}");
    assert!(!Path::new(&format!("/sys/fs/cgroup/whiter/{vmid}")).exists());
    for entry in std::fs::read_dir("/sys/class/net")? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(&format!("wt{vmid:x}s")), "{name}");
    }
    let dirs = ["state", "run", "pool"].map(|name| host.dir.path().join(name));
    for dir in dirs.iter().filter(|dir| dir.exists()) {
        for entry in std::fs::read_dir(dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(&format!("{vmid}-")), "{name}");
        }
    }
    for program in ["qemu-nbd", "conmon", "aardvark-dns"] {
        let found = Command::new("pgrep").args(["-af", program]).output()?;
        let found = String::from_utf8_lossy(&found.stdout).into_owned();
        assert!(!found.contains(&needle), "{found}");
    }
    Ok(())
}

const SHOP: &str = r#"
services:
  db:
    image: alpine:3.20
    init: true
    command: sh -c "sleep 2; touch /tmp/ready; exec sleep infinity"
    healthcheck: {test: [CMD, test, -f, /tmp/ready], interval: 1s}
    volumes: [data:/data]
    secrets: [{source: key, uid: 7, mode: 0400}]
    restart: always
  setup:
    image: alpine:3.20
    command: ["sh", "-c", "echo $$GREETING >> /data/setup; echo done"]
    environment: {GREETING: "a 'b' \"c\" # $${d}"}
    volumes: [data:/data]
    depends_on: {db: {condition: service_healthy}}
  web:
    image: nginx:alpine
    ports: ["18080:80"]
    environment: {VERSION: "1"}
    depends_on: {setup: {condition: service_completed_successfully}}
    restart: unless-stopped
volumes: {data: }
secrets: {key: {external: true}}
"#;

#[test]
#[ignore = "needs root and Podman"]
fn stacks_live_through_their_whole_life() -> TestResult {
    run(async {
        let host = Host::new(160)?;
        let oci = host.daemon().await?;
        let mut stack = host.stack(300, SHOP);
        if let Some(config) = &mut stack.stack {
            config.disk.encrypted = true;
        }
        let mut secrets = StackSecrets::default();
        let key = Zeroizing::new("very secret".to_owned());
        secrets.secrets.insert("key".to_owned(), key);
        create(&oci, &stack, &secrets).await?;
        assert_eq!(status(&oci, &stack, "web").await?.state, "stopped");
        assert_eq!(oci.runtime_state(300).await?, Some(WorkloadStatus::Stopped));

        oci.start_workload(300, stack.id).await?;
        assert!(oci.start_workload(300, stack.id).await.is_err());
        assert_eq!(status(&oci, &stack, "web").await?.state, "waiting");
        wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        let db = status(&oci, &stack, "db").await?;
        assert_eq!(db.health.as_deref(), Some("healthy"));
        let setup = status(&oci, &stack, "setup").await?;
        assert_eq!((&*setup.state, setup.exit_code), ("exited", Some(0)));
        tokio::time::sleep(Duration::from_secs(1)).await;
        wait_for_page(18080).await?;
        let log = oci.logs(300, stack.id, Some("web"), 5).await?;
        assert!(log.contains("GET / HTTP/1.0"), "{log}");
        assert!(oci.logs(300, stack.id, None, 5).await.is_err());

        // Inside, everything is as described, and nothing more is allowed.
        let mut shell = Shell::open(&oci, &stack, Some("db")).await?;
        assert_eq!(shell.run("cat /data/setup").await?, "a 'b' \"c\" # ${d}");
        assert_eq!(shell.run("cat /run/secrets/key").await?, "very secret");
        let mode = shell.run("stat -L -c '%u %a' /run/secrets/key").await?;
        assert_eq!(mode, "7 400");
        assert_eq!(shell.run("stty size; id -u").await?, "50 200\n0");
        let map = shell
            .run("awk '{print ($2 >= 1000000000), $3}' /proc/self/uid_map")
            .await?;
        assert_eq!(map, "1 65536");
        assert_eq!(
            shell.run("grep NoNewPrivs /proc/self/status").await?,
            "NoNewPrivs:\t1"
        );
        let profile = shell.run("cat /proc/self/attr/current").await?;
        assert!(profile.contains("whiter-stack"), "{profile}");
        let signals = "sh -c 'sleep 9 & kill $! && wait $!; echo $?'";
        assert_eq!(shell.run(signals).await?.lines().last(), Some("143"));
        assert!(shell.run("mount -t tmpfs x /mnt").await?.contains("denied"));
        assert!(shell.run("wget -qO- http://web").await?.contains("Welcome"));
        drop(shell);
        let usage = oci.workload_usage(300, stack.id).await?;
        assert!(usage.memory_bytes > 0 && usage.processes > 3, "{usage:?}");
        let moved = usage.traffic;
        assert!(moved.disk_read > 0 && moved.disk_written > 0, "{usage:?}");
        oci.set_limits(300, stack.id, 1, 400).await?;
        let limit = std::fs::read_to_string("/sys/fs/cgroup/whiter/300/memory.max")?;
        assert_eq!(limit.trim(), (400 << 20).to_string());

        // A new daemon finds everything as it was.
        drop(oci);
        let oci = host.daemon().await?;
        oci.define_workload(&stack).await?;
        assert_eq!(oci.runtime_state(300).await?, Some(WorkloadStatus::Running));
        let web = wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        assert_eq!(web.restarts, 0);
        wait_for(&oci, &stack, "setup", |setup| setup.exit_code == Some(0)).await?;
        wait_for(&oci, &stack, "db", |db| {
            db.health.as_deref() == Some("healthy")
        })
        .await?;

        // Crashed services come back.
        let mut shell = Shell::open(&oci, &stack, Some("web")).await?;
        assert_eq!(shell.run("echo $VERSION $TERM").await?, "1 xterm-256color");
        shell.type_only("kill -9 -1; kill 1\n").await?;
        wait_for(&oci, &stack, "web", |web| {
            web.restarts == 1 && web.state == "running"
        })
        .await?;

        // Only what has changed is replaced.
        let mut shell = Shell::open(&oci, &stack, Some("db")).await?;
        let mut changed = config(&stack)?;
        changed.compose = SHOP.replace("VERSION: \"1\"", "VERSION: \"2\"");
        oci.deploy_stack(300, stack.id, &changed, &secrets).await?;
        wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        assert_eq!(shell.run("wc -l < /data/setup").await?, "1");
        let mut web = Shell::open(&oci, &stack, Some("web")).await?;
        assert_eq!(web.run("echo $VERSION").await?, "2");
        drop(web);

        // A deployment that cannot work does not disturb anything.
        let mut broken = changed.clone();
        broken.compose = SHOP.replace("nginx:alpine", "nginx:missing");
        let result = oci.deploy_stack(300, stack.id, &broken, &secrets).await;
        assert!(result.is_err());
        assert_eq!(shell.run("echo alive").await?, "alive");
        assert_eq!(status(&oci, &stack, "web").await?.restarts, 0);
        drop(shell);

        oci.stop_workload(300, stack.id, StopMode::Graceful, 20)
            .await?;
        assert_eq!(status(&oci, &stack, "web").await?.state, "stopped");
        assert!(get(18080).await.is_err());
        assert!(!oci.logs(300, stack.id, Some("web"), 5).await?.is_empty());
        oci.start_workload(300, stack.id).await?;
        wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        let mut shell = Shell::open(&oci, &stack, Some("db")).await?;
        // The volume is still there, and the task has run again.
        assert_eq!(shell.run("wc -l < /data/setup").await?, "2");
        drop(shell);
        assert!(oci.delete_workload(300, stack.id).await.is_err());
        oci.stop_workload(300, stack.id, StopMode::Force, 0).await?;
        oci.delete_workload(300, stack.id).await?;
        oci.delete_workload(300, stack.id).await?;
        assert_no_traces(&host, 300)
    })
}

#[test]
#[ignore = "needs root and Podman"]
fn isolated_stacks_are_cut_off() -> TestResult {
    run(async {
        let host = Host::new(16)?;
        let oci = host.daemon().await?;
        let compose = r#"
services:
  web: {image: "nginx:alpine", ports: ["18081:80"], restart: always, networks: [front, back]}
  peer: {image: "alpine:3.20", command: sleep 1000, init: true, cap_add: [NET_RAW], networks: [back], restart: always}
networks: {front: , back: {internal: true}}
"#;
        let stack = host.stack(310, compose);
        create(&oci, &stack, &StackSecrets::default()).await?;
        oci.start_workload(310, stack.id).await?;
        let mut shell = Shell::open_when_ready(&oci, &stack, Some("peer")).await?;
        shell
            .wait("wget -T 2 -qO- http://web | grep -c Welcome", |count| {
                count != "0"
            })
            .await?;
        wait_for_page(18081).await?;

        // The host has the first address of the network, which depends on the number of the stack.
        let answer = shell.run("ping -c1 -W1 10.17.54.1").await?;
        assert!(answer.contains("1 packets received"), "{answer}");

        oci.isolate_workload(310, stack.id).await?;
        assert_eq!(
            oci.runtime_state(310).await?,
            Some(WorkloadStatus::Isolated)
        );
        assert!(get(18081).await.is_err());
        let command = "ping -c1 -W1 10.17.54.1 2>&1; wget -T 1 -qO- http://web";
        let answer = shell.run(command).await?;
        assert!(!answer.contains("1 packets received"), "{answer}");
        assert!(!answer.contains("Welcome"), "{answer}");
        // What has ended stays that way, so that there is something to investigate.
        shell.type_only("kill -9 -1; kill 1\n").await?;
        wait_for(&oci, &stack, "peer", |peer| peer.state != "running").await?;
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_ne!(status(&oci, &stack, "peer").await?.state, "running");
        assert!(oci.start_workload(310, stack.id).await.is_err());
        let (config, secrets) = (config(&stack)?, StackSecrets::default());
        let deployed = oci.deploy_stack(310, stack.id, &config, &secrets).await;
        assert!(deployed.is_err());

        // It is still isolated for the next daemon.
        drop(oci);
        let oci = host.daemon().await?;
        oci.define_workload(&stack).await?;
        assert_eq!(
            oci.runtime_state(310).await?,
            Some(WorkloadStatus::Isolated)
        );
        assert!(get(18081).await.is_err());

        oci.unisolate_workload(310, stack.id).await?;
        assert_eq!(oci.runtime_state(310).await?, Some(WorkloadStatus::Stopped));
        oci.start_workload(310, stack.id).await?;
        wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        wait_for_page(18081).await?;
        oci.stop_workload(310, stack.id, StopMode::Force, 0).await?;
        oci.delete_workload(310, stack.id).await?;
        assert_no_traces(&host, 310)
    })
}

#[test]
#[ignore = "needs root and Podman"]
fn failures_are_visible_and_contained() -> TestResult {
    run(async {
        let host = Host::new(144)?;
        let oci = host.daemon().await?;
        let compose = r#"
services:
  crash: {image: "alpine:3.20", command: sh -c "echo oops; exit 3", restart: "on-failure:2"}
  typo: {image: "alpine:3.20", command: /bin/nothing}
  sick:
    image: alpine:3.20
    init: true
    command: sleep 1000
    ports: ["18082:80"]
    healthcheck: {test: "sleep 30", interval: 1s, timeout: 1s, retries: 2}
  never: {image: "alpine:3.20", command: sleep 1000, depends_on: {sick: {condition: service_healthy}}}
"#;
        let stack = host.stack(320, compose);
        create(&oci, &stack, &StackSecrets::default()).await?;
        oci.start_workload(320, stack.id).await?;
        let crash = wait_for(&oci, &stack, "crash", |crash| crash.state == "exited").await?;
        assert_eq!((crash.exit_code, crash.restarts), (Some(3), 2), "{crash:?}");
        let log = oci.logs(320, stack.id, Some("crash"), 100).await?;
        assert_eq!(log.matches("oops").count(), 3, "{log}");
        let typo = wait_for(&oci, &stack, "typo", |typo| typo.state == "exited").await?;
        let error = typo.error.unwrap_or_default();
        assert!(error.contains("/bin/nothing"), "{error}");
        let is_unhealthy = |sick: &ServiceStatus| sick.health.as_deref() == Some("unhealthy");
        wait_for(&oci, &stack, "sick", is_unhealthy).await?;
        assert_eq!(status(&oci, &stack, "never").await?.state, "waiting");
        // Checks that take too long do not pile up.
        let mut shell = Shell::open(&oci, &stack, Some("sick")).await?;
        let checks = shell.run("ps | grep -c '[s]leep 30'").await?;
        assert!(matches!(&*checks, "0" | "1"), "{checks}");
        drop(shell);

        // Ports and registries are checked before anything is created.
        for compose in [
            "services: {a: {image: 'alpine:3.20', ports: ['18082:1']}}",
            "services: {a: {image: 'alpine:3.20', ports: ['8006:1']}}",
            "services: {a: {image: 'ghcr.io/a/b'}}",
            "services: {a: {image: 'alpine:unknown'}}",
            "services: {a: {image: 'alpine:3.20', secrets: [x]}}\nsecrets: {x: {external: true}}",
        ] {
            let other = host.stack(321, compose);
            let result = create(&oci, &other, &StackSecrets::default()).await;
            println!("{compose}: {result:?}");
            assert!(result.is_err(), "{compose}");
            assert!(oci.start_workload(321, other.id).await.is_err());
            oci.delete_workload(321, other.id).await?;
            assert_no_traces(&host, 321)?;
        }
        oci.stop_workload(320, stack.id, StopMode::Graceful, 1)
            .await?;
        oci.delete_workload(320, stack.id).await?;
        assert_no_traces(&host, 320)
    })
}

#[test]
#[ignore = "needs root, Podman, and the internet"]
fn stacks_have_separate_networks() -> TestResult {
    run(async {
        // Not where a network of this size can start.
        let mut host = Host::new(8)?;
        assert!(host.daemon().await.is_err());
        host.network = 176;
        host.air_gapped = false;
        let oci = host.daemon().await?;
        let compose = r#"
services:
  web: {image: "nginx:alpine", ports: ["18083:80"]}
  open: {image: "alpine:3.20", command: sleep 1000, init: true, cap_add: [NET_RAW], networks: [default, inner]}
  shut: {image: "docker.io/library/alpine:3.20", command: sleep 1000, init: true, cap_add: [NET_RAW], networks: [inner]}
  alone: {image: "alpine:3.20", command: sleep 1000, init: true, networks: []}
  brief: {image: "alpine:3.20", command: "true", networks: [short]}
networks: {inner: {internal: true}, short: {}}
"#;
        let first = host.stack(330, compose);
        let second = host.stack(331, &compose.replace("18083", "18084"));
        for stack in [&first, &second] {
            create(&oci, stack, &StackSecrets::default()).await?;
            oci.start_workload(stack.vmid, stack.id).await?;
        }
        // Networks are taken down with their last service, which must not affect the others.
        for stack in [&first, &second] {
            wait_for(&oci, stack, "brief", |brief| brief.state == "exited").await?;
        }
        let mut open = Shell::open_when_ready(&oci, &first, Some("open")).await?;
        let mut shut = Shell::open_when_ready(&oci, &first, Some("shut")).await?;
        let mut alone = Shell::open_when_ready(&oci, &first, Some("alone")).await?;
        let mut other = Shell::open_when_ready(&oci, &second, Some("open")).await?;
        let outside = "wget -T 5 -qO- http://deb.debian.org >/dev/null && echo yes || echo no";
        open.wait(outside, |answer| answer.ends_with("yes")).await?;
        assert!(shut.run(outside).await?.ends_with("no"));
        assert_eq!(alone.run("ls --color=never /sys/class/net").await?, "lo");
        let answer = open.run("ping -c1 -W2 shut 2>&1").await?;
        assert!(answer.contains("1 packets received"), "{answer}");

        let addresses = other
            .run("ip -4 -o address | sed -n 's/.*inet \\(10[^/]*\\).*/\\1/p'")
            .await?;
        assert_eq!(addresses.lines().count(), 2, "{addresses}");
        for address in addresses.lines() {
            for shell in [&mut open, &mut shut] {
                let answer = shell.run(&format!("ping -c1 -W1 {address} 2>&1")).await?;
                assert!(
                    !answer.contains("1 packets received"),
                    "{address}: {answer}"
                );
            }
        }

        // Networks with the same name have nothing in common, not even when one of them goes.
        wait_for_page(18083).await?;
        wait_for_page(18084).await?;
        let published = "wget -T 3 -qO- http://$(ip route | awk '/default/ {print $3}'):18084";
        assert!(open.run(published).await?.contains("Welcome"));
        oci.stop_workload(331, second.id, StopMode::Graceful, 1)
            .await?;
        assert!(get(18084).await.is_err());
        wait_for_page(18083).await?;
        assert!(open.run("wget -qO- http://web").await?.contains("Welcome"));
        assert!(open.run(outside).await?.ends_with("yes"));

        // Networks can be changed later.
        let mut changed = config(&first)?;
        changed.compose = compose.replace("internal: true", "internal: false");
        oci.deploy_stack(330, first.id, &changed, &StackSecrets::default())
            .await?;
        let mut shut = Shell::open_when_ready(&oci, &first, Some("shut")).await?;
        shut.wait(outside, |answer| answer.ends_with("yes")).await?;
        oci.stop_workload(330, first.id, StopMode::Force, 0).await?;
        for stack in [&first, &second] {
            oci.delete_workload(stack.vmid, stack.id).await?;
            assert_no_traces(&host, stack.vmid)?;
        }
        Ok(())
    })
}

const COUNTER: &str = r#"
services:
  web:
    image: nginx:alpine
    ports: ["18090:80"]
    init: true
    entrypoint: ["sh", "-c", "echo start >> /data/log; exec sleep infinity"]
    volumes: ["data:/data"]
    networks: {front: {aliases: [www]}}
networks: {front: }
volumes: {data: }
"#;

#[test]
#[ignore = "needs root and Podman"]
fn stacks_move_between_hosts() -> TestResult {
    run(async {
        let host = Host::new(192)?;
        let from = host.daemon().await?;
        let mut stack = host.stack(340, COUNTER);
        if let Some(config) = &mut stack.stack {
            config.disk.encrypted = true;
        }
        create(&from, &stack, &StackSecrets::default()).await?;
        from.start_workload(340, stack.id).await?;
        wait_for(&from, &stack, "web", |web| web.state == "running").await?;
        let mut shell = Shell::open(&from, &stack, Some("web")).await?;
        let lookup = "getent hosts www";
        let is_found = |output: &str| output.starts_with("10.193.");
        shell.wait(lookup, is_found).await?;
        shell.run("touch /data/x; chown 101 /data/x; sync").await?;
        assert!(from.offer_migration(340, stack.id).await.is_err());
        from.stop_workload(340, stack.id, StopMode::Force, 5)
            .await?;

        // Podman remembers its directories.
        let elsewhere = Host::new(208)?;
        let offer = from.offer_migration(340, stack.id).await?;
        let refused = elsewhere.daemon().await?.accept_migration(&offer).await;
        assert!(refused.is_err_and(|err| err.to_string().contains("same directories")));

        // The other host has the same directories, but another disk.
        let pool = || PoolSpec::Directory(host.dir.path().join("pool2"));
        let to = Arc::new(host.daemon_with(pool()).await?);
        testing::hand_over(&from, &to, &stack).await?;
        let files = to.host_files(340, stack.id).await?;
        drop(from);
        drop(to);

        // The files are all that the host after that needs.
        std::fs::remove_dir_all(host.dir.path().join("state"))?;
        let to = host.daemon_with(pool()).await?;
        to.adopt_workload(&stack, &files).await?;
        to.start_workload(340, stack.id).await?;
        wait_for(&to, &stack, "web", |web| web.state == "running").await?;
        let mut shell = Shell::open(&to, &stack, Some("web")).await?;
        let seen = shell.run("cat /data/log; stat -c %u /data/x").await?;
        assert_eq!(seen, "start\nstart\n101");
        // Names are looked up by a program of the host.
        shell.wait(lookup, is_found).await?;
        // Nothing is created again.
        to.deploy_stack(340, stack.id, &config(&stack)?, &StackSecrets::default())
            .await?;
        assert_eq!(shell.run("wc -l < /data/log").await?, "2");
        to.stop_workload(340, stack.id, StopMode::Force, 5).await?;
        to.release_workload(&stack).await?;
        assert!(!host.dir.path().join("pool2").read_dir()?.any(|_| true));
        std::fs::remove_dir_all(host.dir.path().join("pool"))?;
        assert_no_traces(&host, 340)
    })
}

#[test]
#[ignore = "needs root and Podman"]
fn stacks_go_back_together_with_their_services() -> TestResult {
    run(async {
        let host = Host::new(224)?;
        let oci = host.daemon().await?;
        let stack = host.stack(350, &COUNTER.replace("18090", "18095"));
        let old = config(&stack)?;
        create(&oci, &stack, &StackSecrets::default()).await?;
        oci.start_workload(350, stack.id).await?;
        wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        let in_files = std::env::var("WHITER_TEST_POOL").is_err();
        if in_files {
            assert!(oci.take_snapshot(350, stack.id, "one").await.is_err());
            oci.stop_workload(350, stack.id, StopMode::Force, 5).await?;
        }
        let taken = oci.take_snapshot(350, stack.id, "one").await?;
        assert_eq!(taken.disks, ["rootfs"]);

        // Another service on another network takes the place of the first one.
        let new = StackConfig {
            compose: COUNTER
                .replace("18090", "18096")
                .replace("web:", "other:")
                .replace("front", "back"),
            ..old.clone()
        };
        oci.deploy_stack(350, stack.id, &new, &StackSecrets::default())
            .await?;
        if in_files {
            oci.start_workload(350, stack.id).await?;
        }
        wait_for(&oci, &stack, "other", |other| other.state == "running").await?;
        oci.stop_workload(350, stack.id, StopMode::Force, 5).await?;

        // The port of the old service must be free.
        let mut rival = host.stack(351, &COUNTER.replace("18090", "18095"));
        rival.name = "rival".to_owned();
        create(&oci, &rival, &StackSecrets::default()).await?;
        let back = || oci.restore_snapshot(350, stack.id, "one", &taken.disks, Some(&old));
        let refused = back().await;
        assert!(refused.is_err_and(|err| err.to_string().contains("18095")));
        oci.delete_workload(351, rival.id).await?;

        back().await?;
        oci.start_workload(350, stack.id).await?;
        wait_for(&oci, &stack, "web", |web| web.state == "running").await?;
        assert!(status(&oci, &stack, "other").await.is_err());
        let mut shell = Shell::open(&oci, &stack, Some("web")).await?;
        shell
            .wait("getent hosts www", |output| output.starts_with("10.2"))
            .await?;
        let starts = shell.run("sort -u /data/log").await?;
        assert_eq!(starts, "start");
        oci.stop_workload(350, stack.id, StopMode::Force, 5).await?;
        oci.delete_workload(350, stack.id).await?;
        assert_no_traces(&host, 350)
    })
}
