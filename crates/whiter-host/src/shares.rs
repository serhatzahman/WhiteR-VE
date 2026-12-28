//! Folders for stacks and network drives, which Samba serves.
//!
//! A configuration of its own keeps this apart from what else Samba may do on the host.

use std::fmt::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use whiter_core::{CoreError, CoreResult, Share, validate_folder};
use zeroize::Zeroizing;

use crate::command::{output, run};
use crate::control::ShareConfig;

const QUICK: Duration = Duration::from_secs(30);
/// Owns what people put into shares.
const OWNER: &str = "whiter-files";
const ACCOUNT_PREFIX: &str = "smb-";
const PORT: u16 = 445;
const MAX_FOLDERS: usize = 1000;

fn failed(what: &str, path: &Path) -> impl Fn(std::io::Error) -> CoreError {
    let what = format!("failed to {what} {}", path.display());
    move |err| CoreError::Storage(format!("{what}: {err}"))
}

fn account_name(name: &str) -> String {
    format!("{ACCOUNT_PREFIX}{name}")
}

async fn exists(kind: &str, name: &str) -> CoreResult<bool> {
    let mut command = Command::new("getent");
    Ok(output(command.args([kind, name]), QUICK).await?.succeeded)
}

async fn create_account(name: &str, group: &[&str]) -> CoreResult<()> {
    if exists("passwd", name).await? {
        return Ok(());
    }
    let mut args = vec!["--system", "--no-create-home", "--home-dir", "/nonexistent"];
    args.extend(["--shell", "/usr/sbin/nologin"]);
    args.extend(group);
    args.push(name);
    run("useradd", &args, QUICK).await.map(|_| ())
}

/// Lets everybody who gets as far as the folder change everything in it, now and later. Programs
/// in stacks and people on the network have different ids.
fn open_to_all(path: &Path) -> CoreResult<()> {
    let describe = failed("prepare", path);
    let permissions = std::fs::Permissions::from_mode(0o777);
    std::fs::set_permissions(path, permissions).map_err(&describe)?;
    // Version 2 of the format, then read, write, and enter for the owner, the group, and others.
    let mut list = 2u32.to_le_bytes().to_vec();
    for tag in [0x01u16, 0x04, 0x20] {
        list.extend(tag.to_le_bytes());
        list.extend(7u16.to_le_bytes());
        list.extend(u32::MAX.to_le_bytes());
    }
    let flags = rustix::fs::XattrFlags::empty();
    match rustix::fs::setxattr(path, "system.posix_acl_default", &list, flags) {
        // Without it, what one side writes may be read-only for the other.
        Err(rustix::io::Errno::NOTSUP) | Ok(()) => Ok(()),
        Err(err) => Err(describe(err.into())),
    }
}

impl ShareConfig {
    fn config_file(&self) -> PathBuf {
        self.state_dir.join("smb.conf")
    }

    fn users_file(&self) -> PathBuf {
        self.state_dir.join("users.map")
    }

    /// Resolves a folder that exists and that can be shared.
    pub(crate) fn find(&self, path: &Path) -> CoreResult<PathBuf> {
        validate_folder(path)?;
        let missing = || CoreError::NotFound(format!("there is no folder {}", path.display()));
        let real = path.canonicalize().map_err(|_| missing())?;
        if !real.is_dir() {
            return Err(missing());
        }
        validate_folder(&real)?;
        let roots = self.roots.iter().chain([&self.dir]);
        let mut roots = roots.filter_map(|root| root.canonicalize().ok());
        if roots.any(|root| real.starts_with(root)) {
            return Ok(real);
        }
        let roots: Vec<_> = self
            .roots
            .iter()
            .map(|root| root.to_string_lossy())
            .collect();
        Err(CoreError::Validation(format!(
            "folders have to be below {}",
            roots.join(", ")
        )))
    }

