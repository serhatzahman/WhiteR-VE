//! Creating a cluster, joining it, and leaving it.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use openraft::{ChangeMembers, CommittedLeaderId};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tracing::info;
use uuid::Uuid;
use whiter_core::{
    ClusterNode, CoreError, CoreResult, NetworkStore, Record, Records, RedbStateStore, StateStore,
    WorkloadChange, validate_node_name,
};
use zeroize::Zeroizing;

use crate::identity::{
    Identity, JoinToken, Settings, create_ca, create_request, hash_secret, random_secret,
    sign_request, storage_error,
};
use crate::log::LogStore;
use crate::raft::{Cluster, Inner, LogId, Member, StoredMembership, Vote};
use crate::rpc::{self, RpcClient};
use crate::server::Revoked;
use crate::state::Marker;

/// The key of the cluster's certificate authority, sealed with the vault passphrase.
const CA_KEY_SECRET: &str = "cluster/ca.key";
const TOKEN_LIFETIME: Duration = Duration::from_secs(3600);
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Permission to join, known by the hash of its secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Invitation {
    secret_hash: String,
    expires: DateTime<Utc>,
}

impl Record for Invitation {
    const KIND: &'static str = "cluster_invitation";

    fn key(&self) -> String {
        self.secret_hash.clone()
    }
}

/// Numbers of hosts are never used twice, because old hosts could still use them.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Counter {
    last_node_id: u64,
}

impl Record for Counter {
    const KIND: &'static str = "cluster_counter";

