//! Networking of a Linux host.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Mutex, broadcast};
use tokio::task::JoinHandle;
use whiter_core::{
    AddressService, CoreResult, FlowEvent, IpPrefix, Network, NetworkBackend, TailnetServe,
    TailnetSettings, TailnetStatus, Tunnel, TunnelPeerStatus, Workload,
};
use whiter_storage::process::run;

use crate::addresses::AddressServers;
use crate::allowed::AllowedBridges;
use crate::traffic::Traffic;
use crate::{firewall, flows, link, networks, tailnet, tunnel};

const FLOW_CAPACITY: usize = 1024;
/// How long it takes at most until a neighbor has answered.
const NEIGHBOR_TIMEOUT: Duration = Duration::from_secs(1);
const NEIGHBOR_INTERVAL: Duration = Duration::from_millis(50);
/// Nothing usually listens there.
const DISCARD_PORT: u16 = 9;

/// Uses `ip`, `bridge`, `tc`, and `nft`, and `wg` and `tailscale` if they are needed.
pub struct LinuxNetworkBackend {
    bridges: Arc<AllowedBridges>,
    /// Addresses that networks cannot have.
    reserved: Vec<IpPrefix>,
    /// Only one change at a time.
    traffic: Mutex<Traffic>,
    addresses: Mutex<AddressServers>,
    links: Mutex<()>,
    tailnet: Mutex<()>,
    flows: broadcast::Sender<FlowEvent>,
    reader: JoinHandle<()>,
}

impl LinuxNetworkBackend {
    /// Fails if the host lacks a program. Has to be called within a runtime.
    pub async fn new(bridges: Arc<AllowedBridges>, reserved: Vec<IpPrefix>) -> CoreResult<Self> {
        for program in ["ip", "bridge", "tc"] {
            run(Path::new(program), &["-V"], None).await?;
        }
        run(Path::new("nft"), &["--version"], None).await?;
        let (flows, _) = broadcast::channel(FLOW_CAPACITY);
        let reader = tokio::spawn(flows::run(flows.clone()));
        Ok(Self {
            bridges,
            reserved,
            traffic: Mutex::default(),
            addresses: Mutex::default(),
            links: Mutex::default(),
            tailnet: Mutex::default(),
            flows,
            reader,
        })
    }
}

impl Drop for LinuxNetworkBackend {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[async_trait]
impl NetworkBackend for LinuxNetworkBackend {
    fn backend_name(&self) -> &'static str {
        "linux"
    }

    async fn apply_network(&self, network: &Network) -> CoreResult<()> {
        let _guard = self.links.lock().await;
        // Even if this fails, so that it is reported as a missing bridge and not as a forbidden one.
        self.bridges.insert(&network.name);
        networks::apply(network, &self.reserved).await
    }

    async fn remove_network(&self, name: &str) -> CoreResult<()> {
        let _guard = self.links.lock().await;
        networks::remove(name).await?;
        self.addresses.lock().await.stop(name).await;
        self.bridges.remove(name);
        Ok(())
    }

    async fn apply_firewall(&self, networks: &[Network], workloads: &[Workload]) -> CoreResult<()> {
        let script = firewall::compile(networks, workloads);
        run(Path::new("nft"), &["-f", "-"], Some(&script))
            .await
            .map(|_| ())
    }

    async fn serve_addresses(&self, service: &AddressService) -> CoreResult<()> {
        self.addresses.lock().await.serve(service).await
    }

    async fn stop_addresses(&self, network: &str) {
        self.addresses.lock().await.stop(network).await;
    }

    async fn apply_traffic(&self, workloads: &[Workload]) -> CoreResult<()> {
        self.traffic.lock().await.apply(workloads).await
    }

    fn flows(&self) -> broadcast::Receiver<FlowEvent> {
        self.flows.subscribe()
    }

    async fn is_neighbor(&self, address: IpAddr, macs: &[&str]) -> CoreResult<bool> {
        let deadline = tokio::time::Instant::now() + NEIGHBOR_TIMEOUT;
        let mut is_asked = false;
        loop {
            let known = link::neighbors(address).await?;
            if !known.is_empty() {
                let is_expected = |mac: &String| macs.iter().any(|m| m.eq_ignore_ascii_case(mac));
                return Ok(known.iter().all(is_expected));
            }
            if tokio::time::Instant::now() > deadline {
                return Ok(false);
            }
            if !is_asked {
                ask(address);
                is_asked = true;
            }
            tokio::time::sleep(NEIGHBOR_INTERVAL).await;
        }
    }

    async fn apply_tunnel(&self, tunnel: &Tunnel, private_key: &str) -> CoreResult<()> {
        let _guard = self.links.lock().await;
        tunnel::apply(tunnel, private_key).await
    }

    async fn remove_tunnel(&self, name: &str) -> CoreResult<()> {
        let _guard = self.links.lock().await;
        link::remove_own(name).await
    }

    async fn tunnel_status(&self, tunnel: &Tunnel) -> CoreResult<Vec<TunnelPeerStatus>> {
        tunnel::status(tunnel).await
    }

    async fn tailnet_status(&self) -> CoreResult<TailnetStatus> {
        tailnet::status().await
    }

    async fn join_tailnet(
        &self,
        settings: &TailnetSettings,
        auth_key: Option<&str>,
    ) -> CoreResult<()> {
        let _guard = self.tailnet.lock().await;
        tailnet::join(settings, auth_key).await
    }

    async fn leave_tailnet(&self) -> CoreResult<()> {
        let _guard = self.tailnet.lock().await;
        tailnet::leave().await
    }

    async fn serve_in_tailnet(&self, services: &[TailnetServe]) -> CoreResult<()> {
        let _guard = self.tailnet.lock().await;
        tailnet::serve(services).await
    }
}

/// Makes the kernel look for a neighbor by sending something. An address that cannot be reached
/// is not a neighbor either.
fn ask(address: IpAddr) {
    let any: IpAddr = if address.is_ipv4() {
        [0, 0, 0, 0].into()
    } else {
        [0u16; 8].into()
    };
    if let Ok(socket) = UdpSocket::bind(SocketAddr::new(any, 0)) {
        let _ = socket.send_to(&[], SocketAddr::new(address, DISCARD_PORT));
    }
}
