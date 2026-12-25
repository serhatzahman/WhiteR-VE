//! The gRPC service hosts use among themselves: `whiter.cluster.v1.Cluster` with one message
//! type, whose payload is JSON.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use openraft::error::{InstallSnapshotError, RPCError, RaftError, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetwork, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendEntriesResponse, InstallSnapshotRequest, InstallSnapshotResponse,
    SnapshotResponse, VoteRequest, VoteResponse,
};
use openraft::storage::{Snapshot, SnapshotMeta};
use openraft::{OptionalSend, error::Fatal, error::ReplicationClosed};
use prost::Message;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity as TlsIdentity};
use tonic::{Code, Status};
use tonic_prost::ProstCodec;
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult};

use crate::identity::{Identity, certificate_name};
use crate::raft::{Member, NodeId, TypeConfig, Vote};

pub(crate) const SERVICE: &str = "whiter.cluster.v1.Cluster";
/// A snapshot contains the whole state in one message.
const MAX_MESSAGE_BYTES: usize = 512 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) const APPEND: &str = "AppendEntries";
pub(crate) const VOTE: &str = "Vote";
pub(crate) const SNAPSHOT: &str = "InstallSnapshot";
pub(crate) const PROPOSE: &str = "Propose";
pub(crate) const READ_INDEX: &str = "ReadIndex";
pub(crate) const HEARTBEAT: &str = "Heartbeat";
pub(crate) const REMOVE: &str = "RemoveMember";
pub(crate) const INSPECT: &str = "InspectCluster";
pub(crate) const JOIN: &str = "Join";

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Envelope {
    /// Empty from hosts that are not members yet.
    #[prost(string, tag = "1")]
    pub(crate) cluster_id: String,
    #[prost(bytes = "vec", tag = "2")]
    pub(crate) payload: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SnapshotHeader {
    pub(crate) vote: Vote,
    pub(crate) meta: SnapshotMeta<NodeId, Member>,
}

/// Header and content of a snapshot, without encoding the content once more.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct SnapshotMessage {
    #[prost(bytes = "vec", tag = "1")]
    pub(crate) header: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub(crate) content: Vec<u8>,
}

/// Carries an error of this program over gRPC.
pub(crate) fn to_status(err: CoreError) -> Status {
    let code = match &err {
        CoreError::Validation(_) => Code::InvalidArgument,
        CoreError::Unauthorized(_) => Code::Unauthenticated,
        CoreError::Forbidden(_) | CoreError::JitApprovalRequired(_) => Code::PermissionDenied,
        CoreError::NotFound(_) => Code::NotFound,
        CoreError::Conflict(_) => Code::FailedPrecondition,
        CoreError::Unsupported(_) => Code::Unimplemented,
        CoreError::Unavailable(_) => Code::Unavailable,
        _ => Code::Internal,
    };
    let message = match err {
        CoreError::Validation(text)
        | CoreError::Unauthorized(text)
        | CoreError::Forbidden(text)
        | CoreError::NotFound(text)
        | CoreError::Conflict(text)
        | CoreError::Unsupported(text)
        | CoreError::Unavailable(text) => text,
        other => other.to_string(),
    };
    Status::new(code, message)
}

pub(crate) fn from_status(status: &Status) -> CoreError {
    let message = status.message().to_owned();
    match status.code() {
        Code::InvalidArgument => CoreError::Validation(message),
        Code::Unauthenticated => CoreError::Unauthorized(message),
        Code::PermissionDenied => CoreError::Forbidden(message),
        Code::NotFound => CoreError::NotFound(message),
        Code::FailedPrecondition => CoreError::Conflict(message),
        Code::Unimplemented => CoreError::Unsupported(message),
        Code::Internal => CoreError::Storage(message),
        _ => CoreError::Unavailable(format!("the other host did not answer: {message}")),
    }
}

