//! Membership of the host in a tailnet, through the Tailscale client that is installed on it.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use whiter_core::network::TAILNET_PATH;
use whiter_core::{
    CoreError, CoreResult, IpPrefix, TailnetServe, TailnetSettings, TailnetStatus,
    validate_auth_key,
};
use whiter_storage::process::run;

use crate::link::conflict;

/// The client waits forever for things that need a human.
const TIMEOUT: Duration = Duration::from_secs(90);

async fn tailscale(args: &[&str], secret: Option<&str>) -> CoreResult<String> {
    let command = run(Path::new("tailscale"), args, secret);
    tokio::time::timeout(TIMEOUT, command)
        .await
        .unwrap_or_else(|_| {
            Err(CoreError::Hypervisor(format!(
                "tailscale {} did not finish, the tailnet may have to allow this first",
                args.first().unwrap_or(&"")
            )))
        })
}

fn unexpected(err: serde_json::Error) -> CoreError {
    CoreError::Hypervisor(format!("unexpected output of tailscale: {err}"))
}

/// Go writes `null` for empty lists and maps.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    own: Option<Node>,
    current_tailnet: Option<Tailnet>,
    peer: Option<BTreeMap<String, Node>>,
    health: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<std::net::IpAddr>>,
    #[serde(default)]
    online: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Tailnet {
    #[serde(default)]
    name: String,
}

fn parse_status(output: &str) -> CoreResult<TailnetStatus> {
    let status: Status = serde_json::from_str(output).map_err(unexpected)?;
    let peers = status.peer.unwrap_or_default();
    let own = status.own;
    let dns_name = own.as_ref().map(|node| node.dns_name.trim_end_matches('.'));
    Ok(TailnetStatus {
        state: status.backend_state,
        dns_name: dns_name.filter(|name| !name.is_empty()).map(str::to_owned),
        addresses: own.and_then(|node| node.addresses).unwrap_or_default(),
        tailnet: status.current_tailnet.map(|tailnet| tailnet.name),
        peers_total: peers.len(),
        peers_online: peers.values().filter(|peer| peer.online).count(),
        warnings: status.health.unwrap_or_default(),
    })
}

pub(crate) async fn status() -> CoreResult<TailnetStatus> {
    parse_status(&tailscale(&["status", "--json"], None).await?)
}

fn up_arguments(settings: &TailnetSettings, has_key: bool) -> Vec<String> {
    let routes: Vec<String> = settings
        .advertise_routes
        .iter()
        .map(IpPrefix::to_string)
        .collect();
    let mut args = vec![
        "up".to_owned(),
        // Everything that is not listed gets its default value.
        "--reset".to_owned(),
        "--timeout=60s".to_owned(),
        format!("--accept-dns={}", settings.accept_dns),
        format!("--accept-routes={}", settings.accept_routes),
        format!("--advertise-exit-node={}", settings.advertise_exit_node),
        format!("--advertise-routes={}", routes.join(",")),
        format!("--ssh={}", settings.ssh),
    ];
    if let Some(server) = &settings.login_server {
        args.push(format!("--login-server={server}"));
    }
    if let Some(name) = &settings.hostname {
        args.push(format!("--hostname={name}"));
    }
    if has_key {
        args.push("--auth-key=file:/dev/stdin".to_owned());
    }
    args
}

pub(crate) async fn join(settings: &TailnetSettings, auth_key: Option<&str>) -> CoreResult<()> {
    settings.validate()?;
    match auth_key {
        Some(key) => validate_auth_key(key)?,
        // The client would print a link and wait.
        None if status().await?.state == "NeedsLogin" => {
            return conflict("an auth key is needed to join a tailnet");
        }
        None => {}
    }
    if settings.advertise_exit_node || !settings.advertise_routes.is_empty() {
        crate::link::set_kernel_option("ipv4/ip_forward", "1")?;
        if settings
            .advertise_routes
            .iter()
            .any(|r| r.address.is_ipv6())
        {
            crate::link::set_kernel_option("ipv6/conf/all/forwarding", "1")?;
        }
    }
    let args = up_arguments(settings, auth_key.is_some());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    tailscale(&args, auth_key).await.map(|_| ())
}

