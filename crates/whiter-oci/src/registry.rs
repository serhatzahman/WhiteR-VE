//! Asks registries which content a tag stands for now, without downloading anything.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::{ACCEPT, WWW_AUTHENTICATE};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde::Deserialize;
use whiter_core::{CoreError, CoreResult};
use zeroize::Zeroizing;

use crate::image::ImageRef;

const TIMEOUT: Duration = Duration::from_secs(20);
const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";
const MAX_TOKEN_BYTES: usize = 64 * 1024;

/// Account at a registry.
pub struct Account<'a> {
    pub username: &'a str,
    pub password: &'a str,
}

pub struct RegistryClient {
    http: reqwest::Client,
}

fn failed(registry: &str, what: impl std::fmt::Display) -> CoreError {
    CoreError::Unavailable(format!("the registry {registry} did not answer: {what}"))
}

/// Registries on this host do without encryption, which only tests use.
fn base(registry: &str) -> String {
    match registry {
        "docker.io" => "https://registry-1.docker.io".to_owned(),
        local if local.starts_with("127.0.0.1:") => format!("http://{local}"),
        other => format!("https://{other}"),
    }
}

impl RegistryClient {
    pub fn new() -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .user_agent("whiter-ve")
            .timeout(TIMEOUT)
            .build()
            .map_err(|err| CoreError::Unavailable(format!("no web client: {err}")))?;
        Ok(Self { http })
    }

    /// Digest of what the tag of an image stands for. `None` for images that are chosen by their
    /// digest, which never change.
    pub async fn digest(
        &self,
        image: &ImageRef,
        account: Option<Account<'_>>,
    ) -> CoreResult<Option<String>> {
        let Some(tag) = image.tag() else {
            return Ok(None);
        };
        let registry = image.registry();
        let url = format!(
            "{}/v2/{}/manifests/{tag}",
            base(registry),
            image.repository()
        );
        let ask = || {
            let request = self.http.request(Method::HEAD, &url);
            request.header(ACCEPT, MANIFESTS)
        };
        let mut answer = send(registry, ask()).await?;
        if answer.status() == StatusCode::UNAUTHORIZED {
            let challenge = answer.headers().get(WWW_AUTHENTICATE);
            let challenge = challenge.and_then(|value| value.to_str().ok());
            let challenge = challenge.unwrap_or_default().to_owned();
            let request = match (Bearer::parse(&challenge), account) {
                (Some(bearer), account) => {
                    let token = self.token(registry, &bearer, account).await?;
                    ask().bearer_auth(token.as_str())
                }
                (None, Some(account)) => ask().basic_auth(account.username, Some(account.password)),
                (None, None) => return Err(failed(registry, "it asks for a password")),
            };
            answer = send(registry, request).await?;
        }
        if !answer.status().is_success() {
            return Err(failed(registry, answer.status()));
        }
        let digest = answer.headers().get("docker-content-digest");
        let digest = digest.and_then(|digest| digest.to_str().ok());
        digest
            .map(|digest| Some(digest.to_owned()))
            .ok_or_else(|| failed(registry, "the digest is missing"))
    }

    async fn token(
        &self,
        registry: &str,
        bearer: &Bearer,
        account: Option<Account<'_>>,
    ) -> CoreResult<Zeroizing<String>> {
        let mut request = self.http.get(bearer.realm.clone()).query(&bearer.query);
        if let Some(account) = account {
            request = request.basic_auth(account.username, Some(account.password));
        }
        let mut answer = send(registry, request).await?;
        if !answer.status().is_success() {
            return Err(failed(registry, answer.status()));
        }
        let mut content = Zeroizing::new(Vec::new());
        while let Some(part) = answer
            .chunk()
            .await
            .map_err(|err| failed(registry, err.without_url()))?
        {
            content.extend_from_slice(&part);
            if content.len() > MAX_TOKEN_BYTES {
                return Err(failed(registry, "its answer is too long"));
            }
        }
        token_in(&content).ok_or_else(|| failed(registry, "there is no token"))
    }
}

/// The token in the answer of a token service. Docker Hub sends it under both names at once.
fn token_in(content: &[u8]) -> Option<Zeroizing<String>> {
    #[derive(Deserialize)]
    struct Answer {
        token: Option<Zeroizing<String>>,
        access_token: Option<Zeroizing<String>>,
    }
    let answer: Answer = serde_json::from_slice(content).ok()?;
    answer.token.or(answer.access_token)
}

async fn send(registry: &str, request: RequestBuilder) -> CoreResult<Response> {
    let answer = request.send().await;
    answer.map_err(|err| failed(registry, err.without_url()))
}

