//! Describes where a far repository is, and how to get in.

use std::net::IpAddr;
use std::sync::Arc;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use whiter_core::{CoreError, CoreResult};
use zeroize::Zeroizing;

use super::FarFolder;
use super::s3::S3;
use super::sftp::Sftp;
use crate::folder::Folder;

/// Nothing in here is secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FarPlace {
    /// Amazon S3 or anything that speaks the same language, such as Backblaze B2, Cloudflare R2,
    /// Wasabi, Hetzner Object Storage, and MinIO.
    S3 {
        /// `https://s3.eu-central-1.amazonaws.com`
        endpoint: String,
        /// Read from the endpoint if it is not given.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<String>,
        bucket: String,
        /// Folder in the bucket.
        #[serde(default)]
        prefix: String,
        /// SHA-256 fingerprint of the certificate, for servers with one of their own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls_sha256_pin: Option<String>,
    },
    /// Any server with SSH, such as a NAS or a Hetzner Storage Box.
    Sftp {
        host: String,
        #[serde(default = "ssh_port")]
        port: u16,
        user: String,
        /// Begins in the home directory of the user unless it begins with `/`.
        directory: String,
        /// `SHA256:…`, as [`super::host_key_of`] shows it.
        host_key: String,
    },
}

fn ssh_port() -> u16 {
    22
}

/// How to log in at a [`FarPlace`].
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FarAccess {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<Zeroizing<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Zeroizing<String>>,
    /// In the format of OpenSSH, PEM, or PuTTY.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<Zeroizing<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<Zeroizing<String>>,
}

impl FarAccess {
    pub fn is_empty(&self) -> bool {
        let secrets = [&self.secret_key, &self.password, &self.private_key];
        self.access_key.is_none() && secrets.iter().all(|secret| secret.is_none())
    }
}

pub(super) fn invalid(reason: &str) -> CoreError {
    CoreError::Validation(reason.to_owned())
}

/// Folder names that mean the same everywhere.
fn validate_folder(folder: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-_./".contains(&b);
    let is_valid = folder.len() <= 512
        && folder.bytes().all(is_plain)
        && !folder.contains("//")
        && folder.split('/').all(|part| part != "." && part != "..");
    if is_valid {
        return Ok(());
    }
    Err(invalid(
        "a folder may only contain letters, digits, hyphens, underscores, dots, and slashes",
    ))
}

/// Everything is encrypted before it is sent, but the login and the names are not.
fn is_nearby(host: &str) -> bool {
    match host.trim_matches(['[', ']']).parse() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Err(_) => false,
    }
}

pub(super) fn parse_endpoint(endpoint: &str) -> CoreResult<Url> {
    let url = Url::parse(endpoint.trim()).map_err(|_| {
        invalid("the endpoint has to be an address such as https://s3.eu-central-1.amazonaws.com")
    })?;
    let is_plain = url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    if !is_plain {
        return Err(invalid(
            "the endpoint is the address of the server only, without the bucket",
        ));
    }
    let is_nearby = url.host_str().is_some_and(is_nearby);
    if url.scheme() != "https" && !(url.scheme() == "http" && is_nearby) {
        return Err(invalid(
            "the endpoint has to begin with https://, except in a private network",
        ));
    }
    Ok(url)
}

/// The region is a part of the address with the large providers.
pub(super) fn region_of(endpoint: &Url) -> String {
    let host = endpoint.host_str().unwrap_or_default();
    if host.ends_with(".r2.cloudflarestorage.com") {
        return "auto".to_owned();
    }
    let known = [".amazonaws.com", ".backblazeb2.com", ".wasabisys.com"];
    let region = known.iter().find_map(|domain| {
        let rest = host.strip_suffix(domain)?;
        rest.strip_prefix("s3.")
            .or_else(|| rest.strip_prefix("s3-"))
    });
    region.unwrap_or("us-east-1").to_owned()
}

fn validate_bucket(bucket: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    let is_valid = (3..=63).contains(&bucket.len())
        && bucket.bytes().all(is_plain)
        && !bucket.starts_with('.');
    is_valid
        .then_some(())
        .ok_or_else(|| invalid("this cannot be the name of a bucket"))
}

fn validate_host(host: &str) -> CoreResult<()> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.:".contains(&b);
    let is_valid =
        (1..=253).contains(&host.len()) && !host.starts_with('-') && host.bytes().all(is_plain);
    is_valid
        .then_some(())
        .ok_or_else(|| invalid("the server has to be a name or an address without a port"))
}

impl FarPlace {
    pub fn validate(&self) -> CoreResult<()> {
        match self {
            Self::S3 {
                endpoint,
                region,
                bucket,
                prefix,
                tls_sha256_pin,
            } => {
                let url = parse_endpoint(endpoint)?;
                validate_bucket(bucket)?;
                validate_folder(prefix)?;
                let is_plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
                let is_region = |region: &String| {
                    (1..=64).contains(&region.len()) && region.bytes().all(is_plain)
                };
                if !region.as_ref().is_none_or(is_region) {
                    return Err(invalid("this cannot be the name of a region"));
                }
                if tls_sha256_pin.is_some() && url.scheme() != "https" {
                    return Err(invalid("a fingerprint is only of use with https://"));
                }
                Ok(())
            }
            Self::Sftp {
                host,
                user,
                directory,
                host_key,
                ..
            } => {
                validate_host(host)?;
                validate_folder(directory)?;
                if directory.trim_matches('/').is_empty() {
                    return Err(invalid("a repository needs a directory of its own"));
                }
                if user.is_empty() || user.len() > 128 || user.chars().any(char::is_control) {
                    return Err(invalid("the user is missing"));
                }
                if !host_key.starts_with("SHA256:") {
                    return Err(invalid(
                        "the host key has to be confirmed, it begins with SHA256:",
                    ));
                }
                Ok(())
            }
        }
    }

