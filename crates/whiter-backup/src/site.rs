//! Client for the site that receives the copies.

use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{Method, Response, Url};
use uuid::Uuid;
use whiter_client::{is_pin_mismatch, pinned_tls_config};
use whiter_core::{CoreError, CoreResult};
use zeroize::Zeroizing;

use crate::chunk::Digest;
use crate::point::Point;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The site answers only after it has stored everything.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_REASON: usize = 500;

/// Only addresses that keep the content secret on its way: HTTPS, or the end of a tunnel on this
/// host.
pub fn validate_url(url: &str) -> CoreResult<()> {
    parse_url(url).map(|_| ())
}

fn parse_url(url: &str) -> CoreResult<Url> {
    let invalid = |reason: &str| CoreError::Validation(format!("the address {reason}"));
    let url = Url::parse(url).map_err(|_| invalid("of the site is not valid"))?;
    let is_plain = url.path() == "/"
        && url.query().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    if !is_plain {
        return Err(invalid("must consist of a host and a port only"));
    }
    let is_local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
    if url.scheme() != "https" && !(url.scheme() == "http" && is_local) {
        return Err(invalid("of the site must begin with https://"));
    }
    Ok(url)
}

pub struct SiteClient {
    client: reqwest::Client,
    base: Url,
    token: Zeroizing<String>,
}

impl SiteClient {
    /// `certificate_sha256` is needed unless a public authority has issued the certificate.
    pub fn new(
        url: &str,
        certificate_sha256: Option<&str>,
        token: Zeroizing<String>,
    ) -> CoreResult<Self> {
        let base = parse_url(url)?;
        let mut builder = reqwest::Client::builder()
            // The token must not follow to another host.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(ANSWER_TIMEOUT);
        if let Some(fingerprint) = certificate_sha256 {
            let tls = pinned_tls_config(fingerprint)
                .map_err(|err| CoreError::Validation(err.to_string()))?;
            builder = builder.use_preconfigured_tls(tls);
        }
        let client = builder
            .build()
            .map_err(|err| CoreError::Storage(format!("failed to set up TLS: {err}")))?;
        Ok(Self {
            client,
            base,
            token,
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        kind: &str,
        body: Vec<u8>,
    ) -> CoreResult<Response> {
        let url = self
            .base
            .join(path)
            .map_err(|_| CoreError::Validation("the address is not valid".to_owned()))?;
        let request = self
            .client
            .request(method, url)
            .bearer_auth(self.token.as_str())
            .header(CONTENT_TYPE, kind)
            .body(body);
        let response = request.send().await.map_err(|err| {
            if is_pin_mismatch(&err) {
                return CoreError::Conflict(
                    "the site does not have the expected certificate".to_owned(),
                );
            }
            CoreError::Unavailable(format!("the site cannot be reached: {err}"))
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let reason: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_REASON)
            .collect();
        Err(CoreError::Conflict(format!(
            "the site answered {status}: {reason}"
        )))
    }

    async fn post<T: serde::Serialize>(&self, path: &str, content: &T) -> CoreResult<Response> {
        let body = serde_json::to_vec(content)
            .map_err(|err| CoreError::Storage(format!("failed to encode a request: {err}")))?;
        self.request(Method::POST, path, "application/json", body)
            .await
    }

    /// Checks the address and the token.
    pub async fn check(&self) -> CoreResult<()> {
        self.missing(Uuid::nil(), &[]).await.map(|_| ())
    }

    pub async fn missing(&self, workload: Uuid, digests: &[Digest]) -> CoreResult<Vec<Digest>> {
        let path = format!("/api/v1/replication/inbound/{workload}/missing");
        let answer = self.post(&path, &digests).await?;
        answer
            .json()
            .await
            .map_err(|err| CoreError::Unavailable(format!("the site answers strangely: {err}")))
    }

    pub async fn put_chunk(
        &self,
        workload: Uuid,
        digest: Digest,
        content: Vec<u8>,
    ) -> CoreResult<()> {
        let path = format!("/api/v1/replication/inbound/{workload}/chunks/{digest}");
        self.request(Method::PUT, &path, "application/octet-stream", content)
            .await
            .map(|_| ())
    }

    pub async fn add_point(&self, point: &Point) -> CoreResult<()> {
        let path = format!("/api/v1/replication/inbound/{}/points", point.workload.id);
        self.post(&path, point).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_only_travel_protected() {
        for url in [
            "https://site.example",
            "https://10.0.0.7:8006/",
            "http://127.0.0.1:9000",
        ] {
            assert!(validate_url(url).is_ok(), "{url}");
        }
        for url in [
            "http://site.example",
            "http://localhost.example:80",
            "ftp://127.0.0.1",
            "https://user:secret@site.example",
            "https://site.example/path",
            "site.example",
            "",
        ] {
            assert!(validate_url(url).is_err(), "{url}");
        }
    }
}
