//! Routes of the reverse proxy to workloads.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;
use whiter_core::{ProxyRoute, TailnetService};
use whiter_proxy::{CertificateState, Proxy};

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::handlers::workloads::load_operable;
use crate::runtime::detached;

const ACTION_CREATE: &str = "proxy.create";
const ACTION_DELETE: &str = "proxy.delete";

#[derive(Serialize)]
pub(crate) struct RouteView {
    #[serde(flatten)]
    route: ProxyRoute,
    /// Address the workload is currently reached at. Without one, the proxy answers instead.
    upstream: Option<SocketAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    certificate: Option<CertificateState>,
    /// Why nothing is available in the tailnet.
    #[serde(skip_serializing_if = "Option::is_none")]
    tailnet_error: Option<String>,
}

impl RouteView {
    fn new(state: &AppState, proxy: &Proxy, route: ProxyRoute) -> Self {
        let runtime = &state.runtime.network;
        let certificate = route.domain.as_ref().filter(|_| route.https);
        Self {
            upstream: runtime.upstream(route.id),
            certificate: certificate.map(|domain| {
                proxy
                    .certificate(domain)
                    .unwrap_or(CertificateState::Pending)
            }),
            tailnet_error: runtime
                .tailnet_failure()
                .filter(|_| route.tailnet.is_some()),
            route,
        }
    }
}

impl AppState {
    fn require_proxy(&self) -> Result<&Arc<Proxy>, ApiError> {
        self.proxy
            .as_ref()
            .ok_or_else(|| ApiError::Unsupported("the proxy is not enabled".to_owned()))
    }

    async fn refresh_routes_or_log(&self) {
        if let Err(err) = self.refresh_routes().await {
            warn!(error = %err, "failed to update the routes of the proxy");
        }
    }
}

pub(crate) async fn list(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<RouteView>>, ApiError> {
    let proxy = state.require_proxy()?;
    let mut routes = state.store.list_proxy_routes()?;
    routes.retain(|route| auth.can_access_project(&route.project_id));
    let views = routes
        .into_iter()
        .map(|route| RouteView::new(&state, proxy, route));
    Ok(Json(views.collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteRequest {
    vmid: u32,
    port: u16,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    https: bool,
    #[serde(default)]
    tailnet: Option<TailnetService>,
    #[serde(default)]
    target_address: Option<IpAddr>,
}

fn check_entrances(proxy: &Proxy, route: &ProxyRoute) -> Result<(), ApiError> {
    let missing = if route.domain.is_some() && !proxy.has_public_entrance() {
        "routes with a domain need --proxy-http or --proxy-https"
    } else if route.https && !proxy.offers_https() {
        "certificates need --proxy-http, --proxy-https, and --acme"
    } else if !route.https && route.domain.is_some() && proxy.http_address().is_none() {
        "routes without https need --proxy-http"
    } else {
        return Ok(());
    };
    Err(ApiError::Unsupported(missing.to_owned()))
}

/// Makes a port of a workload available under a name.
pub(crate) async fn create(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<RouteRequest>,
) -> Result<(StatusCode, Json<RouteView>), ApiError> {
    let workload = load_operable(&state, &auth, req.vmid, ACTION_CREATE)?;
    let route = ProxyRoute {
        id: Uuid::new_v4(),
        project_id: workload.project_id,
        vmid: req.vmid,
        port: req.port,
        domain: req.domain,
        https: req.https,
        tailnet: req.tailnet,
        target_address: req.target_address,
    };
    route.validate()?;
    let target = format!("route/{}", route.id);
    // The name of the host in the tailnet, and what the host can reach, are not theirs.
    if route.tailnet.is_some() || route.target_address.is_some() {
        let project = &route.project_id;
        state.audit_denial(&auth, project, ACTION_CREATE, &target, auth.require_admin())?;
    }
    check_entrances(state.require_proxy()?, &route)?;
    detached(async move {
        let scope = AuditScope::begin(&state, &auth, &route.project_id, ACTION_CREATE, &target)?;
        scope.finish(state.store.create_proxy_route(&route).map_err(Into::into))?;
        state.refresh_routes_or_log().await;
        let view = RouteView::new(&state, state.require_proxy()?, route);
        Ok((StatusCode::CREATED, Json(view)))
    })
    .await
}

pub(crate) async fn delete(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(id): Path<Uuid>,
) -> Result<Json<ProxyRoute>, ApiError> {
    let missing = || ApiError::NotFound(format!("route {id} not found"));
    let mut routes = state.store.list_proxy_routes()?.into_iter();
    let route = routes
        .find(|route| route.id == id && auth.can_access_project(&route.project_id))
        .ok_or_else(missing)?;
    let target = format!("route/{id}");
    let permission = auth.require_operator_for_project(&route.project_id);
    state.audit_denial(&auth, &route.project_id, ACTION_DELETE, &target, permission)?;
    detached(async move {
        let scope = AuditScope::begin(&state, &auth, &route.project_id, ACTION_DELETE, &target)?;
        let removed = scope.finish(state.store.delete_proxy_route(id).map_err(Into::into))?;
        state.refresh_routes_or_log().await;
        removed
            .map(Json)
            .ok_or_else(|| ApiError::NotFound(format!("route {id} not found")))
    })
    .await
}
