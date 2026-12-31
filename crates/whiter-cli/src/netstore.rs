//! Storage of other computers: folders over NFS or SMB, and disks over iSCSI.

use anyhow::{Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use whiter_client::{ApiRequest, Method};

use crate::Session;
use crate::connect::read_password;
use crate::output::{Format, confirm, say, size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    Nfs,
    Smb,
}

#[derive(Args)]
pub struct NewFolder {
    /// Name of the folder on the host: lowercase letters, digits, or '-'. It is mounted at
    /// /mnt/whiter/NAME.
    name: String,
    /// How the other computer offers it.
    #[arg(long, value_enum)]
    kind: Kind,
    /// Address or name of the other computer.
    #[arg(long = "address")]
    server: String,
    /// The export of NFS, such as /volume1/machines, or the name of the share, such as media.
    #[arg(long)]
    path: String,
    /// Account at the other computer, for SMB. With a domain: DOMAIN\NAME. Without an account
    /// the share is opened as a guest.
    #[arg(long)]
    username: Option<String>,
    /// Read the password from the standard input instead of asking for it.
    #[arg(long)]
    password_stdin: bool,
    /// Also make a storage pool of this name in the folder, for the disks of workloads. The
    /// service of the host starts again for it. Guests keep running.
    #[arg(long)]
    pool: bool,
    /// Every host of the cluster gets this folder under the same name, so workloads move
    /// between them without their disks being copied. Add the folder on each host.
    #[arg(long, requires = "pool")]
    shared: bool,
}

#[derive(Subcommand)]
pub enum FoldersCommand {
    /// Mount a folder of another computer, now and after every restart.
    Add(NewFolder),
    /// Take a folder away. What is in it stays on the other computer.
    Remove {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum IscsiCommand {
    /// Ask a server which disks it offers to this host.
    Discover {
        /// Address of the server, with :PORT if it is not 3260.
        portal: String,
    },
    /// Log in to a target. Its disks are shown by `whiterctl disks` afterwards, and become
    /// storage pools with `whiterctl disks use`.
    Login {
        portal: String,
        /// The target as `iscsi discover` names it.
        target: String,
        /// The account that the server asks of this host, if it asks for one.
        #[arg(long)]
        username: Option<String>,
        #[arg(long)]
        password_stdin: bool,
    },
    /// Log out of a target. Its disks are gone from the host then.
    Logout {
        portal: String,
        target: String,
        #[arg(long, short)]
        yes: bool,
    },
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn folder_row(folder: &Value) -> Value {
    let bytes = |name: &str| folder.get(name).and_then(Value::as_u64).unwrap_or(0);
    let is_connected = folder.get("connected").and_then(Value::as_bool) == Some(true);
    let from = match text(folder, "kind") {
        "nfs" => format!("{}:{}", text(folder, "server"), text(folder, "path")),
        _ => format!("//{}/{}", text(folder, "server"), text(folder, "path")),
    };
    // A folder whose server is away has no sizes.
    let sized = |bytes: u64| is_connected.then(|| size(bytes));
    Value::from_iter([
        ("name", Value::from(text(folder, "name"))),
        ("kind", Value::from(text(folder, "kind").to_uppercase())),
        ("from", Value::from(from)),
        ("connected", Value::from(is_connected)),
        ("free", Value::from(sized(bytes("free_bytes")))),
        ("total", Value::from(sized(bytes("total_bytes")))),
        ("directory", Value::from(text(folder, "directory"))),
    ])
}

/// Folders of other computers on a host.
pub async fn folders(
    session: &Session,
    node: Option<&str>,
    command: Option<FoldersCommand>,
) -> Result<()> {
    match command {
        None => {
            let request = ApiRequest::get(&["host", "network-folders"]).on(node);
            let answer = session.client.call(&request).await?;
            if session.format == Format::Json {
                return session.format.show(&answer);
            }
            let columns = [
                ("FOLDER", "/name"),
                ("KIND", "/kind"),
                ("FROM", "/from"),
                ("CONNECTED", "/connected"),
                ("FREE", "/free"),
                ("TOTAL", "/total"),
                ("ON THE HOST", "/directory"),
            ];
            let found = answer.as_array().map(Vec::as_slice).unwrap_or_default();
            let rows: Vec<Value> = found.iter().map(folder_row).collect();
            session.format.list(&columns, &Value::from(rows))
        }
        Some(FoldersCommand::Add(folder)) => add_folder(session, node, folder).await,
        Some(FoldersCommand::Remove { name, yes }) => {
            let question = format!(
                "Take the folder '{name}' away from the host? What is in it stays on the other \
                 computer."
            );
            confirm(&question, yes)?;
            let path = ["host", "network-folders", name.as_str()];
            let request = ApiRequest::new(Method::DELETE, &path).on(node);
            let answer = session.run(&request).await?;
            session
                .format
                .done(&format!("The folder '{name}' is gone."), &answer)
        }
    }
}

async fn add_folder(session: &Session, node: Option<&str>, folder: NewFolder) -> Result<()> {
    if folder.kind == Kind::Nfs && folder.username.is_some() {
        bail!("NFS knows no accounts: the server lets hosts in by their addresses");
    }
    let kind = match folder.kind {
        Kind::Nfs => "nfs",
        Kind::Smb => "smb",
    };
    let mut body = Value::from_iter([
        ("name", Value::from(folder.name.as_str())),
        ("kind", Value::from(kind)),
        ("server", Value::from(folder.server.as_str())),
        ("path", Value::from(folder.path.as_str())),
        ("pool", Value::from(folder.pool)),
        ("shared", Value::from(folder.shared)),
    ]);
    if let Some(account) = &folder.username {
        let prompt = format!("Password of {account} at {}: ", folder.server);
        let password = read_password(&prompt, folder.password_stdin)?;
        if let Some(fields) = body.as_object_mut() {
            fields.insert("username".to_owned(), Value::from(account.as_str()));
            fields.insert("password".to_owned(), Value::from(password.as_str()));
        }
    }
    let request = ApiRequest::new(Method::POST, &["host", "network-folders"])
        .body(body)
        .on(node);
    let answer = session.run(&request).await?;
    let directory = answer.pointer("/folder/directory").and_then(Value::as_str);
    let mut sentence = format!(
        "The folder '{}' is mounted at {}.",
        folder.name,
        directory.unwrap_or_default()
    );
    if folder.pool {
        sentence.push_str(
            " The service starts again now, `whiterctl storage` shows the new pool in a few \
             seconds.",
        );
    }
    session.format.done(&sentence, &answer)
}

fn session_rows(answer: &Value) -> Vec<Value> {
    let sessions = answer.get("sessions").and_then(Value::as_array);
    let row = |session: &Value| {
        let disks = session.get("disks").and_then(Value::as_array);
        let disks = disks.into_iter().flatten().filter_map(Value::as_str);
        Value::from_iter([
            ("target", Value::from(text(session, "target"))),
            ("portal", Value::from(text(session, "portal"))),
            ("disks", Value::from(disks.collect::<Vec<_>>().join(", "))),
        ])
    };
    sessions.into_iter().flatten().map(row).collect()
}

/// Disks of other computers over iSCSI.
pub async fn iscsi(
    session: &Session,
    node: Option<&str>,
    command: Option<IscsiCommand>,
) -> Result<()> {
    match command {
        None => {
            let request = ApiRequest::get(&["host", "iscsi"]).on(node);
            let answer = session.client.call(&request).await?;
            if session.format == Format::Json {
                return session.format.show(&answer);
            }
            say(&format!(
                "Name of this host, which the server may have to allow: {}",
                text(&answer, "initiator")
            ))?;
            let columns = [
                ("TARGET", "/target"),
                ("SERVER", "/portal"),
                ("DISKS", "/disks"),
            ];
            session
                .format
                .list(&columns, &Value::from(session_rows(&answer)))
        }
        Some(IscsiCommand::Discover { portal }) => {
            let body = Value::from_iter([("portal", portal.as_str())]);
            let request = ApiRequest::new(Method::POST, &["host", "iscsi", "discover"])
                .body(body)
                .on(node);
            let answer = session.client.call(&request).await?;
            let columns = [("TARGET", "/target"), ("SERVER", "/portal")];
            session.format.list(&columns, &answer)
        }
        Some(IscsiCommand::Login {
            portal,
            target,
            username,
            password_stdin,
        }) => {
            let mut body = Value::from_iter([
                ("portal", Value::from(portal.as_str())),
                ("target", Value::from(target.as_str())),
            ]);
            if let Some(account) = &username {
                let prompt = format!("Password of {account} at {portal}: ");
                let password = read_password(&prompt, password_stdin)?;
                if let Some(fields) = body.as_object_mut() {
                    fields.insert("username".to_owned(), Value::from(account.as_str()));
                    fields.insert("password".to_owned(), Value::from(password.as_str()));
                }
            }
            let request = ApiRequest::new(Method::POST, &["host", "iscsi", "sessions"])
                .body(body)
                .on(node);
            let answer = session.run(&request).await?;
            let disks = answer.get("disks").and_then(Value::as_array);
            let sentence = match disks.map(Vec::len) {
                Some(0) | None => {
                    "Logged in, but the server shows no disk to this host yet. Give the target a \
                     disk (LUN) on the server."
                        .to_owned()
                }
                Some(count) => format!(
                    "Logged in, {count} disk(s) arrived. `whiterctl disks` shows them, and \
                     `whiterctl disks use` makes a storage pool."
                ),
            };
            session.format.done(&sentence, &answer)
        }
        Some(IscsiCommand::Logout {
            portal,
            target,
            yes,
        }) => {
            let question = format!(
                "Log out of {target}? Its disks are gone from the host. What is on them stays \
                 on the server."
            );
            confirm(&question, yes)?;
            let request = ApiRequest::new(Method::DELETE, &["host", "iscsi", "sessions"])
                .query("portal", portal)
                .query("target", target)
                .on(node);
            let answer = session.run(&request).await?;
            session.format.done("Logged out.", &answer)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_say_where_they_come_from() {
        let folder = |kind: &str, path: &str, connected: bool| {
            Value::from_iter([
                ("name", Value::from("nas")),
                ("kind", Value::from(kind)),
                ("server", Value::from("nas.lan")),
                ("path", Value::from(path)),
                ("connected", Value::from(connected)),
                ("free_bytes", Value::from(2_u64 << 30)),
                ("total_bytes", Value::from(4_u64 << 30)),
            ])
        };
        let row = folder_row(&folder("nfs", "/volume1/machines", true));
        assert_eq!(text(&row, "from"), "nas.lan:/volume1/machines");
        assert_eq!(text(&row, "free"), "2.0 GiB");
        let row = folder_row(&folder("smb", "media", false));
        assert_eq!(text(&row, "from"), "//nas.lan/media");
        // The sizes of a folder whose server is away are not known.
        assert_eq!(row.get("free"), Some(&Value::Null));
    }
}
