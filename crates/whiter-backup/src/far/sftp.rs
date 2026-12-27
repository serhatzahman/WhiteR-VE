//! Any server that can be reached with SSH.

use std::collections::HashSet;
use std::sync::{Arc, Mutex as SyncMutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt, stream};
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult};
use zeroize::Zeroizing;

use super::place::invalid;
use super::{Far, FarAccess, FarPlace, PARALLEL, Trouble, persist};
use crate::folder::{Found, join};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// For one request, which several others can be waiting in front of.
const REQUEST_TIMEOUT_SECS: u64 = 120;
const KEEPALIVE: Duration = Duration::from_secs(30);
/// Some servers do not allow more files to be open.
const MAX_OPEN: usize = 32;

/// Looks at the key of the server, and remembers which one it was.
struct Guard {
    /// Everything is accepted without one, because nothing is sent then.
    expected: Option<String>,
    seen: Arc<SyncMutex<Option<String>>>,
}

fn fingerprint(key: &PublicKeyOrCertificate) -> String {
    match key {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
        PublicKeyOrCertificate::Certificate(certificate) => {
            certificate.public_key().fingerprint(HashAlg::Sha256)
        }
    }
    .to_string()
}

impl client::Handler for Guard {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = fingerprint(key);
        let is_right = self.expected.as_ref().is_none_or(|known| *known == key);
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(key);
        Ok(is_right)
    }
}

fn unreachable(host: &str, reason: &str) -> CoreError {
    CoreError::Unavailable(format!("the server {host} cannot be reached: {reason}"))
}

async fn connect(
    (host, port): (&str, u16),
    expected: Option<&str>,
) -> Result<(Handle<Guard>, String), Trouble> {
    let mut config = client::Config::default();
    config.keepalive_interval = Some(KEEPALIVE);
    config.nodelay = true;
    let seen = Arc::new(SyncMutex::new(None));
    let guard = Guard {
        expected: expected.map(str::to_owned),
        seen: Arc::clone(&seen),
    };
    let host = host.trim_matches(['[', ']']);
    let connection = client::connect(Arc::new(config), (host, port), guard);
    let result = tokio::time::timeout(CONNECT_TIMEOUT, connection).await;
    let seen = seen.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let (Some(seen), Some(expected)) = (&seen, expected)
        && seen != expected
    {
        return Err(Trouble::Lasting(CoreError::Forbidden(format!(
            "the server {host} has another key than before: {seen}. Either it was set up again, \
             or somebody pretends to be it"
        ))));
    }
    match result {
        Err(_) => Err(Trouble::Passing(unreachable(host, "it does not answer"))),
        Ok(Err(err)) => Err(Trouble::Passing(unreachable(host, &err.to_string()))),
        Ok(Ok(handle)) => Ok((handle, seen.unwrap_or_default())),
    }
}

/// The fingerprint of the key of a server, for a person to compare.
pub async fn host_key_of(host: &str, port: u16) -> CoreResult<String> {
    match connect((host, port), None).await {
        Ok((_, key)) => Ok(key),
        Err(Trouble::Passing(err) | Trouble::Lasting(err)) => Err(err),
    }
}

enum Login {
    Password(Zeroizing<String>),
    Key(Arc<PrivateKey>),
}

struct Connection {
    /// Ends the connection when it is dropped.
    ssh: Handle<Guard>,
    files: SftpSession,
}

pub(super) struct Sftp {
    host: String,
    port: u16,
    user: String,
    root: String,
    host_key: String,
    login: Login,
    address: String,
    connection: Mutex<Option<Arc<Connection>>>,
    /// Folders that exist.
    folders: SyncMutex<HashSet<String>>,
    open: tokio::sync::Semaphore,
}

fn is_missing(err: &SftpError) -> bool {
    matches!(err, SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile)
}

/// Whether the server has understood the request and said no.
fn is_refusal(err: &SftpError) -> bool {
    matches!(
        err,
        SftpError::Status(status)
            if !matches!(status.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost)
    )
}

impl Sftp {
    pub(super) fn new(place: &FarPlace, access: &FarAccess) -> CoreResult<Self> {
        let FarPlace::Sftp {
            host,
            port,
            user,
            directory,
            host_key,
        } = place
        else {
            return Err(invalid("this is not an SSH server"));
        };
        let login = match (&access.private_key, &access.password) {
            (Some(key), _) => {
                let passphrase = access.passphrase.as_ref().map(|text| text.as_str());
                let key = russh::keys::decode_secret_key(key, passphrase)
                    .map_err(|err| invalid(&format!("the private key cannot be used: {err}")))?;
                Login::Key(Arc::new(key))
            }
            (None, Some(password)) => Login::Password(password.clone()),
            (None, None) => return Err(invalid("a password or a private key is needed")),
        };
        Ok(Self {
            host: host.clone(),
            port: *port,
            user: user.clone(),
            root: directory.trim_end_matches('/').to_owned(),
            host_key: host_key.clone(),
            login,
            address: place.address(),
            connection: Mutex::new(None),
            folders: SyncMutex::default(),
            open: tokio::sync::Semaphore::new(MAX_OPEN),
        })
    }

