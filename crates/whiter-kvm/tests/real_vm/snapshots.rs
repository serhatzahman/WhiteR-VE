//! Snapshots of VMs whose disks are in different kinds of storage at the same time.

use whiter_core::{DiskSpec, SnapshotContent};
use whiter_kvm::qmp::QmpClient;

use super::{
    BTreeMap, Console, CoreError, Host, HypervisorBackend, StopMode, TestError, TestResult,
    UnixStream, cirros, cirros_disk, provisioning, run,
};

/// Writes to a file on the first disk and directly to all others, which are recognized by their
/// size of 2 GiB.
const EXTRA_DISKS: &str = "for s in $(grep -lx 4194304 /sys/block/*/size); do \
                           d=/dev/$(basename $(dirname $s));";

async fn write(console: &mut Console, text: &str) -> TestResult {
    let raw = format!("echo {text} | sudo dd of=$d bs=512 conv=sync,fsync 2>/dev/null");
    let command = format!("echo {text} > ~/marker; sync; {EXTRA_DISKS} {raw}; done");
    console.shell(&command).await.map(|_| ())
}

/// What each disk contains.
async fn read(console: &mut Console) -> Result<Vec<String>, TestError> {
    let raw = "sudo dd if=$d bs=512 count=1 2>/dev/null | head -n 1";
    let command = format!("cat ~/marker; {EXTRA_DISKS} {raw}; done");
    let output = console.shell(&command).await?;
    Ok(output.lines().map(str::to_owned).collect())
}

async fn exercise(vmid: u32, encrypted: bool) -> TestResult {
    let host = Host::new()?;
    let kvm = host.daemon().await?;
    let mut vm = cirros(vmid);
    let extra = host.config.pools.keys().filter(|pool| *pool != "fast");
    let extra: Vec<DiskSpec> = extra
        .enumerate()
        .map(|(index, pool)| DiskSpec {
            id: format!("disk{}", index + 1),
            size_gib: 2,
            pool: pool.clone(),
            source: None,
            ..cirros_disk()
        })
        .collect();
    let count = extra.len() + 1;
    if let Some(hardware) = &mut vm.vm {
        hardware.encrypt_disks = encrypted;
        hardware.disks.extend(extra);
    }
    kvm.define_workload(&vm).await?;
    kvm.provision_workload(vmid, vm.id, Some(&provisioning()))
        .await?;
    kvm.start_workload(vmid, vm.id).await?;
    let mut console = host.serial(&vm).await?;
    console.login().await?;

    write(&mut console, "one").await?;
    assert_eq!(read(&mut console).await?, vec!["one"; count]);
    let taken = kvm.take_snapshot(vmid, vm.id, "one").await?;
    // There is no agent in the guest.
    assert_eq!(taken.content, SnapshotContent::PowerLoss);
    assert_eq!(taken.disks.len(), count);
    write(&mut console, "two").await?;
    assert_eq!(read(&mut console).await?, vec!["two"; count]);
    kvm.take_snapshot(vmid, vm.id, "two").await?;
    assert!(kvm.take_snapshot(vmid, vm.id, "two").await.is_err());
    write(&mut console, "three").await?;
    let refused = kvm
        .restore_snapshot(vmid, vm.id, "one", &taken.disks, None)
        .await;
    assert!(matches!(refused, Err(CoreError::Conflict(_))));

    // Going back to an older one works everywhere once there is no newer one.
    kvm.delete_snapshot(vmid, vm.id, "two").await?;
    kvm.delete_snapshot(vmid, vm.id, "two").await?;
    assert_eq!(read(&mut console).await?, vec!["three"; count]);
    kvm.stop_workload(vmid, vm.id, StopMode::Force, 10).await?;
    kvm.restore_snapshot(vmid, vm.id, "one", &taken.disks, None)
        .await?;
    let missing = kvm
        .restore_snapshot(vmid, vm.id, "two", &taken.disks, None)
        .await;
    assert!(matches!(missing, Err(CoreError::NotFound(_))));

    kvm.start_workload(vmid, vm.id).await?;
    let mut console = host.serial(&vm).await?;
    console.login().await?;
    assert_eq!(read(&mut console).await?, vec!["one"; count]);
    kvm.stop_workload(vmid, vm.id, StopMode::Force, 10).await?;

    let taken = kvm.take_snapshot(vmid, vm.id, "off").await?;
    assert_eq!(taken.content, SnapshotContent::Stopped);
    kvm.delete_snapshot(vmid, vm.id, "one").await?;
    // The one that is left goes together with the workload.
    kvm.delete_workload(vmid, vm.id).await?;
    let left: BTreeMap<_, _> = ["fast", "slow"]
        .into_iter()
        .map(|pool| {
            let files = std::fs::read_dir(host.dir.path().join(pool))?;
            Ok((pool, files.count()))
        })
        .collect::<std::io::Result<_>>()?;
    assert!(left.values().all(|files| *files == 0), "{left:?}");
    Ok(())
}

#[test]
#[ignore = "needs KVM"]
fn snapshots_go_back_on_all_kinds_of_storage() -> TestResult {
    run(exercise(120, false))
}

#[test]
#[ignore = "needs KVM"]
fn snapshots_of_encrypted_disks_go_back() -> TestResult {
    run(exercise(121, true))
}

#[test]
#[ignore = "needs KVM"]
fn a_guest_paused_for_a_snapshot_is_continued_by_the_next_daemon() -> TestResult {
    run(async {
        let host = Host::new()?;
        let kvm = host.daemon().await?;
        let vm = cirros(122);
        kvm.define_workload(&vm).await?;
        kvm.provision_workload(122, vm.id, Some(&provisioning()))
            .await?;
        kvm.start_workload(122, vm.id).await?;
        let mut console = host.serial(&vm).await?;
        console.login().await?;
        let stream = UnixStream::connect(host.vm_dir(&vm).join("qmp.sock")).await?;
        let mut qmp = QmpClient::handshake(stream).await?;
        qmp.execute("stop", None).await?;
        drop(qmp);
        std::fs::write(host.vm_dir(&vm).join("paused"), b"")?;
        drop(kvm);
        let kvm = host.daemon().await?;
        kvm.define_workload(&vm).await?;
        assert!(!host.vm_dir(&vm).join("paused").exists());
        assert_eq!(console.shell("echo alive").await?, "alive");
        kvm.stop_workload(122, vm.id, StopMode::Force, 10).await?;
        Ok(())
    })
}
