//! Names of container images.

use std::fmt;

use whiter_core::{CoreError, CoreResult, validate_registry};

const DEFAULT_REGISTRY: &str = "docker.io";
const MAX_LENGTH: usize = 255;

/// Reference with registry and tag or digest, so that it means the same on every host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ImageRef {
    registry: String,
    repository: String,
    /// Including the leading `:` or `@`.
    version: String,
}

impl ImageRef {
    /// Reads a name the way Docker does: `nginx` is `docker.io/library/nginx:latest`.
    pub fn parse(text: &str) -> CoreResult<Self> {
        let invalid = |reason: &str| {
            CoreError::Validation(format!("'{text}' is not a valid image name: {reason}"))
        };
        if text.len() > MAX_LENGTH {
            return Err(invalid("it is too long"));
        }
        let (name, digest) = match text.split_once('@') {
            Some((name, digest)) => (name, Some(digest)),
            None => (text, None),
        };
        // A colon before the last slash belongs to the port of the registry.
        let (name, tag) = match name.rsplit_once(':') {
            Some((name, tag)) if !tag.contains('/') => (name, Some(tag)),
            _ => (name, None),
        };
        let (registry, repository) = match name.split_once('/') {
            Some((first, rest)) if first.contains(['.', ':']) || first == "localhost" => {
                (first, rest.to_owned())
            }
            Some(_) => (DEFAULT_REGISTRY, name.to_owned()),
            None => (DEFAULT_REGISTRY, format!("library/{name}")),
        };
        // An old name of the same registry.
        let registry = if registry == "index.docker.io" {
            DEFAULT_REGISTRY
        } else {
            registry
        };
        validate_registry(registry)?;
        if !repository.split('/').all(is_path_component) {
            return Err(invalid(
                "it may only contain lowercase letters, digits, and separators",
            ));
        }
        let version = match (digest, tag) {
            (_, Some(tag)) if !is_tag(tag) => return Err(invalid("the tag is malformed")),
            (Some(digest), _) => {
                let hash = digest.strip_prefix("sha256:").unwrap_or_default();
                if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return Err(invalid("the digest must be sha256 with 64 digits"));
                }
                // The digest decides, so the tag next to it carries no information.
                format!("@{digest}")
            }
            (None, tag) => format!(":{}", tag.unwrap_or("latest")),
        };
        Ok(Self {
            registry: registry.to_owned(),
            repository,
            version,
        })
    }

    pub fn registry(&self) -> &str {
        &self.registry
    }

    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// `None` if the image is chosen by its digest.
    pub fn tag(&self) -> Option<&str> {
        self.version.strip_prefix(':')
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}{}", self.registry, self.repository, self.version)
    }
}

fn is_path_component(text: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = text.as_bytes();
    bytes.first().copied().is_some_and(is_word)
        && bytes.last().copied().is_some_and(is_word)
        && bytes
            .iter()
            .all(|b| is_word(*b) || matches!(b, b'.' | b'_' | b'-'))
        && !text.contains("..")
}

fn is_tag(text: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    text.len() <= 128
        && text.bytes().next().is_some_and(is_word)
        && text.bytes().all(|b| is_word(b) || matches!(b, b'.' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_completed_like_docker_does() -> CoreResult<()> {
        let digest = format!("sha256:{}", "ab".repeat(32));
        for (short, full) in [
            ("nginx", "docker.io/library/nginx:latest"),
            ("nginx:1.27", "docker.io/library/nginx:1.27"),
            ("grafana/grafana", "docker.io/grafana/grafana:latest"),
            ("index.docker.io/a/b", "docker.io/a/b:latest"),
            ("ghcr.io/a/b/c:v1", "ghcr.io/a/b/c:v1"),
            ("localhost:5000/x", "localhost:5000/x:latest"),
            (
                &format!("nginx:1@{digest}"),
                &format!("docker.io/library/nginx@{digest}"),
            ),
        ] {
            assert_eq!(ImageRef::parse(short)?.to_string(), full);
            assert_eq!(ImageRef::parse(full)?.to_string(), full);
        }
        Ok(())
    }

    #[test]
    fn malformed_names_are_refused() {
        let long = "a".repeat(300);
        for bad in [
            "",
            "-v",
            "Nginx",
            "a//b",
            "a/../b",
            "a:",
            "a:-x",
            "a b",
            "a@sha256:12",
            "a@md5:x",
            "ghcr.io/",
            "x\n",
            "docker://a",
            &long,
        ] {
            assert!(ImageRef::parse(bad).is_err(), "{bad}");
        }
    }
}
