//! The connection to a cluster and everything that can be read from it.

use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError, RwLock};

use futures_util::future::{join, join3, join4};
use serde_json::Value;
use whiter_client::{
    ApiRequest, AppOffer, AppUpdates, CatalogItem, ClientError, ClusterOverview, ClusterProfile,
    Details, Energy, HostHealth, InstalledApp, LibraryItem, Method, NetworkState, Recovery,
    Repository, RouteState, ServerTask, TokenState, Tunnel, TunnelConfig, TunnelState,
    WhiteRClient, fingerprint,
};
use whiter_core::{
    AlertRule, JitApproval, JitApprovalStatus, ProjectQuota, SecretEntry, SecretKind,
    StoragePoolStatus, TailnetStatus, Workload, WorkloadStatus,
};
use zeroize::Zeroizing;

use crate::BridgeError;
use crate::models::*;

/// How a cluster is reached. It has no `Debug` because the tunnel contains a private key.
#[derive(Clone, uniffi::Record)]
pub struct Profile {
    pub name: String,
    /// The first one that answers is used.
    pub addresses: Vec<String>,
    /// SHA-256 fingerprint that someone has accepted. Without it, only certificates of public
    /// authorities are trusted.
    pub certificate: Option<String>,
    /// WireGuard configuration as `wg-quick` reads it. Addresses on its other side are reached
    /// through it, without any other program.
    pub tunnel: Option<String>,
}

impl Profile {
    async fn open_tunnel(&self) -> Result<Option<Tunnel>, BridgeError> {
        Ok(match self.tunnel.clone().map(Zeroizing::new) {
            Some(tunnel) => Some(Tunnel::open(&tunnel).await?),
            None => None,
        })
    }

    pub(crate) async fn connect(self) -> Result<WhiteRClient, BridgeError> {
        let tunnel = self.open_tunnel().await?;
        Ok(WhiteRClient::connect_through(&self.into(), tunnel).await?)
    }
}

impl From<Profile> for ClusterProfile {
    fn from(profile: Profile) -> Self {
        Self {
            name: profile.name,
            endpoints: profile.addresses,
            tls_sha256_pin: profile.certificate,
        }
    }
}

#[derive(uniffi::Record)]
pub struct Login {
    pub cluster: Arc<Cluster>,
    /// Opens the cluster again without the password, until it expires.
    pub token: String,
    pub expires_in_secs: u64,
    pub user: User,
}

impl Login {
    pub(crate) fn new(client: WhiteRClient, login: whiter_client::Login) -> Self {
        let client = client.with_bearer_token(login.access_token.as_str());
        Self {
            cluster: Arc::new(Cluster::new(client)),
            token: login.access_token.to_string(),
            expires_in_secs: login.expires_in_secs,
            user: login.user.into(),
        }
    }
}

/// Addresses as someone has typed them. `https` and the port of WhiteR VE may be left out.
#[uniffi::export]
pub fn parse_addresses(text: String) -> Vec<String> {
    whiter_client::parse_addresses(&text)
}

/// Fails with what is wrong with a WireGuard configuration.
#[uniffi::export]
pub fn check_tunnel(configuration: String) -> Result<(), BridgeError> {
    Zeroizing::new(configuration).parse::<TunnelConfig>()?;
    Ok(())
}

#[uniffi::export(async_runtime = "tokio")]
pub async fn log_in(
    profile: Profile,
    username: String,
    password: String,
    code: Option<String>,
) -> Result<Login, BridgeError> {
    let password = Zeroizing::new(password);
    let has_certificate = profile.certificate.is_some();
    let client = profile.connect().await?;
    match client.login(&username, &password, code.as_deref()).await {
        Ok(login) => Ok(Login::new(client, login)),
        Err(err) => Err(unless_unknown(err, &client, has_certificate).await),
    }
}

/// Why nobody was logged in. The server may only have a certificate that it has made itself.
pub(crate) async fn unless_unknown(
    err: ClientError,
    client: &WhiteRClient,
    has_certificate: bool,
) -> BridgeError {
    let may_be_unknown = matches!(err, ClientError::Network(_)) && !has_certificate;
    if may_be_unknown
        && client.endpoint().starts_with("https:")
        && let Ok(fingerprint) = fingerprint(client.endpoint(), client.tunnel()).await
    {
        return BridgeError::UnknownCertificate { fingerprint };
    }
    BridgeError::before_login(err)
}

