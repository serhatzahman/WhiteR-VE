//! WireGuard inside the program. It needs neither rights on the device nor another program, and
//! nothing but this program can use it.
//!
//! Every connection that has to go through the tunnel enters at a local SOCKS door
//! ([`socks`]), becomes TCP packets ([`stack`]) and leaves encrypted ([`peer`]).

mod config;
mod peer;
mod socks;
mod stack;

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinSet;
use whiter_core::{IpPrefix, generate_tunnel_keys};
use zeroize::Zeroizing;

use self::peer::Peer;
use self::socks::Door;
use self::stack::Stack;
use crate::{ApiRequest, ClientError, Method, TunnelState, WhiteRClient};

pub use self::config::TunnelConfig;

const MAX_WAITING: usize = 1024;
/// Shorter naps only cost energy.
const SHORTEST_NAP: Duration = Duration::from_millis(1);
/// How many addresses are tried before a network counts as full.
const MAX_TRIED: u32 = 65534;

/// Which addresses are on the other side.
struct Network {
    reachable: Vec<IpPrefix>,
    stack: Arc<Stack>,
}

struct Running {
    door: Door,
    network: Arc<Network>,
    /// Ends when nobody uses the tunnel any more, and all connections with it.
    _tasks: JoinSet<()>,
}

/// A tunnel that is ready. It connects as soon as something is sent.
#[derive(Clone)]
pub struct Tunnel(Arc<Running>);

/// Two of the same would take the answers away from each other.
static RUNNING: Mutex<BTreeMap<[u8; 32], Weak<Running>>> = Mutex::const_new(BTreeMap::new());

trait Stream: AsyncRead + AsyncWrite + Send {}
impl<T: AsyncRead + AsyncWrite + Send> Stream for T {}

impl Network {
    fn has(&self, address: IpAddr) -> bool {
        let mut reachable = self.reachable.iter();
        reachable.any(|network| network.contains(address))
    }
}

/// Goes through the tunnel if the address is on the other side, and past it otherwise.
async fn dial(network: &Network, host: &str, port: u16) -> io::Result<Pin<Box<dyn Stream>>> {
    let mut problem = io::Error::from(io::ErrorKind::HostUnreachable);
    let host = host.trim_matches(['[', ']']);
    for address in lookup_host((host, port)).await? {
        let connected: io::Result<Pin<Box<dyn Stream>>> = if network.has(address.ip()) {
            let stream = network.stack.connect(address).await;
            stream.map(|stream| Box::pin(stream) as _)
        } else {
            let stream = TcpStream::connect(address).await;
            stream.map(|stream| {
                let _ = stream.set_nodelay(true);
                Box::pin(stream) as _
            })
        };
        match connected {
            Ok(stream) => return Ok(stream),
            Err(err) => problem = err,
        }
    }
    Err(problem)
}

/// Where a packet wants to go.
fn destination(packet: &[u8]) -> Option<IpAddr> {
    match packet.first()? >> 4 {
        4 => {
            let address = <[u8; 4]>::try_from(packet.get(16..20)?).ok()?;
            Some(Ipv4Addr::from(address).into())
        }
        6 => {
            let address = <[u8; 16]>::try_from(packet.get(24..40)?).ok()?;
            Some(Ipv6Addr::from(address).into())
        }
        _ => None,
    }
}

type Exits = Vec<(IpPrefix, mpsc::Sender<Vec<u8>>)>;

/// Gives packets of the stack to the peers. The first exit that fits is the most exact one.
async fn drive(stack: Arc<Stack>, exits: Exits) {
    loop {
        let step = stack.step();
        for packet in step.outgoing {
            let Some(address) = destination(&packet) else {
                continue;
            };
            let exit = exits.iter().find(|(network, _)| network.contains(address));
            if let Some((_, peer)) = exit {
                // What does not fit is sent again later.
                let _ = peer.try_send(packet);
            }
        }
        match step.next {
            Some(next) => {
                let nap = next.max(SHORTEST_NAP);
                let _ = tokio::time::timeout(nap, stack.changed()).await;
            }
            None => stack.changed().await,
        }
    }
}

impl Tunnel {
    /// `configuration` is a file as `wg-quick` reads it. If the same tunnel is already open, it
    /// is used again.
    pub async fn open(configuration: &str) -> Result<Self, ClientError> {
        let digest: [u8; 32] = Sha256::digest(configuration.trim().as_bytes()).into();
        let mut running = RUNNING.lock().await;
        running.retain(|_, tunnel| tunnel.strong_count() > 0);
        if let Some(open) = running.get(&digest).and_then(Weak::upgrade) {
            return Ok(Self(open));
        }
        let tunnel = Self::start(configuration.parse()?).await?;
        running.insert(digest, Arc::downgrade(&tunnel.0));
        Ok(tunnel)
    }

    async fn start(config: TunnelConfig) -> Result<Self, ClientError> {
        let failed = |err: io::Error| ClientError::Connection(err.to_string());
        let stack = Arc::new(Stack::new(&config.addresses, config.mtu));
        let mut tasks = JoinSet::new();
        let mut exits = Exits::new();
        for (index, peer) in (1..).zip(config.peers) {
            let (sender, receiver) = mpsc::channel(MAX_WAITING);
            let allowed = peer.allowed_ips.iter();
            exits.extend(allowed.map(|network| (*network, sender.clone())));
            let peer = Peer::new(
                &config.private_key,
                peer,
                index,
                Arc::clone(&stack),
                receiver,
            );
            tasks.spawn(peer.run());
        }
        exits.sort_by_key(|(network, _)| std::cmp::Reverse(network.length));
        let network = Arc::new(Network {
            reachable: exits.iter().map(|(network, _)| *network).collect(),
            stack: Arc::clone(&stack),
        });
        tasks.spawn(drive(stack, exits));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.map_err(failed)?;
        let door = Door::new(listener.local_addr().map_err(failed)?);
        tasks.spawn(socks::serve(listener, door.clone(), Arc::clone(&network)));
        Ok(Self(Arc::new(Running {
            door,
            network,
            _tasks: tasks,
        })))
    }

