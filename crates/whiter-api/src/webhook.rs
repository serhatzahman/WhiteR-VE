//! Webhook dispatcher supporting Telegram, Discord, Slack, ntfy, and Gotify (zero emojis).
//!
//! Targets must be public HTTPS endpoints. Addresses are checked after DNS resolution and the
//! connection uses exactly the checked addresses, so a target cannot be pointed at internal
//! services later (SSRF and DNS rebinding).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tracing::warn;
use whiter_core::{NoticeKind, Severity};

use crate::error::ApiError;

const QUEUE_CAPACITY: usize = 128;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookChannelKind {
    Telegram,
    Discord,
    Slack,
    Ntfy,
    Gotify,
}

#[derive(Clone, Deserialize)]
pub struct WebhookTarget {
    pub name: String,
    pub kind: WebhookChannelKind,
    /// Several providers put their credential into the URL, so treat it as a secret.
    pub url: String,
    #[serde(default)]
    pub bearer_token: Option<String>,
    /// Required for `Telegram`.
    #[serde(default)]
    pub telegram_chat_id: Option<String>,
    /// Required for `Ntfy`, whose JSON API takes the topic in the body and the server root as URL.
    #[serde(default)]
    pub ntfy_topic: Option<String>,
}

impl fmt::Debug for WebhookTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookTarget")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl WebhookTarget {
    fn validate(&self) -> Result<(), ApiError> {
        let invalid =
            |reason: &str| ApiError::BadRequest(format!("webhook target '{}' {reason}", self.name));
        let url = reqwest::Url::parse(&self.url).map_err(|_| invalid("has an invalid URL"))?;
        if url.scheme() != "https" {
            return Err(invalid("must use https"));
        }
        let host = url
            .host_str()
            .ok_or_else(|| invalid("has no host in its URL"))?;
        // Literal addresses never reach the DNS resolver, so check them here.
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = literal.parse::<IpAddr>()
            && !is_public_ip(ip)
        {
            return Err(invalid("must not point to a non-public address"));
        }
        match self.kind {
            WebhookChannelKind::Telegram if self.telegram_chat_id.is_none() => {
                Err(invalid("requires telegram_chat_id"))
            }
            WebhookChannelKind::Ntfy if self.ntfy_topic.is_none() => {
                Err(invalid("requires ntfy_topic"))
            }
            _ => Ok(()),
        }
    }
}

/// What is delivered, without emojis.
#[derive(Debug, Clone)]
pub struct WebhookMessage {
    pub title: String,
    pub body: String,
    pub severity: Severity,
}

impl WebhookMessage {
    fn new(cluster: &str, what: &NoticeKind) -> Self {
        Self {
            title: format!("WhiteR VE: {cluster}"),
            body: what.to_string(),
            severity: what.severity(),
        }
    }
}

/// Formats a provider-specific JSON payload.
pub fn format_webhook_payload(target: &WebhookTarget, message: &WebhookMessage) -> Value {
    let WebhookMessage {
        title,
        body,
        severity,
    } = message;
    // Of ntfy, where 3 is normal, and Gotify, where phones make a sound from 4 on.
    let (ntfy, gotify) = match severity {
        Severity::Good => (3, 4),
        Severity::Warning => (4, 7),
        Severity::Critical => (5, 9),
    };
    let mut map = Map::new();
    let mut set = |key: &str, value: Value| {
        map.insert(key.to_owned(), value);
    };
    match target.kind {
        WebhookChannelKind::Telegram => {
            set("chat_id", Value::from(target.telegram_chat_id.clone()));
            set("text", Value::from(format!("{title}\n{body}")));
            set("disable_web_page_preview", Value::Bool(true));
        }
        WebhookChannelKind::Discord => {
            set("content", Value::from(format!("**{title}**\n{body}")));
            // Alert text must never ping users, roles, or @everyone.
            let mut mentions = Map::new();
            mentions.insert("parse".to_owned(), Value::Array(Vec::new()));
            set("allowed_mentions", Value::Object(mentions));
        }
        WebhookChannelKind::Slack => {
            set("text", Value::from(format!("*{title}*\n{body}")));
        }
        WebhookChannelKind::Ntfy => {
            set("topic", Value::from(target.ntfy_topic.clone()));
            set("title", Value::from(title.as_str()));
            set("message", Value::from(body.as_str()));
            set("priority", Value::from(ntfy));
            set("tags", Value::from(vec!["whiter-ve", "alert"]));
        }
        WebhookChannelKind::Gotify => {
            set("title", Value::from(title.as_str()));
            set("message", Value::from(body.as_str()));
            set("priority", Value::from(gotify));
        }
    }
    Value::Object(map)
}

