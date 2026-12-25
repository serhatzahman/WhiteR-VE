//! `whiter-mcp` lets language models look after a cluster through the Model Context Protocol, over
//! the standard streams or HTTP. Every call is written to the audit log of the cluster, and
//! another person has to approve what stops, isolates, or deletes something.

#![forbid(unsafe_code)]

mod actions;
mod http;
mod protocol;
mod stdio;
mod tools;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{ArgAction, Parser, ValueEnum};
use whiter_client::{ConnectionOptions, Consent, OpenRequests, Profiles};
use zeroize::Zeroizing;

use crate::actions::Toolbox;
use crate::protocol::Server;

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    /// Only tools that change nothing.
    ReadOnly,
    /// All tools.
    Operator,
}

/// MCP server for WhiteR VE.
///
/// Uses the clusters that `whiterctl login` has saved, or WHITER_ENDPOINT and WHITER_TOKEN.
/// `whiterctl tokens create --mcp` makes a token with few rights for it.
#[derive(Parser)]
#[command(name = "whiter-mcp", version)]
struct Args {
    /// Name of a known cluster.
    #[arg(long)]
    cluster: Option<String>,
    /// Address of a host instead of the saved ones, such as https://node-1:8443.
    #[arg(long)]
    endpoint: Option<String>,
    /// SHA-256 fingerprint of the certificate of the server.
    #[arg(long)]
    tls_sha256_pin: Option<String>,
    #[arg(long, value_enum, default_value_t = Mode::ReadOnly)]
    mode: Mode,
    /// Have another person approve destructive operations even if the cluster does not ask for it.
    #[arg(
        long, default_value_t = true, action = ArgAction::Set,
        num_args = 0..=1, default_missing_value = "true", require_equals = true
    )]
    require_jit_destructive: bool,
    /// How many minutes to wait for an approval.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=55))]
    approval_wait: u64,
    /// Answer HTTP requests at this address of this computer, such as 127.0.0.1:8765, instead of
    /// using the standard streams. Clients need the token in WHITER_MCP_TOKEN.
    #[arg(long, value_name = "ADDRESS")]
    http: Option<SocketAddr>,
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async_main());
    // Reading the standard input cannot be interrupted.
    runtime.shutdown_background();
    result
}

async fn async_main() -> Result<()> {
    let args = Args::parse();
    let connection = ConnectionOptions {
        cluster: args.cluster,
        endpoint: args.endpoint,
        token: None,
        tls_sha256_pin: args.tls_sha256_pin,
    }
    .or_environment();
    // Says right away if there is nothing to connect to. An unreachable cluster is no reason to
    // stop, because it may come back.
    let profiles = match Profiles::default_path() {
        Ok(path) => Profiles::load(&path)?,
        Err(_) => Profiles::default(),
    };
    let (profile, token) = connection.clone().resolve(&profiles)?;
    if token.is_none() {
        eprintln!(
            "whiter-mcp: there is no token for {} yet. Use `whiterctl login` or WHITER_TOKEN.",
            profile.name
        );
    }
    let toolbox = Toolbox {
        connection,
        mode: args.mode,
        consent: Consent {
            wait: Duration::from_secs(args.approval_wait * 60),
            always: args.require_jit_destructive,
        },
        open_requests: OpenRequests::default(),
    };
    let server = Arc::new(Server::new(toolbox, profile.name));
    match args.http {
        None => stdio::serve(server).await,
        Some(address) => {
            let token = std::env::var("WHITER_MCP_TOKEN")
                .context("clients of the HTTP server need a token, set WHITER_MCP_TOKEN")?;
            http::serve(server, address, Zeroizing::new(token)).await
        }
    }
}
