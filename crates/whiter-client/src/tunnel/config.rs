//! Files as `wg-quick` reads them.

use std::fmt::Write as _;
use std::net::IpAddr;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use whiter_core::IpPrefix;
use zeroize::Zeroizing;

use crate::ClientError;

/// Fits through every network a phone may be in, as in the WireGuard apps for phones.
const DEFAULT_MTU: u16 = 1280;
/// The network stack has room for that many.
const MAX_ADDRESSES: usize = 2;

pub(super) type Key = Zeroizing<[u8; 32]>;

/// One side of a WireGuard network with its private key, so it has no `Debug`.
pub struct TunnelConfig {
    pub(super) private_key: Key,
    pub(super) addresses: Vec<IpAddr>,
    pub(super) mtu: u16,
    pub(super) peers: Vec<PeerConfig>,
}

pub(super) struct PeerConfig {
    pub public_key: Key,
    pub preshared_key: Option<Key>,
    pub host: String,
    pub port: u16,
    pub allowed_ips: Vec<IpPrefix>,
    pub keepalive_secs: Option<u16>,
}

#[derive(Default)]
struct PeerLines {
    public_key: Option<Key>,
    preshared_key: Option<Key>,
    endpoint: Option<(String, u16)>,
    allowed_ips: Vec<IpPrefix>,
    keepalive_secs: Option<u16>,
}

fn wrong(what: impl std::fmt::Display) -> ClientError {
    ClientError::Profile(format!("the WireGuard configuration is not valid: {what}"))
}

/// Never repeats the text, which could be a private key.
fn key(name: &str, text: &str) -> Result<Key, ClientError> {
    let bytes = BASE64.decode(text).map(Zeroizing::new).ok();
    let key = bytes.and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok());
    key.map(Zeroizing::new)
        .ok_or_else(|| wrong(format!("{name} is not a WireGuard key")))
}

fn number(name: &str, text: &str) -> Result<u16, ClientError> {
    text.parse()
        .map_err(|_| wrong(format!("{name} is not a number")))
}

fn prefixes(text: &str) -> Result<Vec<IpPrefix>, ClientError> {
    let parts = text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    parts
        .map(|part| part.parse().map_err(|_| wrong(part)))
        .collect()
}

fn endpoint(text: &str) -> Result<(String, u16), ClientError> {
    let parts = text.rsplit_once(':');
    let parts = parts.and_then(|(host, port)| Some((host, port.parse::<u16>().ok()?)));
    let (host, port) = parts.ok_or_else(|| wrong(format!("Endpoint = {text}")))?;
    let host = host.trim_matches(['[', ']']);
    if host.is_empty() || port == 0 {
        return Err(wrong(format!("Endpoint = {text}")));
    }
    Ok((host.to_owned(), port))
}

impl PeerLines {
    fn set(&mut self, name: &str, value: &str) -> Result<(), ClientError> {
        match name {
            "publickey" => self.public_key = Some(key("PublicKey", value)?),
            "presharedkey" => self.preshared_key = Some(key("PresharedKey", value)?),
            "endpoint" => self.endpoint = Some(endpoint(value)?),
            "allowedips" => self.allowed_ips.extend(prefixes(value)?),
            "persistentkeepalive" if value.eq_ignore_ascii_case("off") => {}
            "persistentkeepalive" => {
                let secs = number("PersistentKeepalive", value)?;
                self.keepalive_secs = Some(secs).filter(|secs| *secs > 0);
            }
            _ => return Err(wrong(format!("nothing is known about {name} of a peer"))),
        }
        Ok(())
    }

    fn finish(self) -> Result<PeerConfig, ClientError> {
        let (host, port) = self
            .endpoint
            .ok_or_else(|| wrong("a peer has no Endpoint, so nothing can connect to it"))?;
        if self.allowed_ips.is_empty() {
            return Err(wrong("a peer has no AllowedIPs"));
        }
        Ok(PeerConfig {
            public_key: self
                .public_key
                .ok_or_else(|| wrong("a peer has no PublicKey"))?,
            preshared_key: self.preshared_key,
            host,
            port,
            allowed_ips: self.allowed_ips.iter().map(IpPrefix::network).collect(),
            keepalive_secs: self.keepalive_secs,
        })
    }
}

