//! Decides what a name server in a network of workloads does with a question: it knows the names
//! of the workloads, and passes everything else on.

use std::net::Ipv4Addr;

use whiter_core::{AddressService, LOCAL_DOMAIN};

const HEADER_LEN: usize = 12;
const MAX_NAME_LEN: usize = 255;
/// Seconds that others may remember an answer for.
const LIFETIME: u32 = 30;
/// Largest answer over UDP that is announced.
const PAYLOAD: u16 = 1232;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_OPT: u16 = 41;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;

const NO_ERROR: u8 = 0;
const SERVER_FAILURE: u8 = 2;
const NO_SUCH_NAME: u8 = 3;
const NOT_IMPLEMENTED: u8 = 4;
const REFUSED: u8 = 5;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Answer(Vec<u8>),
    /// Somebody else has to know.
    Forward,
    /// Not a question.
    Ignore,
}

fn number(packet: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(packet.get(at..at + 2)?.try_into().ok()?))
}

struct Question {
    /// In lowercase, from left to right.
    labels: Vec<String>,
    kind: u16,
    class: u16,
    /// Where the question ends in the packet.
    end: usize,
}

fn question(packet: &[u8]) -> Option<Question> {
    let (mut labels, mut at) = (Vec::new(), HEADER_LEN);
    loop {
        // Compression makes no sense in the first name, and is not accepted.
        let length = usize::from(*packet.get(at)?);
        at += 1;
        if length == 0 {
            break;
        }
        let label = packet.get(at..at + length).filter(|_| length < 64)?;
        labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
        at += length;
        if at > HEADER_LEN + MAX_NAME_LEN {
            return None;
        }
    }
    Some(Question {
        labels,
        kind: number(packet, at)?,
        class: number(packet, at + 2)?,
        end: at + 4,
    })
}

/// The identifier of a packet and its question, which an answer has to repeat.
pub(crate) fn matches(query: &[u8], answer: &[u8]) -> bool {
    let (Some(asked), Some(answered)) = (question(query), question(answer)) else {
        return false;
    };
    query.get(..2) == answer.get(..2)
        && answer.get(2).is_some_and(|flags| flags & 0x80 != 0)
        && (asked.labels, asked.kind, asked.class)
            == (answered.labels, answered.kind, answered.class)
}

/// Builds an answer to `query`, repeating its question. `records` are their type and content.
fn reply(query: &[u8], question: &Question, code: u8, records: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let has_options = number(query, 10) == Some(1)
        && query.get(question.end) == Some(&0)
        && number(query, question.end + 1) == Some(TYPE_OPT);
    let mut packet = query.get(..question.end).unwrap_or_default().to_vec();
    // An answer with authority to the same operation, for which others can be asked.
    packet[2] = packet[2] & 0x79 | 0x84;
    packet[3] = 0x80 | code;
    let count = u16::try_from(records.len()).unwrap_or(0);
    packet[4..6].copy_from_slice(&1u16.to_be_bytes());
    packet[6..8].copy_from_slice(&count.to_be_bytes());
    packet[8..10].fill(0);
    packet[10..12].copy_from_slice(&u16::from(has_options).to_be_bytes());
    for (kind, content) in records {
        // The name is that of the question.
        packet.extend([0xc0, 0x0c]);
        packet.extend(kind.to_be_bytes());
        packet.extend(CLASS_IN.to_be_bytes());
        packet.extend(LIFETIME.to_be_bytes());
        packet.extend(u16::try_from(content.len()).unwrap_or(0).to_be_bytes());
        packet.extend(content);
    }
    if has_options {
        packet.push(0);
        packet.extend(TYPE_OPT.to_be_bytes());
        packet.extend(PAYLOAD.to_be_bytes());
        packet.extend([0; 6]);
    }
    packet
}

