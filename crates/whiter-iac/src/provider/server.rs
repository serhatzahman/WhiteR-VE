//! The gRPC services that Terraform calls.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{RwLock, watch};
use tonic::Status;
use tonic_prost::ProstCodec;
use whiter_client::{ConnectionOptions, Consent, WhiteRClient};
use zeroize::Zeroizing;

use super::messages::{
    Applied, Apply, CheckConfig, Checked, Configure, Diagnostic, DynamicValue, Empty, Health,
    Import, Imported, ImportedResource, Metadata, Plan, Planned, ProviderChecked, ProviderSchema,
    Read, Refreshed, ServerCapabilities, Severity, State, Stopped, TypeName, UpgradeState,
};
use super::resources::{Problem, Resource, path_of, query};
use super::schema::{self, Field, names};
use super::value::{Attr, Attrs, encode_absent};
use crate::IacError;
use crate::engine::Context;

const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_WAIT_MINUTES: f64 = 15.0;
const QUERY: &str = "whiter_query";

struct Session {
    client: WhiteRClient,
    consent: Consent,
}

struct Inner {
    session: RwLock<Option<Arc<Session>>>,
    /// Terraform wants the current operation to end early.
    interrupted: watch::Sender<bool>,
    finished: watch::Sender<bool>,
}

#[derive(Clone)]
pub(super) struct Service(Arc<Inner>);

impl Default for Service {
    fn default() -> Self {
        Self(Arc::new(Inner {
            session: RwLock::default(),
            interrupted: watch::Sender::new(false),
            finished: watch::Sender::new(false),
        }))
    }
}

impl From<IacError> for Problem {
    fn from(err: IacError) -> Self {
        Self::new(err.to_string())
    }
}

fn errors(result: Result<(), Problem>) -> Vec<Diagnostic> {
    let problem = result.err();
    problem
        .map(|problem| problem.into_diagnostic(Severity::Error))
        .into_iter()
        .collect()
}

/// Separates a result from what went wrong.
fn split<T: Default>(result: Result<T, Problem>) -> (T, Vec<Diagnostic>) {
    match result {
        Ok(value) => (value, Vec::new()),
        Err(problem) => (T::default(), errors(Err(problem))),
    }
}

fn resource(type_name: &str) -> Result<Resource, Problem> {
    let mut known = Resource::ALL.into_iter();
    known
        .find(|resource| resource.type_name() == type_name)
        .ok_or_else(|| Problem::new(format!("there is no resource type {type_name}")))
}

fn fields(resource: Resource) -> &'static [Field] {
    match resource {
        Resource::Workload => schema::WORKLOAD,
        Resource::Setting => schema::SETTING,
    }
}

fn encode(resource: Resource, state: Option<&Attrs>) -> Result<DynamicValue, Problem> {
    let encoded = match state {
        Some(state) => state.encode(names(fields(resource))),
        None => encode_absent(),
    };
    Ok(encoded?)
}

fn capabilities() -> Option<ServerCapabilities> {
    Some(ServerCapabilities { plan_destroy: true })
}

async fn until(mut flag: watch::Receiver<bool>) {
    if flag.wait_for(|set| *set).await.is_err() {
        // Nobody can set it any more.
        std::future::pending::<()>().await;
    }
}

fn log(message: &str) {
    eprintln!("{message}");
}

impl Service {
    pub(super) async fn finished(&self) {
        until(self.0.finished.subscribe()).await;
    }

