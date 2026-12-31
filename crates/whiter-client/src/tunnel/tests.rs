//! The other side is made of the same library here. `whiter-net` tests the tunnels of hosts,
//! which are those of the Linux kernel.

use std::time::Instant;

use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use smoltcp::iface::SocketHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use whiter_core::{Tunnel as HostTunnel, TunnelPeer};

use super::stack::{FAREWELL, Leaving};
use super::*;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const HOST: &str = "10.8.0.1";
const PORT: u16 = 7;

fn run(test: impl Future<Output = TestResult>) -> TestResult {
    let limited = async { tokio::time::timeout(Duration::from_secs(50), test).await? };
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    runtime.enable_all().build()?.block_on(limited)
}

fn key(text: &str) -> Result<[u8; 32], Box<dyn std::error::Error + Send + Sync>> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(text)?;
    Ok(bytes.as_slice().try_into()?)
}

/// A host that sends everything back, and forgets every `lost`th message on the way.
struct Host {
    configuration: String,
    _tasks: JoinSet<()>,
}

async fn host(lost: u32) -> Result<Host, Box<dyn std::error::Error + Send + Sync>> {
    let (private, public) = generate_tunnel_keys();
    let (device_private, device_public) = generate_tunnel_keys();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    super::peer::roomy(&socket);
    let configuration = format!(
        "[Interface]\nPrivateKey = {}\nAddress = 10.8.0.2/24\n[Peer]\nPublicKey = {public}\n\
         AllowedIPs = {HOST}/24\nEndpoint = {}\n",
        device_private.as_str(),
        socket.local_addr()?
    );
    let mut crypto = Tunn::new(
        StaticSecret::from(key(&private)?),
        PublicKey::from(key(&device_public)?),
        None,
        None,
        9,
        None,
    );
    let stack = Arc::new(Stack::new(&[HOST.parse()?], 1280));
    let mut tasks = JoinSet::new();
    for _ in 0..4 {
        let stack = Arc::clone(&stack);
        tasks.spawn(async move {
            while let Ok(stream) = stack.accept(PORT).await {
                let (mut read, mut write) = tokio::io::split(stream);
                let _ = tokio::io::copy(&mut read, &mut write).await;
                let _ = write.shutdown().await;
            }
        });
    }
    tasks.spawn(async move {
        let mut device = None;
        let mut count = 0u32;
        let (mut datagram, mut buffer) = (vec![0; 65535], vec![0; 65535]);
        loop {
            let step = stack.step();
            let mut leaving = Vec::new();
            for packet in step.outgoing {
                if let TunnResult::WriteToNetwork(sealed) = crypto.encapsulate(&packet, &mut buffer)
                {
                    leaving.push(sealed.to_vec());
                }
            }
            let nap = step.next.unwrap_or(Duration::from_millis(200));
            tokio::select! {
                received = socket.recv_from(&mut datagram) => {
                    let Ok((length, from)) = received else { continue };
                    device = Some(from);
                    let mut next = datagram.get(..length).unwrap_or_default();
                    loop {
                        match crypto.decapsulate(None, next, &mut buffer) {
                            TunnResult::WriteToNetwork(answer) => leaving.push(answer.to_vec()),
                            TunnResult::WriteToTunnelV4(packet, _) => {
                                stack.receive(packet.to_vec());
                                break;
                            }
                            _ => break,
                        }
                        next = &[];
                    }
                }
                () = stack.changed() => {}
                () = tokio::time::sleep(nap.max(SHORTEST_NAP)) => {}
            }
            for sealed in leaving {
                count += 1;
                if lost > 0 && count.is_multiple_of(lost) {
                    continue;
                }
                if let Some(device) = device {
                    let _ = socket.send_to(&sealed, device).await;
                }
            }
        }
    });
    Ok(Host {
        configuration,
        _tasks: tasks,
    })
}

/// Sends `length` bytes, and compares what comes back.
async fn echo(stream: TcpStream, length: usize) -> TestResult {
    let sent: Vec<u8> = (0..length).map(|n| n.to_le_bytes()[0] ^ 0x5a).collect();
    let (mut read, mut write) = stream.into_split();
    let sending = sent.clone();
    let writer = tokio::spawn(async move {
        write.write_all(&sending).await?;
        write.shutdown().await
    });
    let mut received = Vec::new();
    read.read_to_end(&mut received).await?;
    writer.await??;
    assert_eq!(received.len(), sent.len());
    assert!(received == sent);
    Ok(())
}

