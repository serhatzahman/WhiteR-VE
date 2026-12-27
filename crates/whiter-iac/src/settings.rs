//! Settings of the cluster that have a name of their own.

use serde_json::Value;
use whiter_client::{ApiRequest, ClientError, Guarded, Method, WhiteRClient};

/// Host that a repository belongs to, if not all of them see it.
const NODE: &str = "node";
/// Login for the place of a repository.
const ACCESS: &str = "access";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SettingKind {
    Quota,
    Network,
    HostProfile,
    BackupRepository,
    BackupPlan,
}

/// One of the settings, wherever it is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SettingRef {
    pub kind: SettingKind,
    pub name: String,
}

impl SettingKind {
    /// In an order in which each one can use those before it.
    pub const ALL: [Self; 5] = [
        Self::Quota,
        Self::Network,
        Self::HostProfile,
        Self::BackupRepository,
        Self::BackupPlan,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quota => "quotas",
            Self::Network => "networks",
            Self::HostProfile => "host_profiles",
            Self::BackupRepository => "backup_repositories",
            Self::BackupPlan => "backup_plans",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    fn path(self) -> &'static [&'static str] {
        match self {
            Self::Quota => &["quotas"],
            Self::Network => &["networks"],
            Self::HostProfile => &["cluster", "host-profiles"],
            Self::BackupRepository => &["backup", "repositories"],
            Self::BackupPlan => &["backup", "plans"],
        }
    }

    /// What can be set. Entries contain more, which only the server knows.
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Quota => &[
                "display_name",
                "max_vcpus",
                "max_memory_mib",
                "max_storage_gib",
                "allowed_vlans",
            ],
            Self::Network => &[
                "project_id",
                "description",
                "segment",
                "vlan_aware",
                "address",
                "nat",
                "dhcp",
                "mtu",
            ],
            Self::HostProfile => &["toml"],
            Self::BackupRepository => &[
                "path",
                "remote",
                ACCESS,
                "shared",
                "retention",
                "protect_days",
                "immutable",
                "removable",
                "recovery_key",
                NODE,
            ],
            Self::BackupPlan => &[
                "repository",
                "calendar",
                "timezone",
                "select",
                "copy_to",
                "test",
                "host_config",
                "enabled",
            ],
        }
    }

    /// Reduces an entry of the server to what can be set.
    pub fn settable(self, entry: &Value) -> Value {
        let known = self.fields().iter();
        known
            .filter_map(|name| Some((*name, entry.get(name)?.clone())))
            .filter(|(_, value)| !value.is_null())
            .collect()
    }

    /// Checks what can be known without the server.
    pub fn validate(self, settings: &Value) -> Result<(), String> {
        let Value::Object(settings) = settings else {
            return Err("expected an object".to_owned());
        };
        let known = self.fields();
        match settings.keys().find(|name| !known.contains(&name.as_str())) {
            Some(name) => Err(format!(
                "there is no setting '{name}', only {}",
                known.join(", ")
            )),
            None => Ok(()),
        }
    }

    /// Field of an entry that holds its name.
    fn name_field(self) -> &'static str {
        match self {
            Self::Quota => "project_id",
            _ => "name",
        }
    }

    pub(crate) async fn read_all(self, client: &WhiteRClient) -> Result<Vec<Value>, ClientError> {
        client.get(self.path()).await
    }

    pub(crate) fn find(self, name: &str, entries: &[Value]) -> Option<Value> {
        let field = self.name_field();
        let mut entries = entries.iter();
        entries
            .find(|entry| entry.get(field).and_then(Value::as_str) == Some(name))
            .cloned()
    }
}

impl std::fmt::Display for SettingRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.kind.as_str(), self.name)
    }
}

impl SettingRef {
    pub async fn read(&self, client: &WhiteRClient) -> Result<Option<Value>, ClientError> {
        let entries = self.kind.read_all(client).await?;
        Ok(self.kind.find(&self.name, &entries))
    }

