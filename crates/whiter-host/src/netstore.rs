//! Storage of other computers: folders that this host mounts over NFS or SMB, and disks that it
//! reaches over iSCSI.
//!
//! A folder is a mount unit of systemd, so that it comes back after a restart without the daemon.
//! The unit says in a comment what it was made from, and that is all that is kept about it.

// Other systems only check what is asked for and pretend the rest.
#![cfg_attr(not(unix), allow(dead_code))]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult, validate_pool_name};
use zeroize::Zeroizing;

/// Every folder is mounted in a directory of its own below this one.
pub const MOUNT_ROOT: &str = "/mnt/whiter";
const UNIT_PREFIX: &str = "mnt-whiter-";
const UNIT_SUFFIX: &str = ".mount";
const MARK: &str = "# whiter-folder: ";
const MAX_SERVER_CHARS: usize = 253;
const MAX_PATH_CHARS: usize = 255;
const MAX_ACCOUNT_CHARS: usize = 104;
const MAX_PASSWORD_CHARS: usize = 255;
const MAX_TARGET_CHARS: usize = 223;
const ISCSI_PORT: u16 = 3260;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderKind {
    /// Version 4 of NFS.
    Nfs,
    /// A share of Windows, Samba, or a NAS.
    Smb,
}

/// What a folder is made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSource {
    pub name: String,
    pub kind: FolderKind,
    /// Name or address of the other computer.
    pub server: String,
    /// What the server exports, such as `/volume1/disks`, or the name of the share.
    pub path: String,
    /// The account at the server. Only for SMB, and without one the share is opened as a guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// A folder of another computer on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkFolder {
    #[serde(flatten)]
    pub source: FolderSource,
    /// Where it is on this host.
    pub directory: PathBuf,
    /// The server answers and the folder can be used.
    pub connected: bool,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// A disk that a server offers over iSCSI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IscsiTarget {
    /// Its name, such as `iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c`.
    pub target: String,
    /// Address and port of the server.
    pub portal: String,
}

/// A target that this host is logged in to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IscsiSession {
    #[serde(flatten)]
    pub target: IscsiTarget,
    /// The disks it has brought, by their paths. They are among the spare disks of the host
    /// until something uses them.
    pub disks: Vec<String>,
}

/// What this host has to do with iSCSI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Iscsi {
    /// The name this host gives to servers, which may have to allow it.
    pub initiator: String,
    pub sessions: Vec<IscsiSession>,
}

fn invalid(what: &str) -> CoreError {
    CoreError::Validation(what.to_owned())
}

/// A name or an address, without a port.
fn validate_server(server: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':');
    let bare = server
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(server);
    if bare.is_empty()
        || server.len() > MAX_SERVER_CHARS
        || bare.starts_with('-')
        || !bare.bytes().all(is_plain)
    {
        return Err(invalid(
            "the server has to be a name or an address, such as nas.lan or 192.168.1.20",
        ));
    }
    Ok(())
}

/// What goes into a unit and from there to `mount` as one argument. `%` and `\` mean something
/// to systemd there.
fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-' | ' ' | '$' | '+' | '@')
}

fn validate_path(kind: FolderKind, path: &str) -> CoreResult<()> {
    let is_clean = !path.is_empty()
        && path.len() <= MAX_PATH_CHARS
        && path.chars().all(is_path_char)
        && path.trim() == path
        && !path.split('/').any(|part| part == ".." || part == ".");
    let fits = match kind {
        FolderKind::Nfs => path.starts_with('/'),
        // A share and folders in it.
        FolderKind::Smb => !path.starts_with('/') && !path.ends_with('/') && !path.contains("//"),
    };
    if !is_clean || !fits {
        return Err(invalid(match kind {
            FolderKind::Nfs => {
                "the export has to be a path of the server, such as /volume1/disks, made of \
                 letters, digits, spaces, and / _ . - $ + @"
            }
            FolderKind::Smb => {
                "the share has to be its name, such as disks or media/films, made of letters, \
                 digits, spaces, and / _ . - $ + @"
            }
        }));
    }
    Ok(())
}

/// `name`, `DOMAIN\name` or `name@domain`.
fn validate_account(account: &str) -> CoreResult<()> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-@\\ ".contains(c);
    if account.is_empty()
        || account.len() > MAX_ACCOUNT_CHARS
        || account.trim() != account
        || !account.chars().all(is_plain)
        || account.matches('\\').count() > 1
    {
        return Err(invalid(
            "the account has to be a name, DOMAIN\\name, or name@domain",
        ));
    }
    Ok(())
}

/// A password is one line of a file that only root reads.
fn validate_password(password: &str) -> CoreResult<()> {
    if password.is_empty()
        || password.len() > MAX_PASSWORD_CHARS
        || password.chars().any(char::is_control)
    {
        return Err(invalid(
            "the password has to be 1 to 255 characters on one line",
        ));
    }
    Ok(())
}

