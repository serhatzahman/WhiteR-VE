//! Boots real virtual machines. Needs KVM, QEMU, swtpm, OVMF, and a CirrOS disk image:
//!
//! ```text
//! WHITER_TEST_IMAGE=/path/cirros-0.6.2-x86_64-disk.img cargo test -p whiter-kvm -- --ignored
//! ```
//!
//! The network test needs bridges, which an unprivileged network namespace can provide:
//!
//! ```text
//! unshare -Urnm sh -c 'mount -t sysfs sysfs /sys
//!     ip link add wtest0 up type bridge vlan_filtering 1
//!     ip link add wtest1 up type bridge
//!     cargo test -p whiter-kvm -- --ignored bridge'
//! ```
//!
//! `WHITER_TEST_POOLS` adds storage pools such as `zfs:tank/test,lvmthin:vg0/thin,rbd:vms` to the
//! two directories every test has. Their content is removed again.
//!
//! `WHITER_TEST_BOOT_SECS` allows guests more time to boot, for example inside another VM.
//!
//! `WHITER_TEST_AGENT` is a statically linked `whiter-guest-agent` for the guest agent test.
//! `WHITER_TEST_BIN_DIR` and `WHITER_TEST_FIRMWARE_DIR` select programs and firmware outside the
//! usual places.
//!
//! The shared folder test needs a guest that knows virtiofs, which CirrOS does not:
//! `WHITER_TEST_CLOUD_IMAGE` is a cloud image of Debian or Ubuntu, and `WHITER_TEST_VIRTIOFSD`
//! the file server, if it is not `/usr/libexec/virtiofsd`.
#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::try_join3;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use uuid::Uuid;
use whiter_core::{
    BoxedStream, CoreError, CoreResult, DiskBus, DiskMoveStart, DiskSource, DiskSpec,
    DynamicMemory, Firmware, FolderDevice, GuestProvisioning, HypervisorBackend, ImageFormat,
    ImportedImage, MemorySpec, MemoryUnit, NicModel, NicNetwork, NicSpec, RescueBootSpec, StopMode,
    VmConfig, VmDevice, WindowsSetup, Workload, WorkloadKeys, WorkloadKind, WorkloadStatus,
    generate_mac,
};
use whiter_kvm::iso::{self, IsoFile};
use whiter_kvm::{KvmBackend, KvmConfig};
use whiter_net::AllowedBridges;
use whiter_storage::PoolSpec;
use zeroize::Zeroizing;

#[path = "real_vm/growth.rs"]
mod growth;
#[path = "real_vm/moves.rs"]
mod moves;
#[path = "real_vm/screen.rs"]
mod screen;
#[path = "real_vm/snapshots.rs"]
mod snapshots;

type TestError = Box<dyn std::error::Error>;
type TestResult = Result<(), TestError>;

/// Bridges expected by the network test, the first one with `vlan_filtering`.
const BRIDGE: &str = "wtest0";
const PLAIN_BRIDGE: &str = "wtest1";

/// Longest boot of a guest. Nested virtualization needs several times the default of 30 seconds.
fn boot_timeout() -> Duration {
    let configured = std::env::var("WHITER_TEST_BOOT_SECS").ok();
    let seconds = configured.and_then(|text| text.parse().ok());
    Duration::from_secs(seconds.unwrap_or(30))
}

#[derive(Default)]
struct MemoryKeys(Mutex<HashMap<Uuid, String>>);

impl WorkloadKeys for MemoryKeys {
    fn create_workload_key(&self, id: Uuid) -> CoreResult<Zeroizing<String>> {
        let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.insert(id, key.clone());
        Ok(Zeroizing::new(key))
    }

    fn workload_key(&self, id: Uuid) -> CoreResult<Zeroizing<String>> {
        let keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.get(&id)
            .cloned()
            .map(Zeroizing::new)
            .ok_or_else(|| CoreError::NotFound("no key".to_owned()))
    }
}

/// Host with its own directories. VMs still running at the end are killed.
struct Host {
    dir: tempfile::TempDir,
    config: KvmConfig,
    keys: Arc<MemoryKeys>,
}

impl Host {
    fn new() -> Result<Self, TestError> {
        let image = std::env::var_os("WHITER_TEST_IMAGE").ok_or("WHITER_TEST_IMAGE is not set")?;
        let dir = tempfile::tempdir()?;
        let path = |name: &str| dir.path().join(name);
        let program = |name: &str| match std::env::var_os("WHITER_TEST_BIN_DIR") {
            Some(bin) => Path::new(&bin).join(name),
            None => PathBuf::from(name),
        };
        let firmware_dir = std::env::var_os("WHITER_TEST_FIRMWARE_DIR")
            .map_or_else(|| PathBuf::from("/usr/share/OVMF"), PathBuf::from);
        let mut pools = BTreeMap::from([
            ("fast".to_owned(), PoolSpec::Directory(path("fast"))),
            ("slow".to_owned(), PoolSpec::Directory(path("slow"))),
        ]);
        for location in std::env::var("WHITER_TEST_POOLS")
            .iter()
            .flat_map(|locations| locations.split(','))
        {
            let name = location.split(':').next().unwrap_or_default();
            pools.insert(name.to_owned(), location.parse()?);
        }
        let config = KvmConfig {
            vm_dir: path("vms"),
            image_dir: path("library"),
            iso_dir: path("iso"),
            import_dir: path("import"),
            pools,
            bridges: Arc::new(AllowedBridges::new(
                [BRIDGE, PLAIN_BRIDGE].map(str::to_owned),
            )),
            firmware_dir,
            qemu: program("qemu-system-x86_64"),
            qemu_img: program("qemu-img"),
            qemu_nbd: program("qemu-nbd"),
            swtpm: program("swtpm"),
            virtiofsd: std::env::var_os("WHITER_TEST_VIRTIOFSD")
                .map_or_else(|| PathBuf::from("/usr/libexec/virtiofsd"), PathBuf::from),
        };
        std::fs::create_dir_all(&config.image_dir)?;
        std::fs::copy(image, config.image_dir.join("cirros.img"))?;
        Ok(Self {
            dir,
            config,
            keys: Arc::default(),
        })
    }

