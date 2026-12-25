//! Moves VMs between two backends that stand for two hosts.

use async_trait::async_trait;
use whiter_core::{
    BoxedDisk, BoxedStream, CpuModel, Migration, MigrationLink, MigrationOffer, Progress,
    SharedLink,
};

use super::*;

/// Connects two backends directly instead of through a network.
struct Direct {
    to: Arc<KvmBackend>,
    vmid: u32,
    id: Uuid,
    broken: Option<&'static str>,
}

#[async_trait]
impl MigrationLink for Direct {
    async fn connect(&self, channel: &str) -> CoreResult<BoxedStream> {
        if self.broken == Some(channel) {
            return Err(CoreError::Unavailable("the cable is unplugged".to_owned()));
        }
        self.to
            .open_migration_channel(self.vmid, self.id, channel)
            .await
    }
}

/// Two hosts with the same keys. The pool `shared` is the same directory on both.
async fn pair() -> Result<([Host; 2], [Arc<KvmBackend>; 2]), TestError> {
    let mut a = Host::new()?;
    let mut b = Host::new()?;
    b.keys = Arc::clone(&a.keys);
    let shared = a.dir.path().join("shared");
    for host in [&mut a, &mut b] {
        let pool = PoolSpec::SharedDirectory(shared.clone());
        host.config.pools.insert("shared".to_owned(), pool);
    }
    let backends = [Arc::new(a.daemon().await?), Arc::new(b.daemon().await?)];
    Ok(([a, b], backends))
}

fn link(to: &Arc<KvmBackend>, vm: &Workload, broken: Option<&'static str>) -> SharedLink {
    Arc::new(Direct {
        to: Arc::clone(to),
        vmid: vm.vmid,
        id: vm.id,
        broken,
    })
}

/// Shown if the test fails.
fn step(name: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    println!("{:>4} {name}", now.unwrap_or_default().as_secs() % 1000);
}

/// What QEMU says about a VM on each host.
fn logs(hosts: &[Host], vm: &Workload) {
    for host in hosts {
        let log = std::fs::read_to_string(host.vm_dir(vm).join("qemu.log"));
        println!(
            "--- {}\n{}",
            host.dir.path().display(),
            log.unwrap_or_default()
        );
    }
}

async fn offer(from: &KvmBackend, vm: &Workload) -> Result<MigrationOffer, TestError> {
    let mut offer = from.offer_migration(vm.vmid, vm.id).await?;
    offer.workload.migration = Some(Migration {
        id: Uuid::new_v4(),
        to: "other".to_owned(),
        was: vm.status,
    });
    // As it arrives after its way over the network.
    Ok(serde_json::from_slice(&serde_json::to_vec(&offer)?)?)
}

/// Everything the API does for a migration that succeeds.
async fn hand_over(
    from: &KvmBackend,
    to: &Arc<KvmBackend>,
    vm: &Workload,
) -> Result<Workload, TestError> {
    let offer = offer(from, vm).await?;
    step("offered");
    to.accept_migration(&offer).await?;
    step("accepted");
    let progress = Arc::new(Progress::default());
    from.send_migration(&offer, link(to, vm, None), Arc::clone(&progress))
        .await?;
    step("sent");
    assert_eq!(progress.done(), progress.total());
    let mut moved = offer.workload;
    moved.migration = None;
    // A daemon that is restarted in the middle does it again.
    to.finish_migration(&moved).await?;
    to.finish_migration(&moved).await?;
    to.define_workload(&moved).await?;
    step("finished");
    from.release_workload(&moved).await?;
    from.release_workload(&moved).await?;
    step("released");
    assert!(from.traces().await?.is_empty());
    assert_eq!(to.traces().await?, [(vm.vmid, vm.id)]);
    Ok(moved)
}

const COUNT: &str = "(i=0; while true; do i=$((i+1)); echo $i >> ~/count; sync; sleep 0.05; done) >/dev/null 2>&1 & true";
/// Prints how far the counter has got, or where a number is missing.
const CHECK: &str =
    "awk 'NR != $1 { print \"gap at \" NR; exit 1 } END { print NR }' ~/count | head -n 1";

async fn counted(console: &mut Console) -> Result<u32, TestError> {
    let output = console.shell(CHECK).await?;
    output.parse().map_err(|_| output.into())
}

