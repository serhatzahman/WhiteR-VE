//! Runs real containers. Needs root, LXC, a bridge with DHCP, and templates:
//!
//! ```text
//! WHITER_TEST_TEMPLATES=/root/templates WHITER_TEST_BRIDGE=lxcbr0 \
//!     cargo test -p whiter-lxc --test real_container -- --ignored
//! ```
//!
//! `/root/templates` has to contain `alpine.tar.xz`, `debian.tar.zst`, `ubuntu.tar.xz`, a damaged
//! `broken.tar.gz`, and `alpine-tailscale.tar` with a stand-in for the `tailscale` program.
//!
//! `WHITER_TEST_USB` is the vendor and product of a USB device that is plugged into the host,
//! such as `0627:0001`, for the test that hands one to a container.

#![cfg(target_os = "linux")]

#[path = "../../whiter-container/testing/mod.rs"]
mod testing;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use uuid::Uuid;
use whiter_container::disk::Disks;
use whiter_container::user_ids::UserIds;
use whiter_core::{
    CloneSource, ContainerConfig, ContainerNic, CoreError, CoreResult, GuestProvisioning,
    HypervisorBackend, MemorySpec, MemoryUnit, RootDisk, SnapshotContent, StaticNetwork, StopMode,
    TailscaleJoin, TerminalInput, TerminalRequest, UsbPassthrough, WindowsSetup, Workload,
    WorkloadKind, WorkloadStatus, generate_mac,
};
use whiter_lxc::usb::{NODES, SYSFS, device_files};
use whiter_lxc::{LxcBackend, LxcConfig};
use whiter_net::AllowedBridges;
use whiter_storage::PoolSpec;
use zeroize::Zeroizing;

use testing::{Keys, Shell, TestResult, WAIT, run};

const SSH_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGJyb2tlbiBrZXkgZm9yIHRlc3RzIG9ubHkh test";

struct Host {
    dir: tempfile::TempDir,
    keys: Arc<Keys>,
    bridge: String,
    templates: PathBuf,
}

impl Host {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::Builder::new()
            .prefix("wt")
            .tempdir_in("/var/tmp")?;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o711))?;
        Ok(Self {
            dir,
            keys: Arc::default(),
            bridge: std::env::var("WHITER_TEST_BRIDGE").unwrap_or("lxcbr0".to_owned()),
            templates: std::env::var("WHITER_TEST_TEMPLATES")
                .unwrap_or("/root/templates".to_owned())
                .into(),
        })
    }

    /// `WHITER_TEST_POOL` may name another kind, such as `zfs:tank/test`.
    fn pool(&self) -> CoreResult<PoolSpec> {
        match std::env::var("WHITER_TEST_POOL") {
            Ok(pool) => pool.parse(),
            Err(_) => Ok(PoolSpec::Directory(self.dir.path().join("pool"))),
        }
    }

    /// A daemon that has just been started on this host.
    async fn daemon(&self) -> CoreResult<LxcBackend> {
        let path = |name: &str| self.dir.path().join(name);
        let pools = BTreeMap::from([("fast".to_owned(), self.pool()?)]);
        let disks = Disks::open(
            &pools,
            self.keys.clone(),
            Path::new("qemu-img"),
            Path::new("qemu-nbd"),
        );
        let user_ids = Arc::new(UserIds::new(vec![path("state")]));
        let config = LxcConfig {
            state_dir: path("state"),
            runtime_dir: path("run"),
            template_dir: self.templates.clone(),
            bridges: Arc::new(AllowedBridges::new([self.bridge.clone()])),
        };
        LxcBackend::new(config, Arc::new(disks.await?), user_ids).await
    }

    fn container(&self, vmid: u32, template: &str) -> Workload {
        Workload {
            id: Uuid::new_v4(),
            vmid,
            project_id: "test".to_owned(),
            name: format!("ct.{vmid}"),
            kind: WorkloadKind::LxcCt,
            status: WorkloadStatus::Stopped,
            node: "node".to_owned(),
            vcpus: 1,
            memory: MemorySpec {
                value: 256,
                unit: MemoryUnit::Mb,
            },
            ip_address: None,
            tailscale_dns: None,
            shielded_vtpm: false,
            vm: None,
            container: Some(ContainerConfig {
                template: template.to_owned(),
                disk: RootDisk {
                    size_gib: 4,
                    pool: "fast".to_owned(),
                    encrypted: false,
                },
                nics: vec![ContainerNic {
                    id: "net0".to_owned(),
                    mac: generate_mac(),
                    bridge: self.bridge.clone(),
                    vlan: None,
                    address: None,
                }],
                nesting: true,
                tun: false,
                usb_devices: Vec::new(),
            }),
            stack: None,
            network_policy: Default::default(),
            cpu_control: Default::default(),
            migration: None,
            labels: Default::default(),
            revision: 1,
        }
    }
}