    /// Whether an address is only reachable through this tunnel. Names are not looked up.
    pub fn leads_to(&self, host: &str) -> bool {
        let address = host.trim_matches(['[', ']']).parse::<IpAddr>();
        address.is_ok_and(|address| self.0.network.has(address))
    }

    pub(crate) fn proxy(&self) -> Result<reqwest::Proxy, ClientError> {
        let door = &self.0.door;
        // The door looks up names itself.
        let proxy = reqwest::Proxy::all(format!("socks5h://{}", door.address))?;
        Ok(proxy.basic_auth(&door.username, &door.password))
    }
}

/// Connects through the tunnel if there is one and the address is on its other side.
pub async fn connect(tunnel: Option<&Tunnel>, host: &str, port: u16) -> io::Result<TcpStream> {
    match tunnel {
        Some(tunnel) => socks::connect(&tunnel.0.door, host, port).await,
        None => TcpStream::connect((host, port)).await,
    }
}

/// What a new device needs to reach a host from anywhere.
pub struct TunnelAccess {
    /// A file as `wg-quick` reads it, with the private key of the device.
    pub configuration: Zeroizing<String>,
    /// Address of the host in the tunnel.
    pub host: IpAddr,
}

/// The first address of the network that nobody has.
fn free_address(tunnel: &whiter_core::Tunnel) -> Option<IpAddr> {
    let network = tunnel.address.network();
    let is_free = |address: IpAddr| {
        let mut taken = tunnel.peers.iter().flat_map(|peer| &peer.allowed_ips);
        address != tunnel.address.address && !taken.any(|taken| taken.contains(address))
    };
    let mut candidates = (1..=MAX_TRIED).map_while(|number| {
        let address: IpAddr = match network.address {
            IpAddr::V4(first) => Ipv4Addr::from(u32::from(first).checked_add(number)?).into(),
            IpAddr::V6(first) => {
                Ipv6Addr::from(u128::from(first).checked_add(number.into())?).into()
            }
        };
        network.contains(address).then_some(address)
    });
    let found = candidates.find(|address| is_free(*address))?;
    // The last address of a network is for everyone in it.
    let is_last = match found {
        IpAddr::V4(address) => {
            let next = u32::from(address).checked_add(1).map(Ipv4Addr::from);
            !next.is_some_and(|next| network.contains(next.into()))
        }
        IpAddr::V6(_) => false,
    };
    (!is_last).then_some(found)
}

/// Adds the port of the tunnel if none was typed.
fn public_endpoint(typed: &str, port: u16) -> String {
    let typed = typed.trim();
    if typed.parse::<Ipv6Addr>().is_ok() {
        return format!("[{typed}]:{port}");
    }
    let has_port = typed.parse::<SocketAddr>().is_ok()
        || typed
            .rsplit_once(':')
            .is_some_and(|(host, _)| !host.starts_with('['));
    if has_port {
        typed.to_owned()
    } else {
        format!("{typed}:{port}")
    }
}

impl WhiteRClient {
    /// Lets a new device into a WireGuard network of the host that is connected. Only the device
    /// gets the private key. `public_address` is how the host is reached from outside.
    pub async fn add_tunnel_device(
        &self,
        tunnel: &str,
        device: &str,
        public_address: &str,
    ) -> Result<TunnelAccess, ClientError> {
        let known: Vec<TunnelState> = self.get(&["wireguard"]).await?;
        let known = known.into_iter().map(|state| state.tunnel);
        let mut tunnel = known
            .into_iter()
            .find(|known| known.name == tunnel)
            .ok_or_else(|| ClientError::Profile(format!("there is no tunnel '{tunnel}'")))?;
        let address = free_address(&tunnel).ok_or_else(|| {
            ClientError::Profile(format!("no address is free in {}", tunnel.address))
        })?;
        let (private_key, public_key) = generate_tunnel_keys();
        let endpoint = public_endpoint(public_address, tunnel.listen_port);
        // Before anything is changed.
        let configuration = config::write(
            &private_key,
            address,
            &tunnel.public_key,
            &endpoint,
            &tunnel.address.network(),
        )?;
        tunnel.peers.push(whiter_core::TunnelPeer {
            name: device.to_owned(),
            public_key,
            endpoint: None,
            allowed_ips: vec![IpPrefix {
                address,
                length: if address.is_ipv4() { 32 } else { 128 },
            }],
            keepalive_secs: None,
        });
        let body = serde_json::Value::from_iter([
            ("address", encoded(&tunnel.address)?),
            ("listen_port", encoded(&tunnel.listen_port)?),
            ("mtu", encoded(&tunnel.mtu)?),
            ("peers", encoded(&tunnel.peers)?),
        ]);
        let path = ["wireguard", tunnel.name.as_str()];
        self.call(&ApiRequest::new(Method::PUT, &path).body(body))
            .await?;
        Ok(TunnelAccess {
            configuration,
            host: tunnel.address.address,
        })
    }
}

fn encoded(value: &impl serde::Serialize) -> Result<serde_json::Value, ClientError> {
    serde_json::to_value(value).map_err(|err| ClientError::Profile(err.to_string()))
}

#[cfg(test)]
mod tests;
