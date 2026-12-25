//! Joining a tailnet from inside a container.

use std::path::Path;

use serde_json::Value;
use whiter_core::{CoreError, CoreResult, validate_tailscale_dns};
use whiter_storage::process::run;
use zeroize::Zeroizing;

use crate::guest::host_name;

const KEY_FILE: &str = "/run/whiter-tailscale.key";
/// These run in the container. Most distributions do not package Tailscale, so its own installer
/// is used there, just like by hand.
const INSTALL: &str = "command -v tailscale >/dev/null && exit 0; \
     if command -v curl >/dev/null; then curl -fsSL https://tailscale.com/install.sh; \
     else wget -qO- https://tailscale.com/install.sh; fi | sh";
const STORE_KEY: &str = "umask 077; cat > /run/whiter-tailscale.key";

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub(crate) struct Join {
    pub(crate) auth_key: Zeroizing<String>,
    pub(crate) login_server: Option<String>,
}

/// Installs Tailscale if necessary, joins, and returns the MagicDNS name. `attach` are the
/// arguments of `lxc-attach` up to the command.
pub(crate) async fn join(attach: &[&str], name: &str, join: &Join) -> CoreResult<String> {
    let guest = async |command: &[&str], input: Option<&str>| {
        run(Path::new("lxc-attach"), &[attach, command].concat(), input).await
    };
    guest(&["/bin/sh", "-c", INSTALL], None).await?;
    guest(&["/bin/sh", "-c", STORE_KEY], Some(&join.auth_key)).await?;
    let key = format!("--auth-key=file:{KEY_FILE}");
    let host_name = format!("--hostname={}", host_name(name));
    let server = join
        .login_server
        .as_ref()
        .map(|server| format!("--login-server={server}"));
    let mut up = vec!["tailscale", "up", "--timeout=60s", &key, &host_name];
    up.extend(server.as_deref());
    let joined = guest(&up, None).await;
    let removed = guest(&["rm", "-f", KEY_FILE], None).await;
    joined?;
    removed?;
    let status = guest(&["tailscale", "status", "--json", "--peers=false"], None).await?;
    dns_name(&status)
        .ok_or_else(|| CoreError::Hypervisor("tailscale reports no MagicDNS name".to_owned()))
}

/// The container controls this output, so the name is only taken if it is one.
fn dns_name(status: &str) -> Option<String> {
    let status: Value = serde_json::from_str(status).ok()?;
    let name = status.pointer("/Self/DNSName")?.as_str()?;
    let name = name.trim_end_matches('.');
    validate_tailscale_dns(name).ok()?;
    Some(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_valid_names_are_taken_from_the_container() {
        let status = |name: &str| format!(r#"{{"Self": {{"DNSName": "{name}"}}}}"#);
        assert_eq!(
            dns_name(&status("web.tail1.ts.net.")).as_deref(),
            Some("web.tail1.ts.net")
        );
        assert_eq!(dns_name(&status("")), None);
        assert_eq!(dns_name(&status("a b")), None);
        assert_eq!(dns_name("{}"), None);
        assert_eq!(dns_name("x"), None);
    }
}
