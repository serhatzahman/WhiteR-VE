//! The encrypted side of a tunnel.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use tokio::net::{UdpSocket, lookup_host};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use tracing::debug;

use super::config::{Key, PeerConfig};
use super::stack::Stack;

/// The protocol counts in seconds.
const TICK: Duration = Duration::from_millis(500);
/// Someone who is there answers everything within this time. After that, the phone may be in
/// another network, or the name may lead to another address.
const SILENCE: Duration = Duration::from_secs(15);
const RETRY: Duration = Duration::from_secs(1);
const LOOKUP: Duration = Duration::from_secs(5);
const MAX_DATAGRAM: usize = 65535;
/// The longest message that is no data.
const HANDSHAKE: usize = 148;
const OVERHEAD: usize = 32;
/// Room for the packets that arrive or leave in one burst. Windows keeps about fifty otherwise,
/// and every packet that does not fit has to be sent again by the connection it belongs to.
pub(super) const SOCKET_BUFFER: usize = 2 * 1024 * 1024;

pub(super) struct Peer {
    config: PeerConfig,
    crypto: Tunn,
    stack: Arc<Stack>,
    outgoing: mpsc::Receiver<Vec<u8>>,
    socket: Option<(UdpSocket, IpAddr)>,
    opened: Option<Instant>,
    unanswered: Option<Instant>,
}

async fn receive(socket: Option<&(UdpSocket, IpAddr)>, into: &mut [u8]) -> io::Result<usize> {
    match socket {
        Some((socket, _)) => socket.recv(into).await,
        None => std::future::pending().await,
    }
}

/// Asks the system for more room. It works with less, only slower.
pub(super) fn roomy(socket: &UdpSocket) {
    let socket = socket2::SockRef::from(socket);
    let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
}

async fn open(host: &str, port: u16) -> io::Result<(UdpSocket, IpAddr)> {
    let addresses = tokio::time::timeout(LOOKUP, lookup_host((host, port))).await??;
    let mut problem = io::Error::from(io::ErrorKind::NotFound);
    for address in addresses {
        let own: SocketAddr = match address {
            SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
            SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
        };
        let socket = UdpSocket::bind(own).await?;
        roomy(&socket);
        match socket.connect(address).await {
            Ok(()) => return Ok((socket, address.ip())),
            Err(err) => problem = err,
        }
    }
    Err(problem)
}

impl Peer {
    pub fn new(
        private_key: &Key,
        config: PeerConfig,
        index: u32,
        stack: Arc<Stack>,
        outgoing: mpsc::Receiver<Vec<u8>>,
    ) -> Self {
        let crypto = Tunn::new(
            StaticSecret::from(**private_key),
            PublicKey::from(*config.public_key),
            config.preshared_key.as_ref().map(|key| **key),
            config.keepalive_secs,
            index,
            None,
        );
        Self {
            config,
            crypto,
            stack,
            outgoing,
            socket: None,
            opened: None,
            unanswered: None,
        }
    }

    /// Ends together with the tunnel.
    pub async fn run(mut self) {
        let mut ticks = tokio::time::interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut datagram = vec![0; MAX_DATAGRAM];
        loop {
            let answers = tokio::select! {
                packet = self.outgoing.recv() => match packet {
                    Some(packet) => self.encrypt(&packet),
                    None => return,
                },
                received = receive(self.socket.as_ref(), &mut datagram) => match received {
                    Ok(length) => {
                        self.unanswered = None;
                        self.decrypt(datagram.get(..length).unwrap_or_default())
                    }
                    Err(err) => {
                        debug!(%err, host = self.config.host, "a WireGuard peer cannot be reached");
                        self.socket = None;
                        Vec::new()
                    }
                },
                _ = ticks.tick() => self.tick(),
            };
            for datagram in answers {
                self.send(&datagram).await;
            }
        }
    }

    fn encrypt(&mut self, packet: &[u8]) -> Vec<Vec<u8>> {
        let mut buffer = vec![0; (packet.len() + OVERHEAD).max(HANDSHAKE)];
        let result = self.crypto.encapsulate(packet, &mut buffer);
        message(result).map_or_else(Vec::new, |length| {
            buffer.truncate(length);
            vec![buffer]
        })
    }

    fn tick(&mut self) -> Vec<Vec<u8>> {
        let mut buffer = vec![0; HANDSHAKE];
        // A connection that has ended begins again with the next packet.
        let result = self.crypto.update_timers(&mut buffer);
        message(result).map_or_else(Vec::new, |length| {
            buffer.truncate(length);
            vec![buffer]
        })
    }

    /// Packets go to the stack, and what has to be answered is returned.
    fn decrypt(&mut self, datagram: &[u8]) -> Vec<Vec<u8>> {
        let from = self.socket.as_ref().map(|(_, address)| *address);
        let mut answers = Vec::new();
        let mut next = datagram;
        loop {
            // Packets that had to wait for the handshake can be larger than what has arrived.
            let mut buffer = vec![
                0;
                if next.is_empty() {
                    MAX_DATAGRAM
                } else {
                    datagram.len().max(HANDSHAKE)
                }
            ];
            let (length, source) = match self.crypto.decapsulate(from, next, &mut buffer) {
                TunnResult::WriteToNetwork(answer) => (answer.len(), None),
                TunnResult::WriteToTunnelV4(packet, source) => (packet.len(), Some(source.into())),
                TunnResult::WriteToTunnelV6(packet, source) => (packet.len(), Some(source.into())),
                TunnResult::Done => return answers,
                TunnResult::Err(err) => {
                    debug!(?err, "a message of a WireGuard peer was ignored");
                    return answers;
                }
            };
            buffer.truncate(length);
            let Some(source) = source else {
                answers.push(buffer);
                next = &[];
                continue;
            };
            // Nobody may speak for others.
            if self.allows(source) {
                self.stack.receive(buffer);
            }
            return answers;
        }
    }

    fn allows(&self, address: IpAddr) -> bool {
        let mut allowed = self.config.allowed_ips.iter();
        allowed.any(|network| network.contains(address))
    }

    async fn send(&mut self, datagram: &[u8]) {
        if self
            .unanswered
            .is_some_and(|since| since.elapsed() > SILENCE)
        {
            self.socket = None;
        }
        if self.socket.is_none() {
            if self.opened.is_some_and(|before| before.elapsed() < RETRY) {
                return;
            }
            self.opened = Some(Instant::now());
            self.unanswered = None;
            match open(&self.config.host, self.config.port).await {
                Ok(socket) => self.socket = Some(socket),
                Err(err) => debug!(%err, host = self.config.host, "no way to a WireGuard peer"),
            }
        }
        let Some((socket, _)) = &self.socket else {
            return;
        };
        self.unanswered.get_or_insert_with(Instant::now);
        if let Err(err) = socket.send(datagram).await {
            debug!(%err, host = self.config.host, "a WireGuard peer cannot be reached");
            self.socket = None;
        }
    }
}

/// Length of a message that has to be sent.
fn message(result: TunnResult<'_>) -> Option<usize> {
    match result {
        TunnResult::WriteToNetwork(message) => Some(message.len()),
        _ => None,
    }
}
