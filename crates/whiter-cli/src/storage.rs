//! Storage pools and how they become full.

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use serde_json::Value;
use whiter_client::{ApiRequest, Method};
use whiter_core::{StorageForecast, StoragePoolStatus};

use crate::Session;
use crate::output::{Format, confirm, size};

#[derive(Subcommand)]
pub enum DisksCommand {
    /// Make a storage pool out of a whole disk. The service of the host starts again for it,
    /// which takes a few seconds. Guests keep running.
    Use {
        /// The disk as `whiterctl disks` names it, such as sdb.
        disk: String,
        /// Name of the new pool: lowercase letters, digits, or '-', beginning with a letter.
        #[arg(long)]
        name: String,
        /// The disk is not empty, and everything on it may be deleted.
        #[arg(long)]
        erase: bool,
        #[arg(long, short)]
        yes: bool,
    },
}

/// Who may open the web interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WebAccess {
    /// Only through Tailscale or WireGuard, and on the host itself.
    Vpn,
    /// Everybody in the networks that the host is in.
    Lan,
}

#[derive(Subcommand)]
pub enum WebCommand {
    /// Show who may open the web interface, or change it.
    Access { access: Option<WebAccess> },
}

fn growth(forecast: &StorageForecast) -> String {
    let change = size(forecast.bytes_per_day.unsigned_abs());
    let sign = if forecast.bytes_per_day < 0 { "-" } else { "" };
    format!("{sign}{change}")
}

fn row(pool: &StoragePoolStatus) -> Value {
    let forecast = pool.forecast.as_ref();
    let full = forecast
        .and_then(|forecast| forecast.full_in_days)
        .map(|days| format!("{days} {}", if days == 1 { "day" } else { "days" }));
    Value::from_iter([
        ("name", Value::from(pool.name.as_str())),
        ("online", Value::from(pool.online)),
        ("used", Value::from(size(pool.used_bytes()))),
        ("free", Value::from(size(pool.available_bytes))),
        ("total", Value::from(size(pool.total_bytes))),
        ("growth", Value::from(forecast.map(growth))),
        ("full", Value::from(full)),
    ])
}

pub async fn run(session: &Session, node: Option<&str>) -> Result<()> {
    let request = ApiRequest::get(&["storage", "pools"]).on(node);
    let answer = session.client.call(&request).await?;
    if session.format == Format::Json {
        return session.format.show(&answer);
    }
    let pools: Vec<StoragePoolStatus> = serde_json::from_value(answer)?;
    let columns = [
        ("POOL", "/name"),
        ("ONLINE", "/online"),
        ("USED", "/used"),
        ("FREE", "/free"),
        ("TOTAL", "/total"),
        ("GROWTH PER DAY", "/growth"),
        ("FULL IN ABOUT", "/full"),
    ];
    let rows: Vec<Value> = pools.iter().map(row).collect();
    session.format.list(&columns, &Value::from(rows))
}

fn disk_row(disk: &Value) -> Value {
    let text = |name: &str| disk.get(name).and_then(Value::as_str).unwrap_or_default();
    let bytes = disk.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
    let is_slow = disk.get("rotational").and_then(Value::as_bool) == Some(true);
    Value::from_iter([
        ("name", Value::from(text("name"))),
        ("model", Value::from(text("model"))),
        ("size", Value::from(size(bytes))),
        (
            "kind",
            Value::from(if is_slow { "hard disk" } else { "SSD" }),
        ),
        ("content", Value::from(text("content"))),
        ("id", Value::from(text("id"))),
    ])
}

