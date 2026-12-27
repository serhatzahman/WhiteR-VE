//! Who may see the web interface.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use whiter_core::{IpPrefix, NetworkBackend, StateStore, Tunnel};

/// Asking Tailscale starts a program, and its addresses hardly ever change.
const REMEMBER: Duration = Duration::from_secs(20);

/// Addresses that Tailscale and Headscale hand out.
const TAILNET: [IpPrefix; 2] = [
    IpPrefix {
        address: IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0)),
        length: 10,
    },
    IpPrefix {
        address: IpAddr::V6(Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0)),
        length: 48,
    },
];

/// From where the web interface can be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebAccess {
    /// Through Tailscale or WireGuard, and on the host itself.
    #[default]
    Vpn,
    /// From wherever the API can be reached.
    Lan,
    /// Not at all.
    Off,
}

impl WebAccess {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vpn => "vpn",
            Self::Lan => "lan",
            Self::Off => "off",
        }
    }
}

impl FromStr for WebAccess {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        [Self::Vpn, Self::Lan, Self::Off]
            .into_iter()
            .find(|access| access.name() == text)
            .ok_or_else(|| "expected vpn, lan, or off".to_owned())
    }
}

/// Decides for each connection.
pub struct Gate {
    access: WebAccess,
    store: Arc<dyn StateStore>,
    network: Option<Arc<dyn NetworkBackend>>,
    tailnet: Mutex<Option<(Instant, Vec<IpAddr>)>>,
}

impl Gate {
    pub fn new(
        access: WebAccess,
        store: Arc<dyn StateStore>,
        network: Option<Arc<dyn NetworkBackend>>,
    ) -> Self {
        Self {
            access,
            store,
            network,
            tailnet: Mutex::new(None),
        }
    }

    pub fn access(&self) -> WebAccess {
        self.access
    }

    /// `local` is the address of this host that the client has connected to. Anyone in the same
    /// network can send packets to any address of a Linux host, so that both have to fit. Answers
    /// to a forged address of the VPN go into the VPN, and no connection is made.
    pub(crate) async fn admits(&self, peer: IpAddr, local: Option<IpAddr>) -> bool {
        match self.access {
            WebAccess::Off => return false,
            WebAccess::Lan => return true,
            WebAccess::Vpn => {}
        }
        let peer = peer.to_canonical();
        if peer.is_loopback() {
            return true;
        }
        let Some(local) = local.map(|local| local.to_canonical()) else {
            return false;
        };
        let in_tailnet = |address| TAILNET.iter().any(|range| range.contains(address));
        if in_tailnet(peer) && in_tailnet(local) && self.is_tailnet_address(local).await {
            return true;
        }
        match self.store.list_tunnels() {
            Ok(tunnels) => tunnels.iter().any(|tunnel| connects(tunnel, peer, local)),
            Err(err) => {
                tracing::warn!(error = %err, "failed to read the WireGuard tunnels");
                false
            }
        }
    }

    /// Whether Tailscale has given this address to this host. Some internet providers use the same
    /// range for their customers.
    async fn is_tailnet_address(&self, local: IpAddr) -> bool {
        let Some(network) = &self.network else {
            return false;
        };
        let mut known = self.tailnet.lock().await;
        if let Some((at, addresses)) = &*known
            && at.elapsed() < REMEMBER
        {
            return addresses.contains(&local);
        }
        let addresses = match network.tailnet_status().await {
            Ok(status) => status.addresses,
            Err(err) => {
                tracing::debug!(error = %err, "failed to ask Tailscale for the addresses");
                Vec::new()
            }
        };
        let is_known = addresses.contains(&local);
        *known = Some((Instant::now(), addresses));
        is_known
    }
}

fn connects(tunnel: &Tunnel, peer: IpAddr, local: IpAddr) -> bool {
    let is_routed = |range: &IpPrefix| range.contains(peer);
    tunnel.address.address == local
        && (is_routed(&tunnel.address)
            || tunnel
                .peers
                .iter()
                .flat_map(|peer| &peer.allowed_ips)
                .any(is_routed))
}
