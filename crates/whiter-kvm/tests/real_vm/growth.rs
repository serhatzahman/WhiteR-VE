//! Larger disks, and copies of snapshots, in all kinds of storage at the same time.

use whiter_core::{DiskSource, DiskSpec};

use super::{
    Console, CoreError, Host, HypervisorBackend, StopMode, TestResult, Workload, cirros,
    cirros_disk, provisioning, run,
};

const MARK: &str = "for d in /dev/sd[b-z]; do echo";
const SHOW: &str = "for d in /dev/sd[b-z]; do sudo dd if=$d bs=512 count=1 2>/dev/null \
                    | head -n 1; done";

fn extra_disks(host: &Host) -> Vec<DiskSpec> {
    let pools = host.config.pools.keys().filter(|pool| *pool != "fast");
    pools
        .enumerate()
        .map(|(index, pool)| DiskSpec {
            id: format!("disk{}", index + 1),
            size_gib: 1,
            pool: pool.clone(),
            source: None,
            ..cirros_disk()
        })
        .collect()
}

async fn boot(
    host: &Host,
    kvm: &impl HypervisorBackend,
    vm: &Workload,
) -> Result<Console, super::TestError> {
    kvm.start_workload(vm.vmid, vm.id).await?;
    let mut console = host.serial(vm).await?;
    console.login().await?;
    Ok(console)
}

/// The guest may name its disks in any order, so the lines are sorted.
async fn lines(console: &mut Console, command: &str) -> Result<Vec<String>, super::TestError> {
    let output = console.shell(command).await?;
    let mut lines: Vec<String> = output.lines().map(str::to_owned).collect();
    lines.sort();
    Ok(lines)
}

async fn grow(vmid: u32, encrypted: bool) -> TestResult {
    let host = Host::new()?;
    let kvm = host.daemon().await?;
    let mut vm = cirros(vmid);
    let extra = extra_disks(&host);
    if let Some(hardware) = &mut vm.vm {
        hardware.encrypt_disks = encrypted;
        hardware.disks.extend(extra.clone());
    }
    kvm.define_workload(&vm).await?;
    kvm.provision_workload(vmid, vm.id, Some(&provisioning()))
        .await?;
    let mut console = boot(&host, &kvm, &vm).await?;
    let mark = format!("{MARK} kept | sudo dd of=$d bs=512 conv=sync,fsync 2>/dev/null; done");
    console.shell(&mark).await?;

    let mut running = vec!["2097152"; extra.len()];
    for (disk, sectors) in extra.iter().zip(&mut running) {
        let grown = kvm.grow_disk(vmid, vm.id, &disk.id, 2).await;
        if encrypted && disk.pool != "slow" {
            assert!(matches!(grown, Err(CoreError::Conflict(_))), "{grown:?}");
        } else {
            grown?;
            // An attempt that was interrupted is repeated.
            kvm.grow_disk(vmid, vm.id, &disk.id, 2).await?;
            *sectors = "4194304";
        }
    }
    running.sort_unstable();
    let sizes = "cat /sys/block/sd[b-z]/size";
    assert_eq!(lines(&mut console, sizes).await?, running);
    // The new space can be used at once.
    let tail = "for s in $(ls -d /sys/block/sd[b-z]); do n=$(cat $s/size); \
                echo end | sudo dd of=/dev/$(basename $s) bs=512 seek=$((n - 1)) \
                conv=sync,fsync 2>&1 | grep -c error; done";
    assert_eq!(lines(&mut console, tail).await?, vec!["0"; extra.len()]);

    kvm.stop_workload(vmid, vm.id, StopMode::Force, 10).await?;
    for disk in &extra {
        kvm.grow_disk(vmid, vm.id, &disk.id, 3).await?;
        assert!(kvm.grow_disk(vmid, vm.id, "disk99", 3).await.is_err());
    }
    let mut console = boot(&host, &kvm, &vm).await?;
    assert_eq!(
        lines(&mut console, sizes).await?,
        vec!["6291456"; extra.len()]
    );
    assert_eq!(lines(&mut console, SHOW).await?, vec!["kept"; extra.len()]);
    kvm.stop_workload(vmid, vm.id, StopMode::Force, 10).await?;
    kvm.delete_workload(vmid, vm.id).await?;
    Ok(())
}

#[test]
#[ignore = "needs KVM"]
fn disks_grow_in_every_kind_of_storage() -> TestResult {
    run(grow(130, false))
}

#[test]
#[ignore = "needs KVM"]
fn encrypted_disks_grow_in_every_kind_of_storage() -> TestResult {
    run(grow(131, true))
}

#[test]
#[ignore = "needs KVM"]
fn a_snapshot_becomes_a_new_vm_while_the_old_one_runs() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let mut vm = cirros(132);
        let extra = extra_disks(&host);
        if let Some(hardware) = &mut vm.vm {
            hardware.disks.extend(extra.clone());
        }
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(132, vm.id, Some(&provisioning()))
            .await?;
        let mut console = boot(&host, &kvm, &vm).await?;
        let mark = |text: &str| {
            format!("{MARK} {text} | sudo dd of=$d bs=512 conv=sync,fsync 2>/dev/null; done")
        };
        console.shell(&mark("one")).await?;
        console.shell("echo one > ~/marker; sync").await?;
        kvm.take_snapshot(132, vm.id, "one").await?;
        console.shell(&mark("two")).await?;
        console.shell("echo two > ~/marker; sync").await?;

        let mut copy = cirros(133);
        copy.vm.clone_from(&vm.vm);
        for disk in copy.vm.iter_mut().flat_map(|vm| &mut vm.disks) {
            disk.source = Some(DiskSource::Clone {
                vmid: 132,
                workload_id: vm.id,
                disk_id: disk.id.clone(),
                pool: disk.pool.clone(),
                linked: false,
                snapshot: Some("one".to_owned()),
            });
        }
        kvm.define_workload(&copy).await?;
        kvm.provision_workload(133, copy.id, Some(&provisioning()))
            .await?;
        // Both live on without each other.
        kvm.delete_snapshot(132, vm.id, "one").await?;
        let mut other = boot(&host, &kvm, &copy).await?;
        assert_eq!(other.shell("cat ~/marker").await?, "one");
        assert_eq!(lines(&mut other, SHOW).await?, vec!["one"; extra.len()]);
        assert_eq!(console.shell("cat ~/marker").await?, "two");
        assert_eq!(lines(&mut console, SHOW).await?, vec!["two"; extra.len()]);
        for workload in [&vm, &copy] {
            kvm.stop_workload(workload.vmid, workload.id, StopMode::Force, 10)
                .await?;
            kvm.delete_workload(workload.vmid, workload.id).await?;
        }
        Ok(())
    })
}
