//! TCP for the inside of a tunnel. The system knows nothing about the tunnel, so the program has
//! to do this itself.

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{CongestionControl, RecvError, Socket, SocketBuffer, State};
use smoltcp::time::Instant as Moment;
use smoltcp::wire::{HardwareAddress, IpCidr};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Notify;
use uuid::Uuid;

/// Whatever does not fit is lost and sent again, as in every network.
const MAX_QUEUED: usize = 512;
const RECEIVE_BUFFER: usize = 256 * 1024;
const SEND_BUFFER: usize = 128 * 1024;
/// How long the other side may leave something unanswered.
const SILENCE: Duration = Duration::from_secs(60);
/// How long a connection nobody uses any more may go on without getting rid of anything.
pub(super) const FAREWELL: Duration = Duration::from_secs(10);
const FIRST_PORT: u16 = 49152;

#[derive(Default)]
struct Queue {
    incoming: VecDeque<Vec<u8>>,
    outgoing: VecDeque<Vec<u8>>,
    mtu: usize,
}

struct Incoming(Vec<u8>);

impl RxToken for Incoming {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, read: F) -> R {
        read(&self.0)
    }
}

struct Outgoing<'a>(&'a mut VecDeque<Vec<u8>>);

impl TxToken for Outgoing<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, write: F) -> R {
        let mut packet = vec![0; len];
        let result = write(&mut packet);
        self.0.push_back(packet);
        result
    }
}

impl Device for Queue {
    type RxToken<'a> = Incoming;
    type TxToken<'a> = Outgoing<'a>;

    fn receive(&mut self, _now: Moment) -> Option<(Incoming, Outgoing<'_>)> {
        let packet = self.incoming.pop_front()?;
        Some((Incoming(packet), Outgoing(&mut self.outgoing)))
    }

    fn transmit(&mut self, _now: Moment) -> Option<Outgoing<'_>> {
        (self.outgoing.len() < MAX_QUEUED).then_some(Outgoing(&mut self.outgoing))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = self.mtu;
        capabilities
    }
}

/// A connection nobody uses any more. What was written into it still has to arrive.
pub(super) struct Leaving {
    handle: SocketHandle,
    unsent: usize,
    until: Instant,
}

impl Leaving {
    pub fn new(handle: SocketHandle, unsent: usize, now: Instant) -> Self {
        Self {
            handle,
            unsent,
            until: now + FAREWELL,
        }
    }

    /// Whether it is stuck. On a slow line the rest may need far longer than [`FAREWELL`], so
    /// the time begins anew whenever the other side has confirmed something.
    pub fn is_stuck(&mut self, unsent: usize, now: Instant) -> bool {
        if unsent < self.unsent {
            self.unsent = unsent;
            self.until = now + FAREWELL;
        }
        self.until <= now
    }
}

struct Inner {
    interface: Interface,
    sockets: SocketSet<'static>,
    queue: Queue,
    began: Instant,
    next_port: u16,
    leaving: Vec<Leaving>,
}

impl Inner {
    fn now(&self) -> Moment {
        let millis = i64::try_from(self.began.elapsed().as_millis());
        Moment::from_millis(millis.unwrap_or(i64::MAX))
    }

    fn port(&mut self) -> u16 {
        let port = self.next_port;
        self.next_port = port.checked_add(1).unwrap_or(FIRST_PORT);
        port
    }

    fn clean_up(&mut self) {
        let Self {
            sockets, leaving, ..
        } = self;
        let now = Instant::now();
        leaving.retain_mut(|connection| {
            let socket = sockets.get_mut::<Socket>(connection.handle);
            if matches!(socket.state(), State::Closed | State::TimeWait) {
                sockets.remove(connection.handle);
                return false;
            }
            if connection.is_stuck(socket.send_queue(), now) {
                // The next step tells the other side.
                socket.abort();
            }
            true
        });
    }
}

/// The addresses of this side, and all connections that begin there.
pub(super) struct Stack {
    inner: Mutex<Inner>,
    changed: Notify,
}

/// Packets that have to leave, and when something happens again without anyone doing anything.
pub(super) struct Step {
    pub outgoing: VecDeque<Vec<u8>>,
    pub next: Option<Duration>,
}