impl Drop for Host {
    /// Ends what a failed test leaves running.
    fn drop(&mut self) {
        for entry in std::fs::read_dir(self.dir.path().join("run"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let (name, runtime) = (entry.file_name(), entry.path());
            let lxc_path = runtime.join("lxc");
            let mut stop = Command::new("lxc-stop");
            let _ = stop.arg("-kn").arg(&name).arg("-P").arg(lxc_path).output();
            let _ = Command::new("umount").arg(runtime.join("disk")).output();
            // Ends the connection of this server only.
            if let Ok(pid) = std::fs::read_to_string(runtime.join("nbd.pid")) {
                let _ = Command::new("kill").arg(pid.trim()).output();
            }
        }
    }
}

fn provisioning() -> GuestProvisioning {
    GuestProvisioning {
        admin_user: "root".to_owned(),
        admin_password: Some(Zeroizing::new("correct horse".to_owned())),
        ssh_authorized_keys: vec![SSH_KEY.to_owned()],
        network: None,
        tailscale: None,
        windows: WindowsSetup::default(),
    }
}

async fn create(
    lxc: &LxcBackend,
    workload: &Workload,
    guest: &GuestProvisioning,
) -> CoreResult<()> {
    lxc.define_workload(workload).await?;
    lxc.provision_workload(workload.vmid, workload.id, Some(guest))
        .await
}

async fn wait_for_state(lxc: &LxcBackend, vmid: u32, state: WorkloadStatus) -> TestResult {
    let started = Instant::now();
    while lxc.runtime_state(vmid).await? != Some(state) {
        if started.elapsed() > WAIT {
            return Err(format!("still {:?}", lxc.runtime_state(vmid).await?).into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

/// Nothing of a workload may be left on the host.
fn assert_no_traces(host: &Host, vmid: u32) -> TestResult {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
    let needle = format!("{}/run/{vmid}-", host.dir.path().display());
    assert!(!mounts.contains(&needle), "{mounts}");
    assert!(!Path::new(&format!("/sys/fs/cgroup/whiter/{vmid}")).exists());
    assert!(!Path::new(&format!("/sys/class/net/wt{vmid:x}n0")).exists());
    let dirs = ["state", "run", "pool"].map(|name| host.dir.path().join(name));
    for dir in dirs.iter().filter(|dir| dir.exists()) {
        for entry in std::fs::read_dir(dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(&format!("{vmid}-")), "{name}");
        }
    }
    let servers = Command::new("pgrep").args(["-af", "qemu-nbd"]).output()?;
    let servers = String::from_utf8_lossy(&servers.stdout).into_owned();
    assert!(!servers.contains(&needle), "{servers}");
    Ok(())
}

#[test]
#[ignore = "needs root and LXC"]
fn containers_live_through_their_whole_life() -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let mut ct = host.container(200, "alpine.tar.xz");
        if let Some(config) = &mut ct.container {
            config.disk.encrypted = true;
        }
        create(&lxc, &ct, &provisioning()).await?;
        assert!(lxc.provision_workload(200, ct.id, None).await.is_err());
        assert_eq!(lxc.runtime_state(200).await?, Some(WorkloadStatus::Stopped));
        lxc.start_workload(200, ct.id).await?;
        assert!(lxc.start_workload(200, ct.id).await.is_err());
        assert_eq!(lxc.list_running().await?, [200]);

        let mut shell = Shell::open(&lxc, &ct, None).await?;
        assert_eq!(
            shell.run("id -u; hostname; stty size").await?,
            "0\nct-200\n50 200"
        );
        let map = shell.run("cat /proc/self/uid_map").await?;
        let first = (1_000_000_000 + 200 * 65_536).to_string();
        assert!(map.contains(&first) && map.contains("65536"), "{map}");
        assert_eq!(shell.run("cat /root/.ssh/authorized_keys").await?, SSH_KEY);
        assert!(shell.run("grep ^root: /etc/shadow").await?.contains(":$"));
        // Only through lxcfs does a container see its own memory.
        let memory = shell
            .run("awk '/MemTotal/ {print $2}' /proc/meminfo")
            .await?;
        assert_eq!(memory, "262144");
        // The host is out of reach.
        assert!(
            shell
                .run("mknod /tmp/x b 8 0")
                .await?
                .contains("not permitted")
        );

        let address = shell
            .wait("ip -4 -o address show eth0", |text| text.contains("inet "))
            .await?;
        let interfaces = lxc.guest_interfaces(200, ct.id).await?;
        let eth0 = interfaces.iter().find(|i| i.name == "eth0").ok_or("eth0")?;
        let seen = eth0.addresses.first().ok_or("no address")?;
        assert!(address.contains(seen.as_str()), "{address} {seen}");

        // Memory beyond the limit is not available.
        let killed = shell
            .run("tail -c 400M /dev/zero | wc -c; echo rc$?")
            .await?;
        assert!(!killed.contains("419430400"), "{killed}");
        assert!(lxc.workload_usage(200, ct.id).await?.memory_bytes > 0);
        lxc.set_limits(200, ct.id, 2, 512).await?;
        let cgroup = Path::new("/sys/fs/cgroup/whiter/200");
        let limit = std::fs::read_to_string(cgroup.join("memory.max"))?;
        assert_eq!(limit.trim(), "536870912");
        let limit = std::fs::read_to_string(cgroup.join("cpu.max"))?;
        assert_eq!(limit.trim(), "200000 100000");

        shell.run("echo kept > /root/data; sync").await?;
        let usage = lxc.workload_usage(200, ct.id).await?;
        let moved = usage.traffic;
        assert!(moved.disk_read > 0 && moved.disk_written > 0, "{usage:?}");
        assert!(moved.net_sent > 0 && moved.net_received > 0, "{usage:?}");
        lxc.stop_workload(200, ct.id, StopMode::Graceful, 30)
            .await?;
        assert_eq!(lxc.runtime_state(200).await?, Some(WorkloadStatus::Stopped));
        assert!(
            lxc.open_terminal(
                200,
                ct.id,
                &TerminalRequest {
                    service: None,
                    cols: 80,
                    rows: 24
                }
            )
            .await
            .is_err()
        );

        // Containers survive the daemon.
        lxc.start_workload(200, ct.id).await?;
        drop(lxc);
        let lxc = host.daemon().await?;
        lxc.define_workload(&ct).await?;
        assert_eq!(lxc.runtime_state(200).await?, Some(WorkloadStatus::Running));
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        assert_eq!(shell.run("cat /root/data").await?, "kept");
        assert!(!lxc.logs(200, ct.id, None, 5).await?.is_empty());

        // One that shuts itself down is cleaned up by the next check.
        shell
            .session
            .input
            .send(TerminalInput::Data(b"poweroff\n".to_vec()))
            .await?;
        wait_for_state(&lxc, 200, WorkloadStatus::Stopped).await?;
        lxc.define_workload(&ct).await?;
        assert!(!cgroup.exists());

        lxc.delete_workload(200, ct.id).await?;
        lxc.delete_workload(200, ct.id).await?;
        assert_eq!(lxc.runtime_state(200).await?, None);
        assert_no_traces(&host, 200)
    })
}

#[test]
#[ignore = "needs root, LXC, and a USB device"]
fn usb_devices_of_the_host_work_in_the_container() -> TestResult {
    run(async {
        let wanted = std::env::var("WHITER_TEST_USB").map_err(|_| "WHITER_TEST_USB is not set")?;
        let (vendor, product) = wanted.split_once(':').ok_or("vendor:product")?;
        let usb = UsbPassthrough {
            id: "usb0".to_owned(),
            vendor_id: u16::from_str_radix(vendor, 16)?,
            product_id: u16::from_str_radix(product, 16)?,
        };
        let files = device_files(Path::new(SYSFS), &usb)?;
        let own_nodes = || -> Result<usize, std::io::Error> {
            let Ok(entries) = std::fs::read_dir(NODES) else {
                return Ok(0);
            };
            let names = entries.flatten().map(|entry| entry.file_name());
            Ok(names
                .filter(|name| name.to_string_lossy().starts_with("206-"))
                .count())
        };

        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let ct = host.container(206, "alpine.tar.xz");
        create(&lxc, &ct, &provisioning()).await?;
        lxc.set_usb_devices(206, ct.id, std::slice::from_ref(&usb))
            .await?;
        lxc.start_workload(206, ct.id).await?;
        // A running container keeps what it has.
        assert!(matches!(
            lxc.set_usb_devices(206, ct.id, &[]).await,
            Err(CoreError::Conflict(_))
        ));
        assert_eq!(own_nodes()?, 1);

        let mut shell = Shell::open(&lxc, &ct, None).await?;
        for file in &files {
            // They belong to the root of the container, with the numbers of the host.
            let listed = shell.run(&format!("ls -ln /dev/{}", file.name)).await?;
            let fields: Vec<&str> = listed.split_whitespace().collect();
            assert_eq!(fields.first(), Some(&"crw-rw----"), "{listed}");
            assert_eq!(fields.get(2..4), Some(&["0", "0"][..]), "{listed}");
            let numbers = format!("{}, {}", file.major, file.minor);
            let squeezed = fields.get(4..6).map(|pair| pair.join(" "));
            assert_eq!(squeezed.as_deref(), Some(numbers.as_str()), "{listed}");
        }
        // The device answers: its description begins with 18 bytes that name vendor and product.
        let device = files.iter().find(|file| file.name.starts_with("bus/usb/"));
        let device = device.ok_or("the device itself is not among its files")?;
        let read = format!(
            "head -c 18 /dev/{} | hexdump -v -e '1/1 \"%02x\"'",
            device.name
        );
        let description = shell.run(&read).await?;
        let [vendor_low, vendor_high] = usb.vendor_id.to_le_bytes();
        let [product_low, product_high] = usb.product_id.to_le_bytes();
        let ids = format!("{vendor_low:02x}{vendor_high:02x}{product_low:02x}{product_high:02x}");
        assert_eq!(description.get(16..24), Some(ids.as_str()), "{description}");
        // Other devices of the host stay out of reach.
        let others = shell.run("ls /dev/bus/usb/*/* | wc -l").await?;
        assert_eq!(others, "1");

        lxc.stop_workload(206, ct.id, StopMode::Force, 10).await?;
        assert_eq!(own_nodes()?, 0, "the nodes go with the container");

        // A device that is not plugged in keeps the container from starting, and it says so.
        let absent = UsbPassthrough {
            id: "usb1".to_owned(),
            vendor_id: 0xfff0,
            product_id: 0xfff1,
        };
        lxc.set_usb_devices(206, ct.id, &[usb.clone(), absent])
            .await?;
        let refused = lxc.start_workload(206, ct.id).await;
        assert!(
            matches!(&refused, Err(CoreError::Conflict(text)) if text.contains("fff0:fff1")),
            "{refused:?}"
        );
        assert_eq!(lxc.runtime_state(206).await?, Some(WorkloadStatus::Stopped));
        assert_eq!(own_nodes()?, 0);

        // Without devices it is an ordinary container again.
        lxc.set_usb_devices(206, ct.id, &[]).await?;
        lxc.start_workload(206, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        let gone = shell.run("ls /dev/bus 2>&1 | wc -l").await?;
        assert_eq!(gone, "1");
        lxc.stop_workload(206, ct.id, StopMode::Force, 10).await?;
        lxc.delete_workload(206, ct.id).await?;
        assert_no_traces(&host, 206)
    })
}

#[test]
#[ignore = "needs root and LXC"]
fn containers_move_between_hosts() -> TestResult {
    run(async {
        let a = Host::new()?;
        let mut b = Host::new()?;
        b.keys = Arc::clone(&a.keys);
        let (from, to) = (a.daemon().await?, Arc::new(b.daemon().await?));
        // The other host has given the range of user ids away already.
        let other = b.container(220 + 4096, "alpine.tar.xz");
        create(&to, &other, &provisioning()).await?;
        to.delete_workload(other.vmid, other.id).await?;
        let taken = b.dir.path().join("state").join("other");
        std::fs::create_dir(&taken)?;
        std::fs::write(taken.join("slot"), "220")?;

        let mut ct = a.container(220, "alpine.tar.xz");
        if let Some(config) = &mut ct.container {
            config.disk.encrypted = true;
        }
        create(&from, &ct, &provisioning()).await?;
        from.start_workload(220, ct.id).await?;
        let mut shell = Shell::open(&from, &ct, None).await?;
        let user =
            "adduser -D -u 1000 me; su me -c 'echo mine > ~/data'; sync; stat -c %u ~me/data";
        assert_eq!(shell.run(user).await?, "1000");
        assert!(from.offer_migration(220, ct.id).await.is_err());
        from.stop_workload(220, ct.id, StopMode::Graceful, 30)
            .await?;

        testing::hand_over(&from, &to, &ct).await?;
        from.release_workload(&ct).await?;
        from.release_workload(&ct).await?;
        assert_no_traces(&a, 220)?;
        to.start_workload(220, ct.id).await?;
        let mut shell = Shell::open(&*to, &ct, None).await?;
        let seen = shell.run("cat ~me/data; stat -c %u ~me/data").await?;
        assert_eq!(seen, "mine\n1000");
        // Its password and network have not been set up a second time.
        assert!(shell.run("grep ^root: /etc/shadow").await?.contains(":$"));
        let map = shell.run("cat /proc/self/uid_map").await?;
        assert!(
            !map.contains(&(1_000_000_000 + 220 * 65_536).to_string()),
            "{map}"
        );
        assert!(to.begin_export(220, ct.id).await.is_err());
        shell.run("echo more >> ~me/data; sync").await?;
        to.stop_workload(220, ct.id, StopMode::Force, 5).await?;

        // A copy goes back, and both have the container afterwards.
        testing::copy(&*to, &from, &ct).await?;
        assert_eq!(to.traces().await?, [(220, ct.id)]);
        from.start_workload(220, ct.id).await?;
        let mut shell = Shell::open(&from, &ct, None).await?;
        let seen = shell.run("cat ~me/data; stat -c %u ~me/data").await?;
        assert_eq!(seen, "mine\nmore\n1000");
        from.stop_workload(220, ct.id, StopMode::Force, 5).await?;
        from.release_workload(&ct).await?;
        assert_no_traces(&a, 220)?;

        to.release_workload(&ct).await?;
        assert!(!b.dir.path().join("pool").read_dir()?.any(|_| true));
        assert_no_traces(&b, 220)
    })
}

#[test]
#[ignore = "needs root and LXC"]
fn isolated_containers_cannot_reconnect_by_rebooting() -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let ct = host.container(210, "alpine.tar.xz");
        create(&lxc, &ct, &provisioning()).await?;
        lxc.start_workload(210, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        assert_eq!(shell.run("cat /sys/class/net/eth0/carrier").await?, "1");

        lxc.isolate_workload(210, ct.id).await?;
        assert_eq!(shell.run("cat /sys/class/net/eth0/carrier").await?, "0");
        assert_eq!(
            lxc.runtime_state(210).await?,
            Some(WorkloadStatus::Isolated)
        );
        assert!(lxc.start_workload(210, ct.id).await.is_err());
        shell
            .session
            .input
            .send(TerminalInput::Data(b"reboot\n".to_vec()))
            .await?;
        let started = Instant::now();
        while Path::new("/sys/class/net/wtd2n0").exists() {
            assert!(started.elapsed() < WAIT, "the container is still there");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!Path::new("/sys/class/net/wtd2n0").exists());
        assert_eq!(
            lxc.runtime_state(210).await?,
            Some(WorkloadStatus::Isolated)
        );

        lxc.unisolate_workload(210, ct.id).await?;
        lxc.start_workload(210, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        assert_eq!(shell.run("cat /sys/class/net/eth0/carrier").await?, "1");
        // Without isolation, rebooting works.
        shell
            .session
            .input
            .send(TerminalInput::Data(b"reboot\n".to_vec()))
            .await?;
        while shell.session.output.recv().await.is_some() {}
        wait_for_state(&lxc, 210, WorkloadStatus::Running).await?;
        lxc.stop_workload(210, ct.id, StopMode::Force, 10).await?;
        lxc.delete_workload(210, ct.id).await?;
        assert_no_traces(&host, 210)
    })
}

/// Boots a template with a fixed and with a dynamic address.
fn distribution(vmid: u32, template: &str, memory: u64) -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let mut keys = Vec::new();
        // Another one in each test, because they may run at the same time.
        let fixed = format!("10.0.3.{vmid}");
        for (vmid, address) in [(vmid, None), (vmid + 1, Some(fixed.parse()?))] {
            let mut ct = host.container(vmid, template);
            ct.memory = MemorySpec::new(memory, MemoryUnit::Mb)?;
            for nic in ct.container.iter_mut().flat_map(|config| &mut config.nics) {
                nic.address = address.map(|address| StaticNetwork {
                    address,
                    prefix_len: 24,
                    gateway: Some([10, 0, 3, 1].into()),
                    nameservers: vec![[10, 0, 3, 1].into()],
                });
            }
            create(&lxc, &ct, &provisioning()).await?;
            lxc.start_workload(vmid, ct.id).await?;
            let mut shell = Shell::open(&lxc, &ct, None).await?;
            let state = shell
                .wait("systemctl is-system-running", |state| {
                    ["running", "degraded"].contains(&state)
                })
                .await?;
            let failed = shell
                .run("systemctl --failed --no-pager --plain --no-legend")
                .await?;
            println!("{template}: {state} {failed}");
            assert!(
                state == "running" || template.starts_with("ubuntu"),
                "{failed}"
            );
            let addresses = shell
                .wait("ip -c=never -4 -o address show eth0", |text| {
                    text.contains("inet ")
                })
                .await?;
            assert_eq!(addresses.lines().count(), 1, "{addresses}");
            assert_eq!(
                addresses.contains(&format!("{fixed}/24")),
                address.is_some(),
                "{addresses}"
            );
            shell
                .wait(
                    "getent hosts deb.debian.org >/dev/null && echo ok",
                    |text| text == "ok",
                )
                .await?;
            assert_eq!(shell.run("hostname").await?, format!("ct-{vmid}"));
            keys.push(shell.run("cat /etc/ssh/ssh_host_*.pub").await?);
            lxc.stop_workload(vmid, ct.id, StopMode::Graceful, 60)
                .await?;
            lxc.delete_workload(vmid, ct.id).await?;
            assert_no_traces(&host, vmid)?;
        }
        // Never those that everybody can find in the template.
        assert!(
            keys.iter().all(|keys| keys.lines().count() == 1),
            "{keys:?}"
        );
        assert_ne!(keys.first(), keys.last());
        Ok(())
    })
}

