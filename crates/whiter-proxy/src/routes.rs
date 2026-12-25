//! The routes that are currently in effect.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock};

use tokio::sync::Notify;
use uuid::Uuid;

/// Route with the current address of its workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRoute {
    pub id: Uuid,
    pub domain: Option<String>,
    pub https: bool,
    /// Whether the local entrance leads to it.
    pub tailnet: bool,
    /// `None` while the workload cannot be reached.
    pub upstream: Option<SocketAddr>,
}

#[derive(Default)]
struct Index {
    by_domain: HashMap<String, ActiveRoute>,
    by_id: HashMap<Uuid, ActiveRoute>,
}

#[derive(Default)]
pub(crate) struct Routes {
    index: RwLock<Arc<Index>>,
    changed: Notify,
}

impl Routes {
    fn index(&self) -> Arc<Index> {
        Arc::clone(&self.index.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn replace(&self, routes: Vec<ActiveRoute>) {
        let with_domain = routes.iter().filter_map(|route| {
            let domain = route.domain.clone()?;
            Some((domain, route.clone()))
        });
        let index = Index {
            by_domain: with_domain.collect(),
            by_id: routes.into_iter().map(|route| (route.id, route)).collect(),
        };
        let has_new_domain = {
            let old = self.index();
            let mut domains = index.by_domain.keys();
            domains.any(|domain| !old.by_domain.contains_key(domain))
        };
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(index);
        if has_new_domain {
            self.changed.notify_one();
        }
    }

    /// Completes when a domain has been added since the last call.
    pub(crate) async fn changed(&self) {
        self.changed.notified().await;
    }

    pub(crate) fn for_domain(&self, domain: &str) -> Option<ActiveRoute> {
        self.index().by_domain.get(domain).cloned()
    }

    pub(crate) fn for_tailnet(&self, id: Uuid) -> Option<ActiveRoute> {
        let index = self.index();
        index.by_id.get(&id).filter(|route| route.tailnet).cloned()
    }

    /// Domains that need a certificate.
    pub(crate) fn https_domains(&self) -> Vec<String> {
        let index = self.index();
        let routes = index.by_domain.iter().filter(|(_, route)| route.https);
        routes.map(|(domain, _)| domain.clone()).collect()
    }
}
