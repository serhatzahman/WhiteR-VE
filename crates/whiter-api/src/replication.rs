//! Copies workloads to hosts outside the cluster, and starts them there if the cluster is lost.
//!
//! Both sides are configured separately. The receiving host knows its *sources* by a token, and
//! the sending cluster knows its *sites*. A site never contacts a source, so a cluster that has
//! been broken into can neither read nor delete the copies it has sent.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use subtle::ConstantTimeEq;
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_backup::{
    Digest, MAX_BATCH, MAX_POINTS, Point, PointStore, Protection, Replica, Retention, Shelf,
    SiteClient, validate_name, validate_url,
};
use whiter_core::{CoreResult, Progress, Record, Records, Workload};
use zeroize::Zeroizing;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::{AuthContext, extract_bearer_token};
use crate::cluster::done;
use crate::copies::{Placement, blocking, days, now_text};
use crate::error::ApiError;
use crate::handlers::cluster::{administer, administer_approved};
use crate::handlers::jit::{ACTION_DELETE_REPLICA, replica_target};
use crate::handlers::workloads::{JitQuery, audit_target, load_operable};
use crate::request::RequestMeta;
use crate::tasks::Task;

const ACTION_REPLICATE: &str = "workload.replicate";
const MIN_INTERVAL_MINUTES: u32 = 5;
const MAX_INTERVAL_MINUTES: u32 = 31 * 24 * 60;
const MAX_PROTECT_DAYS: u16 = 365;
/// A failed run is repeated after this time, even if the next one would only be much later.
const RETRY_MINUTES: u32 = 15;

/// Cluster or host that may send copies to this one.
#[derive(Clone, Serialize, Deserialize)]
struct ReplicationSource {
    name: String,
    token_sha256: Digest,
    /// Copies stay at least that long, whatever the source says.
    protect_days: u16,
    created_utc: String,
}

impl Record for ReplicationSource {
    const KIND: &'static str = "replication_source";

    fn key(&self) -> String {
        self.name.clone()
    }
}

/// Host that keeps copies of workloads of this cluster.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ReplicationSite {
    name: String,
    url: String,
    certificate_sha256: Option<String>,
}

impl Record for ReplicationSite {
    const KIND: &'static str = "replication_site";

    fn key(&self) -> String {
        self.name.clone()
    }
}

fn site_secret(name: &str) -> String {
    format!("site/{name}")
}

#[derive(Clone, Serialize, Deserialize)]
struct ReplicationJob {
    workload: Uuid,
    site: String,
    every_minutes: u32,
    keep: u16,
    enabled: bool,
    last_attempt_utc: Option<String>,
    last_success_utc: Option<String>,
    last_error: Option<String>,
}

impl Record for ReplicationJob {
    const KIND: &'static str = "replication_job";

    fn key(&self) -> String {
        self.workload.to_string()
    }
}

impl ReplicationJob {
    fn is_due(&self, now: DateTime<Utc>) -> bool {
        let last = self.last_attempt_utc.as_deref();
        let Some(last) = last.and_then(|last| DateTime::parse_from_rfc3339(last).ok()) else {
            return self.enabled;
        };
        let minutes = match self.last_error {
            Some(_) => self.every_minutes.min(RETRY_MINUTES),
            None => self.every_minutes,
        };
        self.enabled && last + Duration::minutes(minutes.into()) <= now
    }
}

impl AppState {
    pub(crate) fn require_replicas(&self) -> Result<Arc<PointStore>, ApiError> {
        self.replicas.clone().ok_or_else(|| {
            ApiError::Unsupported("this host does not keep copies of other sites".to_owned())
        })
    }

    pub(crate) fn forget_replication(&self, workload: Uuid) -> CoreResult<()> {
        let key = workload.to_string();
        self.store.delete_record::<ReplicationJob>(&key).map(|_| ())
    }