    /// Folders below `path`, or those where a choice can begin.
    pub(crate) fn list(&self, path: Option<&Path>) -> CoreResult<Vec<PathBuf>> {
        let Some(path) = path else {
            let roots = self.roots.iter().filter(|root| root.is_dir());
            return Ok(roots.cloned().collect());
        };
        let path = self.find(path)?;
        let entries = std::fs::read_dir(&path).map_err(failed("read", &path))?;
        let folders = entries.flatten().filter(|entry| {
            let is_hidden = entry.file_name().to_string_lossy().starts_with('.');
            !is_hidden && entry.file_type().is_ok_and(|kind| kind.is_dir())
        });
        let mut folders: Vec<PathBuf> = folders
            .map(|entry| entry.path())
            .filter(|path| validate_folder(path).is_ok())
            .take(MAX_FOLDERS)
            .collect();
        folders.sort();
        Ok(folders)
    }

    /// Creates a folder of its own for a share, or finds the one from last time.
    pub(crate) async fn create(&self, name: &str) -> CoreResult<PathBuf> {
        create_account(OWNER, &["--user-group"]).await?;
        let path = self.dir.join(name);
        let is_new = !path.exists();
        std::fs::create_dir_all(&path).map_err(failed("create", &path))?;
        if is_new {
            open_to_all(&path)?;
        }
        self.find(&path)
    }

    /// Makes an existing folder usable for everybody with access to the share.
    pub(crate) fn open(&self, path: &Path) -> CoreResult<()> {
        open_to_all(&self.find(path)?)
    }

