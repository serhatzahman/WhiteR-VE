//! Answers of the DHCP server (RFC 2131). It only knows network cards of workloads, and every one
//! of them has exactly one address.

use std::net::{Ipv4Addr, SocketAddrV4};

use whiter_core::{AddressService, LOCAL_DOMAIN, NetworkHost};

const CLIENT_PORT: u16 = 68;

const REQUEST: u8 = 1;
const REPLY: u8 = 2;
const ETHERNET: [u8; 2] = [1, 6];
/// Offsets of the fixed part.
const CLIENT_ADDRESS: usize = 12;
const YOUR_ADDRESS: usize = 16;
const RELAY_ADDRESS: usize = 24;
const HARDWARE_ADDRESS: usize = 28;
const MAGIC_AT: usize = 236;
const OPTIONS: usize = 240;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
/// Some old clients ignore shorter answers.
const MIN_LEN: usize = 300;

const PAD: u8 = 0;
const END: u8 = 255;
const NETMASK: u8 = 1;
const ROUTER: u8 = 3;
const NAME_SERVER: u8 = 6;
const HOST_NAME: u8 = 12;
const DOMAIN_NAME: u8 = 15;
const MTU: u8 = 26;
const BROADCAST: u8 = 28;
const REQUESTED_ADDRESS: u8 = 50;
const LEASE_TIME: u8 = 51;
const MESSAGE_TYPE: u8 = 53;
const SERVER: u8 = 54;
const RENEWAL_TIME: u8 = 58;
const REBINDING_TIME: u8 = 59;
const CLIENT_ID: u8 = 61;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const ASK: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const INFORM: u8 = 8;

/// Addresses never change by themselves. So this is long enough to get over anything that keeps
/// the daemon from answering for a while.
const LEASE_SECS: u32 = 24 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub to: SocketAddrV4,
    pub packet: Vec<u8>,
}

fn address(packet: &[u8], at: usize) -> Option<Ipv4Addr> {
    let octets: [u8; 4] = packet.get(at..at + 4)?.try_into().ok()?;
    Some(Ipv4Addr::from(octets))
}

fn option(packet: &[u8], wanted: u8) -> Option<&[u8]> {
    let mut rest = packet.get(OPTIONS..)?;
    loop {
        match *rest.first()? {
            PAD => rest = rest.get(1..)?,
            END => return None,
            code => {
                let end = 2 + usize::from(*rest.get(1)?);
                if code == wanted {
                    return rest.get(2..end);
                }
                rest = rest.get(end..)?;
            }
        }
    }
}

fn option_address(packet: &[u8], wanted: u8) -> Option<Ipv4Addr> {
    let value: [u8; 4] = option(packet, wanted)?.try_into().ok()?;
    Some(Ipv4Addr::from(value))
}