pub(crate) fn encode<T: Serialize>(value: &T) -> CoreResult<Vec<u8>> {
    serde_json::to_vec(value)
        .map_err(|err| CoreError::Storage(format!("failed to encode a message: {err}")))
}

pub(crate) fn decode<T: DeserializeOwned>(payload: &[u8]) -> CoreResult<T> {
    serde_json::from_slice(payload)
        .map_err(|_| CoreError::Validation("the message is not understood".to_owned()))
}

/// Connection to another host, opened on demand and kept.
#[derive(Clone)]
pub(crate) struct RpcClient {
    channel: Channel,
    cluster_id: String,
}

impl RpcClient {
    pub(crate) fn new(identity: &Identity, name: &str, address: &str) -> CoreResult<Self> {
        let own = TlsIdentity::from_pem(&identity.certificate_pem, identity.key_pem.as_str());
        let tls = tls_config(&identity.ca_pem, name).identity(own);
        Self::connect(tls, address, identity.settings.cluster_id.to_string())
    }

    /// For a host that is not a member yet and therefore has no certificate.
    pub(crate) fn anonymous(ca_pem: &str, name: &str, address: &str) -> CoreResult<Self> {
        Self::connect(tls_config(ca_pem, name), address, String::new())
    }

    fn connect(tls: ClientTlsConfig, address: &str, cluster_id: String) -> CoreResult<Self> {
        let invalid = |err| CoreError::Validation(format!("cannot connect to {address}: {err}"));
        let endpoint = Endpoint::from_shared(format!("https://{address}"))
            .and_then(|endpoint| endpoint.tls_config(tls))
            .map_err(invalid)?
            .connect_timeout(CONNECT_TIMEOUT)
            .http2_keep_alive_interval(Duration::from_secs(5))
            .keep_alive_timeout(Duration::from_secs(5))
            .tcp_nodelay(true);
        Ok(Self {
            channel: endpoint.connect_lazy(),
            cluster_id,
        })
    }

    pub(crate) async fn send(
        &self,
        method: &str,
        payload: Vec<u8>,
        timeout: Duration,
    ) -> Result<Vec<u8>, Status> {
        let path = format!("/{SERVICE}/{method}")
            .parse()
            .map_err(|_| Status::internal("invalid method name"))?;
        let mut request = tonic::Request::new(Envelope {
            cluster_id: self.cluster_id.clone(),
            payload,
        });
        request.set_timeout(timeout);
        let mut client = tonic::client::Grpc::new(self.channel.clone())
            .max_decoding_message_size(MAX_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_MESSAGE_BYTES);
        let call = async {
            client
                .ready()
                .await
                .map_err(|err| Status::unavailable(err.to_string()))?;
            let codec = ProstCodec::<Envelope, Envelope>::default();
            client.unary(request, path, codec).await
        };
        let response = tokio::time::timeout(timeout, call)
            .await
            .map_err(|_| Status::deadline_exceeded("no answer in time"))??;
        Ok(response.into_inner().payload)
    }

    pub(crate) async fn call<Q: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        request: &Q,
        timeout: Duration,
    ) -> CoreResult<R> {
        let answer = self.send(method, encode(request)?, timeout).await;
        decode(&answer.map_err(|status| from_status(&status))?)
    }
}

fn tls_config(ca_pem: &str, name: &str) -> ClientTlsConfig {
    ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca_pem))
        .domain_name(certificate_name(name))
}

