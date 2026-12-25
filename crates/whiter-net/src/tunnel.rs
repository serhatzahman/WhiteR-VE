//! WireGuard interfaces of the host.

use std::fmt::Write;
use std::path::Path;

use tokio::process::Command;
use whiter_core::{CoreResult, IpPrefix, Tunnel, TunnelPeerStatus};
use whiter_storage::process::{run, run_command};
use zeroize::Zeroizing;

use crate::bridge::exists;
use crate::link::{self, ip};

/// Leaves room for the headers in packets of 1500 bytes.
const DEFAULT_MTU: u16 = 1420;

/// Configuration in the format of `wg`. The values have been validated.
fn config(tunnel: &Tunnel, private_key: &str) -> Zeroizing<String> {
    // Grows without leaving copies of the key behind.
    let mut text = Zeroizing::new(String::with_capacity(256 + tunnel.peers.len() * 16 * 1024));
    // Writing to a string cannot fail.
    let _ = writeln!(
        text,
        "[Interface]\nPrivateKey = {private_key}\nListenPort = {}",
        tunnel.listen_port
    );
    for peer in &tunnel.peers {
        let allowed: Vec<String> = peer.allowed_ips.iter().map(IpPrefix::to_string).collect();
        let _ = writeln!(
            text,
            "[Peer]\nPublicKey = {}\nAllowedIPs = {}\nPersistentKeepalive = {}",
            peer.public_key,
            allowed.join(", "),
            peer.keepalive_secs.unwrap_or(0)
        );
        if let Some(endpoint) = &peer.endpoint {
            let _ = writeln!(text, "Endpoint = {endpoint}");
        }
    }
    text
}

/// Creates the interface or changes it. Connections to peers that stay are kept.
pub(crate) async fn apply(tunnel: &Tunnel, private_key: &str) -> CoreResult<()> {
    tunnel.validate()?;
    let name = tunnel.name.as_str();
    link::ensure_own(name)?;
    let routes = tunnel.peers.iter().flat_map(|peer| &peer.allowed_ips);
    let routes: Vec<IpPrefix> = routes.copied().collect();
    let mut wanted = routes.clone();
    wanted.push(tunnel.address.network());
    link::ensure_unused(name, &wanted).await?;

    if !exists(name) {
        ip(&["link", "add", "name", name, "type", "wireguard"]).await?;
        link::mark(name, "tunnel").await?;
    }
    let mut command = Command::new("wg");
    command
        .args(["syncconf", name, "/dev/stdin"])
        .env("WG_ENDPOINT_RESOLUTION_RETRIES", "1");
    run_command(command, Some(&config(tunnel, private_key))).await?;
    link::set_address(name, Some(tunnel.address)).await?;
    let mtu = tunnel.mtu.unwrap_or(DEFAULT_MTU).to_string();
    ip(&["link", "set", "dev", name, "mtu", &mtu, "up"]).await?;
    link::set_routes(name, &routes).await
}

pub(crate) async fn status(tunnel: &Tunnel) -> CoreResult<Vec<TunnelPeerStatus>> {
    let output = run(Path::new("wg"), &["show", &tunnel.name, "dump"], None).await?;
    // Its first line has the private key.
    let output = Zeroizing::new(output);
    let mut peers = parse_status(&output);
    for peer in &mut peers {
        let known = tunnel.peers.iter();
        if let Some(known) = known.clone().find(|p| p.public_key == peer.public_key) {
            peer.name.clone_from(&known.name);
        }
    }
    Ok(peers)
}

fn parse_status(dump: &str) -> Vec<TunnelPeerStatus> {
    let peer = |line: &str| {
        let fields: Vec<&str> = line.split('\t').collect();
        let &[
            public_key,
            _shared_key,
            endpoint,
            _allowed,
            handshake,
            received,
            sent,
            ..,
        ] = fields.as_slice()
        else {
            return None;
        };
        Some(TunnelPeerStatus {
            name: String::new(),
            public_key: public_key.to_owned(),
            endpoint: (endpoint != "(none)").then(|| endpoint.to_owned()),
            last_handshake: handshake.parse().ok().filter(|time| *time > 0),
            received_bytes: received.parse().unwrap_or_default(),
            sent_bytes: sent.parse().unwrap_or_default(),
        })
    };
    dump.lines().skip(1).filter_map(peer).collect()
}

#[cfg(test)]
mod tests {
    use whiter_core::{TunnelPeer, generate_tunnel_keys};

    use super::*;

    #[test]
    fn configuration_lists_every_peer() -> CoreResult<()> {
        let (private, public) = generate_tunnel_keys();
        let tunnel = Tunnel {
            name: "wg1".to_owned(),
            node: None,
            address: "10.9.0.1/24".parse()?,
            listen_port: 51820,
            mtu: None,
            public_key: public,
            peers: vec![TunnelPeer {
                name: "other".to_owned(),
                public_key: "KEY=".to_owned(),
                endpoint: Some("192.0.2.1:51820".to_owned()),
                allowed_ips: vec!["10.9.0.2/32".parse()?, "10.8.0.0/16".parse()?],
                keepalive_secs: Some(25),
            }],
        };
        assert_eq!(
            config(&tunnel, &private).as_str(),
            format!(
                "[Interface]\nPrivateKey = {}\nListenPort = 51820\n[Peer]\nPublicKey = KEY=\n\
                 AllowedIPs = 10.9.0.2/32, 10.8.0.0/16\nPersistentKeepalive = 25\n\
                 Endpoint = 192.0.2.1:51820\n",
                private.as_str()
            )
        );
        Ok(())
    }

    #[test]
    fn status_never_contains_the_private_key() {
        let dump = "PRIVATE\tPUBLIC\t51820\toff\n\
                    A=\t(none)\t192.0.2.1:51820\t10.0.0.0/8\t1700000000\t12\t34\toff\n\
                    B=\t(none)\t(none)\t(none)\t0\t0\t0\t25\n";
        let peers = parse_status(dump);
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].last_handshake, Some(1_700_000_000));
        assert_eq!((peers[0].received_bytes, peers[0].sent_bytes), (12, 34));
        assert_eq!((peers[1].last_handshake, &peers[1].endpoint), (None, &None));
        assert!(!format!("{peers:?}").contains("PRIVATE"));
        assert!(parse_status("").is_empty());
    }
}
