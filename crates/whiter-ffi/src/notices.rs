//! What a phone tells its owner while nobody is looking at it.

use std::time::Duration;

use serde_json::{Map, Value};
use whiter_client::{ApiRequest, Method, Notices};
use whiter_core::{Notice, NoticeKind, Severity};

use crate::models::Metric;
use crate::{BridgeError, Cluster};

/// As long as the server allows.
const DAYS: u16 = 366;
/// Limit of the server for the name of a token.
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Urgency {
    /// Something is well again.
    Good,
    Warning,
    Critical,
}

/// What has happened, in parts, so that the phone can say it in its language.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum Happening {
    Alert {
        host: String,
        metric: Metric,
        value: f32,
        limit: f32,
    },
    AlertOver {
        host: String,
        metric: Metric,
        value: f32,
    },
    HostLost {
        host: String,
    },
    HostBack {
        host: String,
    },
    DiskFailing {
        host: String,
        device: String,
        model: String,
    },
    StorageLost {
        host: String,
        pool: String,
    },
    StorageBack {
        host: String,
        pool: String,
    },
    /// It will be full in so many days if it goes on like this.
    StorageFilling {
        host: String,
        pool: String,
        days: u32,
    },
    WorkloadDown {
        vmid: u32,
        name: String,
    },
    /// There are newer images for the services of a stack.
    AppUpdate {
        vmid: u32,
        name: String,
    },
    /// It did not run after an update, so it is again as it was before.
    UpdateUndone {
        vmid: u32,
        name: String,
        reason: String,
    },
    BackupFailed {
        name: String,
        reason: String,
    },
    CopyFailed {
        name: String,
        reason: String,
    },
    TestFailed {
        name: String,
        reason: String,
    },
    ApprovalWaiting {
        ticket: String,
        requested_by: String,
        action: String,
        target: String,
        expires_utc: String,
    },
    /// The host lives on its battery.
    PowerLost {
        host: String,
        charge_pct: Option<u8>,
    },
    PowerBack {
        host: String,
    },
    /// The battery is almost empty.
    PoweringOff {
        host: String,
        charge_pct: Option<u8>,
    },
    /// There is a new version of the server.
    UpdateAvailable {
        version: String,
    },
    /// In the words of the server, also if only a newer app understands it.
    Attention {
        problem: String,
    },
}

impl From<NoticeKind> for Happening {
    fn from(what: NoticeKind) -> Self {
        match what {
            NoticeKind::Alert {
                node,
                metric,
                value,
                threshold,
            } => Self::Alert {
                host: node,
                metric: metric.into(),
                value,
                limit: threshold,
            },
            NoticeKind::AlertOver {
                node,
                metric,
                value,
            } => Self::AlertOver {
                host: node,
                metric: metric.into(),
                value,
            },
            NoticeKind::HostLost { node } => Self::HostLost { host: node },
            NoticeKind::HostBack { node } => Self::HostBack { host: node },
            NoticeKind::DiskFailing {
                node,
                device,
                model,
            } => Self::DiskFailing {
                host: node,
                device,
                model,
            },
            NoticeKind::StorageLost { node, pool } => Self::StorageLost { host: node, pool },
            NoticeKind::StorageBack { node, pool } => Self::StorageBack { host: node, pool },
            NoticeKind::StorageFilling { node, pool, days } => Self::StorageFilling {
                host: node,
                pool,
                days,
            },
            NoticeKind::WorkloadDown { vmid, name } => Self::WorkloadDown { vmid, name },
            NoticeKind::AppUpdate { vmid, name } => Self::AppUpdate { vmid, name },
            NoticeKind::UpdateUndone { vmid, name, reason } => {
                Self::UpdateUndone { vmid, name, reason }
            }
            NoticeKind::BackupFailed { name, reason, .. } => Self::BackupFailed { name, reason },
            NoticeKind::CopyFailed { name, reason, .. } => Self::CopyFailed { name, reason },
            NoticeKind::TestFailed { name, reason, .. } => Self::TestFailed { name, reason },
            NoticeKind::ApprovalWaiting {
                ticket,
                requested_by,
                action,
                target,
                expires_utc,
            } => Self::ApprovalWaiting {
                ticket: ticket.to_string(),
                requested_by,
                action,
                target,
                expires_utc,
            },
            NoticeKind::PowerLost { node, charge_pct } => Self::PowerLost {
                host: node,
                charge_pct,
            },
            NoticeKind::PowerBack { node } => Self::PowerBack { host: node },
            NoticeKind::PoweringOff { node, charge_pct } => Self::PoweringOff {
                host: node,
                charge_pct,
            },
            NoticeKind::UpdateAvailable { version } => Self::UpdateAvailable { version },
            NoticeKind::Attention { problem } => Self::Attention { problem },
            NoticeKind::Unknown => Self::Attention {
                problem: what.to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct NoticeItem {
    /// Later ones have greater numbers.
    pub id: u64,
    pub time_utc: String,
    pub urgency: Urgency,
    pub what: Happening,
}

impl From<Notice> for NoticeItem {
    fn from(notice: Notice) -> Self {
        Self {
            id: notice.id,
            time_utc: notice.time_utc,
            urgency: match notice.severity {
                Severity::Good => Urgency::Good,
                Severity::Warning => Urgency::Warning,
                Severity::Critical => Urgency::Critical,
            },
            what: notice.what.into(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct News {
    /// To ask for what comes next.
    pub last: u64,
    /// The oldest one first.
    pub notices: Vec<NoticeItem>,
}

/// Opens nothing but the notices, so that nobody has to be recognized for it. It has no `Debug`
/// because it is a secret.
#[derive(uniffi::Record)]
pub struct NoticeAccess {
    pub id: String,
    pub token: String,
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// What has happened after the notice with the number `after`. If there is nothing, the
    /// answer only comes once there is, or after `wait_secs`.
    pub async fn notices(&self, after: u64, wait_secs: u32) -> Result<News, BridgeError> {
        let wait = Duration::from_secs(wait_secs.into());
        let Notices { last, notices } = self.client().notices(after, wait).await?;
        Ok(News {
            last,
            notices: notices.into_iter().map(Into::into).collect(),
        })
    }

    /// Lets this device hear about notices after the login has ended.
    pub async fn listen(&self, device: String) -> Result<NoticeAccess, BridgeError> {
        let is_plain = |c: &char| !c.is_control();
        let name: String = device
            .chars()
            .filter(is_plain)
            .take(MAX_NAME_CHARS)
            .collect();
        let body = Map::from_iter([
            ("name".to_owned(), Value::from(name)),
            ("scope".to_owned(), Value::from("notices")),
            ("days".to_owned(), Value::from(DAYS)),
        ]);
        let request = ApiRequest::new(Method::POST, &["auth", "tokens"]).body(Value::Object(body));
        let made = self.client().call(&request).await?;
        let part = |name: &str| {
            let text = made.get(name).and_then(Value::as_str);
            text.map(str::to_owned)
                .ok_or_else(|| BridgeError::failed(format!("the answer has no {name}")))
        };
        Ok(NoticeAccess {
            id: part("id")?,
            token: part("token")?,
        })
    }

    /// Ends what [`Cluster::listen`] has begun. The access itself is enough for it.
    pub async fn stop_listening(&self, id: String) -> Result<(), BridgeError> {
        let request = ApiRequest::new(Method::DELETE, &["auth", "tokens", &id]);
        self.client().call(&request).await?;
        Ok(())
    }
}
