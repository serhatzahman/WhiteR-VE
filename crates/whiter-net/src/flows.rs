//! Receives what the firewall logs from the kernel.

use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, bind, recv, send,
    socket,
};
use tokio::net::UnixDatagram;
use tokio::sync::broadcast;
use tracing::warn;
use whiter_core::FlowEvent;

use crate::firewall::{LOG_BYTES, LOG_GROUP};
use crate::packet::{SUBSYSTEM, acknowledged, events};

const CONFIG_MESSAGE: u16 = SUBSYSTEM << 8 | 1;
/// This is a request, and it wants an answer.
const REQUEST_FLAGS: u16 = 1 | 4;
const ATTRIBUTE_COMMAND: u16 = 1;
const ATTRIBUTE_MODE: u16 = 2;
const ATTRIBUTE_TIMEOUT: u16 = 4;
const COMMAND_BIND: u8 = 1;
const COPY_PACKET: u8 = 2;
/// In hundredths of a second.
const MAX_DELAY: u32 = 20;
const BUFFER_LEN: usize = 256 * 1024;
const RETRY_DELAY: Duration = Duration::from_secs(10);

fn config_request(attribute: u16, value: &[u8]) -> Vec<u8> {
    let attribute_len = u16::try_from(value.len() + 4).unwrap_or_default();
    let mut content = vec![0, 0];
    content.extend(LOG_GROUP.to_be_bytes());
    content.extend(attribute_len.to_ne_bytes());
    content.extend(attribute.to_ne_bytes());
    content.extend(value);
    content.resize(content.len().next_multiple_of(4), 0);
    let length = u32::try_from(content.len() + 16).unwrap_or_default();
    let mut message = length.to_ne_bytes().to_vec();
    message.extend(CONFIG_MESSAGE.to_ne_bytes());
    message.extend(REQUEST_FLAGS.to_ne_bytes());
    // Sequence number and sender, which only matter to programs with several requests.
    message.extend([0; 8]);
    message.extend(content);
    message
}

/// Socket that receives the packets of the group. The kernel allows one per group.
fn subscribe() -> io::Result<UnixDatagram> {
    let socket = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkNetFilter,
    )?;
    bind(socket.as_raw_fd(), &NetlinkAddr::new(0, 0))?;
    let mut mode = LOG_BYTES.to_be_bytes().to_vec();
    mode.extend([COPY_PACKET, 0]);
    let mut buffer = vec![0; BUFFER_LEN];
    for (attribute, value) in [
        (ATTRIBUTE_COMMAND, vec![COMMAND_BIND]),
        (ATTRIBUTE_MODE, mode),
        (ATTRIBUTE_TIMEOUT, MAX_DELAY.to_be_bytes().to_vec()),
    ] {
        let request = config_request(attribute, &value);
        send(socket.as_raw_fd(), &request, MsgFlags::empty())?;
        // Packets may arrive before the answer.
        loop {
            let length = recv(socket.as_raw_fd(), &mut buffer, MsgFlags::empty())?;
            match acknowledged(buffer.get(..length).unwrap_or_default()) {
                Some(0) => break,
                Some(code) => return Err(io::Error::from_raw_os_error(code)),
                None => {}
            }
        }
    }
    // Reading datagrams is the same for all kinds of sockets.
    let socket = std::os::unix::net::UnixDatagram::from(socket);
    socket.set_nonblocking(true)?;
    UnixDatagram::from_std(socket)
}

async fn forward(socket: &UnixDatagram, sender: &broadcast::Sender<FlowEvent>) -> io::Result<()> {
    let mut buffer = vec![0; BUFFER_LEN];
    loop {
        let length = match socket.recv(&mut buffer).await {
            Ok(length) => length,
            // There was more than fits, and some of it is lost.
            Err(err) if err.raw_os_error() == Some(Errno::ENOBUFS as i32) => continue,
            Err(err) => return Err(err),
        };
        let time = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        for event in events(buffer.get(..length).unwrap_or_default(), &time) {
            // Nobody has to be interested.
            let _ = sender.send(event);
        }
    }
}

/// Forwards events until nobody can receive them any more. If something goes wrong, the firewall
/// still works, just without a record.
pub(crate) async fn run(sender: broadcast::Sender<FlowEvent>) {
    let mut is_reported = false;
    loop {
        let result = match subscribe() {
            Ok(socket) => {
                is_reported = false;
                forward(&socket, &sender).await
            }
            Err(err) => Err(err),
        };
        if let (Err(err), false) = (result, is_reported) {
            warn!(error = %err, "the flow inspector receives nothing from the firewall");
            is_reported = true;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}
