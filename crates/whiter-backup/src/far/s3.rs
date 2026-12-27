//! Object storage that speaks the language of Amazon S3.

use std::fmt::Write as _;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use md5::Md5;
use reqwest::{Method, StatusCode, Url};
use roxmltree::{Document, Node};
use sha2::{Digest as _, Sha256};
use whiter_client::{is_pin_mismatch, pinned_tls_config};
use whiter_core::{CoreError, CoreResult};
use zeroize::Zeroizing;

use super::place::{invalid, parse_endpoint, region_of};
use super::{Far, FarAccess, FarPlace, Trouble, persist};
use crate::folder::{Found, join};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Several chunks at once can take this long over a slow line.
const TIMEOUT: Duration = Duration::from_secs(600);

pub(super) struct S3 {
    http: reqwest::Client,
    base: Url,
    region: String,
    bucket: String,
    /// Without slashes at its ends.
    prefix: String,
    access_key: String,
    secret_key: Zeroizing<String>,
    address: String,
}

/// Everything about a request that is signed.
struct Request<'a> {
    method: &'a Method,
    host: &'a str,
    path: &'a str,
    /// In alphabetical order.
    query: &'a [(&'a str, &'a str)],
    /// In alphabetical order, in lower case, without `host` and the names that begin with `x-amz`.
    headers: &'a [(&'a str, String)],
    content_sha256: &'a str,
    time: DateTime<Utc>,
}

/// The encoding that is part of the signature.
fn encoded(text: &str, is_path: bool) -> String {
    let mut result = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) || (is_path && byte == b'/') {
            result.push(char::from(byte));
        } else {
            let _ = write!(result, "%{byte:02X}");
        }
    }
    result
}

fn query_text(query: &[(&str, &str)]) -> String {
    let pairs = query.iter().map(|(name, value)| {
        let (name, value) = (encoded(name, false), encoded(value, false));
        format!("{name}={value}")
    });
    pairs.collect::<Vec<_>>().join("&")
}

fn keyed_hash(key: &[u8], content: &str) -> CoreResult<[u8; 32]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key)
        .map_err(|_| CoreError::Crypto("the secret key cannot be used".to_owned()))?;
    mac.update(content.as_bytes());
    Ok(mac.finalize().into_bytes().into())
}

/// The value of the `Authorization` header, version 4.
fn signature(
    request: &Request<'_>,
    region: &str,
    access_key: &str,
    secret_key: &str,
) -> CoreResult<String> {
    let time = request.time.format("%Y%m%dT%H%M%SZ").to_string();
    let date = request.time.format("%Y%m%d").to_string();
    let mut headers: Vec<(&str, &str)> = vec![
        ("host", request.host),
        ("x-amz-content-sha256", request.content_sha256),
        ("x-amz-date", &time),
    ];
    let others = request.headers.iter();
    headers.extend(others.map(|(name, value)| (*name, value.as_str())));
    headers.sort_unstable();
    let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
    let names = names.join(";");
    let mut lines = String::new();
    for (name, value) in &headers {
        let _ = writeln!(lines, "{name}:{value}");
    }
    let canonical = format!(
        "{}\n{}\n{}\n{lines}\n{names}\n{}",
        request.method,
        encoded(request.path, true),
        query_text(request.query),
        request.content_sha256
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let canonical = hex::encode(Sha256::digest(canonical.as_bytes()));
    let to_sign = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{canonical}");
    let first = Zeroizing::new(format!("AWS4{secret_key}"));
    let mut key = Zeroizing::new(keyed_hash(first.as_bytes(), &date)?);
    for part in [region, "s3", "aws4_request"] {
        *key = keyed_hash(key.as_ref(), part)?;
    }
    let signature = hex::encode(keyed_hash(key.as_ref(), &to_sign)?);
    Ok(format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{scope},SignedHeaders={names},Signature={signature}"
    ))
}

fn child<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    let mut children = node.children();
    children
        .find(|child| child.tag_name().name() == name)
        .map(|child| child.text().unwrap_or_default())
}

fn unreadable(what: &str) -> CoreError {
    CoreError::Unavailable(format!(
        "the storage has sent an unreadable {what}, the endpoint may be wrong"
    ))
}

/// One page of a list.
#[derive(Debug, Default, PartialEq, Eq)]
struct Page {
    files: Vec<Found>,
    folders: Vec<String>,
    next: Option<String>,
}