    fn describe(&self, shares: &[Described<'_>]) -> CoreResult<String> {
        let text = |path: &Path| -> CoreResult<String> {
            validate_folder(path)?;
            Ok(path.display().to_string())
        };
        let (state, runtime) = (text(&self.state_dir)?, text(&self.runtime_dir)?);
        let users = text(&self.users_file())?;
        let mut config = format!(
            "# Written by WhiteR VE.\n\
             [global]\n\
             server role = standalone server\n\
             server string = WhiteR VE\n\
             map to guest = Never\n\
             restrict anonymous = 2\n\
             username map = {users}\n\
             passdb backend = tdbsam:{state}/passdb.tdb\n\
             private dir = {state}/private\n\
             state directory = {state}/state\n\
             cache directory = {state}/cache\n\
             lock directory = {runtime}\n\
             pid directory = {runtime}\n\
             ncalrpc dir = {runtime}/rpc\n\
             logging = file\n\
             log file = {state}/smbd.log\n\
             max log size = 1000\n\
             disable netbios = yes\n\
             smb ports = {PORT}\n\
             server min protocol = SMB2_10\n\
             load printers = no\n\
             printing = bsd\n\
             printcap name = /dev/null\n\
             disable spoolss = yes\n\
             follow symlinks = no\n\
             wide links = no\n\
             unix extensions = no\n"
        );
        for Described { share, owner } in shares {
            let accounts: Vec<String> = share
                .accounts
                .iter()
                .map(|name| account_name(name))
                .collect();
            // Writing to a string cannot fail.
            let _ = write!(
                config,
                "[{}]\npath = {}\nvalid users = {}\nread only = {}\nforce user = {owner}\n\
                 inherit permissions = yes\n",
                share.name,
                text(&share.path)?,
                accounts.join(" "),
                if share.read_only { "yes" } else { "no" },
            );
        }
        Ok(config)
    }

    /// Process of the file server for this configuration, if it runs.
    fn server(&self) -> Option<u32> {
        let pid = std::fs::read_to_string(self.runtime_dir.join("smbd.pid")).ok()?;
        let pid: u32 = pid.trim().parse().ok()?;
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        (name.trim() == "smbd").then_some(pid)
    }

    async fn stop(&self) -> CoreResult<()> {
        let Some(pid) = self.server() else {
            return Ok(());
        };
        run("kill", &["-TERM", &pid.to_string()], QUICK).await?;
        for _ in 0..100 {
            if self.server().is_none() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(CoreError::Hypervisor(
            "the file server does not end".to_owned(),
        ))
    }

    /// Serves exactly these shares, or none.
    pub(crate) async fn serve(&self, shares: &[Share]) -> CoreResult<()> {
        let shares: Vec<&Share> = shares
            .iter()
            .filter(|share| !share.accounts.is_empty())
            .collect();
        if shares.is_empty() {
            return self.stop().await;
        }
        create_account(OWNER, &["--user-group"]).await?;
        let mut described = Vec::new();
        for share in shares {
            // One that is on a disk which is not there must not affect the others.
            let Ok(path) = self.find(&share.path) else {
                tracing::warn!(share = share.name, "the folder of a share is missing");
                continue;
            };
            let uid = path.metadata().map_err(failed("read", &path))?.uid();
            described.push(Described {
                share,
                owner: owner_name(uid).await?,
            });
        }
        let config = self.describe(&described)?;
        let previous = std::fs::read_to_string(self.config_file()).unwrap_or_default();
        self.prepare()?;
        let path = self.config_file();
        std::fs::write(&path, &config).map_err(failed("write", &path))?;
        if self.server().is_some() {
            if previous == config {
                return Ok(());
            }
            // Only this ends the access of those who are connected.
            self.stop().await?;
        } else if tokio::net::TcpListener::bind(("0.0.0.0", PORT))
            .await
            .is_err()
        {
            return Err(CoreError::Conflict(format!(
                "another file server uses port {PORT} of this host, probably Samba itself, which \
                 `systemctl disable --now smbd nmbd` stops"
            )));
        }
        let config = format!("--configfile={}", path.display());
        run("smbd", &["--daemon", &config], QUICK).await?;
        for _ in 0..100 {
            // It has a process some time before it answers.
            let answers = tokio::net::TcpStream::connect(("127.0.0.1", PORT)).await;
            if answers.is_ok() && self.server().is_some() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(CoreError::Hypervisor(format!(
            "the file server did not start, see {}/smbd.log",
            self.state_dir.display()
        )))
    }

    fn prepare(&self) -> CoreResult<()> {
        let private = std::fs::Permissions::from_mode(0o700);
        for dir in [&self.state_dir, &self.runtime_dir] {
            std::fs::create_dir_all(dir).map_err(failed("create", dir))?;
        }
        for name in ["private", "state", "cache"] {
            let dir = self.state_dir.join(name);
            std::fs::create_dir_all(&dir).map_err(failed("create", &dir))?;
        }
        std::fs::set_permissions(&self.state_dir, private)
            .map_err(failed("protect", &self.state_dir))
    }

    /// Everything that `serve` needs for these accounts, apart from their passwords.
    fn write_users(&self, accounts: &[String]) -> CoreResult<()> {
        let mut map = String::new();
        for name in accounts {
            let _ = writeln!(map, "!{} = {name}", account_name(name));
        }
        let path = self.users_file();
        std::fs::write(&path, map).map_err(failed("write", &path))
    }

    /// Creates an account or changes its password. `accounts` are all, including this one.
    pub(crate) async fn set_account(
        &self,
        name: &str,
        password: &str,
        accounts: &[String],
    ) -> CoreResult<()> {
        self.prepare()?;
        let config = self.config_file();
        if !config.exists() {
            std::fs::write(&config, self.describe(&[])?).map_err(failed("write", &config))?;
        }
        create_account(OWNER, &["--user-group"]).await?;
        let account = account_name(name);
        create_account(&account, &["--no-user-group", "--gid", OWNER]).await?;
        self.write_users(accounts)?;
        let mut command = Command::new("smbpasswd");
        command
            .arg("-c")
            .arg(&config)
            .args(["-s", "-a", &account])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let missing = |err: std::io::Error| match err.kind() {
            std::io::ErrorKind::NotFound => CoreError::Unsupported(
                "this host has no Samba, which `apt install samba` adds".to_owned(),
            ),
            _ => CoreError::Hypervisor(format!("failed to start smbpasswd: {err}")),
        };
        let mut child = command.spawn().map_err(missing)?;
        let twice = Zeroizing::new(format!("{password}\n{password}\n"));
        if let Some(mut stdin) = child.stdin.take() {
            // Its message says more than that it has not read everything.
            let _ = stdin.write_all(twice.as_bytes()).await;
        }
        let ended = tokio::time::timeout(QUICK, child.wait_with_output()).await;
        let ended = ended.ok().and_then(Result::ok);
        match ended {
            Some(ended) if ended.status.success() => Ok(()),
            Some(ended) => Err(CoreError::Hypervisor(format!(
                "smbpasswd failed: {}",
                String::from_utf8_lossy(&ended.stderr).trim()
            ))),
            None => Err(CoreError::Hypervisor("smbpasswd did not finish".to_owned())),
        }
    }

    /// `accounts` are those that stay.
    pub(crate) async fn delete_account(&self, name: &str, accounts: &[String]) -> CoreResult<()> {
        let account = account_name(name);
        if self.config_file().exists() {
            let config = format!("--configfile={}", self.config_file().display());
            let mut command = Command::new("pdbedit");
            let deleted = output(command.args([&config, "-x", "-u", &account]), QUICK).await?;
            if !deleted.succeeded && !deleted.stderr.contains("not found") {
                tracing::warn!(
                    account,
                    reason = deleted.stderr.trim(),
                    "failed to delete a password"
                );
            }
            self.write_users(accounts)?;
        }
        if exists("passwd", &account).await? {
            run("userdel", &[&account], QUICK).await?;
        }
        Ok(())
    }
}

struct Described<'a> {
    share: &'a Share,
    /// Account of the host that does everything for the people on the network.
    owner: String,
}

/// The owner of a folder that somebody else has made can change it, unless that is root.
async fn owner_name(uid: u32) -> CoreResult<String> {
    if uid == 0 {
        return Ok(OWNER.to_owned());
    }
    let mut command = Command::new("getent");
    let found = output(command.args(["passwd", &uid.to_string()]), QUICK).await?;
    let name = found.stdout.split(':').next().unwrap_or_default();
    let is_safe = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    if name.is_empty() || !name.bytes().all(is_safe) {
        return Ok(OWNER.to_owned());
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn config(dir: &Path) -> ShareConfig {
        ShareConfig {
            dir: dir.join("own"),
            roots: vec![dir.join("mnt"), dir.join("missing")],
            state_dir: dir.join("state"),
            runtime_dir: dir.join("run"),
        }
    }

    #[test]
    fn folders_are_found_below_the_roots_only() -> TestResult {
        let dir = tempfile::tempdir()?;
        let base = dir.path().canonicalize()?;
        let config = config(&base);
        for name in ["mnt/films/old", "mnt/.hidden", "other"] {
            std::fs::create_dir_all(base.join(name))?;
        }
        std::fs::write(base.join("mnt/file"), "")?;
        std::os::unix::fs::symlink(base.join("other"), base.join("mnt/way-out"))?;
        assert_eq!(config.list(None)?, [base.join("mnt")]);
        assert_eq!(
            config.list(Some(&base.join("mnt")))?,
            [base.join("mnt/films")]
        );
        assert_eq!(
            config.find(&base.join("mnt/films/old"))?,
            base.join("mnt/films/old")
        );
        for path in ["other", "mnt/way-out", "mnt/file", "mnt/none"] {
            assert!(config.find(&base.join(path)).is_err(), "{path}");
        }
        Ok(())
    }

    #[test]
    fn the_configuration_names_who_may_do_what() -> TestResult {
        let share = Share {
            node: "a".to_owned(),
            name: "films".to_owned(),
            project_id: "home".to_owned(),
            path: "/mnt/my films".into(),
            accounts: vec!["ann".to_owned(), "bob".to_owned()],
            read_only: true,
        };
        let owner = "me".to_owned();
        let described = Described {
            share: &share,
            owner,
        };
        let text = config(Path::new("/x")).describe(&[described])?;
        let (_, section) = text.split_once("[films]\n").ok_or("no section")?;
        assert_eq!(
            section,
            "path = /mnt/my films\nvalid users = smb-ann smb-bob\nread only = yes\n\
             force user = me\ninherit permissions = yes\n"
        );
        Ok(())
    }
}
