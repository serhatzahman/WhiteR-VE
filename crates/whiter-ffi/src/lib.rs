//! Bridge for the native Kotlin + Jetpack Compose client for Android.
//!
//! Everything that talks to a cluster happens in Rust, exactly as in the desktop client. Kotlin
//! gets finished values to show, and says what a person wants to happen.

mod actions;
mod cluster;
mod keys;
mod live;
mod models;
mod notices;
mod screen;
mod terminal;

use whiter_client::ClientError;
use whiter_console::ConsoleError;

pub use crate::actions::{Action, ActionWatcher, NewWorkload, WorkloadSource};
pub use crate::cluster::{
    Cluster, Login, Profile, TunnelAccess, check_tunnel, log_in, parse_addresses, resume,
};
pub use crate::keys::{HeldKeys, Keyboard, SpecialKey};
pub use crate::live::{Change, LiveFeed};
pub use crate::models::*;
pub use crate::notices::{Happening, News, NoticeAccess, NoticeItem, Urgency};
pub use crate::screen::{Frame, RemoteDesktop, ScreenConsole, ScreenStatus};
pub use crate::terminal::{
    TerminalConsole, TerminalLine, TerminalRun, TerminalStatus, TerminalView,
};

uniffi::setup_scaffolding!();

/// Why something did not work.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum BridgeError {
    /// Someone has to log in again.
    #[error("the login is not valid any more")]
    LoggedOut,
    /// Someone has to compare the fingerprint before the server is trusted.
    #[error("the certificate is not known yet: {fingerprint}")]
    UnknownCertificate { fingerprint: String },
    #[error("the certificate is not the one that was trusted")]
    ChangedCertificate,
    #[error("the server cannot be reached: {reason}")]
    Unreachable { reason: String },
    /// Nobody has approved it, or someone has refused.
    #[error("not approved: {reason}")]
    NotApproved { reason: String },
    /// The reason is a sentence of the server.
    #[error("{reason}")]
    Refused { status: u16, reason: String },
    #[error("{reason}")]
    Failed { reason: String },
}

impl BridgeError {
    pub(crate) fn failed(reason: impl ToString) -> Self {
        Self::Failed {
            reason: reason.to_string(),
        }
    }
}

impl From<ClientError> for BridgeError {
    fn from(err: ClientError) -> Self {
        let text = err.explain();
        match err {
            ClientError::Rejected { status: 401, .. } => Self::LoggedOut,
            ClientError::Rejected { status, message } => Self::Refused {
                status,
                reason: message,
            },
            ClientError::TlsPinMismatch(_) => Self::ChangedCertificate,
            ClientError::Network(_) | ClientError::Connection(_) | ClientError::Unreachable(_) => {
                Self::Unreachable { reason: text }
            }
            ClientError::NotApproved { reason, .. } => Self::NotApproved { reason },
            _ => Self::Failed { reason: text },
        }
    }
}

impl From<ConsoleError> for BridgeError {
    fn from(err: ConsoleError) -> Self {
        match err {
            ConsoleError::UnknownCertificate { fingerprint, .. } => {
                Self::UnknownCertificate { fingerprint }
            }
            ConsoleError::ChangedCertificate(_) => Self::ChangedCertificate,
            other => Self::failed(other),
        }
    }
}