#[test]
#[ignore = "needs root and LXC"]
fn debian_configures_its_network() -> TestResult {
    distribution(220, "debian.tar.zst", 512)
}

#[test]
#[ignore = "needs root and LXC"]
fn ubuntu_configures_its_network() -> TestResult {
    distribution(230, "ubuntu.tar.xz", 1024)
}

#[test]
#[ignore = "needs root and LXC"]
fn unusable_definitions_leave_nothing_behind() -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        type Change = fn(&mut ContainerConfig);
        let changes: [(&str, Change); 4] = [
            ("template", |c| c.template = "missing.tar".to_owned()),
            ("bridge", |c| {
                c.nics.iter_mut().for_each(|n| n.bridge = "eth0".to_owned())
            }),
            ("pool", |c| c.disk.pool = "none".to_owned()),
            ("archive", |c| c.template = "broken.tar.gz".to_owned()),
        ];
        for (name, change) in changes {
            let mut ct = host.container(240, "alpine.tar.xz");
            ct.container.iter_mut().for_each(change);
            let result = create(&lxc, &ct, &provisioning()).await;
            assert!(
                matches!(result, Err(CoreError::Validation(_))),
                "{name}: {result:?}"
            );
            assert!(lxc.start_workload(240, ct.id).await.is_err());
            lxc.delete_workload(240, ct.id).await?;
            assert_no_traces(&host, 240)?;
        }
        Ok(())
    })
}

