//! New versions of the server: finds them, tells people about them, and installs them.
//!
//! What a release contains is only used if it carries a signature of the project. The place it
//! comes from does not have to be trusted.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};
use whiter_core::{CoreError, CoreResult, NoticeKind};
use whiter_host::Installation;

use crate::AppState;
use crate::audit::AuditScope;
use crate::auth::AuthContext;
use crate::error::ApiError;
use crate::tasks::Task;

pub const RELEASES: &str = "https://api.github.com/repos/serhatzahman/WhiteR-VE/releases";
/// Belongs to the private key that `scripts/sign-release.sh` uses.
pub const RELEASE_KEY: [u8; 32] = [
    0x4a, 0xb9, 0x11, 0x1a, 0xc1, 0x97, 0xe5, 0x58, 0x92, 0xde, 0x9d, 0x50, 0x1a, 0x20, 0x08, 0xdf,
    0xc4, 0x66, 0xb5, 0xd7, 0xe1, 0xa7, 0xfc, 0xfd, 0xc5, 0x5c, 0x11, 0x15, 0xd7, 0xfe, 0x3b, 0x70,
];
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const INTERVAL: Duration = Duration::from_secs(24 * 3600);
const RETRY: Duration = Duration::from_secs(3600);
const TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3600);
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_PACKAGE_BYTES: u64 = 1024 * 1024 * 1024;

type Version = (u32, u32, u32);