/// Queues messages for a background task that delivers them to all configured targets.
pub struct WebhookDispatcher {
    /// `None` when no targets are configured.
    queue: Option<mpsc::Sender<WebhookMessage>>,
    failures: Arc<AtomicU64>,
}

impl WebhookDispatcher {
    /// Validates the targets and starts the delivery task, which needs a Tokio runtime unless
    /// `targets` is empty.
    pub fn new(targets: Vec<WebhookTarget>) -> Result<Self, ApiError> {
        let failures = Arc::new(AtomicU64::new(0));
        if targets.is_empty() {
            return Ok(Self {
                queue: None,
                failures,
            });
        }
        for target in &targets {
            target.validate()?;
        }
        let http = reqwest::Client::builder()
            .use_rustls_tls()
            .https_only(true)
            // A proxy would resolve and connect on our behalf, bypassing the address check.
            .no_proxy()
            .redirect(redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .dns_resolver(Arc::new(PublicOnlyResolver))
            .build()
            .map_err(|err| ApiError::Internal(format!("failed to build webhook client: {err}")))?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|err| {
            ApiError::Internal(format!("webhook delivery needs a Tokio runtime: {err}"))
        })?;
        let (queue, messages) = mpsc::channel(QUEUE_CAPACITY);
        runtime.spawn(deliver_queued(
            http,
            targets,
            messages,
            Arc::clone(&failures),
        ));
        Ok(Self {
            queue: Some(queue),
            failures,
        })
    }

    /// Queues a message without waiting. If delivery cannot keep up, it is dropped and counted
    /// as a failure.
    pub fn dispatch(&self, cluster: &str, what: &NoticeKind) {
        if let Some(queue) = &self.queue
            && queue.try_send(WebhookMessage::new(cluster, what)).is_err()
        {
            self.failures.fetch_add(1, Ordering::Relaxed);
            warn!(%what, "webhook queue is full, message dropped");
        }
    }

    /// Number of deliveries that failed or were dropped since startup.
    pub fn failure_count(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }
}

async fn deliver_queued(
    http: reqwest::Client,
    targets: Vec<WebhookTarget>,
    mut messages: mpsc::Receiver<WebhookMessage>,
    failures: Arc<AtomicU64>,
) {
    while let Some(message) = messages.recv().await {
        for target in &targets {
            if let Err(err) = deliver(&http, target, &message).await {
                failures.fetch_add(1, Ordering::Relaxed);
                warn!(
                    webhook = %target.name,
                    // The URL may contain a credential.
                    error = %err.without_url(),
                    "failed to deliver a webhook"
                );
            }
        }
    }
}

async fn deliver(
    http: &reqwest::Client,
    target: &WebhookTarget,
    message: &WebhookMessage,
) -> Result<(), reqwest::Error> {
    let mut request = http
        .post(&target.url)
        .json(&format_webhook_payload(target, message));
    if let Some(token) = &target.bearer_token {
        request = request.bearer_auth(token);
    }
    request.send().await?.error_for_status()?;
    Ok(())
}

/// Resolves names like the system resolver, but only returns public addresses.
struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let public: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| is_public_ip(addr.ip()))
                .collect();
            if public.is_empty() {
                return Err("webhook host has no public address".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            // Only 2000::/3 is global unicast. Within it, exclude 2001::/23 (Teredo and other
            // protocol assignments), 2001:db8::/32 (documentation), and 2002::/16 (6to4, which
            // embeds an arbitrary IPv4 address).
            segments[0] & 0xe000 == 0x2000
                && !(segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8))
                && segments[0] != 0x2002
        }
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        // 100.64.0.0/10: carrier-grade NAT, also used by Tailscale.
        || (a == 100 && b & 0xc0 == 64)
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && b & 0xfe == 18)
        // Multicast, reserved, and broadcast.
        || a >= 224)
}