/// The real client needs an account, so a stand-in checks how it is called.
#[test]
#[ignore = "needs root and LXC"]
fn containers_join_a_tailnet_on_their_first_start() -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let mut ct = host.container(250, "alpine-tailscale.tar");
        ct.container.iter_mut().for_each(|config| config.tun = true);
        let mut guest = provisioning();
        guest.tailscale = Some(TailscaleJoin {
            auth_key: Zeroizing::new("tskey-auth-abc123".to_owned()),
            login_server: Some("https://headscale.example.com".to_owned()),
        });
        create(&lxc, &ct, &guest).await?;
        lxc.start_workload(250, ct.id).await?;
        let started = Instant::now();
        let name = loop {
            if let Some(name) = lxc.tailscale_name(250).await? {
                break name;
            }
            assert!(started.elapsed() < WAIT, "never joined");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(name, "ct-250.tail1.ts.net");
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        let call = shell.run("cat /tmp/tailscale-up").await?;
        assert!(call.contains("--hostname=ct-250"), "{call}");
        assert!(
            call.contains("--login-server=https://headscale.example.com"),
            "{call}"
        );
        assert!(
            call.contains("tskey-auth-abc123") && call.contains("mode 600"),
            "{call}"
        );
        assert!(
            shell
                .run("ls /run/whiter-tailscale.key")
                .await?
                .contains("No such file")
        );
        assert!(
            shell
                .run("head -c0 /dev/net/tun; ls -l /dev/net/tun")
                .await?
                .contains("10, 200")
        );
        // The key is gone from the host, too.
        let state = host.dir.path().join(format!("state/250-{}", ct.id));
        assert!(!state.join("first-boot.json").exists());
        lxc.stop_workload(250, ct.id, StopMode::Force, 10).await?;
        lxc.delete_workload(250, ct.id).await?;
        assert_no_traces(&host, 250)
    })
}