impl FolderSource {
    pub fn validate(&self) -> CoreResult<()> {
        validate_pool_name(&self.name)
            .map_err(|_| invalid("the name has to be 1 to 16 lowercase letters, digits, or '-'"))?;
        validate_server(&self.server)?;
        validate_path(self.kind, &self.path)?;
        match (&self.username, self.kind) {
            (Some(_), FolderKind::Nfs) => Err(invalid(
                "NFS has no accounts: the server decides by the address of this host",
            )),
            (Some(account), FolderKind::Smb) => validate_account(account),
            (None, _) => Ok(()),
        }
    }

    /// Where the folder is on this host.
    pub fn directory(&self) -> PathBuf {
        // Written out, so that it reads the same on a system that joins paths another way.
        PathBuf::from(format!("{MOUNT_ROOT}/{}", self.name))
    }

    /// The file with the account, which only root reads.
    fn secret_file(&self, secrets: &Path) -> PathBuf {
        PathBuf::from(format!("{}/{}.account", secrets.display(), self.name))
    }

    /// What `mount` gets as the thing to mount.
    fn what(&self) -> String {
        match self.kind {
            FolderKind::Nfs => format!("{}:{}", self.server, self.path),
            FolderKind::Smb => format!("//{}/{}", self.server, self.path),
        }
    }

    fn file_system(&self) -> &'static str {
        match self.kind {
            FolderKind::Nfs => "nfs4",
            FolderKind::Smb => "cifs",
        }
    }

    /// Disks of guests are in it, so a server that is away makes programs wait instead of
    /// giving them errors that they would write into the disks.
    fn options(&self, secrets: &Path) -> String {
        match (self.kind, &self.username) {
            (FolderKind::Nfs, _) => "_netdev,hard,noatime".to_owned(),
            (FolderKind::Smb, Some(_)) => format!(
                "_netdev,hard,credentials={},uid=0,gid=0,file_mode=0600,dir_mode=0700",
                self.secret_file(secrets).display()
            ),
            (FolderKind::Smb, None) => {
                "_netdev,hard,guest,uid=0,gid=0,file_mode=0600,dir_mode=0700".to_owned()
            }
        }
    }

    /// The name of the unit, which systemd derives from the directory: `-` stands for `/` there,
    /// so a `-` of the name is written as its code.
    fn unit_name(&self) -> String {
        let escaped = self.name.replace('-', "\\x2d");
        format!("{UNIT_PREFIX}{escaped}{UNIT_SUFFIX}")
    }

    /// The unit that mounts the folder. `whiterd` is started after it was tried, so that its
    /// pools are there.
    fn unit(&self, secrets: &Path) -> CoreResult<String> {
        let source = serde_json::to_string(self)
            .map_err(|err| CoreError::Storage(format!("failed to describe the folder: {err}")))?;
        Ok(format!(
            "{MARK}{source}\n\
             [Unit]\n\
             Description=Folder {name} of {server} for WhiteR VE\n\
             Wants=network-online.target\n\
             After=network-online.target\n\
             Before=whiterd.service\n\
             \n\
             [Mount]\n\
             What={what}\n\
             Where={directory}\n\
             Type={file_system}\n\
             Options={options}\n\
             TimeoutSec=45\n\
             \n\
             [Install]\n\
             WantedBy=multi-user.target\n",
            name = self.name,
            server = self.server,
            what = self.what(),
            directory = self.directory().display(),
            file_system = self.file_system(),
            options = self.options(secrets),
        ))
    }

    /// Reads back what a unit was made from. `None` for a unit of somebody else.
    fn of_unit(unit: &str) -> Option<Self> {
        let source = unit.lines().next()?.strip_prefix(MARK)?;
        let source: Self = serde_json::from_str(source).ok()?;
        source.validate().ok()?;
        Some(source)
    }
}

/// The folder that a path of this host is in, if it is in one.
pub fn folder_of(path: &Path) -> Option<String> {
    let inside = path.strip_prefix(MOUNT_ROOT).ok()?;
    let name = inside.components().next()?.as_os_str().to_str()?;
    validate_pool_name(name).ok()?;
    Some(name.to_owned())
}

/// `address`, `address:port`, or `[address]:port`.
pub fn validate_portal(portal: &str) -> CoreResult<()> {
    let (server, port) = match portal.rsplit_once(':') {
        Some((server, port)) if !port.contains(']') && !server.contains(':') => {
            (server, Some(port))
        }
        Some((server, port)) if server.ends_with(']') => (server, Some(port)),
        _ => (portal, None),
    };
    validate_server(server)?;
    if port.is_some_and(|port| !port.parse::<u16>().is_ok_and(|port| port > 0)) {
        return Err(invalid("the port of the server has to be a number"));
    }
    Ok(())
}

