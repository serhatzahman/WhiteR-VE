//! Bridges that workloads can be connected to.

use std::collections::BTreeSet;
use std::sync::{PoisonError, RwLock};

/// Those the operator has allowed on the command line, and those of managed networks, which come
/// and go. Shared by everything that connects workloads.
#[derive(Debug, Default)]
pub struct AllowedBridges {
    fixed: BTreeSet<String>,
    managed: RwLock<BTreeSet<String>>,
}

impl AllowedBridges {
    pub fn new(fixed: impl IntoIterator<Item = String>) -> Self {
        Self {
            fixed: fixed.into_iter().collect(),
            managed: RwLock::default(),
        }
    }

    pub fn contains(&self, bridge: &str) -> bool {
        self.fixed.contains(bridge)
            || self
                .managed
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(bridge)
    }

    pub fn insert(&self, network: &str) {
        self.managed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(network.to_owned());
    }

    /// Bridges from the command line stay allowed.
    pub fn remove(&self, network: &str) {
        self.managed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(network);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_networks_come_and_go() {
        let bridges = AllowedBridges::new(["vmbr0".to_owned()]);
        assert!(bridges.contains("vmbr0") && !bridges.contains("lan1"));
        bridges.insert("lan1");
        assert!(bridges.contains("lan1"));
        bridges.remove("lan1");
        bridges.remove("vmbr0");
        assert!(bridges.contains("vmbr0") && !bridges.contains("lan1"));
    }
}