#[cfg(test)]
mod tests {
    use whiter_core::AlertMetric;

    use super::*;

    fn notice() -> NoticeKind {
        NoticeKind::Alert {
            node: "pve-01".to_owned(),
            metric: AlertMetric::CpuPct,
            value: 92.5,
            threshold: 85.0,
        }
    }

    fn target(kind: WebhookChannelKind, url: &str) -> WebhookTarget {
        WebhookTarget {
            name: "test".to_owned(),
            kind,
            url: url.to_owned(),
            bearer_token: Some("bearer-secret".to_owned()),
            telegram_chat_id: Some("-100123".to_owned()),
            ntfy_topic: Some("whiter-alerts".to_owned()),
        }
    }

    #[test]
    fn formats_all_webhook_channel_payloads() {
        let message = WebhookMessage::new("home", &notice());
        let payload = |kind| format_webhook_payload(&target(kind, "https://example.com"), &message);

        let tg = payload(WebhookChannelKind::Telegram);
        assert!(tg.get("text").is_some());
        assert_eq!(tg.get("chat_id").and_then(Value::as_str), Some("-100123"));

        let discord = payload(WebhookChannelKind::Discord);
        assert!(discord.get("content").is_some());
        assert_eq!(
            discord
                .get("allowed_mentions")
                .and_then(|mentions| mentions.get("parse")),
            Some(&Value::Array(Vec::new()))
        );

        let slack = payload(WebhookChannelKind::Slack);
        assert!(slack.get("text").is_some());

        let ntfy = payload(WebhookChannelKind::Ntfy);
        assert_eq!(
            ntfy.get("topic").and_then(Value::as_str),
            Some("whiter-alerts")
        );
        assert!(ntfy.get("title").is_some());
        assert!(ntfy.get("message").is_some());

        let gotify = payload(WebhookChannelKind::Gotify);
        assert!(gotify.get("priority").is_some());
    }

    #[test]
    fn rejects_insecure_internal_and_incomplete_targets() {
        let slack = |url| target(WebhookChannelKind::Slack, url);
        assert!(slack("https://hooks.example.com/x").validate().is_ok());
        assert!(slack("https://93.184.215.14/x").validate().is_ok());
        for url in [
            "http://hooks.example.com/x",
            "https://127.0.0.1/x",
            "https://2130706433/x",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/x",
            "https://[::ffff:10.0.0.1]/x",
            "not a url",
        ] {
            assert!(slack(url).validate().is_err(), "{url}");
        }

        let mut ntfy = target(WebhookChannelKind::Ntfy, "https://ntfy.sh");
        ntfy.ntfy_topic = None;
        assert!(ntfy.validate().is_err());
        assert!(!format!("{:?}", slack("https://hooks.example.com/tok")).contains("tok"));
    }

    #[test]
    fn classifies_public_addresses() -> Result<(), std::net::AddrParseError> {
        for public in ["1.1.1.1", "100.128.0.1", "198.20.0.1", "2606:4700::1111"] {
            assert!(is_public_ip(public.parse()?), "{public}");
        }
        for internal in [
            "0.0.0.0",
            "10.1.2.3",
            "100.100.100.100",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "fc00::1",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public_ip(internal.parse()?), "{internal}");
        }
        Ok(())
    }

    #[test]
    fn names_resolving_to_loopback_are_blocked_and_counted()
    -> Result<(), Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let resolved = PublicOnlyResolver.resolve("localhost".parse()?).await;
            assert!(resolved.is_err());

            let dispatcher = WebhookDispatcher::new(vec![target(
                WebhookChannelKind::Slack,
                "https://localhost:9/x",
            )])?;
            dispatcher.dispatch("home", &notice());
            for _ in 0..200 {
                if dispatcher.failure_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert_eq!(dispatcher.failure_count(), 1);
            Ok(())
        })
    }
}