/// Uses the token of an earlier login. The first request shows whether it is still valid.
#[uniffi::export(async_runtime = "tokio")]
pub async fn resume(profile: Profile, token: String) -> Result<Arc<Cluster>, BridgeError> {
    let client = profile.connect().await?;
    Ok(Arc::new(Cluster::new(client.with_bearer_token(token))))
}

/// What [`Cluster::join_tunnel`] has prepared.
#[derive(uniffi::Record)]
pub struct TunnelAccess {
    /// For [`Profile::tunnel`]. It contains the private key of this device.
    pub configuration: String,
    /// Address of the cluster in the tunnel.
    pub address: String,
}

#[derive(uniffi::Object)]
pub struct Cluster(RwLock<WhiteRClient>);

pub(crate) fn all<T, U: From<T>>(items: Vec<T>) -> Vec<U> {
    items.into_iter().map(Into::into).collect()
}

/// Lists that someone may not see, or that the host does not have, are empty. Only a login that has ended is an error.
/// The bridges of the host come first, because most workloads belong to its network.
fn bridges_to_offer(of_host: Vec<String>, managed: impl Iterator<Item = String>) -> Vec<String> {
    let mut all = of_host;
    for name in managed {
        if !all.contains(&name) {
            all.push(name);
        }
    }
    all
}

pub(crate) fn visible<T>(answer: Result<Vec<T>, BridgeError>) -> Result<Vec<T>, BridgeError> {
    match answer {
        Err(BridgeError::Refused { .. }) => Ok(Vec::new()),
        other => other,
    }
}

impl Cluster {
    fn new(client: WhiteRClient) -> Self {
        Self(RwLock::new(client))
    }

    /// Whatever has begun with it goes on if the cluster is reached in another way later.
    pub(crate) fn client(&self) -> WhiteRClient {
        let client = self.0.read().unwrap_or_else(PoisonError::into_inner);
        client.clone()
    }

    pub(crate) async fn read<T: serde::de::DeserializeOwned>(
        &self,
        path: &[&str],
    ) -> Result<T, BridgeError> {
        Ok(self.client().get(path).await?)
    }

    pub(crate) async fn read_on<T: serde::de::DeserializeOwned>(
        &self,
        host: Option<&str>,
        path: &[&str],
    ) -> Result<T, BridgeError> {
        Ok(self.client().read(&ApiRequest::get(path).on(host)).await?)
    }

    async fn open_tickets(&self) -> Result<Vec<JitApproval>, BridgeError> {
        let mut tickets: Vec<JitApproval> = self.read(&["jit", "requests"]).await?;
        tickets.retain(|ticket| ticket.status == JitApprovalStatus::Pending);
        Ok(tickets)
    }