pub(crate) async fn leave() -> CoreResult<()> {
    tailscale(&["logout"], None).await.map(|_| ())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ServeConfig {
    #[serde(rename = "TCP")]
    tcp: Option<BTreeMap<u16, Listener>>,
    web: Option<BTreeMap<String, Site>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Listener {
    #[serde(rename = "HTTPS")]
    https: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Site {
    handlers: Option<BTreeMap<String, Handler>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Handler {
    proxy: String,
}

#[derive(Debug, PartialEq)]
struct Served {
    port: u16,
    https: bool,
    /// `None` if it was not made available here.
    target: Option<String>,
}

fn parse_served(output: &str) -> CoreResult<Vec<Served>> {
    let config: ServeConfig = serde_json::from_str(output).map_err(unexpected)?;
    let sites = config.web.unwrap_or_default();
    let target = |port: u16| {
        let suffix = format!(":{port}");
        let (_, site) = sites.iter().find(|(name, _)| name.ends_with(&suffix))?;
        let handlers = site.handlers.as_ref()?;
        let proxy = &handlers.get("/").filter(|_| handlers.len() == 1)?.proxy;
        proxy.contains(TAILNET_PATH).then(|| proxy.clone())
    };
    let listeners = config.tcp.unwrap_or_default();
    let served = listeners.iter().map(|(port, listener)| Served {
        port: *port,
        https: listener.https,
        target: target(*port),
    });
    Ok(served.collect())
}

fn listener(port: u16, https: bool) -> String {
    format!("--{}={port}", if https { "https" } else { "http" })
}

/// Services of the operator stay as they are.
pub(crate) async fn serve(services: &[TailnetServe]) -> CoreResult<()> {
    let mut present = parse_served(&tailscale(&["serve", "status", "--json"], None).await?)?;
    for served in &present {
        let Some(target) = &served.target else {
            continue;
        };
        let is_wanted = services.iter().any(|wanted| {
            wanted.service.port == served.port
                && wanted.service.https == served.https
                && wanted.target == *target
        });
        if !is_wanted {
            let listener = listener(served.port, served.https);
            tailscale(&["serve", &listener, "off"], None).await?;
        }
    }
    present.retain(|served| {
        served.target.is_none()
            || services
                .iter()
                .any(|wanted| Some(&wanted.target) == served.target.as_ref())
    });
    let mut result = Ok(());
    for wanted in services {
        let port = wanted.service.port;
        let present = present.iter().find(|served| served.port == port);
        let added = match present {
            Some(Served { target: None, .. }) => conflict(format!(
                "port {port} is already served in the tailnet by something else"
            )),
            Some(served) if served.https == wanted.service.https => Ok(()),
            _ => {
                let listener = listener(port, wanted.service.https);
                let args = ["serve", "--bg", "--yes", &listener, &wanted.target];
                tailscale(&args, None).await.map(|_| ())
            }
        };
        // One that does not work must not keep the others from working.
        if result.is_ok() {
            result = added;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_of_the_client_is_read() -> CoreResult<()> {
        let status = parse_status(
            r#"{"BackendState":"Running","Self":{"DNSName":"host.tail1.ts.net.",
            "TailscaleIPs":["100.64.0.1"]},"CurrentTailnet":{"Name":"example"},"Health":null,
            "Peer":{"a":{"Online":true},"b":{"DNSName":"b.","TailscaleIPs":null}}}"#,
        )?;
        assert_eq!(status.dns_name.as_deref(), Some("host.tail1.ts.net"));
        assert_eq!((status.peers_total, status.peers_online), (2, 1));
        assert_eq!(status.addresses.len(), 1);
        let status = parse_status(r#"{"BackendState":"NeedsLogin","Self":null}"#)?;
        assert_eq!(status.dns_name, None);
        assert!(parse_status("x").is_err());
        Ok(())
    }

    #[test]
    fn every_setting_is_passed_on() -> CoreResult<()> {
        let settings = TailnetSettings {
            login_server: Some("https://hs.example.com".to_owned()),
            hostname: Some("node1".to_owned()),
            accept_dns: true,
            advertise_routes: vec!["10.1.0.0/24".parse()?, "10.2.0.0/24".parse()?],
            ..TailnetSettings::default()
        };
        assert_eq!(
            up_arguments(&settings, true).join(" "),
            "up --reset --timeout=60s --accept-dns=true --accept-routes=false \
             --advertise-exit-node=false --advertise-routes=10.1.0.0/24,10.2.0.0/24 --ssh=false \
             --login-server=https://hs.example.com --hostname=node1 --auth-key=file:/dev/stdin"
        );
        Ok(())
    }

    #[test]
    fn own_services_are_told_from_others() -> CoreResult<()> {
        let served = parse_served(
            r#"{"TCP":{"443":{"HTTPS":true},"8080":{"HTTP":true},"22":{"TCPForward":"x"}},
            "Web":{"h.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:81/_whiter/1"}}},
            "h.ts.net:8080":{"Handlers":{"/":{"Path":"/srv"}}}}}"#,
        )?;
        let own: Vec<(u16, bool, bool)> = served
            .iter()
            .map(|served| (served.port, served.https, served.target.is_some()))
            .collect();
        assert_eq!(
            own,
            [(22, false, false), (443, true, true), (8080, false, false)]
        );
        assert!(parse_served("{}")?.is_empty());
        Ok(())
    }
}