    /// For people.
    pub fn address(&self) -> String {
        match self {
            Self::S3 { bucket, prefix, .. } => {
                let address = format!("s3://{bucket}/{}", prefix.trim_matches('/'));
                address.trim_end_matches('/').to_owned()
            }
            Self::Sftp {
                host,
                port,
                user,
                directory,
                ..
            } => {
                let host = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                let port = match port {
                    22 => String::new(),
                    port => format!(":{port}"),
                };
                let directory = directory.trim_end_matches('/');
                let start = if directory.starts_with('/') {
                    ""
                } else {
                    "/~/"
                };
                format!("sftp://{user}@{host}{port}{start}{directory}")
            }
        }
    }

    /// Whether the login of one also belongs to the other.
    pub fn has_same_login(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::S3 { endpoint: a, .. }, Self::S3 { endpoint: b, .. }) => a == b,
            (
                Self::Sftp {
                    host, port, user, ..
                },
                Self::Sftp {
                    host: other_host,
                    port: other_port,
                    user: other_user,
                    ..
                },
            ) => (host, port, user) == (other_host, other_port, other_user),
            _ => false,
        }
    }

    /// Does not connect yet. Has to be called within a runtime.
    pub fn open(&self, access: &FarAccess) -> CoreResult<Arc<dyn Folder>> {
        self.validate()?;
        Ok(match self {
            Self::S3 { .. } => Arc::new(FarFolder::new(S3::new(self, access)?)?),
            Self::Sftp { .. } => Arc::new(FarFolder::new(Sftp::new(self, access)?)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn s3(endpoint: &str, bucket: &str, prefix: &str) -> FarPlace {
        FarPlace::S3 {
            endpoint: endpoint.to_owned(),
            region: None,
            bucket: bucket.to_owned(),
            prefix: prefix.to_owned(),
            tls_sha256_pin: None,
        }
    }

    #[test]
    fn places_are_checked() -> TestResult {
        let amazon = "https://s3.eu-central-1.amazonaws.com";
        s3(amazon, "backups", "home/whiter").validate()?;
        s3("http://192.168.1.5:9000", "backups", "").validate()?;
        for (endpoint, bucket, prefix) in [
            ("http://s3.eu-central-1.amazonaws.com", "backups", ""),
            ("http://8.8.8.8", "backups", ""),
            (
                "https://s3.eu-central-1.amazonaws.com/backups",
                "backups",
                "",
            ),
            ("https://key@s3.eu-central-1.amazonaws.com", "backups", ""),
            (amazon, "a", ""),
            (amazon, "back/ups", ""),
            (amazon, "backups", "../other"),
            (amazon, "backups", "with space"),
        ] {
            let place = s3(endpoint, bucket, prefix);
            assert!(place.validate().is_err(), "{place:?}");
        }
        assert_eq!(s3(amazon, "backups", "").address(), "s3://backups");
        assert_eq!(s3(amazon, "backups", "/a/b/").address(), "s3://backups/a/b");

        let sftp = |host: &str, directory: &str, host_key: &str| FarPlace::Sftp {
            host: host.to_owned(),
            port: 23,
            user: "u1".to_owned(),
            directory: directory.to_owned(),
            host_key: host_key.to_owned(),
        };
        let place = sftp("nas.lan", "backups", "SHA256:abc");
        place.validate()?;
        assert_eq!(place.address(), "sftp://u1@nas.lan:23/~/backups");
        assert_eq!(
            sftp("fd00::1", "/srv/b/", "SHA256:abc").address(),
            "sftp://u1@[fd00::1]:23/srv/b"
        );
        assert!(sftp("nas.lan", "/", "SHA256:abc").validate().is_err());
        assert!(sftp("nas.lan", "backups", "").validate().is_err());
        assert!(
            sftp("-oProxyCommand", "backups", "SHA256:abc")
                .validate()
                .is_err()
        );
        assert!(place.has_same_login(&sftp("nas.lan", "other", "SHA256:x")));
        assert!(!place.has_same_login(&s3(amazon, "backups", "")));
        Ok(())
    }

    #[test]
    fn regions_come_from_the_address() -> TestResult {
        for (endpoint, region) in [
            ("https://s3.eu-central-1.amazonaws.com", "eu-central-1"),
            (
                "https://s3.eu-central-003.backblazeb2.com",
                "eu-central-003",
            ),
            ("https://s3.us-west-1.wasabisys.com", "us-west-1"),
            ("https://abc.r2.cloudflarestorage.com", "auto"),
            ("https://minio.example.com:9000", "us-east-1"),
        ] {
            assert_eq!(region_of(&parse_endpoint(endpoint)?), region);
        }
        Ok(())
    }
}
