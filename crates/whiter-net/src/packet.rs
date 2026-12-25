//! Reads what the firewall logs: netlink messages with the beginning of a packet.

use std::net::IpAddr;

use whiter_core::{FlowDirection, FlowEvent, FlowVerdict};

use crate::firewall::parse_log_prefix;

const HEADER_LEN: usize = 16;
/// Follows the header of every message of this kind.
const FAMILY_HEADER_LEN: usize = 4;
pub(crate) const SUBSYSTEM: u16 = 4;
const PACKET_MESSAGE: u16 = SUBSYSTEM << 8;
const ERROR_MESSAGE: u16 = 2;
const ATTRIBUTE_PACKET_HEADER: u16 = 1;
const ATTRIBUTE_PAYLOAD: u16 = 9;
const ATTRIBUTE_PREFIX: u16 = 10;
/// The upper bits of a type are flags.
const ATTRIBUTE_TYPE_MASK: u16 = 0x3fff;

const IPV4: u16 = 0x0800;
const IPV6: u16 = 0x86dd;
const ARP: u16 = 0x0806;
const TCP: u8 = 6;
const UDP: u8 = 17;

fn native_u16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn network_u16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

/// Takes the first item off `data`: a native length of `length_bytes` that includes itself, and
/// padding to four bytes.
fn split_item<'a>(data: &mut &'a [u8], length_bytes: usize) -> Option<&'a [u8]> {
    let length = match length_bytes {
        4 => usize::try_from(u32::from_ne_bytes(data.get(..4)?.try_into().ok()?)).ok()?,
        _ => usize::from(native_u16(data, 0)?),
    };
    let item = data.get(..length).filter(|_| length >= 4)?;
    *data = data.get(length.next_multiple_of(4)..).unwrap_or_default();
    Some(item)
}

/// Messages of one datagram as type and content.
pub(crate) fn messages(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let message = split_item(&mut data, 4)?;
        Some((native_u16(message, 4)?, message.get(HEADER_LEN..)?))
    })
}

/// Outcome of a request: 0, or the number of an error.
pub(crate) fn acknowledged(data: &[u8]) -> Option<i32> {
    messages(data).find_map(|(kind, content)| {
        let code = content.get(..4)?.try_into().ok()?;
        (kind == ERROR_MESSAGE).then(|| -i32::from_ne_bytes(code))
    })
}

/// Everything the firewall has logged in one datagram.
pub(crate) fn events<'a>(data: &'a [u8], time: &'a str) -> impl Iterator<Item = FlowEvent> + 'a {
    messages(data)
        .filter(|(kind, _)| *kind == PACKET_MESSAGE)
        .filter_map(move |(_, content)| event(content, time))
}

fn event(content: &[u8], time: &str) -> Option<FlowEvent> {
    let mut data = content.get(FAMILY_HEADER_LEN..)?;
    let (mut protocol, mut payload, mut tag) = (None, None, None);
    while let Some(item) = split_item(&mut data, 2) {
        let value = item.get(4..)?;
        match native_u16(item, 2)? & ATTRIBUTE_TYPE_MASK {
            ATTRIBUTE_PACKET_HEADER => protocol = network_u16(value, 0),
            ATTRIBUTE_PAYLOAD => payload = Some(value),
            ATTRIBUTE_PREFIX => {
                let text = std::str::from_utf8(value).ok()?;
                tag = parse_log_prefix(text.trim_end_matches('\0'));
            }
            _ => {}
        }
    }
    let (vmid, direction, verdict): (u32, FlowDirection, FlowVerdict) = tag?;
    let packet = describe(protocol?, payload.unwrap_or_default());
    Some(FlowEvent {
        timestamp_utc: time.to_owned(),
        vmid,
        direction,
        verdict,
        protocol: packet.protocol,
        source: packet.source,
        source_port: packet.ports.map(|(source, _)| source),
        destination: packet.destination,
        destination_port: packet.ports.map(|(_, destination)| destination),
    })
}

#[derive(Debug, Default, PartialEq)]
struct Packet {
    protocol: String,
    source: Option<IpAddr>,
    destination: Option<IpAddr>,
    ports: Option<(u16, u16)>,
}

fn ipv4(data: &[u8], at: usize) -> Option<IpAddr> {
    let bytes: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
    Some(IpAddr::from(bytes))
}

fn ipv6(data: &[u8], at: usize) -> Option<IpAddr> {
    let bytes: [u8; 16] = data.get(at..at + 16)?.try_into().ok()?;
    Some(IpAddr::from(bytes))
}