/// Disks that nothing uses, and making a storage pool out of one.
pub async fn disks(
    session: &Session,
    node: Option<&str>,
    command: Option<DisksCommand>,
) -> Result<()> {
    let request = ApiRequest::get(&["host", "disks"]).on(node);
    let answer = session.client.call(&request).await?;
    let Some(DisksCommand::Use {
        disk,
        name,
        erase,
        yes,
    }) = command
    else {
        if session.format == Format::Json {
            return session.format.show(&answer);
        }
        let columns = [
            ("DISK", "/name"),
            ("MODEL", "/model"),
            ("SIZE", "/size"),
            ("KIND", "/kind"),
            ("ON IT", "/content"),
            ("ID", "/id"),
        ];
        let spare = answer.as_array().map(Vec::as_slice).unwrap_or_default();
        let rows: Vec<Value> = spare.iter().map(disk_row).collect();
        return session.format.list(&columns, &Value::from(rows));
    };
    let spare = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    let text = |one: &Value, name: &str| one.get(name).and_then(Value::as_str).map(str::to_owned);
    let is_meant = |one: &&Value| {
        [text(one, "name"), text(one, "id")].contains(&Some(disk.clone()))
            || text(one, "name").is_some_and(|name| disk == format!("/dev/{name}"))
    };
    let found = spare.iter().find(is_meant);
    let found = found.with_context(|| {
        format!("{disk} is not a free disk of that host. `whiterctl disks` shows them")
    })?;
    let row = disk_row(found);
    let about = |name: &str| row.get(name).and_then(Value::as_str).unwrap_or_default();
    let content = about("content");
    if !content.is_empty() && !erase {
        bail!("the disk is not empty ({content}). Add --erase to delete what is on it");
    }
    let lost = if content.is_empty() {
        String::new()
    } else {
        format!(" Everything on it is deleted: {content}.")
    };
    // Virtual disks have no model.
    let described = [about("model"), about("size")];
    let described = described.into_iter().filter(|part| !part.is_empty());
    let question = format!(
        "Make the storage pool '{name}' out of {} ({})?{lost} The service of the host starts \
         again, guests keep running.",
        about("name"),
        described.collect::<Vec<_>>().join(", "),
    );
    confirm(&question, yes)?;
    let body = Value::from_iter([
        ("name", Value::from(name.as_str())),
        ("disk", Value::from(about("id"))),
        ("erase", Value::from(erase)),
    ]);
    let request = ApiRequest::new(Method::POST, &["host", "pools"])
        .body(body)
        .on(node);
    let answer = session.client.call(&request).await?;
    let sentence = format!(
        "Storage pool '{name}' is made. The service starts again now, `whiterctl storage` shows \
         the pool in a few seconds."
    );
    session.format.done(&sentence, &answer)
}

pub async fn web(session: &Session, command: WebCommand) -> Result<()> {
    let WebCommand::Access { access } = command;
    let answer = match access {
        None => {
            session
                .client
                .call(&ApiRequest::get(&["web", "access"]))
                .await?
        }
        Some(access) => {
            let access = match access {
                WebAccess::Vpn => "vpn",
                WebAccess::Lan => "lan",
            };
            let body = Value::from_iter([("access", access)]);
            let request = ApiRequest::new(Method::PUT, &["web", "access"]).body(body);
            session.client.call(&request).await?
        }
    };
    let is_fixed = answer.get("fixed").and_then(Value::as_bool) == Some(true);
    let sentence = match answer.get("access").and_then(Value::as_str) {
        _ if is_fixed => "The web interface is switched off by WHITER_WEB_ACCESS=off on the host.",
        Some("lan") => {
            "The web interface can be opened by everybody in the networks of the host, at \
             https://<address of the host>:8443/."
        }
        Some("vpn") => {
            "The web interface can only be opened through Tailscale or WireGuard, and on the \
             host itself."
        }
        _ => "The web interface is switched off.",
    };
    session.format.done(sentence, &answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_can_be_negative() {
        for (bytes_per_day, expected) in [(2 << 30, "2.0 GiB"), (-(3 << 20), "-3.0 MiB")] {
            let forecast = StorageForecast {
                bytes_per_day,
                full_in_days: None,
            };
            assert_eq!(growth(&forecast), expected);
        }
    }
}