    /// The site that gets copies of a workload, and when the last one arrived there.
    pub(crate) fn replicated_to(
        &self,
        workload: Uuid,
    ) -> CoreResult<Option<(String, DateTime<Utc>)>> {
        let job: Option<ReplicationJob> = self.store.record(&workload.to_string())?;
        let Some(job) = job.filter(|job| job.enabled) else {
            return Ok(None);
        };
        let last = job.last_success_utc.as_deref();
        let last = last.and_then(|last| DateTime::parse_from_rfc3339(last).ok());
        Ok(last.map(|last| (job.site, last.with_timezone(&Utc))))
    }
}

// The receiving side.

#[derive(Serialize)]
pub(crate) struct SourceInfo {
    name: String,
    protect_days: u16,
    created_utc: String,
}

pub(crate) async fn list_sources(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<SourceInfo>>, ApiError> {
    auth.require_admin()?;
    let sources: Vec<ReplicationSource> = state.store.records()?;
    let info = |source: ReplicationSource| SourceInfo {
        name: source.name,
        protect_days: source.protect_days,
        created_utc: source.created_utc,
    };
    Ok(Json(sources.into_iter().map(info).collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceRequest {
    name: String,
    #[serde(default)]
    protect_days: u16,
}

#[derive(Serialize)]
pub(crate) struct SourceToken {
    /// Shown only once.
    token: Zeroizing<String>,
}

pub(crate) async fn create_source(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<SourceRequest>,
) -> Result<(StatusCode, Json<SourceToken>), ApiError> {
    validate_name(&req.name)?;
    if req.protect_days > MAX_PROTECT_DAYS {
        return Err(ApiError::BadRequest(format!(
            "copies can be protected for up to {MAX_PROTECT_DAYS} days"
        )));
    }
    let target = format!("replication_source/{}", req.name);
    let change = move |state: AppState| async move {
        state.require_replicas()?;
        let mut bytes = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(bytes.as_mut());
        let secret = Zeroizing::new(Digest::of(bytes.as_ref()).to_string());
        state.store.create_record(&ReplicationSource {
            name: req.name.clone(),
            token_sha256: Digest::of(secret.as_bytes()),
            protect_days: req.protect_days,
            created_utc: now_text(),
        })?;
        let token = Zeroizing::new(format!("{}.{}", req.name, secret.as_str()));
        Ok((StatusCode::CREATED, Json(SourceToken { token })))
    };
    administer(state, auth, "replication.create_source", target, change).await
}

/// The copies stay.
pub(crate) async fn delete_source(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&name)?;
    let target = format!("replication_source/{name}");
    let change = move |state: AppState| async move {
        let deleted = state.store.delete_record::<ReplicationSource>(&name)?;
        deleted.map(|_| done()).ok_or_else(no_such_source)
    };
    administer(state, auth, "replication.delete_source", target, change).await
}

fn no_such_source() -> ApiError {
    ApiError::NotFound("there is no such source".to_owned())
}

/// The source a request comes from, according to its token.
pub(crate) struct FromSource {
    source: ReplicationSource,
    request: RequestMeta,
}

impl FromRequestParts<AppState> for FromSource {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Ok(request) = RequestMeta::from_request_parts(parts, state).await;
        let token = extract_bearer_token(&parts.headers)?;
        let (name, secret) = token.split_once('.').unwrap_or_default();
        let source: Option<ReplicationSource> = match validate_name(name) {
            Ok(()) => state.store.record(name)?,
            Err(_) => None,
        };
        let hash = Digest::of(secret.as_bytes());
        let is_right = |source: &ReplicationSource| {
            bool::from(hash.as_ref().ct_eq(source.token_sha256.as_ref()))
        };
        match source.filter(is_right) {
            Some(source) => Ok(Self { source, request }),
            None => {
                state.runtime.counters.auth_failure();
                Err(ApiError::Unauthorized("invalid token".to_owned()))
            }
        }
    }
}

pub(crate) async fn missing_chunks(
    State(state): State<AppState>,
    FromSource { source, .. }: FromSource,
    Path(workload): Path<Uuid>,
    Json(digests): Json<Vec<Digest>>,
) -> Result<Json<Vec<Digest>>, ApiError> {
    let store = state.require_replicas()?;
    if digests.len() > MAX_BATCH {
        return Err(ApiError::BadRequest(format!(
            "only {MAX_BATCH} digests are accepted at a time"
        )));
    }
    blocking(move || store.missing(&source.name, workload, &digests))
        .await
        .map(Json)
}

pub(crate) async fn put_chunk(
    State(state): State<AppState>,
    FromSource { source, .. }: FromSource,
    Path((workload, digest)): Path<(Uuid, Digest)>,
    content: Bytes,
) -> Result<StatusCode, ApiError> {
    let store = state.require_replicas()?;
    blocking(move || store.put_chunk(&source.name, workload, digest, &content)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn add_point(
    State(state): State<AppState>,
    FromSource { source, request }: FromSource,
    Path(workload): Path<Uuid>,
    Json(point): Json<Point>,
) -> Result<StatusCode, ApiError> {
    let store = state.require_replicas()?;
    if point.workload.id != workload {
        return Err(ApiError::BadRequest(
            "the copy belongs to another workload".to_owned(),
        ));
    }
    point.validate()?;
    let auth = AuthContext::system(&format!("source {}", source.name), request);
    let target = format!("replica/{}/{workload}", source.name);
    let scope = AuditScope::begin(&state, &auth, "*", "replica.receive", &target)?;
    let protection = Protection {
        time: days(source.protect_days),
        immutable: false,
    };
    let retention = Retention::last(point.keep);
    let added = blocking(move || store.add_point(&source.name, &point, &retention, protection));
    let added = added.await;
    scope.finish(added.map(|()| StatusCode::NO_CONTENT))
}

pub(crate) async fn list_replicas(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<Replica>>, ApiError> {
    auth.require_admin()?;
    let store = state.require_replicas()?;
    blocking(move || store.list()).await.map(Json)
}

pub(crate) async fn delete_replica(
    State(state): State<AppState>,
    auth: AuthContext,
    headers: HeaderMap,
    Query(query): Query<JitQuery>,
    Path((source, workload)): Path<(String, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&source)?;
    let store = state.require_replicas()?;
    let target = format!("replica/{source}/{workload}");
    let approved_target = replica_target(&source, workload);
    let change = move |_: AppState| async move {
        blocking(move || store.delete(&source, workload)).await?;
        Ok(done())
    };
    let ticket = (&headers, &query, approved_target);
    administer_approved(state, auth, ACTION_DELETE_REPLICA, target, ticket, change).await
}

/// How a copy becomes a workload of this cluster.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PromoteRequest {
    /// The newest one if it is left out.
    #[serde(default)]
    point: Option<Uuid>,
    vmid: u32,
    project_id: String,
    /// Which storage pool to use instead of each one of the source. Others keep their name.
    #[serde(default)]
    pools: BTreeMap<String, String>,
    /// The same for bridges.
    #[serde(default)]
    networks: BTreeMap<String, String>,
}

/// Creates a stopped workload from a copy. The copy stays.
pub(crate) async fn promote_replica(
    State(state): State<AppState>,
    auth: AuthContext,
    Path((source, id)): Path<(String, Uuid)>,
    Json(req): Json<PromoteRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "replica.promote";
    validate_name(&source)?;
    whiter_core::validate_project_id(&req.project_id)?;
    let target = format!("replica/{source}/{id}");
    state.audit_denial(
        &auth,
        &req.project_id,
        ACTION,
        &target,
        auth.require_admin(),
    )?;
    let store = state.require_replicas()?;
    let (reader, name, wanted) = (Arc::clone(&store), source.clone(), req.point);
    let point = blocking(move || reader.point(&name, id, wanted)).await?;
    let placement = Placement {
        vmid: req.vmid,
        project_id: req.project_id,
        pools: req.pools,
        networks: req.networks,
        copy_as: None,
    };
    let offer = placement.offer(&point, &state.node)?;
    let scope = AuditScope::begin(&state, &auth, &placement.project_id, ACTION, &target)?;
    let tasks = state.runtime.tasks.clone();
    Ok(tasks.spawn(scope, |progress| async move {
        let shelf = Shelf { store, source };
        state.restore(offer, &point, &shelf, &progress).await
    }))
}

// The sending side.

pub(crate) async fn list_sites(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ReplicationSite>>, ApiError> {
    auth.require_admin()?;
    Ok(Json(state.store.records()?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SiteRequest {
    url: String,
    /// Needed unless a public authority has issued the certificate.
    #[serde(default)]
    certificate_sha256: Option<String>,
    /// From the other side. Kept if it is left out.
    #[serde(default)]
    token: Option<Zeroizing<String>>,
}

/// Stores how to reach a site, after trying it.
pub(crate) async fn put_site(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
    Json(req): Json<SiteRequest>,
) -> Result<Json<ReplicationSite>, ApiError> {
    const MAX_TOKEN_BYTES: usize = 200;
    validate_name(&name)?;
    validate_url(&req.url)?;
    let is_token = |token: &Zeroizing<String>| {
        token.len() <= MAX_TOKEN_BYTES && token.bytes().all(|b| b.is_ascii_graphic())
    };
    if !req.token.as_ref().is_none_or(is_token) {
        return Err(ApiError::BadRequest("the token is not valid".to_owned()));
    }
    let target = format!("replication_site/{name}");
    let change = move |state: AppState| async move {
        let site = ReplicationSite {
            name,
            url: req.url,
            certificate_sha256: req.certificate_sha256,
        };
        let token = match req.token {
            Some(token) => token,
            None => state.site_token(&site.name)?,
        };
        let fingerprint = site.certificate_sha256.as_deref();
        SiteClient::new(&site.url, fingerprint, token.clone())?
            .check()
            .await?;
        let secret = site_secret(&site.name);
        state.store.put_host_secret(&secret, token.as_bytes())?;
        state.store.put_record(&site)?;
        Ok(Json(site))
    };
    administer(state, auth, "replication.put_site", target, change).await
}

pub(crate) async fn delete_site(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&name)?;
    let target = format!("replication_site/{name}");
    let change = move |state: AppState| async move {
        let jobs: Vec<ReplicationJob> = state.store.records()?;
        let users = jobs.iter().filter(|job| job.site == name).count();
        if users > 0 {
            return Err(ApiError::Conflict(format!(
                "{users} workloads are still copied to this site"
            )));
        }
        let deleted = state.store.delete_record::<ReplicationSite>(&name)?;
        state.store.delete_host_secret(&site_secret(&name))?;
        deleted.map(|_| done()).ok_or_else(no_such_site)
    };
    administer(state, auth, "replication.delete_site", target, change).await
}

fn no_such_site() -> ApiError {
    ApiError::NotFound("there is no such site".to_owned())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobRequest {
    site: String,
    every_minutes: u32,
    keep: u16,
    #[serde(default = "enabled")]
    enabled: bool,
}

fn enabled() -> bool {
    true
}

#[derive(Serialize)]
pub(crate) struct JobInfo {
    #[serde(flatten)]
    job: ReplicationJob,
    running: bool,
}

fn no_job(vmid: u32) -> ApiError {
    ApiError::NotFound(format!("workload {vmid} is not copied to another site"))
}

impl AppState {
    fn site_token(&self, name: &str) -> Result<Zeroizing<String>, ApiError> {
        let secret = self.store.host_secret(&site_secret(name))?;
        let token = secret.and_then(|secret| String::from_utf8(secret.to_vec()).ok());
        token
            .map(Zeroizing::new)
            .ok_or_else(|| ApiError::BadRequest("the token of the site is needed".to_owned()))
    }

    fn job_info(&self, job: ReplicationJob) -> Json<JobInfo> {
        let running = self.runtime.copies.is_pending(job.workload);
        Json(JobInfo { job, running })
    }

    /// Copying a workload elsewhere gives all of its content away, so only administrators may
    /// decide about it.
    fn load_replicated(
        &self,
        auth: &AuthContext,
        vmid: u32,
        action: &str,
    ) -> Result<Workload, ApiError> {
        let workload = load_operable(self, auth, vmid, action)?;
        let target = audit_target(&workload);
        self.audit_denial(
            auth,
            &workload.project_id,
            action,
            &target,
            auth.require_admin(),
        )?;
        Ok(workload)
    }

    fn replication_job(&self, workload: &Workload) -> Result<ReplicationJob, ApiError> {
        let job = self.store.record(&workload.id.to_string())?;
        job.ok_or_else(|| no_job(workload.vmid))
    }
}

pub(crate) async fn get_job(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<JobInfo>, ApiError> {
    let workload = state.store.get_workload(vmid)?;
    let workload = workload.filter(|workload| auth.can_access_project(&workload.project_id));
    let workload = workload.ok_or_else(|| no_job(vmid))?;
    let job = state.replication_job(&workload)?;
    Ok(state.job_info(job))
}

pub(crate) async fn put_job(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
    Json(req): Json<JobRequest>,
) -> Result<Json<JobInfo>, ApiError> {
    const ACTION: &str = "workload.put_replication";
    let workload = state.load_replicated(&auth, vmid, ACTION)?;
    validate_name(&req.site)?;
    if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&req.every_minutes) {
        return Err(ApiError::BadRequest(format!(
            "the interval must be between {MIN_INTERVAL_MINUTES} and {MAX_INTERVAL_MINUTES} minutes"
        )));
    }
    if !(1..=MAX_POINTS).contains(&req.keep) {
        return Err(ApiError::BadRequest(format!(
            "between 1 and {MAX_POINTS} copies can be kept"
        )));
    }
    let project = &workload.project_id;
    let scope = AuditScope::begin(&state, &auth, project, ACTION, &audit_target(&workload))?;
    let stored = async {
        let site: Option<ReplicationSite> = state.store.record(&req.site)?;
        site.ok_or_else(no_such_site)?;
        let initial = ReplicationJob {
            workload: workload.id,
            site: req.site.clone(),
            every_minutes: req.every_minutes,
            keep: req.keep,
            enabled: req.enabled,
            last_attempt_utc: None,
            last_success_utc: None,
            last_error: None,
        };
        let job = state.store.upsert_record(initial, |job| {
            if job.site != req.site {
                // The other site has nothing yet.
                job.last_attempt_utc = None;
                job.last_success_utc = None;
                job.last_error = None;
            }
            job.site.clone_from(&req.site);
            job.every_minutes = req.every_minutes;
            job.keep = req.keep;
            job.enabled = req.enabled;
            Ok(())
        })?;
        Ok(state.job_info(job))
    };
    scope.finish(stored.await)
}

/// The copies at the site stay.
pub(crate) async fn delete_job(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    const ACTION: &str = "workload.delete_replication";
    let workload = state.load_replicated(&auth, vmid, ACTION)?;
    let project = &workload.project_id;
    let scope = AuditScope::begin(&state, &auth, project, ACTION, &audit_target(&workload))?;
    let deleted = state
        .replication_job(&workload)
        .and_then(|_| Ok(state.forget_replication(workload.id)?));
    scope.finish(deleted.map(|()| done()))
}

/// Copies a workload now.
pub(crate) async fn run_job(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(vmid): Path<u32>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    let workload = state.load_replicated(&auth, vmid, ACTION_REPLICATE)?;
    state.replication_job(&workload)?;
    state.begin_replication(&auth, &workload)
}

/// What a run has achieved.
#[derive(Serialize)]
struct Replicated {
    point: Uuid,
    taken_utc: String,
}

impl AppState {
    fn begin_replication(
        &self,
        auth: &AuthContext,
        workload: &Workload,
    ) -> Result<(StatusCode, Json<Task>), ApiError> {
        let (vmid, id) = (workload.vmid, workload.id);
        let pending = self.runtime.copies.begin(id).ok_or_else(|| {
            ApiError::Conflict(format!("workload {vmid} is already being copied"))
        })?;
        let target = audit_target(workload);
        let scope = AuditScope::begin(self, auth, &workload.project_id, ACTION_REPLICATE, &target)?;
        let state = self.clone();
        Ok(self.runtime.tasks.spawn(scope, |progress| async move {
            let _pending = pending;
            let _turn = state.runtime.copies.turn.lock().await;
            state.replicate(vmid, id, &progress).await
        }))
    }

    /// Starts the runs that are due. Call this regularly.
    pub async fn replicate_due(&self) -> CoreResult<()> {
        let jobs: Vec<ReplicationJob> = self.store.records()?;
        let now = Utc::now();
        let due: HashSet<Uuid> = jobs
            .iter()
            .filter(|job| job.is_due(now))
            .map(|job| job.workload)
            .collect();
        for workload in self.local_workloads()? {
            let is_ready = due.contains(&workload.id)
                && workload.migration.is_none()
                && !self.runtime.copies.is_pending(workload.id);
            if !is_ready {
                continue;
            }
            let auth = AuthContext::system("replication", RequestMeta::internal());
            if let Err(err) = self.begin_replication(&auth, &workload) {
                warn!(vmid = workload.vmid, error = %err, "failed to begin a copy");
            }
        }
        Ok(())
    }

    fn change_job(
        &self,
        id: Uuid,
        change: impl Fn(&mut ReplicationJob),
    ) -> CoreResult<ReplicationJob> {
        self.store
            .change_record::<ReplicationJob>(&id.to_string(), |job| {
                change(job);
                Ok(())
            })
    }

    async fn replicate(
        &self,
        vmid: u32,
        id: Uuid,
        progress: &Progress,
    ) -> Result<Replicated, ApiError> {
        let taken_utc = now_text();
        let job = self.change_job(id, |job| {
            job.last_attempt_utc = Some(taken_utc.clone());
            // What is true if this host fails now.
            job.last_error = Some("the last run was interrupted".to_owned());
        })?;
        let result = self.copy_to_site(vmid, id, &job, progress).await;
        let failure = result.as_ref().err();
        let failure = failure.map(|err| err.public_message().to_owned());
        if let Some(reason) = &failure {
            warn!(vmid, site = job.site, reason, "failed to copy a workload");
        }
        let noted = self.change_job(id, |job| {
            if failure.is_none() {
                job.last_success_utc = Some(taken_utc.clone());
            }
            job.last_error.clone_from(&failure);
        });
        if let Err(err) = noted {
            // It may have been switched off in the meantime.
            debug!(vmid, error = %err, "the result of a copy could not be stored");
        }
        result
    }

    async fn copy_to_site(
        &self,
        vmid: u32,
        id: Uuid,
        job: &ReplicationJob,
        progress: &Progress,
    ) -> Result<Replicated, ApiError> {
        let site: Option<ReplicationSite> = self.store.record(&job.site)?;
        let site = site.ok_or_else(no_such_site)?;
        let token = self.site_token(&site.name)?;
        let client = SiteClient::new(&site.url, site.certificate_sha256.as_deref(), token)?;
        // Before anything is held for it.
        client.check().await?;

        let point = self
            .capture((vmid, id), job.keep, &client, None, progress)
            .await?
            .point;
        client.add_point(&point).await?;
        Ok(Replicated {
            point: point.id,
            taken_utc: point.taken_utc,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_runs_are_repeated_sooner() -> Result<(), chrono::ParseError> {
        let at = |text: &str| -> Result<DateTime<Utc>, chrono::ParseError> {
            Ok(DateTime::parse_from_rfc3339(text)?.to_utc())
        };
        let mut job = ReplicationJob {
            workload: Uuid::nil(),
            site: "s".to_owned(),
            every_minutes: 60,
            keep: 1,
            enabled: true,
            last_attempt_utc: None,
            last_success_utc: None,
            last_error: None,
        };
        let now = at("2027-01-01T12:00:00Z")?;
        assert!(job.is_due(now));
        job.last_attempt_utc = Some("2027-01-01T11:30:00Z".to_owned());
        assert!(!job.is_due(now));
        assert!(job.is_due(at("2027-01-01T12:30:00Z")?));
        job.last_error = Some("no connection".to_owned());
        assert!(job.is_due(now));
        job.enabled = false;
        assert!(!job.is_due(now));
        Ok(())
    }
}