#[test]
#[ignore = "needs KVM"]
fn running_vms_move_between_hosts_without_noticing() -> TestResult {
    run(async {
        let (hosts, [from, to]) = pair().await?;
        let [a, b] = &hosts;
        let mut vm = cirros(120);
        vm.status = WorkloadStatus::Running;
        if let Some(hardware) = &mut vm.vm {
            hardware.encrypt_disks = true;
            hardware.cpu = CpuModel::Portable;
            hardware.nics.push(user_nic("net1"));
            hardware.dynamic_memory = Some(DynamicMemory {
                max_mib: 1280,
                target_mib: 256,
            });
        }
        from.define_workload(&vm).await?;
        from.provision_workload(120, vm.id, Some(&provisioning()))
            .await?;
        from.start_workload(120, vm.id).await?;
        let mut console = a.serial(&vm).await?;
        console.login().await?;
        // The hardware is not the same as after a fresh start any more.
        from.detach_device(120, vm.id, "net0").await?;
        for (id, pool) in [("disk1", "slow"), ("disk2", "shared")] {
            let disk = VmDevice::Disk(DiskSpec {
                id: id.to_owned(),
                size_gib: 1,
                pool: pool.to_owned(),
                bus: DiskBus::default(),
                source: None,
            });
            from.attach_device(120, vm.id, &disk).await?;
        }
        from.resize_memory(120, vm.id, 512).await?;
        console.wait_for_path("/sys/block/sdc/size").await?;
        let fill = "sudo sh -c 'dd if=/dev/urandom of=/run/data bs=1M count=20 2>/dev/null; \
                    for d in sdb sdc; do dd if=/run/data of=/dev/$d bs=1M conv=fsync 2>/dev/null; \
                    done'";
        console.shell(fill).await?;
        let sum = "sudo sh -c 'md5sum < /run/data; for d in sdb sdc; do \
                   dd if=/dev/$d bs=1M count=20 iflag=direct 2>/dev/null | md5sum; done' | uniq -c";
        let before = console.shell(sum).await?;
        assert!(before.starts_with('3'), "{before}");
        let boot = console.shell("cat /proc/sys/kernel/random/boot_id").await?;
        console.shell(COUNT).await?;
        assert!(from.workload_usage(120, vm.id).await?.memory_bytes > 1 << 20);

        // A migration that breaks off at any point leaves the VM as it was.
        for broken in ["disk1", "memory"] {
            step(broken);
            let offer = offer(&from, &vm).await?;
            to.accept_migration(&offer).await?;
            step("accepted");
            let sent = from
                .send_migration(&offer, link(&to, &vm, Some(broken)), Arc::default())
                .await;
            let err = sent.err().ok_or("the migration did not fail")?.to_string();
            assert!(err.contains("unplugged"), "{broken}: {err}");
            step("failed");
            from.resume_workload(120, vm.id).await?;
            step("resumed");
            to.release_workload(&offer.workload).await?;
            assert!(to.traces().await?.is_empty());
            assert_eq!(
                from.runtime_state(120).await?,
                Some(WorkloadStatus::Running)
            );
        }
        step("cancel");
        {
            let offer = offer(&from, &vm).await?;
            to.accept_migration(&offer).await?;
            step("accepted");
            let sending = from.send_migration(&offer, link(&to, &vm, None), Arc::default());
            let cut = tokio::time::timeout(Duration::from_millis(700), sending).await;
            assert!(cut.is_err(), "the migration was too fast to be cancelled");
            step("cut");
            // Called off by a new daemon.
            let again = a.daemon().await?;
            again.define_workload(&offer.workload).await?;
            step("defined");
            again.resume_workload(120, vm.id).await?;
            step("resumed");
            to.release_workload(&offer.workload).await?;
        }
        let reached = counted(&mut console).await?;
        step("move");
        let moved = hand_over(&from, &to, &vm).await;
        if moved.is_err() {
            logs(&hosts, &vm);
        }
        let mut vm = moved?;
        drop(console);
        let mut console = b.serial(&vm).await?;
        console.shell("true").await?;
        let same = console.shell("cat /proc/sys/kernel/random/boot_id").await?;
        assert_eq!(same, boot);
        assert!(counted(&mut console).await? >= reached);
        assert_eq!(console.shell(sum).await?, before);

        // It can go on changing and move back.
        to.detach_device(120, vm.id, "net1").await?;
        to.attach_device(120, vm.id, &VmDevice::Nic(user_nic("net2")))
            .await?;
        if let Some(hardware) = &mut vm.vm {
            hardware.nics.clear();
        }
        let vm = hand_over(&to, &from, &vm).await?;
        drop(console);
        let mut console = a.serial(&vm).await?;
        assert_eq!(console.shell(sum).await?, before);
        let reached = counted(&mut console).await?;
        from.stop_workload(120, vm.id, StopMode::Force, 10).await?;

        // The disks have everything the guest had written.
        let count = run_once(a, &from, &vm, CHECK).await?;
        assert!(count.parse::<u32>()? >= reached, "{count} of {reached}");
        from.delete_workload(120, vm.id).await?;
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn stopped_vms_and_templates_move_between_hosts() -> TestResult {
    run(async {
        let ([_a, b], [from, to]) = pair().await?;
        let mut vm = cirros(121);
        if let Some(hardware) = &mut vm.vm {
            hardware.encrypt_disks = true;
            hardware.disks.push(DiskSpec {
                id: "disk1".to_owned(),
                size_gib: 1,
                pool: "shared".to_owned(),
                bus: DiskBus::default(),
                source: None,
            });
        }
        from.define_workload(&vm).await?;
        from.provision_workload(121, vm.id, Some(&provisioning()))
            .await?;
        let broken = offer(&from, &vm).await?;
        to.accept_migration(&broken).await?;
        let sent = from
            .send_migration(&broken, link(&to, &vm, Some("disk0")), Arc::default())
            .await;
        assert!(sent.is_err_and(|err| err.to_string().contains("unplugged")));
        from.resume_workload(121, vm.id).await?;
        to.release_workload(&broken.workload).await?;

        let vm = hand_over(&from, &to, &vm).await?;
        assert!(b.image(&vm, "disk0", "fast").exists());
        let written = run_once(&b, &to, &vm, "echo hello > ~/marker; cat ~/marker").await?;
        assert_eq!(written, "hello");
        let vm = hand_over(&to, &from, &vm).await?;
        from.delete_workload(121, vm.id).await?;

        let template = cirros(122);
        from.define_workload(&template).await?;
        from.provision_workload(122, template.id, None).await?;
        from.convert_to_template(122, template.id).await?;
        let mut template = hand_over(&from, &to, &template).await?;
        template.status = WorkloadStatus::Stopped;
        let clone = cloned_from(&template, 123, "fast", true);
        to.define_workload(&clone).await?;
        to.provision_workload(123, clone.id, None).await?;
        // The clone needs it.
        assert!(to.offer_migration(122, template.id).await.is_err());
        Ok(())
    })
}

#[test]
#[ignore = "needs KVM"]
fn shielded_vms_move_and_can_be_taken_over() -> TestResult {
    run(async {
        let ([a, _b], [from, to]) = pair().await?;
        let mut vm = cirros(124);
        vm.shielded_vtpm = true;
        if let Some(hardware) = &mut vm.vm {
            hardware.firmware = None;
            for disk in &mut hardware.disks {
                disk.pool = "shared".to_owned();
            }
        }
        from.define_workload(&vm).await?;
        from.provision_workload(124, vm.id, None).await?;
        from.start_workload(124, vm.id).await?;
        let vm = hand_over(&from, &to, &vm).await?;
        assert_eq!(to.runtime_state(124).await?, Some(WorkloadStatus::Running));
        assert!(a.image(&vm, "disk0", "shared").exists());

        // The TPM keeps its state after the next start and on yet another host.
        to.stop_workload(124, vm.id, StopMode::Force, 10).await?;
        to.start_workload(124, vm.id).await?;
        to.stop_workload(124, vm.id, StopMode::Force, 10).await?;
        let files = to.host_files(124, vm.id).await?;
        let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
        assert!(names.contains(&"firmware-vars.fd"), "{names:?}");
        assert!(
            names.iter().any(|name| name.starts_with("tpm/")),
            "{names:?}"
        );
        from.adopt_workload(&vm, &files).await?;
        from.start_workload(124, vm.id).await?;
        assert_eq!(from.host_files(124, vm.id).await?.len(), files.len());
        from.stop_workload(124, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}

async fn copy(from: &mut BoxedDisk, to: &mut BoxedDisk) -> TestResult {
    let mut buffer = vec![0; 4 << 20];
    assert_eq!(from.size(), to.size());
    for offset in (0..from.size()).step_by(buffer.len()) {
        from.read(offset, &mut buffer).await?;
        if buffer.iter().all(|byte| *byte == 0) {
            to.write_zeroes(offset, buffer.len()).await?;
        } else {
            to.write(offset, &buffer).await?;
        }
    }
    from.finish().await?;
    Ok(to.finish().await?)
}

/// Everything the API does to create a workload from a copy.
async fn copy_all(from: &KvmBackend, to: &KvmBackend, vm: &Workload) -> TestResult {
    let mut offer = from.begin_export(vm.vmid, vm.id).await?;
    offer.restored = true;
    for disk in &mut offer.disks {
        disk.shared = false;
    }
    fill(from, to, &offer).await
}

async fn fill(from: &KvmBackend, to: &KvmBackend, offer: &MigrationOffer) -> TestResult {
    let (vmid, id) = (offer.workload.vmid, offer.workload.id);
    to.accept_migration(offer).await?;
    for disk in &offer.disks {
        let mut content = from.open_export(vmid, id, &disk.id).await?;
        let mut restored = to.open_restore(vmid, id, &disk.id).await?;
        copy(&mut content, &mut restored).await?;
    }
    from.end_export(vmid, id).await?;
    to.finish_migration(&offer.workload).await?;
    Ok(to.define_workload(&offer.workload).await?)
}

#[test]
#[ignore = "needs KVM"]
fn disks_are_copied_as_they_were_at_one_moment() -> TestResult {
    run(async {
        let ([a, b], [from, to]) = pair().await?;
        let mut vm = cirros(125);
        if let Some(hardware) = &mut vm.vm {
            hardware.encrypt_disks = true;
            hardware.disks.push(DiskSpec {
                id: "disk1".to_owned(),
                size_gib: 1,
                pool: "slow".to_owned(),
                bus: DiskBus::default(),
                source: None,
            });
        }
        from.define_workload(&vm).await?;
        from.provision_workload(125, vm.id, Some(&provisioning()))
            .await?;
        from.start_workload(125, vm.id).await?;
        let mut console = a.serial(&vm).await?;
        console.login().await?;
        let fill_disk = |word: &str| {
            format!(
                "echo {word} > ~/marker; sync; yes {word} | sudo dd of=/dev/sdb bs=1M count=30 \
                 iflag=fullblock conv=fsync 2>/dev/null; true"
            )
        };
        step("booted");
        console.shell(&fill_disk("early")).await?;
        step("filled");
        let mut offer = from.begin_export(125, vm.id).await?;
        // The guest overwrites everything before anybody has read it.
        step("frozen");
        console.shell(&fill_disk("later")).await?;
        step("overwritten");
        offer.restored = true;
        fill(&from, &to, &offer).await?;
        from.end_export(125, vm.id).await?;
        step("copied");
        let dir = a.vm_dir(&vm);
        assert!(!dir.join("disk0.scratch").exists() && !dir.join("disks.then").exists());

        let look = "echo $(cat ~/marker) $(sudo dd if=/dev/sdb bs=1M count=30 2>/dev/null | uniq)";
        assert_eq!(console.shell(look).await?, "later later");
        assert_eq!(run_once(&b, &to, &vm, look).await?, "early early");
        step("the copy is right");
        to.delete_workload(125, vm.id).await?;

        // A copy that is held no longer cannot be mistaken for a complete one.
        from.begin_export(125, vm.id).await?;
        from.stop_workload(125, vm.id, StopMode::Force, 10).await?;
        assert!(from.open_export(125, vm.id, "disk0").await.is_err());
        drop(console);

        // Without the guest it is simpler.
        copy_all(&from, &to, &vm).await?;
        step("copied again");
        assert_eq!(run_once(&b, &to, &vm, look).await?, "later later");
        Ok(())
    })
}