    async fn answer(&self, id: &str, verb: &str) -> Result<(), BridgeError> {
        let path = ["jit", "requests", id, verb];
        self.client()
            .call(&ApiRequest::new(Method::POST, &path))
            .await?;
        Ok(())
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// The address that has answered.
    pub fn address(&self) -> String {
        self.client().endpoint().to_owned()
    }

    /// Looks for the address again that answers first. The phone may be in another network now, or
    /// there may be new addresses. The login stays the same.
    pub async fn reconnect(&self, profile: Profile) -> Result<(), BridgeError> {
        let tunnel = profile.open_tunnel().await?;
        let client = self.client().reconnect(&profile.into(), tunnel).await?;
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = client;
        Ok(())
    }

    pub async fn state(&self) -> Result<ClusterState, BridgeError> {
        Ok(self.client().cluster().await?.into())
    }

    /// Sorted by their numbers.
    pub async fn workloads(&self) -> Result<Vec<WorkloadItem>, BridgeError> {
        let mut workloads = self.client().list_workloads().await?;
        workloads.sort_by_key(|workload| workload.vmid);
        Ok(all(workloads))
    }

    pub async fn details(&self, vmid: u32) -> Result<WorkloadDetails, BridgeError> {
        let workload = self.client().workload(vmid).await?;
        Ok(Details::load(&self.client(), &workload).await.into())
    }

    pub async fn workload_past(&self, vmid: u32, range: PastRange) -> Result<Past, BridgeError> {
        Ok(self
            .client()
            .workload_history(vmid, range.into())
            .await?
            .into())
    }

    /// Of all hosts together. Only administrators may see it.
    pub async fn hosts_past(&self, range: PastRange) -> Result<Past, BridgeError> {
        let client = self.client();
        let nodes = client.cluster().await?.nodes.into_iter();
        let online = nodes.filter(|known| known.online);
        let names: Vec<String> = online.map(|known| known.node.name).collect();
        Ok(client.cluster_history(&names, range.into()).await?.into())
    }

    /// What waits for the answer of a person.
    pub async fn approvals(&self) -> Result<Vec<Approval>, BridgeError> {
        Ok(all(visible(self.open_tickets().await)?))
    }

    pub async fn approve(&self, id: String) -> Result<(), BridgeError> {
        self.answer(&id, "approve").await
    }

    pub async fn deny(&self, id: String) -> Result<(), BridgeError> {
        self.answer(&id, "deny").await
    }

    /// Applications that can be installed.
    pub async fn apps(&self) -> Result<Vec<StoreApp>, BridgeError> {
        let offers: Vec<AppOffer> = self.read(&["apps"]).await?;
        Ok(all(offers))
    }

    pub async fn installed_apps(&self) -> Result<Vec<StoreInstallation>, BridgeError> {
        let installed: Vec<InstalledApp> = self.read(&["apps", "installed"]).await?;
        let endpoint = self.address();
        Ok(installed
            .into_iter()
            .map(|app| StoreInstallation::new(app, &endpoint))
            .collect())
    }

    /// Stacks with newer images, as far as the cluster has asked for them.
    pub async fn app_updates(&self) -> Result<Vec<StoreUpdate>, BridgeError> {
        let known: Vec<AppUpdates> = self.read(&["apps", "updates"]).await?;
        let mut updates: Vec<StoreUpdate> = all(known);
        updates.retain(|update| !update.services.is_empty());
        Ok(updates)
    }

    pub async fn tasks(&self) -> Result<Vec<TaskItem>, BridgeError> {
        let tasks: Vec<ServerTask> = self.read(&["tasks"]).await?;
        Ok(all(tasks))
    }

    /// Without a host, these are about the one that is connected.
    pub async fn pools(&self, host: Option<String>) -> Result<Vec<Pool>, BridgeError> {
        let path = ["storage", "pools"];
        let pools: Vec<StoragePoolStatus> = self.read_on(host.as_deref(), &path).await?;
        Ok(all(pools))
    }

    pub async fn health(&self, host: Option<String>) -> Result<Health, BridgeError> {
        let health: HostHealth = self.read_on(host.as_deref(), &["host", "health"]).await?;
        Ok(health.into())
    }

    pub async fn energy(&self) -> Result<PowerUse, BridgeError> {
        let energy: Energy = self.read(&["cluster", "energy"]).await?;
        Ok(energy.into())
    }

    pub async fn tailnet(&self, host: Option<String>) -> Result<Tailnet, BridgeError> {
        let status: TailnetStatus = self.read_on(host.as_deref(), &["tailscale"]).await?;
        Ok(status.into())
    }

    pub async fn tunnels(&self) -> Result<Vec<TunnelItem>, BridgeError> {
        let tunnels: Vec<TunnelState> = self.read(&["wireguard"]).await?;
        Ok(all(tunnels))
    }

    /// Lets this device into a WireGuard network of the host that is connected, so that the
    /// cluster can be reached from anywhere. `public_address` is where the host can be reached
    /// from outside.
    pub async fn join_tunnel(
        &self,
        tunnel: String,
        device: String,
        public_address: String,
    ) -> Result<TunnelAccess, BridgeError> {
        let client = self.client();
        let access = client
            .add_tunnel_device(&tunnel, &device, &public_address)
            .await?;
        Ok(TunnelAccess {
            address: client.endpoint_at(access.host)?,
            configuration: access.configuration.to_string(),
        })
    }

    pub async fn networks(&self) -> Result<Vec<NetworkItem>, BridgeError> {
        let networks: Vec<NetworkState> = self.read(&["networks"]).await?;
        Ok(all(networks))
    }

    /// Workloads that the proxy makes available to others.
    pub async fn publications(&self) -> Result<Vec<Publication>, BridgeError> {
        let routes: Vec<RouteState> = visible(self.read(&["proxy", "routes"]).await)?;
        Ok(routes.into_iter().filter_map(Publication::of).collect())
    }

    pub async fn tokens(&self) -> Result<Vec<AccessToken>, BridgeError> {
        let tokens: Vec<TokenState> = self.read(&["auth", "tokens"]).await?;
        Ok(all(tokens))
    }

    pub async fn repositories(&self) -> Result<Vec<BackupRepository>, BridgeError> {
        let repositories: Vec<Repository> = self.read(&["backup", "repositories"]).await?;
        Ok(all(repositories))
    }

    pub async fn backups(&self, repository: String) -> Result<Vec<BackupSet>, BridgeError> {
        let stored = self.client().list_backups(&repository).await?.into_iter();
        Ok(stored
            .map(|stored| BackupSet::new(&repository, stored))
            .collect())
    }

    pub async fn recoveries(&self) -> Result<Vec<RecoveryItem>, BridgeError> {
        let recoveries: Vec<Recovery> = self.read(&["backup", "recoveries"]).await?;
        Ok(all(recoveries))
    }

    pub async fn alerts(&self) -> Result<Vec<AlertItem>, BridgeError> {
        let rules: Vec<AlertRule> = self.read(&["alerts"]).await?;
        Ok(all(rules))
    }

    /// Names of the projects someone can put something into.
    pub async fn projects(&self) -> Result<Vec<String>, BridgeError> {
        let quotas = async {
            let quotas: Vec<ProjectQuota> = visible(self.read(&["quotas"]).await)?;
            Ok::<_, BridgeError>(quotas)
        };
        let workloads = async { Ok::<_, BridgeError>(self.client().list_workloads().await?) };
        let (quotas, workloads) = join(quotas, workloads).await;
        let quotas = quotas?.into_iter().map(|quota| quota.project_id);
        let used = workloads?.into_iter().map(|known| known.project_id);
        let names: BTreeSet<String> = quotas.chain(used).filter(|name| name != "*").collect();
        Ok(names.into_iter().collect())
    }

    /// Systems that workloads can be made from or started with.
    pub async fn files(&self, kind: FileKind) -> Result<Vec<SourceFile>, BridgeError> {
        let catalog = async { visible(self.read::<Vec<CatalogItem>>(&["catalog"]).await) };
        let library = async { visible(self.read::<Vec<LibraryItem>>(&["library"]).await) };
        let (catalog, library) = join(catalog, library).await;
        Ok(source_files(kind, &catalog?, &library?))
    }

    /// What the form for new workloads offers.
    pub async fn create_options(&self) -> Result<CreateOptions, BridgeError> {
        let catalog = async { visible(self.read::<Vec<CatalogItem>>(&["catalog"]).await) };
        let library = async { visible(self.read::<Vec<LibraryItem>>(&["library"]).await) };
        let secrets = async { visible(self.read::<Vec<SecretEntry>>(&["vault"]).await) };
        let pools = async { visible(self.pools(None).await) };
        let bridges = async {
            // Older servers do not tell which bridges the host has.
            let of_host = async { self.read::<Vec<String>>(&["host", "bridges"]).await };
            let (of_host, networks) = join(of_host, self.networks()).await;
            let names = visible(networks)?.into_iter().map(|network| network.name);
            Ok::<_, BridgeError>(bridges_to_offer(of_host.unwrap_or_default(), names))
        };
        let client = self.client();
        let first = join4(catalog, library, secrets, pools);
        let second = join4(
            bridges,
            self.projects(),
            self.state(),
            client.list_workloads(),
        );
        let ((catalog, library, secrets, pools), (bridges, projects, state, workloads)) =
            join(first, second).await;
        let (catalog, library, secrets) = (catalog?, library?, secrets?);
        let used: BTreeSet<u32> = workloads?.iter().map(|known| known.vmid).collect();
        let entries = |kind: SecretKind| {
            let secrets = secrets.iter().filter(|secret| secret.kind == kind);
            let entries = secrets.map(|secret| VaultEntry {
                id: secret.id.to_string(),
                name: secret.name.clone(),
                project: secret.project_id.clone(),
            });
            entries.collect::<Vec<_>>()
        };
        Ok(CreateOptions {
            free_vmid: (100..).find(|vmid| !used.contains(vmid)).unwrap_or(100),
            projects: projects?,
            hosts: state?.hosts.into_iter().map(|host| host.name).collect(),
            pools: pools?,
            bridges: bridges?,
            ssh_keys: entries(SecretKind::SshKey),
            passwords: entries(SecretKind::GuestPassword),
            tailscale_keys: entries(SecretKind::TailscaleAuthKey),
            images: source_files(FileKind::Image, &catalog, &library),
            isos: source_files(FileKind::Iso, &catalog, &library),
            templates: source_files(FileKind::ContainerTemplate, &catalog, &library),
        })
    }

    /// For the widget on the home screen.
    pub async fn summary(&self) -> Result<Summary, BridgeError> {
        let client = self.client();
        let approvals = async { visible(self.open_tickets().await) };
        let (cluster, workloads, approvals) =
            join3(client.cluster(), client.list_workloads(), approvals).await;
        Ok(summarize(cluster?, &workloads?, &approvals?))
    }

    /// Every login that exists ends, including this one.
    pub async fn change_password(&self, old: String, new: String) -> Result<(), BridgeError> {
        let (old, new) = (Zeroizing::new(old), Zeroizing::new(new));
        let body = Value::from_iter([
            ("current_password", Value::from(old.as_str())),
            ("new_password", Value::from(new.as_str())),
        ]);
        let request = ApiRequest::new(Method::POST, &["auth", "password"]).body(body);
        self.client().call(&request).await?;
        Ok(())
    }

    /// The configuration of a host, encrypted with the passphrase.
    pub async fn save_host_config(
        &self,
        host: Option<String>,
        passphrase: String,
    ) -> Result<Vec<u8>, BridgeError> {
        let passphrase = Zeroizing::new(passphrase);
        let body = Value::from_iter([("passphrase", Value::from(passphrase.as_str()))]);
        let request = ApiRequest::new(Method::POST, &["host", "config-backup"]).body(body);
        let answer = self.client().download(&request.on(host.as_deref())).await?;
        let content = answer.bytes().await.map_err(ClientError::from)?;
        Ok(content.to_vec())
    }
}

fn source_files(
    kind: FileKind,
    catalog: &[CatalogItem],
    library: &[LibraryItem],
) -> Vec<SourceFile> {
    let offered = catalog.iter().filter(|item| item.kind == kind.name());
    let mut files: Vec<SourceFile> = offered
        .map(|item| SourceFile {
            file: item.file_name.clone(),
            title: item.name.clone(),
            version: Some(item.version.clone()),
            size: item.size_bytes,
            catalog_id: (!item.in_library).then(|| item.id.clone()),
        })
        .collect();
    let own = library.iter().filter(|item| item.kind == kind.name());
    let own = own.filter(|item| catalog.iter().all(|known| known.file_name != item.name));
    files.extend(own.map(|item| SourceFile {
        file: item.name.clone(),
        title: item.name.clone(),
        version: None,
        size: item.size_bytes,
        catalog_id: None,
    }));
    files
}

fn summarize(
    cluster: ClusterOverview,
    workloads: &[Workload],
    approvals: &[JitApproval],
) -> Summary {
    let count = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
    let with = |status| count(workloads.iter().filter(|w| w.status == status).count());
    let online = || cluster.nodes.iter().filter(|known| known.online);
    let hosts = online().count() as f32;
    let cpu: f32 = online().map(|known| known.node.cpu_usage_pct).sum();
    let used: u64 = online().map(|known| known.node.memory_used_mib).sum();
    let total: u64 = online().map(|known| known.node.memory_total_mib).sum();
    Summary {
        running: with(WorkloadStatus::Running),
        total: count(workloads.len()),
        isolated: with(WorkloadStatus::Isolated),
        open_approvals: count(approvals.len()),
        cpu_pct: (hosts > 0.0).then(|| cpu / hosts),
        memory_pct: share(used, total).map(|share| share * 100.0),
        cluster: cluster.name.clone(),
    }
}