#[test]
#[ignore = "needs root and LXC"]
fn containers_go_back_to_a_snapshot() -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let mut ct = host.container(230, "alpine.tar.xz");
        if let Some(config) = &mut ct.container {
            config.disk.encrypted = true;
        }
        create(&lxc, &ct, &provisioning()).await?;
        lxc.start_workload(230, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        // Not written to the disk yet, which a snapshot has to take care of.
        shell.run("echo one > /root/data").await?;
        let taken = lxc.take_snapshot(230, ct.id, "one").await;
        if matches!(host.pool()?, PoolSpec::Directory(_)) {
            assert!(matches!(taken, Err(CoreError::Conflict(_))), "{taken:?}");
            shell.run("sync").await?;
            lxc.stop_workload(230, ct.id, StopMode::Force, 5).await?;
            let taken = lxc.take_snapshot(230, ct.id, "one").await?;
            assert_eq!(taken.content, SnapshotContent::Stopped);
            lxc.start_workload(230, ct.id).await?;
        } else {
            assert_eq!(taken?.content, SnapshotContent::FileSystems);
        }
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        shell.run("echo two > /root/data; sync").await?;
        let refused = lxc.restore_snapshot(230, ct.id, "one", &[], None).await;
        assert!(matches!(refused, Err(CoreError::Conflict(_))));
        lxc.stop_workload(230, ct.id, StopMode::Force, 5).await?;
        lxc.restore_snapshot(230, ct.id, "one", &[], None).await?;
        lxc.start_workload(230, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        assert_eq!(shell.run("cat /root/data").await?, "one");
        lxc.stop_workload(230, ct.id, StopMode::Force, 5).await?;
        lxc.delete_snapshot(230, ct.id, "one").await?;
        lxc.delete_snapshot(230, ct.id, "one").await?;
        lxc.take_snapshot(230, ct.id, "last").await?;
        lxc.delete_workload(230, ct.id).await?;
        assert_no_traces(&host, 230)
    })
}

