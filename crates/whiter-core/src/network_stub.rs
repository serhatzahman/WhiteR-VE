//! Simulated networking of the host, for tests and development.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::{
    AddressService, CoreError, CoreResult, FlowEvent, Network, NetworkBackend, TailnetServe,
    TailnetSettings, TailnetStatus, Tunnel, TunnelPeerStatus, Workload,
};

/// What the last calls asked for.
#[derive(Debug, Clone, Default)]
pub struct StubNetworkState {
    pub networks: BTreeMap<String, Network>,
    pub tunnels: BTreeMap<String, Tunnel>,
    /// By network.
    pub addresses: BTreeMap<String, AddressService>,
    /// Workloads whose rules are in effect.
    pub firewall: Vec<Workload>,
    pub traffic: Vec<Workload>,
    pub tailnet: Option<TailnetSettings>,
    pub served: Vec<TailnetServe>,
    /// Reason for which every change fails.
    pub refusal: Option<String>,
}

/// Only remembers what it is told. No interface or rule ever exists.
#[derive(Debug)]
pub struct StubNetworkBackend {
    state: Mutex<StubNetworkState>,
    flows: broadcast::Sender<FlowEvent>,
}

impl Default for StubNetworkBackend {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            flows: broadcast::channel(64).0,
        }
    }
}

impl StubNetworkBackend {
    fn state(&self) -> MutexGuard<'_, StubNetworkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn snapshot(&self) -> StubNetworkState {
        self.state().clone()
    }

    /// Lets all changes fail from now on, or work again.
    pub fn refuse(&self, reason: Option<&str>) {
        self.state().refusal = reason.map(str::to_owned);
    }

    /// State for a change, unless changes are refused.
    fn change(&self) -> CoreResult<MutexGuard<'_, StubNetworkState>> {
        let state = self.state();
        match &state.refusal {
            Some(reason) => Err(CoreError::Hypervisor(reason.clone())),
            None => Ok(state),
        }
    }

    /// Pretends that the firewall has decided something.
    pub fn report_flow(&self, event: FlowEvent) {
        let _ = self.flows.send(event);
    }
}

#[async_trait]
impl NetworkBackend for StubNetworkBackend {
    fn backend_name(&self) -> &'static str {
        "stub"
    }

    async fn apply_network(&self, network: &Network) -> CoreResult<()> {
        network.validate()?;
        let mut state = self.change()?;
        state.networks.insert(network.name.clone(), network.clone());
        Ok(())
    }

    async fn remove_network(&self, name: &str) -> CoreResult<()> {
        self.change()?.networks.remove(name);
        Ok(())
    }

    async fn apply_firewall(
        &self,
        _networks: &[Network],
        workloads: &[Workload],
    ) -> CoreResult<()> {
        self.change()?.firewall = workloads.to_vec();
        Ok(())
    }

    async fn serve_addresses(&self, service: &AddressService) -> CoreResult<()> {
        let mut state = self.change()?;
        state
            .addresses
            .insert(service.network.clone(), service.clone());
        Ok(())
    }

    async fn stop_addresses(&self, network: &str) {
        self.state().addresses.remove(network);
    }

    async fn apply_traffic(&self, workloads: &[Workload]) -> CoreResult<()> {
        self.change()?.traffic = workloads.to_vec();
        Ok(())
    }

    fn flows(&self) -> broadcast::Receiver<FlowEvent> {
        self.flows.subscribe()
    }

    async fn is_neighbor(&self, _address: IpAddr, _macs: &[&str]) -> CoreResult<bool> {
        Ok(true)
    }

    async fn apply_tunnel(&self, tunnel: &Tunnel, _private_key: &str) -> CoreResult<()> {
        tunnel.validate()?;
        let mut state = self.change()?;
        state.tunnels.insert(tunnel.name.clone(), tunnel.clone());
        Ok(())
    }

    async fn remove_tunnel(&self, name: &str) -> CoreResult<()> {
        self.change()?.tunnels.remove(name);
        Ok(())
    }

    async fn tunnel_status(&self, tunnel: &Tunnel) -> CoreResult<Vec<TunnelPeerStatus>> {
        let peers = tunnel.peers.iter().map(|peer| TunnelPeerStatus {
            name: peer.name.clone(),
            public_key: peer.public_key.clone(),
            endpoint: peer.endpoint.clone(),
            last_handshake: None,
            received_bytes: 0,
            sent_bytes: 0,
        });
        Ok(peers.collect())
    }

    async fn tailnet_status(&self) -> CoreResult<TailnetStatus> {
        let is_member = self.state().tailnet.is_some();
        Ok(TailnetStatus {
            state: if is_member { "Running" } else { "NeedsLogin" }.to_owned(),
            addresses: is_member
                .then_some(Ipv4Addr::new(100, 64, 0, 1).into())
                .into_iter()
                .collect(),
            ..TailnetStatus::default()
        })
    }

    async fn join_tailnet(
        &self,
        settings: &TailnetSettings,
        auth_key: Option<&str>,
    ) -> CoreResult<()> {
        settings.validate()?;
        let mut state = self.change()?;
        if state.tailnet.is_none() && auth_key.is_none() {
            return Err(CoreError::Conflict(
                "an auth key is needed to join a tailnet".to_owned(),
            ));
        }
        state.tailnet = Some(settings.clone());
        Ok(())
    }

    async fn leave_tailnet(&self) -> CoreResult<()> {
        let mut state = self.change()?;
        state.tailnet = None;
        state.served.clear();
        Ok(())
    }

    async fn serve_in_tailnet(&self, services: &[TailnetServe]) -> CoreResult<()> {
        self.change()?.served = services.to_vec();
        Ok(())
    }
}
