//! Opens the backends for virtual machines, containers, and stacks.

use std::sync::Arc;

use anyhow::Context;
use tracing::{info, warn};
use whiter_container::disk::Disks;
use whiter_container::user_ids::UserIds;
use whiter_core::{
    CoreResult, HypervisorBackend, NetworkBackend, RoutingBackend, StateStore, UnavailableBackend,
    WorkloadKeys,
};
use whiter_kvm::KvmBackend;
use whiter_lxc::LxcBackend;
use whiter_net::{AllowedBridges, LinuxNetworkBackend};
use whiter_oci::OciBackend;

use crate::config::{DaemonArgs, HypervisorKind};

type Backend = Arc<dyn HypervisorBackend>;

/// Virtual machines are required unless only containers are wanted. Containers are an addition
/// that many hosts lack the programs for, so they are only reported as unavailable.
pub async fn open(
    args: &DaemonArgs,
    store: Arc<dyn StateStore>,
    bridges: &Arc<AllowedBridges>,
) -> anyhow::Result<Backend> {
    let keys: Arc<dyn WorkloadKeys> = store;
    let only_containers = args.hypervisor_kind() == HypervisorKind::Containers;
    let vms: Backend = if only_containers {
        Arc::new(UnavailableBackend::new(
            "virtual machines are disabled on this host",
        ))
    } else {
        let backend =
            KvmBackend::new(args.kvm_config(Arc::clone(bridges))?, Arc::clone(&keys)).await;
        Arc::new(backend.context(
            "failed to initialize KVM, --hypervisor containers or stub starts without it",
        )?)
    };

    let lxc = args.lxc_config(Arc::clone(bridges))?;
    let oci = args.oci_config()?;
    let user_ids = Arc::new(UserIds::new(vec![
        lxc.state_dir.clone(),
        oci.state_dir.clone(),
    ]));
    let disks = Disks::open(&args.pools()?, keys, &args.qemu_img, &args.qemu_nbd).await;
    let (containers, stacks) = match disks {
        Ok(disks) => {
            let disks = Arc::new(disks);
            let containers = LxcBackend::new(lxc, Arc::clone(&disks), Arc::clone(&user_ids)).await;
            let stacks = OciBackend::new(oci, disks, user_ids).await;
            (
                or_unavailable("system containers", containers),
                or_unavailable("Compose stacks", stacks),
            )
        }
        Err(err) => {
            let reason = format!("containers are not available on this host: {err}");
            warn!("{reason}");
            let unavailable: Backend = Arc::new(UnavailableBackend::new(reason));
            (Arc::clone(&unavailable), unavailable)
        }
    };
    if only_containers && [&containers, &stacks].iter().all(|b| is_unavailable(b)) {
        anyhow::bail!("this host can run neither virtual machines nor containers");
    }
    Ok(Arc::new(RoutingBackend::new(vms, containers, stacks)))
}

/// `None` if the host lacks the programs. Workloads with a firewall cannot be started then.
pub async fn open_network(
    args: &DaemonArgs,
    bridges: &Arc<AllowedBridges>,
) -> Option<Arc<dyn NetworkBackend>> {
    let reserved = vec![args.stack_range()];
    match LinuxNetworkBackend::new(Arc::clone(bridges), reserved).await {
        Ok(backend) => Some(Arc::new(backend)),
        Err(err) => {
            warn!("networks and firewalls are not available on this host: {err}");
            None
        }
    }
}

fn is_unavailable(backend: &Backend) -> bool {
    backend.backend_name() == UnavailableBackend::NAME
}

fn or_unavailable<B: HypervisorBackend + 'static>(what: &str, backend: CoreResult<B>) -> Backend {
    match backend {
        Ok(backend) => {
            info!(backend = backend.backend_name(), "{what} are available");
            Arc::new(backend)
        }
        Err(err) => {
            let reason = format!("{what} are not available on this host: {err}");
            warn!("{reason}");
            Arc::new(UnavailableBackend::new(reason))
        }
    }
}