    /// Returns what the server knows afterwards. A new repository also has a `recovery_key`,
    /// which is never shown again.
    pub async fn put(&self, client: &WhiteRClient, value: &Value) -> Result<Value, ClientError> {
        let mut body = value.clone();
        let Value::Object(fields) = &mut body else {
            let message = format!("the settings of {self} are not an object");
            return Err(ClientError::Profile(message));
        };
        let mut node = None;
        let request = match self.kind {
            SettingKind::Quota => {
                let name = Value::from(self.name.as_str());
                fields.insert(self.kind.name_field().to_owned(), name);
                ApiRequest::new(Method::POST, self.kind.path())
            }
            SettingKind::BackupRepository => {
                // Not part of the settings for the server, but the host that gets them.
                node = fields.remove(NODE);
                ApiRequest::new(Method::PUT, &self.path())
            }
            _ => ApiRequest::new(Method::PUT, &self.path()),
        };
        let node = node.as_ref().and_then(Value::as_str);
        client.call(&request.on(node).body(body)).await
    }

    /// `None` if there is no way to delete it.
    pub(crate) fn deletion(&self) -> Option<Deletion> {
        match self.kind {
            SettingKind::Quota => None,
            SettingKind::BackupRepository => Some(Deletion::Guarded(Box::new(
                Guarded::forget_repository(&self.name),
            ))),
            _ => Some(Deletion::Plain(ApiRequest::new(
                Method::DELETE,
                &self.path(),
            ))),
        }
    }

    fn path(&self) -> Vec<&str> {
        let mut path = self.kind.path().to_vec();
        path.push(&self.name);
        path
    }
}

pub(crate) enum Deletion {
    Plain(ApiRequest),
    Guarded(Box<Guarded>),
}

/// Whether an entry of the server is as wanted. The recovery key of a repository only matters
/// when it is taken over. Neither the key nor the login is ever told by the server.
pub(crate) fn is_settled(wanted: &Value, current: &Value) -> bool {
    let Value::Object(wanted) = wanted else {
        return false;
    };
    let is_told = |name: &str| name != "recovery_key" && name != ACCESS;
    let mut wanted = wanted.iter().filter(|(name, _)| is_told(name));
    wanted.all(|(name, wanted)| is_met(wanted, current.get(name).unwrap_or(&Value::Null)))
}

/// Whether everything in `wanted` is like that in `current`, which may contain more.
pub(crate) fn is_met(wanted: &Value, current: &Value) -> bool {
    match (wanted, current) {
        (Value::Object(wanted), Value::Object(current)) => wanted.iter().all(|(name, wanted)| {
            let current = current.get(name).unwrap_or(&Value::Null);
            is_met(wanted, current)
        }),
        (Value::Array(wanted), Value::Array(current)) => {
            wanted.len() == current.len() && wanted.iter().zip(current).all(|(w, c)| is_met(w, c))
        }
        (Value::Number(wanted), Value::Number(current)) => {
            wanted == current || wanted.as_f64() == current.as_f64()
        }
        _ => wanted == current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_that_the_server_never_tells_are_no_difference() -> Result<(), serde_json::Error> {
        let wanted: Value = serde_json::from_str(
            r#"{"remote": {"kind": "s3", "endpoint": "https://s3.example.com", "bucket": "b"},
                "access": {"access_key": "k", "secret_key": "s"}, "recovery_key": "r"}"#,
        )?;
        let current = |bucket: &str| {
            serde_json::from_str::<Value>(&format!(
                r#"{{"name": "cloud", "path": null, "remote": {{"kind": "s3", "prefix": "",
                    "endpoint": "https://s3.example.com", "bucket": "{bucket}"}}}}"#
            ))
        };
        assert!(SettingKind::BackupRepository.validate(&wanted).is_ok());
        assert!(is_settled(&wanted, &current("b")?));
        assert!(!is_settled(&wanted, &current("other")?));
        Ok(())
    }
}