    /// Answers everything that comes from one connection.
    pub(super) async fn speak<S>(self, stream: S) -> Result<(), String>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let service = service_fn(move |request: Request<Incoming>| {
            let service = self.clone();
            async move { Ok::<_, Infallible>(service.answer(request.map(Body::new)).await) }
        });
        hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(stream), service)
            .await
            .map_err(|err| err.to_string())
    }

    async fn answer(&self, request: Request<Body>) -> Response {
        let this = self.clone();
        let method = request.uri().path().to_owned();
        match method.as_str() {
            "/tfplugin6.Provider/GetMetadata" => {
                unary(request, |_: Empty| async { metadata() }).await
            }
            "/tfplugin6.Provider/GetProviderSchema" => {
                unary(request, |_: Empty| async { provider_schema() }).await
            }
            "/tfplugin6.Provider/ValidateProviderConfig" => {
                let answer = |_: Empty| async { ProviderChecked::default() };
                unary(request, answer).await
            }
            "/tfplugin6.Provider/ValidateResourceConfig" => {
                unary(request, |asked: CheckConfig| async move {
                    Checked {
                        diagnostics: errors(check_resource(&asked)),
                    }
                })
                .await
            }
            "/tfplugin6.Provider/ValidateDataResourceConfig" => {
                unary(request, |_: CheckConfig| async { Checked::default() }).await
            }
            "/tfplugin6.Provider/ConfigureProvider" => {
                unary(request, |asked: Configure| async move {
                    Checked {
                        diagnostics: errors(this.configure(&asked).await),
                    }
                })
                .await
            }
            "/tfplugin6.Provider/UpgradeResourceState" => {
                unary(request, |asked: UpgradeState| async move {
                    let (state, diagnostics) = split(upgrade(&asked).map(Some));
                    State { state, diagnostics }
                })
                .await
            }
            "/tfplugin6.Provider/ReadResource" => {
                unary(request, |asked: Read| async move {
                    let result = this.refresh(&asked).await;
                    let (state, diagnostics) = split(result.map(Some));
                    Refreshed {
                        // Losing the state because of a failure would be bad.
                        new_state: state.or(asked.current_state),
                        diagnostics,
                    }
                })
                .await
            }
            "/tfplugin6.Provider/PlanResourceChange" => {
                unary(request, |asked: Plan| async move {
                    match this.plan(&asked).await {
                        Ok(planned) => planned,
                        Err(problem) => Planned {
                            planned_state: asked.proposed_new_state,
                            diagnostics: errors(Err(problem)),
                            ..Planned::default()
                        },
                    }
                })
                .await
            }
            "/tfplugin6.Provider/ApplyResourceChange" => {
                unary(
                    request,
                    |asked: Apply| async move { this.apply(asked).await },
                )
                .await
            }
            "/tfplugin6.Provider/ImportResourceState" => {
                unary(request, |asked: Import| async move {
                    let (imported_resources, diagnostics) = split(this.import(&asked).await);
                    Imported {
                        imported_resources,
                        diagnostics,
                    }
                })
                .await
            }
            "/tfplugin6.Provider/ReadDataSource" => {
                unary(request, |asked: CheckConfig| async move {
                    let (state, diagnostics) = split(this.query(&asked).await.map(Some));
                    State { state, diagnostics }
                })
                .await
            }
            "/tfplugin6.Provider/StopProvider" => {
                unary(request, |_: Empty| async move {
                    this.0.interrupted.send_replace(true);
                    Stopped::default()
                })
                .await
            }
            "/plugin.GRPCController/Shutdown" => {
                unary(request, |_: Empty| async move {
                    this.0.finished.send_replace(true);
                    Empty::default()
                })
                .await
            }
            "/grpc.health.v1.Health/Check" => {
                unary(request, |_: Empty| async { Health { status: 1 } }).await
            }
            _ => Status::unimplemented("this provider does not offer that").into_http::<Body>(),
        }
    }

    async fn configure(&self, asked: &Configure) -> Result<(), Problem> {
        let config = Attrs::decode(asked.config.as_ref())?.unwrap_or_default();
        if config.has_unknown() {
            return Err(Problem::new(
                "the settings of the provider must not depend on resources that do not exist yet",
            ));
        }
        let text = |name| config.text(name).map(str::to_owned);
        let options = ConnectionOptions {
            cluster: text("cluster"),
            endpoint: text("endpoint"),
            token: text("token").map(Zeroizing::new),
            tls_sha256_pin: text("tls_sha256_pin"),
        };
        let minutes = match config.get("approval_wait_minutes") {
            Attr::Number(minutes) => *minutes,
            _ => DEFAULT_WAIT_MINUTES,
        };
        let wait = Duration::try_from_secs_f64(minutes * 60.0)
            .map_err(|_| Problem::new("approval_wait_minutes is not a suitable number"))?;
        let client = options.or_environment().connect().await?;
        let consent = Consent {
            wait,
            always: false,
        };
        *self.0.session.write().await = Some(Arc::new(Session { client, consent }));
        Ok(())
    }

    async fn session(&self) -> Result<Arc<Session>, Problem> {
        let session = self.0.session.read().await.clone();
        session.ok_or_else(|| Problem::new("the provider has not been configured"))
    }

    async fn refresh(&self, asked: &Read) -> Result<DynamicValue, Problem> {
        let resource = resource(&asked.type_name)?;
        let state = Attrs::decode(asked.current_state.as_ref())?;
        let new = match state {
            Some(state) => {
                let session = self.session().await?;
                resource.refresh(&session.client, &state).await?
            }
            None => None,
        };
        encode(resource, new.as_ref())
    }

    async fn plan(&self, asked: &Plan) -> Result<Planned, Problem> {
        let resource = resource(&asked.type_name)?;
        let prior = Attrs::decode(asked.prior_state.as_ref())?;
        let Some(proposed) = Attrs::decode(asked.proposed_new_state.as_ref())? else {
            return Ok(Planned {
                planned_state: Some(encode(resource, None)?),
                ..Planned::default()
            });
        };
        let session = self.0.session.read().await.clone();
        let client = session.as_ref().map(|session| &session.client);
        let plan = resource.plan(client, prior.as_ref(), proposed).await?;
        let warn = |problem: Problem| problem.into_diagnostic(Severity::Warning);
        Ok(Planned {
            planned_state: Some(encode(resource, Some(&plan.state))?),
            requires_replace: plan.replace.into_iter().map(path_of).collect(),
            diagnostics: plan.warnings.into_iter().map(warn).collect(),
        })
    }

    async fn apply(&self, asked: Apply) -> Applied {
        match self.try_apply(&asked).await {
            Ok(state) => Applied {
                new_state: Some(state),
                diagnostics: Vec::new(),
            },
            // A refresh finds out how far it got. Nothing is remembered of what was not created.
            Err(problem) => Applied {
                new_state: asked.prior_state,
                diagnostics: errors(Err(problem)),
            },
        }
    }

    async fn try_apply(&self, asked: &Apply) -> Result<DynamicValue, Problem> {
        let resource = resource(&asked.type_name)?;
        let session = self.session().await?;
        let context = Context {
            client: &session.client,
            consent: session.consent,
            notify: &log,
        };
        let prior = Attrs::decode(asked.prior_state.as_ref())?;
        let planned = Attrs::decode(asked.planned_state.as_ref())?;
        let state = match (prior, planned) {
            (prior, Some(planned)) => Some(resource.put(context, prior.as_ref(), planned).await?),
            (Some(prior), None) => {
                // This may wait for an approval for a long time. It can be repeated at any time.
                tokio::select! {
                    result = resource.delete(context, &prior) => result?,
                    () = until(self.0.interrupted.subscribe()) => {
                        return Err(Problem::new("interrupted"));
                    }
                }
                None
            }
            (None, None) => None,
        };
        encode(resource, state.as_ref())
    }

    async fn import(&self, asked: &Import) -> Result<Vec<ImportedResource>, Problem> {
        let resource = resource(&asked.type_name)?;
        let session = self.session().await?;
        let state = resource.import(&session.client, &asked.id).await?;
        Ok(vec![ImportedResource {
            type_name: asked.type_name.clone(),
            state: Some(encode(resource, Some(&state))?),
        }])
    }

    async fn query(&self, asked: &CheckConfig) -> Result<DynamicValue, Problem> {
        if asked.type_name != QUERY {
            let message = format!("there is no data source {}", asked.type_name);
            return Err(Problem::new(message));
        }
        let config = Attrs::decode(asked.config.as_ref())?.unwrap_or_default();
        let session = self.session().await?;
        let state = query(&session.client, &config).await?;
        Ok(state.encode(names(schema::QUERY))?)
    }
}