/// Workloads decide about the content, so nothing in it is taken for granted.
fn describe(protocol: u16, data: &[u8]) -> Packet {
    let transport = |number: Option<&u8>, start: usize, is_first: bool| {
        let name = match number {
            Some(&TCP) => "tcp".to_owned(),
            Some(&UDP) => "udp".to_owned(),
            Some(1 | 58) => "icmp".to_owned(),
            Some(number) => number.to_string(),
            None => "ip".to_owned(),
        };
        let has_ports = is_first && matches!(number, Some(&TCP | &UDP));
        let ports = has_ports
            .then(|| Some((network_u16(data, start)?, network_u16(data, start + 2)?)))
            .flatten();
        (name, ports)
    };
    match protocol {
        IPV4 => {
            let header = usize::from(data.first().copied().unwrap_or_default() & 0x0f) * 4;
            // Only the first fragment has ports.
            let is_first = network_u16(data, 6).is_some_and(|field| field & 0x1fff == 0);
            let (protocol, ports) = transport(data.get(9), header, is_first);
            Packet {
                protocol,
                source: ipv4(data, 12),
                destination: ipv4(data, 16),
                ports,
            }
        }
        IPV6 => {
            let (protocol, ports) = transport(data.get(6), 40, true);
            Packet {
                protocol,
                source: ipv6(data, 8),
                destination: ipv6(data, 24),
                ports,
            }
        }
        ARP => Packet {
            protocol: "arp".to_owned(),
            source: ipv4(data, 14),
            destination: ipv4(data, 24),
            ports: None,
        },
        other => Packet {
            protocol: format!("0x{other:04x}"),
            ..Packet::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
        let length = u16::try_from(value.len() + 4).unwrap_or_default();
        let mut item = [length.to_ne_bytes(), kind.to_ne_bytes()].concat();
        item.extend(value);
        item.resize(item.len().next_multiple_of(4), 0);
        item
    }

    fn message(kind: u16, content: &[u8]) -> Vec<u8> {
        let length = u32::try_from(content.len() + HEADER_LEN).unwrap_or_default();
        let mut message = length.to_ne_bytes().to_vec();
        message.extend(kind.to_ne_bytes());
        message.extend([0; 10]);
        message.extend(content);
        message
    }

    fn logged(prefix: &str, protocol: u16, packet: &[u8]) -> Vec<u8> {
        let mut content = vec![0; FAMILY_HEADER_LEN];
        let mut header = protocol.to_be_bytes().to_vec();
        header.extend([2, 0]);
        content.extend(attribute(ATTRIBUTE_PACKET_HEADER, &header));
        content.extend(attribute(
            ATTRIBUTE_PREFIX,
            format!("{prefix}\0").as_bytes(),
        ));
        content.extend(attribute(ATTRIBUTE_PAYLOAD, packet));
        message(PACKET_MESSAGE, &content)
    }

    fn tcp_packet() -> Vec<u8> {
        let mut packet = vec![0x45, 0, 0, 44, 0, 0, 0x40, 0, 64, TCP, 0, 0];
        packet.extend([10, 0, 0, 1, 10, 0, 0, 2]);
        packet.extend([0x1f, 0x90, 0, 22, 0, 0, 0, 0]);
        packet
    }

    #[test]
    fn packets_are_described() {
        let mut data = logged("whiter:100:i:d", IPV4, &tcp_packet());
        data.extend(logged("other", IPV4, &tcp_packet()));
        let mut request = vec![0; 28];
        request[14..18].copy_from_slice(&[10, 0, 0, 1]);
        request[24..28].copy_from_slice(&[10, 0, 0, 9]);
        data.extend(logged("whiter:200:o:a", ARP, &request));
        let events: Vec<FlowEvent> = events(&data, "now").collect();
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].vmid, events[0].protocol.as_str()), (100, "tcp"));
        assert_eq!(events[0].verdict, FlowVerdict::Drop);
        assert_eq!(events[0].source, Some(IpAddr::from([10, 0, 0, 1])));
        assert_eq!(events[0].source_port, Some(8080));
        assert_eq!(events[0].destination_port, Some(22));
        assert_eq!(events[1].direction, FlowDirection::Out);
        assert_eq!(events[1].destination, Some(IpAddr::from([10, 0, 0, 9])));
        assert_eq!(events[1].source_port, None);
    }

    #[test]
    fn incomplete_data_is_survived() {
        let data = logged("whiter:100:i:d", IPV4, &tcp_packet());
        for length in 0..data.len() {
            assert!(events(&data[..length], "now").count() <= 1);
        }
        let packet = tcp_packet();
        for protocol in [IPV4, IPV6, ARP, 0] {
            for length in 0..packet.len() {
                describe(protocol, &packet[..length]);
            }
        }
        // Later fragments start with arbitrary content.
        let mut fragment = tcp_packet();
        fragment[7] = 1;
        assert_eq!(describe(IPV4, &fragment).ports, None);
    }

    #[test]
    fn answers_of_the_kernel_are_read() {
        let answer = |code: i32| message(ERROR_MESSAGE, &code.to_ne_bytes());
        assert_eq!(acknowledged(&answer(0)), Some(0));
        assert_eq!(acknowledged(&answer(-1)), Some(1));
        assert_eq!(acknowledged(&[]), None);
    }
}