/// The answer to a request, if there has to be one.
pub(crate) fn answer(request: &[u8], service: &AddressService, mtu: Option<u16>) -> Option<Reply> {
    let is_request = request.first() == Some(&REQUEST)
        && request.get(1..3) == Some(&ETHERNET)
        && request.get(MAGIC_AT..OPTIONS) == Some(&MAGIC)
        // Relays only exist between networks.
        && address(request, RELAY_ADDRESS)?.is_unspecified();
    if !is_request {
        return None;
    }
    let mac = request.get(HARDWARE_ADDRESS..HARDWARE_ADDRESS + 6)?;
    let mac: Vec<String> = mac.iter().map(|byte| format!("{byte:02x}")).collect();
    let host = service.served(&mac.join(":"))?;
    let current = address(request, CLIENT_ADDRESS)?;
    let kind = match option(request, MESSAGE_TYPE)? {
        [DISCOVER] => OFFER,
        [ASK] => {
            let server = option_address(request, SERVER);
            if server.is_some_and(|server| server != service.address) {
                // It has chosen another server.
                return None;
            }
            let asked = option_address(request, REQUESTED_ADDRESS).unwrap_or(current);
            if asked == host.address { ACK } else { NAK }
        }
        [INFORM] => ACK,
        _ => return None,
    };
    let is_inform = option(request, MESSAGE_TYPE) == Some(&[INFORM]);
    let mut packet = request.get(..OPTIONS)?.to_vec();
    packet[0] = REPLY;
    packet[3] = 0;
    // Everything but the transaction, the flags, and the client.
    packet[8..10].fill(0);
    packet[CLIENT_ADDRESS..HARDWARE_ADDRESS].fill(0);
    packet[HARDWARE_ADDRESS + 16..MAGIC_AT].fill(0);
    if kind == ACK {
        packet[CLIENT_ADDRESS..YOUR_ADDRESS].copy_from_slice(&current.octets());
    }
    if kind != NAK && !is_inform {
        let yours = host.address.octets();
        packet[YOUR_ADDRESS..YOUR_ADDRESS + 4].copy_from_slice(&yours);
    }
    let mut options = Options(packet);
    options.add(MESSAGE_TYPE, &[kind]);
    options.add(SERVER, &service.address.octets());
    if kind != NAK {
        if !is_inform {
            options.add(LEASE_TIME, &LEASE_SECS.to_be_bytes());
            options.add(RENEWAL_TIME, &(LEASE_SECS / 2).to_be_bytes());
            options.add(REBINDING_TIME, &(LEASE_SECS / 8 * 7).to_be_bytes());
        }
        options.describe(service, host, mtu);
    }
    if let Some(id) = option(request, CLIENT_ID) {
        options.add(CLIENT_ID, id);
    }
    let mut packet = options.0;
    packet.push(END);
    if packet.len() < MIN_LEN {
        packet.resize(MIN_LEN, PAD);
    }
    // A client without an address cannot be reached at the one it is about to get.
    let to = if kind == NAK || current.is_unspecified() || !service.contains(current) {
        Ipv4Addr::BROADCAST
    } else {
        current
    };
    Some(Reply {
        to: SocketAddrV4::new(to, CLIENT_PORT),
        packet,
    })
}

struct Options(Vec<u8>);

impl Options {
    fn add(&mut self, code: u8, value: &[u8]) {
        if let Ok(length) = u8::try_from(value.len()) {
            self.0.extend([code, length]);
            self.0.extend(value);
        }
    }