fn metadata() -> Metadata {
    let named = |type_name: &str| TypeName {
        type_name: type_name.to_owned(),
    };
    Metadata {
        server_capabilities: capabilities(),
        diagnostics: Vec::new(),
        data_sources: vec![named(QUERY)],
        resources: Resource::ALL
            .map(|resource| named(resource.type_name()))
            .into(),
    }
}

fn provider_schema() -> ProviderSchema {
    let of = |resource: Resource, description| {
        let schema = schema::schema(fields(resource), description);
        (resource.type_name().to_owned(), schema)
    };
    let query = schema::schema(schema::QUERY, "Reads anything the API offers.");
    ProviderSchema {
        provider: Some(schema::schema(schema::PROVIDER, "WhiteR VE clusters.")),
        resource_schemas: HashMap::from([
            of(
                Resource::Workload,
                "A virtual machine, a system container, or a stack of services.",
            ),
            of(
                Resource::Setting,
                "A setting of the cluster that has a name, such as a network or a backup plan.",
            ),
        ]),
        data_source_schemas: HashMap::from([(QUERY.to_owned(), query)]),
        diagnostics: Vec::new(),
        server_capabilities: capabilities(),
    }
}

fn check_resource(asked: &CheckConfig) -> Result<(), Problem> {
    let resource = resource(&asked.type_name)?;
    match Attrs::decode(asked.config.as_ref())? {
        Some(config) => resource.check(&config),
        None => Ok(()),
    }
}