/// Tells the client that nobody has answered.
pub(crate) fn failure(query: &[u8]) -> Option<Vec<u8>> {
    let question = question(query)?;
    let mut packet = reply(query, &question, SERVER_FAILURE, &[]);
    packet[2] &= !0x04;
    Some(packet)
}

fn encode_name(labels: &[&str]) -> Vec<u8> {
    let mut encoded = Vec::new();
    for label in labels {
        if let Ok(length) = u8::try_from(label.len()) {
            encoded.push(length);
            encoded.extend(label.as_bytes());
        }
    }
    encoded.push(0);
    encoded
}

/// Reads names such as `4.3.2.1.in-addr.arpa`.
fn reversed_address(labels: &[&str]) -> Option<Ipv4Addr> {
    let [d, c, b, a, "in-addr", "arpa"] = labels else {
        return None;
    };
    format!("{a}.{b}.{c}.{d}").parse().ok()
}

pub(crate) fn decide(query: &[u8], asker: Ipv4Addr, service: &AddressService) -> Decision {
    let Some(flags) = query.get(2).filter(|_| query.len() > HEADER_LEN) else {
        return Decision::Ignore;
    };
    if flags & 0x80 != 0 {
        return Decision::Ignore;
    }
    let Some(question) = question(query).filter(|_| number(query, 4) == Some(1)) else {
        return Decision::Ignore;
    };
    let answer = |code: u8, records: &[(u16, Vec<u8>)]| {
        Decision::Answer(reply(query, &question, code, records))
    };
    if flags & 0x78 != 0 {
        return answer(NOT_IMPLEMENTED, &[]);
    }
    let labels: Vec<&str> = question.labels.iter().map(String::as_str).collect();
    let name = match labels.as_slice() {
        [name] | [name, LOCAL_DOMAIN] => Some(*name),
        [.., LOCAL_DOMAIN] => Some(""),
        _ => None,
    };
    let wants = |kind: u16| question.class == CLASS_IN && [kind, TYPE_ANY].contains(&question.kind);
    if let Some(name) = name {
        let addresses = service.addresses_of(name, asker);
        if addresses.is_empty() && name != LOCAL_DOMAIN {
            return answer(NO_SUCH_NAME, &[]);
        }
        let wanted = addresses.iter().filter(|_| wants(TYPE_A));
        let records: Vec<_> = wanted
            .map(|address| (TYPE_A, address.octets().to_vec()))
            .collect();
        return answer(NO_ERROR, &records);
    }
    if let Some(address) = reversed_address(&labels).filter(|address| service.contains(*address)) {
        return match service.name_of(address, asker) {
            Some(name) if wants(TYPE_PTR) => {
                let name = encode_name(&[name, LOCAL_DOMAIN]);
                answer(NO_ERROR, &[(TYPE_PTR, name)])
            }
            Some(_) => answer(NO_ERROR, &[]),
            None => answer(NO_SUCH_NAME, &[]),
        };
    }
    if service.is_router {
        Decision::Forward
    } else {
        // Nothing leaves a network that is closed, not even questions.
        answer(REFUSED, &[])
    }
}