    fn describe(&mut self, service: &AddressService, host: &NetworkHost, mtu: Option<u16>) {
        self.add(NETMASK, &service.netmask().octets());
        self.add(BROADCAST, &service.broadcast().octets());
        if service.is_router {
            self.add(ROUTER, &service.address.octets());
        }
        self.add(NAME_SERVER, &service.address.octets());
        self.add(DOMAIN_NAME, LOCAL_DOMAIN.as_bytes());
        if !host.name.is_empty() {
            self.add(HOST_NAME, host.name.as_bytes());
        }
        if let Some(mtu) = mtu {
            self.add(MTU, &mtu.to_be_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use whiter_core::NetworkHost;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x64];

    fn service() -> AddressService {
        AddressService {
            network: "lan1".to_owned(),
            address: Ipv4Addr::new(10, 1, 0, 1),
            length: 20,
            is_router: true,
            is_shared: false,
            hosts: vec![NetworkHost {
                workload: Default::default(),
                project_id: "p".to_owned(),
                name: "web".to_owned(),
                mac: "02:00:00:00:00:64".to_owned(),
                address: Ipv4Addr::new(10, 1, 2, 3),
                is_served: true,
            }],
        }
    }

    fn request(mac: [u8; 6], current: [u8; 4], options: &[(u8, &[u8])]) -> Vec<u8> {
        let mut packet = vec![0; OPTIONS];
        packet[..4].copy_from_slice(&[REQUEST, 1, 6, 0]);
        packet[4..8].copy_from_slice(b"abcd");
        packet[10] = 0x80;
        packet[12..16].copy_from_slice(&current);
        packet[28..34].copy_from_slice(&mac);
        packet[236..240].copy_from_slice(&MAGIC);
        let mut options_out = Options(packet);
        options_out.0.push(PAD);
        for (code, value) in options {
            options_out.add(*code, value);
        }
        options_out.0.push(END);
        options_out.0
    }

    #[test]
    fn a_client_gets_its_address() -> TestResult {
        let service = service();
        let discover = request(
            MAC,
            [0; 4],
            &[(MESSAGE_TYPE, &[DISCOVER]), (CLIENT_ID, b"me")],
        );
        let offer = answer(&discover, &service, Some(1450)).ok_or("no offer")?;
        assert_eq!(offer.to.to_string(), "255.255.255.255:68");
        assert_eq!(&offer.packet[..12], b"\x02\x01\x06\x00abcd\x00\x00\x80\x00");
        assert_eq!(
            address(&offer.packet, YOUR_ADDRESS),
            Some([10, 1, 2, 3].into())
        );
        let expected: [(u8, &[u8]); 9] = [
            (MESSAGE_TYPE, &[OFFER]),
            (SERVER, &[10, 1, 0, 1]),
            (NETMASK, &[255, 255, 240, 0]),
            (BROADCAST, &[10, 1, 15, 255]),
            (ROUTER, &[10, 1, 0, 1]),
            (NAME_SERVER, &[10, 1, 0, 1]),
            (HOST_NAME, b"web"),
            (MTU, &[5, 170]),
            (CLIENT_ID, b"me"),
        ];
        for (code, value) in expected {
            assert_eq!(option(&offer.packet, code), Some(value), "{code}");
        }

        let ask = |current: [u8; 4], server: [u8; 4], asked: [u8; 4]| {
            let options: [(u8, &[u8]); 3] = [
                (MESSAGE_TYPE, &[ASK]),
                (SERVER, &server),
                (REQUESTED_ADDRESS, &asked),
            ];
            answer(&request(MAC, current, &options), &service, None)
        };
        let ack = ask([0; 4], [10, 1, 0, 1], [10, 1, 2, 3]).ok_or("no ack")?;
        assert_eq!(option(&ack.packet, MESSAGE_TYPE), Some(&[ACK][..]));
        assert_eq!(option(&ack.packet, MTU), None);
        let nak = ask([0; 4], [10, 1, 0, 1], [10, 1, 2, 4]).ok_or("no nak")?;
        assert_eq!(option(&nak.packet, MESSAGE_TYPE), Some(&[NAK][..]));
        assert_eq!(address(&nak.packet, YOUR_ADDRESS), Some([0; 4].into()));
        assert_eq!(option(&nak.packet, NETMASK), None);
        assert_eq!(ask([0; 4], [10, 1, 0, 9], [10, 1, 2, 3]), None);

        // Renewals go straight to the client.
        let renew = request(MAC, [10, 1, 2, 3], &[(MESSAGE_TYPE, &[ASK])]);
        let renewed = answer(&renew, &service, None).ok_or("no renewal")?;
        assert_eq!(renewed.to.to_string(), "10.1.2.3:68");
        assert_eq!(option(&renewed.packet, MESSAGE_TYPE), Some(&[ACK][..]));
        let inform = request(MAC, [10, 1, 2, 9], &[(MESSAGE_TYPE, &[INFORM])]);
        let informed = answer(&inform, &service, None).ok_or("no answer")?;
        assert_eq!(address(&informed.packet, YOUR_ADDRESS), Some([0; 4].into()));
        assert_eq!(option(&informed.packet, LEASE_TIME), None);
        Ok(())
    }

    #[test]
    fn strangers_and_nonsense_are_ignored() {
        let mut service = service();
        let discover = request(MAC, [0; 4], &[(MESSAGE_TYPE, &[DISCOVER])]);
        let stranger = request([2, 0, 0, 0, 0, 1], [0; 4], &[(MESSAGE_TYPE, &[DISCOVER])]);
        assert_eq!(answer(&stranger, &service, None), None);
        for length in 0..discover.len() - 1 {
            assert_eq!(answer(&discover[..length], &service, None), None);
        }
        for (at, value) in [(0, 2), (1, 7), (24, 10), (236, 0), (241, 0), (242, 200)] {
            let mut broken = discover.clone();
            broken[at] = value;
            assert_eq!(answer(&broken, &service, None), None, "{at}");
        }
        service.is_router = false;
        let offer = answer(&discover, &service, None);
        assert!(offer.is_some_and(|offer| option(&offer.packet, ROUTER).is_none()));
        service.hosts[0].is_served = false;
        assert_eq!(answer(&discover, &service, None), None);
    }
}