#[test]
fn connections_go_through_the_tunnel_and_past_it() -> TestResult {
    run(async {
        let host = host(0).await?;
        let tunnel = Tunnel::open(&host.configuration).await?;
        assert!(tunnel.leads_to(HOST) && !tunnel.leads_to("127.0.0.1"));
        echo(connect(Some(&tunnel), HOST, PORT).await?, 3_000_000).await?;
        let first = connect(Some(&tunnel), HOST, PORT).await?;
        let second = connect(Some(&tunnel), HOST, PORT).await?;
        let first = tokio::spawn(echo(first, 100_000));
        echo(second, 1).await?;
        first.await??;

        let refused = connect(Some(&tunnel), HOST, 8).await;
        let refused = refused.err().map(|err| err.kind());
        assert_eq!(refused, Some(io::ErrorKind::ConnectionRefused));

        // This device itself is not on the other side.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let mut near = connect(Some(&tunnel), "localhost", port).await?;
        let (mut far, _) = listener.accept().await?;
        far.write_all(b"near").await?;
        let mut received = [0; 4];
        near.read_exact(&mut received).await?;
        assert_eq!(&received, b"near");
        Ok(())
    })
}

#[test]
fn lost_messages_are_sent_again() -> TestResult {
    run(async {
        let host = host(40).await?;
        let tunnel = Tunnel::open(&host.configuration).await?;
        echo(connect(Some(&tunnel), HOST, PORT).await?, 400_000).await
    })
}

/// Whoever closes a connection may have written more than a slow line gets rid of in a moment.
#[test]
fn closed_connections_stay_while_something_still_arrives() {
    let began = Instant::now();
    let mut connection = Leaving::new(SocketHandle::default(), 3000, began);
    let mut now = began;
    for unsent in [2000, 1000, 0] {
        now += FAREWELL - Duration::from_secs(1);
        assert!(!connection.is_stuck(unsent, now));
    }
    assert!(!connection.is_stuck(0, now + FAREWELL - Duration::from_secs(1)));
    assert!(connection.is_stuck(0, now + FAREWELL));
}

#[test]
fn the_same_tunnel_is_only_open_once() -> TestResult {
    run(async {
        let host = host(0).await?;
        let first = Tunnel::open(&host.configuration).await?;
        let second = Tunnel::open(&host.configuration).await?;
        assert!(Arc::ptr_eq(&first.0, &second.0));
        let address = first.0.door.address;
        drop((first, second));
        // Its door is closed, too.
        for _ in 0..50 {
            if TcpStream::connect(address).await.is_err() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err("the door is still open".into())
    })
}

#[test]
fn nobody_gets_in_without_the_password() -> TestResult {
    run(async {
        let host = host(0).await?;
        let tunnel = Tunnel::open(&host.configuration).await?;
        let mut door = tunnel.0.door.clone();
        door.password.replace_range(..1, "x");
        let refused = socks::connect(&door, HOST, PORT).await;
        let refused = refused.err().map(|err| err.kind());
        assert_eq!(refused, Some(io::ErrorKind::PermissionDenied));

        let mut stream = TcpStream::connect(door.address).await?;
        stream.write_all(&[5, 1, 0]).await?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await?;
        assert_eq!(answer, [5, 0xff]);
        Ok(())
    })
}

fn host_tunnel(address: &str, taken: &[&str]) -> Result<HostTunnel, whiter_core::CoreError> {
    let peers = taken.iter().map(|taken| {
        Ok(TunnelPeer {
            name: "device".to_owned(),
            public_key: generate_tunnel_keys().1,
            endpoint: None,
            allowed_ips: vec![taken.parse()?],
            keepalive_secs: None,
        })
    });
    Ok(HostTunnel {
        name: "wg0".to_owned(),
        node: None,
        address: address.parse()?,
        listen_port: 51820,
        mtu: None,
        public_key: generate_tunnel_keys().1,
        peers: peers.collect::<Result<_, whiter_core::CoreError>>()?,
    })
}

#[test]
fn new_devices_get_a_free_address() -> TestResult {
    let free = |address: &str, taken: &[&str]| -> Result<_, whiter_core::CoreError> {
        let found = free_address(&host_tunnel(address, taken)?);
        Ok(found.map(|found| found.to_string()))
    };
    assert_eq!(free("10.8.0.1/24", &[])?.as_deref(), Some("10.8.0.2"));
    let taken = ["10.8.0.1/32", "10.8.0.2/32", "10.8.0.4/30"];
    assert_eq!(free("10.8.0.3/24", &taken)?.as_deref(), Some("10.8.0.8"));
    assert_eq!(free("10.8.0.1/30", &["10.8.0.2/32"])?, None);
    assert_eq!(free("fd00::1/64", &[])?.as_deref(), Some("fd00::2"));
    Ok(())
}

#[test]
fn the_port_may_be_left_out() {
    for (typed, full) in [
        ("home.example.com", "home.example.com:51820"),
        (" home.example.com:443 ", "home.example.com:443"),
        ("192.0.2.7", "192.0.2.7:51820"),
        ("2001:db8::1", "[2001:db8::1]:51820"),
        ("[2001:db8::1]", "[2001:db8::1]:51820"),
        ("[2001:db8::1]:443", "[2001:db8::1]:443"),
    ] {
        assert_eq!(public_endpoint(typed, 51820), full);
    }
}