/// Addresses of name servers in the format of `/etc/resolv.conf`.
pub(crate) fn name_servers(text: &str) -> Vec<std::net::IpAddr> {
    let lines = text.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some("nameserver")).then(|| words.next())?
    });
    lines.filter_map(|address| address.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use whiter_core::NetworkHost;

    use super::*;

    const WEB: Ipv4Addr = Ipv4Addr::new(10, 1, 0, 7);

    fn service(is_router: bool) -> AddressService {
        AddressService {
            network: "lan1".to_owned(),
            address: Ipv4Addr::new(10, 1, 0, 1),
            length: 24,
            is_router,
            is_shared: true,
            hosts: vec![NetworkHost {
                workload: Default::default(),
                project_id: "p".to_owned(),
                name: "web".to_owned(),
                mac: "02:00:00:00:00:64".to_owned(),
                address: WEB,
                is_served: true,
            }],
        }
    }

    fn query(name: &str, kind: u16) -> Vec<u8> {
        let mut packet = b"id\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00".to_vec();
        let labels: Vec<&str> = name.split('.').filter(|label| !label.is_empty()).collect();
        packet.extend(encode_name(&labels));
        packet.extend(kind.to_be_bytes());
        packet.extend(CLASS_IN.to_be_bytes());
        packet
    }

    /// Code and content of the only record.
    fn ask(name: &str, kind: u16, asker: Ipv4Addr, is_router: bool) -> Option<(u8, Vec<u8>)> {
        let query = query(name, kind);
        match decide(&query, asker, &service(is_router)) {
            Decision::Answer(packet) => {
                assert!(matches(&query, &packet));
                let count = number(&packet, 6);
                let content = packet.get(query.len() + 12..).unwrap_or_default().to_vec();
                assert_eq!(count, Some(u16::from(!content.is_empty())));
                Some((packet[3] & 0x0f, content))
            }
            _ => None,
        }
    }

    #[test]
    fn workloads_have_names() {
        let found = Some((NO_ERROR, WEB.octets().to_vec()));
        for name in ["web", "web.internal", "WEB.Internal"] {
            assert_eq!(ask(name, TYPE_A, WEB, true), found, "{name}");
        }
        assert_eq!(ask("web", 28, WEB, true), Some((NO_ERROR, Vec::new())));
        let missing = Some((NO_SUCH_NAME, Vec::new()));
        for name in ["db", "db.internal", "a.web.internal"] {
            assert_eq!(ask(name, TYPE_A, WEB, true), missing, "{name}");
        }
        // Whoever is not known does not get to know anything about others.
        assert_eq!(ask("web", TYPE_A, [10, 1, 0, 99].into(), true), missing);
        let name = ask("7.0.1.10.in-addr.arpa", TYPE_PTR, WEB, true);
        assert_eq!(name, Some((NO_ERROR, b"\x03web\x08internal\x00".to_vec())));
        assert_eq!(ask("8.0.1.10.in-addr.arpa", TYPE_PTR, WEB, true), missing);
    }

    #[test]
    fn other_names_are_passed_on_if_there_is_a_way() {
        for name in [
            "example.com",
            "",
            "8.8.8.8.in-addr.arpa",
            "internal.example",
        ] {
            assert_eq!(ask(name, TYPE_A, WEB, true), None, "{name}");
            let refused = ask(name, TYPE_A, WEB, false);
            assert_eq!(refused, Some((REFUSED, Vec::new())), "{name}");
        }
        let query = query("example.com", TYPE_A);
        let failed = failure(&query).unwrap_or_default();
        assert!(matches(&query, &failed));
        assert_eq!(failed[3] & 0x0f, SERVER_FAILURE);
        let mut other = failed.clone();
        other[0] = b'x';
        assert!(!matches(&query, &other));
        assert!(!matches(&query, &query));
    }

    #[test]
    fn options_are_answered_and_nonsense_is_not() {
        let service = service(true);
        let mut extended = query("web", TYPE_A);
        let length = extended.len();
        extended[11] = 1;
        extended.extend([0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
        let Decision::Answer(answer) = decide(&extended, WEB, &service) else {
            panic!("no answer");
        };
        assert_eq!(answer.len(), length + 16 + 11);
        assert_eq!(number(&answer, 10), Some(1));

        let plain = query("web", TYPE_A);
        for length in 0..plain.len() {
            assert_eq!(decide(&plain[..length], WEB, &service), Decision::Ignore);
        }
        for (at, value) in [(2, 0x81), (5, 2), (12, 0xc0)] {
            let mut broken = plain.clone();
            broken[at] = value;
            assert_eq!(decide(&broken, WEB, &service), Decision::Ignore, "{at}");
        }
        let servers =
            name_servers("# nameserver 1.1.1.1\nnameserver 9.9.9.9\nsearch x\nnameserver ::1\n");
        assert_eq!(servers.len(), 2);
    }
}