fn parse_page(text: &str) -> CoreResult<Page> {
    let document = Document::parse(text).map_err(|_| unreadable("list"))?;
    let root = document.root_element();
    if root.tag_name().name() != "ListBucketResult" {
        return Err(unreadable("list"));
    }
    let mut page = Page::default();
    for node in root.children().filter(Node::is_element) {
        match node.tag_name().name() {
            "Contents" => {
                let key = child(node, "Key").ok_or_else(|| unreadable("list"))?;
                let modified = child(node, "LastModified").unwrap_or_default();
                let modified = DateTime::parse_from_rfc3339(modified);
                page.files.push(Found {
                    path: key.to_owned(),
                    bytes: child(node, "Size")
                        .and_then(|size| size.parse().ok())
                        .unwrap_or(0),
                    modified: modified.map_or(0, |time| time.timestamp_millis()),
                });
            }
            "CommonPrefixes" => {
                page.folders
                    .extend(child(node, "Prefix").map(str::to_owned));
            }
            _ => {}
        }
    }
    if child(root, "IsTruncated") == Some("true") {
        let next = child(root, "NextContinuationToken").ok_or_else(|| unreadable("list"))?;
        page.next = Some(next.to_owned());
    }
    Ok(page)
}

/// Code and message of a refusal.
fn parse_error(text: &str) -> (String, String) {
    let document = Document::parse(text).ok();
    let root = document.as_ref().map(Document::root_element);
    let part = |name| {
        let text = root.and_then(|root| child(root, name)).unwrap_or_default();
        text.chars().take(300).collect::<String>()
    };
    (part("Code"), part("Message"))
}

fn explain(status: StatusCode, text: &str, bucket: &str) -> CoreError {
    let (code, message) = parse_error(text);
    let reason = match code.as_str() {
        "NoSuchBucket" => {
            return CoreError::NotFound(format!("there is no bucket called '{bucket}'"));
        }
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" => {
            return CoreError::Validation(
                "the storage does not accept the access key or the secret key".to_owned(),
            );
        }
        "AccessDenied" => {
            return CoreError::Forbidden(format!(
                "the access key may not list, read, write, and delete in the bucket '{bucket}'"
            ));
        }
        "RequestTimeTooSkewed" => "the clock of this host is wrong".to_owned(),
        "AuthorizationHeaderMalformed" | "PermanentRedirect" => {
            format!("the region or the endpoint is wrong: {message}")
        }
        _ if message.is_empty() => status.to_string(),
        _ => message,
    };
    CoreError::Unavailable(format!("the storage has refused: {reason}"))
}