    /// A daemon instance. Creating a second one simulates a restart.
    async fn daemon(&self) -> CoreResult<KvmBackend> {
        KvmBackend::new(self.config.clone(), self.keys.clone()).await
    }

    fn vm_dir(&self, vm: &Workload) -> PathBuf {
        self.config.vm_dir.join(format!("{}-{}", vm.vmid, vm.id))
    }

    fn image(&self, vm: &Workload, disk: &str, pool: &str) -> PathBuf {
        let name = format!("{}-{}-{disk}.qcow2", vm.vmid, vm.id);
        self.dir.path().join(pool).join(name)
    }

    fn command_line(&self, vm: &Workload) -> Result<String, TestError> {
        let pid = std::fs::read_to_string(self.vm_dir(vm).join("qemu.pid"))?;
        let raw = std::fs::read(format!("/proc/{}/cmdline", pid.trim()))?;
        Ok(String::from_utf8_lossy(&raw).replace('\0', " "))
    }

    async fn serial(&self, vm: &Workload) -> Result<Console, TestError> {
        let stream = UnixStream::connect(self.vm_dir(vm).join("serial.sock")).await?;
        Ok(Console {
            stream: Box::pin(stream),
            seen: String::new(),
        })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let Ok(vms) = std::fs::read_dir(&self.config.vm_dir) else {
            return;
        };
        for vm in vms.flatten() {
            if let Ok(pid) = std::fs::read_to_string(vm.path().join("qemu.pid")) {
                let _ = std::process::Command::new("kill")
                    .args(["-9", pid.trim()])
                    .status();
            }
        }
    }
}

struct Console {
    stream: BoxedStream,
    seen: String,
}

