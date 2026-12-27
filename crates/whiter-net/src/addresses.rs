//! Servers for addresses (DHCP) and names (DNS), one pair for every network that has them.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::fd::AsRawFd;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use nix::sys::socket::{
    AddressFamily, SockFlag, SockType, SockaddrIn, bind, setsockopt, socket, sockopt,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{debug, warn};
use whiter_core::{AddressService, CoreError, CoreResult};

use crate::dns::{self, Decision};
use crate::{dhcp, link};

const DHCP_PORT: u16 = 67;
const DNS_PORT: u16 = 53;
const RESOLVER_CONFIG: &str = "/etc/resolv.conf";
const ETHERNET_MTU: u16 = 1500;
const MAX_PACKET: usize = u16::MAX as usize;
/// Questions of one network that others are asked at the same time.
const MAX_FORWARDED: usize = 256;
const MAX_CONNECTIONS: usize = 64;
/// How many of the name servers of the host are tried.
const MAX_SERVERS: usize = 3;
const SERVER_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);

/// What can change while the servers run.
struct Current {
    service: AddressService,
    mtu: Option<u16>,
}

type Shared = Arc<RwLock<Arc<Current>>>;

fn current(shared: &Shared) -> Arc<Current> {
    Arc::clone(&shared.read().unwrap_or_else(PoisonError::into_inner))
}

struct Servers {
    shared: Shared,
    /// The interface the sockets belong to.
    index: u32,
    tasks: JoinSet<()>,
}

impl Servers {
    fn start(name: &str, index: u32, now: Arc<Current>) -> CoreResult<Self> {
        let address = now.service.address;
        let failed = |what: &str| {
            let text = format!("cannot serve {what} in network {name}");
            move |err: io::Error| CoreError::Hypervisor(format!("{text}: {err}"))
        };
        let any = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DHCP_PORT);
        let addresses = udp_socket(name, any).map_err(failed("addresses"))?;
        let own = SocketAddrV4::new(address, DNS_PORT);
        let names = udp_socket(name, own).map_err(failed("names"))?;
        let long_names = tcp_listener(name, own).map_err(failed("names"))?;
        let shared: Shared = Arc::new(RwLock::new(now));
        let mut tasks = JoinSet::new();
        let network = name.to_owned();
        let give = give_addresses(addresses, Arc::clone(&shared));
        tasks.spawn(async move {
            if let Err(err) = give.await {
                warn!(network, error = %err, "the server for addresses has ended");
            }
        });
        let network = name.to_owned();
        let answer = answer_names(Arc::new(names), Arc::clone(&shared));
        tasks.spawn(async move {
            if let Err(err) = answer.await {
                warn!(network, error = %err, "the server for names has ended");
            }
        });
        tasks.spawn(accept(long_names, Arc::clone(&shared)));
        Ok(Self {
            shared,
            index,
            tasks,
        })
    }

    /// Whether the servers can go on with another service.
    fn fits(&mut self, index: u32, service: &AddressService) -> bool {
        // They only end after an error.
        self.index == index
            && self.tasks.try_join_next().is_none()
            && current(&self.shared).service.address == service.address
    }
}

/// The servers of all networks by name.
#[derive(Default)]
pub(crate) struct AddressServers(HashMap<String, Servers>);

impl AddressServers {
    pub(crate) async fn serve(&mut self, service: &AddressService) -> CoreResult<()> {
        let name = service.network.as_str();
        let Some(index) = link::index(name) else {
            self.stop(name).await;
            return link::conflict(format!("network {name} does not exist on this host"));
        };
        let now = Arc::new(Current {
            service: service.clone(),
            mtu: link::mtu(name).filter(|mtu| *mtu != ETHERNET_MTU),
        });
        if let Some(servers) = self.0.get_mut(name)
            && servers.fits(index, service)
        {
            *servers
                .shared
                .write()
                .unwrap_or_else(PoisonError::into_inner) = now;
            return Ok(());
        }
        self.stop(name).await;
        let servers = Servers::start(name, index, now)?;
        self.0.insert(name.to_owned(), servers);
        Ok(())
    }

    pub(crate) async fn stop(&mut self, name: &str) {
        if let Some(mut servers) = self.0.remove(name) {
            // Afterwards the ports are free again.
            servers.tasks.shutdown().await;
        }
    }
}

/// Only takes part in one network, whatever address a packet is sent to.
fn udp_socket(interface: &str, address: SocketAddrV4) -> io::Result<UdpSocket> {
    let flags = SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK;
    let socket = socket(AddressFamily::Inet, SockType::Datagram, flags, None)?;
    setsockopt(&socket, sockopt::BindToDevice, &OsString::from(interface))?;
    setsockopt(&socket, sockopt::Broadcast, &true)?;
    bind(socket.as_raw_fd(), &SockaddrIn::from(address))?;
    UdpSocket::from_std(socket.into())
}

fn tcp_listener(interface: &str, address: SocketAddrV4) -> io::Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    socket.bind_device(Some(interface.as_bytes()))?;
    socket.set_reuseaddr(true)?;
    socket.bind(address.into())?;
    socket.listen(64)
}

