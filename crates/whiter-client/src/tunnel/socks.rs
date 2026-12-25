//! A door into the tunnel for everything that makes its own connections, such as the HTTP client.
//! It is only open to this program: other programs of the device do not know the password.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional_with_sizes};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use uuid::Uuid;

use super::{Network, dial};

const VERSION: u8 = 5;
const WITH_PASSWORD: u8 = 2;
const CONNECT: u8 = 1;
const NAME: u8 = 3;
const PATIENCE: Duration = Duration::from_secs(30);
const COPY_BUFFER: usize = 32 * 1024;

/// Where the door is, and what it asks for.
#[derive(Clone)]
pub(super) struct Door {
    pub address: SocketAddr,
    pub username: String,
    pub password: String,
}

impl Door {
    pub fn new(address: SocketAddr) -> Self {
        Self {
            address,
            username: Uuid::new_v4().simple().to_string(),
            password: Uuid::new_v4().simple().to_string(),
        }
    }
}

fn broken(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

async fn read_text(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut text = vec![0; usize::from(stream.read_u8().await?)];
    stream.read_exact(&mut text).await?;
    Ok(text)
}

fn text(value: &str) -> io::Result<Vec<u8>> {
    let length = u8::try_from(value.len()).map_err(|_| broken("the name is too long"))?;
    Ok([&[length], value.as_bytes()].concat())
}

pub(super) async fn serve(listener: TcpListener, door: Door, network: Arc<Network>) {
    // All connections end together with this.
    let mut open = JoinSet::new();
    loop {
        while open.try_join_next().is_some() {}
        match listener.accept().await {
            Ok((stream, _)) => {
                let (door, network) = (door.clone(), Arc::clone(&network));
                open.spawn(async move {
                    // Whoever has asked sees that the connection has ended.
                    let _ = pass(stream, &door, &network).await;
                });
            }
            // For example too many open files.
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn pass(mut stream: TcpStream, door: &Door, network: &Network) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let asked = tokio::time::timeout(PATIENCE, ask(&mut stream, door)).await?;
    let (host, port) = asked?;
    let connected = tokio::time::timeout(PATIENCE, dial(network, &host, port)).await;
    let connected = connected.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
    let code = match &connected {
        Ok(_) => 0,
        Err(err) => match err.kind() {
            io::ErrorKind::ConnectionRefused => 5,
            io::ErrorKind::NetworkUnreachable => 3,
            io::ErrorKind::HostUnreachable | io::ErrorKind::TimedOut => 4,
            _ => 1,
        },
    };
    stream
        .write_all(&[VERSION, code, 0, 1, 0, 0, 0, 0, 0, 0])
        .await?;
    let mut far = connected?;
    copy_bidirectional_with_sizes(&mut stream, &mut far, COPY_BUFFER, COPY_BUFFER).await?;
    Ok(())
}

/// Where someone wants to go who knows the password.
async fn ask(stream: &mut TcpStream, door: &Door) -> io::Result<(String, u16)> {
    if stream.read_u8().await? != VERSION {
        return Err(broken("not SOCKS 5"));
    }
    if !read_text(stream).await?.contains(&WITH_PASSWORD) {
        stream.write_all(&[VERSION, 0xff]).await?;
        return Err(broken("no password offered"));
    }
    stream.write_all(&[VERSION, WITH_PASSWORD]).await?;
    stream.read_u8().await?;
    let (username, password) = (read_text(stream).await?, read_text(stream).await?);
    let is_known =
        username.ct_eq(door.username.as_bytes()) & password.ct_eq(door.password.as_bytes());
    if !bool::from(is_known) {
        stream.write_all(&[1, 1]).await?;
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.write_all(&[1, 0]).await?;

    let mut request = [0; 4];
    stream.read_exact(&mut request).await?;
    let [_, command, _, kind] = request;
    if command != CONNECT {
        return Err(broken("only connections are possible"));
    }
    let host = match kind {
        1 => {
            let mut address = [0; 4];
            stream.read_exact(&mut address).await?;
            std::net::IpAddr::from(address).to_string()
        }
        4 => {
            let mut address = [0; 16];
            stream.read_exact(&mut address).await?;
            std::net::IpAddr::from(address).to_string()
        }
        NAME => String::from_utf8(read_text(stream).await?).map_err(|_| broken("not a name"))?,
        _ => return Err(broken("unknown kind of address")),
    };
    Ok((host, stream.read_u16().await?))
}

/// The other side of [`serve`].
pub(super) async fn connect(door: &Door, host: &str, port: u16) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect(door.address).await?;
    let _ = stream.set_nodelay(true);
    let credentials = [vec![1], text(&door.username)?, text(&door.password)?].concat();
    let target = [
        &[VERSION, CONNECT, 0, NAME],
        text(host)?.as_slice(),
        &port.to_be_bytes(),
    ]
    .concat();
    stream.write_all(&[VERSION, 1, WITH_PASSWORD]).await?;
    let mut answer = [0; 2];
    stream.read_exact(&mut answer).await?;
    stream.write_all(&credentials).await?;
    stream.read_exact(&mut answer).await?;
    if answer != [1, 0] {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.write_all(&target).await?;
    let mut answer = [0; 10];
    stream.read_exact(&mut answer).await?;
    match answer {
        [_, 0, ..] => Ok(stream),
        [_, 3, ..] => Err(io::ErrorKind::NetworkUnreachable.into()),
        [_, 4, ..] => Err(io::ErrorKind::HostUnreachable.into()),
        [_, 5, ..] => Err(io::ErrorKind::ConnectionRefused.into()),
        _ => Err(io::Error::other("the connection has failed")),
    }
}