    async fn log_in(&self) -> Result<Connection, Trouble> {
        let address = (self.host.as_str(), self.port);
        let (mut ssh, _) = connect(address, Some(&self.host_key)).await?;
        let failed =
            |err: russh::Error| Trouble::Passing(unreachable(&self.host, &err.to_string()));
        let result = match &self.login {
            Login::Password(password) => ssh
                .authenticate_password(&self.user, password.as_str())
                .await
                .map_err(failed)?,
            Login::Key(key) => {
                let hash = ssh
                    .best_supported_rsa_hash()
                    .await
                    .map_err(failed)?
                    .flatten();
                let key = PrivateKeyWithHashAlg::new(Arc::clone(key), hash);
                ssh.authenticate_publickey(&self.user, key)
                    .await
                    .map_err(failed)?
            }
        };
        if !result.success() {
            return Err(Trouble::Lasting(CoreError::Validation(format!(
                "the server {} does not let '{}' in with this password or key",
                self.host, self.user
            ))));
        }
        let channel = ssh.channel_open_session().await.map_err(failed)?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(failed)?;
        let config = russh_sftp::client::Config {
            request_timeout_secs: REQUEST_TIMEOUT_SECS,
            ..russh_sftp::client::Config::default()
        };
        let files = SftpSession::new_with_config(channel.into_stream(), config)
            .await
            .map_err(|err| {
                let reason = format!("the server {} does not offer SFTP: {err}", self.host);
                Trouble::Passing(CoreError::Unavailable(reason))
            })?;
        Ok(Connection { ssh, files })
    }

    async fn connection(&self) -> Result<Arc<Connection>, Trouble> {
        let mut current = self.connection.lock().await;
        if let Some(connection) = current.as_ref().filter(|known| !known.ssh.is_closed()) {
            return Ok(Arc::clone(connection));
        }
        *current = None;
        let login = tokio::time::timeout(CONNECT_TIMEOUT * 2, self.log_in());
        let connection = login.await.unwrap_or_else(|_| {
            let err = unreachable(&self.host, "the login takes too long");
            Err(Trouble::Passing(err))
        })?;
        let connection = Arc::new(connection);
        *current = Some(Arc::clone(&connection));
        Ok(connection)
    }

    /// Repeats something with a new connection if the old one was interrupted.
    async fn with_files<T, F>(&self, act: impl Fn(Arc<Connection>) -> F) -> CoreResult<T>
    where
        F: Future<Output = Result<T, SftpError>>,
    {
        persist(async || {
            let _permit = self.open.acquire().await;
            let connection = self.connection().await?;
            match act(Arc::clone(&connection)).await {
                Ok(result) => Ok(result),
                Err(err) if is_refusal(&err) => {
                    let reason = format!("the server {} has refused: {err}", self.host);
                    Err(Trouble::Lasting(CoreError::Unavailable(reason)))
                }
                Err(err) => {
                    let mut current = self.connection.lock().await;
                    let is_same = |known: &Arc<Connection>| Arc::ptr_eq(known, &connection);
                    if current.as_ref().is_some_and(is_same) {
                        *current = None;
                    }
                    Err(Trouble::Passing(unreachable(&self.host, &err.to_string())))
                }
            }
        })
        .await
    }

    fn at(&self, path: &str) -> String {
        join(&self.root, path)
    }