impl S3 {
    pub(super) fn new(place: &FarPlace, access: &FarAccess) -> CoreResult<Self> {
        let FarPlace::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            tls_sha256_pin,
        } = place
        else {
            return Err(invalid("this is not object storage"));
        };
        let missing = || invalid("an access key and a secret key are needed");
        let is_plain = |key: &str| !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic());
        let access_key = access.access_key.as_deref().map(str::trim);
        let access_key = access_key.filter(|key| is_plain(key)).ok_or_else(missing)?;
        let secret_key = access.secret_key.as_ref().map(|key| key.trim());
        let secret_key = secret_key.filter(|key| is_plain(key)).ok_or_else(missing)?;
        let base = parse_endpoint(endpoint)?;
        let mut builder = reqwest::Client::builder()
            // Requests are signed for one host.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT);
        if let Some(pin) = tls_sha256_pin {
            let tls = pinned_tls_config(pin).map_err(|err| invalid(&err.to_string()))?;
            builder = builder.use_preconfigured_tls(tls);
        }
        let http = builder
            .build()
            .map_err(|err| CoreError::Storage(format!("failed to set up TLS: {err}")))?;
        Ok(Self {
            http,
            region: region.clone().unwrap_or_else(|| region_of(&base)),
            base,
            bucket: bucket.clone(),
            prefix: prefix.trim_matches('/').to_owned(),
            access_key: access_key.to_owned(),
            secret_key: Zeroizing::new(secret_key.to_owned()),
            address: place.address(),
        })
    }

    fn key(&self, path: &str) -> String {
        join(&self.prefix, path)
    }

    /// With a slash at the end, unless it is the whole bucket.
    fn folder_key(&self, dir: &str) -> String {
        match self.key(dir) {
            key if key.is_empty() => key,
            key => format!("{key}/"),
        }
    }

    /// `None` if there is no such object.
    async fn try_once(
        &self,
        method: &Method,
        key: &str,
        query: &[(&str, &str)],
        (first, content): (Option<usize>, Option<&[u8]>),
    ) -> Result<Option<Vec<u8>>, Trouble> {
        let mut headers = Vec::new();
        if let Some(content) = content {
            // Buckets that keep every version for some time insist on it.
            headers.push(("content-md5", STANDARD.encode(Md5::digest(content))));
        }
        if let Some(first) = first {
            headers.push(("range", format!("bytes=0-{}", first.saturating_sub(1))));
        }
        let content_sha256 = hex::encode(Sha256::digest(content.unwrap_or_default()));
        let path = format!("/{}", join(&self.bucket, key));
        let host = self.base.host_str().unwrap_or_default();
        let host = match self.base.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let time = Utc::now();
        let signed = Request {
            method,
            host: &host,
            path: &path,
            query,
            headers: &headers,
            content_sha256: &content_sha256,
            time,
        };
        let authorization = signature(&signed, &self.region, &self.access_key, &self.secret_key)
            .map_err(Trouble::Lasting)?;
        let mut url = self.base.clone();
        url.set_path(&encoded(&path, true));
        if !query.is_empty() {
            url.set_query(Some(&query_text(query)));
        }
        let mut request = self
            .http
            .request(method.clone(), url)
            .header("x-amz-content-sha256", &content_sha256)
            .header("x-amz-date", time.format("%Y%m%dT%H%M%SZ").to_string())
            .header("authorization", authorization);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(content) = content {
            request = request.body(content.to_vec());
        }
        let failed = |err: reqwest::Error| {
            if is_pin_mismatch(&err) {
                return Trouble::Lasting(CoreError::Validation(
                    "the storage has another certificate than expected".to_owned(),
                ));
            }
            // The address in the message would not help anybody.
            let mut reason = err.without_url().to_string();
            reason.truncate(300);
            Trouble::Passing(CoreError::Unavailable(format!(
                "the storage at {host} cannot be reached: {reason}"
            )))
        };
        let answer = request.send().await.map_err(failed)?;
        let status = answer.status();
        let content = answer.bytes().await.map_err(failed)?;
        if status.is_success() {
            return Ok(Some(content.to_vec()));
        }
        // An empty object does not have a first byte.
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(Some(Vec::new()));
        }
        let text = String::from_utf8_lossy(&content);
        if status == StatusCode::NOT_FOUND && parse_error(&text).0 != "NoSuchBucket" {
            return Ok(None);
        }
        let err = explain(status, &text, &self.bucket);
        let is_passing = status.is_server_error()
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::REQUEST_TIMEOUT;
        Err(if is_passing {
            Trouble::Passing(err)
        } else {
            Trouble::Lasting(err)
        })
    }

    async fn call(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        about: (Option<usize>, Option<&[u8]>),
    ) -> CoreResult<Option<Vec<u8>>> {
        persist(|| self.try_once(&method, key, query, about)).await
    }

    /// With paths relative to `dir`.
    async fn list(&self, dir: &str, is_deep: bool) -> CoreResult<Page> {
        let prefix = self.folder_key(dir);
        let mut all = Page::default();
        let mut next: Option<String> = None;
        loop {
            let mut query = Vec::new();
            if let Some(next) = &next {
                query.push(("continuation-token", next.as_str()));
            }
            if !is_deep {
                query.push(("delimiter", "/"));
            }
            query.push(("list-type", "2"));
            query.push(("prefix", &prefix));
            let answer = self.call(Method::GET, "", &query, (None, None)).await?;
            let answer = String::from_utf8(answer.unwrap_or_default());
            let page = parse_page(&answer.map_err(|_| unreadable("list"))?)?;
            all.files.extend(page.files);
            all.folders.extend(page.folders);
            if page.next.is_none() || page.next == next {
                break;
            }
            next = page.next;
        }
        for file in &mut all.files {
            file.path = file.path.strip_prefix(&prefix).unwrap_or("").to_owned();
        }
        // Some tools store an empty object for the folder itself.
        all.files.retain(|file| !file.path.is_empty());
        for folder in &mut all.folders {
            let name = folder.strip_prefix(&prefix).unwrap_or("");
            *folder = name.trim_end_matches('/').to_owned();
        }
        all.folders.retain(|name| !name.is_empty());
        Ok(all)
    }
}