fn upgrade(asked: &UpgradeState) -> Result<DynamicValue, Problem> {
    let resource = resource(&asked.type_name)?;
    if asked.version != 0 {
        return Err(Problem::new(
            "the state was written by a newer version of this provider",
        ));
    }
    let state = match &asked.raw_state {
        Some(raw) => Attrs::decode_json(&raw.json)?,
        None => None,
    };
    encode(resource, state.as_ref())
}

/// Answers a gRPC call that has one request and one answer.
async fn unary<Q, R, F, Fut>(request: Request<Body>, answer: F) -> Response
where
    Q: prost::Message + Default + Send + 'static,
    R: prost::Message + Default + Send + 'static,
    F: FnOnce(Q) -> Fut + Send + 'static,
    Fut: Future<Output = R> + Send + 'static,
{
    struct Answer<F>(Option<F>);

    impl<Q, R, F, Fut> tonic::server::UnaryService<Q> for Answer<F>
    where
        F: FnOnce(Q) -> Fut + Send + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        type Response = R;
        type Future = Pin<Box<dyn Future<Output = Result<tonic::Response<R>, Status>> + Send>>;

        fn call(&mut self, request: tonic::Request<Q>) -> Self::Future {
            let answer = self.0.take().map(|answer| answer(request.into_inner()));
            Box::pin(async move {
                let answer = answer.ok_or_else(|| Status::internal("answered twice"))?;
                Ok(tonic::Response::new(answer.await))
            })
        }
    }

    let mut grpc = tonic::server::Grpc::new(ProstCodec::<R, Q>::default())
        .max_decoding_message_size(MAX_MESSAGE_BYTES)
        .max_encoding_message_size(MAX_MESSAGE_BYTES);
    grpc.unary(Answer(Some(answer)), request)
        .await
        .into_response()
}