impl Stack {
    pub fn new(addresses: &[IpAddr], mtu: u16) -> Self {
        let mut queue = Queue {
            mtu: usize::from(mtu),
            ..Queue::default()
        };
        let mut config = Config::new(HardwareAddress::Ip);
        let (random, _) = Uuid::new_v4().as_u64_pair();
        config.random_seed = random;
        let mut interface = Interface::new(config, &mut queue, Moment::ZERO);
        interface.update_ip_addrs(|own| {
            for address in addresses {
                let length = if address.is_ipv4() { 32 } else { 128 };
                // There is room for all that a configuration may have.
                let _ = own.push(IpCidr::new((*address).into(), length));
            }
        });
        // Everything goes into the tunnel. What the next address is makes no difference there.
        let routes = interface.routes_mut();
        for address in addresses {
            let _ = match address {
                IpAddr::V4(own) => routes.add_default_ipv4_route(*own),
                IpAddr::V6(own) => routes.add_default_ipv6_route(*own),
            };
        }
        let offset = u16::try_from(random % u64::from(u16::MAX - FIRST_PORT));
        Self {
            inner: Mutex::new(Inner {
                interface,
                sockets: SocketSet::new(Vec::new()),
                queue,
                began: Instant::now(),
                next_port: FIRST_PORT + offset.unwrap_or_default(),
                leaving: Vec::new(),
            }),
            changed: Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A packet that has come out of the tunnel.
    pub fn receive(&self, packet: Vec<u8>) {
        let mut inner = self.lock();
        if inner.queue.incoming.len() < MAX_QUEUED {
            inner.queue.incoming.push_back(packet);
            drop(inner);
            self.changed.notify_one();
        }
    }

    /// Does everything that can be done now.
    pub fn step(&self) -> Step {
        let mut inner = self.lock();
        let now = inner.now();
        inner.clean_up();
        let Inner {
            interface,
            sockets,
            queue,
            leaving,
            ..
        } = &mut *inner;
        interface.poll(now, queue, sockets);
        let next = interface.poll_delay(now, sockets).map(Duration::from);
        let farewell = leaving.iter().map(|connection| connection.until).min();
        let farewell = farewell.map(|until| until.saturating_duration_since(Instant::now()));
        Step {
            outgoing: std::mem::take(&mut queue.outgoing),
            next: [next, farewell].into_iter().flatten().min(),
        }
    }

    /// Waits until there is something to do again.
    pub async fn changed(&self) {
        self.changed.notified().await;
    }

    fn socket() -> Socket<'static> {
        let receive = SocketBuffer::new(vec![0; RECEIVE_BUFFER]);
        let send = SocketBuffer::new(vec![0; SEND_BUFFER]);
        let mut socket = Socket::new(receive, send);
        // Keys and mouse movements must not wait for each other.
        socket.set_nagle_enabled(false);
        socket.set_congestion_control(CongestionControl::Cubic);
        socket.set_timeout(Some(SILENCE.into()));
        socket
    }

    pub async fn connect(self: &Arc<Self>, to: SocketAddr) -> io::Result<TunnelStream> {
        let stream = {
            let mut inner = self.lock();
            let port = inner.port();
            let mut socket = Self::socket();
            socket
                .connect(inner.interface.context(), to, port)
                .map_err(|err| io::Error::new(io::ErrorKind::NetworkUnreachable, err))?;
            TunnelStream {
                handle: inner.sockets.add(socket),
                stack: Arc::clone(self),
            }
        };
        self.changed.notify_one();
        std::future::poll_fn(|context| stream.poll_connected(context)).await?;
        Ok(stream)
    }

    /// For the other side in tests.
    #[cfg(test)]
    pub async fn accept(self: &Arc<Self>, port: u16) -> io::Result<TunnelStream> {
        let mut socket = Self::socket();
        socket.listen(port).map_err(io::Error::other)?;
        let stream = TunnelStream {
            handle: self.lock().sockets.add(socket),
            stack: Arc::clone(self),
        };
        std::future::poll_fn(|context| stream.poll_connected(context)).await?;
        Ok(stream)
    }
}

/// A connection through the tunnel.
pub(super) struct TunnelStream {
    handle: SocketHandle,
    stack: Arc<Stack>,
}

impl TunnelStream {
    /// Whatever `work` has done, the stack has to see to it.
    fn with<T>(&self, work: impl FnOnce(&mut Socket<'static>) -> Poll<T>) -> Poll<T> {
        let mut inner = self.stack.lock();
        let result = work(inner.sockets.get_mut(self.handle));
        drop(inner);
        if result.is_ready() {
            self.stack.changed.notify_one();
        }
        result
    }

    fn poll_connected(&self, context: &Context<'_>) -> Poll<io::Result<()>> {
        self.with(|socket| match socket.state() {
            State::Listen | State::SynSent | State::SynReceived => {
                socket.register_send_waker(context.waker());
                Poll::Pending
            }
            State::Closed => Poll::Ready(Err(io::ErrorKind::ConnectionRefused.into())),
            _ => Poll::Ready(Ok(())),
        })
    }
}

impl AsyncRead for TunnelStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        into: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.with(|socket| {
            if socket.may_recv() && !socket.can_recv() {
                socket.register_recv_waker(context.waker());
                return Poll::Pending;
            }
            match socket.recv_slice(into.initialize_unfilled()) {
                Ok(count) => {
                    into.advance(count);
                    Poll::Ready(Ok(()))
                }
                Err(RecvError::Finished) => Poll::Ready(Ok(())),
                Err(RecvError::InvalidState) => {
                    Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
                }
            }
        })
    }
}

impl AsyncWrite for TunnelStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.with(|socket| {
            if socket.may_send() && !socket.can_send() {
                socket.register_send_waker(context.waker());
                return Poll::Pending;
            }
            let sent = socket.send_slice(data);
            Poll::Ready(sent.map_err(|_| io::ErrorKind::BrokenPipe.into()))
        })
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.with(|socket| {
            socket.close();
            Poll::Ready(Ok(()))
        })
    }
}

impl Drop for TunnelStream {
    fn drop(&mut self) {
        let mut inner = self.stack.lock();
        let socket = inner.sockets.get_mut::<Socket>(self.handle);
        socket.close();
        let connection = Leaving::new(self.handle, socket.send_queue(), Instant::now());
        inner.leaving.push(connection);
        drop(inner);
        self.stack.changed.notify_one();
    }
}
