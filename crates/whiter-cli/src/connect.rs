//! Logging in to clusters and remembering them.

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use serde_json::Value;
use whiter_client::{
    ApiRequest, ClientError, ClusterProfile, Method, Profiles, SavedCluster, WhiteRClient,
    fingerprint,
};
use zeroize::Zeroizing;

use crate::Session;
use crate::output::{Format, confirm, note, say};

#[derive(Args)]
pub struct LoginArgs {
    /// Name for the cluster on this computer.
    name: String,
    /// Address of a host, such as https://node-1:8443. Give several in the order in which they
    /// should be tried: the local network, a Tailscale name, an address in WireGuard. Known ones
    /// are used if this is left out.
    #[arg(long = "endpoint")]
    endpoints: Vec<String>,
    #[arg(long, short, required_unless_present = "browser")]
    username: Option<String>,
    /// Sign in with the account of a provider such as Google, in the browser.
    #[arg(long, conflicts_with_all = ["username", "password_stdin", "totp"])]
    browser: bool,
    /// Reads the password from the first line of the standard input.
    #[arg(long)]
    password_stdin: bool,
    /// Current code, if the account has a second factor.
    #[arg(long)]
    totp: Option<String>,
}

#[derive(Subcommand)]
pub enum ClustersCommand {
    /// Show the known clusters.
    List,
    /// Use a cluster if no other is named.
    Use { name: String },
    /// Forget a cluster and its token.
    Remove { name: String },
}

pub(crate) fn read_password(prompt: &str, from_stdin: bool) -> Result<Zeroizing<String>> {
    if !from_stdin {
        return Ok(Zeroizing::new(rpassword::prompt_password(prompt)?));
    }
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().read_line(&mut line)?;
    Ok(Zeroizing::new(
        line.trim_end_matches(['\r', '\n']).to_owned(),
    ))
}

/// Finds out how to recognize the server. Hosts usually have certificates of their own, which
/// only a person can compare.
async fn settle_pin(endpoint: &str) -> Result<Option<String>> {
    if !endpoint.starts_with("https://") {
        note("Warning: without https, everybody on the way can read the password.");
        return Ok(None);
    }
    let profile = ClusterProfile {
        name: String::new(),
        endpoints: vec![endpoint.to_owned()],
        tls_sha256_pin: None,
    };
    let health = ApiRequest::get(&["health"]);
    match WhiteRClient::new(&profile)?.call(&health).await {
        Ok(_) | Err(ClientError::Rejected { .. }) => return Ok(None),
        Err(_) => {}
    }
    let found = fingerprint(endpoint, None).await?;
    note("The certificate of this server is not signed by a known authority.");
    note(&format!("Its SHA-256 fingerprint is {found}"));
    note("Compare it on the host: openssl x509 -noout -fingerprint -sha256 -in <certificate>");
    confirm("Is it the same?", false)
        .context("give the right fingerprint with --tls-sha256-pin instead")?;
    Ok(Some(found))
}

pub async fn login(args: LoginArgs, pin: Option<String>, format: Format) -> Result<()> {
    let path = Profiles::default_path()?;
    let mut profiles = Profiles::load(&path)?;
    let known = profiles.clusters.get(&args.name);
    let endpoints = match (args.endpoints.is_empty(), known) {
        (false, _) => args.endpoints,
        (true, Some(known)) => known.endpoints.clone(),
        (true, None) => bail!("give the address of a host with --endpoint"),
    };
    let first = endpoints.first().context("no address")?;
    let pin = match pin.or_else(|| known?.tls_sha256_pin.clone()) {
        Some(pin) => Some(pin),
        None => settle_pin(first).await?,
    };
    let profile = ClusterProfile {
        name: args.name.clone(),
        endpoints: endpoints.clone(),
        tls_sha256_pin: pin.clone(),
    };
    let client = WhiteRClient::connect(&profile).await?;
    let login = match args.username {
        Some(username) => {
            let prompt = format!("Password of {username}: ");
            let password = read_password(&prompt, args.password_stdin)?;
            client
                .login(&username, &password, args.totp.as_deref())
                .await?
        }
        None => {
            let attempt = client.begin_sso().await?;
            note("Open this address in a browser and sign in there:");
            note(&attempt.url);
            note(&format!("It asks for this code: {}", attempt.code));
            let login = client.finish_sso(&attempt).await?;
            login.context("the browser has not signed anybody in")?
        }
    };
    let saved = SavedCluster {
        endpoints,
        tls_sha256_pin: pin,
        token: Some(login.access_token),
    };
    profiles.clusters.insert(args.name.clone(), saved);
    profiles.current = Some(args.name.clone());
    profiles.save(&path)?;
    let minutes = login.expires_in_secs / 60;
    let sentence = format!("Logged in to {} for {minutes} minutes.", args.name);
    let answer = Value::from_iter([
        ("cluster", Value::from(args.name)),
        ("expires_in_secs", Value::from(login.expires_in_secs)),
    ]);
    format.done(&sentence, &answer)
}

pub fn logout(name: Option<&str>) -> Result<()> {
    let path = Profiles::default_path()?;
    let mut profiles = Profiles::load(&path)?;
    let (profile, _) = profiles.find(name)?;
    if let Some(saved) = profiles.clusters.get_mut(&profile.name) {
        saved.token = None;
    }
    profiles.save(&path)?;
    say(&format!("The token for {} is deleted here.", profile.name))
}

pub fn clusters(command: ClustersCommand, format: Format) -> Result<()> {
    let path = Profiles::default_path()?;
    let mut profiles = Profiles::load(&path)?;
    match command {
        ClustersCommand::List => {
            let rows = profiles.clusters.iter().map(|(name, saved)| {
                Value::from_iter([
                    ("name", Value::from(name.as_str())),
                    ("endpoints", Value::from(saved.endpoints.clone())),
                    ("pinned", Value::from(saved.tls_sha256_pin.is_some())),
                    ("logged_in", Value::from(saved.token.is_some())),
                    (
                        "current",
                        Value::from(profiles.current.as_ref() == Some(name)),
                    ),
                ])
            });
            let columns = [
                ("NAME", "/name"),
                ("CURRENT", "/current"),
                ("TOKEN", "/logged_in"),
                ("PINNED", "/pinned"),
                ("ADDRESSES", "/endpoints"),
            ];
            return format.list(&columns, &rows.collect());
        }
        ClustersCommand::Use { name } => {
            profiles.find(Some(&name))?;
            profiles.current = Some(name);
        }
        ClustersCommand::Remove { name } => {
            profiles.find(Some(&name))?;
            profiles.clusters.remove(&name);
            profiles.current = profiles.current.filter(|current| *current != name);
        }
    }
    Ok(profiles.save(&path)?)
}

/// All tokens stop working with the old password.
pub async fn change_password(session: &Session, from_stdin: bool) -> Result<()> {
    let current = read_password("Current password: ", from_stdin)?;
    let new = read_password("New password: ", from_stdin)?;
    if !from_stdin && *read_password("New password again: ", false)? != *new {
        bail!("the new passwords are different");
    }
    let body = Value::from_iter([
        ("current_password", Value::from(current.as_str())),
        ("new_password", Value::from(new.as_str())),
    ]);
    let request = ApiRequest::new(Method::POST, &["auth", "password"]).body(body);
    session.client.call(&request).await?;
    say("The password is changed. Log in again.")
}