async fn give_addresses(socket: UdpSocket, shared: Shared) -> io::Result<()> {
    let mut buffer = [0; 2048];
    loop {
        let (length, _) = socket.recv_from(&mut buffer).await?;
        let now = current(&shared);
        let request = buffer.get(..length).unwrap_or_default();
        if let Some(reply) = dhcp::answer(request, &now.service, now.mtu)
            && let Err(err) = socket.send_to(&reply.packet, reply.to).await
        {
            debug!(to = %reply.to, error = %err, "failed to answer a request for an address");
        }
    }
}

async fn answer_names(socket: Arc<UdpSocket>, shared: Shared) -> io::Result<()> {
    let permits = Arc::new(Semaphore::new(MAX_FORWARDED));
    let mut forwarded = JoinSet::new();
    let mut buffer = [0; 4096];
    loop {
        while forwarded.try_join_next().is_some() {}
        let (length, from) = socket.recv_from(&mut buffer).await?;
        let now = current(&shared);
        let query = buffer.get(..length).unwrap_or_default();
        match decide(query, from, &now.service) {
            Decision::Answer(answer) => {
                let _ = socket.send_to(&answer, from).await;
            }
            Decision::Forward => {
                // Clients ask again if there is too much to do.
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    continue;
                };
                let (socket, query) = (Arc::clone(&socket), query.to_vec());
                forwarded.spawn(async move {
                    let _permit = permit;
                    let answer = ask_others(&query, now.service.address, false).await;
                    if let Some(answer) = answer.or_else(|| dns::failure(&query)) {
                        let _ = socket.send_to(&answer, from).await;
                    }
                });
            }
            Decision::Ignore => {}
        }
    }
}

/// Everybody outside of the network could otherwise use the host to flood others with answers.
fn decide(query: &[u8], from: SocketAddr, service: &AddressService) -> Decision {
    match from.ip() {
        IpAddr::V4(asker) if service.contains(asker) => dns::decide(query, asker, service),
        _ => Decision::Ignore,
    }
}

async fn accept(listener: TcpListener, shared: Shared) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
            return;
        };
        match listener.accept().await {
            Ok((stream, from)) => {
                let shared = Arc::clone(&shared);
                connections.spawn(async move {
                    let _permit = permit;
                    // Clients leave when they have no more questions.
                    let _ = timeout(CONNECTION_TIMEOUT, talk(stream, from, &shared)).await;
                });
            }
            // For example if there are too many open files.
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}

async fn talk(mut stream: TcpStream, from: SocketAddr, shared: &Shared) -> io::Result<()> {
    loop {
        let query = read_message(&mut stream).await?;
        let now = current(shared);
        let answer = match decide(&query, from, &now.service) {
            Decision::Answer(answer) => Some(answer),
            Decision::Forward => {
                let answer = ask_others(&query, now.service.address, true).await;
                answer.or_else(|| dns::failure(&query))
            }
            Decision::Ignore => None,
        };
        let Some(answer) = answer else {
            return Ok(());
        };
        write_message(&mut stream, &answer).await?;
    }
}

async fn read_message(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let length = stream.read_u16().await?;
    let mut message = vec![0; usize::from(length)];
    stream.read_exact(&mut message).await?;
    Ok(message)
}

async fn write_message(stream: &mut TcpStream, message: &[u8]) -> io::Result<()> {
    let length = u16::try_from(message.len()).map_err(io::Error::other)?;
    let mut framed = length.to_be_bytes().to_vec();
    framed.extend(message);
    stream.write_all(&framed).await
}

/// Asks the name servers of the host, one after the other.
async fn ask_others(query: &[u8], own: Ipv4Addr, is_long: bool) -> Option<Vec<u8>> {
    let config = tokio::fs::read_to_string(RESOLVER_CONFIG).await.ok()?;
    let servers = dns::name_servers(&config).into_iter();
    for server in servers.filter(|server| *server != own).take(MAX_SERVERS) {
        let server = SocketAddr::new(server, DNS_PORT);
        let answer = async {
            if is_long {
                let mut stream = TcpStream::connect(server).await?;
                write_message(&mut stream, query).await?;
                read_message(&mut stream).await
            } else {
                ask(query, server).await
            }
        };
        match timeout(SERVER_TIMEOUT, answer).await {
            Ok(Ok(answer)) if dns::matches(query, &answer) => return Some(answer),
            Ok(Err(err)) => debug!(%server, error = %err, "a name server cannot be asked"),
            _ => {}
        }
    }
    None
}

/// Waits for the right answer, whatever else arrives.
async fn ask(query: &[u8], server: SocketAddr) -> io::Result<Vec<u8>> {
    let any: IpAddr = if server.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        std::net::Ipv6Addr::UNSPECIFIED.into()
    };
    let socket = UdpSocket::bind((any, 0)).await?;
    socket.connect(server).await?;
    socket.send(query).await?;
    let mut answer = vec![0; MAX_PACKET];
    loop {
        let length = socket.recv(&mut answer).await?;
        if dns::matches(query, answer.get(..length).unwrap_or_default()) {
            answer.truncate(length);
            return Ok(answer);
        }
    }
}