/// Where to get a token, from the answer to a request without one.
#[derive(Debug, PartialEq)]
struct Bearer {
    realm: Url,
    query: BTreeMap<String, String>,
}

impl Bearer {
    /// Reads `Bearer realm="https://...",service="...",scope="..."`.
    fn parse(challenge: &str) -> Option<Self> {
        let (scheme, mut rest) = challenge.trim().split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let mut query = BTreeMap::new();
        while let Some((name, after)) = rest.split_once("=\"") {
            let (value, after) = after.split_once('"')?;
            let name = name.trim_matches([',', ' ']).to_ascii_lowercase();
            query.insert(name, value.to_owned());
            rest = after;
        }
        let realm = Url::parse(&query.remove("realm")?).ok()?;
        // The password goes there.
        let is_safe = realm.scheme() == "https" || realm.host_str() == Some("127.0.0.1");
        query.retain(|name, _| matches!(name.as_str(), "service" | "scope"));
        is_safe.then_some(Self { realm, query })
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Answers like a registry that wants a token, and returns the first line and the account or
    /// token of every request.
    async fn serve(listener: TcpListener, requests: usize) -> std::io::Result<Vec<String>> {
        let address = listener.local_addr()?;
        let mut seen = Vec::new();
        for _ in 0..requests {
            let (mut stream, _) = listener.accept().await?;
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await?);
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let account = request.lines().find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("authorization").then_some(value)
            });
            let first = request.lines().next().unwrap_or_default();
            seen.push(format!("{first} {}", account.unwrap_or("-")));
            let answer = if first.starts_with("GET /token") {
                "200 OK\r\ncontent-length: 15\r\n\r\n{\"token\":\"abc\"}".to_owned()
            } else if account == Some("Bearer abc") {
                "200 OK\r\ndocker-content-digest: sha256:12\r\n\r\n".to_owned()
            } else {
                format!(
                    "401 Unauthorized\r\nwww-authenticate: Bearer realm=\"http://{address}/token\",\
                     service=\"r\",scope=\"repository:a/b:pull\"\r\ncontent-length: 0\r\n\r\n"
                )
            };
            let answer = format!(
                "HTTP/1.1 {}",
                answer.replacen("\r\n", "\r\nconnection: close\r\n", 1)
            );
            stream.write_all(answer.as_bytes()).await?;
            stream.shutdown().await?;
        }
        Ok(seen)
    }

    #[test]
    fn the_digest_of_a_tag_is_asked_for_with_a_token() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let image = ImageRef::parse(&format!("{}/a/b:1", listener.local_addr()?))?;
            let server = tokio::spawn(serve(listener, 3));
            let client = RegistryClient::new()?;
            let account = Account {
                username: "u",
                password: "p",
            };
            let digest = client.digest(&image, Some(account)).await?;
            assert_eq!(digest.as_deref(), Some("sha256:12"));
            let seen = server.await??;
            let expected = [
                "HEAD /v2/a/b/manifests/1 HTTP/1.1 -",
                "GET /token?scope=repository%3Aa%2Fb%3Apull&service=r HTTP/1.1 Basic dTpw",
                "HEAD /v2/a/b/manifests/1 HTTP/1.1 Bearer abc",
            ];
            assert_eq!(seen, expected);
            let pinned = ImageRef::parse(&format!("a@sha256:{}", "ab".repeat(32)))?;
            assert_eq!(client.digest(&pinned, None).await?, None);
            Ok(())
        })
    }

    #[test]
    fn tokens_are_found_under_both_names() {
        let token = |content: &[u8]| token_in(content).map(|token| token.as_str().to_owned());
        let twice = br#"{"token":"abc","access_token":"abc","expires_in":300}"#;
        assert_eq!(token(twice).as_deref(), Some("abc"));
        assert_eq!(token(br#"{"token":"x"}"#).as_deref(), Some("x"));
        assert_eq!(token(br#"{"access_token":"y"}"#).as_deref(), Some("y"));
        assert_eq!(token(br#"{"expires_in":300}"#), None);
        assert_eq!(token(b"no"), None);
    }

    #[test]
    fn passwords_only_go_to_safe_places() {
        assert!(Bearer::parse("Bearer realm=\"https://a.io/t\",service=\"s\"").is_some());
        for bad in [
            "Bearer realm=\"http://a.io/t\"",
            "Bearer service=\"s\"",
            "Basic realm=\"x\"",
            "Bearer realm=\"https://a.io",
            "",
        ] {
            assert_eq!(Bearer::parse(bad), None, "{bad}");
        }
    }
}