/// Answers one gRPC call with `answer`, which gets the payload.
pub(crate) async fn respond<F, Fut>(
    request: axum::http::Request<Body>,
    cluster_id: Option<Uuid>,
    answer: F,
) -> Response
where
    F: Fn(Vec<u8>) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = CoreResult<Vec<u8>>> + Send + 'static,
{
    struct Answer<F> {
        cluster_id: Option<Uuid>,
        answer: F,
    }

    impl<F, Fut> tonic::server::UnaryService<Envelope> for Answer<F>
    where
        F: Fn(Vec<u8>) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = CoreResult<Vec<u8>>> + Send + 'static,
    {
        type Response = Envelope;
        type Future =
            Pin<Box<dyn Future<Output = Result<tonic::Response<Envelope>, Status>> + Send>>;

        fn call(&mut self, request: tonic::Request<Envelope>) -> Self::Future {
            let message = request.into_inner();
            let expected = self.cluster_id.map(|id| id.to_string());
            let answer = self.answer.clone();
            Box::pin(async move {
                if expected.is_some_and(|expected| expected != message.cluster_id) {
                    return Err(Status::permission_denied("this is a different cluster"));
                }
                let payload = answer(message.payload).await.map_err(to_status)?;
                Ok(tonic::Response::new(Envelope {
                    cluster_id: String::new(),
                    payload,
                }))
            })
        }
    }

    let mut grpc = tonic::server::Grpc::new(ProstCodec::<Envelope, Envelope>::default())
        .max_decoding_message_size(MAX_MESSAGE_BYTES)
        .max_encoding_message_size(MAX_MESSAGE_BYTES);
    let service = Answer { cluster_id, answer };
    grpc.unary(service, request).await.into_response()
}

/// Connects Raft with other hosts.
pub(crate) struct Network {
    pub(crate) identity: std::sync::Arc<Identity>,
}

pub(crate) struct Connection {
    client: CoreResult<RpcClient>,
}

fn unreachable(message: &str) -> Unreachable {
    Unreachable::new(&std::io::Error::other(message.to_owned()))
}

impl Connection {
    async fn ask<Q: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        request: &Q,
        timeout: Duration,
    ) -> Result<R, Unreachable> {
        let client = self
            .client
            .as_ref()
            .map_err(|err| unreachable(&err.to_string()))?;
        let answer = client.call(method, request, timeout).await;
        answer.map_err(|err| unreachable(&err.to_string()))
    }
}

impl RaftNetworkFactory<TypeConfig> for Network {
    type Network = Connection;

    async fn new_client(&mut self, _target: NodeId, node: &Member) -> Connection {
        Connection {
            client: RpcClient::new(&self.identity, &node.name, &node.address),
        }
    }
}

type Failure<E> = RPCError<NodeId, Member, E>;

impl RaftNetwork<TypeConfig> for Connection {
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendEntriesResponse<NodeId>, Failure<RaftError<NodeId>>> {
        let answer = self.ask(APPEND, &rpc, option.hard_ttl()).await;
        answer.map_err(RPCError::Unreachable)
    }

    async fn install_snapshot(
        &mut self,
        _rpc: InstallSnapshotRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<InstallSnapshotResponse<NodeId>, Failure<RaftError<NodeId, InstallSnapshotError>>>
    {
        // `full_snapshot` sends everything at once.
        Err(unreachable("snapshots are not sent in parts").into())
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<NodeId>,
        option: RPCOption,
    ) -> Result<VoteResponse<NodeId>, Failure<RaftError<NodeId>>> {
        let answer = self.ask(VOTE, &rpc, option.hard_ttl()).await;
        answer.map_err(RPCError::Unreachable)
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot<TypeConfig>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<NodeId>, StreamingError<TypeConfig, Fatal<NodeId>>> {
        let failed = |err: CoreError| StreamingError::Unreachable(unreachable(&err.to_string()));
        let header = encode(&SnapshotHeader {
            vote,
            meta: snapshot.meta,
        })
        .map_err(failed)?;
        let message = SnapshotMessage {
            header,
            content: snapshot.snapshot.into_inner(),
        };
        let client = self
            .client
            .as_ref()
            .map_err(|err| StreamingError::Unreachable(unreachable(&err.to_string())))?;
        let transfer = client.send(SNAPSHOT, message.encode_to_vec(), SNAPSHOT_TIMEOUT);
        tokio::select! {
            closed = cancel => Err(closed.into()),
            answer = transfer => {
                let payload = answer.map_err(|status| failed(from_status(&status)))?;
                decode(&payload).map_err(failed)
            }
        }
    }
}