impl FromStr for TunnelConfig {
    type Err = ClientError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut private_key = None;
        let mut addresses = Vec::new();
        let mut mtu = DEFAULT_MTU;
        let mut peers: Vec<PeerLines> = Vec::new();
        let mut in_interface = false;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            if line.eq_ignore_ascii_case("[interface]") {
                in_interface = true;
                continue;
            }
            if line.eq_ignore_ascii_case("[peer]") {
                in_interface = false;
                peers.push(PeerLines::default());
                continue;
            }
            // The value may be secret, so the line is not repeated.
            let (name, value) = line
                .split_once('=')
                .ok_or_else(|| wrong("a line is neither a section nor a setting"))?;
            let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
            if !in_interface {
                let peer = peers.last_mut();
                peer.ok_or_else(|| wrong("it has to begin with [Interface]"))?
                    .set(&name, value)?;
                continue;
            }
            match name.as_str() {
                "privatekey" => private_key = Some(key("PrivateKey", value)?),
                "address" => addresses.extend(prefixes(value)?.iter().map(|own| own.address)),
                "mtu" => mtu = number("MTU", value)?,
                // These are about the system, which nothing is changed of here.
                "dns" | "listenport" | "table" | "fwmark" | "preup" | "postup" | "predown"
                | "postdown" | "saveconfig" => {}
                _ => {
                    return Err(wrong(format!(
                        "nothing is known about {name} of an interface"
                    )));
                }
            }
        }
        if !(1..=MAX_ADDRESSES).contains(&addresses.len()) {
            return Err(wrong(format!(
                "the interface needs 1 to {MAX_ADDRESSES} addresses"
            )));
        }
        // IPv6 does not work below.
        if !(1280..=9000).contains(&mtu) {
            return Err(wrong("the MTU has to be between 1280 and 9000"));
        }
        if peers.is_empty() {
            return Err(wrong("it has no peer"));
        }
        let peers = peers.into_iter().map(PeerLines::finish);
        Ok(Self {
            private_key: private_key.ok_or_else(|| wrong("it has no PrivateKey"))?,
            addresses,
            mtu,
            peers: peers.collect::<Result<_, _>>()?,
        })
    }
}

/// What a device needs to reach `network` through a host. `endpoint` is how the host is reached
/// from outside.
pub(super) fn write(
    private_key: &str,
    address: IpAddr,
    host_key: &str,
    endpoint: &str,
    network: &IpPrefix,
) -> Result<Zeroizing<String>, ClientError> {
    let own = if address.is_ipv4() { 32 } else { 128 };
    let mut text = Zeroizing::new(String::with_capacity(512));
    write!(
        text,
        "[Interface]\nPrivateKey = {private_key}\nAddress = {address}/{own}\n\n\
         [Peer]\nPublicKey = {host_key}\nEndpoint = {endpoint}\nAllowedIPs = {network}\n\
         PersistentKeepalive = 25\n"
    )
    .map_err(wrong)?;
    // Says right away what is wrong with the address someone has typed.
    text.parse::<TunnelConfig>()?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIVATE: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    const PUBLIC: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";

    fn sample() -> String {
        format!(
            "# home\n[Interface]\nPrivateKey = {PRIVATE}\nAddress = 10.8.0.7/24, fd00::7/64\n\
             DNS = 10.8.0.1\n\n[peer]\npublickey={PUBLIC}\nAllowedIPs = 10.8.0.9/24, fd00::/64\n\
             AllowedIPs = 192.168.5.0/24 # office\nEndpoint = [2001:db8::1]:51820\n\
             PersistentKeepalive = 25\n"
        )
    }

    #[test]
    fn files_of_wg_quick_are_understood() -> Result<(), ClientError> {
        let config: TunnelConfig = sample().parse()?;
        assert_eq!(config.addresses.len(), 2);
        assert_eq!(config.mtu, DEFAULT_MTU);
        assert_eq!(BASE64.encode(config.private_key.as_slice()), PRIVATE);
        let [peer] = config.peers.as_slice() else {
            return Err(wrong("one peer"));
        };
        assert_eq!((peer.host.as_str(), peer.port), ("2001:db8::1", 51820));
        assert_eq!(peer.keepalive_secs, Some(25));
        let allowed: Vec<_> = peer.allowed_ips.iter().map(ToString::to_string).collect();
        assert_eq!(allowed, ["10.8.0.0/24", "fd00::/64", "192.168.5.0/24"]);
        Ok(())
    }

    #[test]
    fn mistakes_are_explained_without_the_key() {
        let sample = sample();
        for (from, to) in [
            (PRIVATE, "yAnz5TF+lXXJte14tji3zlMN"),
            ("PrivateKey =", "PrivateKey"),
            ("10.8.0.7/24, fd00::7/64", ""),
            ("[Interface]\n", ""),
            ("[peer]", ""),
            ("Endpoint = [2001:db8::1]:51820", ""),
            (":51820", ":0"),
            ("DNS", "MTU = 100\nDNS"),
            ("DNS", "Colour"),
        ] {
            let broken = sample.replacen(from, to, 1);
            let problem = broken.parse::<TunnelConfig>().err();
            let problem = problem.map(|err| err.to_string()).unwrap_or_default();
            assert!(!problem.is_empty(), "{from} -> {to}");
            assert!(!problem.contains("yAnz5TF"), "{problem}");
        }
    }

    #[test]
    fn written_files_can_be_read() -> Result<(), ClientError> {
        let network: IpPrefix = "10.8.0.0/24".parse().map_err(wrong)?;
        let address = IpAddr::from([10, 8, 0, 3]);
        let text = write(PRIVATE, address, PUBLIC, "home.example.com:51820", &network)?;
        let config: TunnelConfig = text.parse()?;
        assert_eq!(config.addresses, [address]);
        assert!(write(PRIVATE, address, PUBLIC, "home.example.com", &network).is_err());
        Ok(())
    }
}