pub(crate) fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.trim_start_matches('v').split('.');
    let mut next = || {
        let part = parts.next()?;
        let is_number = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        part.parse().ok().filter(|_| is_number)
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Listed {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Release {
    version: String,
    page: String,
    package: String,
    checksum: String,
    signature: String,
}

/// The newest release that hosts can install.
fn newest(releases: Vec<Listed>) -> Option<Release> {
    let complete = releases.into_iter().filter(|release| !release.draft);
    let complete = complete.filter_map(|release| {
        let (major, minor, patch) = parse_version(&release.tag_name)?;
        let version = format!("{major}.{minor}.{patch}");
        let package = package_name(&version);
        let find = |name: String| {
            let asset = release.assets.iter().find(|asset| asset.name == name)?;
            Some(asset.browser_download_url.clone())
        };
        let found = Release {
            package: find(package.clone())?,
            checksum: find(format!("{package}.sha256"))?,
            signature: find(format!("{package}.sha256.sig"))?,
            page: release.html_url.clone(),
            version,
        };
        Some(((major, minor, patch), found))
    });
    complete
        .max_by_key(|(version, _)| *version)
        .map(|(_, release)| release)
}

fn package_name(version: &str) -> String {
    format!("whiter-ve_{version}_amd64.deb")
}

fn failed(what: impl std::fmt::Display) -> CoreError {
    CoreError::Unavailable(format!("the update has failed: {what}"))
}

fn without_url(err: reqwest::Error) -> CoreError {
    failed(err.without_url())
}

#[derive(Default)]
struct Found {
    checked: Option<Instant>,
    checked_utc: Option<String>,
    latest: Option<Release>,
    problem: Option<String>,
}

/// Where updates come from.
pub struct Updates {
    http: reqwest::Client,
    source: String,
    key: VerifyingKey,
    /// Keeps the package while it is installed.
    dir: PathBuf,
    found: Mutex<Found>,
}

impl Updates {
    pub fn new(source: &str, key: &[u8; 32], dir: PathBuf) -> CoreResult<Self> {
        let is_local = source.starts_with("http://127.0.0.1:");
        if !source.starts_with("https://") && !is_local {
            return Err(CoreError::Validation(
                "the source of updates has to begin with https://".to_owned(),
            ));
        }
        let http = reqwest::Client::builder()
            .user_agent("whiter-ve")
            .https_only(!is_local)
            .connect_timeout(TIMEOUT)
            .build()
            .map_err(without_url)?;
        Ok(Self {
            http,
            source: source.to_owned(),
            key: VerifyingKey::from_bytes(key)
                .map_err(|_| CoreError::Validation("the key of updates is invalid".to_owned()))?,
            dir,
            found: Mutex::default(),
        })
    }

    /// The newer version that was found when this host last looked.
    pub(crate) fn newer(&self) -> Option<String> {
        let found = self.found();
        found.latest.as_ref().map(|release| release.version.clone())
    }

    fn found(&self) -> MutexGuard<'_, Found> {
        // No critical section leaves the data half-updated, so poisoning carries no meaning.
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn fetch(&self, url: &str, limit: usize) -> CoreResult<Vec<u8>> {
        let answer = self.http.get(url).timeout(TIMEOUT).send().await;
        let mut answer = answer
            .and_then(reqwest::Response::error_for_status)
            .map_err(without_url)?;
        let mut content = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(without_url)? {
            content.extend_from_slice(&chunk);
            if content.len() > limit {
                return Err(failed("an answer is too long"));
            }
        }
        Ok(content)
    }

    /// Asks for the version of the newest release, like [`Self::check`].
    pub(crate) async fn newest_version(&self) -> CoreResult<Option<String>> {
        Ok(self.check().await?.map(|release| release.version))
    }

    /// Asks for the newest release, which is `None` if there is nothing newer than this one.
    async fn check(&self) -> CoreResult<Option<Release>> {
        let url = format!("{}?per_page=20", self.source);
        let result = async {
            let content = self.fetch(&url, MAX_LIST_BYTES).await?;
            let releases: Vec<Listed> = serde_json::from_slice(&content).map_err(failed)?;
            Ok(newest(releases)
                .filter(|release| parse_version(&release.version) > parse_version(CURRENT)))
        };
        let result: CoreResult<Option<Release>> = result.await;
        let mut found = self.found();
        found.checked = Some(Instant::now());
        match &result {
            Ok(latest) => {
                found.checked_utc = Some(chrono::Utc::now().to_rfc3339());
                found.latest.clone_from(latest);
                found.problem = None;
            }
            Err(err) => found.problem = Some(err.to_string()),
        }
        result
    }

    fn is_due(&self) -> bool {
        let found = self.found();
        let pause = if found.problem.is_some() {
            RETRY
        } else {
            INTERVAL
        };
        found
            .checked
            .is_none_or(|checked| checked.elapsed() >= pause)
    }

    /// Checksum of the package, if the project has signed it.
    async fn expected(&self, release: &Release) -> CoreResult<String> {
        let checksum = self.fetch(&release.checksum, 1000).await?;
        let signature = self.fetch(&release.signature, 1000).await?;
        let signature = Signature::from_slice(&signature);
        let is_genuine =
            signature.is_ok_and(|signature| self.key.verify_strict(&checksum, &signature).is_ok());
        if !is_genuine {
            return Err(failed("the release is not signed by the project"));
        }
        let text = String::from_utf8(checksum).map_err(failed)?;
        // The name contains the version, so nobody can offer an old package as a new one.
        match text.split_whitespace().collect::<Vec<_>>()[..] {
            [sum, name] if name == package_name(&release.version) => Ok(sum.to_owned()),
            _ => Err(failed("the checksum belongs to another file")),
        }
    }

    /// Downloads and checks the package of a release.
    async fn download(&self, release: &Release) -> CoreResult<PathBuf> {
        let expected = self.expected(release).await?;
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
        tokio::fs::create_dir_all(&self.dir).await.map_err(failed)?;
        let path = self.dir.join(package_name(&release.version));
        let result = self.save(&release.package, &path).await;
        let result = result.and_then(|sum| {
            if sum == expected {
                Ok(path.clone())
            } else {
                Err(failed("the package has another checksum than announced"))
            }
        });
        if result.is_err() {
            let _ = tokio::fs::remove_file(&path).await;
        }
        result
    }

    async fn save(&self, url: &str, path: &Path) -> CoreResult<String> {
        let answer = self.http.get(url).timeout(DOWNLOAD_TIMEOUT).send().await;
        let mut answer = answer
            .and_then(reqwest::Response::error_for_status)
            .map_err(without_url)?;
        let mut file = tokio::fs::File::create(path).await.map_err(failed)?;
        let mut digest = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = answer.chunk().await.map_err(without_url)? {
            size = size.saturating_add(chunk.len() as u64);
            if size > MAX_PACKAGE_BYTES {
                return Err(failed("the package is too large"));
            }
            digest.update(&chunk);
            file.write_all(&chunk).await.map_err(failed)?;
        }
        file.sync_all().await.map_err(failed)?;
        Ok(digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }
}

impl AppState {
    /// Looks for a new version once a day. Call this regularly.
    pub(crate) async fn look_for_updates(&self) -> CoreResult<()> {
        let Some(updates) = self.updates.as_ref().filter(|updates| updates.is_due()) else {
            return Ok(());
        };
        let Some(release) = updates.check().await? else {
            return Ok(());
        };
        let version = release.version;
        info!(version, "there is a new version");
        let condition = format!("update/{version}");
        self.begin_condition(&condition, "*", &NoticeKind::UpdateAvailable { version })?;
        Ok(())
    }
}

#[derive(Serialize)]
pub(crate) struct UpdateView {
    current: &'static str,
    /// Only if it is newer.
    #[serde(skip_serializing_if = "Option::is_none")]
    latest: Option<String>,
    /// What is new in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checked_utc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
    /// Whether this host can install it by itself.
    can_install: bool,
    installation: Installation,
}

#[derive(Deserialize)]
pub(crate) struct CheckQuery {
    /// Asks now instead of telling what was found last.
    #[serde(default)]
    refresh: bool,
}

pub(crate) async fn get(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<CheckQuery>,
) -> Result<Json<UpdateView>, ApiError> {
    auth.require_admin()?;
    let mut view = UpdateView {
        current: CURRENT,
        latest: None,
        page: None,
        checked_utc: None,
        problem: None,
        can_install: false,
        installation: Installation::Idle,
    };
    if let Some(updates) = &state.updates {
        if query.refresh {
            // What went wrong is part of the answer.
            let _ = updates.check().await;
        }
        let found = updates.found();
        let latest = found.latest.as_ref();
        view.latest = latest.map(|release| release.version.clone());
        view.page = latest.map(|release| release.page.clone());
        view.checked_utc.clone_from(&found.checked_utc);
        view.problem.clone_from(&found.problem);
    }
    if let Some(host) = &state.host {
        view.can_install = state.updates.is_some() && host.is_packaged().await;
        view.installation = host.installation().await?;
    }
    Ok(Json(view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallRequest {
    /// The one people have agreed to.
    version: String,
}

/// Installs a new version. The daemon restarts at the end, while all workloads keep running.
pub(crate) async fn install(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<InstallRequest>,
) -> Result<(StatusCode, Json<Task>), ApiError> {
    const ACTION: &str = "host.update";
    if parse_version(&req.version).is_none() {
        return Err(ApiError::BadRequest("the version is not valid".to_owned()));
    }
    let target = format!("node/{} to {}", state.node, req.version);
    state.audit_denial(&auth, "*", ACTION, &target, auth.require_admin())?;
    let updates = state
        .updates
        .clone()
        .ok_or_else(|| ApiError::Unsupported("this server does not look for updates".to_owned()))?;
    let host = state.require_host()?.clone();
    if !host.is_packaged().await {
        return Err(ApiError::Unsupported(
            "WhiteR VE was not installed as a package here, so it cannot replace itself".to_owned(),
        ));
    }
    if host.installation().await? == Installation::Running {
        return Err(ApiError::Conflict(
            "an update is being installed".to_owned(),
        ));
    }
    let release = updates.check().await?;
    let release = release.filter(|release| release.version == req.version);
    let release = release.ok_or_else(|| {
        ApiError::Conflict(format!("version {} is not the newest one", req.version))
    })?;
    let scope = AuditScope::begin(&state, &auth, "*", ACTION, &target)?;
    Ok(state.runtime.tasks.spawn(scope, |_| async move {
        let package = updates.download(&release).await?;
        warn!(version = release.version, "installing an update");
        host.install_package(&package).await?;
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(tag: &str, draft: bool, names: &[&str]) -> Listed {
        let assets = names.iter().map(|name| Asset {
            name: (*name).to_owned(),
            browser_download_url: format!("https://example.com/{name}"),
        });
        Listed {
            tag_name: tag.to_owned(),
            draft,
            html_url: format!("https://example.com/{tag}"),
            assets: assets.collect(),
        }
    }

    #[test]
    fn only_complete_releases_count() {
        let files = |version: &str| {
            let package = package_name(version);
            [
                package.clone(),
                format!("{package}.sha256"),
                format!("{package}.sha256.sig"),
            ]
        };
        let (old, new, draft) = (files("0.9.0"), files("0.10.1"), files("0.11.0"));
        let all = |files: &[String; 3], tag: &str, draft: bool, count: usize| {
            let names: Vec<&str> = files.iter().take(count).map(String::as_str).collect();
            listed(tag, draft, &names)
        };
        let found = newest(vec![
            all(&old, "v0.9.0", false, 3),
            all(&new, "v0.10.1", false, 3),
            all(&draft, "v0.11.0", true, 3),
            all(&files("0.12.0"), "v0.12.0", false, 2),
            all(&files("1.0.0"), "nightly", false, 3),
        ]);
        assert_eq!(
            found.map(|release| release.version).as_deref(),
            Some("0.10.1")
        );
        assert!(newest(Vec::new()).is_none());
    }

    #[test]
    fn versions_are_numbers() {
        assert_eq!(parse_version("v1.2.10"), Some((1, 2, 10)));
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
        for wrong in ["", "1.2", "1.2.3.4", "1.2.x", "1.2.+3", "1.2.3-rc1"] {
            assert_eq!(parse_version(wrong), None, "{wrong}");
        }
    }
}