    fn key(&self) -> String {
        "nodes".to_owned()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Inspection {
    /// Lets the new host check that it has the same vault passphrase.
    vault_sentinel: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct JoinRequest {
    secret: Zeroizing<String>,
    name: String,
    address: String,
    certificate_request: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct JoinReply {
    cluster_id: Uuid,
    node_id: u64,
    certificate: String,
    jwt_secret: Zeroizing<String>,
}

/// Checks an address given by an operator.
fn validate_address(address: &str) -> CoreResult<()> {
    let is_valid = address.rsplit_once(':').is_some_and(|(host, port)| {
        port.parse::<u16>().is_ok_and(|port| port > 0)
            && !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    });
    let is_unspecified = ["0.0.0.0:", "[::]:"]
        .iter()
        .any(|bad| address.starts_with(bad));
    if !is_valid || is_unspecified {
        return Err(CoreError::Validation(format!(
            "'{address}' is not an address and port that other hosts can connect to"
        )));
    }
    Ok(())
}

/// Makes the current state of this host the beginning of a cluster with this host as its only
/// member. `position` has to be beyond everything any other host may have seen.
fn begin(identity: &Identity, store: &RedbStateStore, term: u64, position: u64) -> CoreResult<()> {
    let id = identity.settings.node_id;
    let last = LogId::new(CommittedLeaderId::new(term, id), position);
    let member = Member {
        name: identity.settings.name.clone(),
        address: identity.settings.address.clone(),
        certificate: identity.fingerprint()?,
    };
    let membership = openraft::Membership::new(
        vec![[id].into()],
        std::collections::BTreeMap::from([(id, member)]),
    );
    let marker = Marker {
        last_applied: Some(last),
        membership: StoredMembership::new(Some(last), membership),
    };
    let marker = serde_json::to_string(&marker)
        .map_err(|err| storage_error("failed to encode the cluster state", err))?;
    let log = LogStore::open(&identity.log_path())?;
    log.begin_after(last, &Vote::new(term, id))
        .map_err(|err| storage_error("failed to prepare the replicated log", err))?;
    store.apply_changes(None, &marker)?;
    Ok(())
}

/// Everything a host of its own has belongs to it, whatever it was called before.
fn adopt_everything(store: &RedbStateStore, name: &str) -> CoreResult<()> {
    for workload in store.list_workloads()? {
        if workload.node != name {
            let change = WorkloadChange::TakenOver {
                node: name.to_owned(),
            };
            store.update_workload(workload.vmid, workload.id, workload.revision, change)?;
        }
    }
    for mut tunnel in store.list_tunnels()? {
        tunnel.node = Some(name.to_owned());
        store.put_tunnel(&tunnel)?;
    }
    let nodes = store.list_nodes()?;
    if let Some(node) = nodes.first() {
        store.put_node(&ClusterNode {
            name: name.to_owned(),
            ..node.clone()
        })?;
    }
    for old in nodes.iter().filter(|node| node.name != name) {
        store.delete_node(&old.name)?;
    }
    Ok(())
}

impl Identity {
    /// Turns a host into a cluster of its own, which others can join. Its state stays as it is.
    /// The daemon must not be running.
    pub fn create(
        dir: &Path,
        store: &RedbStateStore,
        name: &str,
        address: &str,
        jwt_secret: Zeroizing<String>,
    ) -> CoreResult<Self> {
        validate_node_name(name)?;
        validate_address(address)?;
        if Self::load(dir)?.is_some() {
            return Err(CoreError::Conflict(
                "this host already is a member of a cluster".to_owned(),
            ));
        }
        std::fs::create_dir_all(dir)
            .map_err(|err| storage_error("failed to create the cluster directory", err))?;
        let cluster_id = Uuid::new_v4();
        let (ca_pem, ca_key) = create_ca(cluster_id)?;
        let (key_pem, request) = create_request()?;
        let certificate_pem = sign_request(&ca_pem, &ca_key, &request, name)?;
        store.put_host_secret(CA_KEY_SECRET, ca_key.as_bytes())?;
        store.put_record(&Counter { last_node_id: 1 })?;
        let identity = Self {
            dir: dir.to_owned(),
            settings: Settings {
                cluster_id,
                node_id: 1,
                name: name.to_owned(),
                address: address.to_owned(),
            },
            ca_pem,
            certificate_pem,
            key_pem,
            jwt_secret,
        };
        adopt_everything(store, name)?;
        begin(&identity, store, 1, 1)?;
        identity.save()?;
        Ok(identity)
    }
}

/// Continues with only this host after the majority of the hosts has been lost for good. Changes
/// that only the lost hosts knew about are gone. All other hosts have to join again as new ones,
/// and their old data must not be used any more. The daemon must not be running.
pub fn recover(dir: &Path, store: &RedbStateStore) -> CoreResult<()> {
    /// Other hosts cannot have seen more changes than this without this host knowing.
    const SAFETY_DISTANCE: u64 = 1_000_000;
    let mut identity = Identity::load(dir)?
        .ok_or_else(|| CoreError::Conflict("this host is not a member of a cluster".to_owned()))?;
    let (term, last) = {
        let log = LogStore::open(&identity.log_path())?;
        let failed = |err| storage_error("failed to read the replicated log", err);
        let vote = log.vote().map_err(failed)?;
        let term = vote.map_or(1, |vote| vote.leader_id().term);
        (term, log.last_index().map_err(failed)?)
    };
    let position = last.saturating_add(SAFETY_DISTANCE);
    // The others belong to the old cluster and cannot take part in this one by accident.
    identity.settings.cluster_id = Uuid::new_v4();
    begin(&identity, store, term.saturating_add(1), position)?;
    identity.save_settings()
}

/// Makes a host without workloads a member of the cluster that issued `token`. Returns once the
/// cluster has accepted it. The state arrives after the daemon has been started. `store` is only
/// used to check the vault passphrase and has to be replaced by an empty one afterwards.
pub async fn join(
    dir: &Path,
    store: &RedbStateStore,
    name: &str,
    address: &str,
    token: &JoinToken,
) -> CoreResult<Identity> {
    validate_node_name(name)?;
    validate_address(address)?;
    if Identity::load(dir)?.is_some() {
        return Err(CoreError::Conflict(
            "this host already is a member of a cluster".to_owned(),
        ));
    }
    let workloads = store.list_workloads()?.len();
    if workloads > 0 {
        return Err(CoreError::Conflict(format!(
            "this host has {workloads} workloads, but joining replaces its state: export or \
             delete them first"
        )));
    }
    let (key_pem, certificate_request) = create_request()?;
    let request = JoinRequest {
        secret: token.secret.clone(),
        name: name.to_owned(),
        address: address.to_owned(),
        certificate_request,
    };
    let mut last_error = CoreError::Validation("the token names no hosts".to_owned());
    for (member, member_address) in &token.members {
        let client = RpcClient::anonymous(&token.ca_pem, member, member_address)?;
        let inspected = client
            .call::<_, Inspection>(rpc::INSPECT, &token.secret, JOIN_TIMEOUT)
            .await;
        let inspection = match inspected {
            Ok(inspection) => inspection,
            Err(err @ CoreError::Unavailable(_)) => {
                last_error = err;
                continue;
            }
            Err(err) => return Err(err),
        };
        store
            .verify_sentinel_json(&inspection.vault_sentinel)
            .map_err(|_| {
                CoreError::Crypto(
                    "the vault passphrase of this host differs from that of the cluster".to_owned(),
                )
            })?;
        let reply: JoinReply = client.call(rpc::JOIN, &request, JOIN_TIMEOUT).await?;
        std::fs::create_dir_all(dir)
            .map_err(|err| storage_error("failed to create the cluster directory", err))?;
        let identity = Identity {
            dir: dir.to_owned(),
            settings: Settings {
                cluster_id: reply.cluster_id,
                node_id: reply.node_id,
                name: name.to_owned(),
                address: address.to_owned(),
            },
            ca_pem: token.ca_pem.clone(),
            certificate_pem: reply.certificate,
            key_pem,
            jwt_secret: reply.jwt_secret,
        };
        // Left over from an earlier membership.
        match std::fs::remove_file(identity.log_path()) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(storage_error("failed to remove an old log", err));
            }
            _ => {}
        }
        identity.save()?;
        return Ok(identity);
    }
    Err(last_error)
}

impl Inner {
    fn invitation(&self, secret: &str) -> CoreResult<Invitation> {
        let hash = hash_secret(secret);
        let invitations: Vec<Invitation> = self.store.records()?;
        invitations
            .into_iter()
            .find(|known| bool::from(known.secret_hash.as_bytes().ct_eq(hash.as_bytes())))
            .filter(|known| known.expires > Utc::now())
            .ok_or_else(|| {
                CoreError::Unauthorized("the join token is not valid any more".to_owned())
            })
    }

    pub(crate) fn inspect(&self, secret: Zeroizing<String>) -> CoreResult<Inspection> {
        self.invitation(&secret)?;
        Ok(Inspection {
            vault_sentinel: self.store.sentinel_json()?,
        })
    }

    /// Accepts a new host. Any member can be asked, but only the leader can do it.
    pub(crate) async fn admit(self: &Arc<Self>, request: JoinRequest) -> CoreResult<JoinReply> {
        let deadline = Instant::now() + JOIN_TIMEOUT;
        if let Some(leader) = self.find_leader(deadline).await? {
            return leader.call(rpc::JOIN, &request, JOIN_TIMEOUT).await;
        }
        validate_node_name(&request.name)?;
        validate_address(&request.address)?;
        let invitation = self.invitation(&request.secret)?;
        let taken =
            |member: &Member| member.name == request.name || member.address == request.address;
        if self.members().iter().any(|(_, member)| taken(member)) {
            return Err(CoreError::Conflict(format!(
                "the name '{}' or the address {} is already used in the cluster",
                request.name, request.address
            )));
        }
        let key = self.store.host_secret(CA_KEY_SECRET)?;
        let key = key.ok_or_else(|| {
            CoreError::Crypto("the key of the cluster certificate is missing".to_owned())
        })?;
        let key = std::str::from_utf8(&key)
            .map_err(|_| CoreError::Crypto("the cluster key is damaged".to_owned()))?;
        let certificate = sign_request(
            &self.identity.ca_pem,
            key,
            &request.certificate_request,
            &request.name,
        )?;
        let fingerprint = Identity {
            dir: Default::default(),
            settings: self.identity.settings.clone(),
            ca_pem: String::new(),
            certificate_pem: certificate.clone(),
            key_pem: Zeroizing::default(),
            jwt_secret: Zeroizing::default(),
        }
        .fingerprint()?;
        // The token is used up before anything else happens, so it cannot be used twice.
        self.store
            .delete_record::<Invitation>(&invitation.secret_hash)?
            .ok_or_else(|| CoreError::Unauthorized("the join token was just used".to_owned()))?;
        let counter = self
            .store
            .upsert_record(Counter { last_node_id: 1 }, |counter| {
                counter.last_node_id += 1;
                Ok(())
            })?;
        let node_id = counter.last_node_id;
        let member = Member {
            name: request.name.clone(),
            address: request.address.clone(),
            certificate: fingerprint,
        };
        self.change_members(ChangeMembers::AddNodes([(node_id, member)].into()), true)
            .await?;
        info!(
            node = request.name,
            node_id, "a new host has joined the cluster"
        );
        Ok(JoinReply {
            cluster_id: self.identity.settings.cluster_id,
            node_id,
            certificate,
            jwt_secret: self.identity.jwt_secret.clone(),
        })
    }

    /// Runs on the leader only.
    pub(crate) async fn remove_member(&self, name: &str) -> CoreResult<()> {
        if !self.is_leader() {
            return Err(CoreError::Unavailable(
                "this host is not the leader".to_owned(),
            ));
        }
        if name == self.identity.node_name() {
            return Err(CoreError::Conflict(
                "the leader cannot remove itself, stop its daemon first so that another host \
                 takes over"
                    .to_owned(),
            ));
        }
        let members = self.members();
        let found = members.iter().find(|(_, member)| member.name == name);
        let Some((id, member)) = found else {
            return Err(CoreError::NotFound(format!(
                "node '{name}' is not in the cluster"
            )));
        };
        let metrics = self.metrics();
        let is_voter = metrics
            .membership_config
            .voter_ids()
            .any(|voter| voter == *id);
        // Fails while workloads are left on it.
        self.store.delete_node(name)?;
        let change = if is_voter {
            ChangeMembers::RemoveVoters([*id].into())
        } else {
            ChangeMembers::RemoveNodes([*id].into())
        };
        self.change_members(change, false).await?;
        self.store.put_record(&Revoked {
            certificate: member.certificate.clone(),
            name: name.to_owned(),
        })?;
        info!(node = name, "a host was removed from the cluster");
        Ok(())
    }
}

impl Cluster {
    /// Creates a token with which one host can join within an hour.
    pub fn invite(&self) -> CoreResult<JoinToken> {
        let now = Utc::now();
        let store = &self.inner.store;
        for old in store.records::<Invitation>()? {
            if old.expires <= now {
                store.delete_record::<Invitation>(&old.secret_hash)?;
            }
        }
        let secret = random_secret();
        store.put_record(&Invitation {
            secret_hash: hash_secret(&secret),
            expires: now + TOKEN_LIFETIME,
        })?;
        let members = self.inner.members().into_iter();
        Ok(JoinToken {
            secret,
            ca_pem: self.inner.identity.ca_pem.clone(),
            members: members.map(|(_, node)| (node.name, node.address)).collect(),
        })
    }

    /// Removes a host without workloads. It cannot take part any more, even if it still runs.
    pub async fn remove_member(&self, name: &str) -> CoreResult<()> {
        let name = name.to_owned();
        self.on_runtime(|inner| async move {
            match inner.find_leader(Instant::now() + JOIN_TIMEOUT).await? {
                None => inner.remove_member(&name).await,
                Some(leader) => leader.call(rpc::REMOVE, &name, JOIN_TIMEOUT).await,
            }
        })
        .await
    }
}