#[test]
#[ignore = "needs root and LXC"]
fn containers_grow_and_multiply() -> TestResult {
    run(async {
        let host = Host::new()?;
        let lxc = host.daemon().await?;
        let ct = host.container(240, "alpine.tar.xz");
        create(&lxc, &ct, &provisioning()).await?;
        lxc.start_workload(240, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        let prepare = "echo one > /root/data; adduser -D ann; echo hi > /home/ann/note; \
                       chown ann /home/ann/note; sync";
        shell.run(prepare).await?;
        let identity = "cat /etc/machine-id /etc/ssh/ssh_host_*_key.pub 2>/dev/null | sort";
        let original = shell.run(identity).await?;
        let refused = lxc.grow_disk(240, ct.id, "rootfs", 6).await;
        assert!(
            matches!(refused, Err(CoreError::Conflict(_))),
            "{refused:?}"
        );
        lxc.stop_workload(240, ct.id, StopMode::Force, 5).await?;
        lxc.take_snapshot(240, ct.id, "one").await?;
        assert!(lxc.grow_disk(240, ct.id, "disk0", 6).await.is_err());
        lxc.grow_disk(240, ct.id, "rootfs", 6).await?;
        lxc.grow_disk(240, ct.id, "rootfs", 6).await?;
        lxc.start_workload(240, ct.id).await?;
        let mut shell = Shell::open(&lxc, &ct, None).await?;
        let size = "df -m / | awk 'END {print ($2 > 5000)}'";
        assert_eq!(shell.run(size).await?, "1");
        shell.run("echo two > /root/data; sync").await?;

        // From the snapshot while the original runs, and from the container itself.
        let clone = async |vmid: u32, snapshot: Option<&str>| -> CoreResult<Workload> {
            let mut copy = host.container(vmid, "alpine.tar.xz");
            if let Some(config) = &mut copy.container {
                config.disk.size_gib = 6;
                config.disk.encrypted = true;
            }
            let source = CloneSource {
                vmid: 240,
                workload_id: ct.id,
                snapshot: snapshot.map(str::to_owned),
            };
            lxc.define_workload(&copy).await?;
            lxc.clone_workload(vmid, copy.id, &source, None).await?;
            Ok(copy)
        };
        let old = clone(241, Some("one")).await?;
        lxc.stop_workload(240, ct.id, StopMode::Force, 5).await?;
        let new = clone(242, None).await?;
        lxc.start_workload(240, ct.id).await?;
        for (copy, content) in [(&old, "one"), (&new, "two")] {
            lxc.start_workload(copy.vmid, copy.id).await?;
            let mut shell = Shell::open(&lxc, copy, None).await?;
            assert_eq!(shell.run("cat /root/data").await?, content);
            assert_eq!(shell.run("hostname").await?, format!("ct-{}", copy.vmid));
            assert_eq!(
                shell.run("stat -c %U /home/ann/note /root").await?,
                "ann\nroot"
            );
            assert_eq!(shell.run(size).await?, "1");
            let copied = shell.run(identity).await?;
            let shared = copied.lines().find(|line| original.contains(*line));
            assert_eq!(shared, None, "{original}\n{copied}");
        }
        for workload in [&ct, &old, &new] {
            lxc.stop_workload(workload.vmid, workload.id, StopMode::Force, 5)
                .await?;
            lxc.delete_workload(workload.vmid, workload.id).await?;
            assert_no_traces(&host, workload.vmid)?;
        }
        Ok(())
    })
}