/// A portal with its port, the way `iscsiadm` names it in what it prints: `192.168.1.20:3260`.
/// Sessions and disks are found by this name.
pub fn portal_with_port(portal: &str) -> String {
    let has_port = portal.rsplit_once(':').is_some_and(|(server, port)| {
        !port.contains(']') && (server.ends_with(']') || !server.contains(':'))
    });
    if has_port {
        portal.to_owned()
    } else if portal.contains(':') && !portal.starts_with('[') {
        format!("[{portal}]:{ISCSI_PORT}")
    } else {
        format!("{portal}:{ISCSI_PORT}")
    }
}

/// Names of targets go to `iscsiadm` as arguments.
pub fn validate_target(target: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_');
    let is_known = ["iqn.", "eui.", "naa."]
        .iter()
        .any(|prefix| target.starts_with(prefix));
    if !is_known || target.len() > MAX_TARGET_CHARS || !target.bytes().all(is_plain) {
        return Err(invalid(
            "the target has to be a name such as iqn.2004-04.com.example:disks",
        ));
    }
    Ok(())
}

/// The account that a server asks of this host (CHAP).
pub fn validate_chap(username: &str, password: &str) -> CoreResult<()> {
    let is_plain = |c: char| c.is_ascii_graphic();
    if username.is_empty() || username.len() > MAX_ACCOUNT_CHARS || !username.chars().all(is_plain)
    {
        return Err(invalid(
            "the account has to be made of letters, digits, and signs without spaces",
        ));
    }
    if !(12..=MAX_PASSWORD_CHARS).contains(&password.len()) || !password.chars().all(is_plain) {
        return Err(invalid(
            "the password has to be at least 12 letters, digits, and signs without spaces",
        ));
    }
    Ok(())
}

