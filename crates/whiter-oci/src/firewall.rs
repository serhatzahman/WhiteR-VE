//! Keeps the networks of stacks apart.
//!
//! Podman has an option for this, but version 1.4 of its network program, which Ubuntu 24.04
//! has, removes the protection of all networks as soon as any of them is taken down.

use std::fmt::Write;
use std::path::Path;

use whiter_core::CoreResult;
use whiter_storage::process::run;

use crate::compose::MAX_NETWORKS;
use crate::podman_args::BridgeNetwork;

/// Can be loaded any number of times. Published ports are open to everybody, and so to other
/// stacks. Traffic within one network only passes here if the host filters bridges.
const RULES: &str = r#"
add table inet whiter_stacks
add set inet whiter_stacks same { type ifname . ifname; }
add chain inet whiter_stacks forward { type filter hook forward priority -10; policy accept; }
flush chain inet whiter_stacks forward
add rule inet whiter_stacks forward ct status dnat accept
add rule inet whiter_stacks forward iifname "wt*" oifname "wt*" iifname . oifname != @same drop
"#;

/// Separates all bridges of stacks, including those that are created later.
pub(crate) async fn load() -> CoreResult<()> {
    apply(RULES).await
}

/// Allows traffic within the networks of a stack.
pub(crate) async fn admit(vmid: u32) -> CoreResult<()> {
    apply(&format!("{RULES}{}", change("add", vmid))).await
}

/// Succeeds if there is nothing to do.
pub(crate) async fn forget(vmid: u32) -> CoreResult<()> {
    // Only what exists can be deleted.
    let rules = format!("{RULES}{}{}", change("add", vmid), change("delete", vmid));
    apply(&rules).await
}

fn change(action: &str, vmid: u32) -> String {
    (0..MAX_NETWORKS).fold(String::new(), |mut rules, index| {
        let bridge = BridgeNetwork::interface(vmid, index);
        // Writing to a string cannot fail.
        let _ = writeln!(
            rules,
            "{action} element inet whiter_stacks same {{ \"{bridge}\" . \"{bridge}\" }}"
        );
        rules
    })
}

/// Applies all of the rules or none.
async fn apply(rules: &str) -> CoreResult<()> {
    run(Path::new("nft"), &["-f", "-"], Some(rules))
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_network_of_a_stack_is_listed() {
        let rules = change("add", 330);
        assert_eq!(rules.lines().count(), MAX_NETWORKS as usize);
        assert!(
            rules
                .starts_with("add element inet whiter_stacks same { \"wt14as0\" . \"wt14as0\" }\n")
        );
    }
}