    fn known_folders(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.folders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Creates a folder and those above it.
    async fn create_dir(&self, dir: &str) -> CoreResult<()> {
        if self.known_folders().contains(dir) {
            return Ok(());
        }
        let mut path = String::new();
        for part in dir.split('/') {
            let is_first = path.is_empty() && !dir.starts_with('/');
            path = if is_first {
                part.to_owned()
            } else {
                format!("{}/{part}", path.trim_end_matches('/'))
            };
            if part.is_empty() || self.known_folders().contains(&path) {
                continue;
            }
            let folder = &path;
            self.with_files(|known| async move {
                match known.files.create_dir(folder).await {
                    Ok(()) => Ok(()),
                    // Servers do not say whether it exists already. Above the home directory,
                    // looking may not be allowed either.
                    Err(err) if is_refusal(&err) => match known.files.metadata(folder).await {
                        Ok(about) if about.is_dir() => Ok(()),
                        _ => Err(err),
                    },
                    Err(err) => Err(err),
                }
            })
            .await?;
            self.known_folders().insert(path.clone());
        }
        Ok(())
    }

    /// Name, size, time of the last change, and whether it is a folder.
    async fn entries(&self, dir: &str) -> CoreResult<Vec<(Found, bool)>> {
        let path = self.at(dir);
        let path = &path;
        self.with_files(|known| async move {
            let entries = match known.files.read_dir(path.as_str()).await {
                Err(err) if is_missing(&err) => return Ok(Vec::new()),
                entries => entries?,
            };
            let mut found = Vec::new();
            for entry in entries {
                let name = entry.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let about = entry.metadata();
                let file = Found {
                    path: name,
                    bytes: about.len(),
                    modified: about.mtime.map_or(0, |time| i64::from(time) * 1000),
                };
                found.push((file, about.is_dir()));
            }
            Ok(found)
        })
        .await
    }

    /// All files, and all folders with the deepest ones last.
    async fn walk(&self, dir: &str) -> CoreResult<(Vec<Found>, Vec<String>)> {
        let mut files = Vec::new();
        let mut folders = Vec::new();
        let mut level = vec![String::new()];
        while !level.is_empty() {
            let look = |folder: String| async move {
                let entries = self.entries(&join(dir, &folder)).await?;
                Ok::<_, CoreError>((folder, entries))
            };
            let looks = stream::iter(level).map(look).buffer_unordered(PARALLEL);
            let found: Vec<_> = looks.try_collect().await?;
            level = Vec::new();
            for (folder, entries) in found {
                for (mut entry, is_folder) in entries {
                    entry.path = join(&folder, &entry.path);
                    if is_folder {
                        level.push(entry.path);
                    } else {
                        files.push(entry);
                    }
                }
            }
            folders.extend(level.iter().cloned());
        }
        Ok((files, folders))
    }
}

#[async_trait]
impl Far for Sftp {
    fn address(&self) -> String {
        self.address.clone()
    }

    async fn prepare(&self) -> CoreResult<()> {
        self.create_dir(&self.root).await
    }

    async fn names(&self, dir: &str) -> CoreResult<Vec<String>> {
        let entries = self.entries(dir).await?;
        Ok(entries.into_iter().map(|(entry, _)| entry.path).collect())
    }

    async fn tree(&self, dir: &str) -> CoreResult<Vec<Found>> {
        Ok(self.walk(dir).await?.0)
    }

    async fn read(&self, path: &str, first: Option<usize>) -> CoreResult<Option<Vec<u8>>> {
        let path = self.at(path);
        let path = &path;
        self.with_files(|known| async move {
            let mut file = match known.files.open(path.as_str()).await {
                Err(err) if is_missing(&err) => return Ok(None),
                file => file?,
            };
            let mut content = Vec::new();
            match first {
                Some(first) => {
                    let mut start = (&mut file).take(first as u64);
                    start.read_to_end(&mut content).await?;
                }
                None => {
                    file.read_to_end(&mut content).await?;
                }
            }
            file.close().await?;
            Ok(Some(content))
        })
        .await
    }

    async fn write(&self, path: &str, content: Vec<u8>) -> CoreResult<()> {
        let path = self.at(path);
        if let Some((dir, _)) = path.rsplit_once('/') {
            self.create_dir(dir).await?;
        }
        // Several may write the same file.
        let draft = format!("{path}.{}.new", Uuid::new_v4().simple());
        let (path, draft, content) = (&path, &draft, &content);
        self.with_files(|known| async move {
            let files = &known.files;
            files.write(draft.as_str(), content).await?;
            if files.posix_rename(draft.as_str(), path.as_str()).await? {
                return Ok(());
            }
            match files.rename(draft.as_str(), path.as_str()).await {
                // Without the extension, a file is not replaced.
                Err(err) if is_refusal(&err) => {
                    match files.remove_file(path.as_str()).await {
                        Err(old) if !is_missing(&old) => return Err(old),
                        _ => {}
                    }
                    files.rename(draft.as_str(), path.as_str()).await
                }
                result => result,
            }
        })
        .await
    }

    async fn remove(&self, path: &str) -> CoreResult<()> {
        let path = self.at(path);
        let path = &path;
        self.with_files(|known| async move {
            match known.files.remove_file(path.as_str()).await {
                Err(err) if is_missing(&err) => Ok(()),
                result => result,
            }
        })
        .await
    }

    async fn remove_dir(&self, dir: &str) -> CoreResult<()> {
        let (_, folders) = self.walk(dir).await?;
        self.known_folders().clear();
        let folders = folders.iter().rev().map(|folder| join(dir, folder));
        for folder in folders.chain([dir.to_owned()]) {
            let folder = self.at(&folder);
            let folder = &folder;
            self.with_files(|known| async move {
                match known.files.remove_dir(folder.as_str()).await {
                    Err(err) if is_missing(&err) => Ok(()),
                    result => result,
                }
            })
            .await?;
        }
        Ok(())
    }

    async fn space(&self) -> Option<(u64, u64)> {
        let root = &self.root;
        let about = self
            .with_files(|known| async move { known.files.fs_info(root.as_str()).await })
            .await
            .ok()??;
        let bytes = |blocks: u64| blocks.saturating_mul(about.fragment_size);
        // Some servers do not know, and say zero.
        (about.blocks > 0).then(|| (bytes(about.blocks), bytes(about.blocks_avail)))
    }
}