#[async_trait]
impl Far for S3 {
    fn address(&self) -> String {
        self.address.clone()
    }

    async fn prepare(&self) -> CoreResult<()> {
        Ok(())
    }

    async fn names(&self, dir: &str) -> CoreResult<Vec<String>> {
        let page = self.list(dir, false).await?;
        let files = page.files.into_iter().map(|file| file.path);
        Ok(files.chain(page.folders).collect())
    }

    async fn tree(&self, dir: &str) -> CoreResult<Vec<Found>> {
        Ok(self.list(dir, true).await?.files)
    }

    async fn read(&self, path: &str, first: Option<usize>) -> CoreResult<Option<Vec<u8>>> {
        self.call(Method::GET, &self.key(path), &[], (first, None))
            .await
    }

    async fn write(&self, path: &str, content: Vec<u8>) -> CoreResult<()> {
        let about = (None, Some(content.as_slice()));
        self.call(Method::PUT, &self.key(path), &[], about)
            .await?
            .map(|_| ())
            .ok_or_else(|| CoreError::Storage("the storage has not kept a file".to_owned()))
    }

    async fn remove(&self, path: &str) -> CoreResult<()> {
        self.call(Method::DELETE, &self.key(path), &[], (None, None))
            .await
            .map(|_| ())
    }

    /// There are no folders, only names with slashes.
    async fn remove_dir(&self, _dir: &str) -> CoreResult<()> {
        Ok(())
    }

    async fn space(&self) -> Option<(u64, u64)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Examples from the documentation of Amazon.
    #[test]
    fn requests_are_signed_as_documented() -> TestResult {
        let time = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z")?.to_utc();
        let nothing = hex::encode(Sha256::digest(b""));
        let sign = |path: &str, query: &[(&str, &str)], headers: &[(&str, String)]| {
            let request = Request {
                method: &Method::GET,
                host: "examplebucket.s3.amazonaws.com",
                path,
                query,
                headers,
                content_sha256: &nothing,
                time,
            };
            let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
            signature(&request, "us-east-1", "AKIAIOSFODNN7EXAMPLE", secret)
        };
        assert_eq!(
            sign("/test.txt", &[], &[("range", "bytes=0-9".to_owned())])?,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        let list = sign("/", &[("max-keys", "2"), ("prefix", "J")], &[])?;
        assert!(
            list.ends_with("34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"),
            "{list}"
        );
        assert_eq!(encoded("a b/ç+=~", false), "a%20b%2F%C3%A7%2B%3D~");
        assert_eq!(encoded("a/b", true), "a/b");
        Ok(())
    }

    #[test]
    fn lists_and_refusals_are_understood() -> TestResult {
        let page = parse_page(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
             <IsTruncated>true</IsTruncated>\
             <NextContinuationToken>1ueGc/+=</NextContinuationToken>\
             <Contents><Key>a/b&amp;c</Key><LastModified>2027-01-01T00:00:01.500Z</LastModified>\
             <Size>42</Size></Contents>\
             <CommonPrefixes><Prefix>a/d/</Prefix></CommonPrefixes>\
             </ListBucketResult>",
        )?;
        assert_eq!(page.files.len(), 1);
        assert_eq!(page.files[0].path, "a/b&c");
        assert_eq!(page.files[0].bytes, 42);
        assert_eq!(page.files[0].modified % 60_000, 1500);
        assert_eq!(page.folders, ["a/d/"]);
        assert_eq!(page.next.as_deref(), Some("1ueGc/+="));
        assert!(parse_page("<html/>").is_err());
        assert!(parse_page("nothing").is_err());

        let refusal = "<Error><Code>NoSuchBucket</Code><Message>no</Message></Error>";
        let err = explain(StatusCode::NOT_FOUND, refusal, "mine");
        assert!(matches!(err, CoreError::NotFound(text) if text.contains("'mine'")));
        let err = explain(StatusCode::BAD_GATEWAY, "<html>", "mine");
        assert!(err.to_string().contains("502"));
        Ok(())
    }
}