impl Console {
    /// Reads until `text` appears after everything matched before.
    async fn read_until(&mut self, text: &str) -> Result<String, TestError> {
        let search = async {
            let mut buffer = [0u8; 4096];
            loop {
                if let Some(at) = self.seen.find(text) {
                    let rest = self.seen.split_off(at + text.len());
                    return Ok::<_, std::io::Error>(std::mem::replace(&mut self.seen, rest));
                }
                let read = self.stream.read(&mut buffer).await?;
                if read == 0 {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                let chunk = buffer.get(..read).unwrap_or_default();
                self.seen.push_str(&String::from_utf8_lossy(chunk));
            }
        };
        match tokio::time::timeout(boot_timeout(), search).await {
            Ok(found) => Ok(found?),
            Err(_) => {
                let tail: Vec<&str> = self.seen.lines().rev().take(5).collect();
                Err(format!("no {text:?} on the console, last lines: {tail:?}").into())
            }
        }
    }

    async fn login(&mut self) -> TestResult {
        self.login_as("cirros", "gocubsgo").await
    }

    async fn login_as(&mut self, user: &str, password: &str) -> TestResult {
        self.read_until("login: ").await?;
        self.stream
            .write_all(format!("{user}\n").as_bytes())
            .await?;
        self.read_until("Password: ").await?;
        self.stream
            .write_all(format!("{password}\n").as_bytes())
            .await?;
        self.read_until("$ ").await?;
        // Kernel messages would end up between the output of commands.
        self.shell("sudo dmesg -n 1").await?;
        Ok(())
    }

    async fn wait_for_path(&mut self, path: &str) -> TestResult {
        let command = format!("for i in $(seq 20); do [ -e {path} ] && break; sleep 0.5; done");
        self.shell(&format!("{command}; ls -d {path} | cat"))
            .await
            .and_then(|output| {
                if output == path {
                    Ok(())
                } else {
                    Err(output.into())
                }
            })
    }

    /// Runs a shell command and returns its output.
    async fn shell(&mut self, command: &str) -> Result<String, TestError> {
        // The markers are split in the echoed input, so only the output matches.
        let line = format!("echo st''art; {command}; echo do''ne-$?\n");
        self.stream.write_all(line.as_bytes()).await?;
        self.read_until("start\r\n").await?;
        let output = self.read_until("done-").await?;
        self.read_until("$ ").await?;
        Ok(output.trim_end_matches("done-").trim().to_owned())
    }
}

fn run(test: impl Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(test)
}

fn cirros_disk() -> DiskSpec {
    DiskSpec {
        id: "disk0".to_owned(),
        size_gib: 1,
        pool: "fast".to_owned(),
        bus: DiskBus::default(),
        source: Some(DiskSource::Image {
            name: "cirros.img".to_owned(),
        }),
    }
}

fn user_nic(id: &str) -> NicSpec {
    NicSpec {
        id: id.to_owned(),
        mac: generate_mac(),
        model: NicModel::default(),
        network: NicNetwork::User,
    }
}

fn workload(vmid: u32, vm: VmConfig) -> Workload {
    Workload {
        id: Uuid::new_v4(),
        vmid,
        project_id: "test".to_owned(),
        name: format!("vm-{vmid}"),
        kind: WorkloadKind::KvmVm,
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
        vm: Some(vm),
        container: None,
        stack: None,
        network_policy: Default::default(),
        cpu_control: Default::default(),
        migration: None,
        labels: Default::default(),
        revision: 1,
    }
}

fn cirros(vmid: u32) -> Workload {
    workload(
        vmid,
        VmConfig {
            firmware: Some(Firmware::Bios),
            disks: vec![cirros_disk()],
            nics: vec![user_nic("net0")],
            ..VmConfig::default()
        },
    )
}

/// Without a seed volume CirrOS spends minutes looking for a cloud metadata service.
fn provisioning() -> GuestProvisioning {
    GuestProvisioning {
        admin_user: "ops".to_owned(),
        admin_password: Some(Zeroizing::new("correct horse".to_owned())),
        ssh_authorized_keys: Vec::new(),
        network: None,
        tailscale: None,
        windows: WindowsSetup::default(),
    }
}

#[test]
#[ignore = "needs KVM"]
fn vm_survives_daemon_restart_and_shuts_down_cleanly() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(100);
        kvm.define_workload(&vm).await?;
        assert!(matches!(
            kvm.start_workload(100, vm.id).await,
            Err(CoreError::Conflict(_))
        ));
        kvm.provision_workload(100, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(100, vm.id).await?;
        assert_eq!(kvm.list_running().await?, [100]);
        assert!(kvm.start_workload(100, vm.id).await.is_err());
        assert!(kvm.delete_workload(100, vm.id).await.is_err());

        let mut console = host.serial(&vm).await?;
        console.login().await?;
        // The guest can read the seed volume written by our own ISO writer.
        console
            .shell("sudo mkdir -p /mnt/s; sudo mount -t iso9660 /dev/sr0 /mnt/s")
            .await?;
        assert_eq!(
            console.shell("ls -1 /mnt/s | cat").await?,
            "meta-data\r\nuser-data",
            "seed volume"
        );
        let meta_data = console.shell("cat /mnt/s/meta-data").await?;
        assert!(meta_data.contains(&vm.id.to_string()), "{meta_data}");

        drop(kvm);
        let kvm = host.daemon().await?;
        kvm.define_workload(&vm).await?;
        assert_eq!(kvm.runtime_state(100).await?, Some(WorkloadStatus::Running));
        let mut impostor = vm.clone();
        impostor.id = Uuid::new_v4();
        assert!(kvm.define_workload(&impostor).await.is_err());
        assert!(
            kvm.stop_workload(100, impostor.id, StopMode::Force, 1)
                .await
                .is_err()
        );

        kvm.stop_workload(100, vm.id, StopMode::Graceful, 40)
            .await?;
        assert_eq!(kvm.runtime_state(100).await?, Some(WorkloadStatus::Stopped));
        kvm.discard_provisioning(100, vm.id).await?;
        assert!(!host.vm_dir(&vm).join("seed.iso").exists());
        kvm.delete_workload(100, vm.id).await?;
        assert!(!host.vm_dir(&vm).exists());
        assert!(!host.image(&vm, "disk0", "fast").exists());
        assert_eq!(kvm.runtime_state(100).await?, None);
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn hardware_changes_reach_the_running_guest() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let mut vm = cirros(101);
        if let Some(hardware) = &mut vm.vm {
            hardware.dynamic_memory = Some(DynamicMemory {
                max_mib: 1280,
                target_mib: 256,
            });
        }
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(101, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(101, vm.id).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;

        let disk = VmDevice::Disk(DiskSpec {
            id: "disk1".to_owned(),
            size_gib: 2,
            pool: "slow".to_owned(),
            bus: DiskBus::default(),
            source: None,
        });
        let nic = VmDevice::Nic(user_nic("net1"));
        kvm.attach_device(101, vm.id, &disk).await?;
        kvm.attach_device(101, vm.id, &nic).await?;
        assert!(kvm.attach_device(101, vm.id, &disk).await.is_err());
        console.wait_for_path("/sys/block/sdb/size").await?;
        console.wait_for_path("/sys/class/net/eth1").await?;
        assert_eq!(console.shell("cat /sys/block/sdb/size").await?, "4194304");

        kvm.resize_memory(101, vm.id, 768).await?;
        assert!(kvm.resize_memory(101, vm.id, 2048).await.is_err());

        kvm.detach_device(101, vm.id, "net1").await?;
        kvm.detach_device(101, vm.id, "disk1").await?;
        assert!(!host.image(&vm, "disk1", "slow").exists());
        assert!(
            console
                .shell("ls /sys/block/sdb /sys/class/net/eth1 2>&1")
                .await?
                .contains("No such file")
        );
        // Ids and slots are free again.
        kvm.attach_device(101, vm.id, &nic).await?;
        kvm.stop_workload(101, vm.id, StopMode::Force, 10).await?;
        // Changes made while running are part of the definition.
        kvm.start_workload(101, vm.id).await?;
        assert!(host.command_line(&vm)?.contains("host-net1"));
        kvm.stop_workload(101, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}

/// Whether the process of a pid file is still there.
fn lives(pid_file: &Path) -> bool {
    std::fs::read_to_string(pid_file).is_ok_and(|pid| Path::new("/proc").join(pid.trim()).exists())
}

/// The console of a guest that has set itself up from the seed volume.
async fn cloud_console(host: &Host, vm: &Workload) -> Result<Console, TestError> {
    let mut console = host.serial(vm).await?;
    let guest = provisioning();
    let password = guest.admin_password.as_deref().map_or("", String::as_str);
    console.login_as(&guest.admin_user, password).await?;
    Ok(console)
}

#[test]
#[ignore = "needs KVM, virtiofsd, and a cloud image"]
fn shared_folder_reaches_the_guest() -> TestResult {
    run(async {
        let image = std::env::var_os("WHITER_TEST_CLOUD_IMAGE");
        let image = image.ok_or("WHITER_TEST_CLOUD_IMAGE is not set")?;
        let host = Host::new()?;
        std::fs::copy(image, host.config.image_dir.join("cloud.img"))?;
        let kvm = host.daemon().await?;
        let shared = host.dir.path().join("papers");
        std::fs::create_dir_all(&shared)?;
        std::fs::write(shared.join("from-host.txt"), "written on the host\n")?;
        let folder = |read_only| FolderDevice {
            id: "fs0".to_owned(),
            share: "papers".to_owned(),
            path: shared.clone(),
            read_only,
        };
        let mut vm = workload(
            140,
            VmConfig {
                firmware: Some(Firmware::Bios),
                disks: vec![DiskSpec {
                    size_gib: 8,
                    source: Some(DiskSource::Image {
                        name: "cloud.img".to_owned(),
                    }),
                    ..cirros_disk()
                }],
                nics: vec![user_nic("net0")],
                ..VmConfig::default()
            },
        );
        vm.memory.value = 1024;
        kvm.define_workload(&vm).await?;
        kvm.attach_device(140, vm.id, &VmDevice::Folder(folder(false)))
            .await?;
        kvm.provision_workload(140, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(140, vm.id).await?;
        let pid_file = host.vm_dir(&vm).join("fs0.pid");
        assert!(lives(&pid_file), "the file server runs");
        // The memory of a running guest cannot change its kind.
        assert!(matches!(
            kvm.detach_device(140, vm.id, "fs0").await,
            Err(CoreError::Conflict(_))
        ));

        let mut console = cloud_console(&host, &vm).await?;
        let mount = "sudo mkdir -p /mnt/p; sudo mount -t virtiofs papers /mnt/p";
        assert_eq!(console.shell(mount).await?, "");
        assert_eq!(
            console.shell("cat /mnt/p/from-host.txt").await?,
            "written on the host"
        );
        console
            .shell("echo written in the guest | sudo tee /mnt/p/from-guest.txt >/dev/null; sync")
            .await?;
        assert_eq!(
            std::fs::read_to_string(shared.join("from-guest.txt"))?,
            "written in the guest\n"
        );
        // What the host writes later is there at once.
        std::fs::write(shared.join("later.txt"), "later\n")?;
        assert_eq!(console.shell("cat /mnt/p/later.txt").await?, "later");

        kvm.stop_workload(140, vm.id, StopMode::Force, 10).await?;
        assert!(!lives(&pid_file), "the file server ends with the VM");

        // The same folder, which the guest now only reads.
        kvm.detach_device(140, vm.id, "fs0").await?;
        kvm.attach_device(140, vm.id, &VmDevice::Folder(folder(true)))
            .await?;
        kvm.start_workload(140, vm.id).await?;
        let mut console = cloud_console(&host, &vm).await?;
        assert_eq!(console.shell(mount).await?, "");
        assert_eq!(console.shell("cat /mnt/p/later.txt").await?, "later");
        let refused = console
            .shell("sudo touch /mnt/p/refused.txt 2>&1; ls /mnt/p | grep -c refused")
            .await?;
        assert!(refused.ends_with('0'), "{refused}");
        assert!(!shared.join("refused.txt").exists());
        kvm.stop_workload(140, vm.id, StopMode::Force, 10).await?;

        // Without its folder the VM does not start, and says why.
        std::fs::remove_dir_all(&shared)?;
        let missing = kvm.start_workload(140, vm.id).await;
        assert!(
            matches!(missing, Err(CoreError::Conflict(_))),
            "{missing:?}"
        );
        kvm.delete_workload(140, vm.id).await?;
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn shielded_vm_boots_encrypted_without_exposing_its_key() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        assert!(kvm.capabilities().supports_vtpm);
        let mut vm = cirros(102);
        vm.shielded_vtpm = true;
        if let Some(hardware) = &mut vm.vm {
            hardware.firmware = None;
        }
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(102, vm.id, None).await?;

        // Byte 32..36 of a qcow2 header is the encryption method, 2 is LUKS.
        let header = std::fs::read(host.image(&vm, "disk0", "fast"))?;
        assert_eq!(header.get(32..36), Some(&[0, 0, 0, 2][..]));

        kvm.start_workload(102, vm.id).await?;
        assert_eq!(kvm.runtime_state(102).await?, Some(WorkloadStatus::Running));
        let key = host.keys.workload_key(vm.id)?;
        assert!(!host.command_line(&vm)?.contains(key.as_str()));
        for entry in std::fs::read_dir(host.vm_dir(&vm))? {
            let path = entry?.path();
            if path.is_file() {
                let content = std::fs::read(&path)?;
                let leaked = content
                    .windows(key.len())
                    .any(|part| part == key.as_bytes());
                assert!(!leaked, "{}", path.display());
            }
        }

        // Encrypted disks can be added and moved as well.
        let disk = VmDevice::Disk(DiskSpec {
            id: "disk1".to_owned(),
            size_gib: 1,
            pool: "fast".to_owned(),
            bus: DiskBus::default(),
            source: None,
        });
        kvm.attach_device(102, vm.id, &disk).await?;
        move_live(&kvm, &vm, "disk1", "slow").await?;
        let header = std::fs::read(host.image(&vm, "disk1", "slow"))?;
        assert_eq!(header.get(32..36), Some(&[0, 0, 0, 2][..]));

        kvm.stop_workload(102, vm.id, StopMode::Force, 10).await?;
        // The TPM emulator ends with its VM, and its state opens again.
        kvm.start_workload(102, vm.id).await?;
        kvm.stop_workload(102, vm.id, StopMode::Force, 10).await?;
        kvm.delete_workload(102, vm.id).await?;
        Ok(())
    })
}

async fn move_live(kvm: &KvmBackend, vm: &Workload, disk: &str, pool: &str) -> TestResult {
    let start = kvm.begin_disk_move(vm.vmid, vm.id, disk, pool).await?;
    assert_eq!(start, DiskMoveStart::Mirroring);
    assert!(
        kvm.begin_disk_move(vm.vmid, vm.id, disk, pool)
            .await
            .is_err()
    );
    let deadline = Instant::now() + boot_timeout() * 2;
    while !kvm.disk_move_progress(vm.vmid, vm.id, disk).await?.ready {
        assert!(Instant::now() < deadline, "mirror never became ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(kvm.finish_disk_move(vm.vmid, vm.id, disk).await?)
}

#[test]
#[ignore = "needs KVM"]
fn disks_move_between_pools_without_losing_writes() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(103);
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(103, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(103, vm.id).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;
        console.shell("echo before > ~/marker; sync").await?;
        move_live(&kvm, &vm, "disk0", "slow").await?;
        assert!(!host.image(&vm, "disk0", "fast").exists());
        assert!(host.image(&vm, "disk0", "slow").exists());
        console.shell("echo after >> ~/marker; sync").await?;

        // A move abandoned by a dying daemon is cleaned up by the next one, which also finds out
        // about the finished move although `vm` still names the old pool.
        assert_eq!(
            kvm.begin_disk_move(103, vm.id, "disk0", "fast").await?,
            DiskMoveStart::Mirroring
        );
        drop(kvm);
        let kvm = host.daemon().await?;
        kvm.define_workload(&vm).await?;
        assert!(!host.image(&vm, "disk0", "fast").exists());
        assert!(host.image(&vm, "disk0", "slow").exists());
        assert!(kvm.disk_move_progress(103, vm.id, "disk0").await.is_err());

        // The same, but the VM dies as well, so only the files can tell which image is complete.
        kvm.begin_disk_move(103, vm.id, "disk0", "fast").await?;
        kvm.stop_workload(103, vm.id, StopMode::Force, 10).await?;
        assert!(host.image(&vm, "disk0", "fast").exists());
        drop(kvm);
        let kvm = host.daemon().await?;
        kvm.define_workload(&vm).await?;
        assert!(!host.image(&vm, "disk0", "fast").exists());
        assert!(host.image(&vm, "disk0", "slow").exists());

        assert_eq!(
            kvm.begin_disk_move(103, vm.id, "disk0", "fast").await?,
            DiskMoveStart::Completed
        );
        assert!(!host.image(&vm, "disk0", "slow").exists());
        kvm.start_workload(103, vm.id).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;
        assert_eq!(console.shell("cat ~/marker").await?, "before\r\nafter");
        kvm.stop_workload(103, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}

/// Starts the VM, runs a command in it, and turns it off again.
async fn run_once(
    host: &Host,
    kvm: &KvmBackend,
    vm: &Workload,
    command: &str,
) -> Result<String, TestError> {
    kvm.start_workload(vm.vmid, vm.id).await?;
    let mut console = host.serial(vm).await?;
    console.login().await?;
    let output = console.shell(&format!("{command}; sync")).await?;
    kvm.stop_workload(vm.vmid, vm.id, StopMode::Force, 10)
        .await?;
    Ok(output)
}

#[test]
#[ignore = "needs KVM"]
fn encrypted_disks_move_between_all_kinds_of_storage() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let mut vm = cirros(110);
        if let Some(hardware) = &mut vm.vm {
            hardware.encrypt_disks = true;
        }
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(110, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(110, vm.id).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;
        let mut expected = Vec::new();
        for pool in host.config.pools.keys().filter(|pool| *pool != "fast") {
            console
                .shell(&format!("echo {pool} >> ~/marker; sync"))
                .await?;
            expected.push(pool.as_str());
            move_live(&kvm, &vm, "disk0", pool)
                .await
                .map_err(|err| format!("{pool}: {err}"))?;
        }
        assert_eq!(console.shell("cat ~/marker").await?, expected.join("\r\n"));
        kvm.stop_workload(110, vm.id, StopMode::Force, 10).await?;
        for pool in host.config.pools.keys() {
            let start = kvm.begin_disk_move(110, vm.id, "disk0", pool).await?;
            assert_eq!(start, DiskMoveStart::Completed, "{pool}");
        }
        let marker = run_once(&host, &kvm, &vm, "cat ~/marker").await?;
        assert_eq!(marker, expected.join("\r\n"));
        kvm.delete_workload(110, vm.id).await?;
        Ok(())
    })
}

fn cloned_from(template: &Workload, vmid: u32, pool: &str, linked: bool) -> Workload {
    let mut clone = workload(vmid, template.vm_config());
    if let Some(hardware) = &mut clone.vm {
        hardware.template = false;
        for disk in &mut hardware.disks {
            disk.source = Some(DiskSource::Clone {
                vmid: template.vmid,
                workload_id: template.id,
                disk_id: disk.id.clone(),
                pool: disk.pool.clone(),
                linked,
                snapshot: None,
            });
            disk.pool = pool.to_owned();
        }
    }
    clone
}

async fn clone_in_pool(host: &Host, kvm: &KvmBackend, base: u32, pool: &str) -> TestResult {
    let mut golden = cirros(base);
    for disk in golden.vm.iter_mut().flat_map(|vm| &mut vm.disks) {
        disk.pool = pool.to_owned();
    }
    kvm.define_workload(&golden).await?;
    kvm.provision_workload(base, golden.id, Some(&provisioning()))
        .await?;
    run_once(host, kvm, &golden, "echo golden > ~/marker").await?;
    kvm.convert_to_template(base, golden.id).await?;
    assert!(kvm.start_workload(base, golden.id).await.is_err());
    assert!(!host.vm_dir(&golden).join("seed.iso").exists());

    let linked = cloned_from(&golden, base + 1, pool, true);
    let full = cloned_from(&golden, base + 2, "slow", false);
    for clone in [&linked, &full] {
        kvm.define_workload(clone).await?;
        kvm.provision_workload(clone.vmid, clone.id, Some(&provisioning()))
            .await?;
        let marker = run_once(host, kvm, clone, "cat ~/marker; echo clone > ~/marker").await?;
        assert_eq!(marker, "golden");
    }
    // Sharing blocks across pools is not possible.
    let elsewhere = cloned_from(&golden, base + 3, "slow", true);
    kvm.define_workload(&elsewhere).await?;
    let refused = kvm.provision_workload(base + 3, elsewhere.id, None).await;
    assert!(matches!(refused, Err(CoreError::Validation(_))));
    kvm.delete_workload(base + 3, elsewhere.id).await?;

    // The template has to stay while a linked clone needs it, and is unchanged.
    let refused = kvm.delete_workload(base, golden.id).await;
    assert!(matches!(refused, Err(CoreError::Conflict(_))));
    let second = cloned_from(&golden, base + 3, pool, true);
    kvm.define_workload(&second).await?;
    kvm.provision_workload(base + 3, second.id, Some(&provisioning()))
        .await?;
    let marker = run_once(host, kvm, &second, "cat ~/marker").await?;
    assert_eq!(marker, "golden");
    // A moved clone no longer needs it.
    kvm.begin_disk_move(base + 1, linked.id, "disk0", "slow")
        .await?;
    kvm.delete_workload(base + 3, second.id).await?;
    kvm.delete_workload(base, golden.id).await?;
    let marker = run_once(host, kvm, &linked, "cat ~/marker").await?;
    assert_eq!(marker, "clone");
    for clone in [&linked, &full] {
        kvm.delete_workload(clone.vmid, clone.id).await?;
    }
    Ok(())
}

#[test]
#[ignore = "needs KVM"]
fn templates_are_cloned_in_every_kind_of_storage() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let only = std::env::var("WHITER_TEST_ONLY_POOL").ok();
        let pools = host
            .config
            .pools
            .keys()
            .filter(|pool| *pool != "slow" && only.as_ref().is_none_or(|only| only == *pool));
        // One pool after another, because a test host may be too slow for many guests at once.
        for (base, pool) in (120..).step_by(10).zip(pools) {
            let started = Instant::now();
            clone_in_pool(&host, &kvm, base, pool)
                .await
                .map_err(|err| format!("{pool}: {err}"))?;
            println!("{pool}: {:?}", started.elapsed());
        }
        assert!(kvm.storage_pools().await?.iter().all(|pool| pool.online));
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn imported_disks_boot_without_virtio() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let source = host.config.image_dir.join("cirros.img");
        let target = host.config.import_dir.join("vm.vmdk");
        let converted = tokio::process::Command::new(&host.config.qemu_img)
            .args(["convert", "-O", "vmdk", "-o", "subformat=streamOptimized"])
            .args([&source, &target])
            .status()
            .await?;
        assert!(converted.success());
        let mut vm = cirros(111);
        if let Some(hardware) = &mut vm.vm {
            for disk in &mut hardware.disks {
                disk.bus = DiskBus::Sata;
                disk.source = Some(DiskSource::Import(ImportedImage {
                    file: "vm.vmdk".to_owned(),
                    format: ImageFormat::Vmdk,
                    range: None,
                }));
            }
            for nic in &mut hardware.nics {
                nic.model = NicModel::E1000e;
            }
        }
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(111, vm.id, Some(&provisioning()))
            .await?;
        let probe = "ls -l /sys/block/sda /sys/bus/pci/drivers; lspci";
        let hardware = run_once(&host, &kvm, &vm, probe).await?;
        assert!(hardware.contains("/ata"), "{hardware}");
        assert!(hardware.contains("8086:10d3"), "{hardware}");

        // Once the guest has virtio drivers it can switch to the faster devices.
        let devices: Vec<VmDevice> = vm.vm_config().devices().collect();
        for device in devices {
            let faster = match device {
                VmDevice::Disk(disk) => VmDevice::Disk(DiskSpec {
                    bus: DiskBus::VirtioScsi,
                    ..disk
                }),
                VmDevice::Nic(nic) => VmDevice::Nic(NicSpec {
                    model: NicModel::Virtio,
                    ..nic
                }),
                other => other,
            };
            kvm.update_device(111, vm.id, &faster).await?;
        }
        let hardware = run_once(&host, &kvm, &vm, probe).await?;
        assert!(hardware.contains("/virtio"), "{hardware}");
        assert!(hardware.contains("1af4:1041"), "{hardware}");
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn isolation_cuts_the_network_and_blocks_restarts() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(104);
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(104, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(104, vm.id).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;
        assert_eq!(console.shell("cat /sys/class/net/eth0/carrier").await?, "1");

        kvm.isolate_workload(104, vm.id).await?;
        assert_eq!(console.shell("cat /sys/class/net/eth0/carrier").await?, "0");
        assert!(
            kvm.attach_device(104, vm.id, &VmDevice::Nic(user_nic("net1")))
                .await
                .is_err()
        );

        // Isolation outlives the daemon.
        drop(kvm);
        let kvm = host.daemon().await?;
        kvm.define_workload(&vm).await?;
        assert_eq!(
            kvm.runtime_state(104).await?,
            Some(WorkloadStatus::Isolated)
        );
        assert!(kvm.start_workload(104, vm.id).await.is_err());
        kvm.unisolate_workload(104, vm.id).await?;
        assert_eq!(kvm.runtime_state(104).await?, Some(WorkloadStatus::Stopped));
        kvm.start_workload(104, vm.id).await?;
        kvm.stop_workload(104, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn rescue_medium_is_attached_for_one_start_only() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(105);
        let medium = iso::build(
            "RESCUE",
            &[IsoFile {
                name: "tool.sh",
                content: b"echo rescued\n",
            }],
        )?;
        std::fs::write(host.config.iso_dir.join("rescue.iso"), medium.as_slice())?;
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(105, vm.id, Some(&provisioning()))
            .await?;
        let rescue = |name: &str| RescueBootSpec {
            vmid: 105,
            rescue_iso_id: name.to_owned(),
        };
        for missing in ["other.iso", "../library/cirros.img"] {
            assert!(kvm.start_rescue(vm.id, &rescue(missing)).await.is_err());
        }
        kvm.start_rescue(vm.id, &rescue("rescue.iso")).await?;
        assert!(host.command_line(&vm)?.contains("bootindex=0"));
        let mut console = host.serial(&vm).await?;
        // Without a boot record the firmware falls back to the disk.
        console.login().await?;
        console
            .shell("sudo mkdir -p /mnt/r; sudo mount -t iso9660 /dev/sr0 /mnt/r")
            .await?;
        assert_eq!(console.shell("sh /mnt/r/tool.sh").await?, "rescued");
        kvm.stop_workload(105, vm.id, StopMode::Force, 10).await?;
        kvm.start_workload(105, vm.id).await?;
        assert!(!host.command_line(&vm)?.contains("rescue"));
        kvm.stop_workload(105, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn guest_agent_freezes_file_systems_and_reports_addresses() -> TestResult {
    run(async {
        let agent = std::env::var_os("WHITER_TEST_AGENT").ok_or("WHITER_TEST_AGENT is not set")?;
        let agent = std::fs::read(agent)?;
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(106);
        let medium = iso::build(
            "AGENT",
            &[IsoFile {
                name: "agent",
                content: &agent,
            }],
        )?;
        std::fs::write(host.config.iso_dir.join("agent.iso"), medium.as_slice())?;
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(106, vm.id, Some(&provisioning()))
            .await?;
        let spec = RescueBootSpec {
            vmid: 106,
            rescue_iso_id: "agent.iso".to_owned(),
        };
        kvm.start_rescue(vm.id, &spec).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;
        assert!(kvm.guest_interfaces(106, vm.id).await.is_err());

        console
            .shell("sudo mkdir -p /mnt/r; sudo mount -t iso9660 /dev/sr0 /mnt/r")
            .await?;
        console
            .shell("cp /mnt/r/agent /tmp/agent; chmod +x /tmp/agent; mkdir -p /tmp/w; sync")
            .await?;
        console
            .shell("(sudo /tmp/agent $(ls -d /dev/vport*p1) </dev/null >/dev/null 2>&1 &)")
            .await?;
        let interfaces = kvm.guest_interfaces(106, vm.id).await?;
        let mac = vm
            .vm
            .iter()
            .flat_map(|hardware| &hardware.nics)
            .map(|nic| nic.mac.clone())
            .next();
        assert!(
            interfaces
                .iter()
                .any(|item| item.mac == mac && !item.addresses.is_empty()),
            "{interfaces:?}"
        );

        // The shell would block while saving its history on the frozen disk.
        console
            .stream
            .write_all(b"exec env HISTFILE=/dev/shm/history sh\n")
            .await?;
        console.read_until("$ ").await?;
        assert!(kvm.freeze_guest(106, vm.id, 60).await? >= 1);
        console
            .shell("(sh -c 'echo x > ~/frozen; echo x > /dev/shm/written' &)")
            .await?;
        assert!(kvm.guest_interfaces(106, vm.id).await.is_err());
        assert_eq!(
            console
                .shell("sleep 1; ls /dev/shm | grep -c written")
                .await?,
            "0"
        );
        assert!(kvm.thaw_guest(106, vm.id).await? >= 1);
        console.wait_for_path("/dev/shm/written").await?;

        // The host ends a freeze that nobody ends.
        assert!(kvm.freeze_guest(106, vm.id, 2).await? >= 1);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!kvm.guest_interfaces(106, vm.id).await?.is_empty());
        kvm.stop_workload(106, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}

fn bridge_nic(id: &str, bridge: &str, vlan: Option<u16>) -> NicSpec {
    NicSpec {
        network: NicNetwork::Bridge {
            bridge: bridge.to_owned(),
            vlan,
        },
        ..user_nic(id)
    }
}

/// Bridge ports created for VMs.
fn taps() -> Result<Vec<String>, TestError> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir("/sys/class/net")? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        // The bridges begin with "wte", which is not hexadecimal after "wt".
        if name.starts_with("wt") && ![BRIDGE, PLAIN_BRIDGE].contains(&name.as_str()) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

async fn boot_on_bridge(
    host: &Host,
    kvm: &KvmBackend,
    vmid: u32,
    vlan: Option<u16>,
) -> Result<(Workload, Console), TestError> {
    // The first card answers DHCP, without which CirrOS boots slowly.
    let mut vm = cirros(vmid);
    if let Some(hardware) = &mut vm.vm {
        hardware.nics.push(bridge_nic("net1", BRIDGE, vlan));
    }
    kvm.define_workload(&vm).await?;
    kvm.provision_workload(vmid, vm.id, Some(&provisioning()))
        .await?;
    kvm.start_workload(vmid, vm.id).await?;
    let mut console = host.serial(&vm).await?;
    console.login().await?;
    set_address(&mut console, "eth1", vmid).await?;
    Ok((vm, console))
}

async fn set_address(console: &mut Console, card: &str, vmid: u32) -> TestResult {
    console
        .shell(&format!(
            "sudo ip addr add 172.30.0.{vmid}/24 dev {card}; sudo ip link set {card} up"
        ))
        .await
        .map(|_| ())
}

async fn reaches(console: &mut Console, vmid: u32) -> Result<bool, TestError> {
    let output = console
        .shell(&format!(
            "ping -c 3 -W 1 172.30.0.{vmid} >/dev/null 2>&1; echo ping=$?"
        ))
        .await?;
    Ok(output.ends_with("ping=0"))
}

#[test]
#[ignore = "needs KVM and bridges"]
fn bridge_separates_vlans_and_isolated_workloads() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let ((first, mut a), (second, mut b), (third, mut c)) = try_join3(
            boot_on_bridge(&host, &kvm, 110, Some(10)),
            boot_on_bridge(&host, &kvm, 111, Some(10)),
            boot_on_bridge(&host, &kvm, 112, Some(20)),
        )
        .await?;
        assert_eq!(taps()?, ["wt6en1", "wt6fn1", "wt70n1"]);
        assert!(reaches(&mut a, 111).await?, "same VLAN");
        let usage = kvm.workload_usage(110, first.id).await?;
        let moved = usage.traffic;
        assert!(usage.cpu_usec > 0 && moved.disk_read > 0, "{usage:?}");
        assert!(moved.net_sent > 0 && moved.net_received > 0, "{usage:?}");
        assert!(!reaches(&mut a, 112).await?, "other VLAN");
        assert!(!reaches(&mut c, 110).await?, "other VLAN");

        // Tagging its own frames must not get a guest into another VLAN.
        let tagged = c
            .shell(
                "sudo ip addr flush dev eth1; sudo modprobe 8021q 2>/dev/null; \
                 sudo ip link add link eth1 name tag10 type vlan id 10 && echo tagged",
            )
            .await?;
        assert!(tagged.ends_with("tagged"), "{tagged}");
        set_address(&mut c, "tag10", 112).await?;
        assert!(!reaches(&mut c, 110).await?, "VLAN hopping");

        // A card added to the running guest works like one present at boot.
        let card = VmDevice::Nic(bridge_nic("net2", BRIDGE, Some(10)));
        kvm.attach_device(112, third.id, &card).await?;
        c.wait_for_path("/sys/class/net/eth2").await?;
        c.shell("sudo ip link del tag10").await?;
        set_address(&mut c, "eth2", 112).await?;
        assert!(reaches(&mut c, 110).await?, "attached card");
        kvm.detach_device(112, third.id, "net2").await?;
        assert_eq!(taps()?, ["wt6en1", "wt6fn1", "wt70n1"]);

        for (bridge, vlan) in [(PLAIN_BRIDGE, Some(10)), ("eth0", None)] {
            let card = VmDevice::Nic(bridge_nic("net2", bridge, vlan));
            assert!(kvm.attach_device(112, third.id, &card).await.is_err());
        }
        assert_eq!(taps()?, ["wt6en1", "wt6fn1", "wt70n1"]);

        // Connections survive a restart of the daemon, isolation cuts them.
        drop(kvm);
        let kvm = host.daemon().await?;
        for vm in [&first, &second, &third] {
            kvm.define_workload(vm).await?;
        }
        assert!(reaches(&mut b, 110).await?, "after restart");
        kvm.isolate_workload(110, first.id).await?;
        assert!(!reaches(&mut b, 110).await?, "isolated target");
        assert!(!reaches(&mut a, 111).await?, "isolated source");

        kvm.unisolate_workload(110, first.id).await?;
        for vm in [&second, &third] {
            kvm.stop_workload(vm.vmid, vm.id, StopMode::Force, 10)
                .await?;
        }
        assert!(taps()?.is_empty(), "{:?}", taps()?);
        Ok(())
    })
}