/// The targets in what `iscsiadm -m discovery` prints: `192.168.1.20:3260,1 iqn.2004…` per line.
fn discovered(printed: &str) -> Vec<IscsiTarget> {
    let mut targets: Vec<IscsiTarget> = Vec::new();
    for line in printed.lines() {
        let mut words = line.split_whitespace();
        let (Some(portal), Some(target)) = (words.next(), words.next()) else {
            continue;
        };
        // The number after the comma is the group of the portal, which nobody types.
        let portal = portal.split(',').next().unwrap_or(portal);
        let is_valid = validate_portal(portal).is_ok() && validate_target(target).is_ok();
        let target = IscsiTarget {
            target: target.to_owned(),
            portal: portal.to_owned(),
        };
        if is_valid && !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// The sessions in what `iscsiadm -m session` prints: `tcp: [1] 192.168.1.20:3260,1 iqn.2004…
/// (non-flash)` per line.
fn sessions(printed: &str) -> Vec<IscsiTarget> {
    let lines = printed.lines().filter_map(|line| {
        let (_, rest) = line.split_once("] ")?;
        Some(rest)
    });
    discovered(&lines.collect::<Vec<_>>().join("\n"))
}

/// The disks of a session among the names in `/dev/disk/by-path`, which look like
/// `ip-192.168.1.20:3260-iscsi-iqn.2004…-lun-0`.
fn disks_of(names: &[String], session: &IscsiTarget) -> Vec<String> {
    let prefix = format!("ip-{}-iscsi-{}-lun-", session.portal, session.target);
    let mut disks: Vec<String> = names
        .iter()
        .filter(|name| {
            let lun = name.strip_prefix(&prefix);
            lun.is_some_and(|lun| !lun.is_empty() && lun.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|name| format!("/dev/disk/by-path/{name}"))
        .collect();
    disks.sort();
    disks
}

/// The name of this host in `/etc/iscsi/initiatorname.iscsi`.
fn initiator_in(file: &str) -> String {
    let mut names = file
        .lines()
        .filter_map(|line| line.trim().strip_prefix("InitiatorName="));
    names.next_back().unwrap_or_default().trim().to_owned()
}

/// Whether something is mounted at `directory`, by what `/proc/self/mountinfo` says.
fn is_mounted_in(mounts: &str, directory: &Path) -> bool {
    let directory = directory.to_string_lossy();
    mounts
        .lines()
        .any(|line| line.split(' ').nth(4) == Some(directory.as_ref()))
}

/// A new folder with the password of its account.
pub struct NewFolder {
    pub source: FolderSource,
    pub password: Option<Zeroizing<String>>,
}

impl NewFolder {
    pub fn validate(&self) -> CoreResult<()> {
        self.source.validate()?;
        match (&self.source.username, &self.password) {
            (Some(_), Some(password)) => validate_password(password),
            (Some(_), None) => Err(invalid("the account needs its password")),
            (None, Some(_)) => Err(invalid("a password belongs to an account")),
            (None, None) => Ok(()),
        }
    }
}

#[cfg(unix)]
pub(crate) mod system {
    //! What changes the host.

    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::process::Command;
    use whiter_core::{CoreError, CoreResult};

    use super::{
        FolderKind, FolderSource, Iscsi, IscsiSession, IscsiTarget, MOUNT_ROOT, NetworkFolder,
        NewFolder, UNIT_PREFIX, UNIT_SUFFIX, discovered, disks_of, folder_of, initiator_in,
        is_mounted_in, sessions, validate_chap, validate_portal, validate_target,
    };
    use crate::command::{output, run};

    const QUICK: Duration = Duration::from_secs(20);
    /// A server that does not answer is given up on after this.
    const MOUNTING: Duration = Duration::from_secs(60);
    /// How long a server may take to say that it is there, and then how large a folder is.
    const ANSWERING: Duration = Duration::from_secs(3);
    const UNITS: &str = "/etc/systemd/system";
    const SECRETS: &str = "/etc/whiter/mounts";
    const INITIATOR: &str = "/etc/iscsi/initiatorname.iscsi";
    const DISK_NAMES: &str = "/dev/disk/by-path";
    const MOUNTS: &str = "/proc/self/mountinfo";

    fn failed(what: &str, path: &Path) -> impl Fn(std::io::Error) -> CoreError {
        let what = format!("failed to {what} {}", path.display());
        move |err| CoreError::Storage(format!("{what}: {err}"))
    }

    fn is_mounted(directory: &Path) -> bool {
        std::fs::read_to_string(MOUNTS).is_ok_and(|mounts| is_mounted_in(&mounts, directory))
    }

    /// Whether the server of a folder takes connections now.
    async fn answers(source: &FolderSource) -> bool {
        let port = match source.kind {
            FolderKind::Nfs => 2049,
            FolderKind::Smb => 445,
        };
        let server = source.server.trim_start_matches('[').trim_end_matches(']');
        let connecting = tokio::net::TcpStream::connect((server, port));
        matches!(tokio::time::timeout(ANSWERING, connecting).await, Ok(Ok(_)))
    }

    /// The whole size and the free part of a folder, when the server tells them in time.
    async fn space_of(directory: PathBuf) -> Option<(u64, u64)> {
        let asked = tokio::task::spawn_blocking(move || rustix::fs::statvfs(&directory).ok());
        let space = tokio::time::timeout(ANSWERING, asked).await.ok()?.ok()??;
        let bytes = |blocks: u64| blocks.saturating_mul(space.f_frsize);
        Some((bytes(space.f_blocks), bytes(space.f_bavail)))
    }

    async fn describe(source: FolderSource) -> NetworkFolder {
        let directory = source.directory();
        // The size of a mounted folder whose server is away is waited for during minutes, so
        // the server is asked first whether it is there.
        let space = if is_mounted(&directory) && answers(&source).await {
            space_of(directory.clone()).await
        } else {
            None
        };
        let (total_bytes, free_bytes) = space.unwrap_or_default();
        NetworkFolder {
            source,
            directory,
            connected: space.is_some(),
            total_bytes,
            free_bytes,
        }
    }

    fn known() -> CoreResult<Vec<FolderSource>> {
        let units = match std::fs::read_dir(UNITS) {
            Ok(units) => units,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(failed("read", Path::new(UNITS))(err)),
        };
        let mut folders = Vec::new();
        for unit in units.filter_map(Result::ok) {
            let name = unit.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(UNIT_PREFIX) || !name.ends_with(UNIT_SUFFIX) {
                continue;
            }
            let text = std::fs::read_to_string(unit.path()).unwrap_or_default();
            // The name of the file decides what systemd mounts, so it has to fit.
            let source = FolderSource::of_unit(&text).filter(|one| one.unit_name() == name);
            folders.extend(source);
        }
        folders.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(folders)
    }

    pub(crate) async fn folders() -> CoreResult<Vec<NetworkFolder>> {
        let failed = |err| CoreError::Storage(format!("blocking task failed: {err}"));
        let known = tokio::task::spawn_blocking(known).await.map_err(failed)??;
        // Every server is asked at the same time, so that one that is away does not hold up
        // the others.
        let asked: Vec<_> = known
            .into_iter()
            .map(|source| tokio::spawn(describe(source)))
            .collect();
        let mut folders = Vec::with_capacity(asked.len());
        for one in asked {
            folders.push(one.await.map_err(failed)?);
        }
        Ok(folders)
    }

    fn write_secret(folder: &NewFolder) -> CoreResult<()> {
        use std::io::Write;
        let (Some(account), Some(password)) = (&folder.source.username, &folder.password) else {
            return Ok(());
        };
        let secrets = Path::new(SECRETS);
        std::fs::create_dir_all(secrets).map_err(failed("create", secrets))?;
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(secrets, private).map_err(failed("protect", secrets))?;
        let file = folder.source.secret_file(secrets);
        let describe = failed("write", &file);
        // `mount.cifs` takes the domain from a line of its own.
        let (domain, name) = match account.split_once('\\') {
            Some((domain, name)) => (Some(domain), name),
            None => (None, account.as_str()),
        };
        let mut text = zeroize::Zeroizing::new(format!("username={name}\n"));
        text.push_str(&format!("password={}\n", password.as_str()));
        if let Some(domain) = domain {
            text.push_str(&format!("domain={domain}\n"));
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        let mut opened = options.open(&file).map_err(&describe)?;
        opened.write_all(text.as_bytes()).map_err(&describe)?;
        opened.sync_all().map_err(&describe)
    }

    fn remove_files(source: &FolderSource) {
        let files = [
            Path::new(UNITS).join(source.unit_name()),
            source.secret_file(Path::new(SECRETS)),
        ];
        for file in files {
            match std::fs::remove_file(&file) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!(file = %file.display(), error = %err, "a file of a folder is left");
                }
                _ => {}
            }
        }
        // Only goes if nothing is in it, which is so unless something is mounted there.
        let _ = std::fs::remove_dir(source.directory());
    }

    /// Mounts once by hand, because `mount` says what is wrong and systemd only that it failed.
    async fn try_out(source: &FolderSource) -> CoreResult<()> {
        let directory = source.directory();
        let options = source.options(Path::new(SECRETS));
        // Without `_netdev`, which is for the order at the start, and with an end if the server
        // is silent.
        let options = options.replacen("_netdev,hard", "soft", 1);
        let what = source.what();
        let mut mount = Command::new("mount");
        mount.args(["-t", source.file_system(), "-o", &options, "--"]);
        mount.arg(&what).arg(&directory);
        let tried = output(&mut mount, MOUNTING).await?;
        if !tried.succeeded {
            let reason = tried.stderr.trim();
            let hint = match source.kind {
                FolderKind::Nfs => {
                    "Check the address and the export, and that the server lets this host in"
                }
                FolderKind::Smb => "Check the address, the share, the account, and its password",
            };
            return Err(CoreError::Unavailable(format!(
                "{what} could not be mounted: {reason}. {hint}"
            )));
        }
        let mut umount = Command::new("umount");
        umount.arg("--").arg(&directory);
        let left = output(&mut umount, QUICK).await?;
        if !left.succeeded {
            return Err(CoreError::Unavailable(format!(
                "{what} was mounted for a trial and does not go away: {}",
                left.stderr.trim()
            )));
        }
        Ok(())
    }

    pub(crate) async fn add(folder: NewFolder) -> CoreResult<NetworkFolder> {
        folder.validate()?;
        let source = folder.source.clone();
        if known()?.iter().any(|known| known.name == source.name) {
            return Err(CoreError::Conflict(format!(
                "there is a folder called '{}' already",
                source.name
            )));
        }
        let directory = source.directory();
        if is_mounted(&directory) {
            return Err(CoreError::Conflict(format!(
                "something is mounted at {} already",
                directory.display()
            )));
        }
        std::fs::create_dir_all(&directory).map_err(failed("create", &directory))?;
        let made = async {
            write_secret(&folder)?;
            try_out(&source).await?;
            let unit = Path::new(UNITS).join(source.unit_name());
            let text = source.unit(Path::new(SECRETS))?;
            std::fs::write(&unit, text).map_err(failed("write", &unit))?;
            run("systemctl", &["daemon-reload"], QUICK).await?;
            let name = source.unit_name();
            run("systemctl", &["enable", "--now", "--", &name], MOUNTING).await?;
            Ok::<(), CoreError>(())
        };
        if let Err(err) = made.await {
            remove_files(&source);
            let _ = run("systemctl", &["daemon-reload"], QUICK).await;
            return Err(err);
        }
        Ok(describe(source).await)
    }

    pub(crate) async fn remove(name: &str) -> CoreResult<()> {
        let source = known()?.into_iter().find(|known| known.name == name);
        let source = source
            .ok_or_else(|| CoreError::NotFound(format!("there is no folder called '{name}'")))?;
        let unit = source.unit_name();
        let mut stop = Command::new("systemctl");
        stop.args(["disable", "--now", "--", &unit]);
        let stopped = output(&mut stop, MOUNTING).await?;
        if is_mounted(&source.directory()) {
            return Err(CoreError::Conflict(format!(
                "the folder is in use and cannot be taken away: {}",
                stopped.stderr.trim()
            )));
        }
        remove_files(&source);
        run("systemctl", &["daemon-reload"], QUICK)
            .await
            .map(|_| ())
    }

    /// Makes sure that the folder a path is in is there, and says why not if it is not. Without
    /// this, a pool in a folder whose server was away at the start would write into the empty
    /// directory below it.
    pub async fn connect_folder_of(path: &Path) -> CoreResult<()> {
        let Some(name) = folder_of(path) else {
            return Ok(());
        };
        let directory = Path::new(MOUNT_ROOT).join(&name);
        if is_mounted(&directory) {
            return Ok(());
        }
        let source = known()?.into_iter().find(|known| known.name == name);
        let Some(source) = source else {
            return Err(CoreError::Unavailable(format!(
                "the folder '{name}' of another computer is not set up on this host any more"
            )));
        };
        let unit = source.unit_name();
        let mut start = Command::new("systemctl");
        start.args(["start", "--", &unit]);
        let started = output(&mut start, MOUNTING).await;
        if is_mounted(&directory) {
            return Ok(());
        }
        let reason = match started {
            Ok(started) => started.stderr.trim().to_owned(),
            Err(err) => err.to_string(),
        };
        Err(CoreError::Unavailable(format!(
            "the folder '{name}' of {} cannot be reached: {reason}",
            source.server
        )))
    }

    fn disk_names() -> Vec<String> {
        let names = std::fs::read_dir(DISK_NAMES).into_iter().flatten();
        names
            .filter_map(|name| name.ok()?.file_name().into_string().ok())
            .collect()
    }

    /// What a program said about a failure, every line once.
    fn said(stderr: &str) -> String {
        let mut lines: Vec<&str> = Vec::new();
        for line in stderr.lines().map(str::trim) {
            if !line.is_empty() && !lines.contains(&line) {
                lines.push(line);
            }
        }
        lines.join("; ")
    }

    async fn logged_in() -> CoreResult<Vec<IscsiTarget>> {
        let mut command = Command::new("iscsiadm");
        command.args(["-m", "session"]);
        let listed = output(&mut command, QUICK).await?;
        // Without sessions it fails and says so.
        Ok(sessions(&listed.stdout))
    }

    pub(crate) async fn iscsi() -> CoreResult<Iscsi> {
        let names = disk_names();
        let sessions = logged_in().await?.into_iter().map(|target| IscsiSession {
            disks: disks_of(&names, &target),
            target,
        });
        Ok(Iscsi {
            initiator: initiator_in(&std::fs::read_to_string(INITIATOR).unwrap_or_default()),
            sessions: sessions.collect(),
        })
    }

    pub(crate) async fn discover(portal: &str) -> CoreResult<Vec<IscsiTarget>> {
        validate_portal(portal)?;
        // Without `-o new` the targets that are known already would lose their settings, the
        // account among them, and would not come back after a restart.
        let mut command = Command::new("iscsiadm");
        command.args([
            "-m",
            "discovery",
            "-t",
            "sendtargets",
            "-o",
            "new",
            "-p",
            portal,
        ]);
        let asked = output(&mut command, MOUNTING).await?;
        if !asked.succeeded {
            return Err(CoreError::Unavailable(format!(
                "{portal} does not offer disks over iSCSI to this host: {}",
                said(&asked.stderr)
            )));
        }
        Ok(discovered(&asked.stdout))
    }

    async fn set(target: &IscsiTarget, name: &str, value: &str) -> CoreResult<()> {
        let args = [
            "-m",
            "node",
            "-T",
            &target.target,
            "-p",
            &target.portal,
            "-o",
            "update",
            "-n",
            name,
            "-v",
            value,
        ];
        run("iscsiadm", &args, QUICK).await.map(|_| ())
    }

    /// Logs in to a target, now and after every restart. Its disks appear among the spare disks
    /// of the host.
    pub(crate) async fn log_in(
        target: &IscsiTarget,
        account: Option<(&str, &str)>,
    ) -> CoreResult<IscsiSession> {
        validate_portal(&target.portal)?;
        validate_target(&target.target)?;
        if let Some((username, password)) = account {
            validate_chap(username, password)?;
        }
        if logged_in().await?.contains(target) {
            return Err(CoreError::Conflict(
                "this host is logged in to that target already".to_owned(),
            ));
        }
        // Only what was found at the server can be logged in to.
        let offered = discover(&target.portal).await?;
        if !offered.iter().any(|one| one.target == target.target) {
            return Err(CoreError::NotFound(format!(
                "{} does not offer the target {}",
                target.portal, target.target
            )));
        }
        match account {
            // The host has no accounts for people, so nobody can read the arguments of root.
            Some((username, password)) => {
                set(target, "node.session.auth.authmethod", "CHAP").await?;
                set(target, "node.session.auth.username", username).await?;
                set(target, "node.session.auth.password", password).await?;
            }
            None => set(target, "node.session.auth.authmethod", "None").await?,
        }
        set(target, "node.startup", "automatic").await?;
        let args = [
            "-m",
            "node",
            "-T",
            &target.target,
            "-p",
            &target.portal,
            "--login",
        ];
        let mut login = Command::new("iscsiadm");
        let tried = output(login.args(args), MOUNTING).await?;
        if !tried.succeeded {
            forget(target).await;
            return Err(CoreError::Unavailable(format!(
                "the server did not let this host in: {}. It may have to allow the name of \
                 this host, or it asks for an account",
                said(&tried.stderr)
            )));
        }
        // The disks come a moment after the login.
        let _ = run("udevadm", &["settle", "--timeout=10"], QUICK).await;
        Ok(IscsiSession {
            disks: disks_of(&disk_names(), target),
            target: target.clone(),
        })
    }

    async fn forget(target: &IscsiTarget) {
        let args = [
            "-m",
            "node",
            "-T",
            &target.target,
            "-p",
            &target.portal,
            "-o",
            "delete",
        ];
        if let Err(err) = run("iscsiadm", &args, QUICK).await {
            tracing::warn!(iqn = %target.target, error = %err, "a target is still remembered");
        }
    }

    /// The disks behind the names in `/dev/disk/by-path`.
    fn real_paths(disks: &[String]) -> Vec<PathBuf> {
        let paths = disks
            .iter()
            .filter_map(|disk| std::fs::canonicalize(disk).ok());
        paths.collect()
    }

    /// Logs out of a target and forgets it. Refuses while a pool of the host is on its disks,
    /// because that pool would stop answering.
    pub(crate) async fn log_out(target: &IscsiTarget) -> CoreResult<()> {
        validate_portal(&target.portal)?;
        validate_target(&target.target)?;
        if !logged_in().await?.contains(target) {
            return Err(CoreError::NotFound(
                "this host is not logged in to that target".to_owned(),
            ));
        }
        let disks = real_paths(&disks_of(&disk_names(), target));
        let pooled = crate::pools::devices_in_use().await;
        let used = disks.iter().find(|disk| {
            let disk = disk.to_string_lossy();
            // Pools name the partitions of a disk.
            pooled
                .iter()
                .any(|device| device.starts_with(disk.as_ref()))
        });
        if let Some(used) = used {
            return Err(CoreError::Conflict(format!(
                "a storage pool of this host is on the disk {} of that target",
                used.display()
            )));
        }
        let args = [
            "-m",
            "node",
            "-T",
            &target.target,
            "-p",
            &target.portal,
            "--logout",
        ];
        run("iscsiadm", &args, MOUNTING).await?;
        forget(target).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nfs() -> FolderSource {
        FolderSource {
            name: "nas-1".to_owned(),
            kind: FolderKind::Nfs,
            server: "192.168.1.20".to_owned(),
            path: "/volume1/disks".to_owned(),
            username: None,
        }
    }

    fn smb() -> FolderSource {
        FolderSource {
            name: "films".to_owned(),
            kind: FolderKind::Smb,
            server: "nas.lan".to_owned(),
            path: "media/My Films".to_owned(),
            username: Some("HOME\\serhat".to_owned()),
        }
    }

    #[test]
    fn units_say_what_to_mount_and_are_read_back() -> CoreResult<()> {
        let secrets = Path::new("/etc/whiter/mounts");
        let unit = nfs().unit(secrets)?;
        assert_eq!(nfs().unit_name(), "mnt-whiter-nas\\x2d1.mount");
        assert!(
            unit.contains("\nWhat=192.168.1.20:/volume1/disks\n"),
            "{unit}"
        );
        assert!(unit.contains("\nWhere=/mnt/whiter/nas-1\n"));
        assert!(unit.contains("\nType=nfs4\n"));
        assert!(unit.contains("\nOptions=_netdev,hard,noatime\n"));
        assert!(unit.contains("\nBefore=whiterd.service\n"));
        assert_eq!(FolderSource::of_unit(&unit), Some(nfs()));

        let unit = smb().unit(secrets)?;
        assert!(unit.contains("\nWhat=//nas.lan/media/My Films\n"), "{unit}");
        assert!(unit.contains("\nType=cifs\n"));
        assert!(unit.contains("credentials=/etc/whiter/mounts/films.account,"));
        // The account is named, its password is not.
        assert_eq!(FolderSource::of_unit(&unit), Some(smb()));
        let guest = FolderSource {
            username: None,
            ..smb()
        };
        assert!(guest.unit(secrets)?.contains(",guest,"));

        // Units of others and units that somebody has changed are not ours.
        assert_eq!(FolderSource::of_unit("[Unit]\nDescription=x\n"), None);
        let changed = unit.replace("nas.lan\"", "nas.lan;rm -rf\"");
        assert_eq!(FolderSource::of_unit(&changed), None);
        Ok(())
    }

    #[test]
    fn sources_are_checked() {
        assert!(nfs().validate().is_ok());
        assert!(smb().validate().is_ok());
        let with = |change: fn(&mut FolderSource)| {
            let mut source = nfs();
            change(&mut source);
            source.validate()
        };
        assert!(with(|one| one.name = "Nas".to_owned()).is_err());
        assert!(with(|one| one.name = "a-very-long-name-17".to_owned()).is_err());
        assert!(with(|one| one.server = "nas lan".to_owned()).is_err());
        assert!(with(|one| one.server = "-o".to_owned()).is_err());
        assert!(with(|one| one.server = "[fd00::20]".to_owned()).is_ok());
        assert!(with(|one| one.path = "volume1".to_owned()).is_err());
        assert!(with(|one| one.path = "/volume1/../etc".to_owned()).is_err());
        assert!(with(|one| one.path = "/volume1/%n".to_owned()).is_err());
        assert!(with(|one| one.path = "/volume1/a\\b".to_owned()).is_err());
        assert!(with(|one| one.path = "/volume1/a\nb".to_owned()).is_err());
        assert!(with(|one| one.username = Some("serhat".to_owned())).is_err());
        let share = |path: &str| FolderSource {
            path: path.to_owned(),
            ..smb()
        };
        assert!(share("/media").validate().is_err());
        assert!(share("media/").validate().is_err());
        assert!(share("C$").validate().is_ok());

        let new = |password: Option<&str>| NewFolder {
            source: smb(),
            password: password.map(|password| Zeroizing::new(password.to_owned())),
        };
        assert!(new(Some("a secret")).validate().is_ok());
        assert!(new(None).validate().is_err());
        assert!(new(Some("two\nlines")).validate().is_err());
        let nobody = NewFolder {
            source: nfs(),
            password: Some(Zeroizing::new("x".to_owned())),
        };
        assert!(nobody.validate().is_err());
    }

    #[test]
    fn paths_know_their_folder() {
        assert_eq!(
            folder_of(Path::new("/mnt/whiter/nas-1/disks")),
            Some("nas-1".to_owned())
        );
        assert_eq!(folder_of(Path::new("/mnt/whiter")), None);
        assert_eq!(folder_of(Path::new("/srv/disks")), None);
        assert_eq!(folder_of(Path::new("/mnt/whiter/Not Ours/x")), None);
    }

    #[test]
    fn mounts_are_found_by_their_directory() {
        let mounts = "36 28 0:31 / /mnt/whiter/nas-1 rw,noatime shared:18 - nfs4 \
                      192.168.1.20:/volume1/disks rw,vers=4.2\n\
                      25 1 0:23 / /mnt/whiter rw - tmpfs tmpfs rw\n";
        assert!(is_mounted_in(mounts, Path::new("/mnt/whiter/nas-1")));
        assert!(!is_mounted_in(mounts, Path::new("/mnt/whiter/nas-2")));
        assert!(!is_mounted_in(mounts, Path::new("/volume1/disks")));
    }

    #[test]
    fn targets_sessions_and_disks_are_read() {
        let printed = "192.168.1.20:3260,1 iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c\n\
                       [fd00::20]:3260,1 iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c\n\
                       192.168.1.20:3260,1 iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c\n\
                       something else\n\
                       192.168.1.20:3260,1 not-a-target\n";
        let targets = discovered(printed);
        assert_eq!(targets.len(), 2, "{targets:?}");
        assert_eq!(targets[0].portal, "192.168.1.20:3260");
        assert_eq!(targets[1].portal, "[fd00::20]:3260");

        let listed = "tcp: [3] 192.168.1.20:3260,1 iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c \
                      (non-flash)\n";
        let open = sessions(listed);
        assert_eq!(open, targets[..1]);
        assert!(sessions("iscsiadm: No active sessions.\n").is_empty());

        let names: Vec<String> = [
            "ip-192.168.1.20:3260-iscsi-iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c-lun-1",
            "ip-192.168.1.20:3260-iscsi-iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c-lun-0",
            "ip-192.168.1.20:3260-iscsi-iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c-lun-0-part1",
            "ip-192.168.1.20:3260-iscsi-iqn.2004-04.com.other:x-lun-0",
            "pci-0000:00:1f.2-ata-1",
        ]
        .map(str::to_owned)
        .into();
        let disks = disks_of(&names, &open[0]);
        assert_eq!(disks.len(), 2, "{disks:?}");
        assert!(disks[0].ends_with("-lun-0") && disks[1].ends_with("-lun-1"));

        assert_eq!(
            initiator_in("## comment\nInitiatorName=iqn.1993-08.org.debian:01:af5c3b2d1e\n"),
            "iqn.1993-08.org.debian:01:af5c3b2d1e"
        );
        assert_eq!(initiator_in(""), "");
    }

    #[test]
    fn a_portal_gets_its_port() {
        for (typed, named) in [
            ("192.168.1.20", "192.168.1.20:3260"),
            ("192.168.1.20:3261", "192.168.1.20:3261"),
            ("nas.lan", "nas.lan:3260"),
            ("fd00::20", "[fd00::20]:3260"),
            ("[fd00::20]", "[fd00::20]:3260"),
            ("[fd00::20]:3261", "[fd00::20]:3261"),
        ] {
            assert_eq!(portal_with_port(typed), named);
            assert!(validate_portal(named).is_ok(), "{named}");
        }
    }

    #[test]
    fn portals_targets_and_accounts_are_checked() {
        for portal in [
            "192.168.1.20",
            "nas.lan:3260",
            "[fd00::20]:3260",
            "[fd00::20]",
        ] {
            assert!(validate_portal(portal).is_ok(), "{portal}");
        }
        for portal in ["", "nas lan", "nas.lan:0", "nas.lan:port", "-p"] {
            assert!(validate_portal(portal).is_err(), "{portal}");
        }
        assert!(validate_target("iqn.2004-04.com.qnap:ts-231:iscsi.disks.0a1b2c").is_ok());
        assert!(validate_target("--login").is_err());
        assert!(validate_target("iqn.2004 x").is_err());
        assert!(validate_chap("whiter", "twelve-chars").is_ok());
        assert!(validate_chap("whiter", "short").is_err());
        assert!(validate_chap("two words", "twelve-chars").is_err());
    }
}
